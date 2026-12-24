//! Shared process-wide service broker for desktop tabs and tear-off windows.
//!
//! Owns the single native `ref_sync::SyncHandle` (`sync/node.key` identity), shared Keeper
//! address, Google auth client, updater, firewall probe, and multi-window screen-capture
//! coordination (`docs/plans/2026-11-27-tabs.md` §2–§3).
//!
//! Each board session subscribes with a wake callback and receives only its own board-scoped
//! network events (`Started`, `BoardError`, peers, docs, presence, blobs, Keeper frames) plus
//! process-wide auth, firewall and updater broadcasts. The underlying `SyncHandle` is always
//! booted `Minimal` (LAN-only default) so per-board `set_board_relay` policies and off-side
//! custom relay preflight keep LAN-only and internet tabs isolated without ever shutting down
//! the shared endpoint when one tab has an unreachable custom relay.
use ref_auth::{Auth, GoogleUser};
use ref_core::{auth, hub, net, settings};
use ref_sync::{BlobStore, BoardRelay, SyncConfig, SyncEvent, SyncHandle, UserInfo};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::time::{Duration, Instant};

const CERTS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const COMPILED_CLIENT_ID: Option<&str> = option_env!("MIREF_OAUTH_CLIENT_ID");
const COMPILED_CLIENT_SECRET: Option<&str> = option_env!("MIREF_OAUTH_CLIENT_SECRET");
const DEFAULT_COLOR: [u8; 3] = [36, 88, 211];
/// Startup wait for explicit `"n0"` boards before reporting a board-scoped timeout error.
const N0_START_TIMEOUT: Duration = Duration::from_secs(8);

/// Process-local handle identifying one subscribed board session or window service adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SubscriberId(pub u64);

impl From<crate::workspace::SessionId> for SubscriberId {
    fn from(id: crate::workspace::SessionId) -> Self {
        Self(id.get())
    }
}

/// Events routed by [`Broker`] to a subscribed session.
#[derive(Debug)]
pub enum BrokerEvent {
    Net(net::In),
    Auth(auth::In),
    /// A message from the lead core or to it (`ref_core::hub`).
    Account(hub::In),
    Update(settings::UpdateStatus),
    Notices(Vec<ref_core::notice::Notice>),
    OpenUrl(String),
    QuitForUpdate(crate::updater::Handoff),
}

/// Records which windows were hidden before an interactive region capture so every hidden window
/// is restored afterwards, with the invoking window restored last.
#[derive(Debug, PartialEq, Eq)]
pub struct HiddenWindows<W> {
    pub invoking: W,
    pub invoking_hidden: bool,
    pub others_hidden: Vec<W>,
}

impl<W> HiddenWindows<W> {
    /// Whether at least one window was hidden (so the compositor needs a brief settle delay).
    pub fn any_hidden(&self) -> bool {
        self.invoking_hidden || !self.others_hidden.is_empty()
    }
}

struct LibraryBlobs {
    root: Arc<RwLock<PathBuf>>,
}

impl BlobStore for LibraryBlobs {
    fn path(&self, board: &str, hash: &str) -> PathBuf {
        let root = self.root.read().unwrap().clone();
        let primary = ref_core::library::blob_path(Some(board), hash)
            .map(|rel| root.join(rel))
            .unwrap_or_else(|| root.join("boards").join(board).join("blobs").join(hash));
        if primary.is_file() {
            return primary;
        }
        if let Some(legacy) = ref_core::library::legacy_blob_path(hash).map(|rel| root.join(rel))
            && legacy.is_file()
        {
            return legacy;
        }
        primary
    }

    fn has(&self, board: &str, hash: &str) -> bool {
        let root = self.root.read().unwrap().clone();
        ref_core::library::blob_path(Some(board), hash)
            .is_some_and(|rel| root.join(rel).is_file())
            || ref_core::library::legacy_blob_path(hash)
                .is_some_and(|rel| root.join(rel).is_file())
    }
}

/// Internal transport facade implemented by [`ref_sync::SyncHandle`] and fake test backends.
pub(crate) trait SyncBackend: Send {
    fn node_id(&self) -> String;
    fn ticket(&self) -> String;
    fn ticket_for_board(&self, board: &str) -> String;
    fn set_board_relay(&self, board: &str, relay: Option<&str>) -> Result<(), String>;
    fn clear_board_relay(&self, board: &str);
    fn take_board_error(&self, board: &str) -> Option<String>;
    fn take_board_errors(&self) -> Vec<(String, String)>;
    fn is_stopped(&self) -> bool;
    fn set_wake(&self, wake: Box<dyn Fn() + Send + Sync>);
    fn update_user(&self, user: UserInfo);
    fn keeper_set(&self, addr: Option<String>);
    fn keeper_account(&self, addr: Option<String>);
    fn keeper_account_send(&self, frame: Vec<u8>);
    fn apply_net_out(&self, user: &UserInfo, out: net::Out);
    fn leave(&self, board: &str);
    fn keeper_close(&self, board: &str);
    fn shutdown(&self);
}

struct NativeBackend(SyncHandle);

impl SyncBackend for NativeBackend {
    fn node_id(&self) -> String {
        self.0.node_id()
    }
    fn ticket(&self) -> String {
        self.0.ticket()
    }
    fn ticket_for_board(&self, board: &str) -> String {
        self.0.ticket_for_board(board)
    }
    fn set_board_relay(&self, board: &str, relay: Option<&str>) -> Result<(), String> {
        self.0.set_board_relay(board, relay)
    }
    fn clear_board_relay(&self, board: &str) {
        self.0.clear_board_relay(board);
    }
    fn take_board_error(&self, board: &str) -> Option<String> {
        self.0.take_board_error(board)
    }
    fn take_board_errors(&self) -> Vec<(String, String)> {
        self.0.take_board_errors()
    }
    fn is_stopped(&self) -> bool {
        self.0.is_stopped()
    }
    fn set_wake(&self, wake: Box<dyn Fn() + Send + Sync>) {
        self.0.set_wake(wake);
    }
    fn update_user(&self, user: UserInfo) {
        self.0.update_user(user);
    }
    fn keeper_set(&self, addr: Option<String>) {
        self.0.keeper_set(addr);
    }
    fn keeper_account(&self, addr: Option<String>) {
        self.0.keeper_account(addr);
    }
    fn keeper_account_send(&self, frame: Vec<u8>) {
        self.0.keeper_account_send(frame);
    }
    fn apply_net_out(&self, user: &UserInfo, out: net::Out) {
        apply_net_out(&self.0, user, out);
    }
    fn leave(&self, board: &str) {
        self.0.leave(board);
    }
    fn keeper_close(&self, board: &str) {
        self.0.keeper_close(board);
    }
    fn shutdown(&self) {
        self.0.shutdown();
    }
}

pub(crate) enum SyncBoot {
    Ready {
        boot_gen: u64,
        handle: Box<dyn SyncBackend>,
        rx: mpsc::Receiver<SyncEvent>,
        user: UserInfo,
    },
    Failed {
        boot_gen: u64,
        message: String,
    },
}

type BootStarter = Arc<
    dyn Fn(u64, UserInfo, mpsc::Sender<SyncBoot>, Arc<dyn Fn() + Send + Sync>) + Send + Sync,
>;

enum SyncState {
    Idle,
    Starting {
        latest_user: UserInfo,
        queued: Vec<(SubscriberId, net::Out)>,
        legacy_starts: Vec<SubscriberId>,
    },
    Running {
        handle: Box<dyn SyncBackend>,
        rx: mpsc::Receiver<SyncEvent>,
        user: UserInfo,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelayKind {
    LanOnly,
    N0,
    Custom,
}

struct BoardEntry {
    owner: SubscriberId,
    relay: Option<String>,
    relay_kind: RelayKind,
    last_ticket: Option<String>,
    /// Deadline for explicit `"n0"` boards to obtain a relayed ticket before surfacing `BoardError`.
    n0_deadline: Option<Instant>,
    joined: bool,
    /// The tab has this board open (from `Start`/`Join` until `Leave`), shared or not.
    open: bool,
    keeper_open: bool,
    /// True after a board-scoped start/preflight error until a fresh `Out::Start` or `Leave`.
    /// Prevents trailing `Join`/`Allow`/`KeepOpen` effects in the same batch from re-joining the
    /// failed board as LAN-only.
    failed: bool,
}

struct Subscriber {
    wake: Arc<dyn Fn() + Send + Sync>,
    queue: VecDeque<BrokerEvent>,
    /// The last `hub::In::Role` this core heard.
    role: Option<hub::In>,
    /// The board the tab shows, shared or not.
    board: Option<String>,
    /// This core already has the lead's current view.
    view_sent: bool,
}

enum AuthDelivery {
    To(SubscriberId, auth::In),
    All(auth::In),
}

enum MiscEvent {
    Update(settings::UpdateStatus),
    Notices,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    FirewallBlocked(bool),
    OpenUrl { target: SubscriberId, url: String },
    QuitForUpdate { target: SubscriberId, handoff: crate::updater::Handoff },
}

struct BrokerInner {
    subscribers: HashMap<SubscriberId, Subscriber>,
    boards: HashMap<String, BoardEntry>,
    sync: SyncState,
    boot_gen: u64,
    keeper: Option<String>,
    /// The core that runs the account work: the lowest live subscriber.
    lead: Option<SubscriberId>,
    /// The last view the lead sent, for a core that joins later.
    account_view: Option<Box<hub::View>>,
    /// The signed-in account, kept for the account connection and the account key store.
    signed_in: Option<auth::User>,
    /// The keeper address the account connection is kept on (`None`: not kept).
    keep_account: Option<String>,
    pending_rollback: Option<settings::UpdateStatus>,
    boot_rx: mpsc::Receiver<SyncBoot>,
    auth_rx: mpsc::Receiver<AuthDelivery>,
    misc_rx: mpsc::Receiver<MiscEvent>,
}

/// Process-wide coordinator shared by every desktop window and board session.
pub struct Broker {
    root: PathBuf,
    client_id: String,
    client_secret: String,
    auth: Arc<OnceLock<Arc<Auth>>>,
    updater: Arc<crate::updater::Updater>,
    starter: BootStarter,
    boot_tx: mpsc::Sender<SyncBoot>,
    auth_tx: mpsc::Sender<AuthDelivery>,
    misc_tx: mpsc::Sender<MiscEvent>,
    next_sub: AtomicU64,
    capture_active: AtomicBool,
    update_check_active: Arc<AtomicBool>,
    update_apply_active: Arc<AtomicBool>,
    notice_check_active: Arc<AtomicBool>,
    notices: Arc<crate::notices::NoticeCenter>,
    fw_check_active: Arc<AtomicBool>,
    n0_timeout: Duration,
    inner: Mutex<BrokerInner>,
    /// Shared wake callback installed on `SyncHandle` and background threads.
    wake_hook: Arc<Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>>,
    #[cfg(test)]
    apply_update_hook: Mutex<Option<Box<dyn Fn(SubscriberId) + Send + Sync>>>,
}

impl Broker {
    /// Create the shared desktop broker rooted at `config_root` with shared `library_root`.
    pub fn new(config_root: &Path, library_root: Arc<RwLock<PathBuf>>) -> Self {
        let root_for_boot = config_root.to_path_buf();
        let lib_for_boot = library_root.clone();
        let starter: BootStarter = Arc::new(move |boot_gen, user, boot_tx, wake| {
            let cfg = SyncConfig {
                key_path: root_for_boot.join("sync").join("node.key"),
                // Boot Minimal/LAN-only; every board configures its own policy via `set_board_relay`
                // so a bad custom relay on one tab never trips `RelayStartCheck` or kills sibling tabs.
                relay_url: None,
                user: user.clone(),
                blobs: Arc::new(LibraryBlobs { root: lib_for_boot.clone() }),
            };
            let _ = std::thread::Builder::new()
                .name("miref-sync-boot".into())
                .spawn(move || {
                    let result = match ref_sync::start(cfg) {
                        Ok((handle, rx)) => SyncBoot::Ready {
                            boot_gen,
                            handle: Box::new(NativeBackend(handle)),
                            rx,
                            user,
                        },
                        Err(err) => SyncBoot::Failed { boot_gen, message: format!("{err:#}") },
                    };
                    let _ = boot_tx.send(result);
                    wake();
                });
        });
        Self::with_starter(config_root, starter)
    }

    pub(crate) fn with_starter(config_root: &Path, starter: BootStarter) -> Self {
        Self::with_starter_and_n0_timeout(config_root, starter, N0_START_TIMEOUT)
    }

    pub(crate) fn with_starter_and_n0_timeout(
        config_root: &Path,
        starter: BootStarter,
        n0_timeout: Duration,
    ) -> Self {
        let (boot_tx, boot_rx) = mpsc::channel();
        let (auth_tx, auth_rx) = mpsc::channel();
        let (misc_tx, misc_rx) = mpsc::channel();
        let updater = Arc::new(crate::updater::Updater::new(config_root));
        let notices = Arc::new(crate::notices::NoticeCenter::production(config_root));
        let pending_rollback = crate::updater::Updater::rollback_status();
        Self {
            root: config_root.to_path_buf(),
            client_id: resolved_env(COMPILED_CLIENT_ID, "MIREF_GOOGLE_CLIENT_ID"),
            client_secret: resolved_env(COMPILED_CLIENT_SECRET, "MIREF_GOOGLE_CLIENT_SECRET"),
            auth: Arc::new(OnceLock::new()),
            updater,
            starter,
            boot_tx,
            auth_tx,
            misc_tx,
            next_sub: AtomicU64::new(1),
            capture_active: AtomicBool::new(false),
            update_check_active: Arc::new(AtomicBool::new(false)),
            update_apply_active: Arc::new(AtomicBool::new(false)),
            notice_check_active: Arc::new(AtomicBool::new(false)),
            notices,
            fw_check_active: Arc::new(AtomicBool::new(false)),
            n0_timeout,
            inner: Mutex::new(BrokerInner {
                subscribers: HashMap::new(),
                boards: HashMap::new(),
                sync: SyncState::Idle,
                boot_gen: 0,
                keeper: None,
                lead: None,
                account_view: None,
                signed_in: None,
                keep_account: None,
                pending_rollback,
                boot_rx,
                auth_rx,
                misc_rx,
            }),
            wake_hook: Arc::new(Mutex::new(Vec::new())),
            #[cfg(test)]
            apply_update_hook: Mutex::new(None),
        }
    }

    /// Notify the native updater helper that the updated app started and rendered healthily.
    pub fn report_update_health() {
        crate::updater::Updater::report_health();
    }

    /// Register a new subscriber with a fresh monotonic [`SubscriberId`].
    pub fn subscribe(&self, wake: impl Fn() + Send + Sync + 'static) -> SubscriberId {
        let id = SubscriberId(self.next_sub.fetch_add(1, Ordering::Relaxed));
        self.subscribe_with_id(id, wake);
        id
    }

    /// Register a subscriber under an explicit [`SubscriberId`] (e.g. a `workspace::SessionId`).
    pub fn subscribe_with_id(&self, id: SubscriberId, wake: impl Fn() + Send + Sync + 'static) {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let (notify, role_wakes) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut queue = VecDeque::new();
            let had_rollback = if let Some(rollback) = inner.pending_rollback.take() {
                queue.push_back(BrokerEvent::Update(rollback));
                true
            } else {
                false
            };
            inner.subscribers.insert(id, Subscriber { wake: wake.clone(), queue, role: None, board: None, view_sent: false });
            // A new subscriber starts with no banner: send the list only when it has something.
            let visible = self.notices.broadcast_visible();
            let has_notices = !visible.is_empty();
            if has_notices {
                inner.subscribers.get_mut(&id).unwrap().queue.push_back(BrokerEvent::Notices(visible));
            }
            self.sync_wake_hooks_locked(&inner);
            let mut role_wakes = Vec::new();
            self.sync_roles_locked(&mut inner, &mut role_wakes);
            (had_rollback || has_notices, role_wakes)
        };
        if notify {
            wake();
        }
        fire_tagged(role_wakes);
    }

    /// Unsubscribe `sub` and leave only the boards and Keeper memberships it owned.
    /// Does not shut down the shared `SyncHandle` while other tabs remain active.
    pub fn unsubscribe(&self, sub: SubscriberId) {
        let (rerouted_wake, role_wakes) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut handoff_wake = None;
            if let Some(removed) = inner.subscribers.remove(&sub) {
                for event in removed.queue {
                    if let BrokerEvent::QuitForUpdate(handoff) = event {
                        if let Some(&dest) = inner.subscribers.keys().min() {
                            if let Some(target) = inner.subscribers.get_mut(&dest) {
                                target.queue.push_back(BrokerEvent::QuitForUpdate(handoff));
                                handoff_wake = Some(target.wake.clone());
                            }
                        } else {
                            drop(handoff);
                            self.update_apply_active.store(false, Ordering::SeqCst);
                        }
                    }
                }
            }
            self.sync_wake_hooks_locked(&inner);

            let owned: Vec<String> = inner
                .boards
                .iter()
                .filter_map(|(b, e)| (e.owner == sub).then_some(b.clone()))
                .collect();
            for board in &owned {
                inner.boards.remove(board);
            }

            match &mut inner.sync {
                SyncState::Running { handle, .. } => {
                    for board in &owned {
                        handle.leave(board);
                        handle.keeper_close(board);
                        handle.clear_board_relay(board);
                    }
                }
                SyncState::Starting { queued, legacy_starts, .. } => {
                    queued.retain(|(s, out)| {
                        *s != sub && out_board(out).is_none_or(|b| !owned.iter().any(|o| o == b))
                    });
                    legacy_starts.retain(|s| *s != sub);
                }
                SyncState::Idle => {}
            }
            // The next core takes over the account work.
            let mut role_wakes = Vec::new();
            self.sync_roles_locked(&mut inner, &mut role_wakes);
            (handoff_wake, role_wakes)
        };
        if let Some(wake) = rerouted_wake {
            wake();
        }
        fire_tagged(role_wakes);
    }

    /// Associate `board` with `sub` so board-scoped events route to `sub`.
    #[allow(dead_code)]
    pub fn bind_board(&self, sub: SubscriberId, board: &str) {
        if board.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = inner.boards.get_mut(board) {
            entry.owner = sub;
        } else {
            inner.boards.insert(
                board.to_owned(),
                BoardEntry {
                    owner: sub,
                    relay: None,
                    relay_kind: RelayKind::LanOnly,
                    last_ticket: None,
                    n0_deadline: None,
                    joined: false,
                    open: false,
                    keeper_open: false,
                    failed: false,
                },
            );
        }
    }

    /// Execute one network command from `sub` on the shared transport.
    pub fn run_net(&self, sub: SubscriberId, out: net::Out) {
        let mut wakes = Vec::new();
        let mut role_wakes = Vec::new();
        let mut boot_req: Option<(u64, UserInfo)> = None;
        let mut check_fw = false;
        let mut schedule_n0 = false;

        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // Drain unread events and notify siblings before resetting a stopped handle.
            if matches!(&inner.sync, SyncState::Running { handle, .. } if handle.is_stopped()) {
                let mut tagged = Vec::new();
                self.poll_locked(&mut inner, &mut tagged);
                wakes.extend(tagged.into_iter().map(|(_, w)| w));
            }
            match out {
                net::Out::Start { board, user, relay_url } => {
                    if !board.is_empty() && owned_by_other_live_subscriber(&inner, &board, sub) {
                        drop(inner);
                        fire_wakes(wakes);
                        return;
                    }
                    let parsed = match BoardRelay::parse(relay_url.as_deref()) {
                        Ok(policy) => policy,
                        Err(message) => {
                            if !board.is_empty() {
                                inner.boards.insert(
                                    board.clone(),
                                    BoardEntry {
                                        owner: sub,
                                        relay: relay_url,
                                        relay_kind: RelayKind::Custom,
                                        last_ticket: None,
                                        n0_deadline: None,
                                        joined: false,
                                        open: true,
                                        keeper_open: false,
                                        failed: true,
                                    },
                                );
                                if let SyncState::Running { handle, .. } = &inner.sync {
                                    handle.leave(&board);
                                    handle.keeper_close(&board);
                                    handle.clear_board_relay(&board);
                                }
                                push_to(
                                    &mut inner.subscribers,
                                    sub,
                                    BrokerEvent::Net(net::In::BoardError { board, message }),
                                    &mut wakes,
                                );
                            } else {
                                push_to(
                                    &mut inner.subscribers,
                                    sub,
                                    BrokerEvent::Net(net::In::Error(message)),
                                    &mut wakes,
                                );
                            }
                            self.sync_roles_locked(&mut inner, &mut role_wakes);
                            drop(inner);
                            fire_tagged(role_wakes);
                            fire_wakes(wakes);
                            return;
                        }
                    };
                    let relay_kind = match parsed {
                        BoardRelay::LanOnly => RelayKind::LanOnly,
                        BoardRelay::N0 => RelayKind::N0,
                        BoardRelay::Custom(_) => RelayKind::Custom,
                    };
                    let user_info = to_user_info(&user);

                    if !board.is_empty() {
                        let entry = inner.boards.entry(board.clone()).or_insert_with(|| BoardEntry {
                            owner: sub,
                            relay: relay_url.clone(),
                            relay_kind,
                            last_ticket: None,
                            n0_deadline: None,
                            joined: false,
                            open: false,
                            keeper_open: false,
                            failed: false,
                        });
                        entry.owner = sub;
                        entry.open = true;
                        entry.relay = relay_url.clone();
                        entry.relay_kind = relay_kind;
                        entry.last_ticket = None;
                        entry.n0_deadline = None;
                        entry.failed = false;
                    }

                    let BrokerInner { sync, boards, subscribers, boot_gen, .. } = &mut *inner;
                    match sync {
                        SyncState::Running { handle, user: current, .. } => {
                            *current = user_info;
                            handle.update_user(current.clone());
                            if !board.is_empty() {
                                // Close any open keeper state on the reused handle so the trailing
                                // `KeepOpen` from core takes the fresh-board path and re-emits
                                // `KeeperUp` + `Hello`.
                                if let Some(entry) = boards.get_mut(&board)
                                    && entry.keeper_open
                                {
                                    handle.keeper_close(&board);
                                    entry.keeper_open = false;
                                }
                                // Clear any stale preflight error from a prior attempt before applying the new policy.
                                let _ = handle.take_board_error(&board);
                                if let Err(message) = handle.set_board_relay(&board, relay_url.as_deref()) {
                                    handle.leave(&board);
                                    handle.clear_board_relay(&board);
                                    if let Some(entry) = boards.get_mut(&board) {
                                        entry.failed = true;
                                        entry.joined = false;
                                        entry.last_ticket = None;
                                        entry.n0_deadline = None;
                                    }
                                    push_to(
                                        subscribers,
                                        sub,
                                        BrokerEvent::Net(net::In::BoardError { board, message }),
                                        &mut wakes,
                                    );
                                } else {
                                    let ticket = handle.ticket_for_board(&board);
                                    let ready = ticket_ready(relay_kind, &ticket);
                                    if ready {
                                        if let Some(entry) = boards.get_mut(&board) {
                                            entry.last_ticket = Some(ticket.clone());
                                            entry.n0_deadline = None;
                                        }
                                        push_to(
                                            subscribers,
                                            sub,
                                            BrokerEvent::Net(net::In::Started {
                                                board,
                                                node: handle.node_id(),
                                                ticket,
                                            }),
                                            &mut wakes,
                                        );
                                    } else if relay_kind == RelayKind::N0 {
                                        if let Some(entry) = boards.get_mut(&board) {
                                            entry.n0_deadline = Some(Instant::now() + self.n0_timeout);
                                        }
                                        schedule_n0 = true;
                                    }
                                }
                            } else {
                                for (b, entry) in boards.iter_mut() {
                                    if entry.owner == sub && entry.keeper_open {
                                        handle.keeper_close(b);
                                        entry.keeper_open = false;
                                    }
                                }
                                push_to(
                                    subscribers,
                                    sub,
                                    BrokerEvent::Net(net::In::Started {
                                        board: String::new(),
                                        node: handle.node_id(),
                                        ticket: handle.ticket(),
                                    }),
                                    &mut wakes,
                                );
                            }
                        }
                        SyncState::Starting { latest_user, legacy_starts, .. } => {
                            *latest_user = user_info;
                            if board.is_empty() && !legacy_starts.contains(&sub) {
                                legacy_starts.push(sub);
                            }
                        }
                        SyncState::Idle => {
                            *boot_gen = boot_gen.wrapping_add(1);
                            let next_gen = *boot_gen;
                            let legacy_starts = if board.is_empty() { vec![sub] } else { Vec::new() };
                            *sync = SyncState::Starting {
                                latest_user: user_info.clone(),
                                queued: Vec::new(),
                                legacy_starts,
                            };
                            boot_req = Some((next_gen, user_info));
                            check_fw = true;
                        }
                    }
                }
                net::Out::UpdateUser { user } => match &mut inner.sync {
                    SyncState::Running { handle, user: current, .. } => {
                        *current = to_user_info(&user);
                        handle.update_user(current.clone());
                    }
                    SyncState::Starting { latest_user, queued, .. } => {
                        *latest_user = to_user_info(&user);
                        queued.push((sub, net::Out::UpdateUser { user }));
                    }
                    SyncState::Idle => {}
                },
                net::Out::Keeper { addr } => {
                    if inner.keeper != addr {
                        inner.keeper = addr.clone();
                        if let SyncState::Running { handle, .. } = &inner.sync {
                            handle.keeper_set(addr);
                        }
                    }
                }
                net::Out::KeepAccount { addr } => {
                    let changed = inner.keep_account != addr;
                    inner.keep_account = addr.clone();
                    if let SyncState::Running { handle, .. } = &mut inner.sync {
                        // Again with the same address when another core asks: it waits to hear that it is up.
                        if changed || addr.is_some() {
                            handle.keeper_account(addr);
                        }
                    } else if !matches!(inner.sync, SyncState::Starting { .. }) && addr.is_some() {
                        // No board started the transport: the signed-in account starts it.
                        let user = inner
                            .signed_in
                            .clone()
                            .or_else(|| self.auth.get().and_then(|auth| auth.user()).map(to_core_user));
                        if let Some(user) = user {
                            let info = account_user_info(&user);
                            inner.boot_gen = inner.boot_gen.wrapping_add(1);
                            let boot = inner.boot_gen;
                            inner.sync = SyncState::Starting {
                                latest_user: info.clone(),
                                queued: Vec::new(),
                                legacy_starts: Vec::new(),
                            };
                            boot_req = Some((boot, info));
                            check_fw = true;
                        }
                    }
                }
                net::Out::KeepAccountSend { frame } => {
                    if let SyncState::Running { handle, .. } = &inner.sync {
                        handle.keeper_account_send(frame);
                    }
                }
                net::Out::Leave { board } => {
                    let owned_by_sub = inner.boards.get(&board).is_none_or(|e| e.owner == sub);
                    if owned_by_sub {
                        if let Some(entry) = inner.boards.get_mut(&board) {
                            entry.joined = false;
                            entry.open = false;
                            entry.last_ticket = None;
                            entry.n0_deadline = None;
                            if !entry.keeper_open {
                                inner.boards.remove(&board);
                            }
                        }
                        match &mut inner.sync {
                            SyncState::Running { handle, .. } => {
                                handle.leave(&board);
                                handle.clear_board_relay(&board);
                            }
                            SyncState::Starting { queued, .. } => {
                                queued.retain(|(_, cmd)| {
                                    out_board(cmd) != Some(board.as_str())
                                        || matches!(
                                            cmd,
                                            net::Out::KeepOpen { .. }
                                                | net::Out::KeepSend { .. }
                                                | net::Out::KeepBlobs { .. }
                                        )
                                });
                            }
                            SyncState::Idle => {}
                        }
                    }
                }
                net::Out::KeepClose { board } => {
                    let owned_by_sub = inner.boards.get(&board).is_none_or(|e| e.owner == sub);
                    if owned_by_sub {
                        if let Some(entry) = inner.boards.get_mut(&board) {
                            entry.keeper_open = false;
                            if !entry.joined {
                                inner.boards.remove(&board);
                            }
                        }
                        match &mut inner.sync {
                            SyncState::Running { handle, .. } => handle.keeper_close(&board),
                            SyncState::Starting { queued, .. } => {
                                queued.retain(|(_, cmd)| {
                                    !(out_board(cmd) == Some(board.as_str())
                                        && matches!(
                                            cmd,
                                            net::Out::KeepOpen { .. }
                                                | net::Out::KeepSend { .. }
                                                | net::Out::KeepBlobs { .. }
                                        ))
                                });
                            }
                            SyncState::Idle => {}
                        }
                    }
                }
                other => {
                    if let Some(board) = out_board(&other) {
                        if owned_by_other_live_subscriber(&inner, board, sub)
                            || inner.boards.get(board).is_some_and(|e| e.failed)
                        {
                            drop(inner);
                            fire_wakes(wakes);
                            return;
                        }
                        let is_join = matches!(&other, net::Out::Join { .. });
                        let is_keep_open = matches!(&other, net::Out::KeepOpen { .. });
                        if is_join || is_keep_open {
                            let entry = inner.boards.entry(board.to_owned()).or_insert_with(|| BoardEntry {
                                owner: sub,
                                relay: None,
                                relay_kind: RelayKind::LanOnly,
                                last_ticket: None,
                                n0_deadline: None,
                                joined: false,
                                open: false,
                                keeper_open: false,
                                failed: false,
                            });
                            entry.owner = sub;
                            entry.open = true;
                            if is_join {
                                entry.joined = true;
                            }
                            if is_keep_open {
                                entry.keeper_open = true;
                            }
                        }
                    }
                    match &mut inner.sync {
                        SyncState::Running { handle, user, .. } => handle.apply_net_out(user, other),
                        SyncState::Starting { queued, .. } => queued.push((sub, other)),
                        SyncState::Idle => {}
                    }
                }
            }
            // A board opened or closed in a tab: tell every core which boards the others keep.
            self.sync_roles_locked(&mut inner, &mut role_wakes);
        }

        if check_fw {
            self.check_lan_firewall();
        }
        if schedule_n0 {
            self.schedule_n0_wake(self.n0_timeout);
        }
        if let Some((boot_gen, user)) = boot_req {
            let wake = self.make_broadcast_wake();
            (self.starter)(boot_gen, user, self.boot_tx.clone(), wake);
        }
        fire_tagged(role_wakes);
        fire_wakes(wakes);
    }

    /// Execute a Google sign-in, token or certificate request on a background thread.
    pub fn run_auth(&self, sub: SubscriberId, out: auth::Out) {
        let auth_cell = self.auth.clone();
        let signed_in = self.inner.lock().unwrap_or_else(|e| e.into_inner()).signed_in.clone();
        let client_id = self.client_id.clone();
        let client_secret = self.client_secret.clone();
        let auth_dir = self.root.join("auth");
        let key_path = self.root.join("sync").join("node.key");
        let tx = self.auth_tx.clone();
        let wake = self.make_broadcast_wake();
        let _ = std::thread::Builder::new()
            .name("miref-auth".into())
            .spawn(move || {
                let get_auth = || -> Arc<Auth> {
                    auth_cell
                        .get_or_init(|| Arc::new(Auth::new(&client_id, &client_secret, &auth_dir)))
                        .clone()
                };
                let reported_client_id = if client_id.is_empty() || client_secret.is_empty() {
                    String::new()
                } else {
                    client_id.clone()
                };
                match out {
                    auth::Out::Status => {
                        let user = get_auth().user().map(to_core_user);
                        let _ = tx.send(AuthDelivery::All(auth::In::Status {
                            user,
                            client_id: reported_client_id,
                        }));
                    }
                    auth::Out::SignIn => {
                        if client_id.is_empty() || client_secret.is_empty() {
                            let _ = tx.send(AuthDelivery::To(
                                sub,
                                auth::In::Failed(auth::UNCONFIGURED_MSG.into()),
                            ));
                        } else {
                            // Bound to the device key, so the token of this sign-in can also prove the account.
                            let signed_in = match ref_sync::node_id_from_key_file(&key_path) {
                                Ok(node) => get_auth()
                                    .sign_in_bound_blocking(&ref_core::access::identity_nonce(&node)),
                                Err(_) => get_auth().sign_in_blocking(),
                            };
                            match signed_in {
                                Ok(user) => {
                                    let _ = tx.send(AuthDelivery::All(auth::In::Status {
                                        user: Some(to_core_user(user)),
                                        client_id: reported_client_id,
                                    }));
                                }
                                Err(err) => {
                                    eprintln!("miref: Google sign-in failed: {err:#}");
                                    let _ = tx.send(AuthDelivery::To(
                                        sub,
                                        auth::In::Failed(format!("{err:#}")),
                                    ));
                                }
                            }
                        }
                    }
                    auth::Out::SignOut => match get_auth().sign_out() {
                        Ok(()) => {
                            let _ = tx.send(AuthDelivery::All(auth::In::Status {
                                user: None,
                                client_id: reported_client_id,
                            }));
                        }
                        Err(err) => {
                            let _ = tx.send(AuthDelivery::To(
                                sub,
                                auth::In::Failed(format!("{err:#}")),
                            ));
                        }
                    },
                    auth::Out::Token { nonce } => {
                        if client_id.is_empty() || client_secret.is_empty() {
                            let _ = tx.send(AuthDelivery::To(
                                sub,
                                auth::In::Failed(auth::UNCONFIGURED_MSG.into()),
                            ));
                        } else {
                            let auth = get_auth();
                            if let Some(token) = auth.identity_token(&nonce) {
                                let _ = tx.send(AuthDelivery::To(sub, auth::In::Token { nonce, token }));
                            } else {
                                match auth.sign_in_bound_blocking(&nonce) {
                                    Ok(user) => match auth.identity_token(&nonce) {
                                        Some(token) => {
                                            let _ = tx.send(AuthDelivery::To(
                                                sub,
                                                auth::In::Token { nonce, token },
                                            ));
                                            // The other tabs, with the lead among them, hear who signed in.
                                            let _ = tx.send(AuthDelivery::All(auth::In::Status {
                                                user: Some(to_core_user(user)),
                                                client_id: reported_client_id,
                                            }));
                                        }
                                        None => {
                                            let _ = tx.send(AuthDelivery::To(
                                                sub,
                                                auth::In::Failed(
                                                    ref_core::i18n::tr("Google did not return an ID token.")
                                                        .into_owned(),
                                                ),
                                            ));
                                        }
                                    },
                                    Err(err) => {
                                        let _ = tx.send(AuthDelivery::To(
                                            sub,
                                            auth::In::Failed(format!("{err:#}")),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    auth::Out::TokenQuiet { nonce } => {
                        let token = if client_id.is_empty() { None } else { get_auth().identity_token(&nonce) };
                        let answer = match token {
                            Some(token) => auth::In::Token { nonce, token },
                            None => auth::In::NoToken,
                        };
                        let _ = tx.send(AuthDelivery::To(sub, answer));
                    }
                    auth::Out::FetchCerts => match fetch_google_certs() {
                        Ok(bytes) => {
                            let _ = tx.send(AuthDelivery::All(auth::In::Certs(bytes)));
                        }
                        Err(err) => {
                            let _ = tx.send(AuthDelivery::To(sub, auth::In::Failed(err)));
                        }
                    },
                    auth::Out::AccountKey { op } => {
                        // A sign-in made a moment ago is not in `signed_in` before the next drain.
                        let user = signed_in
                            .or_else(|| auth_cell.get().and_then(|a| a.user()).map(to_core_user));
                        let answer = account_key_answer(&auth_dir, user.as_ref(), op);
                        let _ = tx.send(AuthDelivery::To(sub, answer));
                    }
                    auth::Out::CancelSignIn => {}
                }
                wake();
            });
    }

    /// Process-wide notice center shared with the main-thread OS notifier.
    pub(crate) fn notices(&self) -> Arc<crate::notices::NoticeCenter> {
        self.notices.clone()
    }

    /// Check for updates once across the process, broadcasting status updates to all subscribers.
    pub fn check_updates(&self) {
        if self.update_apply_active.load(Ordering::SeqCst)
            || self.update_check_active.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let tx = self.misc_tx.clone();
        let wake = self.make_broadcast_wake();
        let updater = self.updater.clone();
        let notices = self.notices.clone();
        let active = self.update_check_active.clone();
        let spawned = std::thread::Builder::new().name("miref-updates".into()).spawn(move || {
            let tx_progress = tx.clone();
            let wake_progress = wake.clone();
            let status = updater.check(move |progress| {
                let _ = tx_progress.send(MiscEvent::Update(progress));
                wake_progress();
            });
            notices.set_update(&status);
            notices.request_evaluate();
            active.store(false, Ordering::SeqCst);
            let _ = tx.send(MiscEvent::Update(status));
            wake();
        });
        if spawned.is_err() {
            self.update_check_active.store(false, Ordering::SeqCst);
        }
    }

    pub fn check_notices(&self) {
        match self.notices.begin_refresh() {
            crate::notices::Refresh::Disabled { changed } => {
                if changed {
                    let _ = self.misc_tx.send(MiscEvent::Notices);
                    self.make_broadcast_wake()();
                }
                self.notices.request_evaluate();
            }
            crate::notices::Refresh::NoSource { changed } => {
                if changed {
                    let _ = self.misc_tx.send(MiscEvent::Notices);
                    self.make_broadcast_wake()();
                }
                self.notices.request_evaluate();
            }
            crate::notices::Refresh::Fetch { url, changed } => {
                if changed {
                    let _ = self.misc_tx.send(MiscEvent::Notices);
                    self.make_broadcast_wake()();
                }
                if self.notice_check_active.swap(true, Ordering::SeqCst) {
                    self.notices.request_evaluate();
                    return;
                }
                let tx = self.misc_tx.clone();
                let wake = self.make_broadcast_wake();
                let center = self.notices.clone();
                let active = self.notice_check_active.clone();
                let spawned = std::thread::Builder::new().name("miref-notices".into()).spawn(move || {
                    center.commit(crate::notices::fetch(&url));
                    active.store(false, Ordering::SeqCst);
                    let _ = tx.send(MiscEvent::Notices);
                    wake();
                    center.request_evaluate();
                });
                if spawned.is_err() {
                    self.notice_check_active.store(false, Ordering::SeqCst);
                    self.notices.request_evaluate();
                }
            }
        }
    }

    pub fn dismiss_notice(&self, id: &str) {
        if self.notices.dismiss(id) {
            let _ = self.misc_tx.send(MiscEvent::Notices);
            self.make_broadcast_wake()();
        }
    }

    /// Claim the process-wide restart and announce it to all sessions.
    pub fn begin_update_restart(&self, status: settings::UpdateStatus) -> bool {
        if self.update_apply_active.swap(true, Ordering::SeqCst) {
            return false;
        }
        if self.update_check_active.load(Ordering::SeqCst) {
            self.fail_update_restart(ref_core::i18n::tr("Checking for updates…").into_owned());
            return false;
        }
        self.notices.set_update(&status);
        let _ = self.misc_tx.send(MiscEvent::Update(status));
        self.make_broadcast_wake()();
        true
    }

    pub fn is_restarting(&self) -> bool {
        self.update_apply_active.load(Ordering::SeqCst)
    }

    pub fn fail_update_restart(&self, message: String) {
        self.update_apply_active.store(false, Ordering::SeqCst);
        let status = settings::UpdateStatus::Failed(message);
        self.notices.set_update(&status);
        let _ = self.misc_tx.send(MiscEvent::Update(status));
        self.make_broadcast_wake()();
    }

    #[cfg(test)]
    pub(crate) fn set_apply_update_hook(&self, hook: impl Fn(SubscriberId) + Send + Sync + 'static) {
        *self.apply_update_hook.lock().unwrap() = Some(Box::new(hook));
    }

    /// Launch the helper after the initial save. Keep the restart claimed until quit or failure.
    pub fn apply_update(&self, requester: SubscriberId) {
        #[cfg(test)]
        if let Some(hook) = self.apply_update_hook.lock().unwrap().as_ref() {
            hook(requester);
            return;
        }
        let tx = self.misc_tx.clone();
        let wake = self.make_broadcast_wake();
        let updater = self.updater.clone();
        let notices = self.notices.clone();
        let active = self.update_apply_active.clone();
        let spawned = std::thread::Builder::new().name("miref-update-apply".into()).spawn(move || {
            let status = match updater.apply() {
                crate::updater::ApplyOutcome::QuitForRestart(handoff) => {
                    let _ = tx.send(MiscEvent::QuitForUpdate { target: requester, handoff });
                    wake();
                    return;
                }
                crate::updater::ApplyOutcome::OpenDownload { url, status, error } => {
                    if let Some(error) = error {
                        let _ = tx.send(MiscEvent::Update(settings::UpdateStatus::Failed(error)));
                    }
                    let _ = tx.send(MiscEvent::OpenUrl { target: requester, url });
                    status
                }
                crate::updater::ApplyOutcome::Failed(status) => status,
            };
            notices.set_update(&status);
            notices.request_evaluate();
            active.store(false, Ordering::SeqCst);
            let _ = tx.send(MiscEvent::Update(status));
            wake();
        });
        if let Err(error) = spawned {
            self.fail_update_restart(error.to_string());
        }
    }

    /// Probe Windows Firewall on a background thread and broadcast LAN inbound rule status.
    pub fn check_lan_firewall(&self) {
        #[cfg(target_os = "windows")]
        {
            if self.fw_check_active.swap(true, Ordering::SeqCst) {
                return;
            }
            let tx = self.misc_tx.clone();
            let wake = self.make_broadcast_wake();
            let active = self.fw_check_active.clone();
            let spawned = std::thread::Builder::new().name("miref-fw-check".into()).spawn(move || {
                let blocked = crate::platform::lan_firewall_blocked();
                active.store(false, Ordering::SeqCst);
                let _ = tx.send(MiscEvent::FirewallBlocked(blocked));
                wake();
            });
            if spawned.is_err() {
                self.fw_check_active.store(false, Ordering::SeqCst);
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = &self.fw_check_active;
        }
    }

    /// Hide every visible MiRef window before an interactive region capture.
    ///
    /// Returns `None` if another window already has a region capture in flight. Otherwise hides
    /// `invoking` first via `hide_invoking` and every other window in `all` via `hide_other`,
    /// returning the set of windows that must be restored once capture ends.
    pub fn hide_windows_for_capture<W: Eq>(
        &self,
        invoking: W,
        all: impl IntoIterator<Item = W>,
        mut hide_invoking: impl FnMut(&W) -> bool,
        mut hide_other: impl FnMut(&W) -> bool,
    ) -> Option<HiddenWindows<W>> {
        if self.capture_active.swap(true, Ordering::SeqCst) {
            return None;
        }
        let invoking_hidden = hide_invoking(&invoking);
        let mut others_hidden = Vec::new();
        for win in all {
            if win != invoking && hide_other(&win) {
                others_hidden.push(win);
            }
        }
        Some(HiddenWindows { invoking, invoking_hidden, others_hidden })
    }

    /// Restore all windows hidden by [`hide_windows_for_capture`](Self::hide_windows_for_capture),
    /// bringing other windows back first and the invoking window last so it regains focus, then
    /// release the process-wide capture lock.
    pub fn restore_windows_after_capture<W>(
        &self,
        hidden: HiddenWindows<W>,
        mut restore_other: impl FnMut(&W),
        mut restore_invoking: impl FnMut(&W),
    ) {
        for win in &hidden.others_hidden {
            restore_other(win);
        }
        if hidden.invoking_hidden {
            restore_invoking(&hidden.invoking);
        }
        self.end_capture();
    }

    /// Release the process-wide capture lock after custom async restoration completes.
    pub fn end_capture(&self) {
        self.capture_active.store(false, Ordering::SeqCst);
    }

    /// Name the lead and send `hub::In::Role` to every core whose role changed: a core joined or
    /// left, or a tab opened or closed a board.
    fn sync_roles_locked(
        &self,
        inner: &mut BrokerInner,
        wakes: &mut Vec<(SubscriberId, Arc<dyn Fn() + Send + Sync>)>,
    ) {
        let lead = inner.subscribers.keys().min().copied();
        if inner.lead != lead {
            // The new lead has its own state; an older view would overwrite it in the other cores.
            inner.account_view = None;
            inner.lead = lead;
        }
        let live: Vec<SubscriberId> = inner.subscribers.keys().copied().collect();
        let others = live.len() > 1;
        let mut open: HashMap<SubscriberId, Vec<String>> = HashMap::new();
        for (board, entry) in &inner.boards {
            if !entry.open || !live.contains(&entry.owner) {
                continue;
            }
            for id in &live {
                if *id != entry.owner {
                    open.entry(*id).or_default().push(board.clone());
                }
            }
        }
        // A board that was never shared has no entry above.
        for (owner, sub) in &inner.subscribers {
            let Some(board) = &sub.board else { continue };
            for id in live.iter().filter(|id| *id != owner) {
                open.entry(*id).or_default().push(board.clone());
            }
        }
        for boards in open.values_mut() {
            boards.sort();
            boards.dedup();
        }
        let view = inner.account_view.clone();
        for id in live {
            let role =
                hub::In::Role { lead: Some(id) == lead, others, open: open.remove(&id).unwrap_or_default() };
            let Some(sub) = inner.subscribers.get(&id) else { continue };
            let changed = sub.role.as_ref() != Some(&role);
            let needs_view = !sub.view_sent;
            if changed {
                if let Some(sub) = inner.subscribers.get_mut(&id) {
                    sub.role = Some(role.clone());
                }
                push_tagged(&mut inner.subscribers, id, BrokerEvent::Account(role), wakes);
            }
            // A core that joins later starts from the lead's last view.
            if needs_view && Some(id) != lead && let Some(view) = &view {
                if let Some(sub) = inner.subscribers.get_mut(&id) {
                    sub.view_sent = true;
                }
                push_tagged(
                    &mut inner.subscribers,
                    id,
                    BrokerEvent::Account(hub::In::View(view.clone())),
                    wakes,
                );
            }
        }
    }

    /// The board a tab shows now (`None`: the home screen). The lead leaves it to that tab.
    pub fn set_board(&self, sub: SubscriberId, board: Option<&str>) {
        let mut wakes = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = inner.subscribers.get_mut(&sub) else { return };
            if entry.board.as_deref() == board {
                return;
            }
            entry.board = board.map(str::to_owned);
            self.sync_roles_locked(&mut inner, &mut wakes);
        }
        fire_tagged(wakes);
    }

    /// Run one `hub::Out` from a core: a click to the lead, or the lead's view to every other core.
    pub fn run_account(&self, from: SubscriberId, out: hub::Out) {
        let mut wakes = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match out {
                hub::Out::Cmd(cmd) => {
                    if let Some(lead) = inner.lead.filter(|lead| *lead != from) {
                        push_tagged(
                            &mut inner.subscribers,
                            lead,
                            BrokerEvent::Account(hub::In::Cmd(cmd)),
                            &mut wakes,
                        );
                    }
                }
                hub::Out::View(view) => {
                    if inner.lead != Some(from) {
                        return;
                    }
                    inner.account_view = Some(view.clone());
                    let targets: Vec<SubscriberId> =
                        inner.subscribers.keys().copied().filter(|id| *id != from).collect();
                    for id in targets {
                        if let Some(sub) = inner.subscribers.get_mut(&id) {
                            sub.view_sent = true;
                        }
                        push_tagged(
                            &mut inner.subscribers,
                            id,
                            BrokerEvent::Account(hub::In::View(view.clone())),
                            &mut wakes,
                        );
                    }
                }
            }
        }
        fire_tagged(wakes);
    }

    /// Test hook: the signed-in account the shell acts for.
    #[cfg(test)]
    pub(crate) fn set_signed_in_for_test(&self, user: Option<auth::User>) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).signed_in = user;
    }

    /// Poll all shared background channels, route events to their target subscribers, and return
    /// every event queued for `sub`.
    pub fn drain(&self, sub: SubscriberId) -> Vec<BrokerEvent> {
        let (events, wakes) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut wakes = Vec::new();
            self.poll_locked(&mut inner, &mut wakes);
            let out = inner
                .subscribers
                .get_mut(&sub)
                .map(|s| s.queue.drain(..).collect())
                .unwrap_or_default();
            // Do not re-wake the subscriber that just drained its own queue.
            wakes.retain(|(id, _)| *id != sub);
            (out, wakes.into_iter().map(|(_, w)| w).collect::<Vec<_>>())
        };
        fire_wakes(wakes);
        events
    }

    /// Shut down the shared sync endpoint only when no subscribers remain.
    pub fn shutdown_if_idle(&self) {
        let to_stop = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !inner.subscribers.is_empty() {
                return;
            }
            inner.boot_gen = inner.boot_gen.wrapping_add(1);
            inner.boards.clear();
            std::mem::replace(&mut inner.sync, SyncState::Idle)
        };
        if let SyncState::Running { handle, .. } = to_stop {
            handle.shutdown();
        }
    }

    /// Unconditionally shut down the shared sync endpoint (called once on app quit).
    pub fn shutdown(&self) {
        let to_stop = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.boot_gen = inner.boot_gen.wrapping_add(1);
            inner.boards.clear();
            std::mem::replace(&mut inner.sync, SyncState::Idle)
        };
        if let SyncState::Running { handle, .. } = to_stop {
            handle.shutdown();
        }
    }

    fn sync_wake_hooks_locked(&self, inner: &BrokerInner) {
        let wakes: Vec<_> = inner.subscribers.values().map(|s| s.wake.clone()).collect();
        *self.wake_hook.lock().unwrap_or_else(|e| e.into_inner()) = wakes;
    }

    fn make_broadcast_wake(&self) -> Arc<dyn Fn() + Send + Sync> {
        let hooks = self.wake_hook.clone();
        Arc::new(move || {
            let list = hooks.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for wake in list {
                wake();
            }
        })
    }

    fn schedule_n0_wake(&self, delay: Duration) {
        if delay.is_zero() {
            return;
        }
        let wake = self.make_broadcast_wake();
        let _ = std::thread::Builder::new()
            .name("miref-n0-timeout".into())
            .spawn(move || {
                std::thread::sleep(delay);
                wake();
            });
    }

    fn poll_locked(
        &self,
        inner: &mut BrokerInner,
        wakes: &mut Vec<(SubscriberId, Arc<dyn Fn() + Send + Sync>)>,
    ) {
        // 1. Complete any finished sync endpoint boot.
        while let Ok(boot) = inner.boot_rx.try_recv() {
            match boot {
                SyncBoot::Ready { boot_gen, handle, rx, mut user } => {
                    if boot_gen != inner.boot_gen {
                        handle.shutdown();
                        continue;
                    }
                    let wake = self.make_broadcast_wake();
                    handle.set_wake(Box::new(move || wake()));
                    if inner.keeper.is_some() {
                        handle.keeper_set(inner.keeper.clone());
                    }
                    if let Some(addr) = inner.keep_account.clone() {
                        handle.keeper_account(Some(addr));
                    }

                    let prev = std::mem::replace(
                        &mut inner.sync,
                        SyncState::Idle,
                    );
                    let (latest_user, queued, legacy_starts) = match prev {
                        SyncState::Starting { latest_user, queued, legacy_starts } => {
                            (latest_user, queued, legacy_starts)
                        }
                        _ => (user.clone(), Vec::new(), Vec::new()),
                    };
                    if latest_user != user {
                        user = latest_user;
                        handle.update_user(user.clone());
                    }

                    // Apply every pending board's relay policy before flushing Join commands.
                    let board_relays: Vec<(String, SubscriberId, Option<String>, RelayKind)> = inner
                        .boards
                        .iter()
                        .filter(|(_, e)| !e.failed)
                        .map(|(b, e)| (b.clone(), e.owner, e.relay.clone(), e.relay_kind))
                        .collect();
                    let mut failed_boards = Vec::new();
                    let mut arm_n0_wake = false;
                    for (board, owner, relay, kind) in board_relays {
                        if let Err(message) = handle.set_board_relay(&board, relay.as_deref()) {
                            handle.clear_board_relay(&board);
                            failed_boards.push((board, owner, message));
                        } else if kind == RelayKind::N0 {
                            let ticket = handle.ticket_for_board(&board);
                            if !ticket_ready(kind, &ticket)
                                && let Some(entry) = inner.boards.get_mut(&board)
                            {
                                entry.n0_deadline = Some(Instant::now() + self.n0_timeout);
                                arm_n0_wake = true;
                            }
                        }
                    }
                    if arm_n0_wake {
                        self.schedule_n0_wake(self.n0_timeout);
                    }
                    for (board, owner, message) in failed_boards {
                        if let Some(entry) = inner.boards.get_mut(&board) {
                            entry.failed = true;
                            entry.joined = false;
                            entry.last_ticket = None;
                            entry.n0_deadline = None;
                        }
                        push_tagged(
                            &mut inner.subscribers,
                            owner,
                            BrokerEvent::Net(net::In::BoardError { board, message }),
                            wakes,
                        );
                    }

                    // Replay queued commands for still-active, non-failed boards.
                    for (_, cmd) in queued {
                        if let Some(board) = out_board(&cmd)
                            && inner.boards.get(board).is_none_or(|e| e.failed)
                        {
                            continue;
                        }
                        if let net::Out::UpdateUser { user: next } = cmd {
                            user = to_user_info(&next);
                            handle.update_user(user.clone());
                        } else {
                            handle.apply_net_out(&user, cmd);
                        }
                    }

                    let node = handle.node_id();
                    let legacy_ticket = handle.ticket();
                    for sub in legacy_starts {
                        push_tagged(
                            &mut inner.subscribers,
                            sub,
                            BrokerEvent::Net(net::In::Started {
                                board: String::new(),
                                node: node.clone(),
                                ticket: legacy_ticket.clone(),
                            }),
                            wakes,
                        );
                    }

                    inner.sync = SyncState::Running { handle, rx, user };
                }
                SyncBoot::Failed { boot_gen, message } => {
                    if boot_gen != inner.boot_gen {
                        continue;
                    }
                    inner.sync = SyncState::Idle;
                    inner.boards.clear();
                    broadcast_tagged(
                        &mut inner.subscribers,
                        || BrokerEvent::Net(net::In::Error(message.clone())),
                        wakes,
                    );
                }
            }
        }

        // 2. Drain SyncEvents, board-scoped transport errors, and updated board tickets.
        let mut disconnected = false;
        let mut ended = false;
        let mut incoming_events = Vec::new();
        let mut board_errors = Vec::new();
        let mut ready_tickets = Vec::new();

        if let SyncState::Running { handle, rx, .. } = &inner.sync {
            ended = handle.is_stopped();
            loop {
                match rx.try_recv() {
                    Ok(ev) => incoming_events.push(ev),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            board_errors = handle.take_board_errors();
            for (board, _) in &board_errors {
                handle.leave(board);
                handle.clear_board_relay(board);
            }
            if !disconnected && !ended {
                let node = handle.node_id();
                let now = Instant::now();
                let mut n0_timed_out = Vec::new();
                for (board, entry) in &mut inner.boards {
                    if entry.failed || board_errors.iter().any(|(b, _)| b == board) {
                        continue;
                    }
                    let ticket = handle.ticket_for_board(board);
                    if ticket_ready(entry.relay_kind, &ticket) {
                        entry.n0_deadline = None;
                        if entry.last_ticket.as_deref() != Some(ticket.as_str()) {
                            entry.last_ticket = Some(ticket.clone());
                            ready_tickets.push((entry.owner, board.clone(), node.clone(), ticket));
                        }
                    } else if entry.relay_kind == RelayKind::N0
                        && entry.last_ticket.is_none()
                        && entry.n0_deadline.is_some_and(|deadline| now >= deadline)
                    {
                        n0_timed_out.push(board.clone());
                    }
                }
                for board in n0_timed_out {
                    handle.leave(&board);
                    handle.clear_board_relay(&board);
                    board_errors.push((
                        board,
                        ref_core::i18n::tr("Can't connect").into_owned(),
                    ));
                }
            }
        }

        let saw_error = incoming_events.iter().any(|ev| matches!(ev, SyncEvent::Error(_)));
        for ev in incoming_events {
            if let Some(mapped) = map_sync_event(ev) {
                if let Some(board) = in_board(&mapped) {
                    if let Some(owner) = inner.boards.get(board).filter(|e| !e.failed).map(|e| e.owner) {
                        push_tagged(&mut inner.subscribers, owner, BrokerEvent::Net(mapped), wakes);
                    }
                } else if matches!(
                    &mapped,
                    net::In::KeeperAccountUp | net::In::KeeperAccountFrame { .. }
                ) {
                    // No board owns these: only the lead core runs the account work.
                    if let Some(lead) = inner.lead {
                        push_tagged(&mut inner.subscribers, lead, BrokerEvent::Net(mapped), wakes);
                    }
                } else {
                    broadcast_tagged(
                        &mut inner.subscribers,
                        || BrokerEvent::Net(mapped.clone()),
                        wakes,
                    );
                }
            }
        }

        for (board, message) in board_errors {
            if let Some(entry) = inner.boards.get_mut(&board) {
                let owner = entry.owner;
                entry.failed = true;
                entry.joined = false;
                entry.last_ticket = None;
                entry.n0_deadline = None;
                push_tagged(
                    &mut inner.subscribers,
                    owner,
                    BrokerEvent::Net(net::In::BoardError { board, message }),
                    wakes,
                );
            }
        }

        for (owner, board, node, ticket) in ready_tickets {
            push_tagged(
                &mut inner.subscribers,
                owner,
                BrokerEvent::Net(net::In::Started { board, node, ticket }),
                wakes,
            );
        }

        if disconnected || (ended && !saw_error) {
            inner.sync = SyncState::Idle;
            inner.boards.clear();
            let msg = ref_core::i18n::tr("Live sync stopped.").into_owned();
            broadcast_tagged(
                &mut inner.subscribers,
                || BrokerEvent::Net(net::In::Error(msg.clone())),
                wakes,
            );
        } else if ended {
            inner.sync = SyncState::Idle;
            inner.boards.clear();
        }

        // 3. Drain auth results.
        while let Ok(delivery) = inner.auth_rx.try_recv() {
            match delivery {
                AuthDelivery::To(target, ev) => {
                    push_tagged(&mut inner.subscribers, target, BrokerEvent::Auth(ev), wakes);
                }
                AuthDelivery::All(ev) => {
                    if let auth::In::Status { user, .. } = &ev {
                        inner.signed_in = user.clone();
                    }
                    broadcast_tagged(&mut inner.subscribers, || BrokerEvent::Auth(ev.clone()), wakes);
                }
            }
        }

        // 4. Drain updater and firewall events.
        while let Ok(event) = inner.misc_rx.try_recv() {
            match event {
                MiscEvent::Update(status) => {
                    broadcast_tagged(
                        &mut inner.subscribers,
                        || BrokerEvent::Update(status.clone()),
                        wakes,
                    );
                }
                MiscEvent::Notices => {
                    let visible = self.notices.broadcast_visible();
                    broadcast_tagged(&mut inner.subscribers, || BrokerEvent::Notices(visible.clone()), wakes);
                }
                MiscEvent::FirewallBlocked(blocked) => {
                    broadcast_tagged(
                        &mut inner.subscribers,
                        || BrokerEvent::Net(net::In::FirewallBlocked(blocked)),
                        wakes,
                    );
                }
                MiscEvent::OpenUrl { target, url } => {
                    if let Some(dest) = pick_single_target(&inner.subscribers, target) {
                        push_tagged(&mut inner.subscribers, dest, BrokerEvent::OpenUrl(url), wakes);
                    }
                }
                MiscEvent::QuitForUpdate { target, handoff } => {
                    if let Some(dest) = pick_single_target(&inner.subscribers, target) {
                        push_tagged(&mut inner.subscribers, dest, BrokerEvent::QuitForUpdate(handoff), wakes);
                    } else {
                        drop(handoff);
                        self.update_apply_active.store(false, Ordering::SeqCst);
                    }
                }
            }
        }

        // A boot, a disconnect or a failed board changes which boards the other cores see open.
        self.sync_roles_locked(inner, wakes);
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn owned_by_other_live_subscriber(inner: &BrokerInner, board: &str, sub: SubscriberId) -> bool {
    inner
        .boards
        .get(board)
        .is_some_and(|entry| entry.owner != sub && inner.subscribers.contains_key(&entry.owner))
}

fn ticket_ready(kind: RelayKind, ticket: &str) -> bool {
    match kind {
        RelayKind::LanOnly => !ticket.is_empty(),
        RelayKind::N0 | RelayKind::Custom => ref_sync::ticket_relay_url(ticket).is_some(),
    }
}

fn pick_single_target(
    subscribers: &HashMap<SubscriberId, Subscriber>,
    preferred: SubscriberId,
) -> Option<SubscriberId> {
    if subscribers.contains_key(&preferred) {
        Some(preferred)
    } else {
        subscribers.keys().min().copied()
    }
}

fn push_to(
    subscribers: &mut HashMap<SubscriberId, Subscriber>,
    target: SubscriberId,
    event: BrokerEvent,
    wakes: &mut Vec<Arc<dyn Fn() + Send + Sync>>,
) {
    if let Some(sub) = subscribers.get_mut(&target) {
        sub.queue.push_back(event);
        wakes.push(sub.wake.clone());
    }
}

fn push_tagged(
    subscribers: &mut HashMap<SubscriberId, Subscriber>,
    target: SubscriberId,
    event: BrokerEvent,
    wakes: &mut Vec<(SubscriberId, Arc<dyn Fn() + Send + Sync>)>,
) {
    if let Some(sub) = subscribers.get_mut(&target) {
        sub.queue.push_back(event);
        wakes.push((target, sub.wake.clone()));
    }
}

fn broadcast_tagged(
    subscribers: &mut HashMap<SubscriberId, Subscriber>,
    mut make: impl FnMut() -> BrokerEvent,
    wakes: &mut Vec<(SubscriberId, Arc<dyn Fn() + Send + Sync>)>,
) {
    for (&id, sub) in subscribers.iter_mut() {
        sub.queue.push_back(make());
        wakes.push((id, sub.wake.clone()));
    }
}

fn fire_wakes(wakes: Vec<Arc<dyn Fn() + Send + Sync>>) {
    for wake in wakes {
        wake();
    }
}

fn fire_tagged(wakes: Vec<(SubscriberId, Arc<dyn Fn() + Send + Sync>)>) {
    for (_, wake) in wakes {
        wake();
    }
}

fn out_board(out: &net::Out) -> Option<&str> {
    match out {
        net::Out::Start { board, .. } if !board.is_empty() => Some(board.as_str()),
        net::Out::Join { board, .. }
        | net::Out::Leave { board }
        | net::Out::Allow { board, .. }
        | net::Out::Doc { board, .. }
        | net::Out::Access { board, .. }
        | net::Out::Presence { board, .. }
        | net::Out::HaveBlobs { board, .. }
        | net::Out::WantBlobs { board, .. }
        | net::Out::PrioritizeBlobs { board, .. }
        | net::Out::KeepOpen { board, .. }
        | net::Out::KeepClose { board }
        | net::Out::KeepSend { board, .. }
        | net::Out::KeepBlobs { board, .. }
        | net::Out::KeepRecord { board, .. }
        | net::Out::CommentsJoin { board, .. }
        | net::Out::CommentsDoc { board, .. } => Some(board.as_str()),
        net::Out::Start { .. }
        | net::Out::UpdateUser { .. }
        | net::Out::Keeper { .. }
        | net::Out::KeepAccount { .. }
        | net::Out::KeepAccountSend { .. } => None,
    }
}

fn in_board(incoming: &net::In) -> Option<&str> {
    match incoming {
        net::In::Started { board, .. } if !board.is_empty() => Some(board.as_str()),
        net::In::PeerUp { board, .. }
        | net::In::PeerDown { board, .. }
        | net::In::PeerSeen { board, .. }
        | net::In::DocHello { board, .. }
        | net::In::DocUpdate { board, .. }
        | net::In::Presence { board, .. }
        | net::In::Access { board, .. }
        | net::In::BlobReady { board, .. }
        | net::In::BlobProgress { board, .. }
        | net::In::BlobServed { board, .. }
        | net::In::BoardError { board, .. }
        | net::In::KeeperUp { board }
        | net::In::KeeperDown { board }
        | net::In::KeeperFrame { board, .. }
        | net::In::KeepRecord { board, .. }
        | net::In::KeptBlob { board, .. }
        | net::In::PeerCaps { board, .. }
        | net::In::PeerPath { board, .. }
        | net::In::CommentsHello { board, .. }
        | net::In::CommentsUpdate { board, .. } => Some(board.as_str()),
        net::In::Started { .. }
        | net::In::KeeperAccountUp
        | net::In::KeeperAccountFrame { .. }
        | net::In::FirewallBlocked(_)
        | net::In::Error(_) => None,
    }
}

pub(crate) fn apply_net_out(handle: &SyncHandle, user: &UserInfo, out: net::Out) {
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
        net::Out::KeepAccount { addr } => handle.keeper_account(addr),
        net::Out::KeepAccountSend { frame } => handle.keeper_account_send(frame),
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

pub(crate) fn map_sync_event(event: SyncEvent) -> Option<net::In> {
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
        SyncEvent::BlobReady { board, hash } => net::In::BlobReady { board, hash },
        SyncEvent::BlobProgress { board, hash, done, total } => {
            net::In::BlobProgress { board, hash, done, total }
        }
        SyncEvent::BlobServed { board, hash, node } => net::In::BlobServed { board, hash, node },
        SyncEvent::KeeperUp { board } => net::In::KeeperUp { board },
        SyncEvent::KeeperDown { board } => net::In::KeeperDown { board },
        SyncEvent::KeeperFrame { board, bytes } => net::In::KeeperFrame { board, bytes },
        SyncEvent::KeeperAccountUp => net::In::KeeperAccountUp,
        SyncEvent::KeeperAccountFrame { bytes } => net::In::KeeperAccountFrame { bytes },
        SyncEvent::KeepRecord { board, node, bytes } => net::In::KeepRecord { board, node, bytes },
        SyncEvent::KeptBlob { board, hash, ok, ct_hash } => net::In::KeptBlob { board, hash, ok, ct_hash },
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
    })
}

/// Run one account key operation for the signed-in account. The answer never holds a secret text.
fn account_key_answer(
    dir: &Path,
    user: Option<&auth::User>,
    op: auth::KeyOp,
) -> auth::In {
    fn problem(sub: &str, text: String) -> auth::In {
        auth::In::AccountKey {
            sub: sub.to_owned(),
            key: None,
            key_gen: 0,
            problem: Some(auth::StoreProblem::Other(text)),
        }
    }
    let Some(user) = user.filter(|user| !user.sub.is_empty()) else {
        return problem("", "no signed-in account".to_owned());
    };
    let sub = user.sub.clone();
    let failed = |e: anyhow::Error| problem(&sub, format!("{e:#}"));
    match op {
        auth::KeyOp::Load => match ref_auth::account_key_load(dir, &sub) {
            Ok(Some(key)) => auth::In::AccountKey {
                sub,
                key: Some(key.key),
                key_gen: key.key_gen,
                problem: None,
            },
            Ok(None) => auth::In::AccountKey { sub, key: None, key_gen: 0, problem: None },
            Err(e) => failed(e),
        },
        auth::KeyOp::Create => match ref_auth::account_key_create(dir, &sub) {
            Ok(key) => auth::In::AccountKey {
                sub,
                key: Some(key.key),
                key_gen: key.key_gen,
                problem: None,
            },
            Err(e) => failed(e),
        },
        auth::KeyOp::Store { key, key_gen } => {
            let stored = ref_auth::AccountKey { key, key_gen };
            match ref_auth::account_key_store(dir, &sub, &stored) {
                Ok(()) => auth::In::AccountKey { sub, key: Some(key), key_gen, problem: None },
                Err(e) => failed(e),
            }
        }
    }
}

fn to_core_user(user: GoogleUser) -> auth::User {
    auth::User {
        sub: user.sub,
        email: user.email.to_lowercase(),
        name: user.name,
        picture: user.picture.unwrap_or_default(),
    }
}

fn account_user_info(user: &auth::User) -> UserInfo {
    let user_id = if !user.email.trim().is_empty() {
        user.email.trim().to_owned()
    } else if !user.name.trim().is_empty() {
        user.name.trim().to_owned()
    } else {
        "local-user".to_owned()
    };
    UserInfo { user_id, name: user.name.clone(), color: DEFAULT_COLOR }
}

fn to_user_info(user: &net::PeerUser) -> UserInfo {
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

fn to_peer_user(user: UserInfo) -> net::PeerUser {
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
    if raw.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some([r, g, b])
}

fn resolved_env(compiled: Option<&str>, env_key: &str) -> String {
    if let Some(val) = compiled.map(str::trim).filter(|s| !s.is_empty()) {
        return val.to_owned();
    }
    std::env::var(env_key)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
}

fn fetch_google_certs() -> Result<Vec<u8>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::blocking::Client::builder()
        .tls_backend_rustls()
        .user_agent("MiRef-GPUI/0.1")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| ref_core::i18n::trf("Could not create HTTP client: {error}", &[("error", &e.to_string())]))?;
    let resp = client
        .get(CERTS_URL)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| ref_core::i18n::trf("Could not fetch Google signing keys: {error}", &[("error", &e.to_string())]))?;
    resp.bytes()
        .map(|b| b.to_vec())
        .map_err(|e| ref_core::i18n::trf("Could not read Google signing keys: {error}", &[("error", &e.to_string())]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn broker_blob_lookup_keeps_link_paths_out_of_peer_reads() {
        use ref_core::linked_images::{self, LinkEntry, LinksFile, StoredPath};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("library");
        let source = dir.path().join("external.png");
        let bytes = b"source bytes";
        let hash = blake3::hash(bytes).to_hex().to_string();
        let preview = blake3::hash(b"preview").to_hex().to_string();
        std::fs::write(&source, bytes).unwrap();
        let mut file = LinksFile::default();
        file.links.insert("0123456789abcdef-1".into(), LinkEntry {
            item: "image".into(), asset: hash.clone(), preview: preview.clone(),
            name: "external.png".into(), path: StoredPath::from_path(&source),
            size: bytes.len() as u64, mtime: 0,
        });
        let store = crate::store::FileStore::with_root(root.clone());
        linked_images::write_links(&store, "board-test", &file).unwrap();
        let blobs = LibraryBlobs { root: Arc::new(RwLock::new(root)) };
        assert!(!blobs.has("board-test", &hash));
        assert!(!blobs.path("board-test", &hash).exists());
        assert_ne!(blobs.path("board-test", &hash), source);
    }

    #[test]
    fn notices_new_subscriber_and_toggle_broadcast_cached_state() {
        let mut h = Harness::new();
        h.broker.notices = Arc::new(crate::notices::tests::center(h._dir.path(), Some("https://example.com/notice"), crate::notices::tests::KEY));
        assert!(h.broker.notices.commit(Ok(crate::notices::tests::VALID.into())));
        let sub = h.broker.subscribe(|| {});
        assert!(matches!(drain_board(&h.broker, sub).as_slice(), [BrokerEvent::Notices(list)] if list.len() == 1));
        std::fs::write(h._dir.path().join("settings.json"), r#"{"notifyNews":false}"#).unwrap();
        h.broker.check_notices();
        assert!(matches!(drain_board(&h.broker, sub).as_slice(), [BrokerEvent::Notices(list)] if list.is_empty()));
        std::fs::write(h._dir.path().join("settings.json"), r#"{"notifyNews":true}"#).unwrap();
        // A fetch already in flight keeps this test offline and proves the cache arrives before it completes.
        h.broker.notice_check_active.store(true, Ordering::SeqCst);
        h.broker.check_notices();
        assert!(matches!(drain_board(&h.broker, sub).as_slice(), [BrokerEvent::Notices(list)] if list.len() == 1));
    }

    #[test]
    fn notices_broadcast_current_state_to_all_subscribers() {
        let mut h = Harness::new();
        h.broker.notices = Arc::new(crate::notices::tests::center(h._dir.path(), None, crate::notices::tests::KEY));
        let a = h.broker.subscribe(|| {});
        let b = h.broker.subscribe(|| {});
        for sub in [a, b] {
            assert!(drain_board(&h.broker, sub).is_empty(), "no banner yet: a new subscriber gets nothing");
        }
        assert!(h.broker.notices.commit(Ok(crate::notices::tests::VALID.into())));
        h.broker.misc_tx.send(MiscEvent::Notices).unwrap();
        for sub in [a, b] {
            assert!(matches!(drain_board(&h.broker, sub).as_slice(), [BrokerEvent::Notices(list)] if list.len() == 1));
        }
        let late = h.broker.subscribe(|| {});
        assert!(matches!(drain_board(&h.broker, late).as_slice(), [BrokerEvent::Notices(list)] if list.len() == 1));
        let (eval_tx, eval_rx) = async_channel::bounded::<()>(1);
        h.broker.notices().set_evaluator(eval_tx);
        std::fs::write(h._dir.path().join("settings.json"), r#"{"notifyNews":false}"#).unwrap();
        h.broker.check_notices();
        assert!(eval_rx.try_recv().is_ok());
        for sub in [a, b, late] {
            assert!(matches!(drain_board(&h.broker, sub).as_slice(), [BrokerEvent::Notices(list)] if list.is_empty()));
        }
        std::fs::write(h._dir.path().join("settings.json"), r#"{"notifyNews":true}"#).unwrap();
        h.broker.check_notices();
        assert!(eval_rx.try_recv().is_ok());
        for sub in [a, b, late] {
            assert!(matches!(drain_board(&h.broker, sub).as_slice(), [BrokerEvent::Notices(list)] if list.len() == 1));
        }
        h.broker.check_notices();
        assert!(drain_board(&h.broker, a).is_empty());
        h.broker.misc_tx.send(MiscEvent::Notices).unwrap(); // stale worker event
        h.broker.dismiss_notice("test");
        for sub in [a, b, late] {
            let events = drain_board(&h.broker, sub);
            assert!(!events.is_empty());
            assert!(events.iter().all(|event| matches!(event, BrokerEvent::Notices(list) if list.is_empty())));
        }
    }

    fn node_hex() -> String {
        ref_sync::node_id_from_key(&[7u8; 32])
    }

    fn encode_relay_ticket(node_hex: &str, relay_url: &str) -> String {
        let mut bytes: Vec<u8> = (0..64)
            .step_by(2)
            .map(|i| u8::from_str_radix(&node_hex[i..i + 2], 16).unwrap())
            .collect();
        bytes.push(1); // BTreeSet len = 1
        bytes.push(0); // TransportAddr::Relay variant = 0
        let mut len = relay_url.len();
        loop {
            let mut b = (len & 0x7f) as u8;
            len >>= 7;
            if len != 0 {
                b |= 0x80;
            }
            bytes.push(b);
            if len == 0 {
                break;
            }
        }
        bytes.extend_from_slice(relay_url.as_bytes());
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn user(name: &str) -> net::PeerUser {
        net::PeerUser {
            name: name.into(),
            email: format!("{name}@example.com"),
            color: "#2458d3".into(),
            picture: String::new(),
        }
    }

    #[derive(Default)]
    struct FakeState {
        boots: usize,
        node: String,
        relays: BTreeMap<String, Option<String>>,
        verified_relays: BTreeSet<String>,
        joined: BTreeSet<String>,
        keeper_addr: Option<String>,
        keeper_account: Option<String>,
        keeper_account_frames: Vec<Vec<u8>>,
        keeper_open: BTreeSet<String>,
        left: Vec<String>,
        cleared_relays: Vec<String>,
        keeper_closed: Vec<String>,
        board_errors: HashMap<String, String>,
        shutdowns: usize,
        stopped: bool,
        wake: Option<Box<dyn Fn() + Send + Sync>>,
    }

    struct FakeBackend {
        state: Arc<Mutex<FakeState>>,
    }

    impl SyncBackend for FakeBackend {
        fn node_id(&self) -> String {
            self.state.lock().unwrap().node.clone()
        }
        fn ticket(&self) -> String {
            self.state.lock().unwrap().node.clone()
        }
        fn ticket_for_board(&self, board: &str) -> String {
            let st = self.state.lock().unwrap();
            match st.relays.get(board).and_then(|r| r.as_deref()) {
                Some(url) if st.verified_relays.contains(url) => {
                    let embed = if url.eq_ignore_ascii_case("n0") {
                        "https://use1-1.relay.n0.iroh-canary.iroh.link./"
                    } else {
                        url
                    };
                    encode_relay_ticket(&st.node, embed)
                }
                _ => st.node.clone(),
            }
        }
        fn set_board_relay(&self, board: &str, relay: Option<&str>) -> Result<(), String> {
            let parsed = BoardRelay::parse(relay)?;
            let mut st = self.state.lock().unwrap();
            let stored = match parsed {
                BoardRelay::LanOnly => None,
                BoardRelay::N0 => Some("n0".into()),
                BoardRelay::Custom(url) => Some(url.to_string()),
            };
            st.relays.insert(board.to_owned(), stored);
            Ok(())
        }
        fn clear_board_relay(&self, board: &str) {
            let mut st = self.state.lock().unwrap();
            st.relays.remove(board);
            st.board_errors.remove(board);
            st.cleared_relays.push(board.to_owned());
        }
        fn take_board_error(&self, board: &str) -> Option<String> {
            self.state.lock().unwrap().board_errors.remove(board)
        }
        fn take_board_errors(&self) -> Vec<(String, String)> {
            self.state.lock().unwrap().board_errors.drain().collect()
        }
        fn is_stopped(&self) -> bool {
            self.state.lock().unwrap().stopped
        }
        fn set_wake(&self, wake: Box<dyn Fn() + Send + Sync>) {
            self.state.lock().unwrap().wake = Some(wake);
        }
        fn update_user(&self, _user: UserInfo) {}
        fn keeper_set(&self, addr: Option<String>) {
            self.state.lock().unwrap().keeper_addr = addr;
        }
        fn keeper_account(&self, addr: Option<String>) {
            self.state.lock().unwrap().keeper_account = addr;
        }
        fn keeper_account_send(&self, frame: Vec<u8>) {
            self.state.lock().unwrap().keeper_account_frames.push(frame);
        }
        fn apply_net_out(&self, _user: &UserInfo, out: net::Out) {
            let mut st = self.state.lock().unwrap();
            match out {
                net::Out::Join { board, .. } => {
                    st.joined.insert(board);
                }
                net::Out::KeepOpen { board, .. } => {
                    st.keeper_open.insert(board);
                }
                _ => {}
            }
        }
        fn leave(&self, board: &str) {
            let mut st = self.state.lock().unwrap();
            st.joined.remove(board);
            st.left.push(board.to_owned());
        }
        fn keeper_close(&self, board: &str) {
            let mut st = self.state.lock().unwrap();
            st.keeper_open.remove(board);
            st.keeper_closed.push(board.to_owned());
        }
        fn shutdown(&self) {
            let mut st = self.state.lock().unwrap();
            st.shutdowns += 1;
            st.stopped = true;
        }
    }

    struct PendingBoot {
        boot_gen: u64,
        user: UserInfo,
        boot_tx: mpsc::Sender<SyncBoot>,
        wake: Arc<dyn Fn() + Send + Sync>,
    }

    struct Harness {
        _dir: tempfile::TempDir,
        broker: Broker,
        state: Arc<Mutex<FakeState>>,
        pending_boots: Arc<Mutex<Vec<PendingBoot>>>,
        event_tx: Arc<Mutex<Option<mpsc::Sender<SyncEvent>>>>,
    }

    impl Harness {
        fn new() -> Self {
            Self::with_n0_timeout(N0_START_TIMEOUT)
        }

        fn with_n0_timeout(n0_timeout: Duration) -> Self {
            let dir = tempfile::tempdir().unwrap();
            // Never the keychain of the person who runs the tests.
            ref_auth::use_account_key_file(
                std::env::temp_dir().join(format!("miref-test-keys-{}.json", std::process::id())),
            );
            let state = Arc::new(Mutex::new(FakeState {
                node: node_hex(),
                ..Default::default()
            }));
            let pending_boots = Arc::new(Mutex::new(Vec::new()));
            let event_tx = Arc::new(Mutex::new(None));

            let st_boot = state.clone();
            let pending_clone = pending_boots.clone();
            let starter: BootStarter = Arc::new(move |boot_gen, user, boot_tx, wake| {
                st_boot.lock().unwrap().boots += 1;
                pending_clone.lock().unwrap().push(PendingBoot { boot_gen, user, boot_tx, wake });
            });
            let broker = Broker::with_starter_and_n0_timeout(dir.path(), starter, n0_timeout);
            Self { _dir: dir, broker, state, pending_boots, event_tx }
        }

        fn complete_boot(&self) {
            let boot = self.pending_boots.lock().unwrap().remove(0);
            let (tx, rx) = mpsc::channel();
            *self.event_tx.lock().unwrap() = Some(tx);
            let handle = Box::new(FakeBackend { state: self.state.clone() });
            let _ = boot.boot_tx.send(SyncBoot::Ready {
                boot_gen: boot.boot_gen,
                handle,
                rx,
                user: boot.user,
            });
            (boot.wake)();
        }

        fn verify_relay(&self, url: &str) {
            let parsed = BoardRelay::parse(Some(url)).unwrap();
            let key = match parsed {
                BoardRelay::N0 => "n0".to_owned(),
                BoardRelay::Custom(u) => u.to_string(),
                BoardRelay::LanOnly => return,
            };
            self.state.lock().unwrap().verified_relays.insert(key);
            if let Some(wake) = self.state.lock().unwrap().wake.as_ref() {
                wake();
            }
        }

        fn unverify_relay(&self, url: &str) {
            let parsed = BoardRelay::parse(Some(url)).unwrap();
            let key = match parsed {
                BoardRelay::N0 => "n0".to_owned(),
                BoardRelay::Custom(u) => u.to_string(),
                BoardRelay::LanOnly => return,
            };
            self.state.lock().unwrap().verified_relays.remove(&key);
        }

        fn fail_board_relay(&self, board: &str, message: &str) {
            self.state
                .lock()
                .unwrap()
                .board_errors
                .insert(board.to_owned(), message.to_owned());
            if let Some(wake) = self.state.lock().unwrap().wake.as_ref() {
                wake();
            }
        }

        fn emit(&self, ev: SyncEvent) {
            if let Some(tx) = self.event_tx.lock().unwrap().as_ref() {
                let _ = tx.send(ev);
            }
            if let Some(wake) = self.state.lock().unwrap().wake.as_ref() {
                wake();
            }
        }
    }

    /// Broker events for `sub` without the `hub` messages the shell adds.
    fn drain_board(broker: &Broker, sub: SubscriberId) -> Vec<BrokerEvent> {
        broker
            .drain(sub)
            .into_iter()
            .filter(|event| !matches!(event, BrokerEvent::Account(_)))
            .collect()
    }

    fn account_events(broker: &Broker, sub: SubscriberId) -> Vec<hub::In> {
        broker
            .drain(sub)
            .into_iter()
            .filter_map(|event| match event {
                BrokerEvent::Account(incoming) => Some(incoming),
                _ => None,
            })
            .collect()
    }

    fn last_role(events: &[hub::In]) -> Option<(bool, bool, Vec<String>)> {
        events.iter().rev().find_map(|event| match event {
            hub::In::Role { lead, others, open } => Some((*lead, *others, open.clone())),
            _ => None,
        })
    }

    fn saw_view(events: &[hub::In]) -> bool {
        events.iter().any(|event| matches!(event, hub::In::View(_)))
    }

    fn signed_in(sub: &str) -> auth::User {
        auth::User {
            sub: sub.into(),
            email: "alice@example.com".into(),
            name: "Alice".into(),
            picture: String::new(),
        }
    }

    #[test]
    fn the_lowest_live_tab_leads_and_hands_over_when_it_closes() {
        let h = Harness::new();
        let a = h.broker.subscribe(|| {});
        let b = h.broker.subscribe(|| {});
        let c = h.broker.subscribe(|| {});
        assert_eq!(last_role(&account_events(&h.broker, a)), Some((true, true, vec![])));
        assert_eq!(last_role(&account_events(&h.broker, b)), Some((false, true, vec![])));
        assert_eq!(last_role(&account_events(&h.broker, c)), Some((false, true, vec![])));

        // A click in another tab goes to the lead only.
        h.broker.run_account(b, hub::Out::Cmd(hub::Cmd::Refresh));
        assert!(matches!(
            account_events(&h.broker, a).last(),
            Some(hub::In::Cmd(hub::Cmd::Refresh))
        ));
        assert!(account_events(&h.broker, c).is_empty());

        // The lead's state goes to every other core and is kept for a core that joins later.
        h.broker.run_account(a, hub::Out::View(Box::new(hub::View::default())));
        assert!(saw_view(&account_events(&h.broker, b)));
        assert!(saw_view(&account_events(&h.broker, c)));
        let d = h.broker.subscribe(|| {});
        let joined = account_events(&h.broker, d);
        assert_eq!(last_role(&joined), Some((false, true, vec![])));
        assert!(saw_view(&joined), "a late joiner gets the lead's view");

        // The lead closes: the next core takes over and the old view is dropped with it.
        h.broker.unsubscribe(a);
        assert_eq!(last_role(&account_events(&h.broker, b)), Some((true, true, vec![])));
        let e = h.broker.subscribe(|| {});
        assert!(!saw_view(&account_events(&h.broker, e)), "the view went with the old lead");
        h.broker.run_account(b, hub::Out::View(Box::new(hub::View::default())));
        assert!(saw_view(&account_events(&h.broker, c)));
    }

    #[test]
    fn a_board_that_was_never_shared_counts_as_open_in_its_tab() {
        let h = Harness::new();
        let a = h.broker.subscribe(|| {});
        let b = h.broker.subscribe(|| {});
        h.broker.set_board(b, Some("local"));
        assert_eq!(last_role(&account_events(&h.broker, a)), Some((true, true, vec!["local".into()])));
        assert_eq!(last_role(&account_events(&h.broker, b)), Some((false, true, vec![])));
        h.broker.set_board(b, None);
        assert_eq!(last_role(&account_events(&h.broker, a)), Some((true, true, vec![])));
    }

    #[test]
    fn a_role_lists_the_boards_open_in_the_other_tabs() {
        let h = Harness::new();
        let a = h.broker.subscribe(|| {});
        let b = h.broker.subscribe(|| {});
        h.broker.run_net(a, net::Out::Start {
            board: "one".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.broker.run_net(b, net::Out::Start {
            board: "two".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.complete_boot();
        assert_eq!(
            last_role(&account_events(&h.broker, a)),
            Some((true, true, vec!["two".to_string()])),
            "the lead sees the other tab's board"
        );
        assert_eq!(
            last_role(&account_events(&h.broker, b)),
            Some((false, true, vec!["one".to_string()]))
        );
        h.broker.run_net(b, net::Out::Leave { board: "two".into() });
        assert_eq!(last_role(&account_events(&h.broker, a)), Some((true, true, vec![])));
    }

    #[test]
    fn account_frames_reach_only_the_lead() {
        let h = Harness::new();
        let a = h.broker.subscribe(|| {});
        let b = h.broker.subscribe(|| {});
        h.broker.run_net(a, net::Out::Start {
            board: "one".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.complete_boot();
        account_events(&h.broker, a);
        account_events(&h.broker, b);

        h.emit(SyncEvent::KeeperAccountUp);
        h.emit(SyncEvent::KeeperAccountFrame { bytes: vec![1, 2, 3] });
        let lead = drain_board(&h.broker, a);
        assert!(lead.iter().any(|e| matches!(e, BrokerEvent::Net(net::In::KeeperAccountUp))));
        assert!(lead.iter().any(|e| matches!(
            e,
            BrokerEvent::Net(net::In::KeeperAccountFrame { bytes }) if bytes == &vec![1, 2, 3]
        )));
        let others = drain_board(&h.broker, b);
        assert!(!others.iter().any(|e| matches!(
            e,
            BrokerEvent::Net(net::In::KeeperAccountUp | net::In::KeeperAccountFrame { .. })
        )));
    }

    #[test]
    fn keep_account_alone_starts_the_transport_and_keeps_it() {
        let h = Harness::new();
        let a = h.broker.subscribe(|| {});
        h.broker.set_signed_in_for_test(Some(signed_in("sub-1")));
        let keeper = "https://keeper.example:8443/".to_string();

        h.broker.run_net(a, net::Out::KeepAccount { addr: Some(keeper.clone()) });
        assert_eq!(h.pending_boots.lock().unwrap().len(), 1, "no board started the transport");
        h.complete_boot();
        drain_board(&h.broker, a);
        assert_eq!(h.state.lock().unwrap().keeper_account.as_deref(), Some(keeper.as_str()));

        h.broker.run_net(a, net::Out::KeepAccountSend { frame: vec![7, 8] });
        assert_eq!(h.state.lock().unwrap().keeper_account_frames, vec![vec![7u8, 8]]);

        // The last board leaves; the account connection stays.
        h.broker.run_net(a, net::Out::Start {
            board: "one".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.broker.run_net(a, net::Out::Leave { board: "one".into() });
        assert_eq!(h.state.lock().unwrap().keeper_account.as_deref(), Some(keeper.as_str()));
        assert!(!h.state.lock().unwrap().stopped);

        // Signing out lets it stop.
        h.broker.run_net(a, net::Out::KeepAccount { addr: None });
        assert_eq!(h.state.lock().unwrap().keeper_account, None);
    }

    #[test]
    fn account_key_ops_answer_the_asking_core_only() {
        let h = Harness::new();
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        let wake_tx = Arc::new(Mutex::new(wake_tx));
        let wake = wake_tx.clone();
        let a = h.broker.subscribe(move || {
            let _ = wake.lock().unwrap().send(());
        });
        let b = h.broker.subscribe(|| {});
        h.broker.set_signed_in_for_test(Some(signed_in("sub-1")));
        while wake_rx.try_recv().is_ok() {}
        drain_board(&h.broker, a);
        drain_board(&h.broker, b);

        let answer = |events: Vec<BrokerEvent>| {
            events.into_iter().find_map(|event| match event {
                BrokerEvent::Auth(auth::In::AccountKey { sub, key, key_gen, problem }) => {
                    Some((sub, key, key_gen, problem))
                }
                _ => None,
            })
        };
        h.broker.run_auth(a, auth::Out::AccountKey { op: auth::KeyOp::Create });
        wake_rx.recv_timeout(Duration::from_secs(10)).expect("account key answer");
        let (sub, key, key_gen, problem) = answer(drain_board(&h.broker, a)).expect("answer to the asker");
        assert_eq!((sub.as_str(), key_gen), ("sub-1", 1));
        assert!(key.is_some() && problem.is_none());
        assert!(answer(drain_board(&h.broker, b)).is_none(), "not to another core");

        h.broker.run_auth(a, auth::Out::AccountKey { op: auth::KeyOp::Load });
        wake_rx.recv_timeout(Duration::from_secs(10)).expect("account key answer");
        assert_eq!(answer(drain_board(&h.broker, a)).expect("load").1, key);

        // No session: a problem, never a key.
        h.broker.set_signed_in_for_test(None);
        h.broker.run_auth(a, auth::Out::AccountKey { op: auth::KeyOp::Load });
        wake_rx.recv_timeout(Duration::from_secs(10)).expect("account key answer");
        let (sub, key, _, problem) = answer(drain_board(&h.broker, a)).expect("answer");
        assert!(sub.is_empty() && key.is_none() && problem.is_some());
    }

    #[test]
    fn simultaneous_board_starts_share_one_boot_and_isolate_lan_and_internet_tickets() {
        let h = Harness::new();
        let wake_a = Arc::new(AtomicUsize::new(0));
        let wake_b = Arc::new(AtomicUsize::new(0));
        let wa = wake_a.clone();
        let wb = wake_b.clone();
        let sub_a = h.broker.subscribe(move || { wa.fetch_add(1, Ordering::Relaxed); });
        let sub_b = h.broker.subscribe(move || { wb.fetch_add(1, Ordering::Relaxed); });
        drain_board(&h.broker, sub_a);
        drain_board(&h.broker, sub_b);

        // Tab A (LAN-only) and Tab B (custom internet relay) both start while the endpoint is Idle/Starting.
        let custom = "https://relay.miref.e18.us:8443/";
        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.broker.run_net(sub_a, net::Out::Join {
            board: "board-a".into(),
            version: vec![1],
            peers: vec![],
        });
        h.broker.run_net(sub_b, net::Out::Start {
            board: "board-b".into(),
            user: user("alice"),
            relay_url: Some(custom.into()),
        });
        h.broker.run_net(sub_b, net::Out::Join {
            board: "board-b".into(),
            version: vec![2],
            peers: vec![],
        });

        // Only ONE sync boot is started for both tabs.
        assert_eq!(h.state.lock().unwrap().boots, 1);

        // Endpoint finishes booting: Tab A (LAN-only) gets its relay-free ticket at once;
        // Tab B waits for off-side preflight of its custom relay.
        h.complete_boot();
        let ev_a = drain_board(&h.broker, sub_a);
        let ev_b_before = drain_board(&h.broker, sub_b);
        assert!(ev_b_before.is_empty(), "internet tab waits until its relay is verified: {ev_b_before:?}");
        let ticket_a = ev_a.iter().find_map(|e| match e {
            BrokerEvent::Net(net::In::Started { board, ticket, .. }) if board == "board-a" => Some(ticket.clone()),
            _ => None,
        }).expect("Tab A Started");
        assert_eq!(ref_sync::ticket_relay_url(&ticket_a), None, "LAN-only ticket must have no relay");

        // Custom relay passes preflight -> Tab B gets its relayed ticket; Tab A never gets a relayed ticket.
        h.verify_relay(custom);
        let ev_b = drain_board(&h.broker, sub_b);
        let ev_a_after = drain_board(&h.broker, sub_a);
        assert!(ev_a_after.is_empty(), "Tab A must not receive Tab B's relay ticket: {ev_a_after:?}");
        let ticket_b = ev_b.iter().find_map(|e| match e {
            BrokerEvent::Net(net::In::Started { board, ticket, .. }) if board == "board-b" => Some(ticket.clone()),
            _ => None,
        }).expect("Tab B Started");
        assert_eq!(ref_sync::ticket_relay_url(&ticket_b).as_deref(), Some(custom));

        // Board-scoped peer events route strictly to each board's owning subscriber.
        h.emit(SyncEvent::PeerUp {
            board: "board-a".into(),
            node: "peer-1".into(),
            user: UserInfo { user_id: "p1".into(), name: "P1".into(), color: [1, 2, 3] },
        });
        h.emit(SyncEvent::PeerUp {
            board: "board-b".into(),
            node: "peer-2".into(),
            user: UserInfo { user_id: "p2".into(), name: "P2".into(), color: [4, 5, 6] },
        });
        let a_peers = drain_board(&h.broker, sub_a);
        let b_peers = drain_board(&h.broker, sub_b);
        assert!(matches!(a_peers.as_slice(), [BrokerEvent::Net(net::In::PeerUp { board, node, .. })] if board == "board-a" && node == "peer-1"));
        assert!(matches!(b_peers.as_slice(), [BrokerEvent::Net(net::In::PeerUp { board, node, .. })] if board == "board-b" && node == "peer-2"));
    }

    #[test]
    fn bad_custom_relay_on_tab_b_leaves_tab_a_peers_and_keeper_live() {
        let h = Harness::new();
        let sub_a = h.broker.subscribe(|| {});
        let sub_b = h.broker.subscribe(|| {});
        drain_board(&h.broker, sub_a);
        drain_board(&h.broker, sub_b);

        // Tab A joins LAN-only with a live peer and an open Keeper board.
        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.broker.run_net(sub_a, net::Out::Keeper { addr: Some("node@https://relay.miref.e18.us:8443".into()) });
        h.broker.run_net(sub_a, net::Out::Join { board: "board-a".into(), version: vec![1], peers: vec![] });
        h.broker.run_net(sub_a, net::Out::KeepOpen { board: "board-a".into(), keep: [9; 16], proof: None, after: 0 });
        h.complete_boot();
        let _ = drain_board(&h.broker, sub_a);

        // Tab B requests a custom relay whose off-side preflight fails.
        h.broker.run_net(sub_b, net::Out::Start {
            board: "board-b".into(),
            user: user("alice"),
            relay_url: Some("https://dead.relay.invalid/".into()),
        });
        h.broker.run_net(sub_b, net::Out::Join { board: "board-b".into(), version: vec![], peers: vec![] });
        h.fail_board_relay("board-b", "Could not connect to relay https://dead.relay.invalid/");

        let ev_b = drain_board(&h.broker, sub_b);
        assert!(matches!(
            ev_b.as_slice(),
            [BrokerEvent::Net(net::In::BoardError { board, message })]
                if board == "board-b" && message.contains("dead.relay.invalid")
        ), "{ev_b:?}");

        // The shared endpoint was NOT shut down; board-b was left & cleared, while board-a stayed joined and kept.
        {
            let st = h.state.lock().unwrap();
            assert_eq!(st.shutdowns, 0);
            assert!(st.joined.contains("board-a"));
            assert!(!st.joined.contains("board-b"));
            assert!(st.keeper_open.contains("board-a"));
            assert!(st.cleared_relays.contains(&"board-b".to_owned()));
        }

        // Subsequent peer and Keeper events still flow cleanly to Tab A.
        h.emit(SyncEvent::DocUpdate { board: "board-a".into(), node: "peer-1".into(), bytes: vec![7] });
        h.emit(SyncEvent::KeeperFrame { board: "board-a".into(), bytes: vec![8] });
        let ev_a = drain_board(&h.broker, sub_a);
        assert_eq!(ev_a.len(), 2, "Tab A keeps receiving peer + Keeper traffic: {ev_a:?}");
        assert!(matches!(ev_a[0], BrokerEvent::Net(net::In::DocUpdate { ref board, .. }) if board == "board-a"));
        assert!(matches!(ev_a[1], BrokerEvent::Net(net::In::KeeperFrame { ref board, .. }) if board == "board-a"));

        // A syntactically bad custom relay URL on Tab B surfaces BoardError immediately and drops
        // the trailing Join in the same batch without ever re-joining board-b as LAN-only or hurting Tab A.
        h.broker.run_net(sub_b, net::Out::Start {
            board: "board-b".into(),
            user: user("alice"),
            relay_url: Some("not a valid url".into()),
        });
        h.broker.run_net(sub_b, net::Out::Join { board: "board-b".into(), version: vec![], peers: vec![] });
        let invalid_b = drain_board(&h.broker, sub_b);
        assert!(matches!(
            invalid_b.as_slice(),
            [BrokerEvent::Net(net::In::BoardError { board, .. })] if board == "board-b"
        ), "{invalid_b:?}");
        assert!(!h.state.lock().unwrap().joined.contains("board-b"), "failed Start must drop trailing Join");
        assert!(h.state.lock().unwrap().joined.contains("board-a"));
        assert_eq!(h.state.lock().unwrap().shutdowns, 0);
    }

    #[test]
    fn closing_tab_a_leaves_only_a_while_tab_b_stays_joined() {
        let h = Harness::new();
        let sub_a = h.broker.subscribe(|| {});
        let sub_b = h.broker.subscribe(|| {});

        h.broker.run_net(sub_a, net::Out::Start { board: "board-a".into(), user: user("a"), relay_url: None });
        h.broker.run_net(sub_a, net::Out::Join { board: "board-a".into(), version: vec![], peers: vec![] });
        h.broker.run_net(sub_a, net::Out::KeepOpen { board: "board-a".into(), keep: [1; 16], proof: None, after: 0 });
        h.broker.run_net(sub_b, net::Out::Start { board: "board-b".into(), user: user("a"), relay_url: None });
        h.broker.run_net(sub_b, net::Out::Join { board: "board-b".into(), version: vec![], peers: vec![] });
        h.broker.run_net(sub_b, net::Out::KeepOpen { board: "board-b".into(), keep: [2; 16], proof: None, after: 0 });
        h.complete_boot();
        let _ = drain_board(&h.broker, sub_a);
        let _ = drain_board(&h.broker, sub_b);

        // Close Tab A: unsubscribe + shutdown_if_idle must leave ONLY board-a and its Keeper membership.
        h.broker.unsubscribe(sub_a);
        h.broker.shutdown_if_idle();
        {
            let st = h.state.lock().unwrap();
            assert_eq!(st.shutdowns, 0, "shared endpoint must stay live while Tab B is open");
            assert!(!st.joined.contains("board-a"));
            assert!(!st.keeper_open.contains("board-a"));
            assert!(st.joined.contains("board-b"));
            assert!(st.keeper_open.contains("board-b"));
            assert!(st.cleared_relays.contains(&"board-a".to_owned()));
        }

        // Events for board-a are dropped; events for board-b still reach Tab B.
        h.emit(SyncEvent::DocUpdate { board: "board-a".into(), node: "p1".into(), bytes: vec![1] });
        h.emit(SyncEvent::DocUpdate { board: "board-b".into(), node: "p2".into(), bytes: vec![2] });
        let ev_b = drain_board(&h.broker, sub_b);
        assert!(matches!(
            ev_b.as_slice(),
            [BrokerEvent::Net(net::In::DocUpdate { board, node, .. })] if board == "board-b" && node == "p2"
        ), "{ev_b:?}");

        // Closing the final tab shuts down the shared endpoint once.
        h.broker.unsubscribe(sub_b);
        h.broker.shutdown_if_idle();
        assert_eq!(h.state.lock().unwrap().shutdowns, 1);
    }

    #[test]
    fn capture_region_hides_and_restores_all_visible_windows_and_blocks_overlap() {
        let h = Harness::new();
        let hidden_log = std::cell::RefCell::new(Vec::new());
        // Window 1 invokes capture; Window 2 is visible; Window 3 is fullscreen (hide returns false).
        let hidden = h
            .broker
            .hide_windows_for_capture(
                1u64,
                [1u64, 2u64, 3u64],
                |&w| {
                    hidden_log.borrow_mut().push(w);
                    true
                },
                |&w| {
                    hidden_log.borrow_mut().push(w);
                    w != 3
                },
            )
            .expect("capture starts");
        assert_eq!(*hidden_log.borrow(), vec![1, 2, 3]);
        assert!(hidden.any_hidden());
        assert_eq!(hidden.others_hidden, vec![2]);

        // A second concurrent capture attempt from another window is rejected while active.
        assert!(h.broker.hide_windows_for_capture(2u64, [1u64, 2u64], |_| true, |_| true).is_none());

        // Restore brings other windows back first and the invoking window last so it regains focus.
        let restored_log = std::cell::RefCell::new(Vec::new());
        h.broker.restore_windows_after_capture(
            hidden,
            |&w| restored_log.borrow_mut().push(w),
            |&w| restored_log.borrow_mut().push(w),
        );
        assert_eq!(*restored_log.borrow(), vec![2, 1]);

        // Subsequent capture can start again once the previous one finished.
        let next = h
            .broker
            .hide_windows_for_capture(2u64, [1u64, 2u64], |_| true, |_| true)
            .expect("capture allowed again");
        h.broker.restore_windows_after_capture(next, |_| {}, |_| {});
    }

    #[test]
    fn same_relay_start_retry_clears_last_ticket_and_redelivers_started() {
        let h = Harness::new();
        let sub_a = h.broker.subscribe(|| {});
        drain_board(&h.broker, sub_a);
        let custom = "https://relay.miref.e18.us:8443/";

        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: Some(custom.into()),
        });
        h.complete_boot();
        h.verify_relay(custom);
        let first = drain_board(&h.broker, sub_a);
        assert!(matches!(
            first.as_slice(),
            [BrokerEvent::Net(net::In::Started { board, .. })] if board == "board-a"
        ), "{first:?}");

        // Simulate retry_connect with the SAME relay while ticket_ready is temporarily false.
        h.unverify_relay(custom);
        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: Some(custom.into()),
        });
        assert!(drain_board(&h.broker, sub_a).is_empty());

        // Once the relay registers again with the exact same ticket hex, Started MUST be re-delivered.
        h.verify_relay(custom);
        let second = drain_board(&h.broker, sub_a);
        assert!(matches!(
            second.as_slice(),
            [BrokerEvent::Net(net::In::Started { board, ticket, .. })]
                if board == "board-a" && ref_sync::ticket_relay_url(ticket).as_deref() == Some(custom)
        ), "same-relay retry must redeliver Started: {second:?}");
    }

    #[test]
    fn leave_then_rehost_and_kept_board_relay_restart_reopens_keeper() {
        let h = Harness::new();
        let sub_a = h.broker.subscribe(|| {});
        let custom = "https://relay.miref.e18.us:8443/";

        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: Some(custom.into()),
        });
        h.broker.run_net(sub_a, net::Out::Join { board: "board-a".into(), version: vec![], peers: vec![] });
        h.broker.run_net(sub_a, net::Out::KeepOpen { board: "board-a".into(), keep: [5; 16], proof: None, after: 0 });
        h.complete_boot();
        h.verify_relay(custom);
        let _ = drain_board(&h.broker, sub_a);
        assert!(h.state.lock().unwrap().keeper_open.contains("board-a"));

        // Relay change on a live kept board while SyncHandle stays Running: Broker must close the
        // board at the keeper before the trailing KeepOpen so KeeperClient::open takes the fresh branch.
        let custom2 = "https://relay2.miref.e18.us:8443/";
        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: Some(custom2.into()),
        });
        assert_eq!(h.state.lock().unwrap().keeper_closed, vec!["board-a".to_owned()]);
        assert!(!h.state.lock().unwrap().keeper_open.contains("board-a"));
        h.broker.run_net(sub_a, net::Out::KeepOpen { board: "board-a".into(), keep: [5; 16], proof: None, after: 0 });
        assert!(h.state.lock().unwrap().keeper_open.contains("board-a"));

        // Leave clears the board relay; re-hosting with Out::Start restores the internet relay policy.
        h.broker.run_net(sub_a, net::Out::KeepClose { board: "board-a".into() });
        h.broker.run_net(sub_a, net::Out::Leave { board: "board-a".into() });
        assert!(!h.state.lock().unwrap().relays.contains_key("board-a"));
        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: Some(custom.into()),
        });
        h.broker.run_net(sub_a, net::Out::Join { board: "board-a".into(), version: vec![], peers: vec![] });
        let rehost_ev = drain_board(&h.broker, sub_a);
        assert!(matches!(
            rehost_ev.as_slice(),
            [BrokerEvent::Net(net::In::Started { board, ticket, .. })]
                if board == "board-a" && ref_sync::ticket_relay_url(ticket).as_deref() == Some(custom)
        ), "{rehost_ev:?}");
    }

    #[test]
    fn stopped_handle_drains_unread_events_and_notifies_siblings_before_reboot() {
        let h = Harness::new();
        let wake_a = Arc::new(AtomicUsize::new(0));
        let wa = wake_a.clone();
        let sub_a = h.broker.subscribe(move || { wa.fetch_add(1, Ordering::Relaxed); });
        let sub_b = h.broker.subscribe(|| {});

        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.broker.run_net(sub_a, net::Out::Join { board: "board-a".into(), version: vec![], peers: vec![] });
        h.complete_boot();
        let _ = drain_board(&h.broker, sub_a);

        // Shared SyncHandle pushes a final DocUpdate + Error and stops BEFORE any drain() runs.
        h.emit(SyncEvent::DocUpdate { board: "board-a".into(), node: "p1".into(), bytes: vec![42] });
        h.emit(SyncEvent::Error("endpoint died".into()));
        h.state.lock().unwrap().stopped = true;
        let wakes_before = wake_a.load(Ordering::Relaxed);

        // Tab B immediately starts a board: Broker must drain unread events and notify Tab A
        // before resetting to Idle and booting a fresh handle.
        h.broker.run_net(sub_b, net::Out::Start {
            board: "board-b".into(),
            user: user("bob"),
            relay_url: None,
        });
        assert_eq!(h.state.lock().unwrap().boots, 2, "Tab B should trigger a fresh boot");
        assert!(wake_a.load(Ordering::Relaxed) > wakes_before, "Tab A must be woken");

        let ev_a = drain_board(&h.broker, sub_a);
        assert!(
            ev_a.iter().any(|e| matches!(e, BrokerEvent::Net(net::In::DocUpdate { board, bytes, .. }) if board == "board-a" && bytes == &[42])),
            "unread DocUpdate must not be dropped: {ev_a:?}"
        );
        assert!(
            ev_a.iter().any(|e| matches!(e, BrokerEvent::Net(net::In::Error(m)) if m == "endpoint died")),
            "sibling Tab A must receive transport Error: {ev_a:?}"
        );
    }

    #[test]
    fn n0_relay_board_times_out_to_board_error_without_affecting_lan_tab() {
        let h = Harness::with_n0_timeout(Duration::ZERO);
        let sub_a = h.broker.subscribe(|| {});
        let sub_b = h.broker.subscribe(|| {});
        drain_board(&h.broker, sub_a);
        drain_board(&h.broker, sub_b);

        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.broker.run_net(sub_a, net::Out::Join { board: "board-a".into(), version: vec![], peers: vec![] });
        h.complete_boot();
        let _ = drain_board(&h.broker, sub_a);

        // Tab B starts an explicit "n0" board while offline (ticket never gets a relay URL).
        h.broker.run_net(sub_b, net::Out::Start {
            board: "board-b".into(),
            user: user("alice"),
            relay_url: Some("n0".into()),
        });
        h.broker.run_net(sub_b, net::Out::Join { board: "board-b".into(), version: vec![], peers: vec![] });

        let ev_b = drain_board(&h.broker, sub_b);
        assert!(matches!(
            ev_b.as_slice(),
            [BrokerEvent::Net(net::In::BoardError { board, message })]
                if board == "board-b" && message == "Can't connect"
        ), "n0 offline board must time out to BoardError: {ev_b:?}");

        let st = h.state.lock().unwrap();
        assert!(!st.joined.contains("board-b"));
        assert!(st.cleared_relays.contains(&"board-b".to_owned()));
        assert!(st.joined.contains("board-a"), "LAN-only Tab A must remain joined");
        assert_eq!(st.shutdowns, 0);
    }

    #[test]
    fn non_owner_start_and_join_cannot_hijack_or_teardown_live_board() {
        let h = Harness::new();
        let sub_a = h.broker.subscribe(|| {});
        let sub_b = h.broker.subscribe(|| {});
        drain_board(&h.broker, sub_a);
        drain_board(&h.broker, sub_b);

        h.broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: None,
        });
        h.broker.run_net(sub_a, net::Out::Join { board: "board-a".into(), version: vec![], peers: vec![] });
        h.complete_boot();
        let _ = drain_board(&h.broker, sub_a);

        // Another live subscriber attempts invalid-URL Start, valid Start, and Join for board-a.
        h.broker.run_net(sub_b, net::Out::Start {
            board: "board-a".into(),
            user: user("bob"),
            relay_url: Some("not a valid url".into()),
        });
        h.broker.run_net(sub_b, net::Out::Start {
            board: "board-a".into(),
            user: user("bob"),
            relay_url: Some("https://relay.miref.e18.us:8443/".into()),
        });
        h.broker.run_net(sub_b, net::Out::Join { board: "board-a".into(), version: vec![], peers: vec![] });

        // Tab A's board must NOT be left, cleared, or reassigned to Tab B.
        {
            let st = h.state.lock().unwrap();
            assert!(st.joined.contains("board-a"));
            assert!(st.left.is_empty());
            assert!(st.cleared_relays.is_empty());
            assert_eq!(st.relays.get("board-a"), Some(&None));
        }
        h.emit(SyncEvent::DocUpdate { board: "board-a".into(), node: "p1".into(), bytes: vec![9] });
        let ev_a = drain_board(&h.broker, sub_a);
        let ev_b = drain_board(&h.broker, sub_b);
        assert!(matches!(ev_a.as_slice(), [BrokerEvent::Net(net::In::DocUpdate { board, .. })] if board == "board-a"));
        assert!(ev_b.is_empty(), "non-owner must not receive board-a events: {ev_b:?}");
    }

    #[test]
    #[ignore = "needs real network sockets (run outside the sandbox)"]
    fn native_backend_bad_custom_relay_isolates_board_error_while_lan_tab_stays_live() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(RwLock::new(dir.path().to_path_buf()));
        let broker = Broker::new(dir.path(), lib);

        let notify = Arc::new((Mutex::new(0usize), std::sync::Condvar::new()));
        let n1 = notify.clone();
        let sub_a = broker.subscribe(move || {
            let (lock, cv) = &*n1;
            *lock.lock().unwrap() += 1;
            cv.notify_all();
        });
        let n2 = notify.clone();
        let sub_b = broker.subscribe(move || {
            let (lock, cv) = &*n2;
            *lock.lock().unwrap() += 1;
            cv.notify_all();
        });

        let wait_event = |sub: SubscriberId, pred: &dyn Fn(&BrokerEvent) -> bool| -> Result<BrokerEvent, Vec<BrokerEvent>> {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut seen = Vec::new();
            loop {
                let seq = *notify.0.lock().unwrap();
                for ev in broker.drain(sub) {
                    if pred(&ev) {
                        return Ok(ev);
                    }
                    let is_err = matches!(ev, BrokerEvent::Net(net::In::Error(_)));
                    seen.push(ev);
                    if is_err {
                        return Err(seen);
                    }
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Err(seen);
                }
                let guard = notify.0.lock().unwrap();
                if *guard == seq {
                    let _ = notify.1.wait_timeout(guard, rem).unwrap();
                }
            }
        };

        // Tab A starts a LAN-only board on the real NativeBackend(SyncHandle).
        broker.run_net(sub_a, net::Out::Start {
            board: "board-a".into(),
            user: user("alice"),
            relay_url: None,
        });
        broker.run_net(sub_a, net::Out::Join { board: "board-a".into(), version: vec![], peers: vec![] });

        let started_a = wait_event(sub_a, &|ev| matches!(ev, BrokerEvent::Net(net::In::Started { board, .. }) if board == "board-a"));
        let ticket_a = match started_a {
            Ok(BrokerEvent::Net(net::In::Started { ticket, .. })) => ticket,
            other => panic!("expected LAN-only Started for board-a, got {other:?}"),
        };
        assert_eq!(ref_sync::ticket_relay_url(&ticket_a), None, "Minimal boot LAN ticket must strip relays");

        // Tab B requests an unreachable custom relay on a closed loopback port.
        broker.run_net(sub_b, net::Out::Start {
            board: "board-b".into(),
            user: user("alice"),
            relay_url: Some("https://127.0.0.1:1/".into()),
        });
        broker.run_net(sub_b, net::Out::Join { board: "board-b".into(), version: vec![], peers: vec![] });

        let err_b = wait_event(sub_b, &|ev| matches!(ev, BrokerEvent::Net(net::In::BoardError { board, .. }) if board == "board-b"));
        assert!(err_b.is_ok(), "expected BoardError for unreachable custom relay on board-b, got {err_b:?}");

        // Tab A must NOT receive any global Error and the shared SyncHandle must stay alive.
        let ev_a_after = broker.drain(sub_a);
        assert!(
            !ev_a_after.iter().any(|e| matches!(e, BrokerEvent::Net(net::In::Error(_) | net::In::BoardError { .. }))),
            "Tab A must stay live without errors: {ev_a_after:?}"
        );
        broker.shutdown();
    }

    #[test]
    fn restart_flag_clears_on_failure_and_unsubscribe_reroutes_or_clears_handoff() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(RwLock::new(dir.path().to_path_buf()));
        let broker = Broker::new(dir.path(), lib);
        let sub_a = broker.subscribe(|| {});
        let sub_b = broker.subscribe(|| {});

        assert!(broker.begin_update_restart(settings::UpdateStatus::Restarting {
            version: "1.0.1".into(),
            notes: String::new(),
        }));
        assert!(broker.is_restarting());
        broker.fail_update_restart("copy failed".into());
        assert!(!broker.is_restarting());

        // Reroute queued QuitForUpdate(Handoff) when the target subscriber closes first.
        assert!(broker.begin_update_restart(settings::UpdateStatus::Restarting {
            version: "1.0.1".into(),
            notes: String::new(),
        }));
        {
            let mut inner = broker.inner.lock().unwrap();
            inner.subscribers.get_mut(&sub_a).unwrap().queue.push_back(
                BrokerEvent::QuitForUpdate(crate::updater::Handoff::for_test()),
            );
        }
        broker.unsubscribe(sub_a);
        assert!(broker.is_restarting(), "rerouted handoff keeps restart active");
        let events_b = broker.drain(sub_b);
        assert!(events_b.iter().any(|e| matches!(e, BrokerEvent::QuitForUpdate(_))));

        // Unsubscribing the last subscriber with a queued handoff clears the flag.
        {
            let mut inner = broker.inner.lock().unwrap();
            inner.subscribers.get_mut(&sub_b).unwrap().queue.push_back(
                BrokerEvent::QuitForUpdate(crate::updater::Handoff::for_test()),
            );
        }
        broker.unsubscribe(sub_b);
        assert!(!broker.is_restarting(), "dropping last handoff must clear restart flag");

        broker.shutdown();
    }
}
