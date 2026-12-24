//! The frames must stay byte-identical to the ones the desktop shell built before the move into ref-scene.
//! `golden_frames.txt` was recorded from the shell's own `frame.rs`, `board.rs` and `main.rs` frame code on
//! 2026-11-21 (fixture board, both themes, fit zoom and the demo's 64%). A deliberate change to the frame output
//! re-records it: `REF_SCENE_RECORD=1 cargo test -p ref-scene --test it golden`.
use ref_core::{Core, Event, Store, action::Action, fixtures};
use ref_scene::SceneBuilder;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Clone, Default)]
struct MemStore(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.to_vec());
        Ok(())
    }
}

fn core(theme: &str) -> Core {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    let _ = core.dispatch(Event::Set("theme".into(), ref_core::settings::Value::Text(theme.into())), &Default::default());
    let _ = fixtures::open_board(&mut core);
    let _ = core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    let _ = core.dispatch(Event::Run(Action::FitAll), &Default::default());
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    core
}

fn frames() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for theme in ["dark", "light"] {
        let mut core = core(theme);
        let mut scene = SceneBuilder::new([1280., 800.], 2.);
        let hero = core.selection().first().cloned().expect("hero selected");
        let mut push = |name: &str, bytes: Vec<u8>| out.push((format!("{theme}/{name}"), bytes));
        push("fit/all", scene.all(&core).expect("board open"));
        push("fit/view", scene.view(&core));
        push("fit/items", scene.items(&core, &[hero]));
        scene.marquee = Some([10., 20., 300., 200.]);
        push("fit/marquee", scene.view(&core));
        scene.marquee = None;
        fixtures::demo_camera(&mut core);
        push("demo/view", scene.view(&core));
        push("demo/all", scene.all(&core).expect("board open"));
    }
    out
}

#[test]
fn frames_match_the_desktop_before_the_move() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden_frames.txt");
    let got: Vec<String> =
        frames().iter().map(|(name, bytes)| format!("{name} {} {}", bytes.len(), blake3::hash(bytes).to_hex())).collect();
    if std::env::var_os("REF_SCENE_RECORD").is_some() {
        std::fs::write(path, got.join("\n") + "\n").unwrap();
        return;
    }
    let want: Vec<String> = std::fs::read_to_string(path).unwrap().lines().map(str::to_owned).collect();
    assert_eq!(got, want);
}

#[test]
fn ids_changed_follows_the_last_full_frame() {
    let core = core("dark");
    let mut scene = SceneBuilder::new([1280., 800.], 2.);
    assert!(scene.ids_changed(&core));
    scene.all(&core).unwrap();
    assert!(!scene.ids_changed(&core));
    scene.clear(&core);
    assert!(scene.ids_changed(&core));
}

#[test]
fn viewer_does_not_draw_resize_handles_even_if_selected() {
    let mut c = core("dark");
    let mut scene = SceneBuilder::new([1280., 800.], 2.);
    let edit_frame = scene.view(&c);
    c.set_capabilities(ref_core::Capabilities::viewer());
    let viewer_frame = scene.view(&c);
    assert!(
        viewer_frame.len() < edit_frame.len(),
        "viewer frame ({}) should omit the 8 resize handle draws present in edit frame ({})",
        viewer_frame.len(),
        edit_frame.len(),
    );
}

fn blank_board_core(items: Vec<ref_editor::Node>) -> Core {
    let mut c = Core::new(Box::new(MemStore::default()), 1);
    let board = ref_core::doc::Board::from_items("Markup", items, 1).expect("board");
    let _ = c.dispatch(Event::Open(board), &Default::default());
    let _ = c.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    c
}

fn make_node(id: &str, kind: ref_editor::Kind, x: f64, y: f64, w: f64, h: f64) -> ref_editor::Node {
    let mut n: ref_editor::Node = serde_json::from_value(serde_json::json!({
        "id": id,
        "kind": kind,
        "x": x,
        "y": y,
        "width": w,
        "height": h,
        "rotation": 0.0,
        "opacity": 1.0,
        "z": 1.0,
        "locked": false,
        "name": id,
        "fill": "#3b82f6",
        "stroke": "#111827",
        "strokeWidth": 4.0,
        "text": "",
        "fontSize": 16.0,
        "points": [],
        "asset": null,
        "url": null,
        "comment": ""
    }))
    .expect("node fixture");
    n.text_scale = 1.0;
    n
}

fn decoded_graphics(bytes: &[u8], node_id: u32) -> Vec<ref_canvas::protocol::Draw> {
    let frame = ref_canvas::protocol::decode(bytes).expect("valid frame");
    for op in frame.ops.into_iter().rev() {
        if let ref_canvas::protocol::Op::Content(id, ref_canvas::protocol::Content::Graphics(draws)) = op
            && id == node_id
        {
            return draws;
        }
    }
    Vec::new()
}

fn decoded_text(bytes: &[u8], node_id: u32) -> Vec<ref_canvas::protocol::TextRun> {
    let frame = ref_canvas::protocol::decode(bytes).expect("valid frame");
    for op in frame.ops.into_iter().rev() {
        if let ref_canvas::protocol::Op::Content(id, ref_canvas::protocol::Content::Text(runs)) = op
            && id == node_id
        {
            return runs;
        }
    }
    Vec::new()
}

#[test]
fn markup_shapes_strokes_heads_and_shadows_encode_and_decode_deterministically() {
    use ref_canvas::protocol::Geometry;
    use ref_editor::{Kind, LineEnd, ShapeKind, StrokeStyle};

    let mut rr = make_node("rr", Kind::Rectangle, 0., 0., 160., 100.);
    rr.shape = Some(ShapeKind::RoundedRect);
    rr.corner_radius = Some(20.0);
    rr.stroke_style = StrokeStyle::Dashed;
    rr.shadow = true;

    let mut star = make_node("star", Kind::Rectangle, 200., 0., 140., 140.);
    star.shape = Some(ShapeKind::Star);
    star.shape_points = Some(5);
    star.shape_ratio = Some(0.45);
    star.stroke_style = StrokeStyle::Sketchy;

    let mut poly = make_node("poly", Kind::Rectangle, 380., 0., 120., 120.);
    poly.shape = Some(ShapeKind::Polygon);
    poly.shape_points = Some(6);
    poly.stroke_style = StrokeStyle::Dotted;

    let mut bubble = make_node("bubble", Kind::Rectangle, 540., 0., 180., 100.);
    bubble.shape = Some(ShapeKind::SpeechBubble);
    bubble.tail = Some([0.2, 1.4]);
    bubble.shadow = true;

    let mut ellipse_dashed = make_node("ell", Kind::Ellipse, 760., 0., 120., 80.);
    ellipse_dashed.stroke_style = StrokeStyle::Dashed;

    let mut open_path = make_node("open-path", Kind::Path, 0., 220., 200., 60.);
    open_path.fill = "transparent".into();
    open_path.points = vec![[0., 0.], [80., 50.], [200., 20.]];
    open_path.stroke_style = StrokeStyle::Dashed;
    open_path.start_head = Some(LineEnd::Dot);
    open_path.end_head = Some(LineEnd::Arrow);
    open_path.shadow = true;

    let mut closed_path = make_node("closed-path", Kind::Path, 260., 220., 80., 80.);
    closed_path.fill = "transparent".into();
    closed_path.points = vec![[0., 0.], [80., 0.], [80., 80.], [0., 0.]];
    closed_path.end_head = Some(LineEnd::Arrow);

    let c = blank_board_core(vec![rr, star, poly, bubble, ellipse_dashed, open_path, closed_path]);
    let mut scene = SceneBuilder::new([1280., 800.], 2.);
    let bytes1 = scene.all(&c).expect("frame 1");
    let mut scene2 = SceneBuilder::new([1280., 800.], 2.);
    let bytes2 = scene2.all(&c).expect("frame 2");
    assert_eq!(bytes1, bytes2, "sketchy & procedural markup frames must be deterministic");

    let board = c.board().unwrap();
    let node_id = |id: &str| 16u32 + (board.index_of(id).unwrap() as u32) * 4;

    // RoundedRect (shadow fill + fill outline + dashed open stroke segments).
    let rr_draws = decoded_graphics(&bytes1, node_id("rr"));
    assert_eq!(rr_draws.len(), 3);
    assert_eq!(rr_draws[0].fill, 0x0000_0026);
    assert!(matches!(&rr_draws[1].geometry, Geometry::Path { paths, .. } if paths.len() == 1 && paths[0].closed));
    assert!(matches!(&rr_draws[2].geometry, Geometry::Path { paths, .. } if paths.len() > 2 && paths.iter().all(|p| !p.closed)));

    // Star with sketchy double-pass strokes (fill outline + >= 2 sketchy subpaths).
    let star_draws = decoded_graphics(&bytes1, node_id("star"));
    assert_eq!(star_draws.len(), 2);
    assert!(matches!(&star_draws[0].geometry, Geometry::Path { paths, .. } if paths[0].points.len() == 10 && paths[0].closed));
    assert!(matches!(&star_draws[1].geometry, Geometry::Path { paths, .. } if paths.len() >= 2 && paths.iter().all(|p| !p.closed)));

    // Polygon with dotted stroke (6 vertices closed fill + dotted open segments).
    let poly_draws = decoded_graphics(&bytes1, node_id("poly"));
    assert_eq!(poly_draws.len(), 2);
    assert!(matches!(&poly_draws[0].geometry, Geometry::Path { paths, .. } if paths[0].points.len() == 6 && paths[0].closed));
    assert!(matches!(&poly_draws[1].geometry, Geometry::Path { paths, .. } if paths.len() > 4));

    // SpeechBubble with external tail tip y = 1.4 * 100 = 140 and shadow offset (+6, +8).
    let bubble_draws = decoded_graphics(&bytes1, node_id("bubble"));
    assert_eq!(bubble_draws.len(), 2);
    let Geometry::Path { paths: shadow_p, .. } = &bubble_draws[0].geometry else { panic!("expected path shadow") };
    assert!(shadow_p[0].points.iter().any(|p| (p[0] - 42.0).abs() < 1e-2 && (p[1] - 148.0).abs() < 1e-2));
    let Geometry::Path { paths: body_p, .. } = &bubble_draws[1].geometry else { panic!("expected bubble path") };
    assert!(body_p[0].points.iter().any(|p| (p[0] - 36.0).abs() < 1e-2 && (p[1] - 140.0).abs() < 1e-2));

    // Dashed ellipse uses 64-segment outline + dashed stroke segments.
    let ell_draws = decoded_graphics(&bytes1, node_id("ell"));
    assert_eq!(ell_draws.len(), 2);
    assert!(matches!(&ell_draws[0].geometry, Geometry::Path { paths, .. } if paths[0].points.len() == 64 && paths[0].closed));
    assert!(matches!(&ell_draws[1].geometry, Geometry::Path { paths, .. } if paths.len() > 4));

    // Open multi-point dashed path with shadow + Dot start head + Arrow end head.
    let path_draws = decoded_graphics(&bytes1, node_id("open-path"));
    // Shadow: dashed path + arrow head + dot head (3 draws); Main: dashed path + arrow head + dot head (3 draws).
    assert_eq!(path_draws.len(), 6);
    assert!(path_draws[..3].iter().all(|d| d.stroke == 0x0000_0026 || d.fill == 0x0000_0026));
    assert!(matches!(&path_draws[3].geometry, Geometry::Path { paths, .. } if paths.len() > 2));
    assert!(matches!(path_draws[4].geometry, Geometry::Path { .. }));
    assert!(matches!(path_draws[5].geometry, Geometry::Ellipse(_)));

    // Closed path emits no heads (single draw).
    let closed_draws = decoded_graphics(&bytes1, node_id("closed-path"));
    assert_eq!(closed_draws.len(), 1);
}

#[test]
fn parametric_selection_handle_dot_drawn_only_for_single_editable_parametric_shape() {
    use ref_canvas::protocol::Geometry;
    use ref_editor::{Kind, ShapeKind};

    let mut rr = make_node("rr", Kind::Rectangle, 100., 80., 200., 120.);
    rr.shape = Some(ShapeKind::RoundedRect);
    rr.corner_radius = Some(24.0);

    let mut bubble = make_node("bubble", Kind::Rectangle, 400., 80., 200., 100.);
    bubble.shape = Some(ShapeKind::SpeechBubble);
    bubble.tail = Some([0.3, 1.3]);
    bubble.rotation = 90.0;

    let mut star = make_node("star", Kind::Rectangle, 100., 300., 160., 160.);
    star.shape = Some(ShapeKind::Star);
    star.shape_points = Some(5);
    star.shape_ratio = Some(0.4);

    let mut poly = make_node("poly", Kind::Rectangle, 400., 300., 160., 160.);
    poly.shape = Some(ShapeKind::Polygon);

    let mut c = blank_board_core(vec![rr.clone(), bubble.clone(), star.clone(), poly]);
    let mut scene = SceneBuilder::new([1280., 800.], 2.);

    let yellow_dots = |c: &Core, scene: &mut SceneBuilder| -> Vec<[f32; 4]> {
        let bytes = scene.view(c);
        decoded_graphics(&bytes, ref_scene::board::SELECTION)
            .into_iter()
            .filter_map(|d| match d.geometry {
                Geometry::Ellipse(e) if d.fill == 0xf59e_0bff && d.stroke == 0xffff_ffff && d.stroke_width == 1.5 => Some(e),
                _ => None,
            })
            .collect()
    };

    for id in ["rr", "bubble", "star"] {
        fixtures::select_named(&mut c, &[id]);
        let dots = yellow_dots(&c, &mut scene);
        assert_eq!(dots.len(), 1, "expected 1 yellow parametric handle dot for {id}");
        let item = c.board().unwrap().get(id).unwrap();
        let (_, local) = ref_core::markup::shape_param_handle(item).unwrap();
        let cam = c.camera();
        let world = if item.rotation == 0.0 {
            [item.x + local[0], item.y + local[1]]
        } else {
            let (sa, ca) = item.rotation.to_radians().sin_cos();
            let (dx, dy) = (local[0] - item.width / 2., local[1] - item.height / 2.);
            [item.x + item.width / 2. + dx * ca - dy * sa, item.y + item.height / 2. + dx * sa + dy * ca]
        };
        let want = cam.to_screen(world);
        assert!((f64::from(dots[0][0]) - want[0]).abs() < 0.5, "{id} x mismatch: {:?} vs {:?}", dots[0], want);
        assert!((f64::from(dots[0][1]) - want[1]).abs() < 0.5, "{id} y mismatch: {:?} vs {:?}", dots[0], want);
    }

    // Polygon has no parametric handle dot.
    fixtures::select_named(&mut c, &["poly"]);
    assert!(yellow_dots(&c, &mut scene).is_empty());

    // Multi-selection emits no parametric handle dot.
    fixtures::select_named(&mut c, &["rr", "star"]);
    assert!(yellow_dots(&c, &mut scene).is_empty());

    // Viewer mode emits no parametric handle dot even when a single star is selected.
    fixtures::select_named(&mut c, &["star"]);
    c.set_capabilities(ref_core::Capabilities::viewer());
    assert!(yellow_dots(&c, &mut scene).is_empty());
}

#[test]
fn shape_text_renders_and_edits_inside_shape_text_box() {
    use ref_editor::{Kind, ShapeKind};

    let mut star = make_node("star-text", Kind::Rectangle, 100., 100., 240., 240.);
    star.shape = Some(ShapeKind::Star);
    star.text = "Hello star".into();
    let [bx, by, bw, bh] = ref_core::markup::shape_text_box(&star);
    assert!(bx > 40.0 && by > 40.0, "star text box should be inset from outer bounds");

    let mut c = blank_board_core(vec![star.clone()]);
    let mut scene = SceneBuilder::new([1280., 800.], 2.);
    let bytes = scene.all(&c).expect("frame");
    // Text child node id is body(0) + 1 = 17.
    let runs = decoded_text(&bytes, 17);
    assert!(!runs.is_empty(), "expected text runs rendered inside star shape");
    for run in &runs {
        assert!(f64::from(run.x) >= bx - 0.5 && f64::from(run.x) <= bx + bw + 0.5, "run.x={} outside [{bx}, {}]", run.x, bx + bw);
        assert!(f64::from(run.baseline) >= by && f64::from(run.baseline) <= by + bh + 20.0, "run.baseline={} outside [{by}, {}]", run.baseline, by + bh);
    }

    // EditBox positions inline editor inside shape_text_box.
    let cam = c.camera();
    let eb = ref_scene::board::edit_box(&star, cam);
    let box_screen = cam.rect_to_screen([star.x + bx, star.y + by, bw, bh]);
    assert!(eb.at[0] >= box_screen[0] && eb.at[1] >= box_screen[1]);

    // Selecting text while editing emits text-sel-* overlay rects inside shape_text_box.
    fixtures::select_named(&mut c, &["star-text"]);
    let _ = c.dispatch(Event::TextStart, &Default::default());
    let _ = c.dispatch(Event::TextSelection(0..5), &Default::default());
    let ov = scene.overlay(&c);
    let sel_rects: Vec<[f32; 4]> = ov
        .parts
        .iter()
        .filter_map(|p| match p {
            ref_scene::Part::Rect { key, rect, .. } if key.starts_with("text-sel-") => Some(*rect),
            _ => None,
        })
        .collect();
    assert!(!sel_rects.is_empty(), "expected text-sel overlay rect for shape text");
    for r in sel_rects {
        assert!(f64::from(r[0]) >= box_screen[0] - 1.0 && f64::from(r[1]) >= box_screen[1] - 1.0);
    }
}

#[test]
fn light_moves_content_fingerprint_invalidates_on_markup_fields() {
    use ref_canvas::protocol::{Content, Op};
    use ref_editor::{Kind, ShapeKind, StrokeStyle};

    let mut shape = make_node("s1", Kind::Rectangle, 50., 50., 180., 120.);
    shape.shape = Some(ShapeKind::RoundedRect);
    shape.corner_radius = Some(16.0);
    let mut c = blank_board_core(vec![shape.clone()]);
    let mut scene = SceneBuilder::new([1280., 800.], 2.).with_light_moves(true);
    let _ = scene.all(&c).expect("initial frame");

    let has_graphics_op = |bytes: &[u8]| -> bool {
        ref_canvas::protocol::decode(bytes)
            .expect("valid frame")
            .ops
            .iter()
            .any(|op| matches!(op, Op::Content(16, Content::Graphics(_))))
    };

    let replace = |c: &mut Core, item: &ref_editor::Node| {
        let board = ref_core::doc::Board::from_items("Markup", vec![item.clone()], 1).expect("board");
        let _ = c.dispatch(Event::Open(board), &Default::default());
    };

    // Pure position move omits Content::Graphics.
    let mut moved = shape.clone();
    moved.x += 25.0;
    replace(&mut c, &moved);
    assert!(!has_graphics_op(&scene.items(&c, &["s1".into()])));

    // Mutating each markup field must invalidate content_fingerprint and re-emit Content::Graphics.
    let mutations: Vec<(&str, Box<dyn Fn(&mut ref_editor::Node)>)> = vec![
        ("stroke_style", Box::new(|n| n.stroke_style = StrokeStyle::Dashed)),
        ("corner_radius", Box::new(|n| n.corner_radius = Some(32.0))),
        ("shape", Box::new(|n| n.shape = Some(ShapeKind::Star))),
        ("shape_points", Box::new(|n| n.shape_points = Some(7))),
        ("shape_ratio", Box::new(|n| n.shape_ratio = Some(0.6))),
        ("tail", Box::new(|n| { n.shape = Some(ShapeKind::SpeechBubble); n.tail = Some([0.8, 1.3]); })),
    ];
    let mut cur = moved;
    for (label, mutate) in mutations {
        mutate(&mut cur);
        replace(&mut c, &cur);
        assert!(has_graphics_op(&scene.items(&c, &["s1".into()])), "expected Content::Graphics after mutating {label}");
    }
}

#[test]
fn filled_non_solid_ellipse_shadow_matches_polygon_fill_primitive() {
    use ref_canvas::protocol::{Content, Geometry, Op};
    use ref_editor::{Kind, StrokeStyle};

    let mut solid_el = make_node("e1", Kind::Ellipse, 10., 10., 120., 80.);
    solid_el.fill = "#4aa3ff".into();
    solid_el.shadow = true;
    solid_el.stroke_style = StrokeStyle::Solid;

    let mut dashed_el = solid_el.clone();
    dashed_el.id = "e2".into();
    dashed_el.x = 160.;
    dashed_el.stroke_style = StrokeStyle::Dashed;

    let c = blank_board_core(vec![solid_el, dashed_el]);
    let mut scene = SceneBuilder::new([1280., 800.], 2.);
    let decoded = ref_canvas::protocol::decode(&scene.all(&c).expect("frame")).expect("decode");

    let graphics: Vec<Vec<Geometry>> = decoded
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Content(id, Content::Graphics(draws)) if *id >= 16 && !draws.is_empty() => {
                Some(draws.iter().map(|d| d.geometry.clone()).collect())
            }
            _ => None,
        })
        .collect();
    assert_eq!(graphics.len(), 2, "expected 2 item graphics ops");

    // Solid ellipse keeps analytic Geometry::Ellipse for both shadow and body.
    let solid_shapes = &graphics[0];
    assert!(
        solid_shapes.iter().all(|s| matches!(s, Geometry::Ellipse(_))),
        "solid ellipse should use analytic Geometry::Ellipse"
    );

    // Non-solid filled ellipse uses polygon Geometry::Path for shadow + fill + expanded stroke (matching SVG export).
    let dashed_shapes = &graphics[1];
    assert!(
        dashed_shapes.iter().all(|s| matches!(s, Geometry::Path { .. })),
        "non-solid ellipse should use polygon Geometry::Path consistently for shadow and body"
    );
    assert_eq!(dashed_shapes.len(), 3, "shadow fill + main fill + dashed stroke");
}
