//! Per-commit Ed25519 author signatures for Loro documents (`Board` and `CommentsDoc`).
//!
//! Each local Loro commit is tagged via `LoroDoc::subscribe_pre_commit` with:
//! `miref-op:v1:<author_key_hex>:<access_rev>:<sig_hex>`
//! signing:
//! `"miref-op-sig-v1\0" || scope || "\0" || board_id || "\0" || access_rev_be8 || peer_be8 || counter_be4 || len_be4 || blake3(canonical_ops_deps_json)`
//!
//! Verification is parameterized over [`Authorizer`] so Wave-1 modules stay decoupled from `access.rs`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, anyhow, bail, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use loro::{IdSpan, JsonChange, LoroDoc, PeerID, PreCommitCallbackPayload, VersionVector};
use serde_json::Value;

use crate::{Device, NoDevice};

/// Prefix identifying signed MiRef Loro commit messages.
pub const MSG_PREFIX: &str = "miref-op:v1:";

/// Domain separation prefix inside the signed payload.
const SIG_DOMAIN: &[u8] = b"miref-op-sig-v1\0";

/// Which synced document a commit belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The main canvas document (`doc.loro`).
    Board,
    /// The separate comments document (`comments.loro`).
    Comments,
}

impl Scope {
    /// Wire/domain string included in the signed payload.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Board => "board",
            Self::Comments => "comments",
        }
    }
}

/// Parsed fields of a `miref-op:v1:` commit message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedSig {
    /// 64 lowercase hex characters (32-byte Ed25519 verifying key).
    pub author_key: String,
    /// Access-record revision active when the commit was signed.
    pub access_rev: u64,
    /// 128 lowercase hex characters (64-byte Ed25519 signature).
    pub sig_hex: String,
}

/// Identity of a `SignedAccess` member device, used to bind `"google:<sub>"` and cross-device ownership.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberIdentity {
    /// Verified Google `sub` (may be empty on v1 `Member` entries before `sub` is populated).
    pub sub: String,
    /// Stable member identifier (e.g. lowercase email or `sub`) shared across all devices of the same member.
    pub member_key: String,
}

/// Policy callback decoupling signature verification from `access.rs` / `keep.rs`.
pub trait Authorizer {
    /// Whether `author_key` currently holds write authority for `scope` (`edits_board` for `Board`, `comments` for `Comments`).
    fn can_write(&self, author_key: &str, scope: Scope) -> bool;

    /// Whether `author_key` held write authority for `scope` at historical revision `access_rev`.
    ///
    /// Return `Some(true)` if history confirms authority, `Some(false)` if history confirms the author lacked
    /// authority at `access_rev`, or `None` when historical revisions are unavailable (e.g. a new joiner
    /// without `access/<board>.log.json`, which trusts causal endorsement by an active writer).
    fn can_write_at_rev(&self, author_key: &str, scope: Scope, _access_rev: u64) -> Option<bool> {
        Some(self.can_write(author_key, scope))
    }

    /// Member identity for `author_key` if it belongs to a `SignedAccess` `Member` (`None` for guests/unknown).
    fn member_identity(&self, _author_key: &str) -> Option<MemberIdentity> {
        None
    }

    /// Whether the transport sender vouches for `author_key`, which signed at `access_rev` under a record this
    /// device has not received yet (default: never).
    fn vouches_for(&self, _author_key: &str, _scope: Scope, _access_rev: u64) -> bool {
        false
    }

    /// Historical member identity at `access_rev` (defaults to current [`Self::member_identity`]).
    fn member_identity_at_rev(&self, author_key: &str, _access_rev: u64) -> Option<MemberIdentity> {
        self.member_identity(author_key)
    }
}

/// Inputs required to verify newly introduced changes on a forked Loro document.
pub struct VerifyContext<'a> {
    /// Document scope (`Board` or `Comments`).
    pub scope: Scope,
    /// Expected board id bound into every signature.
    pub board_id: &'a str,
    /// Transport sender or keeper `Entry.author` key (used only for unsigned `Board` changes).
    pub sender_key: Option<&'a str>,
    /// Optional version vector covered by an authorized full snapshot (`seal_vv`).
    pub seal_vv: Option<&'a VersionVector>,
    /// Role and member authorizer.
    pub authorizer: &'a dyn Authorizer,
}

/// A newly introduced Loro change that passed signature and scope verification.
#[derive(Clone, Debug)]
pub struct VerifiedChange {
    /// Decoded Loro change JSON (id, deps, ops, msg, lamport).
    pub change: JsonChange,
    /// Verified Ed25519 author key (always `Some` for `Scope::Comments`, `None` for unsigned `Scope::Board`).
    pub author_key: Option<String>,
    /// Signed `access_rev` (present iff `author_key.is_some()`).
    pub access_rev: Option<u64>,
    /// Whether this change was accepted via causal endorsement by an active writer.
    pub endorsed: bool,
    /// Whether this change was covered by `seal_vv`.
    pub covered_by_seal: bool,
}

/// Thread-safe signer attached to a `LoroDoc` pre-commit hook (e.g. a keeper link `SigningKey` or test key).
pub trait OpSigner: Send + Sync {
    /// 64 lowercase hex characters of the Ed25519 public key.
    fn author_key(&self) -> String;
    /// Current `SignedAccess` revision to stamp into commit messages.
    fn access_rev(&self) -> u64;
    /// Sign `payload` with Ed25519 and return 128 lowercase hex characters.
    fn sign(&self, payload: &[u8]) -> String;
}

/// Concrete [`OpSigner`] backed by an in-memory `ed25519_dalek::SigningKey` and atomic `access_rev`.
pub struct SigningKeySigner {
    key: SigningKey,
    author_key: String,
    access_rev: Arc<AtomicU64>,
}

impl SigningKeySigner {
    /// Create a new signer from an Ed25519 signing key and initial access revision.
    pub fn new(key: SigningKey, access_rev: u64) -> Self {
        let author_key = encode_hex(&key.verifying_key().to_bytes());
        Self {
            key,
            author_key,
            access_rev: Arc::new(AtomicU64::new(access_rev)),
        }
    }

    /// Update the stamped access revision for future commits.
    pub fn set_access_rev(&self, rev: u64) {
        self.access_rev.store(rev, Ordering::Relaxed);
    }

    /// Return the 64-char lowercase hex public key.
    pub fn author_key_hex(&self) -> &str {
        &self.author_key
    }
}

impl OpSigner for SigningKeySigner {
    fn author_key(&self) -> String {
        self.author_key.clone()
    }

    fn access_rev(&self) -> u64 {
        self.access_rev.load(Ordering::Relaxed)
    }

    fn sign(&self, payload: &[u8]) -> String {
        encode_hex(&self.key.sign(payload).to_bytes())
    }
}

thread_local! {
    static ACTIVE_DEVICE: RefCell<Option<Box<dyn Device>>> = const { RefCell::new(None) };
    static ACTIVE_REV: Cell<u64> = const { Cell::new(0) };
}

struct ActiveDeviceGuard<'a> {
    slot: &'a mut Box<dyn Device>,
    prev_device: Option<Box<dyn Device>>,
    prev_rev: u64,
}

impl Drop for ActiveDeviceGuard<'_> {
    fn drop(&mut self) {
        let taken = ACTIVE_DEVICE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let current = borrow.take();
            *borrow = self.prev_device.take();
            current
        });
        ACTIVE_REV.with(|cell| cell.set(self.prev_rev));
        if let Some(dev) = taken {
            *self.slot = dev;
        }
    }
}

/// Temporarily expose `device` to the current thread's `LoroDoc::subscribe_pre_commit` hook while running `f`.
///
/// Always restores `device` before returning, including on panic, without requiring `Device: Send + Sync`.
pub fn with_device_signing<R>(
    device: &mut Box<dyn Device>,
    access_rev: u64,
    f: impl FnOnce() -> R,
) -> R {
    let moved = std::mem::replace(device, Box::new(NoDevice));
    let prev_device = ACTIVE_DEVICE.with(|cell| cell.borrow_mut().replace(moved));
    let prev_rev = ACTIVE_REV.with(|cell| cell.replace(access_rev));
    let _guard = ActiveDeviceGuard {
        slot: device,
        prev_device,
        prev_rev,
    };
    f()
}

/// Build a `subscribe_pre_commit` hook callback for `Editor::set_commit_hook` or `CommentsDoc`.
///
/// If `signer` is `Some`, signs with it; otherwise signs using the active thread-local [`Device`] installed
/// via [`with_device_signing`] (when that device has a valid 32-byte Ed25519 key and produces a 64-byte signature).
pub fn make_pre_commit_hook(
    scope: Scope,
    board_id: String,
    signer: Option<Arc<dyn OpSigner>>,
) -> impl Fn(&LoroDoc, &PreCommitCallbackPayload) -> Option<String> + Send + Sync + 'static {
    move |doc: &LoroDoc, payload: &PreCommitCallbackPayload| {
        let id = payload.change_meta.id;
        let len = i32::try_from(payload.change_meta.len).ok()?;
        let end = id.counter.checked_add(len)?;
        let changes = doc.export_json_in_id_span(IdSpan::new(id.peer, id.counter, end));
        let change = changes.into_iter().find(|c| c.id == id)?;
        if let Some(ref s) = signer {
            let key = s.author_key().to_ascii_lowercase();
            if decode_hex::<32>(&key).is_err() {
                return None;
            }
            let rev = s.access_rev();
            let bytes = signing_payload(scope, &board_id, rev, &change).ok()?;
            let sig = s.sign(&bytes).to_ascii_lowercase();
            if decode_hex::<64>(&sig).is_err() {
                return None;
            }
            return Some(format_message(&key, rev, &sig));
        }
        ACTIVE_DEVICE.with(|cell| {
            let borrow = cell.borrow();
            let dev = borrow.as_ref()?;
            let key = dev.node_id().trim().to_ascii_lowercase();
            if decode_hex::<32>(&key).is_err() {
                return None;
            }
            let rev = ACTIVE_REV.with(Cell::get);
            let bytes = signing_payload(scope, &board_id, rev, &change).ok()?;
            let sig = dev.sign(&bytes).trim().to_ascii_lowercase();
            if decode_hex::<64>(&sig).is_err() {
                return None;
            }
            Some(format_message(&key, rev, &sig))
        })
    }
}

/// Whether `msg` begins with the MiRef op signature prefix (`miref-op:v1:`).
pub fn has_sig_prefix(msg: &str) -> bool {
    msg.starts_with(MSG_PREFIX)
}

/// Format a signed commit message: `miref-op:v1:<author_key_hex>:<access_rev>:<sig_hex>`.
pub fn format_message(author_key: &str, access_rev: u64, sig_hex: &str) -> String {
    format!("{MSG_PREFIX}{author_key}:{access_rev}:{sig_hex}")
}

/// Parse a `miref-op:v1:<author_key_hex>:<access_rev>:<sig_hex>` commit message.
pub fn parse_message(msg: &str) -> Option<ParsedSig> {
    let rest = msg.strip_prefix(MSG_PREFIX)?;
    let mut parts = rest.split(':');
    let key = parts.next()?;
    let rev_raw = parts.next()?;
    let sig = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if key.len() != 64 || sig.len() != 128 {
        return None;
    }
    if !key.bytes().all(is_lower_hex) || !sig.bytes().all(is_lower_hex) {
        return None;
    }
    let access_rev = rev_raw.parse::<u64>().ok()?;
    Some(ParsedSig {
        author_key: key.to_owned(),
        access_rev,
        sig_hex: sig.to_owned(),
    })
}

/// Build the deterministic byte payload signed by Ed25519 for one Loro change.
pub fn signing_payload(
    scope: Scope,
    board_id: &str,
    access_rev: u64,
    change: &JsonChange,
) -> Result<Vec<u8>> {
    let op_len = u32::try_from(change.op_len()).map_err(|_| anyhow!("Change op length overflow"))?;
    let mut deps: Vec<(u64, i32)> = change.deps.iter().map(|d| (d.peer, d.counter)).collect();
    deps.sort_unstable();
    let ops_val = serde_json::to_value(&change.ops)?;
    let canonical_obj = serde_json::json!({
        "deps": deps,
        "ops": ops_val,
    });
    let mut canonical = Vec::new();
    write_canonical_json(&canonical_obj, &mut canonical)?;
    let digest = blake3::hash(&canonical);

    let mut out = Vec::with_capacity(
        SIG_DOMAIN.len() + scope.as_str().len() + 1 + board_id.len() + 1 + 8 + 8 + 4 + 4 + 32,
    );
    out.extend_from_slice(SIG_DOMAIN);
    out.extend_from_slice(scope.as_str().as_bytes());
    out.push(0);
    out.extend_from_slice(board_id.as_bytes());
    out.push(0);
    out.extend_from_slice(&access_rev.to_be_bytes());
    out.extend_from_slice(&change.id.peer.to_be_bytes());
    out.extend_from_slice(&change.id.counter.to_be_bytes());
    out.extend_from_slice(&op_len.to_be_bytes());
    out.extend_from_slice(digest.as_bytes());
    Ok(out)
}

/// Verify an Ed25519 signature over `payload` using `author_key_hex` (64 hex) and `sig_hex` (128 hex).
pub fn verify_ed25519(author_key_hex: &str, payload: &[u8], sig_hex: &str) -> Result<()> {
    let pk_bytes = decode_hex::<32>(author_key_hex)?;
    let sig_bytes = decode_hex::<64>(sig_hex)?;
    let vk = VerifyingKey::from_bytes(&pk_bytes).map_err(|_| anyhow!("Invalid Ed25519 public key"))?;
    let sig = Signature::from_bytes(&sig_bytes);
    vk.verify_strict(payload, &sig)
        .map_err(|_| anyhow!("Invalid op Ed25519 signature"))
}

/// Verify every newly introduced change in `after_vv \ before_vv` on `probe`.
///
/// - In `Scope::Comments`, every new change must carry a valid `miref-op:v1:` Ed25519 signature.
/// - In `Scope::Board`, unsigned changes (no `miref-op:v1:` prefix) are accepted when covered by `seal_vv`
///   or when `sender_key` holds `Scope::Board`; every `miref-op:v1:` change is strictly verified.
/// - Signed changes are authorized when:
///   1. `author_key` currently holds `ctx.scope`, OR
///   2. the change is covered by `ctx.seal_vv`, OR
///   3. the change is a causal `deps` ancestor of a change signed by an active writer (with
///      `change.access_rev <= endorser.access_rev`) and `can_write_at_rev` does not return `Some(false)`.
pub fn verify_changes(
    probe: &LoroDoc,
    before_vv: &VersionVector,
    after_vv: &VersionVector,
    ctx: &VerifyContext<'_>,
) -> Result<Vec<VerifiedChange>> {
    ensure!(
        !probe.is_shallow() && probe.shallow_since_vv().is_empty(),
        "Shallow or state-only document cannot be verified on full-history path"
    );
    let new_changes = collect_new_changes(probe, before_vv, after_vv)?;
    if new_changes.is_empty() {
        return Ok(Vec::new());
    }

    enum Classified {
        Unsigned,
        Signed(ParsedSig),
    }

    let mut classified = Vec::with_capacity(new_changes.len());
    for change in &new_changes {
        let covered_by_seal = ctx.seal_vv.is_some_and(|vv| is_covered_by_vv(change, vv));
        match change.msg.as_deref() {
            Some(msg) if has_sig_prefix(msg) => {
                let parsed = parse_message(msg).ok_or_else(|| anyhow!("Malformed op signature message"))?;
                let payload = signing_payload(ctx.scope, ctx.board_id, parsed.access_rev, change)?;
                verify_ed25519(&parsed.author_key, &payload, &parsed.sig_hex)?;
                classified.push((Classified::Signed(parsed), covered_by_seal));
            }
            _ => {
                if ctx.scope == Scope::Comments {
                    bail!("Unsigned change rejected in CommentsDoc");
                }
                let sender_ok = ctx
                    .sender_key
                    .is_some_and(|sender| ctx.authorizer.can_write(sender, Scope::Board));
                ensure!(
                    covered_by_seal || sender_ok,
                    "Unsigned board change from unauthorized sender"
                );
                classified.push((Classified::Unsigned, covered_by_seal));
            }
        }
    }

    // Build peer -> sorted [(start_ctr, end_ctr, idx)] index over `new_changes` for O(log N) dep lookup.
    let mut by_peer: BTreeMap<PeerID, Vec<(i32, i32, usize)>> = BTreeMap::new();
    for (idx, change) in new_changes.iter().enumerate() {
        let start = change.id.counter;
        let end = start.saturating_add(change.op_len() as i32);
        by_peer.entry(change.id.peer).or_default().push((start, end, idx));
    }
    for spans in by_peer.values_mut() {
        spans.sort_unstable_by_key(|(start, _, _)| *start);
    }

    // Propagate causal endorsement backwards from every change signed by a currently active writer. A vouched author
    // (admitted by a record not here yet) passes itself but endorses nothing: its revision is only its own claim.
    let mut endorsed_rev: Vec<Option<u64>> = vec![None; new_changes.len()];
    let mut queue: VecDeque<(usize, u64)> = VecDeque::new();
    for (idx, (kind, _)) in classified.iter().enumerate() {
        if let Classified::Signed(sig) = kind
            && ctx.authorizer.can_write(&sig.author_key, ctx.scope)
        {
            endorsed_rev[idx] = Some(sig.access_rev);
            queue.push_back((idx, sig.access_rev));
        }
    }
    while let Some((idx, rev)) = queue.pop_front() {
        for dep in &new_changes[idx].deps {
            if let Some(spans) = by_peer.get(&dep.peer)
                && let Some(parent_idx) = find_span(spans, dep.counter)
                && endorsed_rev[parent_idx].is_none_or(|prev| rev > prev)
            {
                endorsed_rev[parent_idx] = Some(rev);
                queue.push_back((parent_idx, rev));
            }
        }
    }

    let mut out = Vec::with_capacity(new_changes.len());
    for ((change, (kind, covered_by_seal)), endorser_rev) in
        new_changes.into_iter().zip(classified).zip(endorsed_rev)
    {
        match kind {
            Classified::Unsigned => {
                out.push(VerifiedChange {
                    change,
                    author_key: None,
                    access_rev: None,
                    endorsed: false,
                    covered_by_seal,
                });
            }
            Classified::Signed(sig) => {
                let active = ctx.authorizer.can_write(&sig.author_key, ctx.scope)
                    || ctx.authorizer.vouches_for(&sig.author_key, ctx.scope, sig.access_rev);
                let endorsed = if active {
                    false
                } else if covered_by_seal {
                    false
                } else if let Some(e_rev) = endorser_rev
                    && sig.access_rev <= e_rev
                {
                    match ctx
                        .authorizer
                        .can_write_at_rev(&sig.author_key, ctx.scope, sig.access_rev)
                    {
                        Some(true) | None => true,
                        Some(false) => {
                            bail!(
                                "Author {} lacked {} scope at access_rev {}",
                                sig.author_key,
                                ctx.scope.as_str(),
                                sig.access_rev
                            );
                        }
                    }
                } else {
                    bail!(
                        "Unauthorized or un-endorsed {} change from {}",
                        ctx.scope.as_str(),
                        sig.author_key
                    );
                };
                out.push(VerifiedChange {
                    change,
                    author_key: Some(sig.author_key),
                    access_rev: Some(sig.access_rev),
                    endorsed,
                    covered_by_seal,
                });
            }
        }
    }
    Ok(out)
}

fn collect_new_changes(
    probe: &LoroDoc,
    before_vv: &VersionVector,
    after_vv: &VersionVector,
) -> Result<Vec<JsonChange>> {
    // A shallow doc has no history before its root: no span reaching back there can be proven covered.
    ensure!(!probe.is_shallow(), "Shallow document has pruned history");
    for (&peer, &before_end) in before_vv.iter() {
        let after_end = after_vv.get(&peer).copied().unwrap_or(0);
        ensure!(
            after_end >= before_end,
            "Version vector regressed for peer {peer}: {before_end} -> {after_end}"
        );
    }
    let mut peers: Vec<(PeerID, i32, i32)> = after_vv
        .iter()
        .filter_map(|(&peer, &after_end)| {
            let before_end = before_vv.get(&peer).copied().unwrap_or(0);
            (after_end > before_end).then_some((peer, before_end, after_end))
        })
        .collect();
    peers.sort_unstable_by_key(|(peer, _, _)| *peer);
    let mut changes = Vec::new();
    for (peer, start, end) in peers {
        let span_changes = probe.export_json_in_id_span(IdSpan::new(peer, start, end));
        let mut cursor = start;
        for change in &span_changes {
            ensure!(
                change.id.peer == peer,
                "Unexpected peer {} in id span for {peer}",
                change.id.peer
            );
            ensure!(
                change.id.counter == cursor,
                "Non-contiguous change coverage for peer {peer}: expected counter {cursor}, got {}",
                change.id.counter
            );
            let op_len = i32::try_from(change.op_len())
                .map_err(|_| anyhow!("Change op length overflow"))?;
            ensure!(op_len > 0, "Zero-length change in exported span");
            cursor = cursor
                .checked_add(op_len)
                .ok_or_else(|| anyhow!("Change counter overflow"))?;
        }
        ensure!(
            cursor == end,
            "Incomplete change coverage for peer {peer}: covered [{start}, {cursor}), expected [{start}, {end})"
        );
        changes.extend(span_changes);
    }
    Ok(changes)
}

fn find_span(spans: &[(i32, i32, usize)], counter: i32) -> Option<usize> {
    let pos = spans.partition_point(|(start, _, _)| *start <= counter);
    if pos == 0 {
        return None;
    }
    let (start, end, idx) = spans[pos - 1];
    (counter >= start && counter < end).then_some(idx)
}

/// Whether `change` lies completely within `vv`.
pub fn is_covered_by_vv(change: &JsonChange, vv: &VersionVector) -> bool {
    let end = change.id.counter.saturating_add(change.op_len() as i32);
    vv.get(&change.id.peer).copied().unwrap_or(0) >= end
}

fn write_canonical_json(value: &Value, out: &mut Vec<u8>) -> Result<()> {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            out.push(b'{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, k)?;
                out.push(b':');
                write_canonical_json(&map[k], out)?;
            }
            out.push(b'}');
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical_json(item, out)?;
            }
            out.push(b']');
        }
        _ => {
            serde_json::to_writer(&mut *out, value)?;
        }
    }
    Ok(())
}

fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

/// Encode bytes as lowercase hex.
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode a fixed-length hex string into `[u8; N]`.
pub(crate) fn decode_hex<const N: usize>(s: &str) -> Result<[u8; N]> {
    let raw = s.as_bytes();
    ensure!(raw.len() == N * 2, "Invalid hex length");
    let mut out = [0u8; N];
    for i in 0..N {
        let hi = hex_nibble(raw[i * 2])?;
        let lo = hex_nibble(raw[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => bail!("Invalid hex character"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    #[derive(Default)]
    struct MockAuth {
        board: BTreeSet<String>,
        comments: BTreeSet<String>,
        history: BTreeMap<(String, u64), Option<(bool, bool)>>,
        unknown_history_revs: BTreeSet<u64>,
        vouched: BTreeSet<String>,
    }

    impl MockAuth {
        fn add_editor(&mut self, k: &str) {
            self.board.insert(k.to_owned());
            self.comments.insert(k.to_owned());
        }
        fn add_commenter(&mut self, k: &str) {
            self.comments.insert(k.to_owned());
        }
    }

    impl Authorizer for MockAuth {
        fn can_write(&self, author_key: &str, scope: Scope) -> bool {
            match scope {
                Scope::Board => self.board.contains(author_key),
                Scope::Comments => self.comments.contains(author_key),
            }
        }
        fn can_write_at_rev(&self, author_key: &str, scope: Scope, rev: u64) -> Option<bool> {
            if self.unknown_history_revs.contains(&rev) {
                return None;
            }
            if let Some(entry) = self.history.get(&(author_key.to_owned(), rev)) {
                return entry.map(|(b, c)| match scope {
                    Scope::Board => b,
                    Scope::Comments => c,
                });
            }
            Some(self.can_write(author_key, scope))
        }
        fn vouches_for(&self, author_key: &str, _scope: Scope, _access_rev: u64) -> bool {
            self.vouched.contains(author_key)
        }
    }

    fn node(id: &str) -> ref_editor::Node {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "rectangle", "x": 0, "y": 0, "width": 100, "height": 80,
            "rotation": 0, "opacity": 1, "z": 0, "locked": false, "name": "Shape",
            "fill": "#ffffff", "stroke": "#000000", "strokeWidth": 2, "text": "",
            "fontSize": 24, "points": [], "asset": null, "url": null, "comment": ""
        }))
        .unwrap()
    }

    #[test]
    fn format_and_parse_round_trip_and_rejects_malformed() {
        let k = "a".repeat(64);
        let s = "b".repeat(128);
        let msg = format_message(&k, 42, &s);
        assert!(has_sig_prefix(&msg));
        let parsed = parse_message(&msg).unwrap();
        assert_eq!(parsed.author_key, k);
        assert_eq!(parsed.access_rev, 42);
        assert_eq!(parsed.sig_hex, s);

        assert!(parse_message("miref-op:v1:short:1:bad").is_none());
        assert!(parse_message(&format!("miref-op:v1:{}:notnum:{}", "a".repeat(64), "b".repeat(128))).is_none());
        assert!(parse_message(&format!("miref-op:v1:{}:1:{}:extra", "a".repeat(64), "b".repeat(128))).is_none());
        assert!(!has_sig_prefix("plain message"));
    }

    #[test]
    fn board_signed_and_relayed_unsigned_changes_and_tamper_rejection() {
        let owner = Arc::new(SigningKeySigner::new(key(1), 1));
        let commenter = Arc::new(SigningKeySigner::new(key(2), 1));
        let mut auth = MockAuth::default();
        auth.add_editor(owner.author_key_hex());
        auth.add_commenter(commenter.author_key_hex());

        // Relayed unsigned genesis + legacy Beta 12 edit accepted when sender holds edits_board.
        let mut legacy = ref_editor::Editor::new("b1", "Board").unwrap();
        let base_snap = legacy.snapshot().unwrap();
        let base_ver = legacy.version();
        legacy.execute(ref_editor::Command::Put { items: vec![node("legacy1")] }).unwrap();
        let legacy_update = legacy.updates_since(&base_ver).unwrap();

        let mut peer = ref_editor::Editor::from_snapshot(&base_snap).unwrap();
        // Unsigned board update from commenter sender is rejected.
        assert!(
            peer.import_updates_verified(&legacy_update, |probe, before, after| {
                verify_changes(probe, before, after, &VerifyContext {
                    scope: Scope::Board,
                    board_id: "b1",
                    sender_key: Some(commenter.author_key_hex()),
                    seal_vv: None,
                    authorizer: &auth,
                })?;
                Ok(())
            })
            .is_err()
        );
        // Relayed by an authorized editor sender succeeds.
        peer.import_updates_verified(&legacy_update, |probe, before, after| {
            verify_changes(probe, before, after, &VerifyContext {
                scope: Scope::Board,
                board_id: "b1",
                sender_key: Some(owner.author_key_hex()),
                seal_vv: None,
                authorizer: &auth,
            })?;
            Ok(())
        })
        .unwrap();
        assert_eq!(peer.view().unwrap().items.len(), 1);

        // Signed board update from owner verifies cleanly.
        let mut signed_editor = ref_editor::Editor::from_snapshot(&peer.snapshot().unwrap()).unwrap();
        signed_editor.set_commit_hook(make_pre_commit_hook(Scope::Board, "b1".into(), Some(owner.clone())));
        let ver_before = signed_editor.version();
        signed_editor.execute(ref_editor::Command::Put { items: vec![node("signed1")] }).unwrap();
        let signed_update = signed_editor.updates_since(&ver_before).unwrap();

        // Wrong board_id fails signature verification.
        assert!(
            peer.import_updates_verified(&signed_update, |probe, before, after| {
                verify_changes(probe, before, after, &VerifyContext {
                    scope: Scope::Board,
                    board_id: "other-board",
                    sender_key: Some(owner.author_key_hex()),
                    seal_vv: None,
                    authorizer: &auth,
                })?;
                Ok(())
            })
            .is_err()
        );
        // Tampered commit message prefix fails even when sender holds edits_board.
        let mut tampered_editor = ref_editor::Editor::from_snapshot(&peer.snapshot().unwrap()).unwrap();
        let owner_hex = owner.author_key_hex().to_owned();
        tampered_editor.set_commit_hook(move |_, _| {
            Some(format_message(&owner_hex, 1, &"0".repeat(128)))
        });
        let ver_t = tampered_editor.version();
        tampered_editor.execute(ref_editor::Command::Put { items: vec![node("bad")] }).unwrap();
        let bad_update = tampered_editor.updates_since(&ver_t).unwrap();
        assert!(
            peer.import_updates_verified(&bad_update, |probe, before, after| {
                verify_changes(probe, before, after, &VerifyContext {
                    scope: Scope::Board,
                    board_id: "b1",
                    sender_key: Some(owner.author_key_hex()),
                    seal_vv: None,
                    authorizer: &auth,
                })?;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(peer.view().unwrap().items.len(), 1, "rejected batch must not mutate doc");

        // Valid signed update imports cleanly.
        peer.import_updates_verified(&signed_update, |probe, before, after| {
            verify_changes(probe, before, after, &VerifyContext {
                scope: Scope::Board,
                board_id: "b1",
                sender_key: Some(commenter.author_key_hex()),
                seal_vv: None,
                authorizer: &auth,
            })?;
            Ok(())
        })
        .unwrap();
        assert_eq!(peer.view().unwrap().items.len(), 2);
    }

    #[test]
    fn a_vouched_author_passes_itself_but_endorses_no_removed_writer_s_change() {
        let removed = Arc::new(SigningKeySigner::new(key(11), 1));
        let vouched = Arc::new(SigningKeySigner::new(key(12), 99));
        let base = ref_editor::Editor::new("b3", "Board").unwrap();
        let (base_snap, base_ver) = (base.snapshot().unwrap(), base.version());
        // The removed writer edits claiming its old revision; a vouched author claims a huge one and builds on it.
        let mut late = ref_editor::Editor::from_snapshot(&base_snap).unwrap();
        late.set_commit_hook(make_pre_commit_hook(Scope::Board, "b3".into(), Some(removed.clone())));
        late.execute(ref_editor::Command::Put { items: vec![node("late")] }).unwrap();
        let late_snap = late.snapshot().unwrap();
        let mut doc = ref_editor::Editor::from_snapshot(&late_snap).unwrap();
        doc.set_commit_hook(make_pre_commit_hook(Scope::Board, "b3".into(), Some(vouched.clone())));
        let mid = doc.version();
        doc.execute(ref_editor::Command::Put { items: vec![node("new")] }).unwrap();
        let mut auth = MockAuth::default();
        auth.vouched.insert(vouched.author_key_hex().into());
        auth.unknown_history_revs.insert(1);
        let import = |bytes: &[u8], from: &[u8]| {
            let mut receiver = ref_editor::Editor::from_snapshot(from).unwrap();
            receiver.import_updates_verified(bytes, |probe, before, after| {
                verify_changes(probe, before, after, &VerifyContext {
                    scope: Scope::Board, board_id: "b3", sender_key: None, seal_vv: None, authorizer: &auth,
                }).map(|_| ())
            }).map(|_| ())
        };
        assert!(import(&doc.updates_since(&base_ver).unwrap(), &base_snap).is_err(), "the removed writer's edit stays out");
        // Where the removed writer's edit is already, the vouched author's own change passes.
        assert!(import(&doc.updates_since(&mid).unwrap(), &late_snap).is_ok());
    }

    #[test]
    fn removed_writer_pre_removal_endorsed_passes_while_unendorsed_forgeries_fail() {
        let owner = Arc::new(SigningKeySigner::new(key(10), 2));
        let removed = Arc::new(SigningKeySigner::new(key(11), 1));

        let mut base = ref_editor::Editor::new("b2", "Board").unwrap();
        let base_snap = base.snapshot().unwrap();
        let base_ver = base.version();

        // Removed writer made a commit at rev 1.
        let mut writer_doc = ref_editor::Editor::from_snapshot(&base_snap).unwrap();
        writer_doc.set_commit_hook(make_pre_commit_hook(Scope::Board, "b2".into(), Some(removed.clone())));
        writer_doc.execute(ref_editor::Command::Put { items: vec![node("pre")] }).unwrap();
        let pre_update = writer_doc.updates_since(&base_ver).unwrap();

        // Current auth at rev 2 has removed `removed`, keeping only `owner`.
        let mut auth_with_history = MockAuth::default();
        auth_with_history.add_editor(owner.author_key_hex());
        auth_with_history.history.insert((removed.author_key_hex().into(), 1), Some((true, true)));

        // Un-endorsed commit claiming old rev 1 is REJECTED (blocks post-removal offline forgery).
        let mut receiver = ref_editor::Editor::from_snapshot(&base_snap).unwrap();
        assert!(
            receiver
                .import_updates_verified(&pre_update, |probe, before, after| {
                    verify_changes(probe, before, after, &VerifyContext {
                        scope: Scope::Board,
                        board_id: "b2",
                        sender_key: Some(owner.author_key_hex()),
                        seal_vv: None,
                        authorizer: &auth_with_history,
                    })?;
                    Ok(())
                })
                .is_err()
        );

        // Owner endorses the tip on writer removal -> pre-removal commit is ACCEPTED by both peers with
        // history AND brand-new joiners without `log.json` (`None` history).
        let mut owner_doc = ref_editor::Editor::from_snapshot(&base_snap).unwrap();
        owner_doc.import_updates(&pre_update).unwrap();
        owner_doc.set_commit_hook(make_pre_commit_hook(Scope::Board, "b2".into(), Some(owner.clone())));
        owner_doc.endorse("rev-2").unwrap();
        let endorsed_bundle = owner_doc.updates_since(&base_ver).unwrap();

        let mut new_joiner_auth = MockAuth::default();
        new_joiner_auth.add_editor(owner.author_key_hex());
        new_joiner_auth.unknown_history_revs.insert(1);

        let mut joiner = ref_editor::Editor::from_snapshot(&base_snap).unwrap();
        joiner
            .import_updates_verified(&endorsed_bundle, |probe, before, after| {
                verify_changes(probe, before, after, &VerifyContext {
                    scope: Scope::Board,
                    board_id: "b2",
                    sender_key: Some(owner.author_key_hex()),
                    seal_vv: None,
                    authorizer: &new_joiner_auth,
                })?;
                Ok(())
            })
            .unwrap();
        assert_eq!(joiner.view().unwrap().items.len(), 1);

        // If history explicitly proves the author lacked scope at rev 1, even an endorsed commit fails.
        let mut deny_history = MockAuth::default();
        deny_history.add_editor(owner.author_key_hex());
        deny_history.history.insert((removed.author_key_hex().into(), 1), Some((false, false)));
        let mut strict_peer = ref_editor::Editor::from_snapshot(&base_snap).unwrap();
        assert!(
            strict_peer
                .import_updates_verified(&endorsed_bundle, |probe, before, after| {
                    verify_changes(probe, before, after, &VerifyContext {
                        scope: Scope::Board,
                        board_id: "b2",
                        sender_key: Some(owner.author_key_hex()),
                        seal_vv: None,
                        authorizer: &deny_history,
                    })?;
                    Ok(())
                })
                .is_err()
        );

        // Authorized full snapshot `seal_vv` also covers pre-removal signed changes.
        let snap = writer_doc.snapshot().unwrap();
        let seal_vv = writer_doc.oplog_vv();
        base.merge_verified(&snap, |probe, before, after| {
            verify_changes(probe, before, after, &VerifyContext {
                scope: Scope::Board,
                board_id: "b2",
                sender_key: None,
                seal_vv: Some(&seal_vv),
                authorizer: &new_joiner_auth,
            })?;
            Ok(())
        })
        .unwrap();
        assert_eq!(base.view().unwrap().items.len(), 1);
    }

    #[test]
    fn unsigned_comments_doc_change_is_always_rejected() {
        let owner = Arc::new(SigningKeySigner::new(key(20), 1));
        let mut auth = MockAuth::default();
        auth.add_editor(owner.author_key_hex());

        let doc = LoroDoc::new();
        doc.set_change_merge_interval(-1);
        let before = doc.oplog_vv();
        doc.get_map("meta").insert("board", "b3").unwrap();
        doc.commit();
        let after = doc.oplog_vv();

        let err = verify_changes(&doc, &before, &after, &VerifyContext {
            scope: Scope::Comments,
            board_id: "b3",
            sender_key: Some(owner.author_key_hex()),
            seal_vv: Some(&after),
            authorizer: &auth,
        })
        .unwrap_err();
        assert!(err.to_string().contains("Unsigned change rejected"));
    }

    #[test]
    fn rejects_shallow_state_only_and_partial_counter_coverage() {
        let owner = Arc::new(SigningKeySigner::new(key(21), 1));
        let mut auth = MockAuth::default();
        auth.add_editor(owner.author_key_hex());

        let doc = LoroDoc::new();
        doc.set_change_merge_interval(-1);
        doc.set_peer_id(1).unwrap();
        doc.get_map("meta").insert("board", "b4").unwrap();
        doc.commit();
        let f_mid = doc.oplog_frontiers();
        doc.get_map("threads").insert("k", "v").unwrap();
        doc.commit();

        // Shallow snapshot pruned before `f_mid`: `probe.is_shallow()` is true and counter 0 is missing.
        let shallow_bytes = doc.export(loro::ExportMode::shallow_snapshot(&f_mid)).unwrap();
        let shallow_doc = LoroDoc::new();
        shallow_doc.set_change_merge_interval(-1);
        shallow_doc.import(&shallow_bytes).unwrap();
        assert!(shallow_doc.is_shallow());
        let empty_vv = VersionVector::new();
        let full_vv = shallow_doc.oplog_vv();
        assert!(
            verify_changes(&shallow_doc, &empty_vv, &full_vv, &VerifyContext {
                scope: Scope::Board,
                board_id: "b4",
                sender_key: Some(owner.author_key_hex()),
                seal_vv: Some(&full_vv),
                authorizer: &auth,
            })
            .is_err()
        );
        // `collect_new_changes` directly rejects missing pruned counters even on a shallow doc.
        assert!(collect_new_changes(&shallow_doc, &empty_vv, &full_vv).is_err());

        // State-only snapshot is also rejected.
        let state_only_bytes = doc.export(loro::ExportMode::state_only(None)).unwrap();
        let state_doc = LoroDoc::new();
        state_doc.set_change_merge_interval(-1);
        state_doc.import(&state_only_bytes).unwrap();
        let state_vv = state_doc.oplog_vv();
        assert!(
            verify_changes(&state_doc, &empty_vv, &state_vv, &VerifyContext {
                scope: Scope::Board,
                board_id: "b4",
                sender_key: Some(owner.author_key_hex()),
                seal_vv: Some(&state_vv),
                authorizer: &auth,
            })
            .is_err()
        );

        // Even on a non-shallow doc, requesting an unbacked counter range fails contiguous coverage.
        let mut over_vv = doc.oplog_vv();
        let cur = over_vv.get(&1).copied().unwrap_or(0);
        over_vv.insert(1, cur + 5);
        assert!(collect_new_changes(&doc, &empty_vv, &over_vv).is_err());
    }
}
