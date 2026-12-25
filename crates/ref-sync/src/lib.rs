//! Peer-to-peer sync for MiRef boards (design §12, contracts "ref-sync").
//!
//! One iroh endpoint per app with the custom ALPN [`ALPN`]. Peers that have
//! joined the same board find each other with a UDP beacon on the LAN (native)
//! or a ticket/relay (native and wasm), keep one QUIC connection per peer pair,
//! and exchange:
//!
//! - an ordered control stream per direction (hello, join/leave, Loro doc
//!   updates, presence, blob announcements), see [`wire`];
//! - one bidirectional stream per blob request, backed by [`BlobIo`] (native
//!   resumable `.part` files with blake3 verification and atomic rename; web
//!   streaming sink with incremental blake3 hashing).

#[cfg(not(target_arch = "wasm32"))]
mod beacon;
mod blobs;
mod board_policy;
mod keeper;
mod lod;
mod mesh;
mod node;
mod rt;
mod webrtc;
#[cfg(not(target_arch = "wasm32"))]
mod wan;
mod web_blobs;
pub use web_blobs::open_kept_blob;
mod wire;
#[cfg(test)]
mod wire_snapshot;

pub use blobs::{BlobIo, BlobSink, Elsewhere, BlobSource, BoxFuture, SinkOutcome};
pub use board_policy::BoardRelay;
pub use ref_keep::ALPN_KEEP;
pub use wire::LiveFrame;

/// Capability tag advertised in `e18ref/2` `Hello.tags` for v2 sharing & comments sync:
/// `blake3("miref-cap:share-2")[..16]`.
pub fn cap_share2() -> [u8; 16] {
    let h = blake3::hash(b"miref-cap:share-2");
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.as_bytes()[..16]);
    out
}

#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
use anyhow::{Result, anyhow};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc;
use std::time::Duration;

/// QUIC application protocol id.
pub const ALPN: &[u8] = b"e18ref/2";
/// UDP port of the LAN beacon (multicast group `beacon::GROUP` + broadcast).
pub const DISCOVERY_PORT: u16 = 47181;
/// Most blob downloads running at once. Each file waits one round trip before its bytes flow (~150 ms on the
/// relay, 10-20 ms of transfer for a 90 KB image), so more streams, not more bandwidth, bring images sooner.
pub const MAX_PARALLEL_BLOBS: usize = 32;
/// Most blobs a browser sends at once; further requests wait their turn.
pub const MAX_WEB_SERVES: usize = 2;
/// Most keeper blob streams (uploads + downloads) running at once; the keeper serves 32 per connection.
/// Pages too: 2 left a first open's images ~2 s later than 4 (keeper Q2 step 2, 50 images).
pub const MAX_KEEPER_BLOBS: usize = 24;
/// Most keeper uploads among them: the keeper refuses a board's further uploads while too many of them are unfinished.
pub const MAX_KEEPER_UPLOADS: usize = 8;
/// Largest ephemeral live-edit payload carried inside `Ctrl::PresenceLive`.
pub const MAX_LIVE_PRESENCE_BYTES: usize = 64 * 1024;

const LINK_PREFIX: &str = "miref://board/";

/// `Send` on native targets, unconstrained on single-threaded wasm32.
#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSend: Send {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + ?Sized> MaybeSend for T {}

/// `Send` on native targets, unconstrained on single-threaded wasm32.
#[cfg(target_arch = "wasm32")]
pub trait MaybeSend {}
#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> MaybeSend for T {}

/// `Send + Sync` on native targets, unconstrained on single-threaded wasm32.
#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSendSync: Send + Sync {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + Sync + ?Sized> MaybeSendSync for T {}

/// `Send + Sync` on native targets, unconstrained on single-threaded wasm32.
#[cfg(target_arch = "wasm32")]
pub trait MaybeSendSync {}
#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> MaybeSendSync for T {}

/// Controls which wanted blobs the scheduler fetches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlobPolicy {
    /// Fetch prioritized blobs first, then every remaining wanted blob (desktop default).
    #[default]
    All,
    /// Fetch only hashes from the most recent `prioritize_blobs` call, newest request first,
    /// forgetting unprioritized hashes until they are prioritised again (web viewer).
    Visible,
}

/// Who is behind a node (shown on cursors and avatars).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserInfo {
    pub user_id: String,
    pub name: String,
    pub color: [u8; 3],
}

/// Where blobs live on this machine. `path` is the final location; the
/// download writes `<path>.part` next to it and renames on success.
#[cfg(not(target_arch = "wasm32"))]
pub trait BlobStore: Send + Sync + 'static {
    fn path(&self, board: &str, hash: &str) -> PathBuf;
    fn has(&self, board: &str, hash: &str) -> bool;
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct SyncConfig {
    /// Node secret key file (created on first start).
    pub key_path: PathBuf,
    /// `None` = LAN only (no relay). `"n0"` = n0 public relays, else a relay URL.
    pub relay_url: Option<String>,
    pub user: UserInfo,
    pub blobs: Arc<dyn BlobStore>,
}

/// Configuration for starting a relay-only sync endpoint in a browser (wasm32).
#[cfg(target_arch = "wasm32")]
#[derive(Clone)]
pub struct WebConfig {
    /// 32-byte Ed25519 node secret key.
    pub key: [u8; 32],
    /// `"n0"` or `"default"` for the public relay map, or a custom relay URL.
    pub relay_url: String,
    pub user: UserInfo,
    pub blobs: Arc<dyn BlobIo>,
    pub policy: BlobPolicy,
    /// When `false`, the node never announces `Have` and answers blob requests with `Missing`.
    /// Change it later with [`SyncHandle::set_serve`]. A web node serves only the hashes given
    /// to [`SyncHandle::have_blobs`] (downloads are not announced on their own), at most
    /// [`MAX_WEB_SERVES`] at once.
    pub serve: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Presence {
    pub user: UserInfo,
    /// canvas (world) coordinates
    pub cursor: Option<[f64; 2]>,
    /// x, y, w, h in canvas coordinates
    pub drag_rect: Option<[f64; 4]>,
    pub selection: Vec<String>,
    /// x, y, w, h in canvas coordinates
    pub viewport: [f64; 4],
    /// Optional versioned ephemeral live-edit payload (empty when idle).
    /// Travels in `Ctrl::PresenceLive` (index 9) only to peers that advertised
    /// `CAP_PRESENCE_LIVE`; v1 `Ctrl::Presence` (index 4) never carries it.
    pub live: Vec<u8>,
}

/// One image entry known to the board keeper, for download or upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptBlob {
    pub hash: String,
    pub id: [u8; 16],
    pub key: [u8; 32],
    pub upload: bool,
}

/// How traffic with one peer travels right now, fastest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PeerPath {
    /// A local-network address.
    Lan,
    /// Straight over the Internet (hole punched, port mapped or IPv6).
    Direct,
    /// Direct over a WebRTC data channel.
    WebRtc,
    /// Forwarded by a relay server.
    Relay,
}

impl PeerPath {
    /// Stable diagnostic name for the selected path.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::Direct => "direct",
            Self::WebRtc => "webrtc",
            Self::Relay => "relay",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SyncEvent {
    PeerUp {
        board: String,
        node: String,
        user: UserInfo,
    },
    PeerDown {
        board: String,
        node: String,
    },
    /// A peer joined with this doc version: reply with
    /// `send_doc_to(node, board.export_since(version))`.
    DocHello {
        board: String,
        node: String,
        version: Vec<u8>,
    },
    DocUpdate {
        board: String,
        node: String,
        bytes: Vec<u8>,
    },
    PeerCaps { board: String, node: String, share2: bool },
    /// Local only: the path to a joined peer became known or changed. Comes after its `PeerUp`.
    PeerPath { board: String, node: String, path: PeerPath },
    CommentsHello { board: String, node: String, version: Vec<u8> },
    CommentsUpdate { board: String, node: String, bytes: Vec<u8> },
    Presence {
        board: String,
        node: String,
        presence: Presence,
    },
    LiveFrame { board: String, node: String, bytes: Vec<u8> },
    /// A connected peer has this board open, whether or not it is admitted yet.
    PeerSeen {
        board: String,
        node: String,
    },
    /// An access-control message from a peer. `node` is authenticated by the connection.
    Access {
        board: String,
        node: String,
        bytes: Vec<u8>,
    },
    BlobReady {
        board: String,
        hash: String,
    },
    BlobProgress {
        board: String,
        hash: String,
        done: u64,
        total: u64,
    },
    /// Local only (nothing on the wire): peer `node` has read the whole blob from this
    /// device and acknowledged every byte, or announced `Have` for a blob this device holds.
    /// Not raised for a refused or broken transfer.
    BlobServed {
        board: String,
        hash: String,
        node: String,
    },
    /// Keeper connection is up and `Open` was sent for `board`.
    KeeperUp {
        board: String,
    },
    /// Keeper connection dropped for `board`.
    KeeperDown {
        board: String,
    },
    /// One undecoded postcard `FromKeeper` frame routed to `board`.
    KeeperFrame {
        board: String,
        bytes: Vec<u8>,
    },
    /// The keeper connection kept for the signed-in account is up: its `Hello` carried both the
    /// device-add and the account capability. Sent after every connect, and at once when
    /// [`SyncHandle::keeper_account`] reuses a connection a board already holds.
    KeeperAccountUp,
    /// One undecoded postcard `FromKeeper` frame that belongs to no open board (`Mine`, `KeyReg`,
    /// `Device*`, `Account`, and `Card`/`CardAck` of a keep no board has).
    KeeperAccountFrame {
        bytes: Vec<u8>,
    },
    /// A `Ctrl::Keep` record received from a confirmed peer on `board`.
    KeepRecord {
        board: String,
        node: String,
        bytes: Vec<u8>,
    },
    /// A keeper blob upload finished (`ct_hash` is the blake3 hash of the ciphertext).
    KeptBlob {
        board: String,
        hash: String,
        ok: bool,
        ct_hash: [u8; 32],
    },
    Error(String),
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;
#[cfg(target_arch = "wasm32")]
pub(crate) type Wake = Arc<dyn Fn()>;

#[derive(Clone)]
enum EventTx {
    #[cfg(not(target_arch = "wasm32"))]
    Std(mpsc::Sender<SyncEvent>),
    #[cfg(target_arch = "wasm32")]
    Async(tokio::sync::mpsc::UnboundedSender<SyncEvent>),
}

/// Event sink shared by the background tasks: queue + optional wake callback.
#[derive(Clone)]
pub(crate) struct Events {
    tx: EventTx,
    wake: Arc<Mutex<Option<Wake>>>,
}

impl Events {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn new_std(tx: mpsc::Sender<SyncEvent>) -> Self {
        Self { tx: EventTx::Std(tx), wake: Arc::new(Mutex::new(None)) }
    }

    #[cfg(target_arch = "wasm32")]
    fn new_async(tx: tokio::sync::mpsc::UnboundedSender<SyncEvent>) -> Self {
        Self { tx: EventTx::Async(tx), wake: Arc::new(Mutex::new(None)) }
    }

    pub(crate) fn send(&self, e: SyncEvent) {
        match &self.tx {
            #[cfg(not(target_arch = "wasm32"))]
            EventTx::Std(tx) => {
                let _ = tx.send(e);
            }
            #[cfg(target_arch = "wasm32")]
            EventTx::Async(tx) => {
                let _ = tx.send(e);
            }
        }
        self.wake();
    }

    /// Wake the shell without an event: board-scoped transport errors are drained by the broker
    /// (`SyncHandle::take_board_errors`) and must not turn into a `SyncEvent::Error`, which clears
    /// every board's sync session in the core.
    pub(crate) fn wake(&self) {
        let wake = self.wake.lock().expect("wake lock").clone();
        if let Some(w) = wake {
            w();
        }
    }

    pub(crate) fn set_wake(&self, f: Wake) {
        *self.wake.lock().expect("wake lock") = Some(f);
    }
}

pub(crate) enum Command {
    Join { board: String, version: Vec<u8>, peers: Vec<String> },
    Leave(String),
    Allowed(String, Option<Vec<String>>),
    Doc { board: String, bytes: Vec<u8>, to: Option<String> },
    CommentsJoin { board: String, version: Vec<u8> },
    CommentsDoc { board: String, bytes: Vec<u8>, to: Option<String> },
    Presence(String, Presence),
    Have(String, Vec<String>),
    Want(String, Vec<String>),
    /// Assets on this person's screen: downloaded before the rest.
    Prioritize(String, Vec<String>),
    Access { board: String, node: String, bytes: Vec<u8> },
    Live { board: String, bytes: Vec<u8>, area: Option<[f32; 4]> },
    UpdateUser(UserInfo),
    SetServe(bool),
    /// `board`'s relay setting changed in the shared policy map; re-plan the endpoint's relay map.
    BoardRelay(String),
    /// Nudge reconnect immediately (e.g. browser `online` / `visibilitychange`).
    Reconnect,
    KeeperSet(Option<String>),
    KeeperAccount(Option<String>),
    KeeperAccountSend(Vec<u8>),
    KeeperOpen { board: String, keep: [u8; 16], proof: Option<Vec<u8>>, after: u64 },
    KeeperClose(String),
    KeeperSend { board: String, frame: Vec<u8> },
    KeeperBlobs { board: String, blobs: Vec<KeptBlob> },
    SendKeep { board: String, bytes: Vec<u8> },
}

/// Cheap to clone; every method returns at once.
#[derive(Clone)]
pub struct SyncHandle {
    tx: tokio::sync::mpsc::UnboundedSender<node::Msg>,
    events: Events,
    id: EndpointId,
    ep: Arc<EpSlot>,
}

/// Endpoint state shared by the handle and the node task.
pub(crate) struct EpSlot {
    /// the current endpoint (replaced on a relay rebind)
    pub(crate) ep: Mutex<Endpoint>,
    /// Relay put into legacy `SyncHandle::ticket()` while the endpoint has no home relay yet: the
    /// custom relay, or the last home relay seen, so a ticket made during a rebind still has one.
    pub(crate) relay: Mutex<Option<iroh::RelayUrl>>,
    /// Last built-in n0 home relay seen on the endpoint (kept separate from custom relays so a
    /// sibling custom-relay tab can never leak its private URL into an `N0` board's ticket).
    pub(crate) n0_relay: Mutex<Option<iroh::RelayUrl>>,
    /// Our public addresses when this network has several Internet lines (`wan`), else empty.
    pub(crate) wan: Mutex<std::collections::BTreeSet<std::net::SocketAddr>>,
    /// set when the node task has ended
    pub(crate) stopped: AtomicBool,
    /// Relay setting of every board on this one node (see [`BoardRelay`]).
    pub(crate) policies: Mutex<board_policy::BoardPolicies>,
    /// Custom relays already on the endpoint's relay map: only those go into a board's ticket.
    pub(crate) verified: Mutex<std::collections::HashSet<iroh::RelayUrl>>,
    /// Board-scoped transport errors (e.g. an unreachable custom relay) the shell drains per board.
    pub(crate) board_errors: Mutex<std::collections::HashMap<String, String>>,
    /// Counters of the current endpoint's WebRTC carrier; follows a relay rebind (new endpoint, new carrier).
    rtc_carrier: Mutex<Option<webrtc::WebRtcTransport>>,
}

impl EpSlot {
    pub(crate) fn set_rtc_carrier(&self, carrier: Option<webrtc::WebRtcTransport>) {
        *self.rtc_carrier.lock().expect("rtc carrier lock") = carrier;
    }
    pub(crate) fn rtc_carrier(&self) -> Option<webrtc::WebRtcTransport> {
        self.rtc_carrier.lock().expect("rtc carrier lock").clone()
    }
    pub(crate) fn new(ep: &Endpoint, relay: Option<iroh::RelayUrl>, default: BoardRelay) -> Arc<Self> {
        let verified: std::collections::HashSet<iroh::RelayUrl> = default.custom().cloned().into_iter().collect();
        Arc::new(Self {
            ep: Mutex::new(ep.clone()),
            relay: Mutex::new(relay),
            n0_relay: Mutex::new(None),
            wan: Mutex::default(),
            stopped: AtomicBool::new(false),
            policies: Mutex::new(board_policy::BoardPolicies::new(default)),
            verified: Mutex::new(verified),
            board_errors: Mutex::new(std::collections::HashMap::new()),
            rtc_carrier: Mutex::new(None),
        })
    }
    pub(crate) fn relay(&self) -> Option<iroh::RelayUrl> {
        self.relay.lock().expect("relay lock").clone()
    }
    pub(crate) fn n0_relay(&self) -> Option<iroh::RelayUrl> {
        self.n0_relay.lock().expect("n0 relay lock").clone()
    }
    /// The endpoint address a ticket for `board` carries (LAN-only boards keep no relay URL).
    pub(crate) fn ticket_addr(&self, board: &str) -> EndpointAddr {
        let addr = self.ep.lock().expect("ep lock").addr();
        let n0_home = self.n0_relay();
        let verified = self.verified.lock().expect("relay verified lock");
        let addr = self
            .policies
            .lock()
            .expect("board policy lock")
            .ticket_addr(board, addr, n0_home.as_ref(), |url| verified.contains(url));
        self.without_wan(addr)
    }
    /// A ticket from a network with several lines names the relay and not our public addresses.
    /// A guest dialing them sends to us first, and such a router then blocks that peer for a minute;
    /// through the relay both sides agree first and the direct path opens at once.
    fn without_wan(&self, addr: EndpointAddr) -> EndpointAddr {
        board_policy::without_public(addr, &self.wan.lock().expect("wan lock"))
    }
}

impl SyncHandle {
    /// Bytes handed to and received from the initial WebRTC carrier, for debug diagnostics.
    /// Follows a relay rebind to the new endpoint's carrier; `None` when WebRTC is off or the endpoint is closed.
    #[cfg(debug_assertions)]
    pub fn webrtc_bytes(&self) -> Option<(u64, u64)> {
        if self.ep.ep.lock().expect("ep lock").is_closed() {
            return None;
        }
        self.ep.rtc_carrier().map(|rtc| {
            let stats = rtc.stats();
            (stats.sent_bytes.load(Ordering::Relaxed), stats.recv_bytes.load(Ordering::Relaxed))
        })
    }

    pub fn node_id(&self) -> String {
        self.id.to_string()
    }
    /// Shareable address of this node (hex), for manual joins / `?peer=` links.
    pub fn ticket(&self) -> String {
        let addr = self.ep.ep.lock().expect("ep lock").addr();
        encode_ticket(&self.ep.without_wan(with_relay(addr, self.ep.relay().as_ref())))
    }
    /// Ticket for one board: a LAN-only board's ticket carries no relay URL at all, an internet
    /// board's names that board's custom relay (once it is on the endpoint) or the home relay.
    pub fn ticket_for_board(&self, board: &str) -> String {
        encode_ticket(&self.ep.ticket_addr(board))
    }
    /// Set (or clear) the relay setting of one board on this shared node.
    ///
    /// `None`/`""` = LAN only, `"n0"`/`"default"` = the n0 public set, anything else = a custom
    /// relay URL (see [`BoardRelay::parse`]). A custom relay is probed off-side before the endpoint
    /// joins it: an unreachable one only fails this board, surfaced with
    /// [`take_board_error`](Self::take_board_error), and never stops the node or drops other boards.
    pub fn set_board_relay(&self, board: &str, relay: Option<&str>) -> Result<(), String> {
        if !valid_board_id(board) {
            return Err(format!("invalid board id {board:?}"));
        }
        let relay = BoardRelay::parse(relay)?;
        self.ep.policies.lock().expect("board policy lock").set(board, relay);
        self.cmd(Command::BoardRelay(board.into()));
        Ok(())
    }
    /// The relay setting `board` currently follows.
    pub fn board_relay(&self, board: &str) -> BoardRelay {
        self.ep.policies.lock().expect("board policy lock").get(board)
    }
    /// The relay setting a board without its own follows (the single-board/web default).
    pub fn default_relay(&self) -> BoardRelay {
        self.ep.policies.lock().expect("board policy lock").default_relay().clone()
    }
    /// Forget `board`'s own relay setting: it follows the node default again.
    pub fn clear_board_relay(&self, board: &str) {
        let existed = self.ep.policies.lock().expect("board policy lock").remove(board).is_some();
        self.ep.board_errors.lock().expect("board error lock").remove(board);
        if existed {
            self.cmd(Command::BoardRelay(board.into()));
        }
    }
    /// Take the last transport error of `board` (an unreachable custom relay, ...), if any.
    pub fn take_board_error(&self, board: &str) -> Option<String> {
        self.ep.board_errors.lock().expect("board error lock").remove(board)
    }
    /// Take every board-scoped transport error, e.g. after a wake.
    pub fn take_board_errors(&self) -> Vec<(String, String)> {
        self.ep.board_errors.lock().expect("board error lock").drain().collect()
    }
    /// True once the node has stopped (after `shutdown`, or after a start error such as a relay
    /// that never came online). A stopped handle does nothing; start a new one.
    pub fn is_stopped(&self) -> bool {
        self.ep.stopped.load(Ordering::Acquire)
    }
    /// Join a board. `version` is the local Loro version (sent in DocHello);
    /// calling again updates it. `peers`: tickets or node ids to dial.
    pub fn join(&self, board: &str, version: Vec<u8>, peers: Vec<String>) {
        self.cmd(Command::Join { board: board.into(), version, peers });
    }
    pub fn leave(&self, board: &str) {
        self.cmd(Command::Leave(board.into()));
    }
    /// `None` (default) = anyone with the board id may sync.
    pub fn set_allowed(&self, board: &str, node_ids: Option<Vec<String>>) {
        self.cmd(Command::Allowed(board.into(), node_ids));
    }
    pub fn send_doc(&self, board: &str, bytes: Vec<u8>) {
        self.cmd(Command::Doc { board: board.into(), bytes, to: None });
    }
    pub fn send_doc_to(&self, board: &str, node: &str, bytes: Vec<u8>) {
        self.cmd(Command::Doc { board: board.into(), bytes, to: Some(node.into()) });
    }
    pub fn join_comments(&self, board: &str, version: Vec<u8>) { self.cmd(Command::CommentsJoin { board: board.into(), version }); }
    pub fn send_comments(&self, board: &str, bytes: Vec<u8>) { self.cmd(Command::CommentsDoc { board: board.into(), bytes, to: None }); }
    pub fn send_comments_to(&self, board: &str, node: &str, bytes: Vec<u8>) {
        self.cmd(Command::CommentsDoc { board: board.into(), bytes, to: Some(node.into()) });
    }
    /// Send an access-control message to one connected peer.
    pub fn send_access(&self, board: &str, node: &str, bytes: Vec<u8>) {
        self.cmd(Command::Access { board: board.into(), node: node.into(), bytes });
    }
    /// Latest presence wins; sent at most ~30 times a second.
    pub fn send_presence(&self, board: &str, p: Presence) {
        self.cmd(Command::Presence(board.into(), p));
    }
    /// `area` is the moving content in canvas coordinates, used to skip peers looking elsewhere.
    pub fn send_live(&self, board: &str, bytes: Vec<u8>, area: Option<[f32; 4]>) {
        self.cmd(Command::Live { board: board.into(), bytes, area });
    }
    /// Announce blobs this node can serve. While serving is off they are remembered and
    /// announced when [`set_serve`](Self::set_serve)`(true)` turns it on.
    pub fn have_blobs(&self, board: &str, hashes: Vec<String>) {
        self.cmd(Command::Have(board.into(), hashes));
    }
    /// Turn serving blobs on or off (e.g. when the access record makes this device an
    /// editor or a viewer). Off: no `Have` goes out and every request gets `Missing`.
    pub fn set_serve(&self, on: bool) {
        self.cmd(Command::SetServe(on));
    }
    /// Fetch blobs from any peer that has them (retried until they arrive).
    pub fn want_blobs(&self, board: &str, hashes: Vec<String>) {
        self.cmd(Command::Want(board.into(), hashes));
    }
    pub fn prioritize_blobs(&self, board: &str, hashes: Vec<String>) {
        self.cmd(Command::Prioritize(board.into(), hashes));
    }
    /// Update the local user's display name or cursor colour and re-announce to connected peers.
    pub fn update_user(&self, user: UserInfo) {
        self.cmd(Command::UpdateUser(user));
    }
    /// Called after every event (e.g. UI repaint or `Host.wake()`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_wake(&self, f: Box<dyn Fn() + Send + Sync>) {
        self.events.set_wake(Arc::from(f));
    }
    /// Called after every event (e.g. `Host.wake()`).
    #[cfg(target_arch = "wasm32")]
    pub fn set_wake(&self, f: Box<dyn Fn()>) {
        self.events.set_wake(Arc::from(f));
    }
    /// Reset dial backoffs and probe the network / relay right away (e.g. on browser `online`).
    pub fn reconnect(&self) {
        self.cmd(Command::Reconnect);
    }
    /// Set or clear the board keeper address (`"<node id>@<relay url>"`); `None` disables it.
    /// A malformed address clears any previous address and emits `SyncEvent::Error`.
    pub fn keeper_set(&self, addr: Option<String>) {
        self.cmd(Command::KeeperSet(addr));
    }
    /// Open `board` at the keeper with `keep` id, optional encoded `LinkProof`, and cursor `after`.
    /// Calling again for the same board sets `after` verbatim (allowing the core to rewind).
    pub fn keeper_open(&self, board: &str, keep: [u8; 16], proof: Option<Vec<u8>>, after: u64) {
        self.cmd(Command::KeeperOpen { board: board.into(), keep, proof, after });
    }
    /// Close `board` at the keeper. Closes the keeper connection when no board remains open.
    pub fn keeper_close(&self, board: &str) {
        self.cmd(Command::KeeperClose(board.into()));
    }
    /// Send one postcard-encoded `ToKeeper` frame made by the core.
    /// Frames sent while the keeper connection is down are dropped; the core owns sending
    /// and resending unacknowledged frames on `SyncEvent::KeeperUp`.
    pub fn keeper_send(&self, board: &str, frame: Vec<u8>) {
        self.cmd(Command::KeeperSend { board: board.into(), frame });
    }
    /// Keep a connection to `addr` for the signed-in account even while no board uses it (it starts
    /// the transport when no board did), shared with boards on the same keeper; `None` stops keeping
    /// it and boards keep theirs. Each connect reports `SyncEvent::KeeperAccountUp` once the keeper's
    /// `Hello` shows the device-add and account capabilities.
    ///
    /// One handle keeps one keeper connection: when boards already name a keeper, the account shares
    /// that connection, as the desktop's default keeper is the same for both.
    pub fn keeper_account(&self, addr: Option<String>) {
        self.cmd(Command::KeeperAccount(addr));
    }
    /// Send one postcard-encoded `ToKeeper` frame that belongs to no board on that connection.
    /// Dropped when the connection is down (or before the keeper's `Hello`); the core sends again on
    /// `SyncEvent::KeeperAccountUp`.
    pub fn keeper_account_send(&self, frame: Vec<u8>) {
        self.cmd(Command::KeeperAccountSend(frame));
    }
    /// Replace the keeper's blob list (downloadable and uploadable) for `board`.
    pub fn keeper_blobs(&self, board: &str, blobs: Vec<KeptBlob>) {
        self.cmd(Command::KeeperBlobs { board: board.into(), blobs });
    }
    /// Send a signed keep record (`Ctrl::Keep`) to confirmed peers that advertised `CAP_KEEP`.
    pub fn send_keep(&self, board: &str, bytes: Vec<u8>) {
        self.cmd(Command::SendKeep { board: board.into(), bytes });
    }
    /// Stop this endpoint: closes connections, ends the node and its event stream.
    pub fn shutdown(&self) {
        let _ = self.tx.send(node::Msg::Shutdown);
    }
    fn cmd(&self, c: Command) {
        let _ = self.tx.send(node::Msg::Cmd(c));
    }
}

/// Start the endpoint on its own runtime thread (with LAN UDP beacon discovery).
#[cfg(not(target_arch = "wasm32"))]
pub fn start(cfg: SyncConfig) -> Result<(SyncHandle, mpsc::Receiver<SyncEvent>)> {
    start_with_beacon(cfg, true)
}

/// Start the endpoint without LAN UDP beacon discovery (ticket / relay connections only).
#[cfg(not(target_arch = "wasm32"))]
pub fn start_without_beacon(cfg: SyncConfig) -> Result<(SyncHandle, mpsc::Receiver<SyncEvent>)> {
    start_with_beacon(cfg, false)
}

#[cfg(not(target_arch = "wasm32"))]
fn start_with_beacon(cfg: SyncConfig, use_beacon: bool) -> Result<(SyncHandle, mpsc::Receiver<SyncEvent>)> {
    let default_relay = BoardRelay::parse(cfg.relay_url.as_deref()).map_err(|e| anyhow!("{e}"))?;
    let key = load_key(&cfg.key_path)?;
    let (etx, erx) = mpsc::channel();
    let events = Events::new_std(etx);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("miref-sync").enable_all().build()?;
    let (ep, rtc) = rt
        .block_on(async { rt::timeout(Duration::from_secs(15), bind_native(cfg.relay_url.as_deref(), key)).await })
        .context("sync endpoint startup timed out")??;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let id = ep.id();
    let ep_slot = EpSlot::new(&ep, custom_relay(cfg.relay_url.as_deref()), default_relay.clone());
    let handle = SyncHandle {
        tx: tx.clone(), events: events.clone(), id, ep: ep_slot.clone(),
    };
    ep_slot.set_rtc_carrier(rtc.as_ref().map(|setup| setup.transport.clone()));
    let node_cfg = node::NodeConfig {
        relay_url: cfg.relay_url,
        default_relay,
        user: cfg.user,
        blobs: Arc::new(blobs::fs::FsBlobIo::new(cfg.blobs)),
        policy: BlobPolicy::All,
        serve: true,
        announced_only: false,
        max_serves: None,
    };
    std::thread::Builder::new().name("miref-sync-main".into()).spawn(move || {
        rt.block_on(node::run(ep, ep_slot, node_cfg, events, tx, rx, rtc, use_beacon));
    })?;
    Ok((handle, erx))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn bind_endpoint(relay_url: Option<&str>, key: SecretKey) -> Result<Endpoint> {
    Ok(bind_endpoint_rtc(relay_url, key).await?.0)
}

/// Like [`bind_endpoint`], and also returns the WebRTC carrier when the startup switch is on. With
/// the switch off (default) no custom transport is registered and the endpoint binds as before.
pub(crate) async fn bind_endpoint_rtc(relay_url: Option<&str>, key: SecretKey) -> Result<(Endpoint, Option<node::rtc::Setup>)> {
    #[cfg(not(target_arch = "wasm32"))]
    let rtc_cfg = webrtc::WebRtcConfig::from_env();
    #[cfg(target_arch = "wasm32")]
    let rtc_cfg = webrtc::WebRtcConfig::from_local_storage();
    let rtc = rtc_cfg.enabled.then(webrtc::WebRtcTransport::new);
    let lookup = iroh::address_lookup::memory::MemoryLookup::new();
    let relay = BoardRelay::parse(relay_url).map_err(|e| anyhow!("{e}"))?;
    #[cfg(target_arch = "wasm32")]
    if relay.is_lan_only() {
        return Err(anyhow!("missing relay url"));
    }
    // Same settings the WebRTC tests run with; with the carrier off this is the relay-only config.
    let transport = webrtc::transport_config(rtc.is_some())?.build();
    let mut builder = relay_builder(relay).secret_key(key).alpns(vec![ALPN.to_vec()]).transport_config(transport);
    if let Some(t) = &rtc {
        builder = builder.add_custom_transport(Arc::new(t.clone())).address_lookup(lookup.clone());
    }
    let setup = rtc.map(|transport| node::rtc::Setup { transport, lookup, stun_urls: rtc_cfg.stun_urls });
    Ok((builder.bind().await?, setup))
}

#[cfg(not(target_arch = "wasm32"))]
async fn bind_native(relay_url: Option<&str>, key: SecretKey) -> Result<(Endpoint, Option<node::rtc::Setup>)> {
    let (ep, rtc) = bind_endpoint_rtc(relay_url, key).await?;
    // A single custom relay needs no wait for the first net report (~3 s): warm_relay registers us
    // on it at once, and the node stops with an error if it never comes online. The n0 relays
    // still need the report to pick one.
    if let Some(url) = custom_relay(relay_url) {
        warm_relay(&ep, url);
    } else if let Some(relay) = relay_url.map(str::trim).filter(|relay| !relay.is_empty()) {
        if rt::timeout(Duration::from_secs(8), ep.online()).await.is_err() {
            ep.close().await;
            return Err(anyhow!(relay_connect_error(relay)));
        }
    }
    Ok((ep, rtc))
}

const N0_API_KEY: Option<&str> = match option_env!("MIREF_N0_API_KEY") {
    Some(key) => Some(key.trim_ascii()),
    None => None,
};

fn relay_builder(relay: BoardRelay) -> iroh::endpoint::Builder {
    use iroh::endpoint::presets;
    match relay {
        // Keep the relay transport available for inserts without dropping live LAN peers.
        BoardRelay::LanOnly => Endpoint::builder(presets::Minimal).relay_mode(iroh::RelayMode::Custom(iroh::RelayMap::empty())),
        BoardRelay::N0 => Endpoint::builder(presets::N0).relay_mode(n0_relay_mode(N0_API_KEY)),
        BoardRelay::Custom(url) => Endpoint::builder(presets::Minimal).relay_mode(iroh::RelayMode::custom([url])),
    }
}

/// Selects the n0 relay map. The paid shared-relay token is compile-time only and is never part
/// of a sync configuration, ticket, or user-visible relay setting.
fn n0_relay_mode(api_key: Option<&str>) -> iroh::RelayMode {
    match api_key.map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) => iroh::RelayMode::Custom(n0_relay_map(Some(key))),
        None => iroh::endpoint::default_relay_mode(),
    }
}

/// Returns the configured n0 map for relay additions after the endpoint has already started.
pub(crate) fn configured_n0_relay_map() -> iroh::RelayMap {
    n0_relay_map(N0_API_KEY)
}

fn n0_relay_map(api_key: Option<&str>) -> iroh::RelayMap {
    match api_key.map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) => iroh::defaults::prod::default_relay_map().with_auth_token(key),
        None => iroh::endpoint::default_relay_mode().relay_map(),
    }
}

/// Start a relay-only endpoint in a browser (wasm32): no threads, tasks run on
/// the browser event loop via `n0-future`.
#[cfg(target_arch = "wasm32")]
pub async fn start_web(cfg: WebConfig) -> Result<(SyncHandle, tokio::sync::mpsc::UnboundedReceiver<SyncEvent>)> {
    let key = SecretKey::from_bytes(&cfg.key);
    let (ep, rtc) = bind_endpoint_rtc(Some(&cfg.relay_url), key).await?;
    if rt::timeout(Duration::from_secs(10), ep.online()).await.is_err() {
        ep.close().await;
        return Err(anyhow!(relay_connect_error(&cfg.relay_url)));
    }
    let (etx, erx) = tokio::sync::mpsc::unbounded_channel();
    let events = Events::new_async(etx);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let id = ep.id();
    let default_relay = BoardRelay::parse(Some(&cfg.relay_url)).map_err(|e| anyhow!("{e}"))?;
    let ep_slot = EpSlot::new(&ep, custom_relay(Some(&cfg.relay_url)), default_relay.clone());
    let handle = SyncHandle {
        tx: tx.clone(), events: events.clone(), id, ep: ep_slot.clone(),
    };
    ep_slot.set_rtc_carrier(rtc.as_ref().map(|setup| setup.transport.clone()));
    let node_cfg = node::NodeConfig {
        relay_url: Some(cfg.relay_url),
        default_relay,
        user: cfg.user,
        blobs: cfg.blobs,
        policy: cfg.policy,
        serve: cfg.serve,
        announced_only: true,
        max_serves: Some(MAX_WEB_SERVES),
    };
    rt::spawn(node::run(ep, ep_slot, node_cfg, events, tx, rx, rtc));
    Ok((handle, erx))
}

/// The relay URL when `relay_url` names one custom relay (not the n0 set).
fn custom_relay(relay_url: Option<&str>) -> Option<iroh::RelayUrl> {
    BoardRelay::parse(relay_url).ok()?.custom().cloned()
}

fn relay_connect_error(relay: &str) -> String {
    format!("Could not connect to relay {relay}. Check the URL and network connection.")
}

/// An endpoint registers on its home relay only after its first net report (~3 s on a relay without
/// QAD), so until then peers dialing it through the relay get no answer. Sending anything through
/// `url` registers it at once (~0.3 s): dial a throwaway id there and drop the attempt.
pub(crate) fn warm_relay(ep: &Endpoint, url: iroh::RelayUrl) {
    let ep = ep.clone();
    rt::spawn(async move {
        let nobody = SecretKey::generate().public();
        let _ = rt::timeout(Duration::from_secs(3), ep.connect(EndpointAddr::new(nobody).with_relay_url(url), ALPN)).await;
    });
}

/// Off-side preflight of one custom relay: bind a throwaway endpoint that only uses `url`, wait for
/// it to register there, and close it. Nothing of the live endpoint (identity, relay map, open
/// connections) is touched, so an unreachable relay cannot stop the node or any other board.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn preflight_relay(url: &iroh::RelayUrl, wait: Duration) -> Result<()> {
    let ep = bind_endpoint(Some(url.as_str()), SecretKey::generate()).await?;
    let reachable = rt::timeout(wait, ep.online()).await.is_ok();
    ep.close().await;
    if reachable { Ok(()) } else { Err(anyhow!(relay_connect_error(url.as_str()))) }
}

/// `addr` with `relay` added when the endpoint has no home relay yet.
fn with_relay(addr: EndpointAddr, relay: Option<&iroh::RelayUrl>) -> EndpointAddr {
    match relay {
        Some(relay) if addr.relay_urls().next().is_none() => addr.with_relay_url(relay.clone()),
        _ => addr,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_key(p: &Path) -> Result<SecretKey> {
    if let Ok(b) = fs::read(p)
        && let Ok(a) = <[u8; 32]>::try_from(b.as_slice())
    {
        return Ok(SecretKey::from_bytes(&a));
    }
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    let k = SecretKey::generate();
    fs::write(p, k.to_bytes())?;
    Ok(k)
}

/// Node id corresponding to raw 32-byte key material.
pub fn node_id_from_key(key: &[u8; 32]) -> String {
    SecretKey::from_bytes(key).public().to_string()
}

/// Sign `message` with raw 32-byte key material. Returns lowercase hex.
pub fn sign_with_key(key: &[u8; 32], message: &[u8]) -> String {
    let signature = SecretKey::from_bytes(key).sign(message).to_bytes();
    signature.iter().map(|b| format!("{b:02x}")).collect()
}

/// This device's node id, creating its key on first use.
#[cfg(not(target_arch = "wasm32"))]
pub fn node_id_from_key_file(path: &Path) -> Result<String> {
    Ok(load_key(path)?.public().to_string())
}

/// Sign with this device's node key. Returns lowercase hex.
#[cfg(not(target_arch = "wasm32"))]
pub fn sign_with_key_file(path: &Path, message: &[u8]) -> Result<String> {
    let signature = load_key(path)?.sign(message).to_bytes();
    Ok(signature.iter().map(|b| format!("{b:02x}")).collect())
}

/// Check a signature made by `sign_with_key_file` or [`sign_with_key`] on the device `node`.
pub fn verify_node_signature(node: &str, message: &[u8], signature_hex: &str) -> bool {
    let Ok(key) = node.parse::<EndpointId>() else { return false };
    if signature_hex.len() != 128 {
        return false;
    }
    let bytes: Option<Vec<u8>> = (0..128)
        .step_by(2)
        .map(|i| u8::from_str_radix(signature_hex.get(i..i + 2)?, 16).ok())
        .collect();
    let Some(Ok(bytes)) = bytes.map(<[u8; 64]>::try_from) else { return false };
    key.verify(message, &iroh::Signature::from_bytes(&bytes)).is_ok()
}

/// The node a ticket (or bare node id) points at.
pub fn peer_node_id(peer: &str) -> Option<String> {
    decode_peer(peer).map(|addr| addr.id.to_string())
}

/// The first relay URL embedded in a ticket, if any.
pub fn ticket_relay_url(peer: &str) -> Option<String> {
    decode_peer(peer)?.relay_urls().next().map(ToString::to_string)
}

// ------------------------------------------------------------------ links

/// `miref://board/<id>[?peer=<ticket>]` → (id, ticket).
pub fn parse_link(link: &str) -> Result<(String, Option<String>)> {
    let rest = link.trim().strip_prefix(LINK_PREFIX).ok_or_else(|| anyhow!("not a miref board link"))?;
    let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
    let id = id.trim_end_matches('/');
    if !valid_board_id(id) {
        return Err(anyhow!("bad board id in link"));
    }
    let peer = query.split('&').find_map(|p| p.strip_prefix("peer=")).filter(|p| !p.is_empty()).map(str::to_owned);
    Ok((id.to_owned(), peer))
}

pub fn make_link(board: &str, peer: Option<&str>) -> String {
    match peer {
        Some(p) => format!("{LINK_PREFIX}{board}?peer={p}"),
        None => format!("{LINK_PREFIX}{board}"),
    }
}

/// Board ids travel in file paths on the far side: letters, digits, `-`, `_`.
pub(crate) fn valid_board_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Lowercase blake3 hex.
pub(crate) fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn encode_ticket(addr: &EndpointAddr) -> String {
    let bytes = postcard::to_stdvec(addr).unwrap_or_default();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A ticket (hex) or a bare node id.
pub(crate) fn decode_peer(s: &str) -> Option<EndpointAddr> {
    let s = s.trim();
    if let Ok(id) = s.parse::<EndpointId>() {
        return Some(EndpointAddr::new(id));
    }
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect();
    postcard::from_bytes(&bytes?).ok()
}

/// Board id as seen on the LAN beacon (the id itself stays private).
pub(crate) fn board_tag(board: &str) -> [u8; 16] {
    let h = blake3::hash(format!("miref-board:{board}").as_bytes());
    let mut t = [0; 16];
    t.copy_from_slice(&h.as_bytes()[..16]);
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    #[test]
    fn n0_relay_selection_without_key_uses_the_free_map() {
        for key in [None, Some(""), Some(" \n")] {
            assert_eq!(n0_relay_mode(key), iroh::endpoint::default_relay_mode());
        }
    }

    #[test]
    fn paid_n0_authenticates_every_relay_without_exposing_the_key() {
        const API_KEY: &str = "secret-test-key";
        let iroh::RelayMode::Custom(map) = n0_relay_mode(Some(" secret-test-key\n")) else {
            panic!("a key must select an authenticated n0 map");
        };
        let configs = map.relays::<Vec<_>>();
        assert_eq!(configs.len(), 4);
        assert!(configs.iter().all(|config| config.auth_token.as_deref() == Some(API_KEY)));
        let home = &configs[0].url;
        let id = SecretKey::from_bytes(&[3; 32]).public();
        let addr = board_policy::ticket_addr(&BoardRelay::N0, EndpointAddr::new(id), Some(home), |_| true);
        let ticket = encode_ticket(&addr);
        let link = make_link("board_42", Some(&ticket));
        let error = relay_connect_error(home.as_str());
        let encoded_key = ref_keep::encode_hex(API_KEY.as_bytes());
        for output in [&ticket, &link, &error] {
            assert!(!output.contains(API_KEY));
            assert!(!output.contains(&encoded_key));
        }
        assert_eq!(decode_peer(&ticket), Some(EndpointAddr::new(id).with_relay_url(home.clone())));
        assert_eq!(parse_link(&link).unwrap(), ("board_42".to_owned(), Some(ticket)));
        assert!(error.contains(home.as_str()));
    }

    #[test]
    fn ticket_made_before_the_home_relay_is_known_carries_the_custom_relay() {
        let id = SecretKey::from_bytes(&[3; 32]).public();
        let ip: SocketAddr = "192.168.1.42:54321".parse().unwrap();
        let relay = custom_relay(Some(" https://relay.miref.e18.us:8443\n")).unwrap();
        let early = with_relay(EndpointAddr::new(id).with_ip_addr(ip), Some(&relay));
        assert_eq!(early.relay_urls().collect::<Vec<_>>(), vec![&relay]);
        assert_eq!(early.ip_addrs().collect::<Vec<_>>(), vec![&ip]);
        // A home relay already known is kept; n0 and LAN-only add nothing.
        let other: iroh::RelayUrl = "https://other.example.com".parse().unwrap();
        let known = with_relay(EndpointAddr::new(id).with_relay_url(other.clone()), Some(&relay));
        assert_eq!(known.relay_urls().collect::<Vec<_>>(), vec![&other]);
        assert_eq!(custom_relay(Some(" N0 ")), None);
        assert_eq!(custom_relay(Some(" DEFAULT ")), None);
        assert_eq!(custom_relay(None), None);
    }

    #[test]
    fn ticket_round_trips_endpoint_id_relay_url_and_direct_addrs() {
        let key = SecretKey::from_bytes(&[7; 32]);
        let relay: iroh::RelayUrl = "https://relay.e18.us".parse().unwrap();
        let ip: SocketAddr = "192.168.1.42:54321".parse().unwrap();
        let addr = EndpointAddr::new(key.public()).with_relay_url(relay.clone()).with_ip_addr(ip);

        let ticket = encode_ticket(&addr);
        assert!(ticket.starts_with(&key.public().to_string()), "ticket must begin with 64-char hex EndpointId");
        let decoded = decode_peer(&ticket).expect("valid ticket");
        assert_eq!(decoded, addr);
        assert_eq!(peer_node_id(&ticket).as_deref(), Some(key.public().to_string().as_str()));
        assert_eq!(ticket_relay_url(&ticket).as_deref(), Some("https://relay.e18.us/"));

        let link = make_link("board_42", Some(&ticket));
        let (board, peer) = parse_link(&link).unwrap();
        assert_eq!(board, "board_42");
        assert_eq!(decode_peer(peer.as_deref().unwrap()), Some(addr));

        // Bare EndpointId still decodes with no relay URL; malformed tickets are rejected.
        let bare = key.public().to_string();
        assert_eq!(peer_node_id(&bare), Some(bare.clone()));
        assert_eq!(ticket_relay_url(&bare), None);
        assert!(decode_peer("not-a-ticket").is_none());
        assert!(decode_peer("deadbee").is_none());
    }

    #[test]
    fn raw_key_node_id_and_signature_verify() {
        let key = [42u8; 32];
        let node = node_id_from_key(&key);
        let sig = sign_with_key(&key, b"hello miref");
        assert!(verify_node_signature(&node, b"hello miref", &sig));
        assert!(!verify_node_signature(&node, b"tampered", &sig));
    }
}
