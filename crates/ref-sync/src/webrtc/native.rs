//! Native backend: webrtc-rs 0.21 on Tokio. One task owns the peer connection, handles signalling
//! inputs and callbacks in order, and runs a single send pump per open channel.

use std::{
    future::poll_fn,
    sync::{Arc, atomic::{AtomicBool, Ordering::{Relaxed, Release}}},
    time::Duration,
};

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use n0_future::time::{Instant, sleep_until, timeout};
use tokio::{sync::mpsc, task::JoinHandle};
use webrtc::{
    data_channel::{DataChannel, DataChannelEvent, RTCDataChannelInit},
    error::Error as RtcError,
    peer_connection::{
        PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceCandidateInit, RTCIceConnectionState,
        RTCIceServer, RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription,
    },
};

use super::{
    BackendStats, Ctx, EventKind, Failure, Health, IceCandidate, Input, Link, MAX_ICE_PER_SIDE, Outcome, Params, Remote, Role, SEND_STALL,
    carrier::{ChannelPort, QUEUE_BYTES, directional_addr},
    check_channel, check_sdp, guarded, negotiated_max_message,
};

/// Everything the peer connection reports, funnelled into the task's single loop.
enum Pc {
    Ice(RTCPeerConnectionIceEvent),
    IceState(RTCIceConnectionState),
    ConnState(RTCPeerConnectionState),
    Channel(Arc<dyn DataChannel>),
}

struct Handler {
    tx: mpsc::Sender<Pc>,
}

// Callback volume is small (a few host/srflx candidates, a handful of state changes); a full queue
// means the task is gone.
#[async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        let _ = self.tx.try_send(Pc::Ice(event));
    }
    async fn on_ice_connection_state_change(&self, state: RTCIceConnectionState) {
        let _ = self.tx.try_send(Pc::IceState(state));
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.tx.try_send(Pc::ConnState(state));
    }
    async fn on_data_channel(&self, data_channel: Arc<dyn DataChannel>) {
        let _ = self.tx.try_send(Pc::Channel(data_channel));
    }
}

fn ice_health(s: RTCIceConnectionState) -> Health {
    match s {
        RTCIceConnectionState::Disconnected => Health::Disconnected,
        RTCIceConnectionState::Failed | RTCIceConnectionState::Closed => Health::Dead,
        _ => Health::Ok,
    }
}

fn conn_health(s: RTCPeerConnectionState) -> Health {
    match s {
        RTCPeerConnectionState::Disconnected => Health::Disconnected,
        RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => Health::Dead,
        _ => Health::Ok,
    }
}

/// What the pump needs from a data channel (the real one, or a stand-in in tests).
#[async_trait]
trait Sink: Send + Sync + 'static {
    /// Waits for send capacity.
    async fn writable(&self) -> Result<(), RtcError>;
    async fn try_send(&self, data: BytesMut) -> Result<(), RtcError>;
    async fn outstanding(&self) -> usize;
}

#[async_trait]
impl Sink for Arc<dyn DataChannel> {
    async fn writable(&self) -> Result<(), RtcError> {
        DataChannel::writable(self.as_ref()).await
    }
    async fn try_send(&self, data: BytesMut) -> Result<(), RtcError> {
        DataChannel::try_send(self.as_ref(), data).await
    }
    async fn outstanding(&self) -> usize {
        self.outstanding_bytes().await.unwrap_or(0)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PumpEnd {
    /// The port closed or the channel is gone.
    Closed,
    /// No send capacity for [`SEND_STALL`]: the channel is alive but carries nothing.
    Stalled,
}

/// Moves packets iroh queued on the port into the channel, paced by the send-buffer limit. Ends when
/// the port closes, the channel refuses sends, or it cannot send for `stall`; `drive` watches the
/// handle and fails the attempt, which closes the port and releases blocked senders.
async fn send_pump(port: Arc<ChannelPort>, sink: impl Sink, stats: Arc<BackendStats>, stall: Duration) -> PumpEnd {
    let mut full_since: Option<Instant> = None;
    while let Some(packet) = poll_fn(|cx| port.poll_next_outbound(cx)).await {
        match timeout(stall, sink.writable()).await {
            Err(_) => return PumpEnd::Stalled,
            Ok(Err(_)) => return PumpEnd::Closed,
            Ok(Ok(())) => {}
        }
        match sink.try_send(BytesMut::from(&packet[..])).await {
            Ok(()) => {
                full_since = None;
                stats.note_buffered(sink.outstanding().await);
            }
            Err(RtcError::ErrSendBufferFull) => {
                stats.dropped_backpressure.fetch_add(1, Relaxed);
                // Writable but still full for the whole stall window: nothing drains.
                if full_since.get_or_insert_with(Instant::now).elapsed() >= stall {
                    return PumpEnd::Stalled;
                }
            }
            Err(RtcError::ErrDataChannelNotOpen) => return PumpEnd::Closed,
            Err(_) => {
                stats.dropped_send_error.fetch_add(1, Relaxed);
            }
        }
    }
    PumpEnd::Closed
}

/// Aborts the pump and closes the port when dropped, so nothing queued outlives the attempt.
struct Open {
    port: Arc<ChannelPort>,
    pump: JoinHandle<PumpEnd>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.pump.abort();
        self.port.close();
    }
}

pub(super) async fn run(p: Params, mut ctx: Ctx) {
    let emit = ctx.emit.clone();
    let failed = |f: Failure| emit.send(EventKind::Failed(f));
    let (pc_tx, mut pc_rx) = mpsc::channel::<Pc>(256);
    let servers = if p.stun_urls.is_empty() { vec![] } else { vec![RTCIceServer { urls: p.stun_urls.clone(), ..Default::default() }] };
    let config = RTCConfigurationBuilder::new().with_ice_servers(servers).build();
    let bind = if p.loopback { "127.0.0.1:0" } else { "0.0.0.0:0" };
    let built = PeerConnectionBuilder::<String>::new()
        .with_udp_addrs(vec![bind.to_string()])
        .with_configuration(config)
        .with_handler(Arc::new(Handler { tx: pc_tx }))
        .with_data_channel_send_buffer_limit(QUEUE_BYTES)
        .build()
        .await;
    let Ok(pc) = built else { return failed(Failure::Setup) };

    // The whole negotiation races cancellation and the opening deadline, so a call stuck inside it
    // (set_remote_description, create_answer, ...) cannot hold the task; dropping it releases the rest.
    let opened = AtomicBool::new(false);
    let outcome = guarded(ctx.cancel.clone(), p.open_timeout, &opened, drive(&p, &mut ctx, &pc, &mut pc_rx, &opened)).await;
    match outcome {
        Outcome::Cancelled => {}
        Outcome::Failed(f) => failed(f),
        Outcome::Closed => emit.send(EventKind::Closed),
    }
    // `drive` has dropped the channel, pump and port by now. Bound the close: a wedged peer
    // connection must not keep the task alive.
    let _ = timeout(std::time::Duration::from_secs(1), pc.close()).await;
}

async fn drive(p: &Params, ctx: &mut Ctx, pc: &impl PeerConnection, pc_rx: &mut mpsc::Receiver<Pc>, opened: &AtomicBool) -> Outcome {
    let emit = ctx.emit.clone();
    let mut local_sdp = String::new();
    let mut remote = Remote::default();
    let mut dc: Option<Arc<dyn DataChannel>> = None;
    let mut open: Option<Open> = None;
    let mut link = Link::new();
    let mut local_ice = 0usize;

    if p.role == Role::Offerer {
        let init = RTCDataChannelInit { ordered: false, max_retransmits: Some(0), ..Default::default() };
        match pc.create_data_channel(super::CHANNEL_LABEL, Some(init)).await {
            Ok(c) => dc = Some(c),
            Err(_) => return Outcome::Failed(Failure::Setup),
        }
        let Ok(offer) = pc.create_offer(None).await else { return Outcome::Failed(Failure::Setup) };
        local_sdp = offer.sdp.clone();
        if pc.set_local_description(offer).await.is_err() {
            return Outcome::Failed(Failure::Setup);
        }
        emit.send(EventKind::LocalSdp(local_sdp.clone()));
    }

    loop {
        let dcp = dc.clone();
        let deadline = link.deadline();
        tokio::select! {
            biased;
            _ = async { match deadline { Some(d) => sleep_until(d).await, None => std::future::pending().await } } => {
                return Outcome::Failed(Failure::GraceExpired);
            }
            end = async { match open.as_mut() { Some(o) => (&mut o.pump).await, None => std::future::pending().await } } => {
                // A pump that ended (stalled sends, refused channel) while ICE may still look fine.
                let _ = end;
                return Outcome::Failed(Failure::ChannelClosed);
            }
            input = ctx.inputs.recv() => {
                let Some(input) = input else { return Outcome::Cancelled };
                match input {
                    Input::RemoteSdp(sdp) => {
                        let embedded = match check_sdp(&sdp) {
                            Ok(n) if remote.sdp.is_none() => n,
                            _ => return Outcome::Failed(Failure::BadSdp),
                        };
                        let desc = match p.role {
                            Role::Offerer => RTCSessionDescription::answer(sdp.clone()),
                            Role::Answerer => RTCSessionDescription::offer(sdp.clone()),
                        };
                        let Ok(desc) = desc else { return Outcome::Failed(Failure::BadSdp) };
                        if pc.set_remote_description(desc).await.is_err() {
                            return Outcome::Failed(Failure::BadSdp);
                        }
                        let staged = remote.installed(sdp, embedded);
                        emit.send(EventKind::RemoteInstalled);
                        if p.role == Role::Answerer {
                            let Ok(answer) = pc.create_answer(None).await else { return Outcome::Failed(Failure::Setup) };
                            local_sdp = answer.sdp.clone();
                            if pc.set_local_description(answer).await.is_err() {
                                return Outcome::Failed(Failure::Setup);
                            }
                            emit.send(EventKind::LocalSdp(local_sdp.clone()));
                        }
                        for c in staged {
                            add_ice(pc, &mut remote, c).await;
                        }
                    }
                    Input::RemoteIce(c) => {
                        if remote.sdp.is_some() {
                            add_ice(pc, &mut remote, c).await;
                        } else {
                            remote.stage(c);
                        }
                    }
                }
            }
            ev = pc_rx.recv() => {
                let Some(ev) = ev else { return Outcome::Cancelled };
                let now = Instant::now();
                match ev {
                    Pc::Ice(e) => {
                        if local_ice >= MAX_ICE_PER_SIDE { continue }
                        if let Ok(init) = e.candidate.to_json() {
                            let c = IceCandidate::normalized(init.candidate, init.sdp_mid, init.sdp_mline_index);
                            if c.acceptable() {
                                local_ice += 1;
                                emit.send(EventKind::LocalIce(c));
                            }
                        }
                    }
                    Pc::IceState(s) => link.set_ice(ice_health(s), now),
                    Pc::ConnState(s) => link.set_conn(conn_health(s), now),
                    Pc::Channel(c) => {
                        // Only the answerer accepts a channel, exactly one, with the declared parameters.
                        if p.role != Role::Answerer || dc.is_some() || !channel_ok(&c).await {
                            return Outcome::Failed(Failure::WrongChannel);
                        }
                        dc = Some(c);
                    }
                }
                if link.is_dead() {
                    return Outcome::Failed(if open.is_some() { Failure::ChannelClosed } else { Failure::Connection });
                }
            }
            ev = async { match &dcp { Some(c) => c.poll().await, None => std::future::pending().await } } => {
                let Some(ev) = ev else { return if open.is_some() { Outcome::Closed } else { Outcome::Failed(Failure::ChannelClosed) } };
                match ev {
                    DataChannelEvent::OnOpen => {
                        let (Some(c), Some(remote_sdp)) = (dc.clone(), remote.sdp.as_deref()) else { return Outcome::Failed(Failure::Setup) };
                        let max_message = negotiated_max_message(&local_sdp, remote_sdp);
                        let addr = directional_addr(p.nonce, p.remote_role());
                        let Ok(port) = p.transport.register_channel(addr.clone(), max_message) else { return Outcome::Failed(Failure::Setup) };
                        let port = Arc::new(port);
                        let pump = tokio::spawn(send_pump(port.clone(), c, ctx.stats.clone(), SEND_STALL));
                        open = Some(Open { port, pump });
                        opened.store(true, Release);
                        emit.send(EventKind::Opened { addr, max_message });
                    }
                    DataChannelEvent::OnMessage(m) => {
                        if m.is_string {
                            return Outcome::Failed(Failure::WrongChannel);
                        }
                        if let Some(o) = &open {
                            // Refused (empty, oversized, queue full) before any further copy.
                            if o.port.admit(m.data.len()) {
                                o.port.push_inbound(Bytes::from(m.data.freeze()));
                            }
                        }
                    }
                    DataChannelEvent::OnClose | DataChannelEvent::OnClosing => {
                        return if open.is_some() { Outcome::Closed } else { Outcome::Failed(Failure::ChannelClosed) };
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn add_ice(pc: &impl PeerConnection, remote: &mut Remote, c: IceCandidate) {
    if !remote.admit(&c) {
        return;
    }
    let init = RTCIceCandidateInit { candidate: c.candidate, sdp_mid: c.mid, sdp_mline_index: c.index, ..Default::default() };
    // A candidate the stack cannot use (wrong family, bad syntax) only costs that candidate.
    let _ = pc.add_ice_candidate(init).await;
}

async fn channel_ok(c: &Arc<dyn DataChannel>) -> bool {
    let (Ok(label), Ok(ordered), Ok(rexmit), Ok(life), Ok(proto), Ok(neg)) =
        (c.label().await, c.ordered().await, c.max_retransmits().await, c.max_packet_life_time().await, c.protocol().await, c.negotiated().await)
    else {
        return false;
    };
    check_channel(&label, ordered, rexmit, life, &proto, neg).is_ok()
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Mutex, atomic::AtomicUsize},
        task::{Context, Poll, Waker},
        time::Duration,
    };

    use anyhow::Result;
    use tokio::sync::watch;
    use iroh::{
        Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr, address_lookup::memory::MemoryLookup, endpoint::presets,
    };
    use iroh_base::CustomAddr;

    use super::super::{Backend, Event, WebRtcTransport};
    use super::*;
    use crate::node::upgrade::{Action, Attempt, Ctx as UpCtx, Phase};

    const ALPN: &[u8] = b"miref-rtc-backend-test/0";
    const WAIT: Duration = Duration::from_secs(15);
    const OPEN: Duration = Duration::from_secs(5);

    fn start(role: Role, nonce: [u8; 16], transport: &WebRtcTransport) -> Backend {
        Backend::start(Params { role, nonce, stun_urls: vec![], transport: transport.clone(), loopback: true, open_timeout: OPEN })
    }

    #[derive(Default)]
    struct Opts {
        /// Rewrites the answerer's SDP on its way to the offerer.
        tamper_answer: Option<fn(&str) -> String>,
        /// Delivers the offerer's first ICE candidate to the answerer before the SDP.
        ice_first: bool,
    }

    /// In-memory signalling between two backends. Returns the opened addresses (offerer's, answerer's).
    async fn connect(off: &mut Backend, ans: &mut Backend, opts: Opts) -> Result<(CustomAddr, CustomAddr), Failure> {
        let (mut a_open, mut b_open) = (None, None);
        let (mut a_installed, mut b_installed) = (false, false);
        let mut held: Option<String> = None;
        let run = async {
            loop {
                if let (Some(a), Some(b)) = (&a_open, &b_open) {
                    return Ok((CustomAddr::clone(a), CustomAddr::clone(b)));
                }
                tokio::select! {
                    ev = off.next_event() => match ev.map(|e| e.kind) {
                        Some(EventKind::LocalSdp(s)) if opts.ice_first => held = Some(s),
                        Some(EventKind::LocalSdp(s)) => ans.push(Input::RemoteSdp(s)).unwrap(),
                        Some(EventKind::LocalIce(c)) => {
                            ans.push(Input::RemoteIce(c)).unwrap();
                            if let Some(s) = held.take() { ans.push(Input::RemoteSdp(s)).unwrap(); }
                        }
                        Some(EventKind::RemoteInstalled) => a_installed = true,
                        Some(EventKind::Opened { addr, .. }) => {
                            assert!(a_installed, "offerer opened before reporting the remote description installed");
                            a_open = Some(addr)
                        }
                        Some(EventKind::Failed(f)) => return Err(f),
                        Some(EventKind::Closed) | None => return Err(Failure::ChannelClosed),
                    },
                    ev = ans.next_event() => match ev.map(|e| e.kind) {
                        Some(EventKind::LocalSdp(s)) => {
                            let s = opts.tamper_answer.map_or(s.clone(), |f| f(&s));
                            off.push(Input::RemoteSdp(s)).unwrap()
                        }
                        Some(EventKind::LocalIce(c)) => off.push(Input::RemoteIce(c)).unwrap(),
                        Some(EventKind::RemoteInstalled) => b_installed = true,
                        Some(EventKind::Opened { addr, .. }) => {
                            assert!(b_installed, "answerer opened before reporting the remote description installed");
                            b_open = Some(addr)
                        }
                        Some(EventKind::Failed(f)) => return Err(f),
                        Some(EventKind::Closed) | None => return Err(Failure::ChannelClosed),
                    },
                }
            }
        };
        tokio::time::timeout(WAIT, run).await.expect("signalling timed out")
    }

    async fn endpoint(rtc: &WebRtcTransport, lookup: &MemoryLookup) -> Result<Endpoint> {
        Ok(Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .address_lookup(lookup.clone())
            .add_custom_transport(Arc::new(rtc.clone()))
            .alpns(vec![ALPN.to_vec()])
            .secret_key(SecretKey::generate())
            .bind()
            .await?)
    }

    fn nonce() -> [u8; 16] {
        SecretKey::generate().to_bytes()[..16].try_into().unwrap()
    }

    /// Real webrtc-rs channel over loopback carrying a real iroh connection: a multi-MiB stream
    /// echoes byte-exact, every byte crossed the channel, and the send buffer stayed bounded.
    #[tokio::test(flavor = "multi_thread")]
    async fn iroh_stream_crosses_a_real_channel_within_the_send_cap() -> Result<()> {
        let (rtc_a, rtc_b) = (WebRtcTransport::new(), WebRtcTransport::new());
        let (look_a, look_b) = (MemoryLookup::new(), MemoryLookup::new());
        let (ep_a, ep_b) = (endpoint(&rtc_a, &look_a).await?, endpoint(&rtc_b, &look_b).await?);
        let n = nonce();
        let (mut off, mut ans) = (start(Role::Offerer, n, &rtc_a), start(Role::Answerer, n, &rtc_b));
        let (to_b, to_a) = connect(&mut off, &mut ans, Opts { ice_first: true, ..Default::default() }).await.map_err(|f| anyhow::anyhow!("{f:?}"))?;
        assert_eq!((to_b.clone(), to_a.clone()), (directional_addr(n, Role::Answerer), directional_addr(n, Role::Offerer)));
        look_a.add_endpoint_info(EndpointAddr::from_parts(ep_b.id(), [TransportAddr::Custom(to_b.clone())]));
        look_b.add_endpoint_info(EndpointAddr::from_parts(ep_a.id(), [TransportAddr::Custom(to_a)]));
        let ep = ep_b.clone();
        tokio::spawn(async move {
            while let Some(incoming) = ep.accept().await {
                let Ok(conn) = incoming.await else { continue };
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
        let conn = ep_a.connect(EndpointAddr::from_parts(ep_b.id(), [TransportAddr::Custom(to_b)]), ALPN).await?;
        let len = 3 * 1024 * 1024;
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let (mut tx, mut rx) = conn.open_bi().await?;
        let w = async {
            tx.write_all(&data).await?;
            tx.finish()?;
            anyhow::Ok(())
        };
        let r = async { Ok::<_, anyhow::Error>(rx.read_to_end(len + 1).await?) };
        let (w, r) = tokio::time::timeout(WAIT, async { tokio::join!(w, r) }).await?;
        w?;
        assert!(r? == data, "echo must be byte-exact");
        let sent = rtc_a.stats().sent_bytes.load(Relaxed);
        assert!(sent >= len as u64 && rtc_b.stats().recv_bytes.load(Relaxed) >= len as u64, "bytes must cross the channel, sent {sent}");
        let (sa, sb) = (off.stats(), ans.stats());
        for s in [sa, sb] {
            let max = s.max_buffered.load(Relaxed);
            assert!(max <= (QUEUE_BYTES + 2048) as u64, "send buffer grew to {max}");
            assert_eq!(s.dropped_send_error.load(Relaxed), 0);
        }
        assert!(sa.max_buffered.load(Relaxed) > 0, "pacing was never observed");
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fingerprint_mismatch_fails_the_attempt_and_never_opens() {
        let (ta, tb) = (WebRtcTransport::new(), WebRtcTransport::new());
        let n = nonce();
        let (mut off, mut ans) = (start(Role::Offerer, n, &ta), start(Role::Answerer, n, &tb));
        let res = connect(&mut off, &mut ans, Opts { tamper_answer: Some(|s| s.to_string()), ..Default::default() }).await;
        assert!(res.is_ok(), "control: untampered pair opens");
        drop((off, ans));

        let (ta, tb) = (WebRtcTransport::new(), WebRtcTransport::new());
        let (mut off, mut ans) = (start(Role::Offerer, n, &ta), start(Role::Answerer, n, &tb));
        // fn pointer: capture-free wrapper around `flip`.
        fn tamper(s: &str) -> String {
            let at = s.find("a=fingerprint:").unwrap();
            let digit = at + s[at..].find(' ').unwrap() + 1;
            let mut b = s.as_bytes().to_vec();
            b[digit] = if b[digit] == b'A' { b'B' } else { b'A' };
            String::from_utf8(b).unwrap()
        }
        let res = connect(&mut off, &mut ans, Opts { tamper_answer: Some(tamper), ..Default::default() }).await;
        assert!(matches!(res, Err(Failure::Connection | Failure::ChannelClosed)), "{res:?}");
        assert_eq!(ta.stats().sent_packets.load(Relaxed), 0);
        assert!(ta.register_channel(directional_addr(n, Role::Answerer), 1200).is_ok(), "nothing stayed registered");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bad_or_repeated_remote_sdp_fails_only_that_attempt() {
        let t = WebRtcTransport::new();
        for second in [false, true] {
            let mut ans = start(Role::Answerer, nonce(), &t);
            if second {
                let offer = {
                    let (t2, n) = (WebRtcTransport::new(), nonce());
                    let mut off = start(Role::Offerer, n, &t2);
                    match off.next_event().await.map(|e| e.kind) {
                        Some(EventKind::LocalSdp(s)) => s,
                        other => panic!("{other:?}"),
                    }
                };
                ans.push(Input::RemoteSdp(offer.clone())).unwrap();
                ans.push(Input::RemoteSdp(offer)).unwrap();
            } else {
                ans.push(Input::RemoteSdp("v=0\r\nm=audio 9 RTP/AVP 0\r\n".into())).unwrap();
            }
            let fail = loop {
                match tokio::time::timeout(WAIT, ans.next_event()).await.unwrap() {
                    Some(Event { kind: EventKind::Failed(f), .. }) => break f,
                    Some(_) => continue,
                    None => panic!("ended without Failed"),
                }
            };
            assert_eq!(fail, Failure::BadSdp);
            assert!(ans.next_event().await.is_none(), "stream ends after Failed");
        }
    }

    /// A peer that opens another channel (other label, or the right label but reliable/ordered)
    /// fails the attempt before anything is registered.
    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_channel_is_rejected_before_registration() -> Result<()> {
        struct Raw(mpsc::Sender<RTCPeerConnectionIceEvent>);
        #[async_trait]
        impl PeerConnectionEventHandler for Raw {
            async fn on_ice_candidate(&self, e: RTCPeerConnectionIceEvent) {
                let _ = self.0.try_send(e);
            }
        }
        for (label, init) in [
            ("evil", RTCDataChannelInit { ordered: false, max_retransmits: Some(0), ..Default::default() }),
            (super::super::CHANNEL_LABEL, RTCDataChannelInit::default()),
        ] {
            let t = WebRtcTransport::new();
            let n = nonce();
            let mut ans = start(Role::Answerer, n, &t);
            let (ice_tx, mut ice_rx) = mpsc::channel(64);
            let raw = PeerConnectionBuilder::<String>::new()
                .with_udp_addrs(vec!["127.0.0.1:0".to_string()])
                .with_configuration(RTCConfigurationBuilder::new().build())
                .with_handler(Arc::new(Raw(ice_tx)))
                .build()
                .await?;
            let _dc = raw.create_data_channel(label, Some(init)).await?;
            let offer = raw.create_offer(None).await?;
            let offer_sdp = offer.sdp.clone();
            raw.set_local_description(offer).await?;
            ans.push(Input::RemoteSdp(offer_sdp)).unwrap();
            let fail = tokio::time::timeout(WAIT, async {
                loop {
                    tokio::select! {
                        ev = ans.next_event() => match ev.map(|e| e.kind) {
                            Some(EventKind::LocalSdp(s)) => raw.set_remote_description(RTCSessionDescription::answer(s).unwrap()).await.unwrap(),
                            Some(EventKind::LocalIce(c)) => {
                                let init = RTCIceCandidateInit { candidate: c.candidate, sdp_mid: c.mid, sdp_mline_index: c.index, ..Default::default() };
                                let _ = raw.add_ice_candidate(init).await;
                            }
                            Some(EventKind::Failed(f)) => break f,
                            Some(EventKind::RemoteInstalled) => {}
                            other => panic!("unexpected {other:?}"),
                        },
                        Some(e) = ice_rx.recv() => {
                            let _ = ans.push(Input::RemoteIce(IceCandidate::normalized(e.candidate.to_json().unwrap().candidate, None, Some(0))));
                        }
                    }
                }
            })
            .await?;
            assert_eq!(fail, Failure::WrongChannel, "{label}");
            assert!(t.register_channel(directional_addr(n, Role::Offerer), 1200).is_ok(), "{label}: channel must not stay registered");
            let _ = raw.close().await;
        }
        Ok(())
    }

    /// Closing a backend frees its address, ends its event stream and the peer sees the channel close;
    /// a backend dropped before opening never registers anything.
    #[tokio::test(flavor = "multi_thread")]
    async fn close_releases_everything_and_the_peer_notices() -> Result<()> {
        let (ta, tb) = (WebRtcTransport::new(), WebRtcTransport::new());
        let n = nonce();
        let (mut off, mut ans) = (start(Role::Offerer, n, &ta), start(Role::Answerer, n, &tb));
        let (to_b, _) = connect(&mut off, &mut ans, Opts::default()).await.map_err(|f| anyhow::anyhow!("{f:?}"))?;
        assert!(ta.register_channel(to_b.clone(), 1200).is_err(), "address is held while open");
        off.close();
        assert!(tokio::time::timeout(WAIT, async { while off.next_event().await.is_some() {} }).await.is_ok(), "stream must end");
        // `drive` dropped its `Open` before the stream ended, so the address is already free.
        assert!(ta.register_channel(to_b.clone(), 1200).is_ok(), "address must be free once the stream ended");
        let peer = tokio::time::timeout(WAIT, async {
            loop {
                match ans.next_event().await.map(|e| e.kind) {
                    Some(EventKind::Closed | EventKind::Failed(_)) | None => break,
                    Some(_) => {}
                }
            }
        })
        .await;
        assert!(peer.is_ok(), "peer must see the channel end");

        let t = WebRtcTransport::new();
        let mut early = start(Role::Offerer, nonce(), &t);
        early.close();
        while early.next_event().await.is_some() {}
        assert_eq!(t.stats().sent_packets.load(Relaxed), 0);
        Ok(())
    }

    // ---- send pump: real saturation, recovery and permanent stalls against a stand-in channel ----

    struct Mock {
        open: watch::Receiver<bool>,
        /// `try_send` answers `ErrSendBufferFull` while this is non-zero (`usize::MAX` = forever).
        spells: Arc<AtomicUsize>,
        log: Arc<Mutex<Vec<Vec<u8>>>>,
        count: Arc<watch::Sender<usize>>,
    }

    struct Probe {
        gate: watch::Sender<bool>,
        spells: Arc<AtomicUsize>,
        log: Arc<Mutex<Vec<Vec<u8>>>>,
        count: Arc<watch::Sender<usize>>,
    }

    fn mock() -> (Mock, Probe) {
        let (gate, open) = watch::channel(false);
        let (spells, log, count) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())), Arc::new(watch::channel(0).0));
        (
            Mock { open, spells: spells.clone(), log: log.clone(), count: count.clone() },
            Probe { gate, spells, log, count },
        )
    }

    #[async_trait]
    impl Sink for Mock {
        async fn writable(&self) -> Result<(), RtcError> {
            self.open.clone().wait_for(|o| *o).await.map(|_| ()).map_err(|_| RtcError::ErrDataChannelNotOpen)
        }
        async fn try_send(&self, data: BytesMut) -> Result<(), RtcError> {
            let left = self.spells.load(Relaxed);
            if left > 0 {
                if left != usize::MAX {
                    self.spells.store(left - 1, Relaxed);
                }
                return Err(RtcError::ErrSendBufferFull);
            }
            self.log.lock().unwrap().push(data.to_vec());
            self.count.send_modify(|n| *n += 1);
            Ok(())
        }
        async fn outstanding(&self) -> usize {
            0
        }
    }

    fn chunk(seq: u32) -> Vec<u8> {
        let mut v = vec![0u8; 1000];
        v[..4].copy_from_slice(&seq.to_be_bytes());
        v
    }

    fn channel(t: &WebRtcTransport, tag: u8) -> (CustomAddr, Arc<ChannelPort>) {
        let addr = directional_addr([tag; 16], Role::Answerer);
        let port = Arc::new(t.register_channel(addr.clone(), 2000).unwrap());
        (addr, port)
    }

    /// Fills the carrier queue until `poll_send` pushes back; returns how many packets it took.
    fn fill(t: &WebRtcTransport, addr: &CustomAddr) -> u32 {
        let mut seq = 0;
        while let Poll::Ready(r) = t.poll_enqueue(&mut Context::from_waker(Waker::noop()), addr, &chunk(seq)) {
            r.unwrap();
            seq += 1;
            assert!(seq as usize <= QUEUE_BYTES / 1000 + 2, "carrier queue is unbounded");
        }
        seq
    }

    /// Saturation: with the channel gated shut the sender is blocked at the queue limit and nothing
    /// is lost; once it opens, everything arrives in order and the blocked sender is released.
    #[tokio::test(flavor = "multi_thread")]
    async fn pump_saturation_blocks_the_sender_then_recovers_in_order_without_loss() {
        let t = WebRtcTransport::new();
        let (addr, port) = channel(&t, 5);
        let (sink, probe) = mock();
        let stats = Arc::new(BackendStats::default());
        let pump = tokio::spawn(send_pump(port.clone(), sink, stats.clone(), Duration::from_secs(60)));
        let queued = fill(&t, &addr);
        assert!(queued as usize >= QUEUE_BYTES / 1000 && queued as usize <= QUEUE_BYTES / 1000 + 1, "queued {queued}");
        assert!(probe.log.lock().unwrap().is_empty(), "the shut gate lets nothing through");
        probe.gate.send(true).unwrap();
        let total = queued + 300;
        tokio::time::timeout(WAIT, async {
            for seq in queued..total {
                poll_fn(|cx| t.poll_enqueue(cx, &addr, &chunk(seq))).await.unwrap();
            }
            probe.count.subscribe().wait_for(|n| *n == total as usize).await.unwrap();
        })
        .await
        .expect("blocked sender must be released and everything delivered");
        let log = probe.log.lock().unwrap();
        assert!(log.iter().enumerate().all(|(i, p)| p[..4] == (i as u32).to_be_bytes()), "order or content broken");
        assert_eq!(stats.dropped_backpressure.load(Relaxed), 0);
        assert!(!pump.is_finished());
        drop(log);
        port.close();
        assert_eq!(tokio::time::timeout(WAIT, pump).await.unwrap().unwrap(), PumpEnd::Closed);
    }

    /// Permanent stall (no capacity ever): the pump gives up, and closing the port releases the
    /// blocked sender and turns later sends into counted drops (what `drive` does on `Stalled`).
    #[tokio::test(flavor = "multi_thread")]
    async fn pump_without_capacity_stalls_and_closing_the_port_releases_the_sender() {
        let t = WebRtcTransport::new();
        let (addr, port) = channel(&t, 6);
        let (sink, _probe) = mock();
        let pump = tokio::spawn(send_pump(port.clone(), sink, Arc::new(BackendStats::default()), Duration::from_millis(200)));
        fill(&t, &addr);
        assert_eq!(tokio::time::timeout(WAIT, pump).await.unwrap().unwrap(), PumpEnd::Stalled);
        let woken = Arc::new(AtomicBool::new(false));
        struct W(Arc<AtomicBool>);
        impl std::task::Wake for W {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Relaxed);
            }
        }
        let waker = Waker::from(Arc::new(W(woken.clone())));
        // The pump took one packet before it stalled, so top the queue up again first.
        while let Poll::Ready(r) = t.poll_enqueue(&mut Context::from_waker(Waker::noop()), &addr, &chunk(0)) {
            r.unwrap();
        }
        assert!(t.poll_enqueue(&mut Context::from_waker(&waker), &addr, &chunk(0)).is_pending(), "still blocked behind the dead channel");
        port.close();
        assert!(woken.load(Relaxed), "closing releases the blocked sender");
        assert!(matches!(t.poll_enqueue(&mut Context::from_waker(&waker), &addr, &chunk(0)), Poll::Ready(Ok(()))));
        assert_eq!(t.stats().dropped_unknown_addr.load(Relaxed), 1);
    }

    /// A short run of `ErrSendBufferFull` drops those packets (UDP-like) and the pump carries on;
    /// a send buffer that stays full for the whole window ends the pump as stalled.
    #[tokio::test(flavor = "multi_thread")]
    async fn short_full_spell_is_survived_and_a_permanent_one_stalls() {
        let t = WebRtcTransport::new();
        let (addr, port) = channel(&t, 7);
        let (sink, probe) = mock();
        probe.gate.send(true).unwrap();
        probe.spells.store(3, Relaxed);
        let stats = Arc::new(BackendStats::default());
        let pump = tokio::spawn(send_pump(port.clone(), sink, stats.clone(), Duration::from_secs(60)));
        tokio::time::timeout(WAIT, async {
            for seq in 0..10 {
                poll_fn(|cx| t.poll_enqueue(cx, &addr, &chunk(seq))).await.unwrap();
            }
            probe.count.subscribe().wait_for(|n| *n == 7).await.unwrap();
        })
        .await
        .unwrap();
        assert_eq!(stats.dropped_backpressure.load(Relaxed), 3);
        assert!(!pump.is_finished(), "a short spell must not end the pump");
        port.close();
        assert_eq!(tokio::time::timeout(WAIT, pump).await.unwrap().unwrap(), PumpEnd::Closed);

        let (addr, port) = channel(&t, 8);
        let (sink, probe) = mock();
        probe.gate.send(true).unwrap();
        probe.spells.store(usize::MAX, Relaxed);
        let stats = Arc::new(BackendStats::default());
        let pump = tokio::spawn(send_pump(port.clone(), sink, stats.clone(), Duration::from_millis(100)));
        // iroh keeps retransmitting, so keep feeding while the buffer never drains.
        let t2 = t.clone();
        let feeder = tokio::spawn(async move {
            for seq in 0.. {
                poll_fn(|cx| t2.poll_enqueue(cx, &addr, &chunk(seq))).await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(tokio::time::timeout(WAIT, pump).await.unwrap().unwrap(), PumpEnd::Stalled);
        feeder.abort();
        assert!(stats.dropped_backpressure.load(Relaxed) > 0 && probe.log.lock().unwrap().is_empty());
    }

    /// The upgrade state machine and two real backends together: signalling only through the
    /// state machine's actions, trickle ICE staged until `RemoteInstalled`, `Opened` only reachable
    /// through `backend_open` (which needs the remote description installed).
    #[tokio::test(flavor = "multi_thread")]
    async fn state_machine_drives_two_real_backends_to_open() {
        const SID: u64 = 11;
        let n = nonce();
        let eligible = vec!["b".to_string()];
        let ctx = UpCtx { now: crate::rt::Instant::now(), eligible: &eligible, room: true };
        let (ta, tb) = (WebRtcTransport::new(), WebRtcTransport::new());
        let mut att = [Attempt::new([1; 32], [2; 32], SID), Attempt::new([2; 32], [1; 32], SID)];
        let mut be: [Option<Backend>; 2] = [None, None];
        let tr = [&ta, &tb];
        let mut opened: [Option<CustomAddr>; 2] = [None, None];
        let mut work: Vec<(usize, Action)> = att[0].start_offer(SID, &ctx, n).into_iter().map(|a| (0, a)).collect();

        async fn next(b: &mut Option<Backend>) -> Option<Event> {
            match b {
                Some(b) => b.next_event().await,
                None => std::future::pending().await,
            }
        }

        let run = async {
            loop {
                while let Some((side, action)) = work.pop() {
                    match action {
                        Action::StartOfferer { nonce, .. } => be[side] = Some(start(Role::Offerer, nonce, tr[side])),
                        Action::StartAnswerer { nonce, sdp, .. } => {
                            let b = start(Role::Answerer, nonce, tr[side]);
                            b.push(Input::RemoteSdp(sdp)).unwrap();
                            be[side] = Some(b);
                        }
                        Action::SetRemoteAnswer { sdp, .. } => be[side].as_ref().unwrap().push(Input::RemoteSdp(sdp)).unwrap(),
                        Action::AddRemoteIce { candidate, mid, index, .. } => {
                            let c = IceCandidate::normalized(candidate, Some(mid), Some(index));
                            be[side].as_ref().unwrap().push(Input::RemoteIce(c)).unwrap();
                        }
                        Action::Send(env) => {
                            let out = att[1 - side].on_message(SID, &ctx, env);
                            work.extend(out.into_iter().map(|a| (1 - side, a)));
                        }
                        Action::Opened { .. } => {}
                        Action::Close { .. } => panic!("unexpected close"),
                    }
                }
                if opened.iter().all(Option::is_some) {
                    return;
                }
                let (side, ev) = {
                    let (b0, b1) = be.split_at_mut(1);
                    tokio::select! {
                        ev = next(&mut b0[0]) => (0, ev),
                        ev = next(&mut b1[0]) => (1, ev),
                    }
                };
                let Some(ev) = ev else { panic!("backend {side} ended early") };
                let out = match ev.kind {
                    EventKind::LocalSdp(s) => att[side].local_description(SID, n, s),
                    EventKind::LocalIce(c) => att[side].local_ice(SID, n, c.candidate, c.mid.unwrap_or_default(), c.index.unwrap_or(0)),
                    EventKind::RemoteInstalled => att[side].remote_description_installed(SID, n),
                    EventKind::Opened { addr, .. } => {
                        let out = att[side].backend_open(SID, n);
                        assert!(matches!(out[..], [Action::Opened { .. }]), "backend_open refused: remote description not reported installed?");
                        opened[side] = Some(CustomAddr::clone(&addr));
                        out
                    }
                    EventKind::Failed(f) => panic!("backend {side} failed: {f:?}"),
                    EventKind::Closed => Vec::new(),
                };
                work.extend(out.into_iter().map(|a| (side, a)));
            }
        };
        tokio::time::timeout(WAIT, run).await.expect("state machine and backends must open together");
        assert!(att.iter().all(|a| a.phase() == Phase::Open));
        assert_eq!(opened[0], Some(directional_addr(n, Role::Answerer)));
        assert_eq!(opened[1], Some(directional_addr(n, Role::Offerer)));
    }
}
