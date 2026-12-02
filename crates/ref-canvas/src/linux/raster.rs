//! Linux image decode via the `image` crate and text rasterization via `ref-text`.
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage,
    imageops::FilterType, metadata::Orientation,
};
use crate::protocol::TextRun;
use crate::types::{Pixels, TextPixels, shared_text};

const MAX_DIM: u32 = 16384;
const MAX_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIM);
    limits.max_image_height = Some(MAX_DIM);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    limits
}

/// Converts straight RGBA8 pixels to premultiplied BGRA8 and builds the 2-level mip chain.
pub(crate) fn rgba_to_premul_bgra(rgba: &RgbaImage, build_mips: bool) -> Result<Pixels, String> {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM || (w as u64) * (h as u64) > MAX_ALLOC_BYTES {
        return Err("Raster size exceeds canvas limits".into());
    }
    let raw = rgba.as_raw();
    let mut bytes = vec![0u8; raw.len()];
    for (src, dst) in raw.chunks_exact(4).zip(bytes.chunks_exact_mut(4)) {
        let [r, g, b, a] = [src[0], src[1], src[2], src[3]];
        if a == 255 {
            dst[0] = b;
            dst[1] = g;
            dst[2] = r;
            dst[3] = 255;
        } else if a != 0 {
            let a32 = a as u32;
            dst[0] = ((b as u32 * a32 + 127) / 255) as u8;
            dst[1] = ((g as u32 * a32 + 127) / 255) as u8;
            dst[2] = ((r as u32 * a32 + 127) / 255) as u8;
            dst[3] = a;
        }
    }
    let mut pixels = Pixels { width: w, height: h, bytes, mips: Vec::new() };
    if build_mips {
        pixels.build_mips();
    }
    Ok(pixels)
}

fn downscale_rgba(rgba: RgbaImage, side: u32) -> RgbaImage {
    let side = side.clamp(1, MAX_DIM);
    if rgba.width() <= side && rgba.height() <= side {
        return rgba;
    }
    DynamicImage::ImageRgba8(rgba).resize(side, side, FilterType::Triangle).into_rgba8()
}

fn frame_delay_seconds(delay: image::Delay) -> f64 {
    let (num, den) = delay.numer_denom_ms();
    let sec = if den == 0 { 0.1 } else { num as f64 / (den as f64 * 1000.0) };
    if sec.is_finite() && sec >= 0.011 { sec } else { 0.1 }
}

/// Decodes one frame of an animated image (GIF or animated WebP) in a single streaming pass
/// without holding all frames in memory simultaneously.
fn decode_animated<'a, D: AnimationDecoder<'a>>(
    decoder: D,
    side: u32,
    frame: usize,
) -> Result<(Option<(Pixels, f64)>, usize), String> {
    let mut count = 0usize;
    let mut picked: Option<(RgbaImage, f64)> = None;
    let mut first: Option<(RgbaImage, f64)> = None;
    for item in decoder.into_frames() {
        let f = item.map_err(|e| format!("Failed to decode animation frame: {e}"))?;
        let delay = frame_delay_seconds(f.delay());
        if count == frame {
            picked = Some((f.into_buffer(), delay));
        } else if count == 0 {
            first = Some((f.into_buffer(), delay));
        }
        count += 1;
    }
    if count == 0 {
        return Err("Image has no frames".into());
    }
    let chosen = if let Some(p) = picked {
        Some(p)
    } else if frame % count == 0 {
        first
    } else {
        None
    };
    let result = match chosen {
        Some((buf, delay)) => {
            let scaled = downscale_rgba(buf, side);
            Some((rgba_to_premul_bgra(&scaled, true)?, delay))
        }
        None => None,
    };
    Ok((result, count))
}

fn decode_gif(path: &Path, side: u32, frame: usize) -> Result<(Pixels, usize, f64), String> {
    let open = || -> Result<image::codecs::gif::GifDecoder<BufReader<File>>, String> {
        let file = File::open(path).map_err(|e| format!("Open image failed: {e}"))?;
        let mut decoder = image::codecs::gif::GifDecoder::new(BufReader::new(file))
            .map_err(|e| format!("GIF decode failed: {e}"))?;
        decoder.set_limits(decode_limits()).map_err(|e| format!("GIF limits failed: {e}"))?;
        Ok(decoder)
    };
    let (first_pass, count) = decode_animated(open()?, side, frame)?;
    if let Some((pixels, delay)) = first_pass {
        return Ok((pixels, count, delay));
    }
    let target = frame % count;
    let (second_pass, _) = decode_animated(open()?, side, target)?;
    let (pixels, delay) = second_pass.ok_or_else(|| "GIF frame out of range".to_string())?;
    Ok((pixels, count, delay))
}

fn decode_webp(path: &Path, side: u32, frame: usize) -> Result<(Pixels, usize, f64), String> {
    let open = || -> Result<image::codecs::webp::WebPDecoder<BufReader<File>>, String> {
        let file = File::open(path).map_err(|e| format!("Open image failed: {e}"))?;
        let mut decoder = image::codecs::webp::WebPDecoder::new(BufReader::new(file))
            .map_err(|e| format!("WebP decode failed: {e}"))?;
        decoder.set_limits(decode_limits()).map_err(|e| format!("WebP limits failed: {e}"))?;
        Ok(decoder)
    };
    let mut decoder = open()?;
    if decoder.has_animation() {
        let (first_pass, count) = decode_animated(decoder, side, frame)?;
        if let Some((pixels, delay)) = first_pass {
            return Ok((pixels, count, delay));
        }
        let target = frame % count;
        let (second_pass, _) = decode_animated(open()?, side, target)?;
        let (pixels, delay) = second_pass.ok_or_else(|| "WebP frame out of range".to_string())?;
        return Ok((pixels, count, delay));
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| format!("WebP decode failed: {e}"))?;
    img.apply_orientation(orientation);
    let side = side.clamp(1, MAX_DIM);
    if img.width() > side || img.height() > side {
        img = img.resize(side, side, FilterType::Triangle);
    }
    let pixels = rgba_to_premul_bgra(&img.into_rgba8(), true)?;
    Ok((pixels, 1, 0.1))
}

pub fn decode_image(path: &Path, side: u32, frame: usize) -> Result<(Pixels, usize, f64), String> {
    if let Some(rgba) = crate::decode_rust_file(path, side) {
        return Ok((rgba_to_premul_bgra(&rgba?, true)?, 1, 0.1));
    }
    let mut reader = ImageReader::open(path)
        .map_err(|e| format!("Open image failed: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("Guess image format failed: {e}"))?;
    match reader.format() {
        Some(ImageFormat::Gif) => return decode_gif(path, side, frame),
        Some(ImageFormat::WebP) => return decode_webp(path, side, frame),
        _ => {}
    }
    let is_tiff = matches!(reader.format(), Some(ImageFormat::Tiff));
    reader.limits(decode_limits());
    let mut decoder = reader.into_decoder().map_err(|e| format!("Image decoder init failed: {e}"))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| format!("Image decode failed: {e}"))?;
    img.apply_orientation(orientation);
    if is_tiff && tiff_file_has_associated_alpha(path) {
        let mut rgba = img.into_rgba8();
        unpremultiply_rgba8(rgba.as_mut());
        img = DynamicImage::ImageRgba8(rgba);
    }
    let side = side.clamp(1, MAX_DIM);
    if img.width() > side || img.height() > side {
        img = img.resize(side, side, FilterType::Triangle);
    }
    let pixels = rgba_to_premul_bgra(&img.into_rgba8(), true)?;
    Ok((pixels, 1, 0.1))
}

fn unpremultiply_rgba8(raw: &mut [u8]) {
    for px in raw.chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let a32 = u32::from(a);
            px[0] = ((u32::from(px[0]) * 255 + a32 / 2) / a32).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + a32 / 2) / a32).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + a32 / 2) / a32).min(255) as u8;
        }
    }
}

fn tiff_file_has_associated_alpha(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = File::open(path) else { return false };
    let mut hdr = [0u8; 16];
    let Ok(n) = f.read(&mut hdr) else { return false };
    if n < 8 {
        return false;
    }
    let le = match &hdr[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };
    let u16_b = |b: [u8; 2]| if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) };
    let u32_b = |b: [u8; 4]| if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) };
    let magic = u16_b([hdr[2], hdr[3]]);
    if magic != 42 {
        return false;
    }
    let ifd = u32_b([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
    if f.seek(SeekFrom::Start(ifd)).is_err() {
        return false;
    }
    let mut cnt = [0u8; 2];
    if f.read_exact(&mut cnt).is_err() {
        return false;
    }
    let entries = (u16_b(cnt) as usize).min(4096);
    let mut buf = vec![0u8; entries * 12];
    if f.read_exact(&mut buf).is_err() {
        return false;
    }
    for e in buf.chunks_exact(12) {
        let tag = u16_b([e[0], e[1]]);
        let typ = u16_b([e[2], e[3]]);
        let count = u32_b([e[4], e[5], e[6], e[7]]);
        if tag == 338 && typ == 3 {
            if count == 1 {
                return u16_b([e[8], e[9]]) == 1;
            } else if count > 1 {
                let off = u32_b([e[8], e[9], e[10], e[11]]) as u64;
                let mut val = [0u8; 2];
                if f.seek(SeekFrom::Start(off)).is_ok() && f.read_exact(&mut val).is_ok() {
                    return u16_b(val) == 1;
                }
            }
        }
    }
    false
}

pub fn raster_text(run: &TextRun, scale: f64, clip: [f64; 4]) -> Result<TextPixels, String> {
    shared_text(run, scale.max(1e-5), clip)
}
