//! Cross-board copy of a selection: an immutable snapshot plus one atomic placement command.
//!
//! The snapshot owns no GUI or mutable [`Core`] state, so a desktop transfer worker can carry it
//! across threads while it stages the original blobs; the destination session alone commits it
//! through [`commit`], which is the `Core`-level entry point beside the pure [`apply`] helper.
//! Unlike [`super::paste`], nothing here decodes, re-encodes or resamples media: the copied items
//! keep their original asset hashes.
//!
//! Placement keeps the grabbed selection at the same on-screen size. One world scale factor
//! `s = min(source_zoom, 0.9 * vw / sel_w, 0.9 * vh / sel_h) / target_zoom` (see
//! [`crate::media::transfer_scale`]) is applied about the mapped grab point, so notes, vectors and
//! deliberately resized thumbnails land at their grabbed size instead of their native pixels.
use crate::doc::Board;
use crate::library;
use crate::media;
use crate::text;
use crate::{Core, Effect};
use ref_editor::{Command, Group, Kind, Node, ShapeKind};
use std::collections::{BTreeMap, BTreeSet};

/// Largest world coordinate, side or text box [`ref_editor::validate`] accepts.
const MAX_EXTENT: f64 = 1e8;
/// Smallest positive side kept when scaling, so an item stays valid.
const MIN_SIDE: f64 = 1e-6;
/// Largest stroke width [`ref_editor::validate`] accepts.
const MAX_STROKE: f64 = 4096.0;
/// Smallest positive font size kept, matching [`ref_editor::validate`].
const MIN_FONT_SIZE: f64 = 1e-6;
/// Largest font size [`ref_editor::validate`] accepts.
const MAX_FONT_SIZE: f64 = 4096.0;
/// Smallest positive text scale kept, matching [`ref_editor::validate`].
const MIN_TEXT_SCALE: f64 = 1e-6;
/// Largest text scale [`ref_editor::validate`] accepts.
const MAX_TEXT_SCALE: f64 = 1e6;
/// Largest corner radius [`ref_editor::validate`] accepts.
const MAX_CORNER_RADIUS: f64 = 2048.0;
/// Smallest table cell side [`ref_editor::validate`] accepts.
const MIN_CELL: f64 = 1.0;
/// Largest table cell side [`ref_editor::validate`] accepts.
const MAX_CELL: f64 = 1e6;

/// One original media blob referenced by a selection, with its poster blob when the asset has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaRef {
    /// Content hash (BLAKE3) of the original bytes.
    pub hash: String,
    /// Content hash of the poster blob, when the asset has one.
    pub poster: Option<String>,
}

#[derive(Clone, Default)]
struct LinkedSources(Vec<crate::linked_images::OriginalSource>);

impl std::fmt::Debug for LinkedSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkedSources").field("count", &self.0.len()).finish()
    }
}

/// Immutable copy of a selection, ready to be applied on another board.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// Library id of the board the items came from, when it is a library board.
    pub source_board: Option<String>,
    /// Camera zoom of the source board when the selection was grabbed.
    pub source_zoom: f64,
    /// World bounding box `[x, y, w, h]` of the selected items, rotation included.
    pub bounds: [f64; 4],
    /// Grab point as a screen-space offset from the bounds' minimum corner (world delta × `source_zoom`).
    pub grab_offset: [f64; 2],
    /// Selected items in source stacking order, with connector ends that point outside the
    /// selection baked into their stored segment and unbound.
    pub items: Vec<Node>,
    /// Every ancestor group of the selected items, the whole parent chain included, so the target
    /// can rebuild the hierarchy with fresh IDs.
    pub groups: BTreeMap<String, Group>,
    /// Unique originals behind `items`, each with its poster hash, sorted by hash.
    pub assets: Vec<MediaRef>,
    /// Catalogue records of every hash in [`Self::assets`] (originals and posters), so the target
    /// keeps natural size, MIME, duration and perceptual hash even when the source tab is gone.
    pub asset_meta: BTreeMap<String, library::Asset>,
    linked_sources: LinkedSources,
    max_file_bytes: u64,
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        self.source_board == other.source_board
            && self.source_zoom == other.source_zoom
            && self.bounds == other.bounds
            && self.grab_offset == other.grab_offset
            && self.items == other.items
            && self.groups == other.groups
            && self.assets == other.assets
            && self.asset_meta.len() == other.asset_meta.len()
            && self
                .asset_meta
                .iter()
                .all(|(hash, asset)| other.asset_meta.get(hash).is_some_and(|other| same_asset(asset, other)))
    }
}

/// Compare two catalogue records field by field (`library::Asset` does not derive `PartialEq`).
fn same_asset(a: &library::Asset, b: &library::Asset) -> bool {
    a.id == b.id
        && a.name == b.name
        && a.mime == b.mime
        && a.size == b.size
        && a.width == b.width
        && a.height == b.height
        && a.duration == b.duration
        && a.poster == b.poster
        && a.storage == b.storage
        && a.dhash == b.dhash
}

impl Snapshot {
    /// Read this selection's authorized originals before publishing any destination blobs.
    pub fn read_linked_originals(
        &self, store: &dyn crate::Store, cancelled: impl Fn() -> bool,
    ) -> anyhow::Result<BTreeMap<String, Vec<u8>>> {
        if self.linked_sources.0.is_empty() { return Ok(BTreeMap::new()); }
        let job = crate::linked_images::OriginalsJob {
            job: 0,
            board_id: self.source_board.clone().unwrap_or_default(),
            purpose: crate::linked_images::OriginalsPurpose::Embed,
            items: self.linked_sources.0.clone(),
            max_file_bytes: self.max_file_bytes,
        };
        let result = crate::linked_images::import::read_originals(&job, store, cancelled)
            .ok_or_else(|| anyhow::anyhow!("Transfer cancelled"))?;
        anyhow::ensure!(result.failed.is_empty(), "{}", result.failed.into_iter()
            .map(|failure| failure.message).collect::<Vec<_>>().join("\n"));
        Ok(result.read.into_iter().map(|(_, hash, bytes)| (hash, bytes)).collect())
    }

    /// World scale this snapshot takes on a target board at `target_zoom`.
    pub fn scale(&self, target_zoom: f64, viewport: [f64; 4]) -> f64 {
        media::transfer_scale(
            self.source_zoom,
            [self.bounds[2], self.bounds[3]],
            viewport,
            target_zoom,
        )
    }

    /// Grab point in source world coordinates.
    fn grab(&self) -> Option<[f64; 2]> {
        let zoom = self.source_zoom;
        if !(zoom.is_finite() && zoom > 0.0) {
            return None;
        }
        Some([
            self.bounds[0] + self.grab_offset[0] / zoom,
            self.bounds[1] + self.grab_offset[1] / zoom,
        ])
    }
}

/// Snapshot the current selection for a cross-board copy.
///
/// `grab` is the pointer in canvas-local logical points at the moment the drag started (the shell
/// converts native window points to logical client points once, DPR included). Returns `None` when
/// no board is open or the selection holds no committed items.
pub fn snapshot(core: &Core, grab: [f64; 2]) -> Option<Snapshot> {
    let board = core.board.as_ref()?;
    let selected: BTreeSet<&str> = core.selection.iter().map(String::as_str).collect();
    if selected.is_empty() {
        return None;
    }
    // Committed state in stacking order: a live move preview must never travel as if it were final.
    let mut items: Vec<Node> = Vec::new();
    for item in board.items() {
        if !selected.contains(item.id.as_str()) {
            continue;
        }
        if let Some(committed) = board.committed(&item.id) {
            items.push(committed.clone());
        }
    }
    if items.is_empty() {
        return None;
    }
    let cam = core.shown_camera();
    let zoom = if cam.zoom.is_finite() && cam.zoom > 0.0 {
        cam.zoom
    } else {
        1.0
    };
    let copied: BTreeSet<String> = items.iter().map(|item| item.id.clone()).collect();
    bake_dangling_connectors(board, &copied, zoom, &mut items);
    let bounds = selection_bounds(&items, zoom)?;
    let world = cam.to_world(grab);
    let groups = ancestor_groups(board, &items);
    let (assets, asset_meta) = media_refs(core, &items);
    let linked_sources = items.iter().filter_map(|item| {
        let link = item.linked_image.as_ref()?;
        (item.asset.as_deref() == Some(&link.for_asset)).then(|| {
            crate::linked_images::carry::original_source(core, core.board_id.as_deref().unwrap_or_default(), item, link)
        })
    }).collect();
    Some(Snapshot {
        source_board: core.board_id.clone(),
        source_zoom: zoom,
        bounds,
        grab_offset: [
            (world[0] - bounds[0]) * zoom,
            (world[1] - bounds[1]) * zoom,
        ],
        assets,
        asset_meta,
        items,
        groups,
        linked_sources: LinkedSources(linked_sources),
        max_file_bytes: core.media_limits.max_file_bytes,
    })
}

/// Build the one command that places `snapshot` on `target` at the world point `anchor` (the
/// pointer at release, already converted to target world coordinates).
///
/// Fresh item and group IDs are allocated on the target, nested group parents and connector
/// bindings are remapped, items keep their relative stacking order above the target's content and
/// internal connectors are re-resolved against the target zoom. Returns `None` for an empty or
/// invalid snapshot; the editor validates and commits the whole bundle as one undo step.
pub fn apply(
    snapshot: &Snapshot,
    target: &mut Board,
    target_zoom: f64,
    viewport: [f64; 4],
    anchor: [f64; 2],
) -> Option<Command> {
    if snapshot.items.is_empty()
        || !(target_zoom.is_finite() && target_zoom > 0.0)
        || !anchor.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let grab = snapshot.grab()?;
    let scale = snapshot.scale(target_zoom, viewport);
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    // How much smaller the grabbed selection lands on screen when the viewport cap shrinks it;
    // 1.0 when it lands at the grabbed size.
    let screen_scale = scale * target_zoom / snapshot.source_zoom;
    let mut ids: BTreeMap<String, String> = BTreeMap::new();
    for item in &snapshot.items {
        ids.entry(item.id.clone()).or_insert_with(|| super::fresh_id(target));
    }
    if ids.len() != snapshot.items.len() {
        return None;
    }
    let mut group_ids: BTreeMap<String, String> = BTreeMap::new();
    for id in snapshot.groups.keys() {
        group_ids.insert(id.clone(), super::fresh_id(target));
    }
    let base = target.committed_max_z();
    let mut placed = Vec::with_capacity(snapshot.items.len());
    for (index, source) in snapshot.items.iter().enumerate() {
        let mut item = source.clone();
        item.linked_image = None;
        item.id = ids[&source.id].clone();
        item.group = source.group.as_ref().and_then(|id| group_ids.get(id).cloned());
        item.start_binding = source.start_binding.as_ref().and_then(|id| ids.get(id).cloned());
        item.end_binding = source.end_binding.as_ref().and_then(|id| ids.get(id).cloned());
        item.parent_id = source
            .parent_id
            .as_ref()
            .and_then(|id| ids.get(id).cloned())
            .filter(|pid| pid != &item.id);
        item.x = (anchor[0] + (item.x - grab[0]) * scale).clamp(-MAX_EXTENT, MAX_EXTENT);
        item.y = (anchor[1] + (item.y - grab[1]) * scale).clamp(-MAX_EXTENT, MAX_EXTENT);
        scale_node_geometry(&mut item, scale);
        // A screen-sized label keeps its pixels; only a viewport cap shrinks it with the rest.
        if item.keep_screen_size && screen_scale < 1.0 - 1e-9 {
            shrink_screen_size(&mut item, screen_scale);
        }
        item.z = base + 1.0 + index as f64;
        placed.push(item);
    }
    // Re-resolve connectors whose ends travel with them, at the target's screen-space gap.
    let by_id: BTreeMap<String, Node> = placed
        .iter()
        .filter(|item| item.kind != Kind::Connector)
        .map(|item| (item.id.clone(), text::on_screen(item, target_zoom).into_owned()))
        .collect();
    let gap = crate::markup::connector_gap(target_zoom);
    for item in &mut placed {
        if item.kind != Kind::Connector
            || (item.start_binding.is_none() && item.end_binding.is_none())
        {
            continue;
        }
        let from = item.start_binding.as_deref().and_then(|id| by_id.get(id));
        let to = item.end_binding.as_deref().and_then(|id| by_id.get(id));
        *item = crate::markup::resolve_connector_node(item, from, to, gap);
    }
    let groups = snapshot
        .groups
        .iter()
        .map(|(id, group)| {
            let mut next = group.clone();
            next.parent = group.parent.as_ref().and_then(|id| group_ids.get(id).cloned());
            (group_ids[id].clone(), next)
        })
        .collect();
    Some(Command::PutBundle { groups, items: placed })
}

/// Commit a snapshot onto the open board as one undo step.
///
/// This is the [`Core`]-level entry point a desktop shell calls after it has staged the blobs: it
/// refuses a board that cannot take a drop, closes an open crop-scale undo group, commits one
/// [`Command::PutBundle`] through the normal [`Core::commit_board`] path (save flag, autoplay and
/// sync pruning included), merges the copied catalogue metadata into the target `assets.json`,
/// selects the new items and returns the effects the shell needs. A refused commit leaves the
/// board, the catalogue and the selection untouched, so a retry cannot half-deliver a transfer.
pub fn commit(
    core: &mut Core,
    snapshot: &Snapshot,
    target_zoom: f64,
    viewport: [f64; 4],
    anchor: [f64; 2],
) -> Result<Vec<Effect>, String> {
    if core.board.is_none() {
        return Err(crate::i18n::tr("No board is open.").into_owned());
    }
    if !core.accepts_drop() {
        return Err(crate::i18n::tr("You can view this board but not edit it.").into_owned());
    }
    let Some(command) = core
        .board
        .as_mut()
        .and_then(|board| apply(snapshot, board, target_zoom, viewport, anchor))
    else {
        return Err(crate::i18n::tr("Could not prepare the drop. Try again.").into_owned());
    };
    let placed: Vec<String> = match &command {
        Command::PutBundle { items, .. } => items.iter().map(|item| item.id.clone()).collect(),
        _ => Vec::new(),
    };
    core.end_crop_scale_group();
    let mut effects = core.commit_board(command);
    if let Some(message) = effects.iter().find_map(|effect| match effect {
        Effect::Error(message) => Some(message.clone()),
        _ => None,
    }) {
        return Err(message);
    }
    // Only a committed bundle merges its catalogue: a rejected transfer leaves no metadata behind.
    let mut added = Vec::new();
    for (hash, asset) in &snapshot.asset_meta {
        if core.library.assets.contains_key(hash) {
            continue;
        }
        core.library.assets.insert(hash.clone(), asset.clone());
        added.push(hash.clone());
    }
    if !added.is_empty() {
        core.library.dirty = true;
        if let Err(error) = library::flush_assets(core) {
            effects.push(Effect::Error(error.to_string()));
        }
        if let Some(board) = core.board_id.clone()
            && crate::sync::is_shared_board(core, &board)
        {
            for hash in &added {
                crate::sync::note_pending_upload(core, &board, hash);
            }
        }
    }
    core.selection = placed;
    effects.push(Effect::Selection);
    if !effects.contains(&Effect::View) {
        // The new items and selection are on screen now, so overlays and the canvas redraw once.
        effects.push(Effect::View);
    }
    Ok(effects)
}

/// Scale every world-length field of `node` once by `s`, keeping the item valid.
///
/// `width`, `height`, `stroke_width`, path `points`, table `columns`/`heights` and an explicit
/// `corner_radius` scale; a rounded rectangle or ellipse without one materialises
/// `16 * s`. Every scaled field is clamped to the range [`ref_editor::validate`] accepts, so a
/// bundle placed across two extreme camera zooms still commits. Text follows the way MiRef draws
/// it: note, text and shape layouts keep `font_size`, `text_box` and `text_format` in unscaled item
/// coordinates and the whole layout is multiplied by `text_scale`, so only `text_scale` scales. A
/// table or chip draws its label from `font_size` at identity, so that one scales instead.
/// A `keep_screen_size` item stores its box in screen pixels (the zoom is divided out when it is
/// drawn), so nothing on it scales here. Normalised fields (`crop`, `crop_mask`, `tail`,
/// `pressures`, `adjust`) and `line_height` (a ratio) are left alone.
pub fn scale_node_geometry(node: &mut Node, s: f64) {
    if !(s.is_finite() && s > 0.0) || node.keep_screen_size {
        return;
    }
    node.width = scaled(node.width, s, MIN_SIDE, MAX_EXTENT);
    node.height = scaled(node.height, s, MIN_SIDE, MAX_EXTENT);
    node.stroke_width = scaled(node.stroke_width, s, 0.0, MAX_STROKE);
    for point in &mut node.points {
        point[0] = scaled(point[0], s, -MAX_EXTENT, MAX_EXTENT);
        point[1] = scaled(point[1], s, -MAX_EXTENT, MAX_EXTENT);
    }
    if let Some(table) = &mut node.table {
        for width in &mut table.columns {
            *width = scaled(*width, s, MIN_CELL, MAX_CELL);
        }
        for height in &mut table.heights {
            *height = scaled(*height, s, MIN_CELL, MAX_CELL);
        }
    }
    if let Some(radius) = &mut node.corner_radius {
        *radius = scaled(*radius, s, 0.0, MAX_CORNER_RADIUS);
    } else if rounded_shape(node) {
        node.corner_radius = Some(scaled(
            crate::markup::DEFAULT_CORNER_RADIUS,
            s,
            0.0,
            MAX_CORNER_RADIUS,
        ));
    }
    match node.kind {
        Kind::Table | Kind::Chip => {
            node.font_size = scaled(node.font_size, s, MIN_FONT_SIZE, MAX_FONT_SIZE)
        }
        _ => {
            let base = if node.text_scale > 0.0 { node.text_scale } else { 1.0 };
            node.text_scale = scaled(base, s, MIN_TEXT_SCALE, MAX_TEXT_SCALE);
        }
    }
}

/// One scaled value clamped to `min..=max`, so a cross-zoom copy always passes `validate`.
fn scaled(value: f64, s: f64, min: f64, max: f64) -> f64 {
    let next = value * s;
    if next.is_finite() { next.clamp(min, max) } else { value.clamp(min, max) }
}

/// Whether the item draws with a rounded-rectangle corner radius.
fn rounded_shape(node: &Node) -> bool {
    matches!(node.kind, Kind::Rectangle | Kind::Ellipse)
        && crate::markup::resolved_shape(node) == ShapeKind::RoundedRect
}

/// Shrink a `keep_screen_size` item's screen-pixel box, stroke and text scale by `ratio` when a
/// viewport cap makes the whole copied selection land smaller than it was grabbed.
fn shrink_screen_size(node: &mut Node, ratio: f64) {
    if !(ratio.is_finite() && ratio > 0.0 && ratio < 1.0) {
        return;
    }
    node.width = scaled(node.width, ratio, MIN_SIDE, MAX_EXTENT);
    node.height = scaled(node.height, ratio, MIN_SIDE, MAX_EXTENT);
    node.stroke_width = scaled(node.stroke_width, ratio, 0.0, MAX_STROKE);
    let base = if node.text_scale > 0.0 { node.text_scale } else { 1.0 };
    node.text_scale = scaled(base, ratio, MIN_TEXT_SCALE, MAX_TEXT_SCALE);
}

/// Union of the selected items' rotated world bounds as `[x, y, w, h]`, as they are drawn at `zoom`
/// (a `keep_screen_size` item occupies its screen-pixel box divided by the zoom).
fn selection_bounds(items: &[Node], zoom: f64) -> Option<[f64; 4]> {
    let mut min = [f64::INFINITY, f64::INFINITY];
    let mut max = [f64::NEG_INFINITY, f64::NEG_INFINITY];
    for item in items {
        let shown = text::on_screen(item, zoom);
        let [x, y, w, h] = crate::arrange::bounds(&shown);
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            continue;
        }
        min = [min[0].min(x), min[1].min(y)];
        max = [max[0].max(x + w), max[1].max(y + h)];
    }
    if !(min[0].is_finite() && min[1].is_finite() && max[0].is_finite() && max[1].is_finite()) {
        return None;
    }
    Some([min[0], min[1], max[0] - min[0], max[1] - min[1]])
}

/// Every ancestor group record of the selected items, walked through `parent`.
fn ancestor_groups(board: &Board, items: &[Node]) -> BTreeMap<String, Group> {
    let board_groups = board.groups();
    let mut groups = BTreeMap::new();
    for item in items {
        let mut cur = item.group.as_deref();
        let mut seen = BTreeSet::new();
        while let Some(id) = cur {
            if !seen.insert(id) {
                break;
            }
            let Some(group) = board_groups.get(id) else {
                // An implicit group ID (older boards and partial collaborative undo) carries no
                // record but must still travel, or the target would drop the grouping.
                groups.entry(id.to_owned()).or_insert_with(Group::default);
                break;
            };
            groups.insert(id.to_owned(), group.clone());
            cur = group.parent.as_deref();
        }
    }
    groups
}

/// Unique originals behind the selected items, with their posters, plus the catalogue record of
/// every original and poster hash, sorted by hash.
fn media_refs(
    core: &Core,
    items: &[Node],
) -> (Vec<MediaRef>, BTreeMap<String, library::Asset>) {
    let mut refs: BTreeMap<String, MediaRef> = BTreeMap::new();
    let mut meta = BTreeMap::new();
    for item in items {
        let Some(hash) = item.asset.as_deref().filter(|hash| library::valid_blob_hash(hash)) else {
            continue;
        };
        let poster = core
            .library
            .assets
            .get(hash)
            .and_then(|asset| asset.poster.clone())
            .filter(|poster| library::valid_blob_hash(poster));
        for id in std::iter::once(hash).chain(poster.as_deref()) {
            if let Some(asset) = core.library.assets.get(id) {
                meta.insert(id.to_owned(), asset.clone());
            }
        }
        refs.entry(hash.to_owned()).or_insert_with(|| MediaRef {
            hash: hash.to_owned(),
            poster,
        });
    }
    (refs.into_values().collect(), meta)
}

/// Bake connector ends bound to items outside the copied set so the copied line stays where it was.
fn bake_dangling_connectors(
    board: &Board,
    copied: &BTreeSet<String>,
    source_zoom: f64,
    items: &mut [Node],
) {
    let gap = crate::markup::connector_gap(source_zoom);
    for item in items.iter_mut() {
        if item.kind != Kind::Connector {
            continue;
        }
        let start_copied = item.start_binding.as_deref().is_some_and(|id| copied.contains(id));
        let end_copied = item.end_binding.as_deref().is_some_and(|id| copied.contains(id));
        if start_copied && end_copied {
            continue;
        }
        // Resolve against both live endpoints at the source zoom — screen-sized items included — so a
        // copied line never keeps a stored end committed at an older zoom.
        let shown = |id: &str| {
            board
                .committed(id)
                .map(|node| text::on_screen(node, source_zoom).into_owned())
        };
        let from = item.start_binding.as_deref().and_then(shown);
        let to = item.end_binding.as_deref().and_then(shown);
        *item = crate::markup::resolve_connector_node(item, from.as_ref(), to.as_ref(), gap);
        if !start_copied {
            item.start_binding = None;
        }
        if !end_copied {
            item.end_binding = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library;
    use ref_editor::{Cell, Table, TextFormat, TextPara, TextRun};

    const VIEW: [f64; 4] = [0.0, 0.0, 1600.0, 1200.0];

    fn node(id: &str, kind: Kind, x: f64, y: f64, w: f64, h: f64, z: f64) -> Node {
        let mut node = library::item(id, kind, x, y);
        node.width = w;
        node.height = h;
        node.z = z;
        node
    }

    fn core_with(items: Vec<Node>, zoom: f64, viewport: [f64; 4]) -> Core {
        let (mut core, _, _) = library::tests::setup();
        core.board = Some(Board::from_items("Source", items, 42).unwrap());
        core.camera.zoom = zoom;
        core.camera.x = 0.0;
        core.camera.y = 0.0;
        core.viewport = viewport;
        core
    }

    fn target_board() -> Board {
        Board::from_items("Target", vec![library::item("existing", Kind::Rectangle, -500.0, -500.0)], 7)
            .unwrap()
    }

    fn target_core() -> Core {
        core_with(vec![library::item("existing", Kind::Rectangle, -500.0, -500.0)], 1.0, VIEW)
    }

    fn asset(hash: &str, name: &str, width: f64, height: f64) -> library::Asset {
        library::Asset {
            id: hash.into(),
            name: name.into(),
            mime: "image/png".into(),
            size: 10,
            width,
            height,
            duration: None,
            poster: None,
            storage: String::new(),
            dhash: None,
            animated: false,
        }
    }

    fn bundle(command: Command) -> (BTreeMap<String, Group>, Vec<Node>) {
        match command {
            Command::PutBundle { groups, items } => (groups, items),
            other => panic!("expected PutBundle, got {other:?}"),
        }
    }

    fn place(
        snapshot: &Snapshot,
        target: &mut Board,
        zoom: f64,
        viewport: [f64; 4],
        anchor: [f64; 2],
    ) -> (BTreeMap<String, Group>, Vec<Node>) {
        bundle(apply(snapshot, target, zoom, viewport, anchor).expect("a placement command"))
    }

    #[test]
    fn notes_keep_their_world_size_at_the_same_zoom() {
        let mut first = node("note-a", Kind::Note, 1000.0, 500.0, 200.0, 150.0, 1.0);
        first.text = "one".into();
        let mut second = node("note-b", Kind::Note, 1300.0, 500.0, 200.0, 150.0, 2.0);
        second.text = "two".into();
        let mut core = core_with(vec![first, second], 0.25, VIEW);
        core.selection = vec!["note-a".into(), "note-b".into()];
        // Grab the first note 100 x 75 into it.
        let grab = [(1000.0 + 100.0) * 0.25, (500.0 + 75.0) * 0.25];
        let snap = snapshot(&core, grab).expect("snapshot");
        assert_eq!(snap.bounds, [1000.0, 500.0, 500.0, 150.0]);
        assert_eq!(snap.source_zoom, 0.25);
        let mut target = target_board();
        let (groups, items) = place(&snap, &mut target, 0.25, VIEW, [1100.0, 575.0]);
        assert!(groups.is_empty());
        assert_eq!(items.len(), 2);
        let a = items.iter().find(|n| n.text == "one").unwrap();
        let b = items.iter().find(|n| n.text == "two").unwrap();
        assert_eq!((a.width, a.height), (200.0, 150.0));
        assert_eq!((a.x, a.y), (1000.0, 500.0));
        assert_eq!((b.x, b.y), (1300.0, 500.0));
        // Stacking order survives, above the target's own content.
        assert!(b.z > a.z && a.z > 0.0);
    }

    #[test]
    fn a_one_to_one_image_lands_at_its_grabbed_screen_size_at_half_zoom() {
        let hash = "a".repeat(64);
        let mut image = node("photo", Kind::Image, 0.0, 0.0, 200.0, 150.0, 1.0);
        image.asset = Some(hash.clone());
        let mut core = core_with(vec![image], 1.0, VIEW);
        core.selection = vec!["photo".into()];
        let snap = snapshot(&core, [100.0, 75.0]).expect("snapshot");
        assert_eq!(snap.assets, vec![MediaRef { hash: hash.clone(), poster: None }]);
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 0.5, VIEW, [0.0, 0.0]);
        assert_eq!((items[0].width, items[0].height), (400.0, 300.0));
        assert_eq!(items[0].asset.as_deref(), Some(hash.as_str()));
    }

    #[test]
    fn a_drop_lands_the_grabbed_point_at_the_release_point_on_screen() {
        let mut note = node("note", Kind::Note, 1000.0, 500.0, 200.0, 150.0, 1.0);
        note.text = "carry".into();
        let mut source = core_with(vec![note], 0.5, VIEW);
        source.selection = vec!["note".into()];
        // Grab the middle of the note: world (1100, 575) is client (550, 287.5) at the source zoom.
        let grab = source.camera.to_screen([1100.0, 575.0]);
        let snap = snapshot(&source, grab).expect("snapshot");

        // A tab-switch drop resolves the release client through the TARGET board's camera (zoomed,
        // panned and mirrored here), not the source board's.
        let camera = crate::camera::Camera { x: 320.0, y: 210.0, zoom: 0.75, flip_x: true };
        let release = [880.0, 460.0];
        let anchor = camera.to_world(release);
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, camera.zoom, VIEW, anchor);
        let dropped = items.iter().find(|n| n.text == "carry").expect("the note travelled");
        let centre = [dropped.x + dropped.width / 2.0, dropped.y + dropped.height / 2.0];
        for (got, want) in centre.iter().zip(anchor) {
            assert!((got - want).abs() < 1e-9, "grabbed point {centre:?} != anchor {anchor:?}");
        }
        for (got, want) in camera.to_screen(centre).iter().zip(release) {
            assert!((got - want).abs() < 1e-9, "the release point is not under the pointer");
        }
    }

    #[test]
    fn a_selection_larger_than_the_view_caps_at_ninety_percent() {
        let mut image = node("photo", Kind::Image, 0.0, 0.0, 200.0, 150.0, 1.0);
        image.asset = Some("c".repeat(64));
        let mut core = core_with(vec![image], 1.0, VIEW);
        core.selection = vec!["photo".into()];
        let snap = snapshot(&core, [100.0, 75.0]).expect("snapshot");
        let mut target = target_board();
        // min(1.0, 0.9 * 100 / 200, 0.9 * 80 / 150) / 0.5 = 0.9.
        let (_, items) = place(&snap, &mut target, 0.5, [0.0, 0.0, 100.0, 80.0], [0.0, 0.0]);
        assert_eq!((items[0].width, items[0].height), (180.0, 135.0));
    }

    #[test]
    fn a_resized_thumbnail_scales_from_its_stored_box_not_its_native_pixels() {
        let hash = "b".repeat(64);
        let mut thumb = node("thumb", Kind::Image, 0.0, 0.0, 320.0, 180.0, 1.0);
        thumb.asset = Some(hash.clone());
        let mut core = core_with(vec![thumb], 1.0, VIEW);
        core.library.assets.insert(
            hash.clone(),
            library::Asset {
                id: hash.clone(),
                name: "4k.png".into(),
                mime: "image/png".into(),
                size: 10,
                width: 3840.0,
                height: 2160.0,
                duration: None,
                poster: Some("d".repeat(64)),
                storage: String::new(),
                dhash: None,
                animated: false,
            },
        );
        core.selection = vec!["thumb".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        assert_eq!(snap.assets[0].poster.as_deref(), Some("d".repeat(64).as_str()));
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 0.5, VIEW, [0.0, 0.0]);
        assert_eq!(
            (items[0].width, items[0].height),
            (640.0, 360.0),
            "a resized thumbnail keeps its stored box, not the asset's native pixels"
        );
    }

    #[test]
    fn table_rows_columns_and_cell_text_scale_with_the_item() {
        let mut table = node("table", Kind::Table, 0.0, 0.0, 300.0, 100.0, 1.0);
        table.table = Some(Table {
            columns: vec![100.0, 200.0],
            heights: vec![40.0, 60.0],
            rows: vec![
                vec![Cell { text: "a".into(), fill: None }, Cell { text: "b".into(), fill: None }],
                vec![Cell { text: "c".into(), fill: None }, Cell { text: "d".into(), fill: None }],
            ],
            header_row: false,
            header_col: false,
        });
        table.font_size = 16.0;
        let mut core = core_with(vec![table], 1.0, VIEW);
        core.selection = vec!["table".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 0.5, VIEW, [0.0, 0.0]);
        let table = items[0].table.as_ref().unwrap();
        assert_eq!(table.columns, vec![200.0, 400.0]);
        assert_eq!(table.heights, vec![80.0, 120.0]);
        assert_eq!((items[0].width, items[0].height), (600.0, 200.0));
        // A table draws its cells at `font_size` without the text-scale transform, so that scales.
        assert_eq!(items[0].font_size, 32.0);
        assert_eq!(items[0].text_scale, 1.0);
    }

    #[test]
    fn chip_labels_scale_with_their_font_size() {
        let mut chip = node("chip", Kind::Chip, 0.0, 0.0, 100.0, 21.4, 1.0);
        chip.text = "#tag".into();
        chip.font_size = 11.0;
        let mut core = core_with(vec![chip], 1.0, VIEW);
        core.selection = vec!["chip".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 0.5, VIEW, [0.0, 0.0]);
        assert_eq!((items[0].width, items[0].height), (200.0, 42.8));
        assert_eq!(items[0].font_size, 22.0);
        assert_eq!(items[0].text_scale, 1.0);
    }

    #[test]
    fn rounded_rectangles_materialise_a_scaled_radius() {
        let mut default = node("rounded", Kind::Rectangle, 0.0, 0.0, 100.0, 50.0, 1.0);
        default.rounded = true;
        default.name = "default".into();
        let mut explicit = node("explicit", Kind::Rectangle, 200.0, 0.0, 100.0, 50.0, 2.0);
        explicit.rounded = true;
        explicit.corner_radius = Some(20.0);
        explicit.name = "explicit".into();
        let mut shaped = node("shaped", Kind::Rectangle, 400.0, 0.0, 100.0, 50.0, 3.0);
        shaped.shape = Some(ShapeKind::RoundedRect);
        shaped.name = "shaped".into();
        let mut photo = node("photo", Kind::Image, 600.0, 0.0, 100.0, 50.0, 4.0);
        photo.rounded = true;
        photo.name = "photo".into();
        let mut core = core_with(vec![default, explicit, shaped, photo], 1.0, VIEW);
        core.selection = vec!["rounded".into(), "explicit".into(), "shaped".into(), "photo".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 0.5, VIEW, [0.0, 0.0]);
        let radius = |name: &str| items.iter().find(|n| n.name == name).unwrap().corner_radius;
        assert_eq!(radius("default"), Some(32.0));
        assert_eq!(radius("explicit"), Some(40.0));
        // A parametric rounded rectangle carries the default radius even without the flag.
        assert_eq!(radius("shaped"), Some(32.0));
        // Only bounded shapes use a corner radius; a rounded image must stay without the key.
        assert_eq!(radius("photo"), None);
    }

    /// Rich text with a real wrap box, so layout, formatting and line breaks are all exercised.
    fn styled_text(id: &str, x: f64, z: f64) -> Node {
        let mut text = node(id, Kind::Note, x, 0.0, 200.0, 100.0, z);
        text.text = "Selection transfer keeps every line break where the author left it.".into();
        text.font_size = 22.0;
        text.text_scale = 1.5;
        text.text_box = Some([120.0, 0.0]);
        text.text_format = Some(TextFormat {
            runs: vec![TextRun {
                len: text.text.chars().count() as u32,
                size: 22.0,
                color: "#ffffff".into(),
                bold: false,
                italic: false,
                underline: false,
                strike: false,
                font: "Inter".into(),
                weight: 400,
                spacing: 1.0,
                highlight: None,
            }],
            paras: vec![TextPara { align: 0, top: 2.0, bottom: 3.0, indent: 4.0, line_height: 1.2 }],
            padding: [8.0, 4.0],
        });
        crate::text::fit(&mut text);
        text
    }

    #[test]
    fn screen_size_labels_keep_their_stored_screen_pixels() {
        let mut label = styled_text("label", 0.0, 1.0);
        label.keep_screen_size = true;
        let body = styled_text("body", 400.0, 2.0);
        let (label_box, label_scale) = ((label.width, label.height), label.text_scale);
        let (body_box, body_scale) = ((body.width, body.height), body.text_scale);
        let mut core = core_with(vec![label, body], 1.0, VIEW);
        core.selection = vec!["label".into(), "body".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 0.5, VIEW, [0.0, 0.0]);
        let label = items.iter().find(|n| n.keep_screen_size).unwrap();
        // A label stores its box in screen pixels, so the zoom never changes them.
        assert_eq!((label.width, label.height), label_box);
        assert_eq!(label.text_scale, label_scale);
        assert_eq!((label.font_size, label.text_box), (22.0, Some([120.0, 0.0])));
        let format = label.text_format.as_ref().unwrap();
        assert_eq!((format.runs[0].size, format.runs[0].spacing), (22.0, 1.0));
        assert_eq!(format.padding, [8.0, 4.0]);
        let body = items.iter().find(|n| !n.keep_screen_size).unwrap();
        assert_eq!((body.width, body.height), (body_box.0 * 2.0, body_box.1 * 2.0));
        // Text metrics stay in unscaled item coordinates; only the layout scale doubles.
        assert_eq!((body.font_size, body.text_scale), (22.0, body_scale * 2.0));
        assert_eq!(body.text_box, Some([120.0, 0.0]));
        let format = body.text_format.as_ref().unwrap();
        assert_eq!((format.runs[0].size, format.runs[0].spacing), (22.0, 1.0));
        assert_eq!((format.paras[0].top, format.paras[0].bottom, format.paras[0].indent), (2.0, 3.0, 4.0));
        assert_eq!(format.paras[0].line_height, 1.2);
        assert_eq!(format.padding, [8.0, 4.0]);
        // The drawn box still matches the unscaled text layout times its scale.
        assert!((crate::text::layout(body).width * body.text_scale - body.width).abs() < 1e-9);
    }

    #[test]
    fn rich_text_scales_once_and_keeps_its_wrapping() {
        let note = styled_text("note", 0.0, 1.0);
        let before = crate::text::layout(&note);
        let (note_width, note_scale, note_font) = (note.width, note.text_scale, note.font_size);
        // On-screen font pixels on the source board (source_zoom = 1).
        let source_px = note_font * note_scale;
        assert!(before.fragments.len() > 1, "the fixture must wrap");
        let mut core = core_with(vec![note], 1.0, VIEW);
        core.selection = vec!["note".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 0.5, VIEW, [0.0, 0.0]);
        let placed = &items[0];
        // s = 2.0: the box doubles and the text is drawn twice as large, but the unscaled layout is
        // untouched, so line breaks never move and text cannot grow by s twice.
        assert_eq!((placed.width, placed.font_size, placed.text_box), (note_width * 2.0, note_font, Some([120.0, 0.0])));
        assert_eq!(placed.text_scale, note_scale * 2.0);
        let after = crate::text::layout(placed);
        assert_eq!(after.fragments.len(), before.fragments.len());
        assert!((after.width - before.width).abs() < 1e-9);
        assert!((after.width * placed.text_scale - placed.width).abs() < 1e-9);
        // On-screen font pixels are preserved: 22 * 1.5 at zoom 1 = 22 * 3 at zoom 0.5.
        assert!((placed.font_size * placed.text_scale * 0.5 - source_px).abs() < 1e-9);
    }

    #[test]
    fn a_keep_screen_size_selection_is_measured_as_it_is_drawn() {
        let mut label = node("label", Kind::Note, 1000.0, 500.0, 200.0, 100.0, 1.0);
        label.keep_screen_size = true;
        let mut core = core_with(vec![label], 2.0, VIEW);
        core.selection = vec!["label".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        // At zoom 2 the stored 200 x 100 screen pixels are 100 x 50 world units.
        assert_eq!(snap.bounds, [1000.0, 500.0, 100.0, 50.0]);
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 0.5, VIEW, [1000.0, 500.0]);
        assert_eq!((items[0].width, items[0].height), (200.0, 100.0));
    }

    #[test]
    fn a_viewport_capped_transfer_shrinks_screen_size_labels() {
        let mut label = node("label", Kind::Note, 0.0, 0.0, 200.0, 150.0, 1.0);
        label.keep_screen_size = true;
        label.text_scale = 1.5;
        label.stroke_width = 2.0;
        let mut core = core_with(vec![label], 1.0, VIEW);
        core.selection = vec!["label".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        // min(1.0, 0.9 * 100 / 200, 0.9 * 80 / 150) / 0.5 = 0.9, so the copy is 45% of its screen
        // size; a label has to follow the cap or it would not look like part of the selection.
        let (_, items) = place(&snap, &mut target, 0.5, [0.0, 0.0, 100.0, 80.0], [0.0, 0.0]);
        assert!((items[0].width - 90.0).abs() < 1e-9 && (items[0].height - 67.5).abs() < 1e-9);
        assert!((items[0].text_scale - 0.675).abs() < 1e-9);
        assert!((items[0].stroke_width - 0.9).abs() < 1e-9);
    }

    #[test]
    fn a_connector_copied_without_its_target_bakes_the_free_end() {
        let mut boxed = node("target", Kind::Rectangle, 400.0, -50.0, 100.0, 100.0, 1.0);
        boxed.z = 1.0;
        let mut line = node("line", Kind::Connector, 0.0, -10.0, 400.0, 20.0, 2.0);
        line.points = vec![[0.0, 10.0], [400.0, 10.0]];
        line.end_binding = Some("target".into());
        let mut core = core_with(vec![boxed.clone(), line.clone()], 1.0, VIEW);
        core.selection = vec!["line".into()];
        let snap = snapshot(&core, [200.0, 0.0]).expect("snapshot");
        assert_eq!(snap.items.len(), 1);
        assert_eq!(snap.items[0].end_binding, None);
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 1.0, VIEW, [200.0, 0.0]);
        let end = crate::markup::connector_endpoint_world(&items[0], 1);
        assert!((end[0] - 396.0).abs() < 0.5, "the baked end keeps its clipped place: {end:?}");

        // Both ends copied together keep their bindings, remapped to the target's fresh IDs.
        let mut core = core_with(vec![boxed, line], 1.0, VIEW);
        core.selection = vec!["line".into(), "target".into()];
        let snap = snapshot(&core, [200.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        let (_, items) = place(&snap, &mut target, 1.0, VIEW, [200.0, 0.0]);
        let copied_box = items.iter().find(|n| n.kind == Kind::Rectangle).unwrap();
        let copied_line = items.iter().find(|n| n.kind == Kind::Connector).unwrap();
        assert_eq!(copied_line.start_binding, None);
        assert_eq!(copied_line.end_binding.as_deref(), Some(copied_box.id.as_str()));
        let end = crate::markup::connector_endpoint_world(copied_line, 1);
        assert!((end[0] - (copied_box.x - 4.0)).abs() < 0.5);
    }

    #[test]
    fn a_connector_bakes_against_a_screen_sized_box_as_drawn() {
        let mut boxed = node("target", Kind::Rectangle, 400.0, -50.0, 100.0, 50.0, 1.0);
        boxed.keep_screen_size = true;
        let mut line = node("line", Kind::Connector, 0.0, 10.0, 420.0, 20.0, 2.0);
        line.points = vec![[0.0, 10.0], [420.0, 10.0]];
        line.start_binding = Some("target".into());
        let mut core = core_with(vec![boxed, line], 2.0, VIEW);
        core.selection = vec!["line".into()];
        let snap = snapshot(&core, [200.0, 0.0]).expect("snapshot");
        assert_eq!(snap.items[0].start_binding, None);
        let start = crate::markup::connector_endpoint_world(&snap.items[0], 0);
        // At zoom 2 the box draws at 400..450 x -50..-25, so the line leaves its drawn bottom edge;
        // the stored screen box (400..500 x -50..0) would bake the end near y = 0 instead.
        assert!(start[0] > 400.0 && start[0] < 450.0, "{start:?}");
        assert!(start[1] < -15.0 && start[1] > -30.0, "{start:?}");
        let end = crate::markup::connector_endpoint_world(&snap.items[0], 1);
        assert!((end[0] - 420.0).abs() < 1e-9 && (end[1] - 20.0).abs() < 1e-9, "{end:?}");
    }

    #[test]
    fn a_connector_with_one_copied_end_bakes_both_ends_from_the_source() {
        let mut first = node("a", Kind::Rectangle, 0.0, 0.0, 200.0, 100.0, 1.0);
        first.name = "a".into();
        let mut second = node("b", Kind::Rectangle, 400.0, 0.0, 100.0, 100.0, 2.0);
        second.name = "b".into();
        let mut line = node("line", Kind::Connector, -5000.0, -5000.0, 5400.0, 5150.0, 3.0);
        line.points = vec![[0.0, 0.0], [5400.0, 5150.0]];
        line.start_binding = Some("a".into());
        line.end_binding = Some("b".into());
        let mut core = core_with(vec![first, second, line], 1.0, VIEW);
        core.selection = vec!["a".into(), "line".into()];
        let snap = snapshot(&core, [100.0, 50.0]).expect("snapshot");
        let line = snap.items.iter().find(|item| item.kind == Kind::Connector).expect("the copied line");
        assert_eq!(line.end_binding, None);
        assert_eq!(line.start_binding.as_deref(), Some("a"));
        // The copied line is clipped between both live items, not toward the stale stored endpoint.
        let start = crate::markup::connector_endpoint_world(line, 0);
        let end = crate::markup::connector_endpoint_world(line, 1);
        assert!((start[0] - 204.0).abs() < 0.5 && (start[1] - 50.0).abs() < 0.5, "{start:?}");
        assert!((end[0] - 396.0).abs() < 0.5 && (end[1] - 50.0).abs() < 0.5, "{end:?}");
    }

    #[test]
    fn implicit_group_ids_travel_as_anonymous_groups() {
        let mut first = node("a", Kind::Note, 0.0, 0.0, 200.0, 150.0, 1.0);
        first.group = Some("implicit".into());
        let mut second = node("b", Kind::Note, 300.0, 0.0, 200.0, 150.0, 2.0);
        second.group = Some("implicit".into());
        let mut core = core_with(vec![first, second], 1.0, VIEW);
        core.selection = vec!["a".into(), "b".into()];
        let snap = snapshot(&core, [100.0, 75.0]).expect("snapshot");
        assert_eq!(snap.groups["implicit"], Group::default());
        let mut target = target_board();
        let (groups, items) = place(&snap, &mut target, 1.0, VIEW, [0.0, 0.0]);
        let (id, group) = groups.iter().next().expect("one fresh group");
        assert_eq!(group, &Group::default());
        assert!(items.iter().all(|item| item.group.as_deref() == Some(id.as_str())));
        target
            .commit(Command::PutBundle { groups, items })
            .expect("the implicit group commits with the items");
    }

    #[test]
    fn a_cross_zoom_copy_stays_inside_the_editor_limits() {
        // A 28-unit table row at s = 0.025 would be 0.7 and fail validation; it clamps to one unit.
        let mut table = node("table", Kind::Table, 0.0, 0.0, 300.0, 100.0, 1.0);
        table.table = Some(Table {
            columns: vec![28.0],
            heights: vec![28.0],
            rows: vec![vec![Cell { text: "a".into(), fill: None }]],
            header_row: false,
            header_col: false,
        });
        let mut core = core_with(vec![table], 0.05, VIEW);
        core.selection = vec!["table".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        let (groups, items) = place(&snap, &mut target, 2.0, VIEW, [0.0, 0.0]);
        let table = items[0].table.as_ref().unwrap();
        assert_eq!((table.columns[0], table.heights[0]), (1.0, 1.0));
        target
            .commit(Command::PutBundle { groups, items })
            .expect("the tiny copy still validates");

        // A radius and stroke at s = 200 clamp to the editor's maxima instead of failing the commit.
        let mut rounded = node("rounded", Kind::Rectangle, 0.0, 0.0, 100.0, 50.0, 1.0);
        rounded.rounded = true;
        rounded.stroke_width = 30.0;
        let mut core = core_with(vec![rounded], 1.0, VIEW);
        core.selection = vec!["rounded".into()];
        let snap = snapshot(&core, [0.0, 0.0]).expect("snapshot");
        let mut target = target_board();
        let (groups, items) = place(&snap, &mut target, 0.005, VIEW, [0.0, 0.0]);
        assert_eq!(items[0].corner_radius, Some(2048.0));
        assert_eq!(items[0].stroke_width, 4096.0);
        target
            .commit(Command::PutBundle { groups, items })
            .expect("the huge copy still validates");

        // Non-finite or non-positive scales leave the item untouched rather than poisoning it.
        let mut untouched = node("untouched", Kind::Rectangle, 0.0, 0.0, 100.0, 50.0, 1.0);
        let before = (untouched.width, untouched.height, untouched.text_scale);
        for s in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            scale_node_geometry(&mut untouched, s);
        }
        assert_eq!((untouched.width, untouched.height, untouched.text_scale), before);
    }

    #[test]
    fn snapshot_carries_the_catalogue_records_and_skips_invalid_hashes() {
        let hash = "a".repeat(64);
        let poster = "d".repeat(64);
        let mut image = node("photo", Kind::Image, 0.0, 0.0, 200.0, 150.0, 1.0);
        image.asset = Some(hash.clone());
        let mut bogus = node("bogus", Kind::Image, 400.0, 0.0, 200.0, 150.0, 2.0);
        bogus.asset = Some("not-a-blob-hash".into());
        let mut core = core_with(vec![image, bogus], 1.0, VIEW);
        let mut video = asset(&hash, "clip.mp4", 3840.0, 2160.0);
        video.mime = "video/mp4".into();
        video.duration = Some(12.0);
        video.poster = Some(poster.clone());
        video.dhash = Some(7);
        core.library.assets.insert(hash.clone(), video);
        core.library.assets.insert(
            poster.clone(),
            library::Asset { mime: "image/jpeg".into(), width: 640.0, height: 360.0, ..asset(&poster, "poster.jpg", 640.0, 360.0) },
        );
        core.selection = vec!["photo".into(), "bogus".into()];
        let snap = snapshot(&core, [100.0, 75.0]).expect("snapshot");
        // A hash that is not a 64-character digest cannot name a blob, so it never travels.
        assert_eq!(snap.assets, vec![MediaRef { hash: hash.clone(), poster: Some(poster.clone()) }]);
        assert_eq!(snap.asset_meta.len(), 2);
        assert_eq!(snap.asset_meta[&hash].duration, Some(12.0));
        assert_eq!(snap.asset_meta[&hash].width, 3840.0);
        assert_eq!(snap.asset_meta[&hash].dhash, Some(7));
        assert_eq!(snap.asset_meta[&poster].mime, "image/jpeg");
    }

    #[test]
    fn commit_places_one_bundle_selects_it_and_undoes_in_one_step() {
        let mut note = node("note", Kind::Note, 1000.0, 500.0, 200.0, 150.0, 1.0);
        note.text = "one".into();
        let mut core = core_with(vec![note], 0.25, VIEW);
        core.selection = vec!["note".into()];
        let snap = snapshot(&core, [1100.0 * 0.25, 575.0 * 0.25]).expect("snapshot");
        let mut target = target_core();
        let effects = commit(&mut target, &snap, 0.25, VIEW, [1100.0, 575.0]).expect("commit");
        assert!(effects.iter().any(|e| matches!(e, Effect::Items { .. })), "{effects:?}");
        assert!(effects.contains(&Effect::Selection), "{effects:?}");
        assert!(effects.contains(&Effect::View), "{effects:?}");
        assert_eq!(target.selection.len(), 1);
        assert_eq!(target.board.as_ref().unwrap().get(&target.selection[0]).unwrap().text, "one");
        assert_eq!(target.board.as_ref().unwrap().items().len(), 2);
        assert!(target.library.dirty);
        let undo = target.commit_board(Command::Undo);
        assert!(!undo.iter().any(|e| matches!(e, Effect::Error(_))), "{undo:?}");
        assert_eq!(target.board.as_ref().unwrap().items().len(), 1);
        assert_eq!(target.board.as_ref().unwrap().items()[0].id, "existing");
        let redo = target.commit_board(Command::Redo);
        assert!(!redo.iter().any(|e| matches!(e, Effect::Error(_))), "{redo:?}");
        assert_eq!(target.board.as_ref().unwrap().items().len(), 2);
    }

    #[test]
    fn a_refused_commit_leaves_no_partial_state() {
        let hash = "a".repeat(64);
        let mut image = node("photo", Kind::Image, 0.0, 0.0, 200.0, 150.0, 1.0);
        image.asset = Some(hash.clone());
        let mut source = core_with(vec![image], 1.0, VIEW);
        source.library.assets.insert(hash.clone(), asset(&hash, "4k.png", 3840.0, 2160.0));
        source.selection = vec!["photo".into()];
        let snap = snapshot(&source, [100.0, 75.0]).expect("snapshot");
        assert_eq!(snap.asset_meta.len(), 1);

        // A read-only target refuses before a bundle is even built, and merges no metadata.
        let mut readonly = target_core();
        readonly.library.locked_by = Some("peer".into());
        assert!(commit(&mut readonly, &snap, 1.0, VIEW, [0.0, 0.0]).is_err());
        assert_eq!(readonly.board.as_ref().unwrap().items().len(), 1);
        assert!(readonly.library.assets.is_empty());
        assert!(readonly.selection.is_empty());

        // A bundle the editor rejects leaves no metadata and no selection behind either.
        let mut target = target_core();
        let mut broken = snap.clone();
        broken.items[0].fill = "not-a-colour".into();
        assert_eq!(commit(&mut target, &broken, 1.0, VIEW, [0.0, 0.0]).unwrap_err(), "Invalid color");
        assert_eq!(target.board.as_ref().unwrap().items().len(), 1);
        assert!(target.library.assets.is_empty());
        assert!(target.selection.is_empty());

        // The same snapshot on an editable target commits, selects and merges its catalogue record.
        let effects = commit(&mut target, &snap, 1.0, VIEW, [0.0, 0.0]).expect("commit");
        assert!(effects.contains(&Effect::Selection), "{effects:?}");
        assert_eq!(target.library.assets.get(&hash).unwrap().width, 3840.0);
        assert_eq!(target.selection.len(), 1);
        assert_eq!(target.board.as_ref().unwrap().items().len(), 2);
    }

    #[test]
    fn the_placed_bundle_undoes_and_redoes_in_one_step() {
        let mut first = node("note-a", Kind::Note, 1000.0, 500.0, 200.0, 150.0, 1.0);
        first.text = "one".into();
        first.group = Some("g2".into());
        let mut second = node("note-b", Kind::Note, 1300.0, 500.0, 200.0, 150.0, 2.0);
        second.text = "two".into();
        second.group = Some("g2".into());
        let mut core = core_with(vec![first, second], 0.25, VIEW);
        core.board.as_mut().unwrap().commit(Command::PutGroups {
            groups: BTreeMap::from([
                ("g1".to_string(), Group::default()),
                (
                    "g2".to_string(),
                    Group {
                        name: "Pair".into(),
                        parent: Some("g1".to_string()),
                        fill: Some("#aabbcc80".into()),
                        ..Default::default()
                    },
                ),
            ]),
        })
        .unwrap();
        core.selection = vec!["note-a".into(), "note-b".into()];
        let snap = snapshot(&core, [1100.0 * 0.25, 575.0 * 0.25]).expect("snapshot");
        assert_eq!(snap.groups.len(), 2);
        let mut target = target_board();
        let (groups, items) = place(&snap, &mut target, 0.25, VIEW, [1100.0, 575.0]);
        assert_eq!(groups.len(), 2);
        // Nested parents and item membership are remapped to fresh target IDs.
        let (leaf, root) = groups
            .iter()
            .find(|(_, g)| g.parent.is_some())
            .map(|(id, g)| (id.clone(), g.parent.clone().unwrap()))
            .unwrap();
        assert!(groups.contains_key(&root));
        assert_eq!(items[0].group.as_deref(), Some(leaf.as_str()));
        assert!(!groups.contains_key("g1") && !groups.contains_key("g2"));
        target.commit(Command::PutBundle { groups, items }).unwrap();
        assert_eq!(target.items().len(), 3);
        assert_eq!(target.groups().len(), 2);

        target.commit(Command::Undo).unwrap();
        assert_eq!(target.items().len(), 1);
        assert!(target.groups().is_empty());
        assert_eq!(target.items()[0].id, "existing");

        target.commit(Command::Redo).unwrap();
        assert_eq!(target.items().len(), 3);
        assert_eq!(target.groups().len(), 2);
        let note = target.items().into_iter().find(|n| n.text == "one").unwrap().clone();
        assert_eq!(note.group.as_deref(), Some(leaf.as_str()));
        assert_eq!(target.groups()[&leaf].fill.as_deref(), Some("#aabbcc80"));
    }

    #[test]
    fn parent_id_remaps_only_when_parent_transfers() {
        let parent = node("parent", Kind::Image, 100.0, 100.0, 200.0, 150.0, 1.0);
        let mut child = node("child", Kind::Note, 120.0, 120.0, 80.0, 40.0, 2.0);
        child.text = "caption".into();
        child.parent_id = Some("parent".into());
        let mut core = core_with(vec![parent, child], 1.0, VIEW);

        // Both copied together: child's parent_id remaps to the target's fresh parent ID.
        core.selection = vec!["parent".into(), "child".into()];
        let snap = snapshot(&core, [150.0, 150.0]).expect("snapshot");
        let mut target = target_board();
        let (groups, items) = place(&snap, &mut target, 1.0, VIEW, [300.0, 300.0]);
        let new_parent = items.iter().find(|n| n.kind == Kind::Image).unwrap().id.clone();
        let new_child = items.iter().find(|n| n.text == "caption").unwrap().clone();
        assert_ne!(new_parent, "parent");
        assert_eq!(new_child.parent_id.as_deref(), Some(new_parent.as_str()));
        target.commit(Command::PutBundle { groups, items }).unwrap();
        assert_eq!(target.get(&new_child.id).unwrap().parent_id.as_deref(), Some(new_parent.as_str()));

        // Lone child copied without its parent clears parent_id so no dangling ID enters target.
        core.selection = vec!["child".into()];
        let lone_snap = snapshot(&core, [140.0, 130.0]).expect("lone snapshot");
        let mut lone_target = target_board();
        let (_, lone_items) = place(&lone_snap, &mut lone_target, 1.0, VIEW, [0.0, 0.0]);
        assert_eq!(lone_items[0].parent_id, None);
    }
}
