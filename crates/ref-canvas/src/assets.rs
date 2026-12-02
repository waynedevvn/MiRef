use std::path::{Path, PathBuf};

pub fn valid_asset(id: &str) -> bool { id.len() == 64 && id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) }
pub fn valid_board(id: &str) -> bool {
    let mut parts = Path::new(id).components();
    !id.is_empty() && id.len() <= 128 && !id.contains(['/', '\\', ':'])
        && matches!(parts.next(),Some(std::path::Component::Normal(_))) && parts.next().is_none()
}

/// Same search order as the studio library: requested, active, staging, other boards.
/// Canonical containment also prevents a malicious symlink from escaping the library.
pub fn find_blob(root: &Path, board: Option<&str>, active: Option<&str>, id: &str) -> Option<PathBuf> {
    if !valid_asset(id) { return None; }
    let canonical_root = root.canonicalize().ok()?;
    let contained = |p: PathBuf| -> Option<PathBuf> {
        let p = p.canonicalize().ok()?;
        (p.starts_with(&canonical_root) && p.is_file()).then_some(p)
    };
    for board in [board, active].into_iter().flatten().filter(|id| valid_board(id)) {
        if let Some(p) = contained(root.join(board).join("blobs").join(id)) { return Some(p); }
    }
    if let Some(p) = contained(root.join("_blobs").join(id)) { return Some(p); }
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        if let Some(p) = contained(entry.path().join("blobs").join(id)) { return Some(p); }
    }
    None
}

pub fn lod_side(width: f64, height: f64, scale: f64, previous: u32, dpr: f64, native: u32) -> u32 {
    lod_side_biased(width, height, scale, previous, dpr, native, false)
}

/// Computes the target mip side for an image at `scale * dpr`. When `low_zoom_bias` is enabled
/// (`PerfMode::LowZoom`) and the camera is zoomed out (`scale < 1.0`), biases one mip level lower
/// (half linear resolution, 1/4 VRAM) while keeping zoomed-in (`scale >= 1.0`) views crisp.
pub fn lod_side_biased(
    width: f64,
    height: f64,
    scale: f64,
    previous: u32,
    dpr: f64,
    native: u32,
    low_zoom_bias: bool,
) -> u32 {
    let bias = if low_zoom_bias && scale < 1.0 { 0.5 } else { 1.0 };
    let needed = (width.max(height) * scale * dpr * bias).max(1.);
    let wanted = 2f64.powf(needed.log2().ceil()).min(native as f64).max(1.) as u32;
    if previous > wanted && needed > previous as f64 / 2. { previous.min(native).max(1) } else { wanted }
}

/// Disk mip cache path under `<root>/<board>/mips/<asset>_<side>.mip` (`boards/<id>/mips/`).
/// Rejects invalid board IDs, invalid asset hashes, or zero sides.
pub fn disk_mip_path(root: &Path, board: Option<&str>, id: &str, side: u32) -> Option<PathBuf> {
    let board = board.filter(|b| valid_board(b))?;
    if !valid_asset(id) || side == 0 || side > 4096 {
        return None;
    }
    Some(root.join(board).join("mips").join(format!("{id}_{side}.mip")))
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
const DISK_MIP_MAGIC: [u8; 4] = *b"MMIP";
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
const DISK_MIP_VERSION: u8 = 1;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
const DISK_MIP_HEADER_LEN: usize = 24;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
const MAX_DISK_MIP_BYTES: u64 = 64 * 1024 * 1024 + DISK_MIP_HEADER_LEN as u64;

/// Reads a validated premultiplied BGRA8 disk mip file if present and matching `display_values`.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub(crate) fn read_disk_mip(path: &Path, display_values: bool) -> Option<(crate::types::Pixels, usize, f64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() < DISK_MIP_HEADER_LEN as u64 || meta.len() > MAX_DISK_MIP_BYTES {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    if data.len() < DISK_MIP_HEADER_LEN || data[0..4] != DISK_MIP_MAGIC || data[4] != DISK_MIP_VERSION {
        return None;
    }
    let stored_display_values = (data[5] & 1) != 0;
    if stored_display_values != display_values {
        return None;
    }
    let width = u32::from_le_bytes(data[8..12].try_into().ok()?);
    let height = u32::from_le_bytes(data[12..16].try_into().ok()?);
    let frame_count = u32::from_le_bytes(data[16..20].try_into().ok()?).max(1) as usize;
    let delay = f32::from_le_bytes(data[20..24].try_into().ok()?) as f64;
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    let payload = &data[DISK_MIP_HEADER_LEN..];
    if payload.len() != expected {
        return None;
    }
    let mut pixels = crate::types::Pixels {
        width,
        height,
        bytes: payload.to_vec(),
        mips: Vec::new(),
    };
    pixels.build_mips();
    let delay = if delay.is_finite() && delay >= 0.011 { delay } else { 0.1 };
    Some((pixels, frame_count, delay))
}

/// Atomically writes a premultiplied BGRA8 mip bitmap to `<root>/<board>/mips/<asset>_<side>.mip`.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub(crate) fn write_disk_mip(
    path: &Path,
    pixels: &crate::types::Pixels,
    frame_count: usize,
    delay: f64,
    display_values: bool,
) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if pixels.width == 0 || pixels.height == 0 || pixels.width > 4096 || pixels.height > 4096 {
        return Ok(());
    }
    let expected = (pixels.width as usize)
        .checked_mul(pixels.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "mip overflow"))?;
    if pixels.bytes.len() != expected {
        return Ok(());
    }
    let Some(dir) = path.parent() else { return Ok(()); };
    std::fs::create_dir_all(dir)?;
    let mut buf = Vec::with_capacity(DISK_MIP_HEADER_LEN + expected);
    buf.extend_from_slice(&DISK_MIP_MAGIC);
    buf.push(DISK_MIP_VERSION);
    buf.push(u8::from(display_values));
    buf.extend_from_slice(&[0, 0]);
    buf.extend_from_slice(&pixels.width.to_le_bytes());
    buf.extend_from_slice(&pixels.height.to_le_bytes());
    buf.extend_from_slice(&(frame_count.clamp(1, u32::MAX as usize) as u32).to_le_bytes());
    buf.extend_from_slice(&(delay as f32).to_le_bytes());
    buf.extend_from_slice(&pixels.bytes);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".mip-{}-{seq}.tmp", std::process::id()));
    if let Err(err) = std::fs::write(&tmp, &buf) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn asset_and_board_paths_reject_traversal() {
        for value in ["../board", "a/b", "/tmp", ".", "..", "a\\b", ""] { assert!(!valid_board(value)); }
        assert!(!valid_asset(&format!("../{}", "a".repeat(61))));
        assert!(valid_asset(&"a".repeat(64)));
    }
    #[test]
    fn lod_uses_projected_pixels_native_cap_and_downshift_hysteresis() {
        assert_eq!(lod_side(800.,600.,0.2,0,2.,800), 512);
        assert_eq!(lod_side(800.,600.,0.2,1024,2.,800), 512);
        assert_eq!(lod_side(800.,600.,0.2,512,2.,800), 512);
        assert_eq!(lod_side(800.,600.,0.1,512,2.,800), 256);
        assert_eq!(lod_side(800.,600.,4.,0,2.,800), 800);
        // Low-zoom mip bias halves projected resolution when zoomed out (< 1.0) and stays full when zoomed in (>= 1.0).
        assert_eq!(lod_side_biased(800., 600., 0.25, 0, 2., 800, false), 512);
        assert_eq!(lod_side_biased(800., 600., 0.25, 0, 2., 800, true), 256);
        assert_eq!(lod_side_biased(800., 600., 1.0, 0, 2., 800, true), 800);
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[test]
    fn disk_mip_path_rejects_traversal_and_round_trips_pixels() {
        let root = std::env::temp_dir().join(format!("ref-canvas-mips-{}", std::process::id()));
        let hash = "b".repeat(64);
        assert!(disk_mip_path(&root, Some("../escape"), &hash, 256).is_none());
        assert!(disk_mip_path(&root, Some("bd"), "short", 256).is_none());
        assert!(disk_mip_path(&root, Some("bd"), &hash, 0).is_none());
        let path = disk_mip_path(&root, Some("bd"), &hash, 16).expect("valid mip path");
        assert!(path.ends_with(format!("bd/mips/{hash}_16.mip")));

        let pixels = crate::types::Pixels {
            width: 8,
            height: 8,
            bytes: vec![0x42; 8 * 8 * 4],
            mips: Vec::new(),
        };
        write_disk_mip(&path, &pixels, 1, 0.1, true).expect("write mip");
        let (loaded, count, delay) = read_disk_mip(&path, true).expect("read matching color space");
        assert_eq!((loaded.width, loaded.height, count), (8, 8, 1));
        assert!((delay - 0.1).abs() < 1e-4);
        assert_eq!(loaded.bytes, pixels.bytes);
        assert_eq!(loaded.mips.len(), 2, "mips rebuilt on load");
        // Mismatched display_values flag misses cleanly instead of serving wrong colour space.
        assert!(read_disk_mip(&path, false).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn blob_search_matches_library_order_and_contains_symlinks() {
        let root = std::env::temp_dir().join(format!("ref-canvas-blobs-{}",std::process::id()));
        let hash = "a".repeat(64);
        for dir in [root.join("board/blobs"),root.join("active/blobs"),root.join("_blobs")] { std::fs::create_dir_all(dir).unwrap(); }
        for path in [root.join("board/blobs").join(&hash),root.join("active/blobs").join(&hash),root.join("_blobs").join(&hash)] { std::fs::write(path,b"image").unwrap(); }
        assert_eq!(find_blob(&root,Some("board"),Some("active"),&hash),Some(root.join("board/blobs").join(&hash).canonicalize().unwrap()));
        std::fs::remove_file(root.join("board/blobs").join(&hash)).unwrap();
        assert_eq!(find_blob(&root,Some("board"),Some("active"),&hash),Some(root.join("active/blobs").join(&hash).canonicalize().unwrap()));
        std::fs::remove_file(root.join("active/blobs").join(&hash)).unwrap();
        assert_eq!(find_blob(&root,None,None,&hash),Some(root.join("_blobs").join(&hash).canonicalize().unwrap()));
        #[cfg(unix)] {
            let outside = root.with_extension("outside"); std::fs::write(&outside,b"private").unwrap();
            std::fs::remove_file(root.join("_blobs").join(&hash)).unwrap();
            std::os::unix::fs::symlink(&outside,root.join("_blobs").join(&hash)).unwrap();
            assert!(find_blob(&root,None,None,&hash).is_none());
            std::fs::remove_file(outside).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
