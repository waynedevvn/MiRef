//! Studio-compatible boards, recents, assets and file operations through `Store`.
use crate::comments_doc::{BOARD_TARGET, CommentsDoc};
use crate::i18n::{tr, trf};
use crate::{Core, Effect, Event, ProcessState, access, doc::Board, op_sign, theme, versions};
use anyhow::{Context, Result, ensure};
use ref_editor::{Command, Editor, Kind, Node};
#[cfg(feature = "cpu-export")]
use ref_pur::{PurBoard, PurImage, PurPara, PurRun, PurText};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum imported board file size.
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum size of one imported media file.
pub const MAX_MEDIA_FILE_BYTES: u64 = 512 * 1024 * 1024;

/// Configurable limits enforced when importing media files (spec 6.5).
///
/// Defaults match today's desktop behaviour: 512 MiB per file (`MAX_MEDIA_FILE_BYTES`),
/// no file-count cap (`usize::MAX`), and no pixel-count cap (`u64::MAX`).
/// Browser shells configure tighter limits by device class via [`Core::set_media_limits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaLimits {
    /// Maximum size of one imported media file in bytes.
    pub max_file_bytes: u64,
    /// Maximum number of files accepted in a single drop or pick batch.
    pub max_files: usize,
    /// Maximum decoded pixel count (`width * height`) for still images.
    pub max_pixels: u64,
}

impl Default for MediaLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: MAX_MEDIA_FILE_BYTES,
            max_files: usize::MAX,
            max_pixels: u64::MAX,
        }
    }
}

/// Pre-computed metadata for a media blob prepared off the main thread (e.g. by the web media
/// worker) and already stored in `core.store`. Allows [`store_primed_blob`] to validate and
/// register the asset without copying bytes into wasm memory or re-hashing on the main thread.
#[derive(Clone, Debug, PartialEq)]
pub struct PrimedMedia {
    /// Content hash (`blake3`, 64 lowercase hex characters).
    pub hash: String,
    /// Sniffed MIME type (e.g. `"image/png"`, `"image/jpeg"`).
    pub mime: String,
    /// Orientation-corrected display width in pixels.
    pub width: f64,
    /// Orientation-corrected display height in pixels.
    pub height: f64,
    /// Encoded byte length of the stored blob.
    pub size: u64,
    /// Optional 64-bit perceptual difference hash.
    pub dhash: Option<u64>,
    /// More than one frame (animated WebP): placed as an animated item like a GIF.
    pub animated: bool,
}

/// Pre-populate `core.arrange.dhashes` with a perceptual difference hash computed off-thread.
///
/// Contract (spec 6.5, E4): inserts `(hash, dhash)` into `core.arrange.dhashes` so a subsequent
/// [`store_blob`] reuses the cached entry and skips full-image decoding on the main thread.
pub fn prime_dhash(core: &mut Core, hash: String, dhash: Option<u64>) {
    if valid_blob_hash(&hash) {
        core.arrange.dhashes.insert(hash, dhash);
    }
}

/// Register metadata for a blob prepared off-thread and already stored in `core.store`.
pub fn prime_media(core: &mut Core, media: PrimedMedia) {
    if !valid_blob_hash(&media.hash) {
        return;
    }
    if let Some(dhash) = media.dhash {
        core.arrange.dhashes.insert(media.hash.clone(), Some(dhash));
    } else {
        core.arrange.dhashes.entry(media.hash.clone()).or_insert(None);
    }
    core.library.primed.insert(media.hash.clone(), media);
}

/// Whether `mime` is an image MiRef stores as an original (HEIC included: a host without a
/// decoder shows a placeholder and still saves the original).
pub fn is_supported_image_mime(mime: &str) -> bool {
    mime.starts_with("image/")
}

/// The type a stored picture has outside MiRef: a packed PNG is a PNG to people and to other programs.
pub fn file_mime(mime: &str) -> &str {
    if mime == ref_pur::probe::KYOMI { "image/png" } else { mime }
}

/// Whether `mime` is an image or video MiRef stores as an original.
pub fn is_supported_media_mime(mime: &str) -> bool {
    mime.starts_with("image/") || mime.starts_with("video/")
}

fn format_file_limit(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MB", bytes / MIB)
    } else {
        format_bytes(bytes)
    }
}

/// Enforce a byte-size limit for one media file, naming the desktop app when a reduced web limit applies.
pub(crate) fn validate_media_size_with_limit(size: u64, max_file_bytes: u64) -> std::result::Result<(), String> {
    if size <= max_file_bytes {
        return Ok(());
    }
    if max_file_bytes < MAX_MEDIA_FILE_BYTES {
        let limit = format_file_limit(max_file_bytes);
        Err(trf(
            "This file is too large for the browser (max {limit}). Add it in the desktop app.",
            &[("limit", &limit)],
        ))
    } else {
        Err(tr("This media file is too large to import (max 512 MB).").into_owned())
    }
}

fn format_pixel_limit(pixels: u64) -> String {
    if pixels >= 1_000_000 && pixels.is_multiple_of(1_000_000) {
        format!("{} MP", pixels / 1_000_000)
    } else if pixels >= 1_000_000 {
        format!("{:.1} MP", pixels as f64 / 1_000_000.0)
    } else {
        format!("{pixels} px")
    }
}

/// Enforce `core.media_limits.max_pixels` for a still image the core derives (never for stored originals).
pub(crate) fn validate_image_pixels_for(core: &Core, width: f64, height: f64) -> std::result::Result<(), String> {
    let max_pixels = core.media_limits.max_pixels;
    if max_pixels == u64::MAX {
        return Ok(());
    }
    let w = width.max(0.0).ceil() as u64;
    let h = height.max(0.0).ceil() as u64;
    if w.saturating_mul(h) <= max_pixels {
        return Ok(());
    }
    let limit = format_pixel_limit(max_pixels);
    Err(trf(
        "This image is too large for the browser (max {limit}). Add it in the desktop app.",
        &[("limit", &limit)],
    ))
}

/// Enforce `core.media_limits.max_file_bytes` for one media file.
pub(crate) fn validate_media_size_for(core: &Core, size: u64) -> std::result::Result<(), String> {
    validate_media_size_with_limit(size, core.media_limits.max_file_bytes)
}

/// Validate raw media bytes against the size limit and a readable header of a supported MIME.
pub(crate) fn validate_media_bytes(core: &Core, bytes: &[u8]) -> std::result::Result<(String, f64, f64), String> {
    validate_media_size_for(core, bytes.len() as u64)?;
    // Pixel ceilings bound derived decodes (previews, dHash, edits), never the original.
    let (mime, width, height) = probe_media(bytes).ok_or_else(|| tr("Unsupported media format").into_owned())?;
    if !is_supported_media_mime(&mime) {
        return Err(tr("Unsupported media format").into_owned());
    }
    Ok((mime, width, height))
}

/// Validate a candidate file's name and byte size against `core.media_limits` and capabilities
/// before the shell reads its bytes.
///
/// Contract (spec 6.5, E4): enforces [`MediaLimits::max_file_bytes`], refuses unsupported media
/// and refuses board files when `!core.caps.library`. Returns `Ok(())` when acceptable, or
/// `Err(message)` with a translated user-facing message (naming the desktop app when a file
/// exceeds a reduced web limit).
pub fn accepts_file(core: &Core, name: &str, size: u64) -> std::result::Result<(), String> {
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(ext.as_str(), "pur" | "mir") {
        if !core.caps.library && !crate::pur_page::can_import_here(core) {
            return Err(tr("Board files can only be imported in the desktop app.").into_owned());
        }
        if size > MAX_FILE_BYTES {
            return Err(tr("This file is too large to import (max 2 GB).").into_owned());
        }
        if !core.caps.library {
            validate_media_size_for(core, size)?;
        }
        return Ok(());
    }
    if !core.caps.import || !core.caps.edit || crate::sync::read_only(core) {
        return Err(tr("View only").into_owned());
    }
    validate_media_size_for(core, size)?;
    if !ext.is_empty() {
        let supported = crate::media::MEDIA_EXTENSIONS.contains(&ext.as_str())
            || matches!(ext.as_str(), "mov" | "m4v");
        if !supported {
            return Err(tr("Unsupported media format").into_owned());
        }
    }
    Ok(())
}
/// Interval between active board lock heartbeats (1 minute).
pub const LOCK_REFRESH_MS: u64 = 60_000;
/// Age at which another machine's board lock is considered stale (3 minutes).
///
/// A lock written by a process of this machine that is no longer running is stale at once
/// ([`BoardLock::holder_is_dead`]); the age rule covers other machines, whose processes we cannot see.
pub const LOCK_STALE_MS: u64 = 3 * 60_000;

/// On-disk advisory lock file (`boards/<id>/.lock`) for shared network/cloud libraries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardLock {
    /// Human-readable machine name holding the board open.
    pub machine: String,
    /// Process identifier of the holder.
    pub pid: u32,
    /// Last refresh time in milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    /// Per-instance session of the in-process holder (`0` for a lock written before sessions existed
    /// or by a core the shell has not attached to a tab yet).
    ///
    /// Two tabs of one process share `machine` and `pid`, so only this identity tells a closed or
    /// staging `Core` that the lock belongs to a live sibling and must not be removed.
    #[serde(default)]
    pub session_id: u64,
    /// Sync node id of the holder's device (empty in locks written before it was recorded). The
    /// machine name is only a label two Macs can share; the node id says the holder is this device,
    /// so its pid can be checked locally.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node: String,
    /// Opaque start stamp of the holder process ([`ProcessState::Running`]), `0` when unknown. A
    /// running process with the same pid but another start stamp is a reused pid, not the holder.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub process_start: u64,
    /// This writer also holds the native sidecar. A successful local claim supersedes this
    /// device's leftover heartbeat even when its old process cannot be identified.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub os_locked: bool,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

fn is_other_process(lock: &BoardLock, machine: &str, pid: u32, node: &str) -> bool {
    lock.machine != machine || lock.pid != pid || (!node.is_empty() && !lock.node.is_empty() && lock.node != node)
}

impl BoardLock {
    /// Whether local file locking decides ownership of this heartbeat on device `node`.
    pub fn uses_local_claim_on(&self, node: &str) -> bool {
        self.os_locked && !node.is_empty() && self.node == node
    }

    /// Whether this lock was written by a process of this device (`node`) that is no longer running:
    /// the process is gone, or its pid now belongs to a process with another start stamp (a reused
    /// pid, including this very process after a crash of the previous one). Such a lock is stale at
    /// once, whatever its age.
    ///
    /// `process_state` probes a pid on this machine; an `Unknown` answer keeps the age rule.
    pub fn holder_is_dead(&self, node: &str, process_state: impl FnOnce(u32) -> ProcessState) -> bool {
        if node.is_empty() || self.node != node || self.pid == 0 {
            return false;
        }
        match process_state(self.pid) {
            ProcessState::Gone => true,
            ProcessState::Running { started } => {
                started != 0 && self.process_start != 0 && started != self.process_start
            }
            ProcessState::Unknown => false,
        }
    }

    /// Whether this lock blocks the process `(machine, pid)` of device `node` at `now`: it belongs
    /// to another machine or process, is younger than [`LOCK_STALE_MS`], and its holder is not a
    /// dead process of this device.
    pub fn blocks(
        &self,
        machine: &str,
        pid: u32,
        node: &str,
        now: u64,
        process_state: impl FnOnce(u32) -> ProcessState,
    ) -> bool {
        let foreign = is_other_process(self, machine, pid, node);
        foreign && now.saturating_sub(self.timestamp_ms) < LOCK_STALE_MS && !self.holder_is_dead(node, process_state)
    }
}

/// Pending destination chosen by the user before confirming Move vs Use existing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingLibraryFolder {
    /// Target path, or `None` when resetting to the default folder.
    pub target: Option<String>,
}

/// Persistence and asset state for the open board.
#[derive(Default)]
pub struct State {
    /// The open board changed since its last save.
    pub dirty: bool,
    /// The most recent save attempt failed and can be retried.
    pub save_failed: bool,
    /// Committed text fill awaiting a successful metadata write for the open board.
    pub(crate) pending_text_fill: Option<String>,
    /// Time of the last successful save in milliseconds.
    pub saved_at: u64,
    /// Known metadata for the open board's blobs, keyed by content hash.
    pub assets: BTreeMap<String, Asset>,
    /// The catalog as this session last read or merged it.
    ///
    /// Every tab shares one `assets.json`. A flush must write only the entries this session added,
    /// updated or removed since this snapshot, so it can never resurrect an entry a sibling cleaned
    /// or restore an older poster over a newer one.
    assets_base: BTreeMap<String, Asset>,
    /// A committed change recorded catalog entries whose `assets.json` write failed: the next save
    /// writes them again (the board change itself is never undone).
    pub(crate) assets_unflushed: bool,
    /// Off-thread prepared media metadata keyed by content hash (spec 6.5).
    pub(crate) primed: BTreeMap<String, PrimedMedia>,
    /// Current board search filter on the Home screen.
    pub search: String,
    /// Whether "All boards" on Home is expanded past the initial 4-card row.
    pub show_all_boards: bool,
    /// Machine name shown when the open board is read-only because of a write lock.
    pub locked_by: Option<String>,
    /// Last lock heartbeat timestamp written by this device for the open board.
    lock_refreshed_at: Option<u64>,
    local_lock: Option<LocalBoardLock>,
    /// This core's session identity, written into the open board's `.lock`.
    ///
    /// The workspace allocates one per live tab; a staging core keeps `0` until it is attached, so it
    /// can never take over or release a live tab's lock.
    session_id: u64,
    /// Destination folder awaiting "Move my boards there" vs "Use the boards already there".
    pub pending_folder: Option<PendingLibraryFolder>,
    /// True while a library folder move or switch is running off-thread.
    pub folder_busy: bool,
    saved: Vec<u8>,
    observed: Vec<u8>,
    pub(crate) changed_at: Option<u64>,
    next_id: u64,
    /// Cached Home library index (summaries + corrupt boards); invalidated on library mutations.
    cache: std::cell::RefCell<Option<LibraryIndex>>,
    /// The list of deleted boards, with the catalog generation it was read at.
    pub(crate) trash: std::cell::RefCell<Option<(u64, std::rc::Rc<Vec<crate::trash::Entry>>)>>,
    pub(crate) trash_swept: u64,
    /// Home shows the trash instead of the boards.
    pub(crate) show_trash: bool,
    /// The board whose name is being edited on its card.
    pub(crate) renaming: Option<String>,
}

/// Result of removing unreferenced local blobs from a board folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    /// Number of blob files removed.
    pub removed: usize,
    /// Total bytes freed across the removed blob files.
    pub bytes_freed: u64,
}

/// Cached Home library listing so per-frame UI builds never re-read docs or blobs from disk.
#[derive(Clone, Default)]
struct LibraryIndex {
    /// Catalog generation the listing was built at; an older one is rebuilt on the next read.
    epoch: u64,
    boards: Vec<Summary>,
    corrupt: Vec<CorruptBoard>,
}

/// Process-wide generation of the shared library catalog, bumped by every listing-affecting change.
///
/// Cores of one process (one per live tab) share the library root and cache the Home listing in
/// their own [`State`]. A rename, delete or create in one tab must invalidate the siblings' caches
/// without holding a handle to each other, so the generation every cache compares against is the
/// only state they share.
static CATALOG_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Generation of the shared library catalog, bumped by every listing-affecting mutation.
///
/// A cached listing older than this value is stale and rebuilds on the next [`list`] or
/// [`corrupt_boards`] call, which is how a sibling tab sees another tab's rename or delete.
pub fn catalog_epoch() -> u64 {
    CATALOG_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

/// A board folder on disk whose document could not be read or parsed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorruptBoard {
    /// Folder identifier under `boards/`.
    pub id: String,
    /// Fallback title from `board.json` or the board identifier.
    pub title: String,
    /// Human-readable reason the board could not be loaded.
    pub reason: String,
}

/// Visual preview data for a board card on the home screen.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoardPreview {
    /// Up to 4 distinct image, GIF, or video-poster blob hashes ordered by visual area.
    pub blobs: Vec<String>,
    /// Up to 4 non-transparent hex fills (`#rrggbb`) sampled from swatches, notes, or shapes.
    pub swatches: Vec<String>,
    /// Primary hex fill colour (`#rrggbb`) for single-fill thumbnail renderers.
    pub color: Option<String>,
    /// The board drawn small: its items laid out as on the canvas (`01-home.html` `.art-frame` svg).
    pub tiles: Vec<PreviewTile>,
}

/// One item of the small board drawn on a home card.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewTile {
    /// `[x, y, w, h]` as fractions of the `MINI_W` x `MINI_H` thumbnail space.
    pub rect: [f32; 4],
    /// Image, GIF or video-poster blob hash.
    pub blob: Option<String>,
    /// Hex fill for swatches, notes and shapes.
    pub fill: Option<String>,
    /// Drawn as a circle (ellipse shapes).
    pub round: bool,
}

/// Most tiles a home card draws; the largest items win.
const MAX_TILES: usize = 40;

/// Lay the board's first page (or the whole board) into the thumbnail space, largest items first, drawn in z order.
fn preview_tiles(items: &[Node], assets: &BTreeMap<String, Asset>) -> Vec<PreviewTile> {
    let page = items.iter().find(|n| n.kind == Kind::Page).map(|p| [p.x, p.y, p.width, p.height]);
    let inside = |n: &Node| page.is_none_or(|[x, y, w, h]| {
        let (cx, cy) = (n.x + n.width / 2., n.y + n.height / 2.);
        cx >= x && cx <= x + w && cy >= y && cy <= y + h
    });
    let mut shown: Vec<(&Node, Option<String>, Option<String>)> = items.iter().filter(|n| inside(n) && n.width > 0. && n.height > 0.)
        .filter_map(|n| {
            let blob = match n.kind {
                Kind::Image | Kind::Gif => crate::linked_images::display::thumbnail_hash(n).map(str::to_owned),
                Kind::Video => n.asset.as_deref().and_then(|id| assets.get(id)).and_then(|a| a.poster.clone()),
                _ => None,
            }.filter(|h| valid_hash(h));
            let fill = match n.kind {
                Kind::Swatch | Kind::Note | Kind::Rectangle | Kind::Ellipse => normalized_hex(&n.fill),
                _ => None,
            };
            (blob.is_some() || fill.is_some()).then_some((n, blob, fill))
        }).collect();
    // Items stacked exactly on one spot draw once: the topmost.
    shown.sort_by(|a, b| b.0.z.total_cmp(&a.0.z));
    let mut seen = std::collections::HashSet::new();
    shown.retain(|(n, ..)| seen.insert([n.x, n.y, n.width, n.height].map(|v| (v * 10.).round() as i64)));
    shown.sort_by(|a, b| (b.0.width * b.0.height).total_cmp(&(a.0.width * a.0.height)));
    shown.truncate(MAX_TILES);
    shown.sort_by(|a, b| a.0.z.total_cmp(&b.0.z));
    let Some(first) = shown.first() else { return Vec::new() };
    let mut bounds = [first.0.x, first.0.y, first.0.x + first.0.width, first.0.y + first.0.height];
    for (n, ..) in &shown {
        bounds = [bounds[0].min(n.x), bounds[1].min(n.y), bounds[2].max(n.x + n.width), bounds[3].max(n.y + n.height)];
    }
    let (w, h) = (f64::from(theme::MINI_W), f64::from(theme::MINI_H));
    let pad = f64::from(theme::MINI_PAD);
    let (bw, bh) = ((bounds[2] - bounds[0]).max(1.), (bounds[3] - bounds[1]).max(1.));
    let scale = ((w - pad * 2.) / bw).min((h - pad * 2.) / bh);
    let (ox, oy) = ((w - bw * scale) / 2., (h - bh * scale) / 2.);
    shown.into_iter().map(|(n, blob, fill)| PreviewTile {
        rect: [((ox + (n.x - bounds[0]) * scale) / w) as f32, ((oy + (n.y - bounds[1]) * scale) / h) as f32,
            (n.width * scale / w) as f32, (n.height * scale / h) as f32],
        round: n.kind == Kind::Ellipse, blob, fill,
    }).collect()
}

/// Summary of an imported `.pur` source attached to a library board.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportSource {
    /// Owning board identifier.
    pub board_id: String,
    /// Content hash of the stored original source file.
    pub asset: String,
    /// Original imported filename.
    pub name: String,
    /// Conversion warnings recorded during import.
    pub warnings: Vec<String>,
    /// Number of image and GIF items on the imported board.
    pub image_count: usize,
    /// Number of sticky notes on the imported board.
    pub note_count: usize,
    /// Number of images dropped during import conversion.
    pub dropped_images: usize,
}

/// Library row using Studio's JSON field names.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    /// Folder and document identifier.
    pub id: String,
    /// Board title.
    pub title: String,
    /// Last save in milliseconds.
    pub updated: u64,
    /// Number of items.
    pub item_count: usize,
    /// Total bytes stored in the board folder.
    pub bytes: u64,
    /// Number of image and GIF items on the board.
    #[serde(default)]
    pub image_count: usize,
    /// Number of sticky notes on the board.
    #[serde(default)]
    pub note_count: usize,
    /// Thumbnail preview blobs and dominant colours for the board card.
    #[serde(default)]
    pub preview: BoardPreview,
    /// Attached legacy import reports stored with the board.
    #[serde(default)]
    pub sources: Vec<ImportSource>,
}

/// A recent board in `studio-sync.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Recent {
    /// Board identifier.
    pub id: String,
    /// Last known title.
    pub title: String,
    /// Original import path, if known.
    pub path: Option<String>,
    /// Whether this board stays at the top.
    pub pinned: bool,
    /// Last opened time in seconds, as Studio stores it.
    pub opened: u64,
}

/// Blob metadata using Studio's `assets.json` representation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    /// Content hash.
    pub id: String,
    /// Original filename.
    pub name: String,
    /// MIME type.
    pub mime: String,
    /// Encoded byte length.
    pub size: u64,
    /// Natural width in pixels.
    pub width: f64,
    /// Natural height in pixels.
    pub height: f64,
    /// Optional duration in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Optional poster blob.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    /// Studio's storage tag.
    pub storage: String,
    /// 64-bit perceptual difference hash (9×8 greyscale thumbnail) for duplicate detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dhash: Option<u64>,
    /// More than one frame with a still-image MIME (animated WebP): played like a GIF.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub animated: bool,
}

impl Asset {
    /// Item kind for this asset: GIFs and animated WebPs play, `video/*` is a video.
    pub fn kind(&self) -> Kind {
        media_kind(&self.mime, self.animated)
    }
}

/// Item kind for a stored MIME: `image/gif` or an animated image is [`Kind::Gif`].
pub fn media_kind(mime: &str, animated: bool) -> Kind {
    if mime == "image/gif" || (animated && mime.starts_with("image/")) {
        Kind::Gif
    } else if mime.starts_with("video/") {
        Kind::Video
    } else {
        Kind::Image
    }
}

/// Whether `bytes` of `mime` hold several frames under a still-image MIME (animated WebP).
pub fn is_animated(mime: &str, bytes: &[u8]) -> bool {
    mime == "image/webp" && ref_pur::probe::webp_animated(bytes)
}

/// Whether an identifier can safely name a board folder.
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Folder-name prefix of a page import's scratch board. [`valid_id`] rejects `~`, so a scratch folder
/// is never listed, opened or synced as a board in any tab, and startup sweeps the ones left behind.
pub const PAGE_IMPORT_PREFIX: &str = "~page-import-";

/// Whether `id` names a page import's scratch folder (`~page-import-<valid id>`).
pub fn is_page_import_staging(id: &str) -> bool {
    id.strip_prefix(PAGE_IMPORT_PREFIX).is_some_and(valid_id)
}

/// Remove page-import scratch folders left by a closed tab or a crash (only `~page-import-*`, never a
/// board). Run once at app start, before any tab can start a page import.
pub fn sweep_page_import_staging(store: &dyn crate::Store) {
    for name in store.list("boards") {
        if is_page_import_staging(&name) {
            let _ = store.remove(&format!("boards/{name}"));
        }
    }
}

fn json(core: &Core, path: &str) -> serde_json::Value {
    core.store.read(path).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}))
}

fn write_json(core: &Core, path: &str, value: &impl Serialize) -> Result<()> {
    core.store.write(path, &serde_json::to_vec_pretty(value)?)?;
    Ok(())
}

fn disk_usage(core: &Core, dir: &str) -> u64 {
    core.store.list(dir).iter().filter(|n| valid_id(n) || safe_filename(n))
        .map(|n| {
            let path = format!("{dir}/{n}");
            core.store.size(&path).unwrap_or_else(|| disk_usage(core, &path))
        }).sum()
}

/// Invalidate every tab's cached Home library index so the next read rescans the store.
///
/// Bumps the process-wide [`catalog_epoch`] (sibling cores rebuild lazily) and drops this core's own
/// cache immediately.
pub fn invalidate_cache(core: &Core) {
    CATALOG_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    *core.library.cache.borrow_mut() = None;
}

fn safe_filename(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != ".."
}

pub(crate) fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn normalized_hex(raw: &str) -> Option<String> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("#{}", hex.to_ascii_lowercase()))
    } else if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let expanded: String = hex.chars().flat_map(|c| [c, c]).collect();
        Some(format!("#{}", expanded.to_ascii_lowercase()))
    } else {
        None
    }
}

fn preview_from_items(items: &[Node], assets: &BTreeMap<String, Asset>) -> BoardPreview {
    let mut ranked: Vec<(f64, String)> = Vec::new();
    for node in items {
        let hash = match node.kind {
            Kind::Image | Kind::Gif => crate::linked_images::display::thumbnail_hash(node),
            Kind::Video => node
                .asset
                .as_deref()
                .and_then(|id| assets.get(id))
                .and_then(|asset| asset.poster.as_deref()),
            _ => None,
        };
        if let Some(hash) = hash.filter(|h| valid_hash(h)) {
            let area = (node.width * node.height).abs();
            ranked.push((area, hash.to_owned()));
        }
    }
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut blobs = Vec::new();
    for (_, hash) in ranked {
        if !blobs.contains(&hash) {
            blobs.push(hash);
            if blobs.len() == 4 {
                break;
            }
        }
    }
    let mut swatches = Vec::new();
    for priority in [0u8, 1, 2] {
        for node in items {
            let bucket = match node.kind {
                Kind::Swatch => 0,
                Kind::Note => 1,
                Kind::Rectangle | Kind::Ellipse | Kind::Frame => 2,
                _ => continue,
            };
            if bucket != priority {
                continue;
            }
            if let Some(hex) = normalized_hex(&node.fill)
                && !swatches.contains(&hex)
            {
                swatches.push(hex);
                if swatches.len() == 4 {
                    break;
                }
            }
        }
        if swatches.len() == 4 {
            break;
        }
    }
    let color = swatches.first().cloned();
    BoardPreview { blobs, swatches, color, tiles: preview_tiles(items, assets) }
}

/// Hash of the image a board's tab favicon is cut from: the largest image/GIF node (the same
/// choice Home's card collage leads with; the earliest in stacking order on a tie), or `None` when
/// the board has no image with a valid blob hash.
pub fn favicon_hash(items: &[&Node]) -> Option<String> {
    let mut best: Option<(f64, &str)> = None;
    for node in items {
        if !matches!(node.kind, Kind::Image | Kind::Gif) {
            continue;
        }
        let Some(hash) = node.asset.as_deref().filter(|h| valid_hash(h)) else {
            continue;
        };
        let area = (node.width * node.height).abs();
        if best.is_none_or(|(a, _)| area > a) {
            best = Some((area, hash));
        }
    }
    best.map(|(_, hash)| hash.to_owned())
}

fn build_index(core: &Core) -> LibraryIndex {
    let mut boards = Vec::new();
    let mut corrupt = Vec::new();
    let ids: std::collections::BTreeSet<String> = core
        .store
        .list("boards")
        .into_iter()
        .filter(|id| valid_id(id))
        .collect();
    for id in ids {
        let meta = json(core, &format!("boards/{id}/board.json"));
        let fallback_title = meta["title"]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(&id)
            .to_owned();
        let Some(bytes) = core.store.read(&format!("boards/{id}/doc.loro")) else {
            corrupt.push(CorruptBoard {
                id,
                title: fallback_title,
                reason: tr("Board file is missing (doc.loro not found).").into_owned(),
            });
            continue;
        };
        let view = match Editor::from_snapshot(&bytes).and_then(|e| e.view()) {
            Ok(view) => view,
            Err(err) => {
                corrupt.push(CorruptBoard {
                    id,
                    title: fallback_title,
                    reason: trf("Board file is damaged: {err}", &[("err", &err.to_string())]),
                });
                continue;
            }
        };
        let assets: BTreeMap<String, Asset> = core
            .store
            .read(&format!("boards/{id}/assets.json"))
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let image_count = view.items.iter().filter(|n| matches!(n.kind, Kind::Image | Kind::Gif)).count();
        let note_count = view.items.iter().filter(|n| matches!(n.kind, Kind::Note)).count();
        let preview = preview_from_items(&view.items, &assets);
        let dropped_map = meta.get("importDropped").and_then(|v| v.as_object());
        let sources = view
            .sources
            .into_iter()
            .map(|src| {
                let dropped_images = dropped_map
                    .and_then(|m| m.get(&src.asset))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                ImportSource {
                    board_id: id.clone(),
                    asset: src.asset,
                    name: src.name,
                    warnings: src.warnings,
                    image_count,
                    note_count,
                    dropped_images,
                }
            })
            .collect();
        boards.push(Summary {
            id: id.clone(),
            title: view.title,
            updated: meta["updated"].as_u64().unwrap_or(0),
            item_count: view.items.len(),
            bytes: disk_usage(core, &format!("boards/{id}")),
            image_count,
            note_count,
            preview,
            sources,
        });
    }
    boards.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.title.cmp(&b.title)));
    corrupt.sort_by(|a, b| a.title.cmp(&b.title).then(a.id.cmp(&b.id)));
    LibraryIndex { epoch: 0, boards, corrupt }
}

fn index(core: &Core) -> LibraryIndex {
    // A standalone core (no workspace session yet) is the only writer of its library, so it keeps
    // its private cache exactly like before. A tab attached to the workspace shares the root with
    // sibling tabs and follows the process-wide generation: their rename, delete or create
    // invalidates this listing on the next read.
    if let Some(cached) = core.library.cache.borrow().as_ref()
        && (core.library.session_id == 0 || cached.epoch == catalog_epoch())
    {
        return cached.clone();
    }
    let epoch = catalog_epoch();
    let mut built = build_index(core);
    built.epoch = epoch;
    *core.library.cache.borrow_mut() = Some(built.clone());
    built
}

/// List readable editor snapshots sorted by last update, then title (cached until invalidated).
pub fn list(core: &Core) -> Vec<Summary> {
    cut!();
    index(core).boards
}

/// List unreadable or damaged board folders on disk so Home can surface them instead of hiding them.
pub fn corrupt_boards(core: &Core) -> Vec<CorruptBoard> {
    cut!();
    index(core).corrupt
}

/// Compute thumbnail preview data (first image blob hashes and palette fills) for one board.
pub fn thumbnail(core: &Core, board_id: &str) -> Option<BoardPreview> {
    cut!();
    if !valid_id(board_id) {
        return None;
    }
    let bytes = core.store.read(&format!("boards/{board_id}/doc.loro"))?;
    let view = Editor::from_snapshot(&bytes).ok()?.view().ok()?;
    let assets: BTreeMap<String, Asset> = core
        .store
        .read(&format!("boards/{board_id}/assets.json"))
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    Some(preview_from_items(&view.items, &assets))
}

/// Retrieve a blob for a specific library board (falling back to global blob storage).
pub fn board_blob(core: &Core, board_id: &str, hash: &str) -> Option<Vec<u8>> {
    if !valid_id(board_id) {
        return None;
    }
    blob_for(core, Some(board_id), hash).or_else(|| crate::trash::blob(core, board_id, hash))
}

/// Read recents with pinned boards first, preserving Studio's seconds-based timestamps.
pub fn recents(core: &Core) -> Vec<Recent> {
    cut!();
    let mut recent: Vec<Recent> = serde_json::from_value(json(core, "studio-sync.json")["recent"].clone())
        .unwrap_or_default();
    recent.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.opened.cmp(&a.opened)));
    recent
}

fn write_recents(core: &Core, recent: &[Recent]) -> Result<()> {
    let mut settings = json(core, "studio-sync.json");
    settings["recent"] = serde_json::to_value(recent)?;
    write_json(core, "studio-sync.json", &settings)
}

fn note_recent(core: &Core, id: &str, title: &str) -> Result<()> {
    let mut recent = recents(core);
    let old = recent.iter().find(|r| r.id == id).cloned().unwrap_or_default();
    recent.retain(|r| r.id != id);
    recent.insert(0, Recent { id: id.into(), title: title.into(), opened: core.device.now_ms() / 1000, ..old });
    // Home lists up to 12 recents; `recentFilesCount` (#109) may ask for more (up to 30).
    let keep = recent_files_count(core).max(12);
    while recent.iter().filter(|r| !r.pinned).count() > keep {
        let Some(index) = recent.iter().rposition(|r| !r.pinned) else { break };
        recent.remove(index);
    }
    write_recents(core, &recent)
}

/// Toggle a recent board's pin, retaining unrelated sync settings.
pub fn toggle_pin(core: &mut Core, id: &str) -> Vec<Effect> {
    cut!();
    let result = (|| -> Result<()> {
        if !recents(core).iter().any(|r| r.id == id)
            && let Some(board) = list(core).iter().find(|b| b.id == id)
        { note_recent(core, id, &board.title)?; }
        let mut recent = recents(core);
        if let Some(board) = recent.iter_mut().find(|r| r.id == id) { board.pinned = !board.pinned; }
        write_recents(core, &recent)
    })();
    view_or_errors(result)
}

/// Clear unpinned recents, preserving pinned boards.
pub fn clear_recent(core: &mut Core) -> Vec<Effect> {
    cut!();
    view_or_errors(write_recents(core, &recents(core).into_iter().filter(|r| r.pinned).collect::<Vec<_>>()))
}

/// Open the newest recent board that is not the one already open (PureRef's File ▸ Open most recent).
///
/// MiRef keeps a board per tab, so the last scene is the newest existing recent that is not current. The
/// open is routed through [`Core::open_or_intent`] so a tabbed desktop host picks the tab, exactly like a
/// click in the board library.
pub fn open_most_recent(core: &mut Core) -> Vec<Effect> {
    cut!();
    let current = core.board_id.clone();
    let existing: std::collections::BTreeSet<String> = list(core).into_iter().map(|board| board.id).collect();
    let next = recents(core)
        .into_iter()
        .find(|recent| existing.contains(&recent.id) && current.as_deref() != Some(recent.id.as_str()));
    match next {
        Some(recent) => core.open_or_intent(crate::OpenSource::Board(recent.id), crate::OpenDisposition::Default),
        None => vec![Effect::Notice(tr("No recent boards").into_owned()), Effect::View],
    }
}

/// Reveal the open board's folder in the OS file manager (PureRef's File ▸ Open scene location).
///
/// Desktop only: the shell resolves `<library>/boards/<id>` for [`Effect::RevealBoard`], and the web shell
/// never receives this action (`Capabilities::allows` gates it on `import && library`).
pub fn open_scene_location(core: &Core) -> Vec<Effect> {
    cut!();
    match core.board_id.clone().filter(|_| core.caps.folder_picker) {
        Some(id) => vec![Effect::RevealBoard(id)],
        None => vec![Effect::Notice(tr("Open a board first to show its location.").into_owned()), Effect::View],
    }
}

fn view_or_errors(result: Result<()>) -> Vec<Effect> {
    match result {
        Ok(()) => vec![Effect::View],
        Err(error) => vec![Effect::Error(error.to_string())],
    }
}

fn errors(result: Result<()>) -> Vec<Effect> {
    result.err().map(|e| Effect::Error(e.to_string())).into_iter().collect()
}

fn persist(core: &Core, id: &str, title: &str, snapshot: &[u8]) -> Result<()> {
    ensure!(valid_id(id), "Invalid board id");
    let path = format!("boards/{id}/board.json");
    let mut meta = json(core, &path);
    meta["id"] = id.into();
    meta["title"] = title.into();
    // Studio only reads created as an opaque string. Use the device time without a native clock.
    if meta["created"].as_str().is_none_or(str::is_empty) {
        meta["created"] = iso_date(core.device.now_ms()).into();
    }
    meta["updated"] = core.device.now_ms().into();
    if meta.get("blob_ext").is_none() { meta["blob_ext"] = serde_json::json!({}); }
    if core.board_id.as_deref() == Some(id)
        && let Some(fill) = &core.library.pending_text_fill
    {
        meta["textFill"] = serde_json::json!(fill);
    }
    core.store.write(&format!("boards/{id}/doc.loro"), snapshot)?;
    if let Ok(snap_v) = crate::doc::end_version(snapshot) {
        clear_pending_edits_if_covered(core, id, &snap_v);
    }
    crate::keep::doc_saved(core, id, snapshot);
    crate::sync::doc_saved(core, id);
    write_json(core, &path, &meta)?;
    invalidate_cache(core);
    Ok(())
}

/// Persist a board snapshot and its `board.json` metadata (used by LAN sync on first and subsequent updates).
pub(crate) fn persist_snapshot(core: &Core, id: &str, title: &str, snapshot: &[u8]) -> Result<()> {
    ensure!(valid_id(id), "Invalid board id");
    let _lock = if core.board_id.as_deref() == Some(id) && core.library.local_lock.is_some() {
        ensure!(has_local_claim(core, id), "{}", tr("View only"));
        ensure!(!locks_supported(core) || read_lock(core, id).is_some_and(|lock| owns_lock(core, &lock)),
            "{}", tr("View only"));
        None
    } else {
        try_claim_board(core, id, core.device.now_ms(), false)
            .map_err(|_| anyhow::anyhow!("{}", tr("View only")))?
    };
    persist(core, id, title, snapshot)
}

/// Record that `snapshot` is already persisted for the currently open board (used after remote sync updates).
pub(crate) fn mark_synced_snapshot(core: &mut Core, snapshot: Vec<u8>) {
    core.library.saved = snapshot.clone();
    core.library.observed = snapshot;
    core.library.dirty = false;
    core.library.save_failed = false;
    core.library.changed_at = None;
    core.library.saved_at = core.device.now_ms();
}

/// Clear in-memory persistence markers for the currently open board (used when discarding unsent local state).
pub(crate) fn clear_open_persistence(core: &mut Core) {
    core.library.saved.clear();
    core.library.observed.clear();
    core.library.dirty = false;
    core.library.save_failed = false;
    core.library.changed_at = None;
}

/// Whether the open board has unpersisted local changes (`dirty` or snapshot differs from last saved).
pub(crate) fn needs_save(core: &Core) -> bool {
    if core.board_id.is_none() || core.library.locked_by.is_some() {
        return false;
    }
    let Some(board) = core.board.as_ref() else {
        return false;
    };
    core.library.dirty
        || core.library.pending_text_fill.is_some()
        || board.snapshot().ok().is_some_and(|snap| snap != core.library.saved)
}

/// Persist the open board's collapsed Layers page IDs into `boards/{id}/board.json`.
pub(crate) fn save_layers_collapsed(core: &mut Core) {
    let Some(id) = core.board_id.clone().filter(|id| valid_id(id)) else {
        return;
    };
    if !can_save_board(core, &id) {
        return;
    }
    let path = format!("boards/{id}/board.json");
    let mut meta = json(core, &path);
    let collapsed: Vec<&str> = core.layers_collapsed.iter().map(String::as_str).collect();
    meta["layersCollapsed"] = serde_json::json!(collapsed);
    let _ = write_json(core, &path, &meta);
}

fn load_layers_collapsed(core: &Core, id: &str) -> std::collections::BTreeSet<String> {
    let meta = json(core, &format!("boards/{id}/board.json"));
    meta.get("layersCollapsed")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Persist the open board's remembered text background fill into `boards/{id}/board.json`.
pub(crate) fn save_board_text_fill(core: &mut Core, fill: String) -> Result<()> {
    let Some(id) = core.board_id.clone().filter(|id| valid_id(id)) else {
        return Ok(());
    };
    core.library.pending_text_fill = Some(fill.clone());
    if !can_save_board(core, &id) {
        anyhow::bail!("{}", tr("Could not save board. Try again."));
    }
    let path = format!("boards/{id}/board.json");
    let mut meta = json(core, &path);
    meta["textFill"] = serde_json::json!(fill);
    write_json(core, &path, &meta)?;
    core.library.pending_text_fill = None;
    Ok(())
}

fn load_board_text_fill(core: &Core, id: &str) -> Option<String> {
    let meta = json(core, &format!("boards/{id}/board.json"));
    meta.get("textFill")
        .and_then(|v| v.as_str())
        .and_then(|raw| crate::edit::parse_hex_color(raw, true, true))
}

fn iso_date(ms: u64) -> String {
    // Gregorian civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let days = (ms / 86_400_000) as i64 + 719468;
    let era = days / 146097;
    let doe = days - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    let seconds = ms / 1000 % 86400;
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds / 3600, seconds / 60 % 60, seconds % 60)
}

fn lock_path(id: &str) -> String {
    format!("boards/{id}/.lock")
}

/// Pre-release builds kept the OS lock inside the board folder; exports still skip a leftover one.
const LEGACY_LOCAL_LOCK_FILE: &str = ".lock.local";

struct LocalBoardLock {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl LocalBoardLock {
    /// Whether the locked handle is still the file at `path`. If the lock file was removed or
    /// replaced, another process can lock the new file, so this claim no longer excludes anyone.
    fn still_at_path(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            match (std::fs::metadata(&self.path), self.file.metadata()) {
                (Ok(on_disk), Ok(held)) => on_disk.dev() == held.dev() && on_disk.ino() == held.ino(),
                _ => false,
            }
        }
        #[cfg(not(unix))]
        {
            // Without a stable file id in std, only the path is checked here; the shared `.lock`
            // heartbeat still catches a second writer.
            let _ = &self.file;
            self.path.is_file()
        }
    }
}

/// The device-local OS lock file of `id` (outside the synced library, see [`Store::local_lock_path`]).
fn local_lock_path(core: &Core, id: &str) -> std::io::Result<Option<std::path::PathBuf>> {
    core.store.local_lock_path(id)
}

fn local_lock(core: &Core, id: &str) -> std::io::Result<Option<LocalBoardLock>> {
    let Some(path) = local_lock_path(core, id)? else {
        return Ok(None);
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Keep the empty sidecar in place. Replacing it would allow a second process to lock a
    // different file while the original handle is still held.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    file.try_lock()?;
    Ok(Some(LocalBoardLock { path, file }))
}

fn has_local_claim(core: &Core, id: &str) -> bool {
    // The shell can change the library root while other tabs still hold their old handles.
    local_lock_path(core, id).is_ok_and(|path| match (path, core.library.local_lock.as_ref()) {
        (None, None) => true,
        (Some(path), Some(claim)) => path == claim.path && claim.still_at_path(),
        _ => false,
    })
}

fn read_lock(core: &Core, id: &str) -> Option<BoardLock> {
    if !valid_id(id) {
        return None;
    }
    core.store.read(&lock_path(id)).and_then(|b| serde_json::from_slice(&b).ok())
}

/// Whether `lock` belongs to another machine or another OS process.
fn is_foreign_lock(core: &Core, lock: &BoardLock) -> bool {
    is_other_process(lock, &core.device.machine_name(), core.device.process_id(), &core.device.node_id())
}

/// Whether this device exposes the identity published in the shared heartbeat.
fn locks_supported(core: &Core) -> bool {
    !(core.device.machine_name().is_empty() && core.device.process_id() == 0)
}

/// Whether `lock` was written by this exact session (same machine, process and session identity).
fn owns_lock(core: &Core, lock: &BoardLock) -> bool {
    !is_foreign_lock(core, lock) && lock.session_id == core.library.session_id
}

/// The lock record this session writes now.
fn own_lock(core: &Core, now: u64) -> BoardLock {
    let pid = core.device.process_id();
    let process_start = match core.device.process_state(pid) {
        ProcessState::Running { started } => started,
        _ => 0,
    };
    BoardLock {
        machine: core.device.machine_name(),
        pid,
        timestamp_ms: now,
        session_id: core.library.session_id,
        node: core.device.node_id(),
        process_start,
        os_locked: core.library.local_lock.is_some(),
    }
}

fn write_lock(core: &mut Core, id: &str, now: u64) -> bool {
    if !has_local_claim(core, id) {
        return false;
    }
    if locks_supported(core) {
        let lock = own_lock(core, now);
        let Ok(bytes) = serde_json::to_vec(&lock) else { return false };
        if core.store.write(&lock_path(id), &bytes).is_err() || read_lock(core, id) != Some(lock) {
            return false;
        }
    }
    core.library.lock_refreshed_at = Some(now);
    true
}

/// Check the shared heartbeat only after obtaining the local claim. A live local writer's OS
/// claim cannot be overridden, even if its heartbeat stopped or the user chose "Open anyway".
fn try_claim_board(core: &Core, id: &str, now: u64, force: bool) -> Result<Option<LocalBoardLock>, String> {
    let local = local_lock(core, id).map_err(|_| lock_owner_name(core, id))?;
    if sibling_board_owner(core, id).is_some() {
        return Err(lock_owner_name(core, id));
    }
    if !force
        && let Some(existing) = read_lock(core, id)
        && !owns_lock(core, &existing)
        && now.saturating_sub(existing.timestamp_ms) < LOCK_STALE_MS
    {
        let node = core.device.node_id();
        if !(local.is_some() && existing.uses_local_claim_on(&node))
            && !existing.holder_is_dead(&node, |pid| core.device.process_state(pid))
        {
            return Err(lock_holder_name(core, Some(&existing)));
        }
    }
    // Pre-release builds left this OS sidecar in the synced board folder. Once this
    // claim has succeeded, it is safe to remove that stale marker.
    let _ = core.store.remove(&format!("boards/{id}/{LEGACY_LOCAL_LOCK_FILE}"));
    Ok(local)
}

fn make_read_only(core: &mut Core, id: &str, owner: String) {
    core.library.locked_by = Some(owner);
    core.library.lock_refreshed_at = None;
    release_board(core, id);
    core.library.local_lock = None;
}

/// Outcome of [`save_for_restart`] for one open board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartSaveOutcome {
    /// No board was open, or the writable board is clean or saved in place.
    Saved,
    /// The board is read-only (viewer access or a confirmed live competing writer) and was skipped.
    Skipped,
}

enum WriteClaim {
    Owned,
    Foreign(String),
    Unverified,
}

/// Whether `lock` proves another live writer currently owns `id`, using the same freshness,
/// local-claim and process-liveness rules as [`try_claim_board`].
fn is_live_competing_lock(core: &Core, id: &str, lock: &BoardLock, local_held: bool) -> bool {
    if owns_lock(core, lock) {
        return false;
    }
    if sibling_board_owner(core, id).is_some() {
        return true;
    }
    let node = core.device.node_id();
    if local_held && lock.uses_local_claim_on(&node) {
        return false;
    }
    lock.blocks(
        &core.device.machine_name(),
        core.device.process_id(),
        &node,
        core.device.now_ms(),
        |pid| core.device.process_state(pid),
    )
}

fn check_write_claim(core: &Core, id: &str) -> WriteClaim {
    let local_ok = has_local_claim(core, id);
    let local_held = local_ok && core.library.local_lock.is_some();
    if local_ok && (core.library.lock_refreshed_at.is_none() || !locks_supported(core)) {
        return WriteClaim::Owned;
    }
    if let Some(lock) = read_lock(core, id) {
        if local_ok && owns_lock(core, &lock) {
            return WriteClaim::Owned;
        }
        if is_live_competing_lock(core, id, &lock, local_held) {
            return WriteClaim::Foreign(lock_holder_name(core, Some(&lock)));
        }
    }
    WriteClaim::Unverified
}

/// A writer validates the recorded owner even between heartbeats, before any save.
///
/// Only a confirmed live competing writer demotes the open board to read-only. A missing drive or
/// unreadable/expired heartbeat leaves `locked_by` clear so pending edits stay dirty for retry.
pub(crate) fn can_save_board(core: &mut Core, id: &str) -> bool {
    if core.library.locked_by.is_some() || core.library.folder_busy {
        return false;
    }
    match check_write_claim(core, id) {
        WriteClaim::Owned => true,
        WriteClaim::Foreign(owner) => {
            make_read_only(core, id, owner);
            false
        }
        WriteClaim::Unverified => false,
    }
}

fn refresh_lock(core: &mut Core, id: &str, now: u64) -> WriteClaim {
    if let Some(owner) = core.library.locked_by.clone() {
        return WriteClaim::Foreign(owner);
    }
    if core.library.folder_busy {
        return WriteClaim::Unverified;
    }
    match check_write_claim(core, id) {
        WriteClaim::Owned => {}
        WriteClaim::Foreign(owner) => {
            make_read_only(core, id, owner.clone());
            return WriteClaim::Foreign(owner);
        }
        WriteClaim::Unverified => return WriteClaim::Unverified,
    }
    if !write_lock(core, id, now) {
        if let WriteClaim::Foreign(owner) = check_write_claim(core, id) {
            make_read_only(core, id, owner.clone());
            return WriteClaim::Foreign(owner);
        }
        return WriteClaim::Unverified;
    }
    WriteClaim::Owned
}

/// Remove this session's lock. A lock owned by a live sibling tab (or another process) is kept.
fn release_lock(core: &Core, id: &str) {
    if !valid_id(id) {
        return;
    }
    if let Some(lock) = read_lock(core, id)
        && owns_lock(core, &lock)
    {
        let _ = core.store.remove(&lock_path(id));
    }
}

pub(crate) fn release_writer(core: &mut Core, id: &str) {
    if core.library.lock_refreshed_at.take().is_some() {
        release_lock(core, id);
    }
    release_board(core, id);
    core.library.local_lock = None;
}

/// Boards currently open by a live session of this process, keyed by board id.
///
/// The `.lock` timestamp recovers ownership from a crashed *process*, but a live tab's heartbeat can
/// pause (laptop resume) without the tab dying. Same-process ownership is resolved through this
/// reservation first, so a staging core can never take a live tab's board over while its heartbeat
/// is late. Session `0` (CLI, web viewer, tests) is never registered, so standalone cores keep the
/// previous single-writer behaviour.
static LIVE_BOARDS: std::sync::Mutex<BTreeMap<String, u64>> =
    std::sync::Mutex::new(BTreeMap::new());

fn live_boards() -> std::sync::MutexGuard<'static, BTreeMap<String, u64>> {
    LIVE_BOARDS.lock().unwrap_or_else(|error| error.into_inner())
}

/// The session of this process that has `board_id` open, when it is not this core's own session.
///
/// The reservation is authoritative only for the same library root: the board's lock file must name
/// the same session. Board ids are generated per root, so an id reused by a different library (a
/// test store, a folder after a switch) must not look like a live tab elsewhere.
fn sibling_board_owner(core: &Core, board_id: &str) -> Option<u64> {
    let owner = live_boards().get(board_id).copied()?;
    if owner == core.library.session_id {
        return None;
    }
    let agrees = read_lock(core, board_id)
        .is_some_and(|lock| !is_foreign_lock(core, &lock) && lock.session_id == owner);
    agrees.then_some(owner)
}

/// Record that this core's session is the writer of `board_id`. Session `0` is never registered.
fn register_board(core: &Core, board_id: &str) {
    if core.library.session_id == 0 || !valid_id(board_id) {
        return;
    }
    live_boards().insert(board_id.to_owned(), core.library.session_id);
}

/// Drop this core's reservation of `board_id` (a sibling's reservation is never touched).
fn release_board(core: &Core, board_id: &str) {
    let mut boards = live_boards();
    if boards.get(board_id) == Some(&core.library.session_id) {
        boards.remove(board_id);
    }
}

/// Refuse an open-board mutation that belongs to another live tab.
///
/// Rename, delete and clean-up read or rewrite the saved document. Running them from the Home tab
/// would overwrite a doc whose owner has newer unsaved edits, and cleanup cannot see the owner's
/// live undo history, so it could delete media that undo still needs. The live owner is the only
/// writer; the workspace focuses that tab instead of mutating from here.
fn board_mutation_lock(core: &mut Core, board_id: &str) -> Result<Option<LocalBoardLock>> {
    board_claim(core, board_id)
}

/// [`board_mutation_lock`] for a board that must already exist. A board another tab or synced
/// device deleted is reported as missing before any claim is taken.
fn existing_board_mutation_lock(core: &mut Core, board_id: &str) -> Result<Option<LocalBoardLock>> {
    ensure!(core.store.exists(&format!("boards/{board_id}/doc.loro")), "{}", tr("Board not found on device"));
    board_claim(core, board_id)
}

pub(crate) fn with_existing_board_claim<T>(
    core: &mut Core, board: &str, action: impl FnOnce(&mut Core) -> Result<T>,
) -> Result<T> {
    let _claim = existing_board_mutation_lock(core, board)?;
    action(core)
}

fn board_claim(core: &mut Core, board_id: &str) -> Result<Option<LocalBoardLock>> {
    if core.board_id.as_deref() == Some(board_id) {
        if core.library.locked_by.is_some() {
            anyhow::bail!("{}", tr("View only"));
        }
        if core.library.folder_busy {
            anyhow::bail!("{}", tr("Could not save board. Try again."));
        }
        match check_write_claim(core, board_id) {
            WriteClaim::Owned => {}
            WriteClaim::Foreign(owner) => {
                make_read_only(core, board_id, owner);
                anyhow::bail!("{}", tr("View only"));
            }
            WriteClaim::Unverified => {
                anyhow::bail!("{}", tr("Could not save board. Try again."));
            }
        }
        if core.library.local_lock.is_some() {
            return Ok(None);
        }
    }
    // Another live tab of this process owns the board. That is not a lack of access: the board is
    // this reader's, just open and being written elsewhere. Say what unblocks it.
    if sibling_board_owner(core, board_id).is_some() {
        return Err(anyhow::anyhow!("{}", tr("Close this board in its other tab first")));
    }
    try_claim_board(core, board_id, core.device.now_ms(), false)
        .map_err(|_| anyhow::anyhow!("{}", tr("View only")))
}

/// Machine name to show for a board another writer holds (falls back to this machine).
fn lock_owner_name(core: &Core, board_id: &str) -> String {
    lock_holder_name(core, read_lock(core, board_id).as_ref())
}

fn lock_holder_name(core: &Core, lock: Option<&BoardLock>) -> String {
    match lock {
        Some(lock) if !lock.machine.trim().is_empty() => lock.machine.trim().to_owned(),
        Some(_) => "another machine".to_owned(),
        None => core.device.machine_name(),
    }
}

/// Set this core's session identity, which the workspace allocates once per live tab.
///
/// A staging core keeps `0` until it is attached, so its later `open`/`close` never takes over or
/// deletes a live tab's `.lock` file, while foreign processes are still detected as before. Attaching
/// to a tab explicitly transfers a verified staging lock to the new identity (same machine and
/// process, lock still written by this session) so the board this core already opened stays owned
/// and is released on close. Once a session identity is attached, the core is one of several tabs
/// sharing the library root and its cached Home listing also follows the process-wide
/// [`catalog_epoch`].
pub fn set_session_id(core: &mut Core, session_id: u64) {
    let previous = core.library.session_id;
    if previous == session_id {
        return;
    }
    if let Some(board) = core.board_id.clone()
        && core.library.lock_refreshed_at.is_some()
        && can_save_board(core, &board)
    {
        release_board(core, &board);
        core.library.session_id = session_id;
        if write_lock(core, &board, core.device.now_ms()) {
            register_board(core, &board);
        } else if let WriteClaim::Foreign(owner) = check_write_claim(core, &board) {
            make_read_only(core, &board, owner);
        } else {
            register_board(core, &board);
        }
    }
    core.library.session_id = session_id;
}

/// This core's session identity (`0` when the shell has not attached it to a tab yet).
pub fn session_id(core: &Core) -> u64 {
    core.library.session_id
}

/// Override a foreign shared-library board lock and open the current board for editing.
///
/// A board owned by another live tab of this process is never taken over: two writers would keep
/// separate undo histories over one document, so the workspace focuses that tab instead.
pub fn open_anyway(core: &mut Core) -> Vec<Effect> {
    cut!();
    if core.library.locked_by.is_none() {
        return Vec::new();
    }
    let Some(id) = core.board_id.clone() else { return Vec::new() };
    open_with_lock(core, &id, true)
}

/// Save the open board in place before an update restart, through the regular save path.
///
/// Only boards confirmed not ours to write are skipped: viewer access, or a fresh live lock
/// another writer holds. A writable board whose library or lock claim cannot be verified now
/// (library drive missing, folder move running, lock file gone, expired/dead foreign heartbeat)
/// returns an error instead of being demoted, so the app never quits for an update with edits only
/// in memory.
///
/// `title` is a board-title field edit not yet committed: it is applied in memory and written by
/// this one save (never applied when a competing writer already holds the board).
pub fn save_for_restart(core: &mut Core, title: Option<&str>) -> Result<RestartSaveOutcome> {
    let Some(id) = core.board_id.clone() else { return Ok(RestartSaveOutcome::Saved) };
    if crate::sync::read_only(core) {
        return Ok(RestartSaveOutcome::Skipped);
    }
    let title = title.map(str::trim).filter(|title| {
        !title.is_empty() && core.caps.edit && core.board.as_ref().is_some_and(|board| board.title() != *title)
    });
    if !needs_save(core) && title.is_none() {
        if !core.library.folder_busy
            && let WriteClaim::Foreign(owner) = check_write_claim(core, &id)
        {
            make_read_only(core, &id, owner);
            return Ok(RestartSaveOutcome::Skipped);
        }
        return Ok(RestartSaveOutcome::Saved);
    }
    if core.library.folder_busy {
        if let (Some(title), Some(board)) = (title, core.board.as_mut()) {
            board.commit(Command::Rename { title: title.into() })?;
            core.library.dirty = true;
        }
        anyhow::bail!("{}", tr("Could not save board. Try again."));
    }
    match check_write_claim(core, &id) {
        WriteClaim::Owned => {}
        WriteClaim::Foreign(owner) => {
            // Another live writer took the board: demote without applying the skipped title.
            make_read_only(core, &id, owner);
            return Ok(RestartSaveOutcome::Skipped);
        }
        WriteClaim::Unverified => {
            if let (Some(title), Some(board)) = (title, core.board.as_mut()) {
                board.commit(Command::Rename { title: title.into() })?;
                core.library.dirty = true;
            }
            anyhow::bail!("{}", tr("Could not save board. Try again."));
        }
    }
    if let (Some(title), Some(board)) = (title, core.board.as_mut()) {
        board.commit(Command::Rename { title: title.into() })?;
        core.library.dirty = true;
    }
    save_result(core)?;
    if core.library.locked_by.is_some() {
        return Ok(RestartSaveOutcome::Skipped);
    }
    if let Some(title) = title {
        // The board is saved; a stale recents title is cosmetic and must not block the restart.
        let _ = note_recent(core, &id, title);
        invalidate_cache(core);
    }
    Ok(RestartSaveOutcome::Saved)
}

/// Persist the current board atomically through the shell; dirty state clears only on success.
pub fn save_result(core: &mut Core) -> Result<()> {
    let Some(id) = core.board_id.clone() else { return Ok(()) };
    if core.board.is_none() || core.library.locked_by.is_some() || core.library.folder_busy {
        return Ok(());
    }
    match check_write_claim(core, &id) {
        WriteClaim::Owned => {}
        WriteClaim::Foreign(owner) => {
            make_read_only(core, &id, owner);
            return Ok(());
        }
        WriteClaim::Unverified => {
            anyhow::bail!("{}", tr("Could not save board. Try again."));
        }
    }
    let Some(board) = core.board.as_ref() else { return Ok(()) };
    let snapshot = board.snapshot()?;
    persist(core, &id, board.title(), &snapshot)?;
    if core.comments_dirty {
        save_comments(core)?;
    }
    core.library.pending_text_fill = None;
    core.library.saved = snapshot.clone();
    core.library.observed = snapshot;
    core.library.saved_at = core.device.now_ms();
    core.library.changed_at = None;
    core.library.dirty = false;
    core.library.save_failed = false;
    if core.library.assets_unflushed {
        flush_assets(core)?;
    }
    Ok(())
}

/// Persist the open board's [`CommentsDoc`] to `boards/<id>/comments.loro`.
pub(crate) fn save_comments(core: &mut Core) -> Result<()> {
    let Some(id) = core.board_id.clone() else { return Ok(()) };
    if core.comments_load_failed || core.library.locked_by.is_some() || core.library.folder_busy {
        return Ok(());
    }
    match check_write_claim(core, &id) {
        WriteClaim::Owned => {}
        WriteClaim::Foreign(owner) => {
            make_read_only(core, &id, owner);
            return Ok(());
        }
        WriteClaim::Unverified => {
            anyhow::bail!("{}", tr("Could not save board. Try again."));
        }
    }
    let Some(comments) = core.comments.as_ref() else { return Ok(()) };
    let path = format!("boards/{id}/comments.loro");
    if !comments.is_empty() || core.comments_dirty || core.store.exists(&path) {
        let bytes = comments.snapshot()?;
        core.store.write(&path, &bytes)?;
        core.comments_dirty = false;
        invalidate_cache(core);
    }
    Ok(())
}

const PENDING_EDITS_FILE: &str = "pending.loro";

pub(crate) fn pending_edits_path(id: &str) -> String {
    format!("boards/{id}/{PENDING_EDITS_FILE}")
}

/// Record local edits since the last confirmed `doc.loro` snapshot in `boards/<id>/pending.loro`.
/// Skips read-only/locked boards, empty deltas, or boards without a saved snapshot base.
pub(crate) fn record_pending_edits(core: &Core, id: &str) {
    if !valid_id(id)
        || core.board_id.as_deref() != Some(id)
        || core.library.locked_by.is_some()
        || core.library.folder_busy
        || core.library.saved.is_empty()
    {
        return;
    }
    let Some(board) = core.board.as_ref() else { return };
    let Ok(base) = crate::doc::end_version(&core.library.saved) else { return };
    let version = board.version();
    if crate::sync::same_version(&base, &version) {
        return;
    }
    let Ok(bytes) = board.updates_since(&base) else { return };
    if bytes.is_empty() {
        return;
    }
    let path = pending_edits_path(id);
    if core.store.read(&path).as_deref() == Some(bytes.as_slice()) {
        return;
    }
    let _ = core.store.write(&path, &bytes);
}

/// Remove `boards/<id>/pending.loro` only when `covered_version` holds every operation inside it
/// (or when the file is unreadable/corrupt).
pub(crate) fn clear_pending_edits_if_covered(core: &Core, id: &str, covered_version: &[u8]) {
    if !valid_id(id) {
        return;
    }
    let path = pending_edits_path(id);
    if !core.store.exists(&path) {
        return;
    }
    let covered = match core.store.read(&path) {
        Some(bytes) => match crate::doc::end_version(&bytes) {
            Ok(end) => crate::keep::includes(covered_version, &end),
            Err(_) => true,
        },
        None => false,
    };
    if covered {
        let _ = core.store.remove(&path);
    }
}

/// Replay any saved `boards/<id>/pending.loro` updates onto `board`. Returns `true` if new ops
/// were imported. Never removes the pending file; it is cleared only after a confirmed save or ack.
pub(crate) fn replay_pending_edits(core: &Core, id: &str, board: &mut Board) -> bool {
    if !valid_id(id) {
        return false;
    }
    let path = pending_edits_path(id);
    let Some(bytes) = core.store.read(&path) else { return false };
    let before = board.version();
    if board.import_batch(&[bytes]).is_err() {
        return false;
    }
    !crate::sync::same_version(&before, &board.version())
}

/// Save a board, then update version history. History failures never undo the board save.
pub fn save(core: &mut Core) -> Vec<Effect> {
    let was_writable = core.library.locked_by.is_none();
    match save_result(core) {
        Ok(()) if core.library.locked_by.is_some() && was_writable => vec![Effect::View],
        Ok(()) if core.library.locked_by.is_some() || core.library.folder_busy => Vec::new(),
        Ok(()) => versions::note_saved(core),
        Err(error) => {
            if let Some(id) = core.board_id.clone() {
                record_pending_edits(core, &id);
            }
            core.library.save_failed = true;
            vec![Effect::Error(error.to_string()), Effect::View]
        }
    }
}

/// Save on a tick after the one-second delay, also detecting commands that bypass the dirty flag.
pub fn tick(core: &mut Core) -> Vec<Effect> {
    cut!();
    if core.board.is_none() || core.library.locked_by.is_some() || core.library.folder_busy {
        return Vec::new();
    }
    let now = core.device.now_ms();
    if let Some(id) = core.board_id.clone()
        && core.library.lock_refreshed_at.is_some_and(|timestamp| now.saturating_sub(timestamp) >= LOCK_REFRESH_MS)
        && matches!(refresh_lock(core, &id, now), WriteClaim::Foreign(_))
    {
        return vec![Effect::View];
    }
    let board = core.board.as_ref().unwrap();
    let snapshot = match board.snapshot() {
        Ok(bytes) => bytes,
        Err(error) => return vec![Effect::Error(error.to_string())],
    };
    if snapshot != core.library.observed {
        core.library.observed = snapshot.clone();
        core.library.dirty |= snapshot != core.library.saved;
        // The shell's tick is the first observation of the committed change.
        core.library.changed_at = Some(now.saturating_sub(1000));
    }
    if (core.library.dirty || core.library.pending_text_fill.is_some() || core.comments_dirty)
        && now.saturating_sub(core.library.changed_at.unwrap_or(core.library.saved_at)) >= 1000
    { save(core) } else { Vec::new() }
}

/// Load a library snapshot and emit the ordinary Open effects plus BoardChanged.
pub fn open(core: &mut Core, id: &str) -> Vec<Effect> {
    cut!();
    open_with_lock(core, id, false)
}

fn open_with_lock(core: &mut Core, id: &str, force: bool) -> Vec<Effect> {
    let result = (|| -> Result<Vec<Effect>> {
        ensure!(valid_id(id), "Invalid board id");
        // Save first: reopening the same board must read the latest snapshot.
        let prev_id = core.board_id.clone();
        if prev_id.is_some() && core.library.locked_by.is_none() {
            save_result(core)?;
        }
        let now = core.device.now_ms();
        let path = format!("boards/{id}/doc.loro");
        ensure!(core.store.exists(&path), "Board not found on device");
        let keep_writer = prev_id.as_deref() == Some(id) && core.library.lock_refreshed_at.is_some();
        let claim = if keep_writer { Ok(None) } else { try_claim_board(core, id, now, force) };
        if force && claim.is_err() {
            return Ok(vec![Effect::Error(tr("View only").into_owned()), Effect::View]);
        }
        // Read after the claim so a local writer cannot save between this read and our claim.
        let bytes = core.store.read(&path).context("Board not found on device")?;
        let mut board = Board::from_snapshot(&bytes, core.seed)?;
        let replayed = replay_pending_edits(core, id, &mut board);
        if let Some(prev) = prev_id.as_deref().filter(|prev| *prev != id) {
            release_writer(core, prev);
        }
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(Event::Open(board), &state);
        core.board_id = Some(id.into());
        core.layers_collapsed = load_layers_collapsed(core, id);
        core.board_text_fill = load_board_text_fill(core, id);
        core.library.saved = bytes.clone();
        core.library.observed = bytes;
        core.library.dirty = replayed;
        core.library.save_failed = false;
        core.library.changed_at = None;
        core.library.saved_at = now;
        if !keep_writer {
            start_writer(core, id, now, claim);
        }
        if let Err(err) = load_and_migrate_comments(core, id) {
            effects.push(Effect::Error(err.to_string()));
        }
        core.library.assets = read_asset_catalog(core, id).unwrap_or_default();
        core.library.assets_base = core.library.assets.clone();
        crate::sync::load_pending_uploads(core, id);
        core.dialog = None;
        core.popover = None;
        effects.push(Effect::BoardChanged);
        effects.extend(versions::opened(core));
        effects.extend(crate::linked_images::on_board_opened(core));
        if core.library.locked_by.is_none()
            && let Err(error) = note_recent(core, id, core.board.as_ref().unwrap().title())
        {
            effects.push(Effect::Error(error.to_string()));
        }
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

pub(crate) fn load_and_migrate_comments(core: &mut Core, id: &str) -> Result<()> {
    let rev = core.open_access_rev();
    let path = format!("boards/{id}/comments.loro");
    let mut comments = if core.store.exists(&path) {
        let Some(bytes) = core.store.read(&path) else {
            // The file exists but cannot be read: never leave the empty doc from `Event::Open` armed to overwrite it.
            core.comments = None;
            core.comments_dirty = false;
            core.comments_load_failed = true;
            anyhow::bail!("Could not read comments snapshot");
        };
        match CommentsDoc::from_snapshot(&bytes, Some(id), None) {
            Ok(doc) => {
                core.comments_load_failed = false;
                doc
            }
            Err(err) => {
                core.comments = None;
                core.comments_dirty = false;
                core.comments_load_failed = true;
                return Err(err).context("Could not load comments snapshot");
            }
        }
    } else {
        core.comments_load_failed = false;
        match CommentsDoc::new_with_device(id, &mut core.device, rev) {
            Ok(doc) => doc,
            Err(err) => {
                core.comments = None;
                core.comments_dirty = false;
                return Err(err);
            }
        }
    };
    let can_migrate = !crate::sync::read_only(core) && core.library.locked_by.is_none();
    let migrated = if can_migrate
        && let Some(board) = core.board.as_ref()
    {
        op_sign::with_device_signing(&mut core.device, rev, || comments.migrate_from_board(board))?
    } else {
        false
    };
    core.comments = Some(comments);
    core.comments_dirty = migrated;
    if migrated {
        save_comments(core)?;
    }
    Ok(())
}

fn start_writer(core: &mut Core, id: &str, now: u64, claim: Result<Option<LocalBoardLock>, String>) {
    let owner = match claim {
        Ok(local) => {
            core.library.local_lock = local;
            if write_lock(core, id, now) {
                core.library.locked_by = None;
                register_board(core, id);
                return;
            }
            lock_owner_name(core, id)
        }
        Err(owner) => owner,
    };
    make_read_only(core, id, owner);
}

pub(crate) fn claim_open_board(core: &mut Core, id: &str) {
    if core.library.lock_refreshed_at.is_some() {
        can_save_board(core, id);
        return;
    }
    let now = core.device.now_ms();
    let claim = try_claim_board(core, id, now, false);
    start_writer(core, id, now, claim);
}

pub(crate) fn fresh_id(core: &mut Core) -> String {
    loop {
        core.library.next_id += 1;
        let id = format!("{:016x}-{:016x}-{}", core.device.now_ms(), core.seed, core.library.next_id);
        if core.store.read(&format!("boards/{id}/doc.loro")).is_none() { return id }
    }
}

fn create_items(core: &mut Core, title: &str, items: Vec<Node>) -> Result<String> {
    let id = fresh_id(core);
    let untitled = tr("Untitled board");
    let title = if title.trim().is_empty() { untitled.as_ref() } else { title.trim() };
    let mut editor = Editor::new(&id, title)?;
    if !items.is_empty() { editor.execute(Command::Put { items })?; }
    persist(core, &id, title, &editor.snapshot()?)?;
    Ok(id)
}

/// Create a deterministic board for a shell screen fixture.
pub fn create_fixture(core: &mut Core, title: &str, items: Vec<Node>) -> Vec<Effect> {
    cut!();
    match create_items(core, title, items) {
        Ok(id) => open(core, &id),
        Err(error) => vec![Effect::Error(error.to_string())],
    }
}


/// Create and open an empty board, or a Studio template (`three-pages`, `web`, `hyper-casual`, `demo`).
pub fn create(core: &mut Core, title: &str, template: &str) -> Vec<Effect> {
    let demo_title = tr("Demo board");
    let untitled = tr("Untitled board");
    let resolved = if template == "demo"
        && (title.trim().is_empty() || title == "Untitled board" || title == untitled.as_ref())
    {
        demo_title.as_ref()
    } else {
        title
    };
    let result = template_items(template).and_then(|items| create_items(core, resolved, items));
    match result { Ok(id) => open(core, &id), Err(e) => vec![Effect::Error(e.to_string())] }
}

/// Rename a library board, saving document and metadata together through the port.
pub fn rename(core: &mut Core, id: &str, title: &str) -> Vec<Effect> {
    cut!();
    let result = (|| -> Result<()> {
        ensure!(valid_id(id), "Invalid board id");
        let _lock = existing_board_mutation_lock(core, id)?;
        let title = title.trim();
        ensure!(!title.is_empty(), "{}", tr("Give this board a name."));
        if core.board_id.as_deref() == Some(id) {
            ensure!(!crate::sync::read_only(core), "{}", tr("View only"));
            core.board.as_mut().context(tr("No board is open."))?.commit(Command::Rename { title: title.into() })?;
            core.library.dirty = true;
            save_result(core)?;
        } else {
            let bytes = core.store.read(&format!("boards/{id}/doc.loro")).context(tr("Board not found on device"))?;
            let mut editor = Editor::from_snapshot(&bytes)?;
            editor.execute(Command::Rename { title: title.into() })?;
            persist(core, id, title, &editor.snapshot()?)?;
        }
        note_recent(core, id, title)
    })();
    let mut effects = errors(result);
    if effects.is_empty() {
        invalidate_cache(core);
        if core.board_id.as_deref() == Some(id) {
            effects.extend(versions::note_saved(core));
            effects.push(Effect::BoardChanged);
            effects.push(Effect::View);
        } else {
            effects.push(Effect::View);
        }
    }
    effects
}

/// Duplicate a library board (document, assets, and blobs) into a new board on this device.
pub fn duplicate_board(core: &mut Core, id: &str) -> Vec<Effect> {
    cut!();
    match copy_as_new(core, id, None) {
        Ok((_, title)) => vec![Effect::Notice(trf("Duplicated as {title}", &[("title", &title)])), Effect::View],
        Err(error) => vec![Effect::Error(error.to_string())],
    }
}

fn save_open(core: &mut Core, id: &str) -> Result<()> {
    if core.board_id.as_deref() == Some(id) && (core.library.dirty || core.comments_dirty) {
        save_result(core)?;
        if core.comments_dirty { save_comments(core)?; }
    }
    Ok(())
}

/// Copy board `id` into a new board that is only this person's: its id and title. Without a `title` the copy says that
/// it is one. With one it is the same board under a new id (the old one goes): history and links to files come along.
pub(crate) fn copy_as_new(core: &mut Core, id: &str, title: Option<&str>) -> Result<(String, String)> {
    ensure!(!crate::EMBED, "No library");
    ensure!(valid_id(id), "Invalid board id");
    save_open(core, id)?;
    copy_folder(core, id, &format!("boards/{id}"), title)
}

/// [`copy_as_new`] of board `id` whose files are in the folder `src`.
pub(crate) fn copy_folder(core: &mut Core, id: &str, src: &str, title: Option<&str>) -> Result<(String, String)> {
    let mut bytes = core.store.read(&format!("{src}/doc.loro")).context(tr("Board not found on device"))?;
    // Edits a failed save left beside the document.
    if let Some(pending) = core.store.read(&format!("{src}/{PENDING_EDITS_FILE}")) {
        let mut board = Board::from_snapshot(&bytes, core.seed)?;
        if board.import_batch(&[pending]).is_ok() { bytes = board.snapshot()?; }
    }
    let view = Editor::from_snapshot(&bytes)?.view()?;
    let new_id = fresh_id(core);
    let untitled = tr("Untitled board");
    let base_title = if view.title.trim().is_empty() { untitled.as_ref() } else { view.title.trim() };
    let new_title = match title {
        Some(_) => base_title.to_owned(),
        None => trf("{title} copy", &[("title", base_title)]),
    };
    let mut items = view.items.clone();
    let dst_links = if title.is_some() { Default::default() } else {
        crate::linked_images::manage::rekey_links_for_duplicate(core, id, &mut items)
    };
    let mut editor = Editor::new(&new_id, &new_title)?;
    if !items.is_empty() {
        editor.execute(Command::Put { items })?;
    }
    if !view.groups.is_empty() {
        editor.execute(Command::PutGroups { groups: view.groups.clone() })?;
    }
    if !view.comment.is_empty() {
        editor.execute(Command::Comment { comment: view.comment.clone() })?;
    }
    let src_comments = if core.board_id.as_deref() == Some(id) {
        if core.comments_load_failed {
            anyhow::bail!("Comments snapshot could not be loaded");
        }
        core.comments
            .as_ref()
            .map(|c| c.snapshot().and_then(|b| CommentsDoc::from_snapshot(&b, Some(id), None)))
            .transpose()?
    } else {
        let path = format!("{src}/comments.loro");
        if core.store.exists(&path) {
            let b = core.store.read(&path).context("Could not read comments snapshot")?;
            Some(CommentsDoc::from_snapshot(&b, Some(id).filter(|id| valid_id(id)), None)?)
        } else {
            None
        }
    };
    let cloned_comments = if let Some(src_c) = src_comments {
        op_sign::with_device_signing(&mut core.device, 0, || {
            src_c.clone_for_board(&new_id, Some(&view), None)
        })?
    } else {
        let empty = CommentsDoc::new_with_device(id, &mut core.device, 0)?;
        op_sign::with_device_signing(&mut core.device, 0, || {
            empty.clone_for_board(&new_id, Some(&view), None)
        })?
    };
    let assets: BTreeMap<String, Asset> = core
        .store
        .read(&format!("{src}/assets.json"))
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let mut copied_blobs = std::collections::BTreeSet::new();
    for blob_name in core.store.list(&format!("{src}/blobs")) {
        if valid_hash(&blob_name)
            && let Some(data) = core.store.read(&format!("{src}/blobs/{blob_name}"))
        {
            write_blob(core, Some(&new_id), &blob_name, &data)?;
            copied_blobs.insert(blob_name);
        }
    }
    for hash in assets.keys() {
        if valid_hash(hash)
            && !copied_blobs.contains(hash)
            && let Some(data) = board_blob(core, id, hash)
        {
            write_blob(core, Some(&new_id), hash, &data)?;
            copied_blobs.insert(hash.clone());
        }
    }
    if !assets.is_empty() {
        write_json(core, &format!("boards/{new_id}/assets.json"), &assets)?;
    }
    persist(core, &new_id, &new_title, &editor.snapshot()?)?;
    if !dst_links.links.is_empty() {
        crate::linked_images::write_links(core.store.as_ref(), &new_id, &dst_links)?;
    }
    if !cloned_comments.is_empty() {
        core.store
            .write(&format!("boards/{new_id}/comments.loro"), &cloned_comments.snapshot()?)?;
    }
    let src_meta = json(core, &format!("{src}/board.json"));
    let dropped = src_meta.get("importDropped").filter(|v| v.is_object());
    let text_fill = src_meta.get("textFill").filter(|v| v.is_string());
    if dropped.is_some() || text_fill.is_some() {
        let mut dst_meta = json(core, &format!("boards/{new_id}/board.json"));
        if let Some(dropped) = dropped {
            dst_meta["importDropped"] = dropped.clone();
        }
        if let Some(text_fill) = text_fill {
            dst_meta["textFill"] = text_fill.clone();
        }
        write_json(core, &format!("boards/{new_id}/board.json"), &dst_meta)?;
        invalidate_cache(core);
    }
    if title.is_some() {
        for name in core.store.list(&format!("{src}/versions")) {
            if let Some(bytes) = core.store.read(&format!("{src}/versions/{name}")) {
                core.store.write(&format!("boards/{new_id}/versions/{name}"), &bytes)?;
            }
        }
        if let Some(bytes) = core.store.read(&format!("{src}/links.json")) {
            core.store.write(&crate::linked_images::links_path(&new_id), &bytes)?;
        }
    }
    Ok((new_id, new_title))
}

/// Whether [`delete`] would go through now: the board is here, and no other tab or device holds it.
pub(crate) fn can_delete(core: &mut Core, id: &str) -> Result<()> {
    ensure!(valid_id(id), "Invalid board id");
    existing_board_mutation_lock(core, id).map(drop)
}

/// Where a deleted board goes.
enum Bin {
    /// Nowhere: it was never this person's, or they said "forever".
    None,
    Trash(crate::trash::Kind),
}

/// Delete the board folder for good and forget its access record and recent entry.
pub fn delete(core: &mut Core, id: &str) -> Vec<Effect> {
    cut!();
    remove_board(core, id, Bin::None)
}

/// Move a board to the trash, see [`crate::trash`].
pub(crate) fn trash(core: &mut Core, id: &str, kind: crate::trash::Kind) -> Vec<Effect> {
    cut!();
    // What was drawn in the last second goes with it. A board that cannot be saved is kept as it is on disk.
    let _ = save_open(core, id);
    remove_board(core, id, Bin::Trash(kind))
}

fn remove_board(core: &mut Core, id: &str, bin: Bin) -> Vec<Effect> {
    let result = (|| -> Result<()> {
        ensure!(valid_id(id), "Invalid board id");
        let lock = existing_board_mutation_lock(core, id)?;
        // Let go of every OS claim before removing the folder: no open handle may keep any part
        // of it busy, and the board must not stay locked once it is gone.
        drop(lock);
        let was_writer = core.board_id.as_deref() == Some(id) && core.library.local_lock.is_some();
        if core.board_id.as_deref() == Some(id) {
            release_writer(core, id);
        } else {
            release_board(core, id);
        }
        let gone = match &bin {
            Bin::None => core.store.remove(&format!("boards/{id}")).map_err(Into::into),
            Bin::Trash(kind) => crate::trash::put(core, id, kind),
        };
        if let Err(error) = gone {
            if was_writer && core.store.exists(&format!("boards/{id}/doc.loro")) {
                claim_open_board(core, id);
            }
            return Err(error);
        }
        core.sync.pending_blobs.remove(id);
        crate::sync::clear_held_updates(core, id);
        access::forget(core, id);
        let mut recent = recents(core);
        recent.retain(|r| r.id != id);
        write_recents(core, &recent)?;
        invalidate_cache(core);
        Ok(())
    })();
    let mut effects = errors(result);
    if effects.is_empty() {
        if core.board_id.as_deref() == Some(id) {
            let search = std::mem::take(&mut core.library.search);
            let show_all_boards = core.library.show_all_boards;
            // The session identity outlives the board: this core keeps owning its next lock.
            let session_id = core.library.session_id;
            core.board = None;
            core.comments = None;
            core.comments_dirty = false;
            core.comments_load_failed = false;
            core.board_id = None;
            core.focus.clear();
            core.selection.clear();
            core.library = State { search, show_all_boards, session_id, ..State::default() };
            core.versions = versions::State::default();
            core.dialog = None;
            // The board those downloads and decoders belonged to is gone: forget them exactly as
            // opening another board does, so a late reply cannot surface on whatever opens next.
            effects.extend(crate::media::reset(core));
            effects.push(Effect::BoardChanged);
            effects.push(Effect::Selection);
        } else {
            effects.push(Effect::View);
        }
    }
    effects
}

/// Reset library state for a board opened without a local snapshot, keeping this core's identity.
///
/// Opening an invitation for a board with no saved `doc.loro` replaces the library state. The
/// per-instance session identity is not board data: dropping it would make the tab's next `.lock`
/// session-0 again and two cores could compare as the same owner. Call this instead of
/// `Default::default()` whenever the state is reset for a still-live core.
pub(crate) fn reset_state_keeping_session(core: &mut Core) {
    let session_id = core.library.session_id;
    core.library = State { session_id, ..State::default() };
    core.versions = versions::State::default();
}

/// Create and open a fresh `"Untitled board"` when dropping media onto the Home screen.
pub(crate) fn create_empty_and_open(core: &mut Core) -> Result<Vec<Effect>> {
    let title = tr("Untitled board");
    let id = create_items(core, title.as_ref(), Vec::new())?;
    Ok(open(core, &id))
}

/// Probe a media file's real MIME and upright natural size from its header, or `None` when the
/// bytes are not a recognised image/video or the image header is malformed or truncated.
///
/// Images use [`ref_pur::probe`]: EXIF/`irot` turns swap the axes once (a mirror alone does
/// not), AVIF/HEIC read the primary item even when `meta` follows `mdat`, and SVG resolves its
/// intrinsic viewport. Video keeps its container size (or a 1280 × 720 placeholder).
pub fn probe_media(bytes: &[u8]) -> Option<(String, f64, f64)> {
    if let Some(p) = ref_pur::probe::probe(bytes) {
        let (w, h) = p.upright();
        return Some((p.mime.to_owned(), w as f64, h as f64));
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && ref_pur::probe::bmff_image_mime(bytes).is_none() {
        let (w, h) = mp4_dims(bytes).unwrap_or((1280., 720.));
        return Some(("video/mp4".into(), w, h));
    }
    if bytes.starts_with(b"\x1a\x45\xdf\xa3") {
        return Some(("video/webm".into(), 1280., 720.));
    }
    None
}

/// [`probe_media`], or `application/octet-stream` with no size for an unreadable header, so
/// prepared imports refuse a malformed file instead of placing it at an invented size.
pub fn probe_or_unknown(bytes: &[u8]) -> (String, f64, f64) {
    probe_media(bytes).unwrap_or_else(|| ("application/octet-stream".into(), 0., 0.))
}

/// Detect Studio's supported image and video formats without decoding an entire image.
///
/// Compatibility facade over [`probe_media`] for callers that need a size even for an
/// unreadable header (stored legacy blobs, exports): those keep their sniffed MIME with a
/// 512 × 512 placeholder. New imports use [`probe_media`] and reject malformed headers.
pub fn sniff_mime_and_dims(bytes: &[u8]) -> (String, f64, f64) {
    if let Some(found) = probe_media(bytes) {
        return found;
    }
    let mime = ref_pur::probe::bmff_image_mime(bytes)
        .map(str::to_owned)
        .or_else(|| image::guess_format(bytes).ok().map(|f| f.to_mime_type().to_owned()))
        .unwrap_or_else(|| "application/octet-stream".into());
    (mime, 512., 512.)
}

/// The first video track's display size from an MP4's `moov/trak/tkhd` box (16.16 fixed width and height at its end).
fn mp4_dims(bytes: &[u8]) -> Option<(f64, f64)> {
    fn boxes(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
        let mut at = 0usize;
        std::iter::from_fn(move || {
            let head = data.get(at..at + 8)?;
            let mut size = u32::from_be_bytes(head[..4].try_into().ok()?) as usize;
            let mut body = at + 8;
            if size == 1 {
                size = usize::try_from(u64::from_be_bytes(data.get(at + 8..at + 16)?.try_into().ok()?)).ok()?;
                body = at + 16;
            } else if size == 0 {
                size = data.len() - at;
            }
            let end = at.checked_add(size).filter(|&e| e <= data.len() && size >= body - at)?;
            let item = (&head[4..8], &data[body..end]);
            at = end;
            Some(item)
        })
    }
    let moov = boxes(bytes).find(|(kind, _)| *kind == b"moov")?.1;
    boxes(moov).filter(|(kind, _)| *kind == b"trak").find_map(|(_, trak)| {
        let tkhd = boxes(trak).find(|(kind, _)| *kind == b"tkhd")?.1;
        let tail = tkhd.get(tkhd.len().checked_sub(8)?..)?;
        let w = u32::from_be_bytes(tail[..4].try_into().ok()?) as f64 / 65536.;
        let h = u32::from_be_bytes(tail[4..].try_into().ok()?) as f64 / 65536.;
        (w >= 1. && h >= 1.).then_some((w, h))
    })
}

/// Whether `hash` is a 64-character hex content digest safe for blob storage paths.
pub fn valid_blob_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Canonical relative store path for a blob: `boards/<id>/blobs/<hash>` for a board,
/// or `blobs/<hash>` when no library board is open.
pub fn blob_path(board_id: Option<&str>, hash: &str) -> Option<String> {
    if !valid_blob_hash(hash) {
        return None;
    }
    match board_id {
        Some(id) if valid_id(id) || is_page_import_staging(id) => Some(format!("boards/{id}/blobs/{hash}")),
        Some(_) => None,
        None => Some(format!("blobs/{hash}")),
    }
}

/// Legacy global blob path read as a fallback for data written by older versions.
pub fn legacy_blob_path(hash: &str) -> Option<String> {
    valid_blob_hash(hash).then(|| format!("blobs/{hash}"))
}

pub(crate) fn write_blob(core: &Core, board_id: Option<&str>, hash: &str, bytes: &[u8]) -> Result<()> {
    let path = blob_path(board_id, hash).context("Invalid blob path")?;
    core.store.write(&path, bytes)?;
    core.invalidate_adjust_histogram(hash);
    Ok(())
}

/// Publish a content-addressed blob unless a complete copy is already stored, and report whether the
/// store wrote it.
///
/// The store makes the reuse decision (see [`crate::Store::publish_blob`]), so every backend keeps its
/// own side effects and repairs a partial file instead of trusting the path's existence.
pub(crate) fn publish_blob(core: &Core, board_id: Option<&str>, hash: &str, bytes: &[u8]) -> Result<bool> {
    let path = blob_path(board_id, hash).context("Invalid blob path")?;
    let written = core.store.publish_blob(&path, bytes)?;
    if written {
        core.invalidate_adjust_histogram(hash);
    }
    Ok(written)
}

/// Whether `hash` is stored under the board's canonical blob path or the legacy global path.
pub(crate) fn has_blob(core: &Core, board_id: Option<&str>, hash: &str) -> bool {
    let Some(primary) = blob_path(board_id, hash) else { return false };
    core.store.exists(&primary)
        || (board_id.is_some()
            && legacy_blob_path(hash).is_some_and(|legacy| core.store.exists(&legacy)))
}

/// One media asset the open board still references while its blob is not stored on this device.
#[derive(Clone, Debug, PartialEq)]
pub struct MissingMedia {
    /// Content hash the items point at.
    pub hash: String,
    /// Original file name from the asset catalog, falling back to the item name.
    pub name: String,
    /// Board items using the missing asset.
    pub items: Vec<String>,
}

/// List every asset the open board references whose blob is not in the store, in board order.
///
/// PureRef's Images ▸ Relink missing images repairs media that is referenced but absent on disk; MiRef
/// embeds media, so this is only reachable after a partial sync, import or store repair.
pub fn missing_media(core: &Core) -> Vec<MissingMedia> {
    cut!();
    let Some(board) = &core.board else { return Vec::new() };
    let can_link = core.board_id.as_deref().is_some_and(|id| crate::linked_images::link_allowed(core, id));
    let mut out: BTreeMap<String, MissingMedia> = BTreeMap::new();
    for node in board.items() {
        let Some(hash) = node.asset.as_deref().filter(|hash| valid_blob_hash(hash)) else { continue };
        // Linked items with a local entry (and PreviewOnly items when Link is allowed) are repaired
        // through `linked_images::manage`, not embedded-blob relink.
        match crate::linked_images::storage_of(core, node) {
            crate::linked_images::ItemStorage::Linked(_) => continue,
            crate::linked_images::ItemStorage::PreviewOnly if can_link => continue,
            _ => {}
        }
        if has_blob(core, core.board_id.as_deref(), hash) { continue; }
        let entry = out.entry(hash.to_owned()).or_insert_with(|| MissingMedia {
            hash: hash.to_owned(),
            name: core
                .library
                .assets
                .get(hash)
                .map(|asset| asset.name.clone())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| node.name.clone()),
            items: Vec::new(),
        });
        entry.items.push(node.id.clone());
    }
    out.into_values().collect()
}

/// Start relinking the first missing media file of the open board (PureRef's Relink missing images).
///
/// The shell asks for one file and echoes the old hash in the pick purpose, so the chosen bytes repair
/// that asset without any pending state on [`Core`]. Pressing the shortcut again repairs the next one.
pub fn relink_missing(core: &mut Core) -> Vec<Effect> {
    cut!();
    if core.board.is_none() { return Vec::new(); }
    if crate::sync::read_only(core) {
        return vec![Effect::Error(tr("View only").into_owned()), Effect::View];
    }
    let missing = missing_media(core);
    let Some(first) = missing.first() else {
        return vec![Effect::Notice(tr("No missing files").into_owned()), Effect::View];
    };
    let mut extensions: Vec<String> = crate::media::MEDIA_EXTENSIONS.iter().map(|ext| (*ext).to_owned()).collect();
    extensions.extend(["mov".to_owned(), "m4v".to_owned()]);
    vec![Effect::PickFile { purpose: format!("relink:{}", first.hash), extensions }]
}

/// Repair the asset named by a `relink:<hash>` pick purpose with the file the user chose.
///
/// The picked bytes become the new content-addressed blob (original bytes kept as they are), the catalog
/// gains that asset under the old file's name, and every item using the old hash is repointed in one undo
/// step. A hash nothing references any more leaves the catalog so the store can clean it later.
pub fn relink_file(core: &mut Core, old_hash: &str, name: &str, bytes: Vec<u8>) -> Vec<Effect> {
    cut!();
    let result = (|| -> Result<Vec<Effect>> {
        ensure!(valid_blob_hash(old_hash), "{}", tr("Unsupported media format"));
        ensure!(!crate::sync::read_only(core), "{}", tr("View only"));
        let users: Vec<Node> = match &core.board {
            Some(board) => board
                .items()
                .into_iter()
                .filter(|node| node.asset.as_deref() == Some(old_hash))
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        ensure!(!users.is_empty(), "{}", tr("No missing files"));
        validate_media_bytes(core, &bytes).map_err(anyhow::Error::msg)?;
        // Keep the original file name: exports and the media catalog stay stable across a relink.
        let file_name = core
            .library
            .assets
            .get(old_hash)
            .map(|asset| asset.name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| name.to_owned());
        let asset = store_blob(core, &file_name, &bytes)?;
        let mut updated: Vec<Node> = users
            .into_iter()
            .filter(|node| node.asset.as_deref() != Some(asset.id.as_str()))
            .collect();
        for node in &mut updated {
            node.asset = Some(asset.id.clone());
        }
        let mut effects = if updated.is_empty() { Vec::new() } else { core.commit_board(Command::Put { items: updated }) };
        let still_used = core
            .board
            .as_ref()
            .is_some_and(|board| board.items().iter().any(|node| node.asset.as_deref() == Some(old_hash)));
        if !still_used && core.library.assets.remove(old_hash).is_some() {
            flush_assets(core)?;
        }
        effects.push(Effect::Notice(tr("File found").into_owned()));
        if !effects.contains(&Effect::View) { effects.push(Effect::View); }
        Ok(effects)
    })();
    match result {
        Ok(effects) => effects,
        Err(error) => vec![Effect::Error(error.to_string()), Effect::View],
    }
}

/// Process-wide serialization of catalog transactions, one lock per `(root, board)`.
///
/// Two tabs (or an off-thread job) can read `assets.json`, change one hash and write the whole file
/// at the same time. The read-merge-write below runs under this lock so one transaction never
/// interleaves another; the atomic store write keeps the file itself consistent.
static CATALOG_TRANSACTIONS: std::sync::Mutex<BTreeMap<String, std::sync::Arc<std::sync::Mutex<()>>>> =
    std::sync::Mutex::new(BTreeMap::new());

fn catalog_transaction<T>(core: &Core, board_id: &str, run: impl FnOnce() -> Result<T>) -> Result<T> {
    let key = format!("{}\u{0}{board_id}", core.library_folder());
    let lock = {
        let mut transactions = CATALOG_TRANSACTIONS.lock().unwrap_or_else(|error| error.into_inner());
        transactions.entry(key).or_default().clone()
    };
    let _held = lock.lock().unwrap_or_else(|error| error.into_inner());
    run()
}

/// Read `boards/<board_id>/assets.json`, failing loudly when it exists but cannot be decoded.
///
/// Silently treating a damaged catalog as empty would let the next merge replace it with only this
/// session's entries, dropping every asset another tab recorded.
pub(crate) fn read_asset_catalog(core: &Core, board_id: &str) -> Result<BTreeMap<String, Asset>> {
    let path = format!("boards/{board_id}/assets.json");
    match core.store.read(&path) {
        Some(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("Could not read the board's media catalog: {path}")),
        None => Ok(BTreeMap::new()),
    }
}

/// Merge only the `changed` hashes into `boards/<board_id>/assets.json` and remove `removed` ones.
///
/// Every tab of the process writes the same `assets.json`, so a caller must pass only the entries
/// its operation added or updated and the hashes it removed. Read the current file, apply just that
/// delta and write the result once through the store's atomic write, so an entry a sibling cleaned
/// is never resurrected and a newer poster is never replaced by this session's older copy.
fn merge_asset_catalog(
    core: &Core,
    board_id: &str,
    changed: &BTreeMap<String, Asset>,
    removed: &[String],
) -> Result<BTreeMap<String, Asset>> {
    ensure!(valid_id(board_id), "Invalid board id");
    let mut merged = read_asset_catalog(core, board_id)?;
    for (hash, asset) in changed {
        merged.insert(hash.clone(), asset.clone());
    }
    for hash in removed {
        merged.remove(hash);
    }
    write_json(core, &format!("boards/{board_id}/assets.json"), &merged)?;
    invalidate_cache(core);
    Ok(merged)
}

/// Persist the open board's `assets.json` delta, merging with what is already on disk, and
/// invalidate every tab's library listing cache.
///
/// Only the hashes this session added, updated or removed since [`State::assets_base`] are written:
/// a cached map from before a sibling's clean-up or poster update can never resurrect or overwrite
/// that sibling's newer entry.
pub(crate) fn flush_assets(core: &mut Core) -> Result<()> {
    let Some(board) = core.board_id.clone() else { return Ok(()) };
    let mut changed = BTreeMap::new();
    for (hash, asset) in &core.library.assets {
        if core.library.assets_base.get(hash) != Some(asset) {
            changed.insert(hash.clone(), asset.clone());
        }
    }
    let removed: Vec<String> = core
        .library
        .assets_base
        .keys()
        .filter(|hash| !core.library.assets.contains_key(*hash))
        .cloned()
        .collect();
    if changed.is_empty() && removed.is_empty() {
        return Ok(());
    }
    let merged = catalog_transaction(core, &board, || {
        merge_asset_catalog(core, &board, &changed, &removed)
    })?;
    core.library.assets = merged.clone();
    core.library.assets_base = merged;
    core.library.assets_unflushed = false;
    Ok(())
}

/// Store a content-addressed blob and its Studio-compatible board metadata.
pub fn store_blob(core: &mut Core, name: &str, bytes: &[u8]) -> Result<Asset> {
    let id = blake3::hash(bytes).to_hex().to_string();
    let (mime, width, height) = sniff_mime_and_dims(bytes);
    store_blob_precomputed(core, name, bytes, id, mime, width, height, true)
}

/// Store a blob whose content hash and sniffed header dimensions were already computed in this pass.
#[allow(clippy::too_many_arguments)]
pub(crate) fn store_blob_precomputed(
    core: &mut Core,
    name: &str,
    bytes: &[u8],
    id: String,
    mime: String,
    width: f64,
    height: f64,
    flush: bool,
) -> Result<Asset> {
    let dhash = if let Some(&cached) = core.arrange.dhashes.get(&id) {
        cached
    } else if let Some(stored) = core.library.assets.get(&id).and_then(|a| a.dhash) {
        core.arrange.dhashes.insert(id.clone(), Some(stored));
        Some(stored)
    } else if is_supported_image_mime(&mime) {
        let computed = crate::dedup::dhash_from_bytes(bytes);
        core.arrange.dhashes.insert(id.clone(), computed);
        computed
    } else {
        None
    };
    let animated = is_animated(&mime, bytes);
    let asset = Asset {
        id: id.clone(), name: name.into(), mime, size: bytes.len() as u64, width, height,
        duration: None, poster: None, storage: "native".into(), dhash, animated,
    };
    // Content-addressed: the store reuses a blob it already holds complete (e.g. one a desktop worker
    // thread wrote) and rewrites a partial copy, so a retry can never trust truncated bytes.
    publish_blob(core, core.board_id.as_deref(), &id, bytes)?;
    record_stored_asset(core, asset, flush)
}

/// Register a blob that was already prepared off-thread via [`prime_media`] and written to
/// `core.store`, enforcing all core media limits and recording board asset + upload state.
pub(crate) fn store_primed_blob(
    core: &mut Core,
    name: &str,
    hash: &str,
    flush: bool,
) -> std::result::Result<Asset, String> {
    if !valid_blob_hash(hash) {
        return Err(tr("Unsupported media format").into_owned());
    }
    let meta = core
        .library
        .primed
        .get(hash)
        .cloned()
        .ok_or_else(|| tr("Unsupported media format").into_owned())?;
    if !has_blob(core, core.board_id.as_deref(), hash) {
        return Err(tr("Unsupported media format").into_owned());
    }
    validate_media_size_for(core, meta.size)?;
    if !is_supported_media_mime(&meta.mime) {
        return Err(tr("Unsupported media format").into_owned());
    }
    let dhash = core
        .arrange
        .dhashes
        .get(hash)
        .copied()
        .flatten()
        .or(meta.dhash)
        .or_else(|| core.library.assets.get(hash).and_then(|a| a.dhash));
    let asset = Asset {
        id: hash.to_owned(),
        name: name.into(),
        mime: meta.mime,
        size: meta.size,
        width: meta.width,
        height: meta.height,
        duration: None,
        poster: None,
        storage: "native".into(),
        dhash,
        animated: meta.animated,
    };
    record_stored_asset(core, asset, flush).map_err(|err| err.to_string())
}

pub(crate) fn record_stored_asset(core: &mut Core, asset: Asset, flush: bool) -> Result<Asset> {
    if let Some(board) = core.board_id.clone() {
        let id = asset.id.clone();
        core.library.assets.insert(id.clone(), asset.clone());
        if flush {
            flush_assets(core)?;
        }
        if crate::sync::is_shared_board(core, &board) {
            crate::sync::note_pending_upload(core, &board, &id);
        }
    } else if core.board.is_some() {
        // A board inside another app's page has no id and no files here: the page reads the catalog (`embed::export`).
        core.library.assets.insert(asset.id.clone(), asset.clone());
    }
    Ok(asset)
}

/// Copy referenced blobs and `assets.json` metadata when pasting items across boards so 1:1 size and media info keep working.
pub(crate) fn import_pasted_assets(
    core: &mut Core,
    items: &[Node],
    pasted_assets: &BTreeMap<String, Asset>,
    source_board: Option<&str>,
) -> Result<()> {
    let dest_board = core.board_id.clone();
    let other_source = source_board
        .filter(|src| valid_id(src) && dest_board.as_deref() != Some(*src));
    let source_assets: BTreeMap<String, Asset> = other_source
        .and_then(|src| core.store.read(&format!("boards/{src}/assets.json")))
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();

    let mut hashes = std::collections::BTreeSet::new();
    for item in items {
        if let Some(aid) = item.asset.as_deref() && valid_blob_hash(aid) {
            hashes.insert(aid.to_owned());
            if let Some(poster) = pasted_assets
                .get(aid)
                .or_else(|| source_assets.get(aid))
                .and_then(|a| a.poster.as_deref())
                && valid_blob_hash(poster)
            {
                hashes.insert(poster.to_owned());
            }
        }
    }
    if hashes.is_empty() {
        return Ok(());
    }

    let mut changed = false;
    let mut assets = core.library.assets.clone();
    for hash in hashes {
        if core.caps.media_bytes && !has_blob(core, dest_board.as_deref(), &hash) {
            let bytes = other_source
                .and_then(|src| board_blob(core, src, &hash))
                .or_else(|| legacy_blob_path(&hash).and_then(|p| core.store.read(&p)));
            if let Some(data) = bytes {
                write_blob(core, dest_board.as_deref(), &hash, &data)?;
            }
        }
        if !assets.contains_key(&hash) {
            let meta = pasted_assets
                .get(&hash)
                .cloned()
                .or_else(|| source_assets.get(&hash).cloned())
                .or_else(|| {
                    if !core.caps.media_bytes {
                        return None;
                    }
                    let bytes = blob_for(core, dest_board.as_deref(), &hash)?;
                    let (mime, width, height) = sniff_mime_and_dims(&bytes);
                    let dhash = if is_supported_image_mime(&mime) {
                        crate::dedup::dhash_from_bytes(&bytes)
                    } else {
                        None
                    };
                    Some(Asset {
                        id: hash.clone(),
                        name: hash.clone(),
                        mime: mime.clone(),
                        size: bytes.len() as u64,
                        width,
                        height,
                        duration: None,
                        poster: None,
                        storage: "native".into(),
                        dhash,
                        animated: is_animated(&mime, &bytes),
                    })
                });
            if let Some(asset) = meta {
                assets.insert(hash, asset);
                changed = true;
            }
        }
    }
    if changed {
        core.library.assets = assets;
        // Merge only this paste's new hashes into the shared catalog.
        if dest_board.is_some() {
            flush_assets(core)?;
        }
    }
    Ok(())
}

/// Retrieve a blob from the open board's canonical path or legacy global storage.
///
/// Returns `None` without touching `core.store` when `core.caps.media_bytes` is `false`.
pub fn blob(core: &Core, hash: &str) -> Option<Vec<u8>> {
    if !core.caps.media_bytes {
        return None;
    }
    blob_for(core, core.board_id.as_deref(), hash)
}

fn blob_for(core: &Core, board_id: Option<&str>, hash: &str) -> Option<Vec<u8>> {
    let primary = blob_path(board_id, hash)?;
    core.store.read(&primary).or_else(|| {
        board_id?;
        core.store.read(&legacy_blob_path(hash)?)
    })
}

/// The board's local copy of `hash`, only when its bytes really hash to it (a partial or corrupt
/// blob is never served as the original).
pub(crate) fn read_blob_checked(core: &Core, board_id: &str, hash: &str) -> Option<Vec<u8>> {
    let bytes = blob_for(core, Some(board_id), hash)?;
    (blake3::hash(&bytes).to_hex().as_str() == hash).then_some(bytes)
}

/// Format a byte count using compact binary units (`B`, `KiB`, `MiB`, `GiB`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        let mib = b / MIB;
        if (mib - mib.round()).abs() < 0.05 {
            format!("{} MiB", mib.round() as u64)
        } else {
            format!("{mib:.1} MiB")
        }
    } else if b >= KIB {
        format!("{} KiB", (b / KIB).round() as u64)
    } else {
        format!("{bytes} B")
    }
}

/// Delete local blobs under `boards/<board_id>/blobs/` that are not referenced by the current doc,
/// any saved version snapshot, any referenced asset's poster, or the
/// live undo/redo history window when `board_id` is currently open.
///
/// The catalog update removes exactly the cleaned hashes from the shared file: other tabs' entries
/// (and posters recorded after this session loaded the catalog) stay untouched.
pub fn cleanup_board_blobs(core: &mut Core, board_id: &str) -> Result<CleanupReport> {
    ensure!(valid_id(board_id), "Invalid board id");
    let is_open = core.board_id.as_deref() == Some(board_id) && core.board.is_some();
    if is_open {
        // Persist this session's pending entries first, so the poster lookup below sees every tab's
        // catalog and cleanup never deletes a poster a sibling just recorded.
        flush_assets(core)?;
    }
    let (assets, removed_hashes, bytes_freed, kept_bindings) = catalog_transaction(core, board_id, || {
        // Catalogue references (every H and P) differ from the blobs that must stay local: a linked
        // item keeps only P's bytes, an embedded twin keeps H's. Fails closed on unreadable history.
        let retention = crate::linked_images::retention(core, board_id)?;
        let mut assets = read_asset_catalog(core, board_id)?;

        let blobs_dir = format!("boards/{board_id}/blobs");
        let mut removed_hashes = Vec::new();
        let mut bytes_freed = 0u64;
        for name in core.store.list(&blobs_dir) {
            let hash = name.to_ascii_lowercase();
            if !valid_blob_hash(&hash) || retention.needs_blob(&hash) {
                continue;
            }
            let path = format!("{blobs_dir}/{name}");
            let size = core.store.size(&path).unwrap_or(0);
            core.store.remove(&path)?;
            bytes_freed += size;
            removed_hashes.push(hash);
        }

        // Only the hashes this cleanup removed may disappear from the catalog: read it under the
        // same transaction that listed the blobs, so a concurrent import's entry is never dropped.
        let catalogued: Vec<String> = removed_hashes
            .iter()
            .filter(|hash| assets.contains_key(*hash) && !retention.catalog.contains(*hash))
            .cloned()
            .collect();
        if !catalogued.is_empty() {
            assets = merge_asset_catalog(core, board_id, &BTreeMap::new(), &catalogued)?;
        }
        Ok((assets, removed_hashes, bytes_freed, retention.bindings))
    })?;
    // Only this cleanup prunes link records, for bindings nothing references; a source file is never touched.
    crate::linked_images::prune_links(core, board_id, &kept_bindings)?;

    if !removed_hashes.is_empty() {
        if is_open {
            core.library.assets = assets.clone();
            core.library.assets_base = assets;
        }
        let meta_path = format!("boards/{board_id}/board.json");
        let mut meta = json(core, &meta_path);
        if let Some(exts) = meta.get_mut("blob_ext").and_then(|v| v.as_object_mut()) {
            let mut ext_changed = false;
            for hash in &removed_hashes {
                ext_changed |= exts.remove(hash).is_some();
            }
            if ext_changed {
                let _ = write_json(core, &meta_path, &meta);
            }
        }
        invalidate_cache(core);
    }

    Ok(CleanupReport { removed: removed_hashes.len(), bytes_freed })
}

/// Flush pending edits when closing a board or quitting. Unused media is only removed by
/// "Clean up unused media": a copied item keeps pointing at its source board's blobs, so an
/// automatic cleanup could empty a cut-and-paste between boards.
pub fn close_board(core: &mut Core) -> Vec<Effect> {
    cut!();
    let mut effects = Vec::new();
    if let Some(id) = core.board_id.clone() {
        if core.library.locked_by.is_none() && core.library.dirty {
            effects = save(core);
        }
        if core.comments_dirty {
            let _ = save_comments(core);
        }
        release_writer(core, &id);
    }
    effects
}

/// Release this session's writer claim on the open board without saving pending edits.
///
/// Used when update restart skipped a read-only or viewer board so finalization neither ticks nor
/// writes its snapshot to disk.
pub fn release_open_board(core: &mut Core) {
    if let Some(id) = core.board_id.clone() {
        release_writer(core, &id);
    }
}

/// Ask confirmation before resetting the library folder to the default app data directory.
pub(crate) fn request_folder_reset(core: &mut Core) -> Vec<Effect> {
    cut!();
    if core.library.folder_busy || core.library_folder().is_empty() {
        return Vec::new();
    }
    core.library.pending_folder = Some(PendingLibraryFolder { target: None });
    vec![Effect::View]
}

/// Handle a folder selected via [`Effect::PickFolder`].
pub(crate) fn on_folder_picked(core: &mut Core, purpose: &str, path: String) -> Vec<Effect> {
    cut!();
    if purpose == "export-images" {
        return crate::export::on_export_folder(core, path);
    }
    if purpose == crate::panels::export_dialog::IMAGES_FOLDER_PURPOSE || purpose == crate::panels::manage_images::EXPORT_FOLDER_PURPOSE {
        let folder = path.trim().to_owned();
        if folder.is_empty() {
            return Vec::new();
        }
        let opts = if purpose == crate::panels::manage_images::EXPORT_FOLDER_PURPOSE {
            crate::panels::manage_images::export_options(core)
        } else {
            crate::panels::export_dialog::images_options(core)
        };
        return crate::export::export_images_to(core, folder, &opts);
    }
    if purpose == RELINK_FOLDER_PURPOSE {
        let folder = path.trim();
        let mut effects = crate::linked_images::manage::start_repair_scan(core, folder);
        if !missing_media(core).is_empty() {
            effects.extend(relink_folder(core, folder));
        } else if effects.is_empty() && !folder.is_empty() && core.board.is_some() {
            effects.push(Effect::Notice(tr("No missing files").into_owned()));
            effects.push(Effect::View);
        }
        return effects;
    }
    if purpose == crate::linked_images::PICK_FOLDER_PURPOSE {
        return crate::linked_images::manage::on_link_folder_picked(core, path.trim());
    }
    if purpose != "library-folder" || core.library.folder_busy {
        return Vec::new();
    }
    let trimmed = path.trim().to_owned();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.chars().count() > 1024 {
        return vec![Effect::Error(crate::i18n::tr("That folder path is too long.").into_owned()), Effect::View];
    }
    let current = core.library_folder();
    let default_dir = core.device.default_library_dir();
    let effective = if current.is_empty() { default_dir.as_str() } else { current };
    if !effective.is_empty() && trimmed == effective {
        return vec![Effect::Notice(crate::i18n::tr("Already using this library folder.").into_owned()), Effect::View];
    }
    let target = if !default_dir.is_empty() && trimmed == default_dir { None } else { Some(trimmed) };
    core.library.pending_folder = Some(PendingLibraryFolder { target });
    vec![Effect::View]
}

/// Confirm the pending library folder change, either moving boards there or using existing ones.
pub(crate) fn confirm_folder_switch(core: &mut Core, move_boards: bool) -> Vec<Effect> {
    cut!();
    let Some(pending) = core.library.pending_folder.take() else {
        return Vec::new();
    };
    let mut effects = close_board(core);
    core.library.folder_busy = true;
    core.media.busy = Some(if move_boards {
        crate::i18n::tr_key("Moving library…").into()
    } else {
        crate::i18n::tr_key("Switching library folder…").into()
    });
    effects.push(Effect::SwitchLibraryFolder {
        path: pending.target.unwrap_or_default(),
        move_boards,
    });
    effects.push(Effect::View);
    effects
}

/// Switch immediately back to the default library folder from a startup storage error.
pub(crate) fn use_default_folder(core: &mut Core) -> Vec<Effect> {
    cut!();
    if core.library.folder_busy {
        return Vec::new();
    }
    core.library.folder_busy = true;
    vec![
        Effect::SwitchLibraryFolder { path: String::new(), move_boards: false },
        Effect::View,
    ]
}

/// Finalize [`Effect::SwitchLibraryFolder`]: persist `libraryFolder` on success, or keep old folder on error.
pub(crate) fn on_folder_switched(core: &mut Core, path: String, result: Result<(), String>) -> Vec<Effect> {
    cut!();
    core.library.folder_busy = false;
    if matches!(core.media.busy.as_deref(), Some("Moving library…" | "Switching library folder…")) {
        core.media.busy = None;
    }
    match result {
        Ok(()) => {
            // Another tab may have changed the theme or accent while this switch ran: persist only
            // this key into the shared settings file instead of rewriting this session's snapshot.
            if let Err(err) = crate::settings::save_key(
                &*core.store,
                &mut core.settings,
                "libraryFolder",
                crate::settings::Value::Text(path.clone()),
            ) {
                return vec![Effect::Error(format!("Could not save library folder setting: {err:?}")), Effect::View];
            }
            core.media.startup_error = None;
            core.board = None;
            core.comments = None;
            core.comments_dirty = false;
            core.comments_load_failed = false;
            core.board_id = None;
            core.focus.clear();
            core.selection.clear();
            core.library.dirty = false;
            core.library.save_failed = false;
            core.library.locked_by = None;
            core.library.lock_refreshed_at = None;
            core.library.assets.clear();
            core.library.assets_base.clear();
            core.versions = versions::State::default();
            invalidate_cache(core);
            let title = if path.is_empty() { crate::i18n::tr("Using default library folder") } else { crate::i18n::tr("Library folder updated") };
            crate::panels::toasts::push_notice(core, title, crate::i18n::tr("Your boards are ready."));
            // Downloads and decoders belonged to a board in the folder that was just left: forget them,
            // so their late replies are dropped instead of reported on the new folder's boards.
            let mut effects = crate::media::reset(core);
            effects.push(Effect::BoardChanged);
            effects.push(Effect::SettingsChanged);
            effects.push(Effect::View);
            effects
        }
        Err(detail) => {
            if core.library.locked_by.is_none()
                && let Some(id) = core.board_id.clone()
            {
                claim_open_board(core, &id);
            }
            crate::panels::toasts::push_error(core, crate::i18n::tr("Could not change library folder"), detail);
            vec![Effect::View]
        }
    }
}

/// Remove unreferenced media blobs from the open board and report bytes freed.
pub fn clean_unused_media(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some(board_id) = core.board_id.clone() else {
        return vec![Effect::Error(tr("Open a board before cleaning up unused media.").into_owned()), Effect::View];
    };
    clean_unused_media_for(core, &board_id)
}

/// Remove unreferenced media blobs from `board_id` and report bytes freed.
pub fn clean_unused_media_for(core: &mut Core, board_id: &str) -> Vec<Effect> {
    cut!();
    let result = (|| -> Result<CleanupReport> {
        ensure!(valid_id(board_id), "Invalid board id");
        let _lock = existing_board_mutation_lock(core, board_id)?;
        if core.board_id.as_deref() == Some(board_id) && core.library.dirty {
            save_result(core)?;
        }
        cleanup_board_blobs(core, board_id)
    })();
    match result {
        Ok(report) => {
            let size = format_bytes(report.bytes_freed);
            let notice = match report.removed {
                0 => tr("No unused media found.").into_owned(),
                1 => trf("Removed 1 unused media file ({size} freed).", &[("size", &size)]),
                n => {
                    let count = n.to_string();
                    trf("Removed {count} unused media files ({size} freed).", &[("count", &count), ("size", &size)])
                }
            };
            vec![Effect::Notice(notice), Effect::View]
        }
        Err(error) => vec![Effect::Error(error.to_string()), Effect::View],
    }
}

/// Import a library board, or add dropped media centered in the current viewport.
pub fn file(core: &mut Core, purpose: &str, name: &str, bytes: Vec<u8>) -> Vec<Effect> {
    let was_dragging = purpose == "drop" && (core.media.dragging_files || core.media.drag_preview.is_some());
    if purpose == "drop" {
        core.media.dragging_files = false;
        core.media.drag_preview = None;
    }
    let paste_target = if purpose == "paste" { core.paste_at.take() } else { None };
    if purpose == "replace" {
        return crate::media::replace_with_file(core, name, bytes);
    }
    if let Some(old_hash) = purpose.strip_prefix("relink:") {
        return relink_file(core, old_hash, name, bytes);
    }
    if purpose == "recovery-key" {
        return crate::access::recover_file(core, bytes);
    }
    if purpose == "import-settings" {
        return crate::panels::settings::import_file(core, bytes);
    }
    if purpose == "import-shortcuts" {
        return crate::panels::shortcuts::import_file(core, bytes);
    }
    if purpose == "media-url" || purpose.starts_with("media-url:") {
        return crate::media::finish_fetch(core, purpose, name, bytes);
    }
    let result = (|| -> Result<Vec<Effect>> {
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if crate::EMBED && matches!(ext.as_str(), "pur" | "mir") {
            anyhow::bail!("{}", tr("Board files can only be imported in the desktop app."));
        }
        if !crate::EMBED && (purpose == "import" || (purpose == "drop" && matches!(ext.as_str(), "pur" | "mir"))) {
            ensure!(
                core.caps.library,
                "{}",
                tr("Board files can only be imported in the desktop app.")
            );
            ensure!(matches!(ext.as_str(), "pur" | "mir"), "{}", tr("Choose a PureRef or MiRef board."));
            ensure!(bytes.len() as u64 <= MAX_FILE_BYTES, "{}", tr("This file is too large to import (max 2 GB)."));
            let mir_id = (ext == "mir").then(|| mir_board_id(&bytes)).flatten();
            if let Some(id) = mir_id.as_deref()
                && core.store.read(&format!("boards/{id}/doc.loro")).is_some()
            {
                return Ok(open(core, id));
            }
            let pur_hash = (ext == "pur").then(|| import_hash(&bytes));
            if let Some(hash) = pur_hash.as_deref()
                && let Some(id) = imported_board(core, hash)
            {
                let mut effects = open(core, &id);
                crate::panels::toasts::push_with_action(
                    core,
                    trf("Opened the board imported from {name}", &[("name", name)]),
                    "",
                    crate::ui::ToastTone::Notice,
                    Some(8_000),
                    Some(crate::panels::toasts::ToastAction::ImportCopy {
                        label: tr("Import a new copy").into_owned(),
                        name: name.into(),
                        bytes,
                    }),
                );
                effects.push(Effect::View);
                return Ok(effects);
            }
            return start_import(core, mir_id, pur_hash, name, bytes);
        }
        ensure!(matches!(purpose, "drop" | "add-media" | "paste" | "capture"), "Unknown file purpose");
        if core.board.is_some() {
            ensure!(!crate::sync::read_only(core), "{}", tr("View only"));
        } else if purpose != "drop" {
            anyhow::bail!("{}", tr("Open a board before adding media."));
        }
        validate_media_bytes(core, &bytes).map_err(anyhow::Error::msg)?;
        // Dropping valid media on Home starts a new board and opens it so additional dropped files join it.
        let mut effects = if core.board.is_none() {
            let untitled = tr("Untitled board");
            let id = create_items(core, untitled.as_ref(), Vec::new())?;
            open(core, &id)
        } else {
            Vec::new()
        };
        let optimized = AutoOptimize::from_core(core).and_then(|opts| optimize_import(name, &bytes, &opts));
        let (name, bytes) = match &optimized {
            Some((n, b)) => (n.as_str(), b.as_slice()),
            None => (name, bytes.as_slice()),
        };
        let asset = store_blob(core, name, bytes)?;
        let kind = asset.kind();
        let existing_dup = crate::dedup::find_existing_match(
            core,
            &asset.id,
            asset.dhash,
            matches!(kind, Kind::Image | Kind::Gif),
        );
        let center = paste_target.unwrap_or_else(|| core.camera.to_world(core.viewport_center()));
        // A screen capture keeps the region's native size; drops, pastes and picks follow the zoom rule.
        let scale = if purpose == "capture" {
            1.0
        } else {
            crate::media::placement_scale(core, &[(asset.width, asset.height)])
        };
        let board = core.board.as_mut().unwrap();
        let mut item = item(&board.new_id(), kind, center[0], center[1]);
        item.width = asset.width * scale;
        item.height = asset.height * scale;
        item.x -= item.width / 2.;
        item.y -= item.height / 2.;
        item.name = name.into();
        item.asset = Some(asset.id);
        item.z = board.items().iter().map(|n| n.z).fold(0f64, f64::max) + 1.;
        let change = board.commit(Command::Put { items: vec![item] })?;
        core.library.dirty = true;
        core.selection = change.changed.clone();
        effects.push(Effect::Items { changed: change.changed, deleted: change.deleted });
        effects.push(Effect::Selection);
        crate::dedup::warn_if_duplicate(core, existing_dup, &mut effects);
        if was_dragging && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        Ok(effects)
    })();
    result.unwrap_or_else(|e| {
        let mut effects = vec![Effect::Error(e.to_string())];
        if was_dragging {
            effects.push(Effect::View);
        }
        effects
    })
}

/// Make an editor node with the shared default fields.
pub(crate) fn item(id: &str, kind: Kind, x: f64, y: f64) -> Node {
    serde_json::from_value(serde_json::json!({
        "id":id, "kind":kind, "x":x, "y":y, "width":240, "height":160,
        "rotation":0, "opacity":1, "z":0, "locked":false, "name":"", "fill":"transparent",
        "stroke":"transparent", "strokeWidth":0, "text":"", "fontSize":24,
        "points":[], "asset":null, "url":null, "comment":""
    })).expect("valid item defaults")
}
fn template_items(template: &str) -> Result<Vec<Node>> {
    if template.is_empty() { return Ok(Vec::new()) }
    if template == "three-pages" {
        return Ok(["References", "Exploration", "Direction"].iter().enumerate().map(|(n, title)| {
            let mut page = item(&format!("template-{n}"), Kind::Page, n as f64 * 1120., 0.);
            page.name = (*title).into();
            page.width = 1040.;
            page.height = 760.;
            page.fill = "#ffffff".into();
            page.stroke = "#a3aebe".into();
            page.z = n as f64 - 10.;
            page
        }).collect());
    }
    if template == "demo" {
        let mut out = Vec::new();
        let swatches = [
            ("Deep sea", "#18364a"),
            ("Ghost teal", "#4cc390"),
            ("Ochre gold", "#e4a145"),
            ("Studio crimson", "#c94552"),
        ];
        for (idx, (name, hex)) in swatches.into_iter().enumerate() {
            let mut sw = item(&format!("demo-swatch-{idx}"), Kind::Swatch, idx as f64 * 120., 0.);
            sw.name = name.into();
            sw.fill = hex.into();
            sw.width = 104.;
            sw.height = 128.;
            sw.z = idx as f64 + 1.;
            out.push(sw);
        }
        let mut note = item("demo-note", Kind::Note, 0., 164.);
        note.name = "Lighting direction".into();
        note.text = "Moonlit teal rim light against warm lantern focal accents.".into();
        note.fill = "#e6d496".into();
        note.width = 280.;
        note.height = 180.;
        note.z = 5.;
        out.push(note);
        let mut frame = item("demo-frame", Kind::Frame, 320., 164.);
        frame.name = "Concept BG".into();
        frame.text = "Drop concept art and colour scripts here.".into();
        frame.width = 520.;
        frame.height = 320.;
        frame.stroke = "#8a96a8".into();
        frame.stroke_width = 2.;
        frame.z = 6.;
        out.push(frame);
        return Ok(out);
    }
    ensure!(template == "web" || template == "hyper-casual", "Unknown board template");
    let definitions: [(&str, &[(&str, &str)]); 3] = if template == "web" {
        [
            ("00 Product", &[("Positioning", "Audience, promise and primary action."),
                ("Content map", "Pages, states and navigation.")]),
            ("01 Visual system", &[("Layout", "Grid, spacing and responsive behavior."),
                ("Type", "Type scale, hierarchy and content density."),
                ("Colour", "Palette, contrast and interaction states.")]),
            ("02 Screens", &[("Key screen", "Primary screen and user journey."),
                ("Components", "Reusable UI patterns and states."), ("Motion", "Transitions, feedback and loading.")]),
        ]
    } else {
        [
            ("00 Overview", &[("Core loop", "One sentence describing the repeatable player action."),
                ("Moodboard", "Visual direction, palette and reference images.")]),
            ("01 Gameplay", &[("Mechanic", "Input, response and fail state."),
                ("Difficulty", "Pacing, progression and tuning notes."),
                ("UI flow", "Start, play, pause and result states.")]),
            ("02 Art & Motion", &[("Characters", "Silhouette, expression and animation references."),
                ("Environment", "World, camera and composition."),
                ("Effects", "Feedback, particles and transitions.")]),
        ]
    };
    let mut out = Vec::new();
    for (n, (title, panels)) in definitions.iter().enumerate() {
        let x = n as f64 * 4240.;
        let mut page = item(&format!("template-{}", out.len()), Kind::Page, x, 0.);
        page.name = (*title).into();
        page.width = 3840.;
        page.height = 2160.;
        page.fill = "#ffffff".into();
        page.stroke = "#a3aebe".into();
        page.z = out.len() as f64 + 1.;
        out.push(page);
        let mut header = item(&format!("template-{}", out.len()), Kind::Text, x + 80., 40.);
        header.name = format!("{title} header");
        header.text = format!("{title}\nProject, audience, version, date");
        header.font_size = 42.;
        header.width = 1200.;
        header.height = 110.;
        header.text_box = Some([1200., 110.]);
        header.fill = "#202936".into();
        header.z = out.len() as f64 + 1.;
        out.push(header);
        let width = (3680. - (panels.len() - 1) as f64 * 40.) / panels.len() as f64;
        for (col, (name, hint)) in panels.iter().enumerate() {
            let mut panel = item(&format!("template-{}", out.len()), Kind::Frame,
                x + 80. + col as f64 * (width + 40.), 180.);
            panel.name = (*name).into();
            panel.text = (*hint).into();
            panel.width = width;
            panel.height = 1900.;
            panel.stroke = "#8a96a8".into();
            panel.stroke_width = 2.;
            panel.z = out.len() as f64 + 1.;
            out.push(panel);
        }
    }
    Ok(out)
}

/// Offer a PureRef export: 2.1 with rich notes and groups on native builds, 1.x on the web.
/// PureRef cannot represent video, shapes or drawings; the caller receives a notice.
#[cfg(feature = "cpu-export")]
pub fn export_pur(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some(board) = core.board.as_ref() else { return vec![Effect::Error(tr("No board is open.").into_owned())] };
    export_contents(core, board, core.board_id.as_deref(), false)
}

#[cfg(not(feature = "cpu-export"))]
pub fn export_pur(_core: &mut Core) -> Vec<Effect> { Vec::new() }

/// `ExportPurLegacy` (`#112`): a PureRef 1.x copy of the open board. 1.x stores PNG only, so non-PNG,
/// grayscale and EXIF-turned images are re-encoded in that copy; a notice says how many (the board's
/// originals never change).
#[cfg(feature = "cpu-export")]
pub fn export_pur_legacy(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some(board) = core.board.as_ref() else { return vec![Effect::Error(tr("No board is open.").into_owned())] };
    export_contents(core, board, core.board_id.as_deref(), true)
}

#[cfg(not(feature = "cpu-export"))]
pub fn export_pur_legacy(_core: &mut Core) -> Vec<Effect> { Vec::new() }

/// Whether PureRef 1.x needs `bytes` re-encoded as an upright PNG (mirrors `ref_pur` `v1::png_for`).
pub fn legacy_converts(bytes: &[u8], grayscale: bool) -> bool {
    grayscale || ref_pur::probe::probe(bytes).is_none_or(|p| file_mime(p.mime) != "image/png" || p.orientation != 1)
}

/// Export a library row without replacing the current document or selection.
#[cfg(feature = "cpu-export")]
pub fn export_board(core: &mut Core, id: &str) -> Vec<Effect> {
    cut!();
    if core.board_id.as_deref() == Some(id) { return export_pur(core) }
    let result = (|| -> Result<Board> {
        ensure!(valid_id(id), "Invalid board id");
        let bytes = core.store.read(&format!("boards/{id}/doc.loro")).context(tr("Board not found on device"))?;
        Board::from_snapshot(&bytes, core.seed)
    })();
    match result {
        Ok(board) => export_contents(core, &board, Some(id), false),
        Err(error) => vec![Effect::Error(error.to_string())],
    }
}

#[cfg(not(feature = "cpu-export"))]
pub fn export_board(_core: &mut Core, _id: &str) -> Vec<Effect> { Vec::new() }

const PUR_BOARD_COMMENT_TAG: &str = "miref-board-comments:v1:";

#[cfg(feature = "cpu-export")]
fn effective_comment_for_export(
    comments: Option<&CommentsDoc>,
    target_id: &str,
    legacy: &str,
) -> Option<String> {
    let encoded = match comments {
        Some(doc) => doc.encode_effective_thread(target_id, legacy),
        None => legacy.to_owned(),
    };
    (!encoded.is_empty()).then_some(encoded)
}

#[cfg(feature = "cpu-export")]
fn export_contents(core: &Core, board: &Board, board_id: Option<&str>, legacy: bool) -> Vec<Effect> {
    let result = (|| -> Result<Vec<Effect>> {
    let stored_comments = if board_id == core.board_id.as_deref() {
        None
    } else {
        board_id.and_then(|id| {
            core.store
                .read(&format!("boards/{id}/comments.loro"))
                .and_then(|b| CommentsDoc::from_snapshot(&b, Some(id), None).ok())
        })
    };
    let comments_ref = if board_id == core.board_id.as_deref() {
        core.comments.as_ref()
    } else {
        stored_comments.as_ref()
    };
    // Images the PureRef 1.x copy re-encodes as PNG.
    let mut converted = 0usize;
    let mut images = Vec::new();
    let mut texts = Vec::new();
    let mut warnings = Vec::new();
    let mut dropped_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut simplified = false;
    // Rich text only needs simplifying for the PureRef 1.x fallback.
    let mut rich_text = false;
    // The group of each written image and note, in push order.
    let mut image_groups: Vec<Option<String>> = Vec::new();
    let mut text_groups: Vec<Option<String>> = Vec::new();

    let nodes = board.items();
    let originals = crate::export::linked_originals(core, board_id, nodes.iter().copied().filter(|node| !node.hidden))?;
    for node in nodes {
        if node.hidden {
            continue;
        }
        let texts_before = texts.len();
        match node.kind {
            Kind::Image | Kind::Gif => {
                let Some(asset_id) = &node.asset else {
                    *dropped_counts.entry("unlinked image").or_default() += 1;
                    warnings.push(format!("{}: no local media attached", if node.name.is_empty() { "Image" } else { &node.name }));
                    continue;
                };
                let Some(bytes) = originals.get(asset_id).cloned().or_else(|| blob_for(core, board_id, asset_id)) else {
                    *dropped_counts.entry("missing image").or_default() += 1;
                    warnings.push(format!("{}: missing local blob", if node.name.is_empty() { asset_id } else { &node.name }));
                    continue;
                };
                converted += usize::from(legacy && legacy_converts(&bytes, node.grayscale));
                // PureRef 2.x gets the original file whenever Qt/PureRef loads its format; SVG,
                // QOI and other formats become an upright PNG raster (a simplification).
                let Some((bytes, ext, rasterized)) = pur_payload(bytes) else {
                    *dropped_counts.entry("unsupported image").or_default() += 1;
                    warnings.push(format!("{}: format could not be encoded for PureRef", if node.name.is_empty() { asset_id } else { &node.name }));
                    continue;
                };
                simplified |= rasterized;
                // Upright natural size: PureRef 2.x reads with auto-transform.
                let (_, nat_w, nat_h) = sniff_mime_and_dims(&bytes);
                let ext = ext.to_string();
                let crop = node.crop.map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32]);
                let cw = node.crop.map(|c| c[2]).unwrap_or(1.0).max(1e-6);
                let ch = node.crop.map(|c| c[3]).unwrap_or(1.0).max(1e-6);
                let sx = (node.width / (nat_w.max(1.0) * cw))
                    * if node.flip_x { -1.0 } else { 1.0 };
                let sy = (node.height / (nat_h.max(1.0) * ch))
                    * if node.flip_y { -1.0 } else { 1.0 };
                let candidate = PurImage {
                    source_id: None,
                    bytes,
                    ext,
                    name: node.name.clone(),
                    x: node.x,
                    y: node.y,
                    scale_x: sx,
                    scale_y: sy,
                    rotation: node.rotation,
                    crop,
                    z: node.z,
                    grayscale: node.grayscale,
                    placed: true,
                    source: node.url.clone().unwrap_or_default(),
                    origin: node.url.clone().unwrap_or_default(),
                    source_path: String::new(),
                    opacity: node.opacity,
                    locked: node.locked,
                    comment: effective_comment_for_export(comments_ref, &node.id, &node.comment),
                    playback_state: 0,
                    playback_frame: 0,
                    playback_speed: 1.0,
                    smooth: !node.nearest,
                };
                // PureRef 2.x embeds the payload as is; the 1.x stream must re-encode it as a
                // PNG still (animation lost).
                let encodable = cfg!(not(target_arch = "wasm32")) || pur_stream::can_encode(&candidate);
                if encodable {
                    if cfg!(target_arch = "wasm32") && node.kind == Kind::Gif {
                        simplified = true;
                    }
                    images.push(candidate);
                    image_groups.push(node.group.clone());
                } else {
                    *dropped_counts.entry("unsupported image").or_default() += 1;
                    warnings.push(format!("{}: format could not be encoded for PureRef", if node.name.is_empty() { asset_id } else { &node.name }));
                }
            }
            Kind::Text | Kind::Note => {
                if node.text_format.is_some() {
                    rich_text = true;
                }
                // PureRef has no "keep size on screen": such a note is written at its stored size (its size at 100% zoom).
                let scale = node.text_scale.max(1e-6);
                let same_text_color = node.kind == Kind::Text
                    && node.fill == node.text_color.as_deref().unwrap_or("");
                let bg = if node.fill == "transparent" || same_text_color {
                    None
                } else {
                    parse_hex_rgba(&node.fill)
                };
                let color = node
                    .text_color
                    .as_deref()
                    .and_then(parse_hex_rgba)
                    .or_else(|| parse_hex_rgba(&node.fill))
                    .unwrap_or([224, 225, 226, 255]);
                let (runs, paras, padding, pad_y) = if let Some(fmt) = &node.text_format {
                    let runs = fmt
                        .runs
                        .iter()
                        .map(|r| PurRun {
                            len: r.len,
                            size: (r.size * scale) as f32,
                            color: parse_hex_rgba(&r.color).unwrap_or(color),
                            bold: r.bold,
                            italic: r.italic,
                            underline: r.underline,
                            strike: r.strike,
                            weight: r.weight,
                            font: r.font.clone(),
                            highlight: r.highlight.as_deref().and_then(parse_hex_rgba),
                            spacing: (r.spacing * scale) as f32,
                        })
                        .collect();
                    let paras = fmt
                        .paras
                        .iter()
                        .map(|p| PurPara {
                            align: p.align,
                            top: (p.top * scale) as f32,
                            bottom: (p.bottom * scale) as f32,
                            indent: (p.indent * scale) as f32,
                            line_height: p.line_height as f32,
                        })
                        .collect();
                    (runs, paras, fmt.padding[0] * scale, fmt.padding[1] * scale)
                } else {
                    (vec![], vec![], 12.0 * scale, 12.0 * scale)
                };
                texts.push(PurText {
                    source_id: None,
                    text: node.text.clone(),
                    x: node.x,
                    y: node.y,
                    w: node.width,
                    h: node.height,
                    size: (node.font_size * scale) as f32,
                    color,
                    background: bg,
                    bold: runs.first().map(|r: &PurRun| r.bold).unwrap_or(false),
                    fixed_size: node.text_box.is_some(),
                    fixed_dimensions: node.text_box.map(|b| [b[0] * scale, b[1] * scale]),
                    z: node.z,
                    runs,
                    paras,
                    padding,
                    pad_y,
                    source_scale: Some(scale),
                    compact: node.compact,
                    raw_html: None,
                    opacity: node.opacity,
                    locked: node.locked,
                    comment: effective_comment_for_export(comments_ref, &node.id, &node.comment),
                });
            }
            Kind::Swatch | Kind::Chip | Kind::Frame | Kind::Page | Kind::Sticker | Kind::Table => {
                simplified = true;
                let text = match node.kind {
                    Kind::Swatch => {
                        if node.name.is_empty() {
                            node.fill.clone()
                        } else {
                            format!("{}\n{}", node.name, node.fill)
                        }
                    }
                    Kind::Chip => node.text.clone(),
                    Kind::Frame | Kind::Page => {
                        if !node.name.is_empty() && !node.text.is_empty() {
                            format!("{}\n{}", node.name, node.text)
                        } else if !node.name.is_empty() {
                            node.name.clone()
                        } else {
                            node.text.clone()
                        }
                    }
                    Kind::Sticker => format!("[{}]", node.sticker.as_deref().unwrap_or("sticker")),
                    Kind::Table => {
                        let mut lines = Vec::new();
                        if !node.name.trim().is_empty() {
                            lines.push(node.name.trim().to_owned());
                        }
                        if let Some(tbl) = &node.table {
                            for row in &tbl.rows {
                                let cells: Vec<&str> = row.iter().map(|c| c.text.as_str()).collect();
                                if cells.iter().any(|c| !c.is_empty()) {
                                    lines.push(cells.join("\t"));
                                }
                            }
                        }
                        if lines.is_empty() { "Table".into() } else { lines.join("\n") }
                    }
                    _ => String::new(),
                };
                texts.push(PurText {
                    text,
                    x: node.x,
                    y: node.y,
                    w: node.width,
                    h: node.height,
                    size: 24.0,
                    color: [243, 245, 250, 255],
                    background: parse_hex_rgba(&node.fill).or(Some([45, 52, 64, 255])),
                    fixed_size: true,
                    z: node.z,
                    padding: 12.0,
                    pad_y: 12.0,
                    opacity: node.opacity,
                    locked: node.locked,
                    comment: effective_comment_for_export(comments_ref, &node.id, &node.comment),
                    ..Default::default()
                });
            }
            Kind::Video => {
                *dropped_counts.entry("video").or_default() += 1;
            }
            Kind::Embed => {
                *dropped_counts.entry("embed").or_default() += 1;
            }
            Kind::Rectangle | Kind::Ellipse => {
                *dropped_counts.entry("shape").or_default() += 1;
            }
            Kind::Path => {
                *dropped_counts.entry("drawing").or_default() += 1;
            }
            Kind::Connector => {
                *dropped_counts.entry("connector").or_default() += 1;
            }
        }
        if texts.len() > texts_before {
            text_groups.push(node.group.clone());
        }
    }

    if let Some(board_comment) = effective_comment_for_export(comments_ref, BOARD_TARGET, board.comment()) {
        let (text, comment) = if legacy {
            (format!("{PUR_BOARD_COMMENT_TAG}{board_comment}"), None)
        } else {
            (PUR_BOARD_COMMENT_TAG.to_owned(), Some(board_comment))
        };
        texts.push(PurText {
            text,
            x: 0.0,
            y: 0.0,
            w: 240.0,
            h: 60.0,
            size: 16.0,
            color: [224, 225, 226, 255],
            z: -1_000_000.0,
            opacity: 1.0,
            comment,
            ..Default::default()
        });
        text_groups.push(None);
    }

    // PureRef 2.1 needs stable IDs to place items in groups.
    let mut direct_members: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for (id, (image, group)) in (1i64..).zip(images.iter_mut().zip(&image_groups)) {
        image.source_id = Some(id);
        if let Some(group) = group { direct_members.entry(group.clone()).or_default().push(id); }
    }
    let first_text = images.len() as i64 + 1;
    for (id, (text, group)) in (first_text..).zip(texts.iter_mut().zip(&text_groups)) {
        text.source_id = Some(id);
        if let Some(group) = group { direct_members.entry(group.clone()).or_default().push(id); }
    }
    let board_groups = board.groups();
    let mut kept_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (gid, members) in &direct_members {
        if board_groups.contains_key(gid) || members.len() > 1 {
            let mut cur = Some(gid.as_str());
            let mut seen = std::collections::HashSet::new();
            while let Some(id) = cur {
                if !seen.insert(id) { break; }
                kept_ids.insert(id.to_owned());
                cur = board_groups.get(id).and_then(|g| g.parent.as_deref());
            }
        }
    }
    let ordered_ids: Vec<String> = kept_ids.into_iter().collect();
    let index_of: BTreeMap<&str, usize> = ordered_ids.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let mut unnamed = 0usize;
    let groups: Vec<ref_pur::PurGroupSpec> = ordered_ids
        .iter()
        .map(|gid| {
            let meta = board_groups.get(gid);
            let name = match meta {
                Some(g) => g.name.clone(),
                None => {
                    unnamed += 1;
                    format!("Group {unnamed}")
                }
            };
            let parent = meta
                .and_then(|g| g.parent.as_deref())
                .and_then(|p| index_of.get(p).copied());
            let members = direct_members.remove(gid).unwrap_or_default();
            let background = meta.and_then(|g| g.fill.as_deref()).and_then(parse_hex_rgba);
            ref_pur::PurGroupSpec { name, parent, members, background }
        })
        .collect();

    let pur_board = PurBoard {
        version: String::new(),
        images,
        texts,
        groups: vec![],
        drawings: vec![],
        scene: Default::default(),
        warnings: warnings.clone(),
    };

    let (bytes, modern) = if legacy {
        (ref_pur::write_v1_bytes(&pur_board)?, false)
    } else {
        // `generateSceneThumbnails` (#155): only the open board's blobs are reachable for the render.
        #[cfg(not(target_arch = "wasm32"))]
        let thumbnail = (board_id == core.board_id.as_deref())
            .then(|| crate::export::scene_thumbnail_with_originals(core, &board.items().into_iter().cloned().collect::<Vec<_>>(), &originals))
            .flatten();
        #[cfg(target_arch = "wasm32")]
        let thumbnail: Option<Vec<u8>> = None;
        write_pur(&pur_board, &groups, thumbnail.as_deref())?
    };
    simplified |= rich_text && !modern;
    let name = crate::export::safe_title(board.title(), 100);
    let mut effects = vec![Effect::SaveFile { name: format!("{name}.pur"), bytes }];
    let dropped_summary: Vec<String> = dropped_counts
        .into_iter()
        .map(|(kind, count)| format!("{count} {kind}{}", if count == 1 { "" } else { "s" }))
        .collect();
    let format = if modern { "PureRef 2" } else { "PureRef 1.x" };
    let notice = if !dropped_summary.is_empty() {
        let items = dropped_summary.join(", ");
        trf("Exported as {format}. Dropped unsupported or missing items: {items}.", &[("format", format), ("items", &items)])
    } else if simplified {
        trf("Exported as {format}. Some item properties were simplified.", &[("format", format)])
    } else {
        trf("Exported as {format}.", &[("format", format)])
    };
    effects.push(Effect::Notice(notice));
    if converted > 0 {
        let count = converted.to_string();
        effects.push(Effect::Notice(if converted == 1 {
            tr("1 image was converted to PNG in the PureRef 1.x copy. The original on this board is unchanged.").into_owned()
        } else {
            trf(
                "{count} images were converted to PNG in the PureRef 1.x copy. The originals on this board are unchanged.",
                &[("count", &count)],
            )
        }));
    }
    Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// The payload a `.pur` export embeds for one original, its extension, and whether it was
/// rasterized. PureRef 2.x (native) embeds every format Qt/PureRef loads unchanged; other
/// images (SVG, QOI, …) become an upright PNG. The 1.x stream (wasm) re-encodes to PNG itself.
#[cfg(feature = "cpu-export")]
fn pur_payload(bytes: Vec<u8>) -> Option<(Vec<u8>, &'static str, bool)> {
    #[cfg(not(target_arch = "wasm32"))]
    let bytes = crate::pack::portable(bytes);
    let mime = ref_pur::probe::probe(&bytes)?.mime;
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(format) = ref_pur::probe::pureref_format(mime) {
            let ext = if format == "JPG" { "jpg" } else { mime.trim_start_matches("image/") };
            return Some((bytes, ext, false));
        }
        let img: image::DynamicImage = if mime == "image/svg+xml" {
            ref_pur::decode::svg_rgba(&bytes, 16384).ok()?.into()
        } else {
            ref_pur::probe::decode_upright(&bytes).ok()?
        };
        let mut png = Vec::new();
        img.write_with_encoder(image::codecs::png::PngEncoder::new(&mut png)).ok()?;
        Some((png, "png", true))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let ext = match mime {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "image/bmp" => "bmp",
            _ => "png",
        };
        Some((bytes, ext, false))
    }
}

/// Write a PureRef 2.1 file with groups where SQLite is available, else PureRef 1.x.
/// Returns the bytes and whether they are PureRef 2.
#[cfg(feature = "cpu-export")]
fn write_pur(board: &PurBoard, groups: &[ref_pur::PurGroupSpec], thumbnail: Option<&[u8]>) -> Result<(Vec<u8>, bool)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        return Ok((ref_pur::write_v2_bytes_with_thumbnail(board, groups, thumbnail)?, true));
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (groups, thumbnail);
        Ok((pur_stream::write(board)?, false))
    }
}

#[cfg(feature = "cpu-export")]
fn parse_hex_rgba(s: &str) -> Option<[u8; 4]> {
    let hex = s.strip_prefix('#')?;
    if !hex.is_ascii() { return None }
    if hex.len() == 6 {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some([r, g, b, 255])
    } else if hex.len() == 8 {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
        Some([r, g, b, a])
    } else {
        None
    }
}


// PureRef's 1.x QDataStream writer operates entirely in memory on every target.
// Ported from ref-pur/src/v1.rs; its public writer currently requires a native file path.
// The writer and `can_encode` are the web (PureRef 1.x) fallback.
#[cfg(feature = "cpu-export")]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod pur_stream {
use anyhow::{Context, Result};
use ref_pur::{PurAffine as Aff, PurBoard, PurImage};
use std::collections::HashMap;
const HEADER: usize = 224;
const IMAGE_ITEM: &str = "GraphicsImageItem";
const TEXT_ITEM: &str = "GraphicsTextItem";
const TEXT_BASE_PX: f64 = 16.;
struct Placement { pix: Aff, crop: [f64; 4] }
impl Placement {
    pub fn from_image(i: &PurImage, w: f64, h: f64) -> Placement {
        let c = i.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]).map(f64::from);
        let crop = [c[0] * w, c[1] * h, (c[0] + c[2]) * w, (c[1] + c[3]) * h];
        let (cw, ch) = (crop[2] - crop[0], crop[3] - crop[1]);
        let center = (
            i.x + cw * i.scale_x.abs() / 2.0,
            i.y + ch * i.scale_y.abs() / 2.0,
        );
        let l = Aff::from_parts(i.scale_x, i.scale_y, i.rotation, 0.0, 0.0);
        let (lx, ly) = l.apply((crop[0] + crop[2]) / 2.0, (crop[1] + crop[3]) / 2.0);
        Placement {
            pix: Aff {
                tx: center.0 - lx,
                ty: center.1 - ly,
                ..l
            },
            crop,
        }
    }
}
fn put_qstring(out: &mut Vec<u8>, s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    out.extend_from_slice(&((units.len() * 2) as u32).to_be_bytes());
    for u in units {
        out.extend_from_slice(&u.to_be_bytes());
    }
}

// ---------------------------------------------------------------- writer

fn put_f64(o: &mut Vec<u8>, v: f64) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn put_u32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn put_matrix(o: &mut Vec<u8>, a: &Aff) {
    for v in [a.a, a.b, 0.0, a.c, a.d, 0.0] {
        put_f64(o, v);
    }
}
fn put_color(o: &mut Vec<u8>, c: [u8; 4]) {
    o.push(1); // RGB
    for v in [c[3], c[0], c[1], c[2]] {
        o.extend_from_slice(&(v as u16 * 257).to_be_bytes());
    }
}

/// Whether `png_for` can encode `i` into a PureRef 1.x PNG payload without error.
pub(super) fn can_encode(i: &PurImage) -> bool {
    png_for(i).is_ok()
}

/// PNG bytes for an image (re-encoded when not PNG or when grayscale is baked).
pub(super) fn png_for(i: &PurImage) -> Result<(Vec<u8>, u32, u32)> {
    // An upright PNG goes as is; one with an `eXIf` turn is re-encoded upright, since 1.x
    // ignores EXIF and would show it sideways.
    if !i.grayscale
        && let Some(p) = ref_pur::probe::probe(&i.bytes)
        && p.mime == "image/png"
        && p.orientation == 1
    {
        return Ok((i.bytes.clone(), p.width, p.height));
    }
    let mut img =
        ref_pur::probe::decode_upright(&i.bytes).with_context(|| format!("decode {}", i.name))?;
    if i.grayscale {
        img = image::DynamicImage::ImageLumaA8(img.to_luma_alpha8());
    }
    let mut out = Vec::new();
    img.write_with_encoder(image::codecs::png::PngEncoder::new(&mut out))?;
    Ok((out, img.width(), img.height()))
}

/// Serialize PureRef 1.x without filesystem or platform services.
pub(super) fn write(board: &PurBoard) -> Result<Vec<u8>> {
    // unique PNGs, each with the placements that use it
    struct Stored {
        png: Vec<u8>,
        w: f64,
        h: f64,
        uses: Vec<usize>,
        start: usize,
        end: usize,
    }
    let mut stored: Vec<Stored> = Vec::new();
    let mut by_key: HashMap<(md5::Digest, bool), usize> = HashMap::new();
    for (k, i) in board.images.iter().enumerate() {
        let key = (md5::compute(&i.bytes), i.grayscale);
        if let Some(&s) = by_key.get(&key) {
            stored[s].uses.push(k);
            continue;
        }
        let (png, w, h) = png_for(i)?;
        by_key.insert(key, stored.len());
        stored.push(Stored {
            png,
            w: w as f64,
            h: h as f64,
            uses: vec![k],
            start: 0,
            end: 0,
        });
    }
    // item ids: images first (in stored order), then texts
    let mut img_id = vec![0u32; board.images.len()];
    let mut next = 0u32;
    for s in &stored {
        for &k in &s.uses {
            img_id[k] = next;
            next += 1;
        }
    }
    let n_images = next;
    let total = n_images + board.texts.len() as u32;

    let mut o = vec![0u8; HEADER];
    let mut h = Vec::new();
    put_qstring(&mut h, "1.10");
    o[..h.len()].copy_from_slice(&h);
    o[12..14].copy_from_slice(&(total.min(u16::MAX as u32) as u16).to_be_bytes());
    o[14..16].copy_from_slice(&(n_images.min(u16::MAX as u32) as u16).to_be_bytes());
    let mut h = Vec::new();
    put_qstring(&mut h, "1.11.1");
    o[24..24 + h.len()].copy_from_slice(&h);
    o[40..44].copy_from_slice(&64u32.to_be_bytes());
    o[108..112].copy_from_slice(&total.to_be_bytes());

    for s in &mut stored {
        s.start = o.len();
        o.extend_from_slice(&s.png);
        s.end = o.len();
        let owner = img_id[s.uses[0]];
        for _ in 1..s.uses.len() {
            put_u32(&mut o, owner);
        }
    }

    // bounds for the canvas rect
    let (mut x0, mut y0, mut x1, mut y1) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for s in &stored {
        for &k in &s.uses {
            let i = &board.images[k];
            let pl = Placement::from_image(i, s.w, s.h);
            let local = Aff::translate(s.w / 2.0, s.h / 2.0).then(&pl.pix); // centred-local → world
            for (u, v) in [
                (pl.crop[0], pl.crop[1]),
                (pl.crop[2], pl.crop[3]),
                (pl.crop[0], pl.crop[3]),
                (pl.crop[2], pl.crop[1]),
            ] {
                let (x, y) = pl.pix.apply(u, v);
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
            let start = o.len();
            o.extend_from_slice(&[0; 8]);
            put_qstring(&mut o, IMAGE_ITEM);
            let name = if i.name.is_empty() { "image" } else { &i.name };
            put_qstring(&mut o, name); // source
            put_qstring(&mut o, name); // name
            put_f64(&mut o, 1.0);
            put_matrix(&mut o, &local);
            put_f64(&mut o, local.tx);
            put_f64(&mut o, local.ty);
            put_f64(&mut o, 1.0);
            put_u32(&mut o, img_id[k]);
            put_f64(&mut o, i.z);
            put_matrix(&mut o, &Aff::ID);
            put_f64(&mut o, -s.w / 2.0);
            put_f64(&mut o, -s.h / 2.0);
            put_f64(&mut o, 1.0);
            let [cx0, cy0, cx1, cy1] = pl.crop;
            let (hw, hh) = (s.w / 2.0, s.h / 2.0);
            let pts = [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1), (cx0, cy0)];
            put_u32(&mut o, pts.len() as u32);
            for (n, (u, v)) in pts.iter().enumerate() {
                put_u32(&mut o, u32::from(n != 0));
                put_f64(&mut o, u - hw);
                put_f64(&mut o, v - hh);
            }
            put_f64(&mut o, 0.0);
            put_u32(&mut o, 1);
            o.push(0);
            o.extend_from_slice(&(-1i64).to_be_bytes());
            put_u32(&mut o, 0); // text children
            let end = o.len() as u64;
            o[start..start + 8].copy_from_slice(&end.to_be_bytes());
        }
    }
    for (n, t) in board.texts.iter().enumerate() {
        let start = o.len();
        o.extend_from_slice(&[0; 8]);
        put_qstring(&mut o, TEXT_ITEM);
        put_qstring(&mut o, &t.text);
        let s = (t.size as f64 / TEXT_BASE_PX).max(1e-3);
        put_matrix(
            &mut o,
            &Aff {
                a: s,
                d: s,
                ..Aff::ID
            },
        );
        put_f64(&mut o, t.x);
        put_f64(&mut o, t.y);
        put_f64(&mut o, 1.0);
        put_u32(&mut o, n_images + n as u32);
        put_f64(&mut o, t.z);
        put_color(&mut o, t.color);
        // QColor stream padding. v1 has no verified bold representation;
        // preserve the color stream and intentionally drop bold.
        o.extend_from_slice(&[0; 2]);
        put_color(&mut o, t.background.unwrap_or([0, 0, 0, 0]));
        o.extend_from_slice(&[0; 2]);
        put_u32(&mut o, 0);
        let end = o.len() as u64;
        o[start..start + 8].copy_from_slice(&end.to_be_bytes());
        (x0, y0, x1, y1) = (x0.min(t.x), y0.min(t.y), x1.max(t.x), y1.max(t.y));
    }
    put_qstring(&mut o, "");
    let refs = o.len() as u64;
    o[16..24].copy_from_slice(&refs.to_be_bytes());
    for s in &stored {
        for (n, &k) in s.uses.iter().enumerate() {
            put_u32(&mut o, img_id[k]);
            let (a, b) = if n == 0 {
                (s.start, s.end)
            } else {
                (s.end + (n - 1) * 4, s.end + n * 4)
            };
            o.extend_from_slice(&(a as u64).to_be_bytes());
            o.extend_from_slice(&(b as u64).to_be_bytes());
        }
    }
    // canvas rect, zoom, view centre
    let m = 2000.0;
    for (k, v) in [x0 - m, y0 - m, x1 + m, y1 + m].into_iter().enumerate() {
        o[112 + k * 8..120 + k * 8].copy_from_slice(&v.to_be_bytes());
    }
    o[144..152].copy_from_slice(&1.0f64.to_be_bytes());
    o[176..184].copy_from_slice(&1.0f64.to_be_bytes());
    o[208..216].copy_from_slice(&1.0f64.to_be_bytes());
    o[216..220].copy_from_slice(&(((x0 + x1) / 2.0) as i32).to_be_bytes());
    o[220..224].copy_from_slice(&(((y0 + y1) / 2.0) as i32).to_be_bytes());
    // checksum: MD5 hex of everything after byte 108, as a UTF-16BE string body
    let sum = format!("{:x}", md5::compute(&o[108..]));
    let mut h = Vec::new();
    put_qstring(&mut h, &sum);
    o[40..108].copy_from_slice(&h);
    Ok(o)
}

}

#[derive(Deserialize)]
struct BundleManifest {
    #[serde(default)]
    title: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

fn read_zip_entry(
    budget: &mut u64,
    entry: zip::read::ZipFile<'_, std::io::Cursor<&[u8]>>,
) -> Result<Vec<u8>> {
    use std::io::Read;
    let size = entry.size();
    ensure!(
        size <= 2 * 1024 * 1024 * 1024
            && size <= *budget
            && size <= entry.compressed_size().saturating_mul(1100).saturating_add(1024 * 1024),
        "{}",
        tr("This board file is damaged or too large to open")
    );
    *budget -= size;
    let mut data = Vec::new();
    entry.take(size + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 == size, "{}", tr("This board file is damaged"));
    Ok(data)
}

/// Incremental progress update reported by [`prepare_board_import`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardImportStep {
    /// Optional explicit phase string (empty to derive from counts).
    pub phase: String,
    /// Number of media items processed so far.
    pub media_done: usize,
    /// Total number of media items discovered.
    pub media_total: usize,
    /// Number of notes/text items discovered.
    pub notes: usize,
    /// Number of images that could not be imported.
    pub dropped_images: usize,
    /// Accumulated conversion warnings.
    pub warnings: Vec<String>,
}

/// Prepared board import ready to persist into the library store and open.
#[derive(Debug)]
pub struct PreparedBoardImport {
    /// Board title.
    pub title: String,
    /// Serialized `Editor` Loro snapshot.
    pub snapshot: Vec<u8>,
    /// Asset metadata keyed by blake3 hash.
    pub assets: BTreeMap<String, Asset>,
    /// Raw blobs keyed by blake3 hash (may be empty if the shell already wrote them off-thread).
    pub blobs: BTreeMap<String, Vec<u8>>,
    /// Conversion warnings recorded during import.
    pub warnings: Vec<String>,
    /// Total media items imported.
    pub media_total: usize,
    /// Total note items imported.
    pub notes: usize,
    /// Dropped image count.
    pub dropped_images: usize,
    /// Content hash of the attached original source file, if any.
    pub source_asset: Option<String>,
}

/// Parse, convert, and hash a `.pur` or `.mir` file without touching `Core::store`.
/// Calls `on_step` with progress updates; returning `false` cancels immediately.
pub fn prepare_board_import<F>(
    board_id: &str,
    name: &str,
    bytes: Vec<u8>,
    mut on_step: F,
) -> Result<PreparedBoardImport>
where
    F: FnMut(BoardImportStep) -> bool,
{
    // A page import's scratch folder is not a board id; its document only needs a valid one.
    let board_id = board_id.strip_prefix(PAGE_IMPORT_PREFIX).unwrap_or(board_id);
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    ensure!(matches!(ext.as_str(), "pur" | "mir"), "{}", tr("Choose a PureRef or MiRef board."));
    ensure!(bytes.len() as u64 <= MAX_FILE_BYTES, "{}", tr("This file is too large to import (max 2 GB)."));
    let title = name.rsplit_once('.').map_or(name, |(title, _)| title);
    if !on_step(BoardImportStep {
        phase: tr("Reading board file…").into_owned(),
        ..Default::default()
    }) {
        anyhow::bail!("{}", tr("Import cancelled"));
    }
    // `.mir` bundles contain `document.loro` + `manifest.json` + `blobs/*`.
    if matches!(ext.as_str(), "mir")
        && bytes.starts_with(b"PK")
        && let Some(prepared) = try_prepare_mir_bundle(board_id, title, &bytes, &mut on_step)?
    {
        return Ok(prepared);
    }
    // Raw MiRef snapshots are already editor documents; 
    if matches!(ext.as_str(), "mir")
        && let Ok(editor) = Editor::from_snapshot(&bytes)
    {
        let view = editor.view()?;
        let board_title = if view.title.trim().is_empty() { title } else { view.title.trim() };
        let mut out = Editor::new(board_id, board_title)?;
        let media_total = view
            .items
            .iter()
            .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video))
            .count();
        let notes = view.items.iter().filter(|n| n.kind == Kind::Note).count();
        if !view.items.is_empty() {
            out.execute(Command::Put { items: view.items })?;
        }
        if !view.groups.is_empty() {
            out.execute(Command::PutGroups { groups: view.groups })?;
        }
        if !view.comment.is_empty() {
            out.execute(Command::Comment { comment: view.comment })?;
        }
        return Ok(PreparedBoardImport {
            title: board_title.into(),
            snapshot: out.snapshot()?,
            assets: BTreeMap::new(),
            blobs: BTreeMap::new(),
            warnings: Vec::new(),
            media_total,
            notes,
            dropped_images: 0,
            source_asset: None,
        });
    }
    let mut dropped_images = 0usize;
    let mut import = if ext == "pur" {
        ref_import::pur_with_progress(&bytes, |step| {
            dropped_images = step.dropped_images;
            on_step(BoardImportStep {
                phase: String::new(),
                media_done: step.media_done,
                media_total: step.media_total,
                notes: step.notes,
                dropped_images: step.dropped_images,
                warnings: step.warnings,
            })
        })?
    } else {
        anyhow::bail!("{}", tr("Choose a PureRef or MiRef board."));
    };
    let mut pur_board_comment: Option<String> = None;
    if ext == "pur" {
        import.items.retain(|item| {
            if item.kind == Kind::Note {
                if item.text == PUR_BOARD_COMMENT_TAG {
                    if !item.comment.is_empty() && pur_board_comment.is_none() {
                        pur_board_comment = Some(item.comment.clone());
                    }
                    return false;
                }
                if let Some(rest) = item.text.strip_prefix(PUR_BOARD_COMMENT_TAG) {
                    if !rest.is_empty() && pur_board_comment.is_none() {
                        pur_board_comment = Some(rest.to_owned());
                    }
                    return false;
                }
            }
            true
        });
        // PureRef keeps each note's centre but saves a stale box size; measure the text again around that centre.
        for item in import.items.iter_mut().filter(|n| matches!(n.kind, Kind::Text | Kind::Note)) {
            crate::text::fit_centered(item);
        }
    }
    let notes = import.items.iter().filter(|n| n.kind == Kind::Note).count();
    let media_total = import.media.len();
    let reported_total = media_total + dropped_images;
    let mut assets = BTreeMap::new();
    let mut remap = BTreeMap::new();
    let mut blobs = BTreeMap::new();
    for media in import.media {
        let Some(data) = import.blobs.remove(&media.key) else { continue };
        ensure!(
            data.len() as u64 <= MAX_MEDIA_FILE_BYTES,
            "{}",
            tr("This media file is too large to import (max 512 MB).")
        );
        let hash = blake3::hash(&data).to_hex().to_string();
        let mime = if media.mime.is_empty() { sniff_mime_and_dims(&data).0 } else { media.mime };
        let dhash = if mime.starts_with("image/") { crate::dedup::dhash_from_bytes(&data) } else { None };
        remap.insert(media.key, hash.clone());
        assets.insert(
            hash.clone(),
            Asset {
                id: hash.clone(),
                name: media.name,
                mime: mime.clone(),
                size: data.len() as u64,
                width: media.width,
                height: media.height,
                duration: None,
                poster: None,
                storage: "native".into(),
                dhash,
                animated: media.animated || is_animated(&mime, &data),
            },
        );
        blobs.insert(hash, data);
        if !on_step(BoardImportStep {
            phase: tr("Saving imported media…").into_owned(),
            media_done: reported_total,
            media_total: reported_total,
            notes,
            dropped_images,
            warnings: import.warnings.clone(),
        }) {
            anyhow::bail!("{}", tr("Import cancelled"));
        }
    }
    for item in &mut import.items {
        if let Some(key) = &item.asset && let Some(hash) = remap.get(key) {
            item.asset = Some(hash.clone());
        }
    }
    let mut editor = Editor::new(board_id, title)?;
    if !import.items.is_empty() {
        editor.execute(Command::Put { items: import.items })?;
    }
    if !import.groups.is_empty() {
        editor.execute(Command::PutGroups { groups: import.groups })?;
    }
    if let Some(comment) = pur_board_comment {
        editor.execute(Command::Comment { comment })?;
    }
    Ok(PreparedBoardImport {
        title: title.into(),
        snapshot: editor.snapshot()?,
        assets,
        blobs,
        warnings: import.warnings,
        media_total,
        notes,
        dropped_images,
        source_asset: None,
    })
}

/// Persist a [`PreparedBoardImport`] into `Core::store` and open the new board.
pub fn commit_prepared_import(
    core: &mut Core,
    board_id: &str,
    prepared: PreparedBoardImport,
) -> Result<Vec<Effect>> {
    ensure!(valid_id(board_id), "Invalid board id");
    let lock = board_mutation_lock(core, board_id)?;
    for (hash, data) in prepared.blobs {
        write_blob(core, Some(board_id), &hash, &data)?;
    }
    write_json(core, &format!("boards/{board_id}/assets.json"), &prepared.assets)?;
    persist(core, board_id, &prepared.title, &prepared.snapshot)?;
    drop(lock);
    let dropped = prepared.dropped_images;
    let mut effects = open(core, board_id);
    if dropped > 0 {
        let n = dropped.to_string();
        effects.push(Effect::Notice(if dropped == 1 {
            tr("1 image could not be imported").into_owned()
        } else {
            trf("{count} images could not be imported", &[("count", &n)])
        }));
    }
    Ok(effects)
}

/// Serialize effective [`CommentsDoc`] threads into exported `.mir` bundle `document.loro` files.
pub(crate) fn attach_comments_to_mir(
    core: &Core,
    effects: Vec<Effect>,
    include_board_thread: bool,
) -> Vec<Effect> {
    cut!();
    let Some(comments) = core.comments.as_ref() else {
        return effects;
    };
    if comments.is_empty() {
        return effects;
    }
    effects
        .into_iter()
        .map(|effect| match effect {
            Effect::SaveFile { name, bytes } if name.ends_with(".mir") => {
                match rewrite_mir_comments(comments, &bytes, include_board_thread) {
                    Ok(updated) => Effect::SaveFile { name, bytes: updated },
                    Err(_) => Effect::SaveFile { name, bytes },
                }
            }
            Effect::SaveFileAs { name, bytes } if name.ends_with(".mir") => {
                match rewrite_mir_comments(comments, &bytes, include_board_thread) {
                    Ok(updated) => Effect::SaveFileAs { name, bytes: updated },
                    Err(_) => Effect::SaveFileAs { name, bytes },
                }
            }
            other => other,
        })
        .collect()
}

fn rewrite_mir_comments(
    comments: &CommentsDoc,
    mir_bytes: &[u8],
    include_board_thread: bool,
) -> Result<Vec<u8>> {
    use std::io::{Cursor, Read, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipArchive, ZipWriter};

    let mut archive = ZipArchive::new(Cursor::new(mir_bytes))?;
    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
    let mut doc_idx = None;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_owned();
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut data)?;
        if name == "document.loro" {
            doc_idx = Some(entries.len());
        }
        entries.push((name, data));
    }
    let Some(idx) = doc_idx else {
        return Ok(mir_bytes.to_vec());
    };
    let mut editor = Editor::from_snapshot(&entries[idx].1)?;
    let view = editor.view()?;
    let mut changed = false;
    if include_board_thread {
        let eff_board = comments.encode_effective_thread(BOARD_TARGET, &view.comment);
        if eff_board != view.comment {
            editor.execute(Command::Comment { comment: eff_board })?;
            changed = true;
        }
    }
    let mut updated_items = Vec::new();
    for mut item in view.items {
        let eff = comments.encode_effective_thread(&item.id, &item.comment);
        if eff != item.comment {
            item.comment = eff;
            updated_items.push(item);
        }
    }
    if !updated_items.is_empty() {
        editor.execute(Command::Put { items: updated_items })?;
        changed = true;
    }
    if !changed {
        return Ok(mir_bytes.to_vec());
    }
    entries[idx].1 = editor.snapshot()?;
    let mut out = Cursor::new(Vec::new());
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    {
        let mut zip = ZipWriter::new(&mut out);
        for (name, data) in entries {
            zip.start_file(name, opts)?;
            zip.write_all(&data)?;
        }
        zip.finish()?;
    }
    Ok(out.into_inner())
}

/// Start a fresh import of a `.pur`/`.mir` file (always a new board unless a `.mir` carries its own id).
pub(crate) fn start_import(
    core: &mut Core,
    mir_id: Option<String>,
    pur_hash: Option<String>,
    name: &str,
    bytes: Vec<u8>,
) -> Result<Vec<Effect>> {
    let board_id = mir_id.unwrap_or_else(|| fresh_id(core));
    if let Some(hash) = pur_hash {
        remember_import(core, &hash, &board_id);
    }
    if core.async_import {
        if core
            .sync
            .import_progress
            .as_ref()
            .is_some_and(|p| !p.finished && !p.cancelled)
        {
            anyhow::bail!("{}", tr("An import is already in progress."));
        }
        let job_id = core.next_import_job_id();
        crate::panels::import_progress::start_job(core, job_id, &board_id, name, bytes.len() as u64);
        return Ok(vec![
            Effect::RunBoardImport { job_id, board_id, name: name.into(), bytes },
            Effect::View,
        ]);
    }
    let prepared = prepare_board_import(&board_id, name, bytes, |_| true)?;
    let warnings = prepared.warnings.clone();
    let mut effects = commit_prepared_import(core, &board_id, prepared)?;
    effects.extend(warnings.into_iter().map(Effect::Notice));
    Ok(effects)
}

/// Toast action "Import a new copy": import the same `.pur` again as a separate board.
pub(crate) fn import_new_copy(core: &mut Core, name: &str, bytes: Vec<u8>) -> Vec<Effect> {
    cut!();
    let hash = import_hash(&bytes);
    start_import(core, None, Some(hash), name, bytes)
        .unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

const IMPORT_HASHES: &str = "import-hashes.json";

fn import_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn import_hashes(core: &Core) -> std::collections::BTreeMap<String, String> {
    core.store
        .read(IMPORT_HASHES)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Board previously imported from a `.pur` with this content hash, when it still exists.
fn imported_board(core: &Core, hash: &str) -> Option<String> {
    let id = import_hashes(core).remove(hash)?;
    (valid_id(&id) && core.store.read(&format!("boards/{id}/doc.loro")).is_some()).then_some(id)
}

fn remember_import(core: &Core, hash: &str, board_id: &str) {
    let mut map = import_hashes(core);
    map.insert(hash.to_owned(), board_id.to_owned());
    // Drop entries whose board is gone so the map stays small.
    map.retain(|_, id| id == board_id || core.store.exists(&format!("boards/{id}/doc.loro")));
    let _ = write_json(core, IMPORT_HASHES, &map);
}

/// Read the board id embedded in a `.mir` bundle's `document.loro`, if present and valid.
fn mir_board_id(bytes: &[u8]) -> Option<String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    let mut budget = 64 * 1024 * 1024u64;
    let doc = read_zip_entry(&mut budget, archive.by_name("document.loro").ok()?).ok()?;
    let id = Editor::from_snapshot(&doc).ok()?.view().ok()?.id;
    valid_id(&id).then_some(id)
}

/// Import a `.mir` zip bundle (`manifest.json` + `document.loro` + `blobs/*`).
/// Returns `Ok(None)` when the zip does not contain `document.loro`.
fn try_prepare_mir_bundle<F>(
    board_id: &str,
    fallback_title: &str,
    bytes: &[u8],
    on_step: &mut F,
) -> Result<Option<PreparedBoardImport>>
where
    F: FnMut(BoardImportStep) -> bool,
{
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let mut budget = 8 * 1024 * 1024 * 1024u64;
    let doc = match archive.by_name("document.loro") {
        Ok(entry) => read_zip_entry(&mut budget, entry)?,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let view = Editor::from_snapshot(&doc)?.view()?;
    let manifest: Option<BundleManifest> = match archive.by_name("manifest.json") {
        Ok(entry) => {
            let data = read_zip_entry(&mut budget, entry)?;
            serde_json::from_slice(&data).ok()
        }
        Err(zip::result::ZipError::FileNotFound) => None,
        Err(err) => return Err(err.into()),
    };
    let board_title = if !view.title.trim().is_empty() {
        view.title.trim().to_owned()
    } else if let Some(t) = manifest.as_ref().map(|m| m.title.trim()).filter(|t| !t.is_empty()) {
        t.to_owned()
    } else if !fallback_title.trim().is_empty() {
        fallback_title.trim().to_owned()
    } else {
        tr("Untitled board").into_owned()
    };
    let mut manifest_assets: BTreeMap<String, Asset> = manifest
        .map(|m| m.assets.into_iter().map(|a| (a.id.clone(), a)).collect())
        .unwrap_or_default();
    let notes = view.items.iter().filter(|n| n.kind == Kind::Note).count();
    let mut blob_indices = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        if let Some(hash) = entry.name().strip_prefix("blobs/")
            && valid_hash(hash)
        {
            blob_indices.push((i, hash.to_owned()));
        }
    }
    let media_total = blob_indices.len();
    if !on_step(BoardImportStep {
        phase: String::new(),
        media_done: 0,
        media_total,
        notes,
        dropped_images: 0,
        warnings: Vec::new(),
    }) {
        anyhow::bail!("{}", tr("Import cancelled"));
    }
    let mut blobs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut assets: BTreeMap<String, Asset> = BTreeMap::new();
    for (done, (i, hash)) in blob_indices.into_iter().enumerate() {
        let entry = archive.by_index(i)?;
        let data = read_zip_entry(&mut budget, entry)?;
        ensure!(blake3::hash(&data).to_hex().as_str() == hash, "Corrupt blob {hash} in .mir");
        let asset = if let Some(mut a) = manifest_assets.remove(&hash) {
            a.id = hash.clone();
            a.size = data.len() as u64;
            if a.mime.is_empty() || a.width <= 0. || a.height <= 0. {
                let (mime, w, h) = sniff_mime_and_dims(&data);
                if a.mime.is_empty() { a.mime = mime; }
                if a.width <= 0. { a.width = w; }
                if a.height <= 0. { a.height = h; }
            }
            a
        } else {
            let (mime, width, height) = sniff_mime_and_dims(&data);
            let dhash = if mime.starts_with("image/") { crate::dedup::dhash_from_bytes(&data) } else { None };
            Asset {
                id: hash.clone(),
                name: hash.clone(),
                animated: is_animated(&mime, &data),
                mime,
                size: data.len() as u64,
                width,
                height,
                duration: None,
                poster: None,
                storage: "native".into(),
                dhash,
            }
        };
        assets.insert(hash.clone(), asset);
        blobs.insert(hash, data);
        if !on_step(BoardImportStep {
            phase: String::new(),
            media_done: done + 1,
            media_total,
            notes,
            dropped_images: 0,
            warnings: Vec::new(),
        }) {
            anyhow::bail!("{}", tr("Import cancelled"));
        }
    }
    let mut editor = Editor::new(board_id, &board_title)?;
    if !view.items.is_empty() {
        editor.execute(Command::Put { items: view.items })?;
    }
    if !view.groups.is_empty() {
        editor.execute(Command::PutGroups { groups: view.groups })?;
    }
    if !view.comment.is_empty() {
        editor.execute(Command::Comment { comment: view.comment })?;
    }
    Ok(Some(PreparedBoardImport {
        title: board_title,
        snapshot: editor.snapshot()?,
        assets,
        blobs,
        warnings: Vec::new(),
        media_total,
        notes,
        dropped_images: 0,
        source_asset: None,
    }))
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_not_supported_io(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    { matches!(error.raw_os_error(), Some(22 | 25 | 38 | 45 | 78 | 95 | 102)) }
    #[cfg(windows)]
    { matches!(error.raw_os_error(), Some(1 | 50 | 87 | 120)) }
    #[cfg(not(any(unix, windows)))]
    { let _ = error; false }
}

#[cfg(not(target_arch = "wasm32"))]
fn busy_io(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    { matches!(error.raw_os_error(), Some(5 | 32 | 33 | 183)) }
    #[cfg(unix)]
    { matches!(error.raw_os_error(), Some(1 | 11 | 13 | 16 | 17 | 26 | 35)) }
    #[cfg(not(any(windows, unix)))]
    { let _ = error; false }
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_file_tolerant_io(file: &std::fs::File) -> std::io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if sync_not_supported_io(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn hash_file_blake3(path: &std::path::Path) -> Result<(u64, String)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 65536];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 { break; }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    Ok((total, hasher.finalize().to_hex().to_string()))
}

#[cfg(not(target_arch = "wasm32"))]
fn copy_file_robust(src: &std::path::Path, dst: &std::path::Path) -> Result<(u64, String)> {
    use std::io::{Read, Write};
    static COPY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let parent = dst.parent().context("destination has no parent")?;
    std::fs::create_dir_all(parent)?;
    let name = dst.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let seq = COPY_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let mut input = std::fs::File::open(src)?;
    let mut tmp = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp_path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 65536];
    let mut total = 0u64;
    let copy_res = (|| -> std::io::Result<()> {
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 { break; }
            total += n as u64;
            hasher.update(&buf[..n]);
            tmp.write_all(&buf[..n])?;
        }
        tmp.flush()?;
        sync_file_tolerant_io(&tmp)?;
        Ok(())
    })();
    drop(tmp);
    if let Err(err) = copy_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    let mut wait = std::time::Duration::from_millis(15);
    let mut last_busy = None;
    for attempt in 0..5 {
        match std::fs::rename(&tmp_path, dst) {
            Ok(()) => {
                last_busy = None;
                break;
            }
            Err(e) if busy_io(&e) => {
                last_busy = Some(e);
                if attempt == 4 { break; }
                std::thread::sleep(wait);
                wait = (wait * 2).min(std::time::Duration::from_millis(200));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(e.into());
            }
        }
    }
    if let Some(rename_err) = last_busy {
        let fallback = (|| -> std::io::Result<()> {
            let mut from = std::fs::File::open(&tmp_path)?;
            let mut out = std::fs::OpenOptions::new().write(true).create(true).open(dst)?;
            let written = std::io::copy(&mut from, &mut out)?;
            out.flush()?;
            out.set_len(written)?;
            sync_file_tolerant_io(&out)?;
            Ok(())
        })();
        let _ = std::fs::remove_file(&tmp_path);
        if fallback.is_err() {
            return Err(rename_err.into());
        }
    }
    Ok((total, hasher.finalize().to_hex().to_string()))
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_library_files(
    root: &std::path::Path,
    rel_dir: &std::path::Path,
    out: &mut Vec<std::path::PathBuf>,
) -> Result<()> {
    let dir = root.join(rel_dir);
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".lock" || name_str == LEGACY_LOCAL_LOCK_FILE || (name_str.starts_with('.') && name_str.ends_with(".tmp")) {
            continue;
        }
        let rel = rel_dir.join(&name);
        if file_type.is_dir() {
            collect_library_files(root, &rel, out)?;
        } else if file_type.is_file() {
            out.push(rel);
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn blob_hash_for_rel(rel: &std::path::Path) -> Option<String> {
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let candidate = match parts.as_slice() {
        [b, _, bl, hash] if b == "boards" && bl == "blobs" => hash.as_str(),
        [bl, hash] if bl == "blobs" => hash.as_str(),
        _ => return None,
    };
    valid_blob_hash(candidate).then(|| candidate.to_ascii_lowercase())
}

/// Copy all boards, blobs, and library sync metadata from `src_root` to `dst_root`,
/// verify every copied file's size and blake3 hash (including content-addressed blob hashes),
/// invoke `on_switch`, and only then delete the old library copy from `src_root`.
/// On any copy, verification, or switch failure, `src_root` is left completely untouched.
#[cfg(not(target_arch = "wasm32"))]
pub fn move_library_dir(
    src_root: &std::path::Path,
    dst_root: &std::path::Path,
    on_switch: impl FnOnce() -> Result<()>,
) -> Result<()> {
    move_library_dir_with_hook(src_root, dst_root, || Ok(()), on_switch)
}

/// Like [`move_library_dir`] with an injectable hook before verification (used in tests).
#[cfg(not(target_arch = "wasm32"))]
pub fn move_library_dir_with_hook(
    src_root: &std::path::Path,
    dst_root: &std::path::Path,
    before_verify: impl FnOnce() -> Result<()>,
    on_switch: impl FnOnce() -> Result<()>,
) -> Result<()> {
    ensure!(dst_root.is_dir(), "Destination folder is unavailable.");
    ensure!(src_root.is_dir(), "Current library folder is unavailable.");
    let dst_canon = std::fs::canonicalize(dst_root).context("Could not resolve destination folder")?;
    let src_canon = std::fs::canonicalize(src_root).context("Could not resolve current library folder")?;
    ensure!(src_canon != dst_canon, "Destination is already the current library folder.");
    ensure!(
        !dst_canon.starts_with(&src_canon) && !src_canon.starts_with(&dst_canon),
        "Choose a folder outside the current library folder."
    );

    let mut rel_files = Vec::new();
    collect_library_files(src_root, std::path::Path::new("boards"), &mut rel_files)?;
    collect_library_files(src_root, std::path::Path::new("blobs"), &mut rel_files)?;
    collect_library_files(src_root, std::path::Path::new("trash"), &mut rel_files)?;
    let sync_rel = std::path::PathBuf::from("studio-sync.json");
    if src_root.join(&sync_rel).is_file() {
        rel_files.push(sync_rel);
    }

    let mut copied: Vec<(std::path::PathBuf, u64, String)> = Vec::with_capacity(rel_files.len());
    for rel in rel_files {
        let src_path = src_root.join(&rel);
        let dst_path = dst_root.join(&rel);
        let expected_size = std::fs::metadata(&src_path)?.len();
        let (written, src_hash) = copy_file_robust(&src_path, &dst_path)
            .with_context(|| format!("Copying {}", rel.display()))?;
        ensure!(written == expected_size, "Size changed while copying {}", rel.display());
        let expected_hash = match blob_hash_for_rel(&rel) {
            Some(blob_hash) => {
                ensure!(
                    src_hash.eq_ignore_ascii_case(&blob_hash),
                    "Source blob integrity mismatch: {}",
                    rel.display()
                );
                blob_hash
            }
            None => src_hash,
        };
        copied.push((rel, expected_size, expected_hash));
    }

    before_verify()?;

    for (rel, expected_size, expected_hash) in &copied {
        let dst_path = dst_root.join(rel);
        let meta = std::fs::metadata(&dst_path)
            .with_context(|| format!("Missing copied file {}", rel.display()))?;
        ensure!(
            meta.is_file() && meta.len() == *expected_size,
            "Verification failed (size mismatch) for {}",
            rel.display()
        );
        let (verified_size, verified_hash) = hash_file_blake3(&dst_path)
            .with_context(|| format!("Verifying {}", rel.display()))?;
        ensure!(
            verified_size == *expected_size && verified_hash.eq_ignore_ascii_case(expected_hash),
            "Verification failed (hash mismatch) for {}",
            rel.display()
        );
    }

    on_switch()?;

    // Only delete the old library copy after full verification and switch succeed.
    // Never touch device-local files (settings.json, sync/, auth/, updates/, window.json).
    let old_boards = src_root.join("boards");
    if old_boards.exists() {
        let _ = std::fs::remove_dir_all(&old_boards);
    }
    for name in ["blobs", "trash"] {
        let old = src_root.join(name);
        if old.exists() {
            let _ = std::fs::remove_dir_all(&old);
        }
    }
    let old_sync = src_root.join("studio-sync.json");
    if old_sync.is_file() {
        let _ = std::fs::remove_file(&old_sync);
    }
    Ok(())
}

/// Persist `libraryFolder` as the verified switch step of a library-root move.
///
/// Pass this (or [`move_library_dir_persisting`]) as `on_switch` to [`move_library_dir`]: the write
/// runs after every copied file verified and before the source boards are removed, so a failed
/// settings write aborts the move with the old library intact instead of leaving the app configured
/// for a folder that was just emptied.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_library_folder(store: &dyn crate::Store, path: &str) -> Result<()> {
    crate::settings::save_value(store, "libraryFolder", crate::settings::Value::Text(path.to_owned()))?;
    Ok(())
}

/// Move the library, persisting the new folder before the source is removed, then publish the root.
///
/// This is [`move_library_dir`] with the only ordering that cannot strand the library: the new
/// `libraryFolder` is durable before the old boards disappear, and `publish_root` (the in-memory
/// root switch) runs only after that write succeeded. Any failure leaves the source library complete.
#[cfg(not(target_arch = "wasm32"))]
pub fn move_library_dir_persisting(
    src_root: &std::path::Path,
    dst_root: &std::path::Path,
    store: &dyn crate::Store,
    folder: &str,
    publish_root: impl FnOnce(),
) -> Result<()> {
    move_library_dir(src_root, dst_root, || {
        save_library_folder(store, folder)?;
        publish_root();
        Ok(())
    })
}

#[cfg(test)]
/// Shared service test fixtures and the named library regression tests.
pub(crate) mod tests {
    use super::*;
    use crate::{Device, Store, action::Action};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[test]
    fn preview_tiles_keep_the_board_layout() {
        let node = |id: &str, kind: &str, x: f64, w: f64, z: f64, fill: &str| -> Node { serde_json::from_value(serde_json::json!({
            "id": id, "kind": kind, "x": x, "y": 0, "width": w, "height": 100, "rotation": 0, "opacity": 1, "z": z,
            "locked": false, "name": "", "fill": fill, "stroke": "transparent", "strokeWidth": 0, "text": "",
            "fontSize": 24, "points": [], "asset": null, "url": null, "comment": "" })).unwrap() };
        let (swatch, note, text) = (node("s", "swatch", 0., 100., 2., "#18364a"), node("n", "note", 300., 100., 1., "#18364a"),
            node("t", "text", 900., 10., 0., "#ffffff"));
        let tiles = preview_tiles(&[swatch, note, text], &BTreeMap::new());
        // Text is left out; z order kept; 400 x 100 of content fits 408 wide, centred in 440 x 240.
        assert_eq!(tiles.len(), 2);
        let px = |t: &PreviewTile| [t.rect[0] * 440., t.rect[1] * 240., t.rect[2] * 440., t.rect[3] * 240.].map(|v| v.round());
        assert_eq!(px(&tiles[0]), [322., 69., 102., 102.]);
        assert_eq!(px(&tiles[1]), [16., 69., 102., 102.]);
    }

    #[test]
    fn favicon_hash_takes_the_largest_image_and_ignores_the_rest() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let node = |id: &str, kind: &str, w: f64, asset: Option<&str>| -> Node { serde_json::from_value(serde_json::json!({
            "id": id, "kind": kind, "x": 0, "y": 0, "width": w, "height": 100, "rotation": 0, "opacity": 1, "z": 0,
            "locked": false, "name": "", "fill": "#18364a", "stroke": "transparent", "strokeWidth": 0, "text": "",
            "fontSize": 24, "points": [], "asset": asset, "url": null, "comment": "" })).unwrap() };
        let (note, bad, small, big, tie) = (node("n", "note", 900., None), node("x", "image", 900., Some("nothex")),
            node("s", "image", 100., Some(&a)), node("g", "gif", 300., Some(&b)), node("t", "image", 300., Some(&a)));
        assert_eq!(favicon_hash(&[]), None);
        assert_eq!(favicon_hash(&[&note, &bad]), None);
        assert_eq!(favicon_hash(&[&note, &small, &big, &bad]), Some(b.clone()));
        assert_eq!(favicon_hash(&[&big, &tie]), Some(b));
    }

    #[test]
    fn mp4_size_comes_from_the_video_track() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/design/final/fixture-art/galleon_sail_loop_v03.mp4")).unwrap();
        assert_eq!(sniff_mime_and_dims(&bytes), ("video/mp4".into(), 960., 564.));
        assert_eq!(mp4_dims(b"\0\0\0\x08ftyp\0\0\0\x10moov\xff\xff\xff\xff"), None);
    }

    /// In-memory storage with folder semantics and injectable write failures.
    #[derive(Clone, Default)]
    pub(crate) struct Memory {
        /// Stored files.
        pub files: Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
        /// Fail writes while this flag is set.
        pub fail: Rc<Cell<bool>>,
        doc_writes: Rc<Cell<usize>>,
    }

    impl Store for Memory {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.files.borrow().get(name).cloned() }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            if self.fail.get() { return Err(std::io::Error::other("Disk full")) }
            if name.ends_with("/doc.loro") {
                self.doc_writes.set(self.doc_writes.get() + 1);
            }
            self.files.borrow_mut().insert(name.into(), bytes.to_vec());
            Ok(())
        }
        fn list(&self, dir: &str) -> Vec<String> {
            let prefix = format!("{dir}/");
            let names: std::collections::BTreeSet<_> = self.files.borrow().keys()
                .filter_map(|n| n.strip_prefix(&prefix)?.split('/').next().map(str::to_owned)).collect();
            names.into_iter().collect()
        }
        fn remove(&self, name: &str) -> std::io::Result<()> {
            self.files.borrow_mut().retain(|n, _| n != name && !n.starts_with(&format!("{name}/")));
            Ok(())
        }
    }

    struct Clock(Rc<Cell<u64>>);
    impl Device for Clock {
        fn now_ms(&self) -> u64 { self.0.get() }
        fn node_id(&self) -> String { "test-node".into() }
        fn sign(&self, _: &[u8]) -> String { String::new() }
    }

    /// Build a core with a controllable device clock and observable store.
    pub(crate) fn setup() -> (Core, Memory, Rc<Cell<u64>>) {
        let store = Memory::default();
        let now = Rc::new(Cell::new(100_000));
        let mut core = Core::new(Box::new(store.clone()), 42);
        core.set_device(Box::new(Clock(now.clone())));
        (core, store, now)
    }

    /// Dispatch an event and execute any routed [`Effect::OpenIntent`] on this session.
    ///
    /// A tab-enabled desktop core emits an open intent instead of mutating itself; the single-window
    /// shell (and its Wave 4 WindowHost routing) executes the chosen source afterwards. Tests that
    /// exercise the actual open path use this helper so the intent still reaches `execute_open`.
    pub(crate) fn dispatch_open(core: &mut Core, event: Event) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(event, &state);
        let intents: Vec<crate::OpenIntent> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::OpenIntent(intent) => Some(intent.clone()),
                _ => None,
            })
            .collect();
        effects.retain(|effect| !matches!(effect, Effect::OpenIntent(_)));
        for intent in intents {
            effects.extend(core.execute_open(intent.source));
        }
        effects
    }

    /// Populate the current board with notes using the editor's native commands.
    pub(crate) fn populate(core: &mut Core, count: usize) {
        let nodes = (0..count).map(|n| {
            let mut node = item(&format!("n{n}"), Kind::Note, n as f64 * 20., 0.);
            node.text = format!("Note {n}");
            node
        }).collect();
        core.board.as_mut().unwrap().commit(Command::Put { items: nodes }).unwrap();
        core.library.dirty = true;
    }

    /// Assert that an operation did not report an error effect.
    pub(crate) fn successful(effects: Vec<Effect>) {
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
    }

    #[test]
    fn studio_board_roundtrip() {
        let (mut core, store, now) = setup();
        // Studio's create/save path is exactly Editor::new -> execute -> snapshot.
        let mut editor = Editor::new("studio-board", "Studio fixture").unwrap();
        let mut note = item("studio-note", Kind::Note, 12., 24.);
        note.text = "Original text".into();
        editor.execute(Command::Put { items: vec![note] }).unwrap();
        let fixture = editor.snapshot().unwrap();
        store.write("boards/studio-board/doc.loro", &fixture).unwrap();
        store.write("boards/studio-board/board.json", br##"{
            "id":"studio-board", "title":"Studio fixture", "created":"2026-11-18T12:00:00Z",
            "updated":123, "blob_ext":{}, "futureField":true
        }"##).unwrap();
        // A Studio-generated history entry must appear without migration.
        let view = editor.view().unwrap();
        let history = serde_json::json!({
            "meta":{"id":"0000000000123-0", "created":123, "kind":"manual", "label":"Studio review",
                "items":1, "images":0, "author":null}, "title":view.title, "items":view.items,
        });
        store.write("boards/studio-board/versions/0000000000123-0.json",
            &serde_json::to_vec(&history).unwrap()).unwrap();
        let effects = open(&mut core, "studio-board");
        assert!(effects.contains(&Effect::BoardChanged));
        successful(effects);
        assert_eq!(versions::list(&core)[0].label, "Studio review");
        let state = core.ui_state(false, false);
        successful(core.dispatch(Event::Text("studio-note".into(), "Core edit".into()), &state));
        now.set(102_000);
        successful(save(&mut core));
        let bytes = store.read("boards/studio-board/doc.loro").unwrap();
        let studio_view = Editor::from_snapshot(&bytes).unwrap().view().unwrap();
        assert_eq!(studio_view.id, "studio-board");
        assert_eq!(studio_view.items[0].text, "Core edit");
        let meta = json(&core, "boards/studio-board/board.json");
        assert_eq!(meta["created"], "2026-11-18T12:00:00Z");
        assert_eq!(meta["futureField"], true);
        successful(open(&mut core, "studio-board"));
        assert_eq!(core.board().unwrap().get("studio-note").unwrap().text, "Core edit");
    }

    #[test]
    fn dirty_board_saved_on_tick() {
        let (mut core, store, now) = setup();
        successful(create(&mut core, "Autosave", ""));
        populate(&mut core, 1);
        successful(save(&mut core));
        let state = core.ui_state(false, false);
        successful(core.dispatch(Event::Text("n0".into(), "Last edit".into()), &state));
        assert!(core.library.dirty);
        now.set(now.get() + 1000);
        store.fail.set(true);
        let state = core.ui_state(false, false);
        assert!(core.dispatch(Event::Tick, &state).iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(core.library.dirty);
        store.fail.set(false);
        successful(core.dispatch(Event::Tick, &state));
        assert!(!core.library.dirty);
        let path = format!("boards/{}/doc.loro", core.board_id().unwrap());
        assert_eq!(Editor::from_snapshot(&store.read(&path).unwrap()).unwrap().view().unwrap().items[0].text,
            "Last edit");
        // Duplicate routes through commit_board and marks the board dirty for autosave.
        core.selection = vec!["n0".into()];
        let state = core.ui_state(false, false);
        successful(core.dispatch(Event::Run(Action::Duplicate), &state));
        assert!(core.library.dirty);
        now.set(now.get() + 1000);
        successful(core.dispatch(Event::Tick, &state));
        assert_eq!(Editor::from_snapshot(&store.read(&path).unwrap()).unwrap().view().unwrap().items.len(), 2);
    }

    #[test]
    fn a_new_text_is_autosaved_and_reopens_with_latest_typing_before_text_end() {
        let (mut core, store, now) = setup();
        successful(create(&mut core, "Autosave", ""));
        let board_id = core.board_id().unwrap().to_owned();
        let state = core.ui_state(false, false);
        let effects = core.dispatch(Event::Run(Action::NewText), &state);
        let id = effects.into_iter().find_map(|effect| match effect {
            Effect::BeginEdit(id) => Some(id),
            _ => None,
        }).unwrap();
        core.dispatch(Event::TextStart, &state);
        let state = core.ui_state(false, true);
        successful(core.dispatch(Event::Text(id.clone(), "H".into()), &state));
        successful(core.dispatch(Event::Text(id.clone(), "Hi from a live editor".into()), &state));
        now.set(now.get() + 1000);
        successful(core.dispatch(Event::Tick, &state));
        assert!(core.editing_text);

        let snapshot = store.read(&format!("boards/{board_id}/doc.loro")).unwrap();
        let reopened = Board::from_snapshot(&snapshot, core.seed).unwrap();
        assert_eq!(reopened.committed(&id).unwrap().text, "Hi from a live editor");
    }

    #[test]
    fn a_failed_text_fill_write_is_reported_and_retried_on_save() {
        let (mut core, store, now) = setup();
        successful(create(&mut core, "Text fill", ""));
        let id = core.board_id().unwrap().to_owned();
        let state = core.ui_state(false, false);
        successful(core.dispatch(Event::Run(Action::Tool(crate::Tool::Text)), &state));
        let fill = |color: &str| Event::Edit(vec![], crate::edit::Edit::BoxFill(color.into()));
        successful(core.dispatch(fill("#112233"), &state));

        store.fail.set(true);
        let effects = core.dispatch(fill("#224466"), &state);
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Error(error) if error.contains("Disk full"))));
        assert_eq!(core.board_text_fill.as_deref(), Some("#224466"));
        assert_eq!(load_board_text_fill(&core, &id).as_deref(), Some("#112233"));
        assert!(needs_save(&core));

        // A picker preview can change the display while the committed fill is queued.
        core.set_board_text_fill("#336699", false).unwrap();
        store.fail.set(false);
        now.set(now.get() + 1000);
        successful(core.dispatch(Event::Tick, &state));
        assert!(!needs_save(&core));
        successful(open(&mut core, &id));
        assert_eq!(core.board_text_fill.as_deref(), Some("#224466"));
    }

    #[test]
    fn deleting_the_open_board_releases_its_downloads_and_decoders() {
        let (mut core, _, _) = setup();
        successful(create(&mut core, "Doomed", ""));
        let board_id = core.board_id().unwrap().to_owned();
        let mut vid = item("v1", Kind::Video, 0., 0.);
        vid.name = "loop.mp4".into();
        core.commit_board(Command::Put { items: vec![vid] });
        let _ = crate::media::open(&mut core, "v1");
        let _ = crate::media::request_url(&mut core, "https://example.com/ref.png", Kind::Image).unwrap();
        assert_eq!(core.media.pending_fetches.len(), 1);
        assert!(core.media.playback["v1"].playing);

        let fx = delete(&mut core, &board_id);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert!(fx.contains(&Effect::BoardChanged));
        // The board those belonged to is gone: a reply that lands later must find nothing to place and
        // must not report a download failure on whatever opens next.
        assert!(core.media.pending_fetches.is_empty());
        assert!(core.media.playback.is_empty() && core.media.active.is_none());
        assert!(core.busy().is_none());
    }

    #[test]
    fn switching_the_library_folder_releases_the_left_folder_downloads() {
        let (mut core, _, _) = setup();
        successful(create(&mut core, "Old folder", ""));
        let _ = crate::media::request_url(&mut core, "https://example.com/ref.png", Kind::Image).unwrap();
        assert_eq!(core.media.pending_fetches.len(), 1);

        let fx = on_folder_switched(&mut core, "/elsewhere/library".into(), Ok(()));
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert!(fx.contains(&Effect::BoardChanged));
        assert!(core.board_id().is_none());
        assert!(core.media.pending_fetches.is_empty(), "the old folder's download cannot land in the new one");
        assert!(core.busy().is_none());
    }

    #[test]
    fn renaming_open_board_keeps_media_playback_and_pending_fetches() {
        let (mut core, _, _) = setup();
        successful(create(&mut core, "Original", ""));
        let board_id = core.board_id().unwrap().to_owned();
        let mut vid = item("v1", Kind::Video, 0., 0.);
        vid.name = "loop.mp4".into();
        core.commit_board(Command::Put { items: vec![vid] });
        let _ = crate::media::open(&mut core, "v1");
        let _ = crate::media::request_url(&mut core, "https://example.com/ref.png", Kind::Image).unwrap();
        assert_eq!(core.media.active.as_deref(), Some("v1"));
        assert!(core.media.playback["v1"].playing);
        assert_eq!(core.media.pending_fetches.len(), 1);

        let fx = rename(&mut core, &board_id, "Renamed");
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert!(!fx.iter().any(|e| matches!(e, Effect::Media { playing: false, .. })));
        assert_eq!(core.board().unwrap().title(), "Renamed");
        assert_eq!(core.media.active.as_deref(), Some("v1"));
        assert!(core.media.playback["v1"].playing);
        assert_eq!(core.media.pending_fetches.len(), 1);
    }

    #[test]
    fn layers_collapsed_persists_across_reopen() {
        let (mut core, _, _) = setup();
        successful(create(&mut core, "Pages", "three-pages"));
        let board_id = core.board_id().unwrap().to_owned();
        let page_id = core.board().unwrap().items().iter().find(|n| n.kind == Kind::Page).unwrap().id.clone();

        let state = core.ui_state(false, false);
        let _ = core.dispatch(
            Event::Ui(crate::ui::Panel::Layers, format!("layers:toggle:{page_id}"), crate::ui::Value::Click),
            &state,
        );
        assert!(core.layers_collapsed.contains(&page_id));

        // Simulate restart / reopen.
        core.board = None;
        core.board_id = None;
        core.layers_collapsed.clear();
        successful(open(&mut core, &board_id));
        assert!(core.layers_collapsed.contains(&page_id));
    }

    #[test]
    fn pur_export_keeps_groups_as_pureref_groups() {
        let (mut core, _, _) = setup();
        successful(create(&mut core, "Grouped", ""));
        let mut a = item("note-a", Kind::Note, 0., 0.);
        let mut b = item("note-b", Kind::Note, 300., 0.);
        let c = item("note-c", Kind::Note, 600., 0.);
        a.group = Some("group-1".into());
        b.group = Some("group-1".into());
        a.text = "left".into();
        b.text = "right".into();
        let fx = core.commit_board(Command::Put { items: vec![a, b, c] });
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");

        let fx = export_pur(&mut core);
        let bytes = fx
            .iter()
            .find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes.clone()), _ => None })
            .expect("expected .pur SaveFile");
        let parsed = ref_pur::read_bytes(&bytes).unwrap();
        assert!(parsed.version.starts_with('2'), "{}", parsed.version);
        assert_eq!(parsed.groups.len(), 1);
        let group = parsed.groups[0].source_id.unwrap();
        let members: Vec<&str> = parsed
            .texts
            .iter()
            .filter(|t| parsed.scene[&t.source_id.unwrap()].parent_id == group)
            .map(|t| t.text.as_str())
            .collect();
        assert_eq!(members.len(), 2);
        assert!(members.contains(&"left") && members.contains(&"right"));
    }

    #[test]
    fn pur_export_reports_dropped_items_and_keeps_table_text() {
        let (mut core, _, _) = setup();
        successful(create(&mut core, "Mixed:Board/1", ""));
        let mut tbl = crate::tool::place(crate::tool::Tool::Table, [0., 0.], 1., 0).unwrap();
        tbl.id = "t1".into();
        tbl.name = "Shot list".into();
        tbl.table.as_mut().unwrap().rows[0][0].text = "Opening".into();
        let vid = item("v1", Kind::Video, 100., 0.);
        let rect = item("r1", Kind::Rectangle, 200., 0.);
        let path = item("p1", Kind::Path, 300., 0.);
        core.commit_board(Command::Put { items: vec![tbl, vid, rect, path] });

        let fx = export_pur(&mut core);
        let (name, bytes) = fx
            .iter()
            .find_map(|e| match e {
                Effect::SaveFile { name, bytes } => Some((name.clone(), bytes.clone())),
                _ => None,
            })
            .expect("expected .pur SaveFile");
        assert_eq!(name, "MixedBoard1.pur");
        let parsed = ref_pur::read_bytes(&bytes).unwrap();
        assert!(parsed.texts.iter().any(|t| t.text.contains("Shot list") && t.text.contains("Opening")));
        let notice = fx
            .iter()
            .find_map(|e| match e {
                Effect::Notice(m) => Some(m.as_str()),
                _ => None,
            })
            .expect("expected notice");
        assert!(notice.contains("1 video"), "{notice}");
        assert!(notice.contains("1 shape"), "{notice}");
        assert!(notice.contains("1 drawing"), "{notice}");
    }

    /// Store wrapper that records every blob publish while keeping the default reuse decision.
    #[derive(Clone, Default)]
    struct PublishStore {
        inner: Memory,
        publishes: Rc<Cell<usize>>,
        writes: Rc<Cell<usize>>,
    }
    impl Store for PublishStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.inner.read(name) }
        fn size(&self, name: &str) -> Option<u64> { self.inner.size(name) }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.inner.write(name, bytes)
        }
        fn publish_blob(&self, name: &str, bytes: &[u8]) -> std::io::Result<bool> {
            self.publishes.set(self.publishes.get() + 1);
            let written = self.inner.publish_blob(name, bytes)?;
            if written {
                self.writes.set(self.writes.get() + 1);
            }
            Ok(written)
        }
    }

    fn png_4x4(r: u8, g: u8, b: u8) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([r, g, b, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        cursor.into_inner()
    }

    #[test]
    fn storing_an_existing_blob_still_asks_the_store_to_publish_it() {
        let store = PublishStore::default();
        let (publishes, writes) = (store.publishes.clone(), store.writes.clone());
        let mut core = Core::new(Box::new(store.clone()), 7);
        successful(create(&mut core, "Blobs", ""));
        let board = core.board_id().unwrap().to_owned();
        let bytes = png_4x4(200, 40, 40);
        let hash = blake3::hash(&bytes).to_hex().to_string();
        successful(file(&mut core, "add-media", "a.png", bytes.clone()));
        assert_eq!(publishes.get(), 1);

        // The same bytes again (a phone re-adding a blob the device already holds): the store decides
        // to reuse them, but it still sees the publish, so it can record what it serves.
        successful(file(&mut core, "add-media", "a.png", bytes.clone()));
        assert_eq!(publishes.get(), 2);
        assert_eq!(writes.get(), 1, "a complete blob is reused without a second write");
        assert_eq!(core.store.read(&blob_path(Some(&board), &hash).unwrap()).unwrap(), bytes);
    }

    #[test]
    fn storing_a_truncated_blob_repairs_it_instead_of_trusting_the_path() {
        let store = PublishStore::default();
        let (publishes, writes) = (store.publishes.clone(), store.writes.clone());
        let mut core = Core::new(Box::new(store.clone()), 7);
        successful(create(&mut core, "Blobs", ""));
        let board = core.board_id().unwrap().to_owned();
        let bytes = png_4x4(20, 160, 90);
        let hash = blake3::hash(&bytes).to_hex().to_string();
        store.inner.write(&blob_path(Some(&board), &hash).unwrap(), &bytes[..bytes.len() / 2]).unwrap();

        successful(file(&mut core, "add-media", "a.png", bytes.clone()));
        assert_eq!(publishes.get(), 1);
        assert_eq!(writes.get(), 1, "a partial file from an interrupted copy is rewritten");
        assert_eq!(core.store.read(&blob_path(Some(&board), &hash).unwrap()).unwrap(), bytes);
    }

    #[test]
    fn library_cache_corrupt_boards_and_duplicate() {
        #[derive(Clone, Default)]
        struct CountingStore {
            inner: Memory,
            reads: Rc<Cell<usize>>,
        }
        impl Store for CountingStore {
            fn read(&self, name: &str) -> Option<Vec<u8>> {
                self.reads.set(self.reads.get() + 1);
                self.inner.read(name)
            }
            fn size(&self, name: &str) -> Option<u64> {
                self.inner.files.borrow().get(name).map(|b| b.len() as u64)
            }
            fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
                self.inner.write(name, bytes)
            }
            fn list(&self, dir: &str) -> Vec<String> {
                self.inner.list(dir)
            }
            fn remove(&self, name: &str) -> std::io::Result<()> {
                self.inner.remove(name)
            }
        }

        let store = CountingStore::default();
        let reads = store.reads.clone();
        let mut core = Core::new(Box::new(store.clone()), 7);
        successful(create(&mut core, "Main", ""));
        let main_id = core.board_id().unwrap().to_owned();
        let png = {
            let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        successful(file(&mut core, "add-media", "dot.png", png.clone()));
        let mut member = core.board().unwrap().items()[0].clone();
        member.group = Some("g".into());
        let group = ref_editor::Group { fill: Some("#20304080".into()), ..Default::default() };
        successful(core.commit_board(Command::PutBundle {
            items: vec![member],
            groups: BTreeMap::from([("g".into(), group.clone())]),
        }));
        successful(save(&mut core));
        // Inject a corrupt board folder directly in store and invalidate cache.
        store.inner.write("boards/bad-board/board.json", br#"{"title":"Broken Board"}"#).unwrap();
        store.inner.write("boards/bad-board/doc.loro", b"not-a-loro-doc").unwrap();
        invalidate_cache(&core);
        core.board = None;
        core.board_id = None;

        // First list builds the cache (and uses size() instead of reading blob bytes).
        reads.set(0);
        let first = list(&core);
        assert_eq!(first.len(), 1);
        assert!(first[0].bytes >= png.len() as u64);
        let first_reads = reads.get();
        assert!(first_reads > 0);

        // Subsequent Home frames hit the cache with zero store reads.
        reads.set(0);
        let second = list(&core);
        let corrupt = corrupt_boards(&core);
        assert_eq!(reads.get(), 0);
        assert_eq!(second.len(), 1);
        assert_eq!(corrupt.len(), 1);
        assert_eq!(corrupt[0].id, "bad-board");
        assert_eq!(corrupt[0].title, "Broken Board");

        // Duplicate board creates a copy with its blobs and invalidates the cache.
        let dup_fx = duplicate_board(&mut core, &main_id);
        assert!(dup_fx.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("Main copy"))));
        assert_eq!(list(&core).len(), 2);
        let copy_summary = list(&core).into_iter().find(|b| b.id != main_id).unwrap();
        assert_eq!(copy_summary.title, "Main copy");
        assert_eq!(copy_summary.item_count, 1);
        let copy = core.store.read(&format!("boards/{}/doc.loro", copy_summary.id)).unwrap();
        let copied_view = Editor::from_snapshot(&copy).unwrap().view().unwrap();
        assert_eq!(copied_view.items[0].group.as_deref(), Some("g"));
        assert_eq!(copied_view.groups["g"], group);
    }

    #[test]
    fn recents_pin_order() {
        let (mut core, store, now) = setup();
        store.write("studio-sync.json", br#"{"displayName":"Ada","boards":{"keep":{"lan":true}}}"#).unwrap();
        successful(create(&mut core, "First", ""));
        let first = core.board_id().unwrap().to_owned();
        successful(toggle_pin(&mut core, &first));
        now.set(now.get() + 2000);
        successful(create(&mut core, "Second", ""));
        let recent = recents(&core);
        assert_eq!(recent[0].id, first);
        assert!(recent[0].pinned);
        assert!(recent[1].opened > recent[0].opened);
        successful(clear_recent(&mut core));
        assert_eq!(recents(&core).len(), 1);
        assert_eq!(json(&core, "studio-sync.json")["boards"]["keep"]["lan"], true);
        assert_eq!(json(&core, "studio-sync.json")["displayName"], "Ada");
    }

    #[test]
    fn open_most_recent_reopens_the_newest_other_board() {
        let (mut core, _, now) = setup();
        assert_eq!(
            open_most_recent(&mut core),
            vec![Effect::Notice("No recent boards".into()), Effect::View],
            "an empty library reports that there is nothing to reopen"
        );
        successful(create(&mut core, "First", ""));
        let first = core.board_id().unwrap().to_owned();
        now.set(now.get() + 1000);
        successful(create(&mut core, "Second", ""));
        let second = core.board_id().unwrap().to_owned();
        // A tabbed host gets an open intent for the older board instead of a silent mutation.
        let effects = open_most_recent(&mut core);
        assert!(
            matches!(effects.as_slice(), [Effect::OpenIntent(intent)]
                if intent.disposition == crate::OpenDisposition::Default
                    && intent.source == crate::OpenSource::Board(first.clone())),
            "{effects:?}"
        );
        assert_eq!(core.board_id().unwrap(), second, "the open board is untouched until the host routes the intent");
        // A single-window core opens it directly.
        core.set_capabilities(crate::Capabilities { tabs: false, ..crate::Capabilities::all() });
        successful(open_most_recent(&mut core));
        assert_eq!(core.board_id().unwrap(), first);
    }

    #[test]
    fn open_scene_location_reveals_the_open_board_only() {
        let (mut core, _, _) = setup();
        assert_eq!(
            open_scene_location(&core),
            vec![Effect::Notice("Open a board first to show its location.".into()), Effect::View],
            "Home has no scene folder to reveal"
        );
        successful(create(&mut core, "Location", ""));
        let id = core.board_id().unwrap().to_owned();
        assert_eq!(open_scene_location(&core), vec![Effect::RevealBoard(id)]);
        // A shell without a folder picker (web) reports instead of revealing a path it cannot open.
        core.set_capabilities(crate::Capabilities { folder_picker: false, ..crate::Capabilities::all() });
        assert_eq!(
            open_scene_location(&core),
            vec![Effect::Notice("Open a board first to show its location.".into()), Effect::View]
        );
    }

    #[test]
    fn relink_repairs_a_missing_blob_and_repoints_the_items() {
        let (mut core, store, _) = setup();
        successful(create(&mut core, "Relink", ""));
        let original = png_4x4(200, 10, 10);
        successful(file(&mut core, "add-media", "shot.png", original.clone()));
        let item_id = core.selection[0].clone();
        let old = core.board().unwrap().get(&item_id).unwrap().asset.clone().unwrap();
        assert!(missing_media(&core).is_empty(), "a stored blob is not missing");
        assert_eq!(
            relink_missing(&mut core),
            vec![Effect::Notice("No missing files".into()), Effect::View]
        );

        // A partial sync leaves the item pointing at a blob this device no longer holds.
        store.remove(&blob_path(core.board_id.as_deref(), &old).unwrap()).unwrap();
        let missing = missing_media(&core);
        assert_eq!(missing.len(), 1);
        assert_eq!((missing[0].hash.as_str(), missing[0].name.as_str()), (old.as_str(), "shot.png"));
        assert_eq!(missing[0].items, vec![item_id.clone()]);
        let pick = relink_missing(&mut core);
        assert!(
            matches!(pick.as_slice(), [Effect::PickFile { purpose, .. }] if *purpose == format!("relink:{old}")),
            "{pick:?}"
        );

        // The picked file is a different image: the item is repointed in one undo step and the old asset leaves the catalog.
        let replacement = png_4x4(10, 200, 10);
        let effects = file(&mut core, &format!("relink:{old}"), "shot.png", replacement.clone());
        assert!(effects.iter().any(|e| matches!(e, Effect::Notice(m) if m == "File found")), "{effects:?}");
        let new = core.board().unwrap().get(&item_id).unwrap().asset.clone().unwrap();
        assert_ne!(new, old);
        assert_eq!(blob(&core, &new).unwrap(), replacement);
        assert!(missing_media(&core).is_empty());
        assert!(!core.library.assets.contains_key(&old), "the orphaned asset leaves the catalog");
        assert_eq!(core.library.assets.get(&new).map(|a| a.name.as_str()), Some("shot.png"), "the original file name stays");

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(core.board().unwrap().get(&item_id).unwrap().asset.as_deref(), Some(old.as_str()));
    }

    #[test]
    fn pur_import_creates_board() {
        let (mut core, store, _) = setup();
        successful(create(&mut core, "Import fixture", ""));
        populate(&mut core, 1);
        let png = {
            let image = image::RgbaImage::from_pixel(16, 12, image::Rgba([200, 20, 100, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            image.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        successful(file(&mut core, "add-media", "picture.png", png.clone()));
        let old = core.board_id().unwrap().to_owned();
        let export = export_pur(&mut core).into_iter().find_map(|effect| match effect {
            Effect::SaveFile { bytes, .. } => Some(bytes), _ => None,
        }).unwrap();
        successful(file(&mut core, "import", "Imported.pur", export));
        assert_ne!(core.board_id().unwrap(), old);
        assert_eq!(core.board().unwrap().title(), "Imported");
        assert_eq!(core.board().unwrap().items().len(), 2);
        let image = core.board().unwrap().items().into_iter().find(|n| n.kind == Kind::Image).unwrap();
        let hash = image.asset.as_ref().unwrap();
        assert_eq!(hash.len(), 64);
        assert_eq!(blob(&core, hash).unwrap(), png);
        assert!(core.library.assets.contains_key(hash));
        assert!(store.read(&format!("boards/{}/blobs/{hash}", core.board_id().unwrap())).is_some());
        let saved = core.board().unwrap().snapshot().unwrap();
        assert_eq!(Editor::from_snapshot(&saved).unwrap().view().unwrap().sources.len(), 0, "new imports keep no original file");
        assert_eq!(list(&core).len(), 2);
    }

    #[test]
    fn pur_export_keeps_nested_groups_and_names() {
        let (mut core, _, _) = setup();
        successful(create(&mut core, "Nested", ""));
        let mut a = item("note-a", Kind::Note, 0., 0.);
        let mut b = item("note-b", Kind::Note, 300., 0.);
        let mut c = item("note-c", Kind::Note, 600., 0.);
        let mut d = item("note-d", Kind::Note, 900., 0.);
        a.group = Some("g-sub".into());
        b.group = Some("g-sub".into());
        c.group = Some("g-root".into());
        d.group = Some("g-clear".into());
        a.text = "a".into();
        b.text = "b".into();
        c.text = "c".into();
        d.text = "d".into();
        let cases = [
            ("g-root", "Overview", None, "#203040", Some([32, 48, 64, 255]), Some("#203040")),
            ("g-sub", "Header", Some("g-root"), "#ff801080", Some([255, 128, 16, 128]), Some("#ff801080")),
            ("g-clear", "Cleared", None, "#ff000000", None, None),
        ];
        successful(core.commit_board(Command::Put { items: vec![a, b, c, d] }));
        successful(core.commit_board(Command::PutGroups {
            groups: BTreeMap::from([("g-clear".into(), ref_editor::Group {
                fill: Some("#ff0000".into()), ..Default::default()
            })]),
        }));
        let groups = cases.iter().map(|&(id, name, parent, fill, _, _)| (id.into(), ref_editor::Group {
            name: name.into(), parent: parent.map(str::to_owned), fill: Some(fill.into()),
            ..Default::default()
        })).collect();
        successful(core.commit_board(Command::PutGroups { groups }));
        assert_eq!(core.board().unwrap().groups()["g-clear"].fill, None);

        let bytes = export_pur(&mut core)
            .into_iter()
            .find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes), _ => None })
            .expect("expected .pur SaveFile");
        let parsed = ref_pur::read_bytes(&bytes).unwrap();
        assert_eq!(parsed.groups.len(), cases.len());
        let root = parsed.groups.iter().find(|g| g.name == "Overview").unwrap();
        let sub = parsed.groups.iter().find(|g| g.name == "Header").unwrap();
        assert_eq!(parsed.scene[&root.source_id.unwrap()].parent_id, -1);
        assert_eq!(parsed.scene[&sub.source_id.unwrap()].parent_id, root.source_id.unwrap());
        let imported = ref_import::pur(&bytes).unwrap();
        for (_, name, _, _, rgba, fill) in cases {
            let exported = parsed.groups.iter().find(|g| g.name == name).unwrap();
            assert_eq!(exported.background, rgba, "{name}");
            let group = imported.groups.values().find(|g| g.name == name).unwrap();
            assert_eq!(group.fill.as_deref(), fill, "{name}");
        }
    }

    #[test]
    fn opening_a_legacy_snapshot_does_not_write_the_document() {
        let (mut core, store, _) = setup();
        let snapshot = Editor::new("legacy", "Legacy board").unwrap().snapshot().unwrap();
        let path = "boards/legacy/doc.loro";
        store.write(path, &snapshot).unwrap();
        let writes = store.doc_writes.get();
        successful(open(&mut core, "legacy"));
        let reloaded = core.board().unwrap().snapshot().unwrap();
        assert_eq!(Editor::from_snapshot(&reloaded).unwrap().view().unwrap().version, 2);
        assert_eq!(Editor::from_snapshot(&reloaded).unwrap().oplog_vv(), Editor::from_snapshot(&snapshot).unwrap().oplog_vv());
        assert_eq!(store.doc_writes.get(), writes);
        assert_eq!(store.read(path).unwrap(), snapshot);
    }

    #[test]
    fn cleanup_keeps_doc_versions_source_poster_and_undo_and_frees_orphans() {
        let (mut core, store, now) = setup();
        successful(create(&mut core, "Cleanup", ""));
        let board_id = core.board_id().unwrap().to_owned();

        let make_png = |r: u8, g: u8, b: u8| -> Vec<u8> {
            let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([r, g, b, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };

        // 1. Add blob_doc (stays on board), blob_ver (deleted later, kept by manual version),
        //    blob_undo (deleted later, kept by live undo history).
        let png_doc = make_png(255, 0, 0);
        let png_ver = make_png(0, 255, 0);
        let png_undo = make_png(0, 0, 255);
        let png_poster = make_png(255, 255, 0);

        successful(file(&mut core, "add-media", "doc.png", png_doc.clone()));
        let doc_item_id = core.selection()[0].clone();
        let hash_doc = core.board().unwrap().get(&doc_item_id).unwrap().asset.clone().unwrap();

        // Attach a poster blob to hash_doc in assets.json to verify transitive poster retention.
        let hash_poster = blake3::hash(&png_poster).to_hex().to_string();
        write_blob(&core, Some(&board_id), &hash_poster, &png_poster).unwrap();
        core.library.assets.get_mut(&hash_doc).unwrap().poster = Some(hash_poster.clone());
        write_json(&core, &format!("boards/{board_id}/assets.json"), &core.library.assets).unwrap();

        successful(file(&mut core, "add-media", "ver.png", png_ver.clone()));
        let ver_item_id = core.selection()[0].clone();
        let hash_ver = core.board().unwrap().get(&ver_item_id).unwrap().asset.clone().unwrap();

        // Attach an import source blob.
        let src_bytes = b"original pur source bytes".to_vec();
        let hash_src = blake3::hash(&src_bytes).to_hex().to_string();
        write_blob(&core, Some(&board_id), &hash_src, &src_bytes).unwrap();
        successful(core.commit_board(Command::AttachSource {
            source: ref_editor::Source { asset: hash_src.clone(), name: "orig.pur".into(), warnings: vec![] },
        }));

        // Save a manual version referencing hash_doc and hash_ver.
        now.set(now.get() + 5_000);
        successful(versions::save_manual(&mut core, "Keep ver.png"));

        // Add blob_undo AFTER the manual version, then delete both ver_item and undo_item.
        successful(file(&mut core, "add-media", "undo.png", png_undo.clone()));
        let undo_item_id = core.selection()[0].clone();
        let hash_undo = core.board().unwrap().get(&undo_item_id).unwrap().asset.clone().unwrap();
        successful(core.commit_board(Command::Delete { ids: vec![ver_item_id, undo_item_id] }));

        // Inject an unreferenced orphan blob (never referenced by doc, versions, source, or undo).
        let orphan_bytes = vec![42u8; 4096];
        let hash_orphan = blake3::hash(&orphan_bytes).to_hex().to_string();
        write_blob(&core, Some(&board_id), &hash_orphan, &orphan_bytes).unwrap();

        let blob_exists = |h: &str| store.read(&format!("boards/{board_id}/blobs/{h}")).is_some();

        // Manual "Clean up unused media" while board is open: removes orphan only, keeps doc/ver/src/poster/undo.
        let fx = clean_unused_media(&mut core);
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("1 unused media file") && m.contains("4 KiB"))), "{fx:?}");
        assert!(blob_exists(&hash_doc), "current doc blob must survive");
        assert!(blob_exists(&hash_poster), "referenced asset poster must survive");
        assert!(blob_exists(&hash_ver), "version-referenced blob must survive");
        assert!(blob_exists(&hash_src), "attach-source is still in the open undo window");
        assert!(blob_exists(&hash_undo), "undo-history blob must survive while open");
        assert!(!blob_exists(&hash_orphan), "unreferenced orphan must be removed");

        // Reopen in a fresh session (undo history cleared). Saving never deletes media: a copied item
        // may still point at this board's blobs. Manual cleanup then frees the formerly-undo blob.
        let mut core2 = Core::new(Box::new(store.clone()), 42);
        successful(open(&mut core2, &board_id));
        let size_before = list(&core2).into_iter().find(|b| b.id == board_id).unwrap().bytes;
        successful(save(&mut core2));
        assert!(blob_exists(&hash_undo), "saving must not delete media");
        successful(clean_unused_media(&mut core2));
        assert!(!blob_exists(&hash_undo), "formerly-undo blob is cleaned by the manual action");
        assert!(!blob_exists(&hash_src), "legacy import source is unreferenced once reopened");
        assert!(blob_exists(&hash_doc));
        assert!(blob_exists(&hash_poster));
        assert!(blob_exists(&hash_ver));
        let size_after = list(&core2).into_iter().find(|b| b.id == board_id).unwrap().bytes;
        assert!(size_after < size_before);

        let orphan2 = vec![7u8; 2048];
        let hash_orphan2 = blake3::hash(&orphan2).to_hex().to_string();
        write_blob(&core2, Some(&board_id), &hash_orphan2, &orphan2).unwrap();

        // Corrupt version file aborts cleanup safely without deleting any blob.
        store.write(&format!("boards/{board_id}/versions/9999999999999-0.json"), b"{bad json").unwrap();
        assert!(cleanup_board_blobs(&mut core2, &board_id).is_err());
        assert!(blob_exists(&hash_orphan2), "corrupt version must abort cleanup");

        // Removing the corrupt version lets manual cleanup reclaim orphan2 with exact byte count.
        store.remove(&format!("boards/{board_id}/versions/9999999999999-0.json")).unwrap();
        let report = cleanup_board_blobs(&mut core2, &board_id).unwrap();
        assert_eq!(report, CleanupReport { removed: 1, bytes_freed: 2048 });
        assert!(!blob_exists(&hash_orphan2));
    }

    #[test]
    fn fresh_foreign_lock_makes_board_read_only_and_stale_lock_does_not() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_000));

        // Machine A creates and opens a board: lock file is written and board is writable.
        let mut core_a = Core::new(Box::new(store.clone()), 1);
        core_a.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid: 101 }));
        successful(create(&mut core_a, "Shared Board", ""));
        let board_id = core_a.board_id().unwrap().to_owned();
        assert!(!crate::sync::read_only(&core_a));
        let lock_bytes = store.read(&format!("boards/{board_id}/.lock")).expect("lock written");
        let lock: BoardLock = serde_json::from_slice(&lock_bytes).unwrap();
        assert_eq!(lock, BoardLock { machine: "Studio-Mac".into(), pid: 101, timestamp_ms: 1_000_000, ..BoardLock::default() });

        // Tick after 1 minute refreshes the lock timestamp.
        clock.set(1_000_000 + LOCK_REFRESH_MS);
        let _ = tick(&mut core_a);
        let refreshed: BoardLock = serde_json::from_slice(&store.read(&format!("boards/{board_id}/.lock")).unwrap()).unwrap();
        assert_eq!(refreshed.timestamp_ms, 1_000_000 + LOCK_REFRESH_MS);

        // Machine B opens the same board while the lock is fresh (< 3 min): opens read-only with notice + Open anyway.
        clock.set(1_000_000 + LOCK_REFRESH_MS + 60_000);
        let mut core_b = Core::new(Box::new(store.clone()), 2);
        core_b.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Render-PC".into(), pid: 202 }));
        successful(open(&mut core_b, &board_id));
        assert!(crate::sync::read_only(&core_b));
        assert_eq!(core_b.library.locked_by.as_deref(), Some("Studio-Mac"));
        let toasts = core_b.panel(crate::ui::Panel::Toasts).expect("lock alert shown");
        assert!(matches!(
            &toasts.find("toasts:board-lock").unwrap().widget,
            crate::ui::Widget::Toast { title, .. } if title == "Open on Studio-Mac. Changes here aren't saved."
        ));
        assert!(toasts.find("toasts:board-lock:open-anyway").is_some());
        // Foreign lock must remain intact while read-only.
        let still_a: BoardLock = serde_json::from_slice(&store.read(&format!("boards/{board_id}/.lock")).unwrap()).unwrap();
        assert_eq!(still_a.machine, "Studio-Mac");

        // Clicking "Open anyway" overrides the lock and makes the board writable.
        let state = core_b.ui_state(false, false);
        core_b.dispatch(
            Event::Ui(crate::ui::Panel::Toasts, "toasts:board-lock:open-anyway".into(), crate::ui::Value::Click),
            &state,
        );
        assert!(!crate::sync::read_only(&core_b));
        assert!(core_b.library.locked_by.is_none());
        let now_b: BoardLock = serde_json::from_slice(&store.read(&format!("boards/{board_id}/.lock")).unwrap()).unwrap();
        assert_eq!(now_b.machine, "Render-PC");

        // Machine C opens the board once the lock is stale (>= 3 min): opens writable and takes over the lock.
        clock.set(now_b.timestamp_ms + LOCK_STALE_MS);
        let mut core_c = Core::new(Box::new(store.clone()), 3);
        core_c.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Laptop".into(), pid: 303 }));
        successful(open(&mut core_c, &board_id));
        assert!(!crate::sync::read_only(&core_c));
        assert!(core_c.library.locked_by.is_none());
        let now_c: BoardLock = serde_json::from_slice(&store.read(&format!("boards/{board_id}/.lock")).unwrap()).unwrap();
        assert_eq!(now_c.machine, "Laptop");

        // Closing releases our lock.
        let _ = close_board(&mut core_c);
        assert!(store.read(&format!("boards/{board_id}/.lock")).is_none());
    }

    #[test]
    fn a_writer_never_saves_after_a_foreign_takeover() {
        for (elapsed, save_changes) in [
            (1_000, tick as fn(&mut Core) -> Vec<Effect>),
            (LOCK_REFRESH_MS, tick),
            (1_000, save),
            (1_000, |core| {
                core.layers_collapsed.insert("page-1".into());
                save_layers_collapsed(core);
                vec![Effect::View]
            }),
            (1_000, |core| versions::restore(core, "any-version")),
        ] {
            let store = Memory::default();
            let clock = Rc::new(Cell::new(1_000_000));
            let device = |machine: &str, pid| HostDevice { now: clock.clone(), machine: machine.into(), pid };
            let mut writer = Core::new(Box::new(store.clone()), 1);
            writer.set_device(Box::new(device("Studio-Mac", 101)));
            successful(create(&mut writer, "Saved title", ""));
            let id = writer.board_id().unwrap().to_owned();
            writer.board.as_mut().unwrap().commit(Command::Rename { title: "Unsaved title".into() }).unwrap();

            let mut remote = Core::new(Box::new(store.clone()), 2);
            remote.set_device(Box::new(device("Render-PC", 202)));
            successful(open(&mut remote, &id));
            successful(open_anyway(&mut remote));
            let files_after_takeover = store.files.borrow().clone();

            clock.set(clock.get() + elapsed);
            let effects = save_changes(&mut writer);
            assert!(effects.iter().any(|effect| matches!(effect, Effect::View)));
            assert!(crate::sync::read_only(&writer));
            assert_eq!(writer.library.locked_by.as_deref(), Some("Render-PC"));
            assert_eq!(*store.files.borrow(), files_after_takeover);
            assert!(writer.panel(crate::ui::Panel::Toasts).unwrap().find("toasts:board-lock").is_some());
            let _ = close_board(&mut writer);
            assert_eq!(*store.files.borrow(), files_after_takeover);
        }
    }

    #[test]
    fn opening_board_preserves_unreadable_comments_snapshot_and_blocks_overwrite() {
        let store = Memory::default();
        let mut core = Core::new(Box::new(store.clone()), 1);
        successful(create(&mut core, "Legacy Board", ""));
        let board_id = core.board_id.clone().unwrap();

        // Add legacy board comment directly to doc.loro and write a corrupt comments.loro on disk.
        core.board
            .as_mut()
            .unwrap()
            .commit(Command::Comment { comment: "Legacy board feedback".into() })
            .unwrap();
        save_result(&mut core).unwrap();
        let _ = close_board(&mut core);
        let corrupt = b"not-a-valid-loro-comments-snapshot".to_vec();
        let comments_path = format!("boards/{board_id}/comments.loro");
        store.write(&comments_path, &corrupt).unwrap();

        // Reopening must surface an error, leave `comments_load_failed` set, and preserve `corrupt`.
        let mut reopened = Core::new(Box::new(store.clone()), 2);
        let fx = open(&mut reopened, &board_id);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))), "expected load error, got {fx:?}");
        assert!(reopened.comments_load_failed);
        assert!(reopened.comments.is_none());
        assert_eq!(store.read(&comments_path).as_deref(), Some(corrupt.as_slice()));

        // Attempting to post a comment, save, or close must NOT overwrite the preserved file.
        let post_fx = reopened.dispatch(
            Event::Ui(crate::ui::Panel::Comments, "comments:text:@board".into(), crate::ui::Value::Text("New".into())),
            &Default::default(),
        );
        assert!(post_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{post_fx:?}");
        save_result(&mut reopened).unwrap();
        let _ = close_board(&mut reopened);
        assert_eq!(store.read(&comments_path).as_deref(), Some(corrupt.as_slice()));
    }

    #[test]
    fn opening_board_with_unreadable_comments_file_blocks_overwrite() {
        #[derive(Clone)]
        struct UnreadableComments {
            inner: Memory,
            hide: Rc<Cell<bool>>,
        }
        impl Store for UnreadableComments {
            fn read(&self, name: &str) -> Option<Vec<u8>> {
                if self.hide.get() && name.ends_with("/comments.loro") {
                    return None;
                }
                self.inner.read(name)
            }
            fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> { self.inner.write(name, bytes) }
            fn remove(&self, name: &str) -> std::io::Result<()> { self.inner.remove(name) }
            fn list(&self, prefix: &str) -> Vec<String> { self.inner.list(prefix) }
            fn exists(&self, name: &str) -> bool { self.inner.exists(name) }
        }
        let inner = Memory::default();
        let hide = Rc::new(Cell::new(false));
        let store = UnreadableComments { inner: inner.clone(), hide: hide.clone() };
        let mut core = Core::new(Box::new(store.clone()), 1);
        successful(create(&mut core, "Board", ""));
        let board_id = core.board_id.clone().unwrap();
        let _ = close_board(&mut core);
        let comments_path = format!("boards/{board_id}/comments.loro");
        let original = b"existing-comments-snapshot".to_vec();
        inner.write(&comments_path, &original).unwrap();

        hide.set(true);
        let mut reopened = Core::new(Box::new(store), 2);
        let fx = open(&mut reopened, &board_id);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))), "expected read error, got {fx:?}");
        assert!(reopened.comments_load_failed);
        assert!(reopened.comments.is_none());
        hide.set(false);
        save_result(&mut reopened).unwrap();
        let _ = close_board(&mut reopened);
        assert_eq!(inner.read(&comments_path).as_deref(), Some(original.as_slice()));
    }

    #[test]
    fn direct_comments_save_verifies_write_claim_across_two_window_takeover() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_000));
        let device = |machine: &str, pid| HostDevice { now: clock.clone(), machine: machine.into(), pid };

        let mut win_a = Core::new(Box::new(store.clone()), 1);
        win_a.set_device(Box::new(device("Mac-A", 101)));
        successful(create(&mut win_a, "Shared Board", ""));
        let board_id = win_a.board_id.clone().unwrap();

        // Window B forces takeover and writes its own board comment.
        let mut win_b = Core::new(Box::new(store.clone()), 2);
        win_b.set_device(Box::new(device("Mac-B", 202)));
        successful(open(&mut win_b, &board_id));
        successful(open_anyway(&mut win_b));
        win_b.dispatch(
            Event::Ui(crate::ui::Panel::Comments, "comments:text:@board".into(), crate::ui::Value::Text("From B".into())),
            &Default::default(),
        );
        let comments_path = format!("boards/{board_id}/comments.loro");
        let b_bytes = store.read(&comments_path).expect("B wrote comments.loro");

        // Before Window A's heartbeat expires, A still has `locked_by == None` in memory.
        // Posting a comment in A must verify the claim, demote A to read-only, preserve `comments_dirty`,
        // and leave B's `comments.loro` untouched on disk.
        assert!(win_a.library.locked_by.is_none());
        clock.set(clock.get() + 500);
        win_a.dispatch(
            Event::Ui(crate::ui::Panel::Comments, "comments:text:@board".into(), crate::ui::Value::Text("From A".into())),
            &Default::default(),
        );
        assert!(crate::sync::read_only(&win_a));
        assert_eq!(win_a.library.locked_by.as_deref(), Some("Mac-B"));
        assert!(win_a.comments_dirty, "dirty state must be preserved when save is refused");
        assert_eq!(store.read(&comments_path).as_deref(), Some(b_bytes.as_slice()));

        // Closing Window A must also preserve B's `comments.loro`.
        let _ = close_board(&mut win_a);
        assert_eq!(store.read(&comments_path).as_deref(), Some(b_bytes.as_slice()));
    }

    #[test]
    fn leaving_a_waiting_board_releases_its_writer_lock() {
        let exits: [fn(&mut Core); 4] = [
            |core| { crate::panels::share::handle(core, "share:keep-waiting", crate::ui::Value::Click); },
            |core| { crate::panels::share::handle(core, "share:cancel-request", crate::ui::Value::Click); },
            |core| { crate::panels::toasts::handle(core, "toasts:access-wait:cancel", crate::ui::Value::Click); },
            |core| { crate::auth::sign_out(core); },
        ];
        for (n, leave) in exits.into_iter().enumerate() {
            let store = Memory::default();
            let clock = Rc::new(Cell::new(1_000_000));
            let mut core = Core::new(Box::new(store.clone()), 1);
            core.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid: 101 }));
            successful(create(&mut core, "Shared", ""));
            let id = core.board_id().unwrap().to_owned();
            crate::fixtures::share_guest_waiting(&mut core);
            core.dialog = (n < 2).then_some(crate::ui::Panel::Share);
            assert!(core.waiting_for_access(), "exit {n}");
            leave(&mut core);
            assert_eq!(core.board_id(), None, "exit {n}");
            assert!(store.read(&format!("boards/{id}/.lock")).is_none(), "exit {n}: lock leaked");
            assert!(core.library.lock_refreshed_at.is_none(), "exit {n}");
            // Re-opening (auto_open after approval) gets a writable board, never a self-lock.
            core.access.pending.clear();
            successful(open(&mut core, &id));
            assert_eq!(core.library.locked_by, None, "exit {n}");
            assert!(store.read(&format!("boards/{id}/.lock")).is_some(), "exit {n}");
        }
    }

    #[test]
    fn mutating_a_board_deleted_elsewhere_never_recreates_its_folder() {
        let store = Memory::default();
        let mut home = Core::new(Box::new(store.clone()), 1);
        successful(create(&mut home, "Gone", ""));
        let id = home.board_id().unwrap().to_owned();
        let _ = close_board(&mut home);
        let _ = store.remove(&format!("boards/{id}"));
        for effects in [rename(&mut home, &id, "New"), clean_unused_media_for(&mut home, &id), delete(&mut home, &id)] {
            assert!(effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
            assert!(store.list(&format!("boards/{id}")).is_empty());
            assert!(!store.list("boards").contains(&id));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn move_library_copies_verifies_and_keeps_source_on_verification_failure() {
        let base = std::env::temp_dir().join(format!("miref-move-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst_fail = base.join("dst-fail");
        let dst_ok = base.join("dst-ok");
        std::fs::create_dir_all(src.join("boards/b1/blobs")).unwrap();
        std::fs::create_dir_all(&dst_fail).unwrap();
        std::fs::create_dir_all(&dst_ok).unwrap();

        let blob_bytes = b"\x89PNG\r\n\x1a\nprecious-reference-image-payload";
        let blob_hash = blake3::hash(blob_bytes).to_hex().to_string();
        std::fs::write(src.join("boards/b1/doc.loro"), b"board-snapshot-bytes").unwrap();
        std::fs::write(src.join("boards/b1/board.json"), br#"{"id":"b1","title":"Test"}"#).unwrap();
        std::fs::write(src.join(format!("boards/b1/blobs/{blob_hash}")), blob_bytes).unwrap();
        std::fs::write(src.join("studio-sync.json"), br#"{"recent":[]}"#).unwrap();
        std::fs::write(src.join("settings.json"), br#"{"theme":"dark"}"#).unwrap();

        // Verification failure: corrupt the copied blob right before verification -> switch not called, source untouched.
        let mut switched = false;
        let corrupt_path = dst_fail.join(format!("boards/b1/blobs/{blob_hash}"));
        let err = move_library_dir_with_hook(
            &src,
            &dst_fail,
            || {
                let mut bad = blob_bytes.to_vec();
                bad[0] ^= 0xff;
                std::fs::write(&corrupt_path, &bad)?;
                Ok(())
            },
            || {
                switched = true;
                Ok(())
            },
        );
        assert!(err.is_err());
        assert!(!switched);
        assert_eq!(std::fs::read(src.join("boards/b1/doc.loro")).unwrap(), b"board-snapshot-bytes");
        assert_eq!(std::fs::read(src.join(format!("boards/b1/blobs/{blob_hash}"))).unwrap(), blob_bytes);
        assert_eq!(std::fs::read(src.join("studio-sync.json")).unwrap(), br#"{"recent":[]}"#);

        // Happy path: copies, verifies sizes + hashes, switches, deletes old library copy, preserves device settings.json.
        move_library_dir(&src, &dst_ok, || {
            switched = true;
            Ok(())
        }).unwrap();
        assert!(switched);
        assert_eq!(std::fs::read(dst_ok.join("boards/b1/doc.loro")).unwrap(), b"board-snapshot-bytes");
        assert_eq!(std::fs::read(dst_ok.join(format!("boards/b1/blobs/{blob_hash}"))).unwrap(), blob_bytes);
        assert_eq!(std::fs::read(dst_ok.join("studio-sync.json")).unwrap(), br#"{"recent":[]}"#);
        assert!(!src.join("boards").exists());
        assert!(!src.join("studio-sync.json").exists());
        assert!(src.join("settings.json").is_file(), "device-local settings must remain");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    #[ignore]
    fn pur_fixtures_roundtrip_preserves_nested_groups_and_counts() {
        if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/9682_ArtDirection_v1.pur")).exists() { eprintln!("skipped: private fixture fixtures/9682_ArtDirection_v1.pur is not in this checkout"); return; }
        fn group_chains(board: &PurBoard) -> Vec<Vec<String>> {
            let by_id: BTreeMap<i64, &ref_pur::PurGroup> = board
                .groups
                .iter()
                .filter_map(|g| Some((g.source_id?, g)))
                .collect();
            let mut chains: Vec<Vec<String>> = by_id
                .keys()
                .map(|&id| {
                    let mut chain = Vec::new();
                    let mut cur = Some(id);
                    let mut seen = std::collections::HashSet::new();
                    while let Some(cid) = cur {
                        if !seen.insert(cid) { break; }
                        let Some(g) = by_id.get(&cid) else { break };
                        chain.push(g.name.clone());
                        let parent = board.scene.get(&cid).map(|s| s.parent_id).or(g.parent_id);
                        cur = parent.filter(|p| by_id.contains_key(p));
                    }
                    chain
                })
                .collect();
            chains.sort();
            chains
        }

        for fixture in ["9682_ArtDirection_v1.pur", "Captain_Fortune_Treasure_Chase_9682.pur"] {
            let path = format!("{}/../../fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"));
            let raw = std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
            let source = ref_pur::read_bytes(&raw).unwrap();

            let (mut core, _, _) = setup();
            successful(file(&mut core, "import", fixture, raw));
            let exported = export_pur(&mut core)
                .into_iter()
                .find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes), _ => None })
                .expect("expected .pur SaveFile");
            let back = ref_pur::read_bytes(&exported).unwrap();

            println!(
                "{fixture}: groups {} -> {}, images {} -> {}, notes {} -> {}",
                source.groups.len(),
                back.groups.len(),
                source.images.len(),
                back.images.len(),
                source.texts.len(),
                back.texts.len(),
            );
            assert_eq!(back.groups.len(), source.groups.len(), "{fixture} group count");
            assert_eq!(group_chains(&back), group_chains(&source), "{fixture} group name/parent chains");
            assert_eq!(back.images.len(), source.images.len(), "{fixture} image count");
            assert_eq!(back.texts.len(), source.texts.len(), "{fixture} note count");
        }
    }

    #[test]
    fn open_mir_file_event_opens_board_and_reuses_existing_board_on_reopen() {
        let (mut src, _, _) = setup();
        create(&mut src, "Reference Pack", "");
        let mut note = item("n1", Kind::Note, 10.0, 20.0);
        note.text = "Warm key light".into();
        src.commit_board(Command::Put { items: vec![note] });
        let mir_bytes = crate::export::save_board_file(&src)
            .into_iter()
            .find_map(|e| match e {
                Effect::SaveFile { bytes, .. } => Some(bytes),
                _ => None,
            })
            .expect("expected .mir SaveFile");

        let (mut dst, _, _) = setup();
        let fx1 = dispatch_open(
            &mut dst,
            Event::File { purpose: "import".into(), name: "Reference Pack.mir".into(), bytes: mir_bytes.clone() },
        );
        assert!(!fx1.iter().any(|e| matches!(e, Effect::Error(_))), "{fx1:?}");
        assert!(fx1.contains(&Effect::BoardChanged));
        let opened_id = dst.board_id.clone().expect("board opened");
        assert_eq!(list(&dst).len(), 1);
        assert_eq!(dst.board().unwrap().title(), "Reference Pack");

        // Switch to another board, then open the same .mir file again: must open existing board, not duplicate.
        create(&mut dst, "Other", "");
        assert_ne!(dst.board_id.as_deref(), Some(opened_id.as_str()));
        assert_eq!(list(&dst).len(), 2);
        let fx2 = dispatch_open(
            &mut dst,
            Event::File { purpose: "import".into(), name: "Reference Pack.mir".into(), bytes: mir_bytes },
        );
        assert!(!fx2.iter().any(|e| matches!(e, Effect::Error(_))), "{fx2:?}");
        assert!(fx2.contains(&Effect::BoardChanged));
        assert_eq!(dst.board_id.as_deref(), Some(opened_id.as_str()));
        assert_eq!(list(&dst).len(), 2, "re-opening same .mir must not duplicate the board");
    }

    #[test]
    fn same_pur_reopens_its_board_until_deleted_or_new_copy_requested() {
        let (mut core, _, _) = setup();
        successful(create(&mut core, "Source", ""));
        populate(&mut core, 1);
        let pur = export_pur(&mut core).into_iter().find_map(|e| match e {
            Effect::SaveFile { bytes, .. } => Some(bytes),
            _ => None,
        }).unwrap();
        let import = |core: &mut Core| successful(file(core, "import", "9682.pur", pur.clone()));
        let toast = |core: &Core| core.sync.toasts.items.iter().find(|t| {
            matches!(t.action, Some(crate::panels::toasts::ToastAction::ImportCopy { .. }))
        }).map(|t| (t.id, t.title.clone()));

        import(&mut core);
        let first = core.board_id().unwrap().to_owned();
        assert_eq!(list(&core).len(), 2);
        assert!(toast(&core).is_none());

        // Same content again: opens the earlier board, no new board, toast offers a copy.
        create(&mut core, "Other", "");
        let count = list(&core).len();
        import(&mut core);
        assert_eq!(core.board_id(), Some(first.as_str()));
        assert_eq!(list(&core).len(), count);
        let (toast_id, title) = toast(&core).expect("toast with action");
        assert_eq!(title, "Opened the board imported from 9682.pur");

        // "Import a new copy" makes a second board.
        crate::panels::toasts::handle(&mut core, &format!("toasts:item:{toast_id}:action"), crate::ui::Value::Click);
        assert_ne!(core.board_id(), Some(first.as_str()));
        assert_eq!(list(&core).len(), count + 1);

        // Deleting every imported board makes the next import a fresh one.
        let latest = core.board_id().unwrap().to_owned();
        delete(&mut core, &first);
        delete(&mut core, &latest);
        let count = list(&core).len();
        import(&mut core);
        assert_eq!(list(&core).len(), count + 1);
        assert!(toast(&core).is_none() || core.board_id() != Some(first.as_str()));
    }

    #[test]
    fn a_lock_of_a_dead_process_of_this_device_is_stale_at_once() {
        use crate::ProcessState::{Gone, Running, Unknown};
        let lock = |node: &str, pid: u32, start: u64| BoardLock {
            machine: "Studio-Mac".into(),
            pid,
            timestamp_ms: 1_000_000,
            node: node.into(),
            process_start: start,
            ..BoardLock::default()
        };
        let now = 1_000_000 + 10_000;
        // (lock, probe answer, blocks process 101 of node "me"?)
        let cases = [
            (lock("me", 202, 5), Gone, false),                       // crashed / killed holder
            (lock("me", 202, 5), Running { started: 9 }, false),     // pid reused by another process
            (lock("me", 101, 5), Running { started: 9 }, false),     // our own pid, reused after a crash
            (lock("me", 202, 5), Running { started: 5 }, true),      // holder still running
            (lock("me", 202, 0), Running { started: 9 }, true),      // old lock: no start stamp
            (lock("me", 202, 5), Running { started: 0 }, true),      // start unreadable (other user)
            (lock("me", 202, 5), Unknown, true),                     // shell cannot probe
            (lock("other", 202, 5), Gone, true),                     // other device: age rule only
            (lock("", 202, 5), Gone, true),                          // lock without a node id
        ];
        for (i, (lock, state, blocks)) in cases.into_iter().enumerate() {
            assert_eq!(lock.blocks("Studio-Mac", 101, "me", now, |_| state), blocks, "case {i}");
        }
        // A stale lock never blocks, whatever the probe says.
        assert!(!lock("other", 202, 5).blocks("Studio-Mac", 101, "me", 1_000_000 + LOCK_STALE_MS, |_| Unknown));
    }

    #[test]
    fn claiming_a_board_removes_the_legacy_local_lock_sidecar() {
        let (mut core, store, _) = setup();
        successful(create(&mut core, "Legacy lock", ""));
        let id = core.board_id().unwrap().to_owned();
        release_writer(&mut core, &id);
        core.board_id = None;
        store.write(&format!("boards/{id}/{LEGACY_LOCAL_LOCK_FILE}"), b"stale").unwrap();

        assert!(try_claim_board(&core, &id, core.device.now_ms(), false).is_ok());
        assert!(!store.exists(&format!("boards/{id}/{LEGACY_LOCAL_LOCK_FILE}")));
    }

    #[test]
    fn reopening_after_a_crash_on_the_same_machine_is_writable_and_takes_the_lock() {
        struct Local {
            pid: u32,
            alive: Rc<Cell<bool>>,
        }
        impl Device for Local {
            fn now_ms(&self) -> u64 { 1_000_000 }
            fn node_id(&self) -> String { "node-a".into() }
            fn sign(&self, _: &[u8]) -> String { String::new() }
            fn machine_name(&self) -> String { "Studio-Mac".into() }
            fn process_id(&self) -> u32 { self.pid }
            fn process_state(&self, pid: u32) -> crate::ProcessState {
                if pid == self.pid || self.alive.get() {
                    crate::ProcessState::Running { started: u64::from(pid) * 10 }
                } else {
                    crate::ProcessState::Gone
                }
            }
        }
        let store = Memory::default();
        let alive = Rc::new(Cell::new(true));
        let mut first = Core::new(Box::new(store.clone()), 1);
        first.set_device(Box::new(Local { pid: 101, alive: alive.clone() }));
        successful(create(&mut first, "Mine", ""));
        let board_id = first.board_id().unwrap().to_owned();
        let lock: BoardLock = serde_json::from_slice(&store.read(&lock_path(&board_id)).unwrap()).unwrap();
        assert_eq!((lock.node.as_str(), lock.process_start), ("node-a", 1010));

        // While process 101 runs, a second process of this Mac opens the board read-only.
        let mut second = Core::new(Box::new(store.clone()), 2);
        second.set_device(Box::new(Local { pid: 202, alive: alive.clone() }));
        successful(open(&mut second, &board_id));
        assert!(crate::sync::read_only(&second));

        // Process 101 is killed without releasing its lock: a relaunch seconds later owns the board.
        std::mem::forget(first);
        alive.set(false);
        let mut relaunch = Core::new(Box::new(store.clone()), 3);
        relaunch.set_device(Box::new(Local { pid: 303, alive }));
        successful(open(&mut relaunch, &board_id));
        assert!(!crate::sync::read_only(&relaunch));
        assert!(relaunch.library.locked_by.is_none());
        let lock: BoardLock = serde_json::from_slice(&store.read(&lock_path(&board_id)).unwrap()).unwrap();
        assert_eq!(lock.pid, 303);
    }

    /// A host device with a fixed machine name and pid, so "same process" is deterministic.
    struct HostDevice {
        now: Rc<Cell<u64>>,
        machine: String,
        pid: u32,
    }

    impl Device for HostDevice {
        fn now_ms(&self) -> u64 { self.now.get() }
        fn node_id(&self) -> String { String::new() }
        fn sign(&self, _: &[u8]) -> String { String::new() }
        fn machine_name(&self) -> String { self.machine.clone() }
        fn process_id(&self) -> u32 { self.pid }
    }

    #[test]
    fn a_staging_or_closed_tab_never_deletes_a_live_siblings_lock() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_000));
        let host = |pid: u32| HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid };
        let lock_at = |id: &str| -> Option<BoardLock> {
            store.read(&format!("boards/{id}/.lock")).and_then(|bytes| serde_json::from_slice(&bytes).ok())
        };

        // Tab A is the live writer: its session owns the board's lock.
        let mut live = Core::new(Box::new(store.clone()), 1);
        live.set_device(Box::new(host(101)));
        set_session_id(&mut live, 7);
        successful(create(&mut live, "Shared", ""));
        let board_id = live.board_id().unwrap().to_owned();
        assert_eq!(lock_at(&board_id).unwrap().session_id, 7);

        // A staging core (no session yet) opens the same board: it must not take the live lock.
        let mut staging = Core::new(Box::new(store.clone()), 2);
        staging.set_device(Box::new(host(101)));
        successful(open(&mut staging, &board_id));
        assert_eq!(lock_at(&board_id).unwrap().session_id, 7, "a staging core never takes a live tab's lock");

        // Closing the staging core (still session 0) keeps the live tab's lock.
        let _ = close_board(&mut staging);
        assert_eq!(lock_at(&board_id).unwrap().session_id, 7);
        // Even once it has a session of its own, closing it must not delete session 7's lock.
        set_session_id(&mut staging, 8);
        let _ = close_board(&mut staging);
        assert_eq!(lock_at(&board_id).unwrap().session_id, 7);

        // The owner's own close releases it.
        let _ = close_board(&mut live);
        assert!(lock_at(&board_id).is_none(), "the owning session releases its lock");

        // Foreign-process detection is unchanged: another pid holding the board opens read-only.
        clock.set(1_000_000 + 60_000);
        store
            .write(
                &format!("boards/{board_id}/.lock"),
                &serde_json::to_vec(&BoardLock {
                    machine: "Studio-Mac".into(),
                    pid: 202,
                    timestamp_ms: clock.get(),
                    ..BoardLock::default()
                })
                .unwrap(),
            )
            .unwrap();
        let mut foreign = Core::new(Box::new(store.clone()), 3);
        foreign.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid: 101 }));
        set_session_id(&mut foreign, 9);
        successful(open(&mut foreign, &board_id));
        assert!(crate::sync::read_only(&foreign), "another process holding a fresh lock still blocks writes");
        assert_eq!(foreign.library.locked_by.as_deref(), Some("Studio-Mac"));
    }

    #[test]
    fn restart_save_skips_only_boards_confirmed_not_ours_and_fails_when_the_claim_is_unverified() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_000));
        let mut core = Core::new(Box::new(store.clone()), 1);
        core.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid: 101 }));
        set_session_id(&mut core, 7);
        successful(create(&mut core, "Restart", ""));
        let id = core.board_id().unwrap().to_owned();
        let edit = |core: &mut Core, title: &str| {
            core.board.as_mut().unwrap().commit(Command::Rename { title: title.into() }).unwrap();
            core.library.dirty = true;
        };

        // Writable and verified: saved in place through the regular save.
        edit(&mut core, "Saved");
        assert_eq!(save_for_restart(&mut core, None).unwrap(), RestartSaveOutcome::Saved);
        assert!(!core.library.dirty);
        assert_eq!(json(&core, &format!("boards/{id}/board.json"))["title"], "Saved");
        // A pending title field edit is applied in memory and written by the same save.
        assert_eq!(save_for_restart(&mut core, Some(" Titled ")).unwrap(), RestartSaveOutcome::Saved);
        assert_eq!(core.board.as_ref().unwrap().title(), "Titled");
        assert_eq!(json(&core, &format!("boards/{id}/board.json"))["title"], "Titled");
        assert_eq!(recents(&core)[0].title, "Titled");

        // Claim not verifiable (lock file gone, folder move running): error, edits stay dirty.
        edit(&mut core, "Unverified");
        let lock = store.read(&lock_path(&id)).unwrap();
        store.remove(&lock_path(&id)).unwrap();
        assert!(save_for_restart(&mut core, None).is_err());
        assert!(core.library.dirty && core.library.locked_by.is_none());
        store.write(&lock_path(&id), &lock).unwrap();
        core.library.folder_busy = true;
        assert!(save_for_restart(&mut core, None).is_err());
        core.library.folder_busy = false;

        // Another live writer holds a fresh lock: confirmed not ours, skipped and demoted without applying title.
        let foreign = BoardLock { machine: "Other-Mac".into(), pid: 202, timestamp_ms: clock.get(), ..BoardLock::default() };
        store.write(&lock_path(&id), &serde_json::to_vec(&foreign).unwrap()).unwrap();
        assert_eq!(save_for_restart(&mut core, Some("Skipped")).unwrap(), RestartSaveOutcome::Skipped);
        assert_eq!(core.library.locked_by.as_deref(), Some("Other-Mac"));
        assert_eq!(core.board.as_ref().unwrap().title(), "Unverified");
        // A read-only board is skipped as well.
        core.library.dirty = true;
        assert_eq!(save_for_restart(&mut core, Some("Viewer")).unwrap(), RestartSaveOutcome::Skipped);
        assert_eq!(json(&core, &format!("boards/{id}/board.json"))["title"], "Titled");
    }

    #[test]
    fn missing_heartbeat_before_tick_or_between_restart_reads_fails_and_retains_edits() {
        // Case 1: heartbeat disappears before autosave and refresh ticks — never sets locked_by.
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_000));
        let mut core = Core::new(Box::new(store.clone()), 1);
        core.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid: 101 }));
        set_session_id(&mut core, 11);
        successful(create(&mut core, "Original", ""));
        let id = core.board_id().unwrap().to_owned();
        core.board.as_mut().unwrap().commit(Command::Rename { title: "Unsaved edit".into() }).unwrap();
        core.library.dirty = true;
        store.remove(&lock_path(&id)).unwrap();

        clock.set(1_000_000 + 2_000);
        let effects = tick(&mut core);
        assert!(effects.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(core.library.locked_by.is_none(), "missing heartbeat must not demote to locked_by on autosave");
        assert!(core.library.dirty && core.library.save_failed);

        clock.set(1_000_000 + LOCK_REFRESH_MS + 2_000);
        let effects = tick(&mut core);
        assert!(effects.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(core.library.locked_by.is_none(), "missing heartbeat must not demote on lock refresh");
        assert!(core.library.dirty);

        assert!(save_for_restart(&mut core, None).is_err());
        assert!(core.library.dirty && core.library.locked_by.is_none());
        assert_eq!(core.board.as_ref().unwrap().title(), "Unsaved edit");
        assert_eq!(json(&core, &format!("boards/{id}/board.json"))["title"], "Original");

        // Case 2: heartbeat disappears between save_for_restart's verification and save_result's read.
        #[derive(Clone)]
        struct VanishingLockStore {
            inner: Memory,
            drop_after_lock_reads: Rc<Cell<usize>>,
            lock_reads: Rc<Cell<usize>>,
        }
        impl Store for VanishingLockStore {
            fn read(&self, name: &str) -> Option<Vec<u8>> {
                if name.ends_with("/.lock") {
                    let count = self.lock_reads.get();
                    self.lock_reads.set(count + 1);
                    if count >= self.drop_after_lock_reads.get() {
                        return None;
                    }
                }
                self.inner.read(name)
            }
            fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> { self.inner.write(name, bytes) }
            fn remove(&self, name: &str) -> std::io::Result<()> { self.inner.remove(name) }
            fn list(&self, prefix: &str) -> Vec<String> { self.inner.list(prefix) }
            fn exists(&self, name: &str) -> bool { self.inner.exists(name) }
        }
        let inner = Memory::default();
        let drop_after = Rc::new(Cell::new(usize::MAX));
        let lock_reads = Rc::new(Cell::new(0));
        let vanishing = VanishingLockStore {
            inner: inner.clone(),
            drop_after_lock_reads: drop_after.clone(),
            lock_reads: lock_reads.clone(),
        };
        let mut core2 = Core::new(Box::new(vanishing), 2);
        core2.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid: 101 }));
        set_session_id(&mut core2, 12);
        successful(create(&mut core2, "Before vanish", ""));
        let id2 = core2.board_id().unwrap().to_owned();
        core2.board.as_mut().unwrap().commit(Command::Rename { title: "Between reads".into() }).unwrap();
        core2.library.dirty = true;
        // Let the first read in save_for_restart succeed, then hide the lock before save_result's check.
        drop_after.set(lock_reads.get() + 1);
        assert!(save_for_restart(&mut core2, None).is_err());
        assert!(core2.library.dirty && core2.library.locked_by.is_none());
        assert_eq!(core2.board.as_ref().unwrap().title(), "Between reads");
        assert_eq!(json(&core2, &format!("boards/{id2}/board.json"))["title"], "Before vanish");
    }

    #[test]
    fn expired_or_dead_foreign_heartbeat_fails_restart_and_retains_edits() {
        struct ProbedDevice {
            now: Rc<Cell<u64>>,
            state: Rc<Cell<ProcessState>>,
        }
        impl Device for ProbedDevice {
            fn now_ms(&self) -> u64 { self.now.get() }
            fn node_id(&self) -> String { "node-a".into() }
            fn sign(&self, _: &[u8]) -> String { String::new() }
            fn machine_name(&self) -> String { "Studio-Mac".into() }
            fn process_id(&self) -> u32 { 101 }
            fn process_state(&self, pid: u32) -> ProcessState {
                if pid == 101 { ProcessState::Running { started: 100 } } else { self.state.get() }
            }
        }
        let store = Memory::default();
        let clock = Rc::new(Cell::new(2_000_000));
        let proc_state = Rc::new(Cell::new(ProcessState::Gone));
        let mut core = Core::new(Box::new(store.clone()), 1);
        core.set_device(Box::new(ProbedDevice { now: clock.clone(), state: proc_state.clone() }));
        set_session_id(&mut core, 13);
        successful(create(&mut core, "Initial", ""));
        let id = core.board_id().unwrap().to_owned();
        core.board.as_mut().unwrap().commit(Command::Rename { title: "Keep me".into() }).unwrap();
        core.library.dirty = true;

        // Expired heartbeat from another machine (e.g. restored by folder sync): must error, not demote.
        let expired_foreign = BoardLock {
            machine: "Other-Mac".into(),
            pid: 202,
            node: "node-b".into(),
            timestamp_ms: clock.get() - LOCK_STALE_MS,
            ..BoardLock::default()
        };
        store.write(&lock_path(&id), &serde_json::to_vec(&expired_foreign).unwrap()).unwrap();
        assert!(save_for_restart(&mut core, None).is_err());
        assert!(core.library.dirty && core.library.locked_by.is_none());
        assert_eq!(core.board.as_ref().unwrap().title(), "Keep me");

        // Fresh heartbeat from a dead process on this same device: must error, not demote.
        let dead_local = BoardLock {
            machine: "Studio-Mac".into(),
            pid: 202,
            node: "node-a".into(),
            timestamp_ms: clock.get() - 1_000,
            process_start: 55,
            ..BoardLock::default()
        };
        store.write(&lock_path(&id), &serde_json::to_vec(&dead_local).unwrap()).unwrap();
        proc_state.set(ProcessState::Gone);
        assert!(save_for_restart(&mut core, None).is_err());
        assert!(core.library.dirty && core.library.locked_by.is_none());

        // Same pid reused by another process (mismatched process_start): also dead, must error.
        proc_state.set(ProcessState::Running { started: 99 });
        assert!(save_for_restart(&mut core, None).is_err());
        assert!(core.library.dirty && core.library.locked_by.is_none());

        // Same pid still running with matching start stamp: live competing writer -> demote & skip.
        proc_state.set(ProcessState::Running { started: 55 });
        assert_eq!(save_for_restart(&mut core, None).unwrap(), RestartSaveOutcome::Skipped);
        assert_eq!(core.library.locked_by.as_deref(), Some("Studio-Mac"));
    }

    #[test]
    fn two_tabs_merge_their_asset_catalog_instead_of_overwriting_each_other() {
        let store = Memory::default();
        let mut first = Core::new(Box::new(store.clone()), 1);
        successful(create(&mut first, "Shared", ""));
        let board_id = first.board_id().unwrap().to_owned();
        // The second tab read the catalog before the first tab stored anything.
        let mut second = Core::new(Box::new(store.clone()), 2);
        successful(open(&mut second, &board_id));
        assert!(second.library.assets.is_empty());

        let asset_a = store_blob(&mut first, "a.png", &png_4x4(200, 40, 40)).unwrap();
        let asset_b = store_blob(&mut second, "b.png", &png_4x4(40, 200, 40)).unwrap();

        let on_disk: BTreeMap<String, Asset> = serde_json::from_slice(
            &store.read(&format!("boards/{board_id}/assets.json")).expect("catalog written"),
        )
        .unwrap();
        let hashes: std::collections::BTreeSet<&String> = on_disk.keys().collect();
        assert_eq!(
            hashes,
            std::collections::BTreeSet::from([&asset_a.id, &asset_b.id]),
            "both tabs' assets survive"
        );
        assert!(second.library.assets.contains_key(&asset_a.id), "the writing tab adopts the merged catalog");
        assert!(
            !first.library.assets.contains_key(&asset_b.id),
            "another tab's write never mutates an idle tab's in-memory catalog"
        );
    }

    #[test]
    fn a_rename_in_one_tab_invalidates_the_other_tabs_cached_summaries() {
        let store = Memory::default();
        let mut first = Core::new(Box::new(store.clone()), 1);
        set_session_id(&mut first, 1);
        successful(create(&mut first, "First", ""));
        let board_id = first.board_id().unwrap().to_owned();

        let mut second = Core::new(Box::new(store.clone()), 2);
        set_session_id(&mut second, 2);
        let before = catalog_epoch();
        assert_eq!(list(&second).len(), 1, "the sibling tab builds its Home listing");

        successful(rename(&mut first, &board_id, "Renamed"));
        assert!(catalog_epoch() > before, "a catalog mutation bumps the process-wide generation");
        let titles: Vec<String> = list(&second).into_iter().map(|board| board.title).collect();
        assert_eq!(titles, vec!["Renamed".to_owned()], "the sibling tab rebuilds instead of keeping its cache");
    }

    /// Read `boards/<id>/assets.json` as the merged catalog.
    fn catalog_at(store: &Memory, board_id: &str) -> BTreeMap<String, Asset> {
        serde_json::from_slice(&store.read(&format!("boards/{board_id}/assets.json")).expect("catalog written"))
            .expect("catalog decodes")
    }

    #[test]
    fn a_stale_catalog_never_resurrects_cleaned_media_or_overwrites_a_newer_poster() {
        let store = Memory::default();
        let mut author = Core::new(Box::new(store.clone()), 11);
        successful(create(&mut author, "Shared", ""));
        let board_id = author.board_id().unwrap().to_owned();

        // Tab A records an image with a poster.
        let image_x = png_4x4(200, 40, 40);
        let asset_x = store_blob(&mut author, "x.png", &image_x).unwrap();
        let poster_old = "a".repeat(64);
        let poster_new = "b".repeat(64);
        author.library.assets.get_mut(&asset_x.id).unwrap().poster = Some(poster_old.clone());
        flush_assets(&mut author).unwrap();

        // Tab B reads the catalog now and keeps this copy while other tabs work.
        let mut stale = Core::new(Box::new(store.clone()), 12);
        successful(open(&mut stale, &board_id));
        assert_eq!(stale.library.assets[&asset_x.id].poster.as_deref(), Some(poster_old.as_str()));

        // A sibling updates the poster and another tab adds an asset, both after B's read.
        let mut disk = catalog_at(&store, &board_id);
        disk.get_mut(&asset_x.id).unwrap().poster = Some(poster_new.clone());
        store.write(&format!("boards/{board_id}/assets.json"), &serde_json::to_vec(&disk).unwrap()).unwrap();

        // B stores a new image: only its own hash may be written, never B's older copy of X.
        let asset_z = store_blob(&mut stale, "z.png", &png_4x4(40, 40, 200)).unwrap();
        let disk = catalog_at(&store, &board_id);
        assert_eq!(
            disk[&asset_x.id].poster.as_deref(),
            Some(poster_new.as_str()),
            "a newer sibling poster is not overwritten by a stale cached copy"
        );
        assert!(disk.contains_key(&asset_z.id));

        // Tab A cleans the board: X (and Z, referenced by neither doc nor history of this tab) goes.
        let report = clean_unused_media(&mut author);
        assert!(report.iter().any(|effect| matches!(effect, Effect::Notice(_))), "{report:?}");
        assert!(store.read(&format!("boards/{board_id}/blobs/{}", asset_x.id)).is_none());
        assert!(!catalog_at(&store, &board_id).contains_key(&asset_x.id));

        // B (still caching both removed hashes) now imports Y: the removed entries stay removed.
        let asset_y = store_blob(&mut stale, "y.png", &png_4x4(40, 200, 40)).unwrap();
        let disk = catalog_at(&store, &board_id);
        assert!(!disk.contains_key(&asset_x.id), "a stale tab never resurrects a cleaned asset");
        assert!(!disk.contains_key(&asset_z.id), "a stale tab never resurrects any cleaned hash");
        assert_eq!(disk.keys().collect::<Vec<_>>(), vec![&asset_y.id]);
    }

    #[test]
    fn a_damaged_shared_catalog_aborts_the_merge_instead_of_replacing_it() {
        let store = Memory::default();
        let mut core = Core::new(Box::new(store.clone()), 13);
        successful(create(&mut core, "Shared", ""));
        let board_id = core.board_id().unwrap().to_owned();
        let damaged = b"{ not a catalog".to_vec();
        store.write(&format!("boards/{board_id}/assets.json"), &damaged).unwrap();

        // A merge cannot read the shared file: fail loudly, never overwrite it with one new entry.
        let error = store_blob(&mut core, "new.png", &png_4x4(10, 20, 30)).unwrap_err();
        assert!(error.to_string().contains("media catalog"), "{error:#}");
        assert_eq!(
            store.read(&format!("boards/{board_id}/assets.json")),
            Some(damaged),
            "a damaged catalog is left for its owner to repair"
        );
    }

    #[test]
    fn attaching_a_session_transfers_its_verified_staging_lock() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_000));
        let mut core = Core::new(Box::new(store.clone()), 14);
        core.set_device(Box::new(HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid: 101 }));
        successful(create(&mut core, "Staged", ""));
        let board_id = core.board_id().unwrap().to_owned();
        let lock_at = || -> Option<BoardLock> {
            store.read(&format!("boards/{board_id}/.lock")).and_then(|bytes| serde_json::from_slice(&bytes).ok())
        };
        assert_eq!(lock_at().unwrap().session_id, 0, "a staging core writes its own session-0 lock");

        // The workspace attaches the live tab's identity before the tab shows the board.
        set_session_id(&mut core, 21);
        assert_eq!(lock_at().unwrap().session_id, 21, "the verified staging lock moves to the tab's identity");
        // Closing the attached owner releases the transferred lock instead of leaking a session-0 one.
        let _ = close_board(&mut core);
        assert!(lock_at().is_none(), "the attached owner releases the transferred lock");
        // Opening a board without a local snapshot resets library state, never the tab's identity.
        reset_state_keeping_session(&mut core);
        assert_eq!(session_id(&core), 21);
    }

    #[test]
    fn a_suspended_live_tab_keeps_its_board_and_the_staging_core_stays_read_only() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_000));
        let host = |pid: u32| HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid };
        let mut owner = Core::new(Box::new(store.clone()), 15);
        owner.set_device(Box::new(host(101)));
        set_session_id(&mut owner, 31);
        successful(create(&mut owner, "Suspended", ""));
        let board_id = owner.board_id().unwrap().to_owned();
        let lock_at = || -> Option<BoardLock> {
            store.read(&format!("boards/{board_id}/.lock")).and_then(|bytes| serde_json::from_slice(&bytes).ok())
        };
        assert_eq!(lock_at().unwrap().session_id, 31);

        // The laptop slept past LOCK_STALE_MS, so the owner's heartbeat is late but the tab is alive.
        clock.set(1_000_000 + LOCK_STALE_MS + 60_000);
        let mut staging = Core::new(Box::new(store.clone()), 16);
        staging.set_device(Box::new(host(101)));
        set_session_id(&mut staging, 32);
        successful(open(&mut staging, &board_id));
        assert!(crate::sync::read_only(&staging), "a live tab's board stays read-only despite a stale heartbeat");
        assert!(staging.library.locked_by.is_some());
        assert_eq!(lock_at().unwrap().session_id, 31, "the suspended owner keeps its lock");

        // "Open anyway" cannot create a second writer while the owner is live.
        let state = staging.ui_state(false, false);
        let refused = staging.dispatch(
            Event::Ui(crate::ui::Panel::Toasts, "toasts:board-lock:open-anyway".into(), crate::ui::Value::Click),
            &state,
        );
        assert!(refused.iter().any(|effect| matches!(effect, Effect::Error(_))), "{refused:?}");
        assert!(crate::sync::read_only(&staging));
        assert_eq!(lock_at().unwrap().session_id, 31);

        // The owner resumes: its next tick refreshes its own lock and keeps writing.
        let _ = tick(&mut owner);
        assert!(!crate::sync::read_only(&owner));
        assert_eq!(lock_at().unwrap().session_id, 31);

        // Closing the staging view leaves the owner's lock; closing the owner frees the board.
        let _ = close_board(&mut staging);
        assert_eq!(lock_at().unwrap().session_id, 31);
        let _ = close_board(&mut owner);
        assert!(lock_at().is_none());
        let mut later = Core::new(Box::new(store.clone()), 17);
        later.set_device(Box::new(host(101)));
        set_session_id(&mut later, 33);
        successful(open(&mut later, &board_id));
        assert!(!crate::sync::read_only(&later), "the board is writable once its live owner closed");
    }

    #[test]
    fn a_home_tab_cannot_rename_delete_or_clean_a_live_tabs_board() {
        let store = Memory::default();
        let clock = Rc::new(Cell::new(1_000_000));
        let host = |pid: u32| HostDevice { now: clock.clone(), machine: "Studio-Mac".into(), pid };
        let mut owner = Core::new(Box::new(store.clone()), 18);
        owner.set_device(Box::new(host(101)));
        set_session_id(&mut owner, 41);
        successful(create(&mut owner, "Owned", ""));
        let board_id = owner.board_id().unwrap().to_owned();

        // A blob only the live undo history references: cleanup from a stale core would delete it.
        successful(file(&mut owner, "add-media", "undo.png", png_4x4(90, 10, 20)));
        let item = owner.selection()[0].clone();
        let undo_hash = owner.board().unwrap().get(&item).unwrap().asset.clone().unwrap();
        successful(owner.commit_board(Command::Delete { ids: vec![item] }));
        let blob_exists = |hash: &str| store.read(&format!("boards/{board_id}/blobs/{hash}")).is_some();
        assert!(blob_exists(&undo_hash));

        let mut home = Core::new(Box::new(store.clone()), 19);
        home.set_device(Box::new(host(101)));
        set_session_id(&mut home, 42);
        let state = home.ui_state(false, false);
        let menu = |core: &mut Core, id: String, value: crate::ui::Value| {
            core.dispatch(Event::Ui(crate::ui::Panel::Library, id, value), &state)
        };

        // The library menu runs in the Home tab's core: every destructive mutation is refused while
        // another tab is the live writer.
        let cleaned = menu(&mut home, format!("board:{board_id}:clean-media"), crate::ui::Value::Click);
        assert!(cleaned.iter().any(|effect| matches!(effect, Effect::Error(_))), "{cleaned:?}");
        assert!(blob_exists(&undo_hash), "cleanup from another tab must not delete the owner's undo media");
        let renamed = menu(&mut home, format!("board:{board_id}:rename"), crate::ui::Value::Click);
        assert!(renamed.iter().any(|effect| matches!(effect, Effect::Error(_))), "{renamed:?}");
        let deleted = menu(&mut home, format!("board:{board_id}:delete"), crate::ui::Value::Click);
        assert!(deleted.iter().any(|effect| matches!(effect, Effect::Error(_))), "{deleted:?}");
        // The board is the reader's, only open in a live tab: the refusal says how to unblock it,
        // never that the reader lacks access to their own board.
        for effects in [&cleaned, &renamed, &deleted] {
            assert!(
                effects.iter().any(|effect| matches!(
                    effect,
                    Effect::Error(message) if message.contains("Close this board in its other tab first")
                )),
                "{effects:?}"
            );
        }
        assert!(store.read(&format!("boards/{board_id}/doc.loro")).is_some(), "the owner's board still exists");
        assert_eq!(list(&home).into_iter().map(|board| board.title).collect::<Vec<_>>(), vec!["Owned".to_owned()]);

        // Once the owner closes, the Home tab is the only writer and may clean the saved board.
        let _ = close_board(&mut owner);
        let cleaned = menu(&mut home, format!("board:{board_id}:clean-media"), crate::ui::Value::Click);
        assert!(cleaned.iter().any(|effect| matches!(effect, Effect::Notice(_))), "{cleaned:?}");
        assert!(!blob_exists(&undo_hash), "a closed board's undo-only media is cleaned by the manual action");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_failed_folder_persist_aborts_the_move_and_keeps_the_old_boards() {
        let base = std::env::temp_dir().join(format!("miref-folder-persist-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(src.join("boards/b1")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("boards/b1/doc.loro"), b"board-snapshot").unwrap();

        // The settings write is the verified switch step: when it fails the source must stay whole.
        let published = Rc::new(Cell::new(false));
        let flag = published.clone();
        let failing = Memory { fail: Rc::new(Cell::new(true)), ..Memory::default() };
        let error = move_library_dir_persisting(&src, &dst, &failing, "/new", move || flag.set(true)).unwrap_err();
        assert!(error.to_string().contains("settings"), "{error:#}");
        assert!(!published.get(), "the root is not published when its folder did not persist");
        assert!(src.join("boards/b1/doc.loro").is_file(), "reopening still finds the old boards");

        // A successful persist runs before the source is removed and publishes exactly once.
        let store = Memory::default();
        let flag = published.clone();
        move_library_dir_persisting(&src, &dst, &store, "/new", move || flag.set(true)).unwrap();
        assert!(published.get(), "the root is published only after the setting landed");
        assert!(!src.join("boards/b1").exists(), "the old copy is removed only after the switch");
        let settings = crate::settings::Settings::from_json(
            &String::from_utf8(store.read("settings.json").unwrap()).unwrap(),
        );
        assert_eq!(settings.get("libraryFolder"), Some(&crate::settings::Value::Text("/new".into())));
    }

    fn encode(img: image::DynamicImage, format: image::ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    /// TIFF-style EXIF block (big-endian) with one Orientation tag.
    fn exif_orientation(o: u8) -> Vec<u8> {
        let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
        tiff.extend([o, 0, 0, 0, 0, 0, 0]);
        tiff
    }

    /// 120 × 80 encoded JPEG with EXIF orientation 6: a portrait 80 × 120 photo.
    pub(crate) fn portrait_jpeg() -> Vec<u8> {
        let rgb = image::RgbImage::from_fn(120, 80, |x, _| image::Rgb([(x * 2) as u8, 40, 200]));
        let jpeg = encode(rgb.into(), image::ImageFormat::Jpeg);
        let exif = [&b"Exif\0\0"[..], &exif_orientation(6)].concat();
        let mut app1 = vec![0xff, 0xe1];
        app1.extend(((exif.len() + 2) as u16).to_be_bytes());
        app1.extend_from_slice(&exif);
        [&jpeg[..2], &app1, &jpeg[2..]].concat()
    }

    /// A PNG chunk with its CRC-32.
    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut crc = !0u32;
        for &b in kind.iter().chain(data) {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
        [&(data.len() as u32).to_be_bytes()[..], kind, data, &(!crc).to_be_bytes()].concat()
    }

    /// Two-frame 6 × 4 animated WebP: `VP8X` (animation) + `ANIM` + two `ANMF` lossless frames.
    fn animated_webp() -> Vec<u8> {
        let still = encode(
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(6, 4, image::Rgba([200, 30, 30, 255]))),
            image::ImageFormat::WebP,
        );
        let vp8l = &still[12..]; // the `VP8L` chunk of `RIFF....WEBP`
        let u24 = |v: u32| v.to_le_bytes()[..3].to_vec();
        let chunk = |kind: &[u8; 4], data: &[u8]| {
            let mut c = [&kind[..], &(data.len() as u32).to_le_bytes()].concat();
            c.extend_from_slice(data);
            if data.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let frame = [u24(0), u24(0), u24(5), u24(3), u24(100), vec![0], vp8l.to_vec()].concat();
        let body = [
            b"WEBP".to_vec(),
            chunk(b"VP8X", &[vec![0x12, 0, 0, 0], u24(5), u24(3)].concat()),
            chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]),
            chunk(b"ANMF", &frame),
            chunk(b"ANMF", &frame),
        ]
        .concat();
        [&b"RIFF"[..], &(body.len() as u32).to_le_bytes(), &body].concat()
    }

    #[test]
    fn pur_v2_round_trip_keeps_originals_upright_size_placement_and_animation() {
        let (mut core, _, _) = setup();
        core.set_capabilities(crate::Capabilities::all());
        core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        successful(create(&mut core, "Fidelity", ""));
        let rgba = |w, h| image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(w, h, image::Rgba([9, 99, 199, 128])));
        let files: [(&str, Vec<u8>); 5] = [
            ("photo.jpg", portrait_jpeg()),
            ("scan.tiff", encode(rgba(30, 10), image::ImageFormat::Tiff)),
            ("pixel.qoi", encode(rgba(6, 4), image::ImageFormat::Qoi)),
            (
                "logo-vector", // an `.svg` name here would trip `icons_referenced_exist`
                br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 30"><rect width="40" height="30" fill="#0a0"/></svg>"##.to_vec(),
            ),
            ("spin.webp", animated_webp()),
        ];
        for (name, bytes) in &files {
            let fx = core.dispatch(
                Event::File { purpose: "add-media".into(), name: (*name).into(), bytes: bytes.clone() },
                &core.ui_state(false, false),
            );
            assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{name}: {fx:?}");
        }
        let placed: Vec<_> = core.board().unwrap().items().into_iter().cloned().collect();
        assert_eq!(placed.len(), 5);
        let photo = placed.iter().find(|n| n.name == "photo.jpg").unwrap();
        assert!(photo.height > photo.width, "portrait placed upright: {}x{}", photo.width, photo.height);
        // An animated WebP keeps its MIME and plays like a GIF.
        let spin = placed.iter().find(|n| n.name == "spin.webp").unwrap();
        assert_eq!(spin.kind, Kind::Gif);
        let spin_asset = &core.library.assets[spin.asset.as_ref().unwrap()];
        assert_eq!((spin_asset.mime.as_str(), spin_asset.animated), ("image/webp", true));

        let fx = export_pur(&mut core);
        let bytes = fx.iter().find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes.clone()), _ => None }).expect("pur");
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("simplified"))), "{fx:?}");
        let back = ref_import::pur(&bytes).unwrap();
        for (name, original) in &files {
            let item = back.items.iter().find(|n| n.name == *name).unwrap_or_else(|| panic!("{name} missing"));
            let src = placed.iter().find(|n| n.name == *name).unwrap();
            assert!((item.width - src.width).abs() < 0.01 && (item.height - src.height).abs() < 0.01, "{name} placement");
            let blob = &back.blobs[item.asset.as_ref().unwrap()];
            let media = back.media.iter().find(|m| Some(&m.key) == item.asset.as_ref()).unwrap();
            match *name {
                "photo.jpg" | "scan.tiff" | "spin.webp" => {
                    assert_eq!(blake3::hash(blob), blake3::hash(original), "{name} original bytes");
                    let size = match *name { "photo.jpg" => (80., 120.), "scan.tiff" => (30., 10.), _ => (6., 4.) };
                    assert_eq!((media.width, media.height), size, "{name} upright natural size");
                    assert_eq!(item.kind == Kind::Gif, *name == "spin.webp", "{name} kind");
                }
                _ => {
                    assert_eq!(media.mime, "image/png", "{name} rasterized");
                    let size = if *name == "pixel.qoi" { (6., 4.) } else { (40., 30.) };
                    assert_eq!((media.width, media.height), size, "{name} raster size");
                }
            }
        }
    }

    #[test]
    fn pur_v1_png_with_exif_turn_is_reencoded_upright() {
        let png = encode(
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255]))),
            image::ImageFormat::Png,
        );
        let idat = png.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
        let turned = [&png[..idat], &png_chunk(b"eXIf", &exif_orientation(6)), &png[idat..]].concat();
        let image = |bytes: Vec<u8>| PurImage {
            source_id: None, bytes, ext: "png".into(), name: "p.png".into(), x: 0., y: 0., scale_x: 1., scale_y: 1.,
            rotation: 0., crop: None, z: 0., grayscale: false, placed: true, source: String::new(),
            origin: String::new(), source_path: String::new(), opacity: 1., locked: false, comment: None,
            playback_state: 0, playback_frame: 0, playback_speed: 1., smooth: true,
        };
        let (out, w, h) = pur_stream::png_for(&image(png.clone())).unwrap();
        assert_eq!((out == png, w, h), (true, 3, 2), "an upright PNG goes as is");
        let (out, w, h) = pur_stream::png_for(&image(turned.clone())).unwrap();
        assert_eq!((out == turned, w, h), (false, 2, 3), "an eXIf turn is baked in for 1.x");
    }
}

// ---- v2 entry points (stubs from `v2-contracts`; docs/plans/2026-12-02-v2.md §2.1). The owning Wave 2/3 task fills them in. ----

// ---- v2: recents count, periodic `.pur` save, Manage images operations and folder relink ----
// docs/plans/2026-12-02-v2.md §2.2 (#31, #32, #106, #107, #109).

/// `recentFilesCount` (#109): how many unpinned recent boards are kept.
pub fn recent_files_count(core: &Core) -> usize {
    crate::export::setting_int(core, "recentFilesCount", 5).clamp(0, 30) as usize
}

/// Recent boards for recent-file menus: pinned ones, then the newest `recentFilesCount` unpinned ones.
pub fn recent_files(core: &Core) -> Vec<Recent> {
    let count = recent_files_count(core);
    let mut unpinned = 0usize;
    recents(core)
        .into_iter()
        .filter(|r| r.pinned || {
            unpinned += 1;
            unpinned <= count
        })
        .collect()
}

/// Draft key: wall-clock ms of the last periodic save check.
const PERIODIC_LAST_KEY: &str = ":periodicSave:last";
/// Draft key: set once the periodic-save lossy warning was shown.
const PERIODIC_WARNED_KEY: &str = ":periodicSave:warned";
/// Draft key: `instance:commit_rev` of the board when the scene was last saved (or its changes discarded).
const SCENE_SAVED_KEY: &str = ":scene:saved";
/// Draft key: the scene mark a pending periodic save started writing; committed on `Event::ExternalPurSaved(None)`.
pub(crate) const PERIODIC_SAVING_KEY: &str = ":scene:periodicSaving";

fn scene_mark(board: &Board) -> String {
    format!("{}:{}", board.revision().0, board.commit_rev())
}

/// Whether the open scene has local edits since it was opened or last saved externally.
pub fn scene_dirty(core: &Core) -> bool {
    let Some(board) = core.board.as_ref() else { return false };
    match core.setting_drafts.get(SCENE_SAVED_KEY) {
        Some(mark) if mark.split(':').next() == Some(&board.revision().0.to_string()) => *mark != scene_mark(board),
        _ => board.commit_rev() > 0,
    }
}

/// Record the open scene as saved (after `Effect::SaveExternalPur` or "Don't save").
pub fn mark_scene_saved(core: &mut Core) {
    if let Some(mark) = core.board.as_ref().map(scene_mark) {
        core.setting_drafts.insert(SCENE_SAVED_KEY.into(), mark);
    }
}

/// The open scene's current save mark, for [`mark_scene_saved_at`] once a save written now completes.
pub fn scene_save_mark(core: &Core) -> Option<String> {
    core.board.as_ref().map(scene_mark)
}

fn parse_scene_mark(mark: &str) -> Option<(u64, u64)> {
    let (inst, rev) = mark.split_once(':')?;
    Some((inst.parse().ok()?, rev.parse().ok()?))
}

/// Whether a completed write at `saved` covers a pending target mark (same board instance and
/// equal or newer commit revision).
pub(crate) fn mark_covers(saved: &str, target: &str) -> bool {
    match (parse_scene_mark(saved), parse_scene_mark(target)) {
        (Some((s_inst, s_rev)), Some((t_inst, t_rev))) => s_inst == t_inst && s_rev >= t_rev,
        _ => saved == target,
    }
}

/// Record the scene as saved at `mark` (taken when the save started, so later edits stay unsaved).
/// Ignored when `mark` belongs to another board or is older than an already-recorded save mark.
pub(crate) fn mark_scene_saved_at(core: &mut Core, mark: String) {
    let same_board = core.board.as_ref().is_some_and(|b| mark.split(':').next() == Some(&b.revision().0.to_string()));
    if !same_board {
        return;
    }
    if let Some(prev) = core.setting_drafts.get(SCENE_SAVED_KEY)
        && mark_covers(prev, &mark)
    {
        return;
    }
    core.setting_drafts.insert(SCENE_SAVED_KEY.into(), mark);
}

/// Items a PureRef `.pur` cannot hold exactly (they are simplified when the scene is saved as `.pur`).
pub fn pur_lossy_items(core: &Core) -> usize {
    let Some(board) = core.board.as_ref() else { return 0 };
    board
        .items()
        .into_iter()
        .filter(|n| {
            matches!(n.kind, Kind::Table | Kind::Connector | Kind::Rectangle | Kind::Ellipse | Kind::Sticker)
                || n.crop_shape != ref_editor::CropShape::Rect
                || n.adjust.is_some_and(|a| !a.is_identity())
        })
        .count()
}

/// Periodic `.pur` save tick (`periodicSave` / `periodicSaveMinutes`, #106). Every interval with local edits it
/// asks the shell for `Effect::SaveExternalPur`; the desktop shell writes only sessions backed by an external
/// `.pur` (library boards already autosave) and ignores the effect otherwise. Before the first save of a scene
/// with items `.pur` simplifies it warns once.
pub fn tick_periodic_save(core: &mut Core, now_ms: u64) -> Vec<Effect> {
    cut!();
    if core.board.is_none() || !crate::export::setting_bool(core, "periodicSave", false) {
        return Vec::new();
    }
    let interval = crate::export::setting_int(core, "periodicSaveMinutes", 10).clamp(1, 120) as u64 * 60_000;
    let Some(last) = core.setting_drafts.get(PERIODIC_LAST_KEY).and_then(|v| v.parse::<u64>().ok()) else {
        core.setting_drafts.insert(PERIODIC_LAST_KEY.into(), now_ms.to_string());
        return Vec::new();
    };
    if now_ms < last.saturating_add(interval) {
        return Vec::new();
    }
    core.setting_drafts.insert(PERIODIC_LAST_KEY.into(), now_ms.to_string());
    if !scene_dirty(core) {
        return Vec::new();
    }
    let mut effects = Vec::new();
    if pur_lossy_items(core) > 0 && !core.setting_drafts.contains_key(PERIODIC_WARNED_KEY) {
        core.setting_drafts.insert(PERIODIC_WARNED_KEY.into(), "1".into());
        effects.push(Effect::Notice(
            tr("Periodic save writes a PureRef file: tables, connectors, shapes, stickers, shaped crops and colour adjustments are simplified in it.")
                .into_owned(),
        ));
    }
    if let Some(mark) = scene_save_mark(core) {
        core.setting_drafts.insert(PERIODIC_SAVING_KEY.into(), mark);
    }
    effects.push(Effect::SaveExternalPur);
    effects
}

/// A user-confirmed Manage images change (#31). Each replaces the image's blob with a new one and keeps the
/// item's world geometry; the old blob stays in history until Clean up unused media.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ManageOp {
    /// Scale images whose longest side exceeds this many pixels down to it.
    Resize(u32),
    /// Re-encode images in another format.
    Convert(crate::export::FileFormat),
    /// Keep only the cropped pixels and drop the crop.
    DiscardCrop,
}

/// What a [`ManageOp`] would change: the updated items and their new blobs, plus the byte totals.
#[derive(Clone, Debug, Default)]
pub struct ManagePlan {
    /// Updated items with their new blob `(name, bytes)`.
    pub changes: Vec<(Node, String, Vec<u8>)>,
    /// Bytes of the affected originals (each blob once).
    pub old_bytes: u64,
    /// Bytes of the new blobs (each once).
    pub new_bytes: u64,
}

/// File name `name` with its extension replaced by `ext`.
fn with_ext(name: &str, ext: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    format!("{}.{ext}", if stem.trim().is_empty() { "image" } else { stem })
}

/// The opt-in "Reduce imported image size" rules (`autoOptimize*` settings). Copyable, so a shell can
/// hand it to its media-prep worker thread.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoOptimize {
    /// Longest side in pixels; larger images are scaled down to it (never up).
    pub max_side: u32,
    /// Target format; `Original` keeps each image's own format.
    pub format: crate::export::FileFormat,
    /// JPEG quality `50..=100`.
    pub jpg_quality: u8,
    /// Custom rules (`autoOptimizeRules`); when not empty the first matching rule decides and the three
    /// fields above are not used. Empty = the classic behaviour.
    pub rules: Vec<crate::optimize_rules::Rule>,
}

impl AutoOptimize {
    /// The rules when `autoOptimizeImages` is on, else `None` (imports keep the original bytes).
    pub fn from_core(core: &Core) -> Option<Self> {
        use crate::export::{FileFormat, setting_bool, setting_int};
        if !setting_bool(core, "autoOptimizeImages", false) {
            return None;
        }
        let format = match core.settings.get("autoOptimizeFormat") {
            Some(crate::settings::Value::Text(f)) if f == "jpg" => FileFormat::Jpg,
            Some(crate::settings::Value::Text(f)) if f == "png" => FileFormat::Png,
            _ => FileFormat::Original,
        };
        Some(Self {
            max_side: setting_int(core, "autoOptimizeMaxSize", 4096).clamp(256, 16384) as u32,
            format,
            jpg_quality: setting_int(core, "autoOptimizeJpgQuality", 90).clamp(50, 100) as u8,
            rules: crate::optimize_rules::load(core),
        })
    }
}

/// Resize / convert imported image bytes by `opts`, reusing the Manage images codecs. Returns the new
/// `(file name, bytes)`, or `None` when the image stays as it is: animated, video, not decodable, already
/// within the max size and in the target format.
#[cfg(feature = "cpu-export")]
pub fn optimize_import(name: &str, bytes: &[u8], opts: &AutoOptimize) -> Option<(String, Vec<u8>)> {
    use crate::export::FileFormat;
    use crate::optimize_rules::{Facts, Outcome, first_match};
    let (mime, w, h) = sniff_mime_and_dims(bytes);
    if !is_supported_image_mime(&mime) || mime == "image/gif" || is_animated(&mime, bytes) {
        return None;
    }
    if opts.rules.is_empty() {
        return optimize_with(name, bytes, &mime, opts.max_side, opts.format, opts.jpg_quality);
    }
    let facts = Facts {
        width: w,
        height: h,
        bytes: bytes.len(),
        format: mime.strip_prefix("image/").unwrap_or("").replace("jpeg", "jpg"),
    };
    match first_match(&opts.rules, &facts)? {
        Outcome::Keep => None,
        Outcome::Downscale(px) => optimize_with(name, bytes, &mime, px, FileFormat::Original, 90),
        Outcome::Convert(jpg, q) => {
            let format = if jpg { FileFormat::Jpg } else { FileFormat::Png };
            optimize_with(name, bytes, &mime, u32::MAX, format, q)
        }
    }
}

/// Resize to `max_side` and / or convert to `format`; `None` when nothing would change.
#[cfg(feature = "cpu-export")]
fn optimize_with(
    name: &str,
    bytes: &[u8],
    mime: &str,
    max_side: u32,
    format: crate::export::FileFormat,
    jpg_quality: u8,
) -> Option<(String, Vec<u8>)> {
    use crate::export::{FileFormat, decode_upright_rgba, encode_as_quality};
    let opts = AutoOptimize { max_side, format, jpg_quality, rules: Vec::new() };
    let opts = &opts;
    let own = match mime {
        "image/jpeg" => FileFormat::Jpg,
        "image/bmp" => FileFormat::Bmp,
        _ => FileFormat::Png,
    };
    let convert = match opts.format {
        FileFormat::Original => false,
        f => f.mime() != Some(mime),
    };
    let image = decode_upright_rgba(bytes).ok()?;
    let longest = image.width().max(image.height());
    let resize = longest > opts.max_side;
    if !resize && !convert {
        return None;
    }
    let image = if resize {
        let f = f64::from(opts.max_side) / f64::from(longest);
        let w = ((f64::from(image.width()) * f).round() as u32).max(1);
        let h = ((f64::from(image.height()) * f).round() as u32).max(1);
        image::imageops::resize(&image, w, h, image::imageops::FilterType::Lanczos3)
    } else {
        image
    };
    let target = if convert { opts.format } else { own };
    let out = encode_as_quality(&image, target, opts.jpg_quality).ok()?;
    Some((with_ext(name, target.ext().unwrap_or("png")), out))
}

/// Without the CPU codecs (wasm) nothing is optimized.
#[cfg(not(feature = "cpu-export"))]
pub fn optimize_import(_name: &str, _bytes: &[u8], _opts: &AutoOptimize) -> Option<(String, Vec<u8>)> {
    None
}

/// Compute a Manage images change for the image items `ids` without touching the board.
#[cfg(feature = "cpu-export")]
pub fn plan_manage(core: &Core, op: ManageOp, ids: &[String]) -> Result<ManagePlan> {
    use crate::export::{FileFormat, decode_upright_rgba, encode_as};
    let board = core.board.as_ref().context(tr("No board is open."))?;
    let mut plan = ManagePlan::default();
    let mut done: BTreeMap<(String, Vec<u64>), (String, Vec<u8>)> = BTreeMap::new();
    let mut counted_old = std::collections::BTreeSet::new();
    let mut counted_new = std::collections::BTreeSet::new();
    for id in ids {
        let Some(node) = board.get(id).filter(|n| n.kind == Kind::Image && n.linked_image.is_none()) else { continue };
        let Some(hash) = node.asset.clone() else { continue };
        let asset = core.library.assets.get(&hash);
        if asset.is_some_and(|a| a.animated) {
            continue;
        }
        let crop = node.crop.filter(|c| *c != [0.0, 0.0, 1.0, 1.0]);
        if op == ManageOp::DiscardCrop && crop.is_none() {
            continue;
        }
        let key = (hash.clone(), if op == ManageOp::DiscardCrop { crop.unwrap_or_default().map(f64::to_bits).to_vec() } else { Vec::new() });
        if !done.contains_key(&key) {
            let Some(bytes) = blob(core, &hash) else { continue };
            let sniffed = sniff_mime_and_dims(&bytes).0;
            let mime = file_mime(&sniffed);
            let same = match mime {
                "image/png" => FileFormat::Png,
                "image/jpeg" => FileFormat::Jpg,
                "image/bmp" => FileFormat::Bmp,
                _ => FileFormat::Png,
            };
            let name = asset.map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| node.name.clone());
            let out = match op {
                ManageOp::Convert(format) => {
                    if format == FileFormat::Original || format.mime() == Some(mime) {
                        continue;
                    }
                    Some((with_ext(&name, format.ext().unwrap_or("png")), encode_as(&decode_upright_rgba(&bytes)?, format)?))
                }
                ManageOp::Resize(max) => {
                    let image = decode_upright_rgba(&bytes)?;
                    let longest = image.width().max(image.height());
                    if max == 0 || longest <= max {
                        continue;
                    }
                    let f = f64::from(max) / f64::from(longest);
                    let w = ((f64::from(image.width()) * f).round() as u32).max(1);
                    let h = ((f64::from(image.height()) * f).round() as u32).max(1);
                    let small = image::imageops::resize(&image, w, h, image::imageops::FilterType::Lanczos3);
                    Some((with_ext(&name, same.ext().unwrap_or("png")), encode_as(&small, same)?))
                }
                ManageOp::DiscardCrop => {
                    let c = crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
                    let image = decode_upright_rgba(&bytes)?;
                    let (iw, ih) = (f64::from(image.width()), f64::from(image.height()));
                    let x = (c[0] * iw).round().clamp(0.0, iw - 1.0) as u32;
                    let y = (c[1] * ih).round().clamp(0.0, ih - 1.0) as u32;
                    let w = ((c[2] * iw).round() as u32).clamp(1, image.width() - x);
                    let h = ((c[3] * ih).round() as u32).clamp(1, image.height() - y);
                    let part = image::imageops::crop_imm(&image, x, y, w, h).to_image();
                    Some((with_ext(&name, same.ext().unwrap_or("png")), encode_as(&part, same)?))
                }
            };
            let Some(out) = out else { continue };
            if counted_old.insert(hash.clone()) {
                plan.old_bytes += bytes.len() as u64;
            }
            done.insert(key.clone(), out);
        }
        let (name, bytes) = done[&key].clone();
        if counted_new.insert(key) {
            plan.new_bytes += bytes.len() as u64;
        }
        let mut updated = node.clone();
        if op == ManageOp::DiscardCrop {
            // `width`/`height` already are the visible crop's world size: the bounds stay identical.
            updated.crop = None;
        }
        plan.changes.push((updated, name, bytes));
    }
    Ok(plan)
}

/// Apply a Manage images change in one undo step.
#[cfg(feature = "cpu-export")]
pub fn apply_manage(core: &mut Core, op: ManageOp, ids: &[String]) -> Vec<Effect> {
    let result = (|| -> Result<Vec<Effect>> {
        ensure!(!crate::sync::read_only(core), "{}", tr("View only"));
        let plan = plan_manage(core, op, ids)?;
        if plan.changes.is_empty() {
            return Ok(vec![Effect::Notice(tr("Nothing to change").into_owned()), Effect::View]);
        }
        let mut items = Vec::with_capacity(plan.changes.len());
        for (mut node, name, bytes) in plan.changes {
            let asset = store_blob(core, &name, &bytes)?;
            node.asset = Some(asset.id);
            items.push(node);
        }
        let count = items.len();
        let mut effects = core.commit_board(Command::Put { items });
        effects.push(Effect::Notice(trf(
            "Updated {count} images ({before} → {after}).",
            &[("count", &count.to_string()), ("before", &format_bytes(plan.old_bytes)), ("after", &format_bytes(plan.new_bytes))],
        )));
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string()), Effect::View])
}

/// `Effect::PickFolder` purpose of Relink missing images from a folder (#32).
pub const RELINK_FOLDER_PURPOSE: &str = "relink-folder";

/// Relink from a folder where the platform has a folder picker, else one file at a time.
pub fn start_relink_folder(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !core.caps.folder_picker {
        return relink_missing(core);
    }
    if core.board.is_none() {
        return Vec::new();
    }
    if crate::sync::read_only(core) {
        return vec![Effect::Error(tr("View only").into_owned()), Effect::View];
    }
    if missing_media(core).is_empty() && crate::linked_images::manage::wanted_links(core).is_empty() {
        return vec![Effect::Notice(tr("No missing files").into_owned()), Effect::View];
    }
    vec![Effect::PickFolder { purpose: RELINK_FOLDER_PURPOSE.into() }]
}

/// Most folder entries a relink scan visits, and how deep it goes.
#[cfg(not(target_arch = "wasm32"))]
const RELINK_SCAN_LIMIT: usize = 20_000;
#[cfg(not(target_arch = "wasm32"))]
const RELINK_SCAN_DEPTH: usize = 4;

/// Files under `folder` (bounded walk, no symlinked folders) whose lowercase file name is in `wanted`.
#[cfg(not(target_arch = "wasm32"))]
fn scan_folder(folder: &std::path::Path, wanted: &std::collections::BTreeSet<String>) -> BTreeMap<String, Vec<std::path::PathBuf>> {
    let mut found: BTreeMap<String, Vec<std::path::PathBuf>> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::from([(folder.to_path_buf(), 0usize)]);
    let mut visited = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            visited += 1;
            if visited > RELINK_SCAN_LIMIT {
                return found;
            }
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                if depth < RELINK_SCAN_DEPTH {
                    queue.push_back((path, depth + 1));
                }
            } else if kind.is_file() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if wanted.contains(&name) {
                    found.entry(name).or_default().push(path);
                }
            }
        }
    }
    found
}

/// Relink every missing image found by file name under `folder`; a file whose BLAKE3 equals the lost blob
/// wins over other files of the same name. Each relink keeps the picked file's original bytes.
#[cfg(not(target_arch = "wasm32"))]
pub fn relink_folder(core: &mut Core, folder: &str) -> Vec<Effect> {
    cut!();
    if folder.is_empty() || core.board.is_none() {
        return Vec::new();
    }
    let missing = missing_media(core);
    if missing.is_empty() {
        return vec![Effect::Notice(tr("No missing files").into_owned()), Effect::View];
    }
    let base = |name: &str| name.rsplit(['/', '\\']).next().unwrap_or(name).trim().to_lowercase();
    let wanted = missing.iter().map(|m| base(&m.name)).filter(|n| !n.is_empty()).collect();
    let found = scan_folder(std::path::Path::new(folder), &wanted);
    let mut effects = Vec::new();
    let mut relinked = 0usize;
    for lost in &missing {
        let Some(paths) = found.get(&base(&lost.name)) else { continue };
        let mut best: Option<Vec<u8>> = None;
        for path in paths {
            let small = std::fs::metadata(path).is_ok_and(|m| m.len() <= core.media_limits.max_file_bytes);
            let Some(bytes) = small.then(|| std::fs::read(path).ok()).flatten() else { continue };
            let exact = blake3::hash(&bytes).to_hex().as_str() == lost.hash;
            if exact || best.is_none() {
                best = Some(bytes);
            }
            if exact {
                break;
            }
        }
        let Some(bytes) = best else { continue };
        let result = relink_file(core, &lost.hash, &lost.name, bytes);
        if result.iter().any(|e| matches!(e, Effect::Error(_))) {
            effects.extend(result.into_iter().filter(|e| matches!(e, Effect::Error(_))));
            continue;
        }
        relinked += 1;
        effects.extend(result.into_iter().filter(|e| !matches!(e, Effect::Notice(_) | Effect::View)));
    }
    effects.push(Effect::Notice(trf(
        "Relinked {count} of {total} missing media files.",
        &[("count", &relinked.to_string()), ("total", &missing.len().to_string())],
    )));
    effects.push(Effect::View);
    effects
}

/// Browsers cannot read folders: relink goes one picked file at a time there.
#[cfg(target_arch = "wasm32")]
pub fn relink_folder(_core: &mut Core, _folder: &str) -> Vec<Effect> {
    cut!();
    Vec::new()
}

#[cfg(all(test, feature = "cpu-export"))]
mod v2_tests {
    use super::*;
    use super::tests::{setup, successful};
    use crate::export::FileFormat;

    fn png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn with_image(bytes: Vec<u8>) -> (Core, super::tests::Memory, String) {
        let (mut core, store, _) = setup();
        successful(create(&mut core, "Manage", ""));
        successful(file(&mut core, "add-media", "photo.png", bytes));
        let id = core.selection[0].clone();
        (core, store, id)
    }

    #[test]
    fn discard_crop_keeps_world_bounds_in_one_undo_step() {
        let (mut core, _, id) = with_image(png(20, 10, [9, 9, 9, 255]));
        let mut node = core.board().unwrap().get(&id).unwrap().clone();
        node.crop = Some([0.5, 0.0, 0.5, 1.0]);
        node.width /= 2.0;
        successful(core.commit_board(Command::Put { items: vec![node.clone()] }));
        let old_hash = node.asset.clone().unwrap();

        let plan = plan_manage(&core, ManageOp::DiscardCrop, &[id.clone()]).unwrap();
        assert_eq!(plan.changes.len(), 1);
        successful(apply_manage(&mut core, ManageOp::DiscardCrop, &[id.clone()]));
        let after = core.board().unwrap().get(&id).unwrap().clone();
        assert_eq!((after.crop, after.x, after.y, after.width, after.height), (None, node.x, node.y, node.width, node.height));
        let new_hash = after.asset.clone().unwrap();
        assert_ne!(new_hash, old_hash);
        let (mime, w, h) = sniff_mime_and_dims(&blob(&core, &new_hash).unwrap());
        assert_eq!((mime.as_str(), w, h), ("image/png", 10.0, 10.0));

        let state = core.ui_state(false, false);
        core.dispatch(crate::Event::Run(crate::action::Action::Undo), &state);
        let undone = core.board().unwrap().get(&id).unwrap().clone();
        assert_eq!((undone.asset, undone.crop), (Some(old_hash), node.crop), "one undo restores blob and crop");
    }

    #[test]
    fn resize_and_convert_only_touch_images_that_need_it() {
        let (mut core, _, id) = with_image(png(40, 20, [200, 0, 0, 255]));
        assert!(plan_manage(&core, ManageOp::Resize(64), &[id.clone()]).unwrap().changes.is_empty(), "already small enough");
        assert!(plan_manage(&core, ManageOp::Convert(FileFormat::Png), &[id.clone()]).unwrap().changes.is_empty(), "already PNG");

        successful(apply_manage(&mut core, ManageOp::Resize(10), &[id.clone()]));
        let hash = core.board().unwrap().get(&id).unwrap().asset.clone().unwrap();
        assert_eq!(sniff_mime_and_dims(&blob(&core, &hash).unwrap()), ("image/png".into(), 10.0, 5.0));

        let plan = plan_manage(&core, ManageOp::Convert(FileFormat::Jpg), &[id.clone()]).unwrap();
        assert_eq!(plan.changes[0].1, "photo.jpg");
        assert_eq!(sniff_mime_and_dims(&plan.changes[0].2).0, "image/jpeg");
    }

    fn encoded(w: u32, h: u32, format: image::ImageFormat) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([90, 120, 30, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        match format {
            image::ImageFormat::Jpeg => image::DynamicImage::ImageRgba8(img).to_rgb8().write_to(&mut out, format).unwrap(),
            _ => img.write_to(&mut out, format).unwrap(),
        }
        out.into_inner()
    }

    #[test]
    fn auto_optimize_rules_setting_empty_or_bad_keeps_classic_options() {
        use crate::settings::Value as V;
        let img = png(400, 200, [10, 20, 30, 255]);
        for json in [None, Some(""), Some("[]"), Some("{broken"), Some("[{\"field\":\"zzz\"}]")] {
            let (mut core, _, _) = setup();
            core.settings.set("autoOptimizeImages", V::Bool(true)).unwrap();
            core.settings.set("autoOptimizeMaxSize", V::Int(256)).unwrap();
            if let Some(j) = json {
                core.settings.set("autoOptimizeRules", V::Text(j.into())).unwrap();
            }
            let o = AutoOptimize::from_core(&core).unwrap();
            assert!(o.rules.is_empty(), "{json:?}");
            let (_, out) = optimize_import("a.png", &img, &o).unwrap();
            assert_eq!(sniff_mime_and_dims(&out).1, 256.0, "{json:?}");
        }
        let (mut core, _, _) = setup();
        core.settings.set("autoOptimizeImages", V::Bool(true)).unwrap();
        let rules = r#"[{"field":"width","op":"gt","value":"100","action":"downscale","px":64}]"#;
        core.settings.set("autoOptimizeRules", V::Text(rules.into())).unwrap();
        let o = AutoOptimize::from_core(&core).unwrap();
        let (_, out) = optimize_import("a.png", &img, &o).unwrap();
        assert_eq!(sniff_mime_and_dims(&out).1, 64.0);
    }

    #[test]
    fn auto_optimize_resizes_converts_and_leaves_the_rest() {
        let opts = |max_side, format| AutoOptimize { max_side, format, jpg_quality: 80, rules: Vec::new() };
        let big = png(400, 200, [10, 20, 30, 255]);
        let small_jpg = encoded(40, 20, image::ImageFormat::Jpeg);
        let gif = encoded(400, 200, image::ImageFormat::Gif);
        let dims = |b: &[u8]| sniff_mime_and_dims(b);

        let (name, out) = optimize_import("big.png", &big, &opts(256, FileFormat::Original)).unwrap();
        assert_eq!((name.as_str(), dims(&out)), ("big.png", ("image/png".into(), 256.0, 128.0)));
        let (name, out) = optimize_import("big.png", &big, &opts(256, FileFormat::Jpg)).unwrap();
        assert_eq!((name.as_str(), dims(&out)), ("big.jpg", ("image/jpeg".into(), 256.0, 128.0)));
        // Within the limit and already in the target format: untouched. Never upscaled.
        assert!(optimize_import("a.png", &png(40, 20, [1, 2, 3, 255]), &opts(256, FileFormat::Png)).is_none());
        assert!(optimize_import("a.jpg", &small_jpg, &opts(256, FileFormat::Original)).is_none());
        assert!(optimize_import("a.jpg", &small_jpg, &opts(256, FileFormat::Jpg)).is_none());
        // Only a format difference converts a small image, without changing its size.
        let (_, out) = optimize_import("a.jpg", &small_jpg, &opts(256, FileFormat::Png)).unwrap();
        assert_eq!(dims(&out), ("image/png".into(), 40.0, 20.0));
        // GIFs are never touched, even when oversized or a different format is requested.
        assert!(optimize_import("a.gif", &gif, &opts(256, FileFormat::Jpg)).is_none());
    }

    #[test]
    fn auto_optimize_applies_to_file_imports_only_when_enabled() {
        let big = png(400, 200, [10, 20, 30, 255]);
        let seed = png(4, 4, [1, 2, 3, 255]);
        let import = |on: bool| {
            let (mut core, _, _) = with_image(seed.clone());
            assert!(AutoOptimize::from_core(&core).is_none(), "default off");
            if on {
                for (k, v) in [
                    ("autoOptimizeImages", crate::settings::Value::Bool(true)),
                    ("autoOptimizeMaxSize", crate::settings::Value::Int(256)),
                    ("autoOptimizeFormat", crate::settings::Value::Text("jpg".into())),
                    ("autoOptimizeJpgQuality", crate::settings::Value::Int(70)),
                ] {
                    core.settings.set(k, v).unwrap();
                }
                let o = AutoOptimize::from_core(&core).unwrap();
                assert_eq!((o.max_side, o.format, o.jpg_quality), (256, FileFormat::Jpg, 70));
            }
            core.dispatch(Event::File { purpose: "add-media".into(), name: "big.png".into(), bytes: big.clone() }, &Default::default());
            let seed_hash = blake3::hash(&seed).to_hex().to_string();
            let hash = core.board().unwrap().items().iter().filter_map(|n| n.asset.clone()).find(|h| *h != seed_hash).unwrap();
            blob(&core, &hash).unwrap()
        };
        assert_eq!(import(false), big, "off: bytes identical");
        assert_eq!(sniff_mime_and_dims(&import(true)), ("image/jpeg".into(), 256.0, 128.0));
    }

    #[test]
    fn relink_folder_finds_files_by_name_and_prefers_the_exact_hash() {
        let original = png(6, 6, [1, 2, 3, 255]);
        let (mut core, store, id) = with_image(original.clone());
        let hash = core.board().unwrap().get(&id).unwrap().asset.clone().unwrap();
        crate::Store::remove(&store, &blob_path(core.board_id.as_deref(), &hash).unwrap()).unwrap();
        assert_eq!(missing_media(&core).len(), 1);

        let dir = std::env::temp_dir().join(format!("miref-relink-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/PHOTO.png"), png(3, 3, [0, 0, 0, 255])).unwrap();
        std::fs::write(dir.join("a/b/photo.png"), &original).unwrap();
        let effects = relink_folder(&mut core, dir.to_str().unwrap());
        std::fs::remove_dir_all(&dir).ok();
        assert!(effects.iter().any(|e| matches!(e, Effect::Notice(m) if m == "Relinked 1 of 1 missing media files.")), "{effects:?}");
        assert!(missing_media(&core).is_empty());
        assert_eq!(core.board().unwrap().get(&id).unwrap().asset.as_deref(), Some(hash.as_str()), "the exact file wins");
    }

    #[test]
    fn periodic_save_fires_after_the_interval_only_with_edits_and_warns_once() {
        let (mut core, _, id) = with_image(png(4, 4, [5, 5, 5, 255]));
        mark_scene_saved(&mut core);
        assert!(tick_periodic_save(&mut core, 0).is_empty(), "off by default");
        core.settings.set("periodicSave", crate::settings::Value::Bool(true)).unwrap();
        core.settings.set("periodicSaveMinutes", crate::settings::Value::Int(1)).unwrap();
        assert!(tick_periodic_save(&mut core, 1_000).is_empty(), "the first tick starts the clock");
        assert!(tick_periodic_save(&mut core, 61_000).is_empty(), "no edits, no save");

        let mut node = core.board().unwrap().get(&id).unwrap().clone();
        node.crop_shape = ref_editor::CropShape::Ellipse;
        successful(core.commit_board(Command::Put { items: vec![node] }));
        assert!(tick_periodic_save(&mut core, 90_000).is_empty(), "inside the interval");
        let effects = tick_periodic_save(&mut core, 121_000);
        assert!(matches!(effects.as_slice(), [Effect::Notice(_), Effect::SaveExternalPur]), "{effects:?}");
        assert!(scene_dirty(&core), "stays dirty until the write finishes on disk");

        // A failed periodic write reports the error, leaves the scene dirty, and retries on the next interval.
        let failed = crate::panels::unsaved_prompt::on_saved(&mut core, None, Some("disk full".into()));
        assert!(matches!(failed.as_slice(), [Effect::Error(_), Effect::View]), "{failed:?}");
        assert!(scene_dirty(&core), "failed write must keep the scene dirty");
        assert_eq!(tick_periodic_save(&mut core, 181_000), vec![Effect::SaveExternalPur], "retries and warns only once");
        assert!(scene_dirty(&core), "still dirty before retry completes");

        // A successful periodic write clears dirty without emitting CloseTab.
        let mark = scene_save_mark(&core);
        let ok = crate::panels::unsaved_prompt::on_saved(&mut core, mark, None);
        assert_eq!(ok, vec![Effect::View]);
        assert!(!scene_dirty(&core), "clean only after successful write");
        assert!(tick_periodic_save(&mut core, 241_000).is_empty(), "no further edits, no save");

        let node = core.board().unwrap().get(&id).unwrap().clone();
        successful(core.commit_board(Command::Put { items: vec![Node { x: node.x + 1.0, ..node }] }));
        assert_eq!(tick_periodic_save(&mut core, 301_000), vec![Effect::SaveExternalPur], "new edit saves again");
        let mark2 = scene_save_mark(&core);
        assert_eq!(crate::panels::unsaved_prompt::on_saved(&mut core, mark2, None), vec![Effect::View]);
        assert!(!scene_dirty(&core));
    }

    #[test]
    fn recent_files_count_bounds_unpinned_recents() {
        let (mut core, _, _) = setup();
        core.settings.set("recentFilesCount", crate::settings::Value::Int(2)).unwrap();
        for title in ["A", "B", "C"] {
            successful(create(&mut core, title, ""));
        }
        assert_eq!(recent_files(&core).iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["C", "B"]);
        assert_eq!(recents(&core).len(), 3, "the stored list still feeds Home");
    }

    #[test]
    fn legacy_pur_copy_warns_about_png_conversion() {
        assert!(!legacy_converts(&png(2, 2, [0, 0, 0, 255]), false));
        assert!(legacy_converts(&png(2, 2, [0, 0, 0, 255]), true), "grayscale is baked in");
        let (mut core, _, _) = with_image(png(4, 4, [5, 5, 5, 255]));
        let jpeg = crate::export::encode_as(&image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255])), FileFormat::Jpg).unwrap();
        successful(file(&mut core, "add-media", "photo.jpg", jpeg));
        let effects = export_pur_legacy(&mut core);
        let Some(Effect::SaveFile { name, bytes }) = effects.first() else { panic!("{effects:?}") };
        assert_eq!(name, "Manage.pur");
        assert!(ref_pur::read_bytes(bytes).is_ok_and(|b| b.images.len() == 2));
        assert!(effects.iter().any(|e| matches!(e, Effect::Notice(m) if m.starts_with("1 image was converted to PNG"))), "{effects:?}");
    }

    #[test]
    fn pur_export_embeds_a_scene_thumbnail_unless_turned_off() {
        let (mut core, _, _) = with_image(png(16, 8, [200, 40, 40, 255]));
        let bytes = |core: &mut Core| match export_pur(core).into_iter().next() {
            Some(Effect::SaveFile { bytes, .. }) => bytes,
            other => panic!("{other:?}"),
        };
        let with = bytes(&mut core);
        assert!(ref_pur::extract_thumbnail_bytes(&with).is_some_and(|t| image::load_from_memory(&t).is_ok()));
        core.settings.set("generateSceneThumbnails", crate::settings::Value::Bool(false)).unwrap();
        assert!(ref_pur::extract_thumbnail_bytes(&bytes(&mut core)).is_none());
    }

    #[test]
    fn duplicate_board_and_pur_mir_round_trip_preserve_comments_doc_threads() {
        let (mut core, _, _) = with_image(png(8, 8, [40, 120, 200, 255]));
        let board_id = core.board_id.clone().unwrap();
        let item_id = core.board.as_ref().unwrap().items()[0].id.clone();

        // Post both an item comment and a board-level comment (stored in CommentsDoc, not Node.comment).
        core.dispatch(
            Event::Ui(crate::ui::Panel::Comments, format!("comments:text:{item_id}"), crate::ui::Value::Text("Item feedback".into())),
            &Default::default(),
        );
        core.dispatch(
            Event::Ui(crate::ui::Panel::Comments, "comments:text:@board".into(), crate::ui::Value::Text("Board feedback".into())),
            &Default::default(),
        );
        assert!(core.store.exists(&format!("boards/{board_id}/comments.loro")));
        assert!(core.board.as_ref().unwrap().get(&item_id).unwrap().comment.is_empty());

        // 1. duplicate_board clones CommentsDoc with `meta.board = new_id` and preserves both threads.
        let dup_fx = duplicate_board(&mut core, &board_id);
        assert!(!dup_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{dup_fx:?}");
        let copy_id = list(&core).into_iter().find(|s| s.id != board_id).unwrap().id;
        let dup_bytes = core.store.read(&format!("boards/{copy_id}/comments.loro")).expect("duplicated comments.loro");
        let dup_doc = CommentsDoc::from_snapshot(&dup_bytes, Some(&copy_id), None).unwrap();
        assert_eq!(dup_doc.effective_thread(&item_id, "").entries[0].text, "Item feedback");
        assert_eq!(dup_doc.effective_thread(BOARD_TARGET, "").entries[0].text, "Board feedback");

        // 2. .pur export -> re-import into a fresh core migrates both item and board comments into CommentsDoc.
        let pur_bytes = export_pur(&mut core)
            .into_iter()
            .find_map(|e| match e { Effect::SaveFile { bytes, .. } => Some(bytes), _ => None })
            .expect("expected .pur export");
        let (mut pur_core, _, _) = setup();
        // `Event::File` returns an `OpenIntent` for the shell when tabs are on; open it here directly.
        let fx = file(&mut pur_core, "import", "Exported.pur", pur_bytes);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert_eq!(pur_core.board.as_ref().unwrap().items().len(), 1, "carrier note must be stripped");
        let imported_item_id = pur_core.board.as_ref().unwrap().items()[0].id.clone();
        let pur_thread = crate::panels::comments::effective_thread(&pur_core, &imported_item_id).unwrap();
        assert_eq!(pur_thread.entries[0].text, "Item feedback");
        let pur_board_thread = crate::panels::comments::effective_thread(&pur_core, BOARD_TARGET).unwrap();
        assert_eq!(pur_board_thread.entries[0].text, "Board feedback");
        let pur_board_id = pur_core.board_id.clone().unwrap();
        assert!(pur_core.store.exists(&format!("boards/{pur_board_id}/comments.loro")));

        // 3. .mir export (via Action::SaveBoardFile) -> re-import into a fresh core preserves both board & item comments.
        let state = core.ui_state(false, false);
        let mir_bytes = core
            .dispatch(Event::Run(crate::action::Action::SaveBoardFile), &state)
            .into_iter()
            .find_map(|e| match e { Effect::SaveFile { name, bytes } if name.ends_with(".mir") => Some(bytes), _ => None })
            .expect("expected .mir SaveFile");
        let (mut mir_core, _, _) = setup();
        // `Event::File` returns an `OpenIntent` for the shell when tabs are on; open it here directly.
        let fx = file(&mut mir_core, "import", "Exported.mir", mir_bytes);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert_eq!(
            crate::panels::comments::effective_thread(&mir_core, &item_id).unwrap().entries[0].text,
            "Item feedback"
        );
        assert_eq!(
            crate::panels::comments::effective_thread(&mir_core, BOARD_TARGET).unwrap().entries[0].text,
            "Board feedback"
        );
        let mir_board_id = mir_core.board_id.clone().unwrap();
        assert!(mir_core.store.exists(&format!("boards/{mir_board_id}/comments.loro")));

        // 4. Layers panel comment status icon reflects CommentsDoc even when Node.comment is empty.
        core.dialog = Some(crate::ui::Panel::Layers);
        let layers_tree = crate::panels::layers::build(&core).unwrap();
        assert!(layers_tree.find(&format!("layers:status:comment:{item_id}")).is_some());
    }

    #[test]
    fn duplicate_board_rekeys_links_json_and_keeps_inert_descriptors_inert() {
        let (mut core, store, _) = setup();
        core.caps.media_bytes = true;
        core.caps.folder_picker = true;
        successful(create(&mut core, "LinksDup", ""));
        let board_id = core.board_id.clone().unwrap();
        core.settings.set(crate::linked_images::SETTING_KEY, crate::settings::Value::Text("link".into())).unwrap();

        let dir = std::env::temp_dir().join(format!("miref-dup-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src_bytes = png(10, 10, [10, 120, 220, 255]);
        let src_path = dir.join("ref.png");
        std::fs::write(&src_path, &src_bytes).unwrap();
        let fx = crate::linked_images::import::start_import(
            &mut core,
            vec![crate::linked_images::ImportInput { index: 0, path: src_path.clone(), name: "ref.png".into() }],
            None,
        ).unwrap();
        let job = fx.into_iter().find_map(|e| match e { Effect::ImportLinkedImages(j) => Some(j), _ => None }).unwrap();
        let done = crate::linked_images::import::prepare_links_job(&job, || false, || ()).unwrap();
        successful(crate::linked_images::on_event_imported(&mut core, done));

        let item_id = core.selection()[0].clone();
        let linked = core.board().unwrap().get(&item_id).unwrap().clone();
        let old_b = linked.linked_image.as_ref().unwrap().binding.clone();
        let orig_h = linked.asset.clone().unwrap();
        let prev_p = linked.linked_image.as_ref().unwrap().preview.clone();

        // Add an inert linked item with no links.json entry.
        let mut inert = linked.clone();
        inert.id = "inert-item".into();
        inert.linked_image.as_mut().unwrap().binding = "1111111111111111-0".into();
        successful(core.commit_board(Command::Put { items: vec![inert] }));
        successful(save(&mut core));

        let dup_fx = duplicate_board(&mut core, &board_id);
        assert!(!dup_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{dup_fx:?}");
        let copy_id = list(&core).into_iter().find(|s| s.id != board_id).unwrap().id;
        let snap = crate::Store::read(&store, &format!("boards/{copy_id}/doc.loro")).unwrap();
        let copied_view = Editor::from_snapshot(&snap).unwrap().view().unwrap();
        let copied_linked = copied_view.items.iter().find(|n| n.id == item_id).unwrap();
        let new_b = copied_linked.linked_image.as_ref().unwrap().binding.clone();
        assert_ne!(new_b, old_b, "binding must be re-keyed on duplicate");

        let (dst_links, dst_state) = crate::linked_images::read_links(&store, &copy_id);
        assert_eq!(dst_state, crate::linked_images::LinksState::Ok);
        assert_eq!(dst_links.links.len(), 1, "only authorized local link entry copied");
        let entry = &dst_links.links[&new_b];
        assert_eq!(entry.item, item_id);
        assert_eq!(entry.asset, orig_h);
        assert_eq!(entry.preview, prev_p);
        assert_eq!(entry.path.to_path().unwrap(), src_path);
        assert!(crate::Store::read(&store, &blob_path(Some(&copy_id), &orig_h).unwrap()).is_none(), "no H blob copied");
        assert!(crate::Store::read(&store, &blob_path(Some(&copy_id), &prev_p).unwrap()).is_some(), "P blob copied");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_media_and_plan_manage_exclude_linked_items_and_shortcut_uses_folder_repair() {
        let (mut core, store, _) = setup();
        core.caps.media_bytes = true;
        core.caps.folder_picker = true;
        successful(create(&mut core, "Guards", ""));
        let board_id = core.board_id.clone().unwrap();
        let bytes = png(32, 32, [90, 40, 20, 255]);
        successful(file(&mut core, "add-media", "twin.png", bytes.clone()));
        let twin_id = core.selection()[0].clone();

        // Also add a linked copy of the exact same bytes.
        core.settings.set(crate::linked_images::SETTING_KEY, crate::settings::Value::Text("link".into())).unwrap();
        let dir = std::env::temp_dir().join(format!("miref-guard-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src_path = dir.join("twin.png");
        std::fs::write(&src_path, &bytes).unwrap();
        let fx = crate::linked_images::import::start_import(
            &mut core,
            vec![crate::linked_images::ImportInput { index: 0, path: src_path.clone(), name: "twin.png".into() }],
            None,
        ).unwrap();
        let job = fx.into_iter().find_map(|e| match e { Effect::ImportLinkedImages(j) => Some(j), _ => None }).unwrap();
        let done = crate::linked_images::import::prepare_links_job(&job, || false, || ()).unwrap();
        successful(crate::linked_images::on_event_imported(&mut core, done));
        let linked_id = core.selection()[0].clone();
        let h = core.board().unwrap().get(&linked_id).unwrap().asset.clone().unwrap();

        // plan_manage skips linked items even when an embedded twin supplies H.
        let plan = plan_manage(&core, ManageOp::Resize(16), &[linked_id.clone()]).unwrap();
        assert!(plan.changes.is_empty(), "linked item must require Embed first");
        let plan_emb = plan_manage(&core, ManageOp::Resize(16), &[twin_id.clone()]).unwrap();
        assert_eq!(plan_emb.changes.len(), 1);

        // Removing H blob marks the embedded twin missing, never the healthy linked item.
        crate::Store::remove(&store, &blob_path(Some(&board_id), &h).unwrap()).unwrap();
        let missing = missing_media(&core);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].items, vec![twin_id]);

        // ⌥⇧⌘R (Action::RelinkMissingImages) routes through start_relink_folder.
        let state = core.ui_state(false, false);
        let fx = core.dispatch(Event::Run(crate::action::Action::RelinkMissingImages), &state);
        assert!(matches!(fx.as_slice(), [Effect::PickFolder { purpose }] if purpose == RELINK_FOLDER_PURPOSE), "{fx:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_edits_survive_failed_save_replay_on_reopen_and_clear_on_confirm() {
        let (mut core, store, _now) = setup();
        let id = "pend-board";
        let initial = Board::from_items("Initial", vec![], 1).unwrap();
        persist_snapshot(&core, id, "Initial", &initial.snapshot().unwrap()).unwrap();
        let _ = open(&mut core, id);
        assert!(!core.store.exists(&pending_edits_path(id)));

        // Make an edit and record pending updates without committing doc.loro.
        core.board.as_mut().unwrap().commit(Command::Rename { title: "Edited 1".into() }).unwrap();
        core.library.dirty = true;
        record_pending_edits(&core, id);
        assert!(core.store.exists(&pending_edits_path(id)));

        // Simulated failed doc.loro write leaves pending.loro intact.
        store.fail.set(true);
        let fx = save(&mut core);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(core.store.exists(&pending_edits_path(id)));
        store.fail.set(false);

        // Reopen into a fresh core: pending.loro replays and stays until a confirmed save or ack.
        let (mut reopened, _, _) = setup();
        reopened.store = Box::new(store.clone());
        let _ = open(&mut reopened, id);
        assert_eq!(reopened.board.as_ref().unwrap().title(), "Edited 1");
        assert!(reopened.library.dirty);
        assert!(reopened.store.exists(&pending_edits_path(id)));

        // A second edit while pending exists: an ack covering only the first edit must NOT clear it.
        let v1 = reopened.board.as_ref().unwrap().version();
        reopened.board.as_mut().unwrap().commit(Command::Rename { title: "Edited 2".into() }).unwrap();
        record_pending_edits(&reopened, id);
        clear_pending_edits_if_covered(&reopened, id, &v1);
        assert!(reopened.store.exists(&pending_edits_path(id)));

        // A confirmed save covering the latest edits clears pending.loro.
        save_result(&mut reopened).unwrap();
        assert!(!reopened.store.exists(&pending_edits_path(id)));
        assert!(!reopened.library.dirty);

        // Confirm keeper-ack clearing directly when covered.
        reopened.board.as_mut().unwrap().commit(Command::Rename { title: "Edited 3".into() }).unwrap();
        record_pending_edits(&reopened, id);
        assert!(reopened.store.exists(&pending_edits_path(id)));
        let v3 = reopened.board.as_ref().unwrap().version();
        clear_pending_edits_if_covered(&reopened, id, &v3);
        assert!(!reopened.store.exists(&pending_edits_path(id)));
    }
}
