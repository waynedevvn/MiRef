//! In-memory `ref_core::Store` seeded from `StartOptions.files` and mirrored to `Host.storeWrite`.
//!
//! Matches desktop `FolderStore` semantics (including S5: top-level files like `studio-sync.json`,
//! `boards/<id>/blobs/<hash>`, legacy `blobs/<hash>` fallback, `list`, and recursive `remove`).
use crate::host::HostPort;
use ref_core::Store;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::rc::Rc;

/// Shared mutable store state so `MemStore`, `WebBlobIo`, and `AppCore` observe one consistent view.
#[derive(Default)]
pub struct StoreState {
    files: BTreeMap<String, Vec<u8>>,
    /// Blobs the browser store refused (over its size cap) this session: `WebBlobIo::has` reports
    /// them so ref-sync stops re-requesting them every few seconds.
    rejected_blobs: BTreeSet<(String, String)>,
    /// Blobs downloaded whole this session (the sink closed complete): `Host.blobHas` says yes only once
    /// IndexedDB has committed them, and until then ref-sync must not fetch them again (mf8).
    landed_blobs: BTreeSet<(String, String)>,
    /// Blobs this device added (written by the core through `Host.blobPut`) this session: the
    /// ones a phone serves (`ServeScope::Own`). `(board, hash)`; board is `""` for a legacy path.
    own_blobs: BTreeSet<(String, String)>,
}

impl StoreState {
    pub fn from_seed(seed: BTreeMap<String, Vec<u8>>) -> Self {
        let mut files = BTreeMap::new();
        for (name, bytes) in seed {
            if let Some(clean) = clean_path(&name)
                && parse_blob_path(clean).is_none()
            {
                files.insert(clean.to_owned(), bytes);
            }
        }
        Self { files, ..Self::default() }
    }

    pub fn mark_blob_rejected(&mut self, board: &str, hash: &str) {
        self.rejected_blobs.insert((board.to_owned(), hash.to_owned()));
    }

    pub fn mark_blob_landed(&mut self, board: &str, hash: &str) {
        self.landed_blobs.insert((board.to_owned(), hash.to_owned()));
    }

    /// The browser store committed `(board, hash)` (`Host.blobReady`): from now on `Host.blobHas` answers for it,
    /// so the landed mark goes. An original evicted later is then fetched again, and the set stays small.
    pub fn blob_committed(&mut self, board: &str, hash: &str) {
        self.landed_blobs.remove(&(board.to_owned(), hash.to_owned()));
    }

    /// Never fetch `(board, hash)` again this session: refused by the browser store, or downloaded whole and
    /// being committed (a commit that fails leaves it missing, as a refused one is).
    pub fn fetch_done(&self, board: &str, hash: &str) -> bool {
        let key = (board.to_owned(), hash.to_owned());
        self.rejected_blobs.contains(&key) || self.landed_blobs.contains(&key)
    }

    /// Whether this device added `hash` itself this session (see `own_blobs`).
    pub fn is_own_blob(&self, board: &str, hash: &str) -> bool {
        self.own_blobs.contains(&(board.to_owned(), hash.to_owned()))
            || self.own_blobs.contains(&(String::new(), hash.to_owned()))
    }

    /// Record that this device added `hash` (for phone `ServeScope::Own` when the media worker wrote
    /// the blob directly to IndexedDB and `MemStore::write` was skipped).
    pub fn mark_own_blob(&mut self, board: &str, hash: &str) {
        self.own_blobs.insert((board.to_owned(), hash.to_owned()));
    }

    #[cfg(test)]
    pub(crate) fn mark_own_for_test(&mut self, board: &str, hash: &str) {
        self.own_blobs.insert((board.to_owned(), hash.to_owned()));
    }

    /// Bytes held in wasm memory by the store (the size check of acceptance (c)).
    pub fn bytes_in_memory(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }

    /// Blob bytes seeded into memory from `StartOptions.files` (host-held blobs: `Host.blobHas`).
    pub fn has_blob_in_memory(&self, board: &str, hash: &str) -> bool {
        if let Some(primary) = ref_core::library::blob_path(Some(board), hash)
            && self.files.contains_key(&primary)
        {
            return true;
        }
        if let Some(legacy) = ref_core::library::legacy_blob_path(hash)
            && self.files.contains_key(&legacy)
        {
            return true;
        }
        false
    }
}

/// Core persistence adapter backed by memory + `Host.storeWrite` / `Host.blobHas`.
pub struct MemStore {
    state: Rc<RefCell<StoreState>>,
    host: Rc<dyn HostPort>,
}

impl MemStore {
    pub fn new(state: Rc<RefCell<StoreState>>, host: Rc<dyn HostPort>) -> Self {
        Self { state, host }
    }
}

/// Rejects absolute paths, traversal segments, backslashes, and empty segments.
pub(crate) fn clean_path(name: &str) -> Option<&str> {
    if name.is_empty() || name.starts_with('/') || name.ends_with('/') || name.contains('\\') {
        return None;
    }
    // Board-local source bindings and paths have no browser representation.
    if let Some(rest) = name.strip_prefix("boards/")
        && rest.split_once('/').is_some_and(|(_, file)| file == "links.json")
    {
        return None;
    }
    for part in name.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
    }
    Some(name)
}

/// Parse `boards/<board>/blobs/<hash>` or legacy `blobs/<hash>` into `(Option<board>, hash)`.
fn parse_blob_path(path: &str) -> Option<(Option<&str>, &str)> {
    let mut parts = path.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("boards"), Some(board), Some("blobs"), Some(hash), None)
            if ref_core::library::valid_blob_hash(hash) =>
        {
            Some((Some(board), hash))
        }
        (Some("blobs"), Some(hash), None, None, None)
            if ref_core::library::valid_blob_hash(hash) =>
        {
            Some((None, hash))
        }
        _ => None,
    }
}

fn bad_name(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("bad store name {name:?}"))
}

impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        let key = clean_path(name)?;
        if parse_blob_path(key).is_some() {
            return None;
        }
        self.state.borrow().files.get(key).cloned()
    }

    fn exists(&self, name: &str) -> bool {
        let Some(key) = clean_path(name) else {
            return false;
        };
        let state = self.state.borrow();
        if state.files.contains_key(key) {
            return true;
        }
        if let Some((board_opt, hash)) = parse_blob_path(key) {
            // `Host.blobHas` is the only truth for host-held blobs: its index is updated before
            // `blobReady` and when the store evicts. Legacy global `blobs/<hash>` checks the
            // boardless entry only (never another board's `boards/<other>/blobs/<hash>`).
            return self.host.blob_has(board_opt.unwrap_or(""), hash);
        }
        false
    }

    fn size(&self, name: &str) -> Option<u64> {
        let key = clean_path(name)?;
        if let Some(bytes) = self.state.borrow().files.get(key) {
            return Some(bytes.len() as u64);
        }
        let (board_opt, hash) = parse_blob_path(key)?;
        self.host.blob_size(board_opt.unwrap_or(""), hash)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let key = clean_path(name).ok_or_else(|| bad_name(name))?;
        if let Some((board_opt, hash)) = parse_blob_path(key) {
            // A blob the core stored (an image added here): the shell's blob store keeps the bytes,
            // wasm memory keeps nothing (`media_bytes` is off, so the core never reads them back).
            // Skip copying bytes back out to JS when the media worker already stored them.
            let board = board_opt.unwrap_or("");
            if !self.host.blob_has(board, hash) {
                self.host.blob_put(board, hash, bytes);
            }
            self.state.borrow_mut().own_blobs.insert((board.to_owned(), hash.to_owned()));
            return Ok(());
        }
        self.state.borrow_mut().files.insert(key.to_owned(), bytes.to_vec());
        // Mirror every file write (including `studio-sync.json`, `settings.json`, `boards/...`)
        // to `Host.storeWrite` so reads never see stale data and IndexedDB persists in order.
        self.host.store_write(key, Some(bytes));
        Ok(())
    }

    fn publish_blob(&self, name: &str, bytes: &[u8]) -> std::io::Result<bool> {
        let key = clean_path(name).ok_or_else(|| bad_name(name))?;
        let Some((board_opt, hash)) = parse_blob_path(key) else {
            self.write(name, bytes)?;
            return Ok(true);
        };
        // The host's index is the only truth for a resident blob. Writing anyway runs the ownership
        // bookkeeping below, so a phone re-adding an image it already holds keeps announcing it for
        // `ServeScope::Own` once its pending upload clears.
        let resident = self.host.blob_has(board_opt.unwrap_or(""), hash);
        self.write(name, bytes)?;
        Ok(!resident)
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            let Some(clean) = clean_path(dir) else {
                return Vec::new();
            };
            format!("{clean}/")
        };
        let state = self.state.borrow();
        let mut names = BTreeSet::new();
        for key in state.files.keys() {
            if let Some(rest) = key.strip_prefix(&prefix)
                && let Some(first) = rest.split('/').next()
                && !first.is_empty()
            {
                names.insert(first.to_owned());
            }
        }
        names.into_iter().collect()
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        let key = clean_path(name).ok_or_else(|| bad_name(name))?;
        let dir_prefix = format!("{key}/");
        let removed: Vec<String> = {
            let mut state = self.state.borrow_mut();
            let to_remove: Vec<String> = state
                .files
                .keys()
                .filter(|k| k.as_str() == key || k.starts_with(&dir_prefix))
                .cloned()
                .collect();
            for k in &to_remove {
                state.files.remove(k);
            }
            to_remove
        };
        for k in removed {
            self.host.store_write(&k, None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn a_downloaded_blob_is_not_fetched_again_while_the_browser_store_commits_it() {
        // mf8: ref-sync asked for it again on every core tick until IndexedDB had it, and each extra copy
        // queued one more IndexedDB write in front of the device's own new images.
        let mut state = StoreState::default();
        assert!(!state.fetch_done("b1", "h1"));
        state.mark_blob_landed("b1", "h1");
        assert!(state.fetch_done("b1", "h1"));
        assert!(!state.fetch_done("b1", "h2") && !state.fetch_done("b2", "h1"));
        state.blob_committed("b1", "h1");
        assert!(!state.fetch_done("b1", "h1"), "once committed the store answers; an evicted original is fetched again");
        state.mark_blob_rejected("b1", "h3");
        assert!(state.fetch_done("b1", "h3"), "a refused blob is not fetched again either");
    }

    #[derive(Default)]
    struct MockHost {
        writes: RefCell<Vec<(String, Option<Vec<u8>>)>>,
        blobs: RefCell<BTreeSet<(String, String)>>,
    }

    impl HostPort for MockHost {
        fn now_ms(&self) -> u64 { 0 }
        fn store_write(&self, name: &str, bytes: Option<&[u8]>) {
            self.writes.borrow_mut().push((name.to_owned(), bytes.map(|b| b.to_vec())));
        }
        fn blob_has(&self, board: &str, hash: &str) -> bool {
            self.blobs.borrow().contains(&(board.to_owned(), hash.to_owned()))
        }
        fn blob_open(&self, _board: &str, _hash: &str, _total: u64) -> i32 { -1 }
        fn blob_write(&self, _sink: i32, _chunk: &[u8]) -> bool { true }
        fn blob_close(&self, _sink: i32, _ok: bool) {}
        fn wake(&self) {}
    }

    #[test]
    fn round_trips_studio_sync_and_rejects_bad_paths() {
        let host = Rc::new(MockHost::default());
        let state = Rc::new(RefCell::new(StoreState::default()));
        let store = MemStore::new(state, host.clone());

        store.write("studio-sync.json", br#"{"boards":{"b1":{"lan":true}}}"#).unwrap();
        assert_eq!(store.read("studio-sync.json").unwrap(), br#"{"boards":{"b1":{"lan":true}}}"#);
        assert_eq!(store.size("studio-sync.json"), Some(30));
        assert!(store.exists("studio-sync.json"));
        assert_eq!(host.writes.borrow().len(), 1);
        assert_eq!(host.writes.borrow()[0].0, "studio-sync.json");

        assert!(store.write("../escape", b"x").is_err());
        assert!(store.write("/abs", b"x").is_err());
        assert!(store.write("a//b", b"x").is_err());
        assert!(store.read("../escape").is_none());
    }

    #[test]
    fn local_source_bindings_are_excluded_from_browser_storage() {
        let path = "boards/b1/links.json";
        let state = Rc::new(RefCell::new(StoreState::from_seed(
            [(path.to_owned(), vec![1])].into(),
        )));
        let store = MemStore::new(state.clone(), Rc::new(MockHost::default()));
        assert_eq!(state.borrow().bytes_in_memory(), 0);
        assert!(store.read(path).is_none());
        assert!(store.write(path, b"local metadata").is_err());
    }

    #[test]
    fn blob_exists_queries_host_and_supports_legacy_fallback() {
        let hash1 = "a".repeat(64);
        let hash2 = "b".repeat(64);
        let host = Rc::new(MockHost::default());
        host.blobs.borrow_mut().insert(("b1".into(), hash1.clone()));
        host.blobs.borrow_mut().insert(("".into(), hash2.clone()));

        // Seeded blob paths are never kept in wasm memory and MemStore::read returns None for them.
        let mut seed = BTreeMap::new();
        seed.insert(format!("boards/b1/blobs/{hash1}"), b"board-img".to_vec());
        seed.insert(format!("blobs/{hash2}"), b"legacy-img".to_vec());
        let state = Rc::new(RefCell::new(StoreState::from_seed(seed)));
        assert_eq!(state.borrow().bytes_in_memory(), 0);
        let store = MemStore::new(state, host);

        assert!(store.exists(&format!("boards/b1/blobs/{hash1}")));
        assert!(!store.exists(&format!("boards/b2/blobs/{hash1}")));
        assert!(store.exists(&format!("blobs/{hash2}")));
        assert!(store.read(&format!("boards/b1/blobs/{hash1}")).is_none());
        assert!(store.read(&format!("blobs/{hash2}")).is_none());
    }

    #[test]
    fn publishing_a_resident_blob_keeps_the_ownership_books() {
        let hash = "d".repeat(64);
        let host = Rc::new(MockHost::default());
        host.blobs.borrow_mut().insert(("b1".into(), hash.clone()));
        let state = Rc::new(RefCell::new(StoreState::default()));
        let store = MemStore::new(state.clone(), host.clone());

        let written = store.publish_blob(&format!("boards/b1/blobs/{hash}"), b"same bytes").unwrap();
        assert!(!written, "a resident blob is reused, not copied out to the host again");
        assert!(state.borrow().is_own_blob("b1", &hash), "the device still announces what it added");
        assert_eq!(host.blobs.borrow().len(), 1);
    }

    #[test]
    fn evicted_blob_is_missing_again() {
        // S3: the JS store evicts an original over budget; the core must want it again.
        let hash = "c".repeat(64);
        let host = Rc::new(MockHost::default());
        host.blobs.borrow_mut().insert(("b1".into(), hash.clone()));
        let store = MemStore::new(Rc::new(RefCell::new(StoreState::default())), host.clone());
        let path = format!("boards/b1/blobs/{hash}");
        assert!(store.exists(&path));
        host.blobs.borrow_mut().clear();
        assert!(!store.exists(&path), "eviction in Host.blobHas must be seen");
    }

    #[test]
    fn list_and_recursive_remove_mirror_desktop_store() {
        let host = Rc::new(MockHost::default());
        let state = Rc::new(RefCell::new(StoreState::default()));
        let store = MemStore::new(state, host.clone());

        store.write("settings.json", b"{}").unwrap();
        store.write("boards/b1/doc.loro", b"doc").unwrap();
        store.write("boards/b1/board.json", b"meta").unwrap();
        assert_eq!(store.list(""), vec!["boards", "settings.json"]);
        assert_eq!(store.list("boards"), vec!["b1"]);
        assert_eq!(store.list("boards/b1"), vec!["board.json", "doc.loro"]);

        store.remove("boards/b1").unwrap();
        assert!(!store.exists("boards/b1/doc.loro"));
        assert!(!store.exists("boards/b1/board.json"));
        assert!(store.list("boards").is_empty());
        // Two deletes sent to Host.storeWrite with None.
        let deletes: Vec<_> = host.writes.borrow().iter().filter(|(_, v)| v.is_none()).map(|(k, _)| k.clone()).collect();
        assert_eq!(deletes, vec!["boards/b1/board.json", "boards/b1/doc.loro"]);
    }
}
