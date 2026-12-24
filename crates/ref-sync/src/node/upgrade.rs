//! I/O-free state machine of the WebRTC upgrade of ONE base connection (plan
//! `docs/plans/2026-12-20-web-webrtc.md`, §Signalling and §Session).
//!
//! The node owns one [`Attempt`] per base connection (keyed by the authenticated `remote_id` and the
//! base `sid`) and feeds it identity, eligibility, the clock and backend events; every method returns
//! [`Action`]s for the node and the backend to carry out. Nothing here sends, spawns or reads a clock.
//! The node stays inert until the session task drives it.
#![allow(dead_code)]

use crate::mesh::Id;
use crate::rt::Instant;
use crate::wire::{MAX_RTC_CANDIDATE, MAX_RTC_SDP, RTC_ABORT_NOT_ELIGIBLE, RTC_VERSION, RtcEnvelope, RtcMsg};
use std::time::Duration;

pub(crate) type Nonce = [u8; 16];

/// First `Offer` to channel open.
pub(crate) const NEGOTIATE_TIMEOUT: Duration = Duration::from_secs(10);
/// ICE `disconnected` is tolerated this long on an open channel.
pub(crate) const DISCONNECT_GRACE: Duration = Duration::from_secs(3);
/// Offers per base connection (a `not-eligible` abort does not end the attempt).
pub(crate) const MAX_OFFERS: u8 = 3;
/// Let the peers finish confirming boards before spending another offer.
const NOT_ELIGIBLE_BACKOFF: Duration = Duration::from_secs(5);
/// Signalling messages per direction per attempt, counting every received frame.
pub(crate) const MAX_MESSAGES: u32 = 48;
/// ICE candidates per side per offer.
pub(crate) const MAX_ICE: u32 = 32;
/// RTC peers negotiating / open at once per node; excess peers stay on the relay.
pub(crate) const MAX_NEGOTIATING: usize = 2;
pub(crate) const MAX_OPEN: usize = 8;

const REASON_BUSY: &str = "busy";
const REASON_BAD_SDP: &str = "bad-sdp";
const REASON_TIMEOUT: &str = "timeout";
const REASON_FAILED: &str = "failed";
const REASON_CLOSED: &str = "closed";
const REASON_LIMIT: &str = "limit";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Idle,
    Negotiating,
    Open,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Offerer,
    Answerer,
}

/// What the node or backend must do. `Debug` prints the variant only: never SDP or candidates.
#[derive(PartialEq, Eq)]
pub(crate) enum Action {
    /// Write `Ctrl::Rtc` on the base's control stream.
    Send(RtcEnvelope),
    /// Offerer: create the peer connection, the data channel and the local offer.
    StartOfferer { nonce: Nonce, board: String },
    /// Answerer: create the peer connection, install the remote offer, create the local answer.
    StartAnswerer { nonce: Nonce, board: String, sdp: String },
    SetRemoteAnswer { nonce: Nonce, sdp: String },
    AddRemoteIce { nonce: Nonce, candidate: String, mid: String, index: u16 },
    /// Drop the peer connection of this nonce.
    Close { nonce: Nonce },
    /// The data channel is open: register it and add the address.
    Opened { nonce: Nonce, board: String },
}

impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Send(env) => write!(f, "Action::Send({env:?})"),
            Self::StartOfferer { .. } => f.write_str("Action::StartOfferer"),
            Self::StartAnswerer { .. } => f.write_str("Action::StartAnswerer"),
            Self::SetRemoteAnswer { .. } => f.write_str("Action::SetRemoteAnswer"),
            Self::AddRemoteIce { .. } => f.write_str("Action::AddRemoteIce"),
            Self::Close { .. } => f.write_str("Action::Close"),
            Self::Opened { .. } => f.write_str("Action::Opened"),
        }
    }
}

/// Inputs shared by the calls that decide something.
#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a> {
    pub now: Instant,
    /// Boards eligible for RTC with this peer right now (explicit allow list contains it, `Join`
    /// confirmed, `board_path_ok`, Internet board, relay-selected base). Empty = none.
    pub eligible: &'a [String],
    /// Node-wide limits leave room for one more negotiating peer, see [`room`].
    pub room: bool,
}

/// `true` when fewer than [`MAX_NEGOTIATING`] attempts negotiate and fewer than [`MAX_OPEN`]
/// negotiate or are open.
pub(crate) fn room<'a>(attempts: impl IntoIterator<Item = &'a Attempt>) -> bool {
    let (mut negotiating, mut open) = (0, 0);
    for a in attempts {
        match a.phase {
            Phase::Negotiating => negotiating += 1,
            Phase::Open => open += 1,
            _ => {}
        }
    }
    negotiating < MAX_NEGOTIATING && negotiating + open < MAX_OPEN
}

type Ice = (String, String, u16);

struct Cur {
    nonce: Nonce,
    board: String,
    started: Instant,
    /// Our local description was sent.
    local_sent: bool,
    /// The peer's description was accepted (offerer: its answer, answerer: its offer).
    got_remote: bool,
    /// The backend installed the peer's description; only then is remote ICE applied.
    remote_set: bool,
    held: Vec<Ice>,
    staged: Vec<Ice>,
    ice_out: u32,
    ice_in: u32,
    disconnected: Option<Instant>,
}

pub(crate) struct Attempt {
    remote: Id,
    sid: u64,
    role: Role,
    phase: Phase,
    offers: u8,
    retry_at: Option<Instant>,
    sent: u32,
    recv: u32,
    cur: Option<Cur>,
}

impl Attempt {
    /// A new attempt for the base connection `sid`. The smaller endpoint ID always offers (no glare).
    pub(crate) fn new(local: Id, remote: Id, sid: u64) -> Self {
        let role = if local < remote { Role::Offerer } else { Role::Answerer };
        Self { remote, sid, role, phase: Phase::Idle, offers: 0, retry_at: None, sent: 0, recv: 0, cur: None }
    }

    pub(crate) fn remote(&self) -> Id {
        self.remote
    }
    pub(crate) fn sid(&self) -> u64 {
        self.sid
    }
    pub(crate) fn role(&self) -> Role {
        self.role
    }
    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }
    pub(crate) fn offers(&self) -> u8 {
        self.offers
    }
    pub(crate) fn nonce(&self) -> Option<Nonce> {
        self.cur.as_ref().map(|c| c.nonce)
    }

    fn send(&mut self, board: &str, nonce: Nonce, msg: RtcMsg) -> Option<Action> {
        if self.sent >= MAX_MESSAGES {
            return None;
        }
        self.sent += 1;
        Some(Action::Send(RtcEnvelope { version: RTC_VERSION, board: board.to_owned(), nonce, msg }))
    }

    fn cur_is(&self, nonce: &Nonce, board: &str) -> bool {
        self.cur.as_ref().is_some_and(|c| &c.nonce == nonce && c.board == board)
    }

    /// Local teardown: tell the peer (when a negotiation exists) and drop the backend.
    /// `not-eligible` while negotiating returns to `Idle` (the offer may be repeated), all else closes.
    fn end(&mut self, reason: &str) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(cur) = self.cur.take() {
            out.extend(self.send(&cur.board, cur.nonce, RtcMsg::Abort { reason: reason.to_owned() }));
            out.push(Action::Close { nonce: cur.nonce });
        }
        self.phase = if reason == RTC_ABORT_NOT_ELIGIBLE && self.phase == Phase::Negotiating { Phase::Idle } else { Phase::Closed };
        out
    }

    /// The peer ended the negotiation: drop the backend, send nothing back.
    fn peer_ended(&mut self, reason: &str) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(cur) = self.cur.take() {
            out.push(Action::Close { nonce: cur.nonce });
        }
        self.phase = if reason == RTC_ABORT_NOT_ELIGIBLE && self.phase == Phase::Negotiating { Phase::Idle } else { Phase::Closed };
        out
    }

    fn backoff_offer(&mut self, now: Instant) {
        if self.role == Role::Offerer && self.phase == Phase::Idle {
            self.retry_at = Some(now + NOT_ELIGIBLE_BACKOFF);
        }
    }

    /// Offerer: begin an offer for the smallest eligible board. Nothing happens when the role,
    /// phase, offer budget or node limits do not allow it; the caller may try again later.
    pub(crate) fn start_offer(&mut self, sid: u64, ctx: &Ctx<'_>, nonce: Nonce) -> Vec<Action> {
        if sid != self.sid || self.role != Role::Offerer || self.phase != Phase::Idle || self.offers >= MAX_OFFERS || !ctx.room {
            return Vec::new();
        }
        if self.retry_at.is_some_and(|at| ctx.now < at) {
            return Vec::new();
        }
        let Some(board) = ctx.eligible.iter().min().cloned() else { return Vec::new() };
        self.retry_at = None;
        self.offers += 1;
        self.phase = Phase::Negotiating;
        self.cur = Some(Cur {
            nonce,
            board: board.clone(),
            started: ctx.now,
            local_sent: false,
            got_remote: false,
            remote_set: false,
            held: Vec::new(),
            staged: Vec::new(),
            ice_out: 0,
            ice_in: 0,
            disconnected: None,
        });
        vec![Action::StartOfferer { nonce, board }]
    }

    /// A `Ctrl::Rtc` frame from the authenticated peer of base connection `sid`.
    pub(crate) fn on_message(&mut self, sid: u64, ctx: &Ctx<'_>, env: RtcEnvelope) -> Vec<Action> {
        if sid != self.sid || self.phase == Phase::Closed {
            return Vec::new();
        }
        self.recv += 1;
        if self.recv > MAX_MESSAGES {
            let out = self.end(REASON_LIMIT);
            self.phase = Phase::Closed;
            return out;
        }
        if env.version != RTC_VERSION {
            return Vec::new();
        }
        let RtcEnvelope { board, nonce, msg, .. } = env;
        match msg {
            RtcMsg::Offer { sdp } => self.on_offer(ctx, board, nonce, sdp),
            RtcMsg::Answer { sdp } => self.on_answer(&board, nonce, sdp),
            RtcMsg::Ice { candidate, mid, index } => self.on_ice(&board, nonce, (candidate, mid, index)),
            RtcMsg::Abort { reason } => {
                if !self.cur_is(&nonce, &board) {
                    return Vec::new();
                }
                let out = self.peer_ended(&reason);
                self.backoff_offer(ctx.now);
                out
            }
        }
    }

    fn on_offer(&mut self, ctx: &Ctx<'_>, board: String, nonce: Nonce, sdp: String) -> Vec<Action> {
        if self.role != Role::Answerer || self.phase != Phase::Idle || self.offers >= MAX_OFFERS {
            return Vec::new();
        }
        self.offers += 1;
        if !ctx.eligible.contains(&board) {
            // Stores nothing and does not use up the attempt: the offerer may offer again.
            return self.send(&board, nonce, RtcMsg::Abort { reason: RTC_ABORT_NOT_ELIGIBLE.into() }).into_iter().collect();
        }
        let refuse = if !ctx.room {
            Some(REASON_BUSY)
        } else if !sdp_ok(&sdp) {
            Some(REASON_BAD_SDP)
        } else {
            None
        };
        if let Some(reason) = refuse {
            self.phase = Phase::Closed;
            return self.send(&board, nonce, RtcMsg::Abort { reason: reason.into() }).into_iter().collect();
        }
        self.phase = Phase::Negotiating;
        self.cur = Some(Cur {
            nonce,
            board: board.clone(),
            started: ctx.now,
            local_sent: false,
            got_remote: true,
            remote_set: false,
            held: Vec::new(),
            staged: Vec::new(),
            ice_out: 0,
            ice_in: 0,
            disconnected: None,
        });
        vec![Action::StartAnswerer { nonce, board, sdp }]
    }

    fn on_answer(&mut self, board: &str, nonce: Nonce, sdp: String) -> Vec<Action> {
        let solicited = self.role == Role::Offerer
            && self.phase == Phase::Negotiating
            && self.cur_is(&nonce, board)
            && self.cur.as_ref().is_some_and(|c| c.local_sent && !c.got_remote);
        if !solicited {
            return Vec::new();
        }
        if !sdp_ok(&sdp) {
            return self.end(REASON_BAD_SDP);
        }
        if let Some(cur) = self.cur.as_mut() {
            cur.got_remote = true;
        }
        vec![Action::SetRemoteAnswer { nonce, sdp }]
    }

    fn on_ice(&mut self, board: &str, nonce: Nonce, ice: Ice) -> Vec<Action> {
        if self.phase != Phase::Negotiating || !self.cur_is(&nonce, board) {
            return Vec::new();
        }
        let Some(cur) = self.cur.as_mut() else { return Vec::new() };
        // Before the peer's description there is nothing to attach a candidate to.
        if !cur.got_remote || !candidate_ok(&ice.0) {
            return Vec::new();
        }
        if cur.ice_in >= MAX_ICE {
            return self.end(REASON_LIMIT);
        }
        cur.ice_in += 1;
        if cur.remote_set {
            vec![Action::AddRemoteIce { nonce, candidate: ice.0, mid: ice.1, index: ice.2 }]
        } else {
            cur.staged.push(ice);
            Vec::new()
        }
    }

    /// The backend produced our local description: send `Offer` (offerer) or `Answer` (answerer),
    /// then any local ICE it produced meanwhile.
    pub(crate) fn local_description(&mut self, sid: u64, nonce: Nonce, sdp: String) -> Vec<Action> {
        if sid != self.sid || self.phase != Phase::Negotiating {
            return Vec::new();
        }
        let Some(cur) = self.cur.as_ref().filter(|c| c.nonce == nonce && !c.local_sent) else { return Vec::new() };
        if !sdp_ok(&sdp) {
            return self.end(REASON_FAILED);
        }
        let board = cur.board.clone();
        let msg = if self.role == Role::Offerer { RtcMsg::Offer { sdp } } else { RtcMsg::Answer { sdp } };
        let mut out: Vec<Action> = self.send(&board, nonce, msg).into_iter().collect();
        let held = match self.cur.as_mut() {
            Some(cur) => {
                cur.local_sent = true;
                std::mem::take(&mut cur.held)
            }
            None => Vec::new(),
        };
        for (candidate, mid, index) in held {
            out.extend(self.send(&board, nonce, RtcMsg::Ice { candidate, mid, index }));
        }
        out
    }

    /// A local ICE candidate. Sent after the local description (held until then); relay, empty,
    /// oversized and beyond-cap candidates are dropped.
    pub(crate) fn local_ice(&mut self, sid: u64, nonce: Nonce, candidate: String, mid: String, index: u16) -> Vec<Action> {
        if sid != self.sid || self.phase != Phase::Negotiating || !candidate_ok(&candidate) {
            return Vec::new();
        }
        let Some(cur) = self.cur.as_mut().filter(|c| c.nonce == nonce) else { return Vec::new() };
        if cur.ice_out >= MAX_ICE {
            return Vec::new();
        }
        cur.ice_out += 1;
        if !cur.local_sent {
            cur.held.push((candidate, mid, index));
            return Vec::new();
        }
        let board = cur.board.clone();
        self.send(&board, nonce, RtcMsg::Ice { candidate, mid, index }).into_iter().collect()
    }

    /// The backend installed the peer's description: apply the staged early candidates.
    pub(crate) fn remote_description_installed(&mut self, sid: u64, nonce: Nonce) -> Vec<Action> {
        if sid != self.sid || self.phase != Phase::Negotiating {
            return Vec::new();
        }
        let Some(cur) = self.cur.as_mut().filter(|c| c.nonce == nonce && c.got_remote && !c.remote_set) else {
            return Vec::new();
        };
        cur.remote_set = true;
        std::mem::take(&mut cur.staged)
            .into_iter()
            .map(|(candidate, mid, index)| Action::AddRemoteIce { nonce, candidate, mid, index })
            .collect()
    }

    /// The data channel opened.
    pub(crate) fn backend_open(&mut self, sid: u64, nonce: Nonce) -> Vec<Action> {
        if sid != self.sid || self.phase != Phase::Negotiating {
            return Vec::new();
        }
        let Some(cur) = self.cur.as_ref().filter(|c| c.nonce == nonce && c.local_sent && c.remote_set) else {
            return Vec::new();
        };
        let board = cur.board.clone();
        self.phase = Phase::Open;
        vec![Action::Opened { nonce, board }]
    }

    /// ICE went `disconnected` on an open channel: starts the grace period.
    pub(crate) fn ice_disconnected(&mut self, sid: u64, nonce: Nonce, now: Instant) -> Vec<Action> {
        if sid == self.sid && self.phase == Phase::Open {
            if let Some(cur) = self.cur.as_mut().filter(|c| c.nonce == nonce) {
                cur.disconnected.get_or_insert(now);
            }
        }
        Vec::new()
    }

    /// ICE recovered within the grace period.
    pub(crate) fn ice_connected(&mut self, sid: u64, nonce: Nonce) -> Vec<Action> {
        if sid == self.sid && self.phase == Phase::Open {
            if let Some(cur) = self.cur.as_mut().filter(|c| c.nonce == nonce) {
                cur.disconnected = None;
            }
        }
        Vec::new()
    }

    /// Terminal ICE / DTLS / channel failure.
    pub(crate) fn backend_failed(&mut self, sid: u64, nonce: Nonce) -> Vec<Action> {
        if sid != self.sid || !matches!(self.phase, Phase::Negotiating | Phase::Open) || self.nonce() != Some(nonce) {
            return Vec::new();
        }
        self.end(REASON_FAILED)
    }

    /// Deadlines: 10 s from the first `Offer` to channel open, 3 s of ICE `disconnected` once open.
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<Action> {
        let Some(cur) = self.cur.as_ref() else { return Vec::new() };
        match self.phase {
            Phase::Negotiating if now.saturating_duration_since(cur.started) >= NEGOTIATE_TIMEOUT => self.end(REASON_TIMEOUT),
            Phase::Open if cur.disconnected.is_some_and(|t| now.saturating_duration_since(t) >= DISCONNECT_GRACE) => {
                self.end(REASON_CLOSED)
            }
            _ => Vec::new(),
        }
    }

    /// Eligibility changed (`Allow`, leave, `Hello`/`Join`, backend callback): with no eligible
    /// board left, a negotiation aborts `not-eligible` and an open channel closes.
    pub(crate) fn recheck(&mut self, ctx: &Ctx<'_>) -> Vec<Action> {
        if ctx.eligible.is_empty() && matches!(self.phase, Phase::Negotiating | Phase::Open) {
            let out = self.end(RTC_ABORT_NOT_ELIGIBLE);
            self.backoff_offer(ctx.now);
            out
        } else {
            Vec::new()
        }
    }

    /// Plan B: the open channel's base connection was replaced by the redial (same remote); the
    /// attempt, its nonce and its backend carry on under the new base `sid`. Returns `false` (and
    /// changes nothing) unless the channel is open.
    pub(crate) fn rebind(&mut self, new_sid: u64) -> bool {
        if self.phase != Phase::Open {
            return false;
        }
        self.sid = new_sid;
        // Signalling counters belong to the base's control stream: the new one starts fresh.
        self.sent = 0;
        self.recv = 0;
        if let Some(cur) = self.cur.as_mut() {
            cur.disconnected = None;
        }
        true
    }

    /// The base connection died (or the peer was replaced / the node shut down): drop everything.
    pub(crate) fn base_closed(&mut self, sid: u64) -> Vec<Action> {
        if sid != self.sid {
            return Vec::new();
        }
        let out = self.cur.take().map(|c| Action::Close { nonce: c.nonce }).into_iter().collect();
        self.phase = Phase::Closed;
        out
    }
}

fn candidate_ok(candidate: &str) -> bool {
    !candidate.is_empty() && candidate.len() <= MAX_RTC_CANDIDATE && !candidate.contains(" typ relay")
}

/// A single data-only `m=application` section with a DTLS fingerprint and no relay candidate.
/// The browser / webrtc-rs does the real verification; this only refuses what v1 never sends.
fn sdp_ok(sdp: &str) -> bool {
    if sdp.is_empty() || sdp.len() > MAX_RTC_SDP {
        return false;
    }
    let (mut media, mut fingerprint, mut candidates) = (0, false, 0u32);
    for line in sdp.lines() {
        if let Some(m) = line.strip_prefix("m=") {
            if !m.starts_with("application ") {
                return false;
            }
            media += 1;
        } else if line.starts_with("a=fingerprint:") {
            fingerprint = true;
        } else if line.starts_with("a=candidate:") {
            // Embedded candidates count toward the same per-side budget and size cap as trickled ones.
            candidates += 1;
            if candidates > MAX_ICE || line.len() > MAX_RTC_CANDIDATE + "a=".len() || line.contains(" typ relay") {
                return false;
            }
        }
    }
    media == 1 && fingerprint
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Id = [1; 32];
    const B: Id = [2; 32];
    const SID: u64 = 7;

    fn sdp() -> String {
        "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:sha-256 AA:BB\r\n".into()
    }
    fn nonce(n: u8) -> Nonce {
        [n; 16]
    }
    fn boards(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }
    fn ctx<'a>(eligible: &'a [String], now: Instant) -> Ctx<'a> {
        Ctx { now, eligible, room: true }
    }
    fn env(board: &str, n: u8, msg: RtcMsg) -> RtcEnvelope {
        RtcEnvelope { version: RTC_VERSION, board: board.into(), nonce: nonce(n), msg }
    }
    fn ice(board: &str, n: u8, i: u32) -> RtcEnvelope {
        env(board, n, RtcMsg::Ice { candidate: format!("candidate:{i} 1 udp 1 10.0.0.1 9 typ host"), mid: "0".into(), index: 0 })
    }
    fn sent(out: &[Action]) -> Vec<&RtcEnvelope> {
        out.iter().filter_map(|a| if let Action::Send(e) = a { Some(e) } else { None }).collect()
    }
    fn is_abort(out: &[Action], reason: &str) -> bool {
        sent(out).iter().any(|e| matches!(&e.msg, RtcMsg::Abort { reason: r } if r == reason))
    }

    /// A (offerer, smaller id) and B (answerer) with an offer of board `b` already received by B.
    fn negotiating() -> (Attempt, Attempt, Vec<String>, Instant) {
        let (now, eligible) = (Instant::now(), boards(&["b"]));
        let mut a = Attempt::new(A, B, SID);
        let mut b = Attempt::new(B, A, SID);
        assert_eq!((a.role(), b.role()), (Role::Offerer, Role::Answerer));
        let c = ctx(&eligible, now);
        assert!(matches!(a.start_offer(SID, &c, nonce(1))[..], [Action::StartOfferer { .. }]));
        let offer = a.local_description(SID, nonce(1), sdp());
        let offer = sent(&offer)[0].clone();
        assert!(matches!(offer.msg, RtcMsg::Offer { .. }));
        assert!(matches!(b.on_message(SID, &c, offer)[..], [Action::StartAnswerer { .. }]));
        (a, b, eligible, now)
    }

    /// Both sides finish the description exchange and open.
    fn open_pair() -> (Attempt, Attempt, Vec<String>, Instant) {
        let (mut a, mut b, eligible, now) = negotiating();
        let c = ctx(&eligible, now);
        let answer = b.local_description(SID, nonce(1), sdp());
        let answer = sent(&answer)[0].clone();
        assert!(matches!(a.on_message(SID, &c, answer)[..], [Action::SetRemoteAnswer { .. }]));
        a.remote_description_installed(SID, nonce(1));
        b.remote_description_installed(SID, nonce(1));
        assert!(matches!(a.backend_open(SID, nonce(1))[..], [Action::Opened { .. }]));
        assert!(matches!(b.backend_open(SID, nonce(1))[..], [Action::Opened { .. }]));
        (a, b, eligible, now)
    }

    #[test]
    fn full_exchange_stages_early_ice_until_the_remote_description_is_installed() {
        let (mut a, mut b, eligible, now) = negotiating();
        let c = ctx(&eligible, now);
        // Local ICE before the local description is held, then sent after it.
        assert!(b.local_ice(SID, nonce(1), "candidate:9 1 udp 1 10.0.0.2 9 typ host".into(), "0".into(), 0).is_empty());
        let out = b.local_description(SID, nonce(1), sdp());
        let kinds: Vec<_> = sent(&out).iter().map(|e| e.msg.kind()).collect();
        assert_eq!(kinds, ["answer", "ice"]);
        // Remote ICE arriving before the backend installed the SDP is staged, not applied.
        assert!(b.on_message(SID, &c, ice("b", 1, 1)).is_empty());
        let applied = b.remote_description_installed(SID, nonce(1));
        assert!(matches!(applied[..], [Action::AddRemoteIce { .. }]));
        assert!(matches!(b.on_message(SID, &c, ice("b", 1, 2))[..], [Action::AddRemoteIce { .. }]), "after install: applied at once");
        // Offerer side: answer, ICE, open.
        let [answer, trickle] = [sent(&out)[0].clone(), sent(&out)[1].clone()];
        assert!(matches!(a.on_message(SID, &c, answer)[..], [Action::SetRemoteAnswer { .. }]));
        assert!(a.on_message(SID, &c, trickle).is_empty());
        assert!(matches!(a.remote_description_installed(SID, nonce(1))[..], [Action::AddRemoteIce { .. }]));
        assert!(matches!(a.backend_open(SID, nonce(1))[..], [Action::Opened { .. }]));
        assert_eq!(a.phase(), Phase::Open);
    }

    #[test]
    fn the_smaller_id_offers_and_glare_is_ignored() {
        let (now, eligible) = (Instant::now(), boards(&["b"]));
        let c = ctx(&eligible, now);
        let mut answerer = Attempt::new(B, A, SID);
        assert!(answerer.start_offer(SID, &c, nonce(1)).is_empty(), "the larger id never offers");
        let mut offerer = Attempt::new(A, B, SID);
        offerer.start_offer(SID, &c, nonce(1));
        // An Offer arriving at the offerer is a wrong-role message.
        assert!(offerer.on_message(SID, &c, env("b", 2, RtcMsg::Offer { sdp: sdp() })).is_empty());
        assert_eq!((offerer.phase(), offerer.nonce()), (Phase::Negotiating, Some(nonce(1))));
        // An Answer arriving at the answerer is unsolicited.
        let mut b = Attempt::new(B, A, SID);
        assert!(b.on_message(SID, &c, env("b", 1, RtcMsg::Answer { sdp: sdp() })).is_empty());
    }

    #[test]
    fn stale_nonces_connections_and_boards_cannot_touch_the_live_attempt() {
        let (mut a, mut b, eligible, now) = negotiating();
        let c = ctx(&eligible, now);
        let answer = b.local_description(SID, nonce(1), sdp());
        let answer = sent(&answer)[0].clone();
        // Wrong nonce, wrong board, wrong connection: nothing happens.
        let mut stale = answer.clone();
        stale.nonce = nonce(9);
        assert!(a.on_message(SID, &c, stale).is_empty());
        let mut wrong_board = answer.clone();
        wrong_board.board = "other".into();
        assert!(a.on_message(SID, &c, wrong_board).is_empty());
        assert!(a.on_message(SID + 1, &c, answer.clone()).is_empty());
        assert!(a.local_description(SID + 1, nonce(1), sdp()).is_empty());
        assert!(a.backend_failed(SID, nonce(9)).is_empty(), "callback of an old nonce");
        assert!(a.on_message(SID, &c, env("b", 9, RtcMsg::Abort { reason: "failed".into() })).is_empty());
        assert_eq!(a.phase(), Phase::Negotiating);
        // The real answer still works, a replayed one does not.
        assert!(matches!(a.on_message(SID, &c, answer.clone())[..], [Action::SetRemoteAnswer { .. }]));
        assert!(a.on_message(SID, &c, answer).is_empty(), "replayed answer");
        // A new base connection starts from nothing, and the old sid can no longer drive anything.
        let mut fresh = Attempt::new(A, B, SID + 1);
        assert_eq!((fresh.phase(), fresh.offers(), fresh.nonce()), (Phase::Idle, 0, None));
        assert!(matches!(fresh.start_offer(SID + 1, &c, nonce(2))[..], [Action::StartOfferer { .. }]));
        assert!(matches!(a.base_closed(SID)[..], [Action::Close { .. }]));
        assert_eq!(a.phase(), Phase::Closed);
        let _ = b;
    }

    #[test]
    fn offers_for_ineligible_boards_or_a_busy_node_abort_and_store_nothing() {
        let (now, eligible) = (Instant::now(), boards(&["b"]));
        let c = ctx(&eligible, now);
        let mut b = Attempt::new(B, A, SID);
        let out = b.on_message(SID, &c, env("elsewhere", 1, RtcMsg::Offer { sdp: sdp() }));
        assert!(is_abort(&out, RTC_ABORT_NOT_ELIGIBLE) && sent(&out)[0].board == "elsewhere" && sent(&out)[0].nonce == nonce(1));
        assert_eq!((b.phase(), b.nonce()), (Phase::Idle, None), "an ineligible answerer stores nothing");
        // Pending guest (no eligible board at all) is the same.
        let out = b.on_message(SID, &Ctx { now, eligible: &[], room: true }, env("b", 2, RtcMsg::Offer { sdp: sdp() }));
        assert!(is_abort(&out, RTC_ABORT_NOT_ELIGIBLE));
        // Over the node limits: busy, closed for good (stays on the relay).
        let out = b.on_message(SID, &Ctx { now, eligible: &eligible, room: false }, env("b", 3, RtcMsg::Offer { sdp: sdp() }));
        assert!(is_abort(&out, "busy"));
        assert_eq!(b.phase(), Phase::Closed);
    }

    #[test]
    fn not_eligible_aborts_space_out_at_most_three_offers() {
        let (now, eligible) = (Instant::now(), boards(&["b"]));
        let mut a = Attempt::new(A, B, SID);
        let backoff = NOT_ELIGIBLE_BACKOFF;
        let mut offer_at = now;
        for round in 1..=3u8 {
            let c = ctx(&eligible, offer_at);
            assert!(matches!(a.start_offer(SID, &c, nonce(round))[..], [Action::StartOfferer { .. }]), "offer {round}");
            let out = a.on_message(SID, &c, env("b", round, RtcMsg::Abort { reason: RTC_ABORT_NOT_ELIGIBLE.into() }));
            assert!(matches!(out[..], [Action::Close { .. }]));
            assert_eq!(a.phase(), Phase::Idle, "not-eligible does not use up the attempt");
            let before_retry = ctx(&eligible, offer_at + backoff - Duration::from_millis(1));
            assert!(a.start_offer(SID, &before_retry, nonce(round + 1)).is_empty(), "the next offer waits for backoff");
            assert_eq!(a.offers(), round, "waiting does not spend an offer");
            offer_at += backoff;
        }
        let c = ctx(&eligible, offer_at);
        assert!(a.start_offer(SID, &c, nonce(4)).is_empty(), "no fourth offer");
        // The answerer side stops answering after three offers as well.
        let mut b = Attempt::new(B, A, SID);
        for round in 1..=3u8 {
            assert!(is_abort(&b.on_message(SID, &Ctx { now, eligible: &[], room: true }, env("b", round, RtcMsg::Offer { sdp: sdp() })), RTC_ABORT_NOT_ELIGIBLE));
        }
        assert!(b.on_message(SID, &c, env("b", 4, RtcMsg::Offer { sdp: sdp() })).is_empty());
    }

    #[test]
    fn premature_ice_and_replays_are_ignored() {
        let (now, eligible) = (Instant::now(), boards(&["b"]));
        let c = ctx(&eligible, now);
        let mut a = Attempt::new(A, B, SID);
        assert!(a.on_message(SID, &c, ice("b", 1, 0)).is_empty(), "ICE with no attempt");
        a.start_offer(SID, &c, nonce(1));
        a.local_description(SID, nonce(1), sdp());
        assert!(a.on_message(SID, &c, ice("b", 1, 1)).is_empty(), "ICE before the answer");
        a.on_message(SID, &c, env("b", 1, RtcMsg::Answer { sdp: sdp() }));
        a.remote_description_installed(SID, nonce(1));
        assert!(a.remote_description_installed(SID, nonce(1)).is_empty());
        // The premature candidate was dropped, not remembered.
        assert!(matches!(a.on_message(SID, &c, ice("b", 1, 2))[..], [Action::AddRemoteIce { .. }]));
        // A second Offer at an answerer that already negotiates (or is open) is a replay.
        let (_, mut b, eligible, now) = negotiating();
        let c = ctx(&eligible, now);
        assert!(b.on_message(SID, &c, env("b", 5, RtcMsg::Offer { sdp: sdp() })).is_empty());
        assert_eq!(b.nonce(), Some(nonce(1)));
    }

    #[test]
    fn floods_and_over_cap_records_are_refused() {
        // 48 frames pass; the 49th closes the attempt even when every frame was junk.
        let (now, eligible) = (Instant::now(), boards(&["b"]));
        let c = ctx(&eligible, now);
        let mut a = Attempt::new(A, B, SID);
        for i in 0..MAX_MESSAGES {
            assert!(a.on_message(SID, &c, ice("b", 1, i)).is_empty());
            assert_eq!(a.phase(), Phase::Idle);
        }
        a.on_message(SID, &c, ice("b", 1, 99));
        assert_eq!(a.phase(), Phase::Closed);
        assert!(a.start_offer(SID, &c, nonce(1)).is_empty());

        // More than 32 remote candidates fail the attempt with `limit`.
        let (_a, mut b, eligible, now) = negotiating();
        let c = ctx(&eligible, now);
        b.remote_description_installed(SID, nonce(1));
        for i in 0..MAX_ICE {
            assert!(matches!(b.on_message(SID, &c, ice("b", 1, i))[..], [Action::AddRemoteIce { .. }]));
        }
        let out = b.on_message(SID, &c, ice("b", 1, 100));
        assert!(is_abort(&out, "limit") && matches!(out.last(), Some(Action::Close { .. })));
        assert_eq!(b.phase(), Phase::Closed);
        // Local candidates beyond 32 are dropped, not sent; all wait for the local description.
        let (_peer, mut b, _e, _) = negotiating();
        for i in 0..MAX_ICE + 5 {
            assert!(b.local_ice(SID, nonce(1), format!("candidate:{i} 1 udp 1 10.0.0.1 9 typ host"), "0".into(), 0).is_empty());
        }
        assert_eq!(sent(&b.local_description(SID, nonce(1), sdp())).len(), 1 + MAX_ICE as usize);

        // Oversized / empty / relay candidates and bad descriptions never reach the backend.
        let (mut a, _b, eligible, now) = negotiating();
        let c = ctx(&eligible, now);
        a.on_message(SID, &c, env("b", 1, RtcMsg::Answer { sdp: sdp() }));
        a.remote_description_installed(SID, nonce(1));
        for bad in ["", "candidate:1 1 udp 1 10.0.0.1 9 typ relay raddr 0.0.0.0", &"x".repeat(MAX_RTC_CANDIDATE + 1)] {
            let e = env("b", 1, RtcMsg::Ice { candidate: bad.to_owned(), mid: "0".into(), index: 0 });
            assert!(a.on_message(SID, &c, e).is_empty());
            assert!(a.local_ice(SID, nonce(1), bad.to_owned(), "0".into(), 0).is_empty());
        }
        assert_eq!(a.phase(), Phase::Negotiating);
        for bad in [
            String::new(),
            "v=0\r\nm=audio 9 RTP/AVP 0\r\na=fingerprint:sha-256 AA\r\n".into(),
            "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n".into(),
            format!("{}a=candidate:1 1 udp 1 1.1.1.1 9 typ relay\r\n", sdp()),
            format!("{}{}", sdp(), "a=x\r\n".repeat(MAX_RTC_SDP / 4)),
        ] {
            let mut x = Attempt::new(B, A, SID);
            assert!(x.on_message(SID, &c, env("b", 1, RtcMsg::Offer { sdp: bad })).iter().all(|a| matches!(a, Action::Send(_))));
            assert_eq!(x.phase(), Phase::Closed);
        }
    }

    #[test]
    fn orderly_aborts_deadlines_and_eligibility_loss_end_the_attempt() {
        // Peer abort closes without a reply.
        let (mut a, _b, eligible, now) = negotiating();
        let c = ctx(&eligible, now);
        let out = a.on_message(SID, &c, env("b", 1, RtcMsg::Abort { reason: "failed".into() }));
        assert!(matches!(out[..], [Action::Close { .. }]));
        assert_eq!(a.phase(), Phase::Closed);
        // 10 s before the channel opens: abort `timeout`, closed.
        let (mut a, _b, _e, now) = negotiating();
        assert!(a.tick(now + Duration::from_secs(9)).is_empty());
        let out = a.tick(now + NEGOTIATE_TIMEOUT);
        assert!(is_abort(&out, "timeout") && matches!(out.last(), Some(Action::Close { .. })));
        assert_eq!(a.phase(), Phase::Closed);
        assert!(a.tick(now + Duration::from_secs(60)).is_empty());
        // Open channel: 3 s of ICE disconnected closes, a recovery resets the grace.
        let (mut a, _b, _e, now) = open_pair();
        a.ice_disconnected(SID, nonce(1), now);
        assert!(a.tick(now + Duration::from_secs(2)).is_empty());
        a.ice_connected(SID, nonce(1));
        assert!(a.tick(now + Duration::from_secs(10)).is_empty(), "recovered");
        a.ice_disconnected(SID, nonce(1), now + Duration::from_secs(10));
        let out = a.tick(now + Duration::from_secs(10) + DISCONNECT_GRACE);
        assert!(is_abort(&out, "closed"));
        assert_eq!(a.phase(), Phase::Closed);
        // Backend failure of the live nonce closes; of an old nonce is ignored.
        let (mut a, _b, _e, _) = open_pair();
        assert!(a.backend_failed(SID, nonce(8)).is_empty());
        assert!(is_abort(&a.backend_failed(SID, nonce(1)), "failed"));
        // Eligibility: another board left keeps it, none left closes (open) or aborts (negotiating).
        let (mut a, _b, _e, now) = open_pair();
        let two = boards(&["b", "c"]);
        assert!(a.recheck(&ctx(&two[1..], now)).is_empty());
        assert!(is_abort(&a.recheck(&ctx(&[], now)), RTC_ABORT_NOT_ELIGIBLE));
        assert_eq!(a.phase(), Phase::Closed);
        let (mut a, _b, eligible, now) = negotiating();
        assert!(is_abort(&a.recheck(&ctx(&[], now)), RTC_ABORT_NOT_ELIGIBLE));
        assert_eq!(a.phase(), Phase::Idle, "may offer again once eligible");
        assert!(a.start_offer(SID, &ctx(&eligible, now), nonce(2)).is_empty(), "local abort also backs off");
    }

    #[test]
    fn node_limits_cap_negotiating_and_open_peers() {
        let (now, eligible) = (Instant::now(), boards(&["b"]));
        let mk = |phase| {
            let mut a = Attempt::new(A, B, SID);
            a.start_offer(SID, &ctx(&eligible, now), nonce(1));
            a.phase = phase;
            a
        };
        assert!(room(&[mk(Phase::Negotiating)]));
        assert!(!room(&[mk(Phase::Negotiating), mk(Phase::Negotiating)]));
        let open: Vec<_> = (0..MAX_OPEN).map(|_| mk(Phase::Open)).collect();
        assert!(!room(&open), "eight open peers fill the node");
        assert!(room(&open[..MAX_OPEN - 1]));
        let mut a = Attempt::new(A, B, SID);
        assert!(a.start_offer(SID, &Ctx { now, eligible: &eligible, room: false }, nonce(1)).is_empty());
        assert_eq!(a.phase(), Phase::Idle, "no room: stay on the relay, try again later");
    }

    #[test]
    fn sdp_with_too_many_or_oversized_or_relay_candidates_is_refused() {
        let with = |lines: Vec<String>| format!("{}{}", sdp(), lines.join("\r\n") + "\r\n");
        let cand = |i: u32| format!("a=candidate:{i} 1 udp 1 10.0.0.1 9 typ host");
        assert!(sdp_ok(&with((0..MAX_ICE).map(cand).collect())), "at the cap");
        assert!(!sdp_ok(&with((0..MAX_ICE + 1).map(cand).collect())), "over the cap");
        assert!(!sdp_ok(&with(vec![format!("a=candidate:1 1 udp 1 {} 9 typ host", "9".repeat(MAX_RTC_CANDIDATE))])));
        assert!(!sdp_ok(&with(vec!["a=candidate:1 1 udp 1 10.0.0.1 9 typ relay raddr 0.0.0.0".into()])));
    }

    #[test]
    fn rebind_keeps_an_open_attempt_under_a_new_base_and_refuses_the_rest() {
        let (mut a, _b, eligible, now) = open_pair();
        assert!(a.rebind(SID + 1));
        assert_eq!((a.phase(), a.sid(), a.nonce()), (Phase::Open, SID + 1, Some(nonce(1))));
        // The old base's close is stale now; the new base's close ends the attempt.
        assert!(a.base_closed(SID).is_empty());
        assert_eq!(a.phase(), Phase::Open);
        a.base_closed(SID + 1);
        assert_eq!(a.phase(), Phase::Closed);
        assert!(!a.rebind(SID + 2), "closed attempts are not revived");
        // Not open yet: nothing to carry over.
        let mut n = Attempt::new(A, B, SID);
        n.start_offer(SID, &ctx(&eligible, now), nonce(2));
        assert!(!n.rebind(SID + 1));
        assert_eq!(n.sid(), SID);
    }

    #[test]
    fn debug_output_never_prints_descriptions_or_candidates() {
        let secret = "SECRET-ICE-UFRAG";
        let e = env("b", 1, RtcMsg::Offer { sdp: format!("a=ice-ufrag:{secret}") });
        let a = Action::StartAnswerer { nonce: nonce(1), board: "b".into(), sdp: secret.into() };
        let i = Action::AddRemoteIce { nonce: nonce(1), candidate: secret.into(), mid: "0".into(), index: 0 };
        let shown = format!("{e:?} {:?} {a:?} {i:?} {:?}", Action::Send(e.clone()), crate::wire::Ctrl::Rtc(e.clone()));
        assert!(!shown.contains(secret), "{shown}");
    }
}
