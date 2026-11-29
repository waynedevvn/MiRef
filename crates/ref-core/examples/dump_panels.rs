//! Writes the JSON of viewer and web-editor fixture panels into a folder:
//! `cargo run -p ref-core --example dump_panels -- /tmp/panels`.
//!
//! The web shell's UI renderer is built and tested against these files.

use ref_core::action::Action;
use ref_core::ui::{Panel, Value};
use ref_core::{fixtures, media, Capabilities, Core, Device, Event, Store};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Default)]
struct Memory(RefCell<HashMap<String, Vec<u8>>>);

impl Store for Memory {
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
        "dump-node".into()
    }
    fn sign(&self, _: &[u8]) -> String {
        String::new()
    }
}

/// A fresh viewer-profile core with the fixture board open in a 1600x1000 window.
fn board() -> Core {
    let mut core = Core::new(Box::new(Memory::default()), 7);
    core.set_device(Box::new(Clock));
    let state = core.ui_state(false, false);
    core.dispatch(Event::Viewport([0., 0., 1600., 1000.]), &state);
    fixtures::open_board(&mut core);
    core.set_capabilities(Capabilities::viewer());
    core
}

/// A fresh web-editor-profile core with the fixture board open in a 1600x1000 window.
fn editor_board() -> Core {
    let mut core = Core::new(Box::new(Memory::default()), 7);
    core.set_device(Box::new(Clock));
    let state = core.ui_state(false, false);
    core.dispatch(Event::Viewport([0., 0., 1600., 1000.]), &state);
    fixtures::open_board(&mut core);
    fixtures::demo_camera(&mut core);
    core.set_capabilities(Capabilities::web_editor());
    core
}

/// The web-editor fixture board in a 390x844 phone window with the compact phone layout (spec 2026-11-22).
fn phone_board(caps: Capabilities) -> Core {
    let mut core = Core::new(Box::new(Memory::default()), 7);
    core.set_device(Box::new(Clock));
    let state = core.ui_state(false, false);
    core.dispatch(Event::Viewport([0., 0., 390., 844.]), &state);
    fixtures::open_board(&mut core);
    fixtures::demo_camera(&mut core);
    core.set_capabilities(caps);
    core.set_compact_layout(true);
    core
}

fn hero_screen_center(core: &Core) -> [f64; 2] {
    let hero = core
        .board()
        .expect("board")
        .items()
        .into_iter()
        .find(|n| n.name == fixtures::HERO)
        .expect("hero item");
    let r = core.camera().rect_to_screen([hero.x, hero.y, hero.width, hero.height]);
    [r[0] + r[2] / 2., r[1] + r[3] / 2.]
}

fn main() {
    let dir: PathBuf = std::env::args().nth(1).expect("usage: dump_panels <folder>").into();
    std::fs::create_dir_all(&dir).expect("create folder");
    let state = Default::default();
    let mut written = 0;
    let mut write_named = |core: &Core, panel: Panel, filename: &str| {
        let node = core.panel(panel).unwrap_or_else(|| panic!("panel {} ({filename}) is empty", panel.name()));
        let json = serde_json::to_string_pretty(&node).expect("serialise");
        std::fs::write(dir.join(filename), json).expect("write");
        written += 1;
    };
    let mut write = |core: &Core, panel: Panel| {
        write_named(core, panel, &format!("{}.json", panel.name()));
    };

    // Step 1 viewer fixture panels (9 files, filenames kept unchanged).
    for panel in [Panel::TopBar, Panel::Camera, Panel::Pages] {
        write(&board(), panel);
    }

    let mut core = board();
    core.dispatch(Event::Open(ref_core::doc::Board::from_items("Empty", Vec::new(), 1).expect("board")), &state);
    write(&core, Panel::Empty);

    let mut core = board();
    core.dispatch(Event::Run(Action::ToggleMinimap), &state);
    write(&core, Panel::Minimap);

    let mut core = board();
    ref_core::panels::toasts::push_notice(&mut core, "Copied link", "Paste it anywhere.");
    write(&core, Panel::Toasts);

    let mut core = board();
    core.set_capabilities(Capabilities::all());
    core.dispatch(Event::Run(Action::Share), &state);
    // Waiting first: a viewer switch closes the Share dialog unless this device waits for access.
    fixtures::share_guest_waiting(&mut core);
    core.set_capabilities(Capabilities::viewer());
    write(&core, Panel::Share);

    let mut core = board();
    core.dispatch(Event::Run(Action::Slideshow), &state);
    write(&core, Panel::Slideshow);

    let mut core = board();
    let video: ref_editor::Node = serde_json::from_value(serde_json::json!({
        "id": "plate-2", "kind": "video", "x": 0, "y": 0, "width": 240, "height": 160,
        "rotation": 0, "opacity": 1, "z": 0, "locked": false, "name": "galleon_sail_loop_v03.mp4",
        "fill": "transparent", "stroke": "transparent", "strokeWidth": 0, "text": "", "fontSize": 24,
        "points": [], "asset": null, "url": null, "comment": ""
    }))
    .expect("video item");
    core.dispatch(Event::Open(ref_core::doc::Board::from_items("Motion", vec![video], 1).expect("board")), &state);
    media::open(&mut core, "plate-2");
    core.dispatch(Event::MediaProgress { id: "plate-2".into(), playing: true, time: 8.0, duration: 18.0 }, &state);
    write(&core, Panel::Player);

    // Step 2 web-editor fixture panels (distinct `editor-*` filenames).
    write_named(&editor_board(), Panel::Dock, "editor-dock.json");
    write_named(&editor_board(), Panel::TopBar, "editor-topBar.json");
    write_named(&editor_board(), Panel::Camera, "editor-camera.json");

    let mut core = editor_board();
    core.dispatch(Event::Open(ref_core::doc::Board::from_items("Empty", Vec::new(), 1).expect("board")), &state);
    write_named(&core, Panel::Empty, "editor-empty.json");

    let mut core = editor_board();
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    write_named(&core, Panel::Selection, "editor-selection-image.json");

    let mut core = editor_board();
    fixtures::select_named(&mut core, &[fixtures::ART[0].0, fixtures::ART[1].0]);
    write_named(&core, Panel::Selection, "editor-selection-multi.json");

    let mut core = editor_board();
    fixtures::select_named(&mut core, &["Lighting direction"]);
    write_named(&core, Panel::Selection, "editor-selection-note.json");

    let mut core = editor_board();
    let [hx, hy] = hero_screen_center(&core);
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::ContextMenu, format!("ctx:open:{hx:.0},{hy:.0}"), Value::Click), &ui);
    write_named(&core, Panel::ContextMenu, "editor-contextMenu-item.json");

    let mut core = editor_board();
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:10,10".into(), Value::Click), &ui);
    write_named(&core, Panel::ContextMenu, "editor-contextMenu-canvas.json");

    let mut core = editor_board();
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::OpenProperties), &ui);
    write_named(&core, Panel::Properties, "editor-properties.json");

    let mut core = editor_board();
    fixtures::select_named(&mut core, &[fixtures::ART[0].0, fixtures::ART[1].0]);
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::OpenProperties), &ui);
    write_named(&core, Panel::Properties, "editor-properties-multi.json");

    let mut core = editor_board();
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::ToggleLayers), &ui);
    write_named(&core, Panel::Layers, "editor-layers.json");

    let mut core = editor_board();
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:object".into(), Value::Click), &ui);
    write_named(&core, Panel::MainMenu, "editor-mainMenu.json");

    let mut core = editor_board();
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::OpenSettings), &ui);
    write_named(&core, Panel::Settings, "editor-settings.json");

    let mut core = editor_board();
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::ImportMedia), &ui);
    write_named(&core, Panel::ImportMedia, "editor-importMedia.json");

    let mut core = editor_board();
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::AddMediaUrl), &ui);
    write_named(&core, Panel::ImportMedia, "editor-importMedia-url.json");

    // Phone layout fixture panels (compact trees, distinct `phone-*` filenames).
    let phone = || phone_board(Capabilities::web_editor());
    write_named(&phone(), Panel::TopBar, "phone-topBar.json");
    write_named(&phone(), Panel::Dock, "phone-dock.json");
    write_named(&phone(), Panel::Camera, "phone-camera.json");
    write_named(&phone(), Panel::Pages, "phone-pages.json");
    write_named(&phone_board(Capabilities::viewer()), Panel::TopBar, "phone-viewer-topBar.json");
    write_named(&phone_board(Capabilities::viewer()), Panel::Camera, "phone-viewer-camera.json");
    for (panel, click, file) in [
        (Panel::TopBar, "topbar:more:trigger", "phone-topBar-more.json"),
        (Panel::Dock, "dock:more:trigger", "phone-dock-more.json"),
        (Panel::Dock, "dock:shapes", "phone-dock-shapes.json"),
        (Panel::Camera, "camera:zoom", "phone-camera-zoom.json"),
        (Panel::Pages, "pages:chip", "phone-pages-sheet.json"),
    ] {
        let mut core = phone();
        let ui = core.ui_state(false, false);
        core.dispatch(Event::Ui(panel, click.into(), Value::Click), &ui);
        if file == "phone-dock-shapes.json" {
            // First tap picks the shape, the second opens the group.
            core.dispatch(Event::Ui(panel, click.into(), Value::Click), &ui);
        }
        write_named(&core, panel, file);
    }
    let mut core = phone();
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    write_named(&core, Panel::Selection, "phone-selection-image.json");
    let mut core = phone();
    fixtures::select_named(&mut core, &["Lighting direction"]);
    write_named(&core, Panel::Selection, "phone-selection-note.json");
    let mut core = phone();
    fixtures::select_named(&mut core, &[fixtures::ART[0].0, fixtures::ART[1].0]);
    write_named(&core, Panel::Selection, "phone-selection-multi.json");

    println!("wrote {written} files to {}", dir.display());
}
