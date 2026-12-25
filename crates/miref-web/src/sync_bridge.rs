//! Mapping between `ref_core::net::{Out, In}` and `ref_sync::{SyncHandle, SyncEvent, BlobIo}`.
//!
//! Mirrors `spikes/gpui-native/src/services.rs` one-to-one, with these web-specific rules:
//! 1. `start_web` runs with `BlobPolicy::Visible`; serving is on only while this device may write
//!    (an editor, spec 6.6), switched with `SyncHandle::set_serve` when the role changes.
//! 2. The document goes out only while this device may write (a viewer never sends it).
//! 3. `HaveBlobs` is filtered by the caller's [`ServeScope`] before it reaches `run_net`.
//! 4. `SyncEvent::BlobReady` is suppressed here and only enters `ref-core` after JS calls
//!    `App.blobReady(board, hash)` once IndexedDB has committed the bytes.
#[cfg(target_arch = "wasm32")]
use crate::host::HostPort;
#[cfg(target_arch = "wasm32")]
use crate::store::StoreState;
use ref_core::net;
#[cfg(not(feature = "embed"))]
pub use ref_sync::SyncHandle;
use ref_sync::{SyncEvent, UserInfo};

/// An embedded board never has an endpoint: the running state cannot be built, and no network code is linked.
#[cfg(feature = "embed")]
pub enum SyncHandle {}
#[cfg(feature = "embed")]
impl std::ops::Deref for SyncHandle {
    type Target = ref_sync::SyncHandle;
    fn deref(&self) -> &Self::Target {
        match *self {}
    }
}
#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;

/// `PrioritizeBlobs` lists kept for tests and debugging (bounded: one per camera move).
const PRIORITIZE_HISTORY: usize = 16;
const DEFAULT_COLOR: [u8; 3] = [36, 88, 211];

/// Forward one `ref_core::net::Out` to a running `SyncHandle` (exact desktop parity).
pub fn apply_net_out(handle: &SyncHandle, user: &UserInfo, out: net::Out) {
    match out {
        net::Out::Start { .. } => {}
        net::Out::UpdateUser { user } => handle.update_user(to_user_info(&user)),
        net::Out::Join { board, version, peers } => handle.join(&board, version, peers),
        net::Out::Leave { board } => handle.leave(&board),
        net::Out::Allow { board, nodes } => handle.set_allowed(&board, nodes),
        net::Out::Doc { board, to: Some(node), bytes } => handle.send_doc_to(&board, &node, bytes),
        net::Out::Doc { board, to: None, bytes } => handle.send_doc(&board, bytes),
        net::Out::Access { board, node, bytes } => handle.send_access(&board, &node, bytes),
        net::Out::Presence { board, presence } => handle.send_presence(
            &board,
            ref_sync::Presence {
                user: user.clone(),
                cursor: presence.cursor,
                drag_rect: presence.drag_rect,
                selection: presence.selection,
                viewport: presence.viewport,
                live: presence.live,
            },
        ),
        net::Out::HaveBlobs { board, hashes } => handle.have_blobs(&board, hashes),
        net::Out::WantBlobs { board, hashes } => handle.want_blobs(&board, hashes),
        net::Out::PrioritizeBlobs { board, hashes } => handle.prioritize_blobs(&board, hashes),
        net::Out::Keeper { addr } => handle.keeper_set(addr),
        net::Out::KeepOpen { board, keep, proof, after } => handle.keeper_open(&board, keep, proof, after),
        net::Out::KeepClose { board } => handle.keeper_close(&board),
        net::Out::KeepSend { board, frame } => handle.keeper_send(&board, frame),
        net::Out::KeepAccount { .. } | net::Out::KeepAccountSend { .. } => {}
        net::Out::KeepBlobs { board, blobs } => handle.keeper_blobs(
            &board,
            blobs
                .into_iter()
                .map(|b| ref_sync::KeptBlob { hash: b.hash, id: b.id, key: b.key, upload: b.upload })
                .collect(),
        ),
        net::Out::KeepRecord { board, bytes } => handle.send_keep(&board, bytes),
        net::Out::CommentsJoin { board, version } => handle.join_comments(&board, version),
        net::Out::CommentsDoc { board, to: Some(node), bytes } => handle.send_comments_to(&board, &node, bytes),
        net::Out::CommentsDoc { board, to: None, bytes } => handle.send_comments(&board, bytes),
    }
}

/// Map one `ref_sync::SyncEvent` into `ref_core::net::In`.
///
/// `SyncEvent::BlobReady` returns `None` on web: `BlobReady` is raised only when JS calls
/// `App.blobReady(board, hash)` after the bytes are persisted in IndexedDB.
pub fn map_sync_event(event: SyncEvent) -> Option<net::In> {
    Some(match event {
        SyncEvent::PeerUp { board, node, user } => net::In::PeerUp {
            board,
            node,
            user: to_peer_user(user),
        },
        SyncEvent::PeerDown { board, node } => net::In::PeerDown { board, node },
        SyncEvent::PeerSeen { board, node } => net::In::PeerSeen { board, node },
        SyncEvent::DocHello { board, node, version } => net::In::DocHello { board, node, version },
        SyncEvent::DocUpdate { board, node, bytes } => net::In::DocUpdate { board, node, bytes },
        SyncEvent::Presence { board, node, presence } => net::In::Presence {
            board,
            node,
            presence: net::Presence {
                cursor: presence.cursor,
                drag_rect: presence.drag_rect,
                selection: presence.selection,
                viewport: presence.viewport,
                live: presence.live,
            },
        },
        SyncEvent::Access { board, node, bytes } => net::In::Access { board, node, bytes },
        SyncEvent::BlobReady { .. } => return None,
        SyncEvent::BlobProgress { board, hash, done, total } => {
            net::In::BlobProgress { board, hash, done, total }
        }
        SyncEvent::BlobServed { board, hash, node } => net::In::BlobServed { board, hash, node },
        SyncEvent::Error(msg) => net::In::Error(msg),
        SyncEvent::LiveFrame { .. } => return None,
        SyncEvent::PeerCaps { board, node, share2 } => net::In::PeerCaps { board, node, share2 },
        SyncEvent::PeerPath { board, node, path } => net::In::PeerPath {
            board,
            node,
            path: match path {
                ref_sync::PeerPath::Lan => net::PeerPath::Lan,
                ref_sync::PeerPath::Direct => net::PeerPath::Direct,
                ref_sync::PeerPath::WebRtc => net::PeerPath::WebRtc,
                ref_sync::PeerPath::Relay => net::PeerPath::Relay,
            },
        },
        SyncEvent::CommentsHello { board, node, version } => net::In::CommentsHello { board, node, version },
        SyncEvent::CommentsUpdate { board, node, bytes } => net::In::CommentsUpdate { board, node, bytes },
        SyncEvent::KeeperUp { board } => net::In::KeeperUp { board },
        SyncEvent::KeeperDown { board } => net::In::KeeperDown { board },
        SyncEvent::KeeperFrame { board, bytes } => net::In::KeeperFrame { board, bytes },
        // The web build keeps no account connection (devsync is desktop-only).
        SyncEvent::KeeperAccountUp | SyncEvent::KeeperAccountFrame { .. } => return None,
        SyncEvent::KeepRecord { board, node, bytes } => net::In::KeepRecord { board, node, bytes },
        SyncEvent::KeptBlob { board, hash, ok, ct_hash } => net::In::KeptBlob { board, hash, ok, ct_hash },
    })
}

pub fn to_user_info(user: &net::PeerUser) -> UserInfo {
    let user_id = if !user.email.trim().is_empty() {
        user.email.trim().to_owned()
    } else if !user.name.trim().is_empty() {
        user.name.trim().to_owned()
    } else {
        "local-user".to_owned()
    };
    UserInfo {
        user_id,
        name: user.name.clone(),
        color: parse_hex_rgb(&user.color).unwrap_or(DEFAULT_COLOR),
    }
}

pub fn to_peer_user(user: UserInfo) -> net::PeerUser {
    let email = if user.user_id.contains('@') {
        user.user_id.to_lowercase()
    } else {
        String::new()
    };
    net::PeerUser {
        name: user.name,
        email,
        color: format!("#{:02x}{:02x}{:02x}", user.color[0], user.color[1], user.color[2]),
        picture: String::new(),
    }
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let raw = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if raw.len() != 6 || !raw.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Browsers always need a relay. Use the build default when the core supplies no relay,
/// and let iroh choose from its public map for an explicit n0 setting.
pub fn resolve_web_relay(relay_url: Option<String>) -> String {
    resolve_web_relay_with(relay_url.as_deref(), ref_core::sync::DEFAULT_RELAY)
}

fn resolve_web_relay_with(relay_url: Option<&str>, build_default: &str) -> String {
    let relay = relay_url.map(str::trim).filter(|url| !url.is_empty())
        .unwrap_or_else(|| build_default.trim());
    if matches!(ref_sync::BoardRelay::parse(Some(relay)), Ok(ref_sync::BoardRelay::LanOnly | ref_sync::BoardRelay::N0)) {
        "n0".into()
    } else {
        relay.to_owned()
    }
}

/// Which blobs a web editor serves (spec 6.6): a phone only the ones it added, a desktop browser
/// everything it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServeScope {
    Own,
    All,
}

/// Action returned by `SyncBridge::run_net` for the caller to perform outside the state match.
pub enum NetAction {
    None,
    /// Endpoint was already running on the same relay; immediately echo `net::In::Started`.
    ImmediateStarted { board: String, node: String, ticket: String },
    /// Spawn `ref_sync::start_web` asynchronously on wasm32.
    SpawnWeb { boot_gen: u64, relay_url: String, user: UserInfo, serve: bool },
}

pub enum SyncState {
    Idle,
    Starting {
        boot_gen: u64,
        board: String,
        relay_url: String,
        queued: Vec<net::Out>,
    },
    Running {
        boot_gen: u64,
        relay_url: String,
        handle: SyncHandle,
        user: UserInfo,
    },
}

pub struct SyncBridge {
    node_key: [u8; 32],
    state: SyncState,
    boot_gen: u64,
    connected_peers: BTreeMap<String, BTreeSet<String>>,
    #[cfg(debug_assertions)]
    peer_paths: BTreeMap<String, BTreeMap<String, ref_sync::PeerPath>>,
    had_error: bool,
    prioritize_history: Vec<(String, Vec<String>)>,
    /// This device may write the open board (an editor): it sends the document and serves blobs.
    can_write: bool,
    /// The keeper address of the last `Out::Keeper`, set again on every new endpoint.
    keeper: Option<String>,
}

impl SyncBridge {
    pub fn new(node_key: [u8; 32]) -> Self {
        Self {
            node_key,
            state: SyncState::Idle,
            boot_gen: 0,
            connected_peers: BTreeMap::new(),
            #[cfg(debug_assertions)]
            peer_paths: BTreeMap::new(),
            had_error: false,
            prioritize_history: Vec::new(),
            can_write: false,
            keeper: None,
        }
    }

    /// The keeper address the transport uses (`"<node id>@<relay url>"`).
    pub fn keeper(&self) -> Option<&str> {
        self.keeper.as_deref()
    }

    /// Whether this device currently writes and serves (an editor).
    pub fn can_write(&self) -> bool {
        self.can_write
    }

    /// The access record made this device an editor (`true`) or a viewer (`false`): the document
    /// goes out and blobs are served only while it may write. Returns whether the role changed.
    pub fn set_can_write(&mut self, on: bool) -> bool {
        if self.can_write == on {
            return false;
        }
        self.can_write = on;
        if let SyncState::Running { handle, .. } = &self.state {
            handle.set_serve(on);
        }
        true
    }

    pub fn node_key(&self) -> [u8; 32] {
        self.node_key
    }

    pub fn is_starting(&self) -> bool {
        matches!(self.state, SyncState::Starting { .. })
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, SyncState::Running { .. })
    }

    pub fn had_error(&self) -> bool {
        self.had_error
    }

    /// Nudge an active transport to reset dial backoffs and probe the relay immediately.
    pub fn reconnect(&self) {
        if let SyncState::Running { handle, .. } = &self.state {
            handle.reconnect();
        }
    }

    pub fn peer_count(&self, board: Option<&str>) -> usize {
        board
            .and_then(|id| self.connected_peers.get(id))
            .map_or(0, BTreeSet::len)
    }

    #[cfg(debug_assertions)]
    pub fn webrtc_bytes(&self) -> Option<(u64, u64)> {
        match &self.state {
            SyncState::Running { handle, .. } => handle.webrtc_bytes(),
            _ => None,
        }
    }

    #[cfg(debug_assertions)]
    pub fn peer_paths(&self, board: &str) -> Option<&BTreeMap<String, ref_sync::PeerPath>> {
        self.peer_paths.get(board)
    }

    #[cfg(debug_assertions)]
    pub fn note_peer_path(&mut self, board: &str, node: &str, path: ref_sync::PeerPath) {
        self.peer_paths.entry(board.to_owned()).or_default().insert(node.to_owned(), path);
    }

    pub fn last_prioritized(&self) -> Option<&(String, Vec<String>)> {
        self.prioritize_history.last()
    }

    pub fn prioritize_history(&self) -> &[(String, Vec<String>)] {
        &self.prioritize_history
    }

    pub fn note_peer_up(&mut self, board: &str, node: &str) {
        self.connected_peers.entry(board.to_owned()).or_default().insert(node.to_owned());
    }

    pub fn note_peer_down(&mut self, board: &str, node: &str) {
        if let Some(set) = self.connected_peers.get_mut(board) {
            set.remove(node);
        }
        #[cfg(debug_assertions)]
        if let Some(paths) = self.peer_paths.get_mut(board) {
            paths.remove(node);
        }
    }

    pub fn run_net(&mut self, out: net::Out) -> NetAction {
        match out {
            net::Out::Start { board, user, relay_url } => {
                let relay_url = resolve_web_relay(relay_url);
                self.had_error = false;
                match &mut self.state {
                    SyncState::Running { handle, user: current, relay_url: active, .. }
                        if *active == relay_url =>
                    {
                        *current = to_user_info(&user);
                        handle.update_user(current.clone());
                        let ticket = if board.is_empty() {
                            handle.ticket()
                        } else {
                            handle.ticket_for_board(&board)
                        };
                        NetAction::ImmediateStarted {
                            board,
                            node: handle.node_id(),
                            ticket,
                        }
                    }
                    SyncState::Starting { board: starting_board, relay_url: active, .. }
                        if *active == relay_url =>
                    {
                        if !board.is_empty() {
                            *starting_board = board;
                        }
                        NetAction::None
                    }
                    _ => {
                        self.shutdown();
                        self.boot_gen = self.boot_gen.wrapping_add(1);
                        let boot_gen = self.boot_gen;
                        self.state = SyncState::Starting {
                            boot_gen,
                            board,
                            relay_url: relay_url.clone(),
                            queued: Vec::new(),
                        };
                        NetAction::SpawnWeb {
                            boot_gen,
                            relay_url,
                            user: to_user_info(&user),
                            serve: self.can_write,
                        }
                    }
                }
            }
            net::Out::UpdateUser { user } => {
                match &mut self.state {
                    SyncState::Running { handle, user: current, .. } => {
                        *current = to_user_info(&user);
                        handle.update_user(current.clone());
                    }
                    SyncState::Starting { queued, .. } => {
                        queued.push(net::Out::UpdateUser { user });
                    }
                    SyncState::Idle => {}
                }
                NetAction::None
            }
            net::Out::Leave { board } => {
                self.connected_peers.remove(&board);
                #[cfg(debug_assertions)]
                self.peer_paths.remove(&board);
                self.dispatch_or_queue(net::Out::Leave { board });
                NetAction::None
            }
            // A viewer never sends its document (plan: global constraints); the core answers
            // every authorised `DocHello` with one, so it is dropped here unless this device writes.
            net::Out::Doc { .. } if !self.can_write => NetAction::None,
            // Remembered also while idle or starting: every new endpoint gets it in `on_boot_ready`.
            net::Out::Keeper { addr } => {
                self.keeper = addr.clone();
                if let SyncState::Running { handle, .. } = &self.state {
                    handle.keeper_set(addr);
                }
                NetAction::None
            }
            net::Out::PrioritizeBlobs { board, hashes } => {
                // The core is the only source and decides when to re-send; no dedup here.
                if self.prioritize_history.len() >= PRIORITIZE_HISTORY {
                    self.prioritize_history.remove(0);
                }
                self.prioritize_history.push((board.clone(), hashes.clone()));
                self.dispatch_or_queue(net::Out::PrioritizeBlobs { board, hashes });
                NetAction::None
            }
            other => {
                self.dispatch_or_queue(other);
                NetAction::None
            }
        }
    }

    /// Documents waiting for the endpoint to start (tests).
    pub fn queued_docs(&self) -> usize {
        match &self.state {
            SyncState::Starting { queued, .. } => queued.iter().filter(|o| matches!(o, net::Out::Doc { .. })).count(),
            _ => 0,
        }
    }

    /// Every queued outgoing network effect in emission order (tests).
    #[cfg(test)]
    pub fn queued_out(&self) -> &[net::Out] {
        match &self.state {
            SyncState::Starting { queued, .. } => queued.as_slice(),
            _ => &[],
        }
    }

    /// Hashes announced by `HaveBlobs` waiting for the endpoint to start (tests).
    pub fn queued_haves(&self) -> Vec<String> {
        match &self.state {
            SyncState::Starting { queued, .. } => queued
                .iter()
                .filter_map(|o| match o {
                    net::Out::HaveBlobs { hashes, .. } => Some(hashes.clone()),
                    _ => None,
                })
                .flatten()
                .collect(),
            _ => Vec::new(),
        }
    }

    fn dispatch_or_queue(&mut self, out: net::Out) {
        match &mut self.state {
            SyncState::Running { handle, user, .. } => apply_net_out(handle, user, out),
            SyncState::Starting { queued, .. } => queued.push(out),
            SyncState::Idle => {}
        }
    }

    /// Complete an asynchronous `start_web` boot. Returns `Some((board, node, ticket))` if accepted.
    #[cfg(target_arch = "wasm32")]
    pub fn on_boot_ready(
        &mut self,
        boot_gen: u64,
        handle: SyncHandle,
        user: UserInfo,
        relay_url: String,
    ) -> Option<(String, String, String)> {
        if boot_gen != self.boot_gen {
            handle.shutdown();
            return None;
        }
        let node = handle.node_id();
        let prev = std::mem::replace(
            &mut self.state,
            SyncState::Running { boot_gen, relay_url, handle, user },
        );
        let board = match &prev {
            SyncState::Starting { board, .. } => board.clone(),
            _ => String::new(),
        };
        let ticket = match &self.state {
            SyncState::Running { handle, .. } => {
                if board.is_empty() {
                    handle.ticket()
                } else {
                    handle.ticket_for_board(&board)
                }
            }
            _ => String::new(),
        };
        if let SyncState::Running { handle, .. } = &self.state {
            // The role may have changed while the endpoint was starting.
            handle.set_serve(self.can_write);
            // Before the queued commands: a queued `KeepOpen` needs the keeper.
            if self.keeper.is_some() {
                handle.keeper_set(self.keeper.clone());
            }
        }
        if let SyncState::Starting { queued, .. } = prev
            && let SyncState::Running { handle, user, .. } = &mut self.state
        {
            for cmd in queued {
                if let net::Out::UpdateUser { user: next } = cmd {
                    *user = to_user_info(&next);
                    handle.update_user(user.clone());
                } else {
                    apply_net_out(handle, user, cmd);
                }
            }
        }
        Some((board, node, ticket))
    }

    /// Handle an asynchronous `start_web` failure or unexpected channel close.
    pub fn on_boot_or_stream_failed(&mut self, boot_gen: u64) -> bool {
        if boot_gen != self.boot_gen {
            return false;
        }
        self.state = SyncState::Idle;
        self.connected_peers.clear();
        #[cfg(debug_assertions)]
        self.peer_paths.clear();
        self.had_error = true;
        true
    }

    pub fn shutdown(&mut self) {
        self.connected_peers.clear();
        #[cfg(debug_assertions)]
        self.peer_paths.clear();
        if let SyncState::Running { handle, .. } = std::mem::replace(&mut self.state, SyncState::Idle)
        {
            handle.shutdown();
        }
    }
}

impl Drop for SyncBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Streaming `ref_sync::BlobIo` backed by `Host.blobHas/blobOpen/blobWrite/blobClose`.
#[cfg(target_arch = "wasm32")]
pub struct WebBlobIo {
    host: Rc<dyn HostPort>,
    store: Rc<RefCell<StoreState>>,
}

#[cfg(target_arch = "wasm32")]
impl WebBlobIo {
    pub fn new(host: Rc<dyn HostPort>, store: Rc<RefCell<StoreState>>) -> Self {
        Self { host, store }
    }
}

#[cfg(target_arch = "wasm32")]
impl ref_sync::BlobIo for WebBlobIo {
    fn has(&self, board: &str, hash: &str) -> bool {
        let store = self.store.borrow();
        self.host.blob_has(board, hash)
            || store.has_blob_in_memory(board, hash)
            || self.host.blob_has("", hash)
            // Refused by the browser store (over its cap), or downloaded and still being written to
            // IndexedDB: not here (yet), but never fetch it again this session (ref-sync would otherwise
            // re-download it every few seconds, or on every core tick while the write waits).
            || store.fetch_done(board, hash)
    }

    fn open_sink(
        &self,
        board: &str,
        hash: &str,
        _offset: u64,
        total: u64,
    ) -> ref_sync::BoxFuture<'static, anyhow::Result<Box<dyn ref_sync::BlobSink>>> {
        let sink_id = self.host.blob_open(board, hash, total);
        let already_has = sink_id < 0 && self.has(board, hash);
        if sink_id < 0 && !already_has {
            self.store.borrow_mut().mark_blob_rejected(board, hash);
        }
        let host = self.host.clone();
        let landed = (self.store.clone(), board.to_owned(), hash.to_owned());
        Box::pin(async move {
            if sink_id < 0 && !already_has {
                anyhow::bail!("blob rejected by browser store (over size cap)");
            }
            Ok(Box::new(WebBlobSink { host, sink_id, closed: sink_id < 0, landed }) as Box<dyn ref_sync::BlobSink>)
        })
    }

    fn fetch_elsewhere(&self, board: &str, hash: &str, url: &str, key: &[u8; 32], id: &[u8; 16], max: u64)
        -> Option<ref_sync::BoxFuture<'static, Result<u64, ref_sync::Elsewhere>>>
    {
        let fetched = self.host.blob_fetch(board, hash, url, key, id, max)?;
        let (store, board, hash) = (self.store.clone(), board.to_owned(), hash.to_owned());
        Some(Box::pin(async move {
            let size = fetched.await?;
            store.borrow_mut().mark_blob_landed(&board, &hash);
            Ok(size)
        }))
    }

    /// Serve a stored blob in [`SERVE_SLICE`] reads through `Host.blobRead`; the size comes from
    /// `Host.blobSize` (the store's index), so the bytes are never all in wasm memory at once.
    fn open_source(
        &self,
        board: &str,
        hash: &str,
        offset: u64,
    ) -> ref_sync::BoxFuture<'static, anyhow::Result<Option<Box<dyn ref_sync::BlobSource>>>> {
        // The board's entry, else a legacy boardless one (as `has` and `MemStore::exists` do).
        let (board, total) = match self.host.blob_size(board, hash) {
            Some(total) => (board.to_owned(), Some(total)),
            None => (String::new(), self.host.blob_size("", hash)),
        };
        let hash = hash.to_owned();
        let host = self.host.clone();
        Box::pin(async move {
            let Some(total) = total else { return Ok(None) };
            let offset = if offset <= total { offset } else { 0 };
            Ok(Some(Box::new(WebBlobSource { host, board, hash, total, offset, pos: offset })
                as Box<dyn ref_sync::BlobSource>))
        })
    }
}

/// Bytes per `Host.blobRead` call when serving a blob (spec 6.6, plan E9).
pub const SERVE_SLICE: u64 = 256 * 1024;

#[cfg(target_arch = "wasm32")]
struct WebBlobSource {
    host: Rc<dyn HostPort>,
    board: String,
    hash: String,
    total: u64,
    offset: u64,
    pos: u64,
}

#[cfg(target_arch = "wasm32")]
impl ref_sync::BlobSource for WebBlobSource {
    fn total(&self) -> u64 {
        self.total
    }

    fn offset(&self) -> u64 {
        self.offset
    }

    fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> ref_sync::BoxFuture<'a, anyhow::Result<usize>> {
        Box::pin(async move {
            let want = (buf.len() as u64).min(SERVE_SLICE).min(self.total.saturating_sub(self.pos));
            if want == 0 {
                return Ok(0);
            }
            let Some(bytes) = self.host.blob_read(&self.board, &self.hash, self.pos, want).await else {
                anyhow::bail!("browser store could not read blob {}", self.hash);
            };
            let n = bytes.len().min(want as usize);
            if n == 0 {
                anyhow::bail!("browser store returned no bytes for blob {}", self.hash);
            }
            buf[..n].copy_from_slice(&bytes[..n]);
            self.pos += n as u64;
            Ok(n)
        })
    }
}

#[cfg(target_arch = "wasm32")]
struct WebBlobSink {
    host: Rc<dyn HostPort>,
    sink_id: i32,
    closed: bool,
    /// Marked landed when the sink closes complete (see `StoreState::fetch_done`).
    landed: (Rc<RefCell<StoreState>>, String, String),
}

#[cfg(target_arch = "wasm32")]
impl ref_sync::BlobSink for WebBlobSink {
    fn verifies_on_finish(&self) -> bool {
        // Streaming blake3 verification runs per chunk inside `ref_sync::blobs::fetch`.
        false
    }

    fn write<'a>(&'a mut self, chunk: &'a [u8]) -> ref_sync::BoxFuture<'a, anyhow::Result<()>> {
        let lost = self.sink_id >= 0 && !self.closed && !self.host.blob_write(self.sink_id, chunk);
        if lost {
            // A dropped chunk must not end as a short blob under a verified hash: abort the sink.
            self.closed = true;
            self.host.blob_close(self.sink_id, false);
        }
        Box::pin(async move {
            if lost {
                anyhow::bail!("browser store lost a blob chunk");
            }
            Ok(())
        })
    }

    fn finish(
        mut self: Box<Self>,
        outcome: ref_sync::SinkOutcome,
    ) -> ref_sync::BoxFuture<'static, anyhow::Result<()>> {
        let complete = matches!(outcome, ref_sync::SinkOutcome::Complete);
        // Closed early by a lost chunk: a `Complete` here would be a lie.
        let failed = self.sink_id >= 0 && self.closed && complete;
        if self.sink_id >= 0 && !self.closed {
            self.closed = true;
            self.host.blob_close(self.sink_id, complete);
            if complete {
                let (store, board, hash) = &self.landed;
                store.borrow_mut().mark_blob_landed(board, hash);
            }
        }
        Box::pin(async move {
            if failed {
                anyhow::bail!("blob sink already failed");
            }
            Ok(())
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for WebBlobSink {
    fn drop(&mut self) {
        if self.sink_id >= 0 && !self.closed {
            self.closed = true;
            self.host.blob_close(self.sink_id, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    fn diagnostic_paths_follow_the_board_and_remove_disconnected_peers() {
        let mut bridge = SyncBridge::new([0; 32]);
        bridge.note_peer_up("board-a", "node");
        bridge.note_peer_path("board-a", "node", ref_sync::PeerPath::WebRtc);
        bridge.note_peer_path("board-b", "node", ref_sync::PeerPath::Relay);
        assert_eq!(bridge.peer_paths("board-a").unwrap().get("node"), Some(&ref_sync::PeerPath::WebRtc));
        bridge.note_peer_down("board-a", "node");
        assert!(bridge.peer_paths("board-a").unwrap().is_empty());
        assert_eq!(bridge.peer_paths("board-b").unwrap().get("node"), Some(&ref_sync::PeerPath::Relay));
        bridge.run_net(net::Out::Leave { board: "board-b".into() });
        assert!(bridge.peer_paths("board-b").is_none());
        bridge.note_peer_path("board-b", "node", ref_sync::PeerPath::Relay);
        bridge.shutdown();
        assert!(bridge.peer_paths("board-b").is_none());
    }

    #[test]
    fn suppresses_blob_ready_and_maps_other_sync_events() {
        assert!(
            map_sync_event(SyncEvent::BlobReady {
                board: "b1".into(),
                hash: "a".repeat(64),
            })
            .is_none(),
            "BlobReady must wait for JS App.blobReady"
        );
        assert!(matches!(
            map_sync_event(SyncEvent::BlobProgress {
                board: "b1".into(),
                hash: "a".repeat(64),
                done: 10,
                total: 20,
            }),
            Some(net::In::BlobProgress { done: 10, total: 20, .. })
        ));
        assert!(matches!(
            map_sync_event(SyncEvent::PeerUp {
                board: "b1".into(),
                node: "n1".into(),
                user: UserInfo { user_id: "u@e.com".into(), name: "Ada".into(), color: [1, 2, 3] },
            }),
            Some(net::In::PeerUp { .. })
        ));
        assert!(map_sync_event(SyncEvent::LiveFrame {
            board: "b1".into(),
            node: "n1".into(),
            bytes: vec![1, 2],
        }).is_none());
    }

    #[test]
    fn viewer_never_sends_doc_and_prioritize_is_not_deduplicated() {
        let mut bridge = SyncBridge::new([3; 32]);
        let user = net::PeerUser { name: "G".into(), email: String::new(), color: "#000000".into(), picture: String::new() };
        assert!(matches!(bridge.run_net(net::Out::Start { board: "b1".into(), user, relay_url: None }), NetAction::SpawnWeb { .. }));
        bridge.run_net(net::Out::Doc { board: "b1".into(), to: None, bytes: vec![1] });
        bridge.run_net(net::Out::Doc { board: "b1".into(), to: Some("n1".into()), bytes: vec![1] });
        let same = vec!["a".repeat(64)];
        bridge.run_net(net::Out::PrioritizeBlobs { board: "b1".into(), hashes: same.clone() });
        bridge.run_net(net::Out::PrioritizeBlobs { board: "b1".into(), hashes: same });
        let SyncState::Starting { queued, .. } = &bridge.state else { panic!("starting") };
        assert!(!queued.iter().any(|o| matches!(o, net::Out::Doc { .. })), "Doc must be dropped");
        let prio = queued.iter().filter(|o| matches!(o, net::Out::PrioritizeBlobs { .. })).count();
        assert_eq!(prio, 2, "the core's deliberate re-send must reach ref-sync");
    }

    #[test]
    fn relay_resolution_uses_the_public_map_or_the_configured_relay() {
        const CUSTOM: &str = "https://relay.miref.e18.us:8443/";
        for (build_default, expected_default) in [
            ("", "n0"),
            (" \t", "n0"),
            (" N0 ", "n0"),
            ("DEFAULT", "n0"),
            (" https://build.example.org\n", "https://build.example.org"),
        ] {
            for (input, expected) in [
                (None, expected_default),
                (Some(""), expected_default),
                (Some(" "), expected_default),
                (Some(" n0 "), "n0"),
                (Some(" DEFAULT "), "n0"),
                (Some("https://aps1-1.relay.n0.iroh.link./"), "n0"),
                (Some(CUSTOM), CUSTOM),
            ] {
                assert_eq!(resolve_web_relay_with(input, build_default), expected);
            }
        }
    }

    #[test]
    fn keeper_events_map_one_to_one_and_the_keeper_address_outlives_the_endpoint() {
        let b = || "b1".to_owned();
        let cases = [
            (SyncEvent::KeeperUp { board: b() }, net::In::KeeperUp { board: b() }),
            (SyncEvent::KeeperDown { board: b() }, net::In::KeeperDown { board: b() }),
            (SyncEvent::KeeperFrame { board: b(), bytes: vec![1] }, net::In::KeeperFrame { board: b(), bytes: vec![1] }),
            (
                SyncEvent::KeepRecord { board: b(), node: "n1".into(), bytes: vec![2] },
                net::In::KeepRecord { board: b(), node: "n1".into(), bytes: vec![2] },
            ),
            (
                SyncEvent::KeptBlob { board: b(), hash: "h".into(), ok: true, ct_hash: [3; 32] },
                net::In::KeptBlob { board: b(), hash: "h".into(), ok: true, ct_hash: [3; 32] },
            ),
        ];
        for (event, want) in cases {
            assert_eq!(format!("{:?}", map_sync_event(event)), format!("{:?}", Some(want)));
        }

        let mut bridge = SyncBridge::new([3; 32]);
        let addr = Some("node@https://relay.test".to_owned());
        bridge.run_net(net::Out::Keeper { addr: addr.clone() });
        assert_eq!(bridge.keeper(), addr.as_deref(), "remembered while idle");
        let user = net::PeerUser { name: "G".into(), email: String::new(), color: "#000000".into(), picture: String::new() };
        bridge.run_net(net::Out::Start { board: b(), user, relay_url: None });
        bridge.run_net(net::Out::KeepOpen { board: b(), keep: [1; 16], proof: None, after: 0 });
        let SyncState::Starting { board, queued, .. } = &bridge.state else { panic!("starting") };
        assert_eq!(board, "b1");
        assert!(matches!(queued.as_slice(), [net::Out::KeepOpen { .. }]), "KeepOpen waits for the endpoint");
        assert_eq!(bridge.keeper(), addr.as_deref());
    }
}
