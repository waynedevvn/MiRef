//! Public addresses of a network with several Internet lines.
//!
//! Such a router picks a line per flow, so one machine shows up under another public IP to each peer.
//! iroh's address discovery is one flow and finds one of them; a peer then sends to that IP while our
//! packets come from another, and the two never meet: both stay on the relay. We ask the same
//! discovery server over a few short flows and announce every IP seen.

use crate::EpSlot;
use iroh::{Endpoint, RelayUrl, Watcher as _};
use n0_future::StreamExt as _;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// Flows tried first. One IP on all of them means one line (the usual case) and nothing to do.
const FIRST_FLOWS: usize = 5;
/// Flows in total once a second IP was seen.
const ALL_FLOWS: usize = 14;
const FLOW_TIMEOUT: Duration = Duration::from_secs(4);
/// Lines come and go, and a laptop moves between networks.
const REFRESH: Duration = Duration::from_secs(600);

/// What one flow showed: the local port and the public address the server saw.
#[derive(Clone, Copy, Debug)]
struct Seen {
    local_port: u16,
    public: SocketAddr,
}

/// The addresses to announce for our socket on `port`. Empty with a single line, and when the router
/// changes ports: then the public port of our socket on the other lines is unknown.
fn announce(seen: &[Seen], port: u16) -> BTreeSet<SocketAddr> {
    let ips: BTreeSet<Ipv4Addr> = seen
        .iter()
        .filter_map(|s| match s.public.ip().to_canonical() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
        .collect();
    if ips.len() < 2 || seen.iter().any(|s| s.public.port() != s.local_port) {
        return BTreeSet::new();
    }
    ips.into_iter().map(|ip| SocketAddr::from((ip, port))).collect()
}

async fn flow(server: SocketAddr, host: &str) -> Option<Seen> {
    use iroh_relay::{quic, tls};
    let ep = noq::Endpoint::client(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).ok()?;
    let local_port = ep.local_addr().ok()?.port();
    let config = tls::CaTlsConfig::default().client_config(tls::default_provider()).ok()?;
    let conn = quic::QuicClient::new(ep.clone(), config).create_conn(server, host).await.ok()?;
    let public = conn.observed_external_addr().next().await;
    conn.close(quic::QUIC_ADDR_DISC_CLOSE_CODE, quic::QUIC_ADDR_DISC_CLOSE_REASON);
    let _ = tokio::time::timeout(Duration::from_secs(1), ep.wait_idle()).await;
    Some(Seen { local_port, public: public? })
}

async fn flows(n: usize, server: SocketAddr, host: &str) -> Vec<Seen> {
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..n {
        let host = host.to_owned();
        set.spawn(async move { tokio::time::timeout(FLOW_TIMEOUT, flow(server, &host)).await.ok().flatten() });
    }
    set.join_all().await.into_iter().flatten().collect()
}

/// `None` when the server could not be asked: keep what was announced before.
async fn discover(relay: &RelayUrl, port: u16) -> Option<BTreeSet<SocketAddr>> {
    let host = relay.host_str()?;
    let server = tokio::net::lookup_host((host, iroh_relay::defaults::DEFAULT_RELAY_QUIC_PORT)).await.ok()?.find(SocketAddr::is_ipv4)?;
    let mut seen = flows(FIRST_FLOWS, server, host).await;
    if seen.is_empty() {
        return None;
    }
    if !announce(&seen, port).is_empty() {
        seen.extend(flows(ALL_FLOWS - FIRST_FLOWS, server, host).await);
    }
    Some(announce(&seen, port))
}

/// Keep `ep` announcing every public address of this network while it has a relay. Never runs for an
/// endpoint without one (LAN only).
pub(crate) fn spawn(ep: Endpoint, slot: Arc<EpSlot>) {
    crate::rt::spawn(async move {
        let mut status = ep.home_relay_status().stream();
        let closed = ep.closed();
        tokio::pin!(closed);
        let mut relay: Option<RelayUrl> = None;
        let mut known = BTreeSet::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut closed => break,
                next = status.next() => {
                    let Some(next) = next else { break };
                    let now = next.iter().find(|r| r.is_connected()).map(|r| r.url().clone());
                    if now == relay { continue; }
                    relay = now;
                }
                _ = tokio::time::sleep(REFRESH), if relay.is_some() => {}
            }
            let Some(url) = &relay else { continue };
            let Some(port) = ep.bound_sockets().iter().find(|a| a.is_ipv4()).map(SocketAddr::port) else { continue };
            let Some(found) = discover(url, port).await else { continue };
            for old in known.difference(&found) {
                ep.remove_external_addr(old).await;
            }
            for new in found.difference(&known) {
                ep.add_external_addr(*new).await;
            }
            *slot.wan.lock().expect("wan lock") = found.clone();
            known = found;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(local_port: u16, public: &str) -> Seen {
        Seen { local_port, public: public.parse().unwrap() }
    }

    #[test]
    fn announces_every_line_only_when_ports_are_kept() {
        let one = [seen(5000, "198.51.100.1:5000"), seen(5001, "198.51.100.1:5001")];
        assert!(announce(&one, 7000).is_empty(), "one line: iroh already knows it");
        let two = [seen(5000, "198.51.100.1:5000"), seen(5001, "[::ffff:203.0.113.9]:5001")];
        let want: BTreeSet<SocketAddr> = ["198.51.100.1:7000", "203.0.113.9:7000"].iter().map(|a| a.parse().unwrap()).collect();
        assert_eq!(announce(&two, 7000), want);
        let moved = [seen(5000, "198.51.100.1:5000"), seen(5001, "203.0.113.9:61234")];
        assert!(announce(&moved, 7000).is_empty(), "the port on the other line cannot be guessed");
        assert!(announce(&[], 7000).is_empty());
    }

    /// Needs the Internet: `MIREF_TEST_RELAY=https://host:8443 cargo test -p ref-sync wan_live -- --ignored --nocapture`.
    #[test]
    #[ignore = "asks a real discovery server"]
    fn wan_live() {
        let relay: RelayUrl = std::env::var("MIREF_TEST_RELAY").unwrap().parse().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let t = std::time::Instant::now();
        let found = rt.block_on(discover(&relay, 7000)).expect("the server answers");
        println!("{} extra addresses in {:?}", found.len(), t.elapsed());
    }
}
