//! Board folders and verified, content-addressed blobs. All published files use atomic replacement.
use std::{collections::BTreeMap, fs::{self, File}, io::{self, Read, Write}, path::{Component, Path, PathBuf}, sync::{Mutex, atomic::{AtomicUsize, Ordering}}, thread, time::{Duration, SystemTime}};
use anyhow::{Context, Result, ensure};
use ref_model::{BlobHash, Board, templates::{self, Template}};
use serde::{Deserialize, Serialize};

pub mod backup;
pub mod bundle;
#[cfg(windows)]
mod windows;
pub struct Library { pub root: PathBuf }
#[derive(Debug)]
pub struct BoardInfo { pub id: String, pub title: String, pub path: PathBuf, pub bytes: u64, pub modified: SystemTime }
#[derive(Clone, Debug)]
pub struct BoardDir { pub path: PathBuf }
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanupReport { pub removed: usize, pub bytes_freed: u64 }
#[derive(Serialize, Deserialize)]
struct Metadata {
    id: String, title: String, created: String,
    #[serde(default)]
    blob_ext: BTreeMap<String, String>,
}
pub(crate) fn valid_id(id: &str) -> bool {
    let mut parts = Path::new(id).components();
    !id.is_empty() && !id.contains(['/', '\\', ':']) && matches!(parts.next(),Some(Component::Normal(_))) && parts.next().is_none()
}
pub(crate) fn valid_hash(hash: &str) -> bool {
    hash.len()==64 && hash.bytes().all(|b|b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_with_rename(path, bytes, |a, b| fs::rename(a, b))
}
/// Atomic write with an injectable rename step (used to test network-share rename fallbacks).
pub fn atomic_write_with_rename<F>(path: &Path, bytes: &[u8], rename_fn: F) -> Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let parent = path.parent().context("file has no parent")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file_mut().flush()?;
    publish_with(tmp, path, rename_fn)?;
    #[cfg(unix)]
    sync_dir_tolerant(parent)?;
    Ok(())
}
/// Publish over an existing file. Unix `rename` replaces; Windows needs `MoveFileEx`
/// (`MOVEFILE_REPLACE_EXISTING`), which `std::fs::rename` does, including the `\\\\?\\` prefix.
fn publish(tmp: tempfile::NamedTempFile, dest: &Path) -> Result<()> {
    publish_with(tmp, dest, |a, b| fs::rename(a, b))
}
fn publish_with<F>(tmp: tempfile::NamedTempFile, dest: &Path, rename_fn: F) -> Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    sync_file_tolerant(tmp.as_file())?;
    let (file, tmp_path) = tmp.keep().map_err(|e| anyhow::Error::from(e.error))?;
    drop(file);
    if let Err(err) = replace_published_with(&tmp_path, dest, rename_fn) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}
fn replace_published(from: &Path, to: &Path) -> Result<()> {
    replace_published_with(from, to, |a, b| fs::rename(a, b))
}
fn replace_published_with<F>(from: &Path, to: &Path, mut rename_fn: F) -> Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    let mut wait = Duration::from_millis(15);
    let mut last = None;
    for attempt in 0..5 {
        match rename_fn(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if busy(&e) => {
                #[cfg(windows)]
                if windows::posix_replace(from, to).is_ok() { return Ok(()); }
                last = Some(e);
                if attempt == 4 { break; }
                thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(200));
            }
            Err(e) => return Err(e.into()),
        }
    }
    if let Some(rename_err) = last {
        match copy_over_no_truncate(from, to) {
            Ok(()) => {
                let _ = fs::remove_file(from);
                return Ok(());
            }
            Err(_) => return Err(anyhow::Error::from(rename_err)),
        }
    }
    Err(anyhow::Error::from(io::Error::other("replace failed")))
}
/// Fallback when SMB/network shares reject rename-over: open target without `O_TRUNC`,
/// write the full verified temp payload from offset 0, set exact length only after a full
/// write, and fsync. If opening or writing fails, the existing target is never pre-truncated.
/// Last resort when rename-over keeps failing: overwrite in place, keeping a hidden copy of the old
/// file (`.<name>.bak.tmp`, skipped by listings) until the new bytes are durable, and putting it
/// back if the write fails. If the old file cannot be copied first, nothing is overwritten.
fn copy_over_no_truncate(from: &Path, to: &Path) -> io::Result<()> {
    let data = fs::read(from)?;
    let name = to.file_name().map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let backup = to.with_file_name(format!(".{name}.bak.tmp"));
    let kept = if to.exists() { fs::copy(to, &backup)?; true } else { false };
    let written = (|| {
        let mut dst = fs::OpenOptions::new().write(true).create(true).open(to)?;
        dst.write_all(&data)?;
        dst.flush()?;
        dst.set_len(data.len() as u64)?;
        sync_file_tolerant(&dst)
    })();
    if kept {
        if written.is_err() { let _ = fs::copy(&backup, to); }
        let _ = fs::remove_file(&backup);
    }
    written
}
fn busy(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    // Sharing/lock while SMB, NAS, or Google Drive for Desktop holds the file, or rejects rename-over.
    #[cfg(windows)]
    { matches!(error.raw_os_error(), Some(5 | 32 | 33 | 183)) }
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(1 | 11 | 13 | 16 | 17 | 26 | 35)
        )
    }
    #[cfg(not(any(windows, unix)))]
    { let _ = error; false }
}
fn sync_not_supported(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(target_os = "macos")]
    { matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOTTY | libc::ENOSYS)) }
    #[cfg(all(unix, not(target_os = "macos")))]
    { matches!(error.raw_os_error(), Some(22 | 25 | 38 | 45 | 95 | 102)) }
    #[cfg(windows)]
    { matches!(error.raw_os_error(), Some(1 | 50 | 87 | 120)) }
    #[cfg(not(any(unix, windows)))]
    { let _ = error; false }
}
fn sync_file_tolerant(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if sync_not_supported(&e) => {
            #[cfg(target_os = "macos")]
            {
                use std::os::fd::AsRawFd;
                // F_FULLFSYNC is unsupported on many SMB/NAS/cloud mounts; try plain fsync first.
                if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
                    return Ok(());
                }
                let e2 = io::Error::last_os_error();
                if sync_not_supported(&e2) { Ok(()) } else { Err(e2) }
            }
            #[cfg(not(target_os = "macos"))]
            { Ok(()) }
        }
        Err(e) => Err(e),
    }
}
#[cfg(unix)]
fn sync_dir_tolerant(dir: &Path) -> io::Result<()> {
    match File::open(dir) {
        Ok(file) => sync_file_tolerant(&file),
        Err(e) if sync_not_supported(&e) => Ok(()),
        Err(e) => Err(e),
    }
}
pub(crate) fn remove_file_shared(path: &Path) -> io::Result<()> {
    let mut wait = Duration::from_millis(20);
    let mut last = None;
    for attempt in 0..8 {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if busy(&e) => {
                #[cfg(windows)]
                if windows::posix_delete(path).is_ok() { return Ok(()); }
                last = Some(e);
                if attempt == 7 { break; }
                thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(400));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("remove failed")))
}
fn open_shared(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Let Drive read or replace this file while we hash it. Default Rust flags, kept explicit.
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        const FILE_SHARE_DELETE: u32 = 4;
        fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).open(path)
    }
    #[cfg(not(windows))]
    { File::open(path) }
}
pub(crate) fn file_hash(path: &Path) -> Result<String> {
    let mut file = open_shared(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0; 65536];
    loop { let n = file.read(&mut buf)?; if n==0 { break; } hasher.update(&buf[..n]); }
    Ok(hasher.finalize().to_hex().to_string())
}
/// Stream to a temporary file, verify before publishing, and never expose a partial blob.
pub(crate) fn copy_blob(source: &Path, destination: &Path, expected: &str) -> Result<u64> {
    ensure!(valid_hash(expected),"invalid blob hash");
    let parent = destination.parent().context("blob has no parent")?;
    fs::create_dir_all(parent)?;
    let mut input = open_shared(source).with_context(||format!("missing blob {}",source.display()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let bytes = std::io::copy(&mut input,&mut tmp)?;
    tmp.as_file_mut().flush()?;
    ensure!(file_hash(tmp.path())? == expected,"blob integrity mismatch: {expected}");
    publish(tmp, destination)?;
    #[cfg(unix)]
    sync_dir_tolerant(parent)?;
    Ok(bytes)
}
/// Map `f` over `items` on all cores; results keep the input order.
pub fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(items.len());
    if threads <= 1 { return items.iter().map(f).collect(); }
    let next = AtomicUsize::new(0);
    let parts: Vec<Vec<(usize, R)>> = thread::scope(|s| {
        let workers: Vec<_> = (0..threads).map(|_| s.spawn(|| {
            let mut out = Vec::new();
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { break };
                out.push((i, f(item)));
            }
            out
        })).collect();
        workers.into_iter().map(|w| w.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    });
    let mut slots: Vec<Option<R>> = std::iter::repeat_with(|| None).take(items.len()).collect();
    for (i, r) in parts.into_iter().flatten() { slots[i] = Some(r); }
    slots.into_iter().map(|r| r.expect("every index mapped")).collect()
}
fn sniff_ext(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") { Some("png") }
    else if b.starts_with(b"\xff\xd8\xff") { Some("jpg") }
    else if b.starts_with(b"GIF8") { Some("gif") }
    else if b.starts_with(b"BM") { Some("bmp") }
    else if b.starts_with(b"II\x2a\0") || b.starts_with(b"MM\0\x2a") { Some("tiff") }
    else if b.starts_with(b"RIFF") && b.get(8..12)==Some(b"WEBP") { Some("webp") } else { None }
}
/// fsync that pushes the file's data to the drive. On macOS `sync_all` is
/// `F_FULLFSYNC` (also flushes the drive cache, ~5 ms each); a batch uses plain
/// `fsync` per file and one `F_FULLFSYNC` for all of them before publishing.
#[cfg(target_os = "macos")]
fn sync_to_drive(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: fsync on a file descriptor owned by `file` for the whole call.
    if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        let e = io::Error::last_os_error();
        if sync_not_supported(&e) { Ok(()) } else { Err(e) }
    }
}
#[cfg(not(target_os = "macos"))]
fn sync_to_drive(file: &File) -> io::Result<()> { sync_file_tolerant(file) }
/// Many blobs into one board. Each blob is hashed (or verified against its
/// source) and written to a temporary file in `blobs/`; [`BlobBatch::finish`]
/// makes them all durable, renames them into place and fsyncs the folder and
/// `board.json` once. Nothing is visible before `finish`; dropping the batch
/// deletes the temporary files. `put_*` take `&self` and can run on many
/// threads ([`par_map`]).
pub struct BlobBatch<'a> {
    dir: &'a BoardDir,
    pending: Mutex<BTreeMap<String, tempfile::NamedTempFile>>,
    exts: Mutex<Vec<(String, String)>>,
}
impl BlobBatch<'_> {
    fn stage(&self, hash: &str, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
        if self.pending.lock().expect("pending").contains_key(hash) || self.dir.verify_blob(hash)? { return Ok(()); }
        let mut tmp = tempfile::NamedTempFile::new_in(self.dir.path.join("blobs"))?;
        write(tmp.as_file_mut())?;
        tmp.as_file_mut().flush()?;
        sync_to_drive(tmp.as_file())?;
        self.pending.lock().expect("pending").entry(hash.to_owned()).or_insert(tmp);
        Ok(())
    }
    pub fn put_bytes(&self, b: &[u8]) -> Result<BlobHash> {
        let hash = blake3::hash(b).to_hex().to_string();
        self.stage(&hash, |f| Ok(f.write_all(b)?))?;
        if let Some(ext) = sniff_ext(b) { self.exts.lock().expect("exts").push((hash.clone(), ext.into())); }
        Ok(hash)
    }
    pub fn put_file(&self, p: &Path) -> Result<BlobHash> {
        let hash = file_hash(p)?;
        self.stage(&hash, |f| {
            let mut input = open_shared(p).with_context(|| format!("missing blob {}", p.display()))?;
            io::copy(&mut input, f)?;
            f.flush()?;
            // the source may change between hashing and copying: verify the copy
            let mut copy = f.try_clone()?;
            io::Seek::seek(&mut copy, io::SeekFrom::Start(0))?;
            let mut hasher = blake3::Hasher::new();
            io::copy(&mut copy, &mut hasher)?;
            ensure!(hasher.finalize().to_hex().as_str() == hash, "blob integrity mismatch: {hash}");
            Ok(())
        })?;
        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            self.exts.lock().expect("exts").push((hash.clone(), ext.to_ascii_lowercase()));
        }
        Ok(hash)
    }
    pub fn finish(self) -> Result<()> {
        let pending = self.pending.into_inner().expect("pending");
        if !pending.is_empty() {
            let blobs = self.dir.path.join("blobs");
            // macOS: one F_FULLFSYNC makes every fsynced temp file durable
            #[cfg(target_os = "macos")]
            sync_dir_tolerant(&blobs)?;
            for (hash, tmp) in pending {
                let (file, tmp_path) = tmp.keep().map_err(|e| anyhow::Error::from(e.error))?;
                drop(file);
                if let Err(e) = replace_published(&tmp_path, &self.dir.blob_path(&hash)) {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(e);
                }
            }
            #[cfg(unix)]
            sync_dir_tolerant(&blobs)?;
        }
        let exts = self.exts.into_inner().expect("exts");
        let mut metadata = self.dir.metadata()?;
        let mut changed = false;
        for (hash, ext) in exts { changed |= metadata.blob_ext.insert(hash, ext.clone()).is_none_or(|old| old != ext); }
        if !changed { return Ok(()); }
        atomic_write(&self.dir.path.join("board.json"),&serde_json::to_vec_pretty(&metadata)?)
    }
}
fn usage(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else { return 0; };
    entries.flatten().map(|e| match e.file_type() {
        Ok(t) if t.is_dir() => usage(&e.path()),
        Ok(t) if t.is_file() => e.metadata().map(|m|m.len()).unwrap_or(0),
        _ => 0,
    }).sum()
}
impl Library {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        fs::create_dir_all(root.as_ref())?; Ok(Self { root: root.as_ref().to_path_buf() })
    }
    pub fn list(&self) -> Result<Vec<BoardInfo>> {
        let mut result = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || !entry.path().join("doc.loro").is_file() { continue; }
            let dir = BoardDir { path: entry.path() };
            let board = dir.load().with_context(||format!("loading {}",dir.path.display()))?;
            let metadata = fs::metadata(dir.path.join("doc.loro"))?;
            result.push(BoardInfo { id: board.board_id(), title: board.title(), path: dir.path.clone(), bytes: dir.disk_usage(), modified: metadata.modified()? });
        }
        result.sort_by(|a,b|a.title.cmp(&b.title).then(a.id.cmp(&b.id))); Ok(result)
    }
    pub fn create(&self, title: &str, template: Option<&Template>) -> Result<(BoardDir, Board)> {
        let id = uuid::Uuid::now_v7().to_string();
        let mut board = Board::new(&id,title);
        if let Some(t) = template { templates::apply(&mut board,t); }
        let dir = self.dir(&id); dir.save(&board)?; Ok((dir,board))
    }
    pub fn dir(&self, id: &str) -> BoardDir {
        assert!(valid_id(id),"invalid board id");
        BoardDir { path: self.root.join(id) }
    }
    pub fn delete(&self, id: &str) -> Result<()> {
        ensure!(valid_id(id),"invalid board id");
        let path = self.root.join(id);
        if path.exists() { fs::remove_dir_all(path)?; } Ok(())
    }
}
impl BoardDir {
    fn init(&self) -> Result<()> { fs::create_dir_all(self.path.join("blobs"))?; fs::create_dir_all(self.path.join("mips"))?; Ok(()) }
    /// Start a [`BlobBatch`] (many blobs, one folder fsync and metadata write).
    pub fn batch(&self) -> Result<BlobBatch<'_>> {
        self.init()?;
        Ok(BlobBatch { dir: self, pending: Mutex::new(BTreeMap::new()), exts: Mutex::new(Vec::new()) })
    }
    pub fn put_blob_file(&self, p: &Path) -> Result<BlobHash> {
        let batch = self.batch()?;
        let hash = batch.put_file(p)?;
        batch.finish()?;
        Ok(hash)
    }
    pub fn put_blob_bytes(&self, b: &[u8]) -> Result<BlobHash> {
        let batch = self.batch()?;
        let hash = batch.put_bytes(b)?;
        batch.finish()?;
        Ok(hash)
    }
    fn metadata(&self) -> Result<Metadata> {
        let p = self.path.join("board.json");
        if p.exists() { return Ok(serde_json::from_slice(&fs::read(p)?)?); }
        Ok(Metadata { id: self.path.file_name().unwrap_or_default().to_string_lossy().into_owned(), title: String::new(),
            created: chrono::Utc::now().to_rfc3339(), blob_ext: BTreeMap::new() })
    }
    pub fn blob_path(&self, h: &str) -> PathBuf {
        assert!(valid_hash(h),"invalid blob hash"); self.path.join("blobs").join(h)
    }
    pub fn has_blob(&self, h: &str) -> bool { valid_hash(h) && self.blob_path(h).is_file() }
    pub fn verify_blob(&self, h: &str) -> Result<bool> {
        ensure!(valid_hash(h),"invalid blob hash");
        if !self.has_blob(h) { return Ok(false); }
        Ok(file_hash(&self.blob_path(h))? == h)
    }
    pub fn save(&self, board: &Board) -> Result<()> {
        ensure!(valid_id(&board.board_id()),"invalid board id");
        self.init()?;
        atomic_write(&self.path.join("doc.loro"),&board.export_snapshot())?;
        let mut metadata = self.metadata()?;
        metadata.id = board.board_id(); metadata.title = board.title();
        atomic_write(&self.path.join("board.json"),&serde_json::to_vec_pretty(&metadata)?)
    }
    pub fn load(&self) -> Result<Board> { Board::from_snapshot(&fs::read(self.path.join("doc.loro"))?) }
    pub fn missing_blobs(&self, board: &Board) -> Vec<BlobHash> { board.blob_hashes().into_iter().filter(|h|!self.has_blob(h)).collect() }
    pub fn disk_usage(&self) -> u64 { usage(&self.path) }
    /// Delete local blobs not referenced by `board`, any `versions/*.json` snapshot, or `extra_keep`.
    /// Aborts without deleting anything if any version snapshot cannot be read or parsed.
    pub fn cleanup_unreferenced_blobs(&self, board: &Board, extra_keep: &std::collections::BTreeSet<String>) -> Result<CleanupReport> {
        let mut keep = board.live_blob_hashes();
        keep.extend(extra_keep.iter().cloned());
        let versions_dir = self.path.join("versions");
        if versions_dir.is_dir() {
            for entry in fs::read_dir(&versions_dir)? {
                let entry = entry?;
                if !entry.file_type()?.is_file() { continue; }
                let name = entry.file_name();
                if !name.to_string_lossy().ends_with(".json") { continue; }
                let value: serde_json::Value = serde_json::from_slice(&fs::read(entry.path())?)
                    .with_context(|| format!("parsing version {}", entry.path().display()))?;
                if let Some(items) = value.get("items").and_then(|v| v.as_array()) {
                    for item in items {
                        if let Some(asset) = item.get("asset").and_then(|v| v.as_str()) {
                            keep.insert(asset.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
        let blobs_dir = self.path.join("blobs");
        if !blobs_dir.is_dir() { return Ok(CleanupReport::default()); }
        let mut removed_hashes = Vec::new();
        let mut bytes_freed = 0u64;
        for entry in fs::read_dir(&blobs_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() { continue; }
            let raw_name = entry.file_name().to_string_lossy().into_owned();
            let hash = raw_name.to_ascii_lowercase();
            if !valid_hash(&hash) || keep.contains(&hash) { continue; }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            remove_file_shared(&entry.path())?;
            bytes_freed += size;
            removed_hashes.push(hash);
        }
        if !removed_hashes.is_empty() {
            let mips_dir = self.path.join("mips");
            if mips_dir.is_dir() && let Ok(entries) = fs::read_dir(&mips_dir) {
                for entry in entries.flatten() {
                    if !entry.file_type().is_ok_and(|t| t.is_file()) { continue; }
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if removed_hashes.iter().any(|h| name.starts_with(h.as_str())) {
                        let _ = remove_file_shared(&entry.path());
                    }
                }
            }
            let meta_path = self.path.join("board.json");
            if meta_path.is_file() {
                let mut metadata = self.metadata()?;
                let mut changed = false;
                for h in &removed_hashes { changed |= metadata.blob_ext.remove(h).is_some(); }
                if changed { atomic_write(&meta_path, &serde_json::to_vec_pretty(&metadata)?)?; }
            }
        }
        Ok(CleanupReport { removed: removed_hashes.len(), bytes_freed })
    }
}
