//! Layers and pages hierarchy (`22-layers.html`), including page operations and drag-reorder.
use crate::arrange;
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::ui::{ButtonKind, Choice, Node, Panel, TabStyle, Tone, Value, Widget};
use crate::{Core, Effect, modes, sync, theme};
use ref_editor::{Command, Kind, Node as BoardNode};

const TAB_KEY: &str = ":layers:tab";
const SEARCH_KEY: &str = ":layers:search";
const RENAME_KEY: &str = ":layers:renaming";
const SELECTED_GROUP_KEY: &str = ":layers:selected_group";
const HIERARCHY_SELECTED_KEY: &str = ":layers:hierarchy_selected";
/// The selection [`SELECTED_GROUP_KEY`] was chosen with; any other selection drops the group.
const SELECTED_GROUP_SEL_KEY: &str = ":layers:selected_group_sel";

/// Fingerprint of the current selection. The hierarchy drafts store it, so they hold only while
/// the selection they were made for is unchanged (a canvas click, board switch or undo ends them).
fn selection_mark(core: &Core) -> String {
    core.selection.join("\n")
}

/// Mark the current selection as made in the hierarchy (`#90`: locked items stay editable there).
pub(crate) fn mark_hierarchy_selected(core: &mut Core) {
    let mark = selection_mark(core);
    core.setting_drafts.insert(HIERARCHY_SELECTED_KEY.into(), mark);
}

/// Drop all hierarchy-selection drafts whenever selection changes outside the Layers panel.
pub(crate) fn clear_hierarchy_selection(core: &mut Core) {
    core.setting_drafts.remove(HIERARCHY_SELECTED_KEY);
    core.setting_drafts.remove(SELECTED_GROUP_KEY);
    core.setting_drafts.remove(SELECTED_GROUP_SEL_KEY);
}

/// Remember `gid` as the hierarchy's selected group for the current selection.
fn set_selected_group(core: &mut Core, gid: &str) {
    let mark = selection_mark(core);
    core.setting_drafts.insert(SELECTED_GROUP_KEY.into(), gid.into());
    core.setting_drafts.insert(SELECTED_GROUP_SEL_KEY.into(), mark);
}

pub(crate) fn selected_group_id(core: &Core) -> Option<&str> {
    let mark = core.setting_drafts.get(SELECTED_GROUP_SEL_KEY)?;
    (*mark == selection_mark(core)).then(|| core.setting_drafts.get(SELECTED_GROUP_KEY).map(String::as_str))?
}

pub(crate) fn is_hierarchy_selected(core: &Core, id: &str) -> bool {
    core.selection.iter().any(|s| s == id)
        && (core.setting_drafts.get(HIERARCHY_SELECTED_KEY).is_some_and(|mark| *mark == selection_mark(core))
            || core.dialog == Some(Panel::Layers))
}

/// Start inline rename in `Panel::Layers` for the current selection or selected group (`F2`).
pub(crate) fn begin_rename_selection(core: &mut Core) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let target = if let Some(gid) = selected_group_id(core)
        && board.groups().contains_key(gid)
    {
        format!("group:{gid}")
    } else if core.selection.len() == 1 {
        let id = &core.selection[0];
        let Some(item) = board.get(id) else { return Vec::new() };
        if item.locked && !is_hierarchy_selected(core, id) {
            return vec![
                Effect::Notice(tr("Unlock item to rename it.").into_owned()),
                Effect::View,
            ];
        }
        id.clone()
    } else if core.selection.len() >= 2 {
        // The selected group itself, which for a nested selection is the child group, not its outermost one.
        let selected_group = core
            .selected_group_members()
            .map(|(group, _)| group.to_owned())
            .filter(|group| board.groups().contains_key(group));
        if let Some(gid) = selected_group {
            format!("group:{gid}")
        } else {
            core.selection[0].clone()
        }
    } else {
        return Vec::new();
    };
    core.dialog = Some(Panel::Layers);
    core.popover = None;
    let is_page = !target.starts_with("group:")
        && board.get(&target).is_some_and(|n| n.kind == Kind::Page);
    if !is_page || core.setting_drafts.get(TAB_KEY).map(String::as_str) != Some("pages") {
        core.setting_drafts.insert(TAB_KEY.into(), "layers".into());
    }
    core.setting_drafts.insert(RENAME_KEY.into(), target.clone());
    vec![Effect::FocusUi(Some(format!("layers:rename:{target}"))), Effect::View]
}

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

enum LayerEntry<'a> {
    Item { item: &'a BoardNode, indented: bool, has_children: bool },
    Group { id: &'a str, group: &'a ref_editor::Group, indented: bool },
}

fn root_ancestor_item<'a>(
    item_map: &std::collections::HashMap<&'a str, &'a BoardNode>,
    item: &'a BoardNode,
) -> &'a BoardNode {
    let mut cur = item;
    let mut seen = std::collections::HashSet::from([item.id.as_str()]);
    while let Some(pid) = cur.parent_id.as_deref() {
        if !seen.insert(pid) {
            break;
        }
        let Some(&parent) = item_map.get(pid) else { break };
        cur = parent;
    }
    cur
}

fn group_display_name(group: &ref_editor::Group) -> String {
    let trimmed = group.name.trim();
    if trimmed.is_empty() {
        tr("Group").into_owned()
    } else {
        trimmed.to_owned()
    }
}

fn group_matches_query(
    core: &Core,
    gid: &str,
    groups: &std::collections::BTreeMap<String, ref_editor::Group>,
    group_child_groups: &std::collections::HashMap<&str, Vec<&str>>,
    group_child_items: &std::collections::HashMap<&str, Vec<&BoardNode>>,
    item_children: &std::collections::HashMap<&str, Vec<&BoardNode>>,
    query: &str,
    visited: &mut std::collections::HashSet<String>,
) -> bool {
    if query.is_empty() {
        return true;
    }
    if !visited.insert(gid.to_owned()) {
        return false;
    }
    if groups.get(gid).is_some_and(|g| group_display_name(g).to_lowercase().contains(query)) {
        return true;
    }
    if let Some(items) = group_child_items.get(gid) {
        for item in items {
            if item_subtree_matches(core, item, item_children, query, &mut Default::default()) {
                return true;
            }
        }
    }
    if let Some(kids) = group_child_groups.get(gid) {
        for child_gid in kids {
            if group_matches_query(
                core,
                child_gid,
                groups,
                group_child_groups,
                group_child_items,
                item_children,
                query,
                visited,
            ) {
                return true;
            }
        }
    }
    false
}

fn item_subtree_matches(
    core: &Core,
    item: &BoardNode,
    item_children: &std::collections::HashMap<&str, Vec<&BoardNode>>,
    query: &str,
    visited: &mut std::collections::HashSet<String>,
) -> bool {
    if query.is_empty() {
        return true;
    }
    if !visited.insert(item.id.clone()) {
        return false;
    }
    if matches_query(core, item, query) {
        return true;
    }
    if let Some(kids) = item_children.get(item.id.as_str()) {
        for kid in kids {
            if item_subtree_matches(core, kid, item_children, query, visited) {
                return true;
            }
        }
    }
    false
}

fn group_max_z(
    gid: &str,
    group_child_groups: &std::collections::HashMap<&str, Vec<&str>>,
    group_child_items: &std::collections::HashMap<&str, Vec<&BoardNode>>,
    visited: &mut std::collections::HashSet<String>,
) -> f64 {
    if !visited.insert(gid.to_owned()) {
        return f64::NEG_INFINITY;
    }
    let mut max_z = group_child_items
        .get(gid)
        .and_then(|v| v.iter().map(|n| n.z).max_by(f64::total_cmp))
        .unwrap_or(f64::NEG_INFINITY);
    if let Some(kids) = group_child_groups.get(gid) {
        for child_gid in kids {
            max_z = max_z.max(group_max_z(child_gid, group_child_groups, group_child_items, visited));
        }
    }
    max_z
}

#[allow(clippy::too_many_arguments)]
fn emit_item_tree<'a>(
    core: &Core,
    item: &'a BoardNode,
    depth: usize,
    item_children: &std::collections::HashMap<&str, Vec<&'a BoardNode>>,
    query: &str,
    visited: &mut std::collections::HashSet<String>,
    out: &mut Vec<LayerEntry<'a>>,
) {
    if !visited.insert(item.id.clone()) {
        return;
    }
    if !item_subtree_matches(core, item, item_children, query, &mut Default::default()) {
        return;
    }
    let kids = item_children.get(item.id.as_str()).map(Vec::as_slice).unwrap_or(&[]);
    let has_children = item.kind == Kind::Page || !kids.is_empty();
    out.push(LayerEntry::Item {
        item,
        indented: depth > 0,
        has_children,
    });
    if !kids.is_empty() && (!query.is_empty() || !core.layers_collapsed.contains(&item.id)) {
        for kid in kids {
            emit_item_tree(core, kid, depth + 1, item_children, query, visited, out);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_group_tree<'a>(
    core: &Core,
    gid: &'a str,
    depth: usize,
    groups: &'a std::collections::BTreeMap<String, ref_editor::Group>,
    group_child_groups: &std::collections::HashMap<&str, Vec<&'a str>>,
    group_child_items: &std::collections::HashMap<&str, Vec<&'a BoardNode>>,
    item_children: &std::collections::HashMap<&str, Vec<&'a BoardNode>>,
    query: &str,
    visited_groups: &mut std::collections::HashSet<String>,
    visited_items: &mut std::collections::HashSet<String>,
    out: &mut Vec<LayerEntry<'a>>,
) {
    let Some(group) = groups.get(gid) else { return };
    if !visited_groups.insert(gid.to_owned()) {
        return;
    }
    if !group_matches_query(
        core,
        gid,
        groups,
        group_child_groups,
        group_child_items,
        item_children,
        query,
        &mut Default::default(),
    ) {
        return;
    }
    out.push(LayerEntry::Group { id: gid, group, indented: depth > 0 });
    let collapse_key = format!("group:{gid}");
    if query.is_empty() && core.layers_collapsed.contains(&collapse_key) {
        return;
    }
    #[derive(Clone, Copy)]
    enum Child<'b> {
        Grp(&'b str, f64),
        Itm(&'b BoardNode),
    }
    let mut children: Vec<Child<'a>> = Vec::new();
    if let Some(kids) = group_child_groups.get(gid) {
        for &cgid in kids {
            let z = group_max_z(cgid, group_child_groups, group_child_items, &mut Default::default());
            children.push(Child::Grp(cgid, z));
        }
    }
    if let Some(items) = group_child_items.get(gid) {
        for &item in items {
            children.push(Child::Itm(item));
        }
    }
    children.sort_by(|a, b| {
        let za = match a { Child::Grp(_, z) => *z, Child::Itm(n) => n.z };
        let zb = match b { Child::Grp(_, z) => *z, Child::Itm(n) => n.z };
        let ia = match a { Child::Grp(id, _) => *id, Child::Itm(n) => n.id.as_str() };
        let ib = match b { Child::Grp(id, _) => *id, Child::Itm(n) => n.id.as_str() };
        zb.total_cmp(&za).then(ia.cmp(ib))
    });
    for child in children {
        match child {
            Child::Grp(cgid, _) => emit_group_tree(
                core,
                cgid,
                depth + 1,
                groups,
                group_child_groups,
                group_child_items,
                item_children,
                query,
                visited_groups,
                visited_items,
                out,
            ),
            Child::Itm(item) => {
                emit_item_tree(core, item, depth + 1, item_children, query, visited_items, out);
            }
        }
    }
}

fn ordered_layers<'a>(
    core: &Core,
    board: &'a crate::doc::Board,
    items: &[&'a BoardNode],
    query: &str,
) -> Vec<LayerEntry<'a>> {
    let pages = ordered_pages(items);
    let groups = board.groups();
    let mut non_pages: Vec<&'a BoardNode> = items.iter().copied().filter(|n| n.kind != Kind::Page).collect();
    non_pages.sort_by(|a, b| b.z.total_cmp(&a.z).then(a.id.cmp(&b.id)));
    let item_map: std::collections::HashMap<&str, &BoardNode> =
        non_pages.iter().copied().map(|n| (n.id.as_str(), n)).collect();

    let mut item_children: std::collections::HashMap<&str, Vec<&'a BoardNode>> = std::collections::HashMap::new();
    let mut group_child_items: std::collections::HashMap<&str, Vec<&'a BoardNode>> = std::collections::HashMap::new();
    let mut root_items: Vec<&'a BoardNode> = Vec::new();
    for &item in &non_pages {
        if let Some(pid) = item.parent_id.as_deref()
            && pid != item.id
            && item_map.contains_key(pid)
        {
            item_children.entry(pid).or_default().push(item);
        } else if let Some(gid) = item.group.as_deref()
            && groups.contains_key(gid)
        {
            group_child_items.entry(gid).or_default().push(item);
        } else {
            root_items.push(item);
        }
    }
    let mut group_child_groups: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    let mut root_groups: Vec<&str> = Vec::new();
    for (gid, g) in groups {
        if let Some(parent) = g.parent.as_deref()
            && parent != gid
            && groups.contains_key(parent)
        {
            group_child_groups.entry(parent).or_default().push(gid.as_str());
        } else {
            root_groups.push(gid.as_str());
        }
    }

    let emit_scope = |core: &Core,
                      scope_root_groups: Vec<&'a str>,
                      scope_root_items: Vec<&'a BoardNode>,
                      base_depth: usize,
                      visited_groups: &mut std::collections::HashSet<String>,
                      visited_items: &mut std::collections::HashSet<String>,
                      out: &mut Vec<LayerEntry<'a>>| {
        #[derive(Clone, Copy)]
        enum Root<'b> {
            Grp(&'b str, f64),
            Itm(&'b BoardNode),
        }
        let mut roots: Vec<Root<'a>> = Vec::new();
        for gid in scope_root_groups {
            let z = group_max_z(gid, &group_child_groups, &group_child_items, &mut Default::default());
            roots.push(Root::Grp(gid, z));
        }
        for item in scope_root_items {
            roots.push(Root::Itm(item));
        }
        roots.sort_by(|a, b| {
            let za = match a { Root::Grp(_, z) => *z, Root::Itm(n) => n.z };
            let zb = match b { Root::Grp(_, z) => *z, Root::Itm(n) => n.z };
            let ia = match a { Root::Grp(id, _) => *id, Root::Itm(n) => n.id.as_str() };
            let ib = match b { Root::Grp(id, _) => *id, Root::Itm(n) => n.id.as_str() };
            zb.total_cmp(&za).then(ia.cmp(ib))
        });
        for r in roots {
            match r {
                Root::Grp(gid, _) => emit_group_tree(
                    core,
                    gid,
                    base_depth,
                    groups,
                    &group_child_groups,
                    &group_child_items,
                    &item_children,
                    query,
                    visited_groups,
                    visited_items,
                    out,
                ),
                Root::Itm(item) => {
                    emit_item_tree(core, item, base_depth, &item_children, query, visited_items, out);
                }
            }
        }
    };

    let mut out = Vec::with_capacity(items.len() + groups.len());
    let mut visited_groups = std::collections::HashSet::new();
    let mut visited_items = std::collections::HashSet::new();

    if pages.is_empty() {
        emit_scope(
            core,
            root_groups,
            root_items,
            0,
            &mut visited_groups,
            &mut visited_items,
            &mut out,
        );
        return out;
    }

    let mut claimed_items = std::collections::BTreeSet::new();
    let mut claimed_groups = std::collections::BTreeSet::new();
    for page in &pages {
        let mut page_root_items = Vec::new();
        let mut page_root_groups = Vec::new();
        let mut page_group_set = std::collections::BTreeSet::new();
        for &item in &non_pages {
            let root = root_ancestor_item(&item_map, item);
            if !claimed_items.contains(&item.id) && inside_page(page, root) {
                claimed_items.insert(item.id.clone());
                if root.id == item.id {
                    if let Some(gid) = item.group.as_deref()
                        && groups.contains_key(gid)
                    {
                        let out_gid = board.outermost_group(gid);
                        if !claimed_groups.contains(out_gid) && page_group_set.insert(out_gid) {
                            page_root_groups.push(out_gid);
                        }
                    } else {
                        page_root_items.push(item);
                    }
                }
            }
        }
        for &gid in &page_root_groups {
            claimed_groups.insert(gid);
        }
        let mut body = Vec::new();
        emit_scope(
            core,
            page_root_groups,
            page_root_items,
            1,
            &mut visited_groups,
            &mut visited_items,
            &mut body,
        );
        if !query.is_empty() {
            if !body.is_empty() {
                out.push(LayerEntry::Item { item: page, indented: false, has_children: true });
                out.extend(body);
            }
        } else {
            out.push(LayerEntry::Item { item: page, indented: false, has_children: true });
            if !core.layers_collapsed.contains(&page.id) {
                out.extend(body);
            }
        }
    }

    let rem_groups: Vec<&str> = root_groups
        .into_iter()
        .filter(|gid| !claimed_groups.contains(gid))
        .collect();
    let rem_items: Vec<&BoardNode> = root_items
        .into_iter()
        .filter(|n| !claimed_items.contains(&n.id))
        .collect();
    emit_scope(
        core,
        rem_groups,
        rem_items,
        0,
        &mut visited_groups,
        &mut visited_items,
        &mut out,
    );
    out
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

fn item_info_tooltip(core: &Core, item: &BoardNode) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(src) = core.source_name(item) {
        parts.push(src.to_owned());
    } else if let Some(url) = item.url.as_deref() {
        parts.push(url.to_owned());
    }
    if let Some(asset) = item.asset.as_deref().and_then(|h| core.library.assets.get(h))
        && asset.width > 0.0
        && asset.height > 0.0
    {
        parts.push(format!("{}×{} px", asset.width.round() as i64, asset.height.round() as i64));
    } else if matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed)
        && item.width > 0.0
        && item.height > 0.0
    {
        parts.push(format!("{}×{}", item.width.round() as i64, item.height.round() as i64));
    }
    if parts.is_empty() { None } else { Some(parts.join(" · ")) }
}

fn layer_row(core: &Core, item: &BoardNode, indented: bool, has_children: bool, read_only: bool) -> Node {
    let label = display_name(core, item);
    let selected = core.selection.contains(&item.id);
    let hierarchy_sel = is_hierarchy_selected(core, &item.id);
    let edit_locked = item.locked && !hierarchy_sel;
    let renaming = core.setting_drafts.get(RENAME_KEY).map(String::as_str) == Some(item.id.as_str());
    let row_id = if indented {
        format!("layers:row:indent:{}", item.id)
    } else {
        format!("layers:row:{}", item.id)
    };
    let mut children = Vec::with_capacity(8);
    if has_children {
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
                disabled: edit_locked || read_only,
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
    if let Some(status) = crate::linked_images::display::hierarchy_status(core, item) {
        let tone = match crate::linked_images::storage_of(core, item) {
            crate::linked_images::ItemStorage::Linked(
                crate::linked_images::LinkStatus::Missing | crate::linked_images::LinkStatus::Changed,
            ) => Tone::Error,
            _ => Tone::Muted,
        };
        children.push(Node::leaf(
            format!("layers:status:image:{}", item.id),
            Widget::Text { text: status, tone },
        ));
    }
    if item.parent_id.is_some()
        || item.url.is_some()
        || item.start_binding.is_some()
        || item.end_binding.is_some()
    {
        let tip = if let Some(pid) = item.parent_id.as_deref()
            && let Some(parent) = core.board.as_ref().and_then(|b| b.get(pid))
        {
            trf("Parented to {name}", &[("name", &display_name(core, parent))])
        } else if let Some(url) = item.url.as_deref() {
            url.to_owned()
        } else {
            tr("Linked").into_owned()
        };
        children.push(Node::leaf(
            format!("layers:status:linked:{}", item.id),
            Widget::IconButton {
                icon: "attach-link.svg".into(),
                tooltip: tip,
                selected: false,
                disabled: false,
            },
        ));
    }
    if let Some(thread) = super::comments::effective_thread(core, &item.id)
        && !thread.entries.is_empty()
    {
        let preview_src = thread
            .entries
            .iter()
            .find(|e| !e.resolved)
            .unwrap_or(&thread.entries[0])
            .text
            .trim();
        let preview: String = if preview_src.is_empty() {
            item.comment.trim().chars().take(80).collect()
        } else {
            preview_src.chars().take(80).collect()
        };
        children.push(Node::leaf(
            format!("layers:status:comment:{}", item.id),
            Widget::IconButton {
                icon: "comment.svg".into(),
                tooltip: preview,
                selected: false,
                disabled: false,
            },
        ));
    }
    if let Some(info) = item_info_tooltip(core, item) {
        children.push(Node::leaf(
            format!("layers:info:{}", item.id),
            Widget::IconButton {
                icon: "info-circle.svg".into(),
                tooltip: info,
                selected: false,
                disabled: false,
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
            disabled: edit_locked || read_only,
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
            disabled: edit_locked || read_only,
        },
    ));
    Node::with(row_id, Widget::Row { gap: theme::SPACE_2 }, children)
}

fn group_row(core: &Core, gid: &str, group: &ref_editor::Group, indented: bool, read_only: bool) -> Node {
    let label = group_display_name(group);
    let key = format!("group:{gid}");
    let collapsed = core.layers_collapsed.contains(&key);
    let selected = selected_group_id(core) == Some(gid);
    let renaming = core.setting_drafts.get(RENAME_KEY).map(String::as_str) == Some(key.as_str());
    let row_id = if indented {
        format!("layers:row:indent:{key}")
    } else {
        format!("layers:row:{key}")
    };
    let mut children = vec![Node::leaf(
        format!("layers:toggle:{key}"),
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
    )];
    if renaming {
        children.push(Node::leaf(
            format!("layers:rename:{key}"),
            Widget::Field {
                label: String::new(),
                value: group.name.clone(),
                placeholder: tr("Group").into_owned(),
                max_len: 120,
                error: String::new(),
                disabled: read_only,
            },
        ));
    } else {
        children.push(Node::leaf(
            format!("layers:item:{key}"),
            Widget::Button {
                label: label.clone(),
                icon: Some("group.svg".into()),
                shortcut: None,
                selected,
                disabled: false,
                danger: false,
                swatch: group.fill.clone(),
            },
        ));
    }
    children.push(Node::leaf(
        format!("layers:rename-btn:{key}"),
        Widget::IconButton {
            icon: "tool-draw.svg".into(),
            tooltip: trf("Rename {name}", &[("name", &label)]),
            selected: renaming,
            disabled: read_only,
        },
    ));
    children.push(Node::leaf(
        format!("layers:lock:{key}"),
        Widget::IconButton {
            icon: if group.locked { "lock.svg" } else { "unlock.svg" }.into(),
            tooltip: if group.locked {
                tr("Unlock group").into_owned()
            } else {
                tr("Lock group").into_owned()
            },
            selected: group.locked,
            disabled: read_only,
        },
    ));
    children.push(Node::leaf(
        format!("layers:delete:{key}"),
        Widget::IconButton {
            icon: "trash.svg".into(),
            tooltip: trf("Delete {name}", &[("name", &label)]),
            selected: false,
            disabled: read_only,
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
        let ordered = ordered_layers(core, board, &items, &query);
        for entry in &ordered {
            match entry {
                LayerEntry::Item { item, indented, has_children } => {
                    list_rows.push(layer_row(core, item, *indented, *has_children, read_only));
                }
                LayerEntry::Group { id, group, indented } => {
                    list_rows.push(group_row(core, id, group, *indented, read_only));
                }
            }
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
    if let Some(target_id) = id.strip_prefix("layers:toggle:")
        && matches!(value, Value::Click)
    {
        if !core.layers_collapsed.remove(target_id) {
            core.layers_collapsed.insert(target_id.into());
        }
        crate::library::save_layers_collapsed(core);
        return vec![Effect::View];
    }
    if let Some(gid) = id.strip_prefix("layers:item:group:") {
        if matches!(value, Value::DoubleClick) {
            if sync::read_only(core) {
                return Vec::new();
            }
            let key = format!("group:{gid}");
            set_selected_group(core, gid);
            core.setting_drafts.insert(RENAME_KEY.into(), key.clone());
            return vec![Effect::FocusUi(Some(format!("layers:rename:{key}"))), Effect::View];
        }
        if matches!(value, Value::Click) {
            let Some(board) = core.board.as_ref() else { return Vec::new() };
            let members: Vec<String> = board
                .items()
                .into_iter()
                .filter(|item| item_in_group_subtree(board, item, gid))
                .map(|item| item.id.clone())
                .collect();
            core.selection = members;
            set_selected_group(core, gid);
            mark_hierarchy_selected(core);
            return vec![Effect::Selection, Effect::View];
        }
    }
    if let Some(item_id) = id.strip_prefix("layers:item:") {
        if matches!(value, Value::DoubleClick) {
            core.setting_drafts.remove(SELECTED_GROUP_KEY);
            core.selection = vec![item_id.into()];
            mark_hierarchy_selected(core);
            let mut effects = vec![Effect::Selection];
            effects.extend(modes::fit(core, true));
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            return effects;
        }
        if matches!(value, Value::Click) {
            core.setting_drafts.remove(SELECTED_GROUP_KEY);
            core.selection = vec![item_id.into()];
            mark_hierarchy_selected(core);
            return vec![Effect::Selection, Effect::View];
        }
    }
    if let Some(target_id) = id
        .strip_prefix("layers:row:indent:")
        .or_else(|| id.strip_prefix("layers:row:"))
        && matches!(value, Value::DoubleClick)
    {
        if sync::read_only(core) {
            return Vec::new();
        }
        if let Some(gid) = target_id.strip_prefix("group:") {
            set_selected_group(core, gid);
            core.setting_drafts.insert(RENAME_KEY.into(), target_id.into());
            return vec![Effect::FocusUi(Some(format!("layers:rename:{target_id}"))), Effect::View];
        }
        if let Some(item) = core.board.as_ref().and_then(|b| b.get(target_id))
            && (!item.locked || is_hierarchy_selected(core, target_id))
        {
            core.setting_drafts.insert(RENAME_KEY.into(), target_id.into());
            return vec![Effect::FocusUi(Some(format!("layers:rename:{target_id}"))), Effect::View];
        }
        return Vec::new();
    }
    if let Some(item_id) = id.strip_prefix("layers:focus:")
        && matches!(value, Value::Click)
    {
        core.setting_drafts.remove(SELECTED_GROUP_KEY);
        core.selection = vec![item_id.into()];
        mark_hierarchy_selected(core);
        let mut effects = vec![Effect::Selection];
        effects.extend(modes::fit(core, true));
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if let Some(item_id) = id.strip_prefix("layers:status:linked:")
        && matches!(value, Value::Click)
    {
        if let Some(pid) = core
            .board
            .as_ref()
            .and_then(|b| b.get(item_id))
            .and_then(|n| n.parent_id.clone())
        {
            core.setting_drafts.remove(SELECTED_GROUP_KEY);
            core.selection = vec![pid];
            mark_hierarchy_selected(core);
            return vec![Effect::Selection, Effect::View];
        }
        return Vec::new();
    }
    if let Some(item_id) = id.strip_prefix("layers:status:comment:")
        && matches!(value, Value::Click)
    {
        core.setting_drafts.remove(SELECTED_GROUP_KEY);
        core.selection = vec![item_id.into()];
        mark_hierarchy_selected(core);
        core.dialog = Some(Panel::Comments);
        return vec![Effect::Selection, Effect::View];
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
    if let Some(gid) = id.strip_prefix("layers:rename:group:")
        && let Value::Text(name) = value
    {
        core.setting_drafts.remove(RENAME_KEY);
        if sync::read_only(core) {
            return Vec::new();
        }
        let Some(mut group) = core.board.as_ref().and_then(|b| b.groups().get(gid).cloned()) else {
            return Vec::new();
        };
        group.name = name;
        let mut effects = core.commit_board(Command::PutGroups {
            groups: std::collections::BTreeMap::from([(gid.to_owned(), group)]),
        });
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if let Some(rest) = id.strip_prefix("layers:rename:")
        && let Value::Text(name) = value
    {
        core.setting_drafts.remove(RENAME_KEY);
        let allow_locked = is_hierarchy_selected(core, rest);
        return put(core, rest, allow_locked, |n| {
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
    if let Some(gid) = id.strip_prefix("layers:lock:group:") {
        if sync::read_only(core) {
            return Vec::new();
        }
        let Some(mut group) = core.board.as_ref().and_then(|b| b.groups().get(gid).cloned()) else {
            return Vec::new();
        };
        let next = match value {
            Value::Bool(v) => Some(v),
            Value::Click => Some(!group.locked),
            _ => None,
        };
        if let Some(v) = next {
            group.locked = v;
            let mut effects = core.commit_board(Command::PutGroups {
                groups: std::collections::BTreeMap::from([(gid.to_owned(), group)]),
            });
            if !effects.contains(&Effect::View) {
                effects.push(Effect::View);
            }
            return effects;
        }
        return Vec::new();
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
        let allow_locked = is_hierarchy_selected(core, item_id);
        return put(core, item_id, allow_locked, |n| {
            let mut x = n.clone();
            x.z = z;
            x
        });
    }
    if let Some(rest) = id.strip_prefix("layers:reparent:")
        && matches!(value, Value::Click)
    {
        let Some((src_id, dst_id)) = rest.split_once(':') else { return Vec::new() };
        return reparent_onto(core, src_id, dst_id);
    }
    if let Some(rest) = id.strip_prefix("layers:reorder:")
        && matches!(value, Value::Click)
    {
        let Some((src_id, dst_id)) = rest.split_once(':') else { return Vec::new() };
        return reorder_onto(core, src_id, dst_id);
    }
    if let Some(rest) = id.strip_prefix("layers:nudge:")
        && matches!(value, Value::Click)
    {
        let Some((dx_s, dy_s)) = rest.split_once(':') else { return Vec::new() };
        if let (Ok(dx), Ok(dy)) = (dx_s.parse::<i8>(), dy_s.parse::<i8>()) {
            return nudge_hierarchy_selected(core, dx, dy);
        }
        return Vec::new();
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
    if let Some(gid) = id.strip_prefix("layers:delete:group:")
        && matches!(value, Value::Click)
    {
        return delete_group(core, gid);
    }
    if let Some(item_id) = id.strip_prefix("layers:delete:")
        && matches!(value, Value::Click)
    {
        return delete_item(core, item_id);
    }
    if id == "layers:delete" && matches!(value, Value::Click) {
        if let Some(gid) = selected_group_id(core).map(str::to_owned) {
            return delete_group(core, &gid);
        }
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

fn group_is_descendant(board: &crate::doc::Board, candidate: &str, ancestor: &str) -> bool {
    let mut cur = Some(candidate);
    let mut seen = std::collections::HashSet::new();
    while let Some(gid) = cur {
        if gid == ancestor {
            return true;
        }
        if !seen.insert(gid) {
            break;
        }
        cur = board.groups().get(gid).and_then(|g| g.parent.as_deref());
    }
    false
}

fn item_in_group_subtree(board: &crate::doc::Board, item: &BoardNode, target_gid: &str) -> bool {
    let Some(mut cur) = item.group.as_deref() else { return false };
    let mut seen = std::collections::HashSet::new();
    while seen.insert(cur) {
        if cur == target_gid {
            return true;
        }
        let Some(next) = board.groups().get(cur).and_then(|g| g.parent.as_deref()) else {
            break;
        };
        cur = next;
    }
    false
}

fn reparent_onto(core: &mut Core, src_id: &str, dst_id: &str) -> Vec<Effect> {
    if sync::read_only(core) || src_id == dst_id {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    if let Some(src_gid) = src_id.strip_prefix("group:") {
        let Some(mut group) = board.groups().get(src_gid).cloned() else { return Vec::new() };
        let next_parent = if dst_id.is_empty() || dst_id == "root" {
            None
        } else if let Some(dst_gid) = dst_id.strip_prefix("group:") {
            if board.groups().get(dst_gid).is_none() || group_is_descendant(board, dst_gid, src_gid) {
                return Vec::new();
            }
            Some(dst_gid.to_owned())
        } else {
            return Vec::new();
        };
        if group.parent == next_parent {
            return Vec::new();
        }
        group.parent = next_parent;
        return core.commit_board(Command::PutGroups {
            groups: std::collections::BTreeMap::from([(src_gid.to_owned(), group)]),
        });
    }
    let Some(src) = board.get(src_id) else { return Vec::new() };
    if src.locked && !is_hierarchy_selected(core, src_id) {
        return Vec::new();
    }
    let mut next = src.clone();
    if dst_id.is_empty() || dst_id == "root" {
        if next.parent_id.is_none() && next.group.is_none() {
            return Vec::new();
        }
        next.parent_id = None;
        next.group = None;
    } else if let Some(dst_gid) = dst_id.strip_prefix("group:") {
        if board.groups().get(dst_gid).is_none() {
            return Vec::new();
        }
        next.group = Some(dst_gid.to_owned());
        next.parent_id = None;
    } else {
        if board.get(dst_id).is_none() || crate::doc::is_item_descendant(board, dst_id, src_id) {
            return Vec::new();
        }
        next.parent_id = Some(dst_id.to_owned());
        next.group = board.get(dst_id).and_then(|d| d.group.clone());
    }
    core.commit_board(Command::Put { items: vec![next] })
}

fn reorder_onto(core: &mut Core, src_id: &str, dst_id: &str) -> Vec<Effect> {
    if sync::read_only(core) || src_id == dst_id {
        return Vec::new();
    }
    if src_id.starts_with("group:") || dst_id.starts_with("group:") {
        return reparent_onto(core, src_id, dst_id);
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let (Some(src), Some(dst)) = (board.get(src_id), board.get(dst_id)) else { return Vec::new() };
    if src.locked && !is_hierarchy_selected(core, src_id) {
        return Vec::new();
    }
    if src.kind == Kind::Page && dst.kind == Kind::Page {
        return swap_pages(core, src_id, dst_id);
    }
    if let Some(pid) = dst.parent_id.as_deref()
        && crate::doc::is_item_descendant(board, pid, src_id)
    {
        return Vec::new();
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
    let mut next = src.clone();
    next.z = target_z;
    next.parent_id = dst.parent_id.clone();
    next.group = dst.group.clone();
    core.commit_board(Command::Put { items: vec![next] })
}

/// Move hierarchy-selected items (including locked or hidden items selected via Layers, `#90`).
pub fn nudge_hierarchy_selected(core: &mut Core, dx: i8, dy: i8) -> Vec<Effect> {
    if !core.caps.edit || sync::read_only(core) {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let mut items = Vec::new();
    for id in &core.selection {
        let Some(item) = board.get(id) else { continue };
        if item.locked && !is_hierarchy_selected(core, id) {
            continue;
        }
        let mut next = item.clone();
        next.x += f64::from(dx);
        next.y += f64::from(dy);
        items.push(next);
    }
    if items.is_empty() {
        return Vec::new();
    }
    core.commit_board(Command::Put { items })
}

fn delete_group(core: &mut Core, gid: &str) -> Vec<Effect> {
    if sync::read_only(core) {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let member_ids: Vec<String> = board
        .items()
        .into_iter()
        .filter(|n| !n.locked && item_in_group_subtree(board, n, gid))
        .map(|n| n.id.clone())
        .collect();
    core.setting_drafts.remove(RENAME_KEY);
    core.setting_drafts.remove(SELECTED_GROUP_KEY);
    if member_ids.is_empty() {
        return core.commit_board(Command::DeleteGroups { ids: vec![gid.to_owned()] });
    }
    let Some(cmd) = crate::ops::delete(board, &member_ids) else {
        return Vec::new();
    };
    core.commit_board(cmd)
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
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let command = if board.get(id).is_some_and(|n| n.locked && is_hierarchy_selected(core, id)) {
        Command::Delete { ids: vec![id.to_owned()] }
    } else {
        let Some(cmd) = crate::ops::delete(board, &[id.to_owned()]) else {
            return Vec::new();
        };
        cmd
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

    #[test]
    fn hierarchy_tree_reparent_cycle_guard_status_icons_f2_rename_and_locked_move() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut img = crate::tool::place(Tool::Rectangle, [100., 100.], 1., 0).unwrap();
        img.id = "img".into();
        img.kind = Kind::Image;
        img.width = 200.;
        img.height = 100.;
        img.z = 5.;
        img.asset = Some("a".repeat(64));
        img.comment = "Check rim light".into();
        let mut note = crate::tool::place(Tool::Note, [120., 120.], 1., 0).unwrap();
        note.id = "note".into();
        note.z = 1.;
        note.parent_id = Some("img".into());
        note.locked = true;
        let mut solo = crate::tool::place(Tool::Rectangle, [400., 100.], 1., 0).unwrap();
        solo.id = "solo".into();
        solo.z = 2.;
        solo.group = Some("g1".into());
        let mut board = Board::from_items("Tree", vec![img, note, solo], 1).unwrap();
        board
            .commit(Command::PutGroups {
                groups: std::collections::BTreeMap::from([(
                    "g1".into(),
                    ref_editor::Group { name: "Refs".into(), locked: true, ..Default::default() },
                )]),
            })
            .unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.library.assets.insert(
            "a".repeat(64),
            crate::library::Asset {
                id: "a".repeat(64),
                name: "hero_ref.png".into(),
                mime: "image/png".into(),
                size: 512,
                width: 1920.,
                height: 1080.,
                duration: None,
                poster: None,
                storage: "local".into(),
                dhash: None,
                animated: false,
            },
        );
        core.dialog = Some(Panel::Layers);

        // Tree renders group row, parent item, and indented child rows with status icons and info tooltip.
        let tree = core.panel(Panel::Layers).unwrap();
        let row_ids: Vec<&str> = tree
            .find("layers:list")
            .unwrap()
            .children
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(
            row_ids,
            vec![
                "layers:row:img",
                "layers:row:indent:note",
                "layers:row:group:g1",
                "layers:row:indent:solo",
            ]
        );
        assert!(tree.find("layers:status:linked:note").is_some());
        assert!(tree.find("layers:status:comment:img").is_some());
        assert!(matches!(
            &tree.find("layers:lock:note").unwrap().widget,
            Widget::IconButton { icon, selected: true, .. } if icon == "lock.svg"
        ));
        assert!(matches!(
            &tree.find("layers:lock:img").unwrap().widget,
            Widget::IconButton { icon, selected: false, .. } if icon == "unlock.svg"
        ));
        let Widget::IconButton { tooltip, .. } = &tree.find("layers:info:img").unwrap().widget else {
            panic!("expected info icon");
        };
        assert!(tooltip.contains("hero_ref.png") && tooltip.contains("1920×1080 px"));

        // Drag-and-drop / reparent cycle prevention: parenting `img` under its child `note` is ignored.
        core.dispatch(Event::Ui(Panel::Layers, "layers:reparent:img:note".into(), Value::Click), &Default::default());
        assert_eq!(core.board().unwrap().get("img").unwrap().parent_id, None);

        // Reparenting `solo` out of `g1` to root triggers empty-group GC on `g1`.
        core.dispatch(Event::Ui(Panel::Layers, "layers:reparent:solo:root".into(), Value::Click), &Default::default());
        assert_eq!(core.board().unwrap().get("solo").unwrap().group, None);
        assert!(!core.board().unwrap().groups().contains_key("g1"));

        // Selecting locked `note` in hierarchy allows F2 rename and hierarchy move (`#89`, `#90`).
        core.dispatch(Event::Ui(Panel::Layers, "layers:item:note".into(), Value::Click), &Default::default());
        let st = core.ui_state(false, false);
        let fx = core.dispatch(Event::Run(crate::action::Action::RenameSelection), &st);
        assert!(fx.contains(&Effect::FocusUi(Some("layers:rename:note".into()))));
        core.dispatch(Event::Ui(Panel::Layers, "layers:rename:note".into(), Value::Text("Caption".into())), &Default::default());
        assert_eq!(core.board().unwrap().get("note").unwrap().name, "Caption");

        let before_x = core.board().unwrap().get("note").unwrap().x;
        core.dispatch(Event::Ui(Panel::Layers, "layers:nudge:25:0".into(), Value::Click), &Default::default());
        assert_eq!(core.board().unwrap().get("note").unwrap().x, before_x + 25.0);
    }

    #[test]
    fn linked_image_status_uses_error_tone_for_missing_and_stays_separate_from_url_link() {
        let (mut core, _, _) = crate::library::tests::setup();
        core.caps.media_bytes = true;
        core.caps.folder_picker = true;
        crate::library::tests::successful(crate::library::create(&mut core, "LayersLink", ""));
        core.settings.set(crate::linked_images::SETTING_KEY, crate::settings::Value::Text("link".into())).unwrap();

        let dir = std::env::temp_dir().join(format!("miref-layers-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([5, 60, 120, 255]));
        let mut cur = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cur, image::ImageFormat::Png).unwrap();
        let src_path = dir.join("ref.png");
        std::fs::write(&src_path, cur.into_inner()).unwrap();

        let job = crate::linked_images::import::start_import(
            &mut core,
            vec![crate::linked_images::ImportInput { index: 0, path: src_path.clone(), name: "ref.png".into() }],
            None,
        ).unwrap().into_iter().find_map(|e| match e { Effect::ImportLinkedImages(j) => Some(j), _ => None }).unwrap();
        let done = crate::linked_images::import::prepare_links_job(&job, || false, || ()).unwrap();
        crate::library::tests::successful(crate::linked_images::on_event_imported(&mut core, done));

        let id = core.selection()[0].clone();
        let mut node = core.board().unwrap().get(&id).unwrap().clone();
        node.url = Some("https://example.com".into());
        crate::library::tests::successful(core.commit_board(Command::Put { items: vec![node] }));

        core.dialog = Some(Panel::Layers);
        let tree = core.panel(Panel::Layers).unwrap();
        assert!(tree.find(&format!("layers:status:linked:{id}")).is_some(), "URL link stays separate");
        assert!(matches!(
            &tree.find(&format!("layers:status:image:{id}")).unwrap().widget,
            Widget::Text { text, tone: Tone::Muted } if text == "On disk"
        ));

        std::fs::remove_file(&src_path).unwrap();
        let check = crate::linked_images::check_effects(&mut core).into_iter().find_map(|e| match e {
            Effect::CheckLinkedImages(j) => Some(j),
            _ => None,
        }).unwrap();
        crate::linked_images::on_event_checked(&mut core, crate::linked_images::run_check(&check));
        let tree = core.panel(Panel::Layers).unwrap();
        assert!(matches!(
            &tree.find(&format!("layers:status:image:{id}")).unwrap().widget,
            Widget::Text { text, tone: Tone::Error } if text == "File missing"
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
