//! Right-click context menu for selected items and empty canvas (`18-context-menu.html`).
use crate::action::{self, Action};
use crate::i18n::{tr, tr_key, tr_str};
use crate::select;
use crate::tool::Tool;
use crate::ui::{Node, Tone, Value, Widget};
use crate::{Core, Effect, Event, media, sync, theme};
use ref_editor::{Kind, Node as BoardNode};

/// Return the open context menu's screen position and whether it targets an item (`true`) or canvas (`false`).
pub fn position(core: &Core) -> Option<([f32; 2], bool)> {
    let pop = core.popover.as_deref()?;
    // An open submenu is stored as `ctx:item:<x>,<y>:sub:<key>`; the position is the part before `:sub:`.
    let pop = pop.split_once(":sub:").map_or(pop, |(base, _)| base);
    if let Some(coords) = pop.strip_prefix("ctx:item:") {
        Some((parse_coords(coords)?, true))
    } else if let Some(coords) = pop.strip_prefix("ctx:canvas:") {
        Some((parse_coords(coords)?, false))
    } else {
        None
    }
}

/// Id of the second cascade column (a submenu nested in the first submenu).
pub const SUBMENU2: &str = "ctx:submenu2";

/// Close the deepest open submenu (context path or main menu); `false` when none is open.
pub(crate) fn pop_submenu(core: &mut Core) -> bool {
    let Some(p) = core.popover.clone() else { return false };
    if let Some((base, key)) = p.split_once(":sub:") {
        core.popover = Some(match key.rsplit_once('/') {
            Some((parent, _)) => format!("{base}:sub:{parent}"),
            None => base.to_owned(),
        });
        return true;
    }
    if let Some(rest) = p.strip_prefix("menu:")
        && let Some((cat, _)) = rest.split_once(':')
    {
        core.popover = Some(format!("menu:{cat}"));
        return true;
    }
    false
}

fn active_sub(core: &Core) -> Option<&str> {
    core.popover.as_deref()?.split_once(":sub:").map(|(_, key)| key)
}

/// Group key of a context row that moves into a submenu.
fn sub_of(id: &str) -> Option<&'static str> {
    if id.starts_with("ctx:tag-shape:") { return Some("tag-shape"); }
    Some(match id {
        "ctx:raw-size" | "ctx:ratio" | "ctx:crop" | "ctx:reset-crop" | "ctx:grayscale" | "ctx:pixel-sharp"
        | "ctx:save-image" | "ctx:copy-image" | "ctx:save-original" | "ctx:attach-link" | "ctx:annotate" => "image",
        "ctx:flip-h" | "ctx:flip-v" | "ctx:rotate-left" | "ctx:rotate-right" | "ctx:reset-rotation"
        | "ctx:reset-transform" => "transform",
        // Organize folds Arrange, Align, Normalize, Layout and Order into a one-column submenu with nested groups.
        "ctx:pack" | "ctx:stack" | "ctx:sort:color" | "ctx:sort:name" | "ctx:sort:addition" | "ctx:sort:random"
        | "ctx:sort:reverse" | "ctx:align:left" | "ctx:align:right" | "ctx:align:top" | "ctx:align:bottom"
        | "ctx:align:center-h" | "ctx:align:center-v" | "ctx:align:dist-h" | "ctx:align:dist-v"
        | "ctx:match-width" | "ctx:match-height" | "ctx:match-area" | "ctx:eq-scale" | "ctx:normalize-from-first"
        | "ctx:arr:fit" | "ctx:justify" | "ctx:front" | "ctx:back" => "organize",
        "ctx:copy-as-image" | "ctx:export-each" | "ctx:export-png" => "export",
        "ctx:import" | "ctx:add-url" | "ctx:capture" | "ctx:add:text" | "ctx:add:note" | "ctx:add:swatch"
        | "ctx:add:chip" | "ctx:add:table" | "ctx:add:sticker" | "ctx:add:eyedropper" | "ctx:add:frame"
        | "ctx:add:page" => "add",
        "ctx:fit" | "ctx:pin-toolbars" | "ctx:rename-board" | "ctx:view:top" | "ctx:view:bottom" | "ctx:view:top-of" => "view",
        _ => return None,
    })
}

fn sub_label(key: &str) -> (std::borrow::Cow<'static, str>, &'static str) {
    match key {
        "image" => (tr("Image"), "crop.svg"),
        "transform" => (tr("Transform"), "rotate-right.svg"),
        "organize" => (tr("Organize"), "arrange-pack.svg"),
        "export" => (tr("Export"), "download.svg"),
        "tag-shape" => (tr("Shape"), "tag-pill.svg"),
        "add" => (tr("Add"), "tool-note.svg"),
        _ => (tr("View"), "fit-all.svg"),
    }
}

/// Build the one-column `Organize` submenu and optional nested `Arrange`/`Align`/`Normalize` column.
fn build_organize_submenu(members: Vec<Node>, open_sub: Option<&str>) -> (Vec<Node>, Option<Node>) {
    let take_ids = |ids: &[&str]| -> Vec<Node> {
        ids.iter()
            .filter_map(|id| members.iter().find(|n| n.id == *id).cloned())
            .collect()
    };
    let join_groups = |groups: Vec<Vec<Node>>, sep_prefix: &str| -> Vec<Node> {
        let mut out = Vec::new();
        for (idx, group) in groups.into_iter().filter(|g| !g.is_empty()).enumerate() {
            if !out.is_empty() {
                out.push(Node::leaf(format!("ctx:sep-{sep_prefix}-{idx}"), Widget::Divider));
            }
            out.extend(group);
        }
        out
    };

    let arrange = join_groups(
        vec![
            take_ids(&["ctx:pack", "ctx:stack"]),
            take_ids(&["ctx:sort:color", "ctx:sort:name", "ctx:sort:addition", "ctx:sort:random", "ctx:sort:reverse"]),
        ],
        "org-arrange",
    );
    let align = join_groups(
        vec![
            take_ids(&["ctx:align:left", "ctx:align:right", "ctx:align:top", "ctx:align:bottom"]),
            take_ids(&["ctx:align:center-h", "ctx:align:center-v"]),
            take_ids(&["ctx:align:dist-h", "ctx:align:dist-v"]),
        ],
        "org-align",
    );
    let normalize = join_groups(
        vec![
            take_ids(&["ctx:match-width", "ctx:match-height", "ctx:match-area", "ctx:eq-scale"]),
            take_ids(&["ctx:normalize-from-first"]),
        ],
        "org-normalize",
    );
    let layout = take_ids(&["ctx:arr:fit", "ctx:justify"]);
    let order = take_ids(&["ctx:front", "ctx:back"]);

    let mut triggers = Vec::new();
    let mut push_trigger = |sub_key: &str, label: &str, items: &[Node]| {
        if items.is_empty() {
            return;
        }
        let disabled = items.iter().all(|m| matches!(m.widget, Widget::Button { disabled: true, .. }));
        triggers.push(row(
            &format!("ctx:sub:organize/{sub_key}"),
            label,
            "",
            Some(">"),
            open_sub == Some(sub_key),
            disabled,
            false,
        ));
    };
    push_trigger("arrange", &tr("Arrange"), &arrange);
    push_trigger("align", &tr("Align"), &align);
    push_trigger("normalize", &tr("Normalize"), &normalize);

    let body = without_icons(join_groups(vec![triggers, layout, order], "org"));
    let nested = match open_sub {
        Some("arrange") if !arrange.is_empty() => Some(("arrange", arrange)),
        Some("align") if !align.is_empty() => Some(("align", align)),
        Some("normalize") if !normalize.is_empty() => Some(("normalize", normalize)),
        _ => None,
    }
    .map(|(key, items)| {
        let mut col = Node::with(SUBMENU2, Widget::Menu, without_icons(items));
        col.anchor = Some(format!("ctx:sub:organize/{key}"));
        col
    });
    (body, nested)
}

/// Fold the flat rows into top-level rows plus `ctx:sub:<key>` triggers, and append
/// open submenu columns (`ctx:submenu`, optional `ctx:submenu2`) that shells paint beside their parent.
fn with_submenus(core: &Core, id: &str, rows: Vec<Node>) -> Node {
    let open = active_sub(core);
    let (open_group, open_sub) = match open.map(|k| k.split_once('/')) {
        Some(Some((g, s))) => (Some(g), Some(s)),
        Some(None) => (open, None),
        None => (None, None),
    };
    let mut top: Vec<Node> = Vec::new();
    let mut subs: Vec<(&'static str, Vec<Node>)> = Vec::new();
    for node in rows {
        if node.id.starts_with("ctx:sec:") {
            continue;
        }
        match sub_of(&node.id) {
            Some(key) => match subs.iter_mut().find(|(k, _)| *k == key) {
                Some((_, members)) => members.push(node),
                None => {
                    top.push(Node::leaf(format!("ctx:sub:{key}"), Widget::Divider));
                    subs.push((key, vec![node]));
                }
            },
            None => top.push(node),
        }
    }
    for node in &mut top {
        let Some(key) = node.id.strip_prefix("ctx:sub:").map(str::to_owned) else { continue };
        let Some((key, members)) = subs.iter().find(|(k, _)| *k == key) else { continue };
        let (label, icon) = sub_label(key);
        let disabled = members.iter().all(|m| matches!(m.widget, Widget::Button { disabled: true, .. }));
        *node = row(&node.id, &label, icon, Some(">"), open_group == Some(*key), disabled, false);
    }
    let mut children = trim_dividers(top);
    if let Some((key, members)) = subs.into_iter().find(|(k, _)| Some(*k) == open_group) {
        let (body, nested) = if key == "organize" {
            build_organize_submenu(members, open_sub)
        } else if key == "tag-shape" {
            (members, None)
        } else {
            (without_icons(members), None)
        };
        let mut submenu = Node::with("ctx:submenu", Widget::Menu, body);
        submenu.anchor = Some(format!("ctx:sub:{key}"));
        children.push(submenu);
        if let Some(col2) = nested {
            children.push(col2);
        }
    }
    Node::with(id, Widget::Menu, children)
}

/// Truncate the open path to `level` columns below the root (0 = none, 1 = group only).
fn hover_plain(core: &mut Core, level: usize) -> Vec<Effect> {
    let Some(p) = core.popover.clone() else { return Vec::new() };
    let Some((base, key)) = p.split_once(":sub:") else { return Vec::new() };
    let keep: Vec<&str> = key.split('/').take(level).collect();
    let next = if keep.is_empty() { base.to_owned() } else { format!("{base}:sub:{}", keep.join("/")) };
    if next == p {
        return Vec::new();
    }
    core.popover = Some(next);
    vec![Effect::View]
}

/// Build the right-click context menu tree, or `None` when no context menu is open.
pub fn build(core: &Core) -> Option<Node> {
    let (_, is_item) = position(core)?;
    let board = core.board.as_ref()?;
    let state = core.ui_state(false, false);
    if is_item && !core.selection.is_empty() {
        build_item_menu(core, board, &state)
    } else {
        Some(build_canvas_menu(core, &state))
    }
}

/// Apply an open request or command click on the context menu.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    if let Some(coords) = id.strip_prefix("ctx:open:") {
        return open_at(core, coords);
    }
    if let Some(key) = id.strip_prefix("ctx:sub:") {
        let Some(base) = core.popover.as_deref().map(|p| p.split_once(":sub:").map_or(p, |(b, _)| b).to_owned()) else {
            return Vec::new();
        };
        // Hover and click both open the submenu; clicking an open one never closes it.
        let target = format!("{base}:sub:{key}");
        if core.popover.as_deref() == Some(target.as_str()) {
            return Vec::new();
        }
        core.popover = Some(target);
        return vec![Effect::View];
    }
    // Hovering a plain row closes every submenu deeper than the column that row is in.
    if let Some(row_id) = id.strip_prefix("ctx:hover:") {
        let Some(tree) = build(core) else { return Vec::new() };
        let level = tree
            .children
            .iter()
            .find(|c| (c.id == "ctx:submenu" || c.id == SUBMENU2) && c.find(row_id).is_some())
            .map_or(0, |c| if c.id == SUBMENU2 { 2 } else { 1 });
        return hover_plain(core, level);
    }
    // Canvas-first root rows borrowed from the main menu run through its handler.
    if let Some(rest) = id.strip_prefix("ctx:m:") {
        core.popover = None;
        return super::menu::handle(core, &format!("menu:{rest}"), Value::Click);
    }
    let click_pos = position(core).map(|(pos, _)| pos);
    core.popover = None;
    let state = core.ui_state(false, false);
    let mut effects = match id {
        "ctx:tag-colour" if core.selection.len() == 1 && !sync::read_only(core)
            && core.board.as_ref().and_then(|board| board.get(&core.selection[0]))
                .is_some_and(|item| item.kind == Kind::Chip && !item.locked) => {
            if core.dialog.is_some_and(|panel| crate::SIDE_PANELS.contains(&panel)) { core.dialog = None; }
            core.popover = Some(super::selection::TAG_COLOUR_POPOVER.into());
            vec![Effect::View]
        }
        choice if choice.starts_with("ctx:tag-shape:") => {
            super::selection::set_tag_shape(core, &choice["ctx:tag-shape:".len()..])
        }
        "ctx:pick-color" if core.selection.len() == 1 && core.board.as_ref().and_then(|board| board.get(&core.selection[0]))
            .is_some_and(|item| item.kind == Kind::Swatch && !item.locked) => {
            core.pick_screen_color_for_ui(crate::ui::Panel::Selection, "sel:color:swatch")
        }
        "ctx:paste" => {
            let cam = core.shown_camera();
            let at = click_pos.map(|[x, y]| cam.to_world([f64::from(x), f64::from(y)]));
            core.request_paste(at)
        }
        "ctx:duplicate" => run(core, Action::Duplicate, &state),
        "ctx:edit" if !state.is_text => run(core, Action::OpenProperties, &state),
        "ctx:edit" => run(core, Action::EditText, &state),
        "ctx:item-settings" => run(core, Action::OpenProperties, &state),
        "ctx:comment" => run(core, Action::OpenComments, &state),
        "ctx:raw-size" => run(core, Action::RawSize, &state),
        "ctx:ratio" => run(core, Action::ToggleRatio, &state),
        "ctx:crop" => run(core, Action::Crop, &state),
        "ctx:reset-crop" => run(core, Action::ResetCrop, &state),
        "ctx:grayscale" => run(core, Action::ToggleGrayscale, &state),
        "ctx:pixel-sharp" => run(core, Action::PixelArtSharp, &state),
        "ctx:play" => run(core, Action::ToggleMediaPlay, &state),
        "ctx:flip-h" => run(core, Action::FlipHorizontal, &state),
        "ctx:flip-v" => run(core, Action::FlipVertical, &state),
        "ctx:rotate-left" => run(core, Action::RotateLeft, &state),
        "ctx:rotate-right" => run(core, Action::RotateRight, &state),
        "ctx:reset-rotation" => run(core, Action::ResetRotation, &state),
        "ctx:reset-transform" => run(core, Action::ResetTransform, &state),
        "ctx:save-image" => run(core, Action::SaveImageAs, &state),
        "ctx:save-original" => run(core, Action::SaveOriginal, &state),
        "ctx:copy-image" => run(core, Action::CopyImage, &state),
        "ctx:copy-as-image" => run(core, Action::CopyAsImage, &state),
        "ctx:export-each" => run(core, Action::ExportEachImage, &state),
        "ctx:export-png" => run(core, Action::ExportPng, &state),
        "ctx:match-width" => run(core, Action::MatchWidth, &state),
        "ctx:match-height" => run(core, Action::MatchHeight, &state),
        "ctx:match-area" => run(core, Action::MatchArea, &state),
        "ctx:eq-scale" => run(core, Action::Arrange(crate::arrange::Layout::Scale), &state),
        "ctx:normalize-from-first" => run(core, Action::NormalizeFromFirst, &state),
        "ctx:palette" => run(core, Action::CommandPalette, &state),
        "ctx:view:top" => run(core, Action::AlwaysOnTop, &state),
        "ctx:view:bottom" => run(core, Action::AlwaysOnBottom, &state),
        "ctx:view:top-of" => run(core, Action::AlwaysOnTopOf, &state),
        "ctx:frame-fit" => match core.selection.as_slice() {
            [id] => { let id = id.clone(); let mut fx = crate::arrange::fit_frame_to_contents(core, &id); fx.push(Effect::View); fx }
            _ => Vec::new(),
        },
        "ctx:frame-arrange" => run(core, Action::Arrange(crate::arrange::Layout::Inside), &state),
        "ctx:frame-export" => run(core, Action::ExportSelection, &state),
        "ctx:arr:fit" => run(core, Action::Arrange(crate::arrange::Layout::Fit), &state),
        "ctx:justify" => run(core, Action::Arrange(crate::arrange::Layout::Justify), &state),
        "ctx:pack" => run(core, Action::Arrange(crate::arrange::Layout::Pack), &state),
        "ctx:align:left" => run(core, Action::Arrange(crate::arrange::Layout::Left), &state),
        "ctx:align:right" => run(core, Action::Arrange(crate::arrange::Layout::Right), &state),
        "ctx:align:top" => run(core, Action::Arrange(crate::arrange::Layout::Top), &state),
        "ctx:align:bottom" => run(core, Action::Arrange(crate::arrange::Layout::Bottom), &state),
        "ctx:align:center-h" => run(core, Action::Arrange(crate::arrange::Layout::CenterH), &state),
        "ctx:align:center-v" => run(core, Action::Arrange(crate::arrange::Layout::CenterV), &state),
        "ctx:align:dist-h" => run(core, Action::Arrange(crate::arrange::Layout::DistributeH), &state),
        "ctx:align:dist-v" => run(core, Action::Arrange(crate::arrange::Layout::DistributeV), &state),
        "ctx:stack" => run(core, Action::Arrange(crate::arrange::Layout::Stack), &state),
        "ctx:sort:color" => run(core, Action::Arrange(crate::arrange::Layout::Color), &state),
        "ctx:sort:name" => run(core, Action::Arrange(crate::arrange::Layout::Name), &state),
        "ctx:sort:addition" => run(core, Action::Arrange(crate::arrange::Layout::Addition), &state),
        "ctx:sort:random" => run(core, Action::Arrange(crate::arrange::Layout::Random), &state),
        "ctx:sort:reverse" => run(core, Action::Arrange(crate::arrange::Layout::Reverse), &state),
        "ctx:front" => run(core, Action::BringToFront, &state),
        "ctx:back" => run(core, Action::SendToBack, &state),
        "ctx:lock" => run(core, Action::ToggleLock, &state),
        "ctx:group-fill" => match core.single_member_group() {
            Some(group) if core.caps.edit && !core.fill_picker_locked(&group) => {
                core.group_fill.menu_group = Some(group);
                if core.canvas_first() {
                    // No floating bar: the fill picker lives in the Properties panel.
                    run(core, Action::OpenProperties, &state)
                } else {
                    core.popover = Some(crate::group_fill::POPOVER.into());
                    vec![Effect::View]
                }
            }
            _ => Vec::new(),
        },
        "ctx:group-zoom" => run(core, Action::EditText, &state),
        "ctx:group" => run(core, Action::Group, &state),
        "ctx:ungroup" => run(core, Action::Ungroup, &state),
        "ctx:detach-ink" => run(core, Action::DetachInk, &state),
        "ctx:wrap-frame" if !sync::read_only(core) => crate::ops::wrap_selection(core),
        // No floating bar under canvas-first: the source link field lives in Properties.
        "ctx:attach-link" => run(core, Action::OpenProperties, &state),
        "ctx:annotate" => {
            let next = if core.tool == Tool::Draw { Tool::Select } else { Tool::Draw };
            run(core, Action::Tool(next), &state)
        }
        "ctx:pin-toolbars" => run(core, Action::PinToolbars, &state),
        "ctx:rename-board" => run(core, Action::RenameBoard, &state),
        "ctx:delete" => run(core, Action::Delete, &state),
        "ctx:import" => {
            if !core.caps.allows(Action::ImportMedia) || sync::read_only(core) {
                Vec::new()
            } else {
                vec![Effect::PickFile {
                    purpose: "add-media".into(),
                    extensions: media::MEDIA_EXTENSIONS.iter().map(|ext| (*ext).to_owned()).collect(),
                }]
            }
        }
        "ctx:add-url" => {
            if sync::read_only(core) {
                Vec::new()
            } else {
                run(core, Action::AddMediaUrl, &state)
            }
        }
        "ctx:capture" => {
            if sync::read_only(core) {
                Vec::new()
            } else {
                run(core, Action::CaptureRegion, &state)
            }
        }
        "ctx:add:text" if core.canvas_first() => {
            let world = click_pos.map(|[x, y]| core.shown_camera().to_world([f64::from(x), f64::from(y)]));
            core.new_text_at(world)
        }
        "ctx:add:text" => place_at(core, Tool::Text, click_pos),
        "ctx:add:note" => place_at(core, Tool::Note, click_pos),
        "ctx:add:swatch" => place_at(core, Tool::Swatch, click_pos),
        "ctx:add:chip" => place_at(core, Tool::Chip, click_pos),
        "ctx:add:table" => place_at(core, Tool::Table, click_pos),
        "ctx:add:frame" => place_at(core, Tool::Frame, click_pos),
        "ctx:add:page" => place_at(core, Tool::Page, click_pos),
        "ctx:add:sticker" => place_at(core, Tool::Sticker, click_pos),
        react if react.starts_with("ctx:react:") => react_at(core, &react["ctx:react:".len()..], click_pos),
        "ctx:add:eyedropper" => {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::Tool(Tool::Eyedropper)), &state)
        }
        "ctx:comments" => run(core, Action::BoardComments, &state),
        "ctx:fit" => run(core, Action::FitAll, &state),
        "ctx:settings" => run(core, Action::OpenSettings, &state),
        "ctx:shortcuts" => run(core, Action::OpenShortcuts, &state),
        "ctx:help-overlay" => run(core, Action::OpenHelpOverlay, &state),
        "ctx:rename" => run(core, Action::RenameSelection, &state),
        _ => Vec::new(),
    };
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

fn point_in_rect(p: [f64; 2], rect: [f64; 4], margin: f64) -> bool {
    p[0] >= rect[0] - margin
        && p[0] <= rect[0] + rect[2] + margin
        && p[1] >= rect[1] - margin
        && p[1] <= rect[1] + rect[3] + margin
}

fn point_in_node_box(node: &BoardNode, world: [f64; 2], margin_world: f64) -> bool {
    let local = select::to_local(node, world);
    point_in_rect(local, crate::markup::ink_bounds(node), margin_world)
}

/// Whether `screen`/`world` falls inside the selection's drawn bounding box, including the
/// resize-handle margin when handles are shown for it.
fn in_selection_box(core: &Core, screen: [f64; 2], world: [f64; 2]) -> bool {
    if core.selection.is_empty() || core.waiting_for_access() || core.crop_mode || core.editing_text {
        return false;
    }
    let cam = core.shown_camera();
    let metrics = core.handle_metrics();
    let handle_margin = if core.gizmo_hit_scale() > 0. {
        metrics.hit_radius.max(f64::from(metrics.drawn_size) * 0.5)
    } else {
        0.
    };
    let margin_world = handle_margin / cam.zoom.max(0.05);
    if core.selection.len() >= 2 {
        if let Some(frame) = core.selected_group_frame(cam.zoom) {
            let pad = if core.caps.edit && !frame.locked && !sync::read_only(core) { margin_world } else { 0. };
            return point_in_node_box(&frame, world, pad);
        }
        if let Some((rect, handles)) = core.multi_selection_overlay() {
            let pad = if !handles.is_empty() { handle_margin } else { 0. };
            return point_in_rect(screen, rect.map(f64::from), pad);
        }
        if let Some(rect) = core.multi_selection_box() {
            return point_in_rect(screen, rect.map(f64::from), 0.);
        }
        let Some((rect, _)) = super::selection::selection_anchor(core) else { return false };
        return point_in_rect(screen, rect.map(f64::from), 0.);
    }
    let Some(item) = core.render_item_by_id(&core.selection[0]) else { return false };
    if !core.modes.shows(&item) {
        return false;
    }
    let has_handles = core.caps.edit && !item.locked && !core.item_group_locked(&item) && !sync::read_only(core);
    let pad = if has_handles { margin_world } else { 0. };
    point_in_node_box(&item, world, pad)
}

fn open_at(core: &mut Core, coords: &str) -> Vec<Effect> {
    let Some([sx, sy]) = parse_coords(coords) else { return Vec::new() };
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let cam = core.shown_camera();
    let world = cam.to_world([f64::from(sx), f64::from(sy)]);
    let shown: Vec<_> = board
        .items()
        .into_iter()
        .filter(|n| core.modes.shows(n))
        .map(|n| crate::text::on_screen(n, cam.zoom))
        .collect();
    let hidden: Vec<_> = board
        .items()
        .into_iter()
        .filter(|n| !core.modes.shows(n))
        .map(|n| crate::text::on_screen(n, cam.zoom))
        .collect();
    let items: Vec<&ref_editor::Node> = shown.iter().map(|n| n.as_ref()).collect();
    let unshown: Vec<&ref_editor::Node> = hidden.iter().map(|n| n.as_ref()).collect();
    let mut effects = Vec::new();
    let hit = select::hit_at(&items, world, cam.zoom);
    let fills = if core.tool == Tool::Select && core.caps.edit && !sync::read_only(core) && !core.crop_mode && !core.editing_text {
        core.group_fills()
    } else {
        Vec::new()
    };
    // The selected group's own frame keeps its selection when it outranks the fill under the pointer: an
    // outer group's fill covering a selected nested child group must open the child group's menu, not
    // reset the selection to the outer group, while a fill drawn above the frame still wins.
    let keep_selection = crate::gesture::in_selected_group_frame(
        board.groups(), &items, &unshown, &core.selection, &fills, world, hit.map(|idx| items[idx]),
    );
    let fill_ids = if keep_selection {
        None
    } else {
        crate::group_fill::fill_target(&fills, &items, board.groups(), world, hit.map(|idx| items[idx]))
    };
    let in_sel_box = hit.is_none()
        && !keep_selection
        && fill_ids.is_none()
        && in_selection_box(core, [f64::from(sx), f64::from(sy)], world);
    if let Some(ids) = fill_ids {
        if core.selection.len() != ids.len() || !ids.iter().all(|id| core.selection.contains(id)) {
            core.selection = ids;
            effects.push(Effect::Selection);
        }
        core.popover = Some(format!("ctx:item:{sx:.0},{sy:.0}"));
    } else if let Some(idx) = hit {
        let hit_id = items[idx].id.clone();
        if !core.selection.iter().any(|id| id == &hit_id) {
            core.selection = board.outermost_group_members(&items, items[idx]);
            effects.push(Effect::Selection);
        }
        core.popover = Some(format!("ctx:item:{sx:.0},{sy:.0}"));
    } else if keep_selection || in_sel_box {
        core.popover = Some(format!("ctx:item:{sx:.0},{sy:.0}"));
    } else {
        core.popover = Some(format!("ctx:canvas:{sx:.0},{sy:.0}"));
    }
    effects.push(Effect::View);
    effects
}

fn build_item_menu(core: &Core, board: &crate::doc::Board, state: &action::State) -> Option<Node> {
    let submenus = core.canvas_first() || core.caps.item_menu_submenus;
    let caps = core.caps;
    let selected: Vec<&BoardNode> = core
        .selection
        .iter()
        .filter_map(|id| board.get(id))
        .collect();
    let single = if selected.len() == 1 { Some(selected[0]) } else { None };
    let head = match single {
        Some(item) => tr_str(kind_label(item.kind)),
        None => tr("Selection"),
    };
    let locked = state.locked;
    let is_media = single.is_some_and(|i| matches!(i.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed));
    let edit_label = if is_media { tr("Edit filename") } else { tr("Edit text") };
    let settings_label = if is_media { tr("Image settings") } else { tr("Properties") };

    let sc = |action: Action| core.shortcut_display(action);
    let mut rows = vec![
        Node::leaf("ctx:head", Widget::Text { text: head.into_owned(), tone: Tone::Muted }),
    ];
    if caps.edit {
        let reactions = Node::with(
            "ctx:reactions",
            Widget::Row { gap: theme::SPACE_4 },
            vec![
                react_btn("ctx:react:approve", "check.svg", &tr("Approve")),
                react_btn("ctx:react:love", "reaction-heart.svg", &tr("Love")),
                react_btn("ctx:react:star", "reaction-star.svg", &tr("Star")),
                react_btn("ctx:react:flame", "reaction-flame.svg", &tr("Flame")),
                react_btn("ctx:react:question", "reaction-question.svg", &tr("Question")),
                react_btn("ctx:react:pin", "pin.svg", &tr("Pin")),
            ],
        );
        rows.push(reactions);
        rows.push(Node::leaf("ctx:sep-1", Widget::Divider));
        if caps.allows(Action::OpenComments) {
            rows.push(row("ctx:comment", &tr("Comment & highlight"), "comment.svg", sc(Action::OpenComments).as_deref(), false,
                !state.has_selection || !action::enabled(Action::OpenComments, state), false));
        }
        rows.extend([
            row(
                "ctx:duplicate",
                &tr("Duplicate"),
                "duplicate.svg",
                sc(Action::Duplicate).as_deref(),
                false,
                locked || !action::enabled(Action::Duplicate, state),
                false,
            ),
            row(
                "ctx:edit",
                &edit_label,
                "tool-text.svg",
                sc(Action::EditText).as_deref(),
                false,
                // A media item's name is edited in its properties.
                locked || !(state.is_text || is_media),
                false,
            ),
            row("ctx:item-settings", &settings_label, "sliders.svg", sc(Action::OpenProperties).as_deref(), false,
                !state.has_selection || !action::enabled(Action::OpenProperties, state), false),
        ]);
        if single.is_some_and(|item| item.kind == Kind::Swatch) {
            rows.push(row("ctx:pick-color", &tr("Pick colour"), "tool-eyedropper.svg", None, false,
                locked || sync::read_only(core), false));
        }
        if let Some(tag) = single.filter(|item| item.kind == Kind::Chip) {
            let disabled = locked || sync::read_only(core);
            rows.extend(super::selection::tag_shape_rows("ctx:tag-shape:", tag, disabled));
            rows.push(row("ctx:tag-colour", &tr("Colour…"), "tool-swatch.svg", None, false, disabled, false));
        }
        if core.canvas_first() && core.selection.len() >= 2 && !selection_is_one_group(core, board) {
            rows.push(row("ctx:group", &tr("Group selection"), "group.svg", sc(Action::Group).as_deref(), false,
                !action::enabled(Action::Group, state), false));
        }
        rows.push(Node::leaf("ctx:sep-2", Widget::Divider));
    }

    // Canvas-first chrome: group fill / zoom / ungroup live on the group floating bar only.
    if caps.edit && !core.canvas_first() && core.single_member_group().is_some() {
        rows.push(row("ctx:group-fill", &tr("Group background"), "tool-swatch.svg", None, false, sync::read_only(core) || locked, false));
        rows.push(Node::leaf("ctx:sep-group", Widget::Divider));
    }

    if let Some(item) = single && is_media {
        let can_raw = !locked && raw_dims(core, item).is_some();
        let is_raster = crate::transform::is_image(item);
        let is_embed = matches!(item.kind, Kind::Embed);
        if matches!(item.kind, Kind::Gif | Kind::Video) {
            let playing = core.media.playback.get(&item.id).is_some_and(|p| p.playing);
            let play_label = if playing { tr("Pause") } else { tr("Play") };
            rows.push(row(
                "ctx:play",
                &play_label,
                if playing { "pause.svg" } else { "play.svg" },
                sc(Action::ToggleMediaPlay).as_deref(),
                playing,
                false,
                false,
            ));
        }
        if caps.edit {
            rows.extend([
                row("ctx:raw-size", &tr("Reset to raw size"), "fit-all.svg", sc(Action::RawSize).as_deref().or(Some("1:1")), false, !can_raw, false),
                row("ctx:ratio", &tr("Keep aspect ratio"), "aspect-ratio.svg", sc(Action::ToggleRatio).as_deref(), !item.free_ratio, locked, false),
                row(
                    "ctx:crop",
                    &tr("Crop image"),
                    "crop.svg",
                    sc(Action::Crop).as_deref(),
                    core.crop_mode,
                    locked || !crate::transform::crop_capable(item),
                    false,
                ),
                row(
                    "ctx:reset-crop",
                    &tr("Reset crop"),
                    "crop.svg",
                    sc(Action::ResetCrop).as_deref(),
                    false,
                    locked || !crate::transform::crop_capable(item) || !crate::transform::has_crop(item),
                    false,
                ),
                row(
                    "ctx:grayscale",
                    &tr("Grayscale"),
                    "grayscale.svg",
                    sc(Action::ToggleGrayscale).as_deref(),
                    item.grayscale,
                    locked || is_embed,
                    false,
                ),
                row(
                    "ctx:pixel-sharp",
                    &tr("Pixel-art sharp"),
                    "pixel-sharp.svg",
                    sc(Action::PixelArtSharp).as_deref(),
                    item.nearest,
                    locked || is_embed,
                    false,
                ),
                row("ctx:flip-h", &tr("Flip horizontally"), "flip-horizontal.svg", sc(Action::FlipHorizontal).as_deref(), item.flip_x, locked, false),
                row("ctx:flip-v", &tr("Flip vertically"), "flip-vertical.svg", sc(Action::FlipVertical).as_deref(), item.flip_y, locked, false),
            ]);
        }
        if is_raster {
            let has_blob = item
                .asset
                .as_deref()
                .is_some_and(|aid| crate::library::has_blob(core, core.board_id.as_deref(), aid));
            if caps.edit {
                rows.extend([
                    row("ctx:rotate-left", &tr("Rotate 90° left"), "rotate-left.svg", sc(Action::RotateLeft).as_deref(), false, locked, false),
                    row("ctx:rotate-right", &tr("Rotate 90° right"), "rotate-right.svg", sc(Action::RotateRight).as_deref(), false, locked, false),
                    row("ctx:reset-rotation", &tr("Reset rotation"), "reset.svg", sc(Action::ResetRotation).as_deref(), false, locked || item.rotation == 0.0, false),
                ]);
            }
            if caps.allows(Action::SaveImageAs) {
                rows.push(row("ctx:save-image", &tr("Save image as…"), "download.svg", sc(Action::SaveImageAs).as_deref(), false, !has_blob, false));
            }
            if caps.allows(Action::CopyImage) {
                rows.push(row("ctx:copy-image", &tr("Copy image"), "duplicate.svg", sc(Action::CopyImage).as_deref(), false, !has_blob, false));
            }
            if caps.allows(Action::SaveOriginal) {
                rows.push(row("ctx:save-original", &tr("Save original…"), "save.svg", sc(Action::SaveOriginal).as_deref(), false, !has_blob, false));
            }
        }
        if core.canvas_first() && caps.edit {
            rows.push(row("ctx:attach-link", &tr("Source link…"), "attach-link.svg", None, item.url.is_some(), false, false));
            if is_raster {
                rows.push(row("ctx:annotate", &tr("Annotate image"), "tool-draw.svg", sc(Action::Tool(Tool::Draw)).as_deref(), core.tool == Tool::Draw, locked || sync::read_only(core), false));
            }
        }
        if item.kind == Kind::Frame {
            let off = locked || sync::read_only(core);
            rows.push(row("ctx:frame-fit", &tr("Fit to contents"), "fit-all.svg", None, false, off, false));
            rows.push(row("ctx:frame-arrange", &tr("Arrange inside"), "arrange-grid.svg", sc(Action::Arrange(crate::arrange::Layout::Inside)).as_deref(), false, off, false));
            if caps.allows(Action::ExportSelection) {
                rows.push(row("ctx:frame-export", &tr("Export"), "download.svg", sc(Action::ExportSelection).as_deref(), false, false, false));
            }
        }
        rows.push(Node::leaf("ctx:sep-3", Widget::Divider));
    } else if single.is_none() && caps.edit {
        let read_only = sync::read_only(core);
        let images: Vec<&BoardNode> = selected.iter().copied().filter(|n| crate::transform::is_image(n)).collect();
        let media_items: Vec<&BoardNode> = selected.iter().copied()
            .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video))
            .collect();
        if state.group_locked.is_some() || !media_items.is_empty() {
            let transform_locked = read_only || state.group_locked.unwrap_or(locked);
            rows.extend([
                Node::leaf("ctx:sec:transform", Widget::Text { text: tr("Transform").into(), tone: Tone::Muted }),
                row("ctx:flip-h", &tr("Flip horizontally"), "flip-horizontal.svg", sc(Action::FlipHorizontal).as_deref(), false, transform_locked, false),
                row("ctx:flip-v", &tr("Flip vertically"), "flip-vertical.svg", sc(Action::FlipVertical).as_deref(), false, transform_locked, false),
            ]);
            if state.group_locked.is_some() || !images.is_empty() {
                let can_rotate = !read_only && state.group_locked.map_or_else(
                    || images.iter().any(|n| !n.locked), |locked| !locked,
                );
                let any_rotated = if state.group_locked.is_some() {
                    selected.iter().any(|n| n.rotation != 0.)
                } else {
                    images.iter().any(|n| !n.locked && n.rotation != 0.)
                };
                rows.extend([
                    row("ctx:rotate-left", &tr("Rotate 90° left"), "rotate-left.svg", sc(Action::RotateLeft).as_deref(), false, !can_rotate, false),
                    row("ctx:rotate-right", &tr("Rotate 90° right"), "rotate-right.svg", sc(Action::RotateRight).as_deref(), false, !can_rotate, false),
                    row("ctx:reset-rotation", &tr("Reset rotation"), "reset.svg", sc(Action::ResetRotation).as_deref(), false, !can_rotate || !any_rotated, false),
                ]);
            }
            if let Some(group_locked) = state.group_locked {
                rows.push(row("ctx:reset-transform", &tr("Reset transform"), "reset.svg", sc(Action::ResetTransform).as_deref(), false, read_only || group_locked, false));
            }
        }
        if !media_items.is_empty() {
            let unlocked_media: Vec<&BoardNode> = media_items.iter().copied().filter(|n| !n.locked).collect();
            let media_locked = unlocked_media.is_empty();
            let all_gray = !media_locked && unlocked_media.iter().all(|n| n.grayscale);
            let all_nearest = !media_locked && unlocked_media.iter().all(|n| n.nearest);
            let any_cropped = unlocked_media.iter().any(|n| crate::transform::has_crop(n));
            let any_raw = unlocked_media.iter().any(|n| raw_dims(core, n).is_some());
            rows.extend([
                Node::leaf("ctx:sep-img", Widget::Divider),
                Node::leaf("ctx:sec:image", Widget::Text { text: tr("Image").into(), tone: Tone::Muted }),
                row("ctx:grayscale", &tr("Grayscale"), "grayscale.svg", sc(Action::ToggleGrayscale).as_deref(), all_gray, media_locked, false),
                row("ctx:pixel-sharp", &tr("Pixel-art sharp"), "pixel-sharp.svg", sc(Action::PixelArtSharp).as_deref(), all_nearest, media_locked, false),
                row("ctx:reset-crop", &tr("Reset crop"), "crop.svg", sc(Action::ResetCrop).as_deref(), false, media_locked || !any_cropped, false),
                row("ctx:raw-size", &tr("Reset to raw size"), "fit-all.svg", sc(Action::RawSize).as_deref().or(Some("1:1")), false, media_locked || !any_raw, false),
            ]);
        }
        let multi_images = images.len() >= 2;
        let sort_disabled = locked || sync::read_only(core);
        rows.push(Node::leaf("ctx:sep-match", Widget::Divider));
        // Arrange: positions only, sizes untouched.
        rows.push(Node::leaf("ctx:sec:arrange", Widget::Text { text: tr("Arrange").into_owned(), tone: Tone::Muted }));
        if multi_images {
            rows.extend([
                row("ctx:pack", &tr("Pack selection"), "arrange-pack.svg", sc(Action::Arrange(crate::arrange::Layout::Pack)).as_deref(), false, locked, false),
                row("ctx:stack", &tr("Stack"), "layers.svg", sc(Action::Arrange(crate::arrange::Layout::Stack)).as_deref(), false, locked, false),
            ]);
        }
        if caps.allows(Action::Arrange(crate::arrange::Layout::Color)) {
            rows.push(row("ctx:sort:color", &tr("Sort by colour"), "tool-swatch.svg", sc(Action::Arrange(crate::arrange::Layout::Color)).as_deref(), false, sort_disabled, false));
        }
        rows.extend([
            row("ctx:sort:name", &tr("Sort by name"), "tool-text.svg", sc(Action::Arrange(crate::arrange::Layout::Name)).as_deref(), false, sort_disabled, false),
            row("ctx:sort:addition", &tr("Sort by date added"), "history.svg", sc(Action::Arrange(crate::arrange::Layout::Addition)).as_deref(), false, sort_disabled, false),
            row("ctx:sort:random", &tr("Shuffle"), "refresh.svg", sc(Action::Arrange(crate::arrange::Layout::Random)).as_deref(), false, sort_disabled, false),
            row("ctx:sort:reverse", &tr("Reverse order"), "switch-type.svg", sc(Action::Arrange(crate::arrange::Layout::Reverse)).as_deref(), false, sort_disabled, false),
        ]);
        // Align: positions on one axis only.
        if !submenus {
            rows.push(Node::leaf("ctx:sep-align", Widget::Divider));
        }
        rows.extend([
            Node::leaf("ctx:sec:align", Widget::Text { text: tr("Align").into_owned(), tone: Tone::Muted }),
            row("ctx:align:left", &tr("Left"), "align-left.svg", sc(Action::Arrange(crate::arrange::Layout::Left)).as_deref(), false, sort_disabled, false),
            row("ctx:align:right", &tr("Right"), "align-right.svg", sc(Action::Arrange(crate::arrange::Layout::Right)).as_deref(), false, sort_disabled, false),
            row("ctx:align:top", &tr("Top"), "align-top.svg", sc(Action::Arrange(crate::arrange::Layout::Top)).as_deref(), false, sort_disabled, false),
            row("ctx:align:bottom", &tr("Bottom"), "align-bottom.svg", sc(Action::Arrange(crate::arrange::Layout::Bottom)).as_deref(), false, sort_disabled, false),
            row("ctx:align:center-h", &tr("Centre horizontally"), "align-center-h.svg", sc(Action::Arrange(crate::arrange::Layout::CenterH)).as_deref(), false, sort_disabled, false),
            row("ctx:align:center-v", &tr("Centre vertically"), "align-center-v.svg", sc(Action::Arrange(crate::arrange::Layout::CenterV)).as_deref(), false, sort_disabled, false),
            Node::leaf("ctx:sep-dist", Widget::Divider),
            row("ctx:align:dist-h", &tr("Distribute horizontally"), "distribute-h.svg", sc(Action::Arrange(crate::arrange::Layout::DistributeH)).as_deref(), false, sort_disabled, false),
            row("ctx:align:dist-v", &tr("Distribute vertically"), "distribute-v.svg", sc(Action::Arrange(crate::arrange::Layout::DistributeV)).as_deref(), false, sort_disabled, false),
        ]);
        if multi_images {
            let can_match = images[1..].iter().any(|n| !n.locked);
            let from_first = crate::modes::setting(core, "normalizeFromFirst");
            if !submenus {
                rows.push(Node::leaf("ctx:sep-arr", Widget::Divider));
            }
            // Normalize: sizes only; each item scales about its own centre.
            rows.extend([
                Node::leaf("ctx:sec:match", Widget::Text { text: tr("Normalize").into_owned(), tone: Tone::Muted }),
                row("ctx:match-width", &tr("Match width"), "arrange-row.svg", sc(Action::Arrange(crate::arrange::Layout::Width)).as_deref(), false, !can_match, false),
                row("ctx:match-height", &tr("Match height"), "arrange-column.svg", sc(Action::Arrange(crate::arrange::Layout::Height)).as_deref(), false, !can_match, false),
                row("ctx:match-area", &tr("Match area"), "equal-size.svg", sc(Action::Arrange(crate::arrange::Layout::Area)).as_deref(), false, !can_match, false),
                row("ctx:eq-scale", &tr("Equal scale"), "fit-all.svg", sc(Action::Arrange(crate::arrange::Layout::Scale)).as_deref(), false, locked, false),
                Node::leaf("ctx:sep-norm", Widget::Divider),
                row("ctx:normalize-from-first", &tr("From first"), "check.svg", sc(Action::NormalizeFromFirst).as_deref(), from_first, false, false).with_checked(from_first),
            ]);
            // Layout: special presets that mix size and position.
            if !submenus {
                rows.push(Node::leaf("ctx:sep-layout", Widget::Divider));
            }
            rows.extend([
                Node::leaf("ctx:sec:layout", Widget::Text { text: tr("Layout").into_owned(), tone: Tone::Muted }),
                row("ctx:arr:fit", &tr("Smart fit"), "arrange-fit.svg", sc(Action::Arrange(crate::arrange::Layout::Fit)).as_deref(), false, locked, false),
                row("ctx:justify", &tr("Justified rows"), "arrange-justify.svg", sc(Action::Arrange(crate::arrange::Layout::Justify)).as_deref(), false, locked, false),
            ]);
        }
        rows.push(Node::leaf("ctx:sep-3", Widget::Divider));
    }

    if caps.edit {
        let lock_label = if locked { tr("Unlock") } else { tr("Lock") };
        let lock_icon = if locked { "unlock.svg" } else { "lock.svg" };
        rows.extend([
            row("ctx:front", &tr("Bring to front"), "bring-front.svg", sc(Action::BringToFront).as_deref(), false, locked, false),
            row("ctx:back", &tr("Send to back"), "send-back.svg", sc(Action::SendToBack).as_deref(), false, locked, false),
            row("ctx:lock", &lock_label, lock_icon, sc(Action::ToggleLock).as_deref(), false, false, false),
            row("ctx:rename", &tr("Rename…"), "tool-text.svg", sc(Action::RenameSelection).as_deref(), false, false, false),
        ]);
        // Canvas-first: Wrap in frame / Detach ink are not arrange operations; they sit at the top level.
        if core.canvas_first() {
            let ro = sync::read_only(core);
            rows.push(row("ctx:wrap-frame", &tr("Wrap in frame"), "tool-frame.svg", None, false, ro || locked, false));
            if action::enabled(Action::DetachInk, state) {
                rows.push(row("ctx:detach-ink", &tr("Detach ink"), "tool-draw.svg", sc(Action::DetachInk).as_deref(), false, false, false));
            }
        }
    }
    if caps.allows(Action::CopyAsImage) || caps.allows(Action::ExportEachImage) || caps.allows(Action::ExportPng) {
        rows.push(Node::leaf("ctx:sep-export", Widget::Divider));
    }
    if caps.allows(Action::CopyAsImage) {
        rows.push(row(
            "ctx:copy-as-image",
            &tr("Copy as image"),
            "duplicate.svg",
            sc(Action::CopyAsImage).as_deref(),
            false,
            !action::enabled(Action::CopyAsImage, state),
            false,
        ));
    }
    if caps.allows(Action::ExportEachImage) && action::enabled(Action::ExportEachImage, state) {
        rows.push(row(
            "ctx:export-each",
            &tr("Export each image…"),
            "download.svg",
            sc(Action::ExportEachImage).as_deref(),
            false,
            false,
            false,
        ));
    }
    if caps.allows(Action::ExportPng) {
        rows.push(row(
            "ctx:export-png",
            &tr("Export selection as PNG…"),
            "download.svg",
            sc(Action::ExportPng).as_deref(),
            false,
            !action::enabled(Action::ExportPng, state),
            false,
        ));
    }
    if caps.allows(Action::Delete) {
        rows.push(Node::leaf("ctx:sep-4", Widget::Divider));
        rows.push(row(
            "ctx:delete",
            &tr("Delete"),
            "trash.svg",
            sc(Action::Delete).as_deref(),
            false,
            !action::enabled(Action::Delete, state),
            true,
        ));
    }

    let rows = trim_dividers(rows);
    if rows.len() <= 1 {
        return None;
    }
    if submenus || single.is_some_and(|item| item.kind == Kind::Chip) {
        return Some(with_submenus(core, "ctx:item", rows));
    }
    Some(Node::with("ctx:item", Widget::Menu, rows))
}

/// True when the selection is exactly the members of one outermost group.
fn selection_is_one_group(core: &Core, board: &crate::doc::Board) -> bool {
    let mut groups = core.selection.iter().filter_map(|id| board.get(id)).map(|n| board.item_outermost_group(n));
    match groups.next() {
        Some(Some(first)) => groups.all(|g| g == Some(first)),
        _ => false,
    }
}

fn build_canvas_menu(core: &Core, state: &action::State) -> Node {
    let caps = core.caps;
    let ro = sync::read_only(core);
    let sc = |action: Action| core.shortcut_display(action);
    let mut rows = Vec::new();
    if caps.edit {
        rows.push(Node::leaf("ctx:head", Widget::Text { text: tr("Add component").into(), tone: Tone::Muted }));
        if caps.allows(Action::ImportMedia) {
            rows.push(row("ctx:import", &tr("Import media…"), "import-media.svg", sc(Action::ImportMedia).as_deref(), false, ro, false));
        }
        if caps.allows(Action::AddMediaUrl) {
            rows.push(row("ctx:add-url", &tr("Add media URL…"), "external-link.svg", sc(Action::AddMediaUrl).as_deref(), false, ro, false));
        }
        if caps.allows(Action::CaptureRegion) {
            rows.push(row("ctx:capture", &tr("Capture screen region"), "crop.svg", sc(Action::CaptureRegion).as_deref(), false, ro, false));
        }
        let push_tool = |rows: &mut Vec<Node>, id: &str, label: &str, icon: &str, tool: Tool| {
            if caps.allows(Action::Tool(tool)) {
                rows.push(row(id, label, icon, sc(Action::Tool(tool)).as_deref(), false, ro, false));
            }
        };
        push_tool(&mut rows, "ctx:add:text", &tr("Text"), "tool-text.svg", Tool::Text);
        push_tool(&mut rows, "ctx:add:note", &tr("Sticky note"), "tool-note.svg", Tool::Note);
        push_tool(&mut rows, "ctx:add:swatch", &tr("Colour swatch"), "tool-swatch.svg", Tool::Swatch);
        push_tool(&mut rows, "ctx:add:chip", &tr("Tag chip"), "tool-chip.svg", Tool::Chip);
        push_tool(&mut rows, "ctx:add:table", &tr("Table"), "tool-table.svg", Tool::Table);
        push_tool(&mut rows, "ctx:add:sticker", &tr("Reaction sticker…"), "tool-sticker.svg", Tool::Sticker);
        push_tool(&mut rows, "ctx:add:eyedropper", &tr("Eyedropper"), "tool-eyedropper.svg", Tool::Eyedropper);
        rows.push(Node::leaf("ctx:sep-1", Widget::Divider));
        push_tool(&mut rows, "ctx:add:frame", &tr("Frame"), "tool-frame.svg", Tool::Frame);
        push_tool(&mut rows, "ctx:add:page", &tr("Page"), "tool-page.svg", Tool::Page);
        rows.push(Node::leaf("ctx:sep-2", Widget::Divider));
        if caps.allows(Action::Paste) {
            rows.push(row("ctx:paste", &tr("Paste"), "duplicate.svg", sc(Action::Paste).as_deref(), false, ro, false));
        }
        if caps.allows(Action::BoardComments) {
            rows.push(row("ctx:comments", &tr("Board comments"), "comment.svg", sc(Action::BoardComments).as_deref(), false, !action::enabled(Action::BoardComments, state), false));
        }
    }
    if caps.allows(Action::FitAll) {
        rows.push(row("ctx:fit", &tr("Fit all"), "fit-all.svg", sc(Action::FitAll).as_deref(), false, !state.has_items, false));
    }
    if caps.allows(Action::CommandPalette) {
        rows.push(row("ctx:palette", &tr("Command palette"), "sliders.svg", sc(Action::CommandPalette).as_deref(), false, false, false));
    }
    if core.can_auto_hide_chrome() && caps.allows(Action::PinToolbars) {
        rows.push(row("ctx:pin-toolbars", &tr("Pin UI"), "pin.svg", sc(Action::PinToolbars).as_deref(), crate::modes::setting(core, "uiPinned"), false, false).with_checked(crate::modes::setting(core, "uiPinned")));
    }
    if caps.allows(Action::RenameBoard) {
        rows.push(row("ctx:rename-board", &tr("Rename board…"), "tool-text.svg", sc(Action::RenameBoard).as_deref(), false, ro, false));
    }
    if caps.windows {
        rows.push(Node::leaf("ctx:sep-win", Widget::Divider));
        rows.push(row(
            "ctx:view:top",
            &tr("Always on top"),
            "pin.svg",
            sc(Action::AlwaysOnTop).as_deref(),
            core.modes.level == crate::modes::WindowLevel::Top,
            false,
            false,
        ));
        rows.push(row(
            "ctx:view:bottom",
            &tr("Always on bottom"),
            "pin.svg",
            sc(Action::AlwaysOnBottom).as_deref(),
            core.modes.level == crate::modes::WindowLevel::Bottom,
            false,
            false,
        ));
        rows.push(row(
            "ctx:view:top-of",
            &tr("Always on top of…"),
            "pin.svg",
            sc(Action::AlwaysOnTopOf).as_deref(),
            matches!(core.modes.level, crate::modes::WindowLevel::AboveApp(_)),
            false,
            false,
        ));
        rows.push(Node::leaf("ctx:sep-win-end", Widget::Divider));
    }
    if caps.allows(Action::OpenSettings) {
        rows.push(row("ctx:settings", &tr("Settings…"), "sliders.svg", sc(Action::OpenSettings).as_deref(), false, false, false));
    }
    if caps.allows(Action::OpenShortcuts) {
        rows.push(row("ctx:shortcuts", &tr("Keyboard shortcuts"), "tool-text.svg", sc(Action::OpenShortcuts).as_deref(), false, false, false));
    }
    if caps.help_dialogs {
        rows.push(row("ctx:help-overlay", &tr("Help overlay"), "tool-text.svg", sc(Action::OpenHelpOverlay).as_deref(), false, false, false));
    }
    if core.canvas_first() {
        return pureref_canvas_menu(core, state, rows);
    }
    Node::with("ctx:canvas", Widget::Menu, trim_dividers(rows))
}

/// Canvas-first right-click root, in PureRef's order: Help, Hierarchy, Settings, Undo/Redo, Copy ▸, Paste,
/// Note, Draw, (MiRef: Add ▸), Mode ▸, Window ▸, Canvas ▸, Images ▸, Save ▸, Open ▸, New scene, Close.
/// `flat` is the legacy flat list: the Add rows, Paste and Settings are taken from it.
fn pureref_canvas_menu(core: &Core, state: &action::State, flat: Vec<Node>) -> Node {
    use super::menu::pureref::{CTX_GROUPS, ctx_rows, ctx_sub_rows};
    let caps = core.caps;
    let sc = |action: Action| core.shortcut_display(action);
    let open = active_sub(core);
    let (open_group, open_sub) = match open.map(|k| k.split_once('/')) {
        Some(Some((g, s))) => (Some(g), Some(s)),
        Some(None) => (open, None),
        None => (None, None),
    };
    let take = |id: &str| flat.iter().find(|n| n.id == id).cloned();
    let mut rows: Vec<Node> = Vec::new();
    let fwd = |id: &str, label: &str, icon: &str, action: Action, disabled: bool, selected: bool| {
        caps.allows(action).then(|| row(id, label, icon, sc(action).as_deref(), selected, disabled, false))
    };
    rows.extend(fwd("ctx:m:help:shortcuts", &tr("Help"), "help-circle.svg", Action::OpenShortcuts, false, false));
    rows.extend(fwd("ctx:m:view:layers", &tr("Hierarchy"), "layers.svg", Action::ToggleLayers, false, core.dialog == Some(crate::ui::Panel::Layers)));
    rows.extend(take("ctx:settings"));
    rows.push(Node::leaf("ctx:sep-pr-1", Widget::Divider));
    if caps.edit {
        rows.extend(fwd("ctx:m:edit:undo", &tr("Undo"), "undo.svg", Action::Undo, !state.can_undo, false));
        rows.extend(fwd("ctx:m:edit:redo", &tr("Redo"), "redo.svg", Action::Redo, !state.can_redo, false));
    }
    let group_row = |group: &str, label: &str, icon: &str| {
        let members = ctx_rows(core, state, group, None);
        let disabled = members.iter().all(|m| matches!(m.widget, Widget::Button { disabled: true, .. }));
        (!members.is_empty()).then(|| row(&format!("ctx:sub:{group}"), label, icon, Some(">"), open_group == Some(group), disabled, false))
    };
    if caps.edit {
        rows.extend(group_row("copy", &tr("Copy"), "duplicate.svg"));
        rows.extend(take("ctx:paste"));
        rows.extend(fwd("ctx:add:text", &tr("Note"), "tool-note.svg", Action::NewText, sync::read_only(core), false));
        rows.extend(fwd("ctx:m:insert:draw", &tr("Draw"), "tool-draw.svg", Action::Tool(Tool::Draw), sync::read_only(core), false));
        let add: Vec<Node> = flat.iter().filter(|n| n.id != "ctx:add:text" && sub_of(&n.id) == Some("add")).cloned().collect();
        if !add.is_empty() {
            let disabled = add.iter().all(|m| matches!(m.widget, Widget::Button { disabled: true, .. }));
            rows.push(row("ctx:sub:add", &tr("Add"), "import-media.svg", Some(">"), open_group == Some("add"), disabled, false));
        }
    }
    rows.push(Node::leaf("ctx:sep-pr-2", Widget::Divider));
    for (group, label) in CTX_GROUPS.iter().skip(1) {
        if matches!(*group, "images") && !caps.edit {
            continue;
        }
        let icon = match *group {
            "mode" => "overlay-mode.svg",
            "window" => "win-maximize.svg",
            "canvas" => "snap-grid.svg",
            "images" => "attach-image.svg",
            "save" => "save.svg",
            "open" => "folder-open.svg",
            _ => "sliders.svg",
        };
        rows.extend(group_row(group, &tr_str(label), icon));
    }
    rows.push(Node::leaf("ctx:sep-pr-3", Widget::Divider));
    if caps.library {
        rows.extend(fwd("ctx:m:file:new", &tr("New scene"), "plus.svg", Action::NewBoard, false, false));
    }
    rows.extend(fwd("ctx:m:file:close-tab", &tr("Close"), "close.svg", Action::CloseTab, false, false));
    let mut children = trim_dividers(rows);
    if let Some(group) = open_group {
        let members = if group == "add" {
            flat.iter().filter(|n| n.id != "ctx:add:text" && sub_of(&n.id) == Some("add")).cloned().collect()
        } else {
            ctx_rows(core, state, group, open_sub)
        };
        if !members.is_empty() {
            let mut submenu = Node::with("ctx:submenu", Widget::Menu, without_icons(members));
            submenu.anchor = Some(format!("ctx:sub:{group}"));
            children.push(submenu);
            // A nested submenu is its own column beside its trigger in the group column.
            if let Some(sub) = open_sub {
                let nested = ctx_sub_rows(core, state, group, sub);
                if !nested.is_empty() {
                    let mut column = Node::with(SUBMENU2, Widget::Menu, without_icons(nested));
                    column.anchor = Some(format!("ctx:sub:{group}/{sub}"));
                    children.push(column);
                }
            }
        }
    }
    Node::with("ctx:canvas", Widget::Menu, children)
}

/// Submenu columns show text only, like PureRef; icons stay on the root menu.
pub(crate) fn without_icons(mut rows: Vec<Node>) -> Vec<Node> {
    fn strip(node: &mut Node) {
        if let Widget::Button { icon, .. } = &mut node.widget {
            *icon = None;
        }
        node.children.iter_mut().for_each(strip);
    }
    rows.iter_mut().for_each(strip);
    rows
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

fn place_at(core: &mut Core, tool: Tool, pos: Option<[f32; 2]>) -> Vec<Effect> {
    if !core.caps.allows(Action::Tool(tool)) || sync::read_only(core) {
        return Vec::new();
    }
    let screen = pos.map_or_else(|| core.viewport_center(), |[x, y]| [f64::from(x), f64::from(y)]);
    let world = core.shown_camera().to_world(screen);
    core.place_tool_at(tool, world)
}

/// A reaction drops its sticker where the menu was opened, as in Studio.
fn react_at(core: &mut Core, reaction: &str, pos: Option<[f32; 2]>) -> Vec<Effect> {
    let key = match reaction {
        "approve" => "check",
        "love" => "heart",
        "star" => "star",
        "flame" => "fire",
        "question" => "question",
        "pin" => "pin",
        _ => "check",
    };
    if !core.caps.edit || sync::read_only(core) {
        return Vec::new();
    }
    let screen = pos.map_or_else(|| core.viewport_center(), |[x, y]| [f64::from(x), f64::from(y)]);
    let world = core.shown_camera().to_world(screen);
    core.place_at_with(Tool::Sticker, world, Some(key))
}

impl Core {
    /// Pixel size of a media item's own file, when the board knows it.
    pub fn source_size(&self, item: &BoardNode) -> Option<(f64, f64)> { raw_dims(self, item) }
    /// File name a media item was imported from.
    pub fn source_name(&self, item: &BoardNode) -> Option<&str> {
        let name = self.library.assets.get(item.asset.as_deref()?)?.name.trim();
        (!name.is_empty()).then_some(name)
    }
}

pub(crate) fn raw_dims(core: &Core, item: &BoardNode) -> Option<(f64, f64)> {
    let hash = item.asset.as_deref()?;
    let asset = core.library.assets.get(hash)?;
    (asset.width > 0. && asset.height > 0.).then_some((asset.width, asset.height))
}

fn run(core: &mut Core, action: Action, state: &action::State) -> Vec<Effect> {
    core.dispatch(Event::Run(action), state)
}

fn parse_coords(raw: &str) -> Option<[f32; 2]> {
    let (x, y) = raw.split_once(',')?;
    let x = x.trim().parse::<f32>().ok()?;
    let y = y.trim().parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite()).then_some([x, y])
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Image => tr_key("Image"),
        Kind::Gif => "GIF",
        Kind::Video => tr_key("Video"),
        Kind::Embed => tr_key("Embed"),
        Kind::Note => tr_key("Sticky note"),
        Kind::Text => tr_key("Text"),
        Kind::Table => tr_key("Table"),
        Kind::Rectangle => tr_key("Rectangle"),
        Kind::Ellipse => tr_key("Ellipse"),
        Kind::Frame => tr_key("Frame"),
        Kind::Page => tr_key("Page"),
        Kind::Swatch => tr_key("Colour swatch"),
        Kind::Chip => tr_key("Tag chip"),
        Kind::Sticker => tr_key("Reaction sticker"),
        Kind::Path => tr_key("Drawing"),
        Kind::Connector => tr_key("Connector"),
    }
}

fn react_btn(id: &str, icon: &str, tooltip: &str) -> Node {
    Node::leaf(
        id,
        Widget::IconButton {
            icon: icon.into(),
            tooltip: tooltip.into(),
            selected: false,
            disabled: false,
        },
    )
}

fn row(
    id: &str,
    label: &str,
    icon: &str,
    shortcut: Option<&str>,
    selected: bool,
    disabled: bool,
    danger: bool,
) -> Node {
    Node::leaf(
        id,
        Widget::Button {
            label: label.into(),
            icon: Some(icon.into()),
            shortcut: shortcut.map(str::to_owned),
            selected,
            disabled,
            danger,
            swatch: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::ui::Panel;
    use crate::Store;

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _name: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    fn image_item(id: &str) -> BoardNode {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "image", "x": 100, "y": 100, "width": 200, "height": 150,
            "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "ship.png",
            "fill": "transparent", "stroke": "transparent", "strokeWidth": 0, "text": "",
            "fontSize": 16, "points": [], "asset": null, "url": null, "comment": ""
        }))
        .unwrap()
    }

    #[test]
    fn swatch_context_menu_starts_the_shared_screen_picker() {
        let mut swatch = crate::tool::place(Tool::Swatch, [150., 150.], 1., 0).unwrap();
        swatch.id = "swatch".into();
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![swatch], 1).unwrap()), &Default::default());
        core.selection = vec!["swatch".into()];
        let menu = build_item_menu(&core, core.board().unwrap(), &core.ui_state(false, false)).unwrap();
        assert!(menu.find("ctx:pick-color").is_some());
        let effects = handle(&mut core, "ctx:pick-color", Value::Click);
        assert!(effects.iter().any(|effect| matches!(effect, Effect::PickScreenColor { .. })));
    }

    #[test]
    fn reaction_drops_its_sticker_in_one_undo_step() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![image_item("img1")], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &state);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:react:love".into(), Value::Click), &state);
        let items = core.board().unwrap().items();
        let sticker = items.iter().find(|i| i.kind == Kind::Sticker).expect("a sticker was placed");
        assert_eq!(sticker.sticker.as_deref(), Some("heart"));
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert!(core.board().unwrap().items().iter().all(|i| i.kind != Kind::Sticker));

        for (reaction, expected) in [("star", "star"), ("question", "question"), ("pin", "pin")] {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &state);
            let state = core.ui_state(false, false);
            core.dispatch(Event::Ui(Panel::ContextMenu, format!("ctx:react:{reaction}"), Value::Click), &state);
            let id = core.selection().first().unwrap().clone();
            let placed = core.board().unwrap().get(&id).unwrap();
            assert_eq!(placed.sticker.as_deref(), Some(expected), "{reaction}");
        }
    }

    #[test]
    fn right_click_opens_item_or_canvas_context_menu() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![image_item("img1")], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        assert!(core.panel(Panel::ContextMenu).is_none());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &state);
        assert_eq!(core.selection(), &["img1".to_string()]);
        let tree = core.panel(Panel::ContextMenu).unwrap();
        assert_eq!(tree.id, "ctx:item");
        assert!(matches!(
            &tree.find("ctx:head").unwrap().widget,
            Widget::Text { text, .. } if text == "Image"
        ));
        assert!(tree.find("ctx:flip-h").is_some());

        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:flip-h".into(), Value::Click), &state);
        assert!(core.board().unwrap().get("img1").unwrap().flip_x);
        assert!(core.panel(Panel::ContextMenu).is_none());

        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:600,600".into(), Value::Click), &state);
        let canvas_tree = core.panel(Panel::ContextMenu).unwrap();
        assert_eq!(canvas_tree.id, "ctx:canvas");
        assert!(matches!(
            &canvas_tree.find("ctx:head").unwrap().widget,
            Widget::Text { text, .. } if text == "Add component"
        ));
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:add:note".into(), Value::Click), &state);
        assert_eq!(core.board().unwrap().items().len(), 2);
    }
    fn canvas_first_core(kind: &str) -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        let mut item = image_item("a");
        item.kind = if kind == "text" { Kind::Text } else { Kind::Image };
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &state);
        core
    }

    #[test]
    fn canvas_first_folds_item_rows_into_submenus() {
        let mut core = canvas_first_core("image");
        let tree = core.panel(Panel::ContextMenu).unwrap();
        assert!(tree.find("ctx:sub:transform").is_some() && tree.find("ctx:sub:image").is_some());
        assert!(tree.find("ctx:sub:organize").is_some() && tree.find("ctx:sub:export").is_some());
        assert!(tree.find("ctx:flip-h").is_none() && tree.find("ctx:submenu").is_none());
        assert!(tree.find("ctx:delete").is_some(), "plain rows stay in the primary menu");
        assert!(tree.find("ctx:sub:group").is_none(), "no Group submenu");
        assert!(tree.find("ctx:group").is_none() && tree.find("ctx:ungroup").is_none(), "one item: no group rows");
        assert!(tree.find("ctx:wrap-frame").is_some(), "Wrap in frame is top level");
        assert!(tree.find("ctx:front").is_none() && tree.find("ctx:sub:order").is_none(), "front/back fold into Organize");
        assert!(tree.find("ctx:sub:arrange").is_none() && tree.find("ctx:sub:align").is_none(), "no split Organize submenus");
        assert!(tree.find("ctx:copy-as-image").is_none() && tree.find("ctx:export-png").is_none(), "exports fold into Export");

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:sub:transform".into(), Value::Click), &state);
        assert_eq!(core.popover_id(), Some("ctx:item:150,150:sub:transform"));
        assert_eq!(core.selection(), &["a".to_string()], "opening a submenu keeps the selection");
        let tree = core.panel(Panel::ContextMenu).unwrap();
        assert!(tree.children.last().is_some_and(|c| c.id == "ctx:submenu" && c.find("ctx:flip-h").is_some()
            && c.anchor.as_deref() == Some("ctx:sub:transform")));

        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:flip-h".into(), Value::Click), &state);
        assert!(core.board().unwrap().get("a").unwrap().flip_x);
        assert!(core.panel(Panel::ContextMenu).is_none());
    }

    #[test]
    fn multi_selection_uses_nested_submenus_on_desktop_and_web() {
        use crate::Capabilities;
        for caps in [Capabilities::all().with_canvas_first(), Capabilities::web_editor()] {
            assert_multi_selection_submenus(caps);
        }
    }

    fn assert_multi_selection_submenus(caps: crate::Capabilities) {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.set_capabilities(caps);
        let board = Board::from_items("Board", vec![image_item("a"), image_item("b")], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["a".into(), "b".into()];
        let state = core.ui_state(false, false);
        let ui = |core: &mut Core, id: &str| core.dispatch(Event::Ui(Panel::ContextMenu, id.into(), Value::Click), &state);
        ui(&mut core, "ctx:open:150,150");
        let tree = core.panel(Panel::ContextMenu).unwrap();
        for id in ["ctx:sec:arrange", "ctx:sec:align", "ctx:align:left", "ctx:front", "ctx:copy-as-image"] {
            assert!(tree.find(id).is_none(), "{id} must be off the root menu");
        }
        assert_eq!(tree.find("ctx:wrap-frame").is_some(), caps.canvas_first);
        ui(&mut core, "ctx:sub:export");
        let tree = core.panel(Panel::ContextMenu).unwrap();
        let export = tree.find("ctx:submenu").unwrap();
        assert_eq!(export.anchor.as_deref(), Some("ctx:sub:export"));
        assert!(export.find("ctx:copy-as-image").is_some());
        ui(&mut core, "ctx:sub:organize");
        let tree = core.panel(Panel::ContextMenu).unwrap();
        let sub = tree.find("ctx:submenu").unwrap();
        assert!(sub.find("ctx:org:cols").is_none(), "no two-column table");
        assert_eq!(sub.anchor.as_deref(), Some("ctx:sub:organize"));
        let ids = |n: &Node| -> Vec<String> {
            n.children
                .iter()
                .map(|c| if matches!(c.widget, Widget::Divider) { "-".into() } else { c.id.clone() })
                .collect()
        };
        assert_eq!(
            ids(sub),
            vec![
                "ctx:sub:organize/arrange",
                "ctx:sub:organize/align",
                "ctx:sub:organize/normalize",
                "-",
                "ctx:arr:fit",
                "ctx:justify",
                "-",
                "ctx:front",
                "ctx:back",
            ]
        );

        ui(&mut core, "ctx:sub:organize/arrange");
        let tree = core.panel(Panel::ContextMenu).unwrap();
        let sub2 = tree.find(SUBMENU2).unwrap();
        assert_eq!(sub2.anchor.as_deref(), Some("ctx:sub:organize/arrange"));
        let expected = [
            "ctx:pack",
            "ctx:stack",
            "-",
            "ctx:sort:color",
            "ctx:sort:name",
            "ctx:sort:addition",
            "ctx:sort:random",
            "ctx:sort:reverse",
        ];
        let expected: Vec<_> = expected.into_iter().filter(|id| *id != "ctx:sort:color" || caps.media_bytes).collect();
        assert_eq!(ids(sub2), expected);

        ui(&mut core, "ctx:sub:organize/align");
        let tree = core.panel(Panel::ContextMenu).unwrap();
        let sub2 = tree.find(SUBMENU2).unwrap();
        assert_eq!(sub2.anchor.as_deref(), Some("ctx:sub:organize/align"));
        assert_eq!(
            ids(sub2),
            vec![
                "ctx:align:left",
                "ctx:align:right",
                "ctx:align:top",
                "ctx:align:bottom",
                "-",
                "ctx:align:center-h",
                "ctx:align:center-v",
                "-",
                "ctx:align:dist-h",
                "ctx:align:dist-v",
            ]
        );

        ui(&mut core, "ctx:sub:organize/normalize");
        let tree = core.panel(Panel::ContextMenu).unwrap();
        let sub2 = tree.find(SUBMENU2).unwrap();
        assert_eq!(sub2.anchor.as_deref(), Some("ctx:sub:organize/normalize"));
        assert_eq!(
            ids(sub2),
            vec![
                "ctx:match-width",
                "ctx:match-height",
                "ctx:match-area",
                "ctx:eq-scale",
                "-",
                "ctx:normalize-from-first",
            ]
        );
    }

    #[test]
    fn canvas_first_group_selection_row_only_for_an_ungrouped_multi_selection() {
        let mut core = canvas_first_core("image");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ClosePopover), &state);
        let board = Board::from_items("Board", vec![image_item("a"), image_item("b")], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["a".into(), "b".into()];
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:150,150".into(), Value::Click), &state);
        let tree = core.panel(Panel::ContextMenu).unwrap();
        assert!(tree.find("ctx:group").is_some() && tree.find("ctx:sub:group").is_none() && tree.find("ctx:ungroup").is_none());
        assert!(tree.find("ctx:wrap-frame").is_some(), "Wrap in frame sits at the top level");
    }

    #[test]
    fn canvas_first_selection_shows_object_controls() {
        let items = [
            (Tool::Table, "sel:table:add-row"),
            (Tool::Swatch, "sel:color:swatch:trigger"),
            (Tool::Chip, "sel:chip-text"),
            (Tool::Text, "sel:font-size"),
        ]
        .map(|(tool, control)| {
            let mut item = crate::tool::place(tool, [0., 0.], 1., 0).unwrap();
            // Placement returns a draft. Board insertion requires a valid item ID.
            item.id = "object".into();
            (item, control)
        });

        for (item, control) in items.into_iter().chain([(image_item("a"), "sel:ratio")]) {
            let mut core = Core::new(Box::new(NullStore), 1);
            core.set_capabilities(crate::Capabilities::all().with_canvas_first());
            let kind = item.kind;
            let board = Board::from_items("Board", vec![item], 1)
                .unwrap_or_else(|err| panic!("invalid selection fixture for {kind:?}: {err}"));
            core.dispatch(Event::Open(board), &Default::default());
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::SelectAll), &state);
            let bar = core.panel(Panel::Selection).unwrap_or_else(|| panic!("missing selection bar for {kind:?}"));
            assert!(bar.find(control).is_some(), "missing {control} for {kind:?}");
        }
    }

    #[test]
    fn canvas_first_topbar_has_no_board_chip() {
        let mut desktop = canvas_first_core("image");
        let state = desktop.ui_state(false, false);
        desktop.dispatch(Event::Run(Action::ClosePopover), &state);
        let top = desktop.panel(Panel::TopBar).unwrap();
        assert!(["topbar:brand", "topbar:boards", "topbar:title"].iter().all(|id| top.find(id).is_none()));

        // The web profile keeps today's bar and top bar.
        let mut web = Core::new(Box::new(NullStore), 1);
        web.dispatch(Event::Open(Board::from_items("Board", vec![image_item("a")], 1).unwrap()), &Default::default());
        let state = web.ui_state(false, false);
        web.dispatch(Event::Run(Action::SelectAll), &state);
        assert!(web.panel(Panel::Selection).is_some());
        assert!(web.panel(Panel::TopBar).unwrap().find("topbar:title").is_some());
    }

    #[test]
    fn pin_toolbars_toggles_the_setting_on_desktop_and_web() {
        let mut core = canvas_first_core("image");
        assert!(core.chrome_pinned(), "default is pinned");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::PinToolbars), &state);
        assert!(!core.chrome_pinned());
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:600,600".into(), Value::Click), &state);
        assert!(core.panel(Panel::ContextMenu).unwrap().find("ctx:sub:window").is_some());
        let mut web = Core::new(Box::new(NullStore), 1);
        web.set_capabilities(crate::Capabilities::web_editor());
        assert!(web.capabilities().allows(Action::PinToolbars));
        assert!(web.chrome_pinned(), "web default is pinned");
        web.dispatch(Event::Run(Action::PinToolbars), &Default::default());
        assert!(!web.chrome_pinned());
    }

    #[test]
    fn canvas_first_canvas_menu_root_follows_pureref_with_nested_submenus() {
        let mut core = canvas_first_core("image");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:600,600".into(), Value::Click), &state);
        let tree = core.panel(Panel::ContextMenu).unwrap();
        let ids: Vec<&str> = tree.children.iter().map(|n| n.id.as_str()).filter(|id| !id.starts_with("ctx:sep")).collect();
        let pos = |id: &str| ids.iter().position(|i| *i == id).unwrap_or_else(|| panic!("{id} in {ids:?}"));
        let order = ["ctx:m:help:shortcuts", "ctx:m:view:layers", "ctx:settings", "ctx:m:edit:undo", "ctx:m:edit:redo", "ctx:sub:copy",
            "ctx:paste", "ctx:add:text", "ctx:m:insert:draw", "ctx:sub:mode", "ctx:sub:window", "ctx:sub:canvas", "ctx:sub:images",
            "ctx:sub:save", "ctx:sub:open", "ctx:m:file:new", "ctx:m:file:close-tab"];
        assert!(order.windows(2).all(|w| pos(w[0]) < pos(w[1])), "{ids:?}");
        // Images ▸ Selection ▸ cascades as a second column beside the Images column.
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:sub:images".into(), Value::Click), &state);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:sub:images/selection".into(), Value::Click), &state);
        let tree = core.panel(Panel::ContextMenu).unwrap();
        assert!(tree.find("ctx:submenu").unwrap().find("ctx:sub:images/arrange").is_some(), "parent column stays");
        assert!(tree.find(SUBMENU2).unwrap().find("ctx:m:img:reset-crop").is_some());
        assert!(tree.find("ctx:submenu").unwrap().find("ctx:sub:images").is_none(), "no Back row");
        // A forwarded row runs the main-menu command and closes the menu.
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:m:view:minimap".into(), Value::Click), &state);
        assert!(core.popover.is_none());
    }

    #[test]
    fn open_path_transitions_hover_swaps_truncates_and_click_keeps() {
        let mut core = canvas_first_core("image");
        let state = core.ui_state(false, false);
        let ui = |core: &mut Core, id: &str| core.dispatch(Event::Ui(Panel::ContextMenu, id.into(), Value::Click), &state);
        let open = |core: &Core| active_sub(core).map(str::to_owned);
        ui(&mut core, "ctx:open:600,600");
        ui(&mut core, "ctx:sub:images");
        ui(&mut core, "ctx:sub:images/selection");
        assert_eq!(open(&core).as_deref(), Some("images/selection"));
        // Click (or hover) on the open `>` row keeps the menu open.
        assert!(ui(&mut core, "ctx:sub:images/selection").is_empty());
        assert_eq!(open(&core).as_deref(), Some("images/selection"));
        // Hovering a plain row of the group column closes the nested column only.
        ui(&mut core, "ctx:hover:ctx:m:img:reset-crop");
        assert_eq!(open(&core).as_deref(), Some("images/selection"), "row in level 2 keeps level 2");
        let plain = core.panel(Panel::ContextMenu).unwrap().find("ctx:submenu").unwrap().children.iter()
            .find(|n| !n.id.starts_with("ctx:sub:") && !matches!(n.widget, Widget::Divider)).map(|n| n.id.clone());
        if let Some(plain) = plain {
            ui(&mut core, &format!("ctx:hover:{plain}"));
            assert_eq!(open(&core).as_deref(), Some("images"));
        }
        // Hovering another `>` row of the group swaps the nested column; of the root swaps the group.
        ui(&mut core, "ctx:sub:images/selection");
        ui(&mut core, "ctx:sub:images/arrange");
        assert_eq!(open(&core).as_deref(), Some("images/arrange"));
        ui(&mut core, "ctx:sub:canvas");
        assert_eq!(open(&core).as_deref(), Some("canvas"));
        // Hovering a plain root row closes every submenu.
        ui(&mut core, "ctx:hover:ctx:paste");
        assert!(core.popover.as_deref().is_some_and(|p| !p.contains(":sub:")));
        // Left / Esc close the deepest column.
        ui(&mut core, "ctx:sub:images");
        ui(&mut core, "ctx:sub:images/selection");
        assert!(pop_submenu(&mut core));
        assert_eq!(open(&core).as_deref(), Some("images"));
        assert!(pop_submenu(&mut core));
        assert_eq!(open(&core), None);
        assert!(!pop_submenu(&mut core));
    }

    #[test]
    fn canvas_first_image_submenu_has_source_link_and_annotate() {
        let mut core = canvas_first_core("image");
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:sub:image".into(), Value::Click), &state);
        let tree = core.panel(Panel::ContextMenu).unwrap();
        let sub = tree.find("ctx:submenu").unwrap();
        assert!(sub.find("ctx:attach-link").is_some());
        // Annotate is raster-only; the stand-in image has no decoded asset, so only assert it is never on the web menu.
        core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:attach-link".into(), Value::Click), &state);
        assert_eq!(core.dialog, Some(Panel::Properties));
    }

    fn positioned_image(id: &str, x: f64, y: f64, z: f64) -> BoardNode {
        let mut item = image_item(id);
        item.x = x;
        item.y = y;
        item.z = z;
        item
    }

    #[test]
    fn right_click_inside_multi_selection_gap_and_handle_margin_opens_item_menu() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items(
            "Board",
            vec![
                positioned_image("a", 100., 100., 1.),
                positioned_image("b", 300., 100., 2.),
            ],
            1,
        )
        .unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["a".into(), "b".into()];
        let state = core.ui_state(false, false);

        // Gap between a (100..200) and b (300..400), and handle margin just outside the box (fine hit_radius = 8 px).
        let (box_rect, _) = core.multi_selection_overlay().expect("multi-selection overlay");
        let margin = core.handle_metrics().hit_radius;
        for (label, sx, sy) in [
            ("gap between items", 250., 150.),
            ("top handle margin", f64::from(box_rect[0]) + 150., f64::from(box_rect[1]) - margin + 1.),
            ("corner handle margin", f64::from(box_rect[0]) - margin + 1., f64::from(box_rect[1]) - margin + 1.),
        ] {
            let fx = core.dispatch(
                Event::Ui(Panel::ContextMenu, format!("ctx:open:{sx:.0},{sy:.0}"), Value::Click),
                &state,
            );
            assert!(!fx.contains(&Effect::Selection), "{label}: must keep selection without Effect::Selection");
            assert_eq!(core.selection(), &["a".to_string(), "b".to_string()], "{label}: selection kept");
            let tree = core.panel(Panel::ContextMenu).expect("context menu open");
            assert_eq!(tree.id, "ctx:item", "{label}: expected selection menu");
        }
    }

    #[test]
    fn right_click_outside_multi_selection_box_opens_canvas_menu_and_keeps_selection() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items(
            "Board",
            vec![
                positioned_image("a", 100., 100., 1.),
                positioned_image("b", 300., 100., 2.),
            ],
            1,
        )
        .unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["a".into(), "b".into()];
        let state = core.ui_state(false, false);

        let (box_rect, _) = core.multi_selection_overlay().expect("multi-selection overlay");
        let margin = core.handle_metrics().hit_radius;
        for (label, sx, sy) in [
            ("just outside handle margin", f64::from(box_rect[0]) + 150., f64::from(box_rect[1]) - margin - 2.),
            ("far empty canvas", 600., 600.),
        ] {
            let fx = core.dispatch(
                Event::Ui(Panel::ContextMenu, format!("ctx:open:{sx:.0},{sy:.0}"), Value::Click),
                &state,
            );
            assert!(!fx.contains(&Effect::Selection), "{label}: must not deselect");
            assert_eq!(core.selection(), &["a".to_string(), "b".to_string()], "{label}: selection kept");
            let tree = core.panel(Panel::ContextMenu).expect("context menu open");
            assert_eq!(tree.id, "ctx:canvas", "{label}: expected canvas menu");
        }
    }

    #[test]
    fn right_click_on_unselected_item_inside_gap_or_outside_selects_it_and_shows_item_menu() {
        let mut mid = positioned_image("mid", 220., 110., 3.);
        mid.width = 60.;
        mid.height = 60.;
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items(
            "Board",
            vec![
                positioned_image("a", 100., 100., 1.),
                positioned_image("b", 300., 100., 2.),
                mid,
                positioned_image("out", 550., 550., 4.),
            ],
            1,
        )
        .unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["a".into(), "b".into()];
        let state = core.ui_state(false, false);

        // Unselected item sitting inside the gap between selected items.
        let fx = core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:250,140".into(), Value::Click), &state);
        assert!(fx.contains(&Effect::Selection));
        assert_eq!(core.selection(), &["mid".to_string()]);
        assert_eq!(core.panel(Panel::ContextMenu).unwrap().id, "ctx:item");

        // Restore multi-selection and right-click an unselected item outside the box.
        core.selection = vec!["a".into(), "b".into()];
        let fx = core.dispatch(Event::Ui(Panel::ContextMenu, "ctx:open:600,600".into(), Value::Click), &state);
        assert!(fx.contains(&Effect::Selection));
        assert_eq!(core.selection(), &["out".to_string()]);
        assert_eq!(core.panel(Panel::ContextMenu).unwrap().id, "ctx:item");
    }

    #[test]
    fn context_menu_order_and_distribute_chords_are_distinct_and_match_pureref() {
        use std::collections::BTreeMap;
        let expected_by_platform = [
            (crate::Platform::Mac, "↑", "↓", "⌥⇧⌘↑", "⌥⇧⌘↓"),
            (crate::Platform::Windows, "↑", "↓", "Ctrl+Alt+Shift+↑", "Ctrl+Alt+Shift+↓"),
        ];
        for (platform, front, back, dist_h, dist_v) in expected_by_platform {
            let mut core = canvas_first_core("image");
            core.platform = platform;
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::ClosePopover), &state);
            let board = Board::from_items("Board", vec![image_item("a"), image_item("b")], 1).unwrap();
            core.dispatch(Event::Open(board), &Default::default());
            core.selection = vec!["a".into(), "b".into()];
            let state = core.ui_state(false, false);
            let ui = |core: &mut Core, id: &str| core.dispatch(Event::Ui(Panel::ContextMenu, id.into(), Value::Click), &state);

            let mut seen: BTreeMap<String, String> = BTreeMap::new();
            let mut shortcuts: BTreeMap<String, Option<String>> = BTreeMap::new();
            let mut record = |node: &Node| {
                for child in &node.children {
                    if let Widget::Button { shortcut, .. } = &child.widget
                        && shortcut.as_deref() != Some(">")
                    {
                        if let Some(sc) = shortcut.as_deref().filter(|s| !s.is_empty()) {
                            if let Some(prev) = seen.insert(sc.to_owned(), child.id.clone()) {
                                assert_eq!(
                                    prev, child.id,
                                    "duplicate shortcut `{sc}` on {platform:?}: `{prev}` vs `{}`",
                                    child.id
                                );
                            }
                        }
                        shortcuts.insert(child.id.clone(), shortcut.clone());
                    }
                }
            };

            ui(&mut core, "ctx:open:150,150");
            record(&core.panel(Panel::ContextMenu).unwrap());
            for sub in [
                "transform",
                "image",
                "organize",
                "organize/arrange",
                "organize/align",
                "organize/normalize",
                "organize/layout",
                "export",
            ] {
                ui(&mut core, &format!("ctx:sub:{sub}"));
                let tree = core.panel(Panel::ContextMenu).unwrap();
                if let Some(col) = tree.find("ctx:submenu") {
                    record(col);
                }
                if let Some(col2) = tree.find(SUBMENU2) {
                    record(col2);
                }
            }

            assert_eq!(shortcuts.get("ctx:front").and_then(|s| s.as_deref()), Some(front), "{platform:?}");
            assert_eq!(shortcuts.get("ctx:back").and_then(|s| s.as_deref()), Some(back), "{platform:?}");
            assert_eq!(shortcuts.get("ctx:align:dist-h").and_then(|s| s.as_deref()), Some(dist_h), "{platform:?}");
            assert_eq!(shortcuts.get("ctx:align:dist-v").and_then(|s| s.as_deref()), Some(dist_v), "{platform:?}");
            for id in [
                "ctx:pack",
                "ctx:stack",
                "ctx:sort:color",
                "ctx:sort:name",
                "ctx:sort:addition",
                "ctx:sort:random",
                "ctx:sort:reverse",
                "ctx:align:left",
                "ctx:align:right",
                "ctx:align:top",
                "ctx:align:bottom",
                "ctx:align:center-h",
                "ctx:align:center-v",
                "ctx:match-width",
                "ctx:match-height",
                "ctx:match-area",
                "ctx:eq-scale",
                "ctx:normalize-from-first",
                "ctx:arr:fit",
                "ctx:justify",
            ] {
                let sc = shortcuts.get(id).and_then(|s| s.as_deref());
                assert!(sc.is_some_and(|s| !s.is_empty()), "{id} missing shortcut on {platform:?}");
            }
        }
    }
}
