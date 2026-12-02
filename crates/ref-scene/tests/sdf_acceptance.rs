//! Automated acceptance tests for SDF distance-field canvas text (spec 14: A1, A5, A7, A8, A10).
//!
//! Run with `--nocapture` for QA measurement tables:
//! `cargo test -p ref-scene --test sdf_acceptance -- --nocapture`
//! Set `MIREF_A10_OUT=/path/to/dir` to also save the A10 field and raster export PNGs.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use ref_canvas::{Board, Bounds, Offscreen, RenderedImage, TextMode};
use ref_core::{Core, Effect, Event, Store, action::Action, camera::Camera, fixtures, settings};
use ref_editor::Node;
use ref_scene::{SceneBuilder, board, frame::Frame};

#[derive(Clone, Default)]
struct MemStore(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.0.borrow().get(name).cloned()
    }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.to_vec());
        Ok(())
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn init_shell_fonts() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        // The desktop shell draws raster text with the Rust rasteriser (main.rs); without this the raster side of
        // A10 would use platform CoreText and a different font than the field side.
        ref_canvas::use_rust_text(true);
        let root = repo_root();
        for rel in [
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Regular.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Medium.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-SemiBold.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Bold.ttf",
            "spikes/gpui-native/assets/fonts/IBMPlexMono-Regular.ttf",
            "spikes/gpui-native/assets/fonts/IBMPlexMono-Medium.ttf",
        ] {
            let path = root.join(rel);
            let data = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("failed to read font {}: {e}", path.display()));
            ref_text::add_font(data);
        }
    });
}

fn core_from_pur(rel_path: &str) -> Core {
    let bytes = std::fs::read(repo_root().join(rel_path))
        .unwrap_or_else(|e| panic!("failed to read fixture {rel_path}: {e}"));
    let converted = ref_import::pur(&bytes).expect("valid .pur fixture");
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    let _ = ref_core::library::create_fixture(&mut core, rel_path, converted.items);
    let _ = core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
    let _ = core.dispatch(Event::Run(Action::FitAll), &Default::default());
    core
}

fn center_camera_at_zoom(core: &mut Core, viewport: [f64; 2], zoom: f64) {
    let items = core.board().expect("open board").items();
    let ext = ref_core::camera::extent(&items).expect("board has items");
    let cx = (ext[0] + ext[2]) * 0.5;
    let cy = (ext[1] + ext[3]) * 0.5;
    core.set_camera(Camera {
        x: viewport[0] * 0.5 - cx * zoom,
        y: viewport[1] * 0.5 - cy * zoom,
        zoom,
        flip_x: false,
    });
}

fn encode_and_decode_png(image: &RenderedImage) -> (Vec<u8>, Vec<u8>) {
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("write PNG header");
        writer.write_image_data(&image.rgba).expect("write PNG pixels");
    }
    let mut decoder = png::Decoder::new(Cursor::new(&encoded));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().expect("read PNG info");
    let mut decoded = vec![0; reader.output_buffer_size().expect("PNG buffer size")];
    let info = reader.next_frame(&mut decoded).expect("decode PNG frame");
    assert_eq!((info.width, info.height, info.color_type), (image.width, image.height, png::ColorType::Rgba));
    decoded.truncate(info.buffer_size());
    (encoded, decoded)
}

fn premultiply_rgba(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
}

#[test]
fn export_diff_weights_rgb_by_alpha() {
    let mut pixels = [246, 235, 218, 0, 246, 235, 218, 112, 246, 235, 218, 255];
    premultiply_rgba(&mut pixels);
    assert_eq!(pixels, [0, 0, 0, 0, 108, 103, 96, 112, 246, 235, 218, 255]);
}

fn build_export_packet(core: &Core, rect: [f64; 4], scale: f64) -> Vec<u8> {
    let width = (rect[2].abs() * scale).round().clamp(1., 16384.) as f32;
    let height = (rect[3].abs() * scale).round().clamp(1., 16384.) as f32;
    let style = core.canvas_style();
    let mut frame = Frame::new(0, width, height, 1., 0, style.dark_canvas);
    frame.reset();
    board::world(&mut frame, -rect[0] * scale, -rect[1] * scale, scale, false);
    if let Some(b) = core.board() {
        for (index, item) in b.items().iter().enumerate() {
            if item.hidden {
                continue;
            }
            board::place(&mut frame, index, item, true, false);
            board::content(&mut frame, index, item, false, false, style);
        }
    }
    frame.finish()
}

/// Spec A1: zooming and panning `fixtures/note-styles.pur` in field mode performs zero rebuilds.
#[test]
fn a1_note_styles_zoom_and_pan_do_not_rebuild() {
    init_shell_fonts();
    let mut core = core_from_pur("fixtures/note-styles.pur");
    let mut builder = SceneBuilder::new([1440., 900.], 2.);
    let all = builder.all(&core).expect("board open");

    // CPU-side check (runs even without a GPU): Scene::content_revision must not change on zoom/pan.
    let mut cpu_scene = ref_canvas::scene::Scene::default();
    cpu_scene.apply(ref_canvas::protocol::decode(&all).unwrap()).unwrap();
    // A note's box follows the zoom (screen-constant corner radius), so its graphics are re-sent; text and
    // images must never be.
    let rich_revisions = |scene: &ref_canvas::scene::Scene| -> Vec<(u32, u64)> {
        let mut v: Vec<_> = scene.nodes.iter()
            .filter(|(_, e)| matches!(e.content, ref_canvas::protocol::Content::Text(_) | ref_canvas::protocol::Content::Image(_)))
            .map(|(id, e)| (*id, e.revision)).collect();
        v.sort();
        v
    };
    let initial_rich = rich_revisions(&cpu_scene);
    let initial_struct_rev = cpu_scene.structure_revision;

    let mut gpu = Offscreen::new().ok();
    let empty_board = Board::default();
    let initial_rebuilds = if let Some(gpu) = gpu.as_mut() {
        gpu.set_text_mode(TextMode::Field);
        gpu.set_bounds(Bounds { width: 1440., height: 900., dpr: 2. });
        gpu.apply(&all).unwrap();
        gpu.step_media(&empty_board);
        let _ = gpu.render_frame().unwrap();
        gpu.rebuilds()
    } else {
        eprintln!("Skipping A1 GPU rebuild check (no GPU)");
        0
    };

    let base_cam = core.camera();
    let mut last_snapped = ref_core::group_fill::radius_zoom(base_cam.zoom);
    let mut seen_rebuilds = initial_rebuilds;
    for step in 0..16 {
        let factor = if step < 8 {
            0.35 + (step as f64) * 0.45
        } else {
            base_cam.zoom
        };
        let dx = if step >= 8 { ((step - 8) as f64 - 4.0) * 80.0 } else { 0.0 };
        let dy = if step >= 8 { ((step - 8) as f64 - 4.0) * 45.0 } else { 0.0 };
        core.set_camera(Camera {
            x: base_cam.x + dx,
            y: base_cam.y + dy,
            zoom: factor,
            flip_x: false,
        });
        let view = builder.view(&core);
        cpu_scene.apply(ref_canvas::protocol::decode(&view).unwrap()).unwrap();
        assert_eq!(
            rich_revisions(&cpu_scene), initial_rich,
            "note-styles zoom/pan step {step} re-sent text or image content"
        );
        assert_eq!(
            cpu_scene.structure_revision, initial_struct_rev,
            "note-styles zoom/pan step {step} bumped Scene::structure_revision"
        );
        if let Some(gpu) = gpu.as_mut() {
            gpu.apply(&view).unwrap();
            gpu.step_media(&empty_board);
            let _ = gpu.render_frame().unwrap();
            // A boxed note's corner radius follows the zoom in snapped steps, which rebuilds the geometry
            // (never the glyph rasters, checked above); a pan or a zoom inside one step rebuilds nothing.
            let snapped = ref_core::group_fill::radius_zoom(factor);
            if snapped == last_snapped {
                assert_eq!(gpu.rebuilds(), seen_rebuilds, "note-styles zoom/pan step {step} triggered c.rebuild");
            }
            last_snapped = snapped;
            seen_rebuilds = gpu.rebuilds();
        }
    }

    // Also verify the 180 ms at-rest snapping redraw triggers zero rebuilds.
    if let Some(gpu) = gpu.as_mut() {
        gpu.settle(&empty_board);
        let _ = gpu.render_frame().unwrap();
        assert_eq!(
            gpu.rebuilds(),
            seen_rebuilds,
            "180 ms settle redraw in field mode must not trigger c.rebuild"
        );
    }
}

/// CPU fallback for A5. Retain the glyph atlas across the zoom and rasterize only
/// when the fixture needs a raster byte comparison at 400%.
fn cpu_text_memory(
    scene: &ref_canvas::scene::Scene,
    atlas: &mut ref_text::atlas::Atlas,
    raster_viewport: Option<[f64; 2]>,
) -> u64 {
    use ref_canvas::protocol::{Content, Transform};
    use ref_canvas::scene::Bounds as WorldBounds;
    use ref_text::atlas::Lookup;
    use ref_text::field::generate;
    use ref_text::quads::run_glyphs;

    let mut raster_bytes = 0;
    for &id in scene.draw_order() {
        let entry = &scene.nodes[&id];
        let Content::Text(runs) = &entry.content else { continue; };
        let Some((world, alpha, _)) = scene.world(id) else { continue; };
        if alpha <= 0. { continue; }
        let raster_view = raster_viewport.map(|[width, height]| {
            let scale = world.0[0].hypot(world.0[1]).max(world.0[2].hypot(world.0[3])) * 2.;
            let clip = WorldBounds::rect(0., 0., width, height)
                .transformed(world.inverse().unwrap_or(Transform::IDENTITY));
            let left = (clip.min[0] * scale).floor() as i64;
            let top = (clip.min[1] * scale).floor() as i64;
            let right = (clip.max[0] * scale).ceil() as i64;
            let bottom = (clip.max[1] * scale).ceil() as i64;
            (scale, left, top, right, bottom)
        });
        for run in runs {
            let style = ref_text::Style {
                family: run.family.clone(),
                size: f64::from(run.size),
                weight: run.weight,
                italic: run.italic,
                spacing: f64::from(run.spacing),
            };
            for g in run_glyphs(&run.text, &style) {
                if matches!(atlas.lookup(g.key), Lookup::Missing) {
                    atlas.insert(g.key, generate(&g.face, g.key.glyph));
                }
            }
            let Some((scale, left, top, right, bottom)) = raster_view else { continue; };
            for y in (top..bottom).step_by(2048) {
                for x in (left..right).step_by(2048) {
                    let local = [
                        x as f64 / scale - f64::from(run.x),
                        y as f64 / scale - f64::from(run.baseline),
                        (x + 2048).min(right) as f64 / scale - f64::from(run.x),
                        (y + 2048).min(bottom) as f64 / scale - f64::from(run.baseline),
                    ];
                    if let Some(mask) = ref_text::raster(&run.text, &style, scale, local) {
                        raster_bytes += u64::from(mask.width) * u64::from(mask.height) * 4;
                    }
                }
            }
        }
    }
    drop(atlas.take_uploads());
    raster_bytes
}

fn a5_zoom_packets(path: &str, viewport: [f64; 2]) -> (Vec<u8>, Vec<u8>) {
    let mut core = core_from_pur(path);
    let mut builder = SceneBuilder::new(viewport.map(|side| side as f32), 2.);
    center_camera_at_zoom(&mut core, viewport, 1.);
    let all = builder.all(&core).expect("fixture open");
    center_camera_at_zoom(&mut core, viewport, 4.);
    (all, builder.view(&core))
}

fn a5_cpu_fallback(viewport: [f64; 2]) {
    use ref_canvas::{protocol::decode, scene::Scene};
    use ref_text::{atlas::Atlas, field::PAGE};

    for (name, path, raster_viewport) in [
        ("note-styles", "fixtures/note-styles.pur", Some(viewport)),
        ("9682", "fixtures/9682.pur", None),
    ] {
        if !repo_root().join(path).exists() {
            eprintln!("skipped {name}: private fixture {path} is not in this checkout");
            continue;
        }
        let (all, zoom) = a5_zoom_packets(path, viewport);
        let mut scene = Scene::default();
        let mut atlas = Atlas::new(8);
        scene.apply(decode(&all).unwrap()).unwrap();
        cpu_text_memory(&scene, &mut atlas, None);
        let pages_100 = atlas.stats().pages;
        scene.apply(decode(&zoom).unwrap()).unwrap();
        let raster_bytes = cpu_text_memory(&scene, &mut atlas, raster_viewport);
        let pages_400 = atlas.stats().pages;

        eprintln!("A5 {name} (CPU) | atlas pages: 100%={pages_100}, 400%={pages_400}");
        assert!(pages_100 <= 2, "A5 {name}: atlas pages={pages_100} > 2");
        assert_eq!(pages_400, pages_100, "A5 {name}: atlas pages must not change with zoom");
        if raster_viewport.is_some() {
            let field_bytes = pages_400 as u64 * u64::from(PAGE).pow(2) * 4;
            eprintln!("A5 {name} (CPU) | 400% bytes: field={field_bytes}, raster={raster_bytes}");
            assert!(pages_100 >= 1, "A5 {name}: expected text in the atlas");
            assert!(field_bytes < raster_bytes, "A5 {name}: field bytes must be below raster at 400%");
        }
    }
}

/// Spec A5: atlas <= 8 MB (2 pages) and zoom-invariant on both `note-styles.pur` and `9682.pur`;
/// on `note-styles.pur`, `Stats.gpu_bytes` in field mode is below raster mode at 400%.
#[test]
fn a5_memory_atlas_pages_and_gpu_bytes_at_100_and_400() {
    if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/9682.pur")).exists() { eprintln!("skipped: private fixture fixtures/9682.pur is not in this checkout"); return; }
    init_shell_fonts();
    let viewport = [1440., 900.];
    let mut gpu = match Offscreen::new() {
        Ok(gpu) => gpu,
        Err(e) => {
            eprintln!("Using A5 CPU fallback (no GPU): {e}");
            a5_cpu_fallback(viewport);
            return;
        }
    };
    let empty_board = Board::default();
    gpu.set_bounds(Bounds { width: viewport[0], height: viewport[1], dpr: 2. });
    let (all, zoom) = a5_zoom_packets("fixtures/note-styles.pur", viewport);
    let mut measure = |mode, all: &[u8], zoom: &[u8]| {
        gpu.set_text_mode(mode);
        gpu.apply(all).unwrap();
        gpu.step_media(&empty_board);
        let _ = gpu.render_frame().unwrap();
        gpu.step_media(&empty_board);
        let stats_100 = gpu.stats();

        gpu.apply(zoom).unwrap();
        gpu.settle(&empty_board);
        let _ = gpu.render_frame().unwrap();
        gpu.step_media(&empty_board);
        (stats_100, gpu.stats())
    };

    let (f100, f400) = measure(TextMode::Field, &all, &zoom);
    // Switching to raster clears the field atlas before the next fixture.
    let (r100, r400) = measure(TextMode::Raster, &all, &zoom);
    eprintln!(
        "A5 note-styles (GPU) | field 100%: pages={} glyphs={} gpu_bytes={} | 400%: pages={} glyphs={} gpu_bytes={}",
        f100.glyph_pages, f100.glyphs, f100.gpu_bytes, f400.glyph_pages, f400.glyphs, f400.gpu_bytes,
    );
    eprintln!(
        "A5 note-styles (GPU) | raster 100%: textures={} gpu_bytes={} | 400%: textures={} gpu_bytes={}",
        r100.textures, r100.gpu_bytes, r400.textures, r400.gpu_bytes,
    );

    assert!((1..=2).contains(&f100.glyph_pages), "A5 note-styles atlas pages={}", f100.glyph_pages);
    assert_eq!(f400.glyph_pages, f100.glyph_pages, "A5 note-styles atlas pages must not change with zoom");
    assert_eq!(f400.gpu_bytes, f100.gpu_bytes, "A5 note-styles field gpu_bytes must not change with zoom");
    assert!(
        f400.gpu_bytes < r400.gpu_bytes,
        "A5 note-styles at 400%: field gpu_bytes ({}) must be below raster ({})",
        f400.gpu_bytes, r400.gpu_bytes,
    );

    let (all, zoom) = a5_zoom_packets("fixtures/9682.pur", viewport);
    let (i100, i400) = measure(TextMode::Field, &all, &zoom);
    eprintln!(
        "A5 9682 (GPU) | field 100%: pages={} glyphs={} gpu_bytes={} | 400%: pages={} glyphs={} gpu_bytes={}",
        i100.glyph_pages, i100.glyphs, i100.gpu_bytes, i400.glyph_pages, i400.glyphs, i400.gpu_bytes,
    );
    assert!(i100.glyph_pages <= 2, "A5 9682 atlas pages={} > 2", i100.glyph_pages);
    assert_eq!(i400.glyph_pages, i100.glyph_pages, "A5 9682 atlas pages must not change with zoom");
}

/// Spec A7: typing a character whose glyph is new appears within 2 frames; the rest of its run does not blink.
#[test]
fn a7_typing_new_character_appears_within_two_frames_without_blink() {
    init_shell_fonts();
    // Simulate an exhausted inline budget so this test always exercises the worker.
    let mut gpu = match Offscreen::new_async_with_budget(Duration::ZERO) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("Skipping A7 typing test (no GPU): {e}");
            return;
        }
    };
    let empty_board = Board::default();
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    let mut note: Node = serde_json::from_value(serde_json::json!({
        "id": "note-a7", "kind": "note", "x": 20.0, "y": 20.0, "width": 460.0, "height": 120.0,
        "rotation": 0.0, "opacity": 1.0, "z": 0.0, "locked": false, "name": "A7",
        "fill": "#ffffff", "stroke": "transparent", "strokeWidth": 0.0, "text": "Hello",
        "fontSize": 24.0, "points": [], "asset": null, "url": null, "comment": ""
    }))
    .unwrap();
    note.text_color = Some("#111111".into());
    note.text_box = Some([460.0, 120.0]);
    let _ = ref_core::library::create_fixture(&mut core, "a7-typing", vec![note]);
    let _ = core.dispatch(Event::Viewport([0., 0., 520., 180.]), &Default::default());
    core.set_camera(Camera { x: 0., y: 0., zoom: 1.0, flip_x: false });

    let mut builder = SceneBuilder::new([520., 180.], 1.);
    gpu.set_text_mode(TextMode::Field);
    gpu.set_bounds(Bounds { width: 520., height: 180., dpr: 1. });
    gpu.apply(&builder.all(&core).unwrap()).unwrap();
    gpu.step_media(&empty_board);
    let _ = gpu.render_frame().unwrap();
    if gpu.glyphs_pending() {
        assert!(gpu.wait_for_glyphs(&empty_board, Duration::from_secs(5)), "initial glyphs timed out");
    }
    let baseline = gpu.render_frame().unwrap();

    // Find the bounding box of "Hello" ink (dark pixels on the white note).
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (baseline.width, 0u32, baseline.height, 0u32);
    for y in 24..136 {
        for x in 24..476 {
            let i = (y * baseline.width + x) as usize * 4;
            if baseline.rgba[i] < 200 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    assert!(max_x > min_x && max_y > min_y, "baseline 'Hello' must render visible ink");

    let region_matches = |a: &RenderedImage, b: &RenderedImage, x0: u32, x1: u32, y0: u32, y1: u32| -> bool {
        for y in y0..=y1 {
            for x in x0..=x1 {
                let i = (y * a.width + x) as usize * 4;
                if a.rgba[i..i + 4] != b.rgba[i..i + 4] {
                    return false;
                }
            }
        }
        true
    };
    let ink_pixels_in = |img: &RenderedImage, x0: u32, x1: u32, y0: u32, y1: u32| -> usize {
        let mut count = 0;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let i = (y * img.width + x) as usize * 4;
                if img.rgba[i] < 200 {
                    count += 1;
                }
            }
        }
        count
    };

    // 1. Type one brand-new character ('Ж') never seen before in the atlas.
    let _ = core.dispatch(Event::Text("note-a7".into(), "Hello Ж".into()), &Default::default());
    gpu.apply(&builder.items(&core, &["note-a7".into()])).unwrap();
    gpu.step_media(&empty_board);
    let frame1 = gpu.render_frame().unwrap();
    assert!(
        region_matches(&baseline, &frame1, min_x, max_x, min_y, max_y),
        "A7: existing 'Hello' pixels blinked on frame 1 after typing a new character"
    );

    let mut frames_to_appear = 1u32;
    let mut final_frame = frame1;
    if ink_pixels_in(&final_frame, max_x + 2, 470, min_y.saturating_sub(4), max_y + 4) == 0 {
        assert!(gpu.wait_for_glyphs(&empty_board, Duration::from_secs(5)), "new glyph worker timed out");
        final_frame = gpu.render_frame().unwrap();
        frames_to_appear = 2;
        assert!(
            region_matches(&baseline, &final_frame, min_x, max_x, min_y, max_y),
            "A7: existing 'Hello' pixels changed on frame 2"
        );
    }
    let new_ink = ink_pixels_in(&final_frame, max_x + 2, 470, min_y.saturating_sub(4), max_y + 4);
    assert!(new_ink > 10, "A7: newly typed character 'Ж' has no visible ink (count={new_ink})");
    assert!(frames_to_appear <= 2, "A7: new character took {frames_to_appear} frames (> 2)");
    eprintln!("A7 single-char: 'Ж' appeared in {frames_to_appear} frame(s), ink_px={new_ink}, prefix_blink=false");

    // 2. Burst of unseen characters to exercise a batch of worker results.
    let burst = "Hello Ж ΩΨΦΣΠΛΘΔΓБДЗИЙЛПУФЦЧШЩЪЫЬЭЮЯ";
    let _ = core.dispatch(Event::Text("note-a7".into(), burst.into()), &Default::default());
    gpu.apply(&builder.items(&core, &["note-a7".into()])).unwrap();
    gpu.step_media(&empty_board);
    let burst_f1 = gpu.render_frame().unwrap();
    assert!(
        region_matches(&baseline, &burst_f1, min_x, max_x, min_y, max_y),
        "A7 burst: existing 'Hello' pixels blinked while worker generated unseen glyphs"
    );
    assert!(gpu.glyphs_pending(), "A7 burst: expected glyphs queued for the worker");
    assert!(gpu.wait_for_glyphs(&empty_board, Duration::from_secs(5)), "burst worker timed out");
    let burst_f2 = gpu.render_frame().unwrap();
    assert!(
        region_matches(&baseline, &burst_f2, min_x, max_x, min_y, max_y),
        "A7 burst: existing 'Hello' pixels changed after worker completed"
    );
    let ink_f1 = ink_pixels_in(&burst_f1, 24, 476, 24, 136);
    let ink_f2 = ink_pixels_in(&burst_f2, 24, 476, 24, 136);
    assert!(ink_f2 > ink_f1, "A7 burst: worker glyphs did not appear on frame 2 ({ink_f1} -> {ink_f2})");
}

/// Spec A8: toggling `sharpText` redraws the open board in the other mode without a restart, both directions.
#[test]
fn a8_switching_sharp_text_redraws_both_directions_without_restart() {
    init_shell_fonts();
    let mut gpu = match Offscreen::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("Skipping A8 mode-switch test (no GPU): {e}");
            return;
        }
    };
    let empty_board = Board::default();
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    let _ = fixtures::open_board(&mut core);
    let _ = core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
    fixtures::demo_camera(&mut core);

    let mut builder = SceneBuilder::new([1440., 900.], 1.);
    assert!(core.sharp_text(), "sharpText is on by default (O1)");
    let _ = core.dispatch(Event::Set("sharpText".into(), settings::Value::Bool(false)), &Default::default());
    assert!(!core.sharp_text());

    // Start in Raster mode.
    gpu.set_text_mode(TextMode::Raster);
    gpu.set_bounds(Bounds { width: 1440., height: 900., dpr: 1. });
    gpu.apply(&builder.all(&core).unwrap()).unwrap();
    gpu.step_media(&empty_board);
    let img_raster1 = gpu.render_frame().unwrap();
    let (text_r1, glyph_r1) = gpu.texture_counts();
    assert!(text_r1 > 0 && glyph_r1 == 0, "initial Raster must allocate text:* only (got text={text_r1}, glyphs={glyph_r1})");

    // Toggle sharpText ON -> Field mode (same Core + same Offscreen GPU, no restart).
    let effects = core.dispatch(Event::Set("sharpText".into(), settings::Value::Bool(true)), &Default::default());
    assert!(effects.iter().any(|e| matches!(e, Effect::SettingsChanged)), "setting sharpText must emit SettingsChanged");
    assert!(core.sharp_text());
    gpu.set_text_mode(if core.sharp_text() { TextMode::Field } else { TextMode::Raster });
    gpu.apply(&builder.view(&core)).unwrap();
    gpu.step_media(&empty_board);
    let img_field = gpu.render_frame().unwrap();
    let (text_f, glyph_f) = gpu.texture_counts();
    assert_eq!(gpu.text_mode(), TextMode::Field);
    assert!(glyph_f > 0 && text_f == 0, "Field switch must free text:* and use glyphs:* (got text={text_f}, glyphs={glyph_f})");

    // Toggle sharpText OFF -> Raster mode (same Core + same Offscreen GPU, no restart).
    let effects = core.dispatch(Event::Set("sharpText".into(), settings::Value::Bool(false)), &Default::default());
    assert!(effects.iter().any(|e| matches!(e, Effect::SettingsChanged)), "clearing sharpText must emit SettingsChanged");
    assert!(!core.sharp_text());
    gpu.set_text_mode(if core.sharp_text() { TextMode::Field } else { TextMode::Raster });
    gpu.apply(&builder.view(&core)).unwrap();
    gpu.step_media(&empty_board);
    let img_raster2 = gpu.render_frame().unwrap();
    let (text_r2, glyph_r2) = gpu.texture_counts();
    assert_eq!(gpu.text_mode(), TextMode::Raster);
    assert!(text_r2 > 0 && glyph_r2 == 0, "Raster switch must free glyphs:* and restore text:* (got text={text_r2}, glyphs={glyph_r2})");
    assert_eq!(img_raster1.rgba, img_raster2.rgba, "round-trip Raster -> Field -> Raster must render identical pixels");
    assert_eq!(img_field.rgba.len(), img_raster1.rgba.len());
    eprintln!(
        "A8 mode-switch: Raster(text={text_r1},glyphs={glyph_r1}) -> Field(text={text_f},glyphs={glyph_f}) -> Raster(text={text_r2},glyphs={glyph_r2}) round-trip byte-identical"
    );
}

/// Measure MAD over the tight bounds of the text touched by either renderer.
fn export_area_diff(
    width: usize,
    [left, top, right, bottom]: [usize; 4],
    [bg, raster, field]: [&[u8]; 3],
) -> (usize, u64, u64, f64) {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (right, bottom, left, top);
    let mut ink_field = 0;
    let mut ink_raster = 0;
    let mut abs_diff = 0;
    for y in top..bottom {
        for x in left..right {
            let i = (y * width + x) * 4;
            if field[i..i + 4] == bg[i..i + 4] && raster[i..i + 4] == bg[i..i + 4] {
                continue;
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + 1);
            max_y = max_y.max(y + 1);
            for c in i..i + 4 {
                ink_field += u64::from(field[c].abs_diff(bg[c]));
                ink_raster += u64::from(raster[c].abs_diff(bg[c]));
                abs_diff += u64::from(field[c].abs_diff(raster[c]));
            }
        }
    }
    let count = max_x.saturating_sub(min_x) * max_y.saturating_sub(min_y);
    let mad = abs_diff as f64 / (count.max(1) as f64 * 4. * 255.);
    (count, ink_field, ink_raster, mad)
}

/// Spec A10: PNG export of the fixture board in field vs raster mode over every text area.
#[test]
fn a10_png_export_field_vs_raster_over_text_areas() {
    init_shell_fonts();
    let mut gpu = match Offscreen::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("Skipping A10 export test (no GPU): {e}");
            return;
        }
    };
    let empty_board = Board::default();
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    let _ = fixtures::open_board(&mut core);
    let _ = core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());

    // One export per crop. Compare each item independently within the main board.
    let items = core.board().expect("fixture board open").items();
    let main_areas: Vec<_> = items.iter().filter_map(|item| {
        let [x, y, w, h] = [item.x, item.y, item.width, item.height];
        let rect = match item.id.as_str() {
            "frame-1" | "frame-2" | "frame-3" | "frame-4" => {
                // Frame headings sit just above the top edge of their frame.
                [x, y - 25. * item.text_scale, w, 20. * item.text_scale]
            }
            id if id.starts_with("swatch-") => {
                let band = h * ref_core::theme::CANVAS_SWATCH_BAND;
                [x, y + band, w, h - band]
            }
            id if id.starts_with("tag-") || id == "note-1" => [x, y, w, h],
            _ => return None,
        };
        // At 1.28x these areas use text below 24 ppem or mix sizes.
        Some((item.id.as_str(), rect, 0.05))
    }).collect();
    let table_crop = [5390., 190., 990., 360.];
    let table_area = [("table-1", table_crop, 0.02)]; // 13 px at 2x is 26 ppem.
    let exports = [
        ("main-board", [60., 120., 2120., 920.], 1.28, main_areas.as_slice()),
        ("table-1", table_crop, 2.0, table_area.as_slice()),
    ];

    let out_dir = std::env::var_os("MIREF_A10_OUT").map(PathBuf::from);
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).expect("create MIREF_A10_OUT dir");
    }

    let mut failures = Vec::new();
    for (name, rect, scale, areas) in exports {
        let packet_with_text = build_export_packet(&core, rect, scale);

        // Background reference (exact same frame with Content::Text ops stripped).
        gpu.set_text_mode(TextMode::Raster);
        gpu.apply_without_text(&packet_with_text).unwrap();
        let mut bg = gpu.export(&empty_board).unwrap();

        // Raster PNG export.
        gpu.set_text_mode(TextMode::Raster);
        gpu.apply(&packet_with_text).unwrap();
        let raster_img = gpu.export(&empty_board).unwrap();
        let (raster_png, mut raster_rgba) = encode_and_decode_png(&raster_img);

        // Field PNG export.
        gpu.set_text_mode(TextMode::Field);
        gpu.apply(&packet_with_text).unwrap();
        let field_img = gpu.export(&empty_board).unwrap();
        let (field_png, mut field_rgba) = encode_and_decode_png(&field_img);

        if let Some(dir) = &out_dir {
            std::fs::write(Path::new(dir).join(format!("a10-{name}-raster.png")), &raster_png).unwrap();
            std::fs::write(Path::new(dir).join(format!("a10-{name}-field.png")), &field_png).unwrap();
        }

        // PNG stores straight RGB. In premultiplied RGBA, each colour channel
        // contributes in proportion to coverage, including on a transparent canvas.
        premultiply_rgba(&mut bg.rgba);
        premultiply_rgba(&mut raster_rgba);
        premultiply_rgba(&mut field_rgba);

        let (w, h) = (field_img.width as usize, field_img.height as usize);
        for &(area, [x, y, width, height], ink_limit) in areas {
            let to_x = |pos: f64| (pos - rect[0]) * scale;
            let to_y = |pos: f64| (pos - rect[1]) * scale;
            let pixels = [
                (to_x(x).floor() as usize).min(w),
                (to_y(y).floor() as usize).min(h),
                (to_x(x + width).ceil() as usize).min(w),
                (to_y(y + height).ceil() as usize).min(h),
            ];
            let (count, ink_field, ink_raster, mad) =
                export_area_diff(w, pixels, [&bg.rgba, &raster_rgba, &field_rgba]);
            if ink_raster == 0 {
                failures.push(format!("{area}: expected visible raster text (got {count} px)"));
                continue;
            }
            let ink_change = ink_field as f64 / ink_raster as f64 - 1.0;
            eprintln!(
                "A10 {area:10} | px={count:6} | ink_err={:+.2}% (lim <= {:.0}%) | mad={mad:.4} (lim <= 0.05)",
                ink_change * 100.0,
                ink_limit * 100.0,
            );
            if ink_change.abs() > ink_limit {
                failures.push(format!(
                    "{area}: ink error {:.2}% exceeds {:.0}% limit",
                    ink_change.abs() * 100.0,
                    ink_limit * 100.0
                ));
            }
            if mad > 0.05 {
                failures.push(format!("{area}: MAD {mad:.4} exceeds 0.05 limit"));
            }
        }
    }
    assert!(failures.is_empty(), "A10 export parity:\n{}", failures.join("\n"));
}
