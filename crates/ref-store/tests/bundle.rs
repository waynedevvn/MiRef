use std::{fs, io::Write};

use ref_model::{Item, ItemKind};
use ref_store::{bundle, Library};
use tempfile::tempdir;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

fn rewrite_with_blob(path: &std::path::Path, blob: &[u8]) -> anyhow::Result<()> {
    let input = fs::File::open(path)?;
    let mut archive = ZipArchive::new(input)?;
    let output = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let mut writer = ZipWriter::new(output.reopen()?);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_owned();
        writer.start_file(name.clone(), options)?;
        if name.starts_with("blobs/") {
            writer.write_all(blob)?;
        } else {
            std::io::copy(&mut entry, &mut writer)?;
        }
    }
    writer.finish()?;
    fs::copy(output.path(), path)?;
    Ok(())
}

#[test]
fn roundtrip_and_peek() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let lib = Library::open(temp.path().join("lib"))?;
    let (dir, mut board) = lib.create("Bundle", None)?;
    let hash = dir.put_blob_bytes(b"image")?;
    board.upsert(&Item::new(ItemKind::Image { hash, w: 1, h: 2, name: "x".into() }));
    board.commit();
    let path = temp.path().join("board.mir");
    bundle::export_bundle(&dir, &board, &path)?;
    let info = bundle::peek_bundle(&path)?;
    assert_eq!((info.id, info.title, info.image_count), (board.board_id(), "Bundle".into(), 1));
    let other = Library::open(temp.path().join("other"))?;
    let (_, imported) = bundle::import_bundle(&path, &other)?;
    assert_eq!(imported.items(), board.items());
    assert!(other.dir(&board.board_id()).verify_blob(&board.blob_hashes().into_iter().next().unwrap())?);
    Ok(())
}

#[test]
fn import_merges_existing_board() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let source = Library::open(temp.path().join("source"))?;
    let (dir, mut original) = source.create("Merge", None)?;
    original.upsert(&Item::new(ItemKind::Text { text: "from bundle".into(), size: 12., color: [1, 2, 3, 4], bold: false, background: None, box_size: None, fmt: Default::default() }));
    original.commit();
    let path = temp.path().join("merge.mir");
    bundle::export_bundle(&dir, &original, &path)?;
    let target = Library::open(temp.path().join("target"))?;
    let (_, mut concurrent) = target.create("Merge", None)?;
    // Keep the same ID so import takes the merge path.
    target.delete(&concurrent.board_id())?;
    let target_dir = target.dir(&original.board_id());
    fs::create_dir_all(&target_dir.path)?;
    concurrent = ref_model::Board::new(&original.board_id(), "Merge");
    concurrent.upsert(&Item::new(ItemKind::Text { text: "concurrent".into(), size: 10., color: [4, 3, 2, 1], bold: true, background: None, box_size: None, fmt: Default::default() }));
    concurrent.commit();
    target_dir.save(&concurrent)?;
    let (_, merged) = bundle::import_bundle(&path, &target)?;
    assert_eq!(merged.items().len(), 2);
    Ok(())
}

#[test]
fn rejects_corrupt_blob_and_traversal_entry() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let lib = Library::open(temp.path().join("lib"))?;
    let (dir, mut board) = lib.create("Bad", None)?;
    let hash = dir.put_blob_bytes(b"valid")?;
    board.upsert(&Item::new(ItemKind::Image { hash, w: 1, h: 1, name: "x".into() }));
    board.commit();
    let corrupt = temp.path().join("corrupt.mir");
    bundle::export_bundle(&dir, &board, &corrupt)?;
    rewrite_with_blob(&corrupt, b"bad")?;
    let destination = Library::open(temp.path().join("destination"))?;
    assert!(bundle::import_bundle(&corrupt, &destination).is_err());

    let traversal = temp.path().join("traversal.mir");
    let file = fs::File::create(&traversal)?;
    let mut writer = ZipWriter::new(file);
    writer.start_file("../escape", SimpleFileOptions::default())?;
    writer.write_all(b"x")?;
    writer.finish()?;
    assert!(bundle::peek_bundle(&traversal).is_err());
    Ok(())
}

#[test]
fn bundle_with_thumbnail_imports_and_peeks() -> anyhow::Result<()> {
    let temp = tempdir()?;
    let lib = Library::open(temp.path().join("lib"))?;
    let (dir, mut board) = lib.create("ThumbBoard", None)?;
    let hash = dir.put_blob_bytes(b"img")?;
    board.upsert(&Item::new(ItemKind::Image { hash, w: 10, h: 10, name: "a".into() }));
    board.commit();
    let path = temp.path().join("with-thumb.mir");
    let fake_png = b"\x89PNG\r\n\x1a\nplaceholder";
    bundle::export_bundle_with_thumbnail(&dir, &board, &path, Some(fake_png))?;
    let mut archive = ZipArchive::new(fs::File::open(&path)?)?;
    assert!(archive.by_name("thumbnail.png").is_ok());
    drop(archive);
    let info = bundle::peek_bundle(&path)?;
    assert_eq!((info.id, info.title, info.image_count), (board.board_id(), "ThumbBoard".into(), 1));
    let other = Library::open(temp.path().join("other"))?;
    let (_, imported) = bundle::import_bundle(&path, &other)?;
    assert_eq!(imported.items(), board.items());
    Ok(())
}
