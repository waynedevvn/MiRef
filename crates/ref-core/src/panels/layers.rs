//! Layers and pages hierarchy (`22-layers.html`), including page operations and drag-reorder.
use crate::arrange;
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::ui::{ButtonKind, Choice, Node, Panel, TabStyle, Tone, Value, Widget};
use crate::{Core, Effect, modes, sync, theme};
use ref_editor::{Command, Kind, Node as BoardNode};

const TAB_KEY: &str = ":layers:tab";
const SEARCH_KEY: &str = ":layers:search";
const RENAME_KEY: &str = ":layers:renaming";

fn kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Page => "tool-page.svg",
        Kind::Frame => "tool-frame.svg",
        Kind::Image | Kind::Gif | Kind::Video | Kind::Embed => "import-media.svg",
        Kind::Note => "tool-note.svg",
        Kind::Text => "tool-text.svg",
        Kind::Swatch => "tool-swatch.svg",
        Kind::Chip => "tool-chip.svg",
        Kind::Table => "tool-table.svg",
        Kind::Sticker => "tool-sticker.svg",
        Kind::Rectangle => "tool-rectangle.svg",
        Kind::Ellipse => "tool-ellipse.svg",
        Kind::Path => "tool-draw.svg",
        Kind::Connector => "tool-connector.svg",
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Page => tr_key("Page"),
        Kind::Frame => tr_key("Frame"),
        Kind::Image => tr_key("Image"),
        Kind::Gif => "GIF",
        Kind::Video => tr_key("Video"),
        Kind::Embed => tr_key("Embed"),
        Kind::Note => tr_key("Sticky note"),
        Kind::Text => tr_key("Text"),
        Kind::Swatch => tr_key("Swatch"),
        Kind::Chip => tr_key("Tag chip"),
        Kind::Table => tr_key("Table"),
        Kind::Sticker => tr_key("Sticker"),
        Kind::Rectangle => tr_key("Rectangle"),
        Kind::Ellipse => tr_key("Ellipse"),
        Kind::Path => tr_key("Drawing"),
        Kind::Connector => tr_key("Connector"),
    }
}

fn display_name(core: &Core, item: &BoardNode) -> String {
    if matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed)
        && let Some(file) = core.source_name(item)
    {
        return file.to_owned();
    }
    let trimmed = item.name.trim();
    // `22-layers`: a named swatch also shows its colour, "Deep sea (#18364a)".
    if item.kind == Kind::Swatch && !trimmed.is_empty() && !item.fill.trim().is_empty() {
        return format!("{trimmed} ({})", item.fill.trim().to_lowercase());
    }
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    if matches!(item.kind, Kind::Text | Kind::Note | Kind::Chip) {
        let first = item.text.trim().lines().next().unwrap_or("").trim();
        if !first.is_empty() {
            return first.chars().take(40).collect();
        }
    }
    if item.kind == Kind::Swatch && !item.fill.trim().is_empty() {
        return item.fill.clone();
    }
    tr_str(kind_name(item.kind)).into_owned()
}

fn matches_query(core: &Core, item: &BoardNode, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let shown = display_name(core, item);
    let hay = format!("{shown} {} {} {} {}", item.name, item.text, kind_name(item.kind), tr_str(kind_name(item.kind))).to_lowercase();
    hay.contains(query)
}

fn ordered_pages<'a>(items: &[&'a BoardNode]) -> Vec<&'a BoardNode> {
    let mut pages: Vec<_> = items.iter().copied().filter(|n| n.kind == Kind::Page).collect();
    pages.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)).then(a.id.cmp(&b.id)));
    pages
}

fn inside_page(page: &BoardNode, item: &BoardNode) -> bool {
    if page.id == item.id || item.kind == Kind::Page {
        return false;
    }
    let p = arrange::bounds(page);
    let b = arrange::bounds(item);
    let cx = b[0] + b[2] / 2.;
    let cy = b[1] + b[3] / 2.;
    cx >= p[0] && cx <= p[0] + p[2] && cy >= p[1] && cy <= p[1] + p[3]
}

fn ordered_layers<'a>(core: &Core, items: &[&'a BoardNode], query: &str) -> Vec<(&'a BoardNode, bool)> {
    let pages = ordered_pages(items);
    let mut non_pages: Vec<_> = items.iter().copied().filter(|n| n.kind != Kind::Page).collect();
    non_pages.sort_by(|a, b| b.z.total_cmp(&a.z).then(a.id.cmp(&b.id)));
    if pages.is_empty() {
        return non_pages
            .into_iter()
            .filter(|n| matches_query(core, n, query))
            .map(|n| (n, false))
            .collect();
    }
    let mut placed = Vec::with_capacity(items.len());
    let mut claimed = std::collections::BTreeSet::new();
    for page in &pages {
        let mut group: Vec<&'a BoardNode> = Vec::new();
        for item in &non_pages {
            if !claimed.contains(&item.id) && inside_page(page, item) {
                claimed.insert(item.id.clone());
                if matches_query(core, item, query) {
                    group.push(*item);
                }
            }
        }
        if !query.is_empty() {
            if !group.is_empty() {
                placed.push((*page, false));
                for item in group {
                    placed.push((item, true));
                }
            }
        } else {
            placed.push((*page, false));
            if !core.layers_collapsed.contains(&page.id) {
                for item in group {
                    placed.push((item, true));
                }
            }
        }
    }
    for item in non_pages {
        if !claimed.contains(&item.id) && matches_query(core, item, query) {
            placed.push((item, false));
        }
    }
    placed
}

fn vis_button(item: &BoardNode, label: &str, read_only: bool) -> Node {
    Node::leaf(
        format!("layers:vis:{}", item.id),
        Widget::IconButton {
            icon: if item.hidden { "eye-off.svg" } else { "eye.svg" }.into(),
            tooltip: if item.hidden {
                trf("Show {name}", &[("name", label)])
            } else {
                trf("Hide {name}", &[("name", label)])
            },
            selected: item.hidden,
            disabled: read_only,
        },
    )
}

fn layer_row(core: &Core, item: &BoardNode, indented: bool, read_only: bool) -> Node {
    let label = display_name(core, item);
    let selected = core.selection.contains(&item.id);
    let renaming = core.setting_drafts.get(RENAME_KEY).map(String::as_str) == Some(item.id.as_str());
    let row_id = if indented {
        format!("layers:row:indent:{}", item.id)
    } else {
        format!("layers:row:{}", item.id)
    };
    let mut children = Vec::with_capacity(6);
    if item.kind == Kind::Page {
        let collapsed = core.layers_collapsed.contains(&item.id);
        children.push(Node::leaf(
            format!("layers:toggle:{}", item.id),
            Widget::IconButton {
                icon: if collapsed { "chevron-right.svg" } else { "chevron-down.svg" }.into(),
                tooltip: if collapsed {
                    trf("Expand {name}", &[("name", &label)])
                } else {
                    trf("Collapse {name}", &[("name", &label)])
                },
                selected: collapsed,
                disabled: false,
            },
        ));
    }
    if renaming {
        children.push(Node::leaf(
            format!("layers:rename:{}", item.id),
            Widget::Field {
                label: String::new(),
                value: item.name.clone(),
                placeholder: tr_str(kind_name(item.kind)).into_owned(),
                max_len: 120,
                error: String::new(),
                disabled: item.locked || read_only,
            },
        ));
    } else {
        children.push(Node::leaf(
            format!("layers:item:{}", item.id),
            Widget::Button {
                label: label.clone(),
                icon: Some(kind_icon(item.kind).into()),
                shortcut: None,
                selected,
                disabled: false,
                danger: false,
                swatch: None,
            },
        ));
    }
    children.push(vis_button(item, &label, read_only));
    children.push(Node::leaf(
        format!("layers:rename-btn:{}", item.id),
        Widget::IconButton {
            icon: "tool-draw.svg".into(),
            tooltip: trf("Rename {name}", &[("name", &label)]),
            selected: renaming,
            disabled: item.locked || read_only,
        },
    ));
    children.push(Node::leaf(
        format!("layers:lock:{}", item.id),
        Widget::IconButton {
            icon: if item.locked { "lock.svg" } else { "unlock.svg" }.into(),
            tooltip: if item.locked {
                trf("Unlock {name}", &[("name", &label)])
            } else {
                trf("Lock {name}", &[("name", &label)])
            },
            selected: item.locked,
            disabled: read_only,
        },
    ));
    children.push(Node::leaf(
        format!("layers:delete:{}", item.id),
        Widget::IconButton {
            icon: "trash.svg".into(),
            tooltip: trf("Delete {name}", &[("name", &label)]),
            selected: false,
            disabled: item.locked || read_only,
        },
    ));
    Node::with(row_id, Widget::Row { gap: theme::SPACE_2 }, children)
}

fn page_row(core: &Core, page: &BoardNode, index: usize, total: usize, read_only: bool) -> Node {
    let label = display_name(core, page);
    let selected = core.selection.contains(&page.id);
    let renaming = core.setting_drafts.get(RENAME_KEY).map(String::as_str) == Some(page.id.as_str());
    let main = if renaming {
        let n = (index + 1).to_string();
        Node::leaf(
            format!("layers:rename:{}", page.id),
            Widget::Field {
                label: String::new(),
                value: page.name.clone(),
                placeholder: trf("Page {n}", &[("n", &n)]),
                max_len: 80,
                error: String::new(),
                disabled: page.locked || read_only,
            },
        )
    } else {
        Node::leaf(
            format!("layers:item:{}", page.id),
            Widget::Button {
                label: label.clone(),
                icon: Some("tool-page.svg".into()),
                shortcut: None,
                selected,
                disabled: false,
                danger: false,
                swatch: None,
            },
        )
    };
    Node::with(
        format!("layers:page:{}", page.id),
        Widget::Row { gap: theme::SPACE_2 },
        vec![
            main,
            vis_button(page, &label, read_only),
            Node::leaf(
                format!("layers:rename-btn:{}", page.id),
                Widget::IconButton {
                    icon: "tool-draw.svg".into(),
                    tooltip: trf("Rename {name}", &[("name", &label)]),
                    selected: renaming,
                    disabled: page.locked || read_only,
                },
            ),
            Node::leaf(
                format!("layers:page-up:{}", page.id),
                Widget::IconButton {
                    icon: "chevron-up.svg".into(),
                    tooltip: tr("Move page up").into_owned(),
                    selected: false,
                    disabled: index == 0 || page.locked || read_only,
                },
            ),
            Node::leaf(
                format!("layers:page-down:{}", page.id),
                Widget::IconButton {
                    icon: "chevron-down.svg".into(),
                    tooltip: tr("Move page down").into_owned(),
                    selected: false,
                    disabled: index + 1 >= total || page.locked || read_only,
                },
            ),
            Node::leaf(
                format!("layers:delete-page:{}", page.id),
                Widget::IconButton {
                    icon: "trash.svg".into(),
                    tooltip: trf("Delete {name}", &[("name", &label)]),
                    selected: false,
                    disabled: page.locked || read_only,
                },
            ),
        ],
    )
}

/// Build the layers and pages hierarchy panel (`22-layers.html`) for the current board.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::Layers) || !core.caps.allows(crate::action::Action::ToggleLayers) {
        return None;
    }
    let board = core.board.as_ref()?;
    let read_only = sync::read_only(core);
    let items = board.items();
    let pages = ordered_pages(&items);
    let item_count = items.iter().filter(|n| n.kind != Kind::Page).count();
    let tab = core.setting_drafts.get(TAB_KEY).map(String::as_str).unwrap_or("layers");
    let search = core.setting_drafts.get(SEARCH_KEY).cloned().unwrap_or_default();
    let query = search.trim().to_lowercase();

    let layers_count_s = item_count.to_string();
    let pages_count_s = pages.len().to_string();
    let tabs = Node::leaf(
        "layers:tabs",
        Widget::Tabs {
            options: vec![
                Choice { value: "layers".into(), label: trf("Layers {count}", &[("count", &layers_count_s)]), icon: None },
                Choice { value: "pages".into(), label: trf("Pages {count}", &[("count", &pages_count_s)]), icon: None },
            ],
            value: tab.to_owned(),
            style: TabStyle::Panel,
        },
    );
    let search_field = Node::leaf(
        "layers:search",
        Widget::Field {
            label: String::new(),
            value: search,
            placeholder: tr("Find a reference…").into_owned(),
            max_len: 120,
            error: String::new(),
            disabled: false,
        },
    );

    let mut list_rows = Vec::new();
    if tab == "pages" {
        list_rows.push(Node::leaf(
            "layers:add-page",
            Widget::ActionButton {
                label: tr("Add page").into_owned(),
                icon: Some("plus.svg".into()),
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: read_only,
            },
        ));
        let filtered: Vec<_> = pages.into_iter().filter(|p| matches_query(core, p, &query)).collect();
        let total = filtered.len();
        for (idx, page) in filtered.into_iter().enumerate() {
            list_rows.push(page_row(core, page, idx, total, read_only));
        }
        if total == 0 {
            let msg = if !query.is_empty() { tr("No matching references.") } else { tr("No pages yet.") };
            list_rows.push(Node::leaf("layers:empty", Widget::Text { text: msg.into_owned(), tone: Tone::Muted }));
        }
    } else {
        let ordered = ordered_layers(core, &items, &query);
        for (item, indented) in &ordered {
            list_rows.push(layer_row(core, item, *indented, read_only));
        }
        if ordered.is_empty() {
            let msg = if !query.is_empty() {
                tr("No matching references.")
            } else {
                tr("Your board layers will appear here.")
            };
            list_rows.push(Node::leaf("layers:empty", Widget::Text { text: msg.into_owned(), tone: Tone::Muted }));
        }
    }

    let mut children = vec![
        Node::leaf("layers:title", Widget::Text { text: tr("Layers & pages").into(), tone: Tone::Normal }),
    ];
    if let Some(sc) = core.shortcut_display(crate::action::Action::ToggleLayers) {
        children.push(Node::leaf("layers:shortcut", Widget::Kbd { keys: sc, boxed: true }));
    }
    children.extend([
        tabs,
        search_field,
        Node::with("layers:list", Widget::Stack { gap: theme::SPACE_2 }, list_rows),
        Node::leaf(
            "layers:foot",
            Widget::Text { text: tr("Double-click a layer to bring it into view.").into(), tone: Tone::Muted },
        ),
    ]);
    Some(Node::with("layers", Widget::Stack { gap: theme::SPACE_8 }, children))
}

/// Handle keyboard shortcuts inside inline layer/page rename fields.
pub fn handle_key(core: &mut Core, id: &str, chord: &crate::keys::Chord, _text: String) -> Vec<Effect> {
    if id.starts_with("layers:rename:") && crate::keys::is_cancel_chord(chord) {
        core.setting_drafts.remove(RENAME_KEY);
        return vec![Effect::FocusUi(None), Effect::View];
    }
    Vec::new()
}

/// Select, focus, filter, rename, hide/show, lock, add/delete, and reorder layers or pages.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if matches!(id, "layers" | "layers:close") && matches!(value, Value::Click) {
        if core.dialog == Some(Panel::Layers) {
            core.dialog = None;
            return vec![Effect::View];
        }
        return Vec::new();
    }
    if id == "layers:tabs"
        && let Value::Text(ref tab) = value
        && matches!(tab.as_str(), "layers" | "pages")
    {
        core.setting_drafts.insert(TAB_KEY.into(), tab.clone());
        core.setting_drafts.remove(RENAME_KEY);
        return vec![Effect::View];
    }
    if id == "layers:search"
        && let Value::Text(ref text) = value
    {
        if text.is_empty() {
            core.setting_drafts.remove(SEARCH_KEY);
        } else {
            core.setting_drafts.insert(SEARCH_KEY.into(), text.clone());
        }
        return vec![Effect::View];
    }
    if let Some(page_id) = id.strip_prefix("layers:toggle:")
        && matches!(value, Value::Click)
    {
        if !core.layers_collapsed.remove(page_id) {
            core.layers_collapsed.insert(page_id.into());
        }
        crate::library::save_layers_collapsed(core);
        return vec![Effect::View];
    }
    if let Some(item_id) = id.strip_prefix("layers:item:") {
        if matches!(value, Value::DoubleClick) {
            core.selection = vec![item_id.into()];
            let mut effects = vec![Effect::Selection];
            effects.extend(modes::fit(core, true));
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            return effects;
        }
        if matches!(value, Value::Click) {
            core.selection = vec![item_id.into()];
            return vec![Effect::Selection, Effect::View];
        }
    }
    if let Some(item_id) = id.strip_prefix("layers:focus:")
        && matches!(value, Value::Click)
    {
        core.selection = vec![item_id.into()];
        let mut effects = vec![Effect::Selection];
        effects.extend(modes::fit(core, true));
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if let Some(item_id) = id.strip_prefix("layers:rename-btn:")
        && matches!(value, Value::Click)
    {
        if sync::read_only(core) {
            return Vec::new();
        }
        if core.setting_drafts.get(RENAME_KEY).map(String::as_str) == Some(item_id) {
            core.setting_drafts.remove(RENAME_KEY);
            return vec![Effect::FocusUi(None), Effect::View];
        }
        core.setting_drafts.insert(RENAME_KEY.into(), item_id.into());
        return vec![Effect::FocusUi(Some(format!("layers:rename:{item_id}"))), Effect::View];
    }
    if let Some(rest) = id.strip_prefix("layers:rename:")
        && let Value::Text(name) = value
    {
        core.setting_drafts.remove(RENAME_KEY);
        return put(core, rest, false, |n| {
            let mut x = n.clone();
            x.name = name.clone();
            x
        });
    }
    if let Some(rest) = id.strip_prefix("layers:vis:") {
        let next = match value {
            Value::Bool(v) => Some(v),
            Value::Click => core.board.as_ref().and_then(|b| b.get(rest)).map(|n| !n.hidden),
            _ => None,
        };
        if let Some(v) = next {
            let mut effects = put(core, rest, true, |n| {
                let mut x = n.clone();
                x.hidden = v;
                x
            });
            if v {
                let before = core.selection.len();
                core.selection.retain(|id| id != rest);
                if core.selection.len() != before {
                    core.close_properties_if_unselected();
                    if !effects.contains(&Effect::Selection) {
                        effects.push(Effect::Selection);
                    }
                    if !effects.contains(&Effect::View) {
                        effects.push(Effect::View);
                    }
                }
            }
            return effects;
        }
    }
    if let Some(rest) = id.strip_prefix("layers:lock:") {
        let next = match value {
            Value::Bool(v) => Some(v),
            Value::Click => core.board.as_ref().and_then(|b| b.get(rest)).map(|n| !n.locked),
            _ => None,
        };
        if let Some(v) = next {
            return put(core, rest, true, |n| {
                let mut x = n.clone();
                x.locked = v;
                x
            });
        }
    }
    if let Some(rest) = id.strip_prefix("layers:order:") {
        let Some((item_id, target)) = rest.split_once(':') else { return Vec::new() };
        let Ok(z) = target.parse::<f64>() else { return Vec::new() };
        return put(core, item_id, false, |n| {
            let mut x = n.clone();
            x.z = z;
            x
        });
    }
    if let Some(rest) = id.strip_prefix("layers:reorder:")
        && matches!(value, Value::Click)
    {
        let Some((src_id, dst_id)) = rest.split_once(':') else { return Vec::new() };
        return reorder_onto(core, src_id, dst_id);
    }
    if let Some(page_id) = id.strip_prefix("layers:page-up:")
        && matches!(value, Value::Click)
    {
        return shift_page(core, page_id, -1);
    }
    if let Some(page_id) = id.strip_prefix("layers:page-down:")
        && matches!(value, Value::Click)
    {
        return shift_page(core, page_id, 1);
    }
    if id == "layers:add-page" && matches!(value, Value::Click) {
        return crate::panels::pages::add_page(core);
    }
    if let Some(page_id) = id.strip_prefix("layers:delete-page:")
        && matches!(value, Value::Click)
    {
        return delete_item(core, page_id);
    }
    if let Some(item_id) = id.strip_prefix("layers:delete:")
        && matches!(value, Value::Click)
    {
        return delete_item(core, item_id);
    }
    if id == "layers:delete" && matches!(value, Value::Click) {
        let Some(item_id) = core.selection.first().cloned() else { return Vec::new() };
        return delete_item(core, &item_id);
    }
    Vec::new()
}

fn swap_pages(core: &mut Core, src_id: &str, dst_id: &str) -> Vec<Effect> {
    if sync::read_only(core) || src_id == dst_id {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let (Some(src), Some(dst)) = (board.get(src_id), board.get(dst_id)) else { return Vec::new() };
    if src.kind != Kind::Page || dst.kind != Kind::Page || src.locked || dst.locked {
        return Vec::new();
    }
    let dx_a = dst.x - src.x;
    let dy_a = dst.y - src.y;
    let dx_b = src.x - dst.x;
    let dy_b = src.y - dst.y;
    let mut a = src.clone();
    let mut b = dst.clone();
    a.x = dst.x;
    a.y = dst.y;
    b.x = src.x;
    b.y = src.y;
    let mut updated = vec![a, b];
    for item in board.items() {
        if item.kind == Kind::Page {
            continue;
        }
        if item.kind == Kind::Connector && (item.start_binding.is_some() || item.end_binding.is_some()) {
            continue;
        }
        if inside_page(src, item) {
            let mut moved = item.clone();
            moved.x += dx_a;
            moved.y += dy_a;
            updated.push(moved);
        } else if inside_page(dst, item) {
            let mut moved = item.clone();
            moved.x += dx_b;
            moved.y += dy_b;
            updated.push(moved);
        }
    }
    crate::follow_connectors_at(board, &mut updated, core.camera.zoom);
    core.commit_board(Command::Put { items: updated })
}

fn reorder_onto(core: &mut Core, src_id: &str, dst_id: &str) -> Vec<Effect> {
    if src_id == dst_id {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let (Some(src), Some(dst)) = (board.get(src_id), board.get(dst_id)) else { return Vec::new() };
    if src.locked {
        return Vec::new();
    }
    if src.kind == Kind::Page && dst.kind == Kind::Page {
        return swap_pages(core, src_id, dst_id);
    }
    let mut items = board.items();
    items.sort_by(|a, b| b.z.total_cmp(&a.z).then(a.id.cmp(&b.id)));
    let Some(dst_idx) = items.iter().position(|n| n.id == dst_id) else { return Vec::new() };
    let src_idx = items.iter().position(|n| n.id == src_id).unwrap_or(dst_idx);
    let target_z = if src_idx > dst_idx {
        let above = dst_idx.checked_sub(1).and_then(|i| items.get(i)).map(|n| n.z);
        above.map_or(dst.z + 1., |hi| (hi + dst.z) / 2.)
    } else {
        let below = items.get(dst_idx + 1).map(|n| n.z);
        below.map_or(dst.z - 1., |lo| (dst.z + lo) / 2.)
    };
    put(core, src_id, false, |n| {
        let mut x = n.clone();
        x.z = target_z;
        x
    })
}

fn shift_page(core: &mut Core, page_id: &str, delta: isize) -> Vec<Effect> {
    let other_id = {
        let Some(board) = core.board.as_ref() else { return Vec::new() };
        let all = board.items();
        let pages = ordered_pages(&all);
        let Some(pos) = pages.iter().position(|p| p.id == page_id) else { return Vec::new() };
        let Some(target) = pos.checked_add_signed(delta) else { return Vec::new() };
        pages.get(target).map(|p| p.id.clone())
    };
    let Some(other_id) = other_id else { return Vec::new() };
    swap_pages(core, page_id, &other_id)
}

fn delete_item(core: &mut Core, id: &str) -> Vec<Effect> {
    if sync::read_only(core) {
        return Vec::new();
    }
    let Some(command) = core.board.as_ref().and_then(|b| crate::ops::delete(b, &[id.to_owned()])) else {
        return Vec::new();
    };
    core.setting_drafts.remove(RENAME_KEY);
    core.commit_board(command)
}

fn put(core: &mut Core, id: &str, allow_locked: bool, f: impl Fn(&BoardNode) -> BoardNode) -> Vec<Effect> {
    if sync::read_only(core) {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let Some(item) = board.get(id) else { return Vec::new() };
    if item.locked && !allow_locked {
        return Vec::new();
    }
    core.commit_board(Command::Put { items: vec![f(item)] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::tool::Tool;
    use crate::ui::Panel;
    use crate::{Event, Store};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn layers_reorder_pages_and_items_undo() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut p1 = crate::tool::place(Tool::Page, [520., 380.], 1., 0).unwrap();
        p1.id = "p1".into();
        p1.name = "Concept BG".into();
        let mut item = crate::tool::place(Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        item.id = "item".into();
        item.name = "Hero".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![p1, item], 1).unwrap()), &Default::default());
        core.dialog = Some(Panel::Layers);
        core.selection = vec!["item".into()];

        let tree = core.panel(Panel::Layers).unwrap();
        assert!(tree.find("layers:tabs").is_some());
        assert!(tree.find("layers:search").is_some());
        assert!(tree.find("layers:lock:item").is_some());
        assert!(tree.find("layers:foot").is_some());

        core.dispatch(Event::Ui(Panel::Layers, "layers:order:item:9".into(), Value::Click), &Default::default());
        assert!(core.board.as_ref().unwrap().can_undo());


        core.dispatch(Event::Ui(Panel::Layers, "layers:lock:item".into(), Value::Click), &Default::default());
        assert!(core.board.as_ref().unwrap().get("item").unwrap().locked);
        core.dispatch(Event::Ui(Panel::Layers, "layers:lock:item".into(), Value::Click), &Default::default());
        assert!(!core.board.as_ref().unwrap().get("item").unwrap().locked);

        core.dispatch(Event::Ui(Panel::Layers, "layers:tabs".into(), Value::Text("pages".into())), &Default::default());
        core.dispatch(Event::Ui(Panel::Layers, "layers:add-page".into(), Value::Click), &Default::default());
        assert_eq!(core.board.as_ref().unwrap().items().iter().filter(|n| n.kind == Kind::Page).count(), 2);
        core.dispatch(
            Event::Ui(Panel::Layers, "layers:rename:p1".into(), Value::Text("Renamed".into())),
            &Default::default(),
        );
        assert_eq!(core.board.as_ref().unwrap().get("p1").unwrap().name, "Renamed");
        core.dispatch(Event::Ui(Panel::Layers, "layers:page-down:p1".into(), Value::Click), &Default::default());
        core.dispatch(Event::Ui(Panel::Layers, "layers:delete-page:p1".into(), Value::Click), &Default::default());
        assert!(core.board.as_ref().unwrap().get("p1").is_none());
    }

    #[test]
    fn layers_group_by_page_collapse_use_asset_names_and_filter_groups() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut p1 = crate::tool::place(Tool::Page, [500., 500.], 1., 0).unwrap();
        p1.id = "p1".into();
        p1.x = 0.; p1.y = 0.; p1.width = 1000.; p1.height = 1000.;
        p1.name = "Concept BG".into();
        let mut p2 = crate::tool::place(Tool::Page, [2500., 500.], 1., 1).unwrap();
        p2.id = "p2".into();
        p2.x = 2000.; p2.y = 0.; p2.width = 1000.; p2.height = 1000.;
        p2.name = "Symbols".into();

        let mut img = crate::tool::place(Tool::Rectangle, [200., 200.], 1., 0).unwrap();
        img.id = "img".into();
        img.kind = Kind::Image;
        img.name = "Moonlit ghost galleon keyframe — base game backdrop".into();
        img.asset = Some("hash-hero".into());
        img.z = 2.;
        let mut note = crate::tool::place(Tool::Note, [300., 300.], 1., 0).unwrap();
        note.id = "note".into();
        note.name = "Lighting direction".into();
        note.z = 5.;
        let mut tbl = crate::tool::place(Tool::Table, [2200., 200.], 1., 0).unwrap();
        tbl.id = "tbl".into();
        tbl.name = "Asset delivery tracker".into();
        tbl.z = 1.;

        core.dispatch(Event::Open(Board::from_items("Board", vec![p1, p2, img, note, tbl], 1).unwrap()), &Default::default());
        core.library.assets.insert("hash-hero".into(), crate::library::Asset {
            id: "hash-hero".into(),
            name: "ghost_ship_moonlight_v04.png".into(),
            mime: "image/png".into(),
            size: 100,
            width: 1920.,
            height: 1124.,
            duration: None,
            poster: None,
            storage: "local".into(),
            dhash: None,
            animated: false,
        });
        core.dialog = Some(Panel::Layers);

        let tree = core.panel(Panel::Layers).unwrap();
        let Widget::Tabs { options, .. } = &tree.find("layers:tabs").unwrap().widget else { panic!("tabs"); };
        assert_eq!(options[0].label, "Layers 3");
        assert_eq!(options[1].label, "Pages 2");

        let list = tree.find("layers:list").unwrap();
        let row_ids: Vec<&str> = list.children.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(row_ids, vec![
            "layers:row:p1",
            "layers:row:indent:note",
            "layers:row:indent:img",
            "layers:row:p2",
            "layers:row:indent:tbl",
        ]);
        assert!(matches!(
            &tree.find("layers:item:img").unwrap().widget,
            Widget::Button { label, .. } if label == "ghost_ship_moonlight_v04.png"
        ));

        // Collapse Concept BG hides its children while Symbols stays expanded.
        core.dispatch(Event::Ui(Panel::Layers, "layers:toggle:p1".into(), Value::Click), &Default::default());
        let collapsed_ids: Vec<String> = core.panel(Panel::Layers).unwrap().find("layers:list").unwrap()
            .children.iter().map(|c| c.id.clone()).collect();
        assert_eq!(collapsed_ids, vec!["layers:row:p1", "layers:row:p2", "layers:row:indent:tbl"]);

        // Search filters within groups, hides empty groups, and finds items by asset filename.
        core.dispatch(Event::Ui(Panel::Layers, "layers:search".into(), Value::Text("ghost_ship".into())), &Default::default());
        let filtered_ids: Vec<String> = core.panel(Panel::Layers).unwrap().find("layers:list").unwrap()
            .children.iter().map(|c| c.id.clone()).collect();
        assert_eq!(filtered_ids, vec!["layers:row:p1", "layers:row:indent:img"]);
    }

    #[test]
    fn layer_visibility_rename_delete_and_page_reorder_moves_contents() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut p1 = crate::tool::place(Tool::Page, [500., 400.], 1., 0).unwrap();
        p1.id = "p1".into();
        p1.x = 0.; p1.y = 0.; p1.width = 1000.; p1.height = 800.;
        let mut p2 = crate::tool::place(Tool::Page, [1600., 400.], 1., 1).unwrap();
        p2.id = "p2".into();
        p2.x = 1100.; p2.y = 0.; p2.width = 1000.; p2.height = 800.;
        let mut note = crate::tool::place(Tool::Note, [200., 200.], 1., 0).unwrap();
        note.id = "n1".into();
        note.x = 150.; note.y = 150.;
        let mut rect = crate::tool::place(Tool::Rectangle, [1300., 200.], 1., 0).unwrap();
        rect.id = "r2".into();
        rect.x = 1250.; rect.y = 150.;
        core.dispatch(Event::Open(Board::from_items("Board", vec![p1, p2, note, rect], 1).unwrap()), &Default::default());
        core.dialog = Some(Panel::Layers);
        core.selection = vec!["n1".into()];

        // Visibility toggle persists through CRDT snapshot, hides from modes.shows, and deselects.
        core.dispatch(Event::Ui(Panel::Layers, "layers:vis:n1".into(), Value::Click), &Default::default());
        assert!(core.board().unwrap().get("n1").unwrap().hidden);
        assert!(core.selection.is_empty());
        assert!(!core.modes.shows(core.board().unwrap().get("n1").unwrap()));
        let reopened = Board::from_snapshot(&core.board().unwrap().snapshot().unwrap(), 2).unwrap();
        assert!(reopened.get("n1").unwrap().hidden);

        // Rename and delete work for every layer row kind.
        core.dispatch(Event::Ui(Panel::Layers, "layers:rename-btn:n1".into(), Value::Click), &Default::default());
        assert!(core.panel(Panel::Layers).unwrap().find("layers:rename:n1").is_some());
        core.dispatch(Event::Ui(Panel::Layers, "layers:rename:n1".into(), Value::Text("Key note".into())), &Default::default());
        assert_eq!(core.board().unwrap().get("n1").unwrap().name, "Key note");

        // Reordering pages swaps page positions AND moves each page's contents in one undo step.
        core.dispatch(Event::Ui(Panel::Layers, "layers:page-down:p1".into(), Value::Click), &Default::default());
        assert_eq!(core.board().unwrap().get("p1").unwrap().x, 1100.);
        assert_eq!(core.board().unwrap().get("p2").unwrap().x, 0.);
        assert_eq!(core.board().unwrap().get("n1").unwrap().x, 1250.);
        assert_eq!(core.board().unwrap().get("r2").unwrap().x, 150.);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(crate::action::Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("p1").unwrap().x, 0.);
        assert_eq!(core.board().unwrap().get("n1").unwrap().x, 150.);
        assert_eq!(core.board().unwrap().get("r2").unwrap().x, 1250.);

        // Delete from layer row removes the item.
        core.dispatch(Event::Ui(Panel::Layers, "layers:delete:r2".into(), Value::Click), &Default::default());
        assert!(core.board().unwrap().get("r2").is_none());
    }
}
