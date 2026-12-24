//! Google session and account key: the OS keyring, or a mode-0600 JSON file in `store_dir` when the
//! keyring refuses.

use crate::StoredSession;
use anyhow::{anyhow, Context};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const SERVICE: &str = "us.e18.miref";

fn account(client_id: &str) -> String {
    format!("google-session-{client_id}")
}

fn session_path(dir: &Path) -> PathBuf {
    dir.join("session.json")
}

pub(crate) fn load(dir: &Path, client_id: &str) -> Option<StoredSession> {
    if let Some(session) = keyring_get(client_id).and_then(|text| parse(&text)) {
        return Some(session);
    }
    let text = std::fs::read_to_string(session_path(dir)).ok()?;
    parse(&text)
}

pub(crate) fn save(dir: &Path, client_id: &str, session: &StoredSession) -> anyhow::Result<()> {
    let text = serde_json::to_string(session).context("session json")?;
    match keyring_set(client_id, &text) {
        Ok(()) => {
            let _ = std::fs::remove_file(session_path(dir));
            Ok(())
        }
        Err(keyring_err) => write_private(&session_path(dir), text.as_bytes()).map_err(|e| {
            anyhow!("keyring ({keyring_err}); session file ({e})")
        }),
    }
}

pub(crate) fn delete(dir: &Path, client_id: &str) -> anyhow::Result<()> {
    let keyring = keyring_delete(client_id);
    let file = delete_session_file(dir);
    match (keyring, file) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(e), _) => Err(anyhow!("keyring: {e}")),
        (Ok(()), Err(e)) => Err(e.into()),
    }
}

/// The file half of sign-out. The account key is a separate store and stays on the device.
pub(crate) fn delete_session_file(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(session_path(dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn parse(text: &str) -> Option<StoredSession> {
    match serde_json::from_str(text) {
        Ok(session) => Some(session),
        Err(e) => {
            eprintln!("ref-auth: stored session is unreadable ({e})");
            None
        }
    }
}

fn entry(client_id: &str) -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new(SERVICE, &account(client_id))
}

fn keyring_get(client_id: &str) -> Option<String> {
    let entry = match entry(client_id) {
        Ok(entry) => entry,
        Err(e) => {
            eprintln!("ref-auth: keyring read failed ({e}); trying the session file");
            return None;
        }
    };
    match entry.get_password() {
        Ok(v) if !v.is_empty() => Some(v),
        Ok(_) => None,
        Err(keyring::Error::NoEntry) => None,
        Err(e) => {
            eprintln!("ref-auth: keyring read failed ({e}); trying the session file");
            None
        }
    }
}

fn keyring_set(client_id: &str, value: &str) -> Result<(), keyring::Error> {
    entry(client_id)?.set_password(value)
}

fn keyring_delete(client_id: &str) -> Result<(), keyring::Error> {
    match entry(client_id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e),
    }
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let path = anchor(path);
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    // Same-directory rename replaces an existing session file (MoveFileEx on Windows).
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    {
        use std::io::Write;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
    }
    tmp.persist(&path).map_err(|e| e.error)?;
    Ok(())
}

fn anchor(path: &Path) -> PathBuf {
    #[cfg(windows)]
    { extended(path) }
    #[cfg(not(windows))]
    { path.to_path_buf() }
}

#[cfg(windows)]
fn extended(path: &Path) -> PathBuf {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Component;
    if path.as_os_str().encode_wide().take(4).eq([b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16]) {
        return path.to_path_buf();
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(path)
    };
    let mut prefix = String::new();
    let mut rooted = false;
    let mut parts = Vec::new();
    for component in abs.components() {
        match component {
            Component::Prefix(p) => prefix = p.as_os_str().to_string_lossy().replace('/', "\\"),
            Component::RootDir => rooted = true,
            Component::CurDir => {}
            Component::ParentDir => { parts.pop(); }
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
        }
    }
    let mut out = prefix;
    if (rooted || !out.is_empty()) && !out.ends_with('\\') {
        out.push('\\');
    }
    out.push_str(&parts.join("\\"));
    let text = out.replace('/', "\\");
    if text.starts_with("\\\\?\\") {
        PathBuf::from(text)
    } else if let Some(rest) = text.strip_prefix("\\\\") {
        PathBuf::from(format!("\\\\?\\UNC\\{}", rest.trim_start_matches('\\')))
    } else {
        PathBuf::from(format!("\\\\?\\{text}"))
    }
}

// --- Account key (devsync): one entry per Google account, never the session ---------------------

/// Where the account key of one Google account lives.
struct KeyStore {
    /// Use the OS keyring. Off in tests and with the debug file override.
    keyring: bool,
    /// `{ "<sub>": { key, key_gen } }`, the fallback when the keyring refuses.
    file: PathBuf,
}

/// The account key of one Google account, as stored on this device.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountKey {
    /// 32 random bytes.
    pub key: [u8; 32],
    /// Key generation, `1` in this version.
    pub key_gen: u32,
}

impl std::fmt::Debug for AccountKey {
    /// Never prints the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AccountKey(gen {})", self.key_gen)
    }
}

/// Serialises the file read-modify-write across the broker's background threads.
static KEY_FILE_LOCK: Mutex<()> = Mutex::new(());

fn key_store(dir: &Path) -> KeyStore {
    #[cfg(debug_assertions)]
    if let Some(path) = account_key_override() {
        return KeyStore { keyring: false, file: path };
    }
    #[cfg(test)]
    {
        // Tests always use the file so they never read or write the user's OS keyring.
        KeyStore { keyring: false, file: dir.join("account-key.json") }
    }
    #[cfg(not(test))]
    KeyStore { keyring: true, file: dir.join("account-key.json") }
}

#[cfg(debug_assertions)]
static TEST_KEY_FILE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keep the account keys of this process in `path`, never in the OS keyring. For the tests of other crates, which
/// must not touch the keychain of the person who runs them. The first call counts.
#[cfg(debug_assertions)]
pub fn use_account_key_file(path: PathBuf) {
    let _ = TEST_KEY_FILE.set(path);
}

/// The debug-build stand-in for the keyring entry (`MIREF_ACCOUNT_KEY_FILE`).
#[cfg(debug_assertions)]
fn account_key_override() -> Option<PathBuf> {
    if let Some(path) = TEST_KEY_FILE.get() {
        return Some(path.clone());
    }
    let path = std::env::var("MIREF_ACCOUNT_KEY_FILE").ok()?;
    let path = path.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// The account key stored for `sub`, `None` when this device has none.
pub fn account_key_load(dir: &Path, sub: &str) -> anyhow::Result<Option<AccountKey>> {
    load_key(&key_store(dir), sub)
}

/// The account key of `sub`, made now when there is none (32 OS random bytes, generation 1, stored before this returns).
pub fn account_key_create(dir: &Path, sub: &str) -> anyhow::Result<AccountKey> {
    create_key(&key_store(dir), sub)
}

/// Store `key` as the account key of `sub`.
pub fn account_key_store(dir: &Path, sub: &str, key: &AccountKey) -> anyhow::Result<()> {
    store_key(&key_store(dir), sub, key)
}

fn load_key(store: &KeyStore, sub: &str) -> anyhow::Result<Option<AccountKey>> {
    if sub.is_empty() {
        return Ok(None);
    }
    let mut failed = None;
    if store.keyring {
        match keyring_key_get(sub) {
            Ok(Some(text)) => match serde_json::from_str::<AccountKey>(&text) {
                Ok(key) => return Ok(Some(key)),
                // Not "no key": a new one would replace what may still be read another day.
                Err(_) => failed = Some(anyhow!("the stored account key is unreadable")),
            },
            Ok(None) => {}
            // A Linux session may have no keyring at all; the file below is the store then. Elsewhere an error means
            // "locked" or "refused for now".
            Err(_) if cfg!(target_os = "linux") => {}
            Err(e) => failed = Some(anyhow!("keyring: {e}")),
        }
    }
    match (read_keys(&store.file)?.remove(sub), failed) {
        (Some(key), _) => Ok(Some(key)),
        (None, Some(e)) => Err(e),
        (None, None) => Ok(None),
    }
}

/// Two tabs may ask at once: both must get the key that is stored.
static KEY_OP_LOCK: Mutex<()> = Mutex::new(());

/// The stored key, or a new one when there is none.
fn create_key(store: &KeyStore, sub: &str) -> anyhow::Result<AccountKey> {
    let _guard = KEY_OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(key) = load_key(store, sub)? {
        return Ok(key);
    }
    let mut key = [0u8; 32];
    getrandom::getrandom(&mut key).map_err(|e| anyhow!("os random: {e}"))?;
    let stored = AccountKey { key, key_gen: 1 };
    store_key(store, sub, &stored)?;
    Ok(stored)
}

fn store_key(store: &KeyStore, sub: &str, key: &AccountKey) -> anyhow::Result<()> {
    if sub.is_empty() {
        return Err(anyhow!("no signed-in account"));
    }
    if store.keyring {
        let text = serde_json::to_string(key).context("account key json")?;
        match keyring_key_set(sub, &text) {
            Ok(()) => {
                // A keyring entry wins on load; drop a stale fallback copy of this account.
                let _ = forget_key(&store.file, sub);
                return Ok(());
            }
            Err(keyring_err) => {
                return write_key(&store.file, sub, key)
                    .map_err(|e| anyhow!("keyring ({keyring_err}); account key file ({e:#})"));
            }
        }
    }
    write_key(&store.file, sub, key)
}

fn read_keys(path: &Path) -> anyhow::Result<BTreeMap<String, AccountKey>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(anyhow!("account key file: {e}")),
    };
    serde_json::from_str(&text).map_err(|e| anyhow!("account key file is unreadable ({e})"))
}

fn write_key(path: &Path, sub: &str, key: &AccountKey) -> anyhow::Result<()> {
    let _guard = KEY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut keys = read_keys(path)?;
    keys.insert(sub.to_owned(), key.clone());
    let bytes = serde_json::to_vec(&keys).context("account keys json")?;
    write_private(path, &bytes).context("account key file")
}

fn forget_key(path: &Path, sub: &str) -> anyhow::Result<()> {
    let _guard = KEY_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut keys = read_keys(path)?;
    if keys.remove(sub).is_none() {
        return Ok(());
    }
    if keys.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(anyhow!("account key file: {e}")),
        }
    }
    let bytes = serde_json::to_vec(&keys).context("account keys json")?;
    write_private(path, &bytes).context("account key file")
}

fn key_account(sub: &str) -> String {
    format!("account-key-{sub}")
}

fn keyring_key_get(sub: &str) -> Result<Option<String>, keyring::Error> {
    let entry = keyring::Entry::new(SERVICE, &key_account(sub))?;
    match entry.get_password() {
        Ok(v) if !v.is_empty() => Ok(Some(v)),
        Ok(_) => Ok(None),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e),
    }
}

fn keyring_key_set(sub: &str, value: &str) -> Result<(), keyring::Error> {
    keyring::Entry::new(SERVICE, &key_account(sub))?.set_password(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_store(dir: &Path) -> KeyStore {
        KeyStore { keyring: false, file: dir.join("account-key.json") }
    }

    #[test]
    fn create_stores_a_random_key_that_load_returns() {
        let dir = tempfile::tempdir().unwrap();
        let store = file_store(dir.path());
        let first = create_key(&store, "sub-1").unwrap();
        assert_eq!(first.key_gen, 1);
        assert_eq!(load_key(&store, "sub-1").unwrap(), Some(first.clone()));
        assert!(dir.path().join("account-key.json").is_file(), "stored before returning");
        assert_eq!(create_key(&store, "sub-1").unwrap(), first, "an existing key is never replaced");
        let second = create_key(&store, "sub-2").unwrap();
        assert_ne!(first.key, second.key, "fresh random bytes");
        assert_ne!(first.key, [0; 32]);
    }

    #[test]
    fn two_accounts_keep_separate_keys_and_store_replaces_only_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = file_store(dir.path());
        let a = create_key(&store, "sub-a").unwrap();
        let b = create_key(&store, "sub-b").unwrap();
        assert_ne!(a, b);
        let replaced = AccountKey { key: [9; 32], key_gen: 2 };
        store_key(&store, "sub-a", &replaced).unwrap();
        assert_eq!(load_key(&store, "sub-a").unwrap(), Some(replaced));
        assert_eq!(load_key(&store, "sub-b").unwrap(), Some(b));
        assert_eq!(load_key(&store, "sub-c").unwrap(), None);
        assert!(store_key(&store, "", &a).is_err(), "no account, nothing stored");
    }

    #[test]
    fn sign_out_leaves_the_account_key_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store = file_store(dir.path());
        let key = create_key(&store, "sub-1").unwrap();
        std::fs::write(dir.path().join("session.json"), b"{}").unwrap();
        delete_session_file(dir.path()).unwrap();
        assert!(!dir.path().join("session.json").exists());
        assert_eq!(load_key(&store, "sub-1").unwrap(), Some(key));
    }

    #[cfg(unix)]
    #[test]
    fn the_key_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        create_key(&file_store(dir.path()), "sub-1").unwrap();
        let mode = std::fs::metadata(dir.path().join("account-key.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn debug_output_never_contains_the_key() {
        let key = AccountKey { key: [201; 32], key_gen: 3 };
        let text = format!("{key:?}");
        assert_eq!(text, "AccountKey(gen 3)");
        assert!(!text.contains("201"));
    }
}
