//! WebRTC data-channel path for iroh connections: config, packet carrier and the two peer-connection
//! backends (`browser` on wasm, `native` webrtc-rs on Tokio). Signalling and session management live
//! in `mesh` and `node`.
//!
//! One backend contract for both targets: a [`Backend`] owns one `RTCPeerConnection` and one
//! unordered `maxRetransmits=0` channel. It takes bounded [`Input`]s (remote SDP / ICE), emits
//! [`Event`]s tagged with the attempt nonce (local SDP / ICE, channel open, failure/close), and on open
//! registers the channel with the [`WebRtcTransport`] under the directional address. Dropping or
//! closing the handle cancels the task and releases the peer connection, listeners, the registered
//! address and every queued packet.
#[cfg(target_arch = "wasm32")]
mod browser;
pub(crate) mod carrier;
pub(crate) mod config;
#[cfg(not(target_arch = "wasm32"))]
mod native;

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed}},
    },
    time::Duration,
};

use iroh_base::CustomAddr;
use n0_future::time::{Instant, sleep_until};
use tokio::sync::{mpsc, watch};

pub(crate) use carrier::{Role, WebRtcTransport};
pub(crate) use config::WebRtcConfig;

/// The one data channel both sides use.
pub const CHANNEL_LABEL: &str = "miref-quic-1";
/// Whole SDP, one trickled candidate, candidates per side (plan: Signalling §4).
pub const MAX_SDP_BYTES: usize = 32 * 1024;
pub const MAX_CANDIDATE_BYTES: usize = 2 * 1024;
pub const MAX_ICE_PER_SIDE: usize = 32;
/// ICE `disconnected` is tolerated this long before the channel counts as dead.
pub const DISCONNECT_GRACE: Duration = Duration::from_secs(3);
/// Backstop for a channel that never opens (ICE up but DTLS failing, silent peer). The session
/// layer owns the real 10 s upgrade budget; this only guarantees the backend cannot linger.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Browser pacing: pause at this much `bufferedAmount`, resume below [`RESUME_BUFFERED`].
pub const PAUSE_BUFFERED: usize = 256 * 1024;
pub const RESUME_BUFFERED: usize = 64 * 1024;
/// A channel that accepts no packet for this long (browser: no low-buffer event; native: no send
/// capacity) is dead for our purposes: the backend fails and frees the address so the relay takes over.
pub const SEND_STALL: Duration = Duration::from_secs(10);
/// Per-path QUIC settings the production endpoint needs while the WebRTC carrier is registered:
/// a silently dead channel path is abandoned after the idle timeout (the spike measured ~3 s fallback).
pub const PATH_IDLE_TIMEOUT: Duration = Duration::from_secs(3);
pub const PATH_KEEP_ALIVE: Duration = Duration::from_secs(2);
const INPUT_QUEUE: usize = 64;
const EVENT_QUEUE: usize = 64;
/// SCTP default when the SDP carries no `a=max-message-size`; the cap for "unlimited".
const DEFAULT_MAX_MESSAGE: usize = 64 * 1024;
const MAX_MESSAGE_CAP: usize = 256 * 1024;

/// A trickled candidate as it travels in `Ctrl::Rtc::Ice`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IceCandidate {
    pub candidate: String,
    pub mid: Option<String>,
    pub index: Option<u16>,
}

impl IceCandidate {
    /// Single bundled data m-section: an empty mid means "none", a missing index means 0.
    pub fn normalized(candidate: String, mid: Option<String>, index: Option<u16>) -> Self {
        Self { candidate, mid: mid.filter(|m| !m.is_empty()), index: Some(index.unwrap_or(0)) }
    }

    /// Plain, bounded, non-relay candidate line.
    pub fn acceptable(&self) -> bool {
        let c = self.candidate.as_str();
        !c.is_empty() && c.len() <= MAX_CANDIDATE_BYTES && c.starts_with("candidate:") && !c.contains(['\r', '\n']) && !is_relay(c)
    }
}

fn is_relay(line: &str) -> bool {
    line.contains(" typ relay")
}

/// Remote inputs (the session has already authenticated and bounded them; the backend checks again).
#[derive(Debug)]
pub enum Input {
    /// The peer's description: an answer for the offerer, an offer for the answerer.
    RemoteSdp(String),
    RemoteIce(IceCandidate),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// No WebRTC in this browser/runtime.
    Unsupported,
    /// Local setup failed (bind, SDP creation, address already registered).
    Setup,
    /// Remote description is not a bounded, data-only description with a DTLS fingerprint.
    BadSdp,
    /// ICE, DTLS (including a fingerprint mismatch) or the connection failed.
    Connection,
    /// `disconnected` outlived [`DISCONNECT_GRACE`].
    GraceExpired,
    /// A channel other than `miref-quic-1` (or with other parameters, or text) appeared.
    WrongChannel,
    /// The channel closed after it opened.
    ChannelClosed,
}

#[derive(Debug)]
pub enum EventKind {
    LocalSdp(String),
    LocalIce(IceCandidate),
    /// Channel open and registered under `addr`; hand that address to iroh for this peer only.
    Opened { addr: CustomAddr, max_message: usize },
    /// The peer's description was installed (after `RemoteSdp` succeeded). The session feeds this to
    /// `upgrade::Attempt::remote_description_installed`, which releases the staged remote ICE and
    /// allows `Opened`. Emitted once, before `Opened`.
    RemoteInstalled,
    Failed(Failure),
    /// Orderly end after open. The event stream ends after `Failed` and `Closed`.
    Closed,
}

/// How one attempt ended (internal to the backends).
pub(crate) enum Outcome {
    Cancelled,
    Failed(Failure),
    Closed,
}

/// Races the whole attempt, including every awaited peer-connection call inside it, against
/// cancellation and the opening deadline. Losing the race drops `attempt`, which drops the channel,
/// pump and port it owns. `opened` is set by the attempt once the channel is registered; from then on
/// the deadline no longer applies.
pub(crate) async fn guarded(mut cancel: watch::Receiver<bool>, open_timeout: Duration, opened: &AtomicBool, attempt: impl Future<Output = Outcome>) -> Outcome {
    let deadline = Instant::now() + open_timeout;
    tokio::select! {
        biased;
        _ = Ctx::cancelled(&mut cancel) => Outcome::Cancelled,
        _ = async {
            sleep_until(deadline).await;
            if opened.load(Acquire) {
                std::future::pending::<()>().await
            }
        } => Outcome::Failed(Failure::Connection),
        outcome = attempt => outcome,
    }
}

/// Remote-description bookkeeping shared by both backends: ICE may arrive before the SDP and is
/// staged until it is installed; the per-side budget covers candidates embedded in the SDP and trickled ones.
#[derive(Default)]
pub(crate) struct Remote {
    pub sdp: Option<String>,
    staged: Vec<IceCandidate>,
    added: usize,
}

impl Remote {
    /// The description was installed: remember it and charge its embedded candidates.
    pub fn installed(&mut self, sdp: String, embedded: usize) -> Vec<IceCandidate> {
        self.sdp = Some(sdp);
        self.added = embedded;
        std::mem::take(&mut self.staged)
    }

    /// Stages a candidate that arrived before the description (bounded).
    pub fn stage(&mut self, c: IceCandidate) {
        if self.staged.len() < MAX_ICE_PER_SIDE {
            self.staged.push(c);
        }
    }

    /// `true` if `c` may be handed to the stack; charges the per-side budget.
    pub fn admit(&mut self, c: &IceCandidate) -> bool {
        if self.added >= MAX_ICE_PER_SIDE || !c.acceptable() {
            return false;
        }
        self.added += 1;
        true
    }
}

/// QUIC transport settings of the production endpoint (and of the tests that must match it). With
/// the WebRTC carrier on, every path gets the short idle timeout and keep-alive so a silently dead
/// channel path is dropped; with it off the config is exactly the relay-only one.
pub(crate) fn transport_config(rtc: bool) -> anyhow::Result<iroh::endpoint::QuicTransportConfigBuilder> {
    let mut tc = iroh::endpoint::QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(3))
        .max_idle_timeout(Some(Duration::from_secs(12).try_into()?))
        // Many small files over the relay: BBR keeps its speed from one to the next, where CUBIC took anything from
        // 1.1 to 6.4 s for the same 100 pictures (25/12/2026, 54 ms round trip).
        .congestion_controller_factory(std::sync::Arc::new(noq_proto::congestion::Bbr3Config::default()));
    if rtc {
        tc = tc.default_path_max_idle_timeout(PATH_IDLE_TIMEOUT).default_path_keep_alive_interval(PATH_KEEP_ALIVE);
    }
    Ok(tc)
}

/// Every callback result carries the attempt nonce so a stale one can be ignored.
#[derive(Debug)]
pub struct Event {
    pub nonce: [u8; 16],
    pub kind: EventKind,
}

pub struct Params {
    /// Our role: the offerer creates the channel, the answerer accepts it.
    pub role: Role,
    pub nonce: [u8; 16],
    pub stun_urls: Vec<String>,
    pub transport: WebRtcTransport,
    /// Native only: gather loopback host candidates only (tests). Browsers ignore it.
    pub loopback: bool,
    /// Fail with [`Failure::Connection`] if the channel is not open by then.
    pub open_timeout: Duration,
}

impl Params {
    pub fn remote_role(&self) -> Role {
        match self.role {
            Role::Offerer => Role::Answerer,
            Role::Answerer => Role::Offerer,
        }
    }
}

/// Backend-side counters (the carrier's own live in [`carrier::CarrierStats`]).
#[derive(Debug, Default)]
pub struct BackendStats {
    /// Packets dropped because the channel's send buffer was full.
    pub dropped_backpressure: AtomicU64,
    /// Packets the channel refused (closed, too large).
    pub dropped_send_error: AtomicU64,
    /// Highest channel send-buffer fill seen after a send.
    pub max_buffered: AtomicU64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PushError {
    Full,
    Closed,
}

/// Handle to one running backend. Not `Clone`; dropping it cancels the attempt.
pub struct Backend {
    nonce: [u8; 16],
    inputs: mpsc::Sender<Input>,
    events: mpsc::Receiver<Event>,
    cancel: watch::Sender<bool>,
    stats: Arc<BackendStats>,
}

impl Backend {
    /// Spawns the backend task (Tokio on native, the Window's local task queue on wasm).
    pub fn start(params: Params) -> Self {
        let (inputs, input_rx) = mpsc::channel(INPUT_QUEUE);
        let (event_tx, events) = mpsc::channel(EVENT_QUEUE);
        let (cancel, cancel_rx) = watch::channel(false);
        let stats = Arc::new(BackendStats::default());
        let nonce = params.nonce;
        let ctx = Ctx { emit: Emit { nonce, tx: event_tx }, inputs: input_rx, cancel: cancel_rx, stats: stats.clone() };
        #[cfg(not(target_arch = "wasm32"))]
        tokio::spawn(native::run(params, ctx));
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(browser::run(params, ctx));
        Self { nonce, inputs, events, cancel, stats }
    }

    pub fn nonce(&self) -> [u8; 16] {
        self.nonce
    }

    pub fn stats(&self) -> &Arc<BackendStats> {
        &self.stats
    }

    /// Never waits: a full queue is the caller's cue to abort the attempt.
    pub fn push(&self, input: Input) -> Result<(), PushError> {
        self.inputs.try_send(input).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => PushError::Full,
            mpsc::error::TrySendError::Closed(_) => PushError::Closed,
        })
    }

    /// `None` once the backend has finished (after `Failed`/`Closed`, or after `close`).
    pub async fn next_event(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Cancels the task; it releases everything it holds. Idempotent.
    pub fn close(&self) {
        let _ = self.cancel.send(true);
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.close();
    }
}

/// What the spawned task gets besides [`Params`].
pub(crate) struct Ctx {
    pub emit: Emit,
    pub inputs: mpsc::Receiver<Input>,
    pub cancel: watch::Receiver<bool>,
    pub stats: Arc<BackendStats>,
}

impl Ctx {
    /// Resolves when the owner closed or dropped the handle.
    pub async fn cancelled(cancel: &mut watch::Receiver<bool>) {
        while !*cancel.borrow_and_update() {
            if cancel.changed().await.is_err() {
                return;
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Emit {
    nonce: [u8; 16],
    tx: mpsc::Sender<Event>,
}

impl Emit {
    /// The queue holds more than a full attempt can produce (<= 32 ICE + a handful), so a full
    /// queue only happens when the owner is gone; the event is dropped then.
    pub fn send(&self, kind: EventKind) {
        let _ = self.tx.try_send(Event { nonce: self.nonce, kind });
    }
}

impl BackendStats {
    pub(crate) fn note_buffered(&self, now: usize) {
        self.max_buffered.fetch_max(now as u64, Relaxed);
    }
}

// ---- pure helpers shared by both backends ---------------------------------------------------

/// A bounded, data-only description: exactly one `m=application … webrtc-datachannel` section, a
/// DTLS fingerprint, no relay candidates, at most [`MAX_ICE_PER_SIDE`] embedded candidates of at most
/// [`MAX_CANDIDATE_BYTES`] each. Returns the embedded candidate count, which the caller charges to the
/// per-side ICE budget. The browser/webrtc-rs verifies the fingerprint itself.
pub fn check_sdp(sdp: &str) -> Result<usize, Failure> {
    if sdp.is_empty() || sdp.len() > MAX_SDP_BYTES {
        return Err(Failure::BadSdp);
    }
    let (mut media, mut data, mut fingerprint, mut candidates) = (0, false, false, 0usize);
    for line in sdp.lines() {
        if let Some(rest) = line.strip_prefix("m=") {
            media += 1;
            data = rest.starts_with("application ") && rest.contains("webrtc-datachannel");
        } else if line.starts_with("a=fingerprint:") {
            fingerprint = true;
        } else if is_relay(line) {
            return Err(Failure::BadSdp);
        }
        if let Some(c) = line.strip_prefix("a=candidate:") {
            candidates += 1;
            if candidates > MAX_ICE_PER_SIDE || c.len() + "candidate:".len() > MAX_CANDIDATE_BYTES {
                return Err(Failure::BadSdp);
            }
        }
    }
    if media == 1 && data && fingerprint { Ok(candidates) } else { Err(Failure::BadSdp) }
}

/// Largest channel message both descriptions allow (SDP default 64 KiB; `0` means "any", capped).
pub fn negotiated_max_message(local_sdp: &str, remote_sdp: &str) -> usize {
    fn one(sdp: &str) -> usize {
        let parsed = sdp.lines().find_map(|l| l.strip_prefix("a=max-message-size:")).and_then(|v| v.trim().parse::<usize>().ok());
        match parsed {
            None => DEFAULT_MAX_MESSAGE,
            Some(0) => MAX_MESSAGE_CAP,
            Some(n) => n,
        }
    }
    one(local_sdp).min(one(remote_sdp)).min(MAX_MESSAGE_CAP)
}

/// Parameters the one allowed channel must have.
pub fn check_channel(label: &str, ordered: bool, max_retransmits: Option<u16>, max_lifetime: Option<u16>, protocol: &str, negotiated: bool) -> Result<(), Failure> {
    if label == CHANNEL_LABEL && !ordered && max_retransmits == Some(0) && max_lifetime.is_none() && protocol.is_empty() && !negotiated {
        Ok(())
    } else {
        Err(Failure::WrongChannel)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Ok,
    Disconnected,
    Dead,
}

/// ICE + connection state folded into one verdict with the disconnect grace.
#[derive(Debug)]
pub struct Link {
    ice: Health,
    conn: Health,
    disconnected_since: Option<Instant>,
}

impl Link {
    pub fn new() -> Self {
        Self { ice: Health::Ok, conn: Health::Ok, disconnected_since: None }
    }

    pub fn set_ice(&mut self, h: Health, now: Instant) {
        self.ice = h;
        self.refresh(now);
    }

    pub fn set_conn(&mut self, h: Health, now: Instant) {
        self.conn = h;
        self.refresh(now);
    }

    fn refresh(&mut self, now: Instant) {
        match self.ice.max(self.conn) {
            Health::Disconnected => {
                self.disconnected_since.get_or_insert(now);
            }
            _ => self.disconnected_since = None,
        }
    }

    pub fn is_dead(&self) -> bool {
        self.ice.max(self.conn) == Health::Dead
    }

    /// When the grace ends (while disconnected).
    pub fn deadline(&self) -> Option<Instant> {
        self.disconnected_since.map(|t| t + DISCONNECT_GRACE)
    }
}

impl Default for Link {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    const SDP: &str = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:sha-256 AA:BB\r\na=max-message-size:262144\r\n";

    #[test]
    fn sdp_must_be_bounded_data_only_with_fingerprint() {
        assert_eq!(check_sdp(SDP), Ok(0));
        let audio = format!("{SDP}m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n");
        let no_fp = SDP.replace("a=fingerprint:sha-256 AA:BB\r\n", "");
        let video_only = SDP.replace("application 9 UDP/DTLS/SCTP webrtc-datachannel", "video 9 UDP/TLS/RTP/SAVPF 96");
        let relay = format!("{SDP}a=candidate:1 1 udp 1 1.2.3.4 5 typ relay\r\n");
        let huge = format!("{SDP}a=x:{}\r\n", "a".repeat(MAX_SDP_BYTES));
        for (name, bad) in [("audio", audio), ("no fingerprint", no_fp), ("video", video_only), ("relay", relay), ("huge", huge), ("empty", String::new())] {
            assert_eq!(check_sdp(&bad), Err(Failure::BadSdp), "{name}");
        }
    }

    fn host(i: usize) -> String {
        format!("a=candidate:{i} 1 udp 2130706431 10.0.0.1 {} typ host\r\n", 1000 + i)
    }

    #[test]
    fn embedded_candidates_are_bounded_counted_and_charged_to_the_ice_budget() {
        let with = |n: usize| format!("{SDP}{}", (0..n).map(host).collect::<String>());
        assert_eq!(check_sdp(&with(MAX_ICE_PER_SIDE)), Ok(MAX_ICE_PER_SIDE));
        assert_eq!(check_sdp(&with(MAX_ICE_PER_SIDE + 1)), Err(Failure::BadSdp), "33 host candidates");
        let fat = format!("{SDP}a=candidate:1 1 udp 1 10.0.0.1 9 typ host {}\r\n", "x".repeat(MAX_CANDIDATE_BYTES));
        assert_eq!(check_sdp(&fat), Err(Failure::BadSdp), "oversized candidate line");
        // Embedded candidates leave only the rest of the budget for trickled ones.
        let trickle = |i: usize| IceCandidate::normalized(format!("candidate:{i} 1 udp 1 1.2.3.4 5 typ host"), None, None);
        let mut remote = Remote::default();
        assert!(remote.installed(SDP.into(), 30).is_empty());
        assert!(remote.admit(&trickle(1)) && remote.admit(&trickle(2)));
        assert!(!remote.admit(&trickle(3)), "30 embedded + 2 trickled exhausts the 32 budget");
        let mut staged = Remote::default();
        for i in 0..MAX_ICE_PER_SIDE + 5 {
            staged.stage(trickle(i));
        }
        assert_eq!(staged.installed(SDP.into(), 0).len(), MAX_ICE_PER_SIDE, "staging is bounded");
    }

    #[test]
    fn transport_config_adds_path_settings_only_with_rtc() {
        // Both build; the RTC one differs from the relay-only one in its per-path settings.
        let (on, off) = (transport_config(true).unwrap().build(), transport_config(false).unwrap().build());
        assert_ne!(format!("{on:?}"), format!("{off:?}"));
        assert_eq!(format!("{off:?}"), format!("{:?}", transport_config(false).unwrap().build()));
    }

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Relaxed);
        }
    }

    /// A negotiation stuck in an awaited call (here: a future that never completes) must still lose
    /// to cancellation and to the opening deadline, and dropping it must release what it owns.
    #[tokio::test]
    async fn pending_negotiation_loses_to_cancel_and_deadline_and_is_dropped() {
        let released = Arc::new(AtomicBool::new(false));
        let stuck = |flag: Arc<AtomicBool>| async move {
            let _guard = DropFlag(flag);
            std::future::pending::<Outcome>().await
        };
        let opened = AtomicBool::new(false);

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let run = guarded(cancel_rx, Duration::from_secs(30), &opened, stuck(released.clone()));
        tokio::pin!(run);
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut run).await.is_err(), "still negotiating");
        cancel_tx.send(true).unwrap();
        assert!(matches!(run.await, Outcome::Cancelled));
        assert!(released.load(Relaxed), "cancel drops the attempt's state");

        released.store(false, Relaxed);
        let (_keep, rx) = watch::channel(false);
        let out = guarded(rx, Duration::from_millis(50), &opened, stuck(released.clone())).await;
        assert!(matches!(out, Outcome::Failed(Failure::Connection)));
        assert!(released.load(Relaxed), "deadline drops the attempt's state");

        // Once the channel is open the opening deadline no longer applies.
        opened.store(true, Relaxed);
        let (_keep, rx) = watch::channel(false);
        let run = guarded(rx, Duration::from_millis(20), &opened, stuck(Arc::new(AtomicBool::new(false))));
        assert!(tokio::time::timeout(Duration::from_millis(200), run).await.is_err(), "no deadline after open");
    }

    #[test]
    fn max_message_is_the_smaller_side_with_spec_defaults() {
        let with = |n: &str| format!("m=application 9 x webrtc-datachannel\r\na=max-message-size:{n}\r\n");
        let none = "m=application 9 x webrtc-datachannel\r\n";
        assert_eq!(negotiated_max_message(&with("262144"), &with("1073741823")), MAX_MESSAGE_CAP);
        assert_eq!(negotiated_max_message(&with("262144"), none), DEFAULT_MAX_MESSAGE);
        assert_eq!(negotiated_max_message(&with("0"), &with("0")), MAX_MESSAGE_CAP);
        assert_eq!(negotiated_max_message(&with("1200"), &with("262144")), 1200);
    }

    #[test]
    fn only_the_declared_channel_is_accepted() {
        assert_eq!(check_channel(CHANNEL_LABEL, false, Some(0), None, "", false), Ok(()));
        for (label, ordered, rexmit, life, proto, neg) in [
            ("evil", false, Some(0), None, "", false),
            (CHANNEL_LABEL, true, Some(0), None, "", false),
            (CHANNEL_LABEL, false, None, None, "", false),
            (CHANNEL_LABEL, false, Some(0), Some(10), "", false),
            (CHANNEL_LABEL, false, Some(0), None, "x", false),
            (CHANNEL_LABEL, false, Some(0), None, "", true),
        ] {
            assert_eq!(check_channel(label, ordered, rexmit, life, proto, neg), Err(Failure::WrongChannel), "{label} {ordered} {rexmit:?}");
        }
    }

    #[test]
    fn candidates_are_normalised_and_bounded() {
        let ok = IceCandidate::normalized("candidate:1 1 udp 1 1.2.3.4 5 typ host".into(), Some(String::new()), None);
        assert_eq!((ok.mid.as_deref(), ok.index), (None, Some(0)));
        assert!(ok.acceptable());
        for bad in ["", "typ host", "candidate:1 1 udp 1 1.2.3.4 5 typ relay", "candidate:1\r\na=x", &format!("candidate:{}", "a".repeat(MAX_CANDIDATE_BYTES))] {
            assert!(!IceCandidate::normalized(bad.into(), None, None).acceptable(), "{bad:.30}");
        }
    }

    #[test]
    fn disconnect_grace_expires_only_if_not_recovered() {
        let t0 = Instant::now();
        let mut link = Link::new();
        link.set_ice(Health::Disconnected, t0);
        assert_eq!(link.deadline(), Some(t0 + DISCONNECT_GRACE));
        // A repeated report does not extend the grace; a recovery clears it.
        link.set_conn(Health::Disconnected, t0 + Duration::from_secs(1));
        assert_eq!(link.deadline(), Some(t0 + DISCONNECT_GRACE));
        link.set_ice(Health::Ok, t0 + Duration::from_secs(2));
        assert_eq!(link.deadline(), Some(t0 + DISCONNECT_GRACE), "connection state is still disconnected");
        link.set_conn(Health::Ok, t0 + Duration::from_secs(2));
        assert!(link.deadline().is_none() && !link.is_dead());
        link.set_conn(Health::Dead, t0 + Duration::from_secs(3));
        assert!(link.is_dead());
    }
}
