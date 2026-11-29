//! Colour maths and per-picker HSV state shared across every colour picker popover.
//!
//! Pure, wasm-clean module: converts between sRGB and HSV, clamps pointer inputs,
//! and preserves the user's hue when saturation or brightness reaches zero so the
//! hue bar marker never jumps.
use crate::ui::Value;
use ref_editor::ImageAdjust;
use std::collections::BTreeMap;

/// Colour in HSV coordinates (`h` in `0..=360`, `s` and `v` in `0..=1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hsv {
    /// Hue in degrees (`0.0..=360.0`, where both `0.0` and `360.0` are red).
    pub h: f32,
    /// Saturation (`0.0` = white/grey, `1.0` = full chroma).
    pub s: f32,
    /// Value / brightness (`0.0` = black, `1.0` = full brightness).
    pub v: f32,
}

/// Spectrum and RGB channel state carried by [`crate::ui::Widget::Colors`].
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Spectrum {
    /// Hue angle in `0.0..=360.0` degrees (preserved when `sat == 0` or `val == 0`).
    pub hue: f32,
    /// Saturation in `0.0..=1.0` (left = `0.0`, right = `1.0`).
    pub sat: f32,
    /// Value / brightness in `0.0..=1.0` (bottom = `0.0`, top = `1.0`).
    pub val: f32,
    /// Pure hue colour (`0xRRGGBBFF`) for the SV square's top-right corner and hue thumb.
    pub hue_rgba: u32,
    /// Current colour (`0xRRGGBBFF`) for the SV marker fill.
    pub current_rgba: u32,
    /// RGB channels `[r, g, b]` in `0..=255`.
    pub rgb: [u8; 3],
    /// Opacity of the current colour in `0..=255` (`255` = opaque; `#rrggbbaa` values keep their alpha).
    #[serde(skip)]
    pub alpha: u8,
}

/// Result of decoding one colour picker UI event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerAction {
    /// Live colour change while dragging (`#rrggbb`); preview without pushing an undo step.
    Preview(String),
    /// Discrete committed colour change (`#rrggbb`, or empty string to clear).
    Commit(String),
    /// Active drag ended; commit the current preview as one undo step.
    EndDrag,
    /// Invalid hex text submitted via the hex field.
    InvalidHex(String),
}

/// Seven ordered pure-hue stops (`0°`, `60°`, `120°`, `180°`, `240°`, `300°`, `360°`) as `0xRRGGBBFF`.
pub const HUE_STOPS: [u32; 7] = [
    0xff00_00ff,
    0xffff_00ff,
    0x00ff_00ff,
    0x00ff_ffff,
    0x0000_ffff,
    0xff00_ffff,
    0xff00_00ff,
];

/// Clamp a normalized coordinate to `0.0..=1.0`, mapping non-finite values to `0.0`.
pub fn clamp_unit(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// Clamp a hue angle in degrees to `0.0..=360.0`, mapping non-finite values to `0.0`.
pub fn clamp_hue(h: f32) -> f32 {
    if h.is_finite() { h.clamp(0.0, 360.0) } else { 0.0 }
}

/// Parse `#rrggbb`, `rrggbb`, `#rgb` or `rgb` into `[r, g, b]`; `#rrggbbaa` / `#rgba` are accepted and the alpha dropped.
pub fn parse_hex(raw: &str) -> Option<[u8; 3]> {
    parse_hex_alpha(raw).map(|(rgb, _)| rgb)
}

/// Parse `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` (the `#` is optional) into `([r, g, b], alpha)`; alpha is `255` when absent.
pub fn parse_hex_alpha(raw: &str) -> Option<([u8; 3], u8)> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    let digit = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|d| d * 17);
    match hex.len() {
        6 => Some(([pair(0)?, pair(2)?, pair(4)?], 255)),
        8 => Some(([pair(0)?, pair(2)?, pair(4)?], pair(6)?)),
        3 => Some(([digit(0)?, digit(1)?, digit(2)?], 255)),
        4 => Some(([digit(0)?, digit(1)?, digit(2)?], digit(3)?)),
        _ => None,
    }
}

/// Short label for a colour value: lowercase `#rrggbb`, with the alpha byte appended only when below 100%.
/// Unparseable text is returned unchanged.
pub fn display_hex(raw: &str) -> String {
    match parse_hex_alpha(raw) {
        Some((rgb, 255)) => format_hex(rgb),
        Some((rgb, a)) => format!("{}{a:02x}", format_hex(rgb)),
        None => raw.to_owned(),
    }
}

/// Whether the typed hex (`#rgba` / `#rrggbbaa`, `#` optional) carries its own alpha.
fn typed_alpha(raw: &str) -> bool {
    matches!(raw.trim().trim_start_matches('#').len(), 4 | 8)
}

/// `format_hex(rgb)` plus the alpha byte of `current` when that is below 100%, so picker edits keep transparency.
fn hex_keeping_alpha(rgb: [u8; 3], current: &str) -> String {
    match parse_hex_alpha(current) {
        Some((_, a)) if a < 255 => format!("{}{a:02x}", format_hex(rgb)),
        _ => format_hex(rgb),
    }
}

/// Format `[r, g, b]` as lowercase `#rrggbb`.
pub fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

/// Pack `[r, g, b]` with full opacity as `0xRRGGBBFF`.
pub fn rgb_u32(rgb: [u8; 3]) -> u32 {
    u32::from_be_bytes([rgb[0], rgb[1], rgb[2], 0xff])
}

/// Convert sRGB `[r, g, b]` to HSV, keeping `fallback_hue` whenever saturation or value is 0.
pub fn rgb_to_hsv(rgb: [u8; 3], fallback_hue: f32) -> Hsv {
    let r = rgb[0] as f32 / 255.0;
    let g = rgb[1] as f32 / 255.0;
    let b = rgb[2] as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let v = max;
    let s = if max <= 0.0 { 0.0 } else { delta / max };
    let fallback = clamp_hue(fallback_hue);
    let h = if delta <= 1e-6 {
        fallback
    } else {
        let raw = if (max - r).abs() <= 1e-6 {
            60.0 * (((g - b) / delta).rem_euclid(6.0))
        } else if (max - g).abs() <= 1e-6 {
            60.0 * (((b - r) / delta) + 2.0)
        } else {
            60.0 * (((r - g) / delta) + 4.0)
        };
        let clamped = clamp_hue(raw);
        if clamped <= 1e-4 && fallback >= 359.5 { 360.0 } else { clamped }
    };
    Hsv { h, s, v }
}

/// Convert HSV to sRGB `[r, g, b]`, clamping all components to valid bounds.
pub fn hsv_to_rgb(hsv: Hsv) -> [u8; 3] {
    let h = clamp_hue(hsv.h).rem_euclid(360.0);
    let s = clamp_unit(hsv.s);
    let v = clamp_unit(hsv.v);
    let c = v * s;
    let sector = h / 60.0;
    let x = c * (1.0 - (sector % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = if sector < 1.0 {
        (c, x, 0.0)
    } else if sector < 2.0 {
        (x, c, 0.0)
    } else if sector < 3.0 {
        (0.0, c, x)
    } else if sector < 4.0 {
        (0.0, x, c)
    } else if sector < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to_u8 = |f: f32| (f.clamp(0.0, 1.0) * 255.0).round() as u8;
    [to_u8(r1 + m), to_u8(g1 + m), to_u8(b1 + m)]
}

/// Pure saturated hue colour as `0xRRGGBBFF`.
pub fn hue_u32(hue: f32) -> u32 {
    rgb_u32(hsv_to_rgb(Hsv { h: clamp_hue(hue), s: 1.0, v: 1.0 }))
}

/// Perceived luminance in `0.0..=255.0`.
pub fn luminance(rgb: [u8; 3]) -> f32 {
    0.2126 * rgb[0] as f32 + 0.7152 * rgb[1] as f32 + 0.0722 * rgb[2] as f32
}

/// Apply the Adjust Color transfer function to one straight-alpha RGB colour.
///
/// This is the same function as the WGSL/PixiJS shader after un-premultiplication, so a CPU export,
/// a thumbnail and the live canvas agree. Sharpness is ignored here (it needs neighbouring pixels);
/// use [`apply_image_adjust_rgba`] for images.
pub fn apply_image_adjust_pixel(rgb: [u8; 3], adjust: &ImageAdjust) -> [u8; 3] {
    if adjust.is_identity() {
        return rgb;
    }
    let out = adjust_transfer([rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0], adjust);
    [
        (out[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (out[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (out[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Apply Adjust Color to a straight-alpha RGBA buffer in place (the layout decoded by `image`).
///
/// Sections 2.7's un-premultiplied transfer function is applied to straight RGB; alpha is preserved
/// and fully transparent pixels are left untouched. Sharpness is a 5-tap unsharp mask whose neighbour
/// coordinates clamp at the image border, so no pixel outside the buffer is sampled.
pub fn apply_image_adjust_rgba(pixels: &mut [u8], width: u32, height: u32, adjust: &ImageAdjust) {
    apply_image_adjust_rgba_in_crop(pixels, width, height, adjust, [0.0, 0.0, 1.0, 1.0]);
}

/// First and last texel indices whose centers are within the crop, with a one-texel fallback.
pub(crate) fn crop_texel_limits(start: f64, span: f64, size: u32) -> [isize; 2] {
    let first = (start * f64::from(size) - 0.5).ceil() as isize;
    let last = ((start + span) * f64::from(size) - 0.5).floor() as isize;
    let last = last.clamp(0, size.saturating_sub(1) as isize);
    [first.clamp(0, last), last]
}

/// Apply the same adjustment to the source buffer with sharpening taps confined to the crop.
pub(crate) fn apply_image_adjust_rgba_in_crop(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    adjust: &ImageAdjust,
    crop: [f64; 4],
) {
    if adjust.is_identity() || width == 0 || height == 0 {
        return;
    }
    let (w, h) = (width as usize, height as usize);
    let Some(len) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else { return };
    if pixels.len() < len {
        return;
    }
    let sharpen = adjust.sharpness.abs() > 1e-4;
    let original = sharpen.then(|| pixels[..len].to_vec());
    let [left, right] = crop_texel_limits(crop[0], crop[2], width);
    let [top, bottom] = crop_texel_limits(crop[1], crop[3], height);
    let sample = |src: &[u8], x: isize, y: isize| {
        texel_rgb(src, w, x.clamp(left, right) as usize, y.clamp(top, bottom) as usize)
    };
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let alpha = pixels[i + 3];
            if alpha == 0 {
                continue;
            }
            let mut rgb = [
                pixels[i] as f32 / 255.0,
                pixels[i + 1] as f32 / 255.0,
                pixels[i + 2] as f32 / 255.0,
            ];
            if let Some(src) = &original {
                let (x, y) = (x as isize, y as isize);
                rgb = sample(src, x, y);
                let up = sample(src, x, y - 1);
                let down = sample(src, x, y + 1);
                let left = sample(src, x - 1, y);
                let right = sample(src, x + 1, y);
                for c in 0..3 {
                    let average = 0.25 * (up[c] + down[c] + left[c] + right[c]);
                    rgb[c] = (rgb[c] + adjust.sharpness * (rgb[c] - average)).clamp(0.0, 1.0);
                }
            }
            let out = adjust_transfer(rgb, adjust);
            pixels[i] = (out[0].clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[i + 1] = (out[1].clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[i + 2] = (out[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
}

/// Transparent taps contribute black, matching the shader's un-premultiply of a zero texel.
fn texel_rgb(src: &[u8], w: usize, x: usize, y: usize) -> [f32; 3] {
    let i = (y * w + x) * 4;
    if src[i + 3] == 0 {
        return [0.0; 3];
    }
    [src[i] as f32 / 255.0, src[i + 1] as f32 / 255.0, src[i + 2] as f32 / 255.0]
}

/// The un-premultiplied transfer function of Section 2.7 (levels, exposure, shadows/highlights,
/// contrast, temperature/tint, saturation, sepia). Input and output are straight linear-ish sRGB values.
fn adjust_transfer(mut rgb: [f32; 3], adjust: &ImageAdjust) -> [f32; 3] {
    // Levels: stretch black/white and apply the mid-tone gamma.
    let span = (adjust.levels_white - adjust.levels_black).max(0.001);
    let gamma = 0.5f32.ln() / adjust.levels_mid.clamp(0.05, 0.95).ln();
    for c in &mut rgb {
        *c = (((*c - adjust.levels_black) / span).clamp(0.0, 1.0)).powf(gamma);
    }
    // Exposure: -1..=1 maps to -2..=+2 stops.
    let exposure = (adjust.exposure * 2.0).exp2();
    for c in &mut rgb {
        *c *= exposure;
    }
    // Shadows and highlights: luminance-weighted smooth masks.
    let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    let shadow_weight = (1.0 - luma.clamp(0.0, 1.0)).powi(2);
    let highlight_weight = luma.clamp(0.0, 1.0).powi(2);
    let tone = adjust.shadows * 0.6 * shadow_weight + adjust.highlights * 0.6 * highlight_weight;
    for c in &mut rgb {
        *c += *c * tone;
    }
    // Contrast.
    let contrast = if adjust.contrast > 0.0 {
        1.0 + adjust.contrast * 0.75
    } else {
        1.0 / (1.0 - adjust.contrast * 0.75).max(0.1)
    };
    for c in &mut rgb {
        *c = (*c - 0.5) * contrast + 0.5;
    }
    // Temperature and tint.
    rgb[0] += adjust.temperature * 0.15;
    rgb[2] -= adjust.temperature * 0.15;
    rgb[1] -= adjust.tint * 0.15;
    rgb[0] += adjust.tint * 0.075;
    rgb[2] += adjust.tint * 0.075;
    // Saturation around the luminance.
    let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    for c in &mut rgb {
        *c = luma + (*c - luma) * (1.0 + adjust.saturation);
    }
    // Sepia.
    if adjust.sepia != 0.0 {
        let sepia = [
            0.393 * rgb[0] + 0.769 * rgb[1] + 0.189 * rgb[2],
            0.349 * rgb[0] + 0.686 * rgb[1] + 0.168 * rgb[2],
            0.272 * rgb[0] + 0.534 * rgb[1] + 0.131 * rgb[2],
        ];
        for c in 0..3 {
            rgb[c] += (sepia[c] - rgb[c]) * adjust.sepia;
        }
    }
    rgb
}

/// 256-bin luminance histogram of straight-alpha RGBA pixels. Fully transparent pixels are skipped
/// so transparent padding does not read as black. Returns zero counts for an empty buffer.
pub fn luminance_histogram(rgba: &[u8]) -> [u32; 256] {
    let mut histogram = [0u32; 256];
    for pixel in rgba.chunks_exact(4) {
        if pixel[3] == 0 {
            continue;
        }
        let bin = (luminance([pixel[0], pixel[1], pixel[2]]).round() as i32).clamp(0, 255) as usize;
        histogram[bin] += 1;
    }
    histogram
}

/// Luminance histogram normalized to `0..=100` in 64 bars for the Adjust Color widget.
///
/// Each bar aggregates four of the 256 luminance bins; a uniform image fills every bar at `100`.
pub fn compute_histogram(rgba: &[u8]) -> [u8; 64] {
    luminance_histogram_bars(&luminance_histogram(rgba))
}

pub(crate) fn luminance_histogram_bars(histogram: &[u32; 256]) -> [u8; 64] {
    let mut sums = [0u32; 64];
    for (sum, chunk) in sums.iter_mut().zip(histogram.chunks_exact(4)) {
        *sum = chunk.iter().sum();
    }
    let peak = sums.iter().copied().max().unwrap_or(0);
    let mut bars = [0u8; 64];
    if peak == 0 {
        return bars;
    }
    for (bar, sum) in bars.iter_mut().zip(sums) {
        *bar = ((sum * 100 + peak / 2) / peak).min(100) as u8;
    }
    bars
}

/// Cache key for the current Adjust Color panel's source luminance.
#[derive(Clone, Debug, PartialEq)]
pub struct AdjustHistogramSource {
    /// Content-addressed asset hash.
    pub asset: String,
    /// Normalized rectangular crop used for the thumbnail.
    pub crop: Option<[f64; 4]>,
}

pub(crate) fn normalize_luminance_bins(histogram: &[u32; 256]) -> Vec<u8> {
    let peak = u64::from(*histogram.iter().max().unwrap()).max(1);
    histogram.iter().map(|&count| ((u64::from(count) * 100 + peak / 2) / peak) as u8).collect()
}

/// Sample a straight-alpha pixel from a still image at a core-calculated UV.
pub fn sample_adjust_pixel(bytes: &[u8], uv: [f64; 2]) -> Option<[u8; 4]> {
    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let x = ((uv[0] * f64::from(image.width())) as u32).min(image.width().checked_sub(1)?);
    let y = ((uv[1] * f64::from(image.height())) as u32).min(image.height().checked_sub(1)?);
    Some(image.get_pixel(x, y).0)
}

/// Luminance value (`0.0..=1.0`) at `fraction` (`0.0..=1.0`) of the cumulative histogram.
pub fn cumulative_percentile(histogram: &[u32; 256], fraction: f32) -> f32 {
    let total: u64 = histogram.iter().map(|&n| n as u64).sum();
    if total == 0 {
        return 0.0;
    }
    let target = (fraction.clamp(0.0, 1.0) as f64 * total as f64).ceil().max(1.0);
    let mut cumulative = 0u64;
    for (bin, &count) in histogram.iter().enumerate() {
        cumulative += count as u64;
        if cumulative as f64 >= target {
            return bin as f32 / 255.0;
        }
    }
    1.0
}

/// Auto Levels: 1st/99th luminance percentiles as `(levels_black, levels_mid, levels_white)`.
///
/// A flat or nearly flat image (less than `0.01` of range) returns the identity levels `(0, 0.5, 1)`
/// so Auto Levels never produces an invalid `levels_black >= levels_white` pair.
pub fn auto_levels(rgba: &[u8]) -> (f32, f32, f32) {
    let histogram = luminance_histogram(rgba);
    auto_levels_from_histogram(&histogram)
}

pub(crate) fn auto_levels_from_histogram(histogram: &[u32; 256]) -> (f32, f32, f32) {
    let black = cumulative_percentile(histogram, 0.01);
    let white = cumulative_percentile(histogram, 0.99);
    if white < black + 0.01 {
        return (0.0, 0.5, 1.0);
    }
    (black, 0.5, white)
}

/// Solve `(temperature, tint)` that neutralizes the sample colour (white-point eyedropper).
///
/// Temperature changes `r - b` by `0.3` per unit and tint changes `g - (r + b) / 2` by `0.225`, so
/// the two equations are independent. Values are clamped to `-1.0..=1.0`.
pub fn white_balance_from_sample(r: u8, g: u8, b: u8) -> (f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let temperature = (-(r - b) / 0.3).clamp(-1.0, 1.0);
    let tint = ((g - 0.5 * (r + b)) / 0.225).clamp(-1.0, 1.0);
    (temperature, tint)
}

/// Hue-first sort key with low-saturation greys and near-blacks grouped at the end, light to dark.
pub fn sort_key(rgb: [u8; 3]) -> (u8, f32, f32, f32) {
    let hsv = rgb_to_hsv(rgb, 0.0);
    let luma = luminance(rgb);
    if hsv.s < 0.12 || hsv.v < 0.08 {
        (1, -luma, -hsv.v, hsv.s)
    } else {
        (0, hsv.h.rem_euclid(360.0), -hsv.s, -luma)
    }
}

/// Compare optional RGB colours by hue (chromatic first, then greys light-to-dark, then missing).
pub fn cmp_sort_color(a: Option<[u8; 3]>, b: Option<[u8; 3]>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(ca), Some(cb)) => {
            let ka = sort_key(ca);
            let kb = sort_key(cb);
            ka.0.cmp(&kb.0)
                .then_with(|| ka.1.total_cmp(&kb.1))
                .then_with(|| ka.2.total_cmp(&kb.2))
                .then_with(|| ka.3.total_cmp(&kb.3))
        }
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn is_background_cluster(rgb: [u8; 3]) -> bool {
    let hsv = rgb_to_hsv(rgb, 0.0);
    hsv.v < 0.08 || (hsv.s < 0.10 && hsv.v > 0.92)
}

/// Compute an image's dominant colour from straight-alpha RGBA pixels by downsampling to at most
/// `32×32`, running deterministic k-means (`k = 3`), and picking the largest non-background cluster.
pub fn dominant_color_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<[u8; 3]> {
    if width == 0 || height == 0 { return None; }
    let needed = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if rgba.len() < needed { return None; }
    let max_dim = width.max(height);
    let (tw, th) = if max_dim <= 32 {
        (width, height)
    } else {
        let scale = 32.0 / max_dim as f32;
        (((width as f32 * scale).round() as u32).clamp(1, 32), ((height as f32 * scale).round() as u32).clamp(1, 32))
    };
    let mut pixels: Vec<[f32; 3]> = Vec::with_capacity((tw * th) as usize);
    let mut fallback: Vec<[f32; 3]> = Vec::new();
    for oy in 0..th {
        let sy = (((oy as u64 * height as u64) + height as u64 / 2) / th as u64).min(height as u64 - 1) as usize;
        for ox in 0..tw {
            let sx = (((ox as u64 * width as u64) + width as u64 / 2) / tw as u64).min(width as u64 - 1) as usize;
            let idx = (sy * width as usize + sx) * 4;
            let a = rgba[idx + 3];
            let rgb = [rgba[idx] as f32, rgba[idx + 1] as f32, rgba[idx + 2] as f32];
            if a >= 128 { pixels.push(rgb); } else if a > 0 { fallback.push(rgb); }
        }
    }
    if pixels.is_empty() { pixels = fallback; }
    if pixels.is_empty() { return None; }

    let dist2 = |a: [f32; 3], b: [f32; 3]| {
        let (dr, dg, db) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
        dr * dr + dg * dg + db * db
    };
    let mut centroids = [pixels[0]; 3];
    let mut k = 1usize;
    while k < 3 {
        let mut best_d = 0.0f32;
        let mut best_p = pixels[0];
        for &p in &pixels {
            let mut d = f32::INFINITY;
            for c in &centroids[..k] { d = d.min(dist2(p, *c)); }
            if d > best_d { best_d = d; best_p = p; }
        }
        if best_d <= 1e-3 { break; }
        centroids[k] = best_p;
        k += 1;
    }

    let mut labels = vec![0usize; pixels.len()];
    let mut counts = [0usize; 3];
    for _ in 0..12 {
        let mut changed = false;
        let mut sums = [[0.0f64; 3]; 3];
        counts = [0usize; 3];
        for (i, &p) in pixels.iter().enumerate() {
            let mut best = 0;
            let mut best_d = dist2(p, centroids[0]);
            for c in 1..k {
                let d = dist2(p, centroids[c]);
                if d < best_d { best_d = d; best = c; }
            }
            if labels[i] != best { labels[i] = best; changed = true; }
            counts[best] += 1;
            sums[best][0] += f64::from(p[0]);
            sums[best][1] += f64::from(p[1]);
            sums[best][2] += f64::from(p[2]);
        }
        for c in 0..k {
            if counts[c] > 0 {
                let n = counts[c] as f64;
                centroids[c] = [(sums[c][0] / n) as f32, (sums[c][1] / n) as f32, (sums[c][2] / n) as f32];
            }
        }
        if !changed { break; }
    }

    let mut clusters: Vec<(usize, [u8; 3])> = (0..k)
        .filter(|&c| counts[c] > 0)
        .map(|c| {
            let rgb = [
                centroids[c][0].round().clamp(0.0, 255.0) as u8,
                centroids[c][1].round().clamp(0.0, 255.0) as u8,
                centroids[c][2].round().clamp(0.0, 255.0) as u8,
            ];
            (counts[c], rgb)
        })
        .collect();
    clusters.sort_by(|a, b| b.0.cmp(&a.0));
    let min_non_bg = (pixels.len() / 10).max(1);
    clusters
        .iter()
        .find(|&&(cnt, rgb)| cnt >= min_non_bg && !is_background_cluster(rgb))
        .or_else(|| clusters.first())
        .map(|&(_, rgb)| rgb)
}

/// Decode encoded image bytes, downsample to at most `32×32`, and compute its dominant colour.
pub fn dominant_color_from_bytes(bytes: &[u8]) -> Option<[u8; 3]> {
    let img = image::load_from_memory(bytes).ok()?;
    let small = if img.width() > 32 || img.height() > 32 {
        img.resize(32, 32, image::imageops::FilterType::Nearest)
    } else {
        img
    };
    let rgba = small.to_rgba8();
    dominant_color_rgba(rgba.width(), rgba.height(), rgba.as_raw())
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    synced: String,
    hsv: Hsv,
}

/// Per-picker HSV memory owned by [`crate::Core`].
#[derive(Default)]
pub struct State {
    entries: BTreeMap<String, Entry>,
}

impl State {
    /// Return the current HSV coordinates for picker `id`, syncing from `current` when it changed externally.
    pub fn hsv(&self, id: &str, current: &str) -> Hsv {
        let existing = self.entries.get(id);
        let fallback_hue = existing.map_or(0.0, |e| e.hsv.h);
        match parse_hex(current) {
            Some(rgb) => {
                let norm = format_hex(rgb);
                if let Some(entry) = existing
                    && entry.synced == norm
                {
                    return entry.hsv;
                }
                rgb_to_hsv(rgb, fallback_hue)
            }
            None => existing.map_or(Hsv { h: fallback_hue, s: 0.0, v: 0.0 }, |e| {
                if e.synced.is_empty() { e.hsv } else { Hsv { h: e.hsv.h, s: 0.0, v: 0.0 } }
            }),
        }
    }

    /// Build the [`Spectrum`] snapshot for rendering picker `id` at colour `current`.
    pub fn spectrum(&self, id: &str, current: &str) -> Spectrum {
        let hsv = self.hsv(id, current);
        let rgb = parse_hex(current).unwrap_or_else(|| hsv_to_rgb(hsv));
        Spectrum {
            hue: clamp_hue(hsv.h),
            sat: clamp_unit(hsv.s),
            val: clamp_unit(hsv.v),
            hue_rgba: hue_u32(hsv.h),
            current_rgba: rgb_u32(rgb),
            rgb,
            alpha: parse_hex_alpha(current).map_or(255, |(_, a)| a),
        }
    }

    /// Update saturation (`nx`) and brightness (`1.0 - ny`) from a pointer position in `0..=1`.
    pub fn set_sv(&mut self, id: &str, current: &str, nx: f32, ny: f32) -> String {
        let prev = self.hsv(id, current);
        let hsv = Hsv {
            h: clamp_hue(prev.h),
            s: clamp_unit(nx),
            v: clamp_unit(1.0 - clamp_unit(ny)),
        };
        let rgb = hsv_to_rgb(hsv);
        self.entries.insert(id.into(), Entry { synced: format_hex(rgb), hsv });
        hex_keeping_alpha(rgb, current)
    }

    /// Update hue from a horizontal bar position `nx` in `0..=1`, keeping saturation and value.
    pub fn set_hue(&mut self, id: &str, current: &str, nx: f32) -> String {
        let prev = self.hsv(id, current);
        let hsv = Hsv {
            h: clamp_unit(nx) * 360.0,
            s: clamp_unit(prev.s),
            v: clamp_unit(prev.v),
        };
        let rgb = hsv_to_rgb(hsv);
        self.entries.insert(id.into(), Entry { synced: format_hex(rgb), hsv });
        hex_keeping_alpha(rgb, current)
    }

    /// Update one RGB channel (`0` = R, `1` = G, `2` = B) in `0..=255`, preserving hue on greys/black.
    pub fn set_channel(&mut self, id: &str, current: &str, channel: usize, amount: f64) -> Option<String> {
        if channel >= 3 || !amount.is_finite() {
            return None;
        }
        let prev = self.hsv(id, current);
        let mut rgb = parse_hex(current).unwrap_or_else(|| hsv_to_rgb(prev));
        rgb[channel] = amount.round().clamp(0.0, 255.0) as u8;
        let hsv = rgb_to_hsv(rgb, prev.h);
        self.entries.insert(id.into(), Entry { synced: format_hex(rgb), hsv });
        Some(hex_keeping_alpha(rgb, current))
    }

    /// Sync stored HSV after an external colour change (swatch click, hex input, or clear).
    pub fn sync_external(&mut self, id: &str, hex_or_empty: &str) {
        let prev_hue = self.entries.get(id).map_or(0.0, |e| e.hsv.h);
        if let Some(rgb) = parse_hex(hex_or_empty) {
            let norm = format_hex(rgb);
            let hsv = rgb_to_hsv(rgb, prev_hue);
            self.entries.insert(id.into(), Entry { synced: norm, hsv });
        } else {
            self.entries.insert(
                id.into(),
                Entry { synced: String::new(), hsv: Hsv { h: prev_hue, s: 0.0, v: 0.0 } },
            );
        }
    }

    /// Decode a colour picker sub-event (`{base}:sv`, `{base}:hue`, `{base}:rgb:{0..2}`,
    /// `{base}:hex`, `{base}:swatch`, `{base}:commit`).
    pub fn handle_event(
        &mut self,
        base_id: &str,
        id: &str,
        value: &Value,
        current: &str,
        clearable: bool,
    ) -> Option<PickerAction> {
        let suffix = id.strip_prefix(base_id)?.strip_prefix(':')?;
        match (suffix, value) {
            ("sv", Value::Point(nx, ny)) => Some(PickerAction::Preview(self.set_sv(base_id, current, *nx, *ny))),
            ("hue", Value::Number(nx)) => Some(PickerAction::Preview(self.set_hue(base_id, current, *nx as f32))),
            ("commit", Value::Click) => Some(PickerAction::EndDrag),
            ("swatch", Value::Text(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("transparent") || trimmed.eq_ignore_ascii_case("none") {
                    if clearable {
                        self.sync_external(base_id, "");
                        return Some(PickerAction::Commit(String::new()));
                    }
                    return None;
                }
                let rgb = parse_hex(trimmed)?;
                let hex = format_hex(rgb);
                self.sync_external(base_id, &hex);
                Some(PickerAction::Commit(hex))
            }
            ("hex", Value::Text(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || (clearable && (trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("transparent"))) {
                    if clearable {
                        self.sync_external(base_id, "");
                        return Some(PickerAction::Commit(String::new()));
                    }
                    return Some(PickerAction::InvalidHex(raw.clone()));
                }
                if let Some((rgb, alpha)) = parse_hex_alpha(trimmed) {
                    let hex = if typed_alpha(trimmed) {
                        if alpha < 255 { format!("{}{alpha:02x}", format_hex(rgb)) } else { format_hex(rgb) }
                    } else {
                        hex_keeping_alpha(rgb, current)
                    };
                    self.sync_external(base_id, &hex);
                    Some(PickerAction::Commit(hex))
                } else {
                    Some(PickerAction::InvalidHex(raw.clone()))
                }
            }
            (other, val) if other.starts_with("rgb:") => {
                let ch = other["rgb:".len()..].parse::<usize>().ok()?;
                match val {
                    Value::Number(amount) => {
                        let hex = self.set_channel(base_id, current, ch, *amount)?;
                        Some(PickerAction::Preview(hex))
                    }
                    Value::Text(raw) => {
                        let amount = raw.trim().parse::<f64>().ok()?;
                        let hex = self.set_channel(base_id, current, ch, amount)?;
                        Some(PickerAction::Commit(hex))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_hsv_roundtrip_and_corners() {
        let samples = [
            [255, 0, 0],
            [255, 255, 0],
            [0, 255, 0],
            [0, 255, 255],
            [0, 0, 255],
            [255, 0, 255],
            [255, 255, 255],
            [0, 0, 0],
            [128, 128, 128],
            [0xdc, 0xa7, 0x4e],
            [0x24, 0x1e, 0x12],
            [0x4c, 0xc3, 0x90],
        ];
        for rgb in samples {
            let hsv = rgb_to_hsv(rgb, 210.0);
            assert_eq!(hsv_to_rgb(hsv), rgb, "roundtrip failed for {rgb:?}");
        }
        // Top-right of SV is pure hue, top-left is white, bottom is black.
        assert_eq!(hsv_to_rgb(Hsv { h: 120.0, s: 1.0, v: 1.0 }), [0, 255, 0]);
        assert_eq!(hsv_to_rgb(Hsv { h: 120.0, s: 0.0, v: 1.0 }), [255, 255, 255]);
        assert_eq!(hsv_to_rgb(Hsv { h: 120.0, s: 1.0, v: 0.0 }), [0, 0, 0]);
    }

    #[test]
    fn keeps_hue_when_saturation_or_value_hits_zero() {
        let mut state = State::default();
        // Start with blue hue (240°).
        let blue = state.set_hue("p", "#4aa3ff", 240.0 / 360.0);
        assert_eq!(state.spectrum("p", &blue).hue, 240.0);

        // Drag to bottom-right (black, v = 0, s = 1): hue stays 240° and sat stays 1.
        let black = state.set_sv("p", &blue, 1.0, 1.0);
        assert_eq!(black, "#000000");
        let spec = state.spectrum("p", &black);
        assert_eq!(spec.hue, 240.0);
        assert_eq!(spec.sat, 1.0);
        assert_eq!(spec.val, 0.0);
        assert_eq!(spec.hue_rgba, 0x0000_ffff);

        // Drag to top-left (white, s = 0, v = 1): hue still stays 240°.
        let white = state.set_sv("p", &black, 0.0, 0.0);
        assert_eq!(white, "#ffffff");
        assert_eq!(state.spectrum("p", &white).hue, 240.0);

        // External grey hex input keeps the stored 240° hue.
        state.sync_external("p", "#808080");
        let grey = state.spectrum("p", "#808080");
        assert_eq!(grey.hue, 240.0);
        assert_eq!(grey.sat, 0.0);
    }

    #[test]
    fn clamps_pointer_and_channel_inputs_and_keeps_right_edge_hue() {
        let mut state = State::default();
        // Dragging past the far right of the hue bar stays at 360°, not snapping to 0°.
        let red = state.set_hue("p", "#4aa3ff", 1.5);
        assert_eq!(state.spectrum("p", &red).hue, 360.0);
        assert_eq!(state.spectrum("p", &red).hue_rgba, 0xff00_00ff);

        // Out-of-range and non-finite SV coordinates clamp cleanly.
        assert_eq!(state.set_sv("p", &red, -0.5, -0.5), "#ffffff");
        assert_eq!(state.set_sv("p", "#ffffff", 2.0, 2.0), "#000000");
        assert_eq!(state.set_sv("p", "#000000", f32::NAN, f32::INFINITY), "#ffffff");

        // Channel clamping.
        assert_eq!(state.set_channel("p", "#000000", 0, 999.0).as_deref(), Some("#ff0000"));
        assert_eq!(state.set_channel("p", "#ff0000", 0, -20.0).as_deref(), Some("#000000"));
        assert_eq!(state.set_channel("p", "#000000", 3, 10.0), None);
        assert_eq!(state.set_channel("p", "#000000", 0, f64::NAN), None);
    }

    #[test]
    fn hue_sort_orders_spectrum_with_greys_last_light_to_dark() {
        let mut colours = vec![
            ("black", [0, 0, 0]),
            ("blue", [20, 80, 240]),
            ("mid_grey", [128, 128, 128]),
            ("green", [30, 210, 60]),
            ("white", [250, 250, 250]),
            ("red", [235, 30, 30]),
            ("magenta", [220, 30, 200]),
            ("yellow", [240, 220, 20]),
            ("dark_grey", [50, 50, 50]),
            ("cyan", [20, 210, 220]),
        ];
        colours.sort_by(|a, b| cmp_sort_color(Some(a.1), Some(b.1)));
        let names: Vec<&str> = colours.into_iter().map(|(n, _)| n).collect();
        assert_eq!(
            names,
            vec!["red", "yellow", "green", "cyan", "blue", "magenta", "white", "mid_grey", "dark_grey", "black"]
        );
    }

    #[test]
    fn dominant_color_picks_larger_non_background_area() {
        // 75% blue, 25% red synthetic 64x64 image -> picks blue.
        let mut rgba = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64 {
            for x in 0..64 {
                let c = if x < 48 && y < 64 { [25u8, 90, 230] } else { [230u8, 35, 35] };
                rgba.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        let dom = dominant_color_rgba(64, 64, &rgba).expect("dominant colour");
        assert!(dom[2] > 200 && dom[0] < 60, "expected blue dominant colour, got {dom:?}");

        // 70% white background + 30% green subject -> skips background cluster and picks green.
        let mut bg_rgba = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64 {
            for x in 0..64 {
                let c = if x < 20 && y < 64 { [40u8, 200, 70] } else { [255u8, 255, 255] };
                bg_rgba.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        let dom_fg = dominant_color_rgba(64, 64, &bg_rgba).expect("dominant colour");
        assert!(dom_fg[1] > 170 && dom_fg[0] < 80, "expected green foreground colour, got {dom_fg:?}");
    }

    #[test]
    fn picker_opens_on_current_colour_with_alpha() {
        let state = State::default();
        let sp = state.spectrum("sel:color:box", "#18762ed9");
        assert_eq!(sp.rgb, [0x18, 0x76, 0x2e]);
        assert_eq!(sp.alpha, 0xd9);
        assert_eq!(sp.current_rgba, 0x1876_2eff);
        assert!((sp.hue - 134.0).abs() < 2.0 && sp.sat > 0.5 && sp.val > 0.3 && sp.val < 0.6);
        assert_eq!(display_hex("#18762ed9"), "#18762ed9");
        assert_eq!(display_hex("#FFFFFFFF"), "#ffffff");
    }

    #[test]
    fn picker_edits_update_each_other_and_keep_alpha() {
        let mut state = State::default();
        let cur = "#18762ed9";
        let hex = state.set_channel("p", cur, 0, 255.0).unwrap();
        assert_eq!(hex, "#ff762ed9");
        let sp = state.spectrum("p", &hex);
        assert_eq!(sp.rgb[0], 255);
        assert_eq!(sp.alpha, 0xd9);
        let moved = state.set_hue("p", &hex, 0.0);
        assert!(moved.ends_with("d9") && moved.len() == 9);
        assert_eq!(state.set_sv("p", "#000000", 1.0, 0.0), "#ff0000");
    }

    #[test]
    fn hex_commit_keeps_alpha_unless_typed() {
        let mut state = State::default();
        let mut commit = |typed: &str| match state.handle_event("p", "p:hex", &Value::Text(typed.into()), "#18762ed9", false) {
            Some(PickerAction::Commit(hex)) => hex,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(commit("#ff0000"), "#ff0000d9");
        assert_eq!(commit("f00"), "#ff0000d9");
        assert_eq!(commit("#ff000080"), "#ff000080");
        assert_eq!(commit("#ff0000ff"), "#ff0000");
    }

    #[test]
    fn image_adjust_identity_preserves_pixels_and_transparency() {
        let mut pixels = vec![128, 64, 32, 255, 200, 100, 50, 0, 10, 20, 30, 128];
        let original = pixels.clone();
        apply_image_adjust_rgba(&mut pixels, 3, 1, &ImageAdjust::default());
        assert_eq!(pixels, original, "the identity transfer is lossless");
        apply_image_adjust_rgba(&mut pixels, 3, 1, &ImageAdjust { exposure: 1.0, ..Default::default() });
        assert_eq!(pixels[3], 255, "alpha is preserved");
        assert_eq!(pixels[7], 0, "transparent pixels keep their bytes");
        assert_eq!(&pixels[4..7], &original[4..7]);
        assert_eq!(pixels[11], 128, "semi-transparent alpha is preserved");
        assert_eq!(pixels[0], 255, "+2 stops clamps to white");
        // Malformed buffers are a no-op rather than a panic.
        let mut short = vec![1, 2, 3, 4];
        apply_image_adjust_rgba(&mut short, 2, 2, &ImageAdjust { exposure: 1.0, ..Default::default() });
        assert_eq!(short, vec![1, 2, 3, 4]);
    }

    #[test]
    fn image_adjust_pixel_matches_exposure_levels_and_sepia() {
        let exposure = ImageAdjust { exposure: 0.5, ..Default::default() };
        assert_eq!(apply_image_adjust_pixel([64, 64, 64], &exposure), [128, 128, 128]);
        let levels = ImageAdjust { levels_black: 0.2, levels_white: 0.8, ..Default::default() };
        assert_eq!(apply_image_adjust_pixel([51, 51, 51], &levels), [0, 0, 0]);
        assert_eq!(apply_image_adjust_pixel([204, 204, 204], &levels), [255, 255, 255]);
        let sepia = ImageAdjust { sepia: 1.0, ..Default::default() };
        let [r, g, b] = apply_image_adjust_pixel([255, 255, 255], &sepia);
        assert!(r == 255 && g == 255 && b < g, "sepia warms white: {r} {g} {b}");
    }

    #[test]
    fn image_adjust_sharpness_uses_clamped_neighbours() {
        // A flat patch has no detail to sharpen.
        let flat = vec![100u8; 3 * 3 * 4];
        let mut pixels = flat.clone();
        apply_image_adjust_rgba(&mut pixels, 3, 3, &ImageAdjust { sharpness: 1.0, ..Default::default() });
        assert_eq!(pixels, flat);
        // A single white centre on black: negative sharpness removes it; border neighbours clamp.
        let mut impulse = vec![0u8; 3 * 3 * 4];
        for pixel in impulse.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        impulse[(1 * 3 + 1) * 4] = 255;
        impulse[(1 * 3 + 1) * 4 + 1] = 255;
        impulse[(1 * 3 + 1) * 4 + 2] = 255;
        let mut sharpened = impulse.clone();
        apply_image_adjust_rgba(&mut sharpened, 3, 3, &ImageAdjust { sharpness: -1.0, ..Default::default() });
        assert_eq!(&sharpened[(1 * 3 + 1) * 4..(1 * 3 + 1) * 4 + 3], &[0, 0, 0]);
        assert_eq!(sharpened[(0 * 3 + 0) * 4 + 3], 255, "alpha survives at the clamped corner");
    }

    #[test]
    fn image_adjust_sharpness_clamps_all_taps_to_the_crop() {
        let mut pixels = [
            240, 240, 240, 255, 80, 80, 80, 128, 80, 80, 80, 255, 240, 240, 240, 255,
        ];
        apply_image_adjust_rgba_in_crop(
            &mut pixels, 4, 1, &ImageAdjust { sharpness: 1.0, ..Default::default() },
            [0.25, 0.0, 0.5, 1.0],
        );
        assert_eq!(pixels, [
            80, 80, 80, 255, 80, 80, 80, 128, 80, 80, 80, 255, 80, 80, 80, 255,
        ]);
    }

    #[test]
    fn histogram_normalizes_64_bars_and_skips_transparency() {
        let gradient: Vec<u8> = (0..=255u8).flat_map(|v| [v, v, v, 255]).collect();
        assert_eq!(compute_histogram(&gradient), [100; 64]);
        let solid: Vec<u8> = std::iter::repeat([32u8, 32, 32, 255]).take(16).flatten().collect();
        let bars = compute_histogram(&solid);
        assert_eq!(bars[8], 100, "32/255 lands in bar 8");
        assert_eq!(bars.iter().filter(|&&v| v != 0).count(), 1);
        let mixed = [0u8, 0, 0, 255, 255, 255, 255, 255, 90, 90, 90, 0];
        let bars = compute_histogram(&mixed);
        assert_eq!((bars[0], bars[63]), (100, 100));
        assert_eq!(bars.iter().filter(|&&v| v != 0).count(), 2, "the transparent pixel is skipped");
        assert_eq!(compute_histogram(&[0, 0, 0, 0]), [0; 64]);
    }

    #[test]
    fn auto_levels_uses_percentiles_and_falls_back_on_flat_images() {
        let gradient: Vec<u8> = (0..=255u8).flat_map(|v| [v, v, v, 255]).collect();
        let (black, mid, white) = auto_levels(&gradient);
        assert!(black < 0.02 && white > 0.97 && white - black >= 0.01, "{black} {mid} {white}");
        assert_eq!(mid, 0.5);
        let flat: Vec<u8> = std::iter::repeat([128u8, 128, 128, 255]).take(32).flatten().collect();
        assert_eq!(auto_levels(&flat), (0.0, 0.5, 1.0));
        assert_eq!(auto_levels(&[10, 20, 30, 0]), (0.0, 0.5, 1.0));
        assert_eq!(cumulative_percentile(&[0; 256], 0.99), 0.0);
    }

    #[test]
    fn white_balance_neutralizes_the_sampled_colour() {
        assert_eq!(white_balance_from_sample(128, 128, 128), (0.0, 0.0));
        let (temperature, tint) = white_balance_from_sample(160, 120, 110);
        assert!(temperature < 0.0, "a warm sample needs cooling");
        assert!(tint < 0.0, "a green-rich sample needs magenta");
        let fixed = apply_image_adjust_pixel(
            [160, 120, 110],
            &ImageAdjust { temperature, tint, ..Default::default() },
        );
        let spread = *fixed.iter().max().unwrap() as i32 - *fixed.iter().min().unwrap() as i32;
        assert!(spread <= 3, "channels should be neutral after the pick: {fixed:?}");
        let (temperature, tint) = white_balance_from_sample(100, 200, 100);
        assert_eq!(temperature, 0.0, "r == b needs no temperature change");
        assert!(tint > 0.0);
    }
}
