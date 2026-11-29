//! Renders unhinted outline masks and premultiplied colour runs. Outline spans share the same
//! stem darkening (see [`darken`]), so small text keeps the weight people expect on screen.
use crate::emoji::{BitmapCandidate, BitmapCell, BitmapKey, bitmap_candidates};
use crate::fonts::bitmap_face;
use crate::shape::{Glyph, shaped};
use crate::Style;
use harfrust::font::glyph::outline::{DrawMemory, DrawOptions, PathSink};
use std::collections::VecDeque;
use zeno::{Command, Fill, Format, Mask as Filler, Stroke, Style as Paint, Vector};

/// Coverage of a run. `left` and `top` are device pixels from the run's start on the baseline.
pub struct Mask {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
    /// The clip cut nothing, so this mask stays valid wherever the camera goes.
    pub complete: bool,
}

/// Bitmap-only or mixed coverage, with straight text RGB baked into the outline spans.
pub struct RgbaRun {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8. Apply run and inherited opacity at draw time.
    pub rgba: Vec<u8>,
    pub complete: bool,
}

pub enum RasterRun {
    Mask(Mask),
    Rgba(RgbaRun),
}

const LIMIT: f64 = 4096.;
/// Slant and extra stroke for faces that have no real italic or bold.
const FAKE_SLANT: f32 = 0.2126;
const FAKE_BOLD: f32 = 0.03;

/// How far every outline edge moves outward, in device pixels, at `ppem` device pixels per em.
/// One rule for every font and platform: it grows with size like screen font smoothing does,
/// then stops, so big text stays on its outline in proportion.
pub fn darken(ppem: f32) -> f32 {
    (ppem * DARKEN_PER_PPEM).clamp(0., DARKEN_MAX)
}

const DARKEN_PER_PPEM: f32 = 0.014;
const DARKEN_MAX: f32 = 0.35;

struct Sink<'a> {
    out: &'a mut Vec<Command>,
    x: f32,
    y: f32,
    slant: f32,
    bounds: &'a mut [f32; 4],
}

impl Sink<'_> {
    fn at(&mut self, x: f32, y: f32) -> Vector {
        let point = Vector::new(self.x + x + y * self.slant, self.y - y);
        self.bounds[0] = self.bounds[0].min(point.x);
        self.bounds[1] = self.bounds[1].min(point.y);
        self.bounds[2] = self.bounds[2].max(point.x);
        self.bounds[3] = self.bounds[3].max(point.y);
        point
    }
}

impl PathSink for Sink<'_> {
    fn move_to(&mut self, x: f32, y: f32) { let p = self.at(x, y); self.out.push(Command::MoveTo(p)); }
    fn line_to(&mut self, x: f32, y: f32) { let p = self.at(x, y); self.out.push(Command::LineTo(p)); }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (c, p) = (self.at(cx, cy), self.at(x, y));
        self.out.push(Command::QuadTo(c, p));
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let (a, b, p) = (self.at(ax, ay), self.at(bx, by), self.at(x, y));
        self.out.push(Command::CurveTo(a, b, p));
    }
    fn close(&mut self) { self.out.push(Command::Close); }
}

struct Outlines {
    fill: Vec<Command>,
    bold: Vec<Command>,
    bounds: [f32; 4],
}

impl Default for Outlines {
    fn default() -> Self {
        Self { fill: Vec::new(), bold: Vec::new(), bounds: [f32::MAX, f32::MAX, f32::MIN, f32::MIN] }
    }
}

impl Outlines {
    fn push(&mut self, glyph: &Glyph, x: f64, y: f64, ppem: f32) {
        let Some(outline) = glyph.face.font.outline_glyphs().get(glyph.id) else { return };
        let mut memory = vec![0; outline.required_memory_size()];
        let mut sink = Sink {
            out: if glyph.face.fake_bold { &mut self.bold } else { &mut self.fill },
            x: x as f32,
            y: y as f32,
            slant: if glyph.face.fake_italic { FAKE_SLANT } else { 0. },
            bounds: &mut self.bounds,
        };
        let options = DrawOptions::new().with_ppem(Some(ppem));
        let _ = outline.draw(&options, DrawMemory::from(&mut memory[..]), &mut sink);
    }

    fn bounds(&self, ppem: f32) -> Option<[f64; 4]> {
        let [left, top, right, bottom] = self.bounds.map(f64::from);
        if left > right { return None; }
        let grow = 2. + f64::from(darken(ppem))
            + if self.bold.is_empty() { 0. } else { f64::from(ppem * FAKE_BOLD) };
        Some([left - grow, top - grow, right + grow, bottom + grow])
    }

    fn mask(&self, ppem: f32, region: Region) -> Mask {
        let Region { left, top, width, height, complete } = region;
        let mut alpha = vec![0; (width * height) as usize];
        let paint = |path: &[Command], style: Paint, into: &mut [u8]| {
            Filler::new(path).style(style).format(Format::Alpha).size(width, height)
                .offset(Vector::new(-left as f32, -top as f32)).render_into(into, None);
        };
        paint(&self.fill, Paint::Fill(Fill::NonZero), &mut alpha);
        let outset = darken(ppem);
        if outset > 0. && !self.fill.is_empty() {
            let mut edge = vec![0; alpha.len()];
            paint(&self.fill, Paint::Stroke(Stroke::new(outset * 2.)), &mut edge);
            for (value, b) in alpha.iter_mut().zip(edge) { *value = (*value).max(b); }
        }
        if !self.bold.is_empty() {
            let mut solid = vec![0; alpha.len()];
            paint(&self.bold, Paint::Fill(Fill::NonZero), &mut solid);
            let mut edge = vec![0; alpha.len()];
            paint(&self.bold, Paint::Stroke(Stroke::new(ppem * FAKE_BOLD + outset * 2.)), &mut edge);
            for ((value, a), b) in alpha.iter_mut().zip(solid).zip(edge) { *value = (*value).max(a).max(b); }
        }
        Mask { left, top, width, height, alpha, complete }
    }
}

#[derive(Clone, Copy)]
struct Region {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    complete: bool,
}

impl Region {
    fn clipped(bounds: [f64; 4], clip: [f64; 4]) -> Option<Self> {
        if !intersects(bounds, clip) { return None; }
        let [min_x, min_y, max_x, max_y] = bounds;
        let left = clip[0].floor().max(min_x.floor());
        let top = clip[1].floor().max(min_y.floor());
        let right = clip[2].ceil().min(max_x.ceil());
        let bottom = clip[3].ceil().min(max_y.ceil());
        let width = (right - left).clamp(1., LIMIT);
        let height = (bottom - top).clamp(1., LIMIT);
        let complete = left <= min_x.floor() && left + width >= max_x.ceil()
            && top <= min_y.floor() && top + height >= max_y.ceil();
        Some(Self { left: left as i32, top: top as i32, width: width as u32, height: height as u32, complete })
    }

    fn bounds(self) -> [f64; 4] {
        let (left, top) = (f64::from(self.left), f64::from(self.top));
        [left, top, left + f64::from(self.width), top + f64::from(self.height)]
    }
}

fn glyph_x(glyph: &Glyph, style: &Style) -> f64 {
    glyph.x * style.size + f64::from(glyph.before) * style.spacing
}

fn outside_x(x: f64, size: f64, clip: [f64; 4]) -> bool {
    let reach = size * 2.;
    x + reach < clip[0] || x - reach > clip[2]
}

/// Draws outline coverage at `scale` device pixels per layout pixel.
/// `clip` is in layout pixels from the run's start.
pub fn raster(text: &str, style: &Style, scale: f64, clip: [f64; 4]) -> Option<Mask> {
    let line = shaped(text, style);
    let scale = scale.max(1e-5);
    let ppem = (style.size * scale) as f32;
    let mut outlines = Outlines::default();
    for glyph in &line.glyphs {
        let x = glyph_x(glyph, style);
        if !outside_x(x, style.size, clip) {
            outlines.push(glyph, x * scale, -glyph.y * style.size * scale, ppem);
        }
    }
    let region = Region::clipped(outlines.bounds(ppem)?, clip.map(|value| value * scale))?;
    Some(outlines.mask(ppem, region))
}

enum Layer<'a> {
    Outline(Outlines),
    Bitmap(BitmapCandidate<'a>),
}

// At most 4 MiB of stored texels. Layers borrow PNG records, so even a run
// with thousands of distinct glyphs cannot pin any decoded cell here.
const DECODED_CELLS: usize = 16;

#[derive(Default)]
struct BitmapCache(VecDeque<(BitmapKey, Option<BitmapCell>)>);

impl BitmapCache {
    fn get(&mut self, candidate: BitmapCandidate<'_>) -> Option<&BitmapCell> {
        if let Some(index) = self.0.iter().position(|(key, _)| *key == candidate.key) {
            let item = self.0.remove(index).unwrap();
            self.0.push_back(item);
        } else {
            if self.0.len() == DECODED_CELLS { self.0.pop_front(); }
            self.0.push_back((candidate.key, candidate.decode()));
        }
        self.0.back()?.1.as_ref()
    }
}

/// Draws the shaped run, preferring embedded colour over outlines. `rgb` is the
/// effective text colour before opacity. `clip` is in layout pixels from the run origin.
pub fn raster_run(
    text: &str,
    style: &Style,
    scale: f64,
    clip: [f64; 4],
    rgb: [u8; 3],
) -> Option<RasterRun> {
    raster_run_with_ppem(text, style, scale, clip, rgb, (style.size * scale.max(1e-5)) as f32)
        .map(|(run, _)| run)
}

/// Raster resolution and strike selection can use different scales. The returned
/// ppem interval is inclusive at the lower end and exclusive at the upper end.
pub fn raster_run_with_ppem(
    text: &str,
    style: &Style,
    scale: f64,
    clip: [f64; 4],
    rgb: [u8; 3],
    device_ppem: f32,
) -> Option<(RasterRun, [f32; 2])> {
    raster_run_cached(text, style, scale, clip, rgb, device_ppem, &mut BitmapCache::default())
}

fn raster_run_cached(
    text: &str,
    style: &Style,
    scale: f64,
    clip: [f64; 4],
    rgb: [u8; 3],
    device_ppem: f32,
    decoded: &mut BitmapCache,
) -> Option<(RasterRun, [f32; 2])> {
    let line = shaped(text, style);
    let scale = scale.max(1e-5);
    let ppem = (style.size * scale) as f32;
    let pixel_clip = clip.map(|value| value * scale);
    let mut decode_clip = [pixel_clip[0].floor(), pixel_clip[1].floor(), pixel_clip[2].ceil(), pixel_clip[3].ceil()];
    let mut ppem_range = [0., f32::INFINITY];
    let mut layers = Vec::new();
    let mut outlines = Outlines::default();
    let mut culled = false;
    for glyph in &line.glyphs {
        let x = glyph_x(glyph, style);
        let origin = [x * scale, -glyph.y * style.size * scale];
        let mut selected = None;
        if ppem > 0. && bitmap_face(&glyph.face) {
            let mut candidates = bitmap_candidates(&glyph.face, glyph.id.to_u32(), device_ppem);
            while let Some(candidate) = candidates.next() {
                let Some(bounds) = candidate.padded_bounds() else { continue; };
                let bounds = std::array::from_fn(|i| f64::from(bounds[i]) * f64::from(ppem) + origin[i % 2]);
                let visible = intersects(bounds, decode_clip);
                if visible && decoded.get(candidate).is_none() { continue; }
                restrict_ppem_range(&mut ppem_range, candidate.ppem(), candidates);
                selected = Some((bounds, candidate, visible));
                break;
            }
        }
        if let Some((bounds, candidate, visible)) = selected {
            if !visible {
                culled = true;
                continue;
            }
            if let Some(bounds) = outlines.bounds(ppem) {
                layers.push((bounds, Layer::Outline(std::mem::take(&mut outlines))));
            }
            layers.push((bounds, Layer::Bitmap(candidate)));
            // The output origin can only move left/up from this known drawable cell.
            // Pixels beyond this limit cannot contribute even when the requested clip is wide.
            for axis in 0..2 {
                decode_clip[axis + 2] = decode_clip[axis + 2]
                    .min(bounds[axis].floor().max(decode_clip[axis]) + LIMIT);
            }
        } else if outside_x(x, style.size, clip) {
            culled = true;
        } else {
            outlines.push(glyph, origin[0], origin[1], ppem);
        }
    }
    if layers.is_empty() {
        let mut region = Region::clipped(outlines.bounds(ppem)?, pixel_clip)?;
        region.complete &= !culled;
        return Some((RasterRun::Mask(outlines.mask(ppem, region)), ppem_range));
    }
    if let Some(bounds) = outlines.bounds(ppem) {
        layers.push((bounds, Layer::Outline(outlines)));
    }
    let bounds = layers.iter().map(|(bounds, _)| *bounds).reduce(|a, b| {
        [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
    })?;
    let region = Region::clipped(bounds, pixel_clip)?;
    let mut rgba = vec![0; (region.width * region.height * 4) as usize];
    for (bounds, layer) in layers {
        let Some(area) = Region::clipped(bounds, region.bounds()) else { continue; };
        match layer {
            Layer::Outline(outline) => {
                let mask = outline.mask(ppem, area);
                composite(&mut rgba, region, area, |x, y| {
                    let alpha = mask.alpha[(y * area.width + x) as usize];
                    [mul(rgb[0], alpha), mul(rgb[1], alpha), mul(rgb[2], alpha), alpha]
                });
            }
            Layer::Bitmap(candidate) => {
                // The first pass verified the immutable PNG. Restore the cell if it aged out.
                let cell = decoded.get(candidate).expect("previously decoded bitmap");
                let dx = f64::from(cell.width) / (bounds[2] - bounds[0]);
                let dy = f64::from(cell.height) / (bounds[3] - bounds[1]);
                let u0 = (f64::from(area.left) + 0.5 - bounds[0]) * dx - 0.5;
                let v0 = (f64::from(area.top) + 0.5 - bounds[1]) * dy - 0.5;
                composite(&mut rgba, region, area, |x, y| {
                    sample_bitmap(cell, u0 + f64::from(x) * dx, v0 + f64::from(y) * dy)
                });
            }
        }
    }
    Some((RasterRun::Rgba(RgbaRun {
        left: region.left, top: region.top, width: region.width, height: region.height,
        rgba, complete: region.complete && !culled,
    }), ppem_range))
}

fn restrict_ppem_range<'a>(
    range: &mut [f32; 2],
    chosen: f32,
    remaining: impl Iterator<Item = BitmapCandidate<'a>>,
) {
    for candidate in remaining {
        let ppem = candidate.ppem();
        let midpoint = (chosen + ppem) * 0.5;
        // Candidates before the chosen one already failed. Any later strike
        // with a readable header could take over when it becomes nearer.
        if ppem != chosen && candidate.padded_bounds().is_some() {
            if ppem < chosen {
                range[0] = range[0].max(midpoint);
            } else {
                range[1] = range[1].min(midpoint);
            }
        }
    }
}

fn intersects(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && a[1] < b[3] && a[2] > b[0] && a[3] > b[1]
}

fn mul(a: u8, b: u8) -> u8 {
    ((u16::from(a) * u16::from(b) + 127) / 255) as u8
}

fn composite(
    rgba: &mut [u8],
    region: Region,
    area: Region,
    source: impl Fn(u32, u32) -> [u8; 4],
) {
    let start_x = (area.left - region.left) as u32;
    let start_y = (area.top - region.top) as u32;
    for y in 0..area.height {
        let start = (((start_y + y) * region.width + start_x) * 4) as usize;
        let row = &mut rgba[start..start + (area.width * 4) as usize];
        for (x, dst) in row.chunks_exact_mut(4).enumerate() {
            let src = source(x as u32, y);
            let inverse = 255 - src[3];
            for (dst, src) in dst.iter_mut().zip(src) {
                *dst = src + mul(*dst, inverse);
            }
        }
    }
}

fn sample_bitmap(cell: &BitmapCell, u: f64, v: f64) -> [u8; 4] {
    let u = u.clamp(0., f64::from(cell.width - 1));
    let v = v.clamp(0., f64::from(cell.height - 1));
    let (x, y) = (u as u32, v as u32);
    let (x1, y1) = ((x + 1).min(cell.width - 1), (y + 1).min(cell.height - 1));
    let (fx, fy) = (u.fract(), v.fract());
    let index = |x, y| ((y * cell.width + x) * 4) as usize;
    let (tl, tr, bl, br) = (index(x, y), index(x1, y), index(x, y1), index(x1, y1));
    let mix = |a, b, t| f64::from(cell.rgba[a]) * (1. - t) + f64::from(cell.rgba[b]) * t;
    std::array::from_fn(|channel| {
        let top = mix(tl + channel, tr + channel, fx);
        let bottom = mix(bl + channel, br + channel, fx);
        (top * (1. - fy) + bottom * fy).round() as u8
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Once;

    fn style() -> Style {
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| crate::add_font(include_bytes!("../tests/fixtures/emoji/sbix.ttc").to_vec()));
        Style { family: "MiRef Sbix Fixture".into(), size: 16., weight: 400, italic: false, spacing: 0. }
    }

    #[test]
    fn narrow_clip_decodes_only_visible_artwork() {
        let mut cache = BitmapCache::default();
        let text = format!("\u{e000}{}", "\u{e007}\u{e001}".repeat(1000));
        let (RasterRun::Rgba(run), _) = raster_run_cached(
            &text, &style(), 1., [-4., -20., 4., 8.], [0; 3], 16., &mut cache,
        ).expect("the first bitmap is visible") else { panic!("expected bitmap pixels"); };
        assert!(!run.complete);
        assert_eq!(cache.0.len(), 1);
        assert_eq!(cache.0[0].0.glyph.glyph, 1);
    }

    #[test]
    fn decoded_cells_are_bounded_even_when_every_key_is_distinct() {
        let face = crate::face(&style());
        let mut candidate = bitmap_candidates(&face, 1, 16.).next().unwrap();
        let mut cache = BitmapCache::default();
        for glyph in 1..=DECODED_CELLS as u32 + 1 {
            candidate.key.glyph.glyph = glyph;
            assert!(cache.get(candidate).is_some());
        }
        assert_eq!(cache.0.len(), DECODED_CELLS);
        assert_eq!(cache.0[0].0.glyph.glyph, 2);
    }
}
