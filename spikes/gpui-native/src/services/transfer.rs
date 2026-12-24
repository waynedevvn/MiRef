//! Cross-board selection copy pipeline: snapshot, bounded BLAKE3 blob staging, catalog resolution,
//! ordered `DropOrder` hand-off, pre-commit rechecks and atomic `PutBundle` commit.
//!
//! Enforces an all-or-nothing asset + document contract:
//! 1. Source visibility and target editability are checked up front before spawning a worker.
//! 2. Original media blobs and referenced posters are resolved against the pinned source catalog
//!    and streamed off the GUI thread into verified target staging `.tmp` files via
//!    [`crate::store::transfer`].
//! 3. Prepared batches return to the target session through [`crate::drop_order::DropOrder`] so
//!    out-of-order workers never overtake earlier drops.
//! 4. Before publishing any blob or mutating the target board, the foreground commit rechecks
//!    target session generation, target board identity/editability, source access, pinned library
//!    root + [`LibraryCoordinator`] generation, and snapshot validity.
//! 5. Any failure, revocation, missing poster, storage error or stale/replayed completion leaves
//!    zero partial document, history, catalog or staging files behind.
#![allow(dead_code)]

use crate::services::delivery::{
    DeliveryFollowUp, DeliveryResult, RoutedEffects, SEND_GAP, SessionEvent, SessionSender,
    SessionStamp, WindowEffect, flush_pending_edits, push_direct_toasts, route_effects,
};
use crate::session::{BoardSession, OrderedDrop};
use crate::store::transfer::{
    StagedTransfer, TransferError, TransferReport, TransferSpec, stage_blobs_cancellable,
    valid_board_id,
};
use crate::workspace::library::{JobId, JobKind, LibraryCoordinator, Refused};
use ref_core::access::{SignedAccess, is_authentic, role_of, verify_node_signature};
use ref_core::i18n::{tr, trf};
use ref_core::library::{self, Asset};
use ref_core::ops::transfer::{self as core_transfer, Snapshot};
use ref_core::{Effect, Event};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Maximum item count accepted by `ref_editor` (`Command::PutBundle`).
const MAX_BOARD_ITEMS: usize = 100_000;
/// Maximum header bytes read when synthesizing missing `Asset` metadata from a verified blob.
const SNIFF_HEADER_BYTES: usize = 256 * 1024;
const OWNER_PIN_CONTEXT: &[u8] = b"miref-owner-pin-v1\0";

static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiskOwnerPin {
    board: String,
    owner_node: String,
    signature: String,
}

/// Pinned source identity captured when a cross-board copy begins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferSource {
    pub session: SessionStamp,
    pub board: Option<String>,
    pub library_root: PathBuf,
    pub root_generation: u64,
}

/// Pinned destination identity and placement transform captured once at drop release.
#[derive(Clone, Debug, PartialEq)]
pub struct TransferTarget {
    pub session: SessionStamp,
    pub board: String,
    pub library_root: PathBuf,
    pub root_generation: u64,
    pub target_zoom: f64,
    pub viewport: [f64; 4],
    pub anchor: [f64; 2],
}

/// Immutable cross-board transfer request handed to the off-thread staging worker.
#[derive(Clone, Debug)]
pub struct TransferRequest {
    pub seq: u64,
    pub source: TransferSource,
    pub target: TransferTarget,
    pub snapshot: Snapshot,
}

/// Verified off-thread transfer batch awaiting ordered foreground recheck, publish and commit.
///
/// Dropping a `PreparedTransfer` without committing automatically drops its [`StagedTransfer`],
/// removing every staging `.tmp` file from disk.
#[derive(Debug)]
pub struct PreparedTransfer {
    pub seq: u64,
    pub source: TransferSource,
    pub target: TransferTarget,
    pub snapshot: Snapshot,
    pub staged: StagedTransfer,
}

/// Typed failure reasons for cross-board copy preparation, staging and commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferFailure {
    SourceUnavailable(String),
    TargetNotEditable(String),
    InvalidSnapshot(String),
    LibraryMigrating,
    LibraryRootChanged,
    SessionStale,
    MissingBlob { hash: String, is_poster: bool },
    Storage(String),
    Cancelled,
    CommitRejected(String),
}

impl TransferFailure {
    /// Localized user-facing message for surfacing on the target tab.
    pub fn user_message(&self) -> String {
        match self {
            Self::SourceUnavailable(msg)
            | Self::TargetNotEditable(msg)
            | Self::InvalidSnapshot(msg)
            | Self::CommitRejected(msg) => msg.clone(),
            Self::LibraryMigrating => {
                tr("Cannot copy items while the library folder is moving. Try again.").into_owned()
            }
            Self::LibraryRootChanged => {
                tr("The library folder changed before the copy finished. Try again.").into_owned()
            }
            Self::SessionStale => {
                tr("The target board changed before the copy finished.").into_owned()
            }
            Self::MissingBlob { is_poster: true, .. } => {
                tr("A video or animation poster is missing on disk. Open the source board to fetch it and try again.").into_owned()
            }
            Self::MissingBlob { is_poster: false, .. } => {
                tr("Original media is missing on disk. Open the source board to fetch it and try again.").into_owned()
            }
            Self::Storage(error) => {
                trf("Could not copy media files: {error}", &[("error", error)])
            }
            Self::Cancelled => tr("Copy cancelled.").into_owned(),
        }
    }
}

/// Outcome of one committed cross-board copy.
#[derive(Debug)]
pub struct TransferCommit {
    pub effects: Vec<Effect>,
    pub report: TransferReport,
    pub merged_assets: Vec<String>,
}

struct ActiveTransfer {
    cancel: Arc<AtomicBool>,
    job_id: JobId,
}

/// Tracks active off-thread transfer workers so [`LibraryCoordinator`] root migrations and closing
/// sessions can cancel and drain them cleanly.
#[derive(Default)]
pub struct TransferCoordinator {
    active: Mutex<HashMap<(u64, u64), ActiveTransfer>>,
}

impl TransferCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of off-thread transfer workers currently staging blobs.
    pub fn active_count(&self) -> usize {
        self.active.lock().unwrap().len()
    }

    /// Cancel every in-flight transfer worker (called before a library-root migration drains).
    pub fn cancel_all(&self) {
        let active = self.active.lock().unwrap();
        for entry in active.values() {
            entry.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Cancel every in-flight transfer worker targeting `session_id` (called on close/replace).
    pub fn cancel_session(&self, session_id: u64) {
        let active = self.active.lock().unwrap();
        for (&(target_session, _), entry) in active.iter() {
            if target_session == session_id {
                entry.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    fn insert(&self, key: (u64, u64), cancel: Arc<AtomicBool>, job_id: JobId) {
        self.active.lock().unwrap().insert(key, ActiveTransfer { cancel, job_id });
    }

    fn remove(&self, key: (u64, u64)) -> Option<ActiveTransfer> {
        self.active.lock().unwrap().remove(&key)
    }

    #[cfg(test)]
    pub(crate) fn insert_for_test(&self, key: (u64, u64), cancel: Arc<AtomicBool>, job_id: JobId) {
        self.insert(key, cancel, job_id);
    }

    #[cfg(test)]
    pub(crate) fn remove_for_test(&self, key: (u64, u64)) {
        let _ = self.remove(key);
    }
}

/// Validate source visibility and target editability up front, snapshot the selection, reserve a
/// [`crate::drop_order::DropOrder`] sequence on `target_session`, and return a [`TransferRequest`].
///
/// Reserves no sequence and mutates nothing if any up-front check fails.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_request(
    source_session: &BoardSession,
    grab: [f64; 2],
    target_session: &mut BoardSession,
    target_zoom: f64,
    viewport: [f64; 4],
    anchor: [f64; 2],
    library: &LibraryCoordinator,
) -> Result<TransferRequest, TransferFailure> {
    if library.migrating() {
        return Err(TransferFailure::LibraryMigrating);
    }
    check_source_readable(source_session)?;
    let Some(snapshot) = core_transfer::snapshot(&source_session.core, grab) else {
        return Err(TransferFailure::InvalidSnapshot(
            tr("Nothing is selected to copy.").into_owned(),
        ));
    };
    let target_board = check_target_editable(target_session)?;
    validate_placement(target_zoom, viewport, anchor)?;
    validate_snapshot_structure(&snapshot, target_session.core.board())?;

    let root = library.root().to_path_buf();
    let root_generation = library.generation();
    let seq = target_session.ordered_drops.submit();

    Ok(TransferRequest {
        seq,
        source: TransferSource {
            session: source_session.stamp(),
            board: snapshot.source_board.clone(),
            library_root: root.clone(),
            root_generation,
        },
        target: TransferTarget {
            session: target_session.stamp(),
            board: target_board,
            library_root: root,
            root_generation,
            target_zoom,
            viewport,
            anchor,
        },
        snapshot,
    })
}

/// Read a board's `assets.json` catalog on disk, treating only `ErrorKind::NotFound` as empty.
///
/// Corrupt JSON or non-`NotFound` I/O errors fail loudly with [`TransferFailure::Storage`] so
/// transfers never silently drop poster references or overwrite a damaged catalog.
fn read_disk_catalog(root: &Path, board_id: &str) -> Result<BTreeMap<String, Asset>, TransferFailure> {
    if !valid_board_id(board_id) {
        return Err(TransferFailure::InvalidSnapshot(format!("Invalid board id: {board_id}")));
    }
    let path = root.join("boards").join(board_id).join("assets.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|err| TransferFailure::Storage(format!("corrupt media catalog {}: {err}", path.display()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(err) => Err(TransferFailure::Storage(format!("could not read media catalog {}: {err}", path.display()))),
    }
}

/// Read at most `SNIFF_HEADER_BYTES` from a blob file and synthesize a Studio-compatible [`Asset`]
/// record (`sniff_mime_and_dims` + exact file byte length). Returns `Ok(None)` only when the blob
/// does not exist on disk (so staging still classifies missing blobs as `MissingBlob`).
fn synthesize_asset_from_blob(
    root: &Path,
    board_id: Option<&str>,
    hash: &str,
    poster: Option<String>,
) -> Result<Option<Asset>, TransferFailure> {
    let mut candidates = Vec::with_capacity(2);
    if let Some(board) = board_id
        && let Some(rel) = library::blob_path(Some(board), hash)
    {
        candidates.push(root.join(rel));
    }
    if let Some(rel) = library::legacy_blob_path(hash) {
        candidates.push(root.join(rel));
    }
    for path in candidates {
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(TransferFailure::Storage(format!(
                    "could not read blob header {}: {err}",
                    path.display()
                )));
            }
        };
        let meta = file.metadata().map_err(|err| TransferFailure::Storage(err.to_string()))?;
        if !meta.is_file() {
            continue;
        }
        let mut header = Vec::with_capacity((meta.len() as usize).min(SNIFF_HEADER_BYTES));
        file.by_ref()
            .take(SNIFF_HEADER_BYTES as u64)
            .read_to_end(&mut header)
            .map_err(|err| TransferFailure::Storage(err.to_string()))?;
        let (mime, width, height) = library::sniff_mime_and_dims(&header);
        return Ok(Some(Asset {
            id: hash.to_owned(),
            name: hash.to_owned(),
            animated: library::is_animated(&mime, &header),
            mime,
            size: meta.len(),
            width,
            height,
            duration: None,
            poster,
            storage: "native".into(),
            dhash: None,
        }));
    }
    Ok(None)
}

/// Resolve every original and poster hash referenced by `snapshot` against `snapshot.asset_meta`
/// and the pinned source board's `assets.json` catalog on disk.
///
/// Fails with [`TransferFailure::Storage`] if source `assets.json` is corrupt or unreadable (only
/// `NotFound` is treated as empty), backfills missing [`Asset`] records from the catalog or from
/// source blob headers (`library::sniff_mime_and_dims`), and returns the deduplicated list of
/// `(hash, is_poster)` blobs that must exist on the target board.
pub fn resolve_source_catalog(
    source_root: &Path,
    source_board: Option<&str>,
    snapshot: &mut Snapshot,
) -> Result<Vec<(String, bool)>, TransferFailure> {
    if snapshot.assets.is_empty() {
        return Ok(Vec::new());
    }
    let disk_catalog: BTreeMap<String, Asset> = match source_board {
        Some(id) => read_disk_catalog(source_root, id)?,
        None => BTreeMap::new(),
    };

    let mut seen = BTreeSet::new();
    let mut hashes: Vec<(String, bool)> = Vec::new();

    for mref in &mut snapshot.assets {
        if !library::valid_blob_hash(&mref.hash) {
            return Err(TransferFailure::InvalidSnapshot(
                tr("Selected item references an invalid media hash.").into_owned(),
            ));
        }
        // Ensure original metadata is resolved from the pinned source catalog if missing in memory.
        if !snapshot.asset_meta.contains_key(&mref.hash)
            && let Some(disk_asset) = disk_catalog.get(&mref.hash)
        {
            snapshot.asset_meta.insert(mref.hash.clone(), disk_asset.clone());
        }
        if seen.insert(mref.hash.clone()) {
            hashes.push((mref.hash.clone(), false));
        }

        // Discover any poster hash from either the MediaRef or the resolved source catalog record.
        let catalog_poster = snapshot
            .asset_meta
            .get(&mref.hash)
            .and_then(|a| a.poster.clone())
            .or_else(|| disk_catalog.get(&mref.hash).and_then(|a| a.poster.clone()));
        if mref.poster.is_none()
            && let Some(poster) = catalog_poster.as_ref()
            && library::valid_blob_hash(poster)
        {
            mref.poster = Some(poster.clone());
        }
        // Synthesize missing original metadata from the source blob header if not in catalog.
        if !snapshot.asset_meta.contains_key(&mref.hash)
            && let Some(synth) =
                synthesize_asset_from_blob(source_root, source_board, &mref.hash, mref.poster.clone())?
        {
            snapshot.asset_meta.insert(mref.hash.clone(), synth);
        }
        if let Some(poster) = mref.poster.as_deref() {
            if !library::valid_blob_hash(poster) {
                return Err(TransferFailure::InvalidSnapshot(
                    tr("Selected item references an invalid poster hash.").into_owned(),
                ));
            }
            if !snapshot.asset_meta.contains_key(poster)
                && let Some(poster_asset) = disk_catalog.get(poster)
            {
                snapshot.asset_meta.insert(poster.to_owned(), poster_asset.clone());
            }
            if !snapshot.asset_meta.contains_key(poster)
                && let Some(synth) =
                    synthesize_asset_from_blob(source_root, source_board, poster, None)?
            {
                snapshot.asset_meta.insert(poster.to_owned(), synth);
            }
            if seen.insert(poster.to_owned()) {
                hashes.push((poster.to_owned(), true));
            }
        }
    }

    Ok(hashes)
}

/// Execute off-thread catalog resolution and bounded BLAKE3 blob staging for `request`.
///
/// Never publishes into the target board's `blobs/` folder: returns an unpublished
/// [`PreparedTransfer`] so foreground rechecks run before publication. Guarantees every required
/// hash has an entry in `snapshot.asset_meta` (synthesizing from verified target blobs if a hash
/// was reused on target without a source catalog record).
pub fn stage_request(
    mut request: TransferRequest,
    cancelled: &AtomicBool,
) -> Result<PreparedTransfer, TransferFailure> {
    let store = crate::store::FileStore::with_root(request.source.library_root.clone());
    let originals = request.snapshot.read_linked_originals(&store, || cancelled.load(std::sync::atomic::Ordering::Relaxed))
        .map_err(|error| if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            TransferFailure::Cancelled
        } else {
            TransferFailure::SourceUnavailable(error.to_string())
        })?;
    let required = resolve_source_catalog(
        &request.source.library_root,
        request.source.board.as_deref(),
        &mut request.snapshot,
    )?;
    let poster_set: BTreeSet<String> = required
        .iter()
        .filter_map(|(hash, is_poster)| is_poster.then(|| hash.clone()))
        .collect();
    let hashes: Vec<String> = required.iter().map(|(hash, _)| hash.clone()).collect();

    let mut spec = TransferSpec::same_library(
        request.source.library_root.clone(),
        request.source.board.clone(),
        request.target.board.clone(),
        hashes,
    );
    spec.originals = originals;
    let staged = stage_blobs_cancellable(&spec, cancelled)
        .map_err(|err| map_transfer_error(err, &poster_set))?;

    // Guarantee `snapshot.asset_meta` covers every staged/reused hash so target `assets.json` and
    // shared-board `sync::note_pending_upload` never skip a copied blob.
    let poster_by_original: HashMap<String, Option<String>> = request
        .snapshot
        .assets
        .iter()
        .map(|mref| (mref.hash.clone(), mref.poster.clone()))
        .collect();
    for (hash, is_poster) in &required {
        if request.snapshot.asset_meta.contains_key(hash) {
            continue;
        }
        let poster = if *is_poster {
            None
        } else {
            poster_by_original.get(hash).cloned().flatten()
        };
        let synth = synthesize_asset_from_blob(
            &request.source.library_root,
            request.source.board.as_deref(),
            hash,
            poster.clone(),
        )?
        .or(synthesize_asset_from_blob(
            &request.target.library_root,
            Some(&request.target.board),
            hash,
            poster,
        )?)
        .ok_or_else(|| {
            TransferFailure::Storage(format!("could not synthesize metadata for verified blob {hash}"))
        })?;
        request.snapshot.asset_meta.insert(hash.clone(), synth);
    }

    Ok(PreparedTransfer {
        seq: request.seq,
        source: request.source,
        target: request.target,
        snapshot: request.snapshot,
        staged,
    })
}

/// Unwind-safe guard ensuring every spawned transfer worker always releases its
/// [`LibraryCoordinator`] job lease and answers the target session's `DropOrder` exactly once.
struct TransferWorkerGuard {
    key: (u64, u64),
    seq: u64,
    sender: SessionSender,
    library: Arc<Mutex<LibraryCoordinator>>,
    transfers: Arc<TransferCoordinator>,
    answered: bool,
}

impl TransferWorkerGuard {
    fn finish(mut self, event: SessionEvent) {
        self.answered = true;
        self.release_job();
        let _ = self.sender.send(event);
    }

    fn release_job(&self) {
        if let Some(entry) = self.transfers.remove(self.key) {
            self.library.lock().unwrap().finish_job(entry.job_id);
        }
    }
}

impl Drop for TransferWorkerGuard {
    fn drop(&mut self) {
        self.release_job();
        if !self.answered {
            let _ = self.sender.send(SessionEvent::TransferFailed {
                seq: self.seq,
                message: tr("Could not finish copying items. Try again.").into_owned(),
            });
        }
    }
}

/// Spawn an off-thread staging worker for `request`, registering a [`JobKind::Transfer`] lease in
/// `library` and a cancel handle in `transfers`.
///
/// If starting the worker fails (e.g. a library migration started or thread spawn failed), this
/// sends [`SessionEvent::TransferFailed`] for `request.seq` so `DropOrder` is never blocked and
/// returns `Err(failure)`.
pub fn spawn_transfer(
    request: TransferRequest,
    sender: SessionSender,
    library: Arc<Mutex<LibraryCoordinator>>,
    transfers: Arc<TransferCoordinator>,
) -> Result<(), TransferFailure> {
    let seq = request.seq;
    let target_session_id = request.target.session.session_id;
    let job_id = match library.lock().unwrap().begin_job(JobKind::Transfer) {
        Ok(id) => id,
        Err(Refused::Migrating) => {
            let err = TransferFailure::LibraryMigrating;
            let _ = sender.send(SessionEvent::TransferFailed {
                seq,
                message: err.user_message(),
            });
            return Err(err);
        }
        Err(_) => {
            let err = TransferFailure::Storage("library coordinator refused transfer job".into());
            let _ = sender.send(SessionEvent::TransferFailed {
                seq,
                message: err.user_message(),
            });
            return Err(err);
        }
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let key = (target_session_id, seq);
    transfers.insert(key, cancel.clone(), job_id);

    let worker_sender = sender.clone();
    let worker_library = library.clone();
    let worker_transfers = transfers.clone();
    let spawned = std::thread::Builder::new().name("miref-transfer".into()).spawn(move || {
        let guard = TransferWorkerGuard {
            key,
            seq,
            sender: worker_sender,
            library: worker_library,
            transfers: worker_transfers,
            answered: false,
        };
        let event = match stage_request(request, &cancel) {
            Ok(prepared) => SessionEvent::TransferPrepared { seq, prepared },
            Err(failure) => SessionEvent::TransferFailed { seq, message: failure.user_message() },
        };
        guard.finish(event);
    });

    if let Err(io_err) = spawned {
        if let Some(entry) = transfers.remove(key) {
            library.lock().unwrap().finish_job(entry.job_id);
        }
        let failure = TransferFailure::Storage(io_err.to_string());
        let _ = sender.send(SessionEvent::TransferFailed {
            seq,
            message: failure.user_message(),
        });
        return Err(failure);
    }
    Ok(())
}

fn source_access_denied() -> TransferFailure {
    TransferFailure::SourceUnavailable(
        tr("You do not have access to copy from this board.").into_owned(),
    )
}

fn owner_pin_bytes(board: &str, owner: &str) -> Vec<u8> {
    let mut bytes = OWNER_PIN_CONTEXT.to_vec();
    bytes.extend(board.as_bytes());
    bytes.push(0);
    bytes.extend(owner.as_bytes());
    bytes
}

fn read_optional_access_file(path: &Path) -> Result<Option<Vec<u8>>, TransferFailure> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(source_access_denied()),
    }
}

fn access_file_exists(path: &Path) -> Result<bool, TransferFailure> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(source_access_denied()),
    }
}

/// Verify on-disk `access/<board>.{json,pin.json,join}` membership for `source` when the source
/// tab has closed or navigated away.
///
/// - Private local boards (none of the three access files exist) remain allowed.
/// - Shared or pending-join boards fail closed on any I/O, JSON, signature, owner-pin, unadmitted
///   `.join` or revoked-member condition.
fn check_disk_source_access(
    source: &TransferSource,
    local_node_id: &str,
) -> Result<(), TransferFailure> {
    let Some(board_id) = source.board.as_deref() else {
        return Ok(());
    };
    if !valid_board_id(board_id) {
        return Err(source_access_denied());
    }
    let access_dir = source.library_root.join("access");
    let record_bytes = read_optional_access_file(&access_dir.join(format!("{board_id}.json")))?;
    let pin_bytes = read_optional_access_file(&access_dir.join(format!("{board_id}.pin.json")))?;
    let join_exists = access_file_exists(&access_dir.join(format!("{board_id}.join")))?;

    if record_bytes.is_none() && pin_bytes.is_none() && !join_exists {
        return Ok(());
    }
    if local_node_id.is_empty() {
        return Err(source_access_denied());
    }
    let Some(record_bytes) = record_bytes else {
        return Err(source_access_denied());
    };
    let record: SignedAccess =
        serde_json::from_slice(&record_bytes).map_err(|_| source_access_denied())?;
    let trusted = if record.body.owner_node == local_node_id {
        is_authentic(&record, board_id, local_node_id)
    } else {
        let Some(pin_bytes) = pin_bytes else {
            return Err(source_access_denied());
        };
        let pin: DiskOwnerPin =
            serde_json::from_slice(&pin_bytes).map_err(|_| source_access_denied())?;
        pin.board == board_id
            && pin.owner_node != local_node_id
            && pin.owner_node == record.body.owner_node
            && verify_node_signature(
                local_node_id,
                &owner_pin_bytes(board_id, &pin.owner_node),
                &pin.signature,
            )
            && is_authentic(&record, board_id, &pin.owner_node)
    };
    if !trusted || role_of(&record, local_node_id).is_none() {
        return Err(source_access_denied());
    }
    Ok(())
}

/// Default source-access recheck against an optional live source [`BoardSession`] and the local
/// device's `local_node_id`.
///
/// - If `source_session` is still live on the exact `source.session` stamp and `source.board`:
///   runs [`check_source_readable`] (catching in-memory access revocations while blobs streamed).
/// - Otherwise (the source tab closed or navigated to another board): verifies on-disk
///   `access/<board>.{json,pin.json,join}` membership so closing or leaving a revoked tab cannot
///   bypass revocation while valid private-board and still-admitted shared copies continue to commit.
pub(crate) fn check_live_source(
    source_session: Option<&BoardSession>,
    source: &TransferSource,
    local_node_id: &str,
) -> Result<(), TransferFailure> {
    if let Some(session) = source_session
        && session.matches_stamp(source.session)
        && session.core.board_id() == source.board.as_deref()
    {
        check_source_readable(session)?;
    }
    check_disk_source_access(source, local_node_id)
}

/// Verify target `boards/<dst>/assets.json` parses cleanly (allowing only `NotFound`) and, when
/// catalog entries will be written, that `boards/<dst>/` accepts atomic catalog writes.
fn preflight_target_catalog(
    target_root: &Path,
    target_board: &str,
    needs_write: bool,
) -> Result<(), TransferFailure> {
    let _ = read_disk_catalog(target_root, target_board)?;
    if !needs_write {
        return Ok(());
    }
    let board_dir = target_root.join("boards").join(target_board);
    let catalog_path = board_dir.join("assets.json");
    if let Ok(meta) = std::fs::symlink_metadata(&catalog_path)
        && meta.is_dir()
    {
        return Err(TransferFailure::Storage(format!(
            "media catalog path is a directory: {}",
            catalog_path.display()
        )));
    }
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = board_dir.join(format!(".assets-probe.{}.{seq}.tmp", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|err| TransferFailure::Storage(format!("target board catalog is not writable: {err}")))?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Remove newly published target blobs if `core_transfer::commit` fails after `staged.publish()`.
fn rollback_published_blobs(target_root: &Path, target_board: &str, published: &[String]) {
    let blobs_dir = target_root.join("boards").join(target_board).join("blobs");
    for hash in published {
        if library::valid_blob_hash(hash) {
            let _ = std::fs::remove_file(blobs_dir.join(hash));
        }
    }
}

/// Foreground all-or-nothing commit of one [`PreparedTransfer`] released from `DropOrder`.
///
/// Rechecks target session generation, target board identity & editability, source access,
/// pinned library root + [`LibraryCoordinator`] generation, snapshot validity and target
/// `assets.json` health BEFORE calling `StagedTransfer::publish()` or mutating
/// `target_session.core`. On any failure (including an `Effect::Error` from `flush_assets`), rolls
/// back any newly published blobs / undo step and leaves zero staging `.tmp` files behind.
pub(crate) fn commit_prepared(
    prepared: PreparedTransfer,
    target_session: &mut BoardSession,
    source_check: impl FnOnce(&TransferSource) -> Result<(), TransferFailure>,
    library: &mut LibraryCoordinator,
) -> Result<TransferCommit, TransferFailure> {
    // 1. Target session identity & generation.
    if !target_session.matches_stamp(prepared.target.session) {
        return Err(TransferFailure::SessionStale);
    }
    // 2. Target board identity & editability.
    let current_board = check_target_editable(target_session)?;
    if current_board != prepared.target.board {
        return Err(TransferFailure::SessionStale);
    }
    // 3. Source access recheck (catches source revocation while streaming).
    source_check(&prepared.source)?;
    // 4. Pinned library root & coordinator generation recheck.
    if library.migrating() {
        return Err(TransferFailure::LibraryMigrating);
    }
    if library.generation() != prepared.target.root_generation
        || library.root() != prepared.target.library_root
    {
        return Err(TransferFailure::LibraryRootChanged);
    }
    // 5. Placement & snapshot structural validation before touching disk.
    validate_placement(
        prepared.target.target_zoom,
        prepared.target.viewport,
        prepared.target.anchor,
    )?;
    validate_snapshot_structure(&prepared.snapshot, target_session.core.board())?;

    // 6. Acquire a synchronous coordinator job lease around catalog preflight, publish & commit.
    let job = library.begin_job(JobKind::Transfer).map_err(|_| TransferFailure::LibraryMigrating)?;
    struct FinishJob<'a>(&'a mut LibraryCoordinator, JobId);
    impl Drop for FinishJob<'_> {
        fn drop(&mut self) {
            self.0.finish_job(self.1);
        }
    }
    let _job_guard = FinishJob(library, job);

    // 7. Preflight target `assets.json` before publishing blobs or mutating Loro/undo.
    preflight_target_catalog(
        &prepared.target.library_root,
        &prepared.target.board,
        !prepared.snapshot.asset_meta.is_empty(),
    )?;

    // 8. Atomically publish verified staged blobs (rolls back on any rename failure).
    let report = prepared
        .staged
        .publish()
        .map_err(|err| TransferFailure::Storage(err.to_string()))?;

    // 9. Commit one validated PutBundle + atomic target `assets.json` merge via `ref_core`.
    let merged_assets: Vec<String> = prepared.snapshot.asset_meta.keys().cloned().collect();
    let effects = match core_transfer::commit(
        &mut target_session.core,
        &prepared.snapshot,
        prepared.target.target_zoom,
        prepared.target.viewport,
        prepared.target.anchor,
    ) {
        Ok(effects) => effects,
        Err(message) => {
            rollback_published_blobs(
                &prepared.target.library_root,
                &prepared.target.board,
                &report.published,
            );
            return Err(TransferFailure::CommitRejected(message));
        }
    };

    // `core_transfer::commit` converts `library::flush_assets` errors into `Effect::Error` inside
    // `Ok(effects)`: treat that as an atomic failure and roll back the bundle + newly published blobs.
    if let Some(message) = effects.iter().find_map(|effect| match effect {
        Effect::Error(msg) => Some(msg.clone()),
        _ => None,
    }) {
        let state = target_session.core.ui_state(false, false);
        let _ = target_session.core.dispatch(Event::Run(ref_core::action::Action::Undo), &state);
        rollback_published_blobs(
            &prepared.target.library_root,
            &prepared.target.board,
            &report.published,
        );
        return Err(TransferFailure::Storage(message));
    }

    Ok(TransferCommit { effects, report, merged_assets })
}

/// Apply a batch of ready [`OrderedDrop`]s (drained in order from `target_session.ordered_drops`)
/// and route every resulting effect to `owner` (or mark `dirty_view` if hidden).
///
/// Transfer failures surface an error toast on the target session without blocking subsequent
/// drops or leaving partial document edits.
pub(crate) fn apply_ready_outcomes<W: Copy>(
    outcomes: Vec<OrderedDrop>,
    target_session: &mut BoardSession,
    owner: Option<W>,
    library: &mut LibraryCoordinator,
    mut source_check: impl FnMut(&TransferSource) -> Result<(), TransferFailure>,
    now: Instant,
) -> (RoutedEffects<W>, Vec<Result<TransferCommit, TransferFailure>>) {
    let mut routed = RoutedEffects::default();
    let mut transfer_results = Vec::new();
    let current_root = library.root().to_path_buf();

    for outcome in outcomes {
        match outcome {
            OrderedDrop::None => {}
            OrderedDrop::Sync(payload) => {
                let state = target_session.core.ui_state(false, false);
                let effects = target_session.core.dispatch(Event::Drop(payload), &state);
                routed.extend(route_effects(target_session, effects, owner, now, true));
            }
            OrderedDrop::Resolved { target, primed, drop } => {
                if current_root != target.root
                    || target_session.core.board_id() != Some(target.board.as_str())
                {
                    continue;
                }
                for media in primed {
                    target_session.core.prime_media(media);
                }
                let state = target_session.core.ui_state(false, false);
                let effects = target_session.core.dispatch(Event::DropResolved(drop), &state);
                routed.extend(route_effects(target_session, effects, owner, now, true));
            }
            OrderedDrop::Transfer(prepared) => {
                match commit_prepared(prepared, target_session, |src| source_check(src), library) {
                    Ok(mut commit) => {
                        let effects = std::mem::take(&mut commit.effects);
                        push_direct_toasts(target_session, &effects);
                        // Unconditionally flush pending edits even if the last dispatched input on
                        // `target_session` was view-only (hover/wheel right before drop release);
                        // `send_pending()` also invalidates `topbar_cache` and clears `view_only`.
                        routed.extend(flush_pending_edits(target_session, now, SEND_GAP));
                        routed.extend(route_effects(target_session, effects, owner, now, false));
                        transfer_results.push(Ok(commit));
                    }
                    Err(failure) => {
                        if !matches!(failure, TransferFailure::SessionStale) {
                            target_session.core.push_error(failure.user_message(), "");
                            if let Some(w) = owner.filter(|_| target_session.is_mounted()) {
                                routed.extend(RoutedEffects {
                                    background: Vec::new(),
                                    window: Some((w, vec![WindowEffect::NotifyToast])),
                                    arm_send_timer: None,
                                });
                            } else {
                                target_session.mark_dirty_view();
                            }
                        }
                        transfer_results.push(Err(failure));
                    }
                }
            }
            OrderedDrop::TransferFailed { message } => {
                target_session.core.push_error(message.clone(), "");
                if let Some(w) = owner.filter(|_| target_session.is_mounted()) {
                    routed.extend(RoutedEffects {
                        background: Vec::new(),
                        window: Some((w, vec![WindowEffect::NotifyToast])),
                        arm_send_timer: None,
                    });
                } else {
                    target_session.mark_dirty_view();
                }
                transfer_results.push(Err(TransferFailure::Storage(message)));
            }
        }
    }

    (routed, transfer_results)
}

/// Convenience helper: deliver a `SessionEvent` and immediately apply any released `DropOrder`
/// transfers/drops in order.
pub(crate) fn deliver_and_apply<W: Copy>(
    target_session: &mut BoardSession,
    stamp: SessionStamp,
    event: SessionEvent,
    owner: Option<W>,
    library: &mut LibraryCoordinator,
    source_check: impl FnMut(&TransferSource) -> Result<(), TransferFailure>,
    now: Instant,
) -> (DeliveryResult<W>, Vec<Result<TransferCommit, TransferFailure>>) {
    let root = library.root().to_path_buf();
    let result = crate::services::delivery::deliver_event(
        target_session,
        stamp,
        event,
        owner,
        &root,
        now,
    );
    let DeliveryResult::Delivered { mut routed, mut follow_up } = result else {
        return (result, Vec::new());
    };
    let mut transfer_results = Vec::new();
    let mut remaining = Vec::new();
    let mut check = source_check;
    for item in follow_up.drain(..) {
        match item {
            DeliveryFollowUp::ReadyDrops(outcomes) => {
                let (drop_routed, results) = apply_ready_outcomes(
                    outcomes,
                    target_session,
                    owner,
                    library,
                    &mut check,
                    now,
                );
                routed.extend(drop_routed);
                transfer_results.extend(results);
            }
            other => remaining.push(other),
        }
    }
    (DeliveryResult::Delivered { routed, follow_up: remaining }, transfer_results)
}

fn check_source_readable(session: &BoardSession) -> Result<(), TransferFailure> {
    if session.is_closed() || session.core.board().is_none() {
        return Err(TransferFailure::SourceUnavailable(
            tr("No source board is open.").into_owned(),
        ));
    }
    if !session.core.board_visible() {
        return Err(TransferFailure::SourceUnavailable(
            tr("You do not have access to copy from this board.").into_owned(),
        ));
    }
    Ok(())
}

fn check_target_editable(session: &BoardSession) -> Result<String, TransferFailure> {
    if session.is_closed() || session.core.board().is_none() {
        return Err(TransferFailure::TargetNotEditable(
            tr("No board is open.").into_owned(),
        ));
    }
    if !session.core.accepts_drop() {
        return Err(TransferFailure::TargetNotEditable(
            tr("You can view this board but not edit it.").into_owned(),
        ));
    }
    let Some(board_id) = session.core.board_id().filter(|id| valid_board_id(id)) else {
        return Err(TransferFailure::TargetNotEditable(
            tr("Target board is unavailable.").into_owned(),
        ));
    };
    Ok(board_id.to_owned())
}

fn validate_placement(
    target_zoom: f64,
    viewport: [f64; 4],
    anchor: [f64; 2],
) -> Result<(), TransferFailure> {
    if !(target_zoom.is_finite() && target_zoom > 0.0)
        || !anchor.iter().all(|v| v.is_finite())
        || !viewport.iter().all(|v| v.is_finite())
        || viewport[2] <= 0.0
        || viewport[3] <= 0.0
    {
        return Err(TransferFailure::InvalidSnapshot(
            tr("Could not prepare the drop. Try again.").into_owned(),
        ));
    }
    Ok(())
}

fn validate_snapshot_structure(
    snapshot: &Snapshot,
    target_board: Option<&ref_core::doc::Board>,
) -> Result<(), TransferFailure> {
    if snapshot.items.is_empty()
        || !(snapshot.source_zoom.is_finite() && snapshot.source_zoom > 0.0)
    {
        return Err(TransferFailure::InvalidSnapshot(
            tr("Could not prepare the drop. Try again.").into_owned(),
        ));
    }
    let mut ids = BTreeSet::new();
    for item in &snapshot.items {
        if !ids.insert(item.id.as_str()) {
            return Err(TransferFailure::InvalidSnapshot(
                tr("Duplicate item in copied selection.").into_owned(),
            ));
        }
        if let Some(group) = &item.group
            && !snapshot.groups.contains_key(group)
        {
            return Err(TransferFailure::InvalidSnapshot(
                tr("Copied selection references a missing group.").into_owned(),
            ));
        }
    }
    // Cycle detection across snapshot.groups before any blob is published.
    for start in snapshot.groups.keys() {
        let mut seen = BTreeSet::new();
        let mut cur = Some(start.as_str());
        while let Some(id) = cur {
            if !seen.insert(id) {
                return Err(TransferFailure::InvalidSnapshot(
                    tr("Cycle in group hierarchy.").into_owned(),
                ));
            }
            cur = snapshot.groups.get(id).and_then(|g| g.parent.as_deref());
        }
    }
    if let Some(board) = target_board
        && board.items().len().saturating_add(snapshot.items.len()) > MAX_BOARD_ITEMS
    {
        return Err(TransferFailure::InvalidSnapshot(
            tr("Board contains too many items.").into_owned(),
        ));
    }
    Ok(())
}

fn map_transfer_error(err: TransferError, posters: &BTreeSet<String>) -> TransferFailure {
    match err {
        TransferError::Cancelled => TransferFailure::Cancelled,
        TransferError::SourceMissing { hash } => {
            let is_poster = posters.contains(&hash);
            TransferFailure::MissingBlob { hash, is_poster }
        }
        TransferError::InvalidBoardId(id) => {
            TransferFailure::InvalidSnapshot(format!("Invalid board id: {id}"))
        }
        TransferError::InvalidBlobHash(hash) => {
            TransferFailure::InvalidSnapshot(format!("Invalid blob hash: {hash}"))
        }
        other => TransferFailure::Storage(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::delivery::DeliveryHub;
    use crate::store::FileStore;
    use crate::workspace::WindowId;
    use ref_core::access::{AccessBody, Member, Role, SignedAccess};
    use ref_core::tool::{Tool, place};
    use ref_core::{Core, Device, Event, Platform};
    use std::sync::RwLock;

    struct TestDevice;
    impl Device for TestDevice {
        fn now_ms(&self) -> u64 { 20_000 }
        fn node_id(&self) -> String { ref_sync::node_id_from_key(&[9; 32]) }
        fn sign(&self, bytes: &[u8]) -> String { ref_sync::sign_with_key(&[9; 32], bytes) }
        fn machine_name(&self) -> String { "transfer-test".into() }
        fn process_id(&self) -> u32 { 88 }
    }

    const VIEW: [f64; 4] = [0.0, 0.0, 1200.0, 800.0];

    fn make_session(
        config_root: &Path,
        library_root: Arc<RwLock<PathBuf>>,
        session_id: u64,
        title: &str,
        items: Vec<ref_editor::Node>,
    ) -> (BoardSession, String) {
        let store = FileStore::with_roots(config_root.to_path_buf(), library_root);
        let mut core = Core::new(Box::new(store), session_id);
        core.set_platform(Platform::Mac);
        core.set_device(Box::new(TestDevice));
        ref_core::library::set_session_id(&mut core, session_id);
        ref_core::library::create_fixture(&mut core, title, items);
        let board_id = core.board_id().expect("fixture opens").to_owned();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Viewport(VIEW), &state);
        (BoardSession::init(core, session_id), board_id)
    }

    fn write_blob(root: &Path, board: &str, bytes: &[u8]) -> String {
        let hash = blake3::hash(bytes).to_hex().to_string();
        let dir = root.join("boards").join(board).join("blobs");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(&hash), bytes).unwrap();
        hash
    }

    fn write_catalog(root: &Path, board: &str, assets: &BTreeMap<String, Asset>) {
        let path = root.join("boards").join(board).join("assets.json");
        std::fs::write(path, serde_json::to_vec_pretty(assets).unwrap()).unwrap();
    }

    fn make_asset(hash: &str, name: &str, mime: &str, size: u64, poster: Option<String>) -> Asset {
        Asset {
            id: hash.into(),
            name: name.into(),
            mime: mime.into(),
            size,
            width: 320.0,
            height: 180.0,
            duration: None,
            poster,
            storage: "native".into(),
            dhash: None,
            animated: false,
        }
    }

    fn revoke_target_to_viewer(root: &Path, target: &mut BoardSession, target_board: &str) {
        let other_owner = ref_sync::node_id_from_key(&[3; 32]);
        let our_node = TestDevice.node_id();
        // Start with our device as an Editor on a shared board, then downgrade to Viewer.
        let make_signed = |rev: u64, role: Role| {
            let body = AccessBody {
                board: target_board.into(),
                owner_node: other_owner.clone(),
                rev,
                members: vec![
                    Member {
                        email: "owner@example.test".into(),
                        name: "Other Owner".into(),
                        role: Role::Owner,
                        nodes: vec![other_owner.clone()],
                        picture: String::new(),
                        expires_ms: None,
                        sub: String::new(),
                    },
                    Member {
                        email: "guest@example.test".into(),
                        name: "Guest".into(),
                        role,
                        nodes: vec![our_node.clone()],
                        picture: String::new(),
                        expires_ms: None,
                        sub: String::new(),
                    },
                ],
                ..Default::default()
            };
            let mut payload = b"miref-board-access-v1\0".to_vec();
            payload.extend(serde_json::to_vec(&body).unwrap());
            SignedAccess {
                signature: ref_sync::sign_with_key(&[3; 32], &payload),
                body,
            }
        };
        let access_dir = root.join("access");
        std::fs::create_dir_all(&access_dir).unwrap();
        let mut pin_bytes = b"miref-owner-pin-v1\0".to_vec();
        pin_bytes.extend(target_board.as_bytes());
        pin_bytes.push(0);
        pin_bytes.extend(other_owner.as_bytes());
        let pin = serde_json::json!({
            "board": target_board,
            "ownerNode": other_owner,
            "signature": TestDevice.sign(&pin_bytes),
        });
        std::fs::write(
            access_dir.join(format!("{target_board}.pin.json")),
            serde_json::to_vec(&pin).unwrap(),
        )
        .unwrap();
        let initial = make_signed(1, Role::Editor);
        std::fs::write(
            access_dir.join(format!("{target_board}.json")),
            serde_json::to_vec(&initial).unwrap(),
        )
        .unwrap();
        let _ = ref_core::sync::host(&mut target.core, target_board);
        assert!(target.core.accepts_drop(), "editor can edit before revocation");

        let revoked = make_signed(2, Role::Viewer);
        let msg = serde_json::json!({ "record": revoked });
        let state = target.core.ui_state(false, false);
        let _ = target.core.dispatch(
            Event::Net(ref_core::net::In::Access {
                board: target_board.into(),
                node: other_owner,
                bytes: serde_json::to_vec(&msg).unwrap(),
            }),
            &state,
        );
        assert!(!target.core.accepts_drop(), "target board is now read-only");
    }

    fn count_temp_files(root: &Path, board: &str) -> usize {
        let dir = root.join("boards").join(board).join("blobs");
        let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count()
    }

    #[test]
    fn cross_board_copy_stages_original_and_poster_merges_catalog_and_commits_one_undo_step() {
        let tmp = tempfile::tempdir().unwrap();
        let lib_root = Arc::new(RwLock::new(tmp.path().to_path_buf()));
        let mut coord = LibraryCoordinator::new(tmp.path());

        let video_bytes = b"fake-video-original-bytes-123456";
        let poster_bytes = b"fake-poster-image-bytes-abcdef";
        let video_hash = blake3::hash(video_bytes).to_hex().to_string();
        let poster_hash = blake3::hash(poster_bytes).to_hex().to_string();

        let mut video_node = place(Tool::Note, [100., 100.], 1., 0).unwrap();
        video_node.id = "vid1".into();
        video_node.kind = ref_editor::Kind::Image;
        video_node.asset = Some(video_hash.clone());
        video_node.width = 320.0;
        video_node.height = 180.0;

        let (mut src, src_board) =
            make_session(tmp.path(), lib_root.clone(), 1, "Source", vec![video_node]);
        let (mut dst, dst_board) = make_session(tmp.path(), lib_root.clone(), 2, "Target", vec![]);

        // Write original + poster blobs and put metadata ONLY in the pinned source disk catalog
        // (leaving `src.core.library.assets` empty) to verify disk catalog resolution!
        assert_eq!(write_blob(tmp.path(), &src_board, video_bytes), video_hash);
        assert_eq!(write_blob(tmp.path(), &src_board, poster_bytes), poster_hash);
        let mut src_catalog = BTreeMap::new();
        src_catalog.insert(
            video_hash.clone(),
            make_asset(&video_hash, "clip.mp4", "video/mp4", video_bytes.len() as u64, Some(poster_hash.clone())),
        );
        src_catalog.insert(
            poster_hash.clone(),
            make_asset(&poster_hash, "clip.poster.jpg", "image/jpeg", poster_bytes.len() as u64, None),
        );
        write_catalog(tmp.path(), &src_board, &src_catalog);

        let state = src.core.ui_state(false, false);
        src.core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &state);
        assert_eq!(src.core.selection(), &["vid1"]);

        let req = prepare_request(&src, [150., 150.], &mut dst, 0.5, VIEW, [400., 300.], &coord)
            .expect("request prepares");
        let cancel = AtomicBool::new(false);
        let prepared = stage_request(req, &cancel).expect("staging succeeds");
        assert!(prepared.snapshot.asset_meta.contains_key(&video_hash));
        assert!(prepared.snapshot.asset_meta.contains_key(&poster_hash));

        let commit = commit_prepared(
            prepared,
            &mut dst,
            |s| check_live_source(Some(&src), s, &TestDevice.node_id()),
            &mut coord,
        )
        .expect("commit succeeds");

        assert_eq!(commit.report.published.len(), 2);
        assert_eq!(dst.core.board().unwrap().items().len(), 1);
        assert!(dst.core.board().unwrap().can_undo());
        assert_eq!(count_temp_files(tmp.path(), &dst_board), 0);

        // Both original and poster bytes exist verbatim in target board's blobs/.
        assert_eq!(
            std::fs::read(tmp.path().join("boards").join(&dst_board).join("blobs").join(&video_hash)).unwrap(),
            video_bytes
        );
        assert_eq!(
            std::fs::read(tmp.path().join("boards").join(&dst_board).join("blobs").join(&poster_hash)).unwrap(),
            poster_bytes
        );

        // Target assets.json contains both original and poster records.
        let dst_catalog: BTreeMap<String, Asset> = serde_json::from_slice(
            &std::fs::read(tmp.path().join("boards").join(&dst_board).join("assets.json")).unwrap(),
        )
        .unwrap();
        assert!(dst_catalog.contains_key(&video_hash));
        assert!(dst_catalog.contains_key(&poster_hash));

        // Single undo removes the placed item cleanly.
        let dst_state = dst.core.ui_state(false, false);
        dst.core.dispatch(Event::Run(ref_core::action::Action::Undo), &dst_state);
        assert!(dst.core.board().unwrap().items().is_empty());
    }

    #[test]
    fn missing_poster_fails_atomically_with_zero_partial_edits_and_zero_temp_files() {
        let tmp = tempfile::tempdir().unwrap();
        let lib_root = Arc::new(RwLock::new(tmp.path().to_path_buf()));
        let mut coord = LibraryCoordinator::new(tmp.path());

        let video_bytes = b"original-video-present";
        let video_hash = blake3::hash(video_bytes).to_hex().to_string();
        let missing_poster_hash = blake3::hash(b"missing-poster").to_hex().to_string();

        let mut video_node = place(Tool::Note, [10., 10.], 1., 0).unwrap();
        video_node.id = "vid1".into();
        video_node.kind = ref_editor::Kind::Image;
        video_node.asset = Some(video_hash.clone());

        let (mut src, src_board) =
            make_session(tmp.path(), lib_root.clone(), 1, "Source", vec![video_node]);
        let (mut dst, dst_board) = make_session(tmp.path(), lib_root.clone(), 2, "Target", vec![]);

        // Original blob is present, but poster blob is NOT written to disk!
        write_blob(tmp.path(), &src_board, video_bytes);
        let mut src_catalog = BTreeMap::new();
        src_catalog.insert(
            video_hash.clone(),
            make_asset(
                &video_hash,
                "clip.mp4",
                "video/mp4",
                video_bytes.len() as u64,
                Some(missing_poster_hash.clone()),
            ),
        );
        write_catalog(tmp.path(), &src_board, &src_catalog);

        let state = src.core.ui_state(false, false);
        src.core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &state);

        let req = prepare_request(&src, [15., 15.], &mut dst, 1.0, VIEW, [100., 100.], &coord)
            .expect("request prepares");
        let seq = req.seq;
        let cancel = AtomicBool::new(false);
        let err = stage_request(req, &cancel).expect_err("missing poster must fail transfer");
        assert_eq!(
            err,
            TransferFailure::MissingBlob { hash: missing_poster_hash.clone(), is_poster: true }
        );

        // Deliver the failure through DropOrder: zero partial edits, zero blobs, zero temp files!
        let stamp = dst.stamp();
        let (_, results) = deliver_and_apply::<WindowId>(
            &mut dst,
            stamp,
            SessionEvent::TransferFailed { seq, message: err.user_message() },
            None,
            &mut coord,
            |s| check_live_source(Some(&src), s, &TestDevice.node_id()),
            Instant::now(),
        );
        assert_eq!(results.len(), 1);
        assert!(results[0].is_err());
        assert!(dst.core.board().unwrap().items().is_empty(), "zero items committed");
        assert!(!dst.core.board().unwrap().can_undo(), "zero undo steps created");
        assert!(
            !tmp.path().join("boards").join(&dst_board).join("blobs").join(&video_hash).exists(),
            "original video blob was not published when poster failed"
        );
        assert_eq!(count_temp_files(tmp.path(), &dst_board), 0, "all staging temps cleaned up");
    }

    #[test]
    fn out_of_order_drops_and_transfers_apply_in_submission_order() {
        let tmp = tempfile::tempdir().unwrap();
        let lib_root = Arc::new(RwLock::new(tmp.path().to_path_buf()));
        let mut coord = LibraryCoordinator::new(tmp.path());

        let mut note_a = place(Tool::Note, [0., 0.], 1., 0).unwrap();
        note_a.id = "na".into();
        note_a.text = "FIRST".into();
        let mut note_b = place(Tool::Note, [200., 0.], 1., 1).unwrap();
        note_b.id = "nb".into();
        note_b.text = "SECOND".into();

        let (mut src_a, _) =
            make_session(tmp.path(), lib_root.clone(), 1, "SourceA", vec![note_a]);
        let (mut src_b, _) =
            make_session(tmp.path(), lib_root.clone(), 2, "SourceB", vec![note_b]);
        let (mut dst, _) = make_session(tmp.path(), lib_root.clone(), 3, "Target", vec![]);

        let state_a = src_a.core.ui_state(false, false);
        src_a.core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &state_a);
        let state_b = src_b.core.ui_state(false, false);
        src_b.core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &state_b);

        // Submit FIRST (seq 0), then SECOND (seq 1).
        let req1 = prepare_request(&src_a, [10., 10.], &mut dst, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let req2 = prepare_request(&src_b, [210., 10.], &mut dst, 1.0, VIEW, [300., 100.], &coord).unwrap();
        assert_eq!((req1.seq, req2.seq), (0, 1));

        let cancel = AtomicBool::new(false);
        let prep1 = stage_request(req1, &cancel).unwrap();
        let prep2 = stage_request(req2, &cancel).unwrap();
        let stamp = dst.stamp();

        // SECOND completes BEFORE FIRST: must buffer and commit nothing yet!
        let (_, res2) = deliver_and_apply::<WindowId>(
            &mut dst,
            stamp,
            SessionEvent::TransferPrepared { seq: 1, prepared: prep2 },
            None,
            &mut coord,
            |_| Ok(()),
            Instant::now(),
        );
        assert!(res2.is_empty());
        assert!(dst.core.board().unwrap().items().is_empty());

        // FIRST completes now: BOTH land in order (FIRST then SECOND), so SECOND owns final selection and top z!
        let (_, res1) = deliver_and_apply::<WindowId>(
            &mut dst,
            stamp,
            SessionEvent::TransferPrepared { seq: 0, prepared: prep1 },
            None,
            &mut coord,
            |_| Ok(()),
            Instant::now(),
        );
        assert_eq!(res1.len(), 2);
        assert!(res1[0].is_ok() && res1[1].is_ok());
        let items = dst.core.board().unwrap().items();
        assert_eq!(items.len(), 2);
        let first = items.iter().find(|n| n.text == "FIRST").unwrap();
        let second = items.iter().find(|n| n.text == "SECOND").unwrap();
        assert!(second.z > first.z, "SECOND landed after FIRST in z order");
        assert_eq!(dst.core.selection(), &[second.id.clone()], "SECOND owns final selection");

        // Replaying an already-applied sequence (seq 0) is rejected cleanly with zero duplicate items.
        let req_replay = prepare_request(&src_a, [10., 10.], &mut dst, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let prep_replay = stage_request(req_replay, &cancel).unwrap();
        let (_, replay_res) = deliver_and_apply::<WindowId>(
            &mut dst,
            stamp,
            SessionEvent::TransferPrepared { seq: 0, prepared: prep_replay },
            None,
            &mut coord,
            |_| Ok(()),
            Instant::now(),
        );
        assert!(replay_res.is_empty());
        assert_eq!(dst.core.board().unwrap().items().len(), 2, "replay adds zero items");

        // Out-of-order failure: seq 2 fails, seq 3 succeeds -> seq 2 reports error and unblocks seq 3!
        let req_fail = prepare_request(&src_a, [10., 10.], &mut dst, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let req_ok = prepare_request(&src_b, [210., 10.], &mut dst, 1.0, VIEW, [300., 100.], &coord).unwrap();
        let prep_ok = stage_request(req_ok, &cancel).unwrap();
        // Complete the earlier leftover seq 2 (req_replay) as None first so queue is aligned.
        let (_, _) = deliver_and_apply::<WindowId>(
            &mut dst,
            stamp,
            SessionEvent::DropFailed { seq: 2 },
            None,
            &mut coord,
            |_| Ok(()),
            Instant::now(),
        );
        let (_, buffered) = deliver_and_apply::<WindowId>(
            &mut dst,
            stamp,
            SessionEvent::TransferPrepared { seq: req_fail.seq + 1, prepared: prep_ok },
            None,
            &mut coord,
            |_| Ok(()),
            Instant::now(),
        );
        assert!(buffered.is_empty(), "waits behind failed seq");
        let (_, drained) = deliver_and_apply::<WindowId>(
            &mut dst,
            stamp,
            SessionEvent::TransferFailed { seq: req_fail.seq, message: "storage error".into() },
            None,
            &mut coord,
            |_| Ok(()),
            Instant::now(),
        );
        assert_eq!(drained.len(), 2);
        assert!(drained[0].is_err() && drained[1].is_ok());
        assert_eq!(dst.core.board().unwrap().items().len(), 3, "only the succeeding transfer landed");
    }

    #[test]
    fn revoked_target_root_change_and_storage_failure_leave_zero_partial_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let lib_root = Arc::new(RwLock::new(tmp.path().to_path_buf()));
        let mut coord = LibraryCoordinator::new(tmp.path());

        let img_bytes = b"original-image-bytes-for-revocation-test";
        let img_hash = blake3::hash(img_bytes).to_hex().to_string();
        let mut img_node = place(Tool::Note, [10., 10.], 1., 0).unwrap();
        img_node.id = "img1".into();
        img_node.kind = ref_editor::Kind::Image;
        img_node.asset = Some(img_hash.clone());

        let (mut src, src_board) =
            make_session(tmp.path(), lib_root.clone(), 1, "Source", vec![img_node]);
        let (mut dst, dst_board) = make_session(tmp.path(), lib_root.clone(), 2, "Target", vec![]);
        write_blob(tmp.path(), &src_board, img_bytes);
        let mut src_catalog = BTreeMap::new();
        src_catalog.insert(
            img_hash.clone(),
            make_asset(&img_hash, "pic.png", "image/png", img_bytes.len() as u64, None),
        );
        write_catalog(tmp.path(), &src_board, &src_catalog);
        let state = src.core.ui_state(false, false);
        src.core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &state);

        // --- Case 0: Real check_live_source revocation (live revoked AND closed revoked) ---
        let other_owner_key = [4u8; 32];
        let other_owner = ref_sync::node_id_from_key(&other_owner_key);
        let our_node = TestDevice.node_id();
        let make_shared_access = |board_id: &str, rev: u64, include_us: bool| {
            let mut members = vec![Member {
                email: "owner@example.test".into(),
                name: "Other Owner".into(),
                role: Role::Owner,
                nodes: vec![other_owner.clone()],
                picture: String::new(),
                expires_ms: None,
                sub: String::new(),
            }];
            if include_us {
                members.push(Member {
                    email: "guest@example.test".into(),
                    name: "Guest".into(),
                    role: Role::Viewer,
                    nodes: vec![our_node.clone()],
                    picture: String::new(),
                    expires_ms: None,
                    sub: String::new(),
                });
            }
            let body = AccessBody {
                board: board_id.into(),
                owner_node: other_owner.clone(),
                rev,
                members,
                ..Default::default()
            };
            let mut payload = b"miref-board-access-v1\0".to_vec();
            payload.extend(serde_json::to_vec(&body).unwrap());
            SignedAccess {
                signature: ref_sync::sign_with_key(&other_owner_key, &payload),
                body,
            }
        };
        let write_shared_access = |board_id: &str, rev: u64, include_us: bool| {
            let record = make_shared_access(board_id, rev, include_us);
            let access_dir = tmp.path().join("access");
            std::fs::create_dir_all(&access_dir).unwrap();
            let pin_payload = owner_pin_bytes(board_id, &other_owner);
            let pin = serde_json::json!({
                "board": board_id,
                "ownerNode": other_owner,
                "signature": TestDevice.sign(&pin_payload),
            });
            std::fs::write(
                access_dir.join(format!("{board_id}.pin.json")),
                serde_json::to_vec(&pin).unwrap(),
            )
            .unwrap();
            std::fs::write(
                access_dir.join(format!("{board_id}.json")),
                serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
            record
        };

        let mut shared_note = place(Tool::Note, [10., 10.], 1., 0).unwrap();
        shared_note.id = "sh1".into();
        shared_note.kind = ref_editor::Kind::Image;
        shared_note.asset = Some(img_hash.clone());
        let (mut shared_src, shared_src_board) =
            make_session(tmp.path(), lib_root.clone(), 100, "SharedSource", vec![shared_note]);
        write_blob(tmp.path(), &shared_src_board, img_bytes);
        write_catalog(tmp.path(), &shared_src_board, &src_catalog);
        let _ = write_shared_access(&shared_src_board, 1, true);
        let _ = ref_core::sync::host(&mut shared_src.core, &shared_src_board);
        let sh_state = shared_src.core.ui_state(false, false);
        shared_src.core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &sh_state);

        // Live source revoked via `Event::Net(In::Access)` while staging: real `check_live_source` rejects!
        let (mut dst0, dst0_board) = make_session(tmp.path(), lib_root.clone(), 10, "Target0", vec![]);
        let req0 = prepare_request(&shared_src, [15., 15.], &mut dst0, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let cancel = AtomicBool::new(false);
        let prepared0 = stage_request(req0, &cancel).unwrap();
        assert_eq!(count_temp_files(tmp.path(), &dst0_board), 1);

        let revoked_record = make_shared_access(&shared_src_board, 2, false);
        let msg = serde_json::json!({ "record": revoked_record });
        let _ = shared_src.core.dispatch(
            Event::Net(ref_core::net::In::Access {
                board: shared_src_board.clone(),
                node: other_owner.clone(),
                bytes: serde_json::to_vec(&msg).unwrap(),
            }),
            &sh_state,
        );
        assert!(!shared_src.core.board_visible(), "revocation closes live source board");
        let err0 = commit_prepared(
            prepared0,
            &mut dst0,
            |s| check_live_source(Some(&shared_src), s, &our_node),
            &mut coord,
        )
        .expect_err("live revoked source must reject commit");
        assert!(matches!(err0, TransferFailure::SourceUnavailable(_)));
        assert!(dst0.core.board().unwrap().items().is_empty());
        assert!(!dst0.core.board().unwrap().can_undo());
        assert_eq!(count_temp_files(tmp.path(), &dst0_board), 0);

        // Closed source (`None`) after revocation also fails closed via on-disk access/<board>.json!
        let closed_source = TransferSource {
            session: shared_src.stamp(),
            board: Some(shared_src_board.clone()),
            library_root: tmp.path().to_path_buf(),
            root_generation: coord.generation(),
        };
        assert!(
            matches!(
                check_live_source(None, &closed_source, &our_node),
                Err(TransferFailure::SourceUnavailable(_))
            ),
            "closing a revoked shared tab must not bypass revocation"
        );

        // Unadmitted `.join` without a valid access record fails closed.
        let unadmitted_board = "unadmitted-board";
        std::fs::write(tmp.path().join("access").join(format!("{unadmitted_board}.join")), b"https://miref.app/#t=1").unwrap();
        let unadmitted_source = TransferSource {
            session: src.stamp(),
            board: Some(unadmitted_board.into()),
            library_root: tmp.path().to_path_buf(),
            root_generation: coord.generation(),
        };
        assert!(matches!(
            check_live_source(None, &unadmitted_source, &our_node),
            Err(TransferFailure::SourceUnavailable(_))
        ));

        // Still-admitted closed shared tab is allowed, and private tab navigated away/closed is allowed.
        let _ = write_shared_access(&shared_src_board, 3, true);
        assert!(check_live_source(None, &closed_source, &our_node).is_ok());
        let private_source = TransferSource {
            session: src.stamp(),
            board: Some(src_board.clone()),
            library_root: tmp.path().to_path_buf(),
            root_generation: coord.generation(),
        };
        // Even if `dst0` (a different session/board) is passed as the navigated-away source tab,
        // a local private board copy still succeeds.
        assert!(check_live_source(Some(&dst0), &private_source, &our_node).is_ok());
        assert!(check_live_source(None, &private_source, &our_node).is_ok());

        // --- Case 0b: Corrupt source blob fails staging with hash mismatch and zero temps ---
        let (mut dst0b, dst0b_board) = make_session(tmp.path(), lib_root.clone(), 11, "Target0b", vec![]);
        let req0b = prepare_request(&src, [15., 15.], &mut dst0b, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let src_blob_path = tmp.path().join("boards").join(&src_board).join("blobs").join(&img_hash);
        std::fs::write(&src_blob_path, b"corrupted-bytes-do-not-match-blake3").unwrap();
        let err0b = stage_request(req0b, &cancel).expect_err("corrupt source blob must fail");
        assert!(matches!(err0b, TransferFailure::Storage(_)));
        assert_eq!(count_temp_files(tmp.path(), &dst0b_board), 0);
        // Restore valid source blob for remaining cases.
        std::fs::write(&src_blob_path, img_bytes).unwrap();

        // --- Case 1: Target board revoked to Viewer while transfer was staging ---
        let req = prepare_request(&src, [15., 15.], &mut dst, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let prepared = stage_request(req, &cancel).unwrap();
        assert_eq!(count_temp_files(tmp.path(), &dst_board), 1, "staged temp exists before commit");

        revoke_target_to_viewer(tmp.path(), &mut dst, &dst_board);
        let err = commit_prepared(
            prepared,
            &mut dst,
            |s| check_live_source(Some(&src), s, &our_node),
            &mut coord,
        )
        .expect_err("revoked target must reject commit");
        assert!(matches!(err, TransferFailure::TargetNotEditable(_)));
        assert!(
            dst.core.board().is_none_or(|b| b.items().is_empty() && !b.can_undo()),
            "revoked target receives zero document/undo edits"
        );
        assert_eq!(count_temp_files(tmp.path(), &dst_board), 0, "staging temp removed on rejection");
        assert!(
            !tmp.path().join("boards").join(&dst_board).join("blobs").join(&img_hash).exists(),
            "blob never published to revoked target"
        );

        // --- Case 1b: Foreign-locked read-only target is rejected up front before staging ---
        let (dst_ro_owner, dst_ro_board) = make_session(tmp.path(), lib_root.clone(), 12, "TargetRO", vec![]);
        drop(dst_ro_owner);
        let lock = ref_core::library::BoardLock {
            machine: "other-machine".into(),
            pid: 999_999,
            timestamp_ms: TestDevice.now_ms(),
            ..Default::default()
        };
        std::fs::write(
            tmp.path().join("boards").join(&dst_ro_board).join(".lock"),
            serde_json::to_vec(&lock).unwrap(),
        )
        .unwrap();
        let ro_store = FileStore::with_roots(tmp.path().to_path_buf(), lib_root.clone());
        let mut ro_core = Core::new(Box::new(ro_store), 13);
        ro_core.set_platform(Platform::Mac);
        ro_core.set_device(Box::new(TestDevice));
        ref_core::library::set_session_id(&mut ro_core, 13);
        let ro_state = ro_core.ui_state(false, false);
        ro_core.dispatch(Event::OpenBoard(dst_ro_board.clone()), &ro_state);
        let mut dst_ro = BoardSession::init(ro_core, 13);
        assert!(dst_ro.core.board().is_some(), "foreign-locked board opens read-only");
        assert!(!dst_ro.core.accepts_drop(), "foreign-locked board refuses drops");
        let err_ro = prepare_request(&src, [15., 15.], &mut dst_ro, 1.0, VIEW, [100., 100.], &coord)
            .expect_err("read-only target must be rejected up front");
        assert!(matches!(err_ro, TransferFailure::TargetNotEditable(_)));
        assert_eq!(dst_ro.ordered_drops.pending_count(), 0, "no DropOrder seq reserved on up-front reject");
        assert!(dst_ro.core.board().unwrap().items().is_empty());
        assert_eq!(count_temp_files(tmp.path(), &dst_ro_board), 0);

        // --- Case 2: Library root migration starts while transfer was staging ---
        let (mut dst2, dst2_board) = make_session(tmp.path(), lib_root.clone(), 3, "Target2", vec![]);
        let req2 = prepare_request(&src, [15., 15.], &mut dst2, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let prepared2 = stage_request(req2, &cancel).unwrap();
        let new_root = tmp.path().join("moved-library");
        let mig = coord.begin_migration(&new_root).unwrap();
        let err2 = commit_prepared(
            prepared2,
            &mut dst2,
            |s| check_live_source(Some(&src), s, &our_node),
            &mut coord,
        )
        .expect_err("migrating root must reject commit");
        assert_eq!(err2, TransferFailure::LibraryMigrating);
        assert!(dst2.core.board().unwrap().items().is_empty());
        assert_eq!(count_temp_files(tmp.path(), &dst2_board), 0);

        // Finish migration to new_root so root generation bumps.
        coord.begin_copy(mig).unwrap();
        coord.finish_migration(mig, Ok(())).unwrap();

        // --- Case 3: Storage failure (target board directory removed before publish) ---
        // Windows cannot remove a board folder while the open session holds its files, so the
        // failure is staged only where the folder can disappear underneath the session.
        let mut coord3 = LibraryCoordinator::new(tmp.path());
        #[cfg(not(target_os = "windows"))]
        {
            let (mut dst3, dst3_board) = make_session(tmp.path(), lib_root.clone(), 4, "Target3", vec![]);
            let req3 = prepare_request(&src, [15., 15.], &mut dst3, 1.0, VIEW, [100., 100.], &coord3).unwrap();
            let prepared3 = stage_request(req3, &cancel).unwrap();
            // Remove the target board folder on disk to trigger storage failure during publish!
            std::fs::remove_dir_all(tmp.path().join("boards").join(&dst3_board)).unwrap();
            let err3 = commit_prepared(
                prepared3,
                &mut dst3,
                |s| check_live_source(Some(&src), s, &our_node),
                &mut coord3,
            )
            .expect_err("removed target folder must fail publish cleanly");
            assert!(matches!(err3, TransferFailure::Storage(_)));
            assert!(dst3.core.board().unwrap().items().is_empty());
            assert!(!dst3.core.board().unwrap().can_undo());
        }

        // --- Case 4: Target session generation invalidated (closed/replaced) ---
        let (mut dst4, dst4_board) = make_session(tmp.path(), lib_root.clone(), 5, "Target4", vec![]);
        let req4 = prepare_request(&src, [15., 15.], &mut dst4, 1.0, VIEW, [100., 100.], &coord3).unwrap();
        let prepared4 = stage_request(req4, &cancel).unwrap();
        dst4.invalidate_generation();
        let err4 = commit_prepared(
            prepared4,
            &mut dst4,
            |s| check_live_source(Some(&src), s, &our_node),
            &mut coord3,
        )
        .expect_err("stale session generation must reject commit");
        assert_eq!(err4, TransferFailure::SessionStale);
        assert!(dst4.core.board().unwrap().items().is_empty());
        assert_eq!(count_temp_files(tmp.path(), &dst4_board), 0);

        // --- Case 5: Worker spawn + cancellation via TransferCoordinator ---
        let mut hub: DeliveryHub<WindowId> = DeliveryHub::new();
        let (mut dst5, dst5_board) = make_session(tmp.path(), lib_root.clone(), 6, "Target5", vec![]);
        let sender = hub.register(dst5.id(), dst5.generation, None, false);
        let shared_lib = Arc::new(Mutex::new(LibraryCoordinator::new(tmp.path())));
        let transfers = Arc::new(TransferCoordinator::new());
        let req5 = prepare_request(
            &src,
            [15., 15.],
            &mut dst5,
            1.0,
            VIEW,
            [100., 100.],
            &shared_lib.lock().unwrap(),
        )
        .unwrap();
        spawn_transfer(req5, sender, shared_lib.clone(), transfers.clone()).unwrap();
        // Wait on the wake channel (no sleep!).
        let woken = hub.wake_receiver().recv_blocking().expect("worker wakes hub");
        assert_eq!(woken, dst5.id());
        let events = hub.drain_for_session(&dst5, None);
        assert_eq!(events.len(), 1);
        assert_eq!(transfers.active_count(), 0);
        assert_eq!(shared_lib.lock().unwrap().in_flight(), 0, "coordinator job drained");
        let stamp5 = dst5.stamp();
        let (_, res5) = deliver_and_apply::<WindowId>(
            &mut dst5,
            stamp5,
            events.into_iter().next().unwrap(),
            None,
            &mut shared_lib.lock().unwrap(),
            |s| check_live_source(Some(&src), s, &our_node),
            Instant::now(),
        );
        assert_eq!(res5.len(), 1);
        assert!(res5[0].is_ok());
        assert_eq!(dst5.core.board().unwrap().items().len(), 1);
        assert!(dst5.dirty_view, "hidden target tab marked dirty on transfer commit");
        assert_eq!(count_temp_files(tmp.path(), &dst5_board), 0);
    }

    #[test]
    fn corrupt_catalog_fails_atomically_and_missing_catalog_synthesizes_asset_for_shared_upload() {
        let tmp = tempfile::tempdir().unwrap();
        let lib_root = Arc::new(RwLock::new(tmp.path().to_path_buf()));
        let mut coord = LibraryCoordinator::new(tmp.path());
        let our_node = TestDevice.node_id();

        // Build a tiny real PNG so `sniff_mime_and_dims` recognizes image/png + 4x3 dims.
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 4, 3);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let pixels = vec![200u8; 4 * 3 * 4];
            enc.write_header().unwrap().write_image_data(&pixels).unwrap();
        }
        let img_hash = blake3::hash(&png_bytes).to_hex().to_string();

        let mut img_node = place(Tool::Note, [20., 20.], 1., 0).unwrap();
        img_node.id = "img-synth".into();
        img_node.kind = ref_editor::Kind::Image;
        img_node.asset = Some(img_hash.clone());

        let (mut src, src_board) =
            make_session(tmp.path(), lib_root.clone(), 21, "SynthSrc", vec![img_node]);
        let (mut dst, dst_board) = make_session(tmp.path(), lib_root.clone(), 22, "SynthDst", vec![]);
        write_blob(tmp.path(), &src_board, &png_bytes);
        let src_state = src.core.ui_state(false, false);
        src.core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &src_state);

        // 1. Corrupt source assets.json fails `stage_request` with Storage instead of swallowing.
        let src_catalog_path = tmp.path().join("boards").join(&src_board).join("assets.json");
        std::fs::write(&src_catalog_path, b"{not-valid-json").unwrap();
        let req_bad_src =
            prepare_request(&src, [25., 25.], &mut dst, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let cancel = AtomicBool::new(false);
        let err_src = stage_request(req_bad_src, &cancel)
            .expect_err("corrupt source assets.json must fail loudly");
        assert!(matches!(err_src, TransferFailure::Storage(_)));
        std::fs::remove_file(&src_catalog_path).unwrap();

        // 2. Missing source assets.json synthesizes Asset metadata from verified blob headers!
        let req_synth =
            prepare_request(&src, [25., 25.], &mut dst, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let prepared_synth = stage_request(req_synth, &cancel).expect("missing source catalog synthesizes");
        let meta = prepared_synth
            .snapshot
            .asset_meta
            .get(&img_hash)
            .expect("synthesized Asset present");
        assert_eq!(meta.mime, "image/png");
        assert_eq!((meta.width, meta.height), (4.0, 3.0));
        assert_eq!(meta.size, png_bytes.len() as u64);

        // 3. Corrupt target assets.json rejects commit BEFORE publishing blobs or mutating Loro.
        let dst_catalog_path = tmp.path().join("boards").join(&dst_board).join("assets.json");
        std::fs::write(&dst_catalog_path, b"{corrupt-target").unwrap();
        let err_dst = commit_prepared(
            prepared_synth,
            &mut dst,
            |s| check_live_source(Some(&src), s, &our_node),
            &mut coord,
        )
        .expect_err("corrupt target assets.json must reject before publish");
        assert!(matches!(err_dst, TransferFailure::Storage(_)));
        assert!(dst.core.board().unwrap().items().is_empty(), "zero items committed");
        assert!(!dst.core.board().unwrap().can_undo(), "zero undo steps committed");
        assert!(
            !tmp.path().join("boards").join(&dst_board).join("blobs").join(&img_hash).exists(),
            "blob must not be published when target catalog is corrupt"
        );
        assert_eq!(count_temp_files(tmp.path(), &dst_board), 0);
        std::fs::remove_file(&dst_catalog_path).unwrap();

        // 4. On a shared target board, synthesized Asset metadata populates assets.json AND
        //    queues `pending_uploads` AND flushes sync even when `last_event_view_only() == true`!
        let body = AccessBody {
            board: dst_board.clone(),
            owner_node: our_node.clone(),
            rev: 1,
            members: vec![Member {
                email: "owner@example.test".into(),
                name: "Owner".into(),
                role: Role::Owner,
                nodes: vec![our_node.clone()],
                picture: String::new(),
                expires_ms: None,
                sub: String::new(),
            }],
            ..Default::default()
        };
        let mut payload = b"miref-board-access-v1\0".to_vec();
        payload.extend(serde_json::to_vec(&body).unwrap());
        let record = SignedAccess { signature: TestDevice.sign(&payload), body };
        let access_dir = tmp.path().join("access");
        std::fs::create_dir_all(&access_dir).unwrap();
        std::fs::write(
            access_dir.join(format!("{dst_board}.json")),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let _ = ref_core::sync::host(&mut dst.core, &dst_board);
        let dst_state = dst.core.ui_state(false, false);
        let _ = dst.core.dispatch(
            Event::Net(ref_core::net::In::PeerUp {
                board: dst_board.clone(),
                node: "peer-1".into(),
                user: ref_core::net::PeerUser {
                    name: "Peer".into(),
                    email: "peer@example.test".into(),
                    color: "#224466".into(),
                    picture: String::new(),
                },
            }),
            &dst_state,
        );

        // Put `dst.core` into `last_event_view_only() == true` via a view-only wheel event right
        // before the drop commits!
        let _ = dst.core.dispatch(
            Event::Wheel(ref_core::gesture::Wheel {
                at: [400., 300.],
                dx: 0.,
                dy: -10.,
                ctrl: false,
                shift: false,
                alt: false,
                lines: false,
                precise: false,
            }),
            &dst_state,
        );
        assert!(dst.core.last_event_view_only(), "wheel sets last_event_view_only");

        let (mut dst_clean, _) = make_session(tmp.path(), lib_root.clone(), 23, "Unused", vec![]);
        let _ = &mut dst_clean;
        // Clear earlier pending DropOrder sequences from failed test cases on `dst`.
        dst.ordered_drops.clear();
        let req_ok =
            prepare_request(&src, [25., 25.], &mut dst, 1.0, VIEW, [100., 100.], &coord).unwrap();
        let seq = req_ok.seq;
        let prep_ok = stage_request(req_ok, &cancel).unwrap();
        let stamp = dst.stamp();
        let (delivery_res, results) = deliver_and_apply::<WindowId>(
            &mut dst,
            stamp,
            SessionEvent::TransferPrepared { seq, prepared: prep_ok },
            None,
            &mut coord,
            |s| check_live_source(Some(&src), s, &our_node),
            Instant::now(),
        );
        assert_eq!(results.len(), 1);
        assert!(results[0].is_ok());
        assert!(
            !dst.core.last_event_view_only(),
            "transfer commit cleared view_only via send_pending / invalidate_topbar"
        );
        assert!(
            dst.core.pending_uploads().contains(&img_hash),
            "synthesized Asset triggered sync::note_pending_upload on shared target board"
        );
        match delivery_res {
            DeliveryResult::Delivered { routed, .. } => {
                assert!(
                    routed
                        .background
                        .iter()
                        .any(|e| matches!(e, crate::services::delivery::BackgroundEffect::Net(_))),
                    "transfer commit flushed pending sync edits even after view-only wheel: {routed:?}"
                );
            }
            other => panic!("expected Delivered, got {other:?}"),
        }

        // 5. Direct non-dispatch `Effect::Error` / `Effect::Notice` payloads reach Core's toast stack.
        push_direct_toasts(
            &mut dst,
            &[
                Effect::Error("direct transfer error".into()),
                Effect::Notice("direct transfer notice".into()),
            ],
        );
        let toasts_debug = format!("{:?}", dst.core.panel(ref_core::ui::Panel::Toasts));
        assert!(toasts_debug.contains("direct transfer error"), "toasts: {toasts_debug}");
        assert!(toasts_debug.contains("direct transfer notice"), "toasts: {toasts_debug}");
    }
}
