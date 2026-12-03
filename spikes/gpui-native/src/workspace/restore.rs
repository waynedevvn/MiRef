//! Versioned clean-quit workspace manifest (`<config_root>/workspace.json`).
//!
//! Persists the ordered windows, display-clamped restored window bounds, ordered local `valid_id`
//! board tabs, per-window active tab index and focused window index across clean quits and
//! `QuitForUpdate` restarts.
//!
//! Security and crash-safety invariants:
//! - Written via temp-file + fsync + atomic rename (reusing [`crate::store::atomic_write_strict`]).
//! - Disarmed (`clean_quit: false`) on startup *before* opening windows so any crash during
//!   restoration or runtime skips session restore on the next launch instead of crash-looping.
//! - Reads and writes only valid IDs backed by local board snapshots in the configured library.
//!   Home, pending opens and error tabs carry no restorable board record.
//! - Bypassed completely when `MIREF_CHECK_SIZE`, `MIREF_SCREEN`, or `MIREF_GALLERY` is set.
//!
//! Wave 2 implements the codec, lifecycle and bounds clamping; Wave 4 (`tabs-open-routing`) wires
//! it into `main()` startup and shutdown.
#![allow(dead_code)]

use crate::store::{FileStore, is_redirected};
use crate::workspace::{TabSlot, WindowId, Workspace};
use ref_core::ProcessState;
use ref_core::library::BoardLock;
use ref_core::theme;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Manifest filename inside `<config_root>`.
pub const MANIFEST_FILE: &str = "workspace.json";
/// Current schema version of `workspace.json`.
pub const MANIFEST_VERSION: u32 = 1;
/// Hard cap on `workspace.json` bytes read at startup so a corrupt file cannot OOM launch.
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_BOARD_LOCK_BYTES: u64 = 4096;
const MAX_BOARD_META_BYTES: u64 = 64 * 1024;
const MAX_ACCESS_FILE_BYTES: u64 = 256 * 1024;
const OWNER_PIN_CONTEXT: &[u8] = b"miref-owner-pin-v1\0";
/// Upper bound on restored logical window dimensions (matching platform window state bounds).
pub const MAX_WINDOW_DIM: f32 = 16384.0;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerPin {
    board: String,
    owner_node: String,
    signature: String,
}

fn pin_bytes(board: &str, owner: &str) -> Vec<u8> {
    let mut bytes = OWNER_PIN_CONTEXT.to_vec();
    bytes.extend(board.as_bytes());
    bytes.push(0);
    bytes.extend(owner.as_bytes());
    bytes
}

/// Outcome of rechecking local `access/<id>.json` / `access/<id>.pin.json` / `access/<id>.join`
/// files before restoring or hydrating a local board snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalAccessCheck {
    /// Local unshared board, or this device holds a verified role in `access/<id>.json`.
    Allowed,
    /// Board has an unadmitted guest join link (`access/<id>.join`) with no valid role yet.
    PendingJoin,
    /// Board has an access record or owner pin on disk, but this device is revoked, unadmitted,
    /// missing its pin, or the record failed cryptographic verification.
    Revoked,
}

/// Whether `id` is a safe local board folder identifier (matching `ref_core::library::valid_id`).
///
/// Checks path syntax. Persistence also requires a local board record for the ID.
pub fn valid_board_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether launch/quit manifest persistence is bypassed for test/capture harness runs.
pub fn is_bypassed() -> bool {
    is_bypassed_env(
        std::env::var_os("MIREF_CHECK_SIZE").is_some(),
        std::env::var_os("MIREF_SCREEN").is_some(),
        std::env::var_os("MIREF_GALLERY").is_some(),
    )
}

/// Pure helper for [`is_bypassed`].
pub const fn is_bypassed_env(check_size: bool, screen: bool, gallery: bool) -> bool {
    check_size || screen || gallery
}

/// Full path to `<config_root>/workspace.json`.
pub fn manifest_path(config_root: &Path) -> PathBuf {
    config_root.join(MANIFEST_FILE)
}

/// Logical window geometry in unified global top-left coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

impl SavedBounds {
    /// Whether every coordinate is finite and both dimensions are positive.
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }

    /// Normalize finite positive bounds for serialization, returning `None` if unusable.
    pub fn sanitize(self) -> Option<Self> {
        if !self.is_valid() {
            return None;
        }
        Some(Self {
            x: self.x.round(),
            y: self.y.round(),
            width: self.width.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM).round(),
            height: self.height.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM).round(),
            maximized: self.maximized,
        })
    }
}

/// Logical rectangle of a connected display's visible work area in global top-left coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl DisplayRect {
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }
}

/// Result of clamping a restored window rectangle onto the connected displays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClampedBounds {
    /// Clamped global top-left window bounds guaranteed reachable on `display_index` (when any
    /// connected display exists).
    pub bounds: SavedBounds,
    /// Index into the caller's `displays` slice chosen for this window, or `None` when no valid
    /// displays were provided.
    pub display_index: Option<usize>,
}

/// Persisted state of one desktop window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<SavedBounds>,
    /// Ordered local `valid_id` board identifiers in this window.
    #[serde(default)]
    pub tabs: Vec<String>,
    /// Index into `tabs` of the active tab when the app quit.
    #[serde(default)]
    pub active_tab: usize,
}

/// Versioned clean-quit manifest stored at `<config_root>/workspace.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceManifest {
    pub version: u32,
    pub clean_quit: bool,
    /// Index into `windows` of the focused window when the app quit.
    #[serde(default)]
    pub focused_window: usize,
    #[serde(default)]
    pub windows: Vec<WindowManifest>,
}

impl WorkspaceManifest {
    /// Dirty marker written on startup before opening windows so a crash skips next-launch restore.
    pub fn dirty() -> Self {
        Self {
            version: MANIFEST_VERSION,
            clean_quit: false,
            focused_window: 0,
            windows: Vec::new(),
        }
    }

    /// Snapshot the live/lazy local board tabs from a [`Workspace`] into a clean-quit manifest.
    ///
    /// Checks local board records for live and lazy tabs, deduplicates across windows and
    /// preserves active-tab and focused-window indices.
    pub fn from_workspace<H, F>(workspace: &Workspace<H>, bounds_for: F) -> Self
    where
        F: FnMut(WindowId) -> Option<SavedBounds>,
    {
        Self::from_workspace_filtered(workspace, bounds_for, |_, _| true)
    }

    /// Snapshot restorable tabs from `workspace`, applying `include_tab` so callers can also omit
    /// live tabs currently waiting for access admission or an unfinished import even if a stale
    /// `doc.loro` exists on disk.
    pub fn from_workspace_filtered<H, F, P>(
        workspace: &Workspace<H>,
        mut bounds_for: F,
        mut include_tab: P,
    ) -> Self
    where
        F: FnMut(WindowId) -> Option<SavedBounds>,
        P: FnMut(WindowId, &crate::workspace::Tab<H>) -> bool,
    {
        let focused_id = workspace.focused_window();
        let mut focused_window = 0usize;
        let mut windows = Vec::with_capacity(workspace.window_count());

        for window in workspace.windows() {
            let active_id = window.active();
            let mut tabs = Vec::new();
            let mut active_tab = 0usize;
            for tab in window.tabs() {
                if !include_tab(window.id(), tab) {
                    continue;
                }
                let board_id = match tab.slot() {
                    TabSlot::Live { board, .. } | TabSlot::Lazy { board, .. }
                        if local_board_dir(&board.root, &board.board).is_some() =>
                    {
                        board.board.as_str()
                    }
                    TabSlot::Live { .. } | TabSlot::Lazy { .. } => continue,
                    // Never persist Home, pending opens (which may carry invite links/grants), or
                    // failed tabs.
                    TabSlot::Home | TabSlot::Opening { .. } | TabSlot::Failed { .. } => continue,
                };
                if Some(tab.id()) == active_id {
                    active_tab = tabs.len();
                }
                tabs.push(board_id.to_owned());
            }
            if tabs.is_empty() {
                continue;
            }
            if focused_id == Some(window.id()) {
                focused_window = windows.len();
            }
            windows.push(WindowManifest {
                bounds: bounds_for(window.id()).and_then(SavedBounds::sanitize),
                tabs,
                active_tab,
            });
        }

        Self {
            version: MANIFEST_VERSION,
            clean_quit: true,
            focused_window,
            windows,
        }
        .sanitized()
    }

    /// Filter this manifest in place so only unique `valid_board_id` entries remain, dropping
    /// invalid path components, duplicates and empty windows while preserving
    /// active-tab and focused-window selections.
    pub fn sanitized(self) -> Self {
        self.filter_tabs(|_| true)
    }

    /// Filter tabs through `keep` (in addition to `valid_board_id` and cross-window deduplication),
    /// remapping `active_tab` and `focused_window` across any dropped tabs or emptied windows.
    pub fn filter_tabs<F>(self, mut keep: F) -> Self
    where
        F: FnMut(&str) -> bool,
    {
        let mut seen = HashSet::new();
        let mut windows = Vec::with_capacity(self.windows.len());
        let mut new_focused: Option<usize> = None;

        for (win_idx, win) in self.windows.into_iter().enumerate() {
            let mut tabs = Vec::with_capacity(win.tabs.len());
            let mut new_active: Option<usize> = None;

            for (tab_idx, id) in win.tabs.into_iter().enumerate() {
                if !valid_board_id(&id) || !seen.insert(id.clone()) || !keep(&id) {
                    continue;
                }
                if tab_idx == win.active_tab {
                    new_active = Some(tabs.len());
                }
                tabs.push(id);
            }

            if tabs.is_empty() {
                continue;
            }
            let active_tab = new_active.unwrap_or_else(|| win.active_tab.min(tabs.len() - 1));
            if win_idx == self.focused_window {
                new_focused = Some(windows.len());
            }
            windows.push(WindowManifest {
                bounds: win.bounds.and_then(SavedBounds::sanitize),
                tabs,
                active_tab,
            });
        }

        let focused_window = if windows.is_empty() {
            0
        } else {
            new_focused.unwrap_or_else(|| self.focused_window.min(windows.len() - 1))
        };

        Self {
            version: self.version,
            clean_quit: self.clean_quit,
            focused_window,
            windows,
        }
    }
}

/// Outcome of loading and disarming `<config_root>/workspace.json` on startup.
#[derive(Clone, Debug, PartialEq)]
pub enum StartupLoad {
    /// Previous run exited cleanly and at least one restorable window/tab remains.
    Restore(WorkspaceManifest),
    /// No `workspace.json` exists yet (first run).
    Missing,
    /// Previous run did not exit cleanly (`clean_quit == false`); restore skipped.
    Unclean,
    /// Manifest schema version does not match [`MANIFEST_VERSION`].
    UnsupportedVersion(u32),
    /// Manifest could not be parsed or exceeded size limits.
    Corrupt(String),
    /// Clean-quit manifest had no valid restorable tabs after filtering.
    Empty,
    /// Bypassed because `MIREF_CHECK_SIZE`, `MIREF_SCREEN`, or `MIREF_GALLERY` is set.
    Bypassed,
}

impl StartupLoad {
    /// Extract the restorable manifest if startup should restore windows/tabs.
    pub fn into_manifest(self) -> Option<WorkspaceManifest> {
        match self {
            Self::Restore(manifest) => Some(manifest),
            _ => None,
        }
    }
}

/// Atomically persist a sanitized manifest to `<config_root>/workspace.json` (temp + fsync + rename).
///
/// Every tab ID must identify a local board in the configured library before serialization.
pub fn write_manifest_atomic(config_root: &Path, manifest: &WorkspaceManifest) -> io::Result<()> {
    let library = FileStore::read_configured_library_folder(config_root);
    let library_root = library.as_deref().unwrap_or(config_root);
    let mut clean = manifest.clone().filter_tabs(|id| local_board_dir(library_root, id).is_some());
    clean.version = MANIFEST_VERSION;
    write_checked_manifest(config_root, &clean)
}

fn write_checked_manifest(config_root: &Path, manifest: &WorkspaceManifest) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "manifest exceeds maximum size"));
    }
    crate::store::atomic_write_strict(&manifest_path(config_root), &bytes)
}

/// Mark `<config_root>/workspace.json` dirty (`clean_quit: false`) via atomic temp + fsync + rename.
pub fn mark_dirty(config_root: &Path) -> io::Result<()> {
    write_checked_manifest(config_root, &WorkspaceManifest::dirty())
}

/// Persist the clean-quit workspace manifest (`version: 1`, `clean_quit: true`).
pub fn save_clean_quit(config_root: &Path, mut manifest: WorkspaceManifest) -> io::Result<()> {
    manifest.version = MANIFEST_VERSION;
    manifest.clean_quit = true;
    write_manifest_atomic(config_root, &manifest)
}

/// Persist the clean-quit manifest unless bypassed by `MIREF_CHECK_SIZE`/`MIREF_SCREEN`/`MIREF_GALLERY`.
pub fn save_clean_quit_if_enabled(
    config_root: &Path,
    manifest: WorkspaceManifest,
) -> io::Result<()> {
    if is_bypassed() {
        return Ok(());
    }
    save_clean_quit(config_root, manifest)
}

/// Read `<config_root>/workspace.json` on startup and mark it dirty (`clean_quit: false`) before
/// returning any restorable windows so an unclean exit or crash skips restore on the next launch.
pub fn begin_startup(config_root: &Path) -> io::Result<StartupLoad> {
    let path = manifest_path(config_root);
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
        return Ok(StartupLoad::Corrupt("manifest path is a directory".into()));
    }
    let bytes = match read_bounded_file(&path, MAX_MANIFEST_BYTES) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            mark_dirty(config_root)?;
            return Ok(StartupLoad::Missing);
        }
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            mark_dirty(config_root)?;
            return Ok(StartupLoad::Corrupt(err.to_string()));
        }
        Err(err) => return Err(err),
    };

    let parsed: WorkspaceManifest = match serde_json::from_slice(&bytes) {
        Ok(manifest) => manifest,
        Err(err) => {
            mark_dirty(config_root)?;
            return Ok(StartupLoad::Corrupt(err.to_string()));
        }
    };

    if parsed.version != MANIFEST_VERSION {
        let version = parsed.version;
        mark_dirty(config_root)?;
        return Ok(StartupLoad::UnsupportedVersion(version));
    }

    if !parsed.clean_quit {
        return Ok(StartupLoad::Unclean);
    }

    // Disarm `clean_quit` on disk BEFORE returning so a crash while opening or hydrating tabs
    // never crash-loops on the next launch.
    mark_dirty(config_root)?;

    let library = FileStore::read_configured_library_folder(config_root);
    let library_root = library.as_deref().unwrap_or(config_root);
    let clean = parsed.filter_tabs(|id| local_board_dir(library_root, id).is_some());
    if clean.windows.is_empty() {
        Ok(StartupLoad::Empty)
    } else {
        Ok(StartupLoad::Restore(clean))
    }
}

/// Run [`begin_startup`] unless bypassed by `MIREF_CHECK_SIZE`/`MIREF_SCREEN`/`MIREF_GALLERY`.
pub fn begin_startup_if_enabled(config_root: &Path) -> io::Result<StartupLoad> {
    if is_bypassed() {
        return Ok(StartupLoad::Bypassed);
    }
    begin_startup(config_root)
}

fn read_bounded_file(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid or oversized storage file");
    let entry = fs::symlink_metadata(path)?;
    if !entry.is_file() || is_redirected(&entry) || entry.len() > limit {
        return Err(invalid());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The path can change after symlink_metadata. A replacement FIFO must never block open.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_redirected(&meta) || meta.len() > limit {
        return Err(invalid());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid());
    }
    Ok(bytes)
}

fn local_board_dir(library_root: &Path, board_id: &str) -> Option<PathBuf> {
    if !valid_board_id(board_id) {
        return None;
    }
    let boards = library_root.join("boards");
    let board = boards.join(board_id);
    for dir in [&boards, &board] {
        let meta = fs::symlink_metadata(dir).ok()?;
        if !meta.is_dir() || is_redirected(&meta) {
            return None;
        }
    }
    let snapshot = fs::symlink_metadata(board.join("doc.loro")).ok()?;
    (snapshot.is_file() && !is_redirected(&snapshot)).then_some(board)
}

/// Whether `board_id` has a local snapshot and its lock is absent, stale or held by this process.
///
/// A lock of a process of this device (`node_id`) that is no longer running is stale at once, so a
/// board open when MiRef crashed or was killed restores on the next launch.
pub fn is_board_restorable_on_disk(
    library_root: &Path,
    board_id: &str,
    machine: &str,
    pid: u32,
    node_id: &str,
    now_ms: u64,
) -> bool {
    is_board_restorable_with(library_root, board_id, machine, pid, node_id, now_ms, &crate::device::process_state)
}

fn is_board_restorable_with(
    library_root: &Path,
    board_id: &str,
    machine: &str,
    pid: u32,
    node_id: &str,
    now_ms: u64,
    process_state: &dyn Fn(u32) -> ProcessState,
) -> bool {
    let Some(board_dir) = local_board_dir(library_root, board_id) else {
        return false;
    };
    let raw = match read_bounded_file(&board_dir.join(".lock"), MAX_BOARD_LOCK_BYTES) {
        Ok(raw) => raw,
        Err(err) => return err.kind() == io::ErrorKind::NotFound,
    };
    let Ok(lock) = serde_json::from_slice::<BoardLock>(&raw) else {
        return false;
    };
    // Let Core try the OS claim for local writers that use a sidecar. PID probing may fail
    // even after their process died, and Core will open read-only if the claim is still held.
    lock.uses_local_claim_on(node_id) || !lock.blocks(machine, pid, node_id, now_ms, process_state)
}

/// Drop tabs whose `boards/<id>/doc.loro` snapshot is missing or whose board is held by a fresh
/// foreign `.lock`, remapping active-tab and focused-window indices cleanly.
pub fn filter_restorable_on_disk(
    manifest: WorkspaceManifest,
    library_root: &Path,
    machine: &str,
    pid: u32,
    node_id: &str,
    now_ms: u64,
) -> WorkspaceManifest {
    manifest.filter_tabs(|id| is_board_restorable_on_disk(library_root, id, machine, pid, node_id, now_ms))
}

/// Recheck local `access/<id>.json`, `access/<id>.pin.json` and `access/<id>.join` grants on disk
/// before opening or hydrating a restored board so revoked or unadmitted snapshots never render
/// protected pixels.
pub fn check_local_access(library_root: &Path, board_id: &str, node_id: &str) -> LocalAccessCheck {
    if !valid_board_id(board_id) {
        return LocalAccessCheck::Revoked;
    }
    let access_dir = library_root.join("access");
    match fs::symlink_metadata(&access_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return LocalAccessCheck::Allowed,
        Ok(meta) if meta.is_dir() && !is_redirected(&meta) => {}
        _ => return LocalAccessCheck::Revoked,
    }

    let record_path = access_dir.join(format!("{board_id}.json"));
    let pin_path = access_dir.join(format!("{board_id}.pin.json"));
    let join_path = access_dir.join(format!("{board_id}.join"));

    let record_read = read_bounded_file(&record_path, MAX_ACCESS_FILE_BYTES);
    let pin_exists = match fs::symlink_metadata(&pin_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        _ => true,
    };

    match record_read {
        Ok(bytes) => {
            if node_id.is_empty() {
                return LocalAccessCheck::Revoked;
            }
            let Ok(record) = serde_json::from_slice::<ref_core::access::SignedAccess>(&bytes) else {
                return LocalAccessCheck::Revoked;
            };
            let authentic = if record.body.owner_node == node_id {
                ref_core::access::is_authentic(&record, board_id, node_id)
            } else {
                let Ok(pin_raw) = read_bounded_file(&pin_path, MAX_ACCESS_FILE_BYTES) else {
                    return LocalAccessCheck::Revoked;
                };
                let Ok(pin) = serde_json::from_slice::<OwnerPin>(&pin_raw) else {
                    return LocalAccessCheck::Revoked;
                };
                pin.board == board_id
                    && pin.owner_node == record.body.owner_node
                    && pin.owner_node != node_id
                    && ref_core::access::verify_node_signature(
                        node_id,
                        &pin_bytes(board_id, &pin.owner_node),
                        &pin.signature,
                    )
                    && ref_core::access::is_authentic(&record, board_id, &pin.owner_node)
            };
            if authentic && ref_core::access::role_of(&record, node_id).is_some() {
                LocalAccessCheck::Allowed
            } else {
                LocalAccessCheck::Revoked
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if pin_exists {
                // An owner pin without its signed access record cannot prove current admission.
                return LocalAccessCheck::Revoked;
            }
            match fs::symlink_metadata(&join_path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => LocalAccessCheck::Allowed,
                _ => LocalAccessCheck::PendingJoin,
            }
        }
        Err(_) => LocalAccessCheck::Revoked,
    }
}

/// Drop tabs whose local `access/<id>.*` state is revoked or pending admission so protected pixels
/// never appear during restore or lazy hydration.
pub fn filter_accessible_on_disk(
    manifest: WorkspaceManifest,
    library_root: &Path,
    node_id: &str,
) -> WorkspaceManifest {
    manifest.filter_tabs(|id| check_local_access(library_root, id, node_id) == LocalAccessCheck::Allowed)
}

/// Read the cached board title from `<library_root>/boards/<id>/board.json` for unhydrated lazy
/// tabs without loading `doc.loro`.
pub fn cached_board_title(library_root: &Path, board_id: &str) -> Option<String> {
    let board_dir = local_board_dir(library_root, board_id)?;
    let bytes = read_bounded_file(&board_dir.join("board.json"), MAX_BOARD_META_BYTES).ok()?;
    let meta: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let title = meta.get("title")?.as_str()?.trim();
    (!title.is_empty()).then(|| title.to_owned())
}

/// Load and disarm `<config_root>/workspace.json` (unless bypassed by harness env vars), then
/// filter out missing snapshots, fresh foreign `.lock` boards and revoked/unadmitted boards.
pub fn prepare_startup_restore(
    config_root: &Path,
    library_root: &Path,
    machine: &str,
    pid: u32,
    now_ms: u64,
    node_id: &str,
) -> io::Result<StartupLoad> {
    match begin_startup_if_enabled(config_root)? {
        StartupLoad::Restore(manifest) => {
            let on_disk = filter_restorable_on_disk(manifest, library_root, machine, pid, node_id, now_ms);
            let accessible = filter_accessible_on_disk(on_disk, library_root, node_id);
            if accessible.windows.is_empty() {
                Ok(StartupLoad::Empty)
            } else {
                Ok(StartupLoad::Restore(accessible))
            }
        }
        other => Ok(other),
    }
}

fn rect_intersection_area(ax: f32, ay: f32, aw: f32, ah: f32, b: DisplayRect) -> f32 {
    let x0 = ax.max(b.x);
    let y0 = ay.max(b.y);
    let x1 = (ax + aw).min(b.x + b.width);
    let y1 = (ay + ah).min(b.y + b.height);
    (x1 - x0).max(0.0) * (y1 - y0).max(0.0)
}

fn rect_center_dist_sq(cx: f32, cy: f32, r: DisplayRect) -> f32 {
    let nx = cx.clamp(r.x, r.x + r.width);
    let ny = cy.clamp(r.y, r.y + r.height);
    let dx = cx - nx;
    let dy = cy - ny;
    dx * dx + dy * dy
}

/// Clamp restored global top-left window bounds onto the best-matching connected display's visible
/// work area.
///
/// Chooses the connected display with the largest visible overlap, or the nearest display when the
/// saved frame sits completely off-screen (e.g. a disconnected external monitor). Shrinks oversized
/// windows to fit the target work area and clamps `(x, y)` so the titlebar and window frame stay
/// inside the visible work area. Missing or non-finite input bounds fall back to centered
/// `default_size` on the first valid display.
pub fn clamp_bounds_to_displays(
    bounds: Option<SavedBounds>,
    displays: &[DisplayRect],
    default_size: [f32; 2],
) -> ClampedBounds {
    let default_w = if default_size[0].is_finite() {
        default_size[0].clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM)
    } else {
        theme::WINDOW_MIN_W
    };
    let default_h = if default_size[1].is_finite() {
        default_size[1].clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM)
    } else {
        theme::WINDOW_MIN_H
    };

    let valid_displays: Vec<(usize, DisplayRect)> = displays
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, d)| d.is_valid())
        .collect();

    let Some(&(primary_idx, primary)) = valid_displays.first() else {
        let fallback = match bounds.filter(SavedBounds::is_valid) {
            Some(b) => SavedBounds {
                x: b.x.round(),
                y: b.y.round(),
                width: b.width.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM).round(),
                height: b.height.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM).round(),
                maximized: b.maximized,
            },
            None => SavedBounds {
                x: 0.0,
                y: 0.0,
                width: default_w.round(),
                height: default_h.round(),
                maximized: false,
            },
        };
        return ClampedBounds { bounds: fallback, display_index: None };
    };

    let Some(saved) = bounds.filter(SavedBounds::is_valid) else {
        let w = default_w.min(primary.width);
        let h = default_h.min(primary.height);
        let x = primary.x + ((primary.width - w) * 0.5).max(0.0);
        let y = primary.y + ((primary.height - h) * 0.5).max(0.0);
        return ClampedBounds {
            bounds: SavedBounds {
                x: x.round(),
                y: y.round(),
                width: w.round(),
                height: h.round(),
                maximized: false,
            },
            display_index: Some(primary_idx),
        };
    };

    let raw_w = saved.width.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM);
    let raw_h = saved.height.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM);

    // Pick the connected display with the largest visible intersection; fall back to the nearest
    // display by center distance when completely off-screen.
    let mut target_idx = primary_idx;
    let mut target = primary;
    let mut best_overlap = 0.0f32;
    for &(idx, display) in &valid_displays {
        let overlap = rect_intersection_area(saved.x, saved.y, raw_w, raw_h, display);
        if overlap > best_overlap {
            best_overlap = overlap;
            target_idx = idx;
            target = display;
        }
    }
    if best_overlap <= 0.0 {
        let cx = saved.x + raw_w * 0.5;
        let cy = saved.y + raw_h * 0.5;
        let mut best_dist = f32::INFINITY;
        for &(idx, display) in &valid_displays {
            let d = rect_center_dist_sq(cx, cy, display);
            if d < best_dist {
                best_dist = d;
                target_idx = idx;
                target = display;
            }
        }
    }

    let w = raw_w.min(target.width);
    let h = raw_h.min(target.height);
    let max_x = (target.x + target.width - w).max(target.x);
    let max_y = (target.y + target.height - h).max(target.y);
    let x = saved.x.clamp(target.x, max_x);
    let y = saved.y.clamp(target.y, max_y);

    ClampedBounds {
        bounds: SavedBounds {
            x: x.round(),
            y: y.round(),
            width: w.round(),
            height: h.round(),
            maximized: saved.maximized,
        },
        display_index: Some(target_idx),
    }
}

/// Clamp every window's bounds in `manifest` onto `displays`, returning each window's matched
/// display index.
pub fn clamp_manifest_bounds(
    manifest: &mut WorkspaceManifest,
    displays: &[DisplayRect],
    default_size: [f32; 2],
) -> Vec<Option<usize>> {
    let mut matched = Vec::with_capacity(manifest.windows.len());
    for window in &mut manifest.windows {
        let clamped = clamp_bounds_to_displays(window.bounds, displays, default_size);
        window.bounds = Some(clamped.bounds);
        matched.push(clamped.display_index);
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{BoardKey, OpenKey};
    use ref_core::library::LOCK_STALE_MS;

    fn make_local_board(root: &Path, id: &str) -> PathBuf {
        let board = root.join("boards").join(id);
        fs::create_dir_all(&board).unwrap();
        fs::write(board.join("doc.loro"), b"snapshot").unwrap();
        board
    }

    fn sample_manifest() -> WorkspaceManifest {
        WorkspaceManifest {
            version: MANIFEST_VERSION,
            clean_quit: true,
            focused_window: 1,
            windows: vec![
                WindowManifest {
                    bounds: Some(SavedBounds {
                        x: 100.0,
                        y: 80.0,
                        width: 1200.0,
                        height: 800.0,
                        maximized: false,
                    }),
                    tabs: vec!["board_alpha".into(), "board-beta".into()],
                    active_tab: 1,
                },
                WindowManifest {
                    bounds: Some(SavedBounds {
                        x: 200.0,
                        y: 120.0,
                        width: 1000.0,
                        height: 700.0,
                        maximized: true,
                    }),
                    tabs: vec!["board_gamma".into()],
                    active_tab: 0,
                },
            ],
        }
    }

    #[test]
    fn clean_quit_roundtrip_and_dirty_on_startup_skip_crash_loops() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // First run with no file yet.
        assert_eq!(begin_startup(root).unwrap(), StartupLoad::Missing);
        assert_eq!(begin_startup(root).unwrap(), StartupLoad::Unclean);

        // Clean quit writes version: 1, clean_quit: true atomically with no leftover `.tmp`.
        let saved = sample_manifest();
        for id in saved.windows.iter().flat_map(|window| &window.tabs) {
            make_local_board(root, id);
        }
        save_clean_quit(root, saved.clone()).unwrap();
        let left_tmps: Vec<_> = fs::read_dir(root)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with('.') && n.ends_with(".tmp"))
            .collect();
        assert!(left_tmps.is_empty());

        // Next startup restores the manifest AND immediately disarms `clean_quit: false` on disk.
        let loaded = begin_startup(root).unwrap();
        assert_eq!(loaded, StartupLoad::Restore(saved));
        let on_disk: WorkspaceManifest =
            serde_json::from_slice(&fs::read(manifest_path(root)).unwrap()).unwrap();
        assert_eq!(on_disk.version, MANIFEST_VERSION);
        assert!(!on_disk.clean_quit);
        assert!(on_disk.windows.is_empty());

        // Simulated crash before clean quit: the following launch skips restoration.
        assert_eq!(begin_startup(root).unwrap(), StartupLoad::Unclean);
    }

    #[test]
    fn corrupt_oversized_and_unknown_version_manifests_are_rejected_and_reset_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Corrupt JSON.
        fs::write(manifest_path(root), b"{not valid json").unwrap();
        assert!(matches!(begin_startup(root).unwrap(), StartupLoad::Corrupt(_)));
        assert_eq!(begin_startup(root).unwrap(), StartupLoad::Unclean);

        // Unsupported future schema version.
        let future = serde_json::json!({
            "version": 99,
            "clean_quit": true,
            "focused_window": 0,
            "windows": [{ "tabs": ["board_a"], "active_tab": 0 }]
        });
        fs::write(manifest_path(root), serde_json::to_vec(&future).unwrap()).unwrap();
        assert_eq!(begin_startup(root).unwrap(), StartupLoad::UnsupportedVersion(99));
        assert_eq!(begin_startup(root).unwrap(), StartupLoad::Unclean);

        // Oversized manifest.
        fs::write(manifest_path(root), vec![b' '; (MAX_MANIFEST_BYTES + 16) as usize]).unwrap();
        assert!(matches!(begin_startup(root).unwrap(), StartupLoad::Corrupt(_)));
        assert_eq!(begin_startup(root).unwrap(), StartupLoad::Unclean);
    }

    #[test]
    fn strips_urls_invite_fragments_secrets_file_paths_and_non_local_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let library = root.join("custom-library");
        fs::write(
            root.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({"libraryFolder": library})).unwrap(),
        )
        .unwrap();
        let secret = "a".repeat(40);
        // A legitimate local board can have the same shape as a MiRef link secret.
        let legitimate_hex_id = "b".repeat(40);
        for id in ["valid_board-1", &legitimate_hex_id, "live_board_1", "lazy_board_2"] {
            make_local_board(&library, id);
        }

        // Craft a raw manifest containing URLs, `#t=`/`#l=`/`#s=` invite secrets, file paths,
        // traversal, duplicates and extra secret fields.
        let hostile = serde_json::json!({
            "version": 1,
            "clean_quit": true,
            "invite_secret": "miref://join/abc#t=TOPSECRET_TOKEN",
            "focused_window": 1,
            "windows": [
                {
                    "tabs": [
                        "https://miref.app/b/abc#t=secret123",
                        "miref://board/xyz#l=linksecret",
                        "board_x#s=sharedsecret",
                        "/Users/alice/Desktop/secret.mir",
                        "C:\\Users\\alice\\board.pur",
                        "../boards/escape"
                    ],
                    "active_tab": 0
                },
                {
                    "tabs": [
                        "https://example.com/invite?token=abc",
                        "valid_board-1",
                        "valid_board-1",
                        &secret,
                        &legitimate_hex_id,
                        "a".repeat(129)
                    ],
                    "active_tab": 4
                }
            ]
        });
        fs::write(manifest_path(root), serde_json::to_vec(&hostile).unwrap()).unwrap();

        let restored = begin_startup(root).unwrap().into_manifest().expect("valid window survives");
        assert_eq!(restored.windows.len(), 1);
        assert_eq!(restored.focused_window, 0);
        assert_eq!(restored.windows[0].tabs, ["valid_board-1", &legitimate_hex_id]);
        // The active tab moves from index 4 to 1 after filtering.
        assert_eq!(restored.windows[0].active_tab, 1);

        // Also verify saving a manifest from a Workspace omits Home, Opening (pending invite) and
        // Failed tabs, and never writes any secret/URL string to disk.
        let mut ws: Workspace<()> = Workspace::new();
        let w1 = ws.create_window();
        ws.add_tab(w1, TabSlot::Home).unwrap();
        let _ = ws
            .reserve(
                w1,
                OpenKey::Source("miref://open/id#t=DO_NOT_PERSIST".into()),
                Some("Pending Invite".into()),
            )
            .unwrap();
        let s1 = ws.new_session();
        let live_tab = ws
            .add_tab(
                w1,
                TabSlot::Live {
                    board: BoardKey::new(&library, "live_board_1"),
                    session: s1,
                    handle: (),
                },
            )
            .unwrap();
        ws.add_tab(
            w1,
            TabSlot::Lazy { board: BoardKey::new(&library, "lazy_board_2"), title: Some("Lazy".into()) },
        )
        .unwrap();
        ws.add_tab(
            w1,
            TabSlot::Failed {
                board: None,
                title: None,
                message: "bad link #t=NEVER_WRITE".into(),
            },
        )
        .unwrap();
        ws.set_active(w1, live_tab).unwrap();

        let mut from_ws = WorkspaceManifest::from_workspace(&ws, |_| None);
        from_ws.windows[0].tabs.extend([secret.clone(), legitimate_hex_id.clone()]);
        save_clean_quit(root, from_ws).unwrap();
        let raw_text = fs::read_to_string(manifest_path(root)).unwrap();
        assert!(!raw_text.contains("DO_NOT_PERSIST"));
        assert!(!raw_text.contains("NEVER_WRITE"));
        assert!(!raw_text.contains("#t="));
        assert!(!raw_text.contains("miref://"));
        assert!(!raw_text.contains(&secret));
        assert!(raw_text.contains(&legitimate_hex_id));
        assert!(raw_text.contains("live_board_1"));
        assert!(raw_text.contains("lazy_board_2"));
    }

    #[test]
    fn oversized_clean_quit_preserves_the_previous_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        mark_dirty(root).unwrap();
        let previous = fs::read(manifest_path(root)).unwrap();
        // Exercise the writer after local-record filtering without creating thousands of boards.
        let tabs = (0..8000).map(|i| format!("{i:0128}")).collect();
        let manifest = WorkspaceManifest {
            windows: vec![WindowManifest { bounds: None, tabs, active_tab: 0 }],
            clean_quit: true,
            ..WorkspaceManifest::dirty()
        };
        let err = write_checked_manifest(root, &manifest).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(manifest_path(root)).unwrap(), previous);
    }

    #[test]
    fn skips_boards_with_unreadable_lock_records() {
        let dir = tempfile::tempdir().unwrap();
        let board = make_local_board(dir.path(), "board");
        let lock = board.join(".lock");
        for bytes in [b"invalid json".to_vec(), vec![b' '; MAX_BOARD_LOCK_BYTES as usize + 1]] {
            fs::write(&lock, bytes).unwrap();
            assert!(!is_board_restorable_on_disk(dir.path(), "board", "mine", 42, "", 1000));
        }
    }

    #[cfg(unix)]
    #[test]
    fn skips_boards_with_fifo_locks() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let board = make_local_board(dir.path(), "board");
        let fifo = std::ffi::CString::new(board.join(".lock").as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo is a valid, NUL-terminated filesystem path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(!is_board_restorable_on_disk(dir.path(), "board", "mine", 42, "", 1000));
    }

    #[test]
    fn filters_missing_snapshots_and_fresh_foreign_locks_while_keeping_stale_or_own_locks() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();

        for id in ["ok_board", "foreign_fresh", "foreign_stale", "own_lock"] {
            let bdir = lib.join("boards").join(id);
            fs::create_dir_all(&bdir).unwrap();
            fs::write(bdir.join("doc.loro"), b"snapshot").unwrap();
        }
        // `missing_doc` has no `doc.loro`.
        fs::create_dir_all(lib.join("boards/missing_doc")).unwrap();

        let now = 1_000_000u64;
        fs::write(
            lib.join("boards/foreign_fresh/.lock"),
            serde_json::to_vec(&serde_json::json!({
                "machine": "Other-Mac",
                "pid": 999,
                "timestampMs": now - 10_000
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            lib.join("boards/foreign_stale/.lock"),
            serde_json::to_vec(&serde_json::json!({
                "machine": "Other-Mac",
                "pid": 999,
                "timestampMs": now - LOCK_STALE_MS - 1
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            lib.join("boards/own_lock/.lock"),
            serde_json::to_vec(&serde_json::json!({
                "machine": "My-Mac",
                "pid": 42,
                "timestampMs": now - 5_000
            }))
            .unwrap(),
        )
        .unwrap();

        let manifest = WorkspaceManifest {
            version: MANIFEST_VERSION,
            clean_quit: true,
            focused_window: 0,
            windows: vec![WindowManifest {
                bounds: None,
                tabs: vec![
                    "missing_doc".into(),
                    "foreign_fresh".into(),
                    "ok_board".into(),
                    "foreign_stale".into(),
                    "own_lock".into(),
                ],
                active_tab: 3, // `foreign_stale`
            }],
        };

        let filtered = filter_restorable_on_disk(manifest, lib, "My-Mac", 42, "", now);
        assert_eq!(filtered.windows.len(), 1);
        assert_eq!(
            filtered.windows[0].tabs,
            vec!["ok_board", "foreign_stale", "own_lock"]
        );
        assert_eq!(filtered.windows[0].active_tab, 1);
    }

    #[test]
    fn restores_a_board_whose_fresh_lock_was_left_by_a_dead_process_of_this_device() {
        let dir = tempfile::tempdir().unwrap();
        let board = make_local_board(dir.path(), "board");
        let lock = |node: &str, os_locked| {
            serde_json::to_vec(&serde_json::json!({
                "machine": "My-Mac", "pid": 7, "timestampMs": 990_000, "node": node,
                "processStart": 5, "osLocked": os_locked
            }))
            .unwrap()
        };
        let dead = |_| ProcessState::Gone;
        let alive = |_| ProcessState::Running { started: 5 };
        let restorable = |state: &dyn Fn(u32) -> ProcessState| {
            is_board_restorable_with(dir.path(), "board", "My-Mac", 42, "node-a", 1_000_000, state)
        };
        fs::write(board.join(".lock"), lock("node-a", false)).unwrap();
        assert!(restorable(&dead), "killed MiRef of this device: restore the board");
        assert!(!restorable(&alive), "another live MiRef of this device keeps it");
        fs::write(board.join(".lock"), lock("node-a", true)).unwrap();
        assert!(restorable(&|_| ProcessState::Unknown), "the local sidecar decides ownership");
        fs::write(board.join(".lock"), lock("node-b", true)).unwrap();
        assert!(!restorable(&dead), "another device's fresh lock still blocks");
    }

    #[test]
    fn clamps_off_screen_oversized_and_multi_monitor_window_bounds() {
        let primary = DisplayRect { x: 0.0, y: 25.0, width: 1440.0, height: 875.0 };
        let left = DisplayRect { x: -1920.0, y: 0.0, width: 1920.0, height: 1080.0 };
        let default = [1280.0, 820.0];

        // 1. Disconnected right-hand monitor -> clamped into primary work area.
        let off_right = clamp_bounds_to_displays(
            Some(SavedBounds { x: 3200.0, y: -400.0, width: 1000.0, height: 700.0, maximized: false }),
            &[primary],
            default,
        );
        assert_eq!(off_right.display_index, Some(0));
        assert_eq!(
            off_right.bounds,
            SavedBounds { x: 440.0, y: 25.0, width: 1000.0, height: 700.0, maximized: false }
        );

        // 2. Oversized 4K frame restored onto smaller laptop display -> shrunk to fit work area.
        let oversized = clamp_bounds_to_displays(
            Some(SavedBounds { x: 50.0, y: 50.0, width: 3200.0, height: 2000.0, maximized: true }),
            &[primary],
            default,
        );
        assert_eq!(oversized.display_index, Some(0));
        assert_eq!(
            oversized.bounds,
            SavedBounds { x: 0.0, y: 25.0, width: 1440.0, height: 875.0, maximized: true }
        );

        // 3. Connected negative-origin secondary display keeps its window and clamps within it.
        let on_left = clamp_bounds_to_displays(
            Some(SavedBounds { x: -2100.0, y: 100.0, width: 1200.0, height: 800.0, maximized: false }),
            &[primary, left],
            default,
        );
        assert_eq!(on_left.display_index, Some(1));
        assert_eq!(
            on_left.bounds,
            SavedBounds { x: -1920.0, y: 100.0, width: 1200.0, height: 800.0, maximized: false }
        );

        // 4. Non-finite / missing bounds fall back to centered default size on primary.
        let nan_bounds = clamp_bounds_to_displays(
            Some(SavedBounds { x: f32::NAN, y: 0.0, width: 1000.0, height: 700.0, maximized: true }),
            &[primary],
            default,
        );
        assert_eq!(nan_bounds.display_index, Some(0));
        assert_eq!(
            nan_bounds.bounds,
            SavedBounds { x: 80.0, y: 53.0, width: 1280.0, height: 820.0, maximized: false }
        );

        // 5. Undersized tampered dimensions clamp up to minimum window size.
        let tiny = clamp_bounds_to_displays(
            Some(SavedBounds { x: 100.0, y: 100.0, width: 100.0, height: 80.0, maximized: false }),
            &[primary],
            default,
        );
        assert_eq!(tiny.bounds.width, theme::WINDOW_MIN_W);
        assert_eq!(tiny.bounds.height, theme::WINDOW_MIN_H);
    }

    #[test]
    fn bypass_env_predicate_matches_all_harness_modes() {
        assert!(!is_bypassed_env(false, false, false));
        assert!(is_bypassed_env(true, false, false));
        assert!(is_bypassed_env(false, true, false));
        assert!(is_bypassed_env(false, false, true));
    }

    fn sign_access(
        key_path: &Path,
        body: ref_core::access::AccessBody,
    ) -> ref_core::access::SignedAccess {
        let mut bytes = b"miref-board-access-v1\0".to_vec();
        bytes.extend(serde_json::to_vec(&body).unwrap());
        let signature = ref_sync::sign_with_key_file(key_path, &bytes).unwrap();
        ref_core::access::SignedAccess { body, signature }
    }

    #[test]
    fn rechecks_local_access_grants_pins_revocations_and_pending_joins() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();
        let owner_key = lib.join("owner.key");
        let guest_key = lib.join("guest.key");
        let owner_node = ref_sync::node_id_from_key_file(&owner_key).unwrap();
        let guest_node = ref_sync::node_id_from_key_file(&guest_key).unwrap();
        fs::create_dir_all(lib.join("access")).unwrap();

        // 1. Pure local board (no access files) is allowed.
        assert_eq!(check_local_access(lib, "local_only", &guest_node), LocalAccessCheck::Allowed);

        // 2. Pending guest join (`access/<id>.join` without record) is gated as PendingJoin.
        fs::write(lib.join("access/pending_board.join"), b"miref://board/pending_board").unwrap();
        assert_eq!(
            check_local_access(lib, "pending_board", &guest_node),
            LocalAccessCheck::PendingJoin
        );

        // 3. Valid owner record is allowed for owner, revoked for unadmitted guest.
        let owner_body = ref_core::access::AccessBody {
            board: "shared_ok".into(),
            owner_node: owner_node.clone(),
            rev: 1,
            members: vec![ref_core::access::Member {
                email: "owner@example.com".into(),
                name: "Owner".into(),
                role: ref_core::access::Role::Owner,
                nodes: vec![owner_node.clone()],
                picture: String::new(),
                expires_ms: None,
                sub: String::new(),
            }],
            guests: vec![ref_core::access::Guest {
                node: guest_node.clone(),
                name: "Guest".into(),
                role: ref_core::access::Role::Editor,
                link: "l1".into(),
                expires_ms: None,
            }],
            ..Default::default()
        };
        let signed = sign_access(&owner_key, owner_body);
        fs::write(lib.join("access/shared_ok.json"), serde_json::to_vec(&signed).unwrap()).unwrap();
        assert_eq!(check_local_access(lib, "shared_ok", &owner_node), LocalAccessCheck::Allowed);
        // Guest without pin fails closed.
        assert_eq!(check_local_access(lib, "shared_ok", &guest_node), LocalAccessCheck::Revoked);

        // Guest WITH valid owner pin succeeds.
        let pin_sig =
            ref_sync::sign_with_key_file(&guest_key, &pin_bytes("shared_ok", &owner_node)).unwrap();
        fs::write(
            lib.join("access/shared_ok.pin.json"),
            serde_json::to_vec(&serde_json::json!({
                "board": "shared_ok",
                "ownerNode": owner_node,
                "signature": pin_sig,
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(check_local_access(lib, "shared_ok", &guest_node), LocalAccessCheck::Allowed);

        // 4. Revoked guest (removed from guests list in rev 2) is rejected even with valid pin.
        let revoked_body = ref_core::access::AccessBody {
            board: "revoked_board".into(),
            owner_node: owner_node.clone(),
            rev: 2,
            members: vec![ref_core::access::Member {
                email: "owner@example.com".into(),
                name: "Owner".into(),
                role: ref_core::access::Role::Owner,
                nodes: vec![owner_node.clone()],
                picture: String::new(),
                expires_ms: None,
                sub: String::new(),
            }],
            ..Default::default()
        };
        let revoked_signed = sign_access(&owner_key, revoked_body);
        let revoked_pin =
            ref_sync::sign_with_key_file(&guest_key, &pin_bytes("revoked_board", &owner_node))
                .unwrap();
        fs::write(
            lib.join("access/revoked_board.json"),
            serde_json::to_vec(&revoked_signed).unwrap(),
        )
        .unwrap();
        fs::write(
            lib.join("access/revoked_board.pin.json"),
            serde_json::to_vec(&serde_json::json!({
                "board": "revoked_board",
                "ownerNode": owner_node,
                "signature": revoked_pin,
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(check_local_access(lib, "revoked_board", &guest_node), LocalAccessCheck::Revoked);

        // 5. Cached title helper reads `board.json` cleanly without touching `doc.loro` contents.
        let bdir = make_local_board(lib, "local_only");
        fs::write(bdir.join("board.json"), br#"{"title":"  Concept Art  "}"#).unwrap();
        assert_eq!(cached_board_title(lib, "local_only").as_deref(), Some("Concept Art"));
    }
}
