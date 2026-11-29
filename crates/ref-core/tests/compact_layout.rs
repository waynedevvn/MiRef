//! Phone layout (spec 2026-11-22): `Core::set_compact_layout(true)` makes the top bar, dock, camera, pages and
//! selection panels build their compact trees; the default keeps the desktop trees untouched.
use ref_core::doc::Board;
use ref_core::tool::{self, Tool};
use ref_core::ui::{Node, Panel, Value, Widget};
use ref_core::{Capabilities, Core, Device, Event, Store, fixtures};

#[derive(Default)]
struct NullStore(std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>>);
impl Store for NullStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.0.borrow().get(name).cloned()
    }
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut().insert(name.into(), bytes.to_vec());
        Ok(())
    }
}

struct Clock;
impl Device for Clock {
    fn now_ms(&self) -> u64 {
        1_700_000_000_000
    }
    fn node_id(&self) -> String {
        "compact-node".into()
    }
    fn sign(&self, _: &[u8]) -> String {
        String::new()
    }
}

fn editor() -> Core {
    let mut core = Core::new(Box::new(NullStore::default()), 7);
    core.set_device(Box::new(Clock));
    core.dispatch(Event::Viewport([0., 0., 390., 844.]), &Default::default());
    fixtures::open_board(&mut core);
    core.set_capabilities(Capabilities::web_editor());
    core
}

fn with_pages(names: &[&str]) -> Core {
    let mut core = Core::new(Box::new(NullStore::default()), 7);
    let pages = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut p = tool::place(Tool::Page, [i as f64 * 1200., 0.], 1., i).unwrap();
            p.id = format!("p{}", i + 1);
            p.name = (*name).into();
            p
        })
        .collect();
    core.dispatch(Event::Open(Board::from_items("Board", pages, 1).unwrap()), &Default::default());
    core.dispatch(Event::Viewport([0., 0., 390., 844.]), &Default::default());
    core
}

fn click(core: &mut Core, panel: Panel, id: &str) {
    let state = core.ui_state(false, false);
    core.dispatch(Event::Ui(panel, id.into(), Value::Click), &state);
}

fn ids(node: &Node) -> Vec<String> {
    let mut out = vec![node.id.clone()];
    if let Widget::Popover { trigger, .. } = &node.widget {
        out.extend(ids(trigger));
    }
    for child in &node.children {
        out.extend(ids(child));
    }
    out
}

fn popover_open(node: &Node, id: &str) -> bool {
    matches!(node.find(id).map(|n| &n.widget), Some(Widget::Popover { open: true, .. }))
}

#[test]
fn default_layout_is_desktop_and_toggle_round_trips() {
    let mut core = editor();
    assert!(!core.compact_layout());
    let desktop: Vec<_> = [Panel::TopBar, Panel::Dock, Panel::Camera].iter().map(|p| core.panel(*p)).collect();
    core.set_compact_layout(true);
    assert!(core.compact_layout());
    assert_ne!(core.panel(Panel::Dock), desktop[1]);
    core.set_compact_layout(false);
    let back: Vec<_> = [Panel::TopBar, Panel::Dock, Panel::Camera].iter().map(|p| core.panel(*p)).collect();
    assert_eq!(back, desktop);
}

#[test]
fn compact_dock_has_seven_slots_without_hand() {
    let mut core = editor();
    core.set_compact_layout(true);
    let dock = core.panel(Panel::Dock).unwrap();
    let slots: Vec<&str> = dock.children.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(slots, ["dock:select", "dock:text", "dock:note", "dock:shapes", "dock:draw", "dock:import", "dock:more"]);
    assert!(dock.find("dock:hand").is_none());
    let all = ids(&dock);
    for id in ["dock:rectangle", "dock:ellipse", "dock:connector"] {
        assert!(all.iter().any(|i| i == id), "{id} in Shapes");
    }
    // The web editor profile has no Table and no Eyedropper (caps), so the sheet has the other four tools and the
    // nine reaction stickers.
    for id in ["dock:swatch", "dock:chip", "dock:frame", "dock:page"] {
        assert!(all.iter().any(|i| i == id), "{id} in More");
    }
    assert!(all.iter().any(|i| i == "dock:stickers:grid"), "sticker picker in More");
    for &(key, _, _) in ref_core::sticker::STICKERS.iter() {
        let id = format!("dock:sticker:{key}");
        assert!(all.iter().any(|i| *i == id), "{id} in More");
    }
}

#[test]
fn compact_shapes_slot_opens_picker_and_more_shows_active_tool() {
    let mut core = editor();
    core.set_compact_layout(true);
    // First tap arms the remembered shape and opens the Shapes picker directly (one tap, so the tool and its
    // palette stay in reach on a phone); without a selection the phone Tool Options Bar stays away and the dock
    // stays mounted.
    click(&mut core, Panel::Dock, "dock:shapes:trigger");
    assert_eq!(core.tool(), ref_core::tool::ShapeTool::default().parent_tool());
    assert!(popover_open(&core.panel(Panel::Dock).unwrap(), "dock:shapes"));
    assert!(core.panel(Panel::Selection).is_none());
    click(&mut core, Panel::Dock, "dock:ellipse");
    assert_eq!(core.tool(), Tool::Ellipse);
    let dock = core.panel(Panel::Dock).unwrap();
    assert!(!popover_open(&dock, "dock:shapes"));
    // The slot now shows the last shape, even after another tool. The Select slot arms Select with the remembered
    // mode and opens its palette on the same tap; picking a mode switches the marquee.
    click(&mut core, Panel::Dock, "dock:select:trigger");
    assert_eq!(core.tool(), Tool::Select);
    click(&mut core, Panel::Dock, "dock:select:rect");
    assert_eq!(core.tool(), Tool::Select);
    let dock = core.panel(Panel::Dock).unwrap();
    let Some(Widget::Popover { trigger, .. }) = dock.find("dock:shapes").map(|n| &n.widget) else { panic!() };
    assert!(matches!(&trigger.widget, Widget::IconButton { icon, selected: false, .. } if icon == "shape-ellipse.svg"));

    click(&mut core, Panel::Dock, "dock:more:trigger");
    assert!(popover_open(&core.panel(Panel::Dock).unwrap(), "dock:more"));
    click(&mut core, Panel::Dock, "dock:frame");
    assert_eq!(core.tool(), Tool::Frame);
    let dock = core.panel(Panel::Dock).unwrap();
    let Some(Widget::Popover { trigger, open, .. }) = dock.find("dock:more").map(|n| &n.widget) else { panic!() };
    assert!(!open);
    assert!(matches!(&trigger.widget, Widget::IconButton { icon, selected: true, .. } if icon == "tool-frame.svg"));
}

#[test]
fn compact_dock_hides_for_viewers() {
    let mut core = editor();
    core.set_capabilities(Capabilities::viewer());
    core.set_compact_layout(true);
    assert!(core.panel(Panel::Dock).is_none());
}

#[test]
fn compact_camera_is_undo_redo_and_zoom_menu() {
    let mut core = editor();
    core.set_compact_layout(true);
    let camera = core.panel(Panel::Camera).unwrap();
    let row: Vec<&str> = camera.children.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(row, ["camera:undo", "camera:redo", "camera:zoom-menu"]);
    assert!(matches!(camera.widget, Widget::Row { .. }));
    let zoom = core.camera().zoom;
    click(&mut core, Panel::Camera, "camera:zoom");
    assert!(popover_open(&core.panel(Panel::Camera).unwrap(), "camera:zoom-menu"));
    assert_eq!(core.camera().zoom, zoom, "the chip opens the menu, it does not reset");
    click(&mut core, Panel::Camera, "camera:zoom-in");
    assert!(core.camera().zoom > zoom);
    assert!(popover_open(&core.panel(Panel::Camera).unwrap(), "camera:zoom-menu"));
    click(&mut core, Panel::Camera, "camera:reset");
    assert!((core.camera().zoom - 1.).abs() < 1e-6);
    assert!(!popover_open(&core.panel(Panel::Camera).unwrap(), "camera:zoom-menu"));
}

#[test]
fn compact_pages_chip_and_sheet() {
    let mut core = with_pages(&["Concept BG", "Symbols"]);
    core.set_compact_layout(true);
    let pages = core.panel(Panel::Pages).unwrap();
    assert!(pages.find("pages:tabs").is_none());
    let all = ids(&pages);
    assert!(all.iter().any(|i| i == "pages:chip"));
    assert!(all.iter().any(|i| i == "pages:go:p2"));
    assert!(all.iter().any(|i| i == "pages:add"));
    click(&mut core, Panel::Pages, "pages:chip");
    assert!(popover_open(&core.panel(Panel::Pages).unwrap(), "pages:sheet"));
    let cam = core.camera();
    click(&mut core, Panel::Pages, "pages:go:p2");
    assert_ne!(core.camera(), cam);
    assert!(!popover_open(&core.panel(Panel::Pages).unwrap(), "pages:sheet"));
    click(&mut core, Panel::Pages, "pages:add");
    assert_eq!(core.board().unwrap().items().len(), 3);

    // One page and a viewer who cannot add pages: no chip.
    let mut one = with_pages(&["Only"]);
    one.set_capabilities(Capabilities::viewer());
    one.set_compact_layout(true);
    assert!(one.panel(Panel::Pages).is_none());
}

#[test]
fn compact_topbar_is_one_row_with_more_menu_and_no_layers() {
    let mut core = editor();
    core.set_compact_layout(true);
    let top = core.panel(Panel::TopBar).unwrap();
    let all = ids(&top);
    for id in ["topbar:menu", "topbar:brand", "topbar:title", "topbar:save", "topbar:more", "topbar:focus"] {
        assert!(all.iter().any(|i| i == id), "{id} in compact top bar");
    }
    assert!(!all.iter().any(|i| i == "topbar:layers"));
    assert!(matches!(&top.find("topbar:save").unwrap().widget, Widget::Badge { dot: true, label, .. } if label == "Saved"));
    click(&mut core, Panel::TopBar, "topbar:more:trigger");
    assert!(popover_open(&core.panel(Panel::TopBar).unwrap(), "topbar:more"));
    click(&mut core, Panel::TopBar, "topbar:focus");
    assert!(core.panel(Panel::TopBar).is_none(), "focus mode hides the chrome");
    assert!(core.modes().focus);
}

#[test]
fn compact_selection_starts_with_done() {
    let mut core = editor();
    core.set_compact_layout(true);
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let sel = core.panel(Panel::Selection).unwrap();
    assert_eq!(sel.children[0].id, "sel:done");
    click(&mut core, Panel::Selection, "sel:done");
    assert!(core.selection().is_empty());

    fixtures::select_named(&mut core, &["Lighting direction"]);
    let sel = core.panel(Panel::Selection).unwrap();
    assert_eq!(sel.children[0].id, "sel:done");
    assert_eq!(sel.children.iter().filter(|n| n.id == "sel:done").count(), 1);

    fixtures::select_named(&mut core, &[fixtures::ART[0].0, fixtures::ART[1].0]);
    assert_eq!(core.panel(Panel::Selection).unwrap().children[0].id, "sel:done");
    click(&mut core, Panel::Selection, "sel:done");
    assert!(core.selection().is_empty());
}

#[test]
fn canvas_tap_closes_compact_menus() {
    let mut core = editor();
    core.set_compact_layout(true);
    click(&mut core, Panel::Dock, "dock:more:trigger");
    assert!(popover_open(&core.panel(Panel::Dock).unwrap(), "dock:more"));
    let state = core.ui_state(false, false);
    let p = ref_core::gesture::Pointer {
        at: [200., 400.],
        button: ref_core::gesture::Button::Left,
        shift: false,
        alt: false,
        cmd: false,
        ctrl: false,
        clicks: 1,
        space: false,
        pressure: None,
    };
    core.dispatch(Event::PointerDown(p), &state);
    assert!(!popover_open(&core.panel(Panel::Dock).unwrap(), "dock:more"));
}

fn touch(at: [f64; 2]) -> ref_core::gesture::Pointer {
    ref_core::gesture::Pointer {
        at,
        button: ref_core::gesture::Button::Left,
        shift: false,
        alt: false,
        cmd: false,
        ctrl: false,
        clicks: 1,
        space: false,
        pressure: None,
    }
}

fn tap(core: &mut Core, at: [f64; 2]) {
    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(touch(at)), &state);
    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerUp(touch(at)), &state);
}

fn item_count(core: &Core) -> usize {
    core.board().unwrap().items().len()
}

/// A screen point over empty board (no item under it).
fn empty_spot(core: &mut Core) -> [f64; 2] {
    // Move the camera far from every item, so the point is bare board.
    fixtures::pan(core, [-100_000., -100_000.]);
    [200., 400.]
}

#[test]
fn canvas_tap_that_closes_a_phone_menu_does_nothing_else() {
    let mut core = editor();
    core.set_compact_layout(true);
    let at = empty_spot(&mut core);

    // A creation tool is on: the tap that closes the More sheet must not stamp a note.
    click(&mut core, Panel::Dock, "dock:note");
    let before = item_count(&core);
    click(&mut core, Panel::Dock, "dock:more:trigger");
    assert!(popover_open(&core.panel(Panel::Dock).unwrap(), "dock:more"));
    tap(&mut core, at);
    assert!(core.popover_id().is_none(), "the tap closes the sheet");
    assert_eq!(item_count(&core), before, "and stamps nothing");
    // The next tap is a normal one again.
    tap(&mut core, at);
    assert_eq!(item_count(&core), before + 1, "the next tap stamps");

    // A style-bar sheet: the closing tap keeps the selection.
    let mut core = editor();
    core.set_compact_layout(true);
    let at = empty_spot(&mut core);
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let selected = core.selection().to_vec();
    click(&mut core, Panel::Selection, "sel:more:trigger");
    assert_eq!(core.popover_id(), Some("sel:more:popover"));
    tap(&mut core, at);
    assert!(core.popover_id().is_none(), "the tap closes the style-bar sheet");
    assert_eq!(core.selection(), selected.as_slice(), "and keeps the selection");
    tap(&mut core, at);
    assert!(core.selection().is_empty(), "the next tap on empty board deselects");
}

#[test]
fn desktop_canvas_press_still_passes_through_a_closing_menu() {
    let mut core = editor();
    let at = empty_spot(&mut core);
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    click(&mut core, Panel::Selection, "sel:more:trigger");
    assert_eq!(core.popover_id(), Some("sel:more:popover"));
    tap(&mut core, at);
    assert!(core.selection().is_empty(), "desktop: the press deselects as before");
}

#[test]
fn phone_never_opens_layers() {
    let mut core = editor();
    core.set_compact_layout(true);
    click(&mut core, Panel::TopBar, "topbar:menu");
    click(&mut core, Panel::MainMenu, "menu:top:view");
    let menu = core.panel(Panel::MainMenu).unwrap();
    assert!(menu.find("menu:view:layers").is_none(), "not offered on a phone");
    click(&mut core, Panel::MainMenu, "menu:view:layers");
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(ref_core::action::Action::ToggleLayers), &state);
    assert!(core.panel(Panel::Layers).is_none(), "the action does nothing on a phone");

    // Layers open on a wide window, then the window narrows to a phone: the panel closes with it.
    let mut core = editor();
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(ref_core::action::Action::ToggleLayers), &state);
    assert!(core.panel(Panel::Layers).is_some());
    core.set_compact_layout(true);
    assert!(core.panel(Panel::Layers).is_none());
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    assert!(core.panel(Panel::Selection).is_some(), "the style bar shows for a photo");
}

#[test]
fn escape_closes_phone_menus() {
    let escape = ref_core::keys::Chord { key: "escape".into(), cmd: false, ctrl: false, alt: false, shift: false };
    let mut core = editor();
    core.set_compact_layout(true);
    for (panel, trigger) in [
        (Panel::Dock, "dock:more:trigger"),
        (Panel::Camera, "camera:zoom"),
        (Panel::TopBar, "topbar:more:trigger"),
    ] {
        click(&mut core, panel, trigger);
        assert!(core.popover_id().is_some(), "{trigger} opens");
        let state = core.ui_state(true, false);
        let fx = core.dispatch(Event::UiKey { panel, id: trigger.into(), chord: escape.clone(), text: String::new() }, &state);
        assert!(core.popover_id().is_none(), "Escape on {trigger} closes it");
        assert!(!fx.is_empty(), "handled");
    }
    // Nothing open: Escape on a button is not handled here (the page keeps it).
    let state = core.ui_state(false, false);
    let fx = core.dispatch(
        Event::UiKey { panel: Panel::Dock, id: "dock:select".into(), chord: escape, text: String::new() },
        &state,
    );
    assert!(fx.is_empty());
}

#[test]
fn properties_sheet_closes_an_open_style_bar_sheet() {
    let mut core = editor();
    core.set_compact_layout(true);
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    click(&mut core, Panel::Selection, "sel:more:trigger");
    assert!(core.popover_id().is_some());
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(ref_core::action::Action::OpenProperties), &state);
    assert!(core.panel(Panel::Properties).is_some());
    assert!(core.popover_id().is_none(), "one sheet at a time");
}

#[test]
fn phone_submenu_goes_back_to_its_category() {
    let mut core = editor();
    core.set_compact_layout(true);
    click(&mut core, Panel::TopBar, "topbar:menu");
    click(&mut core, Panel::MainMenu, "menu:top:view");
    click(&mut core, Panel::MainMenu, "menu:sub:view:filter");
    assert_eq!(core.popover_id(), Some("menu:view:filter"));
    let menu = core.panel(Panel::MainMenu).unwrap();
    let sub = menu.find("menu:submenu").unwrap();
    assert_eq!(sub.children[0].id, "menu:back");
    click(&mut core, Panel::MainMenu, "menu:back");
    assert_eq!(core.popover_id(), Some("menu:view"));

    // Desktop keeps its side-by-side submenu without a back row.
    let mut core = editor();
    click(&mut core, Panel::TopBar, "topbar:menu");
    click(&mut core, Panel::MainMenu, "menu:top:view");
    click(&mut core, Panel::MainMenu, "menu:sub:view:filter");
    let menu = core.panel(Panel::MainMenu).unwrap();
    assert!(menu.find("menu:back").is_none());
}
