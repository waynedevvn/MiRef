//! Desktop (canvas-first) main menu laid out like PureRef 2.1's menu bar.
//!
//! Top level: File, Edit, Images, Mode, Canvas, Window, Help (the macOS shell adds the application menu).
//! PureRef's own items come first in each menu, in PureRef's order and with its names; MiRef-only features
//! follow as a separated group at the end of the closest menu. Every row reuses the id (and so the
//! handler) of the matching legacy row, which keeps one disabled-state computation per command.
use super::{check_item, item, sc, sub_item, submenu_items, trim_dividers};
use super::{edit_items, file_items, help_items, insert_items, object_items, view_items};
use crate::action::{self, Action};
use crate::i18n::{tr, tr_key};
use crate::{Core, sync};
use crate::ui::{Node, Widget};

/// Top-level categories in display order (canvas-first desktop only).
pub(super) const CATEGORIES: [(&str, &str); 7] = [
    ("file", tr_key("File")),
    ("edit", tr_key("Edit")),
    ("images", tr_key("Images")),
    ("mode", tr_key("Mode")),
    ("canvas", tr_key("Canvas")),
    ("window", tr_key("Window")),
    ("help", tr_key("Help")),
];

pub(super) fn category_visible(core: &Core, cat: &str) -> bool {
    match cat {
        "file" | "mode" | "canvas" | "window" => true,
        "edit" | "images" => core.caps.edit,
        "help" => {
            core.caps.allows(Action::OpenShortcuts)
                || core.caps.allows(Action::CheckUpdates)
                || core.caps.allows(Action::OpenAbout)
        }
        _ => false,
    }
}

/// The submenu key for a `(category, sub)` pair, when that submenu exists and is visible.
pub(super) fn sub_key(core: &Core, cat: &str, sub: &str) -> Option<&'static str> {
    Some(match (cat, sub) {
        ("file", "recent") if core.caps.library => "recent",
        ("file", "templates") if core.caps.library => "templates",
        ("file", "export") if core.caps.export => "export",
        ("edit", "insert") if core.caps.edit => "insert",
        ("images", "selection") if core.caps.edit => "selection",
        ("images", "arrange") if core.caps.edit => "arrange",
        ("images", "align") if core.caps.edit => "align",
        ("images", "normalize") if core.caps.edit => "normalize",
        ("images", "layout") if core.caps.edit => "layout",
        ("images", "transform") if core.caps.edit => "transform",
        ("canvas", "grid") => "grid",
        ("canvas", "filter") => "filter",
        _ => return None,
    })
}

/// Every legacy row, by id: the single source for labels' disabled/checked state.
fn pool(core: &Core, state: &action::State) -> Vec<Node> {
    let mut out = Vec::new();
    out.extend(file_items(core, state, None));
    out.extend(edit_items(core, state));
    out.extend(insert_items(core));
    out.extend(object_items(core, state, None));
    out.extend(view_items(core, state, None));
    out.extend(help_items(core));
    for (cat, sub) in [("file", "export"), ("object", "arrange"), ("object", "align"), ("object", "equal"), ("object", "layout"), ("object", "image")] {
        out.extend(submenu_items(core, state, cat, sub));
    }
    out
}

fn take(pool: &[Node], id: &str) -> Option<Node> {
    pool.iter().find(|n| n.id == id).cloned()
}

/// A pooled row under a PureRef name.
fn named(pool: &[Node], id: &str, label: &'static str) -> Option<Node> {
    let mut node = take(pool, id)?;
    if let Widget::Button { label: l, .. } = &mut node.widget {
        *l = tr(label).into_owned();
    }
    Some(node)
}

fn sep(n: usize) -> Option<Node> {
    Some(Node::leaf(format!("menu:pr:sep-{n}"), Widget::Divider))
}

fn finish(rows: Vec<Option<Node>>) -> Vec<Node> {
    trim_dividers(rows.into_iter().flatten().collect())
}

/// A command row for an action that has no legacy row.
fn command(core: &Core, id: &str, label: &'static str, action: Action, selected: bool, disabled: bool) -> Option<Node> {
    core.caps
        .allows(action)
        .then(|| item(id, &tr(label), None, sc(core, action).as_deref(), selected, disabled, false))
}

pub(super) fn dropdown_rows(core: &Core, state: &action::State, cat: &str, active_sub: Option<&str>) -> Vec<Node> {
    let p = pool(core, state);
    let no_board = core.board.is_none();
    let ro = sync::read_only(core);
    let open = |key: &str| active_sub == Some(key);
    match cat {
        "file" => {
            let caps = core.caps;
            finish(vec![
                named(&p, "menu:file:open", "Open…"),
                caps.library.then(|| sub_item("menu:sub:file:recent", &tr("Open recent"), open("recent"), false)),
                command(core, "menu:file:most-recent", "Open most recent", Action::OpenMostRecent, false, false),
                named(&p, "menu:insert:import", "Open images…"),
                command(core, "menu:file:location", "Open scene location", Action::OpenSceneLocation, false, no_board),
                sep(1),
                named(&p, "menu:file:save", "Save…"),
                take(&p, "menu:file:save-copy"),
                caps.export.then(|| sub_item("menu:sub:file:export", &tr("Export"), open("export"), !state.has_items)),
                sep(2),
                named(&p, "menu:file:new", "New scene"),
                sep(3),
                take(&p, "menu:file:library"),
                caps.library.then(|| sub_item("menu:sub:file:templates", &tr("Templates"), open("templates"), false)),
                command(core, "menu:file:rename", "Rename board…", Action::RenameBoard, false, ro || no_board),
                take(&p, "menu:file:versions"),
                take(&p, "menu:file:share"),
                take(&p, "menu:file:lan"),
                sep(4),
                take(&p, "menu:file:settings"),
            ])
        }
        "edit" => finish(vec![
            take(&p, "menu:edit:undo"),
            take(&p, "menu:edit:redo"),
            sep(1),
            take(&p, "menu:edit:cut"),
            take(&p, "menu:edit:copy"),
            command(core, "menu:edit:copy-image", "Copy as image", Action::CopyAsImage, false, !action::enabled(Action::CopyAsImage, state)),
            command(core, "menu:edit:copy-file", "Copy as file", Action::CopyAsFile, false, !action::enabled(Action::CopyAsFile, state)),
            take(&p, "menu:edit:paste"),
            take(&p, "menu:edit:duplicate"),
            sep(2),
            command(core, "menu:edit:note", "Note", Action::NewText, false, ro || no_board),
            named(&p, "menu:insert:draw", "Draw"),
            sep(3),
            Some(sub_item("menu:sub:edit:insert", &tr("Insert"), open("insert"), ro)),
            take(&p, "menu:obj:edit"),
            take(&p, "menu:obj:detach-ink"),
        ]),
        "images" => finish(vec![
            named(&p, "menu:edit:select-all", "Select all"),
            sep(1),
            Some(sub_item("menu:sub:images:selection", &tr("Selection"), open("selection"), false)),
            Some(sub_item("menu:sub:images:arrange", &tr("Arrange"), open("arrange"), false)),
            Some(sub_item("menu:sub:images:align", &tr("Align"), open("align"), false)),
            Some(sub_item("menu:sub:images:normalize", &tr("Normalize"), open("normalize"), false)),
            Some(sub_item("menu:sub:images:layout", &tr("Layout"), open("layout"), false)),
            sep(2),
            command(core, "menu:images:manage", "Manage images", Action::ManageImages, false, no_board),
            named(&p, "menu:img:replace", "Replace image…"),
            command(core, "menu:images:relink", "Relink missing images", Action::RelinkMissingImages, false, ro || no_board),
            sep(3),
            Some(sub_item("menu:sub:images:transform", &tr("Transform"), open("transform"), false)),
            take(&p, "menu:edit:select-duplicates"),
            take(&p, "menu:file:clean-media"),
        ]),
        "mode" => finish(vec![
            command(
                core,
                "menu:mode:transparent",
                "Transparent to mouse",
                Action::TransparentToMouse,
                crate::modes::setting(core, "overlayClickThrough"),
                false,
            ),
            named(&p, "menu:view:overlay", "Overlay selection"),
            take(&p, "menu:view:top"),
            take(&p, "menu:view:top-of"),
            take(&p, "menu:view:bottom"),
            sep(1),
            take(&p, "menu:view:focus"),
        ]),
        "canvas" => finish(vec![
            Some(sub_item("menu:sub:canvas:grid", &tr("Grid"), open("grid"), false)),
            sep(1),
            take(&p, "menu:view:reset"),
            named(&p, "menu:view:actual", "Reset camera zoom"),
            named(&p, "menu:view:lock-canvas", "Lock canvas"),
            named(&p, "menu:view:gray", "Grayscale"),
            named(&p, "menu:view:optimize", "Optimize"),
            sep(2),
            take(&p, "menu:view:fit-board"),
            take(&p, "menu:view:fit-all"),
            take(&p, "menu:view:zoom-in"),
            take(&p, "menu:view:zoom-out"),
            take(&p, "menu:view:flip-h"),
            command(core, "menu:canvas:pack-optimize", "Pack all and optimize", Action::PackAllAndOptimize, false, ro || !state.has_items),
            Some(sub_item("menu:sub:canvas:filter", &tr("View filter"), open("filter"), false)),
        ]),
        "window" => finish(vec![
            command(core, "menu:window:maximize", "Maximize", Action::Maximize, false, false),
            command(core, "menu:window:minimize", "Minimize", Action::Minimize, false, false),
            command(core, "menu:window:resize", "Resize to selection", Action::ResizeToSelection, false, !state.has_selection),
            command(core, "menu:window:lock", "Lock window", Action::LockWindow, core.modes.window_locked, false),
            command(core, "menu:window:new", "New window", Action::NewWindow, false, false),
            sep(1),
            take(&p, "menu:file:new-tab"),
            take(&p, "menu:file:close-tab"),
            take(&p, "menu:view:next-tab"),
            take(&p, "menu:view:prev-tab"),
            take(&p, "menu:file:move-tab-window"),
            sep(2),
            named(&p, "menu:view:layers", "Hierarchy"),
            take(&p, "menu:obj:properties"),
            take(&p, "menu:view:comments"),
            take(&p, "menu:view:minimap"),
            take(&p, "menu:view:pin-toolbars"),
            take(&p, "menu:view:palette"),
        ]),
        "help" => help_items(core),
        _ => Vec::new(),
    }
}

pub(super) fn submenu_rows(core: &Core, state: &action::State, cat: &str, sub: &str) -> Vec<Node> {
    use crate::arrange::Layout;
    let p = pool(core, state);
    let no_layout = !state.has_items;
    match (cat, sub) {
        ("file", "recent") | ("file", "templates") | ("file", "export") => submenu_items(core, state, "file", sub),
        ("edit", "insert") => finish(vec![
            take(&p, "menu:insert:url"),
            take(&p, "menu:insert:capture"),
            sep(1),
            take(&p, "menu:insert:text"),
            take(&p, "menu:insert:note"),
            take(&p, "menu:insert:swatch"),
            take(&p, "menu:insert:chip"),
            take(&p, "menu:insert:table"),
            take(&p, "menu:insert:sticker"),
            sep(2),
            take(&p, "menu:insert:rectangle"),
            take(&p, "menu:insert:ellipse"),
            take(&p, "menu:insert:connector"),
            sep(3),
            take(&p, "menu:insert:frame"),
            take(&p, "menu:insert:page"),
            take(&p, "menu:insert:eyedropper"),
        ]),
        ("images", "selection") => finish(vec![
            named(&p, "menu:img:reset-crop", "Reset cropping"),
            named(&p, "menu:img:reset", "Reset transform"),
            named(&p, "menu:img:source", "Open source"),
            named(&p, "menu:img:nearest", "Toggle pixel-art sharp"),
            named(&p, "menu:img:grayscale", "Toggle grayscale"),
            take(&p, "menu:obj:lock"),
            take(&p, "menu:obj:group"),
            take(&p, "menu:obj:ungroup"),
            command(core, "menu:obj:parent", "Parent", Action::ParentItems, false, !action::enabled(Action::ParentItems, state)),
            take(&p, "menu:obj:group-lock"),
            take(&p, "menu:obj:rename"),
            sep(1),
            named(&p, "menu:img:crop", "Crop image"),
            named(&p, "menu:obj:comments", "Comment"),
            sep(2),
            take(&p, "menu:img:flip-h"),
            take(&p, "menu:img:flip-v"),
            sep(3),
            named(&p, "menu:obj:back", "Send to back"),
            named(&p, "menu:obj:front", "Send to front"),
            sep(4),
            take(&p, "menu:view:slideshow"),
            sep(5),
            take(&p, "menu:edit:delete"),
        ]),
        // Arrange: positions only (sizes untouched).
        ("images", "arrange") => {
            let layout = |id: &str, label: &'static str, action: Action| {
                item(id, &tr(label), None, sc(core, action).as_deref(), false, no_layout, false)
            };
            finish(vec![
                take(&p, "menu:arr:pack"),
                take(&p, "menu:align:stack"),
                take(&p, "menu:arr:grid"),
                take(&p, "menu:arr:row"),
                take(&p, "menu:arr:column"),
                take(&p, "menu:arr:inside"),
                sep(1),
                Some(layout("menu:arr:name", "By name", Action::Arrange(Layout::Name))),
                Some(layout("menu:arr:path", "By path", Action::Arrange(Layout::Path))),
                Some(layout("menu:arr:order", "By order", Action::Arrange(Layout::Order))),
                Some(layout("menu:arr:addition", "By addition", Action::Arrange(Layout::Addition))),
                Some(layout("menu:arr:random", "Randomly", Action::Arrange(Layout::Random))),
                take(&p, "menu:sort:color"),
                take(&p, "menu:sort:reverse"),
            ])
        }
        // Align: positions on one axis only.
        ("images", "align") => finish(vec![
            named(&p, "menu:align:left", "Left"),
            named(&p, "menu:align:right", "Right"),
            named(&p, "menu:align:top", "Top"),
            named(&p, "menu:align:bottom", "Bottom"),
            take(&p, "menu:align:center-h"),
            take(&p, "menu:align:center-v"),
            sep(1),
            named(&p, "menu:align:dist-h", "Distribute horizontal"),
            named(&p, "menu:align:dist-v", "Distribute vertical"),
        ]),
        // Layout: special presets that mix size and position.
        ("images", "layout") => finish(vec![
            take(&p, "menu:arr:fit"),
            take(&p, "menu:arr:justify"),
        ]),
        ("images", "normalize") => {
            let first = crate::modes::setting(core, "normalizeFromFirst");
            finish(vec![
                Some(check_item("menu:eq:from-first", &tr("From first"), sc(core, Action::NormalizeFromFirst).as_deref(), first, false)),
                Some(check_item("menu:eq:average", &tr("Average"), None, !first, false)),
                sep(1),
                named(&p, "menu:eq:height", "Height"),
                named(&p, "menu:eq:width", "Width"),
                named(&p, "menu:eq:size", "Size"),
                named(&p, "menu:eq:area", "Area"),
                named(&p, "menu:eq:scale", "Scale"),
            ])
        }
        ("images", "transform") => finish(vec![
            take(&p, "menu:img:rotate-left"),
            take(&p, "menu:img:rotate-right"),
            take(&p, "menu:img:reset-rotation"),
            sep(1),
            take(&p, "menu:img:raw"),
            take(&p, "menu:img:ratio"),
            sep(2),
            take(&p, "menu:obj:forward"),
            take(&p, "menu:obj:backward"),
        ]),
        ("canvas", "grid") => {
            let grid = match core.settings().get("grid") {
                Some(crate::settings::Value::Text(mode)) => mode.clone(),
                _ => "dots".to_owned(),
            };
            let radio = |id: &str, label: &'static str, key: &str| check_item(id, &tr(label), None, grid == key, false);
            finish(vec![
                Some(radio("menu:grid:none", "None", "none")),
                Some(radio("menu:grid:lines", "Lines", "lines")),
                Some(radio("menu:grid:dots", "Dots", "dots")),
                sep(1),
                take(&p, "menu:view:snap"),
            ])
        }
        ("canvas", "filter") => submenu_items(core, state, "view", "filter"),
        _ => Vec::new(),
    }
}

/// Right-click menu groups that open a submenu beside the root, in PureRef's order.
pub(crate) const CTX_GROUPS: [(&str, &str); 7] = [
    ("copy", tr_key("Copy")),
    ("mode", tr_key("Mode")),
    ("window", tr_key("Window")),
    ("canvas", tr_key("Canvas")),
    ("images", tr_key("Images")),
    ("save", tr_key("Save")),
    ("open", tr_key("Open")),
];

/// Rows of one right-click group (or of one nested submenu `sub` inside it), ids rewritten for the context
/// menu: commands become `ctx:m:<id>` (forwarded to the main menu handler), submenu triggers become
/// `ctx:sub:<group>/<sub>`; `sub` marks the open nested trigger. The nested rows are [`ctx_sub_rows`].
pub(crate) fn ctx_rows(core: &Core, state: &action::State, group: &str, sub: Option<&str>) -> Vec<Node> {
    let cat = match group {
        "save" | "open" => "file",
        "copy" => "edit",
        other => other,
    };
    let from_file = |ids: &[&str]| -> Vec<Node> {
        let rows = dropdown_rows(core, state, "file", None);
        let mut out = Vec::new();
        for id in ids {
            if *id == "-" {
                out.push(Node::leaf("menu:pr:sep-ctx", Widget::Divider));
            } else if let Some(n) = rows.iter().find(|n| n.id == *id) {
                out.push(n.clone());
            }
        }
        trim_dividers(out)
    };
    let rows = match group {
        "copy" => {
            let rows = dropdown_rows(core, state, "edit", None);
            ["menu:edit:cut", "menu:edit:copy", "menu:edit:copy-image", "menu:edit:copy-file"]
                .iter()
                .filter_map(|id| rows.iter().find(|n| n.id == *id).cloned())
                .collect()
        }
        "save" => from_file(&["menu:file:save", "menu:file:save-copy", "menu:sub:file:export", "menu:file:rename"]),
        "open" => from_file(&[
            "menu:file:open",
            "menu:sub:file:recent",
            "menu:file:most-recent",
            "menu:insert:import",
            "menu:file:location",
            "-",
            "menu:file:library",
            "menu:sub:file:templates",
        ]),
        _ => dropdown_rows(core, state, cat, None),
    };
    rewrite_ctx_rows(rows, group, sub)
}

/// Rows of the nested submenu `sub` of right-click group `group` (its own cascade column).
pub(crate) fn ctx_sub_rows(core: &Core, state: &action::State, group: &str, sub: &str) -> Vec<Node> {
    let cat = match group {
        "save" | "open" => "file",
        "copy" => "edit",
        other => other,
    };
    rewrite_ctx_rows(submenu_rows(core, state, cat, sub), group, None)
}

fn rewrite_ctx_rows(rows: Vec<Node>, group: &str, open: Option<&str>) -> Vec<Node> {
    rows.into_iter()
        .filter(|n| n.id != "menu:sub:canvas:filter")
        .map(|mut n| {
            if let Some(rest) = n.id.strip_prefix("menu:sub:") {
                let key = rest.split_once(':').map_or(rest, |(_, s)| s);
                let (label, disabled) = match &n.widget {
                    Widget::Button { label, disabled, .. } => (label.clone(), *disabled),
                    _ => (String::new(), false),
                };
                return sub_item(&format!("ctx:sub:{group}/{key}"), &label, open == Some(key), disabled);
            }
            if let Some(rest) = n.id.strip_prefix("menu:") {
                n.id = format!("ctx:m:{rest}");
            }
            n
        })
        .collect()
}
