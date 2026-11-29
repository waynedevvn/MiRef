//! Folder storage for the core (`ref_core::Store`) and for the transport's blobs (`ref_sync::BlobStore`).
use ref_core::Store;
use ref_sync::BlobStore;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The core's files under one folder, written with a temp file and a rename.
pub struct FolderStore {
    root: PathBuf,
    locks: PathBuf,
}

impl FolderStore {
    /// Board locks go to `<root>/.locks`, outside `boards/`. Use [`FolderStore::with_lock_dir`] when
    /// the root may be synced to other devices.
    pub fn new(root: PathBuf) -> Self {
        let locks = root.join(".locks");
        Self { root, locks }
    }

    /// Keep the per-board OS lock files in the device-local `locks` folder.
    pub fn with_lock_dir(root: PathBuf, locks: PathBuf) -> Self {
        Self { root, locks }
    }

    /// Only plain, non-empty relative names below the root; the core never asks for anything else.
    fn path(&self, name: &str) -> Option<PathBuf> {
        let rel = Path::new(name);
        let mut parts = rel.components().peekable();
        parts.peek()?;
        parts.all(|c| matches!(c, Component::Normal(_))).then(|| self.root.join(rel))
    }
}

fn bad_name(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("bad store name {name:?}"))
}

impl Store for FolderStore {
    fn local_lock_path(&self, board_id: &str) -> io::Result<Option<PathBuf>> {
        let mut parts = Path::new(board_id).components();
        match (parts.next(), parts.next()) {
            (Some(Component::Normal(_)), None) => Ok(Some(self.locks.join(format!("{board_id}.lock")))),
            _ => Err(bad_name(board_id)),
        }
    }

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.path(name)?).ok()
    }

    fn exists(&self, name: &str) -> bool {
        self.path(name).is_some_and(|p| p.is_file())
    }

    fn size(&self, name: &str) -> Option<u64> {
        fs::metadata(self.path(name)?).ok().filter(|m| m.is_file()).map(|m| m.len())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let path = self.path(name).ok_or_else(|| bad_name(name))?;
        let parent = path.parent().ok_or_else(|| bad_name(name))?;
        fs::create_dir_all(parent)?;
        let file_name = path.file_name().ok_or_else(|| bad_name(name))?.to_string_lossy();
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
        let result = (|| {
            let mut file = fs::File::create(&temp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&temp, &path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let path = if dir.is_empty() { Some(self.root.clone()) } else { self.path(dir) };
        path.and_then(|p| fs::read_dir(p).ok())
            .map(|it| it.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
            .unwrap_or_default()
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        let path = self.path(name).ok_or_else(|| bad_name(name))?;
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(_) => Ok(()),
        }
    }
}

/// Blobs live where the core's library keeps them: `boards/<board>/blobs/<hash>` under the store root.
pub struct HostBlobs {
    pub root: PathBuf,
}

impl HostBlobs {
    /// Older libraries kept every blob in a global `blobs/<hash>`; read it when the board has none.
    fn legacy(&self, hash: &str) -> Option<PathBuf> {
        ref_core::library::legacy_blob_path(hash).map(|rel| self.root.join(rel)).filter(|p| p.is_file())
    }
}

impl BlobStore for HostBlobs {
    fn path(&self, board: &str, hash: &str) -> PathBuf {
        let primary = ref_core::library::blob_path(Some(board), hash)
            .map(|rel| self.root.join(rel))
            .unwrap_or_else(|| self.root.join("boards").join(board).join("blobs").join(hash));
        if primary.is_file() {
            return primary;
        }
        self.legacy(hash).unwrap_or(primary)
    }

    fn has(&self, board: &str, hash: &str) -> bool {
        ref_core::library::blob_path(Some(board), hash).is_some_and(|rel| self.root.join(rel).is_file())
            || self.legacy(hash).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_round_trips_and_refuses_paths_outside_the_root() {
        let dir = std::env::temp_dir().join(format!("miref-host-store-{}", std::process::id()));
        let store = FolderStore::new(dir.clone());
        store.write("boards/b1/doc.loro", b"abc").unwrap();
        assert_eq!(store.read("boards/b1/doc.loro").as_deref(), Some(&b"abc"[..]));
        assert_eq!(store.size("boards/b1/doc.loro"), Some(3));
        assert_eq!(store.list("boards"), vec!["b1".to_owned()]);
        assert!(store.write("../escape", b"x").is_err());
        assert!(store.write("/abs", b"x").is_err());
        assert!(store.read("boards/../boards/b1/doc.loro").is_none());
        // An empty name is not the root: removing it must never wipe the library.
        assert!(store.remove("").is_err());
        assert!(store.write("", b"x").is_err());
        assert_eq!(store.list(""), vec!["boards".to_owned()]);
        // Board locks stay outside the (possibly synced) boards folder.
        let locks = dir.join("locks");
        let local = FolderStore::with_lock_dir(dir.clone(), locks.clone());
        assert_eq!(local.local_lock_path("b1").unwrap(), Some(locks.join("b1.lock")));
        assert!(local.local_lock_path("../b1").is_err() && local.local_lock_path("a/b").is_err());
        assert_eq!(store.local_lock_path("b1").unwrap(), Some(dir.join(".locks/b1.lock")));
        store.remove("boards").unwrap();
        assert!(!store.exists("boards/b1/doc.loro"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn blobs_fall_back_to_the_legacy_global_folder() {
        let dir = std::env::temp_dir().join(format!("miref-host-blobs-{}", std::process::id()));
        let blobs = HostBlobs { root: dir.clone() };
        let (old, new) = ("a".repeat(64), "b".repeat(64));
        fs::create_dir_all(dir.join("blobs")).unwrap();
        fs::write(dir.join("blobs").join(&old), b"old").unwrap();
        assert!(blobs.has("b1", &old));
        assert_eq!(blobs.path("b1", &old), dir.join("blobs").join(&old));
        // Missing everywhere: downloads land in the board's own folder.
        assert!(!blobs.has("b1", &new));
        assert_eq!(blobs.path("b1", &new), dir.join("boards/b1/blobs").join(&new));
        fs::create_dir_all(dir.join("boards/b1/blobs")).unwrap();
        fs::write(dir.join("boards/b1/blobs").join(&old), b"new").unwrap();
        assert_eq!(blobs.path("b1", &old), dir.join("boards/b1/blobs").join(&old));
        let _ = fs::remove_dir_all(dir);
    }
}
