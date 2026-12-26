//! Native platform adapters for core effects: LAN sync, Google sign-in, file dialogs, clipboard and links.
pub mod broker;
pub mod delivery;
pub mod transfer;

use crate::{OwnerUpdate, Studio};
use crate::platform::{self, DragHookGuard, NativeDragEvent};
use crate::workspace::TabId;
use crate::workspace::library::{JobKind, LibraryCoordinator};
use broker::{Broker, BrokerEvent, SubscriberId};
use delivery::{SessionEvent, SessionSender};
use gpui_kit::{App, Context, Window};
use ref_core::last_dirs::{LastDirs, Slot};
use ref_core::{Event, auth, hub, net};
use ref_core::library::{MAX_FILE_BYTES, MAX_MEDIA_FILE_BYTES};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::Duration;
use std::io::Read;
use transfer::{TransferCoordinator, TransferFailure, TransferRequest};

/// Where a drop or paste was submitted: the board it must still be open on, the library folder holding
/// that board, and the world point captured at input time.
#[derive(Clone, Debug, PartialEq)]
pub struct DropTarget {
    /// Board id open when the user dropped.
    pub board: String,
    /// Library folder holding that board, so switching folders also invalidates a late result.
    pub root: PathBuf,
    /// World-space placement point, captured before any preparation so a pan cannot move the items.
    pub target: [f64; 2],
    /// Opt-in auto-optimize rules read from the settings at input time (`None`: originals stay as they are).
    pub optimize: Option<ref_core::library::AutoOptimize>,
}

/// Link-mode options captured when an OS path drop starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkDropOptions {
    pub job: u64,
    pub max_file_bytes: u64,
    pub max_pixels: u64,
}

/// Events delivered from background services and native drag hooks to `Studio`.
pub enum DrainedEvent {
    Core(Event),
    OpenUrl(String),
    QuitForUpdate(crate::updater::Handoff),
    DragEntered(Option<(String, usize)>),
    DragExited,
    /// An OS file drop carrying non-transient local paths alongside its payload.
    DropWithPaths {
        payload: ref_core::drop::DropPayload,
        paths: Vec<PathBuf>,
    },
    /// A drop resolved off-thread, tagged with its submission sequence. `primed` metadata must reach
    /// `Core::prime_media` before `drop` is applied. The worker may have found plain media (and stored
    /// it) or a payload that needs the ordinary drop path; both arrive here, resolved.
    DropResolved {
        seq: u64,
        target: DropTarget,
        primed: Vec<ref_core::library::PrimedMedia>,
        drop: ref_core::drop::ResolvedDrop,
    },
    /// A drop whose worker never answered (it unwound): the submission-order queue must not wait for
    /// it. Nothing is applied.
    DropFailed { seq: u64 },
    /// A fetched media file already sniffed, hashed, stored and dhashed off-thread; the core places it
    /// as `Event::FilePrepared` without touching the bytes again. `board` and `root` are the board and
    /// library folder the blob was stored for: if either changed while the download ran, its metadata
    /// belongs to another board and must not be primed into the core.
    Fetched {
        purpose: String,
        name: String,
        prepared: crate::media_prep::PreparedFetch,
        board: Option<String>,
        root: PathBuf,
    },
    /// The busy label while a drop worker reads a `.pur`/`.mir` board document (the same "Reading …"
    /// pill imports show), or `None` when it is done: set off the UI thread, so a large read never
    /// looks like a frozen window.
    Reading(Option<String>),
}

enum ServiceEvent {
    Ready(DrainedEvent),
    Core(Event),
    DragEntered(Option<(String, usize)>),
    DragExited,
    DropWithPaths {
        payload: ref_core::drop::DropPayload,
        paths: Vec<PathBuf>,
    },
}

/// Sends exactly one answer to the UI thread, or a `DropFailed` if the worker unwinds first, so the
/// submission-order queue never waits on a result that cannot come.
struct AnswerOnce {
    tx: mpsc::Sender<ServiceEvent>,
    wake: async_channel::Sender<()>,
    seq: u64,
    sent: std::cell::Cell<bool>,
}

impl AnswerOnce {
    fn send(&self, event: DrainedEvent) {
        if self.sent.replace(true) {
            return;
        }
        let _ = self.tx.send(ServiceEvent::Ready(event));
        let _ = self.wake.try_send(());
    }
}

impl Drop for AnswerOnce {
    fn drop(&mut self) {
        if !self.sent.get() {
            self.send(DrainedEvent::DropFailed { seq: self.seq });
        }
    }
}

/// Sentinel stored in `Services::active_binding_gen` before any multi-tab host calls
/// [`Services::set_binding_gen`], keeping legacy single-window `Studio` playback callbacks active.
const BINDING_GEN_UNCONFIGURED: u64 = u64::MAX;

/// Whether a renderer `MediaProgress` callback carrying `incoming` should be accepted under
/// `expected`.
///
/// Once configured (anything other than [`BINDING_GEN_UNCONFIGURED`]), rejects `expected == 0`
/// (unmounted), `incoming == 0`, and any generation mismatch.
fn should_accept_binding_gen(expected: u64, incoming: u64) -> bool {
    if expected == BINDING_GEN_UNCONFIGURED {
        return true;
    }
    expected != 0 && incoming != 0 && incoming == expected
}

/// Process-wide registry of active board-import cancellation flags keyed by `(session_id, job_id)`
/// so concurrent imports across tabs (whose per-`Core` `job_id` counters all start at `1`) never
/// collide and a library-root migration can cancel every tab's imports in one call.
#[derive(Default)]
pub struct ImportCancels {
    active: Mutex<std::collections::HashMap<(u64, u64), Arc<AtomicBool>>>,
}

impl ImportCancels {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, session_id: u64, job_id: u64, cancel: Arc<AtomicBool>) {
        self.active.lock().unwrap().insert((session_id, job_id), cancel);
    }

    pub fn remove(&self, session_id: u64, job_id: u64) {
        self.active.lock().unwrap().remove(&(session_id, job_id));
    }

    pub fn cancel(&self, session_id: u64, job_id: u64) {
        if let Some(flag) = self.active.lock().unwrap().get(&(session_id, job_id)) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    #[allow(dead_code)]
    pub fn cancel_session(&self, session_id: u64) {
        let active = self.active.lock().unwrap();
        for (&(sid, _), flag) in active.iter() {
            if sid == session_id {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }

    pub fn cancel_all(&self) {
        let active = self.active.lock().unwrap();
        for flag in active.values() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub fn active_count(&self) -> usize {
        self.active.lock().unwrap().len()
    }
}

/// Unwind-safe lease guard ensuring a worker always releases its [`LibraryCoordinator`] job.
struct CoordJobGuard {
    coord: Arc<Mutex<LibraryCoordinator>>,
    job_id: crate::workspace::library::JobId,
}

impl Drop for CoordJobGuard {
    fn drop(&mut self) {
        self.coord.lock().unwrap().finish_job(self.job_id);
    }
}

/// Unwind-safe guard ensuring a session-addressed drop worker answers `DropOrder` exactly once.
struct SessionAnswerOnce {
    sender: SessionSender,
    seq: u64,
    sent: std::cell::Cell<bool>,
}

impl SessionAnswerOnce {
    fn new(sender: SessionSender, seq: u64) -> Self {
        Self { sender, seq, sent: std::cell::Cell::new(false) }
    }

    fn send(&self, event: SessionEvent) {
        if self.sent.replace(true) {
            return;
        }
        let _ = self.sender.send(event);
    }
}

impl Drop for SessionAnswerOnce {
    fn drop(&mut self) {
        if !self.sent.get() {
            self.send(SessionEvent::DropFailed { seq: self.seq });
        }
    }
}

/// Manages per-window/session adapters backed by the shared process [`Broker`],
/// [`LibraryCoordinator`], [`TransferCoordinator`] and [`ImportCancels`].
pub struct Services {
    root: PathBuf,
    library_root: Arc<RwLock<PathBuf>>,
    library_coord: Arc<Mutex<LibraryCoordinator>>,
    transfers: Arc<TransferCoordinator>,
    import_cancels: Arc<ImportCancels>,
    linked_cancels: Arc<Mutex<std::collections::HashMap<u64, Arc<AtomicBool>>>>,
    broker: Arc<Broker>,
    sub_id: SubscriberId,
    wake_tx: async_channel::Sender<()>,
    media_tx: mpsc::Sender<ServiceEvent>,
    media_rx: mpsc::Receiver<ServiceEvent>,
    media_alias: Arc<Mutex<std::collections::HashMap<String, String>>>,
    active_binding_gen: Arc<AtomicU64>,
    drop_enabled: Arc<AtomicBool>,
    last_dirs: Arc<Mutex<LastDirs>>,
    _drag_hooks: DragHookGuard,
}

async fn pump_service_wakes(
    wake_rx: async_channel::Receiver<()>,
    mut deliver: impl FnMut() -> OwnerUpdate,
    mut yield_for_owner: impl AsyncFnMut(),
) {
    while wake_rx.recv().await.is_ok() {
        // A wake represents queued work. Keep it pending until a live owner can drain it.
        loop {
            match deliver() {
                OwnerUpdate::Delivered => break,
                OwnerUpdate::Retry if !wake_rx.is_closed() => yield_for_owner().await,
                OwnerUpdate::Retry | OwnerUpdate::Closed => return,
            }
        }
    }
}

impl Services {
    pub fn renderer_reporter(&self) -> impl Fn(ref_canvas::MediaProgress) + Send + 'static {
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let aliases = self.media_alias.clone();
        let active_gen = self.active_binding_gen.clone();
        move |progress| {
            let expected = active_gen.load(Ordering::Relaxed);
            if !should_accept_binding_gen(expected, progress.binding_gen) {
                return;
            }
            let id = aliases.lock().unwrap().get(&progress.id).cloned().unwrap_or(progress.id);
            let _ = tx.send(ServiceEvent::Core(Event::MediaProgress {
                id, playing: progress.playing, time: progress.time, duration: progress.duration,
            }));
            let _ = wake.try_send(());
        }
    }

    /// Update the active renderer `binding_gen` so stale `MediaProgress` callbacks are ignored.
    ///
    /// Pass `0` on unmount/suspend so queued callbacks from the outgoing mount are dropped until
    /// the next mount publishes a fresh non-zero generation.
    #[allow(dead_code)]
    pub fn set_binding_gen(&self, binding_gen: u64) {
        self.active_binding_gen.store(binding_gen, Ordering::Relaxed);
        self.media_alias.lock().unwrap().clear();
    }

    /// Create the service coordinator with its own [`Broker`] and spawn the foreground wakeup pump.
    pub fn new(
        root: &Path,
        library_root: Arc<RwLock<PathBuf>>,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Self {
        let broker = Arc::new(Broker::new(root, library_root.clone()));
        Self::new_with_broker(root, library_root, broker, tab, window, cx)
    }

    /// Create the service coordinator subscribed to an existing shared process [`Broker`].
    pub fn new_with_broker(
        root: &Path,
        library_root: Arc<RwLock<PathBuf>>,
        broker: Arc<Broker>,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Self {
        let initial_root = library_root.read().unwrap().clone();
        let library_coord = Arc::new(Mutex::new(LibraryCoordinator::new(initial_root)));
        let transfers = Arc::new(TransferCoordinator::new());
        let import_cancels = Arc::new(ImportCancels::new());
        Self::new_with_shared(
            root,
            library_root,
            library_coord,
            transfers,
            import_cancels,
            broker,
            tab,
            window,
            cx,
        )
    }

    /// Create the service coordinator backed by shared process-wide broker, library, transfer and
    /// import-cancellation coordinators.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub fn new_with_shared(
        root: &Path,
        library_root: Arc<RwLock<PathBuf>>,
        library_coord: Arc<Mutex<LibraryCoordinator>>,
        transfers: Arc<TransferCoordinator>,
        import_cancels: Arc<ImportCancels>,
        broker: Arc<Broker>,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Self {
        let (wake_tx, wake_rx) = async_channel::bounded::<()>(1);
        let (media_tx, media_rx) = mpsc::channel();
        cx.spawn(async move |this, cx| {
            let foreground = cx.foreground_executor().clone();
            pump_service_wakes(
                wake_rx,
                || cx.update(|cx| {
                    Studio::update_at_owner(tab, &this, cx, Studio::drain_services)
                }),
                // Give the registry or leased window a chance to settle between attempts.
                async || foreground.spawn(async {}).await,
            )
            .await;
        })
        .detach();
        let broker_wake = wake_tx.clone();
        let sub_id = broker.subscribe(move || {
            let _ = broker_wake.try_send(());
        });
        let drop_enabled = Arc::new(AtomicBool::new(true));
        let drag_tx = media_tx.clone();
        let drag_wake = wake_tx.clone();
        let drag_hooks = DragHookGuard::install(window, drop_enabled.clone(), move |ev| {
            let mapped = match ev {
                NativeDragEvent::Entered(preview) => ServiceEvent::DragEntered(preview),
                NativeDragEvent::Exited => ServiceEvent::DragExited,
                NativeDragEvent::Dropped(payload) => ServiceEvent::Core(Event::Drop(payload)),
                NativeDragEvent::DroppedWithPaths { payload, paths } => {
                    ServiceEvent::DropWithPaths { payload, paths }
                }
            };
            let _ = drag_tx.send(mapped);
            let _ = drag_wake.try_send(());
        });
        Self {
            root: root.to_path_buf(),
            library_root,
            library_coord,
            transfers,
            import_cancels,
            linked_cancels: Arc::new(Mutex::new(std::collections::HashMap::new())),
            broker,
            sub_id,
            wake_tx,
            media_tx,
            media_rx,
            media_alias: Arc::new(Mutex::new(std::collections::HashMap::new())),
            active_binding_gen: Arc::new(AtomicU64::new(BINDING_GEN_UNCONFIGURED)),
            drop_enabled,
            last_dirs: Arc::new(Mutex::new(
                std::fs::read(root.join(LAST_DIRS_FILE)).map(|b| LastDirs::from_json(&b)).unwrap_or_default(),
            )),
            _drag_hooks: drag_hooks,
        }
    }

    /// Access the shared process [`Broker`] backing this adapter.
    #[allow(dead_code)]
    pub fn broker(&self) -> Arc<Broker> {
        self.broker.clone()
    }

    /// Access the shared [`LibraryCoordinator`] serializing root migrations against disk jobs.
    #[allow(dead_code)]
    pub fn library_coordinator(&self) -> Arc<Mutex<LibraryCoordinator>> {
        self.library_coord.clone()
    }

    /// Access the shared [`TransferCoordinator`] tracking active cross-board transfer workers.
    #[allow(dead_code)]
    pub fn transfer_coordinator(&self) -> Arc<TransferCoordinator> {
        self.transfers.clone()
    }

    /// Access the shared process-wide [`ImportCancels`] registry keyed by `(session_id, job_id)`.
    #[allow(dead_code)]
    pub fn import_cancels(&self) -> Arc<ImportCancels> {
        self.import_cancels.clone()
    }

    /// Submit a cross-board copy request on a worker thread addressed to `sender`.
    #[allow(dead_code)]
    pub fn submit_transfer(
        &self,
        request: TransferRequest,
        sender: SessionSender,
    ) -> Result<(), TransferFailure> {
        transfer::spawn_transfer(
            request,
            sender,
            self.library_coord.clone(),
            self.transfers.clone(),
        )
    }

    pub fn report_update_health(&self) {
        Broker::report_update_health();
    }
    pub fn set_drop_enabled(&self, enabled: bool) {
        self.drop_enabled.store(enabled, Ordering::Relaxed);
    }
    pub fn set_media_alias(&self, node: String, id: String) { self.media_alias.lock().unwrap().insert(node, id); }

    /// Parse, convert, hash, and store blobs for a `.pur`/`.mir` board off the UI thread.
    pub fn run_board_import(&self, job_id: u64, board_id: String, name: String, bytes: Vec<u8>) {
        let coord_job = match self.library_coord.lock().unwrap().begin_job(JobKind::Import) {
            Ok(id) => id,
            Err(_) => {
                let _ = self.media_tx.send(ServiceEvent::Core(Event::ImportFinish {
                    job_id,
                    result: Err(ref_core::i18n::tr("Cannot import while the library folder is moving.").into_owned()),
                }));
                let _ = self.wake_tx.try_send(());
                return;
            }
        };
        let session_key = self.sub_id.0;
        let cancel = Arc::new(AtomicBool::new(false));
        self.import_cancels.insert(session_key, job_id, cancel.clone());
        let cancels = self.import_cancels.clone();
        let coord = self.library_coord.clone();
        let root = self.library_root.read().unwrap().clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let spawned = std::thread::Builder::new().name("miref-import".into()).spawn(move || {
            let _job_guard = CoordJobGuard { coord, job_id: coord_job };
            let mut last_sent = std::time::Instant::now() - Duration::from_secs(1);
            let mut last_warnings = 0usize;
            let mut last_phase = String::new();
            let prepared = ref_core::library::prepare_board_import(&board_id, &name, bytes, |step| {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                let now = std::time::Instant::now();
                let important = step.media_done == 0
                    || (step.media_total > 0 && step.media_done >= step.media_total)
                    || step.warnings.len() != last_warnings
                    || step.phase != last_phase;
                if important || now.duration_since(last_sent) >= Duration::from_millis(60) {
                    last_sent = now;
                    last_warnings = step.warnings.len();
                    last_phase = step.phase.clone();
                    let _ = tx.send(ServiceEvent::Core(Event::ImportStep {
                        job_id,
                        phase: step.phase,
                        media_done: step.media_done,
                        media_total: step.media_total,
                        notes: step.notes,
                        dropped_images: step.dropped_images,
                        warnings: step.warnings,
                    }));
                    let _ = wake.try_send(());
                }
                !cancel.load(Ordering::Relaxed)
            });
            let outcome = match prepared {
                Ok(mut data) => {
                    let store = crate::store::FileStore::with_root(root.clone());
                    let mut write_err = None;
                    for (hash, blob) in std::mem::take(&mut data.blobs) {
                        if cancel.load(Ordering::Relaxed) {
                            write_err = Some(String::new());
                            break;
                        }
                        if let Some(rel) = ref_core::library::blob_path(Some(&board_id), &hash) {
                            use ref_core::Store as _;
                            if let Err(err) = store.write(&rel, &blob) {
                                write_err = Some(ref_core::i18n::trf("Could not save imported media: {error}", &[("error", &err.to_string())]));
                                break;
                            }
                        }
                    }
                    match write_err {
                        Some(_) if cancel.load(Ordering::Relaxed) => {
                            let _ = std::fs::remove_dir_all(root.join("boards").join(&board_id));
                            None
                        }
                        Some(msg) => {
                            let _ = std::fs::remove_dir_all(root.join("boards").join(&board_id));
                            Some(Err(msg))
                        }
                        None => Some(Ok(data)),
                    }
                }
                Err(_) if cancel.load(Ordering::Relaxed) => {
                    let _ = std::fs::remove_dir_all(root.join("boards").join(&board_id));
                    None
                }
                Err(err) => {
                    let _ = std::fs::remove_dir_all(root.join("boards").join(&board_id));
                    Some(Err(format!("{err:#}")))
                }
            };
            cancels.remove(session_key, job_id);
            if let Some(result) = outcome {
                let _ = tx.send(ServiceEvent::Core(Event::ImportFinish { job_id, result }));
                let _ = wake.try_send(());
            }
        });
        if let Err(err) = spawned {
            self.import_cancels.remove(session_key, job_id);
            self.library_coord.lock().unwrap().finish_job(coord_job);
            let _ = self.media_tx.send(ServiceEvent::Core(Event::ImportFinish {
                job_id,
                result: Err(ref_core::i18n::trf(
                    "Could not start import: {error}",
                    &[("error", &err.to_string())],
                )),
            }));
            let _ = self.wake_tx.try_send(());
        }
    }

    /// Signal a running off-thread board import to abort and clean up.
    pub fn cancel_board_import(&self, job_id: u64) {
        self.import_cancels.cancel(self.sub_id.0, job_id);
    }

    /// Decode uncached media blobs and compute their dominant colours off the UI thread.
    pub fn compute_dominant_colors(&self, job_id: u64, board_id: Option<String>, hashes: Vec<String>) {
        let root = self.library_root.read().unwrap().clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let _ = std::thread::Builder::new().name("miref-color-sort".into()).spawn(move || {
            use ref_core::Store as _;
            let store = crate::store::FileStore::with_root(root);
            let colors = hashes
                .into_iter()
                .map(|hash| {
                    let bytes = ref_core::library::blob_path(board_id.as_deref(), &hash)
                        .and_then(|p| store.read(&p))
                        .or_else(|| {
                            board_id.as_ref()?;
                            ref_core::library::legacy_blob_path(&hash).and_then(|p| store.read(&p))
                        });
                    let rgb = bytes.and_then(|b| ref_core::color::dominant_color_from_bytes(&b));
                    (hash, rgb)
                })
                .collect();
            let _ = tx.send(ServiceEvent::Core(Event::DominantColors { job_id, colors }));
            let _ = wake.try_send(());
        });
    }

    /// Resolve a drop or paste off the UI thread for `target`: publish its media blobs, dhash images,
    /// and send the result back as `DrainedEvent::DropResolved` in submission order.
    ///
    /// `Err` means no worker started (the payload comes back untouched, so the caller can apply it
    /// through the ordinary path and tell the user).
    pub fn prepare_drop(
        &self,
        payload: ref_core::drop::DropPayload,
        target: DropTarget,
        seq: u64,
    ) -> Result<(), (ref_core::drop::DropPayload, std::io::Error)> {
        let coord_job = match self.library_coord.lock().unwrap().begin_job(JobKind::Import) {
            Ok(id) => id,
            Err(_) => {
                return Err((
                    payload,
                    std::io::Error::other(
                        ref_core::i18n::tr("Cannot import while the library folder is moving.").into_owned(),
                    ),
                ));
            }
        };
        let config_root = self.root.clone();
        let coord = self.library_coord.clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        // Kept so a failed spawn can hand the payload back instead of losing the drop.
        let held = Arc::new(Mutex::new(Some(payload)));
        let moved = held.clone();
        let spawned = std::thread::Builder::new().name("miref-drop-prepare".into()).spawn(move || {
            let _job_guard = CoordJobGuard { coord, job_id: coord_job };
            // Armed before anything can unwind, so the queue always hears back.
            let answer = AnswerOnce { tx, wake, seq, sent: std::cell::Cell::new(false) };
            let Some(payload) = moved.lock().unwrap().take() else { return };
            let store = worker_store(config_root, &target);
            let (primed, drop) = prepare_resolved(&store, &target, payload);
            answer.send(DrainedEvent::DropResolved { seq, target, primed, drop });
        });
        match spawned {
            Ok(_) => Ok(()),
            Err(err) => {
                self.library_coord.lock().unwrap().finish_job(coord_job);
                let payload = held.lock().unwrap().take();
                match payload {
                    Some(payload) => Err((payload, err)),
                    None => Err((
                        ref_core::drop::DropPayload::default(),
                        std::io::Error::other("drop payload was already taken"),
                    )),
                }
            }
        }
    }

    /// Read dropped paths, resolve them and prepare their media off the UI thread for the `target`
    /// captured when the drop arrived, under the sequence reserved at that same moment.
    ///
    /// The board, library folder and world point are therefore fixed at input time: a 400 MB read that
    /// ends after a board switch (or a pan) cannot bind the files to another board, land them at a new
    /// camera centre, or let a later paste take its place in the submission order. Board documents
    /// (`.pur`, `.mir`) show the "Reading …" pill while they are read, as imports do.
    ///
    /// `Err` means no worker started (the paths come back untouched, so the caller can still read them
    /// through the ordinary path instead of losing the drop).
    pub fn prepare_drop_paths(
        &self,
        paths: Vec<PathBuf>,
        target: DropTarget,
        seq: u64,
    ) -> Result<(), (Vec<PathBuf>, std::io::Error)> {
        let coord_job = match self.library_coord.lock().unwrap().begin_job(JobKind::Import) {
            Ok(id) => id,
            Err(_) => {
                return Err((
                    paths,
                    std::io::Error::other(
                        ref_core::i18n::tr("Cannot import while the library folder is moving.").into_owned(),
                    ),
                ));
            }
        };
        let config_root = self.root.clone();
        let coord = self.library_coord.clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let reading_tx = tx.clone();
        let reading_wake = wake.clone();
        // Kept so a failed spawn can hand the paths back instead of losing the drop.
        let held = Arc::new(Mutex::new(Some(paths)));
        let moved = held.clone();
        let spawned = std::thread::Builder::new().name("miref-drop-prepare".into()).spawn(move || {
            let _job_guard = CoordJobGuard { coord, job_id: coord_job };
            let answer = AnswerOnce { tx, wake, seq, sent: std::cell::Cell::new(false) };
            let Some(paths) = moved.lock().unwrap().take() else { return };
            let store = worker_store(config_root, &target);
            let (files, errors) = read_drop_paths(&paths, |name| {
                let label = name.map(ref_core::panels::import_progress::reading_label);
                let _ = reading_tx.send(ServiceEvent::Ready(DrainedEvent::Reading(label)));
                let _ = reading_wake.try_send(());
            });
            let payload = ref_core::drop::DropPayload {
                items: if files.is_empty() {
                    Vec::new()
                } else {
                    vec![ref_core::drop::DropItem { local_files: files, ..Default::default() }]
                },
                errors,
                at: None,
                from_paste: false,
            };
            let (primed, drop) = prepare_resolved(&store, &target, payload);
            answer.send(DrainedEvent::DropResolved { seq, target, primed, drop });
        });
        match spawned {
            Ok(_) => Ok(()),
            Err(err) => {
                self.library_coord.lock().unwrap().finish_job(coord_job);
                match held.lock().unwrap().take() {
                    Some(paths) => Err((paths, err)),
                    None => Err((
                        Vec::new(),
                        std::io::Error::other("drop paths were already taken"),
                    )),
                }
            }
        }
    }

    /// Fetch `url` off-thread. Supported media is sniffed, hashed, stored in `board` and dhashed here
    /// too, so the reply costs the UI thread no decode, hash or fsync.
    pub fn fetch(&self, url: String, purpose: String, board: Option<String>, optimize: Option<ref_core::library::AutoOptimize>) {
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let config_root = self.root.clone();
        let library_root = self.library_root.read().unwrap().clone();
        let library_coord = self.library_coord.clone();
        let failed_purpose = purpose.clone();
        // Captured now: the reply names the board and folder it was stored for, so the UI can tell a
        // late download from one that still belongs to the open board.
        let target_root = library_root.clone();
        let target_board = board.clone();
        let spawned = std::thread::Builder::new().name("miref-fetch".into()).spawn(move || {
            let result = fetch_for_purpose(&url, &purpose);
            let event = match result {
                Ok((name, bytes)) => match board.as_deref().filter(|_| crate::media_prep::may_prepare_fetch(&purpose, &bytes)) {
                    Some(board) => match prepare_fetched_guarded(
                        &config_root,
                        &library_coord,
                        &target_root,
                        board,
                        &bytes,
                        optimize.as_ref(),
                    ) {
                        Ok(Some(prepared)) => ServiceEvent::Ready(DrainedEvent::Fetched {
                            purpose, name, prepared, board: target_board, root: target_root,
                        }),
                        Ok(None) => ServiceEvent::Core(Event::File { purpose, name, bytes }),
                        Err(message) => ServiceEvent::Core(Event::FileFailed { purpose, message }),
                    },
                    None => ServiceEvent::Core(Event::File { purpose, name, bytes }),
                },
                Err(message) => ServiceEvent::Core(Event::FileFailed { purpose, message }),
            };
            let _ = tx.send(event);
            let _ = wake.try_send(());
        });
        if spawned.is_err() {
            // The pending request must still complete, or its busy pill would never clear.
            let _ = self.media_tx.send(ServiceEvent::Core(Event::FileFailed { purpose: failed_purpose, message: String::new() }));
            let _ = self.wake_tx.try_send(());
        }
    }

    pub fn check_updates(&self) {
        self.broker.check_updates();
    }

    pub fn check_notices(&self) {
        self.broker.check_notices();
    }

    pub fn dismiss_notice(&self, id: &str) {
        self.broker.dismiss_notice(id);
    }

    pub fn subscriber_id(&self) -> broker::SubscriberId {
        self.sub_id
    }

    /// Execute a network transport command from the core via the shared [`Broker`].
    pub fn run_net(&mut self, out: net::Out) {
        self.broker.run_net(self.sub_id, out);
    }

    /// Execute a Google sign-in or certificate request on a background thread via the shared [`Broker`].
    pub fn run_auth(&self, out: auth::Out) {
        self.broker.run_auth(self.sub_id, out);
    }

    /// Tell the other tabs which board this one shows.
    pub fn set_board(&self, board: Option<&str>) {
        self.broker.set_board(self.sub_id, board);
    }

    /// Route one account-work effect: a click to the lead core, or the lead's view to the others.
    pub fn run_account(&self, out: hub::Out) {
        self.broker.run_account(self.sub_id, out);
    }

    /// Open an owner-scoped native file picker filtered to `extensions`, read the chosen files,
    /// and dispatch `Event::File`.
    pub fn pick_file(
        &self,
        purpose: String,
        extensions: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        let multiple = !matches!(purpose.as_str(), "import" | "import-page" | "replace" | ref_core::linked_images::PICK_FILE_PURPOSE);
        let slot = Slot::for_pick(&purpose);
        let start = self.start_dir(slot, None);
        let receiver = platform::open_file_dialog_for_window(Some(window), &extensions, multiple, start);
        let remember = self.remember_handle();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(paths)) = receiver.recv().await else {
                return;
            };
            if let Some(first) = paths.first() {
                remember.file(slot, first);
            }
            import_paths_task(this, cx, purpose, paths, extensions).await;
        })
        .detach();
    }

    /// Open an owner-scoped file picker and deliver the chosen paths to `sender` via an app-scoped
    /// task (survives tab switches and tear-off; drops cleanly if the session's generation changed).
    #[allow(dead_code)]
    pub fn pick_file_for_session(
        &self,
        window: Option<&Window>,
        purpose: String,
        extensions: Vec<String>,
        sender: SessionSender,
        cx: &mut App,
    ) {
        let multiple = !matches!(purpose.as_str(), "import" | "import-page" | "replace" | ref_core::linked_images::PICK_FILE_PURPOSE);
        let slot = Slot::for_pick(&purpose);
        let start = self.start_dir(slot, None);
        delivery::pick_file_for_session(
            window,
            purpose,
            extensions,
            multiple,
            start,
            slot,
            self.remember_handle(),
            sender,
            cx,
        );
    }

    /// Folder a dialog of `slot` should start in: the remembered one if it still exists, else `fallback`.
    fn start_dir(&self, slot: Slot, fallback: Option<PathBuf>) -> Option<PathBuf> {
        let dirs = self.last_dirs.lock().unwrap_or_else(|e| e.into_inner());
        dirs.start_dir(slot, |p| p.is_dir(), fallback)
    }

    fn remember_handle(&self) -> RememberDirs {
        RememberDirs { dirs: self.last_dirs.clone(), path: self.root.join(LAST_DIRS_FILE) }
    }

    /// Open an owner-scoped native folder picker and dispatch `Event::Folder` with the chosen path.
    pub fn pick_folder(&self, purpose: String, window: &mut Window, cx: &mut Context<Studio>) {
        let receiver = platform::open_folder_dialog_for_window(Some(window));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(path)) = receiver.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |studio, window, cx| {
                studio.dispatch_event(
                    Event::Folder { purpose, path: path.to_string_lossy().into_owned() },
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    /// Open an owner-scoped folder picker and deliver the chosen path to `sender` (app-scoped).
    #[allow(dead_code)]
    pub fn pick_folder_for_session(
        &self,
        window: Option<&Window>,
        purpose: String,
        sender: SessionSender,
        cx: &mut App,
    ) {
        delivery::pick_folder_for_session(window, purpose, sender, cx);
    }

    /// Probe, optionally move and verify library files via `move_library_dir_persisting` and
    /// [`LibraryCoordinator`] (cancelling/draining active transfer and import jobs first), switch
    /// active storage, and report back to core.
    pub fn switch_library_folder(
        &self,
        path: String,
        move_boards: bool,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        let config_root = self.root.clone();
        let library_root = self.library_root.clone();
        let library_coord = self.library_coord.clone();
        let transfers = self.transfers.clone();
        let import_cancels = self.import_cancels.clone();
        let trimmed = path.trim().to_owned();
        let (tx, rx) = async_channel::bounded(1);
        let thread_tx = tx.clone();
        let folder_for_thread = trimmed.clone();
        let spawned = std::thread::Builder::new().name("miref-library-switch".into()).spawn(move || {
            let outcome = run_library_migration(
                &config_root,
                &library_root,
                &library_coord,
                &transfers,
                &import_cancels,
                &folder_for_thread,
                move_boards,
            );
            let _ = thread_tx.try_send(outcome);
        });
        if let Err(err) = spawned {
            let _ = tx.try_send(Err(ref_core::i18n::trf("Could not start library switch: {err}", &[("err", &err.to_string())])));
        }
        cx.spawn_in(window, async move |this, cx| {
            let result = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err(ref_core::i18n::tr("Library folder switch was interrupted.").into_owned()));
            let _ = this.update_in(cx, |studio, window, cx| {
                if result.is_ok() {
                    studio.on_library_root_changed();
                }
                studio.dispatch_event(Event::LibraryFolderSwitched { path: trimmed, result }, window, cx);
            });
        })
        .detach();
    }

    /// Session-addressed library folder switch (app-scoped; delivers `LibraryFolderSwitched` to `sender`).
    #[allow(dead_code)]
    pub fn switch_library_folder_for_session(
        &self,
        path: String,
        move_boards: bool,
        sender: SessionSender,
    ) {
        let config_root = self.root.clone();
        let library_root = self.library_root.clone();
        let library_coord = self.library_coord.clone();
        let transfers = self.transfers.clone();
        let import_cancels = self.import_cancels.clone();
        let trimmed = path.trim().to_owned();
        let folder_for_thread = trimmed.clone();
        let path_for_thread = trimmed.clone();
        let worker_sender = sender.clone();
        let spawned = std::thread::Builder::new().name("miref-library-switch".into()).spawn(move || {
            let result = run_library_migration(
                &config_root,
                &library_root,
                &library_coord,
                &transfers,
                &import_cancels,
                &folder_for_thread,
                move_boards,
            );
            let _ = worker_sender.send(SessionEvent::LibraryFolderSwitched {
                path: path_for_thread,
                result,
            });
        });
        if let Err(err) = spawned {
            let _ = sender.send(SessionEvent::LibraryFolderSwitched {
                path: trimmed,
                result: Err(ref_core::i18n::trf(
                    "Could not start library switch: {err}",
                    &[("err", &err.to_string())],
                )),
            });
        }
    }

    /// Session-addressed `import_paths`: reads picked/dropped paths off-thread and delivers
    /// `Reading` / `Event::File` / `Error` to `sender`.
    #[allow(dead_code)]
    pub fn import_paths_for_session(
        &self,
        purpose: String,
        paths: Vec<PathBuf>,
        extensions: Vec<String>,
        sender: SessionSender,
    ) {
        import_paths_for_session(purpose, paths, extensions, sender);
    }

    /// Session-addressed `prepare_drop`: prepares drop blobs under a `LibraryCoordinator` lease
    /// and delivers `DropResolved` / `DropFailed` to `sender`.
    #[allow(dead_code)]
    pub fn prepare_drop_for_session(
        &self,
        payload: ref_core::drop::DropPayload,
        target: DropTarget,
        seq: u64,
        sender: SessionSender,
    ) -> Result<(), (ref_core::drop::DropPayload, std::io::Error)> {
        prepare_drop_for_session(
            self.root.clone(),
            self.library_coord.clone(),
            payload,
            target,
            seq,
            sender,
        )
    }

    /// Session-addressed `prepare_drop_paths`: reads dropped paths and prepares blobs under a
    /// `LibraryCoordinator` lease, delivering `Reading` / `DropResolved` / `DropFailed` to `sender`.
    #[allow(dead_code)]
    pub fn prepare_drop_paths_for_session(
        &self,
        paths: Vec<PathBuf>,
        target: DropTarget,
        seq: u64,
        sender: SessionSender,
    ) -> Result<(), (Vec<PathBuf>, std::io::Error)> {
        prepare_drop_paths_for_session(
            self.root.clone(),
            self.library_coord.clone(),
            paths,
            target,
            seq,
            sender,
        )
    }

    /// Session-addressed `drop_paths` (Home / refused-board route): reads dropped paths off-thread
    /// and delivers `Reading` + `Event::Drop` to `sender`.
    #[allow(dead_code)]
    pub fn drop_paths_for_session(&self, paths: Vec<PathBuf>, sender: SessionSender) {
        drop_paths_for_session(paths, sender);
    }

    /// Session-addressed PNG rasterization delivering `SessionEvent::PngReady` / `Error` to `sender`.
    #[allow(dead_code)]
    pub fn render_png_for_session(
        &self,
        renderer: &ref_canvas::Renderer,
        name: String,
        frame: Vec<u8>,
        sender: SessionSender,
    ) {
        render_png_for_session(renderer, name, frame, sender);
    }

    /// Session-addressed rich-clipboard rasterization delivering `SessionEvent::RichClipboardReady`.
    #[allow(dead_code)]
    pub fn copy_rich_for_session(
        &self,
        renderer: &ref_canvas::Renderer,
        text: String,
        frame: Vec<u8>,
        sender: SessionSender,
    ) {
        copy_rich_for_session(renderer, text, frame, sender);
    }

    /// Session-addressed batch file save delivering any I/O error as `SessionEvent::Error`.
    #[allow(dead_code)]
    pub fn save_files_for_session(
        &self,
        folder: String,
        files: Vec<(String, Vec<u8>)>,
        sender: SessionSender,
    ) {
        save_files_for_session(folder, files, sender);
    }

    /// Session-addressed clipboard read (returns immediate `Event::Drop`, or reads local paths
    /// off-thread and sends `SessionEvent::Core(Event::Drop(..))` to `sender`).
    #[allow(dead_code)]
    pub fn read_clipboard_for_session(&self, sender: SessionSender) -> Option<Event> {
        read_clipboard_for_session(sender)
    }

    /// Session-addressed Google avatar download/cache delivering `Event::AvatarCached` to `sender`.
    #[allow(dead_code)]
    pub fn fetch_avatar_for_session(&self, url: String, sender: SessionSender) {
        fetch_avatar_for_session(self.root.clone(), url, sender);
    }

    /// Session-addressed URL media fetch guarded by `LibraryCoordinator`.
    #[allow(dead_code)]
    pub fn fetch_for_session(
        &self,
        url: String,
        purpose: String,
        board: Option<String>,
        sender: SessionSender,
    ) {
        fetch_for_session(
            self.root.clone(),
            &self.library_root,
            &self.library_coord,
            url,
            purpose,
            board,
            sender,
        );
    }

    /// Session-addressed board import keyed by `(sender.stamp().session_id, job_id)`.
    #[allow(dead_code)]
    pub fn run_board_import_for_session(
        &self,
        job_id: u64,
        board_id: String,
        name: String,
        bytes: Vec<u8>,
        sender: SessionSender,
    ) {
        run_board_import_for_session(
            &self.library_root,
            &self.library_coord,
            &self.import_cancels,
            job_id,
            board_id,
            name,
            bytes,
            sender,
        );
    }

    /// Cancel a session-addressed board import keyed by `(session_id, job_id)`.
    #[allow(dead_code)]
    pub fn cancel_board_import_for_session(&self, session_id: u64, job_id: u64) {
        self.import_cancels.cancel(session_id, job_id);
    }

    /// Session-addressed dominant-colour sort worker.
    #[allow(dead_code)]
    pub fn compute_dominant_colors_for_session(
        &self,
        job_id: u64,
        board_id: Option<String>,
        hashes: Vec<String>,
        sender: SessionSender,
    ) {
        compute_dominant_colors_for_session(&self.library_root, job_id, board_id, hashes, sender);
    }

    /// Read dropped or picked filesystem paths off-thread and dispatch `Event::File` for each.
    pub fn import_paths(
        &self,
        purpose: String,
        paths: Vec<PathBuf>,
        extensions: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            import_paths_task(this, cx, purpose, paths, extensions).await;
        })
        .detach();
    }

    /// Read dropped filesystem paths off-thread and deliver them as one drop payload, so a batch of
    /// images shares one scale rule and one undo step instead of becoming one file event per path.
    ///
    /// Only for Home and a refused board: a drop on an editable board is bound to that board at input
    /// time by [`Services::prepare_drop_paths`].
    pub fn drop_paths(&self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Studio>) {
        cx.spawn_in(window, async move |this, cx| {
            drop_paths_task(this, cx, paths).await;
        })
        .detach();
    }

    pub fn render_png(
        &self, renderer: &ref_canvas::Renderer, name: String, frame: Vec<u8>,
        window: &mut Window, cx: &mut Context<Studio>,
    ) {
        let (tx, rx) = async_channel::bounded(1);
        renderer.render_image(frame, move |result| { let _ = tx.try_send(result); });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return; };
            let result = result.and_then(|image| {
                let mut bytes = Vec::new();
                {
                    let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
                    encoder.set_color(png::ColorType::Rgba);
                    encoder.set_depth(png::BitDepth::Eight);
                    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
                    writer.write_image_data(&image.rgba).map_err(|e| e.to_string())?;
                }
                Ok(bytes)
            });
            let _ = this.update_in(cx, |studio, window, cx| match result {
                Ok(bytes) => studio.services.save_file(name, bytes, window, cx),
                Err(error) => studio.set_error(error, cx),
            });
        }).detach();
    }

    /// Rasterize the selection for the clipboard alongside its private items payload.
    pub fn copy_rich(
        &self, renderer: &ref_canvas::Renderer, text: String, frame: Vec<u8>,
        window: &mut Window, cx: &mut Context<Studio>,
    ) {
        let (tx, rx) = async_channel::bounded(1);
        renderer.render_image(frame, move |result| { let _ = tx.try_send(result); });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return; };
            let png_bytes = result.ok().and_then(|image| {
                let mut bytes = Vec::new();
                {
                    let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
                    encoder.set_color(png::ColorType::Rgba);
                    encoder.set_depth(png::BitDepth::Eight);
                    encoder.write_header().ok()?.write_image_data(&image.rgba).ok()?;
                }
                Some(bytes)
            });
            let _ = this.update_in(cx, |studio, _, cx| {
                studio.services.write_clipboard_rich(text, png_bytes, cx);
            });
        }).detach();
    }

    /// Copy the private items payload when there is no canvas render.
    pub fn copy_rich_text(&self, text: String, cx: &mut Context<Studio>) {
        self.write_clipboard_rich(text, None, cx);
    }

    /// Write one clipboard item with the MiRef payload and its PNG render (platform decides support).
    pub fn write_clipboard_rich(&self, text: String, png: Option<Vec<u8>>, cx: &mut Context<Studio>) {
        if text.is_empty() && png.is_none() {
            return;
        }
        platform::write_clipboard_rich(text, png, cx);
    }

    /// Write each `(name, bytes)` file into `folder` off the UI thread.
    pub fn save_files(
        &self, folder: String, files: Vec<(String, Vec<u8>)>,
        window: &mut Window, cx: &mut Context<Studio>,
    ) {
        if files.is_empty() {
            return;
        }
        let root = self.library_root.read().unwrap().clone();
        cx.spawn_in(window, async move |this, cx| {
            let wrote = cx
                .background_executor()
                .spawn(async move {
                    let dir = std::path::PathBuf::from(&folder);
                    let paths: Vec<_> = files.iter().map(|(name, _)| dir.join(name)).collect();
                    let store = crate::store::FileStore::with_root(root);
                    ref_core::linked_images::carry::check_export_destinations(&store, &paths)?;
                    for (path, (_, bytes)) in paths.iter().zip(files) {
                        crate::store::atomic_write_strict(path, &bytes)?;
                    }
                    Ok::<(), std::io::Error>(())
                })
                .await;
            if let Err(err) = wrote {
                let _ = this.update_in(cx, |studio, _, cx| {
                    studio.set_error(ref_core::i18n::trf("Could not save file: {error}", &[("error", &err.to_string())]), cx);
                });
            }
        })
        .detach();
    }

    /// Open a native save dialog and write `bytes` to the chosen path.
    pub fn save_file(
        &self,
        name: String,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        self.save_file_inner(name, bytes, None, false, window, cx);
    }

    /// Open a native save dialog for Save As, write `bytes`, and rename the open board to the
    /// chosen file stem when the write succeeds.
    pub fn save_file_as(
        &self,
        name: String,
        bytes: Vec<u8>,
        board_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        self.save_file_inner(name, bytes, board_id, true, window, cx);
    }

    fn save_file_inner(
        &self,
        name: String,
        bytes: Vec<u8>,
        board_id: Option<String>,
        rename_on_save: bool,
        window: &mut Window,
        cx: &mut Context<Studio>,
    ) {
        let slot = Slot::for_save(&name);
        let dir = self
            .start_dir(
                slot,
                dirs::picture_dir()
                    .or_else(dirs::desktop_dir)
                    .or_else(dirs::home_dir),
            )
            .unwrap_or_else(|| PathBuf::from("."));
        let remember = self.remember_handle();
        let root = self.library_root.read().unwrap().clone();
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            let receiver = platform::save_file_dialog_for_window(Some(window), &dir, &name);
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Some(path)) = receiver.recv().await else {
                    return;
                };
                remember.file(slot, &path);
                let stem = path.file_stem().and_then(|s| s.to_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                let wrote = cx
                    .background_executor()
                    .spawn(async move {
                        let store = crate::store::FileStore::with_root(root);
                        ref_core::linked_images::carry::check_export_destinations(&store, std::slice::from_ref(&path))?;
                        crate::store::atomic_write_strict(&path, &bytes)
                    })
                    .await;
                let _ = this.update_in(cx, |studio, window, cx| match wrote {
                    Ok(()) if rename_on_save => {
                        if let Some(stem) = stem
                            && studio.core.board_id() == board_id.as_deref()
                        {
                            studio.dispatch_event(
                                ref_core::Event::Ui(
                                    ref_core::ui::Panel::TopBar,
                                    "topbar:title".into(),
                                    ref_core::ui::Value::Text(stem),
                                ),
                                window,
                                cx,
                            );
                        }
                    }
                    Ok(()) => {}
                    Err(err) => {
                        studio.set_error(ref_core::i18n::trf("Could not save file: {error}", &[("error", &err.to_string())]), cx);
                    }
                });
            })
            .detach();
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let receiver = cx.prompt_for_new_path(&dir, Some(&name));
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(Some(path))) = receiver.await else {
                    return;
                };
                remember.file(slot, &path);
                let stem = path.file_stem().and_then(|s| s.to_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
                let wrote = cx
                    .background_executor()
                    .spawn(async move {
                        let store = crate::store::FileStore::with_root(root);
                        ref_core::linked_images::carry::check_export_destinations(&store, std::slice::from_ref(&path))?;
                        crate::store::atomic_write_strict(&path, &bytes)
                    })
                    .await;
                let _ = this.update_in(cx, |studio, window, cx| match wrote {
                    Ok(()) if rename_on_save => {
                        if let Some(stem) = stem
                            && studio.core.board_id() == board_id.as_deref()
                        {
                            studio.dispatch_event(
                                ref_core::Event::Ui(
                                    ref_core::ui::Panel::TopBar,
                                    "topbar:title".into(),
                                    ref_core::ui::Value::Text(stem),
                                ),
                                window,
                                cx,
                            );
                        }
                    }
                    Ok(()) => {}
                    Err(err) => {
                        studio.set_error(ref_core::i18n::trf("Could not save file: {error}", &[("error", &err.to_string())]), cx);
                    }
                });
            })
            .detach();
        }
    }

    /// Open an owner-scoped save dialog and write `bytes` off-thread, delivering any error to `sender`.
    #[allow(dead_code)]
    pub fn save_file_for_session(
        &self,
        window: Option<&Window>,
        name: String,
        bytes: Vec<u8>,
        sender: SessionSender,
        cx: &mut App,
    ) {
        let slot = Slot::for_save(&name);
        let dir = self
            .start_dir(slot, dirs::desktop_dir().or_else(dirs::home_dir))
            .unwrap_or_else(|| PathBuf::from("."));
        delivery::save_file_for_session(
            window,
            dir,
            name,
            bytes,
            slot,
            self.remember_handle(),
            sender,
            cx,
        );
    }

    /// Open a web URL in the system browser.
    pub fn open_url(&self, url: &str, cx: &mut Context<Studio>) {
        platform::open_url(url, cx);
    }

    /// Open a local file from a note link (`Effect::OpenLocalPath`); failures become an error toast.
    pub fn open_local_path(&self, path: &str, cx: &mut Context<Studio>) {
        if let Err(error) = open_local_path(path) {
            crate::log_sink::write(&format!("error: open local path: {error}"));
            let view = cx.entity();
            cx.defer(move |cx| view.update(cx, |studio, cx| studio.set_error(error, cx)));
        }
    }

    /// Put the selected images on the clipboard as files (`Effect::CopyFiles`, `#113`); failures become an error toast.
    pub fn copy_files(&self, files: &[(String, Vec<u8>)], cx: &mut Context<Studio>) {
        if let Err(error) = platform::write_clipboard_files(files) {
            crate::log_sink::write(&format!("error: copy files: {error}"));
            let view = cx.entity();
            cx.defer(move |cx| view.update(cx, |studio, cx| studio.set_error(error, cx)));
        }
    }

    /// Write an external `.pur` (`Effect::SaveExternalPur`, `#106`/`#107`) off the UI thread; a failure keeps the
    /// previous file and shows an error toast.
    /// The result goes back to the core as `Event::ExternalPurSaved`, which shows a failure and lets a
    /// save-and-close finish only once the file is on disk.
    pub fn save_external_pur(&self, job: crate::session::PurSaveJob, window: &mut Window, cx: &mut Context<Studio>) {
        cx.spawn_in(window, async move |this, cx| {
            let mark = job.mark.clone();
            let wrote = cx.background_executor().spawn(async move { job.write() }).await;
            if let Err(message) = &wrote {
                crate::log_sink::write(&format!("error: {message}"));
            }
            let _ = this.update_in(cx, |studio, window, cx| {
                studio.dispatch_event(
                    ref_core::Event::ExternalPurSaved { mark, error: wrote.err() },
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    /// Copy plain text to the system clipboard.
    pub fn copy_text(&self, text: String, cx: &mut Context<Studio>) {
        platform::write_clipboard_text(text, cx);
    }

    /// Put one image on the clipboard as ONE item: its exact bytes under their type, the private payload when `text`
    /// is set, and next to non-PNG bytes a bounded PNG rendition decoded off the UI thread first.
    pub fn copy_image(&self, bytes: Vec<u8>, mime: String, text: String, cx: &mut Context<Studio>) {
        if mime == "image/png" {
            platform::write_clipboard_image(text, mime, bytes, None, cx);
            return;
        }
        // Claim the clipboard now (private payload + exact bytes) so an immediate paste gets this copy; the bitmap
        // rendition is decoded off the UI thread and added only while nothing newer was copied, here or elsewhere.
        platform::write_clipboard_image(text.clone(), mime.clone(), bytes.clone(), None, cx);
        let claimed = platform::clipboard_stamp();
        cx.spawn(async move |this, cx| {
            let (bytes, compat) = cx
                .background_executor()
                .spawn(async move {
                    let compat = platform::compat_png(&bytes);
                    (bytes, compat)
                })
                .await;
            let Some(compat) = compat else { return };
            let _ = this.update(cx, |_, cx| {
                if platform::clipboard_stamp() == claimed {
                    platform::write_clipboard_image(text, mime, bytes, Some(compat), cx);
                }
            });
        })
        .detach();
    }

    /// Run an interactive screen region capture using `platform::hide_all_for_capture` /
    /// `platform::restore_all_after_capture` and deliver `Event::CapturedRegion` to `sender`.
    #[allow(dead_code)]
    pub fn capture_region_for_session(
        &self,
        window: &Window,
        sender: SessionSender,
        cx: &mut App,
    ) {
        delivery::capture_region_for_session(window, sender, cx);
    }

    /// Read files, raw images, web URLs, HTML, or plain text from the system clipboard as a core `Event::Drop`.
    /// When copied files need disk I/O, reads them off-thread and delivers the event via `drain`.
    pub fn read_clipboard(&self) -> Option<Event> {
        let snapshot = platform::read_clipboard();
        if snapshot.is_empty() {
            return None;
        }
        if !snapshot.has_local_paths() {
            return Some(Event::Drop(snapshot.into_payload_no_files(None, true)));
        }
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let _ = std::thread::Builder::new().name("miref-paste".into()).spawn(move || {
            let payload = snapshot.finish_with_files(Vec::new(), Vec::new(), None, true);
            let _ = tx.send(ServiceEvent::Core(Event::Drop(payload)));
            let _ = wake.try_send(());
        });
        None
    }

    /// Drain all completed background sync, auth, media, and native drag events ready for `Studio`.
    pub fn drain(&mut self) -> Vec<DrainedEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.media_rx.try_recv() {
            match event {
                ServiceEvent::Ready(event) => events.push(event),
                ServiceEvent::Core(event) => events.push(DrainedEvent::Core(event)),
                ServiceEvent::DragEntered(preview) => events.push(DrainedEvent::DragEntered(preview)),
                ServiceEvent::DragExited => events.push(DrainedEvent::DragExited),
                ServiceEvent::DropWithPaths { payload, paths } => {
                    events.push(DrainedEvent::DropWithPaths { payload, paths })
                }
            }
        }
        for event in self.broker.drain(self.sub_id) {
            match event {
                BrokerEvent::Net(incoming) => events.push(DrainedEvent::Core(Event::Net(incoming))),
                BrokerEvent::Auth(incoming) => events.push(DrainedEvent::Core(Event::Auth(incoming))),
                BrokerEvent::Account(incoming) => {
                    events.push(DrainedEvent::Core(Event::Account(incoming)))
                }
                BrokerEvent::Update(status) => events.push(DrainedEvent::Core(Event::UpdateStatus(status))),
                BrokerEvent::Notices(list) => events.push(DrainedEvent::Core(Event::Notices(list))),
                BrokerEvent::OpenUrl(url) => events.push(DrainedEvent::OpenUrl(url)),
                BrokerEvent::QuitForUpdate(handoff) => events.push(DrainedEvent::QuitForUpdate(handoff)),
            }
        }
        events
    }

    /// Unsubscribe this session and shut down the shared sync endpoint if no other subscribers remain.
    pub fn shutdown(&mut self) {
        for flag in self.linked_cancels.lock().unwrap().values() {
            flag.store(true, Ordering::Relaxed);
        }
        self.broker.unsubscribe(self.sub_id);
        self.broker.shutdown_if_idle();
    }

    /// Run `Effect::ImportLinkedImages` off the UI thread under `media_prep`'s worker gate.
    pub fn import_linked_images(&self, job: ref_core::linked_images::ImportJob) {
        let cancel = Arc::new(AtomicBool::new(false));
        let job_id = job.job;
        self.linked_cancels.lock().unwrap().insert(job_id, cancel.clone());
        let cancels = self.linked_cancels.clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let spawned = std::thread::Builder::new().name("miref-link-import".into()).spawn(move || {
            let done = crate::media_prep::prepare_links(&job, &cancel);
            cancels.lock().unwrap().remove(&job_id);
            if let Some(done) = done {
                let _ = tx.send(ServiceEvent::Core(Event::LinkedImported(done)));
                let _ = wake.try_send(());
            }
        });
        if let Err(err) = spawned {
            self.linked_cancels.lock().unwrap().remove(&job_id);
            let _ = self.media_tx.send(ServiceEvent::Core(Event::LinkedImported(
                ref_core::linked_images::ImportDone {
                    job: job_id,
                    board_id: String::new(),
                    links: Vec::new(),
                    failed: vec![ref_core::linked_images::ItemFailure {
                        index: None,
                        name: String::new(),
                        message: ref_core::i18n::trf("Could not read file: {error}", &[("error", &err.to_string())]),
                    }],
                    at: None,
                },
            )));
            let _ = self.wake_tx.try_send(());
        }
    }

    /// Run `Effect::CheckLinkedImages` off the UI thread and report `Event::LinkedChecked`.
    pub fn check_linked_images(&self, job: ref_core::linked_images::CheckJob) {
        let cancel = Arc::new(AtomicBool::new(false));
        let job_id = job.job;
        self.linked_cancels.lock().unwrap().insert(job_id, cancel.clone());
        let cancels = self.linked_cancels.clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let spawned = std::thread::Builder::new().name("miref-link-check".into()).spawn(move || {
            let done = ref_core::linked_images::run_check(&job);
            cancels.lock().unwrap().remove(&job_id);
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(ServiceEvent::Core(Event::LinkedChecked(done)));
                let _ = wake.try_send(());
            }
        });
        if spawned.is_err() {
            self.linked_cancels.lock().unwrap().remove(&job_id);
        }
    }

    /// Run `Effect::MakeSmall` off the UI thread and report `Event::SmallMade`.
    pub fn make_small(&self, job: ref_core::small::Job) {
        let root = self.library_root.read().unwrap().clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let board = job.board.clone();
        let spawned = std::thread::Builder::new().name("miref-small".into()).spawn(move || {
            let made = crate::media_prep::make_small(&crate::store::FileStore::with_root(root), &job);
            let _ = tx.send(ServiceEvent::Core(Event::SmallMade { board: job.board, made }));
            let _ = wake.try_send(());
        });
        if spawned.is_err() {
            let _ = self.media_tx.send(ServiceEvent::Core(Event::SmallMade { board, made: Vec::new() }));
            let _ = self.wake_tx.try_send(());
        }
    }

    /// Run `Effect::ScanLinkedFolder` off the UI thread and report `Event::LinkedFolderScanned`.
    pub fn scan_linked_folder(&self, job: ref_core::linked_images::RelinkScanJob) {
        let cancel = Arc::new(AtomicBool::new(false));
        let job_id = job.job;
        self.linked_cancels.lock().unwrap().insert(job_id, cancel.clone());
        let cancels = self.linked_cancels.clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let spawned = std::thread::Builder::new().name("miref-link-scan".into()).spawn(move || {
            let done = ref_core::linked_images::import::scan_linked_folder(
                &job,
                || cancel.load(Ordering::Relaxed),
            );
            cancels.lock().unwrap().remove(&job_id);
            if let Some(done) = done {
                let _ = tx.send(ServiceEvent::Core(Event::LinkedFolderScanned(done)));
                let _ = wake.try_send(());
            }
        });
        if spawned.is_err() {
            self.linked_cancels.lock().unwrap().remove(&job_id);
        }
    }

    /// Run `Effect::ReadLinkedOriginals` off the UI thread and report `Event::LinkedOriginals`.
    pub fn read_linked_originals(&self, job: ref_core::linked_images::OriginalsJob) {
        let cancel = Arc::new(AtomicBool::new(false));
        let job_id = job.job;
        self.linked_cancels.lock().unwrap().insert(job_id, cancel.clone());
        let cancels = self.linked_cancels.clone();
        let root = self.library_root.read().unwrap().clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let spawned = std::thread::Builder::new().name("miref-link-read".into()).spawn(move || {
            let store = crate::store::FileStore::with_root(root);
            let done = ref_core::linked_images::import::read_originals(
                &job,
                &store,
                || cancel.load(Ordering::Relaxed),
            );
            cancels.lock().unwrap().remove(&job_id);
            if let Some(done) = done {
                let _ = tx.send(ServiceEvent::Core(Event::LinkedOriginals(done)));
                let _ = wake.try_send(());
            }
        });
        if spawned.is_err() {
            self.linked_cancels.lock().unwrap().remove(&job_id);
        }
    }

    /// Cancel an in-flight linked-image job so its result is dropped before reaching core.
    pub fn cancel_linked_job(&self, job_id: u64) {
        if let Some(flag) = self.linked_cancels.lock().unwrap().get(&job_id) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Prepare dropped OS paths when Link mode is active: keep each image's `PathBuf` by input
    /// index before `read_drop_paths` loses it, embed videos, and pass board files through the
    /// normal drop path.
    pub fn prepare_drop_paths_linked(
        &self,
        paths: Vec<PathBuf>,
        target: DropTarget,
        seq: u64,
        link: LinkDropOptions,
    ) -> Result<(), (Vec<PathBuf>, std::io::Error)> {
        let coord_job = match self.library_coord.lock().unwrap().begin_job(JobKind::Import) {
            Ok(id) => id,
            Err(_) => {
                return Err((
                    paths,
                    std::io::Error::other(
                        ref_core::i18n::tr("Cannot import while the library folder is moving.").into_owned(),
                    ),
                ));
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.linked_cancels.lock().unwrap().insert(link.job, cancel.clone());
        let cancels = self.linked_cancels.clone();
        let config_root = self.root.clone();
        let coord = self.library_coord.clone();
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let reading_tx = tx.clone();
        let reading_wake = wake.clone();
        let held = Arc::new(Mutex::new(Some(paths)));
        let moved = held.clone();
        let spawned = std::thread::Builder::new().name("miref-drop-link".into()).spawn(move || {
            let _job_guard = CoordJobGuard { coord, job_id: coord_job };
            let answer = AnswerOnce { tx: tx.clone(), wake: wake.clone(), seq, sent: std::cell::Cell::new(false) };
            let Some(paths) = moved.lock().unwrap().take() else {
                cancels.lock().unwrap().remove(&link.job);
                return;
            };
            let (link_inputs, embed_paths, has_board) = partition_drop_paths(&paths);
            let store = worker_store(config_root, &target);
            if has_board || link_inputs.is_empty() {
                cancels.lock().unwrap().remove(&link.job);
                let (files, errors) = read_drop_paths(&paths, |name| {
                    let label = name.map(ref_core::panels::import_progress::reading_label);
                    let _ = reading_tx.send(ServiceEvent::Ready(DrainedEvent::Reading(label)));
                    let _ = reading_wake.try_send(());
                });
                let payload = ref_core::drop::DropPayload {
                    items: if files.is_empty() {
                        Vec::new()
                    } else {
                        vec![ref_core::drop::DropItem { local_files: files, ..Default::default() }]
                    },
                    errors,
                    at: None,
                    from_paste: false,
                };
                let (primed, drop) = prepare_resolved(&store, &target, payload);
                answer.send(DrainedEvent::DropResolved { seq, target, primed, drop });
                return;
            }
            let job = ref_core::linked_images::ImportJob {
                job: link.job,
                board_id: target.board.clone(),
                inputs: link_inputs,
                max_file_bytes: link.max_file_bytes,
                max_pixels: link.max_pixels,
                at: Some(target.target),
            };
            let done = crate::media_prep::prepare_links(&job, &cancel);
            cancels.lock().unwrap().remove(&link.job);
            let (primed, drop) = if embed_paths.is_empty() {
                (
                    Vec::new(),
                    ref_core::drop::ResolvedDrop {
                        target: Some(target.target),
                        board: Some(target.board.clone()),
                        ..Default::default()
                    },
                )
            } else {
                let (files, errors) = read_drop_paths(&embed_paths, |_| {});
                let payload = ref_core::drop::DropPayload {
                    items: if files.is_empty() {
                        Vec::new()
                    } else {
                        vec![ref_core::drop::DropItem { local_files: files, ..Default::default() }]
                    },
                    errors,
                    at: None,
                    from_paste: false,
                };
                prepare_resolved(&store, &target, payload)
            };
            answer.send(DrainedEvent::DropResolved { seq, target, primed, drop });
            if let Some(done) = done {
                let _ = tx.send(ServiceEvent::Core(Event::LinkedImported(done)));
                let _ = wake.try_send(());
            }
        });
        match spawned {
            Ok(_) => Ok(()),
            Err(err) => {
                self.linked_cancels.lock().unwrap().remove(&link.job);
                self.library_coord.lock().unwrap().finish_job(coord_job);
                match held.lock().unwrap().take() {
                    Some(paths) => Err((paths, err)),
                    None => Err((Vec::new(), std::io::Error::other("drop paths were already taken"))),
                }
            }
        }
    }

    /// Download and disk-cache a Google profile avatar off the UI thread, refreshing at most once a day.
    pub fn fetch_avatar(&self, url: String) {
        let Some(valid_url) = ref_core::access::avatar_fetch_url(&url) else {
            let _ = self.media_tx.send(ServiceEvent::Core(Event::AvatarCached { url, path: None }));
            let _ = self.wake_tx.try_send(());
            return;
        };
        let avatars_dir = self.root.join("avatars");
        let key = blake3::hash(valid_url.as_bytes()).to_hex();
        let cache_path = avatars_dir.join(format!("{key}.img"));
        let max_age = std::time::Duration::from_secs(86_400);
        if let Ok(meta) = std::fs::metadata(&cache_path)
            && meta.len() > 0
            && let Ok(modified) = meta.modified()
            && std::time::SystemTime::now()
                .duration_since(modified)
                .is_ok_and(|age| age < max_age)
        {
            let _ = self.media_tx.send(ServiceEvent::Core(Event::AvatarCached {
                url,
                path: Some(cache_path.to_string_lossy().into_owned()),
            }));
            let _ = self.wake_tx.try_send(());
            return;
        }
        let tx = self.media_tx.clone();
        let wake = self.wake_tx.clone();
        let _ = std::thread::Builder::new().name("miref-avatar".into()).spawn(move || {
            let result = download_avatar_to_cache(&valid_url, &avatars_dir, &cache_path);
            let path = if result.is_ok() {
                Some(cache_path.to_string_lossy().into_owned())
            } else if cache_path.exists() {
                Some(cache_path.to_string_lossy().into_owned())
            } else {
                None
            };
            let _ = tx.send(ServiceEvent::Core(Event::AvatarCached { url, path }));
            let _ = wake.try_send(());
        });
    }

    /// Probe Windows Firewall on a background thread and report LAN inbound rule status to core.
    pub fn check_lan_firewall(&self) {
        self.broker.check_lan_firewall();
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The store a drop worker writes through: the real config root plus the library root captured at
/// input, so a custom folder that disappears is reported (never recreated) and a switch cannot
/// redirect these writes.
fn worker_store(config_root: PathBuf, target: &DropTarget) -> crate::store::FileStore {
    crate::store::FileStore::with_roots(config_root, Arc::new(RwLock::new(target.root.clone())))
}

/// Resolve `payload` for `target` on a worker thread and publish its media blobs, ready to send back
/// as `DrainedEvent::DropResolved`.
fn prepare_resolved(
    store: &crate::store::FileStore,
    target: &DropTarget,
    payload: ref_core::drop::DropPayload,
) -> (Vec<ref_core::library::PrimedMedia>, ref_core::drop::ResolvedDrop) {
    let mut resolved = ref_core::drop::resolve_drop(payload, MAX_MEDIA_FILE_BYTES);
    resolved.target = Some(target.target);
    resolved.board = Some(target.board.clone());
    if let Some(opts) = &target.optimize {
        resolved.optimize_media(opts);
    }
    if !crate::media_prep::keeps_png(target.optimize.as_ref()) { crate::media_prep::pack_drop(&mut resolved); }
    // Take the raw media out (leaving MediaPrimed slots in their place) and prepare it here; boards,
    // URL fetches, embeds and text stay resolved and apply as they are.
    let media = resolved.take_media();
    let prepared = crate::media_prep::prepare_drop(store, &target.board, media);
    let mut failed = prepared.failed;
    failed.sort_unstable_by(|a, b| b.cmp(a));
    for index in failed {
        resolved.entries.remove(index);
    }
    resolved.errors.extend(prepared.errors);
    (prepared.primed, resolved)
}

/// Read dropped paths: reject folders and oversized files, read the rest, and report a board document
/// (`.pur`, `.mir`) as it is read so a blocking reader can show the "Reading …" pill.
fn read_drop_paths(
    paths: &[PathBuf],
    mut reading: impl FnMut(Option<&str>),
) -> (Vec<ref_core::drop::DropFile>, Vec<String>) {
    let mut files = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
        let is_board = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "pur" | "mir"));
        let limit = if is_board { MAX_FILE_BYTES } else { MAX_MEDIA_FILE_BYTES };
        match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => {
                errors.push(ref_core::i18n::tr("Folders cannot be dropped directly. Drop files instead.").into_owned());
                continue;
            }
            Ok(metadata) if metadata.len() > limit => {
                let mb = (limit / 1024 / 1024).to_string();
                errors.push(ref_core::i18n::trf("This file is too large to import (max {mb} MB).", &[("mb", &mb)]));
                continue;
            }
            _ => {}
        }
        if is_board {
            reading(Some(&name));
        }
        let read = std::fs::read(path);
        if is_board {
            reading(None);
        }
        match read {
            Ok(bytes) => {
                crate::open_routing::remember_pur_origin(path, &bytes);
                files.push(ref_core::drop::DropFile { name, bytes });
            }
            Err(err) => errors.push(ref_core::i18n::trf(
                "Could not read file: {error}",
                &[("error", &err.to_string())],
            )),
        }
    }
    (files, errors)
}

/// The "Reading …" label for the first board document in a set of dropped paths.
fn reading_board_label(paths: &[PathBuf]) -> Option<String> {
    paths.iter().find_map(|path| {
        let is_board = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "pur" | "mir"));
        is_board.then(|| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            ref_core::panels::import_progress::reading_label(name)
        })
    })
}

/// Read every dropped path off-thread, then hand the whole batch to the drop path. Read errors travel
/// with the payload so the user still hears about a file that could not be read.
///
/// This is the Home (and refused-board) route: a drop on a board goes straight to
/// [`Services::prepare_drop_paths`], which binds the batch to the board open at input time.
async fn drop_paths_task(
    this: gpui_kit::WeakEntity<Studio>,
    cx: &mut gpui_kit::AsyncWindowContext,
    paths: Vec<PathBuf>,
) {
    // A board document is read whole: show the same "Reading …" pill imports do, since a batch read
    // here cannot report progress any other way.
    let reading = reading_board_label(&paths);
    if let Some(label) = &reading {
        let label = label.clone();
        let _ = this.update_in(cx, |studio, _, cx| {
            studio.set_busy(Some(label), cx);
        });
    }
    let (files, errors) = cx
        .background_executor()
        .spawn(async move { read_drop_paths(&paths, |_| {}) })
        .await;
    if reading.is_some() {
        let _ = this.update_in(cx, |studio, _, cx| {
            studio.set_busy(None, cx);
        });
    }
    if files.is_empty() && errors.is_empty() {
        return;
    }
    let payload = ref_core::drop::DropPayload {
        items: if files.is_empty() {
            Vec::new()
        } else {
            vec![ref_core::drop::DropItem { local_files: files, ..Default::default() }]
        },
        errors,
        at: None,
        from_paste: false,
    };
    let _ = this.update_in(cx, |studio, window, cx| {
        studio.dispatch_drop(payload, window, cx);
    });
}

/// Partition dropped OS paths while preserving each input's original index for Link mode.
/// Returns `(link_inputs, embed_paths, has_board_file)`. Videos always embed; `.pur`/`.mir`
/// board files trigger the board-import path.
pub(crate) fn partition_drop_paths(
    paths: &[PathBuf],
) -> (Vec<ref_core::linked_images::ImportInput>, Vec<PathBuf>, bool) {
    let mut link_inputs = Vec::new();
    let mut embed_paths = Vec::new();
    let mut has_board = false;
    for (index, path) in paths.iter().enumerate() {
        let is_board = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "pur" | "mir"));
        if is_board {
            has_board = true;
            embed_paths.push(path.clone());
        } else if ref_core::linked_images::import::is_video_path(path) {
            embed_paths.push(path.clone());
        } else {
            link_inputs.push(ref_core::linked_images::ImportInput {
                index,
                path: path.clone(),
                name: ref_core::linked_images::import::basename(path),
            });
        }
    }
    (link_inputs, embed_paths, has_board)
}

async fn import_paths_task(
    this: gpui_kit::WeakEntity<Studio>,
    cx: &mut gpui_kit::AsyncWindowContext,
    purpose: String,
    paths: Vec<PathBuf>,
    extensions: Vec<String>,
) {
    let multi = paths.len() > 1;
    let filtered: Vec<PathBuf> = paths
        .into_iter()
        .filter(|path| !multi || extension_allowed(path, &extensions))
        .collect();

    // Forward the picked local path losslessly for Manage Images Embed -> Link (never via Event::File).
    if purpose == ref_core::linked_images::PICK_FILE_PURPOSE {
        if let Some(path) = filtered.first() {
            let path = path.clone();
            let _ = this.update_in(cx, |studio, window, cx| {
                studio.finish_link_file_pick(&path, window, cx);
            });
        }
        return;
    }

    // Route picked images through Link mode when enabled and allowed on the open board;
    // videos and any other purpose always embed through the existing Event::File loop.
    let paths = if purpose == "add-media" {
        let (link_inputs, embed_paths, _) = partition_drop_paths(&filtered);
        if !link_inputs.is_empty() {
            let started = this
                .update_in(cx, |studio, window, cx| {
                    studio.start_linked_import(link_inputs.clone(), None, window, cx)
                })
                .unwrap_or(false);
            if started {
                embed_paths
            } else {
                filtered
            }
        } else {
            filtered
        }
    } else {
        filtered
    };

    for path in paths {
        let is_board = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "pur" | "mir"));
        let limit = if matches!(purpose.as_str(), "import" | "import-page") || (purpose == "drop" && is_board) {
            MAX_FILE_BYTES
        } else {
            MAX_MEDIA_FILE_BYTES
        };
        if let Ok(metadata) = std::fs::metadata(&path) {
            if metadata.is_dir() {
                if !multi {
                    let _ = this.update_in(cx, |studio, _, cx| {
                        studio.set_error(ref_core::i18n::tr("Folders cannot be dropped directly. Drop files instead.").into_owned(), cx);
                    });
                }
                continue;
            }
            if metadata.len() > limit {
                let mb = (limit / 1024 / 1024).to_string();
                let _ = this.update_in(cx, |studio, _, cx| {
                    studio.set_error(
                        ref_core::i18n::trf("This file is too large to import (max {mb} MB).", &[("mb", &mb)]),
                        cx,
                    );
                });
                continue;
            }
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let show_reading = matches!(purpose.as_str(), "import" | "import-page") || (purpose == "drop" && is_board);
        if show_reading {
            let label = ref_core::panels::import_progress::reading_label(&name);
            let _ = this.update_in(cx, |studio, _, cx| {
                studio.set_busy(Some(label), cx);
            });
        }
        let origin_path = path.clone();
        let read = cx
            .background_executor()
            .spawn(async move { std::fs::read(&path) })
            .await;
        let purpose = purpose.clone();
        let alive = this.update_in(cx, |studio, window, cx| {
            if show_reading {
                studio.set_busy(None, cx);
            }
            match read {
                Ok(bytes) => {
                    crate::open_routing::remember_pur_origin(&origin_path, &bytes);
                    if !studio.tabs_enabled()
                        && matches!(purpose.as_str(), "import" | "import-current" | "import-new-tab" | "drop")
                    {
                        studio.begin_external_pur_open(Some(origin_path));
                    }
                    studio.dispatch_event(Event::File { purpose, name, bytes }, window, cx);
                }
                Err(err) => {
                    studio.set_error(ref_core::i18n::trf("Could not read file: {error}", &[("error", &err.to_string())]), cx);
                }
            }
        });
        if alive.is_err() {
            break;
        }
    }
}

fn extension_allowed(path: &Path, extensions: &[String]) -> bool {
    if extensions.is_empty() {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            extensions
                .iter()
                .any(|want| want.trim_start_matches('.').eq_ignore_ascii_case(ext))
        })
}

fn safe_name(raw: &str) -> String {
    let value = raw.trim().trim_matches(['"', '\'']);
    let value = value.rsplit(['/', '\\']).next().unwrap_or("download");
    let mut out: String = value.chars()
        .filter(|c| c.is_ascii_alphanumeric() || ".-_".contains(*c)).collect();
    if out.is_empty() || out == "." || out == ".." { out = "download".into(); }
    out.chars().take(180).collect()
}

fn fetch_url(url: &str) -> Result<(String, Vec<u8>), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| ref_core::i18n::tr("Invalid media URL.").into_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ref_core::i18n::tr("Enter a valid http:// or https:// URL.").into_owned());
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::blocking::Client::builder()
        .tls_backend_rustls()
        .user_agent(ref_core::media::BROWSER_USER_AGENT)
        .redirect(reqwest::redirect::Policy::limited(10))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| ref_core::media::download_error(url, Some(&e.to_string())))?;
    let response = client
        .get(parsed.clone())
        .header(reqwest::header::ACCEPT, ref_core::media::MEDIA_ACCEPT_HEADER)
        .send()
        .map_err(|e| ref_core::media::download_error(url, Some(&e.to_string())))?;
    read_media_response(url, &parsed, response, MAX_MEDIA_FILE_BYTES)
}

/// DNS resolver for automatic fetches: the system resolver, keeping only public addresses, so a
/// public-looking name (or a redirect to one) can never connect to a loopback or private host.
struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> = std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), 0))?
                .filter(|a| ref_core::media::is_public_ip(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} has no public address").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Whether a fetch purpose is an automatic request (PureRef clipboard sources, page-scrape images, `#35`) that
/// must go through [`fetch_public_url`]: public hosts only, re-checked at every redirect hop.
fn uses_public_fetch(purpose: &str) -> bool {
    ref_core::media::is_public_fetch(purpose)
}

/// Fetch a core `Effect::Fetch`: URL downloads may be pages in disguise whose HTML is scraped and
/// followed, so they use [`fetch_public_url`] (PureRef clipboard sources with their smaller cap).
fn fetch_for_purpose(url: &str, purpose: &str) -> Result<(String, Vec<u8>), String> {
    if purpose.starts_with(ref_core::media::PUREREF_FETCH_PREFIX) {
        fetch_public_url(url, ref_core::media::PUREREF_FETCH_MAX_BYTES)
    } else if uses_public_fetch(purpose) {
        fetch_public_url(url, MAX_MEDIA_FILE_BYTES)
    } else {
        fetch_url(url)
    }
}

#[allow(dead_code)] // Called from main.rs glue (v2-desktop-cli-ini-log Summary).
/// Open a local file named by a note link (`Effect::OpenLocalPath`) with its default application. Only
/// existing regular files and folders are opened; `file://` URLs are decoded first.
pub(crate) fn open_local_path(raw: &str) -> Result<(), String> {
    let path = local_link_path(raw).ok_or_else(|| ref_core::i18n::trf("Could not open {path}", &[("path", raw)]))?;
    // A link in a shared board must never launch a program: programs and scripts are only shown in the folder.
    if runs_code(&path) {
        platform::reveal_path(&path);
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = std::process::Command::new("explorer");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    command.arg(&path).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Whether opening `path` with its default application would run code (apps, installers, scripts, shortcuts).
fn runs_code(path: &Path) -> bool {
    const RUNNABLE: [&str; 24] = [
        "app", "exe", "com", "bat", "cmd", "msi", "msix", "ps1", "vbs", "vbe", "js", "jse", "wsf", "scr",
        "lnk", "url", "pif", "cpl", "reg", "jar", "sh", "command", "tool", "workflow",
    ];
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| RUNNABLE.iter().any(|r| e.eq_ignore_ascii_case(r)))
}

#[allow(dead_code)] // Called from main.rs glue (v2-desktop-cli-ini-log Summary).
/// The existing local path a note link names (`file://…`, absolute or `~`-free relative to the cwd).
fn local_link_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    let path = match raw.strip_prefix("file://") {
        Some(rest) => {
            let url = reqwest::Url::parse(&format!("file://{rest}")).ok()?;
            url.to_file_path().ok()?
        }
        None => PathBuf::from(raw),
    };
    let meta = std::fs::metadata(&path).ok()?;
    (meta.is_file() || meta.is_dir()).then_some(path)
}

/// Fetch an automatic (not user-typed) media URL: public http(s) only — checked on the canonical
/// URL before the first request and at every redirect (so an IP literal, which skips DNS, is judged
/// before any connection), on every resolved address by the resolver, and on the connected peer —
/// with no proxy (the peer must be the host itself) and at most `max_bytes` kept.
fn fetch_public_url(url: &str, max_bytes: u64) -> Result<(String, Vec<u8>), String> {
    // The canonical form is what reqwest connects to, so it is also what was checked.
    let checked = ref_core::media::validate_public_http_url(url)?;
    let parsed = reqwest::Url::parse(&checked).map_err(|_| ref_core::i18n::tr("Invalid media URL.").into_owned())?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::blocking::Client::builder()
        .tls_backend_rustls()
        .user_agent(ref_core::media::BROWSER_USER_AGENT)
        .no_proxy()
        .dns_resolver(Arc::new(PublicOnlyResolver))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("too many redirects")
            } else if ref_core::media::validate_public_http_url(attempt.url().as_str()).is_ok() {
                attempt.follow()
            } else {
                attempt.error("redirect to a non-public address")
            }
        }))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| ref_core::media::download_error(url, Some(&e.to_string())))?;
    let response = client
        .get(parsed.clone())
        .header(reqwest::header::ACCEPT, ref_core::media::MEDIA_ACCEPT_HEADER)
        .send()
        .map_err(|e| ref_core::media::download_error(url, Some(&e.to_string())))?;
    if !response.remote_addr().is_some_and(|a| ref_core::media::is_public_ip(a.ip())) {
        return Err(ref_core::media::download_error(url, Some("non-public address")));
    }
    read_media_response(url, &parsed, response, max_bytes)
}

/// Read a media download of at most `max_bytes` (refused early on a larger `Content-Length`).
fn read_media_response(
    url: &str,
    parsed: &reqwest::Url,
    response: reqwest::blocking::Response,
    max_bytes: u64,
) -> Result<(String, Vec<u8>), String> {
    let too_large = || {
        if max_bytes == MAX_MEDIA_FILE_BYTES {
            return ref_core::i18n::tr("This media file is too large to import (max 512 MB).").into_owned();
        }
        let mb = (max_bytes / 1024 / 1024).to_string();
        ref_core::i18n::trf("This file is too large to import (max {mb} MB).", &[("mb", &mb)])
    };
    let status = response.status();
    if !status.is_success() {
        return Err(ref_core::media::download_error(
            url,
            Some(&format!("HTTP {}", status.as_u16())),
        ));
    }
    if response.content_length().is_some_and(|n| n > max_bytes) {
        return Err(too_large());
    }
    let header_name = response.headers().get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok()).and_then(|v| v.split("filename=").nth(1)).map(safe_name);
    let mut bytes = Vec::new();
    let mut limited = response.take(max_bytes + 1);
    std::io::Read::read_to_end(&mut limited, &mut bytes)
        .map_err(|e| ref_core::media::download_error(url, Some(&e.to_string())))?;
    if bytes.len() as u64 > max_bytes {
        return Err(too_large());
    }
    let name = header_name
        .or_else(|| parsed.path_segments().and_then(|mut s| s.next_back()).map(safe_name))
        .unwrap_or_else(|| "download".into());
    Ok((name, bytes))
}

fn download_avatar_to_cache(url: &str, dir: &Path, dest: &Path) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let response = client.get(url).send().map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    const MAX_AVATAR_BYTES: u64 = 2 * 1024 * 1024;
    let mut bytes = Vec::new();
    let mut limited = response.take(MAX_AVATAR_BYTES + 1);
    std::io::Read::read_to_end(&mut limited, &mut bytes).map_err(|e| e.to_string())?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_AVATAR_BYTES {
        return Err("invalid avatar size".into());
    }
    if crate::ui_custom::sniff_image_format(&bytes).is_none() {
        return Err("unsupported avatar image format".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".tmp-{}-{seq}", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

const LAST_DIRS_FILE: &str = "last-dirs.json";

/// Updates the remembered dialog folders and persists them next to `settings.json`.
#[derive(Clone)]
pub(crate) struct RememberDirs {
    dirs: Arc<Mutex<LastDirs>>,
    path: PathBuf,
}

impl RememberDirs {
    pub(crate) fn file(&self, slot: Slot, chosen: &Path) {
        let mut dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        if dirs.remember_file(slot, chosen) {
            let _ = std::fs::write(&self.path, dirs.to_json());
        }
    }
}

/// Acquire a [`JobKind::Import`] lease on `library_coord`, verify `target_root` is still active,
/// and publish fetched media bytes via [`crate::media_prep::prepare_fetched`].
///
/// Acquiring the lease only after the HTTP download finishes ensures slow downloads never block a
/// library-root migration while guaranteeing blob writes never race `run_library_migration`.
fn prepare_fetched_guarded(
    config_root: &Path,
    library_coord: &Arc<Mutex<LibraryCoordinator>>,
    target_root: &Path,
    board: &str,
    bytes: &[u8],
    optimize: Option<&ref_core::library::AutoOptimize>,
) -> Result<Option<crate::media_prep::PreparedFetch>, String> {
    let coord_job = {
        let mut coord = library_coord.lock().unwrap();
        if coord.root() != target_root {
            return Err(
                ref_core::i18n::tr("The library folder changed before the download finished. Try again.")
                    .into_owned(),
            );
        }
        coord.begin_job(JobKind::Import).map_err(|_| {
            ref_core::i18n::tr("Cannot import while the library folder is moving.").into_owned()
        })?
    };
    let _job_guard = CoordJobGuard { coord: library_coord.clone(), job_id: coord_job };
    let store = crate::store::FileStore::with_roots(
        config_root.to_path_buf(),
        Arc::new(RwLock::new(target_root.to_path_buf())),
    );
    Ok(crate::media_prep::prepare_fetched(&store, board, bytes, optimize))
}

fn encode_rgba_png(image: &ref_canvas::RenderedImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&image.rgba).map_err(|e| e.to_string())?;
    }
    Ok(bytes)
}

/// Cancel and drain active transfer/import jobs via [`LibraryCoordinator`], then move/switch the
/// library root using `move_library_dir_persisting` / `save_library_folder`.
///
/// Any probe, drain or copy failure retains the previous root and reopens the coordinator job gate.
pub(crate) fn run_library_migration(
    config_root: &Path,
    library_root: &Arc<RwLock<PathBuf>>,
    library_coord: &Arc<Mutex<LibraryCoordinator>>,
    transfers: &TransferCoordinator,
    import_cancels: &ImportCancels,
    trimmed_folder: &str,
    move_boards: bool,
) -> Result<(), String> {
    let is_default = trimmed_folder.is_empty();
    let target = if is_default { config_root.to_path_buf() } else { PathBuf::from(trimmed_folder) };

    crate::store::FileStore::probe_library_root(&target, is_default)
        .map_err(|e| e.to_string())?;

    let mig_id = {
        let mut coord = library_coord.lock().unwrap();
        match coord.begin_migration(&target) {
            Ok(id) => id,
            Err(crate::workspace::library::Refused::SameRoot) => return Ok(()),
            Err(crate::workspace::library::Refused::MigrationRunning) => {
                return Err(ref_core::i18n::tr("A library folder switch is already in progress.").into_owned());
            }
            Err(_) => {
                return Err(ref_core::i18n::tr("Could not start library switch.").into_owned());
            }
        }
    };

    // Cancel any running transfers and board imports so the old root drains cleanly before copying.
    transfers.cancel_all();
    import_cancels.cancel_all();

    // Wait briefly for cancelled workers to finish releasing their `LibraryCoordinator` job leases.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let drained = library_coord.lock().unwrap().drained(mig_id);
        if drained {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let mut coord = library_coord.lock().unwrap();
            if let Some(cancelled_id) = coord.cancel_migration() {
                coord.worker_stopped(cancelled_id);
            }
            return Err(ref_core::i18n::tr(
                "Active media jobs are still finishing. Try switching the library folder again.",
            )
            .into_owned());
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    if let Err(err) = library_coord.lock().unwrap().begin_copy(mig_id) {
        let mut coord = library_coord.lock().unwrap();
        if let Some(cancelled_id) = coord.cancel_migration() {
            coord.worker_stopped(cancelled_id);
        }
        return Err(format!("Could not begin library copy: {err:?}"));
    }

    let config_store = crate::store::FileStore::with_roots(
        config_root.to_path_buf(),
        library_root.clone(),
    );
    let outcome: Result<(), String> = if move_boards {
        let old_root = library_root.read().unwrap().clone();
        ref_core::library::move_library_dir_persisting(
            &old_root,
            &target,
            &config_store,
            trimmed_folder,
            || {
                *library_root.write().unwrap() = target.clone();
            },
        )
        .map_err(|e| format!("{e:#}"))
    } else {
        ref_core::library::save_library_folder(&config_store, trimmed_folder)
            .map(|()| {
                *library_root.write().unwrap() = target.clone();
            })
            .map_err(|e| format!("{e:#}"))
    };

    let _ = library_coord.lock().unwrap().finish_migration(mig_id, outcome.clone());
    outcome
}

/// Session-addressed off-thread board import (tracks a [`JobKind::Import`] lease and delivers
/// `ImportStep` / `ImportFinish` to `sender` rather than a window handle, keyed by
/// `(sender.stamp().session_id, job_id)` in the process-wide [`ImportCancels`] registry).
#[allow(dead_code, clippy::too_many_arguments)]
pub fn run_board_import_for_session(
    library_root: &Arc<RwLock<PathBuf>>,
    library_coord: &Arc<Mutex<LibraryCoordinator>>,
    import_cancels: &Arc<ImportCancels>,
    job_id: u64,
    board_id: String,
    name: String,
    bytes: Vec<u8>,
    sender: SessionSender,
) {
    let session_id = sender.stamp().session_id;
    let coord_job = match library_coord.lock().unwrap().begin_job(JobKind::Import) {
        Ok(id) => id,
        Err(_) => {
            let _ = sender.send(SessionEvent::Core(Event::ImportFinish {
                job_id,
                result: Err(ref_core::i18n::tr("Cannot import while the library folder is moving.").into_owned()),
            }));
            return;
        }
    };
    let cancel = Arc::new(AtomicBool::new(false));
    import_cancels.insert(session_id, job_id, cancel.clone());
    let cancels = import_cancels.clone();
    let coord = library_coord.clone();
    let root = library_root.read().unwrap().clone();
    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-import".into()).spawn(move || {
        struct ImportGuard {
            session_id: u64,
            job_id: u64,
            cancels: Arc<ImportCancels>,
            _job: CoordJobGuard,
        }
        impl Drop for ImportGuard {
            fn drop(&mut self) {
                self.cancels.remove(self.session_id, self.job_id);
            }
        }
        let _guard = ImportGuard {
            session_id,
            job_id,
            cancels,
            _job: CoordJobGuard { coord, job_id: coord_job },
        };
        let mut last_sent = std::time::Instant::now() - Duration::from_secs(1);
        let mut last_warnings = 0usize;
        let mut last_phase = String::new();
        let prepared = ref_core::library::prepare_board_import(&board_id, &name, bytes, |step| {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let now = std::time::Instant::now();
            let important = step.media_done == 0
                || (step.media_total > 0 && step.media_done >= step.media_total)
                || step.warnings.len() != last_warnings
                || step.phase != last_phase;
            if important || now.duration_since(last_sent) >= Duration::from_millis(60) {
                last_sent = now;
                last_warnings = step.warnings.len();
                last_phase = step.phase.clone();
                let _ = worker_sender.send(SessionEvent::Core(Event::ImportStep {
                    job_id,
                    phase: step.phase,
                    media_done: step.media_done,
                    media_total: step.media_total,
                    notes: step.notes,
                    dropped_images: step.dropped_images,
                    warnings: step.warnings,
                }));
            }
            !cancel.load(Ordering::Relaxed)
        });
        let outcome = match prepared {
            Ok(mut data) => {
                let store = crate::store::FileStore::with_root(root.clone());
                let mut write_err = None;
                for (hash, blob) in std::mem::take(&mut data.blobs) {
                    if cancel.load(Ordering::Relaxed) {
                        write_err = Some(String::new());
                        break;
                    }
                    if let Some(rel) = ref_core::library::blob_path(Some(&board_id), &hash) {
                        use ref_core::Store as _;
                        if let Err(err) = store.write(&rel, &blob) {
                            write_err = Some(ref_core::i18n::trf(
                                "Could not save imported media: {error}",
                                &[("error", &err.to_string())],
                            ));
                            break;
                        }
                    }
                }
                match write_err {
                    Some(_) if cancel.load(Ordering::Relaxed) => {
                        let _ = std::fs::remove_dir_all(root.join("boards").join(&board_id));
                        None
                    }
                    Some(msg) => {
                        let _ = std::fs::remove_dir_all(root.join("boards").join(&board_id));
                        Some(Err(msg))
                    }
                    None => Some(Ok(data)),
                }
            }
            Err(_) if cancel.load(Ordering::Relaxed) => {
                let _ = std::fs::remove_dir_all(root.join("boards").join(&board_id));
                None
            }
            Err(err) => {
                let _ = std::fs::remove_dir_all(root.join("boards").join(&board_id));
                Some(Err(format!("{err:#}")))
            }
        };
        if let Some(result) = outcome {
            let _ = worker_sender.send(SessionEvent::Core(Event::ImportFinish { job_id, result }));
        }
    });
    if let Err(err) = spawned {
        import_cancels.remove(session_id, job_id);
        library_coord.lock().unwrap().finish_job(coord_job);
        let _ = sender.send(SessionEvent::Core(Event::ImportFinish {
            job_id,
            result: Err(ref_core::i18n::trf(
                "Could not start import: {error}",
                &[("error", &err.to_string())],
            )),
        }));
    }
}

/// Signal a running session-addressed board import to abort and clean up.
#[allow(dead_code)]
pub fn cancel_board_import_for_session(
    import_cancels: &ImportCancels,
    session_id: u64,
    job_id: u64,
) {
    import_cancels.cancel(session_id, job_id);
}

/// Session-addressed off-thread URL media fetch (guards its blob-write phase with
/// [`LibraryCoordinator`] and delivers `Fetched` / `File` / `FileFailed` to `sender`).
#[allow(dead_code)]
pub fn fetch_for_session(
    config_root: PathBuf,
    library_root: &Arc<RwLock<PathBuf>>,
    library_coord: &Arc<Mutex<LibraryCoordinator>>,
    url: String,
    purpose: String,
    board: Option<String>,
    sender: SessionSender,
) {
    let target_root = library_root.read().unwrap().clone();
    let target_board = board.clone();
    let coord = library_coord.clone();
    let failed_purpose = purpose.clone();
    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-fetch".into()).spawn(move || {
        let result = fetch_for_purpose(&url, &purpose);
        let event = match result {
            Ok((name, bytes)) => match board.as_deref() {
                Some(board) => match prepare_fetched_guarded(
                    &config_root,
                    &coord,
                    &target_root,
                    board,
                    &bytes,
                    None,
                ) {
                    Ok(Some(prepared)) => SessionEvent::Fetched {
                        purpose,
                        name,
                        prepared,
                        board: target_board,
                        root: target_root,
                    },
                    Ok(None) => SessionEvent::Core(Event::File { purpose, name, bytes }),
                    Err(message) => SessionEvent::Core(Event::FileFailed { purpose, message }),
                },
                None => SessionEvent::Core(Event::File { purpose, name, bytes }),
            },
            Err(message) => SessionEvent::Core(Event::FileFailed { purpose, message }),
        };
        let _ = worker_sender.send(event);
    });
    if spawned.is_err() {
        let _ = sender.send(SessionEvent::Core(Event::FileFailed {
            purpose: failed_purpose,
            message: String::new(),
        }));
    }
}

/// Session-addressed off-thread dominant-colour worker.
#[allow(dead_code)]
pub fn compute_dominant_colors_for_session(
    library_root: &Arc<RwLock<PathBuf>>,
    job_id: u64,
    board_id: Option<String>,
    hashes: Vec<String>,
    sender: SessionSender,
) {
    let root = library_root.read().unwrap().clone();
    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-color-sort".into()).spawn(move || {
        use ref_core::Store as _;
        let store = crate::store::FileStore::with_root(root);
        let colors = hashes
            .into_iter()
            .map(|hash| {
                let bytes = ref_core::library::blob_path(board_id.as_deref(), &hash)
                    .and_then(|p| store.read(&p))
                    .or_else(|| {
                        board_id.as_ref()?;
                        ref_core::library::legacy_blob_path(&hash).and_then(|p| store.read(&p))
                    });
                let rgb = bytes.and_then(|b| ref_core::color::dominant_color_from_bytes(&b));
                (hash, rgb)
            })
            .collect();
        let _ = worker_sender.send(SessionEvent::Core(Event::DominantColors { job_id, colors }));
    });
    if spawned.is_err() {
        let _ = sender.send(SessionEvent::Core(Event::DominantColors {
            job_id,
            colors: Vec::new(),
        }));
    }
}

/// Session-addressed off-thread drop preparation guarded by [`LibraryCoordinator`], delivering
/// `DropResolved` / `DropFailed` to `sender`.
#[allow(dead_code)]
pub fn prepare_drop_for_session(
    config_root: PathBuf,
    library_coord: Arc<Mutex<LibraryCoordinator>>,
    payload: ref_core::drop::DropPayload,
    target: DropTarget,
    seq: u64,
    sender: SessionSender,
) -> Result<(), (ref_core::drop::DropPayload, std::io::Error)> {
    let coord_job = match library_coord.lock().unwrap().begin_job(JobKind::Import) {
        Ok(id) => id,
        Err(_) => {
            return Err((
                payload,
                std::io::Error::other(
                    ref_core::i18n::tr("Cannot import while the library folder is moving.")
                        .into_owned(),
                ),
            ));
        }
    };
    let held = Arc::new(Mutex::new(Some(payload)));
    let moved = held.clone();
    let coord = library_coord.clone();
    let spawned = std::thread::Builder::new().name("miref-drop-prepare".into()).spawn(move || {
        let _job_guard = CoordJobGuard { coord, job_id: coord_job };
        let answer = SessionAnswerOnce::new(sender, seq);
        let Some(payload) = moved.lock().unwrap().take() else { return };
        let store = worker_store(config_root, &target);
        let (primed, drop) = prepare_resolved(&store, &target, payload);
        answer.send(SessionEvent::DropResolved { seq, target, primed, drop });
    });
    match spawned {
        Ok(_) => Ok(()),
        Err(err) => {
            library_coord.lock().unwrap().finish_job(coord_job);
            match held.lock().unwrap().take() {
                Some(payload) => Err((payload, err)),
                None => Err((
                    ref_core::drop::DropPayload::default(),
                    std::io::Error::other("drop payload was already taken"),
                )),
            }
        }
    }
}

/// Session-addressed off-thread drop-path reader & blob preparer guarded by [`LibraryCoordinator`],
/// delivering `Reading` / `DropResolved` / `DropFailed` to `sender`.
#[allow(dead_code)]
pub fn prepare_drop_paths_for_session(
    config_root: PathBuf,
    library_coord: Arc<Mutex<LibraryCoordinator>>,
    paths: Vec<PathBuf>,
    target: DropTarget,
    seq: u64,
    sender: SessionSender,
) -> Result<(), (Vec<PathBuf>, std::io::Error)> {
    let coord_job = match library_coord.lock().unwrap().begin_job(JobKind::Import) {
        Ok(id) => id,
        Err(_) => {
            return Err((
                paths,
                std::io::Error::other(
                    ref_core::i18n::tr("Cannot import while the library folder is moving.")
                        .into_owned(),
                ),
            ));
        }
    };
    let held = Arc::new(Mutex::new(Some(paths)));
    let moved = held.clone();
    let coord = library_coord.clone();
    let reading_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-drop-prepare".into()).spawn(move || {
        let _job_guard = CoordJobGuard { coord, job_id: coord_job };
        let answer = SessionAnswerOnce::new(sender, seq);
        let Some(paths) = moved.lock().unwrap().take() else { return };
        let store = worker_store(config_root, &target);
        let (files, errors) = read_drop_paths(&paths, |name| {
            let label = name.map(ref_core::panels::import_progress::reading_label);
            let _ = reading_sender.send(SessionEvent::Reading(label));
        });
        let payload = ref_core::drop::DropPayload {
            items: if files.is_empty() {
                Vec::new()
            } else {
                vec![ref_core::drop::DropItem { local_files: files, ..Default::default() }]
            },
            errors,
            at: None,
            from_paste: false,
        };
        let (primed, drop) = prepare_resolved(&store, &target, payload);
        answer.send(SessionEvent::DropResolved { seq, target, primed, drop });
    });
    match spawned {
        Ok(_) => Ok(()),
        Err(err) => {
            library_coord.lock().unwrap().finish_job(coord_job);
            match held.lock().unwrap().take() {
                Some(paths) => Err((paths, err)),
                None => Err((
                    Vec::new(),
                    std::io::Error::other("drop paths were already taken"),
                )),
            }
        }
    }
}

/// Session-addressed counterpart to [`Services::prepare_drop_paths_linked`].
#[allow(dead_code)]
pub fn prepare_drop_paths_for_session_linked(
    config_root: PathBuf,
    library_coord: Arc<Mutex<LibraryCoordinator>>,
    paths: Vec<PathBuf>,
    target: DropTarget,
    seq: u64,
    link: LinkDropOptions,
    cancel: Arc<AtomicBool>,
    sender: SessionSender,
) -> Result<(), (Vec<PathBuf>, std::io::Error)> {
    let coord_job = match library_coord.lock().unwrap().begin_job(JobKind::Import) {
        Ok(id) => id,
        Err(_) => {
            return Err((
                paths,
                std::io::Error::other(
                    ref_core::i18n::tr("Cannot import while the library folder is moving.")
                        .into_owned(),
                ),
            ));
        }
    };
    let held = Arc::new(Mutex::new(Some(paths)));
    let moved = held.clone();
    let coord = library_coord.clone();
    let reading_sender = sender.clone();
    let event_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-drop-link".into()).spawn(move || {
        let _job_guard = CoordJobGuard { coord, job_id: coord_job };
        let answer = SessionAnswerOnce::new(sender, seq);
        let Some(paths) = moved.lock().unwrap().take() else { return };
        let (link_inputs, embed_paths, has_board) = partition_drop_paths(&paths);
        let store = worker_store(config_root, &target);
        if has_board || link_inputs.is_empty() {
            let (files, errors) = read_drop_paths(&paths, |name| {
                let label = name.map(ref_core::panels::import_progress::reading_label);
                let _ = reading_sender.send(SessionEvent::Reading(label));
            });
            let payload = ref_core::drop::DropPayload {
                items: if files.is_empty() {
                    Vec::new()
                } else {
                    vec![ref_core::drop::DropItem { local_files: files, ..Default::default() }]
                },
                errors,
                at: None,
                from_paste: false,
            };
            let (primed, drop) = prepare_resolved(&store, &target, payload);
            answer.send(SessionEvent::DropResolved { seq, target, primed, drop });
            return;
        }
        let job = ref_core::linked_images::ImportJob {
            job: link.job,
            board_id: target.board.clone(),
            inputs: link_inputs,
            max_file_bytes: link.max_file_bytes,
            max_pixels: link.max_pixels,
            at: Some(target.target),
        };
        let done = crate::media_prep::prepare_links(&job, &cancel);
        let (primed, drop) = if embed_paths.is_empty() {
            (
                Vec::new(),
                ref_core::drop::ResolvedDrop {
                    target: Some(target.target),
                    board: Some(target.board.clone()),
                    ..Default::default()
                },
            )
        } else {
            let (files, errors) = read_drop_paths(&embed_paths, |_| {});
            let payload = ref_core::drop::DropPayload {
                items: if files.is_empty() {
                    Vec::new()
                } else {
                    vec![ref_core::drop::DropItem { local_files: files, ..Default::default() }]
                },
                errors,
                at: None,
                from_paste: false,
            };
            prepare_resolved(&store, &target, payload)
        };
        answer.send(SessionEvent::DropResolved { seq, target, primed, drop });
        if let Some(done) = done {
            let _ = event_sender.send(SessionEvent::Core(Event::LinkedImported(done)));
        }
    });
    match spawned {
        Ok(_) => Ok(()),
        Err(err) => {
            library_coord.lock().unwrap().finish_job(coord_job);
            match held.lock().unwrap().take() {
                Some(paths) => Err((paths, err)),
                None => Err((
                    Vec::new(),
                    std::io::Error::other("drop paths were already taken"),
                )),
            }
        }
    }
}

/// Session-addressed off-thread file reader for `DeliveryFollowUp::ImportPaths`: delivers
/// `SessionEvent::Reading`, `SessionEvent::Core(Event::File { .. })`, and `SessionEvent::Error`
/// to `sender` regardless of tab switches or tear-off.
#[allow(dead_code)]
pub fn import_paths_for_session(
    purpose: String,
    paths: Vec<PathBuf>,
    extensions: Vec<String>,
    sender: SessionSender,
) {
    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-import-paths".into()).spawn(move || {
        let multi = paths.len() > 1;
        for path in paths {
            if multi && !extension_allowed(&path, &extensions) {
                continue;
            }
            let is_board = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "pur" | "mir"));
            let limit = if matches!(purpose.as_str(), "import" | "import-page") || (purpose == "drop" && is_board) {
                MAX_FILE_BYTES
            } else {
                MAX_MEDIA_FILE_BYTES
            };
            if let Ok(metadata) = std::fs::metadata(&path) {
                if metadata.is_dir() {
                    if !multi {
                        let _ = worker_sender.send(SessionEvent::Error(
                            ref_core::i18n::tr(
                                "Folders cannot be dropped directly. Drop files instead.",
                            )
                            .into_owned(),
                        ));
                    }
                    continue;
                }
                if metadata.len() > limit {
                    let mb = (limit / 1024 / 1024).to_string();
                    let _ = worker_sender.send(SessionEvent::Error(ref_core::i18n::trf(
                        "This file is too large to import (max {mb} MB).",
                        &[("mb", &mb)],
                    )));
                    continue;
                }
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            let show_reading = matches!(purpose.as_str(), "import" | "import-page") || (purpose == "drop" && is_board);
            if show_reading {
                let label = ref_core::panels::import_progress::reading_label(&name);
                let _ = worker_sender.send(SessionEvent::Reading(Some(label)));
            }
            let read = std::fs::read(&path);
            if show_reading {
                let _ = worker_sender.send(SessionEvent::Reading(None));
            }
            let delivered = match read {
                Ok(bytes) => {
                    crate::open_routing::remember_pur_origin(&path, &bytes);
                    worker_sender.send(SessionEvent::Core(Event::File {
                        purpose: purpose.clone(),
                        name,
                        bytes,
                    }))
                }
                Err(err) => worker_sender.send(SessionEvent::Error(ref_core::i18n::trf(
                    "Could not read file: {error}",
                    &[("error", &err.to_string())],
                ))),
            };
            if !delivered {
                break;
            }
        }
    });
    if let Err(err) = spawned {
        let _ = sender.send(SessionEvent::Error(ref_core::i18n::trf(
            "Could not read file: {error}",
            &[("error", &err.to_string())],
        )));
    }
}

/// Session-addressed off-thread path reader for drops on Home or a refused board: delivers
/// `SessionEvent::Reading` and `SessionEvent::Core(Event::Drop(..))` to `sender`.
#[allow(dead_code)]
pub fn drop_paths_for_session(paths: Vec<PathBuf>, sender: SessionSender) {
    let reading = reading_board_label(&paths);
    if let Some(label) = &reading {
        let _ = sender.send(SessionEvent::Reading(Some(label.clone())));
    }
    let clear_reading = reading.is_some();
    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-drop-paths".into()).spawn(move || {
        let (files, errors) = read_drop_paths(&paths, |_| {});
        if clear_reading {
            let _ = worker_sender.send(SessionEvent::Reading(None));
        }
        if files.is_empty() && errors.is_empty() {
            return;
        }
        let payload = ref_core::drop::DropPayload {
            items: if files.is_empty() {
                Vec::new()
            } else {
                vec![ref_core::drop::DropItem { local_files: files, ..Default::default() }]
            },
            errors,
            at: None,
            from_paste: false,
        };
        let _ = worker_sender.send(SessionEvent::Core(Event::Drop(payload)));
    });
    if let Err(err) = spawned {
        if clear_reading {
            let _ = sender.send(SessionEvent::Reading(None));
        }
        let _ = sender.send(SessionEvent::Error(ref_core::i18n::trf(
            "Could not read file: {error}",
            &[("error", &err.to_string())],
        )));
    }
}

/// Session-addressed off-screen PNG export: rasterizes via `renderer.render_image` and delivers
/// `SessionEvent::PngReady` (or `SessionEvent::Error`) to `sender`.
#[allow(dead_code)]
pub fn render_png_for_session(
    renderer: &ref_canvas::Renderer,
    name: String,
    frame: Vec<u8>,
    sender: SessionSender,
) {
    renderer.render_image(frame, move |result| {
        let event = match result.and_then(|image| encode_rgba_png(&image)) {
            Ok(bytes) => SessionEvent::PngReady { name, bytes },
            Err(error) => SessionEvent::Error(error),
        };
        let _ = sender.send(event);
    });
}

/// Session-addressed rich-clipboard rasterization: delivers `SessionEvent::RichClipboardReady`
/// to `sender` (falling back to `png: None` if rendering or encoding fails).
#[allow(dead_code)]
pub fn copy_rich_for_session(
    renderer: &ref_canvas::Renderer,
    text: String,
    frame: Vec<u8>,
    sender: SessionSender,
) {
    renderer.render_image(frame, move |result| {
        let png = result.ok().and_then(|image| encode_rgba_png(&image).ok());
        let _ = sender.send(SessionEvent::RichClipboardReady { text, png });
    });
}

/// Session-addressed batch file save into `folder` off the UI thread; delivers any write or spawn
/// failure as `SessionEvent::Error`.
#[allow(dead_code)]
pub fn save_files_for_session(
    folder: String,
    files: Vec<(String, Vec<u8>)>,
    sender: SessionSender,
) {
    if files.is_empty() {
        return;
    }
    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-save-files".into()).spawn(move || {
        let dir = PathBuf::from(&folder);
        for (name, bytes) in &files {
            if let Err(err) = std::fs::write(dir.join(name), bytes) {
                let _ = worker_sender.send(SessionEvent::Error(ref_core::i18n::trf(
                    "Could not save file: {error}",
                    &[("error", &err.to_string())],
                )));
                return;
            }
        }
    });
    if let Err(err) = spawned {
        let _ = sender.send(SessionEvent::Error(ref_core::i18n::trf(
            "Could not save file: {error}",
            &[("error", &err.to_string())],
        )));
    }
}

/// Session-addressed clipboard read: returns an immediate `Event::Drop` when no file I/O is needed,
/// or reads copied local file paths off-thread and delivers `SessionEvent::Core(Event::Drop(..))`
/// to `sender`.
#[allow(dead_code)]
pub fn read_clipboard_for_session(sender: SessionSender) -> Option<Event> {
    let snapshot = platform::read_clipboard();
    if snapshot.is_empty() {
        return None;
    }
    if !snapshot.has_local_paths() {
        return Some(Event::Drop(snapshot.into_payload_no_files(None, true)));
    }
    let worker_sender = sender.clone();
    let spawned = std::thread::Builder::new().name("miref-paste".into()).spawn(move || {
        let payload = snapshot.finish_with_files(Vec::new(), Vec::new(), None, true);
        let _ = worker_sender.send(SessionEvent::Core(Event::Drop(payload)));
    });
    if let Err(err) = spawned {
        let _ = sender.send(SessionEvent::Error(ref_core::i18n::trf(
            "Could not read file: {error}",
            &[("error", &err.to_string())],
        )));
    }
    None
}

/// Session-addressed Google profile avatar fetch/cache delivering `Event::AvatarCached` to `sender`.
#[allow(dead_code)]
pub fn fetch_avatar_for_session(config_root: PathBuf, url: String, sender: SessionSender) {
    let Some(valid_url) = ref_core::access::avatar_fetch_url(&url) else {
        let _ = sender.send(SessionEvent::Core(Event::AvatarCached { url, path: None }));
        return;
    };
    let avatars_dir = config_root.join("avatars");
    let key = blake3::hash(valid_url.as_bytes()).to_hex();
    let cache_path = avatars_dir.join(format!("{key}.img"));
    let max_age = Duration::from_secs(86_400);
    if let Ok(meta) = std::fs::metadata(&cache_path)
        && meta.len() > 0
        && let Ok(modified) = meta.modified()
        && std::time::SystemTime::now()
            .duration_since(modified)
            .is_ok_and(|age| age < max_age)
    {
        let _ = sender.send(SessionEvent::Core(Event::AvatarCached {
            url,
            path: Some(cache_path.to_string_lossy().into_owned()),
        }));
        return;
    }
    let worker_sender = sender.clone();
    let worker_url = url.clone();
    let worker_cache = cache_path.clone();
    let spawned = std::thread::Builder::new().name("miref-avatar".into()).spawn(move || {
        let result = download_avatar_to_cache(&valid_url, &avatars_dir, &worker_cache);
        let path = if result.is_ok() || worker_cache.exists() {
            Some(worker_cache.to_string_lossy().into_owned())
        } else {
            None
        };
        let _ = worker_sender.send(SessionEvent::Core(Event::AvatarCached {
            url: worker_url,
            path,
        }));
    });
    if spawned.is_err() {
        let path = cache_path.exists().then(|| cache_path.to_string_lossy().into_owned());
        let _ = sender.send(SessionEvent::Core(Event::AvatarCached { url, path }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::delivery::DeliveryHub;
    use crate::workspace::WindowId;

    #[test]
    fn page_scrape_fetches_use_the_public_only_fetcher_and_local_links_must_exist() {
        let prefix = ref_core::media::PUREREF_FETCH_PREFIX;
        let public = ref_core::media::PUBLIC_FETCH_PREFIX;
        assert!(uses_public_fetch(&format!("{prefix}7")) && uses_public_fetch(&format!("{prefix}8:64x48")));
        assert!(uses_public_fetch(&format!("{public}7")), "dropped, pasted and typed URLs are public-only");
        assert!(!uses_public_fetch("thumb:7"));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ref sheet.png");
        std::fs::write(&file, b"x").unwrap();
        let url = reqwest::Url::from_file_path(&file).unwrap();
        assert_eq!(local_link_path(url.as_str()), Some(file.clone()));
        assert_eq!(local_link_path(file.to_str().unwrap()), Some(file));
        assert_eq!(local_link_path(dir.path().join("gone.png").to_str().unwrap()), None);
        assert!(runs_code(Path::new("/x/Setup.EXE")) && runs_code(Path::new("/x/Tool.app")));
        assert!(!runs_code(Path::new("/x/ref.png")) && !runs_code(Path::new("/x/scene.pur")));
    }

    #[test]
    fn automatic_fetch_never_connects_to_a_private_destination() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        // Literal, shorthand, full-width-digit and trailing-dot forms of the loopback listener.
        for host in ["127.0.0.1", "127.1", "0x7f.0.0.1", "\u{ff11}\u{ff12}\u{ff17}.0.0.1", "127.0.0.1.", "[::ffff:127.0.0.1]"] {
            let url = format!("http://{host}:{port}/a.png");
            assert!(fetch_public_url(&url, 1024).is_err(), "{url}");
        }
        assert!(
            matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "a refused destination received no connection"
        );
        // Names are resolved through the public-only resolver (redirect hops included).
        let name: reqwest::dns::Name = "localhost".parse().unwrap();
        assert!(futures::executor::block_on(reqwest::dns::Resolve::resolve(&PublicOnlyResolver, name)).is_err());
    }

    #[test]
    fn service_wake_survives_transient_owner_failures_and_stops_when_closed() {
        use std::cell::Cell;
        use std::future::Future as _;
        use std::pin::pin;
        use std::task::{Context as TaskContext, Poll, Waker};

        let (tx, rx) = async_channel::bounded(1);
        let mut outcomes = [
            OwnerUpdate::Retry,
            OwnerUpdate::Retry,
            OwnerUpdate::Delivered,
            OwnerUpdate::Delivered,
            OwnerUpdate::Closed,
        ].into_iter();
        let attempts = Cell::new(0);
        let yields = Cell::new(0);
        let mut pump = pin!(pump_service_wakes(
            rx,
            || {
                attempts.set(attempts.get() + 1);
                outcomes.next().unwrap()
            },
            async || yields.set(yields.get() + 1),
        ));
        let mut cx = TaskContext::from_waker(Waker::noop());

        tx.try_send(()).unwrap();
        assert_eq!(pump.as_mut().poll(&mut cx), Poll::Pending);
        assert_eq!(yields.get(), 2);
        assert_eq!(attempts.get(), 3, "the original wake must reach the registered owner");

        tx.try_send(()).unwrap();
        assert_eq!(pump.as_mut().poll(&mut cx), Poll::Pending);
        assert_eq!(attempts.get(), 4, "later wakes still reach the owner");

        tx.try_send(()).unwrap();
        assert_eq!(pump.as_mut().poll(&mut cx), Poll::Ready(()));
        assert_eq!(attempts.get(), 5);
    }

    #[test]
    fn reading_dropped_paths_reports_folders_failures_and_board_reads() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("a.png");
        std::fs::write(&image, b"image bytes").unwrap();
        let board = dir.path().join("board.pur");
        std::fs::write(&board, b"board bytes").unwrap();
        let missing = dir.path().join("gone.png");
        let mut labels = Vec::new();
        let (files, errors) = read_drop_paths(
            &[dir.path().to_owned(), image, board, missing],
            |label| labels.push(label.map(str::to_owned)),
        );
        assert_eq!(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["a.png", "board.pur"]);
        assert_eq!(files[1].bytes, b"board bytes");
        assert_eq!(errors.len(), 2, "the folder and the missing file are reported: {errors:?}");
        // Only the board document shows the "Reading …" pill, and it is cleared straight after: a
        // large `.pur`/`.mir` read must not look like a frozen window.
        assert_eq!(labels, [Some("board.pur".to_owned()), None]);
    }

    #[test]
    fn library_migration_cancels_active_transfers_and_persists_new_root() {
        let tmp = tempfile::tempdir().unwrap();
        let config_root = tmp.path().join("config");
        let old_root = tmp.path().join("lib-old");
        let new_root = tmp.path().join("lib-new");
        std::fs::create_dir_all(old_root.join("boards").join("b1")).unwrap();
        std::fs::write(old_root.join("boards").join("b1").join("board.json"), b"{}").unwrap();
        std::fs::create_dir_all(&config_root).unwrap();
        std::fs::create_dir_all(&new_root).unwrap();

        let library_root = Arc::new(RwLock::new(old_root.clone()));
        let library_coord = Arc::new(Mutex::new(LibraryCoordinator::new(&old_root)));
        let transfers = Arc::new(TransferCoordinator::new());
        let import_cancels = Arc::new(ImportCancels::new());

        // Register a real active transfer cancel handle in TransferCoordinator so `cancel_all()`
        // cancels and drains it before `move_library_dir_persisting` runs.
        let job_id = library_coord.lock().unwrap().begin_job(JobKind::Transfer).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let worker_coord = library_coord.clone();
        transfers.insert_for_test((1, 0), cancel, job_id);
        let worker_transfers = transfers.clone();
        let handle = std::thread::spawn(move || {
            while !worker_cancel.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            worker_transfers.remove_for_test((1, 0));
            worker_coord.lock().unwrap().finish_job(job_id);
        });

        let result = run_library_migration(
            &config_root,
            &library_root,
            &library_coord,
            &transfers,
            &import_cancels,
            new_root.to_str().unwrap(),
            true,
        );
        handle.join().unwrap();
        assert_eq!(result, Ok(()));
        assert_eq!(*library_root.read().unwrap(), new_root);
        assert_eq!(library_coord.lock().unwrap().root(), new_root.as_path());
        assert_eq!(library_coord.lock().unwrap().generation(), 2);
        assert!(new_root.join("boards").join("b1").join("board.json").is_file());
        // `move_library_dir_persisting` wrote `libraryFolder` into `<config_root>/settings.json`.
        let settings = std::fs::read_to_string(config_root.join("settings.json")).unwrap();
        assert!(settings.contains("libraryFolder"), "settings persisted: {settings}");
    }

    #[test]
    fn import_cancels_keyed_by_session_and_job_id_prevent_cross_tab_collisions() {
        let cancels = ImportCancels::new();
        let tab_a = Arc::new(AtomicBool::new(false));
        let tab_b = Arc::new(AtomicBool::new(false));

        // Both tabs start their per-Core import counter at job_id == 1.
        cancels.insert(10, 1, tab_a.clone());
        cancels.insert(20, 1, tab_b.clone());
        assert_eq!(cancels.active_count(), 2);

        cancels.cancel(10, 1);
        assert!(tab_a.load(Ordering::Relaxed));
        assert!(!tab_b.load(Ordering::Relaxed), "cancelling Tab A job 1 must not touch Tab B job 1");

        cancels.cancel_all();
        assert!(tab_b.load(Ordering::Relaxed), "migration cancel_all cancels every tab's import");
        cancels.remove(10, 1);
        cancels.remove(20, 1);
        assert_eq!(cancels.active_count(), 0);
    }

    #[test]
    fn binding_gen_filter_rejects_unmounted_zero_and_mismatched_generations() {
        // Legacy unconfigured single-window mode remains permissive.
        assert!(should_accept_binding_gen(BINDING_GEN_UNCONFIGURED, 0));
        assert!(should_accept_binding_gen(BINDING_GEN_UNCONFIGURED, 1));
        // Configured unmounted (`0`) rejects everything.
        assert!(!should_accept_binding_gen(0, 0));
        assert!(!should_accept_binding_gen(0, 1));
        // Configured active generation accepts only exact non-zero match.
        assert!(!should_accept_binding_gen(2, 0));
        assert!(!should_accept_binding_gen(2, 1));
        assert!(should_accept_binding_gen(2, 2));
    }

    #[test]
    fn drop_and_fetch_workers_serialize_against_library_migration() {
        let tmp = tempfile::tempdir().unwrap();
        let old_root = tmp.path().join("old");
        let new_root = tmp.path().join("new");
        std::fs::create_dir_all(old_root.join("boards").join("b1")).unwrap();
        std::fs::create_dir_all(&new_root).unwrap();

        let coord = Arc::new(Mutex::new(LibraryCoordinator::new(&old_root)));
        let _mig = coord.lock().unwrap().begin_migration(&new_root).unwrap();

        let mut hub: DeliveryHub<WindowId> = DeliveryHub::new();
        let sender = hub.register(7, 1, None, false);
        let target = DropTarget { board: "b1".into(), root: old_root.clone(), target: [0.0, 0.0], optimize: None };

        assert!(
            prepare_drop_for_session(
                tmp.path().to_path_buf(),
                coord.clone(),
                ref_core::drop::DropPayload::default(),
                target.clone(),
                0,
                sender.clone(),
            )
            .is_err(),
            "prepare_drop_for_session must refuse while library migration is running"
        );
        assert!(
            prepare_drop_paths_for_session(
                tmp.path().to_path_buf(),
                coord.clone(),
                vec![tmp.path().join("a.png")],
                target,
                1,
                sender,
            )
            .is_err(),
            "prepare_drop_paths_for_session must refuse while library migration is running"
        );
        assert!(
            prepare_fetched_guarded(tmp.path(), &coord, &old_root, "b1", b"not-written", None).is_err(),
            "fetch blob-write phase must refuse while library migration is running"
        );
    }

    #[test]
    fn session_addressed_import_drop_save_and_avatar_workers_deliver_via_hub() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hub: DeliveryHub<WindowId> = DeliveryHub::new();
        let sender = hub.register(55, 1, None, false);
        let wake = hub.wake_receiver();

        // 1. import_paths_for_session emits Reading(Some), Reading(None), Event::File for a .pur file.
        let pur = tmp.path().join("demo.pur");
        std::fs::write(&pur, b"pur-bytes").unwrap();
        import_paths_for_session("import".into(), vec![pur], vec![], sender.clone());
        let mut saw_reading_on = false;
        let mut saw_reading_off = false;
        let mut saw_file = false;
        let session = crate::session::BoardSession::init(
            ref_core::Core::new(Box::new(crate::store::FileStore::with_root(tmp.path().to_path_buf())), 55),
            55,
        );
        while !(saw_reading_on && saw_reading_off && saw_file) {
            let sid = wake.recv_blocking().unwrap();
            assert_eq!(sid, 55);
            for ev in hub.drain_for_session(&session, None) {
                match ev {
                    SessionEvent::Reading(Some(_)) => saw_reading_on = true,
                    SessionEvent::Reading(None) => saw_reading_off = true,
                    SessionEvent::Core(Event::File { purpose, name, bytes }) => {
                        assert_eq!(purpose, "import");
                        assert_eq!(name, "demo.pur");
                        assert_eq!(bytes, b"pur-bytes");
                        saw_file = true;
                    }
                    _ => {}
                }
            }
        }

        // 2. drop_paths_for_session delivers Event::Drop.
        let img = tmp.path().join("pic.png");
        std::fs::write(&img, b"png-data").unwrap();
        drop_paths_for_session(vec![img], sender.clone());
        let mut saw_drop = false;
        while !saw_drop {
            let _ = wake.recv_blocking().unwrap();
            for ev in hub.drain_for_session(&session, None) {
                if matches!(ev, SessionEvent::Core(Event::Drop(_))) {
                    saw_drop = true;
                }
            }
        }

        // 3. save_files_for_session writes files off-thread and reports write failures.
        let out_dir = tmp.path().join("saved");
        std::fs::create_dir_all(&out_dir).unwrap();
        save_files_for_session(
            out_dir.to_string_lossy().into_owned(),
            vec![("note.txt".into(), b"hello".to_vec())],
            sender.clone(),
        );
        // Save to a nonexistent directory to verify SessionEvent::Error delivery.
        save_files_for_session(
            tmp.path().join("does-not-exist").to_string_lossy().into_owned(),
            vec![("fail.txt".into(), b"x".to_vec())],
            sender.clone(),
        );
        let mut saw_err = false;
        while !saw_err {
            let _ = wake.recv_blocking().unwrap();
            for ev in hub.drain_for_session(&session, None) {
                if matches!(ev, SessionEvent::Error(_)) {
                    saw_err = true;
                }
            }
        }

        // 4. fetch_avatar_for_session rejects non-Google URLs immediately via SessionEvent::Core.
        fetch_avatar_for_session(
            tmp.path().to_path_buf(),
            "https://example.invalid/avatar.png".into(),
            sender,
        );
        let mut saw_avatar = false;
        while !saw_avatar {
            let _ = wake.recv_blocking().unwrap();
            for ev in hub.drain_for_session(&session, None) {
                if matches!(ev, SessionEvent::Core(Event::AvatarCached { path: None, .. })) {
                    saw_avatar = true;
                }
            }
        }
    }

    #[test]
    fn partition_and_session_linked_drop_keep_index_and_embed_videos() {
        let tmp = tempfile::tempdir().unwrap();
        let img_a = tmp.path().join("a.png");
        let vid = tmp.path().join("b.mp4");
        let img_c = tmp.path().join("c.png");
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 4, 4);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&[9u8; 4 * 4 * 4]).unwrap();
        }
        let h = blake3::hash(&png_bytes).to_hex().to_string();
        std::fs::write(&img_a, &png_bytes).unwrap();
        std::fs::write(&vid, b"not-real-mp4").unwrap();
        std::fs::write(&img_c, &png_bytes).unwrap();

        let (link_inputs, embed_paths, has_board) =
            partition_drop_paths(&[img_a.clone(), vid.clone(), img_c.clone()]);
        assert!(!has_board);
        assert_eq!(link_inputs.len(), 2);
        assert_eq!(link_inputs[0].index, 0);
        assert_eq!(link_inputs[1].index, 2);
        assert_eq!(embed_paths, vec![vid.clone()]);

        let mut hub: DeliveryHub<WindowId> = DeliveryHub::new();
        let wake = hub.wake_receiver();
        let sender = hub.register(77, 1, None, false);
        let session = crate::session::BoardSession::init(
            ref_core::Core::new(Box::new(crate::store::FileStore::with_root(tmp.path().to_path_buf())), 77),
            77,
        );
        let coord = Arc::new(Mutex::new(LibraryCoordinator::new(tmp.path().to_path_buf())));
        let target = DropTarget {
            board: "b1".into(),
            root: tmp.path().to_path_buf(),
            target: [10.0, 20.0],
            optimize: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        prepare_drop_paths_for_session_linked(
            tmp.path().to_path_buf(),
            coord,
            vec![img_a, vid, img_c],
            target,
            1,
            LinkDropOptions {
                job: 7,
                max_file_bytes: MAX_MEDIA_FILE_BYTES,
                max_pixels: u64::MAX,
            },
            cancel,
            sender,
        )
        .unwrap();

        let mut saw_drop = false;
        let mut saw_linked = false;
        while !(saw_drop && saw_linked) {
            let _ = wake.recv_blocking().unwrap();
            for ev in hub.drain_for_session(&session, None) {
                match ev {
                    SessionEvent::DropResolved { .. } => saw_drop = true,
                    SessionEvent::Core(Event::LinkedImported(done)) => {
                        assert_eq!(done.job, 7);
                        assert_eq!(done.links.len(), 2);
                        assert_eq!(done.links[0].index, 0);
                        assert_eq!(done.links[1].index, 2);
                        saw_linked = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            !tmp.path()
                .join(ref_core::library::blob_path(Some("b1"), &h).unwrap())
                .exists(),
            "linked drop worker must not write H blob"
        );
    }
}
