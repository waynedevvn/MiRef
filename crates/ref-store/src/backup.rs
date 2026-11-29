//! Backups to a folder managed by Google Drive for Desktop.
//! The manifest is the completion marker; restores never trust an unpublished snapshot.
use std::{collections::{BTreeMap, BTreeSet}, fs, path::{Path, PathBuf}};
use anyhow::{Context, Result, ensure};
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use ref_model::Board;
use serde::{Deserialize, Serialize};
use crate::{BoardDir, Library, atomic_write, copy_blob, file_hash, remove_file_shared, valid_hash, valid_id};

#[derive(Debug)]
pub struct BackupReport { pub uploaded: usize, pub skipped: usize, pub bytes: u64, pub snapshot: PathBuf }
#[derive(Serialize, Deserialize)]
struct Manifest { board_id: String, date: NaiveDate, snapshot: String, snapshot_hash: String, blobs: BTreeSet<String> }
fn read_manifest(root: &Path, id: &str) -> Result<Manifest> {
    ensure!(valid_id(id),"invalid board id");
    let m: Manifest = serde_json::from_slice(&fs::read(root.join(id).join("manifest.json"))?)?;
    ensure!(m.board_id == id && m.snapshot == format!("doc-{}.loro",m.date),"invalid backup manifest");
    ensure!(valid_hash(&m.snapshot_hash) && m.blobs.iter().all(|h|valid_hash(h)),"invalid manifest hash");
    Ok(m)
}
pub fn run(dir: &BoardDir, board: &Board, target_root: &Path, today: NaiveDate) -> Result<BackupReport> {
    let id = board.board_id(); ensure!(valid_id(&id),"invalid board id");
    if let Ok(previous) = read_manifest(target_root,&id) {
        ensure!(today >= previous.date,"backup date precedes latest completed backup");
    }
    let target = target_root.join(&id);
    fs::create_dir_all(target.join("blobs"))?;
    let snapshot = target.join(format!("doc-{today}.loro"));
    let mut report = BackupReport { uploaded: 0, skipped: 0, bytes: 0, snapshot: snapshot.clone() };
    // Snapshot first in memory: it includes blob references from uncommitted edits.
    let bytes = board.export_snapshot();
    let snapshot_board = Board::from_snapshot(&bytes)?;
    let mut blobs = snapshot_board.blob_hashes();
    // Include unreferenced local blobs too: a full backup must not lose an imported asset.
    for entry in fs::read_dir(dir.path.join("blobs"))? {
        let entry = entry?;
        // Hash names are lowercase hex. The volume is case-insensitive, so fold before comparing.
        let name = entry.file_name().to_string_lossy().into_owned().to_ascii_lowercase();
        if entry.file_type()?.is_file() && valid_hash(&name) { blobs.insert(name); }
    }
    ensure!(blobs.iter().all(|h|valid_hash(h)),"invalid board blob hash");
    for hash in &blobs {
        let destination = target.join("blobs").join(hash);
        if destination.is_file() {
            ensure!(file_hash(&destination)? == *hash,"corrupt backup blob: {hash}");
            report.skipped += 1;
        } else {
            report.bytes += copy_blob(&dir.blob_path(hash),&destination,hash)?;
            report.uploaded += 1;
        }
    }
    atomic_write(&snapshot,&bytes)?;
    let manifest = Manifest { board_id: id, date: today, snapshot: snapshot.file_name().context("snapshot name")?.to_string_lossy().into_owned(),
        snapshot_hash: blake3::hash(&bytes).to_hex().to_string(), blobs };
    retain(&target)?;
    atomic_write(&target.join("manifest.json"),&serde_json::to_vec_pretty(&manifest)?)?;
    Ok(report)
}
fn retain(target: &Path) -> Result<()> {
    let mut snapshots = Vec::new();
    for entry in fs::read_dir(target)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() { continue; }
        let name = entry.file_name(); let name = name.to_string_lossy();
        if let Some(date) = name.strip_prefix("doc-").and_then(|n|n.strip_suffix(".loro")).and_then(|d|NaiveDate::parse_from_str(d,"%Y-%m-%d").ok()) {
            snapshots.push((date,entry.path()));
        }
    }
    snapshots.sort_by_key(|(d,_)|*d);
    let mut monthly = BTreeMap::new();
    for (date,_) in &snapshots { monthly.entry((date.year(),date.month())).or_insert(*date); }
    let keep: BTreeSet<_> = snapshots.iter().rev().take(30).map(|(d,_)|*d).chain(monthly.into_values()).collect();
    for (date,path) in snapshots { if !keep.contains(&date) { remove_file_shared(&path)?; } }
    Ok(())
}
pub fn last_backup(target_root: &Path, board_id: &str) -> Option<NaiveDate> {
    let manifest = read_manifest(target_root,board_id).ok()?;
    let snapshot = target_root.join(board_id).join(&manifest.snapshot);
    if file_hash(&snapshot).ok()? != manifest.snapshot_hash { return None; }
    Some(manifest.date)
}
pub fn is_due(now: NaiveDateTime, last: Option<NaiveDate>, hour: u32) -> bool {
    now.hour() >= hour && last.is_none_or(|date|date < now.date())
}
pub fn elect(online_node_ids: &[String], me: &str) -> bool {
    online_node_ids.iter().min().is_some_and(|id|id == me)
}
pub fn restore(target_root: &Path, board_id: &str, lib: &Library) -> Result<BoardDir> {
    let manifest = read_manifest(target_root,board_id)?;
    let source = target_root.join(board_id).join(&manifest.snapshot);
    let bytes = fs::read(&source)?;
    ensure!(blake3::hash(&bytes).to_hex().as_str() == manifest.snapshot_hash,"snapshot integrity mismatch");
    let board = Board::from_snapshot(&bytes)?;
    ensure!(board.board_id() == board_id && board.blob_hashes().is_subset(&manifest.blobs),"snapshot does not match manifest");
    let dir = lib.dir(board_id);
    for hash in &manifest.blobs {
        if !dir.verify_blob(hash)? {
            copy_blob(&target_root.join(board_id).join("blobs").join(hash),&dir.blob_path(hash),hash)?;
        }
    }
    dir.save(&board)?;
    Ok(dir)
}
pub fn pull_missing(dir: &BoardDir, board: &Board, target_root: &Path) -> Result<usize> {
    let id = board.board_id(); ensure!(valid_id(&id),"invalid board id");
    let mut count = 0;
    for hash in board.blob_hashes() {
        if !dir.verify_blob(&hash)? {
            copy_blob(&target_root.join(&id).join("blobs").join(&hash),&dir.blob_path(&hash),&hash)?;
            count += 1;
        }
    }
    Ok(count)
}
