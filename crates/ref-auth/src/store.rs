//! Google session: the OS keyring, or a mode-0600 JSON file in `store_dir` when the keyring refuses.

use crate::StoredSession;
use anyhow::{anyhow, Context};
use std::path::{Path, PathBuf};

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
    let file = match std::fs::remove_file(session_path(dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    };
    match (keyring, file) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(e), _) => Err(anyhow!("keyring: {e}")),
        (Ok(()), Err(e)) => Err(e.into()),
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
