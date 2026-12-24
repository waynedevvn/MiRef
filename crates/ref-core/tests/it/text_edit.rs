use ref_core::camera::Camera;
use ref_core::doc::Board;
use ref_core::gesture::{Button, Pointer};
use ref_core::keys::Chord;
use ref_core::settings::Value;
use ref_core::tool::{Tool, place};
use ref_core::{Capabilities, Core, Effect, Event, Platform, Store, text};
use ref_editor::{Node, TextFormat, TextPara};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Clone, Default)]
struct MemStore(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);

impl Store for MemStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.0.borrow().get(name).cloned()
    }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.into());
        Ok(())
    }
}

fn pointer(at: [f64; 2], clicks: u32) -> Pointer {
    Pointer {
        at,
        button: Button::Left,
        shift: false,
        alt: false,
        cmd: false,
        ctrl: false,
        clicks,
        space: false, held: None,
        pressure: None,
    }
}

fn key(k: &str, shift: bool) -> Chord {
    Chord { key: k.into(), cmd: false, ctrl: false, alt: false, shift }
}

fn make_note(id: &str, x: f64, y: f64, content: &str, width: Option<f64>) -> Node {
    let mut note = place(Tool::Note, [x + 120., y + 80.], 1., 0).unwrap();
    note.id = id.into();
    note.x = x;
    note.y = y;
    note.text = content.into();
    note.font_size = 18.;
    note.text_box = width.map(|w| [w, 40.]);
    text::fit(&mut note);
    note
}

fn setup_editing(note: Node, viewport: [f64; 4]) -> Core {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    core.set_platform(Platform::Mac);
    let id = note.id.clone();
    let board = Board::from_items("Board", vec![note], 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    core.dispatch(Event::Viewport(viewport), &Default::default());
    // Select the note via pointer click or direct selection setup via double-click / select-all.
    let state = core.ui_state(false, false);
    core.dispatch(Event::Key(Chord { key: "a".into(), cmd: true, ctrl: false, alt: false, shift: false }), &state);
    assert_eq!(core.selection(), &[id]);
    let editing = core.ui_state(false, true);
    core.dispatch(Event::TextStart, &editing);
    core
}

fn caret_center(rect: [f32; 4]) -> [f64; 2] {
    [f64::from(rect[0]) + f64::from(rect[2]) / 2., f64::from(rect[1]) + f64::from(rect[3]) / 2.]
}

#[test]
fn index_at_round_trips_every_character_across_fixtures_and_widths() {
    let fixtures = [
        "Hello world, this is a wrapped reference note for testing caret hit testing.",
        "Tiếng Việt: khoá bảng, huỷ thay đổi và xoá ghi chú nhanh.",
        "日本語のテキスト折り返しテストと中文排版测试",
        "한글 텍스트 줄바꿈 테스트와 mixed ASCII words",
        "Palette 🎨 notes ✨ and board 🖼 icons",
        "First line\n\nThird line after blank\nTrailing newline\n",
        "Multiple   spaces   and trailing ",
        "",
    ];
    let widths = [120., 240., 480.];
    let cameras = [
        Camera { x: 0., y: 0., zoom: 1., flip_x: false },
        Camera { x: 80., y: -30., zoom: 1.5, flip_x: false },
        Camera { x: 900., y: 40., zoom: 1.25, flip_x: true },
    ];

    for fixture in fixtures {
        let char_count = fixture.chars().count();
        for width in widths {
            let note = make_note("n1", 60., 80., fixture, Some(width));
            let mut core = Core::new(Box::new(MemStore::default()), 1);
            let board = Board::from_items("Board", vec![note.clone()], 1).unwrap();
            core.dispatch(Event::Open(board), &Default::default());

            for cam in cameras {
                core.set_camera(cam);
                for i in 0..=char_count {
                    core.dispatch(Event::TextSelection(i..i), &Default::default());
                    let rects = core.text_selection_rects(&note);
                    assert_eq!(
                        rects.len(),
                        1,
                        "expected 1 caret rect for fixture={fixture:?} width={width} i={i}"
                    );
                    assert!(rects[0].1, "rect must be marked as caret");
                    let center = caret_center(rects[0].0);
                    let hit = text::index_at(&note, center, &cam);
                    assert_eq!(
                        hit, i,
                        "index_at mismatch for fixture={fixture:?} width={width} cam={cam:?} i={i} center={center:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn index_at_works_for_aligned_and_rotated_notes() {
    for align in [1u8, 2u8, 3u8] {
        let mut note = make_note("n1", 100., 100., "Centered and justified text across multiple lines here", Some(160.));
        note.text_format = Some(TextFormat {
            runs: vec![text::base_run(&note)],
            paras: vec![TextPara { align, top: 0., bottom: 0., indent: 0., line_height: 1.2 }],
            padding: [12., 12.],
        });
        text::fit(&mut note);
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let board = Board::from_items("Board", vec![note.clone()], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let cam = core.camera();
        for i in 0..=note.text.chars().count() {
            core.dispatch(Event::TextSelection(i..i), &Default::default());
            let rects = core.text_selection_rects(&note);
            assert_eq!(rects.len(), 1);
            let hit = text::index_at(&note, caret_center(rects[0].0), &cam);
            assert_eq!(hit, i, "align={align} i={i}");
        }
    }

    // Rotated note round-trip.
    let mut rot = make_note("r1", 200., 150., "Rotated note\nSecond line", Some(220.));
    rot.rotation = 30.;
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    let board = Board::from_items("Board", vec![rot.clone()], 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    let cam = core.camera();
    for i in 0..=rot.text.chars().count() {
        core.dispatch(Event::TextSelection(i..i), &Default::default());
        let rects = core.text_selection_rects(&rot);
        assert_eq!(rects.len(), 1);
        let hit = text::index_at(&rot, caret_center(rects[0].0), &cam);
        assert_eq!(hit, i, "rotated i={i}");
    }
}

/// Corners of `rect` turned by `angle` radians about `centre`.
fn corners(rect: [f64; 4], angle: f64, centre: [f64; 2]) -> Vec<[f64; 2]> {
    let (s, c) = angle.sin_cos();
    [[0., 0.], [1., 0.], [1., 1.], [0., 1.]]
        .iter()
        .map(|f| {
            let (dx, dy) = (rect[0] + f[0] * rect[2] - centre[0], rect[1] + f[1] * rect[3] - centre[1]);
            [centre[0] + dx * c - dy * s, centre[1] + dx * s + dy * c]
        })
        .collect()
}

fn rect_centre(r: [f64; 4]) -> [f64; 2] {
    [r[0] + r[2] / 2., r[1] + r[3] / 2.]
}

#[test]
fn caret_and_selection_of_a_rotated_note_turn_with_it() {
    let flat = make_note("n1", 200., 150., "Rotated note\nSecond line", Some(220.));
    let mut rot = flat.clone();
    rot.rotation = 30.;
    let mut flat_core = setup_editing(flat.clone(), [0., 0., 1200., 800.]);
    let mut rot_core = setup_editing(rot.clone(), [0., 0., 1200., 800.]);
    let cam = rot_core.camera();
    assert_eq!(cam, flat_core.camera());
    assert_eq!(text::screen_angle(&flat, &cam), 0.);
    let angle = text::screen_angle(&rot, &cam);
    assert!((angle - 30f64.to_radians()).abs() < 1e-12);
    let pivot = cam.to_screen([rot.x + rot.width / 2., rot.y + rot.height / 2.]);
    let close = |a: &[[f64; 2]], b: &[[f64; 2]]| a.iter().zip(b).all(|(p, q)| (p[0] - q[0]).abs() < 0.01 && (p[1] - q[1]).abs() < 0.01);
    for range in [5..5, 3..18] {
        for core in [&mut flat_core, &mut rot_core] {
            core.dispatch(Event::TextSelection(range.clone()), &core.ui_state(false, true));
        }
        // The caret: the rotated caret's corners are the upright caret's corners turned 30° about the note centre.
        let (fc, rc) = (flat_core.edit_caret().unwrap(), rot_core.edit_caret().unwrap());
        assert!(close(&corners(rc, angle, rect_centre(rc)), &corners(fc, angle, pivot)), "caret {range:?}: {fc:?} {rc:?}");
        // Every selection highlight too.
        let (fr, rr) = (flat_core.text_selection_rects(&flat), rot_core.text_selection_rects(&rot));
        assert_eq!(fr.len(), rr.len());
        for ((f, _), (r, _)) in fr.iter().zip(&rr) {
            let (f, r) = (f.map(f64::from), r.map(f64::from));
            assert!(close(&corners(r, angle, rect_centre(r)), &corners(f, angle, pivot)), "sel {range:?}: {f:?} {r:?}");
        }
    }
}

#[test]
fn vertical_and_line_navigation_keys_move_by_layout_and_extend_with_shift() {
    let content = "Alpha beta gamma\nDelta epsilon\n\nZeta eta theta";
    let note = make_note("n1", 40., 80., content, Some(400.));
    let mut core = setup_editing(note.clone(), [0., 0., 1200., 800.]);
    let editing = core.ui_state(false, true);

    // Place caret at column 6 on line 1 ("Alpha |beta gamma").
    core.dispatch(Event::TextSelection(6..6), &editing);
    let start_caret = core.edit_caret().expect("caret while editing");

    // Down lands on line 2 at the nearest column.
    let fx = core.dispatch(Event::TextKey(key("ArrowDown", false)), &editing);
    assert!(fx.contains(&Effect::View));
    let on_line2 = core.text_selection().unwrap();
    assert_eq!(on_line2.start, on_line2.end);
    let line2_start = "Alpha beta gamma\n".chars().count();
    let line2_end = "Alpha beta gamma\nDelta epsilon".chars().count();
    assert!(
        on_line2.start > line2_start && on_line2.start < line2_end,
        "expected caret inside line 2 ({line2_start}..{line2_end}), got {on_line2:?}"
    );
    let line2_caret = core.edit_caret().unwrap();
    assert!(line2_caret[1] > start_caret[1], "caret y should move down");
    assert!((line2_caret[0] - start_caret[0]).abs() < 12., "caret x should stay near column");

    // Up returns to the exact starting column on line 1.
    core.dispatch(Event::TextKey(key("ArrowUp", false)), &editing);
    assert_eq!(core.text_selection(), Some(6..6));

    // Stepping down across an empty middle line preserves preferred X onto line 4.
    core.dispatch(Event::TextKey(key("ArrowDown", false)), &editing); // line 2
    core.dispatch(Event::TextKey(key("ArrowDown", false)), &editing); // blank line 3
    let blank_idx = "Alpha beta gamma\nDelta epsilon\n".chars().count();
    assert_eq!(core.text_selection(), Some(blank_idx..blank_idx));
    core.dispatch(Event::TextKey(key("ArrowDown", false)), &editing); // line 4
    let line4_pos = core.text_selection().unwrap().start;
    let line4_start = blank_idx + 1;
    assert!(line4_pos > line4_start + 2, "preferred X should carry over blank line onto line 4");

    // Home and End navigate to visual line start and end.
    core.dispatch(Event::TextKey(key("Home", false)), &editing);
    assert_eq!(core.text_selection(), Some(line4_start..line4_start));
    core.dispatch(Event::TextKey(key("End", false)), &editing);
    let total = content.chars().count();
    assert_eq!(core.text_selection(), Some(total..total));

    // Shift+Up extends selection backward from end of line 4.
    core.dispatch(Event::TextKey(key("ArrowUp", true)), &editing);
    assert_eq!(core.text_selection(), Some(blank_idx..total));
    assert!(core.text_selection_backward());
    // edit_caret tracks the active (backward) focus end on the blank line.
    let caret_backward = core.edit_caret().unwrap();
    assert!(caret_backward[1] < line2_caret[1] + 80.);

    // Shift+Home from middle of line 1 selects backward to 0.
    core.dispatch(Event::TextSelection(6..6), &editing);
    core.dispatch(Event::TextKey(key("Home", true)), &editing);
    assert_eq!(core.text_selection(), Some(0..6));
    assert!(core.text_selection_backward());

    // Shift+End from 6 selects forward to end of line 1.
    core.dispatch(Event::TextSelection(6..6), &editing);
    core.dispatch(Event::TextKey(key("End", true)), &editing);
    let line1_end = "Alpha beta gamma".chars().count();
    assert_eq!(core.text_selection(), Some(6..line1_end));
    assert!(!core.text_selection_backward());

    // Left / Right stay native (not handled by core).
    assert!(core.dispatch(Event::TextKey(key("ArrowLeft", false)), &editing).is_empty());
    assert!(core.dispatch(Event::TextKey(key("ArrowRight", false)), &editing).is_empty());
}

#[test]
fn page_up_and_page_down_move_multiple_lines() {
    let lines: Vec<String> = (1..=30).map(|i| format!("Line number {i:02} with sample text")).collect();
    let content = lines.join("\n");
    let note = make_note("n1", 40., 80., &content, Some(400.));
    let mut core = setup_editing(note, [0., 0., 800., 300.]);
    let editing = core.ui_state(false, true);

    core.dispatch(Event::TextSelection(4..4), &editing);
    let y0 = core.edit_caret().unwrap()[1];

    core.dispatch(Event::TextKey(key("PageDown", false)), &editing);
    let after_pgdn = core.text_selection().unwrap().start;
    assert!(after_pgdn > 60, "PageDown should jump several lines, landed at {after_pgdn}");

    // Shift+PageUp extends back toward the start.
    core.dispatch(Event::TextKey(key("PageUp", true)), &editing);
    let sel = core.text_selection().unwrap();
    assert!(sel.start < after_pgdn && sel.end == after_pgdn);
    assert!(core.text_selection_backward());
    let _ = y0;
}

#[test]
fn pointer_click_drag_double_click_word_and_triple_click_paragraph() {
    let content = "Hello Tiếng world\nSecond paragraph line";
    let note = make_note("n1", 100., 100., content, Some(500.));
    let mut core = setup_editing(note.clone(), [0., 0., 1200., 800.]);
    let editing = core.ui_state(false, true);

    let pos_of = |core: &mut Core, i: usize| -> [f64; 2] {
        core.dispatch(Event::TextSelection(i..i), &editing);
        caret_center(core.text_selection_rects(&note)[0].0)
    };

    let p2 = pos_of(&mut core, 2);   // inside "Hello"
    let p8 = pos_of(&mut core, 8);   // inside "Tiếng"
    let p14 = pos_of(&mut core, 14); // inside "world"
    let p22 = pos_of(&mut core, 22); // inside "Second"

    // Single click sets caret.
    core.dispatch(Event::PointerDown(pointer(p8, 1)), &editing);
    core.dispatch(Event::PointerUp(pointer(p8, 1)), &editing);
    assert_eq!(core.text_selection(), Some(8..8));

    // Drag forward selects range 2..14.
    core.dispatch(Event::PointerDown(pointer(p2, 1)), &editing);
    core.dispatch(Event::PointerMove(pointer(p14, 0)), &editing);
    core.dispatch(Event::PointerUp(pointer(p14, 1)), &editing);
    assert_eq!(core.text_selection(), Some(2..14));
    assert!(!core.text_selection_backward());

    // Drag backward selects range 2..14 with backward direction.
    core.dispatch(Event::PointerDown(pointer(p14, 1)), &editing);
    core.dispatch(Event::PointerMove(pointer(p2, 0)), &editing);
    core.dispatch(Event::PointerUp(pointer(p2, 1)), &editing);
    assert_eq!(core.text_selection(), Some(2..14));
    assert!(core.text_selection_backward());

    // Double click selects the Vietnamese word "Tiếng" (indices 6..11).
    core.dispatch(Event::PointerDown(pointer(p8, 2)), &editing);
    core.dispatch(Event::PointerUp(pointer(p8, 2)), &editing);
    let sel = core.text_selection().unwrap();
    let selected: String = content.chars().skip(sel.start).take(sel.end - sel.start).collect();
    assert_eq!(selected, "Tiếng");

    // Triple click selects the whole second paragraph.
    core.dispatch(Event::PointerDown(pointer(p22, 3)), &editing);
    core.dispatch(Event::PointerUp(pointer(p22, 3)), &editing);
    let sel = core.text_selection().unwrap();
    let selected: String = content.chars().skip(sel.start).take(sel.end - sel.start).collect();
    assert_eq!(selected, "Second paragraph line");

    // Pointer cancel aborts an active drag without moving the item.
    let before_xy = {
        let n = core.board().unwrap().get("n1").unwrap();
        (n.x, n.y)
    };
    core.dispatch(Event::PointerDown(pointer(p2, 1)), &editing);
    core.dispatch(Event::PointerMove(pointer(p8, 0)), &editing);
    core.dispatch(Event::PointerCancel, &editing);
    let after_xy = {
        let n = core.board().unwrap().get("n1").unwrap();
        (n.x, n.y)
    };
    assert_eq!(before_xy, after_xy, "editing pointer drag must never move the note");

    // Pointer down outside the note ends text editing and falls through to normal canvas handling.
    let down_fx = core.dispatch(Event::PointerDown(pointer([10., 10.], 1)), &editing);
    assert!(down_fx.contains(&Effect::EndEdit), "down outside edited note must emit EndEdit: {down_fx:?}");
    assert_eq!(core.edit_caret(), None, "edit_caret must clear after outside down ends edit");
    core.dispatch(Event::PointerUp(pointer([10., 10.], 1)), &editing);
    assert!(core.selection().is_empty(), "click outside edited note should fall through");
}

#[test]
fn caret_stays_inside_300px_viewport_on_selection_viewport_and_text_changes_unless_locked() {
    let lines: Vec<String> = (1..=25).map(|i| format!("Paragraph line {i}")).collect();
    let content = lines.join("\n");
    let note = make_note("n1", 40., 40., &content, Some(300.));
    let total = content.chars().count();

    let mut core = setup_editing(note, [0., 0., 400., 300.]);
    let editing = core.ui_state(false, true);

    // Move caret to the very last line: camera must pan so the caret is inside [0..400, 0..300].
    let fx = core.dispatch(Event::TextSelection(total..total), &editing);
    assert!(fx.contains(&Effect::View));
    let caret = core.edit_caret().expect("caret while editing");
    assert!(caret[1] >= 0. && caret[1] + caret[3] <= 300., "caret out of 300px viewport: {caret:?}");
    assert!(caret[0] >= 0. && caret[0] + caret[2] <= 400., "caret x out of viewport: {caret:?}");
    assert!(core.camera().y < 0., "camera should have panned upward to reveal last line");

    // Shrinking the viewport further (like a phone keyboard appearing) pans again to keep caret visible.
    let cam_y_before = core.camera().y;
    let fx = core.dispatch(Event::Viewport([0., 0., 400., 180.]), &editing);
    assert!(fx.contains(&Effect::View));
    let caret = core.edit_caret().unwrap();
    assert!(caret[1] >= 0. && caret[1] + caret[3] <= 180., "caret out of shrunk 180px viewport: {caret:?}");
    assert!(core.camera().y < cam_y_before);

    // Appending new lines via Event::Text + TextSelection keeps the new bottom caret visible.
    let extended = format!("{content}\nExtra 1\nExtra 2\nExtra 3");
    let ext_len = extended.chars().count();
    core.dispatch(Event::Text("n1".into(), extended), &editing);
    core.dispatch(Event::TextSelection(ext_len..ext_len), &editing);
    let caret = core.edit_caret().unwrap();
    assert!(caret[1] >= 0. && caret[1] + caret[3] <= 180., "caret out of viewport after text growth: {caret:?}");

    // When canvas is locked, camera must NOT pan!
    core.dispatch(Event::Set("canvasLocked".into(), Value::Bool(true)), &editing);
    let locked_cam = core.camera();
    core.dispatch(Event::TextSelection(0..0), &editing);
    assert_eq!(core.camera(), locked_cam, "locked canvas must not pan on TextSelection");
    core.dispatch(Event::Viewport([0., 0., 400., 120.]), &editing);
    assert_eq!(core.camera(), locked_cam, "locked canvas must not pan on Viewport");

    // Ending text edit clears edit_caret.
    core.dispatch(Event::TextEnd, &editing);
    assert_eq!(core.edit_caret(), None);
}

#[test]
fn edit_caret_is_none_when_not_editing_and_desktop_pointer_unchanged() {
    let note = make_note("n1", 100., 100., "Hello world", Some(220.));
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    let board = Board::from_items("Board", vec![note], 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &Default::default());

    assert_eq!(core.edit_caret(), None);

    // Dragging the note when NOT editing moves it normally (desktop behaviour unchanged).
    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pointer([150., 130.], 1)), &state);
    core.dispatch(Event::PointerMove(pointer([210., 170.], 0)), &state);
    core.dispatch(Event::PointerUp(pointer([210., 170.], 1)), &state);
    let moved = core.board().unwrap().get("n1").unwrap();
    assert_eq!((moved.x, moved.y), (160., 140.));
}

#[test]
fn soft_wrap_navigation_shift_click_and_keep_screen_size_work() {
    // Narrow box forces soft wraps inside one paragraph.
    let content = "alpha bravo charlie delta echo foxtrot";
    let note = make_note("n1", 50., 80., content, Some(150.));
    let mut core = setup_editing(note.clone(), [0., 0., 1200., 800.]);
    let editing = core.ui_state(false, true);

    core.dispatch(Event::TextSelection(2..2), &editing);
    let c0 = core.edit_caret().unwrap();

    // Down across soft wrap lands on visual line 2; Up returns to index 2.
    core.dispatch(Event::TextKey(key("ArrowDown", false)), &editing);
    let idx_line2 = core.text_selection().unwrap().start;
    let c1 = core.edit_caret().unwrap();
    assert!(idx_line2 > 2 && c1[1] > c0[1], "Down must move to visual line 2");
    core.dispatch(Event::TextKey(key("ArrowUp", false)), &editing);
    assert_eq!(core.text_selection(), Some(2..2));

    // End on visual line 1 stays on line 1 (before trailing wrap space), Home returns to 0.
    core.dispatch(Event::TextKey(key("End", false)), &editing);
    let end_l1 = core.text_selection().unwrap().start;
    let c_end = core.edit_caret().unwrap();
    assert!(end_l1 > 2 && end_l1 < content.chars().count());
    assert!((c_end[1] - c0[1]).abs() < 1., "End on soft-wrapped line 1 must stay on line 1");
    core.dispatch(Event::TextKey(key("Home", false)), &editing);
    assert_eq!(core.text_selection(), Some(0..0));

    // Shift-click extends from current caret.
    core.dispatch(Event::TextSelection(10..10), &editing);
    let p10 = caret_center(core.text_selection_rects(&note)[0].0);
    core.dispatch(Event::TextSelection(2..2), &editing);
    let mut shift_p = pointer(p10, 1);
    shift_p.shift = true;
    core.dispatch(Event::PointerDown(shift_p), &editing);
    core.dispatch(Event::PointerUp(shift_p), &editing);
    assert_eq!(core.text_selection(), Some(2..10));

    // keep_screen_size item at zoom 2.0 still computes edit_caret and handles clicks.
    let mut ks = make_note("k1", 100., 100., "Keep screen size note", Some(260.));
    ks.keep_screen_size = true;
    let mut core2 = setup_editing(ks.clone(), [0., 0., 1200., 800.]);
    core2.set_camera(Camera { x: 0., y: 0., zoom: 2., flip_x: false });
    let ed2 = core2.ui_state(false, true);
    core2.dispatch(Event::TextSelection(5..5), &ed2);
    let caret = core2.edit_caret().expect("caret for keep_screen_size");
    let shown = text::on_screen(&ks, 2.);
    let rects = core2.text_selection_rects(&shown);
    assert!((caret[0] - f64::from(rects[0].0[0])).abs() < 1e-3);
    assert!((caret[1] - f64::from(rects[0].0[1])).abs() < 1e-3);
    let click_at = [caret[0] + caret[2] / 2., caret[1] + caret[3] / 2.];
    core2.dispatch(Event::TextSelection(0..0), &ed2);
    core2.dispatch(Event::PointerDown(pointer(click_at, 1)), &ed2);
    core2.dispatch(Event::PointerUp(pointer(click_at, 1)), &ed2);
    assert_eq!(core2.text_selection(), Some(5..5));
}

#[test]
fn desktop_default_capabilities_skip_core_text_nav_keys_and_caret_pan() {
    let lines: Vec<String> = (1..=25).map(|i| format!("Line {i:02} desktop test")).collect();
    let content = lines.join("\n");
    let total = content.chars().count();
    let note = make_note("n1", 40., 40., &content, Some(300.));

    // Default desktop capabilities: core_text_nav == false.
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_platform(Platform::Mac);
    assert!(!core.capabilities().core_text_nav);
    let board = Board::from_items("Board", vec![note], 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    core.dispatch(Event::Viewport([0., 0., 400., 300.]), &Default::default());
    let state = core.ui_state(false, false);
    core.dispatch(
        Event::Key(Chord { key: "a".into(), cmd: true, ctrl: false, alt: false, shift: false }),
        &state,
    );
    let editing = core.ui_state(false, true);
    core.dispatch(Event::TextStart, &editing);

    // Caret-follow panning must NOT run on desktop (TextSelection, Viewport, Text).
    let cam0 = core.camera();
    core.dispatch(Event::TextSelection(total..total), &editing);
    assert_eq!(core.camera(), cam0, "desktop must not pan on TextSelection");
    core.dispatch(Event::Viewport([0., 0., 400., 180.]), &editing);
    assert_eq!(core.camera(), cam0, "desktop must not pan on Viewport");
    core.dispatch(Event::Text("n1".into(), format!("{content}\nMore")), &editing);
    assert_eq!(core.camera(), cam0, "desktop must not pan on Text");

    // Navigation chords (including Shift+PageDown and Cmd+Home/End) must NOT be handled by core on desktop.
    core.dispatch(Event::TextSelection(4..4), &editing);
    for chord in [
        key("ArrowDown", false),
        key("PageDown", true),
        key("PageUp", true),
        Chord { key: "Home".into(), cmd: true, ctrl: false, alt: false, shift: false },
        Chord { key: "End".into(), cmd: true, ctrl: false, alt: false, shift: true },
    ] {
        let fx = core.dispatch(Event::TextKey(chord.clone()), &editing);
        assert!(fx.is_empty(), "desktop TextKey({chord:?}) must stay native, got {fx:?}");
        assert_eq!(core.text_selection(), Some(4..4), "desktop selection must not desync on {chord:?}");
    }
}

#[test]
fn caret_taller_than_viewport_aligns_once_and_does_not_oscillate() {
    let mut note = make_note("n1", 40., 40., "Huge text", Some(600.));
    note.font_size = 120.;
    text::fit(&mut note);
    let mut core = setup_editing(note, [0., 0., 400., 80.]);
    let editing = core.ui_state(false, true);

    core.dispatch(Event::TextSelection(4..4), &editing);
    let caret = core.edit_caret().unwrap();
    assert!(caret[3] > 80., "caret must be taller than 80px viewport for this test: {caret:?}");
    let cam_after_first = core.camera();

    // Repeated TextSelection / Viewport events must not oscillate the camera.
    let fx2 = core.dispatch(Event::TextSelection(4..4), &editing);
    assert_eq!(core.camera(), cam_after_first, "camera must not oscillate on repeat TextSelection");
    let fx3 = core.dispatch(Event::Viewport([0., 0., 400., 80.]), &editing);
    assert!(fx3.is_empty(), "camera must not oscillate on repeat Viewport: {fx3:?}");
    assert_eq!(core.camera(), cam_after_first);
    let _ = fx2;
}

#[test]
fn editing_a_fresh_note_selects_the_placeholder_so_typing_replaces_it() {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    let fresh = place(Tool::Note, [200., 200.], 1., 0).unwrap();
    let placeholder = fresh.text.clone();
    assert!(!placeholder.is_empty());
    let id = "fresh".to_string();
    let mut fresh = fresh;
    fresh.id = id.clone();
    let mut plain = place(Tool::Text, [400., 400.], 1., 1).unwrap();
    plain.id = "plain".into();
    let text_placeholder = plain.text.clone();
    let text_id = plain.id.clone();
    let mut changed = fresh.clone();
    changed.id = "changed".into();
    changed.text = "Rim light".into();
    let board = Board::from_items("Board", vec![fresh, changed, plain], 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());

    let len = placeholder.chars().count();
    assert_eq!(core.initial_edit_selection(&id), 0..len);
    assert_eq!(core.initial_edit_selection(&text_id), 0..text_placeholder.chars().count());
    // A note the user already changed keeps the caret at the end.
    assert_eq!(core.initial_edit_selection("changed"), 9..9);

    // Typing over the selection replaces the placeholder (what the shell's text area reports).
    core.dispatch(Event::TextStart, &Default::default());
    core.dispatch(Event::TextSelection(0..len), &Default::default());
    core.dispatch(Event::Text(id.clone(), "abc".into()), &Default::default());
    assert_eq!(core.board().unwrap().get(&id).unwrap().text, "abc");
    core.dispatch(Event::TextEnd, &Default::default());
}

#[test]
fn caret_shape_follows_the_run_at_the_caret_height_slant_colour_and_constant_width() {
    let mut note = make_note("n1", 40., 40., "abcd", None);
    let mut plain = text::base_run(&note);
    plain.len = 2;
    plain.color = "#112233".into();
    let mut italic = plain.clone();
    italic.italic = true;
    italic.color = "#2255cc".into();
    note.text_format = Some(TextFormat { runs: vec![plain.clone(), italic], paras: Vec::new(), padding: [12., 12.] });
    let mut core = setup_editing(note, [0., 0., 400., 300.]);
    let editing = core.ui_state(false, true);

    core.dispatch(Event::TextSelection(2..2), &editing);
    let up = core.edit_caret_shape().expect("caret while editing");
    assert_eq!(up.slant, 0., "an upright run keeps an upright caret");
    assert_eq!(up.color, "#112233");

    core.dispatch(Event::TextSelection(4..4), &editing);
    let it = core.edit_caret_shape().unwrap();
    assert_eq!(it.color, "#2255cc");
    assert!((it.slant.to_degrees() - 12.).abs() < 0.1, "synthetic oblique leans 12 degrees: {}", it.slant);

    // Height is the run's ascent + descent (no line gap, no padding), the baseline sits `ascent` down.
    let m = ref_text::line_metrics(&ref_text::Style {
        family: plain.font.clone(),
        size: plain.size,
        weight: if plain.bold { 700 } else { 400 },
        italic: true,
        spacing: plain.spacing,
    });
    let scale = core.camera().zoom;
    assert!((it.rect[3] - (m.ascent + m.descent) * scale).abs() < 1e-6, "{} vs {}", it.rect[3], m.ascent + m.descent);
    assert!((it.baseline - m.ascent * scale).abs() < 1e-6);
    assert!(it.rect[3] < (m.ascent + m.descent + m.gap) * scale + 1e-9);

    // Width is screen-constant: zooming scales the height but never the width.
    let cam = core.camera();
    core.set_camera(Camera { zoom: cam.zoom * 4., ..cam });
    let zoomed = core.edit_caret_shape().unwrap();
    assert_eq!(zoomed.rect[2], it.rect[2]);
    assert!((zoomed.rect[3] / it.rect[3] - 4.).abs() < 1e-6);
}

#[test]
fn numbered_list_toggle_renumber_and_interop() {
    use ref_core::edit::{self, Edit};

    // Toggle on/off across the whole note; blank lines preserve separation and restart numbering.
    let mut note = make_note("n1", 0., 0., "Alpha\nBeta\n\nGamma\nDelta", None);
    edit::apply(&mut note, &Edit::Bold(true));
    edit::apply(&mut note, &Edit::Numbered);
    assert_eq!(note.text, "1. Alpha\n2. Beta\n\n1. Gamma\n2. Delta");
    assert!(
        note.text_format.as_ref().unwrap().runs.iter().all(|r| r.bold),
        "numbering keeps existing formatting runs"
    );
    edit::apply(&mut note, &Edit::Numbered);
    assert_eq!(note.text, "Alpha\nBeta\n\nGamma\nDelta");

    // Empty single-line note gets "1. ".
    let mut empty = make_note("n2", 0., 0., "", None);
    edit::apply(&mut empty, &Edit::Numbered);
    assert_eq!(empty.text, "1. ");

    // Renumbering fixes out-of-order consecutive numbered lines, leaving blank/plain breaks separate.
    let mut messy = make_note("n3", 0., 0., "5. One\n9. Two\nplain\n4. Three\n8. Four", None);
    edit::toggle_numbered_range(&mut messy, Some((0, 0)), None);
    assert_eq!(messy.text, "5. One\n9. Two\nplain\n4. Three\n8. Four");
    // Since "plain" is unnumbered, applying Numbered to all lines numbers every line sequentially.
    edit::apply(&mut messy, &Edit::Numbered);
    assert_eq!(messy.text, "1. One\n2. Two\n3. plain\n4. Three\n5. Four");
    edit::apply(&mut messy, &Edit::Numbered);
    assert_eq!(messy.text, "One\nTwo\nplain\nThree\nFour");

    // Switching directly between numbered, bullets, and checklist replaces prefixes cleanly.
    let mut swap = make_note("n4", 0., 0., "First\nSecond", None);
    edit::apply(&mut swap, &Edit::Numbered);
    assert_eq!(swap.text, "1. First\n2. Second");
    edit::apply(&mut swap, &Edit::Bullets);
    assert_eq!(swap.text, "• First\n• Second");
    edit::apply(&mut swap, &Edit::Numbered);
    assert_eq!(swap.text, "1. First\n2. Second");
    edit::apply(&mut swap, &Edit::Checklist);
    assert_eq!(swap.text, "☐ First\n☐ Second");
    edit::apply(&mut swap, &Edit::Numbered);
    assert_eq!(swap.text, "1. First\n2. Second");

    // Selected line range toggles only the selected lines and renumbers consecutive runs.
    let mut ranged = make_note("n5", 0., 0., "1. A\nB\n3. C", None);
    let sel = edit::toggle_numbered_range(&mut ranged, Some((1, 2)), Some(5..6));
    assert_eq!(ranged.text, "1. A\n2. B\n3. C");
    assert_eq!(sel, Some(8..9));
    // Toggling off the middle line breaks the run and renumbers the tail starting from 1.
    edit::toggle_numbered_range(&mut ranged, Some((1, 2)), None);
    assert_eq!(ranged.text, "1. A\nB\n1. C");
}

#[test]
fn numbered_list_chord_enter_continuation_and_toolbar() {
    use ref_core::action::Action;
    use ref_core::keys;
    use ref_core::ui::{Panel, Value as UiValue};

    let cmd_shift_n = Chord { key: "n".into(), cmd: true, ctrl: false, alt: false, shift: true };
    let enter = Chord { key: "enter".into(), cmd: false, ctrl: false, alt: false, shift: false };

    // Key registry: Shift+Cmd+N is owned by note editor while editing, and stays NewTab outside.
    let mut core = setup_editing(make_note("n1", 0., 0., "Alpha\nBeta\nGamma", None), [0., 0., 600., 400.]);
    let editing = core.ui_state(false, true);
    let canvas = core.ui_state(false, false);
    assert!(keys::text_editor_owns(&cmd_shift_n));
    assert_eq!(keys::resolve_for(&cmd_shift_n, &editing, Platform::Mac), None);
    assert_eq!(keys::resolve_for(&cmd_shift_n, &canvas, Platform::Mac), Some(Action::NewTab));

    // With no selection range, Shift+Cmd+N toggles all lines on/off.
    core.dispatch(Event::TextKey(cmd_shift_n.clone()), &editing);
    assert_eq!(core.board().unwrap().get("n1").unwrap().text, "1. Alpha\n2. Beta\n3. Gamma");
    core.dispatch(Event::TextKey(cmd_shift_n.clone()), &editing);
    assert_eq!(core.board().unwrap().get("n1").unwrap().text, "Alpha\nBeta\nGamma");

    // With caret on line 1 ("Beta"), Shift+Cmd+N numbers only that line and advances caret past "1. ".
    core.dispatch(Event::TextSelection(6..6), &editing);
    core.dispatch(Event::TextKey(cmd_shift_n.clone()), &editing);
    assert_eq!(core.board().unwrap().get("n1").unwrap().text, "Alpha\n1. Beta\nGamma");
    assert_eq!(core.text_selection(), Some(9..9));

    // Enter on a numbered line inserts next number and updates caret.
    core.dispatch(Event::TextSelection(13..13), &editing); // end of "1. Beta"
    let fx = core.dispatch(Event::TextKey(enter.clone()), &editing);
    assert!(!fx.is_empty());
    assert_eq!(core.board().unwrap().get("n1").unwrap().text, "Alpha\n1. Beta\n2. \nGamma");
    assert_eq!(core.text_selection(), Some(17..17));

    // Empty item + Enter strips the prefix to end the list.
    core.dispatch(Event::TextKey(enter.clone()), &editing);
    assert_eq!(core.board().unwrap().get("n1").unwrap().text, "Alpha\n1. Beta\n\nGamma");
    assert_eq!(core.text_selection(), Some(14..14));

    // Enter on a plain line passes through (empty effects).
    assert!(core.dispatch(Event::TextKey(enter.clone()), &editing).is_empty());

    // Enter in the middle of a list splits text and renumbers consecutive lines (including 9 -> 10).
    let long = (1..=9).map(|i| format!("{i}. Item{i}")).collect::<Vec<_>>().join("\n");
    core.dispatch(Event::Text("n1".into(), long), &editing);
    let end_of_9 = core.board().unwrap().get("n1").unwrap().text.chars().count();
    core.dispatch(Event::TextSelection(end_of_9..end_of_9), &editing);
    core.dispatch(Event::TextKey(enter.clone()), &editing);
    assert!(core.board().unwrap().get("n1").unwrap().text.ends_with("\n10. "));

    // Mid-list split renumbers following lines.
    core.dispatch(Event::Text("n1".into(), "1. Alpha\n2. Beta".into()), &editing);
    core.dispatch(Event::TextSelection(5..5), &editing); // between "Al" and "pha"
    core.dispatch(Event::TextKey(enter), &editing);
    assert_eq!(core.board().unwrap().get("n1").unwrap().text, "1. Al\n2. pha\n3. Beta");
    assert_eq!(core.text_selection(), Some(9..9));

    // Toolbar entry `sel:numbered` sits next to `sel:bullets` on both web and desktop toolbars.
    for canvas_first in [false, true] {
        let mut caps = Capabilities::web_editor();
        if canvas_first {
            caps = Capabilities::all();
        }
        core.set_capabilities(caps);
        let tree = core.panel(Panel::Selection).expect("selection toolbar");
        assert!(tree.find("sel:bullets").is_some());
        assert!(tree.find("sel:numbered").is_some());
    }
    core.dispatch(Event::Ui(Panel::Selection, "sel:numbered".into(), UiValue::Click), &editing);
    assert_eq!(core.board().unwrap().get("n1").unwrap().text, "Al\npha\nBeta");
    core.dispatch(Event::Ui(Panel::Selection, "sel:numbered".into(), UiValue::Click), &editing);
    assert_eq!(core.board().unwrap().get("n1").unwrap().text, "1. Al\n2. pha\n3. Beta");
}

#[test]
fn grouped_transformed_text_pointer_places_caret_drags_and_selects_words() {
    for flip_x in [false, true] {
        let mut note = make_note("n1", 220., 180., "éclair beta gamma", None);
        note.rotation = 33.;
        note.text_scale = 1.6;
        note.group = Some("inner".into());
        text::fit(&mut note);
        let mut board = Board::from_items("Board", vec![note.clone()], 1).unwrap();
        let mut groups = std::collections::BTreeMap::new();
        groups.insert(
            "outer".into(),
            ref_editor::Group { name: "Outer".into(), parent: None, fill: None, locked: false },
        );
        groups.insert(
            "inner".into(),
            ref_editor::Group { name: "Inner".into(), parent: Some("outer".into()), fill: None, locked: false },
        );
        board.commit(ref_editor::Command::PutGroups { groups }).unwrap();
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        core.set_capabilities(Capabilities::web_editor());
        core.set_platform(Platform::Mac);
        core.dispatch(Event::Open(board), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1400., 900.]), &Default::default());
        let cam_x = if flip_x { 1100. } else { 40. };
        core.set_camera(ref_core::camera::Camera { x: cam_x, y: 20., zoom: 1.5, flip_x });
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(Chord { key: "a".into(), cmd: true, ctrl: false, alt: false, shift: false }), &state);
        assert_eq!(core.selection(), &["n1"]);
        let editing = core.ui_state(false, true);
        core.dispatch(Event::TextStart, &editing);
        let cam = core.shown_camera();
        let shown = text::on_screen(&note, cam.zoom);
        let at_char = |core: &mut Core, idx: usize| {
            core.dispatch(Event::TextSelection(idx..idx), &editing);
            let [([x, y, w, h], true)] = core.text_selection_rects(&shown)[..] else {
                panic!("expected caret for {idx}");
            };
            [f64::from(x + w / 2.), f64::from(y + h / 2.)]
        };
        let p_mid = at_char(&mut core, 8);
        assert!(core.is_editing_text_body_at(p_mid), "flip_x={flip_x}");
        core.dispatch(Event::PointerDown(pointer(p_mid, 1)), &editing);
        core.dispatch(Event::PointerUp(pointer(p_mid, 1)), &editing);
        assert_eq!(core.text_selection(), Some(8..8), "flip_x={flip_x}");

        let p_start = at_char(&mut core, 2);
        let p_end = at_char(&mut core, 10);
        core.dispatch(Event::PointerDown(pointer(p_start, 1)), &editing);
        core.dispatch(Event::PointerMove(pointer(p_end, 0)), &editing);
        core.dispatch(Event::PointerUp(pointer(p_end, 1)), &editing);
        assert_eq!(core.text_selection(), Some(2..10), "flip_x={flip_x}");

        let p_word = at_char(&mut core, 8);
        core.dispatch(Event::PointerDown(pointer(p_word, 2)), &editing);
        core.dispatch(Event::PointerUp(pointer(p_word, 2)), &editing);
        assert_eq!(core.text_selection(), Some(7..11), "flip_x={flip_x}");
    }
}
