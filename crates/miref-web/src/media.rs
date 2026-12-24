//! Text rasterisation (`ref_text::raster_run`), LOD calculation (`ref_canvas::assets::lod_side`),
//! image decoding for TIFF/QOI (`image`), and font registration (`ref_text::add_font`).
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, imageops::FilterType};
use std::io::Cursor;

const MAX_DECODE_DIM: u32 = 16_384;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
/// Wide clip in layout pixels. The rasterizer caps each output dimension at 4096 px.
const WIDE_TEXT_CLIP: [f64; 4] = [-1e6, -1e6, 1e6, 1e6];

/// Raster data matching the tagged run in `web/src/api.ts`.
pub struct TextRasterData {
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub data: Vec<u8>,
    pub rgba: bool,
    pub ppem_range: [f32; 2],
}

/// Straight RGBA8 pixels matching `Rgba` in `web/src/api.ts`.
pub struct RgbaData {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Rasterise a run into an outline mask or premultiplied RGBA with baked outline RGB.
#[allow(clippy::too_many_arguments)]
pub fn raster_text(
    text: &str,
    family: &str,
    size: f64,
    weight: f64,
    italic: bool,
    spacing: f64,
    scale: f64,
    color: Option<u32>,
    device_ppem: Option<f32>,
) -> Option<TextRasterData> {
    if text.is_empty()
        || !size.is_finite()
        || size <= 0.0
        || !spacing.is_finite()
        || !scale.is_finite()
        || scale <= 0.0
    {
        return None;
    }
    let style = text_style(family, size, weight, italic, spacing);
    let color = color.unwrap_or(u32::MAX);
    let rgb = [(color >> 24) as u8, (color >> 16) as u8, (color >> 8) as u8];
    let ppem = device_ppem.filter(|ppem| ppem.is_finite() && *ppem > 0.0)
        .unwrap_or_else(|| (size * scale) as f32);
    let (run, ppem_range) = ref_text::raster_run_with_ppem(text, &style, scale, WIDE_TEXT_CLIP, rgb, ppem)?;
    let (width, height, left, top, data, rgba) =
        match run {
            ref_text::RasterRun::Mask(mask) => (mask.width, mask.height, mask.left, mask.top, mask.alpha, false),
            ref_text::RasterRun::Rgba(run) => (run.width, run.height, run.left, run.top, run.rgba, true),
        };
    Some(TextRasterData { width, height, left, top, data, rgba, ppem_range })
}

fn text_style(family: &str, size: f64, weight: f64, italic: bool, spacing: f64) -> ref_text::Style {
    let weight = if weight.is_finite() && weight > 0.0 {
        weight.round().clamp(1.0, 1000.0) as u16
    } else {
        400
    };
    ref_text::Style { family: family.to_owned(), size, weight, italic, spacing }
}

/// Compute the decoded texture side length using the shared desktop rule.
pub fn lod_side(w: f64, h: f64, scale: f64, previous: u32, dpr: f64, native: u32) -> u32 {
    if !w.is_finite() || !h.is_finite() || !scale.is_finite() || !dpr.is_finite() {
        return 1;
    }
    ref_canvas::assets::lod_side(w.max(0.0), h.max(0.0), scale.max(0.0), previous, dpr.max(0.0), native.max(1))
}

#[cfg(not(feature = "embed"))]
fn full_decode(bytes: &[u8]) -> Option<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(ori) = orientation {
        img.apply_orientation(ori);
    }
    Some(img)
}

/// Decode TIFF, QOI (and any format enabled in the workspace `image` crate) into RGBA8 pixels,
/// downscaling to `max_side` when `max_side > 0`.
pub fn decode_image(bytes: &[u8], max_side: u32) -> Option<RgbaData> {
    if bytes.is_empty() {
        return None;
    }
    #[cfg(feature = "embed")]
    let mut img = ref_core::embed::decode(bytes)?;
    #[cfg(not(feature = "embed"))]
    let mut img = full_decode(bytes)?;
    if max_side > 0 {
        let side = max_side.clamp(1, MAX_DECODE_DIM);
        if img.width() > side || img.height() > side {
            img = img.resize(side, side, FilterType::Triangle);
        }
    }
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(RgbaData { width, height, data: rgba.into_raw() })
}

/// Register an additional TTF/OTF font face with `ref_text`.
pub fn add_font(ttf: &[u8]) {
    if !ttf.is_empty() {
        ref_text::add_font(ttf.to_vec());
    }
}

// ---- Glyph bridge (sharp text): one atlas, per-node live keys, a frame deadline ----

use ref_text::atlas::{Atlas, Lookup, PageKind, Place, Upload, WEB_BITMAP_PAGES};
use ref_text::emoji::{BitmapKey, bitmap_candidates};
use ref_text::field::{self, GlyphKey, PAGE};
use ref_text::quads::{RunGlyph, quad, run_glyphs};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Default soft page count (desktop web); `glyph_frame` lowers it on phones.
const DEFAULT_PAGES: usize = 4;

#[cfg(target_arch = "wasm32")]
fn now_ms() -> f64 { js_sys::Date::now() }
#[cfg(not(target_arch = "wasm32"))]
fn now_ms() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Six vertices per glyph, each with nine floats. Page and kind arrays follow glyph paint order.
pub struct GlyphRunData {
    pub verts: Vec<f32>,
    pub pages: Vec<u16>,
    pub kinds: Vec<u8>,
    pub pending: bool,
}

impl GlyphRunData {
    fn push(&mut self, glyph: &RunGlyph, place: &Place, size: f64, origin: [f64; 2], [r, g, b, a]: [f32; 4]) {
        for v in quad(glyph, place, size as f32, origin.map(|v| v as f32)) {
            self.verts.extend_from_slice(&[v.x, v.y, v.u, v.v, v.em, r, g, b, a]);
        }
        self.pages.push(place.page);
        self.kinds.push(u8::from(place.kind == PageKind::Bitmap));
    }
}

pub struct GlyphStatsData {
    pub glyphs: usize,
    pub pages: usize,
    pub plain: usize,
    pub evicted: u64,
    pub page_size: u32,
    pub range: f32,
    pub guard: f32,
    pub weight_bias: f32,
    pub bitmap_pages: usize,
}

#[derive(Default)]
struct NodeState {
    keys: HashSet<GlyphKey>,
    bitmaps: HashMap<(GlyphKey, u64), BitmapUse>,
}

#[derive(Clone, Copy)]
struct BitmapUse {
    target: BitmapKey,
    active: Option<(BitmapKey, Place)>,
}

struct Bridge {
    atlas: Atlas,
    soft_pages: usize,
    /// Added to `Atlas::epoch` when `glyph_frame` swaps the atlas for one with another page count.
    epoch_base: u64,
    /// Last `atlas.epoch()` reconciled with `nodes` / `rebuilding` / `Atlas::sync_fonts`.
    atlas_epoch: u64,
    nodes: HashMap<u32, NodeState>,
    /// Previous key set of a node mid-rebuild (from run 0 until the next node or end of frame)
    /// so later runs' already-placed glyphs stay live while earlier runs insert missing cells.
    rebuilding: Option<(u32, NodeState)>,
    synced: bool,
    deadline: f64,
}

impl Bridge {
    fn new() -> Self {
        let atlas = Atlas::with_bitmap_pages(DEFAULT_PAGES, WEB_BITMAP_PAGES);
        let atlas_epoch = atlas.epoch();
        Bridge {
            atlas,
            soft_pages: DEFAULT_PAGES,
            epoch_base: 0,
            atlas_epoch,
            nodes: HashMap::new(),
            rebuilding: None,
            synced: true,
            deadline: f64::NEG_INFINITY,
        }
    }

    /// Reconciles with a `font_epoch()` change inside `Atlas`, dropping stale node key sets and queued uploads.
    fn reconcile_epoch(&mut self) {
        if self.atlas.epoch() != self.atlas_epoch {
            self.nodes.clear();
            self.rebuilding = None;
            self.atlas.set_live(HashSet::new());
            self.atlas.set_live_bitmaps(HashSet::new());
            self.atlas_epoch = self.atlas.epoch();
            self.synced = true;
        }
    }

    fn sync_live(&mut self) {
        if !self.synced {
            let mut live = HashSet::new();
            let mut bitmaps = HashSet::new();
            let add = |state: &NodeState, live: &mut HashSet<GlyphKey>, bitmaps: &mut HashSet<BitmapKey>| {
                live.extend(state.keys.iter().copied());
                for use_ in state.bitmaps.values() {
                    bitmaps.insert(use_.target);
                    if let Some((key, _)) = use_.active { bitmaps.insert(key); }
                }
            };
            for state in self.nodes.values() { add(state, &mut live, &mut bitmaps); }
            self.atlas.set_live(live);
            self.atlas.set_live_bitmaps(bitmaps);
            self.atlas_epoch = self.atlas.epoch();
            self.synced = true;
        }
    }

    fn bitmap_use(&mut self, node_id: u32, glyph: &RunGlyph, size: f64, ppem: f32) -> Option<BitmapUse> {
        // Runs at the same layout size share the same device ppem within this node.
        let id = (glyph.key, size.to_bits());
        if let Some(used) = self.nodes[&node_id].bitmaps.get(&id) {
            return Some(*used);
        }
        let previous = self.rebuilding.as_ref().filter(|(node, _)| *node == node_id)
            .and_then(|(_, state)| state.bitmaps.get(&id))
            .and_then(|used| used.active);
        for candidate in bitmap_candidates(&glyph.face, glyph.key.glyph, ppem) {
            let key = candidate.key;
            let found = match self.atlas.lookup_bitmap(key) {
                Lookup::Missing if now_ms() < self.deadline => {
                    let cell = candidate.decode();
                    if cell.is_some() { self.atlas.protect_bitmap(key); }
                    self.atlas.insert_bitmap(key, cell)
                }
                found => found,
            };
            let active = match found {
                Lookup::Ready(place) => Some((key, place)),
                Lookup::Missing => previous,
                Lookup::Empty => continue,
            };
            self.atlas.protect_bitmap(key);
            let used = BitmapUse { target: key, active };
            self.nodes.get_mut(&node_id).expect("node state exists").bitmaps.insert(id, used);
            self.synced = false;
            return Some(used);
        }
        None
    }
}

thread_local! {
    static BRIDGE: RefCell<Bridge> = RefCell::new(Bridge::new());
}

/// Starts a frame: sets the generation deadline and the soft page count (a change swaps in a fresh atlas).
pub fn glyph_frame(budget_ms: f64, soft_pages: Option<usize>) {
    BRIDGE.with(|b| {
        let mut b = b.borrow_mut();
        let budget = if budget_ms.is_finite() { budget_ms.max(0.0) } else { 0.0 };
        b.deadline = now_ms() + budget;
        if b.rebuilding.take().is_some() {
            b.synced = false;
        }
        if let Some(n) = soft_pages.map(|n| n.clamp(1, 16)) {
            if n != b.soft_pages {
                b.epoch_base += b.atlas.epoch() + 1;
                b.atlas = Atlas::with_bitmap_pages(n, WEB_BITMAP_PAGES);
                b.soft_pages = n;
                b.atlas_epoch = b.atlas.epoch();
                b.nodes.clear();
                b.rebuilding = None;
                b.synced = true;
                return;
            }
        }
        b.reconcile_epoch();
        b.sync_live();
    });
}

fn premultiplied(color: u32) -> [f32; 4] {
    let a = (color & 0xff) as f32 / 255.0;
    let c = |shift: u32| ((color >> shift) & 0xff) as f32 / 255.0 * a;
    [c(24), c(16), c(8), a]
}

/// Vertex data for one run; records the run's glyph keys as live for `node_id` (`run_index == 0` replaces the
/// node's set). Glyphs not yet made when the frame deadline passes are left out and `pending` is set.
#[allow(clippy::too_many_arguments)]
pub fn glyph_run(
    node_id: u32,
    run_index: u32,
    text: &str,
    family: &str,
    size: f64,
    weight: f64,
    italic: bool,
    spacing: f64,
    x: f64,
    baseline: f64,
    color: u32,
    device_ppem: f64,
) -> Option<GlyphRunData> {
    BRIDGE.with(|b| {
        let mut b = b.borrow_mut();
        b.reconcile_epoch();
        if run_index == 0 {
            let had_rebuilding = b.rebuilding.take().is_some();
            if let Some(prev) = b.nodes.remove(&node_id) {
                if !prev.keys.is_empty() || !prev.bitmaps.is_empty() {
                    b.rebuilding = Some((node_id, prev));
                }
                b.synced = false;
            } else if had_rebuilding {
                b.synced = false;
            }
        } else if b.rebuilding.as_ref().is_some_and(|(id, _)| *id != node_id) {
            b.rebuilding = None;
            b.synced = false;
        }
        if text.is_empty()
            || !size.is_finite()
            || size <= 0.0
            || !spacing.is_finite()
            || !x.is_finite()
            || !baseline.is_finite()
        {
            return None;
        }
        let style = text_style(family, size, weight, italic, spacing);
        let glyphs = run_glyphs(text, &style);
        b.nodes.entry(node_id).or_default();
        for glyph in &glyphs {
            if b.nodes.get_mut(&node_id).unwrap().keys.insert(glyph.key) {
                b.atlas.protect_glyph(glyph.key);
                b.synced = false;
            }
        }
        let color = premultiplied(color);
        let ppem = if device_ppem.is_finite() && device_ppem > 0.0 { device_ppem } else { size };
        let ppem = ppem.min(f64::from(u16::MAX)) as f32;
        let mut out = GlyphRunData {
            verts: Vec::with_capacity(glyphs.len() * 54),
            pages: Vec::new(),
            kinds: Vec::new(),
            pending: false,
        };
        for glyph in &glyphs {
            if let Some(used) = b.bitmap_use(node_id, glyph, size, ppem) {
                out.pending |= used.active.is_none_or(|(key, _)| key != used.target);
                if let Some((_, place)) = used.active {
                    out.push(glyph, &place, size, [x, baseline], [color[3]; 4]);
                    continue;
                }
            }
            let place = match b.atlas.lookup(glyph.key) {
                Lookup::Ready(place) => place,
                Lookup::Empty => continue,
                Lookup::Missing => {
                    if now_ms() >= b.deadline {
                        out.pending = true;
                        continue;
                    }
                    match b.atlas.insert(glyph.key, field::generate(&glyph.face, glyph.key.glyph)) {
                        Lookup::Ready(place) => place,
                        _ => continue,
                    }
                }
            };
            out.push(glyph, &place, size, [x, baseline], color);
        }
        Some(out)
    })
}

pub fn glyph_drop_node(node_id: u32) {
    BRIDGE.with(|b| {
        let mut b = b.borrow_mut();
        b.reconcile_epoch();
        let dropped_node = b.nodes.remove(&node_id).is_some();
        let dropped_rebuilding = b.rebuilding.as_ref().is_some_and(|(id, _)| *id == node_id);
        if dropped_rebuilding {
            b.rebuilding = None;
        }
        if dropped_node || dropped_rebuilding {
            b.synced = false;
        }
    });
}

pub fn glyph_clear_nodes() {
    BRIDGE.with(|b| {
        let mut b = b.borrow_mut();
        b.reconcile_epoch();
        b.nodes.clear();
        b.rebuilding = None;
        b.synced = false;
        b.sync_live();
    });
}

pub fn glyph_uploads() -> Vec<Upload> {
    BRIDGE.with(|b| {
        let mut b = b.borrow_mut();
        b.reconcile_epoch();
        if b.rebuilding.take().is_some() {
            b.synced = false;
        }
        b.sync_live();
        b.atlas.take_uploads()
    })
}

pub fn glyph_epoch() -> f64 {
    BRIDGE.with(|b| {
        let mut b = b.borrow_mut();
        // Raster mode also observes late font loads, even when no glyph frame runs between them.
        b.reconcile_epoch();
        (b.epoch_base + b.atlas.epoch()) as f64
    })
}

pub fn glyph_reset() {
    BRIDGE.with(|b| {
        let mut b = b.borrow_mut();
        b.atlas.reset();
        b.atlas_epoch = b.atlas.epoch();
        b.nodes.clear();
        b.rebuilding = None;
        b.synced = true;
    });
}

pub fn glyph_stats() -> GlyphStatsData {
    BRIDGE.with(|b| {
        let mut b = b.borrow_mut();
        b.reconcile_epoch();
        let s = b.atlas.stats();
        GlyphStatsData {
            glyphs: s.glyphs,
            pages: s.pages,
            plain: s.plain,
            evicted: s.evicted,
            page_size: PAGE,
            range: field::RANGE,
            guard: field::GUARD,
            weight_bias: field::WEIGHT_BIAS,
            bitmap_pages: s.bitmap_pages,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serialises tests touching process-global `ref_text` font epoch and thread-local `BRIDGE`.
    static GLYPH_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn glyph_bridge_run_budget_live_set_and_uploads() {
        let _guard = GLYPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let run = |node, idx, text: &str, size| glyph_run(node, idx, text, "Open Sans", size, 400.0, false, 0.0, 10.0, 20.0, 0xff80_0080, size).unwrap();
        glyph_reset();
        // zero budget: nothing is made, the run is pending
        glyph_frame(0.0, Some(1));
        let r = run(1, 0, "Ab", 24.0);
        assert!(r.pending && r.verts.is_empty());
        // generous budget: 6 vertices x 9 floats per glyph, run offset and premultiplied colour applied
        glyph_frame(5000.0, None);
        let r = run(1, 0, "Ab", 24.0);
        assert!(!r.pending);
        assert_eq!((r.verts.len(), r.pages.len()), (108, 2));
        assert!(r.verts[0] > 5.0 && r.verts[0] < 40.0 && r.verts[1] > -10.0 && r.verts[1] < 20.0);
        let (a, g) = (128.0 / 255.0, 0.0);
        assert!((r.verts[8] - a).abs() < 1e-6 && (r.verts[7] - g).abs() < 1e-6);
        assert!((r.verts[5] - a).abs() < 1e-6, "red 0xff premultiplied by alpha");
        // uploads drain once
        assert!(!glyph_uploads().is_empty());
        assert!(glyph_uploads().is_empty());
        // the retained node's glyphs survive another node filling the single soft page
        let kept = glyph_stats().glyphs;
        for n in 0..8u32 {
            let text: String = (0..40).map(|i| char::from_u32(0x4e00 + n * 40 + i).unwrap()).collect();
            run(100 + n, 0, &text, 24.0);
            glyph_drop_node(100 + n);
        }
        assert!(glyph_stats().glyphs >= kept);
        let again = run(1, 0, "Ab", 24.0);
        assert_eq!(again.verts, r.verts, "live glyphs stay in place");
        glyph_clear_nodes();
    }

    #[test]
    fn glyph_bridge_keeps_a_bitmap_until_its_replacement_is_ready_and_reuses_the_strike() {
        let _guard = GLYPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        add_font(include_bytes!("../../ref-text/tests/fixtures/emoji/sbix.ttc"));
        let run = |ppem| {
            glyph_run(
                1, 0, "\u{e000}", "MiRef Sbix Fixture", 16.0, 400.0, false, 0.0, 0.0, 20.0,
                0x4080_2080, ppem,
            ).unwrap()
        };
        glyph_reset();
        glyph_frame(5000.0, Some(2));
        let small = run(16.0);
        assert!(!small.pending);
        assert_eq!(small.kinds, [1]);
        assert_eq!(small.verts[4], 16.0);
        let small_upload = glyph_uploads().pop().expect("small strike uploaded");
        assert_eq!(small_upload.kind, PageKind::Bitmap);
        assert_eq!((small_upload.width, small_upload.height), (4, 4));

        glyph_frame(0.0, None);
        let pending = run(24.0);
        assert!(pending.pending);
        assert_eq!(pending.verts, small.verts);
        assert!(glyph_uploads().is_empty());

        glyph_frame(5000.0, None);
        let large = run(24.0);
        assert!(!large.pending);
        assert_eq!(large.verts[4], 32.0);
        let large_upload = glyph_uploads().pop().expect("large strike uploaded");
        assert_eq!((large_upload.width, large_upload.height), (5, 3));
        assert_eq!(glyph_stats().glyphs, 1, "superseded strike released");

        glyph_frame(5000.0, None);
        assert_eq!(run(30.0).verts, large.verts);
        assert!(glyph_uploads().is_empty(), "same strike reused");
        glyph_reset();
    }

    #[test]
    fn multi_run_node_rebuild_does_not_evict_later_runs() {
        let _guard = GLYPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let run = |node, idx, text: &str| {
            glyph_run(node, idx, text, "Open Sans", 24.0, 400.0, false, 0.0, 0.0, 20.0, 0xffff_ffff, 24.0).unwrap()
        };
        glyph_reset();
        glyph_frame(5000.0, Some(1));

        // Node 1 has two runs: run 0 ("A") and run 1 (many distinct glyphs that stay live).
        let run1_text: String = "BCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789".into();
        run(1, 0, "A");
        let before_run1 = run(1, 1, &run1_text);
        assert!(!before_run1.pending && !before_run1.verts.is_empty());

        // Fill the single soft page with live glyphs on node 2 until adding more spills to page 2
        // (leaving page 0 completely packed with live glyphs and zero non-live victims).
        let mut filler_idx = 0u32;
        let mut code = 0x00c0u32;
        while glyph_stats().pages < 2 && filler_idx < 40 {
            let chunk: String = (0..24)
                .filter_map(|_| {
                    let c = char::from_u32(code);
                    code += 1;
                    c
                })
                .collect();
            run(2, filler_idx, &chunk);
            filler_idx += 1;
        }
        assert!(glyph_stats().pages >= 1);
        let evicted_before = glyph_stats().evicted;
        let _ = glyph_uploads();

        // Rebuild node 1: add a brand-new character in run 0 (not in the atlas yet).
        // Run 1's keys must stay protected while run 0 inserts missing glyphs.
        glyph_frame(5000.0, None);
        let rebuilt0 = run(1, 0, "A\u{03a9}");
        assert!(!rebuilt0.pending);
        assert_eq!(glyph_stats().evicted, evicted_before, "run 0 must not evict node 1's later run");
        let _ = glyph_uploads();

        // Now run 1 rebuilds: every glyph must still be cached in the exact same slots (zero new uploads).
        let after_run1 = run(1, 1, &run1_text);
        assert_eq!(after_run1.verts, before_run1.verts, "run 1 glyphs stayed in place");
        assert_eq!(after_run1.pages, before_run1.pages);
        assert!(glyph_uploads().is_empty(), "no re-generation uploads for run 1");

        // End of frame cleared temporary rebuilding stash.
        BRIDGE.with(|b| assert!(b.borrow().rebuilding.is_none()));
        glyph_clear_nodes();
    }

    #[test]
    fn font_epoch_and_soft_pages_sync_atlas_and_clear_nodes_at_frame_start() {
        let _guard = GLYPH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let run = |node, text: &str| {
            glyph_run(node, 0, text, "Open Sans", 24.0, 400.0, false, 0.0, 0.0, 20.0, 0xffff_ffff, 24.0).unwrap()
        };
        glyph_reset();
        glyph_frame(5000.0, Some(2));

        // Populate node 1 and deliberately leave its uploads queued (not drained yet).
        let r = run(1, "Hi");
        assert!(!r.pending && !r.verts.is_empty());
        assert!(glyph_stats().glyphs > 0);
        let epoch_before = glyph_epoch();

        // Registering a font bumps font_epoch(); even with no text nodes drawn on the next frame,
        // glyph_frame must sync the atlas, drop queued pre-addFont uploads, and clear b.nodes.
        add_font(b"not-a-real-font");
        glyph_frame(5000.0, None);
        assert!(glyph_epoch() > epoch_before);
        assert!(glyph_uploads().is_empty(), "pre-addFont uploads must be cleared at frame start");
        let st = glyph_stats();
        assert_eq!((st.glyphs, st.pages), (0, 0), "atlas must be empty after font epoch sync");
        BRIDGE.with(|b| assert!(b.borrow().nodes.is_empty(), "stale node keys must be cleared"));

        let cleared_epoch = glyph_epoch();
        add_font(b"another-invalid-font");
        let raster_epoch = glyph_epoch();
        add_font(b"one-more-invalid-font");
        assert!(raster_epoch > cleared_epoch && glyph_epoch() > raster_epoch);

        // Changing soft_pages must also clear b.nodes and swap in an empty atlas.
        let r2 = run(2, "Ok");
        assert!(!r2.pending && !r2.verts.is_empty());
        let epoch_before_swap = glyph_epoch();
        glyph_frame(5000.0, Some(1));
        assert!(glyph_epoch() > epoch_before_swap);
        assert!(glyph_uploads().is_empty());
        let st2 = glyph_stats();
        assert_eq!((st2.glyphs, st2.pages), (0, 0));
        BRIDGE.with(|b| assert!(b.borrow().nodes.is_empty(), "node keys cleared on soft_pages change"));
    }

    #[test]
    fn rasters_non_empty_mask_and_rejects_bad_inputs() {
        let mask = raster_text("Aa", "Open Sans", 24.0, 400.0, false, 0.0, 2.0, None, None).expect("mask");
        assert!(!mask.rgba && mask.width > 0 && mask.height > 0);
        assert_eq!(mask.data.len(), (mask.width * mask.height) as usize);
        assert!(mask.data.iter().any(|&a| a > 0));

        assert!(raster_text("", "Open Sans", 24.0, 400.0, false, 0.0, 2.0, None, None).is_none());
        assert!(raster_text("Aa", "Open Sans", f64::NAN, 400.0, false, 0.0, 2.0, None, None).is_none());
        assert!(raster_text("Aa", "Open Sans", 24.0, 400.0, false, 0.0, 0.0, None, None).is_none());
    }

    #[test]
    fn decodes_qoi_and_downscales() {
        // Encode a small 8x4 QOI image and decode it back via decode_image.
        let img = image::RgbaImage::from_pixel(8, 4, image::Rgba([20, 120, 220, 255]));
        let mut buf = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img).write_to(&mut buf, image::ImageFormat::Qoi).unwrap();

        let full = decode_image(buf.get_ref(), 0).expect("qoi decoded");
        assert_eq!((full.width, full.height), (8, 4));
        assert_eq!(&full.data[..4], &[20, 120, 220, 255]);

        let small = decode_image(buf.get_ref(), 4).expect("qoi downscaled");
        assert_eq!((small.width, small.height), (4, 2));
        assert!(decode_image(b"not an image", 100).is_none());
    }
}
