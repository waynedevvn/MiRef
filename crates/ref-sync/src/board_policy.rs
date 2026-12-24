//! Per-board relay policy for the one shared sync endpoint.
//!
//! The desktop keeps a single [`SyncHandle`](crate::SyncHandle) (one `sync/node.key` identity) for
//! every window and tab (`docs/plans/2026-11-27-tabs.md` §3), so the relay choice belongs to the
//! board, not to the node: a LAN-only board never names a relay in its ticket or in the LAN beacon,
//! dials only local-network addresses and exchanges joins, documents or blobs only over a LAN
//! path. Internet boards share the same endpoint; its relay map is expanded only after an off-side
//! preflight proved each custom relay, and shrunk back to none only while no LAN peer is connected.
//!
//! Nothing here does I/O: the node actor owns the endpoint calls, this module only decides.

use crate::rt::Instant;
use iroh::{EndpointAddr, RelayUrl, TransportAddr};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::IpAddr;
use std::time::Duration;

/// How long a custom relay that failed its preflight waits before it is probed again.
pub const RELAY_RETRY: Duration = Duration::from_secs(30);

/// How the peers of one board meet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BoardRelay {
    /// LAN only: tickets and beacons carry local addresses, and traffic uses a local-network path.
    /// The default for a board without a setting.
    #[default]
    LanOnly,
    /// The n0 public relay set (the Internet default).
    N0,
    /// One custom relay URL.
    Custom(RelayUrl),
}

impl BoardRelay {
    /// None or empty is LAN only. The n0 aliases and public relay URLs select the n0 set.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else { return Ok(Self::LanOnly) };
        if raw.eq_ignore_ascii_case("n0") || raw.eq_ignore_ascii_case("default") {
            return Ok(Self::N0);
        }
        let url = raw.parse::<RelayUrl>().map_err(|e| format!("bad relay url {raw}: {e}"))?;
        // Older board settings can contain a regional n0 URL. Keep these out of the
        // custom relay plan, whose inserts and removals would modify the shared n0 map.
        Ok(if is_n0_relay(&url) { Self::N0 } else { Self::Custom(url) })
    }

    pub fn is_lan_only(&self) -> bool {
        matches!(self, Self::LanOnly)
    }

    pub fn custom(&self) -> Option<&RelayUrl> {
        match self {
            Self::Custom(url) => Some(url),
            _ => None,
        }
    }
}

/// The relay setting of every board on this node, plus the node-wide default that a board without
/// an explicit setting follows (the single-board desktop and web path today).
#[derive(Clone, Debug)]
pub struct BoardPolicies {
    default: BoardRelay,
    boards: HashMap<String, BoardRelay>,
}

impl BoardPolicies {
    pub fn new(default: BoardRelay) -> Self {
        Self { default, boards: HashMap::new() }
    }

    pub fn default_relay(&self) -> &BoardRelay {
        &self.default
    }

    /// Relay setting `board` follows (its own, or the node default).
    pub fn get(&self, board: &str) -> BoardRelay {
        self.boards.get(board).cloned().unwrap_or_else(|| self.default.clone())
    }

    /// Set `board`'s own relay setting; `true` when the effective setting changed.
    pub fn set(&mut self, board: &str, relay: BoardRelay) -> bool {
        let changed = self.get(board) != relay;
        self.boards.insert(board.to_owned(), relay);
        changed
    }

    /// Forget `board`'s own setting (it follows the node default again).
    pub fn remove(&mut self, board: &str) -> Option<BoardRelay> {
        self.boards.remove(board)
    }

    pub fn is_lan_only(&self, board: &str) -> bool {
        self.get(board).is_lan_only()
    }

    /// Relays the shared endpoint needs while `active` boards are joined: an internet board's relay,
    /// nothing for LAN-only boards.
    pub fn relay_plan<'a>(&self, active: impl IntoIterator<Item = &'a str>) -> RelayPlan {
        let mut plan = RelayPlan::default();
        for board in active {
            match self.get(board) {
                BoardRelay::LanOnly => {}
                BoardRelay::N0 => plan.n0 = true,
                BoardRelay::Custom(url) => {
                    plan.custom.insert(url);
                }
            }
        }
        plan
    }

    /// Active boards whose own relay setting is `url` (the boards a failed preflight fails).
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub fn boards_with_relay<'a>(&'a self, active: impl IntoIterator<Item = &'a str>, url: &RelayUrl) -> Vec<&'a str> {
        active.into_iter().filter(|board| self.get(board).custom() == Some(url)).collect()
    }

    /// Endpoint address a ticket for `board` carries: no relay URL at all for a LAN-only board, the
    /// board's own custom relay once it is on the endpoint, else the endpoint's home relay.
    pub fn ticket_addr(&self, board: &str, addr: EndpointAddr, home: Option<&RelayUrl>, ready: impl Fn(&RelayUrl) -> bool) -> EndpointAddr {
        ticket_addr(&self.get(board), addr, home, ready)
    }
}

/// Whether `url` belongs to iroh's built-in n0 public relay set (never a custom relay).
pub fn is_n0_relay(url: &RelayUrl) -> bool {
    if url.host_str().is_some_and(|host| {
        host.strip_suffix('.').unwrap_or(host).ends_with(".relay.n0.iroh.link")
    }) {
        return true;
    }
    static N0_URLS: std::sync::LazyLock<HashSet<RelayUrl>> = std::sync::LazyLock::new(|| {
        iroh::endpoint::default_relay_mode()
            .relay_map()
            .relays::<Vec<_>>()
            .into_iter()
            .map(|cfg| cfg.url.clone())
            .collect()
    });
    N0_URLS.contains(url)
}

/// A LAN beacon (`publish_beacon`) never carries a relay URL, whatever the endpoint's relay map is.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub fn beacon_addr(addr: EndpointAddr) -> EndpointAddr {
    lan_addr(addr)
}

/// Address a ticket carries for `policy`; `ready` says whether a custom relay is on the endpoint.
pub fn ticket_addr(policy: &BoardRelay, addr: EndpointAddr, home: Option<&RelayUrl>, ready: impl Fn(&RelayUrl) -> bool) -> EndpointAddr {
    match policy {
        BoardRelay::LanOnly => lan_addr(addr),
        BoardRelay::N0 => {
            let mut n0_addr = addr;
            n0_addr.addrs.retain(|a| match a {
                iroh::TransportAddr::Ip(_) => true,
                iroh::TransportAddr::Relay(url) => is_n0_relay(url),
                _ => false,
            });
            let n0_home = home.filter(|url| is_n0_relay(url));
            crate::with_relay(n0_addr, n0_home)
        }
        BoardRelay::Custom(url) if ready(url) => strip_relays(addr).with_relay_url(url.clone()),
        BoardRelay::Custom(_) => strip_relays(addr),
    }
}

/// Address to dial for a board. A LAN-only board keeps local IP addresses only and never dials a
/// bare node id (its LAN beacon supplies the address). Custom relays must be installed locally
/// before dialing so an early attempt cannot delay the dial once the relay is ready.
pub fn dial_addr(
    policy: &BoardRelay,
    addr: &EndpointAddr,
    relay_ready: impl Fn(&RelayUrl) -> bool,
) -> Option<EndpointAddr> {
    match policy {
        BoardRelay::LanOnly => {
            let local = lan_addr(addr.clone());
            (!local.is_empty()).then_some(local)
        }
        BoardRelay::N0 => Some(ticket_addr(policy, addr.clone(), None, relay_ready)),
        BoardRelay::Custom(url) => relay_ready(url).then(|| strip_relays(addr.clone()).with_relay_url(url.clone())),
    }
}

/// Internet boards can use any path. LAN-only boards require a local-network path.
pub fn path_allows(policy: &BoardRelay, lan: bool) -> bool {
    !policy.is_lan_only() || lan
}

/// Relays the shared endpoint must have for a set of active boards.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayPlan {
    /// custom relays of active internet boards
    pub custom: BTreeSet<RelayUrl>,
    /// the n0 public set is needed
    pub n0: bool,
}

impl RelayPlan {
    pub fn from_relay(relay: &BoardRelay) -> Self {
        let mut plan = Self::default();
        match relay {
            BoardRelay::LanOnly => {}
            BoardRelay::N0 => plan.n0 = true,
            BoardRelay::Custom(url) => {
                plan.custom.insert(url.clone());
            }
        }
        plan
    }

    pub fn is_empty(&self) -> bool {
        self.custom.is_empty() && !self.n0
    }
}

/// Relay map bookkeeping of the shared endpoint (no I/O): what is on the endpoint, what passed the
/// off-side preflight, what is being probed and what failed.
#[derive(Clone, Debug, Default)]
pub struct RelayBook {
    custom: BTreeSet<RelayUrl>,
    n0: bool,
    verified: HashSet<RelayUrl>,
    probing: HashSet<RelayUrl>,
    retry: HashMap<RelayUrl, Instant>,
}

impl RelayBook {
    /// The relay set the endpoint was bound with.
    pub fn from_default(default: &BoardRelay) -> Self {
        let mut book = Self::default();
        match default {
            BoardRelay::LanOnly => {}
            BoardRelay::N0 => book.n0 = true,
            BoardRelay::Custom(url) => {
                book.custom.insert(url.clone());
                book.verified.insert(url.clone());
            }
        }
        book
    }

    pub fn is_minimal(&self) -> bool {
        self.custom.is_empty() && !self.n0
    }

    pub fn has_custom(&self, url: &RelayUrl) -> bool {
        self.custom.contains(url)
    }

    pub fn has_n0(&self) -> bool {
        self.n0
    }

    #[cfg(test)]
    pub fn is_verified(&self, url: &RelayUrl) -> bool {
        self.verified.contains(url)
    }

    /// Whether `url` is currently part of the endpoint's active relay set (never a removed relay).
    pub fn allows_relay(&self, url: &RelayUrl) -> bool {
        self.custom.contains(url) || (self.n0 && is_n0_relay(url))
    }

    /// Reset the installed relay set after an endpoint rebind while preserving preflight history
    /// (`verified`, `probing`, `retry`) so active custom relays are re-added without re-probing.
    pub fn reset_endpoint(&mut self, n0: bool, custom: Option<RelayUrl>) {
        self.n0 = n0;
        self.custom.clear();
        if let Some(url) = custom {
            self.custom.insert(url.clone());
            self.verified.insert(url);
        }
    }

    /// Custom relays of `plan` to preflight now: not on the endpoint, not being probed, not in a
    /// retry wait.
    pub fn probes(&self, plan: &RelayPlan, now: Instant) -> Vec<RelayUrl> {
        plan.custom
            .iter()
            .filter(|url| {
                !self.custom.contains(*url)
                    && !self.verified.contains(*url)
                    && !self.probing.contains(*url)
                    && self.retry.get(*url).is_none_or(|at| *at <= now)
            })
            .cloned()
            .collect()
    }

    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub fn start_probe(&mut self, url: &RelayUrl) {
        self.probing.insert(url.clone());
    }

    #[cfg(test)]
    pub fn is_probing(&self, url: &RelayUrl) -> bool {
        self.probing.contains(url)
    }

    /// Relay map entries to add: verified custom relays of the plan not on the endpoint yet, and
    /// the n0 set when an active board needs it.
    pub fn additions(&self, plan: &RelayPlan) -> RelayPlan {
        RelayPlan {
            custom: plan.custom.iter().filter(|url| self.verified.contains(*url) && !self.custom.contains(*url)).cloned().collect(),
            n0: plan.n0 && !self.n0,
        }
    }

    pub fn mark_added(&mut self, added: &RelayPlan) {
        self.custom.extend(added.custom.iter().cloned());
        self.n0 |= added.n0;
    }

    /// Relay map entries the plan no longer needs.
    pub fn removals(&self, plan: &RelayPlan) -> RelayPlan {
        RelayPlan { custom: self.custom.difference(&plan.custom).cloned().collect(), n0: self.n0 && !plan.n0 }
    }

    pub fn mark_removed(&mut self, removed: &RelayPlan) {
        for url in &removed.custom {
            self.custom.remove(url);
        }
        if removed.n0 {
            self.n0 = false;
        }
    }

    /// Record one preflight result: `ok` puts the relay on the endpoint on the next pass, a failure
    /// holds it back for [`RELAY_RETRY`].
    pub fn probed(&mut self, url: &RelayUrl, ok: bool, now: Instant) {
        self.probing.remove(url);
        if ok {
            self.verified.insert(url.clone());
        } else {
            self.retry.insert(url.clone(), now + RELAY_RETRY);
        }
    }

    /// A user (re)requested this relay: probe it now instead of waiting out a failure.
    pub fn retry_now(&mut self, url: &RelayUrl) {
        self.retry.remove(url);
    }
}

/// Whether relays may be dropped now. A shrink re-advertises direct addresses and can restart the
/// net report, so it waits until no LAN peer is connected (the plan defers shrinking to none while
/// LAN peers are active).
pub fn may_shrink(lan_peers: usize) -> bool {
    lan_peers == 0
}

fn strip_relays(mut addr: EndpointAddr) -> EndpointAddr {
    addr.addrs.retain(|addr| addr.is_ip());
    addr
}

/// `addr` without the addresses in `wan`, as long as a relay is left to meet on.
pub fn without_public(mut addr: EndpointAddr, wan: &BTreeSet<std::net::SocketAddr>) -> EndpointAddr {
    if addr.relay_urls().next().is_some() {
        addr.addrs.retain(|a| !matches!(a, TransportAddr::Ip(ip) if wan.iter().any(|w| w.ip() == ip.ip().to_canonical())));
    }
    addr
}

fn lan_addr(mut addr: EndpointAddr) -> EndpointAddr {
    addr.addrs.retain(is_lan_addr);
    addr
}

pub fn is_lan_addr(addr: &TransportAddr) -> bool {
    let TransportAddr::Ip(addr) = addr else { return false };
    match addr.ip().to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback() || ip.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    fn id(n: u8) -> iroh::EndpointId {
        iroh::SecretKey::from_bytes(&[n; 32]).public()
    }

    fn relay(url: &str) -> RelayUrl {
        url.parse().unwrap()
    }

    fn n0_home() -> RelayUrl {
        iroh::endpoint::default_relay_mode()
            .relay_map()
            .relays::<Vec<_>>()
            .into_iter()
            .next()
            .expect("n0 default relay map is non-empty")
            .url
            .clone()
    }

    #[test]
    fn legacy_n0_settings_share_the_relay_plan_and_keep_the_ticket_route() {
        let mut policies = BoardPolicies::new(BoardRelay::N0);
        let active_endpoint = RelayBook::from_default(&BoardRelay::N0);
        for raw in ["https://aps1-1.relay.n0.iroh.link./", " https://USE1-1.relay.n0.iroh.link/\n"] {
            let policy = BoardRelay::parse(Some(raw)).unwrap();
            assert_eq!(policy, BoardRelay::N0);
            policies.set("legacy", policy.clone());
            let together = policies.relay_plan(["sibling", "legacy"]);
            assert!(together.n0 && together.custom.is_empty());
            assert!(active_endpoint.removals(&policies.relay_plan(["sibling"])).is_empty());

            let peer = EndpointAddr::new(id(7)).with_relay_url(relay(raw.trim()));
            assert_eq!(dial_addr(&policy, &peer, |_| false), Some(peer));
        }
    }

    fn ip(n: u8) -> SocketAddr {
        format!("192.168.1.{n}:55000").parse().unwrap()
    }

    fn direct() -> EndpointAddr {
        EndpointAddr::new(id(1)).with_ip_addr(ip(1))
    }

    #[test]
    fn a_ticket_from_several_lines_keeps_the_relay_and_drops_only_our_public_addresses() {
        let ip = |a: &str| TransportAddr::Ip(a.parse().unwrap());
        let wan: BTreeSet<SocketAddr> = ["198.51.100.1:7000", "203.0.113.9:7000"].iter().map(|a| a.parse().unwrap()).collect();
        let mut addr = EndpointAddr::new(id(1));
        addr.addrs.extend([ip("192.168.0.5:7000"), ip("198.51.100.1:7000"), ip("203.0.113.9:7000"), ip("100.64.0.1:7000")]);
        assert_eq!(without_public(addr.clone(), &wan), addr, "without a relay the addresses are all there is");
        let addr = addr.with_relay_url(relay("https://relay.example:8443"));
        let out = without_public(addr.clone(), &wan);
        assert_eq!(out.relay_urls().count(), 1);
        assert_eq!(out.addrs.iter().filter(|a| a.is_ip()).cloned().collect::<BTreeSet<_>>(), [ip("192.168.0.5:7000"), ip("100.64.0.1:7000")].into());
        assert_eq!(without_public(addr.clone(), &BTreeSet::new()), addr);
    }

    #[test]
    fn lan_addresses_exclude_public_and_carrier_nat_paths() {
        for (addr, expected) in [
            ("10.0.0.1:1", true),
            ("172.31.255.255:1", true),
            ("172.32.0.1:1", false),
            ("192.168.0.1:1", true),
            ("127.0.0.1:1", true),
            ("169.254.1.1:1", true),
            ("100.64.0.1:1", false),
            ("100.127.255.254:1", false),
            ("203.0.113.1:1", false),
            ("0.0.0.0:1", false),
            ("[::1]:1", true),
            ("[fe80::1%2]:1", true),
            ("[fc00::1]:1", true),
            ("[fdff::1]:1", true),
            ("[2606:4700::1]:1", false),
            ("[::ffff:192.168.0.1]:1", true),
            ("[::ffff:100.64.0.1]:1", false),
        ] {
            assert_eq!(is_lan_addr(&TransportAddr::Ip(addr.parse().unwrap())), expected, "{addr}");
        }
    }

    /// One node, one relay map, boards that must never meet: LAN-only boards keep their traffic on
    /// direct IP paths and their tickets/beacons clean while an internet board uses its relay.
    #[test]
    fn lan_and_relay_boards_coexist_on_one_endpoint_without_leaking() {
        let custom = relay("https://relay.miref.e18.us:8443");
        let mut policies = BoardPolicies::new(BoardRelay::LanOnly);
        policies.set("lan", BoardRelay::LanOnly);
        policies.set("net", BoardRelay::Custom(custom.clone()));
        policies.set("public", BoardRelay::N0);

        // Tickets: LAN-only strips the endpoint's relay, the custom board names only its relay,
        // the n0 board keeps (or gets) only an n0 relay and never leaks a sibling custom relay.
        let home = n0_home();
        assert!(is_n0_relay(&home));
        assert!(!is_n0_relay(&custom));
        let addr = EndpointAddr::new(id(2)).with_ip_addr(ip(2)).with_relay_url(home.clone());
        let lan = policies.ticket_addr("lan", addr.clone(), Some(&home), |_| true);
        assert_eq!(lan.relay_urls().count(), 0);
        assert_eq!(lan.ip_addrs().copied().collect::<Vec<_>>(), vec![ip(2)]);
        let net = policies.ticket_addr("net", addr.clone(), Some(&home), |url| url == &custom);
        assert_eq!(net.relay_urls().collect::<Vec<_>>(), vec![&custom]);
        assert_eq!(net.ip_addrs().copied().collect::<Vec<_>>(), vec![ip(2)]);
        assert_eq!(policies.ticket_addr("public", direct(), Some(&home), |_| true).relay_urls().collect::<Vec<_>>(), vec![&home]);
        // Even if iroh picked a sibling tab's custom relay as the endpoint home relay, an N0 ticket
        // strips the custom relay and only attaches an n0 fallback.
        let custom_home_addr = EndpointAddr::new(id(2)).with_ip_addr(ip(2)).with_relay_url(custom.clone());
        let n0_no_leak = policies.ticket_addr("public", custom_home_addr.clone(), Some(&custom), |_| true);
        assert_eq!(n0_no_leak.relay_urls().count(), 0);
        assert_eq!(n0_no_leak.ip_addrs().copied().collect::<Vec<_>>(), vec![ip(2)]);
        let n0_with_fallback = policies.ticket_addr("public", custom_home_addr, Some(&home), |_| true);
        assert_eq!(n0_with_fallback.relay_urls().collect::<Vec<_>>(), vec![&home]);
        // Before the custom relay is on the endpoint its board gets a LAN-only ticket, not a dead URL.
        assert_eq!(policies.ticket_addr("net", addr, Some(&home), |_| false).relay_urls().count(), 0);

        // The relay map only grows for internet boards.
        let plan = policies.relay_plan(["lan", "net", "public"]);
        assert_eq!(plan.custom.iter().collect::<Vec<_>>(), vec![&custom]);
        assert!(plan.n0);
        assert_eq!(policies.relay_plan(["lan"]), RelayPlan::default());
        assert_eq!(policies.relay_plan(["net"]), RelayPlan { custom: [custom.clone()].into(), n0: false });

        // Dials: LAN-only never leaves the LAN, even for an id that only has a relay address.
        let relay_only = EndpointAddr::new(id(3)).with_relay_url(home.clone());
        let wan_addr = EndpointAddr::new(id(3)).with_ip_addr("203.0.113.1:55000".parse().unwrap());
        let ready = |url: &RelayUrl| url == &custom;
        let custom_policy = policies.get("net");
        assert_eq!(dial_addr(&BoardRelay::LanOnly, &relay_only, ready), None);
        assert_eq!(dial_addr(&BoardRelay::LanOnly, &wan_addr, ready), None);
        assert_eq!(dial_addr(&BoardRelay::LanOnly, &direct(), ready).unwrap().relay_urls().count(), 0);
        let invite = EndpointAddr::new(id(3)).with_relay_url(custom.clone());
        assert_eq!(dial_addr(&custom_policy, &relay_only, ready), Some(invite.clone()));
        assert_eq!(dial_addr(&custom_policy, &invite, |_| false), None);
        assert_eq!(dial_addr(&custom_policy, &invite, ready), Some(invite));
        // A peer whose cached address only holds a stale LAN IP still gets the custom relay attached.
        let ip_plus_custom = dial_addr(&custom_policy, &direct(), ready).unwrap();
        assert_eq!(ip_plus_custom.ip_addrs().copied().collect::<Vec<_>>(), vec![ip(1)]);
        assert_eq!(ip_plus_custom.relay_urls().collect::<Vec<_>>(), vec![&custom]);
        let bare = EndpointAddr::new(id(4));
        assert_eq!(dial_addr(&BoardRelay::LanOnly, &bare, ready), None);
        assert_eq!(dial_addr(&custom_policy, &bare, ready).unwrap().relay_urls().next(), Some(&custom));
        assert_eq!(dial_addr(&BoardRelay::N0, &bare, ready), Some(bare));

        // Frames: a relay path carries only internet boards.
        assert!(!path_allows(&policies.get("lan"), false));
        assert!(path_allows(&policies.get("lan"), true));
        for board in ["net", "public"] {
            assert!(path_allows(&policies.get(board), false));
            assert!(path_allows(&policies.get(board), true));
        }

        // The LAN beacon never advertises a relay URL, even when every board is relayed.
        let beacon = beacon_addr(EndpointAddr::new(id(5)).with_ip_addr(ip(5)).with_relay_url(home));
        assert_eq!(beacon.relay_urls().count(), 0);
        assert_eq!(beacon.ip_addrs().copied().collect::<Vec<_>>(), vec![ip(5)]);
    }

    /// A custom relay that cannot be reached fails only the boards configured with it: its probe is
    /// backed off, its ticket stays LAN-only, and the other boards' relay set is untouched.
    #[test]
    fn an_unreachable_relay_only_fails_its_own_boards() {
        let bad = relay("https://dead.relay.invalid");
        let good = relay("https://relay.miref.e18.us:8443");
        let mut policies = BoardPolicies::new(BoardRelay::LanOnly);
        policies.set("a-lan", BoardRelay::LanOnly);
        policies.set("b-bad", BoardRelay::Custom(bad.clone()));
        policies.set("c-good", BoardRelay::Custom(good.clone()));
        policies.set("d-public", BoardRelay::N0);
        policies.set("shared", BoardRelay::Custom(bad.clone()));
        let active = ["a-lan", "b-bad", "c-good", "d-public", "shared"];

        let plan = policies.relay_plan(active);
        let t0 = Instant::now();
        let mut book = RelayBook::from_default(&BoardRelay::LanOnly);

        // Both custom relays are probed off-side before the endpoint joins either of them.
        let probes = book.probes(&plan, t0);
        assert_eq!(probes.len(), 2);
        for url in &probes {
            book.start_probe(url);
        }
        assert!(book.probes(&plan, t0).is_empty(), "a relay already being probed is not probed twice");
        // The n0 set needs no custom preflight; no custom relay is on the endpoint before one.
        let early = book.additions(&plan);
        assert!(early.custom.is_empty());
        assert!(early.n0);

        // The good relay passes: it is added (plus n0, because d-public is active) - not the bad one.
        book.probed(&good, true, t0);
        let added = book.additions(&plan);
        assert_eq!(added.custom.iter().collect::<Vec<_>>(), vec![&good]);
        assert!(added.n0);
        book.mark_added(&added);
        book.probed(&bad, false, t0);
        assert!(!book.custom.contains(&bad));
        assert_eq!(book.additions(&plan), RelayPlan::default(), "a failed relay is never added");

        // Only the boards that asked for the bad relay see the error; the others keep their relay.
        let failed = policies.boards_with_relay(active, &bad);
        assert_eq!(failed, vec!["b-bad", "shared"]);
        assert_eq!(policies.boards_with_relay(active, &good), vec!["c-good"]);
        assert!(policies.is_lan_only("a-lan"));
        assert_eq!(policies.get("d-public"), BoardRelay::N0);
        assert!(book.custom.contains(&good));

        // The failure is retried after its backoff, not on every pass.
        assert!(book.probes(&plan, t0 + Duration::from_secs(29)).iter().all(|url| url != &bad));
        assert!(book.probes(&plan, t0 + RELAY_RETRY).contains(&bad));
        // A user re-requesting the relay probes it at once instead of waiting.
        book.retry_now(&bad);
        assert!(book.probes(&plan, t0).contains(&bad));

        // Closing the good board removes its relay; the failure never touched the endpoint.
        let closed = book.removals(&RelayPlan::default());
        assert_eq!(closed.custom.iter().collect::<Vec<_>>(), vec![&good]);
        assert!(closed.n0);
    }

    /// A single board (desktop) and the web viewer have no per-board settings: their tickets must
    /// stay exactly as before - LAN-only strips relays, n0/custom embed them.
    #[test]
    fn single_board_and_web_tickets_follow_the_node_default() {
        let home = n0_home();
        let addr = EndpointAddr::new(id(7)).with_ip_addr(ip(7)).with_relay_url(home.clone());
        let board = "board-1";

        // syncConnection off: relay_url None -> LAN-only, no relay survives into the ticket.
        let lan = BoardPolicies::new(BoardRelay::parse(None).unwrap());
        assert_eq!(lan.default_relay(), &BoardRelay::LanOnly);
        let ticket = lan.ticket_addr(board, addr.clone(), Some(&home), |_| true);
        assert_eq!(ticket.relay_urls().count(), 0);
        assert_eq!(ticket, strip_relays(addr.clone()));

        // Internet with n0: the home relay the endpoint got is kept, as `SyncHandle::ticket` does.
        let n0 = BoardPolicies::new(BoardRelay::parse(Some("n0")).unwrap());
        let ticket = crate::encode_ticket(&n0.ticket_addr(board, direct(), Some(&home), |_| true));
        assert_eq!(crate::ticket_relay_url(&ticket).as_deref(), Some(home.as_str()));
        assert_eq!(n0.ticket_addr(board, addr.clone(), Some(&home), |_| true), crate::with_relay(addr.clone(), Some(&home)));

        // A custom relay (desktop setting or the web viewer's required relay) is embedded.
        for raw in ["https://relay.example.com", "http://127.0.0.1:3340"] {
            let policies = BoardPolicies::new(BoardRelay::parse(Some(raw)).unwrap());
            let url = relay(raw);
            let ticket = policies.ticket_addr(board, direct(), Some(&home), |url| url == &relay(raw));
            assert_eq!(ticket.relay_urls().collect::<Vec<_>>(), vec![&url]);
            // The web viewer's endpoint already has its relay: `ready` is true there.
            assert_eq!(policies.ticket_addr(board, direct(), None, |_| true).relay_urls().next(), Some(&url));
        }

        // An explicit board setting wins over the node default; clearing it follows the default again.
        let mut policies = BoardPolicies::new(BoardRelay::N0);
        assert!(policies.set(board, BoardRelay::LanOnly));
        assert!(!policies.set(board, BoardRelay::LanOnly), "setting the same relay twice is not a change");
        assert!(policies.is_lan_only(board));
        assert!(policies.remove(board).is_some());
        assert_eq!(policies.get(board), BoardRelay::N0);
        assert_eq!(BoardRelay::parse(Some("")), Ok(BoardRelay::LanOnly));
        assert_eq!(BoardRelay::parse(Some("default")), Ok(BoardRelay::N0));
        assert!(BoardRelay::parse(Some("not a url")).is_err());
    }

    /// The endpoint shrinks back to no relay only once the last LAN peer is gone.
    #[test]
    fn relay_shrink_waits_for_lan_peers() {
        assert!(!may_shrink(1));
        assert!(!may_shrink(3));
        assert!(may_shrink(0));

        let mut book = RelayBook::from_default(&BoardRelay::Custom(relay("https://relay.e18.us")));
        assert!(!book.is_minimal());
        let empty = RelayPlan::default();
        let removed = book.removals(&empty);
        assert!(!may_shrink(1), "a live LAN peer keeps the relay map as it is");
        assert_eq!(removed.custom.len(), 1);
        book.mark_removed(&removed);
        assert!(book.is_minimal());
    }

    /// Rebinding preserves verified custom relays so active boards are re-inserted without waiting
    /// for another preflight, and `BoardPolicies::set` always records explicit overrides.
    #[test]
    fn rebind_preserves_verified_relays_and_explicit_overrides_stick() {
        let custom = relay("https://relay.miref.e18.us:8443");
        let t0 = Instant::now();
        let mut book = RelayBook::from_default(&BoardRelay::LanOnly);
        let plan = RelayPlan::from_relay(&BoardRelay::Custom(custom.clone()));
        book.start_probe(&custom);
        book.probed(&custom, true, t0);
        let added = book.additions(&plan);
        book.mark_added(&added);
        assert!(book.has_custom(&custom));
        assert!(book.allows_relay(&custom));
        assert!(!book.allows_relay(&n0_home()));

        // After rebinding a Minimal endpoint (no relays installed yet), `custom` stays verified:
        // no probe is scheduled and `additions(&plan)` re-adds it at once.
        book.reset_endpoint(false, None);
        assert!(!book.has_custom(&custom));
        assert!(book.is_verified(&custom));
        assert!(book.probes(&plan, t0).is_empty());
        assert_eq!(book.additions(&plan), plan);

        // Even setting a board to the same value as the node default stores an explicit entry.
        let mut policies = BoardPolicies::new(BoardRelay::LanOnly);
        assert!(!policies.set("b1", BoardRelay::LanOnly));
        assert_eq!(policies.remove("b1"), Some(BoardRelay::LanOnly));
    }
}
