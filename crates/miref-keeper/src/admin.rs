//! Offline and live-folder admin operations (`ls`, `rm`, `ban`, `unban`, spec §14.4).
//!
//! All file paths are derived from decoded fixed-length hex ids, never raw client strings.

use crate::limits::Bans;
use crate::store::{BoardMeta, BoardStore};
use anyhow::{Context, Result, bail};
use ref_keep::{decode_hex_exact, encode_hex};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

/// Target of `ban` / `unban`: either a 16-byte keep id (32 hex) or a 32-byte node id (64 hex).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BanTarget {
    Board([u8; 16]),
    Node([u8; 32]),
}

/// Summary row for `miref-keeper ls`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardRow {
    pub keep_id: [u8; 16],
    pub founder: [u8; 32],
    pub rev: u64,
    pub epoch: u32,
    pub head_seq: u64,
    pub stored_bytes: u64,
    pub off: bool,
    pub moved: Option<[u8; 16]>,
    pub banned: bool,
}

/// Parse a 32-char lowercase/uppercase hex keep id.
pub fn parse_keep_id(s: &str) -> Result<[u8; 16]> {
    let lower = s.trim().to_ascii_lowercase();
    decode_hex_exact::<16>(&lower)
        .with_context(|| format!("expected 32-char hex keep id, got {s:?}"))
}

/// Parse a 32-char hex keep id or 64-char hex node id.
pub fn parse_ban_target(s: &str) -> Result<BanTarget> {
    let lower = s.trim().to_ascii_lowercase();
    match lower.len() {
        32 => Ok(BanTarget::Board(decode_hex_exact::<16>(&lower)?)),
        64 => Ok(BanTarget::Node(decode_hex_exact::<32>(&lower)?)),
        _ => bail!("expected 32-char hex keep id or 64-char hex node id, got {s:?}"),
    }
}

/// Read-only listing of all boards in `data_dir` (safe to run while `serve` is active).
pub fn list_boards(data_dir: &Path) -> Result<Vec<BoardRow>> {
    if !data_dir.join("boards").exists() {
        return Ok(Vec::new());
    }
    let bans = Bans::load(&data_dir.join("bans.json"))?;
    let mut rows = Vec::new();
    for keep_id in BoardStore::list_keep_ids(data_dir)? {
        let dir = BoardStore::board_dir(data_dir, &keep_id);
        let meta_path = dir.join("meta.json");
        let Ok(raw) = fs::read(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<BoardMeta>(&raw) else {
            continue;
        };
        let stored_bytes = dir_bytes(&dir);
        rows.push(BoardRow {
            keep_id,
            founder: meta.founder,
            rev: meta.rev,
            epoch: meta.epoch,
            head_seq: meta.head_seq,
            stored_bytes,
            off: meta.off,
            moved: meta.moved,
            banned: bans.is_board_banned(&keep_id),
        });
    }
    rows.sort_unstable_by_key(|r| r.keep_id);
    Ok(rows)
}

/// Format `list_boards` rows as one tab-separated line per board (empty when no boards exist).
pub fn format_board_list(rows: &[BoardRow]) -> String {
    let mut out = String::new();
    for r in rows {
        let keep_hex = encode_hex(&r.keep_id);
        let founder_short = encode_hex(&r.founder[..4]);
        let status = if r.banned {
            "banned"
        } else if r.off {
            "off"
        } else {
            "active"
        };
        let _ = writeln!(
            out,
            "{keep_hex}\tfounder={founder_short}\trev={}\tepoch={}\thead={}\tbytes={}\tstatus={status}",
            r.rev, r.epoch, r.head_seq, r.stored_bytes
        );
    }
    out
}

/// Delete a board directory and all its files from `data_dir`. Returns true if it existed.
pub fn remove_board(data_dir: &Path, keep_id: &[u8; 16]) -> Result<bool> {
    let dir = BoardStore::board_dir(data_dir, keep_id);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
    Ok(true)
}

/// Add a board keep id or node id to `bans.json`. Returns true if it was newly added.
pub fn ban(data_dir: &Path, target: BanTarget) -> Result<bool> {
    fs::create_dir_all(data_dir)?;
    let path = data_dir.join("bans.json");
    let mut bans = Bans::load(&path)?;
    let added = match target {
        BanTarget::Board(id) => bans.boards.insert(id),
        BanTarget::Node(id) => bans.nodes.insert(id),
    };
    bans.save(&path)?;
    Ok(added)
}

/// Remove a board keep id or node id from `bans.json`. Returns true if it was present.
pub fn unban(data_dir: &Path, target: BanTarget) -> Result<bool> {
    let path = data_dir.join("bans.json");
    let mut bans = Bans::load(&path)?;
    let removed = match target {
        BanTarget::Board(id) => bans.boards.remove(&id),
        BanTarget::Node(id) => bans.nodes.remove(&id),
    };
    if removed {
        bans.save(&path)?;
    }
    Ok(removed)
}

fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(dir_bytes(&entry.path()));
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn ban_unban_and_parse_targets() {
        let dir = tempdir().unwrap();
        let keep = [0xab; 16];
        let node = [0xcd; 32];
        let keep_hex = encode_hex(&keep);
        let node_hex = encode_hex(&node);

        assert_eq!(parse_ban_target(&keep_hex).unwrap(), BanTarget::Board(keep));
        assert_eq!(parse_ban_target(&node_hex).unwrap(), BanTarget::Node(node));
        assert!(parse_ban_target("deadbeef").is_err());

        assert!(ban(dir.path(), BanTarget::Board(keep)).unwrap());
        assert!(!ban(dir.path(), BanTarget::Board(keep)).unwrap());
        assert!(ban(dir.path(), BanTarget::Node(node)).unwrap());

        let loaded = Bans::load(&dir.path().join("bans.json")).unwrap();
        assert!(loaded.is_board_banned(&keep));
        assert!(loaded.is_node_banned(&node));

        assert!(unban(dir.path(), BanTarget::Board(keep)).unwrap());
        assert!(!unban(dir.path(), BanTarget::Board(keep)).unwrap());
        let loaded = Bans::load(&dir.path().join("bans.json")).unwrap();
        assert!(!loaded.is_board_banned(&keep));
        assert!(loaded.is_node_banned(&node));
    }

    #[test]
    fn ls_on_empty_dir_is_empty() {
        let dir = tempdir().unwrap();
        let rows = list_boards(dir.path()).unwrap();
        assert!(rows.is_empty());
        assert_eq!(format_board_list(&rows), "");
    }
}
