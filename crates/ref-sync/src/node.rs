//! The node actor: owns all sync state; connection, beacon and blob tasks talk
//! to it through [`Msg`].
//!
//! Handshake per connection: both sides open a control stream and send
//! `Hello { tags }`. A side that has joined a board whose tag the other side
//! lists sends `Join { board, version }` (once per connection). Receiving a
//! `Join` for a board we have joined confirms the peer for that board: we emit
//! PeerUp + DocHello, answer with our own `Join` if not sent yet, and announce
//! our blobs. Docs, presence and blob requests only flow between confirmed
//! peers.
//!
//! Duplicate connections (both sides dialled at once) are resolved the same
//! way on both ends: the connection dialled by the smaller node id wins.

#[cfg(not(target_arch = "wasm32"))]
use crate::beacon::{self, Beacon};
use crate::blobs::{self, BlobIo};
use crate::board_policy::{self, BoardRelay, RelayBook, RelayPlan};
use crate::keeper::{self, KeeperClient};
use crate::mesh::{self, PeerEntry};
use crate::rt::{self, Instant, MissedTickBehavior};
use crate::PeerPath;
use crate::wire::{self, Ctrl, LiveFrame, WirePresence};
use crate::{
    BlobPolicy, Command, EpSlot, Events, KeptBlob, MAX_KEEPER_BLOBS, MAX_KEEPER_UPLOADS, MAX_LIVE_PRESENCE_BYTES, MAX_PARALLEL_BLOBS, Presence, SyncEvent, UserInfo,
    board_tag, decode_peer, lod, valid_board_id, valid_hash,
};
use iroh::endpoint::{Connection, PathList};
#[cfg(not(target_arch = "wasm32"))]
use iroh::TransportAddr;
use iroh::{Endpoint, EndpointAddr, EndpointId, Watcher as _};
use n0_future::StreamExt as _;
use std::collections::{BTreeSet, HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use tokio::sync::watch;
use tokio::sync::{Semaphore, mpsc, oneshot};

pub(crate) mod rtc;
pub(crate) mod upgrade;

type Tag = [u8; 16];

const PRESENCE_EVERY: Duration = Duration::from_millis(33);
/// Timer jitter must not push a due update to the next tick.
const PRESENCE_SLACK: Duration = Duration::from_millis(8);
/// Keep an unchanged active live-preview presence alive on the wire so the receiver's timeout never expires mid-hold.
const LIVE_HEARTBEAT: Duration = Duration::from_secs(2);
const MAX_PRIORITY_BLOBS: usize = 64;
#[cfg(not(target_arch = "wasm32"))]
const DIAL_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(target_arch = "wasm32")]
const DIAL_TIMEOUT: Duration = Duration::from_secs(4);
/// When the home relay stays disconnected with no active peers, rebind the endpoint to clear
/// iroh's exponential relay backoff (up to 16-32 s): fast during the first 30 s, gentler after.
const RELAY_REBIND_FAST: Duration = Duration::from_secs(3);
const RELAY_REBIND_SLOW: Duration = Duration::from_secs(15);
const RELAY_FAST_WINDOW: Duration = Duration::from_secs(30);
/// A newly rebound native endpoint needs time for its first net report (~3.2 s on a relay without
/// QAD) before another rebind, without waiting the full initial startup grace.
const RELAY_REBIND_GRACE: Duration = Duration::from_secs(5);
/// An initial native endpoint is not rebound before this age: longer than `DIAL_TIMEOUT` (8 s), so
/// a dial made on it ends first, and than `RELAY_START_WAIT` (8 s), so the start check sees it.
const RELAY_FIRST_WAIT: Duration = Duration::from_secs(9);
/// The endpoint starts without waiting for the relay; a relay that has not come online this long
/// after start stops the node with a start error (as the old wait in `start` did).
#[cfg(not(target_arch = "wasm32"))]
const RELAY_START_WAIT: Duration = Duration::from_secs(8);
/// Off-side probe of a board's custom relay before the shared endpoint joins it. Short enough to
/// keep the tab's connect spinner honest, long enough for a relay without QAD (~3.2 s).
#[cfg(not(target_arch = "wasm32"))]
const RELAY_PREFLIGHT_WAIT: Duration = Duration::from_secs(8);
const _: () = assert!(RELAY_REBIND_GRACE.as_millis() >= RELAY_REBIND_FAST.as_millis());
const _: () = assert!(RELAY_FIRST_WAIT.as_millis() > DIAL_TIMEOUT.as_millis());
#[cfg(not(target_arch = "wasm32"))]
const _: () = assert!(RELAY_FIRST_WAIT.as_millis() > RELAY_START_WAIT.as_millis());
/// A beacon peer counts as present this long after its last packet.
#[cfg(not(target_arch = "wasm32"))]
const BEACON_TTL: Duration = Duration::from_secs(5);
/// The larger node id dials a beacon peer only after waiting this long.
#[cfg(not(target_arch = "wasm32"))]
const DIAL_GRACE: Duration = Duration::from_secs(3);
/// Do not ask the same peer for the same blob again for this long after a failure.
const RETRY_AFTER: Duration = Duration::from_secs(5);
const MAX_ACCESS_MESSAGE: usize = 256 * 1024;

pub(crate) struct NodeConfig {
    pub relay_url: Option<String>,
    /// Relay setting a board without its own follows (single-board desktop and web).
    pub default_relay: BoardRelay,
    pub user: UserInfo,
    pub blobs: Arc<dyn BlobIo>,
    pub policy: BlobPolicy,
    /// Changed at run time by `SyncHandle::set_serve`.
    pub serve: bool,
    /// Serve only hashes announced with `Command::Have`, and do not announce
    /// downloaded blobs on our own (web: the glue decides what a device serves).
    pub announced_only: bool,
    /// Most blobs sent at once (`None` = no limit); the rest wait.
    pub max_serves: Option<usize>,
}

pub enum Msg {
    Cmd(Command),
    Conn { conn: Connection, outgoing: bool, ep_gen: u64 },
    DialFailed { id: EndpointId, ep_gen: u64 },
    RelayStatus { ep_gen: u64, online: bool },
    Rebound {
        ep_gen: u64,
        bound_n0: bool,
        bound_custom: Option<iroh::RelayUrl>,
        result: anyhow::Result<(Endpoint, Option<rtc::Setup>)>,
    },
    /// A WebRTC backend callback for the attempt with `event.nonce`.
    Rtc { id: EndpointId, event: crate::webrtc::Event },
    /// Serialized relay-map insertion finished on `ep_gen`.
    RelayAdded { ep_gen: u64, custom: Vec<iroh::RelayUrl>, n0: bool },
    /// Serialized relay-map removal finished on `ep_gen`.
    RelayRemoved { ep_gen: u64, custom: Vec<iroh::RelayUrl>, n0: bool },
    /// `RELAY_START_WAIT` after start: report a relay that never came online.
    #[cfg(not(target_arch = "wasm32"))]
    RelayStartCheck,
    Frame { id: EndpointId, sid: usize, ctrl: Ctrl },
    Datagram { id: EndpointId, sid: usize, bytes: Vec<u8> },
    Closed { id: EndpointId, sid: usize },
    #[cfg(not(target_arch = "wasm32"))]
    Beacon { addr: EndpointAddr, tags: Vec<Tag>, from: SocketAddr },
    /// A connection's selected path changed between LAN and non-LAN.
    Paths { id: EndpointId, sid: usize, lan: bool },
    /// The off-side preflight of a board's custom relay finished.
    #[cfg(not(target_arch = "wasm32"))]
    RelayProbed { url: iroh::RelayUrl, result: anyhow::Result<()> },
    Fetched { board: String, hash: String, peer: EndpointId, result: anyhow::Result<()> },
    MayServe { id: EndpointId, board: String, hash: String, reply: oneshot::Sender<bool> },
    /// A peer has read a whole blob from us.
    Served { id: EndpointId, board: String, hash: String },
    KeeperConn { conn: Connection, ep_gen: u64 },
    KeeperDialFailed { ep_gen: u64 },
    KeeperFrameRaw { sid: usize, bytes: Vec<u8> },
    KeeperClosed { sid: usize },
    KeeperFetched {
        board: String,
        hash: String,
        plain_len: Option<u64>,
        made_progress: bool,
        result: anyhow::Result<()>,
    },
    KeeperUploaded {
        board: String,
        hash: String,
        result: anyhow::Result<[u8; 32]>,
    },
    /// Close the endpoint and stop the node (drops the event sender).
    Shutdown,
}

struct Board {
    tag: Tag,
    version: Vec<u8>,
    comments_version: Option<Vec<u8>>,
    /// latest local presence (also greets peers that join later)
    presence: Option<Presence>,
    presence_dirty: bool,
    /// peers named by a ticket in `join`: always dialled
    ticket_peers: HashSet<EndpointId>,
    /// last value of the leaf rules L1/L2 (spec 6.3), for the catch-up on a change
    members_first: bool,
}

struct Peer {
    conn: Connection,
    sid: usize,
    outgoing: bool,
    out: mpsc::UnboundedSender<Ctrl>,
    user: Option<UserInfo>,
    tags: HashSet<Tag>,
    /// Boards reported via `PeerSeen`, including peers still waiting for admission.
    seen_boards: HashSet<String>,
    sent_join: HashSet<String>,
    sent_comments_join: HashSet<String>,
    /// boards confirmed both ways
    boards: HashSet<String>,
    haves: HashMap<String, HashSet<String>>,
    /// latest viewport this peer reported, per board
    views: HashMap<String, [f64; 4]>,
    /// what this peer last received from us, per board
    presence_sent: HashMap<String, (Instant, Presence)>,
    mesh: PeerMesh,
    /// latest `Hello` carried `CAP_KEEP`
    keep_cap: bool,
    share2_cap: bool,
    /// latest `Hello` carried `CAP_PRESENCE_LIVE`
    live_cap: bool,
    /// The selected path has a local-network remote address.
    lan: bool,
    /// The path last reported per joined board (`SyncEvent::PeerPath`).
    path_sent: HashMap<String, PeerPath>,
}

/// Mesh state of one connection (spec 6.1, 6.5).
#[derive(Default)]
struct PeerMesh {
    /// latest `Hello` carried the mesh capability tag
    cap: bool,
    /// latest `Hello` carried the relay-only capability tag
    relay_only: bool,
    /// when the peer was first confirmed on a board (this confirmation)
    confirmed_at: HashMap<String, Instant>,
    /// boards whose last `Join` from the peer carried a non-empty version
    has_version: HashSet<String>,
    /// the last `Peers` list sent to the peer, per board
    peers_sent: HashMap<String, Vec<PeerEntry>>,
    /// confirmed on some board at some time on this connection
    ever_confirmed: bool,
    /// when the connection started to share nothing (idle close)
    idle_since: Option<Instant>,
    /// when this node opened the connection by a mesh dial; cleared on the first confirmation
    mesh_opened: Option<Instant>,
}

impl PeerMesh {
    fn forget(&mut self, board: &str) {
        self.confirmed_at.remove(board);
        self.has_version.remove(board);
        self.peers_sent.remove(board);
    }
}

impl Peer {
    fn send(&self, c: Ctrl) {
        let _ = self.out.send(c);
    }
}

#[derive(Default)]
struct Known {
    addr: Option<EndpointAddr>,
    #[cfg(not(target_arch = "wasm32"))]
    beacon_tags: HashSet<Tag>,
    #[cfg(not(target_arch = "wasm32"))]
    beacon_seen: Option<Instant>,
    /// when we first saw it on the beacon while not connected
    #[cfg(not(target_arch = "wasm32"))]
    waiting_since: Option<Instant>,
    next_dial: Option<Instant>,
    failures: u32,
    last_failure: Option<Instant>,
    /// the dial in flight is a mesh dial (spec 6.2), not a ticket or beacon dial
    mesh_dial: bool,
}

impl Known {
    fn record_dial_failure(&mut self, now: Instant, is_wasm: bool) {
        self.failures += 1;
        self.last_failure = Some(now);
        self.next_dial = Some(now + dial_backoff(self.failures, is_wasm));
    }

    fn dial_ready(&self, now: Instant) -> bool {
        self.next_dial.is_none_or(|t| t <= now)
    }
}

pub(crate) fn dial_backoff(failures: u32, is_wasm: bool) -> Duration {
    if is_wasm {
        Duration::from_secs((1u64 << failures.saturating_sub(1).min(2)).min(4))
    } else {
        Duration::from_secs((1u64 << failures.min(4)).min(15))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct JoinPlan {
    notify_confirmed: bool,
    refetch: bool,
    fast_return: bool,
}

fn plan_join(already: bool, prev_version: &[u8], new_version: &[u8], added_peers: bool) -> JoinPlan {
    let refetch = already && new_version.is_empty();
    let notify_confirmed = already && !new_version.is_empty() && prev_version != new_version;
    JoinPlan { notify_confirmed, refetch, fast_return: notify_confirmed && !added_peers }
}

fn cap_mesh() -> Tag {
    mesh::cap_tag("mesh-1")
}

fn cap_relay_only() -> Tag {
    mesh::cap_tag("relay-only-1")
}

fn cap_keep() -> Tag {
    ref_keep::cap_keep()
}

fn cap_share2() -> Tag {
    crate::cap_share2()
}

fn cap_presence_live() -> Tag {
    mesh::cap_tag("presence-live-1")
}

/// Tags of our `Hello`: the joined boards, then the capability tags (spec 5.1, keeper §13).
/// The LAN beacon carries board tags only.
fn hello_tags(boards: impl Iterator<Item = Tag>, policy: &mesh::Policy) -> Vec<Tag> {
    let mut tags: Vec<Tag> = boards.collect();
    if policy.enabled {
        tags.push(cap_mesh());
    }
    if policy.relay_only {
        tags.push(cap_relay_only());
    }
    tags.push(cap_keep());
    tags.push(cap_share2());
    tags.push(cap_presence_live());
    tags
}

struct PresencePeer<'a> {
    live_cap: bool,
    views: &'a HashMap<String, [f64; 4]>,
    presence_sent: &'a mut HashMap<String, (Instant, Presence)>,
    out: &'a mpsc::UnboundedSender<Ctrl>,
}

fn flush_board_presence<'a>(
    now: Instant,
    name: &str,
    b: &mut Board,
    policy: &mesh::Policy,
    peers: impl IntoIterator<Item = PresencePeer<'a>>,
) {
    let Some(p) = &b.presence else { return };
    let live_active = !p.live.is_empty();
    if !b.presence_dirty && !live_active {
        return;
    }
    let mut peers: Vec<PresencePeer<'a>> = peers.into_iter().collect();
    let crowd = crowd_gap(policy, peers.len());
    let mut waiting = false;
    for peer in &mut peers {
        let due = match peer.presence_sent.get(name) {
            Some((at, last)) if last == p => {
                if peer.live_cap && live_active && now.saturating_duration_since(*at) >= LIVE_HEARTBEAT {
                    true
                } else {
                    continue;
                }
            }
            Some((at, last)) => {
                lod::presence_urgent(last, p)
                    || (now + PRESENCE_SLACK).saturating_duration_since(*at)
                        >= lod::presence_gap(p, peer.views.get(name).copied()).max(crowd)
            }
            None => true,
        };
        if due {
            let _ = peer.out.send(build_presence_ctrl(peer.live_cap, name.to_owned(), p));
            peer.presence_sent.insert(name.to_owned(), (now, p.clone()));
        } else {
            waiting = true;
        }
    }
    // Slowed peers still get the final state on a later tick.
    b.presence_dirty = waiting;
}

/// Choose v2 `Ctrl::PresenceLive` only for peers that advertised `CAP_PRESENCE_LIVE` and when `live` is non-empty.
fn build_presence_ctrl(live_cap: bool, board: String, p: &Presence) -> Ctrl {
    if live_cap && !p.live.is_empty() && p.live.len() <= MAX_LIVE_PRESENCE_BYTES {
        Ctrl::PresenceLive { board, presence: WirePresence::from(p), live: p.live.clone() }
    } else {
        Ctrl::Presence { board, presence: WirePresence::from(p) }
    }
}

/// `Ctrl::PresenceLive` is accepted only from a confirmed peer within the payload limit.
fn accepts_presence_live(confirmed: bool, len: usize) -> bool {
    confirmed && len <= MAX_LIVE_PRESENCE_BYTES
}

/// `Ctrl::Keep` is sent only to peers that advertised `CAP_KEEP` and are confirmed on the board.
fn can_send_keep(keep_cap: bool, confirmed: bool) -> bool {
    keep_cap && confirmed
}

/// `Ctrl::Keep` is accepted only from a peer confirmed on the board and within the record limit.
fn accepts_keep(confirmed: bool, len: usize) -> bool {
    confirmed && len <= ref_keep::MAX_RECORD_BYTES
}

/// What the hub knows about a peer on `board`, or `None` when it is not confirmed there.
fn confirmed_view(id: &EndpointId, m: &PeerMesh, board: &str, ticket: bool) -> Option<mesh::Confirmed> {
    let since = *m.confirmed_at.get(board)?;
    Some(mesh::Confirmed {
        id: *id.as_bytes(),
        mesh: m.cap,
        relay_only: m.relay_only,
        since,
        has_version: m.has_version.contains(board),
        ticket,
    })
}

/// This node's side of the mesh dial rules for one board.
struct MeshGate<'a> {
    me: mesh::Id,
    now: Instant,
    policy: &'a mesh::Policy,
    allowed: Option<&'a HashSet<String>>,
    version_empty: bool,
}

struct MeshSets<'a> {
    /// mesh peers (not ticket peers of the board) confirmed on the board
    confirmed: &'a HashSet<mesh::Id>,
    connected: &'a HashSet<mesh::Id>,
    dialing: &'a HashSet<mesh::Id>,
    /// ticket peers of any joined board (rule 7)
    ticket: &'a HashSet<mesh::Id>,
}

/// One pass over the listed ids of a board (spec 6.2): returns the ids to dial.
/// The load against `MESH_MAX` = the confirmed mesh peers, plus listed non-ticket
/// ids being dialled or connected but not confirmed yet (the `Join` round trip),
/// plus the ids picked in this pass. `waiting` holds the candidates' wait start
/// (pruned here); `ready` is the per-id dial backoff.
fn mesh_walk(
    gate: &MeshGate,
    listed: &[PeerEntry],
    sets: MeshSets,
    waiting: &mut HashMap<mesh::Id, Instant>,
    ready: impl Fn(&mesh::Id) -> bool,
) -> Vec<mesh::Id> {
    let opening = listed
        .iter()
        .filter(|e| {
            !sets.ticket.contains(&e.id)
                && !sets.confirmed.contains(&e.id)
                && (sets.dialing.contains(&e.id) || sets.connected.contains(&e.id))
        })
        .count();
    let mut load = sets.confirmed.len() + opening;
    waiting.retain(|id, _| listed.iter().any(|e| e.id == *id) && !sets.connected.contains(id));
    let mut picks = vec![];
    for entry in listed {
        let id = entry.id;
        if sets.ticket.contains(&id) || sets.connected.contains(&id) {
            waiting.remove(&id);
            continue;
        }
        if sets.dialing.contains(&id) {
            continue;
        }
        let text = EndpointId::from_bytes(&id).map(|id| id.to_string()).unwrap_or_default();
        if !mesh::may_dial(gate.policy, entry, gate.allowed, &text, gate.version_empty, load) {
            waiting.remove(&id);
            continue;
        }
        let since = *waiting.entry(id).or_insert(gate.now);
        if mesh::my_turn(&gate.me, &id, since, gate.now) && ready(&id) {
            picks.push(id);
            load += 1;
        }
    }
    picks
}

#[derive(Debug, PartialEq, Eq)]
enum BlobPick<T> {
    From(T),
    /// only non-preferred sources and the wait is not over
    Hold,
    Nothing,
}

/// Blob download source preference order (keeper spec §11): LAN peer, keeper, member, guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum BlobTier {
    Lan = 0,
    Keeper = 1,
    Member = 2,
    Guest = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BlobFrom {
    Peer(EndpointId),
    Keeper,
}

/// Most downloads one source of this kind gives this device at once. Every source keeps its own count, so a slow one
/// is busy longer and is asked for fewer files: the load finds its balance without measuring anybody's line.
const fn source_slots(tier: BlobTier) -> usize {
    match tier {
        BlobTier::Lan => crate::MAX_PARALLEL_BLOBS,
        BlobTier::Keeper => crate::MAX_KEEPER_BLOBS,
        BlobTier::Member => 8,
        BlobTier::Guest => 3,
    }
}

/// Choose where a blob comes from (spec §11 + mesh rule L1). `sources`: who has it, and how many downloads from them
/// already run. A LAN peer goes first, then the keeper. Everybody else who has it shares the work: the least busy one
/// is asked. A blob only one guest has waits `BLOB_MEMBER_WAIT` while `members_first`, so that a picture somebody just
/// pasted is not pulled out of them by all the others at once.
fn pick_blob_source<T: Copy>(members_first: bool, sources: &[(T, BlobTier, usize)], held_for: Option<Duration>) -> BlobPick<T> {
    let guests = sources.iter().filter(|(_, tier, _)| *tier == BlobTier::Guest).count();
    if guests == sources.len() && guests == 1 && !mesh::blob_source_ok(members_first, false, held_for) {
        return BlobPick::Hold;
    }
    sources
        .iter()
        .filter(|(_, tier, busy)| *busy < source_slots(*tier))
        .min_by_key(|(_, tier, busy)| match tier {
            BlobTier::Lan => (0, *busy, 0),
            BlobTier::Keeper => (1, *busy, 0),
            // Shares of their slots, in 24ths; a member wins a draw.
            tier => (2, *busy * 24 / source_slots(*tier), *tier as usize),
        })
        .map_or(BlobPick::Nothing, |(id, ..)| BlobPick::From(*id))
}

/// Several devices that want the same pictures from one another ask for them in different orders, so each soon has
/// something the others miss (as torrents do). The order is stable for one device.
fn spread_order(me: &EndpointId, hash: &str) -> [u8; 8] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(me.as_bytes()).update(hash.as_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&hasher.finalize().as_bytes()[..8]);
    out
}

/// The wait start of a blob after one pick: kept while held, cleared once it
/// starts or has no source at all (a source that shows up later waits afresh).
fn blob_hold<T>(held: Option<Instant>, pick: &BlobPick<T>, now: Instant) -> Option<Instant> {
    match pick {
        BlobPick::Hold => Some(held.unwrap_or(now)),
        BlobPick::From(_) | BlobPick::Nothing => None,
    }
}

/// Rule L2: version refreshes and refetches go to member devices only on a leaf.
/// Ticket peers of a board after a `join`. The core passes the board's complete member-device list (`dial_peers`)
/// whenever it passes any, so a non-empty list replaces the old set: a member demoted to guest stops being a ticket
/// peer (and with it a trusted list sender, a preferred blob source and exempt from the idle close). An empty list
/// is only a version refresh and keeps the set.
fn next_ticket_peers(current: &HashSet<EndpointId>, given: HashSet<EndpointId>) -> HashSet<EndpointId> {
    if given.is_empty() { current.clone() } else { given }
}

fn gets_version_refresh(members_first: bool, ticket: bool) -> bool {
    !members_first || ticket
}

#[derive(Debug, PartialEq, Eq)]
enum CatchUp {
    Nothing,
    /// send the current `Join { version }` to every confirmed peer
    SendVersion,
    /// a refetch was pending: ask every confirmed peer again
    AskAgain,
}

fn catch_up(was: bool, now: bool, version_empty: bool) -> CatchUp {
    match (was && !now, version_empty) {
        (false, _) => CatchUp::Nothing,
        (true, false) => CatchUp::SendVersion,
        (true, true) => CatchUp::AskAgain,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum IdleStep {
    Active,
    Waiting(Instant),
    Close,
}

/// Spec 6.5, per connection and tick.
fn idle_step(idle: bool, idle_since: Option<Instant>, now: Instant) -> IdleStep {
    if !idle {
        return IdleStep::Active;
    }
    let since = idle_since.unwrap_or(now);
    if now.saturating_duration_since(since) >= mesh::REVOKE_LINGER { IdleStep::Close } else { IdleStep::Waiting(since) }
}

/// Hub side for one confirmed peer and board: `(list to send, list to remember as
/// sent)`. A list goes out when it changed. A recipient that became a ticket
/// peer (a promoted guest) gets a withdrawal for the list it holds (spec 6.2).
fn next_list(
    advert: Option<Vec<PeerEntry>>,
    sent: Option<&Vec<PeerEntry>>,
    view: &mesh::Confirmed,
) -> (Option<Vec<PeerEntry>>, Option<Vec<PeerEntry>>) {
    match advert {
        Some(list) if sent == Some(&list) => (None, Some(list)),
        Some(list) => (Some(list.clone()), Some(list)),
        None if view.ticket && sent.is_some() => (Some(mesh::withdraw(&view.id)), None),
        None => (None, None),
    }
}

/// Leaf side (spec 6.2): a `Peers` list counts only from a confirmed ticket peer
/// of the board while mesh is on; anything else is dropped silently.
fn accepts_list(enabled: bool, confirmed: bool, ticket: bool) -> bool {
    enabled && confirmed && ticket
}

/// Rule L3 (crowd cursor rate) is part of the mesh: off with `MIREF_MESH=0`.
fn crowd_gap(policy: &mesh::Policy, peers: usize) -> Duration {
    if policy.enabled { lod::crowd_gap(peers) } else { Duration::ZERO }
}

struct Node {
    me: EndpointId,
    ep: Endpoint,
    ep_slot: Arc<EpSlot>,
    ep_gen: u64,
    relay_online: bool,
    /// the relay has been online at least once since start
    relay_ever_online: bool,
    /// set to end `run` after the current message
    stopping: bool,
    relay_disconnected_since: Option<Instant>,
    /// when the current endpoint was bound
    ep_bound_at: Instant,
    last_rebind: Option<Instant>,
    rebinding: bool,
    cfg: NodeConfig,
    /// Relay map of this one endpoint: every board's policy shares it (see `board_policy`).
    relays: RelayBook,
    /// FIFO queue of `insert_relay` / `remove_relay` updates for the current `ep_gen`.
    relay_ops: mpsc::UnboundedSender<RelayOp>,
    /// The endpoint has a relay status watcher (bound with a relay, or expanded to one).
    relay_watched: bool,
    /// Pkarr address lookup was added when an n0 board joined a LAN-only endpoint.
    n0_lookup: bool,
    /// The n0 relays are installed on the current endpoint.
    n0_ready: bool,
    events: Events,
    tx: mpsc::UnboundedSender<Msg>,
    #[cfg(not(target_arch = "wasm32"))]
    beacon: Option<watch::Sender<Beacon>>,
    boards: HashMap<String, Board>,
    allowed: HashMap<String, HashSet<String>>,
    haves: HashMap<String, HashSet<String>>,
    wants: HashMap<String, BTreeSet<String>>,
    priority: HashMap<String, Vec<String>>,
    /// Most recently prioritized board first (used by [`BlobPolicy::Visible`]).
    priority_order: Vec<String>,
    peers: HashMap<EndpointId, Peer>,
    known: HashMap<EndpointId, Known>,
    dialing: HashSet<EndpointId>,
    fetching: HashMap<(String, String), BlobFrom>,
    /// Earliest time to retry a source for a given blob hash after a failure.
    failed: HashMap<(BlobFrom, String), Instant>,
    /// Shared by every connection's blob server (`NodeConfig::max_serves`).
    serve_limit: Option<Arc<Semaphore>>,
    policy: mesh::Policy,
    /// lists received from ticket peers (this node is a leaf on those boards)
    mesh: mesh::Lists,
    /// mesh candidates and since when they wait for their turn
    mesh_waiting: HashMap<(String, EndpointId), Instant>,
    /// blobs that so far had only non-preferred sources (rule L1), since when
    blob_held: HashMap<(String, String), Instant>,
    keeper: KeeperClient,
    /// WebRTC upgrade state (inert unless the startup switch is on).
    rtc: rtc::Rtc,
}

enum RelayOp {
    Add { custom: Vec<iroh::RelayUrl>, n0: bool, add_lookup: bool },
    Remove { custom: Vec<iroh::RelayUrl>, n0: bool },
}

/// One ordered worker per endpoint generation so rapid `insert_relay` / `remove_relay` toggles
/// never reorder on the multi-threaded runtime and always report completion back to `Node`.
fn spawn_relay_worker(ep: Endpoint, ep_gen: u64, tx: mpsc::UnboundedSender<Msg>) -> mpsc::UnboundedSender<RelayOp> {
    let (op_tx, mut op_rx) = mpsc::unbounded_channel::<RelayOp>();
    rt::spawn(async move {
        while let Some(op) = op_rx.recv().await {
            match op {
                RelayOp::Add { custom, n0, add_lookup } => {
                    for url in &custom {
                        ep.insert_relay(url.clone(), Arc::new(iroh::RelayConfig::from(url.clone()))).await;
                        // A ticket may name the relay before its own net report finds it.
                        crate::warm_relay(&ep, url.clone());
                    }
                    if n0 {
                        if add_lookup {
                            add_n0_lookup(&ep);
                        }
                        for config in crate::configured_n0_relay_map().relays::<Vec<_>>() {
                            ep.insert_relay(config.url.clone(), config).await;
                        }
                    }
                    if tx.send(Msg::RelayAdded { ep_gen, custom, n0 }).is_err() {
                        break;
                    }
                }
                RelayOp::Remove { custom, n0 } => {
                    for url in &custom {
                        ep.remove_relay(url).await;
                    }
                    if n0 {
                        for config in crate::configured_n0_relay_map().relays::<Vec<_>>() {
                            ep.remove_relay(&config.url).await;
                        }
                    }
                    if tx.send(Msg::RelayRemoved { ep_gen, custom, n0 }).is_err() {
                        break;
                    }
                }
            }
        }
    });
    op_tx
}

fn spawn_endpoint_tasks(ep: Endpoint, slot: &Arc<EpSlot>, ep_gen: u64, tx: mpsc::UnboundedSender<Msg>, watch_relay: bool) {
    {
        let (ep, tx) = (ep.clone(), tx.clone());
        rt::spawn(async move {
            while let Some(incoming) = ep.accept().await {
                let tx = tx.clone();
                rt::spawn(async move {
                    let Ok(accepting) = incoming.accept() else {
                        return;
                    };
                    if let Ok(conn) = accepting.await {
                        let _ = tx.send(Msg::Conn { conn, outgoing: false, ep_gen });
                    }
                });
            }
        });
    }
    if watch_relay {
        spawn_relay_watch(ep, slot, ep_gen, tx);
    }
}

/// Watch the endpoint's home relay (also started when a LAN-only endpoint expands to a relay).
fn spawn_relay_watch(ep: Endpoint, slot: &Arc<EpSlot>, ep_gen: u64, tx: mpsc::UnboundedSender<Msg>) {
    #[cfg(not(target_arch = "wasm32"))]
    crate::wan::spawn(ep.clone(), slot.clone());
    #[cfg(target_arch = "wasm32")]
    let _ = slot;
    rt::spawn(async move {
        let mut stream = ep.home_relay_status().stream();
        let closed = ep.closed();
        tokio::pin!(closed);
        let mut last: Option<bool> = None;
        loop {
            tokio::select! {
                biased;
                _ = &mut closed => break,
                next = stream.next() => {
                    let Some(statuses) = next else { break };
                    let online = statuses.iter().any(|r| r.is_connected());
                    if last != Some(online) {
                        last = Some(online);
                        if tx.send(Msg::RelayStatus { ep_gen, online }).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });
}

/// Add the n0 address lookups to an endpoint that was bound with Minimal, so bare node ids resolve.
fn add_n0_lookup(ep: &Endpoint) {
    use iroh::address_lookup::{AddressLookupBuilder as _, PkarrPublisher, PkarrResolver};
    let Ok(services) = ep.address_lookup() else { return };
    if let Ok(service) = PkarrPublisher::n0_dns().into_address_lookup(ep) {
        services.add_boxed(Box::new(service));
    }
    if let Ok(service) = PkarrResolver::n0_dns().into_address_lookup(ep) {
        services.add_boxed(Box::new(service));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(service) = iroh::address_lookup::DnsAddressLookup::n0_dns().into_address_lookup(ep) {
        services.add_boxed(Box::new(service));
    }
}

pub(crate) async fn run(
    ep: Endpoint,
    ep_slot: Arc<EpSlot>,
    cfg: NodeConfig,
    events: Events,
    tx: mpsc::UnboundedSender<Msg>,
    mut rx: mpsc::UnboundedReceiver<Msg>,
    rtc_setup: Option<rtc::Setup>,
    #[cfg(not(target_arch = "wasm32"))] use_beacon: bool,
) {
    let _stopped = StopFlag(ep_slot.clone());
    #[cfg(not(target_arch = "wasm32"))]
    let beacon = if use_beacon {
        let (beacon_tx, beacon_rx) = watch::channel(Beacon::default());
        let (tx, events) = (tx.clone(), events.clone());
        rt::spawn(async move {
            if let Err(e) = beacon::run(beacon_rx, tx).await {
                events.send(SyncEvent::Error(format!("LAN discovery unavailable: {e}")));
            }
        });
        Some(beacon_tx)
    } else {
        None
    };
    let watch_relay = cfg.relay_url.is_some();
    let relay_online = watch_relay && ep.home_relay_status().get().iter().any(|r| r.is_connected());
    let relays = RelayBook::from_default(&cfg.default_relay);
    let relay_ops = spawn_relay_worker(ep.clone(), 0, tx.clone());
    spawn_endpoint_tasks(ep.clone(), &ep_slot, 0, tx.clone(), watch_relay);
    remember_home_relay(&ep, &ep_slot, |url| relays.allows_relay(url));
    #[cfg(not(target_arch = "wasm32"))]
    if watch_relay && !relay_online {
        let tx = tx.clone();
        rt::spawn(async move {
            rt::sleep(RELAY_START_WAIT).await;
            let _ = tx.send(Msg::RelayStartCheck);
        });
    }
    let mut node = Node {
        me: ep.id(),
        ep,
        ep_slot,
        ep_gen: 0,
        relay_online,
        relay_ever_online: relay_online,
        stopping: false,
        relay_disconnected_since: (watch_relay && !relay_online).then(Instant::now),
        ep_bound_at: Instant::now(),
        last_rebind: None,
        rebinding: false,
        relays,
        relay_ops,
        relay_watched: watch_relay,
        n0_lookup: matches!(cfg.default_relay, BoardRelay::N0),
        n0_ready: matches!(cfg.default_relay, BoardRelay::N0),
        cfg,
        events,
        tx,
        #[cfg(not(target_arch = "wasm32"))]
        beacon,
        boards: HashMap::new(),
        allowed: HashMap::new(),
        haves: HashMap::new(),
        wants: HashMap::new(),
        priority: HashMap::new(),
        priority_order: Vec::new(),
        peers: HashMap::new(),
        known: HashMap::new(),
        dialing: HashSet::new(),
        fetching: HashMap::new(),
        failed: HashMap::new(),
        serve_limit: None,
        policy: mesh::Policy::from_env(),
        mesh: mesh::Lists::default(),
        mesh_waiting: HashMap::new(),
        blob_held: HashMap::new(),
        keeper: KeeperClient::default(),
        rtc: rtc::Rtc::new(rtc_setup),
    };
    node.serve_limit = node.cfg.max_serves.map(|n| Arc::new(Semaphore::new(n)));
    let mut presence_tick = rt::interval(PRESENCE_EVERY);
    presence_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut slow_tick = rt::interval(Duration::from_secs(1));
    slow_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            m = rx.recv() => match m {
                Some(Msg::Shutdown) => {
                    node.ep.close().await;
                    return;
                }
                Some(m) => {
                    node.handle(m);
                    if node.stopping {
                        node.ep.close().await;
                        return;
                    }
                }
                None => return,
            },
            _ = presence_tick.tick() => node.flush_presence(),
            _ = slow_tick.tick() => node.maintain(),
        }
    }
}

impl Node {
    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Cmd(c) => self.command(c),
            Msg::Conn { conn, outgoing, ep_gen } => {
                if ep_gen != self.ep_gen {
                    conn.close(0u32.into(), b"stale");
                    return;
                }
                self.install(conn, outgoing);
            }
            Msg::DialFailed { id, ep_gen } => {
                if ep_gen != self.ep_gen {
                    return;
                }
                self.dialing.remove(&id);
                let k = self.known.entry(id).or_default();
                k.mesh_dial = false;
                k.record_dial_failure(Instant::now(), cfg!(target_arch = "wasm32"));
            }
            Msg::RelayStatus { ep_gen, online } => {
                if ep_gen != self.ep_gen {
                    return;
                }
                if online {
                    let came_back = !self.relay_online;
                    self.relay_online = true;
                    self.relay_ever_online = true;
                    let home_changed = remember_home_relay(&self.ep, &self.ep_slot, |url| self.relays.allows_relay(url));
                    self.relay_disconnected_since = None;
                    self.last_rebind = None;
                    if came_back || home_changed {
                        self.events.wake();
                    }
                    if came_back {
                        self.reset_dial_backoffs();
                        self.maintain_dials();
                        self.keeper.reset_backoff();
                        self.maintain_keeper();
                    }
                } else {
                    self.relay_online = false;
                    if !self.relays.is_minimal() {
                        self.relay_disconnected_since.get_or_insert_with(Instant::now);
                    }
                }
            }
            Msg::Rebound { ep_gen, bound_n0, bound_custom, result } => {
                self.rebinding = false;
                let Ok((new_ep, new_rtc)) = result else {
                    return;
                };
                if ep_gen != self.ep_gen || self.relay_online || !self.peers.is_empty() || self.keeper.is_connected() {
                    rt::spawn(async move {
                        new_ep.close().await;
                    });
                    return;
                }
                let old_ep = std::mem::replace(&mut self.ep, new_ep);
                // No peer is connected, so no channel is open: the new endpoint brings its own carrier.
                self.set_rtc(new_rtc);
                *self.ep_slot.ep.lock().expect("ep lock") = self.ep.clone();
                self.ep_gen = self.ep_gen.wrapping_add(1);
                self.relay_ops = spawn_relay_worker(self.ep.clone(), self.ep_gen, self.tx.clone());
                self.dialing.clear();
                self.mesh_waiting.clear();
                self.last_rebind = Some(Instant::now());
                self.ep_bound_at = Instant::now();
                self.reset_dial_backoffs();
                self.keeper.on_rebound(&self.events);
                rt::spawn(async move {
                    old_ep.close().await;
                });
                let plan = self.relay_plan();
                let watch_relay = !plan.is_empty() || bound_n0 || bound_custom.is_some();
                spawn_endpoint_tasks(self.ep.clone(), &self.ep_slot, self.ep_gen, self.tx.clone(), watch_relay);
                // Reset the installed relay set to what `new_ep` was bound with while preserving
                // verified custom relays so `maintain_relays()` immediately re-inserts and warms them.
                self.reset_relays_after_rebind(bound_n0, bound_custom.clone(), watch_relay);
                // Only warm relays in the active plan that are already on `new_ep`.
                if plan.n0
                    && bound_n0
                    && let Some(url) = self.ep_slot.n0_relay()
                {
                    crate::warm_relay(&self.ep, url);
                }
                if let Some(url) = bound_custom
                    && plan.custom.contains(&url)
                {
                    crate::warm_relay(&self.ep, url);
                }
                self.maintain_relays();
                self.publish_beacon();
                self.maintain_dials();
                self.maintain_keeper();
            }
            Msg::RelayAdded { ep_gen, custom, n0 } => {
                if ep_gen != self.ep_gen {
                    return;
                }
                let mut ready = n0 && self.relays.has_n0();
                self.n0_ready |= ready;
                {
                    let mut verified = self.ep_slot.verified.lock().expect("relay verified lock");
                    for url in custom {
                        if self.relays.has_custom(&url) {
                            verified.insert(url);
                            ready = true;
                        }
                    }
                }
                let home_changed = remember_home_relay(&self.ep, &self.ep_slot, |url| self.relays.allows_relay(url));
                if ready || home_changed {
                    self.events.wake();
                }
                if ready {
                    self.reset_dial_backoffs();
                    self.maintain_dials();
                    self.keeper.reset_backoff();
                    self.maintain_keeper();
                }
            }
            Msg::RelayRemoved { ep_gen, custom, n0 } => {
                if ep_gen != self.ep_gen {
                    return;
                }
                {
                    let mut verified = self.ep_slot.verified.lock().expect("relay verified lock");
                    for url in custom {
                        if !self.relays.has_custom(&url) {
                            verified.remove(&url);
                        }
                    }
                }
                if n0 && !self.relays.has_n0() {
                    *self.ep_slot.n0_relay.lock().expect("n0 relay lock") = None;
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Msg::RelayStartCheck => {
                // Same outcome as the old wait in `start`: the transport stops with the error, so
                // the app's Retry starts a new node that checks the relay again. Never stop a node
                // whose active boards no longer need any relay (e.g. only LAN-only tabs open).
                if !self.relay_ever_online && !self.relay_plan().is_empty() {
                    let relay = self.cfg.relay_url.as_deref().unwrap_or_default();
                    self.events.send(SyncEvent::Error(crate::relay_connect_error(relay)));
                    self.stopping = true;
                }
            }
            Msg::Rtc { id, event } => self.rtc_event(id, event),
            Msg::Frame { id, sid, ctrl } => {
                if self.peers.get(&id).is_some_and(|p| p.sid == sid) {
                    self.frame(id, ctrl);
                }
            }
            Msg::Datagram { id, sid, bytes } => {
                if self.peers.get(&id).is_some_and(|p| p.sid == sid) {
                    self.datagram(id, bytes);
                }
            }
            Msg::Closed { id, sid } => {
                if self.peers.get(&id).is_some_and(|p| p.sid == sid) {
                    self.drop_peer(id);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Msg::Beacon { addr, tags, from } => self.beacon_seen(addr, tags, from),
            Msg::Paths { id, sid, lan } => {
                if self.peers.get(&id).is_some_and(|p| p.sid == sid) {
                    self.set_lan(id, lan);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Msg::RelayProbed { url, result } => self.relay_probed(url, result),
            Msg::Fetched { board, hash, peer, result } => self.fetched(board, hash, peer, result),
            Msg::MayServe { id, board, hash, reply } => {
                // Stay gated on a joined, admitted peer of the board (no desktop per-board `set_serve`);
                // a LAN-only board is never served over a relay path.
                let ok = self.cfg.serve
                    && self.boards.contains_key(&board)
                    && self.peers.get(&id).is_some_and(|p| p.boards.contains(&board))
                    && self.board_path_ok(&id, &board)
                    && (!self.cfg.announced_only || self.haves.get(&board).is_some_and(|h| h.contains(&hash)));
                let _ = reply.send(ok);
            }
            Msg::Served { id, board, hash } => {
                // The peer's `Have` for this hash may have arrived first and already raised the event.
                let first = self
                    .peers
                    .get_mut(&id)
                    .is_none_or(|p| p.haves.entry(board.clone()).or_default().insert(hash.clone()));
                if first {
                    self.events.send(SyncEvent::BlobServed { board, hash, node: id.to_string() });
                }
            }
            Msg::KeeperConn { conn, ep_gen } => {
                if ep_gen != self.ep_gen {
                    conn.close(0u32.into(), b"stale");
                    return;
                }
                note_relay_proven(&mut self.relay_ever_online, conn.paths().iter().any(|p| p.is_relay()));
                if self.keeper.on_connected(conn, Instant::now(), &self.tx, &self.events) {
                    self.failed.retain(|(from, _), _| *from != BlobFrom::Keeper);
                    self.schedule();
                }
            }
            Msg::KeeperDialFailed { ep_gen } => {
                if ep_gen != self.ep_gen {
                    return;
                }
                let backoff = dial_backoff(self.keeper.failures_after_increment(), cfg!(target_arch = "wasm32"));
                self.keeper.on_dial_failed(Instant::now(), backoff);
            }
            Msg::KeeperFrameRaw { sid, bytes } => {
                self.keeper.on_frame(sid, bytes, &self.events);
            }
            Msg::KeeperClosed { sid } => {
                if self.keeper.active_sid() == Some(sid) {
                    let now = Instant::now();
                    self.keeper.on_closed(now, cfg!(target_arch = "wasm32"), &self.events);
                    self.maybe_rebind_relay(now);
                }
            }
            Msg::KeeperFetched { board, hash, plain_len, made_progress, result } => {
                self.keeper_fetched(board, hash, plain_len, made_progress, result);
            }
            Msg::KeeperUploaded { board, hash, result } => {
                self.keeper.uploading.remove(&(board.clone(), hash.clone()));
                match result {
                    Ok(ct_hash) => {
                        self.keeper.remove_pending_upload(&board, &hash);
                        self.events.send(SyncEvent::KeptBlob { board, hash, ok: true, ct_hash });
                    }
                    Err(e) if e.is::<keeper::Refused>() || e.is::<blobs::Corrupt>() || e.is::<blobs::Missing>() => {
                        if e.is::<blobs::Corrupt>() {
                            self.events.send(SyncEvent::Error(format!(
                                "local image {} failed verification before keeper upload",
                                &hash[..8]
                            )));
                        }
                        self.keeper.remove_pending_upload(&board, &hash);
                        self.events.send(SyncEvent::KeptBlob { board, hash, ok: false, ct_hash: [0u8; 32] });
                    }
                    Err(_) => {
                        self.keeper.defer_upload(board, hash, Instant::now() + RETRY_AFTER);
                    }
                }
                self.schedule();
            }
            Msg::Shutdown => {}
        }
    }

    // ------------------------------------------------------------ commands

    fn command(&mut self, c: Command) {
        match c {
            Command::Join { board, version, peers } => self.join(board, version, peers),
            Command::Leave(board) => self.leave(&board),
            Command::Allowed(board, ids) => self.set_allowed(board, ids),
            Command::Doc { board, bytes, to } => {
                for (id, p) in &self.peers {
                    if p.boards.contains(&board)
                        && self.board_path_ok(id, &board)
                        && to.as_ref().is_none_or(|t| *t == id.to_string())
                    {
                        p.send(Ctrl::Doc { board: board.clone(), bytes: bytes.clone() });
                    }
                }
            }
            Command::CommentsJoin { board, version } => {
                if let Some(b) = self.boards.get_mut(&board) {
                    b.comments_version = Some(version.clone());
                }
                let policy = self.board_policy(&board);
                for p in self.peers.values_mut() {
                    if p.boards.contains(&board)
                        && p.share2_cap
                        && board_policy::path_allows(&policy, p.lan)
                    {
                        p.sent_comments_join.insert(board.clone());
                        p.send(Ctrl::CommentsJoin { board: board.clone(), version: version.clone() });
                    }
                }
            }
            Command::CommentsDoc { board, bytes, to } => {
                if bytes.len() > wire::MAX_FRAME as usize {
                    return;
                }
                for (id, p) in &self.peers {
                    if p.share2_cap
                        && p.boards.contains(&board)
                        && self.board_path_ok(id, &board)
                        && to.as_ref().is_none_or(|n| n == &id.to_string())
                    {
                        p.send(Ctrl::CommentsDoc { board: board.clone(), bytes: bytes.clone() });
                    }
                }
            }
            Command::Presence(board, p) => {
                if let Some(b) = self.boards.get_mut(&board) {
                    b.presence = Some(p);
                    b.presence_dirty = true;
                }
            }
            Command::Have(board, hashes) => {
                // Remembered while serving is off too: announced when it is turned on.
                let set = self.haves.entry(board.clone()).or_default();
                let new: Vec<String> = hashes.into_iter().filter(|h| valid_hash(h) && set.insert(h.clone())).collect();
                if !new.is_empty() {
                    for hash in &new {
                        if let Some((id, _)) = self.peers.iter().find(|(_, p)| {
                            p.boards.contains(&board)
                                && p.haves.get(&board).is_some_and(|h| h.contains(hash))
                        }) {
                            self.events.send(SyncEvent::BlobServed {
                                board: board.clone(),
                                hash: hash.clone(),
                                node: id.to_string(),
                            });
                        }
                    }
                    self.announce(&board, new);
                }
            }
            Command::BoardRelay(board) => {
                let policy = self.board_policy(&board);
                if let Some(url) = policy.custom() {
                    self.relays.retry_now(url);
                }
                self.board_errors_remove(&board);
                if policy.is_lan_only() {
                    self.enforce_lan_only(&board);
                } else {
                    self.activate_board_peers(&board);
                    self.reset_board_dial_backoffs(&board);
                }
                self.maintain_relays();
                self.hello_all();
                self.maintain_dials();
            }
            Command::SetServe(on) => {
                let was = std::mem::replace(&mut self.cfg.serve, on);
                if on && !was {
                    for (board, hashes) in &self.haves {
                        if !hashes.is_empty() {
                            self.announce(board, hashes.iter().cloned().collect());
                        }
                    }
                }
            }
            Command::Access { board, node, bytes } => {
                let Some(id) = node.parse::<EndpointId>().ok().filter(|id| self.board_path_ok(id, &board)) else {
                    return;
                };
                if let Some(p) = self.peers.get(&id) {
                    p.send(Ctrl::Access { board, bytes });
                }
            }
            Command::Live { board, bytes, area } => {
                let Some(tag) = self.boards.get(&board).map(|b| u16::from_le_bytes([b.tag[0], b.tag[1]])) else { return };
                let Some(frame) = LiveFrame::parse(&bytes).filter(|frame| frame.board == tag) else { return };
                for (id, peer) in &self.peers {
                    if peer.boards.contains(&board)
                        && self.board_path_ok(id, &board)
                        && self.is_allowed(&board, id)
                        && lod::live_wanted(frame.kind, frame.seq, area, peer.views.get(&board).copied())
                        && peer.conn.max_datagram_size().is_some_and(|n| n >= bytes.len())
                    {
                        // Lost or refused frames are fine: a newer one follows.
                        let _ = peer.conn.send_datagram(bytes.clone().into());
                    }
                }
            }
            Command::Want(board, hashes) => {
                if !valid_board_id(&board) {
                    return;
                }
                let store = self.cfg.blobs.clone();
                let set = self.wants.entry(board.clone()).or_default();
                set.extend(hashes.into_iter().filter(|h| valid_hash(h) && !store.has(&board, h)));
                self.schedule();
            }
            Command::Prioritize(board, mut hashes) => {
                if self.has_board(&board) {
                    let store = &self.cfg.blobs;
                    hashes.retain(|h| valid_hash(h) && !store.has(&board, h));
                    hashes.truncate(MAX_PRIORITY_BLOBS);
                    self.priority_order.retain(|b| b != &board);
                    if hashes.is_empty() {
                        self.priority.remove(&board);
                    } else {
                        self.priority_order.insert(0, board.clone());
                        self.priority.insert(board, hashes);
                    }
                    self.schedule();
                }
            }
            Command::UpdateUser(user) => {
                self.cfg.user = user.clone();
                for board in self.boards.values_mut() {
                    if let Some(presence) = &mut board.presence {
                        presence.user = user.clone();
                        board.presence_dirty = true;
                    }
                }
                self.hello_all();
            }
            Command::Reconnect => {
                self.reset_dial_backoffs();
                self.keeper.nudge_dial();
                if !self.relay_plan().is_empty()
                    && !self.relay_online
                    && self.peers.is_empty()
                    && !self.keeper.is_connected()
                    && (!self.boards.is_empty() || self.keeper.wants_keeper())
                    && !self.rebinding
                    && endpoint_settled(
                        Instant::now(),
                        self.ep_bound_at,
                        self.last_rebind.is_some(),
                        cfg!(target_arch = "wasm32"),
                    )
                {
                    self.trigger_rebind();
                } else {
                    let ep = self.ep.clone();
                    rt::spawn(async move {
                        ep.network_change().await;
                    });
                    self.maintain_dials();
                    self.maintain_keeper();
                }
            }
            Command::KeeperSet(addr) => {
                let needs_dial = self.keeper.set_addr(addr, &self.events);
                self.maintain_relays();
                if needs_dial {
                    self.maintain_keeper();
                }
            }
            Command::KeeperAccount(addr) => {
                if self.keeper.set_account(addr, &self.events) {
                    self.maintain_keeper();
                }
            }
            Command::KeeperAccountSend(frame) => {
                self.keeper.send_account(frame);
            }
            Command::KeeperOpen { board, keep, proof, after } => {
                if !valid_board_id(&board) {
                    self.events.send(SyncEvent::Error(format!("invalid board id {board:?}")));
                    return;
                }
                self.keeper.open(board, keep, proof, after, &self.events);
                self.maintain_relays();
                self.maintain_keeper();
                self.schedule();
            }
            Command::KeeperClose(board) => {
                self.keeper.close(&board);
                self.maintain_relays();
                if !self.boards.contains_key(&board) {
                    self.wants.remove(&board);
                    self.priority.remove(&board);
                    self.priority_order.retain(|b| b != &board);
                    self.blob_held.retain(|(b, _), _| b != &board);
                }
            }
            Command::KeeperSend { board, frame } => {
                self.keeper.send(&board, frame);
            }
            Command::KeeperBlobs { board, blobs } => {
                self.keeper.set_blobs(&board, blobs);
                self.schedule();
            }
            Command::SendKeep { board, bytes } => {
                if bytes.len() > ref_keep::MAX_RECORD_BYTES {
                    return;
                }
                for (id, p) in &self.peers {
                    if can_send_keep(p.keep_cap, p.boards.contains(&board)) && self.board_path_ok(id, &board) {
                        p.send(Ctrl::Keep { board: board.clone(), bytes: bytes.clone() });
                    }
                }
            }
        }
    }

    fn has_board(&self, board: &str) -> bool {
        self.boards.contains_key(board) || self.keeper.has_board(board)
    }

    // ------------------------------------------------------------ per-board relay policy

    /// Relay setting of one board (see `board_policy`), read out of the map shared with the handle.
    fn board_policy(&self, board: &str) -> BoardRelay {
        self.ep_slot.policies.lock().expect("board policy lock").get(board)
    }

    /// LAN-only boards require a local-network path.
    fn board_path_ok(&self, id: &EndpointId, board: &str) -> bool {
        let lan = self.peers.get(id).is_some_and(|p| p.lan);
        board_policy::path_allows(&self.board_policy(board), lan)
    }

    fn peer_seen(&mut self, id: EndpointId, board: String) {
        let peer = self.peers.get_mut(&id).expect("peer");
        peer.seen_boards.insert(board.clone());
        let node = id.to_string();
        if !peer.boards.contains(&board) {
            // A signed access record may be needed to confirm the board in the first place.
            self.events.send(SyncEvent::PeerCaps { board: board.clone(), node: node.clone(), share2: peer.share2_cap });
        }
        self.events.send(SyncEvent::PeerSeen { board, node });
    }

    fn board_errors_remove(&self, board: &str) {
        self.ep_slot.board_errors.lock().expect("board error lock").remove(board);
    }

    /// Record a board-scoped transport error (drained by the broker) and wake the shell. Never a
    /// `SyncEvent::Error`: that one clears every board's sync session in the core.
    #[cfg(not(target_arch = "wasm32"))]
    fn set_board_error(&self, board: &str, message: &str) {
        self.ep_slot.board_errors.lock().expect("board error lock").insert(board.to_owned(), message.to_owned());
        self.events.wake();
    }

    /// Relays the endpoint must have while its joined boards are active. When no board is joined
    /// yet (or every board left), falls back to the node default so a LAN-only default shrinks back
    /// to minimal while a single-board/web internet default keeps its startup relay.
    fn relay_plan(&self) -> RelayPlan {
        let mut plan = if self.boards.is_empty() {
            RelayPlan::from_relay(&self.cfg.default_relay)
        } else {
            self.ep_slot.policies.lock().expect("board policy lock").relay_plan(self.boards.keys().map(String::as_str))
        };
        if self.keeper.wants_keeper()
            && let Some(url) = self.keeper.relay()
        {
            if board_policy::is_n0_relay(url) {
                plan.n0 = true;
            } else {
                plan.custom.insert(url.clone());
            }
        }
        plan
    }

    /// Peers confirmed on a LAN-only board over a LAN path: relays are never dropped under a
    /// live LAN session.
    fn lan_peers(&self) -> usize {
        let policies = self.ep_slot.policies.lock().expect("board policy lock");
        self.peers
            .values()
            .filter(|p| p.lan && p.boards.iter().any(|board| policies.is_lan_only(board)))
            .count()
    }

    /// Keep the endpoint's relay map in step with the joined boards: preflight a new custom relay
    /// off-side, add it (and the n0 set) once verified, and drop relays no board needs any more -
    /// but only when no LAN peer is connected.
    fn maintain_relays(&mut self) {
        let now = Instant::now();
        let plan = self.relay_plan();
        if plan.is_empty() && self.relays.is_minimal() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        for url in self.relays.probes(&plan, now) {
            self.relays.start_probe(&url);
            let (tx, probe) = (self.tx.clone(), url.clone());
            rt::spawn(async move {
                let result = crate::preflight_relay(&probe, RELAY_PREFLIGHT_WAIT).await;
                let _ = tx.send(Msg::RelayProbed { url: probe, result });
            });
        }
        #[cfg(target_arch = "wasm32")]
        for url in self.relays.probes(&plan, now) {
            // Browsers install custom relays directly, without the native preflight endpoint.
            self.relays.probed(&url, true, now);
        }
        let added = self.relays.additions(&plan);
        if !added.is_empty() {
            let was_minimal = self.relays.is_minimal();
            self.relays.mark_added(&added);
            self.apply_relay_additions(&added, was_minimal);
        }
        let removed = self.relays.removals(&plan);
        if !removed.is_empty() && board_policy::may_shrink(self.lan_peers()) {
            self.relays.mark_removed(&removed);
            self.apply_relay_removals(&removed);
        }
        if remember_home_relay(&self.ep, &self.ep_slot, |url| self.relays.allows_relay(url)) {
            self.events.wake();
        }
    }

    /// Put verified custom relays on the endpoint (and warm each, so tickets naming it work at
    /// once), or the n0 set, and start watching the relay status of a LAN-only endpoint.
    fn apply_relay_additions(&mut self, added: &RelayPlan, was_minimal: bool) {
        if !self.relay_watched {
            spawn_relay_watch(self.ep.clone(), &self.ep_slot, self.ep_gen, self.tx.clone());
            self.relay_watched = true;
        }
        if was_minimal && !self.relay_online {
            self.relay_disconnected_since = Some(Instant::now());
        }
        let custom: Vec<iroh::RelayUrl> = added.custom.iter().cloned().collect();
        let add_lookup = added.n0 && !self.n0_lookup;
        self.n0_lookup |= added.n0;
        let _ = self.relay_ops.send(RelayOp::Add { custom, n0: added.n0, add_lookup });
    }

    fn apply_relay_removals(&mut self, removed: &RelayPlan) {
        let custom: Vec<iroh::RelayUrl> = removed.custom.iter().cloned().collect();
        {
            let mut verified = self.ep_slot.verified.lock().expect("relay verified lock");
            for url in &custom {
                verified.remove(url);
            }
        }
        if removed.n0 {
            self.n0_ready = false;
            *self.ep_slot.n0_relay.lock().expect("n0 relay lock") = None;
        }
        let fallback_n0 = (!removed.n0).then(|| self.ep_slot.n0_relay()).flatten();
        {
            let mut relay = self.ep_slot.relay.lock().expect("relay lock");
            let drop_home = relay.as_ref().is_some_and(|url| {
                removed.custom.contains(url) || (removed.n0 && board_policy::is_n0_relay(url))
            });
            if drop_home {
                *relay = fallback_n0;
            }
        }
        if self.relays.is_minimal() {
            self.relay_disconnected_since = None;
        }
        let _ = self.relay_ops.send(RelayOp::Remove { custom, n0: removed.n0 });
    }

    /// A rebind swapped the endpoint for one bound with `(bound_n0, bound_custom)`: keep verified
    /// custom relays so `maintain_relays()` re-inserts and warms active ones without re-probing.
    fn reset_relays_after_rebind(&mut self, bound_n0: bool, bound_custom: Option<iroh::RelayUrl>, watch_relay: bool) {
        self.relays.reset_endpoint(bound_n0, bound_custom.clone());
        *self.ep_slot.verified.lock().expect("relay verified lock") = bound_custom.into_iter().collect();
        self.n0_lookup = bound_n0;
        self.n0_ready = bound_n0;
        self.relay_watched = watch_relay;
    }

    /// One off-side preflight finished: a verified relay joins the endpoint on the next pass; a
    /// failure only fails the boards configured with that relay.
    #[cfg(not(target_arch = "wasm32"))]
    fn relay_probed(&mut self, url: iroh::RelayUrl, result: anyhow::Result<()>) {
        let now = Instant::now();
        match result {
            Ok(()) => {
                self.relays.probed(&url, true, now);
                let boards: Vec<String> = self
                    .ep_slot
                    .policies
                    .lock()
                    .expect("board policy lock")
                    .boards_with_relay(self.boards.keys().map(String::as_str), &url)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                for board in boards {
                    self.board_errors_remove(&board);
                }
                self.maintain_relays();
            }
            Err(error) => {
                self.relays.probed(&url, false, now);
                let message = error.to_string();
                let boards: Vec<String> = self
                    .ep_slot
                    .policies
                    .lock()
                    .expect("board policy lock")
                    .boards_with_relay(self.boards.keys().map(String::as_str), &url)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                for board in boards {
                    self.set_board_error(&board, &message);
                }
            }
        }
    }

    /// Clear per-board peer state after the board or connection becomes ineligible.
    fn evict_board_peer(&mut self, id: EndpointId, board: &str) {
        let Some(peer) = self.peers.get_mut(&id) else { return };
        let was_confirmed = peer.boards.remove(board);
        let was_seen = peer.seen_boards.remove(board);
        peer.sent_join.remove(board);
        peer.sent_comments_join.remove(board);
        peer.haves.remove(board);
        peer.views.remove(board);
        peer.presence_sent.remove(board);
        peer.mesh.forget(board);
        self.mesh.drop_advertiser(Some(board), id.as_bytes());
        if was_confirmed || was_seen {
            self.events.send(SyncEvent::PeerDown { board: board.to_owned(), node: id.to_string() });
        }
    }

    /// A board that just moved to LAN-only stops exchanging over non-LAN connections.
    fn enforce_lan_only(&mut self, board: &str) {
        if !self.board_policy(board).is_lan_only() {
            return;
        }
        let relayed: Vec<EndpointId> = self
            .peers
            .iter()
            .filter(|(_, p)| !p.lan && (p.boards.contains(board) || p.sent_join.contains(board) || p.seen_boards.contains(board)))
            .map(|(id, _)| *id)
            .collect();
        for id in relayed {
            self.evict_board_peer(id, board);
        }
        self.update_members_first();
    }

    /// A board moved from LAN-only to an internet relay: already-connected relay peers holding its
    /// tag are now path-eligible, so emit `PeerSeen` and retry `Join`.
    fn activate_board_peers(&mut self, board: &str) {
        let Some(tag) = self.boards.get(board).map(|b| b.tag) else { return };
        let mut eligible: Vec<(EndpointId, bool)> = Vec::new();
        for (id, peer) in &mut self.peers {
            if peer.boards.contains(board) {
                continue;
            }
            peer.sent_join.remove(board);
            if peer.tags.contains(&tag) {
                eligible.push((*id, !peer.lan));
            }
        }
        for (id, was_gated) in eligible {
            if was_gated {
                self.peer_seen(id, board.to_owned());
            }
            self.send_joins(id);
        }
    }

    fn reset_board_dial_backoffs(&mut self, board: &str) {
        let Some(b) = self.boards.get(board) else { return };
        for id in &b.ticket_peers {
            if let Some(k) = self.known.get_mut(id) {
                k.failures = 0;
                k.next_dial = None;
            }
        }
    }

    /// The 1 s tick also checks the selected path in case a path update was missed.
    fn refresh_paths(&mut self) {
        let changes: Vec<_> = self.peers.iter().filter_map(|(id, p)| {
            let lan = paths_use_lan(&p.conn.paths());
            (p.lan != lan).then_some((*id, lan))
        }).collect();
        for (id, lan) in changes {
            self.set_lan(id, lan);
        }
        for (id, p) in &mut self.peers {
            p.path_sent.retain(|board, _| p.boards.contains(board));
            let Some(path) = selected_path(&p.conn.paths()) else { continue };
            for board in &p.boards {
                if p.path_sent.get(board) != Some(&path) {
                    p.path_sent.insert(board.clone(), path);
                    self.events.send(SyncEvent::PeerPath { board: board.clone(), node: id.to_string(), path });
                }
            }
        }
    }

    /// LAN-only boards follow the selected path.
    fn set_lan(&mut self, id: EndpointId, lan: bool) {
        let Some(peer) = self.peers.get_mut(&id) else { return };
        if peer.lan == lan {
            return;
        }
        peer.lan = lan;
        let hello = self.hello(lan);
        self.peers[&id].send(hello);
        if lan {
            // Retry boards an older peer may already have advertised before the LAN path.
            let boards: Vec<(String, Tag)> = self.boards.iter().map(|(name, b)| (name.clone(), b.tag)).collect();
            let mut seen = Vec::new();
            for (board, tag) in boards {
                if !self.board_policy(&board).is_lan_only() || self.confirmed(&id, &board) {
                    continue;
                }
                if let Some(peer) = self.peers.get_mut(&id) {
                    peer.sent_join.remove(&board);
                    if peer.tags.contains(&tag) {
                        seen.push(board);
                    }
                }
            }
            for board in seen {
                self.peer_seen(id, board);
            }
            self.send_joins(id);
            self.maintain_dials();
        } else {
            let boards: Vec<String> = self
                .peers
                .get(&id)
                .map(|p| {
                    p.boards
                        .iter()
                        .chain(p.sent_join.iter())
                        .chain(p.seen_boards.iter())
                        .filter(|board| self.board_policy(board).is_lan_only())
                        .cloned()
                        .collect::<HashSet<_>>()
                        .into_iter()
                        .collect()
                })
                .unwrap_or_default();
            for board in boards {
                self.evict_board_peer(id, &board);
            }
            self.update_members_first();
        }
        self.maintain_relays();
    }

    fn maintain_keeper(&mut self) {
        let now = Instant::now();
        self.keeper.check_healthy(now);
        if self.keeper.relay().is_some_and(|url| {
            !(self.n0_ready && board_policy::is_n0_relay(url)) && !self.custom_relay_ready(url)
        }) {
            return;
        }
        self.keeper.maybe_dial(&self.ep, self.ep_gen, &self.tx, now, DIAL_TIMEOUT, self.relay_online);
    }

    fn reset_dial_backoffs(&mut self) {
        for k in self.known.values_mut() {
            k.failures = 0;
            k.next_dial = None;
        }
    }

    fn trigger_rebind(&mut self) {
        let plan = self.relay_plan();
        if plan.is_empty() || self.rebinding {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let (bind_relay, bound_n0, bound_custom): (Option<String>, bool, Option<iroh::RelayUrl>) =
            if plan.n0 { (Some("n0".into()), true, None) } else { (None, false, None) };
        #[cfg(target_arch = "wasm32")]
        let (bind_relay, bound_n0, bound_custom) = if plan.n0 && self.cfg.default_relay == BoardRelay::N0 {
            (Some("n0".into()), true, None)
        } else {
            let custom = plan
                .custom
                .iter()
                .next()
                .cloned()
                .or_else(|| self.cfg.default_relay.custom().cloned());
            match custom {
                Some(url) => (Some(url.to_string()), false, Some(url)),
                None if plan.n0 => (Some("n0".into()), true, None),
                None => return,
            }
        };
        self.rebinding = true;
        let ep_gen = self.ep_gen;
        let key = self.ep.secret_key().clone();
        let tx = self.tx.clone();
        rt::spawn(async move {
            let result = crate::bind_endpoint_rtc(bind_relay.as_deref(), key).await;
            let _ = tx.send(Msg::Rebound { ep_gen, bound_n0, bound_custom, result });
        });
    }

    fn join(&mut self, board: String, version: Vec<u8>, peers: Vec<String>) {
        if !valid_board_id(&board) {
            self.events.send(SyncEvent::Error(format!("invalid board id {board:?}")));
            return;
        }
        let already = self.boards.contains_key(&board);
        let tag = board_tag(&board);
        let b = self.boards.entry(board.clone()).or_insert_with(|| Board {
            tag,
            version: vec![],
            comments_version: None,
            presence: None,
            presence_dirty: false,
            ticket_peers: HashSet::new(),
            members_first: false,
        });
        let prev_version = std::mem::replace(&mut b.version, version);
        let mut added_peers = false;
        let mut given = HashSet::new();
        for p in peers {
            match decode_peer(&p) {
                Some(addr) if addr.id != self.me => {
                    added_peers = true;
                    given.insert(addr.id);
                    let k = self.known.entry(addr.id).or_default();
                    k.next_dial = None;
                    if !addr.is_empty() || k.addr.is_none() {
                        k.addr = Some(addr);
                    }
                }
                Some(_) => {}
                None => self.events.send(SyncEvent::Error(format!("bad peer ticket {p:?}"))),
            }
        }
        b.ticket_peers = next_ticket_peers(&b.ticket_peers, given);
        let plan = plan_join(already, &prev_version, &b.version, added_peers);
        // Mesh rule 3 (spec 6.2) just became true: dial candidates now, not on the next tick.
        let version_arrived = prev_version.is_empty() && !b.version.is_empty();
        let members_first = self.members_first_now(&board);
        if plan.notify_confirmed {
            // Confirm our updated version to peers already confirmed on this board
            // (only to member devices while rule L2 applies).
            let v = self.boards[&board].version.clone();
            let ticket = &self.boards[&board].ticket_peers;
            let lan_only = self.board_policy(&board).is_lan_only();
            for (id, p) in &self.peers {
                if p.boards.contains(&board)
                    && (!lan_only || p.lan)
                    && gets_version_refresh(members_first, ticket.contains(id))
                {
                    p.send(Ctrl::Join { board: board.clone(), version: v.clone() });
                }
            }
            if version_arrived {
                self.maintain_dials();
            }
            if plan.fast_return {
                let ids: Vec<EndpointId> = self.peers.keys().copied().collect();
                for id in ids {
                    self.send_joins(id);
                }
                return;
            }
        }
        if plan.refetch {
            // Re-joining with an empty version requests a fresh snapshot from connected peers
            // (e.g. after discarding local state on a writer -> viewer demotion).
            let ticket = &self.boards[&board].ticket_peers;
            let lan_only = self.board_policy(&board).is_lan_only();
            for (id, p) in self.peers.iter_mut() {
                if gets_version_refresh(members_first, ticket.contains(id)) && (!lan_only || p.lan) {
                    p.sent_join.remove(&board);
                }
            }
        }
        self.publish_beacon();
        // A reopened link can reuse a connection whose Hello already advertised this board.
        if !already || added_peers {
            let lan_only = self.board_policy(&board).is_lan_only();
            let seen: Vec<_> = self.peers.iter()
                .filter(|(_, p)| (!lan_only || p.lan) && p.tags.contains(&tag) && !p.boards.contains(&board))
                .map(|(id, _)| *id)
                .collect();
            for id in seen {
                self.peer_seen(id, board.clone());
            }
        }
        self.hello_all();
        self.maintain_relays();
        self.maintain_dials();
    }

    fn leave(&mut self, board: &str) {
        if self.boards.remove(board).is_none() {
            return;
        }
        if !self.keeper.has_board(board) {
            self.wants.remove(board);
            self.priority.remove(board);
            self.priority_order.retain(|b| b != board);
            self.blob_held.retain(|(b, _), _| b != board);
        }
        self.mesh.drop_board(board);
        self.mesh_waiting.retain(|(b, _), _| b != board);
        for (id, p) in self.peers.iter_mut() {
            p.sent_join.remove(board);
            p.sent_comments_join.remove(board);
            p.seen_boards.remove(board);
            p.mesh.forget(board);
            if p.boards.remove(board) {
                p.send(Ctrl::Leave { board: board.into() });
                self.events.send(SyncEvent::PeerDown { board: board.into(), node: id.to_string() });
            }
        }
        self.publish_beacon();
        self.hello_all();
        self.maintain_relays();
        let ids: Vec<EndpointId> = self.peers.keys().copied().collect();
        for id in ids {
            self.rtc_recheck(id);
        }
    }

    fn set_allowed(&mut self, board: String, ids: Option<Vec<String>>) {
        match ids {
            None => {
                self.allowed.remove(&board);
                // Everyone is admitted now: a peer whose earlier `Join` was refused must be asked again.
                for peer in self.peers.values_mut() {
                    if !peer.boards.contains(&board) {
                        peer.sent_join.remove(&board);
                    }
                }
            }
            Some(ids) => {
                let set: HashSet<String> = ids.into_iter().collect();
                for (id, p) in self.peers.iter_mut() {
                    if !set.contains(&id.to_string()) && p.boards.remove(&board) {
                        p.sent_join.remove(&board);
                        p.sent_comments_join.remove(&board);
                        p.mesh.forget(&board);
                        self.mesh.drop_advertiser(Some(&board), id.as_bytes());
                        p.send(Ctrl::Leave { board: board.clone() });
                        self.events.send(SyncEvent::PeerDown { board: board.clone(), node: id.to_string() });
                    }
                }
                // Peers admitted now may have announced the board earlier: start over with them.
                for (id, p) in self.peers.iter_mut() {
                    if set.contains(&id.to_string()) && !p.boards.contains(&board) {
                        p.sent_join.remove(&board);
                    }
                }
                if let Some(b) = self.boards.get_mut(&board) {
                    // Lists come only from ticket peers: drop those of the ones that stop being one.
                    let mesh = &mut self.mesh;
                    b.ticket_peers.retain(|id| {
                        let keep = set.contains(&id.to_string());
                        if !keep {
                            mesh.drop_advertiser(Some(&board), id.as_bytes());
                        }
                        keep
                    });
                }
                self.allowed.insert(board, set);
            }
        }
        // Retry the handshake on every connection: an admitted peer's earlier `Join` was refused.
        let ids: Vec<EndpointId> = self.peers.keys().copied().collect();
        for id in ids {
            self.send_joins(id);
            self.rtc_recheck(id);
        }
        // Stored lists are filtered at dial time: a newly allowed id may be a candidate now.
        self.maintain_dials();
    }

    fn is_allowed(&self, board: &str, id: &EndpointId) -> bool {
        self.allowed.get(board).is_none_or(|s| s.contains(&id.to_string()))
    }

    fn announce(&self, board: &str, hashes: Vec<String>) {
        if !self.cfg.serve {
            return;
        }
        let lan_only = self.board_policy(board).is_lan_only();
        for p in self.peers.values().filter(|p| p.boards.contains(board) && (!lan_only || p.lan)) {
            p.send(Ctrl::Have { board: board.into(), hashes: hashes.clone() });
        }
    }

    fn hello(&self, lan: bool) -> Ctrl {
        let policies = self.ep_slot.policies.lock().expect("board policy lock");
        let boards = self.boards.iter().filter(|(name, _)| lan || !policies.is_lan_only(name)).map(|(_, b)| b.tag);
        let mut tags = hello_tags(boards, &self.policy);
        tags.extend(self.rtc_tag(lan));
        Ctrl::Hello { user: self.cfg.user.clone(), tags }
    }

    fn hello_all(&mut self) {
        let ids: Vec<EndpointId> = self.peers.keys().copied().collect();
        for id in ids {
            if let Some(p) = self.peers.get(&id) {
                p.send(self.hello(p.lan));
            }
            self.send_joins(id);
        }
    }

    /// Send `Join` for every board we share with this peer (by tag) and have not announced yet.
    fn send_joins(&mut self, id: EndpointId) {
        let Some(p) = self.peers.get(&id) else { return };
        let mut to_send = vec![];
        for (name, b) in &self.boards {
            // Keep LAN-only joins on LAN paths.
            if !board_policy::path_allows(&self.board_policy(name), p.lan) {
                continue;
            }
            if p.tags.contains(&b.tag) && !p.sent_join.contains(name) && self.is_allowed(name, &id) {
                to_send.push((name.clone(), b.version.clone()));
            }
        }
        let p = self.peers.get_mut(&id).expect("peer");
        for (board, version) in to_send {
            p.sent_join.insert(board.clone());
            p.send(Ctrl::Join { board, version });
        }
    }

    // ------------------------------------------------------------ connections

    fn install(&mut self, conn: Connection, outgoing: bool) {
        let id = conn.remote_id();
        let mut mesh_dial = false;
        if outgoing {
            self.dialing.remove(&id);
            mesh_dial = self.known.get_mut(&id).is_some_and(|k| std::mem::take(&mut k.mesh_dial));
        }
        if id == self.me {
            conn.close(0u32.into(), b"self");
            return;
        }
        // `warm_relay` lets peers reach this node over the relay before `net_report` finishes
        // (~3.2 s without QAD): a connection over a relay path already proves the relay works, so
        // `Msg::RelayStartCheck` must not shut the node down if an outage starts before `net_report`.
        note_relay_proven(&mut self.relay_ever_online, conn.paths().iter().any(|p| p.is_relay()));
        if let Some(old) = self.peers.get(&id) {
            // the connection dialled by the smaller id wins on both sides
            let preferred = self.me < id;
            let old_alive = old.conn.close_reason().is_none();
            if old_alive && old.outgoing == preferred && outgoing != preferred {
                conn.close(0u32.into(), b"duplicate");
                return;
            }
            let old = self.peers.remove(&id).expect("peer");
            old.conn.close(0u32.into(), b"duplicate");
            self.rtc_base_down(id, old.sid);
            // The new connection starts unconfirmed: its lists come again after it is.
            self.mesh.drop_advertiser(None, id.as_bytes());
            for board in old.boards.union(&old.seen_boards) {
                self.events.send(SyncEvent::PeerDown { board: board.clone(), node: id.to_string() });
            }
        }
        let k = self.known.entry(id).or_default();
        // A mesh dial counts as a success only once confirmed (see `close_idle`).
        if !mesh_dial {
            k.failures = 0;
        }
        k.next_dial = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            k.waiting_since = None;
        }
        self.mesh_waiting.retain(|(_, w), _| *w != id);

        let sid = conn.stable_id();
        let (out, out_rx) = mpsc::unbounded_channel();
        spawn_conn_tasks(conn.clone(), sid, out_rx, self.tx.clone(), self.cfg.blobs.clone(), self.serve_limit.clone());
        let lan = paths_use_lan(&conn.paths());
        let peer = Peer {
            conn,
            sid,
            outgoing,
            out,
            user: None,
            tags: HashSet::new(),
            seen_boards: HashSet::new(),
            sent_join: HashSet::new(),
            sent_comments_join: HashSet::new(),
            boards: HashSet::new(),
            haves: HashMap::new(),
            views: HashMap::new(),
            presence_sent: HashMap::new(),
            mesh: PeerMesh { mesh_opened: mesh_dial.then(Instant::now), ..PeerMesh::default() },
            keep_cap: false,
            share2_cap: false,
            live_cap: false,
            lan,
            path_sent: HashMap::new(),
        };
        peer.send(self.hello(lan));
        self.peers.insert(id, peer);
        self.rtc_base_up(id);
    }

    fn drop_peer(&mut self, id: EndpointId) {
        let Some(p) = self.peers.remove(&id) else {
            return;
        };
        p.conn.close(0u32.into(), b"bye");
        self.rtc_base_down(id, p.sid);
        for board in p.boards.union(&p.seen_boards) {
            self.events.send(SyncEvent::PeerDown { board: board.clone(), node: id.to_string() });
        }
        // try again soon (it may come back on a new address)
        let k = self.known.entry(id).or_default();
        k.next_dial = Some(Instant::now() + Duration::from_secs(1));
        self.mesh.drop_advertiser(None, id.as_bytes());
        self.mesh_waiting.retain(|(_, w), _| *w != id);
        self.update_members_first();
        self.maintain_relays();
        self.maybe_rebind_relay(Instant::now());
    }

    fn maybe_rebind_relay(&mut self, now: Instant) {
        if !self.relay_plan().is_empty()
            && !self.relay_online
            && self.peers.is_empty()
            && !self.keeper.is_connected()
            && (!self.boards.is_empty() || self.keeper.wants_keeper())
            && !self.rebinding
            && let Some(since) = self.relay_disconnected_since
            && rebind_due(now, since, self.last_rebind, self.ep_bound_at, cfg!(target_arch = "wasm32"))
        {
            self.trigger_rebind();
        }
    }

    fn dial(&mut self, addr: EndpointAddr) {
        let id = addr.id;
        if !self.dialing.insert(id) {
            return;
        }
        let ep_gen = self.ep_gen;
        let (ep, tx) = (self.ep.clone(), self.tx.clone());
        rt::spawn(async move {
            match rt::timeout(DIAL_TIMEOUT, ep.connect(addr, crate::ALPN)).await {
                Ok(Ok(conn)) => {
                    let _ = tx.send(Msg::Conn { conn, outgoing: true, ep_gen });
                }
                _ => {
                    let _ = tx.send(Msg::DialFailed { id, ep_gen });
                }
            }
        });
    }

    fn custom_relay_ready(&self, url: &iroh::RelayUrl) -> bool {
        self.ep_slot.verified.lock().expect("relay verified lock").contains(url)
    }

    fn dial_addr(&self, policy: &BoardRelay, addr: &EndpointAddr) -> Option<EndpointAddr> {
        if *policy == BoardRelay::N0 && !self.n0_ready {
            return None;
        }
        board_policy::dial_addr(policy, addr, |url| self.custom_relay_ready(url))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn beacon_seen(&mut self, mut addr: EndpointAddr, tags: Vec<Tag>, from: SocketAddr) {
        if addr.id == self.me {
            return;
        }
        // the sender's LAN address with each of its advertised ports
        let ports: Vec<u16> = addr.ip_addrs().filter(|a| a.is_ipv4() == from.is_ipv4()).map(|a| a.port()).collect();
        for port in ports {
            addr.addrs.insert(TransportAddr::Ip(SocketAddr::new(from.ip(), port)));
        }
        let now = Instant::now();
        let connected = self.peers.contains_key(&addr.id);
        let k = self.known.entry(addr.id).or_default();
        // Preserve any relay addresses previously learned (e.g. from a ticket): `dial_addr`
        // strips them for LAN-only boards, while internet boards still need them after leaving LAN.
        if let Some(prev) = &k.addr {
            for relay in prev.relay_urls() {
                addr.addrs.insert(TransportAddr::Relay(relay.clone()));
            }
        }
        k.addr = Some(addr);
        k.beacon_tags = tags.into_iter().collect();
        k.beacon_seen = Some(now);
        if !connected && k.waiting_since.is_none() {
            k.waiting_since = Some(now);
        }
        self.maintain_dials();
    }

    /// Dial every known peer we should be connected to and are not.
    fn maintain_dials(&mut self) {
        // On web, all traffic goes through the relay; dialing while it is down only stalls `dialing`
        // until `DIAL_TIMEOUT` and inflates backoff. `Msg::RelayStatus(true)` dials immediately on recovery.
        #[cfg(target_arch = "wasm32")]
        if !self.relay_online {
            return;
        }
        let now = Instant::now();
        #[cfg(not(target_arch = "wasm32"))]
        let ours: HashSet<Tag> = self.boards.values().map(|b| b.tag).collect();
        let mut to_dial = vec![];
        for (id, k) in &self.known {
            if self.peers.contains_key(id) || self.dialing.contains(id) || !k.dial_ready(now) {
                continue;
            }
            // The board a peer is a ticket for decides its address: a LAN-only board never dials a
            // relay URL or a bare id, while a shared peer of an internet board may.
            let ticket_policy = self.ticket_policy(id);
            #[cfg(not(target_arch = "wasm32"))]
            let beacon_dial = {
                let on_beacon = k.beacon_seen.is_some_and(|t| now.saturating_duration_since(t) < BEACON_TTL)
                    && !k.beacon_tags.is_disjoint(&ours);
                let my_turn = self.me < *id || k.waiting_since.is_some_and(|t| now.saturating_duration_since(t) > DIAL_GRACE);
                on_beacon && my_turn
            };
            #[cfg(target_arch = "wasm32")]
            let beacon_dial = false;
            if ticket_policy.is_none() && !beacon_dial {
                continue;
            }
            // A beacon peer is on the LAN: direct addresses only.
            let policy = ticket_policy.unwrap_or(BoardRelay::LanOnly);
            let Some(addr) = k.addr.as_ref().and_then(|a| self.dial_addr(&policy, a)) else {
                continue;
            };
            to_dial.push(addr);
        }
        for addr in to_dial {
            if let Some(k) = self.known.get_mut(&addr.id) {
                k.mesh_dial = false;
            }
            self.dial(addr);
        }
        self.mesh_dials(now);
    }

    /// Policy of the boards that name `id` as a ticket peer: an internet board wins over LAN-only
    /// ones because the same connection carries all of them.
    fn ticket_policy(&self, id: &EndpointId) -> Option<BoardRelay> {
        let mut lan = None;
        for (name, b) in &self.boards {
            if !b.ticket_peers.contains(id) {
                continue;
            }
            let policy = self.board_policy(name);
            if !policy.is_lan_only() {
                return Some(policy);
            }
            lan = Some(policy);
        }
        lan
    }

    /// Dial the mesh candidates of every joined board (spec 6.2). Ticket and beacon
    /// dials are done before this and are not affected. A LAN-only board never mesh-dials: a bare
    /// node id would leave the LAN, so its guests meet on the beacon instead.
    fn mesh_dials(&mut self, now: Instant) {
        let mut waiting_all = std::mem::take(&mut self.mesh_waiting);
        let me = *self.me.as_bytes();
        let ticket_ids: HashSet<mesh::Id> = self.boards.values().flat_map(|b| b.ticket_peers.iter()).map(|id| *id.as_bytes()).collect();
        let connected: HashSet<mesh::Id> = self.peers.keys().map(|id| *id.as_bytes()).collect();
        let names: Vec<String> = self.boards.keys().cloned().collect();
        for name in names {
            let policy = self.board_policy(&name);
            if policy.is_lan_only() {
                continue;
            }
            let listed = self.mesh.listed(&name, &me);
            if listed.is_empty() {
                continue;
            }
            let b = &self.boards[&name];
            let mut waiting: HashMap<mesh::Id, Instant> = HashMap::new();
            waiting_all.retain(|(board, id), t| {
                if *board == name {
                    waiting.insert(*id.as_bytes(), *t);
                    false
                } else {
                    true
                }
            });
            let confirmed: HashSet<mesh::Id> = self
                .peers
                .iter()
                .filter(|(id, p)| p.boards.contains(&name) && !b.ticket_peers.contains(*id))
                .map(|(id, _)| *id.as_bytes())
                .collect();
            let dialing: HashSet<mesh::Id> = self.dialing.iter().map(|id| *id.as_bytes()).collect();
            let gate = MeshGate {
                me,
                now,
                policy: &self.policy,
                allowed: self.allowed.get(&name),
                version_empty: b.version.is_empty(),
            };
            let known = &self.known;
            let picks = mesh_walk(
                &gate,
                &listed,
                MeshSets { confirmed: &confirmed, connected: &connected, dialing: &dialing, ticket: &ticket_ids },
                &mut waiting,
                |id| {
                    EndpointId::from_bytes(id).ok().and_then(|id| known.get(&id)).is_none_or(|k| {
                        k.dial_ready(now) && mesh::retry_ok(k.failures, k.last_failure, now)
                    })
                },
            );
            for (id, t) in waiting {
                if let Ok(id) = EndpointId::from_bytes(&id) {
                    self.mesh_waiting.insert((name.clone(), id), t);
                }
            }
            for id in picks {
                let Ok(id) = EndpointId::from_bytes(&id) else { continue };
                if let Some(addr) = self.dial_addr(&policy, &EndpointAddr::new(id)) {
                    // Keep any address already stored for it (ticket or beacon); dial the bare id.
                    self.known.entry(id).or_default().mesh_dial = true;
                    self.dial(addr);
                }
            }
        }
    }

    /// Rules L1/L2 hold on `board` (spec 6.3): this node is a leaf there and a
    /// ticket peer is confirmed on it.
    fn members_first_now(&self, board: &str) -> bool {
        let ticket_confirmed =
            self.boards.get(board).is_some_and(|b| b.ticket_peers.iter().any(|id| self.confirmed(id, board)));
        mesh::members_first(self.mesh.is_leaf(board), ticket_confirmed)
    }

    /// Recompute rules L1/L2 per board; when they turn off, catch up once (spec 6.3).
    fn update_members_first(&mut self) {
        let names: Vec<String> = self.boards.keys().cloned().collect();
        for name in names {
            let now = self.members_first_now(&name);
            let b = self.boards.get_mut(&name).expect("board");
            let was = std::mem::replace(&mut b.members_first, now);
            match catch_up(was, now, b.version.is_empty()) {
                CatchUp::Nothing => {}
                CatchUp::SendVersion => {
                    let version = b.version.clone();
                    let lan_only = self.board_policy(&name).is_lan_only();
                    for p in self.peers.values().filter(|p| p.boards.contains(&name) && (!lan_only || p.lan)) {
                        p.send(Ctrl::Join { board: name.clone(), version: version.clone() });
                    }
                }
                CatchUp::AskAgain => {
                    let ids: Vec<EndpointId> =
                        self.peers.iter().filter(|(_, p)| p.boards.contains(&name)).map(|(id, _)| *id).collect();
                    for id in ids {
                        if let Some(p) = self.peers.get_mut(&id) {
                            p.sent_join.remove(&name);
                        }
                        self.send_joins(id);
                    }
                }
            }
        }
    }

    /// Hub side (spec 6.1): send each recipient its list when it changed.
    fn send_peer_lists(&mut self, now: Instant) {
        if !self.policy.enabled {
            return;
        }
        // A guest that is not a leaf (old owner, before its first list, or after
        // the last member left) runs this step too: its recipients drop the list
        // since it is not their ticket peer. Harmless; the node cannot tell it is a guest.
        for (name, b) in &self.boards {
            if self.mesh.is_leaf(name) {
                for p in self.peers.values_mut() {
                    p.mesh.peers_sent.remove(name);
                }
                continue;
            }
            let (ids, all): (Vec<EndpointId>, Vec<mesh::Confirmed>) = self
                .peers
                .iter()
                .filter_map(|(id, p)| {
                    confirmed_view(id, &p.mesh, name, b.ticket_peers.contains(id)).map(|c| (*id, c))
                })
                .unzip();
            for (id, view) in ids.iter().zip(&all) {
                let Some(p) = self.peers.get_mut(id) else { continue };
                let (send, sent) = next_list(mesh::advert(view, &all, now), p.mesh.peers_sent.get(name), view);
                if let Some(nodes) = send {
                    p.send(Ctrl::Peers { board: name.clone(), nodes });
                }
                match sent {
                    Some(list) => p.mesh.peers_sent.insert(name.clone(), list),
                    None => p.mesh.peers_sent.remove(name),
                };
            }
        }
    }

    /// Spec 6.5: close a connection that has shared no board for `REVOKE_LINGER`.
    fn close_idle(&mut self, now: Instant) {
        let ticket: HashSet<EndpointId> = self.boards.values().flat_map(|b| b.ticket_peers.iter().copied()).collect();
        let limit = mesh::mesh_confirm_limit(DIAL_TIMEOUT);
        let mut close = vec![];
        let mut stale = vec![];
        for (id, p) in self.peers.iter() {
            #[cfg(not(target_arch = "wasm32"))]
            let on_beacon = self
                .known
                .get(id)
                .and_then(|k| k.beacon_seen)
                .is_some_and(|t| now.saturating_duration_since(t) < BEACON_TTL);
            #[cfg(target_arch = "wasm32")]
            let on_beacon = false;
            let kept = ticket.contains(id) || on_beacon;
            if mesh::stale_mesh_dial(p.mesh.ever_confirmed, p.mesh.mesh_opened, kept, limit, now) {
                stale.push(*id);
            }
        }
        for (id, p) in self.peers.iter_mut() {
            let idle = mesh::idle(self.policy.enabled, p.mesh.ever_confirmed, p.boards.len(), ticket.contains(id));
            match idle_step(idle, p.mesh.idle_since, now) {
                IdleStep::Active => p.mesh.idle_since = None,
                IdleStep::Waiting(since) => p.mesh.idle_since = Some(since),
                IdleStep::Close => close.push(*id),
            }
        }
        for id in stale {
            // Counts as a failed mesh dial: four in a row slow it to `MESH_RETRY_SLOW`.
            self.drop_peer(id);
            if let Some(k) = self.known.get_mut(&id) {
                k.record_dial_failure(now, cfg!(target_arch = "wasm32"));
            }
        }
        for id in close {
            if !self.peers.contains_key(&id) {
                continue;
            }
            self.drop_peer(id);
            // Redial only after a new beacon that still names a shared board.
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(k) = self.known.get_mut(&id) {
                k.beacon_seen = None;
                k.waiting_since = None;
            }
        }
    }

    fn maintain(&mut self) {
        let now = Instant::now();
        self.refresh_paths();
        self.rtc_tick();
        self.maintain_relays();
        self.maybe_rebind_relay(now);
        self.publish_beacon();
        self.send_peer_lists(now);
        self.close_idle(now);
        self.update_members_first();
        self.maintain_dials();
        self.maintain_keeper();
        self.failed.retain(|_, until| *until > now);
        self.keeper.prune_upload_retries(now);
        self.schedule();
    }

    fn publish_beacon(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(beacon) = &self.beacon else { return };
            let tags: Vec<Tag> = self.boards.values().map(|b| b.tag).collect();
            // A LAN beacon never advertises a relay URL, whatever the endpoint's relay map holds.
            let addr = Some(board_policy::beacon_addr(self.ep.addr()));
            beacon.send_if_modified(|b| {
                let changed = b.tags != tags || b.addr != addr;
                if changed {
                    b.tags = tags;
                    b.addr = addr;
                }
                changed
            });
        }
    }

    // ------------------------------------------------------------ frames

    fn frame(&mut self, id: EndpointId, ctrl: Ctrl) {
        // `Hello` carries the capability tag, `Join` / `Leave` change which boards are confirmed.
        let touches_boards = matches!(ctrl, Ctrl::Hello { .. } | Ctrl::Join { .. } | Ctrl::Leave { .. });
        self.frame_inner(id, ctrl);
        if touches_boards {
            self.rtc_recheck(id);
        }
    }

    fn frame_inner(&mut self, id: EndpointId, ctrl: Ctrl) {
        let node = id.to_string();
        match ctrl {
            Ctrl::Hello { user, tags } => {
                // Boards this connection may not carry (LAN-only over a non-LAN path) are decided
                // before the peer borrow below.
                let lan = self.peers.get(&id).is_some_and(|p| p.lan);
                let blocked: Vec<String> = self
                    .boards
                    .keys()
                    .filter(|name| !board_policy::path_allows(&self.board_policy(name), lan))
                    .cloned()
                    .collect();
                let p = self.peers.get_mut(&id).expect("peer");
                let changed = p.user.as_ref() != Some(&user);
                let prev_had_hello = p.user.is_some();
                let prev_share2 = p.share2_cap;
                let active_boards: Vec<String> = p.boards.iter().cloned().collect();
                p.user = Some(user.clone());
                p.tags = tags.into_iter().collect();
                p.mesh.cap = p.tags.contains(&cap_mesh());
                p.mesh.relay_only = p.tags.contains(&cap_relay_only());
                p.keep_cap = p.tags.contains(&cap_keep());
                p.share2_cap = p.tags.contains(&cap_share2());
                p.live_cap = p.tags.contains(&cap_presence_live());
                let peer_relay_only = p.mesh.relay_only;
                note_relay_proven(&mut self.relay_ever_online, peer_relay_only);
                if changed {
                    for board in &active_boards {
                        self.events.send(SyncEvent::PeerUp { board: board.clone(), node: node.clone(), user: user.clone() });
                    }
                }
                if !prev_had_hello || p.share2_cap != prev_share2 {
                    for board in &active_boards {
                        self.events.send(SyncEvent::PeerCaps { board: board.clone(), node: node.clone(), share2: p.share2_cap });
                        if p.share2_cap && !blocked.contains(board) && !p.sent_comments_join.contains(board) {
                            if let Some(cv) = self.boards.get(board).and_then(|b| b.comments_version.clone()) {
                                p.sent_comments_join.insert(board.clone());
                                p.send(Ctrl::CommentsJoin { board: board.clone(), version: cv });
                            }
                        }
                    }
                }
                let lost: Vec<String> = p.seen_boards.union(&p.boards)
                    .filter(|board| !p.tags.contains(&board_tag(board))).cloned().collect();
                let seen: Vec<String> = self
                    .boards
                    .iter()
                    .filter(|(name, b)| p.tags.contains(&b.tag) && !blocked.contains(name))
                    .map(|(name, _)| name.clone())
                    .collect();
                for board in lost {
                    self.evict_board_peer(id, &board);
                }
                for board in seen {
                    self.peer_seen(id, board);
                }
                self.send_joins(id);
            }
            Ctrl::Access { board, bytes } => {
                let open = self.boards.get(&board).is_some_and(|b| {
                    self.peers.get(&id).is_some_and(|p| p.tags.contains(&b.tag))
                }) && self.board_path_ok(&id, &board);
                if open && bytes.len() <= MAX_ACCESS_MESSAGE {
                    self.events.send(SyncEvent::Access { board, node, bytes });
                }
            }
            Ctrl::Join { board, version } => {
                // A non-LAN path cannot join a LAN-only board.
                if !self.boards.contains_key(&board) || !self.board_path_ok(&id, &board) {
                    return;
                }
                // Remember that the peer has this board even when it is not admitted yet:
                // without a LAN beacon this is how a later approval knows to answer it.
                self.peers.get_mut(&id).expect("peer").tags.insert(board_tag(&board));
                // Waiting for approval is normal, so a refused join stays quiet.
                if !self.is_allowed(&board, &id) {
                    return;
                }
                let p = self.peers.get_mut(&id).expect("peer");
                // Answer a first join even if ours went out before this peer was admitted.
                if !p.sent_join.contains(&board) || !p.boards.contains(&board) {
                    let v = self.boards[&board].version.clone();
                    p.sent_join.insert(board.clone());
                    p.send(Ctrl::Join { board: board.clone(), version: v });
                }
                if version.is_empty() {
                    p.mesh.has_version.remove(&board);
                } else {
                    p.mesh.has_version.insert(board.clone());
                }
                if p.boards.insert(board.clone()) {
                    p.mesh.confirmed_at.insert(board.clone(), Instant::now());
                    p.mesh.ever_confirmed = true;
                    if p.mesh.mesh_opened.take().is_some()
                        && let Some(k) = self.known.get_mut(&id)
                    {
                        k.failures = 0;
                    }
                    let user =
                        p.user.clone().unwrap_or_else(|| UserInfo { user_id: node.clone(), name: "Peer".into(), color: [128, 128, 128] });
                    if self.cfg.serve
                        && let Some(h) = self.haves.get(&board).filter(|h| !h.is_empty())
                    {
                        p.send(Ctrl::Have { board: board.clone(), hashes: h.iter().cloned().collect() });
                    }
                    if let Some(pr) = self.boards.get(&board).and_then(|b| b.presence.clone()) {
                        p.send(build_presence_ctrl(p.live_cap, board.clone(), &pr));
                    }
                    if p.share2_cap && !p.sent_comments_join.contains(&board) {
                        if let Some(cv) = self.boards.get(&board).and_then(|b| b.comments_version.clone()) {
                            p.sent_comments_join.insert(board.clone());
                            p.send(Ctrl::CommentsJoin { board: board.clone(), version: cv });
                        }
                    }
                    p.path_sent.remove(&board);
                    self.events.send(SyncEvent::PeerUp { board: board.clone(), node: node.clone(), user });
                    self.events.send(SyncEvent::PeerCaps { board: board.clone(), node: node.clone(), share2: p.share2_cap });
                }
                self.events.send(SyncEvent::DocHello { board, node, version });
                self.schedule();
            }
            Ctrl::CommentsJoin { board, version } => {
                if self.confirmed(&id, &board)
                    && self.board_path_ok(&id, &board)
                    && self.peers.get(&id).is_some_and(|p| p.share2_cap)
                {
                    if let Some(local) = self.boards.get(&board).and_then(|b| b.comments_version.clone()) {
                        if let Some(p) = self.peers.get_mut(&id) {
                            if p.sent_comments_join.insert(board.clone()) {
                                p.send(Ctrl::CommentsJoin { board: board.clone(), version: local });
                            }
                        }
                    }
                    self.events.send(SyncEvent::CommentsHello { board, node, version });
                }
            }
            Ctrl::Leave { board } => {
                let p = self.peers.get_mut(&id).expect("peer");
                p.tags.remove(&board_tag(&board));
                self.evict_board_peer(id, &board);
            }
            Ctrl::Peers { board, nodes } => {
                // Only a confirmed member device of a joined board advertises (spec 6.2);
                // anything else is dropped silently, never by closing the connection.
                let accept = accepts_list(
                    self.policy.enabled,
                    self.confirmed(&id, &board) && self.board_path_ok(&id, &board),
                    self.boards.get(&board).is_some_and(|b| b.ticket_peers.contains(&id)),
                );
                if accept {
                    self.mesh.accept(&board, *id.as_bytes(), *self.me.as_bytes(), nodes);
                    self.maintain_dials();
                }
            }
            Ctrl::Doc { board, bytes } => {
                if self.confirmed(&id, &board) && self.board_path_ok(&id, &board) {
                    self.events.send(SyncEvent::DocUpdate { board, node, bytes });
                }
            }
            Ctrl::CommentsDoc { board, bytes } => {
                if self.confirmed(&id, &board)
                    && self.board_path_ok(&id, &board)
                    && self.peers.get(&id).is_some_and(|p| p.share2_cap)
                    && bytes.len() <= wire::MAX_FRAME as usize
                {
                    self.events.send(SyncEvent::CommentsUpdate { board, node, bytes });
                }
            }
            Ctrl::Presence { board, presence } => {
                if self.confirmed(&id, &board) && self.board_path_ok(&id, &board) {
                    if let Some(peer) = self.peers.get_mut(&id) {
                        peer.views.insert(board.clone(), presence.viewport);
                    }
                    self.events.send(SyncEvent::Presence {
                        board,
                        node,
                        presence: presence.into_presence(Vec::new()),
                    });
                }
            }
            Ctrl::PresenceLive { board, presence, live } => {
                if accepts_presence_live(
                    self.confirmed(&id, &board) && self.board_path_ok(&id, &board),
                    live.len(),
                ) {
                    if let Some(peer) = self.peers.get_mut(&id) {
                        peer.views.insert(board.clone(), presence.viewport);
                    }
                    self.events.send(SyncEvent::Presence {
                        board,
                        node,
                        presence: presence.into_presence(live),
                    });
                }
            }
            Ctrl::Have { board, hashes } => {
                if self.confirmed(&id, &board) && self.board_path_ok(&id, &board) {
                    let node = id.to_string();
                    let ours = self.haves.get(&board);
                    let p = self.peers.get_mut(&id).expect("peer");
                    let entry = p.haves.entry(board.clone()).or_default();
                    for hash in hashes.into_iter().filter(|h| valid_hash(h)) {
                        if entry.insert(hash.clone()) && ours.is_some_and(|h| h.contains(&hash)) {
                            self.events.send(SyncEvent::BlobServed {
                                board: board.clone(),
                                hash,
                                node: node.clone(),
                            });
                        }
                    }
                    self.schedule();
                }
            }
            Ctrl::Rtc(env) => self.rtc_frame(id, env),
            Ctrl::Keep { board, bytes } => {
                if accepts_keep(self.confirmed(&id, &board) && self.board_path_ok(&id, &board), bytes.len()) {
                    self.events.send(SyncEvent::KeepRecord { board, node, bytes });
                }
            }
        }
    }

    fn confirmed(&self, id: &EndpointId, board: &str) -> bool {
        self.peers.get(id).is_some_and(|p| p.boards.contains(board))
    }

    fn datagram(&mut self, id: EndpointId, bytes: Vec<u8>) {
        let Some(frame) = LiveFrame::parse(&bytes) else { return };
        let Some(board) = self.boards.iter().find_map(|(name, b)| {
            (u16::from_le_bytes([b.tag[0], b.tag[1]]) == frame.board
                && self.confirmed(&id, name)
                && self.is_allowed(name, &id)
                && self.board_path_ok(&id, name))
            .then(|| name.clone())
        }) else {
            return;
        };
        self.events.send(SyncEvent::LiveFrame { board, node: id.to_string(), bytes });
    }

    fn flush_presence(&mut self) {
        self.flush_presence_at(Instant::now());
    }

    fn flush_presence_at(&mut self, now: Instant) {
        let lan_boards: HashSet<String> = {
            let policies = self.ep_slot.policies.lock().expect("board policy lock");
            self.boards.keys().filter(|name| policies.is_lan_only(name)).cloned().collect()
        };
        for (name, b) in self.boards.iter_mut() {
            let lan_only = lan_boards.contains(name);
            let peers = self
                .peers
                .values_mut()
                .filter(|x| x.boards.contains(name) && (!lan_only || x.lan))
                .map(|peer| PresencePeer {
                    live_cap: peer.live_cap,
                    views: &peer.views,
                    presence_sent: &mut peer.presence_sent,
                    out: &peer.out,
                });
            flush_board_presence(now, name, b, &self.policy, peers);
        }
    }

    // ------------------------------------------------------------ blobs

    /// Priority tier of a peer blob source (spec §11): LAN beacon peer > member > guest.
    fn peer_blob_tier(&self, board: &str, id: &EndpointId, now: Instant) -> BlobTier {
        #[cfg(not(target_arch = "wasm32"))]
        let on_beacon = self
            .known
            .get(id)
            .and_then(|k| k.beacon_seen)
            .is_some_and(|t| now.saturating_duration_since(t) < BEACON_TTL);
        #[cfg(target_arch = "wasm32")]
        let on_beacon = {
            let _ = now;
            false
        };
        if on_beacon {
            BlobTier::Lan
        } else if self.boards.get(board).is_some_and(|b| b.ticket_peers.contains(id)) {
            BlobTier::Member
        } else {
            BlobTier::Guest
        }
    }

    fn keeper_active_streams(&self) -> usize {
        self.fetching.values().filter(|&&f| f == BlobFrom::Keeper).count() + self.keeper.uploading.len()
    }

    /// Queue a download of `hash` if a source may serve it now. Returns what the
    /// selector decided (`From` = queued), or `None` when it is already being fetched.
    fn try_enqueue_blob(
        &self,
        now: Instant,
        board: &str,
        hash: &str,
        members_first: bool,
        keeper_slots_left: usize,
        starts: &mut Vec<BlobStart>,
    ) -> Option<BlobPick<()>> {
        let key = (board.to_owned(), hash.to_owned());
        if self.fetching.contains_key(&key) || starts.iter().any(|s| s.key == key) {
            return None;
        }
        let lan_only = self.board_policy(board).is_lan_only();
        let busy = |from: BlobFrom| {
            self.fetching.values().filter(|f| **f == from).count()
                + starts.iter().filter(|s| match (&s.target, from) {
                    (BlobTarget::Peer(id, _), BlobFrom::Peer(of)) => *id == of,
                    (BlobTarget::Keeper { .. }, BlobFrom::Keeper) => true,
                    _ => false,
                }).count()
        };
        let mut sources: Vec<(BlobFrom, BlobTier, usize)> = self
            .peers
            .iter()
            .filter(|(id, p)| {
                p.boards.contains(board)
                    && (!lan_only || p.lan)
                    && p.haves.get(board).is_some_and(|h| h.contains(hash))
                    && self.failed.get(&(BlobFrom::Peer(**id), hash.to_owned())).is_none_or(|until| *until <= now)
            })
            .map(|(id, _)| (BlobFrom::Peer(*id), self.peer_blob_tier(board, id, now), busy(BlobFrom::Peer(*id))))
            .collect();

        let keeper_blob = if keeper_slots_left > 0
            && self.keeper.is_connected()
            && self.failed.get(&(BlobFrom::Keeper, hash.to_owned())).is_none_or(|until| *until <= now)
        {
            self.keeper.downloadable(board, hash)
        } else {
            None
        };
        if keeper_blob.is_some() {
            sources.push((BlobFrom::Keeper, BlobTier::Keeper, busy(BlobFrom::Keeper)));
        }

        let held_for = self.blob_held.get(&key).map(|t| now.saturating_duration_since(*t));
        Some(match pick_blob_source(members_first, &sources, held_for) {
            BlobPick::From(BlobFrom::Peer(id)) => {
                starts.push(BlobStart { key, target: BlobTarget::Peer(id, self.peers[&id].conn.clone()) });
                BlobPick::From(())
            }
            BlobPick::From(BlobFrom::Keeper) => {
                let (keep, blob) = keeper_blob.expect("keeper blob");
                let conn = self.keeper.conn().expect("keeper conn");
                starts.push(BlobStart { key, target: BlobTarget::Keeper { conn, keep, blob } });
                BlobPick::From(())
            }
            BlobPick::Hold => BlobPick::Hold,
            BlobPick::Nothing => BlobPick::Nothing,
        })
    }

    /// [`spread_order`] for the boards whose pictures come from other people; what is on screen stays first.
    fn spread(&self, mut candidates: Vec<(String, String)>) -> Vec<(String, String)> {
        let shared: HashSet<&str> = self.boards.keys().map(String::as_str)
            .filter(|b| self.peers.values().filter(|p| p.boards.contains(*b)).count() >= 2)
            .collect();
        if shared.is_empty() { return candidates; }
        let shown: HashSet<(&str, &str)> = self.priority.iter()
            .flat_map(|(b, list)| list.iter().map(move |h| (b.as_str(), h.as_str()))).collect();
        // A stable sort: boards keep their order, and one that is not shared keeps its own.
        let place: HashMap<String, usize> = candidates.iter().rev().enumerate().map(|(i, (b, _))| (b.clone(), i)).collect();
        candidates.sort_by_cached_key(|(b, h)| {
            let key = if shared.contains(b.as_str()) && self.keeper.downloadable(b, h).is_none() {
                (!shown.contains(&(b.as_str(), h.as_str())), spread_order(&self.me, h))
            } else { (false, [0; 8]) };
            (std::cmp::Reverse(place[b]), key)
        });
        candidates
    }

    /// Start downloads (up to MAX_PARALLEL_BLOBS) and keeper uploads (within MAX_KEEPER_UPLOADS).
    fn schedule(&mut self) {
        let now = Instant::now();
        let mut starts = vec![];
        let mut picks = vec![];
        let candidates = candidate_blobs(
            self.cfg.policy,
            |b| self.has_board(b),
            &self.wants,
            &self.priority,
            &self.priority_order,
            |b, h| self.cfg.blobs.has(b, h),
        );
        let candidates = self.spread(candidates);
        let mut members_first: HashMap<&str, bool> = HashMap::new();
        let base_keeper_streams = self.keeper_active_streams();
        let mut queued_keeper_starts = 0usize;
        for (board, hash) in &candidates {
            if self.fetching.len() + starts.len() >= MAX_PARALLEL_BLOBS {
                break;
            }
            let mf = *members_first.entry(board).or_insert_with(|| self.members_first_now(board));
            let keeper_slots_left = MAX_KEEPER_BLOBS.saturating_sub(base_keeper_streams + queued_keeper_starts);
            let before = starts.len();
            if let Some(pick) = self.try_enqueue_blob(now, board, hash, mf, keeper_slots_left, &mut starts) {
                if starts.len() > before && matches!(starts.last().map(|s| &s.target), Some(BlobTarget::Keeper { .. })) {
                    queued_keeper_starts += 1;
                }
                picks.push(((board.clone(), hash.clone()), pick));
            }
        }
        // A blob no longer wanted forgets its wait; a held one starts it now.
        if !self.blob_held.is_empty() {
            let wanted: HashSet<&(String, String)> = candidates.iter().collect();
            self.blob_held.retain(|k, _| wanted.contains(k));
        }
        for (key, pick) in picks {
            match blob_hold(self.blob_held.get(&key).copied(), &pick, now) {
                Some(t) => self.blob_held.insert(key, t),
                None => self.blob_held.remove(&key),
            };
        }
        for start in starts {
            let (board, hash) = start.key;
            match start.target {
                BlobTarget::Peer(peer, conn) => {
                    self.fetching.insert((board.clone(), hash.clone()), BlobFrom::Peer(peer));
                    let (tx, store, events) = (self.tx.clone(), self.cfg.blobs.clone(), self.events.clone());
                    rt::spawn(async move {
                        let result = blobs::fetch(conn, board.clone(), hash.clone(), store, events).await;
                        let _ = tx.send(Msg::Fetched { board, hash, peer, result });
                    });
                }
                BlobTarget::Keeper { conn, keep, blob } => {
                    self.fetching.insert((board.clone(), hash.clone()), BlobFrom::Keeper);
                    let known_plain_len = self.keeper.plain_lens.get(&(board.clone(), hash.clone())).copied();
                    let max_blob_bytes = self.keeper.max_blob_bytes();
                    let web = self.keeper.web_passes();
                    let (tx, store, events) = (self.tx.clone(), self.cfg.blobs.clone(), self.events.clone());
                    rt::spawn(async move {
                        let report = keeper::fetch_blob(
                            conn,
                            web,
                            keep,
                            board.clone(),
                            blob,
                            known_plain_len,
                            max_blob_bytes,
                            store,
                            events,
                        )
                        .await;
                        let _ = tx.send(Msg::KeeperFetched {
                            board,
                            hash,
                            plain_len: report.plain_len,
                            made_progress: report.made_progress,
                            result: report.result,
                        });
                    });
                }
            }
        }
        // Schedule pending keeper uploads within MAX_KEEPER_UPLOADS.
        while self.keeper.uploading.len() < MAX_KEEPER_UPLOADS && self.keeper_active_streams() < MAX_KEEPER_BLOBS {
            let Some(conn) = self.keeper.conn() else { break };
            let Some((board, keep, blob)) = self.keeper.next_upload(now) else { break };
            let hash = blob.hash.clone();
            self.keeper.uploading.insert((board.clone(), hash.clone()));
            let (tx, store) = (self.tx.clone(), self.cfg.blobs.clone());
            rt::spawn(async move {
                let result = keeper::upload_blob(conn, keep, board.clone(), blob, store).await;
                let _ = tx.send(Msg::KeeperUploaded { board, hash, result });
            });
        }
    }

    fn finish_blob_ok(&mut self, board: String, hash: String) {
        self.keeper.plain_lens.remove(&(board.clone(), hash.clone()));
        if let Some(w) = self.wants.get_mut(&board) {
            w.remove(&hash);
        }
        if let Some(p) = self.priority.get_mut(&board) {
            p.retain(|h| h != &hash);
        }
        self.events.send(SyncEvent::BlobReady { board: board.clone(), hash: hash.clone() });
        if self.cfg.serve
            && !self.cfg.announced_only
            && self.haves.entry(board.clone()).or_default().insert(hash.clone())
        {
            self.announce(&board, vec![hash]);
        }
    }

    fn fetched(&mut self, board: String, hash: String, peer: EndpointId, result: anyhow::Result<()>) {
        self.fetching.remove(&(board.clone(), hash.clone()));
        match result {
            Ok(()) => self.finish_blob_ok(board, hash),
            Err(e) => {
                if e.is::<blobs::Corrupt>() {
                    self.events.send(SyncEvent::Error(format!("image {} from {} failed verification", &hash[..8], peer.fmt_short())));
                }
                if e.is::<blobs::Missing>()
                    && let Some(p) = self.peers.get_mut(&peer)
                    && let Some(h) = p.haves.get_mut(&board)
                {
                    h.remove(&hash);
                }
                self.failed.insert((BlobFrom::Peer(peer), hash), Instant::now() + RETRY_AFTER);
            }
        }
        self.schedule();
    }

    fn keeper_fetched(
        &mut self,
        board: String,
        hash: String,
        plain_len: Option<u64>,
        made_progress: bool,
        result: anyhow::Result<()>,
    ) {
        self.fetching.remove(&(board.clone(), hash.clone()));
        match result {
            Ok(()) => self.finish_blob_ok(board, hash),
            Err(e) => {
                if e.is::<blobs::Corrupt>() {
                    self.keeper.plain_lens.remove(&(board, hash.clone()));
                    self.events.send(SyncEvent::Error(format!("image {} from keeper failed verification", &hash[..8])));
                    self.failed.insert((BlobFrom::Keeper, hash), Instant::now() + RETRY_AFTER);
                } else {
                    if let Some(pl) = plain_len {
                        self.keeper.plain_lens.insert((board.clone(), hash.clone()), pl);
                    }
                    if e.is::<blobs::Missing>() || e.is::<keeper::Refused>() {
                        self.keeper.remove_downloadable(&board, &hash);
                    }
                    let delay = if made_progress { Duration::from_secs(1) } else { RETRY_AFTER };
                    self.failed.insert((BlobFrom::Keeper, hash), Instant::now() + delay);
                }
            }
        }
        self.schedule();
    }
}

struct BlobStart {
    key: (String, String),
    target: BlobTarget,
}

enum BlobTarget {
    Peer(EndpointId, Connection),
    Keeper { conn: Connection, keep: [u8; 16], blob: KeptBlob },
}

/// Record that the configured relay carried traffic (e.g. a peer or keeper connection over a
/// relay path, or a relay-only browser peer), so `Msg::RelayStartCheck` treats startup as proven
/// even when an outage begins before the initial `net_report` finishes.
fn note_relay_proven(relay_ever_online: &mut bool, via_relay: bool) {
    if via_relay {
        *relay_ever_online = true;
    }
}

/// Minimum age of an endpoint before it may be rebound while the home relay is offline.
///
/// - Initial native endpoint: `RELAY_FIRST_WAIT` (9 s), longer than `DIAL_TIMEOUT` (8 s) and
///   `RELAY_START_WAIT` (8 s) so the startup check and initial dials finish first.
/// - Rebound native endpoint: `RELAY_REBIND_GRACE` (5 s), longer than a non-QAD `net_report`
///   (~3.2 s) so a recovered relay finishes registration before the next rebind.
/// - Wasm endpoint: `RELAY_REBIND_FAST` (3 s); browsers have no QAD probes (HTTPS probes fire at
///   200–400 ms), no `RelayStartCheck`, and do not dial while `!relay_online`.
fn rebind_grace(rebound: bool, is_wasm: bool) -> Duration {
    if is_wasm {
        RELAY_REBIND_FAST
    } else if rebound {
        RELAY_REBIND_GRACE
    } else {
        RELAY_FIRST_WAIT
    }
}

/// An endpoint younger than its grace period is still running its first net report (and on initial
/// native startup, `RELAY_START_WAIT` / `DIAL_TIMEOUT`): rebinding it would only restart both.
fn endpoint_settled(now: Instant, ep_bound_at: Instant, rebound: bool, is_wasm: bool) -> bool {
    now.saturating_duration_since(ep_bound_at) >= rebind_grace(rebound, is_wasm)
}

/// Whether a relay that has been down since `since` warrants a rebind now.
fn rebind_due(
    now: Instant,
    since: Instant,
    last_rebind: Option<Instant>,
    ep_bound_at: Instant,
    is_wasm: bool,
) -> bool {
    if !endpoint_settled(now, ep_bound_at, last_rebind.is_some(), is_wasm) {
        return false;
    }
    let elapsed = now.saturating_duration_since(since);
    let cadence = if elapsed < RELAY_FAST_WINDOW { RELAY_REBIND_FAST } else { RELAY_REBIND_SLOW };
    match last_rebind {
        Some(last) => now.saturating_duration_since(last) >= cadence,
        None => elapsed >= RELAY_REBIND_FAST,
    }
}

/// Marks the handle stopped when `run` ends, whichever way.
struct StopFlag(Arc<EpSlot>);

impl Drop for StopFlag {
    fn drop(&mut self) {
        self.0.stopped.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Keep the endpoint's home relay for tickets made while a later endpoint has none yet, ignoring
/// relays that are no longer active on the endpoint. Returns `true` when `slot` changed.
fn remember_home_relay(ep: &Endpoint, slot: &EpSlot, allowed: impl Fn(&iroh::RelayUrl) -> bool) -> bool {
    let mut changed = false;
    if let Some(url) = ep.addr().relay_urls().find(|url| allowed(url)).cloned() {
        {
            let mut relay = slot.relay.lock().expect("relay lock");
            if relay.as_ref() != Some(&url) {
                *relay = Some(url.clone());
                changed = true;
            }
        }
        if board_policy::is_n0_relay(&url) {
            let mut n0_relay = slot.n0_relay.lock().expect("n0 relay lock");
            if n0_relay.as_ref() != Some(&url) {
                *n0_relay = Some(url);
                changed = true;
            }
        }
    }
    changed
}

/// Ordered `(board, hash)` candidates to schedule under `policy`.
fn candidate_blobs(
    policy: BlobPolicy,
    has_board: impl Fn(&str) -> bool,
    wants: &HashMap<String, BTreeSet<String>>,
    priority: &HashMap<String, Vec<String>>,
    priority_order: &[String],
    has: impl Fn(&str, &str) -> bool,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    match policy {
        BlobPolicy::All => {
            for (board, hashes) in wants {
                if !has_board(board) {
                    continue;
                }
                let first = priority.get(board).into_iter().flatten().filter(|h| hashes.contains(*h));
                for hash in first.chain(hashes.iter()) {
                    out.push((board.clone(), hash.clone()));
                }
            }
        }
        BlobPolicy::Visible => {
            for board in priority_order {
                if !has_board(board) {
                    continue;
                }
                let Some(hashes) = priority.get(board) else { continue };
                for hash in hashes {
                    if !has(board, hash) {
                        out.push((board.clone(), hash.clone()));
                    }
                }
            }
        }
    }
    out
}

/// `None` until a path is selected.
fn selected_path(paths: &PathList<'_>) -> Option<PeerPath> {
    let path = paths.iter().find(|path| path.is_selected())?;
    Some(if path.is_relay() {
        PeerPath::Relay
    } else if matches!(path.remote_addr(), iroh::TransportAddr::Custom(a) if a.id() == crate::webrtc::carrier::TRANSPORT_ID) {
        PeerPath::WebRtc
    } else if board_policy::is_lan_addr(path.remote_addr()) {
        PeerPath::Lan
    } else {
        PeerPath::Direct
    })
}

fn paths_use_lan(paths: &PathList<'_>) -> bool {
    paths.iter().any(|path| path.is_selected() && board_policy::is_lan_addr(path.remote_addr()))
}

/// Writer (our control stream), reader (theirs) and blob server for one connection.
fn spawn_conn_tasks(
    conn: Connection,
    sid: usize,
    mut out: mpsc::UnboundedReceiver<Ctrl>,
    tx: mpsc::UnboundedSender<Msg>,
    store: Arc<dyn BlobIo>,
    limit: Option<Arc<Semaphore>>,
) {
    let id = conn.remote_id();
    {
        let conn = conn.clone();
        rt::spawn(async move {
            let Ok(mut s) = conn.open_uni().await else {
                return;
            };
            while let Some(c) = out.recv().await {
                if wire::write(&mut s, &c).await.is_err() {
                    break;
                }
            }
        });
    }
    {
        let (conn, tx) = (conn.clone(), tx.clone());
        rt::spawn(async move {
            let mut window = Instant::now();
            let mut count = 0u32;
            while let Ok(bytes) = conn.read_datagram().await {
                let now = Instant::now();
                if now.saturating_duration_since(window) >= Duration::from_secs(1) {
                    window = now;
                    count = 0;
                }
                if bytes.len() <= wire::LIVE_MAX && count < 120 {
                    count += 1;
                    let _ = tx.send(Msg::Datagram { id, sid, bytes: bytes.to_vec() });
                }
            }
        });
    }
    {
        let (conn, tx) = (conn.clone(), tx.clone());
        rt::spawn(async move {
            // LAN-only boards follow the path selected for application data.
            let mut stream = conn.paths_stream();
            let mut last: Option<bool> = None;
            while let Some(paths) = stream.next().await {
                // An empty snapshot is a closing connection, not a relay-only path.
                if paths.is_empty() {
                    continue;
                }
                let lan = paths_use_lan(&paths);
                if last == Some(lan) {
                    continue;
                }
                last = Some(lan);
                if tx.send(Msg::Paths { id, sid, lan }).is_err() {
                    return;
                }
            }
        });
    }
    {
        let (conn, tx) = (conn.clone(), tx.clone());
        rt::spawn(async move {
            if let Ok(mut s) = conn.accept_uni().await {
                // A frame from a newer build that does not decode is skipped (spec 5.3).
                while let Ok(frame) = wire::read_ctrl_or_skip(&mut s).await {
                    let Some(ctrl) = frame else { continue };
                    if tx.send(Msg::Frame { id, sid, ctrl }).is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send(Msg::Closed { id, sid });
        });
    }
    rt::spawn(async move {
        while let Ok((send, recv)) = conn.accept_bi().await {
            let (tx, store, limit) = (tx.clone(), store.clone(), limit.clone());
            rt::spawn(async move {
                let ask = {
                    let tx = tx.clone();
                    move |board: String, hash: String| {
                        let (reply, rx) = oneshot::channel();
                        let _ = tx.send(Msg::MayServe { id, board, hash, reply });
                        rx
                    }
                };
                if let Ok(Some((board, hash))) = blobs::serve(send, recv, store, ask, limit).await {
                    let _ = tx.send(Msg::Served { id, board, hash });
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    #[test]
    fn visible_policy_fetches_only_latest_prioritized_newest_first() {
        let mut boards: HashMap<String, ()> = HashMap::new();
        boards.insert("b1".into(), ());
        boards.insert("b2".into(), ());

        let mut wants: HashMap<String, BTreeSet<String>> = HashMap::new();
        wants.insert("b1".into(), [h('a'), h('b'), h('c')].into_iter().collect());
        wants.insert("b2".into(), [h('d')].into_iter().collect());

        // Without PrioritizeBlobs: Visible schedules nothing; All schedules everything.
        let mut priority: HashMap<String, Vec<String>> = HashMap::new();
        let mut priority_order: Vec<String> = Vec::new();
        assert!(candidate_blobs(BlobPolicy::Visible, |b| boards.contains_key(b), &wants, &priority, &priority_order, |_, _| false).is_empty());
        assert_eq!(candidate_blobs(BlobPolicy::All, |b| boards.contains_key(b), &wants, &priority, &priority_order, |_, _| false).len(), 4);

        // Prioritize b1:[b], then b2:[d] -> newest request (b2) comes first.
        priority.insert("b1".into(), vec![h('b')]);
        priority_order = vec!["b1".into()];
        assert_eq!(
            candidate_blobs(BlobPolicy::Visible, |b| boards.contains_key(b), &wants, &priority, &priority_order, |_, _| false),
            vec![("b1".into(), h('b'))]
        );

        priority.insert("b2".into(), vec![h('d')]);
        priority_order.retain(|b| b != "b2");
        priority_order.insert(0, "b2".into());
        assert_eq!(
            candidate_blobs(BlobPolicy::Visible, |b| boards.contains_key(b), &wants, &priority, &priority_order, |_, _| false),
            vec![("b2".into(), h('d')), ("b1".into(), h('b'))]
        );

        // New Prioritize on b1 replaces b with c (forgets b) and moves b1 ahead of b2.
        priority.insert("b1".into(), vec![h('c')]);
        priority_order.retain(|b| b != "b1");
        priority_order.insert(0, "b1".into());
        assert_eq!(
            candidate_blobs(BlobPolicy::Visible, |b| boards.contains_key(b), &wants, &priority, &priority_order, |_, _| false),
            vec![("b1".into(), h('c')), ("b2".into(), h('d'))]
        );

        // Already-stored blobs are skipped.
        assert_eq!(
            candidate_blobs(BlobPolicy::Visible, |b| boards.contains_key(b), &wants, &priority, &priority_order, |b, hash| b == "b1" && hash == h('c')),
            vec![("b2".into(), h('d'))]
        );
    }

    #[test]
    fn relay_rebind_waits_for_the_first_net_report_of_a_new_endpoint() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        // Fresh native endpoint with the relay down since bind: not before RELAY_FIRST_WAIT (9 s).
        assert!(!rebind_due(at(8), t0, None, t0, false));
        assert!(rebind_due(at(9), t0, None, t0, false));
        // Old native endpoint that lost the relay: after RELAY_REBIND_FAST (3 s).
        assert!(!rebind_due(at(102), at(100), None, t0, false));
        assert!(rebind_due(at(103), at(100), None, t0, false));
        // Rebound native endpoint gets RELAY_REBIND_GRACE (5 s) during the fast window, then slows to 15 s.
        assert!(!rebind_due(at(107), at(100), Some(at(103)), at(103), false));
        assert!(rebind_due(at(108), at(100), Some(at(103)), at(103), false));
        assert!(!rebind_due(at(134), at(100), Some(at(120)), at(120), false));
        assert!(rebind_due(at(135), at(100), Some(at(120)), at(120), false));
        // Wasm endpoint (HTTPS-only net report, no RelayStartCheck) rebinds every RELAY_REBIND_FAST (3 s)
        // during the 30 s fast window, then slows to RELAY_REBIND_SLOW (15 s).
        assert!(!rebind_due(at(105), at(100), Some(at(103)), at(103), true));
        assert!(rebind_due(at(106), at(100), Some(at(103)), at(103), true));
        assert!(!rebind_due(at(134), at(100), Some(at(120)), at(120), true));
        assert!(rebind_due(at(135), at(100), Some(at(120)), at(120), true));
    }

    #[test]
    fn relay_peer_connection_proves_relay_before_net_report_finishes() {
        // Direct LAN peer (via_relay = false) does not mask a broken relay URL.
        let mut proven = false;
        note_relay_proven(&mut proven, false);
        assert!(!proven);
        // Any peer/keeper connection over the relay (via_relay = true) proves the relay works
        // before the ~3.2 s non-QAD net report finishes, preventing RelayStartCheck from stopping.
        note_relay_proven(&mut proven, true);
        assert!(proven);
        // Once proven, subsequent non-relay observations keep it proven.
        note_relay_proven(&mut proven, false);
        assert!(proven);
    }

    #[test]
    fn offline_owner_dial_attempts_are_bounded_by_backoff() {
        // Simulate 60s of 1s slow_tick maintenance against an offline owner whose dials time out.
        let simulate = |is_wasm: bool, timeout_secs: u64| -> usize {
            let start = Instant::now();
            let mut known = Known::default();
            let mut dial_ends: Option<Instant> = None;
            let mut attempts = 0usize;
            for sec in 0..=60u64 {
                let now = start + Duration::from_secs(sec);
                if dial_ends.is_some_and(|end| now >= end) {
                    dial_ends = None;
                    known.record_dial_failure(now, is_wasm);
                }
                if dial_ends.is_none() && known.dial_ready(now) {
                    attempts += 1;
                    dial_ends = Some(now + Duration::from_secs(timeout_secs));
                }
            }
            attempts
        };

        // Desktop: 8s timeout + 2/4/8/15s backoff -> 4 attempts in 60s (never 60).
        let desktop_attempts = simulate(false, 8);
        assert_eq!(desktop_attempts, 4, "desktop offline dials in 60s must be bounded");

        // Wasm: 4s timeout + 1/2/4s backoff -> starts at 0,5,11,19,27,35,43,51,59 = 9 attempts in 60s (never 60).
        let wasm_attempts = simulate(true, 4);
        assert_eq!(wasm_attempts, 9, "wasm offline dials in 60s must be bounded");

        // Backoff caps stay bounded even after many failures.
        assert_eq!(dial_backoff(1, false), Duration::from_secs(2));
        assert_eq!(dial_backoff(4, false), Duration::from_secs(15));
        assert_eq!(dial_backoff(100, false), Duration::from_secs(15));
        assert_eq!(dial_backoff(1, true), Duration::from_secs(1));
        assert_eq!(dial_backoff(3, true), Duration::from_secs(4));
        assert_eq!(dial_backoff(100, true), Duration::from_secs(4));
    }

    fn key(n: u8) -> EndpointId {
        iroh::SecretKey::from_bytes(&[n; 32]).public()
    }

    const RELAY_ONLY: mesh::Policy = mesh::Policy { enabled: true, native_pairs: false, relay_only: true };

    #[test]
    fn hello_carries_capability_tags_only_when_mesh_is_on() {
        let board = board_tag("b1");
        let off = mesh::Policy { enabled: false, native_pairs: false, relay_only: false };
        let native = mesh::Policy { enabled: true, native_pairs: false, relay_only: false };
        assert_eq!(hello_tags([board].into_iter(), &off), vec![board, cap_keep(), cap_share2(), cap_presence_live()]);
        assert_eq!(hello_tags([board].into_iter(), &native), vec![board, cap_mesh(), cap_keep(), cap_share2(), cap_presence_live()]);
        assert_eq!(
            hello_tags([board].into_iter(), &RELAY_ONLY),
            vec![board, cap_mesh(), cap_relay_only(), cap_keep(), cap_share2(), cap_presence_live()]
        );
    }

    #[test]
    fn presence_live_respects_capability_and_size_limit() {
        let base = Presence {
            user: UserInfo { user_id: "u".into(), name: "A".into(), color: [1, 2, 3] },
            cursor: Some([5.0, 6.0]),
            drag_rect: None,
            selection: vec!["i1".into()],
            viewport: [0.0, 0.0, 800.0, 600.0],
            live: vec![1, 2, 3],
        };
        assert!(matches!(
            build_presence_ctrl(true, "b".into(), &base),
            Ctrl::PresenceLive { ref live, .. } if live == &[1, 2, 3]
        ));
        assert!(
            matches!(build_presence_ctrl(false, "b".into(), &base), Ctrl::Presence { .. }),
            "old peer without CAP_PRESENCE_LIVE receives v1 Ctrl::Presence"
        );
        let idle = Presence { live: vec![], ..base.clone() };
        assert!(matches!(build_presence_ctrl(true, "b".into(), &idle), Ctrl::Presence { .. }));
        let huge = Presence { live: vec![0; MAX_LIVE_PRESENCE_BYTES + 1], ..base };
        assert!(matches!(build_presence_ctrl(true, "b".into(), &huge), Ctrl::Presence { .. }));
        assert!(accepts_presence_live(true, MAX_LIVE_PRESENCE_BYTES));
        assert!(!accepts_presence_live(true, MAX_LIVE_PRESENCE_BYTES + 1));
        assert!(!accepts_presence_live(false, 16));
    }

    #[test]
    fn flush_board_presence_handles_mixed_live_caps_and_heartbeat() {
        let t0 = Instant::now();
        let policy = mesh::Policy { enabled: true, native_pairs: false, relay_only: false };
        let live_presence = Presence {
            user: UserInfo { user_id: "me".into(), name: "Me".into(), color: [1, 2, 3] },
            cursor: Some([10.0, 20.0]),
            drag_rect: None,
            selection: vec!["r1".into()],
            viewport: [0.0, 0.0, 800.0, 600.0],
            live: vec![1, 9, 8],
        };
        let mut board = Board {
            tag: board_tag("b1"),
            version: vec![1],
            comments_version: None,
            presence: Some(live_presence.clone()),
            presence_dirty: true,
            ticket_peers: HashSet::new(),
            members_first: false,
        };
        let (cap_tx, mut cap_rx) = mpsc::unbounded_channel();
        let (old_tx, mut old_rx) = mpsc::unbounded_channel();
        let views = HashMap::new();
        let mut cap_sent = HashMap::new();
        let mut old_sent = HashMap::new();

        let run = |now: Instant,
                   board: &mut Board,
                   cap_sent: &mut HashMap<String, (Instant, Presence)>,
                   old_sent: &mut HashMap<String, (Instant, Presence)>| {
            flush_board_presence(
                now,
                "b1",
                board,
                &policy,
                [
                    PresencePeer { live_cap: true, views: &views, presence_sent: cap_sent, out: &cap_tx },
                    PresencePeer { live_cap: false, views: &views, presence_sent: old_sent, out: &old_tx },
                ],
            );
        };

        // Initial flush sends PresenceLive to live_cap peer and v1 Presence to legacy peer, clearing dirty.
        run(t0, &mut board, &mut cap_sent, &mut old_sent);
        assert!(!board.presence_dirty);
        assert!(matches!(cap_rx.try_recv().unwrap(), Ctrl::PresenceLive { ref live, .. } if live == &[1, 9, 8]));
        assert!(matches!(old_rx.try_recv().unwrap(), Ctrl::Presence { .. }));

        // Before LIVE_HEARTBEAT (1 s): unchanged presence emits nothing to either peer.
        run(t0 + Duration::from_secs(1), &mut board, &mut cap_sent, &mut old_sent);
        assert!(cap_rx.try_recv().is_err());
        assert!(old_rx.try_recv().is_err());

        // At LIVE_HEARTBEAT (2 s) with presence_dirty == false: live_cap peer receives heartbeat; legacy stays quiet.
        run(t0 + LIVE_HEARTBEAT, &mut board, &mut cap_sent, &mut old_sent);
        assert!(matches!(cap_rx.try_recv().unwrap(), Ctrl::PresenceLive { ref live, .. } if live == &[1, 9, 8]));
        assert!(old_rx.try_recv().is_err());

        // Idle presence clears live and emits v1 Ctrl::Presence to both peers, with no further heartbeats.
        board.presence = Some(Presence { live: Vec::new(), ..live_presence });
        board.presence_dirty = true;
        let t_idle = t0 + LIVE_HEARTBEAT + Duration::from_secs(1);
        run(t_idle, &mut board, &mut cap_sent, &mut old_sent);
        assert!(matches!(cap_rx.try_recv().unwrap(), Ctrl::Presence { .. }));
        assert!(matches!(old_rx.try_recv().unwrap(), Ctrl::Presence { .. }));
        run(t_idle + LIVE_HEARTBEAT + Duration::from_secs(1), &mut board, &mut cap_sent, &mut old_sent);
        assert!(cap_rx.try_recv().is_err());
        assert!(old_rx.try_recv().is_err());
    }

    #[test]
    fn ctrl_keep_requires_cap_keep_and_board_confirmation() {
        assert_eq!(cap_keep(), mesh::cap_tag("keep-1"));
        assert!(can_send_keep(true, true));
        assert!(!can_send_keep(false, true), "old peer without CAP_KEEP never receives Ctrl::Keep");
        assert!(!can_send_keep(true, false), "unconfirmed peer never receives Ctrl::Keep");
        assert!(!can_send_keep(false, false));

        assert!(accepts_keep(true, 128));
        assert!(accepts_keep(true, ref_keep::MAX_RECORD_BYTES));
        assert!(!accepts_keep(true, ref_keep::MAX_RECORD_BYTES + 1));
        assert!(!accepts_keep(false, 128), "Ctrl::Keep from an unconfirmed peer emits nothing");
    }

    #[test]
    fn peers_goes_only_to_a_peer_that_showed_the_capability() {
        let t0 = Instant::now();
        let now = t0 + Duration::from_secs(3);
        let settled = |cap: bool| {
            let mut m = PeerMesh { cap, ..Default::default() };
            m.confirmed_at.insert("b1".into(), t0);
            m.has_version.insert("b1".into());
            m
        };
        let (old, new, other) = (settled(false), settled(true), settled(true));
        assert!(confirmed_view(&key(1), &PeerMesh::default(), "b1", false).is_none());
        let all: Vec<mesh::Confirmed> = [(1, &old), (2, &new), (3, &other)]
            .into_iter()
            .map(|(n, m)| confirmed_view(&key(n), m, "b1", false).unwrap())
            .collect();
        assert_eq!(mesh::advert(&all[0], &all, now), None);
        let list = mesh::advert(&all[1], &all, now).unwrap();
        assert_eq!(list.iter().map(|e| e.id).collect::<Vec<_>>(), vec![*key(3).as_bytes()]);
        // a ticket peer gets no list either
        let member = confirmed_view(&key(2), &new, "b1", true).unwrap();
        assert_eq!(mesh::advert(&member, &all, now), None);
    }

    #[test]
    fn one_pass_never_queues_more_mesh_dials_than_the_cap() {
        let now = Instant::now();
        let ids: Vec<mesh::Id> = (1..=64).map(|n| *key(n).as_bytes()).collect();
        let allowed: HashSet<String> = (1..=64).map(|n| key(n).to_string()).collect();
        let gate = MeshGate { me: [0; 32], now, policy: &RELAY_ONLY, allowed: Some(&allowed), version_empty: false };
        let listed = |n: usize| -> Vec<PeerEntry> { ids[..n].iter().map(|id| PeerEntry { id: *id, flags: 0 }).collect() };
        let none = HashSet::new();
        let set = |r: std::ops::Range<usize>| -> HashSet<mesh::Id> { ids[r].iter().copied().collect() };
        let walk = |listed: &[PeerEntry],
                    confirmed: &HashSet<mesh::Id>,
                    connected: &HashSet<mesh::Id>,
                    dialing: &HashSet<mesh::Id>,
                    ticket: &HashSet<mesh::Id>| {
            let sets = MeshSets { confirmed, connected, dialing, ticket };
            mesh_walk(&gate, listed, sets, &mut HashMap::new(), |_| true)
        };
        assert_eq!(walk(&listed(40), &none, &none, &none, &none).len(), mesh::MESH_MAX);
        // 10 confirmed (not listed here) + 4 listed in flight leave room for 2
        assert_eq!(walk(&listed(40), &set(50..60), &set(50..60), &set(0..4), &none).len(), 2);
        assert!(walk(&listed(64), &none, &none, &set(0..16), &none).is_empty());
        let picks = walk(&listed(3), &none, &none, &none, &set(0..1));
        assert_eq!(picks.len(), 2);
        assert!(!picks.contains(&ids[0]));
        // 16 dials just connected and not confirmed yet (the `Join` round trip) still count
        assert!(walk(&listed(40), &none, &set(0..16), &none, &none).is_empty());
        // a connected peer that is also confirmed counts once
        assert_eq!(walk(&listed(40), &set(0..4), &set(0..8), &none, &none).len(), 8);
    }

    #[test]
    fn a_blob_source_must_be_a_member_while_one_is_connected_until_the_wait_is_over() {
        // Spec §11 order: LAN peer > keeper > member > guest (after BLOB_MEMBER_WAIT when members_first).
        let (lan, keeper, member, guest) =
            ((1, BlobTier::Lan, 0), (2, BlobTier::Keeper, 0), (3, BlobTier::Member, 0), (4, BlobTier::Guest, 0));
        let after = Some(mesh::BLOB_MEMBER_WAIT);
        assert_eq!(pick_blob_source(true, &[guest], None), BlobPick::Hold);
        assert_eq!(pick_blob_source(true, &[guest], after), BlobPick::From(4));
        assert_eq!(pick_blob_source(false, &[guest], None), BlobPick::From(4));
        // Full preference order regardless of slice order.
        assert_eq!(pick_blob_source(true, &[guest, member, keeper, lan], None), BlobPick::From(1));
        assert_eq!(pick_blob_source(true, &[guest, member, keeper], None), BlobPick::From(2));
        assert_eq!(pick_blob_source(true, &[guest, member], None), BlobPick::From(3));
        assert_eq!(pick_blob_source::<u8>(true, &[], after), BlobPick::Nothing);
        // Two guests have it: no wait, and the free one is asked.
        assert_eq!(pick_blob_source(true, &[(4, BlobTier::Guest, 1), (5, BlobTier::Guest, 0)], None), BlobPick::From(5));
        // The owner is busy: the guests who have it help. Once everybody is busy it waits for a free place.
        assert_eq!(pick_blob_source(true, &[(3, BlobTier::Member, 1), guest], None), BlobPick::From(4));
        assert_eq!(pick_blob_source(true, &[(3, BlobTier::Member, 1), (4, BlobTier::Guest, 1)], None), BlobPick::From(3));
        assert_eq!(pick_blob_source(true, &[(3, BlobTier::Member, 8), (4, BlobTier::Guest, 3)], None), BlobPick::Nothing);
        assert_eq!(pick_blob_source(true, &[(2, BlobTier::Keeper, crate::MAX_KEEPER_BLOBS), member], None), BlobPick::From(3));
    }

    /// One owner, four people opening the board together, every file the same size: with one order for all the owner
    /// sends everything four times; asking in different orders and from one another it sends little more than once.
    #[test]
    fn people_opening_a_board_together_take_the_load_off_its_owner() {
        let files: Vec<String> = (0..60).map(|i| blake3::hash(&[i as u8]).to_hex().to_string()).collect();
        let ids: Vec<EndpointId> = (1..=4u8).map(|i| iroh::SecretKey::from_bytes(&[i; 32]).public()).collect();
        let sent_by_owner = |spread: bool| {
            let mut have: Vec<HashSet<&str>> = vec![HashSet::new(); 4];
            let (mut sent, mut rounds) = (0, 0);
            while have.iter().any(|h| h.len() < files.len()) {
                rounds += 1;
                assert!(rounds < 1000);
                let mut got = Vec::new();
                for (me, id) in ids.iter().enumerate() {
                    let mut order: Vec<&str> = files.iter().map(String::as_str).filter(|f| !have[me].contains(f)).collect();
                    if spread { order.sort_by_key(|f| spread_order(id, f)); }
                    let mut busy = [0usize; 5];
                    for f in order {
                        let mut sources = vec![(4usize, BlobTier::Member, busy[4])];
                        sources.extend((0..4).filter(|o| *o != me && have[*o].contains(f)).map(|o| (o, BlobTier::Guest, busy[o])));
                        if let BlobPick::From(from) = pick_blob_source(true, &sources, None) {
                            busy[from] += 1;
                            sent += usize::from(from == 4);
                            got.push((me, f));
                        }
                    }
                }
                for (me, f) in got { have[me].insert(f); }
            }
            (sent, rounds)
        };
        let (alone, together) = (sent_by_owner(false), sent_by_owner(true));
        assert!(together.0 * 10 <= alone.0 * 7 && together.1 <= alone.1, "{alone:?} {together:?}");
        eprintln!("owner sends {} files in {} rounds in one order, {} in {} when spread", alone.0, alone.1, together.0, together.1);
    }

    #[test]
    fn a_blob_wait_ends_when_its_sources_are_gone() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(1);
        assert_eq!(blob_hold(None, &BlobPick::<()>::Hold, t0), Some(t0));
        assert_eq!(blob_hold(Some(t0), &BlobPick::<()>::Hold, later), Some(t0));
        assert_eq!(blob_hold(Some(t0), &BlobPick::From(()), later), None);
        // no source at all: the wait starts again when a guest source shows up
        assert_eq!(blob_hold(Some(t0), &BlobPick::<()>::Nothing, later), None);
    }

    #[test]
    fn a_promoted_guest_gets_its_list_withdrawn_once() {
        let t0 = Instant::now();
        let mut m = PeerMesh { cap: true, ..Default::default() };
        m.confirmed_at.insert("b1".into(), t0);
        m.has_version.insert("b1".into());
        let guest = confirmed_view(&key(1), &m, "b1", false).unwrap();
        let promoted = confirmed_view(&key(1), &m, "b1", true).unwrap();
        let list = vec![PeerEntry { id: *key(2).as_bytes(), flags: 0 }];
        // a changed list goes out, an unchanged one does not
        assert_eq!(next_list(Some(list.clone()), None, &guest), (Some(list.clone()), Some(list.clone())));
        assert_eq!(next_list(Some(list.clone()), Some(&list), &guest), (None, Some(list.clone())));
        // promoted after a list: the withdrawal names the recipient itself, once
        let withdraw = vec![PeerEntry { id: *key(1).as_bytes(), flags: 0 }];
        assert_eq!(next_list(None, Some(&list), &promoted), (Some(withdraw), None));
        assert_eq!(next_list(None, None, &promoted), (None, None));
        // not a recipient for another reason (e.g. not settled): nothing to withdraw
        assert_eq!(next_list(None, Some(&list), &guest), (None, None));
    }

    #[test]
    fn a_full_peer_list_replaces_the_ticket_peers_and_an_empty_one_keeps_them() {
        let id = |n: u8| iroh::SecretKey::from_bytes(&[n; 32]).public();
        let (owner, demoted) = (id(1), id(2));
        let before: HashSet<EndpointId> = [owner, demoted].into();
        // a record demoted the second member device: the core's next join lists only the owner
        assert_eq!(next_ticket_peers(&before, [owner].into()), HashSet::from([owner])); // typed: rkyv (via webrtc) adds a second PartialEq impl
        // a version refresh (no peers) keeps the set
        assert_eq!(next_ticket_peers(&before, HashSet::new()), before);
    }

    #[test]
    fn a_list_counts_only_from_a_confirmed_ticket_peer_with_mesh_on() {
        assert!(accepts_list(true, true, true));
        assert!(!accepts_list(false, true, true));
        assert!(!accepts_list(true, false, true));
        assert!(!accepts_list(true, true, false));
    }

    #[test]
    fn mesh_off_has_no_crowd_gap() {
        let on = mesh::Policy { enabled: true, native_pairs: false, relay_only: false };
        let off = mesh::Policy { enabled: false, ..on };
        assert_eq!(crowd_gap(&on, 20), lod::crowd_gap(20));
        assert_eq!(crowd_gap(&off, 20), Duration::ZERO);
    }

    #[test]
    fn version_refresh_goes_to_members_only_on_a_leaf() {
        assert!(gets_version_refresh(true, true));
        assert!(!gets_version_refresh(true, false));
        assert!(gets_version_refresh(false, false));
        assert!(gets_version_refresh(false, true));
    }

    #[test]
    fn when_the_last_member_leaves_every_peer_gets_the_version() {
        assert_eq!(catch_up(true, false, false), CatchUp::SendVersion);
        assert_eq!(catch_up(true, false, true), CatchUp::AskAgain);
        for version_empty in [false, true] {
            assert_eq!(catch_up(true, true, version_empty), CatchUp::Nothing);
            assert_eq!(catch_up(false, true, version_empty), CatchUp::Nothing);
            assert_eq!(catch_up(false, false, version_empty), CatchUp::Nothing);
        }
    }

    #[test]
    fn a_peer_without_a_shared_board_is_closed_after_the_linger() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // never confirmed (waiting for approval): never idle
        assert_eq!(idle_step(mesh::idle(true, false, 0, false), None, at(10_000)), IdleStep::Active);
        // confirmed, then left: wait, close after the linger, not before
        let idle = mesh::idle(true, true, 0, false);
        assert_eq!(idle_step(idle, None, t0), IdleStep::Waiting(t0));
        assert_eq!(idle_step(idle, Some(t0), at(1_999)), IdleStep::Waiting(t0));
        assert_eq!(idle_step(idle, Some(t0), at(2_000)), IdleStep::Close);
        // confirmed again in between: the wait is cleared
        assert_eq!(idle_step(mesh::idle(true, true, 1, false), Some(t0), at(2_000)), IdleStep::Active);
        // a ticket peer is never closed
        assert_eq!(idle_step(mesh::idle(true, true, 0, true), Some(t0), at(60_000)), IdleStep::Active);
    }

    #[test]
    fn plan_join_notifies_confirmed_peers_even_when_peers_supplied() {
        // Already joined, version changed, no peers -> notify confirmed peers and take fast return.
        assert_eq!(
            plan_join(true, b"v1", b"v2", false),
            JoinPlan { notify_confirmed: true, refetch: false, fast_return: true }
        );
        // Already joined, version changed, with dial peers -> still notify confirmed peers,
        // and do NOT fast-return so the new peers are dialed.
        assert_eq!(
            plan_join(true, b"v1", b"v2", true),
            JoinPlan { notify_confirmed: true, refetch: false, fast_return: false }
        );
        // Already joined, same version -> no redundant version notification.
        assert_eq!(
            plan_join(true, b"v1", b"v1", true),
            JoinPlan { notify_confirmed: false, refetch: false, fast_return: false }
        );
        // Already joined, empty version -> refetch snapshot.
        assert_eq!(
            plan_join(true, b"v1", b"", false),
            JoinPlan { notify_confirmed: false, refetch: true, fast_return: false }
        );
        // First join -> normal full join path.
        assert_eq!(
            plan_join(false, b"", b"v1", true),
            JoinPlan { notify_confirmed: false, refetch: false, fast_return: false }
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn ctrl_keep_wiring_respects_cap_keep_confirmation_and_size_limit() {
        use crate::{BlobStore, SyncConfig, start_without_beacon};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TmpStore(PathBuf);
        impl BlobStore for TmpStore {
            fn path(&self, board: &str, hash: &str) -> PathBuf {
                self.0.join(board).join(hash)
            }
            fn has(&self, board: &str, hash: &str) -> bool {
                self.path(board, hash).is_file()
            }
        }
        fn make_cfg(tag: &str) -> SyncConfig {
            static N: AtomicUsize = AtomicUsize::new(0);
            let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("ref-sync-keep-wire-{tag}-{ts}-{}", N.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&dir).unwrap();
            SyncConfig {
                key_path: dir.join("key"),
                relay_url: None,
                user: UserInfo { user_id: tag.into(), name: tag.into(), color: [1, 2, 3] },
                blobs: Arc::new(TmpStore(dir.join("blobs"))),
            }
        }
        fn wait_for<T>(rx: &std::sync::mpsc::Receiver<SyncEvent>, label: &str, f: impl Fn(&SyncEvent) -> Option<T>) -> T {
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
                if let Ok(e) = rx.recv_timeout(left)
                    && let Some(v) = f(&e)
                {
                    return v;
                }
            }
            panic!("expected SyncEvent timed out: {label}");
        }

        let board = "board-keep-wire";
        let (a, rx_a) = start_without_beacon(make_cfg("a")).unwrap();
        let (b, rx_b) = start_without_beacon(make_cfg("b")).unwrap();

        // Raw legacy peer on e18ref/2 that does NOT advertise CAP_KEEP.
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let legacy_ep = rt.block_on(async {
            Endpoint::builder(iroh::endpoint::presets::Minimal).alpns(vec![crate::ALPN.to_vec()]).bind().await.unwrap()
        });
        let legacy_id = legacy_ep.id().to_string();
        let legacy_port = legacy_ep.bound_sockets()[0].port();
        let legacy_ticket = crate::encode_ticket(
            &EndpointAddr::new(legacy_ep.id()).with_ip_addr(SocketAddr::from(([127, 0, 0, 1], legacy_port))),
        );

        let (legacy_done_tx, legacy_done_rx) = std::sync::mpsc::channel::<Vec<Ctrl>>();
        let legacy_ep_srv = legacy_ep.clone();
        let legacy_task = rt.spawn(async move {
            let conn = legacy_ep_srv.accept().await.unwrap().accept().unwrap().await.unwrap();
            let mut s_out = conn.open_uni().await.unwrap();
            let mut s_in = conn.accept_uni().await.unwrap();

            // Verify A advertised CAP_KEEP in its Hello.
            let hello = wire::read::<Ctrl>(&mut s_in).await.unwrap();
            match hello {
                Ctrl::Hello { tags, .. } => assert!(tags.contains(&cap_keep()), "Hello must carry CAP_KEEP"),
                other => panic!("expected Hello, got {other:?}"),
            }

            // Reply with Hello WITHOUT CAP_KEEP, then send an unconfirmed Ctrl::Keep before Join.
            wire::write(
                &mut s_out,
                &Ctrl::Hello {
                    user: UserInfo { user_id: "legacy".into(), name: "Legacy".into(), color: [9, 9, 9] },
                    tags: vec![board_tag(board)],
                },
            )
            .await
            .unwrap();
            wire::write(&mut s_out, &Ctrl::Keep { board: board.into(), bytes: b"unconfirmed-keep".to_vec() })
                .await
                .unwrap();
            // Now confirm on the board and send a Doc marker so A can prove the earlier Keep was dropped.
            wire::write(&mut s_out, &Ctrl::Join { board: board.into(), version: vec![1] }).await.unwrap();
            wire::write(&mut s_out, &Ctrl::Doc { board: board.into(), bytes: b"after-unconfirmed".to_vec() })
                .await
                .unwrap();

            // Read frames from A until the marker Doc arrives; no Ctrl::Keep may precede it.
            let mut seen = Vec::new();
            while let Ok(ctrl) = wire::read::<Ctrl>(&mut s_in).await {
                let done = matches!(&ctrl, Ctrl::Doc { bytes, .. } if bytes == b"legacy-marker");
                seen.push(ctrl);
                if done {
                    break;
                }
            }
            let _ = legacy_done_tx.send(seen);
        });

        // Connect A -> B while B is NOT yet allowed (unconfirmed on A), plus A -> legacy.
        a.set_allowed(board, Some(vec![legacy_id.clone()]));
        b.join(board, vec![1], vec![]);
        a.join(board, vec![1], vec![b.ticket(), legacy_ticket]);

        // Wait until B is seen (connected, unconfirmed) and legacy's post-unconfirmed Doc arrives.
        let (mut saw_b_seen, mut saw_legacy_doc) = (false, false);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while (!saw_b_seen || !saw_legacy_doc) && std::time::Instant::now() < deadline {
            if let Ok(e) = rx_a.recv_timeout(Duration::from_millis(200)) {
                match e {
                    SyncEvent::PeerSeen { board: bd, node } if bd == board && node == b.node_id() => {
                        saw_b_seen = true;
                    }
                    SyncEvent::KeepRecord { node, .. } if node == legacy_id => {
                        panic!("Ctrl::Keep from an unconfirmed peer must not emit KeepRecord");
                    }
                    SyncEvent::DocUpdate { board: bd, node, bytes }
                        if bd == board && node == legacy_id && bytes == b"after-unconfirmed" =>
                    {
                        saw_legacy_doc = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_b_seen, "expected PeerSeen for unconfirmed peer B");
        assert!(saw_legacy_doc, "expected DocUpdate from legacy peer");

        // Send Keep while B is unconfirmed and legacy lacks CAP_KEEP.
        a.send_keep(board, b"must-not-deliver-yet".to_vec());

        // Now admit B so B becomes confirmed with CAP_KEEP.
        a.set_allowed(board, None);
        wait_for(&rx_a, "A confirms B", |e| {
            matches!(e, SyncEvent::PeerUp { board: bd, node, .. } if bd == board && node == &b.node_id()).then_some(())
        });
        wait_for(&rx_b, "B confirms A", |e| {
            matches!(e, SyncEvent::PeerUp { board: bd, node, .. } if bd == board && node == &a.node_id()).then_some(())
        });
        // Both run on this machine: the reported path is a local one, never the relay.
        let path = wait_for(&rx_b, "B learns the path to A", |e| match e {
            SyncEvent::PeerPath { board: bd, node, path } if bd == board && node == &a.node_id() => Some(*path),
            _ => None,
        });
        assert_eq!(path, PeerPath::Lan);

        // Oversized Keep is dropped on send; valid Keep reaches B (and NOT legacy); marker finishes legacy.
        a.send_keep(board, vec![0xee; ref_keep::MAX_RECORD_BYTES + 1]);
        a.send_keep(board, b"valid-keep".to_vec());
        a.send_doc(board, b"legacy-marker".to_vec());

        let got = wait_for(&rx_b, "B gets Keep", |e| match e {
            SyncEvent::KeepRecord { board: bd, node, bytes } if bd == board && node == &a.node_id() => Some(bytes.clone()),
            _ => None,
        });
        assert_eq!(got, b"valid-keep", "only the valid Keep after confirmation should arrive on B");

        let legacy_frames = legacy_done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            !legacy_frames.iter().any(|c| matches!(c, Ctrl::Keep { .. })),
            "peer without CAP_KEEP must never receive Ctrl::Keep: {legacy_frames:?}"
        );

        a.shutdown();
        b.shutdown();
        legacy_task.abort();
        rt.block_on(legacy_ep.close());
    }

    #[cfg(not(target_arch = "wasm32"))]
    struct NullBlobIo;

    #[cfg(not(target_arch = "wasm32"))]
    impl BlobIo for NullBlobIo {
        fn has(&self, _board: &str, _hash: &str) -> bool {
            false
        }
        fn open_sink(&self, _board: &str, _hash: &str, _offset: u64, _total: u64) -> crate::BoxFuture<'static, anyhow::Result<Box<dyn crate::BlobSink>>> {
            Box::pin(async { Err(anyhow::anyhow!("not implemented")) })
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    struct NodeHarness {
        rt: tokio::runtime::Runtime,
        node: Node,
        events_rx: std::sync::mpsc::Receiver<SyncEvent>,
        relay_ops_rx: mpsc::UnboundedReceiver<RelayOp>,
        wakes: Arc<std::sync::atomic::AtomicUsize>,
        peer_ep: Endpoint,
        _peer_conn: Connection,
        peer_id: EndpointId,
        peer_sid: usize,
        peer_out_rx: mpsc::UnboundedReceiver<Ctrl>,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl NodeHarness {
        fn new(relay_url: Option<&str>, lan: bool) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};

            let default_relay = BoardRelay::parse(relay_url).unwrap();
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            let (ep_a, ep_b, conn_a, conn_b) = rt.block_on(async {
                let ep_a = Endpoint::builder(iroh::endpoint::presets::Minimal)
                    .relay_mode(iroh::RelayMode::Custom(iroh::RelayMap::empty()))
                    .alpns(vec![crate::ALPN.to_vec()])
                    .bind()
                    .await
                    .unwrap();
                let ep_b = Endpoint::builder(iroh::endpoint::presets::Minimal)
                    .relay_mode(iroh::RelayMode::Custom(iroh::RelayMap::empty()))
                    .alpns(vec![crate::ALPN.to_vec()])
                    .bind()
                    .await
                    .unwrap();
                let port = ep_b.bound_sockets()[0].port();
                let addr_b = EndpointAddr::new(ep_b.id()).with_ip_addr(SocketAddr::from(([127, 0, 0, 1], port)));
                let accept = tokio::spawn({
                    let ep_b = ep_b.clone();
                    async move { ep_b.accept().await.unwrap().accept().unwrap().await.unwrap() }
                });
                let conn_a = ep_a.connect(addr_b, crate::ALPN).await.unwrap();
                let conn_b = accept.await.unwrap();
                (ep_a, ep_b, conn_a, conn_b)
            });
            let (etx, events_rx) = std::sync::mpsc::channel();
            let events = Events::new_std(etx);
            let wakes = Arc::new(AtomicUsize::new(0));
            {
                let wakes = wakes.clone();
                events.set_wake(Arc::new(move || {
                    wakes.fetch_add(1, Ordering::Relaxed);
                }));
            }
            let (tx, _rx) = mpsc::unbounded_channel();
            let (relay_ops_tx, relay_ops_rx) = mpsc::unbounded_channel();
            let ep_slot = EpSlot::new(&ep_a, None, default_relay.clone());
            let watch_relay = relay_url.is_some();
            let mut node = Node {
                me: ep_a.id(),
                ep: ep_a,
                ep_slot,
                ep_gen: 0,
                relay_online: false,
                relay_ever_online: false,
                stopping: false,
                relay_disconnected_since: watch_relay.then(Instant::now),
                ep_bound_at: Instant::now(),
                last_rebind: None,
                rebinding: false,
                relays: RelayBook::from_default(&default_relay),
                relay_ops: relay_ops_tx,
                relay_watched: watch_relay,
                n0_lookup: matches!(default_relay, BoardRelay::N0),
                n0_ready: matches!(default_relay, BoardRelay::N0),
                cfg: NodeConfig {
                    relay_url: relay_url.map(str::to_owned),
                    default_relay,
                    user: UserInfo { user_id: "me".into(), name: "Me".into(), color: [1, 2, 3] },
                    blobs: Arc::new(NullBlobIo),
                    policy: BlobPolicy::All,
                    serve: true,
                    announced_only: false,
                    max_serves: None,
                },
                events,
                tx,
                beacon: None,
                boards: HashMap::new(),
                allowed: HashMap::new(),
                haves: HashMap::new(),
                wants: HashMap::new(),
                priority: HashMap::new(),
                priority_order: Vec::new(),
                peers: HashMap::new(),
                known: HashMap::new(),
                dialing: HashSet::new(),
                fetching: HashMap::new(),
                failed: HashMap::new(),
                serve_limit: None,
                policy: mesh::Policy { enabled: true, native_pairs: false, relay_only: false },
                mesh: mesh::Lists::default(),
                mesh_waiting: HashMap::new(),
                blob_held: HashMap::new(),
                keeper: KeeperClient::default(),
                rtc: rtc::Rtc::new(None),
            };
            let peer_id = conn_a.remote_id();
            let peer_sid = conn_a.stable_id();
            let (peer_out_tx, peer_out_rx) = mpsc::unbounded_channel();
            node.peers.insert(
                peer_id,
                Peer {
                    conn: conn_a,
                    sid: peer_sid,
                    outgoing: true,
                    out: peer_out_tx,
                    user: None,
                    tags: HashSet::new(),
                    seen_boards: HashSet::new(),
                    sent_join: HashSet::new(),
                    sent_comments_join: HashSet::new(),
                    boards: HashSet::new(),
                    haves: HashMap::new(),
                    views: HashMap::new(),
                    presence_sent: HashMap::new(),
                    mesh: PeerMesh::default(),
                    keep_cap: true,
                    share2_cap: true,
                    live_cap: true,
                    lan,
                    path_sent: HashMap::new(),
                },
            );
            Self { rt, node, events_rx, relay_ops_rx, wakes, peer_ep: ep_b, _peer_conn: conn_b, peer_id, peer_sid, peer_out_rx }
        }

        fn drain_events(&self) -> Vec<SyncEvent> {
            let mut out = Vec::new();
            while let Ok(e) = self.events_rx.try_recv() {
                out.push(e);
            }
            out
        }

        fn drain_ctrl(&mut self) -> Vec<Ctrl> {
            let mut out = Vec::new();
            while let Ok(c) = self.peer_out_rx.try_recv() {
                out.push(c);
            }
            out
        }

        fn drain_relay_ops(&mut self) -> Vec<RelayOp> {
            let mut out = Vec::new();
            while let Ok(op) = self.relay_ops_rx.try_recv() {
                out.push(op);
            }
            out
        }

        fn may_serve(&mut self, board: &str, hash: &str) -> bool {
            let (reply, mut rx) = oneshot::channel();
            self.node.handle(Msg::MayServe { id: self.peer_id, board: board.into(), hash: hash.into(), reply });
            rx.try_recv().expect("MayServe replies synchronously")
        }

        fn shutdown(self) {
            let ep_a = self.node.ep.clone();
            let ep_b = self.peer_ep.clone();
            self.rt.block_on(async move {
                let _ = rt::timeout(Duration::from_millis(200), async {
                    ep_a.close().await;
                    ep_b.close().await;
                })
                .await;
            });
            self.rt.shutdown_background();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn node_lan_only_path_gating_and_policy_transitions() {
        let mut h = NodeHarness::new(None, false);
        let rt_handle = h.rt.handle().clone();
        let _rt = rt_handle.enter();
        let id = h.peer_id;
        let sid = h.peer_sid;
        let node_str = id.to_string();

        // Join an internet board (`b_net`) and a LAN-only board (`b_lan`, initially unadmitted).
        h.node.ep_slot.policies.lock().unwrap().set("b_net", BoardRelay::N0);
        h.node.ep_slot.policies.lock().unwrap().set("b_lan", BoardRelay::LanOnly);
        h.node.handle(Msg::Cmd(Command::Allowed("b_lan".into(), Some(vec![]))));
        h.node.handle(Msg::Cmd(Command::Join { board: "b_net".into(), version: vec![1], peers: vec![] }));
        h.node.handle(Msg::Cmd(Command::Join { board: "b_lan".into(), version: vec![1], peers: vec![] }));
        let greetings = h.drain_ctrl();
        assert!(greetings.iter().any(|c| matches!(c, Ctrl::Hello { tags, .. } if tags.contains(&board_tag("b_net")))));
        assert!(!greetings.iter().any(|c| matches!(c, Ctrl::Hello { tags, .. } if tags.contains(&board_tag("b_lan")))));
        h.drain_events();

        // A public UDP path appears after hole punching. Even an older peer advertising both
        // board tags can only see and join the internet board.
        let wan_addr = TransportAddr::Ip("203.0.113.1:54780".parse().unwrap());
        h.node.handle(Msg::Paths { id, sid, lan: board_policy::is_lan_addr(&wan_addr) });
        h.node.handle(Msg::Frame {
            id,
            sid,
            ctrl: Ctrl::Hello {
                user: UserInfo { user_id: "p".into(), name: "Peer".into(), color: [4, 5, 6] },
                tags: vec![board_tag("b_net"), board_tag("b_lan"), cap_keep()],
            },
        });
        let events = h.drain_events();
        assert!(events.contains(&SyncEvent::PeerSeen { board: "b_net".into(), node: node_str.clone() }));
        assert!(!events.iter().any(|e| matches!(e, SyncEvent::PeerSeen { board, .. } if board == "b_lan")));
        let ctrls = h.drain_ctrl();
        assert!(ctrls.iter().any(|c| matches!(c, Ctrl::Join { board, .. } if board == "b_net")));
        assert!(!ctrls.iter().any(|c| matches!(c, Ctrl::Join { board, .. } if board == "b_lan")));

        // Even after admitting the peer, the WAN path cannot join or exchange LAN-only data.
        h.node.handle(Msg::Cmd(Command::Allowed("b_lan".into(), None)));
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Join { board: "b_lan".into(), version: vec![1] } });
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Join { board: "b_net".into(), version: vec![1] } });
        assert!(h.node.confirmed(&id, "b_net"));
        assert!(!h.node.confirmed(&id, "b_lan"));
        h.drain_events();
        h.drain_ctrl();

        // Doc, Access, Have, Keep, Datagram and MayServe work on `b_net` and are blocked on `b_lan`.
        let blob_hash = self::h('a');
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Doc { board: "b_net".into(), bytes: b"ok".to_vec() } });
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Doc { board: "b_lan".into(), bytes: b"no".to_vec() } });
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Access { board: "b_net".into(), bytes: b"ok".to_vec() } });
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Access { board: "b_lan".into(), bytes: b"no".to_vec() } });
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Have { board: "b_net".into(), hashes: vec![blob_hash.clone()] } });
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Have { board: "b_lan".into(), hashes: vec![blob_hash.clone()] } });
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Keep { board: "b_net".into(), bytes: b"k".to_vec() } });
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Keep { board: "b_lan".into(), bytes: b"k".to_vec() } });
        let live_frame = |board: &str| {
            let tag = board_tag(board);
            vec![0x18, tag[0], tag[1], 0, 1, 0]
        };
        h.node.handle(Msg::Datagram { id, sid, bytes: live_frame("b_net") });
        h.node.handle(Msg::Datagram { id, sid, bytes: live_frame("b_lan") });
        let evs = h.drain_events();
        assert!(evs.iter().any(|e| matches!(e, SyncEvent::DocUpdate { board, .. } if board == "b_net")));
        assert!(evs.iter().any(|e| matches!(e, SyncEvent::Access { board, .. } if board == "b_net")));
        assert!(evs.iter().any(|e| matches!(e, SyncEvent::KeepRecord { board, .. } if board == "b_net")));
        assert!(evs.iter().any(|e| matches!(e, SyncEvent::LiveFrame { board, .. } if board == "b_net")));
        assert!(!evs.iter().any(|e| matches!(
            e,
            SyncEvent::DocUpdate { board, .. }
                | SyncEvent::Access { board, .. }
                | SyncEvent::KeepRecord { board, .. }
                | SyncEvent::LiveFrame { board, .. }
                if board == "b_lan"
        )));
        assert!(h.node.peers[&id].haves.get("b_net").is_some_and(|set| set.contains(&blob_hash)));
        assert!(!h.node.peers[&id].haves.contains_key("b_lan"));
        assert!(h.may_serve("b_net", &blob_hash));
        assert!(!h.may_serve("b_lan", &blob_hash));
        for board in ["b_net", "b_lan"] {
            h.node.handle(Msg::Cmd(Command::Doc { board: board.into(), bytes: vec![1], to: None }));
        }
        let docs = h.drain_ctrl();
        assert!(docs.iter().any(|c| matches!(c, Ctrl::Doc { board, .. } if board == "b_net")));
        assert!(!docs.iter().any(|c| matches!(c, Ctrl::Doc { board, .. } if board == "b_lan")));

        // A local path appears while the peer is unadmitted. Advertise the tag and report it to
        // the access layer. If the path disappears before approval, report the disconnect.
        h.node.handle(Msg::Cmd(Command::Allowed("b_lan".into(), Some(vec![]))));
        h.node.handle(Msg::Paths { id, sid, lan: true });
        let evs = h.drain_events();
        assert!(
            evs.contains(&SyncEvent::PeerSeen { board: "b_lan".into(), node: node_str.clone() }),
            "set_lan(true) must emit PeerSeen for unadmitted LAN-only board"
        );
        assert!(h.drain_ctrl().iter().any(|c| matches!(c, Ctrl::Hello { tags, .. } if tags.contains(&board_tag("b_lan")))));
        h.node.handle(Msg::Cmd(Command::Leave("b_lan".into())));
        h.node.handle(Msg::Cmd(Command::Join { board: "b_lan".into(), version: vec![1], peers: vec![] }));
        assert!(h.drain_events().contains(&SyncEvent::PeerSeen { board: "b_lan".into(), node: node_str.clone() }));
        h.node.handle(Msg::Paths { id, sid, lan: false });
        assert!(h.drain_events().contains(&SyncEvent::PeerDown { board: "b_lan".into(), node: node_str.clone() }));
        h.node.handle(Msg::Paths { id, sid, lan: true });
        h.drain_events();
        h.drain_ctrl();

        // Admit peer on `b_lan`, confirm, populate per-board state, and check `MayServe` + `lan_peers`.
        h.node.handle(Msg::Cmd(Command::Allowed("b_lan".into(), None)));
        assert!(h.drain_ctrl().iter().any(|c| matches!(c, Ctrl::Join { board, .. } if board == "b_lan")));
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Join { board: "b_lan".into(), version: vec![1] } });
        assert!(h.node.confirmed(&id, "b_lan"));
        assert!(h.may_serve("b_lan", &blob_hash));
        assert_eq!(h.node.lan_peers(), 1);
        {
            let p = h.node.peers.get_mut(&id).unwrap();
            p.haves.entry("b_lan".into()).or_default().insert(blob_hash.clone());
            p.views.insert("b_lan".into(), [0.0, 0.0, 100.0, 100.0]);
            p.presence_sent.insert(
                "b_lan".into(),
                (
                    Instant::now(),
                    Presence {
                        user: h.node.cfg.user.clone(),
                        cursor: None,
                        drag_rect: None,
                        selection: vec![],
                        viewport: [0.0; 4],
                        live: vec![],
                    },
                ),
            );
        }
        h.node.mesh.accept("b_lan", *id.as_bytes(), *h.node.me.as_bytes(), vec![PeerEntry { id: *key(9).as_bytes(), flags: 0 }]);
        h.drain_events();
        h.drain_ctrl();

        // Losing the LAN path evicts `b_lan` cleanly (Hello, PeerDown, stale state cleared)
        // while keeping `b_net` confirmed and servable.
        h.node.handle(Msg::Paths { id, sid, lan: false });
        assert!(!h.node.confirmed(&id, "b_lan"));
        assert!(h.node.confirmed(&id, "b_net"));
        assert!(!h.may_serve("b_lan", &blob_hash));
        assert!(h.may_serve("b_net", &blob_hash));
        assert_eq!(h.node.lan_peers(), 0);
        {
            let p = h.node.peers.get(&id).unwrap();
            assert!(!p.haves.contains_key("b_lan"));
            assert!(!p.views.contains_key("b_lan"));
            assert!(!p.presence_sent.contains_key("b_lan"));
        }
        assert!(h.node.mesh.listed("b_lan", h.node.me.as_bytes()).is_empty());
        assert!(h.drain_ctrl().iter().any(|c| matches!(c, Ctrl::Hello { tags, .. } if !tags.contains(&board_tag("b_lan")))));
        assert!(h.drain_events().contains(&SyncEvent::PeerDown { board: "b_lan".into(), node: node_str.clone() }));

        // Switching `b_lan` from `LanOnly -> N0` on an internet path emits `PeerSeen` and sends `Join`.
        h.node.ep_slot.policies.lock().unwrap().set("b_lan", BoardRelay::N0);
        h.node.handle(Msg::Cmd(Command::BoardRelay("b_lan".into())));
        assert!(h.drain_events().contains(&SyncEvent::PeerSeen { board: "b_lan".into(), node: node_str.clone() }));
        assert!(h.drain_ctrl().iter().any(|c| matches!(c, Ctrl::Join { board, .. } if board == "b_lan")));
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Join { board: "b_lan".into(), version: vec![1] } });
        assert!(h.node.confirmed(&id, "b_lan"));
        h.drain_events();
        h.drain_ctrl();

        // Clearing `b_lan` back to `LanOnly` default evicts the peer on the internet path.
        assert!(h.node.ep_slot.policies.lock().unwrap().remove("b_lan").is_some());
        h.node.handle(Msg::Cmd(Command::BoardRelay("b_lan".into())));
        assert!(!h.node.confirmed(&id, "b_lan"));
        assert_eq!(h.node.lan_peers(), 0);
        assert!(h.drain_ctrl().iter().any(|c| matches!(c, Ctrl::Hello { tags, .. } if !tags.contains(&board_tag("b_lan")))));
        assert!(h.drain_events().contains(&SyncEvent::PeerDown { board: "b_lan".into(), node: node_str }));

        drop(_rt);
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn cold_endpoint_waits_for_n0_and_the_keepers_separate_relay() {
        let mut h = NodeHarness::new(None, false);
        let rt_handle = h.rt.handle().clone();
        let _rt = rt_handle.enter();
        let relay: iroh::RelayUrl = "https://keeper.relay.invalid".parse().unwrap();
        let addr = EndpointAddr::new(h.peer_id);
        h.node.ep_slot.policies.lock().unwrap().set("net", BoardRelay::N0);
        h.node.handle(Msg::Cmd(Command::Join { board: "net".into(), version: vec![], peers: vec![] }));
        assert!(h.node.relays.has_n0());
        assert!(h.node.dial_addr(&BoardRelay::N0, &addr).is_none());

        h.node.relays.start_probe(&relay);
        h.node.handle(Msg::Cmd(Command::KeeperSet(Some(format!("{}@{relay}", addr.id)))));
        h.node.handle(Msg::Cmd(Command::KeeperOpen { board: "net".into(), keep: [1; 16], proof: None, after: 0 }));
        assert_eq!(h.node.relay_plan().custom, [relay.clone()].into());
        assert!(!h.node.keeper.is_dialing());

        let ep_gen = h.node.ep_gen;
        h.node.handle(Msg::RelayAdded { ep_gen, custom: vec![], n0: true });
        assert_eq!(h.node.dial_addr(&BoardRelay::N0, &addr), Some(addr));
        assert!(!h.node.keeper.is_dialing(), "the keeper still needs its own relay");

        h.node.keeper.on_dial_failed(Instant::now(), Duration::from_secs(30));
        h.node.handle(Msg::RelayProbed { url: relay.clone(), result: Ok(()) });
        assert!(!h.node.keeper.is_dialing(), "preflight does not install the relay");
        h.node.handle(Msg::RelayAdded { ep_gen, custom: vec![relay], n0: false });
        assert!(h.node.keeper.is_dialing(), "installation wakes the keeper despite the old backoff");
        drop(_rt);
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn node_relay_probe_rebind_gating_beacon_merge_and_shrink() {
        use std::sync::atomic::Ordering;

        let good: iroh::RelayUrl = "https://good.relay.invalid".parse().unwrap();
        let bad: iroh::RelayUrl = "https://bad.relay.invalid".parse().unwrap();

        // 1. Node started with `relay_url: Some("n0")` whose only open board is `LanOnly`:
        // `RelayStartCheck` must NOT stop the node, and `maybe_rebind_relay` / `Reconnect` must NOT rebind.
        {
            let mut h = NodeHarness::new(Some("n0"), false);
            let rt_handle = h.rt.handle().clone();
            let _rt = rt_handle.enter();
            h.node.peers.clear();
            h.node.ep_slot.policies.lock().unwrap().set("lan", BoardRelay::LanOnly);
            h.node.handle(Msg::Cmd(Command::Join { board: "lan".into(), version: vec![1], peers: vec![] }));
            assert!(h.node.relay_plan().is_empty());
            h.node.handle(Msg::RelayStartCheck);
            assert!(!h.node.stopping, "RelayStartCheck must not kill a node whose active plan is empty");
            assert!(h.drain_events().is_empty());
            let old = Instant::now() - Duration::from_secs(60);
            h.node.ep_bound_at = old;
            h.node.relay_disconnected_since = Some(old);
            h.node.maybe_rebind_relay(Instant::now());
            assert!(!h.node.rebinding, "maybe_rebind_relay must not loop-rebind when active plan is empty");
            h.node.handle(Msg::Cmd(Command::Reconnect));
            assert!(!h.node.rebinding, "Reconnect must not rebind when active plan is empty");
            drop(_rt);
            h.shutdown();
        }

        // 2. Node started `LanOnly`: probe failure isolates `b_bad`, same-URL retry clears backoff,
        // `RelayAdded` marks `verified` + wakes + resets backoffs, beacon preserves relay URLs,
        // rebind works on expanded `LanOnly`-started node, and closing the last board shrinks relays.
        let mut h = NodeHarness::new(None, true);
        let rt_handle = h.rt.handle().clone();
        let _rt = rt_handle.enter();
        h.node.peers.clear();
        h.node.ep_slot.policies.lock().unwrap().set("b_lan", BoardRelay::LanOnly);
        h.node.ep_slot.policies.lock().unwrap().set("b_good", BoardRelay::Custom(good.clone()));
        h.node.ep_slot.policies.lock().unwrap().set("b_bad", BoardRelay::Custom(bad.clone()));
        // Mark both as already probing so `join` does not spawn real network preflight probes.
        h.node.relays.start_probe(&good);
        h.node.relays.start_probe(&bad);
        h.node.handle(Msg::Cmd(Command::Join { board: "b_lan".into(), version: vec![1], peers: vec![] }));
        h.node.handle(Msg::Cmd(Command::Join { board: "b_good".into(), version: vec![1], peers: vec![] }));
        h.node.handle(Msg::Cmd(Command::Join { board: "b_bad".into(), version: vec![1], peers: vec![] }));
        h.drain_relay_ops();

        // Failed probe only sets a board-scoped error on `b_bad` + wakes, never stops the node.
        let wakes_before = h.wakes.load(Ordering::Relaxed);
        h.node.handle(Msg::RelayProbed { url: bad.clone(), result: Err(anyhow::anyhow!("unreachable")) });
        assert!(!h.node.stopping);
        assert!(h.drain_events().is_empty(), "failed custom relay must not emit global SyncEvent::Error");
        assert!(h.wakes.load(Ordering::Relaxed) > wakes_before);
        let errs = h.node.ep_slot.board_errors.lock().unwrap().clone();
        assert_eq!(errs.len(), 1);
        assert!(errs.contains_key("b_bad"));
        // Backoff suppresses immediate re-probe until `Command::BoardRelay` (same-URL retry) clears it.
        assert!(!h.node.relays.is_probing(&bad));
        assert!(h.node.relays.probes(&h.node.relay_plan(), Instant::now()).is_empty());
        h.node.handle(Msg::Cmd(Command::BoardRelay("b_bad".into())));
        assert!(!h.node.ep_slot.board_errors.lock().unwrap().contains_key("b_bad"));
        assert!(h.node.relays.is_probing(&bad), "same-URL retry must clear backoff and start probing immediately");

        // Successful probe queues `RelayOp::Add`; `Msg::RelayAdded` marks `ep_slot.verified`, wakes,
        // and resets dial backoffs.
        let peer_k = key(42);
        h.node.known.entry(peer_k).or_default().record_dial_failure(Instant::now(), false);
        assert_eq!(h.node.known[&peer_k].failures, 1);
        h.node.handle(Msg::RelayProbed { url: good.clone(), result: Ok(()) });
        let ops = h.drain_relay_ops();
        assert!(matches!(ops.as_slice(), [RelayOp::Add { custom, n0: false, .. }] if custom == &[good.clone()]));
        // Not yet in `ep_slot.verified` until the serialized worker finishes `insert_relay`.
        assert!(!h.node.ep_slot.verified.lock().unwrap().contains(&good));
        let wakes_before = h.wakes.load(Ordering::Relaxed);
        h.node.handle(Msg::RelayAdded { ep_gen: h.node.ep_gen, custom: vec![good.clone()], n0: false });
        assert!(h.node.ep_slot.verified.lock().unwrap().contains(&good));
        assert!(h.wakes.load(Ordering::Relaxed) > wakes_before);
        assert_eq!(h.node.known[&peer_k].failures, 0);

        // Beacon with IP-only address preserves previously stored relay URLs in `known`.
        h.node.known.entry(peer_k).or_default().addr = Some(EndpointAddr::new(peer_k).with_relay_url(good.clone()));
        let lan_ip: SocketAddr = "192.168.1.50:47181".parse().unwrap();
        h.node.handle(Msg::Beacon {
            addr: EndpointAddr::new(peer_k).with_ip_addr(lan_ip),
            tags: vec![board_tag("b_good")],
            from: lan_ip,
        });
        let merged = h.node.known[&peer_k].addr.as_ref().unwrap();
        assert!(merged.ip_addrs().any(|a| *a == lan_ip));
        assert!(merged.relay_urls().any(|u| *u == good));

        // Expanded `LanOnly`-started node CAN trigger rebind when relay goes offline, and
        // `reset_relays_after_rebind` keeps `good` verified so `maintain_relays` re-adds it without re-probing.
        let old = Instant::now() - Duration::from_secs(60);
        h.node.relay_online = false;
        h.node.ep_bound_at = old;
        h.node.relay_disconnected_since = Some(old);
        h.node.maybe_rebind_relay(Instant::now());
        assert!(h.node.rebinding, "LanOnly-started node expanded to custom relay must rebind on outage");
        h.node.rebinding = false;
        h.node.reset_relays_after_rebind(false, None, true);
        assert!(h.node.relays.is_verified(&good));
        assert!(!h.node.ep_slot.verified.lock().unwrap().contains(&good));
        h.node.maintain_relays();
        let readd_ops = h.drain_relay_ops();
        assert!(matches!(readd_ops.as_slice(), [RelayOp::Add { custom, n0: false, .. }] if custom == &[good.clone()]));

        // Closing all boards (`boards.is_empty()`) falls back to `LanOnly` default and shrinks `good`.
        h.node.handle(Msg::Cmd(Command::Leave("b_good".into())));
        h.node.handle(Msg::Cmd(Command::Leave("b_bad".into())));
        h.node.handle(Msg::Cmd(Command::Leave("b_lan".into())));
        assert!(h.node.boards.is_empty());
        assert!(h.node.relays.is_minimal(), "expanded relays must shrink when the last board leaves on a LanOnly default");
        let rem_ops = h.drain_relay_ops();
        assert!(rem_ops.iter().any(|op| matches!(op, RelayOp::Remove { custom, n0: false } if custom == &[good.clone()])));
        assert!(!h.node.ep_slot.verified.lock().unwrap().contains(&good));

        drop(_rt);
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn sync_handle_per_board_tickets_and_sibling_continuity() {
        use crate::{BlobStore, SyncConfig, start_without_beacon};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TmpStore(PathBuf);
        impl BlobStore for TmpStore {
            fn path(&self, board: &str, hash: &str) -> PathBuf {
                self.0.join(board).join(hash)
            }
            fn has(&self, board: &str, hash: &str) -> bool {
                self.path(board, hash).is_file()
            }
        }
        fn make_cfg(tag: &str) -> SyncConfig {
            static N: AtomicUsize = AtomicUsize::new(0);
            let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("ref-sync-tabs-{tag}-{ts}-{}", N.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&dir).unwrap();
            SyncConfig {
                key_path: dir.join("key"),
                relay_url: None,
                user: UserInfo { user_id: tag.into(), name: tag.into(), color: [1, 2, 3] },
                blobs: Arc::new(TmpStore(dir.join("blobs"))),
            }
        }
        fn wait_for<T>(rx: &std::sync::mpsc::Receiver<SyncEvent>, label: &str, f: impl Fn(&SyncEvent) -> Option<T>) -> T {
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
                if let Ok(e) = rx.recv_timeout(left)
                    && let Some(v) = f(&e)
                {
                    return v;
                }
            }
            panic!("expected SyncEvent timed out: {label}");
        }

        let (a, rx_a) = start_without_beacon(make_cfg("a")).unwrap();
        let (b, rx_b) = start_without_beacon(make_cfg("b")).unwrap();
        let custom: iroh::RelayUrl = "https://corp-relay.internal:8443".parse().unwrap();

        assert_eq!(a.default_relay(), BoardRelay::LanOnly);
        a.set_board_relay("b_lan", None).unwrap();
        a.set_board_relay("b_custom", Some(custom.as_str())).unwrap();
        a.set_board_relay("b_n0", Some("n0")).unwrap();
        assert!(a.set_board_relay("b_bad", Some("not a url")).is_err());

        // Before `custom` is verified, its ticket carries no relay; once verified and even if
        // `ep.relay` holds `custom`, `b_lan` and `b_n0` never leak `custom`.
        assert_eq!(crate::ticket_relay_url(&a.ticket_for_board("b_custom")), None);
        assert_eq!(crate::ticket_relay_url(&a.ticket_for_board("b_lan")), None);
        a.ep.verified.lock().unwrap().insert(custom.clone());
        *a.ep.relay.lock().unwrap() = Some(custom.clone());
        assert_eq!(crate::ticket_relay_url(&a.ticket_for_board("b_custom")).as_deref(), Some(custom.as_str()));
        assert_eq!(crate::ticket_relay_url(&a.ticket_for_board("b_lan")), None);
        assert_eq!(crate::ticket_relay_url(&a.ticket_for_board("b_n0")), None);

        // Board-scoped errors drain per board and clear cleanly on `clear_board_relay`.
        a.ep.board_errors.lock().unwrap().insert("b_n0".into(), "boom".into());
        assert_eq!(a.take_board_error("b_n0").as_deref(), Some("boom"));
        assert_eq!(a.take_board_error("b_n0"), None);
        a.ep.board_errors.lock().unwrap().insert("b_n0".into(), "boom2".into());
        a.clear_board_relay("b_n0");
        assert_eq!(a.board_relay("b_n0"), BoardRelay::LanOnly);
        assert!(a.take_board_errors().is_empty());

        // Sibling `b_lan` syncs over loopback without disruption.
        b.join("b_lan", vec![1], vec![]);
        a.join("b_lan", vec![1], vec![b.ticket_for_board("b_lan")]);
        wait_for(&rx_a, "A confirms B", |e| {
            matches!(e, SyncEvent::PeerUp { board, node, .. } if board == "b_lan" && node == &b.node_id()).then_some(())
        });
        wait_for(&rx_b, "B confirms A", |e| {
            matches!(e, SyncEvent::PeerUp { board, node, .. } if board == "b_lan" && node == &a.node_id()).then_some(())
        });
        a.send_doc("b_lan", b"hello-lan".to_vec());
        let got = wait_for(&rx_b, "B gets DocUpdate", |e| match e {
            SyncEvent::DocUpdate { board, bytes, .. } if board == "b_lan" => Some(bytes.clone()),
            _ => None,
        });
        assert_eq!(got, b"hello-lan");
        assert!(!a.is_stopped());

        a.shutdown();
        b.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn node_ctrl_presence_live_and_flush_heartbeat() {
        let mut h = NodeHarness::new(None, true);
        let rt_handle = h.rt.handle().clone();
        let _rt = rt_handle.enter();
        let cap_id = h.peer_id;
        let legacy_id = key(77);
        let (legacy_tx, mut legacy_rx) = mpsc::unbounded_channel();
        let conn_clone = h.node.peers.get(&cap_id).unwrap().conn.clone();
        h.node.peers.insert(
            legacy_id,
            Peer {
                conn: conn_clone,
                sid: h.peer_sid + 1,
                outgoing: true,
                out: legacy_tx,
                user: None,
                tags: HashSet::new(),
                seen_boards: HashSet::new(),
                sent_join: HashSet::new(),
                sent_comments_join: HashSet::new(),
                boards: HashSet::new(),
                haves: HashMap::new(),
                views: HashMap::new(),
                presence_sent: HashMap::new(),
                mesh: PeerMesh::default(),
                keep_cap: false,
                share2_cap: false,
                live_cap: false,
                lan: true,
                path_sent: HashMap::new(),
            },
        );

        let board = "b-live";
        h.node.handle(Msg::Cmd(Command::Join { board: board.into(), version: vec![1], peers: vec![] }));
        let _ = h.drain_ctrl();
        while legacy_rx.try_recv().is_ok() {}

        let sample = WirePresence {
            user: UserInfo { user_id: "u".into(), name: "Peer".into(), color: [1, 2, 3] },
            cursor: Some([5.0, 6.0]),
            drag_rect: None,
            selection: vec!["r1".into()],
            viewport: [0.0, 0.0, 800.0, 600.0],
        };

        // Unconfirmed Ctrl::PresenceLive is ignored.
        h.node.frame(
            cap_id,
            Ctrl::PresenceLive { board: board.into(), presence: sample.clone(), live: vec![1, 2] },
        );
        assert!(h.drain_events().is_empty());

        // Confirm both peers: cap_id advertises CAP_PRESENCE_LIVE, legacy_id does not.
        h.node.frame(
            cap_id,
            Ctrl::Hello {
                user: UserInfo { user_id: "c".into(), name: "Cap".into(), color: [1, 2, 3] },
                tags: vec![board_tag(board), cap_presence_live()],
            },
        );
        h.node.frame(cap_id, Ctrl::Join { board: board.into(), version: vec![1] });
        h.node.frame(
            legacy_id,
            Ctrl::Hello {
                user: UserInfo { user_id: "l".into(), name: "Legacy".into(), color: [4, 5, 6] },
                tags: vec![board_tag(board)],
            },
        );
        h.node.frame(legacy_id, Ctrl::Join { board: board.into(), version: vec![1] });
        assert!(h.node.confirmed(&cap_id, board));
        assert!(h.node.confirmed(&legacy_id, board));
        assert!(h.node.peers[&cap_id].live_cap);
        assert!(!h.node.peers[&legacy_id].live_cap);
        let _ = h.drain_events();
        let _ = h.drain_ctrl();
        while legacy_rx.try_recv().is_ok() {}

        // Confirmed Ctrl::PresenceLive within limit emits SyncEvent::Presence with live bytes; oversized is dropped.
        h.node.frame(
            cap_id,
            Ctrl::PresenceLive { board: board.into(), presence: sample.clone(), live: vec![1, 7, 9] },
        );
        let evs = h.drain_events();
        assert!(evs.iter().any(|e| matches!(e, SyncEvent::Presence { board: b, presence, .. } if b == board && presence.live == [1, 7, 9])));

        h.node.frame(
            cap_id,
            Ctrl::PresenceLive {
                board: board.into(),
                presence: sample.clone(),
                live: vec![0; MAX_LIVE_PRESENCE_BYTES + 1],
            },
        );
        assert!(h.drain_events().is_empty());

        // Outgoing Presence with non-empty live flushes PresenceLive to cap_id and v1 Presence to legacy_id
        // (quiet interval and 2 s heartbeat timing are covered by the socketless flush_board_presence test).
        let t0 = Instant::now();
        let local = Presence {
            user: UserInfo { user_id: "me".into(), name: "Me".into(), color: [1, 2, 3] },
            cursor: Some([12.0, 34.0]),
            drag_rect: None,
            selection: vec!["r1".into()],
            viewport: [0.0, 0.0, 800.0, 600.0],
            live: vec![1, 42],
        };
        if let Some(b) = h.node.boards.get_mut(board) {
            b.presence = Some(local);
            b.presence_dirty = true;
        }
        h.node.flush_presence_at(t0);
        assert!(!h.node.boards[board].presence_dirty);
        assert!(h.drain_ctrl().iter().any(|c| matches!(c, Ctrl::PresenceLive { live, .. } if live == &[1, 42])));
        assert!(matches!(legacy_rx.try_recv().unwrap(), Ctrl::Presence { .. }));

        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn node_comments_gating_and_legacy_peer_isolation() {
        let mut h = NodeHarness::new(None, true);
        let rt_handle = h.rt.handle().clone();
        let _rt = rt_handle.enter();
        let cap_id = h.peer_id;
        let legacy_id = key(78);
        let (legacy_tx, mut legacy_rx) = mpsc::unbounded_channel();
        let conn_clone = h.node.peers.get(&cap_id).unwrap().conn.clone();
        h.node.peers.insert(
            legacy_id,
            Peer {
                conn: conn_clone,
                sid: h.peer_sid + 1,
                outgoing: true,
                out: legacy_tx,
                user: None,
                tags: HashSet::new(),
                seen_boards: HashSet::new(),
                sent_join: HashSet::new(),
                sent_comments_join: HashSet::new(),
                boards: HashSet::new(),
                haves: HashMap::new(),
                views: HashMap::new(),
                presence_sent: HashMap::new(),
                mesh: PeerMesh::default(),
                keep_cap: true,
                share2_cap: false,
                live_cap: true,
                lan: true,
                path_sent: HashMap::new(),
            },
        );

        // Hello advertises CAP_SHARE2.
        let Ctrl::Hello { tags: local_tags, .. } = h.node.hello(true) else { panic!("expected Hello") };
        assert!(local_tags.contains(&cap_share2()));

        let board = "b-comments";
        h.node.handle(Msg::Cmd(Command::Join { board: board.into(), version: vec![1], peers: vec![] }));
        let _ = h.drain_ctrl();
        while legacy_rx.try_recv().is_ok() {}

        let user = UserInfo { user_id: "u".into(), name: "Peer".into(), color: [1, 2, 3] };
        let btag = board_tag(board);

        // Unconfirmed peer cannot deliver CommentsJoin or CommentsDoc.
        h.node.frame(cap_id, Ctrl::CommentsJoin { board: board.into(), version: vec![9] });
        h.node.frame(cap_id, Ctrl::CommentsDoc { board: board.into(), bytes: vec![1, 2, 3] });
        assert!(h.drain_events().is_empty());

        // Access messages can arrive before Join, so report the capability before PeerSeen.
        for (id, share2, tags) in [(cap_id, true, vec![btag, cap_share2()]), (legacy_id, false, vec![btag])] {
            h.node.frame(id, Ctrl::Hello { user: user.clone(), tags });
            let node = id.to_string();
            let caps = SyncEvent::PeerCaps { board: board.into(), node: node.clone(), share2 };
            let seen = SyncEvent::PeerSeen { board: board.into(), node };
            assert!(h.node.peers[&id].boards.is_empty());
            assert_eq!(h.drain_events(), vec![caps, seen]);
        }

        h.node.frame(cap_id, Ctrl::Join { board: board.into(), version: vec![1] });
        h.node.frame(legacy_id, Ctrl::Join { board: board.into(), version: vec![1] });

        let evs = h.drain_events();
        assert!(evs.iter().any(|e| matches!(e, SyncEvent::PeerCaps { board: b, node, share2: true } if b == board && node == &cap_id.to_string())));
        assert!(evs.iter().any(|e| matches!(e, SyncEvent::PeerCaps { board: b, node, share2: false } if b == board && node == &legacy_id.to_string())));
        let _ = h.drain_ctrl();
        while legacy_rx.try_recv().is_ok() {}

        // Outgoing join_comments and send_comments reach cap_id only; legacy_id gets nothing.
        h.node.handle(Msg::Cmd(Command::CommentsJoin { board: board.into(), version: vec![4, 5] }));
        h.node.handle(Msg::Cmd(Command::CommentsDoc { board: board.into(), bytes: vec![7, 8, 9], to: None }));
        h.node.handle(Msg::Cmd(Command::CommentsDoc {
            board: board.into(),
            bytes: vec![10],
            to: Some(legacy_id.to_string()),
        }));
        let cap_ctrl = h.drain_ctrl();
        assert!(cap_ctrl.iter().any(|c| matches!(c, Ctrl::CommentsJoin { board: b, version } if b == board && version == &[4, 5])));
        assert!(cap_ctrl.iter().any(|c| matches!(c, Ctrl::CommentsDoc { board: b, bytes } if b == board && bytes == &[7, 8, 9])));
        assert!(legacy_rx.try_recv().is_err(), "legacy peer without CAP_SHARE2 must never receive Ctrl::Comments*");

        // Incoming CommentsJoin from cap_id emits CommentsHello without echoing a duplicate CommentsJoin (no ping-pong).
        h.node.frame(cap_id, Ctrl::CommentsJoin { board: board.into(), version: vec![6] });
        assert!(h.drain_events().iter().any(|e| matches!(e, SyncEvent::CommentsHello { board: b, version, .. } if b == board && version == &[6])));
        assert!(h.drain_ctrl().is_empty(), "already sent CommentsJoin must not ping-pong");

        // Incoming CommentsDoc from cap_id emits CommentsUpdate; from legacy_id is dropped.
        h.node.frame(cap_id, Ctrl::CommentsDoc { board: board.into(), bytes: vec![42] });
        assert!(h.drain_events().iter().any(|e| matches!(e, SyncEvent::CommentsUpdate { board: b, bytes, .. } if b == board && bytes == &[42])));

        h.node.frame(legacy_id, Ctrl::CommentsJoin { board: board.into(), version: vec![1] });
        h.node.frame(legacy_id, Ctrl::CommentsDoc { board: board.into(), bytes: vec![99] });
        assert!(h.drain_events().is_empty());

        h.shutdown();
    }

    // ------------------------------------------------------------ WebRTC session (fake backend)

    #[cfg(not(target_arch = "wasm32"))]
    const RTC_SDP: &str = "v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:sha-256 AA:BB\r\n";

    #[cfg(not(target_arch = "wasm32"))]
    fn rtc_setup() -> rtc::Setup {
        rtc::Setup {
            transport: crate::webrtc::WebRtcTransport::new(),
            lookup: iroh::address_lookup::memory::MemoryLookup::new(),
            stun_urls: Vec::new(),
        }
    }

    /// A harness whose node is the offerer (smaller id) or the answerer, with the switch on or off, a fake
    /// backend (no peer connection) and a relay base path (the harness connection is loopback).
    #[cfg(not(target_arch = "wasm32"))]
    fn rtc_harness(offerer: bool, on: bool) -> NodeHarness {
        loop {
            let mut h = NodeHarness::new(None, false);
            if (h.node.me < h.peer_id) != offerer {
                h.shutdown();
                continue;
            }
            h.node.rtc = rtc::Rtc::new(on.then(rtc_setup));
            h.node.rtc.fake = Some(Vec::new());
            h.node.rtc.path = Some(PeerPath::Relay);
            return h;
        }
    }

    /// Join `boards` (Internet, the peer on the explicit allow list), then the peer's `Hello` with the web
    /// RTC tag and its `Join`s confirm them.
    #[cfg(not(target_arch = "wasm32"))]
    fn rtc_join(h: &mut NodeHarness, boards: &[&str], peer_tag: bool) {
        let (id, sid) = (h.peer_id, h.peer_sid);
        for b in boards {
            h.node.ep_slot.policies.lock().unwrap().set(b, BoardRelay::N0);
            h.node.handle(Msg::Cmd(Command::Allowed((*b).into(), Some(vec![id.to_string()]))));
            h.node.handle(Msg::Cmd(Command::Join { board: (*b).into(), version: vec![1], peers: vec![] }));
        }
        let mut tags: Vec<Tag> = boards.iter().map(|b| board_tag(b)).collect();
        tags.extend(peer_tag.then(mesh::cap_rtc_web));
        let user = UserInfo { user_id: "p".into(), name: "Peer".into(), color: [4, 5, 6] };
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Hello { user, tags } });
        for b in boards {
            h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Join { board: (*b).into(), version: vec![1] } });
        }
        h.drain_ctrl();
        h.drain_events();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn rtc_env(board: &str, nonce: [u8; 16], msg: wire::RtcMsg) -> Ctrl {
        Ctrl::Rtc(wire::RtcEnvelope { version: wire::RTC_VERSION, board: board.into(), nonce, msg })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn rtc_event(h: &mut NodeHarness, nonce: [u8; 16], kind: crate::webrtc::EventKind) {
        h.node.handle(Msg::Rtc { id: h.peer_id, event: crate::webrtc::Event { nonce, kind } });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn rtc_sent(h: &mut NodeHarness) -> Vec<wire::RtcEnvelope> {
        h.drain_ctrl().into_iter().filter_map(|c| if let Ctrl::Rtc(e) = c { Some(e) } else { None }).collect()
    }

    /// Offerer: drives the attempt up to an open channel; returns (nonce, board).
    #[cfg(not(target_arch = "wasm32"))]
    fn rtc_open_as_offerer(h: &mut NodeHarness) -> ([u8; 16], String) {
        use crate::webrtc::{EventKind, Role};
        let (id, sid) = (h.peer_id, h.peer_sid);
        let nonce = h.node.rtc.fake.as_ref().expect("fake")[0].nonce;
        rtc_event(h, nonce, EventKind::LocalSdp(RTC_SDP.into()));
        let offer = rtc_sent(h).into_iter().find(|e| matches!(e.msg, wire::RtcMsg::Offer { .. })).expect("offer sent");
        assert_eq!(offer.nonce, nonce);
        let board = offer.board;
        h.node.handle(Msg::Frame { id, sid, ctrl: rtc_env(&board, nonce, wire::RtcMsg::Answer { sdp: RTC_SDP.into() }) });
        rtc_event(h, nonce, EventKind::RemoteInstalled);
        let addr = crate::webrtc::carrier::directional_addr(nonce, Role::Answerer);
        rtc_event(h, nonce, EventKind::Opened { addr, max_message: 1200 });
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open));
        (nonce, board)
    }

    /// A second base connection to the peer (dialled by the smaller id), installed as the redial would.
    #[cfg(not(target_arch = "wasm32"))]
    fn rtc_swap_base(h: &mut NodeHarness) -> (usize, Connection) {
        let id = h.peer_id;
        let node_dials = h.node.me < id;
        let (conn, keep) = h.rt.block_on(async {
            let (dialer, acceptor, target) = if node_dials {
                (h.node.ep.clone(), h.peer_ep.clone(), id)
            } else {
                (h.peer_ep.clone(), h.node.ep.clone(), h.node.me)
            };
            let port = acceptor.bound_sockets()[0].port();
            let addr = EndpointAddr::new(target).with_ip_addr(SocketAddr::from(([127, 0, 0, 1], port)));
            let accept = tokio::spawn(async move { acceptor.accept().await.unwrap().accept().unwrap().await.unwrap() });
            let dialled = dialer.connect(addr, crate::ALPN).await.unwrap();
            let accepted = accept.await.unwrap();
            if node_dials { (dialled, accepted) } else { (accepted, dialled) }
        });
        let sid = conn.stable_id();
        h.node.handle(Msg::Conn { conn, outgoing: node_dials, ep_gen: 0 });
        // The real redial goes over {relay, custom}; the loopback test connection must not count as LAN.
        h.node.peers.get_mut(&id).expect("installed").lan = false;
        (sid, keep)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_pending_guest_and_open_boards_get_no_attempt() {
        let mut h = rtc_harness(true, true);
        let _rt = h.rt.handle().clone().enter();
        // On the allow list but not confirmed yet (no `Join`): nothing starts.
        let (id, sid) = (h.peer_id, h.peer_sid);
        h.node.ep_slot.policies.lock().unwrap().set("b_net", BoardRelay::N0);
        h.node.handle(Msg::Cmd(Command::Allowed("b_net".into(), Some(vec![id.to_string()]))));
        h.node.handle(Msg::Cmd(Command::Join { board: "b_net".into(), version: vec![1], peers: vec![] }));
        let user = UserInfo { user_id: "p".into(), name: "Peer".into(), color: [4, 5, 6] };
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Hello { user, tags: vec![board_tag("b_net"), mesh::cap_rtc_web()] } });
        assert!(h.node.rtc.fake.as_ref().unwrap().is_empty(), "unconfirmed guest");
        // A pending guest (not on the explicit list) that joins is never confirmed and never upgraded.
        h.node.handle(Msg::Cmd(Command::Allowed("b_net".into(), Some(vec![]))));
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Join { board: "b_net".into(), version: vec![1] } });
        h.node.rtc_tick();
        assert!(h.node.rtc.fake.as_ref().unwrap().is_empty(), "guest off the allow list");
        // An open board (no explicit list) is not enough either.
        h.node.handle(Msg::Cmd(Command::Allowed("b_net".into(), None)));
        h.node.handle(Msg::Frame { id, sid, ctrl: Ctrl::Join { board: "b_net".into(), version: vec![1] } });
        assert!(h.node.confirmed(&id, "b_net"));
        h.node.rtc_tick();
        assert!(h.node.rtc.fake.as_ref().unwrap().is_empty(), "open board");
        assert!(h.node.rtc.phase(&id).is_none());
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_flag_off_sends_no_tag_and_ignores_signalling() {
        let mut h = rtc_harness(true, false);
        let _rt = h.rt.handle().clone().enter();
        let tags = |h: &NodeHarness, lan: bool| match h.node.hello(lan) {
            Ctrl::Hello { tags, .. } => tags,
            _ => unreachable!(),
        };
        assert!(!tags(&h, false).iter().any(|t| *t == mesh::cap_rtc_native() || *t == mesh::cap_rtc_web()));
        rtc_join(&mut h, &["b_net"], true);
        h.node.rtc_tick();
        assert!(h.node.rtc.fake.as_ref().unwrap().is_empty());
        let (id, sid) = (h.peer_id, h.peer_sid);
        h.node.handle(Msg::Frame { id, sid, ctrl: rtc_env("b_net", [3; 16], wire::RtcMsg::Offer { sdp: RTC_SDP.into() }) });
        assert!(h.node.rtc.phase(&id).is_none());
        // On: the native tag, and never on a LAN path.
        h.node.rtc = rtc::Rtc::new(Some(rtc_setup()));
        assert!(tags(&h, false).contains(&mesh::cap_rtc_native()));
        assert!(!tags(&h, true).contains(&mesh::cap_rtc_native()));
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_rebind_replaces_the_endpoint_carrier_counters() {
        use std::sync::atomic::Ordering::Relaxed;
        let mut h = rtc_harness(true, true);
        h.node.set_rtc(Some(rtc_setup()));
        let first = h.node.ep_slot.rtc_carrier().expect("carrier after bind");
        first.stats().sent_bytes.fetch_add(7, Relaxed);
        // A relay rebind builds a new endpoint with a new carrier: the shared handle must follow it.
        h.node.set_rtc(Some(rtc_setup()));
        let second = h.node.ep_slot.rtc_carrier().expect("carrier after rebind");
        assert_eq!(second.stats().sent_bytes.load(Relaxed), 0, "counters of the new carrier, not the stale one");
        second.stats().sent_bytes.fetch_add(3, Relaxed);
        assert_eq!(h.node.ep_slot.rtc_carrier().unwrap().stats().sent_bytes.load(Relaxed), 3);
        h.node.set_rtc(None);
        assert!(h.node.ep_slot.rtc_carrier().is_none(), "flag off after the rebind: no counters");
        h.shutdown();
    }

    #[test]
    fn rtc_redial_retries_while_the_relay_wins_the_race() {
        use rtc::redial_retry;
        assert!(redial_retry(Some(PeerPath::Relay), 1));
        assert!(redial_retry(None, 1));
        assert!(!redial_retry(Some(PeerPath::WebRtc), 1));
        // The last try is kept whatever it ended on: the relay stays the fallback.
        assert!(!redial_retry(Some(PeerPath::Relay), rtc::REDIAL_TRIES));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_offerer_negotiates_opens_and_redials_once() {
        use crate::webrtc::Role;
        let mut h = rtc_harness(true, true);
        let _rt = h.rt.handle().clone().enter();
        rtc_join(&mut h, &["b_net"], true);
        let id = h.peer_id;
        {
            let started = h.node.rtc.fake.as_ref().unwrap();
            assert_eq!(started.len(), 1);
            assert_eq!(started[0].role, Role::Offerer);
        }
        // The relay is known: it must not end up in the redial address.
        let relay: iroh::RelayUrl = "https://relay.test".parse().unwrap();
        h.node.known.entry(h.peer_id).or_default().addr = Some(EndpointAddr::new(h.peer_id).with_relay_url(relay));
        h.node.dialing.insert(id);
        let (nonce, board) = rtc_open_as_offerer(&mut h);
        assert_eq!(board, "b_net");
        assert!(h.node.rtc.redial_to.is_none(), "another dial is in flight");
        h.node.handle(Msg::DialFailed { id, ep_gen: 0 });
        h.node.rtc_tick();
        // The answer reached the backend.
        let started = &mut h.node.rtc.fake.as_mut().unwrap()[0];
        assert!(matches!(started.inputs.try_recv(), Ok(rtc::Cmd::Input(crate::webrtc::Input::RemoteSdp(_)))));
        // Plan B: the offerer redials the registered address alone. A relay in the address would race the
        // channel and, when the relay answers first, pin the new connection to it (e2e: 3 of 4 runs).
        let addr = h.node.rtc.redial_to.clone().expect("redial");
        assert_eq!(addr.addrs.len(), 1, "custom address only: {addr:?}");
        assert!(addr.addrs.iter().any(|a| matches!(a, iroh::TransportAddr::Custom(c) if *c == crate::webrtc::carrier::directional_addr(nonce, Role::Answerer))));
        // Further ticks and rechecks neither re-offer nor redial again.
        h.node.rtc.redial_to = None;
        for _ in 0..3 {
            h.node.rtc_tick();
        }
        assert_eq!(h.node.rtc.fake.as_ref().unwrap().len(), 1);
        assert!(h.node.rtc.redial_to.is_none());
        assert!(h.node.rtc.attempts_used(&id));
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_redial_replaces_the_base_peers_rejoin_and_no_second_attempt_starts() {
        let mut h = rtc_harness(true, true);
        let _rt = h.rt.handle().clone().enter();
        let id = h.peer_id;
        h.node.ep_slot.policies.lock().unwrap().set("b_open", BoardRelay::N0);
        h.node.handle(Msg::Cmd(Command::Join { board: "b_open".into(), version: vec![1], peers: vec![] }));
        rtc_join(&mut h, &["b_net"], true);
        h.node.handle(Msg::Frame { id, sid: h.peer_sid, ctrl: Ctrl::Join { board: "b_open".into(), version: vec![1] } });
        assert!(h.node.confirmed(&id, "b_open"));
        let (nonce, _) = rtc_open_as_offerer(&mut h);
        let old_sid = h.peer_sid;
        let (new_sid, _keep) = rtc_swap_base(&mut h);
        assert_ne!(new_sid, old_sid);
        // The new base replaced the old one; its handshake starts over, the channel carries on.
        assert_eq!(h.node.peers[&id].sid, new_sid);
        assert!(h.node.peers[&id].boards.is_empty(), "peers re-Join on the new base");
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open));
        assert!(h.node.rtc.has_handle(&id));
        h.node.handle(Msg::Closed { id, sid: old_sid });
        assert!(h.node.peers.contains_key(&id), "the old base's close is stale");
        h.node.rtc_tick();
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open), "unconfirmed boards do not end the channel while the peers re-Join");
        // The open board confirms first, so only the later allow-listed Join qualifies for RTC.
        let user = UserInfo { user_id: "p".into(), name: "Peer".into(), color: [4, 5, 6] };
        let tags = vec![board_tag("b_open"), board_tag("b_net"), mesh::cap_rtc_web()];
        h.node.handle(Msg::Frame { id, sid: new_sid, ctrl: Ctrl::Hello { user, tags } });
        h.node.handle(Msg::Frame { id, sid: new_sid, ctrl: Ctrl::Join { board: "b_open".into(), version: vec![1] } });
        assert!(h.node.confirmed(&id, "b_open"));
        assert!(!h.node.confirmed(&id, "b_net"));
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open), "still waiting for the eligible board");
        assert!(h.node.rtc.has_handle(&id));
        h.node.handle(Msg::Frame { id, sid: new_sid, ctrl: Ctrl::Join { board: "b_net".into(), version: vec![1] } });
        assert!(h.node.confirmed(&id, "b_net"));
        for _ in 0..3 {
            h.node.rtc_tick();
        }
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open));
        assert_eq!(h.node.rtc.fake.as_ref().unwrap().len(), 1, "one attempt per remote: no loop");
        assert_eq!(h.node.rtc.fake.as_ref().unwrap()[0].nonce, nonce);
        // The channel dies: the attempt ends and no new one starts for this remote.
        rtc_event(&mut h, nonce, crate::webrtc::EventKind::Failed(crate::webrtc::Failure::ChannelClosed));
        h.node.rtc_tick();
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Closed));
        assert_eq!(h.node.rtc.fake.as_ref().unwrap().len(), 1);
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_redial_keeps_the_channel_while_dialing_past_the_base_wait() {
        let mut h = rtc_harness(true, true);
        let _rt = h.rt.handle().clone().enter();
        rtc_join(&mut h, &["b_net"], true);
        let id = h.peer_id;
        rtc_open_as_offerer(&mut h);
        h.node.dialing.insert(id);
        h.node.handle(Msg::Closed { id, sid: h.peer_sid });
        assert!(!h.node.peers.contains_key(&id));

        let after_deadline = Instant::now() + Duration::from_secs(11);
        h.node.rtc_tick_at(after_deadline);
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open));
        assert!(h.node.rtc_open_addr(&id).is_some());

        h.node.handle(Msg::DialFailed { id, ep_gen: 0 });
        h.node.rtc_tick_at(after_deadline);
        assert_eq!(h.node.rtc.phase(&id), None);
        assert!(h.node.rtc_open_addr(&id).is_none());
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_answerer_channel_survives_the_redialed_base() {
        use crate::webrtc::{EventKind, Role};
        let mut h = rtc_harness(false, true);
        let _rt = h.rt.handle().clone().enter();
        rtc_join(&mut h, &["b_net"], true);
        let (id, sid) = (h.peer_id, h.peer_sid);
        assert!(h.node.rtc.fake.as_ref().unwrap().is_empty(), "the larger id never offers");
        let nonce = [9u8; 16];
        h.node.handle(Msg::Frame { id, sid, ctrl: rtc_env("b_net", nonce, wire::RtcMsg::Offer { sdp: RTC_SDP.into() }) });
        {
            let started = &mut h.node.rtc.fake.as_mut().unwrap()[0];
            assert_eq!((started.role, started.nonce), (Role::Answerer, nonce));
            assert!(matches!(started.inputs.try_recv(), Ok(rtc::Cmd::Input(crate::webrtc::Input::RemoteSdp(_)))));
        }
        rtc_event(&mut h, nonce, EventKind::RemoteInstalled);
        rtc_event(&mut h, nonce, EventKind::LocalSdp(RTC_SDP.into()));
        assert!(rtc_sent(&mut h).iter().any(|e| matches!(e.msg, wire::RtcMsg::Answer { .. })));
        rtc_event(&mut h, nonce, EventKind::Opened { addr: crate::webrtc::carrier::directional_addr(nonce, Role::Offerer), max_message: 1200 });
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open));
        // The smaller id redials: its connection replaces ours and the channel stays.
        let (new_sid, _keep) = rtc_swap_base(&mut h);
        assert_eq!(h.node.peers[&id].sid, new_sid);
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open));
        // A second offer from the same remote is never answered (one attempt per remote).
        rtc_event(&mut h, nonce, EventKind::Closed);
        h.node.handle(Msg::Frame { id, sid: new_sid, ctrl: rtc_env("b_net", [10; 16], wire::RtcMsg::Offer { sdp: RTC_SDP.into() }) });
        assert_eq!(h.node.rtc.fake.as_ref().unwrap().len(), 1);
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_interrupted_fetch_may_retry_at_once_on_the_new_base() {
        let mut h = rtc_harness(true, true);
        let _rt = h.rt.handle().clone().enter();
        rtc_join(&mut h, &["b_net"], true);
        let id = h.peer_id;
        rtc_open_as_offerer(&mut h);
        // The redial cut a transfer: the fetch failed and the source is on its retry backoff.
        let hash = self::h('c');
        h.node.failed.insert((BlobFrom::Peer(id), hash.clone()), Instant::now() + RETRY_AFTER);
        h.node.failed.insert((BlobFrom::Keeper, hash.clone()), Instant::now() + RETRY_AFTER);
        let (_sid, _keep) = rtc_swap_base(&mut h);
        assert!(!h.node.failed.contains_key(&(BlobFrom::Peer(id), hash.clone())), "the new base is a source again");
        assert!(h.node.failed.contains_key(&(BlobFrom::Keeper, hash)), "other sources keep their backoff");
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_revocation_and_leave_close_the_channel() {
        for revoke in [true, false] {
            let mut h = rtc_harness(true, true);
            let _rt = h.rt.handle().clone().enter();
            rtc_join(&mut h, &["b_net"], true);
            let id = h.peer_id;
            let (nonce, board) = rtc_open_as_offerer(&mut h);
            h.drain_ctrl();
            if revoke {
                h.node.handle(Msg::Cmd(Command::Allowed("b_net".into(), Some(vec![]))));
            } else {
                h.node.handle(Msg::Cmd(Command::Leave("b_net".into())));
            }
            assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Closed), "revoke={revoke}");
            assert!(!h.node.rtc.has_handle(&id));
            let sent = rtc_sent(&mut h);
            assert!(sent.iter().any(|e| e.board == board && e.nonce == nonce && matches!(&e.msg, wire::RtcMsg::Abort { reason } if reason == wire::RTC_ABORT_NOT_ELIGIBLE)));
            h.shutdown();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_mixed_boards_keep_the_channel_while_one_eligible_board_remains() {
        let mut h = rtc_harness(true, true);
        let _rt = h.rt.handle().clone().enter();
        rtc_join(&mut h, &["b_one", "b_two"], true);
        let id = h.peer_id;
        rtc_open_as_offerer(&mut h);
        h.node.handle(Msg::Cmd(Command::Allowed("b_one".into(), Some(vec![]))));
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open), "b_two still qualifies");
        h.node.handle(Msg::Cmd(Command::Leave("b_two".into())));
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Closed));
        h.shutdown();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn rtc_stale_callbacks_cannot_touch_the_live_peer() {
        use crate::webrtc::{EventKind, Failure};
        let mut h = rtc_harness(true, true);
        let _rt = h.rt.handle().clone().enter();
        rtc_join(&mut h, &["b_net"], true);
        let id = h.peer_id;
        let (nonce, _) = rtc_open_as_offerer(&mut h);
        // Another nonce (an earlier attempt) and an unknown peer change nothing.
        rtc_event(&mut h, [0xee; 16], EventKind::Failed(Failure::Connection));
        rtc_event(&mut h, [0xee; 16], EventKind::Closed);
        h.node.handle(Msg::Rtc { id: iroh::SecretKey::generate().public(), event: crate::webrtc::Event { nonce, kind: EventKind::Closed } });
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Open));
        assert!(h.node.rtc.has_handle(&id));
        // The current one ends it; a late callback of the same nonce afterwards is ignored.
        rtc_event(&mut h, nonce, EventKind::Failed(Failure::Connection));
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Closed));
        rtc_event(&mut h, nonce, EventKind::Opened { addr: crate::webrtc::carrier::directional_addr(nonce, crate::webrtc::Role::Answerer), max_message: 1200 });
        assert_eq!(h.node.rtc.phase(&id), Some(upgrade::Phase::Closed));
        assert!(h.node.rtc_open_addr(&id).is_none());
        h.shutdown();
    }
}
