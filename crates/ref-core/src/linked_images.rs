//! Linked images: a board item can keep only a preview in the board and read its original from a
//! file on this device (design: `docs/plans/2026-12-20-linked-images.md`).
//!
//! `Node.asset` stays the original bytes' hash H. The optional `linkedImage` descriptor
//! `{forAsset: H, preview: P, binding: B}` marks the item as linked; B is a random id, never a
//! path. This device's paths live in `boards/<id>/links.json` ([`LinksFile`]), beside the live
//! document and out of `.mir`, exports, sync and Loro. This module owns the model every later task
//! builds on: the record file, the status check, `require_original`, `embed_items`, the retention
//! sets for cleanup/history/versions, the default-storage gate and all job, result and string
//! types. `import`, `display`, `manage` and `carry` hold the per-task handlers.

use crate::i18n::trf;
use crate::{Core, Effect, Store};
use anyhow::{Context, Result, ensure};
use ref_editor::{Command, LinkedImage, Node, valid_hash};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Wave 2 import: pick/drop routing, preview preparation, placement.
pub mod import;
/// Wave 2 display: status application, hierarchy rows, canvas fallbacks.
pub mod display;
/// Wave 3 Manage Images: Embed ↔ Link conversion and folder repair.
pub mod manage;
/// Wave 3 carry: exports, transfers, sharing and Keeper preflight.
pub mod carry;

/// Version of `links.json` this build writes and reads.
pub const LINKS_VERSION: u32 = 1;
/// Settings key of the default storage choice (`embed` | `link`).
pub const SETTING_KEY: &str = "images.defaultStorage";
/// `Effect::PickFile` purpose for "Link a file…" (Manage Images, single image).
pub const PICK_FILE_PURPOSE: &str = "link-file";
/// `Effect::PickFolder` purpose for "Link from folder…" and repair.
pub const PICK_FOLDER_PURPOSE: &str = "link-folder";

/// Every user-visible string of the feature, declared once so `scripts/i18n_missing.py` sees them
/// and all nine locale files carry them. `{name}`, `{count}` … are `trf` placeholders.
pub mod text {
    use crate::i18n::tr_key;
    /// Settings row label.
    pub const SETTING_LABEL: &str = tr_key("Store new images");
    /// Settings choice label (embedding has existed before).
    pub const CHOICE_LINK: &str = tr_key("Use the file on disk");
    pub const CHOICE_COPY: &str = tr_key("Keep a copy in the board");
    /// Help under the setting.
    pub const SETTING_HELP: &str = tr_key(
        "Shared boards keep a copy.",
    );
    /// Manage Images row: the original is inside the board.
    pub const ROW_EMBEDDED: &str = tr_key("In board");
    /// Manage Images row: the original is a file on this device.
    pub const ROW_LINKED: &str = tr_key("On disk");
    /// Manage Images row: only the preview is here.
    pub const ROW_PREVIEW_ONLY: &str = tr_key("Preview only");
    /// Status: source file not found.
    pub const STATUS_MISSING: &str = tr_key("File missing");
    /// Status: source file has different content.
    pub const STATUS_CHANGED: &str = tr_key("File changed");
    /// Status: the check is running.
    pub const STATUS_CHECKING: &str = tr_key("Checking…");
    /// Canvas badge: the source is missing.
    pub const BADGE_MISSING: &str = tr_key("File missing");
    /// Canvas badge: the source changed.
    pub const BADGE_CHANGED: &str = tr_key("File changed");
    /// Item error: source missing.
    pub const ERR_MISSING: &str = tr_key("File missing: {name}");
    /// Item error: source has other bytes.
    pub const ERR_CHANGED: &str = tr_key("File changed: {name}");
    /// Item error: source over the size limit.
    pub const ERR_TOO_LARGE: &str = tr_key("File too large: {name}");
    /// Item error: source is not a regular file.
    pub const ERR_NOT_REGULAR: &str = tr_key("Not a file: {name}");
    /// Item error: source cannot be read.
    pub const ERR_UNREADABLE: &str = tr_key("Can't read {name}");
    /// Item error: no entry for this binding on this device.
    pub const ERR_NO_LINK: &str = tr_key("File not found: {name}");
    /// Import error with the Embed way out.
    pub const ERR_NOT_LINKED: &str = tr_key("Keep a copy of {name} in the board.");
    /// Link refused on a shared board.
    pub const ERR_SHARED: &str = tr_key("Shared boards keep a copy.");
    /// Link refused where there is no local file access.
    pub const ERR_UNAVAILABLE: &str = tr_key("Keep a copy in the board");
    /// Confirm Embed → Link, one image (L1: space is not freed at once).
    pub const CONFIRM_LINK_ONE: &str = tr_key(
        "Use the file on disk for {count} image?",
    );
    /// Confirm Embed → Link, several images.
    pub const CONFIRM_LINK_MANY: &str = tr_key(
        "Use files on disk for {count} images?",
    );
    /// Confirm Link → Embed, one image.
    pub const CONFIRM_EMBED_ONE: &str = tr_key("Keep a copy of {count} image in the board?");
    /// Confirm Link → Embed, several images.
    pub const CONFIRM_EMBED_MANY: &str = tr_key("Keep copies of {count} images in the board?");
    /// Notice after linking, one image.
    pub const DONE_LINKED_ONE: &str = tr_key("Using {count} file");
    /// Notice after linking, several images.
    pub const DONE_LINKED_MANY: &str = tr_key("Using {count} files");
    /// Notice after embedding, one image.
    pub const DONE_EMBEDDED_ONE: &str = tr_key("Copied {count} image");
    /// Notice after embedding, several images.
    pub const DONE_EMBEDDED_MANY: &str = tr_key("Copied {count} images");
    /// Sharing refused until the listed links are fixed.
    pub const SHARE_REFUSED: &str = tr_key(
        "Find these files to share: {names}",
    );
    /// Repair summary.
    pub const REPAIR_RESULT: &str = tr_key("Found {fixed}, skipped {skipped}, failed {failed}");
    /// Ask before accepting a same-name file with other contents.
    pub const CHANGED_CANDIDATE: &str = tr_key(
        "Use the changed file for {name}?",
    );
}

// ---------------------------------------------------------------------------------------------
// Setting and gate
// ---------------------------------------------------------------------------------------------

/// Where new local files go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// The original is copied into the board (factory default).
    Embed,
    /// The board keeps a preview and reads the original from its file.
    Link,
}

/// This device's default for new files. A missing or invalid value means Embed.
pub fn default_storage(core: &Core) -> Storage {
    match core.settings.get(SETTING_KEY) {
        Some(crate::settings::Value::Text(choice)) if choice == "link" => Storage::Link,
        _ => Storage::Embed,
    }
}

/// Whether this shell can read local files for links: a native library with media bytes and pickers.
pub fn native_supported(core: &Core) -> bool {
    !cfg!(target_arch = "wasm32") && core.caps.library && core.caps.media_bytes && core.caps.folder_picker
}

/// A hosted board can still be private when the access record only admits the owner's devices.
pub fn is_shared(core: &Core, board: &str) -> bool {
    use crate::access::{self, Role};
    if !crate::library::valid_id(board) || access::join_link(core, board).is_some() {
        return true;
    }
    let Some(record) = access::record(core, board) else {
        return core.sync.sessions.contains_key(board)
            || crate::keep::holds(core, board)
            || core.store.exists(&format!("access/{board}.json"));
    };
    let me = core.device.node_id();
    let body = record.body;
    !matches!(&body.members[..], [owner] if owner.role == Role::Owner && owner.nodes.contains(&me))
        || !body.pending_owner.is_empty()
        || !body.links.is_empty()
        || !body.guests.is_empty()
        || !body.domains.is_empty()
}

/// The one gate for link mode: native, an open editable library board, not shared. Handlers and
/// actions check this; the setting alone never enables Link.
pub fn link_allowed(core: &Core, board: &str) -> bool {
    native_supported(core)
        && core.board_id.as_deref() == Some(board)
        && core.board.is_some()
        && core.library.locked_by.is_none()
        && core.caps.edit
        && !crate::sync::read_only(core)
        && !is_shared(core, board)
}

/// Storage for one import batch: Link only when the setting says so and the gate allows it.
pub fn storage_for_import(core: &Core) -> Storage {
    match core.board_id.as_deref() {
        Some(board) if default_storage(core) == Storage::Link && link_allowed(core, board) => Storage::Link,
        _ => Storage::Embed,
    }
}

// ---------------------------------------------------------------------------------------------
// links.json
// ---------------------------------------------------------------------------------------------

/// A path stored without loss: a plain string when valid UTF-8, otherwise base64 of the OS bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StoredPath {
    /// Valid UTF-8.
    Text(String),
    /// Raw bytes: `enc` is `unix` (OS bytes) or `utf16` (Windows wide chars, little endian).
    Bytes {
        /// `unix` or `utf16`.
        enc: String,
        /// Standard base64.
        b64: String,
    },
}

impl StoredPath {
    /// Store `path` losslessly.
    pub fn from_path(path: &Path) -> Self {
        if let Some(text) = path.to_str() {
            return Self::Text(text.to_owned());
        }
        Self::raw(path)
    }
    #[cfg(unix)]
    fn raw(path: &Path) -> Self {
        use base64::Engine as _;
        use std::os::unix::ffi::OsStrExt;
        Self::Bytes {
            enc: "unix".into(),
            b64: base64::engine::general_purpose::STANDARD.encode(path.as_os_str().as_bytes()),
        }
    }
    #[cfg(windows)]
    fn raw(path: &Path) -> Self {
        use base64::Engine as _;
        use std::os::windows::ffi::OsStrExt;
        let bytes: Vec<u8> = path.as_os_str().encode_wide().flat_map(u16::to_le_bytes).collect();
        Self::Bytes { enc: "utf16".into(), b64: base64::engine::general_purpose::STANDARD.encode(bytes) }
    }
    #[cfg(not(any(unix, windows)))]
    fn raw(path: &Path) -> Self {
        Self::Text(path.to_string_lossy().into_owned())
    }
    /// The path again, `None` when the bytes belong to another OS or are malformed.
    pub fn to_path(&self) -> Option<PathBuf> {
        match self {
            Self::Text(text) => Some(PathBuf::from(text)),
            Self::Bytes { enc, b64 } => Self::decode(enc, b64),
        }
    }
    #[cfg(unix)]
    fn decode(enc: &str, b64: &str) -> Option<PathBuf> {
        use base64::Engine as _;
        use std::os::unix::ffi::OsStringExt;
        if enc != "unix" {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(windows)]
    fn decode(enc: &str, b64: &str) -> Option<PathBuf> {
        use base64::Engine as _;
        use std::os::windows::ffi::OsStringExt;
        if enc != "utf16" {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
        if bytes.len() % 2 != 0 {
            return None;
        }
        let wide: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        Some(PathBuf::from(std::ffi::OsString::from_wide(&wide)))
    }
    #[cfg(not(any(unix, windows)))]
    fn decode(_enc: &str, _b64: &str) -> Option<PathBuf> {
        None
    }
}

/// One link of this device: the item it was made for and where its original lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkEntry {
    /// Board item the binding was created for.
    pub item: String,
    /// H, the original bytes' hash.
    pub asset: String,
    /// P, the preview's hash.
    pub preview: String,
    /// Original file name (basename only).
    pub name: String,
    /// Absolute path of the original on this device.
    pub path: StoredPath,
    /// Size of the original in bytes when linked.
    pub size: u64,
    /// Modification time (ms since the Unix epoch) when linked.
    pub mtime: i64,
}

impl LinkEntry {
    fn valid(&self, binding: &str) -> bool {
        ref_editor::valid_binding(binding)
            && ref_editor::valid_id(&self.item)
            && valid_hash(&self.asset)
            && valid_hash(&self.preview)
            && self.path.to_path().is_some_and(|path| {
                path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0)
            })
    }
}

/// `boards/<id>/links.json`: binding id → entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinksFile {
    /// Always [`LINKS_VERSION`] when written.
    pub version: u32,
    /// Entries by binding id B.
    pub links: BTreeMap<String, LinkEntry>,
}

impl LinksFile {
    fn valid(&self) -> bool {
        self.version == LINKS_VERSION && self.links.iter().all(|(binding, entry)| entry.valid(binding))
    }

    fn entry_for(&self, item: &str, link: &LinkedImage) -> Option<&LinkEntry> {
        self.links.get(&link.binding)
            .filter(|entry| entry.item == item && entry.asset == link.for_asset && entry.preview == link.preview)
    }

    fn entry_for_node(&self, node: &Node) -> Option<&LinkEntry> {
        let link = node.linked_image.as_ref()?;
        (node.asset.as_deref() == Some(&link.for_asset)).then_some(())?;
        self.entry_for(&node.id, link)
    }
}

impl Default for LinksFile {
    fn default() -> Self {
        Self { version: LINKS_VERSION, links: BTreeMap::new() }
    }
}

/// How `links.json` read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinksState {
    /// No file: the board has never linked here.
    Absent,
    /// Read fine.
    Ok,
    /// Corrupt, unknown version or malformed entry: items show Missing until the next link replaces it.
    Unreadable,
}

/// Store name of a board's link record.
pub fn links_path(board_id: &str) -> String {
    format!("boards/{board_id}/links.json")
}

/// Read a board's `links.json`. Never fails: a bad file reads as an empty set flagged Unreadable.
pub fn read_links(store: &dyn Store, board_id: &str) -> (LinksFile, LinksState) {
    let Some(bytes) = store.read(&links_path(board_id)) else { return (LinksFile::default(), LinksState::Absent) };
    match serde_json::from_slice::<LinksFile>(&bytes) {
        Ok(file) if file.valid() => (file, LinksState::Ok),
        _ => (LinksFile::default(), LinksState::Unreadable),
    }
}

/// Write the whole file atomically through the store.
pub fn write_links(store: &dyn Store, board_id: &str, file: &LinksFile) -> Result<()> {
    ensure!(crate::library::valid_id(board_id) && file.valid(), "Invalid links file");
    store.write(&links_path(board_id), &serde_json::to_vec(file)?).context("Could not write links")
}

/// Add a fresh entry, starting from an empty file when the old one is unreadable.
pub fn put_link(store: &dyn Store, board_id: &str, binding: &str, entry: LinkEntry) -> Result<LinksFile> {
    ensure!(crate::library::valid_id(board_id) && entry.valid(binding), "Invalid link entry");
    let (mut file, _) = read_links(store, board_id);
    ensure!(!file.links.contains_key(binding), "Link binding already exists");
    file.links.insert(binding.to_owned(), entry);
    write_links(store, board_id, &file)?;
    Ok(file)
}

/// Modification time of file metadata in ms since the Unix epoch (0 when unknown).
pub fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    match meta.modified() {
        Ok(time) => match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(after) => after.as_millis() as i64,
            Err(before) => -(before.duration().as_millis() as i64),
        },
        Err(_) => 0,
    }
}

// ---------------------------------------------------------------------------------------------
// Reading a source
// ---------------------------------------------------------------------------------------------

/// Why a source file could not be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceError {
    /// Not there.
    Missing,
    /// Present with other bytes than the linked hash.
    Changed,
    /// Bigger than `media_limits.max_file_bytes`.
    TooLarge,
    /// A folder, device or other non-file.
    NotRegular,
    /// Any other read failure.
    Unreadable,
}

impl SourceError {
    /// Message naming the item (never a directory).
    pub fn message(self, name: &str) -> String {
        let key = match self {
            Self::Missing => text::ERR_MISSING,
            Self::Changed => text::ERR_CHANGED,
            Self::TooLarge => text::ERR_TOO_LARGE,
            Self::NotRegular => text::ERR_NOT_REGULAR,
            Self::Unreadable => text::ERR_UNREADABLE,
        };
        trf_dyn(key, &[("name", name)])
    }
}

/// `trf` for a constant declared through `tr_key` (the lookup key is the constant's text).
pub(crate) fn trf_dyn(key: &'static str, args: &[(&str, &str)]) -> String {
    trf(key, args)
}

#[cfg(not(target_arch = "wasm32"))]
fn open_regular(path: &Path, max_bytes: u64) -> Result<(std::fs::File, std::fs::Metadata), SourceError> {
    // `metadata` follows links: a symlink the user picked is accepted, its target must be a file.
    let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => SourceError::Missing,
        _ => SourceError::Unreadable,
    })?;
    if !meta.is_file() {
        return Err(SourceError::NotRegular);
    }
    if meta.len() > max_bytes {
        return Err(SourceError::TooLarge);
    }
    let file = std::fs::File::open(path).map_err(|_| SourceError::Unreadable)?;
    Ok((file, meta))
}

/// Read a source file read-only, require a regular file within `max_bytes` and hash `expected`.
/// Never writes, moves or deletes the file.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_source(path: &Path, expected: &str, max_bytes: u64) -> Result<Vec<u8>, SourceError> {
    use std::io::Read;
    let (file, meta) = open_regular(path, max_bytes)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1).read_to_end(&mut bytes).map_err(|_| SourceError::Unreadable)?;
    if bytes.len() as u64 > max_bytes {
        return Err(SourceError::TooLarge);
    }
    if blake3::hash(&bytes).to_hex().as_str() != expected {
        return Err(SourceError::Changed);
    }
    Ok(bytes)
}

/// Web builds have no local files.
#[cfg(target_arch = "wasm32")]
pub fn read_source(_path: &Path, _expected: &str, _max_bytes: u64) -> Result<Vec<u8>, SourceError> {
    Err(SourceError::Missing)
}

/// Hash a source in a stream, with its size and modification time (for the status check).
#[cfg(not(target_arch = "wasm32"))]
fn hash_source(path: &Path, max_bytes: u64) -> Result<(String, u64, i64), SourceError> {
    use std::io::Read;
    let (mut file, meta) = open_regular(path, max_bytes)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|_| SourceError::Unreadable)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > max_bytes {
            return Err(SourceError::TooLarge);
        }
        hasher.update(&buf[..n]);
    }
    Ok((hasher.finalize().to_hex().to_string(), total, mtime_ms(&meta)))
}

/// Name of an item for error messages: the linked file name, else a short id.
fn item_name(entry: Option<&LinkEntry>, node: &Node) -> String {
    entry
        .map(|e| e.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| node.id.clone())
}

/// The original bytes of `node`, checked against H (the one contract for exports, copies,
/// transfers, shares and Embed). A link with an entry on this device reads the source; an embedded
/// or received item reads the board's H blob. Never substitutes the preview or a changed file.
pub fn require_original(core: &Core, board_id: &str, node: &Node) -> Result<Vec<u8>> {
    let hash = node.asset.as_deref().context("Item has no media")?;
    let max = core.media_limits.max_file_bytes;
    if let Some(entry) = core.linked_entry_for(board_id, node) {
        let path = entry.path.to_path().ok_or_else(|| anyhow::anyhow!(SourceError::Missing.message(&entry.name)))?;
        return read_source(&path, hash, max).map_err(|error| anyhow::anyhow!(error.message(&entry.name)));
    }
    let name = item_name(None, node);
    crate::library::read_blob_checked(core, board_id, hash)
        .ok_or_else(|| anyhow::anyhow!(trf_dyn(text::ERR_NO_LINK, &[("name", &name)])))
}

impl Core {
    /// Local authority belongs to the exact item and descriptor on a private board.
    pub(crate) fn linked_entry_for(&self, board_id: &str, node: &Node) -> Option<LinkEntry> {
        node.linked_image.as_ref()?;
        if !native_supported(self) || is_shared(self, board_id) {
            return None;
        }
        if self.linked.board_id.as_deref() == Some(board_id) {
            if self.linked.unreadable {
                return None;
            }
            return self.linked.file.entry_for_node(node).cloned();
        }
        let (file, state) = read_links(self.store.as_ref(), board_id);
        if state != LinksState::Ok {
            return None;
        }
        file.entry_for_node(node).cloned()
    }
}

// ---------------------------------------------------------------------------------------------
// Status of a link on this device
// ---------------------------------------------------------------------------------------------

/// Result of the source check of one entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkStatus {
    /// A check is queued or running.
    Checking,
    /// The source exists and has H's bytes.
    Ok,
    /// The source is gone (or unreadable).
    Missing,
    /// A file is there but its bytes are not H.
    Changed,
}

/// Storage of one item as Manage Images and the hierarchy show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemStorage {
    /// Original inside the board (no descriptor).
    Embedded,
    /// A link with an entry on this device and its source state.
    Linked(LinkStatus),
    /// A descriptor with no entry here: shows H if its bytes are here, else only P.
    PreviewOnly,
}

/// State of the open board's links: the record, statuses and the H → path map.
#[derive(Debug, Default)]
pub struct State {
    /// Board the state belongs to.
    pub board_id: Option<String>,
    /// `links.json` as read (empty when absent or unreadable).
    pub file: LinksFile,
    /// `links.json` exists but cannot be used.
    pub unreadable: bool,
    /// Status by binding.
    pub status: BTreeMap<String, LinkStatus>,
    /// Size and mtime at the last successful hash check this session, by binding.
    pub verified: BTreeMap<String, (u64, i64)>,
    /// H → source path for `Ok` entries only (what the canvas may read).
    pub paths: BTreeMap<String, PathBuf>,
    /// Bindings authorized by the open board's current items.
    active: BTreeSet<String>,
    /// Counter for job ids.
    pub next_job: u64,
    /// Jobs whose result is still wanted (older ones are dropped).
    pub live_jobs: BTreeSet<u64>,
    /// Jobs initiated by Manage Images (`manage::on_prepared`) so they never fall through to import.
    pub(crate) manage_jobs: BTreeSet<u64>,
}

impl State {
    pub(crate) fn reset(&mut self) {
        let manage_jobs = std::mem::take(&mut self.manage_jobs);
        *self = Self { next_job: self.next_job, manage_jobs, ..Self::default() };
    }

    /// A new job id that is registered as wanted.
    pub fn start_job(&mut self) -> u64 {
        self.next_job += 1;
        self.live_jobs.insert(self.next_job);
        self.next_job
    }

    /// Rebuild `paths` from the entries whose status is Ok.
    pub fn rebuild_paths(&mut self) {
        self.paths.clear();
        for binding in &self.active {
            if self.status.get(binding) == Some(&LinkStatus::Ok)
                && let Some(entry) = self.file.links.get(binding)
                && let Some(path) = entry.path.to_path()
            {
                self.paths.entry(entry.asset.clone()).or_insert(path);
            }
        }
    }

    /// Status of a binding: Missing for every binding while the file is unreadable, `None` when this
    /// device has no entry (an inert descriptor).
    pub fn status_of(&self, binding: &str) -> Option<LinkStatus> {
        if self.unreadable {
            return Some(LinkStatus::Missing);
        }
        self.file.links.get(binding)?;
        Some(self.status.get(binding).copied().unwrap_or(LinkStatus::Checking))
    }

    /// Fold a finished check in. Returns whether any status changed (the caller then invalidates the
    /// item rows and canvas; display state never marks the board dirty).
    pub fn apply_check(&mut self, done: &CheckDone) -> bool {
        if self.board_id.as_deref() != Some(done.board_id.as_str()) || !self.live_jobs.remove(&done.job) {
            return false;
        }
        let mut changed = false;
        for result in &done.results {
            if !self.active.contains(&result.binding) {
                continue;
            }
            changed |= self.status.insert(result.binding.clone(), result.status) != Some(result.status);
            match (result.status, result.stat) {
                (LinkStatus::Ok, Some(stat)) => {
                    self.verified.insert(result.binding.clone(), stat);
                }
                _ => {
                    self.verified.remove(&result.binding);
                }
            }
        }
        if changed {
            self.rebuild_paths();
        }
        changed
    }
}

/// How `node` is stored, as this device sees it.
pub fn storage_of(core: &Core, node: &Node) -> ItemStorage {
    let Some(link) = &node.linked_image else { return ItemStorage::Embedded };
    let board = core.board_id.as_deref();
    let status = board.filter(|board| !is_shared(core, board)).and_then(|board| {
        if core.linked.board_id.as_deref() != Some(board) || !native_supported(core) {
            return None;
        }
        if core.linked.unreadable || core.linked.file.entry_for_node(node).is_some() {
            return core.linked.status_of(&link.binding);
        }
        None
    });
    match status {
        Some(status) => ItemStorage::Linked(status),
        None => {
            let local = board
                .zip(node.asset.as_deref())
                .is_some_and(|(board, hash)| crate::library::has_blob(core, Some(board), hash));
            if local { ItemStorage::Embedded } else { ItemStorage::PreviewOnly }
        }
    }
}

/// Worker: stat each entry and hash it only when needed (first check of the session, a changed
/// size/mtime). Pure, no `Core`; the shell runs it off the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_check(job: &CheckJob) -> CheckDone {
    let results = job
        .items
        .iter()
        .map(|item| {
            let meta = match std::fs::metadata(&item.path) {
                Ok(meta) if meta.is_file() => meta,
                _ => return CheckResult { binding: item.binding.clone(), status: LinkStatus::Missing, stat: None },
            };
            let stat = (meta.len(), mtime_ms(&meta));
            let result = |status, stat| CheckResult { binding: item.binding.clone(), status, stat };
            // H names the bytes, so another length can never match.
            if stat.0 != item.size || stat.0 > job.max_file_bytes {
                return result(LinkStatus::Changed, None);
            }
            if item.verified == Some(stat) {
                return result(LinkStatus::Ok, Some(stat));
            }
            match hash_source(&item.path, job.max_file_bytes) {
                Ok((hash, size, mtime)) if hash == item.asset => result(LinkStatus::Ok, Some((size, mtime))),
                Ok(_) | Err(SourceError::TooLarge | SourceError::Changed) => result(LinkStatus::Changed, None),
                Err(_) => result(LinkStatus::Missing, None),
            }
        })
        .collect();
    CheckDone { job: job.job, board_id: job.board_id.clone(), results }
}

/// Queue the status check of every linked item of the open board (open, relink, restore, retry).
pub fn check_effects(core: &mut Core) -> Vec<Effect> {
    cut!();
    start_checks(core, active_bindings(core))
}

fn active_bindings(core: &Core) -> BTreeSet<String> {
    let state = &core.linked;
    let Some(board_id) = state.board_id.as_deref() else { return BTreeSet::new() };
    if state.file.links.is_empty() || state.unreadable || core.board_id.as_deref() != Some(board_id)
        || !native_supported(core) || is_shared(core, board_id)
    {
        return BTreeSet::new();
    }
    let Some(board) = &core.board else { return BTreeSet::new() };
    board.items().into_iter()
        .filter_map(|node| board.committed(&node.id))
        .filter_map(|node| {
            state.file.entry_for_node(node)?;
            Some(node.linked_image.as_ref()?.binding.clone())
        })
        .collect()
}

/// Update authority after edits or access changes, invalidating any superseded work.
pub(crate) fn refresh_authority(core: &mut Core) -> Vec<Effect> {
    cut!();
    let active = active_bindings(core);
    if active == core.linked.active {
        return Vec::new();
    }
    start_checks(core, active)
}

fn start_checks(core: &mut Core, active: BTreeSet<String>) -> Vec<Effect> {
    let redraw = !core.linked.active.is_empty() || !active.is_empty();
    core.linked.active = active;
    core.linked.live_jobs.clear();
    let mut items = Vec::new();
    for binding in &core.linked.active {
        let entry = &core.linked.file.links[binding];
        let Some(path) = entry.path.to_path() else {
            core.linked.status.insert(binding.clone(), LinkStatus::Missing);
            continue;
        };
        items.push(CheckItem {
            binding: binding.clone(),
            path,
            asset: entry.asset.clone(),
            size: entry.size,
            verified: core.linked.verified.get(binding).copied(),
        });
        core.linked.status.insert(binding.clone(), LinkStatus::Checking);
    }
    let old_paths = std::mem::take(&mut core.linked.paths);
    core.linked.rebuild_paths();
    let mut effects = if redraw {
        display::invalidate(core, |hash| old_paths.contains_key(hash))
    } else {
        Vec::new()
    };
    if let Some(board_id) = core.linked.board_id.clone().filter(|_| !items.is_empty()) {
        let job = core.linked.start_job();
        effects.push(Effect::CheckLinkedImages(CheckJob { job, board_id, items, max_file_bytes: core.media_limits.max_file_bytes }));
    }
    effects
}

/// A board was opened: load its `links.json`, forget the last board's state and queue the check.
pub fn on_board_opened(core: &mut Core) -> Vec<Effect> {
    cut!();
    core.linked.reset();
    let Some(board_id) = core.board_id.clone() else { return Vec::new() };
    if !core.caps.library {
        return Vec::new();
    }
    let (file, state) = read_links(core.store.as_ref(), &board_id);
    core.linked.board_id = Some(board_id);
    core.linked.file = file;
    core.linked.unreadable = state == LinksState::Unreadable;
    check_effects(core)
}

#[cfg(not(target_arch = "wasm32"))]
fn library_root(core: &Core) -> Option<PathBuf> {
    let path = if core.library_folder().is_empty() {
        PathBuf::from(core.device.default_library_dir())
    } else {
        PathBuf::from(core.library_folder())
    };
    path.is_absolute().then_some(path)
}

#[cfg(not(target_arch = "wasm32"))]
fn canonical_if_present(path: &Path) -> Result<Option<PathBuf>> {
    match path.canonicalize() {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn source_locations(path: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut locations = BTreeSet::new();
    let mut next = path.to_owned();
    while let (Some(parent), Some(name)) = (next.parent(), next.file_name()) {
        let Some(parent) = canonical_if_present(parent)? else { break };
        let location = parent.join(name);
        if !locations.insert(location.clone()) {
            break;
        }
        if !std::fs::symlink_metadata(&location).is_ok_and(|meta| meta.is_symlink()) {
            break;
        }
        next = parent.join(std::fs::read_link(location)?);
    }
    locations.extend(canonical_if_present(path)?);
    Ok(locations)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_managed_source(core: &Core, path: &Path) -> Result<bool> {
    let Some(root) = library_root(core) else { return Ok(false) };
    let source = source_locations(path)?;
    let mut managed = vec![root.join("blobs"), root.join("boards")];
    for board in core.store.list("boards").into_iter().filter(|id| crate::library::valid_id(id)) {
        managed.push(root.join("boards").join(&board));
        managed.push(root.join("boards").join(board).join("blobs"));
    }
    for dir in managed {
        if let Some(dir) = canonical_if_present(&dir)?
            && source.iter().any(|path| path.starts_with(&dir))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Protect sources created before managed paths were rejected, including other boards' sources.
#[cfg(not(target_arch = "wasm32"))]
fn managed_source_blobs(core: &Core, board_id: &str) -> Result<BTreeSet<String>> {
    let mut keep = BTreeSet::new();
    let Some(root) = library_root(core) else { return Ok(keep) };
    let Some(dir) = canonical_if_present(&root.join("boards").join(board_id).join("blobs"))? else { return Ok(keep) };
    for board in core.store.list("boards").into_iter().filter(|id| crate::library::valid_id(id)) {
        let (file, _) = read_links(core.store.as_ref(), &board);
        for entry in file.links.values() {
            let Some(path) = entry.path.to_path() else { continue };
            for location in source_locations(&path)? {
                if location.parent() == Some(dir.as_path())
                    && let Some(hash) = location.file_name().and_then(|name| name.to_str())
                    && crate::library::valid_blob_hash(hash)
                {
                    keep.insert(hash.to_ascii_lowercase());
                }
            }
        }
    }
    Ok(keep)
}

/// Record a verified link (the import and relink commit step): write the entry atomically, then
/// refresh the open board's state. Writes `links.json` first; the editor command follows.
pub fn commit_link(core: &mut Core, board_id: &str, binding: &str, entry: LinkEntry, stat: (u64, i64)) -> Result<()> {
    ensure!(link_allowed(core, board_id), "Linking is unavailable on this board");
    ensure!(entry.valid(binding), "Invalid link entry");
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = entry.path.to_path().filter(|path| path.is_absolute()).context("Invalid link path")?;
        ensure!(!is_managed_source(core, &path)?, "Choose a source outside MiRef's managed media storage");
    }
    let file = put_link(core.store.as_ref(), board_id, binding, entry)?;
    if core.linked.board_id.as_deref() == Some(board_id) {
        core.linked.file = file;
        core.linked.unreadable = false;
        core.linked.status.insert(binding.to_owned(), LinkStatus::Ok);
        core.linked.verified.insert(binding.to_owned(), stat);
        core.linked.rebuild_paths();
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Link → Embed
// ---------------------------------------------------------------------------------------------

/// Originals read and checked for an Embed, ready to commit.
#[derive(Debug, Default)]
pub struct EmbedPlan {
    board_id: String,
    board_instance: u64,
    /// `(item id, expected descriptor, bytes)`.
    items: Vec<(String, LinkedImage, Vec<u8>)>,
}

/// Read and check the originals of `ids` (all must succeed). Items that are already embedded are skipped.
pub fn prepare_embed(core: &Core, ids: &[String]) -> Result<EmbedPlan> {
    let board_id = core.board_id.as_deref().context("No board is open.")?;
    let board = core.board.as_ref().context("No board is open.")?;
    let mut plan = EmbedPlan { board_id: board_id.into(), board_instance: board.revision().0, ..EmbedPlan::default() };
    for id in ids {
        let node = board.committed(id).context("Item not found")?;
        let Some(link) = &node.linked_image else { continue };
        let bytes = require_original(core, board_id, node)?;
        plan.items.push((id.clone(), link.clone(), bytes));
    }
    Ok(plan)
}

/// Publish the checked H blobs, then clear every descriptor in ONE undo step. IDs, geometry,
/// crops, filters, groups and z-order stay. Any failure before the command leaves the board as it was.
pub fn commit_embed(core: &mut Core, plan: EmbedPlan) -> Result<Vec<Effect>> {
    if plan.items.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(core.caps.edit && !crate::sync::read_only(core), "{}", crate::i18n::tr("View only"));
    ensure!(core.board_id.as_deref() == Some(plan.board_id.as_str()), "The board changed while preparing Embed");
    let board = core.board.as_ref().context("No board is open.")?;
    ensure!(board.revision().0 == plan.board_instance, "The board changed while preparing Embed");
    for (id, expected, _) in &plan.items {
        let node = board.committed(id).context("Item not found")?;
        ensure!(
            node.linked_image.as_ref() == Some(expected) && node.asset.as_deref() == Some(&expected.for_asset),
            "Item changed while preparing Embed"
        );
    }
    for (_, link, bytes) in &plan.items {
        crate::library::publish_blob(core, Some(&plan.board_id), &link.for_asset, bytes)?;
    }
    let ids: Vec<String> = plan.items.iter().map(|(id, ..)| id.clone()).collect();
    let mut fields = serde_json::Map::new();
    fields.insert("linkedImage".into(), serde_json::Value::Null);
    let mut effects = core.commit_board(Command::Patch { ids, fields });
    if let Some(Effect::Error(error)) = effects.iter().find(|effect| matches!(effect, Effect::Error(_))) {
        anyhow::bail!("{error}");
    }
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    Ok(effects)
}

/// Embed `ids` (selected linked items): preflight all, then one undo step. On any failure nothing changes.
pub fn embed_items(core: &mut Core, ids: &[String]) -> Result<Vec<Effect>> {
    let plan = prepare_embed(core, ids)?;
    commit_embed(core, plan)
}

// ---------------------------------------------------------------------------------------------
// Retention (cleanup, history, versions)
// ---------------------------------------------------------------------------------------------

/// What a board still references. Catalogue references and required local blobs differ: a linked
/// item needs P and its H metadata, but only embedded users need H's bytes. Union by hash: an
/// embedded twin always wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Retention {
    /// Hashes whose catalogue record is kept (every H and P).
    pub catalog: BTreeSet<String>,
    /// Hashes whose bytes must stay local.
    pub blobs: BTreeSet<String>,
    /// Link bindings referenced by the document, its history or a saved version.
    pub bindings: BTreeSet<String>,
}

impl Retention {
    /// Count an item of the document or a saved version. Only authorized local links can omit H.
    pub(crate) fn add_node(&mut self, node: &Node, links: Option<&LinksFile>) {
        let Some(hash) = &node.asset else { return };
        self.catalog.insert(hash.to_ascii_lowercase());
        if let Some(link) = &node.linked_image {
            self.add_link(&node.id, link, links);
        }
        if links.and_then(|file| file.entry_for_node(node)).is_none() {
            self.blobs.insert(hash.to_ascii_lowercase());
        }
    }

    fn add_link(&mut self, item: &str, link: &LinkedImage, links: Option<&LinksFile>) {
        self.catalog.insert(link.for_asset.clone());
        self.catalog.insert(link.preview.clone());
        self.blobs.insert(link.preview.clone());
        self.bindings.insert(link.binding.clone());
        if links.and_then(|file| file.entry_for(item, link)).is_none() {
            self.blobs.insert(link.for_asset.clone());
        }
    }

    /// Fold in a set of hashes that count as embedded users (history on a shared board, sources).
    pub fn add_embedded(&mut self, hashes: impl IntoIterator<Item = String>) {
        for hash in hashes {
            let hash = hash.to_ascii_lowercase();
            self.catalog.insert(hash.clone());
            self.blobs.insert(hash);
        }
    }

    /// Whether the bytes of `hash` must stay.
    pub fn needs_blob(&self, hash: &str) -> bool {
        self.blobs.contains(&hash.to_ascii_lowercase())
    }
}

/// The reference sets of one board, including durable and live state, history, posters and pins.
pub fn retention(core: &Core, board_id: &str) -> Result<Retention> {
    ensure!(crate::library::valid_id(board_id), "Invalid board id");
    let (file, state) = read_links(core.store.as_ref(), board_id);
    let links = (state == LinksState::Ok && native_supported(core) && !is_shared(core, board_id)).then_some(&file);
    let mut out = Retention::default();

    // A failed save must leave enough bytes to reopen the last complete document.
    let bytes = core.store.read(&format!("boards/{board_id}/doc.loro"))
        .context(crate::i18n::tr("Board not found on device"))?;
    let saved = ref_editor::Editor::from_snapshot(&bytes)?;
    let view = saved.view()?;
    let mut small = saved.small();
    for node in &view.items {
        out.add_node(node, links);
    }

    if core.board_id.as_deref() == Some(board_id) && core.board.is_some() {
        let board = core.board.as_ref().context(crate::i18n::tr("No board is open."))?;
        for node in board.items() {
            out.add_node(node, links);
            // A transient preview can mask a committed node.
            if let Some(committed) = board.committed(&node.id).filter(|other| *other != node) {
                out.add_node(committed, links);
            }
        }
        for (item, link) in board.history_link_items()? {
            out.add_link(&item, &link, links);
        }
        small.extend(board.small().iter().map(|(asset, copy)| (asset.clone(), copy.clone())));
        let history = board.history_assets();
        out.catalog.extend(history.iter().map(|h| h.to_ascii_lowercase()));
        let required = if links.is_none() { history } else { board.history_blobs() };
        out.blobs.extend(required.into_iter().map(|h| h.to_ascii_lowercase()));
    }
    let versions = crate::versions::referenced(core, board_id, links)?;
    out.catalog.extend(versions.catalog);
    out.blobs.extend(versions.blobs);
    out.bindings.extend(versions.bindings);

    out.add_embedded(crate::sync::pending_uploads_for(core, board_id));
    let catalog = crate::library::read_asset_catalog(core, board_id)?;
    let open = core.board_id.as_deref() == Some(board_id);
    for hash in &out.catalog {
        let live_asset = core.library.assets.get(hash).filter(|_| open);
        for asset in catalog.get(hash).into_iter().chain(live_asset) {
            if let Some(poster) = asset.poster.as_deref().filter(|p| crate::library::valid_blob_hash(p)) {
                out.blobs.insert(poster.to_ascii_lowercase());
            }
        }
    }
    let kept: Vec<String> = small.into_iter().filter(|(asset, _)| out.catalog.contains(asset)).filter_map(|(_, copy)| ref_editor::SmallPicture::parse(&copy).file.map(str::to_owned)).collect();
    out.blobs.extend(kept);
    #[cfg(not(target_arch = "wasm32"))]
    out.blobs.extend(managed_source_blobs(core, board_id)?);
    Ok(out)
}

/// One-hash check for the post-Keeper-ack drop: is H still needed locally by an embedded user, a
/// transfer/upload pin (`pins`) or a safety root (history, saved versions)? Fails closed (an error
/// means "keep").
pub fn blob_still_needed(core: &Core, board_id: &str, hash: &str, pins: &BTreeSet<String>) -> Result<bool> {
    if pins.iter().any(|pin| pin.eq_ignore_ascii_case(hash)) {
        return Ok(true);
    }
    Ok(retention(core, board_id)?.needs_blob(hash))
}

/// Drop `links.json` entries no document, history or saved version references any more (only
/// "Clean up unused media" does this). An unreadable file is never touched. Returns pruned count.
pub fn prune_links(core: &mut Core, board_id: &str, keep: &BTreeSet<String>) -> Result<usize> {
    let (mut file, state) = read_links(core.store.as_ref(), board_id);
    if state != LinksState::Ok {
        return Ok(0);
    }
    let before = file.links.len();
    file.links.retain(|binding, _| keep.contains(binding));
    let pruned = before - file.links.len();
    if pruned > 0 {
        write_links(core.store.as_ref(), board_id, &file)?;
        if core.linked.board_id.as_deref() == Some(board_id) {
            core.linked.status.retain(|b, _| file.links.contains_key(b));
            core.linked.verified.retain(|b, _| file.links.contains_key(b));
            core.linked.file = file;
            core.linked.rebuild_paths();
        }
    }
    Ok(pruned)
}

// ---------------------------------------------------------------------------------------------
// Jobs and results (shell ↔ core)
// ---------------------------------------------------------------------------------------------

/// A local file the user just picked or dropped. The path stays in-process: it is never put in a
/// `DropFile`, a URL or a node.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportInput {
    /// Index in the picker/drop batch (keeps order and pairs inputs with results).
    pub index: usize,
    /// Absolute path of the file.
    pub path: PathBuf,
    /// Display name (basename).
    pub name: String,
}

/// Prepare links for a batch off the UI thread.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportJob {
    /// Job id (cancellable with [`Effect::CancelLinkedJob`]).
    pub job: u64,
    /// Board the batch is for (a tab switch drops the result).
    pub board_id: String,
    /// The inputs.
    pub inputs: Vec<ImportInput>,
    /// Size limit per file.
    pub max_file_bytes: u64,
    /// Decoded pixel limit.
    pub max_pixels: u64,
    /// Drop position in board coordinates, when dropped.
    pub at: Option<[f64; 2]>,
}

/// One input prepared as a link: H, catalogue facts and the encoded preview P.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedLink {
    /// Index of the input.
    pub index: usize,
    /// H.
    pub hash: String,
    /// Original file name (basename).
    pub name: String,
    /// MIME type of the original.
    pub mime: String,
    /// Original size in bytes.
    pub size: u64,
    /// Upright width in pixels.
    pub width: f64,
    /// Upright height in pixels.
    pub height: f64,
    /// More than one frame.
    pub animated: bool,
    /// Perceptual hash for duplicate detection.
    pub dhash: Option<u64>,
    /// P, the hash of `preview`.
    pub preview_hash: String,
    /// Encoded preview PNG (≤ 2 MiB, longest side ≤ 512).
    pub preview: Vec<u8>,
    /// Source path (stays in-process).
    pub path: PathBuf,
    /// Source modification time (ms).
    pub mtime: i64,
}

/// An input that could not be linked, with a message that offers Embed.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemFailure {
    /// Index of the input, or `None` for a batch-wide failure.
    pub index: Option<usize>,
    /// File or item name.
    pub name: String,
    /// User-facing message.
    pub message: String,
}

/// Result of an [`ImportJob`].
#[derive(Clone, Debug, PartialEq)]
pub struct ImportDone {
    /// Job id.
    pub job: u64,
    /// Board the batch was for.
    pub board_id: String,
    /// Prepared links in input order.
    pub links: Vec<PreparedLink>,
    /// Skipped inputs.
    pub failed: Vec<ItemFailure>,
    /// Drop position, echoed.
    pub at: Option<[f64; 2]>,
}

/// One entry to check.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckItem {
    /// B.
    pub binding: String,
    /// Source path.
    pub path: PathBuf,
    /// H.
    pub asset: String,
    /// Size recorded in `links.json` (the length of H's bytes).
    pub size: u64,
    /// Size and mtime at the last hash check this session.
    pub verified: Option<(u64, i64)>,
}

/// Status check of a board's entries.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckJob {
    /// Job id.
    pub job: u64,
    /// Board the entries belong to.
    pub board_id: String,
    /// Entries.
    pub items: Vec<CheckItem>,
    /// Size limit.
    pub max_file_bytes: u64,
}

/// One entry's outcome.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckResult {
    /// B.
    pub binding: String,
    /// New status.
    pub status: LinkStatus,
    /// Size and mtime when verified Ok.
    pub stat: Option<(u64, i64)>,
}

/// Result of a [`CheckJob`].
#[derive(Clone, Debug, PartialEq)]
pub struct CheckDone {
    /// Job id.
    pub job: u64,
    /// Board.
    pub board_id: String,
    /// Outcomes.
    pub results: Vec<CheckResult>,
}

/// A Missing/Changed link to find again.
#[derive(Clone, Debug, PartialEq)]
pub struct WantedLink {
    /// B being replaced.
    pub binding: String,
    /// Item the link belongs to.
    pub item: String,
    /// H.
    pub asset: String,
    /// Original file name to look for.
    pub name: String,
    /// Original size.
    pub size: u64,
}

/// Folder scan for repair (`library::scan_folder` limits: depth 4, 20,000 entries).
#[derive(Clone, Debug, PartialEq)]
pub struct RelinkScanJob {
    /// Job id.
    pub job: u64,
    /// Board.
    pub board_id: String,
    /// Folder the user picked.
    pub folder: PathBuf,
    /// Links to find.
    pub wanted: Vec<WantedLink>,
    /// Size limit.
    pub max_file_bytes: u64,
}

/// A candidate file for a wanted link.
#[derive(Clone, Debug, PartialEq)]
pub struct RelinkCandidate {
    /// B being replaced.
    pub binding: String,
    /// File found.
    pub path: PathBuf,
    /// Hash of the file found.
    pub hash: String,
    /// Size.
    pub size: u64,
    /// Modification time (ms).
    pub mtime: i64,
}

/// Result of a [`RelinkScanJob`].
#[derive(Clone, Debug, PartialEq)]
pub struct RelinkScanDone {
    /// Job id.
    pub job: u64,
    /// Board.
    pub board_id: String,
    /// Same bytes as H (apply all as new bindings in one command).
    pub verified: Vec<RelinkCandidate>,
    /// Same name, other bytes (listed for explicit consent).
    pub changed: Vec<RelinkCandidate>,
    /// Wanted links with no candidate.
    pub not_found: Vec<String>,
    /// The scan hit its entry or depth limit.
    pub truncated: bool,
}

/// Why originals are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginalsPurpose {
    /// Link → Embed.
    Embed,
    /// Convert before a share.
    Share,
    /// Publish H into the upload-pinned store for Keeper.
    Keeper,
}

/// One original to read through its entry.
#[derive(Clone, Debug, PartialEq)]
pub struct OriginalSource {
    /// Item id.
    pub item: String,
    /// H.
    pub asset: String,
    /// File name for errors.
    pub name: String,
    /// Source path from this board's `links.json` (`None` = read the local H blob).
    pub path: Option<PathBuf>,
}

/// Read originals off the UI thread (`require_original` without a `Core`).
#[derive(Clone, Debug, PartialEq)]
pub struct OriginalsJob {
    /// Job id.
    pub job: u64,
    /// Board (a closed board uses its own `links.json`).
    pub board_id: String,
    /// Why.
    pub purpose: OriginalsPurpose,
    /// Sources.
    pub items: Vec<OriginalSource>,
    /// Size limit.
    pub max_file_bytes: u64,
}

/// Result of an [`OriginalsJob`]: all-or-nothing is decided by the receiver.
#[derive(Clone, Debug, PartialEq)]
pub struct OriginalsDone {
    /// Job id.
    pub job: u64,
    /// Board.
    pub board_id: String,
    /// Why.
    pub purpose: OriginalsPurpose,
    /// `(item id, H, checked bytes)`.
    pub read: Vec<(String, String, Vec<u8>)>,
    /// Sources that failed, with their messages.
    pub failed: Vec<ItemFailure>,
}

/// Dispatch of the result events (the handlers live in the task modules).
pub fn on_event_imported(core: &mut Core, done: ImportDone) -> Vec<Effect> {
    cut!();
    if core.linked.manage_jobs.remove(&done.job) {
        return manage::on_prepared(core, done);
    }
    import::on_imported(core, done)
}

/// A check result arrived.
pub fn on_event_checked(core: &mut Core, done: CheckDone) -> Vec<Effect> {
    cut!();
    display::on_checked(core, done)
}

/// A folder scan arrived.
pub fn on_event_scanned(core: &mut Core, done: RelinkScanDone) -> Vec<Effect> {
    cut!();
    manage::on_scanned(core, done)
}

/// Originals arrived.
pub fn on_event_originals(core: &mut Core, done: OriginalsDone) -> Vec<Effect> {
    cut!();
    carry::on_originals(core, done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{Memory, setup, successful};
    use crate::{library, versions};
    use std::sync::atomic::{AtomicU32, Ordering};

    const B: &str = "0123456789abcdef-0";
    const NEXT_B: &str = "0123456789abcdef-1";

    fn png(r: u8, g: u8, b: u8) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([r, g, b, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        cursor.into_inner()
    }

    fn hash_of(bytes: &[u8]) -> String {
        blake3::hash(bytes).to_hex().to_string()
    }

    fn temp_dir() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("miref-linked-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A board with one image item, optionally linked to a private source file.
    struct Fix {
        core: Core,
        store: Memory,
        board: String,
        dir: PathBuf,
        item: String,
        h: String,
        p: String,
        src: PathBuf,
        bytes: Vec<u8>,
    }

    impl Drop for Fix {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Fix {
        fn blob(&self, hash: &str) -> bool {
            self.store.read(&library::blob_path(Some(&self.board), hash).unwrap()).is_some()
        }

        fn node(&self) -> Node {
            self.core.board().unwrap().get(&self.item).unwrap().clone()
        }

        fn descriptor(&self) -> Option<LinkedImage> {
            self.node().linked_image
        }

        fn drop_h(&self) {
            self.store.remove(&library::blob_path(Some(&self.board), &self.h).unwrap()).unwrap();
        }

        fn reopen(&self) -> Core {
            let mut core = Core::new(Box::new(self.store.clone()), 42);
            successful(library::open(&mut core, &self.board));
            core
        }
    }

    fn fixture(link: bool) -> Fix {
        let (mut core, store, _now) = setup();
        successful(library::create(&mut core, "On disk", ""));
        let board = core.board_id().unwrap().to_owned();
        let bytes = png(200, 10, 10);
        successful(library::file(&mut core, "add-media", "photo.png", bytes.clone()));
        let item = core.selection()[0].clone();
        let h = core.board().unwrap().get(&item).unwrap().asset.clone().unwrap();
        assert_eq!(h, hash_of(&bytes));
        let preview = png(1, 2, 3);
        let p = hash_of(&preview);
        library::publish_blob(&core, Some(&board), &p, &preview).unwrap();
        let dir = temp_dir();
        let src = dir.join("photo.png");
        std::fs::write(&src, &bytes).unwrap();
        let mut fix = Fix { core, store, board, dir, item, h, p, src, bytes };
        if link {
            link_item(&mut fix);
        }
        fix
    }

    fn link_item(fix: &mut Fix) {
        let meta = std::fs::metadata(&fix.src).unwrap();
        let stat = (meta.len(), mtime_ms(&meta));
        let entry = LinkEntry {
            item: fix.item.clone(),
            asset: fix.h.clone(),
            preview: fix.p.clone(),
            name: "photo.png".into(),
            path: StoredPath::from_path(&fix.src),
            size: stat.0,
            mtime: stat.1,
        };
        commit_link(&mut fix.core, &fix.board.clone(), B, entry, stat).unwrap();
        let mut fields = serde_json::Map::new();
        fields.insert("linkedImage".into(), serde_json::json!({ "forAsset": fix.h, "preview": fix.p, "binding": B }));
        successful(fix.core.commit_board(Command::Patch { ids: vec![fix.item.clone()], fields }));
        assert!(fix.descriptor().is_some());
    }

    fn check_all(core: &mut Core) {
        for effect in check_effects(core) {
            if let Effect::CheckLinkedImages(job) = effect {
                let done = run_check(&job);
                on_event_checked(core, done);
            }
        }
    }

    fn entry_for(item: &str, h: &str, p: &str) -> LinkEntry {
        LinkEntry {
            item: item.into(),
            asset: h.into(),
            preview: p.into(),
            name: "x.png".into(),
            path: StoredPath::from_path(&std::env::temp_dir().join("x.png")),
            size: 1,
            mtime: 0,
        }
    }

    #[test]
    fn stored_path_round_trips_losslessly() {
        let path = std::env::temp_dir().join("Bilder").join("é ü.png");
        let text = StoredPath::from_path(&path);
        assert!(matches!(text, StoredPath::Text(_)));
        assert_eq!(text.to_path().unwrap(), path);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let raw = PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', b't', 0xff, 0xfe, b'.', b'p']));
            let stored = StoredPath::from_path(&raw);
            assert!(matches!(&stored, StoredPath::Bytes { enc, .. } if enc == "unix"));
            let json = serde_json::to_string(&stored).unwrap();
            let back: StoredPath = serde_json::from_str(&json).unwrap();
            assert_eq!(back.to_path().unwrap(), raw);
            // Another OS's encoding never resolves to a path here.
            assert!(StoredPath::Bytes { enc: "utf16".into(), b64: "AAA=".into() }.to_path().is_none());
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::{OsStrExt, OsStringExt};
            let mut wide = std::env::temp_dir().join("image-").as_os_str().encode_wide().collect::<Vec<_>>();
            wide.push(0xd800); // An unpaired surrogate is representable in a native Windows path.
            let path = PathBuf::from(std::ffi::OsString::from_wide(&wide));
            let mut entry = entry_for("item", &"a".repeat(64), &"b".repeat(64));
            entry.path = StoredPath::from_path(&path);
            let store = Memory::default();
            put_link(&store, "board1", B, entry).unwrap();
            let (file, state) = read_links(&store, "board1");
            assert_eq!(state, LinksState::Ok);
            assert_eq!(file.links[B].path.to_path().unwrap(), path);
        }
    }

    #[test]
    fn missing_and_corrupt_links_json_read_as_empty_and_the_next_link_replaces_it() {
        let store = Memory::default();
        let (h, p) = ("a".repeat(64), "b".repeat(64));
        let (file, state) = read_links(&store, "board1");
        assert_eq!((file.links.len(), state), (0, LinksState::Absent));

        store.write(&links_path("board1"), b"{not json").unwrap();
        let (file, state) = read_links(&store, "board1");
        assert_eq!((file.links.len(), state), (0, LinksState::Unreadable));
        store.write(&links_path("board1"), br#"{"version":2,"links":{}}"#).unwrap();
        assert_eq!(read_links(&store, "board1").1, LinksState::Unreadable);
        let bad = serde_json::json!({"version": 1, "links": {B: {"item":"i","asset":"nothex","preview":p,"name":"n",
            "path":"/x","size":1,"mtime":0}}});
        store.write(&links_path("board1"), &serde_json::to_vec(&bad).unwrap()).unwrap();
        assert_eq!(read_links(&store, "board1").1, LinksState::Unreadable);

        let file = put_link(&store, "board1", B, entry_for("i", &h, &p)).unwrap();
        assert_eq!(file.links.len(), 1);
        let (file, state) = read_links(&store, "board1");
        assert_eq!((file.links.len(), state), (1, LinksState::Ok));
        assert!(put_link(&store, "board1", "bad id", entry_for("i", &h, &p)).is_err());
    }

    #[test]
    fn link_entries_require_absolute_native_paths_and_fresh_bindings() {
        let store = Memory::default();
        let mut entry = entry_for("i", &"a".repeat(64), &"b".repeat(64));
        for path in [
            StoredPath::Text("relative.png".into()),
            StoredPath::Bytes { enc: "unix".into(), b64: "?!".into() },
        ] {
            entry.path = path;
            assert!(put_link(&store, "board1", B, entry.clone()).is_err());
            let mut invalid = LinksFile::default();
            invalid.links.insert(B.into(), entry.clone());
            assert!(write_links(&store, "board1", &invalid).is_err());
            store.write(&links_path("board1"), &serde_json::to_vec(&invalid).unwrap()).unwrap();
            assert_eq!(read_links(&store, "board1").1, LinksState::Unreadable);
        }
        entry.path = StoredPath::from_path(&std::env::temp_dir().join("one.png"));
        put_link(&store, "board1", B, entry.clone()).unwrap();
        let before = store.read(&links_path("board1")).unwrap();
        entry.path = StoredPath::from_path(&std::env::temp_dir().join("two.png"));
        assert!(put_link(&store, "board1", B, entry).is_err());
        assert_eq!(store.read(&links_path("board1")).unwrap(), before);
    }

    #[test]
    fn a_private_link_reopens_with_only_the_preview_and_links_json() {
        let mut fix = fixture(true);
        fix.drop_h();
        successful(library::save(&mut fix.core));
        assert!(!fix.blob(&fix.h) && fix.blob(&fix.p));

        let mut core = fix.reopen();
        let node = core.board().unwrap().get(&fix.item).unwrap().clone();
        let link = node.linked_image.clone().expect("descriptor survives the reopen");
        assert_eq!((link.for_asset.as_str(), link.preview.as_str(), link.binding.as_str()), (fix.h.as_str(), fix.p.as_str(), B));
        assert_eq!(core.linked.status_of(B), Some(LinkStatus::Checking));
        check_all(&mut core);
        assert_eq!(storage_of(&core, &node), ItemStorage::Linked(LinkStatus::Ok));
        assert_eq!(core.linked.paths.get(&fix.h), Some(&fix.src));
        assert_eq!(require_original(&core, &fix.board, &node).unwrap(), fix.bytes);

        // Retry after the source moves. The canvas and hierarchy update without an edit.
        std::fs::remove_file(&fix.src).unwrap();
        let retry = check_effects(&mut core);
        let job = retry.iter().find_map(|effect| match effect {
            Effect::CheckLinkedImages(job) => Some(job),
            _ => None,
        }).unwrap();
        assert!(display::source_paths(&core).is_empty());
        let effects = on_event_checked(&mut core, run_check(job));
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Items { changed, .. } if changed.contains(&node.id))));
        assert!(effects.contains(&Effect::View));
        let pixels = display::pixels(&core, &node).unwrap();
        assert_eq!((pixels.hash, pixels.badge), (Some(fix.p.as_str()), Some(text::BADGE_MISSING)));
        assert_eq!(display::hierarchy_status(&core, &node).as_deref(), Some(crate::i18n::tr(text::STATUS_MISSING).as_ref()));
        assert_eq!(storage_of(&core, &node), ItemStorage::Linked(LinkStatus::Missing));
        assert!(core.linked.paths.is_empty());
        assert!(!core.library.dirty);
        assert!(require_original(&core, &fix.board, &node).is_err());
    }

    #[test]
    fn a_descriptor_without_an_entry_here_is_inert() {
        use std::io::Write as _;
        let mut fix = fixture(true);
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("document.loro", options).unwrap();
        zip.write_all(&fix.core.board().unwrap().snapshot().unwrap()).unwrap();
        for hash in [&fix.h, &fix.p] {
            zip.start_file(format!("blobs/{hash}"), options).unwrap();
            zip.write_all(&fix.store.read(&library::blob_path(Some(&fix.board), hash).unwrap()).unwrap()).unwrap();
        }
        let portable = zip.finish().unwrap().into_inner();
        let (mut received, store, _) = setup();
        successful(crate::library::tests::dispatch_open(&mut received, crate::Event::File {
            purpose: "import".into(), name: "Received.mir".into(), bytes: portable,
        }));
        let board = received.board_id().unwrap().to_owned();
        assert_eq!(read_links(&store, &board).1, LinksState::Absent);
        let node = received.board().unwrap().get(&fix.item).unwrap();
        assert!(node.linked_image.is_some());
        assert_eq!(storage_of(&received, node), ItemStorage::Embedded);
        assert_eq!(require_original(&received, &board, node).unwrap(), fix.bytes);
        library::cleanup_board_blobs(&mut received, &board).unwrap();
        assert!(library::has_blob(&received, Some(&board), &fix.h));

        fix.drop_h();
        successful(library::save(&mut fix.core));
        fix.store.remove(&links_path(&fix.board)).unwrap();
        let core = fix.reopen();
        let node = core.board().unwrap().get(&fix.item).unwrap().clone();
        assert_eq!(core.linked.status_of(B), None);
        assert_eq!(storage_of(&core, &node), ItemStorage::PreviewOnly);
        let error = require_original(&core, &fix.board, &node).unwrap_err().to_string();
        assert!(error.contains("photo.png") || error.contains(&node.id), "{error}");

        // After saving the deletion, only undo can bring the received descriptor back.
        store.remove(&format!("boards/{board}/versions")).unwrap();
        successful(received.commit_board(Command::Delete { ids: vec![fix.item.clone()] }));
        library::save_result(&mut received).unwrap();
        library::cleanup_board_blobs(&mut received, &board).unwrap();
        assert!(library::has_blob(&received, Some(&board), &fix.h));

        // A corrupt file: every binding reads Missing, never a crash.
        fix.store.write(&links_path(&fix.board), b"garbage").unwrap();
        let core = fix.reopen();
        assert_eq!(core.linked.status_of(B), Some(LinkStatus::Missing));
    }

    #[test]
    fn source_authority_requires_exact_item_and_preview_even_after_restore() {
        let mut fix = fixture(true);
        let board = fix.board.clone();
        let original = fix.node();
        fix.drop_h();
        let mut copied = original.clone();
        copied.id = "copied".into();
        let mut wrong_preview = original.clone();
        wrong_preview.linked_image.as_mut().unwrap().preview = fix.h.clone();
        for node in [&copied, &wrong_preview] {
            assert!(require_original(&fix.core, &board, node).is_err());
        }
        assert!(require_original(&fix.core, "another-board", &original).is_err());
        successful(fix.core.commit_board(Command::Put { items: vec![copied, wrong_preview] }));
        assert!(check_effects(&mut fix.core).is_empty());
        assert!(fix.core.linked.paths.is_empty());

        successful(fix.core.commit_board(Command::Put { items: vec![original.clone()] }));
        successful(versions::save_manual(&mut fix.core, "Private link"));
        let version = versions::list(&fix.core).into_iter().find(|v| v.label == "Private link").unwrap();
        check_all(&mut fix.core);
        assert_eq!(fix.core.linked.paths.get(&fix.h), Some(&fix.src));
        successful(embed_items(&mut fix.core, &[fix.item.clone()]).unwrap());
        crate::access::save_join_link(&fix.core, &board, "saved-invite");
        successful(versions::restore(&mut fix.core, &version.id));
        assert!(check_effects(&mut fix.core).is_empty());
        assert!(fix.core.linked.paths.is_empty());
        assert_eq!(storage_of(&fix.core, &original), ItemStorage::Embedded);
        fix.drop_h();
        assert!(require_original(&fix.core, &board, &original).is_err());
    }

    #[test]
    fn undo_redo_and_embed_keep_one_consistent_state() {
        let mut fix = fixture(true);
        fix.drop_h();
        let undo = |fix: &mut Fix, command| fix.core.board.as_mut().unwrap().commit(command).unwrap();
        undo(&mut fix, Command::Undo);
        assert!(fix.descriptor().is_none(), "undo restores the embedded item");
        undo(&mut fix, Command::Redo);
        assert_eq!(fix.descriptor().map(|l| l.binding), Some(B.to_owned()));

        // Embed reads the source, publishes H and clears the descriptor in ONE undo step.
        let ids = vec![fix.item.clone()];
        successful(embed_items(&mut fix.core, &ids).unwrap());
        assert!(fix.descriptor().is_none() && fix.blob(&fix.h));
        undo(&mut fix, Command::Undo);
        assert!(fix.descriptor().is_some(), "one undo returns to the link");
        // Embedding an already embedded item is a no-op.
        undo(&mut fix, Command::Redo);
        assert!(embed_items(&mut fix.core, &ids).unwrap().is_empty());
    }

    #[test]
    fn embed_is_all_or_nothing() {
        let mut fix = fixture(true);
        fix.drop_h();
        std::fs::write(&fix.src, b"something else entirely").unwrap();
        let before = fix.node();
        let error = embed_items(&mut fix.core, &[fix.item.clone()]).unwrap_err().to_string();
        assert!(error.contains("photo.png"), "{error}");
        assert!(!error.contains(fix.dir.to_str().unwrap()), "errors name the item, not directories: {error}");
        assert_eq!(fix.node(), before);
        assert!(!fix.blob(&fix.h));
    }

    #[test]
    fn embed_rejects_stale_descriptor_or_switched_board_before_publishing() {
        let mut fix = fixture(true);
        fix.drop_h();
        let ids = [fix.item.clone()];
        let stale = prepare_embed(&fix.core, &ids).unwrap();
        let switched = prepare_embed(&fix.core, &ids).unwrap();
        let rejected = prepare_embed(&fix.core, &ids).unwrap();
        fix.core.caps.edit = false;
        assert!(commit_embed(&mut fix.core, rejected).is_err());
        assert!(!fix.blob(&fix.h));
        fix.core.caps.edit = true;
        let original = fix.node();
        let mut next = original.clone();
        let new_hash = hash_of(&png(11, 12, 13));
        next.asset = Some(new_hash.clone());
        let link = next.linked_image.as_mut().unwrap();
        link.for_asset = new_hash;
        link.binding = NEXT_B.into();
        successful(fix.core.commit_board(Command::Put { items: vec![next.clone()] }));
        assert!(commit_embed(&mut fix.core, stale).is_err());
        assert_eq!(fix.node(), next);
        assert!(!fix.blob(&fix.h));

        successful(library::create_fixture(&mut fix.core, "Other board", vec![original.clone()]));
        let other = fix.core.board_id().unwrap().to_owned();
        assert_ne!(fix.board, other);
        assert!(commit_embed(&mut fix.core, switched).is_err());
        assert_eq!(fix.core.board().unwrap().get(&fix.item), Some(&original));
        assert!(!library::has_blob(&fix.core, Some(&other), &fix.h));
    }

    #[test]
    fn require_original_never_substitutes_a_changed_file_or_the_preview() {
        let mut fix = fixture(true);
        let node = fix.node();
        let board = fix.board.clone();
        assert_eq!(require_original(&fix.core, &board, &node).unwrap(), fix.bytes);

        // Even an embedded twin's H cannot authorize Embed from a changed local source.
        std::fs::write(&fix.src, png(9, 9, 9)).unwrap();
        assert!(fix.blob(&fix.h));
        let error = require_original(&fix.core, &board, &node).unwrap_err().to_string();
        assert_eq!(error, SourceError::Changed.message("photo.png"));
        assert!(fix.blob(&fix.p));

        // A folder where the file was, and a size above the limit.
        std::fs::remove_file(&fix.src).unwrap();
        let error = require_original(&fix.core, &board, &node).unwrap_err().to_string();
        assert_eq!(error, SourceError::Missing.message("photo.png"));
        std::fs::create_dir(&fix.src).unwrap();
        assert!(require_original(&fix.core, &board, &node).is_err());
        std::fs::remove_dir(&fix.src).unwrap();
        std::fs::write(&fix.src, &fix.bytes).unwrap();
        assert_eq!(require_original(&fix.core, &board, &node).unwrap(), fix.bytes);
        fix.core.media_limits.max_file_bytes = 4;
        assert!(require_original(&fix.core, &board, &node).is_err());
    }

    #[test]
    fn run_check_tells_ok_changed_and_missing_apart() {
        let dir = temp_dir();
        let path = dir.join("a.png");
        let bytes = png(5, 6, 7);
        std::fs::write(&path, &bytes).unwrap();
        let h = hash_of(&bytes);
        let item = |path: &Path, size: u64, verified| CheckItem {
            binding: B.into(),
            path: path.to_path_buf(),
            asset: h.clone(),
            size,
            verified,
        };
        let run = |item| {
            run_check(&CheckJob { job: 1, board_id: "b".into(), items: vec![item], max_file_bytes: 1 << 20 }).results.remove(0)
        };
        let ok = run(item(&path, bytes.len() as u64, None));
        assert_eq!(ok.status, LinkStatus::Ok);
        let stat = ok.stat.expect("verified stat");

        // Same bytes with a new mtime still hash Ok; a matching verified stat skips the hash.
        let touched = run(item(&path, bytes.len() as u64, Some((stat.0, stat.1 + 1))));
        assert_eq!(touched.status, LinkStatus::Ok);
        assert_eq!(run(item(&path, bytes.len() as u64, Some(stat))).status, LinkStatus::Ok);

        // Other bytes of the same length: only the hash can tell.
        let mut other = bytes.clone();
        *other.last_mut().unwrap() ^= 0xff;
        std::fs::write(&path, &other).unwrap();
        assert_eq!(run(item(&path, bytes.len() as u64, None)).status, LinkStatus::Changed);
        // Another length is Changed without hashing; a missing path or a folder is Missing.
        assert_eq!(run(item(&path, bytes.len() as u64 + 1, None)).status, LinkStatus::Changed);
        assert_eq!(run(item(&dir.join("gone.png"), 1, None)).status, LinkStatus::Missing);
        assert_eq!(run(item(&dir, 1, None)).status, LinkStatus::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_follow_binding_only_relink_undo_redo_and_latest_check() {
        let mut fix = fixture(true);
        check_all(&mut fix.core);
        assert_eq!(fix.core.linked.paths.get(&fix.h), Some(&fix.src));

        let second = fix.dir.join("second.png");
        std::fs::write(&second, &fix.bytes).unwrap();
        let meta = std::fs::metadata(&second).unwrap();
        let mut entry = fix.core.linked.file.links[B].clone();
        entry.path = StoredPath::from_path(&second);
        let stat = (meta.len(), mtime_ms(&meta));
        entry.size = stat.0;
        entry.mtime = stat.1;
        commit_link(&mut fix.core, &fix.board, NEXT_B, entry, stat).unwrap();
        let mut node = fix.node();
        node.linked_image.as_mut().unwrap().binding = NEXT_B.into();
        successful(fix.core.commit_board(Command::Put { items: vec![node] }));
        check_all(&mut fix.core);
        assert_eq!(fix.core.linked.paths.get(&fix.h), Some(&second));

        for (command, path) in [(Command::Undo, &fix.src), (Command::Redo, &second)] {
            successful(fix.core.commit_board(command));
            check_all(&mut fix.core);
            assert_eq!(fix.core.linked.paths.get(&fix.h), Some(path));
        }
        let start = |core: &mut Core| match check_effects(core).pop().unwrap() {
            Effect::CheckLinkedImages(job) => job,
            _ => unreachable!(),
        };
        let late = run_check(&start(&mut fix.core));
        std::fs::remove_file(&second).unwrap();
        let latest = run_check(&start(&mut fix.core));
        on_event_checked(&mut fix.core, latest);
        assert!(on_event_checked(&mut fix.core, late).is_empty());
        assert_eq!(fix.core.linked.status_of(NEXT_B), Some(LinkStatus::Missing));
        assert!(fix.core.linked.paths.is_empty());
    }

    #[test]
    fn cleanup_keeps_h_only_for_embedded_users_and_never_touches_a_source() {
        let mut fix = fixture(true);
        successful(library::save(&mut fix.core));
        // The open session can still undo back to the embedded item: H stays required.
        library::cleanup_board_blobs(&mut fix.core, &fix.board.clone()).unwrap();
        assert!(fix.blob(&fix.h) && fix.blob(&fix.p));

        let mut core = fix.reopen();
        let (h, p) = (fix.h.clone(), fix.p.clone());
        // An unreferenced binding goes with the cleanup; the referenced one stays.
        put_link(core.store.as_ref(), &fix.board, NEXT_B, entry_for("gone", &h, &p)).unwrap();
        let none = BTreeSet::new();
        assert!(!blob_still_needed(&core, &fix.board, &h, &none).unwrap());
        assert!(blob_still_needed(&core, &fix.board, &p, &none).unwrap());
        assert!(blob_still_needed(&core, &fix.board, &h, &BTreeSet::from([h.clone()])).unwrap(), "a pin keeps H");
        let board = fix.board.clone();
        library::cleanup_board_blobs(&mut core, &board).unwrap();
        assert!(!fix.blob(&h), "a pure link frees H");
        assert!(fix.blob(&p), "P always stays");
        assert_eq!(std::fs::read(&fix.src).unwrap(), fix.bytes, "a source is never touched");
        let (file, state) = read_links(&fix.store, &board);
        assert_eq!(state, LinksState::Ok);
        assert_eq!(file.links.keys().cloned().collect::<Vec<_>>(), vec![B.to_owned()]);

        // An embedded twin of the same H wins: the bytes come back and stay.
        successful(library::file(&mut core, "add-media", "twin.png", fix.bytes.clone()));
        assert!(blob_still_needed(&core, &board, &h, &none).unwrap());
        library::cleanup_board_blobs(&mut core, &board).unwrap();
        assert!(fix.blob(&h) && fix.blob(&p));
    }

    #[test]
    fn cleanup_and_ack_keep_upload_pins_posters_and_last_saved_snapshot() {
        let mut fix = fixture(false);
        library::save_result(&mut fix.core).unwrap();
        fix.store.remove(&format!("boards/{}/versions", fix.board)).unwrap();
        let board = fix.board.clone();
        let bytes = png(8, 9, 10);
        let pinned = hash_of(&bytes);
        library::publish_blob(&fix.core, Some(&board), &pinned, &bytes).unwrap();
        crate::sync::note_pending_upload(&mut fix.core, &board, &pinned);

        let mut video = fix.node();
        video.kind = ref_editor::Kind::Video;
        let video_hash = "d".repeat(64);
        video.asset = Some(video_hash.clone());
        let mut catalog = library::read_asset_catalog(&fix.core, &board).unwrap();
        let mut asset = catalog[&fix.h].clone();
        asset.id = video_hash.clone();
        asset.mime = "video/mp4".into();
        asset.poster = Some(fix.p.clone());
        catalog.insert(video_hash, asset);
        fix.store.write(&format!("boards/{board}/assets.json"), &serde_json::to_vec(&catalog).unwrap()).unwrap();

        // Model a dirty replacement with no undo step that could independently protect the old H.
        let mut editor = ref_editor::Editor::new(&board, "Dirty").unwrap();
        editor.execute(Command::Put { items: vec![video] }).unwrap();
        fix.core.board = Some(crate::doc::Board::from_snapshot(&editor.snapshot().unwrap(), 42).unwrap());
        fix.core.library.dirty = true;
        fix.store.fail.set(true);
        assert!(library::save_result(&mut fix.core).is_err());
        assert!(fix.core.library.dirty);
        let pins = BTreeSet::new();
        for hash in [&pinned, &fix.p, &fix.h] {
            assert!(blob_still_needed(&fix.core, &board, hash, &pins).unwrap(), "{hash}");
        }
        library::cleanup_board_blobs(&mut fix.core, &board).unwrap();
        assert!(fix.blob(&pinned) && fix.blob(&fix.p) && fix.blob(&fix.h));
    }

    #[cfg(unix)]
    #[test]
    fn managed_blob_source_symlinks_are_rejected_and_legacy_aliases_are_kept() {
        let mut fix = fixture(true);
        let board = fix.board.clone();
        let blob = fix.dir.join("library").join(library::blob_path(Some(&board), &fix.h).unwrap());
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        std::fs::write(&blob, &fix.bytes).unwrap();
        let alias = fix.dir.join("alias.png");
        std::os::unix::fs::symlink(&blob, &alias).unwrap();
        let configure = |core: &mut Core| {
            core.settings.set("libraryFolder", crate::settings::Value::Text(fix.dir.join("library")
                .to_str().unwrap().into())).unwrap();
        };
        configure(&mut fix.core);
        let mut file = fix.core.linked.file.clone();
        let mut entry = file.links[B].clone();
        for path in [&blob, &alias] {
            entry.path = StoredPath::from_path(path);
            assert!(commit_link(&mut fix.core, &board, NEXT_B, entry.clone(), (entry.size, entry.mtime)).is_err());
        }
        assert!(!read_links(&fix.store, &board).0.links.contains_key(NEXT_B));

        // This binding predates the managed-path check.
        file.links.insert(B.into(), entry);
        write_links(&fix.store, &board, &file).unwrap();
        library::save_result(&mut fix.core).unwrap();
        let mut core = fix.reopen();
        configure(&mut core);
        library::cleanup_board_blobs(&mut core, &board).unwrap();
        assert!(fix.blob(&fix.h));
        assert_eq!(std::fs::read(alias).unwrap(), fix.bytes);
    }

    #[test]
    fn saved_versions_keep_their_bindings_and_restore_relinks() {
        let mut fix = fixture(true);
        fix.drop_h();
        successful(versions::save_manual(&mut fix.core, "Linked state"));
        successful(library::save(&mut fix.core));
        let id = versions::list(&fix.core).into_iter().find(|v| v.label == "Linked state").expect("manual version").id;
        successful(embed_items(&mut fix.core, &[fix.item.clone()]).unwrap());
        successful(library::save(&mut fix.core));
        assert!(fix.descriptor().is_none());

        // Fresh session, cleanup: the version still references B and P, so both stay.
        let mut core = fix.reopen();
        let board = fix.board.clone();
        let retention = retention(&core, &board).unwrap();
        assert!(retention.bindings.contains(B) && retention.blobs.contains(&fix.p));
        library::cleanup_board_blobs(&mut core, &board).unwrap();
        assert!(read_links(&fix.store, &board).0.links.contains_key(B));
        assert!(fix.blob(&fix.p));

        successful(versions::restore(&mut core, &id));
        let restored = core.board().unwrap().get(&fix.item).unwrap().linked_image.clone();
        assert_eq!(restored.map(|l| l.binding), Some(B.to_owned()), "restoring the linked version brings the descriptor back");

        // A received version's descriptor is inert. Its H remains even when the live item is gone.
        successful(core.commit_board(Command::Delete { ids: vec![fix.item.clone()] }));
        library::save_result(&mut core).unwrap();
        fix.store.remove(&links_path(&board)).unwrap();
        let mut core = fix.reopen();
        library::cleanup_board_blobs(&mut core, &board).unwrap();
        assert!(fix.blob(&fix.h));
    }

    #[test]
    fn malformed_stale_version_descriptor_blocks_cleanup_and_restore() {
        let mut fix = fixture(true);
        successful(versions::save_manual(&mut fix.core, "Version with link"));
        let version = versions::list(&fix.core).into_iter().find(|v| v.label == "Version with link").unwrap();
        let path = format!("boards/{}/versions/{}.json", fix.board, version.id);
        let mut value: serde_json::Value = serde_json::from_slice(&fix.store.read(&path).unwrap()).unwrap();
        value["items"][0]["linkedImage"]["forAsset"] = serde_json::json!("malformed-stale-hash");
        fix.store.write(&path, &serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(library::cleanup_board_blobs(&mut fix.core, &fix.board).is_err());
        assert!(versions::restore(&mut fix.core, &version.id).iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(fix.blob(&fix.h) && fix.blob(&fix.p));
    }

    #[test]
    fn retention_unions_by_hash_and_a_shared_board_counts_every_item_as_embedded() {
        let fix = fixture(true);
        let linked = fix.node();
        let mut twin = linked.clone();
        twin.id = "twin".into();
        twin.linked_image = None;

        let mut plain = Retention::default();
        plain.add_node(&linked, Some(&fix.core.linked.file));
        assert!(plain.catalog.contains(&fix.h) && plain.catalog.contains(&fix.p));
        assert!(plain.needs_blob(&fix.p) && !plain.needs_blob(&fix.h));
        assert!(plain.bindings.contains(B));
        plain.add_node(&twin, Some(&fix.core.linked.file));
        assert!(plain.needs_blob(&fix.h), "an embedded twin wins");

        let mut shared = Retention::default();
        shared.add_node(&linked, None);
        assert!(shared.needs_blob(&fix.h) && shared.needs_blob(&fix.p));
    }

    #[test]
    fn the_default_storage_setting_never_enables_link_alone() {
        let mut fix = fixture(false);
        let board = fix.board.clone();
        assert_eq!(default_storage(&fix.core), Storage::Embed);
        assert_eq!(storage_for_import(&fix.core), Storage::Embed);
        fix.core.settings.set(SETTING_KEY, crate::settings::Value::Text("link".into())).unwrap();
        assert!(fix.core.settings.set(SETTING_KEY, crate::settings::Value::Text("zip".into())).is_err());
        assert_eq!(default_storage(&fix.core), Storage::Link);
        assert!(link_allowed(&fix.core, &board));
        assert_eq!(storage_for_import(&fix.core), Storage::Link);

        assert!(!link_allowed(&fix.core, "another-board"));
        for flip in [|c: &mut Core| c.caps.edit = false, |c: &mut Core| c.caps.media_bytes = false,
            |c: &mut Core| c.caps.folder_picker = false, |c: &mut Core| c.caps.library = false] {
            let saved = fix.core.caps;
            flip(&mut fix.core);
            assert!(!link_allowed(&fix.core, &board));
            assert_eq!(storage_for_import(&fix.core), Storage::Embed);
            fix.core.caps = saved;
        }
        assert!(link_allowed(&fix.core, &board));
    }

    #[test]
    fn owner_only_hosting_keeps_link_gate_open_but_offline_collaboration_closes_it() {
        let mut core = crate::access::tests::core(29);
        core.access.token = Some("confirmed-for-test".into());
        successful(library::create(&mut core, "Device sync", ""));
        let board = core.board_id().unwrap().to_owned();
        core.settings.set(SETTING_KEY, crate::settings::Value::Text("link".into())).unwrap();

        // Device sync hosts through this same entry point.
        successful(crate::sync::host(&mut core, &board));
        assert!(core.sync.sessions.contains_key(&board));
        assert!(crate::access::record(&core, &board).is_some());
        assert!(link_allowed(&core, &board));
        assert_eq!(storage_for_import(&core), Storage::Link);

        crate::access::ensure_role_link(&mut core, &board, crate::access::Role::Viewer).unwrap();
        core.sync.sessions.remove(&board);
        core.access.records.remove(&board);
        assert!(is_shared(&core, &board), "the stored collaboration link survives going offline");
        assert!(!link_allowed(&core, &board));
        assert_eq!(storage_for_import(&core), Storage::Embed);
    }
}
