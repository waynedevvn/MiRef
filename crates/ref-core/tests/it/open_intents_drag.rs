use ed25519_dalek::{Signer as _, SigningKey};
use ref_core::action::Action;
use ref_core::drop::{DropFile, DropItem, DropPayload, ResolvedDrop, ResolvedEntry};
use ref_core::gesture::{Button, Pointer};
use ref_core::tool::{Tool, place};
use ref_core::ui::{Panel, Value};
use ref_core::{
    Capabilities, Core, Device, Effect, Event, OpenDisposition, OpenIntent, OpenSource, Store,
    access, auth, export, library, net, panels, settings, sync,
};
use ref_editor::Kind;
use std::cell::{Cell, RefCell};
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
    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let mut names = std::collections::BTreeSet::new();
        for key in self.0.borrow().keys() {
            if let Some(rest) = key.strip_prefix(&prefix)
                && let Some(head) = rest.split('/').next()
                && !head.is_empty()
            {
                names.insert(head.to_owned());
            }
        }
        names.into_iter().collect()
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        let prefix = format!("{name}/");
        self.0.borrow_mut().retain(|k, _| k != name && !k.starts_with(&prefix));
        Ok(())
    }
}

#[derive(Clone)]
struct TestDevice {
    key: SigningKey,
    now: Rc<Cell<u64>>,
    machine: String,
    pid: u32,
}

impl TestDevice {
    fn new(key_seed: u8, machine: &str, pid: u32) -> Self {
        Self {
            key: SigningKey::from_bytes(&[key_seed; 32]),
            now: Rc::new(Cell::new(1_700_000_000_000)),
            machine: machine.into(),
            pid,
        }
    }
}

impl Device for TestDevice {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }
    fn node_id(&self) -> String {
        self.key
            .verifying_key()
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    fn sign(&self, bytes: &[u8]) -> String {
        self.key
            .sign(bytes)
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    fn machine_name(&self) -> String {
        self.machine.clone()
    }
    fn process_id(&self) -> u32 {
        self.pid
    }
}

fn make_core(store: MemStore, caps: Capabilities, seed: u64, dev: TestDevice) -> (Core, Rc<Cell<u64>>) {
    let now = dev.now.clone();
    let mut core = Core::new(Box::new(store), seed);
    core.set_device(Box::new(dev));
    core.set_capabilities(caps);
    core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
    (core, now)
}

fn make_node(tool: Tool, id: &str, x: f64, y: f64, w: f64, h: f64, z: f64, locked: bool) -> ref_editor::Node {
    let mut n = place(tool, [x + w / 2., y + h / 2.], 1.0, 0).unwrap();
    n.id = id.into();
    n.x = x;
    n.y = y;
    n.width = w;
    n.height = h;
    n.z = z;
    n.locked = locked;
    n
}

fn tiny_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(16, 12, image::Rgba([80, 140, 220, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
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

fn intents_of(effects: &[Effect]) -> Vec<OpenIntent> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::OpenIntent(intent) => Some(intent.clone()),
            _ => None,
        })
        .collect()
}

fn seed_owner_access(store: &MemStore, dev: &TestDevice, board_id: &str) {
    let owner_node = dev.node_id();
    let body = access::AccessBody {
        board: board_id.into(),
        owner_node: owner_node.clone(),
        rev: 1,
        members: vec![access::Member {
            email: "owner@example.com".into(),
            name: "Owner".into(),
            role: access::Role::Owner,
            nodes: vec![owner_node.clone()],
            picture: String::new(),
            expires_ms: None,
            sub: String::new(),
        }],
        signer: owner_node,
        ..Default::default()
    };
    let mut sign_msg = b"miref-board-access-v1\0".to_vec();
    sign_msg.extend(serde_json::to_vec(&body).unwrap());
    let signed = access::SignedAccess { body, signature: dev.sign(&sign_msg) };
    store.write(&format!("access/{board_id}.json"), &serde_json::to_vec(&signed).unwrap()).unwrap();
    store
        .write(&format!("access/{board_id}.log.json"), &serde_json::to_vec(&vec![signed]).unwrap())
        .unwrap();
}

#[test]
fn intent_table_emits_open_intent_without_mutating_core_and_executes_on_chosen_session() {
    let store = MemStore::default();
    let dev = TestDevice::new(1, "TestMac", 100);
    let (mut core, now) = make_core(store.clone(), Capabilities::all(), 1, dev.clone());
    let _ = library::create(&mut core, "Board A", "");
    let board_a = core.board_id().unwrap().to_owned();
    let _ = library::save(&mut core);
    now.set(now.get() + 2_000);
    let _ = library::create(&mut core, "Board B", "");
    let board_b = core.board_id().unwrap().to_owned();
    let mir_bytes = export::save_board_file(&core)
        .into_iter()
        .find_map(|e| match e {
            Effect::SaveFile { bytes, .. } => Some(bytes),
            _ => None,
        })
        .expect("saved .mir");
    // Open Board A as the live current tab.
    let _ = library::open(&mut core, &board_a);
    let state = core.ui_state(false, false);

    // 1. Library card clicks & explicit dispositions.
    let fx = core.dispatch(Event::Ui(Panel::Library, format!("board:{board_b}"), Value::Click), &state);
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Board(board_b.clone()), disposition: OpenDisposition::Default }]
    );
    assert_eq!(core.board_id(), Some(board_a.as_str()));

    let fx = core.dispatch(
        Event::Ui(Panel::Library, format!("board:{board_b}:open-current"), Value::Click),
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Board(board_b.clone()), disposition: OpenDisposition::CurrentTab }]
    );

    let fx = core.dispatch(
        Event::Ui(Panel::Library, format!("board:{board_b}:open-new-tab"), Value::Click),
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Board(board_b.clone()), disposition: OpenDisposition::NewTab }]
    );

    // 2. Recents & templates & NewBoard.
    let fx = core.dispatch(Event::Ui(Panel::Library, format!("recent:{board_b}"), Value::Click), &state);
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Board(board_b.clone()), disposition: OpenDisposition::Default }]
    );
    let fx = core.dispatch(Event::Ui(Panel::Library, format!("recent:{board_b}:new-tab"), Value::Click), &state);
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Board(board_b.clone()), disposition: OpenDisposition::NewTab }]
    );

    let fx = core.dispatch(Event::Ui(Panel::Library, "library:template:demo".into(), Value::Click), &state);
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent {
            source: OpenSource::Template { title: "Untitled board".into(), template: "demo".into() },
            disposition: OpenDisposition::Default,
        }]
    );
    let fx = core.dispatch(Event::Ui(Panel::Library, "library:template:web:current".into(), Value::Click), &state);
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent {
            source: OpenSource::Template { title: "Untitled board".into(), template: "web".into() },
            disposition: OpenDisposition::CurrentTab,
        }]
    );

    let fx = core.dispatch(Event::Run(Action::NewBoard), &state);
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent {
            source: OpenSource::Template { title: "Untitled board".into(), template: String::new() },
            disposition: OpenDisposition::Default,
        }]
    );

    // 3. Board-file import & drop (Event::File and Event::DropResolved batch order + errors).
    let link = format!("https://miref.e18.us/b/{board_b}#t={}", TestDevice::new(2, "Peer", 200).node_id());
    let fx = core.dispatch(
        Event::File { purpose: "import".into(), name: "Board B.mir".into(), bytes: mir_bytes.clone() },
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent {
            source: OpenSource::BoardFile { name: "Board B.mir".into(), bytes: mir_bytes.clone() },
            disposition: OpenDisposition::Default,
        }]
    );
    let fx = core.dispatch(
        Event::File { purpose: "import-current".into(), name: "Board B.mir".into(), bytes: mir_bytes.clone() },
        &state,
    );
    assert_eq!(intents_of(&fx)[0].disposition, OpenDisposition::CurrentTab);

    let fx = core.dispatch(
        Event::File { purpose: "drop".into(), name: "dropped.pur".into(), bytes: vec![1, 2, 3] },
        &state,
    );
    // A board file dropped on an open board asks first; "New board" then emits the same intent.
    assert!(intents_of(&fx).is_empty());
    assert!(core.panel(ref_core::ui::Panel::ImportChoice).is_some());
    let fx = core.dispatch(
        Event::Ui(ref_core::ui::Panel::ImportChoice, "import-choice:board".into(), ref_core::ui::Value::Click),
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent {
            source: OpenSource::BoardFile { name: "dropped.pur".into(), bytes: vec![1, 2, 3] },
            disposition: OpenDisposition::Default,
        }]
    );

    let fx = core.dispatch(
        Event::DropResolved(ResolvedDrop {
            entries: vec![
                ResolvedEntry::Board(DropFile { name: "first.mir".into(), bytes: vec![1] }),
                ResolvedEntry::Board(DropFile { name: "second.pur".into(), bytes: vec![2] }),
            ],
            errors: vec!["bad file".into()],
            board: Some(board_a.clone()),
            ..Default::default()
        }),
        &state,
    );
    assert!(fx.iter().any(|e| matches!(e, Effect::Error(m) if m == "bad file")));
    assert!(intents_of(&fx).is_empty());
    let fx = core.dispatch(
        Event::Ui(ref_core::ui::Panel::ImportChoice, "import-choice:board".into(), ref_core::ui::Value::Click),
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![
            OpenIntent {
                source: OpenSource::BoardFile { name: "first.mir".into(), bytes: vec![1] },
                disposition: OpenDisposition::Default,
            },
            OpenIntent {
                source: OpenSource::BoardFile { name: "second.pur".into(), bytes: vec![2] },
                disposition: OpenDisposition::Default,
            },
        ]
    );

    // A mixed invitation + board-file batch keeps both navigation entries, in input order.
    let fx = core.dispatch(
        Event::DropResolved(ResolvedDrop {
            entries: vec![
                ResolvedEntry::BoardLink(link.clone()),
                ResolvedEntry::Board(DropFile { name: "second.pur".into(), bytes: vec![2] }),
            ],
            board: Some(board_a.clone()),
            ..Default::default()
        }),
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Link(link.clone()), disposition: OpenDisposition::Default }],
        "a mixed batch must not lose the invitation",
    );
    let fx = core.dispatch(
        Event::Ui(ref_core::ui::Panel::ImportChoice, "import-choice:board".into(), ref_core::ui::Value::Click),
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent {
            source: OpenSource::BoardFile { name: "second.pur".into(), bytes: vec![2] },
            disposition: OpenDisposition::Default,
        }]
    );

    // 4. Pasted board links (both Event::Paste and desktop clipboard Event::Drop).
    let fx = core.dispatch(Event::Paste(link.clone()), &state);
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Link(link.clone()), disposition: OpenDisposition::Default }]
    );

    let fx = core.dispatch(
        Event::Drop(DropPayload {
            items: vec![DropItem { urls: vec![link.clone()], text: Some(link.clone()), ..Default::default() }],
            from_paste: true,
            ..Default::default()
        }),
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Link(link.clone()), disposition: OpenDisposition::Default }]
    );

    // Source core stayed on Board A the entire time!
    assert_eq!(core.board_id(), Some(board_a.as_str()));

    // 5. Explicit `execute_open` on a chosen session executes each source without re-emitting OpenIntent.
    let (mut target, _) = make_core(store.clone(), Capabilities::all(), 2, dev.clone());
    let fx = target.execute_open(OpenSource::Board(board_b.clone()));
    assert!(intents_of(&fx).is_empty());
    assert!(fx.contains(&Effect::BoardChanged));
    assert_eq!(target.board_id(), Some(board_b.as_str()));

    let (mut tpl_session, _) = make_core(store.clone(), Capabilities::all(), 3, dev.clone());
    let fx = tpl_session.execute_open(OpenSource::Template { title: "Demo".into(), template: "demo".into() });
    assert!(intents_of(&fx).is_empty());
    assert!(fx.contains(&Effect::BoardChanged));
    assert_eq!(tpl_session.board().unwrap().title(), "Demo");
    assert!(!tpl_session.board().unwrap().items().is_empty(), "demo template should populate starter items");

    let grant = sync::make_grant_link(
        "remote-board",
        &TestDevice::new(10, "Peer", 200).node_id(),
        "lnk1",
        "sec1",
    );
    let (mut link_session, _) = make_core(MemStore::default(), Capabilities::all(), 5, dev.clone());
    let fx = link_session.execute_open(OpenSource::Link(grant));
    assert!(intents_of(&fx).is_empty());
    assert_eq!(link_session.board_id(), Some("remote-board"));
    assert!(
        fx.contains(&Effect::BoardChanged),
        "the chosen session enters the invitation flow: {fx:?}",
    );

    let (mut file_session, _) = make_core(MemStore::default(), Capabilities::all(), 4, dev);
    let fx = file_session.execute_open(OpenSource::BoardFile { name: "Board B.mir".into(), bytes: mir_bytes });
    assert!(intents_of(&fx).is_empty());
    assert!(fx.contains(&Effect::BoardChanged));
    assert_eq!(file_session.board().unwrap().title(), "Board B");
}

#[test]
fn caps_tabs_false_keeps_legacy_direct_dispatch_and_media_drops_stay_on_board() {
    let store = MemStore::default();
    let legacy_caps = Capabilities { tabs: false, ..Capabilities::all() };
    let dev = TestDevice::new(3, "TestMac", 100);
    let (mut core, _) = make_core(store.clone(), legacy_caps, 1, dev.clone());
    let _ = library::create(&mut core, "First", "");
    let first = core.board_id().unwrap().to_owned();
    let state = core.ui_state(false, false);

    // Template and library row execute directly when caps.tabs == false.
    let fx = core.dispatch(Event::Ui(Panel::Library, "library:template:demo".into(), Value::Click), &state);
    assert!(intents_of(&fx).is_empty());
    assert!(fx.contains(&Effect::BoardChanged));
    assert_eq!(core.board().unwrap().title(), "Demo board");

    let fx = core.dispatch(Event::Ui(Panel::Library, format!("board:{first}"), Value::Click), &state);
    assert!(intents_of(&fx).is_empty());
    assert_eq!(core.board_id(), Some(first.as_str()));

    // Ordinary media drops under caps.tabs == true stay on the board import path (no OpenIntent).
    let (mut tabbed, _) = make_core(MemStore::default(), Capabilities::all(), 2, dev.clone());
    let _ = library::create(&mut tabbed, "Media Board", "");
    let st = tabbed.ui_state(false, false);
    let fx = tabbed.dispatch(
        Event::File { purpose: "drop".into(), name: "ref.png".into(), bytes: tiny_png() },
        &st,
    );
    assert!(intents_of(&fx).is_empty(), "media drops must not emit OpenIntent: {fx:?}");
    assert_eq!(tabbed.board().unwrap().items().len(), 1);

    // A tabs-disabled `.mir` import still opens directly on the current session.
    let (mut src, _) = make_core(MemStore::default(), Capabilities::all(), 5, dev.clone());
    let _ = library::create(&mut src, "Legacy Import", "");
    let mir_bytes = export::save_board_file(&src)
        .into_iter()
        .find_map(|e| match e {
            Effect::SaveFile { bytes, .. } => Some(bytes),
            _ => None,
        })
        .expect("saved .mir");
    let before = core.board_id().unwrap().to_owned();
    let fx = core.dispatch(
        Event::File { purpose: "import".into(), name: "legacy.mir".into(), bytes: mir_bytes },
        &core.ui_state(false, false),
    );
    assert!(intents_of(&fx).is_empty(), "tabs-off imports must dispatch directly");
    assert!(fx.contains(&Effect::BoardChanged));
    assert_eq!(core.board().unwrap().title(), "Legacy Import");
    assert_ne!(core.board_id(), Some(before.as_str()));

    // A dropped MiRef board URL keeps the legacy URL/media classification on a single-board core:
    // it must never replace the open board (that is the tabs-only invitation route).
    let link = format!("https://miref.e18.us/b/legacy-board#t={}", TestDevice::new(14, "Peer", 200).node_id());
    let before = core.board_id().unwrap().to_owned();
    let fx = core.dispatch(
        Event::Drop(DropPayload {
            items: vec![DropItem { urls: vec![link.clone()], text: Some(link.clone()), ..Default::default() }],
            ..Default::default()
        }),
        &core.ui_state(false, false),
    );
    assert!(intents_of(&fx).is_empty(), "tabs-off URL drops must not emit an open intent");
    assert!(
        fx.iter().any(|e| matches!(e, Effect::Fetch { .. })),
        "a single-board URL drop keeps the legacy media/fetch classification: {fx:?}",
    );
    assert!(!fx.contains(&Effect::BoardChanged), "a URL drop must not replace the board: {fx:?}");
    assert_eq!(core.board_id(), Some(before.as_str()));

    // A pasted invitation keeps the legacy `ops::paste` link handling (no routed intent).
    let pasted = core.dispatch(Event::Paste(link), &core.ui_state(false, false));
    assert!(intents_of(&pasted).is_empty(), "tabs-off pastes must not emit an open intent");
}

#[test]
fn file_menu_and_lan_join_route_through_open_intent_with_a_board_active() {
    let store = MemStore::default();
    let dev = TestDevice::new(11, "TestMac", 100);
    let (mut core, now) = make_core(store.clone(), Capabilities::all(), 1, dev.clone());
    let _ = library::create(&mut core, "Board A", "");
    let board_a = core.board_id().unwrap().to_owned();
    let _ = library::save(&mut core);
    now.set(now.get() + 2_000);
    let _ = library::create(&mut core, "Board B", "");
    let board_b = core.board_id().unwrap().to_owned();
    let _ = library::save(&mut core);
    let _ = library::open(&mut core, &board_a);
    let state = core.ui_state(false, false);

    // File > Open recent: board B must not replace board A in the invoking session.
    let fx = core.dispatch(
        Event::Ui(Panel::MainMenu, format!("menu:recent:open:{board_b}"), Value::Click),
        &state,
    );
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent {
            source: OpenSource::Board(board_b.clone()),
            disposition: OpenDisposition::Default,
        }],
    );
    assert!(fx.contains(&Effect::View), "the menu closes and repaints");
    assert_eq!(core.board_id(), Some(board_a.as_str()));

    // File > Templates: a starter template is routed, not created in the invoking session.
    let fx = core.dispatch(Event::Ui(Panel::MainMenu, "menu:tpl:web".into(), Value::Click), &state);
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent {
            source: OpenSource::Template { title: "Web Direction".into(), template: "web".into() },
            disposition: OpenDisposition::Default,
        }],
    );
    assert_eq!(core.board_id(), Some(board_a.as_str()));

    // Join a board: a submitted pasted link is routed, so the invoking session stays put.
    core.dispatch(Event::Run(Action::LanSync), &state);
    assert!(core.panel(Panel::Lan).is_some());
    let link = sync::make_grant_link(
        "remote-board",
        &TestDevice::new(12, "Peer", 200).node_id(),
        "lnk1",
        "sec1",
    );
    core.dispatch(
        Event::Ui(Panel::Lan, "lan:join-link".into(), Value::Text(link.clone())),
        &core.ui_state(false, false),
    );
    let fx = core.dispatch(Event::Ui(Panel::Lan, "lan:join".into(), Value::Click), &core.ui_state(false, false));
    assert_eq!(
        intents_of(&fx),
        vec![OpenIntent { source: OpenSource::Link(link), disposition: OpenDisposition::Default }],
    );
    assert_eq!(core.board_id(), Some(board_a.as_str()), "the invoking session must not be replaced");
    assert!(core.panel(Panel::Lan).is_none(), "the Join dialog closes once the link is handed on");
    assert!(core.panel(Panel::Share).is_none(), "no session may enter the invitation flow before routing");
    assert!(!fx.contains(&Effect::BoardChanged));
}

#[test]
fn locked_item_above_an_unlocked_one_starts_a_copy_instead_of_moving_the_item_below() {
    let store = MemStore::default();
    let dev = TestDevice::new(15, "TestMac", 100);
    let (mut core, _) = make_core(store, Capabilities::all(), 1, dev);
    let _ = library::create(&mut core, "Overlap", "");
    let unlocked = make_node(Tool::Note, "u2", 100., 100., 160., 120., 1., false);
    let mut locked = make_node(Tool::Rectangle, "l2", 140., 120., 160., 120., 3., true);
    locked.kind = Kind::Image;
    let _ = core.dispatch(
        Event::Open(ref_core::doc::Board::from_items("Overlap", vec![unlocked.clone(), locked], 1).unwrap()),
        &Default::default(),
    );
    let _ = library::save(&mut core);
    let st = core.ui_state(false, false);

    // The overlap point is inside both items; the locked image sits on top.
    let start = core.camera().to_screen([200., 180.]);
    let down = core.dispatch(Event::PointerDown(pointer(start, 1)), &st);
    assert!(down.contains(&Effect::Selection), "{down:?}");
    assert_eq!(core.selection(), &["l2"], "the locked item on top must win the hit test");
    assert_eq!(core.active_item_drag().map(|d| d.copy_only), Some(true));

    let end = [start[0] + 50., start[1] + 30.];
    let moved = core.dispatch(Event::PointerMove(pointer(end, 1)), &st);
    assert!(!moved.iter().any(|e| matches!(e, Effect::Items { .. })), "{moved:?}");
    core.dispatch(Event::PointerUp(pointer(end, 1)), &st);
    let note = core.board().unwrap().get("u2").unwrap();
    assert_eq!((note.x, note.y), (100., 100.), "the note under the locked image must not move");
    assert!(!core.board().unwrap().can_undo(), "a copy drag never commits");

    // Legacy (single-board) capabilities skip the locked item and move the unlocked one, as before.
    core.set_capabilities(Capabilities { tabs: false, ..Capabilities::all() });
    let st = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pointer(start, 1)), &st);
    assert_eq!(core.selection(), &["u2"]);
    assert_eq!(core.active_item_drag().map(|d| d.copy_only), Some(false));
    core.dispatch(Event::PointerCancel, &st);
}

#[test]
fn home_omits_duplicate_titlebar_chrome_under_caps_tabs_and_exposes_tab_dispositions() {
    let store = MemStore::default();
    let dev = TestDevice::new(4, "TestMac", 100);
    let (mut core, _) = make_core(store.clone(), Capabilities::all(), 1, dev.clone());

    // Empty Home with caps.tabs == true: no library:top / library:brand, keeps user controls.
    assert!(!panels::library::shows_window_titlebar(&core));
    let empty_tree = core.panel(Panel::Library).unwrap();
    assert!(empty_tree.find("library:top").is_none());
    assert!(empty_tree.find("library:brand").is_none());
    assert!(empty_tree.find("library:user").is_some());
    assert!(empty_tree.find("library:settings").is_some());
    assert!(empty_tree.find("library:account").is_some());

    // Empty Home with caps.tabs == false: keeps library:top and library:brand.
    core.set_capabilities(Capabilities { tabs: false, ..Capabilities::all() });
    assert!(panels::library::shows_window_titlebar(&core));
    let legacy_empty = core.panel(Panel::Library).unwrap();
    assert!(legacy_empty.find("library:top").is_some());
    assert!(legacy_empty.find("library:brand").is_some());

    // Populated Home with caps.tabs == true vs false.
    core.set_capabilities(Capabilities::all());
    let _ = library::create(&mut core, "Board One", "");
    let id = core.board_id().unwrap().to_owned();
    let (mut home, _) = make_core(store, Capabilities::all(), 2, dev);
    let tree = home.panel(Panel::Library).unwrap();
    assert!(tree.find("library:top").is_none());
    assert!(tree.find("library:brand").is_none());
    assert!(tree.find("library:user").is_some());
    assert!(tree.find(&format!("board:{id}:open-current")).is_some());
    assert!(tree.find(&format!("board:{id}:open-new-tab")).is_some());

    home.set_capabilities(Capabilities { tabs: false, ..Capabilities::all() });
    let legacy_tree = home.panel(Panel::Library).unwrap();
    assert!(legacy_tree.find("library:top").is_some());
    assert!(legacy_tree.find(&format!("board:{id}:open")).is_some());
    assert!(legacy_tree.find(&format!("board:{id}:open-new-tab")).is_none());

    // Board mutation target helper for desktop owner routing.
    assert_eq!(panels::library::board_mutation_target(&format!("board:{id}:rename")), Some(id.as_str()));
    assert_eq!(panels::library::board_mutation_target(&format!("board:{id}:delete")), Some(id.as_str()));
    assert_eq!(panels::library::board_mutation_target(&format!("board:{id}:clean-media")), Some(id.as_str()));
    assert_eq!(panels::library::board_mutation_target(&format!("board:{id}:open")), None);
    assert_eq!(panels::library::board_mutation_target("board:../evil:delete"), None);
}

#[test]
fn drag_copy_only_arms_for_viewer_and_locked_items_preserving_pan_and_unlocked_moves() {
    let store = MemStore::default();
    let owner_dev = TestDevice::new(5, "OwnerMac", 101);
    let (mut core, _) = make_core(store.clone(), Capabilities::all(), 1, owner_dev);
    let _ = library::create(&mut core, "Drag Board", "");
    let board_id = core.board_id().unwrap().to_owned();

    let unlocked = make_node(Tool::Rectangle, "u1", 100., 100., 120., 80., 1., false);
    let mut locked = make_node(Tool::Rectangle, "l1", 400., 100., 120., 80., 2., true);
    locked.kind = Kind::Image;
    let locked_frame = make_node(Tool::Frame, "f1", 700., 100., 200., 160., 0., true);
    let _ = core.dispatch(
        Event::Open(ref_core::doc::Board::from_items("Drag Board", vec![unlocked, locked, locked_frame], 1).unwrap()),
        &Default::default(),
    );
    let _ = library::save(&mut core);
    let st = core.ui_state(false, false);

    // 1. Editable board: dragging an unlocked item uses State::Move (copy_only: false) and commits.
    let u_start = core.camera().to_screen([160., 140.]);
    let u_end = core.camera().to_screen([210., 170.]);
    core.dispatch(Event::PointerDown(pointer(u_start, 1)), &st);
    assert_eq!(core.active_item_drag().map(|d| d.copy_only), Some(false));
    let move_fx = core.dispatch(Event::PointerMove(pointer(u_end, 1)), &st);
    assert!(move_fx.iter().any(|e| matches!(e, Effect::Items { .. })));
    assert_eq!(core.active_item_drag().map(|d| d.past_slop), Some(true));
    core.dispatch(Event::PointerUp(pointer(u_end, 1)), &st);
    let moved_u = core.board().unwrap().get("u1").unwrap();
    assert!((moved_u.x - 150.).abs() < 1e-6 && (moved_u.y - 130.).abs() < 1e-6);

    // 2. Editable board: dragging a locked item arms State::DragCopyOnly (non-mutating, zero Preview/Commit).
    let l_start = core.camera().to_screen([460., 140.]);
    let l_end = core.camera().to_screen([520., 190.]);
    let down_fx = core.dispatch(Event::PointerDown(pointer(l_start, 1)), &st);
    assert!(down_fx.contains(&Effect::Selection));
    assert_eq!(core.selection(), &["l1"]);
    assert_eq!(core.active_item_drag().map(|d| (d.copy_only, d.past_slop)), Some((true, false)));
    let move_fx = core.dispatch(Event::PointerMove(pointer(l_end, 1)), &st);
    assert!(!move_fx.iter().any(|e| matches!(e, Effect::Items { .. })), "{move_fx:?}");
    assert!(!core.working());
    assert_eq!(core.active_item_drag().map(|d| (d.copy_only, d.past_slop)), Some((true, true)));
    let up_fx = core.dispatch(Event::PointerUp(pointer(l_end, 1)), &st);
    assert!(!up_fx.iter().any(|e| matches!(e, Effect::Items { .. })), "{up_fx:?}");
    assert!(core.active_item_drag().is_none());
    let still_l = core.board().unwrap().get("l1").unwrap();
    assert_eq!((still_l.x, still_l.y), (400., 100.));

    // 3. Editable board: empty interior of a locked Frame does NOT arm DragCopyOnly (starts Marquee).
    let f_interior = core.camera().to_screen([800., 180.]);
    core.dispatch(Event::PointerDown(pointer(f_interior, 1)), &st);
    assert!(core.active_item_drag().is_none());
    core.dispatch(Event::PointerCancel, &st);

    // 4. Read-only board (foreign-locked desktop board with caps.tabs == true, copy permitted):
    //    - dragging a selectable item arms DragCopyOnly (non-mutating);
    //    - dragging empty canvas pans the camera;
    //    - double-clicking an image still opens slideshow.
    let other_dev = TestDevice::new(6, "OtherMac", 202);
    let (mut ro, _) = make_core(store.clone(), Capabilities::all(), 2, other_dev);
    let _ = library::open(&mut ro, &board_id);
    assert!(sync::read_only(&ro), "foreign-locked board must be read_only");
    assert!(ro.board_visible());

    let ro_st = ro.ui_state(false, false);
    let item_pt = ro.camera().to_screen([460., 140.]);
    let item_drag = ro.camera().to_screen([500., 170.]);
    let cam_before = ro.camera();
    ro.dispatch(Event::PointerDown(pointer(item_pt, 1)), &ro_st);
    assert_eq!(ro.selection(), &["l1"]);
    assert_eq!(ro.active_item_drag().map(|d| d.copy_only), Some(true));
    let ro_move = ro.dispatch(Event::PointerMove(pointer(item_drag, 1)), &ro_st);
    assert!(!ro_move.iter().any(|e| matches!(e, Effect::Items { .. })));
    assert_eq!(ro.camera(), cam_before, "dragging an item in DragCopyOnly must not pan");
    assert_eq!(ro.active_item_drag().map(|d| d.past_slop), Some(true));
    let ro_up = ro.dispatch(Event::PointerUp(pointer(item_drag, 1)), &ro_st);
    assert!(!ro_up.iter().any(|e| matches!(e, Effect::Items { .. })));

    // Empty-space drag on read-only board still pans the camera!
    let empty_a = ro.camera().to_screen([10., 10.]);
    let empty_b = [empty_a[0] + 60., empty_a[1] + 40.];
    ro.dispatch(Event::PointerDown(pointer(empty_a, 1)), &ro_st);
    assert!(ro.active_item_drag().is_none());
    ro.dispatch(Event::PointerMove(pointer(empty_b, 1)), &ro_st);
    assert_ne!(ro.camera(), cam_before, "empty-space viewer drag must still pan");
    ro.dispatch(Event::PointerUp(pointer(empty_b, 1)), &ro_st);

    // Double-click on an image on read-only board still opens slideshow.
    let img_pt = ro.camera().to_screen([460., 140.]);
    ro.dispatch(Event::PointerDown(pointer(img_pt, 2)), &ro_st);
    assert!(ro.modes().slideshow.is_some());
    ro.dispatch(Event::Run(Action::Slideshow), &ro_st);

    // 5. Web viewer (caps.tabs == false, caps.edit == false): dragging ON an item still pans.
    ro.set_capabilities(Capabilities::viewer());
    let cam_web = ro.camera();
    let web_pt = ro.camera().to_screen([460., 140.]);
    ro.dispatch(Event::PointerDown(pointer(web_pt, 1)), &ro.ui_state(false, false));
    assert!(ro.active_item_drag().is_none());
    ro.dispatch(Event::PointerMove(pointer([web_pt[0] + 40., web_pt[1]], 1)), &ro.ui_state(false, false));
    assert_ne!(ro.camera(), cam_web, "web viewer dragging on an item must keep panning");
}

#[test]
fn wiring_notes_session_id_settings_merge_and_board_scoped_sync_views() {
    // 1. sync::open_link without local doc preserves session_id via reset_state_keeping_session.
    let store = MemStore::default();
    let dev = TestDevice::new(7, "TestMac", 100);
    let (mut core, _) = make_core(store.clone(), Capabilities::all(), 1, dev.clone());
    core.set_session_id(77);
    assert_eq!(core.session_id(), 77);
    let _ = sync::open_link(
        &mut core,
        &sync::make_grant_link("remote-board", &TestDevice::new(8, "Peer", 200).node_id(), "lnk1", "sec1"),
    );
    assert_eq!(core.session_id(), 77, "open_link must preserve session_id");

    // 2. Settings writes merge sibling tab changes (save_key writes only the changed key).
    let (mut tab_a, _) = make_core(store.clone(), Capabilities::all(), 2, dev.clone());
    let (mut tab_b, _) = make_core(store.clone(), Capabilities::all(), 3, dev);
    tab_a.dispatch(Event::Set("theme".into(), settings::Value::Text("light".into())), &Default::default());
    tab_b.dispatch(
        Event::Set("accentColor".into(), settings::Value::Text("#ff5500".into())),
        &Default::default(),
    );
    let stored = settings::Settings::from_json(&String::from_utf8(store.read("settings.json").unwrap()).unwrap());
    assert_eq!(stored.get("theme"), Some(&settings::Value::Text("light".into())));
    assert_eq!(stored.get("accentColor"), Some(&settings::Value::Text("#ff5500".into())));

    // 3. panels::share, panels::lan, and access::create_link use per-board ticket_for / board_error.
    let owner_store = MemStore::default();
    let owner_dev = TestDevice::new(9, "OwnerMac", 300);
    let owner_node = owner_dev.node_id();
    let (mut owner, _) = make_core(owner_store.clone(), Capabilities::all(), 4, owner_dev.clone());
    owner.dispatch(
        Event::Auth(auth::In::Status {
            user: Some(auth::User {
                sub: "sub-owner".into(),
                name: "Owner".into(),
                email: "owner@example.com".into(),
                picture: String::new(),
            }),
            client_id: "test-client".into(),
        }),
        &Default::default(),
    );
    let _ = library::create(&mut owner, "LAN Board", "");
    let lan_id = owner.board_id().unwrap().to_owned();
    owner.dispatch(
        Event::Set("syncConnection".into(), settings::Value::Text("lan".into())),
        &Default::default(),
    );
    seed_owner_access(&owner_store, &owner_dev, &lan_id);
    let _ = sync::host(&mut owner, &lan_id);
    // Construct a hex-encoded postcard EndpointAddr ticket with an embedded relay URL.
    let mut ticket_hex = owner_node.clone();
    let relay_url = "https://relay.example:8443/";
    ticket_hex.push_str(&format!("{:02x}{:02x}{:02x}", 1u8, 0u8, relay_url.len() as u8));
    for b in relay_url.as_bytes() {
        ticket_hex.push_str(&format!("{b:02x}"));
    }
    assert!(sync::peer_ticket_relay(&ticket_hex).is_some(), "test ticket should carry a relay URL");
    let _ = sync::on_net(
        &mut owner,
        net::In::Started {
            board: lan_id.clone(),
            node: owner_node.clone(),
            ticket: ticket_hex,
        },
    );
    let _ = sync::on_net(
        &mut owner,
        net::In::BoardError { board: "other-board".into(), message: "Relay down".into() },
    );
    let state = owner.ui_state(false, false);
    owner.dispatch(Event::Run(Action::LanSync), &state);
    let lan_tree = owner.panel(Panel::Lan).unwrap();
    assert!(lan_tree.find("lan:net-error").is_none(), "other board's error must not leak into LAN dialog");

    owner.dispatch(Event::Run(Action::Share), &owner.ui_state(false, false));
    let share_tree = owner.panel(Panel::Share).unwrap();
    assert!(share_tree.find("share:try-again").is_none(), "other board's error must not leak into Share");
    let mut share = |id: &str, value| owner.dispatch(Event::Ui(Panel::Share, id.into(), value), &Default::default());
    share("share:links:role", Value::Text("viewer".into()));
    let link_val = share("share:copy", Value::Click)
        .into_iter()
        .find_map(|e| if let Effect::Copy(link) = e { Some(link) } else { None })
        .expect("the local link is copied");
    let parsed_share = sync::parse_board_link(&link_val).expect("parse share link");
    assert_eq!(parsed_share.peer.as_deref(), Some(owner_node.as_str()), "LAN-only share link must strip relay URL: {link_val}");

    let guest_link = access::create_link(&mut owner, &lan_id, access::Role::Viewer, false)
        .unwrap()
        .into_iter()
        .find_map(|e| match e {
            Effect::Copy(u) => Some(u),
            _ => None,
        })
        .expect("guest link");
    let parsed_guest = sync::parse_board_link(&guest_link).expect("parse guest link");
    assert_eq!(parsed_guest.peer.as_deref(), Some(owner_node.as_str()), "guest link must strip relay URL on LAN-only board: {guest_link}");
}
