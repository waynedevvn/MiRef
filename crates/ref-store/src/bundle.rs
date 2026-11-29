//! Portable, single-file board bundles.
use std::{collections::BTreeSet, fs::{self, File}, io::{Read, Write}, path::Path};

use anyhow::{ensure, Context, Result};
use ref_model::Board;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use crate::{par_map, valid_hash, BoardDir, Library};

const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleInfo {
    pub id: String,
    pub title: String,
    pub image_count: usize,
    pub bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct BundleManifest {
    format_version: u32,
    id: String,
    title: String,
    created: String,
    app_version: String,
}
type ExtractedBundle = (BundleManifest, Vec<u8>, Vec<(String, NamedTempFile)>, u64);

fn manifest(dir: &BoardDir, board: &Board) -> Result<BundleManifest> {
    let metadata = dir.metadata()?;
    Ok(BundleManifest {
        format_version: FORMAT_VERSION,
        id: board.board_id(),
        title: board.title(),
        created: metadata.created,
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

fn check_entry_name(name: &str) -> Result<()> {
    let path = Path::new(name);
    ensure!(!name.is_empty() && !path.is_absolute() && !name.contains('\\'), "invalid bundle entry path: {name}");
    for component in path.components() {
        ensure!(!matches!(component, std::path::Component::ParentDir | std::path::Component::CurDir), "path traversal in bundle entry: {name}");
    }
    if let Some(hash) = name.strip_prefix("blobs/") {
        ensure!(valid_hash(hash), "invalid blob entry name: {name}");
    } else {
        ensure!(matches!(name, "miref.json" | "doc.loro" | "thumbnail.png"), "unknown bundle entry: {name}");
    }
    Ok(())
}

fn stored_options() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
}

/// Export a board without buffering image data in memory.
pub fn export_bundle(dir: &BoardDir, board: &Board, path: &Path) -> Result<()> {
    export_bundle_with_thumbnail(dir, board, path, None)
}

/// Export a board with an optional pre-rendered `thumbnail.png` entry.
pub fn export_bundle_with_thumbnail(dir: &BoardDir, board: &Board, path: &Path, thumbnail_png: Option<&[u8]>) -> Result<()> {
    let hashes = board.blob_hashes();
    let parent = path.parent().context("bundle path has no parent")?;
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    {
        let mut zip = ZipWriter::new(tmp.as_file_mut());
        let json = serde_json::to_vec(&manifest(dir, board)?)?;
        zip.start_file("miref.json", stored_options())?;
        zip.write_all(&json)?;
        zip.start_file("doc.loro", stored_options())?;
        zip.write_all(&board.export_snapshot())?;
        if let Some(thumb) = thumbnail_png {
            zip.start_file("thumbnail.png", stored_options())?;
            zip.write_all(thumb)?;
        }
        for hash in hashes {
            let source = dir.blob_path(&hash);
            ensure!(dir.verify_blob(&hash).with_context(|| format!("checking blob {hash}"))?, "missing or corrupt local blob: {hash}");
            zip.start_file(format!("blobs/{hash}"), stored_options())?;
            let mut input = File::open(source)?;
            std::io::copy(&mut input, &mut zip)?;
        }
        zip.finish()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// `with_blobs: false` checks the entry names but does not extract or hash images.
fn read_archive(path: &Path, with_blobs: bool) -> Result<ExtractedBundle> {
    let file = File::open(path).with_context(|| format!("opening bundle {}", path.display()))?;
    let bytes = file.metadata()?.len();
    let mut archive = ZipArchive::new(file)?;
    let mut names = BTreeSet::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let name = entry.name().to_owned();
        check_entry_name(&name)?;
        ensure!(names.insert(name), "duplicate bundle entry");
    }
    let mut json = Vec::new();
    archive.by_name("miref.json")?.read_to_end(&mut json).context("reading bundle manifest")?;
    let metadata: BundleManifest = serde_json::from_slice(&json).context("parsing bundle manifest")?;
    ensure!(metadata.format_version == FORMAT_VERSION, "unsupported e18ref format version {}", metadata.format_version);
    ensure!(crate::valid_id(&metadata.id), "invalid board id in bundle");
    let mut doc = Vec::new();
    archive.by_name("doc.loro")?.read_to_end(&mut doc).context("reading board document")?;
    let parsed = Board::from_snapshot(&doc).context("invalid board document")?;
    ensure!(parsed.board_id() == metadata.id, "bundle manifest and document board IDs differ");
    let hashes = if with_blobs { parsed.blob_hashes() } else { BTreeSet::new() };
    let mut blobs = Vec::new();
    for hash in hashes {
        let name = format!("blobs/{hash}");
        let mut entry = archive.by_name(&name).with_context(|| format!("missing blob {hash}"))?;
        let mut temp = NamedTempFile::new()?;
        std::io::copy(&mut entry, &mut temp)?;
        ensure!(crate::file_hash(temp.path())? == hash, "blob integrity mismatch: {hash}");
        blobs.push((hash, temp));
    }
    Ok((metadata, doc, blobs, bytes))
}

/// Import a bundle, merging the document if its board already exists.
pub fn import_bundle(path: &Path, lib: &Library) -> Result<(BoardDir, Board)> {
    let (metadata, doc, blobs, _) = read_archive(path, true)?;
    let dir = lib.dir(&metadata.id);
    let mut board = if dir.path.join("doc.loro").is_file() {
        let mut existing = dir.load()?;
        existing.import(&doc)?;
        existing
    } else {
        Board::from_snapshot(&doc)?
    };
    let batch = dir.batch()?;
    for r in par_map(&blobs, |(hash, temp)| -> Result<()> {
        if !dir.has_blob(hash) {
            ensure!(batch.put_file(temp.path())? == *hash, "blob integrity mismatch: {hash}");
        }
        Ok(())
    }) {
        r?;
    }
    batch.finish()?;
    board.commit();
    dir.save(&board)?;
    Ok((dir, board))
}

pub fn peek_bundle(path: &Path) -> Result<BundleInfo> {
    let (metadata, doc, _, bytes) = read_archive(path, false)?;
    let board = Board::from_snapshot(&doc)?;
    Ok(BundleInfo { id: metadata.id, title: metadata.title, image_count: board.blob_hashes().len(), bytes })
}

