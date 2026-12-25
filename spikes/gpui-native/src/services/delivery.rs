//! Session-addressed async delivery, tick/send-gap scheduling and effect routing.
//!
//! Window-bound `cx.spawn_in(window, ...)` loops die or target the wrong tab when a board is
//! hidden, switched or torn off into a new window. This module replaces them with generation-checked
//! session addressing:
//!
//! - every async worker, timer, broker wakeup, file picker and cross-board transfer targets a
//!   [`SessionStamp`] (`session_id`, `generation`) instead of a GPUI window,
//! - moving a tab between windows updates only its current owner window (`WindowId`) and `mounted`
//!   flag without changing its `SessionStamp`, so 1 s ticks, `SEND_GAP` timers, sync events,
//!   in-flight file picks and transfers keep landing on the live session across tear-off,
//! - closing or replacing a session bumps its `generation`, causing every stale completion to be
//!   dropped cleanly (including any staged transfer temp files),
//! - effects produced by a session are partitioned into always-run [`BackgroundEffect`]s (sync,
//!   auth, saves, fetches, imports) and [`WindowEffect`]s routed strictly to the session's current
//!   mounted `WindowHost`; when hidden, view effects mark `BoardSession::dirty_view` instead of
//!   touching any window's renderer.
#![allow(dead_code)]

use crate::platform;
use crate::services::broker::{Broker, BrokerEvent, SubscriberId};
use crate::services::transfer::PreparedTransfer;
use crate::services::{DropTarget, RememberDirs};
use crate::session::{BoardSession, OrderedDrop, SendSlot};
use crate::workspace::{SessionId, WindowId};
use gpui_kit::{App, Window};
use ref_core::last_dirs::Slot;
use ref_core::{Effect, Event, auth, hub, net};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// Throttle window for coalescing rapid local edits before sending via sync (`SEND_GAP`).
pub const SEND_GAP: Duration = Duration::from_millis(50);

/// Periodic tick interval for every live session (visible or hidden).
pub const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Generation-checked identity of one live [`BoardSession`].
///
/// Moving a tab to another window preserves `(session_id, generation)`. Closing or replacing the
/// session increments `generation`, invalidating every in-flight callback carrying the old stamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionStamp {
    pub session_id: u64,
    pub generation: u64,
}

impl SessionStamp {
    pub const fn new(session_id: u64, generation: u64) -> Self {
        Self { session_id, generation }
    }

    pub const fn from_workspace(session: SessionId, generation: u64) -> Self {
        Self { session_id: session.get(), generation }
    }
}

/// Async events addressed to one [`BoardSession`] via [`SessionStamp`].
pub enum SessionEvent {
    /// Core event (network, auth, update status, import progress/finish, dominant colors,
    /// avatar cached, file/folder, captured region, clipboard drop, etc.).
    Core(Event),
    /// Renderer playback progress tagged with the renderer `binding_gen` that produced it.
    MediaProgress {
        binding_gen: u64,
        node_id: String,
        playing: bool,
        time: f64,
        duration: f64,
    },
    /// An OS drop or paste resolved off-thread, applied via [`crate::drop_order::DropOrder`].
    DropResolved {
        seq: u64,
        target: DropTarget,
        primed: Vec<ref_core::library::PrimedMedia>,
        drop: ref_core::drop::ResolvedDrop,
    },
    /// An off-thread OS drop worker failed or unwound; unblocks `DropOrder`.
    DropFailed { seq: u64 },
    /// A cross-board selection transfer staged and verified off-thread; ordered via `DropOrder`.
    TransferPrepared {
        seq: u64,
        prepared: PreparedTransfer,
    },
    /// A cross-board selection transfer failed before commit; unblocks `DropOrder`.
    TransferFailed {
        seq: u64,
        message: String,
    },
    /// A fetched media file already sniffed, hashed, stored and dhashed off-thread.
    Fetched {
        purpose: String,
        name: String,
        prepared: crate::media_prep::PreparedFetch,
        board: Option<String>,
        root: PathBuf,
    },
    /// Busy "Reading …" label while a worker reads a `.pur`/`.mir` file, or `None` when done.
    Reading(Option<String>),
    /// Periodic 1 s tick (save, sync presence, lock refresh, keepalive — runs even while hidden).
    Tick,
    /// Armed `SEND_GAP` timer fired: flush pending local edits through `Broker`.
    SendGapElapsed,
    /// Library root switch/migration finished.
    LibraryFolderSwitched {
        path: String,
        result: Result<(), String>,
    },
    /// Owner-scoped file picker returned paths to read off-thread into `Event::File`.
    FilesPicked {
        purpose: String,
        paths: Vec<PathBuf>,
        extensions: Vec<String>,
    },
    /// Owner-scoped folder picker returned a directory.
    FolderPicked {
        purpose: String,
        path: PathBuf,
    },
    /// Off-thread PNG export finished; ready to prompt for save on the session's current owner window.
    PngReady {
        name: String,
        bytes: Vec<u8>,
    },
    /// Off-thread rich clipboard rasterization finished.
    RichClipboardReady {
        text: String,
        png: Option<Vec<u8>>,
    },
    /// Shell-originated error notice for this session.
    Error(String),
    /// Process-wide URL open routed via broker.
    OpenUrl(String),
    /// Process-wide quit-for-update routed via broker.
    QuitForUpdate(crate::updater::Handoff),
}

/// One stamped message delivered to a session mailbox.
pub struct SessionEnvelope {
    pub stamp: SessionStamp,
    pub event: SessionEvent,
}

/// Cloneable, thread-safe handle for delivering events to one stamped [`BoardSession`].
#[derive(Clone)]
pub struct SessionSender {
    stamp: SessionStamp,
    tx: mpsc::Sender<SessionEnvelope>,
    wake: async_channel::Sender<u64>,
}

impl SessionSender {
    /// The `(session_id, generation)` stamp carried by every message from this sender.
    pub const fn stamp(&self) -> SessionStamp {
        self.stamp
    }

    /// Enqueue `event` for the stamped session and wake the app-scoped delivery pump.
    ///
    /// Returns `false` if the session's mailbox has already been closed.
    pub fn send(&self, event: SessionEvent) -> bool {
        if self.tx.send(SessionEnvelope { stamp: self.stamp, event }).is_err() {
            return false;
        }
        let _ = self.wake.try_send(self.stamp.session_id);
        true
    }

    /// Build a `ref_canvas::Renderer` playback callback bound to this session.
    ///
    /// Drops any callback whose `binding_gen` is `0` or does not match `expected_gen` (including
    /// when `expected_gen` is `0` while unmounted), so stale playback callbacks from an earlier
    /// tab binding never reach the session mailbox.
    pub fn media_progress_reporter(
        &self,
        expected_gen: Arc<AtomicU64>,
    ) -> impl Fn(ref_canvas::MediaProgress) + Send + 'static {
        let sender = self.clone();
        move |progress| {
            let expected = expected_gen.load(Ordering::Relaxed);
            if expected == 0 || progress.binding_gen == 0 || progress.binding_gen != expected {
                return;
            }
            let _ = sender.send(SessionEvent::MediaProgress {
                binding_gen: progress.binding_gen,
                node_id: progress.id,
                playing: progress.playing,
                time: progress.time,
                duration: progress.duration,
            });
        }
    }
}

struct SessionSlot<W> {
    stamp: SessionStamp,
    owner: Option<W>,
    mounted: bool,
    tx: mpsc::Sender<SessionEnvelope>,
    rx: mpsc::Receiver<SessionEnvelope>,
    broker_sub: Option<SubscriberId>,
}

/// Process-wide session mailbox and owner-window routing table.
///
/// One app-scoped pump awaits [`Self::wake_receiver`] and drains whichever sessions have pending
/// work, so hidden tabs and tabs moving between windows keep running ticks, sync, timers, file
/// pickers and transfers without depending on any single window surviving.
pub struct DeliveryHub<W = WindowId> {
    sessions: HashMap<u64, SessionSlot<W>>,
    wake_tx: async_channel::Sender<u64>,
    wake_rx: async_channel::Receiver<u64>,
}

impl<W> Default for DeliveryHub<W> {
    fn default() -> Self {
        Self::new()
    }
}

impl<W> DeliveryHub<W> {
    pub fn new() -> Self {
        let (wake_tx, wake_rx) = async_channel::unbounded();
        Self { sessions: HashMap::new(), wake_tx, wake_rx }
    }

    /// Receiver awaited by the single app-scoped GPUI pump; yields `session_id`s with pending work.
    pub fn wake_receiver(&self) -> async_channel::Receiver<u64> {
        self.wake_rx.clone()
    }

    /// Register a live session and return its generation-stamped [`SessionSender`].
    pub fn register(
        &mut self,
        session_id: u64,
        generation: u64,
        owner: Option<W>,
        mounted: bool,
    ) -> SessionSender {
        let (tx, rx) = mpsc::channel();
        let stamp = SessionStamp::new(session_id, generation);
        let sender = SessionSender { stamp, tx: tx.clone(), wake: self.wake_tx.clone() };
        self.sessions.insert(
            session_id,
            SessionSlot { stamp, owner, mounted, tx, rx, broker_sub: None },
        );
        sender
    }

    /// Register a live session and subscribe it to the shared [`Broker`] under `SubscriberId(session_id)`.
    ///
    /// Broker wakeups push `session_id` into the app-scoped wake channel rather than a window handle,
    /// so sync events wake hidden tabs and survive tear-off.
    pub fn register_with_broker(
        &mut self,
        broker: &Broker,
        session_id: u64,
        generation: u64,
        owner: Option<W>,
        mounted: bool,
    ) -> SessionSender {
        let sender = self.register(session_id, generation, owner, mounted);
        let sub_id = SubscriberId(session_id);
        let wake = self.wake_tx.clone();
        broker.subscribe_with_id(sub_id, move || {
            let _ = wake.try_send(session_id);
        });
        if let Some(slot) = self.sessions.get_mut(&session_id) {
            slot.broker_sub = Some(sub_id);
        }
        sender
    }

    /// Obtain a [`SessionSender`] carrying the session's current generation.
    pub fn sender(&self, session_id: u64) -> Option<SessionSender> {
        self.sessions.get(&session_id).map(|slot| SessionSender {
            stamp: slot.stamp,
            tx: slot.tx.clone(),
            wake: self.wake_tx.clone(),
        })
    }

    /// Update the window currently hosting `session_id` and whether it is the active visible tab.
    ///
    /// Does **not** bump `generation`: moving or hiding a live tab preserves every in-flight
    /// callback, timer and sync subscription.
    pub fn set_owner(&mut self, session_id: u64, owner: Option<W>, mounted: bool) -> bool {
        let Some(slot) = self.sessions.get_mut(&session_id) else {
            return false;
        };
        slot.owner = owner;
        slot.mounted = mounted;
        true
    }

    /// Current owning window of `session_id`, if any.
    pub fn owner(&self, session_id: u64) -> Option<W>
    where
        W: Copy,
    {
        self.sessions.get(&session_id).and_then(|slot| slot.owner)
    }

    /// Whether `session_id` is currently mounted (visible active tab).
    pub fn is_mounted(&self, session_id: u64) -> bool {
        self.sessions.get(&session_id).is_some_and(|slot| slot.mounted)
    }

    /// Bump the expected generation for `session_id` (e.g. board replacement), disconnect all
    /// old-generation [`SessionSender`]s, and drop every already-queued stale envelope immediately
    /// while preserving any matching `new_generation` envelopes in FIFO order.
    pub fn invalidate(&mut self, session_id: u64, new_generation: u64) {
        let Some(slot) = self.sessions.get_mut(&session_id) else {
            return;
        };
        slot.stamp.generation = new_generation;
        let (new_tx, new_rx) = mpsc::channel();
        let old_rx = std::mem::replace(&mut slot.rx, new_rx);
        slot.tx = new_tx;
        while let Ok(env) = old_rx.try_recv() {
            if env.stamp == slot.stamp {
                let _ = slot.tx.send(env);
            }
            // Stale envelopes drop immediately here, cleaning up any staged `.tmp` files.
        }
        // Dropping `old_rx` disconnects every prior-generation `SessionSender` so late workers
        // fail on `send` immediately without waking `wake_tx`.
        drop(old_rx);
    }

    /// Remove a closed session, unsubscribe from `broker` if subscribed, and drop all queued events.
    pub fn unregister(&mut self, session_id: u64, broker: Option<&Broker>) {
        if let Some(slot) = self.sessions.remove(&session_id) {
            if let (Some(broker), Some(sub_id)) = (broker, slot.broker_sub) {
                broker.unsubscribe(sub_id);
            }
            drop(slot.rx);
        }
    }

    /// Stamps of every live registered session (visible and hidden), for app-scoped ticks.
    pub fn live_stamps(&self) -> Vec<SessionStamp> {
        self.sessions.values().map(|slot| slot.stamp).collect()
    }

    /// Enqueue a 1 s `Tick` for every live registered session (visible and hidden).
    pub fn broadcast_tick(&self) {
        for slot in self.sessions.values() {
            let _ = slot.tx.send(SessionEnvelope {
                stamp: slot.stamp,
                event: SessionEvent::Tick,
            });
            let _ = self.wake_tx.try_send(slot.stamp.session_id);
        }
    }

    /// Deliver one stamped event to `stamp.session_id` if the stamp still matches.
    pub fn send_stamped(&self, stamp: SessionStamp, event: SessionEvent) -> bool {
        let Some(slot) = self.sessions.get(&stamp.session_id) else {
            return false;
        };
        if slot.stamp != stamp {
            return false;
        }
        if slot.tx.send(SessionEnvelope { stamp, event }).is_err() {
            return false;
        }
        let _ = self.wake_tx.try_send(stamp.session_id);
        true
    }

    /// Drain all queued mailbox + broker events for `session`, dropping any envelope whose
    /// [`SessionStamp`] does not match `session`'s live identity and generation.
    pub fn drain_for_session(
        &mut self,
        session: &BoardSession,
        broker: Option<&Broker>,
    ) -> Vec<SessionEvent> {
        let mut out = Vec::new();
        let Some(slot) = self.sessions.get_mut(&session.session_id) else {
            return out;
        };
        while let Ok(env) = slot.rx.try_recv() {
            if session.matches_stamp(env.stamp) {
                out.push(env.event);
            }
            // Stale envelopes drop here, automatically cleaning up any `PreparedTransfer` temp files.
        }
        if let (Some(broker), Some(sub_id)) = (broker, slot.broker_sub) {
            let broker_events = broker.drain(sub_id);
            if !session.is_closed() {
                for ev in broker_events {
                    out.push(match ev {
                        BrokerEvent::Net(incoming) => SessionEvent::Core(Event::Net(incoming)),
                        BrokerEvent::Auth(incoming) => SessionEvent::Core(Event::Auth(incoming)),
                        BrokerEvent::Account(incoming) => {
                            SessionEvent::Core(Event::Account(incoming))
                        }
                        BrokerEvent::Update(status) => {
                            SessionEvent::Core(Event::UpdateStatus(status))
                        }
                        BrokerEvent::Notices(list) => SessionEvent::Core(Event::Notices(list)),
                        BrokerEvent::OpenUrl(url) => SessionEvent::OpenUrl(url),
                        BrokerEvent::QuitForUpdate(handoff) => SessionEvent::QuitForUpdate(handoff),
                    });
                }
            }
        }
        out
    }
}

/// Effects that always run regardless of whether the owning session is visible or hidden.
#[derive(Debug)]
pub enum BackgroundEffect {
    /// Show `<library>/boards/<id>` in Finder / Explorer.
    RevealBoard(String),
    Net(net::Out),
    Auth(auth::Out),
    /// Lead selection, a click for the lead, or the lead's view (`ref_core::hub`).
    Account(hub::Out),
    Fetch { url: String, purpose: String, board: Option<String> },
    FetchAvatar { url: String },
    RunBoardImport { job_id: u64, board_id: String, name: String, bytes: Vec<u8> },
    CancelBoardImport(u64),
    ComputeDominantColors { job_id: u64, board_id: Option<String>, hashes: Vec<String> },
    CheckUpdates,
    CheckNotices,
    DismissNotice(String),
    ApplyUpdate,
    SaveFiles { folder: String, files: Vec<(String, Vec<u8>)> },
    SwitchLibraryFolder { path: String, move_boards: bool },
    OpenUrl(String),
    Copy(String),
    CopyImage { bytes: Vec<u8>, mime: String, text: String },
    RetryStartup,
    CheckLanFirewall,
    // v2 parity effects (the owning desktop task executes them).
    /// Write an external `.pur` (`#106`, `#107`) off-thread with [`crate::session::PurSaveJob::write`].
    /// Library boards never produce it: `Effect::SaveExternalPur` is ignored for them while routing.
    SaveExternalPur(crate::session::PurSaveJob),
    CopyFiles(Vec<(String, Vec<u8>)>),
    OpenLocalPath(String),
    SyncGlobalHotkeys(Vec<(ref_core::action::Action, String)>),
    SyncPurAssoc { file_assoc: bool, thumbnails: bool },
    ConfigurePerf { mode: String, cpu_pct: u8, screen_profile: bool },
    ReadLog,
    ImportLinkedImages(ref_core::linked_images::ImportJob),
    CheckLinkedImages(ref_core::linked_images::CheckJob),
    MakeSmall(ref_core::small::Job),
    ScanLinkedFolder(ref_core::linked_images::RelinkScanJob),
    ReadLinkedOriginals(ref_core::linked_images::OriginalsJob),
    CancelLinkedJob(u64),
}

/// Window-only and presentation effects routed strictly to the session's current mounted `WindowHost`.
#[derive(Debug)]
pub enum WindowEffect {
    View,
    Selection,
    Items { changed: Vec<String>, deleted: Vec<String> },
    Marquee(Option<[f64; 4]>),
    BoardChanged,
    SettingsChanged,
    ReleaseImageCache,
    WindowFlags { level: ref_core::modes::WindowLevel, transparent: bool, click_through: bool, opacity: f64 },
    ListAppWindows,
    DragWindow,
    Media {
        id: String,
        playing: bool,
        time: f64,
        seek: Option<f64>,
        looping: bool,
        muted: bool,
        volume: f64,
        speed: f64,
    },
    BeginEdit(String),
    EndEdit,
    EditSelected,
    FocusUi(Option<String>),
    PickScreenColor { request: u32 },
    PickPixel { asset: String, uv: [f64; 2] },
    PickFile { purpose: String, extensions: Vec<String> },
    PickFolder { purpose: String },
    SaveFile { name: String, bytes: Vec<u8> },
    SaveFileAs { name: String, bytes: Vec<u8> },
    RenderPng { name: String, rect: [f64; 4], scale: f64, items: Vec<String> },
    CopyRich { text: String, render: Option<ref_core::PngRequest> },
    CaptureRegion,
    ReadClipboard,
    NotifyToast,
    /// A desktop open intent (`caps.tabs`): the owning window decides the target tab.
    OpenIntent(ref_core::OpenIntent),
    // v2 parity effects bound to the mounted window.
    SampleScreenPixel([f64; 2]),
    ExtractMediaFrame { id: String, drag_out: bool },
    SyncOverlayWindows(Vec<ref_core::modes::OverlayItemWindow>),
}

/// Partitioned output of routing one batch of core [`Effect`]s for a [`BoardSession`].
#[derive(Debug)]
pub struct RoutedEffects<W = WindowId> {
    /// Effects that always execute immediately (sync, auth, saves, fetches, imports).
    pub background: Vec<BackgroundEffect>,
    /// Window/presentation effects routed to the session's *current* mounted `WindowHost`,
    /// or `None` when the session is hidden (in which case view effects marked `dirty_view`).
    pub window: Option<(W, Vec<WindowEffect>)>,
    /// If non-`None`, the app-scoped `SEND_GAP` timer must be armed for `session.stamp()` with this wait.
    pub arm_send_timer: Option<Duration>,
}

impl<W> Default for RoutedEffects<W> {
    fn default() -> Self {
        Self { background: Vec::new(), window: None, arm_send_timer: None }
    }
}

impl<W> RoutedEffects<W> {
    pub fn extend(&mut self, other: Self) {
        self.background.extend(other.background);
        match (&mut self.window, other.window) {
            (Some((_, existing)), Some((_, more))) => existing.extend(more),
            (None, some @ Some(_)) => self.window = some,
            _ => {}
        }
        if self.arm_send_timer.is_none() {
            self.arm_send_timer = other.arm_send_timer;
        }
    }
}

/// Flush pending local edits for `session`, respecting [`SEND_GAP`].
///
/// Produces `BackgroundEffect::Net` entries immediately when the slot is open, or returns
/// `arm_send_timer = Some(wait)` so the caller arms an app-scoped timer addressed to
/// `session.stamp()` (never window-bound!).
pub fn flush_pending_edits<W>(
    session: &mut BoardSession,
    now: Instant,
    gap: Duration,
) -> RoutedEffects<W> {
    let mut routed = RoutedEffects::default();
    if session.is_closed() {
        return routed;
    }
    match session.send_slot(now, gap) {
        SendSlot::Waiting => return routed,
        SendSlot::After(wait) => {
            routed.arm_send_timer = Some(wait);
            return routed;
        }
        SendSlot::Now => {}
    }
    let effects = session.core.send_pending();
    if effects.is_empty() {
        return routed;
    }
    session.mark_sent(now);
    for effect in effects {
        match effect {
            Effect::Net(out) => routed.background.push(BackgroundEffect::Net(out)),
            Effect::Error(message) => {
                crate::log_sink::write(&format!("error: {message}"));
                session.core.push_error(message, "");
                if !session.is_mounted() {
                    session.mark_dirty_view();
                }
            }
            _ => {}
        }
    }
    routed
}

/// Wall-clock milliseconds for the periodic `.pur` save interval.
pub(crate) fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Push `Effect::Error` and `Effect::Notice` payloads produced by direct non-`dispatch` core calls
/// (such as `ops::transfer::commit` or `library::close_board`) into `session.core`'s toast stack
/// before passing the batch to [`route_effects`].
pub fn push_direct_toasts(session: &mut BoardSession, effects: &[Effect]) {
    for effect in effects {
        match effect {
            Effect::Error(message) => session.core.push_error(message.clone(), ""),
            Effect::Notice(message) => session.core.push_notice(message.clone(), ""),
            _ => {}
        }
    }
}

/// Partition `effects` emitted by `session.core` into always-run background effects and
/// mounted-window-only effects, marking `session.dirty_view` whenever a hidden session receives
/// view or document changes.
pub fn route_effects<W: Copy>(
    session: &mut BoardSession,
    effects: Vec<Effect>,
    owner: Option<W>,
    now: Instant,
    check_send_edits: bool,
) -> RoutedEffects<W> {
    let mut routed = RoutedEffects::default();
    if effects.is_empty() {
        return routed;
    }
    crate::log_sink::record_effects(&effects);
    if effects.iter().all(|e| matches!(e, Effect::Net(net::Out::Presence { .. }))) {
        for effect in effects {
            if let Effect::Net(out) = effect {
                routed.background.push(BackgroundEffect::Net(out));
            }
        }
        return routed;
    }
    if check_send_edits && !session.core.last_event_view_only() {
        routed.extend(flush_pending_edits(session, now, SEND_GAP));
    }

    let target_window = if session.is_mounted() { owner } else { None };
    let mut win_effects = Vec::new();
    let board_id = session.core.board_id().map(str::to_owned);

    for effect in effects {
        match effect {
            // --- Always-run background / session-scoped effects ---
            Effect::Net(out) => routed.background.push(BackgroundEffect::Net(out)),
            Effect::Auth(out) => routed.background.push(BackgroundEffect::Auth(out)),
            Effect::Account(out) => routed.background.push(BackgroundEffect::Account(out)),
            Effect::Fetch { url, purpose } => routed.background.push(BackgroundEffect::Fetch {
                url,
                purpose,
                board: board_id.clone(),
            }),
            Effect::FetchAvatar { url } => {
                routed.background.push(BackgroundEffect::FetchAvatar { url })
            }
            Effect::RunBoardImport { job_id, board_id, name, bytes } => {
                routed.background.push(BackgroundEffect::RunBoardImport {
                    job_id,
                    board_id,
                    name,
                    bytes,
                })
            }
            Effect::CancelBoardImport(job_id) => {
                routed.background.push(BackgroundEffect::CancelBoardImport(job_id))
            }
            Effect::ComputeDominantColors { job_id, board_id, hashes } => {
                routed.background.push(BackgroundEffect::ComputeDominantColors {
                    job_id,
                    board_id,
                    hashes,
                })
            }
            Effect::CheckUpdates => routed.background.push(BackgroundEffect::CheckUpdates),
            Effect::CheckNotices => routed.background.push(BackgroundEffect::CheckNotices),
            Effect::DismissNotice(id) => routed.background.push(BackgroundEffect::DismissNotice(id)),
            Effect::ApplyUpdate => routed.background.push(BackgroundEffect::ApplyUpdate),
            Effect::SaveFiles { folder, files } => {
                routed.background.push(BackgroundEffect::SaveFiles { folder, files })
            }
            Effect::SwitchLibraryFolder { path, move_boards } => {
                routed.background.push(BackgroundEffect::SwitchLibraryFolder { path, move_boards })
            }
            Effect::OpenUrl(url) => routed.background.push(BackgroundEffect::OpenUrl(url)),
            Effect::RevealBoard(id) => routed.background.push(BackgroundEffect::RevealBoard(id)),
            Effect::Copy(text) => routed.background.push(BackgroundEffect::Copy(text)),
            Effect::CopyImage { bytes, mime, text } => {
                routed.background.push(BackgroundEffect::CopyImage { bytes, mime, text })
            }
            // Desktop cores read media bytes themselves; per-image blob references are a web-shell effect.
            Effect::ImageOutputs { .. } => {}
            Effect::RetryStartup => routed.background.push(BackgroundEffect::RetryStartup),
            Effect::OpenIntent(intent) => win_effects.push(WindowEffect::OpenIntent(intent)),
            Effect::SaveExternalPur => {
                if let Some(job) = session.external_pur_save_job() {
                    routed.background.push(BackgroundEffect::SaveExternalPur(job));
                }
            }
            Effect::CopyFiles(files) => routed.background.push(BackgroundEffect::CopyFiles(files)),
            Effect::OpenLocalPath(path) => routed.background.push(BackgroundEffect::OpenLocalPath(path)),
            Effect::SyncGlobalHotkeys(keys) => routed.background.push(BackgroundEffect::SyncGlobalHotkeys(keys)),
            Effect::SyncPurAssoc { file_assoc, thumbnails } => {
                routed.background.push(BackgroundEffect::SyncPurAssoc { file_assoc, thumbnails })
            }
            Effect::ConfigurePerf { mode, cpu_pct, screen_profile } => {
                routed.background.push(BackgroundEffect::ConfigurePerf { mode, cpu_pct, screen_profile })
            }
            Effect::ReadLog => routed.background.push(BackgroundEffect::ReadLog),
            Effect::ImportLinkedImages(job) => {
                routed.background.push(BackgroundEffect::ImportLinkedImages(job))
            }
            Effect::MakeSmall(job) => routed.background.push(BackgroundEffect::MakeSmall(job)),
            Effect::CheckLinkedImages(job) => {
                routed.background.push(BackgroundEffect::CheckLinkedImages(job))
            }
            Effect::ScanLinkedFolder(job) => {
                routed.background.push(BackgroundEffect::ScanLinkedFolder(job))
            }
            Effect::ReadLinkedOriginals(job) => {
                routed.background.push(BackgroundEffect::ReadLinkedOriginals(job))
            }
            Effect::CancelLinkedJob(job_id) => {
                routed.background.push(BackgroundEffect::CancelLinkedJob(job_id))
            }
            Effect::SampleScreenPixel(at) => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::SampleScreenPixel(at));
                }
            }
            Effect::PickScreenColor { request } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::PickScreenColor { request });
                }
            }
            Effect::ExtractMediaFrame { id, drag_out } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::ExtractMediaFrame { id, drag_out });
                }
            }
            Effect::SyncOverlayWindows(windows) => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::SyncOverlayWindows(windows));
                }
            }

            // --- View & window-bound effects ---
            Effect::View => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::View);
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::Selection => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::Selection);
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::Items { changed, deleted } => {
                session.scene.forget_extent();
                if target_window.is_some() {
                    win_effects.push(WindowEffect::Items { changed, deleted });
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::Marquee(rect) => {
                session.scene.marquee = rect;
                if target_window.is_some() {
                    win_effects.push(WindowEffect::Marquee(rect));
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::BoardChanged => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::BoardChanged);
                } else {
                    session.apply_hidden_view_effect(&Effect::BoardChanged);
                }
            }
            Effect::SettingsChanged => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::SettingsChanged);
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::ReleaseImageCache => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::ReleaseImageCache);
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::Window { level, transparent, click_through, opacity } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::WindowFlags {
                        level,
                        transparent,
                        click_through,
                        opacity,
                    });
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::ListAppWindows => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::ListAppWindows);
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::Media { id, playing, time, seek, looping, muted, volume, speed } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::Media {
                        id,
                        playing,
                        time,
                        seek,
                        looping,
                        muted,
                        volume,
                        speed,
                    });
                } else {
                    // Logical playhead/intent stays in `Core`; next mount re-syncs media state.
                    session.mark_dirty_view();
                }
            }
            Effect::Error(_) | Effect::Notice(_) => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::NotifyToast);
                } else {
                    session.mark_dirty_view();
                }
            }
            Effect::DragWindow => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::DragWindow);
                }
            }
            Effect::BeginEdit(id) => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::BeginEdit(id));
                }
            }
            Effect::EndEdit => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::EndEdit);
                }
            }
            Effect::Perform(ref_core::action::Action::EditText) => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::EditSelected);
                }
            }
            Effect::Perform(_) => {}
            Effect::FocusUi(target) => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::FocusUi(target));
                }
            }
            Effect::PickPixel { asset, uv } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::PickPixel { asset, uv });
                }
            }
            Effect::PickFile { purpose, extensions } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::PickFile { purpose, extensions });
                }
            }
            Effect::PickFolder { purpose } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::PickFolder { purpose });
                }
            }
            Effect::SaveFile { name, bytes } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::SaveFile { name, bytes });
                }
            }
            Effect::SaveFileAs { name, bytes } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::SaveFileAs { name, bytes });
                }
            }
            Effect::RenderPng { name, rect, scale, items } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::RenderPng { name, rect, scale, items });
                }
            }
            Effect::CopyRich { text, render } => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::CopyRich { text, render });
                }
            }
            Effect::CaptureRegion => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::CaptureRegion);
                }
            }
            Effect::ReadClipboard => {
                if target_window.is_some() {
                    win_effects.push(WindowEffect::ReadClipboard);
                }
            }
            // Web-viewer-only effects.
            Effect::Fullscreen(_) | Effect::KeepAwake(_) | Effect::Title(_) => {}
        }
    }

    if let Some(window_id) = target_window
        && !win_effects.is_empty()
    {
        match &mut routed.window {
            Some((_, existing)) => existing.extend(win_effects),
            None => routed.window = Some((window_id, win_effects)),
        }
    }
    routed
}

/// Follow-up actions produced when delivering one [`SessionEvent`] to a [`BoardSession`].
#[derive(Debug)]
pub(crate) enum DeliveryFollowUp {
    /// Ready ordered drops/transfers drained from `BoardSession::ordered_drops`.
    ReadyDrops(Vec<OrderedDrop>),
    /// Owner-scoped file picker returned paths to read off-thread.
    ImportPaths { purpose: String, paths: Vec<PathBuf>, extensions: Vec<String> },
    /// Rendered PNG bytes ready for a save dialog on the session's current owner window.
    SavePng { name: String, bytes: Vec<u8> },
    /// Rich clipboard payload ready to write.
    WriteRichClipboard { text: String, png: Option<Vec<u8>> },
    /// Refreshed avatar file path that hosts must evict from `avatar_cache`.
    InvalidateAvatar(String),
    /// Process-wide URL open.
    OpenUrl(String),
    /// Process-wide quit-for-update.
    QuitForUpdate(crate::updater::Handoff),
}

/// Result of attempting to deliver one stamped [`SessionEvent`] to a [`BoardSession`].
#[derive(Debug)]
pub(crate) enum DeliveryResult<W = WindowId> {
    /// The stamp's `(session_id, generation)` no longer matched or the session is closed;
    /// the event was discarded without mutating the session.
    DroppedStale,
    /// Stale `MediaProgress` from a previous renderer `binding_gen` was discarded.
    DroppedStaleBinding,
    /// Delivered to the live session.
    Delivered {
        routed: RoutedEffects<W>,
        follow_up: Vec<DeliveryFollowUp>,
    },
}

/// Deliver one stamped [`SessionEvent`] to `session` independently of any GPUI window.
///
/// Enforces the generation check first, executes core dispatch/ticks/send-gap flushes even while
/// hidden, marks `session.dirty_view` for hidden presentation updates, and routes window-only
/// effects to `owner` (the session's current `WindowHost`) when mounted.
pub(crate) fn deliver_event<W: Copy>(
    session: &mut BoardSession,
    stamp: SessionStamp,
    event: SessionEvent,
    owner: Option<W>,
    library_root: &Path,
    now: Instant,
) -> DeliveryResult<W> {
    if !session.matches_stamp(stamp) {
        return DeliveryResult::DroppedStale;
    }

    let mut routed = RoutedEffects::default();
    let mut follow_up = Vec::new();

    match event {
        SessionEvent::Tick => {
            let state = session.core.ui_state(false, false);
            let mut effects = session.core.dispatch(Event::Tick, &state);
            effects.extend(session.periodic_save_tick(unix_ms()));
            routed.extend(route_effects(session, effects, owner, now, true));
        }
        SessionEvent::SendGapElapsed => {
            session.clear_send_timer();
            routed.extend(flush_pending_edits(session, now, SEND_GAP));
        }
        SessionEvent::MediaProgress { binding_gen, node_id, playing, time, duration } => {
            let Some(id) = session.resolve_media_progress(binding_gen, &node_id) else {
                return DeliveryResult::DroppedStaleBinding;
            };
            let state = session.core.ui_state(false, false);
            let effects = session.core.dispatch(
                Event::MediaProgress { id, playing, time, duration },
                &state,
            );
            routed.extend(route_effects(session, effects, owner, now, false));
        }
        SessionEvent::Core(core_event) => {
            let avatar_path = match &core_event {
                Event::AvatarCached { path: Some(path), .. } => Some(path.clone()),
                _ => None,
            };
            let editing_table_before = session.core.editing_table().map(str::to_owned);
            let lan_before = session.core.panel(ref_core::ui::Panel::Lan).is_some();
            let state = session.core.ui_state(false, false);
            let effects = session.core.dispatch(core_event, &state);
            if let Some(path) = avatar_path {
                follow_up.push(DeliveryFollowUp::InvalidateAvatar(path));
            }
            if !lan_before && session.core.panel(ref_core::ui::Panel::Lan).is_some() {
                routed.background.push(BackgroundEffect::CheckLanFirewall);
            }
            routed.extend(route_effects(session, effects, owner, now, true));
            if editing_table_before.as_deref() != session.core.editing_table() {
                let mut changed = Vec::new();
                if let Some(prev) = editing_table_before {
                    changed.push(prev);
                }
                if let Some(next) = session.core.editing_table()
                    && !changed.iter().any(|id| id == next)
                {
                    changed.push(next.to_owned());
                }
                if !changed.is_empty() {
                    session.scene.forget_extent();
                    if let Some(w) = owner.filter(|_| session.is_mounted()) {
                        routed.extend(RoutedEffects {
                            background: Vec::new(),
                            window: Some((
                                w,
                                vec![WindowEffect::Items { changed, deleted: Vec::new() }],
                            )),
                            arm_send_timer: None,
                        });
                    } else {
                        session.mark_dirty_view();
                    }
                }
            }
        }
        SessionEvent::Fetched { purpose, name, prepared, board, root } => {
            if board.as_deref() == session.core.board_id() && root == library_root {
                session.core.prime_media(prepared.media);
            }
            let state = session.core.ui_state(false, false);
            let effects = session.core.dispatch(
                Event::FilePrepared { purpose, name, hash: prepared.hash },
                &state,
            );
            routed.extend(route_effects(session, effects, owner, now, true));
        }
        SessionEvent::Reading(label) => {
            let effects = session.core.set_busy(label);
            routed.extend(route_effects(session, effects, owner, now, true));
        }
        SessionEvent::DropResolved { seq, target, primed, drop } => {
            let ready = session.ordered_drops.complete(
                seq,
                OrderedDrop::Resolved { target, primed, drop },
            );
            if !ready.is_empty() {
                follow_up.push(DeliveryFollowUp::ReadyDrops(ready));
            }
        }
        SessionEvent::DropFailed { seq } => {
            session.core.push_error(
                ref_core::i18n::tr("Could not prepare the drop. Try again.").into_owned(),
                "",
            );
            if let Some(w) = owner.filter(|_| session.is_mounted()) {
                routed.window = Some((w, vec![WindowEffect::NotifyToast]));
            } else {
                session.mark_dirty_view();
            }
            let ready = session.ordered_drops.complete(seq, OrderedDrop::None);
            if !ready.is_empty() {
                follow_up.push(DeliveryFollowUp::ReadyDrops(ready));
            }
        }
        SessionEvent::TransferPrepared { seq, prepared } => {
            let ready = session.ordered_drops.complete(seq, OrderedDrop::Transfer(prepared));
            if !ready.is_empty() {
                follow_up.push(DeliveryFollowUp::ReadyDrops(ready));
            }
        }
        SessionEvent::TransferFailed { seq, message } => {
            let ready = session.ordered_drops.complete(seq, OrderedDrop::TransferFailed { message });
            if !ready.is_empty() {
                follow_up.push(DeliveryFollowUp::ReadyDrops(ready));
            }
        }
        SessionEvent::LibraryFolderSwitched { path, result } => {
            let state = session.core.ui_state(false, false);
            let effects = session.core.dispatch(
                Event::LibraryFolderSwitched { path, result },
                &state,
            );
            routed.extend(route_effects(session, effects, owner, now, false));
        }
        SessionEvent::FilesPicked { purpose, paths, extensions } => {
            follow_up.push(DeliveryFollowUp::ImportPaths { purpose, paths, extensions });
        }
        SessionEvent::FolderPicked { purpose, path } => {
            let state = session.core.ui_state(false, false);
            let effects = session.core.dispatch(
                Event::Folder { purpose, path: path.to_string_lossy().into_owned() },
                &state,
            );
            routed.extend(route_effects(session, effects, owner, now, false));
        }
        SessionEvent::PngReady { name, bytes } => {
            follow_up.push(DeliveryFollowUp::SavePng { name, bytes });
        }
        SessionEvent::RichClipboardReady { text, png } => {
            follow_up.push(DeliveryFollowUp::WriteRichClipboard { text, png });
        }
        SessionEvent::Error(message) => {
            session.core.push_error(message, "");
            if let Some(w) = owner.filter(|_| session.is_mounted()) {
                routed.window = Some((w, vec![WindowEffect::NotifyToast]));
            } else {
                session.mark_dirty_view();
            }
        }
        SessionEvent::OpenUrl(url) => {
            follow_up.push(DeliveryFollowUp::OpenUrl(url));
        }
        SessionEvent::QuitForUpdate(handoff) => {
            follow_up.push(DeliveryFollowUp::QuitForUpdate(handoff));
        }
    }

    DeliveryResult::Delivered { routed, follow_up }
}

// ---------------------------------------------------------------------------
// App-scoped GPUI drivers (never window-bound)
// ---------------------------------------------------------------------------

/// Spawn the single app-scoped 1 s tick loop that drives every live session (visible and hidden).
pub fn spawn_tick_driver(cx: &mut App, on_tick: impl Fn(&mut App) + 'static) {
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(TICK_INTERVAL).await;
        cx.update(|app| on_tick(app));
    })
    .detach();
}

/// Schedule one app-scoped `SEND_GAP` timer addressed to `stamp` (survives tab switches and tear-off).
pub fn schedule_send_gap(
    cx: &mut App,
    wait: Duration,
    sender: SessionSender,
) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        let _ = sender.send(SessionEvent::SendGapElapsed);
    })
    .detach();
}

/// Open an owner-scoped file picker on `window` and deliver chosen paths back to `sender` via an
/// app-scoped task (so tearing off or switching tabs while the dialog is open still delivers to
/// the requesting session, or drops cleanly if its generation changed).
pub(crate) fn pick_file_for_session(
    window: Option<&Window>,
    purpose: String,
    extensions: Vec<String>,
    multiple: bool,
    start: Option<PathBuf>,
    slot: Slot,
    remember: RememberDirs,
    sender: SessionSender,
    cx: &mut App,
) {
    let receiver = platform::open_file_dialog_for_window(window, &extensions, multiple, start);
    cx.spawn(async move |_cx| {
        let Ok(Some(paths)) = receiver.recv().await else {
            return;
        };
        if let Some(first) = paths.first() {
            remember.file(slot, first);
        }
        let _ = sender.send(SessionEvent::FilesPicked { purpose, paths, extensions });
    })
    .detach();
}

/// Open an owner-scoped folder picker on `window` and deliver the chosen folder to `sender` via an
/// app-scoped task.
pub(crate) fn pick_folder_for_session(
    window: Option<&Window>,
    purpose: String,
    sender: SessionSender,
    cx: &mut App,
) {
    let receiver = platform::open_folder_dialog_for_window(window);
    cx.spawn(async move |_cx| {
        let Ok(Some(path)) = receiver.recv().await else {
            return;
        };
        let _ = sender.send(SessionEvent::FolderPicked { purpose, path });
    })
    .detach();
}

/// Open an owner-scoped save dialog on `window`, write `bytes` off-thread, and deliver any I/O
/// failure back to `sender` via an app-scoped task.
pub(crate) fn save_file_for_session(
    window: Option<&Window>,
    dir: PathBuf,
    name: String,
    bytes: Vec<u8>,
    slot: Slot,
    remember: RememberDirs,
    sender: SessionSender,
    cx: &mut App,
) {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        let receiver = platform::save_file_dialog_for_window(window, &dir, &name);
        cx.spawn(async move |cx| {
            let Ok(Some(path)) = receiver.recv().await else {
                return;
            };
            remember.file(slot, &path);
            let wrote = cx
                .background_executor()
                .spawn(async move { std::fs::write(&path, bytes) })
                .await;
            if let Err(err) = wrote {
                let _ = sender.send(SessionEvent::Error(ref_core::i18n::trf(
                    "Could not save file: {error}",
                    &[("error", &err.to_string())],
                )));
            }
        })
        .detach();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        let receiver = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(path))) = receiver.await else {
                return;
            };
            remember.file(slot, &path);
            let wrote = cx
                .background_executor()
                .spawn(async move { std::fs::write(&path, bytes) })
                .await;
            if let Err(err) = wrote {
                let _ = sender.send(SessionEvent::Error(ref_core::i18n::trf(
                    "Could not save file: {error}",
                    &[("error", &err.to_string())],
                )));
            }
        })
        .detach();
    }
}

/// Hide all visible MiRef windows via `platform::hide_all_for_capture`, run the region capture
/// off-thread, restore all windows, and deliver `Event::CapturedRegion` to `sender` (app-scoped,
/// never bound to the invoking window surviving).
pub(crate) fn capture_region_for_session(
    window: &Window,
    sender: SessionSender,
    cx: &mut App,
) {
    use std::sync::atomic::AtomicBool;
    static CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(false);
    struct CaptureLease;
    impl Drop for CaptureLease {
        fn drop(&mut self) {
            CAPTURE_ACTIVE.store(false, Ordering::Release);
        }
    }

    if CAPTURE_ACTIVE.swap(true, Ordering::AcqRel) {
        return;
    }
    let lease = CaptureLease;
    let hidden = match platform::hide_all_for_capture(window, cx) {
        Ok(hidden) => hidden,
        Err(error) => {
            drop(lease);
            let _ = sender.send(SessionEvent::Error(error));
            return;
        }
    };
    let (tx, rx) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new().name("miref-capture".into()).spawn(move || {
        let _ = tx.try_send(platform::capture_screen_region());
    });
    cx.spawn(async move |cx| {
        let outcome = match spawned {
            Ok(_) => rx.recv().await.unwrap_or_else(|_| {
                Err(ref_core::i18n::tr("Screen capture failed.").into_owned())
            }),
            Err(err) => Err(ref_core::i18n::trf(
                "Could not start screen capture: {error}",
                &[("error", &err.to_string())],
            )),
        };
        let _ = cx.update(|app| {
            platform::restore_all_after_capture(app, hidden);
            drop(lease);
        });
        let _ = sender.send(SessionEvent::Core(Event::CapturedRegion(outcome)));
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::CanvasTarget;
    use ref_canvas::{Board, Bounds};
    use ref_core::access::{AccessBody, Member, Role, SignedAccess};
    use ref_core::tool::{Tool, place};
    use ref_core::{Core, Device, Platform, Store};
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct MemStore(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);

    impl Store for MemStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.borrow().get(name).cloned()
        }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.borrow_mut().insert(name.into(), bytes.into());
            Ok(())
        }
        fn remove(&self, name: &str) -> std::io::Result<()> {
            self.0.borrow_mut().remove(name);
            Ok(())
        }
    }

    struct TestDevice;
    impl Device for TestDevice {
        fn now_ms(&self) -> u64 { 10_000 }
        fn node_id(&self) -> String { ref_sync::node_id_from_key(&[5; 32]) }
        fn sign(&self, bytes: &[u8]) -> String { ref_sync::sign_with_key(&[5; 32], bytes) }
        fn machine_name(&self) -> String { "delivery-test".into() }
        fn process_id(&self) -> u32 { 77 }
    }

    #[derive(Default)]
    struct NullCanvas;
    impl CanvasTarget for NullCanvas {
        fn bounds(&self, _: Bounds) {}
        fn board(&self, _: Board) {}
        fn frame(&self, _: Vec<u8>) {}
    }

    fn peer_editor_node() -> String { ref_sync::node_id_from_key(&[6; 32]) }

    fn shared_session(session_id: u64) -> (BoardSession, MemStore, String) {
        let store = MemStore::default();
        let mut core = Core::new(Box::new(store.clone()), session_id);
        core.set_platform(Platform::Mac);
        core.set_device(Box::new(TestDevice));
        let mut note = place(Tool::Note, [100., 100.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "Initial".into();
        ref_core::library::create_fixture(&mut core, "Delivery Board", vec![note]);
        let board_id = core.board_id().unwrap().to_owned();

        // Authorize owner + remote editor and host sync so ticks emit presence, local edits emit
        // `net::Out::Doc`, and incoming `net::In::DocUpdate` from the editor applies.
        let node = TestDevice.node_id();
        let body = AccessBody {
            board: board_id.clone(),
            owner_node: node.clone(),
            rev: 1,
            members: vec![
                Member {
                    email: "owner@example.test".into(),
                    name: "Owner".into(),
                    role: Role::Owner,
                    nodes: vec![node],
                    picture: String::new(),
                    expires_ms: None,
                    sub: String::new(),
                },
                Member {
                    email: "peer@example.test".into(),
                    name: "Peer".into(),
                    role: Role::Editor,
                    nodes: vec![peer_editor_node()],
                    picture: String::new(),
                    expires_ms: None,
                    sub: String::new(),
                },
            ],
            ..Default::default()
        };
        let mut payload = b"miref-board-access-v1\0".to_vec();
        payload.extend(serde_json::to_vec(&body).unwrap());
        let record = SignedAccess { signature: TestDevice.sign(&payload), body };
        store
            .write(&format!("access/{board_id}.json"), &serde_json::to_vec(&record).unwrap())
            .unwrap();
        let _ = ref_core::sync::host(&mut core, &board_id);
        // Simulate a connected peer so `send_pending()` emits doc updates.
        let state = core.ui_state(false, false);
        let _ = core.dispatch(
            Event::Net(net::In::PeerUp {
                board: board_id.clone(),
                node: peer_editor_node(),
                user: net::PeerUser {
                    name: "Peer".into(),
                    email: "peer@example.test".into(),
                    color: "#102030".into(),
                    picture: String::new(),
                },
            }),
            &state,
        );
        let mut session = BoardSession::init(core, session_id);
        let bounds = Bounds { width: 800., height: 600., dpr: 2. };
        session.mount(Some(&NullCanvas), PathBuf::from("boards"), bounds, &state);
        (session, store, board_id)
    }

    #[test]
    fn hidden_tab_ticks_and_send_gap_survive_tear_off_and_route_window_effects_to_new_host() {
        let mut ws = crate::workspace::Workspace::<()>::new();
        let win_a = ws.create_window();
        let win_b = ws.create_window();

        let (mut session, _store, board_id) = shared_session(11);
        let sid = session.id();
        let mut hub: DeliveryHub<WindowId> = DeliveryHub::new();
        let sender = hub.register(sid, session.generation, Some(win_a), true);
        let root = PathBuf::from("/tmp/lib");
        let t0 = Instant::now();

        // First edit while mounted on win_a sends immediately.
        let editing = session.core.ui_state(false, true);
        session.core.dispatch(Event::TextStart, &editing);
        session.core.dispatch(Event::Text("n1".into(), "Edit 1".into()), &editing);
        session.core.dispatch(Event::TextEnd, &editing);
        let first_flush = flush_pending_edits::<WindowId>(&mut session, t0, SEND_GAP);
        assert!(
            first_flush.background.iter().any(|e| matches!(e, BackgroundEffect::Net(_))),
            "first edit goes out immediately: {first_flush:?}"
        );
        assert!(first_flush.arm_send_timer.is_none());

        // Second edit within SEND_GAP arms a session-addressed timer.
        session.core.dispatch(Event::TextStart, &editing);
        session.core.dispatch(Event::Text("n1".into(), "Edit 2".into()), &editing);
        session.core.dispatch(Event::TextEnd, &editing);
        let second_flush =
            flush_pending_edits::<WindowId>(&mut session, t0 + Duration::from_millis(10), SEND_GAP);
        assert_eq!(second_flush.arm_send_timer, Some(Duration::from_millis(40)));
        assert!(second_flush.background.is_empty());

        // Hide / detach from win_a (mid tear-off): session is unmounted, owner is None.
        let state = session.core.ui_state(false, false);
        session.unmount(&state);
        hub.set_owner(sid, None, false);
        session.dirty_view = false; // clear to verify hidden events re-mark it

        // 1 s tick arrives while hidden: emits presence (background) without touching any window!
        hub.broadcast_tick();
        let drained = hub.drain_for_session(&session, None);
        assert_eq!(drained.len(), 1);
        let tick_res = deliver_event(
            &mut session,
            sender.stamp(),
            drained.into_iter().next().unwrap(),
            hub.owner(sid),
            &root,
            t0 + Duration::from_millis(20),
        );
        match tick_res {
            DeliveryResult::Delivered { routed, .. } => {
                assert!(
                    routed.background.iter().any(|e| matches!(
                        e,
                        BackgroundEffect::Net(net::Out::Presence { board, .. }) if board == &board_id
                    )),
                    "hidden session still emits sync presence on tick: {routed:?}"
                );
                assert!(routed.window.is_none(), "hidden session emits no window effects");
            }
            other => panic!("expected Delivered, got {other:?}"),
        }

        // Hidden error/view update marks dirty_view without routing to win_a.
        assert!(sender.send(SessionEvent::Error("sync notice".into())));
        let drained = hub.drain_for_session(&session, None);
        let err_res = deliver_event(
            &mut session,
            sender.stamp(),
            drained.into_iter().next().unwrap(),
            hub.owner(sid),
            &root,
            t0 + Duration::from_millis(30),
        );
        assert!(matches!(err_res, DeliveryResult::Delivered { routed, .. } if routed.window.is_none()));
        assert!(session.dirty_view, "hidden session marks dirty_view");

        // Hidden incoming `net::In::DocUpdate` applies to the live Core while unmounted, marks
        // dirty_view with zero window effects, and renders when mounted on `win_b`.
        session.dirty_view = false;
        let snapshot_bytes = session.core.board().unwrap().snapshot().unwrap();
        let mut remote_board = ref_core::doc::Board::from_snapshot(&snapshot_bytes, 999).unwrap();
        let mut remote_note = place(Tool::Note, [320., 220.], 1., 2).unwrap();
        remote_note.id = "remote-n2".into();
        remote_note.text = "Synced while hidden".into();
        let _ = remote_board.commit(ref_editor::Command::Put { items: vec![remote_note] });
        let update_bytes = remote_board.snapshot().unwrap();
        assert!(sender.send(SessionEvent::Core(Event::Net(net::In::DocUpdate {
            board: board_id.clone(),
            node: peer_editor_node(),
            bytes: update_bytes,
        }))));
        let drained = hub.drain_for_session(&session, None);
        assert_eq!(drained.len(), 1);
        let doc_res = deliver_event(
            &mut session,
            sender.stamp(),
            drained.into_iter().next().unwrap(),
            hub.owner(sid),
            &root,
            t0 + Duration::from_millis(35),
        );
        assert!(
            matches!(doc_res, DeliveryResult::Delivered { routed, .. } if routed.window.is_none()),
            "hidden incoming DocUpdate emits no window effects"
        );
        assert!(session.dirty_view, "hidden incoming DocUpdate marks dirty_view");
        assert_eq!(
            session.core.board().unwrap().get("remote-n2").map(|n| n.text.as_str()),
            Some("Synced while hidden"),
            "hidden session applied incoming remote DocUpdate"
        );

        // Now test SEND_GAP across tear-off without an intervening Tick consuming the edit:
        // First edit sends immediately at t1, second edit at t1 + 10ms arms SEND_GAP, then tear off to win_b.
        let t1 = t0 + Duration::from_secs(2);
        session.core.dispatch(Event::TextStart, &editing);
        session.core.dispatch(Event::Text("n1".into(), "Edit 3".into()), &editing);
        session.core.dispatch(Event::TextEnd, &editing);
        let flush3 = flush_pending_edits::<WindowId>(&mut session, t1, SEND_GAP);
        assert!(flush3.background.iter().any(|e| matches!(e, BackgroundEffect::Net(_))));

        session.core.dispatch(Event::TextStart, &editing);
        session.core.dispatch(Event::Text("n1".into(), "Edit 4".into()), &editing);
        session.core.dispatch(Event::TextEnd, &editing);
        let flush4 =
            flush_pending_edits::<WindowId>(&mut session, t1 + Duration::from_millis(10), SEND_GAP);
        assert_eq!(flush4.arm_send_timer, Some(Duration::from_millis(40)));
        assert!(flush4.background.is_empty());

        // Tear-off completes: session mounts on win_b (generation unchanged!) and keeps the
        // remote edit received while hidden.
        let bounds = Bounds { width: 900., height: 700., dpr: 2. };
        session.mount(Some(&NullCanvas), PathBuf::from("boards"), bounds, &state);
        hub.set_owner(sid, Some(win_b), true);
        assert!(!session.dirty_view, "mounting on win_b clears dirty_view");
        assert_eq!(
            session.core.board().unwrap().get("remote-n2").map(|n| n.text.as_str()),
            Some("Synced while hidden"),
            "remote edit received while hidden survives tear-off mount onto win_b"
        );

        // Armed SEND_GAP timer fires AFTER tear-off: delivers to the same session and sends Edit 4!
        assert!(sender.send(SessionEvent::SendGapElapsed));
        let drained = hub.drain_for_session(&session, None);
        let gap_res = deliver_event(
            &mut session,
            sender.stamp(),
            drained.into_iter().next().unwrap(),
            hub.owner(sid),
            &root,
            t1 + SEND_GAP + Duration::from_millis(5),
        );
        match gap_res {
            DeliveryResult::Delivered { routed, .. } => {
                assert!(
                    routed.background.iter().any(|e| matches!(e, BackgroundEffect::Net(_))),
                    "SEND_GAP timer flushes Edit 4 after tear-off: {routed:?}"
                );
            }
            other => panic!("expected Delivered, got {other:?}"),
        }

        // Window-only effect now routes to win_b (the CURRENT host), never win_a!
        assert!(sender.send(SessionEvent::Error("toast on new window".into())));
        let drained = hub.drain_for_session(&session, None);
        let win_res = deliver_event(
            &mut session,
            sender.stamp(),
            drained.into_iter().next().unwrap(),
            hub.owner(sid),
            &root,
            t0 + Duration::from_millis(100),
        );
        match win_res {
            DeliveryResult::Delivered { routed, .. } => {
                assert_eq!(routed.window.as_ref().map(|(w, _)| *w), Some(win_b));
            }
            other => panic!("expected Delivered, got {other:?}"),
        }
    }

    #[test]
    fn broker_subscription_survives_hide_and_tear_off_and_unsubscribes_on_close() {
        let tmp = tempfile::tempdir().unwrap();
        let lib_root = Arc::new(std::sync::RwLock::new(tmp.path().to_path_buf()));
        let broker = Broker::new(tmp.path(), lib_root);
        let mut ws = crate::workspace::Workspace::<()>::new();
        let win_a = ws.create_window();
        let win_b = ws.create_window();

        let (mut session, _, _) = shared_session(33);
        let sid = session.id();
        let mut hub: DeliveryHub<WindowId> = DeliveryHub::new();
        let sender = hub.register_with_broker(&broker, sid, session.generation, Some(win_a), true);

        // Hide and then move to win_b without touching broker subscription or session generation.
        let state = session.core.ui_state(false, false);
        session.unmount(&state);
        hub.set_owner(sid, None, false);
        session.mount(Some(&NullCanvas), PathBuf::from("boards"), Bounds { width: 800., height: 600., dpr: 2. }, &state);
        hub.set_owner(sid, Some(win_b), true);

        // Sender still delivers and wakes the app-scoped wake channel under the same session_id.
        assert!(sender.send(SessionEvent::Tick));
        assert_eq!(hub.wake_receiver().try_recv().ok(), Some(sid));
        let drained = hub.drain_for_session(&session, Some(&broker));
        // The shell also names the lead core when the subscription is made.
        assert_eq!(drained.len(), 2);
        assert!(drained.iter().any(|event| matches!(event, SessionEvent::Tick)));
        assert!(
            drained.iter().any(|event| matches!(
                event,
                SessionEvent::Core(Event::Account(hub::In::Role { lead: true, .. }))
            )),
        );

        // Unregistering closes the session's broker subscription and drops future sends.
        session.close_final();
        hub.unregister(sid, Some(&broker));
        assert!(!sender.send(SessionEvent::Tick));
    }

    #[test]
    fn stale_generation_and_stale_binding_gen_callbacks_are_dropped() {
        let mut ws = crate::workspace::Workspace::<()>::new();
        let win_a = ws.create_window();
        let (mut session, _store, _board_id) = shared_session(22);
        let mut hub: DeliveryHub<WindowId> = DeliveryHub::new();
        let old_sender = hub.register(session.id(), session.generation, Some(win_a), true);
        let root = PathBuf::from("/tmp/lib");
        let now = Instant::now();

        // Stale MediaProgress from an earlier binding_gen or binding_gen == 0 is dropped.
        let stale_gen = session.binding_gen.wrapping_sub(1).max(99);
        for bad_gen in [stale_gen, 0] {
            let media_res = deliver_event(
                &mut session,
                old_sender.stamp(),
                SessionEvent::MediaProgress {
                    binding_gen: bad_gen,
                    node_id: "16".into(),
                    playing: true,
                    time: 3.5,
                    duration: 10.0,
                },
                Some(win_a),
                &root,
                now,
            );
            assert!(matches!(media_res, DeliveryResult::DroppedStaleBinding));
        }

        // Unmounting rejects in-flight MediaProgress even with the previously active binding_gen.
        let active_gen = session.binding_gen;
        let state = session.core.ui_state(false, false);
        session.unmount(&state);
        let unmounted_media = deliver_event::<WindowId>(
            &mut session,
            old_sender.stamp(),
            SessionEvent::MediaProgress {
                binding_gen: active_gen,
                node_id: "16".into(),
                playing: true,
                time: 4.0,
                duration: 10.0,
            },
            None,
            &root,
            now,
        );
        assert!(matches!(unmounted_media, DeliveryResult::DroppedStaleBinding));

        // Closing or replacing the session bumps generation: invalidate drains ALL stale envelopes
        // (even those queued behind a new-generation envelope), keeps new-generation envelopes in
        // FIFO order, and disconnects old senders so they stop waking `wake_tx`.
        let new_gen = session.invalidate_generation();
        let next_stamp = SessionStamp::new(session.id(), new_gen);
        // Simulate an interleaved queue before invalidate: [stale_1, new_1, stale_2, new_2].
        assert!(old_sender.send(SessionEvent::Error("stale-1".into())));
        let slot_tx = hub.sessions.get(&session.id()).unwrap().tx.clone();
        let _ = slot_tx.send(SessionEnvelope {
            stamp: next_stamp,
            event: SessionEvent::Error("new-1".into()),
        });
        assert!(old_sender.send(SessionEvent::Error("stale-2".into())));
        let _ = slot_tx.send(SessionEnvelope {
            stamp: next_stamp,
            event: SessionEvent::Error("new-2".into()),
        });
        while hub.wake_receiver().try_recv().is_ok() {}

        hub.invalidate(session.id(), new_gen);

        // Old-generation sender is disconnected immediately and never wakes `wake_tx`.
        assert!(!old_sender.send(SessionEvent::Tick));
        assert!(!old_sender.send(SessionEvent::SendGapElapsed));
        assert!(!old_sender.send(SessionEvent::Error("stale error".into())));
        assert!(hub.wake_receiver().try_recv().is_err(), "disconnected old sender never wakes hub");

        // Only the two new-generation events survive, in exact FIFO order.
        let drained = hub.drain_for_session(&session, None);
        let messages: Vec<String> = drained
            .into_iter()
            .filter_map(|ev| match ev {
                SessionEvent::Error(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(messages, vec!["new-1".to_owned(), "new-2".to_owned()]);

        // A freshly obtained sender for the new generation delivers normally.
        let fresh_sender = hub.sender(session.id()).unwrap();
        assert_eq!(fresh_sender.stamp(), next_stamp);
        assert!(fresh_sender.send(SessionEvent::Tick));
        assert_eq!(hub.wake_receiver().try_recv().ok(), Some(session.id()));
        assert_eq!(hub.drain_for_session(&session, None).len(), 1);

        let direct = deliver_event(
            &mut session,
            old_sender.stamp(),
            SessionEvent::Error("direct stale".into()),
            Some(win_a),
            &root,
            now,
        );
        assert!(matches!(direct, DeliveryResult::DroppedStale));
    }

    #[test]
    fn deliver_event_surfaces_avatar_invalidation_and_editing_table_transitions() {
        let mut ws = crate::workspace::Workspace::<()>::new();
        let win_a = ws.create_window();
        let (mut session, _store, _board_id) = shared_session(44);
        let stamp = session.stamp();
        let root = PathBuf::from("/tmp/lib");
        let now = Instant::now();

        // 1. Event::AvatarCached with a disk path emits DeliveryFollowUp::InvalidateAvatar.
        let res = deliver_event(
            &mut session,
            stamp,
            SessionEvent::Core(Event::AvatarCached {
                url: "https://lh3.googleusercontent.com/a/test".into(),
                path: Some("/tmp/avatars/abc.img".into()),
            }),
            Some(win_a),
            &root,
            now,
        );
        match res {
            DeliveryResult::Delivered { follow_up, .. } => {
                assert!(
                    follow_up.iter().any(|f| matches!(
                        f,
                        DeliveryFollowUp::InvalidateAvatar(p) if p == "/tmp/avatars/abc.img"
                    )),
                    "expected InvalidateAvatar follow-up, got {follow_up:?}"
                );
            }
            other => panic!("expected Delivered, got {other:?}"),
        }

        // 2. Entering/leaving editing_table emits WindowEffect::Items for the table node ID.
        let mut table_node = place(Tool::Table, [200., 200.], 1., 1).unwrap();
        table_node.id = "tbl-1".into();
        let mut tbl_core = Core::new(Box::new(MemStore::default()), 45);
        tbl_core.set_platform(Platform::Mac);
        tbl_core.set_device(Box::new(TestDevice));
        ref_core::library::create_fixture(&mut tbl_core, "Table Board", vec![table_node]);
        let mut tbl_session = BoardSession::init(tbl_core, 45);
        let tbl_state = tbl_session.core.ui_state(false, false);
        tbl_session.mount(
            Some(&NullCanvas),
            PathBuf::from("boards"),
            Bounds { width: 800., height: 600., dpr: 2. },
            &tbl_state,
        );
        let tbl_stamp = tbl_session.stamp();
        let tbl = tbl_session.core.board().unwrap().get("tbl-1").unwrap().clone();
        let center = tbl_session
            .core
            .camera()
            .to_screen([tbl.x + tbl.width / 2., tbl.y + tbl.height / 2.]);
        let ptr = ref_core::gesture::Pointer {
            at: center,
            button: ref_core::gesture::Button::Left,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks: 2,
            space: false, held: None,
            pressure: None,
        };
        let enter = deliver_event(
            &mut tbl_session,
            tbl_stamp,
            SessionEvent::Core(Event::PointerDown(ptr)),
            Some(win_a),
            &root,
            now,
        );
        assert_eq!(tbl_session.core.editing_table(), Some("tbl-1"));
        match enter {
            DeliveryResult::Delivered { routed, .. } => {
                let has_table_item = routed.window.as_ref().is_some_and(|(w, effs)| {
                    *w == win_a
                        && effs.iter().any(|e| {
                            matches!(e, WindowEffect::Items { changed, .. } if changed.iter().any(|id| id == "tbl-1"))
                        })
                });
                assert!(has_table_item, "editing_table transition must emit WindowEffect::Items: {routed:?}");
            }
            other => panic!("expected Delivered, got {other:?}"),
        }
    }

    #[test]
    fn save_external_pur_becomes_a_write_job_only_for_external_pur_sessions() {
        let (mut session, _store, _) = shared_session(31);
        let routed = route_effects::<u8>(&mut session, vec![Effect::SaveExternalPur], None, Instant::now(), false);
        assert!(routed.background.is_empty(), "library boards autosave: {routed:?}");

        let dir = tempfile::tempdir().unwrap();
        session.set_external_pur(Some(dir.path().join("Board.pur")));
        let routed = route_effects::<u8>(&mut session, vec![Effect::SaveExternalPur], None, Instant::now(), false);
        match routed.background.as_slice() {
            [BackgroundEffect::SaveExternalPur(job)] => assert_eq!(job.path, dir.path().join("Board.pur")),
            other => panic!("expected one write job, got {other:?}"),
        }
    }
}
