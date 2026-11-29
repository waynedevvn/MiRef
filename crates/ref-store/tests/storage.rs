use std::{collections::BTreeSet, fs};
use chrono::{Duration, NaiveDate};
use ref_model::{Item, ItemKind};
use ref_store::{Library, backup};

#[test]
fn dedup_integrity_save_and_cached_metadata() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?; let lib = Library::open(temp.path())?;
    let (dir,mut board) = lib.create("Images",None)?;
    let png = b"\x89PNG\r\n\x1a\nexample";
    let hash = dir.put_blob_bytes(png)?;
    assert_eq!(hash,dir.put_blob_bytes(png)?);
    let source = temp.path().join("source.png"); fs::write(&source,png)?;
    assert_eq!(hash,dir.put_blob_file(&source)?);
    assert_eq!(fs::read_dir(dir.path.join("blobs"))?.count(),1);
    assert!(dir.verify_blob(&hash)?);
    let item = Item::new(ItemKind::Image { hash: hash.clone(), w: 10, h: 20, name: "image".into() });
    board.upsert(&item); board.set_title("Updated"); dir.save(&board)?;
    assert_eq!(dir.load()?.items(),board.items()); assert!(dir.missing_blobs(&board).is_empty());
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(dir.path.join("board.json"))?)?;
    assert_eq!(meta["blob_ext"][&hash],"png"); assert_eq!(lib.list()?[0].title,"Updated");
    fs::write(dir.blob_path(&hash),b"corrupt")?; assert!(!dir.verify_blob(&hash)?);
    dir.put_blob_bytes(png)?; assert!(dir.verify_blob(&hash)?);
    fs::remove_file(dir.blob_path(&hash))?; assert_eq!(dir.missing_blobs(&board),vec![hash]);
    lib.delete(&board.board_id())?; assert!(lib.list()?.is_empty());
    assert!(lib.delete("../escape").is_err());
    Ok(())
}
#[test]
fn incremental_backup_restore_pull_and_failure_marker() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?; let lib = Library::open(temp.path().join("local"))?;
    let target = temp.path().join("drive"); let (dir,mut board) = lib.create("Backup",None)?;
    let hash = dir.put_blob_bytes(b"image data")?;
    board.upsert(&Item::new(ItemKind::Image { hash: hash.clone(), w:1,h:1,name:"a".into() })); board.commit();
    let today = NaiveDate::from_ymd_opt(2026,11,16).unwrap();
    let report = backup::run(&dir,&board,&target,today)?;
    assert_eq!((report.uploaded,report.skipped,report.bytes),(1,0,10)); assert!(report.snapshot.is_file());
    let blob = target.join(board.board_id()).join("blobs").join(&hash);
    let modified = fs::metadata(&blob)?.modified()?;
    let report = backup::run(&dir,&board,&target,today)?;
    assert_eq!((report.uploaded,report.skipped,report.bytes),(0,1,0)); assert_eq!(fs::metadata(&blob)?.modified()?,modified);
    assert_eq!(backup::last_backup(&target,&board.board_id()),Some(today));
    let orphan = dir.put_blob_bytes(b"unreferenced asset")?;
    let report = backup::run(&dir,&board,&target,today)?;
    assert_eq!((report.uploaded,report.skipped),(1,1));
    let recovered_lib = Library::open(temp.path().join("restored"))?;
    let recovered = backup::restore(&target,&board.board_id(),&recovered_lib)?;
    assert_eq!(recovered.load()?.items(),board.items()); assert!(recovered.verify_blob(&hash)?);
    assert!(recovered.verify_blob(&orphan)?);
    fs::remove_file(recovered.blob_path(&hash))?;
    assert_eq!(backup::pull_missing(&recovered,&board,&target)?,1);
    assert_eq!(backup::pull_missing(&recovered,&board,&target)?,0);
    fs::write(recovered.blob_path(&hash),b"bad")?;
    assert_eq!(backup::pull_missing(&recovered,&board,&target)?,1);
    // A missing local source must leave the previous completion marker untouched.
    let manifest = target.join(board.board_id()).join("manifest.json"); let previous = fs::read(&manifest)?;
    board.upsert(&Item::new(ItemKind::Image { hash: "a".repeat(64),w:1,h:1,name:"missing".into() })); board.commit();
    assert!(backup::run(&dir,&board,&target,today+Duration::days(1)).is_err());
    assert_eq!(fs::read(manifest)?,previous);
    assert_eq!(backup::last_backup(&target,&board.board_id()),Some(today));
    assert!(!backup::is_due(today.and_hms_opt(17,59,0).unwrap(),None,18));
    assert!(backup::is_due(today.and_hms_opt(18,0,0).unwrap(),None,18));
    assert!(!backup::is_due(today.and_hms_opt(19,0,0).unwrap(),Some(today),18));
    assert!(backup::elect(&["b".into(),"a".into()],"a")); assert!(!backup::elect(&[],"a"));
    let snapshot = target.join(board.board_id()).join(format!("doc-{today}.loro"));
    fs::write(snapshot,b"damaged snapshot")?;
    assert_eq!(backup::last_backup(&target,&board.board_id()),None);
    let empty_lib = Library::open(temp.path().join("bad-restore"))?;
    assert!(backup::restore(&target,&board.board_id(),&empty_lib).is_err());
    Ok(())
}
#[test]
fn retention_keeps_thirty_latest_and_first_available_per_month() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?; let lib = Library::open(temp.path().join("local"))?;
    let (dir,board) = lib.create("Retention",None)?; let target = temp.path().join("drive");
    let start = NaiveDate::from_ymd_opt(2026,8,1).unwrap();
    for i in 0..100 { backup::run(&dir,&board,&target,start+Duration::days(i))?; }
    let names: BTreeSet<_> = fs::read_dir(target.join(board.board_id()))?.filter_map(|e|e.ok()).filter_map(|e|e.file_name().to_str().map(str::to_owned)).filter(|n|n.ends_with(".loro")).collect();
    let mut expected: BTreeSet<_> = (70..100).map(|i|format!("doc-{}.loro",start+Duration::days(i))).collect();
    for date in ["2026-08-01","2026-09-01","2026-10-01","2026-11-01"] { expected.insert(format!("doc-{date}.loro")); }
    assert_eq!(names,expected);
    Ok(())
}

#[test]
fn replaces_while_the_previous_file_is_open() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let lib = Library::open(temp.path())?;
    let (dir, board) = lib.create("Open", None)?;
    let held = std::fs::File::open(dir.path.join("doc.loro"))?;
    dir.save(&board)?;
    drop(held);
    assert_eq!(dir.load()?.title(), "Open");
    let target = temp.path().join("Shared drives").join("E18 Ref");
    let today = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
    backup::run(&dir, &board, &target, today)?;
    assert_eq!(backup::last_backup(&target, &board.board_id()), Some(today));
    Ok(())
}
#[test]
fn blob_batch_publishes_only_on_finish_and_dedups() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?; let lib = Library::open(temp.path())?;
    let (dir,_) = lib.create("Batch",None)?;
    let blobs: Vec<Vec<u8>> = (0..40u8).map(|i| { let mut b = b"\x89PNG\r\n\x1a\n".to_vec(); b.push(i % 10); b }).collect();
    let count = || fs::read_dir(dir.path.join("blobs")).unwrap().flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.')).count();
    // dropped without finish: nothing published, temp files removed
    { let batch = dir.batch()?; batch.put_bytes(&blobs[0])?; }
    assert_eq!(fs::read_dir(dir.path.join("blobs"))?.count(),0);
    let batch = dir.batch()?;
    let hashes = ref_store::par_map(&blobs, |b| batch.put_bytes(b));
    assert_eq!(count(),0, "nothing visible before finish");
    batch.finish()?;
    let hashes: Vec<String> = hashes.into_iter().collect::<anyhow::Result<_>>()?;
    assert_eq!(hashes.iter().collect::<BTreeSet<_>>().len(),10);
    assert_eq!(fs::read_dir(dir.path.join("blobs"))?.count(),10, "one file per hash, no temp files left");
    for h in &hashes { assert!(dir.verify_blob(h)?); }
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(dir.path.join("board.json"))?)?;
    assert_eq!(meta["blob_ext"][&hashes[3]],"png");
    Ok(())
}

#[test]
fn cleanup_unreferenced_blobs_preserves_live_source_versions_and_extra() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let lib = Library::open(temp.path())?;
    let (dir, mut board) = lib.create("Shrink", None)?;

    let live_bytes = b"\x89PNG\r\n\x1a\nlive-image-bytes";
    let src_bytes = b"pur-import-source";
    let ver_bytes = b"\x89PNG\r\n\x1a\nversion-kept-image";
    let undo_bytes = b"\x89PNG\r\n\x1a\nundo-kept-image";
    let orphan_bytes = vec![9u8; 3000];

    let h_live = dir.put_blob_bytes(live_bytes)?;
    let h_src = dir.put_blob_bytes(src_bytes)?;
    let h_ver = dir.put_blob_bytes(ver_bytes)?;
    let h_undo = dir.put_blob_bytes(undo_bytes)?;
    let h_orphan = dir.put_blob_bytes(&orphan_bytes)?;

    let live_item = Item::new(ItemKind::Image { hash: h_live.clone(), w: 10, h: 10, name: "live.png".into() });
    let deleted_item = Item::new(ItemKind::Image { hash: h_orphan.clone(), w: 10, h: 10, name: "gone.png".into() });
    board.upsert(&live_item);
    board.upsert(&deleted_item);
    board.set_pur_source(&h_src);
    board.commit();
    board.remove(&deleted_item.id);
    board.commit();
    dir.save(&board)?;

    // Save a version snapshot referencing h_ver.
    fs::create_dir_all(dir.path.join("versions"))?;
    fs::write(
        dir.path.join("versions").join("0000000000001-0.json"),
        serde_json::to_vec(&serde_json::json!({ "items": [{ "asset": h_ver }] }))?,
    )?;

    let before = dir.disk_usage();
    let extra = BTreeSet::from([h_undo.clone()]);
    let report = dir.cleanup_unreferenced_blobs(&board, &extra)?;
    assert_eq!(report.removed, 1);
    assert_eq!(report.bytes_freed, orphan_bytes.len() as u64);
    assert!(dir.has_blob(&h_live));
    assert!(dir.has_blob(&h_src));
    assert!(dir.has_blob(&h_ver));
    assert!(dir.has_blob(&h_undo));
    assert!(!dir.has_blob(&h_orphan));
    assert!(dir.disk_usage() <= before - orphan_bytes.len() as u64);

    // Corrupt version JSON aborts without removing blobs.
    let h_orphan2 = dir.put_blob_bytes(b"another-orphan")?;
    fs::write(dir.path.join("versions").join("0000000000002-0.json"), b"{invalid")?;
    assert!(dir.cleanup_unreferenced_blobs(&board, &extra).is_err());
    assert!(dir.has_blob(&h_orphan2));
    Ok(())
}

#[test]
fn write_survives_simulated_rename_failure_without_truncating() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let target = temp.path().join("doc.loro");
    let initial = b"original-precious-board-snapshot-0123456789";
    fs::write(&target, initial)?;

    // Persistent SMB-like PermissionDenied on rename retries, then falls back to copy-over.
    let mut attempts = 0usize;
    ref_store::atomic_write_with_rename(&target, b"shorter-updated-snapshot", |_, _| {
        attempts += 1;
        Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "SMB sharing violation"))
    })?;
    assert!(attempts >= 2);
    assert_eq!(fs::read(&target)?, b"shorter-updated-snapshot");
    assert_eq!(fs::read_dir(temp.path())?.count(), 1, "temp file cleaned up");

    // When both rename and copy-over fail (target read-only), target stays intact and untruncated.
    let mut perms = fs::metadata(&target)?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(&target, perms)?;
    let res = ref_store::atomic_write_with_rename(&target, b"must-not-truncate", |_, _| {
        Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "SMB locked"))
    });
    let mut restore = fs::metadata(&target)?.permissions();
    restore.set_readonly(false);
    let _ = fs::set_permissions(&target, restore);
    assert!(res.is_err());
    assert_eq!(fs::read(&target)?, b"shorter-updated-snapshot");
    assert_eq!(fs::read_dir(temp.path())?.count(), 1, "failed temp file cleaned up");
    Ok(())
}
