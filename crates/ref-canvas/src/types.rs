//! Shared renderer types, settings, pixel mip builder, Rust text rasterizer, and pixel sampler.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use crate::protocol::TextRun;

static DISPLAY_VALUES: AtomicBool = AtomicBool::new(false);
/// Sends sRGB values to the screen unchanged, as apps without colour management do. Set before the first frame.
pub fn use_display_values(on: bool) { DISPLAY_VALUES.store(on, Ordering::Relaxed); }
pub(crate) fn display_values() -> bool { DISPLAY_VALUES.load(Ordering::Relaxed) }

static SCREEN_COLOR_PROFILE: AtomicBool = AtomicBool::new(false);
/// Controls whether live swapchains use the display's colour profile (`true`) or standard sRGB (`false`).
pub fn use_screen_color_profile(on: bool) {
    SCREEN_COLOR_PROFILE.store(on, Ordering::Relaxed);
    bump_perf_epoch();
}
pub(crate) fn screen_color_profile() -> bool { SCREEN_COLOR_PROFILE.load(Ordering::Relaxed) }

/// PureRef-compatible mip/texture cache mode (`performanceMode` setting).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PerfMode {
    /// Keep decoded mip textures in GPU/RAM cache up to the texture budget.
    #[default]
    Memory,
    /// Legacy disk cache mode. Desktop rendering uses `Memory`.
    Disk,
    /// Legacy no-cache mode. Desktop rendering uses `Memory`.
    NoCache,
    /// Bias mip/LOD selection downward when zoomed out (< 100%) to cut GPU memory and decode cost.
    LowZoom,
}

impl PerfMode {
    pub(crate) fn from_preference(value: &str) -> Self {
        Self::parse(value).desktop_mode()
    }

    pub(crate) fn desktop_mode(self) -> Self {
        match self {
            Self::Disk | Self::NoCache => Self::Memory,
            mode => mode,
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "disk" => Self::Disk,
            "noCache" | "no_cache" => Self::NoCache,
            "lowZoom" | "low_zoom" => Self::LowZoom,
            _ => Self::Memory,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Disk => "disk",
            Self::NoCache => "noCache",
            Self::LowZoom => "lowZoom",
        }
    }
}

static PERF_LOW_ZOOM: AtomicBool = AtomicBool::new(false);
static PERF_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Sets the process-wide default performance / mip-cache mode.
pub fn use_performance_mode(mode: PerfMode) {
    PERF_LOW_ZOOM.store(mode == PerfMode::LowZoom, Ordering::Relaxed);
    bump_perf_epoch();
}

pub(crate) fn performance_mode() -> PerfMode {
    if PERF_LOW_ZOOM.load(Ordering::Relaxed) { PerfMode::LowZoom } else { PerfMode::Memory }
}

pub(crate) fn bump_perf_epoch() {
    PERF_EPOCH.fetch_add(1, Ordering::Release);
}

pub(crate) fn perf_epoch() -> u64 {
    PERF_EPOCH.load(Ordering::Acquire)
}

static RUST_TEXT: AtomicBool = AtomicBool::new(false);
/// Draws text with the shared Rust text core instead of the system's. Set before the first frame.
pub fn use_rust_text(on: bool) { RUST_TEXT.store(on, Ordering::Relaxed); }
pub(crate) fn rust_text() -> bool { RUST_TEXT.load(Ordering::Relaxed) }

/// How canvas text is drawn: per-zoom run bitmaps (`Raster`) or shared distance-field glyphs (`Field`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextMode { Raster, Field }

static TEXT_MODE: AtomicU8 = AtomicU8::new(0);
static ENV_TEXT_MODE: OnceLock<Option<TextMode>> = OnceLock::new();

fn parse_text_mode(value: &str) -> Option<TextMode> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("field") {
        Some(TextMode::Field)
    } else if trimmed.eq_ignore_ascii_case("raster") {
        Some(TextMode::Raster)
    } else {
        None
    }
}

/// Sets the process-wide default text rendering mode. `MIREF_TEXT=field|raster` overrides it.
pub fn use_text_mode(mode: TextMode) {
    TEXT_MODE.store(match mode { TextMode::Raster => 0, TextMode::Field => 1 }, Ordering::Relaxed);
}

#[cfg(test)]
/// Coordinates tests that call process-wide `ref_text::add_font` (write lock) against tests
/// that assume `font_epoch()` stays stable across a frame's rebuild + upload (read lock).
pub(crate) static FONT_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(test)]
pub(crate) fn init_emoji_fixture() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _font = FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
        ref_text::add_font(include_bytes!("../../ref-text/tests/fixtures/emoji/sbix.ttc").to_vec());
    });
}

#[cfg(test)]
pub(crate) fn init_cbdt_fixture() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _font = FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
        ref_text::add_font(include_bytes!("../../ref-text/tests/fixtures/emoji/cbdt.ttc").to_vec());
    });
}

fn default_text_mode() -> TextMode {
    if TEXT_MODE.load(Ordering::Relaxed) != 0 { TextMode::Field } else { TextMode::Raster }
}

#[allow(dead_code)]
pub(crate) fn env_text_mode() -> Option<TextMode> {
    *ENV_TEXT_MODE.get_or_init(|| std::env::var("MIREF_TEXT").ok().and_then(|v| parse_text_mode(&v)))
}

pub(crate) fn resolve_text_mode(env: Option<TextMode>, default: TextMode, rust_text_on: bool) -> TextMode {
    let wanted = env.unwrap_or(default);
    if wanted == TextMode::Field && rust_text_on { TextMode::Field } else { TextMode::Raster }
}

/// Resolves an explicit `Gpu::set_text_mode(requested)` call.
///
/// Live surfaces (`has_surface == true`) honour `MIREF_TEXT` overrides and require `rust_text_on`
/// for `Field`. Offscreen/export/test instances (`has_surface == false`) always apply explicit
/// switches so exports follow a live GPU's effective mode (including post-OOM `Raster` under
/// `MIREF_TEXT=field`). Once OOM has latched, switching to `Field` is rejected for the session.
pub(crate) fn resolve_set_text_mode(
    current: TextMode,
    requested: TextMode,
    env: Option<TextMode>,
    has_surface: bool,
    rust_text_on: bool,
    oom_latched: bool,
) -> TextMode {
    if has_surface && env.is_some() {
        return current;
    }
    let mode = if has_surface && !rust_text_on { TextMode::Raster } else { requested };
    if oom_latched && mode == TextMode::Field {
        return current;
    }
    mode
}

#[allow(dead_code)]
pub(crate) fn text_mode_for(has_surface: bool) -> TextMode {
    resolve_text_mode(env_text_mode(), default_text_mode(), !has_surface || rust_text())
}

#[derive(Clone, Debug)]
pub struct Media {
    pub id: String,
    pub playing: bool,
    pub time: f64,
    pub seek: Option<f64>,
    pub looping: bool,
    pub muted: bool,
    pub volume: f64,
    pub speed: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaProgress {
    pub id: String,
    pub playing: bool,
    pub time: f64,
    pub duration: f64,
    pub binding_gen: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Bounds { pub width: f64, pub height: f64, pub dpr: f64 }
impl Default for Bounds {
    fn default() -> Self { Self { width: 1., height: 1., dpr: 1. } }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Board {
    pub root: PathBuf,
    pub board: Option<String>,
    pub active: Option<String>,
    pub binding_gen: u64,
    /// Source paths verified by the native session for this board.
    pub linked_paths: Arc<BTreeMap<String, PathBuf>>,
}

impl std::fmt::Debug for Board {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Board")
            .field("root", &self.root)
            .field("board", &self.board)
            .field("active", &self.active)
            .field("binding_gen", &self.binding_gen)
            .finish_non_exhaustive()
    }
}

impl Board {
    /// Whether replacing `current` with `self` needs a fresh binding generation. A host that has no
    /// tab sessions passes the default `binding_gen: 0`; it must still rebind when the root or board
    /// differs, or the old board's decodes, media and failures leak into the new one. Switching the
    /// *active* board inside the same tab, or a repeated update of the same board, does not rebind:
    /// that would drop every texture for nothing. A suspended renderer rebinds on the next update so
    /// it comes back live.
    pub fn needs_rebind(&self, current: &Board, suspended: bool) -> bool {
        suspended
            || self.binding_gen > current.binding_gen
            || self.root != current.root
            || self.board != current.board
    }
}

#[derive(Clone, Copy, Default)]
pub struct Stats {
    pub frame_ms: f64,
    pub gpu_bytes: u64,
    pub textures: usize,
    pub nodes: usize,
    pub decode_queue: usize,
    pub glyph_pages: usize,
    pub bitmap_glyph_pages: usize,
    pub glyphs: usize,
}

/// Straight-alpha RGBA pixels returned by an offscreen render.
pub struct RenderedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Premultiplied BGRA8 bitmap and optional box-filtered mip chain.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub mips: Vec<Pixels>,
}

impl Pixels {
    /// Halves with a box filter on the decoder thread. Each texture needs only a short chain,
    /// because the picked size is already close to the size on screen.
    pub(crate) fn half(&self) -> Pixels {
        let (w, h) = (self.width as usize, self.height as usize);
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut bytes = vec![0; nw * nh * 4];
        for y in 0..nh {
            let (y0, y1) = ((y * 2).min(h - 1), (y * 2 + 1).min(h - 1));
            for x in 0..nw {
                let (x0, x1) = ((x * 2).min(w - 1), (x * 2 + 1).min(w - 1));
                for c in 0..4 {
                    let at = |px: usize, py: usize| self.bytes[(py * w + px) * 4 + c] as u32;
                    bytes[(y * nw + x) * 4 + c] =
                        ((at(x0, y0) + at(x1, y0) + at(x0, y1) + at(x1, y1) + 2) / 4) as u8;
                }
            }
        }
        Pixels { width: nw as u32, height: nh as u32, bytes, mips: Vec::new() }
    }

    pub(crate) fn build_mips(&mut self) {
        if self.width.min(self.height) < 8 { return; }
        let first = self.half();
        let second = first.half();
        self.mips = vec![first, second];
    }

    /// A compact preview for use after the full texture is evicted.
    pub(crate) fn thumbnail(&self) -> Option<Self> {
        let full_side = self.width.max(self.height);
        if full_side <= 1 { return None; }
        let preview_side = (full_side / 2).min(64);
        // Sample from the smallest mip to reuse the filtering done on the decoder thread.
        let source = self.mips.last().unwrap_or(self);
        let side = source.width.max(source.height);
        let width = (source.width * preview_side / side).clamp(1, source.width);
        let height = (source.height * preview_side / side).clamp(1, source.height);
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            let sy = (2 * y + 1) * source.height / (2 * height);
            for x in 0..width {
                let sx = (2 * x + 1) * source.width / (2 * width);
                let offset = ((sy * source.width + sx) * 4) as usize;
                bytes.extend_from_slice(&source.bytes[offset..offset + 4]);
            }
        }
        Some(Self { width, height, bytes, mips: Vec::new() })
    }
}

/// `complete` means the clip cut nothing, so the texture stays valid wherever the camera goes.
pub(crate) struct TextPixels {
    pub pixels: Pixels,
    pub rect: [f32; 4],
    pub complete: bool,
}

/// Clip in local coordinates, relative to the run's x/baseline. Raster work is
/// bounded by the viewport even for a single line thousands of world units long.
pub(crate) fn shared_text(run: &TextRun, scale: f64, clip: [f64; 4]) -> Result<TextPixels, String> {
    let mask = ref_text::raster(&run.text, &text_style(run), scale, clip)
        .ok_or("Text is outside the view")?;
    Ok(mask_pixels(mask, scale))
}

fn text_style(run: &TextRun) -> ref_text::Style {
    ref_text::Style {
        family: run.family.clone(),
        size: f64::from(run.size),
        weight: run.weight,
        italic: run.italic,
        spacing: f64::from(run.spacing),
    }
}

fn mask_pixels(mask: ref_text::Mask, scale: f64) -> TextPixels {
    let bytes = mask.alpha.iter().flat_map(|value| [*value; 4]).collect();
    let pixels = Pixels { width: mask.width, height: mask.height, bytes, mips: Vec::new() };
    let rect = [
        mask.left as f32 / scale as f32,
        mask.top as f32 / scale as f32,
        mask.width as f32 / scale as f32,
        mask.height as f32 / scale as f32,
    ];
    TextPixels { pixels, rect, complete: mask.complete }
}

pub(crate) fn colour_raster(
    run: &TextRun,
    scale: f64,
    clip: [f64; 4],
    rgb: [u8; 3],
) -> Option<(TextPixels, bool)> {
    match ref_text::raster_run(&run.text, &text_style(run), scale, clip, rgb)? {
        ref_text::RasterRun::Mask(mask) => Some((mask_pixels(mask, scale), false)),
        ref_text::RasterRun::Rgba(run) => {
            let ref_text::RgbaRun { left, top, width, height, mut rgba, complete } = run;
            rgba_to_bgra(&mut rgba);
            let pixels = Pixels { width, height, bytes: rgba, mips: Vec::new() };
            let rect = [left as f32, top as f32, width as f32, height as f32].map(|v| v / scale as f32);
            Some((TextPixels { pixels, rect, complete }, true))
        }
    }
}

pub(crate) fn rgba_to_bgra(bytes: &mut [u8]) {
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
}

/// Converts a Display P3 encoded sRGB-transfer triplet back into untagged sRGB bytes.
pub(crate) fn p3_to_srgb_rgb(rgb: [u8; 3]) -> [u8; 3] {
    let decode = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    let encode = |v: f32| if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1. / 2.4) - 0.055 };
    let p: [f32; 3] = std::array::from_fn(|i| decode(rgb[i] as f32 / 255.));
    let s = [
        1.2249401 * p[0] - 0.2249404 * p[1],
        -0.0420569 * p[0] + 1.0420571 * p[1],
        -0.0196376 * p[0] - 0.0786361 * p[1] + 1.0982735 * p[2],
    ];
    std::array::from_fn(|i| (encode(s[i].clamp(0., 1.)) * 255.).round() as u8)
}

/// Encodes straight-alpha RGBA8 pixels into PNG bytes.
pub fn encode_rgba_png(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>, String> {
    let img = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| "PNG buffer dimensions mismatch".to_string())?;
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(out)
}

/// Unpremultiplies BGRA8 [`Pixels`] into straight-alpha RGBA8 and encodes as PNG bytes.
pub(crate) fn encode_pixels_png(pixels: &Pixels, convert_p3: bool) -> Result<Vec<u8>, String> {
    let expected = (pixels.width as usize)
        .checked_mul(pixels.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "Pixel dimensions overflow".to_string())?;
    if expected == 0 || pixels.bytes.len() < expected {
        return Err("Pixel buffer is empty or truncated".into());
    }
    let mut rgba = Vec::with_capacity(expected);
    for px in pixels.bytes[..expected].chunks_exact(4) {
        let a = px[3] as u32;
        let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
        let rgb = [un(px[2]), un(px[1]), un(px[0])];
        let rgb = if convert_p3 { p3_to_srgb_rgb(rgb) } else { rgb };
        rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], px[3]]);
    }
    encode_rgba_png(pixels.width, pixels.height, rgba)
}

/// Decodes a single frame of a GIF/WebP/image (or video poster) directly from `path` into PNG bytes.
pub fn extract_file_frame_png(path: &Path, is_video: bool, frame: usize) -> Result<Vec<u8>, String> {
    let pixels = if is_video {
        #[cfg(target_os = "macos")]
        { crate::macos::video::poster(path, 4096)? }
        #[cfg(target_os = "windows")]
        { crate::windows::video::poster(path, 4096)? }
        #[cfg(target_os = "linux")]
        { crate::linux::video::poster(path, 4096)? }
    } else {
        #[cfg(target_os = "macos")]
        { crate::macos::raster::decode_image(path, 16384, frame)?.0 }
        #[cfg(target_os = "windows")]
        { crate::windows::raster::decode_image(path, 16384, frame)?.0 }
        #[cfg(target_os = "linux")]
        { crate::linux::raster::decode_image(path, 16384, frame)?.0 }
    };
    let convert_p3 = cfg!(target_os = "macos") && !display_values();
    encode_pixels_png(&pixels, convert_p3)
}

struct SampleCache {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
    pixels: Pixels,
    #[cfg(test)]
    decodes: usize,
}

static SAMPLE_CACHE: std::sync::Mutex<Option<SampleCache>> = std::sync::Mutex::new(None);

fn sample_from_pixels(pixels: &Pixels, uv: [f64; 2]) -> Option<[u8; 4]> {
    let (w, h) = (pixels.width as usize, pixels.height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let x = ((uv[0].clamp(0., 1.) * w as f64) as usize).min(w - 1);
    let y = ((uv[1].clamp(0., 1.) * h as f64) as usize).min(h - 1);
    let i = (y * w + x) * 4;
    if i + 4 > pixels.bytes.len() {
        return None;
    }
    // Bitmaps are premultiplied BGRA (alpha first, 32-bit little endian).
    let [b, g, r, a] = [pixels.bytes[i], pixels.bytes[i + 1], pixels.bytes[i + 2], pixels.bytes[i + 3]];
    let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8 };
    Some([un(r), un(g), un(b), a])
}

/// Reads one straight-alpha RGBA pixel of an image file at normalized `uv` (0..1, top-left origin).
/// Keeps a 1-entry decoded 1024 px image cache so live `S`-probe pointer moves never re-decode per event.
pub fn sample_pixel(path: &Path, uv: [f64; 2]) -> Option<[u8; 4]> {
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    let modified = meta.modified().ok();
    {
        let guard = SAMPLE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.as_ref()
            && cached.path == path
            && cached.len == len
            && cached.modified == modified
        {
            return sample_from_pixels(&cached.pixels, uv);
        }
    }
    #[cfg(target_os = "macos")]
    let (pixels, _, _) = crate::macos::raster::decode_image(path, 1024, 0).ok()?;
    #[cfg(target_os = "windows")]
    let (pixels, _, _) = crate::windows::raster::decode_image(path, 1024, 0).ok()?;
    #[cfg(target_os = "linux")]
    let (pixels, _, _) = crate::linux::raster::decode_image(path, 1024, 0).ok()?;
    let rgba = sample_from_pixels(&pixels, uv);
    let mut guard = SAMPLE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(test)]
    let decodes = guard.as_ref().map_or(0, |c| c.decodes) + 1;
    *guard = Some(SampleCache {
        path: path.to_path_buf(),
        len,
        modified,
        pixels,
        #[cfg(test)]
        decodes,
    });
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_binding_gen_still_rebinds_when_the_root_or_board_changes() {
        let current = Board { root: "/a".into(), board: Some("one".into()), active: Some("one".into()), binding_gen: 3, ..Board::default() };
        // Selecting another board inside the same tab keeps textures and decodes.
        let active_only = Board { active: Some("two".into()), ..current.clone() };
        assert!(!active_only.needs_rebind(&current, false));
        assert!(!current.clone().needs_rebind(&current, false), "an identical board is not a rebind");
        // A host with no tab sessions passes `binding_gen: 0`; a board switch must still rebind.
        let other_board = Board { board: Some("two".into()), ..active_only.clone() };
        assert!(other_board.needs_rebind(&current, false));
        let other_root = Board { root: "/b".into(), ..active_only.clone() };
        assert!(other_root.needs_rebind(&current, false), "a library-root move must drop the old root's work");
        // A newer generation always rebinds, and a suspended renderer resumes on the next update.
        let newer = Board { binding_gen: 4, ..active_only.clone() };
        assert!(newer.needs_rebind(&current, false));
        assert!(current.clone().needs_rebind(&current, true));
    }

    #[test]
    fn text_mode_parses_env_and_requires_rust_text() {
        assert_eq!(parse_text_mode("field"), Some(TextMode::Field));
        assert_eq!(parse_text_mode(" FIELD "), Some(TextMode::Field));
        assert_eq!(parse_text_mode("raster"), Some(TextMode::Raster));
        assert_eq!(parse_text_mode("Raster"), Some(TextMode::Raster));
        assert_eq!(parse_text_mode(""), None);
        assert_eq!(parse_text_mode("other"), None);

        // Field requires rust_text() on live surfaces, even when MIREF_TEXT=field or use_text_mode(Field).
        assert_eq!(resolve_text_mode(None, TextMode::Field, false), TextMode::Raster);
        assert_eq!(resolve_text_mode(None, TextMode::Field, true), TextMode::Field);
        assert_eq!(resolve_text_mode(Some(TextMode::Field), TextMode::Raster, false), TextMode::Raster);
        assert_eq!(resolve_text_mode(Some(TextMode::Field), TextMode::Raster, true), TextMode::Field);
        assert_eq!(resolve_text_mode(Some(TextMode::Raster), TextMode::Field, true), TextMode::Raster);
    }

    #[test]
    fn offscreen_and_live_set_text_mode_resolution() {
        // Offscreen initial mode under MIREF_TEXT=field does not require rust_text().
        assert_eq!(resolve_text_mode(Some(TextMode::Field), TextMode::Raster, true), TextMode::Field);
        // Offscreen set_text_mode honours explicit requests even when MIREF_TEXT=field or raster.
        assert_eq!(
            resolve_set_text_mode(TextMode::Raster, TextMode::Field, Some(TextMode::Field), false, false, false),
            TextMode::Field
        );
        assert_eq!(
            resolve_set_text_mode(TextMode::Field, TextMode::Raster, Some(TextMode::Field), false, false, false),
            TextMode::Raster
        );
        assert_eq!(
            resolve_set_text_mode(TextMode::Raster, TextMode::Field, Some(TextMode::Raster), false, false, false),
            TextMode::Field
        );
        // Live surface respects MIREF_TEXT lock and rust_text requirement.
        assert_eq!(
            resolve_set_text_mode(TextMode::Field, TextMode::Raster, Some(TextMode::Field), true, true, false),
            TextMode::Field
        );
        assert_eq!(
            resolve_set_text_mode(TextMode::Raster, TextMode::Field, None, true, false, false),
            TextMode::Raster
        );
        assert_eq!(
            resolve_set_text_mode(TextMode::Raster, TextMode::Field, None, true, true, false),
            TextMode::Field
        );
        // OOM session latch rejects switching back to Field on both live and offscreen instances.
        assert_eq!(
            resolve_set_text_mode(TextMode::Raster, TextMode::Field, None, true, true, true),
            TextMode::Raster
        );
        assert_eq!(
            resolve_set_text_mode(TextMode::Raster, TextMode::Field, Some(TextMode::Field), false, false, true),
            TextMode::Raster
        );
    }

    /// Serializes tests that reset and count the process-wide `SAMPLE_CACHE`.
    static SAMPLE_CACHE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn sample_pixel_caches_decoded_image_for_repeated_probes() {
        // `SAMPLE_CACHE` is process-wide: any test that counts its decodes takes this lock first.
        let _serial = SAMPLE_CACHE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([200, 40, 20, 255]));
        img.put_pixel(1, 0, image::Rgba([10, 180, 240, 255]));
        let path = std::env::temp_dir().join(format!("miref-sample-pixel-cache-{}.png", std::process::id()));
        img.save(&path).expect("write temp png");

        {
            *SAMPLE_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let p0 = sample_pixel(&path, [0.1, 0.5]).expect("first sample");
        let decodes_after_first = SAMPLE_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().unwrap().decodes;
        let p1 = sample_pixel(&path, [0.9, 0.5]).expect("second cached sample");
        let decodes_after_second = SAMPLE_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().unwrap().decodes;
        let _ = std::fs::remove_file(&path);

        assert_eq!(decodes_after_first, 1);
        assert_eq!(decodes_after_second, 1, "second probe on same path must reuse the 1-entry cache");
        assert!(p0[0] > p0[2] && p0[3] == 255, "left pixel red-dominant: {p0:?}");
        assert!(p1[2] > p1[0] && p1[3] == 255, "right pixel blue-dominant: {p1:?}");
        assert_ne!(p0, p1);
    }

    #[test]
    fn perf_mode_parses_all_variants_and_pixels_encode_to_valid_png() {
        for (raw, expected) in [
            ("memory", PerfMode::Memory),
            ("disk", PerfMode::Disk),
            ("noCache", PerfMode::NoCache),
            ("no_cache", PerfMode::NoCache),
            ("lowZoom", PerfMode::LowZoom),
            ("low_zoom", PerfMode::LowZoom),
            ("unknown", PerfMode::Memory),
        ] {
            assert_eq!(PerfMode::parse(raw), expected, "raw={raw}");
            let desktop = if matches!(expected, PerfMode::Disk | PerfMode::NoCache) {
                PerfMode::Memory
            } else {
                expected
            };
            assert_eq!(PerfMode::from_preference(raw), desktop, "raw={raw}");
        }
        // Premultiplied BGRA: pixel 0 opaque red (B=0,G=0,R=255,A=255), pixel 1 50% green (B=0,G=128,R=0,A=128).
        let pixels = Pixels {
            width: 2,
            height: 1,
            bytes: vec![0, 0, 255, 255, 0, 128, 0, 128],
            mips: Vec::new(),
        };
        let png = encode_pixels_png(&pixels, false).expect("encode png");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .expect("decode png")
            .into_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 128]);
    }
}
