//! Writes overlay JSON for the core fixture states into a folder, for `web/src/overlay` tests (E16).
//!
//! `cargo run -p ref-scene --example dump_overlay -- <folder>` (default `web/tests/fixtures/overlay`)
//! writes `<name>.json` for each fixture state and `summary.json`.
use ed25519_dalek::{Signer, SigningKey};
use ref_core::gesture::{Button, Pointer};
use ref_core::settings::Value;
use ref_core::ui::{Panel, Value as UiValue};
use ref_core::{Capabilities, Core, Device, Event, Store, action::Action, fixtures};
use ref_scene::{Overlay, Part, SceneBuilder};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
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

fn drag_with_guides() -> Overlay {
    let mut core = setup_board("dark");
    let _ = core.dispatch(Event::Set("snap".into(), Value::Bool(true)), &Default::default());
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let item = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
    let start = core.camera().to_screen([item.x + item.width / 2., item.y + item.height / 2.]);
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::PointerDown(ptr(start)), &state);
    // Move slightly so both snap guides and alignment guides can engage.
    let _ = core.dispatch(Event::PointerMove(ptr([start[0] + 48., start[1] + 24.])), &state);
    SceneBuilder::new(SIZE, 2.).overlay(&core)
}

fn rotate() -> Overlay {
    let mut core = setup_board("dark");
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let item = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
    let top_mid = core.camera().to_screen([item.x + item.width / 2., item.y]);
    let zone = [top_mid[0], top_mid[1] - 14.];
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::PointerDown(ptr(zone)), &state);
    let _ = core.dispatch(Event::PointerMove(ptr([zone[0] + 70., zone[1] + 20.])), &state);
    SceneBuilder::new(SIZE, 2.).overlay_with(&core, Some([zone[0] + 70., zone[1] + 20.]), false)
}

fn crop() -> Overlay {
    let mut core = setup_board("dark");
    fixtures::crop_demo(&mut core);
    SceneBuilder::new(SIZE, 2.).overlay(&core)
}

fn text_edit_selection() -> Overlay {
    let mut core = setup_board("dark");
    fixtures::select_named(&mut core, &["Lighting direction"]);
    let note = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
    let start = note.text.find("cool ghost teal").unwrap();
    let end = start + "cool ghost teal".chars().count();
    let state = core.ui_state(false, true);
    let _ = core.dispatch(Event::TextStart, &state);
    let _ = core.dispatch(Event::TextSelection(start..end), &state);
    SceneBuilder::new(SIZE, 2.).overlay(&core)
}

fn text_edit_caret() -> Overlay {
    let mut core = setup_board("dark");
    fixtures::select_named(&mut core, &["Lighting direction"]);
    let note = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
    let caret = note.text.find("cores.").unwrap() + "cores.".chars().count();
    let state = core.ui_state(false, true);
    let _ = core.dispatch(Event::TextStart, &state);
    let _ = core.dispatch(Event::TextSelection(caret..caret), &state);
    SceneBuilder::new(SIZE, 2.).overlay(&core)
}

fn two_peers() -> Overlay {
    let mut core = setup_board("dark");
    fixtures::peers(&mut core, &[(0, [480., 240.]), (1, [820., 360.])]);
    // Give both peers real item ids on the board so peer selections show too.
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
    SceneBuilder::new(SIZE, 2.).overlay(&core)
}

fn context_menu() -> Overlay {
    let mut core = setup_board("dark");
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let state = core.ui_state(false, false);
    let _ = core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:520,310".into(), UiValue::Click), &state);
    SceneBuilder::new(SIZE, 2.).overlay(&core)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    file: String,
    name: String,
    cursor: String,
    parts: usize,
    rects: usize,
    lines: usize,
    labels: usize,
    cursors: usize,
    carets: usize,
    has_selection_box: bool,
    has_context_menu: bool,
}

fn summarize(file: String, name: String, ov: &Overlay) -> Summary {
    let (mut rects, mut lines, mut labels, mut cursors, mut carets) = (0, 0, 0, 0, 0);
    for p in &ov.parts {
        match p {
            Part::Rect { .. } => rects += 1,
            Part::Line { .. } => lines += 1,
            Part::Label { .. } => labels += 1,
            Part::Cursor { .. } => cursors += 1,
            Part::Caret { .. } => carets += 1,
        }
    }
    Summary {
        file,
        name,
        cursor: ov.cursor.clone(),
        parts: ov.parts.len(),
        rects,
        lines,
        labels,
        cursors,
        carets,
        has_selection_box: ov.selection_box.is_some(),
        has_context_menu: ov.context_menu_at.is_some(),
    }
}

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "web/tests/fixtures/overlay".into()));
    std::fs::create_dir_all(&dir).expect("output folder");
    let cases = [
        ("drag-guides", drag_with_guides()),
        ("rotate", rotate()),
        ("crop", crop()),
        ("text-edit", text_edit_selection()),
        ("text-caret", text_edit_caret()),
        ("two-peers", two_peers()),
        ("context-menu", context_menu()),
    ];
    let mut summary = Vec::new();
    for (name, ov) in &cases {
        let file = format!("{name}.json");
        let bytes = serde_json::to_vec_pretty(ov).expect("serialize overlay");
        std::fs::write(dir.join(&file), bytes).expect("write overlay json");
        summary.push(summarize(file, (*name).into(), ov));
    }
    std::fs::write(dir.join("summary.json"), serde_json::to_vec_pretty(&summary).unwrap())
        .expect("write summary");
    for s in &summary {
        println!(
            "{}: cursor={} parts={} (rect={} line={} label={} cursor={} caret={}) selBox={} ctx={}",
            s.file, s.cursor, s.parts, s.rects, s.lines, s.labels, s.cursors, s.carets,
            s.has_selection_box, s.has_context_menu,
        );
    }
}
