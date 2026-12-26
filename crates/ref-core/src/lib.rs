//! Shared tool, action, shortcut, and settings logic without a UI dependency.
//!
//! Media shell contract: apply every [`Effect::Media`] to the item's GIF/video decoder, and report
//! position/duration with [`Event::MediaProgress`]. Stop commands also arrive on board switches and
//! deletion. Fetch direct URLs with a streaming media-size cap, then echo the opaque purpose in
//! [`Event::File`] or [`Event::FileFailed`]; stale replies are ignored. Hosted video URLs remain linked.
//! [`Effect::RenderPng`] asks for a transparent, chrome-free render of only the supplied items at the
//! supplied world rectangle and scale, followed by a save dialog. [`Effect::SaveFile`] already contains
//! the complete SVG, bundle, or archive; the shell must preserve its suggested filename.
//! The player bar is [`ui::Panel::Player`]; the empty stage and drop hint are [`ui::Panel::Empty`].
//! Place `toasts:busy`, `toasts:startup-error` and `toasts:update-banner` independently using
//! their demo CSS.
//! Report file drag entry/exit with [`Event::DragFiles`] or [`Core::set_dragging_files`] for previews.
/// Action metadata and availability.
/// Built for a board inside another app's page (cargo feature `embed`).
pub(crate) const EMBED: bool = cfg!(feature = "embed");

/// The item still shows the words it was created with.
fn holds_placeholder(item: &ref_editor::Node) -> bool {
    let (english, local) = match item.kind {
        Kind::Note => ("Your next idea", crate::i18n::tr("Your next idea")),
        Kind::Text => ("Add your thoughts", crate::i18n::tr("Add your thoughts")),
        Kind::Chip => ("#tag", crate::i18n::tr("#tag")),
        _ => return false,
    };
    item.text == english || item.text == local
}

/// First line of an entry point an embedded board never needs: there it returns at once with the empty answer, and
/// nothing behind it is linked. In every other build it is nothing.
macro_rules! cut {
    () => {
        if crate::EMBED {
            return Default::default();
        }
    };
}

pub mod action;
/// Adapter capabilities declared by the hosting shell.
pub mod caps;
pub use caps::Capabilities;
pub use library::MediaLimits;
pub use modes::{AppWindow, WindowLevel};
/// Viewport camera projection, zooming, and board fitting.
pub mod camera;
pub mod focus;
pub mod fuzzy;
/// Colour maths and per-picker HSV state.
pub mod color;
/// Perceptual duplicate image detection and selection.
pub mod dedup;
/// View modes, window requests, slideshow ordering and grid snapping.
pub mod modes;
/// Board document and preview state.
pub mod doc;
/// Separate synced CRDT document for board and item comments (`boards/<id>/comments.loro`).
pub mod comments_doc;
/// Per-commit Ed25519 author signatures and verification for Loro documents.
pub mod op_sign;
/// Item editing commands and style helpers.
pub mod edit;
pub mod embed;
/// Pure pointer and wheel gesture state machine.
pub mod gesture;
/// Group background fill geometry and picking.
pub mod group_fill;
/// Mouse and pen navigation presets (pan/zoom button mapping).
pub mod nav;
/// Screen-space presentation of active item moves.
pub mod drag_view;
/// Interface language catalogs and runtime string translation.
pub mod i18n;
/// Variable-width Pen geometry and live stroke input.
pub mod ink;
/// Shortcut parsing and resolution.
pub mod keys;
/// Ink that follows the image it was drawn on.
pub mod attach;
/// Item-level board operations.
pub mod ops;
/// Selection alignment, normalization and packing.
pub mod arrange;
/// Pure item resizing ported from Studio.
pub mod resize;
/// Hit testing, marquee selection, and corner handles.
pub mod select;
/// Arrowheads, dots and bars at the ends of connectors and lines.
pub mod heads;
/// Procedural vector geometry for parametric shapes, stroke styles, handles, and shape text insets.
pub mod markup;
/// Freehand smoothing and single-stroke geometric shape recognition.
pub mod sketch;
/// Reaction sticker artwork.
pub mod sticker;
/// Table alternating colour styles, custom saved styles, and cell hit-testing.
pub mod table_style;
/// Text measurement and fitting shared by shells.
pub mod text;
/// Validated desktop settings.
pub mod settings;
/// Canvas colours shared by every shell.
pub mod theme;
/// Tool metadata and placement defaults.
pub mod tool;
/// Rotation, crop, mirror, and transform helpers.
pub mod transform;
/// Shared behaviour of the floating bars: grip, drag, clamp, reset.
pub mod bars;
/// Platform-neutral panel and dialog descriptions.
pub mod ui;
/// Builders and event handlers for each panel.
pub mod panels;
/// Board library: list, create, open, save, rename, delete, recents, blobs, import and export.
pub mod last_dirs;
/// Ephemeral live-edit previews and drafts carried inside peer presence.
pub mod live;
pub mod library;
pub mod optimize_rules;
/// External drag-and-drop and clipboard paste resolution.
pub mod drop;
/// Import a `.pur` / `.mir` board file as a page of the open board.
pub mod pur_page;
/// Media playback state, URL fetching, replacement, source links, and sample board helpers.
pub mod media;
pub(crate) mod purclip;
/// Board and selection export: SVG, PNG render requests, `.mir` bundles, folders and media zips.
pub mod export;
/// Version history: automatic, guard, manual and safety versions with retention.
pub mod versions;
/// Deleted boards, kept for 30 days.
pub mod trash;
/// Linked images: link mode beside embedding (`links.json`, status checks, retention, jobs).
pub mod linked_images;
/// Small copies that stand in for pictures on their way.
#[cfg(all(feature = "cpu-export", not(target_arch = "wasm32")))]
pub mod pack;
pub mod small;
/// Board access: signed member lists, roles, requests and Google identity checks.
pub mod access;
/// Google sign-in state and the messages exchanged with the shell's sign-in flow.
pub mod auth;
/// The account key: first device, adding a device, recovery code.
pub mod akey;
/// One core runs the account work, the others show it.
pub mod hub;
/// The signed-in account's boards on every device.
pub mod devsync;
/// The one name and author id this device uses for presence, cursors and comments.
pub mod identity;
/// Messages exchanged with the shell's network transport (LAN sync).
pub mod net;
/// LAN sync sessions: hosting, joining, doc exchange, presence and blob wants.
pub mod sync;
/// Board keeper client: keep records, kept entries and images (spec docs/specs/2026-11-23-board-keeper.md).
pub mod keep;
/// Signed software update manifest verification and release notes helpers.
pub mod update;
/// Signed server notices, dismissal state and update/notice OS notification decisions.
pub mod notice;
/// Deterministic board fixtures used by native screen comparison harnesses.
pub mod fixtures;

use crate::action::Action;
use crate::camera::Camera;
use crate::doc::Board;
use crate::edit::Edit;
use crate::gesture::{Ctx, Gesture, Outcome, Pointer, Wheel};
use crate::tool::{DrawMode, SelectMode, Tool};
use ref_editor::{Command, CropShape, ImageAdjust, Kind};
pub use ref_editor::TagShape;
use std::collections::BTreeMap;

/// Persistence port implemented by the hosting shell.
pub trait Store {
    /// Device-local file the native writer of `board_id` holds an OS lock on. It must live outside
    /// the (possibly cloud-synced) library so a sync client never uploads, renames or blocks on it,
    /// and every process of this device must resolve the same path for the same library and board.
    /// Stores without native filesystem paths return `None`.
    fn local_lock_path(&self, _board_id: &str) -> std::io::Result<Option<std::path::PathBuf>> {
        Ok(None)
    }
    /// Read a named file when it exists and is readable.
    fn read(&self, name: &str) -> Option<Vec<u8>>;
    /// Whether a named file exists without loading its full contents when the store supports it.
    fn exists(&self, name: &str) -> bool {
        self.read(name).is_some()
    }
    /// Byte size of a named file without reading its full contents when the store supports it.
    fn size(&self, name: &str) -> Option<u64> {
        self.read(name).map(|b| b.len() as u64)
    }
    /// Persist bytes under the given file name, replacing it atomically. Creates parent folders.
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()>;
    /// Publish a content-addressed blob, reusing a complete copy that is already stored, and report
    /// whether bytes were written.
    ///
    /// The backend makes the reuse decision so its own side effects still run (the web store records
    /// which blobs it serves). A stored copy whose length differs from `bytes` is a partial write from
    /// an interrupted copy and is replaced, never trusted. Backends that can verify content (the
    /// desktop store hashes the existing file) also replace a same-sized corrupt copy.
    fn publish_blob(&self, name: &str, bytes: &[u8]) -> std::io::Result<bool> {
        if self.size(name) == Some(bytes.len() as u64) {
            return Ok(false);
        }
        self.write(name, bytes)?;
        Ok(true)
    }
    /// Names directly inside the folder `dir` (files and folders, no path), any order. Empty when missing.
    fn list(&self, _dir: &str) -> Vec<String> {
        Vec::new()
    }
    /// Move a file or a whole folder to a name that is not taken. Desktop does it in one step; elsewhere it is a copy
    /// first, so a failure leaves the original where it was.
    fn rename(&self, from: &str, to: &str) -> std::io::Result<()> {
        fn copy<S: Store + ?Sized>(store: &S, from: &str, to: &str) -> std::io::Result<()> {
            if let Some(bytes) = store.read(from) { return store.write(to, &bytes); }
            store.list(from).iter().try_for_each(|name| copy(store, &format!("{from}/{name}"), &format!("{to}/{name}")))
        }
        copy(self, from, to)?;
        self.remove(from)
    }
    /// Remove a file or a whole folder. A missing name is not an error.
    fn remove(&self, _name: &str) -> std::io::Result<()> {
        Ok(())
    }
}

/// Device services implemented by the hosting shell: clock and this device's sync key.
pub trait Device {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
    /// This device's local time minus UTC, in milliseconds, for showing clock times.
    fn utc_offset_ms(&self) -> i64 { 0 }
    /// This device's sync node id (the public half of its node key, as the transport prints it).
    fn node_id(&self) -> String;
    /// Sign `bytes` with this device's node key (ed25519). Lowercase hex, 128 characters.
    fn sign(&self, bytes: &[u8]) -> String;
    /// Human-readable host machine name used in shared-library board lock files.
    fn machine_name(&self) -> String { String::new() }
    /// Current OS process id used in shared-library board lock files.
    fn process_id(&self) -> u32 { 0 }
    /// Whether process `pid` on this machine is running, and its start stamp, so a board lock left by
    /// a crashed or killed MiRef on this machine is stale at once instead of after the 3-minute rule.
    fn process_state(&self, _pid: u32) -> ProcessState { ProcessState::Unknown }
    /// Default desktop library folder path displayed when `libraryFolder` is empty.
    fn default_library_dir(&self) -> String { String::new() }
    /// Real path of `settings.json` on this device, shown in Settings (`#173`); empty when unknown.
    fn settings_path(&self) -> String { String::new() }
    /// X25519 between this device's node key and `their_public` (a compressed Ed25519 key), for opening sealed
    /// board keys. Shells implement it with `ref_keep::keys::node_dh`.
    fn dh(&self, _their_public: &[u8; 32]) -> Option<[u8; 32]> { None }
}

/// What the shell can tell about one OS process on this machine ([`Device::process_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    /// The shell cannot check processes (web, headless, tests) or the check failed.
    Unknown,
    /// No process with this id is running.
    Gone,
    /// A process with this id is running. `started` is an opaque, platform-specific start stamp
    /// that tells a reused pid apart (`0` when the shell cannot read it).
    Running { started: u64 },
}

/// A device with no clock and no key, used until the shell provides one and in tests.
pub struct NoDevice;

impl Device for NoDevice {
    fn now_ms(&self) -> u64 {
        0
    }
    fn node_id(&self) -> String {
        String::new()
    }
    fn sign(&self, _bytes: &[u8]) -> String {
        String::new()
    }
}

/// Input from a shell or settings UI.
pub enum Event {
    /// Resolve a key using current UI state.
    Key(keys::Chord),
    /// Handle a key press while the shell's inline text editor is active (`Esc` / `⌘Enter` finishes editing).
    TextKey(keys::Chord),
    /// Request an action if it is enabled.
    Run(Action),
    /// Validate and persist a setting change.
    Set(String, settings::Value),
    /// Replace the open board document.
    Open(Board),
    /// Update the usable canvas viewport `[x, y, w, h]` on screen.
    Viewport([f64; 4]),
    /// Begin a pointer interaction at screen coordinates.
    PointerDown(Pointer),
    /// Continue an active pointer interaction.
    PointerMove(Pointer),
    /// Finish an active pointer interaction.
    PointerUp(Pointer),
    /// A coarse pointer stayed still past the hold threshold (500 ms within 8 px on touch).
    ///
    /// Wired to [`gesture::Gesture::hold`] (spec 6.8, E2): selects and arms move on an item,
    /// arms marquee on empty canvas, or opens the context menu if released without movement.
    PointerHold(Pointer),
    /// Cancel an active pointer gesture (e.g. `pointercancel`, lost capture, second touch finger,
    /// or window blur), reverting any live preview or marquee without committing to the document.
    PointerCancel,
    /// Handle wheel zoom or pan input.
    Wheel(Wheel),
    /// Handle trackpad pinch-to-zoom at screen coordinates.
    Pinch {
        /// Screen pixel focal point of the pinch gesture.
        at: [f64; 2],
        /// Fractional zoom delta (scale multiplier is `1.0 + delta`).
        delta: f64,
        /// Alt or Option modifier state (`Alt + Pinch` scales an image inside its crop frame outside crop mode).
        alt: bool,
    },
    /// Apply a toolbar edit to the named item IDs.
    Edit(Vec<String>, Edit),
    /// Commit updated text for an item from the shell text editor.
    Text(String, String),
    /// The shell opened its text box: typing until `TextEnd` is one undo step.
    TextStart,
    /// Character range selected by the text editor; collapsed ranges represent the caret.
    TextSelection(std::ops::Range<usize>),
    /// The shell closed its text box.
    TextEnd,
    /// The user changed a node of a panel tree.
    Ui(ui::Panel, String, ui::Value),
    /// The user pressed a key inside a panel input widget; the core decides navigation or submission.
    UiKey {
        /// Panel owning the input.
        panel: ui::Panel,
        /// Input node ID.
        id: String,
        /// Normalized key chord.
        chord: keys::Chord,
        /// Current draft text in the input.
        text: String,
    },
    /// Sent by the shell about once a second: autosave, version timers, sync flushes.
    Tick,
    /// Open a board from the library by id (also used for the command line).
    OpenBoard(String),
    /// Open a share link (`miref://…` or `https://…`) from a deep link, paste or the command line.
    OpenLink(String),
    /// Execute a routed desktop [`OpenIntent`] on this chosen session without re-emitting an intent.
    ExecuteOpen(OpenSource),
    /// Paste from the system clipboard: MiRef items JSON (from `Effect::Copy`), plain text, or a URL.
    /// Images on the clipboard arrive as `Event::File` with purpose `"paste"`.
    Paste(String),
    /// One external drag-and-drop or rich clipboard paste collected by the shell (promises, raw images, files, URLs, HTML).
    Drop(drop::DropPayload),
    /// Drop or paste whose media blobs were prepared off-thread and already written to `core.store`.
    DropPrepared(drop::PreparedDropPayload),
    /// A drop or paste a shell resolved off the UI thread (see [`drop::ResolvedDrop`]); its media may
    /// already be stored and primed, so the core neither resolves nor hashes a second time.
    DropResolved(drop::ResolvedDrop),
    /// A file the user picked (after `Effect::PickFile`) or dropped: `.pur`, `.mir` or media.
    /// `purpose` echoes the pick request, `"drop"` for drops.
    File {
        /// What the file is for.
        purpose: String,
        /// File name with extension, no folder.
        name: String,
        /// File contents.
        bytes: Vec<u8>,
    },
    /// A URL fetch (or a `replace` pick) whose media the shell already sniffed, hashed and stored
    /// off-thread; its metadata is primed via [`Core::prime_media`] under `hash`. Placing it costs no
    /// second sniff, hash or blob write on the main thread, and no copy of the bytes into the core.
    FilePrepared {
        /// Purpose from the `Effect::Fetch` request.
        purpose: String,
        /// Downloaded file name with extension, no folder.
        name: String,
        /// Content hash of the stored blob.
        hash: String,
    },
    /// A URL fetch failed; echo its opaque purpose so the core clears only that pending request.
    FileFailed {
        /// Purpose from the failed `Effect::Fetch` request.
        purpose: String,
        /// Failure detail reported by the shell.
        message: String,
    },
    /// Something happened on the network transport.
    Net(net::In),
    /// The shell returned the RGBA pixel requested by the eyedropper.
    Pixel([u8; 4]),
    /// The system sampler finished; `None` means the user cancelled.
    ScreenColor { request: u32, rgba: Option<[u8; 4]> },
    /// The shell has no system sampler; use the canvas picker instead.
    ScreenColorUnavailable { request: u32 },
    /// The shell's sign-in flow reported back.
    Auth(auth::In),
    /// Account work shared between the cores of one app.
    Account(hub::In),
    /// The shell's GIF/video decoder reported playback progress and total duration/frames.
    MediaProgress {
        /// Board item ID being played.
        id: String,
        /// Whether playback is currently advancing.
        playing: bool,
        /// Current playback position in seconds (video) or 0-based frame index (GIF).
        time: f64,
        /// Total duration in seconds (video) or total frame count (GIF).
        duration: f64,
    },
    /// External files entered (`true`) or left (`false`) the window during drag-and-drop.
    DragFiles(bool),
    /// The shell's updater reported a software update status transition.
    UpdateStatus(settings::UpdateStatus),
    /// The shell's notice feed published the notices this device should show (already filtered for
    /// the news toggle and the user's dismissals).
    Notices(Vec<notice::Notice>),
    /// A system notification for an update was clicked: apply this status and open Help > About
    /// with the update card first.
    ShowUpdate(settings::UpdateStatus),
    /// Incremental progress from an asynchronous `.pur` / `.mir` board import.
    ImportStep {
        /// Active background import job id.
        job_id: u64,
        /// Optional explicit phase string (empty to derive from counts).
        phase: String,
        /// Media items imported so far.
        media_done: usize,
        /// Total media items discovered.
        media_total: usize,
        /// Notes/text items discovered.
        notes: usize,
        /// Number of images dropped during conversion.
        dropped_images: usize,
        /// Accumulated conversion warnings.
        warnings: Vec<String>,
    },
    /// Completion of an asynchronous `.pur` / `.mir` board import.
    ImportFinish {
        /// Active background import job id.
        job_id: u64,
        /// Prepared board ready to persist and open, or an error description.
        result: Result<library::PreparedBoardImport, String>,
    },
    /// Result of retrying local workspace storage access after [`Effect::RetryStartup`].
    StartupRetried(Result<(), String>),
    /// Result of an interactive screen region capture requested by [`Effect::CaptureRegion`].
    /// `Ok(Some(png_bytes))` adds the image at view centre; `Ok(None)` means cancelled;
    /// `Err(message)` reports a capture or permission failure.
    CapturedRegion(Result<Option<Vec<u8>>, String>),
    /// A folder path the user picked after [`Effect::PickFolder`].
    Folder {
        /// Echoed purpose token from [`Effect::PickFolder`].
        purpose: String,
        /// Chosen filesystem directory path.
        path: String,
    },
    /// Previews prepared for a batch of linked files ([`Effect::ImportLinkedImages`]).
    LinkedImported(linked_images::ImportDone),
    /// Source statuses checked ([`Effect::CheckLinkedImages`]).
    LinkedChecked(linked_images::CheckDone),
    /// Result of [`Effect::MakeSmall`].
    SmallMade { board: String, made: Vec<small::Made> },
    /// A repair folder was scanned ([`Effect::ScanLinkedFolder`]).
    LinkedFolderScanned(linked_images::RelinkScanDone),
    /// Originals read off-thread ([`Effect::ReadLinkedOriginals`]).
    LinkedOriginals(linked_images::OriginalsDone),
    /// Completion of [`Effect::SwitchLibraryFolder`].
    LibraryFolderSwitched {
        /// New configured `libraryFolder` value (empty string for default).
        path: String,
        /// `Ok(())` once active storage switched, or an error description (old folder kept).
        result: Result<(), String>,
    },
    /// Dominant RGB colours computed off-thread for [`Effect::ComputeDominantColors`].
    DominantColors {
        /// Monotonic job id echoed from [`Effect::ComputeDominantColors`].
        job_id: u64,
        /// Per-blob dominant colour (`None` when undecodable or fully transparent).
        colors: Vec<(String, Option<[u8; 3]>)>,
    },
    /// A Google profile avatar finished downloading/caching in the shell (`None` on failure).
    AvatarCached {
        /// Normalized avatar URL that was requested.
        url: String,
        /// Local cached file path (or URL), or `None` if fetching failed.
        path: Option<String>,
    },
    /// Running applications / top-level windows returned by the shell for [`Effect::ListAppWindows`].
    AppWindows(Vec<modes::AppWindow>),
    /// A tracked PureRef held letter (`c`, `d`, `s`, `v`, `z`) was released.
    HeldKeyUp(char),
    // v2 PureRef parity events (docs/plans/2026-12-02-v2.md §2.1).
    /// 3Dconnexion SpaceMouse axes, normalized per report.
    SpaceMouse { dx: f64, dy: f64, dz: f64, rx: f64, ry: f64, rz: f64 },
    /// RGBA sampled on screen for an `Effect::SampleScreenPixel` request.
    ScreenPixel([u8; 4]),
    /// A GIF/video frame extracted for an `Effect::ExtractMediaFrame` request.
    FramePng { id: String, bytes: Vec<u8>, drag_out: bool },
    /// A system-wide hotkey registered by `Effect::SyncGlobalHotkeys` fired.
    GlobalShortcut(Action),
    /// Log text read for an `Effect::ReadLog` request.
    LogContent(String),
    /// The user asked to close the window or tab; the core may prompt about an unsaved scene first.
    CloseRequested,
    /// An `Effect::SaveExternalPur` write finished: `error` is `None` when the file is on disk, else why it
    /// failed (also when the shell had no external `.pur` to write). `mark` identifies the scene revision that
    /// was written so an older periodic save never completes a newer save-and-close.
    ExternalPurSaved { mark: Option<String>, error: Option<String> },
}

/// Requested tab placement for a desktop [`OpenIntent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenDisposition {
    /// Reuse an empty Home tab, otherwise open in a new tab.
    Default,
    /// Explicitly open in the invoking tab (after validation and save preflight).
    CurrentTab,
    /// Explicitly open in a new tab (even from an empty Home tab).
    NewTab,
}

/// Source targeted by a desktop [`OpenIntent`] before any session mutates its board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenSource {
    /// Existing library board ID (`library::valid_id`).
    Board(String),
    /// New blank board (`template == ""`) or starter template (`"three-pages"`, `"hyper-casual"`, `"web"`, `"demo"`).
    Template {
        /// Initial board title.
        title: String,
        /// Template slug (`""` for a blank board).
        template: String,
    },
    /// Share or invite link (`miref://…` or `https://…`).
    Link(String),
    /// `.pur` or `.mir` board file picked or dropped onto the app.
    BoardFile {
        /// Original filename with extension, no folder path.
        name: String,
        /// Raw board file bytes.
        bytes: Vec<u8>,
    },
}

/// Desktop navigation intent emitted when `caps.tabs` is enabled, before mutating the current [`Core`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenIntent {
    /// Board, template, link or board file to open.
    pub source: OpenSource,
    /// Requested tab placement.
    pub disposition: OpenDisposition,
}

/// One selection rectangle for the shell to rasterize into a PNG.
#[derive(Clone, Debug, PartialEq)]
pub struct PngRequest {
    /// World-space rectangle `[x, y, width, height]` to render.
    pub rect: [f64; 4],
    /// Output pixel scale factor clamped to safe texture dimensions.
    pub scale: f64,
    /// Specific item IDs to render, or empty to render every item on the board.
    pub items: Vec<String>,
}

/// Transient readout pill shown near the pointer (colour code, image coordinates, opacity %).
#[derive(Clone, Debug, PartialEq)]
pub struct HudView {
    /// Formatted label displayed inside the pill.
    pub text: String,
    /// Optional RGB colour swatch rendered beside `text`.
    pub swatch: Option<[u8; 3]>,
    /// Anchor position in screen pixels.
    pub at: [f64; 2],
}

/// Work requested from the shell after dispatch.
#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Apply all window flags together. Overlay hides decorations/shadow and clears the canvas;
    /// exiting restores normal decorations/shadow. Opacity is a finite factor in 0..=1.
    Window {
        /// Stacking level of the window (`Normal`, `Top`, `Bottom`, `AboveApp`).
        level: modes::WindowLevel,
        /// Clear the canvas background and render overlay assets only.
        transparent: bool,
        /// Route pointer input to the application beneath this window.
        click_through: bool,
        /// Whole overlay window opacity, including its assets.
        opacity: f64,
    },
    /// Ask the shell for the list of running applications / top-level windows to float above.
    ListAppWindows,
    /// Release shell image textures and decoded image cache, then reload visible assets on demand.
    ReleaseImageCache,
    /// Fetch and cache a Google profile picture off the UI thread (`https`, `*.googleusercontent.com`).
    FetchAvatar {
        /// Normalized avatar URL (`s96`).
        url: String,
    },
    /// Full-screen stage opened (`true`) or closed: the slideshow, including one image opened large.
    /// The web shell enters or leaves browser full screen; desktop may ignore it.
    Fullscreen(bool),
    /// Keep the screen awake while a slideshow plays (`true`), release it when it stops.
    KeepAwake(bool),
    /// The open board's title changed (empty when no board is open), e.g. for the browser tab title.
    Title(String),
    /// Begin the native window drag initiated by the overlay HUD handle.
    DragWindow,
    /// Execute a shell-only action (`EditText`, `ClosePopover`, or a desktop window/tab command).
    Perform(Action),
    /// Redraw camera, grid, sheet, and overlays.
    View,
    /// Redraw modified items or rebuild the scene after deletions.
    Items {
        /// IDs whose content or transform changed.
        changed: Vec<String>,
        /// IDs removed from the board.
        deleted: Vec<String>,
    },
    /// Selection changed and overlays/toolbars should refresh.
    Selection,
    /// Update or clear the world-space marquee rectangle.
    Marquee(Option<[f64; 4]>),
    /// Open the shell's text editor for the given item ID.
    BeginEdit(String),
    /// Close the shell's active inline text editor and return focus to the canvas.
    EndEdit,
    /// Move keyboard focus to a panel input node ID, or back to the canvas when `None`.
    FocusUi(Option<String>),
    /// Settings were updated and saved.
    SettingsChanged,
    /// Validation, commit, or persistence failed.
    Error(String),
    /// A short message for a toast (success or information).
    Notice(String),
    /// A board was opened or closed: the shell rebuilds the canvas and sets the window title.
    BoardChanged,
    /// Ask the user for a file with the platform's open dialog, then send `Event::File`.
    PickFile {
        /// Echoed back in `Event::File`.
        purpose: String,
        /// Allowed extensions without the dot; empty for any.
        extensions: Vec<String>,
    },
    /// Offer `bytes` for saving with the platform's save dialog under a suggested file name.
    SaveFile {
        /// Suggested file name with extension.
        name: String,
        /// File contents.
        bytes: Vec<u8>,
    },
    /// Like [`Self::SaveFile`], from Save As: after saving, the shell renames the open board to the
    /// chosen file stem.
    SaveFileAs {
        /// Suggested file name with extension.
        name: String,
        /// File contents.
        bytes: Vec<u8>,
    },
    /// Open a web link in the system browser.
    OpenUrl(String),
    /// Show this local board's folder in the OS file manager (Finder / Explorer). Desktop only:
    /// the shell resolves `<library>/boards/<id>`.
    RevealBoard(String),
    /// Put text on the system clipboard.
    Copy(String),
    /// Put one image on the system clipboard as ONE item: its exact typed flavor (shells add a bounded PNG/bitmap
    /// rendition next to non-PNG bytes) and, for `Cmd/Ctrl+C`, the MiRef payload.
    CopyImage {
        /// The original file of an unedited image, otherwise its edited PNG.
        bytes: Vec<u8>,
        /// Real MIME of `bytes`.
        mime: String,
        /// `miref-items:v2:` payload for the same item; empty for Copy image.
        text: String,
    },
    /// Per-image outputs a shell without media bytes in the core (web) resolves from its own blob store.
    ImageOutputs {
        /// Download each file or put the one image on the clipboard.
        target: export::OutputTarget,
        /// `miref-items:v2:` payload for the same clipboard item (`Cmd/Ctrl+C`); empty otherwise.
        text: String,
        /// Outputs captured when the action ran.
        items: Vec<export::ImageOutput>,
        /// Clipboard only: selection render used when the original is not stored locally.
        fallback: Option<PngRequest>,
    },
    /// Put the selection on the clipboard as ONE item with text and an optional PNG render.
    /// Pasting inside MiRef still reads the text, so the image never becomes a second item.
    CopyRich {
        /// `miref-items:v2:` payload; empty when copying only an image.
        text: String,
        /// Selection render for the shell's canvas renderer; `None` copies text only.
        render: Option<PngRequest>,
    },
    /// Write files into a folder the user already picked with [`Effect::PickFolder`].
    SaveFiles {
        /// Chosen filesystem directory.
        folder: String,
        /// Suggested file names with contents.
        files: Vec<(String, Vec<u8>)>,
    },
    /// Ask the shell to read the system clipboard and reply with `Event::Paste` or `Event::File` (`purpose: "paste"`).
    ReadClipboard,
    /// Ask the network transport to do something.
    Net(net::Out),
    /// Ask the shell's sign-in flow to do something.
    Auth(auth::Out),
    /// Account work shared between the cores of one app.
    Account(hub::Out),
    /// Ask the shell to open its interactive screen colour sampler.
    PickScreenColor { request: u32 },
    /// Ask the shell for one straight-alpha RGBA pixel of a media asset at normalized UV (`0..1`, top-left origin).
    PickPixel {
        /// Content-addressed media blob hash.
        asset: String,
        /// Normalized `[u, v]` image coordinate, already un-rotated, un-flipped, and crop-mapped.
        uv: [f64; 2],
    },
    /// Command the shell's media decoder/renderer to apply playback state for a GIF or video item.
    Media {
        /// Board item ID.
        id: String,
        /// Whether playback should be advancing.
        playing: bool,
        /// Current/known time in seconds (videos) or 0-based frame index (GIFs).
        time: f64,
        /// Explicit seek target when the user scrubbed or restarted (`None` leaves position unchanged).
        seek: Option<f64>,
        /// Whether playback loops at the end.
        looping: bool,
        /// Whether audio output is muted.
        muted: bool,
        /// Audio volume in `0.0..=1.0`.
        volume: f64,
        /// Playback rate multiplier (`0.5`, `1.0`, `1.5`, or `2.0`).
        speed: f64,
    },
    /// Ask the shell to fetch an `http://` or `https://` URL (up to [`library::MAX_MEDIA_FILE_BYTES`])
    /// and deliver the downloaded bytes back via [`Event::File`] echoing `purpose`.
    Fetch {
        /// Validated `http://` or `https://` URL.
        url: String,
        /// Opaque token echoed back in `Event::File::purpose`.
        purpose: String,
    },
    /// Ask the shell's renderer to rasterize world-space `rect` at `scale` into a PNG and save it as `name`.
    RenderPng {
        /// Suggested output filename (`<title>.png`).
        name: String,
        /// World-space rectangle `[x, y, width, height]` to render.
        rect: [f64; 4],
        /// Output pixel scale factor clamped to safe texture dimensions.
        scale: f64,
        /// Specific item IDs to render, or empty to render every item on the board.
        items: Vec<String>,
    },
    /// Ask the shell's updater to check for a newer release and report via [`Event::UpdateStatus`].
    CheckUpdates,
    /// Ask the shell to fetch and verify the signed notice feed, then send [`Event::Notices`].
    CheckNotices,
    /// Ask the shell's notice centre to remember that the user dismissed this notice id.
    DismissNotice(String),
    /// Ask the shell's updater to install the downloaded update and restart the application.
    ApplyUpdate,
    /// Ask the shell to retry opening local workspace storage after a startup error.
    RetryStartup,
    /// Ask the shell to parse and import a `.pur` or `.mir` file off the UI thread.
    RunBoardImport {
        /// Monotonic job id echoed in [`Event::ImportStep`] and [`Event::ImportFinish`].
        job_id: u64,
        /// Reserved board id for writing blobs under `boards/<board_id>/blobs/`.
        board_id: String,
        /// Original filename with extension.
        name: String,
        /// Raw board file bytes.
        bytes: Vec<u8>,
    },
    /// Cancel a running off-thread board import started by [`Effect::RunBoardImport`].
    CancelBoardImport(u64),
    /// Ask the shell to capture a user-selected screen region and report via [`Event::CapturedRegion`].
    CaptureRegion,
    /// Ask the user for a folder with the platform's folder picker, then send [`Event::Folder`].
    PickFolder {
        /// Echoed back in [`Event::Folder`].
        purpose: String,
    },
    /// Switch the library folder to `path` (empty = default); when `move_boards` is true,
    /// copy and verify all boards and blobs before switching and deleting the old copy.
    SwitchLibraryFolder {
        /// Target folder path, or empty string to reset to the default folder.
        path: String,
        /// Copy and verify boards/blobs from the current folder before switching.
        move_boards: bool,
    },
    /// Ask the shell to compute dominant colours for uncached media blobs off the UI thread
    /// and report via [`Event::DominantColors`].
    ComputeDominantColors {
        /// Monotonic job id echoed in [`Event::DominantColors`].
        job_id: u64,
        /// Owning library board id for resolving `boards/<board_id>/blobs/<hash>`.
        board_id: Option<String>,
        /// Uncached content-addressed blob hashes to analyse.
        hashes: Vec<String>,
    },
    /// Desktop navigation intent emitted when `caps.tabs` is enabled, before mutating the current
    /// [`Core`]. The desktop host routes the intent to an existing tab, an empty Home tab, or a new
    /// tab and then calls [`Core::execute_open`] on the chosen session.
    OpenIntent(OpenIntent),
    // v2 PureRef parity effects (docs/plans/2026-12-02-v2.md §2.1).
    /// Save the open external `.pur` scene in place, off-thread, without a dialog.
    SaveExternalPur,
    /// Put files (`name`, bytes) on the system clipboard.
    CopyFiles(Vec<(String, Vec<u8>)>),
    /// Open a local file or folder with the system handler.
    OpenLocalPath(String),
    /// Sample the screen pixel at this global logical point; answer with `Event::ScreenPixel`.
    SampleScreenPixel([f64; 2]),
    /// Extract the current frame of a GIF/video item; answer with `Event::FramePng`.
    ExtractMediaFrame { id: String, drag_out: bool },
    /// Register exactly these system-wide hotkeys (`action`, chord spec).
    SyncGlobalHotkeys(Vec<(Action, String)>),
    /// Open, move or close the per-image overlay windows to match this list.
    SyncOverlayWindows(Vec<modes::OverlayItemWindow>),
    /// Apply the `.pur` file association and Explorer thumbnail settings.
    SyncPurAssoc { file_assoc: bool, thumbnails: bool },
    /// Apply performance settings (cache mode, worker CPU share, screen colour profile).
    ConfigurePerf { mode: String, cpu_pct: u8, screen_profile: bool },
    /// Read the application log; answer with `Event::LogContent`.
    ReadLog,
    /// Prepare links (hash, probe, preview) for local files the user just picked or dropped, off the
    /// UI thread; answer with [`Event::LinkedImported`].
    ImportLinkedImages(linked_images::ImportJob),
    /// Stat and, when needed, hash each linked source; answer with [`Event::LinkedChecked`].
    CheckLinkedImages(linked_images::CheckJob),
    /// Make small copies off the UI thread ([`small::make`]), store their files in the board and answer with
    /// [`Event::SmallMade`], also when none could be made.
    MakeSmall(small::Job),
    /// Scan a folder for the sources of Missing/Changed links; answer with [`Event::LinkedFolderScanned`].
    ScanLinkedFolder(linked_images::RelinkScanJob),
    /// Read and check original bytes through their links; answer with [`Event::LinkedOriginals`].
    ReadLinkedOriginals(linked_images::OriginalsJob),
    /// Stop a linked-image job whose result is no longer wanted.
    CancelLinkedJob(u64),
}

/// Resolved canvas backdrop, sheet, and grid settings computed by core.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasStyle {
    /// Canvas void clear colour (`0xRRGGBBAA`).
    pub void_color: u32,
    /// Board sheet fill colour (`0xRRGGBBAA`).
    pub sheet_fill: u32,
    /// Board sheet hairline border colour (`0xRRGGBBAA`).
    pub sheet_edge: u32,
    /// Grid shader style (`None` = hidden, `Some(1)` = dots, `Some(2)` = lines).
    pub grid_style: Option<u8>,
    /// Whether the effective canvas background is dark (drives grid ink and placeholder contrast).
    pub dark_canvas: bool,
    /// Whether the Light Studio UI appearance is active.
    pub light_ui: bool,
    /// Camera zoom: notes round their box by a screen-constant radius, so their geometry depends on it.
    pub zoom: f64,
}

/// Side panels sit beside the board and leave canvas shortcuts working, unlike modal dialogs.
const SIDE_PANELS: [ui::Panel; 3] = [ui::Panel::Properties, ui::Panel::Layers, ui::Panel::Comments];

/// Host desktop platform reported by the shell for shortcut formatting and window chrome metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Platform {
    /// macOS (`⌘`/`⌥`/`⇧` glyphs, left traffic-light clearance).
    #[default]
    Mac,
    /// Windows (`Ctrl+`/`Alt+`/`Shift+` text labels, right caption-button clearance).
    Windows,
    /// Linux (`Ctrl+`/`Alt+`/`Shift+` text labels, native window manager decorations).
    Linux,
}

impl Platform {
    /// Compile-time default for native targets (macOS elsewhere, including wasm).
    pub const fn current() -> Self {
        if cfg!(test) {
            // This crate's unit tests press Mac shortcuts wherever they run; the ones about other systems name them.
            Self::Mac
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Mac
        }
    }

    /// Whether this platform uses Windows chrome and caption controls.
    pub const fn is_windows(self) -> bool {
        matches!(self, Self::Windows)
    }

    /// Whether this platform uses `Ctrl` rather than `Cmd` as its primary modifier.
    pub const fn uses_ctrl(self) -> bool {
        matches!(self, Self::Windows | Self::Linux)
    }
}

/// What the shell mirrors from the core, compared around every event.
struct ShellState {
    stage: bool,
    awake: bool,
    title: String,
    camera: Camera,
    viewport: [f64; 4],
    /// Only in a page, where a selected picture needs its original.
    selection: Vec<String>,
}

#[derive(Clone)]
struct SelectedGroupCache {
    board_rev: (u64, u64),
    overlay: bool,
    slide_id: Option<String>,
    selection: Vec<String>,
    /// The fill picker's live preview: it changes whether the background (and so the frame) is drawn,
    /// without touching the board revision.
    fill_preview: Option<(String, Option<String>)>,
    group: Option<CachedGroup>,
}

#[derive(Clone)]
struct CachedGroup {
    locked: bool,
    zoom_dependent: bool,
    frame_zoom: f64,
    frame: ref_editor::Node,
}

#[derive(Clone)]
struct MultiScaleCache {
    board_rev: (u64, u64),
    overlay: bool,
    slide_id: Option<String>,
    selection: Vec<String>,
    frame: Option<CachedMultiScale>,
}

#[derive(Clone)]
struct CachedMultiScale {
    zoom_dependent: bool,
    frame_zoom: f64,
    frame: ref_editor::Node,
}

struct ScreenColorPick {
    request: u32,
    target: Option<(ui::Panel, String)>,
    selection: Vec<String>,
    board_id: Option<String>,
    previous_tool: Tool,
    previous_dialog: Option<ui::Panel>,
    fallback: bool,
}

/// Shared application logic, open board state, camera, selection, and settings.
pub struct Core {
    pub(crate) platform: Platform,
    pub(crate) traffic_lights_shown: bool,
    /// Last system-wide hotkey list handed to the shell; `None` until the start-up sync.
    global_hotkeys_synced: Option<Vec<(Action, String)>>,
    pub(crate) caps: caps::Capabilities,
    pub(crate) store: Box<dyn Store>,
    pub(crate) settings: settings::Settings,
    pub(crate) seed: u64,
    pub(crate) board: Option<Board>,
    /// Separate synced comments document (`boards/<id>/comments.loro`) for the open board.
    pub(crate) comments: Option<comments_doc::CommentsDoc>,
    /// Whether `comments` has local changes not yet written to `boards/<id>/comments.loro`.
    pub(crate) comments_dirty: bool,
    /// True when an existing `boards/<id>/comments.loro` failed to load/validate on open;
    /// prevents migration or subsequent writes from overwriting the preserved file until recovery.
    pub(crate) comments_load_failed: bool,
    pub(crate) camera: Camera,
    pub(crate) viewport: [f64; 4],
    pub(crate) selection: Vec<String>,
    pub(crate) tool: Tool,
    pub(crate) shape_tool: tool::ShapeTool,
    draw_mode: DrawMode,
    pub(crate) draw_session: bool,
    /// Parent, group and strokes of the running draw session (`#95`); cleared once the session ends.
    draw_scope: DrawScope,
    erase_hover: Option<String>,
    select_mode: SelectMode,
    shaped_marquee: Option<select::Marquee>,
    /// Per-tool remembered style defaults keyed by tool slot (`"shape:rectangle"`, `"draw:pen"`, …).
    pub tool_defaults: BTreeMap<String, tool::ToolStyleDefaults>,
    pub(crate) gesture: Gesture,
    /// Active smart-guide alignment segments in world coordinates during a Move drag.
    pub(crate) align_guides: Vec<drag_view::GuideSegment>,
    /// Whether the platform snap-disable modifier was held on the active drag.
    pub(crate) drag_snap_disabled: bool,
    /// Whether the user is actively dragging, resizing or marquee-selecting (not panning: a view change).
    pub(crate) working: bool,
    /// Whether the one-time hint for starting a connector on empty canvas has already been shown.
    connector_hint_shown: bool,
    /// Top bar built since the last event that was more than a view change (zoom, pan). The shells rebuild every
    /// panel on each frame, and the top bar of a kept board walks every image and reads sync settings from disk.
    topbar_cache: std::cell::RefCell<Option<Option<ui::Node>>>,
    /// Cached selected-group membership lock and world frame, invalidated on board/visibility/selection changes.
    selected_group_cache: std::cell::RefCell<Option<SelectedGroupCache>>,
    /// Diagnostic counter of world-space group frame computations (for zoom/render perf tests).
    group_frame_recomputes: std::cell::Cell<u64>,
    /// Group fill picker preview.
    pub(crate) group_fill: group_fill::State,
    /// Cached ungrouped multi-selection transform frame shared by drawing and hover cursor lookup.
    multi_scale_cache: std::cell::RefCell<Option<MultiScaleCache>>,
    /// Diagnostic counter of ungrouped multi-selection frame computations (for render/cursor perf tests).
    multi_frame_recomputes: std::cell::Cell<u64>,
    /// The last event only changed the view; any other event clears `topbar_cache`.
    view_only: bool,
    pub(crate) crop_mode: bool,
    /// Where the user dragged each floating bar to (window pixels, top-left); absent = default place.
    pub(crate) bar_places: bars::BarPlaces,
    crop_shape: CropShape,
    crop_outline: Option<select::Marquee>,
    /// Active `(item_id, touched_since_tick)` undo group for consecutive wheel/pinch crop-scale events.
    crop_scale_group: Option<(String, bool)>,
    pub(crate) editing_text: bool,
    /// Item ID currently open in the inline text editor (if any).
    pub(crate) editing_text_id: Option<String>,
    tag_edit: Option<String>,
    /// Which text the open inline editor changes, and the field a pending edit start asked for.
    edit_field: text::InlineField,
    field_next: Option<(String, text::InlineField)>,
    /// Locally created `NewText` draft ID kept in `Board::draft` until the first non-whitespace input.
    pub(crate) text_draft_id: Option<String>,
    /// Per-board remembered text background fill (`#rrggbb` or `"transparent"`), persisted in `board.json`.
    pub(crate) board_text_fill: Option<String>,
    /// Last pointer position over the window (screen px); `NewText` drops its text there.
    pub(crate) last_pointer: Option<[f64; 2]>,
    /// Last visible grid style (`dots` / `lines`), restored when `G` shows the grid again.
    pub(crate) last_grid: String,
    /// Where the selection bar was put below its item for the current text edit (see `panels::selection::BarPin`).
    pub(crate) bar_pin: std::sync::Mutex<Option<panels::selection::BarPin>>,
    /// Side (above/below) the selection bar took last frame, per selection, for flip hysteresis.
    pub(crate) bar_side: std::sync::Mutex<Option<(Vec<String>, panels::selection::BarSide)>>,
    /// Table item ID currently open for in-place cell editing (entered by double-clicking it).
    pub(crate) editing_table: Option<String>,
    pub(crate) text_range: Option<std::ops::Range<usize>>,
    pub(crate) text_state: text::State,
    /// Whether the active pointer device is coarse (touch). Defaults to `false` (fine desktop pointer).
    pub(crate) coarse_pointer: bool,
    /// Phone layout hint: panels build their compact trees (`set_compact_layout`). Desktop never sets it.
    pub(crate) compact: bool,
    /// Whether the hosting shell has a hover-capable pointer (`false` on hoverless touch tablets/phones).
    pub(crate) hover_capable: bool,
    /// The shape the compact tool bar's Shapes slot shows (the last one picked there).
    pub(crate) last_shape: Tool,
    /// The reaction sticker the Sticker tool places next (the last one picked in the dock or the selection bar).
    pub(crate) sticker: &'static str,
    /// A canvas press closed a compact phone menu or sheet: the rest of that press (move, hold, up) is dropped, so
    /// the tap that closes it never stamps, selects or deselects.
    pub(crate) swallow_press: bool,
    /// Configurable media import limits (defaults to desktop limits until overridden via [`Core::set_media_limits`]).
    pub(crate) media_limits: library::MediaLimits,
    pub(crate) modes: modes::State,
    /// Id of the open popover in any panel, if one is open.
    pub(crate) popover: Option<String>,
    /// The open dialog, if any.
    pub(crate) dialog: Option<ui::Panel>,
    pub(crate) setting_drafts: BTreeMap<String, String>,
    pub(crate) settings_sub_page: Option<&'static str>,
    pub(crate) setting_errors: BTreeMap<String, String>,
    pub(crate) layers_collapsed: std::collections::BTreeSet<String>,
    pub(crate) device: Box<dyn Device>,
    /// View-only focus toggle and its animation (double-click on an image, GIF or video).
    pub(crate) focus: focus::State,
    /// Library id of the open board, `None` when no board is open or it is not in the library.
    pub(crate) board_id: Option<String>,
    pub(crate) library: library::State,
    pub(crate) versions: versions::State,
    /// Link records, statuses and the H → path map of the open board.
    pub(crate) linked: linked_images::State,
    pub(crate) small: small::State,
    pub(crate) access: access::State,
    pub(crate) auth: auth::State,
    pub(crate) akey: akey::State,
    pub(crate) hub: hub::State,
    pub(crate) devsync: devsync::State,
    pub(crate) avatars: std::collections::HashMap<String, String>,
    pub(crate) avatar_requested: std::collections::HashSet<String>,
    pub(crate) sync: sync::State,
    /// Keeper client state of every kept board.
    pub keep: keep::AllState,
    pub(crate) gallery: panels::gallery::State,
    pub(crate) shortcuts: panels::shortcuts::State,
    pub(crate) palette: panels::palette::State,
    pub(crate) media: media::State,
    pub(crate) color_pickers: color::State,
    screen_color_pick: Option<ScreenColorPick>,
    // The shell may still have an open picker after its logical request was cancelled.
    screen_color_in_flight: Option<u32>,
    screen_color_request: u32,
    screen_picker_available: bool,
    pub(crate) arrange: arrange::State,
    /// Optional world coordinate target for the next clipboard paste (set by context menu).
    pub(crate) paste_at: Option<[f64; 2]>,
    /// When true, `.pur`/`.mir` imports emit [`Effect::RunBoardImport`] instead of running synchronously.
    pub(crate) async_import: bool,
    /// When true, uncached colour sorts emit [`Effect::ComputeDominantColors`] instead of decoding blobs synchronously.
    pub(crate) async_color_sort: bool,
    import_job_seq: u64,
    pub(crate) pur_page: pur_page::State,
    /// World coordinate of an active eyedropper click, used if the sampled colour creates a swatch.
    pub(crate) eyedropper_at: Option<[f64; 2]>,
    /// How the pending eyedropper click is applied: 0 copy, 1 chip, 2 swatch / recolour, 3 live S probe.
    pub(crate) eyedropper_mode: u8,
    /// Last sampled RGB colour and screen position during a held-`S` colour probe.
    color_probe: Option<([u8; 3], [f64; 2])>,
    /// Screen position of the most recent mode-3 colour probe sample request.
    color_probe_at: Option<[f64; 2]>,
    /// True when held-`S` was released while an async `Effect::PickPixel` probe was still in flight.
    color_probe_commit_pending: bool,
    /// Whether the next picked pixel sets the selected image's white point (Temperature/Tint).
    pub(crate) adjust_pick: bool,
    adjust_pick_generation: u64,
    /// Bumped on every pixel sample request (async or not), so a shell drops older async reads.
    pixel_sample_generation: u64,
    adjust_histogram_cache: std::cell::RefCell<Option<(color::AdjustHistogramSource, Option<[u32; 256]>)>>,
    /// Whether `board.preview` holds an uncommitted Adjust Color drag (commits when its popover closes).
    adjust_preview: bool,
    /// Ordered OS locale tags reported by the hosting shell at startup (e.g. `["vi-VN", "en-US"]`).
    pub(crate) system_locales: Vec<String>,
    /// Currently active resolved interface language.
    pub(crate) lang: i18n::Lang,
    pub(crate) minimap_cache: std::cell::RefCell<panels::minimap::Cache>,
    /// Comments this device posted, per board, loaded from the store on first use (`identity`).
    pub(crate) my_comments: std::cell::RefCell<identity::MyComments>,
}

/// What a draw session ties its strokes to (`#95`): the item selected when it started becomes their parent and the
/// strokes of one session share a group.
#[derive(Clone, Debug, Default)]
struct DrawScope {
    parent: Option<String>,
    group: Option<String>,
    strokes: Vec<String>,
    started: bool,
}

const TEXTURE_MIB: u64 = 1024 * 1024;
#[cfg(any(test, target_os = "macos", target_os = "windows", target_os = "linux"))]
const MAX_TEXTURE_BUDGET_MIB: i64 = 4096;

#[cfg(any(test, target_os = "macos", target_os = "windows", target_os = "linux"))]
fn desktop_texture_budget(saved: Option<&settings::Value>, physical_ram: u64) -> u64 {
    let automatic = (physical_ram / 4).clamp(1024 * TEXTURE_MIB, MAX_TEXTURE_BUDGET_MIB as u64 * TEXTURE_MIB);
    let saved = match saved {
        Some(settings::Value::Int(mib)) => (*mib).clamp(0, MAX_TEXTURE_BUDGET_MIB) as u64 * TEXTURE_MIB,
        _ => 0,
    };
    automatic.max(saved)
}

/// Physical RAM in bytes, queried once per process. Returns zero if the OS query fails.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub fn physical_ram_bytes() -> u64 {
    static PHYSICAL_RAM: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PHYSICAL_RAM.get_or_init(query_physical_ram_bytes)
}

#[cfg(target_os = "macos")]
fn query_physical_ram_bytes() -> u64 {
    let mut bytes = 0u64;
    let mut size = std::mem::size_of_val(&bytes);
    // The read-only sysctl writes at most size bytes to the supplied buffer.
    let status = unsafe {
        libc::sysctlbyname(c"hw.memsize".as_ptr(), (&mut bytes as *mut u64).cast(), &mut size, std::ptr::null_mut(), 0)
    };
    if status == 0 && size == std::mem::size_of_val(&bytes) { bytes } else { 0 }
}

#[cfg(target_os = "windows")]
fn query_physical_ram_bytes() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // The API requires dwLength to describe the writable output buffer.
    let mut info = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut info) } != 0 { info.ullTotalPhys } else { 0 }
}

#[cfg(target_os = "linux")]
fn query_physical_ram_bytes() -> u64 {
    // Both sysconf queries are read-only and return -1 on failure.
    let (pages, page_size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    (pages.max(0) as u64).saturating_mul(page_size.max(0) as u64)
}

impl Core {
    /// Load settings through the store and initialize an empty workspace.
    pub fn new(store: Box<dyn Store>, seed: u64) -> Self {
        let raw_settings = store.read("settings.json").and_then(|bytes| String::from_utf8(bytes).ok());
        let settings = raw_settings.as_deref().map(settings::Settings::from_json).unwrap_or_default();
        let modes = modes::State::from_settings(&settings);
        let flip_x = settings.get("canvasFlipX") == Some(&settings::Value::Bool(true));
        let tool_defaults = match settings.get("toolStyleDefaults") {
            Some(settings::Value::Text(raw)) => tool::parse_tool_defaults_json(raw),
            _ => BTreeMap::new(),
        };
        let keep = if EMBED { keep::AllState::default() } else { keep::AllState::load(&*store) };
        let mut core = Self {
            platform: Platform::default(),
            traffic_lights_shown: true,
            global_hotkeys_synced: None,
            caps: caps::Capabilities::default(),
            store,
            settings,
            seed,
            board: None,
            comments: None,
            comments_dirty: false,
            comments_load_failed: false,
            camera: Camera { flip_x, ..Camera::default() },
            viewport: [0., 0., 0., 0.],
            selection: Vec::new(),
            tool: Tool::Select,
            shape_tool: tool::ShapeTool::default(),
            draw_mode: DrawMode::default(),
            draw_session: false,
            draw_scope: DrawScope::default(),
            erase_hover: None,
            select_mode: SelectMode::default(),
            shaped_marquee: None,
            tool_defaults,
            gesture: Gesture::default(),
            align_guides: Vec::new(),
            drag_snap_disabled: false,
            working: false,
            connector_hint_shown: false,
            topbar_cache: std::cell::RefCell::new(None),
            selected_group_cache: std::cell::RefCell::new(None),
            group_frame_recomputes: std::cell::Cell::new(0),
            group_fill: group_fill::State::default(),
            multi_scale_cache: std::cell::RefCell::new(None),
            multi_frame_recomputes: std::cell::Cell::new(0),
            view_only: false,
            crop_mode: false,
            bar_places: bars::BarPlaces::default(),
            crop_shape: CropShape::default(),
            crop_outline: None,
            crop_scale_group: None,
            editing_text: false,
            editing_text_id: None,
            tag_edit: None,
            edit_field: text::InlineField::Text,
            field_next: None,
            text_draft_id: None,
            board_text_fill: None,
            last_pointer: None,
            last_grid: "dots".to_owned(),
            bar_pin: std::sync::Mutex::new(None),
            bar_side: std::sync::Mutex::new(None),
            editing_table: None,
            text_range: None,
            text_state: text::State::default(),
            coarse_pointer: false,
            compact: false,
            hover_capable: true,
            last_shape: Tool::Rectangle,
            sticker: sticker::DEFAULT,
            swallow_press: false,
            media_limits: library::MediaLimits::default(),
            modes,
            popover: None,
            dialog: None,
            setting_drafts: BTreeMap::new(),
            settings_sub_page: None,
            setting_errors: BTreeMap::new(),
            layers_collapsed: std::collections::BTreeSet::new(),
            device: Box::new(NoDevice),
            focus: focus::State::default(),
            board_id: None,
            library: library::State::default(),
            versions: versions::State::default(),
            linked: linked_images::State::default(),
            small: small::State::default(),
            access: access::State::new(),
            auth: auth::State::default(),
            akey: akey::State::default(),
            hub: hub::State::default(),
            devsync: devsync::State::default(),
            avatars: std::collections::HashMap::new(),
            avatar_requested: std::collections::HashSet::new(),
            sync: sync::State::default(),
            keep,
            gallery: panels::gallery::State::default(),
            shortcuts: panels::shortcuts::State::default(),
            palette: panels::palette::State::default(),
            media: media::State::default(),
            color_pickers: color::State::default(),
            screen_color_pick: None,
            screen_color_in_flight: None,
            screen_color_request: 0,
            screen_picker_available: false,
            arrange: arrange::State::default(),
            paste_at: None,
            async_import: false,
            async_color_sort: false,
            import_job_seq: 0,
            pur_page: pur_page::State::default(),
            eyedropper_at: None,
            eyedropper_mode: 0,
            color_probe: None,
            color_probe_at: None,
            color_probe_commit_pending: false,
            adjust_pick: false,
            adjust_pick_generation: 0,
            pixel_sample_generation: 0,
            adjust_histogram_cache: std::cell::RefCell::new(None),
            adjust_preview: false,
            minimap_cache: std::cell::RefCell::new(panels::minimap::Cache::default()),
            my_comments: std::cell::RefCell::new(identity::MyComments::default()),
            system_locales: Vec::new(),
            lang: i18n::Lang::En,
        };
        core.sync_language();
        core.gesture.sync_settings(&core.settings);
        core.apply_undo_limit();
        core
    }

    /// Report the OS preferred locale list at startup so `"system"` resolves to the user's language.
    pub fn set_system_locales(&mut self, locales: Vec<String>) {
        self.invalidate_topbar();
        self.system_locales = locales;
        self.sync_language();
    }

    /// Return the cached local avatar path for a Google profile picture URL, if cached.
    pub fn avatar_image(&self, picture: &str) -> Option<String> {
        let url = access::avatar_fetch_url(picture)?;
        self.avatars.get(&url).cloned()
    }

    /// Queue an off-thread avatar fetch if `picture` is a valid Google URL not yet requested.
    pub(crate) fn queue_avatar_fetch(&mut self, picture: &str, effects: &mut Vec<Effect>) {
        let Some(url) = access::avatar_fetch_url(picture) else { return };
        if self.avatars.contains_key(&url) || !self.avatar_requested.insert(url.clone()) {
            return;
        }
        effects.push(Effect::FetchAvatar { url });
    }

    /// Return the currently active comments document, if a board is open.
    pub fn comments(&self) -> Option<&comments_doc::CommentsDoc> {
        self.comments.as_ref()
    }

    /// Return the active `SignedAccess` revision for the open board (`0` when unshared).
    pub(crate) fn open_access_rev(&self) -> u64 {
        self.board_id
            .as_deref()
            .and_then(|id| access::record(self, id))
            .map_or(0, |r| r.body.rev)
    }

    /// Return the currently resolved interface language.
    pub fn lang(&self) -> i18n::Lang {
        self.lang
    }

    pub(crate) fn sync_language(&mut self) {
        let raw = match self.settings.get("language") {
            Some(settings::Value::Text(s)) => s.as_str(),
            _ => "system",
        };
        let resolved = i18n::resolve(raw, &self.system_locales);
        self.lang = resolved;
        i18n::set_lang(resolved);
    }

    /// Report the host desktop platform so the core chooses matching shortcuts and chrome metrics.
    pub fn set_platform(&mut self, platform: Platform) {
        self.platform = platform;
    }

    /// Current host desktop platform reported by the shell.
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// Declare which adapter capabilities the hosting shell supports.
    pub fn set_capabilities(&mut self, caps: caps::Capabilities) {
        self.invalidate_topbar();
        self.caps = caps;
        if !caps.edit {
            self.tool = Tool::Select;
            self.draw_session = false;
            self.crop_mode = false;
            self.end_crop_scale_group();
            let _ = self.cancel_gesture();
            self.selection.clear();
            self.paste_at = None;
            self.eyedropper_at = None;
            if self.editing_text || self.text_draft_id.is_some() {
                self.finish_text_edit();
            }
            self.popover = None;
            if let Some(dialog) = self.dialog {
                let keep = match dialog {
                    ui::Panel::Settings | ui::Panel::Palette => true,
                    ui::Panel::Share => {
                        caps.share_manage
                            || self.waiting_for_access()
                            || (!caps.library && self.board.is_none())
                    }
                    ui::Panel::Shortcuts | ui::Panel::About => caps.help_dialogs,
                    ui::Panel::Library | ui::Panel::Versions | ui::Panel::Devices => caps.library,
                    ui::Panel::Lan => caps.lan,
                    _ => false,
                };
                if !keep {
                    self.dialog = None;
                    self.pur_page.clear_pending();
                    self.media.about_update_first = false;
                    self.access.share_board = None;
                    self.shortcuts.recording = None;
                }
            }
        } else if !caps.allows(Action::Tool(self.tool)) {
            let _ = self.cancel_gesture();
            self.tool = Tool::Select;
            self.draw_session = false;
        }
    }

    // The shell declares its capabilities after construction, before using the store.
    fn migrate_online_saving(&mut self) {
        use settings::Value;
        const MARKER: &str = "onlineSavingMigrated";
        // Web and viewer sessions have no LAN mode: nothing to migrate, nothing to write.
        if !self.caps.lan {
            return;
        }
        if self.settings.get(MARKER) == Some(&Value::Bool(true)) {
            return;
        }
        let mut stored = self.store.read("settings.json")
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|text| settings::Settings::from_json(&text))
            .unwrap_or_else(|| settings::Settings::from_json(&self.settings.to_json()));
        let already_migrated = stored.get(MARKER) == Some(&Value::Bool(true));
        let flipped = !already_migrated && self.caps.lan
            && stored.get("syncConnection") == Some(&Value::Text("lan".into()));
        if flipped {
            let _ = stored.set("syncConnection", Value::Text("internet".into()));
        }
        if !already_migrated {
            let _ = stored.set(MARKER, Value::Bool(true));
            if self.store.write("settings.json", stored.to_json().as_bytes()).is_err() {
                return;
            }
        }
        let _ = self.settings.set(MARKER, Value::Bool(true));
        if let Some(mode) = stored.get("syncConnection") {
            let _ = self.settings.set("syncConnection", mode.clone());
        }
        if !already_migrated && self.caps.lan && (flipped || devsync::has_default_online_boards(self)) {
            panels::toasts::online_saving_migrated(self);
        }
    }

    /// Adapter capabilities currently configured on this core.
    pub fn capabilities(&self) -> caps::Capabilities {
        self.caps
    }

    /// Report whether the active pointer device is coarse (touch) or fine (mouse/pen).
    ///
    /// Contract (spec 6.3, 6.8, E2): defaults to `false` (fine desktop pointer). Setting `true`
    /// switches handle metrics and gesture disambiguation to touch rules once E2 lands.
    pub fn set_coarse_pointer(&mut self, coarse: bool) {
        self.coarse_pointer = coarse;
    }

    /// Whether the active pointer device is coarse (touch).
    pub fn coarse_pointer(&self) -> bool {
        self.coarse_pointer
    }

    /// A page fetches the original of a picture only when it shows sharper than its small copy at `density` device
    /// pixels per logical pixel. Without this call every original on screen is fetched.
    pub fn set_screen_density(&mut self, density: f64) -> Vec<Effect> {
        if self.sync.screen_density == Some(density) { return Vec::new(); }
        self.sync.screen_density = Some(density);
        sync::prioritize_visible(self)
    }

    /// Layout hint for a phone-sized window (spec 2026-11-22 phone layout). When `true` the top bar, dock, camera,
    /// pages and selection panels build their compact phone trees; `false` (the default, and always on desktop)
    /// keeps the desktop trees. Switching closes any open popover, as its id may not exist in the other tree, and
    /// the layers panel, which a phone does not show.
    pub fn set_compact_layout(&mut self, compact: bool) {
        if self.compact != compact {
            self.invalidate_topbar();
            self.compact = compact;
            self.popover = None;
            self.swallow_press = false;
            if compact && self.dialog == Some(ui::Panel::Layers) {
                self.dialog = None;
            }
        }
    }

    /// Whether panels build their compact phone trees.
    pub fn compact_layout(&self) -> bool {
        self.compact
    }

    /// Currently open dialog/side panel, if any.
    pub fn active_dialog(&self) -> Option<ui::Panel> {
        self.dialog
    }

    /// Declare whether the host has a hover-capable pointer (`false` on hoverless touch tablets/phones).
    pub fn set_hover_capable(&mut self, hover: bool) {
        if self.hover_capable != hover {
            self.hover_capable = hover;
            self.invalidate_topbar();
        }
    }

    /// Whether chrome auto-hiding (`uiPinned = false`) is reachable on this device and layout.
    pub fn can_auto_hide_chrome(&self) -> bool {
        !self.compact && self.hover_capable
    }

    /// Whether the shell should keep its UI chrome visible: always on compact/hoverless layouts,
    /// otherwise the `uiPinned` setting (default `true`).
    pub fn chrome_pinned(&self) -> bool {
        !self.can_auto_hide_chrome() || modes::setting(self, "uiPinned")
    }

    /// Whether canvas-first chrome is active (capability set by the desktop shell, never on phone).
    pub fn canvas_first(&self) -> bool {
        self.caps.canvas_first && !self.compact
    }

    /// Return resize and rotate handle metrics for the current pointer coarseness.
    ///
    /// Delegates to [`select::handle_metrics`].
    pub fn handle_metrics(&self) -> select::HandleMetrics {
        select::handle_metrics(self.coarse_pointer).with_hit_scale(self.gizmo_hit_scale())
    }

    /// Hit-test scale for the handles: `gizmoHandleSize` / 10 px, zero while `gizmoEnabled` is off.
    pub(crate) fn gizmo_hit_scale(&self) -> f64 {
        if !export::setting_bool(self, "gizmoEnabled", true) {
            return 0.;
        }
        export::setting_int(self, "gizmoHandleSize", 10).clamp(4, 24) as f64 / 10.
    }

    /// Persist any dirty board changes and emit pending `net::Out::Doc` updates immediately,
    /// without waiting for the next [`Event::Tick`].
    ///
    /// Delegates to [`sync::flush`] (spec 6.9, E4).
    pub fn flush(&mut self) -> Vec<Effect> {
        self.invalidate_topbar();
        if EMBED { return Vec::new(); }
        sync::flush(self)
    }

    /// Ids of the open board's items that show the stored file `hash` (as original, preview, small copy or poster).
    pub fn items_showing(&self, hash: &str) -> Vec<String> {
        let Some(board) = &self.board else { return Vec::new() };
        board.items().into_iter()
            .filter(|item| linked_images::carry::media_hashes(item, &self.library.assets).any(|h| h == hash)
                || item.asset.as_deref().and_then(|asset| board.small_file(asset)) == Some(hash))
            .map(|item| item.id.clone())
            .collect()
    }

    /// Web page without a board: list the boards shared with this browser.
    pub fn show_shared_boards(&mut self) -> Vec<Effect> {
        if EMBED || self.caps.library { return Vec::new(); }
        self.access.web_list = true;
        self.access.share_board = None;
        // An ended join leaves its board behind; a sign-in from here must not try to share it.
        if self.board.is_none() { self.board_id = None; }
        self.access.resume_link = None;
        self.dialog = Some(ui::Panel::Share);
        self.popover = None;
        vec![Effect::View]
    }

    /// The page was hidden or shown again: teammates stop or start seeing this person's pointer and selection.
    pub fn set_away(&mut self, away: bool) -> Vec<Effect> {
        if EMBED { return Vec::new(); }
        self.invalidate_topbar();
        sync::set_away(self, away)
    }

    /// Send unsent local edits of the open board now, without saving (delegates to [`sync::send_pending`]).
    /// Nothing goes out before the session has started (as on `Event::Tick`).
    pub fn send_pending(&mut self) -> Vec<Effect> {
        self.invalidate_topbar();
        if EMBED { return Vec::new(); }
        sync::send_pending_started(self)
    }

    /// Drop the cached top bar: the next `panel(TopBar)` builds it again. Every `&mut self` entry point that
    /// changes what the top bar shows outside `dispatch` calls this.
    pub(crate) fn invalidate_topbar(&mut self) {
        self.view_only = false;
        self.topbar_cache.get_mut().take();
    }

    /// Whether the open board holds local edits that no peer has received yet.
    ///
    /// Delegates to [`sync::unsent_changes`] (spec 6.9, E4).
    pub fn unsent_changes(&self) -> bool {
        sync::unsent_changes(self)
    }

    /// Content hashes of locally added blobs on the open shared board awaiting peer confirmation.
    ///
    /// Delegates to [`sync::pending_uploads`] (spec 6.6, E4).
    pub fn pending_uploads(&self) -> Vec<String> {
        sync::pending_uploads(self)
    }

    /// Originals of the open board only this device holds: the shell's store must never evict them.
    pub fn unreplicated_blobs(&self) -> Vec<String> {
        sync::unreplicated_blobs(self)
    }

    /// Fetch one original of the open `board` now, wherever its item is: the shell lost it (evicted, never
    /// downloaded) and an output needs its exact bytes. Delegates to [`sync::request_blob`].
    pub fn request_blob(&mut self, board: &str, hash: &str) -> Vec<Effect> {
        sync::request_blob(self, board, hash)
    }

    /// Pre-populate the perceptual difference hash cache (`arrange.dhashes`) for a blob hash
    /// computed off the main thread (e.g. by the web media worker).
    ///
    /// Delegates to [`library::prime_dhash`] (spec 6.5, E4).
    pub fn prime_dhash(&mut self, hash: impl Into<String>, dhash: Option<u64>) {
        library::prime_dhash(self, hash.into(), dhash);
    }

    /// Register metadata for a blob prepared off-thread and already stored in `core.store`.
    pub fn prime_media(&mut self, media: library::PrimedMedia) {
        library::prime_media(self, media);
    }

    /// Resolve where a drop or paste submitted now will land, in world space: the point under `at`
    /// for a drag, the pending positioned-paste point for a paste (consumed now, not when the result
    /// arrives), else the viewport centre. Shells capture it before preparing media off-thread.
    pub fn drop_target(&mut self, at: Option<[f64; 2]>, from_paste: bool) -> [f64; 2] {
        drop::drop_target(self, at, from_paste)
    }

    /// Whether a drop or paste submitted now will be written (an editable board is open).
    pub fn accepts_drop(&self) -> bool {
        drop::accepts_drop(self)
    }

    /// Validate a candidate file's name and byte size before the shell reads its bytes.
    ///
    /// Delegates to [`library::accepts_file`] (spec 6.5, E4).
    pub fn accepts_file(&self, name: &str, size: u64) -> Result<(), String> {
        library::accepts_file(self, name, size)
    }

    /// Whether the modal "new page or new board" choice is open (shell keys must not reach the board).
    pub fn import_choice_open(&self) -> bool {
        self.dialog == Some(ui::Panel::ImportChoice)
    }

    /// Whether `board_id` is the scratch board of a page import (never opened as a board).
    pub fn is_page_import_scratch(&self, board_id: &str) -> bool {
        self.pur_page.is_scratch(board_id)
    }

    /// Configure media import limits (file size, batch file count, decoded pixel count).
    ///
    /// Defaults to [`MediaLimits::default`] (desktop limits). Browser shells pass tighter limits
    /// by device class at start (spec 6.5, E4).
    pub fn set_media_limits(&mut self, limits: MediaLimits) {
        self.media_limits = limits;
    }

    /// Media import limits currently configured on this core.
    pub fn media_limits(&self) -> MediaLimits {
        self.media_limits
    }

    /// Whether the Keyboard shortcuts dialog is actively recording a raw key chord.
    pub fn is_capturing_shortcut(&self) -> bool {
        self.dialog == Some(ui::Panel::Shortcuts) && self.shortcuts.recording.is_some()
    }

    /// Format the effective primary shortcut for `action` on the current platform, or `None` if unbound.
    pub fn shortcut_display(&self, action: Action) -> Option<String> {
        keys::display_action_for(action, self.platform, self.settings.shortcuts())
    }

    /// Format a tooltip label with its effective primary shortcut when bound.
    pub fn shortcut_tooltip(&self, label: &str, action: Action) -> String {
        match self.shortcut_display(action) {
            Some(sc) => format!("{} ({sc})", i18n::tr_str(label)),
            None => i18n::tr_str(label).into_owned(),
        }
    }

    /// Left top-bar clearance reserved for native macOS traffic lights (`0px` on Windows).
    /// `0` while the lights are not shown (native fullscreen, overlay/focus modes).
    pub fn traffic_light_clear_w(&self) -> f32 {
        if self.traffic_lights_shown { theme::traffic_light_clear_w(self.platform) } else { 0.0 }
    }

    /// Id of the popover currently open from a tool bar, if any.
    pub fn open_popover(&self) -> Option<&str> {
        self.popover.as_deref()
    }

    /// Shell reports whether the native traffic lights are on screen (false in native fullscreen).
    pub fn set_traffic_lights_shown(&mut self, shown: bool) {
        self.traffic_lights_shown = shown;
    }

    /// Right top-bar clearance reserved for Windows caption buttons (`0px` on macOS).
    pub fn win_caption_clear_w(&self) -> f32 {
        theme::win_caption_clear_w(self.platform)
    }

    /// Enable or disable asynchronous off-thread board imports via [`Effect::RunBoardImport`].
    pub fn set_async_import(&mut self, enabled: bool) {
        self.async_import = enabled;
    }

    /// Enable or disable asynchronous off-thread dominant colour extraction via [`Effect::ComputeDominantColors`].
    pub fn set_async_color_sort(&mut self, enabled: bool) {
        self.async_color_sort = enabled;
    }

    pub(crate) fn next_import_job_id(&mut self) -> u64 {
        self.import_job_seq = self.import_job_seq.wrapping_add(1).max(1);
        self.import_job_seq
    }

    /// Queue a notice toast in the core's [`ui::Panel::Toasts`] stack.
    pub fn push_notice(&mut self, title: impl Into<String>, body: impl Into<String>) {
        panels::toasts::push_notice(self, title, body);
    }

    /// Queue a persistent error toast in the core's [`ui::Panel::Toasts`] stack.
    pub fn push_error(&mut self, title: impl Into<String>, body: impl Into<String>) {
        panels::toasts::push_error(self, title, body);
    }

    /// Give the core the shell's clock and node key. Call once, right after `new`.
    pub fn set_device(&mut self, device: Box<dyn Device>) {
        self.device = device;
        self.access.clear_verified();
        // Runs once the real device id is known, so the ownership check for the notice is right.
        self.migrate_online_saving();
    }

    /// Library id of the open board.
    pub fn board_id(&self) -> Option<&str> {
        self.board_id.as_deref()
    }

    /// Attach this core's process-local tab session identity for shared `.lock` ownership.
    ///
    /// Delegates to [`library::set_session_id`].
    pub fn set_session_id(&mut self, session_id: u64) {
        library::set_session_id(self, session_id);
    }

    /// Per-instance session identity currently attached to this core (`0` when unattached/staging).
    pub fn session_id(&self) -> u64 {
        library::session_id(self)
    }

    /// Execute a routed desktop [`OpenSource`] directly on this chosen session (never re-emitting
    /// [`Effect::OpenIntent`]), running normal shell-state updates and toast promotion.
    pub fn execute_open(&mut self, source: OpenSource) -> Vec<Effect> {
        self.dispatch(Event::ExecuteOpen(source), &action::State::default())
    }

    /// Emit [`Effect::OpenIntent`] when `caps.tabs` is enabled, otherwise open directly on `self`.
    pub(crate) fn open_or_intent(
        &mut self,
        source: OpenSource,
        disposition: OpenDisposition,
    ) -> Vec<Effect> {
        if self.caps.tabs {
            vec![Effect::OpenIntent(OpenIntent { source, disposition })]
        } else {
            self.execute_open_inner(source)
        }
    }

    fn execute_open_inner(&mut self, source: OpenSource) -> Vec<Effect> {
        self.end_crop_scale_group();
        match source {
            OpenSource::Board(id) => library::open(self, &id),
            OpenSource::Template { title, template } => library::create(self, &title, &template),
            OpenSource::Link(link) => sync::open_link(self, &link),
            OpenSource::BoardFile { name, bytes } => library::file(self, "import", &name, bytes),
        }
    }

    /// Return the ID seed configured for this core instance.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Read the current validated settings.
    pub fn settings(&self) -> &settings::Settings {
        &self.settings
    }

    /// Configured custom library folder path, or empty string when using the default folder.
    pub fn library_folder(&self) -> &str {
        match self.settings.get("libraryFolder") {
            Some(settings::Value::Text(path)) => path.trim(),
            _ => "",
        }
    }

    /// Whether the Light Studio UI appearance is selected.
    pub fn is_light_theme(&self) -> bool {
        self.settings.get("theme") == Some(&settings::Value::Text("light".into()))
    }

    /// Active accent colour hex (`#rrggbb`), defaulting to the homepage accent.
    pub fn accent_hex(&self) -> &str {
        match self.settings.get("accentColor") {
            Some(settings::Value::Text(hex)) if !hex.is_empty() => hex.as_str(),
            _ => theme::ACCENT_DEFAULT_HEX,
        }
    }

    /// Resolved dark + light runtime accent palette for the current `accentColor` setting.
    pub fn accent_palette(&self) -> theme::AccentPalette {
        theme::accent_palette(self.accent_hex())
    }

    /// Active theme's default canvas void colour as `#rrggbb`.
    pub fn theme_void_hex(&self) -> String {
        let void = if self.is_light_theme() { theme::VOID_LIGHT } else { theme::VOID_DARK };
        theme::format_hex_rgb(void)
    }

    /// Resolve canvas background, sheet, and grid settings from the current preferences.
    pub fn canvas_style(&self) -> CanvasStyle {
        let light_ui = self.is_light_theme();
        let custom = match self.settings.get("canvasBackground") {
            Some(settings::Value::Text(hex)) if !hex.is_empty() => theme::parse_hex_rgba(hex),
            _ => None,
        };
        let void_color = custom.unwrap_or(if light_ui { theme::VOID_LIGHT } else { theme::VOID_DARK });
        let sheet_fill = custom.unwrap_or(if light_ui { theme::resolve_color(theme::WELL_BG, true) } else { theme::SHEET_DARK });
        let dark_canvas = theme::is_dark_color(void_color);
        let sheet_edge = theme::resolve_color(theme::LINE, !dark_canvas);
        let grid_style = match self.settings.get("grid") {
            Some(settings::Value::Text(mode)) => match mode.as_str() {
                "none" => None,
                "lines" => Some(2),
                _ => Some(1),
            },
            _ => Some(1),
        };
        CanvasStyle { void_color, sheet_fill, sheet_edge, grid_style, dark_canvas, light_ui, zoom: self.shown_camera().zoom }
    }

    /// GPU texture budget in bytes, sized from RAM and raised by a larger saved preference.
    pub fn texture_budget_bytes(&self) -> u64 {
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            desktop_texture_budget(self.settings.get("textureBudget"), physical_ram_bytes())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            match self.settings.get("textureBudget") {
                Some(settings::Value::Int(mib)) => (*mib).clamp(64, 2048) as u64 * TEXTURE_MIB,
                _ => 256 * TEXTURE_MIB,
            }
        }
    }

    /// Whether the `sharpText` setting (field-rendered canvas text) is on.
    pub fn sharp_text(&self) -> bool {
        matches!(self.settings.get("sharpText"), Some(settings::Value::Bool(true)))
    }

    /// Active freehand pen stroke colour (`#rrggbb`).
    pub fn pen_color(&self) -> String {
        match self.settings.get("penColor") {
            Some(settings::Value::Text(hex)) if !hex.is_empty() => hex.clone(),
            _ => theme::ACCENT_DEFAULT_HEX.into(),
        }
    }

    /// Active freehand pen stroke width in pixels.
    pub fn pen_width(&self) -> f64 {
        match self.settings.get("penWidth") {
            Some(settings::Value::Int(w)) => (*w).clamp(1, 100) as f64,
            _ => 3.0,
        }
    }

    /// Local user's cursor colour (`#rrggbb`) from settings.
    pub fn user_color(&self) -> String {
        match self.settings.get("userColor") {
            Some(settings::Value::Text(hex)) if !hex.is_empty() => hex.clone(),
            _ => settings::DEFAULT_USER_COLOR.into(),
        }
    }

    /// Whether GIFs and videos autoplay when visible.
    pub fn autoplay_media(&self) -> bool {
        media::autoplay(self)
    }

    /// Whether a specific media item is currently playing.
    pub fn item_is_playing(&self, id: &str) -> bool {
        self.media.playback.get(id).is_some_and(|pb| pb.playing)
    }

    /// The inline field an edit of `id` types into.
    pub fn field_for(&self, id: &str) -> text::InlineField {
        if self.edit_field != text::InlineField::Text && self.editing_text_id.as_deref() == Some(id) {
            return self.edit_field;
        }
        self.field_next.as_ref().filter(|(next, _)| next == id).map_or(text::InlineField::Text, |(_, field)| *field)
    }

    /// The text of an unlocked item the inline editor starts with and shows (its label, hex or text).
    pub fn edit_text(&self, id: &str) -> Option<String> {
        let item = self.board.as_ref()?.get(id).filter(|item| !item.locked)?;
        Some(text::field_text(item, self.field_for(id)))
    }

    /// Decide the initial Unicode character selection range when starting inline text editing.
    pub fn initial_edit_selection(&self, id: &str) -> std::ops::Range<usize> {
        let item = self.board.as_ref().and_then(|b| b.get(id));
        let field = self.field_for(id);
        if field != text::InlineField::Text {
            return 0..item.as_ref().map_or(0, |item| text::field_text(item, field).chars().count());
        }
        if let Some(range) = self.text_range.clone() {
            return range;
        }
        let len = item.as_ref().map_or(0, |item| item.text.chars().count());
        // A note or text still holding its placeholder: select it all so the first keystroke replaces it.
        if item.as_ref().is_some_and(|item| holds_placeholder(item)) { return 0..len; }
        if self.settings.get("selectAllOnEdit") == Some(&settings::Value::Bool(true)) {
            0..len
        } else {
            len..len
        }
    }

    /// Apply an updater status: a pending update clears an earlier "Later" dismissal, and the About
    /// card and update banner read the new value.
    pub(crate) fn apply_update_status(&mut self, status: settings::UpdateStatus) -> Vec<Effect> {
        if matches!(self.settings.update_status(), settings::UpdateStatus::Restarting { .. })
            && matches!(status, settings::UpdateStatus::Ready { .. } | settings::UpdateStatus::Checking | settings::UpdateStatus::Downloading { .. } | settings::UpdateStatus::UpToDate)
        {
            return Vec::new();
        }
        // A process-wide restart supersedes a request still queued in this session.
        self.media.update_queued = false;
        if matches!(status, settings::UpdateStatus::Restarting { .. } | settings::UpdateStatus::Ready { .. } | settings::UpdateStatus::Available { .. }) {
            self.media.update_banner_dismissed = false;
        }
        let error = match &status {
            settings::UpdateStatus::Failed(reason)
                if matches!(self.settings.update_status(), settings::UpdateStatus::Restarting { .. }) =>
            {
                Some(reason.clone())
            }
            _ => None,
        };
        let manual_pending = self.media.update_manual_check_pending
            && !matches!(status, settings::UpdateStatus::Checking);
        if manual_pending {
            self.media.update_manual_check_pending = false;
            if let Some(id) = self.media.update_checking_toast_id.take() {
                panels::toasts::dismiss(self, id);
            }
            match &status {
                settings::UpdateStatus::UpToDate => {
                    let version = panels::library::app_version();
                    panels::toasts::push_notice(
                        self,
                        i18n::trf("MiRef {version} is the latest version.", &[("version", &version)]),
                        String::new(),
                    );
                }
                settings::UpdateStatus::Available { version, notes, .. } => {
                    let version = update::version_label(version);
                    let summary = update::summary_line(notes);
                    panels::toasts::push_notice(
                        self,
                        i18n::trf("MiRef {version} is available", &[("version", &version)]),
                        summary,
                    );
                }
                settings::UpdateStatus::Failed(reason) if error.is_none() => {
                    panels::toasts::push_error(
                        self,
                        i18n::tr("Update check failed"),
                        reason.clone(),
                    );
                }
                // Downloading shows progress in About / update banner; Ready shows the update banner.
                settings::UpdateStatus::Downloading { .. }
                | settings::UpdateStatus::Ready { .. }
                | settings::UpdateStatus::Restarting { .. }
                | settings::UpdateStatus::Checking
                | settings::UpdateStatus::Failed(_) => {}
            }
        }
        let unchanged_download = match (self.settings.update_status(), &status) {
            (
                settings::UpdateStatus::Downloading { version: pv, received: pr, total: pt },
                settings::UpdateStatus::Downloading { version: nv, received: nr, total: nt },
            ) => {
                let pct = |r: u64, t: u64| if t > 0 { (r * 100 / t).min(100) } else { 0 };
                let verifying = |r: u64, t: u64| t > 0 && r >= t;
                pv == nv
                    && (*pt > 0) == (*nt > 0)
                    && (*nt == 0 || (pct(*pr, *pt) == pct(*nr, *nt) && verifying(*pr, *pt) == verifying(*nr, *nt)))
            }
            _ => false,
        };
        self.settings.set_update_status(status);
        let mut effects = if unchanged_download && !manual_pending {
            Vec::new()
        } else {
            vec![Effect::View]
        };
        if let Some(reason) = error {
            effects.push(Effect::Error(reason));
        }
        effects
    }

    /// Push `undoHistorySize` to the open board and the gesture settings to the recognizer.
    pub(crate) fn apply_undo_limit(&mut self) {
        let steps = match self.settings.get("undoHistorySize") {
            Some(settings::Value::Int(n)) => usize::try_from(*n).unwrap_or(200),
            _ => 200,
        };
        if let Some(board) = self.board.as_mut() {
            board.set_undo_limit(steps.clamp(10, 2000));
        }
    }

    pub(crate) fn on_setting_applied(&mut self, key: &str) -> Vec<Effect> {
        self.gesture.sync_settings(&self.settings);
        match key {
            "notifyNews" if self.caps.updates => vec![Effect::CheckNotices],
            "language" => {
                self.sync_language();
                Vec::new()
            }
            "autoplayMedia" => media::apply_autoplay_setting(self),
            "undoHistorySize" => {
                self.apply_undo_limit();
                Vec::new()
            }
            "userColor" | "displayName" => sync::update_user(self),
            "syncConnection" | "syncRelayUrl" => sync::on_sync_settings_changed(self),
            "canvasFlipX" => {
                let on = self.view_flipped();
                self.camera = self.camera.set_flip_x(on, self.viewport_center()[0]);
                vec![Effect::View]
            }
            "canvasGray" => {
                let on = self.settings.get("canvasGray") == Some(&settings::Value::Bool(true));
                let target = if on {
                    Some("grayscale")
                } else if self.view_filter() == modes::ViewFilter::Grayscale {
                    Some("normal")
                } else {
                    None
                };
                if let Some(mode) = target {
                    let _ = settings::save_key(
                        &*self.store,
                        &mut self.settings,
                        "viewFilter",
                        settings::Value::Text(mode.into()),
                    );
                }
                vec![Effect::View]
            }
            "viewFilter" => {
                let is_gray = self.view_filter() == modes::ViewFilter::Grayscale;
                if self.settings.get("canvasGray") != Some(&settings::Value::Bool(is_gray)) {
                    let _ = settings::save_key(
                        &*self.store,
                        &mut self.settings,
                        "canvasGray",
                        settings::Value::Bool(is_gray),
                    );
                }
                vec![Effect::View]
            }
            "viewContrast" | "viewLineThreshold" => vec![Effect::View],
            "uiPinned" => {
                self.invalidate_topbar();
                vec![Effect::View]
            }
            // Settings edits and `settings.json` reloads reapply the window alpha immediately.
            "appOpacity" => vec![modes::window(self), Effect::View],
            "toolStyleDefaults" => {
                self.tool_defaults = match self.settings.get("toolStyleDefaults") {
                    Some(settings::Value::Text(raw)) => tool::parse_tool_defaults_json(raw),
                    _ => BTreeMap::new(),
                };
                vec![Effect::View]
            }
            "penColor" => {
                let color = self.pen_color();
                if let Some(d) = self.tool_defaults.get_mut("draw:pen") {
                    d.stroke_color = Some(color);
                    let _ = self.persist_tool_defaults();
                }
                Vec::new()
            }
            "penWidth" => {
                let width = self.pen_width();
                if let Some(d) = self.tool_defaults.get_mut("draw:pen") {
                    d.stroke_width = width;
                    let _ = self.persist_tool_defaults();
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Whether the whole canvas view is currently mirrored horizontally (view-only).
    pub fn view_flipped(&self) -> bool {
        self.settings.get("canvasFlipX") == Some(&settings::Value::Bool(true))
    }

    /// Active whole-view GPU shader filter mode (view-only).
    pub fn view_filter(&self) -> modes::ViewFilter {
        match self.settings.get("viewFilter") {
            Some(settings::Value::Text(raw)) => modes::ViewFilter::from_setting(raw),
            _ if self.settings.get("canvasGray") == Some(&settings::Value::Bool(true)) => {
                modes::ViewFilter::Grayscale
            }
            _ => modes::ViewFilter::Normal,
        }
    }

    /// Whole-view contrast percentage (`0..=200`, `100` = neutral).
    pub fn view_contrast(&self) -> i64 {
        match self.settings.get("viewContrast") {
            Some(settings::Value::Int(n)) => (*n).clamp(0, 200),
            _ => 150,
        }
    }

    /// Whole-view line-art luminance threshold (`0..=255`).
    pub fn view_line_threshold(&self) -> i64 {
        match self.settings.get("viewLineThreshold") {
            Some(settings::Value::Int(n)) => (*n).clamp(0, 255),
            _ => 128,
        }
    }

    /// Shared painter's view-check state for shells and renderers.
    pub fn view_check(&self) -> modes::ViewCheck {
        modes::ViewCheck {
            filter: self.view_filter(),
            contrast: self.view_contrast(),
            line_threshold: self.view_line_threshold(),
            flip_x: self.view_flipped(),
        }
    }

    /// Read the currently open board, if any.
    pub fn board(&self) -> Option<&Board> {
        self.board.as_ref()
    }

    /// Whether the local user asked to join the current board and has not been admitted yet.
    /// While true, the board's content, toolbars, and selection must stay hidden and non-interactive.
    pub fn waiting_for_access(&self) -> bool {
        let Some(id) = self.board_id.as_deref() else { return false };
        // A first-time link guest sees the board once the kept snapshot is in.
        if keep::link_role(self, id).is_some() { return false; }
        self.access.pending.contains_key(id)
            && access::record(self, id)
                .and_then(|record| access::role_of(&record, &self.device.node_id()))
                .is_none()
    }

    /// Whether the open board's canvas content, selection, and overlays may be drawn.
    pub fn board_visible(&self) -> bool {
        self.board.is_some() && !self.waiting_for_access()
    }

    /// Read the logical camera: the settled view every hit test, navigation step and sync message uses.
    /// During a focus animation this is already the target view; draw with [`Core::shown_camera`].
    pub fn camera(&self) -> Camera {
        self.camera
    }

    /// The camera to draw this frame: the logical camera, or a point on the running focus animation.
    /// Only rendering (scene and screen-space overlays) reads it.
    pub fn shown_camera(&self) -> Camera {
        focus::shown(self)
    }

    /// Whether the camera is animating (focus toggle), so the shell must repaint every frame until it settles.
    pub fn camera_animating(&self) -> bool {
        focus::animating(self)
    }

    /// Skip view animations (the OS reduced-motion preference).
    /// Returns `true` when an in-flight animation was stopped so callers redraw the settled view.
    pub fn set_reduced_motion(&mut self, on: bool) -> bool {
        self.focus.set_reduced_motion(on)
    }

    /// Directly replace the camera transform without touching board history.
    pub fn set_camera(&mut self, camera: Camera) {
        self.invalidate_topbar();
        sync::stop_following(self);
        self.focus.settle();
        self.camera = camera;
    }

    /// Read the currently selected item IDs.
    pub fn selection(&self) -> &[String] {
        &self.selection
    }

    /// Restore a saved selection list (dropping any IDs no longer present on the board).
    pub fn restore_selection(&mut self, ids: Vec<String>) -> Vec<Effect> {
        let valid: Vec<String> = match &self.board {
            Some(board) => ids.into_iter().filter(|id| board.get(id).is_some()).collect(),
            None => Vec::new(),
        };
        if valid == self.selection {
            return Vec::new();
        }
        let previous_gif = media::selected_gif(self).map(str::to_owned);
        self.selection = valid;
        let mut effects = vec![Effect::Selection, Effect::View];
        media::sync_player_selection(self, previous_gif.as_deref(), &mut effects);
        effects
    }

    /// Read the active navigation or placement tool.
    pub fn tool(&self) -> Tool {
        self.tool
    }

    /// Read the active shape sub-tool (`Line`, `Arrow`, `Rectangle`, `RoundedRect`, `Ellipse`,
    /// `SpeechBubble`, `Star`, `Polygon`).
    pub fn shape_tool(&self) -> tool::ShapeTool {
        self.shape_tool
    }

    /// Read the reaction sticker the Sticker tool places next (`sticker::DEFAULT` until one is picked).
    pub fn sticker_key(&self) -> &'static str {
        self.sticker
    }

    /// Read the active drawing mode.
    pub fn draw_mode(&self) -> DrawMode {
        self.draw_mode
    }

    /// The in-progress Pen stroke, before it becomes a document item.
    pub fn live_ink(&self) -> Option<ink::LiveInk<'_>> {
        match &self.gesture.state {
            gesture::State::Create { ink: Some(builder), .. } => Some(builder.live()),
            _ => None,
        }
    }

    /// Whether new ink should follow the image it was drawn on.
    pub fn attach_to_image(&self) -> bool {
        !matches!(self.settings.get("attachInkToImage"), Some(settings::Value::Bool(false)))
    }

    /// Item under the local stroke eraser.
    pub fn erase_hover(&self) -> Option<&str> {
        self.erase_hover.as_deref()
    }


    /// Read the active board selection mode.
    pub fn select_mode(&self) -> SelectMode {
        self.select_mode
    }

    /// Read the shape armed for the next drag in crop mode.
    pub fn crop_shape(&self) -> CropShape {
        self.crop_shape
    }

    /// Live elliptical or lasso board marquee in world coordinates.
    pub fn shaped_marquee(&self) -> Option<&select::Marquee> {
        self.shaped_marquee.as_ref()
    }

    /// Live crop draft in world coordinates while drawing a new region.
    pub fn crop_outline(&self) -> Option<&select::Marquee> {
        self.crop_outline.as_ref().filter(|_| self.crop_mode || self.gesture.is_held_crop_region())
    }

    /// Saved shaped mask in world coordinates while showing its full source image.
    pub fn committed_crop_outline(&self) -> Option<select::Marquee> {
        if self.crop_mode && let [id] = self.selection.as_slice() {
            return transform::committed_crop_outline(self.board.as_ref()?.get(id)?);
        }
        None
    }

    /// Active style-defaults slot key (`"shape:rectangle"`, `"draw:pen"`, `"connector"`, `"text"`, …),
    /// or `None` when a non-markup tool is active.
    pub fn active_tool_slot(&self) -> Option<&'static str> {
        tool::slot_for_tool(self.tool, self.shape_tool, self.draw_mode)
    }

    /// Effective remembered [`tool::ToolStyleDefaults`] for `slot` (falling back to built-in defaults).
    pub fn defaults_for_slot(&self, slot: &str) -> tool::ToolStyleDefaults {
        let mut d = tool::defaults_for_slot(&self.tool_defaults, slot);
        if slot == "text" {
            match self.board_text_fill.as_deref() {
                Some("transparent") => {
                    d.fill_color = None;
                    d.fill_cleared = true;
                }
                Some(hex) => {
                    d.fill_color = Some(hex.to_owned());
                    d.fill_cleared = false;
                }
                None => {
                    d.fill_color = None;
                    d.fill_cleared = false;
                }
            }
        }
        d
    }

    /// Whether `id` is the active locally created `NewText` draft still in edit-session storage.
    pub(crate) fn is_draft(&self, id: &str) -> bool {
        self.text_draft_id.as_deref() == Some(id)
            && self.board.as_ref().and_then(Board::draft).is_some_and(|d| d.id == id)
    }

    /// Remember the board's last-chosen text background fill (per-board default).
    pub(crate) fn set_board_text_fill(&mut self, color: &str, persist: bool) -> Result<(), String> {
        let fill = edit::normalize_clearable_color(color);
        self.board_text_fill = Some(fill.clone());
        if persist {
            library::save_board_text_fill(self, fill).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Effective remembered [`tool::ToolStyleDefaults`] for the currently active tool, if any.
    pub fn active_tool_defaults(&self) -> Option<tool::ToolStyleDefaults> {
        self.active_tool_slot().map(|slot| self.defaults_for_slot(slot))
    }

    pub(crate) fn persist_tool_defaults(&mut self) -> Result<(), String> {
        let json = serde_json::to_string(&self.tool_defaults).map_err(|e| e.to_string())?;
        settings::save_key(
            &*self.store,
            &mut self.settings,
            "toolStyleDefaults",
            settings::Value::Text(json),
        )
        .map_err(|e| e.to_string())
    }

    pub(crate) fn record_item_defaults(&mut self, items: &[ref_editor::Node], change: &Edit) -> Vec<Effect> {
        // Item stroke widths are stored in item units, while the remembered defaults stay in
        // on-screen points: `stamp_defaults` scales them to the zoom of the next creation.
        let change = match change {
            Edit::StrokeWidth(width) => {
                Edit::StrokeWidth(width / tool::spawn_scale(self.camera.zoom))
            }
            other => other.clone(),
        };
        let mut changed = false;
        let mut text_fill: Option<String> = None;
        for item in items {
            let Some(slot) = tool::slot_for_item(item) else { continue };
            if slot == "text"
                && let Edit::BoxFill(color)
                | Edit::Color(edit::ColorTarget::BoxFill | edit::ColorTarget::ShapeFill, color) = &change
            {
                text_fill = Some(color.clone());
                continue;
            }
            let entry = self
                .tool_defaults
                .entry(slot.into())
                .or_insert_with(|| tool::ToolStyleDefaults::for_slot(slot));
            if entry.apply_edit(&change) {
                changed = true;
            }
        }
        if changed {
            let _ = self.persist_tool_defaults();
        }
        text_fill
            .and_then(|fill| self.set_board_text_fill(&fill, true).err())
            .map(Effect::Error)
            .into_iter()
            .collect()
    }

    /// Whether a pointer drag gesture is actively moving or arranging items (chrome recedes).
    pub fn working(&self) -> bool {
        self.working
    }

    /// Whether any pointer gesture (move, resize, rotate, pan, marquee, create, or inline text drag) is active.
    pub fn gesture_active(&self) -> bool {
        self.gesture.active() || (self.editing_text && self.text_state.is_dragging())
    }

    /// Whether a real transform drag is running: a move, resize, rotate or crop whose pointer passed the
    /// drag slop and produced a preview. A press or click that has not moved is not a drag, so the gizmo
    /// handles stay solid while a group is merely held (`gizmoFadeInactive`).
    pub fn transform_dragging(&self) -> bool {
        self.gesture.transform_dragging()
    }

    /// Whether a held-`S` colour probe gesture is running (the shell forwards drags outside the window to it).
    pub fn color_probe_active(&self) -> bool {
        self.gesture.is_color_probe()
    }

    /// The pointer button that started the active gesture or inline text drag, if any.
    pub fn active_gesture_button(&self) -> Option<gesture::Button> {
        if self.gesture.active() {
            self.gesture.active_button()
        } else if self.editing_text && self.text_state.is_dragging() {
            Some(gesture::Button::Left)
        } else {
            None
        }
    }

    /// The ID of the table currently being edited in place, if any.
    pub fn editing_table(&self) -> Option<&str> {
        self.editing_table.as_deref()
    }

    /// Persist a custom alternating table style in per-user settings (`settings.json`).
    pub fn save_table_style(&mut self, style: table_style::SavedTableStyle) -> Vec<Effect> {
        let Some(style) = style.normalize() else { return Vec::new() };
        let mut list = self.settings.table_styles().to_vec();
        list.retain(|existing| existing.id != style.id);
        list.push(style);
        if list.len() > table_style::MAX_CUSTOM_STYLES {
            let excess = list.len() - table_style::MAX_CUSTOM_STYLES;
            list.drain(..excess);
        }
        match settings::save_key(
            &*self.store,
            &mut self.settings,
            "tableStyles",
            settings::Value::TableStyles(list),
        ) {
            Ok(()) => vec![Effect::SettingsChanged, Effect::View],
            Err(error) => vec![Effect::Error(error.to_string())],
        }
    }

    /// Remove a saved custom alternating table style from per-user settings (`settings.json`).
    pub fn delete_table_style(&mut self, id: &str) -> Vec<Effect> {
        let mut list = self.settings.table_styles().to_vec();
        let before = list.len();
        list.retain(|existing| existing.id != id);
        if list.len() == before {
            return Vec::new();
        }
        match settings::save_key(
            &*self.store,
            &mut self.settings,
            "tableStyles",
            settings::Value::TableStyles(list),
        ) {
            Ok(()) => vec![Effect::SettingsChanged, Effect::View],
            Err(error) => vec![Effect::Error(error.to_string())],
        }
    }

    /// Whether the last dispatched event only changed the view (zoom, pan, hover): no document change, nothing
    /// to save or send, so shells skip their send-edits step after it.
    pub fn last_event_view_only(&self) -> bool {
        self.view_only
    }

    /// Whether a pointer drag is actively rotating an item.
    pub fn rotating(&self) -> bool {
        self.gesture.is_rotating()
    }

    /// Active canvas item drag (`State::Move` or `State::DragCopyOnly`) eligible for cross-board copy hand-off.
    pub fn active_item_drag(&self) -> Option<gesture::ItemDragInfo> {
        self.gesture.item_drag_info()
    }

    /// Item ID currently hovered as a valid target while dragging a connector or re-attaching an endpoint.
    pub fn connector_hover_target(&self) -> Option<&str> {
        self.gesture.connector_hover_target()
    }

    /// Number of times the selected outermost group's world frame has been computed.
    #[doc(hidden)]
    pub fn group_frame_recomputes(&self) -> u64 {
        self.group_frame_recomputes.get()
    }

    /// Number of times an ungrouped multi-selection's world frame has been computed.
    #[doc(hidden)]
    pub fn multi_frame_recomputes(&self) -> u64 {
        self.multi_frame_recomputes.get()
    }

    /// The selected group as `(group_id, members)`; the deepest group whose members are exactly the
    /// selection wins, so a nested child group resolves to itself rather than its outermost ancestor.
    fn selected_group_members(&self) -> Option<(&str, Vec<&ref_editor::Node>)> {
        if self.selection.len() < 2 { return None; }
        let board = self.board.as_ref()?;
        let items = board.items();
        let shown: Vec<_> = items.iter().copied().filter(|item| self.modes.shows(item)).collect();
        let unshown: Vec<_> = items.iter().copied().filter(|item| !self.modes.shows(item)).collect();
        let (group, _) = crate::doc::selected_group(board.groups(), &shown, &unshown, &self.selection)?;
        let members = items
            .into_iter()
            .filter(|item| item.group.as_deref().is_some_and(|g| crate::doc::in_group_subtree(board.groups(), g, group)))
            .collect();
        Some((group, members))
    }

    fn has_remote_previews(&self) -> bool {
        self.board_id
            .as_deref()
            .and_then(|id| self.sync.sessions.get(id))
            .is_some_and(|s| !s.remote_previews.is_empty())
    }

    fn has_local_live(&self) -> bool {
        self.board.as_ref().is_some_and(Board::has_preview)
            || self.crop_outline().is_some()
            || self.shaped_marquee().is_some_and(|m| !matches!(m, select::Marquee::Rect(_)))
            || self.live_ink().is_some()
    }

    fn resolve_rendered_item<'a>(
        &'a self,
        item: &'a ref_editor::Node,
        zoom: f64,
    ) -> std::borrow::Cow<'a, ref_editor::Node> {
        let rendered = self.render_item(item);
        if rendered.kind == Kind::Connector
            && (rendered.start_binding.is_some() || rendered.end_binding.is_some())
        {
            let from = rendered
                .start_binding
                .as_deref()
                .and_then(|id| self.render_item_by_id(id))
                .map(|n| text::on_screen(&n, zoom).into_owned());
            let to = rendered
                .end_binding
                .as_deref()
                .and_then(|id| self.render_item_by_id(id))
                .map(|n| text::on_screen(&n, zoom).into_owned());
            let gap = markup::connector_gap(zoom);
            return std::borrow::Cow::Owned(markup::resolve_connector_node(
                &rendered,
                from.as_ref(),
                to.as_ref(),
                gap,
            ));
        }
        match rendered {
            std::borrow::Cow::Borrowed(b) => text::on_screen(b, zoom),
            std::borrow::Cow::Owned(o) => std::borrow::Cow::Owned(text::on_screen(&o, zoom).into_owned()),
        }
    }

    fn cached_selected_group(&self, need_frame: bool, zoom: f64) -> Option<CachedGroup> {
        if self.selection.len() < 2 {
            return None;
        }
        let board = self.board.as_ref()?;
        if self.has_remote_previews() {
            return self.compute_cached_group(zoom);
        }
        let board_rev = board.revision();
        let overlay = self.modes.overlay;
        let slide_id = self.modes.slideshow.as_ref().and_then(|s| s.ids.get(s.index).map(String::as_str));

        let zoom_stale = {
            let borrowed = self.selected_group_cache.borrow();
            match borrowed.as_ref() {
                Some(cached)
                    if cached.board_rev == board_rev
                        && cached.overlay == overlay
                        && cached.slide_id.as_deref() == slide_id
                        && cached.selection == self.selection
                        && cached.fill_preview == self.group_fill.preview =>
                {
                    match &cached.group {
                        None => return None,
                        Some(group) if !need_frame || !group.zoom_dependent || group.frame_zoom.to_bits() == zoom.to_bits() => {
                            return Some(group.clone());
                        }
                        Some(_) => true,
                    }
                }
                _ => false,
            }
        };

        let group = self.compute_cached_group(zoom);
        if zoom_stale {
            if let Some(entry) = self.selected_group_cache.borrow_mut().as_mut() {
                entry.group = group.clone();
            }
        } else {
            *self.selected_group_cache.borrow_mut() = Some(SelectedGroupCache {
                board_rev,
                overlay,
                slide_id: slide_id.map(str::to_owned),
                selection: self.selection.clone(),
                fill_preview: self.group_fill.preview.clone(),
                group: group.clone(),
            });
        }
        group
    }

    fn compute_cached_group(&self, zoom: f64) -> Option<CachedGroup> {
        let (group_id, members) = self.selected_group_members()?;
        self.group_frame_recomputes.set(self.group_frame_recomputes.get() + 1);
        let mut zoom_dependent = false;
        // A locked Group record locks the whole group like locked members, at any nesting depth and
        // through every member (a locked child group inside the selection included); the entered
        // group's locks are open, so drilling into a locked group gives it live handles again.
        let entered = self.gesture.entered_group();
        let groups = self.board.as_ref().map(|board| board.groups());
        let mut locked = false;
        let mut visible = Vec::with_capacity(members.len());
        for item in &members {
            locked |= item.locked;
            if let Some(groups) = groups {
                locked |= crate::gesture::locked_scope(groups, item, entered).is_some();
            }
            if self.modes.shows(item) {
                zoom_dependent |= item.keep_screen_size
                    || (item.kind == Kind::Connector
                        && (item.start_binding.is_some() || item.end_binding.is_some()));
                visible.push(self.resolve_rendered_item(item, zoom));
            }
        }
        let mut frame = transform::group_frame(visible.iter().map(|item| item.as_ref()));
        // A filled group draws its background PAD beyond the members; the selection outline and handles
        // sit on that background so they match it, instead of a smaller rect inside the fill.
        if self.fill_drawn(group_id)
            && let Some([x, y, w, h]) = self.group_fill_rect(group_id)
        {
            (frame.x, frame.y, frame.width, frame.height) = (x, y, w, h);
        }
        frame.locked |= locked;
        Some(CachedGroup { locked, zoom_dependent, frame_zoom: zoom, frame })
    }

    fn selected_group_locked(&self) -> Option<bool> {
        if self.selection.len() < 2 {
            return None;
        }
        let board = self.board.as_ref()?;
        let board_rev = board.revision();
        let overlay = self.modes.overlay;
        let slide_id = self.modes.slideshow.as_ref().and_then(|s| s.ids.get(s.index).map(String::as_str));
        if let Some(cached) = self.selected_group_cache.borrow().as_ref()
            && cached.board_rev == board_rev
            && cached.overlay == overlay
            && cached.slide_id.as_deref() == slide_id
            && cached.selection == self.selection
        {
            return cached.group.as_ref().map(|g| g.locked);
        }
        if self.has_remote_previews() {
            return self.selected_group_members().map(|(_, members)| {
                let entered = self.gesture.entered_group();
                let groups = self.board.as_ref().map(|board| board.groups());
                members.iter().any(|item| {
                    item.locked
                        || groups.is_some_and(|groups| crate::gesture::locked_scope(groups, item, entered).is_some())
                })
            });
        }
        self.cached_selected_group(false, self.shown_camera().zoom).map(|group| group.locked)
    }

    /// Whether `item` is guarded by a locked group at any nesting depth that is not entered: such an
    /// item is one unit with its group and gets no live handles, resize cursor or inline edit (the same
    /// rule gestures apply, so what is drawn and what a press does never disagree).
    pub fn item_group_locked(&self, item: &ref_editor::Node) -> bool {
        self.board.as_ref().is_some_and(|board| {
            crate::gesture::locked_scope(board.groups(), item, self.gesture.entered_group()).is_some()
        })
    }

    /// Hidden members (Layers, overlay mode) of every group whose shown members are all selected: a
    /// transform of the selection carries them along and honours their locks. The deepest such group of
    /// each selected item wins, so a fully selected nested child group carries its own hidden members.
    fn unshown_selected_group_members<'b>(&self, board: &'b Board) -> Vec<&'b ref_editor::Node> {
        let ids: std::collections::HashSet<&str> = self.selection.iter().map(String::as_str).collect();
        let groups = board.groups();
        let items = board.items();
        // A shown, unselected member blocks its group and every ancestor from carrying hidden members.
        let mut blocked: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for item in items.iter().copied().filter(|item| {
            self.modes.shows(item) && !ids.contains(item.id.as_str())
        }) {
            if let Some(group) = item.group.as_deref() {
                blocked.extend(crate::doc::group_chain(groups, group));
            }
        }
        let mut roots: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for item in items.iter().copied().filter(|item| ids.contains(item.id.as_str())) {
            let Some(group) = item.group.as_deref() else { continue };
            if let Some(root) = crate::doc::group_chain(groups, group)
                .into_iter()
                .find(|id| !blocked.contains(id))
            {
                roots.insert(root);
            }
        }
        if roots.is_empty() {
            return Vec::new();
        }
        items
            .into_iter()
            .filter(|item| {
                !self.modes.shows(item)
                    && item.group.as_deref().is_some_and(|g| {
                        crate::doc::group_chain(groups, g).iter().any(|id| roots.contains(id))
                    })
            })
            .collect()
    }

    fn compute_multi_scale_frame(&self, board: &Board, zoom: f64) -> Option<CachedMultiScale> {
        if self.selected_group_locked().is_some() {
            return None;
        }
        self.multi_frame_recomputes.set(self.multi_frame_recomputes.get() + 1);
        let mut seen = std::collections::HashSet::with_capacity(self.selection.len());
        let mut zoom_dependent = false;
        let mut shown = Vec::with_capacity(self.selection.len());
        for id in &self.selection {
            if !seen.insert(id.as_str()) {
                continue;
            }
            let Some(item) = board.get(id) else { continue };
            if !self.modes.shows(item) {
                continue;
            }
            zoom_dependent |= item.keep_screen_size
                || (item.kind == Kind::Connector
                    && (item.start_binding.is_some() || item.end_binding.is_some()));
            shown.push(self.resolve_rendered_item(item, zoom));
        }
        let shown_refs: Vec<&ref_editor::Node> = shown.iter().map(|item| item.as_ref()).collect();
        let unshown = self.unshown_selected_group_members(board);
        let (frame, _) = gesture::multi_scale(&shown_refs, &unshown, board.groups(), self.gesture.entered_group())?;
        Some(CachedMultiScale { zoom_dependent, frame_zoom: zoom, frame })
    }

    /// The frame an ungrouped multi-selection's handles scale (`gesture::multi_scale`), `None` for a
    /// single selected group or when nothing can scale; locked when a member or the board is.
    pub(crate) fn multi_scale_frame(&self, zoom: f64) -> Option<ref_editor::Node> {
        if self.selection.len() < 2 {
            return None;
        }
        let board = self.board.as_ref()?;
        let finish = |mut frame: ref_editor::Node| {
            frame.locked |= sync::read_only(self);
            frame
        };
        if self.has_remote_previews() {
            return self.compute_multi_scale_frame(board, zoom).map(|c| finish(c.frame));
        }
        let board_rev = board.revision();
        let overlay = self.modes.overlay;
        let slide_id = self.modes.slideshow.as_ref().and_then(|s| s.ids.get(s.index).map(String::as_str));

        let zoom_stale = {
            let borrowed = self.multi_scale_cache.borrow();
            match borrowed.as_ref() {
                Some(cached)
                    if cached.board_rev == board_rev
                        && cached.overlay == overlay
                        && cached.slide_id.as_deref() == slide_id
                        && cached.selection == self.selection =>
                {
                    match &cached.frame {
                        None => return None,
                        Some(entry) if !entry.zoom_dependent || entry.frame_zoom.to_bits() == zoom.to_bits() => {
                            return Some(finish(entry.frame.clone()));
                        }
                        Some(_) => true,
                    }
                }
                _ => false,
            }
        };

        let entry = self.compute_multi_scale_frame(board, zoom);
        if zoom_stale {
            if let Some(slot) = self.multi_scale_cache.borrow_mut().as_mut() {
                slot.frame = entry.clone();
            }
        } else {
            *self.multi_scale_cache.borrow_mut() = Some(MultiScaleCache {
                board_rev,
                overlay,
                slide_id: slide_id.map(str::to_owned),
                selection: self.selection.clone(),
                frame: entry.clone(),
            });
        }
        entry.map(|c| finish(c.frame))
    }

    /// Screen outline `[x, y, w, h]` and resize handle centres for an ungrouped multi-selection,
    /// drawn from one transform frame computed from the rendered, scalable members at the shown
    /// camera. Returns `None` for a single selected group or when nothing in the selection scales.
    pub fn multi_selection_overlay(&self) -> Option<([f32; 4], Vec<[f32; 2]>)> {
        if !self.caps.edit || self.waiting_for_access() || self.crop_mode || self.editing_text {
            return None;
        }
        let cam = self.shown_camera();
        let frame = self.multi_scale_frame(cam.zoom)?;
        let rect = cam.rect_to_screen([frame.x, frame.y, frame.width, frame.height]).map(|v| v as f32);
        let handles = if frame.locked {
            Vec::new()
        } else {
            select::resize_handles(&frame, cam.zoom)
                .into_iter()
                .map(|(_, local)| cam.to_screen(select::to_world(&frame, local)).map(|v| v as f32))
                .collect()
        };
        Some((rect, handles))
    }

    /// Screen centres of the resize handles of an ungrouped multi-selection, as drawn this frame; empty
    /// when it is locked, read-only, too small on screen or has nothing that scales.
    pub fn multi_selection_handles(&self) -> Vec<[f32; 2]> {
        self.multi_selection_overlay().map_or_else(Vec::new, |(_, handles)| handles)
    }

    fn selected_group_frame(&self, zoom: f64) -> Option<ref_editor::Node> {
        self.cached_selected_group(true, zoom).map(|group| group.frame)
    }

    /// The transform outline and handles for a selected outermost group.
    pub fn group_selection_overlay(&self) -> Option<select::SelectionOverlay> {
        if !self.caps.edit || self.waiting_for_access() || self.crop_mode || self.editing_text {
            return None;
        }
        let cam = self.shown_camera();
        let mut frame = match &self.gesture.state {
            gesture::State::Rotate { target: gesture::TransformTarget::Group { frame, .. }, rotation, .. } => {
                let mut frame = frame.clone();
                frame.rotation = *rotation;
                frame
            }
            _ => self.selected_group_frame(cam.zoom)?,
        };
        frame.locked |= sync::read_only(self);
        Some(select::overlay_with(&frame, &cam, None, self.handle_metrics()))
    }

    /// Re-read the window-wide `appOpacity` from the shared `settings.json`: each tab keeps its own
    /// in-memory settings, so a tab mounted after another tab changed the opacity must not reset
    /// the window to its stale value. Returns whether the in-memory value changed.
    pub fn reload_app_opacity(&mut self) -> bool {
        self.reload_shared_settings(&["appOpacity"])
    }

    /// Re-read the per-window platform settings (`windowStyle`, `maximizeOverTaskbar`,
    /// `resizeBorderWidth`, `focusOnDrop`) from the shared `settings.json`, for the same reason as
    /// [`Self::reload_app_opacity`]: a tab mounted (or a window open) after another tab changed them
    /// must not push its stale values onto the shared OS window. Returns whether any value changed.
    pub fn reload_platform_window_settings(&mut self) -> bool {
        self.reload_shared_settings(&["windowStyle", "maximizeOverTaskbar", "resizeBorderWidth", "focusOnDrop"])
    }

    fn reload_shared_settings(&mut self, keys: &[&str]) -> bool {
        let Some(text) = self.store.read("settings.json").and_then(|b| String::from_utf8(b).ok()) else {
            return false;
        };
        let stored = settings::Settings::from_json(&text);
        let mut changed = false;
        for key in keys {
            let Some(value) = stored.get(key).cloned() else { continue };
            if self.settings.get(key) != Some(&value) && self.settings.set(key, value).is_ok() {
                changed = true;
            }
        }
        changed
    }

    /// Re-read window-wide UI chrome settings (`uiPinned`, `titleBarVisibility`) from `settings.json`
    /// so switching tabs in one window never restores another tab's stale in-memory chrome state.
    pub fn reload_chrome_settings(&mut self) -> bool {
        let Some(text) = self.store.read("settings.json").and_then(|b| String::from_utf8(b).ok()) else {
            return false;
        };
        let stored = settings::Settings::from_json(&text);
        let mut changed = false;
        for key in ["uiPinned", "titleBarVisibility"] {
            if let Some(value) = stored.get(key).cloned()
                && self.settings.get(key) != Some(&value)
                && self.settings.set(key, value).is_ok()
            {
                changed = true;
            }
        }
        if changed {
            self.invalidate_topbar();
        }
        changed
    }

    /// Whether a press at `screen` lands on empty canvas: no shown item (locked ones included) and
    /// no selection handle, rotate zone or connector end. Window lock pans only there (PureRef
    /// "Pan (while locked): Left MB"), so items, handles and double-clicks keep working.
    pub fn empty_canvas_at(&self, screen: [f64; 2]) -> bool {
        use select::CanvasCursor;
        if matches!(
            self.canvas_cursor(Some(screen), false),
            CanvasCursor::Resize(_) | CanvasCursor::Rotate(_) | CanvasCursor::Grab
        ) {
            return false;
        }
        let Some(board) = self.board.as_ref() else { return true };
        let cam = self.shown_camera();
        let shown: Vec<_> = board
            .items()
            .into_iter()
            .filter(|node| self.modes.shows(node))
            .map(|node| resolve_item_for_view(board, node, cam.zoom))
            .collect();
        let items: Vec<&ref_editor::Node> = shown.iter().map(|n| n.as_ref()).collect();
        select::hit_any_at(&items, cam.to_world(screen), cam.zoom).is_none()
    }

    /// Decide the platform-neutral canvas cursor for the current tool, gesture, and hover point.
    pub fn canvas_cursor(&self, screen: Option<[f64; 2]>, space: bool) -> select::CanvasCursor {
        use select::CanvasCursor;
        if self.waiting_for_access() {
            return CanvasCursor::Default;
        }
        let cam = self.shown_camera();
        let orient = |angle: f64| if cam.flip_x { -angle } else { angle };
        match &self.gesture.state {
            gesture::State::Pan { .. }
            | gesture::State::Zoom { .. }
            | gesture::State::CropPan { .. }
            | gesture::State::CropZoom { .. }
            | gesture::State::ModDrag { .. }
            | gesture::State::ParamHandle { .. }
            | gesture::State::Reconnect { .. } => return CanvasCursor::Grabbing,
            gesture::State::Rotate { rotation, edge, .. } => {
                return CanvasCursor::Rotate(orient(rotation + edge.angle_offset()));
            }
            gesture::State::Resize { target, handle, .. } => {
                return CanvasCursor::Resize(orient(target.frame().rotation + handle.angle_offset()));
            }
            gesture::State::CropRegion { .. }
            | gesture::State::ColorProbe { .. }
            | gesture::State::CoordProbe { .. }
            | gesture::State::Connect { .. } => {
                return CanvasCursor::Crosshair;
            }
            gesture::State::Move { .. }
            | gesture::State::DragCopyOnly { .. }
            | gesture::State::Crop { .. }
            | gesture::State::Create { .. }
            | gesture::State::Erase { .. }
            | gesture::State::ContinuousSelect { .. }
            | gesture::State::Marquee { .. } => {
                return if self.tool == Tool::Select { CanvasCursor::Default } else { CanvasCursor::Crosshair };
            }
            gesture::State::Idle => {}
        }
        if (space && self.nav().preset.space_pan) || self.tool == Tool::Hand {
            return CanvasCursor::Grab;
        }
        if self.tool != Tool::Select {
            return CanvasCursor::Crosshair;
        }
        let Some(at) = screen else { return CanvasCursor::Default };
        if self.modes.slideshow.is_some() || !self.caps.edit {
            return CanvasCursor::Default;
        }
        if self.editing_text {
            if let Some((item, handle)) = self.editing_resize_handle_at(at) {
                return CanvasCursor::Resize(orient(item.rotation + handle.angle_offset()));
            }
            return CanvasCursor::Default;
        }
        let metrics = self.handle_metrics();
        if !self.crop_mode && !sync::read_only(self) && let Some(frame) = self.selected_group_frame(cam.zoom) {
            if let Some(handle) = select::handle_at_with(&frame, &cam, at, metrics) {
                return CanvasCursor::Resize(orient(frame.rotation + handle.angle_offset()));
            }
            if let Some(edge) = select::rotate_zone_at_with(&frame, &cam, at, metrics) {
                return CanvasCursor::Rotate(orient(frame.rotation + edge.angle_offset()));
            }
            return CanvasCursor::Default;
        }
        if self.selection.len() >= 2 && !self.crop_mode && !sync::read_only(self) {
            if let Some(frame) = self.multi_scale_frame(cam.zoom)
                && !frame.locked
            {
                if let Some(handle) = select::handle_at_with(&frame, &cam, at, metrics) {
                    return CanvasCursor::Resize(orient(frame.rotation + handle.angle_offset()));
                }
                if let Some(edge) = select::rotate_zone_at_with(&frame, &cam, at, metrics) {
                    return CanvasCursor::Rotate(orient(frame.rotation + edge.angle_offset()));
                }
            }
            return CanvasCursor::Default;
        }
        let [selected_id] = self.selection.as_slice() else { return CanvasCursor::Default };
        let Some(board) = self.board.as_ref() else {
            return CanvasCursor::Default;
        };
        let Some(item) = board.get(selected_id) else {
            return CanvasCursor::Default;
        };
        if item.locked || !self.modes.shows(item) || self.item_group_locked(item) {
            return CanvasCursor::Default;
        }
        let item = self.resolve_rendered_item(item, cam.zoom);
        let item = item.as_ref();
        if self.crop_mode {
            if self.crop_shape != CropShape::Rect || item.crop_shape != CropShape::Rect {
                let world = cam.to_world(at);
                return if transform::crop_start_uv(item, world, cam.zoom).is_some() {
                    CanvasCursor::Crosshair
                } else {
                    CanvasCursor::Default
                };
            }
            if transform::crop_capable(item) && item.crop.is_some() {
                let world = cam.to_world(at);
                if transform::crop_handle_at(item, world, cam.zoom).is_none()
                    && transform::point_in_crop_frame(item, world)
                {
                    return CanvasCursor::Grab;
                }
            }
            return CanvasCursor::Default;
        }
        if select::connector_end_at(item, &cam, at, metrics).is_some() {
            return CanvasCursor::Grab;
        }
        match gesture::handle_hit_at(item, &cam, at, metrics, true) {
            Some(gesture::HandleHit::Param(_)) => return CanvasCursor::Grab,
            Some(gesture::HandleHit::Resize(handle)) => {
                return CanvasCursor::Resize(orient(item.rotation + handle.angle_offset()));
            }
            None => {}
        }
        if let Some(edge) = select::rotate_zone_at_with(item, &cam, at, metrics) {
            return CanvasCursor::Rotate(orient(item.rotation + edge.angle_offset()));
        }
        CanvasCursor::Default
    }

    fn editing_resize_handle_at(&self, screen: [f64; 2]) -> Option<(ref_editor::Node, select::Handle)> {
        if self.tool != Tool::Select
            || self.crop_mode
            || self.modes.slideshow.is_some()
            || !self.caps.edit
            || sync::read_only(self)
        {
            return None;
        }
        if !(self.editing_text || self.text_draft_id.is_some()) {
            return None;
        }
        let [selected_id] = self.selection.as_slice() else { return None };
        let edit_id = self.editing_text_id.as_deref().or(self.text_draft_id.as_deref())?;
        if selected_id != edit_id {
            return None;
        }
        let item = self.board.as_ref()?.get(selected_id)?;
        if item.locked
            || !self.modes.shows(item)
            || !matches!(item.kind, Kind::Note | Kind::Text | Kind::Rectangle | Kind::Ellipse)
        {
            return None;
        }
        let cam = self.shown_camera();
        let item = self.resolve_rendered_item(item, cam.zoom);
        let metrics = self.handle_metrics();
        let handle = select::handle_at_with_band(&item, &cam, screen, metrics, true)?;
        Some((item.into_owned(), handle))
    }

    /// Whether `screen` hits a resize handle of the note or shape currently being edited.
    pub fn is_editing_resize_handle_at(&self, screen: [f64; 2]) -> bool {
        self.dialog.is_none() && self.popover.is_none() && self.editing_resize_handle_at(screen).is_some()
    }

    /// Whether the main application menu bar or one of its dropdowns is open.
    pub fn menu_open(&self) -> bool {
        self.popover.as_deref().is_some_and(|p| p.starts_with("menu:"))
    }

    /// Whether a right-click context menu is open.
    pub fn context_menu_open(&self) -> bool {
        self.popover.as_deref().is_some_and(|p| p.starts_with("ctx:"))
    }

    /// The active popover or open select identifier, if any.
    pub fn popover_id(&self) -> Option<&str> {
        self.popover.as_deref()
    }

    /// Whether the open popover is one of the two Adjust Color panels.
    fn adjust_popover_open(&self) -> bool {
        matches!(self.popover_id(), Some("sel:adjust:popover" | "properties:adjust:popover"))
    }

    /// Whether external files are currently being dragged over the canvas window.
    pub fn dragging_files(&self) -> bool {
        self.media.dragging_files
    }

    /// Update the file drag-over overlay state and optional `(first_name, extra_count)` preview.
    pub fn set_dragging_files(&mut self, active: bool, preview: Option<(String, usize)>) -> Vec<Effect> {
        let next_preview = if active { preview } else { None };
        if self.media.dragging_files == active && self.media.drag_preview == next_preview {
            return Vec::new();
        }
        self.media.dragging_files = active;
        self.media.drag_preview = next_preview;
        vec![Effect::View]
    }

    /// Read the active busy pill message, if any background work is running.
    pub fn busy(&self) -> Option<&str> {
        self.media.busy.as_deref()
    }

    /// Set or clear the top-center busy pill label.
    pub fn set_busy(&mut self, label: Option<String>) -> Vec<Effect> {
        if self.media.busy == label {
            return Vec::new();
        }
        if label.is_none() {
            let mut effects = crate::media::clear_busy(self);
            effects.push(Effect::View);
            return effects;
        }
        self.media.busy = label;
        vec![Effect::View]
    }

    /// Set or clear the startup error card `(title, detail)` shown with a Retry button.
    pub fn set_startup_error(&mut self, error: Option<(String, String)>) -> Vec<Effect> {
        if self.media.startup_error == error {
            return Vec::new();
        }
        self.media.startup_error = error;
        vec![Effect::View]
    }

    /// Return the item ID currently open in the floating media player bar, if any.
    pub fn active_media(&self) -> Option<&str> {
        self.media.active.as_deref()
    }

    /// Active pointer-adjacent HUD readout pill (colour code, image coordinates, or opacity %).
    pub fn hud_view(&self) -> Option<HudView> {
        if self.waiting_for_access() {
            return None;
        }
        match &self.gesture.state {
            gesture::State::ModDrag {
                kind: gesture::ModDragKind::Opacity,
                pointer,
                opacity_pct: Some(pct),
                ..
            } => Some(HudView {
                text: format!("Opacity {pct} %"),
                swatch: None,
                at: hud_near_pointer(*pointer, self.viewport),
            }),
            gesture::State::ColorProbe { .. } => self.color_probe.map(|(rgb, at)| HudView {
                text: gesture::color_hud_text(rgb),
                swatch: Some(rgb),
                at: hud_near_pointer(at, self.viewport),
            }),
            gesture::State::CoordProbe { item_id, at, world } => {
                let item = self.board.as_ref()?.get(item_id)?;
                let (sw, sh) = self.source_size(item)?;
                let [u, v] = eyedropper_uv(item, *world);
                let px = (u * sw + 1e-6).floor().clamp(0.0, (sw - 1.0).max(0.0)) as u64;
                let py = (v * sh + 1e-6).floor().clamp(0.0, (sh - 1.0).max(0.0)) as u64;
                Some(HudView {
                    text: gesture::image_info_text(item, Some((sw, sh)), Some([px, py])),
                    swatch: None,
                    at: hud_near_pointer(*at, self.viewport),
                })
            }
            _ => None,
        }
    }

    /// Build the action availability state from board state and shell UI flags.
    pub fn ui_state(&self, popover_open: bool, editing_text: bool) -> action::State {
        if self.waiting_for_access() {
            return action::State { popover_open: true, ..Default::default() };
        }
        let selected: Vec<_> = self
            .board
            .as_ref()
            .map(|board| self.selection.iter().filter_map(|id| board.get(id)).collect())
            .unwrap_or_default();
        let has_selection = !selected.is_empty();
        action::State {
            has_selection,
            locked: has_selection && selected.iter().all(|item| item.locked),
            group_locked: self.selected_group_locked(),
            is_media: selected
                .iter()
                .any(|item| matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed)),
            is_text: selected.len() == 1
                && matches!(selected[0].kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse | Kind::Chip),
            popover_open: popover_open || self.popover.is_some() || self.dialog.is_some_and(|d| !SIDE_PANELS.contains(&d)),
            editing_text,
            can_undo: self.board.as_ref().is_some_and(Board::can_undo),
            can_redo: self.board.as_ref().is_some_and(Board::can_redo),
            has_items: self.board.as_ref().is_some_and(|board| !board.items().is_empty()),
            tool_active: self.tool != Tool::Select,
            image_count: selected.iter().filter(|item| crate::transform::is_image(item)).count(),
            draw_active: self.draw_session && is_draw_tool(self.tool),
        }
    }

    /// Resolve input into state changes and shell effects.
    pub fn dispatch(&mut self, event: Event, state: &action::State) -> Vec<Effect> {
        let toast_pushes_before = self.sync.toasts.push_count;
        let before = self.shell_state();
        let view_event = matches!(
            event,
            Event::Wheel(_) | Event::Pinch { .. } | Event::PointerMove(_) | Event::PointerHold(_)
        );
        let (dirty_before, working_before) = (self.library.dirty, self.working);
        let following_before = self.sync.following.clone();
        let pre_board_id = self.board_id.clone();
        let pre_live = if self.has_local_live() { live::build_local(self) } else { None };
        let pre_commit_rev = self.board.as_ref().map(Board::commit_rev);
        let preview_rev_before = self.board.as_ref().map(Board::preview_rev);
        let crop_before = self.crop_outline().cloned();
        let shaped_before = self.shaped_marquee.clone();
        let ink_before = self.live_ink().map(|ink| ink.serial);
        // Input that begins a gesture or navigates (press, wheel, pinch) captures the shown frame
        // before stopping a running focus animation, so hit tests and zoom/pan act on what the user
        // actually sees instead of jumping to the destination view first.
        let interrupted_anim = if !self.waiting_for_access() && self.modes.slideshow.is_none() {
            match event {
                Event::PointerDown(_) => focus::freeze(self, true),
                Event::Wheel(_) | Event::Pinch { .. } => focus::freeze(self, false),
                _ => false,
            }
        } else {
            false
        };
        let previous_gif = media::selected_gif(self).map(str::to_owned);
        let camera_before = self.camera;
        let mut effects = self.dispatch_inner(event, state);
        if EMBED && self.camera != camera_before
            && let Some(extent) = self.board.as_ref().and_then(|b| camera::extent(&b.items().into_iter().filter(|i| !i.hidden).collect::<Vec<_>>()))
        {
            self.camera = self.camera.kept(camera_before, extent, self.viewport);
        }
        if !view_event {
            effects.extend(linked_images::refresh_authority(self));
        }
        media::sync_player_selection(self, previous_gif.as_deref(), &mut effects);
        if panels::devices::settle(self) && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        effects.extend(hub::changed(self));
        // A double-click press focuses on its release, which still needs the target it interrupted.
        if !self.gesture.focus_pending() {
            self.focus.clear_interrupted();
        }
        if interrupted_anim && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        if (self.editing_text || self.text_draft_id.is_some()) && sync::read_only(self) {
            effects.extend(self.finish_text_edit());
            effects.push(Effect::EndEdit);
        }
        if self.erase_hover.is_some() && (!self.caps.edit || sync::read_only(self)) {
            effects.extend(self.set_erase_hover(None));
        }
        // Closing the Adjust Color popover mid-drag (Escape, its trigger, a sheet close) must not leave an
        // uncommitted `board.preview` behind: settle the drag at the end of that same event.
        if self.adjust_preview && !self.adjust_popover_open() {
            effects.extend(self.commit_image_adjust());
        }
        // A group fill preview never outlives its picker (Escape, dismissal, another target).
        if self.drop_stale_fill_preview() && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        let post_live_active = self.has_local_live();
        let committed_local = self.board_id == pre_board_id
            && self.board.as_ref().map(Board::commit_rev) != pre_commit_rev;
        let held_changed = sync::reconcile_held_live(self, pre_live, post_live_active, committed_local);
        let preview_changed = self.board.as_ref().map(Board::preview_rev) != preview_rev_before;
        let draft_changed = self.crop_outline() != crop_before.as_ref()
            || self.shaped_marquee != shaped_before
            || self.live_ink().map(|ink| ink.serial) != ink_before;
        if (preview_changed || draft_changed || held_changed)
            && let Some(presence) = sync::presence_effect(self)
        {
            if let Some(slot) = effects.iter_mut().rev().find(|e| matches!(e, Effect::Net(net::Out::Presence { .. }))) {
                *slot = presence;
            } else {
                effects.push(presence);
            }
        }
        effects.extend(self.shell_changes(before));
        self.sync_global_hotkeys_after(&mut effects);
        self.view_only = view_event
            && dirty_before == self.library.dirty
            && working_before == self.working
            && following_before == self.sync.following
            && effects.iter().all(|e| matches!(e, Effect::View | Effect::Net(net::Out::Presence { .. })));
        if !self.view_only {
            self.topbar_cache.get_mut().take();
        }
        if self.sync.toasts.push_count == toast_pushes_before {
            for effect in &effects {
                match effect {
                    Effect::Error(msg) => {
                        let shown_by_auth = !self.auth.error.is_empty()
                            && !self.auth.error_dismissed
                            && self.auth.error == *msg;
                        if !shown_by_auth {
                            panels::toasts::push_error(self, msg.clone(), String::new());
                        }
                    }
                    Effect::Notice(msg) => {
                        panels::toasts::push_notice(self, msg.clone(), String::new());
                    }
                    _ => {}
                }
            }
        }
        // `about_update_first` only means anything while About is open. Every close path (Esc, the Done
        // button, a capability change, a board switch) leaves About, so the card never stays promoted.
        if self.dialog != Some(ui::Panel::About) {
            self.media.about_update_first = false;
        }
        // Dropped board files wait only while their choice dialog is open (every close path frees them).
        if self.dialog != Some(ui::Panel::ImportChoice) && !self.pur_page.pending_is_empty() {
            self.pur_page.clear_pending();
        }
        effects
    }

    /// Start-up sync of the saved Global shortcuts (desktop only): call once per window's core after
    /// capabilities are set. The shell's registration is idempotent, so a second window is harmless.
    pub fn startup_global_hotkeys(&mut self) -> Vec<Effect> {
        if !self.caps.windows {
            return Vec::new();
        }
        let list = panels::shortcuts::global_hotkeys(self);
        self.global_hotkeys_synced = Some(list.clone());
        if list.is_empty() { Vec::new() } else { vec![Effect::SyncGlobalHotkeys(list)] }
    }

    /// Re-sync system-wide hotkeys when a settings change (import, restore, reset, chord override)
    /// altered the Global list or its chords.
    fn sync_global_hotkeys_after(&mut self, effects: &mut Vec<Effect>) {
        if !self.caps.windows {
            return;
        }
        if let Some(Effect::SyncGlobalHotkeys(list)) = effects.iter().rev().find(|e| matches!(e, Effect::SyncGlobalHotkeys(_))) {
            self.global_hotkeys_synced = Some(list.clone());
            return;
        }
        if !effects.contains(&Effect::SettingsChanged) {
            return;
        }
        let list = panels::shortcuts::global_hotkeys(self);
        if self.global_hotkeys_synced.clone().unwrap_or_default() != list {
            self.global_hotkeys_synced = Some(list.clone());
            effects.push(Effect::SyncGlobalHotkeys(list));
        }
    }

    fn shell_state(&self) -> ShellState {
        ShellState {
            stage: self.modes.slideshow.is_some(),
            awake: self.modes.slideshow.as_ref().is_some_and(|s| s.playing),
            title: self.board.as_ref().map(|b| b.title().to_owned()).unwrap_or_default(),
            camera: self.camera,
            viewport: self.viewport,
            selection: if self.sync.screen_density.is_some() { self.selection.clone() } else { Vec::new() },
        }
    }

    /// Effects for state the shell mirrors (full screen, wake lock, title) and on-screen blob priority.
    fn shell_changes(&mut self, before: ShellState) -> Vec<Effect> {
        let now = self.shell_state();
        let mut effects = Vec::new();
        if now.stage != before.stage { effects.push(Effect::Fullscreen(now.stage)); }
        if now.awake != before.awake { effects.push(Effect::KeepAwake(now.awake)); }
        if now.title != before.title { effects.push(Effect::Title(now.title)); }
        if now.camera != before.camera || now.viewport != before.viewport || now.selection != before.selection {
            effects.extend(sync::prioritize_visible(self));
        }
        effects
    }

    fn dispatch_inner(&mut self, event: Event, state: &action::State) -> Vec<Effect> {
        // The import choice is modal: menu shortcuts, commands and text keys never reach the board.
        if self.dialog == Some(ui::Panel::ImportChoice) {
            match &event {
                Event::Run(
                    action::Action::ClosePopover
                    | action::Action::NewTab
                    | action::Action::CloseTab
                    | action::Action::NextTab
                    | action::Action::PrevTab
                    | action::Action::MoveTabToNewWindow,
                ) => {}
                Event::Run(_) | Event::TextKey(_) | Event::Ui(ui::Panel::MainMenu, ..) => return Vec::new(),
                _ => {}
            }
        }
        if EMBED && matches!(event, Event::OpenBoard(_) | Event::OpenLink(_) | Event::ExecuteOpen(_) | Event::Net(_)
            | Event::Account(_) | Event::Auth(_) | Event::UpdateStatus(_) | Event::Notices(_) | Event::ShowUpdate(_)
            | Event::ImportStep { .. } | Event::ImportFinish { .. } | Event::StartupRetried(_) | Event::CapturedRegion(_)
            | Event::Folder { .. } | Event::LinkedImported(_) | Event::SmallMade { .. } | Event::LinkedChecked(_) | Event::LinkedFolderScanned(_)
            | Event::LinkedOriginals(_) | Event::LibraryFolderSwitched { .. } | Event::AvatarCached { .. }
            | Event::AppWindows(_) | Event::LogContent(_) | Event::CloseRequested | Event::ExternalPurSaved { .. }
            | Event::GlobalShortcut(_) | Event::SpaceMouse { .. })
        {
            return Vec::new();
        }
        match event {
            Event::Key(chord) => {
                self.end_crop_scale_group();
                if self.screen_color_pick.is_some() && keys::is_cancel_chord(&chord) {
                    return self.cancel_gesture();
                }
                if self.dialog == Some(ui::Panel::Overlay) {
                    let id = if chord == keys::parse("enter").expect("enter chord") {
                        panels::overlay::CONFIRM_OK
                    } else if keys::is_cancel_chord(&chord) {
                        panels::overlay::CONFIRM_CANCEL
                    } else {
                        return Vec::new();
                    };
                    return panels::overlay::handle(self, id, ui::Value::Click);
                }
                if self.dialog == Some(ui::Panel::ImportChoice) {
                    // A modal: Enter takes the default (into this board), Escape cancels, nothing reaches the board.
                    return if chord == keys::parse("enter").expect("enter chord") {
                        pur_page::handle(self, "import-choice:current", ui::Value::Click)
                    } else if keys::is_cancel_chord(&chord) {
                        pur_page::handle(self, "import-choice:cancel", ui::Value::Click)
                    } else {
                        Vec::new()
                    };
                }
                if let Some(effects) = panels::shortcuts::capture_key(self, &chord) {
                    return effects;
                }
                if state.editing_text
                    && (keys::is_cancel_chord(&chord) || keys::is_submit_chord(&chord))
                {
                    return vec![Effect::EndEdit];
                }
                if self.gesture_active() {
                    return if keys::is_cancel_chord(&chord) {
                        self.cancel_gesture()
                    } else {
                        Vec::new()
                    };
                }
                // Escape leaves an entered group only when nothing above the canvas (menu, dialog,
                // slideshow, overlay, crop mode, colour pick) is waiting for it.
                if keys::is_cancel_chord(&chord) && self.gesture.entered_group().is_some()
                    && self.dialog.is_none() && self.popover.is_none() && self.modes.slideshow.is_none()
                    && !self.modes.overlay && !self.crop_mode && !self.adjust_pick
                {
                    self.gesture.leave_group();
                    return vec![Effect::View];
                }
                if self.adjust_pick && keys::is_cancel_chord(&chord) {
                    return self.run_action(Action::ClearSelection);
                }
                if let Some(effects) = modes::key(self, &chord, state.editing_text) {
                    return effects;
                }
                // Left closes the deepest open menu column.
                if chord == keys::parse("left").expect("left chord") && panels::context::pop_submenu(self) {
                    return vec![Effect::View];
                }
                keys::resolve_for_with(&chord, state, self.platform, self.settings.shortcuts())
                    .filter(|&action| self.caps.allows(action))
                    .map_or_else(Vec::new, |action| self.run_action(action))
            }
            Event::TextKey(chord) => {
                self.end_crop_scale_group();
                if self.editing_tag() {
                    if keys::is_cancel_chord(&chord) {
                        let mut effects = self.settle_tag_edit(false);
                        effects.push(Effect::EndEdit);
                        return effects;
                    }
                    if chord.key == "enter" {
                        return vec![Effect::EndEdit];
                    }
                }
                if keys::is_cancel_chord(&chord) || keys::is_submit_chord(&chord) {
                    vec![Effect::EndEdit]
                } else {
                    let effects = self.style_key(&chord);
                    if !effects.is_empty() {
                        effects
                    } else if self.caps.core_text_nav {
                        self.text_nav_key(&chord)
                    } else {
                        Vec::new()
                    }
                }
            }
            Event::Run(action) => {
                if action::enabled_for(action, state, self.caps) {
                    self.run_action(action)
                } else {
                    Vec::new()
                }
            }
            Event::Set(key, value) => {
                // Validate through the schema first so an invalid value never reaches the file and
                // keeps its existing `Invalid` error text. Then persist the explicitly requested key:
                // a retry after a failed write must write that value again, not diff the already
                // updated memory against itself (which would restore the old value on disk).
                if let Err(error) = self.settings.set(&key, value.clone()) {
                    return vec![Effect::Error(format!("{error:?}"))];
                }
                match settings::save_key(&*self.store, &mut self.settings, &key, value) {
                    Ok(()) => {
                        let mut effects = self.on_setting_applied(&key);
                        effects.push(Effect::SettingsChanged);
                        effects
                    }
                    Err(error) => vec![Effect::Error(error.to_string())],
                }
            }
            Event::Open(mut board) => {
                let mut effects = self.cancel_gesture();
                self.linked.reset();
                self.focus.clear();
                self.adjust_histogram_cache.take();
                effects.extend(arrange::cancel_pending(self));
                effects.extend(media::reset(self));
                let changed = board.items().into_iter().map(|item| item.id.clone()).collect();
                let doc_id = board.id().unwrap_or_else(|_| "board".into());
                if !EMBED {
                    board.set_commit_hook(op_sign::make_pre_commit_hook(
                        op_sign::Scope::Board,
                        doc_id.clone(),
                        None,
                    ));
                }
                self.modes.slideshow = None;
                self.gesture.leave_group();
                self.board = Some(board);
                self.comments = comments_doc::CommentsDoc::new_with_device(&doc_id, &mut self.device, 0).ok();
                self.comments_dirty = false;
                self.comments_load_failed = false;
                self.apply_undo_limit();
                self.gesture.sync_settings(&self.settings);
                self.crop_mode = false;
                self.crop_scale_group = None;
                self.editing_text = false;
                self.editing_text_id = None;
                self.tag_edit = None;
                self.edit_field = text::InlineField::Text;
                self.field_next = None;
                self.text_draft_id = None;
                self.board_text_fill = None;
                self.library.pending_text_fill = None;
                self.editing_table = None;
                self.text_range = None;
                self.cancel_text_pointer();
                self.selection.clear();
                panels::layers::clear_hierarchy_selection(self);
                self.close_properties_if_unselected();
                self.layers_collapsed.clear();
                self.tool = Tool::Select;
                self.draw_session = false;
                self.camera = Camera::default().set_flip_x(self.view_flipped(), self.viewport_center()[0]);
                self.media.playback.clear();
                self.media.active = None;
                self.media.replace_targets.clear();
                self.paste_at = None;
                self.sync.local_cursor = None;
                self.sync.local_drag_rect = None;
                self.sync.following = None;
                self.sync.relay_draft = None;
                self.sync.relay_error.clear();
                self.eyedropper_at = None;
                self.color_probe = None;
                self.color_probe_at = None;
                self.color_probe_commit_pending = false;
                effects.extend(media::start_autoplay(self, None));
                effects.push(Effect::Items { changed, deleted: Vec::new() });
                effects.push(Effect::Selection);
                effects.push(Effect::View);
                effects
            }
            Event::Viewport(area) => {
                let old = self.viewport;
                self.viewport = area;
                if self.modes.slideshow.is_some() { return modes::fit_slide(self); }
                let mut effects = modes::scale_scene_on_resize(self, old);
                effects.extend(self.keep_caret_visible());
                effects
            }
            Event::PointerDown(pointer) => self.handle_pointer(pointer, PointerPhase::Down, state.editing_text),
            Event::PointerMove(pointer) => self.handle_pointer(pointer, PointerPhase::Move, state.editing_text),
            Event::PointerUp(pointer) => self.handle_pointer(pointer, PointerPhase::Up, state.editing_text),
            Event::PointerHold(pointer) => self.handle_pointer(pointer, PointerPhase::Hold, state.editing_text),
            Event::PointerCancel => self.cancel_gesture(),
            Event::Wheel(wheel) => {
                let wheel = match self.settings.get("trackpadGestures") {
                    Some(settings::Value::Text(mode)) => gesture::with_trackpad_setting(wheel, mode),
                    _ => wheel,
                };
                self.gesture.clear_group_click();
                if self.waiting_for_access() { return Vec::new(); }
                let sliding = self.modes.slideshow.is_some();
                if sliding && !modes::camera_locked(self) { modes::pause_on_manual_nav(self); }
                if wheel.alt && !sliding {
                    if let Some(target) = self.crop_scale_target(wheel.at, true) {
                        let unit = if wheel.lines { 16.0 } else { 1.0 };
                        let delta = (wheel.dy * unit).clamp(-200.0, 200.0) * if self.nav().invert { -1.0 } else { 1.0 };
                        let factor = (-delta * if wheel.ctrl { 0.01 } else { 0.0025 }).exp();
                        return self.apply_crop_scale(target, wheel.at, factor);
                    }
                }
                self.end_crop_scale_group();
                if modes::camera_locked(self) { return Vec::new(); }
                let setting = match self.settings.get("wheel") {
                    Some(settings::Value::Text(mode)) => mode.as_str(),
                    _ => "zoom",
                };
                let next = gesture::wheel_nav(&wheel, self.camera, setting, self.nav().invert);
                if next != self.camera {
                    sync::stop_following(self);
                    self.camera = next;
                    let mut effects = vec![Effect::View];
                    if let Some(presence) = sync::presence_effect(self) {
                        effects.push(presence);
                    }
                    effects
                } else {
                    Vec::new()
                }
            }
            Event::Pinch { at, delta, alt } => {
                self.gesture.clear_group_click();
                if self.waiting_for_access() || !delta.is_finite() {
                    return Vec::new();
                }
                let scale = 1.0 + delta;
                if !scale.is_finite() || scale <= 0.0 {
                    return Vec::new();
                }
                let sliding = self.modes.slideshow.is_some();
                if sliding && !modes::camera_locked(self) { modes::pause_on_manual_nav(self); }
                if sliding {
                    let next = self.camera.zoom_at(at, self.camera.zoom * scale);
                    if next == self.camera || modes::camera_locked(self) { return Vec::new(); }
                    self.camera = next;
                    return vec![Effect::View];
                }
                if let Some(target) = self.crop_scale_target(at, alt) {
                    return self.apply_crop_scale(target, at, scale);
                }
                self.end_crop_scale_group();
                if modes::camera_locked(self) {
                    return Vec::new();
                }
                let next = self.camera.zoom_at(at, self.camera.zoom * scale);
                if next != self.camera {
                    self.camera = next;
                    vec![Effect::View]
                } else {
                    Vec::new()
                }
            }
            Event::Edit(ids, change) => {
                self.end_crop_scale_group();
                if ids.is_empty() {
                    let Some(slot) = self.active_tool_slot() else { return Vec::new() };
                    if slot == "text"
                        && let Edit::BoxFill(color)
                        | Edit::Color(edit::ColorTarget::BoxFill | edit::ColorTarget::ShapeFill, color) = &change
                    {
                        let mut effects = vec![Effect::View];
                        if let Err(error) = self.set_board_text_fill(color, true) {
                            effects.push(Effect::Error(error));
                        }
                        return effects;
                    }
                    let entry = self
                        .tool_defaults
                        .entry(slot.into())
                        .or_insert_with(|| tool::ToolStyleDefaults::for_slot(slot));
                    if !entry.apply_edit(&change) {
                        return Vec::new();
                    }
                    return match self.persist_tool_defaults() {
                        Ok(()) => vec![Effect::SettingsChanged, Effect::View],
                        Err(error) => vec![Effect::Error(error)],
                    };
                }
                let Some(board) = &self.board else { return Vec::new() };
                if let Some(range) = self.text_range.clone().filter(|r| !r.is_empty()) {
                    let items: Vec<_> = ids
                        .iter()
                        .filter_map(|id| board.get(id))
                        .filter(|n| !n.locked && edit::is_compatible(n, &change))
                        .map(|n| {
                            let mut next = n.clone();
                            edit::apply_range(&mut next, range.clone(), &change);
                            next
                        })
                        .collect();
                    if items.is_empty() {
                        return Vec::new();
                    }
                    let edited_items = items.clone();
                    let mut effects = self.commit_board(Command::Put { items });
                    if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
                        effects.extend(self.record_item_defaults(&edited_items, &change));
                    }
                    return effects;
                }
                let compatible_ids: Vec<String> = ids
                    .iter()
                    .filter(|id| {
                        board
                            .get(id)
                            .is_some_and(|n| !n.locked && edit::is_compatible(n, &change))
                    })
                    .cloned()
                    .collect();
                if compatible_ids.is_empty() {
                    return Vec::new();
                }
                let Some(mut command) = ops::edit(board, &compatible_ids, &change) else { return Vec::new() };
                let edited_items = match &command {
                    Command::Put { items } => items.clone(),
                    _ => Vec::new(),
                };
                if let Command::Put { items } = &mut command {
                    follow_connectors_at(board, items, self.camera.zoom);
                }
                let mut effects = self.commit_board(command);
                if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
                    effects.extend(self.record_item_defaults(&edited_items, &change));
                }
                effects
            }
            Event::TextSelection(range) => {
                self.text_range = Some(range);
                let mut effects = self.keep_caret_visible();
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Event::Text(id, next) => {
                self.end_crop_scale_group();
                let mut effects = if self.editing_text_id.as_deref() == Some(id.as_str()) && self.editing_tag() {
                    self.preview_tag_edit(&id, next)
                } else {
                    self.commit_text(id, next)
                };
                for fx in self.keep_caret_visible() {
                    if !effects.contains(&fx) {
                        effects.push(fx);
                    }
                }
                effects
            }
            Event::TextStart => {
                self.end_crop_scale_group();
                let selected = (self.selection.len() == 1).then(|| self.selection[0].clone());
                let mut effects = Vec::new();
                if self.text_draft_id.is_some() && self.text_draft_id != selected {
                    effects.extend(self.finish_text_edit());
                }
                self.editing_text = true;
                self.editing_text_id = selected;
                self.edit_field = self.editing_text_id.as_deref().map_or(text::InlineField::Text, |id| self.field_for(id));
                self.field_next = None;
                if self.text_draft_id.is_none()
                    && !self.editing_tag()
                    && let Some(board) = &mut self.board
                    && let Err(error) = board.begin_group()
                {
                    effects.push(Effect::Error(error.to_string()));
                }
                effects
            }
            Event::TextEnd => self.finish_text_edit(),
            Event::Ui(panel, id, value) => {
                self.end_crop_scale_group();
                if self.editing_tag() {
                    let mut effects = self.finish_text_edit();
                    effects.push(Effect::EndEdit);
                    effects.extend(panels::handle(self, panel, &id, value));
                    effects
                } else {
                    panels::handle(self, panel, &id, value)
                }
            }
            Event::UiKey { panel, id, chord, text } => {
                self.end_crop_scale_group();
                if self.screen_color_pick.is_some() && keys::is_cancel_chord(&chord) {
                    return self.cancel_gesture();
                }
                if let Some(effects) = panels::shortcuts::capture_key(self, &chord) {
                    return effects;
                }
                if self.adjust_pick && keys::is_cancel_chord(&chord) {
                    return self.run_action(Action::ClearSelection);
                }
                if panels::selection::is_adjust_histogram_handle(panel, &id, self.popover_id())
                    && let Some(action @ (Action::Undo | Action::Redo)) =
                        keys::resolve_for_with(&chord, state, self.platform, self.settings.shortcuts())
                    && self.caps.allows(action)
                {
                    return self.run_action(action);
                }
                panels::handle_key(self, panel, &id, &chord, text)
            }
            Event::Tick => {
                if let Some((_, touched)) = &mut self.crop_scale_group {
                    if *touched {
                        *touched = false;
                    } else {
                        self.end_crop_scale_group();
                    }
                }
                if EMBED {
                    let mut effects = modes::tick(self);
                    effects.extend(notice::banner_tick(self));
                    effects.extend(arrange::request_minimap_colors(self));
                    return effects;
                }
                let mut effects = library::tick(self);
                effects.extend(versions::tick(self));
                effects.extend(trash::tick(self));
                effects.extend(sync::tick(self));
                effects.extend(devsync::tick(self));
                effects.extend(modes::tick(self));
                effects.extend(panels::about::tick(self));
                effects.extend(notice::banner_tick(self));
                effects.extend(arrange::request_minimap_colors(self));
                effects
            }
            Event::OpenBoard(id) => library::open(self, &id),
            Event::OpenLink(link) => sync::open_link(self, &link),
            Event::ExecuteOpen(source) => self.execute_open_inner(source),
            Event::Paste(text) => { self.end_crop_scale_group(); ops::paste(self, &text) }
            Event::Drop(payload) => { self.end_crop_scale_group(); drop::handle(self, payload) }
            Event::DropPrepared(payload) => { self.end_crop_scale_group(); drop::handle_prepared(self, payload) }
            Event::DropResolved(drop) => { self.end_crop_scale_group(); drop::handle_resolved(self, drop) }
            Event::File { purpose, name, bytes } => {
                self.end_crop_scale_group();
                if purpose == "drop" && pur_page::can_import_here(self) && pur_page::is_board_file(&name) {
                    // A board file dropped on an open board asks: into this board, or new board.
                    self.media.dragging_files = false;
                    self.media.drag_preview = None;
                    let mut effects = pur_page::request(self, vec![(name, bytes)]);
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                    return effects;
                }
                let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
                let intent_disposition = match purpose.as_str() {
                    "import" => Some(OpenDisposition::Default),
                    "import-current" => Some(OpenDisposition::CurrentTab),
                    "import-new-tab" => Some(OpenDisposition::NewTab),
                    "drop" if matches!(ext.as_str(), "pur" | "mir") => Some(OpenDisposition::Default),
                    _ => None,
                };
                if self.caps.tabs && self.caps.library && let Some(disposition) = intent_disposition {
                    let was_dragging = purpose == "drop"
                        && (self.media.dragging_files || self.media.drag_preview.is_some());
                    if purpose == "drop" {
                        self.media.dragging_files = false;
                        self.media.drag_preview = None;
                    }
                    let mut effects = vec![Effect::OpenIntent(OpenIntent {
                        source: OpenSource::BoardFile { name, bytes },
                        disposition,
                    })];
                    if was_dragging {
                        effects.push(Effect::View);
                    }
                    effects
                } else {
                    let actual_purpose = match purpose.as_str() {
                        "import-current" | "import-new-tab" => "import",
                        other => other,
                    };
                    library::file(self, actual_purpose, &name, bytes)
                }
            }
            Event::FilePrepared { purpose, name, hash } => {
                self.end_crop_scale_group();
                if purpose == "replace" {
                    media::replace_with_prepared(self, &name, &hash)
                } else {
                    media::finish_fetch_prepared(self, &purpose, &name, &hash)
                }
            }
            Event::FileFailed { purpose, message } if purpose == export::OUTPUT_FAILED => export::output_failed(&message),
            Event::FileFailed { purpose, message } => media::fail_fetch(self, &purpose, &message),
            Event::Net(incoming) => sync::on_net(self, incoming),
            Event::Account(hub::In::Cmd(hub::Cmd::Approve(id))) if hub::leads(self) => {
                panels::devices::answer_request(self, id, true)
            }
            Event::Account(hub::In::Cmd(hub::Cmd::Refuse(id))) if hub::leads(self) => {
                panels::devices::answer_request(self, id, false)
            }
            Event::Account(incoming) => hub::on_in(self, incoming),
            Event::Auth(incoming) => {
                // Presence and cursors announce the name comments are stored with. A sign-in that
                // lands after a session started (the keychain answers late) changes that name, so
                // re-announce it instead of leaving the guest nickname the session began with.
                let before = identity::author_name(self);
                let mut effects = auth::on_auth(self, incoming);
                if identity::author_name(self) != before {
                    effects.extend(sync::update_user(self));
                }
                effects
            }
            Event::Pixel(rgba) => self.apply_pixel(rgba),
            Event::ScreenColor { request, rgba } => {
                if self.screen_color_in_flight == Some(request) {
                    self.screen_color_in_flight = None;
                }
                self.finish_screen_color_pick(request, rgba)
            }
            Event::ScreenColorUnavailable { request } => {
                if self.screen_color_in_flight == Some(request) {
                    self.screen_color_in_flight = None;
                }
                if let Some(pick) = self.screen_color_pick.as_mut().filter(|pick| pick.request == request) {
                    self.screen_picker_available = false;
                    if self.board.is_none() {
                        self.screen_color_pick = None;
                        return vec![Effect::View];
                    }
                    pick.fallback = true;
                    if pick.target.as_ref().is_some_and(|(panel, _)| self.dialog == Some(*panel)) {
                        self.dialog = None;
                    }
                    self.tool = Tool::Eyedropper;
                    vec![Effect::View]
                } else {
                    Vec::new()
                }
            }
            Event::MediaProgress { id, playing, time, duration } => {
                media::sync_progress(self, &id, playing, time, duration)
            }
            Event::DragFiles(active) => self.set_dragging_files(active, None),
            Event::UpdateStatus(status) => self.apply_update_status(status),
            Event::Notices(list) => {
                self.media.notices = list;
                // The list replaced whatever was shown; the banner choice may move to another notice.
                let _ = notice::banner_tick(self);
                vec![Effect::View]
            }
            Event::ShowUpdate(status) => {
                let effects = self.apply_update_status(status);
                if self.caps.help_dialogs {
                    self.media.about_update_first = true;
                    self.dialog = Some(ui::Panel::About);
                    self.popover = None;
                }
                effects
            }
            Event::ImportStep {
                job_id,
                phase,
                media_done,
                media_total,
                notes,
                dropped_images,
                warnings,
            } => panels::import_progress::on_step(
                self,
                job_id,
                phase,
                media_done,
                media_total,
                notes,
                dropped_images,
                warnings,
            ),
            Event::ImportFinish { job_id, result } => {
                panels::import_progress::on_finish(self, job_id, result)
            }
            Event::StartupRetried(result) => self.on_startup_retried(result),
            Event::CapturedRegion(result) => match result {
                Ok(Some(bytes)) => library::file(self, "capture", "Screen capture.png", bytes),
                Ok(None) => Vec::new(),
                Err(message) => vec![Effect::Error(message), Effect::View],
            },
            Event::Folder { purpose, path } => library::on_folder_picked(self, &purpose, path),
            Event::LinkedImported(done) => linked_images::on_event_imported(self, done),
            Event::LinkedChecked(done) => linked_images::on_event_checked(self, done),
            Event::SmallMade { board, made } => small::on_made(self, &board, made),
            Event::LinkedFolderScanned(done) => linked_images::on_event_scanned(self, done),
            Event::LinkedOriginals(done) => linked_images::on_event_originals(self, done),
            Event::LibraryFolderSwitched { path, result } => library::on_folder_switched(self, path, result),
            Event::DominantColors { job_id, colors } => arrange::on_dominant_colors(self, job_id, colors),
            Event::AvatarCached { url, path } => {
                if let Some(p) = path {
                    self.avatars.insert(url, p);
                }
                vec![Effect::View]
            }
            Event::AppWindows(windows) => {
                if windows.is_empty() {
                    vec![
                        Effect::Notice(i18n::tr("Always on top of… is not available on this system.").into_owned()),
                        Effect::View,
                    ]
                } else {
                    panels::palette::open(self, panels::palette::Mode::AppWindows(windows))
                }
            }
            Event::HeldKeyUp(ch) => self.handle_held_key_up(ch),
            Event::SpaceMouse { dx, dy, dz, rx, ry, rz } => gesture::on_space_mouse(self, [dx, dy, dz], [rx, ry, rz]),
            Event::ScreenPixel(rgba) => gesture::on_screen_pixel(self, rgba),
            Event::FramePng { id, bytes, drag_out } => media::on_frame_png(self, id, bytes, drag_out),
            Event::GlobalShortcut(action) => modes::on_global_shortcut(self, action, state),
            Event::LogContent(text) => panels::log_viewer::on_log_content(self, text),
            Event::CloseRequested => panels::unsaved_prompt::on_close_requested(self),
            Event::ExternalPurSaved { mark, error } => panels::unsaved_prompt::on_saved(self, mark, error),
        }
    }

    fn on_startup_retried(&mut self, result: Result<(), String>) -> Vec<Effect> {
        match result {
            Ok(()) => {
                self.media.startup_error = None;
                library::invalidate_cache(self);
                if let Some(text) = self
                    .store
                    .read("settings.json")
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                {
                    let mut reloaded = settings::Settings::from_json(&text);
                    reloaded.ui_section = self.settings.ui_section.clone();
                    reloaded.shortcuts_filter = self.settings.shortcuts_filter.clone();
                    reloaded.update_status = self.settings.update_status.clone();
                    let reloaded_modes = modes::State::from_settings(&reloaded);
                    self.modes.opacity = reloaded_modes.opacity;
                    self.modes.click_through = reloaded_modes.click_through;
                    self.modes.overlay_on_top = reloaded_modes.overlay_on_top;
                    self.settings = reloaded;
                    self.gesture.sync_settings(&self.settings);
                    self.apply_undo_limit();
                    self.sync_language();
                }
                let mut effects = vec![Effect::SettingsChanged, Effect::View];
                if let Some(id) = self.board_id.clone() {
                    if self.board.is_none() && self.store.exists(&format!("boards/{id}/doc.loro")) {
                        effects.extend(library::open(self, &id));
                    } else if self.board.is_some() {
                        if let Some(bytes) = self.store.read(&format!("boards/{id}/assets.json"))
                            && let Ok(assets) = serde_json::from_slice(&bytes)
                        {
                            self.library.assets = assets;
                        }
                        if self.library.save_failed && self.library.dirty {
                            effects.extend(library::save(self));
                        }
                    }
                }
                panels::toasts::push_notice(
                    self,
                    i18n::tr("Local storage reopened"),
                    i18n::tr("Your boards and settings are ready."),
                );
                effects
            }
            Err(detail) => {
                self.media.startup_error = Some((
                    i18n::tr("Could not open local workspace storage").into_owned(),
                    detail.clone(),
                ));
                panels::toasts::push_error(self, i18n::tr("Could not reopen local storage"), detail);
                vec![Effect::View]
            }
        }
    }

    /// Read view-mode flags for canvas filtering, full-screen slideshow and HUD placement.
    pub fn modes(&self) -> &modes::State { &self.modes }

    /// Describe a panel for the shell to draw, or `None` when it is not shown.
    pub fn panel(&self, panel: ui::Panel) -> Option<ui::Node> {
        if panel != ui::Panel::TopBar || !self.view_only {
            return panels::build(self, panel);
        }
        if let Some(node) = self.topbar_cache.borrow().as_ref() {
            return node.clone();
        }
        let node = panels::build(self, panel);
        *self.topbar_cache.borrow_mut() = Some(node.clone());
        node
    }

    fn viewport_center(&self) -> [f64; 2] {
        [self.viewport[0] + self.viewport[2] / 2., self.viewport[1] + self.viewport[3] / 2.]
    }

    /// Ask the shell for clipboard contents, targeting `at` (world coords) or view centre when `None`.
    pub(crate) fn request_paste(&mut self, at: Option<[f64; 2]>) -> Vec<Effect> {
        if self.board.is_none()
            || !self.caps.allows(Action::Paste)
            || sync::read_only(self)
            || self.waiting_for_access()
            || self.modes.slideshow.is_some()
            || self.dialog.is_some_and(|d| !SIDE_PANELS.contains(&d))
        {
            return Vec::new();
        }
        self.paste_at = at;
        vec![Effect::ReadClipboard]
    }

    /// Ask the shell to capture an interactive screen region when an editable board is open.
    pub(crate) fn request_capture_region(&mut self) -> Vec<Effect> {
        if self.board.is_none()
            || !self.caps.allows(Action::CaptureRegion)
            || sync::read_only(self)
            || self.waiting_for_access()
            || self.modes.slideshow.is_some()
            || self.dialog.is_some_and(|d| !SIDE_PANELS.contains(&d))
        {
            return Vec::new();
        }
        let closed = self.popover.take().is_some();
        if closed {
            vec![Effect::CaptureRegion, Effect::View]
        } else {
            vec![Effect::CaptureRegion]
        }
    }

    /// Whether a drag with `button` and the held modifiers moves the window under the active nav preset
    /// (PureRef right-drag); the shell starts the window move once the drag passes its click threshold.
    pub fn drag_moves_window(&self, button: gesture::Button, shift: bool, alt: bool, ctrl: bool, cmd: bool) -> bool {
        self.nav().preset.act(button, nav::mods(shift, alt, ctrl, cmd)) == Some(nav::Act::MoveWindow)
    }

    /// Navigation preset and zoom direction from the settings.
    pub(crate) fn nav(&self) -> nav::Nav {
        let id = match self.settings.get("navPreset") { Some(settings::Value::Text(t)) => t.as_str(), _ => nav::DEFAULT_PRESET };
        let invert = matches!(self.settings.get("invertZoom"), Some(settings::Value::Bool(true)));
        nav::Nav { preset: nav::preset(id), invert }
    }

    fn cancel_gesture(&mut self) -> Vec<Effect> {
        let was_working = self.working;
        let had_hud = self.hud_view().is_some();
        let canceled_screen_pick = self.screen_color_pick.is_some();
        if let Some(pick) = self.screen_color_pick.take() {
            self.pixel_sample_generation = self.pixel_sample_generation.wrapping_add(1);
            if pick.target.is_some() && pick.fallback {
                self.tool = pick.previous_tool;
                self.dialog = pick.previous_dialog;
            } else if pick.target.is_none() && self.tool == Tool::Eyedropper {
                self.tool = Tool::Select;
            }
        }
        let canceled_pick = std::mem::take(&mut self.adjust_pick);
        if canceled_pick {
            self.eyedropper_at = None;
            self.eyedropper_mode = 0;
            if self.tool == Tool::Eyedropper {
                self.tool = Tool::Select;
            }
        }
        if self.eyedropper_mode == 3 {
            self.eyedropper_mode = 0;
            self.eyedropper_at = None;
        }
        self.color_probe = None;
        self.color_probe_at = None;
        self.color_probe_commit_pending = false;
        self.working = false;
        self.align_guides.clear();
        self.drag_snap_disabled = false;
        self.sync.local_drag_rect = None;
        self.cancel_text_pointer();
        let outcomes = self.gesture.cancel();
        let mut effects = self.apply_outcomes(outcomes, [false; 2], false, false, false, None);
        effects.extend(self.set_erase_hover(None));
        if (was_working || canceled_pick || canceled_screen_pick || had_hud) && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        effects
    }

    fn handle_held_key_up(&mut self, ch: char) -> Vec<Effect> {
        if !self.gesture.active() {
            return Vec::new();
        }
        let hud_before = self.hud_view();
        let cam = self.shown_camera();
        let pen_color = self.pen_color();
        let pen_width = self.pen_width();
        let outcomes = {
            let Some(board) = &self.board else { return Vec::new() };
            let board_items = board.items();
            let shown: Vec<_> = board_items
                .iter()
                .copied()
                .filter(|node| node.id != gesture::PREVIEW_CREATE_ID && self.modes.shows(node))
                .map(|node| resolve_item_for_view(board, node, cam.zoom))
                .collect();
            let items: Vec<&ref_editor::Node> = shown.iter().map(|n| n.as_ref()).collect();
            let ctx = Ctx {
                group_fills: &[],
                items: &items,
                unshown_group_members: &[],
                erase_pinned: Default::default(),
                groups: board.groups(),
                selection: &self.selection,
                camera: cam,
                tool: self.tool,
                shape_tool: self.shape_tool,
                draw_mode: self.draw_mode,
                draw_session: self.draw_session,
                select_mode: self.select_mode,
                crop_shape: self.crop_shape,
                tool_defaults: &self.tool_defaults,
                board_text_fill: self.board_text_fill.as_deref(),
                canvas_first: self.caps.canvas_first,
                canvas_locked: modes::camera_locked(self),
                crop_mode: self.crop_mode,
                editing_text: self.editing_text,
                pen_color: &pen_color,
                pen_width,
                nav: self.nav(),
                read_only: !self.caps.edit || sync::read_only(self),
                drag_copy: self.caps.tabs && self.caps.allows(Action::Copy),
                coarse: self.coarse_pointer,
                mouse: &crate::nav::MouseBindings::default(),
                platform: self.platform,
                handle_scale: self.gizmo_hit_scale(),
            };
            self.gesture.finish_held_key(ch, &ctx)
        };
        let was_working = self.working;
        if !self.gesture.active() {
            self.working = false;
            self.sync.local_drag_rect = None;
            self.align_guides.clear();
            self.drag_snap_disabled = false;
        }
        let mut effects = self.apply_outcomes(outcomes, [false; 2], false, false, false, None);
        let hud_changed = hud_before != self.hud_view();
        // The gesture was active on entry: ending it (even a stationary press) changes the cursor.
        let ended = !self.gesture.active();
        if (was_working != self.working || hud_changed || ended) && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        effects
    }

    fn end_crop_scale_group(&mut self) {
        if self.crop_scale_group.take().is_some()
            && let Some(board) = &mut self.board
        {
            board.end_group();
        }
    }

    fn crop_scale_target(&self, screen: [f64; 2], alt: bool) -> Option<ref_editor::Node> {
        if sync::read_only(self) || self.editing_text {
            return None;
        }
        let board = self.board.as_ref()?;
        let cam = self.shown_camera();
        if self.crop_mode {
            let [id] = self.selection.as_slice() else { return None };
            let item = board.get(id)?;
            // Plain pinch over the image scales it; elsewhere it still zooms the canvas.
            let over = alt || select::hit_at(&[item], cam.to_world(screen), cam.zoom).is_some();
            return (over && !item.locked && transform::crop_capable(item) && self.modes.shows(item))
                .then(|| item.clone());
        }
        if !alt {
            return None;
        }
        let world = cam.to_world(screen);
        let items: Vec<_> = board
            .items()
            .into_iter()
            .filter(|node| node.id != gesture::PREVIEW_CREATE_ID && self.modes.shows(node))
            .collect();
        let idx = select::hit_at(&items, world, cam.zoom)?;
        let item = items[idx];
        (!item.locked && transform::crop_capable(item) && item.crop.is_some()).then(|| item.clone())
    }

    fn apply_crop_scale(&mut self, item: ref_editor::Node, at: [f64; 2], scale: f64) -> Vec<Effect> {
        if !scale.is_finite() || scale <= 0.0 {
            return Vec::new();
        }
        let world = self.shown_camera().to_world(at);
        let next = transform::crop_scale(&item, world, scale, self.crop_mode);
        if next == item {
            return Vec::new();
        }
        let same_group = self.crop_scale_group.as_ref().is_some_and(|(id, _)| id == &item.id);
        if !same_group {
            self.end_crop_scale_group();
            if let Some(board) = &mut self.board
                && let Err(error) = board.begin_group()
            {
                return vec![Effect::Error(error.to_string())];
            }
            self.crop_scale_group = Some((item.id.clone(), true));
        } else if let Some((_, touched)) = &mut self.crop_scale_group {
            *touched = true;
        }
        self.commit_board(Command::Put { items: vec![next] })
    }

    fn handle_pointer(&mut self, pointer: Pointer, phase: PointerPhase, editing_text: bool) -> Vec<Effect> {
        self.last_pointer = Some(pointer.at);
        if !self.draw_session {
            self.draw_scope = DrawScope::default();
        }
        if self.modes.slideshow.is_some() || self.waiting_for_access() { return Vec::new(); }
        if self.swallow_press {
            match phase {
                // A new press: the last one's release never came; stop dropping.
                PointerPhase::Down => self.swallow_press = false,
                PointerPhase::Up => {
                    self.swallow_press = false;
                    return Vec::new();
                }
                PointerPhase::Move | PointerPhase::Hold => return Vec::new(),
            }
        }
        if matches!(phase, PointerPhase::Down)
            && let Some(effects) = self.reedit_drawing(&pointer)
        {
            return effects;
        }
        if matches!(phase, PointerPhase::Down)
            && let Some(effects) = self.record_mouse_press(&pointer)
        {
            return effects;
        }
        // Phone: a press on the board while a menu or sheet is open only closes it (spec 2026-11-22). Desktop menus
        // close and let the press through, as before.
        if self.compact && matches!(phase, PointerPhase::Down) && !self.editing_text && self.popover.is_some() {
            self.popover = None;
            self.swallow_press = true;
            return vec![Effect::View];
        }
        let mut ended_edit = false;
        let mut discard_fx = Vec::new();
        let keep_edit_for_handle = (self.editing_text || self.text_draft_id.is_some())
            && !matches!(phase, PointerPhase::Hold)
            && ((matches!(phase, PointerPhase::Down)
                && pointer.button == gesture::Button::Left
                && self.editing_resize_handle_at(pointer.at).is_some())
                || (matches!(phase, PointerPhase::Move | PointerPhase::Up) && self.gesture.is_resizing_item()));
        if (self.editing_text || self.text_draft_id.is_some()) && !matches!(phase, PointerPhase::Hold) && !keep_edit_for_handle {
            if self.editing_text
                && let Some(effects) = self.text_pointer(&pointer, phase)
            {
                return effects;
            }
            if matches!(phase, PointerPhase::Down) {
                ended_edit = true;
                discard_fx = self.finish_text_edit();
            }
        }
        if matches!(phase, PointerPhase::Down) {
            self.end_crop_scale_group();
        }
        let cam = self.shown_camera();
        let down_world = if matches!(phase, PointerPhase::Down) {
            Some(cam.to_world(pointer.at))
        } else {
            None
        };
        if self.board.is_some() {
            let world = cam.to_world(pointer.at);
            if world[0].is_finite() && world[1].is_finite() {
                self.sync.local_cursor = Some(world);
            }
        }
        self.prune_entered_group();
        let mut closed_menu = false;
        if matches!(phase, PointerPhase::Down)
            && self
                .popover
                .as_deref()
                .is_some_and(|p| p.starts_with("menu:") || p.starts_with("ctx:") || p.starts_with("table:"))
        {
            self.popover = None;
            closed_menu = true;
        }
        // A press routed to the canvas before the cell input has mounted still belongs to that
        // editor. Keep the overlay mounted and move focus directly to the requested cell.
        if let Some(world) = down_world
            && pointer.button == gesture::Button::Left
            && !(pointer.shift || pointer.alt || pointer.cmd || pointer.ctrl || pointer.space || pointer.held.is_some())
            && self.tool == Tool::Select
            && self.caps.tables
            && let Some(id) = self.editing_table.as_deref()
            && self.selection.as_slice() == [id]
            && let Some(item) = self.board.as_ref().and_then(|board| board.get(id))
            && self.modes.shows(item)
            && !item.locked
            && !sync::read_only(self)
            && let Some((r, c)) = table_style::hit_cell(item, world)
        {
            let mut effects = vec![Effect::FocusUi(Some(panels::table::cell_id(id, r, c)))];
            if closed_menu {
                effects.push(Effect::View);
            }
            return effects;
        }
        let closed_table_edit = down_world.is_some() && self.editing_table.take().is_some();
        if matches!(phase, PointerPhase::Move) {
            if let Some(effects) = self.continuous_select(&pointer) {
                return effects;
            }
        }
        let was_hover = self.gesture.connector_hover_target().map(str::to_owned);
        let hud_before = self.hud_view();
        let resizing = matches!(phase, PointerPhase::Move | PointerPhase::Up) && self.gesture.is_resizing_item();
        let rewrap_resize = resizing && self.gesture.is_rewrap_resize(pointer.shift, self.caps.canvas_first, self.editing_text);
        let moving = matches!(phase, PointerPhase::Move | PointerPhase::Up) && self.gesture.is_moving();
        let force_guides = moving && pointer.shift && pointer.space;
        let snap_disabled = match self.platform {
            Platform::Mac => pointer.cmd,
            Platform::Windows | Platform::Linux => pointer.ctrl,
        };
        let pen_color = self.pen_color();
        let pen_width = self.pen_width();
        // The stroke under the eraser while no button is down; any other phase or tool clears it.
        let mut hover_next: Option<String> = None;
        let mut open_file_on_empty = false;
        let mouse_bindings = if matches!(phase, PointerPhase::Down) { panels::shortcuts::mouse_bindings(self) } else { Default::default() };
        let outcomes = {
            let Some(board) = &self.board else {
                let mut effects = discard_fx;
                if ended_edit {
                    effects.push(Effect::EndEdit);
                }
                if closed_menu || ended_edit {
                    effects.push(Effect::View);
                }
                return effects;
            };
            let board_items = board.items();
            let erase_pinned = if self.tool == Tool::Draw && self.draw_mode == DrawMode::Eraser {
                select::locked_connector_bindings(board_items.iter().filter_map(|node| board.committed(&node.id)))
            } else {
                Default::default()
            };
            let shown: Vec<_> = board_items
                .iter()
                .copied()
                .filter(|node| node.id != gesture::PREVIEW_CREATE_ID && self.modes.shows(node))
                .map(|node| resolve_item_for_view(board, node, cam.zoom))
                .collect();
            let mut shown = shown;
            // `bringSelectedToFront` (#143): selected unlocked media hit-test above everything, like they draw.
            if export::setting_bool(self, "bringSelectedToFront", false) {
                let mut lift = shown.iter().map(|node| node.z).fold(0., f64::max);
                for node in &mut shown {
                    if matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video)
                        && !node.locked
                        && self.selection.contains(&node.id)
                    {
                        lift += 1.;
                        node.to_mut().z = lift;
                    }
                }
            }
            let items: Vec<&ref_editor::Node> = shown.iter().map(|n| n.as_ref()).collect();
            let unshown: Vec<_> = if matches!(phase, PointerPhase::Down) && self.selection.len() > 1 {
                self.unshown_selected_group_members(board).into_iter()
                    .map(|item| resolve_item_for_view(board, item, cam.zoom)).collect()
            } else {
                Vec::new()
            };
            let unshown_group_members: Vec<_> = unshown.iter().map(|node| node.as_ref()).collect();
            let group_fills = if self.tool == Tool::Select && matches!(phase, PointerPhase::Down | PointerPhase::Hold) {
                self.group_fills()
            } else {
                Vec::new()
            };
            let ctx = Ctx {
                group_fills: &group_fills,
                items: &items,
                unshown_group_members: &unshown_group_members,
                erase_pinned,
                groups: board.groups(),
                selection: &self.selection,
                camera: cam,
                tool: self.tool,
                shape_tool: self.shape_tool,
                draw_mode: self.draw_mode,
                draw_session: self.draw_session,
                select_mode: self.select_mode,
                crop_shape: self.crop_shape,
                tool_defaults: &self.tool_defaults,
                board_text_fill: self.board_text_fill.as_deref(),
                canvas_first: self.caps.canvas_first,
                canvas_locked: modes::camera_locked(self),
                crop_mode: self.crop_mode,
                editing_text: if ended_edit { false } else { self.editing_text || editing_text },
                pen_color: &pen_color,
                pen_width,
                nav: self.nav(),
                read_only: !self.caps.edit || sync::read_only(self),
                drag_copy: self.caps.tabs && self.caps.allows(Action::Copy),
                coarse: self.coarse_pointer,
                mouse: &mouse_bindings,
                platform: self.platform,
                handle_scale: self.gizmo_hit_scale(),
            };
            if matches!(phase, PointerPhase::Move)
                && ctx.tool == Tool::Draw
                && ctx.draw_mode == DrawMode::Eraser
                && !ctx.read_only
                && !self.gesture.active()
            {
                let at = ctx.camera.to_world(pointer.at);
                hover_next = select::erase_top(ctx.items, at, ctx.camera.zoom, &ctx.erase_pinned, &mut Default::default())
                    .map(|index| ctx.items[index].id.clone());
            }
            match phase {
                PointerPhase::Down if self.gesture.opens_on_empty_double_click(&pointer, &ctx) => {
                    open_file_on_empty = true;
                    Vec::new()
                }
                PointerPhase::Down => self.gesture.down(&pointer, &ctx),
                PointerPhase::Move => self.gesture.moved(&pointer, &ctx),
                PointerPhase::Up => self.gesture.up(&pointer, &ctx),
                PointerPhase::Hold => self.gesture.hold(&pointer, &ctx),
            }
        };
        if open_file_on_empty {
            // `doubleClickEmptyToOpen` (off by default): a double-click on empty canvas opens the file picker.
            return self.run_action(Action::ImportFile);
        }
        let was_working = self.working;
        match phase {
            PointerPhase::Down => {
                self.working = false;
                self.align_guides.clear();
                self.drag_snap_disabled = false;
            }
            PointerPhase::Move => {
                if self.gesture.active() && beyond_camera(&outcomes) {
                    self.working = true;
                }
                self.drag_snap_disabled = snap_disabled;
            }
            PointerPhase::Hold => {
                if self.gesture.active() && beyond_camera(&outcomes) {
                    self.working = true;
                }
            }
            PointerPhase::Up => {
                if !self.gesture.active() {
                    self.working = false;
                    self.sync.local_drag_rect = None;
                    self.align_guides.clear();
                    self.drag_snap_disabled = false;
                }
            }
        }
        let hover_changed = was_hover.as_deref() != self.gesture.connector_hover_target();
        let mut effects = self.apply_outcomes(outcomes, [resizing, rewrap_resize], moving, snap_disabled, force_guides, down_world);
        if let Some(item) = effects.iter().find_map(|effect| {
            let Effect::BeginEdit(id) = effect else { return None };
            self.board.as_ref()?.get(id).filter(|item| matches!(item.kind, Kind::Text | Kind::Note))
        }) {
            // A caret in the middle of the placeholder would mix it with what is typed.
            self.text_range = if holds_placeholder(item) { None } else {
                let shown = text::on_screen(item, cam.zoom);
                let index = text::index_at(&shown, pointer.at, &cam);
                Some(index..index)
            };
        }
        effects.splice(0..0, discard_fx);
        effects.extend(self.set_erase_hover(hover_next));
        if ended_edit {
            effects.insert(0, Effect::EndEdit);
        }
        let hud_changed = hud_before != self.hud_view();
        if (closed_menu || closed_table_edit || ended_edit || was_working != self.working || hover_changed || hud_changed)
            && !effects.contains(&Effect::View)
        {
            effects.push(Effect::View);
        }
        if let Some(presence) = sync::presence_effect(self) {
            effects.push(presence);
        }
        effects
    }

    /// Click-to-record (Mouse controls tab): the next button press, with its modifiers, becomes the binding of
    /// the action being recorded. `None` when nothing is recording.
    pub(crate) fn record_mouse_press(&mut self, pointer: &Pointer) -> Option<Vec<Effect>> {
        let action = self.shortcuts.mouse_recording.take()?;
        let mut mods = nav::mods(pointer.shift, pointer.alt, pointer.ctrl, pointer.cmd);
        let primary_bit = match self.platform {
            Platform::Mac => nav::CMD,
            Platform::Windows | Platform::Linux => nav::CTRL,
        };
        let primary = mods & primary_bit != 0;
        mods &= !primary_bit;
        let spec = nav::MouseBinding { button: nav::MouseButton::from(pointer.button), primary, mods }.spec();
        let mut effects = panels::shortcuts::handle(self, &format!("shortcuts:mouse:{}", action.id()), ui::Value::Text(spec));
        effects.push(Effect::View);
        Some(effects)
    }

    /// A draw session starts: the single selected item becomes the parent of its strokes (`#95`).
    fn begin_draw_scope(&mut self) {
        let parent = match (self.selection.as_slice(), self.board.as_ref()) {
            ([only], Some(board)) if board.get(only).is_some_and(|item| item.kind != Kind::Path && !item.locked) => Some(only.clone()),
            _ => None,
        };
        self.draw_scope = DrawScope { parent, group: None, strokes: Vec::new(), started: true };
    }

    /// Tie a finished draw-session stroke to the session (`#95`): the item selected when the session began is its
    /// parent, and from the second stroke on every stroke of the session shares one group. Returns the group to
    /// create and the first stroke re-saved into it, when this stroke started the group.
    #[allow(clippy::type_complexity)]
    fn scope_stroke(&mut self, stroke: &mut ref_editor::Node) -> Option<(String, ref_editor::Group, Option<ref_editor::Node>)> {
        // Undo, a delete or a peer may have removed what the session remembers: never point at it.
        if let Some(board) = self.board.as_ref() {
            let scope = &mut self.draw_scope;
            scope.parent = scope.parent.take().filter(|id| board.get(id).is_some());
            scope.group = scope.group.take().filter(|gid| board.groups().contains_key(gid));
            scope.strokes.retain(|id| board.get(id).is_some());
        }
        let locked = self.settings().get("groupsLockedByDefault") == Some(&settings::Value::Bool(true));
        if let Some(parent) = self.draw_scope.parent.clone() {
            stroke.parent_id = Some(parent);
        }
        let mut created = None;
        if let Some(gid) = self.draw_scope.group.clone() {
            stroke.group = Some(gid);
        } else if let Some(first_id) = self.draw_scope.strokes.first().cloned() {
            let board = self.board.as_mut()?;
            let mut first = board.get(&first_id)?.clone();
            if first.group.is_none() {
                let gid = board.new_id();
                first.group = Some(gid.clone());
                stroke.group = Some(gid.clone());
                self.draw_scope.group = Some(gid.clone());
                let group = ref_editor::Group { name: i18n::tr("Drawing").into_owned(), locked, ..Default::default() };
                created = Some((gid, group, Some(first)));
            }
        }
        self.draw_scope.strokes.push(stroke.id.clone());
        created
    }

    /// Double-click on a drawn stroke re-enters its draw session: draw tool on, with the stroke's parent and
    /// group. `None` when the press is not such a double-click.
    fn reedit_drawing(&mut self, pointer: &Pointer) -> Option<Vec<Effect>> {
        if pointer.clicks != 2 || pointer.button != gesture::Button::Left || pointer.shift || pointer.alt
            || pointer.cmd || pointer.ctrl || self.tool != Tool::Select || self.crop_mode || self.editing_text
            || sync::read_only(self) || !self.caps.allows(Action::Tool(Tool::Draw))
        {
            return None;
        }
        let cam = self.shown_camera();
        let board = self.board.as_ref()?;
        let shown: Vec<_> = board.items().into_iter().filter(|node| self.modes.shows(node)).collect();
        let hit = select::hit_at(&shown, cam.to_world(pointer.at), cam.zoom)?;
        let stroke = shown[hit];
        if stroke.kind != Kind::Path || stroke.locked {
            return None;
        }
        let scope = DrawScope { parent: stroke.parent_id.clone(), group: stroke.group.clone(), strokes: vec![stroke.id.clone()], started: true };
        let mut effects = self.run_action(Action::Tool(Tool::Draw));
        self.draw_session = true;
        self.draw_scope = scope;
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        Some(effects)
    }

    /// Buttonless continuous select/deselect (`mouseBindings`): hovering with the bound modifiers held adds
    /// or removes the item under the pointer. `None` when no such binding is active.
    /// Leave the entered group once it was deleted (empty-group GC, ungroup, undo) or unlocked.
    fn prune_entered_group(&mut self) {
        let gone = self.gesture.entered_group().is_some_and(|entered| {
            self.board.as_ref().is_none_or(|board| board.groups().get(entered).is_none_or(|g| !g.locked))
        });
        if gone {
            self.gesture.leave_group();
        }
    }

    fn continuous_select(&mut self, pointer: &Pointer) -> Option<Vec<Effect>> {
        let held = nav::mods(pointer.shift, pointer.alt, pointer.ctrl, pointer.cmd);
        if held == 0 || self.tool != Tool::Select || self.gesture.active() || self.crop_mode || self.editing_text {
            return None;
        }
        let action = panels::shortcuts::mouse_bindings(self).continuous(held, self.platform)?;
        let add = match action {
            nav::MouseAction::ContinuousSelect => true,
            nav::MouseAction::ContinuousDeselect => false,
            _ => return None,
        };
        let cam = self.shown_camera();
        let board = self.board.as_ref()?;
        let shown: Vec<_> = board.items().into_iter().filter(|node| self.modes.shows(node)).collect();
        let index = select::hit_at(&shown, cam.to_world(pointer.at), cam.zoom)?;
        // Inside an entered group only its own items take part.
        if let Some(entered) = self.gesture.entered_group()
            && !shown[index].group.as_deref().is_some_and(|g| gesture::group_chain(board.groups(), g).contains(&entered))
        {
            return Some(Vec::new());
        }
        let id = shown[index].id.clone();
        let present = self.selection.contains(&id);
        if add == present {
            return Some(Vec::new());
        }
        if add {
            self.selection.push(id);
        } else {
            self.selection.retain(|s| *s != id);
        }
        panels::layers::clear_hierarchy_selection(self);
        Some(vec![Effect::Selection, Effect::View])
    }

    /// Fade the stroke under the eraser (local only: it never enters the board preview, so peers do not see it).
    fn set_erase_hover(&mut self, next: Option<String>) -> Option<Effect> {
        if self.erase_hover == next {
            return None;
        }
        let changed = self.erase_hover.take().into_iter().chain(next.clone()).collect();
        self.erase_hover = next;
        Some(Effect::Items { changed, deleted: Vec::new() })
    }

    /// `resize` is `[resizing an item, re-wrapping a note or text]`.
    fn apply_outcomes(&mut self, outcomes: Vec<Outcome>, [resizing, rewrap_resize]: [bool; 2], moving: bool, snap_disabled: bool, force_guides: bool, down_world: Option<[f64; 2]>) -> Vec<Effect> {
        let mut effects = Vec::new();
        for outcome in outcomes {
            match outcome {
                Outcome::Camera(next) => {
                    if next != self.camera {
                        sync::stop_following(self);
                        self.camera = next;
                        effects.push(Effect::View);
                    }
                }
                Outcome::Select(ids) => {
                    panels::layers::clear_hierarchy_selection(self);
                    if ids != self.selection {
                        self.crop_mode = false;
                        self.text_range = None;
                        if self.editing_table.as_deref().is_some_and(|tid| ids.as_slice() != [tid]) {
                            self.editing_table = None;
                        }
                        if self.popover.as_deref().is_some_and(|p| p.starts_with("sel:") || p.starts_with("table:")) {
                            self.popover = None;
                        }
                        self.selection = ids;
                        if self.close_properties_if_unselected() {
                            effects.push(Effect::View);
                        }
                        effects.push(Effect::Selection);
                    }
                }
                Outcome::Preview(mut nodes) => {
                    if nodes.is_empty() {
                        self.align_guides.clear();
                    } else if moving {
                        self.align_guides = drag_view::apply_move_snap_with(self, &mut nodes, snap_disabled, force_guides);
                    } else if resizing && !snap_disabled {
                        modes::snap_nodes(self, &mut nodes, true, rewrap_resize);
                    }
                    if resizing {
                        fit_text_nodes(&mut nodes);
                    }
                    let Some(board) = &mut self.board else { continue };
                    let mut changed = board.preview_ids();
                    if nodes.is_empty() {
                        board.clear_preview();
                    } else {
                        for node in &nodes {
                            if !changed.contains(&node.id) {
                                changed.push(node.id.clone());
                            }
                        }
                        let zoom = self.camera.zoom;
                        let mut nodes: Vec<_> = nodes.into_iter().map(|n| text::from_screen(n, zoom)).collect();
                        follow_connectors_at(board, &mut nodes, zoom);
                        for node in &nodes {
                            if !changed.contains(&node.id) {
                                changed.push(node.id.clone());
                            }
                        }
                        // Reserve the ID a new stroke will be committed under; renderers seed
                        // hand-drawn styles from it, so the ink does not change on release.
                        if nodes.iter().any(|n| n.id == gesture::PREVIEW_CREATE_ID) {
                            let reserved = create_preview_seed(board);
                            let reserved = reserved.unwrap_or_else(|| board.new_id());
                            for node in &mut nodes {
                                if node.id == gesture::PREVIEW_CREATE_ID {
                                    node.name.clone_from(&reserved);
                                }
                            }
                        }
                        board.preview(nodes);
                    }
                    if !changed.is_empty() {
                        effects.push(Effect::Items { changed, deleted: Vec::new() });
                    }
                }
                Outcome::Erase(ids) => {
                    self.erase_hover = None;
                    let Some(board) = &mut self.board else { continue };
                    let stale = board.preview_ids();
                    board.clear_preview();
                    match ops::erase(board, &ids) {
                        Some(command) => effects.extend(self.commit_board(command)),
                        None if !stale.is_empty() => effects.push(Effect::Items { changed: stale, deleted: Vec::new() }),
                        None => {}
                    }
                }
                Outcome::LiveInk => {
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                }
                Outcome::Commit(mut nodes) => {
                    self.align_guides.clear();
                    if moving {
                        let _ = drag_view::apply_move_snap_with(self, &mut nodes, snap_disabled, force_guides);
                    } else if resizing && !snap_disabled {
                        modes::snap_nodes(self, &mut nodes, true, rewrap_resize);
                    }
                    if resizing {
                        fit_text_nodes(&mut nodes);
                    }
                    let zoom = self.camera.zoom;
                    let mut nodes: Vec<_> = nodes.into_iter().map(|n| text::from_screen(n, zoom)).collect();
                    if moving {
                        group_fill::leave_groups(self, &mut nodes);
                        group_fill::drop_into_groups(self, &mut nodes);
                    }
                    // A new freehand stroke drawn on an image follows that image.
                    let attach_new = self.tool == Tool::Draw
                        && self.attach_to_image()
                        && nodes.len() == 1
                        && nodes[0].id.is_empty()
                        && nodes[0].kind == Kind::Path;
                    if let Some(board) = &mut self.board {
                        let mut next_z = board.committed_max_z();
                        let mut reserved = create_preview_seed(board);
                        for node in &mut nodes {
                            if node.id.is_empty() {
                                node.id = reserved.take().unwrap_or_else(|| board.new_id());
                                next_z += 1.;
                                node.z = next_z;
                            }
                        }
                        follow_connectors_at(board, &mut nodes, zoom);
                        if attach_new && let Some(stroke) = nodes.pop() {
                            nodes = attach::attach(&board.items(), stroke);
                        }
                    }
                    let mut items = nodes;
                    let mut group_put = None;
                    if self.draw_session && self.tool == Tool::Draw && items.len() == 1 && items[0].kind == Kind::Path
                        && items[0].parent_id.is_none() && items[0].group.is_none() {
                        group_put = self.scope_stroke(&mut items[0]);
                    }
                    // The session's new group, the first stroke moved into it and this stroke are one undo step.
                    let command = match group_put {
                        Some((gid, group, first)) => {
                            let items = first.into_iter().chain(items).collect();
                            Command::PutBundle { groups: BTreeMap::from([(gid, group)]), items }
                        }
                        None => Command::Put { items },
                    };
                    effects.extend(self.commit_board(command));
                }
                Outcome::Marquee(rect) => {
                    self.sync.local_drag_rect = rect;
                    effects.push(Effect::Marquee(rect));
                }
                Outcome::ShapedMarquee(outline) => {
                    if outline != self.shaped_marquee {
                        self.shaped_marquee = outline;
                        effects.push(Effect::View);
                    }
                }
                Outcome::CropOutline(outline) => {
                    if outline != self.crop_outline {
                        self.crop_outline = outline;
                        effects.push(Effect::View);
                    }
                }
                Outcome::BeginEdit(id) => {
                    let is_table = self
                        .board
                        .as_ref()
                        .and_then(|b| b.get(&id))
                        .is_some_and(|item| item.kind == ref_editor::Kind::Table);
                    if is_table {
                        if self.caps.tables
                            && !sync::read_only(self)
                            && let Some(item) = self.board.as_ref().and_then(|b| b.get(&id))
                            && !item.locked
                        {
                            let (r, c) = down_world
                                .and_then(|w| table_style::hit_cell(item, w))
                                .unwrap_or((0, 0));
                            if self.selection.as_slice() != [id.as_str()] {
                                self.selection = vec![id.clone()];
                                effects.push(Effect::Selection);
                            }
                            let focus_id = panels::table::cell_id(&id, r, c);
                            self.editing_table = Some(id);
                            effects.push(Effect::FocusUi(Some(focus_id)));
                            effects.push(Effect::View);
                        }
                    } else if self.board.as_ref().and_then(|b| b.get(&id)).is_some_and(|i| i.kind == ref_editor::Kind::Swatch) {
                        // The colour band opens the same picker as the selection bar.
                        let in_band = down_world.is_some_and(|world| {
                            self.board.as_ref().and_then(|board| board.get(&id)).is_some_and(|item| {
                                let shown = self.resolve_rendered_item(item, self.shown_camera().zoom);
                                let band = if shown.name.trim().is_empty() {
                                    (shown.height - 23.9 * shown.font_size / 9.5).clamp(0., shown.height)
                                } else {
                                    shown.height * theme::CANVAS_SWATCH_BAND
                                };
                                select::to_local(&shown, world)[1] < band
                            })
                        });
                        let field = down_world.and_then(|world| {
                            let item = self.board.as_ref()?.get(&id)?;
                            let shown = self.resolve_rendered_item(item, self.shown_camera().zoom);
                            text::swatch_field_at(&shown, select::to_local(&shown, world)[1])
                        });
                        if self.caps.edit && !sync::read_only(self) && (in_band || field.is_some()) {
                            if self.selection.as_slice() != [id.as_str()] {
                                self.selection = vec![id.clone()];
                                effects.push(Effect::Selection);
                            }
                            if let Some(field) = field.filter(|_| !in_band) {
                                self.field_next = Some((id.clone(), field));
                                effects.push(Effect::BeginEdit(id));
                            } else if self.popover.as_deref() != Some("sel:color:swatch:popover") {
                                effects.extend(panels::selection::handle(self, "sel:color:swatch:trigger", ui::Value::Click));
                            }
                        }
                    } else if self.board.as_ref().and_then(|b| b.get(&id)).is_some_and(|i| i.kind == ref_editor::Kind::Frame) {
                        // A frame's title is renamed in its selection bar's name field.
                        if self.caps.edit && !sync::read_only(self) {
                            if self.selection.as_slice() != [id.as_str()] {
                                self.selection = vec![id.clone()];
                                effects.push(Effect::Selection);
                            }
                            effects.push(Effect::FocusUi(Some("sel:name".into())));
                            effects.push(Effect::View);
                        }
                    } else {
                        if self.selection.as_slice() != [id.as_str()] {
                            self.selection = vec![id.clone()];
                            effects.push(Effect::Selection);
                        }
                        effects.extend(self.run_action(Action::EditText));
                    }
                }
                Outcome::OpenPlayer(id) => {
                    if self.caps.edit && self.selection.as_slice() != [id.as_str()] {
                        self.selection = vec![id.clone()];
                        effects.push(Effect::Selection);
                    }
                    effects.extend(media::open(self, &id));
                }
                Outcome::OpenImage(id) => effects.extend(modes::open_image(self, &id)),
                Outcome::FocusToggle(id) => {
                    let toggled = focus::toggle(self, &id);
                    let restored = toggled.restored;
                    effects.extend(toggled.effects);
                    let is_media = self.board.as_ref().and_then(|b| b.get(&id))
                        .is_some_and(|n| matches!(n.kind, ref_editor::Kind::Gif | ref_editor::Kind::Video));
                    // Media keeps playing in place, with its bar, while focused.
                    if !restored && is_media {
                        if self.caps.edit && self.selection.as_slice() != [id.as_str()] {
                            self.selection = vec![id.clone()];
                            effects.push(Effect::Selection);
                        }
                        effects.extend(media::open(self, &id));
                    }
                }
                Outcome::FocusGroup(root) => {
                    effects.extend(focus::toggle_group(self, &root).effects);
                }
                Outcome::Place(at) => effects.extend(self.place_item(at)),
                Outcome::PickPixel(at, mode) => {
                    if mode != 3 && self.screen_color_in_flight.is_some() {
                        continue;
                    }
                    self.eyedropper_mode = mode;
                    if mode == 3 {
                        self.color_probe_commit_pending = false;
                        self.color_probe_at = Some(at);
                    }
                    if mode != 3 && self.screen_picker_available && self.screen_color_pick.is_none() {
                        self.eyedropper_at = Some(self.shown_camera().to_world(at));
                        effects.extend(self.request_screen_color(None));
                    } else {
                        effects.extend(self.pick_pixel_at(at));
                    }
                }
                Outcome::FinishColorProbe => effects.extend(self.finish_color_probe()),
                Outcome::ContextMenu(at) => effects.extend(panels::context::handle(
                    self,
                    &format!("ctx:open:{},{}", at[0], at[1]),
                    ui::Value::Click,
                )),
                Outcome::ConnectorHint => {
                    if !self.connector_hint_shown {
                        self.connector_hint_shown = true;
                        effects.push(Effect::Notice(
                            i18n::tr("Drag from one item to another to connect.").into_owned(),
                        ));
                        effects.push(Effect::View);
                    }
                }
            }
        }
        effects
    }

    fn place_item(&mut self, at: [f64; 2]) -> Vec<Effect> {
        self.place_tool_at(self.tool, at)
    }

    pub(crate) fn place_tool_at(&mut self, tool: Tool, at: [f64; 2]) -> Vec<Effect> {
        // The Sticker tool places the sticker last picked in the dock (or in the selection bar).
        let sticker = (tool == Tool::Sticker).then_some(self.sticker);
        self.place_at_with(tool, at, sticker)
    }

    /// Place a tool's item at a world point; a sticker can name its artwork.
    pub(crate) fn place_at_with(&mut self, tool: Tool, at: [f64; 2], sticker: Option<&str>) -> Vec<Effect> {
        if sync::read_only(self) {
            return vec![Effect::Error(i18n::tr("You can view this board but not edit it.").into_owned())];
        }
        let Some(board) = &mut self.board else { return Vec::new() };
        let items = board.items();
        let pages = items.iter().filter(|item| item.kind == Kind::Page).count();
        let max_z = items.iter().map(|item| item.z).max_by(f64::total_cmp).unwrap_or(0.);
        let Some(mut item) = tool::place(tool, at, self.camera.zoom, pages) else {
            return Vec::new();
        };
        tool::stamp_defaults(&mut item, tool, self.shape_tool, self.draw_mode, self.camera.zoom, &self.tool_defaults);
        tool::apply_text_fill(&mut item, self.board_text_fill.as_deref());
        item.id = board.new_id();
        item.z = max_z + 1.;
        if let Some(key) = sticker { item.sticker = Some(key.into()); }
        let id = item.id.clone();
        let edit = matches!(item.kind, Kind::Text | Kind::Note);
        let mut effects = self.commit_board(Command::Put { items: vec![item] });
        if effects.iter().any(|e| matches!(e, Effect::Items { .. })) {
            self.selection = vec![id.clone()];
            self.tool = Tool::Select;
            self.draw_session = false;
            if !effects.contains(&Effect::Selection) {
                effects.push(Effect::Selection);
            }
            if edit {
                effects.push(Effect::BeginEdit(id));
            }
        }
        effects
    }

    /// `NewText`: an empty text at the pointer (view centre when the pointer is off the canvas), ready to type.
    /// It stays in local edit-session storage (`Board::draft`) while it contains only whitespace.
    fn new_text_at_pointer(&mut self) -> Vec<Effect> {
        self.new_text_at(None)
    }

    /// Create an empty auto-sizing note at `world_at` (or at the pointer/viewport centre) and begin editing.
    pub(crate) fn new_text_at(&mut self, world_at: Option<[f64; 2]>) -> Vec<Effect> {
        if self.editing_text || self.board.is_none() || !self.caps.allows(Action::NewText) {
            return Vec::new();
        }
        if sync::read_only(self) {
            return vec![Effect::Error(i18n::tr("You can view this board but not edit it.").into_owned())];
        }
        let mut effects = if self.text_draft_id.is_some() {
            self.finish_text_edit()
        } else {
            Vec::new()
        };
        let cam = self.shown_camera();
        let world = world_at.unwrap_or_else(|| {
            let [vx, vy, vw, vh] = self.viewport;
            let screen = self
                .last_pointer
                .filter(|p| p[0] >= vx && p[0] <= vx + vw && p[1] >= vy && p[1] <= vy + vh)
                .unwrap_or_else(|| self.viewport_center());
            cam.to_world(screen)
        });
        let board_fill = self.board_text_fill.clone();
        let Some(board) = &mut self.board else { return effects };
        let max_z = board.items().iter().map(|item| item.z).max_by(f64::total_cmp).unwrap_or(0.);
        let Some(mut item) = tool::place(Tool::Text, world, cam.zoom, 0) else { return effects };
        tool::stamp_defaults(&mut item, Tool::Text, self.shape_tool, self.draw_mode, cam.zoom, &self.tool_defaults);
        tool::apply_text_fill(&mut item, board_fill.as_deref());
        // Clear the placeholder through `retext` so the empty run retains remembered typography.
        if let Some(format) = item.text_format.take() {
            item.text_format = Some(text::retext(format, &item.text, ""));
        }
        item.text.clear();
        // Start in PureRef's default Comfortable auto-size mode so the box hugs the text and grows/shrinks while typing.
        item.text_box = None;
        item.compact = false;
        let pad = text::style_padding(item.compact);
        if let Some(format) = &mut item.text_format {
            format.padding = pad;
            if format.paras.is_empty() {
                format.paras.push(ref_editor::TextPara {
                    align: 1,
                    top: 0.,
                    bottom: 0.,
                    indent: 0.,
                    line_height: 0.,
                });
            }
        } else {
            item.text_format = Some(ref_editor::TextFormat {
                runs: vec![text::base_run(&item)],
                paras: vec![ref_editor::TextPara {
                    align: 1,
                    top: 0.,
                    bottom: 0.,
                    indent: 0.,
                    line_height: 0.,
                }],
                padding: pad,
            });
        }
        text::fit(&mut item);
        // The caret sits where the pointer is: the box starts there instead of being centred on it.
        item.x = world[0];
        item.y = world[1];
        item.id = ops::fresh_id(board);
        item.z = max_z + 1.;
        let id = item.id.clone();
        board.set_draft(item);
        self.text_draft_id = Some(id.clone());
        self.editing_text_id = Some(id.clone());
        self.selection = vec![id.clone()];
        self.tool = Tool::Select;
        self.draw_session = false;
        effects.extend([
            Effect::Items { changed: vec![id.clone()], deleted: Vec::new() },
            Effect::Selection,
            Effect::BeginEdit(id),
            Effect::View,
        ]);
        effects
    }

    /// End the active text edit session, discarding any remaining empty local draft.
    fn finish_text_edit(&mut self) -> Vec<Effect> {
        let commit = self.caps.edit && !sync::read_only(self);
        let mut effects = self.settle_tag_edit(commit);
        self.editing_text = false;
        self.editing_text_id = None;
        self.edit_field = text::InlineField::Text;
        self.text_range = None;
        self.cancel_text_pointer();
        if let Some(board) = &mut self.board {
            board.end_group();
        }
        if let Some(id) = self.text_draft_id.take()
            && self.board.as_mut().and_then(Board::take_draft).is_some()
        {
            self.selection.retain(|selected| selected != &id);
            effects.extend([Effect::Items { changed: Vec::new(), deleted: vec![id] }, Effect::Selection, Effect::View]);
        }
        effects
    }

    /// A one-line field (a tag, or a swatch label or hex) is open: typing previews, the close commits once.
    fn editing_tag(&self) -> bool {
        self.edit_field != text::InlineField::Text
            || self.editing_text_id.as_ref().and_then(|id| self.board.as_ref()?.get(id))
                .is_some_and(|item| item.kind == Kind::Chip)
    }

    fn preview_tag_edit(&mut self, id: &str, next: String) -> Vec<Effect> {
        let field = self.edit_field;
        let Some(board) = &mut self.board else { return Vec::new() };
        let Some(mut item) = board.committed(id).filter(|item| !item.locked).cloned() else { return Vec::new() };
        let next = text::single_line_tag(&next);
        match field {
            text::InlineField::Text => {
                if board.get(id).is_some_and(|shown| shown.text == next) { return Vec::new(); }
                item.text.clone_from(&next);
                item.width = text::fitted_tag_width(&item, item.tag_shape, &item.text);
            }
            text::InlineField::SwatchLabel => {
                if board.get(id).is_some_and(|shown| text::field_text(shown, field) == next) { return Vec::new(); }
                // A blank label keeps a hidden mark so the footer does not change shape while typing.
                item.name = if next.trim().is_empty() { format!("{next}{}", text::BLANK_GUARD) } else { next.clone() };
            }
            text::InlineField::SwatchHex => {
                if board.get(id).is_some_and(|shown| text::field_text(shown, field) == next) { return Vec::new(); }
                if let Some(hex) = edit::parse_hex_color(&next, false, true) {
                    item.fill = hex;
                }
                item.text = format!("{next}{}", text::BLANK_GUARD);
            }
        }
        self.tag_edit = Some(next);
        board.preview(vec![item]);
        vec![Effect::Items { changed: vec![id.to_owned()], deleted: Vec::new() }, Effect::View]
    }

    fn settle_tag_edit(&mut self, commit: bool) -> Vec<Effect> {
        let Some(next) = self.tag_edit.take() else { return Vec::new() };
        let Some(id) = self.editing_text_id.clone() else { return Vec::new() };
        let field = self.edit_field;
        let Some(board) = &mut self.board else { return Vec::new() };
        board.clear_preview();
        let mut command = None;
        let mut change = None;
        if commit && let Some(item) = board.get(&id).filter(|item| !item.locked) {
            match field {
                text::InlineField::Text if item.text != next => {
                    let width = text::fitted_tag_width(item, item.tag_shape, &next);
                    let fields = [
                        ("text".into(), serde_json::Value::from(next)),
                        ("width".into(), serde_json::Value::from(width)),
                    ].into_iter().collect();
                    command = Some(Command::Patch { ids: vec![id.clone()], fields });
                }
                text::InlineField::SwatchLabel if item.name != next => change = Some(Edit::Name(next)),
                // An invalid hex reverts: nothing is committed.
                text::InlineField::SwatchHex => {
                    change = edit::parse_hex_color(&next, false, true)
                        .filter(|hex| *hex != item.fill.to_lowercase())
                        .map(|hex| Edit::Color(edit::ColorTarget::SwatchFill, hex));
                }
                _ => {}
            }
        }
        if let Some(command) = command {
            return self.commit_board(command);
        }
        if let Some(change) = change {
            let state = self.ui_state(false, false);
            return self.dispatch(Event::Edit(vec![id], change), &state);
        }
        vec![Effect::Items { changed: vec![id], deleted: Vec::new() }, Effect::View]
    }

    fn commit_text(&mut self, id: String, next: String) -> Vec<Effect> {
        let is_draft = self.is_draft(&id);
        let Some(board) = &self.board else { return Vec::new() };
        let Some(mut item) = board.get(&id).cloned() else { return Vec::new() };
        let next = if item.kind == Kind::Chip { text::single_line_tag(&next) } else { next };
        if item.locked || item.text == next {
            return Vec::new();
        }
        if matches!(item.kind, Kind::Text | Kind::Note) {
            if let Some(format) = item.text_format.take() {
                item.text_format = Some(text::retext(format, &item.text, &next));
            }
            item.text = next;
            text::fit(&mut item);
        } else if matches!(item.kind, Kind::Rectangle | Kind::Ellipse) {
            if let Some(format) = item.text_format.take() {
                item.text_format = Some(text::retext(format, &item.text, &next));
            }
            item.text = next;
        } else {
            item.text = next;
        }
        if is_draft {
            let max_z = board.committed_max_z();
            item.z = item.z.max(max_z + 1.);
            return self.commit_board(Command::Put { items: vec![item] });
        }
        let mut items = vec![item];
        follow_connectors_at(board, &mut items, self.camera.zoom);
        self.commit_board(Command::Put { items })
    }

    pub(crate) fn commit_board(&mut self, command: Command) -> Vec<Effect> {
        if !self.caps.edit || sync::read_only(self) {
            // Drop any live drag preview so a refused change never stays on screen.
            if let Some(board) = &mut self.board && !board.preview_ids().is_empty() { board.clear_preview(); }
            return vec![Effect::Error(i18n::tr("You can view this board but not edit it.").into_owned())];
        }
        let promotes_draft = if let Command::Put { items } = &command
            && items.len() == 1
            && self.is_draft(&items[0].id)
        {
            let board = self.board.as_mut().unwrap();
            if items[0].text.trim().is_empty() {
                board.set_draft(items[0].clone());
                return vec![Effect::Items { changed: vec![items[0].id.clone()], deleted: Vec::new() }, Effect::View];
            }
            // Start the usual edit group at the first real change so typing coalesces with creation.
            if let Err(error) = board.begin_group() {
                return vec![Effect::Error(error.to_string())];
            }
            true
        } else {
            false
        };
        let access_rev = self.open_access_rev();
        // An un-admitted link guest signs with its link key: its device has no place in either record.
        let link_signer = if EMBED { None } else { self.board_id.as_deref().and_then(|b| keep::link_signer(self, b)) };
        let board_id = self.board_id.clone().unwrap_or_default();
        let Some(board) = &mut self.board else { return Vec::new() };
        if let Some(signer) = link_signer.clone() {
            board.set_commit_hook(op_sign::make_pre_commit_hook(op_sign::Scope::Board, board_id.clone(), Some(signer)));
        }
        let result = if EMBED { board.commit(command) } else { op_sign::with_device_signing(&mut self.device, access_rev, || board.commit(command)) };
        if link_signer.is_some() {
            board.set_commit_hook(op_sign::make_pre_commit_hook(op_sign::Scope::Board, board_id, None));
        }
        match result {
            Ok(change) => {
                if promotes_draft {
                    self.text_draft_id = None;
                }
                self.library.dirty = true;
                let groups_changed = board.take_groups_changed();
                let added = change.changed.clone();
                let mut changed = change.changed;
                let before = self.selection.len();
                self.selection.retain(|id| board.get(id).is_some());
                let sel_changed = self.selection.len() != before;
                if let Some(board_ref) = self.board.as_ref() {
                    sync::append_bound_connectors_for_remote_previews(self, board_ref, &mut changed);
                }
                let mut effects = vec![Effect::Items { changed, deleted: change.deleted }];
                // A fill-only edit, undo or redo changes no item but still needs a new frame.
                if groups_changed {
                    effects.push(Effect::View);
                }
                if sel_changed {
                    panels::layers::clear_hierarchy_selection(self);
                    if self.close_properties_if_unselected() {
                        effects.push(Effect::View);
                    }
                    effects.push(Effect::Selection);
                }
                effects.extend(media::prune(self));
                effects.extend(media::start_autoplay(self, Some(&added)));
                effects.extend(linked_images::refresh_authority(self));
                if let Some(id) = self.board_id.clone()
                    && sync::prune_pending_uploads(self, &id)
                    && !effects.contains(&Effect::View)
                {
                    effects.push(Effect::View);
                }
                effects
            }
            Err(error) => {
                if promotes_draft {
                    board.end_group();
                }
                // A refused change must not leave its drag preview stuck on screen.
                let stale = board.preview_ids();
                board.clear_preview();
                let mut effects = vec![Effect::Error(error.to_string())];
                if !stale.is_empty() {
                    effects.push(Effect::Items { changed: stale, deleted: Vec::new() });
                }
                effects
            }
        }
    }

    fn run_action(&mut self, action: Action) -> Vec<Effect> {
        self.end_crop_scale_group();
        if !self.caps.allows(action) {
            return Vec::new();
        }
        if modes::camera_locked(self) && matches!(action, Action::ActualSize | Action::FitAll
            | Action::FitSelection | Action::ResetCamera | Action::ZoomIn | Action::ZoomOut) {
            return Vec::new();
        }
        match action {
            Action::FocusMode => modes::run(self, action),
            Action::OverlayMode => modes::run(self, action),
            Action::Slideshow => modes::run(self, action),
            Action::NextSlide => modes::run(self, action),
            Action::PreviousSlide => modes::run(self, action),
            Action::SlideshowPlay => modes::run(self, action),
            Action::CanvasGrayscale => modes::run(self, action),
            Action::FlipView => modes::run(self, action),
            Action::LockCamera => modes::run(self, action),
            Action::SnapToGrid => modes::run(self, action),
            Action::ToggleMinimap | Action::PinToolbars => modes::run(self, action),
            // The desktop tab strip hosts the inline title editor; the title commits through the
            // same `topbar:title` path the top-bar field used.
            Action::RenameBoard => {
                if self.board.is_some() && !sync::read_only(self) { vec![Effect::Perform(action)] } else { Vec::new() }
            }
            Action::PixelArtSharp => modes::run(self, action),
            Action::AlwaysOnTop
            | Action::AlwaysOnBottom
            | Action::AlwaysOnTopOf => modes::run(self, action),
            Action::CommandPalette => {
                if self.dialog == Some(ui::Panel::Palette) {
                    panels::palette::close(self)
                } else {
                    panels::palette::open(self, panels::palette::Mode::Commands)
                }
            }
            Action::NormalizeFromFirst => {
                let next = !modes::setting(self, "normalizeFromFirst");
                let state = self.ui_state(false, false);
                let mut effects = self.dispatch(
                    Event::Set("normalizeFromFirst".into(), settings::Value::Bool(next)),
                    &state,
                );
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Action::ReleaseImageCache => modes::run(self, action),
            Action::CleanUnusedMedia => library::clean_unused_media(self),
            Action::OptimizeCanvas => media::optimize_canvas(self),
            Action::PackAllAndOptimize => media::pack_all_and_optimize(self),
            Action::ManageImages => self.open_dialog(ui::Panel::ManageImages, Vec::new()),
            Action::RelinkMissingImages => library::start_relink_folder(self),
            Action::OpenMostRecent => library::open_most_recent(self),
            Action::OpenSceneLocation => library::open_scene_location(self),
            Action::FitSelection => modes::run(self, action),
            Action::Copy | Action::Cut => ops::copy(self, action == Action::Cut),
            Action::Paste => self.request_paste(None),
            Action::Group | Action::Ungroup => ops::group(self, action == Action::Ungroup),
            Action::Arrange(layout) => arrange::run(self, layout),
            Action::Nudge(x, y) => {
                let Some(board) = &self.board else { return Vec::new() };
                let dx = if self.camera.flip_x { -x } else { x };
                let Some(mut command) = ops::nudge(board, &self.selection, dx, y) else { return Vec::new() };
                if let Command::Put { items } = &mut command {
                    follow_connectors_at(board, items, self.camera.zoom);
                }
                self.commit_board(command)
            }
            Action::NewBoard => self.open_or_intent(
                OpenSource::Template {
                    title: i18n::tr("Untitled board").into_owned(),
                    template: String::new(),
                },
                OpenDisposition::Default,
            ),
            Action::OpenLibrary => {
                self.dialog = Some(ui::Panel::Library);
                self.popover = None;
                vec![Effect::View]
            }
            Action::ImportFile => vec![Effect::PickFile {
                purpose: "import".into(), extensions: vec!["pur".into(), "mir".into()],
            }],
            Action::ImportMedia => {
                self.popover = None;
                panels::import_media::open(self);
                vec![Effect::View]
            }
            Action::AddMediaUrl => {
                self.popover = None;
                panels::import_media::open_url(self);
                vec![Effect::View]
            }
            Action::CaptureRegion => self.request_capture_region(),
            Action::ReplaceMedia => media::start_replace(self),
            Action::OpenSourceUrl => media::open_source_url(self),
            Action::ToggleMediaPlay => {
                let Some(id) = self.selection.first().cloned() else { return Vec::new() };
                media::toggle(self, &id)
            }
            Action::OpenPlayer => {
                let Some(id) = self.selection.first().cloned() else { return Vec::new() };
                media::open(self, &id)
            }
            Action::SaveBoardFile => library::attach_comments_to_mir(self, export::save_board_file(self), true),
            Action::SaveBoardAs => library::attach_comments_to_mir(self, export::save_board_as(self), true),
            Action::SaveBoardCopy => library::attach_comments_to_mir(self, export::save_board_copy(self), true),
            Action::ExportPng => export::export_png(self),
            Action::ExportSvg => export::export_svg(self),
            Action::ExportPur => library::export_pur(self),
            Action::ExportSelection => library::attach_comments_to_mir(self, export::export_selection(self), false),
            Action::ExportBoardFolder => export::export_board_folder(self),
            Action::ExportMedia => export::export_original_media(self),
            Action::SaveImageAs => export::save_image_as(self),
            Action::SaveOriginal => export::save_original(self),
            Action::CopyImage => export::copy_image(self),
            Action::CopyAsImage => export::copy_as_image(self),
            Action::ExportEachImage => export::export_each_image(self),
            Action::SampleBoard => media::insert_sample_board(self),
            Action::CheckUpdates => panels::about::manual_check(self),
            Action::VersionHistory => {
                self.popover = None;
                let mut effects = versions::show(self);
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Action::Share => {
                self.access.share_board = None;
                self.dialog = Some(ui::Panel::Share);
                self.popover = None;
                let mut effects = vec![Effect::View];
                if let Some(board) = self.board_id.clone() {
                    access::queue_board_avatars(self, &board, &mut effects);
                }
                effects
            }
            Action::LanSync => {
                self.dialog = Some(ui::Panel::Lan);
                self.popover = None;
                vec![Effect::View]
            }
            Action::Tool(tool) => {
                if tool == Tool::Eyedropper && self.screen_color_busy() {
                    return Vec::new();
                }
                let mut effects = self.cancel_gesture();
                let mut changed = self.tool != tool;
                if tool != Tool::Select {
                    changed |= std::mem::take(&mut self.crop_mode);
                }
                // The draw session survives only Draw <-> Rectangle/Ellipse switches; any other
                // tool (including one set directly, e.g. after an eyedropper cancel) ends it.
                let was_session = self.draw_session;
                self.draw_session = tool == Tool::Draw
                    || (self.draw_session && is_draw_tool(self.tool) && is_draw_tool(tool));
                if self.draw_session && !was_session {
                    self.begin_draw_scope();
                }
                self.tool = tool;
                if tool == Tool::Eyedropper {
                    effects.extend(self.request_screen_color(None));
                }
                match tool {
                    Tool::Rectangle => {
                        changed |= self.shape_tool != tool::ShapeTool::Rectangle;
                        self.shape_tool = tool::ShapeTool::Rectangle;
                        self.last_shape = Tool::Rectangle;
                    }
                    Tool::Ellipse => {
                        changed |= self.shape_tool != tool::ShapeTool::Ellipse;
                        self.shape_tool = tool::ShapeTool::Ellipse;
                        self.last_shape = Tool::Ellipse;
                    }
                    _ => {}
                }
                if changed && !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Action::ShapeTool(shape) => {
                let mut effects = self.cancel_gesture();
                let parent = shape.parent_tool();
                let was_cropping = std::mem::take(&mut self.crop_mode);
                let changed = self.tool != parent || self.shape_tool != shape || was_cropping;
                self.draw_session &= is_draw_tool(self.tool);
                self.shape_tool = shape;
                self.tool = parent;
                self.last_shape = parent;
                if changed && !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Action::DrawMode(mode) => {
                let mut effects = self.run_action(Action::Tool(Tool::Draw));
                if self.draw_mode != mode {
                    self.draw_mode = mode;
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                }
                effects
            }
            Action::PenPreset(preset) => {
                let current_width = self.pen_width();
                let slot = DrawMode::Pen.slot();
                if self.defaults_for_slot(slot).pen_preset == preset {
                    return Vec::new();
                }
                self.tool_defaults.entry(slot.into()).or_insert_with(|| tool::ToolStyleDefaults {
                    stroke_width: current_width,
                    ..tool::ToolStyleDefaults::for_slot(slot)
                }).pen_preset = preset;
                match self.persist_tool_defaults() {
                    Ok(()) => vec![Effect::SettingsChanged, Effect::View],
                    Err(error) => vec![Effect::Error(error)],
                }
            }
            Action::PenStyle(style) => tool::set_pen_style(self, style),
            Action::PenWidth(width) => tool::set_pen_width(self, width),
            Action::ToggleAttachInk => {
                let value = settings::Value::Bool(!self.attach_to_image());
                match settings::save_key(&*self.store, &mut self.settings, "attachInkToImage", value) {
                    Ok(()) => vec![Effect::SettingsChanged, Effect::View],
                    Err(error) => vec![Effect::Error(error.to_string())],
                }
            }
            Action::DetachInk if self.editing_text || sync::read_only(self) => Vec::new(),
            Action::DetachInk => self.ops_cmd(attach::detach),
            Action::SelectMode(SelectMode::SmartLasso) => Vec::new(),
            Action::SelectMode(mode) => {
                let mut effects = self.run_action(Action::Tool(Tool::Select));
                if self.select_mode != mode {
                    self.select_mode = mode;
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                }
                effects
            }
            Action::CropShape(shape) if self.crop_mode && !sync::read_only(self) => {
                if shape == self.crop_shape {
                    return Vec::new();
                }
                let mut effects = self.cancel_gesture();
                self.crop_shape = shape;
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Action::CropShape(_) => Vec::new(),
            Action::ActualSize => self.zoom_to(1.0),
            Action::ZoomIn => self.zoom_to(self.shown_camera().zoom * camera::ZOOM_STEP),
            Action::ZoomOut => self.zoom_to(self.shown_camera().zoom / camera::ZOOM_STEP),
            Action::ResetCamera => {
                sync::stop_following(self);
                let next = Camera::default().set_flip_x(self.view_flipped(), self.viewport_center()[0]);
                if next != self.camera {
                    self.camera = next;
                    vec![Effect::View]
                } else {
                    Vec::new()
                }
            }
            Action::FitAll => {
                sync::stop_following(self);
                modes::fit(self, false)
            }
            Action::Duplicate => {
                if sync::read_only(self) {
                    return vec![Effect::Error(i18n::tr("You can view this board but not edit it.").into_owned())];
                }
                let command = match ops::duplicate_selection(self) {
                    Ok(Some(command)) => command,
                    Ok(None) => return Vec::new(),
                    Err(error) => return vec![Effect::Error(error.to_string())],
                };
                let mut effects = self.commit_board(command);
                if let Some(created) = effects.iter().find_map(|e| match e {
                    Effect::Items { changed, .. } => Some(changed.clone()),
                    _ => None,
                }) {
                    self.selection = created;
                    panels::layers::clear_hierarchy_selection(self);
                    if !effects.contains(&Effect::Selection) {
                        effects.push(Effect::Selection);
                    }
                }
                effects
            }
            Action::BringToFront => {
                let Some(board) = &self.board else { return Vec::new() };
                let Some(command) = ops::bring_to_front(board, &self.selection) else { return Vec::new() };
                self.commit_board(command)
            }
            Action::BringForward | Action::SendBackward => {
                let forward = action == Action::BringForward;
                if self.selection.is_empty() { return self.step_z(forward) }
                let Some(board) = &self.board else { return Vec::new() };
                let Some(command) = ops::step_order(board, &self.selection, forward) else { return Vec::new() };
                self.commit_board(command)
            }
            Action::SendToBack => {
                let Some(board) = &self.board else { return Vec::new() };
                let Some(command) = ops::send_to_back(board, &self.selection) else { return Vec::new() };
                self.commit_board(command)
            }
            Action::Delete => {
                let mut effects = Vec::new();
                if self.editing_text_id.as_ref().is_some_and(|id| self.selection.contains(id)) {
                    effects.extend(self.finish_text_edit());
                    effects.push(Effect::EndEdit);
                }
                if let Some(command) = self.board.as_ref().and_then(|board| ops::delete(board, &self.selection)) {
                    effects.extend(self.commit_board(command));
                }
                effects
            }
            Action::ToggleLock => {
                let Some(board) = &self.board else { return Vec::new() };
                let Some(command) = ops::toggle_lock(board, &self.selection) else { return Vec::new() };
                self.commit_board(command)
            }
            Action::ToggleGrayscale => {
                let Some(board) = &self.board else { return Vec::new() };
                let Some(command) = ops::toggle_grayscale(board, &self.selection) else { return Vec::new() };
                self.commit_board(command)
            }
            Action::AutoLevels => self.auto_levels_selected(),
            Action::ResetAdjust => self.reset_adjust_selected(),
            Action::AdjustEyedropper => self.start_adjust_eyedropper(),
            Action::Undo | Action::Redo => {
                let mut effects = self.cancel_gesture();
                if self.editing_text || self.text_draft_id.is_some() {
                    effects.extend(self.finish_text_edit());
                    effects.push(Effect::EndEdit);
                }
                let command = if action == Action::Undo { Command::Undo } else { Command::Redo };
                effects.extend(self.commit_board(command));
                effects
            }
            Action::SelectAll => {
                let Some(board) = &self.board else { return Vec::new() };
                let next: Vec<String> = board
                    .items()
                    .into_iter()
                    .filter(|item| self.modes.shows(item))
                    .map(|item| item.id.clone())
                    .collect();
                if next != self.selection {
                    self.selection = next;
                    panels::layers::clear_hierarchy_selection(self);
                    vec![Effect::Selection]
                } else {
                    panels::layers::clear_hierarchy_selection(self);
                    Vec::new()
                }
            }
            Action::SelectDuplicates => dedup::select_duplicates(self),
            Action::FlipHorizontal | Action::FlipVertical | Action::RotateLeft | Action::RotateRight
            | Action::ResetRotation | Action::ResetTransform => self.transform_selection(action),
            Action::ResetCrop => {
                let mut effects = self.cancel_gesture();
                effects.extend(self.ops_cmd(ops::reset_crop));
                if self.crop_mode && !sync::read_only(self) && self.crop_shape != CropShape::Rect {
                    self.crop_shape = CropShape::Rect;
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                }
                effects
            }
            Action::ToggleRatio => self.ops_cmd(ops::toggle_ratio),
            Action::RawSize => self.raw_size_selected(),
            Action::MatchWidth => self.match_size_selected(ops::MatchSize::Width),
            Action::MatchHeight => self.match_size_selected(ops::MatchSize::Height),
            Action::MatchArea => self.match_size_selected(ops::MatchSize::Area),
            Action::Crop => {
                let mut effects = self.cancel_gesture();
                if self.crop_mode {
                    self.crop_mode = false;
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                    return effects;
                }
                let shape = if !sync::read_only(self) && let [id] = self.selection.as_slice() {
                    self.board.as_ref().and_then(|b| b.get(id))
                        .filter(|n| !n.locked && transform::crop_capable(n))
                        .map(|n| n.crop_shape)
                } else {
                    None
                };
                let Some(shape) = shape else {
                    effects.push(Effect::Notice(i18n::tr("Select a single unlocked image to crop.").into_owned()));
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                    return effects;
                };
                self.crop_shape = shape;
                self.crop_mode = true;
                self.tool = Tool::Select;
                self.draw_session = false;
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Action::ClearSelection => {
                let keep_selection = self.adjust_pick;
                self.crop_mode = false;
                let closed_table = self.editing_table.take().is_some();
                let stopped_follow = sync::stop_following(self);
                let mut effects = self.cancel_gesture();
                if self.editing_text || self.text_draft_id.is_some() {
                    effects.extend(self.finish_text_edit());
                }
                self.draw_session = false;
                if self.tool != Tool::Select {
                    self.tool = Tool::Select;
                    effects.push(Effect::View);
                }
                if !keep_selection {
                    panels::layers::clear_hierarchy_selection(self);
                }
                if !keep_selection && !self.selection.is_empty() {
                    self.selection.clear();
                    effects.push(Effect::Selection);
                }
                let closed_props = self.close_properties_if_unselected();
                if (stopped_follow || closed_props || closed_table) && !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Action::OpenSettings => {
                self.settings_sub_page = None;
                self.dialog = Some(ui::Panel::Settings);
                self.popover = None;
                vec![Effect::View]
            }
            Action::OpenShortcuts => {
                self.dialog = Some(ui::Panel::Shortcuts);
                self.popover = None;
                vec![Effect::View]
            }
            Action::OpenAbout => {
                self.media.about_update_first = false;
                self.dialog = Some(ui::Panel::About);
                self.popover = None;
                vec![Effect::View]
            }
            Action::ClosePopover => {
                if panels::context::pop_submenu(self) {
                    return vec![Effect::View];
                }
                if self.popover.take().is_some() {
                    return vec![Effect::View];
                }
                if self.dialog == Some(ui::Panel::ImportProgress) {
                    return panels::import_progress::handle(self, "import-progress", ui::Value::Click);
                }
                if self.dialog == Some(ui::Panel::ImportChoice) {
                    return pur_page::handle(self, "import-choice", ui::Value::Click);
                }
                if self.dialog == Some(ui::Panel::Devices) {
                    return panels::devices::dismiss_dialog(self);
                }
                if self.dialog == Some(ui::Panel::Settings) {
                    return panels::settings::escape(self);
                }
                if self.dialog == Some(ui::Panel::Shortcuts) {
                    return panels::shortcuts::handle(self, "shortcuts", ui::Value::Click);
                }
                if self.dialog == Some(ui::Panel::Palette) {
                    return panels::palette::close(self);
                }
                if self.dialog == Some(ui::Panel::Share)
                    && (self.waiting_for_access() || (!self.caps.library && self.board.is_none()))
                {
                    // A viewer has no board list to fall back to: keep showing the waiting or ended state.
                    if !self.caps.library { return Vec::new(); }
                    if let Some(board) = self.board_id.clone() {
                        library::release_writer(self, &board);
                        self.access.auto_open.insert(board);
                    }
                    self.dialog = None;
                    self.access.share_board = None;
                    panels::share::clear_keep_prompts(self);
                    self.board = None;
                    self.board_id = None;
                    self.focus.clear();
                    self.selection.clear();
                    // Leaving the shared board closes it: stop its decoders and forget its downloads,
                    // so a reply that lands later is dropped instead of reported on Home.
                    let mut effects = crate::media::reset(self);
                    effects.push(Effect::BoardChanged);
                    effects.push(Effect::View);
                    return effects;
                }
                if self.dialog.take().is_some() {
                    self.access.share_board = None;
                    panels::share::clear_keep_prompts(self);
                    return vec![Effect::View];
                }
                Vec::new()
            }
            Action::OpenProperties => {
                // Phone: one sheet at a time, so an open style-bar sheet closes under the properties sheet.
                if self.compact { self.popover = None; }
                self.dialog = Some(ui::Panel::Properties);
                vec![Effect::View]
            }
            // A phone does not show the layers panel: never leave it open behind the scenes (it hides the style bar).
            Action::ToggleLayers if self.compact => Vec::new(),
            Action::ToggleLayers => { self.dialog = if self.dialog == Some(ui::Panel::Layers) { None } else { Some(ui::Panel::Layers) }; vec![Effect::View] },
            Action::OpenComments => {
                if self.compact { self.popover = None; }
                self.setting_drafts.insert(panels::comments::MODE_KEY.into(), "item".into());
                self.dialog = Some(ui::Panel::Comments);
                // A click opens the panel, so the item composer needs the caret: the canvas would
                // keep it otherwise and the first keys would run canvas hotkeys (QA 28/11).
                match panels::comments::composer_focus(self) {
                    Some(focus) => vec![Effect::FocusUi(Some(focus)), Effect::View],
                    None => vec![Effect::View],
                }
            }
            Action::BoardComments => {
                let open_board = self.dialog == Some(ui::Panel::Comments)
                    && self.setting_drafts.get(panels::comments::MODE_KEY).map(String::as_str) == Some("board");
                if open_board {
                    self.dialog = None;
                } else {
                    self.setting_drafts.insert(panels::comments::MODE_KEY.into(), "board".into());
                    self.dialog = Some(ui::Panel::Comments);
                    if self.compact { self.popover = None; }
                }
                vec![Effect::View]
            }
            // Tab and window chrome belongs to the desktop workspace, not to a board: the shell runs it.
            Action::NewTab
            | Action::CloseTab
            | Action::NextTab
            | Action::PrevTab
            | Action::MoveTabToNewWindow => vec![Effect::Perform(action)],
            Action::NewText => self.new_text_at_pointer(),
            Action::EditText => {
                if let [id] = self.selection.as_slice()
                    && !sync::read_only(self)
                    && let Some(item) = self.board.as_ref().and_then(|b| b.get(id))
                    && !item.locked
                {
                    if item.kind == ref_editor::Kind::Table && self.caps.tables {
                        let focus_id = panels::table::cell_id(id, 0, 0);
                        self.editing_table = Some(id.clone());
                        return vec![Effect::FocusUi(Some(focus_id)), Effect::View];
                    }
                    if matches!(
                        item.kind,
                        ref_editor::Kind::Text
                            | ref_editor::Kind::Note
                            | ref_editor::Kind::Rectangle
                            | ref_editor::Kind::Ellipse
                            | ref_editor::Kind::Chip
                    ) {
                        return vec![Effect::BeginEdit(id.clone())];
                    }
                }
                if let Some(group) = self.selected_group_members().map(|(group, _)| group.to_owned()) {
                    return focus::toggle_group(self, &group).effects;
                }
                vec![Effect::Perform(action)]
            }
            Action::FocusImage => focus::focus_image(self),
            Action::FocusNextImage => focus::step(self, true),
            Action::FocusPreviousImage => focus::step(self, false),
            Action::ToggleGrid => {
                let current = match self.settings.get("grid") {
                    Some(settings::Value::Text(mode)) => mode.clone(),
                    _ => "dots".to_owned(),
                };
                let next = if current == "none" {
                    self.last_grid.clone()
                } else {
                    self.last_grid = current;
                    "none".to_owned()
                };
                let state = self.ui_state(false, false);
                let mut effects =
                    self.dispatch(Event::Set("grid".into(), settings::Value::Text(next)), &state);
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            // A parent holds its children: parenting is grouping the selection under a new parent.
            Action::ParentItems => ops::parent_items(self),
            Action::TransparentToMouse | Action::LockWindow => modes::run(self, action),
            // A locked window keeps its geometry: PureRef ignores maximize/resize while locked.
            Action::Maximize | Action::ResizeToSelection if self.modes.window_locked => Vec::new(),
            Action::Maximize
            | Action::Minimize
            | Action::ResizeToSelection
            | Action::NewWindow => vec![Effect::Perform(action)],
            Action::DecreaseAppOpacity => theme::step_app_opacity(self, false),
            Action::IncreaseAppOpacity => theme::step_app_opacity(self, true),
            Action::ThemePreset(preset) => theme::apply_preset(self, preset),
            Action::PenColor => theme::open_pen_color(self),
            Action::SetGrid(mode) => nav::set_grid(self, mode),
            Action::RenameSelection => ops::rename_selection(self),
            Action::PrevFrame => media::step_frame(self, -1),
            Action::NextFrame => media::step_frame(self, 1),
            Action::CopyFrame => media::copy_frame(self),
            Action::ToggleChecklist
            | Action::ToggleNumberedList
            | Action::CopyTextFormatting
            | Action::PasteTextFormatting
            | Action::ToggleNoteAutoSize
            | Action::ToggleNoteStyle => text::note_action(self, action),
            Action::ToggleAttachNote => attach::toggle_attach_note(self),
            Action::ToggleGroupLock => ops::toggle_group_lock(self),
            Action::ExportPurLegacy => export::export_pur_legacy(self),
            Action::CopyAsFile => export::copy_as_file(self),
            Action::OpenHelpOverlay if self.dialog == Some(ui::Panel::HelpOverlay) => {
                self.dialog = None;
                vec![Effect::View]
            }
            Action::OpenHelpOverlay => self.open_dialog(ui::Panel::HelpOverlay, Vec::new()),
            Action::OpenLogViewer => self.open_dialog(ui::Panel::LogViewer, vec![Effect::ReadLog]),
            Action::ExportImagesDialog => self.open_dialog(ui::Panel::ExportImages, Vec::new()),
            Action::ExportSceneDialog => self.open_dialog(ui::Panel::ExportScene, Vec::new()),
        }
    }

    /// Open a modal dialog, closing any popover, followed by `extra` shell effects.
    fn open_dialog(&mut self, panel: ui::Panel, extra: Vec<Effect>) -> Vec<Effect> {
        let previous = self.dialog.replace(panel);
        // A panel that builds nothing (chrome hidden, capability off) must not leave a phantom
        // dialog that swallows paste, capture and the next Escape.
        if panels::build(self, panel).is_none() {
            self.dialog = previous;
            return Vec::new();
        }
        self.popover = None;
        let mut effects = vec![Effect::View];
        effects.extend(extra);
        effects
    }

    fn transform_selection(&mut self, action: Action) -> Vec<Effect> {
        let Some((_, members)) = self.selected_group_members() else {
            return match action {
                Action::FlipHorizontal | Action::FlipVertical => {
                    self.transform_selected(|item| transform::flip(item, action == Action::FlipHorizontal))
                }
                Action::RotateLeft | Action::RotateRight => self.ops_cmd(|board, ids| {
                    ops::rotate_images(board, ids, if action == Action::RotateLeft { -90. } else { 90. })
                }),
                Action::ResetRotation => self.ops_cmd(ops::reset_rotation),
                Action::ResetTransform => self.transform_selected(transform::reset_transform),
                _ => unreachable!(),
            };
        };
        if members.iter().any(|item| item.locked) {
            return Vec::new();
        }
        let Some(board) = &self.board else { return Vec::new() };
        let zoom = self.camera.zoom;
        let shown: Vec<_> = members.iter().map(|item| resolve_item_for_view(board, item, zoom)).collect();
        let frame = transform::group_frame(shown.iter().map(|item| item.as_ref()).filter(|item| self.modes.shows(item)));
        let pivot = transform::center(&frame);
        let mut items: Vec<_> = members.into_iter().zip(shown).filter_map(|(item, shown)| {
            let next = match action {
                Action::FlipHorizontal | Action::FlipVertical => {
                    text::from_screen(transform::flip_about(&shown, pivot, action == Action::FlipHorizontal), zoom)
                }
                Action::RotateLeft | Action::RotateRight => {
                    let delta = if action == Action::RotateLeft { -90. } else { 90. };
                    let mut next = transform::rotate_about(&shown, pivot, delta);
                    next.rotation = transform::normalize_rotation(next.rotation);
                    text::from_screen(next, zoom)
                }
                Action::ResetRotation => transform::reset_rotation(item),
                Action::ResetTransform => transform::reset_transform(item),
                _ => unreachable!(),
            };
            (&next != item).then_some(next)
        }).collect();
        if items.is_empty() {
            return Vec::new();
        }
        follow_connectors_at(board, &mut items, zoom);
        self.commit_board(Command::Put { items })
    }

    fn transform_selected<F>(&mut self, mut f: F) -> Vec<Effect>
    where F: FnMut(&ref_editor::Node) -> ref_editor::Node {
        let Some(board) = &self.board else { return Vec::new() };
        let mut items: Vec<_> = self.selection.iter().filter_map(|id| board.get(id))
            .filter(|item| !item.locked || panels::layers::is_hierarchy_selected(self, &item.id)).map(&mut f).collect();
        if items.is_empty() {
            Vec::new()
        } else {
            follow_connectors_at(board, &mut items, self.camera.zoom);
            self.commit_board(Command::Put { items })
        }
    }

    fn ops_cmd<F>(&mut self, f: F) -> Vec<Effect>
    where F: FnOnce(&Board, &[String]) -> Option<Command> {
        let Some(board) = &self.board else { return Vec::new() };
        let Some(mut command) = f(board, &self.selection) else { return Vec::new() };
        if let Command::Put { items } = &mut command {
            follow_connectors_at(board, items, self.camera.zoom);
        }
        self.commit_board(command)
    }

    fn match_size_selected(&mut self, mode: ops::MatchSize) -> Vec<Effect> {
        let Some(board) = &self.board else { return Vec::new() };
        let Some(mut command) = ops::match_image_size(board, &self.selection, mode) else { return Vec::new() };
        if let Command::Put { items } = &mut command {
            follow_connectors_at(board, items, self.camera.zoom);
        }
        self.commit_board(command)
    }

    fn raw_size_selected(&mut self) -> Vec<Effect> {
        let Some(board) = &self.board else { return Vec::new() };
        let mut items = Vec::new();
        let mut had_dims = false;
        for id in &self.selection {
            let Some(mut item) = board.get(id).cloned() else { continue };
            if item.locked || !matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video) { continue; }
            let Some(asset) = item.asset.as_ref().and_then(|id| self.library.assets.get(id)) else { continue };
            if asset.width <= 0.0 || asset.height <= 0.0 { continue; }
            had_dims = true;
            if (item.width - asset.width).abs() < 1e-6 && (item.height - asset.height).abs() < 1e-6 { continue; }
            item.x += (item.width - asset.width) / 2.0;
            item.y += (item.height - asset.height) / 2.0;
            item.width = asset.width;
            item.height = asset.height;
            items.push(item);
        }
        if !items.is_empty() {
            follow_connectors_at(board, &mut items, self.camera.zoom);
            self.commit_board(Command::Put { items })
        } else if had_dims {
            Vec::new()
        } else {
            vec![Effect::Notice(i18n::tr("Original image dimensions are unavailable.").into_owned()), Effect::View]
        }
    }

    /// 64-bar luminance histogram (`0..=100`) of an image item's blob, cropped and downsampled to at
    /// most 256 px. `None` when the shell cannot read blobs synchronously or the item has no asset.
    pub fn image_adjust_histogram(&self, id: &str) -> Option<[u8; 64]> {
        Some(color::luminance_histogram_bars(&self.adjust_luminance_counts(id)?))
    }

    fn invalidate_adjust_histogram(&self, asset: &str) {
        let mut cache = self.adjust_histogram_cache.borrow_mut();
        if cache.as_ref().is_some_and(|(source, _)| source.asset == asset) {
            *cache = None;
        }
    }

    fn adjust_histogram_source(&self, id: &str) -> Option<color::AdjustHistogramSource> {
        let item = self.board.as_ref()?.get(id)?;
        Some(color::AdjustHistogramSource { asset: item.asset.clone()?, crop: item.crop })
    }

    fn adjust_luminance_counts(&self, id: &str) -> Option<[u32; 256]> {
        let source = self.adjust_histogram_source(id)?;
        if let Some((_, bins)) = self.adjust_histogram_cache.borrow().as_ref().filter(|(key, _)| *key == source) {
            return *bins;
        }
        let bytes = library::blob(self, &source.asset)?;
        let bins = decode_adjust_thumbnail(&bytes, source.crop).map(|rgba| color::luminance_histogram(&rgba));
        self.adjust_histogram_cache.replace(Some((source, bins)));
        bins
    }

    /// Request analysis of the selected source from a shell with asynchronous blob storage.
    pub fn pending_adjust_histogram(&self) -> Option<color::AdjustHistogramSource> {
        if self.caps.media_bytes || !self.caps.edit || !self.board_visible() || crate::sync::read_only(self)
            || !self.adjust_popover_open()
        {
            return None;
        }
        let [id] = self.selection() else { return None };
        let item = self.board()?.get(id)?;
        if item.kind != Kind::Image || item.locked {
            return None;
        }
        let source = self.adjust_histogram_source(id)?;
        (!self.adjust_histogram_cache.borrow().as_ref().is_some_and(|(key, _)| *key == source)).then_some(source)
    }

    /// Analyze a blob supplied by the asynchronous shell if the selection still needs it.
    pub fn supply_adjust_histogram(&mut self, source: color::AdjustHistogramSource, bytes: &[u8]) -> bool {
        if self.pending_adjust_histogram().as_ref() != Some(&source) {
            return false;
        }
        let bins = decode_adjust_thumbnail(bytes, source.crop).map(|rgba| color::luminance_histogram(&rgba));
        self.adjust_histogram_cache.replace(Some((source, bins)));
        true
    }

    /// Identity of the most recent eyedropper request, while the white-point picker is armed.
    /// Generation of the latest pixel sample request: an async `Effect::PickPixel` read answers
    /// only while this is unchanged (a newer request or a synchronous sample makes it stale).
    pub fn pixel_sample_generation(&self) -> u64 {
        self.pixel_sample_generation
    }

    pub fn adjust_pick_generation(&self) -> Option<u64> {
        (self.adjust_pick && self.tool == Tool::Eyedropper).then_some(self.adjust_pick_generation)
    }

    /// Auto Levels for an image item's blob (same 1st/99th percentile rule as the UI button).
    pub fn image_adjust_auto_levels(&self, id: &str) -> Option<(f32, f32, f32)> {
        Some(color::auto_levels_from_histogram(&self.adjust_luminance_counts(id)?))
    }

    /// Live Adjust Color preview on the current selection for one slider/handle drag.
    ///
    /// Call on every `Value::Number`; the canvas re-renders through [`Effect::Items`] without pushing
    /// undo history. Call [`Core::commit_image_adjust`] once on `Value::Click` (pointer release).
    pub fn preview_image_adjust(&mut self, adjust: ImageAdjust) -> Vec<Effect> {
        let ids = self.selection.clone();
        self.preview_image_adjust_on(&ids, adjust)
    }

    /// [`Core::preview_image_adjust`] for explicit item IDs (multi-selection batch edits).
    pub fn preview_image_adjust_on(&mut self, ids: &[String], adjust: ImageAdjust) -> Vec<Effect> {
        if !self.caps.edit || sync::read_only(self) {
            return Vec::new();
        }
        let Some(board) = &mut self.board else { return Vec::new() };
        let mut nodes = Vec::new();
        for id in ids {
            let Some(node) = board.get(id) else { continue };
            if node.locked || !edit::is_compatible(node, &Edit::ImageAdjust(None)) {
                continue;
            }
            let mut next = node.clone();
            edit::apply(&mut next, &Edit::ImageAdjust(Some(adjust)));
            nodes.push(next);
        }
        if nodes.is_empty() {
            return Vec::new();
        }
        let changed = nodes.iter().map(|node| node.id.clone()).collect();
        board.preview(nodes);
        self.adjust_preview = true;
        vec![Effect::Items { changed, deleted: Vec::new() }, Effect::View]
    }

    /// Commit the live Adjust Color preview as one undo step (slider/handle release).
    pub fn commit_image_adjust(&mut self) -> Vec<Effect> {
        self.adjust_preview = false;
        let Some(board) = self.board.as_ref() else { return Vec::new() };
        let ids = board.preview_ids();
        if ids.is_empty() {
            return Vec::new();
        }
        let nodes: Vec<_> = ids.iter().filter_map(|id| board.get(id)).cloned().collect();
        let changed = nodes.iter().any(|node| board.committed(&node.id) != Some(node));
        if let Some(board) = &mut self.board {
            board.clear_preview();
        }
        if !changed {
            return Vec::new();
        }
        self.commit_board(Command::Put { items: nodes })
    }

    /// Auto Levels on every selected unlocked image, in one undo step.
    fn auto_levels_selected(&mut self) -> Vec<Effect> {
        if sync::read_only(self) {
            return vec![Effect::Error(i18n::tr("You can view this board but not edit it.").into_owned())];
        }
        let ids = self.selection.clone();
        let mut updated = Vec::new();
        for id in ids {
            let Some(base) = self.board.as_ref().and_then(|board| board.get(&id)).cloned() else { continue };
            if base.locked || !edit::is_compatible(&base, &Edit::ImageAdjust(None)) {
                continue;
            }
            let Some((black, mid, white)) = self.image_adjust_auto_levels(&id) else { continue };
            let mut next = base;
            let mut adjust = next.adjust.unwrap_or_default();
            (adjust.levels_black, adjust.levels_mid, adjust.levels_white) = (black, mid, white);
            next.adjust = Some(adjust.clamped()).filter(|adj| !adj.is_identity());
            updated.push(next);
        }
        if updated.is_empty() {
            return Vec::new();
        }
        self.commit_board(Command::Put { items: updated })
    }

    /// Clear every Adjust Color field on the selected images, in one undo step.
    fn reset_adjust_selected(&mut self) -> Vec<Effect> {
        if sync::read_only(self) {
            return vec![Effect::Error(i18n::tr("You can view this board but not edit it.").into_owned())];
        }
        let ids = self.selection.clone();
        let mut updated = Vec::new();
        for id in ids {
            let Some(next) = self.board.as_ref().and_then(|board| board.get(&id)) else { continue };
            if next.locked || !edit::is_compatible(next, &Edit::ImageAdjust(None)) || next.adjust.is_none() {
                continue;
            }
            let mut next = next.clone();
            next.adjust = None;
            updated.push(next);
        }
        if updated.is_empty() {
            return Vec::new();
        }
        self.commit_board(Command::Put { items: updated })
    }

    /// Start a screen pick and send its result to an existing colour control. Shells that lack a
    /// system picker can answer `ScreenColorUnavailable` to use the canvas instead.
    pub fn pick_screen_color_for_ui(&mut self, panel: ui::Panel, id: impl Into<String>) -> Vec<Effect> {
        if self.screen_color_busy() || (panel != ui::Panel::Settings && (!self.caps.edit || sync::read_only(self))) {
            return Vec::new();
        }
        self.popover = None;
        self.request_screen_color(Some((panel, id.into())))
    }

    fn screen_color_busy(&self) -> bool {
        self.screen_color_in_flight.is_some() || self.screen_color_pick.is_some()
    }

    fn request_screen_color(&mut self, target: Option<(ui::Panel, String)>) -> Vec<Effect> {
        if self.screen_color_busy() {
            return Vec::new();
        }
        self.screen_color_request = self.screen_color_request.wrapping_add(1);
        let request = self.screen_color_request;
        self.screen_color_in_flight = Some(request);
        self.screen_color_pick = Some(ScreenColorPick {
            request,
            target,
            selection: self.selection.clone(),
            board_id: self.board_id.clone(),
            previous_tool: self.tool,
            previous_dialog: self.dialog,
            fallback: false,
        });
        vec![Effect::PickScreenColor { request }, Effect::View]
    }

    fn finish_screen_color_pick(&mut self, request: u32, rgba: Option<[u8; 4]>) -> Vec<Effect> {
        if !self.screen_color_pick.as_ref().is_some_and(|pick| pick.request == request) {
            return Vec::new();
        }
        let pick = self.screen_color_pick.take().expect("checked above");
        self.screen_picker_available = !pick.fallback;
        if pick.target.is_some() && pick.fallback {
            self.tool = pick.previous_tool;
            self.dialog = pick.previous_dialog;
        }
        if self.selection != pick.selection || self.board_id != pick.board_id {
            if pick.target.is_none() {
                self.adjust_pick = false;
                self.tool = Tool::Select;
            }
            return vec![Effect::View];
        }
        let Some(rgba) = rgba.filter(|rgba| rgba[3] != 0) else {
            if pick.target.is_none() {
                self.adjust_pick = false;
                self.tool = Tool::Select;
            }
            return vec![Effect::View];
        };
        if let Some((panel, id)) = pick.target {
            let hex = format!("#{:02x}{:02x}{:02x}", rgba[0], rgba[1], rgba[2]);
            return panels::handle(self, panel, &id, ui::Value::Text(hex));
        }
        self.apply_pixel(rgba)
    }

    /// Arm the white-point eyedropper: the next sample sets Temperature/Tint.
    fn start_adjust_eyedropper(&mut self) -> Vec<Effect> {
        let available = self.board.as_ref().is_some_and(|board| {
            self.selection.iter().any(|id| {
                board.get(id).is_some_and(|node| {
                    !node.locked && edit::is_compatible(node, &Edit::ImageAdjust(None))
                })
            })
        });
        if !available || sync::read_only(self) || self.screen_color_busy() {
            return Vec::new();
        }
        let mut effects = self.cancel_gesture();
        self.adjust_pick = true;
        self.adjust_pick_generation = self.adjust_pick_generation.wrapping_add(1);
        self.tool = Tool::Eyedropper;
        effects.extend(self.request_screen_color(None));
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        effects
    }

    /// Apply a white-point sample to the selected image(s) as one undo step.
    fn apply_adjust_sample(&mut self, rgba: [u8; 4]) -> Vec<Effect> {
        if rgba[3] == 0 {
            return Vec::new();
        }
        self.adjust_pick = false;
        self.tool = Tool::Select;
        self.draw_session = false;
        let (temperature, tint) = color::white_balance_from_sample(rgba[0], rgba[1], rgba[2]);
        let ids = self.selection.clone();
        let mut updated = Vec::new();
        for id in ids {
            let Some(base) = self.board.as_ref().and_then(|board| board.get(&id)).cloned() else { continue };
            if base.locked || !edit::is_compatible(&base, &Edit::ImageAdjust(None)) {
                continue;
            }
            let mut next = base;
            let mut adjust = next.adjust.unwrap_or_default();
            (adjust.temperature, adjust.tint) = (temperature, tint);
            next.adjust = Some(adjust.clamped()).filter(|adj| !adj.is_identity());
            updated.push(next);
        }
        if updated.is_empty() {
            return vec![Effect::View];
        }
        let mut effects = self.commit_board(Command::Put { items: updated });
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        effects
    }

    fn finish_color_probe(&mut self) -> Vec<Effect> {
        self.color_probe_at = None;
        self.eyedropper_at = None;
        if let Some((rgb, _)) = self.color_probe.take() {
            self.eyedropper_mode = 0;
            self.color_probe_commit_pending = false;
            self.copy_sampled_color(rgb)
        } else if self.eyedropper_mode == 3 {
            // Async pixel sample (web first-press cache miss) still in flight: copy once it arrives.
            self.color_probe_commit_pending = true;
            Vec::new()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn copy_sampled_color(&self, rgb: [u8; 3]) -> Vec<Effect> {
        let hex = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
        let display = hex.to_ascii_uppercase();
        vec![
            Effect::Copy(hex),
            Effect::Notice(i18n::trf("Copied {color}", &[("color", &display)])),
            Effect::View,
        ]
    }

    fn point_outside_viewport(&self, screen: [f64; 2]) -> bool {
        let [vx, vy, vw, vh] = self.viewport;
        vw > 0.0
            && vh > 0.0
            && (screen[0] < vx || screen[1] < vy || screen[0] >= vx + vw || screen[1] >= vy + vh)
    }

    fn pick_pixel_at(&mut self, screen: [f64; 2]) -> Vec<Effect> {
        self.pixel_sample_generation = self.pixel_sample_generation.wrapping_add(1);
        let Some(board) = &self.board else { return Vec::new() };
        if self.eyedropper_mode == 3
            && !self.adjust_pick
            && self.caps.windows
            && self.point_outside_viewport(screen)
        {
            // Drop the last inside sample: if the screen cannot be read (no permission), releasing must
            // not copy a stale canvas colour.
            self.color_probe = None;
            return vec![Effect::SampleScreenPixel(screen)];
        }
        let cam = self.shown_camera();
        let world = cam.to_world(screen);
        self.eyedropper_at = Some(world);
        let shown: Vec<_> = board.items().into_iter().filter(|node| self.modes.shows(node)).map(|node| text::on_screen(node, cam.zoom)).collect();
        let items: Vec<&ref_editor::Node> = shown.iter().map(|n| n.as_ref()).collect();
        if let Some(idx) = select::hit_at(&items, world, cam.zoom) {
            let item = items[idx];
            if matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video)
                && let Some(asset) = item.asset.clone()
            {
                if self.adjust_pick {
                    self.adjust_pick_generation = self.adjust_pick_generation.wrapping_add(1);
                }
                let uv = eyedropper_uv(item, world);
                return vec![Effect::PickPixel { asset, uv }];
            }
            if let Some(rgba) = sample_node_color(item) {
                return self.apply_pixel(rgba);
            }
        }
        let bg = self.canvas_style().void_color;
        self.apply_pixel([
            ((bg >> 24) & 255) as u8,
            ((bg >> 16) & 255) as u8,
            ((bg >> 8) & 255) as u8,
            255,
        ])
    }

    fn apply_pixel(&mut self, rgba: [u8; 4]) -> Vec<Effect> {
        if self.screen_color_pick.as_ref().is_some_and(|pick| pick.target.is_some()) {
            if rgba[3] == 0 {
                return Vec::new();
            }
            let request = self.screen_color_pick.as_ref().unwrap().request;
            return self.finish_screen_color_pick(request, Some(rgba));
        }
        if rgba[3] != 0 && self.screen_color_pick.as_ref().is_some_and(|pick| pick.target.is_none()) {
            self.screen_color_pick = None;
        }
        if self.adjust_pick {
            return self.apply_adjust_sample(rgba);
        }
        if self.eyedropper_mode == 3 {
            let rgb = [rgba[0], rgba[1], rgba[2]];
            if self.color_probe_commit_pending {
                self.color_probe_commit_pending = false;
                self.eyedropper_mode = 0;
                self.eyedropper_at = None;
                self.color_probe = None;
                self.color_probe_at = None;
                return self.copy_sampled_color(rgb);
            }
            if self.gesture.is_color_probe() {
                let at = self.color_probe_at.or(self.last_pointer).unwrap_or([0.0, 0.0]);
                self.color_probe = Some((rgb, at));
                return vec![Effect::View];
            }
            self.eyedropper_mode = 0;
            return Vec::new();
        }
        let hex = format!("#{:02x}{:02x}{:02x}", rgba[0], rgba[1], rgba[2]);
        let display = hex.to_ascii_uppercase();
        let at = self.eyedropper_at.take();
        let mode = std::mem::take(&mut self.eyedropper_mode);
        if mode == 0 {
            return vec![Effect::Copy(hex), Effect::Notice(i18n::trf("Copied {color}", &[("color", &display)])), Effect::View];
        }
        if mode == 1 && !sync::read_only(self) {
            return self.drop_color_chip(at, hex, display);
        }
        self.tool = Tool::Select;
        self.draw_session = false;
        let Some(board) = &self.board else {
            return vec![Effect::Copy(hex), Effect::Notice(i18n::trf("Copied {color}", &[("color", &display)])), Effect::View];
        };

        let selected: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| board.get(id).cloned())
            .collect();

        if !selected.is_empty() {
            let mut updated = Vec::new();
            let mut had_colorable = false;
            for item in &selected {
                let Some(target) = eyedropper_target(item.kind) else { continue };
                had_colorable = true;
                if item.locked {
                    continue;
                }
                let mut next = item.clone();
                edit::apply_color_target(&mut next, target, hex.clone());
                if matches!(next.kind, Kind::Text | Kind::Note) {
                    text::fit_centered(&mut next);
                }
                updated.push(next);
            }
            if !updated.is_empty() {
                let mut effects = self.commit_board(Command::Put { items: updated });
                effects.push(Effect::Copy(hex));
                if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
                    effects.push(Effect::Notice(i18n::trf("Picked {color}", &[("color", &display)])));
                }
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                return effects;
            }
            if had_colorable {
                return vec![
                    Effect::Copy(hex),
                    Effect::Notice(i18n::trf("Copied {color} (selection is locked)", &[("color", &display)])),
                    Effect::View,
                ];
            }
        }

        if sync::read_only(self) {
            return vec![
                Effect::Copy(hex),
                Effect::Notice(i18n::trf("Copied {color}", &[("color", &display)])),
                Effect::View,
            ];
        }

        let cam = self.shown_camera();
        let pos = at.unwrap_or_else(|| cam.to_world(self.viewport_center()));
        let (swatch, new_id) = {
            let Some(board) = &mut self.board else { return Vec::new() };
            let max_z = board.items().iter().map(|item| item.z).max_by(f64::total_cmp).unwrap_or(0.);
            let Some(mut item) = tool::place(Tool::Swatch, pos, cam.zoom, 0) else {
                return Vec::new();
            };
            item.id = board.new_id();
            item.z = max_z + 1.;
            item.fill = hex.clone();
            item.name = display.clone();
            let id = item.id.clone();
            (item, id)
        };
        let mut effects = self.commit_board(Command::Put { items: vec![swatch] });
        if effects.iter().any(|e| matches!(e, Effect::Items { .. })) {
            self.selection = vec![new_id];
            if !effects.contains(&Effect::Selection) {
                effects.push(Effect::Selection);
            }
        }
        effects.push(Effect::Copy(hex));
        effects.push(Effect::Notice(i18n::trf("Picked {color}", &[("color", &display)])));
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        effects
    }

    /// Drop a colour chip labelled with its hex next to the sampled point (one undo step); the eyedropper stays active.
    fn drop_color_chip(&mut self, at: Option<[f64; 2]>, hex: String, display: String) -> Vec<Effect> {
        let cam = self.shown_camera();
        let pos = at.unwrap_or_else(|| cam.to_world(self.viewport_center()));
        let chip = {
            let Some(board) = &mut self.board else { return Vec::new() };
            let max_z = board.items().iter().map(|item| item.z).max_by(f64::total_cmp).unwrap_or(0.);
            let Some(mut item) = tool::place(Tool::Chip, pos, cam.zoom, 0) else { return Vec::new() };
            // Sit beside the cursor rather than centred under it.
            item.x = pos[0] + 12. / cam.zoom;
            item.y = pos[1] + 12. / cam.zoom;
            item.id = board.new_id();
            item.z = max_z + 1.;
            item.fill = hex.clone();
            item.text = display.clone();
            let lum = u32::from_str_radix(&hex[1..], 16).map_or(0., |v| {
                0.299 * ((v >> 16) & 255) as f64 + 0.587 * ((v >> 8) & 255) as f64 + 0.114 * (v & 255) as f64
            });
            item.text_color = Some(if lum > 150. { "#202936" } else { "#ffffff" }.into());
            item
        };
        let id = chip.id.clone();
        let mut effects = self.commit_board(Command::Put { items: vec![chip] });
        if effects.iter().any(|e| matches!(e, Effect::Items { .. })) {
            self.selection = vec![id];
            if !effects.contains(&Effect::Selection) { effects.push(Effect::Selection); }
        }
        effects.push(Effect::Copy(hex));
        effects.push(Effect::Notice(i18n::trf("Copied {color}", &[("color", &display)])));
        if !effects.contains(&Effect::View) { effects.push(Effect::View); }
        effects
    }

    fn step_z(&mut self, forward: bool) -> Vec<Effect> {
        let Some(board) = &self.board else { return Vec::new() };
        let mut selected: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| board.get(id).cloned())
            .filter(|item| !item.locked)
            .collect();
        if selected.is_empty() {
            return Vec::new();
        }
        let mut ordered: Vec<_> = board.items().into_iter().cloned().collect();
        ordered.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
        let sel_ids: Vec<_> = selected.iter().map(|i| i.id.clone()).collect();
        let next_z = if forward {
            let max_sel = selected.iter().map(|i| i.z).max_by(f64::total_cmp).unwrap_or(0.);
            ordered
                .iter()
                .find(|i| !sel_ids.contains(&i.id) && i.z > max_sel)
                .map(|i| i.z + 0.5)
                .unwrap_or(max_sel + 1.)
        } else {
            let min_sel = selected.iter().map(|i| i.z).min_by(f64::total_cmp).unwrap_or(0.);
            ordered
                .iter()
                .rev()
                .find(|i| !sel_ids.contains(&i.id) && i.z < min_sel)
                .map(|i| i.z - 0.5)
                .unwrap_or(min_sel - 1.)
        };
        selected.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
        for (idx, item) in selected.iter_mut().enumerate() {
            item.z = next_z + idx as f64 * 0.01;
        }
        self.commit_board(Command::Put { items: selected })
    }

    /// Close the Properties inspector when nothing is selected so it cannot stay invisibly open.
    pub(crate) fn close_properties_if_unselected(&mut self) -> bool {
        if self.selection.is_empty() && self.dialog == Some(ui::Panel::Properties) {
            self.dialog = None;
            true
        } else {
            false
        }
    }

    fn zoom_to(&mut self, next_zoom: f64) -> Vec<Effect> {
        sync::stop_following(self);
        let cam = self.shown_camera();
        let settled = self.focus.settle();
        let next = cam.zoom_at(self.viewport_center(), next_zoom);
        if next != self.camera || settled {
            self.camera = next;
            vec![Effect::View]
        } else {
            Vec::new()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointerPhase {
    Down,
    Move,
    Up,
    Hold,
}

/// Decode image bytes to straight-alpha RGBA, crop to the item's normalized crop and downsample to
/// at most 256 px on the long edge (histograms and Auto Levels only need a thumbnail).
fn decode_adjust_thumbnail(bytes: &[u8], crop: Option<[f64; 4]>) -> Option<Vec<u8>> {
    let image = ref_pur::probe::load(bytes).ok()?.to_rgba8();
    let image = match crop.filter(|c| c.iter().all(|v| v.is_finite())) {
        Some([x, y, width, height]) => {
            let (iw, ih) = (image.width() as f64, image.height() as f64);
            let x0 = (x * iw).floor().clamp(0.0, (iw - 1.0).max(0.0)) as u32;
            let y0 = (y * ih).floor().clamp(0.0, (ih - 1.0).max(0.0)) as u32;
            let w = (width * iw).round().clamp(1.0, iw - x0 as f64) as u32;
            let h = (height * ih).round().clamp(1.0, ih - y0 as f64) as u32;
            image::imageops::crop_imm(&image, x0, y0, w, h).to_image()
        }
        None => image,
    };
    let image = if image.width().max(image.height()) > 256 {
        let scale = 256.0 / image.width().max(image.height()) as f64;
        let width = ((image.width() as f64 * scale).round() as u32).max(1);
        let height = ((image.height() as f64 * scale).round() as u32).max(1);
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    Some(image.into_raw())
}

/// Compute normalized top-left `[u, v]` image coordinates for a world point, undoing rotation, mirror, and crop.
pub fn eyedropper_uv(item: &ref_editor::Node, world: [f64; 2]) -> [f64; 2] {
    let (cx, cy) = (item.x + item.width / 2., item.y + item.height / 2.);
    let (sin, cos) = (-item.rotation.to_radians()).sin_cos();
    let (dx, dy) = (world[0] - cx, world[1] - cy);
    let mut u = (dx * cos - dy * sin) / item.width.max(1.) + 0.5;
    let mut v = (dx * sin + dy * cos) / item.height.max(1.) + 0.5;
    if item.flip_x { u = 1. - u; }
    if item.flip_y { v = 1. - v; }
    if let Some([x, y, w, h]) = item.crop {
        u = x + u * w;
        v = y + v * h;
    }
    [u.clamp(0., 1.), v.clamp(0., 1.)]
}

/// Whether a gesture step does more than move the camera: a pan or pinch is a view change, so it neither
/// recedes the chrome nor flips the top bar to "Saving…" (Beta 9 report: Share button flicker while panning).
/// Tools that keep a PureRef-style draw session alive (Draw-scope keys apply while one is active).
fn is_draw_tool(tool: Tool) -> bool {
    matches!(tool, Tool::Draw | Tool::Rectangle | Tool::Ellipse)
}

fn hud_near_pointer(at: [f64; 2], viewport: [f64; 4]) -> [f64; 2] {
    let mut x = at[0];
    let mut y = at[1] + 20.0;
    if viewport[2] > 0.0 && viewport[3] > 0.0 {
        let min_x = viewport[0] + 64.0;
        let max_x = (viewport[0] + viewport[2] - 64.0).max(min_x);
        x = x.clamp(min_x, max_x);
        if y + 32.0 > viewport[1] + viewport[3] {
            y = (at[1] - 36.0).max(viewport[1] + 8.0);
        }
    }
    [x, y]
}

fn beyond_camera(outcomes: &[Outcome]) -> bool {
    outcomes
        .iter()
        .any(|o| !matches!(o, Outcome::Camera(_) | Outcome::PickPixel(_, 3) | Outcome::FinishColorProbe))
}

fn eyedropper_target(kind: Kind) -> Option<edit::ColorTarget> {
    match kind {
        Kind::Path | Kind::Connector => Some(edit::ColorTarget::StrokeColor),
        Kind::Text => Some(edit::ColorTarget::TextColor),
        Kind::Note => Some(edit::ColorTarget::BoxFill),
        Kind::Swatch => Some(edit::ColorTarget::SwatchFill),
        Kind::Table => Some(edit::ColorTarget::TableFill),
        Kind::Rectangle | Kind::Ellipse | Kind::Chip | Kind::Frame | Kind::Page => {
            Some(edit::ColorTarget::ShapeFill)
        }
        Kind::Image | Kind::Gif | Kind::Video | Kind::Embed | Kind::Sticker => None,
    }
}

fn sample_node_color(item: &ref_editor::Node) -> Option<[u8; 4]> {
    let hex = match item.kind {
        Kind::Path | Kind::Connector => item.stroke.as_str(),
        Kind::Text => {
            if item.text_color.is_some() && item.fill != "transparent" {
                item.fill.as_str()
            } else {
                item.text_color.as_deref().unwrap_or(item.fill.as_str())
            }
        }
        _ => {
            if item.fill != "transparent" && !item.fill.is_empty() {
                item.fill.as_str()
            } else {
                item.stroke.as_str()
            }
        }
    };
    let rgba = theme::parse_hex_rgba(hex)?;
    let a = (rgba & 255) as u8;
    if a == 0 {
        return None;
    }
    Some([
        ((rgba >> 24) & 255) as u8,
        ((rgba >> 16) & 255) as u8,
        ((rgba >> 8) & 255) as u8,
        a,
    ])
}

/// ID reserved for the stroke being drawn (carried in the create preview's `name`).
fn create_preview_seed(board: &doc::Board) -> Option<String> {
    board
        .preview_nodes()
        .find(|n| n.id == gesture::PREVIEW_CREATE_ID)
        .map(|n| n.name.clone())
        .filter(|name| !name.is_empty())
}

fn fit_text_nodes(nodes: &mut [ref_editor::Node]) {
    for node in nodes {
        if matches!(node.kind, Kind::Text | Kind::Note) {
            text::fit(node);
        }
    }
}

fn resolve_item_for_view<'a>(
    board: &'a Board,
    item: &'a ref_editor::Node,
    zoom: f64,
) -> std::borrow::Cow<'a, ref_editor::Node> {
    if item.kind == Kind::Connector && (item.start_binding.is_some() || item.end_binding.is_some()) {
        let from = item
            .start_binding
            .as_deref()
            .and_then(|id| board.get(id))
            .map(|n| text::on_screen(n, zoom));
        let to = item
            .end_binding
            .as_deref()
            .and_then(|id| board.get(id))
            .map(|n| text::on_screen(n, zoom));
        let gap = markup::connector_gap(zoom);
        return std::borrow::Cow::Owned(markup::resolve_connector_node(
            item,
            from.as_deref(),
            to.as_deref(),
            gap,
        ));
    }
    text::on_screen(item, zoom)
}

fn connector_target_changed(old: &ref_editor::Node, next: &ref_editor::Node) -> bool {
    old.x != next.x
        || old.y != next.y
        || old.width != next.width
        || old.height != next.height
        || old.rotation != next.rotation
        || old.flip_x != next.flip_x
        || old.flip_y != next.flip_y
        || old.stroke_width != next.stroke_width
        || old.stroke != next.stroke
        || old.kind != next.kind
        || old.shape != next.shape
        || old.rounded != next.rounded
        || old.corner_radius != next.corner_radius
        || old.shape_points != next.shape_points
        || old.shape_ratio != next.shape_ratio
        || old.tail != next.tail
        || old.keep_screen_size != next.keep_screen_size
        || old.text_scale != next.text_scale
}

/// Add every connector bound to a changed item, recomputing its clipped outline-to-outline
/// endpoints and bounding box so rendering, hit-testing, and export stay in sync.
pub(crate) fn follow_connectors_at(board: &Board, nodes: &mut Vec<ref_editor::Node>, zoom: f64) {
    let changed_ids: std::collections::HashSet<String> = nodes
        .iter()
        .filter(|next| next.kind != Kind::Connector)
        .filter(|next| {
            board
                .committed(&next.id)
                .is_none_or(|old| connector_target_changed(old, next))
        })
        .map(|next| next.id.clone())
        .collect();
    if changed_ids.is_empty() {
        return;
    }
    let updated_by_id: BTreeMap<String, ref_editor::Node> = nodes
        .iter()
        .filter(|n| n.kind != Kind::Connector)
        .map(|n| (n.id.clone(), n.clone()))
        .collect();
    let lookup = |id: &str| -> Option<std::borrow::Cow<'_, ref_editor::Node>> {
        if let Some(n) = updated_by_id.get(id) {
            Some(std::borrow::Cow::Owned(text::on_screen(n, zoom).into_owned()))
        } else {
            board.get(id).map(|n| text::on_screen(n, zoom))
        }
    };
    let gap = markup::connector_gap(zoom);
    // Re-resolve any bound connector already included in `nodes` (e.g. carried inside a frame).
    for node in nodes.iter_mut() {
        if node.kind == Kind::Connector
            && (node.start_binding.as_deref().is_some_and(|id| changed_ids.contains(id))
                || node.end_binding.as_deref().is_some_and(|id| changed_ids.contains(id)))
        {
            let from = node.start_binding.as_deref().and_then(&lookup);
            let to = node.end_binding.as_deref().and_then(&lookup);
            *node = markup::resolve_connector_node(node, from.as_deref(), to.as_deref(), gap);
        }
    }
    let mut additions = Vec::new();
    for item in board.items() {
        if item.kind != Kind::Connector || nodes.iter().any(|n| n.id == item.id) {
            continue;
        }
        let Some(base) = board.committed(&item.id) else { continue };
        let affects_start = base.start_binding.as_deref().is_some_and(|id| changed_ids.contains(id));
        let affects_end = base.end_binding.as_deref().is_some_and(|id| changed_ids.contains(id));
        if affects_start || affects_end {
            let from = base.start_binding.as_deref().and_then(&lookup);
            let to = base.end_binding.as_deref().and_then(&lookup);
            additions.push(markup::resolve_connector_node(base, from.as_deref(), to.as_deref(), gap));
        }
    }
    nodes.extend(additions);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct MemoryStore(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);

    impl Store for MemoryStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.borrow().get(name).cloned()
        }

        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.borrow_mut().insert(name.into(), bytes.into());
            Ok(())
        }
    }

    #[test]
    fn desktop_texture_budget_honors_saved_preferences_above_the_automatic_budget() {
        for (saved, ram_mib, expected_mib) in [
            (None, 0, 1024),
            (None, 2048, 1024),
            (Some(128), 8192, 2048),
            (Some(256), 8192, 2048),
            (None, 32768, 4096),
            (Some(384), 8192, 2048),
            (Some(2048), 16384, 4096),
            (Some(1536), 4096, 1536),
            (Some(i64::MAX), 8192, 4096),
        ] {
            let saved = saved.map(settings::Value::Int);
            assert_eq!(desktop_texture_budget(saved.as_ref(), ram_mib * TEXTURE_MIB), expected_mib * TEXTURE_MIB);
        }
    }

    #[test]
    fn online_saving_migration_flips_lan_once_and_respects_web_capabilities() {
        let store = MemoryStore::default();
        store.write("studio-sync.json", b"{}").unwrap();
        let mut core = Core::new(Box::new(store.clone()), 1);
        assert!(sync::internet_mode(&core), "an old sync file alone does not turn off Internet");
        assert!(store.read("settings.json").is_none());

        store.write("settings.json", br#"{"syncConnection":"lan"}"#).unwrap();
        let mut core = Core::new(Box::new(store.clone()), 1);
        let mut other_tab = Core::new(Box::new(store.clone()), 1);
        core.set_capabilities(Capabilities::all());
        core.set_device(Box::new(NoDevice));
        assert!(sync::internet_mode(&core));
        assert_eq!(core.sync.toasts.items.len(), 1);
        assert!(core.sync.toasts.items[0].title.starts_with("Your boards now save online."));
        assert_eq!(core.settings.get("onlineSavingMigrated"), Some(&settings::Value::Bool(true)));
        let notice = core.sync.toasts.items[0].id;
        panels::toasts::handle(&mut core, &format!("toasts:item:{notice}:action"), ui::Value::Click);
        assert!(core.panel(ui::Panel::Settings).unwrap().find("setting:syncConnection").is_none());
        other_tab.set_capabilities(Capabilities::all());
        other_tab.set_device(Box::new(NoDevice));
        assert!(sync::internet_mode(&other_tab) && other_tab.sync.toasts.items.is_empty());
        settings::save_key(&*core.store, &mut core.settings, "syncConnection", settings::Value::Text("lan".into())).unwrap();
        let mut restart = Core::new(Box::new(store.clone()), 1);
        restart.set_capabilities(Capabilities::all());
        restart.set_device(Box::new(NoDevice));
        assert!(!sync::internet_mode(&restart));
        assert!(restart.sync.toasts.items.is_empty());

        store.write("settings.json", br#"{"syncConnection":"lan"}"#).unwrap();
        let mut web = Core::new(Box::new(store), 1);
        web.set_capabilities(Capabilities::web_editor());
        web.set_device(Box::new(NoDevice));
        assert!(!sync::internet_mode(&web));
        assert_ne!(web.settings.get("onlineSavingMigrated"), Some(&settings::Value::Bool(true)));
        assert!(!String::from_utf8(web.store.read("settings.json").unwrap()).unwrap().contains("onlineSavingMigrated"));
        assert!(web.sync.toasts.items.is_empty());
    }

    fn item(id: &str, kind: ref_editor::Kind, x: f64, y: f64) -> ref_editor::Node {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": kind, "x": x, "y": y, "width": 200, "height": 100,
            "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "",
            "fill": "#fff0b3", "stroke": "#2458d3", "strokeWidth": 0, "text": "Hi",
            "fontSize": 22, "points": [], "asset": null, "url": null, "comment": ""
        }))
        .unwrap()
    }

    fn pointer(at: [f64; 2]) -> gesture::Pointer {
        gesture::Pointer {
            at,
            button: gesture::Button::Left,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks: 1,
            space: false, held: None,
            pressure: None,
        }
    }

    #[test]
    fn dispatch_key_performs_action() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let state = action::State { has_selection: true, is_text: true, ..Default::default() };
        assert_eq!(
            core.dispatch(Event::Key(keys::parse("enter").unwrap()), &state),
            vec![Effect::Perform(action::Action::EditText)],
        );
    }

    #[test]
    fn run_disabled_action_does_nothing() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        assert!(core.dispatch(Event::Run(action::Action::Delete), &Default::default()).is_empty());
    }

    #[test]
    fn set_saves_settings() {
        let store = MemoryStore::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        assert_eq!(
            core.dispatch(Event::Set("snap".into(), settings::Value::Bool(true)), &Default::default()),
            vec![Effect::SettingsChanged],
        );
        let bytes = store.read("settings.json").unwrap();
        let saved = settings::Settings::from_json(std::str::from_utf8(&bytes).unwrap());
        assert_eq!(saved.get("snap"), Some(&settings::Value::Bool(true)));
        let invalid = Event::Set("grid".into(), settings::Value::Text("hex".into()));
        assert_eq!(core.dispatch(invalid, &Default::default()), vec![Effect::Error("Invalid".into())]);
        assert_eq!(store.read("settings.json"), Some(bytes));
        let empty_store = MemoryStore::default();
        let mut core = Core::new(Box::new(empty_store.clone()), 1);
        let invalid = Event::Set("grid".into(), settings::Value::Text("hex".into()));
        assert_eq!(core.dispatch(invalid, &Default::default()), vec![Effect::Error("Invalid".into())]);
        assert!(empty_store.0.borrow().is_empty());
    }

    #[test]
    fn set_retry_after_a_failed_write_persists_the_requested_value() {
        use crate::library::tests::Memory;
        let store = Memory::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        assert_eq!(
            core.dispatch(Event::Set("theme".into(), settings::Value::Text("light".into())), &Default::default()),
            vec![Effect::SettingsChanged],
        );
        // The write fails after memory was updated: the caller sees the error and retries the value.
        store.fail.set(true);
        let failed = core.dispatch(
            Event::Set("accentColor".into(), settings::Value::Text("#ff5500".into())),
            &Default::default(),
        );
        assert!(
            matches!(failed.as_slice(), [Effect::Error(message)] if message.contains("Could not save settings")),
            "{failed:?}",
        );
        store.fail.set(false);
        let retried = core.dispatch(
            Event::Set("accentColor".into(), settings::Value::Text("#ff5500".into())),
            &Default::default(),
        );
        assert!(retried.contains(&Effect::SettingsChanged), "{retried:?}");
        let saved = settings::Settings::from_json(
            std::str::from_utf8(&store.read("settings.json").unwrap()).unwrap(),
        );
        assert_eq!(
            saved.get("accentColor"),
            Some(&settings::Value::Text("#ff5500".into())),
            "the retry must write the requested value, not discard it as an empty diff",
        );
        assert_eq!(saved.get("theme"), Some(&settings::Value::Text("light".into())));
        assert_eq!(core.settings().get("accentColor"), Some(&settings::Value::Text("#ff5500".into())));
    }

    #[test]
    fn move_is_one_undo_step() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![item("r1", ref_editor::Kind::Rectangle, 100., 100.)], 1)
            .unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
        assert!(!core.working());
        for at in [[160., 155.], [180., 165.], [210., 180.]] {
            let state = core.ui_state(false, false);
            core.dispatch(Event::PointerMove(pointer(at)), &state);
            assert!(core.working());
            assert!(!core.board().unwrap().can_undo());
        }
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerUp(pointer([210., 180.])), &state);
        assert!(!core.working());
        let moved = core.board().unwrap().get("r1").unwrap();
        assert_eq!((moved.x, moved.y), (160., 130.));
        assert!(core.board().unwrap().can_undo());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Undo), &state);
        let restored = core.board().unwrap().get("r1").unwrap();
        assert_eq!((restored.x, restored.y), (100., 100.));
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn camera_changes_do_not_touch_history() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![item("r1", ref_editor::Kind::Rectangle, 100., 100.)], 1)
            .unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let mut down = pointer([200., 200.]);
        down.button = gesture::Button::Middle;
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(down), &state);
        core.dispatch(Event::PointerMove(pointer([260., 240.])), &state);
        core.dispatch(Event::PointerUp(pointer([260., 240.])), &state);
        assert_eq!(core.camera(), camera::Camera { x: 60., y: 40., zoom: 1., flip_x: false });
        assert!(!core.board().unwrap().can_undo());

        let wheel = gesture::Wheel { at: [300., 200.], dx: 0., dy: -100., ctrl: false, shift: false, alt: false, lines: false, precise: false };
        core.dispatch(Event::Wheel(wheel), &state);
        assert!(core.camera().zoom > 1.0);
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn delete_then_undo_by_keys() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![item("a", ref_editor::Kind::Rectangle, 10., 20.)], 1)
            .unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("mod+a").unwrap()), &state);
        assert_eq!(core.selection(), &["a".to_string()]);

        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("mod+d").unwrap()), &state);
        assert_eq!(core.board().unwrap().items().len(), 2);
        let dup_id = core.selection()[0].clone();
        assert_ne!(dup_id, "a");
        let dup_pos = {
            let dup = core.board().unwrap().get(&dup_id).unwrap();
            (dup.x, dup.y)
        };

        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("backspace").unwrap()), &state);
        assert_eq!(core.board().unwrap().items().len(), 1);
        assert!(core.board().unwrap().get(&dup_id).is_none());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("mod+z").unwrap()), &state);
        assert_eq!(core.board().unwrap().items().len(), 2);
        let restored = core.board().unwrap().get(&dup_id).unwrap();
        assert_eq!((restored.x, restored.y), dup_pos);
    }

    #[test]
    fn text_event_refits_and_commits() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut note = tool::place(tool::Tool::Note, [200., 200.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "Short".into();
        text::fit(&mut note);
        let before_height = note.height;

        let board = doc::Board::from_items("Board", vec![note], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let next = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6\nLine 7\nLine 8".to_string();
        let state = core.ui_state(false, true);
        let effects = core.dispatch(Event::Text("n1".into(), next.clone()), &state);
        assert_eq!(effects, vec![Effect::Items { changed: vec!["n1".into()], deleted: Vec::new() }]);

        let updated = core.board().unwrap().get("n1").unwrap();
        assert_eq!(updated.text, next);
        assert!(updated.height > before_height);
        assert!(core.board().unwrap().can_undo());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Undo), &state);
        let undone = core.board().unwrap().get("n1").unwrap();
        assert_eq!(undone.text, "Short");
        assert_eq!(undone.height, before_height);
    }

    #[test]
    fn typing_is_one_undo_step() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut note = tool::place(tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "Hi".into();
        let board = doc::Board::from_items("Board", vec![note], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let editing = core.ui_state(false, true);
        core.dispatch(Event::TextStart, &editing);
        for text in ["Hi t", "Hi th", "Hi there"] {
            core.dispatch(Event::Text("n1".into(), text.into()), &editing);
        }
        core.dispatch(Event::TextEnd, &editing);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("n1").unwrap().text, "Hi");
    }

    #[test]
    fn primary_b_i_u_style_the_selected_text_while_editing() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        core.set_platform(Platform::Mac);
        let mut note = tool::place(tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "Hello world".into();
        let board = doc::Board::from_items("Board", vec![note], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["n1".into()];
        let editing = core.ui_state(false, true);
        core.dispatch(Event::TextStart, &editing);
        core.dispatch(Event::TextSelection(6..11), &editing);
        let key = |k: &str, cmd: bool, ctrl: bool| keys::Chord { key: k.into(), cmd, ctrl, alt: false, shift: false };
        assert!(!core.dispatch(Event::TextKey(key("b", true, false)), &editing).is_empty());
        core.dispatch(Event::TextKey(key("u", true, false)), &editing);
        assert!(core.dispatch(Event::TextKey(key("i", false, true)), &editing).is_empty(), "Ctrl is not primary on a Mac");
        let runs = core.board().unwrap().get("n1").unwrap().text_format.clone().unwrap().runs;
        assert_eq!(runs.iter().map(|r| (r.len, r.bold, r.underline, r.italic)).collect::<Vec<_>>(),
            vec![(6, false, false, false), (5, true, true, false)]);
        // Pressing it again turns bold off for the same characters.
        core.dispatch(Event::TextKey(key("b", true, false)), &editing);
        assert!(!core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().runs[1].bold);
        core.dispatch(Event::TextEnd, &editing);
    }

    fn panel_ids(node: &ui::Node, output: &mut Vec<String>) {
        output.push(node.id.clone());
        for child in &node.children {
            panel_ids(child, output);
        }
        if let ui::Widget::Popover { trigger, .. } = &node.widget {
            panel_ids(trigger, output);
        }
    }

    fn panel_ids_from(node: &ui::Node) -> Vec<String> {
        let mut output = Vec::new();
        panel_ids(node, &mut output);
        output
    }

    fn panel_test_core() -> Core {
        let mut item = tool::place(tool::Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        item.id = "rectangle".into();
        let board = doc::Board::from_items("Board", vec![item], 1).unwrap();
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["rectangle".into()];
        core
    }

    #[test]
    fn invalid_setting_shows_error() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        core.dialog = Some(ui::Panel::Settings);
        core.dispatch(
            Event::Ui(ui::Panel::Settings, "settings:nav".into(), ui::Value::Text("profile".into())),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(
                ui::Panel::Settings,
                "setting:displayName".into(),
                ui::Value::Text("a".repeat(41)),
            ),
            &Default::default(),
        );
        let tree = core.panel(ui::Panel::Settings).unwrap();
        assert!(matches!(
            &tree.find("setting:displayName").unwrap().widget,
            ui::Widget::Field { value, error, .. }
                if value == &"a".repeat(41) && error == "Use at most 40 characters"
        ));
    }

    #[test]
    fn ui_event_sets_setting() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        core.dialog = Some(ui::Panel::Settings);
        core.dispatch(
            Event::Ui(
                ui::Panel::Settings,
                "setting:snap".into(),
                ui::Value::Bool(true),
            ),
            &Default::default(),
        );
        assert_eq!(core.settings().get("snap"), Some(&settings::Value::Bool(true)));
    }

    #[test]
    fn escape_order() {
        let mut core = panel_test_core();
        core.popover = Some("sel:more:popover".into());
        core.dialog = Some(ui::Panel::Settings);

        let state = core.ui_state(true, false);
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &state);
        assert!(core.popover.is_none());
        assert!(core.dialog.is_some());
        assert_eq!(core.selection(), &["rectangle".to_string()]);

        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &state);
        assert!(core.dialog.is_none());
        assert_eq!(core.selection(), &["rectangle".to_string()]);

        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &state);
        assert!(core.selection().is_empty());
    }

    #[test]
    fn menu_disables_like_actions() {
        let core = Core::new(Box::new(MemoryStore::default()), 1);
        let tree = core.panel(ui::Panel::MainMenu).unwrap();
        for child in &tree.children {
            let ui::Widget::Button { label, disabled, .. } = &child.widget else {
                continue;
            };
            if matches!(
                label.as_str(),
                "Duplicate" | "Bring to front" | "Send to back" | "Delete"
            ) {
                assert!(*disabled, "{label}");
            }
        }
    }

    #[test]
    fn ids_are_stable() {
        let mut settings_core = Core::new(Box::new(MemoryStore::default()), 1);
        settings_core.dialog = Some(ui::Panel::Settings);
        let settings_first = panel_ids_from(&settings_core.panel(ui::Panel::Settings).unwrap());
        let settings_second = panel_ids_from(&settings_core.panel(ui::Panel::Settings).unwrap());
        assert_eq!(settings_first, settings_second);

        let selection_core = panel_test_core();
        let selection_first = panel_ids_from(&selection_core.panel(ui::Panel::Selection).unwrap());
        let selection_second = panel_ids_from(&selection_core.panel(ui::Panel::Selection).unwrap());
        assert_eq!(selection_first, selection_second);
    }

    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    fn extract_svg_literals(source: &str) -> Vec<String> {
        let mut found = Vec::new();
        for line in source.lines() {
            let code = line.split("//").next().unwrap_or("");
            let bytes = code.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    let start = i + 1;
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == b'"' {
                            let lit = &code[start..i];
                            if lit.ends_with(".svg") && lit.len() > 4 {
                                found.push(lit.to_owned());
                            }
                            break;
                        }
                        i += 1;
                    }
                }
                i += 1;
            }
        }
        found
    }

    #[test]
    fn rotate_snaps_15() {
        let node = item("r", ref_editor::Kind::Rectangle, 0., 0.);
        assert_eq!(transform::rotate(&node, 22.0, true).rotation, 15.0);
        assert_eq!(transform::rotate(&node, 23.0, true).rotation, 30.0);
        assert_eq!(transform::rotate(&node, 23.0, false).rotation, 23.0);
    }

    #[test]
    fn crop_and_reset() {
        let node = item("i", ref_editor::Kind::Image, 0., 0.);
        let cropped = transform::crop(&node, 0, 50.0);
        assert_eq!(cropped.crop, Some([0.25, 0.0, 0.75, 1.0]));
        let cropped = transform::crop(&cropped, 3, -500.0);
        assert!(cropped.crop.unwrap()[3] > 0.0);
        assert_eq!(transform::reset_crop(&cropped).crop, None);
        assert_eq!(transform::crop(&node, 2, 0.0).crop, None);
    }

    fn drag(core: &mut Core, path: &[[f64; 2]]) {
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(pointer(path[0])), &state);
        for at in &path[1..] {
            let state = core.ui_state(false, false);
            core.dispatch(Event::PointerMove(pointer(*at)), &state);
        }
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerUp(pointer(*path.last().unwrap())), &state);
    }

    fn markup_board(items: Vec<ref_editor::Node>) -> Core {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        // Group transforms are tested here; groups are locked by default in v2, which disables them.
        core.dispatch(Event::Set("groupsLockedByDefault".into(), settings::Value::Bool(false)), &Default::default());
        let board = doc::Board::from_items("Markup", items, 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core
    }

    fn run_markup_action(core: &mut Core, action: Action) {
        let state = core.ui_state(false, false);
        let effects = core.dispatch(Event::Run(action), &state);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
    }

    fn selection_target(id: &str, [x, y]: [f64; 2]) -> ref_editor::Node {
        let mut target = item(id, Kind::Rectangle, x, y);
        (target.width, target.height) = (4.0, 4.0);
        target
    }

    #[test]
    fn elliptical_marquee_uses_ellipse_and_path_segments() {
        let center = selection_target("center", [48.0, 48.0]);
        let corner = selection_target("corner", [94.0, 94.0]);
        let mut crossing = item("crossing", Kind::Path, -20.0, 48.0);
        crossing.points = vec![[0.0, 0.0], [140.0, 0.0]];
        (crossing.width, crossing.height) = (140.0, 1.0);
        let mut missed = item("missed", Kind::Path, 0.0, 0.0);
        (missed.width, missed.height) = (30.0, 40.0);
        missed.points = vec![[0.0, 40.0], [0.0, 0.0], [30.0, 0.0]];
        let mut locked = selection_target("locked", [40.0, 40.0]);
        locked.locked = true;
        let mut core = markup_board(vec![center, corner, crossing, missed, locked]);
        run_markup_action(&mut core, Action::SelectMode(SelectMode::Ellipse));

        let state = Default::default();
        core.dispatch(Event::PointerDown(pointer([100.0, 100.0])), &state);
        core.dispatch(Event::PointerMove(pointer([0.0, 0.0])), &state);
        assert_eq!(core.shaped_marquee(), Some(&select::Marquee::Ellipse {
            center: [50.0, 50.0], radii: [50.0, 50.0], rotation: 0.0,
        }));
        core.dispatch(Event::PointerUp(pointer([0.0, 0.0])), &state);
        let mut selected = core.selection().to_vec();
        selected.sort();
        assert_eq!(selected, ["center", "crossing"]);
        assert!(core.shaped_marquee().is_none());
    }

    #[test]
    fn lasso_marquee_sees_concavity_and_crossing_segments() {
        let inside = selection_target("inside", [16.0, 70.0]);
        let cutout = selection_target("cutout", [68.0, 70.0]);
        let mut crossing = item("crossing", Kind::Connector, -10.0, 50.0);
        crossing.width = 45.0;
        crossing.points = vec![[0.0, 0.0], [45.0, 0.0]];
        let mut core = markup_board(vec![inside, cutout, crossing]);
        run_markup_action(&mut core, Action::SelectMode(SelectMode::Lasso));

        let state = Default::default();
        let start = [0.0, 0.0];
        let points = [[100.0, 0.0], [100.0, 25.0], [25.0, 25.0], [25.0, 100.0], [0.0, 100.0]];
        core.dispatch(Event::PointerDown(pointer(start)), &state);
        for point in points {
            core.dispatch(Event::PointerMove(pointer(point)), &state);
        }
        let contour = std::iter::once(start).chain(points).collect();
        assert_eq!(core.shaped_marquee(), Some(&select::Marquee::Lasso(contour)));
        core.dispatch(Event::PointerUp(pointer(start)), &state);
        let mut selected = core.selection().to_vec();
        selected.sort();
        assert_eq!(selected, ["crossing", "inside"]);
        assert!(core.shaped_marquee().is_none());
    }

    #[test]
    fn sketch_replaces_preview_with_one_undoable_shape() {
        let mut core = markup_board(vec![]);
        run_markup_action(&mut core, Action::DrawMode(DrawMode::Sketch));
        let state = Default::default();
        let start = [10.0, 10.0];
        core.dispatch(Event::PointerDown(pointer(start)), &state);
        for point in [[110.0, 10.0], [110.0, 70.0], [10.0, 70.0]] {
            core.dispatch(Event::PointerMove(pointer(point)), &state);
        }
        let board = core.board().unwrap();
        assert_eq!(board.get(gesture::PREVIEW_CREATE_ID).unwrap().kind, Kind::Path);
        assert!(!board.can_undo());

        core.dispatch(Event::PointerUp(pointer(start)), &state);
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, Kind::Rectangle);
        assert_eq!(items[0].shape, Some(ref_editor::ShapeKind::Rectangle));
        assert!(items[0].points.is_empty());
        run_markup_action(&mut core, Action::Undo);
        assert!(core.board().unwrap().items().is_empty());
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn sketch_arrow_commits_as_an_open_two_point_path() {
        let mut core = markup_board(vec![]);
        run_markup_action(&mut core, Action::DrawMode(DrawMode::Sketch));
        drag(&mut core, &[
            [0.0, 0.0], [30.0, 0.0], [65.0, 0.0], [92.0, 0.0], [100.0, 0.0],
            [85.0, -12.0], [100.0, 0.0], [85.0, 12.0],
        ]);
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, Kind::Path);
        assert_eq!(items[0].points, [[0.0, 0.0], [100.0, 0.0]]);
        assert_eq!(items[0].end_head, Some(ref_editor::LineEnd::Arrow));
    }

    #[test]
    fn highlighter_uses_its_own_default_width() {
        let mut core = markup_board(vec![]);
        run_markup_action(&mut core, Action::DrawMode(DrawMode::Highlighter));
        assert_eq!(core.active_tool_slot(), Some("draw:highlighter"));
        drag(&mut core, &[[10.0, 10.0], [40.0, 20.0], [70.0, 10.0]]);
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        assert!(items[0].highlighter);
        assert_eq!(items[0].stroke_width, 22.0);
        assert_eq!(items[0].points.len(), 9);
        assert!(items[0].pressures.is_none());
        assert_eq!(tool::slot_for_item(items[0]), Some("draw:highlighter"));

        // Far out, the same 22 pt default is spawned in item units that keep it 22 pt on screen.
        let mut low = markup_board(vec![]);
        low.set_camera(Camera { x: 0., y: 0., zoom: 0.1, flip_x: false });
        run_markup_action(&mut low, Action::DrawMode(DrawMode::Highlighter));
        drag(&mut low, &[[10.0, 10.0], [40.0, 20.0], [70.0, 10.0]]);
        let items = low.board().unwrap().items();
        assert!(items[0].highlighter);
        assert!((items[0].stroke_width - 22.0 * tool::spawn_scale(0.1)).abs() < 1e-9);
        assert!((items[0].stroke_width - 165.0).abs() < 1e-9);
    }

    #[test]
    fn ink_preview_matches_committed_contours_and_reaches_release_point() {
        for zoom in [0.5, 1.0, 2.0] {
            let mut core = markup_board(vec![]);
            let cam = Camera { x: 15., y: -25., zoom, flip_x: false };
            core.set_camera(cam);
            run_markup_action(&mut core, Action::DrawMode(DrawMode::Pen));
            let state = Default::default();
            let screen = |i: i32| {
                let x = f64::from(i) * 2.4;
                [40.0 + x, 120.0 + (x * 0.07).sin() * 45.0]
            };
            core.dispatch(Event::PointerDown(pointer(screen(0))), &state);
            for i in 1..=200 {
                core.dispatch(Event::PointerMove(pointer(screen(i))), &state);
            }
            let live = core.live_ink().unwrap();
            assert!(!live.parts.is_empty() && !live.tail.is_empty());
            assert!(core.board().unwrap().get(gesture::PREVIEW_CREATE_ID).is_none());
            let preview: Vec<_> = live.parts.iter().flatten().chain(live.tail).cloned().collect();
            let origin = live.origin;
            let local = live::build_local(&core).unwrap();
            let Some(live::LiveDraft::Stroke { points, width, highlighter }) = local.draft else {
                panic!("expected Pen peer draft");
            };
            assert_eq!(points, live.points);
            assert_eq!(width, live.width as f32);
            assert!(!highlighter);

            let end = screen(200);
            core.dispatch(Event::PointerUp(pointer(end)), &state);
            assert!(core.live_ink().is_none());
            let items = core.board().unwrap().items();
            let [stroke] = items.as_slice() else { panic!("expected one stroke") };
            let pressures = stroke.pressures.as_deref().unwrap();
            assert!(pressures.windows(2).any(|w| w[0] != w[1]));
            let committed = ink::contours(&stroke.points, Some(pressures), stroke.stroke_width, &stroke.ink.unwrap());
            assert_eq!(preview.len(), committed.len());
            for (live, saved) in preview.iter().zip(&committed) {
                assert_eq!(live.len(), saved.len());
                for (a, b) in live.iter().zip(saved) {
                    let dx = (f64::from(a[0]) + origin[0]) - (f64::from(b[0]) + stroke.x);
                    let dy = (f64::from(a[1]) + origin[1]) - (f64::from(b[1]) + stroke.y);
                    assert!(dx.hypot(dy) < 1e-3, "zoom={zoom}, {a:?}, {b:?}");
                }
            }
            let tip = stroke.points.last().unwrap();
            assert_eq!([stroke.x + tip[0], stroke.y + tip[1]], cam.to_world(end));
        }
    }

    #[test]
    fn ink_eraser_hover_is_local_and_eraser_press_is_inert() {
        let mut stroke = item("stroke", Kind::Path, 10.0, 10.0);
        stroke.points = vec![[0., 0.], [20., 20.]];
        stroke.opacity = 0.8;
        let mut core = markup_board(vec![stroke]);
        run_markup_action(&mut core, Action::DrawMode(DrawMode::Eraser));
        // A press that touches no stroke starts no ink and changes nothing.
        drag(&mut core, &[[200., 200.], [230., 230.]]);
        assert!(!core.gesture.active());
        assert!(core.live_ink().is_none());
        assert_eq!(core.erase_hover(), None);
        assert!(core.board().unwrap().committed("stroke").is_some());

        core.erase_hover = Some("stroke".into());
        assert_eq!(core.render_item_by_id("stroke").unwrap().opacity, 0.2);
        assert_eq!(core.board().unwrap().committed("stroke").unwrap().opacity, 0.8);
        assert!(live::build_local(&core).is_none());
    }

    #[test]
    fn ink_tool_preferences_persist() {
        let store = MemoryStore::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        assert!(core.attach_to_image());
        assert_eq!(core.defaults_for_slot(DrawMode::Pen.slot()).pen_preset, ink::PenPreset::FineLiner);
        let width = core.pen_width();
        run_markup_action(&mut core, Action::PenPreset(ink::PenPreset::Brush));
        run_markup_action(&mut core, Action::ToggleAttachInk);
        let restored = Core::new(Box::new(store), 1);
        assert!(!restored.attach_to_image());
        let defaults = restored.defaults_for_slot(DrawMode::Pen.slot());
        assert_eq!(defaults.pen_preset, ink::PenPreset::Brush);
        assert_eq!(defaults.stroke_width, width);
    }

    #[test]
    fn freehand_gesture_preview_matches_committed_stroke_and_live_draft() {
        // Recorded-like noisy stroke with bends, a loop, and a sub-dedup trailing release tip.
        let mut screen_pts: Vec<[f64; 2]> = Vec::with_capacity(110);
        for i in 0..40 {
            let t = f64::from(i) / 39.0;
            let jitter_x = ((i * 7) % 5) as f64 * 0.18 - 0.36;
            let jitter_y = ((i * 11) % 5) as f64 * 0.18 - 0.36;
            screen_pts.push([40.0 + t * 180.0 + jitter_x, 120.0 + (t * 2.5).sin() * 45.0 + jitter_y]);
        }
        for i in 1..=45 {
            let a = f64::from(i) / 45.0 * std::f64::consts::TAU;
            let jitter = ((i * 13) % 3) as f64 * 0.2 - 0.2;
            screen_pts.push([220.0 + 36.0 * a.cos() + jitter, 110.0 + 36.0 * a.sin() - jitter]);
        }
        for i in 1..=20 {
            let t = f64::from(i) / 20.0;
            let jitter_y = ((i * 3) % 4) as f64 * 0.15 - 0.22;
            screen_pts.push([256.0 + t * 90.0, 110.0 + t * 25.0 + jitter_y]);
        }
        // Final sub-dedup nudge (< 1.5 px) to exercise trailing tip preservation without a hook.
        let before_tip = *screen_pts.last().unwrap();
        screen_pts.push([before_tip[0] + 0.6, before_tip[1] + 0.3]);

        let world_pts = |n: &ref_editor::Node| -> Vec<[f64; 2]> {
            n.points.iter().map(|p| [n.x + p[0], n.y + p[1]]).collect()
        };

        for mode in [DrawMode::Sketch, DrawMode::Highlighter] {
            for zoom in [0.5, 1.0, 2.0] {
                let mut core = markup_board(vec![]);
                let cam = Camera { x: 15.0, y: -25.0, zoom, flip_x: false };
                core.set_camera(cam);
                run_markup_action(&mut core, Action::DrawMode(mode));
                let state = Default::default();
                let mk = |at, pressure| Pointer { pressure, ..pointer(at) };

                core.dispatch(Event::PointerDown(mk(screen_pts[0], Some(0.5))), &state);
                for &pt in &screen_pts[1..] {
                    core.dispatch(Event::PointerMove(mk(pt, Some(0.5))), &state);
                }

                let preview = core
                    .board()
                    .unwrap()
                    .get(gesture::PREVIEW_CREATE_ID)
                    .expect("live stroke preview")
                    .clone();
                let preview_world = world_pts(&preview);
                let live_draft = live::build_local(&core)
                    .and_then(|lp| lp.draft)
                    .expect("live peer stroke draft");

                let last_screen = *screen_pts.last().unwrap();
                core.dispatch(Event::PointerUp(mk(last_screen, Some(0.0))), &state);

                let items = core.board().unwrap().items();
                assert_eq!(items.len(), 1);
                let committed = items[0];
                let committed_world = world_pts(committed);

                // Preview at last move == committed node points, exactly.
                assert_eq!(preview_world, committed_world, "mode={mode:?} zoom={zoom}");

                // Endpoint stays at the exact release position (no tail retraction or hook).
                let expected_end = cam.to_world(last_screen);
                let actual_end = *committed_world.last().unwrap();
                assert!(
                    (actual_end[0] - expected_end[0]).hypot(actual_end[1] - expected_end[1]) < 1e-9,
                    "mode={mode:?} zoom={zoom} end={actual_end:?} expected={expected_end:?}"
                );

                // Stroke is actually smoothed (not the raw pointer polyline).
                let raw_world: Vec<_> = screen_pts.iter().map(|&p| cam.to_world(p)).collect();
                assert_ne!(committed_world, raw_world, "mode={mode:?} zoom={zoom} must stay smoothed");

                // Live peer draft carries the same smoothed points (modulo MAX_DRAFT_POINTS cap).
                let live::LiveDraft::Stroke { points: peer_pts, highlighter, .. } = live_draft else {
                    panic!("expected LiveDraft::Stroke");
                };
                assert_eq!(highlighter, mode == DrawMode::Highlighter);
                if committed_world.len() <= live::MAX_DRAFT_POINTS {
                    assert_eq!(peer_pts, committed_world);
                } else {
                    assert_eq!(peer_pts.first(), committed_world.first());
                    assert_eq!(peer_pts.last(), committed_world.last());
                }
            }
        }
    }

    #[test]
    fn freehand_release_edge_cases_keep_preview_ink() {
        let world_pts = |n: &ref_editor::Node| -> Vec<[f64; 2]> {
            n.points.iter().map(|p| [n.x + p[0], n.y + p[1]]).collect()
        };
        let path: [[f64; 2]; 5] = [[0., 0.], [30., 12.], [60., 0.], [90., 15.], [100., 0.]];
        #[derive(Debug, Clone, Copy)]
        enum Case {
            ReleaseAddsPoint,
            ShiftMidStroke,
            ShiftOnlyOnRelease,
            Tap,
            Cancel,
            ZoomMidStroke,
        }
        for case in [
            Case::ReleaseAddsPoint,
            Case::ShiftMidStroke,
            Case::ShiftOnlyOnRelease,
            Case::Tap,
            Case::Cancel,
            Case::ZoomMidStroke,
        ] {
            let mut core = markup_board(vec![]);
            core.set_camera(Camera { x: 0., y: 0., zoom: 1.0, flip_x: false });
            run_markup_action(&mut core, Action::DrawMode(DrawMode::Pen));
            let slot = DrawMode::Pen.slot();
            core.tool_defaults.insert(slot.into(), tool::ToolStyleDefaults {
                stroke_style: ref_editor::StrokeStyle::Sketchy,
                ..tool::ToolStyleDefaults::for_slot(slot)
            });
            let state = Default::default();
            let preview_of = |core: &Core| core.board().unwrap().get(gesture::PREVIEW_CREATE_ID).cloned();

            core.dispatch(Event::PointerDown(pointer(path[0])), &state);
            let dot = preview_of(&core).expect("dot preview on pointer-down");
            let moves: &[[f64; 2]] = if matches!(case, Case::Tap) { &[] } else { &path[1..] };
            for (i, &pt) in moves.iter().enumerate() {
                if matches!(case, Case::ZoomMidStroke) && i == 2 {
                    core.set_camera(Camera { x: 0., y: 0., zoom: 4.0, flip_x: false });
                }
                let shift = matches!(case, Case::ShiftMidStroke) && i == 2;
                core.dispatch(Event::PointerMove(Pointer { shift, ..pointer(pt) }), &state);
            }
            let preview = preview_of(&core).unwrap();
            if matches!(case, Case::Cancel) {
                assert!(live::build_local(&core).and_then(|lp| lp.draft).is_some());
                core.dispatch(Event::PointerCancel, &state);
                assert!(preview_of(&core).is_none(), "{case:?}: preview cleared");
                assert!(live::build_local(&core).and_then(|lp| lp.draft).is_none(), "{case:?}: live draft cleared");
                assert!(core.board().unwrap().items().is_empty());
                continue;
            }
            let release = match case {
                Case::ReleaseAddsPoint => [100., 20.],
                Case::Tap => path[0],
                _ => *moves.last().unwrap(),
            };
            let shift = matches!(case, Case::ShiftOnlyOnRelease);
            let cam_at_release = core.camera;
            core.dispatch(Event::PointerUp(Pointer { shift, ..pointer(release) }), &state);
            let items = core.board().unwrap().items();
            assert_eq!(items.len(), 1, "{case:?}");
            let committed = items[0];
            let shown = world_pts(&preview);
            let kept = world_pts(committed);
            assert_eq!(committed.stroke_width, preview.stroke_width, "{case:?}: width fixed at pointer-down");
            assert_eq!(markup::stroke_seed(committed), markup::stroke_seed(&preview), "{case:?}: same Sketchy seed");
            assert!(!committed.id.is_empty() && committed.id != gesture::PREVIEW_CREATE_ID);
            match case {
                Case::ReleaseAddsPoint => {
                    assert_eq!(&kept[..shown.len()], shown.as_slice(), "shown ink unchanged");
                    assert_eq!(kept[shown.len()..], [release]);
                }
                Case::ShiftMidStroke => {
                    assert_eq!(shown, [path[0], path[4]]);
                    assert_eq!(kept, shown);
                }
                Case::Tap => {
                    assert_eq!(preview.points, dot.points);
                    assert_eq!(kept, shown);
                }
                Case::ShiftOnlyOnRelease | Case::ZoomMidStroke => {
                    assert!(shown.len() > 2, "{case:?}: freehand, not a line");
                    assert_eq!(kept, shown, "{case:?}");
                }
                Case::Cancel => unreachable!(),
            }
            if matches!(case, Case::ZoomMidStroke) {
                assert_eq!(cam_at_release.zoom, 4.0);
            }
        }
    }

    #[test]
    fn ink_pen_preserves_a_subtle_stylus_taper() {
        let mut core = markup_board(vec![]);
        run_markup_action(&mut core, Action::DrawMode(DrawMode::Pen));
        let state = Default::default();
        let sample = |i, pressure| Pointer {
            pressure: Some(pressure),
            ..pointer([f64::from(i) * 3.0, 0.0])
        };
        core.dispatch(Event::PointerDown(sample(0, 0.25)), &state);
        for i in 1..=30 {
            core.dispatch(Event::PointerMove(sample(i, 0.25 + 0.45 * i as f32 / 30.0)), &state);
        }
        core.dispatch(Event::PointerUp(sample(30, 0.0)), &state);
        let items = core.board().unwrap().items();
        let path = items[0];
        let pressures = path.pressures.as_ref().unwrap();
        assert_eq!(pressures.len(), path.points.len());
        let expected: Vec<_> = (0..=30)
            .map(|i| ((0.25 + 0.45 * i as f32 / 30.0) * 255.0).round() as u8)
            .collect();
        assert_eq!(*pressures, expected);
    }

    #[test]
    fn recognized_sketch_line_keeps_configured_arrowheads() {
        let mut core = markup_board(vec![]);
        let slot = DrawMode::Sketch.slot();
        let mut defaults = core.defaults_for_slot(slot);
        defaults.start_head = ref_editor::LineEnd::Arrow;
        defaults.end_head = ref_editor::LineEnd::Arrow;
        core.tool_defaults.insert(slot.into(), defaults);
        run_markup_action(&mut core, Action::DrawMode(DrawMode::Sketch));
        drag(&mut core, &[[0., 0.], [35., 0.3], [80., 0.]]);
        let items = core.board().unwrap().items();
        assert_eq!(items[0].points, [[0., 0.], [80., 0.]]);
        assert_eq!(items[0].start_head, Some(ref_editor::LineEnd::Arrow));
        assert_eq!(items[0].end_head, Some(ref_editor::LineEnd::Arrow));
    }

    #[test]
    fn recognized_sketch_shape_keeps_configured_fill() {
        let mut core = markup_board(vec![]);
        let slot = DrawMode::Sketch.slot();
        let mut defaults = core.defaults_for_slot(slot);
        defaults.fill_color = Some("#123456".into());
        core.tool_defaults.insert(slot.into(), defaults);
        run_markup_action(&mut core, Action::DrawMode(DrawMode::Sketch));
        drag(&mut core, &[[0., 0.], [100., 0.], [100., 60.], [0., 60.], [0., 0.]]);
        let items = core.board().unwrap().items();
        assert_eq!(items[0].kind, Kind::Rectangle);
        assert_eq!(items[0].fill, "#123456");
    }

    #[test]
    fn ellipse_crop_commits_the_draft_in_one_undo_step() {
        let image = item("image", Kind::Image, 100.0, 100.0);
        let mut core = markup_board(vec![image.clone()]);
        drag(&mut core, &[[200.0, 150.0]]);
        run_markup_action(&mut core, Action::Crop);
        assert_eq!(core.crop_shape(), CropShape::Rect);
        run_markup_action(&mut core, Action::CropShape(CropShape::Ellipse));
        let state = Default::default();
        core.dispatch(Event::PointerDown(pointer([150.0, 125.0])), &state);
        core.dispatch(Event::PointerMove(pointer([250.0, 175.0])), &state);
        assert_eq!(core.crop_outline(), Some(&select::Marquee::Ellipse {
            center: [200.0, 150.0], radii: [50.0, 25.0], rotation: 0.0,
        }));
        assert_eq!(core.board().unwrap().get("image"), Some(&image));

        core.dispatch(Event::PointerUp(pointer([250.0, 175.0])), &state);
        let cropped = core.board().unwrap().get("image").unwrap();
        assert_eq!(cropped.crop, Some([0.25, 0.25, 0.5, 0.5]));
        assert_eq!(cropped.crop_shape, CropShape::Ellipse);
        assert!(cropped.crop_mask.is_none());
        assert!(core.crop_outline().is_none());

        run_markup_action(&mut core, Action::Crop);
        run_markup_action(&mut core, Action::Crop);
        assert_eq!(core.crop_shape(), CropShape::Ellipse);
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().get("image"), Some(&image));
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn shaped_crop_can_start_just_outside_the_rotated_image() {
        let mut image = item("image", Kind::Image, 100., 100.);
        image.rotation = 90.;
        image.flip_x = true;
        let mut core = markup_board(vec![image.clone()]);
        drag(&mut core, &[[200., 150.]]);
        run_markup_action(&mut core, Action::Crop);
        run_markup_action(&mut core, Action::CropShape(CropShape::Ellipse));
        let start = select::to_world(&image, [202., 25.]);
        let end = select::to_world(&image, [100., 75.]);
        drag(&mut core, &[start, end]);
        assert_eq!(core.selection(), ["image"]);
        assert!(core.crop_mode);
        let cropped = core.board().unwrap().get("image").unwrap();
        assert_eq!(cropped.crop_shape, CropShape::Ellipse);
        for (actual, expected) in cropped.crop.unwrap().into_iter().zip([0., 0.25, 0.5, 0.5]) {
            assert!((actual - expected).abs() < 1e-9);
        }
    }

    #[test]
    fn setting_crop_width_in_properties_replaces_the_lasso_mask_in_one_edit() {
        let mut image = item("image", Kind::Image, 0., 0.);
        image.crop = Some([0.25, 0.25, 0.5, 0.5]);
        image.crop_shape = CropShape::Lasso;
        image.crop_mask = Some(vec![[0., 0.], [1., 0.], [0.5, 1.]]);
        let mut core = markup_board(vec![image.clone()]);
        drag(&mut core, &[[100., 50.]]);
        let state = core.ui_state(false, false);
        let effects = core.dispatch(Event::Ui(ui::Panel::Properties, "properties:crop:2".into(), ui::Value::Text("25".into())), &state);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        let cropped = core.board().unwrap().get("image").unwrap();
        assert_eq!(cropped.crop, Some([0.25, 0.25, 0.25, 0.5]));
        assert_eq!(cropped.crop_shape, CropShape::Rect);
        assert!(cropped.crop_mask.is_none());
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().get("image"), Some(&image));
    }

    #[test]
    fn lasso_crop_maps_rotated_and_flipped_image_to_normalized_uv() {
        let mut image = item("image", Kind::Image, 100.0, 100.0);
        image.rotation = 90.0;
        image.flip_x = true;
        let mut core = markup_board(vec![image.clone()]);
        drag(&mut core, &[[200.0, 150.0]]);
        run_markup_action(&mut core, Action::Crop);
        run_markup_action(&mut core, Action::CropShape(CropShape::Lasso));
        drag(&mut core, &[[225.0, 200.0], [225.0, 100.0], [175.0, 150.0]]);
        let cropped = core.board().unwrap().get("image").unwrap();
        assert_eq!(cropped.crop_shape, CropShape::Lasso);
        let mask = cropped.crop_mask.as_ref().unwrap();
        assert_eq!(mask.len(), 3);
        for (actual, expected) in mask.iter().flatten().zip([0.0, 0.0, 1.0, 0.0, 0.5, 1.0]) {
            assert!((actual - expected).abs() < 1e-9);
        }
        for (actual, expected) in cropped.crop.unwrap().into_iter().zip([0.25, 0.25, 0.5, 0.5]) {
            assert!((actual - expected).abs() < 1e-9);
        }
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().get("image"), Some(&image));
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn resetting_shaped_crop_removes_the_mask_and_is_undoable() {
        let mut image = item("image", Kind::Image, 0.0, 0.0);
        image.crop = Some([0.25, 0.25, 0.5, 0.5]);
        image.crop_shape = CropShape::Lasso;
        image.crop_mask = Some(vec![[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]]);
        let mut core = markup_board(vec![image.clone()]);
        drag(&mut core, &[[100.0, 50.0]]);
        run_markup_action(&mut core, Action::Crop);
        assert_eq!(core.crop_shape(), CropShape::Lasso);
        run_markup_action(&mut core, Action::ResetCrop);
        assert!(core.crop_mode);
        assert_eq!(core.crop_shape(), CropShape::Rect);
        let cleared = core.board().unwrap().get("image").unwrap();
        assert_eq!((cleared.crop, cleared.crop_shape, &cleared.crop_mask), (None, CropShape::Rect, &None));
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().get("image"), Some(&image));
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn flip_and_reset_transform_undo() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![item("r1", ref_editor::Kind::Rectangle, 100., 100.)], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        drag(&mut core, &[[150., 150.]]);
        assert_eq!(core.selection(), ["r1".to_string()]);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::FlipHorizontal), &state);
        assert!(core.board().unwrap().get("r1").unwrap().flip_x);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::ResetTransform), &state);
        assert!(!core.board().unwrap().get("r1").unwrap().flip_x);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Undo), &state);
        assert!(core.board().unwrap().get("r1").unwrap().flip_x);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Undo), &state);
        assert!(!core.board().unwrap().get("r1").unwrap().flip_x);
        assert!(!core.board().unwrap().can_undo());
    }

    fn group_transform_board() -> Core {
        let mut a = item("a", Kind::Rectangle, 100., 100.);
        let mut b = item("b", Kind::Rectangle, 300., 160.);
        a.width = 100.;
        a.height = 80.;
        b.width = 100.;
        b.height = 80.;
        b.rotation = 180.;
        let mut core = markup_board(vec![a, b]);
        core.selection = vec!["a".into(), "b".into()];
        // These tests transform the group as a unit; a locked group (the v2 default) would disable that.
        core.dispatch(Event::Set("groupsLockedByDefault".into(), settings::Value::Bool(false)), &Default::default());
        run_markup_action(&mut core, Action::Group);
        core
    }

    #[test]
    fn group_transform_handles_preview_and_commit_as_one_undo_step() {
        use select::CanvasCursor;
        let mut core = group_transform_board();
        let original: Vec<_> = core.board().unwrap().items().into_iter().cloned().collect();
        // The group has a fill, so its background (members plus PAD) carries the handles.
        let pad = crate::group_fill::PAD;
        let corner = [400. + pad, 240. + pad];
        let frame = [100. - pad, 100. - pad, 300. + 2. * pad, 140. + 2. * pad];
        for (from, to, cursor, expected) in [
            (
                corner,
                [corner[0] + 300., corner[1] + 140.],
                CanvasCursor::Resize(45.),
                [[100., 100., 200., 160., 0.], [500., 220., 200., 160., 180.]],
            ),
            (
                [250., 100. - pad - 14.],
                [334., 170.],
                CanvasCursor::Rotate(0.),
                [[230., 30., 100., 80., 90.], [170., 230., 100., 80., 270.]],
            ),
        ] {
            let overlay = core.group_selection_overlay().unwrap();
            assert_eq!(overlay.handles.len(), 8);
            assert_eq!(overlay.screen_box, frame);
            assert_eq!(core.canvas_cursor(Some(from), false), cursor);
            let state = core.ui_state(false, false);
            core.dispatch(Event::PointerDown(pointer(from)), &state);
            for event in [Event::PointerMove(pointer(to)), Event::PointerUp(pointer(to))] {
                core.dispatch(event, &state);
                for (n, want) in core.board().unwrap().items().into_iter().zip(expected) {
                    for (actual, expected) in [n.x, n.y, n.width, n.height, n.rotation].into_iter().zip(want) {
                        assert!((actual - expected).abs() < 1e-6, "{}: {actual} != {expected}", n.id);
                    }
                }
            }
            run_markup_action(&mut core, Action::Undo);
            assert_eq!(core.board().unwrap().items(), original.iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn note_side_handle_drag_rewraps_at_the_same_font_and_undoes_in_one_step() {
        let mut note = crate::tool::place(crate::tool::Tool::Note, [300., 300.], 1., 0).unwrap();
        note.id = "n".into();
        note.font_size = 36.;
        let mut core = markup_board(vec![note]);
        let original = core.board().unwrap().get("n").unwrap().clone();
        let (x, y, w, h) = (original.x, original.y, original.width, original.height);
        drag(&mut core, &[[x + w / 2., y + h / 2.]]);
        assert_eq!(core.selection(), ["n".to_string()]);
        drag(&mut core, &[[x + w, y + h / 2.], [x + w + 80., y + h / 2.], [x + w + 140., y + h / 2.]]);
        let next = core.board().unwrap().get("n").unwrap().clone();
        assert_eq!((next.x, next.y, next.width), (x, y, w + 140.));
        assert_eq!((next.font_size, next.text_scale), (original.font_size, original.text_scale));
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().get("n").unwrap(), &original);
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn toggle_grid_hides_then_restores_dots_and_parent_items_groups_the_selection() {
        let mut core = Core::new(Box::new(library::tests::Memory::default()), 1);
        let a = library::item("a", ref_editor::Kind::Note, 0., 0.);
        let b = library::item("b", ref_editor::Kind::Note, 300., 0.);
        core.dispatch(Event::Open(doc::Board::from_items("G", vec![a, b], 1).unwrap()), &Default::default());
        let st = core.ui_state(false, false);
        assert_eq!(core.canvas_style().grid_style, Some(1));
        core.dispatch(Event::Run(Action::ToggleGrid), &st);
        assert_eq!(core.canvas_style().grid_style, None);
        core.dispatch(Event::Run(Action::ToggleGrid), &st);
        assert_eq!(core.canvas_style().grid_style, Some(1));
        core.dispatch(Event::Set("grid".into(), settings::Value::Text("lines".into())), &st);
        core.dispatch(Event::Run(Action::ToggleGrid), &st);
        assert_eq!(core.canvas_style().grid_style, None);
        core.dispatch(Event::Run(Action::ToggleGrid), &st);
        assert_eq!(core.canvas_style().grid_style, Some(2), "lines is remembered");

        core.selection = vec!["a".into(), "b".into()];
        let st = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ParentItems), &st);
        assert_eq!(core.board().unwrap().get("b").unwrap().parent_id.as_deref(), Some("a"));
    }

    #[test]
    fn note_side_handle_drag_snaps_its_wrap_box_to_the_grid() {
        let mut note = crate::tool::place(crate::tool::Tool::Note, [301., 307.], 1., 0).unwrap();
        note.id = "n".into();
        note.text = "Add your thoughts and a few more words to wrap".into();
        text::fit(&mut note);
        let mut core = markup_board(vec![note]);
        core.dispatch(Event::Set("snap".into(), settings::Value::Bool(true)), &Default::default());
        let o = core.board().unwrap().get("n").unwrap().clone();
        drag(&mut core, &[[o.x + o.width / 2., o.y + o.height / 2.]]);
        let before = core.board().unwrap().get("n").unwrap().clone();
        let (x, y, w, h) = (before.x, before.y, before.width, before.height);
        drag(&mut core, &[[x, y + h / 2.], [x - 30., y + h / 2.], [x - 61., y + h / 2.]]);
        let next = core.board().unwrap().get("n").unwrap().clone();
        let on_grid = |v: f64| ((v / 24.).round() * 24. - v).abs() < 1e-6;
        assert!(on_grid(next.x) && on_grid(next.width), "x {} and width {} snap together", next.x, next.width);
        assert!(on_grid(next.x + next.width), "the right edge lands on the grid, not off it");
        assert!(next.width > w && next.text_box.unwrap()[0] * next.text_scale - next.width < 1e-6);

        // A corner re-wraps like a side: the font size stays and the wrap box takes the snap.
        let (x, y, w, h) = (next.x, next.y, next.width, next.height);
        drag(&mut core, &[[x + w, y + h], [x + w - 40., y + h - 20.], [x + w * 0.4, y + h * 0.4]]);
        let corner = core.board().unwrap().get("n").unwrap().clone();
        assert_eq!(corner.text_scale, next.text_scale, "a corner drag keeps the font size");
        assert!(corner.width < w && on_grid(corner.width), "width {} snaps", corner.width);
        assert!((corner.text_box.unwrap()[0] * corner.text_scale - corner.width).abs() < 1e-6);
    }

    #[test]
    fn a_refused_commit_drops_the_drag_preview() {
        let mut rect = crate::tool::place(crate::tool::Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        rect.id = "r".into();
        let mut core = markup_board(vec![rect]);
        let mut bad = core.board().unwrap().get("r").unwrap().clone();
        bad.width = 1e9;
        core.board.as_mut().unwrap().preview(vec![bad.clone()]);
        let effects = core.commit_board(Command::Put { items: vec![bad] });
        assert!(matches!(&effects[0], Effect::Error(_)), "{effects:?}");
        assert!(effects.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed == &["r".to_string()])));
        assert!(!core.board().unwrap().has_preview());
        assert_eq!(core.board().unwrap().get("r").unwrap().width, core.board().unwrap().committed("r").unwrap().width);
    }

    #[test]
    fn side_handle_rewrap_of_an_auto_height_note_reaches_peers_live() {
        // Pasted text (no wrap box) and an imported PureRef note (auto height) re-wrap to a zero-height box.
        for text_box in [None, Some([180., 0.])] {
            let mut note = crate::tool::place(crate::tool::Tool::Note, [300., 300.], 1., 0).unwrap();
            note.id = "n".into();
            note.text = "Add your thoughts and a few more words to wrap".into();
            note.text_box = text_box;
            text::fit(&mut note);
            let mut core = markup_board(vec![note]);
            let o = core.board().unwrap().get("n").unwrap().clone();
            drag(&mut core, &[[o.x + o.width / 2., o.y + o.height / 2.]]);
            let (right, mid) = (o.x + o.width, o.y + o.height / 2.);
            let state = core.ui_state(false, false);
            core.dispatch(Event::PointerDown(pointer([right, mid])), &state);
            let state = core.ui_state(false, false);
            core.dispatch(Event::PointerMove(pointer([right + 90., mid])), &state);
            let local = live::build_local(&core).expect("a resize preview is shared");
            let peer = live::decode(&live::encode(&local)).expect("the peer accepts the preview");
            let Some(live::LivePreview::Items(patches)) = peer.preview else { panic!("{text_box:?}: {:?}", peer.preview) };
            let tb = patches[0].text_box.flatten().expect("the new wrap box is sent");
            assert_eq!(tb[1], text_box.map_or(0., |b| b[1]), "{text_box:?}");
        }
    }

    #[test]
    fn properties_size_fields_follow_the_side_handle_rule_in_one_undo_step() {
        let mut note = crate::tool::place(crate::tool::Tool::Note, [300., 300.], 1., 0).unwrap();
        note.id = "note".into();
        note.text = "Add your thoughts and a few more words to wrap".into();
        let mut locked = item("img", Kind::Image, 0., 600.);
        locked.free_ratio = false;
        let mut free = item("free", Kind::Image, 0., 900.);
        free.free_ratio = true;
        let items = vec![note, locked, item("sticker", Kind::Sticker, 600., 0.), free];
        let field = |core: &mut Core, id: &str, key: &str, v: &str| {
            core.selection = vec![id.to_string()];
            let event = Event::Ui(ui::Panel::Properties, format!("properties:{key}"), ui::Value::Text(v.into()));
            core.dispatch(event, &Default::default());
        };
        // (id, field, value, expected width, expected height); None = keeps the original value.
        // Image W with the ratio locked or free is covered in panels::properties tests.
        let cases: [(&str, &str, &str, Option<f64>, Option<f64>); 4] = [
            ("img", "height", "50", Some(100.), Some(50.)),
            ("sticker", "width", "400", Some(400.), None),
            ("sticker", "height", "300", None, Some(300.)),
            ("note", "height", "900", None, Some(900.)),
        ];
        for (id, key, v, w, h) in cases {
            let mut core = markup_board(items.clone());
            let before = core.board().unwrap().get(id).unwrap().clone();
            field(&mut core, id, key, v);
            let after = core.board().unwrap().get(id).unwrap().clone();
            let size = (w.unwrap_or(before.width), h.unwrap_or(before.height));
            assert_eq!((after.x, after.y, after.width, after.height), (before.x, before.y, size.0, size.1), "{id} {key}");
            run_markup_action(&mut core, Action::Undo);
            assert_eq!(core.board().unwrap().get(id).unwrap(), &before, "{id} {key} undo");
            assert!(!core.board().unwrap().can_undo(), "{id} {key} one step");
        }
        // A note's width re-wraps its text at the same font size.
        let mut core = markup_board(items);
        let before = core.board().unwrap().get("note").unwrap().clone();
        field(&mut core, "note", "width", &(before.width * 3.).to_string());
        let after = core.board().unwrap().get("note").unwrap().clone();
        assert_eq!((after.x, after.y, after.width), (before.x, before.y, before.width * 3.));
        assert_eq!((after.font_size, after.text_scale), (before.font_size, before.text_scale));
        assert!(after.height <= before.height, "wider note takes no more lines");
    }

    #[test]
    fn group_transform_actions_move_members_about_the_group_center() {
        let mut core = group_transform_board();
        let original: Vec<_> = core.board().unwrap().items().into_iter().cloned().collect();
        for (event, expected, flips) in [
            (
                Event::Key(keys::parse("alt+]").unwrap()),
                [[230., 30., 90.], [170., 230., -90.]],
                (false, false),
            ),
            (Event::Ui(ui::Panel::MainMenu, "menu:img:rotate-left".into(), ui::Value::Click), [[170., 230., -90.], [230., 30., 90.]], (false, false)),
            (Event::Ui(ui::Panel::ContextMenu, "ctx:flip-h".into(), ui::Value::Click), [[300., 100., 0.], [100., 160., 180.]], (true, false)),
            (Event::Run(Action::FlipVertical), [[100., 160., 0.], [300., 100., 180.]], (false, true)),
            (Event::Run(Action::ResetRotation), [[100., 100., 0.], [300., 160., 0.]], (false, false)),
        ] {
            let state = core.ui_state(false, false);
            core.dispatch(event, &state);
            for (n, [x, y, rotation]) in core.board().unwrap().items().into_iter().zip(expected) {
                assert!((n.x - x).abs() < 1e-6 && (n.y - y).abs() < 1e-6, "{n:?}");
                assert_eq!(n.rotation, rotation, "{}", n.id);
                assert_eq!((n.flip_x, n.flip_y), flips, "{}", n.id);
            }
            run_markup_action(&mut core, Action::Undo);
            assert_eq!(core.board().unwrap().items(), original.iter().collect::<Vec<_>>());
        }
        run_markup_action(&mut core, Action::FlipHorizontal);
        let flipped: Vec<_> = core.board().unwrap().items().into_iter().cloned().collect();
        run_markup_action(&mut core, Action::ResetTransform);
        for (n, before) in core.board().unwrap().items().into_iter().zip(&flipped) {
            assert_eq!((n.x, n.y), (before.x, before.y));
            assert_eq!((n.rotation, n.flip_x, n.flip_y), (0., false, false));
        }
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().items(), flipped.iter().collect::<Vec<_>>());

        // Oblique angle (30°), pre-flipped and cropped image member: verifies flip_about
        // negates non-180° rotations while preserving crop, and sel:reset-transform works.
        let mut img = item("img", Kind::Image, 100., 100.);
        img.width = 100.;
        img.height = 80.;
        img.rotation = 30.;
        img.flip_x = true;
        img.crop = Some([0.1, 0.2, 0.6, 0.5]);
        let mut rect = item("rect", Kind::Rectangle, 300., 160.);
        rect.width = 100.;
        rect.height = 80.;
        let mut oblique = markup_board(vec![img, rect]);
        oblique.selection = vec!["img".into(), "rect".into()];
        run_markup_action(&mut oblique, Action::Group);
        let oblique_orig: Vec<_> = oblique.board().unwrap().items().into_iter().cloned().collect();
        let pivot = transform::center(&transform::group_frame(oblique_orig.iter()));
        for (event, want_rot, want_flips, want_center) in [
            (
                Event::Run(Action::FlipHorizontal),
                -30.,
                (false, false),
                [2. * pivot[0] - 150., 140.],
            ),
            (
                Event::Run(Action::FlipVertical),
                -30.,
                (true, true),
                [150., 2. * pivot[1] - 140.],
            ),
            (
                Event::Ui(ui::Panel::Selection, "sel:reset-transform".into(), ui::Value::Click),
                0.,
                (false, false),
                [150., 140.],
            ),
        ] {
            let state = oblique.ui_state(false, false);
            oblique.dispatch(event, &state);
            let after = oblique.board().unwrap().get("img").unwrap();
            assert_eq!(after.rotation, want_rot);
            assert_eq!((after.flip_x, after.flip_y), want_flips);
            assert_eq!(after.crop, Some([0.1, 0.2, 0.6, 0.5]));
            assert!((after.x + after.width / 2. - want_center[0]).abs() < 1e-6);
            assert!((after.y + after.height / 2. - want_center[1]).abs() < 1e-6);
            run_markup_action(&mut oblique, Action::Undo);
            assert_eq!(oblique.board().unwrap().items(), oblique_orig.iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn group_transform_ui_states_and_read_only_guards() {
        let is_disabled = |node: &ui::Node| match node.widget {
            ui::Widget::IconButton { disabled, .. } | ui::Widget::Button { disabled, .. } => disabled,
            ref other => panic!("expected button widget for {}, got {other:?}", node.id),
        };
        let image_submenu = |core: &Core| -> Option<(bool, Vec<(String, bool)>)> {
            let menus = panels::menu::platform_menus(core, false, false);
            let obj = menus.into_iter().find(|m| m.key == "object")?;
            obj.items.into_iter().find_map(|item| match item {
                panels::menu::PlatformMenuItem::Submenu { key, disabled, items, .. } if key == "image" => {
                    let cmds = items.into_iter().filter_map(|sub| match sub {
                        panels::menu::PlatformMenuItem::Command { id, disabled, .. } => Some((id, disabled)),
                        _ => None,
                    }).collect();
                    Some((disabled, cmds))
                }
                _ => None,
            })
        };

        // 1. Floating Selection Bar + Main Menu group transform controls across member combinations.
        let sel_ids = [
            "sel:flip-h", "sel:flip-v", "sel:rotate-left", "sel:rotate-right",
            "sel:reset-rotation", "sel:reset-transform",
        ];
        let cases: &[(&str, &[(Kind, f64, bool, bool)], [bool; 6], bool)] = &[
            // Two shapes (one rotated): all 6 group transform buttons appear and are enabled.
            (
                "shapes_rotated",
                &[(Kind::Rectangle, 0., false, false), (Kind::Note, 45., false, false)],
                [false, false, false, false, false, false],
                false,
            ),
            // Unrotated image + rotated shape: sel:reset-rotation must be enabled.
            (
                "unrotated_image_rotated_shape",
                &[(Kind::Image, 0., false, false), (Kind::Rectangle, 45., false, false)],
                [false, false, false, false, false, false],
                false,
            ),
            // Unlocked image + locked shape: group_locked == Some(true) disables all 6 + menu:sub:object:image.
            (
                "image_plus_locked_shape",
                &[(Kind::Image, 30., false, false), (Kind::Rectangle, 0., true, false)],
                [true, true, true, true, true, true],
                true,
            ),
            // Unlocked image + unlocked shape + hidden locked member: group_locked == Some(true).
            (
                "hidden_locked_member",
                &[
                    (Kind::Image, 30., false, false),
                    (Kind::Rectangle, 0., false, false),
                    (Kind::Rectangle, 0., true, true),
                ],
                [true, true, true, true, true, true],
                true,
            ),
        ];
        for (name, specs, want_disabled, want_sub_disabled) in cases {
            let mut nodes = Vec::new();
            for (i, (kind, rot, _, _)) in specs.iter().enumerate() {
                let mut n = item(&format!("m{i}"), *kind, 100. + i as f64 * 120., 100.);
                n.width = 80.;
                n.height = 60.;
                n.rotation = *rot;
                nodes.push(n);
            }
            let mut core = markup_board(nodes);
            core.selection = (0..specs.len()).map(|i| format!("m{i}")).collect();
            run_markup_action(&mut core, Action::Group);
            let mut updates = Vec::new();
            for (i, (_, _, locked, hidden)) in specs.iter().enumerate() {
                if *locked || *hidden {
                    let mut n = core.board().unwrap().get(&format!("m{i}")).unwrap().clone();
                    n.locked = *locked;
                    n.hidden = *hidden;
                    updates.push(n);
                }
            }
            if !updates.is_empty() {
                core.commit_board(Command::Put { items: updates });
            }
            core.selection = specs.iter().enumerate()
                .filter(|(_, (_, _, _, hidden))| !hidden)
                .map(|(i, _)| format!("m{i}"))
                .collect();
            let tree = core.panel(ui::Panel::Selection).expect(name);
            for (id, want) in sel_ids.into_iter().zip(*want_disabled) {
                let node = tree.find(id).unwrap_or_else(|| panic!("{name}: missing {id}"));
                assert_eq!(is_disabled(node), want, "{name}: {id} disabled mismatch");
            }
            let (sub_disabled, _) = image_submenu(&core).unwrap_or_else(|| panic!("{name}: missing image submenu"));
            assert_eq!(sub_disabled, *want_sub_disabled, "{name}: menu:sub:object:image disabled mismatch");
        }

        // 2. Viewer (Capabilities::viewer) and desktop read-only (sync::read_only) guards.
        let ctx_ids = [
            "ctx:flip-h", "ctx:flip-v", "ctx:rotate-left", "ctx:rotate-right",
            "ctx:reset-rotation", "ctx:reset-transform",
        ];
        let menu_ids = [
            "menu:img:flip-h", "menu:img:flip-v", "menu:img:rotate-left", "menu:img:rotate-right",
            "menu:img:reset-rotation", "menu:img:reset",
        ];
        for (mode, viewer) in [("viewer", true), ("read_only", false)] {
            let mut core = group_transform_board();
            if viewer {
                core.set_capabilities(Capabilities::viewer());
                core.selection = vec!["a".into(), "b".into()];
                assert!(core.selected_group_members().is_some(), "{mode}: group must resolve");
            } else {
                core.library.locked_by = Some("other-device".into());
                assert!(sync::read_only(&core));
            }
            let original: Vec<_> = core.board().unwrap().items().into_iter().cloned().collect();

            // Handles hidden and handle drag blocked.
            if viewer {
                assert!(core.group_selection_overlay().is_none(), "{mode}: overlay should be None");
            } else {
                let overlay = core.group_selection_overlay().expect("read_only overlay");
                assert!(overlay.handles.is_empty(), "{mode}: handles must be hidden");
                assert!(overlay.rotate_zones.is_empty(), "{mode}: rotate zones must be hidden");
            }
            drag(&mut core, &[[400., 240.], [700., 380.]]);
            assert_eq!(core.board().unwrap().items(), original.iter().collect::<Vec<_>>(), "{mode}: drag mutated");

            // Selection bar disables all group transform controls.
            let tree = core.panel(ui::Panel::Selection);
            if viewer {
                assert!(tree.is_none(), "viewers do not get an editing toolbar");
            } else {
                let tree = tree.expect("read-only selection bar must build");
                for id in sel_ids {
                    let node = tree.find(id).unwrap_or_else(|| panic!("{mode}: missing {id}"));
                    assert!(is_disabled(node), "{mode}: {id} must be disabled");
                }
            }

            // Main menu omits Object (viewer) or keeps menu:sub:object:image reachable with editing rows disabled (read_only).
            match image_submenu(&core) {
                None => assert!(viewer, "{mode}: read_only desktop should still have Object menu"),
                Some((sub_disabled, cmds)) => {
                    assert!(!viewer, "viewer should omit Object menu");
                    assert!(!sub_disabled, "{mode}: menu:sub:object:image must stay reachable");
                    for id in menu_ids {
                        let (_, disabled) = cmds.iter().find(|(cid, _)| cid == id)
                            .unwrap_or_else(|| panic!("{mode}: missing {id}"));
                        assert!(*disabled, "{mode}: {id} must be disabled");
                    }
                }
            }

            // Context menu omits transforms (viewer) or disables all transform rows (read_only).
            let [sx, sy] = core.camera().to_screen([150., 140.]);
            let state = core.ui_state(false, false);
            core.dispatch(Event::Ui(ui::Panel::ContextMenu, format!("ctx:open:{sx:.0},{sy:.0}"), ui::Value::Click), &state);
            match core.panel(ui::Panel::ContextMenu) {
                None => assert!(viewer, "{mode}: read_only desktop should open context menu"),
                Some(ctx) => {
                    for id in ctx_ids {
                        match ctx.find(id) {
                            None => assert!(viewer, "{mode}: read_only desktop should render disabled {id}"),
                            Some(node) => {
                                assert!(!viewer, "viewer should omit {id}");
                                assert!(is_disabled(node), "{mode}: {id} must be disabled");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn group_zoom_does_not_recompute_group_frame_per_tick() {
        let mut core = group_transform_board();
        // Warm initial group overlay, cursor, and UI state.
        assert!(core.group_selection_overlay().is_some());
        let _ = core.ui_state(false, false);
        let _ = core.canvas_cursor(Some([400., 240.]), false);
        let warm = core.group_frame_recomputes();
        assert_eq!(warm, 1, "initial group lookup should compute the world frame once");

        // 50 wheel ticks + 50 pinch ticks must reuse the cached group frame with zero recomputations.
        for i in 0..50 {
            let dy = if i % 2 == 0 { -2.0 } else { 2.0 };
            let wheel_fx = core.dispatch(
                Event::Wheel(gesture::Wheel {
                    at: [250., 170.],
                    dx: 0.,
                    dy,
                    ctrl: true,
                    shift: false,
                    alt: false,
                    lines: false,
                    precise: true,
                }),
                &Default::default(),
            );
            assert_eq!(wheel_fx, vec![Effect::View]);
            assert!(core.last_event_view_only());
            assert!(core.ui_state(false, false).group_locked == Some(false));
            assert!(core.group_selection_overlay().is_some());
            let _ = core.canvas_cursor(Some([250., 170.]), false);

            let pinch_fx = core.dispatch(
                Event::Pinch { at: [250., 170.], delta: if i % 2 == 0 { 0.04 } else { -0.04 }, alt: false },
                &Default::default(),
            );
            assert_eq!(pinch_fx, vec![Effect::View]);
            assert!(core.last_event_view_only());
            assert!(core.group_selection_overlay().is_some());
        }
        assert_eq!(
            core.group_frame_recomputes(),
            warm,
            "100 wheel/pinch zoom steps must not recompute the selected group's world frame"
        );

        // Mutating a member (preview resize) invalidates the cache on board revision bump.
        let state = core.ui_state(false, false);
        let br = core.group_selection_overlay().unwrap().corners[2];
        core.dispatch(Event::PointerDown(pointer(br)), &state);
        core.dispatch(Event::PointerMove(pointer([br[0] + 40., br[1] + 20.])), &state);
        let _ = core.group_selection_overlay().unwrap();
        assert_eq!(core.group_frame_recomputes(), warm + 1, "preview edit must invalidate cached group frame");
        core.dispatch(Event::PointerUp(pointer([br[0] + 40., br[1] + 20.])), &state);

        // A group containing a keep-screen-size note DOES recompute its world frame when zoom changes.
        let mut note = item("kss", Kind::Note, 100., 100.);
        note.keep_screen_size = true;
        note.group = core.board().unwrap().get("a").unwrap().group.clone();
        core.commit_board(Command::Put { items: vec![note] });
        core.selection.push("kss".into());
        let ov_before = core.group_selection_overlay().unwrap();
        let count_before = core.group_frame_recomputes();
        core.dispatch(Event::Pinch { at: [250., 170.], delta: 0.5, alt: false }, &Default::default());
        let ov_after = core.group_selection_overlay().unwrap();
        assert_eq!(core.group_frame_recomputes(), count_before + 1, "keep_screen_size member must refresh on zoom");
        assert_ne!(ov_before.screen_box, ov_after.screen_box);
    }

    #[test]
    fn remote_batch_refreshes_selected_group_lock_and_frame() {
        let mut core = group_transform_board();
        let selection = core.selection().to_vec();
        assert_eq!(core.ui_state(false, false).group_locked, Some(false));
        let pad = crate::group_fill::PAD;
        let before = core.group_selection_overlay().unwrap();
        assert_eq!(before.screen_box, [100. - pad, 100. - pad, 300. + 2. * pad, 140. + 2. * pad]);
        assert_eq!(before.handles.len(), 8);
        assert_eq!(before.rotate_zones.len(), 8);

        let board = core.board.as_mut().unwrap();
        let version = board.version();
        let mut remote = doc::Board::from_snapshot(&board.snapshot().unwrap(), 2).unwrap();
        let mut member = remote.get("b").unwrap().clone();
        member.locked = true;
        member.x = 360.;
        member.y = 240.;
        remote.commit(Command::Put { items: vec![member] }).unwrap();
        let update = remote.updates_since(&version).unwrap();
        let change = board.import_batch(&[update]).unwrap();
        assert_eq!(change.changed, ["b"]);

        assert_eq!(core.selection(), selection);
        assert_eq!(core.ui_state(false, false).group_locked, Some(true));
        let after = core.group_selection_overlay().unwrap();
        assert!(after.handles.is_empty());
        assert!(after.rotate_zones.is_empty());
        assert_eq!(after.screen_box, [100. - pad, 100. - pad, 360. + 2. * pad, 220. + 2. * pad]);
    }

    #[test]
    fn ungrouped_multi_selection_handles_scale_uniformly_as_one_undo_step() {
        let mut a = item("a", Kind::Rectangle, 100., 100.);
        let mut b = item("b", Kind::Note, 300., 160.);
        (a.width, a.height, b.width, b.height) = (100., 80., 100., 80.);
        let mut core = markup_board(vec![a, b]);
        core.selection = vec!["a".into(), "b".into()];
        let original: Vec<_> = core.board().unwrap().items().into_iter().cloned().collect();
        let boxes = |core: &Core| -> Vec<[f64; 4]> {
            ["a", "b"].iter().map(|id| {
                let n = core.board().unwrap().get(id).unwrap();
                [n.x, n.y, n.width, n.height]
            }).collect()
        };
        // Union is [100, 100, 300, 140]. Right side handle +300: left edge fixed, centred on y = 170.
        assert_eq!(core.canvas_cursor(Some([400., 170.]), false), select::CanvasCursor::Resize(0.));
        drag(&mut core, &[[400., 170.], [550., 170.], [700., 170.]]);
        assert_eq!(boxes(&core), [[100., 30., 200., 160.], [500., 150., 200., 160.]]);
        assert_eq!(core.selection(), ["a", "b"]);
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().items().into_iter().cloned().collect::<Vec<_>>(), original);
        // Bottom-right corner: top-left corner fixed, scale follows the larger axis.
        drag(&mut core, &[[400., 240.], [700., 380.]]);
        assert_eq!(boxes(&core), [[100., 100., 200., 160.], [500., 220., 200., 160.]]);
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().items().into_iter().cloned().collect::<Vec<_>>(), original);
    }

    #[test]
    fn corner_rotate_turns_single_group_and_multi_selection_hides_toolbar_and_undoes_once() {
        let ptr_shift = |at: [f64; 2], shift: bool| gesture::Pointer {
            at, button: gesture::Button::Left, shift, alt: false, cmd: false, ctrl: false,
            clicks: 1, space: false, held: None, pressure: None,
        };
        let rot_pt = |center: [f64; 2], from: [f64; 2], deg: f64| -> [f64; 2] {
            let (s, c) = deg.to_radians().sin_cos();
            let (dx, dy) = (from[0] - center[0], from[1] - center[1]);
            [center[0] + dx * c - dy * s, center[1] + dx * s + dy * c]
        };

        // 1. Single note: corner cursor, Shift=15° snap, toolbar hidden during drag, 1 undo step.
        let mut note = item("n", Kind::Note, 100., 100.);
        (note.width, note.height) = (200., 100.);
        let mut core = markup_board(vec![note]);
        core.selection = vec!["n".into()];
        let orig = core.board().unwrap().get("n").unwrap().clone();
        assert!(core.panel(ui::Panel::Selection).is_some());
        assert_eq!(core.canvas_cursor(Some([86., 86.]), false), select::CanvasCursor::Rotate(315.0));
        assert_eq!(core.canvas_cursor(Some([100., 100.]), false), select::CanvasCursor::Resize(45.0));
        assert_eq!(core.canvas_cursor(Some([50., 50.]), false), select::CanvasCursor::Default);

        let start = [86., 86.];
        let moved = rot_pt([200., 150.], start, 88.0);
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(ptr_shift(start, true)), &st);
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerMove(ptr_shift(moved, true)), &st);
        assert!(core.rotating());
        assert!(core.working());
        assert!(core.panel(ui::Panel::Selection).is_none(), "toolbar must hide during rotate");
        assert!((core.board().unwrap().get("n").unwrap().rotation - 90.0).abs() < 1e-6);
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerUp(ptr_shift(moved, true)), &st);
        assert!(!core.rotating());
        assert!(!core.working());
        assert!(core.panel(ui::Panel::Selection).is_some());
        assert!((core.board().unwrap().get("n").unwrap().rotation - 90.0).abs() < 1e-6);
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().get("n"), Some(&orig));

        // 2. Group: outside TopRight corner rotates group around center [250, 170] in 1 undo step.
        let mut core = group_transform_board();
        core.set_capabilities(Capabilities { canvas_first: true, ..Capabilities::all() });
        let orig_group: Vec<_> = core.board().unwrap().items().into_iter().cloned().collect();
        assert!(core.panel(ui::Panel::Selection).is_some());
        let corner = [400. + crate::group_fill::PAD, 100. - crate::group_fill::PAD];
        assert_eq!(core.canvas_cursor(Some([corner[0] + 14., corner[1] - 14.]), false), select::CanvasCursor::Rotate(45.0));
        let start = [corner[0] + 14., corner[1] - 14.];
        let moved = rot_pt([250., 170.], start, 90.0);
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(ptr_shift(start, false)), &st);
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerMove(ptr_shift(moved, false)), &st);
        assert!(core.rotating());
        assert!(core.panel(ui::Panel::Selection).is_none(), "group bar must hide during rotate");
        let ov = core.group_selection_overlay().unwrap();
        assert!((ov.corners[0][0] - ov.corners[1][0]).abs() < 1e-6, "group box rotated 90° live");
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerUp(ptr_shift(moved, false)), &st);
        for (id, expected) in [("a", 90.0), ("b", 270.0)] {
            assert!((core.board().unwrap().get(id).unwrap().rotation - expected).abs() < 1e-6);
        }
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().items().into_iter().cloned().collect::<Vec<_>>(), orig_group);

        // 3. Ungrouped multi-selection: outside BottomLeft corner rotates bounding box live & commits in 1 undo step.
        let mut a = item("a", Kind::Rectangle, 100., 100.);
        let mut b = item("b", Kind::Note, 300., 160.);
        (a.width, a.height, b.width, b.height) = (100., 80., 100., 80.);
        let mut core = markup_board(vec![a, b]);
        core.selection = vec!["a".into(), "b".into()];
        let orig_multi: Vec<_> = core.board().unwrap().items().into_iter().cloned().collect();
        assert_eq!(core.canvas_cursor(Some([86., 254.]), false), select::CanvasCursor::Rotate(225.0));
        let start = [86., 254.];
        let moved = rot_pt([250., 170.], start, -45.0);
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(ptr_shift(start, false)), &st);
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerMove(ptr_shift(moved, false)), &st);
        assert!(core.rotating());
        let ov = core.group_selection_overlay().expect("live rotating bounding box for multi-selection");
        assert!((ov.corners[0][1] - ov.corners[1][1]).abs() > 10.0, "bounding box rotates live");
        let st = core.ui_state(false, false);
        core.dispatch(Event::PointerUp(ptr_shift(moved, false)), &st);
        for id in ["a", "b"] {
            assert!((core.board().unwrap().get(id).unwrap().rotation - (-45.0)).abs() < 1e-6);
        }
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().items().into_iter().cloned().collect::<Vec<_>>(), orig_multi);
    }

    #[test]
    fn group_transform_includes_hidden_members() {
        let mut core = group_transform_board();
        let mut hidden = item("hidden", Kind::Rectangle, 500., 200.);
        hidden.group = core.board().unwrap().get("a").unwrap().group.clone();
        hidden.hidden = true;
        core.commit_board(Command::Put { items: vec![hidden.clone()] });

        let pad = crate::group_fill::PAD;
        drag(&mut core, &[[400. + pad, 240. + pad], [400. + pad + 300., 240. + pad + 140.]]);
        let scaled = core.board().unwrap().get("hidden").unwrap();
        assert_eq!((scaled.x, scaled.y, scaled.width, scaled.height), (900., 300., 400., 200.));
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(core.board().unwrap().get("hidden"), Some(&hidden));

        run_markup_action(&mut core, Action::ClearSelection);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(ui::Panel::ContextMenu, "ctx:open:150,140".into(), ui::Value::Click), &state);
        core.dispatch(Event::Ui(ui::Panel::ContextMenu, "ctx:flip-h".into(), ui::Value::Click), &state);
        let flipped = core.board().unwrap().get("hidden").unwrap();
        assert_eq!((flipped.x, flipped.y, flipped.flip_x), (-200., 200., true));
    }

    #[test]
    fn mixed_multi_selection_scales_hidden_group_members_and_honours_their_locks() {
        for locked in [false, true] {
            let mut core = group_transform_board();
            let mut hidden = item("hidden", Kind::Rectangle, 500., 200.);
            (hidden.group, hidden.hidden, hidden.locked) = (core.board().unwrap().get("a").unwrap().group.clone(), true, locked);
            let mut x = item("x", Kind::Rectangle, 450., 100.);
            (x.width, x.height) = (50., 50.);
            core.commit_board(Command::Put { items: vec![hidden.clone(), x] });
            core.selection = vec!["a".into(), "b".into(), "x".into()];
            // Union [100, 100]-[500, 240]; the bottom-right corner doubles it.
            assert_eq!(core.multi_selection_handles().is_empty(), locked, "locked hidden member: no handles");
            drag(&mut core, &[[500., 240.], [900., 380.]]);
            let scaled = core.board().unwrap().get("hidden").unwrap();
            let want = if locked { (500., 200., 200., 100.) } else { (900., 300., 400., 200.) };
            assert_eq!((scaled.x, scaled.y, scaled.width, scaled.height), want, "locked {locked}");
            let x = core.board().unwrap().get("x").unwrap();
            assert_eq!(x.width, if locked { 50. } else { 100. });
        }
    }

    #[test]
    fn multi_selection_handles_only_where_they_work() {
        let rect = |id: &str, x: f64, w: f64| {
            let mut n = item(id, Kind::Rectangle, x, 100.);
            (n.width, n.height) = (w, w);
            n
        };
        let connector = |id: &str| {
            let mut c = item(id, Kind::Connector, 120., 300.);
            (c.width, c.height, c.points, c.stroke_width) = (200., 1., vec![[0., 0.], [200., 0.]], 2.);
            (c.start_binding, c.end_binding) = (Some("s1".into()), Some("s2".into()));
            c
        };
        let mut locked = rect("l", 400., 100.);
        locked.locked = true;
        let core_with = |sel: &[&str]| {
            let mut core = markup_board(vec![
                rect("s1", 100., 100.), rect("s2", 400., 100.), rect("t1", 700., 3.), rect("t2", 704., 3.),
                locked.clone(), connector("c1"), connector("c2"),
            ]);
            core.selection = sel.iter().map(|id| id.to_string()).collect();
            core
        };
        assert_eq!(core_with(&["s1", "s2"]).multi_selection_handles().len(), 8);
        for (sel, why) in [
            (&["s1", "l"][..], "a locked member"),
            (&["t1", "t2"][..], "too small on screen"),
            (&["c1", "c2"][..], "only connectors bound outside the selection"),
        ] {
            assert!(core_with(sel).multi_selection_handles().is_empty(), "{why}");
        }
        // A bound connector selected with a shape keeps its geometry: it follows its binding.
        let mut core = core_with(&["s2", "c1"]);
        let before = core.board().unwrap().get("c1").unwrap().clone();
        assert_eq!(core.multi_selection_handles().len(), 8, "the frame is the shape's");
        // Outline and handles describe the exact same rectangle (surrounding only `s2`, not `c1`).
        let (ov_rect, handles) = core.multi_selection_overlay().unwrap();
        assert_eq!(core.multi_selection_box(), Some(ov_rect));
        assert_eq!(ov_rect, [400., 100., 100., 100.]);
        for [hx, hy] in handles {
            assert!(
                (hx >= ov_rect[0] - 0.5 && hx <= ov_rect[0] + ov_rect[2] + 0.5)
                    && (hy >= ov_rect[1] - 0.5 && hy <= ov_rect[1] + ov_rect[3] + 0.5),
                "handle [{hx}, {hy}] must lie on outline {ov_rect:?}",
            );
        }
        drag(&mut core, &[[500., 200.], [600., 300.]]);
        assert_eq!(core.board().unwrap().get("s2").unwrap().width, 200.);
        assert_eq!(core.board().unwrap().get("c1").unwrap().stroke_width, before.stroke_width);

        // Visible locked bound connector + unlocked shape must keep lock protection (no handles, no resize).
        let mut locked_conn = connector("lc");
        locked_conn.locked = true;
        let mut core = markup_board(vec![rect("s1", 100., 100.), rect("s2", 400., 100.), locked_conn]);
        core.selection = vec!["s2".into(), "lc".into()];
        assert!(core.multi_selection_handles().is_empty(), "visible locked connector locks handles");
        assert_eq!(core.canvas_cursor(Some([500., 200.]), false), select::CanvasCursor::Default);
        drag(&mut core, &[[500., 200.], [600., 300.]]);
        assert_eq!(core.board().unwrap().get("s2").unwrap().width, 100., "locked connector blocks scaling");

        // Hidden bound connector whose endpoints are both outside its group stays unscaled.
        let mut core = group_transform_board();
        let ext1 = rect("ext1", 800., 100.);
        let ext2 = rect("ext2", 1100., 100.);
        let mut hidden_conn = item("hc", Kind::Connector, 900., 150.);
        (hidden_conn.width, hidden_conn.height, hidden_conn.points, hidden_conn.stroke_width) =
            (200., 1., vec![[0., 0.], [200., 0.]], 3.);
        (hidden_conn.start_binding, hidden_conn.end_binding) = (Some("ext1".into()), Some("ext2".into()));
        hidden_conn.group = core.board().unwrap().get("a").unwrap().group.clone();
        hidden_conn.hidden = true;
        let loose = rect("loose", 450., 50.);
        core.commit_board(Command::Put { items: vec![ext1, ext2, hidden_conn.clone(), loose] });
        core.selection = vec!["a".into(), "b".into(), "loose".into()];
        drag(&mut core, &[[500., 240.], [900., 380.]]);
        let after_hc = core.board().unwrap().get("hc").unwrap();
        assert_eq!(after_hc, &hidden_conn, "hidden externally bound connector must not scale");
    }

    #[test]
    fn mixed_selection_with_keep_screen_size_note_clamps_stored_text_scale_at_non_unit_zoom() {
        for zoom in [2.0, 3.0] {
            let mut shape = item("s", Kind::Rectangle, 100., 100.);
            (shape.width, shape.height) = (100., 100.);
            let mut note = item("n", Kind::Note, 260., 100.);
            (note.width, note.height, note.keep_screen_size, note.text_scale, note.stroke_width) =
                (200., 100., true, 600_000., 3_000.);
            note.text = "A".into();
            let mut core = markup_board(vec![shape, note]);
            core.set_camera(Camera { x: 0., y: 0., zoom, flip_x: false });
            core.selection = vec!["s".into(), "n".into()];

            // Grab bottom-right handle of the multi-selection and drag to double its width (2x).
            let (rect, _) = core.multi_selection_overlay().unwrap();
            let from = [f64::from(rect[0] + rect[2]), f64::from(rect[1] + rect[3])];
            let to = [f64::from(rect[0] + rect[2] * 2.), f64::from(rect[1] + rect[3] * 2.)];
            let ptr = |at: [f64; 2]| gesture::Pointer { held: None,
                at, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
                clicks: 1, space: false, pressure: None,
            };
            let st = core.ui_state(false, false);
            let mut fx = core.dispatch(Event::PointerDown(ptr(from)), &st);
            let st = core.ui_state(false, false);
            fx.extend(core.dispatch(Event::PointerMove(ptr(to)), &st));
            let st = core.ui_state(false, false);
            fx.extend(core.dispatch(Event::PointerUp(ptr(to)), &st));

            assert!(
                !fx.iter().any(|e| matches!(e, Effect::Error(_))),
                "zoom {zoom}: commit must not be rejected with Invalid text scale: {fx:?}",
            );
            let n = core.board().unwrap().get("n").unwrap();
            let s = core.board().unwrap().get("s").unwrap();
            assert!(n.text_scale <= 1e6, "zoom {zoom}: stored text_scale {} <= 1e6", n.text_scale);
            assert!(n.text_scale > 999_000., "zoom {zoom}: scaled up to stored limit ({})", n.text_scale);
            assert!(n.stroke_width <= 4096., "zoom {zoom}: stored stroke_width {} <= 4096", n.stroke_width);
            assert!((s.width - 100. * (1e6 / 600_000.)).abs() < 1e-3, "zoom {zoom}: shape scaled by same clamped factor");
        }
    }

    #[test]
    fn multi_selection_overlay_follows_remote_preview_and_reuses_frame_for_draw_and_cursor() {
        // 1. Frame reuse across drawing + cursor lookup for a large loose selection (linear, cached).
        let items: Vec<_> = (0..1_000)
            .map(|i| {
                let mut n = item(&format!("n{i}"), Kind::Rectangle, (i % 50) as f64 * 20., (i / 50) as f64 * 20.);
                (n.width, n.height) = (10., 10.);
                n
            })
            .collect();
        let ids: Vec<String> = items.iter().map(|n| n.id.clone()).collect();
        let mut core = markup_board(items);
        core.selection = ids;
        let before = core.multi_frame_recomputes();
        let (rect, handles) = core.multi_selection_overlay().unwrap();
        assert_eq!(core.multi_selection_box(), Some(rect));
        assert_eq!(core.multi_selection_handles(), handles);
        let corner = [f64::from(rect[0] + rect[2]), f64::from(rect[1] + rect[3])];
        assert!(matches!(core.canvas_cursor(Some(corner), false), select::CanvasCursor::Resize(_)));
        assert_eq!(core.multi_frame_recomputes(), before + 1, "one computation shared by draw and cursor");

        // 2. Peer live move updates both the outline and handles together from rendered items.
        let mut a = item("a", Kind::Rectangle, 100., 100.);
        let mut b = item("b", Kind::Rectangle, 300., 100.);
        (a.width, a.height, b.width, b.height) = (100., 80., 100., 80.);
        let mut core = access::tests::core(1);
        core.dispatch(Event::Open(doc::Board::from_items("Live", vec![a, b], 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        core.board_id = Some("b-live".into());
        access::fixture_owner(&mut core, "b-live", &[]).unwrap();
        core.selection = vec!["a".into(), "b".into()];
        let session = core.sync.sessions.entry("b-live".into()).or_default();
        session.remote_previews.insert(
            "b".into(),
            live::ResolvedItemPreview::Move {
                first_id: "b".into(),
                base_first: [300., 100.],
                delta: [200., 0.],
            },
        );
        let (live_rect, live_handles) = core.multi_selection_overlay().unwrap();
        assert_eq!(live_rect, [100., 100., 500., 80.], "outline follows peer live move");
        assert!(
            live_handles.iter().any(|&[hx, hy]| (hx - 600.).abs() < 0.5 && (hy - 140.).abs() < 0.5),
            "right-middle handle follows peer live move: {live_handles:?}",
        );
    }

    #[test]
    fn ink_draw_path_one_undo() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Draw)), &state);
        drag(&mut core, &[[10., 10.], [20., 15.], [40., 30.], [60., 20.]]);
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ref_editor::Kind::Path);
        assert_eq!(items[0].points.len(), 4);
        assert!(items[0].ink.is_some());
        assert_eq!(items[0].pressures.as_ref().unwrap().len(), 4);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Undo), &state);
        assert!(core.board().unwrap().items().is_empty());
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn connector_follows_bound_item() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![
            item("a", ref_editor::Kind::Rectangle, 0., 0.),
            item("b", ref_editor::Kind::Rectangle, 400., 0.),
        ], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Connector)), &state);
        drag(&mut core, &[[100., 50.], [300., 50.], [500., 50.]]);
        let line = core.board().unwrap().items().into_iter()
            .find(|i| i.kind == ref_editor::Kind::Connector).cloned().unwrap();
        assert_eq!(line.start_binding.as_deref(), Some("a"));
        assert_eq!(line.end_binding.as_deref(), Some("b"));
        let span = line.points[1][0] - line.points[0][0];
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Select)), &state);
        drag(&mut core, &[[550., 80.], [575., 80.], [600., 80.]]);
        assert_eq!(core.board().unwrap().get("b").unwrap().x, 450.);
        let moved = core.board().unwrap().get(&line.id).unwrap();
        assert_eq!(moved.points[1][0] - moved.points[0][0], span + 50.);
    }

    #[test]
    fn text_selection_highlight_mirrors_with_the_flipped_view() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut t = item("t", ref_editor::Kind::Text, 100., 100.);
        t.text = "Hello world".into();
        let board = doc::Board::from_items("Board", vec![t.clone()], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.dispatch(Event::TextSelection(0..5), &Default::default());
        let [plain] = core.text_selection_rects(&t)[..] else { panic!("one rect") };
        assert!(plain.0[2] > 1.);
        core.camera = camera::Camera { x: 1000., y: 0., zoom: 1., flip_x: true };
        let [flipped] = core.text_selection_rects(&t)[..] else { panic!("one rect") };
        let r = plain.0;
        assert_eq!(flipped.0, [1000. - r[0] - r[2], r[1], r[2], r[3]]);
        // The caret too: it sits left of the mirrored glyph edge.
        core.dispatch(Event::TextSelection(5..5), &Default::default());
        let caret = core.text_selection_rects(&t)[0].0;
        core.camera = camera::Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let c = core.text_selection_rects(&t)[0].0;
        assert_eq!(caret[0], 1000. - c[0] - c[2]);
    }

    #[test]
    fn keep_size_note_moves_its_connector_without_rescaling_at_zoom_2() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut note = item("b", ref_editor::Kind::Note, 400., 0.);
        note.keep_screen_size = true;
        let mut line = item("l", ref_editor::Kind::Connector, 0., 0.);
        line.points = vec![[100., 50.], [450., 25.]];
        line.start_binding = Some("a".into());
        line.end_binding = Some("b".into());
        let board = doc::Board::from_items("Board", vec![item("a", ref_editor::Kind::Rectangle, 0., 0.), note, line], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.camera = camera::Camera { x: 0., y: 0., zoom: 2., flip_x: false };
        // At zoom 2 the note covers world 400..500 × 0..50, so screen 800..1000 × 0..100.
        drag(&mut core, &[[850., 40.], [900., 40.], [950., 40.]]);
        let b = core.board().unwrap().get("b").unwrap();
        assert_eq!((b.x, b.width), (450., 200.), "moved 50 world units, stored size kept");
        let moved = core.board().unwrap().get("l").unwrap();
        let a_on = text::on_screen(core.board().unwrap().get("a").unwrap(), 2.);
        let b_on = text::on_screen(b, 2.);
        let (exp_a, exp_b) = markup::resolve_connector_endpoints(&a_on, &b_on, markup::connector_gap(2.));
        assert!((moved.x + moved.points[0][0] - exp_a[0]).abs() < 1e-6, "start sits outside a's outline");
        assert!((moved.x + moved.points[1][0] - exp_b[0]).abs() < 1e-6, "end sits outside drawn note's outline at zoom 2");
        assert!(moved.x + moved.points[1][0] < 450., "end does not enter note");
        // The selection toolbar sits over the note as drawn, not over its stored 200 × 100 box.
        let tb = panels::selection::screen_box(core.board().unwrap().get("b").unwrap(), core.camera);
        assert_eq!((tb[0], tb[2]), (900., 200.));
        let hl = core.screen_rect(core.board().unwrap().get("b").unwrap());
        assert_eq!((hl[0], hl[2]), (900., 200.), "comment highlight wraps the drawn note");
    }

    #[test]
    fn ink_and_connector_preview_z_zoom_and_follow_all_transforms() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut a = item("a", ref_editor::Kind::Rectangle, 0., 0.);
        a.z = 10.;
        let mut b = item("b", ref_editor::Kind::Rectangle, 400., 0.);
        b.z = 12.;
        core.dispatch(Event::Open(doc::Board::from_items("Board", vec![a, b], 1).unwrap()), &Default::default());
        core.camera.zoom = 4.0;
        core.dispatch(Event::Set("penColor".into(), settings::Value::Text("#e06c75".into())), &Default::default());
        core.dispatch(Event::Set("penWidth".into(), settings::Value::Int(6)), &Default::default());

        // Freehand draw shows live preview, applies pen settings + zoom, and lands on top (max_z + 1).
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Draw)), &state);
        core.dispatch(Event::PointerDown(pointer([100., 100.])), &Default::default());
        core.dispatch(Event::PointerMove(pointer([160., 140.])), &Default::default());
        let preview = core.live_ink().expect("live ink");
        assert_eq!(preview.stroke, "#e06c75");
        assert!((preview.width - 3.).abs() < 1e-6);
        core.dispatch(Event::PointerUp(pointer([200., 180.])), &Default::default());
        assert!(core.board().unwrap().get(gesture::PREVIEW_CREATE_ID).is_none());
        let stroke = core.board().unwrap().items().into_iter().find(|n| n.kind == ref_editor::Kind::Path).unwrap();
        assert_eq!(stroke.z, 13.);
        assert_eq!(stroke.stroke, "#e06c75");
        assert!((stroke.stroke_width - 3.).abs() < 1e-6);

        // Connector shows live preview, lands on top, and follows resize, nudge, and arrange with hit-testable bounds.
        core.camera.zoom = 1.0;
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Connector)), &state);
        core.dispatch(Event::PointerDown(pointer([100., 50.])), &Default::default());
        core.dispatch(Event::PointerMove(pointer([500., 50.])), &Default::default());
        let conn_preview = core.board().unwrap().get(gesture::PREVIEW_CREATE_ID).expect("live connector preview");
        assert_eq!(conn_preview.kind, ref_editor::Kind::Connector);
        core.dispatch(Event::PointerUp(pointer([500., 50.])), &Default::default());
        let conn_id = core.board().unwrap().items().into_iter().find(|n| n.kind == ref_editor::Kind::Connector).unwrap().id.clone();
        assert_eq!(core.board().unwrap().get(&conn_id).unwrap().z, 14.);

        // Nudge `b` down by 100 and check connector bounds & hit-testing follow on the outlines.
        core.selection = vec!["b".into()];
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Nudge(0, 100)), &state);
        let conn = core.board().unwrap().get(&conn_id).unwrap();
        assert!(conn.height > 40., "connector height should expand on vertical nudge: {}", conn.height);
        assert!(conn.x >= 200., "connector start must stay outside `a` (0..200)");
        assert!(conn.x + conn.width <= 400., "connector end must stay outside `b` (400..600)");
        let mid = [conn.x + conn.width / 2., conn.y + conn.height / 2.];
        let all = core.board().unwrap().items();
        let hit_idx = select::hit_at(&all, mid, 1.0);
        assert_eq!(hit_idx.map(|i| all[i].id.as_str()), Some(conn_id.as_str()));

        // Arrange `a` and `b` horizontally aligned (Left): connector follows vertically between outlines.
        core.selection = vec!["a".into(), "b".into()];
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Arrange(arrange::Layout::Left)), &state);
        let conn = core.board().unwrap().get(&conn_id).unwrap();
        assert_eq!(core.board().unwrap().get("b").unwrap().x, 0.);
        assert!((conn.x - 100.).abs() < 1e-6);

        // Move `b` below `a` with clear space and resize `b` via properties width: connector recomputes to new outline.
        core.selection = vec!["b".into()];
        core.dispatch(
            Event::Ui(ui::Panel::Properties, "properties:y".into(), ui::Value::Text("200".into())),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(ui::Panel::Properties, "properties:width".into(), ui::Value::Text("400".into())),
            &Default::default(),
        );
        let b_now = core.board().unwrap().get("b").unwrap();
        let a_now = core.board().unwrap().get("a").unwrap();
        let conn = core.board().unwrap().get(&conn_id).unwrap();
        let (_, expected_end) = markup::resolve_connector_endpoints(a_now, b_now, markup::CONNECTOR_GAP_PX);
        let end_world_x = conn.x + conn.points[1][0];
        assert!((end_world_x - expected_end[0]).abs() < 1e-6, "end_world_x={end_world_x} expected={}", expected_end[0]);
    }

    #[test]
    fn connector_recomputes_live_on_move_resize_and_rotate() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut a = item("a", ref_editor::Kind::Rectangle, 0., 0.);
        a.width = 200.;
        a.height = 100.;
        let mut b = item("b", ref_editor::Kind::Rectangle, 400., 0.);
        b.width = 200.;
        b.height = 100.;
        core.dispatch(Event::Open(doc::Board::from_items("Board", vec![a, b], 1).unwrap()), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Connector)), &state);
        drag(&mut core, &[[100., 50.], [500., 50.]]);
        let conn_id = core.board().unwrap().items().into_iter()
            .find(|n| n.kind == ref_editor::Kind::Connector).unwrap().id.clone();

        // Initial endpoints sit 4px outside each box (a: x=204, b: x=396).
        let c0 = core.board().unwrap().get(&conn_id).unwrap();
        assert!((c0.x + c0.points[0][0] - 204.).abs() < 1e-6);
        assert!((c0.x + c0.points[1][0] - 396.).abs() < 1e-6);

        // Rotate `a` by 45 degrees via rotate drag: live preview and commit both clip to rotated outline.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Select)), &state);
        core.selection = vec!["a".into()];
        let top_zone = [100., -14.];
        core.dispatch(Event::PointerDown(pointer(top_zone)), &Default::default());
        // Drag 90° clockwise around center [100, 50] -> point [164, 50]
        core.dispatch(Event::PointerMove(pointer([164., 50.])), &Default::default());
        let a_prev = core.board().unwrap().get("a").unwrap();
        let c_prev = core.board().unwrap().get(&conn_id).unwrap();
        assert!(a_prev.rotation.abs() > 10., "a rotated in preview");
        // After 90° rotation, 200×100 rect becomes 100×200 visually -> right edge moves inward from x=200 to x=150!
        let start_x_prev = c_prev.x + c_prev.points[0][0];
        assert!((start_x_prev - 154.).abs() < 1.0, "preview start_x={start_x_prev} should sit at 150+4");
        core.dispatch(Event::PointerUp(pointer([164., 50.])), &Default::default());
        let c_rot = core.board().unwrap().get(&conn_id).unwrap();
        assert!((c_rot.x + c_rot.points[0][0] - 154.).abs() < 1.0, "committed start_x={}", c_rot.x + c_rot.points[0][0]);

        // Resize `b`'s left edge rightward by 40px: live preview updates connector end to 440 - 4 = 436.
        core.selection = vec!["b".into()];
        core.dispatch(Event::PointerDown(pointer([400., 50.])), &Default::default());
        core.dispatch(Event::PointerMove(pointer([440., 50.])), &Default::default());
        let c_res = core.board().unwrap().get(&conn_id).unwrap();
        assert!((c_res.x + c_res.points[1][0] - 436.).abs() < 1e-6);
        core.dispatch(Event::PointerUp(pointer([440., 50.])), &Default::default());
        let c_res_done = core.board().unwrap().get(&conn_id).unwrap();
        assert!((c_res_done.x + c_res_done.points[1][0] - 436.).abs() < 1e-6);
    }

    #[test]
    fn connector_tool_requires_two_distinct_items_and_highlights_target() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![
            item("a", ref_editor::Kind::Rectangle, 0., 0.),
            item("b", ref_editor::Kind::Rectangle, 400., 0.),
        ], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Connector)), &state);

        // 1. Press on empty canvas: no node, no undo entry, hint toast shown once.
        let fx1 = core.dispatch(Event::PointerDown(pointer([300., 300.])), &Default::default());
        core.dispatch(Event::PointerMove(pointer([500., 300.])), &Default::default());
        core.dispatch(Event::PointerUp(pointer([500., 300.])), &Default::default());
        assert!(fx1.iter().any(|e| matches!(e, Effect::Notice(_))), "first empty press shows hint");
        assert_eq!(core.board().unwrap().items().len(), 2);
        assert!(!core.board().unwrap().can_undo());

        // Second press on empty canvas does not repeat the hint toast.
        let fx2 = core.dispatch(Event::PointerDown(pointer([300., 300.])), &Default::default());
        core.dispatch(Event::PointerUp(pointer([300., 300.])), &Default::default());
        assert!(!fx2.iter().any(|e| matches!(e, Effect::Notice(_))), "hint shown only once");

        // 2. Press on item `a`, drag to empty canvas and release: cancels cleanly (no node, no undo).
        core.dispatch(Event::PointerDown(pointer([100., 50.])), &Default::default());
        core.dispatch(Event::PointerMove(pointer([300., 300.])), &Default::default());
        assert_eq!(core.connector_hover_target(), None);
        assert!(core.board().unwrap().get(gesture::PREVIEW_CREATE_ID).is_some());
        core.dispatch(Event::PointerUp(pointer([300., 300.])), &Default::default());
        assert!(core.board().unwrap().get(gesture::PREVIEW_CREATE_ID).is_none());
        assert_eq!(core.board().unwrap().items().len(), 2);
        assert!(!core.board().unwrap().can_undo());

        // 3. Press on `a`, release on `a` (same item): cancels cleanly.
        drag(&mut core, &[[50., 50.], [150., 50.]]);
        assert_eq!(core.board().unwrap().items().len(), 2);
        assert!(!core.board().unwrap().can_undo());

        // 4. Press on `a`, hover over `b` (highlighted), release on `b`: commits in one undo step.
        core.dispatch(Event::PointerDown(pointer([100., 50.])), &Default::default());
        core.dispatch(Event::PointerMove(pointer([500., 50.])), &Default::default());
        assert_eq!(core.connector_hover_target(), Some("b"));
        core.dispatch(Event::PointerUp(pointer([500., 50.])), &Default::default());
        assert_eq!(core.connector_hover_target(), None);
        assert_eq!(core.board().unwrap().items().len(), 3);
        assert!(core.board().unwrap().can_undo());

        // 5. Same rules apply on touch (`coarse_pointer = true`).
        core.set_coarse_pointer(true);
        drag(&mut core, &[[300., 300.], [500., 300.]]);
        assert_eq!(core.board().unwrap().items().len(), 3, "touch empty drag creates nothing");
        drag(&mut core, &[[100., 50.], [300., 300.]]);
        assert_eq!(core.board().unwrap().items().len(), 3, "touch release on empty cancels");
        drag(&mut core, &[[500., 50.], [100., 50.]]);
        assert_eq!(core.board().unwrap().items().len(), 4, "touch drag between items commits");
    }

    #[test]
    fn connector_endpoint_drag_reattaches_or_snaps_back() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![
            item("a", ref_editor::Kind::Rectangle, 0., 0.),
            item("b", ref_editor::Kind::Rectangle, 400., 0.),
            item("c", ref_editor::Kind::Rectangle, 400., 300.),
        ], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Connector)), &state);
        drag(&mut core, &[[100., 50.], [500., 50.]]);
        let conn_id = core.board().unwrap().items().into_iter()
            .find(|n| n.kind == ref_editor::Kind::Connector).unwrap().id.clone();

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Select)), &state);
        core.selection = vec![conn_id.clone()];
        let conn_before = core.board().unwrap().get(&conn_id).unwrap().clone();
        let end_pt = [conn_before.x + conn_before.points[1][0], conn_before.y + conn_before.points[1][1]];

        // Drop end handle on empty canvas -> snaps back, no extra undo step.
        core.dispatch(Event::PointerDown(pointer(end_pt)), &Default::default());
        core.dispatch(Event::PointerMove(pointer([300., 250.])), &Default::default());
        assert_eq!(core.connector_hover_target(), None);
        core.dispatch(Event::PointerUp(pointer([300., 250.])), &Default::default());
        assert_eq!(core.board().unwrap().get(&conn_id).unwrap(), &conn_before);

        // Drop end handle on `a` (same as start_binding) -> snaps back.
        core.dispatch(Event::PointerDown(pointer(end_pt)), &Default::default());
        core.dispatch(Event::PointerMove(pointer([100., 50.])), &Default::default());
        assert_eq!(core.connector_hover_target(), None);
        core.dispatch(Event::PointerUp(pointer([100., 50.])), &Default::default());
        assert_eq!(core.board().unwrap().get(&conn_id).unwrap(), &conn_before);

        // Dragging connector body alone does not detach bindings.
        let mid = [conn_before.x + conn_before.width / 2., conn_before.y + conn_before.height / 2.];
        drag(&mut core, &[mid, [mid[0], mid[1] + 80.]]);
        assert_eq!(core.board().unwrap().get(&conn_id).unwrap(), &conn_before);

        // Drag end handle onto `c` -> highlights `c`, commits re-attachment in one undo step.
        core.dispatch(Event::PointerDown(pointer(end_pt)), &Default::default());
        core.dispatch(Event::PointerMove(pointer([500., 350.])), &Default::default());
        assert_eq!(core.connector_hover_target(), Some("c"));
        core.dispatch(Event::PointerUp(pointer([500., 350.])), &Default::default());
        let after = core.board().unwrap().get(&conn_id).unwrap();
        assert_eq!(after.start_binding.as_deref(), Some("a"));
        assert_eq!(after.end_binding.as_deref(), Some("c"));
        // One undo restores binding back to `b`.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Undo), &state);
        assert_eq!(core.board().unwrap().get(&conn_id).unwrap().end_binding.as_deref(), Some("b"));
    }

    #[test]
    fn delete_and_cut_cascade_bound_connectors_in_one_undo_step() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let board = doc::Board::from_items("Board", vec![
            item("a", ref_editor::Kind::Rectangle, 0., 0.),
            item("b", ref_editor::Kind::Rectangle, 400., 0.),
        ], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Tool(crate::tool::Tool::Connector)), &state);
        drag(&mut core, &[[100., 50.], [500., 50.]]);
        let conn_id = core.board().unwrap().items().into_iter()
            .find(|n| n.kind == ref_editor::Kind::Connector).unwrap().id.clone();

        // Delete `a` -> removes BOTH `a` and its connector in ONE undo step; Undo restores both.
        core.selection = vec!["a".into()];
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(action::Action::Delete), &state);
        assert!(core.board().unwrap().get("a").is_none());
        assert!(core.board().unwrap().get(&conn_id).is_none());
        assert!(core.board().unwrap().get("b").is_some());
        core.dispatch(Event::Run(action::Action::Undo), &state);
        assert!(core.board().unwrap().get("a").is_some());
        assert!(core.board().unwrap().get(&conn_id).is_some());

        // Cut `b` -> removes BOTH `b` and its connector in ONE undo step; Undo restores both.
        core.selection = vec!["b".into()];
        core.dispatch(Event::Run(action::Action::Cut), &state);
        assert!(core.board().unwrap().get("b").is_none());
        assert!(core.board().unwrap().get(&conn_id).is_none());
        core.dispatch(Event::Run(action::Action::Undo), &state);
        assert!(core.board().unwrap().get("b").is_some());
        assert!(core.board().unwrap().get(&conn_id).is_some());

        // Duplicate only `a` + connector (one end missing) -> drops connector; only `a` is duplicated.
        core.selection = vec!["a".into(), conn_id.clone()];
        core.dispatch(Event::Run(action::Action::Duplicate), &state);
        let conn_count = core.board().unwrap().items().into_iter()
            .filter(|n| n.kind == ref_editor::Kind::Connector).count();
        assert_eq!(conn_count, 1, "duplicating one end + connector drops the connector");
        assert_eq!(core.board().unwrap().items().len(), 4, "only item `a` was duplicated");
    }

    #[test]
    fn icons_referenced_exist() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let src_dir = root.join("src");
        let icons_dir = root.join("../../spikes/gpui-native/assets/icons");
        let mut files = Vec::new();
        collect_rs_files(&src_dir, &mut files);
        let mut checked = 0usize;
        for file in files {
            let text = std::fs::read_to_string(&file).expect("read rs file");
            for icon in extract_svg_literals(&text) {
                let target = icons_dir.join(&icon);
                assert!(
                    target.is_file(),
                    "icon {icon:?} referenced in {} is missing from {}",
                    file.display(),
                    icons_dir.display(),
                );
                checked += 1;
            }
        }
        assert!(checked > 20, "expected icon references in ref-core/src, found {checked}");
    }

    #[test]
    fn canvas_cursor_reports_rotate_and_clears_for_locked_edit_and_crop() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut img = item("img", ref_editor::Kind::Image, 100., 100.);
        img.width = 200.;
        img.height = 100.;
        let board = doc::Board::from_items("Board", vec![img], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
        core.dispatch(Event::PointerUp(pointer([150., 150.])), &state);

        // Top rotate zone (14 px above [200, 100]) shows Rotate(0°); top edge handle shows Resize(90°).
        assert_eq!(core.canvas_cursor(Some([200., 86.]), false), select::CanvasCursor::Rotate(0.0));
        assert_eq!(core.canvas_cursor(Some([200., 100.]), false), select::CanvasCursor::Resize(90.0));
        // Outside each corner shows that corner's angled Rotate cursor; corner handle itself still resizes.
        assert_eq!(core.canvas_cursor(Some([86., 86.]), false), select::CanvasCursor::Rotate(315.0));
        assert_eq!(core.canvas_cursor(Some([314., 86.]), false), select::CanvasCursor::Rotate(45.0));
        assert_eq!(core.canvas_cursor(Some([314., 214.]), false), select::CanvasCursor::Rotate(135.0));
        assert_eq!(core.canvas_cursor(Some([86., 214.]), false), select::CanvasCursor::Rotate(225.0));
        assert_eq!(core.canvas_cursor(Some([100., 100.]), false), select::CanvasCursor::Resize(45.0));
        assert_eq!(core.canvas_cursor(Some([50., 50.]), false), select::CanvasCursor::Default);

        // While cropping, no rotate cursor.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Crop), &state);
        assert_eq!(core.canvas_cursor(Some([200., 86.]), false), select::CanvasCursor::Default);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Crop), &state);

        // While text-editing, no rotate cursor.
        core.dispatch(Event::TextStart, &Default::default());
        assert_eq!(core.canvas_cursor(Some([200., 86.]), false), select::CanvasCursor::Default);
        core.dispatch(Event::TextEnd, &Default::default());

        // Locked item gets no rotate cursor.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ToggleLock), &state);
        assert_eq!(core.canvas_cursor(Some([200., 86.]), false), select::CanvasCursor::Default);
    }

    #[test]
    fn settings_apply_immediately_and_persist_across_restart() {
        use std::sync::Arc;
        #[derive(Clone, Default)]
        struct SharedStore(Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>);
        impl Store for SharedStore {
            fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.lock().unwrap().get(name).cloned() }
            fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
                self.0.lock().unwrap().insert(name.into(), bytes.to_vec());
                Ok(())
            }
        }
        let shared = SharedStore::default();
        let mut core = Core::new(Box::new(shared.clone()), 1);
        let mut gif = item("g1", ref_editor::Kind::Gif, 0., 0.);
        gif.asset = Some("a".repeat(64));
        let mut note = item("n1", ref_editor::Kind::Note, 50., 50.);
        note.text = "Hello world".into();
        let board = doc::Board::from_items("Board", vec![gif, note], 1).unwrap();
        let open_effects = core.dispatch(Event::Open(board), &Default::default());
        assert!(open_effects.iter().any(|e| matches!(e, Effect::Media { id, playing: true, .. } if id == "g1")));
        assert!(core.item_is_playing("g1"));

        let state = core.ui_state(false, false);
        // Appearance (light studio), canvas grid (lines), custom background, texture budget, selectAllOnEdit, pen settings, autoplay off.
        core.dispatch(Event::Set("theme".into(), settings::Value::Text("light".into())), &state);
        assert!(core.is_light_theme());
        let style = core.canvas_style();
        assert!(style.light_ui && !style.dark_canvas);
        assert_eq!(style.void_color, theme::VOID_LIGHT);

        core.dispatch(Event::Set("canvasBackground".into(), settings::Value::Text("#123456".into())), &state);
        let style = core.canvas_style();
        assert_eq!(style.void_color, 0x1234_56ff);
        assert_eq!(style.sheet_fill, 0x1234_56ff);
        assert!(style.dark_canvas);

        core.dispatch(Event::Set("grid".into(), settings::Value::Text("lines".into())), &state);
        assert_eq!(core.canvas_style().grid_style, Some(2));
        core.dispatch(Event::Set("grid".into(), settings::Value::Text("none".into())), &state);
        assert_eq!(core.canvas_style().grid_style, None);

        core.dispatch(Event::Set("penColor".into(), settings::Value::Text("#ff3366".into())), &state);
        core.dispatch(Event::Set("penWidth".into(), settings::Value::Int(7)), &state);
        core.dispatch(Event::Set("userColor".into(), settings::Value::Text("#44bb88".into())), &state);
        core.dispatch(Event::Set("selectAllOnEdit".into(), settings::Value::Bool(true)), &state);
        let automatic_texture_budget = core.texture_budget_bytes();
        core.dispatch(Event::Set("textureBudget".into(), settings::Value::Int(384)), &state);
        let pause_effects = core.dispatch(Event::Set("autoplayMedia".into(), settings::Value::Bool(false)), &state);
        assert!(pause_effects.iter().any(|e| matches!(e, Effect::Media { id, playing: false, .. } if id == "g1")));
        assert!(!core.item_is_playing("g1"));
        assert_eq!(core.initial_edit_selection("n1"), 0..11);
        let expected_budget = if cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")) {
            automatic_texture_budget
        } else {
            384 * TEXTURE_MIB
        };
        assert_eq!(core.texture_budget_bytes(), expected_budget);

        // Draw tool uses configured penColor and penWidth and spawns above existing z.
        core.dispatch(Event::Run(Action::Tool(crate::tool::Tool::Draw)), &state);
        drag(&mut core, &[[10., 10.], [30., 25.], [60., 40.]]);
        let path = core.board().unwrap().items().into_iter().find(|i| i.kind == ref_editor::Kind::Path).unwrap();
        assert_eq!(path.stroke, "#ff3366");
        assert_eq!(path.stroke_width, 7.0);

        // Restart from the persisted store: every setting is still applied.
        let mut restarted = Core::new(Box::new(shared), 2);
        assert!(restarted.is_light_theme());
        assert_eq!(restarted.canvas_style().void_color, 0x1234_56ff);
        assert_eq!(restarted.canvas_style().grid_style, None);
        assert_eq!(restarted.pen_color(), "#ff3366");
        assert_eq!(restarted.pen_width(), 7.0);
        assert_eq!(restarted.user_color(), "#44bb88");
        assert!(!restarted.autoplay_media());
        assert!(matches!(restarted.settings().get("textureBudget"), Some(settings::Value::Int(384))));
        assert_eq!(restarted.texture_budget_bytes(), expected_budget);
        let mut gif2 = item("g2", ref_editor::Kind::Gif, 0., 0.);
        gif2.asset = Some("b".repeat(64));
        let open2 = restarted.dispatch(Event::Open(doc::Board::from_items("B2", vec![gif2], 2).unwrap()), &Default::default());
        assert!(!open2.iter().any(|e| matches!(e, Effect::Media { playing: true, .. })));
    }

    #[test]
    fn unified_keymap_shortcuts_and_ui_keys() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut vid = item("v1", ref_editor::Kind::Video, 100., 100.);
        vid.asset = Some("a".repeat(64));
        let mut tbl = crate::tool::place(crate::tool::Tool::Table, [400., 200.], 1., 0).unwrap();
        tbl.id = "t1".into();
        let rect = item("r1", ref_editor::Kind::Rectangle, 50., 300.);
        let board = doc::Board::from_items("Board", vec![vid, tbl, rect], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);

        // Keymap alignments: Cmd+O optimizes canvas, Cmd+L opens file, Shift+Cmd+B toggles Always on bottom, Alt+Cmd+B opens library, Shift+? opens shortcuts.
        let mk = |key: &str, cmd: bool, shift: bool| keys::Chord { key: key.into(), cmd, ctrl: false, alt: false, shift };
        assert_eq!(keys::resolve(&mk("o", true, false), &state), Some(Action::OptimizeCanvas));
        assert_eq!(keys::resolve(&mk("l", true, false), &state), Some(Action::ImportFile));
        assert_eq!(keys::resolve(&mk("b", true, true), &state), Some(Action::AlwaysOnBottom));
        assert_eq!(
            keys::resolve(&keys::Chord { key: "b".into(), cmd: true, ctrl: false, alt: true, shift: false }, &state),
            Some(Action::OpenLibrary),
        );
        assert_eq!(keys::resolve(&mk("?", false, true), &state), Some(Action::OpenShortcuts));
        assert_eq!(keys::resolve(&mk("/", false, true), &state), Some(Action::OpenShortcuts));

        // Arrow nudge moves exact 1px even when snap-to-grid is enabled.
        core.selection = vec!["r1".into()];
        core.dispatch(Event::Set("snap".into(), settings::Value::Bool(true)), &state);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Nudge(1, 0)), &state);
        assert_eq!(core.board().unwrap().get("r1").unwrap().x, 51.);

        // Double-clicking a video opens the media player (on the release: a press that drags moves it).
        let mut dbl = pointer([150., 150.]);
        dbl.clicks = 2;
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(dbl.clone()), &state);
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerUp(dbl), &state);
        assert_eq!(core.media.active.as_deref(), Some("v1"));

        // TextKey handles Escape and Cmd+Enter to end inline text editing without hijacking other keys.
        assert_eq!(core.dispatch(Event::TextKey(mk("escape", false, false)), &state), vec![Effect::EndEdit]);
        assert_eq!(core.dispatch(Event::TextKey(mk("enter", true, false)), &state), vec![Effect::EndEdit]);
        assert!(core.dispatch(Event::TextKey(mk("a", true, false)), &state).is_empty());

        // Table UiKey Tab commits and moves focus to the next cell; Escape focuses canvas.
        core.selection = vec!["t1".into()];
        let tab_fx = core.dispatch(Event::UiKey {
            panel: ui::Panel::Table,
            id: "table:cell:t1:0:0".into(),
            chord: mk("tab", false, false),
            text: "Hero".into(),
        }, &state);
        assert!(tab_fx.contains(&Effect::FocusUi(Some("table:cell:t1:0:1".into()))));
        assert_eq!(core.board().unwrap().get("t1").unwrap().table.as_ref().unwrap().rows[0][0].text, "Hero");
        let esc_fx = core.dispatch(Event::UiKey {
            panel: ui::Panel::Table,
            id: "table:cell:t1:0:1".into(),
            chord: mk("escape", false, false),
            text: String::new(),
        }, &state);
        assert_eq!(esc_fx, vec![Effect::FocusUi(None)]);

        // Comments UiKey Cmd+Enter posts comment directly to CommentsDoc without mutating item.comment.
        core.selection = vec!["r1".into()];
        let post_fx = core.dispatch(Event::UiKey {
            panel: ui::Panel::Comments,
            id: "comments:draft:r1".into(),
            chord: mk("enter", true, false),
            text: "Check rim light".into(),
        }, &state);
        assert!(post_fx.contains(&Effect::View));
        let thread = panels::comments::effective_thread(&core, "r1").expect("effective thread");
        assert!(thread.entries.iter().any(|e| e.text == "Check rim light"));

        // Layers DoubleClick selects and focuses the item in core.
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &state);
        let cam_before = core.camera();
        let dbl_fx = core.dispatch(
            Event::Ui(ui::Panel::Layers, "layers:item:r1".into(), ui::Value::DoubleClick),
            &state,
        );
        assert_eq!(core.selection(), &["r1".to_string()]);
        assert!(dbl_fx.contains(&Effect::Selection));
        assert_ne!(core.camera(), cam_before);
    }

    #[test]
    fn crop_reset_transform_duplicate_eyedropper_text_props_and_pinch() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut img = item("img1", ref_editor::Kind::Image, 100., 100.);
        img.width = 200.;
        img.height = 100.;
        img.rotation = 90.;
        img.flip_x = true;
        img.crop = Some([0.2, 0.1, 0.5, 0.5]);
        img.asset = Some("c".repeat(64));
        let mut txt = crate::tool::place(crate::tool::Tool::Text, [400., 100.], 1., 0).unwrap();
        txt.id = "txt1".into();
        let mut rect = item("r1", ref_editor::Kind::Rectangle, 50., 300.);
        rect.fill = "#224466".into();
        let board = doc::Board::from_items("Board", vec![img.clone(), txt, rect], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);

        // 3. Context Menu & Main Menu Crop / Reset Crop / Reset Transform / Board comments work.
        core.selection = vec!["img1".into()];
        core.dispatch(Event::Ui(ui::Panel::ContextMenu, "ctx:crop".into(), ui::Value::Click), &state);
        assert!(core.cropping());
        core.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:img:crop".into(), ui::Value::Click), &state);
        assert!(!core.cropping());
        core.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:img:reset-crop".into(), ui::Value::Click), &state);
        assert_eq!(core.board().unwrap().get("img1").unwrap().crop, None);
        core.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:img:reset".into(), ui::Value::Click), &state);
        let reset = core.board().unwrap().get("img1").unwrap();
        assert_eq!(reset.rotation, 0.);
        assert!(!reset.flip_x);
        core.dispatch(Event::Ui(ui::Panel::ContextMenu, "ctx:comments".into(), ui::Value::Click), &state);
        assert_eq!(core.dialog, Some(ui::Panel::Comments));

        // 4. Duplicate sets library.dirty for autosave.
        core.library.dirty = false;
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Duplicate), &state);
        assert!(core.library.dirty);

        // 5. Eyedropper UV math + 0-selection swatch spawn + lock respect.
        let uv = eyedropper_uv(&img, [200., 150.]);
        assert!((uv[0] - 0.45).abs() < 1e-6 && (uv[1] - 0.35).abs() < 1e-6);
        core.selection.clear();
        core.tool = crate::tool::Tool::Eyedropper;
        let state = core.ui_state(false, false);
        let mut alt = pointer([150., 150.]);
        alt.alt = true;
        let fx = core.dispatch(Event::PointerDown(alt), &state);
        assert!(fx.iter().any(|e| matches!(e, Effect::PickPixel { asset, .. } if asset.len() == 64)));
        let fx_px = core.dispatch(Event::Pixel([0xaa, 0xbb, 0xcc, 0xff]), &state);
        assert!(fx_px.contains(&Effect::Copy("#aabbcc".into())));
        assert_eq!(core.tool, crate::tool::Tool::Select);
        let swatch = core.board().unwrap().get(&core.selection[0]).unwrap();
        assert_eq!(swatch.kind, ref_editor::Kind::Swatch);
        assert_eq!(swatch.fill, "#aabbcc");

        // Plain click copies and keeps sampling; Shift+click drops one-undo chip; Esc leaves the tool.
        core.tool = crate::tool::Tool::Eyedropper;
        core.selection.clear();
        let state = core.ui_state(false, false);
        let count = core.board().unwrap().items().len();
        core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
        let fx = core.dispatch(Event::Pixel([0x10, 0x20, 0x30, 0xff]), &state);
        assert!(fx.contains(&Effect::Copy("#102030".into())));
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("#102030"))));
        assert_eq!(core.tool, crate::tool::Tool::Eyedropper);
        assert_eq!(core.board().unwrap().items().len(), count);
        let mut shift = pointer([150., 150.]);
        shift.shift = true;
        core.dispatch(Event::PointerDown(shift), &state);
        assert_eq!(core.tool, crate::tool::Tool::Eyedropper);
        assert_eq!(core.board().unwrap().items().len(), count + 1);
        let chip = core.board().unwrap().get(&core.selection[0]).unwrap();
        assert_eq!((chip.kind, chip.fill.as_str(), chip.text.as_str()), (ref_editor::Kind::Chip, "#aabbcc", "#AABBCC"));
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(core.board().unwrap().items().len(), count);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ClearSelection), &state);
        assert_eq!(core.tool, crate::tool::Tool::Select);

        // Locked item is not overwritten by eyedropper.
        core.selection = vec!["r1".into()];
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ToggleLock), &state);
        core.tool = crate::tool::Tool::Eyedropper;
        let locked_fx = core.dispatch(Event::Pixel([0x11, 0x22, 0x33, 0xff]), &state);
        assert_eq!(core.board().unwrap().get("r1").unwrap().fill, "#224466");
        assert!(locked_fx.contains(&Effect::Copy("#112233".into())));

        // 6. Text Properties font & padding work on brand-new Text (text_format: None) and Show background reads false.
        core.selection = vec!["txt1".into()];
        core.dialog = Some(ui::Panel::Properties);
        let props = core.panel(ui::Panel::Properties).unwrap();
        assert!(matches!(props.find("properties:text:background").unwrap().widget, ui::Widget::Toggle { value: false, .. }));
        core.dispatch(Event::Ui(ui::Panel::Properties, "properties:text:font".into(), ui::Value::Text("Open Sans".into())), &state);
        core.dispatch(Event::Ui(ui::Panel::Properties, "properties:text:pad-x".into(), ui::Value::Text("20".into())), &state);
        core.dispatch(Event::Ui(ui::Panel::Properties, "properties:text:pad-y".into(), ui::Value::Text("14px".into())), &state);
        let updated_txt = core.board().unwrap().get("txt1").unwrap();
        let fmt = updated_txt.text_format.as_ref().expect("text_format initialized");
        assert_eq!(fmt.runs[0].font, "Open Sans");
        assert_eq!(fmt.padding, [20., 14.]);

        // 7. Pinch-to-zoom routes through core and respects canvas lock & slideshow.
        let zoom_before = core.camera().zoom;
        let fx_pinch = core.dispatch(Event::Pinch { at: [400., 300.], delta: 0.25, alt: false }, &state);
        assert_eq!(fx_pinch, vec![Effect::View]);
        assert!(core.camera().zoom > zoom_before);
        let zoom_after = core.camera().zoom;
        core.dispatch(Event::Set("canvasLocked".into(), settings::Value::Bool(true)), &state);
        let fx_locked = core.dispatch(Event::Pinch { at: [400., 300.], delta: 0.5, alt: false }, &state);
        assert!(fx_locked.is_empty());
        assert_eq!(core.camera().zoom, zoom_after);
    }

    #[test]
    fn capture_region_emits_effect_adds_undoable_image_and_handles_cancel() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        library::create(&mut core, "Capture board", "");
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());

        // Action, shortcut, Insert menu, and empty-canvas context menu all emit Effect::CaptureRegion.
        let state = core.ui_state(false, false);
        assert_eq!(core.dispatch(Event::Run(Action::CaptureRegion), &state), vec![Effect::CaptureRegion]);
        let chord = keys::parse_for("shift+mod+x", core.platform).unwrap();
        assert_eq!(core.dispatch(Event::Key(chord), &state), vec![Effect::CaptureRegion]);
        let fx_menu = core.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:insert:capture".into(), ui::Value::Click), &state);
        assert!(fx_menu.contains(&Effect::CaptureRegion), "{fx_menu:?}");
        core.dispatch(Event::Ui(ui::Panel::ContextMenu, "ctx:open:100,100".into(), ui::Value::Click), &state);
        let fx_ctx = core.dispatch(Event::Ui(ui::Panel::ContextMenu, "ctx:capture".into(), ui::Value::Click), &state);
        assert!(fx_ctx.contains(&Effect::CaptureRegion), "{fx_ctx:?}");

        // Cancelled capture adds nothing and reports no error.
        let fx_cancel = core.dispatch(Event::CapturedRegion(Ok(None)), &state);
        assert!(fx_cancel.is_empty(), "{fx_cancel:?}");
        assert!(core.board().unwrap().items().is_empty());

        // Permission/tool error reports an error toast and adds nothing.
        let fx_err = core.dispatch(Event::CapturedRegion(Err("Allow Screen Recording".into())), &state);
        assert!(fx_err.iter().any(|e| matches!(e, Effect::Error(m) if m.contains("Screen Recording"))));
        assert!(core.board().unwrap().items().is_empty());

        // Valid captured PNG adds one centered, stored, undoable image item.
        let png = {
            let img = image::RgbaImage::from_pixel(40, 20, image::Rgba([80, 160, 240, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        let fx_ok = core.dispatch(Event::CapturedRegion(Ok(Some(png))), &state);
        assert!(fx_ok.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 1)), "{fx_ok:?}");
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        let img_item = items[0];
        assert_eq!(img_item.kind, ref_editor::Kind::Image);
        assert_eq!((img_item.width, img_item.height), (40., 20.));
        assert!(img_item.asset.is_some());
        let center = core.camera().to_world([400., 300.]);
        assert!((img_item.x + img_item.width / 2. - center[0]).abs() < 0.01);
        assert!((img_item.y + img_item.height / 2. - center[1]).abs() < 0.01);

        // Undo removes the captured image in one step.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert!(core.board().unwrap().items().is_empty());
    }

    #[test]
    fn alt_wheel_crop_scale_follows_invert_zoom_and_keys_close_its_undo_group() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut img = item("img", ref_editor::Kind::Image, 100., 100.);
        img.width = 200.;
        img.height = 100.;
        img.crop = Some([0.25, 0.25, 0.5, 0.5]);
        let board = doc::Board::from_items("Board", vec![img], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        let wheel = |core: &mut Core| {
            core.dispatch(Event::Wheel(gesture::Wheel { at: [200., 150.], dx: 0., dy: -100., ctrl: false, shift: false, alt: true, lines: false, precise: false }), &state);
            core.board().unwrap().get("img").unwrap().crop.unwrap()[2]
        };
        // Wheel up zooms in on the canvas, so it scales the image up (smaller crop window)...
        assert!(wheel(&mut core) < 0.5);
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().get("img").unwrap().crop, Some([0.25, 0.25, 0.5, 0.5]));
        // ...and with inverted zoom it goes the other way, as the canvas does.
        core.dispatch(Event::Set("invertZoom".into(), settings::Value::Bool(true)), &state);
        assert!(wheel(&mut core) > 0.5);
        core.dispatch(Event::Set("invertZoom".into(), settings::Value::Bool(false)), &state);
        // Typing (shortcut, panel key, text commit) ends the wheel run's undo group.
        for event in [
            Event::Key(keys::parse("escape").unwrap()),
            Event::UiKey { panel: ui::Panel::Properties, id: "properties:x".into(), chord: keys::parse("a").unwrap(), text: "a".into() },
            Event::Text("img".into(), "x".into()),
        ] {
            wheel(&mut core);
            assert!(core.crop_scale_group.is_some());
            core.dispatch(event, &state);
            assert!(core.crop_scale_group.is_none());
        }
    }

    #[test]
    fn crop_pan_and_scale_gestures_keep_frame_fixed_and_undo_in_one_step() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut img = item("img", ref_editor::Kind::Image, 100., 100.);
        img.width = 200.;
        img.height = 100.;
        img.crop = Some([0.25, 0.25, 0.5, 0.5]);
        let board = doc::Board::from_items("Board", vec![img], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["img".into()];
        let state = core.ui_state(false, false);

        // 1. Enter crop mode: hovering inside crop frame shows Grab cursor, outside stays Default.
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(core.cropping());
        assert_eq!(core.canvas_cursor(Some([200., 150.]), false), select::CanvasCursor::Grab);
        assert_eq!(core.canvas_cursor(Some([100., 100.]), false), select::CanvasCursor::Default); // top-left crop handle

        // Multi-step drag inside crop frame pans the image under the fixed frame and commits as 1 undo step.
        core.dispatch(Event::PointerDown(pointer([200., 150.])), &state);
        core.dispatch(Event::PointerMove(pointer([220., 150.])), &state);
        assert_eq!(core.canvas_cursor(Some([220., 150.]), false), select::CanvasCursor::Grabbing);
        core.dispatch(Event::PointerMove(pointer([240., 140.])), &state);
        core.dispatch(Event::PointerUp(pointer([240., 140.])), &state);
        let after_pan = core.board().unwrap().get("img").unwrap().clone();
        assert_eq!((after_pan.x, after_pan.y, after_pan.width, after_pan.height), (100., 100., 200., 100.));
        // The source follows the drag by (+40, -10) behind the fixed crop window.
        for (a, e) in after_pan.crop.unwrap().iter().zip([0.15, 0.30, 0.5, 0.5]) {
            assert!((a - e).abs() < 1e-9, "after_pan={:?}", after_pan.crop);
        }
        // Single Undo restores original crop completely.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("img").unwrap().crop, Some([0.25, 0.25, 0.5, 0.5]));
        assert!(!core.board().unwrap().can_undo());

        // 2. Pinch in crop mode (multiple steps) scales around cursor, keeps frame fixed, and merges into 1 undo step.
        let cam_before = core.camera();
        for _ in 0..4 {
            core.dispatch(Event::Pinch { at: [250., 125.], delta: 0.2, alt: false }, &state);
        }
        assert_eq!(core.camera(), cam_before);
        let after_pinch = core.board().unwrap().get("img").unwrap().clone();
        assert_eq!((after_pinch.x, after_pinch.y, after_pinch.width, after_pinch.height), (100., 100., 200., 100.));
        let pc = after_pinch.crop.unwrap();
        assert!(pc[2] < 0.5 && pc[3] < 0.5);
        // The source UV under the cursor stays pinned.
        assert!((pc[0] + pc[2] * 0.75 - 0.625).abs() < 1e-9
            && (pc[1] + pc[3] * 0.25 - 0.375).abs() < 1e-9, "{pc:?}");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("img").unwrap().crop, Some([0.25, 0.25, 0.5, 0.5]));
        assert!(!core.board().unwrap().can_undo());

        // 3. Exit crop mode: Alt+wheel (multiple ticks) scales cropped image in 1 undo step, while plain wheel zooms canvas.
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(!core.cropping());
        for _ in 0..3 {
            core.dispatch(
                Event::Wheel(gesture::Wheel {
                    at: [200., 150.],
                    dx: 0.,
                    dy: -100.,
                    ctrl: false,
                    shift: false,
                    alt: true,
                    lines: false, precise: false,
                }),
                &state,
            );
        }
        assert_eq!(core.camera(), cam_before);
        let after_wheel = core.board().unwrap().get("img").unwrap().clone();
        assert_eq!((after_wheel.x, after_wheel.y, after_wheel.width, after_wheel.height), (100., 100., 200., 100.));
        assert!(after_wheel.crop.unwrap()[2] < 0.5);
        // Single Undo reverts all 3 wheel ticks at once.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("img").unwrap().crop, Some([0.25, 0.25, 0.5, 0.5]));
        assert!(!core.board().unwrap().can_undo());

        // 4. Held-V drag (PureRef pan cropping) outside crop mode on a rotated cropped image pans in 1 undo
        // step without moving the frame.
        let mut rot = core.board().unwrap().get("img").unwrap().clone();
        rot.rotation = 90.0;
        core.commit_board(Command::Put { items: vec![rot] });
        let mut down = pointer([200., 150.]);
        down.held = Some('v');
        let mut moved = pointer([200., 190.]); // +40 world Y = +40 local X at 90 deg CW
        moved.held = Some('v');
        core.dispatch(Event::PointerDown(down), &state);
        core.dispatch(Event::PointerMove(moved), &state);
        core.dispatch(Event::PointerUp(moved), &state);
        let after_rot_pan = core.board().unwrap().get("img").unwrap().clone();
        assert_eq!((after_rot_pan.x, after_rot_pan.y, after_rot_pan.width, after_rot_pan.height, after_rot_pan.rotation), (100., 100., 200., 100., 90.0));
        for (a, e) in after_rot_pan.crop.unwrap().iter().zip([0.15, 0.25, 0.5, 0.5]) {
            assert!((a - e).abs() < 1e-9, "after_rot_pan={:?}", after_rot_pan.crop);
        }
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("img").unwrap().crop, Some([0.25, 0.25, 0.5, 0.5]));

        // 5. In crop mode a plain pinch away from the image still zooms the canvas.
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(core.cropping());
        core.dispatch(Event::Pinch { at: [700., 500.], delta: 0.2, alt: false }, &state);
        assert!(core.camera().zoom > cam_before.zoom);
        assert_eq!(core.board().unwrap().get("img").unwrap().crop, Some([0.25, 0.25, 0.5, 0.5]));
    }

    #[test]
    fn per_tool_style_memory_persists_across_switches_and_restarts() {
        let store = MemoryStore::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        let board = doc::Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        // Select ShapeTool::RoundedRect -> keeps tool == Tool::Rectangle.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ShapeTool(tool::ShapeTool::RoundedRect)), &state);
        assert_eq!(core.tool(), Tool::Rectangle);
        assert_eq!(core.shape_tool(), tool::ShapeTool::RoundedRect);

        // Edit defaults with empty selection (no undo step created).
        core.dispatch(Event::Edit(vec![], Edit::StrokeWidth(9.0)), &state);
        core.dispatch(Event::Edit(vec![], Edit::StrokeStyle(ref_editor::StrokeStyle::Dashed)), &state);
        core.dispatch(Event::Edit(vec![], Edit::Color(edit::ColorTarget::ShapeFill, "none".into())), &state);
        core.dispatch(Event::Edit(vec![], Edit::Color(edit::ColorTarget::StrokeColor, "#cc3344".into())), &state);
        core.dispatch(Event::Edit(vec![], Edit::CornerRadius(28.0)), &state);
        core.dispatch(Event::Edit(vec![], Edit::Shadow(true)), &state);
        core.dispatch(Event::Edit(vec![], Edit::Bold(true)), &state);
        assert!(!core.board().unwrap().can_undo());

        // Switch to ShapeTool::Arrow -> tool stays Tool::Rectangle; customize arrow independently.
        core.dispatch(Event::Run(Action::ShapeTool(tool::ShapeTool::Arrow)), &state);
        assert_eq!(core.tool(), Tool::Rectangle);
        assert_eq!(core.shape_tool(), tool::ShapeTool::Arrow);
        core.dispatch(Event::Edit(vec![], Edit::StrokeWidth(4.0)), &state);
        core.dispatch(Event::Edit(vec![], Edit::ArrowPreset(edit::ArrowPreset::Both)), &state);

        // Switch to ShapeTool::Ellipse -> tool becomes Tool::Ellipse.
        core.dispatch(Event::Run(Action::ShapeTool(tool::ShapeTool::Ellipse)), &state);
        assert_eq!(core.tool(), Tool::Ellipse);
        assert_eq!(core.shape_tool(), tool::ShapeTool::Ellipse);

        // Switch back to RoundedRect and place an item -> stamped with remembered defaults.
        core.dispatch(Event::Run(Action::ShapeTool(tool::ShapeTool::RoundedRect)), &state);
        core.dispatch(Event::PointerDown(pointer([200., 200.])), &state);
        let placed_id = core.selection()[0].clone();
        let placed = core.board().unwrap().get(&placed_id).unwrap();
        assert_eq!(placed.shape, Some(ref_editor::ShapeKind::RoundedRect));
        assert_eq!(placed.stroke_width, 9.0);
        assert_eq!(placed.stroke_style, ref_editor::StrokeStyle::Dashed);
        assert_eq!(placed.fill, "transparent");
        assert_eq!(placed.stroke, "#cc3344");
        assert_eq!(placed.corner_radius, Some(28.0));
        assert!(placed.shadow);
        assert!(placed.text_format.as_ref().unwrap().runs[0].bold);

        // Restart Core from the same store and verify toolStyleDefaults JSON round-trip.
        let restarted = Core::new(Box::new(store), 2);
        let rr_defaults = restarted.defaults_for_slot("shape:rounded-rect");
        assert_eq!(rr_defaults.stroke_width, 9.0);
        assert_eq!(rr_defaults.stroke_style, ref_editor::StrokeStyle::Dashed);
        assert_eq!(rr_defaults.fill_color, None);
        assert_eq!(rr_defaults.stroke_color.as_deref(), Some("#cc3344"));
        assert_eq!(rr_defaults.corner_radius, 28.0);
        assert!(rr_defaults.shadow);
        let arrow_defaults = restarted.defaults_for_slot("shape:arrow");
        assert_eq!(arrow_defaults.stroke_width, 4.0);
        assert_eq!(arrow_defaults.start_head, ref_editor::LineEnd::Arrow);
        assert_eq!(arrow_defaults.end_head, ref_editor::LineEnd::Arrow);
    }

    #[test]
    fn multi_selection_batch_markup_edit_is_one_undo_step_and_updates_defaults() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut rr = item("rr", Kind::Rectangle, 0., 0.);
        rr.shape = Some(ref_editor::ShapeKind::RoundedRect);
        rr.stroke_width = 2.0;
        let mut star = item("star", Kind::Rectangle, 250., 0.);
        star.shape = Some(ref_editor::ShapeKind::Star);
        star.shape_points = Some(5);
        star.stroke_width = 2.0;
        let mut line = item("line", Kind::Path, 500., 0.);
        line.points = vec![[0., 0.], [120., 0.]];
        line.stroke_width = 2.0;
        let mut img = item("img", Kind::Image, 700., 0.);
        img.stroke_width = 0.0;

        let board = doc::Board::from_items("Board", vec![rr, star, line, img], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let ids = vec!["rr".into(), "star".into(), "line".into(), "img".into()];
        core.selection = ids.clone();
        let state = core.ui_state(false, false);

        // 1. Batch stroke style -> applies to rr, star, line in one undo step; image untouched.
        core.dispatch(Event::Edit(ids.clone(), Edit::StrokeStyle(ref_editor::StrokeStyle::Sketchy)), &state);
        {
            let b = core.board().unwrap();
            assert_eq!(b.get("rr").unwrap().stroke_style, ref_editor::StrokeStyle::Sketchy);
            assert_eq!(b.get("star").unwrap().stroke_style, ref_editor::StrokeStyle::Sketchy);
            assert_eq!(b.get("line").unwrap().stroke_style, ref_editor::StrokeStyle::Sketchy);
            assert_eq!(b.get("img").unwrap().stroke_style, ref_editor::StrokeStyle::Solid);
        }
        assert_eq!(core.defaults_for_slot("shape:rounded-rect").stroke_style, ref_editor::StrokeStyle::Sketchy);
        assert_eq!(core.defaults_for_slot("shape:star").stroke_style, ref_editor::StrokeStyle::Sketchy);
        assert_eq!(core.defaults_for_slot("shape:line").stroke_style, ref_editor::StrokeStyle::Sketchy);

        // Single undo reverts all three items atomically.
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        {
            let b = core.board().unwrap();
            assert_eq!(b.get("rr").unwrap().stroke_style, ref_editor::StrokeStyle::Solid);
            assert_eq!(b.get("star").unwrap().stroke_style, ref_editor::StrokeStyle::Solid);
            assert_eq!(b.get("line").unwrap().stroke_style, ref_editor::StrokeStyle::Solid);
        }

        // 2. Arrow preset -> applies only to head-capable open path (`line`), not shapes or image.
        core.dispatch(Event::Edit(ids.clone(), Edit::ArrowPreset(edit::ArrowPreset::Both)), &state);
        {
            let b = core.board().unwrap();
            assert_eq!(b.get("line").unwrap().start_head, Some(ref_editor::LineEnd::Arrow));
            assert_eq!(b.get("line").unwrap().end_head, Some(ref_editor::LineEnd::Arrow));
            assert_eq!(b.get("rr").unwrap().end_head, None);
        }

        // 3. Fill "none" + Shadow + ShapePoints + StrokeWidth preset.
        core.dispatch(Event::Edit(ids.clone(), Edit::Color(edit::ColorTarget::ShapeFill, "none".into())), &state);
        core.dispatch(Event::Edit(ids.clone(), Edit::Shadow(true)), &state);
        core.dispatch(Event::Edit(ids.clone(), Edit::ShapePoints(7)), &state);
        core.dispatch(Event::Edit(ids, Edit::StrokeWidth(14.0)), &state);
        {
            let b = core.board().unwrap();
            assert_eq!(b.get("rr").unwrap().fill, "transparent");
            assert_eq!(b.get("star").unwrap().fill, "transparent");
            assert_eq!(b.get("star").unwrap().shape_points, Some(7));
            assert_eq!(b.get("rr").unwrap().shape_points, None);
            assert!(b.get("rr").unwrap().shadow && b.get("line").unwrap().shadow);
            assert_eq!(b.get("rr").unwrap().stroke_width, 14.0);
            assert_eq!(b.get("line").unwrap().stroke_width, 14.0);
            assert_eq!(b.get("img").unwrap().stroke_width, 0.0);
        }
    }

    fn text_core() -> Core {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        core.dispatch(Event::Open(doc::Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        core
    }

    fn new_text(core: &mut Core) -> (String, Vec<Effect>) {
        let state = core.ui_state(false, false);
        let fx = core.dispatch(Event::Run(Action::NewText), &state);
        let id = fx.iter().find_map(|e| if let Effect::BeginEdit(id) = e { Some(id.clone()) } else { None })
            .expect("NewText begins an edit");
        core.dispatch(Event::TextStart, &state);
        (id, fx)
    }

    #[test]
    fn new_text_shortcuts_split_from_new_tab() {
        let state = action::State::default();
        let resolve = |spec: &str| keys::resolve_for(&keys::parse_for(spec, Platform::Mac).unwrap(), &state, Platform::Mac);
        assert_eq!(resolve("mod+n"), Some(Action::NewText));
        assert_eq!(resolve("shift+mod+n"), Some(Action::NewTab));
        assert_eq!(resolve("mod+k"), Some(Action::NewBoard));
        assert_eq!(resolve("shift+alt+mod+n"), Some(Action::NewWindow));
        assert_eq!(resolve("mod+t"), Some(Action::TransparentToMouse));
    }

    #[test]
    fn new_text_lands_at_the_pointer_or_the_view_centre_and_starts_empty() {
        let mut core = text_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerMove(pointer([300., 200.])), &state);
        let (id, _) = new_text(&mut core);
        let at = core.camera.to_world([300., 200.]);
        let node = core.board().unwrap().get(&id).unwrap().clone();
        assert_eq!((node.x, node.y), (at[0], at[1]));
        assert!(node.text.is_empty());
        assert_eq!(core.selection, vec![id]);

        // Pointer off the canvas: the view centre.
        let mut core = text_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerMove(pointer([2000., 200.])), &state);
        let (id, _) = new_text(&mut core);
        let at = core.camera.to_world([400., 300.]);
        let node = core.board().unwrap().get(&id).unwrap().clone();
        assert_eq!((node.x, node.y), (at[0], at[1]));
    }

    #[test]
    fn empty_new_text_vanishes_on_edit_end_with_no_history() {
        for end in ["esc", "click-away"] {
            let mut core = text_core();
            let (id, _) = new_text(&mut core);
            let state = core.ui_state(false, true);
            // Whitespace counts as empty.
            core.dispatch(Event::Text(id.clone(), "  \n ".into()), &state);
            let fx = if end == "esc" {
                core.dispatch(Event::TextEnd, &state)
            } else {
                core.dispatch(Event::PointerDown(pointer([700., 500.])), &state)
            };
            assert!(fx.iter().any(|e| matches!(e, Effect::Items { deleted, .. } if deleted == &vec![id.clone()])), "{end}: {fx:?}");
            assert!(core.board().unwrap().get(&id).is_none(), "{end}");
            assert!(core.board().unwrap().items().is_empty(), "{end}");
            assert!(!core.board().unwrap().can_undo(), "{end}");
            assert!(!core.board().unwrap().can_redo(), "{end}");
        }
    }

    #[test]
    fn new_text_commits_on_first_character_and_coalesces_typing_into_one_undo_step() {
        let mut core = text_core();
        let (id, _) = new_text(&mut core);
        let state = core.ui_state(false, true);
        let before = core.board().unwrap().commit_rev();
        core.dispatch(Event::Text(id.clone(), "  ".into()), &state);
        assert_eq!(core.board().unwrap().commit_rev(), before);
        core.dispatch(Event::Text(id.clone(), "h".into()), &state);
        let board = core.board().unwrap();
        assert_eq!(board.commit_rev(), before + 1);
        assert_eq!(board.committed(&id).unwrap().text, "h");
        assert!(board.can_undo());
        assert!(!core.is_draft(&id));
        core.dispatch(Event::Text(id.clone(), "hello".into()), &state);
        let typed = core.board().unwrap().commit_rev();
        core.dispatch(Event::TextEnd, &state);
        assert_eq!(core.board().unwrap().commit_rev(), typed);
        assert_eq!(core.board().unwrap().get(&id).unwrap().text, "hello");
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert!(core.board().unwrap().items().is_empty());
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn new_text_after_reopening_with_the_same_seed_does_not_reuse_an_existing_id() {
        let mut core = text_core();
        let (first, _) = new_text(&mut core);
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Text(first.clone(), "first".into()), &editing);
        let snapshot = core.board().unwrap().snapshot().unwrap();

        let mut reopened = text_core();
        let board = Board::from_snapshot(&snapshot, reopened.seed).unwrap();
        reopened.dispatch(Event::Open(board), &Default::default());
        let (second, _) = new_text(&mut reopened);
        assert_ne!(first, second);
        let editing = reopened.ui_state(false, true);
        reopened.dispatch(Event::Text(second.clone(), "second".into()), &editing);
        let board = reopened.board().unwrap();
        assert_eq!(board.committed(&first).unwrap().text, "first");
        assert_eq!(board.committed(&second).unwrap().text, "second");
    }

    #[test]
    fn new_text_remembers_the_last_background() {
        let mut core = text_core();
        let (id, _) = new_text(&mut core);
        let state = core.ui_state(false, true);
        core.dispatch(Event::Text(id.clone(), "a".into()), &state);
        core.dispatch(Event::Edit(vec![id.clone()], Edit::BoxFill("#112233".into())), &state);
        core.dispatch(Event::TextEnd, &state);
        let (second, _) = new_text(&mut core);
        assert_eq!(core.board().unwrap().get(&second).unwrap().fill, "#112233");
        // "No background" is a choice too, not a fall back to the default fill.
        let state = core.ui_state(false, true);
        core.dispatch(Event::Edit(vec![second.clone()], Edit::BoxFill("transparent".into())), &state);
        core.dispatch(Event::TextEnd, &state);
        let (third, _) = new_text(&mut core);
        assert_eq!(core.board().unwrap().get(&third).unwrap().fill, "transparent");
    }

    #[test]
    fn deleting_an_empty_draft_preserves_redo_and_only_committed_text_reaches_peers() {
        let mut core = text_core();
        let initial_snap = core.board().unwrap().snapshot().unwrap();
        let mut peer = doc::Board::from_snapshot(&initial_snap, 2).unwrap();

        // Create an item and undo it so the redo stack is non-empty.
        let rect = item("r1", Kind::Rectangle, 50., 50.);
        core.commit_board(Command::Put { items: vec![rect] });
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert!(core.board().unwrap().can_redo(), "precondition: redo stack has an entry");
        let synced_update = core.board().unwrap().updates_since(&peer.version()).unwrap();
        if !synced_update.is_empty() {
            peer.import(&synced_update).unwrap();
        }
        let peer_ver = peer.version();

        // Cmd/Ctrl+N, type spaces, change style, pause, then leave: nothing enters history or sync.
        let (draft_id, _) = new_text(&mut core);
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Text(draft_id.clone(), "   ".into()), &editing);
        core.dispatch(Event::Edit(vec![draft_id.clone()], Edit::BoxFill("#224466".into())), &editing);
        assert!(core.board().unwrap().can_redo(), "draft edits must not clear redo");
        assert_eq!(core.board().unwrap().version(), peer_ver, "draft must not advance document version while editing");
        assert!(!core.board().unwrap().has_preview(), "draft must not enter gesture preview");

        let fx = core.dispatch(Event::Ui(ui::Panel::Selection, "sel:more:delete".into(), ui::Value::Click), &editing);
        assert!(fx.contains(&Effect::EndEdit));
        assert!(fx.iter().any(|e| matches!(e, Effect::Items { deleted, .. } if deleted == &vec![draft_id.clone()])));
        assert!(core.board().unwrap().get(&draft_id).is_none());
        assert!(core.selection().is_empty());
        assert!(core.dispatch(Event::TextEnd, &editing).is_empty());
        assert!(core.board().unwrap().can_redo(), "discarding an empty draft must preserve redo");
        assert_eq!(core.board().unwrap().version(), peer_ver, "discarded draft must never reach peer");

        // The first non-whitespace input reaches peers while the edit is still open.
        let (kept_id, _) = new_text(&mut core);
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Text(kept_id.clone(), "hello".into()), &editing);
        assert_ne!(core.board().unwrap().version(), peer_ver);
        let update = core.board().unwrap().updates_since(&peer_ver).unwrap();
        let change = peer.import(&update).unwrap();
        assert_eq!(change.changed, vec![kept_id.clone()]);
        assert!(change.deleted.is_empty());
        assert_eq!(peer.get(&kept_id).unwrap().text, "hello");
    }

    #[test]
    fn camera_undo_and_redo_drop_empty_drafts_before_applying_board_history() {
        let mut core = text_core();
        let rect = item("r1", Kind::Rectangle, 50., 50.);
        core.commit_board(Command::Put { items: vec![rect] });
        for (control, exists) in [("camera:undo", false), ("camera:redo", true)] {
            let (draft, _) = new_text(&mut core);
            let editing = core.ui_state(false, true);
            let effects = core.dispatch(Event::Ui(ui::Panel::Camera, control.into(), ui::Value::Click), &editing);
            assert!(effects.contains(&Effect::EndEdit), "{control}");
            let board = core.board().unwrap();
            assert!(board.get(&draft).is_none(), "{control}");
            assert_eq!(board.committed("r1").is_some(), exists, "{control}");
            assert_eq!(board.can_redo(), !exists, "{control}");
        }
    }

    #[test]
    fn new_note_hugs_text_auto_sizes_while_typing_and_resizes_by_edit_state() {
        let mut core = text_core();
        core.set_capabilities(Capabilities::all().with_canvas_first());

        // 1. Cmd+N creates a Comfortable auto-sizing note without an oversized empty box.
        let (id, _) = new_text(&mut core);
        let initial = core.board().unwrap().get(&id).unwrap().clone();
        assert!(!initial.compact);
        assert_eq!(initial.text_box, None);
        assert_eq!(text::padding(&initial), [16., 16.]);
        assert!(initial.width < 80. && initial.height < 80., "empty note hugs caret: {}x{}", initial.width, initial.height);

        // 2. Typing grows and shrinks the box automatically.
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Text(id.clone(), "hi".into()), &editing);
        let n_hi = core.board().unwrap().get(&id).unwrap().clone();
        core.dispatch(Event::Text(id.clone(), "hello world from MiRef".into()), &editing);
        let n_long = core.board().unwrap().get(&id).unwrap().clone();
        core.dispatch(Event::Text(id.clone(), "hi\nhello world".into()), &editing);
        let n_multi = core.board().unwrap().get(&id).unwrap().clone();
        core.dispatch(Event::Text(id.clone(), "hi".into()), &editing);
        let n_shrunk = core.board().unwrap().get(&id).unwrap().clone();
        assert!(n_long.width > n_hi.width);
        assert!(n_multi.height > n_long.height);
        assert!((n_shrunk.width - n_hi.width).abs() < 1e-6);

        // 3. Editing handle drag preserves edit session and re-wraps text at constant text_scale.
        let cur = core.board().unwrap().get(&id).unwrap().clone();
        let cam = core.shown_camera();
        let right_screen = cam.to_screen([cur.x + cur.width, cur.y + cur.height / 2.]);
        assert!(core.is_editing_resize_handle_at(right_screen));
        assert!(matches!(core.canvas_cursor(Some(right_screen), false), select::CanvasCursor::Resize(_)));
        core.dispatch(Event::Text(id.clone(), "hello world wrap test".into()), &editing);
        let before_rewrap = core.board().unwrap().get(&id).unwrap().clone();
        let rh = cam.to_screen([before_rewrap.x + before_rewrap.width, before_rewrap.y + before_rewrap.height / 2.]);
        core.dispatch(Event::PointerDown(pointer(rh)), &editing);
        core.dispatch(Event::PointerMove(pointer([rh[0] - 80., rh[1]])), &editing);
        core.dispatch(Event::PointerUp(pointer([rh[0] - 80., rh[1]])), &editing);
        assert!(core.editing_text, "handle resize must not exit note editing");
        let after_rewrap = core.board().unwrap().get(&id).unwrap().clone();
        assert_eq!(after_rewrap.text_scale, before_rewrap.text_scale);
        assert!(after_rewrap.text_box.is_some());
        assert!(after_rewrap.height > before_rewrap.height);

        // 4. Selected (not editing) corner drag scales uniformly (text_scale grows, keeps ratio).
        core.dispatch(Event::TextEnd, &editing);
        assert!(!core.editing_text);
        let before_scale = core.board().unwrap().get(&id).unwrap().clone();
        let br = cam.to_screen([before_scale.x + before_scale.width, before_scale.y + before_scale.height]);
        let idle = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(pointer(br)), &idle);
        core.dispatch(Event::PointerMove(pointer([br[0] + before_scale.width, br[1] + before_scale.height])), &idle);
        core.dispatch(Event::PointerUp(pointer([br[0] + before_scale.width, br[1] + before_scale.height])), &idle);
        let after_scale = core.board().unwrap().get(&id).unwrap().clone();
        assert!((after_scale.text_scale - before_scale.text_scale * 2.).abs() < 1e-4);
        assert!(
            ((after_scale.width / after_scale.height) - (before_scale.width / before_scale.height)).abs() < 1e-4
        );

        // 5. Right-click canvas Note ("ctx:add:text") uses the same Comfortable auto-size draft path.
        core.dispatch(Event::Ui(ui::Panel::ContextMenu, "ctx:open:320,240".into(), ui::Value::Click), &idle);
        let fx = core.dispatch(
            Event::Ui(ui::Panel::ContextMenu, "ctx:add:text".into(), ui::Value::Click),
            &idle,
        );
        assert!(fx.iter().any(|e| matches!(e, Effect::BeginEdit(_))));
        let ctx_id = core.selection[0].clone();
        let ctx_note = core.board().unwrap().get(&ctx_id).unwrap();
        assert_eq!(ctx_note.text_box, None);
        assert!(!ctx_note.compact);
        assert!(ctx_note.text.is_empty());
    }

    #[test]
    fn changing_capabilities_discards_an_empty_draft_and_preserves_committed_text() {
        for content in ["   ", "first character"] {
            let mut core = text_core();
            let (id, _) = new_text(&mut core);
            let editing = core.ui_state(false, true);
            core.dispatch(Event::Text(id.clone(), content.into()), &editing);
            let before = core.board().unwrap().version();
            core.set_capabilities(Capabilities::viewer());
            assert!(!core.editing_text);
            assert!(core.text_draft_id.is_none());
            let board = core.board().unwrap();
            assert_eq!(board.get(&id).map(|item| item.text.as_str()), (!content.trim().is_empty()).then_some(content));
            assert_eq!(board.version(), before);
        }
    }

    #[test]
    fn opening_a_peers_whitespace_text_and_pressing_escape_never_deletes_it() {
        let mut core = text_core();
        let snap = core.board().unwrap().snapshot().unwrap();
        let mut peer = doc::Board::from_snapshot(&snap, 2).unwrap();

        let mut peer_text = tool::place(Tool::Text, [200., 200.], 1., 0).unwrap();
        peer_text.id = "peer-ws".into();
        peer_text.text = "   ".into();
        peer.commit(Command::Put { items: vec![peer_text] }).unwrap();
        let update = peer.updates_since(&core.board().unwrap().version()).unwrap();
        core.board.as_mut().unwrap().import(&update).unwrap();
        let peer_ver = peer.version();

        // Open the peer's whitespace-only text locally and press Escape (TextEnd) without editing.
        core.selection = vec!["peer-ws".into()];
        let editing = core.ui_state(false, true);
        core.dispatch(Event::TextStart, &editing);
        let fx = core.dispatch(Event::TextEnd, &editing);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Items { deleted, .. } if !deleted.is_empty())));
        assert_eq!(core.board().unwrap().get("peer-ws").unwrap().text, "   ");
        assert_eq!(core.board().unwrap().version(), peer_ver, "no Delete sent to peer");
    }

    #[test]
    fn new_text_draft_survives_remote_import_and_preview_cleanup() {
        let mut core = text_core();
        let snap = core.board().unwrap().snapshot().unwrap();
        let mut peer = doc::Board::from_snapshot(&snap, 2).unwrap();

        // Start a NewText draft before typing any character.
        let (draft_id, _) = new_text(&mut core);
        assert!(core.board().unwrap().get(&draft_id).is_some());

        // An unrelated remote update arrives and gesture preview is cleared.
        let remote_rect = item("remote-1", Kind::Rectangle, 40., 40.);
        peer.commit(Command::Put { items: vec![remote_rect] }).unwrap();
        let update = peer.updates_since(&core.board().unwrap().version()).unwrap();
        core.board.as_mut().unwrap().import_batch(&[update]).unwrap();
        core.board.as_mut().unwrap().clear_preview();

        // Draft survived intact and accepts subsequent text input.
        assert!(core.board().unwrap().get(&draft_id).is_some(), "draft must survive import_batch and clear_preview");
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Text(draft_id.clone(), "survived".into()), &editing);
        core.dispatch(Event::TextEnd, &editing);
        assert_eq!(core.board().unwrap().committed(&draft_id).unwrap().text, "survived");
        assert!(core.board().unwrap().committed("remote-1").is_some());
    }

    #[test]
    fn new_text_keeps_remembered_typography_on_first_characters() {
        let mut core = text_core();
        // Establish remembered font family and bold style on text tool defaults.
        let (first, _) = new_text(&mut core);
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Text(first.clone(), "seed".into()), &editing);
        core.dispatch(Event::Edit(vec![first.clone()], Edit::FontFamily("IBM Plex Mono".into())), &editing);
        core.dispatch(Event::Edit(vec![first.clone()], Edit::Bold(true)), &editing);
        core.dispatch(Event::TextEnd, &editing);

        // New Cmd/Ctrl+N text starts empty via `retext` and preserves the remembered typography.
        let (second, _) = new_text(&mut core);
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Text(second.clone(), "hi".into()), &editing);
        core.dispatch(Event::TextEnd, &editing);
        let node = core.board().unwrap().committed(&second).unwrap();
        let fmt = node.text_format.as_ref().expect("remembered text_format preserved");
        assert_eq!(fmt.runs.len(), 1);
        assert_eq!(fmt.runs[0].font, "IBM Plex Mono");
        assert!(fmt.runs[0].bold);
        assert_eq!(fmt.runs[0].len, 2);
    }

    #[test]
    fn remembered_text_background_is_per_board_and_persists_in_board_json() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());

        // Board A: set text background to #112233.
        library::create(&mut core, "Board A", "");
        let board_a = core.board_id().unwrap().to_owned();
        let (t1, _) = new_text(&mut core);
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Text(t1.clone(), "a".into()), &editing);
        core.dispatch(Event::Edit(vec![t1], Edit::BoxFill("#112233".into())), &editing);
        core.dispatch(Event::TextEnd, &editing);
        let (t2, _) = new_text(&mut core);
        assert_eq!(core.board().unwrap().get(&t2).unwrap().fill, "#112233");
        core.dispatch(Event::TextEnd, &core.ui_state(false, true));

        // Board B: starts with the default background (#e0e1e2), not Board A's #112233.
        library::create(&mut core, "Board B", "");
        let board_b = core.board_id().unwrap().to_owned();
        let (tb1, _) = new_text(&mut core);
        assert_eq!(core.board().unwrap().get(&tb1).unwrap().fill, "#e0e1e2");
        let editing = core.ui_state(false, true);
        core.dispatch(Event::Edit(vec![tb1], Edit::BoxFill("transparent".into())), &editing);
        core.dispatch(Event::TextEnd, &editing);

        // Reopen Board A: still remembers #112233 from its board.json.
        library::open(&mut core, &board_a);
        let (ta_reopen, _) = new_text(&mut core);
        assert_eq!(core.board().unwrap().get(&ta_reopen).unwrap().fill, "#112233");
        core.dispatch(Event::TextEnd, &core.ui_state(false, true));

        // Reopen Board B: still remembers transparent from its board.json.
        library::open(&mut core, &board_b);
        let (tb_reopen, _) = new_text(&mut core);
        assert_eq!(core.board().unwrap().get(&tb_reopen).unwrap().fill, "transparent");
    }

    #[test]
    fn param_handle_drag_commits_one_undo_step_in_core() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut bubble = item("b1", Kind::Rectangle, 100., 100.);
        bubble.width = 200.;
        bubble.height = 100.;
        bubble.shape = Some(ref_editor::ShapeKind::SpeechBubble);
        bubble.tail = Some([0.25, 1.25]); // world [150, 225]
        let board = doc::Board::from_items("Board", vec![bubble], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["b1".into()];

        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(pointer([150., 225.])), &state);
        core.dispatch(Event::PointerMove(pointer([180., 240.])), &state);
        assert!(!core.board().unwrap().can_undo(), "drag preview must not push undo steps");
        core.dispatch(Event::PointerMove(pointer([200., 250.])), &state);
        core.dispatch(Event::PointerUp(pointer([200., 250.])), &state);
        assert_eq!(core.board().unwrap().get("b1").unwrap().tail, Some([0.5, 1.5]));
        assert!(core.board().unwrap().can_undo());

        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().get("b1").unwrap().tail, Some([0.25, 1.25]));
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn swatch_colour_area_double_click_opens_the_shared_picker() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut swatch = item("swatch", Kind::Swatch, 100., 100.);
        swatch.name = "Sky".into();
        swatch.height = 200.;
        core.dispatch(Event::Open(doc::Board::from_items("Swatches", vec![swatch], 1).unwrap()), &Default::default());
        let mut double = pointer([150., 130.]);
        double.clicks = 2;
        core.dispatch(Event::PointerDown(double), &core.ui_state(false, false));
        assert_eq!(core.selection(), &["swatch"]);
        assert_eq!(core.popover.as_deref(), Some("sel:color:swatch:popover"));
        assert!(core.panel(ui::Panel::Selection).unwrap().find("sel:color:swatch:sample").is_some());
    }

    #[test]
    fn swatch_label_and_hex_edit_in_place_with_one_undo_step_each() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut swatch = item("swatch", Kind::Swatch, 100., 100.);
        swatch.name = "Sky".into();
        swatch.fill = "#336699".into();
        swatch.height = 200.;
        let rows = text::swatch_rows(&swatch);
        let (hex_y, label_y) = (100. + rows.hex.unwrap()[1] + 3., 100. + rows.label.unwrap()[1] + 3.);
        core.dispatch(Event::Open(doc::Board::from_items("Swatches", vec![swatch], 1).unwrap()), &Default::default());
        let state = core.ui_state(false, false);
        let editing = core.ui_state(false, true);
        let start = |core: &mut Core, y: f64| {
            let mut double = pointer([130., y]);
            double.clicks = 2;
            let fx = core.dispatch(Event::PointerDown(double), &state);
            assert!(fx.contains(&Effect::BeginEdit("swatch".into())), "{fx:?}");
            assert!(core.edit_text("swatch").is_some());
            core.dispatch(Event::TextStart, &editing);
            core.dispatch(Event::TextSelection(core.initial_edit_selection("swatch")), &editing);
            assert!(core.edit_caret().is_some());
        };
        let swatch = |core: &Core| core.board().unwrap().committed("swatch").unwrap().clone();

        // Hex: a valid value shows live, a short form expands, Escape discards.
        start(&mut core, hex_y);
        assert_eq!(core.edit_text("swatch").as_deref(), Some("#336699"));
        core.dispatch(Event::Text("swatch".into(), "f80".into()), &editing);
        assert_eq!(core.board().unwrap().get("swatch").unwrap().fill, "#ff8800");
        assert_eq!(swatch(&core).fill, "#336699");
        core.dispatch(Event::TextKey(keys::parse("escape").unwrap()), &editing);
        core.dispatch(Event::TextEnd, &editing);
        assert_eq!((swatch(&core).fill.as_str(), core.board().unwrap().can_undo()), ("#336699", false));

        // Hex: an invalid value reverts on commit; a valid one is one undo step.
        start(&mut core, hex_y);
        core.dispatch(Event::Text("swatch".into(), "#12".into()), &editing);
        core.dispatch(Event::TextEnd, &editing);
        assert_eq!((swatch(&core).fill.as_str(), core.board().unwrap().can_undo()), ("#336699", false));
        start(&mut core, hex_y);
        core.dispatch(Event::Text("swatch".into(), "A1B2C3".into()), &editing);
        core.dispatch(Event::TextEnd, &editing);
        assert_eq!(swatch(&core).fill, "#a1b2c3");
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!((swatch(&core).fill.as_str(), core.board().unwrap().can_undo()), ("#336699", false));

        // Label: one undo step restores the name.
        start(&mut core, label_y);
        assert_eq!(core.edit_text("swatch").as_deref(), Some("Sky"));
        core.dispatch(Event::Text("swatch".into(), "Sea".into()), &editing);
        core.dispatch(Event::TextEnd, &editing);
        assert_eq!(swatch(&core).name, "Sea");
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!((swatch(&core).name.as_str(), core.board().unwrap().can_undo()), ("Sky", false));
    }

    #[test]
    fn tag_inline_edit_stays_local_until_committed_and_escape_discards_it() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut tag = item("tag", Kind::Chip, 100., 100.);
        tag.text = "#tag".into();
        tag.width = 110.;
        tag.height = 24.;
        core.dispatch(Event::Open(doc::Board::from_items("Tags", vec![tag], 1).unwrap()), &Default::default());
        let mut double = pointer([135., 112.]);
        double.clicks = 2;
        let fx = core.dispatch(Event::PointerDown(double), &core.ui_state(false, false));
        assert!(fx.contains(&Effect::BeginEdit("tag".into())));
        let editing = core.ui_state(false, true);
        core.dispatch(Event::TextStart, &editing);
        core.dispatch(Event::TextSelection(0..4), &editing);
        assert!(core.edit_caret().is_some());
        core.dispatch(Event::Text("tag".into(), "discard".into()), &editing);
        let board = core.board().unwrap();
        assert_eq!(board.get("tag").unwrap().text, "discard");
        assert_eq!(board.committed("tag").unwrap().text, "#tag");
        assert!(!board.can_undo());
        core.dispatch(Event::TextKey(keys::parse("escape").unwrap()), &editing);
        core.dispatch(Event::TextEnd, &editing);
        assert_eq!(core.board().unwrap().get("tag").unwrap().text, "#tag");
        assert!(!core.board().unwrap().can_undo());

        let start = core.dispatch(Event::Key(keys::parse("enter").unwrap()), &core.ui_state(false, false));
        assert_eq!(start, vec![Effect::BeginEdit("tag".into())]);
        core.dispatch(Event::TextStart, &editing);
        core.dispatch(Event::Text("tag".into(), "a longer\ntag label that needs more room".into()), &editing);
        let board = core.board().unwrap();
        let preview_width = board.get("tag").unwrap().width;
        assert!(preview_width > 110.);
        assert_eq!(board.committed("tag").unwrap().width, 110.);
        assert_eq!(core.dispatch(Event::TextKey(keys::parse("enter").unwrap()), &editing), vec![Effect::EndEdit]);
        core.dispatch(Event::TextEnd, &editing);
        let saved = core.board().unwrap().committed("tag").unwrap();
        assert_eq!((saved.text.as_str(), saved.width), ("a longer tag label that needs more room", preview_width));
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        let restored = core.board().unwrap().committed("tag").unwrap();
        assert_eq!((restored.text.as_str(), restored.width), ("#tag", 110.));
        assert!(!core.board().unwrap().can_undo());

        core.dispatch(Event::TextStart, &editing);
        core.dispatch(Event::Text("tag".into(), "outside".into()), &editing);
        let outside = core.dispatch(Event::PointerDown(pointer([450., 300.])), &editing);
        assert!(outside.contains(&Effect::EndEdit));
        assert_eq!(core.board().unwrap().committed("tag").unwrap().text, "outside");
    }

    #[test]
    fn canvas_text_click_uses_the_edit_command_and_preserves_dragging() {
        for (kind, clicks, selected, near_handle, movement, opens) in [
            (Kind::Text, 1, false, false, 0., false),
            (Kind::Text, 1, true, false, 1., true),
            (Kind::Text, 1, true, false, 12., false),
            (Kind::Note, 1, true, true, 0., false),
            (Kind::Note, 2, true, true, 0., true),
            (Kind::Text, 2, false, false, 0., true),
        ] {
            let mut core = Core::new(Box::new(MemoryStore::default()), 1);
            core.set_platform(Platform::Windows);
            let mut node = item("text", kind, 100., 100.);
            node.text = "éclair and tea".into();
            let board = doc::Board::from_items("Board", vec![node.clone()], 1).unwrap();
            core.dispatch(Event::Open(board), &Default::default());
            core.selection = vec!["text".into()];
            let idle = core.ui_state(false, false);
            let command = core.dispatch(Event::Run(Action::EditText), &idle);
            assert_eq!(command, vec![Effect::BeginEdit("text".into())]);
            assert_eq!(core.initial_edit_selection("text"), 14..14);
            core.text_range = Some(4..4);
            let [([x, y, w, h], true)] = core.text_selection_rects(&node)[..] else {
                panic!("expected a caret rectangle");
            };
            core.selection.clear();
            core.text_range = None;
            if selected {
                core.selection = vec!["text".into()];
            }
            let at = if near_handle {
                core.shown_camera().to_screen([102., 102.])
            } else {
                [f64::from(x + w / 2.), f64::from(y + h / 2.)]
            };
            let mut press = pointer(at);
            press.clicks = clicks;
            let mut effects = core.dispatch(Event::PointerDown(press), &core.ui_state(false, false));
            if clicks == 1 {
                assert!(!effects.iter().any(|e| matches!(e, Effect::BeginEdit(_))));
            }
            let mut release = press;
            release.at[0] += movement;
            if movement > 0. {
                core.dispatch(Event::PointerMove(release), &core.ui_state(false, false));
            }
            effects.extend(core.dispatch(Event::PointerUp(release), &core.ui_state(false, false)));
            let edits: Vec<_> = effects.into_iter().filter(|e| matches!(e, Effect::BeginEdit(_))).collect();
            assert_eq!(
                edits, if opens { command } else { Vec::new() },
                "clicks={clicks}, selected={selected}, near_handle={near_handle}, movement={movement}",
            );
            let moved = core.board().unwrap().get("text").unwrap().x != 100.;
            assert_eq!(moved, movement > 3.);
            if opens {
                let expected = if near_handle { 0 } else { 4 };
                let range = core.initial_edit_selection("text");
                assert_eq!(range, expected..expected);
                let editing = core.ui_state(false, true);
                core.dispatch(Event::TextStart, &editing);
                core.dispatch(Event::TextSelection(range), &editing);
                assert!(core.edit_caret().is_some());
            }
        }
    }

    #[test]
    fn a_new_note_or_text_opens_with_its_placeholder_selected() {
        for (tool, words) in [(tool::Tool::Note, "Your next idea"), (tool::Tool::Text, "Add your thoughts")] {
            let mut core = Core::new(Box::new(MemoryStore::default()), 1);
            core.dispatch(Event::Open(doc::Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
            core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
            core.dispatch(Event::Run(action::Action::Tool(tool)), &core.ui_state(false, false));
            let press = pointer([300., 300.]);
            let mut effects = core.dispatch(Event::PointerDown(press), &core.ui_state(false, false));
            effects.extend(core.dispatch(Event::PointerUp(press), &core.ui_state(false, false)));
            let id = effects.iter().find_map(|e| if let Effect::BeginEdit(id) = e { Some(id.clone()) } else { None }).expect("the editor opens");
            assert_eq!(core.board().unwrap().get(&id).unwrap().text, words);
            assert_eq!(core.initial_edit_selection(&id), 0..words.chars().count(), "typing replaces it");
        }
    }

    #[test]
    fn grouped_text_double_click_opens_editor_directly_and_respects_locks() {
        for (platform, canvas_first, nested, locked, preselect_group, single_first) in [
            (Platform::Windows, true, false, false, false, true),
            (Platform::Windows, true, false, false, true, false),
            (Platform::Windows, true, true, false, false, true),
            (Platform::Windows, true, true, false, true, false),
            (Platform::Windows, true, false, true, true, false),
            (Platform::Mac, true, false, false, true, false),
            (Platform::Mac, true, true, false, false, true),
            (Platform::Mac, false, true, false, true, false),
        ] {
            let mut core = Core::new(Box::new(MemoryStore::default()), 1);
            core.set_platform(platform);
            core.set_capabilities(if canvas_first {
                Capabilities::all().with_canvas_first()
            } else {
                Capabilities::all()
            });
            let mut node = item("text", Kind::Text, 100., 100.);
            node.text = "alpha beta gamma".into();
            node.group = Some(if nested { "inner" } else { "outer" }.into());
            let mut peer = item("peer", Kind::Rectangle, 340., 100.);
            peer.group = Some("outer".into());
            let mut board = doc::Board::from_items("Board", vec![node.clone(), peer], 1).unwrap();
            let mut groups = std::collections::BTreeMap::new();
            groups.insert(
                "outer".into(),
                ref_editor::Group { name: "Outer".into(), parent: None, fill: None, locked },
            );
            if nested {
                groups.insert(
                    "inner".into(),
                    ref_editor::Group { name: "Inner".into(), parent: Some("outer".into()), fill: None, locked: false },
                );
            }
            board.commit(ref_editor::Command::PutGroups { groups }).unwrap();
            core.dispatch(Event::Open(board), &Default::default());
            core.text_range = Some(6..6);
            let [([x, y, w, h], true)] = core.text_selection_rects(&node)[..] else {
                panic!("expected a caret rectangle");
            };
            core.text_range = None;
            if preselect_group {
                core.selection = vec!["text".into(), "peer".into()];
            }
            let at = [f64::from(x + w / 2.), f64::from(y + h / 2.)];
            let case = format!(
                "platform={platform:?} canvas_first={canvas_first} nested={nested} locked={locked} preselect={preselect_group} single_first={single_first}"
            );
            if single_first {
                let mut down1 = pointer(at);
                down1.clicks = 1;
                let mut fx1 = core.dispatch(Event::PointerDown(down1), &core.ui_state(false, false));
                fx1.extend(core.dispatch(Event::PointerUp(down1), &core.ui_state(false, false)));
                assert!(!fx1.iter().any(|e| matches!(e, Effect::BeginEdit(_))), "{case}");
                if platform == Platform::Windows && canvas_first {
                    assert_eq!(core.selection.len(), 2, "single-click still selects whole group: {case}");
                }
            }
            let mut down2 = pointer(at);
            down2.clicks = 2;
            let mut fx2 = core.dispatch(Event::PointerDown(down2), &core.ui_state(false, false));
            fx2.extend(core.dispatch(Event::PointerUp(down2), &core.ui_state(false, false)));
            if locked {
                assert!(!fx2.iter().any(|e| matches!(e, Effect::BeginEdit(_))), "locked group guards edit: {case}");
                assert_eq!(core.gesture.entered_group(), Some("outer"), "{case}");
            } else {
                assert!(fx2.contains(&Effect::BeginEdit("text".into())), "{case}: {fx2:?}");
                assert_eq!(core.selection, ["text"], "{case}");
                assert_eq!(core.initial_edit_selection("text"), 6..6, "{case}");
            }
        }
    }

    #[test]
    fn grouped_shape_and_chip_double_click_edit_directly_on_windows() {
        for kind in [Kind::Rectangle, Kind::Ellipse, Kind::Chip] {
            let mut core = Core::new(Box::new(MemoryStore::default()), 1);
            core.set_platform(Platform::Windows);
            core.set_capabilities(Capabilities::all().with_canvas_first());
            let mut node = item("label", kind, 100., 100.);
            node.width = 200.;
            node.height = 120.;
            node.text = "hello".into();
            node.group = Some("g".into());
            let mut peer = item("peer", Kind::Rectangle, 400., 100.);
            peer.group = Some("g".into());
            let mut board = doc::Board::from_items("Board", vec![node, peer], 1).unwrap();
            let mut groups = std::collections::BTreeMap::new();
            groups.insert("g".into(), ref_editor::Group { name: "G".into(), parent: None, fill: None, locked: false });
            board.commit(ref_editor::Command::PutGroups { groups }).unwrap();
            core.dispatch(Event::Open(board), &Default::default());
            let at = [200., 160.];
            let mut down1 = pointer(at);
            down1.clicks = 1;
            core.dispatch(Event::PointerDown(down1), &core.ui_state(false, false));
            core.dispatch(Event::PointerUp(down1), &core.ui_state(false, false));
            let mut down2 = pointer(at);
            down2.clicks = 2;
            let mut fx = core.dispatch(Event::PointerDown(down2), &core.ui_state(false, false));
            fx.extend(core.dispatch(Event::PointerUp(down2), &core.ui_state(false, false)));
            assert!(fx.contains(&Effect::BeginEdit("label".into())), "{kind:?}: {fx:?}");
        }
    }

    #[test]
    fn shape_inline_text_edit_layouts_inside_inset_box_without_shrinking_bounds() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut ellipse = item("e1", Kind::Ellipse, 100., 100.);
        ellipse.width = 240.;
        ellipse.height = 160.;
        ellipse.stroke_width = 4.0;
        ellipse.text = String::new();
        let board = doc::Board::from_items("Board", vec![ellipse], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        // Double-click enters inline text editing on the shape.
        let mut dbl = pointer([220., 180.]);
        dbl.clicks = 2;
        let fx = core.dispatch(Event::PointerDown(dbl), &core.ui_state(false, false));
        assert!(fx.contains(&Effect::BeginEdit("e1".into())), "{fx:?}");

        core.dispatch(Event::TextStart, &core.ui_state(false, true));
        core.dispatch(Event::Text("e1".into(), "Hello shape".into()), &core.ui_state(false, true));
        core.dispatch(Event::TextSelection(0..5), &core.ui_state(false, true));
        core.dispatch(Event::Edit(vec!["e1".into()], Edit::Bold(true)), &core.ui_state(false, true));

        let edited = core.board().unwrap().get("e1").unwrap();
        // Shape outer dimensions must never shrink to fit text.
        assert_eq!((edited.width, edited.height), (240., 160.));
        assert_eq!(edited.text, "Hello shape");
        assert!(edited.text_format.as_ref().unwrap().runs[0].bold);

        // Layout fragments and edit caret must be offset inside markup::shape_text_box(edited).
        let [bx, by, bw, bh] = markup::shape_text_box(edited);
        let laid = text::layout(edited);
        assert!(!laid.fragments.is_empty());
        for frag in &laid.fragments {
            assert!(frag.x >= bx - 1e-6 && frag.x <= bx + bw + 1e-6, "frag.x={} box=[{}, {}]", frag.x, bx, bw);
            assert!(frag.y >= by - 1e-6 && frag.y <= by + bh + 1e-6, "frag.y={} box=[{}, {}]", frag.y, by, bh);
        }
        let caret = core.edit_caret().expect("shape edit caret");
        assert!(caret[0] >= edited.x + bx - 2.0 && caret[0] <= edited.x + bx + bw + 2.0, "caret={caret:?}");
        assert!(caret[1] >= edited.y + by - 2.0 && caret[1] <= edited.y + by + bh + 2.0, "caret={caret:?}");

        // Applying an edit outside text-editing mode also preserves shape outer dimensions.
        core.dispatch(Event::TextEnd, &core.ui_state(false, false));
        core.dispatch(Event::Edit(vec!["e1".into()], Edit::FontSize(12.0)), &core.ui_state(false, false));
        let after = core.board().unwrap().get("e1").unwrap();
        assert_eq!((after.width, after.height), (240., 160.));
    }

    #[test]
    fn enter_action_edit_text_begins_edit_on_shapes_and_cursor_respects_handle_priority() {
        let mut core = Core::new(Box::new(MemoryStore::default()), 1);
        let mut rect = item("r1", Kind::Rectangle, 100., 100.);
        rect.shape = Some(ref_editor::ShapeKind::RoundedRect);
        rect.corner_radius = Some(6.0);
        let ell = item("e1", Kind::Ellipse, 400., 100.);
        core.dispatch(Event::Open(doc::Board::from_items("B", vec![rect, ell], 1).unwrap()), &Default::default());

        // Enter on selected Rectangle / Ellipse emits Effect::BeginEdit.
        for id in ["r1", "e1"] {
            core.selection = vec![id.into()];
            let state = core.ui_state(false, false);
            assert!(state.is_text);
            let fx = core.dispatch(Event::Key(keys::parse("enter").unwrap()), &state);
            assert_eq!(fx, vec![Effect::BeginEdit(id.into())]);
        }

        // Hover cursor at TopLeft [100, 100] with corner_radius = 6 shows Resize, not param Grab.
        core.selection = vec!["r1".into()];
        core.camera = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        assert!(matches!(core.canvas_cursor(Some([100., 100.]), false), select::CanvasCursor::Resize(_)));
        assert_eq!(core.canvas_cursor(Some([106., 100.]), false), select::CanvasCursor::Grab);
    }

    #[test]
    fn read_only_range_edit_does_not_persist_tool_defaults() {
        let store = MemoryStore::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        core.set_capabilities(caps::Capabilities::viewer());
        let note = item("t1", Kind::Text, 0., 0.);
        core.dispatch(Event::Open(doc::Board::from_items("B", vec![note], 1).unwrap()), &Default::default());
        core.selection = vec!["t1".into()];
        core.text_range = Some(0..2);

        let before_defaults = core.defaults_for_slot("text");
        let before_settings = store.read("settings.json");
        let fx = core.dispatch(Event::Edit(vec!["t1".into()], Edit::Bold(true)), &Default::default());
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))), "read-only edit must fail: {fx:?}");
        assert_eq!(core.defaults_for_slot("text"), before_defaults);
        assert_eq!(store.read("settings.json"), before_settings);
    }

    #[test]
    fn spectrum_end_drag_commits_and_records_tool_defaults() {
        let store = MemoryStore::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        let mut rect = item("r1", Kind::Rectangle, 100., 100.);
        rect.shape = Some(ref_editor::ShapeKind::Rectangle);
        core.dispatch(Event::Open(doc::Board::from_items("B", vec![rect], 1).unwrap()), &Default::default());
        core.selection = vec!["r1".into()];

        // Drag stroke colour on selection toolbar spectrum, then release (commit).
        core.dispatch(
            Event::Ui(ui::Panel::Selection, "sel:color:stroke:sv".into(), ui::Value::Point(0.8, 0.2)),
            &Default::default(),
        );
        assert!(!core.board().unwrap().can_undo(), "drag preview must not create undo step");
        core.dispatch(
            Event::Ui(ui::Panel::Selection, "sel:color:stroke:commit".into(), ui::Value::Click),
            &Default::default(),
        );
        let committed_stroke = core.board().unwrap().get("r1").unwrap().stroke.clone();
        assert_ne!(committed_stroke, "#2458d3");
        assert!(core.board().unwrap().can_undo());
        assert_eq!(
            core.defaults_for_slot("shape:rectangle").stroke_color.as_deref(),
            Some(committed_stroke.as_str()),
            "spectrum drag release must update tool defaults"
        );
        assert!(store.read("settings.json").is_some());
    }
    fn adjust_image(id: &str, hash: &str) -> ref_editor::Node {
        let mut image = item(id, Kind::Image, 0., 0.);
        image.asset = Some(hash.to_owned());
        image
    }

    fn png_bytes(image: image::RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        image.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    fn adjust_ui(core: &mut Core, panel: ui::Panel, id: &str, value: ui::Value) -> Vec<Effect> {
        core.dispatch(Event::Ui(panel, id.into(), value), &core.ui_state(false, false))
    }

    #[test]
    fn adjust_panel_builds_preview_controls_and_256_cropped_bins() {
        let hash = "c".repeat(64);
        let mut item = adjust_image("img", &hash);
        item.crop = Some([0.5, 0., 0.5, 1.]);
        let mut core = markup_board(vec![item]);
        core.selection = vec!["img".into()];
        let png = png_bytes(image::RgbaImage::from_fn(2, 1, |x, _| {
            let gray = if x == 0 { 15 } else { 190 };
            image::Rgba([gray, gray, gray, 255])
        }));
        core.store.write(&format!("blobs/{hash}"), &png).unwrap();
        let panel = ui::Panel::Selection;
        adjust_ui(&mut core, panel, "sel:adjust", ui::Value::Click);
        let tree = core.panel(panel).unwrap();
        let popover = tree.find("sel:adjust:popover").unwrap();
        assert!(matches!(&popover.widget, ui::Widget::Popover { open: true, trigger, .. } if trigger.id == "sel:adjust"));
        let ui::Widget::Custom { kind, data } = &popover.find("sel:adjust:histogram").unwrap().widget else {
            panic!("missing adjustment histogram");
        };
        assert_eq!(kind, "adjust-histogram");
        let histogram: ui::AdjustHistogram = serde_json::from_str(data).unwrap();
        assert_eq!(histogram.positions(), [0., 0.5, 1.]);
        assert_eq!(histogram.bars.len(), 256);
        assert_eq!(histogram.bars[190], 100);
        assert_eq!(histogram.bars[15], 0);
        for name in ["exposure", "contrast", "highlights", "shadows", "saturation", "temperature", "tint", "sepia", "sharpness"] {
            assert!(matches!(popover.find(&format!("sel:adjust:{name}")).unwrap().widget, ui::Widget::Slider { .. }));
        }
        assert!(matches!(popover.find("sel:adjust:auto").unwrap().widget, ui::Widget::ActionButton { disabled: false, .. }));
        assert!(matches!(popover.find("sel:adjust:reset").unwrap().widget, ui::Widget::ActionButton { disabled: true, .. }));
        assert!(popover.find("sel:adjust:eyedropper").is_some());
    }

    #[test]
    fn properties_adjust_events_preview_and_commit_only_on_release() {
        let mut core = markup_board(vec![adjust_image("img", &"c".repeat(64))]);
        core.selection = vec!["img".into()];
        run_markup_action(&mut core, Action::OpenProperties);
        let panel = ui::Panel::Properties;
        adjust_ui(&mut core, panel, "properties:adjust", ui::Value::Click);
        assert!(core.panel(panel).unwrap().find("properties:adjust:exposure").is_some());
        let id = "properties:adjust:exposure";
        for value in [0.25, 0.5] {
            let effects = adjust_ui(&mut core, panel, id, ui::Value::Number(value));
            assert!(effects.iter().any(|effect| matches!(effect, Effect::Items { .. })));
            assert!(!core.board().unwrap().can_undo());
        }
        adjust_ui(&mut core, panel, id, ui::Value::Click);
        assert_eq!(core.board().unwrap().committed("img").unwrap().adjust.unwrap().exposure, 0.5);
        run_markup_action(&mut core, Action::Undo);
        assert!(core.board().unwrap().get("img").unwrap().adjust.is_none());
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn properties_sheet_close_mid_adjust_drag_commits_the_preview() {
        let mut core = markup_board(vec![adjust_image("img", &"c".repeat(64))]);
        core.selection = vec!["img".into()];
        run_markup_action(&mut core, Action::OpenProperties);
        let panel = ui::Panel::Properties;
        adjust_ui(&mut core, panel, "properties:adjust", ui::Value::Click);
        adjust_ui(&mut core, panel, "properties:adjust:exposure", ui::Value::Number(0.4));
        assert!(!core.board().unwrap().can_undo());
        adjust_ui(&mut core, panel, "properties:close", ui::Value::Click);
        assert_eq!(core.dialog, None);
        assert!(core.board().unwrap().can_undo(), "closing the sheet commits the drag");
        assert_eq!(core.board().unwrap().committed("img").unwrap().adjust.unwrap().exposure, 0.4);
    }

    #[test]
    fn adjust_level_drags_clamp_the_active_endpoint_and_map_the_midpoint() {
        let mut image = adjust_image("img", &"c".repeat(64));
        let initial = ImageAdjust { levels_black: 0.2, levels_white: 0.8, ..Default::default() };
        image.adjust = Some(initial);
        let mut core = markup_board(vec![image]);
        core.selection = vec!["img".into()];
        let panel = ui::Panel::Selection;
        adjust_ui(&mut core, panel, "sel:adjust", ui::Value::Click);
        let current = |core: &Core| core.board().unwrap().get("img").unwrap().adjust.unwrap();
        let black = "sel:adjust:histogram:levels_black";
        let white = "sel:adjust:histogram:levels_white";
        let mid = "sel:adjust:histogram:levels_mid";
        adjust_ui(&mut core, panel, black, ui::Value::Number(0.9));
        assert!((current(&core).levels_black - 0.79).abs() < 1e-6);
        assert_eq!(current(&core).levels_white, 0.8);
        adjust_ui(&mut core, panel, black, ui::Value::Number(0.2));
        adjust_ui(&mut core, panel, black, ui::Value::Click);
        assert!(!core.board().unwrap().can_undo());
        adjust_ui(&mut core, panel, white, ui::Value::Number(0.1));
        assert_eq!(current(&core).levels_black, 0.2);
        assert!((current(&core).levels_white - 0.21).abs() < 1e-6);
        adjust_ui(&mut core, panel, white, ui::Value::Number(0.8));
        adjust_ui(&mut core, panel, white, ui::Value::Click);
        assert!(!core.board().unwrap().can_undo());
        adjust_ui(&mut core, panel, mid, ui::Value::Number(0.65));
        assert!((current(&core).levels_mid - 0.75).abs() < 1e-6);
        adjust_ui(&mut core, panel, mid, ui::Value::Click);
        run_markup_action(&mut core, Action::Undo);
        assert_eq!(current(&core), initial);
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn adjust_slider_preview_commits_as_one_undo_step() {
        let hash = "b".repeat(64);
        let mut core = markup_board(vec![adjust_image("img", &hash)]);
        core.selection = vec!["img".into()];
        assert!(core.board().unwrap().get("img").unwrap().adjust.is_none());
        for exposure in [0.2, 0.35, 0.5] {
            let effects = core.preview_image_adjust(ImageAdjust { exposure, ..Default::default() });
            assert!(effects.iter().any(|effect| matches!(effect, Effect::Items { .. })));
            assert_eq!(core.board().unwrap().get("img").unwrap().adjust.unwrap().exposure, exposure);
            assert!(!core.board().unwrap().can_undo(), "a live slider preview is not history");
        }
        assert!(core.commit_image_adjust().iter().any(|effect| matches!(effect, Effect::Items { .. })));
        assert!(core.board().unwrap().can_undo());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert!(core.board().unwrap().get("img").unwrap().adjust.is_none(), "one undo removes the whole drag");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Redo), &state);
        assert_eq!(core.board().unwrap().get("img").unwrap().adjust.unwrap().exposure, 0.5);
    }

    #[test]
    fn auto_levels_reads_the_blob_and_reset_clears_adjust() {
        let hash = "c".repeat(64);
        let gradient = image::RgbaImage::from_fn(256, 1, |x, _| image::Rgba([x as u8, x as u8, x as u8, 255]));
        let png = png_bytes(gradient);
        let mut core = markup_board(vec![adjust_image("img", &hash)]);
        core.store.write(&format!("blobs/{hash}"), &png).unwrap();
        core.selection = vec!["img".into()];
        assert_eq!(core.image_adjust_histogram("img"), Some([100; 64]));
        run_markup_action(&mut core, Action::AutoLevels);
        let adjust = core.board().unwrap().get("img").unwrap().adjust.expect("auto levels applied");
        assert!(adjust.levels_black < 0.02 && adjust.levels_white > 0.97, "{adjust:?}");
        assert_eq!(adjust.levels_mid, 0.5);
        assert!(core.board().unwrap().can_undo());
        run_markup_action(&mut core, Action::ResetAdjust);
        assert!(core.board().unwrap().get("img").unwrap().adjust.is_none());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert!(core.board().unwrap().get("img").unwrap().adjust.is_some(), "undo restores Auto Levels");
    }

    #[test]
    fn image_adjust_histogram_reuses_counts_until_the_source_changes() {
        #[derive(Clone, Default)]
        struct CountingStore {
            store: MemoryStore,
            reads: Rc<std::cell::Cell<usize>>,
        }
        impl Store for CountingStore {
            fn read(&self, name: &str) -> Option<Vec<u8>> {
                if name.starts_with("blobs/") {
                    self.reads.set(self.reads.get() + 1);
                }
                self.store.read(name)
            }

            fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
                self.store.write(name, bytes)
            }
        }

        let store = CountingStore::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        let hash = "a".repeat(64);
        let other_hash = "b".repeat(64);
        let mut item = adjust_image("img", &hash);
        let board = doc::Board::from_items("Markup", vec![item.clone()], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let row = |values: [u8; 2]| png_bytes(image::RgbaImage::from_fn(2, 1, |x, _| {
            let gray = values[x as usize];
            image::Rgba([gray, gray, gray, 255])
        }));
        library::write_blob(&core, None, &hash, &row([32, 192])).unwrap();
        library::write_blob(&core, None, &other_hash, &row([64, 128])).unwrap();

        let bars = core.image_adjust_histogram("img").unwrap();
        assert_eq!((bars[8], bars[48]), (100, 100));
        core.selection = vec!["img".into()];
        core.preview_image_adjust(ImageAdjust { exposure: 0.5, ..Default::default() });
        assert_eq!(core.image_adjust_histogram("img"), Some(bars));
        assert!(core.image_adjust_auto_levels("img").is_some());
        assert_eq!(store.reads.get(), 1);

        item.crop = Some([0.5, 0., 0.5, 1.]);
        core.commit_board(Command::Put { items: vec![item.clone()] });
        let bars = core.image_adjust_histogram("img").unwrap();
        assert_eq!((bars[8], bars[48]), (0, 100));
        assert_eq!(store.reads.get(), 2);

        item.asset = Some(other_hash.clone());
        core.commit_board(Command::Put { items: vec![item] });
        assert_eq!(core.image_adjust_histogram("img").unwrap()[32], 100);
        assert_eq!(store.reads.get(), 3);

        library::write_blob(&core, None, &other_hash, &row([64, 224])).unwrap();
        let bars = core.image_adjust_histogram("img").unwrap();
        assert_eq!((bars[32], bars[56]), (0, 100));
        assert_eq!(store.reads.get(), 4);
    }

    #[test]
    fn white_point_eyedropper_sets_temperature_and_tint_in_one_step() {
        let hash = "d".repeat(64);
        let mut core = markup_board(vec![adjust_image("img", &hash)]);
        core.selection = vec!["img".into()];
        run_markup_action(&mut core, Action::AdjustEyedropper);
        assert_eq!(core.tool, Tool::Eyedropper);
        assert!(core.adjust_pick);
        core.dispatch(Event::Pixel([0, 0, 0, 0]), &Default::default());
        assert!(core.adjust_pick);
        assert!(!core.board().unwrap().can_undo());
        let effects = core.dispatch(Event::Pixel([180, 120, 110, 255]), &Default::default());
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Items { .. })));
        let adjust = core.board().unwrap().get("img").unwrap().adjust.expect("white point applied");
        assert!(adjust.temperature < 0.0 && adjust.tint < 0.0, "{adjust:?}");
        assert_eq!(core.tool, Tool::Select);
        assert!(!core.adjust_pick);
        assert!(core.board().unwrap().can_undo());
    }

    #[test]
    fn system_color_pick_blocks_other_picks_until_its_callback_even_after_cancel() {
        for first in [Action::Tool(Tool::Eyedropper), Action::AdjustEyedropper] {
            let mut core = markup_board(vec![adjust_image("img", &"d".repeat(64))]);
            core.selection = vec!["img".into()];
            let effects = core.dispatch(Event::Run(first), &core.ui_state(false, false));
            let request = effects.iter().find_map(|e| match e {
                Effect::PickScreenColor { request } => Some(*request),
                _ => None,
            }).expect("first picker request");
            let adjusted = core.adjust_pick;
            for second in [Action::Tool(Tool::Eyedropper), Action::AdjustEyedropper] {
                let effects = core.dispatch(Event::Run(second), &core.ui_state(false, false));
                assert!(!effects.iter().any(|e| matches!(e, Effect::PickScreenColor { .. })));
                assert_eq!(core.screen_color_pick.as_ref().map(|p| p.request), Some(request));
                assert_eq!(core.adjust_pick, adjusted);
            }
            assert!(core.pick_screen_color_for_ui(ui::Panel::Settings, "settings:color").is_empty());
            core.dispatch(Event::PointerCancel, &Default::default());
            assert!(core.screen_color_pick.is_none());
            let effects = core.dispatch(Event::Run(first), &core.ui_state(false, false));
            assert!(!effects.iter().any(|e| matches!(e, Effect::PickScreenColor { .. })));
            let effects = core.dispatch(Event::ScreenColor { request, rgba: Some([180, 120, 110, 255]) }, &Default::default());
            assert!(!effects.iter().any(|e| matches!(e, Effect::Copy(_) | Effect::Items { .. })));
            let effects = core.dispatch(Event::Run(first), &core.ui_state(false, false));
            let next = effects.iter().find_map(|e| match e {
                Effect::PickScreenColor { request } => Some(*request),
                _ => None,
            }).expect("a new picker after completion");
            core.dispatch(Event::ScreenColor { request, rgba: None }, &Default::default());
            assert!(core.dispatch(Event::Run(first), &core.ui_state(false, false)).is_empty());
            let effects = core.dispatch(Event::ScreenColor { request: next, rgba: Some([180, 120, 110, 255]) }, &Default::default());
            if adjusted {
                assert!(effects.iter().any(|e| matches!(e, Effect::Items { .. })));
            } else {
                assert!(effects.contains(&Effect::Copy("#b4786e".into())));
            }
        }
    }

    #[test]
    fn unavailable_system_picker_finishes_through_canvas_fallback() {
        let mut core = markup_board(vec![adjust_image("img", &"d".repeat(64))]);
        let effects = core.dispatch(Event::Run(Action::Tool(Tool::Eyedropper)), &core.ui_state(false, false));
        let request = effects.iter().find_map(|e| match e {
            Effect::PickScreenColor { request } => Some(*request),
            _ => None,
        }).unwrap();
        core.dispatch(Event::ScreenColorUnavailable { request }, &Default::default());
        assert!(core.dispatch(Event::Run(Action::Tool(Tool::Eyedropper)), &core.ui_state(false, false)).is_empty());
        let effects = core.dispatch(Event::Pixel([180, 120, 110, 255]), &Default::default());
        assert!(effects.contains(&Effect::Copy("#b4786e".into())));
        let effects = core.dispatch(Event::Run(Action::Tool(Tool::Eyedropper)), &core.ui_state(false, false));
        assert!(effects.iter().any(|e| matches!(e, Effect::PickScreenColor { .. })));
    }

    #[test]
    fn white_point_eyedropper_escape_keeps_the_image_and_adjust_popover_open() {
        let chord = keys::parse("escape").unwrap();
        for event in [
            Event::Key(chord.clone()),
            Event::UiKey {
                panel: ui::Panel::Selection, id: "sel:adjust:popover".into(), chord, text: String::new(),
            },
        ] {
            let mut core = markup_board(vec![adjust_image("img", &"d".repeat(64))]);
            core.selection = vec!["img".into()];
            adjust_ui(&mut core, ui::Panel::Selection, "sel:adjust", ui::Value::Click);
            run_markup_action(&mut core, Action::AdjustEyedropper);
            let state = core.ui_state(false, false);
            let effects = core.dispatch(event, &state);
            assert!(effects.contains(&Effect::View));
            assert_eq!(core.tool, Tool::Select);
            assert_eq!(core.adjust_pick_generation(), None);
            assert_eq!(core.selection(), &["img"]);
            assert_eq!(core.popover_id(), Some("sel:adjust:popover"));
        }
    }

    #[test]
    fn white_point_eyedropper_is_disarmed_by_gesture_cancel_and_mode_changes() {
        let item = adjust_image("img", &"d".repeat(64));
        let new_board = doc::Board::from_items("Other", vec![item.clone()], 2).unwrap();
        for event in [
            Event::PointerCancel,
            Event::Run(Action::ShapeTool(tool::ShapeTool::Ellipse)),
            Event::Run(Action::Crop),
            Event::Open(new_board),
        ] {
            let mut core = markup_board(vec![item.clone()]);
            core.selection = vec!["img".into()];
            run_markup_action(&mut core, Action::AdjustEyedropper);
            assert!(core.adjust_pick);
            let state = core.ui_state(false, false);
            core.dispatch(event, &state);
            assert!(!core.adjust_pick);
            let effects = core.dispatch(Event::Pixel([180, 120, 110, 255]), &Default::default());
            assert!(effects.contains(&Effect::Copy("#b4786e".into())));
            assert!(core.board().unwrap().get("img").unwrap().adjust.is_none());
        }
    }

}

/// Eraser and annotate-on-image behaviour through the real pointer path.
#[cfg(test)]
mod ink_tests {
    use super::*;
    use crate::action::Action;
    use crate::tool::{DrawMode, Tool};
    use ref_editor::{Command, Group, Kind, Node};
    use std::collections::BTreeMap;

    fn core_with(items: Vec<Node>) -> Core {
        let mut core = Core::new(Box::new(crate::library::tests::Memory::default()), 1);
        core.dispatch(Event::Open(doc::Board::from_items("Ink", items, 1).unwrap()), &Default::default());
        core
    }

    fn run(core: &mut Core, action: Action) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        let effects = core.dispatch(Event::Run(action), &state);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        effects
    }

    fn pointer(at: [f64; 2], clicks: u32) -> gesture::Pointer {
        gesture::Pointer {
            at, button: gesture::Button::Left, shift: false, alt: false, cmd: false, ctrl: false,
            clicks, space: false, held: None, pressure: None,
        }
    }

    fn send(core: &mut Core, event: Event) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        core.dispatch(event, &state)
    }

    fn drag(core: &mut Core, path: &[[f64; 2]]) {
        send(core, Event::PointerDown(pointer(path[0], 1)));
        for at in &path[1..] {
            send(core, Event::PointerMove(pointer(*at, 1)));
        }
        send(core, Event::PointerUp(pointer(*path.last().unwrap(), 1)));
    }

    fn click(core: &mut Core, at: [f64; 2], clicks: u32) {
        send(core, Event::PointerDown(pointer(at, clicks)));
        send(core, Event::PointerUp(pointer(at, clicks)));
    }

    fn stroke(id: &str, points: &[[f64; 2]]) -> Node {
        let min = points.iter().fold([f64::MAX; 2], |m, p| [m[0].min(p[0]), m[1].min(p[1])]);
        let max = points.iter().fold([f64::MIN; 2], |m, p| [m[0].max(p[0]), m[1].max(p[1])]);
        let mut n = crate::library::item(id, Kind::Path, min[0], min[1]);
        n.points = points.iter().map(|p| [p[0] - min[0], p[1] - min[1]]).collect();
        (n.width, n.height) = ((max[0] - min[0]).max(1.), (max[1] - min[1]).max(1.));
        (n.stroke_width, n.stroke) = (4., "#222222".into());
        n
    }

    fn vline(id: &str, x: f64) -> Node {
        stroke(id, &[[x, 100.], [x, 200.]])
    }

    fn image(id: &str) -> Node {
        let mut n = crate::library::item(id, Kind::Image, 100., 100.);
        (n.width, n.height, n.asset) = (300., 200., Some("a".repeat(64)));
        n
    }

    fn ids(core: &Core) -> Vec<String> {
        let mut ids: Vec<String> = core.board().unwrap().items().iter().map(|n| n.id.clone()).collect();
        ids.sort();
        ids
    }

    fn eraser(items: Vec<Node>) -> Core {
        let mut core = core_with(items);
        run(&mut core, Action::DrawMode(DrawMode::Eraser));
        core
    }

    fn drawn_strokes(core: &Core) -> Vec<Node> {
        core.board().unwrap().items().into_iter().filter(|n| n.kind == Kind::Path).cloned().collect()
    }

    fn group_of(core: &Core, id: &str) -> Option<String> {
        core.board().unwrap().get(id).unwrap().group.clone()
    }

    #[test]
    fn erase_drag_deletes_three_strokes_in_one_undo_step() {
        let mut rect = crate::library::item("rect", Kind::Rectangle, 0., 130.);
        (rect.width, rect.height) = (400., 40.);
        let mut core = eraser(vec![vline("a", 100.), vline("b", 200.), vline("c", 300.), rect]);
        drag(&mut core, &[[50., 150.], [350., 150.]]);
        assert_eq!(ids(&core), vec!["rect"]);
        run(&mut core, Action::Undo);
        assert_eq!(ids(&core), vec!["a", "b", "c", "rect"]);
    }

    #[test]
    fn erase_tap_removes_one_stroke() {
        let mut core = eraser(vec![vline("a", 100.), vline("b", 200.)]);
        click(&mut core, [100., 150.], 1);
        assert_eq!(ids(&core), vec!["b"]);
    }

    #[test]
    fn erase_spares_locked_and_hidden_strokes() {
        let (mut locked, mut hidden) = (vline("locked", 100.), vline("hidden", 200.));
        (locked.locked, hidden.hidden) = (true, true);
        let mut core = eraser(vec![locked, hidden, vline("free", 300.)]);
        drag(&mut core, &[[50., 150.], [350., 150.]]);
        assert_eq!(ids(&core), vec!["hidden", "locked"]);
    }

    #[test]
    fn erase_keeps_a_stroke_bound_by_a_locked_connector_and_drops_unlocked_ones() {
        let mut rect = crate::library::item("rect", Kind::Rectangle, 0., 300.);
        (rect.width, rect.height) = (40., 40.);
        let bind = |id: &str, to: &str, locked: bool| {
            let mut c = crate::library::item(id, Kind::Connector, 0., 300.);
            (c.start_binding, c.end_binding, c.locked) = (Some(to.into()), Some("rect".into()), locked);
            c.hidden = locked;
            c.points = vec![[0., 0.], [50., 50.]];
            c
        };
        let mut core = eraser(vec![
            vline("pinned", 100.), vline("free", 300.), rect, bind("lock-c", "pinned", true), bind("free-c", "free", false),
        ]);
        send(&mut core, Event::PointerMove(pointer([100., 150.], 1)));
        assert_eq!(core.erase_hover(), None);
        send(&mut core, Event::PointerDown(pointer([50., 150.], 1)));
        send(&mut core, Event::PointerMove(pointer([350., 150.], 1)));
        assert_eq!(core.render_item_by_id("pinned").unwrap().opacity, 1.);
        assert_eq!(core.render_item_by_id("free").unwrap().opacity, 0.25);
        send(&mut core, Event::PointerUp(pointer([350., 150.], 1)));
        assert_eq!(ids(&core), vec!["lock-c", "pinned", "rect"]);
        run(&mut core, Action::Undo);
        assert!(ids(&core).contains(&"free-c".to_owned()), "one undo step brings the stroke and its connector back");
    }

    #[test]
    fn erase_hover_fades_the_stroke_clears_on_leave_and_stays_local() {
        let (mut a, mut b, _) = crate::sync::tests::two_peers(vec![vline("a", 100.), vline("b", 300.)]);
        run(&mut a, Action::DrawMode(DrawMode::Eraser));
        let fx = send(&mut a, Event::PointerMove(pointer([100., 150.], 1)));
        assert_eq!(a.erase_hover(), Some("a"));
        assert!((a.render_item_by_id("a").unwrap().opacity - 0.25).abs() < 1e-9);
        assert!(a.board().unwrap().preview_ids().is_empty(), "hover never enters the board preview");
        let presence = fx.iter().rev().find_map(|e| match e {
            Effect::Net(net::Out::Presence { presence, .. }) => Some(presence.clone()),
            _ => None,
        });
        let presence = presence.expect("presence goes out with the move");
        assert!(presence.live.is_empty(), "the peer is sent nothing for a hover");
        sync::on_net(&mut b, net::In::Presence { board: "board-1".into(), node: a.device.node_id(), presence });
        assert_eq!(b.render_item_by_id("a").unwrap().opacity, 1.);
        send(&mut a, Event::PointerMove(pointer([200., 150.], 1)));
        assert_eq!(a.erase_hover(), None);
        assert_eq!(a.render_item_by_id("a").unwrap().opacity, 1.);
        send(&mut a, Event::PointerMove(pointer([300., 150.], 1)));
        assert_eq!(a.erase_hover(), Some("b"));
        send(&mut a, Event::PointerCancel);
        assert_eq!(a.erase_hover(), None);
    }

    #[test]
    fn erase_on_a_read_only_board_does_nothing() {
        let mut core = eraser(vec![vline("a", 100.)]);
        send(&mut core, Event::PointerMove(pointer([100., 150.], 1)));
        assert_eq!(core.render_item_by_id("a").unwrap().opacity, 0.25);
        core.library.locked_by = Some("other-device".into());
        assert_eq!(core.render_item_by_id("a").unwrap().opacity, 1.);
        core.library.locked_by = None;
        core.caps.edit = false;
        assert_eq!(core.render_item_by_id("a").unwrap().opacity, 1.);
        send(&mut core, Event::PointerMove(pointer([100., 150.], 1)));
        assert_eq!(core.erase_hover(), None);
        send(&mut core, Event::PointerDown(pointer([100., 150.], 1)));
        assert!(core.board().unwrap().preview_ids().is_empty());
        send(&mut core, Event::PointerUp(pointer([100., 150.], 1)));
        assert_eq!(ids(&core), vec!["a"]);
    }

    #[test]
    fn erase_cancel_restores_opacity_and_commits_nothing() {
        let mut core = eraser(vec![vline("a", 100.)]);
        send(&mut core, Event::PointerDown(pointer([100., 150.], 1)));
        assert!((core.render_item_by_id("a").unwrap().opacity - 0.25).abs() < 1e-9);
        send(&mut core, Event::PointerCancel);
        assert_eq!(core.render_item_by_id("a").unwrap().opacity, 1.);
        send(&mut core, Event::PointerUp(pointer([100., 150.], 1)));
        assert_eq!(ids(&core), vec!["a"]);
    }

    #[test]
    fn erase_peer_sees_the_marked_fade_then_the_delete() {
        let (mut a, mut b, _) = crate::sync::tests::two_peers(vec![vline("a", 100.)]);
        run(&mut a, Action::DrawMode(DrawMode::Eraser));
        let relay = |a: &Core, fx: &[Effect], b: &mut Core| {
            let presence = fx.iter().rev().find_map(|e| match e {
                Effect::Net(net::Out::Presence { presence, .. }) => Some(presence.clone()),
                _ => None,
            });
            sync::on_net(b, net::In::Presence { board: "board-1".into(), node: a.device.node_id(), presence: presence.unwrap() });
        };
        let fx = send(&mut a, Event::PointerDown(pointer([100., 150.], 1)));
        relay(&a, &fx, &mut b);
        assert!((b.render_item_by_id("a").unwrap().opacity - 0.25).abs() < 1e-3, "peer sees the stroke marked");
        let fx = send(&mut a, Event::PointerUp(pointer([100., 150.], 1)));
        relay(&a, &fx, &mut b);
        let node = a.device.node_id();
        for effect in sync::send_pending(&mut a) {
            if let Effect::Net(net::Out::Doc { bytes, .. }) = effect {
                sync::on_net(&mut b, net::In::DocUpdate { board: "board-1".into(), node: node.clone(), bytes });
            }
        }
        assert!(b.board().unwrap().get("a").is_none(), "then the delete arrives");
    }

    #[test]
    fn erase_an_attached_stroke_leaves_the_image() {
        let mut img = image("img");
        let mut s = stroke("s", &[[150., 150.], [350., 150.]]);
        (img.group, s.group) = (Some("ink-img".into()), Some("ink-img".into()));
        let mut core = eraser(vec![img, s]);
        click(&mut core, [250., 150.], 1);
        assert_eq!(ids(&core), vec!["img"]);
    }

    fn draw_on(core: &mut Core, path: &[[f64; 2]]) {
        run(core, Action::Tool(Tool::Draw));
        drag(core, path);
    }

    #[test]
    fn attach_stroke_mostly_inside_gets_the_image_group_in_one_undo_step() {
        let mut core = core_with(vec![image("img")]);
        draw_on(&mut core, &[[150., 150.], [200., 170.], [300., 200.], [350., 250.]]);
        let strokes = drawn_strokes(&core);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].group.as_deref(), Some("ink-img"));
        assert_eq!(group_of(&core, "img").as_deref(), Some("ink-img"));
        run(&mut core, Action::Undo);
        assert!(drawn_strokes(&core).is_empty());
        assert_eq!(group_of(&core, "img"), None, "one undo removes the stroke and the image's new group");
    }

    #[test]
    fn attach_joins_an_existing_image_group() {
        let mut img = image("img");
        img.group = Some("g-user".into());
        let mut core = core_with(vec![img]);
        draw_on(&mut core, &[[150., 150.], [200., 170.], [300., 200.]]);
        assert_eq!(drawn_strokes(&core)[0].group.as_deref(), Some("g-user"));
    }

    #[test]
    fn attach_is_skipped_outside_locked_or_switched_off() {
        // Starts on the image but ends mostly outside it.
        let mut core = core_with(vec![image("img")]);
        draw_on(&mut core, &[[390., 150.], [450., 150.], [500., 150.], [550., 150.]]);
        assert_eq!(drawn_strokes(&core)[0].group, None);
        assert_eq!(group_of(&core, "img"), None);
        let mut locked = image("img");
        locked.locked = true;
        let mut core = core_with(vec![locked]);
        draw_on(&mut core, &[[150., 150.], [200., 170.], [300., 200.]]);
        assert_eq!(drawn_strokes(&core)[0].group, None);
        let mut core = core_with(vec![image("img")]);
        run(&mut core, Action::ToggleAttachInk);
        assert!(!core.attach_to_image());
        draw_on(&mut core, &[[150., 150.], [200., 170.], [300., 200.]]);
        assert_eq!(drawn_strokes(&core)[0].group, None);
    }

    #[test]
    fn attach_two_peers_annotating_the_same_image_share_one_group_and_move_together() {
        let (mut a, mut b, _) = crate::sync::tests::two_peers(vec![image("img")]);
        draw_on(&mut a, &[[150., 150.], [200., 170.], [250., 200.]]);
        draw_on(&mut b, &[[150., 250.], [200., 260.], [250., 270.]]);
        // Both edit before either update arrives, as two peers drawing at the same moment do.
        let docs = |core: &mut Core| -> Vec<Vec<u8>> {
            sync::send_pending(core).into_iter().filter_map(|e| match e {
                Effect::Net(net::Out::Doc { bytes, .. }) => Some(bytes),
                _ => None,
            }).collect()
        };
        let (from_a, from_b) = (docs(&mut a), docs(&mut b));
        for bytes in from_a {
            sync::on_net(&mut b, net::In::DocUpdate { board: "board-1".into(), node: a.device.node_id(), bytes });
        }
        for bytes in from_b {
            sync::on_net(&mut a, net::In::DocUpdate { board: "board-1".into(), node: b.device.node_id(), bytes });
        }
        for core in [&a, &b] {
            let strokes = drawn_strokes(core);
            assert_eq!(strokes.len(), 2, "{:?}", core.board().unwrap().items().iter().map(|n| (&n.id, &n.group)).collect::<Vec<_>>());
            assert!(strokes.iter().all(|s| s.group.as_deref() == Some("ink-img")));
            assert_eq!(group_of(core, "img").as_deref(), Some("ink-img"));
        }
        run(&mut a, Action::Tool(Tool::Select));
        let before = a.board().unwrap().get("img").unwrap().x;
        click(&mut a, [380., 120.], 1);
        assert_eq!(a.selection.len(), 3, "selecting the image selects the group");
        drag(&mut a, &[[380., 120.], [420., 120.]]);
        let moved = a.board().unwrap().get("img").unwrap().x - before;
        assert!(moved > 0.);
        for s in drawn_strokes(&a) {
            assert!((s.x - (150. + moved)).abs() < 1e-6, "stroke {} moved with the image", s.id);
        }
    }

    #[test]
    fn attach_select_move_and_flip_carry_the_stroke() {
        let mut img = image("img");
        let mut s = stroke("s", &[[120., 150.], [180., 150.]]);
        (img.group, s.group) = (Some("ink-img".into()), Some("ink-img".into()));
        let mut core = core_with(vec![img, s]);
        click(&mut core, [380., 120.], 1);
        let mut sel = core.selection.clone();
        sel.sort();
        assert_eq!(sel, vec!["img", "s"]);
        run(&mut core, Action::FlipHorizontal);
        let board = core.board().unwrap();
        let (img, s) = (board.get("img").unwrap(), board.get("s").unwrap());
        assert!(img.flip_x && s.flip_x);
        // The stroke centre (150) mirrors about the image centre (250).
        assert!((s.x + s.width / 2. - 350.).abs() < 1e-6, "stroke centre at {}", s.x + s.width / 2.);
        drag(&mut core, &[[380., 120.], [400., 140.]]);
        let (dx, dy) = (core.board().unwrap().get("img").unwrap().x - 100., core.board().unwrap().get("img").unwrap().y - 100.);
        assert!(dx > 0. && dy > 0.);
        let s = core.board().unwrap().get("s").unwrap();
        assert!((s.x + s.width / 2. - (350. + dx)).abs() < 1e-6 && (s.y - (150. + dy)).abs() < 1e-6);
    }

    #[test]
    fn attach_detach_clears_only_the_strokes_group() {
        let mut img = image("img");
        let (mut s1, mut s2) = (stroke("s1", &[[120., 150.], [180., 150.]]), stroke("s2", &[[120., 170.], [180., 170.]]));
        for n in [&mut img, &mut s1, &mut s2] {
            n.group = Some("g-in".into());
        }
        let mut core = core_with(vec![img, s1, s2]);
        let groups: BTreeMap<String, Group> = [
            ("g-root".to_owned(), Group { name: "root".into(), parent: None, fill: None, ..Default::default() }),
            ("g-in".to_owned(), Group { name: "in".into(), parent: Some("g-root".into()), fill: None, ..Default::default() }),
        ].into();
        core.commit_board(Command::PutGroups { groups: groups.clone() });
        core.selection = vec!["s1".into()];
        run(&mut core, Action::DetachInk);
        assert_eq!(group_of(&core, "s1"), None);
        assert_eq!(group_of(&core, "s2").as_deref(), Some("g-in"));
        assert_eq!(group_of(&core, "img").as_deref(), Some("g-in"));
        assert_eq!(core.board().unwrap().groups(), &groups, "both user groups stay");
    }

    #[test]
    fn attach_detach_releases_the_image_from_its_own_ink_group_only_when_alone() {
        for with_caption in [false, true] {
            let (mut img, mut s) = (image("img"), stroke("s", &[[120., 150.], [180., 150.]]));
            (img.group, s.group) = (Some("ink-img".into()), Some("ink-img".into()));
            let mut items = vec![img, s];
            if with_caption {
                let mut caption = crate::library::item("caption", Kind::Note, 450., 100.);
                caption.group = Some("ink-img".into());
                items.push(caption);
            }
            let mut core = core_with(items);
            core.selection = vec!["s".into()];
            assert!(attach::can_detach(core.board().unwrap(), &core.selection));
            run(&mut core, Action::DetachInk);
            assert_eq!(group_of(&core, "s"), None);
            assert_eq!(group_of(&core, "img").as_deref(), with_caption.then_some("ink-img"));
            assert!(!attach::can_detach(core.board().unwrap(), &core.selection));
        }
    }

    #[test]
    fn attach_detach_last_stroke_keeps_the_image_in_its_outer_group() {
        let caption = crate::library::item("caption", Kind::Note, 450., 100.);
        let mut core = core_with(vec![image("img"), caption]);
        draw_on(&mut core, &[[150., 150.], [200., 170.], [250., 200.]]);
        let stroke = drawn_strokes(&core)[0].id.clone();
        assert_eq!(group_of(&core, &stroke).as_deref(), Some("ink-img"));
        core.selection = vec!["img".into(), "caption".into()];
        run(&mut core, Action::Group);
        let outer = group_of(&core, "caption").unwrap();
        assert_eq!(core.board().unwrap().groups()["ink-img"].parent.as_deref(), Some(outer.as_str()));

        core.selection = vec![stroke.clone()];
        run(&mut core, Action::DetachInk);
        assert_eq!(group_of(&core, &stroke), None);
        assert_eq!(group_of(&core, "img").as_deref(), Some(outer.as_str()));
        assert_eq!(group_of(&core, "caption").as_deref(), Some(outer.as_str()));
    }

    #[test]
    fn attach_double_click_selects_the_image_alone_and_offers_crop() {
        for user_group in [false, true] {
            let (mut img, mut s) = (image("img"), stroke("s", &[[200., 150.], [300., 150.]]));
            let group = if user_group { "g-user" } else { "ink-img" };
            (img.group, s.group) = (Some(group.into()), Some(group.into()));
            let mut core = core_with(vec![img, s]);
            click(&mut core, [120., 120.], 1);
            // Without canvas_first (web) a click on a group member selects the whole group.
            assert_eq!(core.selection.len(), 2);
            click(&mut core, [120., 120.], 2);
            assert_eq!(core.selection, vec!["img"], "user_group = {user_group}");
            assert!(core.panel(crate::ui::Panel::Selection).unwrap().find("sel:crop").is_some());
        }
    }

    #[test]
    fn attach_duplicate_and_paste_give_copies_their_own_group() {
        let (mut img, mut s) = (image("img"), stroke("s", &[[150., 150.], [250., 150.]]));
        (img.group, s.group) = (Some("ink-img".into()), Some("ink-img".into()));
        let mut core = core_with(vec![img, s]);
        core.selection = vec!["img".into(), "s".into()];
        let copy = run(&mut core, Action::Copy);
        let text = copy.iter().find_map(|e| match e {
            Effect::CopyRich { text, .. } | Effect::CopyImage { text, .. } => Some(text.clone()),
            _ => None,
        }).unwrap();
        run(&mut core, Action::Duplicate);
        let dup = core.selection.clone();
        send(&mut core, Event::Paste(text));
        let pasted = core.selection.clone();
        for copies in [dup, pasted] {
            assert_eq!(copies.len(), 2);
            let board = core.board().unwrap();
            let new_img = copies.iter().find(|id| board.get(id).unwrap().kind == Kind::Image).unwrap();
            let want = attach::group_id(new_img);
            assert_ne!(want, "ink-img");
            assert!(copies.iter().all(|id| board.get(id).unwrap().group.as_deref() == Some(want.as_str())));
        }
        // The original group holds only the original two, so moving it no longer moves the copies.
        let in_original = core.board().unwrap().items().iter().filter(|n| n.group.as_deref() == Some("ink-img")).count();
        assert_eq!(in_original, 2);
    }
}

#[cfg(test)]
mod viewer_tests {
    use super::*;
    use crate::gesture::{Button, Pointer};

    fn viewer() -> Core {
        let mut core = crate::access::tests::core(7);
        core.auth.user = None;
        core.access.token = None;
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        fixtures::open_board(&mut core);
        fixtures::demo_camera(&mut core);
        core.set_capabilities(Capabilities::viewer());
        core
    }

    fn at(at: [f64; 2], clicks: u32) -> Pointer {
        Pointer { at, button: Button::Left, shift: false, alt: false, cmd: false, ctrl: false, clicks, space: false, held: None, pressure: None }
    }

    fn image(core: &Core) -> (String, [f64; 2], [f64; 2]) {
        let board = core.board().unwrap();
        let node = board.items().into_iter().find(|n| n.kind == ref_editor::Kind::Image).unwrap();
        let r = core.camera().rect_to_screen([node.x, node.y, node.width, node.height]);
        (node.id.clone(), [r[0] + r[2] / 2., r[1] + r[3] / 2.], [node.x, node.y])
    }

    fn drag(core: &mut Core, from: [f64; 2], by: [f64; 2]) -> Vec<Effect> {
        let state = Default::default();
        let to = [from[0] + by[0], from[1] + by[1]];
        let mut fx = core.dispatch(Event::PointerDown(at(from, 1)), &state);
        fx.extend(core.dispatch(Event::PointerMove(at(to, 1)), &state));
        fx.extend(core.dispatch(Event::PointerUp(at(to, 1)), &state));
        fx
    }

    #[test]
    fn viewer_drag_pans_on_items_and_empty_canvas_without_editing() {
        let mut core = viewer();
        let (id, center, world) = image(&core);
        let before = core.camera();
        let fx = drag(&mut core, center, [120., 40.]);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_) | Effect::Marquee(_) | Effect::Items { .. })), "{fx:?}");
        assert_eq!([core.camera().x - before.x, core.camera().y - before.y], [120., 40.]);
        let node = core.board().unwrap().get(&id).unwrap().clone();
        assert_eq!([node.x, node.y], world);
        assert!(core.selection().is_empty());
        assert!(core.board().unwrap().preview_ids().is_empty());

        // Empty canvas far away from every item: pan, never a marquee.
        core.camera = Camera { x: 100_000., y: 100_000., zoom: 1., flip_x: false };
        let fx = drag(&mut core, [20., 20.], [-30., 10.]);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Marquee(_))), "{fx:?}");
        assert_eq!([core.camera().x, core.camera().y], [99_970., 100_010.]);
    }

    #[test]
    fn refused_read_only_commit_drops_the_drag_preview() {
        let mut core = viewer();
        core.set_capabilities(Capabilities::all());
        let (id, _, _) = image(&core);
        let mut moved = core.board().unwrap().get(&id).unwrap().clone();
        moved.x += 50.;
        core.board.as_mut().unwrap().preview(vec![moved.clone()]);
        core.library.locked_by = Some("other window".into());
        let fx = core.commit_board(ref_editor::Command::Put { items: vec![moved] });
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(core.board().unwrap().preview_ids().is_empty());
    }

    #[test]
    fn viewer_double_tap_opens_the_image_full_screen_and_shell_effects_follow() {
        let mut core = viewer();
        let (id, center, _) = image(&core);
        let cam_before = core.camera();
        let state = Default::default();
        core.dispatch(Event::PointerDown(at(center, 1)), &state);
        core.dispatch(Event::PointerUp(at(center, 1)), &state);
        let fx = core.dispatch(Event::PointerDown(at(center, 2)), &state);
        core.dispatch(Event::PointerUp(at(center, 2)), &state);
        let slide = core.modes().slideshow.as_ref().expect("image opened full-screen");
        assert_eq!(slide.ids[slide.index], id);
        assert!(slide.ids.len() > 1, "other images stay reachable by swiping");
        assert!(!slide.playing);
        assert!(core.selection().is_empty(), "viewer open_image must not leave the image selected");
        assert!(fx.contains(&Effect::Fullscreen(true)), "{fx:?}");
        assert!(!fx.iter().any(|e| matches!(e, Effect::KeepAwake(_))));

        let fx = core.dispatch(Event::Run(Action::SlideshowPlay), &state);
        assert!(fx.contains(&Effect::KeepAwake(true)), "{fx:?}");
        let fx = core.dispatch(Event::Run(Action::Slideshow), &state);
        assert!(fx.contains(&Effect::Fullscreen(false)) && fx.contains(&Effect::KeepAwake(false)), "{fx:?}");
        assert!(core.selection().is_empty(), "exiting viewer slideshow must not select the image");
        assert_eq!(core.camera(), cam_before, "exiting viewer slideshow must restore the pre-slideshow camera");

        // Editors keep the desktop behaviour: double-clicking an image does not open it.
        let mut editor = viewer();
        editor.set_capabilities(Capabilities::all());
        let (_, center, _) = image(&editor);
        editor.dispatch(Event::PointerDown(at(center, 2)), &state);
        assert!(editor.modes().slideshow.is_none());
    }

    #[test]
    fn title_effect_follows_the_open_board() {
        let mut core = crate::access::tests::core(7);
        let board = doc::Board::from_items("Moodboard", vec![], 1).unwrap();
        let fx = core.dispatch(Event::Open(board), &Default::default());
        assert!(fx.contains(&Effect::Title("Moodboard".into())), "{fx:?}");
        let fx = core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        assert!(!fx.iter().any(|e| matches!(e, Effect::Title(_))));

        let fx = core.dispatch(
            Event::Ui(ui::Panel::TopBar, "topbar:title".into(), ui::Value::Text("Renamed".into())),
            &core.ui_state(false, false),
        );
        assert!(fx.contains(&Effect::Title("Renamed".into())), "{fx:?}");
        let fx = core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert!(fx.contains(&Effect::Title("Moodboard".into())), "{fx:?}");
        assert!(fx.iter().any(|e| matches!(e, Effect::Items { .. })), "{fx:?}");
        assert!(!fx.contains(&Effect::View), "{fx:?}");
    }

    #[test]
    fn waiting_viewer_never_lands_on_a_blank_page() {
        let mut core = viewer();
        fixtures::share_guest_waiting(&mut core);
        let board = core.board_id.clone().unwrap();
        core.dialog = Some(ui::Panel::Share);
        let state = Default::default();
        // Esc and the dialog's close / keep-waiting buttons keep the waiting state.
        core.dispatch(Event::Run(Action::ClosePopover), &state);
        core.dispatch(Event::Ui(ui::Panel::Share, "share:keep-waiting".into(), ui::Value::Click), &state);
        assert_eq!((core.dialog, core.board_id.as_deref()), (Some(ui::Panel::Share), Some(board.as_str())));
        let tree = core.panel(ui::Panel::Share).unwrap();
        assert!(tree.find("share:keep-waiting").is_none());
        assert!(tree.find("share:cancel-request").is_some());

        // Cancelling ends the request but shows that, instead of an empty page.
        core.dispatch(Event::Ui(ui::Panel::Share, "share:cancel-request".into(), ui::Value::Click), &state);
        assert_eq!((core.dialog, core.board_id.as_deref()), (Some(ui::Panel::Share), Some(board.as_str())));
        assert!(!core.access.pending.contains_key(&board));
        let tree = core.panel(ui::Panel::Share).unwrap();
        assert!(matches!(&tree.find("share:waiting").unwrap().widget,
            ui::Widget::Text { text, .. } if text == "Request cancelled"));
        assert!(tree.find("share:cancel-request").is_none());
    }

    #[test]
    fn viewer_empty_board_says_it_is_read_only() {
        let mut core = crate::access::tests::core(7);
        library::create(&mut core, "Empty", "");
        core.set_capabilities(Capabilities::viewer());
        let tree = core.panel(ui::Panel::Empty).unwrap();
        assert!(matches!(&tree.find("empty:title").unwrap().widget,
            ui::Widget::Text { text, .. } if text == "This board is empty."));
        assert!(tree.find("empty:foot").is_none());
        core.set_capabilities(Capabilities::all());
        assert!(core.panel(ui::Panel::Empty).unwrap().find("empty:foot").is_some());
    }

    #[test]
    fn signed_out_guest_ended_states_show_notice_keep_topbar_and_resist_dismiss() {
        // B1 + S1: signed-out guest (auth.user == None) denied or cancelled never sees Google Sign-In,
        // keeps brand-only TopBar, and cannot dismiss Panel::Share onto a blank page.
        let owner = crate::access::tests::core(1);
        let owner_node = owner.device.node_id();
        let board = "board-ended";

        // 1. Denied after pending guest grant.
        let mut guest = viewer();
        guest.board = None;
        guest.board_id = Some(board.into());
        guest.dialog = Some(ui::Panel::Share);
        guest.access.pending.insert(board.into(), crate::access::Pending {
            owner: owner_node.clone(),
            since: guest.device.now_ms(),
            asked_at: Some(0),
            approval_confirmed: false,
            retried: false,
            grant: Some(("lnk1".into(), "sec1".into())),
        });
        guest.sync.sessions.insert(board.into(), crate::sync::Session::default());
        assert!(guest.auth.user.is_none());

        let waiting_tree = guest.panel(ui::Panel::Share).unwrap();
        assert!(waiting_tree.find("share:sign-in").is_none());
        assert!(waiting_tree.find("share:wait-card").is_some());

        let deny_bytes = serde_json::to_vec(&serde_json::json!({
            "denied": { "reason": "This invite link no longer works. Ask for a new one." }
        })).unwrap();
        let _ = crate::access::on_message(&mut guest, board, &owner_node, &deny_bytes).unwrap();
        assert_eq!(guest.dialog, Some(ui::Panel::Share));
        assert!(guest.board().is_none());
        let ended_tree = guest.panel(ui::Panel::Share).unwrap();
        assert!(ended_tree.find("share:sign-in").is_none(), "signed-out guest must not see Google Sign-In");
        assert!(matches!(
            &ended_tree.find("share:waiting").unwrap().widget,
            ui::Widget::Text { text, .. } if text == "Link unavailable"
        ));
        let top = guest.panel(ui::Panel::TopBar).expect("brand-only TopBar must stay visible");
        assert!(top.find("topbar:brand").is_some());
        assert!(top.find("topbar:waiting-home").is_none());

        // Escape and backdrop/done clicks cannot close the ended dialog onto a blank screen.
        let state = Default::default();
        guest.dispatch(Event::Run(Action::ClosePopover), &state);
        assert_eq!(guest.dialog, Some(ui::Panel::Share));
        guest.dispatch(Event::Ui(ui::Panel::Share, "share".into(), ui::Value::Click), &state);
        assert_eq!(guest.dialog, Some(ui::Panel::Share));
        guest.dispatch(Event::Ui(ui::Panel::Share, "share:done".into(), ui::Value::Click), &state);
        assert_eq!(guest.dialog, Some(ui::Panel::Share));

        // 2. Cancelling from the waiting toast calls show_ended for a viewer.
        let mut via_toast = viewer();
        via_toast.board = None;
        via_toast.board_id = Some(board.into());
        via_toast.dialog = None;
        via_toast.access.pending.insert(board.into(), crate::access::Pending {
            owner: owner_node.clone(),
            since: via_toast.device.now_ms(),
            asked_at: Some(0),
            approval_confirmed: false,
            retried: false,
            grant: Some(("lnk2".into(), "sec2".into())),
        });
        via_toast.sync.sessions.insert(board.into(), crate::sync::Session::default());
        via_toast.dispatch(Event::Ui(ui::Panel::Toasts, "toasts:access-wait:cancel".into(), ui::Value::Click), &state);
        assert_eq!(via_toast.dialog, Some(ui::Panel::Share));
        assert_eq!(via_toast.board_id(), Some(board));
        let toast_ended = via_toast.panel(ui::Panel::Share).unwrap();
        assert!(toast_ended.find("share:sign-in").is_none());
        assert!(matches!(
            &toast_ended.find("share:waiting").unwrap().widget,
            ui::Widget::Text { text, .. } if text == "Request cancelled"
        ));
        assert!(via_toast.panel(ui::Panel::TopBar).unwrap().find("topbar:brand").is_some());
    }

    #[test]
    fn removing_admitted_guest_closes_board_and_shows_ended_notice() {
        // B2: owner remove_guest closes the open board on the removed guest (viewer and desktop)
        // and shows the ended notice on a signed-out viewer even though the rev+1 record is stored.
        let mut owner = crate::access::tests::core(1);
        let owner_node = owner.device.node_id();
        let board = "board-1";
        let items: Vec<ref_editor::Node> = (0..6)
            .map(|i| {
                let mut n = crate::tool::place(crate::tool::Tool::Note, [i as f64 * 100., 0.], 1., i).unwrap();
                n.id = format!("n{i}");
                n
            })
            .collect();
        owner.board_id = Some(board.into());
        owner.board = Some(doc::Board::from_items("Shared Board", items, 1).unwrap());
        owner.sync.ticket = owner_node.clone();
        crate::access::tests::shared(&mut owner, "other-peer", crate::access::Role::Viewer);
        let link_fx = crate::access::create_link(&mut owner, board, crate::access::Role::Editor, false).unwrap();
        let link_url = link_fx.iter().find_map(|e| match e {
            Effect::Copy(url) => Some(url.clone()),
            _ => None,
        }).expect("create_link copies guest link");

        let mut guest = viewer();
        guest.board = None;
        guest.board_id = None;
        let guest_node = guest.device.node_id();
        assert!(guest.auth.user.is_none());

        let _ = crate::sync::open_link(&mut guest, &link_url);
        let link_join_fx = crate::sync::on_net(&mut guest, net::In::PeerSeen {
            board: board.into(), node: owner_node.clone(),
        });
        let join_bytes = link_join_fx.iter().find_map(|e| match e {
            Effect::Net(net::Out::Access { bytes, .. }) => Some(bytes.clone()),
            _ => None,
        }).expect("guest sends LinkJoin");
        let admit_fx = crate::access::on_message(&mut owner, board, &guest_node, &join_bytes).unwrap();
        let rec_bytes = admit_fx.iter().find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == &guest_node => Some(bytes.clone()),
            _ => None,
        }).expect("owner sends rev+1 record");
        let _ = crate::sync::on_net(&mut guest, net::In::Access {
            board: board.into(), node: owner_node.clone(), bytes: rec_bytes,
        });
        let snap = owner.board.as_ref().unwrap().snapshot().unwrap();
        let _ = crate::sync::on_net(&mut guest, net::In::DocUpdate {
            board: board.into(), node: owner_node.clone(), bytes: snap,
        });
        assert!(guest.board_visible(), "admitted guest should see the open board");

        // B4 defense: even on an Editor guest link, viewer mode never sends net::Out::Doc on tick or apply_update.
        let tick_fx = crate::sync::tick(&mut guest);
        assert!(!tick_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))), "{tick_fx:?}");

        // S4: a remote mass-delete on a viewer (!caps.library) writes no version files and raises no version alert.
        owner.board.as_mut().unwrap().commit(ref_editor::Command::Delete {
            ids: (0..6).map(|i| format!("n{i}")).collect(),
        }).unwrap();
        let del_snap = owner.board.as_ref().unwrap().snapshot().unwrap();
        let del_fx = crate::sync::on_net(&mut guest, net::In::DocUpdate {
            board: board.into(), node: owner_node.clone(), bytes: del_snap,
        });
        assert!(!del_fx.iter().any(|e| matches!(e, Effect::Net(net::Out::Doc { .. }))), "{del_fx:?}");
        assert!(crate::versions::list(&guest).is_empty(), "viewer must not write version snapshots");
        assert!(guest.sync.toasts.version_alert.is_none(), "viewer must not queue version alert");

        // Owner removes the guest.
        let rm_fx = crate::access::remove_guest(&mut owner, board, &guest_node).unwrap();
        let rm_bytes = rm_fx.iter().find_map(|e| match e {
            Effect::Net(net::Out::Access { node, bytes, .. }) if node == &guest_node => Some(bytes.clone()),
            _ => None,
        }).expect("owner sends removal record to removed guest");
        let after_fx = crate::sync::on_net(&mut guest, net::In::Access {
            board: board.into(), node: owner_node.clone(), bytes: rm_bytes,
        });
        assert!(after_fx.contains(&Effect::BoardChanged));
        assert!(guest.board().is_none(), "removed guest board must be closed");
        assert!(!guest.board_visible());
        assert_eq!(guest.dialog, Some(ui::Panel::Share));
        assert!(crate::access::record(&guest, board).is_some(), "rev+1 record is stored");
        assert!(!crate::access::has_device_access(&guest, board));

        let share_tree = guest.panel(ui::Panel::Share).unwrap();
        assert!(share_tree.find("share:sign-in").is_none());
        assert!(matches!(
            &share_tree.find("share:waiting").unwrap().widget,
            ui::Widget::Text { text, .. } if text == "You no longer have access to this board"
        ));
        assert!(guest.panel(ui::Panel::TopBar).unwrap().find("topbar:brand").is_some());
        let toasts_tree = guest.panel(ui::Panel::Toasts).unwrap();
        assert!(format!("{toasts_tree:?}").contains("Access removed"));
        // Escape / backdrop cannot dismiss the ended notice on a viewer.
        let state = Default::default();
        guest.dispatch(Event::Run(Action::ClosePopover), &state);
        assert_eq!(guest.dialog, Some(ui::Panel::Share));
        guest.dispatch(Event::Ui(ui::Panel::Share, "share".into(), ui::Value::Click), &state);
        assert_eq!(guest.dialog, Some(ui::Panel::Share));
    }

    #[test]
    fn viewer_double_tap_media_opens_player_without_selecting() {
        let mut core = viewer();
        let mut gif: ref_editor::Node = serde_json::from_value(serde_json::json!({
            "id": "gif1", "kind": "gif", "x": 100, "y": 100, "width": 200, "height": 150,
            "rotation": 0, "opacity": 1, "z": 10, "locked": false, "name": "loop.gif",
            "fill": "transparent", "stroke": "transparent", "strokeWidth": 0, "text": "",
            "fontSize": 16, "points": [], "asset": null, "url": null, "comment": ""
        })).unwrap();
        gif.asset = Some("a".repeat(64));
        core.dispatch(Event::Open(doc::Board::from_items("G", vec![gif], 1).unwrap()), &Default::default());
        core.camera = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let state = Default::default();
        core.dispatch(Event::PointerDown(at([150., 150.], 2)), &state);
        assert!(core.panel(ui::Panel::Player).is_some());
        assert!(core.selection().is_empty(), "viewer opening player must not select the item");
    }

    #[test]
    fn draw_session_persists_across_draw_shapes_and_drag_draws_ellipse() {
        let mut core = Core::new(Box::new(crate::library::tests::Memory::default()), 1);
        core.dispatch(Event::Open(doc::Board::from_items("Board", Vec::new(), 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        core.camera = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        assert!(!core.ui_state(false, false).draw_active);

        // Enter draw mode via PureRef chord Shift+Mod+D.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("shift+mod+d").unwrap()), &state);
        assert_eq!(core.tool(), Tool::Draw);
        assert!(core.ui_state(false, false).draw_active);

        // Press C -> Ellipse shape inside the draw session, keeping draw_session active.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("c").unwrap()), &state);
        assert_eq!(core.tool(), Tool::Ellipse);
        assert_eq!(core.shape_tool, tool::ShapeTool::Ellipse);
        assert!(core.ui_state(false, false).draw_active);

        // Drag-draw an ellipse; commit keeps tool = Ellipse and draw_session = true.
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(at([100., 100.], 1)), &state);
        core.dispatch(Event::PointerMove(at([260., 220.], 1)), &state);
        core.dispatch(Event::PointerUp(at([260., 220.], 1)), &state);
        assert_eq!(core.tool(), Tool::Ellipse);
        assert!(core.ui_state(false, false).draw_active);
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, Kind::Ellipse);
        assert!((items[0].width - 160.).abs() < 1e-6);
        assert!((items[0].height - 120.).abs() < 1e-6);

        // R, L, D, E all stay inside the draw session.
        for (k, want_tool) in [("r", Tool::Rectangle), ("l", Tool::Rectangle), ("d", Tool::Draw), ("e", Tool::Draw)] {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Key(keys::parse(k).unwrap()), &state);
            assert_eq!(core.tool(), want_tool, "key `{k}`");
            assert!(core.ui_state(false, false).draw_active, "key `{k}` keeps draw_active");
        }

        // Switching to a non-draw tool (Hand) or Escape clears the draw session.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("h").unwrap()), &state);
        assert_eq!(core.tool(), Tool::Hand);
        assert!(!core.ui_state(false, false).draw_active);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("r").unwrap()), &state);
        assert_eq!(core.tool(), Tool::Rectangle);
        assert!(!core.ui_state(false, false).draw_active);

        // Escape leaves draw mode.
        core.dispatch(Event::Key(keys::parse("shift+mod+d").unwrap()), &core.ui_state(false, false));
        assert!(core.ui_state(false, false).draw_active);
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &core.ui_state(false, false));
        assert!(!core.ui_state(false, false).draw_active, "Escape ends the draw session");
    }

    /// Paths that set `tool` directly (eyedropper cancel, add page, PureRef page import) must not
    /// leave a stale draw session that R / E / 1 would revive.
    #[test]
    fn stale_draw_session_does_not_survive_a_non_draw_tool() {
        let mut core = Core::new(Box::new(crate::library::tests::Memory::default()), 1);
        core.dispatch(Event::Open(doc::Board::from_items("Board", Vec::new(), 1).unwrap()), &Default::default());
        core.dispatch(Event::Key(keys::parse("shift+mod+d").unwrap()), &core.ui_state(false, false));
        assert!(core.ui_state(false, false).draw_active);

        // Eyedropper armed mid-session (as `start_adjust_eyedropper` does), then cancelled by the tool switch.
        core.adjust_pick = true;
        core.tool = Tool::Eyedropper;
        core.dispatch(Event::Run(Action::Tool(Tool::Rectangle)), &core.ui_state(false, false));
        assert_eq!(core.tool(), Tool::Rectangle);
        assert!(!core.ui_state(false, false).draw_active, "R after leaving draw tools is the plain Rectangle tool");
        assert_eq!(keys::resolve_for_with(&keys::parse("e").unwrap(), &core.ui_state(false, false), crate::Platform::current(), &Default::default()),
            Some(Action::Tool(Tool::Sticker)));

        // Same through the shape picker.
        core.dispatch(Event::Key(keys::parse("shift+mod+d").unwrap()), &core.ui_state(false, false));
        core.tool = Tool::Select;
        core.dispatch(Event::Run(Action::ShapeTool(tool::ShapeTool::Ellipse)), &core.ui_state(false, false));
        assert_eq!(core.tool(), Tool::Ellipse);
        assert!(!core.ui_state(false, false).draw_active);
    }

    #[test]
    fn parity1_modifier_drags_commit_undo_in_one_step_and_show_opacity_hud() {
        let mut core = Core::new(Box::new(crate::library::tests::Memory::default()), 1);
        let asset = "c".repeat(64);
        let mut img = tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        img.id = "img".into();
        img.kind = Kind::Image;
        img.x = 100.;
        img.y = 100.;
        img.width = 200.;
        img.height = 100.;
        img.asset = Some(asset.clone());
        let board = doc::Board::from_items("Board", vec![img], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());

        let ptr = |at, shift, alt, cmd| gesture::Pointer {
            at, button: gesture::Button::Left, shift, alt, cmd, ctrl: false,
            clicks: 1, space: false, held: None, pressure: None,
        };
        let s = core.ui_state(false, false);

        // ⌥⇧⌘ Opacity drag: shows "Opacity 60 %" HUD, commits in one undo step, Escape cancels cleanly.
        core.dispatch(Event::PointerDown(ptr([150., 150.], true, true, true)), &s);
        core.dispatch(Event::PointerMove(ptr([70., 150.], true, true, true)), &s);
        assert_eq!(core.hud_view().map(|h| h.text), Some("Opacity 60 %".into()));
        // Escape cancels and restores original opacity without undo entry.
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &s);
        assert!(core.hud_view().is_none());
        assert_eq!(core.board().unwrap().get("img").unwrap().opacity, 1.0);
        assert!(!core.board().unwrap().can_undo());

        // Commit opacity drag and undo in one step.
        core.dispatch(Event::PointerDown(ptr([150., 150.], true, true, true)), &s);
        core.dispatch(Event::PointerMove(ptr([70., 150.], true, true, true)), &s);
        core.dispatch(Event::PointerUp(ptr([70., 150.], true, true, true)), &s);
        assert!(core.hud_view().is_none());
        assert!((core.board().unwrap().get("img").unwrap().opacity - 0.6).abs() < 1e-9);
        assert_eq!(core.board().unwrap().get("img").unwrap().asset.as_deref(), Some(asset.as_str()));
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().get("img").unwrap().opacity, 1.0);
        assert!(!core.board().unwrap().can_undo());

        // ⌥⇧ Flip and ⌥⌘ Scale each commit in one undo step and preserve asset.
        core.dispatch(Event::PointerDown(ptr([150., 150.], true, true, false)), &s);
        core.dispatch(Event::PointerMove(ptr([190., 150.], true, true, false)), &s);
        core.dispatch(Event::PointerUp(ptr([190., 150.], true, true, false)), &s);
        assert!(core.board().unwrap().get("img").unwrap().flip_x);
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert!(!core.board().unwrap().get("img").unwrap().flip_x);

        core.dispatch(Event::PointerDown(ptr([150., 150.], false, true, true)), &s);
        core.dispatch(Event::PointerMove(ptr([230., 150.], false, true, true)), &s);
        core.dispatch(Event::PointerUp(ptr([230., 150.], false, true, true)), &s);
        assert!(core.board().unwrap().get("img").unwrap().width > 200.);
        assert_eq!(core.board().unwrap().get("img").unwrap().asset.as_deref(), Some(asset.as_str()));
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert!((core.board().unwrap().get("img").unwrap().width - 200.).abs() < 1e-6);
    }

    #[test]
    fn parity1_held_letters_stationary_key_up_coords_and_color_probe() {
        let mut core = Core::new(Box::new(crate::library::tests::Memory::default()), 1);
        let asset = "d".repeat(64);
        let mut img = tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        img.id = "img".into();
        img.kind = Kind::Image;
        img.x = 100.;
        img.y = 100.;
        img.width = 200.;
        img.height = 100.;
        img.asset = Some(asset.clone());
        let board = doc::Board::from_items("Board", vec![img], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        core.library.assets.insert(asset.clone(), library::Asset {
            id: asset.clone(), name: "ref.png".into(), width: 400., height: 200.,
            mime: "image/png".into(), size: 123, animated: false, duration: None,
            poster: None, storage: "local".into(), dhash: None,
        });

        let held_ptr = |at, ch, shift| gesture::Pointer {
            at, button: gesture::Button::Left, shift, alt: false, cmd: false, ctrl: false,
            clicks: 1, space: false, held: Some(ch), pressure: None,
        };
        let s = core.ui_state(false, false);

        // 1. Held S probe: live HUD + swatch on press/move (no copy/notice), copies hex ONCE on HeldKeyUp('s').
        let fx_down = core.dispatch(Event::PointerDown(held_ptr([150., 125.], 's', false)), &s);
        assert!(fx_down.iter().any(|e| matches!(e, Effect::PickPixel { asset: a, .. } if a == &asset)));
        let fx_px = core.dispatch(Event::Pixel([0x12, 0x34, 0x56, 0xff]), &s);
        assert!(!fx_px.iter().any(|e| matches!(e, Effect::Copy(_) | Effect::Notice(_))), "probe must not copy early");
        let hud = core.hud_view().expect("color probe HUD");
        assert_eq!(hud.text, "#123456  RGB 18, 52, 86  HSV 210°, 79%, 34%");
        assert_eq!(hud.swatch, Some([0x12, 0x34, 0x56]));
        // Stationary HeldKeyUp('s') copies once and clears HUD; later PointerUp is a no-op.
        let fx_up = core.dispatch(Event::HeldKeyUp('s'), &s);
        assert!(fx_up.iter().any(|e| matches!(e, Effect::Copy(hex) if hex == "#123456")));
        assert!(fx_up.iter().any(|e| matches!(e, Effect::Notice(_))));
        assert!(core.hud_view().is_none());
        let fx_ptr_up = core.dispatch(Event::PointerUp(held_ptr([150., 125.], 's', false)), &s);
        assert!(!fx_ptr_up.iter().any(|e| matches!(e, Effect::Copy(_))), "no duplicate copy on pointer up");

        // 2. Held D coordinates: respects flip_x and 90° rotation, clears on stationary HeldKeyUp('d').
        core.dispatch(Event::PointerDown(held_ptr([150., 125.], 'd', false)), &s);
        assert!(core.hud_view().is_some_and(|h| h.text.ends_with("Pixel 100, 50")));
        core.dispatch(Event::HeldKeyUp('d'), &s);
        assert!(core.hud_view().is_none());

        // Flipped horizontally: u = 1 - 0.25 = 0.75 -> x = 300.
        let mut flipped = core.board().unwrap().get("img").unwrap().clone();
        flipped.flip_x = true;
        core.commit_board(Command::Put { items: vec![flipped] });
        core.dispatch(Event::PointerDown(held_ptr([150., 125.], 'd', false)), &s);
        assert!(core.hud_view().is_some_and(|h| h.text.ends_with("Pixel 300, 50")));
        core.dispatch(Event::HeldKeyUp('d'), &s);

        // Rotated 90° CW around centre (200, 150): local top-left (0, 0) lands at world (250, 50).
        let mut rotated = core.board().unwrap().get("img").unwrap().clone();
        rotated.flip_x = false;
        rotated.rotation = 90.;
        core.commit_board(Command::Put { items: vec![rotated] });
        core.dispatch(Event::PointerDown(held_ptr([250., 50.], 'd', false)), &s);
        assert!(core.hud_view().is_some_and(|h| h.text.ends_with("Pixel 0, 0")));
        core.dispatch(Event::HeldKeyUp('d'), &s);
        assert!(core.hud_view().is_none());

        // Reset rotation to test C and ⇧V stationary HeldKeyUp commits + 1-step undo.
        let mut plain = core.board().unwrap().get("img").unwrap().clone();
        plain.rotation = 0.;
        core.commit_board(Command::Put { items: vec![plain] });

        // 3. Held C: shows crop_outline() outside crop_mode, commits on stationary HeldKeyUp('c').
        core.dispatch(Event::PointerDown(held_ptr([120., 110.], 'c', false)), &s);
        core.dispatch(Event::PointerMove(held_ptr([220., 160.], 'c', false)), &s);
        assert!(core.crop_outline().is_some(), "crop_outline visible during held-C drag");
        core.dispatch(Event::HeldKeyUp('c'), &s);
        assert!(core.crop_outline().is_none());
        let crop_after_c = core.board().unwrap().get("img").unwrap().crop.expect("crop committed");
        assert!((crop_after_c[0] - 0.1).abs() < 1e-6 && (crop_after_c[2] - 0.5).abs() < 1e-6);

        // 4. Held ⇧V on cropped image: commits on stationary HeldKeyUp('v') and undoes in one step.
        let before_zoom = core.board().unwrap().get("img").unwrap().crop.unwrap();
        let center = [
            core.board().unwrap().get("img").unwrap().x + core.board().unwrap().get("img").unwrap().width / 2.,
            core.board().unwrap().get("img").unwrap().y + core.board().unwrap().get("img").unwrap().height / 2.,
        ];
        core.dispatch(Event::PointerDown(held_ptr(center, 'v', true)), &s);
        core.dispatch(Event::PointerMove(held_ptr([center[0], center[1] - 60.], 'v', true)), &s);
        core.dispatch(Event::HeldKeyUp('v'), &s);
        let after_zoom = core.board().unwrap().get("img").unwrap().crop.unwrap();
        assert!(after_zoom[2] < before_zoom[2], "⇧V zoomed inside crop");
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().get("img").unwrap().crop, Some(before_zoom));

        // 5. Releasing a held letter before any move still ends the gesture with a View (cursor reset).
        core.dispatch(Event::PointerDown(held_ptr(center, 'c', false)), &s);
        assert!(core.gesture_active());
        let fx_release = core.dispatch(Event::HeldKeyUp('c'), &s);
        assert!(!core.gesture_active());
        assert!(fx_release.contains(&Effect::View), "stationary key-up must refresh the view: {fx_release:?}");
    }

    #[test]
    fn parity1_shift_space_forces_neighbour_snap_and_active_drag_swallows_non_escape_keys() {
        let mut core = Core::new(Box::new(crate::library::tests::Memory::default()), 1);
        let mut a = tool::place(Tool::Rectangle, [0., 0.], 1., 0).unwrap();
        a.id = "a".into();
        a.x = 100.;
        a.y = 100.;
        a.width = 100.;
        a.height = 100.;
        let mut b = a.clone();
        b.id = "b".into();
        b.x = 300.;
        b.y = 150.;
        let board = doc::Board::from_items("Board", vec![a, b], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        core.dispatch(Event::Set("smartGuides".into(), settings::Value::Bool(false)), &Default::default());
        core.dispatch(Event::Set("navPreset".into(), settings::Value::Text("miref".into())), &Default::default());

        let s = core.ui_state(false, false);
        let down = gesture::Pointer {
            at: [150., 150.], button: gesture::Button::Left, shift: true, alt: false, cmd: false, ctrl: false,
            clicks: 1, space: true, held: None, pressure: None,
        };
        core.dispatch(Event::PointerDown(down), &s);
        assert!(core.gesture_active(), "⇧+Space starts Move even under space_pan preset");

        // Non-Escape keys (Space, Shift+V repeat) are swallowed while a gesture is active.
        assert!(core.dispatch(Event::Key(keys::parse("space").unwrap()), &s).is_empty());
        assert!(core.dispatch(Event::Key(keys::parse("shift+v").unwrap()), &s).is_empty());
        assert!(core.gesture_active(), "swallowed keys do not cancel the drag");

        // Move diagonally near b's left (300 -> a.right 200 -> dx = 100) and top (150 -> dy = 50), off by 3 px.
        let mut drag = down;
        drag.at = [247., 197.]; // dx = 97 -> a.x = 197 (right = 297, 3 px from b.left=300), a.y = 147 (3 px from b.top=150)
        core.dispatch(Event::PointerMove(drag), &s);
        assert!(!core.align_guides.is_empty(), "⇧+Space forces smart guides even when smartGuides=false");
        core.dispatch(Event::PointerUp(drag), &s);
        let moved = core.board().unwrap().get("a").unwrap();
        assert!((moved.x - 200.).abs() < 1e-6 && (moved.y - 150.).abs() < 1e-6, "snapped diagonally to neighbour: ({}, {})", moved.x, moved.y);

        // Escape cancels an active drag and restores original position.
        core.dispatch(Event::PointerDown(down), &s);
        core.dispatch(Event::PointerMove(drag), &s);
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &s);
        assert!(!core.gesture_active());
    }
}

#[cfg(test)]
mod v2_glue_tests {
    use super::*;
    use crate::gesture::Button;

    fn press(at: [f64; 2], button: Button, clicks: u32) -> Pointer {
        Pointer { at, button, shift: false, alt: false, cmd: false, ctrl: false, clicks, space: false, held: None, pressure: None }
    }

    fn open(items: Vec<ref_editor::Node>) -> Core {
        let mut core = Core::new(Box::new(library::tests::Memory::default()), 1);
        core.dispatch(Event::Open(doc::Board::from_items("Glue", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        core.camera = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        core
    }

    fn set(core: &mut Core, key: &str, value: settings::Value) {
        core.dispatch(Event::Set(key.into(), value), &Default::default());
    }

    #[test]
    fn manage_images_action_opens_the_dialog() {
        let mut core = open(Vec::new());
        core.dispatch(Event::Run(Action::ManageImages), &Default::default());
        assert_eq!(core.dialog, Some(ui::Panel::ManageImages));
    }

    #[test]
    fn viewport_resize_scales_the_scene_only_with_the_setting() {
        let mut core = open(Vec::new());
        core.dispatch(Event::Viewport([0., 0., 1600., 1200.]), &Default::default());
        assert!((core.camera.zoom - 1.).abs() < 1e-9, "off by default");
        set(&mut core, "scaleSceneOnResize", settings::Value::Bool(true));
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &Default::default());
        assert!((core.camera.zoom - 0.5).abs() < 1e-9);
    }

    #[test]
    fn import_settings_file_is_routed_to_the_settings_importer() {
        let mut core = open(Vec::new());
        let bytes = br#"{"undoHistorySize": 500}"#.to_vec();
        core.dispatch(Event::File { purpose: "import-settings".into(), name: "s.json".into(), bytes }, &Default::default());
        assert_eq!(core.settings.get("undoHistorySize"), Some(&settings::Value::Int(500)));
    }

    #[test]
    fn undo_history_size_limits_the_open_board() {
        let mut core = open(vec![library::item("a", Kind::Note, 0., 0.)]);
        set(&mut core, "undoHistorySize", settings::Value::Int(10));
        for i in 0..14 {
            let mut item = core.board().unwrap().get("a").unwrap().clone();
            item.x = f64::from(i + 1);
            core.commit_board(Command::Put { items: vec![item] });
        }
        let mut undone = 0;
        while core.board().unwrap().can_undo() && undone < 50 {
            let st = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::Undo), &st);
            undone += 1;
        }
        assert_eq!(undone, 10);
    }

    #[test]
    fn group_lock_record_locks_the_selected_group() {
        let mut core = open(vec![library::item("a", Kind::Note, 0., 0.), library::item("b", Kind::Note, 300., 0.)]);
        core.selection = vec!["a".into(), "b".into()];
        let st = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Group), &st);
        let locked = core.ui_state(false, false).group_locked;
        assert_eq!(locked, Some(false), "groups default unlocked (PureRef)");
        core.dispatch(Event::Run(Action::ToggleGroupLock), &core.ui_state(false, false));
        assert_eq!(core.ui_state(false, false).group_locked, Some(true));
        core.dispatch(Event::Run(Action::ToggleGroupLock), &core.ui_state(false, false));
        assert_eq!(core.ui_state(false, false).group_locked, Some(false));
    }

    #[test]
    fn locked_item_moves_when_selected_through_the_hierarchy() {
        let mut locked = library::item("a", Kind::Note, 0., 0.);
        locked.locked = true;
        let other = library::item("c", Kind::Note, 300., 0.);
        let mut core = open(vec![locked, other]);
        core.selection = vec!["a".into()];
        let before = core.board().unwrap().get("a").unwrap().x;
        core.transform_selected(|item| { let mut n = item.clone(); n.x += 10.; n });
        assert_eq!(core.board().unwrap().get("a").unwrap().x, before, "locked stays put");
        panels::layers::mark_hierarchy_selected(&mut core);
        core.transform_selected(|item| { let mut n = item.clone(); n.x += 10.; n });
        assert_eq!(core.board().unwrap().get("a").unwrap().x, before + 10.);
        // A later canvas selection clears the hierarchy drafts so re-selecting `"a"` on canvas stays locked.
        let moved = core.board().unwrap().get("a").unwrap().x;
        core.apply_outcomes(vec![Outcome::Select(vec!["c".into()])], [false, false], false, false, false, None);
        core.apply_outcomes(vec![Outcome::Select(vec!["a".into()])], [false, false], false, false, false, None);
        assert!(!panels::layers::is_hierarchy_selected(&core, "a"), "re-selecting on canvas must not re-match stale draft");
        core.transform_selected(|item| { let mut n = item.clone(); n.x += 10.; n });
        assert_eq!(core.board().unwrap().get("a").unwrap().x, moved, "canvas re-select keeps locked item immutable");
        // ClearSelection also drops the hierarchy draft even before another canvas click.
        panels::layers::mark_hierarchy_selected(&mut core);
        let st = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ClearSelection), &st);
        core.selection = vec!["a".into()];
        assert!(!panels::layers::is_hierarchy_selected(&core, "a"), "ClearSelection removed the draft key");
    }

    #[test]
    fn double_click_on_empty_canvas_opens_a_file_only_when_enabled() {
        let mut core = open(Vec::new());
        let has_pick = |fx: &[Effect]| fx.iter().any(|e| matches!(e, Effect::PickFile { .. }));
        let off = core.dispatch(Event::PointerDown(press([300., 300.], Button::Left, 2)), &Default::default());
        assert!(!has_pick(&off), "doubleClickEmptyToOpen is off by default");
        set(&mut core, "doubleClickEmptyToOpen", settings::Value::Bool(true));
        let on = core.dispatch(Event::PointerDown(press([300., 300.], Button::Left, 2)), &Default::default());
        assert!(has_pick(&on));
    }

    #[test]
    fn gizmo_settings_scale_handle_hit_radius() {
        let mut core = open(Vec::new());
        let base = core.handle_metrics().hit_radius;
        set(&mut core, "gizmoHandleSize", settings::Value::Int(20));
        assert!((core.handle_metrics().hit_radius - base * 2.).abs() < 1e-9);
        set(&mut core, "gizmoEnabled", settings::Value::Bool(false));
        assert_eq!(core.handle_metrics().hit_radius, 0.);
    }

    #[test]
    fn bring_selected_to_front_makes_the_selected_image_win_the_hit() {
        let mut under = library::item("under", Kind::Image, 0., 0.);
        let mut over = library::item("over", Kind::Image, 0., 0.);
        (under.width, under.height, over.width, over.height) = (200., 200., 200., 200.);
        under.z = 2.;
        over.z = 1.;
        let mut core = open(vec![under, over]);
        set(&mut core, "bringSelectedToFront", settings::Value::Bool(true));
        core.selection = vec!["over".into()];
        core.dispatch(Event::PointerDown(press([100., 100.], Button::Left, 1)), &Default::default());
        core.dispatch(Event::PointerUp(press([100., 100.], Button::Left, 1)), &Default::default());
        assert_eq!(core.selection(), ["over"], "the selected image stays on top");
    }

    #[test]
    fn rebound_mouse_button_pans_and_click_to_record_binds_it() {
        let mut core = open(Vec::new());
        core.shortcuts.mouse_recording = Some(nav::MouseAction::Pan);
        core.dispatch(Event::PointerDown(press([10., 10.], Button::Aux, 1)), &Default::default());
        assert!(core.shortcuts.mouse_recording.is_none());
        let bindings = panels::shortcuts::mouse_bindings(&core);
        assert_eq!(bindings.effective(nav::MouseAction::Pan), ["mouse4"]);
        core.dispatch(Event::PointerDown(press([10., 10.], Button::Aux, 1)), &Default::default());
        let fx = core.dispatch(Event::PointerMove(press([60., 40.], Button::Aux, 1)), &Default::default());
        assert!(core.gesture_active() || !fx.is_empty());
        assert_eq!(bindings.override_act(Button::Aux, 0, Platform::Mac), Some(nav::Act::Pan));
    }

    #[test]
    fn continuous_select_binding_selects_the_hovered_item() {
        let mut note = library::item("a", Kind::Note, 0., 0.);
        (note.width, note.height) = (200., 100.);
        let mut core = open(vec![note]);
        let bindings = r#"{"continuous-select":["shift+none"]}"#;
        set(&mut core, "mouseBindings", settings::Value::Text(bindings.into()));
        let mut hover = press([50., 50.], Button::Left, 1);
        hover.shift = true;
        core.dispatch(Event::PointerMove(hover), &Default::default());
        assert_eq!(core.selection(), ["a"]);
    }

    #[test]
    fn entered_group_yields_escape_and_ends_with_its_group_or_board() {
        let mut a = library::item("a", Kind::Note, 0., 0.);
        a.group = Some("g".into());
        let mut core = open(vec![a]);
        let locked = |locked| BTreeMap::from([("g".to_string(), ref_editor::Group { locked, ..Default::default() })]);
        core.commit_board(Command::PutGroups { groups: locked(true) });
        let esc = |core: &mut Core| {
            let st = core.ui_state(false, false);
            core.dispatch(Event::Key(keys::parse("escape").unwrap()), &st);
        };
        core.gesture.entered_group = Some("g".into());
        core.dialog = Some(ui::Panel::Settings);
        esc(&mut core);
        assert_eq!(core.gesture.entered_group(), Some("g"), "the dialog takes Escape");
        core.dialog = None;
        esc(&mut core);
        assert_eq!(core.gesture.entered_group(), None);
        // Unlocking the group (or its GC) ends it at the next pointer event.
        core.gesture.entered_group = Some("g".into());
        core.commit_board(Command::PutGroups { groups: locked(false) });
        core.dispatch(Event::PointerMove(press([500., 500.], Button::Left, 1)), &Default::default());
        assert_eq!(core.gesture.entered_group(), None);
        // Opening a board ends it.
        core.gesture.entered_group = Some("g".into());
        core.dispatch(Event::Open(doc::Board::from_items("Other", Vec::new(), 1).unwrap()), &Default::default());
        assert_eq!(core.gesture.entered_group(), None);
    }

    #[test]
    fn draw_session_parents_to_the_selected_item_and_groups_its_strokes() {
        let mut host = library::item("host", Kind::Rectangle, 0., 0.);
        (host.width, host.height) = (100., 100.);
        let mut core = open(vec![host]);
        core.selection = vec!["host".into()];
        let st = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("shift+mod+d").unwrap()), &st);
        assert!(core.draw_session);
        for y in [300., 400.] {
            core.dispatch(Event::PointerDown(press([300., y], Button::Left, 1)), &st);
            core.dispatch(Event::PointerMove(press([340., y + 20.], Button::Left, 1)), &st);
            core.dispatch(Event::PointerMove(press([380., y + 10.], Button::Left, 1)), &st);
            core.dispatch(Event::PointerUp(press([380., y + 10.], Button::Left, 1)), &st);
        }
        let board = core.board().unwrap();
        let strokes: Vec<_> = board.items().into_iter().filter(|n| n.kind == Kind::Path).collect();
        assert_eq!(strokes.len(), 2);
        assert!(strokes.iter().all(|n| n.parent_id.as_deref() == Some("host")), "parented to the selected item");
        assert!(strokes[0].group.is_some() && strokes[0].group == strokes[1].group, "one group per session");
        let gid = strokes[0].group.clone().unwrap();
        assert!(!board.groups()[&gid].locked, "groupsLockedByDefault defaults false");
        // One undo removes stroke 2 with the group; stroke 1 is ungrouped again, no group left behind.
        core.run_action(Action::Undo);
        let board = core.board().unwrap();
        let strokes: Vec<_> = board.items().into_iter().filter(|n| n.kind == Kind::Path).collect();
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].group, None);
        assert!(!board.groups().contains_key(&gid));
        // Undo the first stroke and the host, then draw again: no stale group or parent ids.
        core.run_action(Action::Undo);
        core.commit_board(Command::Delete { ids: vec!["host".into()] });
        for y in [500., 600.] {
            core.dispatch(Event::PointerDown(press([300., y], Button::Left, 1)), &st);
            core.dispatch(Event::PointerMove(press([340., y + 20.], Button::Left, 1)), &st);
            core.dispatch(Event::PointerMove(press([380., y + 10.], Button::Left, 1)), &st);
            core.dispatch(Event::PointerUp(press([380., y + 10.], Button::Left, 1)), &st);
        }
        let board = core.board().unwrap();
        let strokes: Vec<_> = board.items().into_iter().filter(|n| n.kind == Kind::Path).collect();
        assert_eq!(strokes.len(), 2);
        assert!(strokes.iter().all(|n| n.parent_id.is_none()), "deleted parent is dropped");
        let new_gid = strokes[0].group.clone().expect("a fresh group");
        assert!(board.groups().contains_key(&new_gid) && strokes[1].group.as_deref() == Some(new_gid.as_str()));
    }

    #[test]
    fn double_clicking_a_stroke_re_enters_draw_mode() {
        let mut core = open(Vec::new());
        let st = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse("shift+mod+d").unwrap()), &st);
        core.dispatch(Event::PointerDown(press([100., 100.], Button::Left, 1)), &st);
        core.dispatch(Event::PointerMove(press([160., 130.], Button::Left, 1)), &st);
        core.dispatch(Event::PointerMove(press([220., 100.], Button::Left, 1)), &st);
        core.dispatch(Event::PointerUp(press([220., 100.], Button::Left, 1)), &st);
        core.run_action(Action::Tool(Tool::Select));
        assert_eq!(core.tool(), Tool::Select);
        core.dispatch(Event::PointerDown(press([100., 100.], Button::Left, 2)), &st);
        assert_eq!(core.tool(), Tool::Draw);
        assert!(core.draw_session);
        // The release of the double-click adds nothing; the next stroke joins the re-entered drawing as
        // one group, and a single undo takes that stroke (and the group) away again.
        core.dispatch(Event::PointerUp(press([100., 100.], Button::Left, 2)), &st);
        let count = |core: &Core| core.board().unwrap().items().into_iter().filter(|n| n.kind == Kind::Path).count();
        assert_eq!(count(&core), 1);
        core.dispatch(Event::PointerDown(press([100., 300.], Button::Left, 1)), &st);
        core.dispatch(Event::PointerMove(press([160., 330.], Button::Left, 1)), &st);
        core.dispatch(Event::PointerMove(press([220., 300.], Button::Left, 1)), &st);
        core.dispatch(Event::PointerUp(press([220., 300.], Button::Left, 1)), &st);
        let board = core.board().unwrap();
        let strokes: Vec<_> = board.items().into_iter().filter(|n| n.kind == Kind::Path).collect();
        assert_eq!(strokes.len(), 2);
        assert!(strokes[0].group.is_some() && strokes[0].group == strokes[1].group, "appended to the same drawing");
        core.run_action(Action::Undo);
        let board = core.board().unwrap();
        let strokes: Vec<_> = board.items().into_iter().filter(|n| n.kind == Kind::Path).collect();
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].group, None);
    }

    #[test]
    fn trackpad_gestures_setting_overrides_wheel_detection() {
        let cam_after = |mode: &str, precise: bool| {
            let mut core = open(Vec::new());
            let st = core.ui_state(false, false);
            core.dispatch(Event::Set("trackpadGestures".into(), settings::Value::Text(mode.into())), &st);
            let wheel = gesture::Wheel { at: [400., 300.], dx: 0., dy: -30., ctrl: false, shift: false, alt: false, lines: false, precise };
            core.dispatch(Event::Wheel(wheel), &st);
            core.camera
        };
        // auto keeps the event's own detection; trackpad pans; mouse zooms.
        assert_ne!(cam_after("auto", true).y, 0.);
        assert_eq!(cam_after("auto", true).zoom, 1.);
        assert!(cam_after("auto", false).zoom > 1.);
        assert_eq!(cam_after("trackpad", false).zoom, 1.);
        assert_ne!(cam_after("trackpad", false).y, 0.);
        assert!(cam_after("mouse", true).zoom > 1.);
    }

    #[test]
    fn color_probe_emits_sample_screen_pixel_when_pointer_leaves_viewport() {
        let mut core = open(Vec::new());
        core.set_capabilities(Capabilities::all());
        let st = core.ui_state(false, false);
        core.dispatch(Event::Viewport([0., 0., 800., 600.]), &st);

        let mut down = press([100., 100.], Button::Left, 1);
        down.held = Some('s');
        let inside = core.dispatch(Event::PointerDown(down), &st);
        assert!(
            !inside.iter().any(|e| matches!(e, Effect::SampleScreenPixel(_))),
            "inside viewport must sample board, not OS screen: {inside:?}"
        );

        let mut outside_pt = press([-25., 140.], Button::Left, 1);
        outside_pt.held = Some('s');
        let outside = core.dispatch(Event::PointerMove(outside_pt), &st);
        assert!(
            outside.contains(&Effect::SampleScreenPixel([-25., 140.])),
            "leaving viewport during ColorProbe must emit SampleScreenPixel: {outside:?}"
        );

        let hud_fx = core.dispatch(Event::ScreenPixel([12, 34, 56, 128]), &st);
        assert_eq!(hud_fx, vec![Effect::View]);
        assert_eq!(core.color_probe.map(|(rgb, _)| rgb), Some([12, 34, 56]));

        let up_fx = core.dispatch(Event::PointerUp(outside_pt), &st);
        assert!(up_fx.contains(&Effect::Copy("#0c2238".into())), "{up_fx:?}");

        // Web / non-windows capability must never emit SampleScreenPixel.
        let mut web_caps = Capabilities::all();
        web_caps.windows = false;
        core.set_capabilities(web_caps);
        core.dispatch(Event::PointerDown(down), &st);
        let web_outside = core.dispatch(Event::PointerMove(outside_pt), &st);
        assert!(
            !web_outside.iter().any(|e| matches!(e, Effect::SampleScreenPixel(_))),
            "caps.windows=false must not emit SampleScreenPixel: {web_outside:?}"
        );
    }

    #[test]
    fn color_probe_outside_offset_viewport_uses_latest_screen_sample() {
        let mut core = open(Vec::new());
        core.set_capabilities(Capabilities::all());
        let st = core.ui_state(false, false);
        // Canvas below a tab strip, inset from the window edges (window-local coordinates).
        core.dispatch(Event::Viewport([40., 60., 1200., 700.]), &st);
        let mut down = press([300., 300.], Button::Left, 1);
        down.held = Some('s');
        core.dispatch(Event::PointerDown(down), &st);
        assert!(core.color_probe_active());
        let at = |p: [f64; 2]| {
            let mut m = press(p, Button::Left, 1);
            m.held = Some('s');
            m
        };
        // Over the tab strip / right edge / bottom edge / past the window: all outside.
        for p in [[300., 20.], [1240., 300.], [300., 760.], [1700., 300.]] {
            let fx = core.dispatch(Event::PointerMove(at(p)), &st);
            assert!(fx.contains(&Effect::SampleScreenPixel(p)), "{p:?}: {fx:?}");
            // The inside sample is dropped: an unreadable screen must not leave a stale colour.
            assert!(core.color_probe.is_none());
        }
        let inside = core.dispatch(Event::PointerMove(at([40., 60.])), &st);
        assert!(!inside.iter().any(|e| matches!(e, Effect::SampleScreenPixel(_))), "{inside:?}");

        core.dispatch(Event::PointerMove(at([1700., 300.])), &st);
        core.dispatch(Event::ScreenPixel([1, 2, 3, 255]), &st);
        core.dispatch(Event::ScreenPixel([22, 24, 28, 255]), &st);
        let up = core.dispatch(Event::PointerUp(at([1700., 300.])), &st);
        assert!(up.contains(&Effect::Copy("#16181c".into())), "{up:?}");
    }
}
