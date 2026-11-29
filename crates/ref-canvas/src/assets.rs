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
    let needed = (width.max(height)*scale*dpr).max(1.);
    let wanted = 2f64.powf(needed.log2().ceil()).min(native as f64).max(1.) as u32;
    if previous > wanted && needed > previous as f64/2. { previous.min(native).max(1) } else { wanted }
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
