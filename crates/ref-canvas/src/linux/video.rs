//! Linux video stub: live playback is not yet implemented on Linux.
//! Extracts the first frame as a poster via `ffmpeg` when available on `PATH`,
//! otherwise returns an error so the canvas renders its standard placeholder card.
use std::path::Path;
use std::process::Command;
use crate::types::Pixels;

pub struct Progress {
    pub time: f64,
    pub duration: f64,
    pub playing: bool,
}

/// Best-effort first-frame poster extraction via `ffmpeg` if installed.
pub fn poster(path: &Path, side: u32) -> Result<Pixels, String> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let side = side.clamp(1, 4096);
    let scale = format!("scale='min({side},iw)':'min({side},ih)':force_original_aspect_ratio=decrease");
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(&abs)
        .args(["-frames:v", "1", "-vf", &scale, "-f", "image2pipe", "-vcodec", "png", "-"])
        .output()
        .map_err(|e| format!("Video poster unavailable on Linux (ffmpeg not found): {e}"))?;
    if !output.status.success() || output.stdout.is_empty() {
        return Err("Video poster extraction failed".into());
    }
    let img = image::load_from_memory_with_format(&output.stdout, image::ImageFormat::Png)
        .map_err(|e| format!("Video poster PNG decode failed: {e}"))?;
    super::raster::rgba_to_premul_bgra(&img.into_rgba8(), true)
}

/// Placeholder live video decoder on Linux (playback not yet implemented).
pub struct Video;

impl Video {
    pub fn new(_path: &Path, _width: f64, _height: f64) -> Result<Self, String> {
        Err("Video playback is not yet supported on Linux".into())
    }

    pub fn set_playing(&mut self, _playing: bool) {}
    pub fn set_looping(&mut self, _looping: bool) {}
    pub fn set_audio(&mut self, _muted: bool, _volume: f64, _speed: f64) {}
    pub fn seek(&mut self, _seconds: f64) {}
    pub fn frame(&self) -> Option<Pixels> { None }
    pub fn progress(&self) -> Progress { Progress { time: 0.0, duration: 0.0, playing: false } }
}
