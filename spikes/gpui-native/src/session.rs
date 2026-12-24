//! Durable board session: one initialized `Core`, undo, selection, camera and sync membership.
//!
//! A [`BoardSession`] is everything a board keeps while it is open, independent of the window that
//! presents it: the core (document, undo, selection, camera, panels and sync membership), the frame
//! builder, the ordered drop queue, the send throttle and the session/binding generations.
//!
//! Presenting a session is window-bound and lives in `Studio`: the native canvas surface and its
//! RAII guard, the `ref_canvas` renderer, the composed-text box, the UI inputs and focus. Binding
//! and unbinding that presentation goes through [`BoardSession::mount`] / [`BoardSession::unmount`],
//! and closing the session for good goes through [`BoardSession::close_final`], so moving a tab or a
//! window never rebuilds the board, re-runs `FitAll`, saves it, closes it or leaves sync.
//!
//! Wave 3 adds session-addressed delivery (`tabs-service-delivery`) and Wave 5 adds cross-board
//! item drag hand-off (`tabs-item-drag`).

use crate::drop_order::DropOrder;
use crate::services;
use crate::services::delivery::SessionStamp;
use ref_canvas::{Board, Bounds, Renderer};
use ref_core::{Effect, Event, action::Action};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What a submitted drop produced, applied in submission order (legacy single-window path).
///
/// The queue outlives any window: a drop whose worker finishes while the board is hidden is still
/// applied by the session that submitted it, in submission order.
#[allow(dead_code)]
#[derive(Debug)]
pub(crate) enum DropOutcome {
    /// Resolved by a worker: prime its metadata, then apply its entries.
    Resolved {
        target: services::DropTarget,
        primed: Vec<ref_core::library::PrimedMedia>,
        drop: ref_core::drop::ResolvedDrop,
    },
    /// No worker could run: apply the payload through the ordinary drop path.
    Sync(ref_core::drop::DropPayload),
    /// Nothing to apply (the worker unwound; the user was already told).
    None,
}

/// Unified submission-order outcome for both OS drops and cross-board selection transfers.
#[allow(dead_code)]
#[derive(Debug)]
pub(crate) enum OrderedDrop {
    /// OS drop or paste resolved off-thread.
    Resolved {
        target: services::DropTarget,
        primed: Vec<ref_core::library::PrimedMedia>,
        drop: ref_core::drop::ResolvedDrop,
    },
    /// OS drop fallback when a worker could not start.
    Sync(ref_core::drop::DropPayload),
    /// Cross-board selection transfer whose blobs were staged and verified off-thread.
    Transfer(services::transfer::PreparedTransfer),
    /// Cross-board selection transfer that failed off-thread; surfaces its error in drop order.
    TransferFailed { message: String },
    /// Failed/empty OS drop placeholder that unblocks later submissions.
    None,
}

/// Canvas operations needed to present a session.
pub(crate) trait CanvasTarget {
    fn bounds(&self, bounds: Bounds);
    fn board(&self, board: Board);
    fn frame(&self, bytes: Vec<u8>);
}

impl CanvasTarget for Renderer {
    fn bounds(&self, bounds: Bounds) { Renderer::bounds(self, bounds); }
    fn board(&self, board: Board) { Renderer::board(self, board); }
    fn frame(&self, bytes: Vec<u8>) { let _ = Renderer::frame(self, bytes); }
}

/// Whether a local edit may go out now, later from the armed timer, or not at all this round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SendSlot {
    /// Send now; call [`BoardSession::mark_sent`] once something was actually sent.
    Now,
    /// An edit is already waiting for the timer: this batch joins it.
    Waiting,
    /// Send from a timer after the given delay.
    After(Duration),
}

/// One live board: a `Core` plus the state that must survive moving it to another window.
pub(crate) struct BoardSession {
    /// The one initialized board core this session owns (document, undo, selection, camera, sync).
    pub(crate) core: ref_core::Core,
    /// Builds the canvas frames for this board (marquee, extent and content caches).
    pub(crate) scene: ref_scene::SceneBuilder,
    /// Drops submitted for off-thread preparation, applied in submission order (legacy path).
    pub(crate) drops: DropOrder<DropOutcome>,
    /// Unified ordered queue for session-addressed OS drops and cross-board transfers.
    #[allow(dead_code)]
    pub(crate) ordered_drops: DropOrder<OrderedDrop>,
    /// Process-local session identity, the `.lock` owner (`BoardLock.session_id`).
    ///
    /// `0` is the "unset"/staged value; the workspace registry allocates the real identity.
    pub(crate) session_id: u64,
    /// Generation of this session instance. Closing or replacing the session bumps it, so a stale
    /// async completion can be dropped instead of landing on a newer session.
    pub(crate) generation: u64,
    /// Renderer binding generation, incremented on every mount.
    pub(crate) binding_gen: u64,
    /// Last verified path map sent to the current renderer.
    canvas_paths: RefCell<Arc<BTreeMap<String, PathBuf>>>,
    /// The first-view `FitAll` already ran for this board; a remount must not run it again.
    pub(crate) fitted: bool,
    /// A full scene (not only a view) was sent to the renderer currently bound.
    pub(crate) sent: bool,
    /// Whether a `WindowHost` currently presents this session.
    pub(crate) mounted: bool,
    /// View effects arrived while no window was bound; the next mount rebuilds the full scene.
    pub(crate) dirty_view: bool,
    /// A focus-toggle camera animation was running at the last frame (one more frame settles it).
    pub(crate) view_anim: bool,
    /// The window was active at the last render; the OS reduced-motion setting is re-read on activation.
    pub(crate) motion_active: bool,
    /// `Effect::BoardChanged` arrived while hidden; the next mount must clear and rebind cleanly.
    pub(crate) pending_board_changed: bool,
    /// Maps renderer media node IDs to core item IDs for the current `binding_gen`.
    media_aliases: HashMap<String, String>,
    /// When `send_edits` last sent, and whether a timer will send what came in since (`SEND_GAP`).
    pub(crate) last_send: Option<Instant>,
    pub(crate) send_timer: bool,
    /// Whether desktop tab-strip chrome is enabled for this session (`Studio::tabs_enabled()`).
    pub(crate) tabs_chrome_enabled: bool,
    /// The session reached [`Self::close_final`]; its board has been released exactly once.
    closed: bool,
    /// The external PureRef file this board was opened from (`#106`, `#107`). Periodic save and the unsaved
    /// prompt write it back; library boards (`None`) already autosave and ignore `Effect::SaveExternalPur`.
    pub(crate) external_pur_path: Option<PathBuf>,
    /// External `.pur` path queued for an in-flight open/import; promoted on `BoardChanged`, dropped on cancel.
    pending_external_pur: Option<PathBuf>,
}

/// One external `.pur` write: the bytes are built on the UI thread, written off-thread by [`PurSaveJob::write`].
/// Serialized per target path and ordered by monotonic `seq` so concurrent periodic and close saves
/// never race on `.bak` and an older snapshot never overwrites a newer one on disk.
#[derive(Debug)]
pub(crate) struct PurSaveJob {
    pub(crate) path: PathBuf,
    pub(crate) bytes: Vec<u8>,
    pub(crate) mark: Option<String>,
    seq: u64,
}

fn next_pur_save_seq() -> u64 {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn pur_path_lock(path: &std::path::Path) -> std::sync::Arc<std::sync::Mutex<u64>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<u64>>>>> = OnceLock::new();
    let key = match (path.parent().and_then(|p| p.canonicalize().ok()), path.file_name()) {
        (Some(dir), Some(name)) => dir.join(name),
        _ => path.to_path_buf(),
    };
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(0))).clone()
}

impl PurSaveJob {
    /// Atomic replace (`.miref-save-*` sibling, `sync_all`, `.bak`, rename): a failed write keeps the old file.
    /// Serializes writes per path and skips stale snapshots superseded by a newer completed write.
    pub(crate) fn write(&self) -> Result<(), String> {
        let lock = pur_path_lock(&self.path);
        let mut last_written = lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.seq > 0 && self.seq <= *last_written {
            return Ok(());
        }
        ref_pur::write_atomic(&self.path, &self.bytes).map_err(|e| {
            ref_core::i18n::trf("Could not save {name}: {error}", &[
                ("name", &self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                ("error", &format!("{e:#}")),
            ])
        })?;
        if self.seq > *last_written {
            *last_written = self.seq;
        }
        Ok(())
    }
}

impl BoardSession {
    /// Initialize a durable session around one prepared `Core`.
    ///
    /// Building the core (store, device, capabilities, initial source) stays with the caller; the
    /// session owns it from here on and is the only thing that closes it.
    pub(crate) fn init(mut core: ref_core::Core, session_id: u64) -> Self {
        core.set_reduced_motion(crate::platform::reduced_motion());
        Self {
            core,
            scene: ref_scene::SceneBuilder::new([0., 0.], 2.),
            drops: DropOrder::default(),
            ordered_drops: DropOrder::default(),
            session_id,
            generation: 1,
            binding_gen: 0,
            canvas_paths: RefCell::default(),
            fitted: false,
            sent: false,
            mounted: false,
            dirty_view: false,
            view_anim: false,
            motion_active: false,
            pending_board_changed: false,
            media_aliases: HashMap::new(),
            last_send: None,
            send_timer: false,
            tabs_chrome_enabled: false,
            closed: false,
            external_pur_path: None,
            pending_external_pur: None,
        }
    }

    /// Record (or clear) the external `.pur` file this board was opened from.
    pub(crate) fn set_external_pur(&mut self, path: Option<PathBuf>) {
        let is_pur = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pur"));
        self.external_pur_path = path.filter(is_pur);
    }

    /// Queue an external `.pur` origin before dispatching an open/import; promoted on board change.
    pub(crate) fn begin_external_pur_open(&mut self, path: Option<PathBuf>) {
        let is_pur = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pur"));
        self.pending_external_pur = path.filter(is_pur);
    }

    /// Apply any queued external `.pur` origin when a new board becomes active (clearing it for non-`.pur` opens).
    pub(crate) fn commit_board_change_external_pur(&mut self) {
        self.external_pur_path = self.pending_external_pur.take();
    }

    /// Drop a queued external `.pur` origin when an async import fails or is cancelled, keeping the old board's path.
    pub(crate) fn cancel_external_pur_open(&mut self) {
        self.pending_external_pur = None;
    }

    /// `Effect::SaveExternalPur`: the `.pur` bytes to write for an external file, or `None` for a library
    /// board (ignored) or when the export fails (the error is pushed to the toast stack, the old file stays).
    pub(crate) fn external_pur_save_job(&mut self) -> Option<PurSaveJob> {
        let path = self.external_pur_path.clone()?;
        let mut backup = path.as_os_str().to_os_string();
        backup.push(".bak");
        if let Err(error) = self.core.check_export_destinations(&[path.clone(), PathBuf::from(backup)]) {
            self.core.push_error(error.to_string(), "");
            return None;
        }
        let effects = ref_core::library::export_pur(&mut self.core);
        let mut bytes = None;
        for effect in effects {
            match effect {
                Effect::SaveFile { bytes: b, .. } => bytes = Some(b),
                Effect::Error(message) => {
                    crate::log_sink::write(&format!("error: {message}"));
                    self.core.push_error(message, "");
                    return None;
                }
                // Simplification notices were already shown once by the periodic save warning.
                _ => {}
            }
        }
        let mark = ref_core::library::scene_save_mark(&self.core);
        Some(PurSaveJob { path, bytes: bytes?, mark, seq: next_pur_save_seq() })
    }

    /// The periodic `.pur` save tick (`periodicSave`, `#106`); only external `.pur` boards take part.
    pub(crate) fn periodic_save_tick(&mut self, now_ms: u64) -> Vec<Effect> {
        if self.external_pur_path.is_none() {
            return Vec::new();
        }
        ref_core::library::tick_periodic_save(&mut self.core, now_ms)
    }

    #[allow(dead_code)] // Called from main.rs glue (v2-desktop-cli-ini-log Summary).
    /// Ask before closing (`#107`): external `.pur` scenes go through `Event::CloseRequested`, whose
    /// effects come back (`Some(vec![])` = close now). `None` = no prompt applies (library boards autosave).
    pub(crate) fn close_request(&mut self) -> Option<Vec<Effect>> {
        self.external_pur_path.as_ref()?;
        let state = self.core.ui_state(false, false);
        Some(self.core.dispatch(Event::CloseRequested, &state))
    }

    /// Identity of this session for status, delivery and `.lock` ownership.
    #[allow(dead_code)]
    pub(crate) fn id(&self) -> u64 {
        self.session_id
    }

    /// Generation-checked delivery address for this session.
    #[allow(dead_code)]
    pub(crate) fn stamp(&self) -> SessionStamp {
        SessionStamp::new(self.session_id, self.generation)
    }

    /// Whether `stamp` still addresses this live session instance.
    #[allow(dead_code)]
    pub(crate) fn matches_stamp(&self, stamp: SessionStamp) -> bool {
        !self.closed && self.session_id == stamp.session_id && self.generation == stamp.generation
    }

    /// Whether this session is currently presented in a `WindowHost`.
    #[allow(dead_code)]
    pub(crate) fn is_mounted(&self) -> bool {
        self.mounted
    }

    /// Bump the session generation (on board replacement) and clear pending ordered drops/aliases.
    #[allow(dead_code)]
    pub(crate) fn invalidate_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.drops.clear();
        self.ordered_drops.clear();
        self.media_aliases.clear();
        self.send_timer = false;
        self.generation
    }

    /// Record the renderer-node → core-item alias for the current `binding_gen`.
    #[allow(dead_code)]
    pub(crate) fn set_media_alias(&mut self, node: String, id: String) {
        self.media_aliases.insert(node, id);
    }

    /// Resolve a renderer `MediaProgress` callback if this session is mounted and `binding_gen`
    /// matches the active mount.
    ///
    /// Returns `None` while unmounted, when `binding_gen == 0`, or for stale callbacks from an
    /// earlier binding generation so a previously mounted tab's decode/playback progress can never
    /// mutate the current session or leak raw scene-node IDs after `unmount` clears `media_aliases`.
    #[allow(dead_code)]
    pub(crate) fn resolve_media_progress(&self, binding_gen: u64, node_id: &str) -> Option<String> {
        if !self.mounted || self.binding_gen == 0 || binding_gen != self.binding_gen {
            return None;
        }
        Some(self.media_aliases.get(node_id).cloned().unwrap_or_else(|| node_id.to_owned()))
    }

    /// Clear the armed `SEND_GAP` timer flag when the timer fires.
    #[allow(dead_code)]
    pub(crate) fn clear_send_timer(&mut self) {
        self.send_timer = false;
    }

    /// Consume whether `Effect::BoardChanged` arrived while this session was hidden.
    #[allow(dead_code)]
    pub(crate) fn take_pending_board_changed(&mut self) -> bool {
        std::mem::take(&mut self.pending_board_changed)
    }

    /// Apply a view/board state update while this session has no mounted window.
    #[allow(dead_code)]
    pub(crate) fn apply_hidden_view_effect(&mut self, effect: &Effect) {
        match effect {
            Effect::Items { .. } => {
                self.scene.forget_extent();
                self.dirty_view = true;
            }
            Effect::Marquee(rect) => {
                self.scene.marquee = *rect;
                self.dirty_view = true;
            }
            Effect::BoardChanged => {
                self.sent = false;
                self.pending_board_changed = true;
                self.dirty_view = true;
            }
            _ => {
                self.dirty_view = true;
            }
        }
    }

    /// Bind a fresh canvas at the destination window's current size and scale.
    pub(crate) fn mount(
        &mut self,
        canvas: Option<&impl CanvasTarget>,
        root: PathBuf,
        bounds: Bounds,
        state: &ref_core::action::State,
    ) -> Vec<Effect> {
        self.binding_gen = self.binding_gen.wrapping_add(1);
        self.sent = false;
        self.mounted = canvas.is_some();
        self.pending_board_changed = false;
        self.media_aliases.clear();
        let camera = self.core.camera();
        let mut effects = self.resize_canvas(bounds, state);
        if self.fitted && self.core.camera() != camera {
            self.core.set_camera(camera);
        }
        if bounds.width > 0. && bounds.height > 0. {
            effects.extend(self.fit_canvas_once(state));
        }

        if let Some(canvas) = canvas {
            canvas.bounds(bounds);
            canvas.board(self.canvas_board(root, self.binding_gen));
            if bounds.width > 0. && bounds.height > 0. {
                let frame = if self.core.board_visible() || self.core.waiting_for_access() {
                    self.frame_all()
                } else {
                    Some(self.clear_frame())
                };
                if let Some(frame) = frame {
                    canvas.frame(frame);
                    self.sent = self.core.board_visible() || self.core.waiting_for_access();
                    self.dirty_view = false;
                }
            }
        }
        effects
    }

    pub(crate) fn canvas_board(&self, root: PathBuf, binding_gen: u64) -> Board {
        let board = self.core.board_id().map(str::to_owned);
        let paths = ref_core::linked_images::display::source_paths(&self.core);
        let mut canvas_paths = self.canvas_paths.borrow_mut();
        if canvas_paths.as_ref() != paths {
            *canvas_paths = Arc::new(paths.clone());
        }
        Board { root, board: board.clone(), active: board, binding_gen, linked_paths: canvas_paths.clone() }
    }

    pub(crate) fn canvas_sources_changed(&self) -> bool {
        self.canvas_paths.borrow().as_ref() != ref_core::linked_images::display::source_paths(&self.core)
    }

    /// Whether the desktop tab strip currently occupies the top `TITLEBAR_H` row of this window.
    pub(crate) fn strip_visible(&self) -> bool {
        crate::shell::tab_strip::is_visible(self.tabs_chrome_enabled, self.core.modes().hides_chrome())
    }

    pub(crate) fn viewport_area(&self) -> [f64; 4] {
        self.viewport_area_for_size(self.scene.size)
    }

    /// Compute the canvas viewport rectangle for an explicit window `size` (used both for the
    /// mounted `scene.size` and for unmounted background-hydrated targets whose `scene.size` is
    /// still `[0, 0]`).
    pub(crate) fn viewport_area_for_size(&self, size: [f32; 2]) -> [f64; 4] {
        // Canvas-first: the canvas owns the whole window; chrome floats over it and never moves the camera.
        let [width, height] = size.map(f64::from);
        [0., 0., width.max(1.), height.max(1.)]
    }

    pub(crate) fn resize_canvas(&mut self, bounds: Bounds, state: &ref_core::action::State) -> Vec<Effect> {
        self.scene.size = [bounds.width as f32, bounds.height as f32];
        self.scene.dpr = bounds.dpr as f32;
        self.core.dispatch(Event::Viewport(self.viewport_area()), state)
    }

    pub(crate) fn fit_canvas_once(&mut self, state: &ref_core::action::State) -> Vec<Effect> {
        if self.fitted || !self.core.board_visible() {
            return Vec::new();
        }
        self.fitted = true;
        self.core.dispatch(Event::Run(Action::FitAll), state)
    }

    /// Cancel the outgoing window's previews and detach its presentation.
    pub(crate) fn unmount(&mut self, state: &ref_core::action::State) -> Vec<Effect> {
        let mut effects = self.core.dispatch(Event::PointerCancel, state);
        effects.extend(self.core.set_dragging_files(false, None));
        self.scene.marquee = None;
        self.scene.forget_extent();
        self.sent = false;
        self.mounted = false;
        self.media_aliases.clear();
        self.dirty_view = true;
        effects
    }

    /// Mark the view stale while the session is not presented (hidden tab, moved window).
    ///
    /// The next [`Self::mount`] clears this after presenting a full frame.
    #[allow(dead_code)]
    pub(crate) fn mark_dirty_view(&mut self) {
        self.dirty_view = true;
    }

    /// Close this session for good: one last tick, then release the board.
    ///
    /// Window close, app quit and `Studio`'s `Drop` all reach this, so it is idempotent: only the
    /// first call ticks, saves and releases the board (and bumps the generation to invalidate
    /// pending work). The returned board-scoped effects are routed by the process services.
    pub(crate) fn close_final(&mut self) -> Vec<Effect> {
        self.close(true)
    }

    /// Close a session skipped by update restart without ticking or saving its snapshot.
    ///
    /// A sharing-role viewer can hold the local file lock while carrying a dirty snapshot from an
    /// incoming sync update. Finalization releases the lock without writing to disk.
    pub(crate) fn close_skipped(&mut self) -> Vec<Effect> {
        self.close(false)
    }

    fn close(&mut self, flush_and_save: bool) -> Vec<Effect> {
        if self.closed {
            return Vec::new();
        }
        self.closed = true;
        self.generation = self.generation.wrapping_add(1);
        self.sent = false;
        self.mounted = false;
        self.drops.clear();
        self.ordered_drops.clear();
        self.media_aliases.clear();
        self.send_timer = false;
        if !flush_and_save {
            ref_core::library::release_open_board(&mut self.core);
            return Vec::new();
        }
        let state = self.core.ui_state(false, false);
        let mut effects = self.core.dispatch(Event::Tick, &state);
        let close_effects = ref_core::library::close_board(&mut self.core);
        for effect in &close_effects {
            match effect {
                Effect::Error(message) => self.core.push_error(message.clone(), ""),
                Effect::Notice(message) => self.core.push_notice(message.clone(), ""),
                _ => {}
            }
        }
        effects.extend(close_effects);
        effects
    }

    /// Whether [`Self::close_final`] already released this session.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether a local edit may go out now, or after the send throttle.
    ///
    /// Edits closer than `gap` go out together from one armed timer, so typing and wheel-scaling a
    /// crop do not send per event and do not wait for the next 1 s tick either.
    pub(crate) fn send_slot(&mut self, now: Instant, gap: Duration) -> SendSlot {
        let Some(last) = self.last_send else { return SendSlot::Now };
        let elapsed = now.duration_since(last);
        if elapsed >= gap {
            return SendSlot::Now;
        }
        if self.send_timer {
            SendSlot::Waiting
        } else {
            self.send_timer = true;
            SendSlot::After(gap - elapsed)
        }
    }

    /// Record that the effects of an edit batch went out at `now`.
    ///
    /// Clears any stale `send_timer` flag from an earlier interval so a subsequent edit within
    /// `SEND_GAP` of `now` arms a fresh timer instead of waiting forever on an expired one.
    pub(crate) fn mark_sent(&mut self, now: Instant) {
        self.last_send = Some(now);
        self.send_timer = false;
    }

    /// A view-only frame for the current camera.
    pub(crate) fn frame_view(&mut self) -> Vec<u8> {
        self.scene.view(&self.core)
    }

    /// The full item scene, or `None` when a visible board has no document.
    pub(crate) fn frame_all(&mut self) -> Option<Vec<u8>> {
        self.scene.all(&self.core)
    }

    /// One frame redrawing `ids`.
    pub(crate) fn frame_items(&mut self, ids: &[String]) -> Vec<u8> {
        self.scene.items(&self.core, ids)
    }

    /// An empty canvas frame for the current mode.
    pub(crate) fn clear_frame(&mut self) -> Vec<u8> {
        self.scene.clear(&self.core)
    }

    /// Whether the set of drawn items changed since the last full frame.
    pub(crate) fn ids_changed(&self) -> bool {
        self.scene.ids_changed(&self.core)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_core::action::Action;
    use ref_canvas::protocol::{self, Content, Op};
    use ref_core::access::{AccessBody, Member, Role, SignedAccess};
    use ref_core::camera::Camera;
    use ref_core::gesture::{Button, Pointer};
    use ref_core::net;
    use ref_core::tool::{Tool, place};
    use ref_core::{Core, Device, Platform, Store};
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;

    /// In-memory store that also counts writes, so a save (and therefore `close_board`) is visible.
    #[derive(Clone, Default)]
    struct MemStore(Rc<MemStoreFiles>);

    #[derive(Default)]
    struct MemStoreFiles {
        files: RefCell<BTreeMap<String, Vec<u8>>>,
        writes: Cell<usize>,
        fail_doc_writes: Cell<bool>,
    }

    impl MemStore {
        fn writes(&self) -> usize {
            self.0.writes.get()
        }

        fn set_fail_doc_writes(&self, fail: bool) {
            self.0.fail_doc_writes.set(fail);
        }
    }

    impl Store for MemStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.files.borrow().get(name).cloned()
        }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            if self.0.fail_doc_writes.get() && name.ends_with("/doc.loro") {
                return Err(std::io::Error::other("injected write failure"));
            }
            self.0.writes.set(self.0.writes.get() + 1);
            self.0.files.borrow_mut().insert(name.into(), bytes.into());
            Ok(())
        }
        fn remove(&self, name: &str) -> std::io::Result<()> {
            self.0.files.borrow_mut().remove(name);
            Ok(())
        }
    }

    struct TestDevice;

    impl Device for TestDevice {
        fn now_ms(&self) -> u64 { 1000 }
        fn node_id(&self) -> String { ref_sync::node_id_from_key(&[8; 32]) }
        fn sign(&self, bytes: &[u8]) -> String { ref_sync::sign_with_key(&[8; 32], bytes) }
        fn machine_name(&self) -> String { "session-test".into() }
        fn process_id(&self) -> u32 { 42 }
    }

    /// The camera the window's user left behind, distinct from anything `FitAll` produces.
    const MOVED_CAMERA: Camera = Camera { x: 640., y: -120., zoom: 1.75, flip_x: false };

    /// A board with one edited note, a selection, a known camera and one undo step.
    fn edited_session() -> (BoardSession, MemStore, String) {
        let store = MemStore::default();
        let mut core = Core::new(Box::new(store.clone()), 7);
        core.set_platform(Platform::Mac);
        core.set_device(Box::new(TestDevice));
        let mut note = place(Tool::Note, [220., 180.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "Before the move".into();
        ref_core::library::create_fixture(&mut core, "Session board", vec![note]);
        let board_id = core.board_id().expect("the fixture board opens").to_owned();

        // Composed text: every typed change reached the core before the window is unbound.
        let editing = core.ui_state(false, true);
        core.dispatch(Event::TextStart, &editing);
        core.dispatch(Event::Text("n1".into(), "Edited in the session".into()), &editing);
        core.dispatch(Event::TextEnd, &editing);

        let state = core.ui_state(false, false);
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &state);
        core.dispatch(Event::Run(Action::SelectAll), &state);
        core.set_camera(MOVED_CAMERA);
        assert_eq!(core.selection().len(), 1, "the note stays selected");
        assert!(core.board().is_some_and(|board| board.can_undo()), "the edit is undoable");
        (BoardSession::init(core, 9), store, board_id)
    }

    fn note_text(session: &BoardSession) -> Option<String> {
        session.core.board().and_then(|board| board.get("n1")).map(|note| note.text.clone())
    }

    const FIRST_BOUNDS: Bounds = Bounds { width: 800., height: 600., dpr: 2. };

    #[derive(Default)]
    struct RecordingCanvas(RefCell<Vec<CanvasOp>>);

    enum CanvasOp {
        Bounds(Bounds),
        Board(Board),
        Frame(protocol::Frame),
    }

    impl CanvasTarget for RecordingCanvas {
        fn bounds(&self, bounds: Bounds) { self.0.borrow_mut().push(CanvasOp::Bounds(bounds)); }
        fn board(&self, board: Board) { self.0.borrow_mut().push(CanvasOp::Board(board)); }
        fn frame(&self, bytes: Vec<u8>) {
            self.0.borrow_mut().push(CanvasOp::Frame(protocol::decode(&bytes).unwrap()));
        }
    }

    fn assert_full_presentation(canvas: RecordingCanvas, bounds: Bounds, generation: u64, board_id: &str) {
        let ops = canvas.0.into_inner();
        let [CanvasOp::Bounds(actual), CanvasOp::Board(board), CanvasOp::Frame(frame)] = ops.as_slice() else {
            panic!("mount must size and bind the renderer before submitting exactly one frame");
        };
        assert_eq!([actual.width, actual.height, actual.dpr], [bounds.width, bounds.height, bounds.dpr]);
        assert_eq!(board.binding_gen, generation);
        assert_eq!(board.board.as_deref(), Some(board_id));
        assert_eq!(
            [frame.header.width, frame.header.height, frame.header.dpr],
            [bounds.width as f32, bounds.height as f32, bounds.dpr as f32],
        );
        assert!(frame.ops.iter().any(|op| matches!(op, Op::Reset)));
        assert!(frame.ops.iter().any(|op| matches!(op, Op::Content(_, Content::Text(runs))
            if runs.iter().any(|run| run.text.contains("Edited")))));
    }

    fn join_sync(session: &mut BoardSession, store: &MemStore, board_id: &str) {
        let node = TestDevice.node_id();
        let body = AccessBody {
            board: board_id.into(),
            owner_node: node.clone(),
            rev: 1,
            members: vec![Member {
                email: "owner@example.test".into(),
                name: "Session owner".into(),
                role: Role::Owner,
                nodes: vec![node],
                picture: String::new(),
                expires_ms: None,
                sub: String::new(),
            }],
            ..Default::default()
        };
        let mut payload = b"miref-board-access-v1\0".to_vec();
        payload.extend(serde_json::to_vec(&body).unwrap());
        let record = SignedAccess { signature: TestDevice.sign(&payload), body };
        store.write(&format!("access/{board_id}.json"), &serde_json::to_vec(&record).unwrap()).unwrap();
        let effects = ref_core::sync::host(&mut session.core, board_id);
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Net(net::Out::Join { board, .. }) if board == board_id)), "{effects:?}");
    }

    #[test]
    fn mounting_and_unmounting_twice_keeps_the_session_alive() {
        let (mut session, store, board_id) = edited_session();
        join_sync(&mut session, &store, &board_id);
        let lock_path = format!("boards/{board_id}/.lock");
        let lock = store.read(&lock_path).expect("the fixture owns its library lock");
        let writes = store.writes();
        let state = session.core.ui_state(false, false);
        let mut effects = Vec::new();

        let first = RecordingCanvas::default();
        effects.extend(session.mount(Some(&first), "boards".into(), FIRST_BOUNDS, &state));
        assert_full_presentation(first, FIRST_BOUNDS, 1, &board_id);
        assert!(session.fitted);
        assert_ne!(session.core.camera(), MOVED_CAMERA, "the first presentation actually fits");
        session.core.set_camera(MOVED_CAMERA);

        for (generation, bounds) in [
            (2, FIRST_BOUNDS),
            (3, Bounds { width: 1100., height: 750., dpr: 1.25 }),
        ] {
            effects.extend(session.unmount(&state));
            assert!(session.dirty_view && !session.sent);
            let canvas = RecordingCanvas::default();
            effects.extend(session.mount(Some(&canvas), "boards".into(), bounds, &state));
            assert_full_presentation(canvas, bounds, generation, &board_id);
            assert!(session.sent && !session.dirty_view);
            assert_eq!(session.core.camera(), MOVED_CAMERA);
        }

        assert!(!effects.iter().any(|effect| matches!(effect, Effect::BoardChanged | Effect::Net(net::Out::Join { .. } | net::Out::Leave { .. }))), "{effects:?}");
        assert_eq!(session.generation, 1);
        assert!(!session.is_closed());
        assert_eq!(store.writes(), writes);
        assert_eq!(store.read(&lock_path), Some(lock));
        assert_eq!(session.core.board_id(), Some(board_id.as_str()));
        assert_eq!(session.core.selection(), &["n1"]);
        assert_eq!(note_text(&session).as_deref(), Some("Edited in the session"));

        // An existing session still emits presence, from the viewport of the last destination.
        let [_, _, width, height] = session.viewport_area();
        let effects = ref_core::sync::tick(&mut session.core);
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Net(net::Out::Presence { board, presence })
            if board == &board_id && presence.viewport[2..] == [width / MOVED_CAMERA.zoom, height / MOVED_CAMERA.zoom])), "{effects:?}");

        session.core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(note_text(&session).as_deref(), Some("Before the move"));
        assert_eq!(session.core.camera(), MOVED_CAMERA);
    }

    #[test]
    fn unmount_cancels_an_item_drag_and_file_preview() {
        let (mut session, _, _) = edited_session();
        let state = session.core.ui_state(false, false);
        let canvas = RecordingCanvas::default();
        session.mount(Some(&canvas), "boards".into(), FIRST_BOUNDS, &state);
        let before = session.core.board().unwrap().committed("n1").unwrap().clone();
        let start = Pointer {
            at: session.core.camera().to_screen([before.x + before.width / 2., before.y + before.height / 2.]),
            button: Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
            clicks: 1, space: false, held: None, pressure: None,
        };
        let end = Pointer { at: [start.at[0] + 90., start.at[1] + 80.], ..start };
        session.core.dispatch(Event::PointerDown(start), &state);
        session.core.dispatch(Event::PointerMove(end), &state);
        assert!(session.core.gesture_active());
        assert_ne!(session.core.board().unwrap().get("n1").unwrap().x, before.x);
        session.core.set_dragging_files(true, Some(("example.png".into(), 0)));

        session.unmount(&state);
        assert!(!session.core.gesture_active());
        assert!(!session.core.dragging_files());
        assert_eq!(session.core.board().unwrap().get("n1").unwrap().x, before.x);

        session.mount(Some(&canvas), "boards".into(), FIRST_BOUNDS, &state);
        session.core.dispatch(Event::PointerUp(end), &state);
        assert_eq!(session.core.board().unwrap().committed("n1").unwrap().x, before.x);
    }

    #[test]
    fn unmount_clears_the_marquee_preview_from_the_scene() {
        let (mut session, _, _) = edited_session();
        let state = session.core.ui_state(false, false);
        let empty = Pointer {
            at: [700., 470.], button: Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
            clicks: 1, space: false, held: None, pressure: None,
        };
        session.resize_canvas(FIRST_BOUNDS, &state);
        session.core.dispatch(Event::PointerDown(empty), &state);
        let effects = session.core.dispatch(Event::PointerMove(Pointer { at: [750., 535.], ..empty }), &state);
        session.scene.marquee = effects.into_iter().find_map(|effect| match effect {
            Effect::Marquee(rect) => rect,
            _ => None,
        });
        assert!(session.scene.marquee.is_some());

        session.unmount(&state);
        assert!(!session.core.gesture_active());
        assert!(session.scene.marquee.is_none());
    }

    #[test]
    fn close_final_releases_the_board_once_and_invalidates_the_generation() {
        let (mut session, store, _) = edited_session();
        // One more edit leaves the board dirty, so releasing it must save.
        let editing = session.core.ui_state(false, true);
        session.core.dispatch(Event::TextStart, &editing);
        session.core.dispatch(Event::Text("n1".into(), "Edited again".into()), &editing);
        session.core.dispatch(Event::TextEnd, &editing);
        let generation = session.generation;
        let writes = store.writes();

        let _effects = session.close_final();
        assert!(session.is_closed());
        assert_eq!(session.generation, generation.wrapping_add(1), "closing invalidates pending work");
        assert!(store.writes() > writes, "the dirty board is saved when the session closes");

        let writes = store.writes();
        assert!(session.close_final().is_empty(), "closing twice does nothing");
        assert_eq!(session.generation, generation.wrapping_add(1));
        assert_eq!(store.writes(), writes, "the board is released only once");
    }

    #[test]
    fn edits_closer_than_the_send_gap_share_one_timer() {
        let mut session = BoardSession::init(Core::new(Box::new(MemStore::default()), 1), 1);
        let gap = Duration::from_millis(50);
        let start = Instant::now();
        assert_eq!(session.send_slot(start, gap), SendSlot::Now);
        assert_eq!(session.send_slot(start, gap), SendSlot::Now, "nothing was sent yet");
        session.mark_sent(start);
        // Edits inside the gap wait for one timer; further edits join it instead of arming another.
        assert_eq!(
            session.send_slot(start + Duration::from_millis(10), gap),
            SendSlot::After(Duration::from_millis(40))
        );
        assert_eq!(session.send_slot(start + Duration::from_millis(20), gap), SendSlot::Waiting);
        assert_eq!(session.send_slot(start + gap, gap), SendSlot::Now, "the gap elapsed");
    }

    #[test]
    fn resolve_media_progress_rejects_unmounted_zero_and_stale_binding_gen() {
        let (mut session, _, _) = edited_session();
        let state = session.core.ui_state(false, false);
        // Never mounted (binding_gen == 0): must reject both 0 and non-zero callbacks.
        assert_eq!(session.resolve_media_progress(0, "16"), None);
        assert_eq!(session.resolve_media_progress(1, "16"), None);

        let canvas = RecordingCanvas::default();
        session.mount(Some(&canvas), "boards".into(), FIRST_BOUNDS, &state);
        let active_gen = session.binding_gen;
        assert_eq!(active_gen, 1);
        session.set_media_alias("16".into(), "vid-1".into());
        assert_eq!(session.resolve_media_progress(active_gen, "16").as_deref(), Some("vid-1"));
        assert_eq!(session.resolve_media_progress(0, "16"), None);
        assert_eq!(session.resolve_media_progress(active_gen + 1, "16"), None);

        // Unmounting clears media_aliases without bumping binding_gen; late callbacks carrying the
        // old binding_gen must be rejected rather than falling back to raw scene node ID "16".
        session.unmount(&state);
        assert_eq!(session.binding_gen, active_gen);
        assert_eq!(session.resolve_media_progress(active_gen, "16"), None);
        assert_eq!(session.resolve_media_progress(0, "16"), None);
    }

    #[test]
    fn viewport_area_is_the_full_window_whatever_chrome_shows() {
        let (mut session, _, _) = edited_session();
        session.scene.size = [1200., 800.];
        assert_eq!(session.viewport_area(), [0., 0., 1200., 800.]);

        // The tab strip, hover reveals and focus mode never move the camera's viewport.
        session.tabs_chrome_enabled = true;
        assert!(session.strip_visible());
        assert_eq!(session.viewport_area(), [0., 0., 1200., 800.]);
        let state = session.core.ui_state(false, false);
        session.core.dispatch(Event::Run(Action::FocusMode), &state);
        assert!(!session.strip_visible());
        assert_eq!(session.viewport_area(), [0., 0., 1200., 800.]);
        assert_eq!(session.viewport_area_for_size([0., 0.]), [0., 0., 1., 1.]);
    }

    #[test]
    fn restart_flush_with_foreign_writer_and_pending_title_emits_no_doc() {
        let (mut session, store, board_id) = edited_session();
        join_sync(&mut session, &store, &board_id);
        let _ = crate::flush_for_close(&mut session.core, |_| {});
        assert_eq!(session.core.board().unwrap().title(), "Session board");

        // Another live writer takes over the shared heartbeat lock.
        let foreign = ref_core::library::BoardLock {
            machine: "Other-Mac".into(),
            pid: 999,
            timestamp_ms: TestDevice.now_ms(),
            ..Default::default()
        };
        store
            .write(
                &format!("boards/{board_id}/.lock"),
                &serde_json::to_vec(&foreign).unwrap(),
            )
            .unwrap();

        let mut sent = Vec::new();
        let outcome = crate::restart_flush(&mut session.core, Some("Skipped rename"), |out| sent.push(out))
            .expect("confirmed live foreign writer is skipped");
        assert_eq!(outcome, ref_core::library::RestartSaveOutcome::Skipped);
        assert!(ref_core::sync::read_only(&session.core));
        assert!(
            session
                .core
                .panel(ref_core::ui::Panel::Toasts)
                .and_then(|toasts| toasts.find("toasts:board-lock").cloned())
                .is_some(),
            "board was demoted to foreign-locked"
        );
        assert_eq!(session.core.board().unwrap().title(), "Session board");
        assert!(
            !sent.iter().any(|out| matches!(out, net::Out::Doc { .. })),
            "a foreign-locked board must never broadcast Out::Doc: {sent:?}"
        );
        // Even a direct send_pending on a foreign-locked board emits no Out::Doc.
        assert!(
            !ref_core::sync::send_pending(&mut session.core)
                .iter()
                .any(|e| matches!(e, Effect::Net(net::Out::Doc { .. })))
        );
    }

    #[test]
    fn restart_skipped_sharing_viewer_holding_local_lock_never_writes_on_finalization() {
        let store = MemStore::default();
        let owner_key = [9u8; 32];
        let owner_node = ref_sync::node_id_from_key(&owner_key);
        let viewer_node = TestDevice.node_id();

        let mut owner_core = Core::new(Box::new(store.clone()), 1);
        ref_core::library::create_fixture(&mut owner_core, "Shared Viewer Board", Vec::new());
        let board_id = owner_core.board_id().unwrap().to_owned();
        let _ = ref_core::library::close_board(&mut owner_core);

        let body = AccessBody {
            board: board_id.clone(),
            owner_node: owner_node.clone(),
            rev: 1,
            members: vec![
                Member {
                    email: "owner@example.test".into(),
                    name: "Owner".into(),
                    role: Role::Owner,
                    nodes: vec![owner_node.clone()],
                    picture: String::new(),
                    expires_ms: None,
                    sub: String::new(),
                },
                Member {
                    email: "viewer@example.test".into(),
                    name: "Viewer".into(),
                    role: Role::Viewer,
                    nodes: vec![viewer_node],
                    picture: String::new(),
                    expires_ms: None,
                    sub: String::new(),
                },
            ],
            ..Default::default()
        };
        let mut payload = b"miref-board-access-v1\0".to_vec();
        payload.extend(serde_json::to_vec(&body).unwrap());
        let record = SignedAccess {
            signature: ref_sync::sign_with_key(&owner_key, &payload),
            body,
        };
        store
            .write(&format!("access/{board_id}.json"), &serde_json::to_vec(&record).unwrap())
            .unwrap();
        let mut pin_payload = b"miref-owner-pin-v1\0".to_vec();
        pin_payload.extend(board_id.as_bytes());
        pin_payload.push(0);
        pin_payload.extend(owner_node.as_bytes());
        let pin = serde_json::json!({
            "board": board_id,
            "ownerNode": owner_node,
            "signature": TestDevice.sign(&pin_payload),
        });
        store
            .write(&format!("access/{board_id}.pin.json"), &serde_json::to_vec(&pin).unwrap())
            .unwrap();

        // The viewer opens the board alone on this machine, so it holds the local file lock.
        let mut core = Core::new(Box::new(store.clone()), 2);
        core.set_platform(Platform::Mac);
        core.set_device(Box::new(TestDevice));
        let _ = ref_core::library::open(&mut core, &board_id);
        let _ = ref_core::sync::host(&mut core, &board_id);
        assert!(
            core.panel(ref_core::ui::Panel::Toasts)
                .and_then(|toasts| toasts.find("toasts:board-lock").cloned())
                .is_none(),
            "viewer holds the local file lock"
        );
        assert!(store.read(&format!("boards/{board_id}/.lock")).is_some());
        assert!(ref_core::sync::read_only(&core), "sharing role is Viewer");

        // An incoming remote update updates the viewer's in-memory snapshot and leaves it dirty.
        let saved_doc = store.read(&format!("boards/{board_id}/doc.loro")).unwrap();
        let mut remote = ref_editor::Editor::from_snapshot(&saved_doc).unwrap();
        let before = remote.version();
        remote
            .execute(ref_editor::Command::Rename { title: "Incoming remote title".into() })
            .unwrap();
        let delta = remote.updates_since(&before).unwrap();
        store.set_fail_doc_writes(true);
        let state = core.ui_state(false, false);
        let _ = core.dispatch(
            Event::Net(net::In::DocUpdate {
                board: board_id.clone(),
                node: owner_node,
                bytes: delta,
            }),
            &state,
        );
        store.set_fail_doc_writes(false);
        assert_eq!(core.board().unwrap().title(), "Incoming remote title");

        let mut session = BoardSession::init(core, 3);
        let writes_before = store.writes();
        let doc_before = store.read(&format!("boards/{board_id}/doc.loro"));

        let mut sent = Vec::new();
        let outcome = crate::restart_flush(&mut session.core, Some("Viewer edit"), |out| sent.push(out))
            .expect("sharing viewer is skipped");
        assert_eq!(outcome, ref_core::library::RestartSaveOutcome::Skipped);
        assert!(sent.is_empty());
        assert_eq!(store.writes(), writes_before);

        // Carrying the skip decision into finalization releases the local lock without saving.
        let effects = session.close_skipped();
        assert!(effects.is_empty());
        assert!(session.is_closed());
        assert_eq!(store.writes(), writes_before, "finalization must not write a skipped viewer board");
        assert_eq!(store.read(&format!("boards/{board_id}/doc.loro")), doc_before);
        assert!(
            store.read(&format!("boards/{board_id}/.lock")).is_none(),
            "local lock is still released on quit"
        );
    }

    #[test]
    fn external_pur_boards_save_atomically_and_ask_before_closing_while_library_boards_do_not() {
        let (mut session, _store, _) = edited_session();
        assert!(session.external_pur_save_job().is_none(), "library boards ignore SaveExternalPur");
        assert!(session.close_request().is_none(), "library boards close without a prompt");
        assert!(session.periodic_save_tick(u64::MAX).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Scene.pur");
        std::fs::write(&path, b"old scene").unwrap();
        session.set_external_pur(Some(dir.path().join("notes.txt")));
        assert!(session.external_pur_path.is_none(), "only .pur files are written back");
        session.set_external_pur(Some(path.clone()));
        let job = session.external_pur_save_job().expect("the open board exports as .pur");
        job.write().unwrap();
        let saved = ref_pur::read(&path).expect("a readable .pur replaced the old file");
        assert_eq!(saved.texts.len(), 1);
        assert_eq!(std::fs::read(dir.path().join("Scene.pur.bak")).unwrap(), b"old scene");
        let leftovers = std::fs::read_dir(dir.path()).unwrap().flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".miref-")).count();
        assert_eq!(leftovers, 0, "no temp file stays behind");

        let bad = PurSaveJob {
            path: dir.path().join("missing-dir/x.pur"),
            bytes: job.bytes.clone(),
            mark: None,
            seq: next_pur_save_seq(),
        };
        assert!(bad.write().is_err());
        let effects = session.close_request().expect("external scenes go through CloseRequested");
        assert!(!effects.is_empty(), "an edited scene asks first: {effects:?}");

        // Queued external `.pur` open promotes on board change, survives a cancelled import, and clears on library switch.
        let other = dir.path().join("Other.pur");
        session.begin_external_pur_open(Some(other.clone()));
        session.cancel_external_pur_open();
        assert_eq!(session.external_pur_path.as_ref(), Some(&path), "cancel keeps previous external .pur");
        session.begin_external_pur_open(Some(other.clone()));
        session.commit_board_change_external_pur();
        assert_eq!(session.external_pur_path.as_ref(), Some(&other));
        assert_eq!(session.external_pur_save_job().unwrap().path, other);
        session.commit_board_change_external_pur();
        assert!(session.external_pur_path.is_none(), "switching to a non-.pur board clears external_pur_path");
    }

    #[test]
    fn pur_save_job_skips_stale_write_after_newer_save_completes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Race.pur");
        let older = PurSaveJob {
            path: path.clone(),
            bytes: b"older-snapshot".to_vec(),
            mark: Some("1:1".into()),
            seq: next_pur_save_seq(),
        };
        let newer = PurSaveJob {
            path: path.clone(),
            bytes: b"newer-snapshot".to_vec(),
            mark: Some("1:2".into()),
            seq: next_pur_save_seq(),
        };
        // Newer write finishes first; older write arriving afterwards must NOT clobber newer bytes.
        newer.write().unwrap();
        older.write().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"newer-snapshot");
    }
}
