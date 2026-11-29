//! Multi-channel + true signed distance field (MTSDF) glyph generation and reference shader maths.
//!
//! Each glyph cell stores RGB multi-channel signed distance (from `fdsm`) and A true signed distance
//! (from a 4x anti-aliased `zeno` non-zero fill plus sub-pixel Euclidean distance transform).
//! `coverage` and `render` are the Rust reference for the desktop WGSL and web GLSL shaders.
use crate::fonts::{Face, font_epoch};
use crate::raster::{Mask, darken};
use crate::shape::shaped;
use crate::Style;
use fdsm::bezier::scanline::FillRule;
use fdsm::bezier::{Order, Point as FPoint, Segment};
use fdsm::correct_error::{DistanceCheckMode, ErrorCorrectionConfig, correct_error_msdf};
use fdsm::render::correct_sign_msdf;
use fdsm::shape::{Contour, Shape};
use harfrust::GlyphId;
use harfrust::font::glyph::outline::{DrawMemory, DrawOptions, PathSink};
use image::{ImageBuffer, Rgb};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, OnceLock};
use zeno::{Command, Fill, Format, Mask as Filler, Stroke, Style as Paint, Vector};

pub const EM: f32 = 40.0;
pub const EM_COMPLEX: f32 = 64.0;
pub const COMPLEX_SEGMENTS: usize = 48;
pub const RANGE: f32 = 8.0;
pub const PAD: u32 = 5;
pub const CELL_MAX: u32 = 160;
pub const PAGE: u32 = 1024;
/// Maximum allowed deviation (in normalized field units; `0.125` = 1.0 texel at `RANGE = 8`)
/// between the MSDF median `m` and the true single-channel SDF `t`. Keeps sharp MSDF corners
/// untouched while clamping distant overlapping-contour seams and stray false-edge specks.
pub const GUARD: f32 = 0.125;
pub const FAKE_SLANT: f32 = 0.2126;
/// Device pixels added to `ink(h)` so field text matches raster text weight (spec 7.2 and 12).
pub const WEIGHT_BIAS: f32 = 0.016;

const FAKE_BOLD_HALF: f32 = 0.015;
const FAKE_BOLD_FULL: f32 = 0.03;
const LIMIT: f64 = 4096.0;
/// `sin(3.0)` matches msdfgen's 3-radian (~171.9 deg) default corner threshold.
const CORNER_SIN_ALPHA: f64 = 0.1411200080598672;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub face: u32,
    pub glyph: u32,
}

#[derive(Clone, Debug)]
pub struct Cell {
    pub width: u32,
    pub height: u32,
    /// Interleaved RGBA8: RGB multi-channel distance, A true distance. 0.5 (128) is on the edge,
    /// inside > 0.5, spanning `RANGE` texels from 0 to 1.
    pub rgba: Vec<u8>,
    /// Texels per em of this cell.
    pub em: f32,
    /// Ems from the glyph origin to the cell's top-left corner, y down.
    pub left: f32,
    pub top: f32,
    /// True when `fdsm` failed and RGB was filled from A (plain SDF fallback).
    pub plain: bool,
}

#[derive(Clone, Debug)]
pub enum Made {
    Cell(Cell),
    Empty,
}

/// Failure mode injected inside `build_msdf`'s `catch_unwind` closure for fallback tests.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForcedFailure {
    None,
    Panic,
    NonFinite,
}

/// Tunable parameters used by tests and sweeps; production paths use [`Params::DEFAULT`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub em: f32,
    pub em_complex: f32,
    pub complex_segments: usize,
    pub range: f32,
    pub pad: u32,
    pub cell_max: u32,
    pub guard: f32,
    pub sub_sharp: f32,
    pub supersample: bool,
    pub error_correction: bool,
    pub sin_alpha: f64,
    pub force_fdsm_failure: ForcedFailure,
    pub weight_bias: f32,
}

impl Params {
    pub const DEFAULT: Self = Self {
        em: EM,
        em_complex: EM_COMPLEX,
        complex_segments: COMPLEX_SEGMENTS,
        range: RANGE,
        pad: PAD,
        cell_max: CELL_MAX,
        guard: GUARD,
        sub_sharp: 2.0,
        supersample: true,
        error_correction: true,
        sin_alpha: CORNER_SIN_ALPHA,
        force_fdsm_failure: ForcedFailure::None,
        weight_bias: WEIGHT_BIAS,
    };

    pub fn with_range(mut self, range: f32) -> Self {
        self.range = range;
        self.pad = (range * 0.5).ceil() as u32 + 1;
        self
    }

    fn cell_is_default(&self) -> bool {
        let d = &Self::DEFAULT;
        self.em == d.em
            && self.em_complex == d.em_complex
            && self.complex_segments == d.complex_segments
            && self.range == d.range
            && self.pad == d.pad
            && self.cell_max == d.cell_max
            && self.error_correction == d.error_correction
            && self.sin_alpha == d.sin_alpha
            && self.force_fdsm_failure == d.force_fdsm_failure
    }
}

/// Collected upright glyph outline in em coordinates, y-down.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct Outline {
    pub commands: Vec<Command>,
    pub bounds: [f32; 4],
    pub segments: usize,
}

struct OutlineSink {
    commands: Vec<Command>,
    bounds: [f32; 4],
    segments: usize,
    scale: f32,
    start: Option<Vector>,
    cur: Option<Vector>,
}

impl OutlineSink {
    fn new(scale: f32) -> Self {
        Self {
            commands: Vec::new(),
            bounds: [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
            segments: 0,
            scale,
            start: None,
            cur: None,
        }
    }

    fn pt(&mut self, x: f32, y_up: f32) -> Vector {
        let p = Vector::new(x * self.scale, -y_up * self.scale);
        self.bounds[0] = self.bounds[0].min(p.x);
        self.bounds[1] = self.bounds[1].min(p.y);
        self.bounds[2] = self.bounds[2].max(p.x);
        self.bounds[3] = self.bounds[3].max(p.y);
        p
    }
}

impl PathSink for OutlineSink {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.commands.push(Command::MoveTo(p));
        self.start = Some(p);
        self.cur = Some(p);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.commands.push(Command::LineTo(p));
        self.cur = Some(p);
        self.segments += 1;
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (c, p) = (self.pt(cx, cy), self.pt(x, y));
        self.commands.push(Command::QuadTo(c, p));
        self.cur = Some(p);
        self.segments += 1;
    }

    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let (a, b, p) = (self.pt(ax, ay), self.pt(bx, by), self.pt(x, y));
        self.commands.push(Command::CurveTo(a, b, p));
        self.cur = Some(p);
        self.segments += 1;
    }

    fn close(&mut self) {
        if let (Some(s), Some(c)) = (self.start, self.cur) {
            let dx = c.x - s.x;
            let dy = c.y - s.y;
            if dx * dx + dy * dy > 1e-12 {
                self.segments += 1;
            }
        }
        self.commands.push(Command::Close);
        self.cur = self.start;
    }
}

fn extract_outline(face: &Face, glyph: u32) -> Option<Outline> {
    let outline = face.font.outline_glyphs().get(GlyphId::new(glyph))?;
    let upem = f32::from(face.font.metrics().units_per_em);
    if upem <= 0.0 {
        return None;
    }
    let inv_upem = 1.0 / upem;
    let mut memory = vec![0u8; outline.required_memory_size()];
    let mut sink = OutlineSink::new(inv_upem);
    let options = DrawOptions::new().with_ppem(None);
    outline.draw(&options, DrawMemory::from(&mut memory[..]), &mut sink).ok()?;
    if sink.segments == 0 || sink.bounds[0] >= sink.bounds[2] || sink.bounds[1] >= sink.bounds[3] {
        return None;
    }
    Some(Outline {
        commands: sink.commands,
        bounds: sink.bounds,
        segments: sink.segments,
    })
}

/// Generates an MTSDF cell for `glyph` in `face`. Pure, thread-safe, never panics.
pub fn generate(face: &Face, glyph: u32) -> Made {
    generate_with(face, glyph, &Params::DEFAULT)
}

#[doc(hidden)]
pub fn generate_with(face: &Face, glyph: u32, params: &Params) -> Made {
    let Some(outline) = extract_outline(face, glyph) else {
        return Made::Empty;
    };
    generate_from_outline(&outline, params)
}

#[doc(hidden)]
pub fn glyph_segment_count(face: &Face, glyph: u32) -> usize {
    extract_outline(face, glyph).map_or(0, |o| o.segments)
}

/// Exact geometric perimeter of all glyph outlines in `text` at `scale`, in device pixels.
#[doc(hidden)]
pub fn outline_perimeter(text: &str, style: &Style, scale: f64) -> f64 {
    let line = shaped(text, style);
    let ppem = style.size * scale.max(1e-5);
    let mut total = 0.0f64;
    for g in &line.glyphs {
        let Some(outline) = extract_outline(&g.face, g.id.to_u32()) else { continue };
        let slant = if g.face.fake_italic { f64::from(FAKE_SLANT) } else { 0.0 };
        let xform = |v: Vector| -> [f64; 2] {
            let lx = f64::from(v.x);
            let ly = f64::from(v.y);
            [(lx - ly * slant) * ppem, ly * ppem]
        };
        let seg_len = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]).hypot(b[1] - a[1]);
        let mut start = [0.0, 0.0];
        let mut cur = [0.0, 0.0];
        let mut open = false;
        for &cmd in &outline.commands {
            match cmd {
                Command::MoveTo(p) => {
                    start = xform(p);
                    cur = start;
                    open = true;
                }
                Command::LineTo(p) => {
                    let q = xform(p);
                    if open {
                        total += seg_len(cur, q);
                        cur = q;
                    }
                }
                Command::QuadTo(c, p) => {
                    let c = xform(c);
                    let q = xform(p);
                    if open {
                        let mut prev = cur;
                        for k in 1..=8 {
                            let t = k as f64 / 8.0;
                            let mt = 1.0 - t;
                            let pt = [
                                mt * mt * cur[0] + 2.0 * mt * t * c[0] + t * t * q[0],
                                mt * mt * cur[1] + 2.0 * mt * t * c[1] + t * t * q[1],
                            ];
                            total += seg_len(prev, pt);
                            prev = pt;
                        }
                        cur = q;
                    }
                }
                Command::CurveTo(a, b, p) => {
                    let a = xform(a);
                    let b = xform(b);
                    let q = xform(p);
                    if open {
                        let mut prev = cur;
                        for k in 1..=8 {
                            let t = k as f64 / 8.0;
                            let mt = 1.0 - t;
                            let pt = [
                                mt * mt * mt * cur[0]
                                    + 3.0 * mt * mt * t * a[0]
                                    + 3.0 * mt * t * t * b[0]
                                    + t * t * t * q[0],
                                mt * mt * mt * cur[1]
                                    + 3.0 * mt * mt * t * a[1]
                                    + 3.0 * mt * t * t * b[1]
                                    + t * t * t * q[1],
                            ];
                            total += seg_len(prev, pt);
                            prev = pt;
                        }
                        cur = q;
                    }
                }
                Command::Close => {
                    if open {
                        total += seg_len(cur, start);
                        cur = start;
                        open = false;
                    }
                }
            }
        }
    }
    total
}

fn generate_from_outline_inner(outline: &Outline, params: &Params, measure_fdsm: bool) -> (Made, f64) {
    if outline.segments == 0
        || outline.bounds[0] >= outline.bounds[2]
        || outline.bounds[1] >= outline.bounds[3]
    {
        return (Made::Empty, 0.0);
    }
    let [min_x, min_y, max_x, max_y] = outline.bounds;
    let pad = params.pad;
    let mut em = if outline.segments > params.complex_segments {
        params.em_complex
    } else {
        params.em
    };
    let max_inner = params.cell_max.saturating_sub(2 * pad + 1).max(1) as f32;
    let span = (max_x - min_x).max(max_y - min_y);
    if span * em > max_inner {
        em = max_inner / span;
    }
    let x0 = (min_x * em).floor() - pad as f32;
    let y0 = (min_y * em).floor() - pad as f32;
    let x1 = (max_x * em).ceil() + pad as f32;
    let y1 = (max_y * em).ceil() + pad as f32;
    let width = (x1 - x0).max(1.0) as u32;
    let height = (y1 - y0).max(1.0) as u32;
    let left = x0 / em;
    let top = y0 / em;

    let true_dist = build_true_distance(&outline.commands, em, x0, y0, width, height, params.range);
    let tf0 = if measure_fdsm { Some(std::time::Instant::now()) } else { None };
    let msdf_opt = build_msdf(&outline.commands, em, x0, y0, width, height, &true_dist, params);
    let fdsm_secs = tf0.map_or(0.0, |t| t.elapsed().as_secs_f64());

    let count = (width * height) as usize;
    let mut rgba = vec![0u8; count * 4];
    let plain = match msdf_opt {
        Some(msdf) => {
            let raw = msdf.as_raw();
            for y in 0..height {
                let border_y = y == 0 || y + 1 == height;
                for x in 0..width {
                    let i = (y * width + x) as usize;
                    let a = true_dist[i];
                    if (border_y || x == 0 || x + 1 == width) && a == 0 {
                        // Outer 1-texel border is >= PAD - 0.5 > RANGE / 2 outside the glyph;
                        // zero RGB so extended-tangent pseudo-distances cannot bleed into
                        // neighboring cells packed without an extra gutter.
                        continue;
                    }
                    rgba[i * 4] = quantize(raw[i * 3]);
                    rgba[i * 4 + 1] = quantize(raw[i * 3 + 1]);
                    rgba[i * 4 + 2] = quantize(raw[i * 3 + 2]);
                    rgba[i * 4 + 3] = a;
                }
            }
            false
        }
        None => {
            for i in 0..count {
                let a = true_dist[i];
                rgba[i * 4] = a;
                rgba[i * 4 + 1] = a;
                rgba[i * 4 + 2] = a;
                rgba[i * 4 + 3] = a;
            }
            true
        }
    };

    (Made::Cell(Cell { width, height, rgba, em, left, top, plain }), fdsm_secs)
}

#[doc(hidden)]
pub fn generate_from_outline(outline: &Outline, params: &Params) -> Made {
    generate_from_outline_inner(outline, params, false).0
}

#[doc(hidden)]
pub fn generate_timed(face: &Face, glyph: u32, params: &Params) -> (Made, f64, f64) {
    let t0 = std::time::Instant::now();
    let Some(outline) = extract_outline(face, glyph) else {
        return (Made::Empty, t0.elapsed().as_secs_f64(), 0.0);
    };
    let (made, fdsm_secs) = generate_from_outline_inner(&outline, params, true);
    (made, t0.elapsed().as_secs_f64(), fdsm_secs)
}

#[inline]
fn quantize(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Exact signed offset (in sub-pixels, positive inside) from a unit-square pixel centre to a straight
/// edge with outward unit normal `(nx_abs, ny_abs)` that covers fraction `a` of the square.
#[inline]
fn signed_edge_offset(nx_abs: f32, ny_abs: f32, a: f32) -> f32 {
    let (gx, gy) = if nx_abs >= ny_abs { (nx_abs, ny_abs) } else { (ny_abs, nx_abs) };
    if gy < 1e-5 {
        return a - 0.5;
    }
    let a1 = 0.5 * gy / gx;
    if a < a1 {
        -(0.5 * (gx + gy) - (2.0 * gx * gy * a).sqrt())
    } else if a < 1.0 - a1 {
        (a - 0.5) * gx
    } else {
        0.5 * (gx + gy) - (2.0 * gx * gy * (1.0 - a)).sqrt()
    }
}

/// Computes the true signed distance channel A from a 4x anti-aliased `zeno` non-zero fill plus
/// sub-pixel 8SSEDT, shifted by +0.5 sub-texel so sub-texel `(4*x + 2, 4*y + 2)` is centred at
/// the exact texel centre `(x + 0.5, y + 0.5)`.
fn build_true_distance(
    commands: &[Command],
    em: f32,
    x0: f32,
    y0: f32,
    width: u32,
    height: u32,
    range: f32,
) -> Vec<u8> {
    const SUB: usize = 4;
    let w4 = width as usize * SUB;
    let h4 = height as usize * SUB;
    let scale4 = em * SUB as f32;
    let ox4 = x0 * SUB as f32 - 0.5;
    let oy4 = y0 * SUB as f32 - 0.5;
    let map = |v: Vector| Vector::new(v.x * scale4 - ox4, v.y * scale4 - oy4);

    let mut scaled = Vec::with_capacity(commands.len());
    for &cmd in commands {
        scaled.push(match cmd {
            Command::MoveTo(p) => Command::MoveTo(map(p)),
            Command::LineTo(p) => Command::LineTo(map(p)),
            Command::QuadTo(c, p) => Command::QuadTo(map(c), map(p)),
            Command::CurveTo(a, b, p) => Command::CurveTo(map(a), map(b), map(p)),
            Command::Close => Command::Close,
        });
    }

    let mut alpha4 = vec![0u8; w4 * h4];
    Filler::new(&scaled)
        .style(Paint::Fill(Fill::NonZero))
        .format(Format::Alpha)
        .size(w4 as u32, h4 as u32)
        .render_into(&mut alpha4, None);

    // Seed continuous edge positions `(ex, ey)` at boundary sub-pixels.
    let mut edge = vec![[f32::INFINITY, f32::INFINITY]; w4 * h4];
    const SQRT2: f32 = std::f32::consts::SQRT_2;

    let sample_a = |x: isize, y: isize| -> f32 {
        let cx = x.clamp(0, w4 as isize - 1) as usize;
        let cy = y.clamp(0, h4 as isize - 1) as usize;
        alpha4[cy * w4 + cx] as f32 / 255.0
    };

    for y in 0..h4 {
        let yi = y as isize;
        let row = y * w4;
        for x in 0..w4 {
            let xi = x as isize;
            let raw = alpha4[row + x];
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            if raw > 0 && raw < 255 {
                let a = raw as f32 / 255.0;
                let gx_in = (sample_a(xi + 1, yi - 1) - sample_a(xi - 1, yi - 1))
                    + SQRT2 * (sample_a(xi + 1, yi) - sample_a(xi - 1, yi))
                    + (sample_a(xi + 1, yi + 1) - sample_a(xi - 1, yi + 1));
                let gy_in = (sample_a(xi - 1, yi + 1) - sample_a(xi - 1, yi - 1))
                    + SQRT2 * (sample_a(xi, yi + 1) - sample_a(xi, yi - 1))
                    + (sample_a(xi + 1, yi + 1) - sample_a(xi + 1, yi - 1));
                let len2 = gx_in * gx_in + gy_in * gy_in;
                if len2 > 1e-8 {
                    let inv = len2.sqrt().recip();
                    let nx = -gx_in * inv;
                    let ny = -gy_in * inv;
                    let off = signed_edge_offset(nx.abs(), ny.abs(), a);
                    edge[row + x] = [px + nx * off, py + ny * off];
                } else {
                    edge[row + x] = [px, py];
                }
            } else {
                // Hard 0/255 step (pixel-aligned straight edge with no intermediate AA pixel).
                let target = if raw == 255 { 0u8 } else { 255u8 };
                let mut dx = 0.0f32;
                let mut dy = 0.0f32;
                if x > 0 && alpha4[row + x - 1] == target {
                    dx -= 1.0;
                }
                if x + 1 < w4 && alpha4[row + x + 1] == target {
                    dx += 1.0;
                }
                if y > 0 && alpha4[row - w4 + x] == target {
                    dy -= 1.0;
                }
                if y + 1 < h4 && alpha4[row + w4 + x] == target {
                    dy += 1.0;
                }
                if dx != 0.0 || dy != 0.0 {
                    edge[row + x] = [px + 0.5 * dx, py + 0.5 * dy];
                } else {
                    // Hard 0/255 diagonal corner (e.g. outside a pixel-aligned 90-deg corner).
                    for &(ox, oy) in &[(-1isize, -1isize), (1, -1), (-1, 1), (1, 1)] {
                        let nx = xi + ox;
                        let ny = yi + oy;
                        if nx >= 0
                            && ny >= 0
                            && (nx as usize) < w4
                            && (ny as usize) < h4
                            && alpha4[ny as usize * w4 + nx as usize] == target
                        {
                            edge[row + x] = [px + 0.5 * ox as f32, py + 0.5 * oy as f32];
                            break;
                        }
                    }
                }
            }
        }
    }

    // Replace straight-edge approximations at sharp outline corners with exact vertex positions
    // whenever the corner sits in an anti-aliased boundary sub-pixel (hidden corners inside
    // overlapping contours have `alpha4 == 255` and are left untouched).
    {
        #[derive(Clone, Copy)]
        struct Seg {
            start: Vector,
            start_dir: Vector,
            end_dir: Vector,
        }
        let unit = |dx: f32, dy: f32| -> Option<Vector> {
            let l2 = dx * dx + dy * dy;
            if l2 > 1e-10 {
                let inv = l2.sqrt().recip();
                Some(Vector::new(dx * inv, dy * inv))
            } else {
                None
            }
        };
        let mut seed_contour = |segs: &mut Vec<Seg>| {
            let n = segs.len();
            if n >= 2 {
                for i in 0..n {
                    let prev = segs[(i + n - 1) % n];
                    let next = segs[i];
                    let dot = prev.end_dir.x * next.start_dir.x + prev.end_dir.y * next.start_dir.y;
                    if dot < 0.95 {
                        let sx = next.start.x.floor() as isize;
                        let sy = next.start.y.floor() as isize;
                        if sx >= 0 && sy >= 0 && (sx as usize) < w4 && (sy as usize) < h4 {
                            let idx = sy as usize * w4 + sx as usize;
                            let raw = alpha4[idx];
                            if raw > 0 && raw < 255 {
                                edge[idx] = [next.start.x, next.start.y];
                            }
                        }
                    }
                }
            }
            segs.clear();
        };

        let mut segs: Vec<Seg> = Vec::new();
        let mut start = Vector::new(0.0, 0.0);
        let mut cur = Vector::new(0.0, 0.0);
        let mut open = false;
        for &cmd in &scaled {
            match cmd {
                Command::MoveTo(p) => {
                    if open {
                        if let Some(d) = unit(start.x - cur.x, start.y - cur.y) {
                            segs.push(Seg { start: cur, start_dir: d, end_dir: d });
                        }
                        seed_contour(&mut segs);
                    }
                    start = p;
                    cur = p;
                    open = true;
                }
                Command::LineTo(p) => {
                    if open {
                        if let Some(d) = unit(p.x - cur.x, p.y - cur.y) {
                            segs.push(Seg { start: cur, start_dir: d, end_dir: d });
                            cur = p;
                        }
                    }
                }
                Command::QuadTo(c, p) => {
                    if open {
                        let sd = unit(c.x - cur.x, c.y - cur.y).or_else(|| unit(p.x - cur.x, p.y - cur.y));
                        let ed = unit(p.x - c.x, p.y - c.y).or_else(|| unit(p.x - cur.x, p.y - cur.y));
                        if let (Some(sd), Some(ed)) = (sd, ed) {
                            segs.push(Seg { start: cur, start_dir: sd, end_dir: ed });
                            cur = p;
                        }
                    }
                }
                Command::CurveTo(a, b, p) => {
                    if open {
                        let sd = unit(a.x - cur.x, a.y - cur.y)
                            .or_else(|| unit(b.x - cur.x, b.y - cur.y))
                            .or_else(|| unit(p.x - cur.x, p.y - cur.y));
                        let ed = unit(p.x - b.x, p.y - b.y)
                            .or_else(|| unit(p.x - a.x, p.y - a.y))
                            .or_else(|| unit(p.x - cur.x, p.y - cur.y));
                        if let (Some(sd), Some(ed)) = (sd, ed) {
                            segs.push(Seg { start: cur, start_dir: sd, end_dir: ed });
                            cur = p;
                        }
                    }
                }
                Command::Close => {
                    if open {
                        if let Some(d) = unit(start.x - cur.x, start.y - cur.y) {
                            segs.push(Seg { start: cur, start_dir: d, end_dir: d });
                        }
                        seed_contour(&mut segs);
                        cur = start;
                        open = false;
                    }
                }
            }
        }
        if open {
            if let Some(d) = unit(start.x - cur.x, start.y - cur.y) {
                segs.push(Seg { start: cur, start_dir: d, end_dir: d });
            }
            seed_contour(&mut segs);
        }
    }

    // Two-pass Danielsson 8SSEDT propagating nearest continuous edge points.
    #[inline]
    fn relax(edge: &mut [[f32; 2]], idx: usize, nidx: usize, px: f32, py: f32) {
        let ne = edge[nidx];
        if !ne[0].is_finite() {
            return;
        }
        let ce = edge[idx];
        let ndx = px - ne[0];
        let ndy = py - ne[1];
        let nd2 = ndx * ndx + ndy * ndy;
        if !ce[0].is_finite() {
            edge[idx] = ne;
            return;
        }
        let cdx = px - ce[0];
        let cdy = py - ce[1];
        if nd2 < cdx * cdx + cdy * cdy {
            edge[idx] = ne;
        }
    }

    // Forward pass (top to bottom)
    for y in 0..h4 {
        let py = y as f32 + 0.5;
        let row = y * w4;
        for x in 0..w4 {
            let px = x as f32 + 0.5;
            let idx = row + x;
            if x > 0 {
                relax(&mut edge, idx, idx - 1, px, py);
            }
            if y > 0 {
                let prev = idx - w4;
                relax(&mut edge, idx, prev, px, py);
                if x > 0 {
                    relax(&mut edge, idx, prev - 1, px, py);
                }
                if x + 1 < w4 {
                    relax(&mut edge, idx, prev + 1, px, py);
                }
            }
        }
        for x in (0..w4.saturating_sub(1)).rev() {
            let px = x as f32 + 0.5;
            let idx = row + x;
            relax(&mut edge, idx, idx + 1, px, py);
        }
    }

    // Backward pass (bottom to top)
    for y in (0..h4).rev() {
        let py = y as f32 + 0.5;
        let row = y * w4;
        for x in (0..w4).rev() {
            let px = x as f32 + 0.5;
            let idx = row + x;
            if x + 1 < w4 {
                relax(&mut edge, idx, idx + 1, px, py);
            }
            if y + 1 < h4 {
                let next = idx + w4;
                relax(&mut edge, idx, next, px, py);
                if x + 1 < w4 {
                    relax(&mut edge, idx, next + 1, px, py);
                }
                if x > 0 {
                    relax(&mut edge, idx, next - 1, px, py);
                }
            }
        }
        for x in 1..w4 {
            let px = x as f32 + 0.5;
            let idx = row + x;
            relax(&mut edge, idx, idx - 1, px, py);
        }
    }

    // Sample directly at sub-texel `(4*tx + 2, 4*ty + 2)`, whose centre `(4*tx + 2.5, 4*ty + 2.5)`
    // corresponds to the exact texel centre `(tx + 0.5, ty + 0.5)` under the +0.5 sub-texel shift.
    let mut out = vec![0u8; (width * height) as usize];
    let inv_range = 1.0 / range;
    let inv_sub = 1.0 / SUB as f32;
    for ty in 0..height as usize {
        let sy = ty * SUB + 2;
        let py = sy as f32 + 0.5;
        let row = sy * w4;
        for tx in 0..width as usize {
            let sx = tx * SUB + 2;
            let px = sx as f32 + 0.5;
            let idx = row + sx;
            let e = edge[idx];
            let inside = alpha4[idx] >= 128;
            let dist = if e[0].is_finite() {
                (px - e[0]).hypot(py - e[1]) * inv_sub
            } else {
                range
            };
            let sd_texels = if inside { dist } else { -dist };
            out[ty * width as usize + tx] = quantize(sd_texels * inv_range + 0.5);
        }
    }
    out
}

fn contour_area2(contour: &Contour) -> f64 {
    #[inline]
    fn cross(a: FPoint, b: FPoint) -> f64 {
        a.x * b.y - b.x * a.y
    }
    let mut sum = 0.0;
    for seg in &contour.segments {
        match seg.order() {
            Order::Linear => {
                sum += cross(seg.control_point(0), seg.control_point(1));
            }
            Order::Quadratic => {
                let (p0, p1, p2) = (seg.control_point(0), seg.control_point(1), seg.control_point(2));
                sum += (2.0 * (cross(p0, p1) + cross(p1, p2)) + cross(p0, p2)) / 3.0;
            }
            Order::Cubic => {
                let (p0, p1, p2, p3) = (
                    seg.control_point(0),
                    seg.control_point(1),
                    seg.control_point(2),
                    seg.control_point(3),
                );
                sum += (6.0 * cross(p0, p1)
                    + 3.0 * cross(p0, p2)
                    + cross(p0, p3)
                    + 3.0 * cross(p1, p2)
                    + 3.0 * cross(p1, p3)
                    + 6.0 * cross(p2, p3))
                    / 10.0;
            }
        }
    }
    sum
}

fn reverse_segment(seg: Segment) -> Segment {
    match seg.order() {
        Order::Linear => Segment::line(seg.control_point(1), seg.control_point(0)),
        Order::Quadratic => {
            Segment::quad(seg.control_point(2), seg.control_point(1), seg.control_point(0))
        }
        Order::Cubic => Segment::cubic(
            seg.control_point(3),
            seg.control_point(2),
            seg.control_point(1),
            seg.control_point(0),
        ),
    }
}

fn reverse_contour(contour: &mut Contour) {
    contour.segments.reverse();
    for seg in &mut contour.segments {
        *seg = reverse_segment(*seg);
    }
}

fn dist2(a: FPoint, b: FPoint) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

fn build_fdsm_shape(commands: &[Command], em: f32, x0: f32, y0: f32) -> Shape<Contour> {
    let em64 = f64::from(em);
    let x0_64 = f64::from(x0);
    let y0_64 = f64::from(y0);
    let pt = |v: Vector| FPoint::new(f64::from(v.x) * em64 - x0_64, f64::from(v.y) * em64 - y0_64);

    let mut contours: Vec<Contour> = Vec::new();
    let mut cur_segs: Vec<Segment> = Vec::new();
    let mut start = FPoint::new(0.0, 0.0);
    let mut cur = FPoint::new(0.0, 0.0);
    let mut open = false;

    const EPS2: f64 = 1e-12;

    let flush = |contours: &mut Vec<Contour>,
                 cur_segs: &mut Vec<Segment>,
                 open: &mut bool,
                 cur: FPoint,
                 start: FPoint| {
        if *open {
            if !cur_segs.is_empty() && dist2(cur, start) > EPS2 {
                cur_segs.push(Segment::line(cur, start));
            }
            if !cur_segs.is_empty() {
                contours.push(Contour { segments: std::mem::take(cur_segs) });
            }
            *open = false;
        }
    };

    for &cmd in commands {
        match cmd {
            Command::MoveTo(v) => {
                flush(&mut contours, &mut cur_segs, &mut open, cur, start);
                let p = pt(v);
                start = p;
                cur = p;
                open = true;
            }
            Command::LineTo(v) => {
                let p = pt(v);
                if open && dist2(cur, p) > EPS2 {
                    cur_segs.push(Segment::line(cur, p));
                    cur = p;
                }
            }
            Command::QuadTo(vc, vp) => {
                let c = pt(vc);
                let p = pt(vp);
                if open && (dist2(cur, p) > EPS2 || dist2(cur, c) > EPS2) {
                    if dist2(cur, c) <= EPS2 || dist2(c, p) <= EPS2 {
                        if dist2(cur, p) > EPS2 {
                            cur_segs.push(Segment::line(cur, p));
                        }
                    } else {
                        cur_segs.push(Segment::quad(cur, c, p));
                    }
                    cur = p;
                }
            }
            Command::CurveTo(va, vb, vp) => {
                let a = pt(va);
                let b = pt(vb);
                let p = pt(vp);
                if open && (dist2(cur, p) > EPS2 || dist2(cur, a) > EPS2 || dist2(cur, b) > EPS2) {
                    cur_segs.push(Segment::cubic(cur, a, b, p));
                    cur = p;
                }
            }
            Command::Close => {
                flush(&mut contours, &mut cur_segs, &mut open, cur, start);
                cur = start;
            }
        }
    }
    flush(&mut contours, &mut cur_segs, &mut open, cur, start);

    // Normalize winding so outer contours have negative shoelace area (interior = positive
    // signed distance in fdsm's `direction.perp(q - p)` convention) for both TrueType and CFF.
    let total_area2: f64 = contours.iter().map(contour_area2).sum();
    if total_area2 > 0.0 {
        for c in &mut contours {
            reverse_contour(c);
        }
    }

    Shape { contours }
}

/// Scans an unmodified MSDF for buried overlapping-contour texels and adjacent opposing-channel
/// clashes. Takes `&ImageBuffer` so texels are never mutated before `correct_error_msdf` runs.
fn scan_msdf_clashes(
    msdf: &ImageBuffer<Rgb<f32>, Vec<f32>>,
    true_dist: &[u8],
    inv_range: f64,
) -> (bool, Vec<(u32, u32, f32)>) {
    let w = msdf.width() as usize;
    let h = msdf.height() as usize;
    let mut has_clash = false;
    let mut buried = Vec::new();
    let clash_step = (1.5 * inv_range) as f32;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let a = true_dist[row + x] as f32 * (1.0 / 255.0);
            let p = msdf.get_pixel(x as u32, y as u32).0;
            let m = median3(p[0], p[1], p[2]);
            let min_c = p[0].min(p[1]).min(p[2]);
            // Buried overlapping contour inside the glyph: true distance is clearly inside,
            // median is pulled down toward a false internal edge, and a channel crosses 0.5.
            if (a > 0.5625 && (a - m) > 0.05 && min_c < 0.5)
                || ((m > 0.5) != (a > 0.5) && (a - 0.5).abs() > 0.05)
            {
                buried.push((x as u32, y as u32, a));
                has_clash = true;
                continue;
            }
            if !has_clash && (a - 0.5).abs() < 0.25 {
                if x + 1 < w {
                    let q = msdf.get_pixel((x + 1) as u32, y as u32).0;
                    let dr = q[0] - p[0];
                    let dg = q[1] - p[1];
                    let db = q[2] - p[2];
                    if (dr.abs() > clash_step && dg.abs() > clash_step && dr * dg < 0.0)
                        || (dg.abs() > clash_step && db.abs() > clash_step && dg * db < 0.0)
                        || (db.abs() > clash_step && dr.abs() > clash_step && db * dr < 0.0)
                    {
                        has_clash = true;
                    }
                }
                if !has_clash && y + 1 < h {
                    let q = msdf.get_pixel(x as u32, (y + 1) as u32).0;
                    let dr = q[0] - p[0];
                    let dg = q[1] - p[1];
                    let db = q[2] - p[2];
                    if (dr.abs() > clash_step && dg.abs() > clash_step && dr * dg < 0.0)
                        || (dg.abs() > clash_step && db.abs() > clash_step && dg * db < 0.0)
                        || (db.abs() > clash_step && dr.abs() > clash_step && db * dr < 0.0)
                    {
                        has_clash = true;
                    }
                }
            }
        }
    }
    (has_clash, buried)
}

fn build_msdf(
    commands: &[Command],
    em: f32,
    x0: f32,
    y0: f32,
    width: u32,
    height: u32,
    true_dist: &[u8],
    params: &Params,
) -> Option<ImageBuffer<Rgb<f32>, Vec<f32>>> {
    let shape = build_fdsm_shape(commands, em, x0, y0);
    if shape.contours.is_empty() {
        return None;
    }
    let range = f64::from(params.range);
    let inv_range = 1.0 / range;
    let sin_alpha = params.sin_alpha;
    let error_correction = params.error_correction;
    let force_failure = params.force_fdsm_failure;

    let res = catch_unwind(AssertUnwindSafe(move || {
        if force_failure == ForcedFailure::Panic {
            panic!("forced fdsm panic");
        }
        let colored = Shape::edge_coloring_simple(shape, sin_alpha, 0);
        let prepared = colored.prepare();
        let mut msdf = ImageBuffer::<Rgb<f32>, Vec<f32>>::new(width, height);
        let w = width as usize;
        let h = height as usize;
        for y in 0..h {
            let y_lo = y.saturating_sub(1);
            let y_hi = (y + 1).min(h - 1);
            let py = y as f64 + 0.5;
            for x in 0..w {
                let a = true_dist[y * w + x];
                if a == 0 || a == 255 {
                    let x_lo = x.saturating_sub(1);
                    let x_hi = (x + 1).min(w - 1);
                    let mut uniform = true;
                    'nbr: for ny in y_lo..=y_hi {
                        let nrow = ny * w;
                        for nx in x_lo..=x_hi {
                            if true_dist[nrow + nx] != a {
                                uniform = false;
                                break 'nbr;
                            }
                        }
                    }
                    if uniform {
                        let v = if a == 255 { 1.0f32 } else { 0.0f32 };
                        msdf.put_pixel(x as u32, y as u32, Rgb([v, v, v]));
                        continue;
                    }
                }
                let pt = FPoint::new(x as f64 + 0.5, py);
                let [dr, dg, db] = prepared.distance3(pt);
                let sr = (dr.signed_pseudo_distance(pt) * inv_range + 0.5).clamp(0.0, 1.0) as f32;
                let sg = (dg.signed_pseudo_distance(pt) * inv_range + 0.5).clamp(0.0, 1.0) as f32;
                let sb = (db.signed_pseudo_distance(pt) * inv_range + 0.5).clamp(0.0, 1.0) as f32;
                msdf.put_pixel(x as u32, y as u32, Rgb([sr, sg, sb]));
            }
        }
        correct_sign_msdf(&mut msdf, &prepared, FillRule::Nonzero);
        // Detect overlapping-contour buried edges and MSDF channel clashes using `true_dist` (A)
        // and unmodified neighbor gradients. Run `fdsm`'s fast (no-distance-check) error
        // correction BEFORE clamping buried-overlap texels to `[a, a, a]` so adjacent clashing
        // texels keep their opposing channel gradients during error correction.
        if error_correction {
            let (has_clash, buried) = scan_msdf_clashes(&msdf, true_dist, inv_range);
            if has_clash {
                let mut cfg = ErrorCorrectionConfig::default();
                cfg.distance_check = DistanceCheckMode::Never;
                correct_error_msdf(&mut msdf, &colored, &prepared, range, &cfg);
            }
            for (x, y, a) in buried {
                msdf.put_pixel(x, y, Rgb([a, a, a]));
            }
        }
        if force_failure == ForcedFailure::NonFinite && width > 0 && height > 0 {
            msdf.put_pixel(0, 0, Rgb([f32::NAN, 0.5, 0.5]));
        }
        msdf
    }));

    match res {
        Ok(msdf) if msdf.as_raw().iter().all(|v| v.is_finite()) => Some(msdf),
        _ => None,
    }
}

#[inline]
fn median3(r: f32, g: f32, b: f32) -> f32 {
    r.min(g).max(r.max(g).min(b))
}

fn sample_bilinear(cell: &Cell, u: f32, v: f32) -> [f32; 4] {
    let w = cell.width;
    let h = cell.height;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;
    let fx = (u - 0.5).clamp(0.0, max_x);
    let fy = (v - 0.5).clamp(0.0, max_y);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let fetch = |x: u32, y: u32| -> [f32; 4] {
        let i = ((y * w + x) * 4) as usize;
        [
            cell.rgba[i] as f32 * (1.0 / 255.0),
            cell.rgba[i + 1] as f32 * (1.0 / 255.0),
            cell.rgba[i + 2] as f32 * (1.0 / 255.0),
            cell.rgba[i + 3] as f32 * (1.0 / 255.0),
        ]
    };

    let c00 = fetch(x0, y0);
    let c10 = fetch(x1, y0);
    let c01 = fetch(x0, y1);
    let c11 = fetch(x1, y1);
    let mut out = [0.0; 4];
    for k in 0..4 {
        let top = c00[k] + (c10[k] - c00[k]) * tx;
        let bot = c01[k] + (c11[k] - c01[k]) * tx;
        out[k] = top + (bot - top) * ty;
    }
    out
}

/// Ink (in device pixels per pixel of edge) added by `raster.rs`'s `max(fill, stroke(2h))` rule
/// (spec 7.2).
#[doc(hidden)]
#[inline]
pub fn ink(h: f32) -> f32 {
    if h <= 0.0 {
        0.0
    } else if h <= 1.0 / 3.0 {
        2.0 * h * h
    } else if h < 1.0 {
        let m = 1.0 - h;
        h - 0.25 * m * m
    } else {
        h
    }
}

/// Clamped `grow` (in device pixels) used by `coverage_with` at `ppem` for cell em size `em`.
#[doc(hidden)]
#[inline]
pub fn grow_with(ppem: f32, em: f32, bold: bool, params: &Params) -> f32 {
    let tpp = (em / ppem.max(1e-6)).max(1e-6);
    let range = params.range / tpp;
    let sharp = if tpp > 1.0 && params.supersample { params.sub_sharp } else { 1.0 };
    let w = darken(ppem);
    let h = w + if bold { FAKE_BOLD_HALF * ppem } else { 0.0 };
    let grow0 = ink(h) + params.weight_bias;
    grow0.min((0.5 * range - 0.5 / sharp).max(0.0))
}

/// Reference shader coverage for one device pixel (spec 7.2).
///
/// `uv` is in cell texels (`0..cell.width`, `0..cell.height`), with texel `(x, y)` centred at
/// `(x + 0.5, y + 0.5)`. `jacobian` is `[du/dx, dv/dx, du/dy, dv/dy]` (columns `dpdx(uv)`, `dpdy(uv)`).
pub fn coverage(cell: &Cell, uv: [f32; 2], jacobian: [f32; 4], bold: bool) -> f32 {
    coverage_with(cell, uv, jacobian, bold, &Params::DEFAULT)
}

#[doc(hidden)]
pub fn coverage_with(
    cell: &Cell,
    uv: [f32; 2],
    jacobian: [f32; 4],
    bold: bool,
    params: &Params,
) -> f32 {
    let det = jacobian[0] * jacobian[3] - jacobian[2] * jacobian[1];
    let tpp = det.abs().sqrt().max(1e-6);
    let ppem = cell.em / tpp;
    let range = params.range / tpp;
    let sharp = if tpp > 1.0 && params.supersample { params.sub_sharp } else { 1.0 };
    let w = darken(ppem);
    let h = w + if bold { FAKE_BOLD_HALF * ppem } else { 0.0 };
    let grow0 = ink(h) + params.weight_bias;
    let grow = grow0.min((0.5 * range - 0.5 / sharp).max(0.0));
    let shift = if range > 1e-6 { grow / range } else { 0.0 };
    let guard = params.guard;

    let cover = |p: [f32; 2]| -> f32 {
        let s = sample_bilinear(cell, p[0], p[1]);
        let mut m = median3(s[0], s[1], s[2]) - 0.5 + shift;
        let t = s[3] - 0.5 + shift;
        if guard > 0.0 {
            m = m.clamp(t - guard, t + guard);
        }
        (0.5 + m * range * sharp).clamp(0.0, 1.0)
    };

    if tpp <= 1.0 || !params.supersample {
        cover(uv)
    } else {
        const OFFSETS: [[f32; 2]; 4] = [
            [0.125, 0.375],
            [-0.375, 0.125],
            [-0.125, -0.375],
            [0.375, -0.125],
        ];
        let mut sum = 0.0;
        for [ox, oy] in OFFSETS {
            let p = [
                uv[0] + jacobian[0] * ox + jacobian[2] * oy,
                uv[1] + jacobian[1] * ox + jacobian[3] * oy,
            ];
            sum += cover(p);
        }
        sum * 0.25
    }
}

fn default_cell_cache() -> &'static Mutex<(u64, HashMap<GlyphKey, Arc<Made>>)> {
    static CACHE: OnceLock<Mutex<(u64, HashMap<GlyphKey, Arc<Made>>)>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new((0, HashMap::new())))
}

fn get_or_generate_cell(
    face: &Face,
    key: GlyphKey,
    params: &Params,
    local: &mut HashMap<GlyphKey, Arc<Made>>,
) -> Arc<Made> {
    if let Some(m) = local.get(&key) {
        return m.clone();
    }
    if params.cell_is_default() {
        let epoch = font_epoch();
        {
            let mut guard = default_cell_cache().lock().expect("cell cache lock");
            if guard.0 != epoch {
                guard.0 = epoch;
                guard.1.clear();
            }
            if let Some(m) = guard.1.get(&key) {
                let cloned = m.clone();
                local.insert(key, cloned.clone());
                return cloned;
            }
        }
        let made = Arc::new(generate_with(face, key.glyph, params));
        {
            let mut guard = default_cell_cache().lock().expect("cell cache lock");
            if guard.0 != epoch {
                guard.0 = epoch;
                guard.1.clear();
            }
            if guard.1.len() >= 4096 {
                guard.1.clear();
            }
            guard.1.insert(key, made.clone());
        }
        local.insert(key, made.clone());
        return made;
    }
    let made = Arc::new(generate_with(face, key.glyph, params));
    local.insert(key, made.clone());
    made
}

/// Reference render of a text run using distance-field cells, matching [`crate::raster`]'s
/// coordinate space, origin, size and clip rules.
pub fn render(text: &str, style: &Style, scale: f64, clip: [f64; 4]) -> Option<Mask> {
    render_with(text, style, scale, clip, &Params::DEFAULT)
}

#[doc(hidden)]
pub fn render_with(
    text: &str,
    style: &Style,
    scale: f64,
    clip: [f64; 4],
    params: &Params,
) -> Option<Mask> {
    let line = shaped(text, style);
    let scale = scale.max(1e-5);
    let ppem = (style.size * scale) as f32;
    let reach = style.size * 2.0;

    let mut cells: HashMap<GlyphKey, Arc<Made>> = HashMap::new();
    struct Placed {
        key: GlyphKey,
        gx: f32,
        gy: f32,
        slant: f32,
        bold: bool,
        q_min_x: f32,
        q_min_y: f32,
        q_max_x: f32,
        q_max_y: f32,
    }

    let mut placed = Vec::with_capacity(line.glyphs.len());
    let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut has_bold = false;

    for glyph in &line.glyphs {
        let x = glyph.x * style.size + f64::from(glyph.before) * style.spacing;
        if x + reach < clip[0] || x - reach > clip[2] {
            continue;
        }
        let key = GlyphKey { face: glyph.face.id, glyph: glyph.id.to_u32() };
        let made = get_or_generate_cell(&glyph.face, key, params, &mut cells);
        let Made::Cell(cell) = made.as_ref() else { continue };

        let gx = (x * scale) as f32;
        let gy = (-glyph.y * style.size * scale) as f32;
        let slant = if glyph.face.fake_italic { FAKE_SLANT } else { 0.0 };
        let bold = glyph.face.fake_bold;
        if bold {
            has_bold = true;
        }

        // Tight outline bounds inside the cell (minus PAD texels on each side) for Mask sizing,
        // sheared around the glyph origin (matching raster.rs:44).
        let pad_em = params.pad as f32 / cell.em;
        let ix0 = (cell.left + pad_em) * ppem;
        let iy0 = (cell.top + pad_em) * ppem;
        let ix1 = (cell.left + cell.width as f32 / cell.em - pad_em) * ppem;
        let iy1 = (cell.top + cell.height as f32 / cell.em - pad_em) * ppem;
        for (lx, ly) in [(ix0, iy0), (ix1, iy0), (ix0, iy1), (ix1, iy1)] {
            let px = gx + lx - ly * slant;
            let py = gy + ly;
            bounds[0] = bounds[0].min(px);
            bounds[1] = bounds[1].min(py);
            bounds[2] = bounds[2].max(px);
            bounds[3] = bounds[3].max(py);
        }

        // Full cell quad bounds in device pixels (where coverage can be non-zero).
        let qx0 = cell.left * ppem;
        let qy0 = cell.top * ppem;
        let qx1 = (cell.left + cell.width as f32 / cell.em) * ppem;
        let qy1 = (cell.top + cell.height as f32 / cell.em) * ppem;
        let mut q = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for (lx, ly) in [(qx0, qy0), (qx1, qy0), (qx0, qy1), (qx1, qy1)] {
            let px = gx + lx - ly * slant;
            let py = gy + ly;
            q[0] = q[0].min(px);
            q[1] = q[1].min(py);
            q[2] = q[2].max(px);
            q[3] = q[3].max(py);
        }

        placed.push(Placed {
            key,
            gx,
            gy,
            slant,
            bold,
            q_min_x: q[0],
            q_min_y: q[1],
            q_max_x: q[2],
            q_max_y: q[3],
        });
    }

    if placed.is_empty() || bounds[0] > bounds[2] {
        return None;
    }

    let grow = 2.0 + f64::from(darken(ppem)) + if has_bold { f64::from(ppem * FAKE_BOLD_FULL) } else { 0.0 };
    let edge = bounds.map(f64::from);
    let (min_x, min_y, max_x, max_y) = (edge[0] - grow, edge[1] - grow, edge[2] + grow, edge[3] + grow);
    let left = (clip[0] * scale).floor().max(min_x.floor());
    let top = (clip[1] * scale).floor().max(min_y.floor());
    let right = (clip[2] * scale).ceil().min(max_x.ceil()).max(left + 1.0);
    let bottom = (clip[3] * scale).ceil().min(max_y.ceil()).max(top + 1.0);
    let (width, height) = ((right - left).clamp(1.0, LIMIT), (bottom - top).clamp(1.0, LIMIT));
    let complete = left <= min_x.floor()
        && left + width >= max_x.ceil()
        && top <= min_y.floor()
        && top + height >= max_y.ceil();
    let (w, h) = (width as u32, height as u32);
    let left_i = left as i32;
    let top_i = top as i32;

    let mut acc = vec![0.0f32; (w * h) as usize];
    for p in &placed {
        let Made::Cell(cell) = cells[&p.key].as_ref() else { continue };
        let tpp = cell.em / ppem;
        let jacobian = [tpp, 0.0, p.slant * tpp, tpp];

        let x_start = ((p.q_min_x.floor() as i32) - left_i).clamp(0, w as i32) as u32;
        let x_end = ((p.q_max_x.ceil() as i32) - left_i).clamp(0, w as i32) as u32;
        let y_start = ((p.q_min_y.floor() as i32) - top_i).clamp(0, h as i32) as u32;
        let y_end = ((p.q_max_y.ceil() as i32) - top_i).clamp(0, h as i32) as u32;

        let inv_ppem = 1.0 / ppem;
        let cw = cell.width as f32;
        let ch = cell.height as f32;

        for iy in y_start..y_end {
            let py = (top_i + iy as i32) as f32 + 0.5;
            let y_em = (py - p.gy) * inv_ppem;
            let v = (y_em - cell.top) * cell.em;
            if v < 0.0 || v > ch {
                continue;
            }
            let row = (iy * w) as usize;
            for ix in x_start..x_end {
                let px = (left_i + ix as i32) as f32 + 0.5;
                let x_em = (px - p.gx) * inv_ppem + y_em * p.slant;
                let u = (x_em - cell.left) * cell.em;
                if u < 0.0 || u > cw {
                    continue;
                }
                let c = coverage_with(cell, [u, v], jacobian, p.bold, params);
                if c > 0.0 {
                    let dst = &mut acc[row + ix as usize];
                    *dst = *dst + c * (1.0 - *dst);
                }
            }
        }
    }

    let alpha = acc.into_iter().map(quantize).collect();
    Some(Mask { left: left_i, top: top_i, width: w, height: h, alpha, complete })
}

struct RasterSink<'a> {
    out: Option<&'a mut Vec<Command>>,
    x: f32,
    y: f32,
    slant: f32,
    bounds: &'a mut [f32; 4],
}

impl RasterSink<'_> {
    fn at(&mut self, x: f32, y: f32) -> Vector {
        let point = Vector::new(self.x + x + y * self.slant, self.y - y);
        self.bounds[0] = self.bounds[0].min(point.x);
        self.bounds[1] = self.bounds[1].min(point.y);
        self.bounds[2] = self.bounds[2].max(point.x);
        self.bounds[3] = self.bounds[3].max(point.y);
        point
    }
}

impl PathSink for RasterSink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.at(x, y);
        if let Some(out) = self.out.as_mut() {
            out.push(Command::MoveTo(p));
        }
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.at(x, y);
        if let Some(out) = self.out.as_mut() {
            out.push(Command::LineTo(p));
        }
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (c, p) = (self.at(cx, cy), self.at(x, y));
        if let Some(out) = self.out.as_mut() {
            out.push(Command::QuadTo(c, p));
        }
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let (a, b, p) = (self.at(ax, ay), self.at(bx, by), self.at(x, y));
        if let Some(out) = self.out.as_mut() {
            out.push(Command::CurveTo(a, b, p));
        }
    }
    fn close(&mut self) {
        if let Some(out) = self.out.as_mut() {
            out.push(Command::Close);
        }
    }
}

/// Exact supersampled outset reference (spec 15, test 2).
///
/// `half` is `[plain, fake_bold]` stroke half-width in device pixels. With `n = 1` and
/// `half = [darken(ppem), darken(ppem) + 0.015 * ppem]`, this reproduces `crate::raster`.
#[doc(hidden)]
pub fn outset(
    text: &str,
    style: &Style,
    scale: f64,
    clip: [f64; 4],
    half: [f32; 2],
    n: u32,
) -> Option<Mask> {
    let n = n.max(1);
    let line = shaped(text, style);
    let scale = scale.max(1e-5);
    let ppem = (style.size * scale) as f32;
    let reach = style.size * 2.0;

    let (mut fill, mut bold) = (Vec::new(), Vec::new());
    let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut has_bold = false;

    if n == 1 {
        for glyph in &line.glyphs {
            let x = glyph.x * style.size + f64::from(glyph.before) * style.spacing;
            if x + reach < clip[0] || x - reach > clip[2] {
                continue;
            }
            let Some(outline) = glyph.face.font.outline_glyphs().get(glyph.id) else { continue };
            let mut memory = vec![0; outline.required_memory_size()];
            let out = if glyph.face.fake_bold {
                has_bold = true;
                &mut bold
            } else {
                &mut fill
            };
            let mut sink = RasterSink {
                out: Some(out),
                x: (x * scale) as f32,
                y: (-glyph.y * style.size * scale) as f32,
                slant: if glyph.face.fake_italic { FAKE_SLANT } else { 0.0 },
                bounds: &mut bounds,
            };
            let options = DrawOptions::new().with_ppem(Some(ppem));
            let _ = outline.draw(&options, DrawMemory::from(&mut memory[..]), &mut sink);
        }
    } else {
        let scale_n = scale * f64::from(n);
        let ppem_n = (style.size * scale_n) as f32;
        let mut dummy_bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for glyph in &line.glyphs {
            let x = glyph.x * style.size + f64::from(glyph.before) * style.spacing;
            if x + reach < clip[0] || x - reach > clip[2] {
                continue;
            }
            let Some(outline) = glyph.face.font.outline_glyphs().get(glyph.id) else { continue };
            let mut memory = vec![0; outline.required_memory_size()];
            let slant = if glyph.face.fake_italic { FAKE_SLANT } else { 0.0 };
            let mut bsink = RasterSink {
                out: None,
                x: (x * scale) as f32,
                y: (-glyph.y * style.size * scale) as f32,
                slant,
                bounds: &mut bounds,
            };
            let _ = outline.draw(
                &DrawOptions::new().with_ppem(Some(ppem)),
                DrawMemory::from(&mut memory[..]),
                &mut bsink,
            );
            let out = if glyph.face.fake_bold {
                has_bold = true;
                &mut bold
            } else {
                &mut fill
            };
            let mut sink = RasterSink {
                out: Some(out),
                x: (x * scale_n) as f32,
                y: (-glyph.y * style.size * scale_n) as f32,
                slant,
                bounds: &mut dummy_bounds,
            };
            let _ = outline.draw(
                &DrawOptions::new().with_ppem(Some(ppem_n)),
                DrawMemory::from(&mut memory[..]),
                &mut sink,
            );
        }
    }

    if bounds[0] > bounds[2] {
        return None;
    }

    let grow = 2.0 + f64::from(darken(ppem)) + if has_bold { f64::from(ppem * FAKE_BOLD_FULL) } else { 0.0 };
    let edge = bounds.map(f64::from);
    let (min_x, min_y, max_x, max_y) = (edge[0] - grow, edge[1] - grow, edge[2] + grow, edge[3] + grow);
    let left = (clip[0] * scale).floor().max(min_x.floor());
    let top = (clip[1] * scale).floor().max(min_y.floor());
    let right = (clip[2] * scale).ceil().min(max_x.ceil()).max(left + 1.0);
    let bottom = (clip[3] * scale).ceil().min(max_y.ceil()).max(top + 1.0);
    let (width, height) = ((right - left).clamp(1.0, LIMIT), (bottom - top).clamp(1.0, LIMIT));
    let complete = left <= min_x.floor()
        && left + width >= max_x.ceil()
        && top <= min_y.floor()
        && top + height >= max_y.ceil();
    let (w, h) = (width as u32, height as u32);
    let (sw, sh) = (w * n, h * n);
    let nf = n as f32;
    let offset = Vector::new(-(left as f32) * nf, -(top as f32) * nf);

    let mut hi = vec![0u8; (sw * sh) as usize];
    let paint = |path: &[Command], style: Paint, into: &mut [u8]| {
        Filler::new(path)
            .style(style)
            .format(Format::Alpha)
            .size(sw, sh)
            .offset(offset)
            .render_into(into, None);
    };

    if !fill.is_empty() {
        paint(&fill, Paint::Fill(Fill::NonZero), &mut hi);
        if half[0] > 0.0 {
            let mut edge = vec![0u8; hi.len()];
            paint(&fill, Paint::Stroke(Stroke::new(half[0] * 2.0 * nf)), &mut edge);
            for (v, b) in hi.iter_mut().zip(edge) {
                *v = (*v).max(b);
            }
        }
    }
    if !bold.is_empty() {
        let mut solid = vec![0u8; hi.len()];
        paint(&bold, Paint::Fill(Fill::NonZero), &mut solid);
        if half[1] > 0.0 {
            let mut edge = vec![0u8; hi.len()];
            paint(&bold, Paint::Stroke(Stroke::new(half[1] * 2.0 * nf)), &mut edge);
            for ((v, a), b) in hi.iter_mut().zip(solid).zip(edge) {
                *v = (*v).max(a).max(b);
            }
        } else {
            for (v, a) in hi.iter_mut().zip(solid) {
                *v = (*v).max(a);
            }
        }
    }

    let alpha = if n == 1 {
        hi
    } else {
        let mut out = vec![0u8; (w * h) as usize];
        let inv_nn = 1.0 / (nf * nf);
        let sw_u = sw as usize;
        let nu = n as usize;
        for y in 0..h as usize {
            let sy0 = y * nu;
            for x in 0..w as usize {
                let sx0 = x * nu;
                let mut sum = 0u32;
                for dy in 0..nu {
                    let row = (sy0 + dy) * sw_u + sx0;
                    for dx in 0..nu {
                        sum += u32::from(hi[row + dx]);
                    }
                }
                out[y * w as usize + x] = (sum as f32 * inv_nn).round() as u8;
            }
        }
        out
    };

    Some(Mask { left: left as i32, top: top as i32, width: w, height: h, alpha, complete })
}

/// Returns the `Face.id` of every glyph produced by `shape::shaped` (test helper for R0 finding 6).
#[doc(hidden)]
pub fn shaped_face_ids(text: &str, style: &Style) -> Vec<u32> {
    shaped(text, style).glyphs.iter().map(|g| g.face.id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect_commands(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<Command> {
        vec![
            Command::MoveTo(Vector::new(x0, y0)),
            Command::LineTo(Vector::new(x1, y0)),
            Command::LineTo(Vector::new(x1, y1)),
            Command::LineTo(Vector::new(x0, y1)),
            Command::Close,
        ]
    }

    #[test]
    fn error_correction_gates_buried_overlap_pass_and_runs_before_clamping() {
        // Two overlapping same-winding rectangles form a NonZero union (a plus shape) with
        // buried contour edges inside the `[0.3, 0.7] x [0.3, 0.7]` intersection.
        let mut commands = rect_commands(0.0, 0.3, 1.0, 0.7);
        commands.extend(rect_commands(0.3, 0.0, 0.7, 1.0));
        let outline = Outline { commands, bounds: [0.0, 0.0, 1.0, 1.0], segments: 8 };

        let p_off = Params { error_correction: false, ..Params::DEFAULT };
        let p_on = Params { error_correction: true, ..Params::DEFAULT };
        let Made::Cell(cell_off) = generate_from_outline(&outline, &p_off) else {
            panic!("expected cell with error_correction=false");
        };
        let Made::Cell(cell_on) = generate_from_outline(&outline, &p_on) else {
            panic!("expected cell with error_correction=true");
        };

        let buried_count = |cell: &Cell| -> usize {
            cell.rgba
                .chunks_exact(4)
                .filter(|px| {
                    let r = px[0] as f32 / 255.0;
                    let g = px[1] as f32 / 255.0;
                    let b = px[2] as f32 / 255.0;
                    let a = px[3] as f32 / 255.0;
                    let m = median3(r, g, b);
                    let min_c = r.min(g).min(b);
                    (a > 0.5625 && (a - m) > 0.05 && min_c < 0.5)
                        || ((m > 0.5) != (a > 0.5) && (a - 0.5).abs() > 0.05)
                })
                .count()
        };

        assert!(
            buried_count(&cell_off) > 0,
            "error_correction=false must leave buried-overlap texels unmodified"
        );
        assert_eq!(
            buried_count(&cell_on),
            0,
            "error_correction=true must clean every buried-overlap texel"
        );
        assert_ne!(cell_off.rgba, cell_on.rgba);

        // Scanning must not mutate a buried texel (min_c = 0.49) before `correct_error_msdf`
        // inspects its opposing gradient against an adjacent clashing texel (min_c = 0.51).
        let mut msdf = ImageBuffer::<Rgb<f32>, Vec<f32>>::new(2, 1);
        let p0 = Rgb([0.49, 0.85, 0.49]);
        let p1 = Rgb([0.85, 0.51, 0.85]);
        msdf.put_pixel(0, 0, p0);
        msdf.put_pixel(1, 0, p1);
        let true_dist = [200u8, 170u8]; // a0 ~= 0.784 (> 0.5625), a1 ~= 0.667
        let (has_clash, buried) = scan_msdf_clashes(&msdf, &true_dist, 1.0 / f64::from(RANGE));
        assert!(has_clash);
        assert_eq!(buried.len(), 1);
        assert_eq!((buried[0].0, buried[0].1), (0, 0));
        assert_eq!(*msdf.get_pixel(0, 0), p0, "buried texel must remain untouched until after correct_error_msdf");
        assert_eq!(*msdf.get_pixel(1, 0), p1);
    }
}
