//! Offscreen field-mode composite golden tests (`styles_1x.png`, `zooms.png`).
//! Re-record with `REF_CANVAS_RECORD=1 cargo test -p ref-canvas --lib text_golden`.
//! Shipment gate: `cargo test -p ref-canvas --lib mixed_emoji_shipment_golden -- --ignored`.
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::gpu::Gpu;
use crate::protocol::decode;
use crate::scene::Scene;
use crate::types::{Board, TextMode, env_text_mode};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;
const MAX_MEAN_DIFF: f64 = 1.5 / 255.0;
const MIN_WITHIN_8: f64 = 0.999;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/text")
}

fn init_fonts() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _font = crate::types::FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let root = repo_root();
        let files = [
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Regular.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Medium.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-SemiBold.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Bold.ttf",
            "spikes/gpui-native/assets/fonts/IBMPlexMono-Regular.ttf",
            "spikes/gpui-native/assets/fonts/IBMPlexMono-Medium.ttf",
        ];
        for rel in files {
            let path = root.join(rel);
            let data = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("failed to read test font {}: {e}", path.display()));
            ref_text::add_font(data);
        }
    });
}

struct PacketBuilder {
    bytes: Vec<u8>,
    next_id: u32,
    order: u32,
}

impl PacketBuilder {
    fn new(seq: u32, width: f32, height: f32, dpr: f32, clear: u32) -> Self {
        let mut bytes = Vec::new();
        for word in [
            0x4643524du32,
            1,
            seq,
            width.to_bits(),
            height.to_bits(),
            dpr.to_bits(),
            0,
            clear,
        ] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        Self { bytes, next_id: 1, order: 0 }
    }

    fn alloc(&mut self) -> (u32, u32) {
        let id = self.next_id;
        self.next_id += 1;
        self.order += 1;
        (id, self.order)
    }

    fn str(&mut self, s: &str) {
        self.bytes.extend_from_slice(&(s.len() as u32).to_le_bytes());
        self.bytes.extend_from_slice(s.as_bytes());
    }

    fn node(
        &mut self,
        id: u32,
        parent: u32,
        kind: u8,
        order: u32,
        transform: [f64; 6],
        alpha: f32,
        tint: u32,
    ) {
        self.bytes.push(1);
        self.bytes.extend_from_slice(&id.to_le_bytes());
        self.bytes.extend_from_slice(&parent.to_le_bytes());
        self.bytes.push(kind);
        self.bytes.push(1); // visible
        self.bytes.extend_from_slice(&0.0f64.to_le_bytes());
        self.bytes.extend_from_slice(&order.to_le_bytes());
        for v in transform {
            self.bytes.extend_from_slice(&v.to_le_bytes());
        }
        self.bytes.extend_from_slice(&alpha.to_le_bytes());
        self.bytes.extend_from_slice(&tint.to_le_bytes());
    }

    fn rect(&mut self, id: u32, rect: [f32; 4], fill: u32, stroke: u32, stroke_width: f32) {
        self.bytes.push(3);
        self.bytes.extend_from_slice(&id.to_le_bytes());
        self.bytes.extend_from_slice(&1u32.to_le_bytes());
        self.bytes.push(0); // Geometry::Rect
        for v in rect {
            self.bytes.extend_from_slice(&v.to_le_bytes());
        }
        self.bytes.extend_from_slice(&fill.to_le_bytes());
        self.bytes.extend_from_slice(&stroke.to_le_bytes());
        self.bytes.extend_from_slice(&stroke_width.to_le_bytes());
    }

    fn round_rect(
        &mut self,
        id: u32,
        rect: [f32; 4],
        radius: f32,
        fill: u32,
        stroke: u32,
        stroke_width: f32,
    ) {
        self.bytes.push(3);
        self.bytes.extend_from_slice(&id.to_le_bytes());
        self.bytes.extend_from_slice(&1u32.to_le_bytes());
        self.bytes.push(1); // Geometry::RoundRect
        for v in rect {
            self.bytes.extend_from_slice(&v.to_le_bytes());
        }
        self.bytes.extend_from_slice(&radius.to_le_bytes());
        self.bytes.extend_from_slice(&fill.to_le_bytes());
        self.bytes.extend_from_slice(&stroke.to_le_bytes());
        self.bytes.extend_from_slice(&stroke_width.to_le_bytes());
    }

    #[allow(clippy::too_many_arguments)]
    fn text_run(
        &mut self,
        id: u32,
        text: &str,
        family: &str,
        size: f32,
        weight: u16,
        italic: bool,
        color: u32,
        x: f32,
        baseline: f32,
    ) {
        self.spaced_run(id, text, family, size, weight, italic, color, x, baseline, 0.);
    }

    #[allow(clippy::too_many_arguments)]
    fn spaced_run(
        &mut self,
        id: u32,
        text: &str,
        family: &str,
        size: f32,
        weight: u16,
        italic: bool,
        color: u32,
        x: f32,
        baseline: f32,
        spacing: f32,
    ) {
        self.bytes.push(5);
        self.bytes.extend_from_slice(&id.to_le_bytes());
        self.bytes.extend_from_slice(&1u32.to_le_bytes());
        self.str(text);
        self.str(family);
        self.bytes.extend_from_slice(&size.to_le_bytes());
        self.bytes.extend_from_slice(&weight.to_le_bytes());
        self.bytes.push(u8::from(italic));
        self.bytes.extend_from_slice(&color.to_le_bytes());
        self.bytes.extend_from_slice(&spacing.to_le_bytes());
        self.bytes.extend_from_slice(&x.to_le_bytes());
        self.bytes.extend_from_slice(&baseline.to_le_bytes());
    }

    #[allow(clippy::too_many_arguments)]
    fn add_text(
        &mut self,
        text: &str,
        family: &str,
        size: f32,
        weight: u16,
        italic: bool,
        color: u32,
        x: f32,
        y: f32,
        alpha: f32,
        tint: u32,
    ) {
        let (id, order) = self.alloc();
        self.node(id, 0, 3, order, [1., 0., 0., 1., 0., 0.], alpha, tint);
        self.text_run(id, text, family, size, weight, italic, color, x, y);
    }

    fn finish(mut self) -> Vec<u8> {
        self.bytes.push(8);
        self.bytes
    }
}

fn styles_1x_packet() -> Vec<u8> {
    let mut b = PacketBuilder::new(1, WIDTH as f32, HEIGHT as f32, 1.0, 0x1e2024ff);

    // Dark canvas region.
    let (dark_bg, order) = b.alloc();
    b.node(dark_bg, 0, 1, order, [1., 0., 0., 1., 0., 0.], 1.0, u32::MAX);
    b.rect(dark_bg, [16., 16., 608., 288.], 0x16181dff, 0x2c323dff, 1.0);

    b.add_text("Latin regular: Sphinx of black quartz 0123456789", "Open Sans", 16., 400, false, 0xf0f2f6ff, 32., 48., 1.0, u32::MAX);
    b.add_text("Latin bold: Sphinx of black quartz 0123456789", "Open Sans", 16., 700, false, 0xf0f2f6ff, 32., 76., 1.0, u32::MAX);
    b.add_text("Latin light: Sphinx of black quartz 0123456789", "Open Sans", 16., 300, false, 0xf0f2f6ff, 32., 104., 1.0, u32::MAX);
    b.add_text("Fake italic: Sphinx of black quartz 0123456789", "Open Sans", 16., 400, true, 0xf0f2f6ff, 32., 132., 1.0, u32::MAX);
    b.add_text("Fake bold: fn coverage(uv: [f32; 2]) -> f32", "IBM Plex Mono", 15., 700, false, 0xf0f2f6ff, 32., 160., 1.0, u32::MAX);
    b.add_text("Tiếng Việt: Ắ Ặ Ệ Ổ Ự ữ ệ ấ ồ ử", "Open Sans", 16., 400, false, 0xf0f2f6ff, 32., 190., 1.0, u32::MAX);

    // Table cell.
    let (cell_bg, order) = b.alloc();
    b.node(cell_bg, 0, 1, order, [1., 0., 0., 1., 0., 0.], 1.0, u32::MAX);
    b.rect(cell_bg, [32., 212., 268., 68.], 0x22262eff, 0x464e5eff, 1.0);
    b.add_text("TABLE CELL HEADER", "Plus Jakarta Sans", 13., 600, false, 0x9fb0c8ff, 44., 234., 1.0, u32::MAX);
    b.add_text("cell_val = 42.50 px", "IBM Plex Mono", 15., 400, false, 0xe6ecf5ff, 44., 262., 1.0, u32::MAX);

    // Rotated note (12 degrees).
    let theta = 12.0f64.to_radians();
    let (cos_t, sin_t) = (theta.cos(), theta.sin());
    let rot_t = [cos_t, sin_t, -sin_t, cos_t, 360.0, 212.0];
    let (note_bg, order) = b.alloc();
    b.node(note_bg, 0, 1, order, rot_t, 1.0, u32::MAX);
    b.round_rect(note_bg, [0., 0., 210., 48.], 6.0, 0x2d3a4dff, 0x5b7aa8ff, 1.0);
    let (note_text, order) = b.alloc();
    b.node(note_text, 0, 3, order, rot_t, 1.0, u32::MAX);
    b.text_run(note_text, "Rotated note 12 deg", "Open Sans", 15., 400, false, 0xf5f8ffff, 16., 29.);

    // Light canvas region.
    let (light_bg, order) = b.alloc();
    b.node(light_bg, 0, 1, order, [1., 0., 0., 1., 0., 0.], 1.0, u32::MAX);
    b.rect(light_bg, [16., 316., 608., 148.], 0xf4f5f7ff, 0xd0d5ddff, 1.0);

    b.add_text("Light canvas: Sharp distance-field text", "Open Sans", 16., 400, false, 0x181a1fff, 32., 352., 1.0, u32::MAX);
    b.add_text("Plus Jakarta Sans Bold 700", "Plus Jakarta Sans", 16., 700, false, 0x20242cff, 32., 384., 1.0, u32::MAX);
    // 50% opacity with tint.
    b.add_text("50% opacity + tint (0x3b82f6)", "Open Sans", 18., 700, false, 0xffffffff, 32., 426., 0.5, 0x3b82f6ff);

    b.finish()
}

fn zooms_packet() -> Vec<u8> {
    let mut b = PacketBuilder::new(2, WIDTH as f32, HEIGHT as f32, 1.0, 0x181a1fff);
    let rows = [
        (0.25f64, 24.0f64),
        (0.5, 48.0),
        (1.0, 82.0),
        (2.0, 134.0),
        (4.0, 224.0),
        (8.0, 390.0),
    ];
    for (idx, (zoom, y)) in rows.into_iter().enumerate() {
        let id = (idx + 1) as u32;
        b.node(id, 0, 3, id, [zoom, 0., 0., zoom, 24.0, y], 1.0, u32::MAX);
        b.text_run(id, "AVk Ắệ", "Open Sans", 16.0, 400, false, 0xf0f2f6ff, 0.0, 0.0);
    }
    b.finish()
}

const EMOJI_SIZE: (u32, u32) = (256, 128);

fn emoji_packet(seq: u32, clear: u32) -> Vec<u8> {
    let mut b = PacketBuilder::new(seq, EMOJI_SIZE.0 as f32, EMOJI_SIZE.1 as f32, 1., clear);
    b.bytes.push(9); // RESET: the browser applies these packets to a retained scene.
    let identity = [1., 0., 0., 1., 0., 0.];
    let tint = 0x80ffffaa;
    // 16 ppem, 32 ppem, and 64 ppem using the 32 ppem strike.
    for (scale, baseline) in [(1., 20.), (2., 56.), (4., 108.)] {
        let (parent, order) = b.alloc();
        b.node(parent, 0, 0, order, [scale, 0., 0., scale, 8., baseline], 0.75, u32::MAX);
        let (mixed, order) = b.alloc();
        b.node(mixed, parent, 3, order, identity, 1., tint);
        // The negative spacing places the CBDT heart over the rectangle outline of A.
        b.spaced_run(mixed, "A❤\u{fe0f}", "MiRef CBDT Text", 16., 400, false, 0x40c080cc, 0., 0., -8.);
        let (sbix, order) = b.alloc();
        b.node(sbix, parent, 3, order, identity, 1., tint);
        b.text_run(sbix, "\u{e000}", "MiRef Sbix Fixture", 16., 400, false, 0xff8020cc, 32., 0.);
        let (colr, order) = b.alloc();
        b.node(colr, parent, 3, order, identity, 1., tint);
        b.text_run(colr, "\u{e000}\u{e001}", "MiRef COLRv1 Fixture", 16., 400, false, 0xff8020cc, 48., 0.);
    }
    b.finish()
}

fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let file = File::create(path).unwrap();
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgba).unwrap();
}

fn read_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = File::open(path).unwrap_or_else(|e| {
        panic!("missing golden {}: {e} (record with REF_CANVAS_RECORD=1)", path.display())
    });
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

fn render_packet(gpu: &mut Gpu, bytes: &[u8]) -> Vec<u8> {
    let frame = decode(bytes).unwrap();
    let mut scene = Scene::default();
    scene.apply(frame).unwrap();
    let image = gpu.export(&scene, &Board::default()).unwrap();
    assert_eq!((image.width, image.height), (WIDTH, HEIGHT));
    image.rgba
}

fn check_or_record(name: &str, bytes: &[u8]) {
    if env_text_mode() == Some(TextMode::Raster) {
        return;
    }
    init_fonts();
    let _font = crate::types::FONT_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let mut gpu = match Gpu::new(None) {
        Ok(gpu) => gpu,
        Err(error) => {
            eprintln!("Skipping {name} golden test (no GPU): {error}");
            return;
        }
    };
    gpu.set_text_mode(TextMode::Field);
    let got = render_packet(&mut gpu, bytes);
    let path = golden_dir().join(name);
    if std::env::var_os("REF_CANVAS_RECORD").is_some() {
        write_png(&path, WIDTH, HEIGHT, &got);
        return;
    }
    let (w, h, want) = read_png(&path);
    assert_eq!((w, h), (WIDTH, HEIGHT), "{name} dimensions mismatch");
    let total_pixels = (WIDTH * HEIGHT) as usize;
    let mut abs_sum = 0u64;
    let mut within_8 = 0usize;
    let mut max_diff = 0u8;
    for (g, w) in got.chunks_exact(4).zip(want.chunks_exact(4)) {
        let mut pmax = 0u8;
        for c in 0..4 {
            let d = g[c].abs_diff(w[c]);
            abs_sum += u64::from(d);
            pmax = pmax.max(d);
        }
        max_diff = max_diff.max(pmax);
        if pmax <= 8 {
            within_8 += 1;
        }
    }
    let mean = abs_sum as f64 / (total_pixels * 4) as f64 / 255.0;
    let within_ratio = within_8 as f64 / total_pixels as f64;
    assert!(
        mean <= MAX_MEAN_DIFF && within_ratio >= MIN_WITHIN_8,
        "{name} golden mismatch: mean={:.5} (limit {:.5}), within_8={:.4}% (limit {:.2}%), max_diff={max_diff}",
        mean,
        MAX_MEAN_DIFF,
        within_ratio * 100.0,
        MIN_WITHIN_8 * 100.0,
    );
}

#[test]
fn styles_1x_golden() {
    check_or_record("styles_1x.png", &styles_1x_packet());
}

#[test]
fn zooms_golden() {
    check_or_record("zooms.png", &zooms_packet());
}

#[test]
#[ignore = "requires a GPU adapter; run explicitly for the emoji shipment gate"]
fn mixed_emoji_shipment_golden() {
    let mut gpu = Gpu::new(None).expect("the emoji shipment golden requires a working GPU adapter");
    crate::types::init_emoji_fixture();
    crate::types::init_cbdt_fixture();
    let _font = crate::types::FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
    ref_text::add_font(include_bytes!("../../../web/tests/fixtures/text/emoji-colrv1.bin").to_vec());
    let _rust_text = RestoreRustText::enable();
    // Match the WebGL sRGB blend space before comparing the PNG's premultiplied values.
    let _display = RestoreDisplayValues::enable();
    let mut scene = Scene::default();
    scene.apply(decode(&emoji_packet(3, 0)).unwrap()).unwrap();
    let probes = include_str!("../tests/golden/text/emoji-probes.txt");
    for (mode, name) in [(TextMode::Field, "field"), (TextMode::Raster, "raster")] {
        gpu.set_text_mode(mode);
        let image = gpu.export(&scene, &Board::default()).unwrap();
        assert_eq!((image.width, image.height), EMOJI_SIZE);
        let pixel = |x: usize, y: usize| -> &[u8] {
            let i = (y * image.width as usize + x) * 4;
            &image.rgba[i..i + 4]
        };
        for line in probes.lines() {
            let Some((kind, numbers)) = line.split_once(' ') else { continue };
            if ![name, "both", "baseline"].contains(&kind) { continue; }
            let values: Vec<usize> = numbers.split_whitespace().map(|n| n.parse().unwrap()).collect();
            match values.as_slice() {
                &[x, start, end, expected_y] => {
                    let top = (start..end).find(|&y| pixel(x, y)[3] >= 64).expect(line);
                    assert!(top.abs_diff(expected_y) <= 1, "{name} {line}: top at {top}");
                }
                &[x, y, r, g, b, a] => {
                    let straight = pixel(x, y);
                    let alpha = usize::from(straight[3]);
                    let mut got = [alpha; 4];
                    for c in 0..3 {
                        got[c] = (usize::from(straight[c]) * alpha + 127) / 255;
                    }
                    let expected = [r, g, b, a];
                    assert!(got.iter().zip(expected).all(|(g, e)| g.abs_diff(e) <= 1),
                        "{name} {line}: got {got:?}");
                }
                _ => panic!("invalid emoji probe: {line}"),
            }
        }
    }
}

struct RestoreDisplayValues(bool);

impl RestoreDisplayValues {
    fn enable() -> Self {
        let previous = crate::types::display_values();
        crate::types::use_display_values(true);
        Self(previous)
    }
}

impl Drop for RestoreDisplayValues {
    fn drop(&mut self) {
        crate::types::use_display_values(self.0);
    }
}

struct RestoreRustText(bool);

impl RestoreRustText {
    fn enable() -> Self {
        let previous = crate::types::rust_text();
        crate::types::use_rust_text(true);
        Self(previous)
    }
}

impl Drop for RestoreRustText {
    fn drop(&mut self) { crate::types::use_rust_text(self.0); }
}

#[test]
fn emoji_png_resolves_colour_and_opacity_on_first_export_at_each_scale() {
    crate::types::init_emoji_fixture();
    let _font = crate::types::FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
    let mut gpu = match Gpu::new(None) {
        Ok(gpu) => gpu,
        Err(error) => { eprintln!("Skipping offscreen emoji export: {error}"); return; }
    };
    let _restore = RestoreRustText::enable();
    for mode in [TextMode::Field, TextMode::Raster] {
        gpu.set_text_mode(mode);
        for scale in [1., 2.] {
            let side = (32. * scale) as f32;
            let mut packet = PacketBuilder::new(1, side, side, 1., 0);
            let (root, order) = packet.alloc();
            packet.node(root, 0, 0, order, [scale, 0., 0., scale, 0., 0.], 0.5, 0x003311c0);
            let (text, order) = packet.alloc();
            packet.node(text, root, 3, order, [1., 0., 0., 1., 0., 0.], 1., u32::MAX);
            packet.text_run(text, "\u{e000}", "MiRef Sbix Fixture", 16., 400, false, 0x33cc0080, 16., 20.);
            let mut scene = Scene::default();
            scene.apply(decode(&packet.finish()).unwrap()).unwrap();
            let image = gpu.export(&scene, &Board::default()).unwrap();
            let pixel = |x, y| {
                let i = (y * image.width as usize + x) * 4;
                &image.rgba[i..i + 4]
            };
            let check = |x, y, want: [u8; 4], tolerance| {
                let got = pixel(x, y);
                assert!(got[..3].iter().zip(want).all(|(g, w)| g.abs_diff(w) <= tolerance)
                    && got[3].abs_diff(want[3]) <= 1,
                    "{mode:?}, scale {scale}, pixel ({x}, {y}): {got:?} vs {want:?}");
            };
            if scale == 1. {
                check(14, 21, [255, 0, 0, 48], 10);
                // At 24/255 alpha an 8-bit P3 readback magnifies rounding in the sRGB conversion.
                check(15, 21, [0, 199, 10, 24], 28);
                check(15, 22, [5, 15, 255, 48], 8);
            } else {
                check(35, 35, [10, 20, 30, 48], 6);
                check(28, 42, [0; 4], 0);
            }
            let stats = gpu.stats();
            assert_eq!(stats.bitmap_glyph_pages, usize::from(mode == TextMode::Field));
            if mode == TextMode::Field {
                assert_eq!(stats.gpu_bytes, 4 + 512 * 512 * 4);
            }
        }
    }
}

#[test]
fn mixed_raster_rebakes_neighbouring_text_when_inherited_rgb_changes() {
    crate::types::init_cbdt_fixture();
    let _font = crate::types::FONT_LOCK.write().unwrap_or_else(|e| e.into_inner());
    let mut gpu = match Gpu::new(None) {
        Ok(gpu) => gpu,
        Err(error) => { eprintln!("Skipping mixed raster tint test: {error}"); return; }
    };
    let _restore = RestoreRustText::enable();
    gpu.set_text_mode(TextMode::Raster);

    const SIDE: usize = 32;
    let identity = [1., 0., 0., 1., 0., 0.];
    let mut packet = PacketBuilder::new(1, SIDE as f32, SIDE as f32, 1., 0);
    let (root, root_order) = packet.alloc();
    packet.node(root, 0, 0, root_order, identity, 1., 0xff0000ff);
    let (text, order) = packet.alloc();
    packet.node(text, root, 3, order, identity, 1., u32::MAX);
    packet.text_run(text, "A❤\u{fe0f}", "MiRef CBDT Text", 16., 400, false, u32::MAX, 4., 20.);
    let mut scene = Scene::default();
    scene.apply(decode(&packet.finish()).unwrap()).unwrap();
    let text_revision = scene.nodes[&text].revision;
    let first = gpu.export(&scene, &Board::default()).unwrap();

    let mut packet = PacketBuilder::new(2, SIDE as f32, SIDE as f32, 1., 0);
    packet.node(root, 0, 0, root_order, identity, 1., 0x00ff00ff);
    scene.apply(decode(&packet.finish()).unwrap()).unwrap();
    assert_eq!(scene.nodes[&text].revision, text_revision);
    let tinted = gpu.export(&scene, &Board::default()).unwrap();

    // At 16 ppem the text outline ends near x=12 and the emoji ink starts at x=14.
    const SPLIT_X: usize = 13;
    let (index, red) = first.rgba.chunks_exact(4).enumerate()
        .filter(|(index, _)| index % SIDE < SPLIT_X)
        .max_by_key(|(_, pixel)| pixel[3]).unwrap();
    let green = &tinted.rgba[index * 4..index * 4 + 4];
    assert!(red[3] > 200 && red[0] > 240 && red[1] < 16, "{red:?}");
    assert!(green[3] == red[3] && green[1] > 240 && green[0] < 16, "{green:?}");
    let mut has_blue = false;
    for (first_row, tinted_row) in first.rgba.chunks_exact(SIDE * 4)
        .zip(tinted.rgba.chunks_exact(SIDE * 4))
    {
        let emoji = &first_row[SPLIT_X * 4..];
        assert_eq!(emoji, &tinted_row[SPLIT_X * 4..]);
        has_blue |= emoji.chunks_exact(4).any(|pixel| pixel[2] > 200 && pixel[3] > 200);
    }
    assert!(has_blue, "expected the fixture's blue emoji pixel");
}

/// The packets as raw bytes for the web e2e (`web/tests/e2e/text-field.spec.ts`). No GPU needed. Record with
/// `REF_CANVAS_RECORD=1 cargo test -p ref-canvas --lib web_packet_fixtures`; otherwise the committed files must match.
#[test]
fn web_packet_fixtures() {
    let dir = repo_root().join("web/tests/fixtures/text");
    for (name, bytes) in [
        ("styles_1x.bin", styles_1x_packet()),
        ("zooms.bin", zooms_packet()),
        ("emoji.bin", emoji_packet(3, 0)),
        ("emoji-white.bin", emoji_packet(4, u32::MAX)),
    ] {
        let path = dir.join(name);
        if std::env::var_os("REF_CANVAS_RECORD").is_some() {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, &bytes).unwrap();
        } else {
            let want = std::fs::read(&path).unwrap_or_else(|e| panic!("missing fixture {}: {e}", path.display()));
            assert!(want == bytes, "{name} is stale; re-record with REF_CANVAS_RECORD=1");
        }
    }
}
