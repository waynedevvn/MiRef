//! Desktop file storage under the user's MiRef configuration directory and optional custom library folder.
pub mod transfer;

use ref_core::Store;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

/// `-s <path>` / portable `MiRef.ini` settings file that replaces `<config_root>/settings.json` (`#173`).
static SETTINGS_FILE: OnceLock<PathBuf> = OnceLock::new();

#[allow(dead_code)] // Called from main.rs glue (v2-desktop-cli-ini-log Summary).
/// Use `path` (`.json` or portable `.ini`) for settings for the rest of the process. First call wins.
pub(crate) fn set_settings_file(path: PathBuf) -> bool {
    SETTINGS_FILE.set(path).is_ok()
}

/// The settings file in use: the `-s` / portable override, else `<config_root>/settings.json`.
pub(crate) fn settings_file(config_root: &Path) -> PathBuf {
    SETTINGS_FILE.get().cloned().unwrap_or_else(|| config_root.join("settings.json"))
}

/// `settings.json` bytes from `path`, converting a portable `.ini`.
pub(crate) fn read_settings_at(path: &Path) -> Option<Vec<u8>> {
    if crate::portable_ini::is_ini(path) { crate::portable_ini::json_bytes(path) } else { fs::read(path).ok() }
}

/// Current settings as `settings.json` bytes (honours the `-s` / portable override).
pub(crate) fn read_settings(config_root: &Path) -> Option<Vec<u8>> {
    read_settings_at(&settings_file(config_root))
}

#[allow(dead_code)] // Called from main.rs glue (v2-desktop-cli-ini-log Summary).
/// One text setting from the current settings file.
pub(crate) fn setting_text(config_root: &Path, key: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(&read_settings(config_root)?).ok()?;
    val.get(key)?.as_str().map(str::to_owned)
}

/// One boolean setting from the current settings file.
pub(crate) fn setting_bool(config_root: &Path, key: &str) -> Option<bool> {
    let val: serde_json::Value = serde_json::from_slice(&read_settings(config_root)?).ok()?;
    val.get(key)?.as_bool()
}

#[allow(dead_code)] // Called from main.rs glue (v2-desktop-cli-ini-log Summary).
/// The `tempFolder` setting (`#156`) when it names a usable absolute folder, else the OS temp folder.
pub(crate) fn temp_dir(config_root: &Path) -> PathBuf {
    temp_dir_for(setting_text(config_root, "tempFolder").as_deref())
}

#[allow(dead_code)] // Called from main.rs glue (v2-desktop-cli-ini-log Summary).
pub(crate) fn temp_dir_for(setting: Option<&str>) -> PathBuf {
    setting
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute() && fs::create_dir_all(dir).is_ok() && dir.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

// Serialize blob publication with FileStore writes and removals so a failed transfer can
// roll back its batch before a competing publisher or cleanup changes the destination.
static BLOB_PUBLICATION_LOCK: Mutex<()> = Mutex::new(());

/// A file store rooted at `config_root` (device-local `settings.json`) and a switchable
/// `library_root` (boards, blobs, recents) with network-filesystem-safe atomic writes.
pub struct FileStore {
    config_root: PathBuf,
    library_root: Arc<RwLock<PathBuf>>,
    /// Settings file replacing `<config_root>/settings.json` (`-s`, portable `.ini`).
    settings_file: Option<PathBuf>,
}

impl FileStore {
    /// Locate the platform's configuration directory for MiRef (honouring `MIREF_SCREEN` in tests).
    pub fn config_root() -> PathBuf {
        std::env::var_os("MIREF_SCREEN").map_or_else(Self::default_root, |_| {
            std::env::var_os("MIREF_SCREEN_STORE").map_or_else(
                || std::env::temp_dir().join(format!("miref-screen-{}", std::process::id())),
                PathBuf::from,
            )
        })
    }

    /// Read a configured custom `libraryFolder` from `<config_root>/settings.json`, if non-empty.
    pub fn read_configured_library_folder(config_root: &Path) -> Option<PathBuf> {
        let bytes = read_settings(config_root)?;
        let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let raw = val.get("libraryFolder")?.as_str()?.trim();
        (!raw.is_empty()).then(|| PathBuf::from(raw))
    }

    /// Construct a file store with separate local config root and switchable library root.
    pub fn with_roots(config_root: PathBuf, library_root: Arc<RwLock<PathBuf>>) -> Self {
        Self { config_root, library_root, settings_file: SETTINGS_FILE.get().cloned() }
    }

    /// Construct a file store rooted at an explicit directory.
    pub fn with_root(root: PathBuf) -> Self {
        Self { config_root: root.clone(), library_root: Arc::new(RwLock::new(root)), settings_file: SETTINGS_FILE.get().cloned() }
    }

    /// Read and write settings at `path` (`.json` or portable `.ini`) instead of `<config_root>/settings.json`.
    #[cfg(test)]
    pub fn with_settings_file(mut self, path: PathBuf) -> Self {
        self.settings_file = Some(path);
        self
    }

    /// Device-local configuration directory (`settings.json`, `workspace.json`).
    #[allow(dead_code)]
    pub fn config_dir(&self) -> &Path {
        &self.config_root
    }

    /// Snapshot of the currently active library root directory.
    #[allow(dead_code)]
    pub fn current_library_root(&self) -> PathBuf {
        self.library_root.read().unwrap().clone()
    }

    /// Return the default MiRef data directory (`~/Library/Application Support/MiRef` on macOS,
    /// `%APPDATA%\MiRef` on Windows, `$XDG_DATA_HOME/MiRef` on Linux).
    /// `MIREF_HOME` overrides it (tests, benchmarks, side-by-side installs), as in the legacy desktop app.
    pub fn default_root() -> PathBuf {
        if let Some(home) = std::env::var_os("MIREF_HOME").filter(|h| !h.is_empty()) {
            return PathBuf::from(home);
        }
        #[cfg(target_os = "windows")]
        let base = dirs::config_dir()
            .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from));
        #[cfg(target_os = "linux")]
        let base = dirs::data_dir();
        #[cfg(target_os = "macos")]
        let base = dirs::config_dir();
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        let base = dirs::data_dir().or_else(dirs::config_dir);
        base.unwrap_or_else(|| PathBuf::from(".")).join("MiRef")
    }

    /// Verify that `root` can be listed, written, read back, and cleaned up.
    /// When `create_root` is false (custom library folder), never silently creates `root` if missing.
    pub fn probe_library_root(root: &Path, create_root: bool) -> io::Result<()> {
        let boards = root.join("boards");
        if create_root {
            fs::create_dir_all(&boards)?;
        } else {
            let meta = fs::metadata(root).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Library folder is unavailable: {}", root.display()),
                )
            })?;
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Library path is not a folder: {}", root.display()),
                ));
            }
        }
        let _ = fs::read_dir(root)?;
        if boards.exists() {
            let _ = fs::read_dir(&boards)?;
        }
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let probe = root.join(format!(".miref-probe.{}.{seq}.tmp", std::process::id()));
        const MARKER: &[u8] = b"miref-store-ok";
        fs::write(&probe, MARKER)?;
        let read_back = fs::read(&probe);
        let _ = fs::remove_file(&probe);
        let bytes = read_back?;
        if bytes != MARKER {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "local storage verification failed",
            ));
        }
        Ok(())
    }

    fn resolve(&self, name: &str, allow_empty: bool) -> io::Result<(PathBuf, bool)> {
        if name.contains('\\') || name.contains('\0') || name.contains("..") {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid store path"));
        }
        let is_config = name == "settings.json";
        let base = if is_config {
            self.config_root.clone()
        } else {
            self.library_root.read().unwrap().clone()
        };
        if name.is_empty() {
            return if allow_empty {
                Ok((base, false))
            } else {
                Err(io::Error::new(io::ErrorKind::InvalidInput, "empty store path"))
            };
        }
        let rel = Path::new(name);
        if name.starts_with('/') || rel.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "absolute store path"));
        }
        let mut out = base;
        let mut has_part = false;
        for part in rel.components() {
            match part {
                Component::Normal(seg) => {
                    out.push(seg);
                    has_part = true;
                }
                _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid store path")),
            }
        }
        if !has_part && !allow_empty {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty store path"));
        }
        Ok((out, is_config))
    }

    fn write_resolved(&self, path: &Path, is_config: bool, bytes: &[u8]) -> io::Result<()> {
        self.write_resolved_with_strict(path, is_config, bytes, atomic_write_strict)
    }

    fn write_resolved_with_strict(
        &self, path: &Path, is_config: bool, bytes: &[u8],
        strict: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if !is_config {
            self.check_library_root()?;
        }
        if path.file_name().is_some_and(|name| name == "links.json")
            && path.parent().and_then(Path::parent).and_then(Path::file_name)
                .is_some_and(|name| name == "boards")
        {
            return strict(path, bytes);
        }
        atomic_write_robust(path, bytes)
    }

    fn check_library_root(&self) -> io::Result<()> {
        let lib = self.library_root.read().unwrap();
        if *lib != self.config_root && !lib.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("Library folder is unavailable: {}", lib.display())));
        }
        Ok(())
    }
}

/// Whether a directory entry redirects access through a symlink or Windows reparse point.
pub(crate) fn is_redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

pub(crate) fn next_temp_seq() -> u64 {
    TMP_SEQ.fetch_add(1, Ordering::Relaxed)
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

pub(crate) fn busy(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    { matches!(error.raw_os_error(), Some(5 | 32 | 33 | 183)) }
    #[cfg(unix)]
    { matches!(error.raw_os_error(), Some(1 | 11 | 13 | 16 | 17 | 26 | 35)) }
    #[cfg(not(any(windows, unix)))]
    { let _ = error; false }
}

pub(crate) fn sync_file_tolerant(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if sync_not_supported(&e) => {
            #[cfg(target_os = "macos")]
            {
                use std::os::fd::AsRawFd;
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
pub(crate) fn sync_dir_tolerant(dir: &Path) -> io::Result<()> {
    match File::open(dir) {
        Ok(file) => sync_file_tolerant(&file),
        Err(e) if sync_not_supported(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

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
        if written.is_err() && fs::copy(&backup, to).is_err() {
            // Neither the new bytes nor the old ones could be put back (a full disk fails both): a
            // half-written file must not survive, or the next read would take it for a complete blob.
            let _ = fs::remove_file(to);
        }
        let _ = fs::remove_file(&backup);
    } else if written.is_err() {
        // There was no old file to fall back on: a half-written new one must not survive, or a retry
        // would read it back as a complete blob.
        let _ = fs::remove_file(to);
    }
    written
}

/// Retry transient sharing violations without ever writing into the destination.
fn retry_rename(
    mut rename: impl FnMut() -> io::Result<()>,
    mut wait: impl FnMut(Duration),
) -> io::Result<()> {
    let mut delay = Duration::from_millis(15);
    for _ in 0..4 {
        match rename() {
            Err(err) if busy(&err) => wait(delay),
            result => return result,
        }
        delay *= 2;
    }
    rename()
}

pub(crate) fn rename_with_retry(rename: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    retry_rename(rename, std::thread::sleep)
}

/// Write and sync a temporary sibling, then atomically replace the destination.
pub(crate) fn atomic_write_strict(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_strict_with(path, bytes, |temp, dest| {
        rename_with_retry(|| fs::rename(temp, dest))
    })
}

fn atomic_write_strict_with(
    path: &Path,
    bytes: &[u8],
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let (temp, parent) = write_temp_sibling(path, bytes)?;
    if let Err(err) = rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    #[cfg(unix)]
    sync_dir_tolerant(parent)?;
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

/// The `boards/<id>` folder a blob path lives in, when `path` is `<library>/boards/<id>/blobs/<hash>`.
fn blob_board_dir(path: &Path) -> Option<&Path> {
    let blobs = path.parent()?;
    if blobs.file_name()? != "blobs" {
        return None;
    }
    let board = blobs.parent()?;
    (board.parent()?.file_name()? == "boards").then_some(board)
}

fn write_temp_sibling<'a>(path: &'a Path, bytes: &[u8]) -> io::Result<(PathBuf, &'a Path)> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "file has no parent"))?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid file name"))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        sync_file_tolerant(&file)?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    Ok((temp, parent))
}

fn atomic_write_robust(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (temp, parent) = write_temp_sibling(path, bytes)?;
    if let Err(rename_err) = rename_with_retry(|| fs::rename(&temp, path)) {
        let fallback = busy(&rename_err) && copy_over_no_truncate(&temp, path).is_ok();
        let _ = fs::remove_file(&temp);
        if !fallback {
            return Err(rename_err);
        }
    }
    #[cfg(unix)]
    sync_dir_tolerant(parent)?;
    Ok(())
}

/// Whether `path` holds a complete copy of `bytes`: same length and same content hash. The length is
/// checked first, so a file truncated by an interrupted copy is rejected without reading it, and the
/// rest is streamed in chunks so re-dropping a large video never doubles it in memory.
fn blob_matches(path: &Path, bytes: &[u8]) -> bool {
    let Ok(meta) = fs::metadata(path) else { return false };
    if !meta.is_file() || meta.len() != bytes.len() as u64 { return false; }
    let Ok(file) = File::open(path) else { return false };
    let mut reader = io::BufReader::new(file);
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => { hasher.update(&buf[..n]); }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    hasher.finalize().as_bytes() == blake3::hash(bytes).as_bytes()
}

impl Store for FileStore {
    /// `<config_root>/locks/<library key>/<board>.lock`: the config root is device-local, so a
    /// cloud-synced custom library never sees (uploads, renames or blocks on) the OS lock file.
    /// Every process of this device resolves the same file for the same library folder.
    fn local_lock_path(&self, board_id: &str) -> io::Result<Option<PathBuf>> {
        let mut parts = Path::new(board_id).components();
        if board_id.contains('\\') || !matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid board id"));
        }
        self.check_library_root()?;
        let root = self.current_library_root();
        let root = fs::canonicalize(&root).unwrap_or(root);
        let key = blake3::hash(root.to_string_lossy().as_bytes()).to_hex();
        Ok(Some(self.config_root.join("locks").join(&key[..16]).join(format!("{board_id}.lock"))))
    }

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        if name == "settings.json" && let Some(file) = &self.settings_file {
            return read_settings_at(file);
        }
        let (path, _) = self.resolve(name, false).ok()?;
        fs::read(path).ok()
    }

    fn exists(&self, name: &str) -> bool {
        if name == "settings.json" && let Some(file) = &self.settings_file {
            return file.is_file();
        }
        self.resolve(name, false).ok().is_some_and(|(p, _)| p.is_file())
    }

    fn size(&self, name: &str) -> Option<u64> {
        let (path, _) = self.resolve(name, false).ok()?;
        let meta = fs::metadata(path).ok()?;
        meta.is_file().then_some(meta.len())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let _publication = (name.starts_with("blobs/") || name.contains("/blobs/"))
            .then(|| BLOB_PUBLICATION_LOCK.lock().unwrap());
        if name == "settings.json" && let Some(file) = &self.settings_file {
            return if crate::portable_ini::is_ini(file) {
                crate::portable_ini::save_json(file, bytes)
            } else {
                atomic_write_robust(file, bytes)
            };
        }
        let (path, is_config) = self.resolve(name, false)?;
        self.write_resolved(&path, is_config, bytes)
    }

    fn publish_blob(&self, name: &str, bytes: &[u8]) -> io::Result<bool> {
        let _publication = BLOB_PUBLICATION_LOCK.lock().unwrap();
        let (path, is_config) = self.resolve(name, false)?;
        // A complete copy (same length and content) is reused; anything else, including a partial file
        // left by an interrupted copy, is replaced under a fresh name and renamed into place.
        if !is_config && blob_matches(&path, bytes) {
            return Ok(false);
        }
        // A worker still storing when its board was deleted (or the library folder moved away) must not
        // recreate `boards/<id>/`: that would leave an orphan folder for a board that is gone. The board
        // folder exists before any of its blobs do, so its absence means the write is already too late.
        if !is_config
            && let Some(board) = blob_board_dir(&path)
            && !board.is_dir()
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("The board folder no longer exists: {}", board.display()),
            ));
        }
        self.write_resolved(&path, is_config, bytes)?;
        Ok(true)
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let Ok((path, _)) = self.resolve(dir, true) else {
            return Vec::new();
        };
        let Ok(entries) = fs::read_dir(path) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| !(name.starts_with('.') && name.ends_with(".tmp")))
            .collect()
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let _publication = BLOB_PUBLICATION_LOCK.lock().unwrap();
        let (from, _) = self.resolve(from, false)?;
        let (to, _) = self.resolve(to, false)?;
        if to.exists() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is taken", to.display())));
        }
        if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
        fs::rename(from, to)
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        let _publication = BLOB_PUBLICATION_LOCK.lock().unwrap();
        let (path, _) = self.resolve(name, false)?;
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let res = if meta.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match res {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_local_cores_cannot_open_the_same_board_for_writing() {
        use ref_core::{Core, Device, library, sync};

        struct LocalDevice(u32);
        impl Device for LocalDevice {
            fn now_ms(&self) -> u64 { 1_000_000 }
            fn node_id(&self) -> String { "this-device".into() }
            fn sign(&self, _: &[u8]) -> String { String::new() }
            fn machine_name(&self) -> String { "Studio-Mac".into() }
            fn process_id(&self) -> u32 { self.0 }
        }

        let dir = tempfile::tempdir().unwrap();
        let make_core = |seed, pid| {
            let mut core = Core::new(Box::new(FileStore::with_root(dir.path().into())), seed);
            core.set_device(Box::new(LocalDevice(pid)));
            core
        };
        let mut first = make_core(1, 101);
        library::create(&mut first, "Shared board", "");
        let id = first.board_id().unwrap().to_owned();
        let mut second = make_core(2, 101);
        library::open(&mut second, &id);
        assert_eq!(second.board_id(), Some(id.as_str()));
        assert!(!sync::read_only(&first));
        assert!(sync::read_only(&second));
        library::open_anyway(&mut second);
        assert!(sync::read_only(&second));

        // Dropping the owner simulates a crash: the JSON is still fresh and its pid state is
        // unknown, but the next local process can take the now-unlocked sidecar immediately.
        drop(first);
        let mut relaunch = make_core(3, 202);
        library::open(&mut relaunch, &id);
        assert!(!sync::read_only(&relaunch));
        assert_eq!(relaunch.board_id(), Some(id.as_str()));
        // The OS lock never lands in the synced board folder.
        let board_files: Vec<_> = fs::read_dir(dir.path().join("boards").join(&id)).unwrap()
            .flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(board_files.iter().all(|name| !name.contains("lock.local")), "{board_files:?}");
    }

    #[test]
    fn deleting_the_open_board_lets_go_of_its_os_lock_first() {
        use ref_core::{Core, library};
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::with_root(dir.path().into());
        let mut core = Core::new(Box::new(FileStore::with_root(dir.path().into())), 1);
        library::create(&mut core, "Doomed", "");
        let id = core.board_id().unwrap().to_owned();
        let lock = store.local_lock_path(&id).unwrap().unwrap();
        let probe = fs::OpenOptions::new().write(true).open(&lock).unwrap();
        assert!(probe.try_lock().is_err(), "the open board holds its OS lock");
        library::delete(&mut core, &id);
        assert_eq!(core.board_id(), None);
        assert!(!dir.path().join("boards").join(&id).exists());
        probe.try_lock().unwrap();
    }

    #[test]
    fn board_locks_live_under_the_device_local_config_root() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let library = dir.path().join("Dropbox/MiRef");
        fs::create_dir_all(&library).unwrap();
        let store = FileStore::with_roots(config.clone(), Arc::new(RwLock::new(library.clone())));
        let path = store.local_lock_path("b1").unwrap().unwrap();
        assert!(path.starts_with(config.join("locks")) && path.ends_with("b1.lock"), "{path:?}");
        // Another store of the same library on this device locks the same file.
        let again = FileStore::with_roots(config.clone(), Arc::new(RwLock::new(library)));
        assert_eq!(again.local_lock_path("b1").unwrap(), Some(path.clone()));
        let other = dir.path().join("Other");
        fs::create_dir_all(&other).unwrap();
        let switched = FileStore::with_roots(config, Arc::new(RwLock::new(other)));
        assert_ne!(switched.local_lock_path("b1").unwrap(), Some(path));
        assert!(store.local_lock_path("../b1").is_err() && store.local_lock_path("a/b").is_err());
    }

    #[test]
    fn links_json_keeps_previous_bytes_during_interruption_and_busy_rename() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::with_roots(dir.path().into(), Arc::new(RwLock::new(dir.path().into())));
        let name = "boards/b1/links.json";
        let before = br#"{"version":1,"links":{}}"#;
        let after = br#"{"version":1,"links":{"new":{}}}"#;
        store.write(name, before).unwrap();
        let (dest, is_config) = store.resolve(name, false).unwrap();

        // Simulate an interruption after the replacement was synced and before rename.
        let (staged, _) = write_temp_sibling(&dest, after).unwrap();
        assert_eq!(store.read(name).as_deref(), Some(before.as_slice()));
        assert_eq!(fs::read(&staged).unwrap(), after);
        fs::remove_file(staged).unwrap();

        let mut attempts = 0;
        let err = store.write_resolved_with_strict(&dest, is_config, after, |path, bytes| {
            atomic_write_strict_with(path, bytes, |_, _| {
                retry_rename(
                    || {
                        attempts += 1;
                        Err(io::ErrorKind::PermissionDenied.into())
                    },
                    |_| {},
                )
            })
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(attempts, 5);
        assert_eq!(store.read(name).as_deref(), Some(before.as_slice()));
        assert_eq!(fs::read_dir(dest.parent().unwrap()).unwrap().count(), 1);
        store.write(name, after).unwrap();
        assert_eq!(store.read(name).as_deref(), Some(after.as_slice()));
    }

    #[test]
    fn a_worker_store_reports_a_missing_custom_library_and_never_recreates_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        fs::create_dir_all(&config).unwrap();
        let library = dir.path().join("unplugged-drive");
        // The worker store keeps the real config root, so the library folder is a *custom* one: a
        // removable or network drive that is gone must be reported, not silently recreated locally.
        let store = FileStore::with_roots(config, Arc::new(RwLock::new(library.clone())));
        let err = store.write("boards/bd/blobs/hash", b"bytes").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!library.exists(), "the missing library folder must not be recreated");
    }

    #[test]
    fn a_late_blob_never_recreates_a_deleted_board_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::with_root(dir.path().to_owned());
        store.write("boards/bd/doc.loro", b"doc").unwrap();
        assert!(store.publish_blob("boards/bd/blobs/a1", b"one").unwrap());
        // The user deletes the board while its dropped video is still being stored by a worker.
        store.remove("boards/bd").unwrap();
        let err = store.publish_blob("boards/bd/blobs/a2", b"two").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!dir.path().join("boards/bd").exists(), "no zombie board folder, blobs included");
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_over_that_cannot_restore_its_backup_leaves_no_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("new.bin"), dir.path().join("old.bin"));
        fs::write(&from, b"new bytes").unwrap();
        fs::write(&to, b"old bytes").unwrap();
        // The share refuses the overwrite, so restoring the backup by copy fails as well (a full disk
        // behaves the same): a half-written file must not survive as if it were a complete blob.
        let mut perms = fs::metadata(&to).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&to, perms).unwrap();
        let err = copy_over_no_truncate(&from, &to).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!to.exists(), "the failed repair removes the file it could not restore");
        assert!(!dir.path().join(".old.bin.bak.tmp").exists(), "nor its backup");
    }

    #[test]
    fn an_ini_settings_file_replaces_settings_json_for_core() {
        let dir = tempfile::tempdir().unwrap();
        let ini = dir.path().join("MiRef.ini");
        fs::write(&ini, "[General]\nundoHistorySize=300\ntempFolder=\"\"\n").unwrap();
        let store = || FileStore::with_root(dir.path().join("cfg")).with_settings_file(ini.clone());
        let core = ref_core::Core::new(Box::new(store()), 1);
        assert_eq!(core.settings().get("undoHistorySize"), Some(&ref_core::settings::Value::Int(300)));
        store().write("settings.json", br#"{"undoHistorySize":250,"periodicSave":true}"#).unwrap();
        let text = fs::read_to_string(&ini).unwrap();
        assert!(text.contains("undoHistorySize=250") && text.contains("periodicSave=true"), "{text}");
        assert!(!dir.path().join("cfg/settings.json").exists(), "the default file is never written");
    }

    #[test]
    fn temp_folder_falls_back_to_the_os_temp_folder() {
        let dir = tempfile::tempdir().unwrap();
        let custom = dir.path().join("scratch");
        assert_eq!(temp_dir_for(Some(custom.to_str().unwrap())), custom);
        assert!(custom.is_dir(), "created on first use");
        for bad in [None, Some(""), Some("relative/dir")] {
            assert_eq!(temp_dir_for(bad), std::env::temp_dir(), "{bad:?}");
        }
    }
}
