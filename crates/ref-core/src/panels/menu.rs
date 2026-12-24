//! Expanded application menubar and dropdowns (`19-main-menu.html`).
//!
//! Covers all 6 top-level categories (`File`, `Edit`, `Insert`, `Object`, `View`, `Help`) and their
//! submenus. Commands for features not yet implemented are rendered disabled, never hidden.
use crate::action::{self, Action};
use crate::i18n::{tr, tr_key, tr_str};
use crate::panels::context::raw_dims;
use crate::settings;
use crate::tool::Tool;
use crate::ui::{Node, Value, Widget};
use crate::{Core, Effect, Event, library, media, sync, theme};
use ref_editor::{Kind, Node as BoardNode};

pub(crate) mod pureref;

/// Top-level application menu categories in exact display order.
pub const CATEGORIES: [(&str, &str); 6] = [
    ("file", tr_key("File")),
    ("edit", tr_key("Edit")),
    ("insert", tr_key("Insert")),
    ("object", tr_key("Object")),
    ("view", tr_key("View")),
    ("help", tr_key("Help")),
];

/// The top-level menus for this profile: PureRef's menu-bar layout on the canvas-first desktop, else [`CATEGORIES`].
fn categories(core: &Core) -> &'static [(&'static str, &'static str)] {
    if core.canvas_first() { &pureref::CATEGORIES } else { &CATEGORIES }
}

/// A top-level menu in the native platform menu bar (e.g. macOS).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformMenu {
    pub key: String,
    pub label: String,
    pub items: Vec<PlatformMenuItem>,
}

/// One entry in a native platform menu or submenu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformMenuItem {
    Separator,
    Submenu {
        key: String,
        label: String,
        disabled: bool,
        items: Vec<PlatformMenuItem>,
    },
    Command {
        id: String,
        label: String,
        shortcut: Option<String>,
        checked: bool,
        disabled: bool,
    },
}

/// Convert the core's menu model into native platform menus.
///
/// When `macos_layout` is true, `Settings…`, `Check for updates…`, and `About MiRef` are omitted
/// from `File` and `Help` so the macOS shell can place them in the standard application menu.
pub fn platform_menus(core: &Core, macos_layout: bool, editing_text: bool) -> Vec<PlatformMenu> {
    let state = core.ui_state(true, editing_text);
    categories(core)
        .iter()
        .copied()
        .filter(|(key, _)| category_visible(core, key))
        .filter_map(|(key, label)| {
            let rows = dropdown_rows(core, &state, key, None);
            let items = convert_platform_items(core, &state, rows, macos_layout);
            if items.is_empty() {
                None
            } else {
                Some(PlatformMenu {
                    key: key.to_owned(),
                    label: tr_str(label).into_owned(),
                    items,
                })
            }
        })
        .collect()
}

fn convert_platform_items(
    core: &Core,
    state: &action::State,
    rows: Vec<Node>,
    macos_layout: bool,
) -> Vec<PlatformMenuItem> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if macos_layout && matches!(row.id.as_str(), "menu:file:settings" | "menu:help:updates" | "menu:help:about") {
            continue;
        }
        match row.widget {
            Widget::Divider => {
                if !out.is_empty() && !matches!(out.last(), Some(PlatformMenuItem::Separator)) {
                    out.push(PlatformMenuItem::Separator);
                }
            }
            Widget::Slider { .. } => {}
            Widget::Button { label, shortcut, selected, disabled, .. } => {
                if let Some(rest) = row.id.strip_prefix("menu:sub:")
                    && let Some((cat, sub)) = rest.split_once(':')
                {
                    let sub_rows = submenu_items(core, state, cat, sub);
                    let items = convert_platform_items(core, state, sub_rows, macos_layout);
                    out.push(PlatformMenuItem::Submenu {
                        key: sub.to_owned(),
                        label,
                        disabled,
                        items,
                    });
                } else {
                    out.push(PlatformMenuItem::Command {
                        id: row.id,
                        label,
                        shortcut,
                        checked: selected,
                        disabled,
                    });
                }
            }
            _ => {}
        }
    }
    while matches!(out.last(), Some(PlatformMenuItem::Separator)) {
        out.pop();
    }
    out
}

/// Map a main-menu item id to its underlying [`Action`], when it corresponds to one.
pub fn action_for_id(id: &str) -> Option<Action> {
    use crate::arrange::Layout;
    Some(match id {
        "menu:file:new" => Action::NewBoard,
        "menu:file:library" => Action::OpenLibrary,
        "menu:file:open" => Action::ImportFile,
        "menu:file:new-tab" => Action::NewTab,
        "menu:file:close-tab" => Action::CloseTab,
        "menu:file:move-tab-window" => Action::MoveTabToNewWindow,
        "menu:view:next-tab" => Action::NextTab,
        "menu:view:prev-tab" => Action::PrevTab,
        "menu:file:save" => Action::SaveBoardFile,
        "menu:file:save-as" => Action::SaveBoardAs,
        "menu:file:save-copy" => Action::SaveBoardCopy,
        "menu:file:versions" => Action::VersionHistory,
        "menu:file:share" => Action::Share,
        "menu:file:lan" => Action::LanSync,
        "menu:file:clean-media" => Action::CleanUnusedMedia,
        "menu:file:settings" => Action::OpenSettings,
        "menu:file:most-recent" => Action::OpenMostRecent,
        "menu:file:location" => Action::OpenSceneLocation,
        "menu:file:rename" => Action::RenameBoard,
        "menu:images:manage" => Action::ManageImages,
        "menu:images:relink" => Action::RelinkMissingImages,
        "menu:edit:copy-image" => Action::CopyAsImage,
        "menu:edit:copy-file" => Action::CopyAsFile,
        "menu:edit:note" => Action::NewText,
        "menu:mode:transparent" => Action::TransparentToMouse,
        "menu:canvas:pack-optimize" => Action::PackAllAndOptimize,
        "menu:window:maximize" => Action::Maximize,
        "menu:window:minimize" => Action::Minimize,
        "menu:window:resize" => Action::ResizeToSelection,
        "menu:window:lock" => Action::LockWindow,
        "menu:window:new" => Action::NewWindow,
        "menu:export:png" => Action::ExportPng,
        "menu:export:svg" => Action::ExportSvg,
        "menu:export:pur" => Action::ExportPur,
        "menu:export:selection" => Action::ExportSelection,
        "menu:export:folder" => Action::ExportBoardFolder,
        "menu:export:media" => Action::ExportMedia,
        "menu:export:images" => Action::ExportImagesDialog,
        "menu:export:scene" => Action::ExportSceneDialog,
        "menu:export:pur-legacy" => Action::ExportPurLegacy,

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
        "menu:insert:rectangle" => Action::Tool(Tool::Rectangle),
        "menu:insert:ellipse" => Action::Tool(Tool::Ellipse),
        "menu:insert:frame" => Action::Tool(Tool::Frame),
        "menu:insert:page" => Action::Tool(Tool::Page),
        "menu:insert:sticker" => Action::Tool(Tool::Sticker),
        "menu:insert:draw" => Action::Tool(Tool::Draw),
        "menu:insert:connector" => Action::Tool(Tool::Connector),
        "menu:insert:eyedropper" => Action::Tool(Tool::Eyedropper),

        "menu:obj:properties" => Action::OpenProperties,
        "menu:obj:comments" => Action::OpenComments,
        "menu:obj:edit" => Action::EditText,
        "menu:obj:group" => Action::Group,
        "menu:obj:ungroup" => Action::Ungroup,
        "menu:obj:parent" => Action::ParentItems,
        "menu:obj:detach-ink" => Action::DetachInk,
        "menu:obj:lock" => Action::ToggleLock,
        "menu:obj:rename" => Action::RenameSelection,
        "menu:obj:group-lock" => Action::ToggleGroupLock,
        "menu:obj:front" => Action::BringToFront,
        "menu:obj:forward" => Action::BringForward,
        "menu:obj:backward" => Action::SendBackward,
        "menu:obj:back" => Action::SendToBack,

        "menu:arr:fit" => Action::Arrange(Layout::Fit),
        "menu:arr:justify" => Action::Arrange(Layout::Justify),
        "menu:arr:pack" => Action::Arrange(Layout::Pack),
        "menu:arr:grid" => Action::Arrange(Layout::Grid),
        "menu:arr:row" => Action::Arrange(Layout::Row),
        "menu:arr:column" => Action::Arrange(Layout::Column),
        "menu:arr:name" => Action::Arrange(Layout::Name),
        "menu:arr:path" => Action::Arrange(Layout::Path),
        "menu:arr:order" => Action::Arrange(Layout::Order),
        "menu:arr:addition" => Action::Arrange(Layout::Addition),
        "menu:arr:random" => Action::Arrange(Layout::Random),
        "menu:arr:inside" => Action::Arrange(Layout::Inside),
        "menu:sort:color" => Action::Arrange(Layout::Color),
        "menu:sort:name" => Action::Arrange(Layout::Name),
        "menu:sort:addition" => Action::Arrange(Layout::Addition),
        "menu:sort:random" => Action::Arrange(Layout::Random),
        "menu:sort:reverse" => Action::Arrange(Layout::Reverse),
        "menu:align:left" => Action::Arrange(Layout::Left),
        "menu:align:right" => Action::Arrange(Layout::Right),
        "menu:align:top" => Action::Arrange(Layout::Top),
        "menu:align:bottom" => Action::Arrange(Layout::Bottom),
        "menu:align:center-h" => Action::Arrange(Layout::CenterH),
        "menu:align:center-v" => Action::Arrange(Layout::CenterV),
        "menu:align:stack" => Action::Arrange(Layout::Stack),
        "menu:align:dist-h" => Action::Arrange(Layout::DistributeH),
        "menu:align:dist-v" => Action::Arrange(Layout::DistributeV),
        "menu:align:eq-size" | "menu:eq:size" => Action::Arrange(Layout::Size),
        "menu:align:eq-width" | "menu:eq:width" => Action::Arrange(Layout::Width),
        "menu:align:eq-height" | "menu:eq:height" => Action::Arrange(Layout::Height),
        "menu:align:eq-area" | "menu:eq:area" => Action::Arrange(Layout::Area),
        "menu:align:eq-scale" | "menu:eq:scale" => Action::Arrange(Layout::Scale),
        "menu:align:eq-from-first" | "menu:eq:from-first" => Action::NormalizeFromFirst,

        "menu:img:raw" => Action::RawSize,
        "menu:img:ratio" => Action::ToggleRatio,
        "menu:img:crop" => Action::Crop,
        "menu:img:reset-crop" => Action::ResetCrop,
        "menu:img:replace" => Action::ReplaceMedia,
        "menu:img:source" => Action::OpenSourceUrl,
        "menu:img:grayscale" => Action::ToggleGrayscale,
        "menu:img:nearest" => Action::PixelArtSharp,
        "menu:img:flip-h" => Action::FlipHorizontal,
        "menu:img:flip-v" => Action::FlipVertical,
        "menu:img:rotate-left" => Action::RotateLeft,
        "menu:img:rotate-right" => Action::RotateRight,
        "menu:img:reset-rotation" => Action::ResetRotation,
        "menu:img:match-width" => Action::MatchWidth,
        "menu:img:match-height" => Action::MatchHeight,
        "menu:img:match-area" => Action::MatchArea,
        "menu:img:reset" => Action::ResetTransform,

        "menu:view:fit-board" => Action::FitSelection,
        "menu:view:fit-all" => Action::FitAll,
        "menu:view:actual" => Action::ActualSize,
        "menu:view:reset" => Action::ResetCamera,
        "menu:view:zoom-in" => Action::ZoomIn,
        "menu:view:zoom-out" => Action::ZoomOut,
        "menu:view:layers" => Action::ToggleLayers,
        "menu:view:comments" => Action::BoardComments,
        "menu:view:minimap" => Action::ToggleMinimap,
        "menu:view:pin-toolbars" => Action::PinToolbars,
        "menu:view:focus" => Action::FocusMode,
        "menu:view:overlay" => Action::OverlayMode,
        "menu:view:slideshow" => Action::Slideshow,
        "menu:view:snap" => Action::SnapToGrid,
        "menu:view:flip-h" => Action::FlipView,
        "menu:view:gray" => Action::CanvasGrayscale,
        "menu:view:lock-canvas" => Action::LockCamera,
        "menu:view:top" => Action::AlwaysOnTop,
        "menu:view:bottom" => Action::AlwaysOnBottom,
        "menu:view:top-of" => Action::AlwaysOnTopOf,
        "menu:view:palette" => Action::CommandPalette,
        "menu:view:optimize" => Action::ReleaseImageCache,

        "menu:help:shortcuts" => Action::OpenShortcuts,
        "menu:help:overlay" => Action::OpenHelpOverlay,
        "menu:help:log" => Action::OpenLogViewer,
        "menu:help:updates" => Action::CheckUpdates,
        "menu:help:about" => Action::OpenAbout,
        _ => return None,
    })
}

/// `core.popover` while the menu bar is open with no menu dropped down. Not a category, so
/// `active_category` is `None`, yet `menu_open()` holds and the bar stays.
pub(crate) const BAR_ONLY: &str = "menu:bar";

/// Return the first visible top-level menu category for the current capabilities.
pub(crate) fn first_category(core: &Core) -> Option<&'static str> {
    categories(core).iter().find(|(k, _)| category_visible(core, k)).map(|(k, _)| *k)
}

fn category_visible(core: &Core, cat: &str) -> bool {
    if core.canvas_first() {
        return pureref::category_visible(core, cat);
    }
    match cat {
        "file" => true,
        "edit" => core.caps.edit,
        "insert" => core.caps.edit,
        "object" => core.caps.edit,
        "view" => true,
        "help" => {
            core.caps.allows(Action::OpenShortcuts)
                || core.caps.allows(Action::CheckUpdates)
                || core.caps.allows(Action::OpenAbout)
        }
        _ => false,
    }
}

fn submenu_visible(core: &Core, cat: &str, sub: &str) -> bool {
    if core.canvas_first() {
        return pureref::sub_key(core, cat, sub).is_some();
    }
    match (cat, sub) {
        ("file", "recent") | ("file", "templates") => core.caps.library,
        ("file", "export") => core.caps.export,
        ("object", "arrange" | "align" | "equal" | "layout" | "image") => core.caps.edit,
        ("view", "filter") => true,
        _ => false,
    }
}

/// Return the currently open top-level menu category key, if any.
pub fn active_category(core: &Core) -> Option<&'static str> {
    let rest = core.popover.as_deref()?.strip_prefix("menu:")?;
    let cat = rest.split(':').next()?;
    categories(core).iter().find(|(k, _)| *k == cat && category_visible(core, k)).map(|(k, _)| *k)
}

/// Return the currently open submenu key and its trigger row index within the active dropdown.
pub fn active_submenu(core: &Core) -> Option<(&'static str, usize)> {
    let rest = core.popover.as_deref()?.strip_prefix("menu:")?;
    let (cat, sub) = rest.split_once(':')?;
    if !submenu_visible(core, cat, sub) {
        return None;
    }
    let key = match (cat, sub) {
        _ if core.canvas_first() => pureref::sub_key(core, cat, sub)?,
        ("file", "recent") => "recent",
        ("file", "templates") => "templates",
        ("file", "export") => "export",
        ("object", "arrange") => "arrange",
        ("object", "align") => "align",
        ("object", "equal") => "equal",
        ("object", "layout") => "layout",
        ("object", "image") => "image",
        ("view", "filter") => "filter",
        _ => return None,
    };
    // The trigger index counts the non-divider rows actually shown, which depend on the capabilities.
    let state = core.ui_state(true, false);
    let trigger = format!("menu:sub:{cat}:{key}");
    let index = dropdown_rows(core, &state, cat, Some(key))
        .iter()
        .filter(|row| !matches!(row.widget, Widget::Divider))
        .position(|row| row.id == trigger)?;
    Some((key, index))
}

fn dropdown_rows(core: &Core, state: &action::State, cat: &str, active_sub: Option<&str>) -> Vec<Node> {
    if core.canvas_first() {
        return pureref::dropdown_rows(core, state, cat, active_sub);
    }
    match cat {
        "file" => file_items(core, state, active_sub),
        "edit" => edit_items(core, state),
        "insert" => insert_items(core),
        "object" => object_items(core, state, active_sub),
        "view" => view_items(core, state, active_sub),
        "help" => help_items(core),
        _ => Vec::new(),
    }
}

/// Build the expanded application menubar and active dropdown/submenu tree.
pub fn build(core: &Core) -> Option<Node> {
    let state = core.ui_state(core.popover.is_some(), false);
    let active_cat = active_category(core);
    let active_sub = active_submenu(core).map(|(sub, _)| sub);

    let bar_buttons = categories(core)
        .iter()
        .copied()
        .filter(|(key, _)| category_visible(core, key))
        .map(|(key, label)| {
            Node::leaf(
                format!("menu:top:{key}"),
                Widget::Button {
                    label: tr_str(label).into_owned(),
                    icon: None,
                    shortcut: None,
                    selected: active_cat == Some(key),
                    disabled: false,
                    danger: false,
                    swatch: None,
                },
            )
        })
        .collect();
    let bar = Node::with("menu:bar", Widget::Island { solid: true, gap: theme::SPACE_2 }, bar_buttons);

    let mut children = vec![bar];
    if let Some(cat) = active_cat {
        let rows = dropdown_rows(core, &state, cat, active_sub);
        if !rows.is_empty() {
            children.push(Node::with("menu:dropdown", Widget::Menu, rows));
        }
        if let Some(sub) = active_sub {
            let mut sub_rows = submenu_items(core, &state, cat, sub);
            // A phone shows the submenu in place of its category (one sheet): a first row goes back to it.
            if core.compact && !sub_rows.is_empty() {
                sub_rows.insert(0, item("menu:back", &tr("Back"), Some("chevron-left.svg"), None, false, false, false));
            }
            if !sub_rows.is_empty() {
                let sub_rows = if core.caps.canvas_first { super::context::without_icons(sub_rows) } else { sub_rows };
                children.push(Node::with("menu:submenu", Widget::Menu, sub_rows));
            }
        }
    }

    Some(Node::with("menu", Widget::Stack { gap: theme::SPACE_6 }, children))
}

/// Apply a click or slider adjustment on one of the main menu nodes.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if let Value::Number(n) = value {
        let state = core.ui_state(core.popover.is_some(), false);
        let mut effects = match id {
            "menu:filter:contrast-slider" => {
                let pct = n.round().clamp(0., 200.) as i64;
                core.dispatch(Event::Set("viewContrast".into(), settings::Value::Int(pct)), &state)
            }
            "menu:filter:line-art-slider" => {
                let thresh = n.round().clamp(0., 255.) as i64;
                core.dispatch(Event::Set("viewLineThreshold".into(), settings::Value::Int(thresh)), &state)
            }
            _ => return Vec::new(),
        };
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    if let Some(cat) = id.strip_prefix("menu:top:") {
        if categories(core).iter().any(|(k, _)| *k == cat) && category_visible(core, cat) {
            if active_category(core) == Some(cat) {
                // Folds the menu back up; the bar stays until a click outside or Esc.
                core.popover = Some(BAR_ONLY.into());
            } else {
                core.popover = Some(format!("menu:{cat}"));
            }
            return vec![Effect::View];
        }
        return Vec::new();
    }
    if let Some(sub) = id.strip_prefix("menu:sub:") {
        let Some((cat, sub_key)) = sub.split_once(':') else { return Vec::new() };
        if !submenu_visible(core, cat, sub_key) {
            return Vec::new();
        }
        // Hover and click both open the submenu; clicking an open one never closes it.
        let target = format!("menu:{sub}");
        if core.popover.as_deref() == Some(target.as_str()) {
            return Vec::new();
        }
        core.popover = Some(target);
        return vec![Effect::View];
    }
    // Hovering a plain dropdown row closes the open submenu (rows inside the submenu keep it).
    if id.starts_with("menu:hover:") {
        let (Some(cat), Some(_)) = (active_category(core), active_submenu(core)) else { return Vec::new() };
        let in_submenu = build(core)
            .and_then(|t| t.find("menu:submenu").and_then(|s| s.find(&id["menu:hover:".len()..]).map(|_| ())))
            .is_some();
        if in_submenu {
            return Vec::new();
        }
        core.popover = Some(format!("menu:{cat}"));
        return vec![Effect::View];
    }
    if id == "menu:back" {
        if let Some(cat) = active_category(core) {
            core.popover = Some(format!("menu:{cat}"));
            return vec![Effect::View];
        }
        return Vec::new();
    }
    if let Some(board_id) = id.strip_prefix("menu:recent:open:") {
        core.popover = None;
        if !core.caps.library {
            return Vec::new();
        }
        let mut effects = core.open_or_intent(
            crate::OpenSource::Board(board_id.to_owned()),
            crate::OpenDisposition::Default,
        );
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }

    if id == "menu:file:reveal" {
        core.popover = None;
        return match core.board_id() {
            Some(board) if core.caps.folder_picker => vec![Effect::RevealBoard(board.to_owned()), Effect::View],
            _ => vec![Effect::View],
        };
    }

    let state = core.ui_state(core.popover.is_some(), false);
    core.popover = None;
    let mut effects = match id {
        "menu:recent:clear" => if core.caps.library { library::clear_recent(core) } else { Vec::new() },
        "menu:tpl:hyper-casual" => template(core, "Hyper Casual", "hyper-casual"),
        "menu:tpl:web" => template(core, "Web Direction", "web"),
        "menu:tpl:three-pages" => template(core, "3-page board", "three-pages"),
        "menu:tpl:demo" => template(core, "Demo board", "demo"),
        "menu:insert:import" => {
            if !core.caps.allows(Action::ImportMedia) || sync::read_only(core) {
                Vec::new()
            } else {
                vec![Effect::PickFile {
                    purpose: "add-media".into(),
                    extensions: media::MEDIA_EXTENSIONS.iter().map(|ext| (*ext).to_owned()).collect(),
                }]
            }
        }
        "menu:insert:url" => {
            if sync::read_only(core) {
                Vec::new()
            } else {
                run_if(core, Action::AddMediaUrl, &state)
            }
        }
        "menu:insert:capture" => {
            if sync::read_only(core) {
                Vec::new()
            } else {
                run_if(core, Action::CaptureRegion, &state)
            }
        }
        "menu:filter:normal" => core.dispatch(Event::Set("viewFilter".into(), settings::Value::Text("normal".into())), &state),
        "menu:filter:grayscale" => core.dispatch(Event::Set("viewFilter".into(), settings::Value::Text("grayscale".into())), &state),
        "menu:filter:contrast" => {
            core.popover = Some("menu:view:filter".into());
            core.dispatch(Event::Set("viewFilter".into(), settings::Value::Text("contrast".into())), &state)
        }
        "menu:filter:line-art" => {
            core.popover = Some("menu:view:filter".into());
            core.dispatch(Event::Set("viewFilter".into(), settings::Value::Text("line-art".into())), &state)
        }
        "menu:filter:red" => core.dispatch(Event::Set("viewFilter".into(), settings::Value::Text("red".into())), &state),
        "menu:filter:green" => core.dispatch(Event::Set("viewFilter".into(), settings::Value::Text("green".into())), &state),
        "menu:filter:blue" => core.dispatch(Event::Set("viewFilter".into(), settings::Value::Text("blue".into())), &state),
        "menu:grid:none" | "menu:grid:lines" | "menu:grid:dots" => {
            let mode = id.trim_start_matches("menu:grid:");
            core.dispatch(Event::Set("grid".into(), settings::Value::Text(mode.into())), &state)
        }
        // PureRef's Normalize reference is a radio pair: picking the current choice changes nothing.
        "menu:eq:from-first" | "menu:eq:average" if core.canvas_first() => {
            let from_first = crate::modes::setting(core, "normalizeFromFirst");
            if from_first == (id == "menu:eq:from-first") {
                Vec::new()
            } else {
                run_if(core, Action::NormalizeFromFirst, &state)
            }
        }
        "menu:view:snap" => {
            if !core.caps.allows(Action::SnapToGrid) {
                Vec::new()
            } else {
                let on = core.settings().get("snap") == Some(&settings::Value::Bool(true));
                core.dispatch(Event::Set("snap".into(), settings::Value::Bool(!on)), &state)
            }
        }
        _ => action_for_id(id).map_or_else(Vec::new, |action| run_if(core, action, &state)),
    };
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

/// File-menu starter templates and recent rows route through the tab destination chooser when tabs
/// are enabled, so opening one never replaces the board of the tab the menu was invoked in.
fn template(core: &mut Core, title: &str, slug: &str) -> Vec<Effect> {
    if !core.caps.library {
        return Vec::new();
    }
    core.open_or_intent(
        crate::OpenSource::Template { title: title.into(), template: slug.into() },
        crate::OpenDisposition::Default,
    )
}

fn sc(core: &Core, action: Action) -> Option<String> {
    core.shortcut_display(action)
}

fn file_items(core: &Core, state: &action::State, active_sub: Option<&str>) -> Vec<Node> {
    let has_board = core.board.is_some();
    let caps = core.caps;
    let mut rows = Vec::new();
    if caps.allows(Action::NewBoard) {
        rows.push(item("menu:file:new", &tr("New board"), None, sc(core, Action::NewBoard).as_deref(), false, false, false));
    }
    if caps.allows(Action::OpenLibrary) {
        rows.push(item("menu:file:library", &tr("Your boards…"), None, sc(core, Action::OpenLibrary).as_deref(), false, false, false));
    }
    if caps.allows(Action::ImportFile) {
        rows.push(item("menu:file:open", &tr("Open board…"), None, sc(core, Action::ImportFile).as_deref(), false, false, false));
    }
    // Desktop tabs: Chrome's File commands. The web profiles clear `caps.tabs`, so they omit them.
    if caps.allows(Action::NewTab) {
        rows.push(item("menu:file:new-tab", &tr("New tab"), None, sc(core, Action::NewTab).as_deref(), false, false, false));
    }
    if caps.allows(Action::CloseTab) {
        rows.push(item("menu:file:close-tab", &tr("Close tab"), None, sc(core, Action::CloseTab).as_deref(), false, false, false));
    }
    if caps.allows(Action::MoveTabToNewWindow) {
        rows.push(item("menu:file:move-tab-window", &tr("Move tab to new window"), None, sc(core, Action::MoveTabToNewWindow).as_deref(), false, false, false));
    }
    if caps.library {
        rows.push(sub_item("menu:sub:file:recent", &tr("Open recent"), active_sub == Some("recent"), false));
        rows.push(sub_item("menu:sub:file:templates", &tr("Templates"), active_sub == Some("templates"), false));
    }
    rows.push(Node::leaf("menu:file:sep-1", Widget::Divider));
    if caps.allows(Action::SaveBoardFile) {
        rows.push(item("menu:file:save", &tr("Save board file…"), None, sc(core, Action::SaveBoardFile).as_deref(), false, !has_board, false));
    }
    if caps.allows(Action::SaveBoardAs) {
        rows.push(item("menu:file:save-as", &tr("Save As…"), None, sc(core, Action::SaveBoardAs).as_deref(), false, !has_board, false));
    }
    if caps.allows(Action::SaveBoardCopy) {
        rows.push(item("menu:file:save-copy", &tr("Save a copy…"), None, sc(core, Action::SaveBoardCopy).as_deref(), false, !has_board, false));
    }
    if caps.folder_picker && caps.library {
        rows.push(item("menu:file:reveal", &crate::panels::library::reveal_label(core.platform()), None, None, false, !has_board, false));
    }
    if caps.export {
        rows.push(sub_item("menu:sub:file:export", &tr("Export"), active_sub == Some("export"), !state.has_items));
    }
    rows.push(Node::leaf("menu:file:sep-2", Widget::Divider));
    if caps.allows(Action::VersionHistory) {
        rows.push(item("menu:file:versions", &tr("Version history…"), None, sc(core, Action::VersionHistory).as_deref(), false, !has_board, false));
    }
    if caps.allows(Action::Share) {
        rows.push(item("menu:file:share", &tr("Share…"), None, sc(core, Action::Share).as_deref(), false, !has_board, false));
    }
    if caps.allows(Action::LanSync) {
        rows.push(item("menu:file:lan", &tr("Join a board…"), None, sc(core, Action::LanSync).as_deref(), false, false, false));
    }
    if caps.allows(Action::CleanUnusedMedia) {
        rows.push(item("menu:file:clean-media", &tr("Clean up unused media"), None, sc(core, Action::CleanUnusedMedia).as_deref(), false, !has_board, false));
    }
    rows.push(Node::leaf("menu:file:sep-3", Widget::Divider));
    if caps.allows(Action::OpenSettings) {
        rows.push(item("menu:file:settings", &tr("Settings…"), None, sc(core, Action::OpenSettings).as_deref(), false, false, false));
    }
    trim_dividers(rows)
}

fn edit_items(core: &Core, state: &action::State) -> Vec<Node> {
    if !core.caps.edit {
        return Vec::new();
    }
    let no_copy = !action::enabled(Action::Copy, state);
    let no_cut = !action::enabled(Action::Cut, state);
    let no_paste = !action::enabled(Action::Paste, state);
    let mut rows = vec![
        item("menu:edit:undo", &tr("Undo"), None, sc(core, Action::Undo).as_deref(), false, !state.can_undo, false),
        item("menu:edit:redo", &tr("Redo"), None, sc(core, Action::Redo).as_deref(), false, !state.can_redo, false),
        Node::leaf("menu:edit:sep-1", Widget::Divider),
        item("menu:edit:cut", &tr("Cut"), None, sc(core, Action::Cut).as_deref(), false, no_cut, false),
        item("menu:edit:copy", &tr("Copy"), None, sc(core, Action::Copy).as_deref(), false, no_copy, false),
        item("menu:edit:paste", &tr("Paste"), None, sc(core, Action::Paste).as_deref(), false, no_paste, false),
        item("menu:edit:select-all", &tr("Select all"), None, sc(core, Action::SelectAll).as_deref(), false, !state.has_items, false),
    ];
    if core.caps.allows(Action::SelectDuplicates) {
        rows.push(item("menu:edit:select-duplicates", &tr("Select duplicates"), None, sc(core, Action::SelectDuplicates).as_deref(), false, !state.has_items, false));
    }
    rows.extend([
        Node::leaf("menu:edit:sep-2", Widget::Divider),
        item(
            "menu:edit:duplicate",
            &tr("Duplicate"),
            None,
            sc(core, Action::Duplicate).as_deref(),
            false,
            !action::enabled(Action::Duplicate, state) || state.locked,
            false,
        ),
        item(
            "menu:edit:delete",
            &tr("Delete"),
            None,
            sc(core, Action::Delete).as_deref(),
            false,
            !action::enabled(Action::Delete, state),
            true,
        ),
    ]);
    trim_dividers(rows)
}

fn insert_items(core: &Core) -> Vec<Node> {
    if !core.caps.edit {
        return Vec::new();
    }
    let ro = sync::read_only(core);
    let no_board = core.board.is_none();
    let caps = core.caps;
    let mut rows = Vec::new();
    if caps.allows(Action::ImportMedia) {
        rows.push(item("menu:insert:import", &tr("Import media…"), Some("import-media.svg"), sc(core, Action::ImportMedia).as_deref(), false, ro, false));
    }
    if caps.allows(Action::AddMediaUrl) {
        rows.push(item("menu:insert:url", &tr("Add media URL…"), Some("external-link.svg"), sc(core, Action::AddMediaUrl).as_deref(), false, ro, false));
    }
    if caps.allows(Action::CaptureRegion) {
        rows.push(item("menu:insert:capture", &tr("Capture screen region"), Some("crop.svg"), sc(core, Action::CaptureRegion).as_deref(), false, ro || no_board, false));
    }
    let push_tool = |rows: &mut Vec<Node>, id: &str, label: &str, icon: &str, tool: Tool| {
        if caps.allows(Action::Tool(tool)) {
            rows.push(item(id, label, Some(icon), sc(core, Action::Tool(tool)).as_deref(), false, ro, false));
        }
    };
    rows.push(Node::leaf("menu:insert:sep-1", Widget::Divider));
    push_tool(&mut rows, "menu:insert:text", &tr("Text"), "tool-text.svg", Tool::Text);
    push_tool(&mut rows, "menu:insert:note", &tr("Sticky note"), "tool-note.svg", Tool::Note);
    push_tool(&mut rows, "menu:insert:swatch", &tr("Colour swatch"), "tool-swatch.svg", Tool::Swatch);
    push_tool(&mut rows, "menu:insert:chip", &tr("Tag chip"), "tool-chip.svg", Tool::Chip);
    push_tool(&mut rows, "menu:insert:table", &tr("Table"), "tool-table.svg", Tool::Table);
    push_tool(&mut rows, "menu:insert:sticker", &tr("Reaction sticker"), "tool-sticker.svg", Tool::Sticker);
    rows.push(Node::leaf("menu:insert:sep-2", Widget::Divider));
    push_tool(&mut rows, "menu:insert:rectangle", &tr("Rectangle"), "tool-rectangle.svg", Tool::Rectangle);
    push_tool(&mut rows, "menu:insert:ellipse", &tr("Ellipse"), "tool-ellipse.svg", Tool::Ellipse);
    push_tool(&mut rows, "menu:insert:draw", &tr("Draw"), "tool-draw.svg", Tool::Draw);
    push_tool(&mut rows, "menu:insert:connector", &tr("Connector"), "tool-connector.svg", Tool::Connector);
    rows.push(Node::leaf("menu:insert:sep-3", Widget::Divider));
    push_tool(&mut rows, "menu:insert:frame", &tr("Frame"), "tool-frame.svg", Tool::Frame);
    push_tool(&mut rows, "menu:insert:page", &tr("Page"), "tool-page.svg", Tool::Page);
    push_tool(&mut rows, "menu:insert:eyedropper", &tr("Eyedropper"), "tool-eyedropper.svg", Tool::Eyedropper);
    trim_dividers(rows)
}

fn object_items(core: &Core, state: &action::State, active_sub: Option<&str>) -> Vec<Node> {
    if !core.caps.edit {
        return Vec::new();
    }
    let empty = !state.has_selection;
    let no_group = !action::enabled(Action::Group, state);
    let has_group = core.board.as_ref().is_some_and(|board| core.selection.iter()
        .filter_map(|id| board.get(id)).any(|item| item.group.is_some()));
    let no_ungroup = !action::enabled(Action::Ungroup, state) || !has_group;
    let no_detach = !action::enabled(Action::DetachInk, state)
        || core.editing_text
        || crate::sync::read_only(core)
        || !core.board.as_ref().is_some_and(|board| crate::attach::can_detach(board, &core.selection));
    let locked = state.locked;
    let lock_label = if locked { tr("Unlock") } else { tr("Lock") };
    let mut rows = vec![
        item("menu:obj:properties", &tr("Properties"), Some("sliders.svg"), sc(core, Action::OpenProperties).as_deref(), false, empty, false),
    ];
    if core.caps.allows(Action::OpenComments) {
        rows.push(item("menu:obj:comments", &tr("Comments & highlights"), Some("comment.svg"), sc(core, Action::OpenComments).as_deref(), false, empty, false));
    }
    rows.extend([
        item("menu:obj:edit", &tr("Edit component"), None, sc(core, Action::EditText).as_deref(), false, empty || !state.is_text || locked, false),
        Node::leaf("menu:obj:sep-1", Widget::Divider),
        item("menu:obj:group", &tr("Group"), None, sc(core, Action::Group).as_deref(), false, no_group, false),
        item("menu:obj:ungroup", &tr("Ungroup"), None, sc(core, Action::Ungroup).as_deref(), false, no_ungroup, false),
        item("menu:obj:detach-ink", &tr("Detach from image"), None, sc(core, Action::DetachInk).as_deref(), false, no_detach, false),
        item("menu:obj:lock", &lock_label, None, sc(core, Action::ToggleLock).as_deref(), false, empty, false),
        item("menu:obj:rename", &tr("Rename…"), None, sc(core, Action::RenameSelection).as_deref(), false, empty, false),
        item(
            "menu:obj:group-lock",
            &if state.group_locked == Some(true) { tr("Unlock group") } else { tr("Lock group") },
            None,
            sc(core, Action::ToggleGroupLock).as_deref(),
            false,
            empty || state.group_locked.is_none(),
            false,
        ),
        Node::leaf("menu:obj:sep-2", Widget::Divider),
        sub_item("menu:sub:object:arrange", &tr("Arrange"), active_sub == Some("arrange"), false),
        sub_item("menu:sub:object:align", &tr("Align"), active_sub == Some("align"), false),
        sub_item("menu:sub:object:equal", &tr("Normalize"), active_sub == Some("equal"), false),
        sub_item("menu:sub:object:layout", &tr("Layout"), active_sub == Some("layout"), false),
        sub_item(
            "menu:sub:object:image",
            &tr("Image & transform"),
            active_sub == Some("image"),
            empty || state.group_locked.unwrap_or(locked),
        ),
        Node::leaf("menu:obj:sep-3", Widget::Divider),
        item("menu:obj:front", &tr("Bring to front"), None, sc(core, Action::BringToFront).as_deref(), false, empty || locked, false),
        item("menu:obj:forward", &tr("Bring forward"), None, sc(core, Action::BringForward).as_deref(), false, empty || locked, false),
        item("menu:obj:backward", &tr("Send backward"), None, sc(core, Action::SendBackward).as_deref(), false, empty || locked, false),
        item("menu:obj:back", &tr("Send to back"), None, sc(core, Action::SendToBack).as_deref(), false, empty || locked, false),
    ]);
    trim_dividers(rows)
}

fn view_items(core: &Core, state: &action::State, active_sub: Option<&str>) -> Vec<Node> {
    let snap = core.settings().get("snap") == Some(&settings::Value::Bool(true));
    let caps = core.caps;
    let mut rows = Vec::new();
    if caps.allows(Action::NextTab) {
        rows.push(item("menu:view:next-tab", &tr("Next tab"), None, sc(core, Action::NextTab).as_deref(), false, false, false));
    }
    if caps.allows(Action::PrevTab) {
        rows.push(item("menu:view:prev-tab", &tr("Previous tab"), None, sc(core, Action::PrevTab).as_deref(), false, false, false));
    }
    if caps.tabs {
        rows.push(Node::leaf("menu:view:sep-tabs", Widget::Divider));
    }
    rows.extend([
        item("menu:view:fit-board", &tr("Fit selection / board"), None, sc(core, Action::FitSelection).as_deref(), false, !state.has_items, false),
        item("menu:view:fit-all", &tr("Fit all"), None, sc(core, Action::FitAll).as_deref(), false, !state.has_items, false),
        item("menu:view:actual", &tr("Actual size"), None, sc(core, Action::ActualSize).as_deref(), false, false, false),
        item("menu:view:reset", &tr("Reset camera"), None, sc(core, Action::ResetCamera).as_deref(), false, false, false),
        item("menu:view:zoom-in", &tr("Zoom in"), None, sc(core, Action::ZoomIn).as_deref(), false, false, false),
        item("menu:view:zoom-out", &tr("Zoom out"), None, sc(core, Action::ZoomOut).as_deref(), false, false, false),
        Node::leaf("menu:view:sep-1", Widget::Divider),
    ]);
    // A phone does not show the layers panel, so it is not offered there.
    if caps.allows(Action::ToggleLayers) && !core.compact {
        rows.push(item("menu:view:layers", &tr("Layers & pages"), Some("layers.svg"), sc(core, Action::ToggleLayers).as_deref(), core.dialog == Some(crate::ui::Panel::Layers), false, false));
    }
    if caps.allows(Action::BoardComments) {
        rows.push(item("menu:view:comments", &tr("Board comments"), Some("comment.svg"), sc(core, Action::BoardComments).as_deref(), core.dialog == Some(crate::ui::Panel::Comments), false, false));
    }
    rows.push(check_item("menu:view:minimap", &tr("Show minimap"), sc(core, Action::ToggleMinimap).as_deref(), crate::modes::setting(core, "minimap"), false));
    if caps.allows(Action::PinToolbars) && core.can_auto_hide_chrome() {
        rows.push(check_item("menu:view:pin-toolbars", &tr("Pin UI"), sc(core, Action::PinToolbars).as_deref(), crate::modes::setting(core, "uiPinned"), false));
    }
    rows.push(check_item("menu:view:focus", &tr("Focus mode"), sc(core, Action::FocusMode).as_deref(), core.modes.focus, false));
    if caps.allows(Action::OverlayMode) {
        rows.push(check_item("menu:view:overlay", &tr("Overlay mode (assets only)"), sc(core, Action::OverlayMode).as_deref(), core.modes.overlay, false));
    }
    rows.push(item("menu:view:slideshow", &tr("Slideshow"), None, sc(core, Action::Slideshow).as_deref(),
        core.modes.slideshow.is_some(), !state.has_items, false));
    rows.push(Node::leaf("menu:view:sep-2", Widget::Divider));
    if caps.allows(Action::SnapToGrid) {
        rows.push(item("menu:view:snap", &tr("Snap to grid"), None, sc(core, Action::SnapToGrid).as_deref(), snap, false, false));
    }
    rows.push(item("menu:view:flip-h", &tr("Flip view horizontally"), Some("flip-horizontal.svg"), sc(core, Action::FlipView).as_deref(),
        core.view_flipped(), false, false));
    rows.push(item("menu:view:gray", &tr("Canvas grayscale"), None, sc(core, Action::CanvasGrayscale).as_deref(),
        crate::modes::setting(core, "canvasGray"), false, false));
    rows.push(sub_item("menu:sub:view:filter", &tr("View filter"), active_sub == Some("filter"), false));
    rows.push(item("menu:view:lock-canvas", &tr("Lock canvas camera"), None, sc(core, Action::LockCamera).as_deref(),
        crate::modes::camera_locked(core), false, false));
    if caps.allows(Action::AlwaysOnTop) {
        rows.push(item(
            "menu:view:top",
            &tr("Always on top"),
            None,
            sc(core, Action::AlwaysOnTop).as_deref(),
            core.modes.level == crate::modes::WindowLevel::Top,
            false,
            false,
        ));
    }
    if caps.allows(Action::AlwaysOnBottom) {
        rows.push(item(
            "menu:view:bottom",
            &tr("Always on bottom"),
            None,
            sc(core, Action::AlwaysOnBottom).as_deref(),
            core.modes.level == crate::modes::WindowLevel::Bottom,
            false,
            false,
        ));
    }
    if caps.allows(Action::AlwaysOnTopOf) {
        rows.push(item(
            "menu:view:top-of",
            &tr("Always on top of…"),
            None,
            sc(core, Action::AlwaysOnTopOf).as_deref(),
            matches!(core.modes.level, crate::modes::WindowLevel::AboveApp(_)),
            false,
            false,
        ));
    }
    rows.push(Node::leaf("menu:view:sep-3", Widget::Divider));
    if caps.allows(Action::CommandPalette) {
        rows.push(item(
            "menu:view:palette",
            &tr("Command palette"),
            None,
            sc(core, Action::CommandPalette).as_deref(),
            core.dialog == Some(crate::ui::Panel::Palette),
            false,
            false,
        ));
    }
    rows.push(item("menu:view:optimize", &tr("Release image cache"), None, sc(core, Action::ReleaseImageCache).as_deref(), false, false, false));
    trim_dividers(rows)
}

fn help_items(core: &Core) -> Vec<Node> {
    let mut rows = Vec::new();
    if core.caps.allows(Action::OpenShortcuts) {
        rows.push(item("menu:help:shortcuts", &tr("Keyboard shortcuts"), None, sc(core, Action::OpenShortcuts).as_deref(), false, false, false));
    }
    rows.push(item("menu:help:overlay", &tr("Help overlay"), None, sc(core, Action::OpenHelpOverlay).as_deref(), false, false, false));
    if core.caps.allows(Action::OpenLogViewer) {
        rows.push(item("menu:help:log", &tr("Show log"), None, sc(core, Action::OpenLogViewer).as_deref(), false, false, false));
    }
    if core.caps.allows(Action::CheckUpdates) {
        rows.push(item("menu:help:updates", &tr("Check for updates…"), None, sc(core, Action::CheckUpdates).as_deref(), false, false, false));
    }
    if core.caps.allows(Action::OpenAbout) {
        rows.push(item("menu:help:about", &tr("About MiRef"), None, sc(core, Action::OpenAbout).as_deref(), false, false, false));
    }
    rows
}

fn submenu_items(core: &Core, state: &action::State, cat: &str, sub: &str) -> Vec<Node> {
    if core.canvas_first() && !matches!(cat, "object" | "view" | "file") {
        return pureref::submenu_rows(core, state, cat, sub);
    }
    let no_layout = !state.has_items;
    let no_sel = !state.has_selection || state.locked;
    match (cat, sub) {
        ("file", "recent") => {
            let recents = library::recents(core);
            if recents.is_empty() {
                vec![item("menu:recent:empty", &tr("No recent boards"), None, None, false, true, false)]
            } else {
                let untitled = tr("Untitled board");
                let mut rows: Vec<Node> = recents
                    .into_iter()
                    .map(|r| {
                        let label = if r.title.trim().is_empty() { untitled.as_ref() } else { &r.title };
                        item(&format!("menu:recent:open:{}", r.id), label, None, None, false, false, false)
                    })
                    .collect();
                rows.push(Node::leaf("menu:recent:sep", Widget::Divider));
                rows.push(item("menu:recent:clear", &tr("Clear recent"), None, None, false, false, false));
                rows
            }
        }
        ("file", "templates") => vec![
            item("menu:tpl:hyper-casual", &tr("Hyper Casual"), None, None, false, false, false),
            item("menu:tpl:web", &tr("Web Direction"), None, None, false, false, false),
            item("menu:tpl:three-pages", &tr("3-page board"), None, None, false, false, false),
            Node::leaf("menu:tpl:sep", Widget::Divider),
            item("menu:tpl:demo", &tr("Demo board"), Some("sparkle.svg"), None, false, false, false),
        ],
        ("file", "export") => vec![
            item("menu:export:png", &tr("Export PNG…"), None, sc(core, Action::ExportPng).as_deref(), false, !state.has_items, false),
            item("menu:export:svg", &tr("Export SVG…"), None, sc(core, Action::ExportSvg).as_deref(), false, !state.has_items, false),
            item("menu:export:pur", &tr("Export PureRef (.pur)…"), None, sc(core, Action::ExportPur).as_deref(), false, !state.has_items, false),
            item("menu:export:pur-legacy", &tr("Export PureRef 1.x scene…"), None, sc(core, Action::ExportPurLegacy).as_deref(), false, !state.has_items, false),
            item("menu:export:scene", &tr("Export scene…"), None, sc(core, Action::ExportSceneDialog).as_deref(), false, !state.has_items, false),
            item("menu:export:images", &tr("Export images…"), None, sc(core, Action::ExportImagesDialog).as_deref(), false, !state.has_items, false),
            Node::leaf("menu:export:sep", Widget::Divider),
            item(
                "menu:export:selection",
                &tr("Export selection (.mir)…"),
                None,
                sc(core, Action::ExportSelection).as_deref(),
                false,
                !state.has_selection,
                false,
            ),
            item("menu:export:folder", &tr("Export board folder…"), None, sc(core, Action::ExportBoardFolder).as_deref(), false, !state.has_items, false),
            item("menu:export:media", &tr("Export original media…"), None, sc(core, Action::ExportMedia).as_deref(), false, !state.has_items, false),
        ],
        // Arrange: positions only (sizes untouched).
        ("object", "arrange") => {
            let mut rows = vec![
                item("menu:arr:pack", &tr("Pack selection"), Some("arrange-pack.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Pack)).as_deref(), false, no_layout, false),
                item("menu:align:stack", &tr("Stack"), Some("layers.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Stack)).as_deref(), false, no_layout, false),
                item("menu:arr:grid", &tr("Grid"), Some("arrange-grid.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Grid)).as_deref(), false, no_layout, false),
                item("menu:arr:row", &tr("Row"), Some("arrange-row.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Row)).as_deref(), false, no_layout, false),
                item("menu:arr:column", &tr("Column"), Some("arrange-column.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Column)).as_deref(), false, no_layout, false),
                item("menu:arr:inside", &tr("Inside frame"), Some("tool-frame.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Inside)).as_deref(), false, no_sel, false),
                Node::leaf("menu:arr:sep-1", Widget::Divider),
            ];
            if core.caps.allows(Action::Arrange(crate::arrange::Layout::Color)) {
                rows.push(item("menu:sort:color", &tr("Sort by colour"), Some("tool-swatch.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Color)).as_deref(), false, no_layout, false));
            }
            rows.extend([
                item("menu:sort:name", &tr("Sort by name"), Some("tool-text.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Name)).as_deref(), false, no_layout, false),
                item("menu:sort:addition", &tr("Sort by date added"), Some("history.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Addition)).as_deref(), false, no_layout, false),
                item("menu:sort:random", &tr("Shuffle"), Some("refresh.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Random)).as_deref(), false, no_layout, false),
                item("menu:sort:reverse", &tr("Reverse order"), Some("switch-type.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Reverse)).as_deref(), false, no_layout, false),
            ]);
            trim_dividers(rows)
        }
        // Layout: special presets that mix size and position.
        ("object", "layout") => vec![
            item("menu:arr:fit", &tr("Smart fit"), Some("arrange-fit.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Fit)).as_deref(), false, no_layout, false),
            item("menu:arr:justify", &tr("Justified rows"), Some("arrange-justify.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Justify)).as_deref(), false, no_layout, false),
        ],
        // Align: positions on one axis only.
        ("object", "align") => vec![
            item("menu:align:left", &tr("Align left"), Some("align-left.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Left)).as_deref(), false, no_layout, false),
            item("menu:align:right", &tr("Align right"), Some("align-right.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Right)).as_deref(), false, no_layout, false),
            item("menu:align:top", &tr("Align top"), Some("align-top.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Top)).as_deref(), false, no_layout, false),
            item("menu:align:bottom", &tr("Align bottom"), Some("align-bottom.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Bottom)).as_deref(), false, no_layout, false),
            item("menu:align:center-h", &tr("Centre horizontally"), Some("align-center-h.svg"), sc(core, Action::Arrange(crate::arrange::Layout::CenterH)).as_deref(), false, no_layout, false),
            item("menu:align:center-v", &tr("Centre vertically"), Some("align-center-v.svg"), sc(core, Action::Arrange(crate::arrange::Layout::CenterV)).as_deref(), false, no_layout, false),
            Node::leaf("menu:align:sep-1", Widget::Divider),
            item("menu:align:dist-h", &tr("Distribute horizontally"), Some("distribute-h.svg"), sc(core, Action::Arrange(crate::arrange::Layout::DistributeH)).as_deref(), false, no_layout, false),
            item("menu:align:dist-v", &tr("Distribute vertically"), Some("distribute-v.svg"), sc(core, Action::Arrange(crate::arrange::Layout::DistributeV)).as_deref(), false, no_layout, false),
        ],
        ("object", "equal") => vec![
            item("menu:eq:width", &tr("Equal width"), Some("arrange-row.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Width)).as_deref(), false, no_layout, false),
            item("menu:eq:height", &tr("Equal height"), Some("arrange-column.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Height)).as_deref(), false, no_layout, false),
            item("menu:eq:size", &tr("Equal size"), Some("fit-all.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Size)).as_deref(), false, no_layout, false),
            item("menu:eq:area", &tr("Equal area"), Some("arrange-pack.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Area)).as_deref(), false, no_layout, false),
            item("menu:eq:scale", &tr("Equal scale"), Some("fit-all.svg"), sc(core, Action::Arrange(crate::arrange::Layout::Scale)).as_deref(), false, no_layout, false),
            Node::leaf("menu:eq:sep-1", Widget::Divider),
            check_item("menu:eq:from-first", &tr("From first"), None, crate::modes::setting(core, "normalizeFromFirst"), false),
        ],
        ("object", "image") => {
            let selected: Vec<&BoardNode> = core
                .board
                .as_ref()
                .map(|b| core.selection.iter().filter_map(|id| b.get(id)).collect())
                .unwrap_or_default();
            let single = single_selected(core);
            let media_items: Vec<&BoardNode> = selected.iter().copied()
                .filter(|i| matches!(i.kind, Kind::Image | Kind::Gif | Kind::Video))
                .collect();
            let unlocked_media: Vec<&BoardNode> = media_items.iter().copied().filter(|i| !i.locked).collect();
            let images: Vec<&BoardNode> = selected.iter().copied().filter(|i| crate::transform::is_image(i)).collect();
            let unlocked_images: Vec<&BoardNode> = images.iter().copied().filter(|i| !i.locked).collect();
            let is_single_media = single.is_some_and(|i| matches!(i.kind, Kind::Image | Kind::Gif | Kind::Video));
            let is_replaceable = single
                .is_some_and(|i| matches!(i.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed));
            let locked = state.locked;
            let can_raw = unlocked_media.iter().any(|i| raw_dims(core, i).is_some());
            let keep_ratio = !unlocked_media.is_empty() && unlocked_media.iter().all(|i| !i.free_ratio);
            let gray = !unlocked_media.is_empty() && unlocked_media.iter().all(|i| i.grayscale);
            let nearest = !unlocked_media.is_empty() && unlocked_media.iter().all(|i| i.nearest);
            let any_cropped = unlocked_media.iter().any(|i| crate::transform::has_crop(i));
            let any_rotated = if state.group_locked.is_some() {
                selected.iter().any(|i| i.rotation != 0.0)
            } else {
                unlocked_images.iter().any(|i| i.rotation != 0.0)
            };
            let read_only = sync::read_only(core);
            let no_media = unlocked_media.is_empty();
            let rotate_disabled = read_only || state.group_locked.unwrap_or(unlocked_images.is_empty());
            let can_match = images.len() >= 2 && images[1..].iter().any(|i| !i.locked);
            let no_replace = !is_replaceable || locked;
            let no_sel = !state.has_selection || locked;
            let transform_disabled = read_only || state.group_locked.unwrap_or(no_sel);
            let mut rows = vec![
                item("menu:img:raw", &tr("Reset to raw size (1:1)"), Some("fit-all.svg"), sc(core, Action::RawSize).as_deref(), false, read_only || !can_raw, false),
                item(
                    "menu:img:ratio",
                    &tr("Keep aspect ratio"),
                    Some("aspect-ratio.svg"),
                    sc(core, Action::ToggleRatio).as_deref(),
                    keep_ratio,
                    read_only || no_media,
                    false,
                ),
                item("menu:img:crop", &tr("Crop image"), Some("crop.svg"), sc(core, Action::Crop).as_deref(), core.crop_mode, read_only || !is_single_media || locked, false),
                item(
                    "menu:img:reset-crop",
                    &tr("Reset crop"),
                    None,
                    sc(core, Action::ResetCrop).as_deref(),
                    false,
                    read_only || no_media || !any_cropped,
                    false,
                ),
            ];
            if core.caps.allows(Action::ReplaceMedia) {
                rows.push(item("menu:img:replace", &tr("Replace media…"), Some("replace-media.svg"), sc(core, Action::ReplaceMedia).as_deref(), false, read_only || no_replace, false));
            }
            rows.extend([
                item(
                    "menu:img:source",
                    &tr("Open source URL"),
                    Some("external-link.svg"),
                    sc(core, Action::OpenSourceUrl).as_deref(),
                    false,
                    !crate::media::has_source_url(core),
                    false,
                ),
                Node::leaf("menu:img:sep-1", Widget::Divider),
                item(
                    "menu:img:grayscale",
                    &tr("Toggle grayscale"),
                    Some("grayscale.svg"),
                    sc(core, Action::ToggleGrayscale).as_deref(),
                    gray,
                    read_only || no_media,
                    false,
                ),
                item(
                    "menu:img:nearest",
                    &tr("Pixel-art sharp"),
                    Some("pixel-sharp.svg"),
                    sc(core, Action::PixelArtSharp).as_deref(),
                    nearest,
                    read_only || no_media,
                    false,
                ),
                item("menu:img:flip-h", &tr("Flip horizontally"), Some("flip-horizontal.svg"), sc(core, Action::FlipHorizontal).as_deref(), false, transform_disabled, false),
                item("menu:img:flip-v", &tr("Flip vertically"), Some("flip-vertical.svg"), sc(core, Action::FlipVertical).as_deref(), false, transform_disabled, false),
                item("menu:img:rotate-left", &tr("Rotate 90° left"), Some("rotate-left.svg"), sc(core, Action::RotateLeft).as_deref(), false, rotate_disabled, false),
                item("menu:img:rotate-right", &tr("Rotate 90° right"), Some("rotate-right.svg"), sc(core, Action::RotateRight).as_deref(), false, rotate_disabled, false),
                item("menu:img:reset-rotation", &tr("Reset rotation"), Some("reset.svg"), sc(core, Action::ResetRotation).as_deref(), false, rotate_disabled || !any_rotated, false),
                Node::leaf("menu:img:sep-2", Widget::Divider),
                item("menu:img:match-width", &tr("Match width"), Some("arrange-row.svg"), sc(core, Action::MatchWidth).as_deref(), false, read_only || !can_match, false),
                item("menu:img:match-height", &tr("Match height"), Some("arrange-column.svg"), sc(core, Action::MatchHeight).as_deref(), false, read_only || !can_match, false),
                item("menu:img:match-area", &tr("Match area"), Some("equal-size.svg"), sc(core, Action::MatchArea).as_deref(), false, read_only || !can_match, false),
                Node::leaf("menu:img:sep-3", Widget::Divider),
                item("menu:img:reset", &tr("Reset transform"), Some("reset.svg"), sc(core, Action::ResetTransform).as_deref(), false, transform_disabled, false),
            ]);
            rows
        }
        ("view", "filter") => {
            use crate::modes::ViewFilter;
            let active = core.view_filter();
            let contrast = core.view_contrast();
            let threshold = core.view_line_threshold();
            let mut rows = vec![
                item("menu:filter:normal", &tr("Normal"), None, None, active == ViewFilter::Normal, false, false),
                item("menu:filter:grayscale", &tr("Grayscale"), Some("grayscale.svg"), sc(core, Action::CanvasGrayscale).as_deref(), active == ViewFilter::Grayscale, false, false),
                item("menu:filter:contrast", &tr("Contrast"), None, None, active == ViewFilter::Contrast, false, false),
            ];
            if active == ViewFilter::Contrast {
                rows.push(Node::leaf(
                    "menu:filter:contrast-slider",
                    Widget::Slider {
                        label: String::new(),
                        value: contrast as f32,
                        min: 0.,
                        max: 200.,
                        display: format!("{contrast}%"),
                        disabled: false,
                    },
                ));
            }
            rows.push(item("menu:filter:line-art", &tr("Line art"), None, None, active == ViewFilter::LineArt, false, false));
            if active == ViewFilter::LineArt {
                rows.push(Node::leaf(
                    "menu:filter:line-art-slider",
                    Widget::Slider {
                        label: String::new(),
                        value: threshold as f32,
                        min: 0.,
                        max: 255.,
                        display: format!("{threshold}"),
                        disabled: false,
                    },
                ));
            }
            rows.extend([
                Node::leaf("menu:filter:sep-1", Widget::Divider),
                item("menu:filter:red", &tr("Red channel"), None, None, active == ViewFilter::Red, false, false),
                item("menu:filter:green", &tr("Green channel"), None, None, active == ViewFilter::Green, false, false),
                item("menu:filter:blue", &tr("Blue channel"), None, None, active == ViewFilter::Blue, false, false),
            ]);
            rows
        }
        _ => Vec::new(),
    }
}

fn single_selected(core: &Core) -> Option<&BoardNode> {
    let [id] = core.selection.as_slice() else { return None };
    core.board.as_ref()?.get(id)
}

fn run_if(core: &mut Core, action: Action, state: &action::State) -> Vec<Effect> {
    if !action::enabled_for(action, state, core.caps) {
        return Vec::new();
    }
    core.dispatch(Event::Run(action), state)
}

fn trim_dividers(rows: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(rows.len());
    for row in rows {
        let is_div = matches!(row.widget, Widget::Divider);
        if is_div && (out.is_empty() || matches!(out.last().map(|n| &n.widget), Some(Widget::Divider))) {
            continue;
        }
        out.push(row);
    }
    while matches!(out.last().map(|n| &n.widget), Some(Widget::Divider)) {
        out.pop();
    }
    out
}

fn item(
    id: &str,
    label: &str,
    icon: Option<&str>,
    shortcut: Option<&str>,
    selected: bool,
    disabled: bool,
    danger: bool,
) -> Node {
    Node::leaf(
        id,
        Widget::Button {
            label: label.into(),
            icon: icon.map(str::to_owned),
            shortcut: shortcut.map(str::to_owned),
            selected,
            disabled,
            danger,
            swatch: None,
        },
    )
}

/// A checkbox row: `item` with no icon whose state is drawn as a left checkbox (`Node::checked`).
fn check_item(id: &str, label: &str, shortcut: Option<&str>, on: bool, disabled: bool) -> Node {
    item(id, label, None, shortcut, on, disabled, false).with_checked(on)
}

fn sub_item(id: &str, label: &str, open: bool, disabled: bool) -> Node {
    Node::leaf(
        id,
        Widget::Button {
            label: label.into(),
            icon: None,
            shortcut: Some(">".into()),
            selected: open,
            disabled,
            danger: false,
            swatch: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::tool;
    use crate::ui::Panel;
    use crate::Store;

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _name: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    fn labels(items: &[PlatformMenuItem]) -> Vec<String> {
        items
            .iter()
            .filter_map(|i| match i {
                PlatformMenuItem::Command { label, .. } | PlatformMenuItem::Submenu { label, .. } => Some(label.clone()),
                PlatformMenuItem::Separator => None,
            })
            .collect()
    }

    #[test]
    fn canvas_first_menu_bar_follows_pureref_and_keeps_every_command() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        let menus = platform_menus(&core, false, false);
        let keys: Vec<&str> = menus.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(keys, ["file", "edit", "images", "mode", "canvas", "window", "help"]);
        let menu = |key: &str| menus.iter().find(|m| m.key == key).unwrap();
        assert_eq!(&labels(&menu("mode").items)[..5], ["Transparent to mouse", "Overlay selection", "Always on top", "Always on top of…", "Always on bottom"]);
        let sub = |key: &str, sub: &str| match menu(key).items.iter().find(|i| matches!(i, PlatformMenuItem::Submenu { key, .. } if key == sub)) {
            Some(PlatformMenuItem::Submenu { items, .. }) => items.clone(),
            _ => panic!("{key} has no {sub} submenu"),
        };
        assert_eq!(&labels(&sub("images", "normalize"))[..3], ["From first", "Average", "Height"]);
        assert_eq!(labels(&sub("canvas", "grid"))[..3], ["None", "Lines", "Dots"]);
        // Arrange moves, Align aligns, Normalize resizes, Layout mixes: each mode lives in its own submenu.
        assert_eq!(labels(&sub("images", "arrange"))[..2], ["Pack selection", "Stack"]);
        assert_eq!(labels(&sub("images", "align"))[..4], ["Left", "Right", "Top", "Bottom"]);
        assert_eq!(labels(&sub("images", "layout")), ["Smart fit", "Justified rows"]);
        // No id appears twice, so no command sits in two menus; menus stay short.
        let mut ids = Vec::new();
        fn collect(items: &[PlatformMenuItem], ids: &mut Vec<String>) {
            for i in items {
                match i {
                    PlatformMenuItem::Command { id, .. } => ids.push(id.clone()),
                    PlatformMenuItem::Submenu { items, .. } => collect(items, ids),
                    PlatformMenuItem::Separator => {}
                }
            }
        }
        for m in &menus {
            collect(&m.items, &mut ids);
            assert!(labels(&m.items).len() <= 16, "{} is too long", m.key);
        }
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "an item appears in two menus");
        // Reachable commands the old menu offered (moved: Insert/Object/View rows now sit under PureRef's menus).
        for id in ["menu:file:library", "menu:file:share", "menu:view:palette", "menu:obj:properties", "menu:insert:table",
            "menu:view:minimap", "menu:file:clean-media", "menu:edit:select-duplicates", "menu:img:rotate-left"] {
            assert!(ids.iter().any(|i| i == id), "{id} unreachable");
        }
    }

    #[test]
    fn canvas_first_normalize_reference_is_a_radio_pair() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        assert!(!crate::modes::setting(&core, "normalizeFromFirst"));
        handle(&mut core, "menu:eq:average", Value::Click);
        assert!(!crate::modes::setting(&core, "normalizeFromFirst"), "the current choice is a no-op");
        handle(&mut core, "menu:eq:from-first", Value::Click);
        assert!(crate::modes::setting(&core, "normalizeFromFirst"));
        handle(&mut core, "menu:eq:average", Value::Click);
        assert!(!crate::modes::setting(&core, "normalizeFromFirst"));
        handle(&mut core, "menu:grid:lines", Value::Click);
        assert_eq!(core.settings().get("grid"), Some(&settings::Value::Text("lines".into())));
    }

    #[test]
    fn check_item_carries_state_and_plain_rows_do_not() {
        for on in [true, false] {
            let node = check_item("menu:view:minimap", "Show minimap", None, on, false);
            assert_eq!(node.checked, Some(on));
            assert!(matches!(node.widget, Widget::Button { selected, icon: None, .. } if selected == on), "web keeps selected");
        }
        assert_eq!(item("menu:file:settings", "Settings", None, None, false, false, false).checked, None);
    }

    #[test]
    fn main_menu_navigates_categories_and_submenus() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut rect = tool::place(Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        rect.id = "r1".into();
        let board = Board::from_items("Board", vec![rect], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:object".into(), Value::Click), &state);
        assert_eq!(active_category(&core), Some("object"));
        let tree = core.panel(Panel::MainMenu).unwrap();
        assert!(matches!(
            tree.find("menu:obj:front").unwrap().widget,
            Widget::Button { disabled: true, .. }
        ));
        assert!(matches!(
            tree.find("menu:obj:group").unwrap().widget,
            Widget::Button { disabled: true, .. }
        ));

        core.dispatch(Event::Ui(Panel::MainMenu, "menu:sub:object:align".into(), Value::Click), &state);
        assert_eq!(active_submenu(&core), Some(("align", 10)));
        let tree = core.panel(Panel::MainMenu).unwrap();
        assert!(matches!(
            &tree.find("menu:align:center-h").unwrap().widget,
            Widget::Button { label, disabled: false, .. } if label == "Centre horizontally"
        ), "with no selection Align acts on every image, so it stays enabled");
        assert!(matches!(
            &tree.find("menu:align:left").unwrap().widget,
            Widget::Button { shortcut: Some(sc), .. } if !sc.is_empty()
        ), "Align left shows its PureRef hotkey");

        core.selection = vec!["r1".into()];
        let tree = core.panel(Panel::MainMenu).unwrap();
        assert!(matches!(
            tree.find("menu:obj:front").unwrap().widget,
            Widget::Button { disabled: false, .. }
        ));

        // Clicking a different top category switches; clicking the active one folds it up
        // and leaves the bar open.
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:edit".into(), Value::Click), &state);
        assert_eq!(active_category(&core), Some("edit"));
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:edit".into(), Value::Click), &state);
        assert_eq!(active_category(&core), None);
        assert!(core.menu_open());
        let tree = core.panel(Panel::MainMenu).unwrap();
        assert!(tree.find("menu:bar").is_some() && tree.find("menu:dropdown").is_none());
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:edit".into(), Value::Click), &state);
        assert_eq!(active_category(&core), Some("edit"));

        // View menu checkmarks reflect Layers and Comments panel state.
        core.dialog = Some(Panel::Layers);
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:view".into(), Value::Click), &state);
        let view_tree = core.panel(Panel::MainMenu).unwrap();
        assert!(matches!(view_tree.find("menu:view:layers").unwrap().widget, Widget::Button { selected: true, .. }));
        assert!(matches!(view_tree.find("menu:view:comments").unwrap().widget, Widget::Button { selected: false, .. }));
        core.dialog = Some(Panel::Comments);
        let view_tree = core.panel(Panel::MainMenu).unwrap();
        assert!(matches!(view_tree.find("menu:view:layers").unwrap().widget, Widget::Button { selected: false, .. }));
        assert!(matches!(view_tree.find("menu:view:comments").unwrap().widget, Widget::Button { selected: true, .. }));
    }

    fn collect_commands(items: &[PlatformMenuItem], out: &mut Vec<(String, Option<String>)>) {
        for item in items {
            match item {
                PlatformMenuItem::Separator => {}
                PlatformMenuItem::Submenu { items, .. } => collect_commands(items, out),
                PlatformMenuItem::Command { id, shortcut, .. } => out.push((id.clone(), shortcut.clone())),
            }
        }
    }

    #[test]
    fn platform_menus_preserve_every_item_id_and_shortcut() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_platform(crate::Platform::Mac);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        let state = core.ui_state(true, false);
        let mut expected = Vec::new();
        for (cat, _) in CATEGORIES {
            for row in dropdown_rows(&core, &state, cat, None) {
                if let Widget::Button { shortcut, .. } = row.widget {
                    if let Some(rest) = row.id.strip_prefix("menu:sub:")
                        && let Some((sub_cat, sub)) = rest.split_once(':')
                    {
                        for sub_row in submenu_items(&core, &state, sub_cat, sub) {
                            if let Widget::Button { shortcut, .. } = sub_row.widget {
                                expected.push((sub_row.id, shortcut));
                            }
                        }
                    } else {
                        expected.push((row.id, shortcut));
                    }
                }
            }
        }

        let menus = platform_menus(&core, false, false);
        let mut actual = Vec::new();
        for menu in &menus {
            collect_commands(&menu.items, &mut actual);
        }
        assert_eq!(actual, expected);

        let mac_menus = platform_menus(&core, true, false);
        let mut mac_actual = Vec::new();
        for menu in &mac_menus {
            collect_commands(&menu.items, &mut mac_actual);
        }
        for moved in ["menu:file:settings", "menu:help:updates", "menu:help:about"] {
            assert!(!mac_actual.iter().any(|(id, _)| id == moved), "{moved} should move to App menu on macOS");
        }
        let mac_expected: Vec<_> = expected
            .into_iter()
            .filter(|(id, _)| !matches!(id.as_str(), "menu:file:settings" | "menu:help:updates" | "menu:help:about"))
            .collect();
        assert_eq!(mac_actual, mac_expected);
    }

    #[test]
    fn image_submenu_states() {
        const EDIT_ROWS: [&str; 16] = [
            "menu:img:raw",
            "menu:img:ratio",
            "menu:img:crop",
            "menu:img:reset-crop",
            "menu:img:replace",
            "menu:img:grayscale",
            "menu:img:nearest",
            "menu:img:flip-h",
            "menu:img:flip-v",
            "menu:img:rotate-left",
            "menu:img:rotate-right",
            "menu:img:reset-rotation",
            "menu:img:match-width",
            "menu:img:match-height",
            "menu:img:match-area",
            "menu:img:reset",
        ];
        let mut img_a = crate::fixtures::item("img-a", Kind::Image, 100., 100.);
        img_a.url = Some("https://example.com/a.png".into());
        let img_b = crate::fixtures::item("img-b", Kind::Image, 240., 100.);
        let mut img_locked = crate::fixtures::item("img-locked", Kind::Image, 380., 100.);
        img_locked.locked = true;
        img_locked.url = Some("https://example.com/locked.png".into());
        let mut shape_locked = crate::fixtures::item("shape-locked", Kind::Rectangle, 520., 100.);
        shape_locked.locked = true;
        shape_locked.group = Some("grp-1".into());
        let mut img_in_grp = crate::fixtures::item("img-grp", Kind::Image, 660., 100.);
        img_in_grp.group = Some("grp-1".into());

        let nodes = vec![img_a, img_b, img_locked, shape_locked, img_in_grp];

        let cases: &[(&str, &[&str], bool, bool, bool, &[&str])] = &[
            // (name, selection, read_only, want_sub_disabled, want_source_disabled, want_enabled_edit_rows)
            (
                "editable_single_unlocked_image",
                &["img-a"],
                false,
                false,
                false,
                &[
                    "menu:img:ratio", "menu:img:crop", "menu:img:replace", "menu:img:grayscale",
                    "menu:img:nearest", "menu:img:flip-h", "menu:img:flip-v",
                    "menu:img:rotate-left", "menu:img:rotate-right", "menu:img:reset",
                ],
            ),
            (
                "read_only_with_source_url",
                &["img-a"],
                true,
                false,
                false,
                &[],
            ),
            (
                "read_only_without_source_url",
                &["img-b"],
                true,
                false,
                true,
                &[],
            ),
            (
                "locked_single_image",
                &["img-locked"],
                false,
                true,
                false,
                &[],
            ),
            (
                "locked_group_member",
                &["img-grp", "shape-locked"],
                false,
                true,
                true,
                &["menu:img:ratio", "menu:img:grayscale", "menu:img:nearest"],
            ),
        ];

        for (name, sel, read_only, want_sub_disabled, want_source_disabled, want_enabled) in cases {
            let mut core = Core::new(Box::new(NullStore), 1);
            let board = Board::from_items("Board", nodes.clone(), 1).unwrap();
            core.dispatch(Event::Open(board), &Default::default());
            core.selection = sel.iter().map(|s| (*s).to_owned()).collect();
            if *read_only {
                core.library.locked_by = Some("other-device".into());
            }

            let state = core.ui_state(false, false);
            core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:object".into(), Value::Click), &state);
            core.dispatch(Event::Ui(Panel::MainMenu, "menu:sub:object:image".into(), Value::Click), &state);
            let tree = core.panel(Panel::MainMenu).unwrap();

            let is_disabled = |id: &str| match tree.find(id).unwrap_or_else(|| panic!("{name}: missing {id}")).widget {
                Widget::Button { disabled, .. } => disabled,
                ref other => panic!("{name}: unexpected widget for {id}: {other:?}"),
            };

            assert_eq!(is_disabled("menu:sub:object:image"), *want_sub_disabled, "{name}: parent submenu disabled mismatch");
            assert_eq!(is_disabled("menu:img:source"), *want_source_disabled, "{name}: menu:img:source disabled mismatch");
            for id in EDIT_ROWS {
                let want_disabled = !want_enabled.contains(&id);
                assert_eq!(is_disabled(id), want_disabled, "{name}: {id} disabled mismatch");
            }
        }
    }
}
