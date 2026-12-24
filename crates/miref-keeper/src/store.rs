//! On-disk board storage (spec §14.2, §9):
//!
//! ```text
//! <root>/boards/<keep_hex>/
//!     record.bin        current SignedKeep
//!     heads.log         append-only (rev, head, sig) frames for chain walks
//!     snap-<seq>.bin    current snapshot Entry
//!     log-<seq>.bin     append-only entry segments
//!     card.bin          account card (ciphertext) and its revision, one atomic file
//!     meta.json         counters (head_seq, snap_seq, traffic), founder, account, last use
//!     blobs/            managed by BlobBackend
//! ```
//!
//! Appends use one fsync per batch; a torn trailing log entry is ignored and truncated on load.
//! Epoch-raising `Put` commits atomically via staged `.tmp` files and `meta.json` rename.

use crate::limits::{sync_dir, write_atomic};
use anyhow::{Context, Result, ensure};
use ref_keep::entry::{Entry, KIND_COMMENT_UPDATE, KIND_UPDATE};
use ref_keep::record::{Head, SignedKeep};
use ref_keep::wire::{decode, encode};
use ref_keep::{decode_hex_exact, encode_hex};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Roll over to a new log segment once the active one exceeds 8 MiB.
const MAX_SEGMENT_BYTES: u64 = 8 * 1024 * 1024;
/// Hard ceiling for any single framed record in `log-*.bin` or `heads.log`.
const MAX_FRAME_BYTES: usize = 68 * 1024 * 1024;
/// A card list moves `last_signer_open_ms` at most this often per board.
const ACCOUNT_USE_STEP_MS: u64 = 86_400_000;

mod opt_hex16 {
    use super::*;
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(v: &Option<[u8; 16]>, s: S) -> std::result::Result<S::Ok, S::Error> {
        match v {
            Some(id) => s.serialize_some(&encode_hex(id)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<[u8; 16]>, D::Error> {
        let opt = Option::<String>::deserialize(d)?;
        opt.map(|s| decode_hex_exact(&s).map_err(de::Error::custom)).transpose()
    }
}

mod hex32 {
    use super::*;
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&encode_hex(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<[u8; 32], D::Error> {
        let s = String::deserialize(d)?;
        decode_hex_exact(&s).map_err(de::Error::custom)
    }
}

/// Staged file names recorded inside `meta.json` during an atomic epoch-raising re-seal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingReseal {
    pub record_tmp: String,
    pub snap_tmp: String,
    pub snap_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csnap_tmp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csnap_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csnap_covers: Option<u64>,
}

/// Persistent per-board metadata stored in `meta.json` (spec §14.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardMeta {
    pub rev: u64,
    pub epoch: u32,
    pub snap_seq: u64,
    pub head_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap_covers: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csnap_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csnap_covers: Option<u64>,
    #[serde(with = "hex32")]
    pub founder: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_hex16")]
    pub account: Option<[u8; 16]>,
    pub created_ms: u64,
    pub last_use_ms: u64,
    pub last_signer_open_ms: u64,
    #[serde(default)]
    pub off: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_hex16")]
    pub moved: Option<[u8; 16]>,
    #[serde(default)]
    pub traffic_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_reseal: Option<PendingReseal>,
}

impl BoardMeta {
    pub fn snap_covers_eff(&self) -> u64 {
        self.snap_covers.unwrap_or(self.snap_seq)
    }

    pub fn csnap_covers_eff(&self) -> Option<u64> {
        self.csnap_seq.map(|s| self.csnap_covers.unwrap_or(s))
    }
}

#[derive(Serialize, Deserialize)]
struct LogFrame {
    seq: u64,
    entry: Entry,
}

/// `card.bin`: the revision and the bytes change together, so a crash never separates them.
#[derive(Serialize, Deserialize)]
struct CardFile {
    rev: u64,
    /// Empty once deleted; the revision stays.
    card: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct HeadFrame {
    rev: u64,
    head: Vec<u8>,
    #[serde(with = "bytes64")]
    sig: [u8; 64],
}

mod bytes64 {
    use serde::{Deserializer, Serializer, de, ser::SerializeTuple};
    use std::fmt;

    pub fn serialize<S: Serializer>(v: &[u8; 64], s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut tup = s.serialize_tuple(64)?;
        for b in v {
            tup.serialize_element(b)?;
        }
        tup.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<[u8; 64], D::Error> {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = [u8; 64];
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("64 bytes")
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<[u8; 64], A::Error> {
                let mut out = [0u8; 64];
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = seq.next_element()?.ok_or_else(|| de::Error::invalid_length(i, &self))?;
                }
                Ok(out)
            }
        }
        d.deserialize_tuple(64, Visitor)
    }
}

/// One board's on-disk storage folder (`<root>/boards/<keep_hex>/`).
pub struct BoardStore {
    dir: PathBuf,
    meta: BoardMeta,
    log_bytes: u64,
    active_segment: Option<(PathBuf, u64)>,
    /// Revision in `card.bin` (0 without one).
    card_rev: u64,
    /// Counters (use, traffic, head_seq) changed in memory but not yet in `meta.json`.
    dirty: bool,
}

impl BoardStore {
    pub fn board_dir(root: &Path, keep_id: &[u8; 16]) -> PathBuf {
        root.join("boards").join(encode_hex(keep_id))
    }

    /// List all initialized keep ids found under `<root>/boards/`.
    pub fn list_keep_ids(root: &Path) -> Result<Vec<[u8; 16]>> {
        let boards_dir = root.join("boards");
        if !boards_dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&boards_dir)? {
            let entry = entry?;
            if !entry.metadata()?.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Ok(keep_id) = decode_hex_exact::<16>(&name) else {
                continue;
            };
            // Only treat a folder as initialized once meta.json and record.bin exist
            // (a half-removed folder must not stop the keeper from starting).
            if entry.path().join("meta.json").exists() && entry.path().join("record.bin").exists() {
                out.push(keep_id);
            }
        }
        out.sort_unstable();
        Ok(out)
    }

    /// Create a newly founded board on disk (rev 1 + initial snapshot at seq 0).
    pub fn create(
        root: &Path,
        keep_id: &[u8; 16],
        record: &SignedKeep,
        head: &Head,
        snapshot: &Entry,
        now_ms: u64,
    ) -> Result<Self> {
        Self::create_with_account(root, keep_id, record, head, snapshot, None, now_ms)
    }

    /// Create a newly founded board on disk with an optional bound account hash.
    pub fn create_with_account(
        root: &Path,
        keep_id: &[u8; 16],
        record: &SignedKeep,
        head: &Head,
        snapshot: &Entry,
        account: Option<[u8; 16]>,
        now_ms: u64,
    ) -> Result<Self> {
        Self::create_with_account_and_comments(root, keep_id, record, head, snapshot, None, account, now_ms)
    }

    /// Create a newly founded board on disk with an optional comments snapshot (at seq 1) and account hash.
    pub fn create_with_account_and_comments(
        root: &Path,
        keep_id: &[u8; 16],
        record: &SignedKeep,
        head: &Head,
        snapshot: &Entry,
        comment_snapshot: Option<&Entry>,
        account: Option<[u8; 16]>,
        now_ms: u64,
    ) -> Result<Self> {
        let dir = Self::board_dir(root, keep_id);
        fs::create_dir_all(&dir)?;

        write_atomic(&dir.join("record.bin"), &encode(record)?, true)?;
        write_atomic(&dir.join("snap-0.bin"), &encode(snapshot)?, true)?;
        let (csnap_seq, csnap_covers, head_seq) = if let Some(csnap) = comment_snapshot {
            write_atomic(&dir.join("csnap-1.bin"), &encode(csnap)?, true)?;
            (Some(1), Some(csnap.covers), 1)
        } else {
            (None, None, 0)
        };

        // Write heads.log with rev 1.
        let heads_path = dir.join("heads.log");
        {
            let mut f = File::create(&heads_path)?;
            write_framed(&mut f, &HeadFrame { rev: head.rev, head: record.head.clone(), sig: record.sig })?;
            f.sync_all()?;
        }

        let meta = BoardMeta {
            rev: head.rev,
            epoch: head.epoch,
            snap_seq: 0,
            head_seq,
            snap_covers: Some(snapshot.covers),
            csnap_seq,
            csnap_covers,
            founder: head.founder,
            account,
            created_ms: now_ms,
            last_use_ms: now_ms,
            last_signer_open_ms: now_ms,
            off: false,
            off_at_ms: None,
            moved: None,
            traffic_bytes: 0,
            pending_reseal: None,
        };
        write_atomic(&dir.join("meta.json"), &serde_json::to_vec_pretty(&meta)?, true)?;

        Ok(Self { dir, meta, log_bytes: 0, active_segment: None, card_rev: 0, dirty: false })
    }

    /// Open an existing board folder, completing any interrupted re-seal and
    /// ignoring/truncating any torn trailing log entry.
    pub fn open(root: &Path, keep_id: &[u8; 16]) -> Result<(Self, SignedKeep)> {
        let dir = Self::board_dir(root, keep_id);
        let meta_raw = fs::read(dir.join("meta.json"))
            .with_context(|| format!("reading meta.json for {}", encode_hex(keep_id)))?;
        let meta: BoardMeta = serde_json::from_slice(&meta_raw)?;

        let mut store = Self { dir, meta, log_bytes: 0, active_segment: None, card_rev: 0, dirty: false };

        // Finish any re-seal that crossed its atomic meta.json commit point before a crash.
        if store.meta.pending_reseal.is_some() {
            store.finish_pending_reseal()?;
        }

        // Remove any uncommitted temporary files left from crashes before commit.
        store.cleanup_tmp_files()?;

        let rec_raw = fs::read(store.dir.join("record.bin"))?;
        let record: SignedKeep = decode(&rec_raw)?;

        // A same-epoch or `off` commit writes record.bin before meta.json: if we crashed
        // in between, the newer record wins and meta.json catches up.
        store.reconcile_with_record(&record)?;

        // Reconcile heads.log (truncate torn tail or rev > committed rev).
        store.recover_heads_log(store.meta.rev)?;

        if store.meta.off {
            store.remove_all_snapshots()?;
            store.remove_all_logs()?;
            store.remove_card()?;
            store.log_bytes = 0;
        } else {
            store.card_rev = store.read_card()?.0;
            // Remove any obsolete snap-*.bin / csnap-*.bin files that do not match current seqs.
            store.cleanup_stale_snapshots(store.meta.snap_seq)?;
            store.cleanup_stale_csnapshots(store.meta.csnap_seq)?;
            // Scan log segments, truncating torn tails and dropping entries covered by snapshots.
            store.recover_logs()?;
        }

        Ok((store, record))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn meta(&self) -> &BoardMeta {
        &self.meta
    }

    pub fn log_bytes(&self) -> u64 {
        self.log_bytes
    }

    /// Bind a board without an account (founded in closed test) to `account`, durably.
    pub fn set_account(&mut self, account: [u8; 16]) -> Result<()> {
        if self.meta.account.is_some() {
            return Ok(());
        }
        self.meta.account = Some(account);
        self.save_meta()
    }

    /// Note a use in memory; written by the next [`Self::flush_meta`] or durable commit.
    pub fn update_use(&mut self, now_ms: u64, is_signer: bool) {
        self.meta.last_use_ms = now_ms;
        if is_signer {
            self.meta.last_signer_open_ms = now_ms;
        }
        self.dirty = true;
    }

    /// Count a card list of the bound account as use, so the idle clean-up keeps the board. In memory, at most
    /// once a day; written by the next [`Self::flush_meta`] or durable commit.
    pub fn note_account_use(&mut self, now_ms: u64) {
        if now_ms.saturating_sub(self.meta.last_signer_open_ms) >= ACCOUNT_USE_STEP_MS {
            self.meta.last_signer_open_ms = now_ms;
            self.dirty = true;
        }
    }

    /// Revision of the stored card (0 when none was ever stored).
    pub fn card_rev(&self) -> u64 {
        self.card_rev
    }

    fn card_path(&self) -> PathBuf {
        self.dir.join("card.bin")
    }

    /// The stored card and its revision: `(0, empty)` without one. An unreadable file counts as none, so the
    /// account's devices can write it again.
    pub fn read_card(&self) -> Result<(u64, Vec<u8>)> {
        let raw = match fs::read(self.card_path()) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, Vec::new())),
            Err(e) => return Err(e.into()),
        };
        Ok(decode::<CardFile>(&raw).map_or((0, Vec::new()), |f| (f.rev, f.card)))
    }

    /// Store `card` (empty: deleted) with its revision, atomically and fsynced.
    pub fn write_card(&mut self, rev: u64, card: Vec<u8>) -> Result<()> {
        // Never recreate a folder removed by `miref-keeper rm`.
        ensure!(self.exists_on_disk(), "board folder {} was removed", self.dir.display());
        write_atomic(&self.card_path(), &encode(&CardFile { rev, card })?, true)?;
        self.card_rev = rev;
        Ok(())
    }

    fn remove_card(&mut self) -> Result<()> {
        self.card_rev = 0;
        match fs::remove_file(self.card_path()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Count sent bytes in memory; written by the next [`Self::flush_meta`] or durable commit.
    pub fn add_board_traffic(&mut self, bytes: u64) {
        self.meta.traffic_bytes = self.meta.traffic_bytes.saturating_add(bytes);
        self.dirty = true;
    }

    /// Write in-memory counters to `meta.json` (fsynced) if anything changed.
    pub fn flush_meta(&mut self) -> Result<()> {
        if self.dirty {
            self.save_meta()?;
        }
        Ok(())
    }

    /// Size of `heads.log` on disk.
    pub fn heads_log_bytes(&self) -> u64 {
        fs::metadata(self.dir.join("heads.log")).map(|m| m.len()).unwrap_or(0)
    }

    /// True while the board folder still holds its record (false after `miref-keeper rm`).
    pub fn exists_on_disk(&self) -> bool {
        self.dir.join("record.bin").exists()
    }

    /// Append a batch of `(seq, Entry)` items to the active log segment with one fsync.
    pub fn append_batch(&mut self, entries: &[(u64, Entry)], now_ms: u64) -> Result<u64> {
        if entries.is_empty() {
            return Ok(self.log_bytes);
        }
        let first_seq = entries[0].0;
        let last_seq = entries[entries.len() - 1].0;
        ensure!(last_seq > self.meta.head_seq, "append seq must advance head_seq");

        let need_new_seg = match &self.active_segment {
            None => true,
            Some((_, size)) => *size >= MAX_SEGMENT_BYTES,
        };
        let seg_path = if need_new_seg {
            let p = self.dir.join(format!("log-{first_seq}.bin"));
            self.active_segment = Some((p.clone(), 0));
            p
        } else {
            self.active_segment.as_ref().unwrap().0.clone()
        };

        let mut file = OpenOptions::new().create(true).append(true).open(&seg_path)?;
        let mut added = 0u64;
        for (seq, entry) in entries {
            let n = write_framed(&mut file, &LogFrame { seq: *seq, entry: entry.clone() })?;
            added = added.saturating_add(n);
        }
        file.sync_all()?;

        if let Some((_, size)) = &mut self.active_segment {
            *size = size.saturating_add(added);
        }
        self.log_bytes = self.log_bytes.saturating_add(added);
        self.meta.head_seq = last_seq;
        self.meta.last_use_ms = now_ms;
        // No meta.json write here: the log is fsynced and open() recovers
        // head_seq = max(meta.head_seq, max_log_seq).
        self.dirty = true;
        Ok(self.log_bytes)
    }

    /// True if any log entry at `target_seq` has a kind other than `pruned_kind` (so it survives compaction).
    fn has_log_entry_of_other_kind(&self, target_seq: u64, pruned_kind: u8) -> Result<bool> {
        for (_, path) in self.list_log_segments()? {
            let (frames, _) = read_framed_vec::<LogFrame>(&path)?;
            if frames.iter().any(|f| f.seq == target_seq && f.entry.kind != pruned_kind) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Replace the board snapshot covering kind-0 entries up to `covers` and prune only kind-0 entries <= `covers`.
    /// Assigns `head_seq + 1` if `covers` collides with `csnap_seq` or a surviving kind-2 log entry.
    /// Returns `(assigned_snap_seq, new_log_bytes)`.
    pub fn compact(&mut self, covers: u64, snapshot: &Entry, now_ms: u64) -> Result<(u64, u64)> {
        ensure!(
            covers >= self.meta.snap_seq && covers <= self.meta.head_seq,
            "covers {covers} out of bounds [{}, {}]",
            self.meta.snap_seq,
            self.meta.head_seq
        );
        let collides = self.meta.csnap_seq == Some(covers)
            || self.has_log_entry_of_other_kind(covers, KIND_UPDATE)?;
        let new_snap_seq = if collides { self.meta.head_seq.saturating_add(1) } else { covers };
        let old_snap_seq = self.meta.snap_seq;

        // 1. Write new snapshot atomically.
        write_atomic(&self.snap_path(new_snap_seq), &encode(snapshot)?, true)?;

        // 2. Commit new snap_seq (and bumped head_seq on collision) in meta.json.
        self.meta.snap_seq = new_snap_seq;
        self.meta.snap_covers = Some(covers);
        self.meta.head_seq = self.meta.head_seq.max(new_snap_seq);
        self.meta.last_use_ms = now_ms;
        self.save_meta()?;

        // 3. Delete old snapshot if its seq differed.
        if old_snap_seq != new_snap_seq {
            let old_path = self.snap_path(old_snap_seq);
            if old_path.exists() {
                let _ = fs::remove_file(&old_path);
            }
        }

        // 4. Prune only kind-0 log entries <= covers while keeping kind-2 entries and kind-0 > covers.
        self.prune_logs_by_kind(covers, KIND_UPDATE)?;
        Ok((new_snap_seq, self.log_bytes))
    }

    /// Replace the comments snapshot covering kind-2 entries up to `covers` and prune only kind-2 entries <= `covers`.
    /// Leaves `meta.snap_seq` untouched; assigns `head_seq + 1` if `covers` collides with `snap_seq` or a surviving kind-0 entry.
    /// Returns `(assigned_csnap_seq, new_log_bytes)`.
    pub fn compact_comments(&mut self, covers: u64, snapshot: &Entry, now_ms: u64) -> Result<(u64, u64)> {
        let min_covers = self.meta.csnap_seq.unwrap_or(0);
        ensure!(
            covers >= min_covers && covers <= self.meta.head_seq,
            "comment covers {covers} out of bounds [{min_covers}, {}]",
            self.meta.head_seq
        );
        let collides = covers == self.meta.snap_seq
            || self.has_log_entry_of_other_kind(covers, KIND_COMMENT_UPDATE)?;
        let new_csnap_seq = if collides { self.meta.head_seq.saturating_add(1) } else { covers };
        let old_csnap_seq = self.meta.csnap_seq;

        // 1. Write new comments snapshot atomically.
        write_atomic(&self.csnap_path(new_csnap_seq), &encode(snapshot)?, true)?;

        // 2. Commit new csnap_seq (and bumped head_seq on collision) in meta.json.
        self.meta.csnap_seq = Some(new_csnap_seq);
        self.meta.csnap_covers = Some(covers);
        self.meta.head_seq = self.meta.head_seq.max(new_csnap_seq);
        self.meta.last_use_ms = now_ms;
        self.save_meta()?;

        // 3. Delete old comments snapshot if its seq differed.
        if let Some(old) = old_csnap_seq {
            if old != new_csnap_seq {
                let old_path = self.csnap_path(old);
                if old_path.exists() {
                    let _ = fs::remove_file(&old_path);
                }
            }
        }

        // 4. Prune only kind-2 log entries <= covers while keeping kind-0 entries and kind-2 > covers.
        self.prune_logs_by_kind(covers, KIND_COMMENT_UPDATE)?;
        Ok((new_csnap_seq, self.log_bytes))
    }

    /// Commit a same-epoch keep record update (no snapshot change, log stays).
    pub fn commit_same_epoch_record(&mut self, record: &SignedKeep, head: &Head, now_ms: u64) -> Result<()> {
        self.append_head(head.rev, &record.head, record.sig)?;
        write_atomic(&self.dir.join("record.bin"), &encode(record)?, true)?;
        self.meta.rev = head.rev;
        self.meta.last_use_ms = now_ms;
        self.save_meta()
    }

    /// Minimum `covers` required on a replacement `comment_snapshot` during an epoch reseal.
    /// Returns `None` only when the board has neither a comments snapshot nor any comment updates.
    pub fn comment_reseal_min_covers(&self) -> Result<Option<u64>> {
        let mut max_comment_log: Option<u64> = None;
        for (_, path) in self.list_log_segments()? {
            let (frames, _) = read_framed_vec::<LogFrame>(&path)?;
            for f in frames {
                if f.entry.kind == KIND_COMMENT_UPDATE {
                    max_comment_log = Some(max_comment_log.map_or(f.seq, |m| m.max(f.seq)));
                }
            }
        }
        let snap_covers = self.meta.csnap_covers_eff();
        match (snap_covers, max_comment_log) {
            (None, None) => Ok(None),
            (a, b) => Ok(Some(a.unwrap_or(0).max(b.unwrap_or(0)))),
        }
    }

    /// Atomically commit an epoch-raising `Put` or `PutV2` (spec §9 step 5).
    ///
    /// When `comment_snapshot` is present, writes `snap` at `S` and `csnap` at `S + 1` with `head_seq = S + 1`.
    /// A crash before `meta.json` rename leaves the old state intact; a crash after it
    /// is completed deterministically by `finish_pending_reseal` on next open.
    pub fn commit_reseal(
        &mut self,
        record: &SignedKeep,
        head: &Head,
        snapshot: &Entry,
        comment_snapshot: Option<&Entry>,
        now_ms: u64,
    ) -> Result<()> {
        if let Some(min_covers) = self.comment_reseal_min_covers()? {
            let csnap = comment_snapshot
                .context("epoch reseal must include a replacement comment_snapshot once comments exist")?;
            ensure!(
                csnap.covers >= min_covers,
                "comment snapshot covers {} below accepted comment seq {}",
                csnap.covers,
                min_covers
            );
        }
        let new_snap_seq = self.meta.head_seq;
        let record_tmp = format!("record.e{}.tmp", head.epoch);
        let snap_tmp = format!("snap-{new_snap_seq}.e{}.tmp", head.epoch);

        // 1. Write and fsync staged files without touching live record/snapshot/logs.
        write_file_fsync(&self.dir.join(&record_tmp), &encode(record)?)?;
        write_file_fsync(&self.dir.join(&snap_tmp), &encode(snapshot)?)?;
        let (csnap_tmp, new_csnap_seq, new_head_seq) = if let Some(csnap) = comment_snapshot {
            let cs_seq = new_snap_seq.saturating_add(1);
            let tmp = format!("csnap-{cs_seq}.e{}.tmp", head.epoch);
            write_file_fsync(&self.dir.join(&tmp), &encode(csnap)?)?;
            (Some(tmp), Some(cs_seq), cs_seq)
        } else {
            (None, None, new_snap_seq)
        };
        self.append_head(head.rev, &record.head, record.sig)?;

        // 2. Atomic commit point: write meta.json with pending_reseal marker.
        self.meta.rev = head.rev;
        self.meta.epoch = head.epoch;
        self.meta.snap_seq = new_snap_seq;
        self.meta.snap_covers = Some(new_snap_seq);
        self.meta.csnap_seq = new_csnap_seq;
        self.meta.csnap_covers = new_csnap_seq;
        self.meta.head_seq = new_head_seq;
        self.meta.last_use_ms = now_ms;
        self.meta.pending_reseal = Some(PendingReseal {
            record_tmp,
            snap_tmp,
            snap_seq: new_snap_seq,
            csnap_tmp,
            csnap_seq: new_csnap_seq,
            csnap_covers: new_csnap_seq,
        });
        self.save_meta()?;

        // 3. Complete the file swaps and delete all old-epoch logs and snapshots.
        self.finish_pending_reseal()
    }

    fn finish_pending_reseal(&mut self) -> Result<()> {
        let Some(pending) = self.meta.pending_reseal.clone() else {
            return Ok(());
        };

        let rec_tmp_path = self.dir.join(&pending.record_tmp);
        if rec_tmp_path.exists() {
            fs::rename(&rec_tmp_path, self.dir.join("record.bin"))?;
        }

        // Delete every log segment of the old epoch.
        self.remove_all_logs()?;
        self.log_bytes = 0;
        self.active_segment = None;

        // Move the new snapshot in first, then drop the old ones, so there is always
        // a snapshot file on disk. Replay is idempotent.
        let snap_tmp_path = self.dir.join(&pending.snap_tmp);
        if snap_tmp_path.exists() {
            fs::rename(&snap_tmp_path, self.snap_path(pending.snap_seq))?;
        }
        self.cleanup_stale_snapshots(pending.snap_seq)?;

        if let (Some(ctmp), Some(cseq)) = (&pending.csnap_tmp, pending.csnap_seq) {
            let csnap_tmp_path = self.dir.join(ctmp);
            if csnap_tmp_path.exists() {
                fs::rename(&csnap_tmp_path, self.csnap_path(cseq))?;
            }
        }
        self.cleanup_stale_csnapshots(pending.csnap_seq)?;

        sync_dir(&self.dir)?;
        self.meta.pending_reseal = None;
        self.save_meta()
    }

    /// Commit an `off` record: delete snapshot, logs and card, keep record and heads.log.
    pub fn commit_off(&mut self, record: &SignedKeep, head: &Head, now_ms: u64) -> Result<()> {
        self.append_head(head.rev, &record.head, record.sig)?;
        write_atomic(&self.dir.join("record.bin"), &encode(record)?, true)?;
        self.meta.rev = head.rev;
        self.meta.epoch = head.epoch;
        self.meta.snap_covers = None;
        self.meta.csnap_seq = None;
        self.meta.csnap_covers = None;
        self.meta.off = true;
        self.meta.off_at_ms = Some(now_ms);
        self.meta.moved = head.moved;
        self.meta.last_use_ms = now_ms;
        self.save_meta()?;

        self.remove_all_snapshots()?;
        self.remove_all_logs()?;
        self.remove_card()?;
        self.log_bytes = 0;
        self.active_segment = None;
        sync_dir(&self.dir)
    }

    /// Read the current snapshot entry, if present.
    pub fn read_snapshot(&self) -> Result<Option<Entry>> {
        if self.meta.off {
            return Ok(None);
        }
        let path = self.snap_path(self.meta.snap_seq);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read(&path)?;
        Ok(Some(decode(&raw)?))
    }

    /// Read the current comments snapshot entry, if present.
    pub fn read_comment_snapshot(&self) -> Result<Option<Entry>> {
        if self.meta.off {
            return Ok(None);
        }
        let Some(seq) = self.meta.csnap_seq else {
            return Ok(None);
        };
        let path = self.csnap_path(seq);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read(&path)?;
        Ok(Some(decode(&raw)?))
    }

    /// Read all log entries with `seq > after`, in ascending `seq` order.
    pub fn read_entries_after(&self, after: u64) -> Result<Vec<(u64, Entry)>> {
        if self.meta.off || after >= self.meta.head_seq {
            return Ok(Vec::new());
        }
        let segs = self.list_log_segments()?;
        let mut out = Vec::new();
        for (i, (_, path)) in segs.iter().enumerate() {
            // A segment holds seqs below the next segment's start: skip it when all are <= after.
            if segs.get(i + 1).is_some_and(|(next_start, _)| *next_start <= after.saturating_add(1)) {
                continue;
            }
            let (frames, _) = read_framed_vec::<LogFrame>(path)?;
            for f in frames {
                if f.seq > after {
                    out.push((f.seq, f.entry));
                }
            }
        }
        out.sort_by_key(|(seq, _)| *seq);
        Ok(out)
    }

    /// Read all `(head, sig)` pairs in `heads.log` with `rev >= from_rev`.
    pub fn read_heads_from(&self, from_rev: u64) -> Result<Vec<(Vec<u8>, [u8; 64])>> {
        let path = self.dir.join("heads.log");
        if !path.exists() {
            return Ok(Vec::new());
        }
        let (frames, _) = read_framed_vec::<HeadFrame>(&path)?;
        Ok(frames
            .into_iter()
            .filter(|f| f.rev >= from_rev)
            .map(|f| (f.head, f.sig))
            .collect())
    }

    /// Total bytes occupied by document files (record, heads, snapshot, logs, meta) in this board folder.
    pub fn doc_disk_bytes(&self) -> u64 {
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut total = 0u64;
        for entry in rd.flatten() {
            if let Ok(m) = entry.metadata() {
                if m.is_file() {
                    total = total.saturating_add(m.len());
                }
            }
        }
        total
    }

    fn snap_path(&self, seq: u64) -> PathBuf {
        self.dir.join(format!("snap-{seq}.bin"))
    }

    fn csnap_path(&self, seq: u64) -> PathBuf {
        self.dir.join(format!("csnap-{seq}.bin"))
    }

    /// Always fsynced: a non-durable rename over meta.json could leave it empty after power loss.
    fn save_meta(&mut self) -> Result<()> {
        // Never recreate a folder removed by `miref-keeper rm`.
        ensure!(self.exists_on_disk(), "board folder {} was removed", self.dir.display());
        let bytes = serde_json::to_vec_pretty(&self.meta)?;
        write_atomic(&self.dir.join("meta.json"), &bytes, true)?;
        self.dirty = false;
        Ok(())
    }

    fn reconcile_with_record(&mut self, record: &SignedKeep) -> Result<()> {
        if self.meta.pending_reseal.is_some() {
            return Ok(());
        }
        let Ok((head, _)) = ref_keep::record::verify(record) else {
            return Ok(());
        };
        if head.rev <= self.meta.rev {
            return Ok(());
        }
        self.meta.rev = head.rev;
        self.meta.epoch = head.epoch;
        if head.off && !self.meta.off {
            self.meta.off = true;
            self.meta.off_at_ms = Some(self.meta.last_use_ms);
            self.meta.moved = head.moved;
        }
        self.save_meta()
    }

    fn append_head(&self, rev: u64, head: &[u8], sig: [u8; 64]) -> Result<()> {
        let path = self.dir.join("heads.log");
        let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
        write_framed(&mut f, &HeadFrame { rev, head: head.to_vec(), sig })?;
        f.sync_all()?;
        Ok(())
    }

    fn list_log_segments(&self) -> Result<Vec<(u64, PathBuf)>> {
        let mut segs = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if let Some(rest) = name.strip_prefix("log-").and_then(|s| s.strip_suffix(".bin")) {
                if let Ok(start_seq) = rest.parse::<u64>() {
                    segs.push((start_seq, entry.path()));
                }
            }
        }
        segs.sort_by_key(|(s, _)| *s);
        Ok(segs)
    }

    fn remove_all_logs(&self) -> Result<()> {
        for (_, path) in self.list_log_segments()? {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    fn remove_all_snapshots(&self) -> Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if (name.starts_with("snap-") || name.starts_with("csnap-")) && name.ends_with(".bin") {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    fn cleanup_stale_snapshots(&self, keep_seq: u64) -> Result<()> {
        let keep_name = format!("snap-{keep_seq}.bin");
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.starts_with("snap-") && name.ends_with(".bin") && name != keep_name {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    fn cleanup_stale_csnapshots(&self, keep_seq: Option<u64>) -> Result<()> {
        let keep_name = keep_seq.map(|s| format!("csnap-{s}.bin"));
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.starts_with("csnap-") && name.ends_with(".bin") && keep_name.as_deref() != Some(name.as_str()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    fn cleanup_tmp_files(&self) -> Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.ends_with(".tmp") {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    fn recover_heads_log(&self, committed_rev: u64) -> Result<()> {
        let path = self.dir.join("heads.log");
        if !path.exists() {
            return Ok(());
        }
        let (frames, valid_len) = read_framed_vec::<HeadFrame>(&path)?;
        let file_len = fs::metadata(&path)?.len();
        let has_extra = frames.iter().any(|f| f.rev > committed_rev);
        if has_extra {
            let mut seen = std::collections::HashSet::new();
            let tmp = self.dir.join("heads.log.tmp");
            {
                let mut f = File::create(&tmp)?;
                for fr in frames {
                    if fr.rev <= committed_rev && seen.insert(fr.rev) {
                        write_framed(&mut f, &fr)?;
                    }
                }
                f.sync_all()?;
            }
            fs::rename(&tmp, &path)?;
            sync_dir(&self.dir)?;
        } else if valid_len < file_len {
            let f = OpenOptions::new().write(true).open(&path)?;
            f.set_len(valid_len)?;
            f.sync_all()?;
        }
        Ok(())
    }

    fn recover_logs(&mut self) -> Result<()> {
        let segs = self.list_log_segments()?;
        let mut total_bytes = 0u64;
        let mut max_seq = self
            .meta
            .head_seq
            .max(self.meta.snap_seq)
            .max(self.meta.csnap_seq.unwrap_or(0));
        let mut last_seg: Option<(PathBuf, u64)> = None;
        let board_covered = self.meta.snap_covers_eff();
        let comment_covered = self.meta.csnap_covers_eff();
        let mut needs_board_prune = false;
        let mut needs_comment_prune = false;

        for (_, path) in segs {
            let file_len = fs::metadata(&path)?.len();
            let (frames, valid_len) = read_framed_vec::<LogFrame>(&path)?;
            if valid_len < file_len {
                let f = OpenOptions::new().write(true).open(&path)?;
                f.set_len(valid_len)?;
                f.sync_all()?;
            }
            if frames.is_empty() {
                let _ = fs::remove_file(&path);
                continue;
            }
            for fr in &frames {
                if fr.seq > max_seq {
                    max_seq = fr.seq;
                }
                if fr.entry.kind == KIND_UPDATE && fr.seq <= board_covered {
                    needs_board_prune = true;
                }
                if fr.entry.kind == KIND_COMMENT_UPDATE && comment_covered.is_some_and(|c| fr.seq <= c) {
                    needs_comment_prune = true;
                }
            }
            total_bytes = total_bytes.saturating_add(valid_len);
            last_seg = Some((path, valid_len));
        }

        self.meta.head_seq = max_seq;
        self.log_bytes = total_bytes;
        self.active_segment = last_seg;

        if needs_board_prune {
            self.prune_logs_by_kind(board_covered, KIND_UPDATE)?;
        }
        if needs_comment_prune {
            if let Some(c) = comment_covered {
                self.prune_logs_by_kind(c, KIND_COMMENT_UPDATE)?;
            }
        }
        Ok(())
    }

    fn prune_logs_by_kind(&mut self, covers: u64, kind: u8) -> Result<()> {
        let segs = self.list_log_segments()?;
        let mut new_total = 0u64;
        let mut new_last: Option<(PathBuf, u64)> = None;

        for (_, path) in segs {
            let (frames, valid_len) = read_framed_vec::<LogFrame>(&path)?;
            let dropped = |f: &LogFrame| f.entry.kind == kind && f.seq <= covers;
            if frames.is_empty() || frames.iter().all(dropped) {
                let _ = fs::remove_file(&path);
                continue;
            }
            if !frames.iter().any(dropped) {
                new_total = new_total.saturating_add(valid_len);
                new_last = Some((path, valid_len));
                continue;
            }
            // Boundary segment: rewrite surviving entries to a fresh segment.
            let survivors: Vec<LogFrame> = frames.into_iter().filter(|f| !dropped(f)).collect();
            let first_seq = survivors[0].seq;
            let new_path = self.dir.join(format!("log-{first_seq}.bin"));
            let tmp_path = self.dir.join(format!("log-{first_seq}.bin.tmp"));
            let mut written = 0u64;
            {
                let mut f = File::create(&tmp_path)?;
                for fr in &survivors {
                    written = written.saturating_add(write_framed(&mut f, fr)?);
                }
                f.sync_all()?;
            }
            fs::rename(&tmp_path, &new_path)?;
            if new_path != path {
                let _ = fs::remove_file(&path);
            }
            new_total = new_total.saturating_add(written);
            new_last = Some((new_path, written));
        }

        sync_dir(&self.dir)?;
        self.log_bytes = new_total;
        self.active_segment = new_last;
        Ok(())
    }
}

fn write_file_fsync(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

/// Write one length-prefixed + blake3-checksummed postcard frame. Returns total bytes written.
fn write_framed<T: Serialize>(w: &mut File, item: &T) -> Result<u64> {
    let payload = encode(item)?;
    ensure!(payload.len() <= MAX_FRAME_BYTES, "frame exceeds max size");
    let len = payload.len() as u32;
    let csum = blake3::hash(&payload);
    w.write_all(&len.to_be_bytes())?;
    w.write_all(&payload)?;
    w.write_all(&csum.as_bytes()[..4])?;
    Ok(4 + payload.len() as u64 + 4)
}

/// Read all valid frames from `path`, stopping cleanly at EOF or any torn/corrupt tail.
/// Returns `(frames, valid_byte_offset)`.
fn read_framed_vec<T: serde::de::DeserializeOwned>(path: &Path) -> Result<(Vec<T>, u64)> {
    let mut f = File::open(path)?;
    let file_len = f.metadata()?.len();
    let mut out = Vec::new();
    let mut offset = 0u64;

    while offset < file_len {
        if file_len - offset < 4 {
            break;
        }
        f.seek(SeekFrom::Start(offset))?;
        let mut len_buf = [0u8; 4];
        if f.read_exact(&mut len_buf).is_err() {
            break;
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > MAX_FRAME_BYTES {
            break;
        }
        let frame_total = 4u64.saturating_add(len as u64).saturating_add(4);
        if file_len - offset < frame_total {
            break;
        }
        let mut payload = vec![0u8; len];
        let mut csum = [0u8; 4];
        if f.read_exact(&mut payload).is_err() || f.read_exact(&mut csum).is_err() {
            break;
        }
        if blake3::hash(&payload).as_bytes()[..4] != csum {
            break;
        }
        let Ok(item) = decode::<T>(&payload) else {
            break;
        };
        out.push(item);
        offset += frame_total;
    }

    Ok((out, offset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use ref_keep::entry::{KIND_COMMENT_SNAPSHOT, KIND_COMMENT_UPDATE, KIND_SNAPSHOT, KIND_UPDATE, Payload, seal_entry};
    use ref_keep::keys::{keep_id, keep_salt, seal};
    use ref_keep::record::{Acl, KeeperAddr, NodeEntry, sign};
    use tempfile::tempdir;

    fn test_rec(
        founder: &SigningKey,
        rev: u64,
        epoch: u32,
        bck: &[u8; 32],
    ) -> ([u8; 16], Head, SignedKeep) {
        let salt = keep_salt("crash-board");
        let fpk = founder.verifying_key().to_bytes();
        let kid = keep_id(&salt, &fpk);
        let head = Head {
            v: 1,
            keep_id: kid,
            salt,
            founder: fpk,
            rev,
            access_rev: rev,
            epoch,
            signer: fpk,
            signers: vec![fpk],
            owners: vec![fpk],
            keeper: KeeperAddr { node: [1u8; 32], relay: "https://r.example".into() },
            acl_hash: [0u8; 32],
            off: false,
            moved: None, deleted: false,
        };
        let acl = Acl {
            nodes: vec![NodeEntry { key: fpk, write: true, comment: false, expires_ms: None, wrap: seal(&fpk, &kid, epoch, bck).unwrap() }],
            links: vec![],
            prev_keys: vec![],
            seal_vv: vec![],
            account: None,
        };
        let signed = sign(&head, &acl, founder).unwrap();
        (kid, head, signed)
    }

    #[test]
    fn reseal_crash_before_and_after_commit_is_atomic() {
        let dir = tempdir().unwrap();
        let founder = SigningKey::from_bytes(&[7u8; 32]);
        let fpk = founder.verifying_key().to_bytes();
        let bck1 = [1u8; 32];
        let bck2 = [2u8; 32];
        let (kid, head1, rec1) = test_rec(&founder, 1, 1, &bck1);
        let snap1 = seal_entry(&kid, KIND_SNAPSHOT, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"s1".to_vec() }, &founder).unwrap();
        let mut store = BoardStore::create(dir.path(), &kid, &rec1, &head1, &snap1, 1000).unwrap();

        let e1 = seal_entry(&kid, KIND_UPDATE, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"u1".to_vec() }, &founder).unwrap();
        store.append_batch(&[(1, e1)], 1001).unwrap();

        // Simulate crash BEFORE meta.json commit: staged tmp files + extra heads.log entry.
        let (_, _head2, rec2) = test_rec(&founder, 2, 2, &bck2);
        let snap2 = seal_entry(&kid, KIND_SNAPSHOT, 2, 1, &bck2, &Payload { node: fpk, name: "o".into(), doc: b"s2".to_vec() }, &founder).unwrap();
        write_file_fsync(&store.dir().join("record.e2.tmp"), &encode(&rec2).unwrap()).unwrap();
        write_file_fsync(&store.dir().join("snap-1.e2.tmp"), &encode(&snap2).unwrap()).unwrap();
        store.append_head(2, &rec2.head, rec2.sig).unwrap();
        drop(store);

        let (reopened, loaded_rec) = BoardStore::open(dir.path(), &kid).unwrap();
        assert_eq!(reopened.meta().rev, 1);
        assert_eq!(reopened.meta().epoch, 1);
        assert_eq!(reopened.meta().head_seq, 1);
        assert_eq!(loaded_rec, rec1);
        assert_eq!(reopened.read_heads_from(1).unwrap().len(), 1);
        assert_eq!(reopened.read_entries_after(0).unwrap().len(), 1);
        assert!(!reopened.dir().join("record.e2.tmp").exists());

        // Now simulate crash IMMEDIATELY AFTER meta.json commit (pending_reseal set, files not yet swapped).
        write_file_fsync(&reopened.dir().join("record.e2.tmp"), &encode(&rec2).unwrap()).unwrap();
        write_file_fsync(&reopened.dir().join("snap-1.e2.tmp"), &encode(&snap2).unwrap()).unwrap();
        reopened.append_head(2, &rec2.head, rec2.sig).unwrap();
        let mut crashed_meta = reopened.meta().clone();
        crashed_meta.rev = 2;
        crashed_meta.epoch = 2;
        crashed_meta.snap_seq = 1;
        crashed_meta.head_seq = 1;
        crashed_meta.pending_reseal = Some(PendingReseal {
            record_tmp: "record.e2.tmp".into(),
            snap_tmp: "snap-1.e2.tmp".into(),
            snap_seq: 1,
            csnap_tmp: None,
            csnap_seq: None,
            csnap_covers: None,
        });
        write_atomic(&reopened.dir().join("meta.json"), &serde_json::to_vec(&crashed_meta).unwrap(), true).unwrap();
        drop(reopened);

        // Recovery must finish the re-seal cleanly with zero old-epoch files left.
        let (recovered, loaded_rec2) = BoardStore::open(dir.path(), &kid).unwrap();
        assert_eq!(recovered.meta().rev, 2);
        assert_eq!(recovered.meta().epoch, 2);
        assert_eq!(recovered.meta().snap_seq, 1);
        assert_eq!(recovered.meta().head_seq, 1);
        assert_eq!(recovered.meta().pending_reseal, None);
        assert_eq!(loaded_rec2, rec2);
        assert!(recovered.read_entries_after(0).unwrap().is_empty());
        assert_eq!(recovered.read_snapshot().unwrap().unwrap().epoch, 2);
        assert!(recovered.dir().join("snap-1.bin").exists());
        assert!(!recovered.dir().join("snap-0.bin").exists());
    }

    fn new_store(dir: &Path) -> (SigningKey, [u8; 16], BoardStore) {
        let founder = SigningKey::from_bytes(&[7u8; 32]);
        let fpk = founder.verifying_key().to_bytes();
        let bck = [1u8; 32];
        let (kid, head, rec) = test_rec(&founder, 1, 1, &bck);
        let snap = seal_entry(&kid, KIND_SNAPSHOT, 1, 0, &bck, &Payload { node: fpk, name: "o".into(), doc: b"s".to_vec() }, &founder).unwrap();
        let store = BoardStore::create(dir, &kid, &rec, &head, &snap, 1000).unwrap();
        (founder, kid, store)
    }

    fn update(kid: &[u8; 16], founder: &SigningKey, doc: &[u8]) -> Entry {
        let fpk = founder.verifying_key().to_bytes();
        seal_entry(kid, KIND_UPDATE, 1, 0, &[1u8; 32], &Payload { node: fpk, name: "o".into(), doc: doc.to_vec() }, founder).unwrap()
    }

    // R1 #2: per-request counters must not rewrite meta.json (un-fsynced) behind a durable commit.
    #[test]
    fn counters_stay_in_memory_until_flush() {
        let dir = tempdir().unwrap();
        let (founder, kid, mut store) = new_store(dir.path());
        let meta_path = store.dir().join("meta.json");
        let before = fs::read(&meta_path).unwrap();

        store.update_use(2000, true);
        store.add_board_traffic(10);
        store.append_batch(&[(1, update(&kid, &founder, b"u1"))], 2001).unwrap();
        assert_eq!(fs::read(&meta_path).unwrap(), before);

        store.flush_meta().unwrap();
        let on_disk: BoardMeta = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
        assert_eq!((on_disk.traffic_bytes, on_disk.last_signer_open_ms, on_disk.head_seq), (10, 2000, 1));
    }

    // R1 #1: a folder without record.bin (half-removed by `rm`) is not listed, so startup does not fail.
    #[test]
    fn folder_without_record_is_not_listed() {
        let dir = tempdir().unwrap();
        let (_, kid, store) = new_store(dir.path());
        fs::remove_file(store.dir().join("record.bin")).unwrap();
        assert!(BoardStore::list_keep_ids(dir.path()).unwrap().is_empty());
        let _ = kid;
    }

    // R1 #1: a removed folder is never recreated by a later meta write.
    #[test]
    fn removed_folder_is_not_recreated() {
        let dir = tempdir().unwrap();
        let (_, _, mut store) = new_store(dir.path());
        fs::remove_dir_all(store.dir()).unwrap();
        store.update_use(3000, false);
        assert!(store.flush_meta().is_err());
        assert!(!store.dir().exists());
    }

    // R1 #5: crash after record.bin but before meta.json in commit_off / same-epoch commit.
    #[test]
    fn crash_between_record_and_meta_is_reconciled() {
        let dir = tempdir().unwrap();
        let (founder, kid, mut store) = new_store(dir.path());
        store.append_batch(&[(1, update(&kid, &founder, b"u1"))], 1001).unwrap();
        let (_, mut head2, _) = test_rec(&founder, 2, 1, &[1u8; 32]);
        head2.off = true;
        head2.moved = Some([9u8; 16]);
        let acl = Acl { nodes: vec![], links: vec![], prev_keys: vec![], seal_vv: vec![], account: None };
        let rec2 = sign(&head2, &acl, &founder).unwrap();
        // Same steps as commit_off up to (not including) the meta.json write.
        store.append_head(2, &rec2.head, rec2.sig).unwrap();
        write_atomic(&store.dir().join("record.bin"), &encode(&rec2).unwrap(), true).unwrap();
        drop(store);

        let (reopened, rec) = BoardStore::open(dir.path(), &kid).unwrap();
        assert_eq!(rec, rec2);
        assert_eq!(reopened.meta().rev, 2);
        assert!(reopened.meta().off);
        assert_eq!(reopened.meta().moved, Some([9u8; 16]));
        assert_eq!(reopened.read_heads_from(2).unwrap().len(), 1);
        assert!(reopened.read_snapshot().unwrap().is_none());
        assert!(!reopened.dir().join("log-1.bin").exists());
    }

    // R1 #8: a caught-up read must not open segments that only hold older entries.
    #[cfg(unix)]
    #[test]
    fn caught_up_read_skips_old_segments() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let (founder, kid, mut store) = new_store(dir.path());
        store.append_batch(&[(1, update(&kid, &founder, b"u1"))], 1001).unwrap();
        store.active_segment = None; // force a second segment
        store.append_batch(&[(2, update(&kid, &founder, b"u2"))], 1002).unwrap();
        let old = store.dir().join("log-1.bin");
        fs::set_permissions(&old, fs::Permissions::from_mode(0o000)).unwrap();

        let tail = store.read_entries_after(1);
        let caught_up = store.read_entries_after(2);
        fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(tail.unwrap().iter().map(|(s, _)| *s).collect::<Vec<_>>(), vec![2]);
        assert!(caught_up.unwrap().is_empty());
    }

    #[test]
    fn reseal_with_comments_snapshot_recovers_atomically_with_unique_seqs() {
        let dir = tempdir().unwrap();
        let founder = SigningKey::from_bytes(&[9u8; 32]);
        let fpk = founder.verifying_key().to_bytes();
        let bck1 = [1u8; 32];
        let bck2 = [2u8; 32];
        let (kid, head1, rec1) = test_rec(&founder, 1, 1, &bck1);
        let snap1 = seal_entry(&kid, KIND_SNAPSHOT, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"s1".to_vec() }, &founder).unwrap();
        let csnap1 = seal_entry(&kid, KIND_COMMENT_SNAPSHOT, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"cs1".to_vec() }, &founder).unwrap();
        let mut store = BoardStore::create_with_account_and_comments(dir.path(), &kid, &rec1, &head1, &snap1, Some(&csnap1), None, 1000).unwrap();
        assert_eq!((store.meta().snap_seq, store.meta().csnap_seq, store.meta().head_seq), (0, Some(1), 1));

        let c1 = seal_entry(&kid, KIND_COMMENT_UPDATE, 1, 0, &bck1, &Payload { node: fpk, name: "o".into(), doc: b"cu1".to_vec() }, &founder).unwrap();
        store.append_batch(&[(2, c1)], 1001).unwrap();

        // Simulate crash immediately after meta.json commit for PutV2 re-seal (snap at S=2, csnap at S+1=3).
        let (_, _head2, rec2) = test_rec(&founder, 2, 2, &bck2);
        let snap2 = seal_entry(&kid, KIND_SNAPSHOT, 2, 2, &bck2, &Payload { node: fpk, name: "o".into(), doc: b"s2".to_vec() }, &founder).unwrap();
        let csnap2 = seal_entry(&kid, KIND_COMMENT_SNAPSHOT, 2, 2, &bck2, &Payload { node: fpk, name: "o".into(), doc: b"cs2".to_vec() }, &founder).unwrap();
        write_file_fsync(&store.dir().join("record.e2.tmp"), &encode(&rec2).unwrap()).unwrap();
        write_file_fsync(&store.dir().join("snap-2.e2.tmp"), &encode(&snap2).unwrap()).unwrap();
        write_file_fsync(&store.dir().join("csnap-3.e2.tmp"), &encode(&csnap2).unwrap()).unwrap();
        store.append_head(2, &rec2.head, rec2.sig).unwrap();
        let mut crashed_meta = store.meta().clone();
        crashed_meta.rev = 2;
        crashed_meta.epoch = 2;
        crashed_meta.snap_seq = 2;
        crashed_meta.snap_covers = Some(2);
        crashed_meta.csnap_seq = Some(3);
        crashed_meta.csnap_covers = Some(3);
        crashed_meta.head_seq = 3;
        crashed_meta.pending_reseal = Some(PendingReseal {
            record_tmp: "record.e2.tmp".into(),
            snap_tmp: "snap-2.e2.tmp".into(),
            snap_seq: 2,
            csnap_tmp: Some("csnap-3.e2.tmp".into()),
            csnap_seq: Some(3),
            csnap_covers: Some(3),
        });
        write_atomic(&store.dir().join("meta.json"), &serde_json::to_vec(&crashed_meta).unwrap(), true).unwrap();
        drop(store);

        let (recovered, loaded_rec2) = BoardStore::open(dir.path(), &kid).unwrap();
        assert_eq!(loaded_rec2, rec2);
        assert_eq!((recovered.meta().snap_seq, recovered.meta().csnap_seq, recovered.meta().head_seq), (2, Some(3), 3));
        assert_eq!(recovered.meta().pending_reseal, None);
        assert!(recovered.read_entries_after(0).unwrap().is_empty());
        assert_eq!(recovered.read_snapshot().unwrap().unwrap().epoch, 2);
        assert_eq!(recovered.read_comment_snapshot().unwrap().unwrap().epoch, 2);
        assert!(recovered.dir().join("snap-2.bin").exists());
        assert!(recovered.dir().join("csnap-3.bin").exists());
        assert!(!recovered.dir().join("snap-0.bin").exists());
        assert!(!recovered.dir().join("csnap-1.bin").exists());
    }
}
