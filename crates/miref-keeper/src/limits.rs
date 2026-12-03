//! Server limits, founder allow-list, bans, per-client token buckets,
//! storage budget, and monthly traffic budget (spec §14.4).

use anyhow::{Context, Result, bail};
use ref_keep::{decode_hex_exact, encode_hex};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;
const KIB: u64 = 1024;
const TIB: u64 = 1024 * GIB;
const MS_PER_DAY: u64 = 86_400_000;

/// Account enforcement mode for founding kept boards (spec §14.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountsMode {
    /// Per-device board count; `--founders` allow-list is optional (absent = any node).
    #[default]
    Off,
    /// Google sign-in required to found a board; boards counted per Google account.
    Required,
}

/// All configurable server limits (defaults from spec §14.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub max_entry_bytes: u64,
    pub max_snapshot_bytes: u64,
    pub max_log_bytes: u64,
    pub max_blob_bytes: u64,
    pub max_board_blobs_bytes: u64,
    pub max_record_bytes: u32,
    pub max_boards_per_founder: u32,
    pub append_rate_per_sec: u32,
    pub append_burst: u32,
    pub max_conns_per_node: u32,
    pub max_blob_replaces_per_day: u32,
    pub storage_alert_1_bytes: u64,
    pub storage_alert_2_bytes: u64,
    pub storage_stop_bytes: u64,
    pub min_disk_free_bytes: u64,
    pub monthly_traffic_bytes: u64,
    pub idle_board_days: u64,
    pub off_retain_days: u64,
    pub off_moved_retain_days: u64,
    /// Account mode: `off` (per device) or `required` (per Google account).
    #[serde(default)]
    pub accounts: AccountsMode,
    /// Optional closed-test allow-list of founder node ids (None = any node may found).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub founders: Option<Founders>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entry_bytes: 4 * MIB,
            max_snapshot_bytes: 64 * MIB,
            max_log_bytes: 128 * MIB,
            max_blob_bytes: 256 * MIB,
            max_board_blobs_bytes: 2 * GIB,
            max_record_bytes: (256 * KIB) as u32,
            max_boards_per_founder: 20,
            append_rate_per_sec: 10,
            append_burst: 40,
            max_conns_per_node: 8,
            max_blob_replaces_per_day: 3,
            storage_alert_1_bytes: 80 * GIB,
            storage_alert_2_bytes: 100 * GIB,
            storage_stop_bytes: 110 * GIB,
            min_disk_free_bytes: 20 * GIB,
            monthly_traffic_bytes: 8 * TIB,
            idle_board_days: 180,
            off_retain_days: 30,
            off_moved_retain_days: 180,
            accounts: AccountsMode::Off,
            founders: None,
        }
    }
}

impl Limits {
    /// Cap entry, snapshot and record sizes at the hard limits `ref-keep` checks itself, so a
    /// raised `--limits` value answers `REASON_OVER_LIMIT` instead of a bad-signature refusal.
    pub fn clamped(mut self) -> Self {
        self.max_entry_bytes = self.max_entry_bytes.min(ref_keep::MAX_ENTRY_BYTES as u64);
        self.max_snapshot_bytes = self.max_snapshot_bytes.min(ref_keep::MAX_SNAPSHOT_BYTES as u64);
        self.max_record_bytes = self.max_record_bytes.min(ref_keep::MAX_RECORD_BYTES as u32);
        self
    }

    /// Largest control frame worth reading: two snapshots (`PutV2`) plus one record plus envelope.
    pub fn max_control_frame(&self) -> u32 {
        let n = self
            .max_snapshot_bytes
            .saturating_mul(2)
            .saturating_add(self.max_record_bytes as u64)
            .saturating_add(4096);
        n.min(u32::MAX as u64) as u32
    }

    /// Convert server limits to the wire `Limits` advertised in `FromKeeper::Hello`.
    pub fn to_wire(&self) -> ref_keep::wire::Limits {
        ref_keep::wire::Limits {
            max_entry_bytes: self.max_entry_bytes,
            max_snapshot_bytes: self.max_snapshot_bytes,
            max_log_bytes: self.max_log_bytes,
            max_blob_bytes: self.max_blob_bytes,
            max_board_blobs_bytes: self.max_board_blobs_bytes,
            max_record_bytes: self.max_record_bytes,
            max_boards: self.max_boards_per_founder,
            account: match self.accounts {
                AccountsMode::Off => ref_keep::wire::ACCOUNT_OFF,
                AccountsMode::Required => ref_keep::wire::ACCOUNT_NEEDED,
            },
        }
    }

    /// True if `founder` is permitted to create a new kept board.
    pub fn is_founder_allowed(&self, founder: &[u8; 32]) -> bool {
        match &self.founders {
            None => true,
            Some(list) => list.contains(founder),
        }
    }

    /// Evaluate the storage budget alert level (spec §14.4).
    pub fn storage_alert(&self, stored_bytes: u64, disk_free: Option<u64>) -> StorageAlert {
        let low_disk = disk_free.is_some_and(|free| free < self.min_disk_free_bytes);
        if stored_bytes >= self.storage_stop_bytes || low_disk {
            StorageAlert::Stop
        } else if stored_bytes >= self.storage_alert_2_bytes {
            StorageAlert::Warn100
        } else if stored_bytes >= self.storage_alert_1_bytes {
            StorageAlert::Warn80
        } else {
            StorageAlert::Normal
        }
    }

    /// True if storage budget allows adding `incoming_bytes` for a new board or image.
    pub fn storage_allows(&self, stored_bytes: u64, disk_free: Option<u64>, incoming_bytes: u64) -> bool {
        if stored_bytes >= self.storage_stop_bytes {
            return false;
        }
        if stored_bytes.saturating_add(incoming_bytes) > self.storage_stop_bytes {
            return false;
        }
        if let Some(free) = disk_free {
            if free < self.min_disk_free_bytes || free.saturating_sub(incoming_bytes) < self.min_disk_free_bytes {
                return false;
            }
        }
        true
    }

    pub fn idle_board_ms(&self) -> u64 {
        self.idle_board_days.saturating_mul(MS_PER_DAY)
    }

    pub fn off_retain_ms(&self, has_moved: bool) -> u64 {
        let days = if has_moved { self.off_moved_retain_days } else { self.off_retain_days };
        days.saturating_mul(MS_PER_DAY)
    }
}

/// Storage alert threshold crossed by the keeper's disk usage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageAlert {
    Normal,
    Warn80,
    Warn100,
    Stop,
}

/// Snapshot of storage metrics for monitoring and budget checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageStatus {
    pub stored_bytes: u64,
    pub disk_free_bytes: Option<u64>,
    pub alert: StorageAlert,
}

/// Allowed founder node ids for the closed test (`--founders <file>`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Founders {
    allowed: HashSet<[u8; 32]>,
}

impl Founders {
    pub fn from_iter(nodes: impl IntoIterator<Item = [u8; 32]>) -> Self {
        Self { allowed: nodes.into_iter().collect() }
    }

    /// Load one 64-hex node id per line; ignores blank lines and `#` comments.
    pub fn load_file(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading founders file {}", path.display()))?;
        let mut allowed = HashSet::new();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.split('#').next().unwrap_or("").trim();
            if trimmed.is_empty() {
                continue;
            }
            let key: [u8; 32] = decode_hex_exact(&trimmed.to_ascii_lowercase())
                .with_context(|| format!("invalid founder node id on line {}", idx + 1))?;
            allowed.insert(key);
        }
        Ok(Self { allowed })
    }

    pub fn contains(&self, node: &[u8; 32]) -> bool {
        self.allowed.contains(node)
    }

    pub fn len(&self) -> usize {
        self.allowed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.allowed.is_empty()
    }
}

impl Serialize for Founders {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut hexes: Vec<String> = self.allowed.iter().map(|k| encode_hex(k)).collect();
        hexes.sort();
        hexes.serialize(s)
    }
}

impl<'de> Deserialize<'de> for Founders {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let hexes = Vec::<String>::deserialize(d)?;
        let mut allowed = HashSet::with_capacity(hexes.len());
        for h in hexes {
            let k = decode_hex_exact::<32>(&h.to_ascii_lowercase())
                .map_err(serde::de::Error::custom)?;
            allowed.insert(k);
        }
        Ok(Self { allowed })
    }
}

/// Persistent ban lists for keep ids and node ids (`bans.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bans {
    pub boards: HashSet<[u8; 16]>,
    pub nodes: HashSet<[u8; 32]>,
}

#[derive(Serialize, Deserialize, Default)]
struct BansFile {
    #[serde(default)]
    boards: Vec<String>,
    #[serde(default)]
    nodes: Vec<String>,
}

impl Bans {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let parsed: BansFile = serde_json::from_slice(&raw)?;
        let mut out = Self::default();
        for b in parsed.boards {
            out.boards.insert(decode_hex_exact(&b)?);
        }
        for n in parsed.nodes {
            out.nodes.insert(decode_hex_exact(&n)?);
        }
        Ok(out)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut boards: Vec<String> = self.boards.iter().map(|b| encode_hex(b)).collect();
        let mut nodes: Vec<String> = self.nodes.iter().map(|n| encode_hex(n)).collect();
        boards.sort();
        nodes.sort();
        let bytes = serde_json::to_vec_pretty(&BansFile { boards, nodes })?;
        write_atomic(path, &bytes, false)
    }

    pub fn is_board_banned(&self, keep: &[u8; 16]) -> bool {
        self.boards.contains(keep)
    }

    pub fn is_node_banned(&self, node: &[u8; 32]) -> bool {
        self.nodes.contains(node)
    }
}

/// Integer milli-token bucket per client node id (shared across all connections).
#[derive(Clone, Debug)]
struct Bucket {
    tokens_milli: u64,
    last_ms: u64,
}

#[derive(Clone, Debug)]
pub struct RateLimiter {
    rate_per_sec: u64,
    max_milli: u64,
    buckets: HashMap<[u8; 32], Bucket>,
}

impl RateLimiter {
    pub fn new(rate_per_sec: u32, burst: u32) -> Self {
        Self {
            rate_per_sec: rate_per_sec as u64,
            max_milli: (burst as u64).saturating_mul(1000),
            buckets: HashMap::new(),
        }
    }

    /// Consume 1 token for `node` at `now_ms`. Returns false if over limit.
    pub fn allow(&mut self, node: [u8; 32], now_ms: u64) -> bool {
        let max_milli = self.max_milli;
        let rate = self.rate_per_sec;
        let bucket = self.buckets.entry(node).or_insert(Bucket {
            tokens_milli: max_milli,
            last_ms: now_ms,
        });
        if now_ms > bucket.last_ms {
            let elapsed = now_ms - bucket.last_ms;
            let refill = elapsed.saturating_mul(rate);
            bucket.tokens_milli = bucket.tokens_milli.saturating_add(refill).min(max_milli);
            bucket.last_ms = now_ms;
        }
        if bucket.tokens_milli >= 1000 {
            bucket.tokens_milli -= 1000;
            true
        } else {
            false
        }
    }
}

/// Calendar-month outbound traffic counter persisted to disk (spec §14.4).
#[derive(Clone, Debug)]
pub struct TrafficMeter {
    path: PathBuf,
    year: i32,
    month: u8,
    bytes_sent: u64,
    /// Bytes counted since the last save.
    unsaved: u64,
}

/// Save `traffic.json` after this many unsaved bytes (else on [`TrafficMeter::flush`]).
const TRAFFIC_SAVE_EVERY: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct TrafficFile {
    year: i32,
    month: u8,
    bytes_sent: u64,
}

impl TrafficMeter {
    pub fn load(path: PathBuf, now_ms: u64) -> Result<Self> {
        let (cur_y, cur_m) = year_month_utc(now_ms);
        if path.exists() {
            if let Ok(raw) = fs::read(&path) {
                if let Ok(tf) = serde_json::from_slice::<TrafficFile>(&raw) {
                    if tf.year == cur_y && tf.month == cur_m {
                        return Ok(Self {
                            path,
                            year: tf.year,
                            month: tf.month,
                            bytes_sent: tf.bytes_sent,
                            unsaved: 0,
                        });
                    }
                }
            }
        }
        let mut meter = Self { path, year: cur_y, month: cur_m, bytes_sent: 0, unsaved: 0 };
        meter.save()?;
        Ok(meter)
    }

    fn maybe_rollover(&mut self, now_ms: u64) -> bool {
        let (y, m) = year_month_utc(now_ms);
        if y != self.year || m != self.month {
            self.year = y;
            self.month = m;
            self.bytes_sent = 0;
            true
        } else {
            false
        }
    }

    pub fn bytes_sent(&mut self, now_ms: u64) -> u64 {
        if self.maybe_rollover(now_ms) {
            let _ = self.save();
        }
        self.bytes_sent
    }

    pub fn allows_blob_get(&mut self, now_ms: u64, monthly_limit: u64) -> bool {
        self.bytes_sent(now_ms) < monthly_limit
    }

    /// Count sent bytes; saved to disk once per [`TRAFFIC_SAVE_EVERY`] bytes or on flush.
    pub fn record(&mut self, bytes: u64, now_ms: u64) -> Result<u64> {
        let rolled = self.maybe_rollover(now_ms);
        self.bytes_sent = self.bytes_sent.saturating_add(bytes);
        self.unsaved = self.unsaved.saturating_add(bytes);
        if rolled || self.unsaved >= TRAFFIC_SAVE_EVERY {
            self.save()?;
        }
        Ok(self.bytes_sent)
    }

    /// Save any unsaved count.
    pub fn flush(&mut self) -> Result<()> {
        if self.unsaved > 0 {
            self.save()?;
        }
        Ok(())
    }

    fn save(&mut self) -> Result<()> {
        let data = serde_json::to_vec(&TrafficFile {
            year: self.year,
            month: self.month,
            bytes_sent: self.bytes_sent,
        })?;
        write_atomic(&self.path, &data, true)?;
        self.unsaved = 0;
        Ok(())
    }
}

/// Convert Unix epoch milliseconds to UTC `(year, month)` (`month` in `1..=12`).
/// Uses Howard Hinnant's civil-from-days algorithm.
pub fn year_month_utc(now_ms: u64) -> (i32, u8) {
    let days = (now_ms / MS_PER_DAY) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year as i32, m as u8)
}

/// Available disk bytes for unprivileged users on the filesystem containing `path`.
#[cfg(unix)]
pub fn disk_free_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(not(unix))]
pub fn disk_free_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Atomically write `bytes` to `path` via a sibling `.tmp` file and rename.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], fsync: bool) -> Result<()> {
    let Some(parent) = path.parent() else {
        bail!("path {} has no parent directory", path.display());
    };
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("non-UTF8 file name")?;
    let tmp = parent.join(format!("{file_name}.tmp"));
    {
        let mut f = fs::File::create(&tmp)?;
        use std::io::Write;
        f.write_all(bytes)?;
        if fsync {
            f.sync_all()?;
        }
    }
    fs::rename(&tmp, path)?;
    if fsync {
        sync_dir(parent)?;
    }
    Ok(())
}

/// Fsync a directory after renames/deletes (no-op on non-unix).
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    let f = fs::File::open(dir)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn utc_year_month_rollovers() {
        assert_eq!(year_month_utc(0), (1970, 1));
        // 2024-02-29 23:59:59 UTC (leap year)
        assert_eq!(year_month_utc(1_709_251_199_000), (2024, 2));
        // 2024-03-01 00:00:00 UTC
        assert_eq!(year_month_utc(1_709_251_200_000), (2024, 3));
        // 2026-11-30 23:59:59 UTC
        assert_eq!(year_month_utc(1_796_083_199_000), (2026, 11));
        // 2026-12-01 00:00:00 UTC
        assert_eq!(year_month_utc(1_796_083_200_000), (2026, 12));
        // 2027-01-01 00:00:00 UTC
        assert_eq!(year_month_utc(1_798_761_600_000), (2027, 1));
    }

    #[test]
    fn token_bucket_burst_and_refill() {
        let mut rl = RateLimiter::new(10, 3);
        let node = [1u8; 32];
        assert!(rl.allow(node, 1000));
        assert!(rl.allow(node, 1000));
        assert!(rl.allow(node, 1000));
        assert!(!rl.allow(node, 1000));
        // 50 ms at 10/s = 0.5 token -> still refused
        assert!(!rl.allow(node, 1050));
        // +50 ms -> 1.0 token -> allowed
        assert!(rl.allow(node, 1100));
        assert!(!rl.allow(node, 1100));
    }

    #[test]
    fn traffic_meter_persists_and_resets_on_new_month() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("traffic.json");
        let nov = 1_796_083_100_000; // 2026-11-30
        let dec = 1_796_083_200_000; // 2026-12-01

        let mut meter = TrafficMeter::load(path.clone(), nov).unwrap();
        meter.record(500, nov).unwrap();
        assert_eq!(meter.bytes_sent(nov), 500);
        assert!(!meter.allows_blob_get(nov, 500));
        meter.flush().unwrap();

        // Reload in same month keeps count.
        let mut reloaded = TrafficMeter::load(path.clone(), nov + 1000).unwrap();
        assert_eq!(reloaded.bytes_sent(nov + 1000), 500);

        // Next month resets to 0.
        assert_eq!(reloaded.bytes_sent(dec), 0);
        assert!(reloaded.allows_blob_get(dec, 500));
    }

    // R1 #2: small control replies must not rewrite traffic.json on every request.
    #[test]
    fn traffic_meter_saves_in_chunks() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("traffic.json");
        let nov = 1_796_083_100_000;
        let mut meter = TrafficMeter::load(path.clone(), nov).unwrap();
        let on_disk = |p: &Path| TrafficMeter::load(p.to_path_buf(), nov).unwrap().bytes_sent;
        meter.record(100, nov).unwrap();
        assert_eq!(on_disk(&path), 0);
        meter.record(TRAFFIC_SAVE_EVERY, nov).unwrap();
        assert_eq!(on_disk(&path), 100 + TRAFFIC_SAVE_EVERY);
        meter.record(7, nov).unwrap();
        meter.flush().unwrap();
        assert_eq!(on_disk(&path), 107 + TRAFFIC_SAVE_EVERY);
    }

    // R1 #8: raised limits are capped at what ref-keep verifies.
    #[test]
    fn limits_are_clamped_to_ref_keep_caps() {
        let l = Limits { max_entry_bytes: 8 * MIB, max_snapshot_bytes: 128 * MIB, max_record_bytes: 1 << 20, ..Limits::default() }
            .clamped();
        assert_eq!(l.max_entry_bytes, ref_keep::MAX_ENTRY_BYTES as u64);
        assert_eq!(l.max_snapshot_bytes, ref_keep::MAX_SNAPSHOT_BYTES as u64);
        assert_eq!(l.max_record_bytes, ref_keep::MAX_RECORD_BYTES as u32);
        assert_eq!(Limits { max_snapshot_bytes: MIB, max_record_bytes: KIB as u32, ..l }.max_control_frame(), (2 * MIB + KIB + 4096) as u32);
    }

    #[test]
    fn storage_budget_alerts_and_stop() {
        let limits = Limits {
            storage_alert_1_bytes: 800,
            storage_alert_2_bytes: 1000,
            storage_stop_bytes: 1100,
            min_disk_free_bytes: 200,
            ..Limits::default()
        };
        assert_eq!(limits.storage_alert(500, Some(500)), StorageAlert::Normal);
        assert_eq!(limits.storage_alert(800, Some(500)), StorageAlert::Warn80);
        assert_eq!(limits.storage_alert(1000, Some(500)), StorageAlert::Warn100);
        assert_eq!(limits.storage_alert(1100, Some(500)), StorageAlert::Stop);
        assert_eq!(limits.storage_alert(500, Some(199)), StorageAlert::Stop);

        assert!(limits.storage_allows(1000, Some(500), 100));
        assert!(!limits.storage_allows(1000, Some(500), 101));
        assert!(!limits.storage_allows(1000, Some(250), 51));
    }
}
