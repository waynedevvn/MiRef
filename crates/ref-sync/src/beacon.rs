//! LAN discovery: every node with joined boards sends a small UDP packet each
//! second (multicast + broadcast) listing its address and board tags. Several
//! apps on one machine share the port (SO_REUSEADDR / SO_REUSEPORT).

use crate::DISCOVERY_PORT;
use crate::node::Msg;
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

pub const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 42);
const MAGIC: &[u8; 6] = b"MIREF1";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Beacon {
    pub addr: Option<EndpointAddr>,
    pub tags: Vec<[u8; 16]>,
}

fn socket() -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.set_multicast_loop_v4(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).into())?;
    // no multicast route (offline) is fine: broadcast still works
    let _ = s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED);
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

pub fn encode(b: &Beacon) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend(postcard::to_stdvec(b).unwrap_or_default());
    out
}

pub fn decode(bytes: &[u8]) -> Option<Beacon> {
    postcard::from_bytes(bytes.strip_prefix(MAGIC)?).ok()
}

/// Sends `state` every second (and at once when it changes) while it has
/// tags; forwards beacons from others to the node actor.
pub async fn run(mut state: watch::Receiver<Beacon>, to_node: mpsc::UnboundedSender<Msg>) -> std::io::Result<()> {
    let sock = socket()?;
    let targets = [SocketAddrV4::new(GROUP, DISCOVERY_PORT), SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_PORT)];
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            changed = state.changed() => if changed.is_err() { return Ok(()) },
            r = sock.recv_from(&mut buf) => {
                if let Ok((n, from)) = r && let Some(b) = decode(&buf[..n]) && let Some(addr) = b.addr {
                    let _ = to_node.send(Msg::Beacon { addr, tags: b.tags, from });
                }
                continue;
            }
        }
        let packet = {
            let b = state.borrow();
            if b.tags.is_empty() || b.addr.is_none() {
                continue;
            }
            encode(&b)
        };
        for t in targets {
            let _ = sock.send_to(&packet, t).await;
        }
    }
}
