//! Remembered starting folders for the native open/save dialogs (pure logic; the shell does the file I/O).

use std::path::{Path, PathBuf};

/// Which dialog family a folder belongs to; each remembers its own folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Open/import a board or `.pur` (and other non-image imports).
    Open,
    /// Save a board file / export `.pur` and other non-image files.
    Save,
    /// Export an image (PNG, JPG, WebP, SVG…).
    ExportImage,
    /// Add (or replace) images from disk.
    AddImages,
}

impl Slot {
    const ALL: [Slot; 4] = [Slot::Open, Slot::Save, Slot::ExportImage, Slot::AddImages];

    fn key(self) -> &'static str {
        match self {
            Slot::Open => "lastOpenDir",
            Slot::Save => "lastSaveDir",
            Slot::ExportImage => "lastExportImageDir",
            Slot::AddImages => "lastAddImagesDir",
        }
    }

    /// Slot for an [`Effect::PickFile`](crate::Effect::PickFile) purpose.
    pub fn for_pick(purpose: &str) -> Slot {
        match purpose {
            "add-media" | "replace" => Slot::AddImages,
            _ => Slot::Open,
        }
    }

    /// Slot for an [`Effect::SaveFile`](crate::Effect::SaveFile) suggested file name.
    pub fn for_save(name: &str) -> Slot {
        let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "svg" | "gif" | "bmp" | "tif" | "tiff" | "qoi" | "avif" => Slot::ExportImage,
            _ => Slot::Save,
        }
    }
}

/// The four remembered folders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastDirs {
    dirs: [Option<PathBuf>; 4],
}

impl LastDirs {
    fn idx(slot: Slot) -> usize {
        Slot::ALL.iter().position(|s| *s == slot).unwrap_or(0)
    }

    /// Parse the stored JSON object; malformed input or empty strings give no folder.
    pub fn from_json(bytes: &[u8]) -> Self {
        let value: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
        let mut out = Self::default();
        for slot in Slot::ALL {
            let raw = value.get(slot.key()).and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
            if !raw.is_empty() {
                out.dirs[Self::idx(slot)] = Some(PathBuf::from(raw));
            }
        }
        out
    }

    /// Serialize to a JSON object (only slots that have a folder).
    pub fn to_json(&self) -> Vec<u8> {
        let map: serde_json::Map<String, serde_json::Value> = Slot::ALL
            .iter()
            .filter_map(|s| {
                let p = self.dirs[Self::idx(*s)].as_ref()?;
                Some((s.key().to_owned(), serde_json::Value::String(p.to_string_lossy().into_owned())))
            })
            .collect();
        serde_json::to_vec_pretty(&map).unwrap_or_default()
    }

    /// Remembered folder for `slot`, only when `exists` accepts it; otherwise `fallback`.
    pub fn start_dir(&self, slot: Slot, exists: impl Fn(&Path) -> bool, fallback: Option<PathBuf>) -> Option<PathBuf> {
        self.dirs[Self::idx(slot)].clone().filter(|p| exists(p)).or(fallback)
    }

    /// Remember the folder that contains `chosen` (a picked or saved file). Returns whether it changed.
    pub fn remember_file(&mut self, slot: Slot, chosen: &Path) -> bool {
        match chosen.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(dir) => self.remember_dir(slot, dir),
            None => false,
        }
    }

    /// Remember `dir` itself. Returns whether it changed.
    pub fn remember_dir(&mut self, slot: Slot, dir: &Path) -> bool {
        let slot_ref = &mut self.dirs[Self::idx(slot)];
        if slot_ref.as_deref() == Some(dir) {
            return false;
        }
        *slot_ref = Some(dir.to_path_buf());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_each_slot_separate() {
        let mut d = LastDirs::default();
        assert!(d.remember_file(Slot::Open, Path::new("/a/b/board.pur")));
        assert!(d.remember_file(Slot::Save, Path::new("/c/out.mir")));
        assert!(d.remember_dir(Slot::ExportImage, Path::new("/d")));
        let back = LastDirs::from_json(&d.to_json());
        assert_eq!(back, d);
        assert_eq!(back.start_dir(Slot::Open, |_| true, None), Some(PathBuf::from("/a/b")));
        assert_eq!(back.start_dir(Slot::Save, |_| true, None), Some(PathBuf::from("/c")));
        assert_eq!(back.start_dir(Slot::AddImages, |_| true, None), None);
    }

    #[test]
    fn windows_style_paths_roundtrip() {
        let mut d = LastDirs::default();
        d.remember_dir(Slot::AddImages, Path::new(r"C:\Users\me\Pictures"));
        assert_eq!(LastDirs::from_json(&d.to_json()), d);
    }

    #[test]
    fn missing_folder_falls_back() {
        let mut d = LastDirs::default();
        d.remember_dir(Slot::Open, Path::new("/gone"));
        let fb = Some(PathBuf::from("/home"));
        assert_eq!(d.start_dir(Slot::Open, |_| false, fb.clone()), fb);
        assert_eq!(d.start_dir(Slot::Open, |p| p == Path::new("/gone"), fb), Some(PathBuf::from("/gone")));
    }

    #[test]
    fn unchanged_folder_is_not_a_change_and_bad_json_is_empty() {
        let mut d = LastDirs::default();
        assert!(d.remember_dir(Slot::Open, Path::new("/x")));
        assert!(!d.remember_file(Slot::Open, Path::new("/x/f.pur")));
        assert!(!d.remember_file(Slot::Open, Path::new("f.pur")));
        assert_eq!(LastDirs::from_json(b"not json"), LastDirs::default());
        assert_eq!(LastDirs::from_json(br#"{"lastOpenDir":"  "}"#), LastDirs::default());
    }

    #[test]
    fn slots_for_purposes_and_names() {
        assert_eq!(Slot::for_pick("import"), Slot::Open);
        assert_eq!(Slot::for_pick("import-shortcuts"), Slot::Open);
        assert_eq!(Slot::for_pick("add-media"), Slot::AddImages);
        assert_eq!(Slot::for_pick("replace"), Slot::AddImages);
        assert_eq!(Slot::for_save("Board.PNG"), Slot::ExportImage);
        assert_eq!(Slot::for_save("x.webp"), Slot::ExportImage);
        assert_eq!(Slot::for_save("x.pur"), Slot::Save);
        assert_eq!(Slot::for_save("x.mir"), Slot::Save);
        assert_eq!(Slot::for_save("noext"), Slot::Save);
    }
}
