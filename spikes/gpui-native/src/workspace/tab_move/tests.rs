use super::*;
use crate::session::{BoardSession, CanvasTarget};
use crate::store::FileStore;
use crate::workspace::{BoardKey, TabSlot};
use ref_canvas::protocol::{self, Op};
use ref_canvas::{Board, Bounds};
use ref_core::access::{AccessBody, Member, Role, SignedAccess};
use ref_core::action::Action;
use ref_core::camera::Camera;
use ref_core::tool::{Tool, place};
use ref_core::{Core, Device, Effect, Event, Platform, Store, net};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const CAMERA: Camera = Camera {
    x: 640.,
    y: -120.,
    zoom: 1.75,
    flip_x: false,
};
const PRESS: Point = Point::new(245., 22.);
const FAR: Point = Point::new(245., 125.);

struct TestDevice;

impl Device for TestDevice {
    fn now_ms(&self) -> u64 {
        1000
    }
    fn node_id(&self) -> String {
        ref_sync::node_id_from_key(&[8; 32])
    }
    fn sign(&self, bytes: &[u8]) -> String {
        ref_sync::sign_with_key(&[8; 32], bytes)
    }
    fn machine_name(&self) -> String {
        "tab-move-test".into()
    }
    fn process_id(&self) -> u32 {
        42
    }
}

#[derive(Default)]
struct RecordingCanvas {
    board: RefCell<Option<Board>>,
    frames: Cell<usize>,
}

impl CanvasTarget for RecordingCanvas {
    fn bounds(&self, _: Bounds) {}

    fn board(&self, board: Board) {
        self.board.replace(Some(board));
    }

    fn frame(&self, bytes: Vec<u8>) {
        let frame = protocol::decode(&bytes).unwrap();
        assert!(frame.ops.iter().any(|op| matches!(op, Op::Reset)));
        self.frames.set(self.frames.get() + 1);
    }
}

#[derive(Clone)]
struct SessionHandle(Rc<RefCell<BoardSession>>);

impl PartialEq for SessionHandle {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: FileStore,
    tabs: Workspace<SessionHandle>,
    source: WindowId,
    home: TabId,
    tab: TabId,
    board: BoardKey,
    lock: Vec<u8>,
    movement: LiveMove<SessionHandle>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::with_root(dir.path().into());
        let mut tabs = Workspace::new();
        let source = tabs.create_window();
        let home = tabs.add_tab(source, TabSlot::Home).unwrap();
        let session_id = tabs.new_session();
        let mut core = Core::new(Box::new(FileStore::with_root(dir.path().into())), 7);
        core.set_platform(Platform::Mac);
        core.set_device(Box::new(TestDevice));
        core.set_session_id(session_id.get());

        let mut note = place(Tool::Note, [220., 180.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "Before".into();
        ref_core::library::create_fixture(&mut core, "Move test", vec![note]);
        let board = BoardKey::new(dir.path(), core.board_id().unwrap());
        let editing = core.ui_state(false, true);
        core.dispatch(Event::TextStart, &editing);
        core.dispatch(Event::Text("n1".into(), "After".into()), &editing);
        core.dispatch(Event::TextEnd, &editing);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::SelectAll), &state);

        let node = TestDevice.node_id();
        let body = AccessBody {
            board: board.board.clone(),
            owner_node: node.clone(),
            rev: 1,
            members: vec![Member {
                email: "owner@example.test".into(),
                name: "Owner".into(),
                role: Role::Owner,
                nodes: vec![node],
                picture: String::new(),
                expires_ms: None,
                sub: String::new(),
            }],
            ..Default::default()
        };
        let mut payload = b"miref-board-access-v1\0".to_vec();
        payload.extend(serde_json::to_vec(&body).unwrap());
        let record = SignedAccess {
            signature: TestDevice.sign(&payload),
            body,
        };
        store
            .write(
                &format!("access/{}.json", board.board),
                &serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
        let effects = ref_core::sync::host(&mut core, &board.board);
        assert!(
            effects.iter().any(
                |effect| matches!(effect, Effect::Net(net::Out::Join { board: id, .. })
            if id == &board.board)
            ),
            "{effects:?}"
        );

        let mut session = BoardSession::init(core, session_id.get());
        bind(
            &mut session,
            &board,
            Bounds {
                width: 800.,
                height: 600.,
                dpr: 2.,
            },
        );
        session.core.set_camera(CAMERA);

        let handle = SessionHandle(Rc::new(RefCell::new(session)));
        let tab = tabs
            .add_tab(
                source,
                TabSlot::Live {
                    board: board.clone(),
                    session: session_id,
                    handle: handle.clone(),
                },
            )
            .unwrap();
        tabs.set_active(source, tab).unwrap();
        let movement = LiveMove::begin(&tabs, tab, Some(handle)).unwrap();
        let lock = store
            .read(&format!("boards/{}/.lock", board.board))
            .unwrap();
        Self {
            _dir: dir,
            store,
            tabs,
            source,
            home,
            tab,
            board,
            lock,
            movement,
        }
    }

    fn drag(&self, strip: &StripLayout) -> TabDrag {
        let index = self.tabs.locate(self.tab).unwrap().index;
        let at = strip.tabs[index].rect;
        TabDrag::press(self.tab, strip, index, Point::new(at.center_x(), PRESS.y))
    }

    fn detach_and_bind(&self) {
        let mut session = self.movement.session.as_ref().unwrap().0.borrow_mut();
        let state = session.core.ui_state(false, false);
        assert_presentation_effects(&session.unmount(&state));
        bind(
            &mut session,
            &self.board,
            Bounds {
                width: 1100.,
                height: 750.,
                dpr: 1.25,
            },
        );
        assert_eq!(session.core.camera(), CAMERA);
    }

    fn assert_live(&self, owner: WindowId) {
        assert_eq!(self.tabs.active_owner(self.tab), Some(owner));
        let current = self.tabs.board_owner(&self.board).unwrap();
        assert!(self.movement.matches_session(Some(current.handle)));
        let mut session = current.handle.0.borrow_mut();
        assert_eq!(session.core.board_id(), Some(self.board.board.as_str()));
        assert_eq!(session.core.camera(), CAMERA);
        assert_eq!(session.core.selection(), &["n1"]);
        assert_eq!(
            self.store
                .read(&format!("boards/{}/.lock", self.board.board)),
            Some(self.lock.clone())
        );
        assert!(!session.is_closed());

        let effects = ref_core::sync::tick(&mut session.core);
        assert_presentation_effects(&effects);
        assert!(
            effects.iter().any(
                |effect| matches!(effect, Effect::Net(net::Out::Presence { board, .. })
            if board == &self.board.board)
            ),
            "{effects:?}"
        );

        let text = |session: &BoardSession| {
            session
                .core
                .board()
                .unwrap()
                .get("n1")
                .unwrap()
                .text
                .clone()
        };
        let state = session.core.ui_state(false, false);
        assert_eq!(text(&session), "After");
        session.core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(text(&session), "Before");
        let state = session.core.ui_state(false, false);
        session.core.dispatch(Event::Run(Action::Redo), &state);
        assert_eq!(text(&session), "After");
        assert_eq!(session.core.camera(), CAMERA);
    }
}

fn assert_presentation_effects(effects: &[Effect]) {
    assert!(
        !effects.iter().any(|effect| matches!(
            effect,
            Effect::BoardChanged | Effect::Net(net::Out::Join { .. } | net::Out::Leave { .. })
        )),
        "{effects:?}"
    );
}

fn bind(session: &mut BoardSession, board: &BoardKey, bounds: Bounds) {
    let canvas = RecordingCanvas::default();
    let state = session.core.ui_state(false, false);
    let binding = session.binding_gen + 1;
    assert_presentation_effects(&session.mount(Some(&canvas), board.root.clone(), bounds, &state));
    let bound = canvas.board.into_inner().unwrap();
    assert_eq!(bound.board.as_deref(), Some(board.board.as_str()));
    assert_eq!(bound.binding_gen, binding);
    assert_eq!(canvas.frames.get(), 1);
}

fn layout(tabs: &Workspace<SessionHandle>, window: WindowId) -> StripLayout {
    let tabs = tabs.window(window).unwrap().tabs();
    let layout = crate::shell::tab_strip::layout(720., 88., 146., tabs.len(), None, 0.);
    strip_layout(&Hits {
        window,
        strip: layout.strip,
        viewport: layout.viewport,
        lead: layout.lead,
        gap: layout.gap,
        plus: layout.plus,
        tabs: tabs
            .iter()
            .zip(layout.tabs)
            .map(|(tab, rect)| (tab.id(), rect))
            .collect(),
        closes: Vec::new(),
    })
}

fn tear_off(fixture: &Fixture, origin: &StripLayout) -> TabDrag {
    let mut drag = fixture.drag(origin);
    assert_eq!(
        drag.moved(&PointerFrame::new(FAR, Some((origin, FAR)), Some(FAR))),
        [DragEffect::Armed, DragEffect::TearOff { at: FAR }],
    );
    assert_eq!(held_insertion(&drag), None);
    drag
}

fn drop_on_strip(
    drag: &mut TabDrag,
    frame: &PointerFrame<'_>,
    movement: &LiveMove<SessionHandle>,
    tabs: &mut Workspace<SessionHandle>,
) -> MoveOutcome {
    let effects = drag.release(frame);
    let [
        DragEffect::Drop {
            target: DropTarget::Strip { window, slot },
        },
    ] = effects.as_slice()
    else {
        panic!("expected a strip drop, got {effects:?}");
    };
    movement.attach(tabs, *window, *slot).unwrap()
}

#[test]
fn reorder_commits_preview_in_caption_insets_and_below_the_strip() {
    let mut fixture = Fixture::new();
    for (at, slot, index) in [
        (Point::new(60., 22.), 0, 0),
        (Point::new(590., 22.), 2, 1),
        (Point::new(120., crate::shell::tab_strip::STRIP_H + 44.), 0, 0),
    ] {
        let origin = layout(&fixture.tabs, fixture.source);
        assert!(!origin.strip.contains(at));
        let mut drag = fixture.drag(&origin);
        assert_eq!(held_insertion(&drag), None);
        let frame = PointerFrame::new(at, Some((&origin, at)), Some(at));
        drag.moved(&frame);
        assert_eq!(held_insertion(&drag), Some((fixture.source, slot)));
        let moved = drop_on_strip(&mut drag, &frame, &fixture.movement, &mut fixture.tabs);
        assert!(!moved.source_emptied);
        assert_eq!(fixture.tabs.locate(fixture.tab).unwrap().index, index);
    }
    fixture.assert_live(fixture.source);
}

#[test]
fn tear_off_and_dock_preserve_the_live_session() {
    let mut fixture = Fixture::new();
    let floating = fixture.tabs.create_window();
    let destination = fixture.tabs.create_window();
    let destination_home = fixture.tabs.add_tab(destination, TabSlot::Home).unwrap();
    let origin = layout(&fixture.tabs, fixture.source);
    let mut drag = tear_off(&fixture, &origin);

    fixture
        .movement
        .attach(&mut fixture.tabs, floating, 0)
        .unwrap();
    assert_eq!(fixture.tabs.active_owner(fixture.tab), Some(floating));
    fixture.detach_and_bind();

    let target = layout(&fixture.tabs, destination);
    let near = Point::new(target.tabs[0].rect.center_x() + 20., crate::shell::tab_strip::STRIP_H + 12.);
    let approach = PointerFrame::new(Point::new(1200., crate::shell::tab_strip::STRIP_H + 12.), Some((&target, near)), None);
    assert_eq!(
        drag.moved(&approach),
        [DragEffect::Insertion {
            window: destination,
            slot: 1
        }]
    );
    assert_eq!(held_insertion(&drag), Some((destination, 1)));
    let outcome = drop_on_strip(&mut drag, &approach, &fixture.movement, &mut fixture.tabs);
    assert!(outcome.source_emptied);
    fixture.detach_and_bind();
    fixture.tabs.remove_window(floating);
    let order: Vec<_> = fixture
        .tabs
        .window(destination)
        .unwrap()
        .tabs()
        .iter()
        .map(|tab| tab.id())
        .collect();
    assert_eq!(order, [destination_home, fixture.tab]);
    fixture.assert_live(destination);
}

#[test]
fn cancelled_tear_off_restores_origin_order_and_active_tab() {
    for reason in [CancelReason::Escape, CancelReason::CaptureLost] {
        let mut fixture = Fixture::new();
        let origin = layout(&fixture.tabs, fixture.source);
        let mut drag = tear_off(&fixture, &origin);
        let floating = fixture.tabs.create_window();
        fixture
            .movement
            .attach(&mut fixture.tabs, floating, 0)
            .unwrap();
        assert_eq!(
            fixture.tabs.window(fixture.source).unwrap().active(),
            Some(fixture.home)
        );
        fixture.detach_and_bind();

        assert_eq!(drag.cancel(reason), [DragEffect::Cancel { reason }]);
        assert!(drag.release(&PointerFrame::floating(FAR)).is_empty());
        assert!(
            fixture
                .movement
                .rollback(&mut fixture.tabs)
                .unwrap()
                .source_emptied
        );
        fixture.detach_and_bind();
        fixture.tabs.remove_window(floating);
        assert_eq!(
            fixture.tabs.locate(fixture.tab),
            Some(fixture.movement.origin.origin)
        );
        fixture.assert_live(fixture.source);
    }
}

#[test]
fn failed_window_creation_or_attachment_keeps_the_source_mounted() {
    let mut fixture = Fixture::new();
    let origin = layout(&fixture.tabs, fixture.source);
    let mut drag = tear_off(&fixture, &origin);
    assert_eq!(
        attach_opened_window(
            None,
            &mut fixture.tabs,
            |_, _| panic!("failed creation cannot attach a tab"),
            |_, _| panic!("failed creation has no host to discard"),
        ),
        None
    );
    let provisional = fixture.tabs.create_window();
    assert_eq!(
        attach_opened_window(
            Some(provisional),
            &mut fixture.tabs,
            |_, _| false,
            |window, tabs| {
                tabs.remove_window(window).unwrap();
            },
        ),
        None,
    );
    assert!(!fixture.tabs.has_window(provisional));
    assert_eq!(
        drag.cancel(CancelReason::InvalidTarget),
        [DragEffect::Cancel {
            reason: CancelReason::InvalidTarget
        }]
    );
    assert_eq!(
        fixture.tabs.locate(fixture.tab),
        Some(fixture.movement.origin.origin)
    );
    let handle = fixture.movement.session.as_ref().unwrap();
    assert_eq!(handle.0.borrow().binding_gen, 1);
    fixture.assert_live(fixture.source);
}

#[test]
fn vanished_dock_target_preserves_the_owner_until_rollback() {
    let mut fixture = Fixture::new();
    let origin = layout(&fixture.tabs, fixture.source);
    let mut drag = tear_off(&fixture, &origin);
    let floating = fixture.tabs.create_window();
    let target = fixture.tabs.create_window();
    fixture
        .movement
        .attach(&mut fixture.tabs, floating, 0)
        .unwrap();
    fixture.detach_and_bind();
    let strip = layout(&fixture.tabs, target);
    let at = Point::new(120., 22.);
    let frame = PointerFrame::new(Point::new(1200., 22.), Some((&strip, at)), None);
    drag.moved(&frame);
    assert_eq!(held_insertion(&drag), Some((target, 0)));
    let effects = drag.release(&frame);
    let [
        DragEffect::Drop {
            target: DropTarget::Strip { window, slot },
        },
    ] = effects.as_slice()
    else {
        panic!("expected a strip drop, got {effects:?}");
    };
    fixture.tabs.remove_window(target);
    assert!(
        fixture
            .movement
            .attach(&mut fixture.tabs, *window, *slot)
            .is_err()
    );
    assert_eq!(fixture.tabs.active_owner(fixture.tab), Some(floating));
    assert!(
        fixture
            .movement
            .rollback(&mut fixture.tabs)
            .unwrap()
            .source_emptied
    );
    fixture.detach_and_bind();
    fixture.tabs.remove_window(floating);
    assert_eq!(
        fixture.tabs.locate(fixture.tab),
        Some(fixture.movement.origin.origin)
    );
    fixture.assert_live(fixture.source);
}

#[test]
fn move_to_new_window_requires_another_tab_in_the_source() {
    let mut tabs = Workspace::<()>::new();
    let source = tabs.create_window();
    let tab = tabs.add_tab(source, TabSlot::Home).unwrap();
    let movement = LiveMove::begin(&tabs, tab, None).unwrap();
    assert!(!movement.needs_new_window(&tabs));
    tabs.add_tab(source, TabSlot::Home).unwrap();
    assert!(movement.needs_new_window(&tabs));
}

#[cfg(target_os = "macos")]
#[test]
fn mac_polling_can_follow_but_cannot_start_a_drag() {
    use platform::tab_pointer::{PointerEvent, PointerSample};
    let sample = PointerSample {
        screen: FAR,
        display_scale: 2.,
        target: None,
    };
    assert_eq!(
        mac_pointer_update(PointerEvent::Tick(sample), false, true),
        Ok(None)
    );
    assert_eq!(
        mac_pointer_update(PointerEvent::Tick(sample), false, false),
        Err(CancelReason::CaptureLost)
    );
    assert_eq!(
        mac_pointer_update(PointerEvent::Tick(sample), true, true),
        Ok(Some((sample, false)))
    );
    assert_eq!(
        mac_pointer_update(PointerEvent::Dragged(sample), false, false),
        Ok(Some((sample, false)))
    );
}

#[cfg(target_os = "macos")]
#[test]
fn mac_fast_flick_measures_slop_from_the_mouse_down_position() {
    let origin = Point::new(-1440., 45.);
    let tab = TabId(1);
    let strip = StripLayout::new(WindowId(1), Rect::new(88., 0., 400., 44.), vec![]);
    let mut drag = TabDrag::press(tab, &strip, 0, mac_press_screen(origin, PRESS));
    let screen = Point::new(-1195., 170.);
    assert_eq!(
        drag.release(&PointerFrame::new(screen, Some((&strip, FAR)), Some(FAR))),
        [
            DragEffect::Armed,
            DragEffect::TearOff { at: screen },
            DragEffect::Drop {
                target: DropTarget::Floating { at: screen }
            },
        ],
    );
}

#[cfg(not(target_os = "linux"))]
fn hits_for(
    tabs: &Workspace<()>,
    window: WindowId,
    width: f32,
    lead: f32,
    trail: f32,
    scroll: f32,
) -> Hits {
    let window_tabs = tabs.window(window).unwrap().tabs();
    let strip = crate::shell::tab_strip::layout(width, lead, trail, window_tabs.len(), None, scroll);
    Hits {
        window,
        strip: strip.strip,
        viewport: strip.viewport,
        lead: strip.lead,
        gap: strip.gap,
        plus: strip.plus,
        tabs: window_tabs
            .iter()
            .zip(strip.tabs)
            .map(|(tab, rect)| (tab.id(), rect))
            .collect(),
        closes: Vec::new(),
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn single_tab_titlebar_dock_matches_preview_over_inactive_tab_gap_plus_and_blank_strip() {
    let make_dest = || {
        let mut tabs = Workspace::<()>::new();
        let dest = tabs.create_window();
        let active_tab = tabs.add_tab(dest, TabSlot::Home).unwrap();
        let inactive_first = tabs.add_tab(dest, TabSlot::Home).unwrap();
        let inactive_second = tabs.add_tab(dest, TabSlot::Home).unwrap();
        tabs.set_active(dest, active_tab).unwrap();
        let hits = hits_for(&tabs, dest, 1000., 88., 8., 0.);
        (tabs, dest, inactive_first, inactive_second, hits)
    };

    let (_, _, _, _, sample_hits) = make_dest();
    let tab0 = sample_hits.tabs[0].1;
    let tab1 = sample_hits.tabs[1].1;
    let plus = sample_hits.plus;
    let gap = sample_hits.gap;

    let cases = [
        (
            "left half of inactive tab",
            Point::new(tab1[0] + tab1[2] * 0.25, tab1[1] + tab1[3] * 0.5),
            1usize,
        ),
        (
            "right half of inactive tab",
            Point::new(tab1[0] + tab1[2] * 0.75, tab1[1] + tab1[3] * 0.5),
            2usize,
        ),
        (
            "gap between active and inactive tab",
            Point::new(tab0[0] + tab0[2] + 2., tab1[1] + tab1[3] * 0.5),
            1usize,
        ),
        (
            "plus button",
            Point::new(plus[0] + plus[2] * 0.5, plus[1] + plus[3] * 0.5),
            3usize,
        ),
        (
            "blank titlebar gap",
            Point::new(gap[0] + gap[2] * 0.5, gap[1] + gap[3] * 0.5),
            3usize,
        ),
    ];

    for (label, at, expected_slot) in cases {
        let (mut ws, dest, _, _, hits) = make_dest();
        let strip = strip_layout(&hits);
        let moving = ws.create_window();
        let sole = ws.add_tab(moving, TabSlot::Home).unwrap();
        let mut native_window = None;
        let lookup = |hit: ClientHit| (hit.0 == dest).then(|| (strip.clone(), hit.1));

        assert_eq!(
            step_native_move(&mut native_window, &ws, moving, Some((dest, at)), false, lookup),
            NativeMoveDecision::Preview(Some((dest, expected_slot))),
            "{label}: preview should target slot {expected_slot}",
        );
        assert_eq!(
            step_native_move(&mut native_window, &ws, moving, Some((dest, at)), true, lookup),
            NativeMoveDecision::Dock {
                tab: sole,
                target: dest,
                slot: expected_slot,
            },
            "{label}: release must dock at the same slot shown in preview",
        );
        assert_eq!(native_window, None);
        let outcome = ws.move_tab(sole, dest, expected_slot).unwrap();
        assert!(outcome.source_emptied);
        assert_eq!(ws.locate(sole).unwrap().index, expected_slot, "{label}");
        assert_eq!(
            ws.window(dest).unwrap().len(),
            4,
            "{label}: destination should hold all 4 tabs",
        );
    }

    // Releasing over the moving window itself or dragging a multi-tab window must never dock.
    let (mut tabs, dest, inactive_first, inactive_second, hits) = make_dest();
    let strip = strip_layout(&hits);
    let moving = tabs.create_window();
    let _sole = tabs.add_tab(moving, TabSlot::Home).unwrap();
    let mut native_window = None;
    let lookup = |hit: ClientHit| (hit.0 == dest).then(|| (strip.clone(), hit.1));
    let over_inactive = Point::new(tab1[0] + 20., 22.);
    assert_eq!(
        step_native_move(&mut native_window, &tabs, moving, Some((moving, over_inactive)), false, lookup),
        NativeMoveDecision::Preview(None),
    );
    assert_eq!(
        step_native_move(&mut native_window, &tabs, moving, Some((moving, over_inactive)), true, lookup),
        NativeMoveDecision::Clear,
    );
    tabs.add_tab(moving, TabSlot::Home).unwrap();
    assert_eq!(
        step_native_move(&mut native_window, &tabs, moving, Some((dest, over_inactive)), false, lookup),
        NativeMoveDecision::Preview(None),
    );
    assert_eq!(inactive_first, hits.tabs[1].0);
    assert_eq!(inactive_second, hits.tabs[2].0);
}

#[cfg(not(target_os = "linux"))]
#[test]
fn overflow_strip_plus_and_blank_gap_dock_at_end_and_inactive_visible_tab_inserts_in_place() {
    let mut tabs = Workspace::<()>::new();
    let dest = tabs.create_window();
    let mut ids = Vec::new();
    for _ in 0..10 {
        ids.push(tabs.add_tab(dest, TabSlot::Home).unwrap());
    }
    tabs.set_active(dest, ids[0]).unwrap();
    let moving = tabs.create_window();
    let sole = tabs.add_tab(moving, TabSlot::Home).unwrap();

    let hits = hits_for(&tabs, dest, 720., 88., 8., 0.);
    let strip = strip_layout(&hits);
    let lookup = |hit: ClientHit| (hit.0 == dest).then(|| (strip.clone(), hit.1));

    // Visible inactive tab 2 (left and right halves) inserts in place.
    let tab2 = hits.tabs[2].1;
    let mut native_window = None;
    assert_eq!(
        step_native_move(
            &mut native_window,
            &tabs,
            moving,
            Some((dest, Point::new(tab2[0] + 10., 22.))),
            false,
            lookup,
        ),
        NativeMoveDecision::Preview(Some((dest, 2))),
    );
    assert_eq!(
        step_native_move(
            &mut native_window,
            &tabs,
            moving,
            Some((dest, Point::new(tab2[0] + tab2[2] - 10., 22.))),
            true,
            lookup,
        ),
        NativeMoveDecision::Dock {
            tab: sole,
            target: dest,
            slot: 3,
        },
    );

    // Dropping on `+` or the blank gap past an overflowing row appends at the end (slot 10),
    // never onto a scrolled-off hidden tab's unclipped index.
    for at in [
        Point::new(hits.plus[0] + hits.plus[2] * 0.5, 22.),
        Point::new(hits.gap[0] + hits.gap[2] * 0.5, 22.),
    ] {
        let mut native_window = None;
        assert_eq!(
            step_native_move(&mut native_window, &tabs, moving, Some((dest, at)), false, lookup),
            NativeMoveDecision::Preview(Some((dest, 10))),
        );
        assert_eq!(
            step_native_move(&mut native_window, &tabs, moving, Some((dest, at)), true, lookup),
            NativeMoveDecision::Dock {
                tab: sole,
                target: dest,
                slot: 10,
            },
        );
    }
}
