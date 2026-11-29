//! Encrypted image blob storage (`BlobBackend` trait + disk backend, spec §11, §14.2).
//!
//! Layout per board:
//!   `boards/<keep_hex>/blobs/<blob_id_hex>`                  committed ciphertext
//!   `boards/<keep_hex>/blobs/<blob_id_hex>.<hash_hex>.part`  in-progress upload per declared hash
//!   `boards/<keep_hex>/blobs_index.json`                     hash/size/part/replace metadata

use crate::limits::{sync_dir, write_atomic};
use anyhow::{Context, Result, bail, ensure};
use ref_keep::{decode_hex_exact, encode_hex};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MS_PER_DAY: u64 = 86_400_000;

/// Optional tier stats exposed to Prometheus metrics (e.g. R2 background upload tier).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlobTierStats {
    pub pending_uploads: u64,
    pub failed_upload_attempts: u64,
    pub exhausted_uploads: u64,
    pub local_cache_bytes: u64,
}

/// Storage backend for encrypted board images.
/// Implemented on disk first; R2 tier (K11) slots behind the same trait.
pub trait BlobBackend: Send + Sync {
    fn has(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<bool>;
    fn size(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<Option<u64>>;
    fn hash(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<Option<[u8; 32]>>;
    fn open_read(&self, keep: &[u8; 16], id: &[u8; 16], offset: u64) -> Result<Option<Box<dyn Read + Send>>>;
    fn open_write(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32], offset: u64) -> Result<Box<dyn Write + Send>>;
    fn finish(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<u64>;
    fn remove(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<bool>;
    fn list(&self, keep: &[u8; 16]) -> Result<Vec<([u8; 16], [u8; 8])>>;

    /// Prepare or resume a `.part` upload for `(id, hash)` with declared `total`.
    /// Resets offset to 0 if an existing `.part` had a different declared `total`.
    fn prepare_part(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32], total: u64) -> Result<u64>;

    /// Current byte size on disk of an in-progress `.part` file, if present.
    fn part_size(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<Option<u64>>;

    /// Delete an aborted/failed `.part` file without touching any committed blob.
    fn abort_part(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<()>;

    /// Remove every committed blob and `.part` file for a board (used on `off` / `rm`).
    fn remove_all(&self, keep: &[u8; 16]) -> Result<()>;

    /// Total stored blob bytes for a board: committed blobs plus unfinished `.part` files.
    fn total_bytes(&self, keep: &[u8; 16]) -> Result<u64>;

    /// Number of unfinished `.part` uploads for a board.
    fn part_count(&self, keep: &[u8; 16]) -> Result<usize>;

    /// Delete `.part` files not written since `older_than_ms` (Unix ms). Returns how many.
    fn purge_stale_parts(&self, keep: &[u8; 16], older_than_ms: u64) -> Result<usize>;

    /// Hash and fsync a finished `.part` before [`Self::finish`], so the caller can do the slow
    /// part without holding the keeper lock. `finish` then skips it if the file is unchanged.
    fn prepare_finish(&self, _keep: &[u8; 16], _id: &[u8; 16], _hash: &[u8; 32]) -> Result<()> {
        Ok(())
    }

    /// Number of replacements performed for `id` on the UTC day of `now_ms`.
    fn replaces_today(&self, keep: &[u8; 16], id: &[u8; 16], now_ms: u64) -> Result<u32>;

    /// Record one replacement for `id` on the UTC day of `now_ms`.
    fn record_replace(&self, keep: &[u8; 16], id: &[u8; 16], now_ms: u64) -> Result<u32>;

    /// Flush any buffered backend metadata to disk (no-op for the plain disk backend).
    fn flush(&self) -> Result<()> {
        Ok(())
    }

    /// Optional tier stats for Prometheus metrics (`None` for the plain disk backend).
    fn tier_stats(&self) -> Option<BlobTierStats> {
        None
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BlobMeta {
    hash: String,
    size: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ReplaceCount {
    day: u64,
    count: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct BoardBlobsIndex {
    #[serde(default)]
    blobs: HashMap<String, BlobMeta>,
    /// Keyed by `"<id_hex>.<hash_hex>"` -> declared total length.
    #[serde(default)]
    parts: HashMap<String, u64>,
    #[serde(default)]
    replaces: HashMap<String, ReplaceCount>,
}

/// Disk-backed `BlobBackend` rooted at the keeper's data directory.
pub struct DiskBlobBackend {
    root: PathBuf,
    indices: Mutex<HashMap<[u8; 16], BoardBlobsIndex>>,
    active_writes: Arc<Mutex<HashSet<([u8; 16], [u8; 16], [u8; 32])>>>,
    /// `.part` files already hashed and fsynced by `prepare_finish`: (len, mtime) at that time.
    verified: Mutex<HashMap<([u8; 16], [u8; 16], [u8; 32]), FileSig>>,
}

/// File length and mtime, to notice a change after `prepare_finish`.
type FileSig = (u64, Option<std::time::SystemTime>);

fn file_sig(path: &Path) -> Option<FileSig> {
    let m = fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()))
}

struct GuardedWriter {
    file: File,
    written: u64,
    max_total: Option<u64>,
    key: ([u8; 16], [u8; 16], [u8; 32]),
    active: Arc<Mutex<HashSet<([u8; 16], [u8; 16], [u8; 32])>>>,
}

impl Write for GuardedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(limit) = self.max_total {
            if self.written.saturating_add(buf.len() as u64) > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "blob upload exceeds declared total size",
                ));
            }
        }
        let n = self.file.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Drop for GuardedWriter {
    fn drop(&mut self) {
        if let Ok(mut set) = self.active.lock() {
            set.remove(&self.key);
        }
    }
}

impl DiskBlobBackend {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            indices: Mutex::new(HashMap::new()),
            active_writes: Arc::new(Mutex::new(HashSet::new())),
            verified: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn board_dir(&self, keep: &[u8; 16]) -> PathBuf {
        self.root.join("boards").join(encode_hex(keep))
    }

    pub(crate) fn blobs_dir(&self, keep: &[u8; 16]) -> PathBuf {
        self.board_dir(keep).join("blobs")
    }

    fn index_path(&self, keep: &[u8; 16]) -> PathBuf {
        self.board_dir(keep).join("blobs_index.json")
    }

    pub(crate) fn blob_path(&self, keep: &[u8; 16], id: &[u8; 16]) -> PathBuf {
        self.blobs_dir(keep).join(encode_hex(id))
    }

    /// Bytes currently occupied by unfinished `.part` uploads for `keep`.
    pub(crate) fn part_bytes(&self, keep: &[u8; 16]) -> Result<u64> {
        let dir = self.blobs_dir(keep);
        self.with_index(keep, |idx| {
            let parts = idx.parts.keys().fold(0u64, |acc, k| {
                let len = fs::metadata(dir.join(format!("{k}.part"))).map(|m| m.len()).unwrap_or(0);
                acc.saturating_add(len)
            });
            Ok((parts, false))
        })
    }

    /// Committed blob files currently present on disk for `keep`: `(id, blake3_hash, size)`.
    /// Always reconciles against the filesystem rather than returning stale cached entries.
    pub(crate) fn load_disk_blobs(&self, keep: &[u8; 16]) -> Result<Vec<([u8; 16], [u8; 32], u64)>> {
        let idx = self.load_or_scan_index(keep)?;
        let mut out = Vec::with_capacity(idx.blobs.len());
        for (id_hex, meta) in &idx.blobs {
            let id = decode_hex_exact::<16>(id_hex)?;
            let hash = decode_hex_exact::<32>(&meta.hash)?;
            out.push((id, hash, meta.size));
        }
        out.sort_unstable_by_key(|(id, _, _)| *id);
        Ok(out)
    }

    fn part_path(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> PathBuf {
        self.blobs_dir(keep).join(format!("{}.{}.part", encode_hex(id), encode_hex(hash)))
    }

    fn part_key(id: &[u8; 16], hash: &[u8; 32]) -> String {
        format!("{}.{}", encode_hex(id), encode_hex(hash))
    }

    /// Load or reconcile the per-board blob index against disk.
    fn with_index<T>(&self, keep: &[u8; 16], f: impl FnOnce(&mut BoardBlobsIndex) -> Result<(T, bool)>) -> Result<T> {
        let mut map = self.indices.lock().expect("blob index mutex poisoned");
        if !map.contains_key(keep) {
            let loaded = self.load_or_scan_index(keep)?;
            map.insert(*keep, loaded);
        }
        let idx = map.get_mut(keep).unwrap();
        let (res, dirty) = f(idx)?;
        if dirty {
            self.save_index(keep, idx)?;
        }
        Ok(res)
    }

    fn load_or_scan_index(&self, keep: &[u8; 16]) -> Result<BoardBlobsIndex> {
        let idx_path = self.index_path(keep);
        let mut idx = if idx_path.exists() {
            fs::read(&idx_path)
                .ok()
                .and_then(|raw| serde_json::from_slice::<BoardBlobsIndex>(&raw).ok())
                .unwrap_or_default()
        } else {
            BoardBlobsIndex::default()
        };

        let dir = self.blobs_dir(keep);
        if !dir.exists() {
            idx.blobs.clear();
            idx.parts.clear();
            return Ok(idx);
        }

        let mut on_disk_blobs = HashSet::new();
        let mut on_disk_parts = HashSet::new();
        let mut dirty = false;

        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if !meta.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if let Some(stem) = name.strip_suffix(".part") {
                on_disk_parts.insert(stem.to_owned());
                continue;
            }
            if decode_hex_exact::<16>(&name).is_ok() {
                on_disk_blobs.insert(name.clone());
                let disk_size = meta.len();
                let needs_hash = match idx.blobs.get(&name) {
                    Some(m) => m.size != disk_size || decode_hex_exact::<32>(&m.hash).is_err(),
                    None => true,
                };
                if needs_hash {
                    let actual = hash_file(&entry.path())?;
                    idx.blobs.insert(name, BlobMeta { hash: encode_hex(&actual), size: disk_size });
                    dirty = true;
                }
            }
        }

        let before_b = idx.blobs.len();
        idx.blobs.retain(|k, _| on_disk_blobs.contains(k));
        let before_p = idx.parts.len();
        idx.parts.retain(|k, _| on_disk_parts.contains(k));
        if idx.blobs.len() != before_b || idx.parts.len() != before_p {
            dirty = true;
        }
        if dirty && self.board_dir(keep).exists() {
            let _ = self.save_index(keep, &idx);
        }
        Ok(idx)
    }

    fn save_index(&self, keep: &[u8; 16], idx: &BoardBlobsIndex) -> Result<()> {
        let bytes = serde_json::to_vec(idx)?;
        write_atomic(&self.index_path(keep), &bytes, false)
    }
}

pub(crate) fn hash_file(path: &Path) -> Result<[u8; 32]> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(*hasher.finalize().as_bytes())
}

impl BlobBackend for DiskBlobBackend {
    fn has(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<bool> {
        let key = encode_hex(id);
        self.with_index(keep, |idx| Ok((idx.blobs.contains_key(&key), false)))
    }

    fn size(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<Option<u64>> {
        let key = encode_hex(id);
        self.with_index(keep, |idx| Ok((idx.blobs.get(&key).map(|m| m.size), false)))
    }

    fn hash(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<Option<[u8; 32]>> {
        let key = encode_hex(id);
        self.with_index(keep, |idx| {
            let res = match idx.blobs.get(&key) {
                Some(m) => Some(decode_hex_exact::<32>(&m.hash)?),
                None => None,
            };
            Ok((res, false))
        })
    }

    fn open_read(&self, keep: &[u8; 16], id: &[u8; 16], offset: u64) -> Result<Option<Box<dyn Read + Send>>> {
        let path = self.blob_path(keep, id);
        if !path.exists() {
            return Ok(None);
        }
        let mut f = File::open(&path)?;
        let len = f.metadata()?.len();
        ensure!(offset <= len, "read offset {offset} past blob size {len}");
        f.seek(SeekFrom::Start(offset))?;
        Ok(Some(Box::new(f)))
    }

    fn prepare_part(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32], total: u64) -> Result<u64> {
        let dir = self.blobs_dir(keep);
        fs::create_dir_all(&dir)?;
        let part_path = self.part_path(keep, id, hash);
        let pkey = Self::part_key(id, hash);

        self.with_index(keep, |idx| {
            let prev_total = idx.parts.get(&pkey).copied();
            let offset = if prev_total == Some(total) && part_path.exists() {
                let len = fs::metadata(&part_path)?.len();
                if len <= total {
                    len
                } else {
                    let _ = fs::remove_file(&part_path);
                    0
                }
            } else {
                if part_path.exists() {
                    let _ = fs::remove_file(&part_path);
                }
                0
            };
            let dirty = prev_total != Some(total);
            idx.parts.insert(pkey, total);
            Ok((offset, dirty))
        })
    }

    fn part_size(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<Option<u64>> {
        let part_path = self.part_path(keep, id, hash);
        if !part_path.exists() {
            return Ok(None);
        }
        Ok(Some(fs::metadata(&part_path)?.len()))
    }

    fn open_write(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32], offset: u64) -> Result<Box<dyn Write + Send>> {
        let lock_key = (*keep, *id, *hash);
        {
            let mut active = self.active_writes.lock().expect("active_writes mutex poisoned");
            if !active.insert(lock_key) {
                bail!("upload already in progress for this blob and hash");
            }
        }

        let pkey = Self::part_key(id, hash);
        let max_total = self
            .with_index(keep, |idx| Ok((idx.parts.get(&pkey).copied(), false)))
            .ok()
            .flatten();

        let res = (|| -> Result<File> {
            let dir = self.blobs_dir(keep);
            fs::create_dir_all(&dir)?;
            let path = self.part_path(keep, id, hash);
            let mut f = OpenOptions::new().create(true).write(true).open(&path)?;
            let len = f.metadata()?.len();
            if offset == 0 && len > 0 {
                f.set_len(0)?;
            } else if offset > len {
                bail!("write offset {offset} exceeds partial file length {len}");
            } else if offset < len {
                f.set_len(offset)?;
            }
            f.seek(SeekFrom::Start(offset))?;
            Ok(f)
        })();

        match res {
            Ok(file) => Ok(Box::new(GuardedWriter {
                file,
                written: offset,
                max_total,
                key: lock_key,
                active: Arc::clone(&self.active_writes),
            })),
            Err(e) => {
                if let Ok(mut active) = self.active_writes.lock() {
                    active.remove(&lock_key);
                }
                Err(e)
            }
        }
    }

    fn finish(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<u64> {
        let part_path = self.part_path(keep, id, hash);
        let final_path = self.blob_path(keep, id);
        let pkey = Self::part_key(id, hash);
        let id_hex = encode_hex(id);

        if !part_path.exists() {
            bail!("partial upload missing");
        }

        // Check declared total if recorded, and verify blake3 hash over full file.
        let declared_total = self.with_index(keep, |idx| Ok((idx.parts.get(&pkey).copied(), false)))?;
        let file_len = fs::metadata(&part_path)?.len();
        if let Some(expected) = declared_total {
            if file_len != expected {
                let _ = self.abort_part(keep, id, hash);
                bail!("partial upload size {file_len} does not match declared total {expected}");
            }
        }

        let pre = self.verified.lock().expect("verified mutex poisoned").remove(&(*keep, *id, *hash));
        if pre.is_none() || pre != file_sig(&part_path) {
            let actual_hash = hash_file(&part_path)?;
            if &actual_hash != hash {
                let _ = self.abort_part(keep, id, hash);
                bail!("blob ciphertext hash mismatch");
            }
            // Fsync temp (.part) file before the rename.
            let f = OpenOptions::new().write(true).open(&part_path)?;
            f.sync_all()?;
        }
        fs::rename(&part_path, &final_path)?;

        // Other unfinished uploads of the same id are superseded.
        let prefix = format!("{id_hex}.");
        let siblings: Vec<String> = self.with_index(keep, |idx| {
            Ok((idx.parts.keys().filter(|k| k.starts_with(&prefix) && **k != pkey).cloned().collect(), false))
        })?;
        for k in &siblings {
            let _ = fs::remove_file(self.blobs_dir(keep).join(format!("{k}.part")));
        }
        sync_dir(&self.blobs_dir(keep))?;

        self.with_index(keep, |idx| {
            idx.parts.remove(&pkey);
            for k in &siblings {
                idx.parts.remove(k);
            }
            idx.blobs.insert(id_hex, BlobMeta { hash: encode_hex(hash), size: file_len });
            Ok((file_len, true))
        })
    }

    fn abort_part(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<()> {
        let part_path = self.part_path(keep, id, hash);
        if part_path.exists() {
            let _ = fs::remove_file(&part_path);
        }
        let pkey = Self::part_key(id, hash);
        self.with_index(keep, |idx| {
            let removed = idx.parts.remove(&pkey).is_some();
            Ok(((), removed))
        })
    }

    fn remove(&self, keep: &[u8; 16], id: &[u8; 16]) -> Result<bool> {
        let path = self.blob_path(keep, id);
        let existed = if path.exists() {
            fs::remove_file(&path)?;
            true
        } else {
            false
        };
        let id_hex = encode_hex(id);
        self.with_index(keep, |idx| {
            let removed = idx.blobs.remove(&id_hex).is_some();
            Ok((existed || removed, removed))
        })
    }

    fn remove_all(&self, keep: &[u8; 16]) -> Result<()> {
        let dir = self.blobs_dir(keep);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        let idx_path = self.index_path(keep);
        if idx_path.exists() {
            let _ = fs::remove_file(&idx_path);
        }
        let mut map = self.indices.lock().expect("blob index mutex poisoned");
        map.remove(keep);
        Ok(())
    }

    fn list(&self, keep: &[u8; 16]) -> Result<Vec<([u8; 16], [u8; 8])>> {
        self.with_index(keep, |idx| {
            let mut out = Vec::with_capacity(idx.blobs.len());
            for (id_hex, meta) in &idx.blobs {
                let id = decode_hex_exact::<16>(id_hex)?;
                let full_hash = decode_hex_exact::<32>(&meta.hash)?;
                let mut prefix = [0u8; 8];
                prefix.copy_from_slice(&full_hash[..8]);
                out.push((id, prefix));
            }
            out.sort_unstable_by_key(|(id, _)| *id);
            Ok((out, false))
        })
    }

    fn total_bytes(&self, keep: &[u8; 16]) -> Result<u64> {
        let dir = self.blobs_dir(keep);
        self.with_index(keep, |idx| {
            let committed = idx.blobs.values().fold(0u64, |acc, m| acc.saturating_add(m.size));
            let parts = idx.parts.keys().fold(0u64, |acc, k| {
                let len = fs::metadata(dir.join(format!("{k}.part"))).map(|m| m.len()).unwrap_or(0);
                acc.saturating_add(len)
            });
            Ok((committed.saturating_add(parts), false))
        })
    }

    fn part_count(&self, keep: &[u8; 16]) -> Result<usize> {
        self.with_index(keep, |idx| Ok((idx.parts.len(), false)))
    }

    fn purge_stale_parts(&self, keep: &[u8; 16], older_than_ms: u64) -> Result<usize> {
        let dir = self.blobs_dir(keep);
        let active = self.active_writes.lock().expect("active_writes mutex poisoned").clone();
        self.with_index(keep, |idx| {
            let mut stale = Vec::new();
            for k in idx.parts.keys() {
                let path = dir.join(format!("{k}.part"));
                let busy = active.iter().any(|(kk, id, h)| kk == keep && *k == Self::part_key(id, h));
                let mtime_ms = fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64);
                if !busy && mtime_ms.is_none_or(|t| t < older_than_ms) {
                    let _ = fs::remove_file(&path);
                    stale.push(k.clone());
                }
            }
            for k in &stale {
                idx.parts.remove(k);
            }
            Ok((stale.len(), !stale.is_empty()))
        })
    }

    fn prepare_finish(&self, keep: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<()> {
        let path = self.part_path(keep, id, hash);
        let before = file_sig(&path).context("partial upload missing")?;
        if &hash_file(&path)? != hash {
            bail!("blob ciphertext hash mismatch");
        }
        OpenOptions::new().write(true).open(&path)?.sync_all()?;
        if file_sig(&path) == Some(before) {
            self.verified.lock().expect("verified mutex poisoned").insert((*keep, *id, *hash), before);
        }
        Ok(())
    }

    fn replaces_today(&self, keep: &[u8; 16], id: &[u8; 16], now_ms: u64) -> Result<u32> {
        let day = now_ms / MS_PER_DAY;
        let id_hex = encode_hex(id);
        self.with_index(keep, |idx| {
            let count = match idx.replaces.get(&id_hex) {
                Some(r) if r.day == day => r.count,
                _ => 0,
            };
            Ok((count, false))
        })
    }

    fn record_replace(&self, keep: &[u8; 16], id: &[u8; 16], now_ms: u64) -> Result<u32> {
        let day = now_ms / MS_PER_DAY;
        let id_hex = encode_hex(id);
        self.with_index(keep, |idx| {
            let entry = idx.replaces.entry(id_hex).or_default();
            if entry.day != day {
                entry.day = day;
                entry.count = 1;
            } else {
                entry.count = entry.count.saturating_add(1);
            }
            Ok((entry.count, true))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn part_resume_and_total_mismatch_resets() {
        let dir = tempdir().unwrap();
        let backend = DiskBlobBackend::new(dir.path());
        let keep = [1u8; 16];
        let id = [2u8; 16];
        let data = b"hello encrypted blob world";
        let hash = *blake3::hash(data).as_bytes();

        let off = backend.prepare_part(&keep, &id, &hash, data.len() as u64).unwrap();
        assert_eq!(off, 0);
        {
            let mut w = backend.open_write(&keep, &id, &hash, off).unwrap();
            w.write_all(&data[..10]).unwrap();
        }
        // Same declared total resumes at 10.
        assert_eq!(backend.prepare_part(&keep, &id, &hash, data.len() as u64).unwrap(), 10);
        // Different declared total resets to 0.
        assert_eq!(backend.prepare_part(&keep, &id, &hash, (data.len() + 5) as u64).unwrap(), 0);
        // Upload full with right total and finish.
        assert_eq!(backend.prepare_part(&keep, &id, &hash, data.len() as u64).unwrap(), 0);
        {
            let mut w = backend.open_write(&keep, &id, &hash, 0).unwrap();
            w.write_all(data).unwrap();
        }
        assert_eq!(backend.finish(&keep, &id, &hash).unwrap(), data.len() as u64);
        assert!(backend.has(&keep, &id).unwrap());
        assert_eq!(backend.hash(&keep, &id).unwrap(), Some(hash));

        let mut out = Vec::new();
        backend.open_read(&keep, &id, 6).unwrap().unwrap().read_to_end(&mut out).unwrap();
        assert_eq!(&out, &data[6..]);
    }

    fn put_part(b: &DiskBlobBackend, keep: &[u8; 16], id: &[u8; 16], data: &[u8], declared: u64) -> [u8; 32] {
        let hash = *blake3::hash(data).as_bytes();
        let off = b.prepare_part(keep, id, &hash, declared).unwrap();
        let mut w = b.open_write(keep, id, &hash, off).unwrap();
        w.write_all(data).unwrap();
        hash
    }

    // R1 #3: unfinished uploads count as stored bytes; finishing one id drops its other parts.
    #[test]
    fn parts_are_counted_and_siblings_removed_on_finish() {
        let dir = tempdir().unwrap();
        let b = DiskBlobBackend::new(dir.path());
        let (keep, id) = ([1u8; 16], [2u8; 16]);
        put_part(&b, &keep, &id, b"aaaa", 10); // interrupted at 4 of 10
        let h = put_part(&b, &keep, &id, b"bbbbbb", 6);
        assert_eq!(b.total_bytes(&keep).unwrap(), 10);
        assert_eq!(b.part_count(&keep).unwrap(), 2);

        b.finish(&keep, &id, &h).unwrap();
        assert_eq!(b.total_bytes(&keep).unwrap(), 6);
        assert_eq!(b.part_count(&keep).unwrap(), 0);
        let left: Vec<_> = fs::read_dir(b.blobs_dir(&keep)).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn stale_parts_are_purged() {
        let dir = tempdir().unwrap();
        let b = DiskBlobBackend::new(dir.path());
        let keep = [1u8; 16];
        put_part(&b, &keep, &[2u8; 16], b"half", 10);
        assert_eq!(b.purge_stale_parts(&keep, 0).unwrap(), 0);
        assert_eq!(b.purge_stale_parts(&keep, u64::MAX).unwrap(), 1);
        assert_eq!(b.total_bytes(&keep).unwrap(), 0);
    }

    // R1 #8: the slow hash + fsync runs in prepare_finish (outside the keeper lock); finish
    // then only renames. The unreadable file proves finish does not read it again.
    #[cfg(unix)]
    #[test]
    fn finish_after_prepare_does_not_rehash() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let b = DiskBlobBackend::new(dir.path());
        let (keep, id) = ([1u8; 16], [2u8; 16]);
        let h = put_part(&b, &keep, &id, b"payload", 7);
        b.prepare_finish(&keep, &id, &h).unwrap();
        let part = b.part_path(&keep, &id, &h);
        fs::set_permissions(&part, fs::Permissions::from_mode(0o000)).unwrap();
        let res = b.finish(&keep, &id, &h);
        let final_path = b.blob_path(&keep, &id);
        let _ = fs::set_permissions(&final_path, fs::Permissions::from_mode(0o644));
        let _ = fs::set_permissions(&part, fs::Permissions::from_mode(0o644));
        assert_eq!(res.unwrap(), 7);
        assert!(b.prepare_finish(&keep, &[3u8; 16], &h).is_err());
    }
}
