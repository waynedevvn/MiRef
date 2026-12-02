//! Desktop open routing: `OpenIntent`s, CLI/URL/Windows warm activations, cross-window
//! deduplication, grant re-entry, Home reuse, staged current-tab replacement and lazy session
//! restoration hydration.
//!
//! Pure planning and validation helpers live in the top half of this module so every reservation,
//! race rollback, batch-order, grant re-entry and lazy-hydration invariant can be unit-tested
//! without a native window. The bottom half connects them to `DesktopWorkspace`, `WindowHost` and
//! `Studio`.

use crate::device::DesktopDevice;
use crate::workspace::restore::{
    self, LocalAccessCheck, SavedBounds, StartupLoad, WindowManifest, WorkspaceManifest,
    valid_board_id as valid_id,
};
use crate::workspace::{
    BoardKey, OpenKey, OpenOutcome, Reservation, TabError, TabId, TabLocation, TabSlot, WindowId,
    Workspace,
};
use crate::{Source, Studio, file_url_to_path, is_board_file_path, is_link, platform, window_host};
use gpui_kit::{
    App, Bounds, DisplayId, Global, Pixels, Window, WindowBounds, point, prelude::*, px, size,
};
use ref_core::i18n::{tr, trf};
use ref_core::library::MAX_FILE_BYTES;
use ref_core::{Device as _, Event, OpenDisposition, OpenIntent, OpenSource, theme};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, atomic::AtomicBool};
use std::time::Duration;

/// Maximum number of recent `.pur` file origins kept in the content-hash side-table.
const MAX_PUR_ORIGINS: usize = 64;

/// Thread-safe side-table mapping a `.pur` file's blake3 hash to its on-disk path so every open path
/// (drag-and-drop, `import_paths`, `pur_page` "New board", picker, CLI/warm activation) preserves the
/// external `.pur` origin without expanding `ref_core::OpenSource`.
static PUR_ORIGINS: OnceLock<Mutex<VecDeque<([u8; 32], PathBuf)>>> = OnceLock::new();

fn is_pur_path(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pur"))
}

/// Record the on-disk path of a `.pur` file whose bytes were just read. Non-`.pur` paths are ignored.
pub(crate) fn remember_pur_origin(path: &Path, bytes: &[u8]) {
    if !is_pur_path(path) {
        return;
    }
    let hash = *blake3::hash(bytes).as_bytes();
    let table = PUR_ORIGINS.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_PUR_ORIGINS)));
    let mut guard = table.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|(h, _)| *h != hash);
    if guard.len() >= MAX_PUR_ORIGINS {
        guard.pop_front();
    }
    guard.push_back((hash, path.to_path_buf()));
}

/// Look up the on-disk path previously recorded for a `.pur` payload by content hash.
pub(crate) fn lookup_pur_origin(bytes: &[u8]) -> Option<PathBuf> {
    let hash = *blake3::hash(bytes).as_bytes();
    let table = PUR_ORIGINS.get()?;
    let guard = table.lock().unwrap_or_else(|e| e.into_inner());
    guard.iter().rev().find(|(h, _)| *h == hash).map(|(_, p)| p.clone())
}

/// Resolve the external `.pur` origin for `source`: explicit path when `.pur`, else side-table lookup
/// for `OpenSource::BoardFile`, and `None` for every non-`.pur` source (library boards, links, `.mir`).
pub(crate) fn resolve_origin_path(source: &OpenSource, explicit: Option<PathBuf>) -> Option<PathBuf> {
    let OpenSource::BoardFile { bytes, .. } = source else {
        return None;
    };
    explicit
        .filter(|p| is_pur_path(p))
        .or_else(|| lookup_pur_origin(bytes))
}

/// Delay between hydrating background restored tabs on idle ticks.
const IDLE_HYDRATE_INTERVAL: Duration = Duration::from_millis(250);
/// Hard cap on `document.loro` inside a `.mir` zip when peeking its board ID.
const MAX_MIR_DOC_PEEK_BYTES: usize = 64 * 1024 * 1024;
/// Hard cap on `import-hashes.json` read when resolving a `.pur` file's existing board ID.
const MAX_IMPORT_HASHES_BYTES: u64 = 4 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Pure target parsing, file-identity resolution and source validation
// ---------------------------------------------------------------------------

/// One external open target from CLI args, macOS `on_open_urls` or Windows warm activations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExternalTarget {
    BoardId(String),
    Link(String),
    File(PathBuf),
}

/// Parse positional CLI arguments in order into external open targets.
///
/// Honors `--pur <path>`, skips other `--flag` switches, classifies links (`miref://`, `http(s)://`),
/// `.mir`/`.pur` board files and `valid_id` board identifiers in exact input order.
pub(crate) fn parse_cli_targets(args: &[String], has_check: bool) -> Vec<ExternalTarget> {
    if has_check {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "--pur" {
            if let Some(path) = iter.next()
                && !path.trim().is_empty()
            {
                out.push(ExternalTarget::File(PathBuf::from(path)));
            }
            continue;
        }
        if trimmed.starts_with("--") {
            continue;
        }
        if let Some(target) = classify_external_string(trimmed) {
            out.push(target);
        }
    }
    out
}

/// Classify a single external string (OS URL, warm-activation target or CLI arg) without trusting
/// any transport hint.
pub(crate) fn classify_external_string(raw: &str) -> Option<ExternalTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_link(trimmed) {
        return Some(ExternalTarget::Link(trimmed.to_owned()));
    }
    if let Some(path) = file_url_to_path(trimmed) {
        return is_board_file_path(&path).then_some(ExternalTarget::File(path));
    }
    let path = PathBuf::from(trimmed);
    if is_board_file_path(&path) {
        return Some(ExternalTarget::File(path));
    }
    if valid_id(trimmed) {
        return Some(ExternalTarget::BoardId(trimmed.to_owned()));
    }
    None
}

/// Parse an OS `on_open_urls` or Windows warm-activation batch in exact input order.
pub(crate) fn parse_url_targets(urls: &[String]) -> Vec<ExternalTarget> {
    urls.iter()
        .filter_map(|raw| classify_external_string(raw))
        .collect()
}

/// Parse Windows warm-activation handoff strings (raw Explorer file paths, `file://` URLs,
/// `miref://` and `https://` share links) in exact input order without trusting pipe hints.
pub(crate) fn parse_warm_activation_targets(targets: &[String]) -> Vec<ExternalTarget> {
    parse_url_targets(targets)
}

/// Canonical board-file path key used while reading a `.mir`/`.pur` file off-thread.
pub(crate) fn canonical_file_source_key(path: &Path) -> OpenKey {
    let resolved = std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    OpenKey::Source(format!("path:{}", resolved.to_string_lossy()))
}

/// Canonical library root for [`BoardKey`] deduplication.
pub(crate) fn canonical_library_root(library_root: &Path) -> PathBuf {
    std::fs::canonicalize(library_root).unwrap_or_else(|_| library_root.to_path_buf())
}

/// Extract the embedded board ID from a `.mir` ZIP bundle (`document.loro` Stored entry inside a
/// ZIP, matching `ref_core::library::mir_board_id`) without decoding any media blobs.
///
/// Raw (non-ZIP) `.mir` snapshots always mint a fresh ID on import in `ref_core::library::file`,
/// so this intentionally returns `None` for non-ZIP bytes.
pub(crate) fn extract_mir_board_id(bytes: &[u8]) -> Option<String> {
    if !bytes.starts_with(b"PK") {
        return None;
    }
    let doc = read_stored_zip_entry(bytes, b"document.loro", MAX_MIR_DOC_PEEK_BYTES)?;
    let id = ref_editor::Editor::from_snapshot(doc).ok()?.view().ok()?.id;
    valid_id(&id).then_some(id)
}

/// Minimal pure-Rust reader for an uncompressed (`CompressionMethod::Stored`, method 0) entry in a
/// ZIP archive. Rejects truncated, overlapping, encrypted or oversized headers cleanly.
fn read_stored_zip_entry<'a>(zip: &'a [u8], wanted_name: &[u8], max_bytes: usize) -> Option<&'a [u8]> {
    const EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    const CD_SIG: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
    const LFH_SIG: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];
    if zip.len() < 22 {
        return None;
    }
    let search_start = zip.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    for pos in (search_start..=zip.len() - 22).rev() {
        if zip[pos..pos + 4] == EOCD_SIG {
            let comment_len = u16::from_le_bytes([zip[pos + 20], zip[pos + 21]]) as usize;
            if pos + 22 + comment_len == zip.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos?;
    let entry_count = u16::from_le_bytes([zip[eocd + 10], zip[eocd + 11]]) as usize;
    let cd_size = u32::from_le_bytes(zip[eocd + 12..eocd + 16].try_into().ok()?) as usize;
    let cd_offset = u32::from_le_bytes(zip[eocd + 16..eocd + 20].try_into().ok()?) as usize;
    let cd_end = cd_offset.checked_add(cd_size)?;
    if cd_end > eocd {
        return None;
    }
    let mut cursor = cd_offset;
    for _ in 0..entry_count {
        if cursor.checked_add(46)? > cd_end || zip[cursor..cursor + 4] != CD_SIG {
            return None;
        }
        let flags = u16::from_le_bytes([zip[cursor + 8], zip[cursor + 9]]);
        let method = u16::from_le_bytes([zip[cursor + 10], zip[cursor + 11]]);
        let comp_size = u32::from_le_bytes(zip[cursor + 20..cursor + 24].try_into().ok()?) as usize;
        let uncomp_size = u32::from_le_bytes(zip[cursor + 24..cursor + 28].try_into().ok()?) as usize;
        let name_len = u16::from_le_bytes([zip[cursor + 28], zip[cursor + 29]]) as usize;
        let extra_len = u16::from_le_bytes([zip[cursor + 30], zip[cursor + 31]]) as usize;
        let comment_len = u16::from_le_bytes([zip[cursor + 32], zip[cursor + 33]]) as usize;
        let lfh_offset = u32::from_le_bytes(zip[cursor + 42..cursor + 46].try_into().ok()?) as usize;
        let name_start = cursor + 46;
        let name_end = name_start.checked_add(name_len)?;
        let next_cursor = name_end.checked_add(extra_len)?.checked_add(comment_len)?;
        if next_cursor > cd_end {
            return None;
        }
        if &zip[name_start..name_end] == wanted_name {
            // Only read unencrypted Stored (method 0) entries within the size budget.
            if flags & 1 != 0 || method != 0 || comp_size != uncomp_size || uncomp_size > max_bytes {
                return None;
            }
            if lfh_offset.checked_add(30)? > cd_offset || zip[lfh_offset..lfh_offset + 4] != LFH_SIG {
                return None;
            }
            let lfh_name_len = u16::from_le_bytes([zip[lfh_offset + 26], zip[lfh_offset + 27]]) as usize;
            let lfh_extra_len = u16::from_le_bytes([zip[lfh_offset + 28], zip[lfh_offset + 29]]) as usize;
            let data_start = lfh_offset.checked_add(30)?.checked_add(lfh_name_len)?.checked_add(lfh_extra_len)?;
            let data_end = data_start.checked_add(uncomp_size)?;
            if data_end > cd_offset {
                return None;
            }
            return Some(&zip[data_start..data_end]);
        }
        cursor = next_cursor;
    }
    None
}

/// Resolve an already-imported `.pur` file's local board ID through `<library_root>/import-hashes.json`.
pub(crate) fn imported_pur_board_id(library_root: &Path, bytes: &[u8]) -> Option<String> {
    let path = library_root.join("import-hashes.json");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_IMPORT_HASHES_BYTES {
        return None;
    }
    let raw = std::fs::read(&path).ok()?;
    let map: BTreeMap<String, String> = serde_json::from_slice(&raw).ok()?;
    let hash = blake3::hash(bytes).to_hex().to_string();
    let id = map.get(&hash)?;
    if !valid_id(id) {
        return None;
    }
    let doc = library_root.join("boards").join(id).join("doc.loro");
    doc.is_file().then(|| id.clone())
}

/// Validated metadata for an [`OpenSource`] ready to reserve and execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedOpen {
    pub(crate) key: OpenKey,
    pub(crate) title: Option<String>,
    pub(crate) is_link: bool,
    pub(crate) resolved_board: Option<String>,
    /// True when the resolved board's `doc.loro` is already present in the local library (so
    /// `OpenSource::BoardFile` will open synchronously rather than starting an async import).
    pub(crate) board_exists_locally: bool,
    /// When a local board has an unadmitted `access/<id>.join` link on disk, rewrite the open to
    /// `OpenSource::Link(join_link)` so `waiting_for_access()` gates protected pixels.
    pub(crate) rewritten_source: Option<OpenSource>,
}

/// Validate an [`OpenSource`] and compute its canonical [`OpenKey`] BEFORE mutating any tab.
///
/// Rejects invalid board IDs, missing/corrupt local snapshots, revoked local access records,
/// malformed links, unknown template slugs, and non-board or oversized files.
pub(crate) fn validate_open_source(
    library_root: &Path,
    node_id: &str,
    source: &OpenSource,
    seq: u64,
) -> Result<ValidatedOpen, String> {
    let canon = canonical_library_root(library_root);
    match source {
        OpenSource::Board(id) => {
            if !valid_id(id) {
                return Err(tr("Board not found on device").into_owned());
            }
            let doc_path = library_root.join("boards").join(id).join("doc.loro");
            let doc_bytes = std::fs::read(&doc_path)
                .map_err(|_| tr("Board not found on device").into_owned())?;
            ref_editor::Editor::from_snapshot(&doc_bytes)
                .map_err(|err| err.to_string())?;
            match restore::check_local_access(library_root, id, node_id) {
                LocalAccessCheck::Allowed => Ok(ValidatedOpen {
                    key: OpenKey::Board(BoardKey::new(canon, id.clone())),
                    title: restore::cached_board_title(library_root, id),
                    is_link: false,
                    resolved_board: Some(id.clone()),
                    board_exists_locally: true,
                    rewritten_source: None,
                }),
                LocalAccessCheck::PendingJoin => {
                    // Never load `doc.loro` directly for an unadmitted board: route through its
                    // saved join link so `waiting_for_access()` hides protected pixels.
                    let join_path = library_root.join("access").join(format!("{id}.join"));
                    let link = std::fs::read_to_string(&join_path)
                        .ok()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| ref_core::sync::parse_board_link(s).is_ok())
                        .ok_or_else(|| tr("Ask the board owner for a new invite link.").into_owned())?;
                    Ok(ValidatedOpen {
                        key: OpenKey::Board(BoardKey::new(canon, id.clone())),
                        title: None,
                        is_link: true,
                        resolved_board: Some(id.clone()),
                        board_exists_locally: true,
                        rewritten_source: Some(OpenSource::Link(link)),
                    })
                }
                LocalAccessCheck::Revoked => {
                    Err(tr("Ask the board owner for a new invite link.").into_owned())
                }
            }
        }
        OpenSource::Link(link) => {
            let parsed = ref_core::sync::parse_board_link(link).map_err(|err| err.to_string())?;
            Ok(ValidatedOpen {
                key: OpenKey::Board(BoardKey::new(canon, parsed.board.clone())),
                title: None,
                is_link: true,
                resolved_board: Some(parsed.board),
                board_exists_locally: false,
                rewritten_source: None,
            })
        }
        OpenSource::Template { title, template } => {
            if !matches!(template.as_str(), "" | "three-pages" | "web" | "hyper-casual" | "demo") {
                return Err(tr("Board not found on device").into_owned());
            }
            let preview = (!title.trim().is_empty()).then(|| title.trim().to_owned());
            Ok(ValidatedOpen {
                key: OpenKey::Source(format!("template:{seq}:{template}")),
                title: preview,
                is_link: false,
                resolved_board: None,
                board_exists_locally: false,
                rewritten_source: None,
            })
        }
        OpenSource::BoardFile { name, bytes } => {
            let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "pur" | "mir") {
                return Err(tr("Choose a PureRef or MiRef board.").into_owned());
            }
            if bytes.is_empty() {
                return Err(tr("Choose a PureRef or MiRef board.").into_owned());
            }
            if bytes.len() as u64 > MAX_FILE_BYTES {
                let mb = (MAX_FILE_BYTES / 1024 / 1024).to_string();
                return Err(trf("This file is too large to import (max {mb} MB).", &[("mb", &mb)]));
            }
            let preview = name
                .rsplit_once('.')
                .map(|(stem, _)| stem.trim().to_owned())
                .filter(|s| !s.is_empty());
            if ext == "mir" {
                let is_zip = bytes.starts_with(b"PK");
                if is_zip {
                    if let Some(id) = extract_mir_board_id(bytes) {
                        let exists_local =
                            library_root.join("boards").join(&id).join("doc.loro").is_file();
                        if exists_local
                            && restore::check_local_access(library_root, &id, node_id)
                                == LocalAccessCheck::Revoked
                        {
                            return Err(
                                tr("Ask the board owner for a new invite link.").into_owned()
                            );
                        }
                        return Ok(ValidatedOpen {
                            key: OpenKey::Board(BoardKey::new(canon, id.clone())),
                            title: preview,
                            is_link: false,
                            resolved_board: Some(id),
                            board_exists_locally: exists_local,
                            rewritten_source: None,
                        });
                    }
                } else {
                    // Raw (non-ZIP) `.mir` snapshot: validate it parses, but do NOT deduplicate
                    // against its embedded `view.id` because `ref_core::library::file` always
                    // mints a fresh board ID for raw snapshots.
                    let valid_raw = ref_editor::Editor::from_snapshot(bytes)
                        .ok()
                        .and_then(|e| e.view().ok())
                        .is_some();
                    if !valid_raw {
                        return Err(tr("Choose a PureRef or MiRef board.").into_owned());
                    }
                }
                let hash = blake3::hash(bytes).to_hex().to_string();
                return Ok(ValidatedOpen {
                    key: OpenKey::Source(format!("mir:{hash}")),
                    title: preview,
                    is_link: false,
                    resolved_board: None,
                    board_exists_locally: false,
                    rewritten_source: None,
                });
            }
            // `.pur` file: resolve existing imported board through `import-hashes.json` if present.
            if let Some(id) = imported_pur_board_id(library_root, bytes) {
                if restore::check_local_access(library_root, &id, node_id) == LocalAccessCheck::Revoked {
                    return Err(tr("Ask the board owner for a new invite link.").into_owned());
                }
                return Ok(ValidatedOpen {
                    key: OpenKey::Board(BoardKey::new(canon, id.clone())),
                    title: preview,
                    is_link: false,
                    resolved_board: Some(id),
                    board_exists_locally: true,
                    rewritten_source: None,
                });
            }
            let hash = blake3::hash(bytes).to_hex().to_string();
            Ok(ValidatedOpen {
                key: OpenKey::Source(format!("pur:{hash}")),
                title: preview,
                is_link: false,
                resolved_board: None,
                board_exists_locally: false,
                rewritten_source: None,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Pure open planning, race rollback, grant re-entry and lazy hydration state
// ---------------------------------------------------------------------------

/// Registry-level plan produced for one open request before executing `Core`.
/// Policy for `openFilesIn` (`#135`): which window receives newly opened board files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OpenFilesIn {
    /// Open in the currently focused window (reusing empty Home or adding a tab).
    #[default]
    CurrentWindow,
    /// Open in a newly created window.
    NewWindow,
    /// Open in a window that already hosts a scene/board (falling back to current window).
    SceneWindow,
}

impl OpenFilesIn {
    pub(crate) fn from_setting(raw: Option<&str>) -> Self {
        match raw {
            Some("newWindow") => Self::NewWindow,
            Some("sceneWindow") => Self::SceneWindow,
            _ => Self::CurrentWindow,
        }
    }
}

/// Pure routing decision returned by [`choose_target_window`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetWindowChoice {
    Existing(WindowId),
    NewWindow { origin: Option<WindowId> },
}

fn window_has_scene<H>(ws: &Workspace<H>, id: WindowId) -> bool {
    ws.window(id)
        .is_some_and(|w| w.tabs().iter().any(|t| !t.slot().is_home()))
}

/// Choose which desktop window should receive a newly opened file under `openFilesIn` (`#135`).
pub(crate) fn choose_target_window<H>(
    policy: OpenFilesIn,
    workspace: &Workspace<H>,
    focused: Option<WindowId>,
) -> TargetWindowChoice {
    let current = focused
        .filter(|id| workspace.window(*id).is_some())
        .or_else(|| workspace.focused_window())
        .or_else(|| workspace.windows().first().map(|w| w.id()));
    match policy {
        OpenFilesIn::CurrentWindow => match current {
            Some(id) => TargetWindowChoice::Existing(id),
            None => TargetWindowChoice::NewWindow { origin: None },
        },
        OpenFilesIn::NewWindow => TargetWindowChoice::NewWindow { origin: current },
        OpenFilesIn::SceneWindow => {
            if let Some(id) = current.filter(|&id| window_has_scene(workspace, id)) {
                return TargetWindowChoice::Existing(id);
            }
            if let Some(win) = workspace
                .windows()
                .iter()
                .find(|w| w.tabs().iter().any(|t| !t.slot().is_home()))
            {
                return TargetWindowChoice::Existing(win.id());
            }
            match current {
                Some(id) => TargetWindowChoice::Existing(id),
                None => TargetWindowChoice::NewWindow { origin: None },
            }
        }
    }
}

/// Whether startup should auto-open the most recent scene (`autoOpenLastScene` + `Ctrl` bypass, `#108`).
pub(crate) const fn should_auto_open_last_scene(
    setting_enabled: bool,
    ctrl_bypass: bool,
    has_cold_targets: bool,
    restored_workspace: bool,
) -> bool {
    setting_enabled && !ctrl_bypass && !has_cold_targets && !restored_workspace
}

/// Resolve the most recently opened board id from `<library_root>/studio-sync.json` for `autoOpenLastScene`.
///
/// Returns `Ok(None)` when no recent board is recorded, `Ok(Some(id))` when the newest recent board
/// exists and passes local access checks, or `Err(reason)` when the newest recent scene is missing,
/// unreadable, or inaccessible (caller logs a warning and lands cleanly on Home).
pub(crate) fn resolve_last_scene_board(
    library_root: &Path,
    node_id: &str,
) -> Result<Option<String>, String> {
    let raw = match std::fs::read(library_root.join("studio-sync.json")) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("could not read recent scenes: {err}")),
    };
    let json: serde_json::Value =
        serde_json::from_slice(&raw).map_err(|err| format!("corrupt recent scenes list: {err}"))?;
    let Some(entries) = json.get("recent").and_then(|v| v.as_array()) else {
        return Ok(None);
    };
    let newest = entries
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let opened = entry.get("opened").and_then(|v| v.as_u64()).unwrap_or(0);
            Some((id.to_owned(), opened))
        })
        .max_by_key(|(_, opened)| *opened);
    let Some((id, _)) = newest else {
        return Ok(None);
    };
    if !restore::valid_board_id(&id) {
        return Err(format!("last scene '{id}' has an invalid board id"));
    }
    let doc_path = library_root.join("boards").join(&id).join("doc.loro");
    if !doc_path.is_file() {
        return Err(format!("last scene '{id}' is missing on disk"));
    }
    match restore::check_local_access(library_root, &id, node_id) {
        LocalAccessCheck::Allowed => Ok(Some(id)),
        LocalAccessCheck::PendingJoin | LocalAccessCheck::Revoked => {
            Err(format!("last scene '{id}' is not locally accessible"))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenPlan {
    /// Board or source is already open (live, lazy, or opening) in `existing`.
    FocusExisting {
        existing: TabLocation,
        /// Route fresh link credentials through `existing`'s `access` flow.
        route_link: bool,
        /// Invoking tab to refocus if the grant/link is rejected or cancelled.
        return_on_reject: Option<TabLocation>,
    },
    /// Reuse an empty Home tab in place under `reservation`.
    ReuseHome {
        tab: TabId,
        reservation: Reservation,
    },
    /// Stage a current-tab replacement of a populated tab under `reservation` (caller must run
    /// save preflight before committing).
    StageReplace {
        tab: TabId,
        reservation: Reservation,
    },
    /// Open in a newly reserved placeholder tab at `location`.
    NewTab {
        location: TabLocation,
        reservation: Reservation,
    },
}

/// Plan and reserve one open request on `workspace`.
pub(crate) fn plan_open<H>(
    workspace: &mut Workspace<H>,
    target_window: WindowId,
    invoking: Option<TabId>,
    key: OpenKey,
    disposition: OpenDisposition,
    title: Option<String>,
    is_link: bool,
) -> Result<OpenPlan, TabError> {
    let invoking_loc = invoking.and_then(|tab| workspace.locate(tab));

    // Deduplicate open/opening boards and sources across all windows first.
    let existing = match &key {
        OpenKey::Board(board) => workspace.tab_for_board(board),
        OpenKey::Source(_) => workspace.reservation_for_key(&key),
    };
    if let Some(existing) = existing {
        let return_on_reject = (is_link && invoking_loc != Some(existing))
            .then_some(invoking_loc)
            .flatten();
        return Ok(OpenPlan::FocusExisting { existing, route_link: is_link, return_on_reject });
    }

    let make_existing = |existing: TabLocation| {
        let return_on_reject = (is_link && invoking_loc != Some(existing))
            .then_some(invoking_loc)
            .flatten();
        OpenPlan::FocusExisting { existing, route_link: is_link, return_on_reject }
    };

    match disposition {
        OpenDisposition::NewTab => match workspace.reserve(target_window, key, title)? {
            OpenOutcome::Reserved { reservation, location } => {
                Ok(OpenPlan::NewTab { location, reservation })
            }
            OpenOutcome::Existing(existing) => Ok(make_existing(existing)),
        },
        OpenDisposition::Default => {
            if let Some(home_tab) = workspace.reusable_home_tab(target_window, invoking) {
                match workspace.reserve_replace(home_tab, key)? {
                    OpenOutcome::Reserved { reservation, .. } => {
                        Ok(OpenPlan::ReuseHome { tab: home_tab, reservation })
                    }
                    OpenOutcome::Existing(existing) => Ok(make_existing(existing)),
                }
            } else {
                match workspace.reserve(target_window, key, title)? {
                    OpenOutcome::Reserved { reservation, location } => {
                        Ok(OpenPlan::NewTab { location, reservation })
                    }
                    OpenOutcome::Existing(existing) => Ok(make_existing(existing)),
                }
            }
        }
        OpenDisposition::CurrentTab => {
            if let Some(target) = invoking.filter(|&tab| workspace.locate(tab).is_some()) {
                let is_home = workspace.tab(target).is_some_and(|tab| tab.slot().is_home());
                match workspace.reserve_replace(target, key)? {
                    OpenOutcome::Reserved { reservation, .. } => {
                        if is_home {
                            Ok(OpenPlan::ReuseHome { tab: target, reservation })
                        } else {
                            Ok(OpenPlan::StageReplace { tab: target, reservation })
                        }
                    }
                    OpenOutcome::Existing(existing) => Ok(make_existing(existing)),
                }
            } else if let Some(home_tab) = workspace.reusable_home_tab(target_window, None) {
                match workspace.reserve_replace(home_tab, key)? {
                    OpenOutcome::Reserved { reservation, .. } => {
                        Ok(OpenPlan::ReuseHome { tab: home_tab, reservation })
                    }
                    OpenOutcome::Existing(existing) => Ok(make_existing(existing)),
                }
            } else {
                match workspace.reserve(target_window, key, title)? {
                    OpenOutcome::Reserved { reservation, location } => {
                        Ok(OpenPlan::NewTab { location, reservation })
                    }
                    OpenOutcome::Existing(existing) => Ok(make_existing(existing)),
                }
            }
        }
    }
}

/// Reserve every entry of an OS/CLI batch synchronously in input order so async reads never reorder
/// tabs in the strip.
pub(crate) fn plan_external_batch<H>(
    workspace: &mut Workspace<H>,
    target_window: WindowId,
    entries: &[(OpenKey, Option<String>, bool)],
) -> Result<Vec<OpenPlan>, TabError> {
    let mut plans = Vec::with_capacity(entries.len());
    for (key, title, is_link) in entries {
        let plan = plan_open(
            workspace,
            target_window,
            None,
            key.clone(),
            OpenDisposition::Default,
            title.clone(),
            *is_link,
        )?;
        plans.push(plan);
    }
    Ok(plans)
}

/// Outcome of attempting to settle a reserved open into `workspace`.
#[derive(Debug)]
pub(crate) enum CommitOutcome<H> {
    Settled {
        location: TabLocation,
        replaced: Option<TabSlot<H>>,
    },
    /// Another tab won the resolved board while this open was in flight; the losing reservation
    /// has already been cancelled and rolled back cleanly.
    RaceRolledBack {
        existing: TabLocation,
    },
    /// Reservation or placeholder disappeared before completion (e.g., user closed the tab/window).
    Aborted,
}

/// Settle a new-tab reservation, automatically rolling back and cancelling if another tab won the
/// board concurrently.
pub(crate) fn commit_new_tab<H>(
    workspace: &mut Workspace<H>,
    reservation: Reservation,
    slot: TabSlot<H>,
) -> CommitOutcome<H> {
    match workspace.settle(reservation, slot) {
        Ok(location) => CommitOutcome::Settled { location, replaced: None },
        Err(TabError::BoardAlreadyOpen { existing, .. }) => {
            let _ = workspace.cancel(reservation);
            CommitOutcome::RaceRolledBack { existing }
        }
        Err(_) => {
            let _ = workspace.cancel(reservation);
            CommitOutcome::Aborted
        }
    }
}

/// Settle a staged replacement (empty Home reuse or current-tab replace), rolling back cleanly
/// (leaving the target tab untouched) if another tab won the board concurrently.
pub(crate) fn commit_replace<H>(
    workspace: &mut Workspace<H>,
    reservation: Reservation,
    slot: TabSlot<H>,
) -> CommitOutcome<H> {
    match workspace.settle_replace(reservation, slot) {
        Ok(change) => CommitOutcome::Settled {
            location: change.location,
            replaced: Some(change.previous),
        },
        Err(TabError::BoardAlreadyOpen { existing, .. }) => {
            let _ = workspace.cancel(reservation);
            CommitOutcome::RaceRolledBack { existing }
        }
        Err(_) => {
            let _ = workspace.cancel(reservation);
            CommitOutcome::Aborted
        }
    }
}

/// Structured snapshot of a `Studio::dispatch_open_source` call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OpenDispatchOutcome {
    pub(crate) board_id: Option<String>,
    pub(crate) importing_board: Option<String>,
    pub(crate) waiting_for_access: bool,
    pub(crate) share_panel_open: bool,
    pub(crate) auth_requested: bool,
    pub(crate) error: Option<String>,
}

/// Pure evaluation of whether `ExecuteOpen` succeeded (opened a board, started an async import,
/// entered access-wait, or started a `require_token` link auth handoff) or failed synchronously.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OpenEvaluation {
    Accepted { board_id: String, pending_auth: bool },
    Failed { error: String },
}

pub(crate) fn classify_open_outcome(
    outcome: &OpenDispatchOutcome,
    resolved_board: Option<String>,
) -> OpenEvaluation {
    if let Some(error) = outcome.error.clone()
        && outcome.board_id.is_none()
        && outcome.importing_board.is_none()
        && !outcome.waiting_for_access
        && !outcome.auth_requested
    {
        return OpenEvaluation::Failed { error };
    }
    if let Some(board_id) = outcome
        .board_id
        .clone()
        .or_else(|| outcome.importing_board.clone())
        .filter(|id| valid_id(id))
    {
        return OpenEvaluation::Accepted {
            board_id,
            pending_auth: false,
        };
    }
    if outcome.waiting_for_access || outcome.auth_requested || outcome.share_panel_open {
        if let Some(board_id) = resolved_board.filter(|id| valid_id(id)) {
            return OpenEvaluation::Accepted {
                board_id,
                pending_auth: outcome.auth_requested && !outcome.waiting_for_access,
            };
        }
    }
    OpenEvaluation::Failed {
        error: outcome
            .error
            .clone()
            .unwrap_or_else(|| tr("Board not found on device").into_owned()),
    }
}

/// Tracks the invoking tab to refocus if fresh link credentials routed to an already-open tab are
/// rejected or cancelled.
#[derive(Default, Debug)]
pub(crate) struct GrantReturnTracker {
    pending: HashMap<TabId, TabLocation>,
}

impl GrantReturnTracker {
    pub(crate) fn record(&mut self, target_tab: TabId, return_to: TabLocation) {
        if return_to.tab != target_tab {
            self.pending.insert(target_tab, return_to);
        }
    }

    /// Resolve a pending grant re-entry on `target_tab`: clears and returns `None` if admitted, or
    /// returns the invoking tab location to refocus on rejection/cancel.
    pub(crate) fn finish(&mut self, target_tab: TabId, admitted: bool) -> Option<TabLocation> {
        let return_to = self.pending.remove(&target_tab)?;
        (!admitted).then_some(return_to)
    }

    /// Clear a pending grant re-entry without bouncing focus (e.g., when the user chose "Keep
    /// waiting in background" or manually switched to another tab).
    pub(crate) fn dismiss(&mut self, target_tab: TabId) {
        self.pending.remove(&target_tab);
    }
}

/// Non-mutating decision returned by [`inspect_lazy_tab_hydration`] so callers can route last-tab
/// removals through `window_host::close_tab` (closing the native OS window cleanly).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LazyHydrationDecision {
    Hydrate { window: WindowId, tab: TabId, board: BoardKey },
    Skip { window: WindowId, tab: TabId, will_empty: bool },
}

/// Inspect one specific lazy tab without mutating the registry.
pub(crate) fn inspect_lazy_tab_hydration<H>(
    workspace: &Workspace<H>,
    tab: TabId,
    library_root: &Path,
    machine: &str,
    pid: u32,
    now_ms: u64,
    node_id: &str,
) -> Option<LazyHydrationDecision> {
    let loc = workspace.locate(tab)?;
    let board = match workspace.tab(tab)?.slot() {
        TabSlot::Lazy { board, .. } => board.clone(),
        _ => return None,
    };
    let restorable = restore::is_board_restorable_on_disk(library_root, &board.board, machine, pid, node_id, now_ms)
        && restore::check_local_access(library_root, &board.board, node_id) == LocalAccessCheck::Allowed;
    if restorable {
        Some(LazyHydrationDecision::Hydrate { window: loc.window, tab, board })
    } else {
        let will_empty = workspace.window(loc.window).is_some_and(|w| w.len() <= 1);
        Some(LazyHydrationDecision::Skip {
            window: loc.window,
            tab,
            will_empty,
        })
    }
}

/// Action decided by the lazy-hydration scheduler for one unhydrated restored tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LazyHydrationAction {
    /// Board passed snapshot, lock and access checks; hydrate its `Core`/sync session in place.
    Hydrate { window: WindowId, tab: TabId, board: BoardKey },
    /// Board disappeared, acquired a fresh foreign lock, or lost local access before hydration;
    /// the lazy slot has been removed from the registry.
    Skipped { window: WindowId, tab: TabId, emptied: bool },
}

/// Inspect one specific lazy tab and either approve hydration or remove it if no longer restorable.
pub(crate) fn plan_lazy_tab_hydration<H>(
    workspace: &mut Workspace<H>,
    tab: TabId,
    library_root: &Path,
    machine: &str,
    pid: u32,
    now_ms: u64,
    node_id: &str,
) -> Option<LazyHydrationAction> {
    match inspect_lazy_tab_hydration(workspace, tab, library_root, machine, pid, now_ms, node_id)? {
        LazyHydrationDecision::Hydrate { window, tab, board } => {
            Some(LazyHydrationAction::Hydrate { window, tab, board })
        }
        LazyHydrationDecision::Skip { .. } => {
            let closed = workspace.close_tab(tab)?;
            Some(LazyHydrationAction::Skipped {
                window: closed.location.window,
                tab,
                emptied: closed.emptied,
            })
        }
    }
}

/// Pick the next background lazy tab (preferring the focused window) and decide whether to hydrate
/// or skip it.
pub(crate) fn plan_next_lazy_hydration<H>(
    workspace: &mut Workspace<H>,
    library_root: &Path,
    machine: &str,
    pid: u32,
    now_ms: u64,
    node_id: &str,
) -> Option<LazyHydrationAction> {
    let (_, tab, _) = workspace.next_lazy_tab()?;
    plan_lazy_tab_hydration(workspace, tab, library_root, machine, pid, now_ms, node_id)
}

// ---------------------------------------------------------------------------
// GPUI runtime integration (`OpenRouter`)
// ---------------------------------------------------------------------------

pub(crate) struct OpenRouter {
    seq: u64,
    grant_returns: GrantReturnTracker,
    cached_auth: Option<crate::workspace::config::AuthChange>,
    window_drop_enabled: HashMap<WindowId, Arc<AtomicBool>>,
    window_drag_guards: HashMap<WindowId, platform::DragHookGuard>,
    last_active_by_window: HashMap<WindowId, Option<TabId>>,
    quit_snapshots: QuitSnapshots,
    cached_bounds: HashMap<WindowId, SavedBounds>,
    hydration_running: bool,
    live_stats: bool,
}

impl Global for OpenRouter {}

#[derive(Default)]
struct QuitSnapshots {
    staged: Option<WorkspaceManifest>,
    last_window: Option<WorkspaceManifest>,
}

impl QuitSnapshots {
    fn into_manifest(self, snapshot_live: impl FnOnce() -> WorkspaceManifest) -> WorkspaceManifest {
        if let Some(staged) = self.staged {
            return staged;
        }
        let live = snapshot_live();
        if live.windows.is_empty() {
            self.last_window.unwrap_or(live)
        } else {
            live
        }
    }
}

impl OpenRouter {
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }
}

fn with_router_mut<T>(cx: &mut App, f: impl FnOnce(&mut OpenRouter) -> T) -> Option<T> {
    cx.has_global::<OpenRouter>()
        .then(|| f(cx.global_mut::<OpenRouter>()))
}

/// Initialize the app-wide open router and workspace observer.
pub(crate) fn init(live_stats: bool, cx: &mut App) {
    cx.set_global(OpenRouter {
        seq: 0,
        grant_returns: GrantReturnTracker::default(),
        cached_auth: None,
        window_drop_enabled: HashMap::new(),
        window_drag_guards: HashMap::new(),
        last_active_by_window: HashMap::new(),
        quit_snapshots: QuitSnapshots::default(),
        cached_bounds: HashMap::new(),
        hydration_running: false,
        live_stats,
    });
    cx.observe_global::<window_host::DesktopWorkspace>(on_workspace_changed)
        .detach();
}

/// React to any `DesktopWorkspace` mutation: prune closed window caches/drag guards, clear grant
/// return tracking on manual tab switches, keep the last-window snapshot fresh for red-X quit (even
/// when the sole window holds unmounted `Lazy`/`Opening` tabs), and trigger immediate hydration on
/// `Lazy -> Lazy` or strip-click activations.
fn on_workspace_changed(cx: &mut App) {
    let Some((live_windows, active_by_window, window_count, has_active_lazy, tabs_empty)) =
        cx.try_global::<window_host::DesktopWorkspace>().map(|ws| {
            let live: HashSet<WindowId> = ws.tabs.windows().iter().map(|w| w.id()).collect();
            let actives: Vec<(WindowId, Option<TabId>)> =
                ws.tabs.windows().iter().map(|w| (w.id(), w.active())).collect();
            // Startup explicitly selects and hydrates each saved active tab.
            let active_lazy = ws.startup_complete() && ws.tabs.windows().iter().any(|w| {
                w.active()
                    .and_then(|tab| w.tab(tab))
                    .is_some_and(|tab| tab.slot().is_lazy())
            });
            (live, actives, ws.tabs.window_count(), active_lazy, ws.tabs.is_empty())
        })
    else {
        return;
    };

    with_router_mut(cx, |router| {
        router.cached_bounds.retain(|id, _| live_windows.contains(id));
        router.window_drop_enabled.retain(|id, _| live_windows.contains(id));
        router.window_drag_guards.retain(|id, _| live_windows.contains(id));
        router.last_active_by_window.retain(|id, _| live_windows.contains(id));
        for (win_id, active) in active_by_window {
            let prev = router.last_active_by_window.insert(win_id, active).flatten();
            if let Some(prev_tab) = prev
                && active != Some(prev_tab)
            {
                router.grant_returns.dismiss(prev_tab);
            }
        }
        if window_count > 1 {
            router.quit_snapshots.last_window = None;
        }
    });

    if window_count == 1 && !tabs_empty {
        let snapshot = snapshot_manifest(cx);
        with_router_mut(cx, |router| {
            router.quit_snapshots.last_window = Some(snapshot);
        });
    }

    if has_active_lazy {
        cx.defer(hydrate_active_lazy_tabs);
    }
}

/// Cache the latest shared auth status so newly constructed `Studio` sessions in `open_routing`
/// receive the active account and `client_id` before executing `OpenSource::Link`.
pub(crate) fn note_shared_auth(change: crate::workspace::config::AuthChange, cx: &mut App) {
    with_router_mut(cx, |router| {
        router.cached_auth = Some(change);
    });
}

fn apply_cached_auth(view: &gpui_kit::Entity<Studio>, cx: &mut App) {
    let auth = cx.try_global::<OpenRouter>().and_then(|r| r.cached_auth.clone());
    if let Some(auth) = auth {
        view.update(cx, |studio, cx| studio.apply_shared_auth(&auth, cx));
    }
}

/// Record `WindowHost`'s live `drop_enabled` flag when a `Studio` mounts on `window`, and rebind
/// `OpenRouter`'s drag guard to that exact flag if we previously reinstalled drag hooks on `win_id`.
pub(crate) fn note_window_drop_enabled(
    tab: TabId,
    drop_enabled: Arc<AtomicBool>,
    window: &Window,
    cx: &mut App,
) {
    let Some(win_id) = cx
        .try_global::<window_host::DesktopWorkspace>()
        .and_then(|ws| ws.tabs.locate(tab))
        .map(|loc| loc.window)
    else {
        return;
    };
    let had_guard = with_router_mut(cx, |router| {
        router.window_drop_enabled.insert(win_id, drop_enabled);
        router.window_drag_guards.contains_key(&win_id)
    })
    .unwrap_or(false);
    if had_guard {
        reinstall_window_drag(win_id, window, cx);
    }
}

/// Restore `win_id`'s window-level external drag hook after `Studio::new` (whose `Services`
/// constructs a legacy per-`Studio` `DragHookGuard`). Routes Finder/browser drops to the window's
/// currently active `Studio` using `WindowHost`'s `drop_enabled` flag, and ensures dropping any
/// failed/rolled-back temporary `Studio` is a no-op on native drag registration.
fn reinstall_window_drag(win_id: WindowId, window: &Window, cx: &mut App) {
    let drop_enabled = cx
        .try_global::<OpenRouter>()
        .and_then(|r| r.window_drop_enabled.get(&win_id).cloned())
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let (tx, rx) = async_channel::unbounded();
    let guard = platform::install_drag_hooks(window, drop_enabled, move |event| {
        let _ = tx.try_send(event);
    });
    with_router_mut(cx, |router| {
        router.window_drag_guards.insert(win_id, guard);
    });
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| {
                let Some(handle) = window_handle_for(win_id, cx) else {
                    return;
                };
                let Some(view) = window_host::DesktopWorkspace::active_view(win_id, cx) else {
                    return;
                };
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |studio, cx| studio.native_drop(event, window, cx));
                });
            });
        }
    })
    .detach();
}

fn device_snapshot(config_root: &Path) -> (String, u32, u64, String) {
    let dev = DesktopDevice::new(config_root);
    (dev.machine_name(), dev.process_id(), dev.now_ms(), dev.node_id())
}

fn window_rect_to_saved(rect: platform::WindowRect) -> SavedBounds {
    SavedBounds {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
        maximized: rect.maximized,
    }
}

fn saved_to_window_rect(bounds: SavedBounds) -> platform::WindowRect {
    platform::WindowRect {
        x: bounds.x,
        y: bounds.y,
        width: bounds.width,
        height: bounds.height,
        maximized: bounds.maximized,
        display_uuid: None,
    }
}

struct RestoreDisplay {
    id: DisplayId,
    frame: Bounds<Pixels>,
    work_area: Bounds<Pixels>,
}

fn restore_displays(cx: &App) -> Vec<RestoreDisplay> {
    #[cfg(target_os = "macos")]
    {
        platform::tab_pointer::connected_display_metrics(cx)
            .into_iter()
            .filter_map(|display| {
                let bounds = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
                let frame = display.frame;
                let work = display.visible;
                Some(RestoreDisplay {
                    id: display.display_id?,
                    frame: bounds(frame.x, frame.y, frame.width, frame.height),
                    work_area: bounds(work.x, work.y, work.width, work.height),
                })
            })
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        cx.displays()
            .into_iter()
            .map(|display| RestoreDisplay {
                id: display.id(),
                frame: display.bounds(),
                work_area: display.visible_bounds(),
            })
            .collect()
    }
}

/// Keep a saved frame when enough of its title bar is reachable to drag the window.
/// A window moved by the user can extend past the right or bottom of a display.
fn reachable_restore_bounds(
    saved: SavedBounds,
    displays: &[RestoreDisplay],
) -> Option<(WindowBounds, DisplayId)> {
    let mut bounds = Bounds::new(
        point(px(saved.x), px(saved.y)),
        size(px(saved.width), px(saved.height)),
    );
    let titlebar = px(theme::TITLEBAR_H);
    let display = displays
        .iter()
        .filter_map(|display| {
            let work = &display.work_area;
            let visible_width = bounds.right().min(work.right()) - bounds.left().max(work.left());
            let titlebar_visible = visible_width >= titlebar.min(work.size.width)
                && bounds.top() >= work.top()
                && bounds.top() + titlebar <= work.bottom();
            // GPUI on Windows uses the frame's center to validate the requested monitor.
            let accepted = !cfg!(target_os = "windows") || display.frame.contains(&bounds.center());
            (titlebar_visible && accepted).then_some((visible_width, display))
        })
        .max_by_key(|(width, _)| *width)?
        .1;

    if cfg!(target_os = "macos") {
        // The platform clamp can give AppKit a smaller pre-zoom frame on restore.
        if saved.maximized
            && bounds.size.width >= display.work_area.size.width
            && bounds.size.height >= display.work_area.size.height
        {
            return None;
        }
        bounds.origin = bounds.origin - display.frame.origin;
    }
    let bounds = if saved.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    Some((bounds, display.id))
}

/// Record a live window's latest non-overlay bounds for clean-quit persistence.
/// Only the window's currently active tab may update bounds so a background non-overlay tab never
/// overwrites bounds with a shrunk overlay frame.
pub(crate) fn note_window_bounds(tab: TabId, window: &Window, is_overlay: bool, cx: &mut App) {
    if is_overlay {
        return;
    }
    let Some(win_id) = cx
        .try_global::<window_host::DesktopWorkspace>()
        .and_then(|ws| {
            let loc = ws.tabs.locate(tab)?;
            let is_active = ws.tabs.window(loc.window)?.active() == Some(tab);
            is_active.then_some(loc.window)
        })
    else {
        return;
    };
    if let Some(rect) = platform::query_window_bounds(window)
        && let Some(saved) = window_rect_to_saved(rect).sanitize()
    {
        with_router_mut(cx, |router| {
            router.cached_bounds.insert(win_id, saved);
        });
    }
}

/// Called from `Studio::unmount`: caches bounds, refreshes/clears the single-window snapshot for
/// red-X close, and schedules immediate hydration if the user just switched onto a lazy tab.
/// State of a `Studio` that is currently leased for update (the caller is running inside
/// `Studio::update`). `snapshot_manifest` uses it instead of reading that entity, which would
/// panic with "cannot read Studio while it is already being updated".
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeasedStudio {
    pub(crate) tab: TabId,
    pub(crate) persistable: bool,
    pub(crate) overlay: bool,
}

pub(crate) fn note_tab_unmount(tab: TabId, window: &Window, leased: LeasedStudio, cx: &mut App) {
    let is_overlay = leased.overlay;
    note_window_bounds(tab, window, is_overlay, cx);
    let window_count = cx
        .try_global::<window_host::DesktopWorkspace>()
        .map_or(0, |ws| ws.tabs.window_count());
    if window_count == 1 {
        let snapshot = snapshot_manifest_leased(Some(leased), cx);
        with_router_mut(cx, |router| {
            router.quit_snapshots.last_window = Some(snapshot);
        });
    } else if window_count > 1 {
        with_router_mut(cx, |router| {
            router.quit_snapshots.last_window = None;
        });
    }
    cx.defer(hydrate_active_lazy_tabs);
}

fn tab_is_persistable(
    tab: &crate::workspace::Tab<gpui_kit::Entity<Studio>>,
    leased: Option<LeasedStudio>,
    cx: &App,
) -> bool {
    if let Some(leased) = leased
        && leased.tab == tab.id()
    {
        return leased.persistable;
    }
    match tab.slot() {
        TabSlot::Live { handle, .. } => {
            let studio = handle.read(cx);
            studio.core.board().is_some() && !studio.core.waiting_for_access()
        }
        TabSlot::Lazy { .. } => true,
        TabSlot::Home | TabSlot::Opening { .. } | TabSlot::Failed { .. } => false,
    }
}

/// Capture the current multi-window manifest (reading live bounds where still open).
fn snapshot_manifest(cx: &mut App) -> WorkspaceManifest {
    snapshot_manifest_leased(None, cx)
}

fn snapshot_manifest_leased(leased: Option<LeasedStudio>, cx: &mut App) -> WorkspaceManifest {
    let window_handles: Vec<(WindowId, Option<TabId>, Option<gpui_kit::AnyWindowHandle>)> = {
        let Some(ws) = cx.try_global::<window_host::DesktopWorkspace>() else {
            return WorkspaceManifest::dirty();
        };
        ws.tabs
            .windows()
            .iter()
            .map(|win| {
                let handle = win
                    .active()
                    .or_else(|| win.tabs().first().map(|t| t.id()))
                    .and_then(|tab| window_host::DesktopWorkspace::owner(tab, cx));
                (win.id(), win.active(), handle)
            })
            .collect()
    };
    let mut live_bounds: HashMap<WindowId, SavedBounds> = cx
        .try_global::<OpenRouter>()
        .map(|r| r.cached_bounds.clone())
        .unwrap_or_default();
    for (win_id, active_tab, handle) in window_handles {
        let is_overlay = match leased {
            Some(leased) if active_tab == Some(leased.tab) => leased.overlay,
            _ => window_host::DesktopWorkspace::active_view(win_id, cx)
                .is_some_and(|view| view.read(cx).core.modes().overlay),
        };
        if !is_overlay
            && let Some(handle) = handle
            && let Ok(Some(rect)) = handle.update(cx, |_, window, _| platform::query_window_bounds(window))
            && let Some(saved) = window_rect_to_saved(rect).sanitize()
        {
            live_bounds.insert(win_id, saved);
        }
    }
    let Some(ws) = cx.try_global::<window_host::DesktopWorkspace>() else {
        return WorkspaceManifest::dirty();
    };
    WorkspaceManifest::from_workspace_filtered(
        &ws.tabs,
        |win_id| live_bounds.get(&win_id).copied(),
        |_, tab| tab_is_persistable(tab, leased, cx),
    )
}

/// Capture the preflighted workspace before any host is finalized. GPUI still owns its native
/// windows until the quit callback, even after the workspace registry has been torn down.
pub(crate) fn stage_clean_quit_manifest(cx: &mut App) {
    if !restore::is_bypassed() {
        let manifest = snapshot_manifest(cx);
        with_router_mut(cx, |router| {
            router.quit_snapshots.staged = Some(manifest);
        });
    }
}

pub(crate) fn persist_clean_quit_manifest(cx: &mut App) {
    if restore::is_bypassed() {
        return;
    }
    let Some((config_root, _, _, _)) = cx
        .try_global::<window_host::DesktopWorkspace>()
        .map(|_| window_host::DesktopWorkspace::roots(cx))
    else {
        return;
    };
    let snapshots = with_router_mut(cx, |r| std::mem::take(&mut r.quit_snapshots)).unwrap_or_default();
    let manifest = snapshots.into_manifest(|| snapshot_manifest(cx));
    if let Err(err) = restore::save_clean_quit_if_enabled(&config_root, manifest) {
        eprintln!("miref: could not write clean-quit workspace manifest: {err}");
    }
}

/// Run normal (non-harness) startup: disarm `workspace.json`, restore clean-quit windows and tabs
/// (hydrating each window's active tab immediately and scheduling background lazy hydration),
/// apply `autoOpenLastScene` when enabled (skipped when `ctrl_bypass` is true), fall back to one
/// Home window if none survive, and attach cold-start CLI/URL opens in order.
pub(crate) fn startup_restore_or_open(
    cli_targets: Vec<ExternalTarget>,
    cold_urls: Vec<String>,
    live_stats: bool,
    ctrl_bypass: bool,
    cx: &mut App,
) {
    let (config_root, library_root_lock, _, _) = window_host::DesktopWorkspace::roots(cx);
    let library_root = library_root_lock.read().unwrap().clone();
    let canon_lib = canonical_library_root(&library_root);
    let (machine, pid, now_ms, node_id) = device_snapshot(&config_root);

    let restored_manifest = match restore::prepare_startup_restore(
        &config_root,
        &library_root,
        &machine,
        pid,
        now_ms,
        &node_id,
    ) {
        Ok(StartupLoad::Restore(_)) if ctrl_bypass => {
            crate::log_sink::write("info: Ctrl held at launch — skipping session restore");
            None
        }
        Ok(StartupLoad::Restore(manifest)) => Some(manifest),
        Ok(_) => None,
        Err(err) => {
            eprintln!("miref: workspace restore skipped: {err}");
            None
        }
    };

    let mut cold_targets = cli_targets;
    cold_targets.extend(parse_url_targets(&cold_urls));
    let open_policy = OpenFilesIn::from_setting(
        crate::store::setting_text(&config_root, "openFilesIn").as_deref(),
    );

    let wanted = [theme::WINDOW_DEFAULT_W, theme::WINDOW_DEFAULT_H];
    let displays = restored_manifest
        .as_ref()
        .map(|_| restore_displays(cx))
        .unwrap_or_default();
    let defer_home_for_new_window =
        restored_manifest.is_none() && !cold_targets.is_empty() && open_policy == OpenFilesIn::NewWindow;
    let focus_win = if defer_home_for_new_window {
        None
    } else {
        open_startup_windows(
            restored_manifest,
            cx,
            |saved, focus, cx| {
                let (bounds, display_id) = match saved.bounds {
                    Some(bounds) => match reachable_restore_bounds(bounds, &displays) {
                        Some((bounds, display_id)) => (bounds, Some(display_id)),
                        None => platform::clamp_window_bounds(saved_to_window_rect(bounds), wanted, cx),
                    },
                    None => platform::load_window_bounds(&config_root, wanted, cx),
                };
                let id = window_host::open_window(None, bounds, display_id, focus, live_stats, cx).ok()?;
                restore_window_tabs(id, saved, &library_root, &canon_lib, cx).then_some(id)
            },
            |cx| {
                let (bounds, display_id) = platform::load_window_bounds(&config_root, wanted, cx);
                if let Err(err) = window_host::open_window(
                    Some((Source::Library, None, false)), bounds, display_id, live_stats, live_stats, cx,
                ) {
                    eprintln!("miref: could not open library window: {err}");
                }
            },
        )
    };
    if let Some(focus_win) = focus_win {
        cx.global_mut::<window_host::DesktopWorkspace>()
            .tabs
            .focus(focus_win);
        if let Some(active) = cx
            .global::<window_host::DesktopWorkspace>()
            .tabs
            .window(focus_win)
            .and_then(|w| w.active())
            && let Some(handle) = window_host::DesktopWorkspace::owner(active, cx)
        {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
    }

    // Attach cold-start CLI arguments and OS URL opens in exact order.
    if !cold_targets.is_empty() {
        route_external_targets(cold_targets, cx);
        // Ensure at least one window exists if every cold target failed validation.
        if cx.global::<window_host::DesktopWorkspace>().tabs.is_empty() {
            let (bounds, display_id) = platform::load_window_bounds(&config_root, wanted, cx);
            let _ = window_host::open_window(
                Some((Source::Library, None, false)), bounds, display_id, live_stats, live_stats, cx,
            );
        }
    } else {
        let auto_open = crate::store::setting_bool(&config_root, "autoOpenLastScene").unwrap_or(false);
        if should_auto_open_last_scene(auto_open, ctrl_bypass, false, focus_win.is_some()) {
            match resolve_last_scene_board(&library_root, &node_id) {
                Ok(Some(board_id)) => {
                    let target_window = ensure_target_window(cx);
                    if let Some(win) = target_window {
                        route_single_intent(
                            None,
                            Some(win),
                            OpenIntent {
                                source: OpenSource::Board(board_id),
                                disposition: OpenDisposition::Default,
                            },
                            None,
                            true,
                            cx,
                        );
                    }
                }
                Ok(None) => {}
                Err(warn) => {
                    crate::log_sink::write(&format!("warn: autoOpenLastScene: {warn}"));
                    eprintln!("miref: auto-open last scene skipped: {warn}");
                }
            }
        }
    }

    start_idle_hydration(cx);
}

fn open_startup_windows<C>(
    manifest: Option<WorkspaceManifest>,
    cx: &mut C,
    mut open_restored: impl FnMut(WindowManifest, bool, &mut C) -> Option<WindowId>,
    open_library: impl FnOnce(&mut C),
) -> Option<WindowId> {
    let mut last = None;
    let mut focused = None;
    if let Some(manifest) = manifest {
        for (index, window) in manifest.windows.into_iter().enumerate() {
            let focus = index == manifest.focused_window;
            if let Some(id) = open_restored(window, focus, cx) {
                last = Some(id);
                if focus {
                    focused = Some(id);
                }
            }
        }
    }
    if last.is_none() {
        open_library(cx);
    }
    focused.or(last)
}

fn restore_window_tabs(
    id: WindowId,
    saved: WindowManifest,
    library_root: &Path,
    canonical_root: &Path,
    cx: &mut App,
) -> bool {
    let mut tabs = Vec::with_capacity(saved.tabs.len());
    for board_id in saved.tabs {
        let title = restore::cached_board_title(library_root, &board_id);
        let slot = TabSlot::Lazy { board: BoardKey::new(canonical_root, board_id), title };
        let ws = cx.global_mut::<window_host::DesktopWorkspace>();
        tabs.push(ws.tabs.add_tab(id, slot).ok());
    }

    // Try the saved active tab first, falling forward if a board can no longer be opened.
    let start = saved.active_tab.min(tabs.len().saturating_sub(1));
    let candidates = tabs[start..].iter().chain(&tabs[..start]).flatten();
    for &tab in candidates {
        if hydrate_tab_now(id, tab, true, cx) {
            window_host::activate(id, tab, cx);
            return true;
        }
    }
    window_host::close_empty_window(id, cx);
    false
}

/// Immediately hydrate `tab` if it is currently `TabSlot::Lazy`, mounting it if active.
pub(crate) fn hydrate_tab_if_lazy(window: WindowId, tab: TabId, cx: &mut App) -> bool {
    let is_lazy = cx
        .try_global::<window_host::DesktopWorkspace>()
        .and_then(|ws| ws.tabs.tab(tab))
        .is_some_and(|t| t.slot().is_lazy());
    if !is_lazy {
        return false;
    }
    if hydrate_tab_now(window, tab, true, cx) {
        let is_active = cx
            .global::<window_host::DesktopWorkspace>()
            .tabs
            .window(window)
            .is_some_and(|w| w.active() == Some(tab));
        if is_active {
            window_host::activate(window, tab, cx);
        }
        true
    } else {
        // Hydrate skipped/removed a dead lazy tab; refresh the active survivor if any.
        if let Some(next_active) = cx
            .global::<window_host::DesktopWorkspace>()
            .tabs
            .window(window)
            .and_then(|w| w.active())
        {
            window_host::activate(window, next_active, cx);
        }
        false
    }
}

/// Check every window's active tab and immediately hydrate any `TabSlot::Lazy` tab that was just
/// selected (e.g., via `Ctrl+Tab` or clicking an unhydrated tab in the strip).
pub(crate) fn hydrate_active_lazy_tabs(cx: &mut App) {
    let active_lazy: Vec<(WindowId, TabId)> = {
        let Some(ws) = cx.try_global::<window_host::DesktopWorkspace>() else {
            return;
        };
        ws.tabs
            .windows()
            .iter()
            .filter_map(|win| {
                let active = win.active()?;
                win.tab(active)
                    .filter(|tab| tab.slot().is_lazy())
                    .map(|_| (win.id(), active))
            })
            .collect()
    };
    for (win_id, tab_id) in active_lazy {
        let _ = hydrate_tab_if_lazy(win_id, tab_id, cx);
    }
}

/// Start the background idle loop that hydrates remaining `TabSlot::Lazy` tabs one by one.
pub(crate) fn start_idle_hydration(cx: &mut App) {
    let has_lazy = cx
        .try_global::<window_host::DesktopWorkspace>()
        .is_some_and(|ws| ws.tabs.has_lazy_tabs());
    if !has_lazy {
        return;
    }
    let already_running = cx
        .try_global::<OpenRouter>()
        .is_some_and(|r| r.hydration_running);
    if already_running {
        return;
    }
    with_router_mut(cx, |router| {
        router.hydration_running = true;
    });
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(IDLE_HYDRATE_INTERVAL).await;
        let keep_going = cx.update(|cx| {
            let next = cx
                .try_global::<window_host::DesktopWorkspace>()
                .and_then(|ws| ws.tabs.next_lazy_tab());
            let Some((win_id, tab_id, _)) = next else {
                with_router_mut(cx, |router| {
                    router.hydration_running = false;
                });
                return false;
            };
            let _ = hydrate_tab_now(win_id, tab_id, false, cx);
            let more = cx
                .try_global::<window_host::DesktopWorkspace>()
                .is_some_and(|ws| ws.tabs.has_lazy_tabs());
            if !more {
                with_router_mut(cx, |router| {
                    router.hydration_running = false;
                });
            }
            more
        });
        if !keep_going {
            break;
        }
    })
    .detach();
}

/// Hydrate one `TabSlot::Lazy` tab in `win_id`. When `for_active` is false (background idle
/// hydration), the session opens off-canvas without activating or touching the window's renderer.
/// Any skipped or failed lazy tab is closed via `window_host::close_tab` so removing the last tab
/// in a window tears down its native OS window cleanly instead of leaving a zombie blank window.
fn hydrate_tab_now(win_id: WindowId, tab: TabId, for_active: bool, cx: &mut App) -> bool {
    let (config_root, library_root_lock, _, _) = window_host::DesktopWorkspace::roots(cx);
    let library_root = library_root_lock.read().unwrap().clone();
    let (machine, pid, now_ms, node_id) = device_snapshot(&config_root);

    let decision = {
        let ws = cx.global::<window_host::DesktopWorkspace>();
        inspect_lazy_tab_hydration(&ws.tabs, tab, &library_root, &machine, pid, now_ms, &node_id)
    };
    let board = match decision {
        Some(LazyHydrationDecision::Hydrate { board, .. }) => board,
        Some(LazyHydrationDecision::Skip { .. }) => {
            window_host::close_tab(win_id, tab, cx);
            return false;
        }
        None => return false,
    };

    let Some(handle) = window_host::DesktopWorkspace::owner(tab, cx) else {
        window_host::close_tab(win_id, tab, cx);
        return false;
    };
    let live_stats = cx.try_global::<OpenRouter>().is_some_and(|r| r.live_stats);
    let session_id = cx.global_mut::<window_host::DesktopWorkspace>().tabs.new_session();

    let hydrated = handle.update(cx, |_, window, cx| {
        let view = cx.new(|cx| Studio::new(tab, session_id, None, false, live_stats, window, cx));
        reinstall_window_drag(win_id, window, cx);
        apply_cached_auth(&view, cx);
        let opened = view.update(cx, |studio, cx| {
            studio.sync_theme(cx);
            if for_active {
                window_host::texture_budget_changed(studio.core.texture_budget_bytes(), cx);
            }
            let outcome = studio.dispatch_open_source(
                OpenSource::Board(board.board.clone()),
                window,
                cx,
            );
            outcome.board_id.as_deref() == Some(board.board.as_str())
        });
        // Publish the live session before GPUI flushes workspace observers for this update.
        if opened {
            let tabs = &mut cx.global_mut::<window_host::DesktopWorkspace>().tabs;
            if tabs.hydrate(tab, session_id, view.clone()).is_ok() {
                if for_active {
                    let _ = tabs.set_active(win_id, tab);
                }
                return true;
            }
        }
        view.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
        false
    }).unwrap_or(false);

    if !hydrated {
        window_host::close_tab(win_id, tab, cx);
    }
    hydrated
}

/// Focus a tab location across windows, hydrating immediately if lazy.
pub(crate) fn focus_location(location: TabLocation, cx: &mut App) {
    focus_location_with_activate(location, true, cx);
}

fn focus_location_with_activate(location: TabLocation, activate_window: bool, cx: &mut App) {
    let Some(current) = cx
        .try_global::<window_host::DesktopWorkspace>()
        .and_then(|ws| ws.tabs.locate(location.tab))
    else {
        return;
    };
    let _ = hydrate_tab_if_lazy(current.window, current.tab, cx);
    window_host::activate(current.window, current.tab, cx);
    if activate_window {
        cx.global_mut::<window_host::DesktopWorkspace>()
            .tabs
            .focus(current.window);
        if let Some(handle) = window_host::DesktopWorkspace::owner(current.tab, cx) {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
    }
}

/// Notify the grant re-entry tracker whenever a tab exits `waiting_for_access()`.
/// Choosing "Keep waiting in background" (`kept_waiting_in_background == true`) dismisses the
/// tracker without bouncing focus back to the invoking tab.
pub(crate) fn note_grant_transition(
    tab: TabId,
    was_waiting: bool,
    now_waiting: bool,
    now_visible: bool,
    kept_waiting_in_background: bool,
    cx: &mut App,
) {
    if !was_waiting || now_waiting {
        return;
    }
    if kept_waiting_in_background {
        with_router_mut(cx, |router| router.grant_returns.dismiss(tab));
        return;
    }
    let return_to = with_router_mut(cx, |router| router.grant_returns.finish(tab, now_visible)).flatten();
    if let Some(return_to) = return_to {
        cx.defer(move |cx| focus_location(return_to, cx));
    }
}

fn push_error_on_tab(tab: Option<TabId>, fallback_window: Option<WindowId>, msg: String, cx: &mut App) {
    let view = tab
        .and_then(|t| {
            let ws = cx.try_global::<window_host::DesktopWorkspace>()?;
            ws.tabs
                .tab(t)
                .and_then(|tab| tab.slot().handle().cloned())
                .or_else(|| {
                    let loc = ws.tabs.locate(t)?;
                    window_host::DesktopWorkspace::active_view(loc.window, cx)
                })
        })
        .or_else(|| {
            fallback_window.and_then(|w| window_host::DesktopWorkspace::active_view(w, cx))
        })
        .or_else(|| {
            window_host::DesktopWorkspace::focused_window(cx)
                .and_then(|w| window_host::DesktopWorkspace::active_view(w, cx))
        });
    if let Some(view) = view {
        view.update(cx, |studio, cx| studio.set_error(msg, cx));
    }
}

fn ensure_target_window(cx: &mut App) -> Option<WindowId> {
    if let Some(id) = window_host::DesktopWorkspace::focused_window(cx)
        .or_else(|| cx.try_global::<window_host::DesktopWorkspace>()?.tabs.focused_window())
    {
        return Some(id);
    }
    let bounds = Bounds::centered(
        None,
        size(px(theme::WINDOW_DEFAULT_W), px(theme::WINDOW_DEFAULT_H)),
        cx,
    );
    let live_stats = cx.try_global::<OpenRouter>().is_some_and(|r| r.live_stats);
    window_host::open_window(
        Some((Source::Library, None, false)),
        WindowBounds::Windowed(bounds),
        None,
        true,
        live_stats,
        cx,
    )
    .ok()
}

fn window_handle_for(win_id: WindowId, cx: &App) -> Option<gpui_kit::AnyWindowHandle> {
    let ws = cx.try_global::<window_host::DesktopWorkspace>()?;
    let win = ws.tabs.window(win_id)?;
    let tab = win.active().or_else(|| win.tabs().first().map(|t| t.id()))?;
    window_host::DesktopWorkspace::owner(tab, cx)
}

/// Route one or more [`OpenIntent`]s emitted by `invoking_tab` in exact emission order.
pub(crate) fn route_open_intents(invoking_tab: TabId, intents: Vec<OpenIntent>, cx: &mut App) {
    route_open_intents_with_focus(invoking_tab, intents, true, cx);
}

/// Route [`OpenIntent`]s while honouring `activate_window` (false for external drops when `focusOnDrop = false`).
pub(crate) fn route_open_intents_with_focus(
    invoking_tab: TabId,
    intents: Vec<OpenIntent>,
    activate_window: bool,
    cx: &mut App,
) {
    for intent in intents {
        route_single_intent(Some(invoking_tab), None, intent, None, activate_window, cx);
    }
}

fn resolve_target_window_for_policy(
    policy: OpenFilesIn,
    focused: Option<WindowId>,
    cx: &mut App,
) -> Option<WindowId> {
    let choice = {
        let ws = cx.try_global::<window_host::DesktopWorkspace>()?;
        let focused = focused.or_else(|| window_host::DesktopWorkspace::focused_window(cx));
        choose_target_window(policy, &ws.tabs, focused)
    };
    match choice {
        TargetWindowChoice::Existing(id) => Some(id),
        TargetWindowChoice::NewWindow { origin } => {
            let live_stats = cx.try_global::<OpenRouter>().is_some_and(|r| r.live_stats);
            window_host::open_new_window_for_routing(origin, live_stats, cx)
                .ok()
                .or_else(|| ensure_target_window(cx))
        }
    }
}

fn route_single_intent(
    invoking_tab: Option<TabId>,
    explicit_window: Option<WindowId>,
    intent: OpenIntent,
    origin_path: Option<PathBuf>,
    activate_window: bool,
    cx: &mut App,
) {
    let invoking_window = invoking_tab.and_then(|tab| {
        cx.try_global::<window_host::DesktopWorkspace>()?
            .tabs
            .locate(tab)
            .map(|loc| loc.window)
    });
    let fallback_window = explicit_window
        .or(invoking_window)
        .or_else(|| ensure_target_window(cx));
    let Some(fallback_window) = fallback_window else {
        return;
    };

    let (config_root, library_root_lock, _, _) = window_host::DesktopWorkspace::roots(cx);
    let library_root = library_root_lock.read().unwrap().clone();
    let (_, _, _, node_id) = device_snapshot(&config_root);
    let seq = with_router_mut(cx, OpenRouter::next_seq).unwrap_or(1);

    let validated = match validate_open_source(&library_root, &node_id, &intent.source, seq) {
        Ok(v) => v,
        Err(err) => {
            push_error_on_tab(invoking_tab, Some(fallback_window), err, cx);
            return;
        }
    };
    let is_board_file = matches!(intent.source, OpenSource::BoardFile { .. });
    let effective_source = validated.rewritten_source.unwrap_or(intent.source);
    let resolved_origin = resolve_origin_path(&effective_source, origin_path);

    let already_open = cx
        .try_global::<window_host::DesktopWorkspace>()
        .is_some_and(|ws| match &validated.key {
            OpenKey::Board(board) => ws.tabs.tab_for_board(board).is_some(),
            OpenKey::Source(_) => ws.tabs.reservation_for_key(&validated.key).is_some(),
        });
    let mut effective_invoking = invoking_tab;
    let target_window = if explicit_window.is_none() && is_board_file && !already_open {
        let policy = OpenFilesIn::from_setting(
            crate::store::setting_text(&config_root, "openFilesIn").as_deref(),
        );
        if policy == OpenFilesIn::CurrentWindow {
            fallback_window
        } else if let Some(chosen) = resolve_target_window_for_policy(policy, invoking_window, cx) {
            if Some(chosen) != invoking_window {
                effective_invoking = None;
            }
            chosen
        } else {
            fallback_window
        }
    } else {
        fallback_window
    };

    let plan = {
        let ws = cx.global_mut::<window_host::DesktopWorkspace>();
        plan_open(
            &mut ws.tabs,
            target_window,
            effective_invoking,
            validated.key,
            intent.disposition,
            validated.title,
            validated.is_link,
        )
    };
    let Ok(plan) = plan else {
        return;
    };

    execute_plan(
        plan,
        effective_source,
        resolved_origin,
        validated.resolved_board,
        validated.board_exists_locally,
        effective_invoking,
        target_window,
        activate_window,
        cx,
    );
}

fn execute_plan(
    plan: OpenPlan,
    source: OpenSource,
    origin_path: Option<PathBuf>,
    resolved_board: Option<String>,
    board_exists_locally: bool,
    invoking_tab: Option<TabId>,
    target_window: WindowId,
    activate_window: bool,
    cx: &mut App,
) {
    match plan {
        OpenPlan::FocusExisting { existing, route_link, return_on_reject } => {
            if route_link {
                route_link_onto_existing(existing, source, resolved_board, return_on_reject, cx);
            } else {
                focus_location_with_activate(existing, activate_window, cx);
            }
        }
        OpenPlan::ReuseHome { tab, reservation } => {
            execute_reuse_home(tab, reservation, source, origin_path, invoking_tab, target_window, activate_window, cx);
        }
        OpenPlan::StageReplace { tab, reservation } => {
            execute_stage_replace(tab, reservation, source, origin_path, resolved_board, board_exists_locally, activate_window, cx);
        }
        OpenPlan::NewTab { location, reservation } => {
            execute_new_tab(location, reservation, source, origin_path, resolved_board, invoking_tab, activate_window, cx);
        }
    }
}

/// Route a fresh `OpenSource::Link` onto an already-open (live or lazy) tab without showing
/// protected pixels while waiting, and return focus to `return_on_reject` on rejection/cancel.
fn route_link_onto_existing(
    existing: TabLocation,
    source: OpenSource,
    resolved_board: Option<String>,
    return_on_reject: Option<TabLocation>,
    cx: &mut App,
) {
    let Some(loc) = cx
        .try_global::<window_host::DesktopWorkspace>()
        .and_then(|ws| ws.tabs.locate(existing.tab))
    else {
        return;
    };

    // If the existing tab is still lazily restored, hydrate it directly via `OpenSource::Link` so
    // an unadmitted/revoked board enters `waiting_for_access()` before `mount` ever paints pixels.
    let is_lazy = cx
        .global::<window_host::DesktopWorkspace>()
        .tabs
        .tab(loc.tab)
        .is_some_and(|t| t.slot().is_lazy());
    if is_lazy {
        let Some(handle) = window_host::DesktopWorkspace::owner(loc.tab, cx) else {
            return;
        };
        let live_stats = cx.try_global::<OpenRouter>().is_some_and(|r| r.live_stats);
        let session_id = cx.global_mut::<window_host::DesktopWorkspace>().tabs.new_session();
        let Ok((view, outcome)) = handle.update(cx, |_, window, cx| {
            let view = cx.new(|cx| Studio::new(loc.tab, session_id, None, false, live_stats, window, cx));
            reinstall_window_drag(loc.window, window, cx);
            apply_cached_auth(&view, cx);
            let outcome = view.update(cx, |studio, cx| {
                studio.sync_theme(cx);
                studio.dispatch_open_source(source.clone(), window, cx)
            });
            (view, outcome)
        }) else {
            return;
        };
        let eval = classify_open_outcome(&outcome, resolved_board);
        let pending_auth = match eval {
            OpenEvaluation::Accepted { pending_auth, .. } => pending_auth,
            OpenEvaluation::Failed { error } => {
                view.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
                if let Some(ret) = return_on_reject {
                    focus_location(ret, cx);
                    push_error_on_tab(Some(ret.tab), Some(ret.window), error, cx);
                } else {
                    push_error_on_tab(None, Some(loc.window), error, cx);
                }
                return;
            }
        };
        if cx
            .global_mut::<window_host::DesktopWorkspace>()
            .tabs
            .hydrate(loc.tab, session_id, view.clone())
            .is_err()
        {
            view.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
            return;
        }
        if (outcome.waiting_for_access || pending_auth)
            && let Some(ret) = return_on_reject
        {
            with_router_mut(cx, |router| {
                router.grant_returns.record(loc.tab, ret);
            });
        }
        focus_location(loc, cx);
        return;
    }

    // Live tab: dispatch `ExecuteOpen(Link)` BEFORE focusing so an unauthenticated/pending tab
    // enters `waiting_for_access()` before `mount` can paint protected pixels, and an immediate
    // rejection never flashes focus away from `return_on_reject`.
    let view = cx
        .global::<window_host::DesktopWorkspace>()
        .tabs
        .tab(loc.tab)
        .and_then(|t| t.slot().handle().cloned());
    let Some(view) = view else {
        return;
    };
    let Some(handle) = window_host::DesktopWorkspace::owner(loc.tab, cx) else {
        return;
    };
    let result = handle.update(cx, |_, window, cx| {
        view.update(cx, |studio, cx| {
            let outcome = studio.dispatch_open_source(source, window, cx);
            (
                outcome.waiting_for_access || outcome.auth_requested,
                studio.core.board_visible(),
            )
        })
    });
    match result {
        Ok((true, _)) => {
            if let Some(ret) = return_on_reject {
                with_router_mut(cx, |router| {
                    router.grant_returns.record(loc.tab, ret);
                });
            }
            focus_location(loc, cx);
        }
        Ok((false, true)) => {
            with_router_mut(cx, |r| {
                let _ = r.grant_returns.finish(loc.tab, true);
            });
            focus_location(loc, cx);
        }
        Ok((false, false)) => {
            if let Some(ret) = return_on_reject {
                focus_location(ret, cx);
            }
        }
        Err(_) => {}
    }
}

fn execute_reuse_home(
    home_tab: TabId,
    reservation: Reservation,
    source: OpenSource,
    origin_path: Option<PathBuf>,
    invoking_tab: Option<TabId>,
    target_window: WindowId,
    activate_window: bool,
    cx: &mut App,
) {
    // Release the `ReplaceTab` reservation right before dispatching on the Home `Studio` itself,
    // because `Studio::record_board_identity` transitions `home_tab` from `TabSlot::Home` to
    // `TabSlot::Live` (and cleans up `ws.home`).
    let _ = cx
        .global_mut::<window_host::DesktopWorkspace>()
        .tabs
        .cancel(reservation);
    let Some(loc) = cx
        .try_global::<window_host::DesktopWorkspace>()
        .and_then(|ws| ws.tabs.locate(home_tab))
    else {
        return;
    };
    // Ensure `home_tab` is the active tab of its window (an earlier sibling in an OS batch may
    // have settled and activated first) before looking up `active_view`.
    window_host::activate(loc.window, home_tab, cx);
    let Some(handle) = window_host::DesktopWorkspace::owner(home_tab, cx) else {
        return;
    };
    let Some(view) = window_host::DesktopWorkspace::active_view(loc.window, cx) else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        view.update(cx, |studio, cx| {
            studio.begin_external_pur_open(origin_path);
            let _ = studio.dispatch_event(Event::ExecuteOpen(source), window, cx);
        });
        if activate_window {
            window.activate_window();
        }
    });
    let _ = (invoking_tab, target_window);
}

fn execute_stage_replace(
    target_tab: TabId,
    reservation: Reservation,
    source: OpenSource,
    origin_path: Option<PathBuf>,
    resolved_board: Option<String>,
    board_exists_locally: bool,
    activate_window: bool,
    cx: &mut App,
) {
    let Some(loc) = cx
        .try_global::<window_host::DesktopWorkspace>()
        .and_then(|ws| ws.tabs.locate(target_tab))
    else {
        let _ = cx.global_mut::<window_host::DesktopWorkspace>().tabs.cancel(reservation);
        return;
    };
    let Some(current_view) = cx
        .global::<window_host::DesktopWorkspace>()
        .tabs
        .tab(target_tab)
        .and_then(|t| t.slot().handle().cloned())
    else {
        let _ = cx.global_mut::<window_host::DesktopWorkspace>().tabs.cancel(reservation);
        return;
    };
    let Some(handle) = window_host::DesktopWorkspace::owner(target_tab, cx) else {
        let _ = cx.global_mut::<window_host::DesktopWorkspace>().tabs.cancel(reservation);
        return;
    };

    // Step 1: save preflight on the outgoing live board before replacing anything.
    let saved = handle
        .update(cx, |_, window, cx| {
            current_view.update(cx, |studio, cx| studio.preflight_close(window, cx))
        })
        .unwrap_or(false);
    if !saved {
        let _ = cx
            .global_mut::<window_host::DesktopWorkspace>()
            .tabs
            .cancel(reservation);
        return;
    }

    // Step 2: stage a fresh `Studio` session for the replacement candidate off-canvas.
    let live_stats = cx.try_global::<OpenRouter>().is_some_and(|r| r.live_stats);
    let (_, library_root_lock, _, _) = window_host::DesktopWorkspace::roots(cx);
    let canon_lib = canonical_library_root(&library_root_lock.read().unwrap());
    let new_session = cx.global_mut::<window_host::DesktopWorkspace>().tabs.new_session();

    let is_board_file = matches!(source, OpenSource::BoardFile { .. });
    if is_board_file && !board_exists_locally {
        // Async `.pur`/`.mir` import whose `boards/<id>/doc.loro` is not yet on disk: run on the
        // preflighted current Studio so cancelling the import modal keeps the original board intact.
        let _ = cx
            .global_mut::<window_host::DesktopWorkspace>()
            .tabs
            .cancel(reservation);
        let _ = handle.update(cx, |_, window, cx| {
            current_view.update(cx, |studio, cx| {
                studio.begin_external_pur_open(origin_path);
                let _ = studio.dispatch_event(Event::ExecuteOpen(source), window, cx);
            });
        });
        return;
    }

    let staged = handle.update(cx, |_, window, cx| {
        let candidate = cx.new(|cx| {
            Studio::new(target_tab, new_session, None, false, live_stats, window, cx)
        });
        reinstall_window_drag(loc.window, window, cx);
        apply_cached_auth(&candidate, cx);
        let outcome = candidate.update(cx, |studio, cx| {
            studio.sync_theme(cx);
            studio.begin_external_pur_open(origin_path);
            studio.dispatch_open_source(source, window, cx)
        });
        (candidate, outcome)
    });

    let Ok((candidate, outcome)) = staged else {
        let _ = cx.global_mut::<window_host::DesktopWorkspace>().tabs.cancel(reservation);
        return;
    };
    let board_id = match classify_open_outcome(&outcome, resolved_board) {
        OpenEvaluation::Accepted { board_id, .. } => board_id,
        OpenEvaluation::Failed { error } => {
            candidate.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
            let _ = cx.global_mut::<window_host::DesktopWorkspace>().tabs.cancel(reservation);
            push_error_on_tab(Some(target_tab), Some(loc.window), error, cx);
            return;
        }
    };
    let slot = TabSlot::Live {
        board: BoardKey::new(canon_lib, board_id),
        session: new_session,
        handle: candidate.clone(),
    };
    let outcome = {
        let ws = cx.global_mut::<window_host::DesktopWorkspace>();
        commit_replace(&mut ws.tabs, reservation, slot)
    };
    match outcome {
        CommitOutcome::Settled { location, replaced } => {
            window_host::activate(location.window, location.tab, cx);
            if let Some(TabSlot::Live { handle: old_view, .. }) = replaced {
                old_view.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
            }
        }
        CommitOutcome::RaceRolledBack { existing } => {
            candidate.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
            focus_location_with_activate(existing, activate_window, cx);
        }
        CommitOutcome::Aborted => {
            candidate.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
        }
    }
}

fn execute_new_tab(
    location: TabLocation,
    reservation: Reservation,
    source: OpenSource,
    origin_path: Option<PathBuf>,
    resolved_board: Option<String>,
    invoking_tab: Option<TabId>,
    activate_window: bool,
    cx: &mut App,
) {
    let Some(handle) = window_handle_for(location.window, cx) else {
        let _ = cx.global_mut::<window_host::DesktopWorkspace>().tabs.cancel(reservation);
        return;
    };
    let live_stats = cx.try_global::<OpenRouter>().is_some_and(|r| r.live_stats);
    let (_, library_root_lock, _, _) = window_host::DesktopWorkspace::roots(cx);
    let canon_lib = canonical_library_root(&library_root_lock.read().unwrap());
    let session_id = cx.global_mut::<window_host::DesktopWorkspace>().tabs.new_session();

    let created = handle.update(cx, |_, window, cx| {
        let view = cx.new(|cx| Studio::new(location.tab, session_id, None, false, live_stats, window, cx));
        reinstall_window_drag(location.window, window, cx);
        apply_cached_auth(&view, cx);
        let outcome = view.update(cx, |studio, cx| {
            studio.sync_theme(cx);
            studio.begin_external_pur_open(origin_path);
            studio.dispatch_open_source(source, window, cx)
        });
        (view, outcome)
    });

    let Ok((view, outcome)) = created else {
        let _ = cx.global_mut::<window_host::DesktopWorkspace>().tabs.cancel(reservation);
        return;
    };
    let board_id = match classify_open_outcome(&outcome, resolved_board) {
        OpenEvaluation::Accepted { board_id, .. } => board_id,
        OpenEvaluation::Failed { error } => {
            view.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
            let _ = cx.global_mut::<window_host::DesktopWorkspace>().tabs.cancel(reservation);
            push_error_on_tab(invoking_tab, Some(location.window), error, cx);
            return;
        }
    };

    let slot = TabSlot::Live {
        board: BoardKey::new(canon_lib, board_id),
        session: session_id,
        handle: view.clone(),
    };
    let outcome = {
        let ws = cx.global_mut::<window_host::DesktopWorkspace>();
        commit_new_tab(&mut ws.tabs, reservation, slot)
    };
    match outcome {
        CommitOutcome::Settled { location, .. } => {
            window_host::activate(location.window, location.tab, cx);
            if activate_window
                && let Some(handle) = window_host::DesktopWorkspace::owner(location.tab, cx)
            {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
        }
        CommitOutcome::RaceRolledBack { existing } => {
            view.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
            focus_location_with_activate(existing, activate_window, cx);
        }
        CommitOutcome::Aborted => {
            view.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
        }
    }
}

/// Route a batch of OS `on_open_urls` onto the focused window while preserving batch order.
pub(crate) fn route_external_urls(urls: Vec<String>, cx: &mut App) {
    let targets = parse_url_targets(&urls);
    if !targets.is_empty() {
        route_external_targets(targets, cx);
    }
}

/// Route a batch of Windows Explorer warm-activation targets (raw file paths and `miref://`/HTTPS
/// links forwarded over the SID-scoped pipe) onto the focused window in exact batch order.
#[allow(dead_code)] // Called from Windows warm-activation wake loop once `platform/mod.rs` re-exports `platform::windows`.
pub(crate) fn route_warm_activations(targets: Vec<String>, cx: &mut App) {
    let parsed = parse_warm_activation_targets(&targets);
    if !parsed.is_empty() {
        route_external_targets(parsed, cx);
    }
}

/// Bring the running instance to the front for a plain second launch (no file, no link)
/// or an OS notification click.
///
/// Focuses the last window, or opens one when every window was closed, restores it if minimized,
/// and returns that window's id.
pub(crate) fn activate_running_instance(cx: &mut App) -> Option<WindowId> {
    let window = ensure_target_window(cx)?;
    cx.global_mut::<window_host::DesktopWorkspace>().tabs.focus(window);
    let _ = window_host::update_host(window, cx, |_, window, _| window.activate_window());
    cx.activate(true);
    Some(window)
}

/// Route a batch of [`ExternalTarget`]s according to `openFilesIn` (`#135`),
/// reserving every tab slot synchronously in exact input order before async file reads run.
pub(crate) fn route_external_targets(targets: Vec<ExternalTarget>, cx: &mut App) {
    if targets.is_empty() {
        return;
    }
    let (config_root, library_root_lock, _, _) = window_host::DesktopWorkspace::roots(cx);
    let library_root = library_root_lock.read().unwrap().clone();
    let canon_lib = canonical_library_root(&library_root);
    let (_, _, _, node_id) = device_snapshot(&config_root);
    let policy = OpenFilesIn::from_setting(
        crate::store::setting_text(&config_root, "openFilesIn").as_deref(),
    );

    enum PreparedExternal {
        Ready {
            key: OpenKey,
            title: Option<String>,
            is_link: bool,
            source: OpenSource,
            resolved_board: Option<String>,
        },
        AsyncFile {
            key: OpenKey,
            title: Option<String>,
            path: PathBuf,
        },
    }

    let mut prepared = Vec::with_capacity(targets.len());
    for target in targets {
        match target {
            ExternalTarget::BoardId(id) => {
                let seq = with_router_mut(cx, OpenRouter::next_seq).unwrap_or(1);
                let src = OpenSource::Board(id);
                match validate_open_source(&library_root, &node_id, &src, seq) {
                    Ok(v) => prepared.push(PreparedExternal::Ready {
                        key: v.key,
                        title: v.title,
                        is_link: v.is_link,
                        source: v.rewritten_source.unwrap_or(src),
                        resolved_board: v.resolved_board,
                    }),
                    Err(err) => push_error_on_tab(None, window_host::DesktopWorkspace::focused_window(cx), err, cx),
                }
            }
            ExternalTarget::Link(link) => {
                let seq = with_router_mut(cx, OpenRouter::next_seq).unwrap_or(1);
                let src = OpenSource::Link(link);
                match validate_open_source(&library_root, &node_id, &src, seq) {
                    Ok(v) => prepared.push(PreparedExternal::Ready {
                        key: v.key,
                        title: v.title,
                        is_link: true,
                        source: src,
                        resolved_board: v.resolved_board,
                    }),
                    Err(err) => push_error_on_tab(None, window_host::DesktopWorkspace::focused_window(cx), err, cx),
                }
            }
            ExternalTarget::File(path) => {
                let title = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let key = canonical_file_source_key(&path);
                prepared.push(PreparedExternal::AsyncFile { key, title, path });
            }
        }
    }

    if prepared.is_empty() {
        return;
    }

    // Reserve every target synchronously in input order so async file reads never reorder tabs.
    let batch_keys: Vec<(OpenKey, Option<String>, bool)> = prepared
        .iter()
        .map(|item| match item {
            PreparedExternal::Ready { key, title, is_link, .. } => {
                (key.clone(), title.clone(), *is_link)
            }
            PreparedExternal::AsyncFile { key, title, .. } => (key.clone(), title.clone(), false),
        })
        .collect();

    // Avoid spawning an empty new window when every target in the batch is already open.
    let all_existing = cx.try_global::<window_host::DesktopWorkspace>().is_some_and(|ws| {
        batch_keys.iter().all(|(key, _, _)| match key {
            OpenKey::Board(board) => ws.tabs.tab_for_board(board).is_some(),
            OpenKey::Source(_) => ws.tabs.reservation_for_key(key).is_some(),
        })
    });
    let target_window = if all_existing {
        ensure_target_window(cx)
    } else {
        resolve_target_window_for_policy(policy, None, cx)
    };
    let Some(target_window) = target_window else {
        return;
    };

    let plans = {
        let ws = cx.global_mut::<window_host::DesktopWorkspace>();
        match plan_external_batch(&mut ws.tabs, target_window, &batch_keys) {
            Ok(plans) => plans,
            Err(_) => return,
        }
    };

    for (item, plan) in prepared.into_iter().zip(plans.into_iter()) {
        match item {
            PreparedExternal::Ready { source, resolved_board, .. } => {
                let exists_locally = matches!(source, OpenSource::Board(_));
                execute_plan(plan, source, None, resolved_board, exists_locally, None, target_window, true, cx);
            }
            PreparedExternal::AsyncFile { path, .. } => {
                spawn_external_file_open(
                    plan,
                    path,
                    target_window,
                    canon_lib.clone(),
                    cx,
                );
            }
        }
    }
    cx.activate(true);
}

fn spawn_external_file_open(
    plan: OpenPlan,
    path: PathBuf,
    target_window: WindowId,
    _canon_lib: PathBuf,
    cx: &mut App,
) {
    let (reservation, reuse_home, new_location) = match plan {
        OpenPlan::FocusExisting { existing, .. } => {
            focus_location(existing, cx);
            return;
        }
        OpenPlan::ReuseHome { tab, reservation } => (reservation, Some(tab), None),
        OpenPlan::StageReplace { tab, reservation } => (reservation, Some(tab), None),
        OpenPlan::NewTab { location, reservation } => (reservation, None, Some(location)),
    };

    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let origin_path = is_pur_path(&path).then(|| path.clone());

    cx.spawn(async move |cx| {
        let read_result: Result<Vec<u8>, String> = cx
            .background_executor()
            .spawn(async move {
                let meta = std::fs::metadata(&path).map_err(|err| {
                    trf("Could not read file: {error}", &[("error", &err.to_string())])
                })?;
                if meta.len() > MAX_FILE_BYTES {
                    let mb = (MAX_FILE_BYTES / 1024 / 1024).to_string();
                    return Err(trf("This file is too large to import (max {mb} MB).", &[("mb", &mb)]));
                }
                std::fs::read(&path).map_err(|err| {
                    trf("Could not read file: {error}", &[("error", &err.to_string())])
                })
            })
            .await;

        cx.update(|cx| {
            let bytes = match read_result {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = cx
                        .global_mut::<window_host::DesktopWorkspace>()
                        .tabs
                        .cancel(reservation);
                    push_error_on_tab(None, Some(target_window), err, cx);
                    return;
                }
            };
            if let Some(ref origin) = origin_path {
                remember_pur_origin(origin, &bytes);
            }
            let source = OpenSource::BoardFile { name, bytes };
            let (config_root, library_root_lock, _, _) = window_host::DesktopWorkspace::roots(cx);
            let library_root = library_root_lock.read().unwrap().clone();
            let (_, _, _, node_id) = device_snapshot(&config_root);
            let seq = with_router_mut(cx, OpenRouter::next_seq).unwrap_or(1);
            let validated = match validate_open_source(&library_root, &node_id, &source, seq) {
                Ok(v) => v,
                Err(err) => {
                    let _ = cx
                        .global_mut::<window_host::DesktopWorkspace>()
                        .tabs
                        .cancel(reservation);
                    push_error_on_tab(None, Some(target_window), err, cx);
                    return;
                }
            };
            // Check if the resolved board ID is already open in another tab (deduplicate + rollback!).
            if let OpenKey::Board(ref board_key) = validated.key
                && let Some(existing) = cx
                    .global::<window_host::DesktopWorkspace>()
                    .tabs
                    .tab_for_board(board_key)
                && new_location.is_none_or(|loc| existing.tab != loc.tab)
                && reuse_home.is_none_or(|tab| existing.tab != tab)
            {
                let _ = cx
                    .global_mut::<window_host::DesktopWorkspace>()
                    .tabs
                    .cancel(reservation);
                focus_location(existing, cx);
                return;
            }
            if let Some(home_tab) = reuse_home {
                execute_reuse_home(home_tab, reservation, source, origin_path, None, target_window, true, cx);
            } else if let Some(loc) = new_location {
                execute_new_tab(loc, reservation, source, origin_path, validated.resolved_board, None, true, cx);
            }
        });
    })
    .detach();
}

/// Open an owner-window `.mir`/`.pur` file picker with an explicit tab placement disposition
/// (`CurrentTab` or `NewTab`), surfaced from `ui_view.rs`.
pub(crate) fn pick_board_file(
    invoking_tab: TabId,
    disposition: OpenDisposition,
    window: &mut Window,
    cx: &mut App,
) {
    let extensions = vec!["pur".into(), "mir".into()];
    let receiver = platform::open_file_dialog_for_window(Some(window), &extensions, false, None);
    cx.spawn(async move |cx| {
        let Ok(Some(paths)) = receiver.recv().await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let origin_path = is_pur_path(&path).then(|| path.clone());
        let read_result: Result<Vec<u8>, String> = cx
            .background_executor()
            .spawn(async move {
                let meta = std::fs::metadata(&path).map_err(|err| {
                    trf("Could not read file: {error}", &[("error", &err.to_string())])
                })?;
                if meta.len() > MAX_FILE_BYTES {
                    let mb = (MAX_FILE_BYTES / 1024 / 1024).to_string();
                    return Err(trf("This file is too large to import (max {mb} MB).", &[("mb", &mb)]));
                }
                std::fs::read(&path).map_err(|err| {
                    trf("Could not read file: {error}", &[("error", &err.to_string())])
                })
            })
            .await;

        cx.update(|cx| match read_result {
            Ok(bytes) => {
                if let Some(ref origin) = origin_path {
                    remember_pur_origin(origin, &bytes);
                }
                route_single_intent(
                    Some(invoking_tab),
                    None,
                    OpenIntent {
                        source: OpenSource::BoardFile { name, bytes },
                        disposition,
                    },
                    origin_path,
                    true,
                    cx,
                );
            }
            Err(err) => push_error_on_tab(Some(invoking_tab), None, err, cx),
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_real_board(library_root: &Path, id: &str, title: &str) {
        let dir = library_root.join("boards").join(id);
        fs::create_dir_all(&dir).unwrap();
        let editor = ref_editor::Editor::new(id, title).unwrap();
        fs::write(dir.join("doc.loro"), editor.snapshot().unwrap()).unwrap();
        fs::write(
            dir.join("board.json"),
            serde_json::to_vec(&serde_json::json!({ "title": title })).unwrap(),
        )
        .unwrap();
    }

    fn make_stored_mir_zip(board_id: &str, title: &str) -> Vec<u8> {
        let editor = ref_editor::Editor::new(board_id, title).unwrap();
        let doc = editor.snapshot().unwrap();
        let name = b"document.loro";
        let mut zip = Vec::new();
        // Local File Header
        zip.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        zip.extend_from_slice(&20u16.to_le_bytes()); // version needed
        zip.extend_from_slice(&0u16.to_le_bytes()); // flags
        zip.extend_from_slice(&0u16.to_le_bytes()); // method: Stored
        zip.extend_from_slice(&0u16.to_le_bytes()); // time
        zip.extend_from_slice(&0u16.to_le_bytes()); // date
        zip.extend_from_slice(&0u32.to_le_bytes()); // crc32 (unused by peek)
        zip.extend_from_slice(&(doc.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(doc.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // extra len
        zip.extend_from_slice(name);
        zip.extend_from_slice(&doc);

        let cd_offset = zip.len() as u32;
        // Central Directory Header
        zip.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        zip.extend_from_slice(&20u16.to_le_bytes()); // version made by
        zip.extend_from_slice(&20u16.to_le_bytes()); // version needed
        zip.extend_from_slice(&0u16.to_le_bytes()); // flags
        zip.extend_from_slice(&0u16.to_le_bytes()); // method: Stored
        zip.extend_from_slice(&0u16.to_le_bytes()); // time
        zip.extend_from_slice(&0u16.to_le_bytes()); // date
        zip.extend_from_slice(&0u32.to_le_bytes()); // crc32
        zip.extend_from_slice(&(doc.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(doc.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // extra len
        zip.extend_from_slice(&0u16.to_le_bytes()); // comment len
        zip.extend_from_slice(&0u16.to_le_bytes()); // disk start
        zip.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        zip.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        zip.extend_from_slice(&0u32.to_le_bytes()); // LFH offset
        zip.extend_from_slice(name);
        let cd_size = (zip.len() as u32) - cd_offset;

        // End of Central Directory
        zip.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        zip.extend_from_slice(&0u16.to_le_bytes()); // disk
        zip.extend_from_slice(&0u16.to_le_bytes()); // cd disk
        zip.extend_from_slice(&1u16.to_le_bytes()); // entries on disk
        zip.extend_from_slice(&1u16.to_le_bytes()); // total entries
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // comment len
        zip
    }

    #[test]
    fn clean_quit_keeps_both_windows_after_host_teardown() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut ws = Workspace::<()>::new();
        let first = ws.create_window();
        let second = ws.create_window();
        for (window, board) in [(first, "a"), (first, "b"), (second, "c")] {
            make_real_board(root, board, board);
            let key = BoardKey::new(root, board);
            let slot = if board == "a" {
                TabSlot::Lazy { board: key, title: None }
            } else {
                TabSlot::Live { board: key, session: ws.new_session(), handle: () }
            };
            let tab = ws.add_tab(window, slot).unwrap();
            ws.set_active(window, tab).unwrap();
        }
        let staged = WorkspaceManifest::from_workspace(&ws, |_| None);
        let mut snapshots = QuitSnapshots { staged: Some(staged), last_window: None };

        ws.remove_window(first).unwrap();
        snapshots.last_window = Some(WorkspaceManifest::from_workspace(&ws, |_| None));
        ws.remove_window(second).unwrap();
        let final_manifest = snapshots.into_manifest(|| WorkspaceManifest::from_workspace(&ws, |_| None));
        restore::save_clean_quit(root, final_manifest).unwrap();

        let restored = restore::begin_startup(root).unwrap().into_manifest().unwrap();
        assert_eq!(restored.windows.len(), 2);
        assert_eq!(restored.windows[0].tabs, ["a", "b"]);
        assert_eq!(restored.windows[0].active_tab, 1);
        assert_eq!(restored.windows[1].tabs, ["c"]);
        assert_eq!(restored.focused_window, 1);
    }

    #[test]
    fn startup_preserves_second_windows_reachable_saved_bounds() {
        let frame = Bounds::new(point(px(0.), px(0.)), size(px(1728.), px(1117.)));
        let display = RestoreDisplay {
            id: DisplayId::from(1u64),
            frame,
            work_area: Bounds::new(point(px(0.), px(38.)), size(px(1728.), px(1079.))),
        };
        let windows = [("a", 144., 125.), ("b", 589., 279.)]
            .into_iter()
            .map(|(board, x, y)| WindowManifest {
                bounds: Some(SavedBounds {
                    x, y, width: 1440., height: 900., maximized: false,
                }),
                tabs: vec![board.into()],
                active_tab: 0,
            })
            .collect();
        let manifest = WorkspaceManifest {
            version: restore::MANIFEST_VERSION,
            clean_quit: true,
            focused_window: 1,
            windows,
        };
        let mut ws = Workspace::<()>::new();
        let mut chosen = Vec::new();
        open_startup_windows(
            Some(manifest),
            &mut ws,
            |saved, _, ws| {
                chosen.push(reachable_restore_bounds(
                    saved.bounds.unwrap(),
                    std::slice::from_ref(&display),
                ));
                Some(ws.create_window())
            },
            |_| panic!("both windows have restorable tabs"),
        );

        let expected = Bounds::new(point(px(589.), px(279.)), size(px(1440.), px(900.)));
        assert_eq!(chosen[1], Some((WindowBounds::Windowed(expected), display.id)));
    }

    #[test]
    fn startup_opens_library_after_every_lazy_tab_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        make_real_board(root, "removed", "Removed");
        let saved = WorkspaceManifest {
            version: restore::MANIFEST_VERSION,
            clean_quit: true,
            focused_window: 0,
            windows: vec![WindowManifest { bounds: None, tabs: vec!["removed".into()], active_tab: 0 }],
        };
        restore::save_clean_quit(root, saved).unwrap();
        let manifest = restore::begin_startup(root).unwrap().into_manifest().unwrap();
        std::fs::remove_file(root.join("boards/removed/doc.loro")).unwrap();

        let mut ws = Workspace::<()>::new();
        let focused = open_startup_windows(
            Some(manifest),
            &mut ws,
            |saved, _, ws| {
                let window = ws.create_window();
                let tab = ws.add_tab(window, TabSlot::Lazy {
                    board: BoardKey::new(root, &saved.tabs[0]),
                    title: None,
                }).unwrap();
                assert!(matches!(
                    plan_lazy_tab_hydration(ws, tab, root, "My-Mac", 1, 0, ""),
                    Some(LazyHydrationAction::Skipped { emptied: true, .. })
                ));
                ws.close_window_if_empty(window).unwrap();
                None
            },
            |ws| {
                assert!(ws.is_empty());
                let home = ws.create_window();
                ws.add_tab(home, TabSlot::Home).unwrap();
            },
        );

        assert_eq!(focused, None);
        assert_eq!(ws.window_count(), 1);
        assert!(matches!(ws.windows()[0].tabs()[0].slot(), TabSlot::Home));
    }

    #[test]
    fn race_rollback_cancels_loser_and_preserves_winner_across_windows() {
        let mut ws: Workspace<&'static str> = Workspace::new();
        let w1 = ws.create_window();
        let w2 = ws.create_window();
        let _home1 = ws.add_tab(w1, TabSlot::Home).unwrap();
        let _home2 = ws.add_tab(w2, TabSlot::Home).unwrap();

        // Two windows concurrently reserve unresolved `.mir` file paths that turn out to carry
        // the same embedded board ID.
        let plan_a = plan_open(
            &mut ws,
            w1,
            None,
            OpenKey::Source("path:/tmp/copy-a.mir".into()),
            OpenDisposition::NewTab,
            Some("Copy A".into()),
            false,
        )
        .unwrap();
        let plan_b = plan_open(
            &mut ws,
            w2,
            None,
            OpenKey::Source("path:/tmp/copy-b.mir".into()),
            OpenDisposition::NewTab,
            Some("Copy B".into()),
            false,
        )
        .unwrap();

        let (loc_a, res_a) = match plan_a {
            OpenPlan::NewTab { location, reservation } => (location, reservation),
            other => panic!("expected NewTab, got {other:?}"),
        };
        let (loc_b, res_b) = match plan_b {
            OpenPlan::NewTab { location, reservation } => (location, reservation),
            other => panic!("expected NewTab, got {other:?}"),
        };

        let board = BoardKey::new("/lib", "shared_board");
        let s1 = ws.new_session();
        let win = commit_new_tab(
            &mut ws,
            res_a,
            TabSlot::Live { board: board.clone(), session: s1, handle: "A" },
        );
        assert!(matches!(win, CommitOutcome::Settled { location, .. } if location == loc_a));

        // Second open tries to settle the same board: rolls back its placeholder cleanly and
        // returns Window 1's winning tab to focus.
        let s2 = ws.new_session();
        let lose = commit_new_tab(
            &mut ws,
            res_b,
            TabSlot::Live { board: board.clone(), session: s2, handle: "B" },
        );
        assert!(matches!(lose, CommitOutcome::RaceRolledBack { existing } if existing == loc_a));
        assert!(ws.tab(loc_b.tab).is_none(), "losing placeholder tab must be removed");
        assert_eq!(ws.live_tab_for_board(&board), Some(loc_a));
    }

    #[test]
    fn grant_reentry_focuses_existing_tab_and_returns_to_invoking_tab_on_reject_or_cancel() {
        let mut ws: Workspace<&'static str> = Workspace::new();
        let w1 = ws.create_window();
        let w2 = ws.create_window();
        let board_a = BoardKey::new("/lib", "board_a");
        let board_b = BoardKey::new("/lib", "board_b");
        let s1 = ws.new_session();
        let s2 = ws.new_session();
        let tab_a = ws
            .add_tab(w1, TabSlot::Live { board: board_a.clone(), session: s1, handle: "A" })
            .unwrap();
        let tab_b = ws
            .add_tab(w2, TabSlot::Live { board: board_b.clone(), session: s2, handle: "B" })
            .unwrap();

        // From Tab B in Window 2, open a fresh grant link targeting Board A (already live in W1).
        let plan = plan_open(
            &mut ws,
            w2,
            Some(tab_b),
            OpenKey::Board(board_a.clone()),
            OpenDisposition::Default,
            None,
            true,
        )
        .unwrap();
        let (existing, return_on_reject) = match plan {
            OpenPlan::FocusExisting { existing, route_link: true, return_on_reject } => {
                (existing, return_on_reject)
            }
            other => panic!("expected FocusExisting with link routing, got {other:?}"),
        };
        assert_eq!(existing.tab, tab_a);
        assert_eq!(return_on_reject.map(|l| l.tab), Some(tab_b));

        // Record return target; rejection/cancel returns focus to invoking Tab B.
        let mut tracker = GrantReturnTracker::default();
        tracker.record(existing.tab, return_on_reject.unwrap());
        assert_eq!(tracker.finish(existing.tab, false).map(|l| l.tab), Some(tab_b));

        // When admitted instead, focus stays on the existing tab.
        tracker.record(existing.tab, return_on_reject.unwrap());
        assert_eq!(tracker.finish(existing.tab, true), None);
    }

    #[test]
    fn reuses_empty_home_once_and_preserves_os_batch_order() {
        let mut ws: Workspace<&'static str> = Workspace::new();
        let w = ws.create_window();
        let home = ws.add_tab(w, TabSlot::Home).unwrap();

        let entries = vec![
            (OpenKey::Source("path:/tmp/first.mir".into()), Some("First".into()), false),
            (OpenKey::Source("path:/tmp/second.mir".into()), Some("Second".into()), false),
            (OpenKey::Source("path:/tmp/third.mir".into()), Some("Third".into()), false),
        ];
        let plans = plan_external_batch(&mut ws, w, &entries).unwrap();
        assert_eq!(plans.len(), 3);
        let res0 = match plans[0] {
            OpenPlan::ReuseHome { tab, reservation } => {
                assert_eq!(tab, home);
                reservation
            }
            other => panic!("first item should reuse empty Home, got {other:?}"),
        };
        let (loc1, res1) = match plans[1] {
            OpenPlan::NewTab { location, reservation } => (location, reservation),
            other => panic!("second item should reserve NewTab, got {other:?}"),
        };
        let (loc2, res2) = match plans[2] {
            OpenPlan::NewTab { location, reservation } => (location, reservation),
            other => panic!("third item should reserve NewTab, got {other:?}"),
        };

        // Settle OUT OF ORDER (third, then first, then second) — strip order must stay [first, second, third].
        let s3 = ws.new_session();
        commit_new_tab(&mut ws, res2, TabSlot::Live { board: BoardKey::new("/lib", "b3"), session: s3, handle: "3" });
        let s1 = ws.new_session();
        commit_replace(&mut ws, res0, TabSlot::Live { board: BoardKey::new("/lib", "b1"), session: s1, handle: "1" });
        let s2 = ws.new_session();
        commit_new_tab(&mut ws, res1, TabSlot::Live { board: BoardKey::new("/lib", "b2"), session: s2, handle: "2" });

        let order: Vec<&str> = ws
            .window(w)
            .unwrap()
            .tabs()
            .iter()
            .map(|t| t.board().unwrap().board.as_str())
            .collect();
        assert_eq!(order, vec!["b1", "b2", "b3"]);
        assert_eq!(loc1.index, 1);
        assert_eq!(loc2.index, 2);
    }

    #[test]
    fn lazy_hydration_skips_missing_or_foreign_locked_and_hydrates_restorable_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();
        make_real_board(lib, "ok_board", "OK Board");
        make_real_board(lib, "locked_board", "Locked Board");
        let now = 1_000_000u64;
        fs::write(
            lib.join("boards/locked_board/.lock"),
            serde_json::to_vec(&serde_json::json!({
                "machine": "Other-Mac",
                "pid": 999,
                "timestampMs": now - 1_000
            }))
            .unwrap(),
        )
        .unwrap();

        let mut ws: Workspace<&'static str> = Workspace::new();
        let w = ws.create_window();
        let active_s = ws.new_session();
        let active_tab = ws
            .add_tab(
                w,
                TabSlot::Live {
                    board: BoardKey::new(lib, "active_board"),
                    session: active_s,
                    handle: "active",
                },
            )
            .unwrap();
        let missing_tab = ws
            .add_tab(
                w,
                TabSlot::Lazy { board: BoardKey::new(lib, "gone_board"), title: Some("Gone".into()) },
            )
            .unwrap();
        let locked_tab = ws
            .add_tab(
                w,
                TabSlot::Lazy {
                    board: BoardKey::new(lib, "locked_board"),
                    title: Some("Locked".into()),
                },
            )
            .unwrap();
        let ok_tab = ws
            .add_tab(
                w,
                TabSlot::Lazy {
                    board: BoardKey::new(lib, "ok_board"),
                    title: Some("OK Board".into()),
                },
            )
            .unwrap();
        ws.set_active(w, active_tab).unwrap();

        // Step 1: missing board is skipped and removed.
        let step1 = plan_next_lazy_hydration(&mut ws, lib, "My-Mac", 42, now, "").unwrap();
        assert_eq!(step1, LazyHydrationAction::Skipped { window: w, tab: missing_tab, emptied: false });
        assert!(ws.tab(missing_tab).is_none());

        // Step 2: fresh foreign-locked board is skipped and removed.
        let step2 = plan_next_lazy_hydration(&mut ws, lib, "My-Mac", 42, now, "").unwrap();
        assert_eq!(step2, LazyHydrationAction::Skipped { window: w, tab: locked_tab, emptied: false });
        assert!(ws.tab(locked_tab).is_none());

        // Step 3: healthy board is approved for hydration without stealing active tab.
        let step3 = plan_next_lazy_hydration(&mut ws, lib, "My-Mac", 42, now, "").unwrap();
        assert_eq!(
            step3,
            LazyHydrationAction::Hydrate {
                window: w,
                tab: ok_tab,
                board: BoardKey::new(lib, "ok_board"),
            }
        );
        let ok_s = ws.new_session();
        ws.hydrate(ok_tab, ok_s, "ok").unwrap();
        assert_eq!(ws.window(w).unwrap().active(), Some(active_tab));
        assert!(plan_next_lazy_hydration(&mut ws, lib, "My-Mac", 42, now, "").is_none());
    }

    #[test]
    fn validates_mir_zip_identity_pur_import_hash_and_rejects_corrupt_sources() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();
        make_real_board(lib, "mir_board_1", "Mir Board");
        make_real_board(lib, "pur_board_2", "Pur Board");

        let mir_bytes = make_stored_mir_zip("mir_board_1", "Mir Board");
        assert_eq!(extract_mir_board_id(&mir_bytes).as_deref(), Some("mir_board_1"));
        let mir_ok = validate_open_source(
            lib,
            "",
            &OpenSource::BoardFile { name: "Mir Board.mir".into(), bytes: mir_bytes },
            1,
        )
        .unwrap();
        assert_eq!(mir_ok.resolved_board.as_deref(), Some("mir_board_1"));

        // Corrupt `.mir` bytes are rejected before touching any tab.
        assert!(
            validate_open_source(
                lib,
                "",
                &OpenSource::BoardFile { name: "bad.mir".into(), bytes: b"not-a-loro-or-zip".to_vec() },
                2,
            )
            .is_err()
        );

        // `.pur` resolves existing imported board through `import-hashes.json`.
        let pur_bytes = b"fake-pur-payload".to_vec();
        let pur_hash = blake3::hash(&pur_bytes).to_hex().to_string();
        fs::write(
            lib.join("import-hashes.json"),
            serde_json::to_vec(&serde_json::json!({ pur_hash: "pur_board_2" })).unwrap(),
        )
        .unwrap();
        let pur_ok = validate_open_source(
            lib,
            "",
            &OpenSource::BoardFile { name: "Study.pur".into(), bytes: pur_bytes },
            3,
        )
        .unwrap();
        assert_eq!(pur_ok.resolved_board.as_deref(), Some("pur_board_2"));
    }

    #[test]
    fn startup_restore_skips_unclean_exit_and_disarms_clean_quit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        make_real_board(root, "board_1", "One");
        let manifest = WorkspaceManifest {
            version: restore::MANIFEST_VERSION,
            clean_quit: true,
            focused_window: 0,
            windows: vec![restore::WindowManifest {
                bounds: None,
                tabs: vec!["board_1".into()],
                active_tab: 0,
            }],
        };
        restore::save_clean_quit(root, manifest).unwrap();

        // First launch restores and disarms clean_quit on disk.
        let loaded = restore::prepare_startup_restore(root, root, "Mac", 1, 1000, "").unwrap();
        assert!(matches!(loaded, StartupLoad::Restore(m) if m.windows[0].tabs == ["board_1"]));
        // Second launch without clean quit sees Unclean and skips restoration.
        let after_crash = restore::prepare_startup_restore(root, root, "Mac", 1, 2000, "").unwrap();
        assert_eq!(after_crash, StartupLoad::Unclean);
    }

    #[test]
    fn current_tab_replacement_stages_behind_preflight_and_parses_cli_url_batches_in_order() {
        let mut ws: Workspace<&'static str> = Workspace::new();
        let w = ws.create_window();
        let s1 = ws.new_session();
        let live_tab = ws
            .add_tab(
                w,
                TabSlot::Live {
                    board: BoardKey::new("/lib", "board_a"),
                    session: s1,
                    handle: "A",
                },
            )
            .unwrap();

        // Request CurrentTab replacement of live `board_a` with `board_b`.
        let plan = plan_open(
            &mut ws,
            w,
            Some(live_tab),
            OpenKey::Board(BoardKey::new("/lib", "board_b")),
            OpenDisposition::CurrentTab,
            None,
            false,
        )
        .unwrap();
        let res = match plan {
            OpenPlan::StageReplace { tab, reservation } => {
                assert_eq!(tab, live_tab);
                reservation
            }
            other => panic!("expected StageReplace, got {other:?}"),
        };
        // Simulated save-preflight failure cancels the reservation while leaving `board_a` intact.
        assert!(ws.cancel(res).is_none());
        assert_eq!(ws.live_tab_for_board(&BoardKey::new("/lib", "board_a")).unwrap().tab, live_tab);
        assert!(ws.tab_for_board(&BoardKey::new("/lib", "board_b")).is_none());

        // CLI and URL batch parsing preserves exact order and ignores flags/non-board files.
        let cli = parse_cli_targets(
            &[
                "--dev".into(),
                "--pur".into(),
                "/tmp/first.pur".into(),
                "miref://board/second".into(),
                "/tmp/third.mir".into(),
                "board_fourth".into(),
            ],
            false,
        );
        assert_eq!(
            cli,
            vec![
                ExternalTarget::File(PathBuf::from("/tmp/first.pur")),
                ExternalTarget::Link("miref://board/second".into()),
                ExternalTarget::File(PathBuf::from("/tmp/third.mir")),
                ExternalTarget::BoardId("board_fourth".into()),
            ]
        );
        let urls = parse_url_targets(&[
            "file:///tmp/My%20Board.mir".into(),
            "https://miref.e18.us/b/abc123".into(),
            "file:///tmp/ignored.png".into(),
        ]);
        assert_eq!(
            urls,
            vec![
                ExternalTarget::File(PathBuf::from("/tmp/My Board.mir")),
                ExternalTarget::Link("https://miref.e18.us/b/abc123".into()),
            ]
        );
    }

    #[test]
    fn account_link_without_token_is_accepted_and_failed_stage_replace_preserves_live_board() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();
        let store = crate::store::FileStore::with_roots(
            lib.to_path_buf(),
            std::sync::Arc::new(std::sync::RwLock::new(lib.to_path_buf())),
        );
        let mut core = ref_core::Core::new(Box::new(store), 7);
        let dev = DesktopDevice::new(lib);
        let self_node = dev.node_id();
        core.set_device(Box::new(dev));

        // 1. Account-based invite link (`grant == None`) when `core.access.token == None`:
        // `ExecuteOpen(Link)` triggers `require_token` (`Effect::Auth(Token|SignIn)`), leaving
        // `board_id()` and `waiting_for_access()` empty — `classify_open_outcome` MUST accept it!
        let other_peer = "a".repeat(64);
        let member_link = format!("https://miref.e18.us/b/member_board_1#p={other_peer}");
        let effects = core.dispatch(
            Event::ExecuteOpen(OpenSource::Link(member_link)),
            &ref_core::action::State::default(),
        );
        let outcome = OpenDispatchOutcome {
            board_id: core.board_id().map(str::to_owned),
            importing_board: None,
            waiting_for_access: core.waiting_for_access(),
            share_panel_open: core.panel(ref_core::ui::Panel::Share).is_some(),
            auth_requested: effects.iter().any(|e| {
                matches!(
                    e,
                    ref_core::Effect::Auth(
                        ref_core::auth::Out::Token { .. } | ref_core::auth::Out::SignIn
                    )
                )
            }),
            error: effects.iter().find_map(|e| match e {
                ref_core::Effect::Error(msg) => Some(msg.clone()),
                _ => None,
            }),
        };
        assert!(outcome.auth_requested, "expected require_token Auth effect, got {effects:?}");
        assert!(outcome.board_id.is_none());
        assert!(!outcome.waiting_for_access);
        assert_eq!(
            classify_open_outcome(&outcome, Some("member_board_1".into())),
            OpenEvaluation::Accepted {
                board_id: "member_board_1".into(),
                pending_auth: true,
            }
        );

        // 2. Synchronous `ExecuteOpen` failure (e.g., guest link where owner == self_node with no
        // local access record -> "This board has no access list on this device."):
        // `classify_open_outcome` MUST fail even when `resolved_board` is `Some(...)`, so
        // `execute_stage_replace` cancels the reservation and keeps the live board untouched.
        let store2 = crate::store::FileStore::with_roots(
            lib.to_path_buf(),
            std::sync::Arc::new(std::sync::RwLock::new(lib.to_path_buf())),
        );
        let mut core2 = ref_core::Core::new(Box::new(store2), 9);
        core2.set_device(Box::new(DesktopDevice::new(lib)));
        let bad_link = format!(
            "https://miref.e18.us/b/own_missing_1#p={self_node}&l=gid1&s=secret123"
        );
        let err_effects = core2.dispatch(
            Event::ExecuteOpen(OpenSource::Link(bad_link)),
            &ref_core::action::State::default(),
        );
        let fail_outcome = OpenDispatchOutcome {
            board_id: core2.board_id().map(str::to_owned),
            importing_board: None,
            waiting_for_access: core2.waiting_for_access(),
            share_panel_open: core2.panel(ref_core::ui::Panel::Share).is_some(),
            auth_requested: err_effects.iter().any(|e| {
                matches!(
                    e,
                    ref_core::Effect::Auth(
                        ref_core::auth::Out::Token { .. } | ref_core::auth::Out::SignIn
                    )
                )
            }),
            error: err_effects.iter().find_map(|e| match e {
                ref_core::Effect::Error(msg) => Some(msg.clone()),
                _ => None,
            }),
        };
        assert!(fail_outcome.error.is_some(), "expected Effect::Error, got {err_effects:?}");
        let eval = classify_open_outcome(&fail_outcome, Some("own_missing_1".into()));
        assert!(matches!(eval, OpenEvaluation::Failed { .. }), "got {eval:?}");

        let mut ws: Workspace<&'static str> = Workspace::new();
        let w = ws.create_window();
        let s1 = ws.new_session();
        let live_tab = ws
            .add_tab(
                w,
                TabSlot::Live {
                    board: BoardKey::new(lib, "live_board"),
                    session: s1,
                    handle: "LIVE",
                },
            )
            .unwrap();
        let res = match plan_open(
            &mut ws,
            w,
            Some(live_tab),
            OpenKey::Board(BoardKey::new(lib, "own_missing_1")),
            OpenDisposition::CurrentTab,
            None,
            true,
        )
        .unwrap()
        {
            OpenPlan::StageReplace { reservation, .. } => reservation,
            other => panic!("expected StageReplace, got {other:?}"),
        };
        // Candidate failed -> cancel reservation, preserving live_board.
        assert!(ws.cancel(res).is_none());
        assert_eq!(ws.live_tab_for_board(&BoardKey::new(lib, "live_board")).unwrap().tab, live_tab);
    }

    #[test]
    fn raw_mir_snapshot_does_not_deduplicate_and_unimported_zip_mir_stages_async() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();
        make_real_board(lib, "local_mir", "Local");

        // Raw (non-ZIP) `.mir` snapshot: valid snapshot, but `extract_mir_board_id` returns None
        // and `validate_open_source` keys it by content hash (`OpenKey::Source`), not `local_mir`.
        let raw_bytes = fs::read(lib.join("boards").join("local_mir").join("doc.loro")).unwrap();
        assert_eq!(extract_mir_board_id(&raw_bytes), None);
        let raw_val = validate_open_source(
            lib,
            "",
            &OpenSource::BoardFile { name: "RawCopy.mir".into(), bytes: raw_bytes },
            1,
        )
        .unwrap();
        assert_eq!(raw_val.resolved_board, None);
        assert!(!raw_val.board_exists_locally);
        assert!(matches!(raw_val.key, OpenKey::Source(ref s) if s.starts_with("mir:")));

        // Unimported ZIP `.mir` (board not on disk yet): resolves board ID for dedup, but marks
        // `board_exists_locally == false` so `StageReplace` runs async import without killing the
        // current live board prematurely.
        let unimported_zip = make_stored_mir_zip("brand_new_mir", "Brand New");
        let zip_val = validate_open_source(
            lib,
            "",
            &OpenSource::BoardFile { name: "Brand New.mir".into(), bytes: unimported_zip },
            2,
        )
        .unwrap();
        assert_eq!(zip_val.resolved_board.as_deref(), Some("brand_new_mir"));
        assert!(!zip_val.board_exists_locally);

        // Local ZIP `.mir` (doc.loro on disk): marks `board_exists_locally == true`.
        let local_zip = make_stored_mir_zip("local_mir", "Local");
        let local_val = validate_open_source(
            lib,
            "",
            &OpenSource::BoardFile { name: "Local.mir".into(), bytes: local_zip },
            3,
        )
        .unwrap();
        assert_eq!(local_val.resolved_board.as_deref(), Some("local_mir"));
        assert!(local_val.board_exists_locally);
    }

    #[test]
    fn lazy_hydration_inspect_reports_will_empty_on_last_tab_and_preserves_tab_for_window_close() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path();
        let mut ws: Workspace<&'static str> = Workspace::new();
        let w = ws.create_window();
        let sole_tab = ws
            .add_tab(
                w,
                TabSlot::Lazy {
                    board: BoardKey::new(lib, "missing_only"),
                    title: Some("Gone".into()),
                },
            )
            .unwrap();

        let decision = inspect_lazy_tab_hydration(&ws, sole_tab, lib, "Mac", 1, 1000, "").unwrap();
        assert_eq!(
            decision,
            LazyHydrationDecision::Skip {
                window: w,
                tab: sole_tab,
                will_empty: true,
            }
        );
        // Tab remains in `ws` until `window_host::close_tab` runs so native window teardown triggers.
        assert!(ws.tab(sole_tab).is_some());
    }

    #[test]
    fn grant_tracker_dismiss_suppresses_bounce_for_background_wait_and_manual_switch() {
        let mut ws: Workspace<&'static str> = Workspace::new();
        let w = ws.create_window();
        let invoking = ws.add_tab(w, TabSlot::Home).unwrap();
        let target = ws.add_tab(w, TabSlot::Home).unwrap();
        let mut tracker = GrantReturnTracker::default();
        tracker.record(target, TabLocation { window: w, tab: invoking, index: 0 });

        // Choosing "Keep waiting in background" or manually switching away dismisses the return
        // target so a subsequent `waiting_for_access -> false` does NOT bounce focus back.
        tracker.dismiss(target);
        assert_eq!(tracker.finish(target, false), None);
    }

    #[test]
    fn parses_windows_warm_activation_paths_and_links_in_order() {
        let targets = parse_warm_activation_targets(&[
            r"C:\Users\Alice\Boards\Hero.mir".into(),
            "miref://b/board_42#p=peer1".into(),
            r"D:\Refs\Study.PUR".into(),
            "https://miref.e18.us/b/board_99".into(),
            r"C:\Temp\ignored.png".into(),
        ]);
        assert_eq!(
            targets,
            vec![
                ExternalTarget::File(PathBuf::from(r"C:\Users\Alice\Boards\Hero.mir")),
                ExternalTarget::Link("miref://b/board_42#p=peer1".into()),
                ExternalTarget::File(PathBuf::from(r"D:\Refs\Study.PUR")),
                ExternalTarget::Link("https://miref.e18.us/b/board_99".into()),
            ]
        );
    }

    #[test]
    fn pur_origin_side_table_and_resolution_preserve_pur_paths_only() {
        let pur_path = PathBuf::from("/tmp/unique-origin-study.PUR");
        let mir_path = PathBuf::from("/tmp/unique-origin-board.mir");
        let pur_bytes = b"synthetic-pur-payload-for-origin-test".to_vec();
        let mir_bytes = b"synthetic-mir-payload-for-origin-test".to_vec();

        remember_pur_origin(&mir_path, &mir_bytes);
        assert_eq!(lookup_pur_origin(&mir_bytes), None, ".mir files never register as external .pur");

        remember_pur_origin(&pur_path, &pur_bytes);
        assert_eq!(lookup_pur_origin(&pur_bytes), Some(pur_path.clone()));

        let pur_source = OpenSource::BoardFile { name: "unique-origin-study.PUR".into(), bytes: pur_bytes };
        assert_eq!(resolve_origin_path(&pur_source, None), Some(pur_path.clone()), "drop/intent recovers path from side-table");
        let explicit = PathBuf::from("/tmp/picked-study.pur");
        assert_eq!(resolve_origin_path(&pur_source, Some(explicit.clone())), Some(explicit), "explicit picker/CLI path wins");
        assert_eq!(resolve_origin_path(&pur_source, Some(mir_path)), Some(pur_path), "non-.pur explicit falls back to side-table");

        let lib_source = OpenSource::Board("b_123".into());
        assert_eq!(resolve_origin_path(&lib_source, Some(PathBuf::from("/tmp/x.pur"))), None, "library board clears external .pur");
    }

    #[test]
    fn open_files_in_routes_current_new_and_scene_windows() {
        assert_eq!(OpenFilesIn::from_setting(Some("currentWindow")), OpenFilesIn::CurrentWindow);
        assert_eq!(OpenFilesIn::from_setting(Some("newWindow")), OpenFilesIn::NewWindow);
        assert_eq!(OpenFilesIn::from_setting(Some("sceneWindow")), OpenFilesIn::SceneWindow);
        assert_eq!(OpenFilesIn::from_setting(None), OpenFilesIn::CurrentWindow);

        let mut ws: Workspace<&'static str> = Workspace::new();
        let dir = tempfile::tempdir().unwrap();
        let scene_win = ws.create_window();
        let _scene_tab = ws
            .add_tab(
                scene_win,
                TabSlot::Lazy {
                    board: BoardKey::new(dir.path(), "b_scene"),
                    title: Some("Scene".into()),
                },
            )
            .unwrap();
        let home_win = ws.create_window();
        let _home_tab = ws.add_tab(home_win, TabSlot::Home).unwrap();
        ws.focus(home_win);

        // CurrentWindow targets the focused window even when it only has Home.
        assert_eq!(
            choose_target_window(OpenFilesIn::CurrentWindow, &ws, Some(home_win)),
            TargetWindowChoice::Existing(home_win),
        );

        // NewWindow always asks for a new window staggered from the focused window.
        assert_eq!(
            choose_target_window(OpenFilesIn::NewWindow, &ws, Some(home_win)),
            TargetWindowChoice::NewWindow { origin: Some(home_win) },
        );

        // SceneWindow skips the focused Home-only window and picks the window holding a board.
        assert_eq!(
            choose_target_window(OpenFilesIn::SceneWindow, &ws, Some(home_win)),
            TargetWindowChoice::Existing(scene_win),
        );

        // When the focused window itself has a scene, SceneWindow prefers it.
        assert_eq!(
            choose_target_window(OpenFilesIn::SceneWindow, &ws, Some(scene_win)),
            TargetWindowChoice::Existing(scene_win),
        );

        // When no window has a scene yet, SceneWindow falls back to the focused Home window.
        let mut home_only: Workspace<&'static str> = Workspace::new();
        let hw = home_only.create_window();
        home_only.add_tab(hw, TabSlot::Home).unwrap();
        assert_eq!(
            choose_target_window(OpenFilesIn::SceneWindow, &home_only, Some(hw)),
            TargetWindowChoice::Existing(hw),
        );
    }

    #[test]
    fn auto_open_last_scene_and_ctrl_bypass() {
        // Ctrl held at launch suppresses auto-open; cold targets or an already-restored workspace do too.
        assert!(should_auto_open_last_scene(true, false, false, false));
        assert!(!should_auto_open_last_scene(false, false, false, false));
        assert!(!should_auto_open_last_scene(true, true, false, false));
        assert!(!should_auto_open_last_scene(true, false, true, false));
        assert!(!should_auto_open_last_scene(true, false, false, true));

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(resolve_last_scene_board(root, "node1"), Ok(None));

        make_real_board(root, "older", "Older");
        make_real_board(root, "newest", "Newest");
        std::fs::write(
            root.join("studio-sync.json"),
            r#"{"recent":[{"id":"older","title":"Older","opened":100,"pinned":true},{"id":"newest","title":"Newest","opened":200,"pinned":false}]}"#,
        )
        .unwrap();
        // Picks the most recently opened board regardless of pinned order.
        assert_eq!(resolve_last_scene_board(root, "node1"), Ok(Some("newest".into())));

        // Missing/unreadable newest scene returns Err so startup logs a warning and lands on Home.
        std::fs::remove_file(root.join("boards/newest/doc.loro")).unwrap();
        assert!(resolve_last_scene_board(root, "node1").is_err());
    }
}
