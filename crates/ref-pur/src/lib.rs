//! PureRef `.pur` reader (2.x and 1.x) and writer (2.1 layout).
//! See `FORMAT.md` for the byte-level notes.
//!
//! Geometry convention (same as the MiRef app):
//! * `PurImage.x/y` is the world top-left of the *unrotated, cropped* box;
//!   the box is `w·crop_w·|scale_x|` × `h·crop_h·|scale_y|` and rotates by
//!   `rotation` degrees (clockwise on screen, y down) about its centre.
//!   A negative scale is a mirror on that local axis, applied before rotation.
//! * `PurText.x/y` is the world top-left of the note box and `w/h` its size
//!   (PureRef 2 stores the box size and anchors the box at its centre).

use anyhow::{Context, Result, bail};
#[cfg(feature = "native")]
use std::fs;
#[cfg(feature = "native")]
use std::path::Path;

#[cfg(all(target_arch = "wasm32", not(feature = "native")))]
mod browser_sqlite;
pub mod clipboard;
mod geom;
mod html;
mod metrics;
#[cfg(feature = "native")]
mod patch;
pub mod look;
pub mod probe;
#[cfg(feature = "native")]
pub mod decode;
mod v1;
mod v2;
#[cfg(feature = "native")]
mod write_v2;
pub use clipboard::{
    ClipboardGroup, ClipboardImage, ClipboardScene, composite_crop_rect, is_http_url, parse_clipboard,
};
pub use geom::Aff as PurAffine;

/// Qt affine order `[m11, m12, m21, m22, dx, dy]`. Local matrices are
/// authoritative when explicitly edited; world matrices are read-time facts.
#[derive(Debug, Clone, PartialEq)]
pub struct PurSceneItem {
    pub parent_id: i64,
    pub name: Option<String>,
    pub local: [f64; 6],
    pub world: [f64; 6],
    pub sort_order: Vec<u8>,
    pub z: f64,
    pub children: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PurImage {
    /// Stable `items_images.id` row identity when read from PureRef 2.
    pub source_id: Option<i64>,
    pub bytes: Vec<u8>,
    pub ext: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation: f64,
    /// normalised x, y, w, h of the source image; `None` = uncropped
    pub crop: Option<[f32; 4]>,
    pub z: f64,
    pub grayscale: bool,
    /// false = layout unknown (a warning says why)
    pub placed: bool,
    /// original file path or URL PureRef recorded ("" = unknown)
    pub source: String,
    pub origin: String,
    pub source_path: String,
    pub opacity: f64,
    pub locked: bool,
    pub comment: Option<String>,
    pub playback_state: i64,
    pub playback_frame: i64,
    pub playback_speed: f64,
    pub smooth: bool,
}
/// A run of note characters with one style (PureRef rich text).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PurRun {
    /// number of `char`s of `PurText.text`
    pub len: u32,
    /// world px (note scale applied)
    pub size: f32,
    pub color: [u8; 4],
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// CSS font weight (400 normal, 700 bold)
    pub weight: u16,
    /// font family; empty = PureRef's default (Open Sans)
    pub font: String,
    pub highlight: Option<[u8; 4]>,
    /// extra letter spacing, world px
    pub spacing: f32,
}
/// Paragraph style; one per `'\n'`-separated line of `PurText.text`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PurPara {
    /// 0 left, 1 centre, 2 right, 3 justify
    pub align: u8,
    /// margins and indent in world px; Qt collapses touching margins (max)
    pub top: f32,
    pub bottom: f32,
    pub indent: f32,
    /// factor of the natural line height, 0 = natural
    pub line_height: f32,
}
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PurText {
    /// Stable `items_notes.id`/`items.id` identity when read from PureRef 2.
    pub source_id: Option<i64>,
    pub text: String,
    /// world top-left of the note box
    pub x: f64,
    pub y: f64,
    /// note box size in world units (the wrap width is `w - 2·padding`)
    pub w: f64,
    pub h: f64,
    /// font size in world px (dominant run, note scale applied)
    pub size: f32,
    pub color: [u8; 4],
    /// Note background (box fill), when PureRef stores one.
    pub background: Option<[u8; 4]>,
    /// Whether the dominant rich-text run is bold.
    pub bold: bool,
    /// True only when the source supplied a fixed QSizeF box. False means natural text size.
    pub fixed_size: bool,
    /// Exact local QSizeF axes, including -1 auto axes. Overrides the legacy
    /// `fixed_size` flag when explicitly changed or creating a note.
    pub fixed_dimensions: Option<[f64; 2]>,
    /// stacking order, shared with `PurImage.z`
    pub z: f64,
    /// character runs covering `text` (empty = one run of size/color/bold)
    pub runs: Vec<PurRun>,
    /// paragraph styles (empty = all default)
    pub paras: Vec<PurPara>,
    /// inner x margin between box and text (note style × scale)
    pub padding: f64,
    /// inner top/bottom margin (note style × scale); 0 = same as `padding`
    pub pad_y: f64,
    /// Original note-local → world scale, separate from HTML font sizes.
    /// Geometry and styles above remain world units; None means scale 1.
    pub source_scale: Option<f64>,
    /// PureRef items_notes.style: false = comfortable (0), true = compact (1).
    pub compact: bool,
    /// Original Qt rich-text HTML. Keep this when editing only geometry or
    /// other fields so unrelated markup is not regenerated.
    pub raw_html: Option<String>,
    pub opacity: f64,
    pub locked: bool,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PurGroup {
    pub source_id: Option<i64>,
    pub name: String,
    pub parent_id: Option<i64>,
    pub opacity: f64,
    pub locked: bool,
    pub comment: Option<String>,
    pub background: Option<[u8; 4]>,
    pub lock_mode: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PurDrawing {
    pub source_id: Option<i64>,
    pub name: String,
    pub parent_id: Option<i64>,
    pub opacity: f64,
    pub locked: bool,
    pub comment: Option<String>,
    /// Opaque PureRef QPainter stroke payload. Native adapters may decode it.
    pub strokes: Vec<u8>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct PurBoard {
    pub version: String,
    pub images: Vec<PurImage>,
    pub texts: Vec<PurText>,
    pub groups: Vec<PurGroup>,
    pub drawings: Vec<PurDrawing>,
    /// Full hierarchy and affine state keyed by stable source ID. For a new
    /// item an explicit unused source_id may be used to refer to its parent.
    pub scene: std::collections::BTreeMap<i64, PurSceneItem>,
    pub warnings: Vec<String>,
}

/// Validation facts gathered from the PureRef container before decoding it.
/// These are deliberately separate from `warnings`: callers can reject a
/// damaged source while still inspecting the decoded scene.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntegrityReport {
    pub checksum_present: bool,
    pub checksum_valid: Option<bool>,
    pub header_valid: bool,
    pub schema_valid: bool,
    pub missing_columns: Vec<String>,
    pub unknown_tables: Vec<String>,
    pub unknown_columns: Vec<String>,
}

/// A loss-preserving view of a source document. The original bytes are kept
/// so an untouched document can be copied without rebuilding its SQLite
/// database (and therefore without dropping columns or private tables).
#[derive(Debug, Clone)]
pub struct LosslessBoard {
    pub board: PurBoard,
    pub integrity: IntegrityReport,
    source: Vec<u8>,
    source_board: PurBoard,
}

impl LosslessBoard {
    pub fn board_mut(&mut self) -> &mut PurBoard {
        &mut self.board
    }
    pub fn source_bytes(&self) -> &[u8] {
        &self.source
    }
    pub fn integrity(&self) -> &IntegrityReport {
        &self.integrity
    }
}

/// Read a PureRef 2.x (SQLite) or 1.x (QDataStream) board.
#[cfg(feature = "native")]
pub fn read(path: &Path) -> Result<PurBoard> {
    let data = fs::read(path).with_context(|| format!("read PureRef file {}", path.display()))?;
    let mut board = read_bytes(&data)?;
    resolve_linked(&mut board, path.parent());
    Ok(board)
}

/// Read while retaining the exact source container and validation facts.
#[cfg(feature = "native")]
pub fn read_lossless(path: &Path) -> Result<LosslessBoard> {
    let source = fs::read(path).with_context(|| format!("read PureRef file {}", path.display()))?;
    let integrity = v2::integrity(&source).unwrap_or_default();
    let mut board = read_bytes(&source)?;
    resolve_linked(&mut board, path.parent());
    Ok(LosslessBoard {
        source,
        source_board: board.clone(),
        board,
        integrity,
    })
}

#[cfg(feature = "native")]
fn resolve_linked(board: &mut PurBoard, base: Option<&Path>) {
    for im in &mut board.images {
        if !im.bytes.is_empty() {
            continue;
        }
        let source = im
            .source_path
            .strip_prefix("file://")
            .unwrap_or(&im.source_path);
        if source.contains("://") {
            board.warnings.push(format!(
                "image {:?}: remote resource not fetched: {}",
                im.source_id, source
            ));
            continue;
        }
        let path = Path::new(source);
        if source.is_empty() {
            board.warnings.push(format!(
                "image {:?}: empty resource has no source path",
                im.source_id
            ));
            continue;
        }
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(base) = base {
            base.join(path)
        } else {
            board.warnings.push(format!(
                "image {:?}: relative linked resource needs board path: {}",
                im.source_id, source
            ));
            continue;
        };
        match fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => im.bytes = bytes,
            Ok(_) => board.warnings.push(format!(
                "image {:?}: linked resource is empty: {}",
                im.source_id,
                path.display()
            )),
            Err(e) => board.warnings.push(format!(
                "image {:?}: linked resource unavailable: {} ({e})",
                im.source_id,
                path.display()
            )),
        }
    }
}

/// Rehydrate a native adapter's persisted source snapshot without requiring
/// the original path to exist (important for portable Windows project files).
#[cfg(feature = "native")]
pub fn read_lossless_bytes(source: Vec<u8>) -> Result<LosslessBoard> {
    let integrity = v2::integrity(&source).unwrap_or_default();
    let mut board = read_bytes(&source)?;
    resolve_linked(&mut board, None);
    Ok(LosslessBoard {
        source,
        source_board: board.clone(),
        board,
        integrity,
    })
}

/// Save a lossless view. Unchanged documents are copied byte-for-byte. PureRef
/// 2 edits patch only changed SQLite columns by stable source ID, retaining
/// opaque rows and deleting removed typed items. Edited 1.x sources become 2.1.
#[cfg(feature = "native")]
pub fn write_lossless(path: &Path, value: &LosslessBoard) -> Result<()> {
    let bytes = if value.board == value.source_board {
        value.source.clone()
    } else {
        if v2::sqlite_offset(&value.source).is_some() {
            patch::write(&value.source, &value.source_board, &value.board)?
        } else {
            write_v2::write(&value.board)?
        }
    };
    write_atomic(path, &bytes)
}

/// One group in a group tree passed to [`write_v2_bytes`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurGroupSpec {
    pub name: String,
    /// Index of the parent group in the slice passed to [`write_v2_bytes`], or `None` for top-level.
    pub parent: Option<usize>,
    /// Direct member item `source_id`s belonging to this group.
    pub members: Vec<i64>,
    pub background: Option<[u8; 4]>,
}

/// Build a new PureRef 2.1 file in memory. Items keep the source IDs set on
/// `board`; each [`PurGroupSpec`] becomes a PureRef group with an identity
/// transform, preserving nesting, names and backgrounds without moving member world transforms.
#[cfg(feature = "native")]
pub fn write_v2_bytes(board: &PurBoard, groups: &[PurGroupSpec]) -> Result<Vec<u8>> {
    write_v2_bytes_with_thumbnail(board, groups, None)
}

/// [`write_v2_bytes`] that also stores a JPEG/PNG `thumbnail` in `metadata.thumbnail` and in
/// the container header, where Explorer/Finder-style previewers read it.
#[cfg(feature = "native")]
pub fn write_v2_bytes_with_thumbnail(
    board: &PurBoard,
    groups: &[PurGroupSpec],
    thumbnail: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let flat = write_v2::write_with_thumbnail(board, thumbnail)?;
    if groups.is_empty() {
        return Ok(flat);
    }
    for (i, g) in groups.iter().enumerate() {
        let mut cur = g.parent;
        let mut seen = std::collections::HashSet::from([i]);
        while let Some(p) = cur {
            anyhow::ensure!(p < groups.len(), "group {i} parent {p} out of range");
            anyhow::ensure!(seen.insert(p), "cycle in group tree at {p}");
            cur = groups[p].parent;
        }
    }
    // Group the written items through the same patch path a PureRef edit takes:
    // the flat file's scene already holds every item's world transform.
    let mut value = read_lossless_bytes(flat)?;
    let valid_members: Vec<Vec<i64>> = groups
        .iter()
        .map(|g| {
            g.members
                .iter()
                .copied()
                .filter(|id| value.board.scene.contains_key(id))
                .collect()
        })
        .collect();
    let mut keep: Vec<bool> = valid_members.iter().map(|m| !m.is_empty()).collect();
    loop {
        let mut changed = false;
        for (i, g) in groups.iter().enumerate() {
            if keep[i]
                && let Some(p) = g.parent
                && !keep[p]
            {
                keep[p] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    if !keep.iter().any(|&k| k) {
        return Ok(value.source);
    }
    let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut next = value.board.scene.keys().max().map_or(0, |id| id + 1);
    let mut group_id: Vec<Option<i64>> = vec![None; groups.len()];
    for i in 0..groups.len() {
        if keep[i] {
            group_id[i] = Some(next);
            next += 1;
        }
    }
    let mut children = valid_members.clone();
    for (i, g) in groups.iter().enumerate() {
        if let (Some(id), Some(p)) = (group_id[i], g.parent) {
            children[p].push(id);
        }
    }
    for (i, g) in groups.iter().enumerate() {
        let Some(id) = group_id[i] else { continue };
        let parent_id = g.parent.and_then(|p| group_id[p]).unwrap_or(-1);
        for member in &valid_members[i] {
            let item = value.board.scene.get_mut(member).expect("member is in the scene");
            item.parent_id = id;
            // Every ancestor group keeps an identity transform, so local equals world.
            item.local = item.world;
        }
        value.board.groups.push(PurGroup {
            source_id: Some(id),
            name: g.name.clone(),
            parent_id: Some(parent_id),
            opacity: 1.0,
            background: g.background,
            ..Default::default()
        });
        value.board.scene.insert(
            id,
            PurSceneItem {
                parent_id,
                name: Some(g.name.clone()),
                local: identity,
                world: identity,
                sort_order: vec![],
                z: 0.0,
                children: children[i].clone(),
            },
        );
    }
    patch::write(&value.source, &value.source_board, &value.board)
}

/// Write bytes using a sibling temporary file and a `.bak` protection copy.
#[cfg(feature = "native")]
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".miref-save-")
        .tempfile_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    if path.exists() {
        anyhow::ensure!(
            path.is_file(),
            "save destination is not a file: {}",
            path.display()
        );
        let mut name = path.as_os_str().to_os_string();
        name.push(".bak");
        let bak = std::path::PathBuf::from(name);
        let mut backup = tempfile::Builder::new()
            .prefix(".miref-backup-")
            .tempfile_in(parent)?;
        std::io::copy(&mut fs::File::open(path)?, backup.as_file_mut())?;
        backup.as_file().sync_all()?;
        backup
            .persist(&bak)
            .map_err(|e| e.error)
            .with_context(|| format!("protect {}", path.display()))?;
    }
    // tempfile uses atomic rename on Unix and MoveFileExW(REPLACE_EXISTING)
    // on Windows. The old destination is never renamed out of the way.
    tmp.persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

/// Like [`read`], from memory.
pub fn read_bytes(data: &[u8]) -> Result<PurBoard> {
    if data.len() < 32 {
        bail!("file is too small to be a PureRef document");
    }
    if let Some(off) = v2::sqlite_offset(data) {
        #[cfg(any(feature = "native", target_arch = "wasm32"))]
        return v2::read(data, off);
        // A build without a SQLite backend (e.g. the Explorer thumbnail DLL) reads only the header.
        #[cfg(not(any(feature = "native", target_arch = "wasm32")))]
        {
            let _ = off;
            bail!("reading PureRef 2 scenes needs the native feature");
        }
    }
    let (ver, _) = geom::qstring(data, 0).context("not a PureRef file (no version string)")?;
    if ver.starts_with("1.") {
        return v1::read(data);
    }
    bail!("unsupported PureRef layout (version string {ver:?})")
}

fn is_jpeg_or_png(b: &[u8]) -> bool {
    b.starts_with(&[0xFF, 0xD8, 0xFF]) || b.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// The preview thumbnail of a `.pur`: the JPEG/PNG in a 2.x container header, or the first PNG
/// of a 1.x file. `None` when the file has none (empty header thumbnail, unknown layout).
pub fn extract_thumbnail_bytes(data: &[u8]) -> Option<Vec<u8>> {
    thumbnail_in(data, true)
}

/// [`extract_thumbnail_bytes`] for a leading slice of the file (a shell previewer reads a bounded
/// prefix instead of a whole multi-hundred-MB board). A 1.x file only yields a PNG that lies
/// entirely inside the prefix.
pub fn extract_thumbnail_from_prefix(prefix: &[u8]) -> Option<Vec<u8>> {
    thumbnail_in(prefix, false)
}

fn thumbnail_in(data: &[u8], whole: bool) -> Option<Vec<u8>> {
    let v2_header = if whole {
        v2::sqlite_offset(data).map(|off| data.len() - off)
    } else {
        let (ver, _) = geom::short_qstring(data, 0).ok()?;
        // 2.0 carries no thumbnail QByteArray after the checksum.
        (ver.starts_with("2.") && ver != "2.0").then_some(usize::MAX)
    };
    if let Some(header) = v2_header {
        let (ver, p) = geom::short_qstring(data, 0).ok()?;
        if ver == "2.0" {
            return None;
        }
        let (_, app_end) = geom::short_qstring(data, p.checked_add(12)?).ok()?;
        let (_, checksum_end) = geom::short_qstring(data, app_end).ok()?;
        let n = geom::u32_at(data, checksum_end).ok()?;
        if n == u32::MAX || n > MAX_THUMBNAIL_BYTES {
            return None;
        }
        let n = n as usize;
        let end = checksum_end.checked_add(4)?.checked_add(n)?;
        // The header (everything moved behind the database) must hold the whole thumbnail.
        if end > header {
            return None;
        }
        let t = data.get(checksum_end + 4..end)?;
        return (n > 0 && is_jpeg_or_png(t)).then(|| t.to_vec());
    }
    let sig = b"\x89PNG\r\n\x1a\n";
    let at = data.windows(8).position(|w| w == sig)?;
    let len = geom::png_len(data, at).ok()?;
    let png = data.get(at..at.checked_add(len)?)?;
    (png.len() <= MAX_THUMBNAIL_BYTES as usize).then(|| png.to_vec())
}

/// Largest preview thumbnail [`extract_thumbnail_bytes`] will copy out of a file.
const MAX_THUMBNAIL_BYTES: u32 = 16 * 1024 * 1024;

/// Serialize a board in the PureRef 1.x layout (PNG-only; an upright, non-grayscale PNG passes
/// through byte for byte, anything else is re-encoded upright).
pub fn write_v1_bytes(board: &PurBoard) -> Result<Vec<u8>> {
    v1::write(board)
}

/// Write a PureRef 2.1 board, retaining rich text, note style and image flags.
#[cfg(feature = "native")]
pub fn write(path: &Path, board: &PurBoard) -> Result<()> {
    let bytes = write_v2::write(board)?;
    write_atomic(path, &bytes)
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn new_file_groups_keep_member_positions() {
        let note = |id: i64, x: f64| PurText {
            source_id: Some(id),
            text: format!("note {id}"),
            x,
            y: 40.0,
            w: 120.0,
            h: 60.0,
            size: 20.0,
            opacity: 1.0,
            ..Default::default()
        };
        let board = PurBoard {
            version: String::new(),
            images: vec![],
            texts: vec![note(1, 10.0), note(2, 300.0), note(3, 600.0), note(4, 900.0)],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        let flat = read_bytes(&write_v2_bytes(&board, &[]).unwrap()).unwrap();
        let specs = vec![
            PurGroupSpec { name: "Mood".into(), parent: None, members: vec![3], background: Some([10, 20, 30, 128]) },
            PurGroupSpec { name: "Sub".into(), parent: Some(0), members: vec![1, 2], background: None },
        ];
        let grouped = read_bytes(&write_v2_bytes(&board, &specs).unwrap()).unwrap();
        assert_eq!(grouped.groups.len(), 2);
        let mood = grouped.groups.iter().find(|g| g.name == "Mood").unwrap();
        let sub = grouped.groups.iter().find(|g| g.name == "Sub").unwrap();
        assert_eq!(mood.background, specs[0].background);
        assert_eq!(sub.background, specs[1].background);
        let mood_id = mood.source_id.unwrap();
        let sub_id = sub.source_id.unwrap();
        assert_eq!(grouped.scene[&mood_id].parent_id, -1);
        assert_eq!(grouped.scene[&sub_id].parent_id, mood_id);
        assert_eq!(grouped.scene[&1].parent_id, sub_id);
        assert_eq!(grouped.scene[&2].parent_id, sub_id);
        assert_eq!(grouped.scene[&3].parent_id, mood_id);
        assert_eq!(grouped.scene[&4].parent_id, -1);
        for id in [1, 2, 3, 4] {
            assert_eq!(grouped.scene[&id].world, flat.scene[&id].world, "item {id} moved");
        }
    }

    #[test]
    fn lossless_unchanged_save_preserves_opaque_source_and_reports_checksum() {
        let bytes = write_v2::write(&PurBoard {
            version: String::new(),
            images: vec![],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        })
        .unwrap();
        let path =
            std::env::temp_dir().join(format!("ref-pur-lossless-{}.pur", std::process::id()));
        fs::write(&path, &bytes).unwrap();
        let value = read_lossless(&path).unwrap();
        assert_eq!(value.source_bytes(), bytes.as_slice());
        assert_eq!(value.integrity.checksum_valid, Some(true));
        write_lossless(&path, &value).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let _ = fs::remove_file(path.with_extension("pur.bak"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn corrupt_checksum_is_reported_without_rewriting_source() {
        let mut bytes = write_v2::write(&PurBoard {
            version: String::new(),
            images: vec![],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        })
        .unwrap();
        let (_, p) = geom::qstring(&bytes, 0).unwrap();
        let (_, app_end) = geom::qstring(&bytes, p + 12).unwrap();
        let checksum_start = app_end + 4;
        bytes[checksum_start + 1] ^= 1;
        let path = std::env::temp_dir().join(format!("ref-pur-corrupt-{}.pur", std::process::id()));
        fs::write(&path, &bytes).unwrap();
        let value = read_lossless(&path).unwrap();
        assert_eq!(value.integrity.checksum_valid, Some(false));
        assert_eq!(value.source_bytes(), bytes.as_slice());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn public_lossless_patch_changes_note_and_deletes_image_without_rebuilding_source() {
        let mut png = Vec::new();
        image::RgbImage::from_pixel(4, 4, image::Rgb([10, 20, 30]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let source_board = PurBoard {
            version: String::new(),
            images: vec![PurImage {
                source_id: None,
                bytes: png,
                ext: "png".into(),
                name: "keep-id".into(),
                x: 0.0,
                y: 0.0,
                scale_x: 1.0,
                scale_y: 1.0,
                rotation: 0.0,
                crop: None,
                z: 1.0,
                grayscale: false,
                placed: true,
                source: String::new(),
                origin: String::new(),
                source_path: String::new(),
                opacity: 1.0,
                locked: false,
                comment: None,
                playback_state: 0,
                playback_frame: 0,
                playback_speed: 1.0,
                smooth: true,
            }],
            texts: vec![PurText {
                text: "original".into(),
                x: 0.0,
                y: 0.0,
                w: 100.0,
                h: 40.0,
                fixed_size: true,
                z: 2.0,
                ..Default::default()
            }],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        let bytes = write_v2::write(&source_board).unwrap();
        let mut value = read_lossless_bytes(bytes).unwrap();
        let text_id = value.board.texts[0].source_id;
        let image_id = value.board.images[0].source_id;
        value.board.images.clear();
        value.board.texts[0].text = "edited".into();
        let path = std::env::temp_dir().join(format!("ref-pur-patch-{}.pur", std::process::id()));
        write_lossless(&path, &value).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.images.len(), 0);
        assert_eq!(back.texts[0].text, "edited");
        assert_eq!(text_id, back.texts[0].source_id);
        assert!(image_id.is_some());
        let _ = fs::remove_file(path);
    }

    fn fixture() -> PurBoard {
        read(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/9682_ArtDirection_v1.pur"
        )))
        .unwrap()
    }

    #[test]
    fn fixture_every_image_decodes_fully() {
        if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/9682_ArtDirection_v1.pur")).exists() { eprintln!("skipped: private fixture fixtures/9682_ArtDirection_v1.pur is not in this checkout"); return; }
        let b = fixture();
        assert_eq!(b.version, "2.1.3");
        // 205 placements of 105 stored images (79 PNG + 26 JPEG)
        assert_eq!(b.images.len(), 205);
        let mut seen = HashSet::new();
        let (mut png, mut jpg) = (0, 0);
        for i in &b.images {
            assert!(i.placed, "{} not placed: {:?}", i.name, b.warnings);
            if !seen.insert(i.bytes.as_slice()) {
                continue;
            }
            match i.ext.as_str() {
                "png" => png += 1,
                "jpg" => jpg += 1,
                e => panic!("unexpected ext {e}"),
            }
            let img =
                image::load_from_memory(&i.bytes).unwrap_or_else(|e| panic!("{}: {e}", i.name));
            assert!(img.width() > 0 && img.height() > 0);
        }
        assert_eq!((png, jpg), (79, 26));
        assert!(b.warnings.is_empty(), "{:?}", b.warnings);
    }

    #[test]
    fn fixture_layout_matches_overview() {
        if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/9682_ArtDirection_v1.pur")).exists() { eprintln!("skipped: private fixture fixtures/9682_ArtDirection_v1.pur is not in this checkout"); return; }
        let b = fixture();
        // "sheet frame": 8x8 swatch scaled 800x450 centred on (3200,1800)
        let frame = b.images.iter().find(|i| i.name == "sheet frame").unwrap();
        assert!((frame.x - 0.0).abs() < 1e-6 && (frame.y - 0.0).abs() < 1e-6);
        assert!((frame.scale_x - 800.0).abs() < 1e-9 && (frame.scale_y - 450.0).abs() < 1e-9);
        // Logo Direction panel: 8x8 × 95 at group (600,1000)
        let panel = b.images.iter().find(|i| i.name == "panel").unwrap();
        assert!((panel.x - 220.0).abs() < 1e-6 && (panel.y - 620.0).abs() < 1e-6);
        // the VALUE copy in Value & Contrast is the grayscale one, cropped
        let gray: Vec<_> = b.images.iter().filter(|i| i.grayscale).collect();
        assert_eq!(gray.len(), 1);
        assert!(gray[0].crop.is_some());
        assert_eq!(b.texts.len(), 111);
        let head = b
            .texts
            .iter()
            .find(|t| t.text == "CURSE OF THE EBONY MAIDEN")
            .unwrap();
        assert_eq!(head.size, 150.0);
        assert_eq!(head.color, [255, 255, 255, 255]);
        // header title: box 1515 wide centred on (971.5, 150.3) in world
        let title = b
            .texts
            .iter()
            .find(|t| t.text.starts_with("ART DIRECTION"))
            .unwrap();
        assert!(
            (title.x + title.w / 2.0 - 971.5234).abs() < 1e-3 && (title.w - 1515.0).abs() < 1.0
        );
        // z is a total order over images and notes
        let mut zs: Vec<f64> = b
            .images
            .iter()
            .map(|i| i.z)
            .chain(b.texts.iter().map(|t| t.z))
            .collect();
        zs.sort_by(f64::total_cmp);
        zs.dedup();
        assert_eq!(zs.len(), 205 + 111);
    }

    #[test]
    fn write_read_roundtrip() {
        let mut png = Vec::new();
        image::RgbaImage::from_fn(40, 20, |x, y| {
            image::Rgba([x as u8 * 6, y as u8 * 12, 90, 255])
        })
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        let mut jpg = Vec::new();
        image::RgbImage::from_pixel(16, 32, image::Rgb([200, 30, 30]))
            .write_to(
                &mut std::io::Cursor::new(&mut jpg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let im = |bytes: &Vec<u8>, ext: &str, name: &str| PurImage {
            source_id: None,
            bytes: bytes.clone(),
            ext: ext.into(),
            name: name.into(),
            x: 0.0,
            y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            crop: None,
            z: 0.0,
            grayscale: false,
            placed: true,
            source: String::new(),
            origin: String::new(),
            source_path: String::new(),
            opacity: 1.0,
            locked: false,
            comment: None,
            playback_state: 0,
            playback_frame: 0,
            playback_speed: 1.0,
            smooth: true,
        };
        let board = PurBoard {
            version: String::new(),
            images: vec![
                PurImage {
                    x: 10.0,
                    y: -20.0,
                    scale_x: 2.0,
                    scale_y: 2.0,
                    rotation: 30.0,
                    z: 1.0,
                    ..im(&png, "png", "a")
                },
                PurImage {
                    x: 300.0,
                    y: 40.0,
                    scale_x: -0.5,
                    scale_y: 0.75,
                    crop: Some([0.25, 0.0, 0.5, 1.0]),
                    z: 2.0,
                    ..im(&png, "png", "a-copy")
                },
                PurImage {
                    x: -100.0,
                    y: 500.0,
                    scale_x: 3.0,
                    scale_y: 3.0,
                    rotation: -90.0,
                    z: 3.0,
                    ..im(&jpg, "jpg", "b")
                },
            ],
            texts: vec![PurText {
                text: "Tiếng Việt\nPureRef".into(),
                x: 50.0,
                y: 60.0,
                w: 200.0,
                h: 90.0,
                size: 32.0,
                color: [255, 200, 0, 255],
                background: Some([20, 120, 40, 210]),
                bold: true,
                fixed_size: true,
                z: 4.0,
                ..Default::default()
            }],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        let dir = std::env::temp_dir().join(format!("ref-pur-rt-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rt.pur");
        fs::write(&path, v1::write(&board).unwrap()).unwrap();
        let back = read(&path).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        assert_eq!(back.images.len(), 3);
        assert_eq!(back.texts[0].text, "Tiếng Việt\nPureRef");
        assert_eq!(back.texts[0].background, Some([20, 120, 40, 210]));
        // v1 has no verified bold slot; QColor padding is intentionally zero.
        assert!(!back.texts[0].bold);
        assert!(
            !back.texts[0].fixed_size,
            "estimated v1 note dimensions must remain auto-sized"
        );
        for (a, b) in board.images.iter().zip(&back.images) {
            assert_eq!(a.name, b.name);
            for (u, v) in [
                (a.x, b.x),
                (a.y, b.y),
                (a.scale_x, b.scale_x),
                (a.scale_y, b.scale_y),
                (a.rotation, b.rotation),
                (a.z, b.z),
            ] {
                assert!((u - v).abs() < 1e-6, "{}: {u} vs {v}", a.name);
            }
            assert_eq!(a.crop, b.crop);
            let (pa, pb) = (
                image::load_from_memory(&a.bytes).unwrap().to_rgba8(),
                image::load_from_memory(&b.bytes).unwrap().to_rgba8(),
            );
            assert_eq!(pa, pb, "{} pixels", a.name);
        }
        assert_eq!(back.images[0].bytes, png, "PNG bytes are kept as-is");
        assert_eq!(back.images[0].bytes, back.images[1].bytes);
        let t = &back.texts[0];
        assert_eq!(
            (t.text.as_str(), t.size, t.color),
            ("Tiếng Việt\nPureRef", 32.0, [255, 200, 0, 255])
        );
        // v1's estimated width/height are intentionally not asserted as exact
        // source geometry; only the stable anchor/order fields are retained.
        assert!(t.x.is_finite() && t.y.is_finite() && t.z == 4.0);
    }

    #[test]
    fn v2_with_large_header_thumbnail_reads() {
        if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/9682_ArtDirection_v1.pur")).exists() { eprintln!("skipped: private fixture fixtures/9682_ArtDirection_v1.pur is not in this checkout"); return; }
        let raw = fs::read(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/9682_ArtDirection_v1.pur"
        )))
        .unwrap();
        let off = v2::sqlite_offset(&raw).unwrap();
        let old_moved = raw.len() - off;
        // Reconstruct SQLite DB, then re-wrap with a >4096-byte Qt header (like files with an embedded thumbnail).
        let mut sql = Vec::with_capacity(off);
        sql.extend_from_slice(&raw[off..]);
        sql.extend_from_slice(&raw[old_moved..off]);

        let new_moved = old_moved + 20_000;
        let (_, p) = geom::qstring(&raw, 0).unwrap();
        let mut out = Vec::with_capacity(new_moved + sql.len());
        out.extend_from_slice(&raw[..old_moved]);
        out.resize(new_moved, 0);
        let new_off = sql.len() as u64;
        out[p + 4..p + 12].copy_from_slice(&new_off.to_be_bytes());
        out.extend_from_slice(&sql[new_moved..]);
        out.extend_from_slice(&sql[..new_moved]);

        let b = read_bytes(&out).unwrap();
        assert_eq!(b.images.len(), 205);
        assert_eq!(b.texts.len(), 111);
    }

    fn empty_board() -> PurBoard {
        PurBoard {
            version: String::new(),
            images: vec![],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        }
    }

    #[test]
    fn hostile_thumbnail_headers_return_none() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4];
        let bytes = write_v2_bytes_with_thumbnail(&empty_board(), &[], Some(&jpeg)).unwrap();
        let (_, p) = geom::qstring(&bytes, 0).unwrap();
        let (_, a) = geom::qstring(&bytes, p + 12).unwrap();
        let (_, c) = geom::qstring(&bytes, a).unwrap();
        for bad in [u32::MAX, MAX_THUMBNAIL_BYTES + 1] {
            let mut b = bytes.clone();
            b[c..c + 4].copy_from_slice(&bad.to_be_bytes());
            assert_eq!(extract_thumbnail_from_prefix(&b), None);
            assert_eq!(extract_thumbnail_bytes(&b), None);
        }
        // A 2.0 prefix has no thumbnail array: never read SQLite bytes as a length.
        let mut v20 = Vec::new();
        geom::put_qstring(&mut v20, "2.0");
        v20.extend_from_slice(&bytes[p..]);
        assert_eq!(extract_thumbnail_from_prefix(&v20), None);
        // Oversized version string.
        let mut long = 1000u32.to_be_bytes().to_vec();
        long.extend_from_slice(&[0; 1000]);
        assert_eq!(extract_thumbnail_from_prefix(&long), None);
    }

    #[test]
    fn thumbnail_lands_in_header_and_sqlite_and_none_writes_empty() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4, 5, 6, 7, 8];
        // An empty board is tiny: the header must still fit inside the database.
        let bytes = write_v2_bytes_with_thumbnail(&empty_board(), &[], Some(&jpeg)).unwrap();
        assert_eq!(extract_thumbnail_bytes(&bytes).as_deref(), Some(&jpeg[..]));
        assert_eq!(extract_thumbnail_from_prefix(&bytes[..300]).as_deref(), Some(&jpeg[..]));
        let off = v2::sqlite_offset(&bytes).unwrap();
        let tmp = write_v2::TempDb::new().unwrap();
        fs::write(&tmp.0, v2::sqlite_bytes(&bytes, off)).unwrap();
        let db = rusqlite::Connection::open(&tmp.0).unwrap();
        let stored: Vec<u8> = db.query_row("SELECT thumbnail FROM metadata", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, jpeg);
        assert!(read_bytes(&bytes).is_ok());

        let none = write_v2_bytes(&empty_board(), &[]).unwrap();
        assert_eq!(extract_thumbnail_bytes(&none), None);
        let (_, p) = geom::qstring(&none, 0).unwrap();
        let (_, a) = geom::qstring(&none, p + 12).unwrap();
        let (_, c) = geom::qstring(&none, a).unwrap();
        assert_eq!(geom::u32_at(&none, c).unwrap(), 0);
    }

    #[test]
    fn thumbnail_survives_a_later_patch_and_v1_first_png_is_found() {
        let png = {
            let mut o = vec![];
            image::RgbImage::new(2, 2)
                .write_to(&mut std::io::Cursor::new(&mut o), image::ImageFormat::Png)
                .unwrap();
            o
        };
        let bytes = write_v2_bytes_with_thumbnail(&empty_board(), &[], Some(&png)).unwrap();
        let value = read_lossless_bytes(bytes).unwrap();
        let again = patch::write(&value.source, &value.source_board, &value.board).unwrap();
        assert_eq!(extract_thumbnail_bytes(&again).as_deref(), Some(&png[..]));

        let mut board = empty_board();
        let mut im = |bytes: &[u8]| PurImage { bytes: bytes.to_vec(), ..board_image() };
        board.images.push(im(&png));
        let v1 = write_v1_bytes(&board).unwrap();
        assert_eq!(extract_thumbnail_bytes(&v1).as_deref(), Some(&png[..]));
    }

    fn board_image() -> PurImage {
        PurImage {
            source_id: None,
            bytes: vec![],
            ext: "png".into(),
            name: "t".into(),
            x: 0.0,
            y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            crop: None,
            z: 0.0,
            grayscale: false,
            placed: true,
            source: String::new(),
            origin: String::new(),
            source_path: String::new(),
            opacity: 1.0,
            locked: false,
            comment: None,
            playback_state: 0,
            playback_frame: 0,
            playback_speed: 1.0,
            smooth: true,
        }
    }

    #[test]
    fn grayscale_is_baked_on_write() {
        let mut png = Vec::new();
        image::RgbImage::from_pixel(4, 4, image::Rgb([255, 0, 0]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let img = PurImage {
            source_id: None,
            bytes: png,
            ext: "png".into(),
            name: "g".into(),
            x: 0.0,
            y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            crop: None,
            z: 0.0,
            grayscale: true,
            placed: true,
            source: String::new(),
            origin: String::new(),
            source_path: String::new(),
            opacity: 1.0,
            locked: false,
            comment: None,
            playback_state: 0,
            playback_frame: 0,
            playback_speed: 1.0,
            smooth: true,
        };
        let bytes = v1::write(&PurBoard {
            version: String::new(),
            images: vec![img],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        })
        .unwrap();
        let back = read_bytes(&bytes).unwrap();
        let px = image::load_from_memory(&back.images[0].bytes)
            .unwrap()
            .to_rgba8();
        let p = px.get_pixel(0, 0).0;
        assert!(p[0] == p[1] && p[1] == p[2]);
    }
}
