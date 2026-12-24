//! Board commands built from selection and item edits.
use crate::doc::Board;
use crate::edit::{self, Edit};
use base64::{Engine, engine::general_purpose::STANDARD};
use ref_editor::{Command, Group, Kind, Node};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Prefix of the MiRef items payload: the private clipboard flavour's value, and (for clipboard
/// contents written before that flavour existed) the plain text other apps used to paste as JSON.
pub const CLIPBOARD_ITEMS_PREFIX: &str = "miref-items:v2:";

/// Cross-board copy: selection snapshots and zoom-ratio placement for the target board.
pub mod transfer;

pub(crate) fn fresh_id(board: &mut Board) -> String {
    loop {
        let id = board.new_id();
        if board.get(&id).is_none()
            && !board.groups().contains_key(&id)
            && !board.items().iter().any(|n| n.group.as_ref() == Some(&id))
        {
            return id;
        }
    }
}

fn selected(board: &Board, ids: &[String]) -> Vec<Node> {
    ids.iter().filter_map(|id| board.get(id).cloned()).collect()
}

/// Duplicate unlocked selected items and return the Put command.
///
/// Connectors are duplicated only when both bound endpoints are included in the duplicated set;
/// duplicating only one end drops the connector.
pub fn duplicate(board: &mut Board, ids: &[String], zoom: f64) -> Option<Command> {
    duplicate_with(board, ids, zoom, |_, _, _| {})
}

fn duplicate_with(
    board: &mut Board, ids: &[String], zoom: f64,
    mut copy_link: impl FnMut(&mut Board, &Node, &mut Node),
) -> Option<Command> {
    let unlocked: Vec<Node> = selected(board, ids).into_iter().filter(|item| !item.locked).collect();
    if unlocked.is_empty() {
        return None;
    }
    let id_map: BTreeMap<String, String> = unlocked
        .iter()
        .filter(|item| item.kind != Kind::Connector)
        .map(|item| (item.id.clone(), fresh_id(board)))
        .collect();
    let mut copies = Vec::new();
    for item in &unlocked {
        if item.kind == Kind::Connector {
            let (Some(start), Some(end)) = (
                item.start_binding.as_ref().and_then(|id| id_map.get(id)),
                item.end_binding.as_ref().and_then(|id| id_map.get(id)),
            ) else {
                continue;
            };
            let mut copy = edit::duplicate_item(item, zoom);
            copy.id = fresh_id(board);
            copy.start_binding = Some(start.clone());
            copy.end_binding = Some(end.clone());
            if let Some(parent) = item.parent_id.as_ref().and_then(|id| id_map.get(id)) {
                copy.parent_id = Some(parent.clone());
            }
            copies.push(copy);
        } else {
            let mut copy = edit::duplicate_item(item, zoom);
            copy.id = id_map[&item.id].clone();
            copy_link(board, item, &mut copy);
            if let Some(group) = crate::attach::remap_group(item.group.as_deref(), &id_map) {
                copy.group = group;
            }
            // A duplicated parent takes its duplicated children along; a lone child stays under its parent.
            if let Some(parent) = item.parent_id.as_ref().and_then(|id| id_map.get(id)) {
                copy.parent_id = Some(parent.clone());
            }
            copies.push(copy);
        }
    }
    if copies.is_empty() {
        return None;
    }
    let by_id: BTreeMap<String, Node> = copies
        .iter()
        .filter(|item| item.kind != Kind::Connector)
        .map(|item| (item.id.clone(), item.clone()))
        .collect();
    let gap = crate::markup::connector_gap(zoom);
    for copy in &mut copies {
        if copy.kind == Kind::Connector {
            let from = copy.start_binding.as_deref().and_then(|id| by_id.get(id));
            let to = copy.end_binding.as_deref().and_then(|id| by_id.get(id));
            *copy = crate::markup::resolve_connector_node(copy, from, to, gap);
        }
    }
    Some(Command::Put { items: copies })
}

/// Duplicate local link authority along with the item, under a fresh binding.
pub(crate) fn duplicate_selection(core: &mut crate::Core) -> anyhow::Result<Option<Command>> {
    let Some(board) = &core.board else { return Ok(None) };
    let board_id = core.board_id.clone().unwrap_or_default();
    let entries: BTreeMap<_, _> = core.selection.iter().filter_map(|id| {
        let node = board.get(id)?;
        core.linked_entry_for(&board_id, node).map(|entry| (id.clone(), entry))
    }).collect();
    let mut file = core.linked.file.clone();
    let mut copied_bindings = Vec::new();
    let mut changed = false;
    let command = duplicate_with(core.board.as_mut().unwrap(), &core.selection, core.camera.zoom, |board, source, copy| {
        let Some(entry) = entries.get(&source.id) else { return };
        let Some(src_binding) = source.linked_image.as_ref().map(|link| link.binding.clone()) else { return };
        let Some(link) = &mut copy.linked_image else { return };
        let binding = loop {
            let candidate = board.new_id();
            if !file.links.contains_key(&candidate) { break candidate }
        };
        let mut entry = entry.clone();
        entry.item = copy.id.clone();
        file.links.insert(binding.clone(), entry);
        copied_bindings.push((src_binding, binding.clone()));
        link.binding = binding;
        changed = true;
    });
    if changed {
        crate::library::with_existing_board_claim(core, &board_id, |core| {
            crate::linked_images::write_links(core.store.as_ref(), &board_id, &file)
        })?;
        core.linked.file = file;
        for (src_binding, dst_binding) in copied_bindings {
            if let Some(status) = core.linked.status.get(&src_binding).copied() {
                core.linked.status.insert(dst_binding.clone(), status);
            }
            if let Some(stat) = core.linked.verified.get(&src_binding).copied() {
                core.linked.verified.insert(dst_binding, stat);
            }
        }
        core.linked.rebuild_paths();
    }
    Ok(command)
}

/// Move selected items above all other items while preserving their relative order.
pub fn bring_to_front(board: &Board, ids: &[String]) -> Option<Command> {
    let mut items = selected(board, ids).into_iter().filter(|item| !item.locked).collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    let max_z = board.items().iter().map(|item| item.z).max_by(f64::total_cmp).unwrap_or(0.);
    let step = 1.;
    items.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
    for (index, item) in items.iter_mut().enumerate() {
        item.z = max_z + step * (index as f64 + 1.);
    }
    Some(Command::Put { items })
}

/// Move selected items below all other items while preserving their relative order.
pub fn send_to_back(board: &Board, ids: &[String]) -> Option<Command> {
    let mut items = selected(board, ids).into_iter().filter(|item| !item.locked).collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    let min_z = board.items().iter().map(|item| item.z).min_by(f64::total_cmp).unwrap_or(0.);
    items.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
    let count = items.len();
    for (index, item) in items.iter_mut().enumerate() {
        item.z = min_z - (count - index) as f64;
    }
    Some(Command::Put { items })
}

/// Delete selected unlocked items along with every connector bound to them, in one command/undo step.
pub fn delete(board: &Board, ids: &[String]) -> Option<Command> {
    let mut deleted: Vec<String> = selected(board, ids)
        .into_iter()
        .filter(|item| !item.locked)
        .map(|item| item.id)
        .collect();
    if deleted.is_empty() {
        return None;
    }
    let deleted_set: HashSet<String> = deleted.iter().cloned().collect();
    for item in board.items() {
        if item.kind == Kind::Connector
            && !deleted_set.contains(&item.id)
            && (item.start_binding.as_deref().is_some_and(|b| deleted_set.contains(b))
                || item.end_binding.as_deref().is_some_and(|b| deleted_set.contains(b)))
        {
            deleted.push(item.id.clone());
        }
    }
    Some(Command::Delete { ids: deleted })
}

/// What the eraser removes, as one exact delete (one undo step).
///
/// Re-reads the committed board: a path that is gone, locked, hidden, no longer a path, or bound by a
/// locked connector is skipped. Unlocked connectors bound to an erased path go in the same step so no
/// binding dangles. Nothing else is added: no group expansion, so an attached stroke leaves its image.
pub fn erase(board: &Board, ids: &[String]) -> Option<Command> {
    let connectors: Vec<&Node> = board
        .items()
        .into_iter()
        .filter_map(|item| board.committed(&item.id))
        .filter(|item| item.kind == Kind::Connector)
        .collect();
    let pinned = crate::select::locked_connector_bindings(connectors.iter().copied());
    let mut deleted: Vec<String> = Vec::new();
    for id in ids {
        let Some(item) = board.committed(id) else { continue };
        if item.kind == Kind::Path && !item.locked && !item.hidden && !pinned.contains(id.as_str()) && !deleted.contains(id) {
            deleted.push(id.clone());
        }
    }
    if deleted.is_empty() {
        return None;
    }
    let erased: HashSet<String> = deleted.iter().cloned().collect();
    for connector in connectors {
        if !connector.locked
            && (connector.start_binding.as_deref().is_some_and(|b| erased.contains(b))
                || connector.end_binding.as_deref().is_some_and(|b| erased.contains(b)))
        {
            deleted.push(connector.id.clone());
        }
    }
    Some(Command::Delete { ids: deleted })
}

/// Toggle lock for all selected items, unlocking all when every item is locked.
pub fn toggle_lock(board: &Board, ids: &[String]) -> Option<Command> {
    let mut items = selected(board, ids);
    if items.is_empty() {
        return None;
    }
    let lock = !items.iter().all(|item| item.locked);
    for item in &mut items {
        item.locked = lock;
    }
    Some(Command::Put { items })
}

/// Toggle grayscale on/off uniformly for selected unlocked media items.
pub fn toggle_grayscale(board: &Board, ids: &[String]) -> Option<Command> {
    let mut items = selected(board, ids)
        .into_iter()
        .filter(|item| {
            !item.locked && matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video)
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    let next = !items.iter().all(|item| item.grayscale);
    for item in &mut items {
        item.grayscale = next;
    }
    Some(Command::Put { items })
}

/// Rotate selected unlocked images/GIFs by `delta` degrees in one undo step.
pub fn rotate_images(board: &Board, ids: &[String], delta: f64) -> Option<Command> {
    let mut items: Vec<_> = selected(board, ids)
        .into_iter()
        .filter(|item| !item.locked && crate::transform::is_image(item))
        .map(|item| crate::transform::rotate_step(&item, delta))
        .collect();
    if items.is_empty() {
        return None;
    }
    crate::doc::append_descendant_transforms(board, &mut items);
    Some(Command::Put { items })
}

/// Reset rotation to zero for selected unlocked images/GIFs in one undo step.
pub fn reset_rotation(board: &Board, ids: &[String]) -> Option<Command> {
    let mut items: Vec<_> = selected(board, ids)
        .into_iter()
        .filter(|item| !item.locked && crate::transform::is_image(item) && item.rotation != 0.0)
        .map(|item| crate::transform::reset_rotation(&item))
        .collect();
    if items.is_empty() {
        return None;
    }
    crate::doc::append_descendant_transforms(board, &mut items);
    Some(Command::Put { items })
}

/// Reset crop for selected unlocked cropped media items in one undo step.
pub fn reset_crop(board: &Board, ids: &[String]) -> Option<Command> {
    let items: Vec<_> = selected(board, ids)
        .into_iter()
        .filter(|item| {
            !item.locked && crate::transform::crop_capable(item)
                && crate::transform::has_crop(item)
        })
        .map(|item| crate::transform::reset_crop(&item))
        .collect();
    (!items.is_empty()).then_some(Command::Put { items })
}

/// Toggle keep-aspect-ratio uniformly across selected unlocked items.
pub fn toggle_ratio(board: &Board, ids: &[String]) -> Option<Command> {
    let mut items = selected(board, ids)
        .into_iter()
        .filter(|item| !item.locked)
        .collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    let free = items.iter().all(|item| !item.free_ratio);
    for item in &mut items {
        item.free_ratio = free;
    }
    Some(Command::Put { items })
}

/// Metric to normalize across selected images relative to the first-selected image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchSize {
    /// Match the first-selected image's visual width proportionally.
    Width,
    /// Match the first-selected image's visual height proportionally.
    Height,
    /// Match the first-selected image's area proportionally.
    Area,
}

/// Scale selected unlocked images/GIFs proportionally around their centers to match the first-selected image.
pub fn match_image_size(board: &Board, ids: &[String], mode: MatchSize) -> Option<Command> {
    let images: Vec<_> = selected(board, ids)
        .into_iter()
        .filter(crate::transform::is_image)
        .collect();
    if images.len() < 2 {
        return None;
    }
    let metric = |n: &Node| match mode {
        MatchSize::Width => crate::arrange::bounds(n)[2],
        MatchSize::Height => crate::arrange::bounds(n)[3],
        MatchSize::Area => (n.width * n.height).sqrt(),
    };
    let target = metric(&images[0]);
    if !target.is_finite() || target <= 0.0 {
        return None;
    }
    let mut updated = Vec::new();
    for item in &images[1..] {
        if item.locked {
            continue;
        }
        let current = metric(item);
        if !current.is_finite() || current <= 0.0 {
            continue;
        }
        let min_f = (1.0 / item.width.max(1e-6)).max(1.0 / item.height.max(1e-6));
        let max_f = (1e6 / item.width.max(1e-6)).min(1e6 / item.height.max(1e-6));
        let factor = (target / current).clamp(min_f, max_f.max(min_f));
        if (factor - 1.0).abs() <= 1e-9 {
            continue;
        }
        let mut next = item.clone();
        next.width = item.width * factor;
        next.height = item.height * factor;
        next.x = item.x + (item.width - next.width) / 2.0;
        next.y = item.y + (item.height - next.height) / 2.0;
        updated.push(next);
    }
    if updated.is_empty() {
        return None;
    }
    crate::doc::append_descendant_transforms(board, &mut updated);
    Some(Command::Put { items: updated })
}

/// Apply an item edit to all selected unlocked items.
pub fn edit(board: &Board, ids: &[String], change: &Edit) -> Option<Command> {
    let mut items = selected(board, ids)
        .into_iter()
        .filter(|item| !item.locked)
        .collect::<Vec<_>>();
    if items.is_empty() {
        return None;
    }
    for item in &mut items {
        edit::apply(item, change);
    }
    Some(Command::Put { items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_editor::Node;

    fn item(id: &str, z: f64, locked: bool) -> Node {
        serde_json::from_value(serde_json::json!({
            "id": id, "kind": "rectangle", "x": 0, "y": 0, "width": 10, "height": 10,
            "rotation": 0, "opacity": 1, "z": z, "locked": locked, "name": "",
            "fill": "#ffffff", "stroke": "#000000", "strokeWidth": 0, "text": "",
            "fontSize": 16, "points": [], "asset": null, "url": null, "comment": ""
        })).unwrap()
    }

    #[test]
    fn locked_items_stay_put() {
        let board = Board::from_items("B", vec![item("locked", 1., true)], 1).unwrap();
        let ids = vec!["locked".into()];
        assert!(delete(&board, &ids).is_none());
        assert!(toggle_grayscale(&board, &ids).is_none());
        assert!(edit(&board, &ids, &Edit::Name("new".into())).is_none());
    }

    #[test]
    fn front_keeps_relative_order() {
        let board = Board::from_items(
            "B",
            vec![item("a", 3., false), item("b", 1., false), item("c", 2., false)],
            1,
        )
        .unwrap();
        let command = bring_to_front(&board, &["a".into(), "c".into()]).unwrap();
        let Command::Put { items } = command else { panic!("expected put") };
        assert!(items[0].z < items[1].z);
        assert_eq!((items[0].id.as_str(), items[1].id.as_str()), ("c", "a"));
    }

    #[test]
    fn clipboard_plain_text_is_only_the_text_of_text_items() {
        let payload = |items: serde_json::Value| format!("{CLIPBOARD_ITEMS_PREFIX}{items}");
        let cases = [
            (
                payload(serde_json::json!({"items": [{"kind": "note", "text": "  Buy milk  "}]})),
                Some("Buy milk"),
            ),
            (
                payload(serde_json::json!({"items": [
                    {"kind": "text", "text": "One"}, {"kind": "note", "text": "Two"}
                ]})),
                Some("One\n\nTwo"),
            ),
            (
                payload(serde_json::json!({"items": [{"kind": "image", "text": ""}]})),
                None,
            ),
            (
                payload(serde_json::json!({"items": [
                    {"kind": "note", "text": "One"}, {"kind": "image", "text": ""}
                ]})),
                None,
            ),
            (
                payload(serde_json::json!({"items": [{"kind": "note", "text": "   "}]})),
                None,
            ),
            (
                payload(serde_json::json!({
                    "items": [{"kind": "note", "text": "Grouped"}],
                    "groups": {"g1": {"name": "Group"}}
                })),
                None,
            ),
            (
                payload(serde_json::json!({
                    "items": [{"kind": "note", "text": "Ungrouped"}],
                    "groups": {}
                })),
                Some("Ungrouped"),
            ),
            ("A pasted thought".to_owned(), None),
            ("miref-items:v2:not json".to_owned(), None),
            ("miref-items:v2:{\"items\":[]}".to_owned(), None),
        ];
        for (payload, expected) in cases {
            assert_eq!(clipboard_plain_text(&payload).as_deref(), expected, "{payload}");
        }
        // The older bare item array reads too.
        assert_eq!(clipboard_plain_text("miref-items:v2:[{\"kind\":\"note\",\"text\":\"Hi\"}]"), Some("Hi".to_owned()));
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClipboardBundle {
    items: Vec<Node>,
    #[serde(default)]
    groups: BTreeMap<String, Group>,
    #[serde(default)]
    assets: std::collections::BTreeMap<String, crate::library::Asset>,
    #[serde(default)]
    source_board: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    originals: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending_cut: bool,
}

fn parse_clipboard_payload(payload: &str) -> Result<ClipboardBundle, serde_json::Error> {
    if payload.trim_start().starts_with('{') {
        serde_json::from_str::<ClipboardBundle>(payload)
    } else {
        serde_json::from_str::<Vec<Node>>(payload).map(|items| ClipboardBundle {
            items,
            groups: BTreeMap::new(),
            assets: std::collections::BTreeMap::new(),
            source_board: None,
            originals: BTreeMap::new(),
            pending_cut: false,
        })
    }
}

/// A browser clipboard operation whose originals live in the host's blob store.
pub struct BrowserClipboard {
    pub board: String,
    pub hashes: BTreeSet<String>,
    bundle: ClipboardBundle,
    revision: (u64, u64),
}

impl BrowserClipboard {
    pub fn from_copy(core: &crate::Core, text: &str) -> Option<Self> {
        let bundle = parse_clipboard_payload(text.strip_prefix(CLIPBOARD_ITEMS_PREFIX)?).ok()?;
        let board = core.board_id()?.to_owned();
        if bundle.source_board.as_deref() != Some(&board) { return None; }
        let hashes: BTreeSet<_> = bundle.items.iter()
            .filter_map(|item| {
                let hash = item.asset.as_ref()?;
                crate::library::valid_blob_hash(hash).then_some(hash).filter(|hash| {
                    bundle.pending_cut || crate::linked_images::carry::active_link(item).is_some()
                        || crate::library::has_blob(core, Some(&board), hash)
                })
            })
            .cloned()
            .collect();
        if hashes.is_empty() { return None; }
        Some(Self { board, hashes, bundle, revision: core.board()?.revision() })
    }

    pub fn is_cut(&self) -> bool { self.bundle.pending_cut }

    /// Validate host bytes and serialize the portable payload without any linked descriptors.
    pub fn checked_payload(&self, originals: BTreeMap<String, Vec<u8>>, max: u64) -> Option<String> {
        if originals.len() != self.hashes.len() || self.hashes.iter().any(|hash| {
            originals.get(hash).is_none_or(|bytes| {
                bytes.len() as u64 > max || blake3::hash(bytes).to_hex().as_str() != hash
            })
        }) {
            return None;
        }
        let mut items = self.bundle.items.clone();
        for item in &mut items { item.linked_image = None; }
        let bundle = ClipboardBundle {
            items,
            groups: self.bundle.groups.clone(),
            assets: self.bundle.assets.clone(),
            source_board: Some(self.board.clone()),
            originals: originals.into_iter().map(|(hash, bytes)| (hash, STANDARD.encode(bytes))).collect(),
            pending_cut: false,
        };
        serde_json::to_string(&bundle).ok().map(|json| format!("{CLIPBOARD_ITEMS_PREFIX}{json}"))
    }

    /// Commit the captured Cut only after the browser has written the checked payload.
    pub fn finish_cut(&self, core: &mut crate::Core) -> Vec<crate::Effect> {
        if !self.is_cut() || !core.accepts_drop() { return Vec::new(); }
        let Some(board) = core.board() else { return Vec::new(); };
        if core.board_id() != Some(&self.board) || board.revision() != self.revision {
            return vec![crate::Effect::Error(crate::i18n::tr("The board changed. Try again.").into_owned())];
        }
        let ids = self.bundle.items.iter().map(|item| item.id.clone()).collect::<Vec<_>>();
        delete(board, &ids).map_or_else(Vec::new, |command| core.commit_board(command))
    }
}

/// Human-readable text for a MiRef items payload when every copied item is a note or a text box:
/// what other apps should paste instead of the JSON. `None` for images, groups, mixed selections,
/// empty text, or anything that is not an items payload.
pub fn clipboard_plain_text(payload: &str) -> Option<String> {
    let json = payload.trim_start().strip_prefix(CLIPBOARD_ITEMS_PREFIX)?;
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let items = match &value {
        serde_json::Value::Object(map) => {
            if map.get("groups").and_then(|g| g.as_object()).is_some_and(|g| !g.is_empty()) {
                return None;
            }
            map.get("items")?.as_array()?
        }
        serde_json::Value::Array(items) => items,
        _ => return None,
    };
    let mut texts = Vec::with_capacity(items.len());
    for item in items {
        if !matches!(item.get("kind")?.as_str()?, "note" | "text") {
            return None;
        }
        let text = item.get("text")?.as_str()?.trim();
        if text.is_empty() {
            return None;
        }
        texts.push(text.to_owned());
    }
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// Paste clipboard text: MiRef items copied from a board, a URL, or plain text as a text item.
pub fn paste(core: &mut crate::Core, text: &str) -> Vec<crate::Effect> {
    // A pasted invite link joins the board instead of becoming a link card.
    if !text.trim().contains(char::is_whitespace) && crate::sync::parse_board_link(text).is_ok() {
        core.paste_at = None;
        return core.open_or_intent(
            crate::OpenSource::Link(text.trim().to_owned()),
            crate::OpenDisposition::Default,
        );
    }
    let at_cursor = core.paste_at.take();
    if crate::sync::read_only(core) || core.board.is_none() { return Vec::new() }
    let text = text.trim();
    if text.is_empty() { return Vec::new() }
    if text.starts_with("https://") || text.starts_with("http://") {
        crate::panels::import_media::open_url(core);
        core.sync.import_media.url = text.into();
        return vec![crate::Effect::View];
    }
    let target = at_cursor.unwrap_or_else(|| core.camera.to_world(core.viewport_center()));
    let payload = text.strip_prefix(CLIPBOARD_ITEMS_PREFIX).unwrap_or(text);
    let parsed = parse_clipboard_payload(payload);
    let (mut items, copied_groups, copied_assets, source_board, originals, copied) = if text.starts_with(CLIPBOARD_ITEMS_PREFIX) || parsed.is_ok() {
        match parsed {
            Ok(bundle) if !bundle.items.is_empty() && bundle.items.len() <= 10_000 => {
                (bundle.items, bundle.groups, bundle.assets, bundle.source_board, bundle.originals, true)
            }
            _ => return vec![crate::Effect::Error(crate::i18n::tr("Invalid MiRef clipboard items").into_owned())],
        }
    } else {
        let mut item = crate::tool::place(crate::tool::Tool::Text, target, core.camera.zoom, 0).unwrap();
        item.text = text.into();
        item.text_box = None;
        crate::text::fit(&mut item);
        item.x = target[0] - item.width / 2.;
        item.y = target[1] - item.height / 2.;
        (vec![item], BTreeMap::new(), std::collections::BTreeMap::new(), None, BTreeMap::new(), false)
    };
    if copied {
        let result = (|| -> anyhow::Result<()> {
            let mut verified = BTreeMap::new();
            for item in &mut items {
                let Some(hash) = item.asset.as_deref() else {
                    item.linked_image = None;
                    continue;
                };
                if let Some(encoded) = originals.get(hash) {
                    if !verified.contains_key(hash) {
                        let max = core.media_limits.max_file_bytes;
                        anyhow::ensure!(encoded.len() as u64 <= max.div_ceil(3).saturating_mul(4),
                            "{}", crate::i18n::tr("Invalid MiRef clipboard items"));
                        let bytes = STANDARD.decode(encoded)?;
                        anyhow::ensure!(bytes.len() as u64 <= max && blake3::hash(&bytes).to_hex().as_str() == hash,
                            "{}", crate::i18n::tr("Invalid MiRef clipboard items"));
                        verified.insert(hash.to_owned(), bytes);
                    }
                } else if item.linked_image.as_ref().is_some_and(|link| link.for_asset == hash) {
                    // A clipboard descriptor never grants access to a file. Only checked library bytes qualify.
                    let src = source_board.as_deref().filter(|src| crate::library::valid_id(src))
                        .or(core.board_id.as_deref()).unwrap_or_default();
                    if core.caps.media_bytes {
                        let bytes = crate::library::read_blob_checked(core, src, hash)
                            .ok_or_else(|| anyhow::anyhow!(crate::i18n::tr("Original image file is unavailable.").into_owned()))?;
                        verified.insert(hash.to_owned(), bytes);
                    } else {
                        // Browser bytes stay in the host's store. A same-board paste can reuse its H.
                        anyhow::ensure!(core.board_id.as_deref() == Some(src) && crate::library::has_blob(core, Some(src), hash),
                            "{}", crate::i18n::tr("Original image file is unavailable."));
                    }
                }
                item.linked_image = None;
            }
            for (hash, bytes) in verified {
                crate::library::publish_blob(core, core.board_id.as_deref(), &hash, &bytes)?;
            }
            crate::library::import_pasted_assets(core, &items, &copied_assets, source_board.as_deref())
        })();
        if let Err(error) = result {
            return vec![crate::Effect::Error(error.to_string())];
        }
    }
    let auto_parent = core.settings().get("autoParentPastedNotes")
        == Some(&crate::settings::Value::Bool(true));
    let anchor_parent = if auto_parent {
        core.selection
            .first()
            .and_then(|id| core.board.as_ref()?.get(id))
            .filter(|n| n.kind != Kind::Page)
            .map(|n| n.id.clone())
    } else {
        None
    };
    // A lone child keeps an outside parent only on the board it was copied from; another board's
    // item that happens to share the id is not its parent.
    let same_board = source_board.is_some() && source_board == core.board_id;
    let board = core.board.as_mut().unwrap();
    let ids: std::collections::BTreeMap<_, _> = items.iter()
        .map(|item| (item.id.clone(), fresh_id(board))).collect();
    if ids.len() != items.len() {
        return vec![crate::Effect::Error(crate::i18n::tr("Duplicate clipboard item IDs").into_owned())];
    }
    let mut group_remap: BTreeMap<String, String> = BTreeMap::new();
    for gid in copied_groups.keys() {
        group_remap.entry(gid.clone()).or_insert_with(|| fresh_id(board));
    }
    let shift = if copied {
        if let Some(at) = at_cursor {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for it in &items {
                let b = crate::arrange::bounds(it);
                min_x = min_x.min(b[0]);
                min_y = min_y.min(b[1]);
                max_x = max_x.max(b[0] + b[2]);
                max_y = max_y.max(b[1] + b[3]);
            }
            [at[0] - (min_x + max_x) / 2., at[1] - (min_y + max_y) / 2.]
        } else {
            let b = crate::arrange::bounds(&items[0]);
            [target[0] - b[0] + 24., target[1] - b[1] + 24.]
        }
    } else {
        [0., 0.]
    };
    let z = board.items().iter().map(|item| item.z).fold(0., f64::max);
    let mut pasted_items = Vec::with_capacity(items.len());
    for (k, mut item) in items.into_iter().enumerate() {
        let had_binding = item.start_binding.is_some() || item.end_binding.is_some();
        item.id = ids[&item.id].clone();
        item.group = match crate::attach::remap_group(item.group.as_deref(), &ids) {
            Some(group) => group,
            None => item.group.as_ref().map(|g| group_remap.entry(g.clone()).or_insert_with(|| fresh_id(board)).clone()),
        };
        item.start_binding = item.start_binding.as_ref().and_then(|id| ids.get(id).cloned());
        item.end_binding = item.end_binding.as_ref().and_then(|id| ids.get(id).cloned());
        item.parent_id = item
            .parent_id
            .take()
            .and_then(|id: String| match ids.get(id.as_str()) {
                Some(new) => Some(new.clone()),
                None => (same_board && board.committed(&id).is_some()).then_some(id),
            })
            .filter(|pid| pid != &item.id);
        if item.parent_id.is_none()
            && matches!(item.kind, Kind::Note | Kind::Text)
            && let Some(anchor) = &anchor_parent
            && anchor != &item.id
        {
            item.parent_id = Some(anchor.clone());
        }
        if copied
            && item.kind == Kind::Connector
            && had_binding
            && (item.start_binding.is_none() || item.end_binding.is_none())
        {
            continue;
        }
        if copied {
            item.x += shift[0];
            item.y += shift[1];
        }
        item.z = z + 1. + k as f64;
        pasted_items.push(item);
    }
    let mut items = pasted_items;
    if items.is_empty() {
        return Vec::new();
    }
    let by_id: BTreeMap<String, Node> = items
        .iter()
        .filter(|item| item.kind != Kind::Connector)
        .map(|item| (item.id.clone(), item.clone()))
        .collect();
    let gap = crate::markup::connector_gap(core.camera.zoom);
    for item in &mut items {
        if item.kind == Kind::Connector && item.start_binding.is_some() && item.end_binding.is_some() {
            let from = item.start_binding.as_deref().and_then(|id| by_id.get(id));
            let to = item.end_binding.as_deref().and_then(|id| by_id.get(id));
            *item = crate::markup::resolve_connector_node(item, from, to, gap);
        }
    }
    let mut pasted_groups = BTreeMap::new();
    for (old_id, group) in copied_groups {
        if let Some(new_id) = group_remap.get(&old_id) {
            pasted_groups.insert(
                new_id.clone(),
                Group {
                    parent: group.parent.and_then(|p| group_remap.get(&p).cloned()),
                    ..group
                },
            );
        }
    }
    let selection = items.iter().map(|item| item.id.clone()).collect();
    let began = !pasted_groups.is_empty() && core.board.as_mut().is_some_and(|b| b.begin_group().is_ok());
    let mut effects = Vec::new();
    if !pasted_groups.is_empty() {
        effects.extend(core.commit_board(Command::PutGroups { groups: pasted_groups }));
    }
    if !effects.iter().any(|e| matches!(e, crate::Effect::Error(_))) {
        effects.extend(core.commit_board(Command::Put { items }));
    }
    if began && let Some(board) = core.board.as_mut() {
        board.end_group();
    }
    if !effects.iter().any(|effect| matches!(effect, crate::Effect::Error(_))) {
        core.selection = selection;
        effects.push(crate::Effect::Selection);
    }
    effects
}

/// Serialize the selection (with referenced asset metadata) and optionally cut unlocked members in one undo step.
pub fn copy(core: &mut crate::Core, cut: bool) -> Vec<crate::Effect> {
    let Some(board) = &core.board else { return Vec::new() };
    let mut items = selected(board, &core.selection);
    if items.is_empty() { return Vec::new() }
    let mut originals = BTreeMap::new();
    for item in &items {
        let Some(link) = crate::linked_images::carry::active_link(item) else { continue };
        if core.caps.media_bytes {
            match crate::linked_images::require_original(core, core.board_id.as_deref().unwrap_or_default(), item) {
                Ok(bytes) => { originals.entry(link.for_asset.clone()).or_insert(bytes); }
                Err(error) => return vec![crate::Effect::Error(error.to_string())],
            }
        } else if !crate::library::has_blob(core, core.board_id.as_deref(), &link.for_asset) {
            return vec![crate::Effect::Error(crate::i18n::tr("Original image file is unavailable.").into_owned())];
        }
    }
    for item in &mut items {
        if core.caps.media_bytes || item.linked_image.as_ref().is_some_and(|link| item.asset.as_deref() != Some(&link.for_asset)) {
            item.linked_image = None;
        }
    }
    let mut groups = BTreeMap::new();
    let board_groups = board.groups();
    for item in &items {
        let mut cur = item.group.as_deref();
        let mut seen = HashSet::new();
        while let Some(gid) = cur {
            if !seen.insert(gid) { break; }
            let Some(group) = board_groups.get(gid) else { break };
            groups.insert(gid.to_owned(), group.clone());
            cur = group.parent.as_deref();
        }
    }
    let mut assets = std::collections::BTreeMap::new();
    for item in &items {
        if let Some(aid) = item.asset.as_deref()
            && let Some(asset) = core.library.assets.get(aid)
        {
            assets.insert(aid.to_owned(), asset.clone());
            if let Some(poster) = asset.poster.as_deref()
                && let Some(poster_asset) = core.library.assets.get(poster)
            {
                assets.insert(poster.to_owned(), poster_asset.clone());
            }
        }
    }
    let pending_cut = cut && !core.caps.media_bytes
        && items.iter().any(|item| item.asset.as_deref().is_some_and(crate::library::valid_blob_hash));
    let bundle = ClipboardBundle {
        items, groups, assets, source_board: core.board_id.clone(),
        originals: originals.iter().map(|(hash, bytes)| (hash.clone(), STANDARD.encode(bytes))).collect(),
        pending_cut,
    };
    let json = match serde_json::to_string(&bundle) {
        Ok(json) => format!("{CLIPBOARD_ITEMS_PREFIX}{json}"),
        Err(error) => return vec![crate::Effect::Error(error.to_string())],
    };
    // A cut deletes the items before shells run, so only a copy can render the selection PNG.
    // One image copies its original (or edited) image with the payload; anything else keeps the selection render.
    let single = if cut { None } else { crate::export::copy_single_image(core, &bundle.items, &json, &originals) };
    let command = (cut && !pending_cut).then(|| delete(board, &core.selection)).flatten();
    let mut effects = vec![single.unwrap_or_else(|| {
        let render = if cut { None } else { crate::export::selection_render(core) };
        #[cfg(feature = "cpu-export")]
        if !originals.is_empty()
            && let Some(bytes) = render.as_ref().and_then(|request| crate::export::render_request_with_originals(core, request, &originals))
        {
            return crate::Effect::CopyImage { text: json, mime: "image/png".into(), bytes };
        }
        crate::Effect::CopyRich { text: json, render }
    })];
    if let Some(command) = command { effects.extend(core.commit_board(command)); }
    effects
}

/// A new group nested inside an existing one: what moves into it.
struct NestedGroupPlan {
    /// The deepest group holding every selected item; the new group becomes its child.
    parent: String,
    /// Items directly in `parent` that move into the new group.
    items: BTreeSet<String>,
    /// Child groups of `parent` that move into the new group.
    groups: BTreeSet<String>,
}

/// When the unlocked selection sits inside one group and covers some, but not all, of that group's
/// direct members (items and child groups), group those members as a new child group of it.
fn nested_group_plan(board: &Board, selection: &[Node]) -> Option<NestedGroupPlan> {
    let groups = board.groups();
    let chain = |gid: Option<&str>| -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = gid;
        while let Some(g) = cur {
            if out.iter().any(|x: &String| x == g) {
                break;
            }
            out.push(g.to_owned());
            cur = groups.get(g).and_then(|grp| grp.parent.as_deref());
        }
        out
    };
    let unlocked: Vec<&Node> = selection.iter().filter(|i| !i.locked).collect();
    if unlocked.len() < 2 {
        return None;
    }
    let chains: Vec<Vec<String>> = unlocked.iter().map(|i| chain(i.group.as_deref())).collect();
    // Deepest group present in every chain (chains run innermost → outermost).
    let parent = chains[0].iter().find(|g| chains.iter().all(|c| c.contains(g)))?.clone();
    let mut items = BTreeSet::new();
    let mut child_groups = BTreeSet::new();
    for (item, c) in unlocked.iter().zip(&chains) {
        if item.group.as_deref() == Some(parent.as_str()) {
            items.insert(item.id.clone());
        } else {
            let pos = c.iter().position(|g| *g == parent)?;
            child_groups.insert(c[pos.checked_sub(1)?].clone());
        }
    }
    if items.len() + child_groups.len() < 2 {
        return None;
    }
    // A child group with a locked member stays where it is, as in the outer grouping path.
    let locked_inside = |gid: &str| board.items().iter().any(|i| i.locked && chain(i.group.as_deref()).iter().any(|g| g == gid));
    if child_groups.iter().any(|g| locked_inside(g)) {
        return None;
    }
    let direct_items = board.items().iter().filter(|i| i.group.as_deref() == Some(parent.as_str())).count();
    let direct_groups = groups.values().filter(|g| g.parent.as_deref() == Some(parent.as_str())).count();
    if items.len() + child_groups.len() >= direct_items + direct_groups {
        return None;
    }
    Some(NestedGroupPlan { parent, items, groups: child_groups })
}

/// Group expanded unlocked selection under a new parent group, or ungroup one outermost level.
pub fn group(core: &mut crate::Core, ungroup: bool) -> Vec<crate::Effect> {
    if crate::sync::read_only(core) {
        return vec![crate::Effect::Error(crate::i18n::tr("You can view this board but not edit it.").into_owned())];
    }
    let new_fill = core.new_group_fill();
    let default_locked = core.settings().get("groupsLockedByDefault")
        == Some(&crate::settings::Value::Bool(true));
    // A selection that is exactly one group (a drilled-in nested child group included) ungroups that
    // group one level, never the outermost group that contains it.
    let selected_group = core.selected_group_members().map(|(group, _)| group.to_owned());
    let Some(board) = &mut core.board else { return Vec::new() };
    let selection = selected(board, &core.selection);
    if ungroup {
        let any_grouped = selection.iter().any(|item| item.group.is_some());
        let any_parented = selection.iter().any(|item| item.parent_id.is_some());
        if !any_grouped && !any_parented {
            return vec![crate::Effect::Notice(crate::i18n::tr("Selection is not grouped.").into_owned()), crate::Effect::View];
        }
        if !any_grouped && any_parented {
            let unparented: Vec<Node> = selection
                .into_iter()
                .filter(|item| !item.locked && item.parent_id.is_some())
                .map(|mut item| {
                    item.parent_id = None;
                    item
                })
                .collect();
            if unparented.is_empty() {
                return vec![crate::Effect::Notice(crate::i18n::tr("Unlock items to ungroup them.").into_owned()), crate::Effect::View];
            }
            let mut effects = core.commit_board(Command::Put { items: unparented });
            if !effects.contains(&crate::Effect::View) {
                effects.push(crate::Effect::View);
            }
            return effects;
        }
        let mut roots: BTreeSet<String> = selection
            .iter()
            .filter(|item| !item.locked)
            .filter_map(|item| board.item_outermost_group(item).map(str::to_owned))
            .collect();
        if !roots.is_empty()
            && let Some(group) = selected_group
        {
            roots = BTreeSet::from([group]);
        }
        // Where each peeled group's members go: the peeled group's own parent, so a child group's
        // items and child groups land one level up instead of at the top.
        let peel_parent: BTreeMap<String, Option<String>> = roots
            .iter()
            .map(|root| (root.clone(), board.groups().get(root).and_then(|g| g.parent.clone())))
            .collect();
        let ungrouped_parented: Vec<Node> = selection
            .iter()
            .filter(|item| !item.locked && item.group.is_none() && item.parent_id.is_some())
            .cloned()
            .collect();
        if roots.is_empty() && ungrouped_parented.is_empty() {
            return vec![crate::Effect::Notice(crate::i18n::tr("Unlock items to ungroup them.").into_owned()), crate::Effect::View];
        }
        let mut put_groups: BTreeMap<String, Group> = BTreeMap::new();
        let mut delete_groups: Vec<String> = Vec::new();
        let mut put_items: Vec<Node> = Vec::new();
        for (gid, g) in board.groups() {
            if let Some(peeled) = g.parent.as_deref().filter(|p| roots.contains(*p)) {
                let mut promoted = g.clone();
                promoted.parent = peel_parent.get(peeled).cloned().flatten();
                put_groups.insert(gid.clone(), promoted);
            }
        }
        for item in board.items() {
            if let Some(peeled) = item.group.as_deref().filter(|g| !item.locked && roots.contains(*g)) {
                let mut next = item.clone();
                next.group = peel_parent.get(peeled).cloned().flatten();
                put_items.push(next);
            }
        }
        for mut item in ungrouped_parented {
            item.parent_id = None;
            put_items.push(item);
        }
        for root in &roots {
            let locked_direct = board.items().iter().any(|i| i.locked && i.group.as_deref() == Some(root.as_str()));
            if board.groups().contains_key(root) && !locked_direct {
                delete_groups.push(root.clone());
            }
        }
        if put_groups.is_empty() && delete_groups.is_empty() && put_items.is_empty() {
            return vec![crate::Effect::Notice(crate::i18n::tr("Unlock items to ungroup them.").into_owned()), crate::Effect::View];
        }
        let began = board.begin_group().is_ok();
        let mut effects = Vec::new();
        if !put_groups.is_empty() {
            effects.extend(core.commit_board(Command::PutGroups { groups: put_groups }));
        }
        if !delete_groups.is_empty() && !effects.iter().any(|e| matches!(e, crate::Effect::Error(_))) {
            effects.extend(core.commit_board(Command::DeleteGroups { ids: delete_groups }));
        }
        if !put_items.is_empty() && !effects.iter().any(|e| matches!(e, crate::Effect::Error(_))) {
            effects.extend(core.commit_board(Command::Put { items: put_items }));
        }
        if began && let Some(board) = core.board.as_mut() {
            board.end_group();
        }
        if !effects.contains(&crate::Effect::View) {
            effects.push(crate::Effect::View);
        }
        return effects;
    }

    if let Some(plan) = nested_group_plan(board, &selection) {
        let new_gid = fresh_id(board);
        let mut put_groups: BTreeMap<String, Group> = BTreeMap::new();
        put_groups.insert(
            new_gid.clone(),
            Group { fill: new_fill, locked: default_locked, parent: Some(plan.parent.clone()), ..Group::default() },
        );
        for gid in &plan.groups {
            let mut g = board.groups().get(gid).cloned().unwrap_or_default();
            g.parent = Some(new_gid.clone());
            put_groups.insert(gid.clone(), g);
        }
        let put_items: Vec<Node> = board
            .items()
            .iter()
            .filter(|item| plan.items.contains(&item.id))
            .map(|item| {
                let mut next = (*item).clone();
                next.group = Some(new_gid.clone());
                next
            })
            .collect();
        let next_selection: Vec<String> = selection.iter().filter(|i| !i.locked).map(|i| i.id.clone()).collect();
        let began = board.begin_group().is_ok();
        let mut effects = core.commit_board(Command::PutGroups { groups: put_groups });
        if !put_items.is_empty() && !effects.iter().any(|e| matches!(e, crate::Effect::Error(_))) {
            effects.extend(core.commit_board(Command::Put { items: put_items }));
        }
        if began && let Some(board) = core.board.as_mut() {
            board.end_group();
        }
        if !effects.iter().any(|e| matches!(e, crate::Effect::Error(_))) {
            core.selection = next_selection;
            effects.push(crate::Effect::Selection);
            if !effects.contains(&crate::Effect::View) {
                effects.push(crate::Effect::View);
            }
        }
        return effects;
    }
    let touched_roots: BTreeSet<String> = selection
        .iter()
        .filter(|item| !item.locked)
        .filter_map(|item| board.item_outermost_group(item).map(str::to_owned))
        .collect();
    let expanded: Vec<Node> = board
        .items()
        .into_iter()
        .filter(|item| {
            !item.locked
                && (core.selection.contains(&item.id)
                    || board
                        .item_outermost_group(item)
                        .is_some_and(|r| touched_roots.contains(r)))
        })
        .cloned()
        .collect();
    if expanded.len() < 2 {
        let msg = if !selection.is_empty() && selection.iter().all(|item| item.locked) {
            crate::i18n::tr("Unlock items to group them.")
        } else {
            crate::i18n::tr("Select at least 2 unlocked items to group.")
        };
        return vec![crate::Effect::Notice(msg.into_owned()), crate::Effect::View];
    }
    let has_ungrouped = expanded.iter().any(|item| item.group.is_none());
    if !has_ungrouped && touched_roots.len() == 1 {
        return vec![crate::Effect::Notice(crate::i18n::tr("Selection is already grouped.").into_owned()), crate::Effect::View];
    }
    let new_gid = fresh_id(board);
    let mut put_groups: BTreeMap<String, Group> = BTreeMap::new();
    put_groups.insert(
        new_gid.clone(),
        Group { fill: new_fill, locked: default_locked, ..Group::default() },
    );
    let mut locked_roots: BTreeSet<String> = BTreeSet::new();
    for root in &touched_roots {
        let has_locked = board
            .items()
            .iter()
            .any(|i| i.locked && board.item_outermost_group(i) == Some(root.as_str()));
        if has_locked {
            locked_roots.insert(root.clone());
        } else {
            let mut g = board.groups().get(root).cloned().unwrap_or_default();
            g.parent = Some(new_gid.clone());
            put_groups.insert(root.clone(), g);
        }
    }
    let mut put_items: Vec<Node> = Vec::new();
    for item in &expanded {
        if item.group.is_none()
            || board
                .item_outermost_group(item)
                .is_some_and(|r| locked_roots.contains(r))
        {
            let mut next = item.clone();
            next.group = Some(new_gid.clone());
            put_items.push(next);
        }
    }
    let next_selection: Vec<String> = expanded.iter().map(|item| item.id.clone()).collect();
    let began = board.begin_group().is_ok();
    let mut effects = core.commit_board(Command::PutGroups { groups: put_groups });
    if !put_items.is_empty() && !effects.iter().any(|e| matches!(e, crate::Effect::Error(_))) {
        effects.extend(core.commit_board(Command::Put { items: put_items }));
    }
    if began && let Some(board) = core.board.as_mut() {
        board.end_group();
    }
    if !effects.iter().any(|e| matches!(e, crate::Effect::Error(_))) {
        core.selection = next_selection;
        effects.push(crate::Effect::Selection);
        if !effects.contains(&crate::Effect::View) {
            effects.push(crate::Effect::View);
        }
    }
    effects
}

/// Move unlocked selected items by world pixels (bound connectors follow their targets instead).
pub fn nudge(board: &Board, ids: &[String], x: i8, y: i8) -> Option<Command> {
    let mut items: Vec<_> = selected(board, ids)
        .into_iter()
        .filter(|item| {
            !item.locked
                && !(item.kind == Kind::Connector
                    && (item.start_binding.is_some() || item.end_binding.is_some()))
        })
        .collect();
    for item in &mut items {
        item.x += f64::from(x);
        item.y += f64::from(y);
    }
    if items.is_empty() {
        return None;
    }
    crate::doc::append_descendant_transforms(board, &mut items);
    Some(Command::Put { items })
}

/// Step each selected run past one neighbor without changing locked items' z values.
pub fn step_order(board: &Board, ids: &[String], forward: bool) -> Option<Command> {
    let mut ordered = board.items();
    let selected = |item: &Node| ids.contains(&item.id) && !item.locked;
    if !ordered.iter().any(|node| selected(node)) { return None }
    let mut moved = false;
    if forward {
        for i in (0..ordered.len().saturating_sub(1)).rev() {
            if selected(ordered[i]) && !selected(ordered[i + 1]) {
                ordered.swap(i, i + 1);
                moved = true;
            }
        }
    } else {
        for i in 1..ordered.len() {
            if selected(ordered[i]) && !selected(ordered[i - 1]) {
                ordered.swap(i, i - 1);
                moved = true;
            }
        }
    }
    if !moved { return None }
    let mut items = Vec::new();
    let mut i = 0;
    let base = ordered.iter().map(|n| n.z).fold(0., f64::min);
    while i < ordered.len() {
        if ordered[i].locked { i += 1; continue }
        let start = i;
        while i < ordered.len() && !ordered[i].locked { i += 1; }
        let count = (i - start) as f64;
        let left = if start > 0 { ordered[start - 1].z } else if i < ordered.len() {
            ordered[i].z - count - 1.
        } else { base };
        let right = if i < ordered.len() { ordered[i].z } else { left + count + 1. };
        for (k, node) in ordered[start..i].iter().enumerate() {
            let mut node = (*node).clone();
            node.z = left + (right - left) * (k + 1) as f64 / (count + 1.);
            if board.get(&node.id) != Some(&node) { items.push(node); }
        }
    }
    (!items.is_empty()).then_some(Command::Put { items })
}

#[cfg(test)]
mod g1_tests {
    use super::*;
    use crate::{Core, Effect, Event, action::Action, group_fill::PAD, library};
    use crate::arrange::{self, Layout};

    fn setup() -> Core {
        let (mut core, _, _) = library::tests::setup();
        library::tests::successful(library::create(&mut core, "G1", ""));
        let mut nodes = Vec::new();
        for (i, x) in [0., 90., 300.].into_iter().enumerate() {
            let mut n = library::item(&format!("n{i}"), Kind::Rectangle, x, i as f64 * 70.);
            n.width = 40. + i as f64 * 20.;
            n.height = 30.;
            n.z = i as f64;
            nodes.push(n);
        }
        core.board = Some(Board::from_items("G1", nodes, 42).unwrap());
        core.selection = vec!["n0".into(), "n1".into(), "n2".into()];
        core
    }

    #[test]
    fn duplicate_remaps_parent_only_when_the_parent_is_copied_too() {
        let mut nodes: Vec<Node> = ["p", "c"].iter().map(|id| library::item(id, Kind::Rectangle, 0., 0.)).collect();
        nodes[1].parent_id = Some("p".into());
        let mut board = Board::from_items("G1", nodes, 42).unwrap();
        let copies = |cmd: Option<Command>| match cmd {
            Some(Command::Put { items }) => items,
            other => panic!("{other:?}"),
        };
        let both = copies(duplicate(&mut board, &["p".into(), "c".into()], 1.));
        let (p2, c2) = (&both[0], &both[1]);
        assert_eq!(c2.parent_id.as_deref(), Some(p2.id.as_str()));
        let lone = copies(duplicate(&mut board, &["c".into()], 1.));
        assert_eq!(lone[0].parent_id.as_deref(), Some("p"));
    }

    #[test]
    fn paste_keeps_an_outside_parent_only_on_the_source_board() {
        let mut core = setup();
        let mut child = library::item("c", Kind::Rectangle, 0., 0.);
        child.parent_id = Some("p".into());
        let nodes = vec![library::item("p", Kind::Rectangle, 0., 0.), child.clone()];
        core.board = Some(Board::from_items("G1", nodes, 42).unwrap());
        let payload = |source: Option<String>| {
            let bundle = ClipboardBundle {
                items: vec![child.clone()],
                groups: BTreeMap::new(),
                assets: BTreeMap::new(),
                source_board: source,
                originals: BTreeMap::new(),
                pending_cut: false,
            };
            format!("miref-items:v2:{}", serde_json::to_string(&bundle).unwrap())
        };
        let pasted_parent = |core: &Core| {
            let board = core.board().unwrap();
            let new: Vec<_> = board.items().into_iter().filter(|n| n.id != "p" && n.id != "c").collect();
            assert_eq!(new.len(), 1);
            new[0].parent_id.clone()
        };
        let here = core.board_id.clone();
        assert!(here.is_some());
        paste(&mut core, &payload(here));
        assert_eq!(pasted_parent(&core).as_deref(), Some("p"));

        let mut other = setup();
        let nodes = vec![library::item("p", Kind::Rectangle, 0., 0.), child.clone()];
        other.board = Some(Board::from_items("G1", nodes, 43).unwrap());
        paste(&mut other, &payload(Some("another-board".into())));
        assert_eq!(pasted_parent(&other), None);
    }

    fn run(core: &mut Core, action: Action) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        let effects = core.dispatch(Event::Run(action), &state);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        effects
    }

    fn snapshot(core: &Core) -> Vec<Node> {
        core.board().unwrap().items().into_iter().cloned().collect()
    }

    #[test]
    fn clipboard_roundtrip() {
        let mut core = setup();
        let mut nodes = snapshot(&core);
        // Reopened boards restart their ID counter; pasting must never overwrite an existing ID.
        nodes[0].id = "000000000000002a-0".into();
        core.selection = nodes.iter().map(|n| n.id.clone()).collect();
        nodes[2].kind = Kind::Connector;
        nodes[2].points = vec![[0., 0.], [80., 30.]];
        nodes[2].start_binding = Some(nodes[0].id.clone());
        nodes[2].end_binding = Some("n1".into());
        core.board = Some(Board::from_items("G1", nodes, 42).unwrap());
        run(&mut core, Action::Group);
        let original = snapshot(&core);
        let original_group = original[0].group.clone().unwrap();
        let group = Group { fill: Some("#123456".into()), ..Group::default() };
        library::tests::successful(core.commit_board(Command::PutGroups {
            groups: BTreeMap::from([(original_group, group.clone())]),
        }));
        let json = run(&mut core, Action::Copy).into_iter().find_map(|e| match e {
            Effect::CopyRich { text, .. } | Effect::CopyImage { text, .. } => Some(text), _ => None,
        }).unwrap();
        library::tests::successful(paste(&mut core, &json));
        assert_eq!(snapshot(&core).len(), 6);
        let pasted: Vec<_> = core.selection.iter().map(|id| core.board().unwrap().get(id).unwrap()).collect();
        assert_eq!(pasted[1].x - pasted[0].x, original[1].x - original[0].x);
        assert_ne!(pasted[0].group, original[0].group);
        assert_eq!(pasted[0].group, pasted[1].group);
        assert_eq!(core.board().unwrap().groups()[pasted[0].group.as_ref().unwrap()], group);
        assert_eq!(pasted[2].start_binding.as_deref(), Some(pasted[0].id.as_str()));
        assert_eq!(pasted[2].end_binding.as_deref(), Some(pasted[1].id.as_str()));
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
        core.selection = original.iter().map(|n| n.id.clone()).collect();
        run(&mut core, Action::Cut);
        assert!(snapshot(&core).is_empty());
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
        library::tests::successful(paste(&mut core, "A pasted thought"));
        assert!(snapshot(&core).iter().any(|n| n.text == "A pasted thought"));
        run(&mut core, Action::Undo);
        library::tests::successful(paste(&mut core, "https://example.com/image.png"));
        assert_eq!(core.sync.import_media.url, "https://example.com/image.png");
        assert_eq!(core.dialog, Some(crate::ui::Panel::ImportMedia));
        assert_eq!(snapshot(&core), original);
        assert!(paste(&mut core, "miref-items:v2:[]").iter().any(|e| matches!(e, Effect::Error(_))));
        assert_eq!(snapshot(&core), original);
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2, 3).write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        library::tests::successful(library::file(&mut core, "paste", "clipboard.png", cursor.into_inner()));
        assert_eq!(snapshot(&core).len(), original.len() + 1);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
    }

    #[test]
    fn group_ungroup_undo() {
        let mut core = setup();
        let original = snapshot(&core);
        run(&mut core, Action::Group);
        let grouped = snapshot(&core);
        assert!(grouped[0].group.is_some());
        assert!(grouped.iter().all(|n| n.group == grouped[0].group));
        run(&mut core, Action::Ungroup);
        assert!(snapshot(&core).iter().all(|n| n.group.is_none()));
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), grouped);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
        core.selection = vec!["n0".into(), "n2".into()];
        run(&mut core, Action::BringForward);
        let board = core.board().unwrap();
        assert!(board.get("n0").unwrap().z > board.get("n1").unwrap().z);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);

        // No-op Group on a single item and Ungroup on an ungrouped item give a notice.
        core.selection = vec!["n0".into()];
        let fx = run(&mut core, Action::Group);
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))));
        let fx = run(&mut core, Action::Ungroup);
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))));
    }

    #[test]
    fn nested_group_click_selects_outermost_and_ungroup_peels_one_level() {
        let mut core = setup();
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        // Group n0 + n1 into inner group g1.
        core.selection = vec!["n0".into(), "n1".into()];
        run(&mut core, Action::Group);
        let g1 = core.board().unwrap().get("n0").unwrap().group.clone().unwrap();
        assert_eq!(core.board().unwrap().get("n1").unwrap().group.as_deref(), Some(g1.as_str()));

        // Group (n0, n1) + n2 into outer parent group g2.
        core.selection = vec!["n0".into(), "n2".into()];
        run(&mut core, Action::Group);
        let board = core.board().unwrap();
        let g2 = board.get("n2").unwrap().group.clone().unwrap();
        assert_ne!(g1, g2);
        assert_eq!(board.get("n0").unwrap().group.as_deref(), Some(g1.as_str()));
        assert_eq!(board.groups()[&g1].parent.as_deref(), Some(g2.as_str()));
        assert_eq!(board.groups()[&g2].parent, None);

        // An OS multi-click count can span nearby canvas targets. Re-entering
        // the group after clicking empty space must still select the outer group.
        let click = crate::gesture::Pointer {
            at: [0., 0.],
            button: crate::gesture::Button::Left,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks: 1,
            space: false, held: None,
            pressure: None,
        };
        for coarse in [false, true] {
            core.selection.clear();
            core.set_coarse_pointer(coarse);
            // The outermost group's filled background covers the nested child's padded rect too, so
            // "outside" must be beyond that background: two PADs left of the members (x = 0).
            let sibling_b = [110., 85.];
            let (inside, outside) = if coarse {
                ([20., 15.], [-2. * PAD - 20., 23.])
            } else {
                ([10., 2.], [-2. * PAD - 20., 23.])
            };
            // A member click selects that member; the group's empty space selects the outermost group.
            // Empty space of the outermost group clear of the child's own background (its right edge is
            // at 150 + PAD) and of n2 (x 300..380, y 140..170).
            let gap = [200. + PAD, 100.];
            for (at, clicks, expected) in [
                (inside, 1, &["n0"][..]),
                (gap, 1, &["n0", "n1", "n2"][..]),
                (outside, 1, &[][..]),
                (sibling_b, 2, &["n1"][..]),
                (outside, 1, &[][..]),
                (inside, 2, &["n0"][..]),
                (gap, 1, &["n0", "n1", "n2"][..]),
                (outside, 1, &[][..]),
            ] {
                let state = core.ui_state(false, false);
                let press = crate::gesture::Pointer { at, clicks, ..click };
                core.dispatch(Event::PointerDown(press), &state);
                core.dispatch(Event::PointerUp(press), &state);
                let mut sel = core.selection.clone();
                sel.sort();
                assert_eq!(sel, expected, "at {at:?}, click count {clicks}, coarse {coarse}");
            }

            // Wheel / pinch between clicks cancels a pending group double-click.
            for (kind, nav) in [
                ("wheel", Event::Wheel(crate::gesture::Wheel {
                    at: inside, dx: 0., dy: 0., ctrl: false, shift: false, alt: false, lines: false, precise: false,
                })),
                ("pinch", Event::Pinch { at: inside, delta: 0.0, alt: false }),
            ] {
                let state = core.ui_state(false, false);
                let p1 = crate::gesture::Pointer { at: inside, clicks: 1, ..click };
                core.dispatch(Event::PointerDown(p1), &state);
                core.dispatch(Event::PointerUp(p1), &state);
                core.dispatch(nav, &state);
                let p2 = crate::gesture::Pointer { at: inside, clicks: 2, ..click };
                core.dispatch(Event::PointerDown(p2), &state);
                core.dispatch(Event::PointerUp(p2), &state);
                let mut sel = core.selection.clone();
                sel.sort();
                assert_eq!(sel, vec!["n0"], "{kind} must clear group_click (coarse {coarse})");
            }

            // On desktop, pressing the group's 8px corner handle with clicks=2 resizes instead of editing.
            if !coarse {
                core.selection.clear();
                let corner = [-2. * PAD, -2. * PAD];
                let state = core.ui_state(false, false);
                let first = crate::gesture::Pointer { at: corner, clicks: 1, ..click };
                core.dispatch(Event::PointerDown(first), &state);
                core.dispatch(Event::PointerUp(first), &state);
                let state = core.ui_state(false, false);
                let second = crate::gesture::Pointer { at: corner, clicks: 2, ..click };
                let fx = core.dispatch(Event::PointerDown(second), &state);
                assert!(!fx.iter().any(|e| matches!(e, Effect::BeginEdit(_))), "corner handle should resize, not edit");
                // Drag the background corner outward: the members' frame sits PAD inside it.
                let dragged = crate::gesture::Pointer { at: [corner[0] - 22., corner[1] - 22.], clicks: 2, ..click };
                core.dispatch(Event::PointerMove(dragged), &state);
                core.dispatch(Event::PointerUp(dragged), &state);
                assert!(core.board().unwrap().get("n0").unwrap().width > 40.);
                run(&mut core, Action::Undo);
            }
        }
        core.set_coarse_pointer(false);

        // Double-clicking a grouped video drills in first; the next double-click focuses it and plays it in place.
        let mut vid = library::item("v0", Kind::Video, 500., 100.);
        vid.width = 100.;
        vid.height = 80.;
        let mut cap = library::item("v1", Kind::Rectangle, 500., 200.);
        cap.width = 100.;
        cap.height = 40.;
        core.commit_board(Command::Put { items: vec![vid, cap] });
        core.selection = vec!["v0".into(), "v1".into()];
        run(&mut core, Action::Group);
        core.selection.clear();
        let v_at = [550., 140.];
        let state = core.ui_state(false, false);
        let p1 = crate::gesture::Pointer { at: v_at, clicks: 1, ..click };
        core.dispatch(Event::PointerDown(p1), &state);
        core.dispatch(Event::PointerUp(p1), &state);
        assert_eq!(core.active_media(), None);
        let state = core.ui_state(false, false);
        let p2 = crate::gesture::Pointer { at: v_at, clicks: 2, ..click };
        core.dispatch(Event::PointerDown(p2), &state);
        core.dispatch(Event::PointerUp(p2), &state);
        // A member click selects it alone, so the double-click plays it at once.
        assert_eq!(core.selection(), &["v0".to_owned()][..]);
        assert_eq!(core.active_media(), Some("v0"));
        core.media.active = None;
        core.commit_board(Command::Delete { ids: vec!["v0".into(), "v1".into()] });
        core.selection = vec!["n0".into(), "n1".into(), "n2".into()];

        // First Ungroup peels g2 only: n0+n1 stay in g1, n2 becomes ungrouped.
        run(&mut core, Action::Ungroup);
        let board = core.board().unwrap();
        assert_eq!(board.get("n0").unwrap().group.as_deref(), Some(g1.as_str()));
        assert_eq!(board.get("n1").unwrap().group.as_deref(), Some(g1.as_str()));
        assert_eq!(board.get("n2").unwrap().group, None);
        assert_eq!(board.groups()[&g1].parent, None);
        assert!(!board.groups().contains_key(&g2));

        // Undo restores g2 atomically in one step.
        run(&mut core, Action::Undo);
        let board = core.board().unwrap();
        assert_eq!(board.groups()[&g1].parent.as_deref(), Some(g2.as_str()));
        assert_eq!(board.get("n2").unwrap().group.as_deref(), Some(g2.as_str()));
    }

    #[test]
    fn align_and_distribute() {
        let mut core = setup();
        let original = snapshot(&core);
        run(&mut core, Action::Arrange(Layout::Left));
        assert!(snapshot(&core).iter().all(|n| n.x == 0.));
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
        run(&mut core, Action::Arrange(Layout::DistributeH));
        let nodes = snapshot(&core);
        let gap = |a: usize, b: usize| nodes[b].x - nodes[a].x - nodes[a].width;
        assert!((gap(0, 1) - gap(1, 2)).abs() < 1e-8);
        run(&mut core, Action::Undo);
        run(&mut core, Action::Arrange(Layout::Area));
        let nodes = snapshot(&core);
        assert!((nodes[0].width * nodes[0].height - nodes[2].width * nodes[2].height).abs() < 1e-8);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
    }

    #[test]
    fn arrange_grid_and_pack() {
        let mut core = setup();
        let original = snapshot(&core);
        for layout in [Layout::Grid, Layout::Pack] {
            run(&mut core, Action::Arrange(layout));
            let nodes = snapshot(&core);
            for (i, a) in nodes.iter().enumerate() {
                for b in &nodes[i + 1..] {
                    let (a, b) = (arrange::bounds(a), arrange::bounds(b));
                    assert!(a[0] + a[2] <= b[0] || b[0] + b[2] <= a[0]
                        || a[1] + a[3] <= b[1] || b[1] + b[3] <= a[1]);
                }
            }
            run(&mut core, Action::Undo);
            assert_eq!(snapshot(&core), original);
        }
    }

    #[test]
    fn nudge_respects_locked() {
        let mut core = setup();
        let mut locked = core.board().unwrap().get("n1").unwrap().clone();
        locked.locked = true;
        let original = vec![snapshot(&core)[0].clone(), locked.clone(), snapshot(&core)[2].clone()];
        core.board = Some(Board::from_items("G1", original.clone(), 42).unwrap());
        for (dx, dy) in [(1, 0), (0, -10)] {
            run(&mut core, Action::Nudge(dx, dy));
            assert_eq!(core.board().unwrap().get("n1"), Some(&locked));
            let moved = core.board().unwrap().get("n0").unwrap();
            assert_eq!((moved.x, moved.y), (original[0].x + dx as f64, original[0].y + dy as f64));
            run(&mut core, Action::Undo);
            assert_eq!(snapshot(&core), original);
        }
    }

    #[test]
    fn paste_uses_read_clipboard_at_cursor_or_view_centre() {
        let mut core = setup();
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &Default::default());

        // Cmd+V (mod+v) and Edit -> Paste both emit Effect::ReadClipboard and paste at view centre.
        let state = core.ui_state(false, false);
        let fx = core.dispatch(Event::Key(crate::keys::parse("mod+v").unwrap()), &state);
        assert_eq!(fx, vec![Effect::ReadClipboard]);
        let fx = core.dispatch(Event::Paste("Centre note".into()), &state);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        let centre_item = core.board().unwrap().get(&core.selection[0]).unwrap().clone();
        assert!((centre_item.x + centre_item.width / 2. - 500.).abs() < 1.0);
        assert!((centre_item.y + centre_item.height / 2. - 400.).abs() < 1.0);

        let fx = core.dispatch(
            Event::Ui(crate::ui::Panel::MainMenu, "menu:edit:paste".into(), crate::ui::Value::Click),
            &state,
        );
        assert!(fx.contains(&Effect::ReadClipboard), "{fx:?}");

        // Right-click -> Paste emits Effect::ReadClipboard and pastes at the right-click cursor.
        let state = core.ui_state(false, false);
        core.dispatch(
            Event::Ui(crate::ui::Panel::ContextMenu, "ctx:open:180,260".into(), crate::ui::Value::Click),
            &state,
        );
        let state = core.ui_state(false, false);
        let fx = core.dispatch(
            Event::Ui(crate::ui::Panel::ContextMenu, "ctx:paste".into(), crate::ui::Value::Click),
            &state,
        );
        assert!(fx.contains(&Effect::ReadClipboard), "{fx:?}");
        let fx = core.dispatch(Event::Paste("Cursor note".into()), &state);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        let cursor_item = core.board().unwrap().get(&core.selection[0]).unwrap().clone();
        assert!((cursor_item.x + cursor_item.width / 2. - 180.).abs() < 1.0);
        assert!((cursor_item.y + cursor_item.height / 2. - 260.).abs() < 1.0);

        // Context menu paste also targets pasted images at the cursor.
        let state = core.ui_state(false, false);
        core.dispatch(
            Event::Ui(crate::ui::Panel::ContextMenu, "ctx:open:740,120".into(), crate::ui::Value::Click),
            &state,
        );
        let state = core.ui_state(false, false);
        let fx = core.dispatch(
            Event::Ui(crate::ui::Panel::ContextMenu, "ctx:paste".into(), crate::ui::Value::Click),
            &state,
        );
        assert!(fx.contains(&Effect::ReadClipboard), "{fx:?}");
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(20, 10).write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        let fx = core.dispatch(
            Event::File { purpose: "paste".into(), name: "pasted.png".into(), bytes: cursor.into_inner() },
            &state,
        );
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        let pasted_img = core.board().unwrap().get(&core.selection[0]).unwrap();
        assert!((pasted_img.x + pasted_img.width / 2. - 740.).abs() < 1.0);
        assert!((pasted_img.y + pasted_img.height / 2. - 120.).abs() < 1.0);
    }

    #[test]
    fn cross_board_paste_copies_asset_metadata_and_blob() {
        let (mut core, _, _) = library::tests::setup();
        library::tests::successful(library::create(&mut core, "Board A", ""));
        let png = {
            let img = image::RgbaImage::from_pixel(32, 18, image::Rgba([20, 120, 220, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        library::tests::successful(library::file(&mut core, "add-media", "hero.png", png.clone()));
        let orig_id = core.selection[0].clone();
        let asset_hash = core.board().unwrap().get(&orig_id).unwrap().asset.clone().unwrap();
        let mut resized = core.board().unwrap().get(&orig_id).unwrap().clone();
        resized.width = 100.0;
        resized.height = 60.0;
        core.commit_board(Command::Put { items: vec![resized] });
        core.selection = vec![orig_id];
        let copied = copy(&mut core, false)
            .into_iter()
            .find_map(|e| match e {
                Effect::CopyRich { text, .. } | Effect::CopyImage { text, .. } => Some(text),
                _ => None,
            })
            .unwrap();

        library::tests::successful(library::create(&mut core, "Board B", ""));
        let state = core.ui_state(false, false);
        library::tests::successful(core.dispatch(Event::Paste(copied), &state));
        let pasted_id = core.selection[0].clone();
        assert!(core.library.assets.contains_key(&asset_hash));
        assert_eq!(library::blob(&core, &asset_hash).as_deref(), Some(png.as_slice()));

        let state = core.ui_state(false, false);
        library::tests::successful(core.dispatch(Event::Run(crate::action::Action::RawSize), &state));
        let raw = core.board().unwrap().get(&pasted_id).unwrap();
        assert_eq!((raw.width, raw.height), (32.0, 18.0));
    }

    fn batch_setup(nodes: Vec<Node>) -> Core {
        let (mut core, _, _) = library::tests::setup();
        library::tests::successful(library::create(&mut core, "Batch", ""));
        let ids = nodes.iter().map(|n| n.id.clone()).collect();
        core.board = Some(Board::from_items("Batch", nodes, 42).unwrap());
        core.selection = ids;
        core
    }

    fn click_panel(core: &mut Core, panel: crate::ui::Panel, id: &str) {
        let state = core.ui_state(false, false);
        let fx = core.dispatch(Event::Ui(panel, id.into(), crate::ui::Value::Click), &state);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
    }

    #[test]
    fn batch_rotate_and_reset_rotation_skip_non_images_one_undo() {
        let img = library::item("img", Kind::Image, 0., 0.);
        let mut gif = library::item("gif", Kind::Gif, 200., 0.);
        gif.flip_x = true;
        let mut rect = library::item("rect", Kind::Rectangle, 400., 0.);
        rect.rotation = 45.0;
        let mut note = library::item("note", Kind::Note, 600., 0.);
        note.rotation = 15.0;
        let mut locked = library::item("locked", Kind::Image, 800., 0.);
        locked.locked = true;
        locked.rotation = 30.0;
        let mut core = batch_setup(vec![img, gif, rect, note, locked]);
        let original = snapshot(&core);

        // Rotate 90° right via keyboard shortcut (alt+]) touches only unlocked Image/Gif in one undo step.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(crate::keys::parse("alt+]").unwrap()), &state);
        let b = core.board().unwrap();
        assert_eq!(b.get("img").unwrap().rotation, 90.0);
        assert_eq!(b.get("gif").unwrap().rotation, 90.0);
        assert_eq!(b.get("rect").unwrap().rotation, 45.0);
        assert_eq!(b.get("note").unwrap().rotation, 15.0);
        assert_eq!(b.get("locked").unwrap().rotation, 30.0);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);

        // Rotate 90° left via selection bar, then Reset rotation via context menu (preserving flip_x).
        click_panel(&mut core, crate::ui::Panel::Selection, "sel:rotate-left");
        assert_eq!(core.board().unwrap().get("img").unwrap().rotation, -90.0);
        assert_eq!(core.board().unwrap().get("gif").unwrap().rotation, -90.0);
        let after_left = snapshot(&core);
        click_panel(&mut core, crate::ui::Panel::ContextMenu, "ctx:reset-rotation");
        let b = core.board().unwrap();
        assert_eq!(b.get("img").unwrap().rotation, 0.0);
        assert_eq!(b.get("gif").unwrap().rotation, 0.0);
        assert!(b.get("gif").unwrap().flip_x);
        assert_eq!(b.get("rect").unwrap().rotation, 45.0);
        assert_eq!(b.get("note").unwrap().rotation, 15.0);
        assert_eq!(b.get("locked").unwrap().rotation, 30.0);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), after_left);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
    }

    #[test]
    fn batch_grayscale_and_pixel_sharp_unify_skip_non_images_one_undo() {
        let mut img = library::item("img", Kind::Image, 0., 0.);
        img.grayscale = true;
        let mut gif = library::item("gif", Kind::Gif, 200., 0.);
        gif.nearest = true;
        let rect = library::item("rect", Kind::Rectangle, 400., 0.);
        let mut locked = library::item("locked", Kind::Image, 600., 0.);
        locked.locked = true;
        let mut core = batch_setup(vec![img, gif, rect, locked]);
        let original = snapshot(&core);

        // Mixed grayscale unifies ON in one step, then OFF in one step; non-image & locked stay untouched.
        click_panel(&mut core, crate::ui::Panel::ContextMenu, "ctx:grayscale");
        let b = core.board().unwrap();
        assert!(b.get("img").unwrap().grayscale && b.get("gif").unwrap().grayscale);
        assert!(!b.get("rect").unwrap().grayscale && !b.get("locked").unwrap().grayscale);
        let all_gray = snapshot(&core);
        click_panel(&mut core, crate::ui::Panel::Selection, "sel:grayscale");
        let b = core.board().unwrap();
        assert!(!b.get("img").unwrap().grayscale && !b.get("gif").unwrap().grayscale);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), all_gray);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);

        // Mixed pixel-art sharp unifies ON then OFF in single undo steps.
        click_panel(&mut core, crate::ui::Panel::ContextMenu, "ctx:pixel-sharp");
        let b = core.board().unwrap();
        assert!(b.get("img").unwrap().nearest && b.get("gif").unwrap().nearest);
        assert!(!b.get("rect").unwrap().nearest && !b.get("locked").unwrap().nearest);
        let all_sharp = snapshot(&core);
        click_panel(&mut core, crate::ui::Panel::Selection, "sel:pixel-sharp");
        let b = core.board().unwrap();
        assert!(!b.get("img").unwrap().nearest && !b.get("gif").unwrap().nearest);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), all_sharp);
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
    }

    #[test]
    fn reset_crop_menu_enables_full_image_shaped_crops() {
        use crate::ui::{Panel, Widget};
        use ref_editor::CropShape;

        let mut image = library::item("img", Kind::Image, 0., 0.);
        image.crop_shape = CropShape::Ellipse;
        let other = library::item("other", Kind::Image, 300., 0.);
        for items in [vec![image.clone()], vec![image.clone(), other]] {
            let mut core = batch_setup(items);
            click_panel(&mut core, Panel::ContextMenu, "ctx:open:10,10");
            let menu = core.panel(Panel::ContextMenu).unwrap();
            let reset = menu.find("ctx:reset-crop").unwrap();
            assert!(matches!(reset.widget, Widget::Button { disabled: false, .. }));
            click_panel(&mut core, Panel::ContextMenu, "ctx:reset-crop");
            assert_eq!(core.board().unwrap().get("img").unwrap().crop_shape, CropShape::Rect);
        }
    }

    #[test]
    fn batch_reset_crop_and_raw_size_skip_non_images_one_undo() {
        let mut img = library::item("img", Kind::Image, 100., 100.);
        img.width = 100.; img.height = 80.;
        img.crop = Some([0.1, 0.1, 0.5, 0.5]);
        img.asset = Some("a".repeat(64));
        let mut gif = library::item("gif", Kind::Gif, 300., 100.);
        gif.width = 60.; gif.height = 60.;
        gif.crop = Some([0.2, 0.0, 0.6, 0.8]);
        gif.asset = Some("b".repeat(64));
        let mut rect = library::item("rect", Kind::Rectangle, 500., 100.);
        rect.width = 50.; rect.height = 50.;
        let mut locked = library::item("locked", Kind::Image, 700., 100.);
        locked.width = 90.; locked.height = 90.;
        locked.locked = true;
        locked.crop = Some([0.1, 0.1, 0.5, 0.5]);
        locked.asset = Some("c".repeat(64));
        let mut core = batch_setup(vec![img, gif, rect, locked]);
        for (hash, w, h) in [("a", 320., 240.), ("b", 128., 64.), ("c", 200., 200.)] {
            let id = hash.repeat(64);
            core.library.assets.insert(id.clone(), library::Asset {
                id, name: format!("{hash}.png"), mime: "image/png".into(), size: 1024,
                width: w, height: h, duration: None, poster: None, storage: "local".into(),
                dhash: None, animated: false,
            });
        }
        let original = snapshot(&core);

        click_panel(&mut core, crate::ui::Panel::ContextMenu, "ctx:reset-crop");
        let b = core.board().unwrap();
        assert_eq!(b.get("img").unwrap().crop, None);
        assert_eq!(b.get("gif").unwrap().crop, None);
        assert_eq!(b.get("rect").unwrap().crop, None);
        assert!(b.get("locked").unwrap().crop.is_some());
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);

        click_panel(&mut core, crate::ui::Panel::ContextMenu, "ctx:raw-size");
        let b = core.board().unwrap();
        let r_img = b.get("img").unwrap();
        let r_gif = b.get("gif").unwrap();
        assert_eq!((r_img.width, r_img.height), (320., 240.));
        assert_eq!((r_img.x + r_img.width / 2., r_img.y + r_img.height / 2.), (150., 140.));
        assert_eq!((r_gif.width, r_gif.height), (128., 64.));
        assert_eq!((r_gif.x + r_gif.width / 2., r_gif.y + r_gif.height / 2.), (330., 130.));
        assert_eq!((b.get("rect").unwrap().width, b.get("rect").unwrap().height), (50., 50.));
        assert_eq!((b.get("locked").unwrap().width, b.get("locked").unwrap().height), (90., 90.));
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
    }

    #[test]
    fn batch_match_size_normalizes_to_first_image_skips_non_images_one_undo() {
        // Leading Rectangle must be ignored when picking the first-selected anchor image.
        let mut rect = library::item("rect", Kind::Rectangle, 0., 0.);
        rect.width = 500.; rect.height = 500.;
        let mut img1 = library::item("img1", Kind::Image, 0., 0.);
        img1.width = 200.; img1.height = 100.;
        let mut gif2 = library::item("gif2", Kind::Gif, 300., 50.);
        gif2.width = 100.; gif2.height = 200.;
        let mut img3 = library::item("img3", Kind::Image, 500., 0.);
        img3.width = 50.; img3.height = 100.;
        let mut locked = library::item("locked", Kind::Image, 700., 0.);
        locked.width = 300.; locked.height = 300.;
        locked.locked = true;
        let mut core = batch_setup(vec![rect, img1, gif2, img3, locked]);
        let original = snapshot(&core);

        // Multi-image context menu exposes grouped batch sections.
        click_panel(&mut core, crate::ui::Panel::ContextMenu, "ctx:open:50,50");
        let menu = core.panel(crate::ui::Panel::ContextMenu).unwrap();
        for id in ["ctx:flip-h", "ctx:rotate-left", "ctx:reset-rotation", "ctx:grayscale",
            "ctx:pixel-sharp", "ctx:reset-crop", "ctx:raw-size", "ctx:match-width", "ctx:match-height", "ctx:match-area"] {
            assert!(menu.find(id).is_some(), "missing {id} in multi-image context menu");
        }

        // Match width -> anchor img1 width = 200.
        click_panel(&mut core, crate::ui::Panel::ContextMenu, "ctx:match-width");
        let b = core.board().unwrap();
        assert_eq!((b.get("img1").unwrap().width, b.get("img1").unwrap().height), (200., 100.));
        assert_eq!((b.get("gif2").unwrap().width, b.get("gif2").unwrap().height), (200., 400.));
        assert_eq!((b.get("gif2").unwrap().x + 100., b.get("gif2").unwrap().y + 200.), (350., 150.));
        assert_eq!((b.get("img3").unwrap().width, b.get("img3").unwrap().height), (200., 400.));
        assert_eq!((b.get("rect").unwrap().width, b.get("rect").unwrap().height), (500., 500.));
        assert_eq!((b.get("locked").unwrap().width, b.get("locked").unwrap().height), (300., 300.));
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);

        // Match height via selection bar -> anchor img1 height = 100.
        click_panel(&mut core, crate::ui::Panel::Selection, "sel:match-height");
        let b = core.board().unwrap();
        assert_eq!((b.get("gif2").unwrap().width, b.get("gif2").unwrap().height), (50., 100.));
        assert_eq!((b.get("img3").unwrap().width, b.get("img3").unwrap().height), (50., 100.));
        assert_eq!((b.get("rect").unwrap().width, b.get("rect").unwrap().height), (500., 500.));
        assert_eq!((b.get("locked").unwrap().width, b.get("locked").unwrap().height), (300., 300.));
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);

        // Match area -> anchor img1 area = 20000; gif2 already 20000; img3 (50x100) doubles to 100x200.
        click_panel(&mut core, crate::ui::Panel::ContextMenu, "ctx:match-area");
        let b = core.board().unwrap();
        assert!((b.get("img3").unwrap().width - 100.).abs() < 1e-6);
        assert!((b.get("img3").unwrap().height - 200.).abs() < 1e-6);
        assert_eq!((b.get("gif2").unwrap().width, b.get("gif2").unwrap().height), (100., 200.));
        assert_eq!((b.get("rect").unwrap().width, b.get("rect").unwrap().height), (500., 500.));
        assert_eq!((b.get("locked").unwrap().width, b.get("locked").unwrap().height), (300., 300.));
        run(&mut core, Action::Undo);
        assert_eq!(snapshot(&core), original);
    }
}

/// Wrap the unlocked selection in an undoable frame using its rotated world bounds.
pub fn wrap_selection(core: &mut crate::Core) -> Vec<crate::Effect> {
    let Some(board) = &mut core.board else { return Vec::new() };
    let items: Vec<_> = core.selection.iter().filter_map(|id| board.get(id)).filter(|n| !n.locked).collect();
    if items.is_empty() { return Vec::new(); }
    let boxes: Vec<_> = items.iter().map(|n| crate::arrange::bounds(n)).collect();
    let l = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
    let t = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
    let r = boxes.iter().map(|b| b[0]+b[2]).fold(f64::NEG_INFINITY, f64::max);
    let b = boxes.iter().map(|b| b[1]+b[3]).fold(f64::NEG_INFINITY, f64::max);
    let z = items.iter().map(|n| n.z).fold(f64::INFINITY, f64::min);
    let pad = f64::from(crate::theme::MULTI_INSET) / core.camera.zoom;
    let mut frame = crate::tool::place(crate::tool::Tool::Frame, [(l+r)/2., (t+b)/2.], core.camera.zoom, 0).expect("frame tool");
    frame.id = board.new_id(); frame.x = l-pad; frame.y = t-pad;
    frame.width = r-l+pad*2.; frame.height = b-t+pad*2.; frame.z = z-1.;
    core.commit_board(Command::Put { items: vec![frame] })
}

// ---- v2 entry points (docs/plans/2026-12-02-v2.md §2.1 / §4). ----

/// Reparent one item under `new_parent_id` (or root when `None`), refusing cycles.
pub fn reparent(board: &Board, child_id: &str, new_parent_id: Option<&str>) -> Option<Command> {
    let mut child = board.get(child_id)?.clone();
    if let Some(pid) = new_parent_id {
        if board.get(pid).is_none() || crate::doc::is_item_descendant(board, pid, child_id) {
            return None;
        }
    }
    let next_parent = new_parent_id.map(str::to_owned);
    if child.parent_id == next_parent {
        return None;
    }
    child.parent_id = next_parent;
    Some(Command::Put { items: vec![child] })
}

/// Pure helper: parent `ids[1..]` to `ids[0]` (`studio:parents`), skipping locked items and cycles.
pub fn parent(board: &Board, ids: &[String]) -> Option<Command> {
    if ids.len() < 2 {
        return None;
    }
    let parent_id = &ids[0];
    if board.get(parent_id).is_none() {
        return None;
    }
    let mut updated = Vec::new();
    let mut seen = HashSet::from([parent_id.as_str()]);
    for child_id in &ids[1..] {
        if !seen.insert(child_id.as_str()) {
            continue;
        }
        let Some(child) = board.get(child_id) else { continue };
        if child.locked || crate::doc::is_item_descendant(board, parent_id, child_id) {
            continue;
        }
        if child.parent_id.as_deref() != Some(parent_id.as_str()) {
            let mut next = child.clone();
            next.parent_id = Some(parent_id.clone());
            updated.push(next);
        }
    }
    (!updated.is_empty()).then_some(Command::Put { items: updated })
}

/// `Action::ParentItems` (`P`): parent selected items (`selection[1..]`) to the first selected item.
pub fn parent_items(core: &mut crate::Core) -> Vec<crate::Effect> {
    if crate::sync::read_only(core) {
        return vec![crate::Effect::Error(
            crate::i18n::tr("You can view this board but not edit it.").into_owned(),
        )];
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    if core.selection.len() < 2 {
        return vec![
            crate::Effect::Notice(
                crate::i18n::tr("Select at least 2 items to parent.").into_owned(),
            ),
            crate::Effect::View,
        ];
    }
    let Some(command) = parent(board, &core.selection) else {
        return vec![
            crate::Effect::Notice(
                crate::i18n::tr("Cannot parent an item to its own descendant.").into_owned(),
            ),
            crate::Effect::View,
        ];
    };
    let mut effects = core.commit_board(command);
    if !effects.contains(&crate::Effect::View) {
        effects.push(crate::Effect::View);
    }
    effects
}

/// `RenameSelection` (`F2`): rename the selected item or group in the Layers hierarchy (`#89`).
pub fn rename_selection(core: &mut crate::Core) -> Vec<crate::Effect> {
    if !core.caps.edit || crate::sync::read_only(core) || core.editing_text {
        return Vec::new();
    }
    crate::panels::layers::begin_rename_selection(core)
}

/// `ToggleGroupLock`: lock or unlock the selected group (`#84`).
pub fn toggle_group_lock(core: &mut crate::Core) -> Vec<crate::Effect> {
    if !core.caps.edit || crate::sync::read_only(core) {
        return vec![crate::Effect::Error(
            crate::i18n::tr("You can view this board but not edit it.").into_owned(),
        )];
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let mut group_ids: BTreeSet<String> = BTreeSet::new();
    // The hierarchy's group, else the selected group itself (a nested child locks the child, not its root).
    let selected_group = crate::panels::layers::selected_group_id(core)
        .map(str::to_owned)
        .or_else(|| core.selected_group_members().map(|(group, _)| group.to_owned()))
        .filter(|gid| board.groups().contains_key(gid));
    if let Some(gid) = selected_group {
        group_ids.insert(gid);
    } else {
        let mut all_selected_in_one_outer = None;
        if core.selection.len() >= 2
            && let Some(first) = board.get(&core.selection[0])
            && let Some(root) = board.item_outermost_group(first)
            && core
                .selection
                .iter()
                .filter_map(|id| board.get(id))
                .all(|n| board.item_outermost_group(n) == Some(root))
        {
            all_selected_in_one_outer = Some(root.to_owned());
        }
        if let Some(root) = all_selected_in_one_outer {
            group_ids.insert(root);
        } else {
            for id in &core.selection {
                if board.groups().contains_key(id) {
                    group_ids.insert(id.clone());
                } else if let Some(g) = board.get(id).and_then(|n| n.group.as_deref()) {
                    group_ids.insert(g.to_owned());
                }
            }
        }
    }
    let existing: Vec<(String, Group)> = group_ids
        .into_iter()
        .filter_map(|gid| board.groups().get(&gid).cloned().map(|g| (gid, g)))
        .collect();
    if existing.is_empty() {
        return Vec::new();
    }
    let next_locked = !existing.iter().all(|(_, g)| g.locked);
    let groups: BTreeMap<String, Group> = existing
        .into_iter()
        .map(|(gid, mut g)| {
            g.locked = next_locked;
            (gid, g)
        })
        .collect();
    let mut effects = core.commit_board(Command::PutGroups { groups });
    if !effects.contains(&crate::Effect::View) {
        effects.push(crate::Effect::View);
    }
    effects
}

#[cfg(test)]
mod v2_hierarchy_tests {
    use super::*;
    use crate::{Effect, Event, action::Action, library, settings::Value};

    #[test]
    fn parent_items_sets_parent_prevents_cycles_and_ungroup_unparents() {
        let (mut core, _, _) = library::tests::setup();
        let a = library::item("a", Kind::Image, 0., 0.);
        let b = library::item("b", Kind::Image, 200., 0.);
        let c = library::item("c", Kind::Note, 220., 20.);
        core.board = Some(Board::from_items("P", vec![a, b, c], 1).unwrap());

        core.selection = vec!["a".into(), "b".into(), "c".into()];
        let fx = parent_items(&mut core);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))));
        let board = core.board().unwrap();
        assert_eq!(board.get("b").unwrap().parent_id.as_deref(), Some("a"));
        assert_eq!(board.get("c").unwrap().parent_id.as_deref(), Some("a"));

        // Attempting to parent `a` to its child `b` is rejected without mutating `a`.
        core.selection = vec!["b".into(), "a".into()];
        let fx = parent_items(&mut core);
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))));
        assert_eq!(core.board().unwrap().get("a").unwrap().parent_id, None);

        // Ungroup unparents `b` cleanly and Undo restores it.
        core.selection = vec!["b".into()];
        let fx = group(&mut core, true);
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))));
        assert_eq!(core.board().unwrap().get("b").unwrap().parent_id, None);
        assert_eq!(core.board().unwrap().get("c").unwrap().parent_id.as_deref(), Some("a"));
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().get("b").unwrap().parent_id.as_deref(), Some("a"));
    }

    #[test]
    fn paste_remaps_parent_id_and_respects_auto_parent_pasted_notes() {
        let (mut core, _, _) = library::tests::setup();
        let parent = library::item("p", Kind::Image, 0., 0.);
        let mut child = library::item("c", Kind::Note, 20., 20.);
        child.parent_id = Some("p".into());
        core.board = Some(Board::from_items("Paste", vec![parent, child], 1).unwrap());

        // Copy both parent and child, then paste: pasted child points to pasted parent.
        core.selection = vec!["p".into(), "c".into()];
        let payload = copy(&mut core, false)
            .into_iter()
            .find_map(|e| match e {
                Effect::CopyRich { text, .. } | Effect::CopyImage { text, .. } => Some(text),
                _ => None,
            })
            .unwrap();
        library::tests::successful(paste(&mut core, &payload));
        assert_eq!(core.selection.len(), 2);
        let board = core.board().unwrap();
        let pasted_p = core.selection.iter().find(|id| board.get(id).unwrap().kind == Kind::Image).unwrap();
        let pasted_c = core.selection.iter().find(|id| board.get(id).unwrap().kind == Kind::Note).unwrap();
        assert_ne!(pasted_p, "p");
        assert_eq!(board.get(pasted_c).unwrap().parent_id.as_deref(), Some(pasted_p.as_str()));

        // With `autoParentPastedNotes` enabled, pasting plain text while `p` is selected parents it to `p`.
        core.dispatch(Event::Set("autoParentPastedNotes".into(), Value::Bool(true)), &Default::default());
        core.selection = vec!["p".into()];
        library::tests::successful(paste(&mut core, "Attached pasted note"));
        let note_id = core.selection[0].clone();
        assert_eq!(core.board().unwrap().get(&note_id).unwrap().parent_id.as_deref(), Some("p"));
    }

    #[test]
    fn groups_locked_by_default_and_toggle_group_lock() {
        let (mut core, _, _) = library::tests::setup();
        let a = library::item("a", Kind::Image, 0., 0.);
        let b = library::item("b", Kind::Image, 200., 0.);
        core.board = Some(Board::from_items("Locks", vec![a, b], 1).unwrap());
        core.selection = vec!["a".into(), "b".into()];

        group(&mut core, false);
        let gid = core.board().unwrap().get("a").unwrap().group.clone().unwrap();
        assert!(!core.board().unwrap().groups()[&gid].locked, "groups default unlocked (PureRef)");

        let st = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ToggleGroupLock), &st);
        assert!(core.board().unwrap().groups()[&gid].locked);
        core.dispatch(Event::Run(Action::ToggleGroupLock), &st);
        assert!(!core.board().unwrap().groups()[&gid].locked);

        // Opting into `groupsLockedByDefault` still locks newly created groups.
        core.dispatch(Event::Set("groupsLockedByDefault".into(), crate::settings::Value::Bool(true)), &st);
        let c = library::item("c", Kind::Image, 400., 0.);
        let d = library::item("d", Kind::Image, 600., 0.);
        core.commit_board(Command::Put { items: vec![c, d] });
        core.selection = vec!["c".into(), "d".into()];
        group(&mut core, false);
        let gid2 = core.board().unwrap().get("c").unwrap().group.clone().unwrap();
        assert!(core.board().unwrap().groups()[&gid2].locked);
    }

    #[test]
    fn nudge_and_rotate_propagate_to_unselected_descendants() {
        let mut p = library::item("p", Kind::Image, 100., 100.);
        p.width = 200.;
        p.height = 100.;
        let mut c = library::item("c", Kind::Note, 250., 140.);
        c.width = 40.;
        c.height = 20.;
        c.parent_id = Some("p".into());
        let board = Board::from_items("Xform", vec![p, c], 1).unwrap();

        let Command::Put { items } = nudge(&board, &["p".into()], 15, -10).unwrap() else {
            panic!("expected put");
        };
        let moved_c = items.iter().find(|n| n.id == "c").unwrap();
        assert_eq!((moved_c.x, moved_c.y), (265., 130.));

        let Command::Put { items } = rotate_images(&board, &["p".into()], 90.0).unwrap() else {
            panic!("expected put");
        };
        let rot_c = items.iter().find(|n| n.id == "c").unwrap();
        // Parent center is (200, 150); child center (270, 150) rotated +90° lands at (200, 220).
        assert!((rot_c.x + rot_c.width / 2. - 200.).abs() < 1e-6);
        assert!((rot_c.y + rot_c.height / 2. - 220.).abs() < 1e-6);
        assert!((rot_c.rotation - 90.0).abs() < 1e-6);
    }

    #[test]
    fn frame_nudge_carries_contained_unlocked_items_only() {
        let mut f = library::item("f", Kind::Frame, 0., 0.);
        f.width = 400.;
        f.height = 300.;
        let mut a = library::item("a", Kind::Note, 20., 20.);
        a.width = 50.;
        a.height = 50.;
        let mut locked = a.clone();
        locked.id = "l".into();
        locked.locked = true;
        let mut out = a.clone();
        out.id = "o".into();
        out.x = 380.;
        let board = Board::from_items("F", vec![f, a, locked, out], 1).unwrap();
        let Command::Put { items } = nudge(&board, &["f".into()], 10, 5).unwrap() else { panic!("put") };
        let by = |id: &str| items.iter().find(|n| n.id == id);
        assert_eq!((by("f").unwrap().x, by("a").unwrap().x, by("a").unwrap().y), (10., 30., 25.));
        assert!(by("l").is_none() && by("o").is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn duplicate_selection_copies_link_status_verified_and_rebuilds_paths() {
        use crate::linked_images::{LinkEntry, LinkStatus, LinksFile, StoredPath, write_links};
        let (mut core, _, _) = library::tests::setup();
        core.set_capabilities(crate::Capabilities::all());
        library::tests::successful(library::create(&mut core, "Dup", ""));
        let board_id = core.board_id.clone().unwrap();
        let path = std::env::temp_dir().join(format!("miref-dup-link-{}.png", std::process::id()));
        let hash = "a".repeat(64);
        let preview = "b".repeat(64);
        let src_binding = "0123456789abcdef-1".to_owned();
        let mut node = library::item("img", Kind::Image, 0.0, 0.0);
        node.asset = Some(hash.clone());
        node.linked_image = Some(ref_editor::LinkedImage {
            for_asset: hash.clone(),
            preview: preview.clone(),
            binding: src_binding.clone(),
        });
        core.board.as_mut().unwrap().commit(Command::Put { items: vec![node] }).unwrap();
        let mut file = LinksFile::default();
        file.links.insert(src_binding.clone(), LinkEntry {
            item: "img".into(),
            asset: hash.clone(),
            preview,
            name: "dup.png".into(),
            path: StoredPath::from_path(&path),
            size: 123,
            mtime: 456,
        });
        write_links(core.store.as_ref(), &board_id, &file).unwrap();
        core.linked.board_id = Some(board_id);
        core.linked.file = file;
        core.linked.status.insert(src_binding.clone(), LinkStatus::Ok);
        core.linked.verified.insert(src_binding.clone(), (123, 456));
        core.selection = vec!["img".into()];
        let Some(Command::Put { items }) = duplicate_selection(&mut core).unwrap() else {
            panic!("expected duplicated item");
        };
        assert_eq!(items.len(), 1);
        let new_binding = items[0].linked_image.as_ref().unwrap().binding.clone();
        assert_ne!(new_binding, src_binding);
        assert_eq!(core.linked.status.get(&new_binding), Some(&LinkStatus::Ok));
        assert_eq!(core.linked.verified.get(&new_binding), Some(&(123, 456)));
    }
}
