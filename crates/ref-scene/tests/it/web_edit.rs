//! Step-2 (E5) tests for `ref-scene`: overlay list snapshots, 64-ghost union cap, panel anchors,
//! cursor names, and `SceneBuilder::light_moves` (byte reduction, `ref_canvas::protocol::decode`,
//! and resize/content invalidation).
//!
//! Record overlay snapshots deliberately with:
//! `REF_SCENE_RECORD_OVERLAY=1 cargo test -p ref-scene --test it web_edit`
use ed25519_dalek::{Signer, SigningKey};
use ref_canvas::protocol::{self, Op};
use ref_core::action::Action;
use ref_core::gesture::{Button, Pointer};
use ref_core::select::CanvasCursor;
use ref_core::settings::Value;
use ref_core::ui::{Panel, Value as UiValue};
use ref_core::{Capabilities, Core, Device, Effect, Event, Store, fixtures, library};
use ref_editor::Node;
use ref_scene::{MAX_GHOSTS, Overlay, Part, SceneBuilder, cursor_name, overlay};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

struct FixedDevice(SigningKey);
impl Device for FixedDevice {
    fn now_ms(&self) -> u64 { 1_700_000_000_000 }
    fn node_id(&self) -> String {
        self.0.verifying_key().as_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }
    fn sign(&self, bytes: &[u8]) -> String {
        self.0.sign(bytes).to_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[derive(Clone, Default)]
struct MemStore(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);
impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.borrow().get(name).cloned() }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.to_vec());
        Ok(())
    }
}

const SIZE: [f32; 2] = [1280., 800.];

fn ptr(at: [f64; 2]) -> Pointer {
    Pointer { at, button: Button::Left, shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None }
}

fn setup_board(theme: &str) -> Core {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_device(Box::new(FixedDevice(SigningKey::from_bytes(&[7; 32]))));
    core.set_capabilities(Capabilities::web_editor());
    let _ = core.dispatch(Event::Set("theme".into(), Value::Text(theme.into())), &Default::default());
    let _ = fixtures::open_board(&mut core);
    let _ = core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, SIZE[1] as f64]), &Default::default());
    fixtures::demo_camera(&mut core);
    core
}

fn fixture_overlays() -> BTreeMap<String, Overlay> {
    let mut out = BTreeMap::new();

    // 1. Drag with snap guides & alignment guides.
    {
        let mut core = setup_board("dark");
        let _ = core.dispatch(Event::Set("snap".into(), Value::Bool(true)), &Default::default());
        fixtures::select_named(&mut core, &[fixtures::HERO]);
        let item = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
        let start = core.camera().to_screen([item.x + item.width / 2., item.y + item.height / 2.]);
        let state = core.ui_state(false, false);
        let _ = core.dispatch(Event::PointerDown(ptr(start)), &state);
        let _ = core.dispatch(Event::PointerMove(ptr([start[0] + 48., start[1] + 24.])), &state);
        out.insert("drag-guides".into(), SceneBuilder::new(SIZE, 2.).overlay(&core));
    }

    // 2. Active rotate gesture with angle HUD and rotate cursor.
    {
        let mut core = setup_board("dark");
        fixtures::select_named(&mut core, &[fixtures::HERO]);
        let item = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
        let top_mid = core.camera().to_screen([item.x + item.width / 2., item.y]);
        let zone = [top_mid[0], top_mid[1] - 14.];
        let state = core.ui_state(false, false);
        let _ = core.dispatch(Event::PointerDown(ptr(zone)), &state);
        let moved = [zone[0] + 70., zone[1] + 20.];
        let _ = core.dispatch(Event::PointerMove(ptr(moved)), &state);
        out.insert("rotate".into(), SceneBuilder::new(SIZE, 2.).overlay_with(&core, Some(moved), false));
    }

    // 3. Crop mode with scrims, thirds guides, handles and pixel badge.
    {
        let mut core = setup_board("dark");
        fixtures::crop_demo(&mut core);
        out.insert("crop".into(), SceneBuilder::new(SIZE, 2.).overlay(&core));
    }

    // 4. Text editing with a non-empty selection range.
    {
        let mut core = setup_board("dark");
        fixtures::select_named(&mut core, &["Lighting direction"]);
        let note = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
        let start = note.text.find("cool ghost teal").unwrap();
        let end = start + "cool ghost teal".chars().count();
        let state = core.ui_state(false, true);
        let _ = core.dispatch(Event::TextStart, &state);
        let _ = core.dispatch(Event::TextSelection(start..end), &state);
        out.insert("text-edit".into(), SceneBuilder::new(SIZE, 2.).overlay(&core));
    }

    // 5. Text editing with a collapsed caret.
    {
        let mut core = setup_board("dark");
        fixtures::select_named(&mut core, &["Lighting direction"]);
        let note = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
        let caret = note.text.find("cores.").unwrap() + "cores.".chars().count();
        let state = core.ui_state(false, true);
        let _ = core.dispatch(Event::TextStart, &state);
        let _ = core.dispatch(Event::TextSelection(caret..caret), &state);
        out.insert("text-caret".into(), SceneBuilder::new(SIZE, 2.).overlay(&core));
    }

    // 5b. Text selection and caret on a note rotated 30°: both carry the item's angle.
    {
        let mut core = setup_board("dark");
        fixtures::select_named(&mut core, &["Lighting direction"]);
        let mut note = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
        note.rotation = 30.;
        let _ = library::create_fixture(&mut core, "Rotated note", vec![note.clone()]);
        let _ = core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, SIZE[1] as f64]), &Default::default());
        fixtures::select_named(&mut core, &["Lighting direction"]);
        let start = note.text.find("cool ghost teal").unwrap();
        let end = start + "cool ghost teal".chars().count();
        let state = core.ui_state(false, true);
        let _ = core.dispatch(Event::TextStart, &state);
        let _ = core.dispatch(Event::TextSelection(start..end), &state);
        let scene = SceneBuilder::new(SIZE, 2.);
        out.insert("text-edit-rotated".into(), scene.overlay(&core));

        // Give the caret room so typing changes the projected bounds with the camera still.
        let _ = core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, 1600.]), &state);
        let initial = scene.overlay(&core);
        let next = format!("{}\nAnother line\nAnd another", note.text);
        let _ = core.dispatch(Event::Text(note.id, next), &state);
        let grown = scene.overlay(&core);
        assert_ne!(initial.selection_box, grown.selection_box);
        assert!(initial.selection_edit_key.is_some());
        assert_eq!(initial.selection_edit_key, grown.selection_edit_key);
    }

    // 6. Two collaborators with cursors, selections and a live marquee.
    {
        let mut core = setup_board("dark");
        fixtures::peers(&mut core, &[(0, [480., 240.]), (1, [820., 360.])]);
        let board_id = core.board_id().unwrap().to_owned();
        let state = core.ui_state(false, false);
        let _ = core.dispatch(
            Event::Net(ref_core::net::In::Presence {
                board: board_id.clone(),
                node: "1b2e1d7a0c4f8e11".into(),
                presence: ref_core::net::Presence {
                    cursor: Some([480. / fixtures::ZOOM, 240. / fixtures::ZOOM]),
                    selection: vec!["plate-2".into()],
                    drag_rect: None,
                    viewport: [0.; 4],
                    live: Vec::new(),
                },
            }),
            &state,
        );
        let _ = core.dispatch(
            Event::Net(ref_core::net::In::Presence {
                board: board_id,
                node: "3c7f5a9d2e1b0a22".into(),
                presence: ref_core::net::Presence {
                    cursor: Some([820. / fixtures::ZOOM, 360. / fixtures::ZOOM]),
                    selection: vec!["note-1".into()],
                    drag_rect: Some([600., 220., 260., 180.]),
                    viewport: [0.; 4],
                    live: Vec::new(),
                },
            }),
            &state,
        );
        let _ = core.dispatch(Event::Run(Action::FitAll), &state);
        out.insert("two-peers".into(), SceneBuilder::new(SIZE, 2.).overlay(&core));
    }

    // 7. Context menu open on selected hero item (tests panel anchors).
    {
        let mut core = setup_board("dark");
        fixtures::select_named(&mut core, &[fixtures::HERO]);
        let state = core.ui_state(false, false);
        let _ = core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:520,310".into(), UiValue::Click), &state);
        out.insert("context-menu".into(), SceneBuilder::new(SIZE, 2.).overlay(&core));
    }

    out
}

fn assert_all_keys_camel_case(v: &serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, val) in map {
                assert!(!k.contains('_'), "overlay JSON key {k:?} is not camelCase");
                assert_all_keys_camel_case(val);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                assert_all_keys_camel_case(item);
            }
        }
        _ => {}
    }
}

#[test]
fn overlay_snapshots_match_fixtures() {
    let cases = fixture_overlays();
    // Sanity checks on each fixture's semantic contents.
    let drag = &cases["drag-guides"];
    assert!(drag.parts.iter().any(|p| matches!(p, Part::Rect { key, .. } if key == "drag-active")));
    assert!(drag.parts.iter().any(|p| matches!(p, Part::Rect { key, dashed: true, .. } if key == "drag-ghost-0")));
    assert!(drag.parts.iter().any(|p| matches!(p, Part::Line { key, .. } if key == "drag-guide-v")));
    assert!(drag.parts.iter().any(|p| matches!(p, Part::Label { key, .. } if key == "drag-hud")));
    assert!(drag.parts.iter().any(|p| matches!(p, Part::Label { key, .. } if key == "snap-pill")));

    let rot = &cases["rotate"];
    assert!(rot.cursor.starts_with("rotate-"), "expected rotate cursor, got {}", rot.cursor);
    assert!(rot.parts.iter().any(|p| matches!(p, Part::Label { key, .. } if key == "rotate-hud")));

    let crop = &cases["crop"];
    assert!(crop.parts.iter().any(|p| matches!(p, Part::Rect { key, .. } if key == "crop-frame")));
    assert!(crop.parts.iter().any(|p| matches!(p, Part::Line { key, .. } if key == "crop-third-v0")));
    assert!(crop.parts.iter().any(|p| matches!(p, Part::Label { key, .. } if key == "crop-badge")));

    let text_sel = &cases["text-edit"];
    assert!(text_sel.parts.iter().any(|p| matches!(p, Part::Rect { key, .. } if key == "text-sel-0")));

    let turned = |p: &&Part| matches!(p, Part::Rect { key, angle, .. } | Part::Caret { key, angle, .. } if (key.starts_with("text-sel-") || key == "caret") && (*angle - 30f32.to_radians()).abs() < 1e-6);
    let rotated = &cases["text-edit-rotated"];
    assert!(rotated.parts.iter().filter(turned).count() >= 2, "{:?}", rotated.parts);
    assert!(!text_sel.parts.iter().any(|p| matches!(p, Part::Rect { angle, .. } | Part::Caret { angle, .. } if *angle != 0.)));

    let text_caret = &cases["text-caret"];
    assert!(text_caret.parts.iter().any(|p| matches!(p, Part::Caret { key, collapsed: true, .. } if key == "caret")));

    let peers = &cases["two-peers"];
    assert_eq!(peers.parts.iter().filter(|p| matches!(p, Part::Cursor { .. })).count(), 2);
    assert!(peers.parts.iter().filter(|p| matches!(p, Part::Rect { key, .. } if key.starts_with("peer-sel-"))).count() >= 2);

    let ctx = &cases["context-menu"];
    assert_eq!(ctx.context_menu_at, Some([520.0, 310.0]));
    assert!(ctx.selection_box.is_some());

    // Ensure every serialized JSON key across all fixtures is strictly camelCase.
    for ov in cases.values() {
        let val = serde_json::to_value(ov).unwrap();
        assert_all_keys_camel_case(&val);
    }

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/overlay_snapshots.json");
    let got = serde_json::to_string_pretty(&cases).unwrap() + "\n";
    if std::env::var_os("REF_SCENE_RECORD_OVERLAY").is_some() {
        std::fs::write(path, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(path).expect("overlay_snapshots.json missing");
    assert_eq!(got, want);
}

#[test]
fn ghost_limit_collapses_above_64_into_one_union_box() {
    for (count, expect_union) in [(MAX_GHOSTS, false), (MAX_GHOSTS + 1, true)] {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        core.set_capabilities(Capabilities::web_editor());
        let items: Vec<Node> = (0..count)
            .map(|n| {
                serde_json::from_value(serde_json::json!({
                    "id": format!("n-{n}"), "kind": "rectangle",
                    "x": (n % 10) as f64 * 120., "y": (n / 10) as f64 * 90.,
                    "width": 100, "height": 70, "rotation": 0, "opacity": 1, "z": n,
                    "locked": false, "name": format!("Item {n}"), "fill": "#ebd89c",
                    "stroke": "transparent", "strokeWidth": 0, "text": "", "fontSize": 16,
                    "points": [], "asset": null, "url": null, "comment": ""
                }))
                .unwrap()
            })
            .collect();
        let _ = library::create_fixture(&mut core, "Ghost cap", items);
        let _ = core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        let _ = core.dispatch(Event::Run(Action::SelectAll), &core.ui_state(false, false));
        let first = core.board().unwrap().get("n-0").unwrap().clone();
        let start = core.camera().to_screen([first.x + 50., first.y + 35.]);
        let state = core.ui_state(false, false);
        let _ = core.dispatch(Event::PointerDown(ptr(start)), &state);
        let _ = core.dispatch(Event::PointerMove(ptr([start[0] + 40., start[1] + 30.])), &state);

        let ov = overlay(&core);
        let individual = ov.parts.iter().filter(|p| matches!(p, Part::Rect { key, .. } if key.starts_with("drag-ghost-") && key != "drag-ghost-union")).count();
        let unions = ov.parts.iter().filter(|p| matches!(p, Part::Rect { key, dashed: true, .. } if key == "drag-ghost-union")).count();
        if expect_union {
            assert_eq!(individual, 0);
            assert_eq!(unions, 1);
        } else {
            assert_eq!(individual, MAX_GHOSTS);
            assert_eq!(unions, 0);
        }
    }
}

#[test]
fn selection_anchor_matches_core_toolbar_position() {
    let mut core = setup_board("dark");
    // Select a named frame so top_label_lift is non-zero.
    fixtures::select_named(&mut core, &["03 Concept background"]);
    let ov = SceneBuilder::new(SIZE, 2.).overlay(&core);
    let sel_box = ov.selection_box.expect("selectionBox present");
    assert!(ov.top_label_lift > 0.0, "named frame should carry non-zero topLabelLift");

    let bar_size = [260.0_f32, 38.0];
    let (core_pos, area) = ref_core::panels::selection::toolbar_position(&core, bar_size, SIZE)
        .expect("core toolbar_position");
    let overlay_pos = ref_core::panels::selection::place(sel_box, ov.top_label_lift, bar_size, area);
    assert!((core_pos[0] - overlay_pos[0]).abs() < 0.01);
    assert!((core_pos[1] - overlay_pos[1]).abs() < 0.01);
}

#[test]
fn cursor_names_cover_all_canvas_cursors() {
    assert_eq!(cursor_name(CanvasCursor::Default), "default");
    assert_eq!(cursor_name(CanvasCursor::Grab), "grab");
    assert_eq!(cursor_name(CanvasCursor::Grabbing), "grabbing");
    assert_eq!(cursor_name(CanvasCursor::Crosshair), "crosshair");
    assert_eq!(cursor_name(CanvasCursor::Resize(0.0)), "ew-resize");
    assert_eq!(cursor_name(CanvasCursor::Resize(45.0)), "nwse-resize");
    assert_eq!(cursor_name(CanvasCursor::Resize(90.0)), "ns-resize");
    assert_eq!(cursor_name(CanvasCursor::Resize(135.0)), "nesw-resize");
    assert_eq!(cursor_name(CanvasCursor::Resize(180.0)), "ew-resize");
    assert_eq!(cursor_name(CanvasCursor::Rotate(0.0)), "rotate-0");
    assert_eq!(cursor_name(CanvasCursor::Rotate(14.0)), "rotate-15");
    assert_eq!(cursor_name(CanvasCursor::Rotate(90.0)), "rotate-90");
    assert_eq!(cursor_name(CanvasCursor::Rotate(-15.0)), "rotate-345");
    assert_eq!(cursor_name(CanvasCursor::Rotate(359.0)), "rotate-0");
}

fn make_500_items() -> Vec<Node> {
    // Tile the real Studio fixture board (notes, tables, swatches, chips, frames, images) to 500 items.
    let template: Vec<Node> = fixtures::board_items()
        .into_iter()
        .filter(|n| n.kind != ref_editor::Kind::Page)
        .collect();
    let mut items = Vec::with_capacity(500);
    for n in 0..500 {
        let mut item = template[n % template.len()].clone();
        let tile = (n / template.len()) as f64;
        item.id = format!("item-{n}");
        item.locked = false;
        item.hidden = false;
        item.x += (tile % 5.0) * 2600.0;
        item.y += (tile / 5.0).floor() * 1400.0;
        item.z = n as f64;
        if item.kind == ref_editor::Kind::Image {
            item.asset = Some(format!("{:064x}", n + 1));
        }
        items.push(item);
    }
    items
}

#[test]
fn light_moves_shrinks_500_item_move_under_quarter_and_decodes() {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    let _ = library::create_fixture(&mut core, "500 items", make_500_items());
    let _ = core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, SIZE[1] as f64]), &Default::default());
    let _ = core.dispatch(Event::Run(Action::FitAll), &core.ui_state(false, false));

    let mut full_scene = SceneBuilder::new(SIZE, 2.);
    let mut light_scene = SceneBuilder::new(SIZE, 2.).with_light_moves(true);

    let full_all = full_scene.all(&core).expect("board open");
    let light_all = light_scene.all(&core).expect("board open");
    assert_eq!(full_all.len(), light_all.len(), "initial all() frame must match");

    // Move all 500 items via a real drag gesture (position only; content unchanged).
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::Run(Action::SelectAll), &state);
    let first = core.board().unwrap().get("item-0").unwrap().clone();
    let start = core.camera().to_screen([first.x + first.width / 2.0, first.y + first.height / 2.0]);
    let _ = core.dispatch(Event::PointerDown(ptr(start)), &state);
    let effects = core.dispatch(Event::PointerMove(ptr([start[0] + 40.0, start[1] + 25.0])), &state);
    let ids = effects
        .into_iter()
        .find_map(|e| match e {
            Effect::Items { changed, .. } => Some(changed),
            _ => None,
        })
        .expect("drag move emits Effect::Items");
    assert_eq!(ids.len(), 500);

    let full_move = full_scene.items(&core, &ids);
    let light_move = light_scene.items(&core, &ids);

    assert!(
        light_move.len() * 4 < full_move.len(),
        "expected light_moves frame ({} bytes) < 1/4 of full move frame ({} bytes)",
        light_move.len(),
        full_move.len(),
    );
    assert!(
        light_move.len() * 4 < full_all.len(),
        "expected light_moves frame ({} bytes) < 1/4 of full all() frame ({} bytes)",
        light_move.len(),
        full_all.len(),
    );

    let decoded = protocol::decode(&light_move).expect("light_moves frame must decode");
    let item_content_ops = decoded
        .ops
        .iter()
        .filter(|op| matches!(op, Op::Content(id, _) if *id >= 16))
        .count();
    let item_node_ops = decoded
        .ops
        .iter()
        .filter(|op| matches!(op, Op::Node(n) if n.id >= 16))
        .count();
    assert_eq!(item_node_ops, 500, "all 500 moved items must emit Op::Node");
    assert_eq!(item_content_ops, 0, "pure move must emit zero item Op::Content ops");
}

#[test]
fn light_moves_reemits_content_on_resize_crop_and_text_scale() {
    let mut core = setup_board("dark");
    let mut scene = SceneBuilder::new(SIZE, 2.).with_light_moves(true);
    let _ = scene.all(&core).expect("board open");

    let count_item_content = |bytes: &[u8]| -> usize {
        protocol::decode(bytes)
            .expect("valid frame")
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Content(id, _) if *id >= 16))
            .count()
    };

    // 1. Pure move on an image skips content.
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let img_id = core.selection()[0].clone();
    let img = core.board().unwrap().get(&img_id).unwrap().clone();
    let center = core.camera().to_screen([img.x + img.width / 2.0, img.y + img.height / 2.0]);
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::PointerDown(ptr(center)), &state);
    let _ = core.dispatch(Event::PointerMove(ptr([center[0] + 20.0, center[1] + 10.0])), &state);
    let _ = core.dispatch(Event::PointerUp(ptr([center[0] + 20.0, center[1] + 10.0])), &state);
    assert_eq!(count_item_content(&scene.items(&core, std::slice::from_ref(&img_id))), 0);

    // 2. Resize (width/height change via bottom-right handle) MUST emit content (plan review item 9).
    let img = core.board().unwrap().get(&img_id).unwrap().clone();
    let br = core.camera().to_screen([img.x + img.width, img.y + img.height]);
    let _ = core.dispatch(Event::PointerDown(ptr(br)), &state);
    let _ = core.dispatch(Event::PointerMove(ptr([br[0] + 40.0, br[1] + 30.0])), &state);
    let _ = core.dispatch(Event::PointerUp(ptr([br[0] + 40.0, br[1] + 30.0])), &state);
    let resized = core.board().unwrap().get(&img_id).unwrap().clone();
    assert!(resized.width > img.width, "corner drag should resize item");
    assert!(
        count_item_content(&scene.items(&core, std::slice::from_ref(&img_id))) > 0,
        "resize must re-emit content",
    );

    // 3. Subsequent pure move skips content again.
    let center2 = core.camera().to_screen([resized.x + resized.width / 2.0, resized.y + resized.height / 2.0]);
    let _ = core.dispatch(Event::PointerDown(ptr(center2)), &state);
    let _ = core.dispatch(Event::PointerMove(ptr([center2[0] + 15.0, center2[1]])), &state);
    let _ = core.dispatch(Event::PointerUp(ptr([center2[0] + 15.0, center2[1]])), &state);
    assert_eq!(count_item_content(&scene.items(&core, std::slice::from_ref(&img_id))), 0);

    // 4. Entering crop mode & dragging a crop edge MUST emit content.
    let _ = core.dispatch(Event::Run(Action::Crop), &state);
    let cropped_item = core.board().unwrap().get(&img_id).unwrap().clone();
    let tl = core.camera().to_screen([cropped_item.x, cropped_item.y]);
    let _ = core.dispatch(Event::PointerDown(ptr(tl)), &state);
    let _ = core.dispatch(Event::PointerMove(ptr([tl[0] + 30.0, tl[1] + 20.0])), &state);
    let _ = core.dispatch(Event::PointerUp(ptr([tl[0] + 30.0, tl[1] + 20.0])), &state);
    let _ = core.dispatch(Event::Run(Action::Crop), &state);
    assert!(
        count_item_content(&scene.items(&core, std::slice::from_ref(&img_id))) > 0,
        "crop change must re-emit content",
    );

    // 5. Corner-resizing a note changes text_scale & size and MUST emit content.
    fixtures::select_named(&mut core, &["Lighting direction"]);
    let note_id = core.selection()[0].clone();
    let note = core.board().unwrap().get(&note_id).unwrap().clone();
    let nbr = core.camera().to_screen([note.x + note.width, note.y + note.height]);
    let _ = core.dispatch(Event::PointerDown(ptr(nbr)), &state);
    let _ = core.dispatch(Event::PointerMove(ptr([nbr[0] + 40.0, nbr[1] + 25.0])), &state);
    let _ = core.dispatch(Event::PointerUp(ptr([nbr[0] + 40.0, nbr[1] + 25.0])), &state);
    let scaled = core.board().unwrap().get(&note_id).unwrap().clone();
    assert!((scaled.text_scale - note.text_scale).abs() > 1e-6 || (scaled.width - note.width).abs() > 1e-6);
    assert!(
        count_item_content(&scene.items(&core, std::slice::from_ref(&note_id))) > 0,
        "note resize / text_scale change must re-emit content",
    );
}

#[test]
fn light_moves_keep_screen_size_zoom_then_resize_reemits_content() {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    let mut note: Node = serde_json::from_value(serde_json::json!({
        "id": "note-kss", "kind": "note",
        "x": 100.0, "y": 100.0,
        "width": 200.0, "height": 100.0, "rotation": 0.0, "opacity": 1.0, "z": 1.0,
        "locked": false, "name": "Sticky", "fill": "#ebd89c",
        "stroke": "transparent", "strokeWidth": 0.0, "text": "Zoom test", "fontSize": 16.0,
        "textScale": 1.0, "keepScreenSize": true,
        "points": [], "asset": null, "url": null, "comment": ""
    }))
    .unwrap();
    ref_core::text::fit(&mut note);
    let (w0, h0) = (note.width, note.height);
    let _ = library::create_fixture(&mut core, "Keep screen size", vec![note]);
    let _ = core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, SIZE[1] as f64]), &Default::default());
    let mut cam = core.camera();
    cam.x = 0.0;
    cam.y = 0.0;
    cam.zoom = 1.0;
    core.set_camera(cam);

    let mut scene = SceneBuilder::new(SIZE, 2.).with_light_moves(true);
    let _ = scene.all(&core).expect("board open");

    // Zoom to 2x: view() -> view_parts() redraws the keep_screen_size note at on_screen (w0/2, h0/2, scale 0.5)
    // and must update content_hashes accordingly.
    cam.zoom = 2.0;
    core.set_camera(cam);
    let zoom_frame = scene.view(&core);
    let zoom_content_ops = protocol::decode(&zoom_frame)
        .expect("valid zoom frame")
        .ops
        .iter()
        .filter(|op| matches!(op, Op::Content(id, _) if *id >= 16))
        .count();
    assert!(zoom_content_ops > 0, "zoom change must redraw keep_screen_size note");

    // Now resize the note by 2x at zoom = 2.0 (stored 2*w0 x 2*h0, text_scale 2.0 -> on_screen w0 x h0, scale 1.0,
    // which matches the initial zoom = 1.0 fingerprint!).
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::Run(Action::SelectAll), &state);
    let item = core.board().unwrap().get("note-kss").unwrap().clone();
    let on_scr = ref_core::text::on_screen(&item, cam.zoom);
    let br = cam.to_screen([on_scr.x + on_scr.width, on_scr.y + on_scr.height]);
    let shift_ptr = |at| Pointer { shift: true, ..ptr(at) };
    let _ = core.dispatch(Event::PointerDown(shift_ptr(br)), &state);
    let _ = core.dispatch(Event::PointerMove(shift_ptr([br[0] + w0, br[1] + h0])), &state);
    let _ = core.dispatch(Event::PointerUp(shift_ptr([br[0] + w0, br[1] + h0])), &state);

    let resized = core.board().unwrap().get("note-kss").unwrap().clone();
    let resized_on_scr = ref_core::text::on_screen(&resized, cam.zoom);
    assert!((resized_on_scr.width - w0).abs() < 1e-6, "got on_screen width {} vs {}", resized_on_scr.width, w0);
    assert!((resized_on_scr.height - h0).abs() < 1e-6, "got on_screen height {} vs {}", resized_on_scr.height, h0);
    assert!((resized_on_scr.text_scale - 1.0).abs() < 1e-6, "got on_screen text_scale {}", resized_on_scr.text_scale);

    let resize_frame = scene.items(&core, &[String::from("note-kss")]);
    let resize_content_ops = protocol::decode(&resize_frame)
        .expect("valid resize frame")
        .ops
        .iter()
        .filter(|op| matches!(op, Op::Content(id, _) if *id >= 16))
        .count();
    assert!(
        resize_content_ops > 0,
        "2x resize after 2x zoom must re-emit board::content (content_hashes must not be stale)",
    );
}

#[test]
fn selection_anchor_ignores_hidden_items_consistently() {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    let visible: Node = serde_json::from_value(serde_json::json!({
        "id": "vis", "kind": "rectangle",
        "x": 100.0, "y": 120.0, "width": 160.0, "height": 80.0,
        "rotation": 0.0, "opacity": 1.0, "z": 1.0, "locked": false, "hidden": false,
        "name": "Visible", "fill": "#ebd89c", "stroke": "transparent", "strokeWidth": 0.0,
        "text": "", "fontSize": 16.0, "points": [], "asset": null, "url": null, "comment": ""
    }))
    .unwrap();
    let hidden: Node = serde_json::from_value(serde_json::json!({
        "id": "hid", "kind": "rectangle",
        "x": 900.0, "y": 600.0, "width": 200.0, "height": 150.0,
        "rotation": 0.0, "opacity": 1.0, "z": 2.0, "locked": false, "hidden": true,
        "name": "Hidden", "fill": "#ebd89c", "stroke": "transparent", "strokeWidth": 0.0,
        "text": "", "fontSize": 16.0, "points": [], "asset": null, "url": null, "comment": ""
    }))
    .unwrap();
    let _ = library::create_fixture(&mut core, "Visibility filter", vec![visible, hidden]);
    let _ = core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, SIZE[1] as f64]), &Default::default());
    let mut cam = core.camera();
    cam.x = 0.0;
    cam.y = 0.0;
    cam.zoom = 1.0;
    core.set_camera(cam);

    // Select both items: only the visible one should anchor the toolbar & overlay, and multi_selection_box is None.
    fixtures::select_named(&mut core, &["Visible", "Hidden"]);
    assert_eq!(core.multi_selection_box(), None);
    let (anchor_box, anchor_lift) = ref_core::panels::selection::selection_anchor(&core).expect("anchor");
    assert_eq!(anchor_box, [100.0, 120.0, 160.0, 80.0]);
    assert_eq!(anchor_lift, 0.0);

    let ov = SceneBuilder::new(SIZE, 2.).overlay(&core);
    assert_eq!(ov.selection_box, Some(anchor_box));
    assert_eq!(ov.top_label_lift, anchor_lift);

    let bar_size = [200.0_f32, 38.0];
    let (core_pos, area) = ref_core::panels::selection::toolbar_position(&core, bar_size, SIZE).expect("pos");
    let expected = ref_core::panels::selection::place(anchor_box, anchor_lift, bar_size, area);
    assert_eq!(core_pos, expected);

    // Selecting only the hidden item returns None for both.
    fixtures::select_named(&mut core, &["Hidden"]);
    assert_eq!(ref_core::panels::selection::selection_anchor(&core), None);
    assert_eq!(ref_core::panels::selection::toolbar_position(&core, bar_size, SIZE), None);
    assert_eq!(SceneBuilder::new(SIZE, 2.).overlay(&core).selection_box, None);
}

#[test]
fn overlay_omits_caret_and_text_sel_when_not_editing() {
    let mut core = setup_board("dark");
    fixtures::select_named(&mut core, &["Lighting direction"]);
    let state = core.ui_state(false, false);
    // Dispatch TextSelection without TextStart: edit_caret() is None so no caret or text-sel-* may be emitted.
    let _ = core.dispatch(Event::TextSelection(0..5), &state);
    assert!(core.edit_caret().is_none());
    let ov = SceneBuilder::new(SIZE, 2.).overlay(&core);
    assert!(!ov.parts.iter().any(|p| matches!(p, Part::Caret { .. })));
    assert!(!ov.parts.iter().any(|p| matches!(p, Part::Rect { key, .. } if key.starts_with("text-sel-"))));
}

#[test]
fn group_selection_zoom_draws_only_the_group_outline_and_handles() {
    use ref_canvas::protocol::{Content, Geometry};
    use ref_core::gesture::Wheel;
    use ref_core::tool::{Tool, place};
    use ref_scene::board::SELECTION;

    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::macos());
    let items = [("a", [300., 250.]), ("b", [600., 450.])].map(|(id, at)| {
        let mut item = place(Tool::Rectangle, at, 1., 0).unwrap();
        item.id = id.into();
        item
    });
    let board = ref_core::doc::Board::from_items("Zoom group", items.into(), 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, SIZE[1] as f64]), &Default::default());
    // A locked group (the v2 default) shows no transform handles; this test needs them.
    core.dispatch(Event::Set("groupsLockedByDefault".into(), ref_core::settings::Value::Bool(false)), &Default::default());
    for action in [Action::SelectAll, Action::Group] {
        core.dispatch(Event::Run(action), &core.ui_state(false, false));
    }
    let mut scene = SceneBuilder::new(SIZE, 2.);
    let _ = scene.all(&core);

    let zoom_before = core.camera().zoom;
    let effects = core.dispatch(
        Event::Wheel(Wheel {
            at: [640., 400.],
            dx: 0.,
            dy: -2.,
            ctrl: true,
            shift: false,
            alt: false,
            lines: false,
            precise: true,
        }),
        &Default::default(),
    );
    assert_eq!(effects, vec![Effect::View]);
    assert_ne!(core.camera().zoom, zoom_before);
    let overlay = core.group_selection_overlay().unwrap();
    assert_eq!(overlay.handles.len(), 8);
    let decoded = protocol::decode(&scene.view(&core)).expect("valid view frame");
    let mut selection_graphics = decoded.ops.iter().filter_map(|op| match op {
        Op::Content(SELECTION, Content::Graphics(draws)) => Some(draws),
        _ => None,
    });
    let draws = selection_graphics.next().expect("selection graphics");
    assert!(selection_graphics.next().is_none());

    assert_eq!(draws.len(), 2 * (1 + overlay.handles.len()));
    let [tl, tr, br, bl] = overlay.corners;
    let group_geo = Geometry::Path {
        holes: false,
        paths: vec![protocol::Subpath {
            closed: false,
            points: [tl, tr, br, bl, tl].map(|pt| pt.map(|v| v as f32)).into(),
        }],
    };
    let halo = ref_core::theme::selection_halo(ref_core::theme::ACCENT);
    assert_eq!(draws[0].geometry, group_geo);
    assert_eq!(draws[0].stroke, halo);
    assert_eq!(draws[0].stroke_width, ref_core::theme::SELECTION_STROKE + ref_core::theme::SELECTION_HALO_EXTRA);
    assert_eq!(draws[1].geometry, group_geo);
    assert_eq!(draws[1].stroke, ref_core::theme::ACCENT);
    assert_eq!(draws[1].stroke_width, ref_core::theme::SELECTION_STROKE);
    let size = core.handle_metrics().drawn_size;
    for (pair, [x, y]) in draws[2..].chunks_exact(2).zip(overlay.handles) {
        let bounds = [x as f32 - size / 2., y as f32 - size / 2., size, size];
        assert_eq!(pair[0].geometry, Geometry::RoundRect(bounds, 2.));
        assert_eq!(pair[0].stroke, halo);
        assert_eq!(pair[0].fill, 0);
        assert_eq!(pair[1].geometry, Geometry::RoundRect(bounds, 2.));
        assert_eq!(pair[1].stroke, ref_core::theme::ACCENT);
    }
}

#[test]
fn gizmo_handles_stay_solid_on_a_press_and_fade_only_during_a_transform_drag() {
    use ref_canvas::protocol::Content;
    use ref_core::tool::{Tool, place};
    use ref_scene::board::SELECTION;

    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    let mut item = place(Tool::Rectangle, [300., 250.], 1., 0).unwrap();
    item.id = "a".into();
    let board = ref_core::doc::Board::from_items("Fade", vec![item], 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    core.dispatch(Event::Viewport([0., 0., SIZE[0] as f64, SIZE[1] as f64]), &Default::default());
    let handle_fills = |core: &Core| -> Vec<u32> {
        let mut scene = SceneBuilder::new(SIZE, 2.);
        let decoded = protocol::decode(&scene.view(core)).expect("valid view frame");
        decoded
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Content(SELECTION, Content::Graphics(draws)) => Some(
                    draws
                        .iter()
                        .filter(|d| matches!(d.geometry, protocol::Geometry::RoundRect(..)) && d.fill != 0)
                        .map(|d| d.fill)
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    };

    let item = core.board().unwrap().get("a").unwrap().clone();
    let centre = core.camera().to_screen([item.x + item.width / 2., item.y + item.height / 2.]);
    let (down, up) = (ptr(centre), ptr(centre));
    core.dispatch(Event::PointerDown(down.clone()), &core.ui_state(false, false));
    core.dispatch(Event::PointerUp(up), &core.ui_state(false, false));
    let solid = handle_fills(&core);
    assert_eq!(solid.len(), 8, "a selected item draws its 8 solid handles");

    // Holding the item arms a move but has not dragged yet: the handles stay solid.
    core.dispatch(Event::PointerDown(down.clone()), &core.ui_state(false, false));
    assert!(!core.transform_dragging(), "a plain press is not a transform drag");
    assert_eq!(handle_fills(&core), solid, "no fade on a press without movement");
    let moved = ptr([centre[0] + 20., centre[1]]);
    core.dispatch(Event::PointerMove(moved.clone()), &core.ui_state(false, false));
    assert!(core.transform_dragging());
    assert_ne!(handle_fills(&core), solid, "a real move drag fades the handles");
    core.dispatch(Event::PointerUp(moved), &core.ui_state(false, false));
    assert!(!core.transform_dragging() && handle_fills(&core) == solid, "solid again after release");

    // A resize handle drag fades them too, only once the pointer moves.
    let item = core.board().unwrap().get("a").unwrap().clone();
    let corner = core.camera().to_screen([item.x + item.width, item.y + item.height]);
    core.dispatch(Event::PointerDown(ptr(corner)), &core.ui_state(false, false));
    assert!(!core.transform_dragging(), "a press on a handle is not a drag yet");
    assert_eq!(handle_fills(&core), solid);
    let pulled = ptr([corner[0] + 30., corner[1] + 30.]);
    core.dispatch(Event::PointerMove(pulled.clone()), &core.ui_state(false, false));
    assert!(core.transform_dragging());
    assert_ne!(handle_fills(&core), solid, "a real resize drag fades the handles");
    core.dispatch(Event::PointerUp(pulled), &core.ui_state(false, false));
    assert!(!core.transform_dragging());
}
