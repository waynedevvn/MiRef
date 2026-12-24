//! Manage Images side of linked images: Embed ↔ Link conversion and folder repair.

use super::{
    ImportDone, ImportInput, ImportJob, ItemStorage, LinkEntry, LinkStatus, RelinkScanDone,
    RelinkScanJob, SourceError, StoredPath, WantedLink, text, trf_dyn,
};
use crate::i18n::tr;
use crate::{Core, Effect, library, sync};
use ref_editor::{Command, Kind, LinkedImage, Node};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Draft key for item ids waiting for a `link-file` or `link-folder` pick.
const LINK_TARGETS_KEY: &str = ":manageImages:linkTargets";
/// Draft key for an Embed → Link or Link → Embed confirmation waiting for Apply.
const LINK_CONFIRM_KEY: &str = ":manageImages:linkConfirm";
/// Draft key correlating an in-flight `Effect::ScanLinkedFolder` job with its mode.
const SCAN_PENDING_KEY: &str = ":manageImages:scanPending";
/// Draft key for same-name-different-hash repair candidates waiting for explicit consent.
const CHANGED_CONFIRM_KEY: &str = ":manageImages:changedConfirm";
/// Draft key correlating an in-flight `Effect::ImportLinkedImages` prepare job for Manage Images.
const PREPARE_PENDING_KEY: &str = ":manageImages:preparePending";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingTargets {
    board_id: String,
    ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ScanMode {
    Repair,
    Link,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingScan {
    board_id: String,
    job: u64,
    mode: ScanMode,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingLinkCandidate {
    item: String,
    hash: String,
    name: String,
    path: StoredPath,
    size: u64,
    mtime: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum PendingConfirmOp {
    Link {
        candidates: Vec<PendingLinkCandidate>,
        skipped: usize,
        failed: usize,
        truncated: bool,
    },
    Embed {
        ids: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingConfirm {
    board_id: String,
    op: PendingConfirmOp,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingChangedCandidate {
    item: String,
    binding: String,
    old_hash: String,
    new_hash: String,
    name: String,
    path: StoredPath,
    size: u64,
    mtime: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingChangedQueue {
    board_id: String,
    candidates: Vec<PendingChangedCandidate>,
    fixed: usize,
    skipped: usize,
    failed: usize,
    truncated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum PendingPrepare {
    Link {
        board_id: String,
        job: u64,
        candidates: Vec<PendingLinkCandidate>,
        skipped: usize,
        failed: usize,
        truncated: bool,
    },
    Changed {
        board_id: String,
        job: u64,
        candidate: PendingChangedCandidate,
    },
}

impl PendingPrepare {
    fn job(&self) -> u64 {
        match self {
            Self::Link { job, .. } | Self::Changed { job, .. } => *job,
        }
    }

    fn board_id(&self) -> &str {
        match self {
            Self::Link { board_id, .. } | Self::Changed { board_id, .. } => board_id,
        }
    }
}

/// Summary of a pending Embed ↔ Link confirmation shown in Manage Images.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfirmKind {
    /// Embed → Link confirmation text (L1).
    Link(String),
    /// Link → Embed confirmation text.
    Embed(String),
}

/// Summary of the next same-name-different-hash repair candidate awaiting consent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedPrompt {
    /// User-facing question naming the item.
    pub message: String,
    /// Number of candidates remaining including this one.
    pub remaining: usize,
}

fn read_draft<T: for<'de> Deserialize<'de>>(core: &Core, key: &str) -> Option<T> {
    serde_json::from_str(core.setting_drafts.get(key)?).ok()
}

fn write_draft<T: Serialize>(core: &mut Core, key: &str, value: &T) {
    if let Ok(json) = serde_json::to_string(value) {
        core.setting_drafts.insert(key.to_owned(), json);
    }
}

fn take_draft<T: for<'de> Deserialize<'de>>(core: &mut Core, key: &str) -> Option<T> {
    let raw = core.setting_drafts.remove(key)?;
    serde_json::from_str(&raw).ok()
}

fn count_notice(count: usize, one: &'static str, many: &'static str) -> String {
    let key = if count == 1 { one } else { many };
    trf_dyn(key, &[("count", &count.to_string())])
}

fn format_repair_result(fixed: usize, skipped: usize, failed: usize, truncated: bool) -> String {
    let mut msg = trf_dyn(
        text::REPAIR_RESULT,
        &[
            ("fixed", &fixed.to_string()),
            ("skipped", &skipped.to_string()),
            ("failed", &failed.to_string()),
        ],
    );
    if truncated {
        msg.push_str(" (…) ");
        msg.truncate(msg.trim_end().len());
    }
    msg
}

fn link_error_for_board(core: &Core, board_id: &str) -> String {
    let key = if super::is_shared(core, board_id) {
        text::ERR_SHARED
    } else {
        text::ERR_UNAVAILABLE
    };
    trf_dyn(key, &[])
}

fn is_linkable_kind(kind: Kind) -> bool {
    matches!(kind, Kind::Image | Kind::Gif)
}

/// Split explicit `selection` ids into editable `(embedded_ids, linked_ids)`.
/// Never expands an empty selection to all items and never truncates at the row cap.
pub fn explicit_linkable_ids(core: &Core, selection: &[String]) -> (Vec<String>, Vec<String>) {
    let Some(board) = core.board.as_ref() else {
        return (Vec::new(), Vec::new());
    };
    let mut embedded = Vec::new();
    let mut linked = Vec::new();
    let mut seen = BTreeSet::new();
    for id in selection {
        if !seen.insert(id.as_str()) {
            continue;
        }
        let Some(node) = board.committed(id) else {
            continue;
        };
        if node.locked || !is_linkable_kind(node.kind) || node.asset.is_none() {
            continue;
        }
        if node.linked_image.is_some() {
            linked.push(id.clone());
        } else {
            embedded.push(id.clone());
        }
    }
    (embedded, linked)
}

/// Active link confirmation prompt for the open board, if any.
pub fn pending_confirm(core: &Core) -> Option<ConfirmKind> {
    cut!();
    let board_id = core.board_id.as_deref()?;
    let pending: PendingConfirm = read_draft(core, LINK_CONFIRM_KEY)?;
    if pending.board_id != board_id {
        return None;
    }
    match pending.op {
        PendingConfirmOp::Link { candidates, .. } => {
            if candidates.is_empty() {
                return None;
            }
            Some(ConfirmKind::Link(count_notice(
                candidates.len(),
                text::CONFIRM_LINK_ONE,
                text::CONFIRM_LINK_MANY,
            )))
        }
        PendingConfirmOp::Embed { ids } => {
            if ids.is_empty() {
                return None;
            }
            Some(ConfirmKind::Embed(count_notice(
                ids.len(),
                text::CONFIRM_EMBED_ONE,
                text::CONFIRM_EMBED_MANY,
            )))
        }
    }
}

/// Next same-name-different-hash repair candidate awaiting explicit consent, if any.
pub fn pending_changed(core: &Core) -> Option<ChangedPrompt> {
    cut!();
    let board_id = core.board_id.as_deref()?;
    if matches!(
        read_draft::<PendingPrepare>(core, PREPARE_PENDING_KEY),
        Some(PendingPrepare::Changed { board_id: ref prep_board, .. }) if prep_board == board_id
    ) {
        return None;
    }
    let queue: PendingChangedQueue = read_draft(core, CHANGED_CONFIRM_KEY)?;
    if queue.board_id != board_id {
        return None;
    }
    let first = queue.candidates.first()?;
    Some(ChangedPrompt {
        message: trf_dyn(text::CHANGED_CANDIDATE, &[("name", &first.name)]),
        remaining: queue.candidates.len(),
    })
}

/// Whether any link conversion or repair confirmation is currently open.
pub fn has_pending_prompt(core: &Core) -> bool {
    pending_confirm(core).is_some() || pending_changed(core).is_some()
}

/// Cancel all pending Manage Images link/repair drafts and stop any active scan or prepare job.
pub fn cancel_pending(core: &mut Core) -> Vec<Effect> {
    cut!();
    core.setting_drafts.remove(LINK_TARGETS_KEY);
    core.setting_drafts.remove(LINK_CONFIRM_KEY);
    core.setting_drafts.remove(CHANGED_CONFIRM_KEY);
    let mut effects = Vec::new();
    if let Some(scan) = take_draft::<PendingScan>(core, SCAN_PENDING_KEY)
        && core.linked.live_jobs.remove(&scan.job)
    {
        effects.push(Effect::CancelLinkedJob(scan.job));
    }
    if let Some(prep) = take_draft::<PendingPrepare>(core, PREPARE_PENDING_KEY)
        && core.linked.live_jobs.remove(&prep.job())
    {
        effects.push(Effect::CancelLinkedJob(prep.job()));
    }
    effects
}

/// Linked items on the open board that need repair (Missing, Changed, or PreviewOnly when Link is
/// allowed on this device/board).
pub fn wanted_links(core: &Core) -> Vec<WantedLink> {
    cut!();
    let Some(board_id) = core.board_id.as_deref() else {
        return Vec::new();
    };
    if !super::link_allowed(core, board_id) {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in board.items() {
        let Some(node) = board.committed(&item.id) else {
            continue;
        };
        let Some(link) = node.linked_image.as_ref() else {
            continue;
        };
        if node.asset.as_deref() != Some(link.for_asset.as_str()) {
            continue;
        }
        let needs_repair = matches!(
            super::storage_of(core, node),
            ItemStorage::Linked(LinkStatus::Missing | LinkStatus::Changed) | ItemStorage::PreviewOnly
        );
        if !needs_repair {
            continue;
        }
        let entry = core.linked.file.entry_for_node(node);
        let asset = core.library.assets.get(&link.for_asset);
        let name = entry
            .map(|e| e.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| asset.map(|a| a.name.clone()).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| node.name.clone());
        let size = entry
            .map(|e| e.size)
            .or_else(|| asset.map(|a| a.size))
            .unwrap_or(0);
        out.push(WantedLink {
            binding: link.binding.clone(),
            item: node.id.clone(),
            asset: link.for_asset.clone(),
            name,
            size,
        });
    }
    out
}

/// Start a folder scan to repair Missing/Changed/PreviewOnly linked items.
pub fn start_repair_scan(core: &mut Core, folder: &str) -> Vec<Effect> {
    cut!();
    if folder.is_empty() {
        return Vec::new();
    }
    let Some(board_id) = core.board_id.clone() else {
        return Vec::new();
    };
    if !super::link_allowed(core, &board_id) {
        return Vec::new();
    }
    let wanted = wanted_links(core);
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut effects = Vec::new();
    if let Some(prev) = take_draft::<PendingScan>(core, SCAN_PENDING_KEY)
        && core.linked.live_jobs.remove(&prev.job)
    {
        effects.push(Effect::CancelLinkedJob(prev.job));
    }
    let job = core.linked.start_job();
    write_draft(
        core,
        SCAN_PENDING_KEY,
        &PendingScan {
            board_id: board_id.clone(),
            job,
            mode: ScanMode::Repair,
        },
    );
    effects.push(Effect::ScanLinkedFolder(RelinkScanJob {
        job,
        board_id,
        folder: PathBuf::from(folder),
        wanted,
        max_file_bytes: core.media_limits.max_file_bytes,
    }));
    effects
}

/// Start Embed → Link for the explicit editable embedded image selection `selection`.
/// One image opens a file picker; multiple images open a folder picker.
pub fn start_link_selected(core: &mut Core, selection: &[String]) -> Vec<Effect> {
    cut!();
    let Some(board_id) = core.board_id.clone() else {
        return Vec::new();
    };
    if !super::link_allowed(core, &board_id) {
        return vec![Effect::Error(link_error_for_board(core, &board_id)), Effect::View];
    }
    let (embedded, _) = explicit_linkable_ids(core, selection);
    if embedded.is_empty() {
        return vec![Effect::Notice(tr("Nothing to change").into_owned()), Effect::View];
    }
    core.setting_drafts.remove(LINK_CONFIRM_KEY);
    write_draft(
        core,
        LINK_TARGETS_KEY,
        &PendingTargets {
            board_id,
            ids: embedded.clone(),
        },
    );
    if embedded.len() == 1 {
        let extensions: Vec<String> = crate::media::MEDIA_EXTENSIONS
            .iter()
            .filter(|ext| !matches!(**ext, "mp4" | "webm"))
            .map(|ext| (*ext).to_owned())
            .collect();
        vec![Effect::PickFile {
            purpose: super::PICK_FILE_PURPOSE.into(),
            extensions,
        }]
    } else {
        vec![Effect::PickFolder {
            purpose: super::PICK_FOLDER_PURPOSE.into(),
        }]
    }
}

/// Start Link → Embed confirmation for the explicit editable linked image selection `selection`.
pub fn stage_embed_selected(core: &mut Core, selection: &[String]) -> Vec<Effect> {
    cut!();
    if !core.caps.edit || sync::read_only(core) {
        return vec![Effect::Error(tr("View only").into_owned()), Effect::View];
    }
    let Some(board_id) = core.board_id.clone() else {
        return Vec::new();
    };
    let (_, linked) = explicit_linkable_ids(core, selection);
    if linked.is_empty() {
        return vec![Effect::Notice(tr("Nothing to change").into_owned()), Effect::View];
    }
    core.setting_drafts.remove(LINK_TARGETS_KEY);
    core.setting_drafts.remove(CHANGED_CONFIRM_KEY);
    write_draft(
        core,
        LINK_CONFIRM_KEY,
        &PendingConfirm {
            board_id,
            op: PendingConfirmOp::Embed { ids: linked },
        },
    );
    vec![Effect::View]
}

/// A folder was picked for Embed → Link (`PICK_FOLDER_PURPOSE`).
pub fn on_link_folder_picked(core: &mut Core, folder: &str) -> Vec<Effect> {
    cut!();
    let Some(targets) = take_draft::<PendingTargets>(core, LINK_TARGETS_KEY) else {
        return Vec::new();
    };
    if folder.is_empty() || core.board_id.as_deref() != Some(targets.board_id.as_str()) {
        return Vec::new();
    }
    let board_id = targets.board_id;
    if !super::link_allowed(core, &board_id) {
        return vec![Effect::Error(link_error_for_board(core, &board_id)), Effect::View];
    }
    let Some(board) = core.board.as_ref() else {
        return Vec::new();
    };
    let mut wanted = Vec::new();
    for id in &targets.ids {
        let Some(node) = board.committed(id) else {
            continue;
        };
        if node.locked || node.linked_image.is_some() || !is_linkable_kind(node.kind) {
            continue;
        }
        let Some(hash) = node.asset.as_deref() else {
            continue;
        };
        let asset = core.library.assets.get(hash);
        let name = asset
            .map(|a| a.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| node.name.clone());
        let size = asset.map(|a| a.size).unwrap_or(0);
        wanted.push(WantedLink {
            binding: id.clone(),
            item: id.clone(),
            asset: hash.to_owned(),
            name,
            size,
        });
    }
    if wanted.is_empty() {
        return vec![Effect::Notice(tr("Nothing to change").into_owned()), Effect::View];
    }
    let mut effects = Vec::new();
    if let Some(prev) = take_draft::<PendingScan>(core, SCAN_PENDING_KEY)
        && core.linked.live_jobs.remove(&prev.job)
    {
        effects.push(Effect::CancelLinkedJob(prev.job));
    }
    let job = core.linked.start_job();
    write_draft(
        core,
        SCAN_PENDING_KEY,
        &PendingScan {
            board_id: board_id.clone(),
            job,
            mode: ScanMode::Link,
        },
    );
    effects.push(Effect::ScanLinkedFolder(RelinkScanJob {
        job,
        board_id,
        folder: PathBuf::from(folder),
        wanted,
        max_file_bytes: core.media_limits.max_file_bytes,
    }));
    effects
}

/// A single local file was picked for Embed → Link (`PICK_FILE_PURPOSE`).
/// Verifies hash H before staging the L1 confirmation (never links a different file or managed path).
#[cfg(not(target_arch = "wasm32"))]
pub fn on_file_path_picked(core: &mut Core, path: &Path) -> Vec<Effect> {
    cut!();
    let Some(targets) = take_draft::<PendingTargets>(core, LINK_TARGETS_KEY) else {
        return Vec::new();
    };
    if core.board_id.as_deref() != Some(targets.board_id.as_str()) {
        return Vec::new();
    }
    let board_id = targets.board_id;
    if !super::link_allowed(core, &board_id) {
        return vec![Effect::Error(link_error_for_board(core, &board_id)), Effect::View];
    }
    if targets.ids.len() != 1 {
        return Vec::new();
    }
    let item_id = &targets.ids[0];
    let (hash, name) = {
        let Some(board) = core.board.as_ref() else {
            return Vec::new();
        };
        let Some(node) = board.committed(item_id) else {
            return Vec::new();
        };
        if node.locked || node.linked_image.is_some() || !is_linkable_kind(node.kind) {
            return vec![Effect::Notice(tr("Nothing to change").into_owned()), Effect::View];
        }
        let Some(hash) = node.asset.clone() else {
            return Vec::new();
        };
        let name = core
            .library
            .assets
            .get(&hash)
            .map(|a| a.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| node.name.clone());
        (hash, name)
    };
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return vec![Effect::Error(SourceError::Missing.message(&name)), Effect::View];
    }
    if !matches!(super::is_managed_source(core, path), Ok(false)) {
        return vec![Effect::Error(trf_dyn(text::ERR_NOT_LINKED, &[("name", &name)])), Effect::View];
    }
    let (found_hash, size, mtime) = match super::hash_source(path, core.media_limits.max_file_bytes) {
        Ok(res) => res,
        Err(err) => return vec![Effect::Error(err.message(&name)), Effect::View],
    };
    if found_hash != hash {
        return vec![Effect::Error(SourceError::Changed.message(&name)), Effect::View];
    }
    core.setting_drafts.remove(CHANGED_CONFIRM_KEY);
    write_draft(
        core,
        LINK_CONFIRM_KEY,
        &PendingConfirm {
            board_id,
            op: PendingConfirmOp::Link {
                candidates: vec![PendingLinkCandidate {
                    item: item_id.clone(),
                    hash,
                    name,
                    path: StoredPath::from_path(path),
                    size,
                    mtime,
                }],
                skipped: 0,
                failed: 0,
                truncated: false,
            },
        },
    );
    vec![Effect::View]
}

/// Web builds have no local filesystem sources.
#[cfg(target_arch = "wasm32")]
pub fn on_file_path_picked(_core: &mut Core, _path: &Path) -> Vec<Effect> {
    cut!();
    Vec::new()
}

/// A repair or link-batch folder scan arrived.
pub fn on_scanned(core: &mut Core, done: RelinkScanDone) -> Vec<Effect> {
    cut!();
    if core.board_id.as_deref() != Some(done.board_id.as_str()) {
        return Vec::new();
    }
    let Some(pending) = read_draft::<PendingScan>(core, SCAN_PENDING_KEY) else {
        return Vec::new();
    };
    if pending.board_id != done.board_id || pending.job != done.job {
        return Vec::new();
    }
    core.setting_drafts.remove(SCAN_PENDING_KEY);
    if !core.linked.live_jobs.remove(&done.job) {
        return Vec::new();
    }
    if !super::link_allowed(core, &done.board_id) {
        return vec![Effect::Error(link_error_for_board(core, &done.board_id)), Effect::View];
    }
    match pending.mode {
        ScanMode::Link => on_link_scanned(core, done),
        ScanMode::Repair => on_repair_scanned(core, done),
    }
}

fn on_link_scanned(core: &mut Core, done: RelinkScanDone) -> Vec<Effect> {
    let mut candidates = Vec::new();
    let mut skipped = done.not_found.len() + done.changed.len();
    for hit in done.verified {
        let Some(node) = core.board.as_ref().and_then(|b| b.committed(&hit.binding)) else {
            skipped += 1;
            continue;
        };
        if node.locked || node.linked_image.is_some() || !is_linkable_kind(node.kind) {
            skipped += 1;
            continue;
        }
        let Some(hash) = node.asset.as_deref() else {
            skipped += 1;
            continue;
        };
        if hash != hit.hash {
            skipped += 1;
            continue;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !matches!(super::is_managed_source(core, &hit.path), Ok(false)) {
            skipped += 1;
            continue;
        }
        let name = core
            .library
            .assets
            .get(hash)
            .map(|a| a.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| super::import::basename(&hit.path));
        candidates.push(PendingLinkCandidate {
            item: hit.binding,
            hash: hit.hash,
            name,
            path: StoredPath::from_path(&hit.path),
            size: hit.size,
            mtime: hit.mtime,
        });
    }
    if candidates.is_empty() {
        let msg = format_repair_result(0, skipped, 0, done.truncated);
        return vec![Effect::Notice(msg), Effect::View];
    }
    core.setting_drafts.remove(CHANGED_CONFIRM_KEY);
    write_draft(
        core,
        LINK_CONFIRM_KEY,
        &PendingConfirm {
            board_id: done.board_id,
            op: PendingConfirmOp::Link {
                candidates,
                skipped,
                failed: 0,
                truncated: done.truncated,
            },
        },
    );
    vec![Effect::View]
}

fn find_item_for_binding(core: &Core, binding: &str) -> Option<(Node, LinkedImage)> {
    let board = core.board.as_ref()?;
    for item in board.items() {
        let Some(node) = board.committed(&item.id) else {
            continue;
        };
        let Some(link) = node.linked_image.as_ref() else {
            continue;
        };
        if link.binding == binding && node.asset.as_deref() == Some(link.for_asset.as_str()) {
            return Some((node.clone(), link.clone()));
        }
    }
    None
}

fn on_repair_scanned(core: &mut Core, done: RelinkScanDone) -> Vec<Effect> {
    let board_id = done.board_id;
    let mut fixed = 0usize;
    let mut skipped = done.not_found.len();
    let mut failed = 0usize;
    let mut updated_nodes: Vec<Node> = Vec::new();
    let mut verified_bindings: Vec<(String, (u64, i64))> = Vec::new();
    let mut old_paths: BTreeSet<String> = core.linked.paths.keys().cloned().collect();
    let mut effects = Vec::new();

    for hit in done.verified {
        let Some((mut node, mut link)) = find_item_for_binding(core, &hit.binding) else {
            skipped += 1;
            continue;
        };
        if hit.hash != link.for_asset {
            failed += 1;
            continue;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !matches!(super::is_managed_source(core, &hit.path), Ok(false)) {
            failed += 1;
            continue;
        }
        let name = core
            .linked
            .file
            .entry_for_node(&node)
            .map(|e| e.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| core.library.assets.get(&link.for_asset).map(|a| a.name.clone()).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| super::import::basename(&hit.path));
        let new_binding = match core.board.as_mut() {
            Some(board) => board.new_id(),
            None => break,
        };
        let entry = LinkEntry {
            item: node.id.clone(),
            asset: link.for_asset.clone(),
            preview: link.preview.clone(),
            name,
            path: StoredPath::from_path(&hit.path),
            size: hit.size,
            mtime: hit.mtime,
        };
        let stat = (hit.size, hit.mtime);
        if let Err(err) = super::commit_link(core, &board_id, &new_binding, entry, stat) {
            effects.push(Effect::Error(err.to_string()));
            failed += 1;
            continue;
        }
        link.binding = new_binding.clone();
        node.linked_image = Some(link);
        verified_bindings.push((new_binding, stat));
        updated_nodes.push(node);
        fixed += 1;
    }

    if !updated_nodes.is_empty() {
        let commit = core.commit_board(Command::Put { items: updated_nodes });
        let had_error = commit.iter().any(|e| matches!(e, Effect::Error(_)));
        effects.extend(commit);
        if !had_error {
            core.linked.active = super::active_bindings(core);
            for (binding, stat) in verified_bindings {
                if core.linked.active.contains(&binding) {
                    core.linked.status.insert(binding.clone(), LinkStatus::Ok);
                    core.linked.verified.insert(binding, stat);
                }
            }
            core.linked.rebuild_paths();
            old_paths.extend(core.linked.paths.keys().cloned());
            effects.extend(super::display::invalidate(core, |hash| old_paths.contains(hash)));
        }
    }

    let mut changed_queue = Vec::new();
    for cand in done.changed {
        let Some((node, link)) = find_item_for_binding(core, &cand.binding) else {
            skipped += 1;
            continue;
        };
        let name = core
            .linked
            .file
            .entry_for_node(&node)
            .map(|e| e.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| core.library.assets.get(&link.for_asset).map(|a| a.name.clone()).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| super::import::basename(&cand.path));
        changed_queue.push(PendingChangedCandidate {
            item: node.id,
            binding: cand.binding,
            old_hash: link.for_asset,
            new_hash: cand.hash,
            name,
            path: StoredPath::from_path(&cand.path),
            size: cand.size,
            mtime: cand.mtime,
        });
    }

    let has_changed = !changed_queue.is_empty();
    if has_changed {
        write_draft(
            core,
            CHANGED_CONFIRM_KEY,
            &PendingChangedQueue {
                board_id,
                candidates: changed_queue,
                fixed,
                skipped,
                failed,
                truncated: done.truncated,
            },
        );
    } else {
        core.setting_drafts.remove(CHANGED_CONFIRM_KEY);
    }

    if fixed > 0 || !has_changed {
        let msg = format_repair_result(fixed, skipped, failed, done.truncated);
        effects.push(Effect::Notice(msg));
    }
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

/// Apply the currently staged Embed → Link or Link → Embed confirmation.
pub fn confirm_apply(core: &mut Core) -> Vec<Effect> {
    cut!();
    let Some(pending) = take_draft::<PendingConfirm>(core, LINK_CONFIRM_KEY) else {
        return Vec::new();
    };
    if core.board_id.as_deref() != Some(pending.board_id.as_str()) {
        return Vec::new();
    }
    match pending.op {
        PendingConfirmOp::Embed { ids } => match super::embed_items(core, &ids) {
            Ok(mut effects) => {
                if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
                    effects.push(Effect::Notice(count_notice(
                        ids.len(),
                        text::DONE_EMBEDDED_ONE,
                        text::DONE_EMBEDDED_MANY,
                    )));
                }
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                effects
            }
            Err(err) => vec![Effect::Error(err.to_string()), Effect::View],
        },
        PendingConfirmOp::Link {
            candidates,
            skipped,
            failed,
            truncated,
        } => apply_link_candidates(core, &pending.board_id, candidates, skipped, failed, truncated),
    }
}

fn link_result_effects(
    mut effects: Vec<Effect>,
    linked: usize,
    skipped: usize,
    failed: usize,
    truncated: bool,
) -> Vec<Effect> {
    if linked > 0 {
        let mut msg = count_notice(linked, text::DONE_LINKED_ONE, text::DONE_LINKED_MANY);
        if skipped > 0 || failed > 0 || truncated {
            msg.push(' ');
            msg.push_str(&format_repair_result(linked, skipped, failed, truncated));
        }
        effects.push(Effect::Notice(msg));
    } else if skipped > 0 || failed > 0 {
        effects.push(Effect::Notice(format_repair_result(0, skipped, failed, truncated)));
    }
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

fn cancel_pending_prepare(core: &mut Core, effects: &mut Vec<Effect>) {
    if let Some(prev) = take_draft::<PendingPrepare>(core, PREPARE_PENDING_KEY)
        && core.linked.live_jobs.remove(&prev.job())
    {
        effects.push(Effect::CancelLinkedJob(prev.job()));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_link_candidates(
    core: &mut Core,
    board_id: &str,
    candidates: Vec<PendingLinkCandidate>,
    skipped: usize,
    mut failed: usize,
    truncated: bool,
) -> Vec<Effect> {
    if !super::link_allowed(core, board_id) {
        return vec![Effect::Error(link_error_for_board(core, board_id)), Effect::View];
    }
    let mut effects = Vec::new();
    let mut valid = Vec::new();
    let mut inputs = Vec::new();

    for cand in candidates {
        let Some(node) = core.board.as_ref().and_then(|b| b.committed(&cand.item)) else {
            failed += 1;
            continue;
        };
        if node.locked
            || node.linked_image.is_some()
            || !is_linkable_kind(node.kind)
            || node.asset.as_deref() != Some(cand.hash.as_str())
        {
            failed += 1;
            continue;
        }
        let Some(path) = cand.path.to_path() else {
            failed += 1;
            continue;
        };
        if !matches!(super::is_managed_source(core, &path), Ok(false)) {
            effects.push(Effect::Error(trf_dyn(text::ERR_NOT_LINKED, &[("name", &cand.name)])));
            failed += 1;
            continue;
        }
        let index = valid.len();
        inputs.push(ImportInput {
            index,
            path,
            name: cand.name.clone(),
        });
        valid.push(cand);
    }

    if valid.is_empty() {
        return link_result_effects(effects, 0, skipped, failed, truncated);
    }

    cancel_pending_prepare(core, &mut effects);
    let job = core.linked.start_job();
    core.linked.manage_jobs.insert(job);
    write_draft(
        core,
        PREPARE_PENDING_KEY,
        &PendingPrepare::Link {
            board_id: board_id.to_owned(),
            job,
            candidates: valid,
            skipped,
            failed,
            truncated,
        },
    );
    effects.push(Effect::ImportLinkedImages(ImportJob {
        job,
        board_id: board_id.to_owned(),
        inputs,
        max_file_bytes: core.media_limits.max_file_bytes,
        max_pixels: core.media_limits.max_pixels,
        at: None,
    }));
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

#[cfg(target_arch = "wasm32")]
fn apply_link_candidates(
    _core: &mut Core,
    _board_id: &str,
    _candidates: Vec<PendingLinkCandidate>,
    _skipped: usize,
    _failed: usize,
    _truncated: bool,
) -> Vec<Effect> {
    vec![Effect::Error(trf_dyn(text::ERR_UNAVAILABLE, &[])), Effect::View]
}

/// Accept or skip the next same-name-different-hash repair candidate.
pub fn resolve_changed_candidate(core: &mut Core, accept: bool) -> Vec<Effect> {
    cut!();
    let Some(board_id) = core.board_id.clone() else {
        return Vec::new();
    };
    if matches!(
        read_draft::<PendingPrepare>(core, PREPARE_PENDING_KEY),
        Some(PendingPrepare::Changed { board_id: ref prep_board, .. }) if prep_board == &board_id
    ) {
        return Vec::new();
    }
    let Some(mut queue) = take_draft::<PendingChangedQueue>(core, CHANGED_CONFIRM_KEY) else {
        return Vec::new();
    };
    if board_id != queue.board_id || queue.candidates.is_empty() {
        return Vec::new();
    }
    let cand = queue.candidates.remove(0);
    let mut effects = Vec::new();
    if accept {
        match start_changed_prepare(core, &queue.board_id, cand) {
            Ok(fx) => {
                write_draft(core, CHANGED_CONFIRM_KEY, &queue);
                effects.extend(fx);
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                return effects;
            }
            Err(err) => {
                queue.failed += 1;
                effects.push(Effect::Error(err.to_string()));
            }
        }
    } else {
        queue.skipped += 1;
    }

    if !queue.candidates.is_empty() {
        write_draft(core, CHANGED_CONFIRM_KEY, &queue);
    } else {
        let msg = format_repair_result(queue.fixed, queue.skipped, queue.failed, queue.truncated);
        effects.push(Effect::Notice(msg));
    }
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

#[cfg(not(target_arch = "wasm32"))]
fn start_changed_prepare(
    core: &mut Core,
    board_id: &str,
    cand: PendingChangedCandidate,
) -> anyhow::Result<Vec<Effect>> {
    use anyhow::{Context, ensure};
    ensure!(super::link_allowed(core, board_id), "{}", link_error_for_board(core, board_id));
    let node = core
        .board
        .as_ref()
        .and_then(|b| b.committed(&cand.item))
        .context("Item not found")?;
    ensure!(!node.locked, "Unlock item first");
    let link = node.linked_image.as_ref().context("Item is no longer linked")?;
    ensure!(
        link.binding == cand.binding && node.asset.as_deref() == Some(cand.old_hash.as_str()),
        "Item changed while waiting for confirmation"
    );
    let path = cand.path.to_path().context(SourceError::Missing.message(&cand.name))?;
    ensure!(
        matches!(super::is_managed_source(core, &path), Ok(false)),
        "{}",
        trf_dyn(text::ERR_NOT_LINKED, &[("name", &cand.name)])
    );
    let mut effects = Vec::new();
    cancel_pending_prepare(core, &mut effects);
    let job = core.linked.start_job();
    core.linked.manage_jobs.insert(job);
    let name = cand.name.clone();
    write_draft(
        core,
        PREPARE_PENDING_KEY,
        &PendingPrepare::Changed {
            board_id: board_id.to_owned(),
            job,
            candidate: cand,
        },
    );
    effects.push(Effect::ImportLinkedImages(ImportJob {
        job,
        board_id: board_id.to_owned(),
        inputs: vec![ImportInput {
            index: 0,
            path,
            name,
        }],
        max_file_bytes: core.media_limits.max_file_bytes,
        max_pixels: core.media_limits.max_pixels,
        at: None,
    }));
    Ok(effects)
}

#[cfg(target_arch = "wasm32")]
fn start_changed_prepare(
    _core: &mut Core,
    _board_id: &str,
    _cand: PendingChangedCandidate,
) -> anyhow::Result<Vec<Effect>> {
    anyhow::bail!("{}", trf_dyn(text::ERR_UNAVAILABLE, &[]))
}

/// Apply the worker's prepared result for an Embed → Link batch or a Changed repair candidate.
pub(super) fn on_prepared(core: &mut Core, done: ImportDone) -> Vec<Effect> {
    cut!();
    let Some(pending) = read_draft::<PendingPrepare>(core, PREPARE_PENDING_KEY) else {
        return Vec::new();
    };
    if pending.job() != done.job {
        return Vec::new();
    }
    core.setting_drafts.remove(PREPARE_PENDING_KEY);
    if pending.board_id() != done.board_id
        || core.board_id.as_deref() != Some(done.board_id.as_str())
        || !core.linked.live_jobs.remove(&done.job)
    {
        return Vec::new();
    }
    match pending {
        PendingPrepare::Link {
            board_id,
            candidates,
            skipped,
            failed,
            truncated,
            ..
        } => {
            if !super::link_allowed(core, &board_id) {
                return vec![Effect::Error(link_error_for_board(core, &board_id)), Effect::View];
            }
            finish_link_candidates(core, &board_id, candidates, skipped, failed, truncated, done)
        }
        PendingPrepare::Changed {
            board_id,
            candidate,
            ..
        } => {
            let mut effects = Vec::new();
            let outcome = finish_changed_candidate(core, &board_id, &candidate, done);
            let mut queue = take_draft::<PendingChangedQueue>(core, CHANGED_CONFIRM_KEY)
                .filter(|q| q.board_id == board_id);
            match outcome {
                Ok(fx) => {
                    if let Some(q) = queue.as_mut() {
                        q.fixed += 1;
                    }
                    effects.extend(fx);
                }
                Err(err) => {
                    if let Some(q) = queue.as_mut() {
                        q.failed += 1;
                    }
                    effects.push(Effect::Error(err.to_string()));
                }
            }
            if let Some(q) = queue {
                if !q.candidates.is_empty() {
                    write_draft(core, CHANGED_CONFIRM_KEY, &q);
                } else {
                    let msg = format_repair_result(q.fixed, q.skipped, q.failed, q.truncated);
                    effects.push(Effect::Notice(msg));
                }
            }
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            effects
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn finish_link_candidates(
    core: &mut Core,
    board_id: &str,
    candidates: Vec<PendingLinkCandidate>,
    skipped: usize,
    mut failed: usize,
    truncated: bool,
    done: ImportDone,
) -> Vec<Effect> {
    let mut effects = Vec::new();
    for failure in done.failed {
        effects.push(Effect::Error(failure.message));
        failed += 1;
    }
    let mut updated_nodes = Vec::new();
    let mut verified_bindings = Vec::new();
    let mut catalog_changed = false;
    let mut linked = 0usize;

    for prepared in done.links {
        let Some(cand) = candidates.get(prepared.index) else {
            failed += 1;
            continue;
        };
        let Some(mut node) = core.board.as_ref().and_then(|b| b.committed(&cand.item)).cloned() else {
            failed += 1;
            continue;
        };
        if node.locked
            || node.linked_image.is_some()
            || !is_linkable_kind(node.kind)
            || node.asset.as_deref() != Some(cand.hash.as_str())
        {
            failed += 1;
            continue;
        }
        let Some(path) = cand.path.to_path() else {
            failed += 1;
            continue;
        };
        if prepared.path != path
            || !super::import::valid_prepared_link(core, &prepared)
            || !matches!(super::is_managed_source(core, &path), Ok(false))
        {
            effects.push(Effect::Error(trf_dyn(text::ERR_NOT_LINKED, &[("name", &cand.name)])));
            failed += 1;
            continue;
        }
        if prepared.hash != cand.hash {
            effects.push(Effect::Error(SourceError::Changed.message(&cand.name)));
            failed += 1;
            continue;
        }
        let preview_dims = match library::probe_media(&prepared.preview) {
            Some((mime, pw, ph)) if mime == "image/png" && pw > 0.0 && ph > 0.0 => (pw, ph),
            _ => {
                effects.push(Effect::Error(trf_dyn(text::ERR_NOT_LINKED, &[("name", &cand.name)])));
                failed += 1;
                continue;
            }
        };
        if library::publish_blob(core, Some(board_id), &prepared.preview_hash, &prepared.preview).is_err() {
            effects.push(Effect::Error(trf_dyn(text::ERR_NOT_LINKED, &[("name", &cand.name)])));
            failed += 1;
            continue;
        }
        let binding = match core.board.as_mut() {
            Some(board) => board.new_id(),
            None => break,
        };
        let entry = LinkEntry {
            item: node.id.clone(),
            asset: prepared.hash.clone(),
            preview: prepared.preview_hash.clone(),
            name: prepared.name.clone(),
            path: StoredPath::from_path(&path),
            size: prepared.size,
            mtime: prepared.mtime,
        };
        let stat = (prepared.size, prepared.mtime);
        if let Err(err) = super::commit_link(core, board_id, &binding, entry, stat) {
            effects.push(Effect::Error(err.to_string()));
            failed += 1;
            continue;
        }
        if prepared.preview_hash != prepared.hash
            && !core.library.assets.contains_key(&prepared.preview_hash)
        {
            core.library.assets.insert(
                prepared.preview_hash.clone(),
                library::Asset {
                    id: prepared.preview_hash.clone(),
                    name: String::new(),
                    mime: "image/png".into(),
                    size: prepared.preview.len() as u64,
                    width: preview_dims.0,
                    height: preview_dims.1,
                    duration: None,
                    poster: None,
                    storage: "native".into(),
                    dhash: None,
                    animated: false,
                },
            );
            catalog_changed = true;
        }
        node.linked_image = Some(LinkedImage {
            for_asset: prepared.hash,
            preview: prepared.preview_hash,
            binding: binding.clone(),
        });
        verified_bindings.push((binding, stat));
        updated_nodes.push(node);
        linked += 1;
    }

    if catalog_changed && let Err(err) = library::flush_assets(core) {
        effects.push(Effect::Error(err.to_string()));
    }
    if !updated_nodes.is_empty() {
        let old_paths: BTreeSet<String> = core.linked.paths.keys().cloned().collect();
        let commit = core.commit_board(Command::Put { items: updated_nodes });
        let had_error = commit.iter().any(|e| matches!(e, Effect::Error(_)));
        effects.extend(commit);
        if !had_error {
            core.linked.active = super::active_bindings(core);
            for (binding, stat) in verified_bindings {
                if core.linked.active.contains(&binding) {
                    core.linked.status.insert(binding.clone(), LinkStatus::Ok);
                    core.linked.verified.insert(binding, stat);
                }
            }
            core.linked.rebuild_paths();
            effects.extend(super::display::invalidate(core, |hash| {
                old_paths.contains(hash) || core.linked.paths.contains_key(hash)
            }));
        }
    }
    link_result_effects(effects, linked, skipped, failed, truncated)
}

#[cfg(target_arch = "wasm32")]
fn finish_link_candidates(
    _core: &mut Core,
    _board_id: &str,
    _candidates: Vec<PendingLinkCandidate>,
    _skipped: usize,
    _failed: usize,
    _truncated: bool,
    _done: ImportDone,
) -> Vec<Effect> {
    vec![Effect::Error(trf_dyn(text::ERR_UNAVAILABLE, &[])), Effect::View]
}

#[cfg(not(target_arch = "wasm32"))]
fn finish_changed_candidate(
    core: &mut Core,
    board_id: &str,
    cand: &PendingChangedCandidate,
    mut done: ImportDone,
) -> anyhow::Result<Vec<Effect>> {
    use anyhow::{Context, ensure};
    ensure!(super::link_allowed(core, board_id), "{}", link_error_for_board(core, board_id));
    if let Some(failure) = done.failed.into_iter().next() {
        anyhow::bail!("{}", failure.message);
    }
    ensure!(done.links.len() == 1, "{}", trf_dyn(text::ERR_NOT_LINKED, &[("name", &cand.name)]));
    let prepared = done.links.remove(0);
    let mut node = core
        .board
        .as_ref()
        .and_then(|b| b.committed(&cand.item))
        .cloned()
        .context("Item not found")?;
    ensure!(!node.locked, "Unlock item first");
    let link = node.linked_image.as_ref().context("Item is no longer linked")?;
    ensure!(
        link.binding == cand.binding && node.asset.as_deref() == Some(cand.old_hash.as_str()),
        "Item changed while waiting for confirmation"
    );
    let path = cand.path.to_path().context(SourceError::Missing.message(&cand.name))?;
    ensure!(
        prepared.path == path
            && super::import::valid_prepared_link(core, &prepared)
            && matches!(super::is_managed_source(core, &path), Ok(false)),
        "{}",
        trf_dyn(text::ERR_NOT_LINKED, &[("name", &cand.name)])
    );
    ensure!(prepared.hash == cand.new_hash, "{}", SourceError::Changed.message(&cand.name));
    let preview_dims = match library::probe_media(&prepared.preview) {
        Some((mime, pw, ph)) if mime == "image/png" && pw > 0.0 && ph > 0.0 => (pw, ph),
        _ => anyhow::bail!("{}", trf_dyn(text::ERR_NOT_LINKED, &[("name", &cand.name)])),
    };
    library::publish_blob(core, Some(board_id), &prepared.preview_hash, &prepared.preview)?;
    let new_binding = core.board.as_mut().context("No board is open.")?.new_id();
    let entry = LinkEntry {
        item: node.id.clone(),
        asset: prepared.hash.clone(),
        preview: prepared.preview_hash.clone(),
        name: prepared.name.clone(),
        path: StoredPath::from_path(&path),
        size: prepared.size,
        mtime: prepared.mtime,
    };
    let stat = (prepared.size, prepared.mtime);
    super::commit_link(core, board_id, &new_binding, entry, stat)?;

    let mut catalog_changed = false;
    if !core.library.assets.contains_key(&prepared.hash) {
        core.library.assets.insert(
            prepared.hash.clone(),
            library::Asset {
                id: prepared.hash.clone(),
                name: prepared.name.clone(),
                mime: prepared.mime.clone(),
                size: prepared.size,
                width: prepared.width,
                height: prepared.height,
                duration: None,
                poster: None,
                storage: "native".into(),
                dhash: prepared.dhash,
                animated: prepared.animated,
            },
        );
        catalog_changed = true;
    }
    if prepared.preview_hash != prepared.hash && !core.library.assets.contains_key(&prepared.preview_hash) {
        core.library.assets.insert(
            prepared.preview_hash.clone(),
            library::Asset {
                id: prepared.preview_hash.clone(),
                name: String::new(),
                mime: "image/png".into(),
                size: prepared.preview.len() as u64,
                width: preview_dims.0,
                height: preview_dims.1,
                duration: None,
                poster: None,
                storage: "native".into(),
                dhash: None,
                animated: false,
            },
        );
        catalog_changed = true;
    }
    if catalog_changed {
        library::flush_assets(core)?;
    }

    let old_paths: BTreeSet<String> = core.linked.paths.keys().cloned().collect();
    node.kind = library::media_kind(&prepared.mime, prepared.animated);
    node.asset = Some(prepared.hash.clone());
    node.crop = None;
    node.linked_image = Some(LinkedImage {
        for_asset: prepared.hash,
        preview: prepared.preview_hash,
        binding: new_binding.clone(),
    });
    let mut effects = core.commit_board(Command::Put { items: vec![node] });
    if let Some(Effect::Error(err)) = effects.iter().find(|e| matches!(e, Effect::Error(_))) {
        anyhow::bail!("{err}");
    }
    core.linked.active = super::active_bindings(core);
    if core.linked.active.contains(&new_binding) {
        core.linked.status.insert(new_binding.clone(), LinkStatus::Ok);
        core.linked.verified.insert(new_binding, stat);
    }
    core.linked.rebuild_paths();
    effects.extend(super::display::invalidate(core, |hash| {
        old_paths.contains(hash) || core.linked.paths.contains_key(hash)
    }));
    Ok(effects)
}

#[cfg(target_arch = "wasm32")]
fn finish_changed_candidate(
    _core: &mut Core,
    _board_id: &str,
    _cand: &PendingChangedCandidate,
    _done: ImportDone,
) -> anyhow::Result<Vec<Effect>> {
    anyhow::bail!("{}", trf_dyn(text::ERR_UNAVAILABLE, &[]))
}

/// Re-key `links.json` entries for `library::duplicate_board` without reading or copying sources.
/// Keeps item IDs (matching `CommentsDoc::clone_for_board`) and assigns fresh bindings `B`.
pub(crate) fn rekey_links_for_duplicate(
    core: &Core,
    src_board_id: &str,
    items: &mut [Node],
) -> super::LinksFile {
    let (src_links, src_state) = super::read_links(core.store.as_ref(), src_board_id);
    let mut dst_links = super::LinksFile::default();
    if src_state != super::LinksState::Ok {
        return dst_links;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(src_board_id.as_bytes());
    hasher.update(&core.device.now_ms().to_le_bytes());
    hasher.update(&core.seed.to_le_bytes());
    let seed = u64::from_le_bytes(hasher.finalize().as_bytes()[..8].try_into().unwrap());
    let mut counter = 0u64;
    for item in items.iter_mut() {
        let Some(entry) = src_links.entry_for_node(item).cloned() else {
            continue;
        };
        let old_binding = item.linked_image.as_ref().map(|l| l.binding.clone());
        let new_binding = loop {
            let candidate = format!("{seed:016x}-{counter}");
            counter = counter.wrapping_add(1);
            if old_binding.as_deref() != Some(candidate.as_str())
                && !dst_links.links.contains_key(&candidate)
            {
                break candidate;
            }
        };
        if let Some(link) = item.linked_image.as_mut() {
            link.binding = new_binding.clone();
        }
        dst_links.links.insert(
            new_binding,
            LinkEntry {
                item: item.id.clone(),
                ..entry
            },
        );
    }
    dst_links
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::{Memory, setup, successful};
    use crate::linked_images::{self, LinksState};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        cursor.into_inner()
    }

    fn hash_of(bytes: &[u8]) -> String {
        blake3::hash(bytes).to_hex().to_string()
    }

    fn temp_dir() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "miref-manage-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open_board() -> (Core, Memory, PathBuf, String) {
        let (mut core, store, _) = setup();
        core.caps.media_bytes = true;
        core.caps.folder_picker = true;
        core.caps.library = true;
        core.caps.edit = true;
        successful(library::create(&mut core, "Manage", ""));
        let board_id = core.board_id().unwrap().to_owned();
        let dir = temp_dir();
        (core, store, dir, board_id)
    }

    fn add_embedded(core: &mut Core, name: &str, bytes: &[u8]) -> (String, String) {
        successful(library::file(core, "add-media", name, bytes.to_vec()));
        let id = core.selection()[0].clone();
        let hash = core.board().unwrap().get(&id).unwrap().asset.clone().unwrap();
        (id, hash)
    }

    fn add_linked(core: &mut Core, dir: &Path, name: &str, bytes: &[u8]) -> (String, String, String, PathBuf) {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let job = match linked_images::import::start_import(
            core,
            vec![linked_images::ImportInput {
                index: 0,
                path: path.clone(),
                name: name.into(),
            }],
            None,
        ) {
            Some(fx) => fx
                .into_iter()
                .find_map(|e| match e {
                    Effect::ImportLinkedImages(job) => Some(job),
                    _ => None,
                })
                .unwrap(),
            None => {
                core.settings
                    .set(linked_images::SETTING_KEY, crate::settings::Value::Text("link".into()))
                    .unwrap();
                linked_images::import::start_import(
                    core,
                    vec![linked_images::ImportInput {
                        index: 0,
                        path: path.clone(),
                        name: name.into(),
                    }],
                    None,
                )
                .unwrap()
                .into_iter()
                .find_map(|e| match e {
                    Effect::ImportLinkedImages(job) => Some(job),
                    _ => None,
                })
                .unwrap()
            }
        };
        let done = linked_images::import::prepare_links_job(&job, || false, || ()).unwrap();
        successful(linked_images::on_event_imported(core, done));
        let id = core.selection()[0].clone();
        let node = core.board().unwrap().get(&id).unwrap().clone();
        let link = node.linked_image.unwrap();
        (id, link.for_asset, link.binding, path)
    }

    #[test]
    fn empty_locked_and_large_selections_are_respected_without_expanding_or_truncating() {
        let (mut core, _store, dir, _board) = open_board();
        let bytes = png(8, 8, [10, 20, 30, 255]);
        let (id1, _) = add_embedded(&mut core, "a.png", &bytes);
        let (id2, _) = add_embedded(&mut core, "b.png", &bytes);
        // Lock id2.
        let mut locked_node = core.board().unwrap().get(&id2).unwrap().clone();
        locked_node.locked = true;
        successful(core.commit_board(Command::Put { items: vec![locked_node] }));

        // Empty selection must NOT expand to all items.
        assert_eq!(explicit_linkable_ids(&core, &[]), (Vec::new(), Vec::new()));
        // Locked item excluded.
        assert_eq!(
            explicit_linkable_ids(&core, &[id1.clone(), id2.clone()]),
            (vec![id1.clone()], Vec::new())
        );

        // Large selection (> 200 row display cap) is NOT truncated.
        let mut extra = Vec::new();
        let base = core.board().unwrap().get(&id1).unwrap().clone();
        let mut large_sel = Vec::new();
        for i in 0..220 {
            let mut n = base.clone();
            n.id = format!("bulk-{i}");
            large_sel.push(n.id.clone());
            extra.push(n);
        }
        successful(core.commit_board(Command::Put { items: extra }));
        let (emb, lnk) = explicit_linkable_ids(&core, &large_sel);
        assert_eq!(emb.len(), 220);
        assert!(lnk.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run_prepare(core: &mut Core, effects: Vec<Effect>) -> Vec<Effect> {
        let job = effects
            .into_iter()
            .find_map(|e| match e {
                Effect::ImportLinkedImages(job) => Some(job),
                _ => None,
            })
            .expect("expected Effect::ImportLinkedImages");
        let done = linked_images::import::prepare_links_job(&job, || false, || ()).unwrap();
        linked_images::on_event_imported(core, done)
    }

    #[test]
    fn embed_to_link_single_file_verifies_hash_confirms_l1_and_undoes() {
        let (mut core, store, dir, board_id) = open_board();
        let bytes = png(16, 16, [200, 50, 50, 255]);
        let wrong = png(16, 16, [1, 2, 3, 255]);
        let (id, h) = add_embedded(&mut core, "hero.png", &bytes);
        let right_path = dir.join("hero.png");
        let wrong_path = dir.join("wrong.png");
        std::fs::write(&right_path, &bytes).unwrap();
        std::fs::write(&wrong_path, &wrong).unwrap();

        // Wrong file rejected before any confirmation or mutation.
        let fx = start_link_selected(&mut core, &[id.clone()]);
        assert!(matches!(fx.as_slice(), [Effect::PickFile { purpose, .. }] if purpose == super::super::PICK_FILE_PURPOSE));
        let err = on_file_path_picked(&mut core, &wrong_path);
        assert!(err.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(pending_confirm(&core).is_none());
        assert!(core.board().unwrap().get(&id).unwrap().linked_image.is_none());

        // Matching file stages L1 confirmation (does not change node before Apply).
        start_link_selected(&mut core, &[id.clone()]);
        on_file_path_picked(&mut core, &right_path);
        let Some(ConfirmKind::Link(msg)) = pending_confirm(&core) else {
            panic!("expected L1 link confirmation");
        };
        assert!(msg.starts_with("Use the file on disk"), "{msg}");
        assert!(core.board().unwrap().get(&id).unwrap().linked_image.is_none());

        // Confirm applies the link off-thread; H blob stays until Clean up unused media.
        let queued = confirm_apply(&mut core);
        assert!(core.board().unwrap().get(&id).unwrap().linked_image.is_none(), "not mutated before worker returns");
        let done = run_prepare(&mut core, queued);
        assert!(!done.iter().any(|e| matches!(e, Effect::Error(_))), "{done:?}");
        let node = core.board().unwrap().get(&id).unwrap().clone();
        assert_eq!(node.asset.as_deref(), Some(h.as_str()));
        assert!(node.linked_image.is_some());
        assert!(library::has_blob(&core, Some(&board_id), &h));
        assert_eq!(linked_images::storage_of(&core, &node), ItemStorage::Linked(LinkStatus::Ok));
        assert_eq!(linked_images::read_links(&store, &board_id).1, LinksState::Ok);

        // Undo returns to embedded in one step.
        successful(core.commit_board(Command::Undo));
        assert!(core.board().unwrap().get(&id).unwrap().linked_image.is_none());
        successful(core.commit_board(Command::Redo));
        assert!(core.board().unwrap().get(&id).unwrap().linked_image.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_twins_and_embed_cancel_stay_independent() {
        let (mut core, _store, dir, board_id) = open_board();
        let bytes = png(12, 12, [40, 80, 120, 255]);
        let (emb_id, h) = add_embedded(&mut core, "twin.png", &bytes);
        let (lnk_id, lh, _b, _path) = add_linked(&mut core, &dir, "twin.png", &bytes);
        assert_eq!(h, lh);

        // Stage Embed on the linked twin, then cancel: nothing changes.
        stage_embed_selected(&mut core, &[lnk_id.clone()]);
        assert!(matches!(pending_confirm(&core), Some(ConfirmKind::Embed(_))));
        cancel_pending(&mut core);
        assert!(pending_confirm(&core).is_none());
        assert!(core.board().unwrap().get(&lnk_id).unwrap().linked_image.is_some());
        assert!(core.board().unwrap().get(&emb_id).unwrap().linked_image.is_none());

        // Apply Embed on the linked twin: clears descriptor, keeps embedded twin intact.
        stage_embed_selected(&mut core, &[lnk_id.clone()]);
        let fx = confirm_apply(&mut core);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert!(core.board().unwrap().get(&lnk_id).unwrap().linked_image.is_none());
        assert!(core.board().unwrap().get(&emb_id).unwrap().linked_image.is_none());
        assert!(library::has_blob(&core, Some(&board_id), &h));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_repair_handles_collisions_changed_consent_no_match_and_truncation() {
        let (mut core, _store, dir, _board_id) = open_board();
        let a_bytes = png(10, 10, [255, 0, 0, 255]);
        let b_bytes = png(10, 10, [0, 255, 0, 255]);
        let c_bytes = png(10, 10, [0, 0, 255, 255]);
        let c_new = png(12, 12, [0, 128, 255, 255]);

        let (id_a, ha, ba, path_a) = add_linked(&mut core, &dir, "shot.png", &a_bytes);
        let sub = dir.join("orig");
        std::fs::create_dir_all(&sub).unwrap();
        let (id_b, hb, bb, path_b) = add_linked(&mut core, &sub, "shot.png", &b_bytes);
        let (id_c, hc, bc, path_c) = add_linked(&mut core, &dir, "alt.png", &c_bytes);
        let (id_d, _hd, bd, path_d) = add_linked(&mut core, &dir, "lost.png", &png(9, 9, [9, 9, 9, 255]));

        // Move a and b into a repair folder with identical names; replace c; delete d.
        let repair = dir.join("repair");
        std::fs::create_dir_all(repair.join("x")).unwrap();
        std::fs::create_dir_all(repair.join("y")).unwrap();
        std::fs::rename(&path_a, repair.join("x/shot.png")).unwrap();
        std::fs::rename(&path_b, repair.join("y/shot.png")).unwrap();
        std::fs::remove_file(&path_c).unwrap();
        std::fs::write(repair.join("alt.png"), &c_new).unwrap();
        std::fs::remove_file(&path_d).unwrap();

        // Mark all as missing via check.
        let check_fx = linked_images::check_effects(&mut core);
        let check_job = check_fx.into_iter().find_map(|e| match e {
            Effect::CheckLinkedImages(job) => Some(job),
            _ => None,
        }).unwrap();
        linked_images::on_event_checked(&mut core, linked_images::run_check(&check_job));
        assert_eq!(wanted_links(&core).len(), 4);

        // Start repair scan and run it.
        let fx = start_repair_scan(&mut core, repair.to_str().unwrap());
        let scan_job = fx.into_iter().find_map(|e| match e {
            Effect::ScanLinkedFolder(job) => Some(job),
            _ => None,
        }).unwrap();
        let mut done = linked_images::import::scan_linked_folder(&scan_job, || false).unwrap();
        done.truncated = true;
        let repair_fx = on_scanned(&mut core, done);
        assert!(repair_fx.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("skipped") || m.contains("Relinked 2"))), "{repair_fx:?}");

        // Exact matches a & b repaired with fresh bindings (never swapped despite identical names).
        let na = core.board().unwrap().get(&id_a).unwrap().clone();
        let nb = core.board().unwrap().get(&id_b).unwrap().clone();
        assert_eq!(na.asset.as_deref(), Some(ha.as_str()));
        assert_eq!(nb.asset.as_deref(), Some(hb.as_str()));
        assert_ne!(na.linked_image.as_ref().unwrap().binding, ba);
        assert_ne!(nb.linked_image.as_ref().unwrap().binding, bb);
        assert_eq!(linked_images::storage_of(&core, &na), ItemStorage::Linked(LinkStatus::Ok));
        assert_eq!(linked_images::storage_of(&core, &nb), ItemStorage::Linked(LinkStatus::Ok));

        // Missing d stays missing.
        assert_eq!(core.board().unwrap().get(&id_d).unwrap().linked_image.as_ref().unwrap().binding, bd);

        // Changed c waits for explicit consent; crop preserved when accepted.
        let mut crop_c = core.board().unwrap().get(&id_c).unwrap().clone();
        crop_c.crop = Some([0.1, 0.1, 0.8, 0.8]);
        successful(core.commit_board(Command::Put { items: vec![crop_c] }));
        let prompt = pending_changed(&core).expect("changed candidate prompt");
        assert!(prompt.message.contains("alt.png"), "{}", prompt.message);
        assert_eq!(core.board().unwrap().get(&id_c).unwrap().asset.as_deref(), Some(hc.as_str()));

        let consent_fx = resolve_changed_candidate(&mut core, true);
        assert!(pending_changed(&core).is_none(), "next prompt waits while preparing");
        let consent_fx = run_prepare(&mut core, consent_fx);
        assert!(!consent_fx.iter().any(|e| matches!(e, Effect::Error(_))), "{consent_fx:?}");
        let nc = core.board().unwrap().get(&id_c).unwrap().clone();
        assert_eq!(nc.asset.as_deref(), Some(hash_of(&c_new).as_str()));
        assert_ne!(nc.linked_image.as_ref().unwrap().binding, bc);
        assert_eq!(nc.crop, None, "crop is cleared on accepted replacement");
        assert_eq!(linked_images::storage_of(&core, &nc), ItemStorage::Linked(LinkStatus::Ok));
        assert!(pending_changed(&core).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_and_read_only_sessions_cannot_start_link_or_repair() {
        let (mut core, _store, dir, _board_id) = open_board();
        let (id, _) = add_embedded(&mut core, "a.png", &png(8, 8, [1, 2, 3, 255]));

        core.caps = crate::Capabilities::web_editor();
        let fx = start_link_selected(&mut core, &[id.clone()]);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))));
        assert!(wanted_links(&core).is_empty());

        core.caps = crate::Capabilities::viewer();
        let fx = start_link_selected(&mut core, &[id.clone()]);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))));
        let fx = stage_embed_selected(&mut core, &[id]);
        assert!(fx.iter().any(|e| matches!(e, Effect::Error(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_embed_to_link_folder_scan_skips_changed_and_stages_verified_only() {
        let (mut core, store, dir, board_id) = open_board();
        let b1 = png(10, 10, [10, 20, 30, 255]);
        let b2 = png(10, 10, [40, 50, 60, 255]);
        let (id1, h1) = add_embedded(&mut core, "one.png", &b1);
        let (id2, _h2) = add_embedded(&mut core, "two.png", &b2);

        let folder = dir.join("batch");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("one.png"), &b1).unwrap();
        // Same name, different bytes: must NOT be offered for Embed -> Link.
        std::fs::write(folder.join("two.png"), png(10, 10, [99, 99, 99, 255])).unwrap();

        let pick = start_link_selected(&mut core, &[id1.clone(), id2.clone()]);
        assert!(matches!(pick.as_slice(), [Effect::PickFolder { purpose }] if purpose == super::super::PICK_FOLDER_PURPOSE));
        let scan_fx = on_link_folder_picked(&mut core, folder.to_str().unwrap());
        let job = scan_fx.into_iter().find_map(|e| match e { Effect::ScanLinkedFolder(j) => Some(j), _ => None }).unwrap();
        let done = linked_images::import::scan_linked_folder(&job, || false).unwrap();
        assert_eq!(done.verified.len(), 1);
        assert_eq!(done.changed.len(), 1);
        on_scanned(&mut core, done);

        // Only one.png is staged for L1 confirmation; two.png stays embedded.
        assert!(matches!(pending_confirm(&core), Some(ConfirmKind::Link(m)) if m.contains("1 image")));
        let fx = confirm_apply(&mut core);
        let fx = run_prepare(&mut core, fx);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert_eq!(core.board().unwrap().get(&id1).unwrap().asset.as_deref(), Some(h1.as_str()));
        assert!(core.board().unwrap().get(&id1).unwrap().linked_image.is_some());
        assert!(core.board().unwrap().get(&id2).unwrap().linked_image.is_none());
        assert_eq!(linked_images::read_links(&store, &board_id).0.links.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_manage_prepare_result_is_dropped_without_importing_new_item() {
        let (mut core, _store, dir, _board_id) = open_board();
        let bytes = png(12, 12, [33, 66, 99, 255]);
        let (id, _) = add_embedded(&mut core, "stale.png", &bytes);
        let path = dir.join("stale.png");
        std::fs::write(&path, &bytes).unwrap();

        start_link_selected(&mut core, &[id.clone()]);
        on_file_path_picked(&mut core, &path);
        let queued = confirm_apply(&mut core);
        let job = queued.into_iter().find_map(|e| match e {
            Effect::ImportLinkedImages(job) => Some(job),
            _ => None,
        }).unwrap();
        let done = linked_images::import::prepare_links_job(&job, || false, || ()).unwrap();

        let cancelled = cancel_pending(&mut core);
        assert!(cancelled.contains(&Effect::CancelLinkedJob(job.job)));

        let late = linked_images::on_event_imported(&mut core, done);
        assert!(late.is_empty(), "cancelled manage prepare must be dropped: {late:?}");
        assert_eq!(core.board().unwrap().items().len(), 1, "must not fall through to import");
        assert!(core.board().unwrap().get(&id).unwrap().linked_image.is_none());

        // Start a fresh job and send a wrong job id: active draft must stay intact.
        start_link_selected(&mut core, &[id.clone()]);
        on_file_path_picked(&mut core, &path);
        let queued2 = confirm_apply(&mut core);
        let job2 = queued2.into_iter().find_map(|e| match e {
            Effect::ImportLinkedImages(job) => Some(job),
            _ => None,
        }).unwrap();
        let mut wrong = linked_images::import::prepare_links_job(&job2, || false, || ()).unwrap();
        wrong.job = job2.job + 99;
        assert!(on_prepared(&mut core, wrong).is_empty());
        assert!(core.setting_drafts.contains_key(PREPARE_PENDING_KEY));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
