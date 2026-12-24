//! Packet carrier: iroh 1.5 `CustomTransport` over bounded queues. A backend (browser
//! `RTCDataChannel` or native webrtc-rs) moves packets between a registered [`ChannelPort`] and the
//! wire. One QUIC UDP payload = one channel message, no fragmentation, no GSO.
//!
//! The transport has no local addresses to publish. Each open channel is registered under a
//! directional [`CustomAddr`] and only that channel supplies packets for it.

use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    task::{Context, Poll, Waker},
};

use bytes::Bytes;
use iroh::endpoint::transports::{CustomEndpoint, CustomSender, CustomTransport, RecvInfo, Transmit};
use iroh_base::CustomAddr;

/// Private transport id (not in iroh's registry); ASCII "MRWC".
pub const TRANSPORT_ID: u64 = 0x4d52_5743;
/// Per direction queue bound in bytes.
pub const QUEUE_BYTES: usize = 256 * 1024;
/// Inbound queue bound in packets (a packet costs a queue entry even when tiny).
pub const MAX_INBOUND_PACKETS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Offerer,
    Answerer,
}

/// Directional address for a channel: derived locally from the attempt nonce and the role of the
/// peer it reaches. Never published.
pub fn directional_addr(nonce: [u8; 16], remote: Role) -> CustomAddr {
    let mut data = [0u8; 17];
    data[..16].copy_from_slice(&nonce);
    data[16] = matches!(remote, Role::Answerer) as u8;
    CustomAddr::from((TRANSPORT_ID, &data[..]))
}

/// Counters for tests, diagnostics and the later "image crossed the channel" check.
#[derive(Debug, Default)]
pub struct CarrierStats {
    pub sent_packets: AtomicU64,
    pub sent_bytes: AtomicU64,
    pub recv_packets: AtomicU64,
    pub recv_bytes: AtomicU64,
    pub dropped_oversize: AtomicU64,
    /// Inbound packets refused before queueing: empty, or above the channel's negotiated message size.
    pub dropped_invalid: AtomicU64,
    pub dropped_inbound_full: AtomicU64,
    pub dropped_unknown_addr: AtomicU64,
    /// Largest single packet handed to `poll_send` (observed path MTU).
    pub max_packet_seen: AtomicU64,
}

#[derive(Debug, Default)]
struct Inbound {
    q: VecDeque<Packet>,
    bytes: usize,
    waker: Option<Waker>,
}

/// One queued inbound packet, tagged with the channel instance (not just the address) it came from.
#[derive(Debug)]
struct Packet {
    chan: u64,
    from: CustomAddr,
    data: Bytes,
}

#[derive(Debug, Default)]
struct Outbound {
    q: VecDeque<Bytes>,
    bytes: usize,
    closed: bool,
    send_waker: Option<Waker>, // iroh waiting for capacity
    pump_waker: Option<Waker>, // backend waiting for a packet
}

#[derive(Debug)]
struct Chan {
    id: u64,
    max_message: usize,
    out: Mutex<Outbound>,
}

#[derive(Debug, Default)]
struct Shared {
    inbound: Mutex<Inbound>,
    channels: Mutex<HashMap<CustomAddr, Arc<Chan>>>,
    next_chan: AtomicU64,
    stats: CarrierStats,
}

/// Cloneable handle; register it with `Builder::add_custom_transport`.
#[derive(Clone, Debug, Default)]
pub struct WebRtcTransport {
    shared: Arc<Shared>,
}

impl WebRtcTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> &CarrierStats {
        &self.shared.stats
    }

    /// Registers an open channel under `addr`. `max_message` is the negotiated send limit: larger
    /// packets are dropped and counted, never truncated.
    pub fn register_channel(&self, addr: CustomAddr, max_message: usize) -> io::Result<ChannelPort> {
        if addr.id() != TRANSPORT_ID {
            return Err(io::Error::other("wrong transport id"));
        }
        let mut channels = self.shared.channels.lock().unwrap();
        if channels.contains_key(&addr) {
            return Err(io::Error::other("address already registered"));
        }
        let chan = Arc::new(Chan { id: self.shared.next_chan.fetch_add(1, Relaxed), max_message, out: Mutex::default() });
        channels.insert(addr.clone(), chan.clone());
        Ok(ChannelPort { addr, chan, shared: Arc::downgrade(&self.shared) })
    }
}

/// Backend side of one registered channel. Dropping it closes the channel and removes the address.
#[derive(Debug)]
pub struct ChannelPort {
    addr: CustomAddr,
    chan: Arc<Chan>,
    shared: Weak<Shared>,
}

impl ChannelPort {
    pub fn addr(&self) -> &CustomAddr {
        &self.addr
    }

    /// `true` if a message of `len` bytes would be queued. Backends call it before copying the
    /// message out of the stack, so refused packets cost no allocation. Counts what it refuses.
    pub fn admit(&self, len: usize) -> bool {
        let Some(shared) = self.shared.upgrade() else { return false };
        if len == 0 || len > self.chan.max_message {
            shared.stats.dropped_invalid.fetch_add(1, Relaxed);
            return false;
        }
        if self.chan.out.lock().unwrap().closed {
            return false;
        }
        let inb = shared.inbound.lock().unwrap();
        if inb.bytes + len > QUEUE_BYTES || inb.q.len() >= MAX_INBOUND_PACKETS {
            shared.stats.dropped_inbound_full.fetch_add(1, Relaxed);
            return false;
        }
        true
    }

    /// Feeds one received channel message. Empty and oversized messages and anything beyond
    /// [`QUEUE_BYTES`] or [`MAX_INBOUND_PACKETS`] are dropped like UDP.
    pub fn push_inbound(&self, packet: Bytes) {
        let Some(shared) = self.shared.upgrade() else { return };
        if packet.is_empty() || packet.len() > self.chan.max_message {
            shared.stats.dropped_invalid.fetch_add(1, Relaxed);
            return;
        }
        // Held across the push so `close` (which marks the channel closed first) cannot purge before
        // this packet lands and leave it behind.
        let out = self.chan.out.lock().unwrap();
        if out.closed {
            return;
        }
        let mut inb = shared.inbound.lock().unwrap();
        if inb.bytes + packet.len() > QUEUE_BYTES || inb.q.len() >= MAX_INBOUND_PACKETS {
            shared.stats.dropped_inbound_full.fetch_add(1, Relaxed);
            return;
        }
        inb.bytes += packet.len();
        inb.q.push_back(Packet { chan: self.chan.id, from: self.addr.clone(), data: packet });
        if let Some(w) = inb.waker.take() {
            w.wake();
        }
        drop(out);
    }

    /// Next packet iroh wants on the wire; `Ready(None)` once closed.
    pub fn poll_next_outbound(&self, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        let mut out = self.chan.out.lock().unwrap();
        if out.closed {
            return Poll::Ready(None);
        }
        match out.q.pop_front() {
            Some(p) => {
                out.bytes -= p.len();
                if let Some(w) = out.send_waker.take() {
                    w.wake();
                }
                Poll::Ready(Some(p))
            }
            None => {
                out.pump_waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }

    /// Bytes currently queued towards the wire (for pacing tests).
    pub fn queued_outbound_bytes(&self) -> usize {
        self.chan.out.lock().unwrap().bytes
    }

    /// Idempotent. Marks the channel closed, then unregisters the address, but only while it still
    /// names this very channel, and purges this channel's queued packets. Both happen under the
    /// registry lock, so a replacement registered for the same address is never touched.
    pub fn close(&self) {
        if !self.close_chan() {
            return;
        }
        let Some(shared) = self.shared.upgrade() else { return };
        let mut channels = shared.channels.lock().unwrap();
        if channels.get(&self.addr).is_some_and(|c| Arc::ptr_eq(c, &self.chan)) {
            channels.remove(&self.addr);
        }
        let mut inb = shared.inbound.lock().unwrap();
        let mut freed = 0;
        inb.q.retain(|p| {
            let keep = p.chan != self.chan.id;
            if !keep {
                freed += p.data.len();
            }
            keep
        });
        inb.bytes -= freed;
    }

    /// `false` if it was already closed.
    fn close_chan(&self) -> bool {
        let mut out = self.chan.out.lock().unwrap();
        if out.closed {
            return false;
        }
        out.closed = true;
        out.q.clear();
        out.bytes = 0;
        for w in [out.send_waker.take(), out.pump_waker.take()].into_iter().flatten() {
            w.wake();
        }
        true
    }
}

impl Drop for ChannelPort {
    fn drop(&mut self) {
        self.close();
    }
}

impl CustomTransport for WebRtcTransport {
    fn bind(&self) -> io::Result<Box<dyn CustomEndpoint>> {
        Ok(Box::new(Endpoint { shared: self.shared.clone(), local: n0_watcher::Watchable::new(Vec::new()) }))
    }
}

#[derive(Debug)]
struct Endpoint {
    shared: Arc<Shared>,
    local: n0_watcher::Watchable<Vec<CustomAddr>>,
}

impl CustomEndpoint for Endpoint {
    /// Nothing to publish: channel addresses are session-local and handed to iroh out of band.
    fn watch_local_addrs(&self) -> n0_watcher::Direct<Vec<CustomAddr>> {
        self.local.watch()
    }

    fn create_sender(&self) -> Arc<dyn CustomSender> {
        Arc::new(Sender { shared: self.shared.clone() })
    }

    fn poll_recv(
        &mut self,
        cx: &mut Context,
        bufs: &mut [io::IoSliceMut<'_>],
        metas: &mut [noq_udp::RecvMeta],
        recv_infos: &mut [RecvInfo],
    ) -> Poll<io::Result<usize>> {
        let n = bufs.len().min(metas.len()).min(recv_infos.len());
        if n == 0 {
            return Poll::Ready(Ok(0));
        }
        let mut inb = self.shared.inbound.lock().unwrap();
        let mut count = 0;
        while count < n {
            let Some(Packet { from, data: packet, .. }) = inb.q.pop_front() else { break };
            inb.bytes -= packet.len();
            if bufs[count].len() < packet.len() {
                self.shared.stats.dropped_oversize.fetch_add(1, Relaxed);
                continue;
            }
            bufs[count][..packet.len()].copy_from_slice(&packet);
            metas[count].len = packet.len();
            metas[count].stride = packet.len();
            recv_infos[count] = RecvInfo::new(from, None);
            self.shared.stats.recv_packets.fetch_add(1, Relaxed);
            self.shared.stats.recv_bytes.fetch_add(packet.len() as u64, Relaxed);
            count += 1;
        }
        if count > 0 {
            Poll::Ready(Ok(count))
        } else {
            inb.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

#[derive(Debug)]
struct Sender {
    shared: Arc<Shared>,
}

impl CustomSender for Sender {
    fn is_valid_send_addr(&self, addr: &CustomAddr) -> bool {
        addr.id() == TRANSPORT_ID
    }

    fn poll_send(&self, cx: &mut Context, dst: &CustomAddr, _src: Option<&CustomAddr>, transmit: &Transmit<'_>) -> Poll<io::Result<()>> {
        self.shared.enqueue(cx, dst, transmit.contents, transmit.segment_size)
    }
}

impl Shared {
    /// What iroh's `poll_send` does: queue `contents` (split by `segment_size`) for the channel at
    /// `dst`, `Pending` while that channel's queue is full.
    fn enqueue(&self, cx: &mut Context, dst: &CustomAddr, contents: &[u8], segment_size: Option<usize>) -> Poll<io::Result<()>> {
        let stats = &self.stats;
        let chan = self.channels.lock().unwrap().get(dst).cloned();
        let Some(chan) = chan else {
            // Channel gone: behave like a dead UDP route.
            stats.dropped_unknown_addr.fetch_add(1, Relaxed);
            return Poll::Ready(Ok(()));
        };
        let seg = segment_size.unwrap_or(contents.len()).max(1);
        let total = contents.len();
        let mut out = chan.out.lock().unwrap();
        if out.closed {
            stats.dropped_unknown_addr.fetch_add(1, Relaxed);
            return Poll::Ready(Ok(()));
        }
        if out.bytes + total > QUEUE_BYTES {
            out.send_waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        for piece in contents.chunks(seg) {
            stats.max_packet_seen.fetch_max(piece.len() as u64, Relaxed);
            if piece.len() > chan.max_message {
                stats.dropped_oversize.fetch_add(1, Relaxed);
                continue;
            }
            out.bytes += piece.len();
            out.q.push_back(Bytes::copy_from_slice(piece));
            stats.sent_packets.fetch_add(1, Relaxed);
            stats.sent_bytes.fetch_add(piece.len() as u64, Relaxed);
        }
        if let Some(w) = out.pump_waker.take() {
            w.wake();
        }
        Poll::Ready(Ok(()))
    }
}

impl WebRtcTransport {
    /// Test hook for `CustomSender::poll_send`, whose `Transmit` cannot be built outside iroh.
    #[cfg(test)]
    pub(crate) fn poll_enqueue(&self, cx: &mut Context, dst: &CustomAddr, contents: &[u8]) -> Poll<io::Result<()>> {
        self.shared.enqueue(cx, dst, contents, None)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::{
        future::poll_fn,
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };

    use anyhow::{Result, anyhow, bail};
    use iroh::{
        Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr,
        address_lookup::memory::MemoryLookup,
        endpoint::{Connection, presets},
        tls::CaTlsConfig,
    };

    use n0_future::StreamExt;
    use tokio::sync::{oneshot, watch};

    use super::*;

    const ALPN: &[u8] = b"miref-rtc-spike/0";

    struct Side {
        ep: Endpoint,
        lookup: MemoryLookup,
        rtc: WebRtcTransport,
        relay: iroh::RelayUrl,
    }

    async fn side(relay_map: &iroh::RelayMap, relay: &iroh::RelayUrl, mtu_discovery: bool, rtc_enabled: bool) -> Result<Side> {
        let lookup = MemoryLookup::new();
        let rtc = WebRtcTransport::new();
        // The very config `bind_endpoint_rtc` builds, so these tests run on production settings.
        let mut tc = crate::webrtc::transport_config(rtc_enabled)?;
        if !mtu_discovery {
            tc = tc.mtu_discovery_config(None);
        }
        let ep = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Custom(relay_map.clone()))
            .ca_tls_config(CaTlsConfig::insecure_skip_verify())
            .clear_ip_transports()
            .address_lookup(lookup.clone())
            .add_custom_transport(Arc::new(rtc.clone()))
            .alpns(vec![ALPN.to_vec()])
            .transport_config(tc.build())
            .secret_key(SecretKey::generate())
            .bind()
            .await?;
        ep.online().await;
        Ok(Side { ep, lookup, rtc, relay: relay.clone() })
    }

    /// Echo server: every bi stream is echoed back, every datagram too.
    fn serve(ep: Endpoint) {
        tokio::spawn(async move {
            while let Some(incoming) = ep.accept().await {
                let Ok(conn) = incoming.await else { continue };
                let c2 = conn.clone();
                tokio::spawn(async move {
                    while let Ok(d) = c2.read_datagram().await {
                        let _ = c2.send_datagram(d);
                    }
                });
                tokio::spawn(async move {
                    while let Ok((mut tx, mut rx)) = conn.accept_bi().await {
                        tokio::spawn(async move {
                            let mut buf = vec![0u8; 16 * 1024];
                            while let Ok(Some(n)) = rx.read(&mut buf).await {
                                if tx.write_all(&buf[..n]).await.is_err() {
                                    return;
                                }
                            }
                            let _ = tx.finish();
                        });
                    }
                });
            }
        });
    }

    struct PairCtl {
        blackhole: AtomicBool,
        /// Bytes the first port of the pair has handed over (a -> b), for waiting on progress.
        moved: watch::Sender<u64>,
    }

    impl PairCtl {
        async fn moved_at_least(&self, n: u64) -> Result<()> {
            let mut rx = self.moved.subscribe();
            tokio::time::timeout(Duration::from_secs(10), rx.wait_for(|v| *v >= n))
                .await
                .map_err(|_| anyhow!("timed out waiting for {n} bytes on the channel"))??;
            Ok(())
        }
    }

    /// In-memory channel pair: moves packets both ways until a port closes.
    fn pair(a: Arc<ChannelPort>, b: Arc<ChannelPort>) -> Arc<PairCtl> {
        let ctl = Arc::new(PairCtl { blackhole: AtomicBool::new(false), moved: watch::channel(0).0 });
        for (i, (from, to)) in [(a.clone(), b.clone()), (b, a)].into_iter().enumerate() {
            let ctl = ctl.clone();
            tokio::spawn(async move {
                while let Some(p) = poll_fn(|cx| from.poll_next_outbound(cx)).await {
                    if i == 0 {
                        ctl.moved.send_modify(|v| *v += p.len() as u64);
                    }
                    if !ctl.blackhole.load(Ordering::Relaxed) {
                        to.push_inbound(p);
                    }
                }
            });
        }
        ctl
    }

    fn kind(conn: &Connection) -> &'static str {
        let paths = conn.paths();
        match paths.iter().find(|p| p.is_selected()).map(|p| p.remote_addr().clone()) {
            Some(TransportAddr::Custom(a)) if a.id() == TRANSPORT_ID => "custom",
            Some(TransportAddr::Relay(_)) => "relay",
            Some(TransportAddr::Ip(_)) => "ip",
            _ => "none",
        }
    }

    /// Waits (bounded) until the selected path is `want`, driven by path-change snapshots.
    async fn wait_kind(conn: &Connection, want: &str, secs: u64) -> Result<Duration> {
        let t = Instant::now();
        let mut paths = conn.paths_stream();
        let found = tokio::time::timeout(Duration::from_secs(secs), async {
            while kind(conn) != want {
                if paths.next().await.is_none() {
                    return false;
                }
            }
            true
        })
        .await;
        if found != Ok(true) {
            bail!("timed out waiting for selected path {want}, now {}", kind(conn));
        }
        Ok(t.elapsed())
    }

    async fn echo(conn: &Connection, len: usize) -> Result<()> {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let (mut tx, mut rx) = conn.open_bi().await?;
        let writer = async {
            tx.write_all(&data).await?;
            tx.finish()?;
            anyhow::Ok(())
        };
        let reader = async { Ok::<_, anyhow::Error>(rx.read_to_end(len + 1).await?) };
        let (w, r) = tokio::join!(writer, reader);
        w?;
        if r? != data {
            return Err(anyhow!("echo mismatch"));
        }
        Ok(())
    }

    fn id(s: &Side) -> EndpointId {
        s.ep.id()
    }

    /// Wires a channel between `a` (dialer) and `b`; returns both ports and the ctl.
    fn wire(a: &Side, b: &Side) -> Result<(Arc<ChannelPort>, Arc<ChannelPort>, Arc<PairCtl>, CustomAddr, CustomAddr)> {
        let nonce = rand_nonce();
        let a_to_b = directional_addr(nonce, Role::Answerer);
        let b_to_a = directional_addr(nonce, Role::Offerer);
        let pa = Arc::new(a.rtc.register_channel(a_to_b.clone(), 64 * 1024)?);
        let pb = Arc::new(b.rtc.register_channel(b_to_a.clone(), 64 * 1024)?);
        let ctl = pair(pa.clone(), pb.clone());
        Ok((pa, pb, ctl, a_to_b, b_to_a))
    }

    fn rand_nonce() -> [u8; 16] {
        let k = SecretKey::generate().to_bytes();
        k[..16].try_into().unwrap()
    }

    fn relay_only(s: &Side) -> EndpointAddr {
        EndpointAddr::from_parts(id(s), [TransportAddr::Relay(s.relay.clone())])
    }

    /// Relay-only connection, channel wired, address handed to iroh out of band on both sides.
    struct Wired {
        a: Side,
        b: Side,
        conn: Connection,
        pa: Arc<ChannelPort>,
        pb: Arc<ChannelPort>,
        ctl: Arc<PairCtl>,
        a_to_b: CustomAddr,
        _relay: iroh_relay::server::Server,
    }

    async fn wired(mtu: bool, rtc_enabled: bool, max_msg: usize) -> Result<Wired> {
        let (map, url, guard) = iroh::test_utils::run_relay_server().await?;
        let a = side(&map, &url, mtu, rtc_enabled).await?;
        let b = side(&map, &url, mtu, rtc_enabled).await?;
        serve(b.ep.clone());
        let conn = a.ep.connect(relay_only(&b), ALPN).await?;
        echo(&conn, 1000).await?;
        assert_eq!(kind(&conn), "relay");
        let nonce = rand_nonce();
        let a_to_b = directional_addr(nonce, Role::Answerer);
        let b_to_a = directional_addr(nonce, Role::Offerer);
        let pa = Arc::new(a.rtc.register_channel(a_to_b.clone(), max_msg)?);
        let pb = Arc::new(b.rtc.register_channel(b_to_a.clone(), max_msg)?);
        let ctl = pair(pa.clone(), pb.clone());
        a.lookup.add_endpoint_info(EndpointAddr::from_parts(id(&b), [TransportAddr::Custom(a_to_b.clone())]));
        b.lookup.add_endpoint_info(EndpointAddr::from_parts(id(&a), [TransportAddr::Custom(b_to_a)]));
        Ok(Wired { a, b, conn, pa, pb, ctl, a_to_b, _relay: guard })
    }

    impl Wired {
        fn both(&self) -> EndpointAddr {
            EndpointAddr::from_parts(id(&self.b), [TransportAddr::Relay(self.b.relay.clone()), TransportAddr::Custom(self.a_to_b.clone())])
        }

        /// Plan B: the live relay-only connection must be closed first (it pins the remote's selected
        /// path), then a fresh dial with relay + custom starts on the custom path.
        async fn redial(&self) -> Result<Connection> {
            self.conn.close(0u32.into(), b"redial");
            self.conn.closed().await;
            let c = self.a.ep.connect(self.both(), ALPN).await?;
            wait_kind(&c, "custom", 5).await?;
            Ok(c)
        }
    }

    /// (a) Plan A: a custom address added while a connection is live is never opened as a path.
    /// Negative result, watched over a 1.5 s window of path-change snapshots (no event exists to
    /// wait for), so it is an explicit spike regression: `cargo test -- --ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "Plan A spike regression: 1.5 s negative observation, run explicitly"]
    async fn live_connection_never_adopts_custom_path() -> Result<()> {
        let w = wired(true, false, 64 * 1024).await?;
        // Second dial with relay + custom while the first is still live.
        let conn2 = w.a.ep.connect(w.both(), ALPN).await?;
        echo(&conn2, 20_000).await?;
        let watch = async {
            let (mut s1, mut s2) = (w.conn.paths_stream(), conn2.paths_stream());
            loop {
                tokio::select! {
                    Some(_) = s1.next() => {}
                    Some(_) = s2.next() => {}
                    else => break,
                }
                assert_eq!(kind(&w.conn), "relay", "live conn adopted the custom path");
                assert_eq!(kind(&conn2), "relay", "second conn adopted the custom path");
            }
        };
        let _ = tokio::time::timeout(Duration::from_millis(1500), watch).await;
        assert_eq!(kind(&w.conn), "relay");
        assert_eq!(kind(&conn2), "relay");
        assert!(w.conn.paths().iter().all(|p| !matches!(p.remote_addr(), TransportAddr::Custom(_))));
        assert_eq!(w.a.rtc.stats().sent_packets.load(Relaxed), 0, "no packet may cross the channel");
        Ok(())
    }

    /// (c) Plan B: a new dial with relay + custom selects custom; stream and datagram cross it.
    #[tokio::test(flavor = "multi_thread")]
    async fn redial_selects_custom_and_carries_stream_and_datagram() -> Result<()> {
        let w = wired(true, true, 64 * 1024).await?;
        let c = w.redial().await?;
        echo(&c, 2_000_000).await?;
        let before = w.a.rtc.stats().sent_bytes.load(Relaxed);
        assert!(before >= 2_000_000, "stream bytes must cross the channel, saw {before}");
        c.send_datagram(Bytes::from_static(b"ping-over-custom"))?;
        let d = tokio::time::timeout(Duration::from_secs(5), c.read_datagram()).await??;
        assert_eq!(&d[..], b"ping-over-custom");
        assert_eq!(kind(&c), "custom");
        let s = w.a.rtc.stats();
        assert_eq!(s.dropped_oversize.load(Relaxed), 0);
        assert_eq!(w.b.rtc.stats().dropped_oversize.load(Relaxed), 0);
        Ok(())
    }

    enum Death {
        Silent,
        Closed,
    }

    /// The transfer is provably unfinished when the channel dies: the writer sends the first part,
    /// then waits for `go`, which is only given after the kill. The rest must cross the relay.
    async fn fallback(death: Death) -> Result<Duration> {
        let w = wired(true, true, 64 * 1024).await?;
        let c = w.redial().await?;
        let len = 4_000_000usize;
        let part1 = 600_000usize;
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let expect = data.clone();
        let (mut tx, mut rx) = c.open_bi().await?;
        let (go_tx, go_rx) = oneshot::channel::<()>();
        let wr = tokio::spawn(async move {
            tx.write_all(&data[..part1]).await?;
            go_rx.await?;
            tx.write_all(&data[part1..]).await?;
            tx.finish()?;
            anyhow::Ok(())
        });
        let rd = tokio::spawn(async move { Ok::<_, anyhow::Error>(rx.read_to_end(len + 1).await?) });
        w.ctl.moved_at_least(500_000).await?;
        assert!(!wr.is_finished(), "the transfer must still be open when the channel dies");
        match death {
            Death::Silent => w.ctl.blackhole.store(true, Ordering::Relaxed),
            Death::Closed => {
                w.pa.close();
                w.pb.close();
            }
        }
        let t = Instant::now();
        go_tx.send(()).map_err(|_| anyhow!("writer is gone"))?;
        wait_kind(&c, "relay", 30).await?;
        let took = t.elapsed();
        wr.await??;
        assert!(rd.await?? == expect, "stream must survive byte-exact");
        Ok(took)
    }

    /// (b) Channel dies silently mid-stream: selection returns to the relay, no stream error.
    #[tokio::test(flavor = "multi_thread")]
    async fn silent_channel_death_falls_back_to_relay() -> Result<()> {
        let took = fallback(Death::Silent).await?;
        assert!(took < Duration::from_secs(10), "fallback took {took:?}");
        Ok(())
    }

    /// (b) Channel closed explicitly (sends are dropped like a dead route).
    #[tokio::test(flavor = "multi_thread")]
    async fn closed_channel_falls_back_to_relay() -> Result<()> {
        let took = fallback(Death::Closed).await?;
        assert!(took < Duration::from_secs(10), "fallback took {took:?}");
        Ok(())
    }

    /// (d) Largest packet iroh hands the channel stays far below the 64 KiB message limit, with
    /// and without MTU discovery. Capped by QUIC MTU (1200 floor, discovery up to ~1452 here).
    #[tokio::test(flavor = "multi_thread")]
    async fn packet_size_fits_channel_message_limit() -> Result<()> {
        for (mtu, ceiling) in [(true, 1500u64), (false, 1250u64)] {
            let w = wired(mtu, true, 64 * 1024).await?;
            let c = w.redial().await?;
            echo(&c, 1_000_000).await?;
            let s = w.a.rtc.stats();
            let max = s.max_packet_seen.load(Relaxed).max(w.b.rtc.stats().max_packet_seen.load(Relaxed));
            eprintln!("mtu_discovery={mtu}: max packet {max} bytes");
            assert!(max > 0 && max <= ceiling, "mtu_discovery={mtu}: max packet {max}");
            assert!(max < 64 * 1024 && s.dropped_oversize.load(Relaxed) == 0);
        }
        Ok(())
    }

    /// (d) A channel whose message limit is below QUIC's 1200 byte floor drops and counts every
    /// packet; the relay keeps the connection alive.
    #[tokio::test(flavor = "multi_thread")]
    async fn oversize_packets_are_dropped_and_counted_not_truncated() -> Result<()> {
        let w = wired(false, true, 1100).await?;
        w.conn.close(0u32.into(), b"redial");
        w.conn.closed().await;
        let c = w.a.ep.connect(w.both(), ALPN).await?;
        echo(&c, 50_000).await?;
        assert_eq!(kind(&c), "relay");
        assert!(w.a.rtc.stats().dropped_oversize.load(Relaxed) > 0);
        assert_eq!(w.a.rtc.stats().sent_packets.load(Relaxed), 0);
        Ok(())
    }

    /// (e) Transport registered with no channels publishes nothing and relay connect works.
    #[tokio::test(flavor = "multi_thread")]
    async fn transport_without_channels_publishes_nothing() -> Result<()> {
        let (map, url, _g) = iroh::test_utils::run_relay_server().await?;
        let a = side(&map, &url, true, false).await?;
        let b = side(&map, &url, true, false).await?;
        serve(b.ep.clone());
        for s in [&a, &b] {
            let addr = s.ep.addr();
            assert!(!addr.addrs.iter().any(|t| matches!(t, TransportAddr::Custom(_))), "published: {addr:?}");
        }
        let conn = a.ep.connect(relay_only(&b), ALPN).await?;
        echo(&conn, 100_000).await?;
        assert_eq!(kind(&conn), "relay");
        assert_eq!(a.rtc.stats().sent_packets.load(Relaxed), 0);
        Ok(())
    }

    #[test]
    fn register_channel_rejects_duplicates_and_foreign_ids() {
        let t = WebRtcTransport::new();
        let addr = directional_addr([7; 16], Role::Answerer);
        let port = t.register_channel(addr.clone(), 1000).unwrap();
        assert!(t.register_channel(addr.clone(), 1000).is_err());
        assert!(t.register_channel(CustomAddr::from((1u64, &[1u8, 2][..])), 1000).is_err());
        assert_ne!(addr, directional_addr([7; 16], Role::Offerer));
        drop(port);
        assert!(t.register_channel(addr, 1000).is_ok(), "address is free again after drop");
    }

    fn noop_cx() -> Context<'static> {
        Context::from_waker(Waker::noop())
    }

    /// Regression: `old.close(); register_channel(same addr); drop(old)` must leave the replacement
    /// registered with its queued packet intact, and `close` twice must be harmless.
    #[test]
    fn closing_an_old_port_never_unregisters_its_replacement() {
        let t = WebRtcTransport::new();
        let addr = directional_addr([9; 16], Role::Answerer);
        let old = t.register_channel(addr.clone(), 1000).unwrap();
        old.push_inbound(Bytes::from_static(b"old"));
        old.close();
        {
            let inb = t.shared.inbound.lock().unwrap();
            assert!(inb.q.is_empty() && inb.bytes == 0, "the closed port's packets are purged");
        }
        let new = t.register_channel(addr.clone(), 1000).unwrap();
        new.push_inbound(Bytes::from_static(b"new"));
        old.close();
        drop(old);
        assert!(t.register_channel(addr.clone(), 1000).is_err(), "replacement must still be registered");
        {
            let inb = t.shared.inbound.lock().unwrap();
            assert_eq!((inb.q.len(), inb.bytes), (1, 3), "replacement's queued packet survives");
            assert_eq!(inb.q[0].chan, new.chan.id);
        }
        new.push_inbound(Bytes::from_static(b"again"));
        assert!(matches!(t.poll_enqueue(&mut noop_cx(), &addr, b"x"), Poll::Ready(Ok(()))));
        assert_eq!(t.stats().dropped_unknown_addr.load(Relaxed), 0, "sends still reach the replacement");
        assert_eq!(new.queued_outbound_bytes(), 1);
        drop(new);
        assert!(t.register_channel(addr, 1000).is_ok());
    }

    /// Stalled receiver (nobody polls `poll_recv`): empty, oversize and tiny-packet floods and a
    /// byte flood all stay inside the packet and byte bounds, and every refusal is counted.
    #[test]
    fn inbound_queue_is_bounded_in_packets_and_bytes_with_a_stalled_receiver() {
        let t = WebRtcTransport::new();
        let small = t.register_channel(directional_addr([1; 16], Role::Answerer), 1000).unwrap();
        for _ in 0..10_000 {
            assert!(!small.admit(0));
            small.push_inbound(Bytes::new());
        }
        assert!(!small.admit(1001));
        small.push_inbound(Bytes::from(vec![0u8; 1001]));
        assert_eq!(t.stats().dropped_invalid.load(Relaxed), 20_002);
        assert_eq!(t.shared.inbound.lock().unwrap().q.len(), 0);
        for _ in 0..100_000 {
            small.push_inbound(Bytes::from_static(b"x"));
        }
        {
            let inb = t.shared.inbound.lock().unwrap();
            assert_eq!((inb.q.len(), inb.bytes), (MAX_INBOUND_PACKETS, MAX_INBOUND_PACKETS));
        }
        assert!(!small.admit(1), "admit refuses once the packet bound is hit, before any copy");
        assert!(t.stats().dropped_inbound_full.load(Relaxed) >= 100_000 - MAX_INBOUND_PACKETS as u64);

        let t2 = WebRtcTransport::new();
        let big = t2.register_channel(directional_addr([2; 16], Role::Answerer), 64 * 1024).unwrap();
        for _ in 0..1_000 {
            if big.admit(64 * 1024) {
                big.push_inbound(Bytes::from(vec![7u8; 64 * 1024]));
            }
        }
        let inb = t2.shared.inbound.lock().unwrap();
        assert_eq!(inb.bytes, QUEUE_BYTES, "byte bound holds");
        assert_eq!(inb.q.len(), QUEUE_BYTES / (64 * 1024));
        assert!(t2.stats().dropped_inbound_full.load(Relaxed) >= 996);
    }

    struct Flag(AtomicBool);
    impl std::task::Wake for Flag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// Real saturation at the carrier: the sender goes `Pending` at `QUEUE_BYTES`, is woken when the
    /// pump drains, and nothing is lost on the way.
    #[test]
    fn sender_blocks_at_queue_limit_and_resumes_when_the_pump_drains() {
        let t = WebRtcTransport::new();
        let addr = directional_addr([3; 16], Role::Answerer);
        let port = t.register_channel(addr.clone(), 2000).unwrap();
        let flag = Arc::new(Flag(AtomicBool::new(false)));
        let waker = Waker::from(flag.clone());
        let mut cx = Context::from_waker(&waker);
        let chunk = vec![1u8; 1000];
        let mut sent = 0;
        while let Poll::Ready(r) = t.poll_enqueue(&mut cx, &addr, &chunk) {
            r.unwrap();
            sent += 1;
            assert!(sent <= QUEUE_BYTES / 1000 + 1, "queue must be bounded");
        }
        assert_eq!(sent, QUEUE_BYTES / 1000);
        assert!(port.queued_outbound_bytes() <= QUEUE_BYTES);
        assert!(!flag.0.load(Ordering::SeqCst));
        assert!(matches!(port.poll_next_outbound(&mut noop_cx()), Poll::Ready(Some(p)) if p.len() == 1000));
        assert!(flag.0.load(Ordering::SeqCst), "draining wakes the blocked sender");
        assert!(matches!(t.poll_enqueue(&mut cx, &addr, &chunk), Poll::Ready(Ok(()))));
        let mut drained = 1;
        while let Poll::Ready(Some(_)) = port.poll_next_outbound(&mut noop_cx()) {
            drained += 1;
        }
        assert_eq!(drained, sent + 1 - 0, "every accepted packet comes out");
    }

    /// The relay-only connection must live through idle time with the production RTC settings
    /// (3 s per-path idle, 2 s per-path keepalive). Observed for 5 s, a condition wait that must
    /// time out: the one test here that has to be slower than 1 s.
    #[tokio::test(flavor = "multi_thread")]
    async fn relay_only_connection_survives_idle_with_production_rtc_settings() -> Result<()> {
        let w = wired(true, true, 64 * 1024).await?;
        assert!(tokio::time::timeout(Duration::from_secs(5), w.conn.closed()).await.is_err(), "connection closed while idle");
        assert_eq!(kind(&w.conn), "relay");
        echo(&w.conn, 10_000).await?;
        Ok(())
    }
}
