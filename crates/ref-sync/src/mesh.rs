//! Pure decision logic for guest-to-guest mesh sessions (spec `docs/specs/2026-11-23-guest-mesh.md`).
//!
//! No iroh I/O lives here: node ids are plain `[u8; 32]` bytes and time comes from
//! [`crate::rt::Instant`] so everything compiles identically on native and wasm32.

use crate::rt::Instant;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub(crate) type Id = [u8; 32];

/// One advertised peer in `Ctrl::Peers` (33 bytes on the wire).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerEntry {
    pub id: [u8; 32],
    pub flags: u8,
}

/// Set when the advertised peer showed `CAP_RELAY_ONLY` (e.g. a browser endpoint).
pub const FLAG_RELAY_ONLY: u8 = 1;

pub(crate) const MESH_SETTLE: Duration = Duration::from_secs(2);
pub(crate) const MESH_GRACE: Duration = Duration::from_secs(3);
pub(crate) const MESH_MAX: usize = 16;
pub(crate) const MESH_LIST_MAX: usize = 64;
pub(crate) const MESH_FAILS: u32 = 4;
pub(crate) const MESH_RETRY_SLOW: Duration = Duration::from_secs(60);
pub(crate) const REVOKE_LINGER: Duration = Duration::from_secs(2);
pub(crate) const BLOB_MEMBER_WAIT: Duration = Duration::from_secs(5);

/// `blake3("miref-cap:" + name)[..16]` (e.g. `"mesh-1"`, `"relay-only-1"`).
pub(crate) fn cap_tag(name: &str) -> [u8; 16] {
    let h = blake3::hash(format!("miref-cap:{name}").as_bytes());
    let mut t = [0u8; 16];
    t.copy_from_slice(&h.as_bytes()[..16]);
    t
}

/// Which WebRTC stack a node offers. Roles choose a transport and never grant access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RtcRole {
    Web,
    Native,
}

pub(crate) fn cap_rtc_web() -> [u8; 16] {
    cap_tag("rtc-web-1")
}

pub(crate) fn cap_rtc_native() -> [u8; 16] {
    cap_tag("rtc-native-1")
}

/// The one RTC tag to add to our `Hello`: only when WebRTC is enabled and supported on this build.
pub(crate) fn rtc_hello_tag(enabled: bool, supported: bool, role: RtcRole) -> Option<[u8; 16]> {
    (enabled && supported).then(|| match role {
        RtcRole::Web => cap_rtc_web(),
        RtcRole::Native => cap_rtc_native(),
    })
}

/// The peer's RTC role from its `Hello` tags. Exactly one role is valid: none or both mean no RTC.
pub(crate) fn rtc_peer_role(tags: &[[u8; 16]]) -> Option<RtcRole> {
    match (tags.contains(&cap_rtc_web()), tags.contains(&cap_rtc_native())) {
        (true, false) => Some(RtcRole::Web),
        (false, true) => Some(RtcRole::Native),
        _ => None,
    }
}

/// A pair can upgrade when at least one side is a web build (desktop pairs are v2).
pub(crate) fn rtc_pair_ok(local: RtcRole, remote: RtcRole) -> bool {
    local == RtcRole::Web || remote == RtcRole::Web
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub enabled: bool,
    pub native_pairs: bool,
    pub relay_only: bool,
}

impl Policy {
    /// wasm32: enabled, relay_only. Native: enabled unless `MIREF_MESH=0`;
    /// `native_pairs` unless `MIREF_MESH_NATIVE=0` (owner decision 23/11: option A).
    pub(crate) fn from_env() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Self { enabled: true, native_pairs: false, relay_only: true }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mesh = std::env::var("MIREF_MESH").ok();
            let native = std::env::var("MIREF_MESH_NATIVE").ok();
            Self::from_vars(mesh.as_deref(), native.as_deref())
        }
    }

    /// Native policy from the values of `MIREF_MESH` and `MIREF_MESH_NATIVE`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn from_vars(mesh: Option<&str>, native: Option<&str>) -> Self {
        Self { enabled: mesh != Some("0"), native_pairs: native != Some("0"), relay_only: false }
    }
}

/// What a hub knows about one confirmed peer on one board (spec 6.1).
pub(crate) struct Confirmed {
    pub id: Id,
    pub mesh: bool,
    pub relay_only: bool,
    pub since: Instant,
    pub has_version: bool,
    pub ticket: bool,
}

fn xor_dist(a: &Id, b: &Id) -> Id {
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = a[i] ^ b[i];
    }
    out
}

pub(crate) fn settled(p: &Confirmed, now: Instant) -> bool {
    p.has_version && now.saturating_duration_since(p.since) >= MESH_SETTLE
}

/// The `Peers` list that withdraws an earlier one: the recipient's own id.
pub(crate) fn withdraw(to: &Id) -> Vec<PeerEntry> {
    vec![PeerEntry { id: *to, flags: 0 }]
}

/// `None` = `to` is not a recipient. `Some(list)` = the list to send (may be empty),
/// nearest `MESH_LIST_MAX` by XOR distance to `to`.
pub(crate) fn advert(to: &Confirmed, all: &[Confirmed], now: Instant) -> Option<Vec<PeerEntry>> {
    if !to.mesh || to.ticket || !settled(to, now) {
        return None;
    }
    let mut list: Vec<PeerEntry> = all
        .iter()
        .filter(|x| x.id != to.id && x.mesh && !x.ticket && settled(x, now))
        .map(|x| PeerEntry {
            id: x.id,
            flags: if x.relay_only { FLAG_RELAY_ONLY } else { 0 },
        })
        .collect();
    list.sort_unstable_by_key(|e| xor_dist(&e.id, &to.id));
    list.truncate(MESH_LIST_MAX);
    Some(list)
}

/// Lists a leaf holds: board -> advertiser -> entries (spec 6.2).
#[derive(Default)]
pub(crate) struct Lists {
    boards: HashMap<String, HashMap<Id, Vec<PeerEntry>>>,
}

impl Lists {
    /// Store `from`'s list for `board`. A list that names the recipient itself
    /// withdraws `from`'s list instead (a hub never lists the recipient, so it sends
    /// `[me]` when this node stops being its recipient, e.g. after a promotion).
    pub(crate) fn accept(&mut self, board: &str, from: Id, me: Id, mut entries: Vec<PeerEntry>) {
        if entries.iter().any(|e| e.id == me) {
            self.drop_advertiser(Some(board), &from);
            return;
        }
        entries.truncate(MESH_LIST_MAX);
        self.boards.entry(board.to_owned()).or_default().insert(from, entries);
    }

    pub(crate) fn drop_advertiser(&mut self, board: Option<&str>, from: &Id) {
        match board {
            Some(b) => {
                if let Some(advs) = self.boards.get_mut(b) {
                    advs.remove(from);
                    if advs.is_empty() {
                        self.boards.remove(b);
                    }
                }
            }
            None => {
                for advs in self.boards.values_mut() {
                    advs.remove(from);
                }
                self.boards.retain(|_, advs| !advs.is_empty());
            }
        }
    }

    pub(crate) fn drop_board(&mut self, board: &str) {
        self.boards.remove(board);
    }

    pub(crate) fn is_leaf(&self, board: &str) -> bool {
        self.boards.get(board).is_some_and(|advs| !advs.is_empty())
    }

    /// Listed ids for `board` with the OR of their flags, sorted by XOR distance to `me`.
    pub(crate) fn listed(&self, board: &str, me: &Id) -> Vec<PeerEntry> {
        let Some(advs) = self.boards.get(board) else {
            return Vec::new();
        };
        let mut merged: HashMap<Id, u8> = HashMap::new();
        for entries in advs.values() {
            for e in entries {
                if e.id != *me {
                    *merged.entry(e.id).or_default() |= e.flags;
                }
            }
        }
        let mut out: Vec<PeerEntry> = merged.into_iter().map(|(id, flags)| PeerEntry { id, flags }).collect();
        out.sort_unstable_by_key(|e| xor_dist(&e.id, me));
        out
    }
}

/// Spec 6.2 rules 2, 3, 5, 6 for one listed entry (rule 1 = it came from `listed`;
/// rules 4 and 7 are the caller's). `load` = mesh peers confirmed on the board +
/// mesh dials in flight for it + candidates already chosen for it in this pass;
/// false when `load >= MESH_MAX`.
pub(crate) fn may_dial(
    policy: &Policy,
    entry: &PeerEntry,
    allowed: Option<&HashSet<String>>,
    id_text: &str,
    my_version_empty: bool,
    load: usize,
) -> bool {
    if !policy.enabled || load >= MESH_MAX || my_version_empty {
        return false;
    }
    if !allowed.is_some_and(|set| set.contains(id_text)) {
        return false;
    }
    policy.relay_only || policy.native_pairs || (entry.flags & FLAG_RELAY_ONLY) != 0
}

/// Smaller id at once; larger id after `MESH_GRACE` of waiting.
pub(crate) fn my_turn(me: &Id, id: &Id, waiting_since: Instant, now: Instant) -> bool {
    me < id || now.saturating_duration_since(waiting_since) >= MESH_GRACE
}

/// Backoff gate for a mesh-only candidate: after `MESH_FAILS` failures,
/// `MESH_RETRY_SLOW` since the last one.
pub(crate) fn retry_ok(failures: u32, last_failure: Option<Instant>, now: Instant) -> bool {
    if failures < MESH_FAILS {
        return true;
    }
    last_failure.is_none_or(|t| now.saturating_duration_since(t) >= MESH_RETRY_SLOW)
}

/// Rules L1 and L2 apply: leaf on the board and a ticket peer confirmed there.
pub(crate) fn members_first(is_leaf: bool, ticket_peer_confirmed: bool) -> bool {
    is_leaf && ticket_peer_confirmed
}

/// Rule L1 for one possible source. `preferred` = ticket peer, or seen on the LAN
/// beacon. `held_for` = how long this blob has had only non-preferred sources
/// (`None` = not held yet). True when `!members_first`, or `preferred`, or
/// `held_for >= BLOB_MEMBER_WAIT`.
pub(crate) fn blob_source_ok(members_first: bool, preferred: bool, held_for: Option<Duration>) -> bool {
    !members_first || preferred || held_for.is_some_and(|d| d >= BLOB_MEMBER_WAIT)
}

/// Spec 6.5: the connection shares nothing any more. True when mesh is on, the
/// peer was confirmed on some board earlier on this connection, is confirmed on
/// none now, and is not a ticket peer of any joined board. With `MIREF_MESH=0`
/// nothing is closed, like an old owner.
pub(crate) fn idle(enabled: bool, ever_confirmed: bool, confirmed_boards: usize, ticket_anywhere: bool) -> bool {
    enabled && ever_confirmed && confirmed_boards == 0 && !ticket_anywhere
}

/// How long a mesh-dialled connection may stay unconfirmed on every board.
pub(crate) fn mesh_confirm_limit(dial_timeout: Duration) -> Duration {
    MESH_GRACE + dial_timeout
}

/// A connection this node opened by a mesh dial (`mesh_opened`) that was never
/// confirmed on a board within `limit` shares nothing: close it, unless the peer
/// is a ticket or LAN beacon peer (`kept`).
pub(crate) fn stale_mesh_dial(
    ever_confirmed: bool,
    mesh_opened: Option<Instant>,
    kept: bool,
    limit: Duration,
    now: Instant,
) -> bool {
    !ever_confirmed && !kept && mesh_opened.is_some_and(|t| now.saturating_duration_since(t) >= limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> Id {
        let mut out = [0u8; 32];
        out[0] = n;
        out
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn peer(id: Id, since: Instant) -> Confirmed {
        Confirmed { id, mesh: true, relay_only: false, since, has_version: true, ticket: false }
    }

    #[test]
    fn rtc_tags_gate_on_flag_and_need_exactly_one_role_with_a_web_side() {
        let (web, native) = (cap_rtc_web(), cap_rtc_native());
        assert_ne!(web, native);
        assert_ne!(web, cap_tag("relay-only-1"));
        assert_eq!(rtc_hello_tag(true, true, RtcRole::Web), Some(web));
        assert_eq!(rtc_hello_tag(true, true, RtcRole::Native), Some(native));
        assert_eq!(rtc_hello_tag(false, true, RtcRole::Web), None, "flag off sends no tag");
        assert_eq!(rtc_hello_tag(true, false, RtcRole::Native), None, "unsupported build sends no tag");
        assert_eq!(rtc_peer_role(&[cap_tag("mesh-1"), web]), Some(RtcRole::Web));
        assert_eq!(rtc_peer_role(&[native]), Some(RtcRole::Native));
        assert_eq!(rtc_peer_role(&[web, native]), None, "two roles are invalid");
        assert_eq!(rtc_peer_role(&[cap_tag("mesh-1")]), None);
        assert!(rtc_pair_ok(RtcRole::Web, RtcRole::Web));
        assert!(rtc_pair_ok(RtcRole::Web, RtcRole::Native));
        assert!(rtc_pair_ok(RtcRole::Native, RtcRole::Web));
        assert!(!rtc_pair_ok(RtcRole::Native, RtcRole::Native));
    }

    #[test]
    fn cap_tags_are_stable_and_differ_from_board_tags() {
        let mesh = cap_tag("mesh-1");
        let relay = cap_tag("relay-only-1");
        assert_eq!(hex(&mesh), "dcee1eede663033c19755524d6ca853d");
        assert_eq!(hex(&relay), "927d1486d8267ee8abeaaacdaf35abc4");
        assert_ne!(mesh, relay);
        for cap in [mesh, relay] {
            assert_ne!(cap, crate::board_tag("miref-cap-mesh-1"));
            assert_ne!(cap, crate::board_tag("mesh-1"));
        }
    }

    #[test]
    fn a_hub_lists_settled_mesh_guests_only() {
        let t0 = Instant::now();
        let now = t0 + MESH_SETTLE;
        let to = peer(id(1), t0);

        let good_native = peer(id(2), t0);
        let good_web = Confirmed { relay_only: true, ..peer(id(3), t0) };
        let no_mesh = Confirmed { mesh: false, ..peer(id(4), t0) };
        let fresh = Confirmed { since: t0 + Duration::from_millis(1), ..peer(id(5), t0) };
        let empty_ver = Confirmed { has_version: false, ..peer(id(6), t0) };
        let ticket = Confirmed { ticket: true, ..peer(id(7), t0) };

        let all = [
            peer(id(1), t0),
            good_native,
            good_web,
            no_mesh,
            fresh,
            empty_ver,
            ticket,
        ];
        let list = advert(&to, &all, now).expect("settled mesh guest gets a list");
        assert_eq!(
            list,
            vec![
                PeerEntry { id: id(3), flags: FLAG_RELAY_ONLY },
                PeerEntry { id: id(2), flags: 0 },
            ]
        );
    }

    #[test]
    fn a_ticket_peer_or_unsettled_peer_gets_no_list() {
        let t0 = Instant::now();
        let now = t0 + MESH_SETTLE;
        let other = peer(id(9), t0);

        let ticket = Confirmed { ticket: true, ..peer(id(1), t0) };
        let no_mesh = Confirmed { mesh: false, ..peer(id(2), t0) };
        let fresh = Confirmed { since: t0 + Duration::from_millis(500), ..peer(id(3), t0) };
        let empty_ver = Confirmed { has_version: false, ..peer(id(4), t0) };

        for p in [&ticket, &no_mesh, &fresh, &empty_ver] {
            assert_eq!(advert(p, &[peer(id(9), t0)], now), None);
        }

        // Settled mesh guest alone on the board (ignoring itself and ticket peers) gets Some(vec![]).
        let alone = peer(id(5), t0);
        let member = Confirmed { ticket: true, ..peer(id(8), t0) };
        assert_eq!(advert(&alone, &[peer(id(5), t0), member], now), Some(vec![]));
        assert!(advert(&other, &[peer(id(9), t0)], now).is_some());
    }

    #[test]
    fn long_lists_keep_the_nearest_64() {
        let t0 = Instant::now();
        let now = t0 + MESH_SETTLE;
        let to = peer(id(0x5a), t0);
        let mut all = Vec::with_capacity(101);
        all.push(peer(to.id, t0));
        for n in 1u8..=100 {
            let mut x = [0u8; 32];
            x[0] = n.wrapping_mul(37);
            x[1] = n;
            all.push(peer(x, t0));
        }

        let list = advert(&to, &all, now).expect("list");
        assert_eq!(list.len(), MESH_LIST_MAX);

        let included: HashSet<Id> = list.iter().map(|e| e.id).collect();
        let max_included = list.iter().map(|e| xor_dist(&e.id, &to.id)).max().unwrap();
        for p in &all {
            if p.id != to.id && !included.contains(&p.id) {
                assert!(xor_dist(&p.id, &to.id) > max_included);
            }
        }
    }

    #[test]
    fn lists_replace_per_advertiser_and_go_with_it() {
        let mut lists = Lists::default();
        let me = id(1);
        let adv1 = id(10);
        let adv2 = id(20);
        let a = id(2);
        let b = id(3);
        let c = id(4);
        let d = id(5);

        assert!(!lists.is_leaf("b1"));
        lists.accept("b1", adv1, me, vec![]);
        assert!(lists.is_leaf("b1"));
        assert!(lists.listed("b1", &me).is_empty());

        // A second accept from the same advertiser replaces the first.
        lists.accept("b1", adv1, me, vec![PeerEntry { id: a, flags: 0 }, PeerEntry { id: b, flags: 0 }]);
        lists.accept(
            "b1",
            adv1,
            me,
            vec![PeerEntry { id: b, flags: 0 }, PeerEntry { id: c, flags: FLAG_RELAY_ONLY }],
        );
        assert_eq!(
            lists.listed("b1", &me),
            vec![PeerEntry { id: b, flags: 0 }, PeerEntry { id: c, flags: FLAG_RELAY_ONLY }]
        );

        // Two advertisers union with flags OR-ed, sorted by XOR distance to `me`.
        lists.accept(
            "b1",
            adv2,
            me,
            vec![PeerEntry { id: b, flags: FLAG_RELAY_ONLY }, PeerEntry { id: d, flags: 0 }],
        );
        assert_eq!(
            lists.listed("b1", &me),
            vec![
                PeerEntry { id: b, flags: FLAG_RELAY_ONLY },
                PeerEntry { id: d, flags: 0 },
                PeerEntry { id: c, flags: FLAG_RELAY_ONLY },
            ]
        );

        // Dropping one advertiser keeps the other; dropping all makes is_leaf false.
        lists.drop_advertiser(Some("b1"), &adv1);
        assert!(lists.is_leaf("b1"));
        assert_eq!(
            lists.listed("b1", &me),
            vec![PeerEntry { id: b, flags: FLAG_RELAY_ONLY }, PeerEntry { id: d, flags: 0 }]
        );
        lists.drop_advertiser(None, &adv2);
        assert!(!lists.is_leaf("b1"));
        assert!(lists.listed("b1", &me).is_empty());

        // drop_board clears only that board; 200 entries are cut to MESH_LIST_MAX (64).
        let huge: Vec<PeerEntry> = (0u8..200)
            .map(|i| {
                let mut x = [0u8; 32];
                x[0] = i.wrapping_add(2);
                x[1] = i;
                PeerEntry { id: x, flags: 0 }
            })
            .collect();
        lists.accept("b1", adv1, me, huge);
        lists.accept("b2", adv1, me, vec![PeerEntry { id: a, flags: 0 }]);
        assert_eq!(lists.listed("b1", &me).len(), MESH_LIST_MAX);
        lists.drop_board("b1");
        assert!(!lists.is_leaf("b1"));
        assert!(lists.is_leaf("b2"));
    }

    #[test]
    fn a_list_naming_the_recipient_withdraws_the_advertisers_list() {
        let mut lists = Lists::default();
        let (me, hub, other) = (id(1), id(10), id(20));
        lists.accept("b1", hub, me, vec![PeerEntry { id: id(2), flags: 0 }]);
        lists.accept("b1", other, me, vec![PeerEntry { id: id(3), flags: 0 }]);
        lists.accept("b1", hub, me, withdraw(&me));
        assert_eq!(lists.listed("b1", &me), vec![PeerEntry { id: id(3), flags: 0 }]);
        lists.accept("b1", other, me, withdraw(&me));
        assert!(!lists.is_leaf("b1"));
        // a normal hub list never names the recipient, so it is never read as a withdrawal
        let t0 = Instant::now();
        let all = [peer(id(1), t0), peer(id(2), t0)];
        assert!(!advert(&all[0], &all, t0 + MESH_SETTLE).unwrap().iter().any(|e| e.id == me));
    }

    #[test]
    fn candidates_need_the_allowed_set_a_version_and_room() {
        let policy = Policy { enabled: true, native_pairs: false, relay_only: true };
        let entry = PeerEntry { id: id(2), flags: 0 };
        let allowed: HashSet<String> = ["peer-2".into()].into_iter().collect();

        assert!(may_dial(&policy, &entry, Some(&allowed), "peer-2", false, MESH_MAX - 1));
        assert!(!may_dial(&policy, &entry, None, "peer-2", false, 0));
        assert!(!may_dial(&policy, &entry, Some(&allowed), "other", false, 0));
        assert!(!may_dial(&policy, &entry, Some(&allowed), "peer-2", true, 0));
        assert!(!may_dial(&policy, &entry, Some(&allowed), "peer-2", false, MESH_MAX));
        let disabled = Policy { enabled: false, ..policy };
        assert!(!may_dial(&disabled, &entry, Some(&allowed), "peer-2", false, 0));
    }

    #[test]
    fn native_pairs_wait_for_the_switch() {
        let allowed: HashSet<String> = ["p".into()].into_iter().collect();
        let native_entry = PeerEntry { id: id(2), flags: 0 };
        let web_entry = PeerEntry { id: id(2), flags: FLAG_RELAY_ONLY };

        let native = Policy { enabled: true, native_pairs: false, relay_only: false };
        let web = Policy { enabled: true, native_pairs: false, relay_only: true };
        let switched = Policy { enabled: true, native_pairs: true, relay_only: false };

        assert!(!may_dial(&native, &native_entry, Some(&allowed), "p", false, 0));
        assert!(may_dial(&native, &web_entry, Some(&allowed), "p", false, 0));
        assert!(may_dial(&web, &native_entry, Some(&allowed), "p", false, 0));
        assert!(may_dial(&switched, &native_entry, Some(&allowed), "p", false, 0));
    }

    #[test]
    fn the_smaller_id_dials_first() {
        let t0 = Instant::now();
        let small = id(1);
        let big = id(2);

        assert!(my_turn(&small, &big, t0, t0));
        assert!(my_turn(&small, &big, t0, t0 + MESH_GRACE));
        assert!(!my_turn(&big, &small, t0, t0));
        assert!(!my_turn(&big, &small, t0, t0 + MESH_GRACE - Duration::from_millis(1)));
        assert!(my_turn(&big, &small, t0, t0 + MESH_GRACE));
    }

    #[test]
    fn four_failures_slow_a_candidate_down() {
        let t0 = Instant::now();
        for fails in 0..MESH_FAILS {
            assert!(retry_ok(fails, Some(t0), t0));
        }
        assert!(!retry_ok(MESH_FAILS, Some(t0), t0));
        assert!(!retry_ok(MESH_FAILS, Some(t0), t0 + MESH_RETRY_SLOW - Duration::from_secs(1)));
        assert!(retry_ok(MESH_FAILS, Some(t0), t0 + MESH_RETRY_SLOW));
        assert!(!retry_ok(MESH_FAILS + 3, Some(t0), t0 + MESH_RETRY_SLOW - Duration::from_secs(1)));
        assert!(retry_ok(MESH_FAILS + 3, Some(t0), t0 + MESH_RETRY_SLOW));
    }

    #[test]
    fn policy_reads_the_variables() {
        let p = |enabled, native_pairs| Policy { enabled, native_pairs, relay_only: false };
        assert_eq!(Policy::from_vars(None, None), p(true, true));
        assert_eq!(Policy::from_vars(Some("0"), None), p(false, true));
        assert_eq!(Policy::from_vars(Some("1"), Some("1")), p(true, true));
        assert_eq!(Policy::from_vars(None, Some("0")), p(true, false));
        assert_eq!(Policy::from_vars(Some("0"), Some("0")), p(false, false));
    }

    #[test]
    fn a_blob_waits_for_a_member_then_takes_any_source() {
        assert!(!members_first(false, false));
        assert!(!members_first(true, false));
        assert!(!members_first(false, true));
        assert!(members_first(true, true));

        assert!(blob_source_ok(false, false, None));
        assert!(blob_source_ok(true, true, None));
        assert!(!blob_source_ok(true, false, None));
        assert!(!blob_source_ok(true, false, Some(Duration::from_secs(4))));
        assert!(blob_source_ok(true, false, Some(Duration::from_secs(5))));
    }

    #[test]
    fn only_a_once_confirmed_peer_without_a_board_or_ticket_is_idle() {
        for enabled in [false, true] {
            for ever_confirmed in [false, true] {
                for confirmed_boards in [0usize, 1] {
                    for ticket_anywhere in [false, true] {
                        let expected = enabled && ever_confirmed && confirmed_boards == 0 && !ticket_anywhere;
                        assert_eq!(
                            idle(enabled, ever_confirmed, confirmed_boards, ticket_anywhere),
                            expected,
                            "on={enabled} ever={ever_confirmed} boards={confirmed_boards} ticket={ticket_anywhere}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_mesh_dial_never_confirmed_is_closed_after_the_limit() {
        let t0 = Instant::now();
        let limit = mesh_confirm_limit(Duration::from_secs(4));
        assert_eq!(limit, Duration::from_secs(7));
        let late = t0 + limit;
        assert!(!stale_mesh_dial(false, Some(t0), false, limit, late - Duration::from_millis(1)));
        assert!(stale_mesh_dial(false, Some(t0), false, limit, late));
        // confirmed once (the idle rule takes over), a ticket/beacon peer, or not a mesh dial
        assert!(!stale_mesh_dial(true, Some(t0), false, limit, late));
        assert!(!stale_mesh_dial(false, Some(t0), true, limit, late));
        assert!(!stale_mesh_dial(false, None, false, limit, late));
    }
}
