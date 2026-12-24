use ref_core::action::{self, Action};
use ref_core::keys;
use ref_core::tool::Tool;
use ref_core::ui::{Node, Panel, Value, Widget};
use ref_core::{Capabilities, Core, Device, Effect, Event, Platform, Store, fixtures, library};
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
    fn list(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let mut names = std::collections::BTreeSet::new();
        for key in self.0.borrow().keys() {
            if let Some(rest) = key.strip_prefix(&prefix) {
                if let Some(head) = rest.split('/').next() {
                    if !head.is_empty() {
                        names.insert(head.to_owned());
                    }
                }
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

struct FixedDevice;

impl Device for FixedDevice {
    fn now_ms(&self) -> u64 {
        1_700_000_000_000
    }
    fn node_id(&self) -> String {
        "00112233445566778899aabbccddeeff".into()
    }
    fn sign(&self, bytes: &[u8]) -> String {
        let h1 = blake3::hash(bytes).to_hex().to_string();
        format!("{h1}{h1}")
    }
    fn machine_name(&self) -> String {
        "FixtureMac".into()
    }
    fn default_library_dir(&self) -> String {
        "/tmp/miref-fixture".into()
    }
}

const ALL_PANELS: [Panel; 30] = [
    Panel::MainMenu,
    Panel::Settings,
    Panel::Selection,
    Panel::Library,
    Panel::Versions,
    Panel::Share,
    Panel::Lan,
    Panel::Gallery,
    Panel::TopBar,
    Panel::Dock,
    Panel::Camera,
    Panel::Minimap,
    Panel::Pages,
    Panel::ContextMenu,
    Panel::Shortcuts,
    Panel::About,
    Panel::Toasts,
    Panel::ImportMedia,
    Panel::ImportProgress,
    Panel::ImportChoice,
    Panel::Properties,
    Panel::Layers,
    Panel::Comments,
    Panel::ItemComments,
    Panel::Table,
    Panel::Overlay,
    Panel::Slideshow,
    Panel::Player,
    Panel::Empty,
    Panel::Palette,
];

/// Blake3 hashes of `format!("{:?}", core.panel(panel))` under `Capabilities::all()`: the baseline the
/// default desktop panel trees must keep. Refresh deliberately when chrome changes (the tabs File/View
/// commands refreshed `menu_file`, `menu_view` and the File submenu anchors; v2-contracts refreshed the Object/Help
/// menus, File ▸ Export, the Object submenus and the context menus; v2-glue refreshed Settings (seven PureRef pages),
/// shortcuts (mouse record buttons), Slideshow (order + fade) and Layers (hierarchy tree); it-fix refreshed
/// Gallery (`Grid::max_rows`), Dock (shortcut labels), MainMenu + submenus (Organize split, cluster shortcuts,
/// Save As), ContextMenu (Organize/Export submenus, multi-select hit box), Shortcuts (cluster keys, SelectMode
/// moved to Tools) and Share (redesign)).
const BASELINE_HASHES: &[(&str, &str)] = &[
    ("board_default::MainMenu", "e84e1d49b2b333c490ed604756d7ee4b1b644e3e08348c6e01277af428e08255"),
    ("board_default::Settings", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Selection", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Library", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Versions", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Share", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Lan", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Gallery", "bcb488c6504e5d4583cb851053c3c9c90b21686e48ebfb7a36fb2f351002ad60"),
    ("board_default::TopBar", "da79c7f7af50548448ef01da0a89e5a5bb9e68f84b3c9c28bdcb1720cfb73522"),
    ("board_default::Dock", "d7109fb0f3c830ecf504f051669c1108807b917fc48284db72e595cead186c35"),
    ("board_default::Camera", "30ae8ba7456c3b5d87863911242c4380d3afb1e20350c99c365814e6468a696b"),
    ("board_default::Minimap", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Pages", "22b23c5e93cfcb9434339038af227f1eb898c3cee588ba3ff418293d372b37b5"),
    ("board_default::ContextMenu", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Shortcuts", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::About", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Toasts", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::ImportMedia", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::ImportProgress", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::ImportChoice", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Properties", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Layers", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Comments", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::ItemComments", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Table", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Overlay", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Slideshow", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Player", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Empty", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("board_default::Palette", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("menu_file::MainMenu", "183758788284bad0661f8fe7576cafcb37cc36eb9ccee262217a5245e830abd2"),
    ("menu_file::TopBar", "02e6f4971bf4c642af33c9a79a810082a6401d5a01dfd5dc327bca398b806e2d"),
    ("menu_edit::MainMenu", "cd9365518cbc18c916466639d889d2aaee2d7267fcabaa81dbf6ab5b2b7a8088"),
    ("menu_edit::TopBar", "02e6f4971bf4c642af33c9a79a810082a6401d5a01dfd5dc327bca398b806e2d"),
    ("menu_insert::MainMenu", "074f26107e2c6c7802aa5e652ddf2c5a5518764e93c0b0ffa918dba11c85e8b0"),
    ("menu_insert::TopBar", "02e6f4971bf4c642af33c9a79a810082a6401d5a01dfd5dc327bca398b806e2d"),
    ("menu_object::MainMenu", "afef3990bbe141e0be871752c415c3ab03fc56ecd7092677505c8d421da61d41"),
    ("menu_object::TopBar", "02e6f4971bf4c642af33c9a79a810082a6401d5a01dfd5dc327bca398b806e2d"),
    ("menu_view::MainMenu", "3256c5c44a8e77242b83a56014f18b14b61a37f1d665da63777f5ce41d90ecbb"),
    ("menu_view::TopBar", "02e6f4971bf4c642af33c9a79a810082a6401d5a01dfd5dc327bca398b806e2d"),
    ("menu_help::MainMenu", "fde3d315b1af3fb314e8841e6c35ea5038c3c19d355e7fcba098a16427aef716"),
    ("menu_help::TopBar", "02e6f4971bf4c642af33c9a79a810082a6401d5a01dfd5dc327bca398b806e2d"),
    ("submenu_file_recent::MainMenu", "a1dc64031ee73e2d05a85fef761a3ccebf3606240f59c4911f69be3e4429c678"),
    ("submenu_file_templates::MainMenu", "61d8ed08c75209167de604258741c426fc7be4cd4ba179188cee918189180bb5"),
    ("submenu_file_export::MainMenu", "5aa8e164581adae745c865395ee35c0af950e5db730882f5595aef8c3ca16d83"),
    ("submenu_object_arrange::MainMenu", "5173952408459b28497bcadcac7b608f81963fce3c85b98d317edd346d568f5e"),
    ("submenu_object_align::MainMenu", "1612ba6f0ff368be08d128a81608c292b25440eb4c8f490c195c488014c7acc5"),
    ("submenu_object_equal::MainMenu", "03a39f208457aaf8f0b6bc33ce6ce85e318e09706124a7dd65086b9bca774e84"),
    ("submenu_object_layout::MainMenu", "64e67fc3d6eb1838502912b1d09db2e32868bcda225a0ff61015335dc811de24"),
    ("submenu_object_image::MainMenu", "cfb9d7b9783bf4744736351c05969deccc4cbca1ab313449c3544c14e6b30e32"),
    ("submenu_view_filter::MainMenu", "91648c67fc7e530ec267b6668b0a36c6fed7d2019c3dc79c2c3bab494a201e84"),
    ("ctx_canvas::ContextMenu", "be84f4b17e7ff10cf6cf349291c0613731ea8a24070890903ee2f90315a0c61d"),
    ("ctx_item_single::ContextMenu", "090e05ed75ea8764ee907924ba35aa5e7de886fec23d959674f4ba4a857f4914"),
    ("ctx_item_single::Selection", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("ctx_item_multi::ContextMenu", "2b2e1b553936cf8925986665256f6f886f92462554759e4c1a78141bb7a98b3b"),
    ("ctx_item_multi::Selection", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("empty_board::Empty", "430ed1a56d5da796758e0b2a8bcf75ee850be5d181d3f8fedfd6b6a0f13eec20"),
    ("empty_board::TopBar", "41811ec2882b90da9d14c0d2e46616c6a28fe76fe9386b69b1e618ff3b4b803b"),
    ("empty_board::Dock", "d9a6a4c55572fdfd2f70c0cdc4326b3641226a6328a63f87a52f528f278452da"),
    ("empty_board::Camera", "914f3bcde7b3897a9c1f87730ca2e0901825fe39e04ad9fd7f23d9f610ee5ce5"),
    ("empty_board_drag::Empty", "25e808ba2b54671ae2211e4c0b570c5c139ced8e58babe1f12c02cee57562eb3"),
    ("guest_waiting::TopBar", "590676e3e2a72af379eb11254cdcf99d8758f3637e52d2cbe9f22967469d1fab"),
    ("guest_waiting::Share", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("guest_waiting::Toasts", "0b89d9ad764a77d6448ed884ced6ede86d7471acb098518e548d3676bed4b3a7"),
    ("dialog_settings::Settings", "a938696a61eb52b312ace9f411aa002f9af13db1a43f9576d1c02d10ac978b05"),
    ("dialog_shortcuts::Shortcuts", "9617dd73654b8798deeacc78034bc9ff4401e0645d7f2f5e17a81cfb3feae82e"),
    ("dialog_about::About", "f63a76e1978ee284bf7b26894b507ed7f3d1bd1fe06fd97b0afb0e77ec8e6616"),
    ("dialog_about::Toasts", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("dialog_share::Share", "a8fe17a29e3d7a9b61aab6c35b86a94445ebe4e2010343153b1ba752778c50de"),
    ("dialog_lan::Lan", "52eea176ef2c66015b9c0f313a562bdfe59dd0e23290ef09eadfefd4ca2d38ae"),
    ("mode_slideshow::Slideshow", "800431109355984eca9a67de23dfeb956695d4ba46773a5b0271b8c362eb2218"),
    ("mode_slideshow::TopBar", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("mode_overlay::Overlay", "59194fb2f509650c3f6b6b9b7c29e243ee95c92b697a8caec92a399013307ce9"),
    ("mode_overlay::TopBar", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("mode_focus::Overlay", "cb47beecfdfc6e9399bbd6e39366e0747b8ea078f218d116be915655f97c5e21"),
    ("mode_focus::TopBar", "b52807536902cabbf84f99e4fa2f8713fb4ef77e739f06367ee0d486e3222faa"),
    ("panel_properties::Properties", "284c9d6e9e58ee2163bf802bd4524923de22210b421f9d0e9a13532b6cccce00"),
    ("panel_layers::Layers", "36ce0e6364cff2802130f9d60755e808341607bf9522ae793e7d5bc5ec4ab95d"),
    ("panel_comments::Comments", "6483b5554abd52828f2fa1a57330385fa47b99bd1ada3395851dd37bd04bc3d9"),
];

fn make_core() -> Core {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_platform(Platform::Mac);
    core.set_device(Box::new(FixedDevice));
    core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
    core
}

fn make_board_core() -> Core {
    let mut core = make_core();
    fixtures::open_board(&mut core);
    fixtures::demo_camera(&mut core);
    fixtures::peers(&mut core, &[]);
    core
}

fn collect_ids(node: &Node, out: &mut Vec<String>) {
    out.push(node.id.clone());
    for child in &node.children {
        collect_ids(child, out);
    }
    if let Widget::Popover { trigger, .. } = &node.widget {
        collect_ids(trigger, out);
    }
}

fn all_ids(node: &Node) -> Vec<String> {
    let mut out = Vec::new();
    collect_ids(node, &mut out);
    out
}

fn assert_clean_dividers(menu: &Node) {
    assert!(!matches!(menu.children.first().map(|n| &n.widget), Some(Widget::Divider)), "leading divider in {}", menu.id);
    assert!(!matches!(menu.children.last().map(|n| &n.widget), Some(Widget::Divider)), "trailing divider in {}", menu.id);
    for pair in menu.children.windows(2) {
        assert!(
            !(matches!(pair[0].widget, Widget::Divider) && matches!(pair[1].widget, Widget::Divider)),
            "adjacent dividers in {}: {} / {}",
            menu.id,
            pair[0].id,
            pair[1].id,
        );
    }
}

fn collect_fixture_snapshots() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut record = |label: &str, core: &Core, panels: &[Panel]| {
        for &panel in panels {
            let dbg = format!("{:?}", core.panel(panel));
            let hash = blake3::hash(dbg.as_bytes()).to_hex().to_string();
            out.push((format!("{label}::{panel:?}"), hash));
        }
    };

    let core = make_board_core();
    record("board_default", &core, &ALL_PANELS);

    for cat in ["file", "edit", "insert", "object", "view", "help"] {
        let mut core = make_board_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::MainMenu, format!("menu:top:{cat}"), Value::Click), &state);
        record(&format!("menu_{cat}"), &core, &[Panel::MainMenu, Panel::TopBar]);
    }

    for (cat, sub) in [
        ("file", "recent"),
        ("file", "templates"),
        ("file", "export"),
        ("object", "arrange"),
        ("object", "align"),
        ("object", "equal"),
        ("object", "layout"),
        ("object", "image"),
        ("view", "filter"),
    ] {
        let mut core = make_board_core();
        fixtures::select_named(&mut core, &[fixtures::HERO]);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::MainMenu, format!("menu:top:{cat}"), Value::Click), &state);
        core.dispatch(Event::Ui(Panel::MainMenu, format!("menu:sub:{cat}:{sub}"), Value::Click), &state);
        record(&format!("submenu_{cat}_{sub}"), &core, &[Panel::MainMenu]);
    }

    {
        let mut core = make_board_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:10,10".into(), Value::Click), &state);
        record("ctx_canvas", &core, &[Panel::ContextMenu]);
    }
    {
        let mut core = make_board_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:600,300".into(), Value::Click), &state);
        record("ctx_item_single", &core, &[Panel::ContextMenu, Panel::Selection]);
    }
    {
        let mut core = make_board_core();
        fixtures::select_named(&mut core, &[fixtures::ART[0].0, fixtures::ART[1].0]);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:120,350".into(), Value::Click), &state);
        record("ctx_item_multi", &core, &[Panel::ContextMenu, Panel::Selection]);
    }

    {
        let mut core = make_core();
        library::create(&mut core, "Empty", "");
        record("empty_board", &core, &[Panel::Empty, Panel::TopBar, Panel::Dock, Panel::Camera]);
        core.dispatch(Event::DragFiles(true), &Default::default());
        record("empty_board_drag", &core, &[Panel::Empty]);
    }

    {
        let mut core = make_board_core();
        fixtures::share_guest_waiting(&mut core);
        record("guest_waiting", &core, &[Panel::TopBar, Panel::Share, Panel::Toasts]);
    }

    {
        let mut core = make_board_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::OpenSettings), &state);
        record("dialog_settings", &core, &[Panel::Settings]);
    }
    {
        let mut core = make_board_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::OpenShortcuts), &state);
        record("dialog_shortcuts", &core, &[Panel::Shortcuts]);
    }
    {
        let mut core = make_board_core();
        fixtures::about_update(&mut core);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::OpenAbout), &state);
        record("dialog_about", &core, &[Panel::About, Panel::Toasts]);
    }
    {
        let mut core = make_board_core();
        fixtures::share_owner(&mut core);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Share), &state);
        record("dialog_share", &core, &[Panel::Share]);
    }
    {
        let mut core = make_board_core();
        fixtures::lan_session(&mut core);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::LanSync), &state);
        record("dialog_lan", &core, &[Panel::Lan]);
    }
    {
        let mut core = make_board_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Slideshow), &state);
        record("mode_slideshow", &core, &[Panel::Slideshow, Panel::TopBar]);
    }
    {
        let mut core = make_board_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::OverlayMode), &state);
        record("mode_overlay", &core, &[Panel::Overlay, Panel::TopBar]);
    }
    {
        let mut core = make_board_core();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::FocusMode), &state);
        record("mode_focus", &core, &[Panel::Overlay, Panel::TopBar]);
    }
    {
        let mut core = make_board_core();
        fixtures::select_named(&mut core, &[fixtures::HERO]);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::OpenProperties), &state);
        record("panel_properties", &core, &[Panel::Properties]);
        core.dispatch(Event::Run(Action::ToggleLayers), &state);
        record("panel_layers", &core, &[Panel::Layers]);
        fixtures::board_comments(&mut core);
        core.dispatch(Event::Run(Action::BoardComments), &state);
        record("panel_comments", &core, &[Panel::Comments]);
    }

    out
}

#[test]
fn default_capabilities_match_the_fixture_panel_tree_baseline() {
    let caps = Capabilities::default();
    assert_eq!(caps, Capabilities::all());
    assert!(
        caps.library
            && caps.import
            && caps.export
            && caps.updates
            && caps.lan
            && caps.windows
            && caps.share_manage
            && caps.edit
    );

    let actual = collect_fixture_snapshots();
    assert_eq!(actual.len(), BASELINE_HASHES.len());
    let mut mismatches = Vec::new();
    for ((label, actual_hash), &(expected_label, expected_hash)) in
        actual.iter().zip(BASELINE_HASHES.iter())
    {
        assert_eq!(label, expected_label);
        if actual_hash != expected_hash {
            mismatches.push((label, actual_hash));
        }
    }
    assert!(mismatches.is_empty(), "panel trees changed: {mismatches:?}");
}

#[test]
fn viewer_main_menu_and_topbar_omit_missing_capabilities_and_keep_viewer_controls() {
    let viewer = Capabilities::viewer();
    assert!(
        !viewer.library
            && !viewer.import
            && !viewer.export
            && !viewer.updates
            && !viewer.lan
            && !viewer.windows
            && !viewer.share_manage
            && !viewer.edit
    );

    let mut core = make_board_core();
    core.set_capabilities(viewer);
    assert_eq!(core.capabilities(), viewer);

    // Top bar: no library, share management, versions, overlay, comments, layers, or save label;
    // still has brand, slideshow, disabled title, peers, and focus mode (no main menu on web).
    let topbar = core.panel(Panel::TopBar).expect("topbar present");
    let topbar_ids = all_ids(&topbar);
    for forbidden in [
        "topbar:boards",
        "topbar:share",
        "topbar:share:live",
        "topbar:versions",
        "topbar:overlay",
        "topbar:comments",
        "topbar:comments:unread",
        "topbar:layers",
        "topbar:save",
        "topbar:retry-save",
        "topbar:menu",
    ] {
        assert!(!topbar_ids.contains(&forbidden.to_owned()), "topbar should omit {forbidden}");
    }
    for required in ["topbar:brand", "topbar:slideshow", "topbar:title", "topbar:peers", "topbar:focus", "topbar:pin"] {
        assert!(topbar_ids.contains(&required.to_owned()), "topbar should keep {required}");
    }
    assert!(matches!(
        topbar.find("topbar:title").unwrap().widget,
        Widget::Field { disabled: true, .. }
    ));

    // Main menu bar: omits edit, insert, object, and help (no help dialogs or updates); keeps file and view.
    let bar_tree = core.panel(Panel::MainMenu).expect("main menu present");
    let bar_ids = all_ids(&bar_tree);
    for forbidden in ["menu:top:edit", "menu:top:insert", "menu:top:object", "menu:top:help"] {
        assert!(!bar_ids.contains(&forbidden.to_owned()), "menu bar should omit {forbidden}");
    }
    for required in ["menu:top:file", "menu:top:view"] {
        assert!(bar_ids.contains(&required.to_owned()), "menu bar should keep {required}");
    }

    // Collect every node reachable by opening every category (including attempting hidden ones).
    let mut all_menu_ids = Vec::new();
    for cat in ["file", "edit", "insert", "object", "view", "help"] {
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::MainMenu, format!("menu:top:{cat}"), Value::Click), &state);
        let tree = core.panel(Panel::MainMenu).unwrap();
        if let Some(dropdown) = tree.find("menu:dropdown") {
            assert_clean_dividers(dropdown);
        }
        all_menu_ids.extend(all_ids(&tree));
    }

    for forbidden in [
        "menu:file:new",
        "menu:file:library",
        "menu:file:open",
        "menu:sub:file:recent",
        "menu:sub:file:templates",
        "menu:file:save",
        "menu:sub:file:export",
        "menu:file:versions",
        "menu:file:share",
        "menu:file:lan",
        "menu:file:clean-media",
        "menu:edit:undo",
        "menu:edit:redo",
        "menu:edit:cut",
        "menu:edit:copy",
        "menu:edit:paste",
        "menu:edit:duplicate",
        "menu:edit:delete",
        "menu:insert:import",
        "menu:insert:url",
        "menu:insert:capture",
        "menu:insert:text",
        "menu:insert:note",
        "menu:insert:rectangle",
        "menu:insert:draw",
        "menu:obj:group",
        "menu:obj:front",
        "menu:view:layers",
        "menu:view:comments",
        "menu:view:overlay",
        "menu:view:snap",
        "menu:view:top",
        "menu:help:shortcuts",
        "menu:help:updates",
        "menu:help:about",
    ] {
        assert!(!all_menu_ids.contains(&forbidden.to_owned()), "viewer menu should omit {forbidden}");
    }

    for required in [
        "menu:file:settings",
        "menu:view:fit-board",
        "menu:view:fit-all",
        "menu:view:actual",
        "menu:view:reset",
        "menu:view:zoom-in",
        "menu:view:zoom-out",
        "menu:view:minimap",
        "menu:view:focus",
        "menu:view:slideshow",
        "menu:view:flip-h",
        "menu:view:gray",
        "menu:sub:view:filter",
        "menu:view:lock-canvas",
    ] {
        assert!(all_menu_ids.contains(&required.to_owned()), "viewer menu should keep {required}");
    }

    // View filter submenu still opens cleanly in viewer mode.
    let state = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:view".into(), Value::Click), &state);
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:sub:view:filter".into(), Value::Click), &state);
    let filter_tree = core.panel(Panel::MainMenu).unwrap();
    assert!(filter_tree.find("menu:filter:grayscale").is_some());
    // The submenu anchor index follows the rows the viewer actually sees.
    let dropdown = filter_tree.find("menu:dropdown").unwrap();
    let trigger = dropdown
        .children
        .iter()
        .filter(|row| !matches!(row.widget, Widget::Divider))
        .position(|row| row.id == "menu:sub:view:filter")
        .unwrap();
    assert_eq!(ref_core::panels::menu::active_submenu(&core), Some(("filter", trigger)));
    assert!(trigger < 15, "viewer hides View rows, so the default index must not be reused");

    // Hidden submenus (e.g. export) cannot be opened.
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:sub:file:export".into(), Value::Click), &state);
    assert!(core.panel(Panel::MainMenu).unwrap().find("menu:export:png").is_none());

    // Guest waiting topbar omits "Your boards" when library capability is false.
    let mut waiting = make_board_core();
    waiting.set_capabilities(viewer);
    fixtures::share_guest_waiting(&mut waiting);
    let waiting_bar = waiting.panel(Panel::TopBar).unwrap();
    assert!(waiting_bar.find("topbar:brand").is_some());
    assert!(waiting_bar.find("topbar:waiting-home").is_none());
}

#[test]
fn viewer_dock_context_and_empty_omit_missing_capabilities() {
    let mut core = make_board_core();
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Tool(Tool::Rectangle)), &state);
    assert_eq!(core.tool(), Tool::Rectangle);

    // Switching to viewer resets active edit tool back to Select.
    core.set_capabilities(Capabilities::viewer());
    assert_eq!(core.tool(), Tool::Select);

    // Dock omits all 13 edit tools, import button, and dividers; keeps select and hand.
    let dock = core.panel(Panel::Dock).unwrap();
    let dock_ids: Vec<&str> = dock.children.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(dock_ids, vec!["dock:select", "dock:hand"]);
    assert!(core.dispatch(Event::Ui(Panel::Dock, "dock:note".into(), Value::Click), &state).is_empty());
    assert!(core.dispatch(Event::Ui(Panel::Dock, "dock:import".into(), Value::Click), &state).is_empty());
    assert_eq!(core.tool(), Tool::Select);

    // Canvas context menu omits Add component, import, paste, edit tools, shortcuts, window levels, dividers;
    // keeps fit, palette, and settings.
    let state = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:10,10".into(), Value::Click), &state);
    let canvas_ctx = core.panel(Panel::ContextMenu).unwrap();
    assert_clean_dividers(&canvas_ctx);
    let canvas_ctx_ids: Vec<&str> = canvas_ctx.children.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(canvas_ctx_ids, vec!["ctx:fit", "ctx:palette", "ctx:pin-toolbars", "ctx:settings"]);

    // Static image item context menu has no viewer actions, so no empty menu is shown.
    core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:600,300".into(), Value::Click), &state);
    assert!(core.panel(Panel::ContextMenu).is_none());

    // GIF/video item context menu still offers Play/Pause in viewer mode.
    let mut media_core = make_core();
    let mut gif: ref_editor::Node = serde_json::from_value(serde_json::json!({
        "id": "gif1", "kind": "gif", "x": 100, "y": 100, "width": 200, "height": 150,
        "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "loop.gif",
        "fill": "transparent", "stroke": "transparent", "strokeWidth": 0, "text": "",
        "fontSize": 16, "points": [], "asset": null, "url": null, "comment": ""
    }))
    .unwrap();
    gif.asset = Some("a".repeat(64));
    media_core.dispatch(Event::Open(ref_core::doc::Board::from_items("G", vec![gif], 1).unwrap()), &Default::default());
    media_core.set_capabilities(Capabilities::viewer());
    let mstate = media_core.ui_state(false, false);
    media_core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &mstate);
    let gif_ctx = media_core.panel(Panel::ContextMenu).expect("gif keeps Play action");
    let gif_ctx_ids: Vec<&str> = gif_ctx.children.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(gif_ctx_ids, vec!["ctx:head", "ctx:play"]);

    // Empty board omits import/sample buttons and drop hint.
    let mut empty = make_core();
    library::create(&mut empty, "Empty", "");
    empty.set_capabilities(Capabilities::viewer());
    let empty_tree = empty.panel(Panel::Empty).unwrap();
    assert!(empty_tree.find("empty:import").is_none());
    assert!(empty_tree.find("empty:sample").is_none());
    assert!(empty_tree.find("empty:actions").is_none());
    empty.dispatch(Event::DragFiles(true), &Default::default());
    assert!(empty.panel(Panel::Empty).unwrap().find("empty:drop-hint").is_none());
}

#[test]
fn viewer_actions_and_shortcuts_block_missing_capabilities_and_allow_viewer_actions() {
    let viewer = Capabilities::viewer();
    let mut core = make_board_core();
    core.set_capabilities(viewer);
    let state = core.ui_state(false, false);

    // Action specs_for omits disallowed actions and retains viewer actions.
    let viewer_specs = action::specs_for(viewer);
    assert!(viewer_specs.iter().all(|s| action::allowed(s.action, viewer)));
    for disallowed in [
        Action::NewBoard,
        Action::OpenLibrary,
        Action::ImportFile,
        Action::ImportMedia,
        Action::ExportPng,
        Action::CheckUpdates,
        Action::LanSync,
        Action::OverlayMode,
        Action::AlwaysOnTop,
        Action::AlwaysOnBottom,
        Action::AlwaysOnTopOf,
        Action::NormalizeFromFirst,
        Action::Arrange(ref_core::arrange::Layout::Scale),
        Action::PenStyle(ref_core::tool::PenStyle::Solid),
        Action::PenStyle(ref_core::tool::PenStyle::Dotted),
        Action::PenStyle(ref_core::tool::PenStyle::Arrow),
        Action::PenWidth(ref_core::tool::PenWidth::Small),
        Action::PenWidth(ref_core::tool::PenWidth::Medium),
        Action::PenWidth(ref_core::tool::PenWidth::Large),
        Action::Share,
        Action::Tool(Tool::Rectangle),
        Action::Delete,
        Action::Undo,
    ] {
        assert!(!action::allowed(disallowed, viewer), "{disallowed:?} should be disallowed");
        assert!(!action::enabled_for(disallowed, &state, viewer), "{disallowed:?} should not be enabled_for");
        assert!(core.dispatch(Event::Run(disallowed), &state).is_empty(), "Run({disallowed:?}) should be ignored");
    }

    // Disallowed shortcuts do nothing; viewer shortcuts (Focus, Slideshow, Zoom, Fit) still work.
    for blocked_key in ["shift+alt+mod+n", "mod+o", "alt+o", "r", "shift+mod+n", "mod+w", "ctrl+tab", "ctrl+shift+tab"] {
        let chord = keys::parse_for(blocked_key, Platform::Mac).unwrap();
        assert!(core.dispatch(Event::Key(chord), &state).is_empty(), "shortcut {blocked_key} should be blocked");
    }
    assert_eq!(core.tool(), Tool::Select);
    assert!(!core.modes().overlay);

    let zoom_before = core.camera().zoom;
    let zoom_in = keys::parse_for("+", Platform::Mac).unwrap();
    assert!(!core.dispatch(Event::Key(zoom_in), &state).is_empty());
    assert!(core.camera().zoom > zoom_before);

    let focus_key = keys::parse_for("tab", Platform::Mac).unwrap();
    core.dispatch(Event::Key(focus_key), &state);
    assert!(core.modes().focus);
    core.dispatch(Event::Key(keys::parse_for("tab", Platform::Mac).unwrap()), &state);
    assert!(!core.modes().focus);

    let slide_key = keys::parse_for("alt+s", Platform::Mac).unwrap();
    core.dispatch(Event::Key(slide_key), &state);
    assert!(core.modes().slideshow.is_some());
}

#[test]
fn individual_capability_flags_toggle_only_their_own_entries() {
    // Turning off only `updates` removes Check for updates while keeping Share, Library, etc.
    let mut core = make_board_core();
    core.set_capabilities(Capabilities { updates: false, ..Capabilities::all() });
    let state = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:help".into(), Value::Click), &state);
    let help = core.panel(Panel::MainMenu).unwrap();
    assert!(help.find("menu:help:updates").is_none());
    assert!(help.find("menu:help:shortcuts").is_some());
    assert!(help.find("menu:help:about").is_some());
    assert!(core.panel(Panel::TopBar).unwrap().find("topbar:share:live").is_some());

    // Turning off only `import` removes dock:import and menu:insert:import but keeps edit tools.
    core.set_capabilities(Capabilities { import: false, ..Capabilities::all() });
    assert!(core.panel(Panel::Dock).unwrap().find("dock:import").is_none());
    assert!(core.panel(Panel::Dock).unwrap().find("dock:note").is_some());
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:insert".into(), Value::Click), &state);
    let insert = core.panel(Panel::MainMenu).unwrap();
    assert!(insert.find("menu:insert:import").is_none());
    assert!(insert.find("menu:insert:note").is_some());
    assert_clean_dividers(insert.find("menu:dropdown").unwrap());

    // Turning off only `export` removes export submenu & save file, keeps share/lan/library.
    core.set_capabilities(Capabilities { export: false, ..Capabilities::all() });
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:file".into(), Value::Click), &state);
    let file = core.panel(Panel::MainMenu).unwrap();
    assert!(file.find("menu:file:save").is_none());
    assert!(file.find("menu:sub:file:export").is_none());
    assert!(file.find("menu:file:new").is_some());
    assert!(file.find("menu:file:share").is_some());
    assert!(file.find("menu:file:lan").is_some());
    assert_clean_dividers(file.find("menu:dropdown").unwrap());

    // Turning off only `windows` removes Overlay and Always on top, keeps Focus mode and Slideshow.
    core.set_capabilities(Capabilities { windows: false, ..Capabilities::all() });
    assert!(core.panel(Panel::TopBar).unwrap().find("topbar:overlay").is_none());
    assert!(core.panel(Panel::TopBar).unwrap().find("topbar:focus").is_some());
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:view".into(), Value::Click), &state);
    let view = core.panel(Panel::MainMenu).unwrap();
    assert!(view.find("menu:view:overlay").is_none());
    assert!(view.find("menu:view:top").is_none());
    assert!(view.find("menu:view:focus").is_some());
    assert!(view.find("menu:view:slideshow").is_some());
    assert_clean_dividers(view.find("menu:dropdown").unwrap());
}

/// Pins the visible-row index of every submenu trigger: `active_submenu` counts the non-divider rows
/// the capabilities actually show, so a new File/View command shifts the anchors after it.
#[test]
fn default_submenu_anchor_indices_follow_the_visible_rows() {
    let mut core = make_board_core();
    let state = core.ui_state(false, false);
    for (cat, sub, index) in [
        ("file", "recent", 6),
        ("file", "templates", 7),
        ("file", "export", 12),
        ("object", "arrange", 9),
        ("object", "align", 10),
        ("object", "equal", 11),
        ("object", "layout", 12),
        ("object", "image", 13),
        // View now starts with the tab pair and a divider, then counts only non-divider rows.
        ("view", "filter", 18),
    ] {
        core.dispatch(Event::Ui(Panel::MainMenu, format!("menu:top:{cat}"), Value::Click), &state);
        core.dispatch(Event::Ui(Panel::MainMenu, format!("menu:sub:{cat}:{sub}"), Value::Click), &state);
        assert_eq!(ref_core::panels::menu::active_submenu(&core), Some((sub, index)), "{cat}:{sub}");
        core.dispatch(Event::Ui(Panel::MainMenu, format!("menu:top:{cat}"), Value::Click), &state);
    }
}

#[test]
fn viewer_camera_toasts_settings_and_shortcuts_omit_disabled_capabilities() {
    let mut core = make_board_core();
    core.set_capabilities(Capabilities::viewer());
    let state = core.ui_state(false, false);

    // Camera island omits undo, redo, and their divider; keeps zoom & fit.
    let cam = core.panel(Panel::Camera).expect("camera island present");
    let cam_ids = all_ids(&cam);
    for forbidden in ["camera:undo", "camera:redo", "camera:sep-1"] {
        assert!(!cam_ids.contains(&forbidden.to_owned()), "camera should omit {forbidden}");
    }
    for required in ["camera:zoom-out", "camera:zoom", "camera:zoom-in", "camera:fit"] {
        assert!(cam_ids.contains(&required.to_owned()), "camera should keep {required}");
    }

    // Viewer settings offer cache release without library cleanup or backup import/export.
    core.dispatch(Event::Run(Action::OpenSettings), &state);
    core.dispatch(Event::Ui(Panel::Settings, "settings:nav".into(), Value::Text("account".into())), &state);
    core.dispatch(Event::Ui(Panel::Settings, "settings:page:backup".into(), Value::Click), &state);
    let settings = core.panel(Panel::Settings).expect("settings dialog open");
    let backup = settings.find("settings:content:backup").expect("backup sub-page open");
    assert!(backup.find("settings:free-space").is_some());
    for id in ["settings:export", "settings:import", "settings:row:libraryFolder"] {
        assert!(backup.find(id).is_none(), "viewer backup should omit {id}");
    }
    let effects = core.dispatch(Event::Ui(Panel::Settings, "settings:free-space".into(), Value::Click), &state);
    assert_eq!(effects, vec![Effect::ReleaseImageCache, Effect::View]);
    assert!(core.dispatch(Event::Ui(Panel::Settings, "settings:library-folder:change".into(), Value::Click), &state).is_empty());
    assert!(core.dispatch(Event::Ui(Panel::Settings, "settings:library-folder:reset".into(), Value::Click), &state).is_empty());
    core.dispatch(Event::Ui(Panel::Settings, "settings:done".into(), Value::Click), &state);

    // Shortcuts dialog is refused in plain viewer profile (`help_dialogs: false`), and when enabled
    // omits disallowed actions, edit-only hints, and import/export buttons.
    core.dispatch(Event::Run(Action::OpenShortcuts), &state);
    assert!(core.panel(Panel::Shortcuts).is_none());
    core.set_capabilities(Capabilities { help_dialogs: true, ..Capabilities::viewer() });
    core.dispatch(Event::Run(Action::OpenShortcuts), &state);
    let shortcuts = core.panel(Panel::Shortcuts).expect("shortcuts dialog open");
    let shortcut_ids = all_ids(&shortcuts);
    for forbidden in [
        "shortcuts:import",
        "shortcuts:export",
        "shortcuts:group:edit",
        "shortcuts:bind:undo",
        "shortcuts:bind:new-board",
        "shortcuts:bind:share",
        "shortcuts:bind:delete",
    ] {
        assert!(!shortcut_ids.contains(&forbidden.to_owned()), "shortcuts should omit {forbidden}");
    }
    let dbg = format!("{shortcuts:?}");
    assert!(!dbg.contains("Rotate / snapped 15°"));
    assert!(!dbg.contains("Straight line (Draw tool)"));
    for required in ["shortcuts:bind:fit-all", "shortcuts:bind:slideshow", "shortcuts:bind:focus-mode", "shortcuts:reset-all"] {
        assert!(shortcut_ids.contains(&required.to_owned()), "shortcuts should keep {required}");
    }
    assert!(core.dispatch(Event::Ui(Panel::Shortcuts, "shortcuts:import".into(), Value::Click), &state).is_empty());
    assert!(core.dispatch(Event::Ui(Panel::Shortcuts, "shortcuts:export".into(), Value::Click), &state).is_empty());
    assert!(core.dispatch(Event::Ui(Panel::Shortcuts, "shortcuts:bind:undo".into(), Value::Click), &state).is_empty());
    core.dispatch(Event::Ui(Panel::Shortcuts, "shortcuts:done".into(), Value::Click), &state);
    core.set_capabilities(Capabilities::viewer());

    // Toasts: version alerts are hidden and clicking review never opens Panel::Versions without caps.library.
    ref_core::panels::toasts::set_version_alert(&mut core, "Owner", 5);
    assert!(core.panel(Panel::Toasts).and_then(|t| t.find("toasts:version-alert").cloned()).is_none());
    core.dispatch(Event::Ui(Panel::Toasts, "toasts:version-alert:review".into(), Value::Click), &state);
    assert!(core.panel(Panel::Versions).is_none());
    assert!(!core.ui_state(false, false).popover_open);
}

#[test]
fn viewer_topbar_has_a_slideshow_button_and_desktop_does_not() {
    let mut desktop = make_board_core();
    let ids = all_ids(&desktop.panel(Panel::TopBar).expect("topbar"));
    assert!(!ids.iter().any(|id| id == "topbar:slideshow"), "desktop top bar unchanged");

    desktop.set_capabilities(Capabilities::viewer());
    let ids = all_ids(&desktop.panel(Panel::TopBar).expect("topbar"));
    assert!(ids.iter().any(|id| id == "topbar:slideshow"), "{ids:?}");
    assert!(desktop.modes().slideshow.is_none());
    desktop.dispatch(Event::Ui(Panel::TopBar, "topbar:slideshow".into(), Value::Click), &Default::default());
    assert!(desktop.modes().slideshow.is_some(), "the button starts the slideshow");
}

/// Every `Action` value in `action::specs()`; `action.rs`'s exhaustiveness test proves the specs
/// cover every variant (each tool, layout and parametrised family).
fn all_actions() -> Vec<Action> {
    action::specs().into_iter().map(|s| s.action).collect()
}

#[test]
fn default_capabilities_allow_every_action_as_before() {
    let caps = Capabilities::default();
    assert!(caps.capture && caps.media_bytes && caps.comments && caps.tables && caps.help_dialogs);
    assert!(!caps.core_text_nav);
    let viewer = Capabilities::viewer();
    assert!(!viewer.capture && !viewer.media_bytes && !viewer.comments && !viewer.tables && !viewer.help_dialogs);
    assert!(!viewer.image_export && !viewer.folder_picker);
    assert!(!viewer.core_text_nav);

    for act in all_actions().into_iter().filter(|a| !matches!(a, Action::RenameBoard)) {
        assert!(
            caps.allows(act),
            "default capabilities must allow {act:?} just as before",
        );
    }
}

#[test]
fn web_editor_capabilities_table_matches_spec() {
    use ref_core::arrange::Layout;
    let ed = Capabilities::web_editor();
    assert_eq!(
        ed,
        Capabilities {
            library: false,
            import: true,
            export: false,
            image_export: true,
            folder_picker: false,
            updates: false,
            lan: false,
            windows: false,
            tabs: false,
            share_manage: false,
            edit: true,
            capture: false,
            media_bytes: false,
            comments: false,
            shape_switch: false,
            tables: false,
            help_dialogs: false,
            core_text_nav: true,
            system_menu: false,
            item_menu_submenus: true,
            canvas_first: false,
        }
    );

    let refused = [
        // Library
        Action::NewBoard,
        Action::OpenLibrary,
        Action::VersionHistory,
        Action::CleanUnusedMedia,
        Action::SampleBoard,
        // Board import / location (needs import && library)
        Action::ImportFile,
        Action::OpenMostRecent,
        Action::OpenSceneLocation,
        // Capture (needs capture)
        Action::CaptureRegion,
        // Export
        Action::SaveBoardFile,
        Action::SaveBoardCopy,
        Action::SaveBoardAs,
        Action::ExportPng,
        Action::ExportSvg,
        Action::ExportPur,
        Action::ExportSelection,
        Action::ExportBoardFolder,
        Action::ExportMedia,
        // Updates, LAN, Windows, Share management
        Action::CheckUpdates,
        Action::LanSync,
        Action::OverlayMode,
        Action::AlwaysOnTop,
        Action::AlwaysOnBottom,
        Action::AlwaysOnTopOf,
        Action::TransparentToMouse,
        Action::Maximize,
        Action::Minimize,
        Action::ResizeToSelection,
        Action::LockWindow,
        Action::NewWindow,
        Action::DecreaseAppOpacity,
        Action::IncreaseAppOpacity,
        Action::Share,
        // Desktop tabs
        Action::NewTab,
        Action::CloseTab,
        Action::NextTab,
        Action::PrevTab,
        Action::MoveTabToNewWindow,
        // media_bytes-dependent actions
        Action::Arrange(Layout::Color),
        Action::SelectDuplicates,
        // Unsupported step-2 panels: comments, table, shortcuts/about
        Action::Tool(Tool::Table),
        Action::OpenComments,
        Action::BoardComments,
        Action::OpenShortcuts,
        Action::OpenAbout,
        // v2 desktop-only exports and the log viewer
        Action::ExportPurLegacy,
        Action::ExportSceneDialog,
        Action::CopyAsFile,
        Action::OpenLogViewer,
        // canvas_first only
        Action::RenameBoard,
    ];

    for act in all_actions() {
        let should_allow = !refused.contains(&act);
        assert_eq!(
            ed.allows(act),
            should_allow,
            "web_editor().allows({act:?}) expected {should_allow}",
        );
    }

    // Spot-check key editor capabilities explicitly.
    for allowed in [
        Action::Delete,
        Action::Undo,
        Action::Redo,
        Action::ImportMedia,
        Action::AddMediaUrl,
        Action::ReplaceMedia,
        Action::Tool(Tool::Select),
        Action::Tool(Tool::Hand),
        Action::Tool(Tool::Eyedropper),
        Action::Tool(Tool::Note),
        Action::Tool(Tool::Text),
        Action::Tool(Tool::Rectangle),
        Action::Arrange(Layout::Grid),
    ] {
        assert!(ed.allows(allowed), "web_editor should allow {allowed:?}");
    }
}

/// Every desktop tab/window command added for the tab strip.
const TAB_ACTIONS: [Action; 5] = [
    Action::NewTab,
    Action::CloseTab,
    Action::NextTab,
    Action::PrevTab,
    Action::MoveTabToNewWindow,
];

#[test]
fn tabs_capability_gates_tab_actions_menus_and_dispatch() {
    assert!(Capabilities::all().tabs, "desktop windows can host tabs");
    assert!(Capabilities::macos().tabs, "macOS shares the desktop tabs model");
    assert!(!Capabilities::viewer().tabs, "the viewer stays single-board");
    assert!(!Capabilities::web_editor().tabs, "the web editor stays single-board");
    for action in TAB_ACTIONS {
        assert!(Capabilities::all().allows(action), "desktop allows {action:?}");
        assert!(!Capabilities::viewer().allows(action), "viewer refuses {action:?}");
        assert!(!Capabilities::web_editor().allows(action), "web refuses {action:?}");
        assert_eq!(action::from_id(action.id()), Some(action), "{action:?} round-trips its id");
    }

    // `specs_for` is what menus and the shortcuts model read: desktop lists the commands, web omits them.
    let desktop: Vec<Action> = action::specs_for(Capabilities::all()).into_iter().map(|spec| spec.action).collect();
    let web: Vec<Action> = action::specs_for(Capabilities::web_editor()).into_iter().map(|spec| spec.action).collect();
    for action in TAB_ACTIONS {
        assert!(desktop.contains(&action), "desktop specs list {action:?}");
        assert!(!web.contains(&action), "web specs omit {action:?}");
    }

    // Desktop File/View menus carry the tab commands with their shortcuts.
    let mut core = make_board_core();
    let state = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:file".into(), Value::Click), &state);
    let file = core.panel(Panel::MainMenu).unwrap();
    for (id, shortcut) in [
        ("menu:file:new-tab", Some("⇧⌘N")),
        ("menu:file:close-tab", Some("⌘W")),
        ("menu:file:move-tab-window", Some("⌥⇧⌘T")),
    ] {
        let row = file.find(id).unwrap_or_else(|| panic!("desktop File menu has {id}"));
        match &row.widget {
            Widget::Button { shortcut: shown, .. } => assert_eq!(shown.as_deref(), shortcut, "{id}"),
            other => panic!("{id} is not a menu row: {other:?}"),
        }
    }
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:view".into(), Value::Click), &state);
    let view = core.panel(Panel::MainMenu).unwrap();
    for (id, shortcut) in [("menu:view:next-tab", Some("⌃Tab")), ("menu:view:prev-tab", Some("⌃⇧Tab"))] {
        let row = view.find(id).unwrap_or_else(|| panic!("desktop View menu has {id}"));
        match &row.widget {
            Widget::Button { shortcut: shown, .. } => assert_eq!(shown.as_deref(), shortcut, "{id}"),
            other => panic!("{id} is not a menu row: {other:?}"),
        }
    }

    // The macOS native menu model is built from the same rows, so it carries them too.
    let menus = ref_core::panels::menu::platform_menus(&core, true, false);
    let ids: Vec<String> = menus
        .iter()
        .flat_map(|menu| menu.items.iter())
        .filter_map(|item| match item {
            ref_core::panels::menu::PlatformMenuItem::Command { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    for id in ["menu:file:new-tab", "menu:file:close-tab", "menu:file:move-tab-window", "menu:view:next-tab", "menu:view:prev-tab"] {
        assert!(ids.contains(&id.to_owned()), "native menus carry {id}");
    }

    // Clicking a row asks the shell to perform the command rather than mutating the open board.
    let effects = core.dispatch(Event::Ui(Panel::MainMenu, "menu:view:next-tab".into(), Value::Click), &state);
    assert!(effects.contains(&Effect::Perform(Action::NextTab)), "{effects:?}");
    let effects = core.dispatch(Event::Run(Action::CloseTab), &state);
    assert!(effects.contains(&Effect::Perform(Action::CloseTab)), "{effects:?}");

    // Single-board profiles omit the rows and refuse the commands outright.
    core.set_capabilities(Capabilities::web_editor());
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:file".into(), Value::Click), &state);
    let file = core.panel(Panel::MainMenu).unwrap();
    assert!(file.find("menu:file:new-tab").is_none());
    assert!(file.find("menu:file:close-tab").is_none());
    assert!(file.find("menu:file:move-tab-window").is_none());
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:view".into(), Value::Click), &state);
    let view = core.panel(Panel::MainMenu).unwrap();
    assert!(view.find("menu:view:next-tab").is_none());
    assert!(view.find("menu:view:prev-tab").is_none());
    assert!(core.dispatch(Event::Run(Action::NewTab), &core.ui_state(false, false)).is_empty());
    // The tab chords keep their text-input meaning on a single-board profile: they open nothing.
    for blocked in ["shift+mod+n", "mod+w", "ctrl+tab", "ctrl+shift+tab", "ctrl+pagedown", "ctrl+pageup", "shift+alt+mod+t"] {
        let chord = keys::parse_for(blocked, Platform::Mac).unwrap();
        assert!(
            core.dispatch(Event::Key(chord), &core.ui_state(false, false)).is_empty(),
            "{blocked} must no-op without tab chrome",
        );
    }
}

#[test]
fn keyboard_shortcuts_sheet_lists_the_tab_commands_for_desktop_tabs() {
    let mut core = make_board_core();
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::OpenShortcuts), &state);
    let sheet = core.panel(Panel::Shortcuts).expect("shortcuts sheet open");
    let ids = all_ids(&sheet);
    for id in ["new-tab", "close-tab", "next-tab", "prev-tab", "move-tab-to-new-window"] {
        assert!(ids.contains(&format!("shortcuts:bind:{id}")), "the live sheet lists {id}");
    }
    // Both Chromium chords show, so a user can see and rebind the secondary pair.
    let label = |id: &str| match &sheet.find(id).unwrap().widget {
        Widget::ActionButton { label, .. } => label.clone(),
        other => panic!("{id} is not a binding button: {other:?}"),
    };
    assert_eq!(label("shortcuts:bind:next-tab"), "⌃Tab / ⌃PgDn");
    assert_eq!(label("shortcuts:bind:prev-tab"), "⌃⇧Tab / ⌃PgUp");
    assert_eq!(label("shortcuts:bind:move-tab-to-new-window"), "⌥⇧⌘T");

    // Rebinding Cmd+T leaves a reset button on the tab row instead of an unrecoverable unbound command.
    let mut moved = BTreeMap::new();
    moved.insert(Action::NewTab.id().to_owned(), vec!["ctrl+alt+t".to_owned()]);
    let state = core.ui_state(false, false);
    core.dispatch(Event::Set("shortcuts".into(), ref_core::settings::Value::Shortcuts(moved)), &state);
    let sheet = core.panel(Panel::Shortcuts).unwrap();
    assert!(sheet.find("shortcuts:reset:new-tab").is_some(), "an overridden tab binding can be reset");

    // A shell that renders one board hides the tab rows entirely.
    core.set_capabilities(Capabilities { tabs: false, ..Capabilities::all() });
    let sheet = core.panel(Panel::Shortcuts).unwrap();
    let ids = all_ids(&sheet);
    for id in ["new-tab", "close-tab", "next-tab", "prev-tab", "move-tab-to-new-window"] {
        assert!(!ids.contains(&format!("shortcuts:bind:{id}")), "tabs off hides {id}");
    }
}

#[test]
fn tab_shortcut_defaults_are_conflict_free_and_resolve() {
    let overrides = BTreeMap::new();
    for platform in [Platform::Mac, Platform::Windows] {
        for action in TAB_ACTIONS {
            let specs = keys::default_specs(action);
            assert!(!specs.is_empty(), "{action:?} has a default shortcut");
            for spec in specs {
                assert!(keys::parse_for(&spec, platform).is_some(), "{spec} parses on {platform:?}");
                assert!(
                    keys::find_conflicts(action, &spec, platform, &overrides).is_empty(),
                    "{action:?} {spec} must not shadow another action on {platform:?}",
                );
                let state = ref_core::action::State::default();
                assert_eq!(
                    keys::resolve_for(&keys::parse_for(&spec, platform).unwrap(), &state, platform),
                    Some(action),
                    "{spec} on {platform:?}",
                );
            }
        }
    }

    // `Cmd+Shift+]` is already Bring to front on macOS, so the tab pair uses Chromium's
    // Ctrl+Tab / Ctrl+PageDown on every desktop platform instead.
    assert_eq!(
        keys::find_conflict(Action::NextTab, "shift+mod+]", Platform::Mac, &overrides),
        Some(Action::BringToFront),
    );

    // Conflict checks follow user overrides as well as defaults.
    let mut moved = BTreeMap::new();
    moved.insert(Action::Undo.id().to_owned(), vec!["mod+t".to_owned()]);
    assert_eq!(
        keys::find_conflict(Action::NewTab, "mod+t", Platform::Mac, &moved),
        Some(Action::Undo),
    );

    // A focused text input keeps its own chords: Ctrl+W deletes a word, it does not close a tab.
    let editing = ref_core::action::State { editing_text: true, ..ref_core::action::State::default() };
    for spec in ["shift+mod+n", "mod+w", "ctrl+tab", "ctrl+shift+tab"] {
        let chord = keys::parse_for(spec, Platform::Mac).unwrap();
        assert_eq!(keys::resolve_for(&chord, &editing, Platform::Mac), None, "{spec} while editing");
    }
}

#[test]
fn new_capability_flags_gate_their_own_actions_and_reset_eyedropper() {
    use ref_core::arrange::Layout;

    // Turning off only `capture` refuses CaptureRegion and keeps everything else.
    let no_capture = Capabilities { capture: false, ..Capabilities::all() };
    assert!(!no_capture.allows(Action::CaptureRegion));
    assert!(no_capture.allows(Action::ImportMedia));
    assert!(no_capture.allows(Action::ImportFile));

    // Turning off only `library` refuses ImportFile as well as library actions, keeping ImportMedia.
    let no_lib = Capabilities { library: false, ..Capabilities::all() };
    assert!(!no_lib.allows(Action::ImportFile));
    assert!(!no_lib.allows(Action::NewBoard));
    assert!(no_lib.allows(Action::ImportMedia));

    // Screen picking works without synchronous media bytes; colour sorting still needs them.
    let no_bytes = Capabilities { media_bytes: false, ..Capabilities::all() };
    assert!(no_bytes.allows(Action::Tool(Tool::Eyedropper)));
    assert!(!Capabilities { edit: false, ..no_bytes }.allows(Action::Tool(Tool::Eyedropper)));
    assert!(!no_bytes.allows(Action::Arrange(Layout::Color)));
    assert!(!no_bytes.allows(Action::SelectDuplicates));
    assert!(no_bytes.allows(Action::Tool(Tool::Note)));
    assert!(no_bytes.allows(Action::Arrange(Layout::Grid)));

    // Switching off editing while Eyedropper is active resets the tool back to Select.
    let mut core = make_board_core();
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Tool(Tool::Eyedropper)), &state);
    assert_eq!(core.tool(), Tool::Eyedropper);
    core.set_capabilities(Capabilities::viewer());
    assert_eq!(core.tool(), Tool::Select);
}

#[test]
fn demotion_to_viewer_resets_hand_tool_cancels_gesture_crop_selection_and_closes_editor_ui() {
    use ref_core::gesture::{Button, Pointer};

    let pt = |at: [f64; 2], clicks: u32| Pointer {
        at,
        button: Button::Left,
        shift: false,
        alt: false,
        cmd: false,
        ctrl: false,
        clicks,
        space: false, held: None,
        pressure: None,
    };

    // 1. Hand tool is reset to Select so viewer double-click still opens full-screen media.
    let mut core = make_board_core();
    core.set_capabilities(Capabilities::web_editor());
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Tool(Tool::Hand)), &state);
    assert_eq!(core.tool(), Tool::Hand);
    core.set_capabilities(Capabilities::viewer());
    assert_eq!(core.tool(), Tool::Select);

    let img = core
        .board()
        .unwrap()
        .items()
        .into_iter()
        .find(|n| n.kind == ref_editor::Kind::Image)
        .unwrap()
        .clone();
    let rect = core.camera().rect_to_screen([img.x, img.y, img.width, img.height]);
    let center = [rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0];
    let vstate = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pt(center, 1)), &vstate);
    core.dispatch(Event::PointerUp(pt(center, 1)), &vstate);
    core.dispatch(Event::PointerDown(pt(center, 2)), &vstate);
    core.dispatch(Event::PointerUp(pt(center, 2)), &vstate);
    assert!(core.modes().slideshow.is_some(), "double-click must open media after demotion from Hand");

    // 2. Active drag preview, crop_mode, selection, editor popover, and non-viewer dialogs are cleared.
    let mut core = make_core();
    fixtures::open_board(&mut core);
    fixtures::demo_camera(&mut core);
    core.set_capabilities(Capabilities::web_editor());
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Crop), &state);
    assert!(core.cropping(), "crop_mode should be active before demotion");

    let hero = core.board().unwrap().get(&core.selection()[0]).unwrap().clone();
    let hero_orig = [hero.x, hero.y];
    let hrect = core.camera().rect_to_screen([hero.x, hero.y, hero.width, hero.height]);
    let hcenter = [hrect[0] + hrect[2] / 2.0, hrect[1] + hrect[3] / 2.0];
    // Start a drag with preview active (first exit crop and move the item).
    core.dispatch(Event::Run(Action::Crop), &core.ui_state(false, false));
    let state = core.ui_state(false, false);
    core.dispatch(Event::PointerDown(pt(hcenter, 1)), &state);
    core.dispatch(Event::PointerMove(pt([hcenter[0] + 40.0, hcenter[1] + 20.0], 1)), &state);
    let during = core.board().unwrap().get(&hero.id).unwrap();
    assert_ne!([during.x, during.y], hero_orig, "drag preview should move the item before demotion");

    // Also open an editor popover and an editor-only dialog, and re-enable crop mode.
    core.dispatch(Event::Run(Action::Crop), &core.ui_state(false, false));
    core.dispatch(Event::Run(Action::ImportMedia), &core.ui_state(false, false));
    core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:10,10".into(), Value::Click), &core.ui_state(false, false));
    assert!(core.popover_id().is_some());
    assert!(core.panel(Panel::ImportMedia).is_some());
    assert!(core.ui_state(false, false).popover_open);

    core.set_capabilities(Capabilities::viewer());

    assert_eq!(core.tool(), Tool::Select);
    assert!(!core.cropping(), "crop_mode must be cleared on demotion");
    assert!(core.selection().is_empty(), "selection must be cleared on demotion");
    let after = core.board().unwrap().get(&hero.id).unwrap();
    assert_eq!([after.x, after.y], hero_orig, "drag preview must be reverted on demotion");
    assert!(core.popover_id().is_none(), "editor popover must be closed on demotion");
    assert!(core.panel(Panel::ImportMedia).is_none(), "editor dialog must be closed on demotion");
    assert!(!core.ui_state(false, false).popover_open, "viewer keyboard shortcuts must not stay blocked");

    // Subsequent pointer move after demotion must not mutate previews.
    let vstate = core.ui_state(false, false);
    core.dispatch(Event::PointerMove(pt([hcenter[0] + 80.0, hcenter[1] + 40.0], 1)), &vstate);
    let after_move = core.board().unwrap().get(&hero.id).unwrap();
    assert_eq!([after_move.x, after_move.y], hero_orig);

    // 3. Viewer-allowed Settings dialog stays open on demotion, while Properties closes.
    let mut core = make_board_core();
    core.set_capabilities(Capabilities::web_editor());
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::OpenSettings), &state);
    assert!(core.panel(Panel::Settings).is_some());
    core.set_capabilities(Capabilities::viewer());
    assert!(core.panel(Panel::Settings).is_some(), "Settings dialog stays open for viewer");

    core.set_capabilities(Capabilities::web_editor());
    fixtures::select_named(&mut core, &[fixtures::HERO]);
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::OpenProperties), &state);
    assert!(core.panel(Panel::Properties).is_some());
    core.set_capabilities(Capabilities::viewer());
    assert!(core.panel(Panel::Properties).is_none(), "Properties dialog closes on demotion");
}

#[test]
fn canvas_first_is_off_everywhere_but_the_desktop_shell_opt_in() {
    for caps in [Capabilities::all(), Capabilities::macos(), Capabilities::viewer(), Capabilities::web_editor()] {
        assert!(!caps.canvas_first && !caps.allows(Action::RenameBoard) && caps.allows(Action::PinToolbars));
    }
    let desktop = Capabilities::macos().with_canvas_first();
    assert!(desktop.canvas_first && desktop.allows(Action::PinToolbars) && desktop.allows(Action::RenameBoard) && desktop.system_menu);
}

#[test]
fn web_commenter_allows_comments_without_board_edit_actions() {
    let commenter = Capabilities::web_commenter();
    assert_eq!(commenter, Capabilities { comments: true, ..Capabilities::viewer() });
    assert!(!commenter.edit && commenter.comments);
    assert!(commenter.allows(Action::OpenComments));
    assert!(commenter.allows(Action::BoardComments));
    assert!(!Capabilities::viewer().allows(Action::OpenComments));
    assert!(!Capabilities::viewer().allows(Action::BoardComments));
    for action in all_actions() {
        let expected = Capabilities::viewer().allows(action)
            || matches!(action, Action::OpenComments | Action::BoardComments);
        assert_eq!(
            commenter.allows(action),
            expected,
            "web_commenter().allows({action:?}) expected {expected}",
        );
    }
}
