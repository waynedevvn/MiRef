use ref_core::action::Action;
use ref_core::arrange::Layout;
use ref_core::doc::Board;
use ref_core::keys;
use ref_core::tool::{self, Tool};
use ref_core::ui::{Node, Panel, Value, Widget};
use ref_core::{Capabilities, Core, Device, Event, Platform, Store, edit, fixtures};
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

struct FixedDevice;

impl Device for FixedDevice {
    fn now_ms(&self) -> u64 {
        1_700_000_000_000
    }
    fn node_id(&self) -> String {
        "editor-test-node".into()
    }
    fn sign(&self, bytes: &[u8]) -> String {
        let h = blake3::hash(bytes).to_hex().to_string();
        format!("{h}{h}")
    }
    fn machine_name(&self) -> String {
        "WebEditor".into()
    }
    fn default_library_dir(&self) -> String {
        "/tmp/unused".into()
    }
}

/// Spec 6.2 `EDITOR_PANELS`: panels supported by the web editor shell.
const EDITOR_PANELS: [Panel; 26] = [
    Panel::TopBar,
    Panel::Dock,
    Panel::Selection,
    Panel::ContextMenu,
    Panel::Properties,
    Panel::Layers,
    Panel::MainMenu,
    Panel::Settings,
    Panel::ImportMedia,
    Panel::ImportProgress,
    Panel::ImportChoice,
    Panel::Camera,
    Panel::Pages,
    Panel::Minimap,
    Panel::Toasts,
    Panel::Share,
    Panel::Comments,
    Panel::ItemComments,
    Panel::Slideshow,
    Panel::Player,
    Panel::Empty,
    Panel::Overlay,
    Panel::Palette,
    Panel::ManageImages,
    Panel::ExportImages,
    Panel::HelpOverlay,
];

/// Spec 6.2 panels excluded from step 2.
const DISALLOWED_PANELS: [Panel; 11] = [
    Panel::Library,
    Panel::Versions,
    Panel::Lan,
    Panel::Gallery,
    Panel::Shortcuts,
    Panel::About,
    Panel::Table,
    Panel::ExportScene,
    Panel::LogViewer,
    Panel::UnsavedPrompt,
    Panel::Devices,
];

fn editor_core() -> Core {
    let mut core = Core::new(Box::new(MemStore::default()), 7);
    core.set_platform(Platform::Mac);
    core.set_device(Box::new(FixedDevice));
    let state = core.ui_state(false, false);
    core.dispatch(Event::Viewport([0., 0., 1600., 1000.]), &state);
    fixtures::open_board(&mut core);
    fixtures::demo_camera(&mut core);
    core.set_capabilities(Capabilities::web_editor());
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

fn walk_nodes<'a>(node: &'a Node, out: &mut Vec<&'a Node>) {
    out.push(node);
    if let Widget::Popover { trigger, .. } = &node.widget {
        walk_nodes(trigger, out);
    }
    for child in &node.children {
        walk_nodes(child, out);
    }
}

fn assert_clean_dividers(node: &Node) {
    if matches!(node.widget, Widget::Menu | Widget::Dock { .. }) {
        assert!(
            !matches!(node.children.first().map(|n| &n.widget), Some(Widget::Divider)),
            "leading divider in {}",
            node.id,
        );
        assert!(
            !matches!(node.children.last().map(|n| &n.widget), Some(Widget::Divider)),
            "trailing divider in {}",
            node.id,
        );
        for pair in node.children.windows(2) {
            assert!(
                !(matches!(pair[0].widget, Widget::Divider) && matches!(pair[1].widget, Widget::Divider)),
                "adjacent dividers in {}: {} / {}",
                node.id,
                pair[0].id,
                pair[1].id,
            );
        }
    }
    if let Widget::Popover { trigger, .. } = &node.widget {
        assert_clean_dividers(trigger);
    }
    for child in &node.children {
        assert_clean_dividers(child);
    }
}

/// Map action-bearing panel node IDs to their `Action` (or `None` for non-action layout/state nodes).
fn action_for_node(id: &str) -> Option<Action> {
    Some(match id {
        // TopBar
        "topbar:boards" => Action::OpenLibrary,
        "topbar:comments" | "topbar:comments:unread" => Action::BoardComments,
        "topbar:layers" => Action::ToggleLayers,
        "topbar:overlay" => Action::OverlayMode,
        "topbar:focus" => Action::FocusMode,
        "topbar:slideshow" => Action::Slideshow,
        "topbar:versions" => Action::VersionHistory,
        "topbar:pin" => Action::PinToolbars,
        "topbar:share" | "topbar:share:live" => Action::Share,

        // Dock
        "dock:select" | "dock:select:trigger" => Action::Tool(Tool::Select),
        "dock:select:rect" => Action::SelectMode(ref_core::tool::SelectMode::Rect),
        "dock:select:ellipse" => Action::SelectMode(ref_core::tool::SelectMode::Ellipse),
        "dock:select:lasso" => Action::SelectMode(ref_core::tool::SelectMode::Lasso),
        "dock:hand" => Action::Tool(Tool::Hand),
        "dock:text" => Action::Tool(Tool::Text),
        "dock:note" => Action::Tool(Tool::Note),
        "dock:swatch" => Action::Tool(Tool::Swatch),
        "dock:chip" => Action::Tool(Tool::Chip),
        "dock:table" => Action::Tool(Tool::Table),
        "dock:sticker" | "dock:sticker:trigger" => Action::Tool(Tool::Sticker),
        "dock:rectangle" => Action::Tool(Tool::Rectangle),
        "dock:ellipse" => Action::Tool(Tool::Ellipse),
        "dock:draw" | "dock:draw:trigger" => Action::Tool(Tool::Draw),
        "dock:draw:pen" => Action::DrawMode(ref_core::tool::DrawMode::Pen),
        "dock:draw:sketch" => Action::DrawMode(ref_core::tool::DrawMode::Sketch),
        "dock:draw:highlighter" => Action::DrawMode(ref_core::tool::DrawMode::Highlighter),
        "dock:draw:eraser" => Action::DrawMode(ref_core::tool::DrawMode::Eraser),
        "dock:connector" => Action::Tool(Tool::Connector),
        "dock:frame" => Action::Tool(Tool::Frame),
        "dock:page" => Action::Tool(Tool::Page),
        "dock:eyedropper" => Action::Tool(Tool::Eyedropper),
        "dock:import" => Action::ImportMedia,

        // Camera
        "camera:undo" => Action::Undo,
        "camera:redo" => Action::Redo,
        "camera:zoom-out" => Action::ZoomOut,
        "camera:zoom" => Action::ActualSize,
        "camera:zoom-in" => Action::ZoomIn,
        "camera:fit" => Action::FitAll,

        // Empty
        "empty:import" => Action::ImportMedia,
        "empty:sample" => Action::SampleBoard,

        // Main menu
        "menu:file:new" => Action::NewBoard,
        "menu:file:library" => Action::OpenLibrary,
        "menu:file:open" => Action::ImportFile,
        "menu:file:save" => Action::SaveBoardFile,
        "menu:file:versions" => Action::VersionHistory,
        "menu:file:share" => Action::Share,
        "menu:file:lan" => Action::LanSync,
        "menu:file:clean-media" => Action::CleanUnusedMedia,
        "menu:file:settings" => Action::OpenSettings,
        "menu:export:png" => Action::ExportPng,
        "menu:export:svg" => Action::ExportSvg,
        "menu:export:pur" => Action::ExportPur,
        "menu:export:selection" => Action::ExportSelection,
        "menu:export:folder" => Action::ExportBoardFolder,
        "menu:export:media" => Action::ExportMedia,
        "menu:edit:undo" => Action::Undo,
        "menu:edit:redo" => Action::Redo,
        "menu:edit:cut" => Action::Cut,
        "menu:edit:copy" => Action::Copy,
        "menu:edit:paste" => Action::Paste,
        "menu:edit:select-all" => Action::SelectAll,
        "menu:edit:select-duplicates" => Action::SelectDuplicates,
        "menu:edit:duplicate" => Action::Duplicate,
        "menu:edit:delete" => Action::Delete,
        "menu:insert:import" => Action::ImportMedia,
        "menu:insert:url" => Action::AddMediaUrl,
        "menu:insert:capture" => Action::CaptureRegion,
        "menu:insert:text" => Action::Tool(Tool::Text),
        "menu:insert:note" => Action::Tool(Tool::Note),
        "menu:insert:swatch" => Action::Tool(Tool::Swatch),
        "menu:insert:chip" => Action::Tool(Tool::Chip),
        "menu:insert:table" => Action::Tool(Tool::Table),
        "menu:insert:sticker" => Action::Tool(Tool::Sticker),
        "menu:insert:rectangle" => Action::Tool(Tool::Rectangle),
        "menu:insert:ellipse" => Action::Tool(Tool::Ellipse),
        "menu:insert:draw" => Action::Tool(Tool::Draw),
        "menu:insert:connector" => Action::Tool(Tool::Connector),
        "menu:insert:frame" => Action::Tool(Tool::Frame),
        "menu:insert:page" => Action::Tool(Tool::Page),
        "menu:insert:eyedropper" => Action::Tool(Tool::Eyedropper),
        "menu:obj:properties" => Action::OpenProperties,
        "menu:obj:comments" => Action::OpenComments,
        "menu:obj:edit" => Action::EditText,
        "menu:obj:group" => Action::Group,
        "menu:obj:ungroup" => Action::Ungroup,
        "menu:obj:detach-ink" => Action::DetachInk,
        "menu:obj:lock" => Action::ToggleLock,
        "menu:obj:front" => Action::BringToFront,
        "menu:obj:forward" => Action::BringForward,
        "menu:obj:backward" => Action::SendBackward,
        "menu:obj:back" => Action::SendToBack,
        "menu:sort:color" => Action::Arrange(Layout::Color),
        "menu:sort:name" => Action::Arrange(Layout::Name),
        "menu:sort:addition" => Action::Arrange(Layout::Addition),
        "menu:sort:random" => Action::Arrange(Layout::Random),
        "menu:sort:reverse" => Action::Arrange(Layout::Reverse),
        "menu:view:fit-board" => Action::FitSelection,
        "menu:view:fit-all" => Action::FitAll,
        "menu:view:actual" => Action::ActualSize,
        "menu:view:reset" => Action::ResetCamera,
        "menu:view:zoom-in" => Action::ZoomIn,
        "menu:view:zoom-out" => Action::ZoomOut,
        "menu:view:layers" => Action::ToggleLayers,
        "menu:view:comments" => Action::BoardComments,
        "menu:view:minimap" => Action::ToggleMinimap,
        "menu:view:focus" => Action::FocusMode,
        "menu:view:overlay" => Action::OverlayMode,
        "menu:view:slideshow" => Action::Slideshow,
        "menu:view:snap" => Action::SnapToGrid,
        "menu:view:flip-h" => Action::FlipView,
        "menu:view:gray" => Action::CanvasGrayscale,
        "menu:view:lock-canvas" => Action::LockCamera,
        "menu:view:top" => Action::AlwaysOnTop,
        "menu:view:optimize" => Action::ReleaseImageCache,
        "menu:help:shortcuts" => Action::OpenShortcuts,
        "menu:help:updates" => Action::CheckUpdates,
        "menu:help:about" => Action::OpenAbout,

        // Context menu
        "ctx:comment" => Action::OpenComments,
        "ctx:duplicate" => Action::Duplicate,
        "ctx:item-settings" => Action::OpenProperties,
        "ctx:raw-size" => Action::RawSize,
        "ctx:ratio" => Action::ToggleRatio,
        "ctx:crop" => Action::Crop,
        "ctx:reset-crop" => Action::ResetCrop,
        "ctx:grayscale" => Action::ToggleGrayscale,
        "ctx:pixel-sharp" => Action::PixelArtSharp,
        "ctx:play" => Action::ToggleMediaPlay,
        "ctx:flip-h" => Action::FlipHorizontal,
        "ctx:flip-v" => Action::FlipVertical,
        "ctx:rotate-left" => Action::RotateLeft,
        "ctx:rotate-right" => Action::RotateRight,
        "ctx:reset-rotation" => Action::ResetRotation,
        "ctx:save-image" => Action::SaveImageAs,
        "ctx:copy-image" => Action::CopyImage,
        "ctx:export-png" => Action::ExportPng,
        "ctx:match-width" => Action::MatchWidth,
        "ctx:match-height" => Action::MatchHeight,
        "ctx:match-area" => Action::MatchArea,
        "ctx:arr:fit" => Action::Arrange(Layout::Fit),
        "ctx:justify" => Action::Arrange(Layout::Justify),
        "ctx:pack" => Action::Arrange(Layout::Pack),
        "ctx:stack" => Action::Arrange(Layout::Stack),
        "ctx:sort:color" => Action::Arrange(Layout::Color),
        "ctx:sort:name" => Action::Arrange(Layout::Name),
        "ctx:sort:addition" => Action::Arrange(Layout::Addition),
        "ctx:sort:random" => Action::Arrange(Layout::Random),
        "ctx:sort:reverse" => Action::Arrange(Layout::Reverse),
        "ctx:front" => Action::BringToFront,
        "ctx:back" => Action::SendToBack,
        "ctx:lock" => Action::ToggleLock,
        "ctx:delete" => Action::Delete,
        "ctx:import" => Action::ImportMedia,
        "ctx:add-url" => Action::AddMediaUrl,
        "ctx:capture" => Action::CaptureRegion,
        "ctx:add:text" => Action::Tool(Tool::Text),
        "ctx:add:note" => Action::Tool(Tool::Note),
        "ctx:add:swatch" => Action::Tool(Tool::Swatch),
        "ctx:add:chip" => Action::Tool(Tool::Chip),
        "ctx:add:table" => Action::Tool(Tool::Table),
        "ctx:add:sticker" => Action::Tool(Tool::Sticker),
        "ctx:add:eyedropper" => Action::Tool(Tool::Eyedropper),
        "ctx:add:frame" => Action::Tool(Tool::Frame),
        "ctx:add:page" => Action::Tool(Tool::Page),
        "ctx:paste" => Action::Paste,
        "ctx:comments" => Action::BoardComments,
        "ctx:fit" => Action::FitAll,
        "ctx:settings" => Action::OpenSettings,
        "ctx:shortcuts" => Action::OpenShortcuts,

        // Selection bar
        "sel:comments" => Action::OpenComments,
        "sel:properties" => Action::OpenProperties,
        "sel:lock" => Action::ToggleLock,
        "sel:replace" => Action::ReplaceMedia,
        "sel:raw-size" => Action::RawSize,
        "sel:ratio" => Action::ToggleRatio,
        "sel:crop" => Action::Crop,
        "sel:grayscale" => Action::ToggleGrayscale,
        "sel:pixel-sharp" => Action::PixelArtSharp,
        "sel:flip-h" => Action::FlipHorizontal,
        "sel:flip-v" => Action::FlipVertical,
        "sel:rotate-left" => Action::RotateLeft,
        "sel:rotate-right" => Action::RotateRight,
        "sel:reset-crop" => Action::ResetCrop,
        "sel:reset-rotation" => Action::ResetRotation,
        "sel:match-width" => Action::MatchWidth,
        "sel:match-height" => Action::MatchHeight,
        "sel:match-area" => Action::MatchArea,
        "sel:group" => Action::Group,
        "sel:ungroup" => Action::Ungroup,
        "sel:detach-ink" => Action::DetachInk,
        "sel:attach-ink" => Action::ToggleAttachInk,
        "sel:pen-style:fine-liner" => Action::PenPreset(ref_core::ink::PenPreset::FineLiner),
        "sel:pen-style:brush" => Action::PenPreset(ref_core::ink::PenPreset::Brush),
        "sel:pen-style:marker" => Action::PenPreset(ref_core::ink::PenPreset::Marker),
        "sel:more:duplicate" => Action::Duplicate,
        "sel:more:front" => Action::BringToFront,
        "sel:more:back" => Action::SendToBack,
        "sel:more:delete" => Action::Delete,
        "sel:arrange:sort:color" => Action::Arrange(Layout::Color),
        "sel:arrange:sort:name" => Action::Arrange(Layout::Name),
        "sel:arrange:sort:addition" => Action::Arrange(Layout::Addition),
        "sel:arrange:sort:random" => Action::Arrange(Layout::Random),
        "sel:arrange:sort:reverse" => Action::Arrange(Layout::Reverse),

        // Settings
        "settings:free-space" => Action::ReleaseImageCache,

        // Properties
        "properties:replace" => Action::ReplaceMedia,
        "properties:source" => Action::OpenSourceUrl,
        "properties:mode:snap" => Action::SnapToGrid,
        "properties:mode:gray" => Action::CanvasGrayscale,
        "properties:mode:lock-cam" => Action::LockCamera,

        _ => return None,
    })
}

/// Non-action UI node IDs that are forbidden under `Capabilities::web_editor()`.
const FORBIDDEN_IDS: &[&str] = &[
    "menu:top:help",
    "menu:sub:file:recent",
    "menu:sub:file:templates",
    "menu:sub:file:export",
    "topbar:waiting-home",
    "empty:foot",
    "setting:showComments",
    "setting:libraryFolder",
    "setting:syncConnection",
    "setting:syncRelayUrl",
    "settings:row:libraryFolder",
    "settings:row:account",
    "settings:sign-in",
    "settings:sign-out",
    "settings:export",
    "settings:import",
    "sel:table:header-row",
    "sel:table:header-col",
    "sel:table:add-row",
    "sel:table:del-row",
    "sel:table:add-col",
    "sel:table:del-col",
];

fn assert_no_disallowed_panel_open(core: &Core, context: &str) {
    // `Panel::Gallery` is a stateless debug widget showcase that always builds when asked directly;
    // every other excluded panel is stateful and must stay `None` under `web_editor()`.
    for panel in DISALLOWED_PANELS {
        if panel == Panel::Gallery {
            continue;
        }
        assert!(
            core.panel(panel).is_none(),
            "disallowed panel {panel:?} opened during {context}",
        );
    }
}

fn verify_panel_tree(label: &str, panel: Panel, node: &Node) {
    assert!(EDITOR_PANELS.contains(&panel), "{label}: panel {panel:?} not in EDITOR_PANELS");
    assert_clean_dividers(node);
    let caps = Capabilities::web_editor();
    let mut nodes = Vec::new();
    walk_nodes(node, &mut nodes);
    for n in nodes {
        assert!(
            !FORBIDDEN_IDS.contains(&n.id.as_str()),
            "{label}: forbidden node id `{}` present under web_editor()",
            n.id,
        );
        if let Some(action) = action_for_node(&n.id) {
            assert!(
                caps.allows(action),
                "{label}: node `{}` maps to {action:?} which web_editor() refuses",
                n.id,
            );
        }
    }
}

/// Build every dumped editor panel state (matching `examples/dump_panels.rs`) and additional
/// sub-states (all menu categories/submenus, all settings tabs + advanced, table selection, etc.).
fn all_editor_states() -> Vec<(String, Panel, Box<dyn Fn() -> Core>)> {
    let mut states: Vec<(String, Panel, Box<dyn Fn() -> Core>)> = vec![
        ("editor-dock".into(), Panel::Dock, Box::new(editor_core)),
        ("editor-dock-draw".into(), Panel::Dock, Box::new(|| {
            let mut c = editor_core();
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Ui(Panel::Dock, "dock:draw:trigger".into(), Value::Click), &ui);
            c
        })),
        ("editor-topBar".into(), Panel::TopBar, Box::new(editor_core)),
        ("editor-camera".into(), Panel::Camera, Box::new(editor_core)),
        ("editor-empty".into(), Panel::Empty, Box::new(|| {
            let mut c = editor_core();
            c.dispatch(Event::Open(Board::from_items("Empty", Vec::new(), 1).unwrap()), &Default::default());
            c
        })),
        ("editor-selection-image".into(), Panel::Selection, Box::new(|| {
            let mut c = editor_core();
            fixtures::select_named(&mut c, &[fixtures::HERO]);
            c
        })),
        ("editor-selection-multi".into(), Panel::Selection, Box::new(|| {
            let mut c = editor_core();
            fixtures::select_named(&mut c, &[fixtures::ART[0].0, fixtures::ART[1].0]);
            c
        })),
        ("editor-selection-pen".into(), Panel::Selection, Box::new(|| {
            let mut c = editor_core();
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::DrawMode(tool::DrawMode::Pen)), &ui);
            c
        })),
        ("editor-selection-attached-ink".into(), Panel::Selection, Box::new(|| {
            let mut c = editor_core();
            let mut image = fixtures::item("image", ref_editor::Kind::Image, 0., 0.);
            let mut stroke = fixtures::item("stroke", ref_editor::Kind::Path, 0., 0.);
            image.group = Some("ink-image".into());
            stroke.group = image.group.clone();
            stroke.points = vec![[0., 0.], [20., 10.]];
            c.dispatch(Event::Open(Board::from_items("Ink", vec![image, stroke], 1).unwrap()), &Default::default());
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::SelectAll), &ui);
            c
        })),
        ("editor-selection-note".into(), Panel::Selection, Box::new(|| {
            let mut c = editor_core();
            fixtures::select_named(&mut c, &["Lighting direction"]);
            c
        })),
        ("editor-selection-table".into(), Panel::Selection, Box::new(|| {
            let mut c = editor_core();
            let mut tbl = tool::place(Tool::Table, [200., 200.], 1., 0).unwrap();
            tbl.id = "tbl-1".into();
            c.dispatch(Event::Open(Board::from_items("Tables", vec![tbl], 1).unwrap()), &Default::default());
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::SelectAll), &ui);
            c
        })),
        ("editor-contextMenu-item".into(), Panel::ContextMenu, Box::new(|| {
            let mut c = editor_core();
            let [hx, hy] = hero_screen_center(&c);
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Ui(Panel::ContextMenu, format!("ctx:open:{hx:.0},{hy:.0}"), Value::Click), &ui);
            c
        })),
        ("editor-contextMenu-multi".into(), Panel::ContextMenu, Box::new(|| {
            let mut c = editor_core();
            fixtures::select_named(&mut c, &[fixtures::ART[0].0, fixtures::ART[1].0]);
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:120,350".into(), Value::Click), &ui);
            c
        })),
        ("editor-contextMenu-canvas".into(), Panel::ContextMenu, Box::new(|| {
            let mut c = editor_core();
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:10,10".into(), Value::Click), &ui);
            c
        })),
        ("editor-properties".into(), Panel::Properties, Box::new(|| {
            let mut c = editor_core();
            fixtures::select_named(&mut c, &[fixtures::HERO]);
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::OpenProperties), &ui);
            c
        })),
        ("editor-properties-multi".into(), Panel::Properties, Box::new(|| {
            let mut c = editor_core();
            fixtures::select_named(&mut c, &[fixtures::ART[0].0, fixtures::ART[1].0]);
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::OpenProperties), &ui);
            c
        })),
        ("editor-properties-text".into(), Panel::Properties, Box::new(|| {
            let mut c = editor_core();
            fixtures::select_named(&mut c, &["Lighting direction"]);
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::OpenProperties), &ui);
            c
        })),
        ("editor-layers".into(), Panel::Layers, Box::new(|| {
            let mut c = editor_core();
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::ToggleLayers), &ui);
            c
        })),
        ("editor-importMedia".into(), Panel::ImportMedia, Box::new(|| {
            let mut c = editor_core();
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::ImportMedia), &ui);
            c
        })),
        ("editor-importMedia-url".into(), Panel::ImportMedia, Box::new(|| {
            let mut c = editor_core();
            let ui = c.ui_state(false, false);
            c.dispatch(Event::Run(Action::AddMediaUrl), &ui);
            c
        })),
    ];

    for cat in ["file", "edit", "insert", "object", "view"] {
        let cat_s = cat.to_owned();
        states.push((
            format!("editor-mainMenu-{cat}"),
            Panel::MainMenu,
            Box::new(move || {
                let mut c = editor_core();
                fixtures::select_named(&mut c, &[fixtures::HERO]);
                let ui = c.ui_state(false, false);
                c.dispatch(Event::Ui(Panel::MainMenu, format!("menu:top:{cat_s}"), Value::Click), &ui);
                c
            }),
        ));
    }

    for (cat, sub) in [
        ("object", "arrange"),
        ("object", "align"),
        ("object", "equal"),
        ("object", "layout"),
        ("object", "image"),
        ("view", "filter"),
    ] {
        let cat_s = cat.to_owned();
        let sub_s = sub.to_owned();
        states.push((
            format!("editor-mainMenu-{cat}-{sub}"),
            Panel::MainMenu,
            Box::new(move || {
                let mut c = editor_core();
                fixtures::select_named(&mut c, &[fixtures::HERO]);
                let ui = c.ui_state(false, false);
                c.dispatch(Event::Ui(Panel::MainMenu, format!("menu:top:{cat_s}"), Value::Click), &ui);
                c.dispatch(Event::Ui(Panel::MainMenu, format!("menu:sub:{cat_s}:{sub_s}"), Value::Click), &ui);
                c
            }),
        ));
    }

    for (tab, page) in [
        ("general", None),
        ("look", None),
        ("canvas", None),
        ("canvas", Some("behaviour")),
        ("canvas", Some("view-tools")),
        ("images", None),
        ("account", None),
        ("account", Some("backup")),
    ] {
        let content = format!("settings:content:{}", page.unwrap_or(tab));
        states.push((
            format!("editor-settings-{}", page.unwrap_or(tab)),
            Panel::Settings,
            Box::new(move || {
                let mut c = editor_core();
                let ui = c.ui_state(false, false);
                c.dispatch(Event::Run(Action::OpenSettings), &ui);
                c.dispatch(Event::Ui(Panel::Settings, "settings:nav".into(), Value::Text(tab.into())), &ui);
                if let Some(page) = page {
                    c.dispatch(Event::Ui(Panel::Settings, format!("settings:page:{page}"), Value::Click), &ui);
                }
                assert!(c.panel(Panel::Settings).unwrap().find(&content).is_some(), "missing {content}");
                c
            }),
        ));
    }

    states
}

#[test]
fn editor_panel_list_partitions_all_panels() {
    assert_eq!(EDITOR_PANELS.len() + DISALLOWED_PANELS.len(), Panel::NAMES.len());
    for panel in EDITOR_PANELS {
        assert!(!DISALLOWED_PANELS.contains(&panel));
    }
}

#[test]
fn every_dumped_editor_panel_has_no_disallowed_actions_or_target_panels() {
    for (label, panel, make) in all_editor_states() {
        let core = make();
        let tree = core
            .panel(panel)
            .unwrap_or_else(|| panic!("{label}: expected panel {panel:?} to be present"));
        verify_panel_tree(&label, panel, &tree);
        assert_no_disallowed_panel_open(&core, &label);

        // Clicking every interactive leaf in this panel must neither open an unsupported panel
        // nor leave the open board.
        let mut nodes = Vec::new();
        walk_nodes(&tree, &mut nodes);
        let ids: Vec<String> = nodes.into_iter().map(|n| n.id.clone()).collect();
        for id in ids {
            let mut probe = make();
            let ui = probe.ui_state(false, false);
            probe.dispatch(Event::Ui(panel, id.clone(), Value::Click), &ui);
            assert_no_disallowed_panel_open(&probe, &format!("{label} clicking `{id}`"));
            assert!(
                probe.board().is_some(),
                "{label}: clicking `{id}` left the board",
            );
        }
    }
}

#[test]
fn web_editor_omits_specific_unsupported_entries_and_blocks_shortcuts() {
    let mut core = editor_core();

    // Dock keeps edit tools & import, omits table.
    let dock = core.panel(Panel::Dock).expect("dock present");
    assert!(dock.find("dock:note").is_some());
    assert!(dock.find("dock:import").is_some());
    assert!(dock.find("dock:table").is_none());
    assert!(dock.find("dock:eyedropper").is_some());

    // TopBar keeps menu, editable title, save status, layers, focus; omits boards, comments, overlay, versions, share.
    let topbar = core.panel(Panel::TopBar).expect("topbar present");
    assert!(topbar.find("topbar:menu").is_some());
    assert!(topbar.find("topbar:save").is_none(), "a settled save shows no label");
    assert!(topbar.find("topbar:layers").is_some());
    assert!(topbar.find("topbar:focus").is_some());
    assert!(matches!(
        topbar.find("topbar:title").unwrap().widget,
        Widget::Field { disabled: false, .. }
    ));
    for forbidden in ["topbar:boards", "topbar:comments", "topbar:comments:unread", "topbar:overlay", "topbar:versions", "topbar:share", "topbar:share:live"] {
        assert!(topbar.find(forbidden).is_none(), "editor topbar should omit {forbidden}");
    }

    // Camera keeps undo & redo.
    let cam = core.panel(Panel::Camera).expect("camera present");
    assert!(cam.find("camera:undo").is_some());
    assert!(cam.find("camera:redo").is_some());

    // Main menu omits Help category entirely (no shortcuts, updates, or about).
    let menu = core.panel(Panel::MainMenu).expect("main menu present");
    assert!(menu.find("menu:top:help").is_none());
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:help".into(), Value::Click), &ui);
    assert!(core.panel(Panel::MainMenu).unwrap().find("menu:dropdown").is_none());

    // Keyboard shortcuts for disallowed panels/tools are blocked (New Tab / New Board / ImportFile / Overlay are disallowed).
    for spec in ["?", "f1", "alt+c", "b", "shift+mod+n", "mod+k", "shift+alt+mod+n", "mod+l", "mod+y"] {
        let chord = keys::parse_for(spec, Platform::Mac).unwrap();
        let ui = core.ui_state(false, false);
        assert!(
            core.dispatch(Event::Key(chord), &ui).is_empty(),
            "shortcut `{spec}` should do nothing under web_editor()",
        );
        assert_no_disallowed_panel_open(&core, &format!("shortcut {spec}"));
        assert_eq!(core.tool(), Tool::Select);
    }

    let chord = keys::parse_for("i", Platform::Mac).unwrap();
    let effects = core.dispatch(Event::Key(chord), &core.ui_state(false, false));
    assert!(effects.iter().any(|effect| matches!(effect, ref_core::Effect::PickScreenColor { .. })));
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::Tool(Tool::Select)), &ui);

    // `mod+n` creates a new text and begins editing when editing is enabled.
    let mod_n = keys::parse_for("mod+n", Platform::Mac).unwrap();
    let ui = core.ui_state(false, false);
    let fx = core.dispatch(Event::Key(mod_n.clone()), &ui);
    assert!(
        fx.iter().any(|e| matches!(e, ref_core::Effect::BeginEdit(_))),
        "shortcut `mod+n` should begin text editing under web_editor(), got {fx:?}",
    );
    assert_no_disallowed_panel_open(&core, "shortcut mod+n");

    // Under a read-only viewer capability profile, `mod+n` remains blocked.
    let mut viewer = Core::new(Box::new(MemStore::default()), 1);
    viewer.set_capabilities(Capabilities::viewer());
    viewer.dispatch(Event::Open(Board::from_items("View", vec![], 1).unwrap()), &Default::default());
    let viewer_ui = viewer.ui_state(false, false);
    assert!(
        viewer.dispatch(Event::Key(mod_n), &viewer_ui).is_empty(),
        "shortcut `mod+n` should be blocked under viewer()",
    );
}

#[test]
fn web_editor_escape_and_close_buttons_never_leave_the_board() {
    let mut core = editor_core();

    for action in [Action::OpenSettings, Action::ToggleLayers, Action::ImportMedia] {
        let ui = core.ui_state(false, false);
        core.dispatch(Event::Run(action), &ui);
        let ui = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ClosePopover), &ui);
        assert!(core.board().is_some(), "Esc after {action:?} left the board");
        assert_no_disallowed_panel_open(&core, &format!("Esc after {action:?}"));
    }

    // Waiting-for-access state: Esc never drops the waiting screen and topbar omits "Your boards".
    fixtures::share_guest_waiting(&mut core);
    let top = core.panel(Panel::TopBar).expect("waiting topbar");
    assert!(top.find("topbar:waiting-home").is_none());
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::ClosePopover), &ui);
    assert!(core.waiting_for_access());
    assert_no_disallowed_panel_open(&core, "Esc while waiting");
}

#[test]
fn selection_bar_bold_italic_underline_act_on_text_selection_while_editing() {
    let mut core = editor_core();
    let mut note = tool::place(Tool::Note, [200., 200.], 1., 0).unwrap();
    note.id = "note-edit".into();
    note.text = "Hello world".into();
    core.dispatch(Event::Open(Board::from_items("Notes", vec![note], 1).unwrap()), &Default::default());
    let ui = core.ui_state(false, false);
    core.dispatch(Event::Run(Action::SelectAll), &ui);
    assert_eq!(core.selection(), &["note-edit".to_string()]);

    // Enter text editing and select "world" (chars 6..11).
    let ui = core.ui_state(false, false);
    core.dispatch(Event::TextStart, &ui);
    core.dispatch(Event::TextSelection(6..11), &core.ui_state(false, true));
    assert_eq!(core.text_selection(), Some(6..11));

    // Toggle bold, italic and underline via the selection bar.
    for id in ["sel:bold", "sel:italic", "sel:underline"] {
        let ui = core.ui_state(false, true);
        core.dispatch(Event::Ui(Panel::Selection, id.into(), Value::Click), &ui);
    }

    let updated = core.board().unwrap().get("note-edit").unwrap();
    let outside = edit::summarize_range(updated, Some(0..5));
    let inside = edit::summarize_range(updated, Some(6..11));
    assert!(!outside.bold && !outside.italic && !outside.underline, "unselected prefix must stay plain");
    assert!(inside.bold && inside.italic && inside.underline, "selected range must become bold/italic/underline");

    // Selection bar buttons reflect the active `core.text_selection()` range.
    let bar_inside = core.panel(Panel::Selection).expect("selection bar visible while editing");
    for id in ["sel:bold", "sel:italic", "sel:underline"] {
        assert!(
            matches!(bar_inside.find(id).unwrap().widget, Widget::IconButton { selected: true, .. }),
            "{id} should reflect selected range style",
        );
    }

    core.dispatch(Event::TextSelection(0..5), &core.ui_state(false, true));
    let bar_outside = core.panel(Panel::Selection).expect("selection bar visible");
    for id in ["sel:bold", "sel:italic", "sel:underline"] {
        assert!(
            matches!(bar_outside.find(id).unwrap().widget, Widget::IconButton { selected: false, .. }),
            "{id} should reflect unselected prefix style",
        );
    }
}

#[test]
fn disabled_panel_handlers_ignore_ui_events_under_web_editor_capabilities() {
    let mut core = Core::new(Box::new(MemStore::default()), 1);
    core.set_capabilities(Capabilities::web_editor());
    let board = Board::from_items("Gated", vec![], 1).unwrap();
    core.dispatch(Event::Open(board), &Default::default());
    let state = core.ui_state(false, false);

    for (panel, id) in [
        (Panel::Library, "library:new"),
        (Panel::Versions, "versions:save"),
        (Panel::Lan, "lan:join"),
        (Panel::Shortcuts, "shortcuts:reset-all"),
        (Panel::About, "about:done"),
        (Panel::Comments, "comments:send"),
        (Panel::ItemComments, "comments:send"),
        (Panel::Table, "table:add-row"),
    ] {
        let fx = core.dispatch(Event::Ui(panel, id.into(), Value::Click), &state);
        assert!(fx.is_empty(), "disabled panel {panel:?} ({id}) must ignore Event::Ui, got {fx:?}");
    }
}

#[test]
fn web_editor_layers_drag_reorder_reparent_outdent_and_undo() {
    let mut core = Core::new(Box::new(MemStore::default()), 7);
    core.set_platform(Platform::Mac);
    core.set_device(Box::new(FixedDevice));
    let state = core.ui_state(false, false);
    core.dispatch(Event::Viewport([0., 0., 1600., 1000.]), &state);

    let mut a = tool::place(Tool::Note, [0., 0.], 1., 0).unwrap();
    a.id = "a".into();
    a.z = 10.;
    let mut b = tool::place(Tool::Note, [0., 80.], 1., 0).unwrap();
    b.id = "b".into();
    b.z = 20.;
    let mut c = tool::place(Tool::Note, [0., 160.], 1., 0).unwrap();
    c.id = "c".into();
    c.z = 30.;

    let mut board = Board::from_items("LayersDrag", vec![a, b, c], 1).unwrap();
    board
        .commit(ref_editor::Command::PutGroups {
            groups: BTreeMap::from([(
                "g1".into(),
                ref_editor::Group { name: "Group 1".into(), ..Default::default() },
            )]),
        })
        .unwrap();
    core.dispatch(Event::Open(board), &state);
    core.set_capabilities(Capabilities::web_editor());
    core.dispatch(Event::Run(Action::ToggleLayers), &state);

    let ui = core.ui_state(false, false);

    // 1. Reorder: move bottom item `a` (z=10) above top item `c` (z=30).
    let z_before = core.board().unwrap().get("a").unwrap().z;
    core.dispatch(Event::Ui(Panel::Layers, "layers:reorder:a:c".into(), Value::Click), &ui);
    let z_after = core.board().unwrap().get("a").unwrap().z;
    assert!(z_after > 30., "reorder should lift a above c, got z={z_after}");

    // Undo restores original z.
    core.dispatch(Event::Run(Action::Undo), &ui);
    assert_eq!(core.board().unwrap().get("a").unwrap().z, z_before);

    // 2. Reparent into group `g1`.
    core.dispatch(Event::Ui(Panel::Layers, "layers:reparent:a:group:g1".into(), Value::Click), &ui);
    assert_eq!(core.board().unwrap().get("a").unwrap().group.as_deref(), Some("g1"));

    // 3. Outdent back to root.
    core.dispatch(Event::Ui(Panel::Layers, "layers:reparent:a:root".into(), Value::Click), &ui);
    assert_eq!(core.board().unwrap().get("a").unwrap().group.as_deref(), None);

    // Undo returns `a` to `g1`, then second undo removes it from `g1`.
    core.dispatch(Event::Run(Action::Undo), &ui);
    assert_eq!(core.board().unwrap().get("a").unwrap().group.as_deref(), Some("g1"));
    core.dispatch(Event::Run(Action::Undo), &ui);
    assert_eq!(core.board().unwrap().get("a").unwrap().group.as_deref(), None);
}
