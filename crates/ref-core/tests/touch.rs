use ref_core::action::Action;
use ref_core::camera::Camera;
use ref_core::doc::Board;
use ref_core::gesture::{Button, Pointer};
use ref_core::select::{self, CanvasCursor, Handle, RotateEdge};
use ref_core::tool::{Tool, place};
use ref_core::ui::Panel;
use ref_core::{Capabilities, Core, Effect, Event, Store};
use ref_editor::{Kind, Node};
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

fn pointer(at: [f64; 2]) -> Pointer {
    Pointer {
        at,
        button: Button::Left,
        shift: false,
        alt: false,
        cmd: false,
        ctrl: false,
        clicks: 1,
        space: false, held: None,
        pressure: None,
    }
}

fn rect(id: &str, x: f64, y: f64, w: f64, h: f64) -> Node {
    let mut item = place(Tool::Rectangle, [x + w / 2., y + h / 2.], 1.0, 0).unwrap();
    item.id = id.into();
    item.x = x;
    item.y = y;
    item.width = w;
    item.height = h;
    item
}

fn core_with_items(items: Vec<Node>, coarse: bool) -> Core {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    core.set_coarse_pointer(coarse);
    core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    let board = Board::from_items("Touch", items, 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    core
}

fn item_box(core: &Core, id: &str) -> (f64, f64, f64, f64) {
    let n = core.board().unwrap().get(id).unwrap();
    (n.x, n.y, n.width, n.height)
}

#[test]
fn coarse_drag_on_unselected_item_pans_camera_and_does_not_move_or_select_item() {
    let mut core = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    let cam_before = core.camera();
    let box_before = item_box(&core, "r1");
    let state = core.ui_state(false, false);

    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    assert!(core.selection().is_empty(), "down on unselected item must not select yet");
    core.dispatch(Event::PointerMove(pointer([230., 190.])), &state);
    core.dispatch(Event::PointerUp(pointer([230., 190.])), &state);

    assert_eq!(core.camera().x, cam_before.x + 80.);
    assert_eq!(core.camera().y, cam_before.y + 40.);
    assert_eq!(item_box(&core, "r1"), box_before, "item must stay put when panning");
    assert!(core.selection().is_empty(), "panning off an unselected item must not select it");
}

#[test]
fn fine_drag_on_unselected_item_still_selects_and_moves_item() {
    let mut core = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], false);
    let cam_before = core.camera();
    let state = core.ui_state(false, false);

    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerMove(pointer([230., 190.])), &state);
    core.dispatch(Event::PointerUp(pointer([230., 190.])), &state);

    assert_eq!(core.camera(), cam_before, "fine pointer drag must not pan camera");
    assert_eq!(core.selection(), ["r1"]);
    assert_eq!(item_box(&core, "r1"), (180., 140., 200., 120.));
}

#[test]
fn coarse_tap_selects_and_tap_empty_clears_while_drag_empty_pans() {
    let mut core = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    let state = core.ui_state(false, false);

    // Tap on unselected item (even with 2 px finger jitter) selects it.
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerMove(pointer([152., 151.])), &state);
    core.dispatch(Event::PointerUp(pointer([152., 151.])), &state);
    assert_eq!(core.selection(), ["r1"]);
    assert_eq!(core.camera(), Camera::default());

    // Drag on empty canvas pans and keeps the selection.
    core.dispatch(Event::PointerDown(pointer([500., 500.])), &state);
    let move_fx = core.dispatch(Event::PointerMove(pointer([560., 530.])), &state);
    assert!(move_fx.iter().all(|fx| !matches!(fx, Effect::Marquee(_))));
    core.dispatch(Event::PointerUp(pointer([560., 530.])), &state);
    assert_eq!(core.camera().x, 60.);
    assert_eq!(core.camera().y, 30.);
    assert_eq!(core.selection(), ["r1"]);

    // Tap on empty canvas clears selection.
    core.dispatch(Event::PointerDown(pointer([500., 500.])), &state);
    core.dispatch(Event::PointerUp(pointer([500., 500.])), &state);
    assert!(core.selection().is_empty());
}

#[test]
fn coarse_drag_on_selected_item_moves_and_one_undo_reverts() {
    let mut core = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    let orig = item_box(&core, "r1");
    let state = core.ui_state(false, false);

    // Tap to select.
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    assert_eq!(core.selection(), ["r1"]);

    // Drag selected item.
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerMove(pointer([220., 200.])), &state);
    core.dispatch(Event::PointerUp(pointer([220., 200.])), &state);
    assert_eq!(item_box(&core, "r1"), (170., 150., 200., 120.));

    // One Undo brings it back.
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Undo), &state);
    assert_eq!(item_box(&core, "r1"), orig);
}

#[test]
fn coarse_hold_then_drag_on_item_selects_and_moves_and_fine_hold_is_noop() {
    // Coarse on: hold on unselected item picks it up and moves it.
    let mut core = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    let orig = item_box(&core, "r1");
    let state = core.ui_state(false, false);

    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    assert!(core.selection().is_empty());
    core.dispatch(Event::PointerHold(pointer([150., 150.])), &state);
    assert_eq!(core.selection(), ["r1"]);
    core.dispatch(Event::PointerMove(pointer([210., 190.])), &state);
    assert!(core.drag_view().is_some(), "drag view active during hold-move");
    core.dispatch(Event::PointerUp(pointer([210., 190.])), &state);

    assert_eq!(item_box(&core, "r1"), (160., 140., 200., 120.));
    assert!(!core.context_menu_open(), "moving after hold must not open context menu");

    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Undo), &state);
    assert_eq!(item_box(&core, "r1"), orig);

    // Coarse off: PointerHold is a no-op.
    let mut fine = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], false);
    let state = fine.ui_state(false, false);
    assert!(fine.dispatch(Event::PointerHold(pointer([150., 150.])), &state).is_empty());
    assert!(fine.selection().is_empty());
}

#[test]
fn coarse_hold_then_drag_on_empty_canvas_emits_marquee_and_selects() {
    let mut core = core_with_items(
        vec![rect("in", 100., 100., 120., 80.), rect("out", 600., 500., 120., 80.)],
        true,
    );
    let state = core.ui_state(false, false);

    core.dispatch(Event::PointerDown(pointer([40., 40.])), &state);
    core.dispatch(Event::PointerHold(pointer([40., 40.])), &state);
    let move_fx = core.dispatch(Event::PointerMove(pointer([300., 240.])), &state);
    assert!(
        move_fx.iter().any(|fx| matches!(fx, Effect::Marquee(Some(_)))),
        "hold then drag on empty canvas must emit Effect::Marquee(Some(_)), got {move_fx:?}"
    );
    let up_fx = core.dispatch(Event::PointerUp(pointer([300., 240.])), &state);
    assert!(up_fx.contains(&Effect::Marquee(None)));
    assert_eq!(core.selection(), ["in"]);
    assert!(!core.context_menu_open());

    // Coarse off: plain drag on empty canvas already emits Marquee; PointerHold is a no-op.
    let mut fine = core_with_items(vec![rect("in", 100., 100., 120., 80.)], false);
    let state = fine.ui_state(false, false);
    fine.dispatch(Event::PointerDown(pointer([40., 40.])), &state);
    let fine_move = fine.dispatch(Event::PointerMove(pointer([300., 240.])), &state);
    assert!(fine_move.iter().any(|fx| matches!(fx, Effect::Marquee(Some(_)))));
    fine.dispatch(Event::PointerUp(pointer([300., 240.])), &state);
    assert_eq!(fine.selection(), ["in"]);
}

#[test]
fn coarse_hold_then_up_shows_context_menu_for_item_and_canvas_while_fine_does_not() {
    // 1. Hold then up on an unselected item opens item context menu.
    let mut core = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerHold(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerUp(pointer([150., 150.])), &state);

    assert_eq!(core.selection(), ["r1"]);
    assert!(core.context_menu_open());
    assert!(core.panel(Panel::ContextMenu).is_some());
    assert_eq!(item_box(&core, "r1"), (100., 100., 200., 120.));

    // 2. Hold then up on an already-selected item (with 2 px lift wobble) also opens context menu.
    core.dispatch(Event::PointerDown(pointer([160., 160.])), &state);
    core.dispatch(Event::PointerMove(pointer([162., 160.])), &state);
    core.dispatch(Event::PointerHold(pointer([162., 160.])), &state);
    core.dispatch(Event::PointerUp(pointer([162., 160.])), &state);
    assert!(core.context_menu_open());
    assert!(core.panel(Panel::ContextMenu).is_some());
    assert_eq!(item_box(&core, "r1"), (100., 100., 200., 120.));

    // 3. Hold then up on empty canvas opens canvas context menu.
    core.dispatch(Event::PointerDown(pointer([600., 500.])), &state);
    core.dispatch(Event::PointerHold(pointer([600., 500.])), &state);
    core.dispatch(Event::PointerUp(pointer([600., 500.])), &state);
    assert!(core.context_menu_open());
    assert!(core.panel(Panel::ContextMenu).is_some());

    // 4. Coarse off: hold then up does not open context menu.
    let mut fine = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], false);
    let state = fine.ui_state(false, false);
    fine.dispatch(Event::PointerDown(pointer([600., 500.])), &state);
    fine.dispatch(Event::PointerHold(pointer([600., 500.])), &state);
    fine.dispatch(Event::PointerUp(pointer([600., 500.])), &state);
    assert!(!fine.context_menu_open());
    assert!(fine.panel(Panel::ContextMenu).is_none());
}

#[test]
fn coarse_handle_metrics_hit_corner_at_20px_and_overlay_exposes_rotate_handle() {
    let item = rect("r1", 100., 100., 200., 120.);
    let cam = Camera::default();

    let fine_m = select::handle_metrics(false);
    let coarse_m = select::handle_metrics(true);
    assert_eq!(fine_m.hit_radius, 8.0);
    assert_eq!(fine_m.edge_hit_radius, 6.0);
    assert_eq!(fine_m.drawn_size, 8.0);
    assert!(!fine_m.rotate_handle);

    assert_eq!(coarse_m.hit_radius, 22.0);
    assert_eq!(coarse_m.edge_hit_radius, 22.0);
    assert_eq!(coarse_m.drawn_size, 12.0);
    assert!(coarse_m.rotate_handle);

    // 20 px outside top-left corner [100, 100] -> hit when coarse, miss when fine.
    let near_corner = [80., 100.];
    assert_eq!(select::handle_at_with(&item, &cam, near_corner, coarse_m), Some(Handle::TopLeft));
    assert_eq!(select::handle_at_with(&item, &cam, near_corner, fine_m), None);
    assert_eq!(select::handle_at(&item, &cam, near_corner), None);

    // Overlay exposes explicit rotate handle 28 px above top midpoint [200, 100] only when coarse.
    let ov_coarse = select::overlay_with(&item, &cam, None, coarse_m);
    assert_eq!(ov_coarse.rotate_handle, Some([200., 100. - select::ROTATE_HANDLE_OFFSET]));
    let ov_fine = select::overlay_with(&item, &cam, None, fine_m);
    assert_eq!(ov_fine.rotate_handle, None);

    // Resizing via a drag 20 px from corner works on coarse and misses on fine.
    let mut core = core_with_items(vec![item.clone()], true);
    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    assert_eq!(core.selection(), ["r1"]);

    core.dispatch(Event::PointerDown(pointer(near_corner)), &state);
    core.dispatch(Event::PointerMove(pointer([60., 80.])), &state);
    core.dispatch(Event::PointerUp(pointer([60., 80.])), &state);
    let (x, y, w, h) = item_box(&core, "r1");
    assert!(w > 200. && h > 120. && x < 100. && y < 100., "expected resize, got ({x}, {y}, {w}, {h})");

    let mut fine_core = core_with_items(vec![item], false);
    let state = fine_core.ui_state(false, false);
    fine_core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    fine_core.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    fine_core.dispatch(Event::PointerDown(pointer(near_corner)), &state);
    fine_core.dispatch(Event::PointerMove(pointer([60., 80.])), &state);
    fine_core.dispatch(Event::PointerUp(pointer([60., 80.])), &state);
    assert_eq!(item_box(&fine_core, "r1"), (100., 100., 200., 120.), "fine pointer 20 px from corner must not resize");
}

#[test]
fn coarse_rotate_handle_turns_item_and_fine_ignores_coarse_handle_position() {
    let item = rect("r1", 100., 100., 200., 120.);
    // Top midpoint is [200, 100]; explicit rotate handle is at [200, 72] (28 px above top edge).
    // That is outside fine-pointer's 6..22 px rotate zone (y in [78, 94]).
    let handle_pt = [200., 100. - select::ROTATE_HANDLE_OFFSET];

    let mut core = core_with_items(vec![item.clone()], true);
    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    assert_eq!(core.canvas_cursor(Some(handle_pt), false), CanvasCursor::Rotate(0.0));

    // Drag from top rotate handle to the right of item centre [200, 160] -> +90°.
    core.dispatch(Event::PointerDown(pointer(handle_pt)), &state);
    assert!(core.rotating());
    core.dispatch(Event::PointerMove(pointer([288., 160.])), &state);
    core.dispatch(Event::PointerUp(pointer([288., 160.])), &state);
    let rot = core.board().unwrap().get("r1").unwrap().rotation;
    assert!((rot - 90.).abs() < 1e-6, "expected 90° rotation, got {rot}");

    // Rotated 90°: top edge now faces +x ([260, 160]), so rotate handle is at [288, 160].
    let rotated = core.board().unwrap().get("r1").unwrap();
    let ov = select::overlay_with(rotated, &core.camera(), None, core.handle_metrics());
    let rh = ov.rotate_handle.expect("rotate handle on rotated item");
    assert!((rh[0] - 288.).abs() < 1e-6 && (rh[1] - 160.).abs() < 1e-6, "got {rh:?}");
    assert_eq!(
        select::rotate_zone_at_with(rotated, &core.camera(), rh, core.handle_metrics()),
        Some(RotateEdge::Top)
    );

    // Fine pointer at the same explicit rotate handle point [200, 72] does NOT rotate.
    let mut fine = core_with_items(vec![item], false);
    let state = fine.ui_state(false, false);
    fine.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    fine.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    fine.dispatch(Event::PointerDown(pointer(handle_pt)), &state);
    assert!(!fine.rotating());
    fine.dispatch(Event::PointerMove(pointer([288., 160.])), &state);
    fine.dispatch(Event::PointerUp(pointer([288., 160.])), &state);
    assert_eq!(fine.board().unwrap().get("r1").unwrap().rotation, 0.0);
}

#[test]
fn coarse_respects_canvas_lock_read_only_crop_creation_tools_and_double_tap() {
    // 1. Canvas lock prevents pan on unselected drag, but tap select and selected move still work.
    let mut locked = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    let state = locked.ui_state(false, false);
    locked.dispatch(Event::Run(Action::LockCamera), &state);
    let cam0 = locked.camera();
    locked.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    locked.dispatch(Event::PointerMove(pointer([250., 200.])), &state);
    locked.dispatch(Event::PointerUp(pointer([250., 200.])), &state);
    assert_eq!(locked.camera(), cam0, "locked canvas must not pan");
    assert!(locked.selection().is_empty(), "drag on locked canvas must not become a tap");
    locked.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    locked.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    assert_eq!(locked.selection(), ["r1"]);
    // Drag on selected item still moves when canvas is locked.
    locked.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    locked.dispatch(Event::PointerMove(pointer([200., 180.])), &state);
    locked.dispatch(Event::PointerUp(pointer([200., 180.])), &state);
    assert_eq!(item_box(&locked, "r1"), (150., 130., 200., 120.));

    // 2. Read-only viewer on coarse pointer pans, never selects, and ignores hold.
    let mut viewer = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    viewer.set_capabilities(Capabilities::viewer());
    let state = viewer.ui_state(false, false);
    viewer.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    viewer.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    assert!(viewer.selection().is_empty());
    viewer.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    viewer.dispatch(Event::PointerHold(pointer([150., 150.])), &state);
    viewer.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    assert!(!viewer.context_menu_open());
    assert!(viewer.selection().is_empty());

    // 3. Crop mode keeps crop handles and ignores hold.
    let mut img = rect("img", 100., 100., 240., 160.);
    img.kind = Kind::Image;
    img.crop = Some([0.25, 0.25, 0.5, 0.5]);
    let mut crop_core = core_with_items(vec![img], true);
    let state = crop_core.ui_state(false, false);
    crop_core.dispatch(Event::PointerDown(pointer([200., 180.])), &state);
    crop_core.dispatch(Event::PointerUp(pointer([200., 180.])), &state);
    let state = crop_core.ui_state(false, false);
    crop_core.dispatch(Event::Run(Action::Crop), &state);
    assert!(crop_core.cropping());
    // The cropped area keeps its on-board rect (100,100 240x160) while cropping; the full
    // source (480x320) shows around it, so the top-left handle sits at the item corner.
    crop_core.dispatch(Event::PointerDown(pointer([100., 100.])), &state);
    crop_core.dispatch(Event::PointerHold(pointer([100., 100.])), &state);
    crop_core.dispatch(Event::PointerMove(pointer([112., 108.])), &state);
    crop_core.dispatch(Event::PointerUp(pointer([112., 108.])), &state);
    assert!(!crop_core.context_menu_open());
    let c = crop_core.board().unwrap().get("img").unwrap().crop.unwrap();
    assert!((c[0] - 0.275).abs() < 1e-6 && (c[1] - 0.275).abs() < 1e-6, "{c:?}");

    // 4. Creation tool places item on tap, not pan.
    let mut create_core = core_with_items(vec![], true);
    let state = create_core.ui_state(false, false);
    create_core.dispatch(Event::Run(Action::Tool(Tool::Rectangle)), &state);
    create_core.dispatch(Event::PointerDown(pointer([300., 250.])), &state);
    create_core.dispatch(Event::PointerUp(pointer([300., 250.])), &state);
    assert_eq!(create_core.board().unwrap().items().len(), 1);

    // 5. Double tap on a small selected note still opens text editing instead of grabbing a handle.
    let mut note = place(Tool::Note, [120., 120.], 1.0, 0).unwrap();
    note.id = "n1".into();
    note.x = 100.;
    note.y = 100.;
    note.width = 40.;
    note.height = 40.;
    let mut note_core = core_with_items(vec![note], true);
    let state = note_core.ui_state(false, false);
    note_core.dispatch(Event::PointerDown(pointer([120., 120.])), &state);
    note_core.dispatch(Event::PointerUp(pointer([120., 120.])), &state);
    assert_eq!(note_core.selection(), ["n1"]);
    let mut dbl = pointer([120., 120.]);
    dbl.clicks = 2;
    let fx = note_core.dispatch(Event::PointerDown(dbl), &state);
    assert!(fx.contains(&Effect::BeginEdit("n1".into())));
}

#[test]
fn coarse_pointer_cancel_during_move_and_hold_marquee_reverts_cleanly() {
    let mut core = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    let state = core.ui_state(false, false);
    let v0 = core.board().unwrap().version();

    // Tap select, start dragging, then cancel (e.g. second finger lands for pinch).
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerMove(pointer([240., 210.])), &state);
    core.dispatch(Event::PointerCancel, &state);
    assert_eq!(core.board().unwrap().version(), v0);
    assert_eq!(item_box(&core, "r1"), (100., 100., 200., 120.));

    // Hold on empty canvas, drag marquee, then cancel.
    core.dispatch(Event::PointerDown(pointer([20., 20.])), &state);
    core.dispatch(Event::PointerHold(pointer([20., 20.])), &state);
    let mfx = core.dispatch(Event::PointerMove(pointer([320., 260.])), &state);
    assert!(mfx.iter().any(|fx| matches!(fx, Effect::Marquee(Some(_)))));
    let cfx = core.dispatch(Event::PointerCancel, &state);
    assert!(cfx.contains(&Effect::Marquee(None)));
    assert!(!core.context_menu_open());
}

#[test]
fn coarse_40px_selected_item_moves_from_interior_and_resizes_from_corner() {
    let item = rect("small", 100., 100., 40., 40.);
    let cam = Camera::default();
    let coarse_m = select::handle_metrics(true);

    // Interior of a 40x40 px item must NOT hit any resize handle on coarse pointer (radius capped at 40/4 = 10 px).
    assert_eq!(select::handle_at_with(&item, &cam, [120., 120.], coarse_m), None);
    assert_eq!(select::handle_at_with(&item, &cam, [126., 120.], coarse_m), None);
    // Corner and edge handles still hit within 10 px.
    assert_eq!(select::handle_at_with(&item, &cam, [100., 100.], coarse_m), Some(Handle::TopLeft));
    assert_eq!(select::handle_at_with(&item, &cam, [94., 94.], coarse_m), Some(Handle::TopLeft));

    let mut core = core_with_items(vec![item], true);
    let state = core.ui_state(false, false);

    // Tap to select the 40x40 item.
    core.dispatch(Event::PointerDown(pointer([120., 120.])), &state);
    core.dispatch(Event::PointerUp(pointer([120., 120.])), &state);
    assert_eq!(core.selection(), ["small"]);

    // Drag from interior [120, 120] -> moves the item rather than resizing it.
    core.dispatch(Event::PointerDown(pointer([120., 120.])), &state);
    core.dispatch(Event::PointerMove(pointer([180., 150.])), &state);
    core.dispatch(Event::PointerUp(pointer([180., 150.])), &state);
    assert_eq!(item_box(&core, "small"), (160., 130., 40., 40.));

    // Drag from its top-left corner [160, 130] -> resizes it.
    core.dispatch(Event::PointerDown(pointer([160., 130.])), &state);
    core.dispatch(Event::PointerMove(pointer([140., 110.])), &state);
    core.dispatch(Event::PointerUp(pointer([140., 110.])), &state);
    let (x, y, w, h) = item_box(&core, "small");
    assert!(w > 40. && h > 40. && x < 160. && y < 130., "expected resize, got ({x}, {y}, {w}, {h})");
}

#[test]
fn coarse_hold_from_idle_or_after_cancel_is_ignored() {
    let mut core = core_with_items(vec![rect("r1", 100., 100., 200., 120.)], true);
    let state = core.ui_state(false, false);

    // Hold with no preceding PointerDown must not select or arm a move.
    let fx = core.dispatch(Event::PointerHold(pointer([150., 150.])), &state);
    assert!(fx.is_empty(), "hold from idle must be ignored: {fx:?}");
    assert!(core.selection().is_empty());
    core.dispatch(Event::PointerMove(pointer([220., 200.])), &state);
    core.dispatch(Event::PointerUp(pointer([220., 200.])), &state);
    assert_eq!(item_box(&core, "r1"), (100., 100., 200., 120.));
    assert!(!core.context_menu_open());

    // Down -> Cancel -> stale Hold must also be ignored.
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerCancel, &state);
    let fx2 = core.dispatch(Event::PointerHold(pointer([150., 150.])), &state);
    assert!(fx2.is_empty(), "hold after PointerCancel must be ignored: {fx2:?}");
    assert!(core.selection().is_empty());
    core.dispatch(Event::PointerUp(pointer([150., 150.])), &state);
    assert!(!core.context_menu_open());
}
