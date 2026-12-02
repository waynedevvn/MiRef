//! Platform-neutral Windows `CF_DIB` / `CF_DIBV5` decoder -> lossless straight-alpha PNG.
//!
//! Lives outside `#[cfg(target_os = "windows")]` so synthetic DIB/DIBV5 regression tests
//! (all-zero alpha, premultiplied alpha, top-down/bottom-up, V5 header masks) compile and run
//! on every host OS.
use ref_core::drop::RawImage;

// Win32 DIB compression constants (BI_*).
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_JPEG: u32 = 4;
const BI_PNG: u32 = 5;
const BI_ALPHABITFIELDS: u32 = 6;
const MAX_DIB_DIM: u32 = 32_768;

/// Convert raw `CF_DIBV5` or `CF_DIB` clipboard/drag bytes into a core [`RawImage`].
///
/// Decodes 24-bit and 32-bit uncompressed DIBs directly into lossless straight-alpha PNG:
/// - honours `BITMAPV4HEADER` / `BITMAPV5HEADER` channel masks (falling back to BGRA when a
///   writer leaves `BI_BITFIELDS` masks zeroed, and handling duplicate trailing 12-byte masks);
/// - treats all-zero alpha as opaque only for 32-bpp XRGB DIBs that declare no alpha mask (`BI_RGB` without a
///   V4/V5 `bV5AlphaMask`, or zeroed V5 masks): a DIB with an explicit alpha mask is trusted, so a fully
///   transparent image stays transparent;
/// - reads 32-bpp alpha as straight (unassociated): that is the `BITMAPV5HEADER` alpha-mask
///   convention Qt (PureRef) and GDI+ write, and a premultiplied DIB cannot be told apart from a
///   dark straight-alpha one (`(32, 16, 8, 128)` is valid either way), so ambiguous pixels are never
///   brightened — a premultiplied source at worst shows slightly darker soft edges;
/// - supports both bottom-up (`height > 0`) and top-down (`height < 0`) scanline ordering.
///
/// Falls back to wrapping a `BITMAPFILEHEADER` for indexed/RLE DIBs.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn dib_to_raw_image(dib: &[u8]) -> Option<RawImage> {
    dib_to_raw_image_max(dib, usize::MAX)
}

/// [`dib_to_raw_image`], refusing (before allocating) any output buffer over `max_bytes`: the
/// decoded RGBA pixels, the wrapped BMP, or an embedded PNG/JPEG.
pub(crate) fn dib_to_raw_image_max(dib: &[u8], max_bytes: usize) -> Option<RawImage> {
    if dib.len() < 40 || dib.len().saturating_add(14) > max_bytes {
        return None;
    }
    let header_size = u32::from_le_bytes(dib[0..4].try_into().ok()?) as usize;
    if header_size < 40 || header_size > dib.len() {
        return None;
    }
    let width_i32 = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let height_i32 = i32::from_le_bytes(dib[8..12].try_into().ok()?);
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let colors_used = u32::from_le_bytes(dib[32..36].try_into().ok()?);

    if width_i32 <= 0 || height_i32 == 0 {
        return None;
    }
    let width = width_i32 as u32;
    let height = height_i32.unsigned_abs();
    if width > MAX_DIB_DIM || height > MAX_DIB_DIM {
        return None;
    }
    if (width as usize).checked_mul(height as usize)?.checked_mul(4)? > max_bytes {
        return None;
    }

    // Embedded PNG / JPEG inside BITMAPV4/V5HEADER.
    if compression == BI_PNG {
        let payload = dib.get(header_size..)?.to_vec();
        return (!payload.is_empty()).then_some(RawImage { uti: "public.png".into(), bytes: payload });
    }
    if compression == BI_JPEG {
        let payload = dib.get(header_size..)?.to_vec();
        return (!payload.is_empty()).then_some(RawImage { uti: "public.jpeg".into(), bytes: payload });
    }

    // Compute offset from start of DIB to pixel array.
    // For BITMAPINFOHEADER (40 bytes), BI_BITFIELDS appends 3 DWORD masks (12 bytes) and
    // BI_ALPHABITFIELDS appends 4 DWORD masks (16 bytes). For BITMAPV2..V5 (>= 52 bytes),
    // the channel masks are part of the header itself (unless a writer appended extra masks).
    let extra_masks = if header_size == 40 {
        match compression {
            BI_BITFIELDS => 12usize,
            BI_ALPHABITFIELDS => 16usize,
            _ => 0usize,
        }
    } else {
        0usize
    };
    let palette_entries = if bit_count <= 8 {
        if colors_used == 0 { 1usize << bit_count } else { colors_used as usize }
    } else if header_size == 40
        && compression != BI_BITFIELDS
        && compression != BI_ALPHABITFIELDS
        && colors_used > 0
    {
        let bpp = (bit_count / 8) as usize;
        let row_stride = ((width as usize).saturating_mul(bpp) + 3) & !3;
        let pixel_bytes = row_stride.saturating_mul(height as usize);
        let with_palette = header_size
            .saturating_add(extra_masks)
            .saturating_add((colors_used as usize).saturating_mul(4))
            .saturating_add(pixel_bytes);
        if with_palette <= dib.len() { colors_used as usize } else { 0usize }
    } else {
        0usize
    };
    let pixel_offset = header_size
        .checked_add(extra_masks)?
        .checked_add(palette_entries.checked_mul(4)?)?;
    if pixel_offset >= dib.len() {
        return None;
    }

    // Direct RGBA -> PNG conversion for 32bpp and 24bpp uncompressed DIBs.
    if matches!(bit_count, 24 | 32)
        && matches!(compression, BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS)
        && let Some(png_bytes) = decode_dib_24_32_to_png(
            dib,
            header_size,
            pixel_offset,
            width,
            height,
            height_i32 < 0,
            bit_count,
            compression,
        )
    {
        return Some(RawImage { uti: "public.png".into(), bytes: png_bytes });
    }

    // General fallback: wrap with a valid 14-byte BITMAPFILEHEADER.
    let file_size = u32::try_from(14usize.checked_add(dib.len())?).ok()?;
    let bmp_pixel_offset = u32::try_from(14usize.checked_add(pixel_offset)?).ok()?;
    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&[0u8; 4]);
    bmp.extend_from_slice(&bmp_pixel_offset.to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(RawImage { uti: "com.microsoft.bmp".into(), bytes: bmp })
}

#[allow(clippy::too_many_arguments)]
fn decode_dib_24_32_to_png(
    dib: &[u8],
    header_size: usize,
    mut pixel_offset: usize,
    width: u32,
    height: u32,
    top_down: bool,
    bit_count: u16,
    compression: u32,
) -> Option<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let bpp = (bit_count / 8) as usize;
    let row_stride = (w.checked_mul(bpp)? + 3) & !3;
    let needed = row_stride.checked_mul(h)?;

    let (mut r_mask, mut g_mask, mut b_mask, mut a_mask) = if bit_count == 32
        && (compression == BI_BITFIELDS || compression == BI_ALPHABITFIELDS)
    {
        let r = u32::from_le_bytes(dib.get(40..44)?.try_into().ok()?);
        let g = u32::from_le_bytes(dib.get(44..48)?.try_into().ok()?);
        let b = u32::from_le_bytes(dib.get(48..52)?.try_into().ok()?);
        let a = if header_size >= 56 || compression == BI_ALPHABITFIELDS {
            u32::from_le_bytes(dib.get(52..56)?.try_into().ok()?)
        } else {
            0
        };
        (r, g, b, a)
    } else {
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000)
    };

    // Handle V4/V5 BI_BITFIELDS quirks:
    // 1. Some writers leave bV5Red/Green/BlueMask zeroed and either append 3 DWORD masks after the
    //    header or rely on default BGRA ordering — never extract all-zero masks (all-black output).
    // 2. Some writers populate bV5Red/Green/BlueMask AND duplicate those 12 bytes after header_size.
    if bit_count == 32 && header_size >= 52 && compression == BI_BITFIELDS {
        let extra_room = pixel_offset
            .checked_add(12)
            .and_then(|o| o.checked_add(needed))
            .is_some_and(|end| end <= dib.len());
        if r_mask == 0 && g_mask == 0 && b_mask == 0 {
            if extra_room
                && let Some(tr) = dib.get(header_size..header_size + 4)
                && let Some(tg) = dib.get(header_size + 4..header_size + 8)
                && let Some(tb) = dib.get(header_size + 8..header_size + 12)
            {
                let tr = u32::from_le_bytes(tr.try_into().ok()?);
                let tg = u32::from_le_bytes(tg.try_into().ok()?);
                let tb = u32::from_le_bytes(tb.try_into().ok()?);
                if (tr | tg | tb) != 0 {
                    r_mask = tr;
                    g_mask = tg;
                    b_mask = tb;
                    pixel_offset += 12;
                }
            }
            if r_mask == 0 && g_mask == 0 && b_mask == 0 {
                r_mask = 0x00FF_0000;
                g_mask = 0x0000_FF00;
                b_mask = 0x0000_00FF;
                if a_mask == 0 {
                    a_mask = 0xFF00_0000;
                }
            }
        } else if extra_room
            && dib.len() < pixel_offset.saturating_add(12).saturating_add(needed).saturating_add(row_stride)
            && dib.get(header_size..header_size + 12) == dib.get(40..52)
        {
            pixel_offset += 12;
        }
    }

    // An alpha mask written in the header (V4/V5 `bV5AlphaMask`, or the fourth `BI_ALPHABITFIELDS` mask) means the
    // writer meant its alpha; only XRGB without one gets the all-zero-alpha-is-opaque fallback.
    let explicit_alpha_mask = bit_count == 32
        && (header_size >= 56 || compression == BI_ALPHABITFIELDS)
        && dib.get(52..56).is_some_and(|m| m != [0; 4]);
    let pixels = dib.get(pixel_offset..pixel_offset.checked_add(needed)?)?;
    let mut rgba = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
    let mut any_nonzero_alpha = false;
    let has_alpha_channel = bit_count == 32 && a_mask != 0;

    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let src_row = &pixels[src_y * row_stride..src_y * row_stride + w * bpp];
        let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
        if bit_count == 24 {
            for x in 0..w {
                let s = x * 3;
                let d = x * 4;
                dst_row[d] = src_row[s + 2];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s];
                dst_row[d + 3] = 255;
            }
        } else if compression == BI_RGB {
            for x in 0..w {
                let s = x * 4;
                let d = x * 4;
                let r = src_row[s + 2];
                let g = src_row[s + 1];
                let b = src_row[s];
                let a = src_row[s + 3];
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                dst_row[d] = r;
                dst_row[d + 1] = g;
                dst_row[d + 2] = b;
                dst_row[d + 3] = a;
            }
        } else {
            for x in 0..w {
                let s = x * 4;
                let d = x * 4;
                let px = u32::from_le_bytes([
                    src_row[s],
                    src_row[s + 1],
                    src_row[s + 2],
                    src_row[s + 3],
                ]);
                let r = extract_masked_channel(px, r_mask);
                let g = extract_masked_channel(px, g_mask);
                let b = extract_masked_channel(px, b_mask);
                let a = if a_mask != 0 { extract_masked_channel(px, a_mask) } else { 255 };
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                dst_row[d] = r;
                dst_row[d + 1] = g;
                dst_row[d + 2] = b;
                dst_row[d + 3] = a;
            }
        }
    }

    // Many Windows apps (Paint, Snipping Tool, GDI screen capture) write 32bpp XRGB DIBs
    // with alpha = 0 on every pixel. Treat all-zero alpha as opaque so pasted images stay visible,
    // unless the header declared an alpha mask: then zero alpha is a real, fully transparent image.
    if has_alpha_channel && !any_nonzero_alpha && !explicit_alpha_mask {
        for chunk in rgba.chunks_exact_mut(4) {
            chunk[3] = 255;
        }
    }

    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&rgba).ok()?;
    writer.finish().ok()?;
    Some(out)
}

fn extract_masked_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else if max_val > 0 {
        ((u64::from(val) * 255 + u64::from(max_val) / 2) / u64::from(max_val)).min(255) as u8
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_dib_v5(
        w: i32,
        h: i32,
        compression: u32,
        masks: [u32; 4],
        bgra_rows_in_buffer_order: &[u8],
    ) -> Vec<u8> {
        let mut out = vec![0u8; 124];
        out[0..4].copy_from_slice(&124u32.to_le_bytes()); // bV5Size
        out[4..8].copy_from_slice(&w.to_le_bytes());
        out[8..12].copy_from_slice(&h.to_le_bytes());
        out[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
        out[14..16].copy_from_slice(&32u16.to_le_bytes()); // bpp
        out[16..20].copy_from_slice(&compression.to_le_bytes());
        out[20..24].copy_from_slice(&(bgra_rows_in_buffer_order.len() as u32).to_le_bytes());
        out[40..44].copy_from_slice(&masks[0].to_le_bytes());
        out[44..48].copy_from_slice(&masks[1].to_le_bytes());
        out[48..52].copy_from_slice(&masks[2].to_le_bytes());
        out[52..56].copy_from_slice(&masks[3].to_le_bytes());
        out.extend_from_slice(bgra_rows_in_buffer_order);
        out
    }

    fn build_dib_v1(w: i32, h: i32, compression: u32, bgra_rows_in_buffer_order: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 40];
        out[0..4].copy_from_slice(&40u32.to_le_bytes());
        out[4..8].copy_from_slice(&w.to_le_bytes());
        out[8..12].copy_from_slice(&h.to_le_bytes());
        out[12..14].copy_from_slice(&1u16.to_le_bytes());
        out[14..16].copy_from_slice(&32u16.to_le_bytes());
        out[16..20].copy_from_slice(&compression.to_le_bytes());
        out.extend_from_slice(bgra_rows_in_buffer_order);
        out
    }

    fn decode_png(raw: RawImage) -> image::RgbaImage {
        assert_eq!(raw.uti, "public.png");
        image::load_from_memory(&raw.bytes).unwrap().to_rgba8()
    }

    #[test]
    fn dib_all_zero_alpha_is_opaque_only_without_an_explicit_alpha_mask() {
        // 2x1 pixels in BGRA order with alpha = 0 on every pixel (XRGB).
        let px = [
            30u8, 120, 220, 0, // RGB(220, 120, 30), A=0
            10, 200, 50, 0,    // RGB(50, 200, 10), A=0
        ];
        // CF_DIB BI_RGB
        let img1 = decode_png(dib_to_raw_image(&build_dib_v1(2, 1, BI_RGB, &px)).unwrap());
        assert_eq!(img1.get_pixel(0, 0).0, [220, 120, 30, 255]);
        assert_eq!(img1.get_pixel(1, 0).0, [50, 200, 10, 255]);

        // CF_DIBV5 with an explicit alpha mask and alpha = 0 everywhere: the writer meant transparent.
        let masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
        let img5 = decode_png(dib_to_raw_image(&build_dib_v5(2, 1, BI_BITFIELDS, masks, &px)).unwrap());
        assert_eq!(img5.get_pixel(0, 0).0, [220, 120, 30, 0]);
        assert_eq!(img5.get_pixel(1, 0).0, [50, 200, 10, 0]);

        // A V5 header with BI_RGB but no alpha mask is still XRGB: opaque.
        let rgb5 = decode_png(dib_to_raw_image(&build_dib_v5(2, 1, BI_RGB, [0; 4], &px)).unwrap());
        assert_eq!(rgb5.get_pixel(0, 0).0, [220, 120, 30, 255]);
    }

    #[test]
    fn dib_alpha_is_straight_and_never_brightened() {
        let masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
        // BGRA: dark straight-alpha (32,16,8,128) — also a valid premultiplied pixel, so it must stay
        // exactly as written; a bright straight pixel; opaque; fully transparent.
        let px = [8u8, 16, 32, 128, 50, 100, 200, 128, 60, 180, 240, 255, 0, 0, 0, 0];
        for dib in [build_dib_v5(4, 1, BI_BITFIELDS, masks, &px), build_dib_v1(4, 1, BI_RGB, &px)] {
            let img = decode_png(dib_to_raw_image(&dib).unwrap());
            assert_eq!(img.get_pixel(0, 0).0, [32, 16, 8, 128], "dark straight alpha kept");
            assert_eq!(img.get_pixel(1, 0).0, [200, 100, 50, 128]);
            assert_eq!(img.get_pixel(2, 0).0, [240, 180, 60, 255]);
            assert_eq!(img.get_pixel(3, 0).0[3], 0);
        }
    }

    #[test]
    fn dib_top_down_and_bottom_up_and_zeroed_v5_masks() {
        let masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
        // Buffer row 0 = RED (BGRA: 0,0,255,255), Buffer row 1 = BLUE (BGRA: 255,0,0,255).
        let rows = [0u8, 0, 255, 255, 255, 0, 0, 255];

        // Top-down (height = -2): buffer row 0 is y=0 (RED), buffer row 1 is y=1 (BLUE).
        let td = decode_png(dib_to_raw_image(&build_dib_v5(1, -2, BI_BITFIELDS, masks, &rows)).unwrap());
        assert_eq!(td.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(td.get_pixel(0, 1).0, [0, 0, 255, 255]);

        // Bottom-up (height = +2): buffer row 0 is y=1 (RED), buffer row 1 is y=0 (BLUE).
        let bu = decode_png(dib_to_raw_image(&build_dib_v5(1, 2, BI_BITFIELDS, masks, &rows)).unwrap());
        assert_eq!(bu.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(bu.get_pixel(0, 1).0, [255, 0, 0, 255]);

        // Zeroed V5 BI_BITFIELDS masks must fall back to BGRA instead of producing black!
        let zeroed = decode_png(
            dib_to_raw_image(&build_dib_v5(1, -2, BI_BITFIELDS, [0, 0, 0, 0], &rows)).unwrap(),
        );
        assert_eq!(zeroed.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(zeroed.get_pixel(0, 1).0, [0, 0, 255, 255]);
    }

    #[test]
    fn dib_output_is_bounded_before_allocation() {
        let px = [10u8, 20, 30, 255].repeat(4 * 4);
        let dib = build_dib_v1(4, 4, BI_RGB, &px);
        assert!(dib_to_raw_image_max(&dib, 4 * 4 * 4 + dib.len()).is_some());
        assert!(dib_to_raw_image_max(&dib, 4 * 4 * 4 - 1).is_none(), "64-byte RGBA output over the cap");
    }
}
