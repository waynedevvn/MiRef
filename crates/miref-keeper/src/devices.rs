//! Devices that showed a Google token of an account before (`ToKeeper::AccountResume`).
//!
//! A Google ID token lives one hour and a new one opens the browser, so a device shows it once. The connection proves
//! the device key; the file says which account that key was verified for. It holds the keyed account hash, never the
//! Google id.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// A device not heard from for this long has to show a token again.
pub const DEVICE_KEEP_MS: u64 = 90 * 24 * 60 * 60 * 1000;
/// The time of use is written at most once a day.
const TOUCH_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Serialize, Deserialize)]
struct Seen {
    account: [u8; 16],
    last_ms: u64,
}

fn dir(root: &Path) -> PathBuf {
    root.join("devices")
}

fn path(root: &Path, node: &[u8; 32]) -> PathBuf {
    let hex: String = node.iter().map(|b| format!("{b:02x}")).collect();
    dir(root).join(format!("{hex}.json"))
}

fn read(path: &Path) -> Option<Seen> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// A token of `account` from `node` was verified.
pub fn remember(root: &Path, node: &[u8; 32], account: [u8; 16], now_ms: u64) -> Result<()> {
    let path = path(root, node);
    if read(&path).is_some_and(|s| s.account == account && now_ms.saturating_sub(s.last_ms) < TOUCH_MS) {
        return Ok(());
    }
    fs::create_dir_all(dir(root))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec(&Seen { account, last_ms: now_ms })?)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Whether `node` was verified for `account` and used since.
pub fn resume(root: &Path, node: &[u8; 32], account: [u8; 16], now_ms: u64) -> bool {
    let known = read(&path(root, node))
        .is_some_and(|s| s.account == account && now_ms.saturating_sub(s.last_ms) < DEVICE_KEEP_MS);
    if known {
        let _ = remember(root, node, account, now_ms);
    }
    known
}

pub fn forget(root: &Path, node: &[u8; 32]) {
    let _ = fs::remove_file(path(root, node));
}

/// Drop the entries nobody used for [`DEVICE_KEEP_MS`].
pub fn purge(root: &Path, now_ms: u64) {
    for entry in fs::read_dir(dir(root)).into_iter().flatten().flatten() {
        let path = entry.path();
        if read(&path).is_none_or(|s| now_ms.saturating_sub(s.last_ms) >= DEVICE_KEEP_MS) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_known_for_its_own_account_until_it_signs_out_or_stays_away() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, node, t0) = (tmp.path(), [1; 32], 1_000_000);
        assert!(!resume(root, &node, [7; 16], t0));
        remember(root, &node, [7; 16], t0).unwrap();
        assert!(resume(root, &node, [7; 16], t0 + 1));
        assert!(!resume(root, &node, [8; 16], t0 + 1), "another account");
        assert!(!resume(root, &[2; 32], [7; 16], t0 + 1), "another device");
        // Use moves the time on.
        assert!(resume(root, &node, [7; 16], t0 + DEVICE_KEEP_MS - 1));
        assert!(resume(root, &node, [7; 16], t0 + DEVICE_KEEP_MS + 5));
        assert!(!resume(root, &node, [7; 16], t0 + 3 * DEVICE_KEEP_MS));
        // A token of another account replaces the entry.
        remember(root, &node, [8; 16], t0).unwrap();
        assert!(!resume(root, &node, [7; 16], t0));
        forget(root, &node);
        assert!(!resume(root, &node, [8; 16], t0));
        remember(root, &node, [8; 16], t0).unwrap();
        purge(root, t0 + DEVICE_KEEP_MS);
        assert_eq!(fs::read_dir(dir(root)).unwrap().count(), 0);
    }
}
