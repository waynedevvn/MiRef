//! Pure ordered window/tab registry for desktop boards.
//!
//! The registry is the single source of truth for:
//! - the ordered windows of the process and their focus order,
//! - the ordered tab slots of each window: a live board session, a lazily restored board that has
//!   not been hydrated yet, Home, an open in flight, or a failed open,
//! - the one-tab-per-board rule across every window,
//! - in-flight open reservations, keyed by a resolved board or by an unresolved source, and
//! - tab attach / rollback / close transitions.
//!
//! It is deliberately free of GPUI, `Core`, renderer and filesystem types. A live tab carries the
//! caller's session handle (`H`), so the window host keeps the strong session entity while this
//! module only decides ordering and ownership. Every transition is therefore a pure function of
//! registry state that can be unit-tested without a window, a clock or a board.
//!
//! IDs are allocated monotonically for the life of the process and are never reused, so a stale
//! callback carrying an old `TabId` or `WindowId` can never address a newer tab or window.
//!
//! Wave 1 scaffold: the window host and durable session land in later waves; drop the `dead_code`
//! allowance once every transition has its production caller.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::PathBuf;

pub mod config;
pub mod drag;
pub mod library;
pub mod restore;
pub mod tab_move;

/// Process-local native-window identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(u64);

impl WindowId {
    /// Numeric identity, unique for the life of the process.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Process-local tab identity. It survives moving the tab between windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(u64);

impl TabId {
    /// Numeric identity, unique for the life of the process.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Per-instance board session identity, used for `.lock` ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    /// Numeric identity, unique for the life of the process.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Identity of one in-flight open reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReservationId(u64);

impl ReservationId {
    /// Numeric identity, unique for the life of the process.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Canonical board identity: the library root the board lives under plus its `valid_id`.
///
/// The root is part of the key because the same board id in two different libraries (for example
/// after moving the library root) is two different boards and must not share a live writer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BoardKey {
    /// Canonical library root.
    pub root: PathBuf,
    /// `valid_id` board identifier.
    pub board: String,
}

impl BoardKey {
    /// Build a board key. The caller already canonicalized `root` and validated `board`.
    pub fn new(root: impl Into<PathBuf>, board: impl Into<String>) -> Self {
        Self { root: root.into(), board: board.into() }
    }
}

/// Identity held while an open is being resolved.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OpenKey {
    /// The open already resolved to a canonical board.
    Board(BoardKey),
    /// A file, link or import identity that has not become a local board id yet. The host decides
    /// what canonical string identifies the source (an absolute path, a parsed link identity, ...).
    Source(String),
}

/// What one tab shows.
///
/// A live tab owns the caller's strong session handle. Lazy, Home, opening and failed tabs have no
/// `Core` yet, which is what lets a restored window show its tabs before any board is loaded.
#[derive(Debug)]
pub enum TabSlot<H> {
    /// A settled board with a live session (one initialized `Core`) behind it.
    Live {
        board: BoardKey,
        /// Per-instance identity passed to the board's `.lock` owner.
        session: SessionId,
        /// Strong session handle owned by the caller (for example a GPUI entity).
        handle: H,
    },
    /// A board restored from the clean-quit manifest whose session is created on first activation.
    Lazy {
        board: BoardKey,
        /// Cached `board.json` summary title shown until the session exists.
        title: Option<String>,
    },
    /// The Home/library view. An open may reuse an empty Home tab.
    Home,
    /// An open in flight; it owns the reservation for `key` until it settles or closes.
    Opening { key: OpenKey, title: Option<String> },
    /// An open or hydration that failed. The tab stays visible to report the error.
    Failed { board: Option<BoardKey>, title: Option<String>, message: String },
}

impl<H> TabSlot<H> {
    /// The board this tab owns (live, lazily restored or reserved by an in-flight open). Failed and
    /// Home tabs never own a board.
    pub fn board(&self) -> Option<&BoardKey> {
        match self {
            TabSlot::Live { board, .. } | TabSlot::Lazy { board, .. } => Some(board),
            TabSlot::Opening { key: OpenKey::Board(board), .. } => Some(board),
            _ => None,
        }
    }

    /// The live session identity, if this tab is settled.
    pub fn session(&self) -> Option<SessionId> {
        match self {
            TabSlot::Live { session, .. } => Some(*session),
            _ => None,
        }
    }

    /// The caller's strong session handle, if this tab is settled.
    pub fn handle(&self) -> Option<&H> {
        match self {
            TabSlot::Live { handle, .. } => Some(handle),
            _ => None,
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self, TabSlot::Live { .. })
    }

    pub fn is_lazy(&self) -> bool {
        matches!(self, TabSlot::Lazy { .. })
    }

    pub fn is_home(&self) -> bool {
        matches!(self, TabSlot::Home)
    }

    pub fn is_opening(&self) -> bool {
        matches!(self, TabSlot::Opening { .. })
    }

    /// The reservation key of an opening tab.
    pub fn opening_key(&self) -> Option<&OpenKey> {
        match self {
            TabSlot::Opening { key, .. } => Some(key),
            _ => None,
        }
    }

    /// Cached title for tabs that can exist before their session does.
    pub fn title(&self) -> Option<&str> {
        match self {
            TabSlot::Lazy { title, .. } | TabSlot::Opening { title, .. } | TabSlot::Failed { title, .. } => {
                title.as_deref()
            }
            TabSlot::Live { .. } | TabSlot::Home => None,
        }
    }
}

/// One tab of one window.
#[derive(Debug)]
pub struct Tab<H> {
    id: TabId,
    slot: TabSlot<H>,
}

impl<H> Tab<H> {
    pub fn id(&self) -> TabId {
        self.id
    }

    pub fn slot(&self) -> &TabSlot<H> {
        &self.slot
    }

    /// The board this tab owns, if it is live or restored-but-lazy.
    pub fn board(&self) -> Option<&BoardKey> {
        self.slot.board()
    }
}

/// One native window and its ordered tabs.
#[derive(Debug)]
pub struct Window<H> {
    id: WindowId,
    tabs: Vec<Tab<H>>,
    active: Option<TabId>,
}

impl<H> Window<H> {
    pub fn id(&self) -> WindowId {
        self.id
    }

    pub fn tabs(&self) -> &[Tab<H>] {
        &self.tabs
    }

    pub fn tab(&self, id: TabId) -> Option<&Tab<H>> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// The selected tab. Invariant: `Some` exactly while the window has tabs.
    pub fn active(&self) -> Option<TabId> {
        self.active
    }

    /// Position of the selected tab, for the restored `active_tab` index.
    pub fn active_index(&self) -> Option<usize> {
        let active = self.active?;
        self.tabs.iter().position(|tab| tab.id == active)
    }
}

/// Point-in-time address of a tab. The `index` is only valid until the next mutation; re-locate
/// after moving, inserting or closing tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabLocation {
    pub window: WindowId,
    pub tab: TabId,
    pub index: usize,
}

/// The live tab that owns one board's writer.
///
/// Rename, delete and "clean up unused media" rewrite a board folder, so the workspace routes them
/// to the tab that holds the board's `.lock` — the one live writer — instead of running them on
/// whichever tab opened the menu.
#[derive(Debug)]
pub struct BoardOwner<'a, H> {
    /// Where the owning tab is.
    pub location: TabLocation,
    /// The owning tab's session identity, the board's `.lock` owner once attached.
    pub session: SessionId,
    /// The caller's strong session handle.
    pub handle: &'a H,
}

/// Snapshot taken before a tab moves, so the host can roll the move back when attaching to a new
/// window fails or the user cancels with Escape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabMove {
    pub tab: TabId,
    pub origin: TabLocation,
    /// Active tab of the origin window when the snapshot was taken. Restoring it exactly (rather
    /// than merely "activate the moved tab") keeps a reorder or a cancelled tear-off invisible.
    pub origin_active: Option<TabId>,
}

impl TabMove {
    /// Whether the moved tab was the active tab of its origin window.
    pub fn moved_active_tab(&self) -> bool {
        self.origin_active == Some(self.tab)
    }
}

/// Result of one tab relocation.
#[derive(Debug)]
pub struct MoveOutcome {
    pub tab: TabId,
    pub from: TabLocation,
    pub to: TabLocation,
    /// The origin window has no tabs left. Close it only after this attach has committed.
    pub source_emptied: bool,
    /// Active tab left behind in the origin window (`None` when it was emptied).
    pub source_active: Option<TabId>,
}

/// Result of closing one tab.
#[derive(Debug)]
pub struct ClosedTab<H> {
    pub location: TabLocation,
    /// The removed slot, so the caller can shut the session down or release its handle.
    pub slot: TabSlot<H>,
    /// The window has no tabs left; the host may now close it.
    pub emptied: bool,
    /// New active tab of that window (`None` when it was emptied).
    pub active: Option<TabId>,
}

/// A window removed from the registry, with every tab it still owned.
#[derive(Debug)]
pub struct ClosedWindow<H> {
    pub id: WindowId,
    pub tabs: Vec<Tab<H>>,
    /// The closed window was the focused one; focus has already fallen back.
    pub was_focused: bool,
}

/// One tab slot replaced in place, returning the old content for cleanup.
#[derive(Debug)]
pub struct SlotChange<H> {
    pub location: TabLocation,
    pub previous: TabSlot<H>,
}

/// Result of asking for an open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenOutcome {
    /// A new opening tab now owns the key. Settle it once the source resolves, or cancel it.
    Reserved { reservation: Reservation, location: TabLocation },
    /// The board or source is already open (or already opening); focus this tab instead.
    Existing(TabLocation),
}

/// Token for one in-flight open. Settling or cancelling consumes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Reservation(ReservationId);

impl Reservation {
    pub const fn id(self) -> ReservationId {
        self.0
    }
}

/// Invalid or rejected registry transition. A rejected transition leaves the registry unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabError {
    UnknownWindow(WindowId),
    UnknownTab(TabId),
    UnknownReservation(Reservation),
    /// Another tab already owns this board (live or lazy). Focus `existing` instead of opening a
    /// second writer.
    BoardAlreadyOpen { board: BoardKey, existing: TabLocation },
    /// Opening tabs are created by `reserve`, which also records the reservation.
    OpeningNeedsReservation,
    /// `hydrate` only applies to a lazily restored tab.
    NotLazy(TabId),
    /// The reservation's placeholder tab disappeared before the open resolved.
    ReservationTabGone(Reservation),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReservationKind {
    /// Placeholder `TabSlot::Opening` created by [`Workspace::reserve`].
    NewTab,
    /// Staged in-place replacement created by [`Workspace::reserve_replace`]; the target tab keeps
    /// its current slot until validation and save preflight succeed.
    ReplaceTab,
}

#[derive(Debug)]
struct ReservationEntry {
    key: OpenKey,
    /// The placeholder or staged-target tab. Its window is resolved through [`Workspace::locations`]
    /// every time so moving a tab between windows can never leave a stale reservation address behind.
    tab: TabId,
    kind: ReservationKind,
}

/// Ordered windows, tabs, focus and board ownership for the whole process.
///
/// `H` is the caller's strong live-session handle. The registry never inspects it; it only carries
/// it from a settled tab to whichever window that tab moves into.
#[derive(Debug)]
pub struct Workspace<H> {
    next_window: u64,
    next_tab: u64,
    next_session: u64,
    next_reservation: u64,
    windows: Vec<Window<H>>,
    /// Least recently focused first; `focused_window()` is the last live entry.
    focus: Vec<WindowId>,
    /// Window address of every tab that exists, kept in sync with `windows`.
    locations: HashMap<TabId, WindowId>,
    reservations: HashMap<ReservationId, ReservationEntry>,
    reservation_keys: HashMap<OpenKey, ReservationId>,
    /// Generation of the shared library catalog, bumped by a mutation in any tab.
    catalog_epoch: u64,
    /// Catalog generation each live session's cached Home summaries were built at.
    summaries: HashMap<SessionId, u64>,
}

impl<H> Default for Workspace<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> Workspace<H> {
    pub fn new() -> Self {
        Self {
            // IDs start at one: `0` is the serde/default "unset" session id of legacy `BoardLock`s
            // and staged `Core`s, and must never belong to a live tab.
            next_window: 1,
            next_tab: 1,
            next_session: 1,
            next_reservation: 1,
            windows: Vec::new(),
            focus: Vec::new(),
            locations: HashMap::new(),
            reservations: HashMap::new(),
            reservation_keys: HashMap::new(),
            // Generation one: a session that has not listed the library yet is stale until it does.
            catalog_epoch: 1,
            summaries: HashMap::new(),
        }
    }

    // ---- windows and focus ---------------------------------------------------------------------

    /// Add an empty window and focus it. The caller adds its first tab (Home for a new window).
    pub fn create_window(&mut self) -> WindowId {
        let id = WindowId(self.next_window);
        self.next_window += 1;
        self.windows.push(Window { id, tabs: Vec::new(), active: None });
        self.focus.push(id);
        id
    }

    pub fn windows(&self) -> &[Window<H>] {
        &self.windows
    }

    pub fn window(&self, id: WindowId) -> Option<&Window<H>> {
        self.windows.iter().find(|window| window.id == id)
    }

    pub fn has_window(&self, id: WindowId) -> bool {
        self.window(id).is_some()
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    /// Focus a window. Re-focusing the focused window is a no-op. Returns false for an unknown id.
    pub fn focus(&mut self, window: WindowId) -> bool {
        if !self.has_window(window) {
            return false;
        }
        if self.focus.last() == Some(&window) {
            return true;
        }
        self.focus.retain(|id| *id != window);
        self.focus.push(window);
        true
    }

    /// Windows in focus order: least recently focused first, focused window last.
    pub fn focus_order(&self) -> &[WindowId] {
        &self.focus
    }

    pub fn focused_window(&self) -> Option<WindowId> {
        self.focus.last().copied()
    }

    // ---- tabs ----------------------------------------------------------------------------------

    /// All tabs in window order, then tab order.
    pub fn tabs(&self) -> impl Iterator<Item = &Tab<H>> {
        self.windows.iter().flat_map(|window| window.tabs.iter())
    }

    pub fn tab_count(&self) -> usize {
        self.windows.iter().map(|window| window.tabs.len()).sum()
    }

    /// Address one tab.
    pub fn locate(&self, tab: TabId) -> Option<TabLocation> {
        let window = *self.locations.get(&tab)?;
        let index = self.window(window)?.tabs.iter().position(|candidate| candidate.id == tab)?;
        Some(TabLocation { window, tab, index })
    }

    pub fn tab(&self, tab: TabId) -> Option<&Tab<H>> {
        let window = *self.locations.get(&tab)?;
        self.window(window)?.tab(tab)
    }

    /// The tab that owns `board`, whether it is live, lazily restored, or reserved by an open.
    pub fn tab_for_board(&self, board: &BoardKey) -> Option<TabLocation> {
        for window in &self.windows {
            for (index, tab) in window.tabs.iter().enumerate() {
                if tab.board() == Some(board) {
                    return Some(TabLocation { window: window.id, tab: tab.id, index });
                }
            }
        }
        let id = self.reservation_keys.get(&OpenKey::Board(board.clone())).copied()?;
        self.reservation_location(id)
    }

    /// Location of the tab currently holding an in-flight reservation for `key`, if any.
    pub fn reservation_for_key(&self, key: &OpenKey) -> Option<TabLocation> {
        let id = self.reservation_keys.get(key).copied()?;
        self.reservation_location(id)
    }

    /// Whether `tab` already has an in-flight reservation targeting it.
    pub fn has_reservation_on(&self, tab: TabId) -> bool {
        self.reservations.values().any(|entry| entry.tab == tab)
    }

    /// Find an unreserved empty Home tab in `window` that an open with `Default` disposition may
    /// reuse. When `invoking` is given, only `invoking` itself is eligible; otherwise `window`'s
    /// active tab is checked (for external opens).
    pub fn reusable_home_tab(&self, window: WindowId, invoking: Option<TabId>) -> Option<TabId> {
        let candidate = match invoking {
            Some(tab) => self.locate(tab).filter(|loc| loc.window == window)?.tab,
            None => self.window(window)?.active()?,
        };
        let is_home = self.tab(candidate).is_some_and(|tab| tab.slot().is_home());
        (is_home && !self.has_reservation_on(candidate)).then_some(candidate)
    }

    /// Next lazily restored tab awaiting background hydration, preferring the focused window first.
    pub fn next_lazy_tab(&self) -> Option<(WindowId, TabId, BoardKey)> {
        let focused = self.focused_window();
        let scan_window = |window: &Window<H>| {
            window.tabs.iter().find_map(|tab| match tab.slot() {
                TabSlot::Lazy { board, .. } => Some((window.id, tab.id, board.clone())),
                _ => None,
            })
        };
        if let Some(id) = focused
            && let Some(window) = self.window(id)
            && let Some(found) = scan_window(window)
        {
            return Some(found);
        }
        self.windows
            .iter()
            .filter(|window| Some(window.id) != focused)
            .find_map(scan_window)
    }

    /// Whether any window still contains an unhydrated lazily restored tab.
    pub fn has_lazy_tabs(&self) -> bool {
        self.tabs().any(|tab| tab.slot().is_lazy())
    }

    /// The tab with a live session for `board`, if any.
    pub fn live_tab_for_board(&self, board: &BoardKey) -> Option<TabLocation> {
        let location = self.tab_for_board(board)?;
        self.tab(location.tab).filter(|tab| tab.slot().is_live()).map(|_| location)
    }

    /// The live tab that owns `board`'s writer, with its session and handle.
    ///
    /// `None` when the board is closed, only lazily restored, or still opening: those have no
    /// session that may rename, delete or clean it.
    pub fn board_owner(&self, board: &BoardKey) -> Option<BoardOwner<'_, H>> {
        let location = self.live_tab_for_board(board)?;
        let slot = self.tab(location.tab)?.slot();
        Some(BoardOwner { location, session: slot.session()?, handle: slot.handle()? })
    }

    /// The live session that must perform a library mutation of `board` (rename, delete, clean-up).
    ///
    /// Those operations read the saved document, and clean-up must also see the owner's live undo
    /// history, so only the owning tab may run them: the menu dispatches to this session instead of
    /// mutating from the invoking core. `None` means no live tab owns the board (closed or lazily
    /// restored), so the invoking core may change the saved copy directly.
    pub fn board_mutation_owner(&self, board: &BoardKey) -> Option<SessionId> {
        self.board_owner(board).map(|owner| owner.session)
    }

    /// Whether `session` is the live writer of `board` and may mutate its catalog.
    pub fn is_board_mutation_owner(&self, session: SessionId, board: &BoardKey) -> bool {
        self.board_mutation_owner(board) == Some(session)
    }

    // ---- shared library coordination ------------------------------------------------------------

    /// Every live session identity, in window then tab order.
    pub fn live_sessions(&self) -> Vec<SessionId> {
        self.tabs().filter_map(|tab| tab.slot().session()).collect()
    }

    fn is_live_session(&self, session: SessionId) -> bool {
        self.tabs().any(|tab| tab.slot().session() == Some(session))
    }

    /// Current generation of the shared library catalog.
    pub fn catalog_epoch(&self) -> u64 {
        self.catalog_epoch
    }

    /// Record a library mutation (create, rename, delete, duplicate, folder switch) and return the
    /// live sessions whose cached Home summaries are now stale.
    ///
    /// `origin` performed the mutation: its own core already invalidated its listing, so it is
    /// marked current and left out of the result. Every other live session must rebuild, so a rename
    /// or delete in one tab shows up in the next tab's Home.
    pub fn catalog_changed(&mut self, origin: Option<SessionId>) -> Vec<SessionId> {
        self.catalog_epoch += 1;
        let origin = origin.filter(|session| self.is_live_session(*session));
        if let Some(origin) = origin {
            self.summaries.insert(origin, self.catalog_epoch);
        }
        self.stale_summaries()
    }

    /// Mark one session's summary cache current. `false` when it already was or is not live.
    pub fn note_summaries_refreshed(&mut self, session: SessionId) -> bool {
        if !self.is_live_session(session) {
            return false;
        }
        let was_stale = self.summaries.get(&session).copied().unwrap_or(0) < self.catalog_epoch;
        self.summaries.insert(session, self.catalog_epoch);
        was_stale
    }

    /// Live sessions whose cached Home summaries predate the current catalog generation.
    pub fn stale_summaries(&self) -> Vec<SessionId> {
        self.live_sessions()
            .into_iter()
            .filter(|session| self.summaries.get(session).copied().unwrap_or(0) < self.catalog_epoch)
            .collect()
    }

    /// Forget one session that stopped being live (closed or replaced).
    fn forget_session(&mut self, session: SessionId) {
        self.summaries.remove(&session);
    }

    /// Insert a tab at `index` (clamped) without selecting it when the window already has an active
    /// tab. Live and lazy slots register the board; a second tab for the same board is rejected.
    pub fn insert_tab(&mut self, window: WindowId, index: usize, slot: TabSlot<H>) -> Result<TabId, TabError> {
        if slot.is_opening() {
            return Err(TabError::OpeningNeedsReservation);
        }
        if !self.has_window(window) {
            return Err(TabError::UnknownWindow(window));
        }
        if let Some(board) = slot.board().cloned() {
            if let Some(existing) = self.tab_for_board(&board) {
                return Err(TabError::BoardAlreadyOpen { board, existing });
            }
        }
        let (tab, _) = self.insert_new_tab(window, index, slot);
        Ok(tab)
    }

    /// Append a tab.
    pub fn add_tab(&mut self, window: WindowId, slot: TabSlot<H>) -> Result<TabId, TabError> {
        let index = self.window(window).map_or(0, |window| window.tabs.len());
        self.insert_tab(window, index, slot)
    }

    /// Select a tab without changing window focus (session restore uses this before the window is
    /// presented).
    pub fn set_active(&mut self, window: WindowId, tab: TabId) -> Result<(), TabError> {
        let target = self.window_mut(window).ok_or(TabError::UnknownWindow(window))?;
        if !target.tabs.iter().any(|candidate| candidate.id == tab) {
            return Err(TabError::UnknownTab(tab));
        }
        target.active = Some(tab);
        Ok(())
    }

    /// User activation: select the tab and focus its window.
    pub fn activate_tab(&mut self, tab: TabId) -> Option<TabLocation> {
        let location = self.locate(tab)?;
        self.set_active(location.window, tab).ok()?;
        self.focus(location.window);
        Some(location)
    }

    /// Resolve a deferred window command only while its originating tab is still selected.
    pub fn active_owner(&self, tab: TabId) -> Option<WindowId> {
        let window = self.window(*self.locations.get(&tab)?)?;
        (window.active() == Some(tab)).then_some(window.id())
    }

    pub fn adjacent_tab(&self, window: WindowId, forward: bool) -> Option<TabId> {
        let window = self.window(window)?;
        let current = window.active_index()?;
        let count = window.len();
        let target = if forward { (current + 1) % count } else { (current + count - 1) % count };
        Some(window.tabs()[target].id())
    }

    /// Replace a slot in place (lazy -> live on hydration, or a current-tab replacement). Returns
    /// the previous slot so the caller can release its session handle.
    pub fn replace_slot(&mut self, tab: TabId, slot: TabSlot<H>) -> Result<SlotChange<H>, TabError> {
        if slot.is_opening() {
            return Err(TabError::OpeningNeedsReservation);
        }
        let location = self.locate(tab).ok_or(TabError::UnknownTab(tab))?;
        if self.tab(tab).is_some_and(|tab| tab.slot().is_opening()) {
            return Err(TabError::OpeningNeedsReservation);
        }
        if let Some(board) = slot.board().cloned() {
            if let Some(existing) = self.tab_for_board(&board) {
                if existing.tab != tab {
                    return Err(TabError::BoardAlreadyOpen { board, existing });
                }
            }
        }
        let window = self.window_mut(location.window).expect("located window exists");
        let new_session = slot.session();
        let previous = std::mem::replace(&mut window.tabs[location.index].slot, slot);
        if let Some(session) = previous.session()
            && new_session != Some(session)
        {
            self.forget_session(session);
        }
        Ok(SlotChange { location, previous })
    }

    /// Hydrate a lazily restored tab with its newly created session. The tab keeps its position and
    /// the window's active tab does not change.
    pub fn hydrate(&mut self, tab: TabId, session: SessionId, handle: H) -> Result<SlotChange<H>, TabError> {
        let board = match self.tab(tab).map(|tab| tab.slot()) {
            Some(TabSlot::Lazy { board, .. }) => board.clone(),
            Some(_) => return Err(TabError::NotLazy(tab)),
            None => return Err(TabError::UnknownTab(tab)),
        };
        self.replace_slot(tab, TabSlot::Live { board, session, handle })
    }

    /// Allocate the identity of a new board session. Independently monotonic from tab ids.
    pub fn new_session(&mut self) -> SessionId {
        let id = SessionId(self.next_session);
        self.next_session += 1;
        id
    }

    // ---- reservations --------------------------------------------------------------------------

    /// Reserve the right to open `key` by adding an Opening tab at the end of `window`.
    ///
    /// A board that already has a tab (live or lazy) or an identical source that is already opening
    /// is not reserved twice: the existing tab is returned so the caller can focus it and route any
    /// fresh grant through its normal access flow.
    pub fn reserve(
        &mut self,
        window: WindowId,
        key: OpenKey,
        title: Option<String>,
    ) -> Result<OpenOutcome, TabError> {
        if !self.has_window(window) {
            return Err(TabError::UnknownWindow(window));
        }
        if let OpenKey::Board(board) = &key {
            if let Some(existing) = self.tab_for_board(board) {
                return Ok(OpenOutcome::Existing(existing));
            }
        }
        if let Some(existing) = self.reservation_keys.get(&key).copied() {
            if let Some(location) = self.reservation_location(existing) {
                return Ok(OpenOutcome::Existing(location));
            }
            // A stale key with no placeholder cannot block a new open. Drop both halves of the index
            // together; leaving the entry behind would make `reservations` and `reservation_keys`
            // disagree.
            self.reservation_keys.remove(&key);
            self.reservations.remove(&existing);
        }
        let index = self.window(window).map_or(0, |window| window.tabs.len());
        let (tab, index) = self.insert_new_tab(window, index, TabSlot::Opening { key: key.clone(), title });
        let id = ReservationId(self.next_reservation);
        self.next_reservation += 1;
        let reservation = Reservation(id);
        self.reservations.insert(
            id,
            ReservationEntry { key: key.clone(), tab, kind: ReservationKind::NewTab },
        );
        self.reservation_keys.insert(key, id);
        Ok(OpenOutcome::Reserved { reservation, location: TabLocation { window, tab, index } })
    }

    /// Reserve `key` to replace `target` in place (for current-tab replacement or empty-Home reuse)
    /// without mutating `target`'s current slot until validation and save preflight succeed.
    ///
    /// If `key` already belongs to a live, lazy or reserved tab anywhere in the workspace, returns
    /// [`OpenOutcome::Existing`] so the caller focuses that tab instead.
    pub fn reserve_replace(&mut self, target: TabId, key: OpenKey) -> Result<OpenOutcome, TabError> {
        let location = self.locate(target).ok_or(TabError::UnknownTab(target))?;
        if self.tab(target).is_some_and(|tab| tab.slot().is_opening()) {
            return Err(TabError::OpeningNeedsReservation);
        }
        if let OpenKey::Board(board) = &key {
            if let Some(existing) = self.tab_for_board(board) {
                return Ok(OpenOutcome::Existing(existing));
            }
        }
        if let Some(existing) = self.reservation_keys.get(&key).copied() {
            if let Some(loc) = self.reservation_location(existing) {
                return Ok(OpenOutcome::Existing(loc));
            }
            self.reservation_keys.remove(&key);
            self.reservations.remove(&existing);
        }
        let id = ReservationId(self.next_reservation);
        self.next_reservation += 1;
        let reservation = Reservation(id);
        self.reservations.insert(
            id,
            ReservationEntry { key: key.clone(), tab: target, kind: ReservationKind::ReplaceTab },
        );
        self.reservation_keys.insert(key, id);
        Ok(OpenOutcome::Reserved { reservation, location })
    }

    /// Turn the reservation's placeholder into the resolved slot. Rejected (with the placeholder
    /// intact) when another tab already owns the resolved board; the caller then cancels and focuses
    /// that tab instead.
    pub fn settle(&mut self, reservation: Reservation, slot: TabSlot<H>) -> Result<TabLocation, TabError> {
        if slot.is_opening() {
            return Err(TabError::OpeningNeedsReservation);
        }
        let (location, key) = {
            let entry = self
                .reservations
                .get(&reservation.0)
                .ok_or(TabError::UnknownReservation(reservation))?;
            if entry.kind != ReservationKind::NewTab {
                return Err(TabError::ReservationTabGone(reservation));
            }
            // Resolve the placeholder's current window through the location index: an `Opening` tab
            // may have been reordered or moved to another window since `reserve`.
            let location = self.locate(entry.tab).ok_or(TabError::ReservationTabGone(reservation))?;
            (location, entry.key.clone())
        };
        if !self.window(location.window).expect("located window exists").tabs[location.index].slot.is_opening() {
            return Err(TabError::ReservationTabGone(reservation));
        }
        if let Some(board) = slot.board().cloned() {
            if let Some(existing) = self.tab_for_board(&board) {
                if existing.tab != location.tab {
                    return Err(TabError::BoardAlreadyOpen { board, existing });
                }
            }
        }
        self.window_mut(location.window).expect("located window exists").tabs[location.index].slot = slot;
        self.reservations.remove(&reservation.0);
        self.reservation_keys.remove(&key);
        Ok(location)
    }

    /// Commit a staged replacement created by [`Self::reserve_replace`], swapping `target`'s slot
    /// atomically and returning the replaced slot for cleanup. Rejected (with both `target` and
    /// `reservation` intact) when another tab already owns `slot.board()`.
    pub fn settle_replace(
        &mut self,
        reservation: Reservation,
        slot: TabSlot<H>,
    ) -> Result<SlotChange<H>, TabError> {
        if slot.is_opening() {
            return Err(TabError::OpeningNeedsReservation);
        }
        let (target, key) = {
            let entry = self
                .reservations
                .get(&reservation.0)
                .ok_or(TabError::UnknownReservation(reservation))?;
            if entry.kind != ReservationKind::ReplaceTab {
                return Err(TabError::ReservationTabGone(reservation));
            }
            let _ = self.locate(entry.tab).ok_or(TabError::ReservationTabGone(reservation))?;
            (entry.tab, entry.key.clone())
        };
        if let Some(board) = slot.board().cloned() {
            if let Some(existing) = self.tab_for_board(&board) {
                if existing.tab != target {
                    return Err(TabError::BoardAlreadyOpen { board, existing });
                }
            }
        }
        let change = self.replace_slot(target, slot)?;
        self.reservations.remove(&reservation.0);
        self.reservation_keys.remove(&key);
        Ok(change)
    }

    /// Release a reservation. For a new-tab reservation, closes its placeholder tab; for a staged
    /// replacement reservation, leaves the target tab untouched and returns `None`.
    pub fn cancel(&mut self, reservation: Reservation) -> Option<ClosedTab<H>> {
        let (tab, key, kind) = {
            let entry = self.reservations.get(&reservation.0)?;
            (entry.tab, entry.key.clone(), entry.kind)
        };
        match kind {
            ReservationKind::NewTab => {
                let closed = self.close_tab(tab);
                if closed.is_none() {
                    self.reservations.remove(&reservation.0);
                    self.reservation_keys.remove(&key);
                }
                closed
            }
            ReservationKind::ReplaceTab => {
                self.reservations.remove(&reservation.0);
                self.reservation_keys.remove(&key);
                None
            }
        }
    }

    // ---- moves ---------------------------------------------------------------------------------

    /// Snapshot a tab before a move. The registry is not mutated.
    pub fn begin_move(&self, tab: TabId) -> Option<TabMove> {
        let origin = self.locate(tab)?;
        let origin_active = self.window(origin.window)?.active;
        Some(TabMove { tab, origin, origin_active })
    }

    /// Move a tab to `slot` in `target`.
    ///
    /// `slot` is an insertion slot in the destination's tab order *before* the move (`0..=len`):
    /// the number of destination tabs whose midpoint is left of the pointer. Moving a tab to its own
    /// slot is a no-op. The tab record (and its session handle) is transferred, never recreated.
    pub fn move_tab(&mut self, tab: TabId, target: WindowId, slot: usize) -> Result<MoveOutcome, TabError> {
        if !self.has_window(target) {
            return Err(TabError::UnknownWindow(target));
        }
        let from = self.locate(tab).ok_or(TabError::UnknownTab(tab))?;
        let final_index = if from.window == target && slot > from.index { slot - 1 } else { slot };
        // Within one window the pre-move selection is kept (a reorder never changes the active tab);
        // a cross-window drop selects the dropped tab in its new window.
        let activate = (from.window != target).then_some(tab);
        self.relocate(tab, target, final_index, activate)
    }

    /// Put a tab back where `begin_move` found it: same window, same index and same active tab.
    pub fn rollback(&mut self, snapshot: &TabMove) -> Result<MoveOutcome, TabError> {
        if !self.has_window(snapshot.origin.window) {
            return Err(TabError::UnknownWindow(snapshot.origin.window));
        }
        // Restore the exact selection captured by `begin_move`, not merely the moved tab. The tab is
        // validated against the origin window when the move is applied.
        let desired_active = snapshot.origin_active.or(Some(snapshot.tab));
        self.relocate(snapshot.tab, snapshot.origin.window, snapshot.origin.index, desired_active)
    }

    // ---- close ---------------------------------------------------------------------------------

    /// Remove one tab. The caller has already preflighted its save; a live session is returned in
    /// `ClosedTab::slot` so it can be shut down after the registry no longer owns it.
    pub fn close_tab(&mut self, tab: TabId) -> Option<ClosedTab<H>> {
        let window_id = *self.locations.get(&tab)?;
        let window = self.window_mut(window_id)?;
        let index = window.tabs.iter().position(|candidate| candidate.id == tab)?;
        let was_active = window.active == Some(tab);
        let removed = window.tabs.remove(index);
        let removed_session = removed.slot.session();
        let emptied = window.tabs.is_empty();
        if was_active || window.active.is_none() {
            window.active = if emptied {
                None
            } else {
                Some(window.tabs[index.min(window.tabs.len() - 1)].id)
            };
        }
        let active = window.active;
        self.locations.remove(&tab);
        if let Some(session) = removed_session {
            self.forget_session(session);
        }
        self.clear_reservations_for_tab(tab);
        Some(ClosedTab { location: TabLocation { window: window_id, tab, index }, slot: removed.slot, emptied, active })
    }

    /// Remove a window and every tab it still owns. The caller preflights and flushes all live tabs
    /// before calling this; `ClosedWindow::tabs` hands them back for that shutdown.
    pub fn remove_window(&mut self, window: WindowId) -> Option<ClosedWindow<H>> {
        let index = self.windows.iter().position(|candidate| candidate.id == window)?;
        let was_focused = self.focused_window() == Some(window);
        let closed = self.windows.remove(index);
        self.focus.retain(|id| *id != window);
        for tab in &closed.tabs {
            self.locations.remove(&tab.id);
            if let Some(session) = tab.slot.session() {
                self.forget_session(session);
            }
            self.clear_reservations_for_tab(tab.id);
        }
        Some(ClosedWindow { id: closed.id, tabs: closed.tabs, was_focused })
    }

    /// Remove a window only when nothing is left in it. Emptying a window by moving or closing its
    /// last tab is explicit so the host can keep the source alive until the destination commits.
    pub fn close_window_if_empty(&mut self, window: WindowId) -> Option<ClosedWindow<H>> {
        if self.window(window).is_some_and(|window| window.is_empty()) {
            self.remove_window(window)
        } else {
            None
        }
    }

    // ---- internals -----------------------------------------------------------------------------

    fn window_mut(&mut self, id: WindowId) -> Option<&mut Window<H>> {
        self.windows.iter_mut().find(|window| window.id == id)
    }

    fn insert_new_tab(&mut self, window: WindowId, index: usize, slot: TabSlot<H>) -> (TabId, usize) {
        let id = TabId(self.next_tab);
        self.next_tab += 1;
        let target = self.window_mut(window).expect("caller checked the window");
        let index = index.min(target.tabs.len());
        target.tabs.insert(index, Tab { id, slot });
        if target.active.is_none() {
            target.active = Some(id);
        }
        self.locations.insert(id, window);
        (id, index)
    }

    fn reservation_location(&self, reservation: ReservationId) -> Option<TabLocation> {
        let entry = self.reservations.get(&reservation)?;
        self.locate(entry.tab)
    }

    fn clear_reservations_for_tab(&mut self, tab: TabId) {
        let ids: Vec<ReservationId> = self
            .reservations
            .iter()
            .filter(|(_, entry)| entry.tab == tab)
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            if let Some(entry) = self.reservations.remove(&id) {
                self.reservation_keys.remove(&entry.key);
            }
        }
    }

    /// Move one existing tab to `final_index` in `target`, which is an index in the destination list
    /// *after* the tab has been removed from its current window.
    ///
    /// `activate` is the desired active tab in the destination, when the caller has one (a rollback
    /// restoring the origin selection). It is ignored when it no longer exists there. Within one
    /// window a missing `activate` preserves the pre-move selection so a reorder never changes it; a
    /// cross-window move always selects the moved tab.
    fn relocate(
        &mut self,
        tab: TabId,
        target: WindowId,
        final_index: usize,
        activate: Option<TabId>,
    ) -> Result<MoveOutcome, TabError> {
        if !self.has_window(target) {
            return Err(TabError::UnknownWindow(target));
        }
        let from = self.locate(tab).ok_or(TabError::UnknownTab(tab))?;
        let same_window = from.window == target;
        let source_active_before = self.window(from.window).and_then(|window| window.active);
        let removed = {
            let window = self.window_mut(from.window).expect("located window exists");
            let removed = window.tabs.remove(from.index);
            if !same_window && source_active_before == Some(tab) {
                window.active = if window.tabs.is_empty() {
                    None
                } else {
                    Some(window.tabs[from.index.min(window.tabs.len() - 1)].id)
                };
            }
            removed
        };
        let source_active = self.window(from.window).expect("located window exists").active;
        let source_emptied = !same_window && self.window(from.window).expect("located window exists").is_empty();
        let to_index = {
            let window = self.window_mut(target).expect("target window exists");
            let index = final_index.min(window.tabs.len());
            window.tabs.insert(index, removed);
            let requested_active =
                activate.filter(|id| window.tabs.iter().any(|candidate| candidate.id == *id));
            window.active = if same_window {
                requested_active.or(source_active_before).or(Some(tab))
            } else {
                requested_active.or(Some(tab))
            };
            index
        };
        self.locations.insert(tab, target);
        Ok(MoveOutcome {
            tab,
            from,
            to: TabLocation { window: target, tab, index: to_index },
            source_emptied,
            source_active,
        })
    }
}

#[cfg(test)]
impl<H> Workspace<H> {
    /// Assert every registry invariant after a transition. Test-only so production transitions stay
    /// allocation-free; every test below calls this on the state it produced.
    fn validate(&self) {
        use std::collections::HashSet;

        let mut window_ids = HashSet::new();
        let mut tab_ids = HashSet::new();
        let mut boards: HashSet<&BoardKey> = HashSet::new();
        let mut sessions: HashSet<SessionId> = HashSet::new();
        let mut tab_total = 0usize;
        for window in &self.windows {
            assert!(window_ids.insert(window.id), "duplicate window id {:?}", window.id);
            assert_eq!(window.active.is_some(), !window.tabs.is_empty(), "active/tabs mismatch in {:?}", window.id);
            let mut in_window = HashSet::new();
            for tab in &window.tabs {
                tab_total += 1;
                assert!(tab_ids.insert(tab.id), "duplicate tab id {:?}", tab.id);
                assert!(in_window.insert(tab.id), "tab {:?} listed twice in {:?}", tab.id, window.id);
                assert_eq!(self.locations.get(&tab.id), Some(&window.id), "location index for {:?}", tab.id);
                if let Some(board) = tab.board() {
                    assert!(boards.insert(board), "board {:?} is owned by two tabs", board);
                }
                if let TabSlot::Live { session, .. } = tab.slot() {
                    assert!(sessions.insert(*session), "session {:?} is owned by two live tabs", session);
                }
            }
            if let Some(active) = window.active {
                assert!(in_window.contains(&active), "active tab {:?} is not in its window", active);
            }
        }
        assert_eq!(self.locations.len(), tab_total, "stale tab location entries");
        assert_eq!(self.focus.len(), self.windows.len(), "focus order does not list every window");
        let mut focused = HashSet::new();
        for id in &self.focus {
            assert!(window_ids.contains(id), "focus order lists a missing window {:?}", id);
            assert!(focused.insert(*id), "focus order lists {:?} twice", id);
        }
        if let Some(max) = self.windows.iter().map(|window| window.id.get()).max() {
            assert!(self.next_window > max, "window id counter can reuse an id");
        }
        if let Some(max) = tab_ids.iter().map(|id| id.get()).max() {
            assert!(self.next_tab > max, "tab id counter can reuse an id");
        }
        if let Some(max) = sessions.iter().map(|id| id.get()).max() {
            assert!(self.next_session > max, "session id counter can reuse an id");
        }
        assert_eq!(self.reservations.len(), self.reservation_keys.len(), "reservation indexes disagree");
        for (id, entry) in &self.reservations {
            assert_eq!(self.reservation_keys.get(&entry.key), Some(id), "reservation key index for {:?}", id);
            let tab = self.tab(entry.tab).expect("reservation tab exists");
            match entry.kind {
                ReservationKind::NewTab => match tab.slot() {
                    TabSlot::Opening { key, .. } => assert_eq!(key, &entry.key, "reservation key mismatch"),
                    _ => panic!("new-tab reservation tab is not opening"),
                },
                ReservationKind::ReplaceTab => {
                    assert!(!tab.slot().is_opening(), "replace-tab reservation must target a settled tab");
                }
            }
        }
        if let Some(max) = self.reservations.keys().map(|id| id.get()).max() {
            assert!(self.next_reservation > max, "reservation id counter can reuse an id");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Ws = Workspace<&'static str>;

    fn board(id: &str) -> BoardKey {
        BoardKey::new("/library", id)
    }

    fn home() -> TabSlot<&'static str> {
        TabSlot::Home
    }

    fn live(ws: &mut Ws, id: &str, handle: &'static str) -> TabSlot<&'static str> {
        TabSlot::Live { board: board(id), session: ws.new_session(), handle }
    }

    fn lazy(id: &str, title: &str) -> TabSlot<&'static str> {
        TabSlot::Lazy { board: board(id), title: Some(title.to_owned()) }
    }

    /// Board ids in tab order, `None` for Home/opening tabs. Ids are unique per test, so this reads
    /// like the tab strip without depending on raw `TabId` values.
    fn board_order(ws: &Ws, window: WindowId) -> Vec<Option<&str>> {
        ws.window(window)
            .expect("window exists")
            .tabs()
            .iter()
            .map(|tab| tab.board().map(|board| board.board.as_str()))
            .collect()
    }

    fn expect_reserved(outcome: OpenOutcome) -> (Reservation, TabLocation) {
        match outcome {
            OpenOutcome::Reserved { reservation, location } => (reservation, location),
            OpenOutcome::Existing(location) => panic!("expected a reservation, found existing {location:?}"),
        }
    }

    #[test]
    fn ids_are_monotonic_and_never_reused() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let first_tab = ws.add_tab(first, home()).unwrap();
        let second_tab = ws.add_tab(second, home()).unwrap();
        let first_session = ws.new_session();
        let second_session = ws.new_session();
        assert!(first.get() < second.get());
        assert!(first_tab.get() < second_tab.get());
        assert!(first_session.get() < second_session.get());
        assert!(first.get() > 0, "window ids start at one, never at the unset zero");
        assert!(first_tab.get() > 0, "tab ids start at one, never at the unset zero");
        assert!(first_session.get() > 0, "session ids start at one, the BoardLock unset value");

        ws.close_tab(first_tab).unwrap();
        let third = ws.create_window();
        let third_tab = ws.add_tab(third, home()).unwrap();
        assert!(third.get() > second.get());
        assert!(third_tab.get() > second_tab.get());

        let (first_reservation, _) = expect_reserved(ws.reserve(second, OpenKey::Source("one".into()), None).unwrap());
        let (second_reservation, _) = expect_reserved(ws.reserve(second, OpenKey::Source("two".into()), None).unwrap());
        assert!(second_reservation.id().get() > first_reservation.id().get());
        assert!(first_reservation.id().get() > 0, "reservation ids start at one, never at the unset zero");
        ws.validate();
    }

    #[test]
    fn a_session_id_is_never_reused_or_owned_by_two_live_tabs() {
        let mut ws = Ws::new();
        let window = ws.create_window();
        let first = ws.new_session();
        let second = ws.new_session();
        assert!(first.get() > 0);
        assert_ne!(first, second);
        ws.add_tab(window, TabSlot::Live { board: board("alpha"), session: first, handle: "A" }).unwrap();
        ws.add_tab(window, TabSlot::Live { board: board("beta"), session: second, handle: "B" }).unwrap();
        ws.validate();
    }

    #[test]
    fn focus_order_tracks_the_most_recent_window_and_drops_closed_ones() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let third = ws.create_window();
        assert_eq!(ws.focus_order(), &[first, second, third]);
        assert_eq!(ws.focused_window(), Some(third));

        assert!(ws.focus(first));
        assert_eq!(ws.focus_order(), &[second, third, first]);
        assert!(ws.focus(first), "re-focusing the focused window succeeds");
        assert_eq!(ws.focus_order(), &[second, third, first], "focus never lists a window twice");

        assert!(ws.remove_window(first).is_some());
        assert_eq!(ws.focus_order(), &[second, third]);
        assert_eq!(ws.focused_window(), Some(third), "focus falls back to the previously focused window");
        assert!(!ws.focus(first), "a closed window cannot be focused");
        ws.validate();
    }

    #[test]
    fn activating_a_tab_selects_it_and_focuses_its_window() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let tab = ws.add_tab(first, home()).unwrap();
        assert_eq!(ws.focused_window(), Some(second));
        assert_eq!(ws.activate_tab(tab).unwrap().window, first);
        assert_eq!(ws.window(first).unwrap().active(), Some(tab));
        assert_eq!(ws.focused_window(), Some(first));
        ws.validate();
    }

    #[test]
    fn closing_the_active_tab_selects_the_next_then_the_previous_neighbour() {
        let mut ws = Ws::new();
        let window = ws.create_window();
        let first = ws.add_tab(window, home()).unwrap();
        let middle = ws.add_tab(window, home()).unwrap();
        let last = ws.add_tab(window, home()).unwrap();
        ws.set_active(window, middle).unwrap();

        let closed = ws.close_tab(middle).unwrap();
        assert_eq!(closed.active, Some(last), "closing the active tab selects the next tab");
        assert_eq!(ws.window(window).unwrap().active(), Some(last));
        assert_eq!(ws.window(window).unwrap().active_index(), Some(1), "restored active_tab index follows");

        let closed = ws.close_tab(last).unwrap();
        assert_eq!(closed.active, Some(first), "closing the last tab falls back to the previous one");
        assert_eq!(ws.window(window).unwrap().active_index(), Some(0));

        let closed = ws.close_tab(first).unwrap();
        assert!(closed.emptied);
        assert_eq!(closed.active, None);
        assert!(ws.window(window).unwrap().is_empty());
        ws.validate();
    }

    #[test]
    fn a_board_has_at_most_one_tab_in_any_window() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let slot = live(&mut ws, "shared", "A");
        let owner = ws.add_tab(first, slot).unwrap();
        let duplicate = live(&mut ws, "shared", "A again");
        match ws.add_tab(second, duplicate).unwrap_err() {
            TabError::BoardAlreadyOpen { board: key, existing } => {
                assert_eq!(key, board("shared"));
                assert_eq!(existing, TabLocation { window: first, tab: owner, index: 0 });
            }
            other => panic!("expected BoardAlreadyOpen, got {other:?}"),
        }

        // A lazy restored tab owns its board too: opening the same board must focus it, not hydrate a
        // second writer.
        let window = ws.create_window();
        let restored = ws.add_tab(window, lazy("restored", "Restored")).unwrap();
        assert_eq!(ws.tab(restored).unwrap().slot().title(), Some("Restored"));
        assert!(ws.live_tab_for_board(&board("restored")).is_none(), "a lazy tab owns the board but has no writer yet");
        let outcome = ws.reserve(second, OpenKey::Board(board("restored")), None).unwrap();
        assert_eq!(outcome, OpenOutcome::Existing(TabLocation { window, tab: restored, index: 0 }));
        ws.validate();
    }

    #[test]
    fn an_in_flight_board_open_owns_its_board_until_it_settles() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let key = OpenKey::Board(board("alpha"));
        let (reservation, placeholder) = expect_reserved(ws.reserve(first, key.clone(), None).unwrap());
        assert_eq!(ws.tab_for_board(&board("alpha")), Some(placeholder), "an Opening(Board) tab owns its board");
        assert_eq!(ws.reserve(second, key, None).unwrap(), OpenOutcome::Existing(placeholder));

        let home = ws.add_tab(second, home()).unwrap();
        let session = ws.new_session();
        let rejected = ws
            .replace_slot(home, TabSlot::Live { board: board("alpha"), session, handle: "A" })
            .unwrap_err();
        assert!(
            matches!(rejected, TabError::BoardAlreadyOpen { existing, .. } if existing == placeholder),
            "an in-flight board open blocks a second writer, got {rejected:?}"
        );
        let session = ws.new_session();
        let rejected = ws.add_tab(second, TabSlot::Live { board: board("alpha"), session, handle: "A" }).unwrap_err();
        assert!(matches!(rejected, TabError::BoardAlreadyOpen { existing, .. } if existing == placeholder));

        // A source reservation that resolves to the same board is rejected too, and keeps its
        // placeholder so the caller can cancel it and focus the board's owner.
        let (source, source_location) = expect_reserved(ws.reserve(second, OpenKey::Source("invite".into()), None).unwrap());
        let session = ws.new_session();
        let rejected = ws
            .settle(source, TabSlot::Live { board: board("alpha"), session, handle: "A2" })
            .unwrap_err();
        assert!(matches!(rejected, TabError::BoardAlreadyOpen { existing, .. } if existing == placeholder));
        assert!(ws.tab(source_location.tab).unwrap().slot().is_opening());

        // The reservation's own placeholder may still settle.
        let session = ws.new_session();
        let settled = ws.settle(reservation, TabSlot::Live { board: board("alpha"), session, handle: "A" }).unwrap();
        assert_eq!(settled, placeholder);
        assert!(ws.tab(placeholder.tab).unwrap().slot().is_live());
        ws.validate();
    }

    #[test]
    fn a_lazy_restored_tab_hydrates_in_place_without_changing_the_active_tab() {
        let mut ws = Ws::new();
        let window = ws.create_window();
        let restored = ws.add_tab(window, lazy("alpha", "Alpha")).unwrap();
        let selected = ws.add_tab(window, home()).unwrap();
        ws.set_active(window, selected).unwrap();

        let session = ws.new_session();
        let change = ws.hydrate(restored, session, "alpha-handle").unwrap();
        assert!(matches!(change.previous, TabSlot::Lazy { .. }));
        assert_eq!(change.location.tab, restored);
        assert_eq!(ws.window(window).unwrap().active(), Some(selected), "hydration does not steal the tab");
        assert_eq!(ws.tab(restored).unwrap().slot().session(), Some(session));
        assert_eq!(ws.tab(restored).unwrap().slot().handle(), Some(&"alpha-handle"));
        assert_eq!(ws.tab_for_board(&board("alpha")).unwrap().tab, restored);

        let session = ws.new_session();
        assert_eq!(ws.hydrate(selected, session, "home").unwrap_err(), TabError::NotLazy(selected));
        ws.validate();
    }

    #[test]
    fn reservations_settle_exactly_once_and_deduplicate_the_same_open() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let key = OpenKey::Board(board("alpha"));
        let (reservation, location) = expect_reserved(ws.reserve(first, key.clone(), Some("Alpha".into())).unwrap());
        assert_eq!(ws.tab(location.tab).unwrap().slot().title(), Some("Alpha"));
        assert_eq!(ws.window(first).unwrap().active(), Some(location.tab));
        assert_eq!(ws.reserve(second, key, None).unwrap(), OpenOutcome::Existing(location));

        let session = ws.new_session();
        let settled = ws.settle(reservation, TabSlot::Live { board: board("alpha"), session, handle: "A" }).unwrap();
        assert_eq!(settled, location);
        assert!(ws.tab(settled.tab).unwrap().slot().is_live());
        assert_eq!(ws.tab(settled.tab).unwrap().slot().session(), Some(session));
        assert_eq!(ws.live_tab_for_board(&board("alpha")).unwrap().tab, settled.tab);

        let session = ws.new_session();
        assert_eq!(
            ws.settle(reservation, TabSlot::Live { board: board("other"), session, handle: "other" }).unwrap_err(),
            TabError::UnknownReservation(reservation),
            "a settled reservation cannot be replayed"
        );
        let session = ws.new_session();
        let duplicate = ws.add_tab(second, TabSlot::Live { board: board("alpha"), session, handle: "A2" });
        assert!(matches!(duplicate, Err(TabError::BoardAlreadyOpen { .. })));
        ws.validate();
    }

    #[test]
    fn a_source_reservation_holds_one_placeholder_until_it_is_cancelled() {
        let mut ws = Ws::new();
        let window = ws.create_window();
        let key = OpenKey::Source("file:///boards/one.mir".into());
        let (reservation, location) = expect_reserved(ws.reserve(window, key.clone(), None).unwrap());
        assert_eq!(ws.reserve(window, key.clone(), None).unwrap(), OpenOutcome::Existing(location));

        let closed = ws.cancel(reservation).unwrap();
        assert!(matches!(closed.slot, TabSlot::Opening { .. }));
        assert!(closed.emptied);
        assert!(ws.cancel(reservation).is_none(), "cancelling twice is harmless");
        let (_, again) = expect_reserved(ws.reserve(window, key, None).unwrap());
        assert!(ws.tab(again.tab).unwrap().slot().is_opening());
        ws.validate();
    }

    #[test]
    fn closing_an_opening_tab_releases_its_reservation() {
        let mut ws = Ws::new();
        let window = ws.create_window();
        let key = OpenKey::Source("file:///boards/two.mir".into());
        let (_, location) = expect_reserved(ws.reserve(window, key.clone(), None).unwrap());
        ws.close_tab(location.tab).unwrap();
        let (_, reopened) = expect_reserved(ws.reserve(window, key, None).unwrap());
        assert_ne!(reopened.tab, location.tab);
        assert_eq!(ws.window(window).unwrap().len(), 1);
        ws.validate();
    }

    #[test]
    fn an_opening_tab_can_move_to_another_window_before_it_settles() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let key = OpenKey::Source("file:///boards/moving.mir".into());
        let (reservation, location) = expect_reserved(ws.reserve(first, key.clone(), None).unwrap());
        let moved = ws.move_tab(location.tab, second, 0).unwrap();
        assert_eq!(moved.to, TabLocation { window: second, tab: location.tab, index: 0 });
        assert_eq!(
            ws.reserve(first, key, None).unwrap(),
            OpenOutcome::Existing(TabLocation { window: second, tab: location.tab, index: 0 }),
            "dedup follows the placeholder into its new window"
        );

        let session = ws.new_session();
        let settled = ws.settle(reservation, TabSlot::Live { board: board("alpha"), session, handle: "A" }).unwrap();
        assert_eq!(settled, TabLocation { window: second, tab: location.tab, index: 0 });
        assert!(ws.tab(settled.tab).unwrap().slot().is_live());
        ws.validate();
    }

    #[test]
    fn a_stale_reservation_key_is_pruned_together_with_its_entry() {
        let mut ws = Ws::new();
        let window = ws.create_window();
        let key = OpenKey::Source("file:///boards/stale.mir".into());
        let stale = ReservationId(999);
        ws.reservations.insert(
            stale,
            ReservationEntry { key: key.clone(), tab: TabId(999), kind: ReservationKind::NewTab },
        );
        ws.reservation_keys.insert(key.clone(), stale);

        let (reservation, _) = expect_reserved(ws.reserve(window, key, None).unwrap());
        assert_eq!(ws.reservations.len(), 1, "the stale entry is pruned with its key");
        assert!(ws.reservations.contains_key(&reservation.id()));
        ws.validate();
    }

    #[test]
    fn a_cross_window_move_keeps_the_tab_and_can_be_rolled_back() {
        let mut ws = Ws::new();
        let source = ws.create_window();
        let destination = ws.create_window();
        let first = live(&mut ws, "alpha", "A");
        let alpha = ws.add_tab(source, first).unwrap();
        let second = live(&mut ws, "beta", "B");
        let beta = ws.add_tab(destination, second).unwrap();

        let snapshot = ws.begin_move(alpha).unwrap();
        assert_eq!(snapshot.origin, TabLocation { window: source, tab: alpha, index: 0 });
        assert_eq!(snapshot.origin_active, Some(alpha));
        assert!(snapshot.moved_active_tab());

        let moved = ws.move_tab(alpha, destination, 1).unwrap();
        assert_eq!(moved.from.window, source);
        assert_eq!(moved.to, TabLocation { window: destination, tab: alpha, index: 1 });
        assert!(moved.source_emptied);
        assert_eq!(moved.source_active, None);
        assert_eq!(board_order(&ws, destination), [Some("beta"), Some("alpha")]);
        assert_eq!(ws.window(destination).unwrap().active(), Some(alpha));
        assert!(ws.window(source).unwrap().is_empty());
        assert_eq!(ws.tab_for_board(&board("alpha")).unwrap().window, destination);

        let rolled = ws.rollback(&snapshot).unwrap();
        assert_eq!(rolled.to, TabLocation { window: source, tab: alpha, index: 0 });
        assert_eq!(ws.window(source).unwrap().active(), Some(alpha));
        assert_eq!(board_order(&ws, destination), [Some("beta")]);
        assert_eq!(ws.window(destination).unwrap().active(), Some(beta));
        ws.validate();
    }

    #[test]
    fn rollback_restores_the_origin_active_tab_after_a_round_trip() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let alpha_slot = live(&mut ws, "alpha", "A");
        let alpha = ws.add_tab(first, alpha_slot).unwrap();
        let beta_slot = live(&mut ws, "beta", "B");
        let beta = ws.add_tab(first, beta_slot).unwrap();
        ws.set_active(first, beta).unwrap();

        let snapshot = ws.begin_move(alpha).unwrap();
        assert_eq!(snapshot.origin_active, Some(beta));
        ws.move_tab(alpha, second, 0).unwrap();
        ws.move_tab(alpha, first, 1).unwrap();
        assert_eq!(ws.window(first).unwrap().active(), Some(alpha), "the dropped tab becomes active");

        ws.rollback(&snapshot).unwrap();
        assert_eq!(board_order(&ws, first), [Some("alpha"), Some("beta")]);
        assert_eq!(ws.window(first).unwrap().active(), Some(beta), "rollback restores the captured selection");
        ws.validate();
    }

    #[test]
    fn reordering_inside_a_window_uses_insertion_slots_and_is_reversible() {
        let mut ws = Ws::new();
        let window = ws.create_window();
        let alpha_slot = live(&mut ws, "alpha", "A");
        let alpha = ws.add_tab(window, alpha_slot).unwrap();
        let beta_slot = live(&mut ws, "beta", "B");
        let beta = ws.add_tab(window, beta_slot).unwrap();
        let gamma_slot = live(&mut ws, "gamma", "C");
        ws.add_tab(window, gamma_slot).unwrap();
        ws.set_active(window, beta).unwrap();

        // Insertion slots count positions in the pre-move order: 3 means "after the last tab".
        let moved = ws.move_tab(alpha, window, 3).unwrap();
        assert_eq!(board_order(&ws, window), [Some("beta"), Some("gamma"), Some("alpha")]);
        assert_eq!(moved.to.index, 2);
        assert_eq!(ws.window(window).unwrap().active(), Some(beta), "reordering keeps the selection");

        let snapshot = ws.begin_move(alpha).unwrap();
        assert_eq!(snapshot.origin.index, 2);
        ws.move_tab(alpha, window, 0).unwrap();
        assert_eq!(board_order(&ws, window), [Some("alpha"), Some("beta"), Some("gamma")]);
        let rolled = ws.rollback(&snapshot).unwrap();
        assert_eq!(rolled.to, TabLocation { window, tab: alpha, index: 2 });
        assert_eq!(board_order(&ws, window), [Some("beta"), Some("gamma"), Some("alpha")]);
        assert_eq!(ws.window(window).unwrap().active(), Some(beta));
        ws.validate();
    }

    #[test]
    fn a_lazy_tab_stays_lazy_when_it_moves_between_windows() {
        let mut ws = Ws::new();
        let source = ws.create_window();
        let destination = ws.create_window();
        let restored = ws.add_tab(source, lazy("alpha", "Alpha")).unwrap();
        ws.add_tab(destination, home()).unwrap();

        let snapshot = ws.begin_move(restored).unwrap();
        let moved = ws.move_tab(restored, destination, 0).unwrap();
        assert!(ws.tab(restored).unwrap().slot().is_lazy());
        assert_eq!(moved.to.index, 0);
        assert_eq!(ws.tab_for_board(&board("alpha")).unwrap().window, destination);
        assert!(ws.window(source).unwrap().is_empty());

        ws.rollback(&snapshot).unwrap();
        assert!(ws.tab(restored).unwrap().slot().is_lazy());
        assert_eq!(ws.tab_for_board(&board("alpha")).unwrap().window, source);
        ws.validate();
    }

    #[test]
    fn replacing_a_slot_returns_the_previous_session_for_cleanup() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let tab = ws.add_tab(first, home()).unwrap();
        let session = ws.new_session();
        let change = ws.replace_slot(tab, TabSlot::Live { board: board("alpha"), session, handle: "A" }).unwrap();
        assert!(matches!(change.previous, TabSlot::Home));
        assert_eq!(ws.tab_for_board(&board("alpha")).unwrap().tab, tab);

        let other = ws.add_tab(second, home()).unwrap();
        let other_session = ws.new_session();
        ws.replace_slot(other, TabSlot::Live { board: board("beta"), session: other_session, handle: "B" }).unwrap();
        let replacement_session = ws.new_session();
        let rejected = ws
            .replace_slot(tab, TabSlot::Live { board: board("beta"), session: replacement_session, handle: "B2" })
            .unwrap_err();
        assert!(matches!(rejected, TabError::BoardAlreadyOpen { existing, .. } if existing.tab == other));
        assert_eq!(
            ws.tab(tab).unwrap().slot().session(),
            Some(session),
            "a rejected replacement leaves the slot untouched"
        );
        ws.validate();
    }

    #[test]
    fn removing_a_window_returns_its_tabs_and_releases_reservations() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let slot = live(&mut ws, "alpha", "A");
        let alpha = ws.add_tab(first, slot).unwrap();
        let key = OpenKey::Source("file:///boards/three.mir".into());
        let (_, opening) = expect_reserved(ws.reserve(second, key.clone(), None).unwrap());

        let closed = ws.remove_window(second).unwrap();
        assert!(closed.was_focused);
        assert_eq!(closed.tabs.len(), 1);
        assert!(matches!(closed.tabs[0].slot(), TabSlot::Opening { .. }));
        assert!(ws.tab(opening.tab).is_none());
        assert!(!ws.has_window(second));
        assert_eq!(ws.focused_window(), Some(first));
        let (_, reopened) = expect_reserved(ws.reserve(first, key, None).unwrap());
        assert_eq!(reopened.window, first);

        let closed = ws.remove_window(first).unwrap();
        assert_eq!(closed.tabs.len(), 2);
        assert!(closed.tabs.iter().any(|tab| tab.id() == alpha));
        assert!(ws.is_empty());
        ws.validate();
    }

    #[test]
    fn an_emptied_source_window_closes_only_after_the_attach_committed() {
        let mut ws = Ws::new();
        let source = ws.create_window();
        let destination = ws.create_window();
        let tab = ws.add_tab(source, home()).unwrap();
        assert!(ws.close_window_if_empty(source).is_none(), "a window with a tab is never removed");

        ws.move_tab(tab, destination, 0).unwrap();
        let closed = ws.close_window_if_empty(source).unwrap();
        assert!(closed.tabs.is_empty());
        assert!(!ws.has_window(source));
        assert_eq!(ws.window(destination).unwrap().active(), Some(tab));
        ws.validate();
    }

    #[test]
    fn invalid_transitions_leave_the_registry_untouched() {
        let mut ws = Ws::new();
        let window = ws.create_window();
        let tab = ws.add_tab(window, home()).unwrap();
        let missing_window = WindowId(99);
        let missing_tab = TabId(99);
        let key = OpenKey::Source("file:///boards/four.mir".into());
        let opening = TabSlot::Opening { key, title: None };

        assert_eq!(ws.add_tab(missing_window, home()).unwrap_err(), TabError::UnknownWindow(missing_window));
        assert_eq!(ws.insert_tab(window, 0, opening).unwrap_err(), TabError::OpeningNeedsReservation);
        assert_eq!(ws.set_active(window, missing_tab).unwrap_err(), TabError::UnknownTab(missing_tab));
        assert_eq!(ws.move_tab(missing_tab, window, 0).unwrap_err(), TabError::UnknownTab(missing_tab));
        assert_eq!(ws.move_tab(tab, missing_window, 0).unwrap_err(), TabError::UnknownWindow(missing_window));
        assert!(ws.close_tab(missing_tab).is_none());
        assert_eq!(ws.window(window).unwrap().len(), 1);
        assert_eq!(ws.window(window).unwrap().active(), Some(tab));
        ws.validate();
    }

    #[test]
    fn registry_invariants_hold_across_a_mixed_sequence() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        ws.validate();

        let alpha_slot = live(&mut ws, "alpha", "A");
        let alpha = ws.add_tab(first, alpha_slot).unwrap();
        ws.validate();
        let beta = ws.add_tab(second, home()).unwrap();
        ws.validate();

        let (reservation, placeholder) = expect_reserved(ws.reserve(second, OpenKey::Source("source".into()), None).unwrap());
        ws.validate();
        let session = ws.new_session();
        ws.settle(reservation, TabSlot::Live { board: board("gamma"), session, handle: "C" }).unwrap();
        ws.validate();

        let snapshot = ws.begin_move(alpha).unwrap();
        ws.move_tab(alpha, second, 0).unwrap();
        ws.validate();
        ws.rollback(&snapshot).unwrap();
        ws.validate();

        ws.close_tab(beta).unwrap();
        ws.validate();
        ws.close_tab(placeholder.tab).unwrap();
        ws.validate();
        ws.remove_window(second).unwrap();
        ws.validate();
        assert_eq!(ws.window_count(), 1);
        assert_eq!(ws.tab_count(), 1);
    }

    #[test]
    fn a_catalog_change_in_one_tab_invalidates_only_the_sibling_summaries() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let (a, b) = (ws.new_session(), ws.new_session());
        let tab_a = ws.add_tab(first, TabSlot::Live { board: board("alpha"), session: a, handle: "A" }).unwrap();
        let tab_b = ws.add_tab(second, TabSlot::Live { board: board("beta"), session: b, handle: "B" }).unwrap();
        assert_eq!(ws.live_sessions(), vec![a, b]);
        assert_eq!(ws.stale_summaries(), vec![a, b], "a tab that never listed the library is stale");

        assert!(ws.note_summaries_refreshed(a));
        assert!(ws.note_summaries_refreshed(b));
        assert!(!ws.note_summaries_refreshed(b), "refreshing a current cache is a no-op");
        assert!(ws.stale_summaries().is_empty());

        // Tab A renames a board: its own core invalidated its listing, so only B must rebuild.
        assert_eq!(ws.catalog_changed(Some(a)), vec![b]);
        assert!(!ws.note_summaries_refreshed(a), "the mutating tab is already current");
        assert_eq!(ws.stale_summaries(), vec![b]);
        assert!(ws.note_summaries_refreshed(b));
        assert!(ws.stale_summaries().is_empty());

        // Closing a tab forgets its cache entry: it is never reported or delivered to again.
        ws.close_tab(tab_b).unwrap();
        assert!(ws.catalog_changed(Some(a)).is_empty());
        assert_eq!(ws.live_sessions(), vec![a]);
        assert!(!ws.note_summaries_refreshed(b), "a closed session is not live");

        // Replacing a live slot ends its session, so its bookkeeping goes away with it.
        let replacement = ws.new_session();
        ws.replace_slot(tab_a, TabSlot::Live { board: board("alpha"), session: replacement, handle: "A" })
            .unwrap();
        assert_eq!(ws.live_sessions(), vec![replacement]);
        assert_eq!(ws.catalog_changed(None), vec![replacement]);
        ws.validate();
    }

    #[test]
    fn rename_and_delete_route_to_the_tab_that_owns_the_writer() {
        let mut ws = Ws::new();
        let first = ws.create_window();
        let second = ws.create_window();
        let alpha = live(&mut ws, "alpha", "A");
        let session = alpha.session().unwrap();
        let alpha_tab = ws.add_tab(first, alpha).unwrap();
        let beta_tab = ws.add_tab(second, lazy("beta", "Beta")).unwrap();

        let owner = ws.board_owner(&board("alpha")).expect("the live tab owns the writer");
        assert_eq!(owner.location, ws.locate(alpha_tab).unwrap());
        assert_eq!(owner.session, session);
        assert_eq!(*owner.handle, "A");

        // The library menu routes its mutations to that session, never to the invoking core.
        assert_eq!(ws.board_mutation_owner(&board("alpha")), Some(session));
        assert!(ws.is_board_mutation_owner(session, &board("alpha")));
        let stranger = ws.new_session();
        assert!(!ws.is_board_mutation_owner(stranger, &board("alpha")));
        assert_eq!(ws.board_mutation_owner(&board("beta")), None, "a lazy tab has no writer to route to");

        // A lazily restored board has no session yet: nothing may rename or delete it.
        assert!(ws.board_owner(&board("beta")).is_none());
        assert_eq!(ws.tab_for_board(&board("beta")).map(|location| location.tab), Some(beta_tab));
        assert!(ws.board_owner(&board("closed")).is_none());

        // Once the owning tab closes, the board has no writer to route to.
        ws.close_tab(alpha_tab).unwrap();
        assert!(ws.board_owner(&board("alpha")).is_none());
        assert_eq!(ws.board_mutation_owner(&board("alpha")), None);
        ws.validate();
    }

    #[test]
    fn staged_replace_reserves_without_mutating_live_tab_and_rolls_back_cleanly() {
        let mut ws = Ws::new();
        let w1 = ws.create_window();
        let w2 = ws.create_window();
        let alpha_slot = live(&mut ws, "alpha", "A");
        let alpha_session = alpha_slot.session().unwrap();
        let tab1 = ws.add_tab(w1, alpha_slot).unwrap();
        let home_tab = ws.add_tab(w2, home()).unwrap();

        // Reserve a current-tab replacement of `tab1` for `beta`.
        let (res, loc) = expect_reserved(
            ws.reserve_replace(tab1, OpenKey::Board(board("beta"))).unwrap(),
        );
        assert_eq!(loc.tab, tab1);
        // Live tab still holds `alpha` while staged, yet `beta` is already reserved against races.
        assert_eq!(ws.tab(tab1).unwrap().slot().session(), Some(alpha_session));
        assert_eq!(ws.tab_for_board(&board("beta")).unwrap().tab, tab1);
        assert_eq!(
            ws.reserve(w2, OpenKey::Board(board("beta")), None).unwrap(),
            OpenOutcome::Existing(loc)
        );

        // Cancelling the staged replacement leaves `tab1` (and `alpha`) untouched and frees `beta`.
        assert!(ws.cancel(res).is_none());
        assert_eq!(ws.tab(tab1).unwrap().slot().session(), Some(alpha_session));
        assert!(ws.tab_for_board(&board("beta")).is_none());

        // Re-reserve and commit the replacement: returns old slot for cleanup.
        let (res2, _) = expect_reserved(
            ws.reserve_replace(tab1, OpenKey::Board(board("beta"))).unwrap(),
        );
        let beta_session = ws.new_session();
        let change = ws
            .settle_replace(
                res2,
                TabSlot::Live { board: board("beta"), session: beta_session, handle: "B" },
            )
            .unwrap();
        assert_eq!(change.previous.session(), Some(alpha_session));
        assert_eq!(ws.tab(tab1).unwrap().slot().session(), Some(beta_session));
        assert_eq!(ws.live_tab_for_board(&board("beta")).unwrap().tab, tab1);

        // Reusable Home tab excludes tabs that already carry an active staged reservation.
        assert_eq!(ws.reusable_home_tab(w2, None), Some(home_tab));
        let (home_res, _) = expect_reserved(
            ws.reserve_replace(home_tab, OpenKey::Source("file.mir".into())).unwrap(),
        );
        assert_eq!(ws.reusable_home_tab(w2, None), None);
        ws.cancel(home_res);
        assert_eq!(ws.reusable_home_tab(w2, None), Some(home_tab));
        ws.validate();
    }

    #[test]
    fn next_lazy_tab_prefers_focused_window_in_tab_order() {
        let mut ws = Ws::new();
        let w1 = ws.create_window();
        let w2 = ws.create_window();
        let t1 = ws.add_tab(w1, lazy("b1", "One")).unwrap();
        let t2 = ws.add_tab(w2, lazy("b2", "Two")).unwrap();
        let t3 = ws.add_tab(w2, lazy("b3", "Three")).unwrap();

        // `w2` is focused, so `t2` hydrates first, then `t3`, then `t1`.
        assert_eq!(ws.next_lazy_tab().map(|(w, t, _)| (w, t)), Some((w2, t2)));
        let s2 = ws.new_session();
        ws.hydrate(t2, s2, "two").unwrap();
        assert_eq!(ws.next_lazy_tab().map(|(w, t, _)| (w, t)), Some((w2, t3)));
        ws.focus(w1);
        assert_eq!(ws.next_lazy_tab().map(|(w, t, _)| (w, t)), Some((w1, t1)));
        ws.validate();
    }
}
