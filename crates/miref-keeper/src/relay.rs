//! Account key register and add-device relay (devsync, plan 2.3.1).
//!
//! The register keeps, per account, the 8-byte id of the account key and its generation, on disk. The relay holds
//! open add-device requests in memory only; it never reads `req` or `ans` and never logs or stores them.

use anyhow::Result;
use ref_keep::wire::{
    FromKeeper, REASON_BAD_REQUEST, REASON_BUSY, REASON_NOT_ALLOWED, REASON_NOT_KEPT, REASON_OK, REASON_OVER_LIMIT,
    REASON_RATE_LIMITED, REASON_STALE_REV,
};
use ref_keep::{DEVICE_ASK_TTL_MS, MAX_DEVICE_ANS_BYTES, MAX_DEVICE_REQ_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::board::Target;

/// Open (unanswered) requests per account.
pub const MAX_OPEN_PER_ACCOUNT: usize = 3;
/// Requests an account may start in one hour.
pub const MAX_ASKS_PER_HOUR: usize = 6;
const HOUR_MS: u64 = 60 * 60 * 1000;

type Out = Vec<(Target, FromKeeper)>;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
struct RegFile {
    r#gen: u32,
    kid: [u8; 8],
}

fn reg_path(root: &Path, account: &[u8; 16]) -> PathBuf {
    let hex: String = account.iter().map(|b| format!("{b:02x}")).collect();
    root.join("accounts").join(format!("{hex}.json"))
}

/// A file that cannot be read is an error, not "no key yet": that would let the next device set another key.
fn read_reg(root: &Path, account: &[u8; 16]) -> Result<RegFile> {
    match fs::read(reg_path(root, account)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RegFile { r#gen: 0, kid: [0; 8] }),
        Err(e) => Err(e.into()),
    }
}

fn write_reg(root: &Path, account: &[u8; 16], reg: &RegFile) -> Result<()> {
    let path = reg_path(root, account);
    let dir = path.parent().expect("has a parent");
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec(reg)?)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, &path)?;
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// `KeyReg`: `gen` 0 reads; else a compare-and-swap that this version only allows from nothing (`base` 0).
pub fn key_reg(root: &Path, account: [u8; 16], base: u32, new_gen: u32, kid: [u8; 8]) -> FromKeeper {
    let reply = |why, r: RegFile| FromKeeper::KeyReg { why, r#gen: r.r#gen, kid: r.kid };
    let Ok(stored) = read_reg(root, &account) else {
        eprintln!("[keeper] an account key register file cannot be read");
        return reply(REASON_BUSY, RegFile { r#gen: 0, kid: [0; 8] });
    };
    if new_gen == 0 {
        return reply(REASON_OK, stored);
    }
    if base != 0 {
        return reply(REASON_NOT_ALLOWED, stored);
    }
    if new_gen != 1 || stored.r#gen != 0 {
        return reply(REASON_STALE_REV, stored);
    }
    let next = RegFile { r#gen: new_gen, kid };
    match write_reg(root, &account, &next) {
        Ok(()) => reply(REASON_OK, next),
        Err(_) => reply(REASON_BAD_REQUEST, stored),
    }
}

struct Req {
    account: [u8; 16],
    node: [u8; 32],
    req: Vec<u8>,
    expires: u64,
    /// Set by the first answer, kept until the asker has it or the request expires.
    answer: Option<([u8; 32], Vec<u8>)>,
}

#[derive(Default)]
pub struct Relay {
    reqs: HashMap<[u8; 16], Req>,
    started: HashMap<[u8; 16], Vec<u64>>,
}

fn ack(id: [u8; 16], why: u8, left_ms: u64) -> (Target, FromKeeper) {
    (Target::Caller, FromKeeper::DeviceAck { id, why, left_ms })
}

fn gone(account: [u8; 16], except: [u8; 32], id: [u8; 16]) -> (Target, FromKeeper) {
    (Target::Account { account, except }, FromKeeper::DeviceGone { id })
}

impl Relay {
    /// Drop requests past their time; the account's other devices hear `DeviceGone`.
    pub fn expire(&mut self, now_ms: u64) -> Out {
        let dead: Vec<[u8; 16]> = self.reqs.iter().filter(|(_, r)| now_ms >= r.expires).map(|(id, _)| *id).collect();
        let mut out = Vec::new();
        for id in dead {
            if let Some(r) = self.reqs.remove(&id)
                && r.answer.is_none()
            {
                out.push(gone(r.account, r.node, id));
            }
        }
        self.started.retain(|_, v| {
            v.retain(|t| now_ms.saturating_sub(*t) < HOUR_MS);
            !v.is_empty()
        });
        out
    }

    pub fn ask(&mut self, account: [u8; 16], node: [u8; 32], id: [u8; 16], req: Vec<u8>, now_ms: u64) -> Out {
        let mut out = self.expire(now_ms);
        let own = self.reqs.iter().find(|(_, r)| r.account == account && r.node == node).map(|(i, _)| *i);
        if req.is_empty() {
            let taken = own.filter(|i| *i == id).and_then(|i| self.reqs.remove(&i));
            match taken {
                Some(r) => {
                    if r.answer.is_none() {
                        out.push(gone(account, node, id));
                    }
                    out.push(ack(id, REASON_OK, 0));
                }
                None => out.push(ack(id, REASON_NOT_KEPT, 0)),
            }
            return out;
        }
        if req.len() > MAX_DEVICE_REQ_BYTES {
            out.push(ack(id, REASON_OVER_LIMIT, 0));
            return out;
        }
        if self.reqs.get(&id).is_some_and(|r| r.account != account || r.node != node) {
            out.push(ack(id, REASON_BAD_REQUEST, 0));
            return out;
        }
        // Sent again after a reconnect: still the same request.
        if let Some(r) = self.reqs.get(&id)
            && r.req == req
        {
            out.push(ack(id, REASON_OK, r.expires.saturating_sub(now_ms)));
            return out;
        }
        let open = self.reqs.values().filter(|r| r.account == account && r.answer.is_none()).count();
        let replaces_open = own.and_then(|i| self.reqs.get(&i)).is_some_and(|r| r.answer.is_none());
        if open - usize::from(replaces_open) >= MAX_OPEN_PER_ACCOUNT {
            out.push(ack(id, REASON_OVER_LIMIT, 0));
            return out;
        }
        let stamps = self.started.entry(account).or_default();
        if stamps.len() >= MAX_ASKS_PER_HOUR {
            out.push(ack(id, REASON_RATE_LIMITED, 0));
            return out;
        }
        stamps.push(now_ms);
        if let Some(old) = own
            && let Some(r) = self.reqs.remove(&old)
            && r.answer.is_none()
            && old != id
        {
            out.push(gone(account, node, old));
        }
        self.reqs.insert(id, Req { account, node, req: req.clone(), expires: now_ms + DEVICE_ASK_TTL_MS, answer: None });
        out.push(ack(id, REASON_OK, DEVICE_ASK_TTL_MS));
        out.push((
            Target::Account { account, except: node },
            FromKeeper::DeviceAsk { id, node, req, left_ms: DEVICE_ASK_TTL_MS },
        ));
        out
    }

    pub fn answer(&mut self, account: [u8; 16], node: [u8; 32], id: [u8; 16], ans: Vec<u8>, now_ms: u64) -> Out {
        let mut out = self.expire(now_ms);
        if ans.is_empty() {
            out.push(ack(id, REASON_BAD_REQUEST, 0));
            return out;
        }
        if ans.len() > MAX_DEVICE_ANS_BYTES {
            out.push(ack(id, REASON_OVER_LIMIT, 0));
            return out;
        }
        let Some(r) = self.reqs.get_mut(&id).filter(|r| r.account == account && r.answer.is_none()) else {
            out.push(ack(id, REASON_NOT_KEPT, 0));
            return out;
        };
        if r.node == node {
            out.push(ack(id, REASON_NOT_ALLOWED, 0));
            return out;
        }
        let asker = r.node;
        r.answer = Some((node, ans.clone()));
        out.push(ack(id, REASON_OK, 0));
        out.push((Target::Node(asker), FromKeeper::DeviceAnswer { id, from: node, ans }));
        out.push(gone(account, asker, id));
        out
    }

    /// A connection of `account` was just verified: it gets the open requests of other devices, and its own
    /// answer when one came while it was away.
    pub fn on_account(&mut self, account: [u8; 16], node: [u8; 32], now_ms: u64) -> Out {
        let mut out = self.expire(now_ms);
        let mut ids: Vec<[u8; 16]> = self.reqs.iter().filter(|(_, r)| r.account == account).map(|(i, _)| *i).collect();
        ids.sort_unstable();
        for id in ids {
            let r = self.reqs.get_mut(&id).expect("listed above");
            if r.node == node {
                if let Some((from, ans)) = r.answer.take() {
                    out.push((Target::Caller, FromKeeper::DeviceAnswer { id, from, ans }));
                    self.reqs.remove(&id);
                }
            } else if r.answer.is_none() {
                let left_ms = r.expires.saturating_sub(now_ms);
                out.push((Target::Caller, FromKeeper::DeviceAsk { id, node: r.node, req: r.req.clone(), left_ms }));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Caller;
    use crate::limits::{AccountsMode, Limits};
    use crate::Keeper;
    use ref_keep::wire::{REASON_SIGN_IN_NEEDED, ToKeeper};
    use tempfile::tempdir;

    const T0: u64 = 1_795_000_000_000;
    const ID1: [u8; 16] = [1; 16];
    const ID2: [u8; 16] = [2; 16];
    const ID3: [u8; 16] = [3; 16];
    const ID4: [u8; 16] = [4; 16];
    const A: [u8; 16] = [0xa0; 16];
    const B: [u8; 16] = [0xb0; 16];

    fn keeper(root: &Path) -> Keeper {
        let limits = Limits { min_disk_free_bytes: 0, accounts: AccountsMode::Required, ..Limits::default() };
        Keeper::open(root, [9; 32], limits, T0).unwrap()
    }

    fn who(node: u8, account: Option<[u8; 16]>) -> Caller {
        Caller { node: [node; 32], link: None, account }
    }

    fn reg(k: &mut Keeper, c: Caller, base: u32, r#gen: u32, now: u64) -> FromKeeper {
        let mut out = k.handle(c, ToKeeper::KeyReg { base, r#gen, kid: [7; 8] }, now);
        assert_eq!(out.len(), 1);
        out.remove(0).1
    }

    fn kr(why: u8, r#gen: u32) -> FromKeeper {
        FromKeeper::KeyReg { why, r#gen, kid: if r#gen == 0 { [0; 8] } else { [7; 8] } }
    }

    #[test]
    fn a_damaged_register_file_is_not_an_empty_register() {
        let dir = tempfile::tempdir().unwrap();
        let account = [9; 16];
        let path = reg_path(dir.path(), &account);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{").unwrap();
        for r#gen in [0, 1] {
            let got = key_reg(dir.path(), account, 0, r#gen, [1; 8]);
            assert_eq!(got, FromKeeper::KeyReg { why: REASON_BUSY, r#gen: 0, kid: [0; 8] });
        }
        assert_eq!(fs::read(&path).unwrap(), b"{");
    }

    #[test]
    fn key_register_is_set_once_per_account_and_survives_a_restart() {
        let dir = tempdir().unwrap();
        let mut k = keeper(dir.path());
        let a = who(1, Some(A));
        assert_eq!(reg(&mut k, a, 0, 0, T0), kr(REASON_OK, 0));
        assert_eq!(reg(&mut k, a, 0, 1, T0), kr(REASON_OK, 1));
        // A second first-writer loses and sees the stored values; other generations and bases are refused.
        assert_eq!(reg(&mut k, who(2, Some(A)), 0, 1, T0), kr(REASON_STALE_REV, 1));
        assert_eq!(reg(&mut k, a, 0, 2, T0), kr(REASON_STALE_REV, 1));
        assert_eq!(reg(&mut k, a, 1, 2, T0), kr(REASON_NOT_ALLOWED, 1));
        // Another account has its own register; no account, no register.
        assert_eq!(reg(&mut k, who(3, Some(B)), 0, 0, T0), kr(REASON_OK, 0));
        assert_eq!(reg(&mut k, who(3, None), 0, 0, T0), kr(REASON_SIGN_IN_NEEDED, 0));
        drop(k);
        let mut k = keeper(dir.path());
        assert_eq!(reg(&mut k, a, 0, 0, T0), kr(REASON_OK, 1));
    }

    #[test]
    fn key_register_calls_use_the_node_rate_limit() {
        let dir = tempdir().unwrap();
        let mut k = keeper(dir.path());
        let a = who(1, Some(A));
        let limited = (0..10_000).map(|_| reg(&mut k, a, 0, 0, T0)).any(|r| r == kr(REASON_RATE_LIMITED, 0));
        assert!(limited);
    }

    fn pushes(out: &[(Target, FromKeeper)]) -> Vec<&FromKeeper> {
        out.iter().filter(|(t, _)| !matches!(t, Target::Caller)).map(|(_, m)| m).collect()
    }

    fn acks(out: &[(Target, FromKeeper)]) -> Vec<(u8, u64)> {
        out.iter()
            .filter_map(|(t, m)| match (t, m) {
                (Target::Caller, FromKeeper::DeviceAck { why, left_ms, .. }) => Some((*why, *left_ms)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn ask_is_pushed_to_the_account_except_the_asker_and_replaces_the_devices_own() {
        let mut r = Relay::default();
        let out = r.ask(A, [1; 32], ID1, vec![5; 10], T0);
        assert_eq!(acks(&out), [(REASON_OK, DEVICE_ASK_TTL_MS)]);
        assert!(out.contains(&(
            Target::Account { account: A, except: [1; 32] },
            FromKeeper::DeviceAsk { id: ID1, node: [1; 32], req: vec![5; 10], left_ms: DEVICE_ASK_TTL_MS }
        )));
        // The same device asks again: the first request ends for the others.
        let out = r.ask(A, [1; 32], ID2, vec![6], T0 + 1000);
        assert!(out.contains(&(Target::Account { account: A, except: [1; 32] }, FromKeeper::DeviceGone { id: ID1 })));
        assert_eq!(r.reqs.len(), 1);
        // A device that connects (verifies) later sees only the open request of another device.
        let late = r.on_account(A, [2; 32], T0 + 5000);
        assert_eq!(late.len(), 1);
        assert!(matches!(&late[0], (Target::Caller, FromKeeper::DeviceAsk { id, left_ms, .. }) if *id == ID2 && *left_ms == DEVICE_ASK_TTL_MS - 4000));
        assert!(r.on_account(A, [1; 32], T0 + 5000).is_empty());
        assert!(r.on_account(B, [3; 32], T0 + 5000).is_empty());
    }

    #[test]
    fn ask_limits_size_open_count_and_hour() {
        let mut r = Relay::default();
        assert_eq!(acks(&r.ask(A, [1; 32], ID1, vec![0; MAX_DEVICE_REQ_BYTES + 1], T0)), [(REASON_OVER_LIMIT, 0)]);
        assert_eq!(acks(&r.ask(A, [1; 32], ID1, vec![0; MAX_DEVICE_REQ_BYTES], T0))[0].0, REASON_OK);
        r.ask(A, [2; 32], ID2, vec![1], T0);
        r.ask(A, [3; 32], ID3, vec![1], T0);
        assert_eq!(acks(&r.ask(A, [4; 32], ID4, vec![1], T0)), [(REASON_OVER_LIMIT, 0)]);
        // Another account is not affected; taking a request back frees a place.
        assert_eq!(acks(&r.ask(B, [5; 32], ID4, vec![1], T0))[0].0, REASON_OK);
        assert_eq!(acks(&r.ask(A, [3; 32], ID3, vec![], T0)), [(REASON_OK, 0)]);
        assert_eq!(acks(&r.ask(A, [4; 32], [5; 16], vec![1], T0))[0].0, REASON_OK);
        // Account A has started 4 so far; two more fit in the hour, the 7th is refused.
        assert_eq!(acks(&r.ask(A, [4; 32], [6; 16], vec![1], T0 + 1000))[0].0, REASON_OK);
        assert_eq!(acks(&r.ask(A, [4; 32], [7; 16], vec![1], T0 + 1500))[0].0, REASON_OK);
        assert_eq!(acks(&r.ask(A, [4; 32], [9; 16], vec![1], T0 + 2000)), [(REASON_RATE_LIMITED, 0)]);
        // An hour after the first start there is room again.
        assert_eq!(acks(&r.ask(A, [4; 32], [8; 16], vec![1], T0 + HOUR_MS + 1)), [(REASON_OK, DEVICE_ASK_TTL_MS)]);
    }

    #[test]
    fn empty_ask_takes_the_request_back_only_for_its_owner() {
        let mut r = Relay::default();
        r.ask(A, [1; 32], ID1, vec![1], T0);
        assert_eq!(acks(&r.ask(A, [2; 32], ID1, vec![], T0)), [(REASON_NOT_KEPT, 0)]);
        let out = r.ask(A, [1; 32], ID1, vec![], T0);
        assert_eq!(acks(&out), [(REASON_OK, 0)]);
        assert_eq!(pushes(&out), [&FromKeeper::DeviceGone { id: ID1 }]);
        assert!(r.reqs.is_empty());
    }

    #[test]
    fn request_ends_after_its_time_with_gone() {
        let mut r = Relay::default();
        r.ask(A, [1; 32], ID1, vec![1], T0);
        assert!(r.expire(T0 + DEVICE_ASK_TTL_MS - 1).is_empty());
        let out = r.expire(T0 + DEVICE_ASK_TTL_MS);
        assert_eq!(out, [(Target::Account { account: A, except: [1; 32] }, FromKeeper::DeviceGone { id: ID1 })]);
        assert_eq!(acks(&r.answer(A, [2; 32], ID1, vec![1], T0 + DEVICE_ASK_TTL_MS)), [(REASON_NOT_KEPT, 0)]);
    }

    #[test]
    fn first_answer_reaches_the_asker_even_after_it_reconnects_and_a_second_is_refused() {
        let mut r = Relay::default();
        r.ask(A, [1; 32], ID1, vec![1], T0);
        assert_eq!(acks(&r.answer(A, [1; 32], ID1, vec![9], T0)), [(REASON_NOT_ALLOWED, 0)]);
        assert_eq!(acks(&r.answer(B, [3; 32], ID1, vec![9], T0)), [(REASON_NOT_KEPT, 0)]);
        assert_eq!(acks(&r.answer(A, [2; 32], ID1, vec![0; MAX_DEVICE_ANS_BYTES + 1], T0)), [(REASON_OVER_LIMIT, 0)]);
        let out = r.answer(A, [2; 32], ID1, vec![9; 4], T0 + 40);
        assert_eq!(acks(&out), [(REASON_OK, 0)]);
        assert!(out.contains(&(Target::Node([1; 32]), FromKeeper::DeviceAnswer { id: ID1, from: [2; 32], ans: vec![9; 4] })));
        assert!(out.contains(&(Target::Account { account: A, except: [1; 32] }, FromKeeper::DeviceGone { id: ID1 })));
        assert_eq!(acks(&r.answer(A, [3; 32], ID1, vec![8], T0 + 20)), [(REASON_NOT_KEPT, 0)]);
        // The asker was away: it gets the answer once its Account is verified, inside the time, and only once.
        let back = r.on_account(A, [1; 32], T0 + 60_000);
        assert_eq!(back, [(Target::Caller, FromKeeper::DeviceAnswer { id: ID1, from: [2; 32], ans: vec![9; 4] })]);
        assert!(r.on_account(A, [1; 32], T0 + 61_000).is_empty());
        // Others never see the answered request as open.
        assert!(r.on_account(A, [3; 32], T0 + 1).is_empty());
    }

    #[test]
    fn keeper_needs_an_account_for_the_relay_and_keeps_nothing_on_disk() {
        let dir = tempdir().unwrap();
        let mut k = keeper(dir.path());
        let out = k.handle(who(1, None), ToKeeper::DeviceAsk { id: ID1, req: vec![0xEE; 64] }, T0);
        assert_eq!(acks(&out), [(REASON_SIGN_IN_NEEDED, 0)]);
        let out = k.handle(who(1, Some(A)), ToKeeper::DeviceAsk { id: ID1, req: b"SECRET-REQUEST-BYTES".to_vec() }, T0);
        assert_eq!(acks(&out)[0].0, REASON_OK);
        k.handle(who(2, Some(A)), ToKeeper::DeviceAnswer { id: ID1, ans: b"SECRET-ANSWER-BYTES".to_vec() }, T0);
        k.flush().unwrap();
        drop(k);
        let mut found = false;
        let mut stack = vec![dir.path().to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(b) = fs::read(&p) {
                    found |= b.windows(6).any(|w| w == b"SECRET");
                }
            }
        }
        assert!(!found, "request or answer bytes reached the disk");
    }

    #[test]
    fn mine_has_its_own_small_budget_per_account() {
        let dir = tempdir().unwrap();
        let mut k = keeper(dir.path());
        let mine = |k: &mut Keeper, node: u8, account, now| match k.handle(who(node, Some(account)), ToKeeper::Mine, now).remove(0).1 {
            FromKeeper::Mine { .. } => REASON_OK,
            FromKeeper::CardAck { why, .. } => why,
            other => panic!("{other:?}"),
        };
        let first: Vec<u8> = (0..32).map(|i| mine(&mut k, 1, A, T0 + i)).collect();
        assert_eq!(&first[..30], &[REASON_OK; 30]);
        assert_eq!(&first[30..], &[REASON_RATE_LIMITED; 2]);
        // The budget is the account's, not the device's; another account has its own; a minute later it is back.
        assert_eq!(mine(&mut k, 2, A, T0 + 40), REASON_RATE_LIMITED);
        assert_eq!(mine(&mut k, 3, B, T0 + 40), REASON_OK);
        assert_eq!(mine(&mut k, 1, A, T0 + 60_100), REASON_OK);
    }
}
