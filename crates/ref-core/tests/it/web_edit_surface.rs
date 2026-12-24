use ref_core::action::Action;
use ref_core::doc::Board;
use ref_core::gesture::{Button, Pointer};
use ref_core::tool::{Tool, place};
use ref_core::{Capabilities, Core, Effect, Event, MediaLimits, Store, library, net, sync, text};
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

fn core_with_rect() -> (Core, String) {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    let mut item = place(Tool::Rectangle, [200., 200.], 1.0, 0).unwrap();
    item.id = "r1".into();
    item.x = 100.;
    item.y = 100.;
    item.width = 200.;
    item.height = 120.;
    let id = item.id.clone();
    let board = Board::from_items("Test", vec![item], 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    (core, id)
}

#[test]
fn pointer_cancel_during_move_reverts_preview_without_changing_board_version() {
    let (mut core, id) = core_with_rect();
    let version_before = core.board().unwrap().version();
    let pos_before = {
        let item = core.board().unwrap().get(&id).unwrap();
        (item.x, item.y)
    };

    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    let move_fx = core.dispatch(Event::PointerMove(pointer([250., 210.])), &state);
    assert!(move_fx.iter().any(|fx| matches!(fx, Effect::Items { changed, .. } if changed.contains(&id))));
    assert!(core.drag_view().is_some(), "drag preview active during move");
    let preview_pos = {
        let item = core.board().unwrap().get(&id).unwrap();
        (item.x, item.y)
    };
    assert_ne!(preview_pos, pos_before, "item should preview at dragged position");
    assert_eq!(core.board().unwrap().version(), version_before, "preview has not committed yet");

    // Cancelling drops the preview and leaves the document untouched.
    let cancel_fx = core.dispatch(Event::PointerCancel, &state);
    assert!(cancel_fx.iter().any(|fx| matches!(fx, Effect::Items { changed, .. } if changed.contains(&id))));
    assert!(cancel_fx.contains(&Effect::View));
    assert!(core.drag_view().is_none(), "drag preview cleared on PointerCancel");
    assert_eq!(core.board().unwrap().version(), version_before, "board version unchanged on PointerCancel");
    let pos_after = {
        let item = core.board().unwrap().get(&id).unwrap();
        (item.x, item.y)
    };
    assert_eq!(pos_after, pos_before, "item position restored after PointerCancel");

    // A stray PointerUp after PointerCancel commits nothing.
    core.dispatch(Event::PointerUp(pointer([250., 210.])), &state);
    assert_eq!(core.board().unwrap().version(), version_before);
    let pos_final = {
        let item = core.board().unwrap().get(&id).unwrap();
        (item.x, item.y)
    };
    assert_eq!(pos_final, pos_before);
}

#[test]
fn pointer_cancel_during_marquee_clears_marquee_and_preserves_selection() {
    let (mut core, _) = core_with_rect();
    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pointer([10., 10.])), &state);
    let move_fx = core.dispatch(Event::PointerMove(pointer([320., 260.])), &state);
    assert!(move_fx.iter().any(|fx| matches!(fx, Effect::Marquee(Some(_)))));

    let cancel_fx = core.dispatch(Event::PointerCancel, &state);
    assert!(cancel_fx.contains(&Effect::Marquee(None)));
    assert!(core.selection().is_empty());
}

#[test]
fn web_editor_can_move_and_undo_item() {
    let (mut core, id) = core_with_rect();
    core.set_capabilities(Capabilities::web_editor());
    let version_before = core.board().unwrap().version();
    let pos_before = {
        let item = core.board().unwrap().get(&id).unwrap();
        (item.x, item.y)
    };

    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pointer([150., 150.])), &state);
    core.dispatch(Event::PointerMove(pointer([210., 190.])), &state);
    core.dispatch(Event::PointerUp(pointer([210., 190.])), &state);

    assert_ne!(core.board().unwrap().version(), version_before);
    let pos_moved = {
        let item = core.board().unwrap().get(&id).unwrap();
        (item.x, item.y)
    };
    assert_eq!(pos_moved, (pos_before.0 + 60., pos_before.1 + 40.));

    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Undo), &state);
    let pos_undone = {
        let item = core.board().unwrap().get(&id).unwrap();
        (item.x, item.y)
    };
    assert_eq!(pos_undone, pos_before);
}

#[test]
fn coarse_pointer_and_handle_metrics_default_to_desktop_values() {
    let (mut core, _) = core_with_rect();
    assert!(!core.coarse_pointer());
    let fine = core.handle_metrics();
    assert_eq!(fine.hit_radius, 8.0);
    assert_eq!(fine.edge_hit_radius, 6.0);
    assert_eq!(fine.drawn_size, 8.0);
    assert!(!fine.rotate_handle);

    core.set_coarse_pointer(true);
    assert!(core.coarse_pointer());
    let coarse = core.handle_metrics();
    assert_eq!(coarse.hit_radius, 22.0);
    assert_eq!(coarse.edge_hit_radius, 22.0);
    assert_eq!(coarse.drawn_size, 12.0);
    assert!(coarse.rotate_handle);

    core.set_coarse_pointer(false);
    assert!(!core.coarse_pointer());
}

#[test]
fn e0_surface_stubs_compile_and_preserve_current_behaviour() {
    let (mut core, id) = core_with_rect();

    // PointerHold stub is a no-op until E2.
    let state = core.ui_state(false, false);
    assert!(core.dispatch(Event::PointerHold(pointer([150., 150.])), &state).is_empty());

    // Sync / upload / media-limit stubs until E4.
    assert!(core.flush().is_empty());
    assert!(!core.unsent_changes());
    assert!(core.pending_uploads().is_empty());
    assert_eq!(sync::status_note(&core), None);
    assert!(
        core.dispatch(
            Event::Net(net::In::BlobServed {
                board: "b1".into(),
                hash: "a".repeat(64),
                node: "peer1".into(),
            }),
            &state,
        )
        .is_empty()
    );

    core.prime_dhash("a".repeat(64), Some(0x1234_5678));
    assert_eq!(core.accepts_file("photo.png", 1024), Ok(()));

    let defaults = MediaLimits::default();
    assert_eq!(defaults.max_file_bytes, library::MAX_MEDIA_FILE_BYTES);
    assert_eq!(defaults.max_files, usize::MAX);
    assert_eq!(defaults.max_pixels, u64::MAX);
    assert_eq!(core.media_limits(), defaults);

    let web_phone = MediaLimits {
        max_file_bytes: 32 * 1024 * 1024,
        max_files: 50,
        max_pixels: 64_000_000,
    };
    core.set_media_limits(web_phone);
    assert_eq!(core.media_limits(), web_phone);

    // Text hit-test and caret stubs until E3.
    let item = core.board().unwrap().get(&id).unwrap();
    assert_eq!(text::index_at(item, [150., 150.], &core.camera()), 0);
    assert_eq!(core.edit_caret(), None);
}
