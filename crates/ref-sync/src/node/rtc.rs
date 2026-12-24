//! Node side of the WebRTC upgrade (plan `docs/plans/2026-12-20-web-webrtc.md`, §Session, Plan B).
//!
//! `upgrade::Attempt` decides, this module carries it out: it keeps one attempt per remote, runs the
//! backend (one forwarder task per attempt that owns it and reports `Msg::Rtc`), registers the
//! opened channel's address with the endpoint, and on open the offerer closes the relay-only
//! connection and redials `{relay, custom}` so QUIC selects the channel path (iroh 1.5.0 cannot add a
//! path to a live relay-only connection, see the spike). `install` swaps the base connection on both
//! sides; the attempt survives the swap (`rebind`) and there is at most one attempt per remote for the
//! node's lifetime, so the redial cannot loop. On channel loss the existing reconnect redials relay-only.
use super::upgrade::{self, Action, Attempt, Ctx, Nonce, Phase};
use super::{Msg, Node, Peer, rt, selected_path};
use crate::PeerPath;
use crate::mesh::{self, Id, RtcRole};
use crate::rt::Instant;
use crate::webrtc::{Backend, Event, EventKind, Failure, IceCandidate, Input, OPEN_TIMEOUT, Params, Role, WebRtcTransport};
use crate::wire::{Ctrl, RtcEnvelope};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::{EndpointAddr, EndpointId, TransportAddr};
use iroh_base::CustomAddr;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;
use tokio::sync::mpsc;

/// What a bound endpoint hands the node when the startup switch is on.
pub(crate) struct Setup {
    pub transport: WebRtcTransport,
    pub lookup: MemoryLookup,
    pub stun_urls: Vec<String>,
}

/// An open channel waits this long for the redialed base connection after the old one went away.
const REDIAL_WAIT: Duration = Duration::from_secs(10);
/// Eligibility ignores unconfirmed `Join`s this long after a base swap (the peers re-handshake).
const SETTLE: Duration = Duration::from_secs(10);
/// Remotes remembered as "already had their one attempt".
const MAX_USED: usize = 1024;
const REDIAL_CLOSE_WAIT: Duration = Duration::from_secs(3);
/// Custom-only dials that may end on the relay (iroh races its known paths, a local relay wins about half of
/// them) before the last one is kept.
pub(super) const REDIAL_TRIES: usize = 8;
/// The custom-only redial waits this long for the channel before the relay dial takes over.
const REDIAL_CUSTOM_WAIT: Duration = Duration::from_secs(4);

/// A custom-only redial that ended on another path (the relay won iroh's race) is dropped and dialed again,
/// unless it was the last try (`tried` dials so far).
pub(super) fn redial_retry(selected: Option<PeerPath>, tried: usize) -> bool {
    selected != Some(PeerPath::WebRtc) && tried < REDIAL_TRIES
}

pub(crate) enum Cmd {
    Input(Input),
}

/// The forwarder task of one attempt. Dropping it drops the backend (which cancels it).
struct Handle {
    nonce: Nonce,
    tx: mpsc::UnboundedSender<Cmd>,
}

impl Handle {
    fn push(&self, input: Input) -> bool {
        self.tx.send(Cmd::Input(input)).is_ok()
    }
}

struct Remote {
    attempt: Attempt,
    handle: Option<Handle>,
    /// The address our side registered for the open channel.
    open: Option<CustomAddr>,
    /// The offerer already closed the relay-only base and redialed.
    redialed: bool,
    /// The base is gone while the channel is open: wait for the redialed base until then.
    awaiting: Option<Instant>,
    /// A fresh base after the swap: unconfirmed boards do not end the channel until then.
    settle: Option<Instant>,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) struct Started {
    pub id: EndpointId,
    pub role: Role,
    pub nonce: Nonce,
    pub inputs: mpsc::UnboundedReceiver<Cmd>,
}

pub(crate) struct Rtc {
    setup: Option<Setup>,
    role: RtcRole,
    remotes: HashMap<Id, Remote>,
    /// Remotes that had their attempt (one per remote for the node's lifetime).
    used: HashSet<Id>,
    /// Tests: record starts instead of running a backend.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fake: Option<Vec<Started>>,
    /// Tests: the harness connections are not relay paths.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) path: Option<PeerPath>,
    /// Tests: the address the offerer would have redialed.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) redial_to: Option<EndpointAddr>,
}

impl Rtc {
    pub(crate) fn new(setup: Option<Setup>) -> Self {
        let role = if cfg!(target_arch = "wasm32") { RtcRole::Web } else { RtcRole::Native };
        Self {
            setup,
            role,
            remotes: HashMap::new(),
            used: HashSet::new(),
            #[cfg(all(test, not(target_arch = "wasm32")))]
            fake: None,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            path: None,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            redial_to: None,
        }
    }

    /// Open channels, for the tests and the byte counter.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn phase(&self, remote: &EndpointId) -> Option<Phase> {
        self.remotes.get(remote.as_bytes()).map(|r| r.attempt.phase())
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn has_handle(&self, remote: &EndpointId) -> bool {
        self.remotes.get(remote.as_bytes()).is_some_and(|r| r.handle.is_some())
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn attempts_used(&self, remote: &EndpointId) -> bool {
        self.used.contains(remote.as_bytes())
    }
}

fn spawn_backend(id: EndpointId, params: Params, tx: mpsc::UnboundedSender<Msg>) -> mpsc::UnboundedSender<Cmd> {
    let nonce = params.nonce;
    let mut backend = Backend::start(params);
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
    rt::spawn(async move {
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(Cmd::Input(input)) => {
                        if backend.push(input).is_err() {
                            let _ = tx.send(Msg::Rtc { id, event: Event { nonce, kind: EventKind::Failed(Failure::Setup) } });
                            break;
                        }
                    }
                    // The node dropped the handle: dropping the backend cancels it.
                    None => break,
                },
                event = backend.next_event() => match event {
                    Some(event) => {
                        let last = matches!(event.kind, EventKind::Failed(_) | EventKind::Closed);
                        if tx.send(Msg::Rtc { id, event }).is_err() || last {
                            break;
                        }
                    }
                    None => break,
                },
            }
        }
    });
    cmd_tx
}

impl Node {
    /// The `Hello` capability tag: only with the switch on, and never on a LAN path (no need there).
    pub(super) fn rtc_tag(&self, lan: bool) -> Option<[u8; 16]> {
        if lan {
            return None;
        }
        mesh::rtc_hello_tag(self.rtc.setup.is_some(), true, self.rtc.role)
    }

    fn rtc_peer_ok(&self, p: &Peer) -> bool {
        let tags: Vec<[u8; 16]> = p.tags.iter().copied().collect();
        mesh::rtc_peer_role(&tags).is_some_and(|remote| mesh::rtc_pair_ok(self.rtc.role, remote))
    }

    fn rtc_base_path(&self, p: &Peer) -> Option<PeerPath> {
        #[cfg(all(test, not(target_arch = "wasm32")))]
        if let Some(path) = self.rtc.path {
            return Some(path);
        }
        selected_path(&p.conn.paths())
    }

    /// Boards RTC may carry with this peer right now: the explicit allow list contains it (an open
    /// board never qualifies), the board is Internet-scoped and joined here and, unless `settling`,
    /// confirmed both ways; the base runs over the relay (or already over the channel).
    fn rtc_eligible(&self, id: &EndpointId, settling: bool) -> Vec<String> {
        let Some(p) = self.peers.get(id) else { return Vec::new() };
        // While settling after the base swap the new connection has not said `Hello` yet (no tags): the
        // capability was already checked for this remote, and is checked again once a board confirms.
        if p.lan || (!settling && !self.rtc_peer_ok(p)) {
            return Vec::new();
        }
        if !matches!(self.rtc_base_path(p), Some(PeerPath::Relay | PeerPath::WebRtc)) {
            return Vec::new();
        }
        let me = id.to_string();
        self.boards
            .keys()
            .filter(|b| settling || p.boards.contains(*b))
            .filter(|b| self.allowed.get(*b).is_some_and(|s| s.contains(&me)))
            .filter(|b| !self.board_policy(b).is_lan_only() && self.board_path_ok(id, b))
            .cloned()
            .collect()
    }

    /// Eligibility, the node limits and the clock changed: drive the attempt (offer, abort, close).
    pub(super) fn rtc_recheck(&mut self, id: EndpointId) {
        self.rtc_recheck_at(id, Instant::now());
    }

    fn rtc_recheck_at(&mut self, id: EndpointId, now: Instant) {
        if self.rtc.setup.is_none() {
            return;
        }
        let key = *id.as_bytes();
        let Some(p) = self.peers.get(&id) else { return };
        let sid = p.sid as u64;
        let mut eligible = self.rtc_eligible(&id, false);
        let mut settling = false;
        if let Some(remote) = self.rtc.remotes.get_mut(&key)
            && let Some(until) = remote.settle
        {
            if eligible.is_empty() && now < until {
                settling = true;
                eligible = self.rtc_eligible(&id, true);
            } else {
                remote.settle = None;
            }
        }
        let offerer = self.me < id;
        let room = upgrade::room(self.rtc.remotes.values().map(|r| &r.attempt));
        let ctx = Ctx { now, eligible: &eligible, room };
        if !self.rtc.remotes.contains_key(&key) {
            if !offerer || eligible.is_empty() || self.rtc.used.contains(&key) {
                return;
            }
            let attempt = Attempt::new(*self.me.as_bytes(), key, sid);
            self.rtc.remotes.insert(key, Remote { attempt, handle: None, open: None, redialed: false, awaiting: None, settle: None });
        }
        let remote = self.rtc.remotes.get_mut(&key).expect("remote");
        let mut actions = remote.attempt.recheck(&ctx);
        if offerer && !settling {
            let nonce = fresh_nonce();
            actions.extend(remote.attempt.start_offer(sid, &ctx, nonce));
        }
        self.rtc_apply(id, actions);
        if offerer && !settling {
            self.rtc_redial(id);
        }
    }

    /// A `Ctrl::Rtc` frame from the peer (answerer side starts here).
    pub(super) fn rtc_frame(&mut self, id: EndpointId, env: RtcEnvelope) {
        if self.rtc.setup.is_none() {
            return;
        }
        let key = *id.as_bytes();
        let Some(p) = self.peers.get(&id) else { return };
        if !self.rtc_peer_ok(p) {
            return;
        }
        let sid = p.sid as u64;
        if !self.rtc.remotes.contains_key(&key) {
            // Only the larger id answers, once, and only with a peer that may not have used up its attempt.
            if self.me < id || self.rtc.used.contains(&key) {
                return;
            }
            let attempt = Attempt::new(*self.me.as_bytes(), key, sid);
            self.rtc.remotes.insert(key, Remote { attempt, handle: None, open: None, redialed: false, awaiting: None, settle: None });
        }
        let eligible = self.rtc_eligible(&id, false);
        let room = upgrade::room(self.rtc.remotes.values().map(|r| &r.attempt));
        let ctx = Ctx { now: Instant::now(), eligible: &eligible, room };
        let actions = self.rtc.remotes.get_mut(&key).expect("remote").attempt.on_message(sid, &ctx, env);
        self.rtc_apply(id, actions);
    }

    /// A backend callback. Results of an earlier attempt (other nonce) are ignored.
    pub(super) fn rtc_event(&mut self, id: EndpointId, event: Event) {
        let key = *id.as_bytes();
        let Some(r) = self.rtc.remotes.get_mut(&key) else { return };
        let nonce = event.nonce;
        if r.handle.as_ref().map(|h| h.nonce) != Some(nonce) {
            return;
        }
        let sid = r.attempt.sid();
        let opened = matches!(event.kind, EventKind::Opened { .. });
        let actions = match event.kind {
            EventKind::LocalSdp(sdp) => r.attempt.local_description(sid, nonce, sdp),
            EventKind::LocalIce(c) => r.attempt.local_ice(sid, nonce, c.candidate, c.mid.unwrap_or_default(), c.index.unwrap_or(0)),
            EventKind::RemoteInstalled => r.attempt.remote_description_installed(sid, nonce),
            EventKind::Opened { addr, .. } => {
                r.open = Some(addr);
                r.attempt.backend_open(sid, nonce)
            }
            EventKind::Failed(_) | EventKind::Closed => r.attempt.backend_failed(sid, nonce),
        };
        let unaccepted = opened && r.attempt.phase() != Phase::Open;
        self.rtc_apply(id, actions);
        if unaccepted {
            // The channel opened after the attempt was over: release it.
            self.rtc_release(id, nonce);
        }
    }

    fn rtc_apply(&mut self, id: EndpointId, actions: Vec<Action>) {
        let key = *id.as_bytes();
        let mut queue: VecDeque<Action> = actions.into();
        while let Some(action) = queue.pop_front() {
            match action {
                Action::Send(env) => {
                    if let Some(p) = self.peers.get(&id) {
                        p.send(Ctrl::Rtc(env));
                    }
                }
                Action::StartOfferer { nonce, .. } => {
                    queue.extend(self.rtc_start(id, Role::Offerer, nonce, None));
                }
                Action::StartAnswerer { nonce, sdp, .. } => {
                    queue.extend(self.rtc_start(id, Role::Answerer, nonce, Some(sdp)));
                }
                Action::SetRemoteAnswer { nonce, sdp } => {
                    queue.extend(self.rtc_push(&key, nonce, Input::RemoteSdp(sdp)));
                }
                Action::AddRemoteIce { nonce, candidate, mid, index } => {
                    let c = IceCandidate::normalized(candidate, Some(mid), Some(index));
                    queue.extend(self.rtc_push(&key, nonce, Input::RemoteIce(c)));
                }
                Action::Close { nonce } => self.rtc_release(id, nonce),
                Action::Opened { nonce, .. } => self.rtc_opened(id, nonce),
            }
        }
    }

    /// Start the backend for the attempt that just began. A failed start ends the attempt.
    fn rtc_start(&mut self, id: EndpointId, role: Role, nonce: Nonce, sdp: Option<String>) -> Vec<Action> {
        let key = *id.as_bytes();
        if self.rtc.used.len() >= MAX_USED {
            self.rtc.used.clear();
        }
        self.rtc.used.insert(key);
        let Some(setup) = self.rtc.setup.as_ref() else { return Vec::new() };
        let params = Params {
            role,
            nonce,
            stun_urls: setup.stun_urls.clone(),
            transport: setup.transport.clone(),
            loopback: false,
            open_timeout: OPEN_TIMEOUT,
        };
        #[cfg(all(test, not(target_arch = "wasm32")))]
        let tx = if self.rtc.fake.is_some() {
            let (tx, inputs) = mpsc::unbounded_channel();
            self.rtc.fake.as_mut().expect("fake").push(Started { id, role, nonce, inputs });
            tx
        } else {
            spawn_backend(id, params, self.tx.clone())
        };
        #[cfg(not(all(test, not(target_arch = "wasm32"))))]
        let tx = spawn_backend(id, params, self.tx.clone());
        let handle = Handle { nonce, tx };
        let mut follow = Vec::new();
        if let Some(sdp) = sdp {
            if !handle.push(Input::RemoteSdp(sdp)) {
                if let Some(r) = self.rtc.remotes.get_mut(&key) {
                    follow = r.attempt.backend_failed(r.attempt.sid(), nonce);
                }
            }
        }
        if let Some(r) = self.rtc.remotes.get_mut(&key) {
            r.handle = Some(handle);
        }
        follow
    }

    fn rtc_push(&mut self, key: &Id, nonce: Nonce, input: Input) -> Vec<Action> {
        let Some(r) = self.rtc.remotes.get_mut(key) else { return Vec::new() };
        let ok = r.handle.as_ref().is_some_and(|h| h.nonce == nonce && h.push(input));
        if ok { Vec::new() } else { r.attempt.backend_failed(r.attempt.sid(), nonce) }
    }

    /// Drop the backend of `nonce` and forget its address.
    fn rtc_release(&mut self, id: EndpointId, nonce: Nonce) {
        let key = *id.as_bytes();
        let Some(r) = self.rtc.remotes.get_mut(&key) else { return };
        if r.handle.as_ref().map(|h| h.nonce) != Some(nonce) {
            return;
        }
        r.handle = None;
        if r.open.take().is_some() {
            if let Some(setup) = &self.rtc.setup {
                setup.lookup.remove_endpoint_info(id);
            }
        }
    }

    /// The channel is open and registered: hand its address to iroh; the offerer then redials over it.
    fn rtc_opened(&mut self, id: EndpointId, nonce: Nonce) {
        let key = *id.as_bytes();
        let Some(r) = self.rtc.remotes.get(&key) else { return };
        if r.handle.as_ref().map(|h| h.nonce) != Some(nonce) {
            return;
        }
        let Some(addr) = &r.open else { return };
        if let Some(setup) = &self.rtc.setup {
            setup.lookup.add_endpoint_info(EndpointAddr::from_parts(id, [TransportAddr::Custom(addr.clone())]));
        }
        self.rtc_redial(id);
    }

    /// The endpoint was rebound: its new carrier replaces the old one, and so do the shared counters.
    pub(super) fn set_rtc(&mut self, setup: Option<Setup>) {
        self.ep_slot.set_rtc_carrier(setup.as_ref().map(|s| s.transport.clone()));
        self.rtc = Rtc::new(setup);
    }

    /// Plan B: close the relay-only base, then dial the custom address alone (the relay only if the channel
    /// stays silent); `install` swaps the base on both sides.
    fn rtc_redial(&mut self, id: EndpointId) {
        let Some(remote) = self.rtc.remotes.get_mut(id.as_bytes()) else { return };
        if remote.attempt.role() != upgrade::Role::Offerer || remote.redialed {
            return;
        }
        let Some(custom) = remote.open.clone() else { return };
        let Some(p) = self.peers.get(&id) else { return };
        if !self.dialing.insert(id) {
            return;
        }
        remote.redialed = true;
        let relay = p
            .conn
            .paths()
            .iter()
            .find_map(|path| match path.remote_addr() {
                TransportAddr::Relay(url) => Some(url.clone()),
                _ => None,
            })
            .or_else(|| self.known.get(&id).and_then(|k| k.addr.as_ref()).and_then(|a| a.relay_urls().next().cloned()));
        // Custom address only: with the relay in the address iroh races both paths and a fast relay wins
        // the handshake, which then stays on the relay for good (the channel's Initial is ignored).
        let addr = EndpointAddr::from_parts(id, [TransportAddr::Custom(custom)]);
        // The fallback when the channel does not answer in time: the plain relay dial.
        let fallback = relay.map(|url| EndpointAddr::from_parts(id, [TransportAddr::Relay(url)]));
        let old = p.conn.clone();
        #[cfg(all(test, not(target_arch = "wasm32")))]
        if self.rtc.fake.is_some() {
            // Tests do not own a custom path: record the redial and dial nothing.
            self.dialing.remove(&id);
            self.rtc.redial_to = Some(addr);
            return;
        }
        let (ep, tx, ep_gen) = (self.ep.clone(), self.tx.clone(), self.ep_gen);
        rt::spawn(async move {
            old.close(0u32.into(), b"rtc-redial");
            let _ = rt::timeout(REDIAL_CLOSE_WAIT, old.closed()).await;
            // iroh keeps the relay it learned from the base and sends the Initial to every known path, so a
            // fast relay can still win the handshake: such a connection is dropped and the dial repeated.
            let mut dialed = rt::timeout(REDIAL_CUSTOM_WAIT, ep.connect(addr.clone(), crate::ALPN)).await;
            for tried in 1..REDIAL_TRIES {
                let Ok(Ok(conn)) = &dialed else { break };
                if !redial_retry(selected_path(&conn.paths()), tried) {
                    break;
                }
                conn.close(0u32.into(), b"rtc-redial-retry");
                let _ = rt::timeout(REDIAL_CLOSE_WAIT, conn.closed()).await;
                dialed = rt::timeout(REDIAL_CUSTOM_WAIT, ep.connect(addr.clone(), crate::ALPN)).await;
            }
            if !matches!(dialed, Ok(Ok(_))) {
                if let Some(fallback) = fallback {
                    dialed = rt::timeout(super::DIAL_TIMEOUT, ep.connect(fallback, crate::ALPN)).await;
                }
            }
            match dialed {
                Ok(Ok(conn)) => {
                    let _ = tx.send(Msg::Conn { conn, outgoing: true, ep_gen });
                }
                _ => {
                    let _ = tx.send(Msg::DialFailed { id, ep_gen });
                }
            }
        });
    }

    /// The base connection `sid` of `id` is gone (closed, or replaced by `install`).
    pub(super) fn rtc_base_down(&mut self, id: EndpointId, sid: usize) {
        let key = *id.as_bytes();
        let Some(r) = self.rtc.remotes.get_mut(&key) else { return };
        if r.attempt.sid() != sid as u64 {
            return;
        }
        if r.attempt.phase() == Phase::Open {
            // Plan B: the redialed base is on its way. The channel waits for it.
            r.awaiting = Some(Instant::now() + REDIAL_WAIT);
            return;
        }
        let actions = r.attempt.base_closed(sid as u64);
        self.rtc_apply(id, actions);
        self.rtc.remotes.remove(&key);
    }

    /// A new base connection for `id` is installed: an open channel carries on under it.
    pub(super) fn rtc_base_up(&mut self, id: EndpointId) {
        let key = *id.as_bytes();
        let Some(sid) = self.peers.get(&id).map(|p| p.sid as u64) else { return };
        let Some(r) = self.rtc.remotes.get_mut(&key) else { return };
        if r.attempt.sid() == sid {
            return;
        }
        if r.attempt.rebind(sid) {
            r.awaiting = None;
            r.settle = Some(Instant::now() + SETTLE);
            // An interrupted fetch resumes (`blobs::fetch` keeps the partial file) from the new base at once.
            self.failed.retain(|(from, _), _| *from != super::BlobFrom::Peer(id));
        } else {
            // A leftover of an attempt that is not open: nothing to carry over.
            let old = r.attempt.sid();
            let actions = r.attempt.base_closed(old);
            self.rtc_apply(id, actions);
            self.rtc.remotes.remove(&key);
        }
    }

    /// The 1 s tick: deadlines, the redial wait and eligibility for every remote.
    pub(super) fn rtc_tick(&mut self) {
        self.rtc_tick_at(Instant::now());
    }

    pub(super) fn rtc_tick_at(&mut self, now: Instant) {
        if self.rtc.setup.is_none() {
            return;
        }
        let keys: Vec<Id> = self.rtc.remotes.keys().copied().collect();
        for key in keys {
            let Ok(id) = EndpointId::from_bytes(&key) else { continue };
            let Some(r) = self.rtc.remotes.get_mut(&key) else { continue };
            let mut actions = r.attempt.tick(now);
            // The offerer's retry loop still needs the channel and its lookup entry.
            if r.awaiting.is_some_and(|t| now >= t) && !self.dialing.contains(&id) {
                r.awaiting = None;
                let sid = r.attempt.sid();
                actions.extend(r.attempt.base_closed(sid));
                self.rtc_apply(id, actions);
                self.rtc.remotes.remove(&key);
                continue;
            }
            self.rtc_apply(id, actions);
        }
        let ids: Vec<EndpointId> = self.peers.keys().copied().collect();
        for id in ids {
            self.rtc_recheck_at(id, now);
        }
    }

    /// The path the selected connection uses is our channel.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn rtc_open_addr(&self, id: &EndpointId) -> Option<CustomAddr> {
        self.rtc.remotes.get(id.as_bytes()).and_then(|r| r.open.clone())
    }
}

fn fresh_nonce() -> Nonce {
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&iroh::SecretKey::generate().to_bytes()[..16]);
    nonce
}
