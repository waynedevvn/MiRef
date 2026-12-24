//! Browser backend: `RTCPeerConnection` driven from the Window's local task queue.
//!
//! Same contract as `native.rs`: one task, one `select!` loop, every JS callback only pushes a small
//! message into a queue (or, for inbound packets, straight into the carrier port). Closing the
//! attempt clears every handler, drops every closure and closes the channel, the connection and the
//! port, so no callback or queued send outlives it.

use std::{
    cell::RefCell,
    future::poll_fn,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Release},
    },
};

use bytes::Bytes;
use js_sys::{Function, Reflect, Uint8Array};
use n0_future::time::{Instant, sleep_until};
use tokio::sync::mpsc;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    MessageEvent, RtcConfiguration, RtcDataChannel, RtcDataChannelEvent, RtcDataChannelInit, RtcDataChannelState, RtcDataChannelType, RtcIceCandidateInit,
    RtcIceConnectionState, RtcIceServer, RtcPeerConnection, RtcPeerConnectionIceEvent, RtcPeerConnectionState, RtcSdpType, RtcSessionDescriptionInit,
};

use super::{
    Ctx, EventKind, Failure, Health, IceCandidate, Input, Link, MAX_ICE_PER_SIDE, Outcome, PAUSE_BUFFERED, Params, RESUME_BUFFERED, Remote, Role, SEND_STALL,
    carrier::{ChannelPort, directional_addr},
    check_channel, check_sdp, guarded, negotiated_max_message,
};

/// Everything the page reports, funnelled into the task's single loop. Inbound packets are the
/// exception: they go straight to the port, bounded by its own queue.
enum Pc {
    Ice(Option<IceCandidate>),
    IceState(RtcIceConnectionState),
    ConnState(RtcPeerConnectionState),
    Channel(DcHooks),
    DcOpen,
    DcClose,
    DcText,
    BufferedLow,
}

type Inbound = Rc<RefCell<Option<Arc<ChannelPort>>>>;
type Cb<T> = Closure<dyn FnMut(T)>;

fn set_cb(f: &Function) -> Option<&Function> {
    Some(f)
}

/// The peer connection and its handlers. Dropping clears the handlers first, then closes.
struct PcHooks {
    pc: RtcPeerConnection,
    _ice: Cb<RtcPeerConnectionIceEvent>,
    _ice_state: Cb<JsValue>,
    _conn_state: Cb<JsValue>,
    _on_dc: Cb<RtcDataChannelEvent>,
}

impl PcHooks {
    fn new(pc: RtcPeerConnection, tx: &mpsc::Sender<Pc>, inbound: &Inbound) -> Self {
        let t = tx.clone();
        let _ice = Closure::wrap(Box::new(move |e: RtcPeerConnectionIceEvent| {
            let c = e.candidate().map(|c| IceCandidate::normalized(c.candidate(), c.sdp_mid(), c.sdp_m_line_index()));
            let _ = t.try_send(Pc::Ice(c));
        }) as Box<dyn FnMut(_)>);
        pc.set_onicecandidate(set_cb(_ice.as_ref().unchecked_ref()));

        let (t, p) = (tx.clone(), pc.clone());
        let _ice_state = Closure::wrap(Box::new(move |_: JsValue| {
            let _ = t.try_send(Pc::IceState(p.ice_connection_state()));
        }) as Box<dyn FnMut(_)>);
        pc.set_oniceconnectionstatechange(set_cb(_ice_state.as_ref().unchecked_ref()));

        let (t, p) = (tx.clone(), pc.clone());
        let _conn_state = Closure::wrap(Box::new(move |_: JsValue| {
            let _ = t.try_send(Pc::ConnState(p.connection_state()));
        }) as Box<dyn FnMut(_)>);
        pc.set_onconnectionstatechange(set_cb(_conn_state.as_ref().unchecked_ref()));

        // The channel's handlers are installed right here, before the browser can fire `open`.
        let (t, ib) = (tx.clone(), inbound.clone());
        let _on_dc = Closure::wrap(Box::new(move |e: RtcDataChannelEvent| {
            let _ = t.try_send(Pc::Channel(DcHooks::new(e.channel(), &t, &ib)));
        }) as Box<dyn FnMut(_)>);
        pc.set_ondatachannel(set_cb(_on_dc.as_ref().unchecked_ref()));
        Self { pc, _ice, _ice_state, _conn_state, _on_dc }
    }
}

impl Drop for PcHooks {
    fn drop(&mut self) {
        self.pc.set_onicecandidate(None);
        self.pc.set_oniceconnectionstatechange(None);
        self.pc.set_onconnectionstatechange(None);
        self.pc.set_ondatachannel(None);
        self.pc.close();
    }
}

struct DcHooks {
    dc: RtcDataChannel,
    _open: Cb<JsValue>,
    _close: Cb<JsValue>,
    _error: Cb<JsValue>,
    _message: Cb<MessageEvent>,
    _low: Cb<JsValue>,
}

impl DcHooks {
    fn new(dc: RtcDataChannel, tx: &mpsc::Sender<Pc>, inbound: &Inbound) -> Self {
        dc.set_binary_type(RtcDataChannelType::Arraybuffer);
        dc.set_buffered_amount_low_threshold(RESUME_BUFFERED as u32);
        let mk = |ev: fn() -> Pc| {
            let t = tx.clone();
            Closure::wrap(Box::new(move |_: JsValue| {
                let _ = t.try_send(ev());
            }) as Box<dyn FnMut(_)>)
        };
        let _open = mk(|| Pc::DcOpen);
        let _close = mk(|| Pc::DcClose);
        let _error = mk(|| Pc::DcClose);
        let _low = mk(|| Pc::BufferedLow);
        let (t, ib) = (tx.clone(), inbound.clone());
        let _message = Closure::wrap(Box::new(move |e: MessageEvent| {
            let data = e.data();
            if data.is_instance_of::<js_sys::ArrayBuffer>() {
                if let Some(port) = &*ib.borrow() {
                    // Refuse empty, oversize and over-bound messages by length, before any copy.
                    let len = data.unchecked_ref::<js_sys::ArrayBuffer>().byte_length() as usize;
                    if port.admit(len) {
                        port.push_inbound(Bytes::from(Uint8Array::new(&data).to_vec()));
                    }
                }
            } else {
                // Text (or anything that is not a binary packet) is not part of this protocol.
                let _ = t.try_send(Pc::DcText);
            }
        }) as Box<dyn FnMut(_)>);
        dc.set_onopen(set_cb(_open.as_ref().unchecked_ref()));
        dc.set_onclose(set_cb(_close.as_ref().unchecked_ref()));
        dc.set_onerror(set_cb(_error.as_ref().unchecked_ref()));
        dc.set_onmessage(set_cb(_message.as_ref().unchecked_ref()));
        dc.set_onbufferedamountlow(set_cb(_low.as_ref().unchecked_ref()));
        Self { dc, _open, _close, _error, _message, _low }
    }

    /// `true` when the channel has exactly the declared parameters. `ordered`, `protocol` and
    /// `negotiated` are read reflectively (not in web-sys' typed surface).
    fn is_declared(&self) -> bool {
        let get = |k: &str| Reflect::get(&self.dc, &JsValue::from_str(k)).unwrap_or(JsValue::UNDEFINED);
        let ordered = get("ordered").as_bool().unwrap_or(true);
        let protocol = get("protocol").as_string().unwrap_or_else(|| "?".into());
        let negotiated = get("negotiated").as_bool().unwrap_or(true);
        check_channel(&self.dc.label(), ordered, self.dc.max_retransmits(), self.dc.max_packet_life_time(), &protocol, negotiated).is_ok()
    }
}

impl Drop for DcHooks {
    fn drop(&mut self) {
        self.dc.set_onopen(None);
        self.dc.set_onclose(None);
        self.dc.set_onerror(None);
        self.dc.set_onmessage(None);
        self.dc.set_onbufferedamountlow(None);
        self.dc.close();
    }
}

/// Drops the port's reference from the callback side and closes it.
struct Open {
    port: Arc<ChannelPort>,
    inbound: Inbound,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.inbound.borrow_mut().take();
        self.port.close();
    }
}

fn ice_health(s: RtcIceConnectionState) -> Health {
    match s {
        RtcIceConnectionState::Disconnected => Health::Disconnected,
        RtcIceConnectionState::Failed | RtcIceConnectionState::Closed => Health::Dead,
        _ => Health::Ok,
    }
}

fn conn_health(s: RtcPeerConnectionState) -> Health {
    match s {
        RtcPeerConnectionState::Disconnected => Health::Disconnected,
        RtcPeerConnectionState::Failed | RtcPeerConnectionState::Closed => Health::Dead,
        _ => Health::Ok,
    }
}

/// `true` if the page has a usable `RTCPeerConnection` (workers, old or locked-down browsers do not).
pub(super) fn supported() -> bool {
    Reflect::get(&js_sys::global(), &JsValue::from_str("RTCPeerConnection")).map(|v| v.is_function()).unwrap_or(false)
}

fn new_pc(stun: &[String]) -> Result<RtcPeerConnection, JsValue> {
    let cfg = RtcConfiguration::new();
    if !stun.is_empty() {
        let urls = js_sys::Array::new();
        for u in stun {
            urls.push(&JsValue::from_str(u));
        }
        let server = RtcIceServer::new();
        server.set_urls(&urls);
        cfg.set_ice_servers(&js_sys::Array::of1(&server));
    }
    RtcPeerConnection::new_with_configuration(&cfg)
}

pub(super) async fn run(p: Params, mut ctx: Ctx) {
    let emit = ctx.emit.clone();
    if !supported() {
        return emit.send(EventKind::Failed(Failure::Unsupported));
    }
    let (tx, mut rx) = mpsc::channel::<Pc>(256);
    let inbound: Inbound = Rc::new(RefCell::new(None));
    let pc = match new_pc(&p.stun_urls) {
        Ok(pc) => pc,
        Err(_) => return emit.send(EventKind::Failed(Failure::Unsupported)),
    };
    let hooks = PcHooks::new(pc, &tx, &inbound);
    // The whole negotiation races cancellation and the opening deadline, so a promise that never
    // settles cannot hold the task; dropping it drops the channel and port it owns.
    let opened = AtomicBool::new(false);
    let outcome = guarded(ctx.cancel.clone(), p.open_timeout, &opened, drive(&p, &mut ctx, &hooks.pc, &tx, &mut rx, &inbound, &opened)).await;
    match outcome {
        Outcome::Cancelled => {}
        Outcome::Failed(f) => emit.send(EventKind::Failed(f)),
        Outcome::Closed => emit.send(EventKind::Closed),
    }
    // `drive` has already dropped the channel and port; this clears the connection's handlers and closes it.
    drop(hooks);
}

async fn promise(p: js_sys::Promise) -> Result<JsValue, JsValue> {
    JsFuture::from(p).await
}

fn sdp_of(desc: &JsValue) -> Option<String> {
    Reflect::get(desc, &JsValue::from_str("sdp")).ok()?.as_string()
}

fn description(kind: RtcSdpType, sdp: &str) -> RtcSessionDescriptionInit {
    let d = RtcSessionDescriptionInit::new(kind);
    d.set_sdp(sdp);
    d
}

/// Creates the local description (offer or answer), installs it and returns its SDP.
async fn local_description(pc: &RtcPeerConnection, offer: bool) -> Result<String, ()> {
    let created = promise(if offer { pc.create_offer() } else { pc.create_answer() }).await.map_err(|_| ())?;
    let sdp = sdp_of(&created).ok_or(())?;
    let kind = if offer { RtcSdpType::Offer } else { RtcSdpType::Answer };
    promise(pc.set_local_description(&description(kind, &sdp))).await.map_err(|_| ())?;
    Ok(sdp)
}

async fn add_ice(pc: &RtcPeerConnection, remote: &mut Remote, c: IceCandidate) {
    if !remote.admit(&c) {
        return;
    }
    let init = RtcIceCandidateInit::new(&c.candidate);
    init.set_sdp_mid(c.mid.as_deref());
    init.set_sdp_m_line_index(c.index);
    // A candidate the browser rejects only costs that candidate.
    let _ = promise(pc.add_ice_candidate_with_opt_rtc_ice_candidate_init(Some(&init))).await;
}

async fn drive(p: &Params, ctx: &mut Ctx, pc: &RtcPeerConnection, tx: &mpsc::Sender<Pc>, rx: &mut mpsc::Receiver<Pc>, inbound: &Inbound, opened: &AtomicBool) -> Outcome {
    let emit = ctx.emit.clone();
    let mut local_sdp = String::new();
    let mut remote = Remote::default();
    let mut dc: Option<DcHooks> = None;
    let mut open: Option<Open> = None;
    let mut paused = false;
    // When the pump paused on a full send buffer; no `bufferedamountlow` for `SEND_STALL` = dead path.
    let mut paused_since: Option<Instant> = None;
    let mut link = Link::new();
    let mut local_ice = 0usize;

    if p.role == Role::Offerer {
        let init = RtcDataChannelInit::new();
        init.set_ordered(false);
        init.set_max_retransmits(0);
        dc = Some(DcHooks::new(pc.create_data_channel_with_data_channel_dict(super::CHANNEL_LABEL, &init), tx, inbound));
        match local_description(pc, true).await {
            Ok(sdp) => {
                local_sdp = sdp;
                emit.send(EventKind::LocalSdp(local_sdp.clone()));
            }
            Err(()) => return Outcome::Failed(Failure::Setup),
        }
    }

    loop {
        let deadline = link.deadline();
        let port = open.as_ref().filter(|_| !paused).map(|o| o.port.clone());
        tokio::select! {
            biased;
            _ = async { match deadline { Some(d) => sleep_until(d).await, None => std::future::pending().await } } => {
                return Outcome::Failed(Failure::GraceExpired);
            }
            _ = async { match paused_since { Some(t) => sleep_until(t + SEND_STALL).await, None => std::future::pending().await } } => {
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
                        let kind = if p.role == Role::Offerer { RtcSdpType::Answer } else { RtcSdpType::Offer };
                        if promise(pc.set_remote_description(&description(kind, &sdp))).await.is_err() {
                            return Outcome::Failed(Failure::BadSdp);
                        }
                        let staged = remote.installed(sdp, embedded);
                        emit.send(EventKind::RemoteInstalled);
                        if p.role == Role::Answerer {
                            match local_description(pc, false).await {
                                Ok(sdp) => {
                                    local_sdp = sdp;
                                    emit.send(EventKind::LocalSdp(local_sdp.clone()));
                                }
                                Err(()) => return Outcome::Failed(Failure::Setup),
                            }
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
            ev = rx.recv() => {
                let Some(ev) = ev else { return Outcome::Cancelled };
                let now = Instant::now();
                match ev {
                    Pc::Ice(None) => {}
                    Pc::Ice(Some(c)) => {
                        if local_ice < MAX_ICE_PER_SIDE && c.acceptable() {
                            local_ice += 1;
                            emit.send(EventKind::LocalIce(c));
                        }
                    }
                    Pc::IceState(s) => link.set_ice(ice_health(s), now),
                    Pc::ConnState(s) => link.set_conn(conn_health(s), now),
                    Pc::Channel(c) => {
                        // Only the answerer accepts a channel, exactly one, with the declared parameters.
                        if p.role != Role::Answerer || dc.is_some() || !c.is_declared() {
                            return Outcome::Failed(Failure::WrongChannel);
                        }
                        dc = Some(c);
                    }
                    Pc::DcOpen => {
                        let (Some(c), Some(remote_sdp)) = (&dc, remote.sdp.as_deref()) else { return Outcome::Failed(Failure::Setup) };
                        if open.is_some() || c.dc.ready_state() != RtcDataChannelState::Open {
                            continue;
                        }
                        let max_message = negotiated_max_message(&local_sdp, remote_sdp);
                        let addr = directional_addr(p.nonce, p.remote_role());
                        let Ok(port) = p.transport.register_channel(addr.clone(), max_message) else { return Outcome::Failed(Failure::Setup) };
                        let port = Arc::new(port);
                        *inbound.borrow_mut() = Some(port.clone());
                        open = Some(Open { port, inbound: inbound.clone() });
                        opened.store(true, Release);
                        emit.send(EventKind::Opened { addr, max_message });
                    }
                    Pc::DcClose => {
                        return if open.is_some() { Outcome::Closed } else { Outcome::Failed(Failure::ChannelClosed) };
                    }
                    Pc::DcText => return Outcome::Failed(Failure::WrongChannel),
                    Pc::BufferedLow => {
                        paused = false;
                        paused_since = None;
                    }
                }
                if link.is_dead() {
                    return Outcome::Failed(if open.is_some() { Failure::ChannelClosed } else { Failure::Connection });
                }
            }
            // Pump: one packet per turn, paused while the channel's own buffer is full.
            packet = async { match &port { Some(port) => poll_fn(|cx| port.poll_next_outbound(cx)).await, None => std::future::pending().await } } => {
                let (Some(packet), Some(c)) = (packet, &dc) else { return Outcome::Closed };
                match c.dc.send_with_u8_array(&packet) {
                    Ok(()) => {
                        let buffered = c.dc.buffered_amount() as usize;
                        ctx.stats.note_buffered(buffered);
                        if buffered >= PAUSE_BUFFERED {
                            paused = true;
                            paused_since.get_or_insert_with(Instant::now);
                        }
                    }
                    Err(_) if c.dc.ready_state() != RtcDataChannelState::Open => {
                        return Outcome::Failed(Failure::ChannelClosed);
                    }
                    Err(_) => {
                        ctx.stats.dropped_send_error.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use wasm_bindgen_test::*;

    use super::super::{Backend, WebRtcTransport};
    use super::*;

    wasm_bindgen_test_configure!(run_in_browser);

    const OPEN: Duration = Duration::from_secs(8);

    fn start(role: Role, nonce: [u8; 16], t: &WebRtcTransport) -> Backend {
        Backend::start(Params { role, nonce, stun_urls: vec![], transport: t.clone(), loopback: false, open_timeout: OPEN })
    }

    /// Pumps SDP and ICE between two backends until both open (or one fails).
    async fn connect(off: &mut Backend, ans: &mut Backend) -> Result<(), Failure> {
        let (mut a, mut b) = (false, false);
        let (mut a_installed, mut b_installed) = (false, false);
        while !(a && b) {
            tokio::select! {
                ev = off.next_event() => match ev.map(|e| e.kind) {
                    Some(EventKind::LocalSdp(s)) => ans.push(Input::RemoteSdp(s)).unwrap(),
                    Some(EventKind::LocalIce(c)) => ans.push(Input::RemoteIce(c)).unwrap(),
                    Some(EventKind::RemoteInstalled) => a_installed = true,
                    Some(EventKind::Opened { .. }) => {
                        assert!(a_installed, "offerer opened before reporting the remote description installed");
                        a = true
                    }
                    Some(EventKind::Failed(f)) => return Err(f),
                    _ => return Err(Failure::ChannelClosed),
                },
                ev = ans.next_event() => match ev.map(|e| e.kind) {
                    Some(EventKind::LocalSdp(s)) => off.push(Input::RemoteSdp(s)).unwrap(),
                    Some(EventKind::LocalIce(c)) => off.push(Input::RemoteIce(c)).unwrap(),
                    Some(EventKind::RemoteInstalled) => b_installed = true,
                    Some(EventKind::Opened { .. }) => {
                        assert!(b_installed, "answerer opened before reporting the remote description installed");
                        b = true
                    }
                    Some(EventKind::Failed(f)) => return Err(f),
                    _ => return Err(Failure::ChannelClosed),
                },
            }
        }
        Ok(())
    }

    fn nonce(n: u8) -> [u8; 16] {
        [n; 16]
    }

    /// Two real `RTCPeerConnection`s in this page open the channel over host candidates and register
    /// the directional addresses; closing frees them and ends the event stream.
    #[wasm_bindgen_test]
    async fn local_pair_opens_and_close_releases_the_address() {
        let (ta, tb) = (WebRtcTransport::new(), WebRtcTransport::new());
        let n = nonce(7);
        let (mut off, mut ans) = (start(Role::Offerer, n, &ta), start(Role::Answerer, n, &tb));
        connect(&mut off, &mut ans).await.expect("pair must open");
        let addr = directional_addr(n, Role::Answerer);
        assert!(ta.register_channel(addr.clone(), 1200).is_err(), "address is held while open");
        off.close();
        while off.next_event().await.is_some() {}
        assert!(ta.register_channel(addr, 1200).is_ok(), "close must release the address");
        // The peer sees the channel end.
        loop {
            match ans.next_event().await.map(|e| e.kind) {
                Some(EventKind::Closed | EventKind::Failed(_)) | None => break,
                Some(_) => {}
            }
        }
    }

    /// Real iroh endpoints (custom transport only, no relay, no IP) in this page exchange a stream
    /// over the browser's data channels: every byte crosses the carrier and the echo is exact.
    #[wasm_bindgen_test]
    async fn iroh_stream_crosses_a_real_browser_channel() {
        use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr, address_lookup::memory::MemoryLookup, endpoint::presets};
        const ALPN: &[u8] = b"miref-rtc-browser-test/0";
        async fn ep(t: &WebRtcTransport, lookup: &MemoryLookup) -> Endpoint {
            Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .address_lookup(lookup.clone())
                .add_custom_transport(Arc::new(t.clone()))
                .alpns(vec![ALPN.to_vec()])
                .secret_key(SecretKey::generate())
                .bind()
                .await
                .expect("bind")
        }
        let (ta, tb) = (WebRtcTransport::new(), WebRtcTransport::new());
        let (la, lb) = (MemoryLookup::new(), MemoryLookup::new());
        let (ea, eb) = (ep(&ta, &la).await, ep(&tb, &lb).await);
        let n = nonce(9);
        let (mut off, mut ans) = (start(Role::Offerer, n, &ta), start(Role::Answerer, n, &tb));
        connect(&mut off, &mut ans).await.expect("pair must open");
        let (to_b, to_a) = (directional_addr(n, Role::Answerer), directional_addr(n, Role::Offerer));
        la.add_endpoint_info(EndpointAddr::from_parts(eb.id(), [TransportAddr::Custom(to_b.clone())]));
        lb.add_endpoint_info(EndpointAddr::from_parts(ea.id(), [TransportAddr::Custom(to_a)]));
        let server = eb.clone();
        n0_future::task::spawn(async move {
            while let Some(incoming) = server.accept().await {
                let Ok(conn) = incoming.await else { continue };
                n0_future::task::spawn(async move {
                    while let Ok((mut tx, mut rx)) = conn.accept_bi().await {
                        let mut buf = vec![0u8; 16 * 1024];
                        while let Ok(Some(k)) = rx.read(&mut buf).await {
                            if tx.write_all(&buf[..k]).await.is_err() {
                                return;
                            }
                        }
                        let _ = tx.finish();
                    }
                });
            }
        });
        let conn = ea.connect(EndpointAddr::from_parts(eb.id(), [TransportAddr::Custom(to_b)]), ALPN).await.expect("connect");
        let len = 1024 * 1024;
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let (mut tx, mut rx) = conn.open_bi().await.unwrap();
        let w = async {
            tx.write_all(&data).await.unwrap();
            tx.finish().unwrap();
        };
        let r = async { rx.read_to_end(len + 1).await.unwrap() };
        let ((), echoed) = futures_lite_join(w, r).await;
        assert!(echoed == data, "echo must be byte-exact");
        let sent = ta.stats().sent_bytes.load(std::sync::atomic::Ordering::Relaxed);
        assert!(sent >= len as u64 && tb.stats().recv_bytes.load(std::sync::atomic::Ordering::Relaxed) >= len as u64, "bytes must cross the channel, sent {sent}");
        let max = off.stats().max_buffered.load(std::sync::atomic::Ordering::Relaxed);
        assert!(max <= (super::super::carrier::QUEUE_BYTES + 2048) as u64, "send buffer grew to {max}");
        assert!(max > 0, "pacing was never observed");
    }

    async fn futures_lite_join<A: std::future::Future, B: std::future::Future>(a: A, b: B) -> (A::Output, B::Output) {
        n0_future::future::zip(a, b).await
    }

    #[wasm_bindgen_test]
    async fn missing_rtc_peer_connection_is_unsupported() {
        let global = js_sys::global();
        let key = JsValue::from_str("RTCPeerConnection");
        let saved = Reflect::get(&global, &key).unwrap();
        Reflect::set(&global, &key, &JsValue::UNDEFINED).unwrap();
        assert!(!supported());
        let t = WebRtcTransport::new();
        let mut b = start(Role::Offerer, nonce(1), &t);
        let ev = b.next_event().await.map(|e| e.kind);
        Reflect::set(&global, &key, &saved).unwrap();
        assert!(matches!(ev, Some(EventKind::Failed(Failure::Unsupported))), "{ev:?}");
        assert!(b.next_event().await.is_none());
    }

    #[wasm_bindgen_test]
    async fn closing_before_open_registers_nothing() {
        let t = WebRtcTransport::new();
        let n = nonce(3);
        let mut b = start(Role::Offerer, n, &t);
        b.close();
        while b.next_event().await.is_some() {}
        assert!(t.register_channel(directional_addr(n, Role::Answerer), 1200).is_ok());
    }

    #[wasm_bindgen_test]
    async fn bad_remote_sdp_fails_the_attempt() {
        let t = WebRtcTransport::new();
        let mut b = start(Role::Answerer, nonce(4), &t);
        b.push(Input::RemoteSdp("v=0\r\nm=audio 9 RTP/AVP 0\r\n".into())).unwrap();
        loop {
            match b.next_event().await.map(|e| e.kind) {
                Some(EventKind::Failed(f)) => return assert_eq!(f, Failure::BadSdp),
                Some(_) => {}
                None => panic!("ended without Failed"),
            }
        }
    }
}
