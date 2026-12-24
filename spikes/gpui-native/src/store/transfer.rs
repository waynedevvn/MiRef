//! Bounded-chunk BLAKE3-verified blob transfer between boards.
//!
//! Used by off-GUI-thread cross-board copy workers (wired in Wave 3 `tabs-service-delivery`).
//! Streams original media and poster blobs in fixed-size chunks from source board or legacy
//! storage into target staging files, verifying board IDs, blob hashes, byte size limits and
//! cryptographic BLAKE3 digests before atomically publishing into the target board's `blobs/`
//! directory.
//!
//! Drop of an unpublished [`StagedTransfer`] automatically cleans up every staging `.tmp` file so
//! mid-stream failures, hash mismatches, cancellations or revoked targets leave zero stray files
//! and zero partial target mutations.
#![allow(dead_code)]

use ref_core::library::{self, MAX_MEDIA_FILE_BYTES};
use ref_core::ops::transfer::MediaRef;
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Default streaming buffer size per transfer batch (256 KiB).
pub const STREAM_CHUNK_BYTES: usize = 256 * 1024;
/// Minimum allowed custom chunk size (64 B — keeps tests fast while remaining bounded).
const MIN_CHUNK_BYTES: usize = 64;
/// Maximum allowed custom chunk size (4 MiB — guarantees bounded memory even if misconfigured).
const MAX_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Whether `id` is a safe local board folder identifier (matching `ref_core::library::valid_id`).
pub fn valid_board_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Collect and validate every unique original and poster blob hash from `refs`, preserving order.
pub fn collect_media_hashes(refs: &[MediaRef]) -> Result<Vec<String>, TransferError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in refs {
        for hash in std::iter::once(&item.hash).chain(&item.poster) {
            if !library::valid_blob_hash(hash) {
                return Err(TransferError::InvalidBlobHash(hash.clone()));
            }
            if seen.insert(hash) {
                out.push(hash.clone());
            }
        }
    }
    Ok(out)
}

/// Parameters for one bounded cross-board blob transfer batch.
#[derive(Clone, Debug)]
pub struct TransferSpec {
    pub(crate) originals: std::collections::BTreeMap<String, Vec<u8>>,
    /// Pinned source library root directory.
    pub source_root: PathBuf,
    /// Source board ID (`None` restricts lookups to legacy `<source_root>/blobs/<hash>`).
    pub source_board: Option<String>,
    /// Pinned target library root directory.
    pub target_root: PathBuf,
    /// Destination board ID (must already exist on disk under `<target_root>/boards/<id>`).
    pub target_board: String,
    /// Content hashes (originals and posters) to ensure exist on the target board.
    pub hashes: Vec<String>,
    /// Maximum byte size permitted per blob (defaults to [`MAX_MEDIA_FILE_BYTES`]).
    pub max_blob_bytes: u64,
    /// Bounded chunk size for streaming reads and writes (clamped to `64 B..=4 MiB`).
    pub chunk_size: usize,
}

impl TransferSpec {
    /// Build a transfer between two boards in the same pinned library root.
    pub fn same_library(
        library_root: PathBuf,
        source_board: Option<String>,
        target_board: String,
        hashes: Vec<String>,
    ) -> Self {
        Self {
            originals: Default::default(),
            source_root: library_root.clone(),
            source_board,
            target_root: library_root,
            target_board,
            hashes,
            max_blob_bytes: MAX_MEDIA_FILE_BYTES,
            chunk_size: STREAM_CHUNK_BYTES,
        }
    }

    /// Build a transfer directly from a selection snapshot's [`MediaRef`] list (originals + posters).
    pub fn from_media_refs(
        library_root: PathBuf,
        source_board: Option<String>,
        target_board: String,
        refs: &[MediaRef],
    ) -> Result<Self, TransferError> {
        let hashes = collect_media_hashes(refs)?;
        Ok(Self::same_library(library_root, source_board, target_board, hashes))
    }

    /// Override the per-blob byte limit.
    pub fn with_max_blob_bytes(mut self, max_blob_bytes: u64) -> Self {
        self.max_blob_bytes = max_blob_bytes;
        self
    }

    /// Override the streaming chunk size (clamped to bounded limits).
    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = chunk_size;
        self
    }

    fn effective_chunk_size(&self) -> usize {
        self.chunk_size.clamp(MIN_CHUNK_BYTES, MAX_CHUNK_BYTES)
    }
}

/// Errors produced while validating, staging or publishing cross-board blobs.
#[derive(Debug)]
pub enum TransferError {
    InvalidBoardId(String),
    InvalidBlobHash(String),
    SourceRootMissing(PathBuf),
    TargetBoardMissing(PathBuf),
    SourceMissing { hash: String },
    TooLarge { hash: String, size: u64, limit: u64 },
    HashMismatch { hash: String, actual: String },
    Cancelled,
    Io { hash: Option<String>, source: io::Error },
}

impl fmt::Display for TransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBoardId(id) => write!(f, "invalid board id: {id:?}"),
            Self::InvalidBlobHash(hash) => write!(f, "invalid blob hash: {hash:?}"),
            Self::SourceRootMissing(path) => {
                write!(f, "source library folder is unavailable: {}", path.display())
            }
            Self::TargetBoardMissing(path) => {
                write!(f, "target board folder no longer exists: {}", path.display())
            }
            Self::SourceMissing { hash } => write!(f, "missing source blob {hash}"),
            Self::TooLarge { hash, size, limit } => {
                write!(f, "blob {hash} exceeds size limit ({size} > {limit} bytes)")
            }
            Self::HashMismatch { hash, actual } => {
                write!(f, "blob hash mismatch: expected {hash}, got {actual}")
            }
            Self::Cancelled => write!(f, "blob transfer cancelled"),
            Self::Io { hash: Some(hash), source } => write!(f, "blob {hash} I/O error: {source}"),
            Self::Io { hash: None, source } => write!(f, "blob transfer I/O error: {source}"),
        }
    }
}

impl std::error::Error for TransferError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Outcome of publishing a [`StagedTransfer`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferReport {
    /// Hashes newly streamed and atomically published into the target board.
    pub published: Vec<String>,
    /// Hashes already present and verified on the target board (not rewritten).
    pub reused: Vec<String>,
    /// Total source bytes streamed into staging files.
    pub bytes_streamed: u64,
}

/// Hold a directory open across staging and publication. On Unix all mutations are relative to
/// its descriptor. On Windows denying delete sharing pins the path against rename/deletion.
#[derive(Debug)]
struct PinnedDir {
    path: PathBuf,
    file: File,
}

impl PinnedDir {
    fn open(path: PathBuf) -> io::Result<Self> {
        let file = open_directory(&path)?;
        Ok(Self { path, file })
    }

    fn child(&self, name: &str) -> io::Result<Self> {
        let path = self.path.join(name);
        #[cfg(unix)]
        let file = self.open_at(name, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
        #[cfg(windows)]
        let file = open_directory(&path)?;
        Ok(Self { path, file })
    }

    fn create_dir(&self, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let name = component(name);
            // SAFETY: the parent descriptor and the single NUL-terminated component are live.
            fs_result(unsafe { libc::mkdirat(self.file.as_raw_fd(), name.as_ptr(), 0o777) })
        }
        #[cfg(windows)]
        fs::create_dir(self.path.join(name))
    }

    fn open_blob(&self, name: &str) -> io::Result<File> {
        #[cfg(unix)]
        let file = self.open_at(name, libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK)?;
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(self.path.join(name))?
        };
        let meta = file.metadata()?;
        if !meta.is_file() || super::is_redirected(&meta) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid target blob"));
        }
        Ok(file)
    }

    fn create_temp(&self, name: &str) -> io::Result<File> {
        #[cfg(unix)]
        {
            self.open_at(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
        }
        #[cfg(windows)]
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(name))
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let (from, to) = (component(from), component(to));
            let fd = self.file.as_raw_fd();
            // SAFETY: both components and their shared directory descriptor are live.
            fs_result(unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) })
        }
        #[cfg(windows)]
        fs::rename(self.path.join(from), self.path.join(to))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let name = component(name);
            // SAFETY: the parent descriptor and the single NUL-terminated component are live.
            fs_result(unsafe { libc::unlinkat(self.file.as_raw_fd(), name.as_ptr(), 0) })
        }
        #[cfg(windows)]
        fs::remove_file(self.path.join(name))
    }

    fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        super::sync_file_tolerant(&self.file)?;
        Ok(())
    }

    fn is_attached(&self) -> bool {
        let Ok(pinned) = self.file.metadata() else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(&self.path).is_ok_and(|current| {
                current.is_dir() && (current.dev(), current.ino()) == (pinned.dev(), pinned.ino())
            })
        }
        #[cfg(windows)]
        {
            pinned.is_dir() && !super::is_redirected(&pinned)
        }
    }

    #[cfg(unix)]
    fn open_at(&self, name: &str, flags: libc::c_int) -> io::Result<File> {
        use std::os::fd::{AsRawFd, FromRawFd};
        let name = component(name);
        // SAFETY: the parent descriptor and the single NUL-terminated component are live.
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC,
                0o666 as libc::c_int,
            )
        };
        fs_result(fd)?;
        // SAFETY: openat returned a new owned file descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

#[cfg(unix)]
fn component(name: &str) -> std::ffi::CString {
    debug_assert!(!name.contains('/') && !matches!(name, "." | ".."));
    std::ffi::CString::new(name).expect("validated filesystem component")
}

#[cfg(unix)]
fn fs_result(result: libc::c_int) -> io::Result<()> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn open_directory(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || super::is_redirected(&meta) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid target directory"));
    }
    Ok(file)
}

fn open_or_create_blobs(board: &PinnedDir) -> io::Result<PinnedDir> {
    match board.child("blobs") {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            match board.create_dir("blobs") {
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                result => result?,
            }
            board.child("blobs")
        }
        result => result,
    }
}

fn transfer_io(hash: Option<&str>, source: io::Error) -> TransferError {
    TransferError::Io { hash: hash.map(str::to_owned), source }
}

#[derive(Debug)]
struct StagedEntry {
    hash: String,
    expected: blake3::Hash,
    temp: String,
}

struct InstalledBlob<'a> {
    hash: &'a str,
    backup: Option<String>,
}

/// Verified blobs staged under the target board's `blobs/` folder, awaiting atomic publication.
/// Dropping a batch removes every remaining staging file through the pinned directory.
#[derive(Debug)]
pub struct StagedTransfer {
    root: PinnedDir,
    boards: PinnedDir,
    board: PinnedDir,
    blobs: Option<PinnedDir>,
    staged: Vec<StagedEntry>,
    reused: Vec<(String, blake3::Hash)>,
    bytes_streamed: u64,
    max_blob_bytes: u64,
    chunk_size: usize,
}

impl StagedTransfer {
    /// Number of blobs newly staged in temp files ready for atomic publish.
    pub fn staged_count(&self) -> usize {
        self.staged.len()
    }

    /// Number of valid target blobs reused without re-copying.
    pub fn reused_count(&self) -> usize {
        self.reused.len()
    }

    /// Total source bytes streamed while staging this batch.
    pub fn bytes_streamed(&self) -> u64 {
        self.bytes_streamed
    }

    /// Explicitly discard all staged temp files without publishing.
    pub fn abort(self) {
        drop(self);
    }

    fn check_target(&self) -> Result<(), TransferError> {
        if self.root.is_attached()
            && self.boards.is_attached()
            && self.board.is_attached()
            && self.blobs.as_ref().is_none_or(PinnedDir::is_attached)
        {
            Ok(())
        } else {
            Err(TransferError::TargetBoardMissing(self.board.path.clone()))
        }
    }

    /// Publish verified files by atomic rename and roll back if any entry fails.
    pub fn publish(self) -> Result<TransferReport, TransferError> {
        self.publish_with(|dir, from, to| super::rename_with_retry(|| dir.rename(from, to)))
    }

    fn publish_with(
        self,
        mut rename: impl FnMut(&PinnedDir, &str, &str) -> io::Result<()>,
    ) -> Result<TransferReport, TransferError> {
        let _publication = super::BLOB_PUBLICATION_LOCK.lock().unwrap();
        self.check_target()?;
        let mut report = TransferReport { bytes_streamed: self.bytes_streamed, ..Default::default() };
        let Some(blobs) = self.blobs.as_ref() else {
            return Ok(report);
        };
        let mut buf = vec![0; self.chunk_size];
        for (hash, expected) in &self.reused {
            if !verify_existing_blob(blobs, hash, *expected, self.max_blob_bytes, &mut buf, None)? {
                return Err(transfer_io(
                    Some(hash),
                    io::Error::new(io::ErrorKind::InvalidData, "verified target blob changed"),
                ));
            }
            report.reused.push(hash.clone());
        }

        let mut installed = Vec::with_capacity(self.staged.len());
        let result = (|| {
            for entry in &self.staged {
                let hash = &entry.hash;
                // Another worker may have published the same key while we streamed, or an
                // earlier rename in this batch may alias this spelling on a case-insensitive disk.
                if verify_existing_blob(blobs, hash, entry.expected, self.max_blob_bytes, &mut buf, None)? {
                    report.reused.push(hash.clone());
                    continue;
                }
                let backup = backup_blob(blobs, hash).map_err(|err| transfer_io(Some(hash), err))?;
                if let Err(err) = rename(blobs, &entry.temp, hash) {
                    if let Some(backup) = backup {
                        let _ = blobs.remove(&backup);
                    }
                    return Err(transfer_io(Some(hash), err));
                }
                installed.push(InstalledBlob { hash, backup });
                report.published.push(hash.clone());
            }
            blobs.sync().map_err(|err| transfer_io(None, err))?;
            self.check_target()
        })();

        if let Err(original) = result {
            let mut rollback_error = None;
            for entry in installed.into_iter().rev() {
                let rollback = match entry.backup {
                    Some(backup) => super::rename_with_retry(|| blobs.rename(&backup, entry.hash)),
                    None => match blobs.remove(entry.hash) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                        other => other,
                    },
                };
                if let Err(err) = rollback {
                    rollback_error = Some(err);
                }
            }
            let _ = blobs.sync();
            return Err(match rollback_error {
                Some(err) => transfer_io(
                    None,
                    io::Error::new(
                        err.kind(),
                        format!("{original}; could not roll back publication: {err}"),
                    ),
                ),
                None => original,
            });
        }
        for entry in installed {
            if let Some(backup) = entry.backup {
                let _ = blobs.remove(&backup);
            }
        }
        Ok(report)
    }
}

/// Keep the prior bytes available for rollback while the replacement is published by rename.
fn backup_blob(blobs: &PinnedDir, hash: &str) -> io::Result<Option<String>> {
    let mut prior = match blobs.open_blob(hash) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let name = temp_name(hash, "backup");
    let mut file = blobs.create_temp(&name)?;
    let guard = TempFileGuard { dir: blobs, name: Some(name) };
    let result = io::copy(&mut prior, &mut file).and_then(|_| super::sync_file_tolerant(&file));
    drop(file);
    result?;
    Ok(Some(guard.disarm()))
}

impl Drop for StagedTransfer {
    fn drop(&mut self) {
        if let Some(blobs) = &self.blobs {
            for entry in &self.staged {
                let _ = blobs.remove(&entry.temp);
            }
        }
    }
}

struct TempFileGuard<'a> {
    dir: &'a PinnedDir,
    name: Option<String>,
}

impl TempFileGuard<'_> {
    fn disarm(mut self) -> String {
        self.name.take().expect("temp file guard already disarmed")
    }
}

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if let Some(name) = &self.name {
            let _ = self.dir.remove(name);
        }
    }
}

fn temp_name(hash: &str, purpose: &str) -> String {
    format!(".{hash}.{}.{purpose}.{}.tmp", std::process::id(), super::next_temp_seq())
}

/// Stage all blobs described by `spec` into verified target temp files without publishing yet.
pub fn stage_blobs(spec: &TransferSpec) -> Result<StagedTransfer, TransferError> {
    stage_blobs_internal(spec, None, |_, _, _| Ok(()))
}

/// Stage all blobs described by `spec`, checking `cancelled` between chunks.
pub fn stage_blobs_cancellable(
    spec: &TransferSpec,
    cancelled: &AtomicBool,
) -> Result<StagedTransfer, TransferError> {
    stage_blobs_internal(spec, Some(cancelled), |_, _, _| Ok(()))
}

/// Stage and atomically publish all blobs described by `spec` in one call.
pub fn transfer_blobs(spec: &TransferSpec) -> Result<TransferReport, TransferError> {
    stage_blobs(spec)?.publish()
}

/// Stage and atomically publish all blobs described by `spec`, honouring `cancelled`.
pub fn transfer_blobs_cancellable(
    spec: &TransferSpec,
    cancelled: &AtomicBool,
) -> Result<TransferReport, TransferError> {
    stage_blobs_cancellable(spec, cancelled)?.publish()
}

fn is_cancelled(flag: Option<&AtomicBool>) -> bool {
    flag.is_some_and(|c| c.load(Ordering::Relaxed))
}

fn stage_blobs_internal<F>(
    spec: &TransferSpec,
    cancelled: Option<&AtomicBool>,
    mut on_chunk: F,
) -> Result<StagedTransfer, TransferError>
where
    F: FnMut(&str, usize, u64) -> io::Result<()>,
{
    if !valid_board_id(&spec.target_board) {
        return Err(TransferError::InvalidBoardId(spec.target_board.clone()));
    }
    if let Some(src) = &spec.source_board
        && !valid_board_id(src)
    {
        return Err(TransferError::InvalidBoardId(src.clone()));
    }

    // Deduplicate storage keys. Distinct spellings of a digest are distinct paths on disk.
    let mut seen = HashSet::new();
    let mut unique_hashes = Vec::with_capacity(spec.hashes.len());
    for hash in &spec.hashes {
        if !library::valid_blob_hash(hash) {
            return Err(TransferError::InvalidBlobHash(hash.clone()));
        }
        let expected = blake3::Hash::from_hex(hash)
            .map_err(|_| TransferError::InvalidBlobHash(hash.clone()))?;
        if seen.insert(hash.as_str()) {
            unique_hashes.push((hash.clone(), expected));
        }
    }

    let target_path = spec.target_root.join("boards").join(&spec.target_board);
    let target_error = |err: io::Error| {
        if err.kind() == io::ErrorKind::NotFound {
            TransferError::TargetBoardMissing(target_path.clone())
        } else {
            transfer_io(None, err)
        }
    };
    let root = fs::canonicalize(&spec.target_root)
        .and_then(PinnedDir::open)
        .map_err(target_error)?;
    let boards = root.child("boards").map_err(target_error)?;
    let board = boards.child(&spec.target_board).map_err(target_error)?;
    let blobs = (!unique_hashes.is_empty())
        .then(|| open_or_create_blobs(&board))
        .transpose()
        .map_err(target_error)?;
    let chunk_size = spec.effective_chunk_size();
    let mut batch = StagedTransfer {
        root,
        boards,
        board,
        blobs,
        staged: Vec::new(),
        reused: Vec::new(),
        bytes_streamed: 0,
        max_blob_bytes: spec.max_blob_bytes,
        chunk_size,
    };
    batch.check_target()?;
    let Some(blobs) = &batch.blobs else {
        return Ok(batch);
    };

    // One fixed-size chunk buffer reused across every blob in the batch.
    let mut buf = vec![0u8; chunk_size];

    for (hash, expected_hash) in unique_hashes {
        if is_cancelled(cancelled) {
            return Err(TransferError::Cancelled);
        }
        if verify_existing_blob(blobs, &hash, expected_hash, spec.max_blob_bytes, &mut buf, cancelled)? {
            batch.reused.push((hash, expected_hash));
            continue;
        }

        // The link worker already checked these bytes. Other media comes from a pinned blob handle.
        let mut local;
        let mut linked;
        let (source, size): (&mut dyn Read, u64) = if let Some(bytes) = spec.originals.get(&hash) {
            linked = bytes.as_slice();
            (&mut linked, bytes.len() as u64)
        } else {
            local = open_source_blob(&spec.source_root, spec.source_board.as_deref(), &hash)?;
            let meta = local.metadata().map_err(|source| transfer_io(Some(&hash), source))?;
            if !meta.is_file() {
                return Err(transfer_io(Some(&hash), io::Error::new(io::ErrorKind::InvalidData, "source blob is not a regular file")));
            }
            (&mut local, meta.len())
        };
        if size > spec.max_blob_bytes {
            return Err(TransferError::TooLarge { hash, size, limit: spec.max_blob_bytes });
        }

        batch.check_target()?;
        let temp = temp_name(&hash, "stage");
        let file = blobs.create_temp(&temp).map_err(|err| transfer_io(Some(&hash), err))?;
        let guard = TempFileGuard { dir: blobs, name: Some(temp) };
        // Close the stream before the guard removes its name on early return.
        let mut dst_file = file;

        let mut hasher = blake3::Hasher::new();
        let mut total: u64 = 0;
        let mut chunk_index: usize = 0;
        loop {
            if is_cancelled(cancelled) {
                return Err(TransferError::Cancelled);
            }
            let n = match source.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(source) => {
                    return Err(TransferError::Io {
                        hash: Some(hash.clone()),
                        source,
                    });
                }
            };
            total = total.saturating_add(n as u64);
            if total > spec.max_blob_bytes {
                return Err(TransferError::TooLarge {
                    hash,
                    size: total,
                    limit: spec.max_blob_bytes,
                });
            }
            dst_file.write_all(&buf[..n]).map_err(|source| TransferError::Io {
                hash: Some(hash.clone()),
                source,
            })?;
            hasher.update(&buf[..n]);
            chunk_index += 1;
            if let Err(source) = on_chunk(&hash, chunk_index, total) {
                return Err(TransferError::Io {
                    hash: Some(hash.clone()),
                    source,
                });
            }
        }
        dst_file.flush().map_err(|source| TransferError::Io {
            hash: Some(hash.clone()),
            source,
        })?;
        super::sync_file_tolerant(&dst_file).map_err(|source| TransferError::Io {
            hash: Some(hash.clone()),
            source,
        })?;
        drop(dst_file);

        let actual = hasher.finalize();
        if actual != expected_hash {
            return Err(TransferError::HashMismatch {
                hash,
                actual: actual.to_hex().to_string(),
            });
        }

        batch.bytes_streamed = batch.bytes_streamed.saturating_add(total);
        batch.staged.push(StagedEntry { hash, expected: expected_hash, temp: guard.disarm() });
    }

    batch.check_target()?;
    Ok(batch)
}

/// Verify that the target contains a bounded regular file with the expected digest.
fn verify_existing_blob(
    blobs: &PinnedDir,
    hash: &str,
    expected_hash: blake3::Hash,
    max_blob_bytes: u64,
    buf: &mut [u8],
    cancelled: Option<&AtomicBool>,
) -> Result<bool, TransferError> {
    let mut file = match blobs.open_blob(hash) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(transfer_io(Some(hash), err)),
    };
    let meta = file.metadata().map_err(|err| transfer_io(Some(hash), err))?;
    if meta.len() > max_blob_bytes {
        return Ok(false);
    }
    let mut hasher = blake3::Hasher::new();
    let mut total: u64 = 0;
    loop {
        if is_cancelled(cancelled) {
            return Err(TransferError::Cancelled);
        }
        match file.read(buf) {
            Ok(0) => break,
            Ok(n) => {
                total = total.saturating_add(n as u64);
                if total > max_blob_bytes {
                    return Ok(false);
                }
                hasher.update(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(transfer_io(Some(hash), err)),
        }
    }
    Ok(hasher.finalize() == expected_hash)
}

/// Open a source blob from `<source_root>/boards/<source_board>/blobs/<hash>`, falling back to
/// legacy `<source_root>/blobs/<hash>` when the board-scoped file is absent.
fn open_source_blob(
    source_root: &Path,
    source_board: Option<&str>,
    hash: &str,
) -> Result<File, TransferError> {
    if let Some(board) = source_board {
        let rel = library::blob_path(Some(board), hash)
            .ok_or_else(|| TransferError::InvalidBlobHash(hash.to_owned()))?;
        match File::open(source_root.join(rel)) {
            Ok(file) => return Ok(file),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(TransferError::Io {
                    hash: Some(hash.to_owned()),
                    source,
                });
            }
        }
    }
    let legacy_rel = library::legacy_blob_path(hash)
        .ok_or_else(|| TransferError::InvalidBlobHash(hash.to_owned()))?;
    match File::open(source_root.join(legacy_rel)) {
        Ok(file) => Ok(file),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !source_root.is_dir() {
                Err(TransferError::SourceRootMissing(source_root.to_path_buf()))
            } else {
                Err(TransferError::SourceMissing { hash: hash.to_owned() })
            }
        }
        Err(source) => Err(TransferError::Io {
            hash: Some(hash.to_owned()),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash_of(bytes: &[u8]) -> String {
        blake3::hash(bytes).to_hex().to_string()
    }

    fn write_board_blob(root: &Path, board: &str, hash: &str, bytes: &[u8]) -> PathBuf {
        let path = root.join("boards").join(board).join("blobs").join(hash);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn write_legacy_blob(root: &Path, hash: &str, bytes: &[u8]) -> PathBuf {
        let path = root.join("blobs").join(hash);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn make_board(root: &Path, board: &str) -> PathBuf {
        let dir = root.join("boards").join(board);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tmp_files_in(dir: &Path) -> Vec<String> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.starts_with('.') && name.ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn streams_originals_and_posters_across_board_and_legacy_storage() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        make_board(&root, "src-board");
        make_board(&root, "dst-board");

        let video_bytes: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
        let poster_bytes: Vec<u8> = (0..512).map(|i| ((i * 7) % 253) as u8).collect();
        let video_hash = hash_of(&video_bytes).to_ascii_uppercase();
        let mut poster_hash = hash_of(&poster_bytes);
        poster_hash[..32].make_ascii_uppercase();

        // Original lives under the source board, poster lives in legacy global `blobs/`.
        let original = write_board_blob(&root, "src-board", &video_hash, &video_bytes);
        let lowercase = video_hash.to_ascii_lowercase();
        let lowercase_path = original.with_file_name(&lowercase);
        let case_sensitive = !lowercase_path.exists();
        if case_sensitive {
            fs::write(lowercase_path, &video_bytes).unwrap();
        }
        write_legacy_blob(&root, &poster_hash, &poster_bytes);

        let refs = vec![
            MediaRef { hash: video_hash.clone(), poster: Some(poster_hash.clone()) },
            // Duplicate ref must be deduplicated cleanly.
            MediaRef { hash: video_hash.clone(), poster: Some(poster_hash.clone()) },
            MediaRef { hash: lowercase.clone(), poster: None },
        ];
        let spec = TransferSpec::from_media_refs(
            root.clone(),
            Some("src-board".into()),
            "dst-board".into(),
            &refs,
        )
        .unwrap()
        .with_chunk_size(128);

        let report = transfer_blobs(&spec).unwrap();
        let mut published = vec![video_hash.clone(), poster_hash.clone()];
        if case_sensitive {
            published.push(lowercase.clone());
            assert!(report.reused.is_empty());
        } else {
            assert_eq!(report.reused, [lowercase.clone()]);
        }
        assert_eq!(report.published, published);
        assert_eq!(report.bytes_streamed, (2 * video_bytes.len() + poster_bytes.len()) as u64);

        let dst_blobs = root.join("boards/dst-board/blobs");
        let names: HashSet<_> = fs::read_dir(&dst_blobs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, published.into_iter().collect::<HashSet<_>>());
        assert_eq!(fs::read(dst_blobs.join(&video_hash)).unwrap(), video_bytes);
        assert_eq!(fs::read(dst_blobs.join(lowercase)).unwrap(), video_bytes);
        assert_eq!(fs::read(dst_blobs.join(&poster_hash)).unwrap(), poster_bytes);
        assert!(tmp_files_in(&dst_blobs).is_empty(), "no staging temp files left after publish");
    }

    #[test]
    fn reuses_valid_target_blob_and_repairs_corrupt_target_blob() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        make_board(&root, "src");
        make_board(&root, "dst");

        let reused_bytes = b"already-valid-on-target-board".repeat(20);
        let repaired_bytes = b"fresh-bytes-from-source-board".repeat(20);
        let reused_hash = hash_of(&reused_bytes);
        let repaired_hash = hash_of(&repaired_bytes);

        // Target already has a valid copy of `reused_hash` (not even needed in source) and a
        // truncated/corrupt copy of `repaired_hash`.
        write_board_blob(&root, "dst", &reused_hash, &reused_bytes);
        write_board_blob(&root, "dst", &repaired_hash, b"truncated-partial-copy");
        write_board_blob(&root, "src", &repaired_hash, &repaired_bytes);

        let spec = TransferSpec::same_library(
            root.clone(),
            Some("src".into()),
            "dst".into(),
            vec![reused_hash.clone(), repaired_hash.clone()],
        )
        .with_chunk_size(64);

        let report = transfer_blobs(&spec).unwrap();
        assert_eq!(report.reused, vec![reused_hash.clone()]);
        assert_eq!(report.published, vec![repaired_hash.clone()]);
        assert_eq!(report.bytes_streamed, repaired_bytes.len() as u64);
        assert_eq!(
            fs::read(root.join("boards/dst/blobs").join(&repaired_hash)).unwrap(),
            repaired_bytes
        );
        assert!(tmp_files_in(&root.join("boards/dst/blobs")).is_empty());
    }

    #[test]
    fn mid_stream_failure_cleans_all_staging_temps_and_publishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        make_board(&root, "src");
        make_board(&root, "dst");

        let first = vec![0xAAu8; 300];
        let second = vec![0xBBu8; 300];
        let h1 = hash_of(&first);
        let h2 = hash_of(&second);
        write_board_blob(&root, "src", &h1, &first);
        write_board_blob(&root, "src", &h2, &second);

        let spec = TransferSpec::same_library(
            root.clone(),
            Some("src".into()),
            "dst".into(),
            vec![h1.clone(), h2.clone()],
        )
        .with_chunk_size(64);

        let err = stage_blobs_internal(&spec, None, |hash, chunk, _| {
            if hash == h2 && chunk == 2 {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "simulated mid-stream I/O error"))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(matches!(err, TransferError::Io { hash: Some(ref h), .. } if h == &h2));

        let dst_blobs = root.join("boards/dst/blobs");
        assert!(tmp_files_in(&dst_blobs).is_empty(), "both staged temp files must be cleaned up");
        assert!(!dst_blobs.join(&h1).exists(), "first blob must not be published on batch failure");
        assert!(!dst_blobs.join(&h2).exists(), "failed second blob must not exist in target");
    }

    #[test]
    fn rejects_invalid_ids_hashes_size_limits_and_blake3_mismatch_without_stray_temps() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        make_board(&root, "src");
        make_board(&root, "dst");

        let valid_bytes = vec![0x42u8; 256];
        let valid_hash = hash_of(&valid_bytes);
        write_board_blob(&root, "src", &valid_hash, &valid_bytes);

        // Traversal / invalid target & source IDs.
        let bad_target = TransferSpec::same_library(
            root.clone(),
            Some("src".into()),
            "../escape".into(),
            vec![valid_hash.clone()],
        );
        assert!(matches!(stage_blobs(&bad_target), Err(TransferError::InvalidBoardId(_))));

        let bad_source = TransferSpec::same_library(
            root.clone(),
            Some("src/../../etc".into()),
            "dst".into(),
            vec![valid_hash.clone()],
        );
        assert!(matches!(stage_blobs(&bad_source), Err(TransferError::InvalidBoardId(_))));

        // Invalid hash.
        let bad_hash = TransferSpec::same_library(
            root.clone(),
            Some("src".into()),
            "dst".into(),
            vec!["not-a-blake3-hash".into()],
        );
        assert!(matches!(stage_blobs(&bad_hash), Err(TransferError::InvalidBlobHash(_))));

        // Size limit exceeded.
        let oversized = TransferSpec::same_library(
            root.clone(),
            Some("src".into()),
            "dst".into(),
            vec![valid_hash.clone()],
        )
        .with_max_blob_bytes(100);
        assert!(matches!(
            stage_blobs(&oversized),
            Err(TransferError::TooLarge { size: 256, limit: 100, .. })
        ));

        // Corrupt source whose content does not match its filename BLAKE3 hash.
        let claimed_hash = hash_of(b"expected original content");
        write_board_blob(&root, "src", &claimed_hash, b"tampered content");
        let corrupt = TransferSpec::same_library(
            root.clone(),
            Some("src".into()),
            "dst".into(),
            vec![claimed_hash.clone()],
        )
        .with_chunk_size(64);
        assert!(matches!(stage_blobs(&corrupt), Err(TransferError::HashMismatch { .. })));

        let dst_blobs = root.join("boards/dst/blobs");
        assert!(tmp_files_in(&dst_blobs).is_empty());
        assert!(!dst_blobs.join(&claimed_hash).exists());
    }

    #[test]
    fn cancelling_or_deleting_target_board_before_publish_leaves_no_temps_or_zombie_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        make_board(&root, "src");
        let dst_dir = make_board(&root, "dst");

        let payload = vec![0x7Fu8; 320];
        let hash = hash_of(&payload);
        write_board_blob(&root, "src", &hash, &payload);

        // 1. Mid-stream cancellation cleans up staging file.
        let cancel = AtomicBool::new(false);
        let spec = TransferSpec::same_library(
            root.clone(),
            Some("src".into()),
            "dst".into(),
            vec![hash.clone()],
        )
        .with_chunk_size(64);
        let err = stage_blobs_internal(&spec, Some(&cancel), |_, chunk, _| {
            if chunk == 2 {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(err, TransferError::Cancelled));
        assert!(tmp_files_in(&dst_dir.join("blobs")).is_empty());

        // 2. Staged batch whose target board is deleted before publish refuses to recreate it.
        let staged = stage_blobs(&spec).unwrap();
        assert_eq!(staged.staged_count(), 1);
        #[cfg(unix)]
        {
            fs::remove_dir_all(&dst_dir).unwrap();
            let err = staged.publish().unwrap_err();
            assert!(matches!(err, TransferError::TargetBoardMissing(_)));
            assert!(!dst_dir.exists(), "deleted target board folder must never be recreated");
        }
        #[cfg(windows)]
        {
            assert!(fs::rename(&dst_dir, dst_dir.with_file_name("moved")).is_err());
            assert_eq!(staged.publish().unwrap().published, [hash]);
        }
    }

    #[test]
    fn a_second_rename_failure_rolls_back_the_original_and_preserves_existing_blobs() {
        for previous in [None, Some(b"prior corrupt original".as_slice())] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let original = b"original";
            let poster = b"poster";
            let kept = b"kept";
            let (original_hash, poster_hash, kept_hash) =
                (hash_of(original), hash_of(poster), hash_of(kept));
            write_board_blob(root, "src", &original_hash, original);
            write_board_blob(root, "src", &poster_hash, poster);
            let kept_path = write_board_blob(root, "dst", &kept_hash, kept);
            let blobs = kept_path.parent().unwrap();
            let original_path = blobs.join(&original_hash);
            if let Some(previous) = previous {
                fs::write(&original_path, previous).unwrap();
            }
            let spec = TransferSpec::same_library(
                root.to_owned(),
                Some("src".into()),
                "dst".into(),
                vec![kept_hash, original_hash.clone(), poster_hash.clone()],
            );
            let staged = stage_blobs(&spec).unwrap();

            let mut attempts = 0;
            let err = staged
                .publish_with(|dir, from, to| {
                    attempts += 1;
                    if to == poster_hash {
                        assert_eq!(fs::read(&original_path)?, original);
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    dir.rename(from, to)
                })
                .unwrap_err();
            assert!(matches!(err, TransferError::Io { hash: Some(hash), .. } if hash == poster_hash));
            assert_eq!(attempts, 2);
            match previous {
                None => assert!(!original_path.exists()),
                Some(previous) => assert_eq!(fs::read(&original_path).unwrap(), previous),
            }
            assert!(!blobs.join(poster_hash).exists());
            assert_eq!(fs::read(&kept_path).unwrap(), kept);
            assert!(tmp_files_in(blobs).is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_pinned_board_before_creating_blobs_cannot_recreate_it() {
        let dir = tempfile::tempdir().unwrap();
        let board_path = make_board(dir.path(), "dst");
        let board = PinnedDir::open(board_path.clone()).unwrap();
        fs::remove_dir_all(&board_path).unwrap();

        assert_eq!(
            open_or_create_blobs(&board).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(!board_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_blob_directory_redirect_is_rejected_even_when_installed_during_staging() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let board = make_board(root, "dst");
        let blobs = board.join("blobs");
        let moved = board.join("moved");
        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        let payload = b"original that should never be written outside the target";
        let hash = hash_of(payload);
        write_board_blob(root, "src", &hash, payload);
        let spec = TransferSpec::same_library(
            root.to_owned(),
            Some("src".into()),
            "dst".into(),
            vec![hash],
        );
        let err = stage_blobs_internal(&spec, None, |_, chunk, _| {
            assert_eq!(chunk, 1);
            fs::rename(&blobs, &moved)?;
            symlink(&outside, &blobs)
        })
        .unwrap_err();
        assert!(matches!(err, TransferError::TargetBoardMissing(_)));
        assert!(stage_blobs(&spec).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&moved).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn source_unlinked_mid_stream_completes_from_pinned_file_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        make_board(&root, "src");
        make_board(&root, "dst");

        let payload: Vec<u8> = (0..512).map(|i| ((i * 13) % 251) as u8).collect();
        let hash = hash_of(&payload);
        let src_path = write_board_blob(&root, "src", &hash, &payload);

        let spec = TransferSpec::same_library(
            root.clone(),
            Some("src".into()),
            "dst".into(),
            vec![hash.clone()],
        )
        .with_chunk_size(64);

        let staged = stage_blobs_internal(&spec, None, |_, chunk, _| {
            if chunk == 1 {
                fs::remove_file(&src_path)?;
            }
            Ok(())
        })
        .unwrap();
        assert!(!src_path.exists(), "source path was unlinked during streaming");
        let report = staged.publish().unwrap();
        assert_eq!(report.published, vec![hash.clone()]);
        assert_eq!(fs::read(root.join("boards/dst/blobs").join(&hash)).unwrap(), payload);
    }
}
