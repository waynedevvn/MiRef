//! Embedded colour bitmaps for shaped glyphs.

use crate::{Face, field::GlyphKey};
use harfrust::{Font, GlyphId};
use image::{RgbaImage, imageops};
use read_fonts::{
    TableProvider,
    tables::{
        bitmap::{BitmapContent, BitmapDataFormat, BitmapMetrics, BitmapSize},
        cbdt::Cbdt,
        cblc::Cblc,
        sbix::Strike,
    },
};
use std::{cmp::Reverse, io::Cursor, ops::Range};

const MAX_SOURCE_SIDE: u32 = 1024;
pub(crate) const MAX_CELL_SIDE: u32 = 256;
const MAX_ART_SIDE: u32 = MAX_CELL_SIDE - 2;
const MAX_REFERENCES: usize = 16;
/// Bound metadata validation and per-glyph lookup, including on the wasm main thread.
const MAX_STRIKES: u32 = 32;
const MAX_INDEX_SUBTABLES: u32 = 256;

pub(crate) struct BitmapStrikes {
    sbix: Vec<(u32, Range<usize>)>,
    cbdt: Vec<usize>,
}

impl BitmapStrikes {
    pub(crate) fn new(font: &Font) -> Option<Self> {
        let tables = font.tables();
        let mut sbix = Vec::new();
        if let Ok(table) = tables.sbix()
            && table.version() == 1 && table.num_strikes() <= MAX_STRIKES
        {
            let offsets = table.strike_offsets();
            let data = table.offset_data().as_bytes();
            let header_end = table.strike_offsets_byte_range().end;
            for (index, offset) in offsets.iter().enumerate() {
                let start = offset.get().to_u32() as usize;
                let end = offsets.get(index + 1).map_or(data.len(), |next| next.get().to_u32() as usize);
                if start >= header_end
                    && let Some(bytes) = data.get(start..end)
                    && let Ok(strike) = Strike::read(bytes.into(), font.num_glyphs())
                    && strike.ppem() != 0
                {
                    sbix.push((index as u32, start..end));
                }
            }
        }
        let mut cbdt = Vec::new();
        if let Some((locator, _)) = cbdt_tables(font)
            && locator.num_sizes() <= MAX_STRIKES
        {
            for (index, size) in locator.bitmap_sizes().iter().enumerate() {
                if size.ppem_x() != 0 && size.ppem_y() != 0
                    && size.number_of_index_subtables() <= MAX_INDEX_SUBTABLES
                    && size.index_subtable_list(locator.offset_data()).is_ok()
                {
                    cbdt.push(index);
                }
            }
        }
        (!sbix.is_empty() || !cbdt.is_empty()).then_some(Self { sbix, cbdt })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitmapFormat {
    Sbix,
    Cbdt,
}

/// Identifies the actual strike, even when two strikes have the same ppem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BitmapKey {
    pub glyph: GlyphKey,
    pub format: BitmapFormat,
    pub strike: u32,
}

pub struct BitmapCell {
    /// Index of the selected strike in its sbix or CBLC table.
    pub strike: u32,
    pub ppem: u16,
    /// Stored dimensions, including one transparent texel on each side.
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8, in row order.
    pub rgba: Vec<u8>,
    /// Artwork bounds [left, top, right, bottom] in ems from the shaped glyph origin, y down.
    /// The gutter and any downsampling leave these bounds unchanged.
    pub bounds: [f32; 4],
}

impl BitmapCell {
    /// Layout bounds including the gutter, using the stored texel density on each axis.
    pub fn padded_bounds(&self) -> [f32; 4] {
        padded_bounds(self.bounds, [self.width - 2, self.height - 2])
    }
}

/// A strike whose record is readable. The PNG may still fail to decode.
#[derive(Clone, Copy)]
pub struct BitmapCandidate<'a> {
    pub key: BitmapKey,
    ppem: [u16; 2],
    data: &'a [u8],
    origin: [f32; 2],
    mirrored: bool,
}

impl BitmapCandidate<'_> {
    pub(crate) fn ppem(&self) -> f32 {
        f32::from(self.ppem[1])
    }

    /// Read the IHDR and include the same texel gutter the decoder will add.
    pub(crate) fn padded_bounds(&self) -> Option<[f32; 4]> {
        let mut decoder = png_decoder(self.data);
        let header = decoder.read_header_info().ok()?;
        let source = [header.width, header.height];
        if !valid_dimensions(source) { return None; }
        Some(padded_bounds(self.bounds(source), stored_art_size(source)))
    }

    fn bounds(&self, [width, height]: [u32; 2]) -> [f32; 4] {
        let [left, mut top] = self.origin;
        if self.key.format == BitmapFormat::Sbix {
            // sbix gives the lower-left corner, in strike pixels with y up.
            top -= height as f32;
        }
        let [sx, sy] = self.ppem.map(|ppem| f32::from(ppem).recip());
        [left * sx, top * sy, (left + width as f32) * sx, (top + height as f32) * sy]
    }

    pub fn decode(&self) -> Option<BitmapCell> {
        let pixels = decode_png(self.data)?;
        let bounds = self.bounds([pixels.width(), pixels.height()]);
        Some(make_cell(self.key.strike, self.ppem[1], bounds, self.mirrored, pixels))
    }
}

/// Candidates ordered by distance from requested ppem. Ties prefer the larger
/// ppem, then sbix. Callers can check the atlas before decoding each candidate.
pub fn bitmap_candidates(
    face: &Face,
    glyph: u32,
    requested_ppem: f32,
) -> impl Iterator<Item = BitmapCandidate<'_>> {
    let mut candidates = sbix_candidates(face, glyph, requested_ppem);
    candidates.extend(cbdt_candidates(face, glyph, requested_ppem));
    sort_candidates(requested_ppem, &mut candidates);
    candidates.into_iter()
}

pub fn bitmap(face: &Face, glyph: u32, requested_ppem: f32) -> Option<BitmapCell> {
    bitmap_candidates(face, glyph, requested_ppem).find_map(|candidate| candidate.decode())
}

/// Decodes the nearest usable sbix strike, preferring the larger ppem on a tie.
pub fn sbix(face: &Face, glyph: u32, requested_ppem: f32) -> Option<BitmapCell> {
    let mut candidates = sbix_candidates(face, glyph, requested_ppem);
    sort_candidates(requested_ppem, &mut candidates);
    candidates.into_iter().find_map(|candidate| candidate.decode())
}

fn sbix_candidates(face: &Face, glyph: u32, requested_ppem: f32) -> Vec<BitmapCandidate<'_>> {
    if glyph >= face.font.num_glyphs() || !requested_ppem.is_finite() || requested_ppem < 0.0 {
        return Vec::new();
    }
    let glyph_key = GlyphKey { face: face.id, glyph };
    sbix_strikes(face)
        .filter_map(|(index, strike)| {
            let (data, [x, y], mirrored) = artwork(&strike, GlyphId::new(glyph))?;
            Some(BitmapCandidate {
                key: BitmapKey { glyph: glyph_key, format: BitmapFormat::Sbix, strike: index },
                ppem: [strike.ppem(); 2],
                data,
                origin: [f32::from(x), -f32::from(y)],
                mirrored,
            })
        })
        .collect()
}

fn sbix_strikes(face: &Face) -> impl Iterator<Item = (u32, Strike<'_>)> {
    face.bitmap_strikes.iter().flat_map(move |strikes| {
        let table = face.font.tables().sbix().ok();
        strikes.sbix.iter().filter_map(move |(index, range)| {
            let bytes = table.as_ref()?.offset_data().as_bytes().get(range.clone())?;
            Some((*index, Strike::read(bytes.into(), face.font.num_glyphs()).ok()?))
        })
    })
}

/// Decodes the nearest usable CBDT PNG strike, preferring the larger ppem on a tie.
pub fn cbdt(face: &Face, glyph: u32, requested_ppem: f32) -> Option<BitmapCell> {
    let mut candidates = cbdt_candidates(face, glyph, requested_ppem);
    sort_candidates(requested_ppem, &mut candidates);
    candidates.into_iter().find_map(|candidate| candidate.decode())
}

fn cbdt_candidates(face: &Face, glyph: u32, requested_ppem: f32) -> Vec<BitmapCandidate<'_>> {
    if glyph >= face.font.num_glyphs() || !requested_ppem.is_finite() || requested_ppem < 0.0 {
        return Vec::new();
    }
    let glyph_key = GlyphKey { face: face.id, glyph };
    cbdt_records(face, GlyphId::new(glyph))
        .map(|(index, size, data, origin)| {
            BitmapCandidate {
                key: BitmapKey { glyph: glyph_key, format: BitmapFormat::Cbdt, strike: index as u32 },
                ppem: [u16::from(size.ppem_x()), u16::from(size.ppem_y())],
                data,
                origin,
                mirrored: false,
            }
        })
        .collect()
}

fn cbdt_tables(font: &Font) -> Option<(Cblc<'_>, Cbdt<'_>)> {
    let tables = font.tables();
    let (locator, data) = (tables.cblc().ok()?, tables.cbdt().ok()?);
    (locator.major_version() == 3 && data.major_version() == 3).then_some((locator, data))
}

fn cbdt_records(face: &Face, glyph: GlyphId) -> impl Iterator<Item = (usize, &BitmapSize, &[u8], [f32; 2])> {
    face.bitmap_strikes.iter().flat_map(move |strikes| {
        let tables = cbdt_tables(&face.font);
        strikes.cbdt.iter().filter_map(move |&index| {
            let (locator, data) = tables.as_ref()?;
            let size = locator.bitmap_sizes().get(index)?;
            let (png, origin) = cbdt_png(locator, data, size, glyph)?;
            Some((index, size, png, origin))
        })
    })
}

fn cbdt_png<'a>(
    locator: &Cblc<'a>,
    data: &Cbdt<'a>,
    size: &BitmapSize,
    glyph: GlyphId,
) -> Option<(&'a [u8], [f32; 2])> {
    let location = size.location(locator.offset_data(), glyph).ok()?;
    if !matches!(location.format, 17..=19) || location.is_empty() {
        return None;
    }
    let record = data.data(&location).ok()?;
    let BitmapContent::Data(BitmapDataFormat::Png, png) = record.content else {
        return None;
    };
    let (x, y) = match record.metrics {
        BitmapMetrics::Small(metrics) => (metrics.bearing_x(), metrics.bearing_y()),
        BitmapMetrics::Big(metrics) => (metrics.hori_bearing_x(), metrics.hori_bearing_y()),
    };
    Some((png, [f32::from(x), -f32::from(y)]))
}

/// Checks for supported bitmap records during face selection without decoding their pixels.
pub(crate) fn has_bitmap(face: &Face, glyph: GlyphId) -> bool {
    glyph.to_u32() != 0
        && glyph.to_u32() < face.font.num_glyphs()
        && (sbix_strikes(face).any(|(_, strike)| artwork(&strike, glyph).is_some())
            || cbdt_records(face, glyph).next().is_some())
}

fn sort_candidates(requested: f32, candidates: &mut [BitmapCandidate<'_>]) {
    let requested = requested.min(f32::from(u16::MAX));
    candidates.sort_unstable_by(|a, b| {
        let distance = |candidate: &BitmapCandidate<'_>| (requested - f32::from(candidate.ppem[1])).abs();
        let tie = |candidate: &BitmapCandidate<'_>| {
            (Reverse(candidate.ppem[1]), candidate.key.format == BitmapFormat::Cbdt, candidate.key.strike)
        };
        distance(a).total_cmp(&distance(b)).then_with(|| tie(a).cmp(&tie(b)))
    });
}

fn artwork<'a>(strike: &Strike<'a>, mut glyph: GlyphId) -> Option<(&'a [u8], [i16; 2], bool)> {
    let offsets = strike.glyph_data_offsets();
    let header_end = strike.glyph_data_offsets_byte_range().end;
    let mut mirrored = false;
    let mut origin = None;
    for _ in 0..=MAX_REFERENCES {
        if (offsets.get(glyph.to_u32() as usize)?.get() as usize) < header_end {
            return None;
        }
        let record = strike.glyph_data(glyph).ok()??;
        let origin = *origin.get_or_insert([record.origin_offset_x(), record.origin_offset_y()]);
        match &record.graphic_type().into_bytes() {
            b"png " => return Some((record.data(), origin, mirrored)),
            tag @ (b"dupe" | b"flip") => {
                mirrored ^= tag == b"flip";
                let target = u16::from_be_bytes(record.data().try_into().ok()?);
                glyph = GlyphId::new(u32::from(target));
            }
            _ => return None,
        }
    }
    None
}

fn png_decoder(data: &[u8]) -> png::Decoder<Cursor<&[u8]>> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(data),
        png::Limits {
            bytes: 16 * 1024 * 1024,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder
}

fn valid_dimensions(size: [u32; 2]) -> bool {
    size.into_iter().all(|side| (1..=MAX_SOURCE_SIDE).contains(&side))
}

fn decode_png(data: &[u8]) -> Option<RgbaImage> {
    use png::ColorType::*;
    let mut decoder = png_decoder(data);
    let header = decoder.read_header_info().ok()?;
    if !valid_dimensions([header.width, header.height]) {
        return None;
    }

    let mut reader = decoder.read_info().ok()?;
    let mut data = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut data).ok()?;
    reader.finish().ok()?;
    data.truncate(frame.buffer_size());
    let rgba = match frame.color_type {
        Rgba => data,
        Rgb => data
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        GrayscaleAlpha => data
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        Grayscale => data.iter().flat_map(|&p| [p, p, p, 255]).collect(),
        Indexed => return None,
    };
    RgbaImage::from_raw(frame.width, frame.height, rgba)
}

fn padded_bounds([left, top, right, bottom]: [f32; 4], [width, height]: [u32; 2]) -> [f32; 4] {
    let gutter_x = (right - left) / width as f32;
    let gutter_y = (bottom - top) / height as f32;
    [left - gutter_x, top - gutter_y, right + gutter_x, bottom + gutter_y]
}

fn stored_art_size(source: [u32; 2]) -> [u32; 2] {
    let long = source[0].max(source[1]);
    if long > MAX_ART_SIDE {
        source.map(|side| ((side * MAX_ART_SIDE + long / 2) / long).max(1))
    } else {
        source
    }
}

fn make_cell(
    strike: u32,
    ppem: u16,
    bounds: [f32; 4],
    mirrored: bool,
    mut pixels: RgbaImage,
) -> BitmapCell {
    let source = [pixels.width(), pixels.height()];

    for pixel in pixels.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    if mirrored {
        imageops::flip_horizontal_in_place(&mut pixels);
    }
    let art = stored_art_size(source);
    if art != source {
        pixels = imageops::resize(&pixels, art[0], art[1], imageops::FilterType::Triangle);
    }

    let (width, height) = (pixels.width() + 2, pixels.height() + 2);
    let mut padded = RgbaImage::new(width, height);
    imageops::replace(&mut padded, &pixels, 1, 1);
    BitmapCell {
        strike,
        ppem,
        width,
        height,
        rgba: padded.into_raw(),
        bounds,
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_an_over_limit_sbix_directory_at_face_acceptance() {
        let mut bytes = include_bytes!("../tests/fixtures/emoji/sbix.ttc").to_vec();
        let face = ttf_parser::RawFace::parse(&bytes, 1).unwrap();
        let table = face.table(ttf_parser::Tag::from_bytes(b"sbix")).unwrap();
        let offset = table.as_ptr() as usize - bytes.as_ptr() as usize;
        assert!(BitmapStrikes::new(&Font::new(bytes.clone(), 1).unwrap()).is_some());

        let count = MAX_STRIKES + 1;
        bytes[offset + 4..offset + 8].copy_from_slice(&count.to_be_bytes());
        let font = Font::new(bytes, 1).unwrap();
        assert_eq!(font.tables().sbix().unwrap().num_strikes(), count);
        assert!(BitmapStrikes::new(&font).is_none());
    }

    #[test]
    fn ranks_strikes_across_bitmap_formats() {
        let glyph = GlyphKey { face: 1, glyph: 1 };
        let strike = |format, ppem| BitmapCandidate {
            key: BitmapKey { glyph, format, strike: 0 },
            ppem: [ppem; 2],
            data: &[],
            origin: [0.; 2],
            mirrored: false,
        };
        let mut candidates = [strike(BitmapFormat::Sbix, 16), strike(BitmapFormat::Cbdt, 32)];
        sort_candidates(24., &mut candidates);
        assert_eq!(candidates[0].key.format, BitmapFormat::Cbdt);
        sort_candidates(23., &mut candidates);
        assert_eq!(candidates[0].key.format, BitmapFormat::Sbix);
    }
}
