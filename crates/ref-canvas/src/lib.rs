//! The native canvas protocol is independent of the host window and of the GPU backend.
pub mod protocol;
pub mod scene;
pub mod mailbox;
pub mod assets;
pub mod timing;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod types;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod glyphs;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod anim;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod beat;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod media;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
mod gpu;
#[cfg(all(test, any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod text_golden;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub use gpu::Offscreen;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub use types::{
    Board, Bounds, Media, MediaProgress, PerfMode, RenderedImage, Stats, TextMode,
    encode_rgba_png, extract_file_frame_png, sample_pixel, use_display_values,
    use_performance_mode, use_rust_text, use_screen_color_profile, use_text_mode,
};
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub use media::{cpu_allocation_pct, set_cpu_allocation_pct, set_memory_release, worker_limit_for_pct};

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
static STILL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The system asks for less motion: the stand-in of an arriving picture stays still.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub fn set_reduced_motion(on: bool) { STILL.store(on, std::sync::atomic::Ordering::Relaxed); }
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub(crate) fn reduced_motion() -> bool { STILL.load(std::sync::atomic::Ordering::Relaxed) }

/// Applies `performanceMode`, `cpuAllocationPct`, and `useScreenColorProfile` process-wide and wakes
/// all live render threads so open windows adopt the changes immediately.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub fn configure_perf(mode: &str, cpu_pct: u8, screen_profile: bool) {
    types::use_performance_mode(types::PerfMode::from_preference(mode));
    types::use_screen_color_profile(screen_profile);
    media::set_cpu_allocation_pct(cpu_pct);
    media::wake_all_renderers();
}

#[cfg(target_os = "macos")]
pub use macos::Renderer;

#[cfg(target_os = "windows")]
pub use windows::Renderer;

#[cfg(target_os = "linux")]
pub use linux::Renderer;

/// Formats `image` cannot read, decoded in pure Rust before format guessing on Windows and
/// Linux: SVG (inert `resvg`) and AVIF (`avif-parse` + `rav1d`, upright). `Some(mime)` is the
/// header's real MIME for those, plus HEIC so Windows can hand it to WIC.
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(crate) fn sniff_special_file(path: &std::path::Path) -> Option<&'static str> {
    use std::io::Read;
    let mut head = Vec::with_capacity(64 * 1024);
    std::fs::File::open(path).ok()?.take(64 * 1024).read_to_end(&mut head).ok()?;
    // The BMFF brand is enough: a full probe may need a `meta` box that sits after `mdat`.
    if let Some(mime) = ref_pur::probe::bmff_image_mime(&head) {
        return Some(mime);
    }
    ref_pur::probe::probe(&head).map(|p| p.mime).filter(|m| matches!(*m, "image/svg+xml" | ref_pur::probe::KYOMI))
}

/// Decode an SVG, AVIF or kyomi file (bounded to `side`), or `None` for any other format.
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(crate) fn decode_rust_file(path: &std::path::Path, side: u32) -> Option<Result<image::RgbaImage, String>> {
    let mime = sniff_special_file(path).filter(|m| *m != "image/heic")?;
    let side = side.clamp(1, 16384);
    Some(std::fs::read(path).map_err(|e| format!("Open image failed: {e}")).and_then(|bytes| {
        let decoded = match mime {
            "image/avif" => ref_pur::decode::avif_rgba(&bytes, side),
            "image/svg+xml" => ref_pur::decode::svg_rgba(&bytes, side),
            _ => ref_pur::probe::load(&bytes).map_err(Into::into).map(|img| {
                if img.width().max(img.height()) > side { img.resize(side, side, image::imageops::FilterType::Triangle) } else { img }.into_rgba8()
            }),
        };
        decoded.map_err(|e| format!("{mime} decode failed: {e:#}"))
    }))
}

pub const TEXTURE_BUDGET: u64 = 1024 * 1024 * 1024;
pub const MIN_TEXTURE_BUDGET: u64 = 16 * 1024 * 1024;
pub const MAX_TEXTURE_BUDGET: u64 = 4096 * 1024 * 1024;

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use crate::linux::raster::decode_image;
    #[cfg(target_os = "macos")]
    use crate::macos::raster::decode_image;
    #[cfg(target_os = "windows")]
    use crate::windows::raster::decode_image;

    /// A packed PNG draws exactly as the PNG did, in full size and smaller, with and without a colour profile.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[test]
    fn a_packed_png_draws_like_the_png() {
        use image::ImageEncoder as _;
        let image = image::RgbaImage::from_fn(300, 200, |x, y| image::Rgba([x as u8, y as u8, (x * y / 60) as u8, if x < 150 { 255 } else { y as u8 }]));
        // macOS has a profile at hand, and is the only system that uses it
        for profile in [None, std::fs::read("/System/Library/ColorSync/Profiles/Display P3.icc").ok()] {
            let mut png = Vec::new();
            let mut encoder = image::codecs::png::PngEncoder::new(&mut png);
            if let Some(profile) = &profile { encoder.set_icc_profile(profile.clone()).unwrap(); }
            encoder.write_image(&image, 300, 200, image::ExtendedColorType::Rgba8).unwrap();
            let dir = std::env::temp_dir();
            let [a, b] = ["png", "kyo"].map(|ext| dir.join(format!("ref-canvas-{}-{}.{ext}", std::process::id(), profile.is_some())));
            std::fs::write(&b, kyomi::png::pack(&png, 60_000).unwrap()).unwrap();
            std::fs::write(&a, png).unwrap();
            for side in [4096, 90] {
                let [(a, ..), (b, ..)] = [&a, &b].map(|path| decode_image(path, side, 0).unwrap());
                assert_eq!((a.width, a.height), (b.width, b.height));
                assert!(a.bytes == b.bytes, "side {side}, profile {}", profile.is_some());
            }
            let _ = (std::fs::remove_file(a), std::fs::remove_file(b));
        }
    }

    use crate::protocol::{self, Content, Draw, Geometry, Node, Op, Subpath, Transform};
    use crate::scene::Scene;

    fn encode_frame(width: f32, height: f32, draws: Vec<(u32, Vec<Draw>)>) -> Vec<u8> {
        let mut out = Vec::new();
        for v in [0x4643_524du32, 1, 1, width.to_bits(), height.to_bits(), 1.0f32.to_bits(), 0, 0] {
            out.extend(v.to_le_bytes());
        }
        for (order, (id, list)) in draws.into_iter().enumerate() {
            // Op 1: Node
            out.push(1);
            out.extend(id.to_le_bytes());
            out.extend(0u32.to_le_bytes());
            out.push(1);
            out.push(1);
            out.extend((order as f64).to_le_bytes());
            out.extend((order as u32).to_le_bytes());
            for v in [1.0f64, 0.0, 0.0, 1.0, 0.0, 0.0] {
                out.extend(v.to_le_bytes());
            }
            out.extend(1.0f32.to_le_bytes());
            out.extend(u32::MAX.to_le_bytes());
            // Op 3: Graphics
            out.push(3);
            out.extend(id.to_le_bytes());
            out.extend((list.len() as u32).to_le_bytes());
            for d in list {
                match &d.geometry {
                    Geometry::Rect(r) => {
                        out.push(0);
                        for v in r { out.extend(v.to_le_bytes()); }
                    }
                    Geometry::RoundRect(r, rad) => {
                        out.push(1);
                        for v in r { out.extend(v.to_le_bytes()); }
                        out.extend(rad.to_le_bytes());
                    }
                    Geometry::Ellipse(e) => {
                        out.push(2);
                        for v in e { out.extend(v.to_le_bytes()); }
                    }
                    Geometry::Path { paths, .. } | Geometry::WindingPath(paths) => {
                        let tag = match d.geometry {
                            Geometry::WindingPath(_) => 5,
                            Geometry::Path { holes: true, .. } => 4,
                            _ => 3,
                        };
                        out.push(tag);
                        out.extend((paths.len() as u32).to_le_bytes());
                        for p in paths {
                            out.push(u8::from(p.closed));
                            out.extend((p.points.len() as u32).to_le_bytes());
                            for pt in &p.points {
                                out.extend(pt[0].to_le_bytes());
                                out.extend(pt[1].to_le_bytes());
                            }
                        }
                    }
                }
                out.extend(d.fill.to_le_bytes());
                out.extend(d.stroke.to_le_bytes());
                out.extend(d.stroke_width.to_le_bytes());
            }
        }
        out.push(8);
        out
    }

    #[test]
    fn markup_paths_parametric_shapes_and_selection_handle_decode_and_render() {
        // Concave 5-point star outline (closed), dashed open path + shadow + arrow head,
        // and accent-yellow parametric handle dot on SELECTION node (id = 3).
        let star_pts = vec![
            [32.0, 6.0], [38.0, 22.0], [56.0, 22.0], [42.0, 32.0], [47.0, 50.0],
            [32.0, 40.0], [17.0, 50.0], [22.0, 32.0], [8.0, 22.0], [26.0, 22.0],
        ];
        let star_draw = Draw {
            geometry: Geometry::Path { holes: false, paths: vec![Subpath { closed: true, points: star_pts }] },
            fill: 0x3b82_f6ff,
            stroke: 0x1118_27ff,
            stroke_width: 2.0,
        };
        let dashed_shadow = Draw {
            geometry: Geometry::Path {
                holes: false,
                paths: vec![
                    Subpath { closed: false, points: vec![[16.0, 74.0], [36.0, 74.0]] },
                    Subpath { closed: false, points: vec![[46.0, 74.0], [66.0, 74.0]] },
                ],
            },
            fill: 0,
            stroke: 0x0000_0026,
            stroke_width: 3.0,
        };
        let dashed_path = Draw {
            geometry: Geometry::Path {
                holes: false,
                paths: vec![
                    Subpath { closed: false, points: vec![[10.0, 66.0], [30.0, 66.0]] },
                    Subpath { closed: false, points: vec![[40.0, 66.0], [60.0, 66.0]] },
                ],
            },
            fill: 0,
            stroke: 0xef44_44ff,
            stroke_width: 3.0,
        };
        let arrow_head = Draw {
            geometry: Geometry::Path {
                holes: false,
                paths: vec![Subpath { closed: false, points: vec![[50.0, 60.0], [60.0, 66.0], [50.0, 72.0]] }],
            },
            fill: 0,
            stroke: 0xef44_44ff,
            stroke_width: 3.0,
        };
        let param_dot = Draw {
            geometry: Geometry::Ellipse([74.0, 20.0, 5.0, 5.0]),
            fill: 0xf59e_0bff,
            stroke: 0xffff_ffff,
            stroke_width: 1.5,
        };

        let bytes = encode_frame(96.0, 96.0, vec![
            (16, vec![star_draw]),
            (20, vec![dashed_shadow, dashed_path, arrow_head]),
            (3, vec![param_dot.clone()]),
        ]);
        let frame = protocol::decode(&bytes).expect("markup frame must decode cleanly");
        assert!(frame.ops.iter().any(|op| matches!(
            op,
            Op::Content(3, Content::Graphics(draws)) if draws == std::slice::from_ref(&param_dot)
        )));

        let mut scene = Scene::default();
        scene.apply(frame).expect("scene apply");
        assert!(matches!(scene.nodes[&16].content, Content::Graphics(ref d) if d.len() == 1));
        assert!(matches!(scene.nodes[&20].content, Content::Graphics(ref d) if d.len() == 3));
        assert!(matches!(scene.nodes[&3].content, Content::Graphics(ref d) if d.len() == 1));

        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            let mut gpu = match crate::gpu::Gpu::new(None) {
                Ok(gpu) => gpu,
                Err(error) => {
                    eprintln!("Skipping offscreen markup pixel check: {error}");
                    return;
                }
            };
            let img = gpu.export(&scene, &crate::Board::default()).expect("offscreen export");
            assert_eq!((img.width, img.height), (96, 96));
            let px = |x: u32, y: u32| -> [u8; 4] {
                let i = ((y * img.width + x) * 4) as usize;
                [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
            };
            // Star centre (32, 30) is filled blue (#3b82f6).
            let star_c = px(32, 30);
            assert!(star_c[2] > 200 && star_c[3] == 255, "star centre pixel {star_c:?}");
            // Dashed segment (20, 66) is red, while gap (35, 66) is transparent.
            assert!(px(20, 66)[0] > 200 && px(20, 66)[3] == 255, "dash pixel {:?}", px(20, 66));
            assert_eq!(px(35, 66)[3], 0, "dash gap should stay transparent");
            // Path shadow at (26, 74) has semi-transparent alpha.
            assert!(px(26, 74)[3] > 0 && px(26, 74)[3] < 128, "shadow pixel {:?}", px(26, 74));
            // Accent-yellow parametric handle dot at (74, 20) (#f59e0b).
            let dot_c = px(74, 20);
            assert!(dot_c[0] > 220 && dot_c[1] > 140 && dot_c[2] < 30 && dot_c[3] == 255, "handle dot pixel {dot_c:?}");
        }
        let _ = Node { id: 1, parent: 0, kind: 1, visible: true, z: 0., order: 0, transform: Transform::IDENTITY, alpha: 1., tint: u32::MAX };
    }

    #[test]
    fn selection_halo_outline_and_handle_remain_visible_across_backgrounds() {
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        return;

        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            let mut gpu = match crate::gpu::Gpu::new(None) {
                Ok(gpu) => gpu,
                Err(error) => {
                    eprintln!("Skipping offscreen selection halo pixel check: {error}");
                    return;
                }
            };
            let lin = |c: u8| {
                let s = c as f64 / 255.0;
                if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
            };
            let lum = |rgb: [u8; 3]| 0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2]);
            let cr = |a: [u8; 3], b: [u8; 3]| {
                let (la, lb) = (lum(a), lum(b));
                (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
            };

            let bgs: &[(&str, u32)] = &[
                ("dark", 0x1d1d_1dff),
                ("light", 0xf7f5_f0ff),
                ("midgrey", 0x939c_aaff),
                ("blue", 0x7c9c_ffff),
                ("sat_red", 0xe031_31ff),
                ("sat_yellow", 0xffd4_3bff),
                ("sat_green", 0x2b8a_3eff),
                ("sat_purple", 0x5f3d_c4ff),
                ("sat_cyan", 0x22b8_cfff),
            ];
            let cases: &[(&str, u32, u32, u32)] = &[
                ("dark_theme", 0x7c9c_ffff, 0x0000_00ff, 0x1b19_17ff),
                ("light_theme", 0x3b5b_dbff, 0xffff_ffff, 0xe8e3_d9ff),
            ];
            for &(mode, accent, halo, handle_fill) in cases {
                for &(bg_name, bg) in bgs {
                    let draws = vec![
                        Draw { geometry: Geometry::Rect([0., 0., 96., 96.]), fill: bg, stroke: 0, stroke_width: 0. },
                        Draw { geometry: Geometry::Rect([20., 20., 56., 56.]), fill: 0, stroke: halo, stroke_width: 3.5 },
                        Draw { geometry: Geometry::Rect([20., 20., 56., 56.]), fill: 0, stroke: accent, stroke_width: 1.5 },
                        Draw { geometry: Geometry::RoundRect([15., 15., 10., 10.], 2.), fill: 0, stroke: halo, stroke_width: 3.5 },
                        Draw { geometry: Geometry::RoundRect([15., 15., 10., 10.], 2.), fill: handle_fill, stroke: accent, stroke_width: 1.5 },
                    ];
                    let bytes = encode_frame(96.0, 96.0, vec![(3, draws)]);
                    let frame = protocol::decode(&bytes).expect("decode selection halo frame");
                    let mut scene = Scene::default();
                    scene.apply(frame).expect("apply selection halo frame");
                    let img = gpu.export(&scene, &crate::Board::default()).expect("export selection halo frame");
                    let px = |x: u32, y: u32| -> [u8; 3] {
                        let i = ((y * img.width + x) * 4) as usize;
                        [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2]]
                    };
                    let bg_rgb = px(60, 60);
                    // Sample across the top edge (y = 16..=24 at x = 48) and around the top-left handle (x = 12..=28 at y = 20).
                    let edge_best = (16..=24).map(|y| cr(px(48, y), bg_rgb)).fold(0.0_f64, f64::max);
                    let handle_best = (12..=28).map(|x| cr(px(x, 20), bg_rgb)).fold(0.0_f64, f64::max);
                    assert!(edge_best >= 2.2, "{mode} on {bg_name}: edge max contrast {edge_best:.2} < 2.2");
                    assert!(handle_best >= 2.2, "{mode} on {bg_name}: handle max contrast {handle_best:.2} < 2.2");
                }
            }
        }
    }
}
