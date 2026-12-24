//! Layout rules ported from Studio's actions, using rotated world bounds.
use crate::i18n::{tr, tr_key};
use crate::action::{Action, Spec};
use crate::{Core, Effect, color};
use ref_editor::{Command, Kind, Node};
use std::collections::{BTreeMap, BTreeSet};

const COLOR_SORT_BUSY: &str = tr_key("Sorting by colour…");

/// Spacing between arranged items in board units, independent of camera zoom.
fn arrange_gap() -> f64 {
    DEFAULT_ALIGNMENT_PADDING
}

/// `alignmentPadding` default, in board units.
const DEFAULT_ALIGNMENT_PADDING: f64 = 10.;

/// Spacing between arranged items from the `alignmentPadding` setting (`#58`).
fn gap_of(core: &Core) -> f64 {
    match core.settings.get("alignmentPadding") {
        Some(crate::settings::Value::Int(n)) => (*n).max(0) as f64,
        _ => DEFAULT_ALIGNMENT_PADDING,
    }
}

/// Active arrangement geometry remembered across sort commands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArrangeMode {
    /// Flow items into horizontal rows (shelf layout).
    #[default]
    Rows,
    /// Center items in uniform grid cells.
    Grid,
    /// Place items in a single horizontal row.
    Row,
    /// Place items in a single vertical column.
    Column,
    /// Smart fit: the arrangement that fills the canvas window best.
    Fit,
    /// Justified rows: resize items into equal-height rows spanning the block width.
    Justify,
}

#[derive(Clone, Debug)]
struct PendingColorSort {
    job_id: u64,
    board_id: Option<String>,
    item_ids: Vec<String>,
    mode: ArrangeMode,
}

/// Cached dominant colours, perceptual hashes and active arrange mode owned by [`Core`].
#[derive(Default)]
pub(crate) struct State {
    pub(crate) mode: ArrangeMode,
    pub(crate) dominant_colors: BTreeMap<String, Option<[u8; 3]>>,
    pub(crate) dhashes: BTreeMap<String, Option<u64>>,
    pending_color_sort: Option<PendingColorSort>,
    /// Colour job started for the minimap; at most one at a time.
    minimap_job: Option<u64>,
    job_seq: u64,
    /// Last repeatable sort: layout, its forward item order, and whether it ran reversed (`#59`).
    last_sort: Option<(Layout, Vec<String>, bool)>,
}

impl State {
    fn next_job_id(&mut self) -> u64 {
        self.job_seq = self.job_seq.wrapping_add(1).max(1);
        self.job_seq
    }

    pub(crate) fn cancel_pending(&mut self) -> bool {
        self.pending_color_sort.take().is_some()
    }
}

/// A selection layout or size normalization command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Layout {
    /// Arrange to match the canvas window aspect ratio without moving the camera.
    Fit,
    /// Resize items into justified equal-height rows matching the canvas window aspect ratio.
    Justify,
    /// Pack with the lowest shelf score.
    Pack,
    /// Center items in uniform cells.
    Grid,
    /// Place a horizontal row.
    Row,
    /// Place a vertical column.
    Column,
    /// Flow in dominant colour (hue) order with greys last, light to dark.
    Color,
    /// Flow in natural name order.
    Name,
    /// Flow in natural source path order.
    Path,
    /// Flow in selection order.
    Order,
    /// Flow in addition order.
    Addition,
    /// Flow in shuffled order.
    Random,
    /// Reverse the current visual order.
    Reverse,
    /// Fit children inside selected or containing frames.
    Inside,
    /// Align left edges.
    Left,
    /// Align right edges.
    Right,
    /// Align top edges.
    Top,
    /// Align bottom edges.
    Bottom,
    /// Align horizontal centers.
    CenterH,
    /// Align vertical centers.
    CenterV,
    /// Stack with a small diagonal offset.
    Stack,
    /// Distribute horizontal gaps.
    DistributeH,
    /// Distribute vertical gaps.
    DistributeV,
    /// Equalize the largest dimension.
    Size,
    /// Equalize widths proportionally.
    Width,
    /// Equalize heights proportionally.
    Height,
    /// Equalize areas proportionally.
    Area,
    /// Equalize displayed scale relative to source pixel dimensions.
    Scale,
}

impl Layout {
    /// Align, distribute, stack and normalize act on every loose image when nothing is selected (PureRef).
    pub fn all_when_empty(self) -> bool {
        matches!(self, Self::Left | Self::Right | Self::Top | Self::Bottom | Self::CenterH | Self::CenterV | Self::Stack
            | Self::DistributeH | Self::DistributeV | Self::Size | Self::Width | Self::Height | Self::Area | Self::Scale)
    }

    /// Whether a layout falls back to loose board items for a small selection.
    pub fn fallback(self) -> bool {
        matches!(self, Self::Fit | Self::Justify | Self::Pack | Self::Grid | Self::Row | Self::Column | Self::Color | Self::Name
            | Self::Path | Self::Order | Self::Addition | Self::Random | Self::Reverse)
    }
}

/// Return the exact menu labels for layout actions.
pub fn specs() -> Vec<Spec> {
    use Layout::*;
    [
        (Fit, tr_key("Smart fit")), (Justify, tr_key("Justified rows")), (Pack, tr_key("Pack selection")), (Grid, tr_key("Grid")), (Row, tr_key("Row")), (Column, tr_key("Column")),
        (Color, tr_key("Sort by colour")), (Name, tr_key("Sort by name")), (Path, tr_key("Sort by path")), (Order, tr_key("Sort by order")),
        (Addition, tr_key("Sort by date added")), (Random, tr_key("Shuffle")), (Reverse, tr_key("Reverse order")), (Inside, tr_key("Inside frame")),
        (Left, tr_key("Align left")), (Right, tr_key("Align right")), (Top, tr_key("Align top")), (Bottom, tr_key("Align bottom")),
        (CenterH, tr_key("Centre horizontally")), (CenterV, tr_key("Centre vertically")), (Stack, tr_key("Stack")),
        (DistributeH, tr_key("Distribute horizontally")), (DistributeV, tr_key("Distribute vertically")),
        (Size, tr_key("Equal size")), (Width, tr_key("Equal width")), (Height, tr_key("Equal height")), (Area, tr_key("Equal area")), (Scale, tr_key("Equal scale")),
    ].into_iter().map(|(layout, label)| Spec { action: Action::Arrange(layout), label, icon: None, keys: keys(layout) })
        .collect()
}

/// PureRef 2.1 default chords plus MiRef cluster-pattern chords for every unbound Organize mode.
fn keys(layout: Layout) -> &'static [&'static str] {
    use Layout::*;
    match layout {
        Fit => &["mod+p"],
        Justify => &["alt+mod+j"],
        Pack => &["alt+mod+k"],
        Grid => &["alt+mod+m"],
        Row => &["alt+mod+x"],
        Column => &["alt+mod+y"],
        Inside => &["alt+mod+f"],
        Color => &["alt+mod+c"],
        Name => &["alt+mod+n"],
        Path => &["alt+mod+d"],
        Order => &["alt+mod+o"],
        Addition => &["alt+mod+a"],
        Random => &["alt+mod+r"],
        Reverse => &["alt+mod+v"],
        Stack => &["alt+mod+s"],
        Left => &["mod+arrowleft", "mod+left"],
        Right => &["mod+arrowright", "mod+right"],
        Top => &["mod+arrowup", "mod+up"],
        Bottom => &["mod+arrowdown", "mod+down"],
        CenterH => &["shift+mod+h"],
        CenterV => &["shift+mod+v"],
        DistributeH => &["shift+alt+mod+arrowup", "shift+alt+mod+up"],
        DistributeV => &["shift+alt+mod+arrowdown", "shift+alt+mod+down"],
        Size => &["alt+mod+arrowup", "alt+mod+up"],
        Width => &["alt+mod+arrowright", "alt+mod+right"],
        Height => &["alt+mod+arrowleft", "alt+mod+left"],
        Area => &["alt+mod+e"],
        Scale => &["alt+mod+arrowdown", "alt+mod+down"],
    }
}

/// Rotated item bounds as `[x, y, width, height]` without page labels.
pub fn bounds(node: &Node) -> [f64; 4] {
    let (s, c) = node.rotation.to_radians().sin_cos();
    let w = (node.width * c).abs() + (node.height * s).abs();
    let h = (node.width * s).abs() + (node.height * c).abs();
    [node.x + (node.width - w) / 2., node.y + (node.height - h) / 2., w, h]
}

/// Selected ids with every selected group (a parent item with children) replaced by its
/// descendants, so Slideshow and Pack act on the members (`#87`). Containers keep their own box
/// out of the result only when they have children; childless items stay.
pub(crate) fn expand_groups(items: &[&Node], selection: &[String]) -> Vec<String> {
    let has_children = |id: &str| items.iter().any(|n| n.parent_id.as_deref() == Some(id));
    // Only a frame or page stands for its children alone; any other parent (an image with a caption
    // note or drawn strokes) is content itself and is kept before its children.
    let is_content = |id: &str| items.iter().any(|n| n.id == id && !container(n));
    let mut out: Vec<String> = Vec::new();
    let mut stack: Vec<String> = selection.iter().rev().cloned().collect();
    let mut guard = 0usize;
    while let Some(id) = stack.pop() {
        guard += 1;
        if guard > items.len().saturating_mul(4) + selection.len() + 8 { break; }
        if has_children(&id) {
            if is_content(&id) && !out.contains(&id) {
                out.push(id.clone());
            }
            let mut kids: Vec<&&Node> = items.iter().filter(|n| n.parent_id.as_deref() == Some(id.as_str())).collect();
            kids.sort_by(|a, b| a.z.total_cmp(&b.z).then_with(|| a.id.cmp(&b.id)));
            for kid in kids.into_iter().rev() { stack.push(kid.id.clone()); }
        } else if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn container(node: &Node) -> bool { matches!(node.kind, Kind::Frame | Kind::Page) }

fn contains(frame: &Node, node: &Node) -> bool {
    let f = bounds(frame);
    let b = bounds(node);
    frame.id != node.id && b[0] >= f[0] && b[1] >= f[1]
        && b[0] + b[2] <= f[0] + f[2] && b[1] + b[3] <= f[1] + f[3]
}

fn media_blob_hash<'a>(core: &'a Core, node: &'a Node) -> Option<&'a str> {
    match node.kind {
        Kind::Image | Kind::Gif => node.asset.as_deref(),
        Kind::Video => node
            .asset
            .as_deref()
            .and_then(|id| core.library.assets.get(id))
            .and_then(|a| a.poster.as_deref()),
        _ => None,
    }
}

/// Known dominant colour of an image, GIF or video poster (grey when the item shows in greyscale).
pub(crate) fn media_color(core: &Core, node: &Node) -> Option<[u8; 3]> {
    let rgb = (*core.arrange.dominant_colors.get(media_blob_hash(core, node)?)?)?;
    if node.grayscale {
        let l = color::luminance(rgb).round().clamp(0.0, 255.0) as u8;
        return Some([l, l, l]);
    }
    Some(rgb)
}

/// While the minimap is shown, ask the shell for colours of board media not analysed yet.
pub(crate) fn request_minimap_colors(core: &mut Core) -> Vec<Effect> {
    if !core.async_color_sort || core.arrange.minimap_job.is_some() || !crate::modes::setting(core, "minimap") {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let mut seen = BTreeSet::new();
    let hashes: Vec<String> = board.items().iter()
        .filter_map(|n| media_blob_hash(core, n))
        .filter(|h| !core.arrange.dominant_colors.contains_key(*h) && seen.insert(h.to_string()))
        .take(256).map(str::to_owned).collect();
    if hashes.is_empty() { return Vec::new(); }
    let job_id = core.arrange.next_job_id();
    core.arrange.minimap_job = Some(job_id);
    vec![Effect::ComputeDominantColors { job_id, board_id: core.board_id.clone(), hashes }]
}

fn node_color(core: &Core, node: &Node) -> Option<[u8; 3]> {
    if media_blob_hash(core, node).is_some() {
        return media_color(core, node);
    }
    color::parse_hex(&node.fill)
        .or_else(|| node.text_color.as_deref().and_then(color::parse_hex))
        .or_else(|| color::parse_hex(&node.stroke))
}

fn display_name<'a>(core: &'a Core, node: &'a Node) -> &'a str {
    if !node.name.trim().is_empty() {
        &node.name
    } else if let Some(src) = core.source_name(node) {
        src
    } else if !node.text.trim().is_empty() {
        &node.text
    } else {
        &node.id
    }
}

fn visual_order(boxes: &[[f64; 4]]) -> Vec<usize> {
    let mut by_top: Vec<usize> = (0..boxes.len()).collect();
    by_top.sort_by(|&a, &b| boxes[a][1].total_cmp(&boxes[b][1]).then(boxes[a][0].total_cmp(&boxes[b][0])));
    let mut out = Vec::with_capacity(boxes.len());
    let mut row: Vec<usize> = Vec::new();
    let mut row_bottom = f64::NEG_INFINITY;
    for i in by_top {
        let [_, top, _, h] = boxes[i];
        let cy = top + h * 0.5;
        if !row.is_empty() && cy > row_bottom {
            row.sort_by(|&a, &b| boxes[a][0].total_cmp(&boxes[b][0]).then(boxes[a][1].total_cmp(&boxes[b][1])));
            out.append(&mut row);
            row_bottom = f64::NEG_INFINITY;
        }
        row.push(i);
        row_bottom = row_bottom.max(top + h);
    }
    if !row.is_empty() {
        row.sort_by(|&a, &b| boxes[a][0].total_cmp(&boxes[b][0]).then(boxes[a][1].total_cmp(&boxes[b][1])));
        out.append(&mut row);
    }
    out
}

fn layout_ordered(sizes: &[[f64; 2]], order: &[usize], mode: ArrangeMode, gap: f64) -> Vec<[f64; 2]> {
    let count = sizes.len();
    match mode {
        ArrangeMode::Grid => {
            let widest = sizes.iter().map(|s| s[0]).fold(0., f64::max);
            let ch = sizes.iter().map(|s| s[1]).fold(0., f64::max);
            let cols = ((count as f64 * ch / widest.max(1.) * (16. / 9.)).sqrt().ceil() as usize)
                .clamp(1, count);
            let mut out = vec![[0.; 2]; count];
            for (pos, &i) in order.iter().enumerate() {
                let s = sizes[i];
                out[i] = [
                    (pos % cols) as f64 * (widest + gap) + (widest - s[0]) / 2.,
                    (pos / cols) as f64 * (ch + gap) + (ch - s[1]) / 2.,
                ];
            }
            out
        }
        ArrangeMode::Row => {
            let row_h = sizes.iter().map(|s| s[1]).fold(0., f64::max);
            let mut out = vec![[0.; 2]; count];
            let mut at = 0.;
            for &i in order {
                let s = sizes[i];
                out[i] = [at, (row_h - s[1]) / 2.];
                at += s[0] + gap;
            }
            out
        }
        ArrangeMode::Column => {
            let col_w = sizes.iter().map(|s| s[0]).fold(0., f64::max);
            let mut out = vec![[0.; 2]; count];
            let mut at = 0.;
            for &i in order {
                let s = sizes[i];
                out[i] = [(col_w - s[0]) / 2., at];
                at += s[1] + gap;
            }
            out
        }
        ArrangeMode::Fit => smart_fit(sizes, Some(order), gap, 16. / 9.).into_iter().map(|(p, _)| p).collect(),
        ArrangeMode::Justify => justify(sizes, Some(order), gap, 16. / 9.).into_iter().map(|(p, _)| p).collect(),
        ArrangeMode::Rows => {
            let area = sizes.iter().map(|s| (s[0] + gap) * (s[1] + gap)).sum::<f64>();
            let widest = sizes.iter().map(|s| s[0]).fold(0., f64::max);
            shelf(sizes, order, widest.max(area.sqrt() * 1.4), gap).0
        }
    }
}

fn pool_nodes(core: &Core, layout: Layout) -> (Vec<Node>, usize, usize) {
    let Some(board) = &core.board else { return (Vec::new(), 0, 0) };
    let all: Vec<_> = board.items().into_iter().filter(|n| core.modes.shows(n)).collect();
    let selected: Vec<_> = core.selection.iter().filter_map(|id| board.get(id)).filter(|n| core.modes.shows(n)).collect();
    let selected_len = selected.len();
    let unlocked_selected = selected.iter().filter(|n| !n.locked && !container(n) && n.kind != Kind::Connector).count();
    let pool: Vec<_> = if selected.len() >= 2 || (!layout.fallback() && !selected.is_empty()) {
        selected
    } else if layout.fallback() {
        all.iter().copied().filter(|n| !all.iter().any(|f| container(f) && contains(f, n))).collect()
    } else {
        Vec::new()
    };
    let nodes = pool.into_iter().filter(|n| !n.locked && !container(n) && n.kind != Kind::Connector).cloned().collect();
    (nodes, selected_len, unlocked_selected)
}

/// Pool items for Smart fit: when an explicit multi-selection includes standalone frames/pages
/// (containers that do not enclose any other selected item), keep them as fixed boxes alongside
/// images/videos instead of dropping them. Whole-board fallback keeps loose items outside frames.
/// `node` sits inside container `frame` (identical-bounds frames: the lower id wins, so one stays).
fn covered_by(node: &Node, frame: &Node) -> bool {
    container(frame) && contains(frame, node) && !(container(node) && contains(node, frame) && node.id < frame.id)
}

fn pool_fit_nodes(core: &Core) -> (Vec<Node>, bool) {
    let Some(board) = &core.board else { return (Vec::new(), false) };
    let all: Vec<_> = board.items().into_iter().filter(|n| core.modes.shows(n)).collect();
    let selected: Vec<_> = core
        .selection
        .iter()
        .filter_map(|id| board.get(id))
        .filter(|n| core.modes.shows(n))
        .collect();
    if selected.len() >= 2 {
        let nodes = selected
            .iter()
            .copied()
            .filter(|n| {
                !n.locked
                    && n.kind != Kind::Connector
                    // A selected frame stays a fixed box and carries its co-selected children,
                    // so children enclosed by another selected frame leave the pool.
                    && !selected.iter().any(|f| covered_by(n, f))
            })
            .cloned()
            .collect();
        (nodes, true)
    } else {
        let nodes = all
            .iter()
            .copied()
            .filter(|n| {
                !n.locked
                    && !container(n)
                    && n.kind != Kind::Connector
                    && !all.iter().any(|f| container(f) && contains(f, n))
            })
            .cloned()
            .collect();
        (nodes, false)
    }
}

fn commit_ordered(core: &mut Core, nodes: &[Node], order: &[usize], mode: ArrangeMode) -> Vec<Effect> {
    if nodes.len() < 2 { return Vec::new(); }
    // Sorting only moves items: after Smart fit / Justified rows the order is re-flowed at the items' current
    // sizes (Arrange never rescales; Normalize owns sizes).
    if matches!(mode, ArrangeMode::Fit | ArrangeMode::Justify) {
        let has_selection = core.selection.len() >= 2;
        return commit_fit(core, nodes, Some(order), has_selection, true);
    }
    let boxes: Vec<_> = nodes.iter().map(bounds).collect();
    let sizes: Vec<_> = boxes.iter().map(|b| [b[2], b[3]]).collect();
    let x = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
    let y = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
    let gap = gap_of(core);
    let positions = layout_ordered(&sizes, order, mode, gap);
    let mut updated: Vec<Node> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let mut next = n.clone();
            next.x += x + positions[i][0] - boxes[i][0];
            next.y += y + positions[i][1] - boxes[i][1];
            next
        })
        .collect();
    let Some(board) = &core.board else { return Vec::new() };
    updated.retain(|node| board.get(&node.id) != Some(node));
    if updated.is_empty() { return Vec::new(); }
    crate::follow_connectors_at(board, &mut updated, core.camera.zoom);
    core.commit_board(Command::Put { items: updated })
}

/// Cancel any in-flight async colour sort and clear its busy pill if active.
pub(crate) fn cancel_pending(core: &mut Core) -> Vec<Effect> {
    let had = core.arrange.cancel_pending();
    if core.media.busy.as_deref() == Some(COLOR_SORT_BUSY) {
        let mut fx = crate::media::clear_busy(core);
        if !fx.contains(&Effect::View) { fx.push(Effect::View); }
        fx
    } else if had {
        vec![Effect::View]
    } else {
        Vec::new()
    }
}

fn finish_color_sort(core: &mut Core, nodes: &[Node], mode: ArrangeMode) -> Vec<Effect> {
    if nodes.len() < 2 { return Vec::new(); }
    let boxes: Vec<_> = nodes.iter().map(bounds).collect();
    let visual = visual_order(&boxes);
    let mut visual_rank = vec![0usize; nodes.len()];
    for (rank, &idx) in visual.iter().enumerate() { visual_rank[idx] = rank; }
    let colors: Vec<Option<[u8; 3]>> = nodes.iter().map(|n| node_color(core, n)).collect();
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by(|&a, &b| {
        color::cmp_sort_color(colors[a], colors[b])
            .then_with(|| visual_rank[a].cmp(&visual_rank[b]))
            .then_with(|| nodes[a].id.cmp(&nodes[b].id))
    });
    commit_ordered(core, nodes, &order, mode)
}

/// Complete a pending off-thread dominant colour computation and apply the queued colour sort.
pub(crate) fn on_dominant_colors(core: &mut Core, job_id: u64, colors: Vec<(String, Option<[u8; 3]>)>) -> Vec<Effect> {
    for (hash, rgb) in colors {
        core.arrange.dominant_colors.insert(hash, rgb);
    }
    if core.arrange.minimap_job == Some(job_id) {
        core.arrange.minimap_job = None;
        return vec![Effect::View];
    }
    let matches_job = core.arrange.pending_color_sort.as_ref().is_some_and(|p| p.job_id == job_id);
    if !matches_job { return Vec::new(); }
    let pending = core.arrange.pending_color_sort.take().unwrap();
    let mut effects = if core.media.busy.as_deref() == Some(COLOR_SORT_BUSY) {
        crate::media::clear_busy(core)
    } else {
        Vec::new()
    };
    if pending.board_id != core.board_id {
        if !effects.contains(&Effect::View) { effects.push(Effect::View); }
        return effects;
    }
    let nodes: Vec<Node> = core
        .board
        .as_ref()
        .map(|board| {
            pending
                .item_ids
                .iter()
                .filter_map(|id| board.get(id))
                .filter(|n| !n.locked && n.kind != Kind::Connector && (pending.mode == ArrangeMode::Fit || !container(n)))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    effects.extend(finish_color_sort(core, &nodes, pending.mode));
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

/// Equal width / height / size / area / scale for the selection. With `normalizeFromFirst` the first
/// selected item (locked or not) is the reference and stays untouched; otherwise unlocked items are
/// brought to their average. Locked targets are skipped; items scale about their centre.
fn normalize(core: &mut Core, layout: Layout) -> Vec<Effect> {
    let from_first = crate::modes::setting(core, "normalizeFromFirst");
    let Some(board) = &core.board else { return Vec::new() };
    let scalable = |n: &Node| n.kind != Kind::Connector && !container(n);
    let nodes: Vec<&Node> = core.selection.iter().filter_map(|id| board.get(id))
        .filter(|n| core.modes.shows(n) && scalable(n)).collect();
    // Source pixels per board unit for `Scale`; `None` when the item has no usable asset size.
    let scale_of = |n: &Node| -> Option<f64> {
        if !matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video) { return None; }
        let asset = n.asset.as_ref().and_then(|id| core.library.assets.get(id))?;
        let cw = n.crop.map_or(1.0, |c| c[2]);
        let src = cw * asset.width;
        (src > 0.0 && asset.height > 0.0 && n.width > 0.0).then(|| n.width / src)
    };
    let metric = |n: &Node| -> Option<f64> {
        let v = match layout {
            Layout::Width => bounds(n)[2],
            Layout::Height => bounds(n)[3],
            Layout::Size => bounds(n)[2].max(bounds(n)[3]),
            Layout::Area => (bounds(n)[2] * bounds(n)[3]).sqrt(),
            _ => return scale_of(n),
        };
        (v.is_finite() && v > 0.0 && n.width > 0.0 && n.height > 0.0).then_some(v)
    };
    let is_scale = layout == Layout::Scale;
    let unlocked = nodes.iter().filter(|n| !n.locked).count();
    let enough = if from_first {
        nodes.first().is_some_and(|f| core.selection.first() == Some(&f.id)) && nodes.iter().skip(1).any(|n| !n.locked)
    } else {
        unlocked >= 2
    };
    let unavailable = || vec![Effect::Notice(tr("Original image dimensions are unavailable.").into_owned()), Effect::View];
    if !enough {
        if core.selection.is_empty() { return Vec::new(); }
        return vec![Effect::Notice(tr("Select at least 2 unlocked items to arrange.").into_owned()), Effect::View];
    }
    let (target, targets): (f64, Vec<&Node>) = if from_first {
        let Some(t) = metric(nodes[0]) else {
            return if is_scale { unavailable() } else { Vec::new() };
        };
        (t, nodes[1..].iter().copied().filter(|n| !n.locked).collect())
    } else {
        let pool: Vec<&Node> = nodes.iter().copied().filter(|n| !n.locked).collect();
        let ms: Vec<f64> = pool.iter().filter_map(|n| metric(n)).collect();
        if ms.is_empty() { return if is_scale { unavailable() } else { Vec::new() }; }
        (ms.iter().sum::<f64>() / ms.len() as f64, pool)
    };
    let mut updated = Vec::new();
    let mut had_metric = false;
    for n in targets {
        let Some(m) = metric(n) else { continue };
        had_metric = true;
        let factor = target / m;
        if !factor.is_finite() || (factor - 1.0).abs() <= 1e-9 { continue; }
        let mut next = scale(n, factor);
        next.x = n.x + (n.width - next.width) / 2.;
        next.y = n.y + (n.height - next.height) / 2.;
        updated.push(next);
    }
    if updated.is_empty() {
        return if is_scale && !had_metric && from_first_has_none(&nodes, &metric) { unavailable() } else { Vec::new() };
    }
    crate::follow_connectors_at(board, &mut updated, core.camera.zoom);
    core.commit_board(Command::Put { items: updated })
}

fn from_first_has_none(nodes: &[&Node], metric: &dyn Fn(&Node) -> Option<f64>) -> bool {
    nodes.iter().all(|n| metric(n).is_none())
}

/// Execute a complete layout as a single undoable board command. With no selection, align, distribute,
/// stack and normalize act on every loose image, as in PureRef; the selection stays empty afterwards.
pub fn run(core: &mut Core, layout: Layout) -> Vec<Effect> {
    if !core.selection.is_empty() || !layout.all_when_empty() { return run_selected(core, layout); }
    let Some(board) = &core.board else { return Vec::new() };
    let all = board.items();
    let ids: Vec<String> = all.iter().copied()
        .filter(|n| core.modes.shows(n) && !container(n) && n.kind != Kind::Connector && !n.locked)
        .filter(|n| !all.iter().any(|f| container(f) && contains(f, n)))
        .map(|n| n.id.clone()).collect();
    core.selection = ids;
    let fx = run_selected(core, layout);
    core.selection.clear();
    fx
}

fn run_selected(core: &mut Core, layout: Layout) -> Vec<Effect> {
    if core.board.is_none() { return Vec::new(); }
    if crate::sync::read_only(core) {
        return vec![Effect::Error("You can view this board but not edit it.".into())];
    }
    if matches!(layout, Layout::Width | Layout::Height | Layout::Size | Layout::Area | Layout::Scale) {
        let _ = cancel_pending(core);
        return normalize(core, layout);
    }
    let _ = cancel_pending(core);
    if !matches!(layout, Layout::Name | Layout::Path | Layout::Addition | Layout::Order) {
        core.arrange.last_sort = None;
    }
    match layout {
        Layout::Grid => {
            core.arrange.mode = ArrangeMode::Grid;
            core.setting_drafts.insert(":props:arrange".into(), "grid".into());
        }
        Layout::Row => {
            core.arrange.mode = ArrangeMode::Row;
            core.setting_drafts.insert(":props:arrange".into(), "row".into());
        }
        Layout::Column => {
            core.arrange.mode = ArrangeMode::Column;
            core.setting_drafts.insert(":props:arrange".into(), "column".into());
        }
        Layout::Pack => {
            core.arrange.mode = ArrangeMode::Rows;
            core.setting_drafts.insert(":props:arrange".into(), "pack".into());
        }
        Layout::Fit => {
            core.arrange.mode = ArrangeMode::Fit;
            core.setting_drafts.insert(":props:arrange".into(), "fit".into());
            let (nodes, has_selection) = pool_fit_nodes(core);
            return commit_fit(core, &nodes, None, has_selection, false);
        }
        Layout::Justify => {
            core.arrange.mode = ArrangeMode::Justify;
            core.setting_drafts.insert(":props:arrange".into(), "justify".into());
            let (nodes, _, _) = pool_nodes(core, layout);
            return commit_justify(core, &nodes, None);
        }
        _ => {}
    }
    if matches!(layout, Layout::Color | Layout::Name | Layout::Path | Layout::Order
        | Layout::Addition | Layout::Random | Layout::Reverse)
    {
        let (mut nodes, _, _) = pool_nodes(core, layout);
        let mode = core.arrange.mode;
        if mode == ArrangeMode::Fit && (core.selection.len() >= 2 || layout.fallback()) {
            // Smart fit keeps standalone frames/pages as fixed boxes, so sorting must not drop them.
            nodes = pool_fit_nodes(core).0;
        }
        if nodes.len() < 2 { return Vec::new(); }
        if layout == Layout::Color {
            if !core.caps.media_bytes {
                return Vec::new();
            }
            let mut missing_set = BTreeSet::new();
            let mut missing = Vec::new();
            for node in &nodes {
                if let Some(hash) = media_blob_hash(core, node)
                    && !core.arrange.dominant_colors.contains_key(hash)
                    && missing_set.insert(hash.to_owned())
                {
                    missing.push(hash.to_owned());
                }
            }
            if !missing.is_empty() {
                if core.async_color_sort {
                    let job_id = core.arrange.next_job_id();
                    core.arrange.pending_color_sort = Some(PendingColorSort {
                        job_id,
                        board_id: core.board_id.clone(),
                        item_ids: nodes.iter().map(|n| n.id.clone()).collect(),
                        mode,
                    });
                    core.media.busy = Some(COLOR_SORT_BUSY.into());
                    return vec![
                        Effect::ComputeDominantColors {
                            job_id,
                            board_id: core.board_id.clone(),
                            hashes: missing,
                        },
                        Effect::View,
                    ];
                }
                for hash in missing {
                    let rgb = crate::library::blob(core, &hash)
                        .and_then(|bytes| color::dominant_color_from_bytes(&bytes));
                    core.arrange.dominant_colors.insert(hash, rgb);
                }
            }
            return finish_color_sort(core, &nodes, mode);
        }
        let boxes: Vec<_> = nodes.iter().map(bounds).collect();
        let mut order: Vec<usize> = (0..nodes.len()).collect();
        match layout {
            Layout::Name => {
                let keys: Vec<String> = nodes.iter().map(|n| display_name(core, n).to_owned()).collect();
                order.sort_by(|&a, &b| natural(&keys[a], &keys[b]).then_with(|| nodes[a].id.cmp(&nodes[b].id)));
            }
            Layout::Path => {
                let keys: Vec<String> = nodes
                    .iter()
                    .map(|n| n.url.as_deref().filter(|s| !s.is_empty()).unwrap_or_else(|| display_name(core, n)).to_owned())
                    .collect();
                order.sort_by(|&a, &b| natural(&keys[a], &keys[b]).then_with(|| nodes[a].id.cmp(&nodes[b].id)));
            }
            Layout::Addition => {
                order.sort_by(|&a, &b| nodes[a].z.total_cmp(&nodes[b].z).then_with(|| nodes[a].id.cmp(&nodes[b].id)));
            }
            Layout::Random => {
                let visual = visual_order(&boxes);
                order = visual.clone();
                let mut seed = core
                    .board
                    .as_mut()
                    .map_or(1u64, |b| b.new_id().bytes().fold(1u64, |n, byte| n.wrapping_mul(31).wrapping_add(u64::from(byte))));
                for i in (1..order.len()).rev() {
                    seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
                    order.swap(i, (seed % (i as u64 + 1)) as usize);
                }
                if order.len() >= 2 && order == visual {
                    order.rotate_left(1);
                }
            }
            Layout::Reverse => {
                order = visual_order(&boxes);
                order.reverse();
            }
            _ => {}
        }
        if matches!(layout, Layout::Name | Layout::Path | Layout::Addition | Layout::Order) {
            // Sorting by the same key twice in a row flips the order (`#59`).
            let forward: Vec<String> = order.iter().map(|&i| nodes[i].id.clone()).collect();
            let reversed = match &core.arrange.last_sort {
                Some((l, ids, rev)) if *l == layout && *ids == forward => !*rev,
                _ => false,
            };
            if reversed { order.reverse(); }
            core.arrange.last_sort = Some((layout, forward, reversed));
        } else {
            core.arrange.last_sort = None;
        }
        return commit_ordered(core, &nodes, &order, mode);
    }
    let gap = gap_of(core);
    let Some(board) = &mut core.board else { return Vec::new() };
    let seed = 1;
    let all: Vec<_> = board.items().into_iter().filter(|n| core.modes.shows(n)).collect();
    let selection_ids = if layout == Layout::Pack { expand_groups(&all, &core.selection) } else { core.selection.clone() };
    let selected: Vec<_> = selection_ids.iter().filter_map(|id| board.get(id)).filter(|n| core.modes.shows(n)).collect();
    let selected_len = selected.len();
    let unlocked_selected = selected.iter().filter(|n| !n.locked && !container(n) && n.kind != Kind::Connector).count();
    let mut no_frames = false;
    let mut updated = Vec::new();
    if layout == Layout::Inside {
        let frames: Vec<_> = selected.iter().copied().filter(|n| container(n)).collect();
        let frames = if frames.is_empty() {
            all.iter().copied().filter(|n| container(n) && selected.iter().any(|s| contains(n, s))).collect()
        } else { frames };
        no_frames = frames.is_empty();
        for frame in frames {
            let kids = all.iter().copied().filter(|n| contains(frame, n)).collect::<Vec<_>>();
            for node in apply_spaced(&kids, layout, Some(frame), seed, gap) {
                if let Some(slot) = updated.iter_mut().find(|n: &&mut Node| n.id == node.id) {
                    *slot = node;
                } else { updated.push(node); }
            }
        }
    } else {
        let pool = if selected.len() >= 2 || (!layout.fallback() && !selected.is_empty()) {
            selected
        } else if layout.fallback() {
            all.iter().copied().filter(|n| !all.iter().any(|f| container(f) && contains(f, n))).collect()
        } else { Vec::new() };
        updated = apply_spaced(&pool, layout, None, seed, gap);
    }
    updated.retain(|node| board.get(&node.id) != Some(node));
    if updated.is_empty() {
        let notice = if layout == Layout::Inside {
            if no_frames {
                Some(tr("Select a frame or items inside a frame."))
            } else {
                None
            }
        } else if matches!(layout, Layout::DistributeH | Layout::DistributeV) && unlocked_selected < 3 {
            Some(tr("Select at least 3 unlocked items to distribute."))
        } else if !layout.fallback() && selected_len > 0 && unlocked_selected < 2 {
            Some(tr("Select at least 2 unlocked items to arrange."))
        } else {
            None
        };
        return notice
            .map(|msg| vec![Effect::Notice(msg.into_owned()), Effect::View])
            .unwrap_or_default();
    }
    crate::follow_connectors_at(board, &mut updated, core.camera.zoom);
    core.commit_board(Command::Put { items: updated })
}

/// World padding kept around the contents when a frame shrinks to fit them.
const FRAME_FIT_PAD: f64 = 24.;

/// Shrink (or grow) the selected frame around the items fully inside it, one undo step.
/// Contents stay put; an empty frame or a locked one is left alone.
pub(crate) fn fit_frame_to_contents(core: &mut Core, frame_id: &str) -> Vec<Effect> {
    let Some(board) = &core.board else { return Vec::new() };
    let Some(frame) = board.get(frame_id).filter(|n| n.kind == Kind::Frame && !n.locked) else { return Vec::new() };
    let boxes: Vec<[f64; 4]> = board.items().into_iter()
        .filter(|n| !n.hidden && n.kind != Kind::Connector && contains(frame, n))
        .map(bounds)
        .collect();
    if boxes.is_empty() { return vec![Effect::Notice(tr("Nothing inside this frame.").into_owned()), Effect::View]; }
    let x0 = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min) - FRAME_FIT_PAD;
    let y0 = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min) - FRAME_FIT_PAD;
    let x1 = boxes.iter().map(|b| b[0] + b[2]).fold(f64::NEG_INFINITY, f64::max) + FRAME_FIT_PAD;
    let y1 = boxes.iter().map(|b| b[1] + b[3]).fold(f64::NEG_INFINITY, f64::max) + FRAME_FIT_PAD;
    let mut next = frame.clone();
    next.x = x0;
    next.y = y0;
    next.width = x1 - x0;
    next.height = y1 - y0;
    if &next == frame { return Vec::new(); }
    core.commit_board(Command::Put { items: vec![next] })
}

fn scale(node: &Node, factor: f64) -> Node {
    let mut next = node.clone();
    // No `.max(1.)` clamp here: the layout placed this item at its exact scaled size, and a larger
    // box would overlap its neighbours. Only guard against non-positive/non-finite results.
    let positive = |v: f64, fallback: f64| if v.is_finite() && v > 1e-6 { v } else { fallback };
    next.width = positive(node.width * factor, node.width);
    next.height = positive(node.height * factor, node.height);
    let sx = next.width / node.width;
    let sy = next.height / node.height;
    for p in &mut next.points { p[0] *= sx; p[1] *= sy; }
    if let Some(table) = &mut next.table {
        for w in &mut table.columns { *w *= sx; }
        for h in &mut table.heights { *h *= sy; }
    }
    if matches!(node.kind, Kind::Text | Kind::Note) {
        next.text_scale = if node.text_scale == 0. { sx } else { node.text_scale * sx };
        if let Some([w, h]) = node.text_box { next.text_box = Some([w, h * sy / sx]); }
        crate::text::fit(&mut next);
    }
    next
}

fn shelf(sizes: &[[f64; 2]], order: &[usize], width: f64, gap: f64) -> (Vec<[f64; 2]>, f64, f64) {
    let mut out = vec![[0.; 2]; sizes.len()];
    let (mut x, mut y, mut row_h, mut max_w) = (0f64, 0f64, 0f64, 0f64);
    for &i in order {
        let [w, h] = sizes[i];
        if x > 0. && x + w > width { y += row_h + gap; x = 0.; row_h = 0.; }
        out[i] = [x, y];
        x += w + gap;
        max_w = max_w.max(x - gap);
        row_h = row_h.max(h);
    }
    (out, max_w, y + row_h)
}

/// Margin in screen pixels kept around a smart fit when the camera zooms to it.
const FIT_PAD: f64 = 24.;

/// Canvas area a smart fit should fill, inset by [`FIT_PAD`]; `None` before the shell reports a viewport.
fn fit_area(core: &Core) -> Option<[f64; 4]> {
    let [x, y, w, h] = core.viewport;
    if w <= 1. || h <= 1. { return None; }
    let pad = FIT_PAD.min(w / 8.).min(h / 8.);
    Some([x + pad, y + pad, w - pad * 2., h - pad * 2.])
}

/// Width and height of a laid-out block.
#[cfg(test)]
fn block_size(sizes: &[[f64; 2]], positions: &[[f64; 2]]) -> (f64, f64) {
    sizes.iter().zip(positions).fold((0., 0.), |(w, h): (f64, f64), (s, p)| (w.max(p[0] + s[0]), h.max(p[1] + s[1])))
}

/// Share of an `aspect`:1 window covered by `area` of content when a `w`×`h` block is zoomed to fit it.
fn fill_score(area: f64, w: f64, h: f64, aspect: f64) -> f64 {
    let s = (aspect / w.max(1e-6)).min(1. / h.max(1e-6));
    area * s * s / aspect
}

/// Rows wrapping at `width`; each row is centred in the block and each item centred in its row.
fn fit_rows(sizes: &[[f64; 2]], order: &[usize], width: f64, gap: f64) -> (Vec<[f64; 2]>, f64, f64) {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut row = Vec::new();
    let mut x = 0.;
    for &i in order {
        if !row.is_empty() && x + sizes[i][0] > width + 1e-9 {
            rows.push(std::mem::take(&mut row));
            x = 0.;
        }
        row.push(i);
        x += sizes[i][0] + gap;
    }
    if !row.is_empty() { rows.push(row); }
    let row_w = |r: &[usize]| r.iter().map(|&i| sizes[i][0]).sum::<f64>() + gap * (r.len() - 1) as f64;
    let block_w = rows.iter().map(|r| row_w(r)).fold(0., f64::max);
    let mut out = vec![[0.; 2]; sizes.len()];
    let mut y = 0.;
    for r in &rows {
        let row_h = r.iter().map(|&i| sizes[i][1]).fold(0., f64::max);
        let mut x = (block_w - row_w(r)) / 2.;
        for &i in r {
            out[i] = [x, y + (row_h - sizes[i][1]) / 2.];
            x += sizes[i][0] + gap;
        }
        y += row_h + gap;
    }
    (out, block_w, (y - gap).max(0.))
}

/// Bottom-left skyline packing at `width`: each item drops to the lowest free spot, so short items fill
/// the holes beside tall ones instead of leaving a ragged shelf.
fn skyline(sizes: &[[f64; 2]], order: &[usize], width: f64, gap: f64) -> (Vec<[f64; 2]>, f64, f64) {
    const EPS: f64 = 1e-9;
    let limit = width + gap;
    // Segments `(x, width, top)` sorted by x and covering `[0, limit)`.
    let mut sky: Vec<(f64, f64, f64)> = vec![(0., limit, 0.)];
    let mut out = vec![[0.; 2]; sizes.len()];
    let (mut max_w, mut max_h) = (0f64, 0f64);
    for &i in order {
        let (w, h) = (sizes[i][0] + gap, sizes[i][1] + gap);
        let mut best = (f64::INFINITY, 0.);
        for s in 0..sky.len() {
            let x = sky[s].0;
            if x > 0. && x + w > limit + EPS { break; }
            let mut top = 0f64;
            for seg in &sky[s..] {
                if seg.0 >= x + w - EPS { break; }
                top = top.max(seg.2);
            }
            if top < best.0 - EPS { best = (top, x); }
        }
        let (y, x) = best;
        out[i] = [x, y];
        max_w = max_w.max(x + sizes[i][0]);
        max_h = max_h.max(y + sizes[i][1]);
        let end = x + w;
        let mut next = Vec::with_capacity(sky.len() + 2);
        for &(sx, sw, sy) in &sky {
            let se = sx + sw;
            if se <= x + EPS || sx >= end - EPS { next.push((sx, sw, sy)); continue; }
            if sx < x - EPS { next.push((sx, x - sx, sy)); }
            if se > end + EPS { next.push((end, se - end, sy)); }
        }
        next.push((x, w, y + h));
        next.sort_by(|a, b| a.0.total_cmp(&b.0));
        sky.clear();
        for seg in next {
            match sky.last_mut() {
                Some(last) if (last.2 - seg.2).abs() < EPS => last.1 = seg.0 + seg.1 - last.0,
                _ => sky.push(seg),
            }
        }
    }
    (out, max_w, max_h)
}

/// Non-scaling packer: try row and skyline packings over many block widths and several size orders,
/// keeping the one whose zoom-to-fit in an `aspect`:1 window shows items largest. Used for fixed
/// (non-scalable) boxes such as text, notes, tables, and shapes inside Smart fit.
fn fit_fixed(sizes: &[[f64; 2]], order: Option<&[usize]>, gap: f64, aspect: f64) -> Vec<[f64; 2]> {
    let n = sizes.len();
    if n == 0 { return Vec::new(); }
    let clean: Vec<[f64; 2]> = sizes.iter().map(|s| [clean_dim(s[0]), clean_dim(s[1])]).collect();
    let sizes = &clean[..];
    let gap = if gap.is_finite() { gap.max(0.) } else { 0. };
    let aspect = if aspect.is_finite() && aspect > 0. { aspect } else { 16. / 9. };
    let order = order.filter(|o| o.len() == n && o.iter().all(|&i| i < n));
    let area: f64 = sizes.iter().map(|s| s[0] * s[1]).sum();
    let widest = sizes.iter().map(|s| s[0]).fold(1e-6, f64::max);
    let full = sizes.iter().map(|s| s[0]).sum::<f64>() + gap * (n - 1) as f64;
    let steps = if n > 200 { 20 } else { 48 };
    let span = (full / widest).max(1.);
    let mut widths: Vec<f64> = (0..=steps).map(|k| widest * span.powf(k as f64 / steps as f64)).collect();
    let ideal = (sizes.iter().map(|s| (s[0] + gap) * (s[1] + gap)).sum::<f64>() * aspect).sqrt();
    widths.extend((0..9).map(|k| (ideal * (0.8 + 0.1 * k as f64)).clamp(widest, full.max(widest))));
    let mut best = (f64::NEG_INFINITY, Vec::new());
    let mut keep = |(pos, w, h): (Vec<[f64; 2]>, f64, f64), bias: f64| {
        let score = fill_score(area, w, h, aspect) * bias;
        if score > best.0 { best = (score, pos); }
    };
    if let Some(order) = order {
        for &w in &widths { keep(fit_rows(sizes, order, w, gap), 1.); }
    } else {
        let by = |key: &dyn Fn(&[f64; 2]) -> f64| {
            let mut o: Vec<usize> = (0..n).collect();
            o.sort_by(|&a, &b| key(&sizes[b]).total_cmp(&key(&sizes[a])).then(a.cmp(&b)));
            o
        };
        let orders = [by(&|s| s[1]), by(&|s| s[0] * s[1]), by(&|s| s[0].max(s[1])), by(&|s| s[0])];
        for o in &orders {
            for &w in &widths {
                // Tidy rows win unless the skyline fills the window clearly better.
                keep(fit_rows(sizes, o, w, gap), 1.03);
                if n <= 400 { keep(skyline(sizes, o, w, gap), 1.); }
            }
        }
    }
    if best.1.len() == n && best.1.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
        best.1
    } else {
        stack_positions(sizes, order, gap)
    }
}

/// A finite, non-negative, bounded dimension (NaN, infinite and negative sizes become 0).
fn clean_dim(v: f64) -> f64 {
    if v.is_finite() { v.clamp(0., 1e7) } else { 0. }
}

/// Position-only last-resort layout: one column in reading order, never fails.
fn stack_positions(sizes: &[[f64; 2]], order: Option<&[usize]>, gap: f64) -> Vec<[f64; 2]> {
    let mut out = vec![[0., 0.]; sizes.len()];
    let seq: Vec<usize> = order
        .filter(|o| o.len() == sizes.len() && o.iter().all(|&i| i < sizes.len()))
        .map_or_else(|| (0..sizes.len()).collect(), |o| o.to_vec());
    let gap = if gap.is_finite() { gap.max(0.) } else { 0. };
    let mut y = 0.;
    for i in seq {
        out[i] = [0., y];
        y += clean_dim(sizes[i][1]) + gap;
    }
    out
}

/// Direction of a guillotine split in a Smart fit collage tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitDir {
    /// Side-by-side: left and right subtrees share the same height.
    Horiz,
    /// Stacked: top and bottom subtrees share the same width.
    Vert,
}

/// Recursive binary split tree for a hole-free Smart fit collage.
///
/// Every subtree satisfies the exact affine width-height relation `W(H) = a * H + b`
/// (with `a > 0`), including uniform board gaps `gap` at every internal split.
#[derive(Clone, Debug)]
enum CollageNode {
    Leaf {
        idx: usize,
        a: f64,
    },
    Split {
        dir: SplitDir,
        left: Box<CollageNode>,
        right: Box<CollageNode>,
        a: f64,
        b: f64,
    },
}

impl CollageNode {
    fn a(&self) -> f64 {
        match self {
            Self::Leaf { a, .. } | Self::Split { a, .. } => *a,
        }
    }

    fn b(&self) -> f64 {
        match self {
            Self::Leaf { .. } => 0.,
            Self::Split { b, .. } => *b,
        }
    }

    fn split(dir: SplitDir, left: CollageNode, right: CollageNode, gap: f64) -> Self {
        let (a, b, _) = combine_affine(dir, left.a(), left.b(), 0., right.a(), right.b(), 0., gap);
        Self::Split { dir, left: Box::new(left), right: Box::new(right), a, b }
    }
}

/// Exact affine combination of two subtrees `W_L(H) = a_l*H + b_l` and `W_R(H) = a_r*H + b_r`
/// separated by `gap`, returning `(a, b, h_min)`.
#[inline]
fn combine_affine(
    dir: SplitDir,
    a_l: f64,
    b_l: f64,
    h_min_l: f64,
    a_r: f64,
    b_r: f64,
    h_min_r: f64,
    gap: f64,
) -> (f64, f64, f64) {
    match dir {
        SplitDir::Horiz => (a_l + a_r, b_l + b_r + gap, h_min_l.max(h_min_r)),
        SplitDir::Vert => {
            let denom = a_l + a_r;
            let a = (a_l * a_r) / denom;
            let b = (b_l * a_r + b_r * a_l - gap * a_l * a_r) / denom;
            let w_min = (a_l * h_min_l + b_l).max(a_r * h_min_r + b_r);
            let h_min = ((w_min - b) / a).max(0.);
            (a, b, h_min)
        }
    }
}

/// Propagate `h_leaf(H_root) = p * H_root + q` down a collage tree.
fn collect_leaf_affine(node: &CollageNode, p: f64, q: f64, out: &mut Vec<(usize, f64, f64)>) {
    match node {
        CollageNode::Leaf { idx, .. } => out.push((*idx, p, q)),
        CollageNode::Split { dir: SplitDir::Horiz, left, right, .. } => {
            collect_leaf_affine(left, p, q, out);
            collect_leaf_affine(right, p, q, out);
        }
        CollageNode::Split { dir: SplitDir::Vert, left, right, a, b } => {
            let (al, bl) = (left.a(), left.b());
            let (ar, br) = (right.a(), right.b());
            collect_leaf_affine(left, (a * p) / al, (a * q + b - bl) / al, out);
            collect_leaf_affine(right, (a * p) / ar, (a * q + b - br) / ar, out);
        }
    }
}

/// Weight on `|ln(result_aspect / target_aspect)|` scaled to match the `n`-term relative-size sum.
#[inline]
fn collage_aspect_weight(n: usize) -> f64 {
    (0.75 * n as f64).max(1.5)
}

/// Evaluate a collage tree exactly: solve for root height `H` preserving total item area
/// `sum(new_area) == sum(old_area)` (subject to positive leaf sizes), then compute
/// `sum_i |ln(new_area_i / old_area_i) - mean| + aspect_weight * |ln((W/H) / target_aspect)|`.
fn eval_collage_tree(
    root: &CollageNode,
    sizes: &[[f64; 2]],
    target_aspect: f64,
    aspect_weight: f64,
    leaves: &mut Vec<(usize, f64, f64)>,
    logs: &mut Vec<f64>,
) -> (f64, f64) {
    leaves.clear();
    collect_leaf_affine(root, 1., 0., leaves);
    let m = leaves.len();
    if m == 0 { return (f64::INFINITY, 1.); }

    let mut target_area = 0.;
    let mut h_floor = 1e-3f64;
    let mut c2 = 0.;
    let mut c1 = 0.;
    let mut c0 = 0.;
    for &(idx, p, q) in leaves.iter() {
        let [w0, h0] = sizes[idx];
        let r = w0 / h0;
        target_area += w0 * h0;
        let min_h = (h0 * 0.05).clamp(1e-3, 1.0).max((w0 * 0.05).clamp(1e-3, 1.0) / r);
        h_floor = h_floor.max((min_h - q) / p);
        c2 += r * p * p;
        c1 += 2. * r * p * q;
        c0 += r * q * q;
    }

    let area_floor = c2 * h_floor * h_floor + c1 * h_floor + c0;
    let root_h = if area_floor >= target_area || c2 <= 1e-18 {
        h_floor
    } else {
        let disc = (c1 * c1 - 4. * c2 * (c0 - target_area)).max(0.);
        ((-c1 + disc.sqrt()) / (2. * c2)).max(h_floor)
    };
    let root_w = root.a() * root_h + root.b();
    if !(root_w > 0. && root_h > 0. && root_w.is_finite() && root_h.is_finite()) {
        return (f64::INFINITY, root_h);
    }

    logs.clear();
    let mut sum_log = 0.;
    let mut actual_area = 0.;
    for &(idx, p, q) in leaves.iter() {
        let [w0, h0] = sizes[idx];
        let h_i = p * root_h + q;
        if !(h_i > 0. && h_i.is_finite()) {
            return (f64::INFINITY, root_h);
        }
        let r = w0 / h0;
        let new_area = r * h_i * h_i;
        actual_area += new_area;
        let d = (new_area / (w0 * h0)).ln();
        logs.push(d);
        sum_log += d;
    }
    let mean = sum_log / m as f64;
    let size_err: f64 = logs.iter().map(|&d| (d - mean).abs()).sum();
    let aspect_err = ((root_w / root_h) / target_aspect).ln().abs();
    let area_err = if actual_area > target_area * 1.02 {
        (actual_area / target_area).ln().abs() * m as f64
    } else {
        0.
    };
    (size_err + aspect_weight * aspect_err + area_err, root_h)
}

/// Recursively place every leaf of a collage tree inside `[x, y, w, h]` with exact `gap`.
fn place_collage_tree(
    node: &CollageNode,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    gap: f64,
    sizes: &[[f64; 2]],
    out: &mut [([f64; 2], f64)],
) {
    match node {
        CollageNode::Leaf { idx, .. } => {
            let factor = h / sizes[*idx][1];
            out[*idx] = ([x, y], factor);
        }
        CollageNode::Split { dir: SplitDir::Horiz, left, right, .. } => {
            let w_l = left.a() * h + left.b();
            let w_r = right.a() * h + right.b();
            place_collage_tree(left, x, y, w_l, h, gap, sizes, out);
            place_collage_tree(right, x + w_l + gap, y, w_r, h, gap, sizes, out);
        }
        CollageNode::Split { dir: SplitDir::Vert, left, right, .. } => {
            let h_t = (w - left.b()) / left.a();
            let h_b = (w - right.b()) / right.a();
            place_collage_tree(left, x, y, w, h_t, gap, sizes, out);
            place_collage_tree(right, x, y + h_t + gap, w, h_b, gap, sizes, out);
        }
    }
}

const DP_BUCKETS: usize = 10;
const DP_LOG_MIN: f64 = -2.25;
const DP_LOG_MAX: f64 = 2.25;

#[inline]
fn dp_aspect_bucket(aspect: f64) -> usize {
    let ln = aspect.max(1e-6).ln();
    let t = (ln - DP_LOG_MIN) / (DP_LOG_MAX - DP_LOG_MIN);
    ((t * DP_BUCKETS as f64).floor() as isize).clamp(0, (DP_BUCKETS - 1) as isize) as usize
}

#[derive(Clone, Copy)]
struct DpEntry {
    a: f64,
    b: f64,
    h_min: f64,
    err: f64,
    rank: f64,
    left_mask: u8,
    left_slot: u8,
    right_slot: u8,
    dir: SplitDir,
}

fn reconstruct_dp(
    table: &[[Option<DpEntry>; DP_BUCKETS]],
    mask: usize,
    slot: usize,
    items: &[usize],
) -> CollageNode {
    let e = table[mask][slot].unwrap();
    if e.left_mask == 0 {
        let bit = mask.trailing_zeros() as usize;
        return CollageNode::Leaf { idx: items[bit], a: e.a };
    }
    let left_m = e.left_mask as usize;
    let right_m = mask ^ left_m;
    let left = reconstruct_dp(table, left_m, e.left_slot as usize, items);
    let right = reconstruct_dp(table, right_m, e.right_slot as usize, items);
    CollageNode::Split { dir: e.dir, left: Box::new(left), right: Box::new(right), a: e.a, b: e.b }
}

/// Exhaustive subset-DP collage solver for small sets (`m <= 8`).
///
/// For every subset of items, retains the lowest-distortion subtree per log-aspect bucket;
/// at the root evaluates every bucket winner with the exact gap-aware score.
fn collage_dp(
    items: &[usize],
    target_aspect: f64,
    gap: f64,
    sizes: &[[f64; 2]],
    aspect_weight: f64,
    leaves: &mut Vec<(usize, f64, f64)>,
    logs: &mut Vec<f64>,
) -> CollageNode {
    let m = items.len();
    debug_assert!((1..=8).contains(&m));
    if m == 1 {
        let idx = items[0];
        return CollageNode::Leaf { idx, a: sizes[idx][0] / sizes[idx][1] };
    }
    if m == 2 {
        let (mut i0, mut i1) = (items[0], items[1]);
        let (a0, a1) = (sizes[i0][0] * sizes[i0][1], sizes[i1][0] * sizes[i1][1]);
        if a1 > a0 || (a1 == a0 && i1 < i0) { std::mem::swap(&mut i0, &mut i1); }
        let t_h = CollageNode::split(
            SplitDir::Horiz,
            CollageNode::Leaf { idx: i0, a: sizes[i0][0] / sizes[i0][1] },
            CollageNode::Leaf { idx: i1, a: sizes[i1][0] / sizes[i1][1] },
            gap,
        );
        let t_v = CollageNode::split(
            SplitDir::Vert,
            CollageNode::Leaf { idx: i0, a: sizes[i0][0] / sizes[i0][1] },
            CollageNode::Leaf { idx: i1, a: sizes[i1][0] / sizes[i1][1] },
            gap,
        );
        let (sh, _) = eval_collage_tree(&t_h, sizes, target_aspect, aspect_weight, leaves, logs);
        let (sv, _) = eval_collage_tree(&t_v, sizes, target_aspect, aspect_weight, leaves, logs);
        return if sh <= sv { t_h } else { t_v };
    }

    let total_masks = 1usize << m;
    let full_mask = total_masks - 1;
    let mut orig_area = vec![0.; total_masks];
    let mut counts = vec![0u8; total_masks];
    let mut table = vec![[None::<DpEntry>; DP_BUCKETS]; total_masks];

    for bit in 0..m {
        let mask = 1usize << bit;
        let idx = items[bit];
        let [w, h] = sizes[idx];
        let r = w / h;
        orig_area[mask] = w * h;
        counts[mask] = 1;
        table[mask][dp_aspect_bucket(r)] = Some(DpEntry {
            a: r,
            b: 0.,
            h_min: 0.,
            err: 0.,
            rank: 0.,
            left_mask: 0,
            left_slot: 0,
            right_slot: 0,
            dir: SplitDir::Horiz,
        });
    }

    for mask in 1..total_masks {
        if counts[mask] == 1 { continue; }
        let lsb = mask & mask.wrapping_neg();
        let rest = mask ^ lsb;
        orig_area[mask] = orig_area[lsb] + orig_area[rest];
        counts[mask] = counts[lsb] + counts[rest];

        let is_root = mask == full_mask;
        let area_m = orig_area[mask];
        let mut sub = (mask - 1) & mask;
        while sub > 0 {
            let other = mask ^ sub;
            if sub < other {
                let (left_m, right_m) = if orig_area[sub] > orig_area[other]
                    || (orig_area[sub] == orig_area[other] && sub.trailing_zeros() < other.trailing_zeros())
                {
                    (sub, other)
                } else {
                    (other, sub)
                };
                let area_l = orig_area[left_m];
                let area_r = orig_area[right_m];
                let c_l = counts[left_m] as f64;
                let c_r = counts[right_m] as f64;
                let pair_w = 2. * c_l * c_r / (c_l + c_r);

                for ls in 0..DP_BUCKETS {
                    let Some(le) = table[left_m][ls] else { continue };
                    for rs in 0..DP_BUCKETS {
                        let Some(re) = table[right_m][rs] else { continue };
                        for dir in [SplitDir::Horiz, SplitDir::Vert] {
                            let (a, b, h_min) = combine_affine(dir, le.a, le.b, le.h_min, re.a, re.b, re.h_min, gap);
                            let h_est = ((-b + (b * b + 4. * a * area_m).max(0.).sqrt()) / (2. * a))
                                .max(h_min + 1.);
                            let w_est = a * h_est + b;
                            if !(w_est > 1e-6 && h_est > 1e-6) { continue; }
                            let (w_l, h_l, w_r, h_r) = match dir {
                                SplitDir::Horiz => (le.a * h_est + le.b, h_est, re.a * h_est + re.b, h_est),
                                SplitDir::Vert => (w_est, (w_est - le.b) / le.a, w_est, (w_est - re.b) / re.a),
                            };
                            if !(w_l > 1e-6 && h_l > 1e-6 && w_r > 1e-6 && h_r > 1e-6) { continue; }
                            let ratio_l = (w_l * h_l) / area_l;
                            let ratio_r = (w_r * h_r) / area_r;
                            let mismatch = (ratio_l / ratio_r).ln().abs();
                            let err = le.err + re.err + pair_w * mismatch;
                            let est_aspect = w_est / h_est;
                            let bucket = dp_aspect_bucket(est_aspect);
                            let rank = if is_root {
                                err + aspect_weight * (est_aspect / target_aspect).ln().abs()
                            } else {
                                err
                            };
                            let replace = match table[mask][bucket] {
                                None => true,
                                Some(cur) => rank < cur.rank,
                            };
                            if replace {
                                table[mask][bucket] = Some(DpEntry {
                                    a,
                                    b,
                                    h_min,
                                    err,
                                    rank,
                                    left_mask: left_m as u8,
                                    left_slot: ls as u8,
                                    right_slot: rs as u8,
                                    dir,
                                });
                            }
                        }
                    }
                }
            }
            sub = (sub - 1) & mask;
        }
    }

    let mut best_score = f64::INFINITY;
    let mut best_tree: Option<CollageNode> = None;
    for slot in 0..DP_BUCKETS {
        if table[full_mask][slot].is_none() { continue; }
        let cand = reconstruct_dp(&table, full_mask, slot, items);
        let (sc, _) = eval_collage_tree(&cand, sizes, target_aspect, aspect_weight, leaves, logs);
        if sc < best_score {
            best_score = sc;
            best_tree = Some(cand);
        }
    }
    best_tree.unwrap_or_else(|| {
        // Fallback chain if every DP bucket failed (should not happen for valid sizes).
        let mut node = CollageNode::Leaf { idx: items[0], a: sizes[items[0]][0] / sizes[items[0]][1] };
        for &idx in &items[1..] {
            node = CollageNode::split(SplitDir::Horiz, node, CollageNode::Leaf { idx, a: sizes[idx][0] / sizes[idx][1] }, gap);
        }
        node
    })
}

#[derive(Clone, Copy)]
enum SplitStrategy {
    ByArea,
    Alternating,
    ByAspect,
}

fn split_by_area_fraction(ordered: &[usize], sizes: &[[f64; 2]], frac: f64) -> (Vec<usize>, Vec<usize>) {
    let m = ordered.len();
    let total: f64 = ordered.iter().map(|&i| sizes[i][0] * sizes[i][1]).sum();
    let target = total * frac;
    let mut acc = 0.;
    let mut best_k = 1usize;
    let mut best_diff = f64::INFINITY;
    for (pos, &idx) in ordered.iter().enumerate().take(m - 1) {
        acc += sizes[idx][0] * sizes[idx][1];
        let diff = (acc - target).abs();
        if diff < best_diff {
            best_diff = diff;
            best_k = pos + 1;
        }
    }
    (ordered[..best_k].to_vec(), ordered[best_k..].to_vec())
}

fn split_alternating(by_area: &[usize], sizes: &[[f64; 2]]) -> (Vec<usize>, Vec<usize>) {
    let mut left = Vec::with_capacity(by_area.len() / 2 + 1);
    let mut right = Vec::with_capacity(by_area.len() / 2 + 1);
    let (mut area_l, mut area_r) = (0., 0.);
    for &idx in by_area {
        let a = sizes[idx][0] * sizes[idx][1];
        if left.is_empty() || (!right.is_empty() && area_l <= area_r) {
            left.push(idx);
            area_l += a;
        } else {
            right.push(idx);
            area_r += a;
        }
    }
    if right.is_empty() && left.len() >= 2 {
        right.push(left.pop().unwrap());
    }
    (left, right)
}

fn child_target_aspects(
    dir: SplitDir,
    area_l: f64,
    area_r: f64,
    target_r: f64,
    gap: f64,
) -> (f64, f64) {
    let total = (area_l + area_r).max(1e-6);
    let est_h = (total / target_r.max(1e-6)).sqrt().max(1.);
    let est_w = est_h * target_r;
    match dir {
        SplitDir::Horiz => {
            let w_avail = (est_w - gap).max(est_w * 0.5).max(1.);
            let rl = (w_avail * (area_l / total) / est_h).clamp(0.1, 10.);
            let rr = (w_avail * (area_r / total) / est_h).clamp(0.1, 10.);
            (rl, rr)
        }
        SplitDir::Vert => {
            let h_avail = (est_h - gap).max(est_h * 0.5).max(1.);
            let rl = (est_w / (h_avail * (area_l / total))).clamp(0.1, 10.);
            let rr = (est_w / (h_avail * (area_r / total))).clamp(0.1, 10.);
            (rl, rr)
        }
    }
}

/// Fast recursive collage builder for `m > sub_dp_limit`, dropping into exact `collage_dp` at leaves.
fn collage_recursive(
    items: &[usize],
    target_r: f64,
    gap: f64,
    sizes: &[[f64; 2]],
    strategy: SplitStrategy,
    sub_dp_limit: usize,
    depth: usize,
    leaves: &mut Vec<(usize, f64, f64)>,
    logs: &mut Vec<f64>,
) -> CollageNode {
    let m = items.len();
    if m <= sub_dp_limit {
        return collage_dp(items, target_r, gap, sizes, collage_aspect_weight(m), leaves, logs);
    }

    let mut by_area = items.to_vec();
    by_area.sort_by(|&a, &b| {
        (sizes[b][0] * sizes[b][1])
            .total_cmp(&(sizes[a][0] * sizes[a][1]))
            .then(a.cmp(&b))
    });

    let (mut left_items, mut right_items) = match strategy {
        SplitStrategy::ByArea => split_by_area_fraction(&by_area, sizes, 0.5),
        SplitStrategy::Alternating => split_alternating(&by_area, sizes),
        SplitStrategy::ByAspect => {
            let mut by_aspect = items.to_vec();
            by_aspect.sort_by(|&a, &b| {
                (sizes[b][0] / sizes[b][1])
                    .total_cmp(&(sizes[a][0] / sizes[a][1]))
                    .then(a.cmp(&b))
            });
            split_by_area_fraction(&by_aspect, sizes, 0.5)
        }
    };

    let area_l: f64 = left_items.iter().map(|&i| sizes[i][0] * sizes[i][1]).sum();
    let area_r: f64 = right_items.iter().map(|&i| sizes[i][0] * sizes[i][1]).sum();
    let (area_l, area_r) = if area_r > area_l {
        std::mem::swap(&mut left_items, &mut right_items);
        (area_r, area_l)
    } else {
        (area_l, area_r)
    };

    let try_both_dirs = depth <= 1 && (0.75..=1.35).contains(&target_r);
    let dirs: &[SplitDir] = if try_both_dirs {
        &[SplitDir::Horiz, SplitDir::Vert]
    } else if target_r >= 1.0 {
        &[SplitDir::Horiz]
    } else {
        &[SplitDir::Vert]
    };

    let mut best: Option<(f64, CollageNode)> = None;
    let weight = collage_aspect_weight(m);
    for &dir in dirs {
        let (rl, rr) = child_target_aspects(dir, area_l, area_r, target_r, gap);
        let left = collage_recursive(&left_items, rl, gap, sizes, strategy, sub_dp_limit, depth + 1, leaves, logs);
        let right = collage_recursive(&right_items, rr, gap, sizes, strategy, sub_dp_limit, depth + 1, leaves, logs);
        let node = CollageNode::split(dir, left, right, gap);
        if dirs.len() == 1 {
            return node;
        }
        let (sc, _) = eval_collage_tree(&node, sizes, target_r, weight, leaves, logs);
        if best.as_ref().is_none_or(|(b, _)| sc < *b) {
            best = Some((sc, node));
        }
    }
    best.unwrap().1
}

/// Top-level solver for `n > 8`: explores diverse root splits (area fractions, hero isolation,
/// alternating, aspect-grouped) across both split directions and keeps the lowest exact score.
fn collage_large(
    items: &[usize],
    target_aspect: f64,
    gap: f64,
    sizes: &[[f64; 2]],
    leaves: &mut Vec<(usize, f64, f64)>,
    logs: &mut Vec<f64>,
) -> Option<CollageNode> {
    let n = items.len();
    let sub_dp_limit = if n <= 24 { 6 } else if n <= 80 { 5 } else if n <= 160 { 4 } else { 3 };
    let aspect_weight = collage_aspect_weight(n);

    let mut by_area = items.to_vec();
    by_area.sort_by(|&a, &b| {
        (sizes[b][0] * sizes[b][1])
            .total_cmp(&(sizes[a][0] * sizes[a][1]))
            .then(a.cmp(&b))
    });
    let total_area: f64 = by_area.iter().map(|&i| sizes[i][0] * sizes[i][1]).sum();

    let mut candidates: Vec<(Vec<usize>, Vec<usize>, SplitStrategy)> = Vec::new();
    let mut push_cand = |mut l: Vec<usize>, mut r: Vec<usize>, strat: SplitStrategy| {
        if l.is_empty() || r.is_empty() { return; }
        let al: f64 = l.iter().map(|&i| sizes[i][0] * sizes[i][1]).sum();
        let ar: f64 = r.iter().map(|&i| sizes[i][0] * sizes[i][1]).sum();
        if ar > al { std::mem::swap(&mut l, &mut r); }
        candidates.push((l, r, strat));
    };

    // Area-sorted prefix splits (including isolating a dominant hero image).
    let mut seen_k = BTreeSet::new();
    if sizes[by_area[0]][0] * sizes[by_area[0]][1] >= total_area * 0.20 {
        seen_k.insert(1usize);
        push_cand(by_area[..1].to_vec(), by_area[1..].to_vec(), SplitStrategy::ByArea);
    }
    let fracs: &[f64] = if n <= 80 { &[0.33, 0.50, 0.67] } else { &[0.50] };
    for &frac in fracs {
        let (l, r) = split_by_area_fraction(&by_area, sizes, frac);
        if seen_k.insert(l.len()) {
            push_cand(l, r, SplitStrategy::ByArea);
        }
    }

    // Balanced-area alternation (distributes large items across both sides).
    let (al_l, al_r) = split_alternating(&by_area, sizes);
    push_cand(al_l, al_r, SplitStrategy::Alternating);

    // Aspect-sorted split (groups landscapes together and portraits together).
    let mut by_aspect = items.to_vec();
    by_aspect.sort_by(|&a, &b| {
        (sizes[b][0] / sizes[b][1])
            .total_cmp(&(sizes[a][0] / sizes[a][1]))
            .then(a.cmp(&b))
    });
    let (as_l, as_r) = split_by_area_fraction(&by_aspect, sizes, 0.50);
    push_cand(as_l, as_r, SplitStrategy::ByAspect);

    let mut best_score = f64::INFINITY;
    let mut best_tree: Option<CollageNode> = None;
    for (left_items, right_items, strategy) in candidates {
        let area_l: f64 = left_items.iter().map(|&i| sizes[i][0] * sizes[i][1]).sum();
        let area_r = total_area - area_l;
        for dir in [SplitDir::Horiz, SplitDir::Vert] {
            let (rl, rr) = child_target_aspects(dir, area_l, area_r, target_aspect, gap);
            let left = collage_recursive(&left_items, rl, gap, sizes, strategy, sub_dp_limit, 1, leaves, logs);
            let right = collage_recursive(&right_items, rr, gap, sizes, strategy, sub_dp_limit, 1, leaves, logs);
            let root = CollageNode::split(dir, left, right, gap);
            let (sc, _) = eval_collage_tree(&root, sizes, target_aspect, aspect_weight, leaves, logs);
            if best_tree.is_none() || sc < best_score {
                best_score = sc;
                best_tree = Some(root);
            }
        }
    }
    best_tree
}

/// Ordered Smart fit collage (after a sort command): strict reading order (rows stacked top-to-bottom,
/// items left-to-right within each row), every row spanning the full rectangle width with zero holes.
fn collage_ordered(
    sizes: &[[f64; 2]],
    order: &[usize],
    gap: f64,
    target_aspect: f64,
    leaves: &mut Vec<(usize, f64, f64)>,
    logs: &mut Vec<f64>,
) -> Option<CollageNode> {
    let n = order.len();
    if n == 0 { return None; }
    if n == 1 {
        let idx = order[0];
        return Some(CollageNode::Leaf { idx, a: sizes[idx][0] / sizes[idx][1] });
    }
    let mut pref_r = vec![0.; n + 1];
    let mut pref_lh = vec![0.; n + 1];
    let mut pref_lh2 = vec![0.; n + 1];
    let mut total_area = 0.;
    for (t, &idx) in order.iter().enumerate() {
        let [w, h] = sizes[idx];
        pref_r[t + 1] = pref_r[t] + w / h;
        let lh = h.ln();
        pref_lh[t + 1] = pref_lh[t] + lh;
        pref_lh2[t + 1] = pref_lh2[t] + lh * lh;
        total_area += w * h;
    }
    let total_r = pref_r[n];
    let base_h = (total_area / total_r).sqrt().max(1.);
    let ideal_rows = (total_r / target_aspect).sqrt().clamp(1., n as f64);

    let mut row_counts = Vec::new();
    if n <= 32 {
        for r in 1..=n { row_counts.push(r as f64); }
    } else {
        let r_min = (ideal_rows * 0.45).max(1.);
        let r_max = (ideal_rows * 2.2).min(n as f64);
        let span = (r_max / r_min).max(1.);
        for k in 0..=16 {
            row_counts.push(r_min * span.powf(k as f64 / 16.));
        }
    }

    let mut widths: Vec<f64> = row_counts
        .into_iter()
        .map(|r| (base_h * (total_r / r) + gap * (n as f64 / r - 1.).max(0.)).max(1.))
        .collect();
    widths.sort_by(f64::total_cmp);
    widths.dedup_by(|a, b| (*a - *b).abs() <= b.abs() * 1e-2);

    let use_dp = n <= 160;
    let mut dp = if use_dp { vec![0.; n + 1] } else { Vec::new() };
    let mut prev = if use_dp { vec![0usize; n + 1] } else { Vec::new() };
    let mut rows: Vec<(usize, usize)> = Vec::new();
    let aspect_weight = collage_aspect_weight(n);

    let build_row_tree = |rows: &[(usize, usize)]| -> CollageNode {
        let mut row_nodes: Vec<CollageNode> = rows
            .iter()
            .map(|&(a, b)| {
                let mut cur = CollageNode::Leaf { idx: order[a], a: sizes[order[a]][0] / sizes[order[a]][1] };
                for &idx in &order[a + 1..b] {
                    cur = CollageNode::split(SplitDir::Horiz, cur, CollageNode::Leaf { idx, a: sizes[idx][0] / sizes[idx][1] }, gap);
                }
                cur
            })
            .collect();
        let mut root = row_nodes.remove(0);
        for rn in row_nodes {
            root = CollageNode::split(SplitDir::Vert, root, rn, gap);
        }
        root
    };

    let mut best_score = f64::INFINITY;
    let mut best_tree: Option<CollageNode> = None;

    for &w in &widths {
        rows.clear();
        if use_dp {
            dp.fill(f64::INFINITY);
            prev.fill(0);
            dp[0] = 0.;
            for a in 0..n {
                let base = dp[a];
                if !base.is_finite() { continue; }
                for b in (a + 1)..=n {
                    let k = b - a;
                    let sum_r = pref_r[b] - pref_r[a];
                    let avail = w - gap * (k - 1) as f64;
                    if avail <= 1e-3 && k > 1 { break; }
                    let row_h = (avail.max(1e-3) / sum_r).max(1e-3);
                    let lr = row_h.ln();
                    let s1 = pref_lh[b] - pref_lh[a];
                    let s2 = pref_lh2[b] - pref_lh2[a];
                    let cost = (k as f64 * lr * lr - 2. * lr * s1 + s2).max(0.);
                    let cand = base + cost;
                    if cand < dp[b] {
                        dp[b] = cand;
                        prev[b] = a;
                    }
                    if row_h < base_h * 0.25 && k > 1 { break; }
                }
            }
            let mut cur = n;
            while cur > 0 {
                let start = prev[cur];
                rows.push((start, cur));
                cur = start;
            }
            rows.reverse();
        } else {
            let mut a = 0;
            while a < n {
                let mut best_b = a + 1;
                let mut best_err = f64::INFINITY;
                for b in (a + 1)..=n {
                    let k = b - a;
                    let sum_r = pref_r[b] - pref_r[a];
                    let avail = w - gap * (k - 1) as f64;
                    if avail <= 1e-3 && k > 1 { break; }
                    let row_h = (avail.max(1e-3) / sum_r).max(1e-3);
                    let err = (row_h / base_h).ln().abs();
                    if err < best_err {
                        best_err = err;
                        best_b = b;
                    }
                    if row_h <= base_h { break; }
                }
                rows.push((a, best_b));
                a = best_b;
            }
        }
        let tree = build_row_tree(&rows);
        let (sc, _) = eval_collage_tree(&tree, sizes, target_aspect, aspect_weight, leaves, logs);
        if best_tree.is_none() || sc < best_score {
            best_score = sc;
            best_tree = Some(tree);
        }
    }
    best_tree
}

/// Smart fit collage: recursively build a nested guillotine binary split tree that resizes items
/// (preserving every item's aspect ratio and relative size hierarchy) to fill a single hole-free
/// rectangle with uniform board gaps `gap` matching `aspect`, with total item area preserved.
/// With `order`, strict reading order is preserved while still filling a hole-free rectangle.
fn smart_fit(sizes: &[[f64; 2]], order: Option<&[usize]>, gap: f64, aspect: f64) -> Vec<([f64; 2], f64)> {
    let n = sizes.len();
    if n == 0 { return Vec::new(); }
    if n == 1 { return vec![([0., 0.], 1.)]; }
    let order = order.filter(|o| o.len() == n && o.iter().all(|&i| i < n));
    let placed_ok = |p: &Vec<([f64; 2], f64)>| {
        p.len() == n && p.iter().all(|(pos, f)| pos[0].is_finite() && pos[1].is_finite() && f.is_finite() && *f > 0.)
    };
    if let Some(p) = smart_fit_tree(sizes, order, gap, aspect).filter(|p| placed_ok(p)) {
        return p;
    }
    // Fallback 1: justified rows. Fallback 2: the old position-only layout.
    let j = justify(sizes, order, gap, aspect);
    if placed_ok(&j) { return j; }
    stack_positions(sizes, order, gap).into_iter().map(|p| (p, 1.)).collect()
}

fn smart_fit_tree(sizes: &[[f64; 2]], order: Option<&[usize]>, gap: f64, aspect: f64) -> Option<Vec<([f64; 2], f64)>> {
    let n = sizes.len();
    let gap = if gap.is_finite() { gap.max(0.) } else { 0. };
    let target_aspect = if aspect.is_finite() && aspect > 0. { aspect } else { 16. / 9. };

    let valid: Vec<usize> = (0..n).filter(|&i| !is_tiny_size(sizes[i])).collect();
    if valid.len() < 2 {
        return Some(fit_fixed(sizes, order, gap, target_aspect).into_iter().map(|p| (p, 1.)).collect());
    }
    if valid.len() < n {
        // Mixed valid and degenerate zero-size items: lay out valid items as collage, fixed beside.
        let fixed: Vec<usize> = (0..n).filter(|&i| is_tiny_size(sizes[i])).collect();
        return Some(fit_mixed_sizes(sizes, &valid, &fixed, order, gap, target_aspect));
    }

    let mut leaves = Vec::with_capacity(n);
    let mut logs = Vec::with_capacity(n);
    let tree = if let Some(ord) = order {
        collage_ordered(sizes, ord, gap, target_aspect, &mut leaves, &mut logs)?
    } else if n <= 8 {
        let items: Vec<usize> = (0..n).collect();
        collage_dp(&items, target_aspect, gap, sizes, collage_aspect_weight(n), &mut leaves, &mut logs)
    } else {
        let items: Vec<usize> = (0..n).collect();
        collage_large(&items, target_aspect, gap, sizes, &mut leaves, &mut logs)?
    };

    let (_, root_h) = eval_collage_tree(&tree, sizes, target_aspect, collage_aspect_weight(n), &mut leaves, &mut logs);
    let root_w = tree.a() * root_h + tree.b();
    let mut out = vec![([0., 0.], 1.); n];
    place_collage_tree(&tree, 0., 0., root_w, root_h, gap, sizes, &mut out);
    Some(out)
}

/// Only images, GIFs and videos scale during Smart fit; text, notes, tables, frames and shapes
/// keep their exact sizes and are placed as fixed boxes.
fn is_fit_scalable(node: &Node) -> bool {
    matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video)
        && node.width > 0.
        && node.height > 0.
        && node.width.is_finite()
        && node.height.is_finite()
}

/// Target aspect for Smart fit: the selection's current bounding box aspect when an explicit
/// selection has a sensible non-ribbon proportion, otherwise fall back to the viewport aspect.
fn fit_target_aspect(core: Option<&Core>, boxes: &[[f64; 4]], has_selection: bool) -> f64 {
    if has_selection && boxes.len() >= 2 {
        let min_x = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
        let min_y = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
        let max_x = boxes.iter().map(|b| b[0] + b[2]).fold(f64::NEG_INFINITY, f64::max);
        let max_y = boxes.iter().map(|b| b[1] + b[3]).fold(f64::NEG_INFINITY, f64::max);
        let w = max_x - min_x;
        let h = max_y - min_y;
        if w > 1. && h > 1. {
            let a = w / h;
            if a.is_finite() && (0.25..=4.0).contains(&a) {
                return a;
            }
        }
    }
    core.and_then(fit_area).map_or(16. / 9., |a| a[2] / a[3])
}

/// Reading-ordered mixed layout: consecutive runs of scalable items become collage blocks, runs of
/// fixed-size items become row blocks, and the blocks stack top-to-bottom in `order`.
fn fit_mixed_ordered(
    sizes: &[[f64; 2]],
    scalable_idx: &[usize],
    order: &[usize],
    gap: f64,
    target_aspect: f64,
) -> Vec<([f64; 2], f64)> {
    let mut out = vec![([0., 0.], 1.); sizes.len()];
    let is_scalable = |i: usize| scalable_idx.contains(&i);
    let mut runs: Vec<(bool, Vec<usize>)> = Vec::new();
    for &i in order {
        if i >= sizes.len() { continue; }
        let sc = is_scalable(i);
        match runs.last_mut() {
            Some((kind, v)) if *kind == sc => v.push(i),
            _ => runs.push((sc, vec![i])),
        }
    }
    let max_fw = order.iter().filter(|&&i| i < sizes.len() && !is_scalable(i)).map(|&i| clean_dim(sizes[i][0])).fold(0., f64::max);
    // Collage blocks first (their width sets the fixed blocks' wrap width).
    let mut blocks: Vec<Option<Vec<([f64; 2], f64)>>> = Vec::new();
    let mut width = max_fw;
    for (sc, idxs) in &runs {
        if *sc && idxs.len() >= 2 {
            let sub: Vec<[f64; 2]> = idxs.iter().map(|&i| sizes[i]).collect();
            let seq: Vec<usize> = (0..sub.len()).collect();
            let placed = smart_fit(&sub, Some(&seq), gap, target_aspect);
            for (k, &i) in idxs.iter().enumerate() {
                width = width.max(placed[k].0[0] + sizes[i][0] * placed[k].1);
            }
            blocks.push(Some(placed));
        } else {
            blocks.push(None);
        }
    }
    let width = width.max(1.);
    let mut y = 0.;
    for ((sc, idxs), block) in runs.iter().zip(blocks) {
        let mut block_h = 0f64;
        if let Some(placed) = block {
            for (k, &i) in idxs.iter().enumerate() {
                let (p, f) = placed[k];
                out[i] = ([p[0], y + p[1]], f);
                block_h = block_h.max(p[1] + sizes[i][1] * f);
            }
        } else if *sc {
            let i = idxs[0];
            out[i] = ([0., y], 1.);
            block_h = clean_dim(sizes[i][1]);
        } else {
            let sub: Vec<[f64; 2]> = idxs.iter().map(|&i| [clean_dim(sizes[i][0]), clean_dim(sizes[i][1])]).collect();
            let seq: Vec<usize> = (0..sub.len()).collect();
            let (pos, _, h) = fit_rows(&sub, &seq, width, gap);
            for (k, &i) in idxs.iter().enumerate() {
                out[i] = ([pos[k][0], y + pos[k][1]], 1.);
            }
            block_h = h;
        }
        y += block_h + gap;
    }
    out
}

/// Lay out a mixed set of scalable items (as a tight collage) and fixed-size items (placed beside
/// or below the collage with exact `gap`, keeping scale `1.0`).
fn fit_mixed_sizes(
    sizes: &[[f64; 2]],
    scalable_idx: &[usize],
    fixed_idx: &[usize],
    order: Option<&[usize]>,
    gap: f64,
    target_aspect: f64,
) -> Vec<([f64; 2], f64)> {
    if let Some(ord) = order.filter(|o| o.len() == sizes.len() && !scalable_idx.is_empty() && !fixed_idx.is_empty()) {
        return fit_mixed_ordered(sizes, scalable_idx, ord, gap, target_aspect);
    }
    let mut out = vec![([0., 0.], 1.); sizes.len()];

    let project_order = |subset: &[usize]| -> Option<Vec<usize>> {
        let ord = order?;
        let mut pos_in_sub = BTreeMap::new();
        for (local, &orig) in subset.iter().enumerate() {
            pos_in_sub.insert(orig, local);
        }
        Some(ord.iter().filter_map(|orig| pos_in_sub.get(orig).copied()).collect())
    };

    // 1. Lay out scalable items at (0, 0) as a tight collage.
    let s_sizes: Vec<[f64; 2]> = scalable_idx.iter().map(|&i| sizes[i]).collect();
    let s_order = project_order(scalable_idx);
    let s_placed = if s_sizes.len() >= 2 {
        smart_fit(&s_sizes, s_order.as_deref(), gap, target_aspect)
    } else {
        vec![([0., 0.], 1.)]
    };
    let (mut cw, mut ch, mut content_area) = (0f64, 0f64, 0f64);
    for (local, &orig) in scalable_idx.iter().enumerate() {
        let (p, sc) = s_placed[local];
        out[orig] = (p, sc);
        let w = sizes[orig][0] * sc;
        let h = sizes[orig][1] * sc;
        cw = cw.max(p[0] + w);
        ch = ch.max(p[1] + h);
        content_area += w * h;
    }

    // 2. Lay out fixed items (scale = 1.0) either below or right of the collage with exact `gap`.
    let f_sizes: Vec<[f64; 2]> = fixed_idx.iter().map(|&i| sizes[i]).collect();
    for s in &f_sizes {
        content_area += s[0].max(0.) * s[1].max(0.);
    }
    let f_order = project_order(fixed_idx);
    let f_seq: Vec<usize> = f_order.clone().unwrap_or_else(|| (0..f_sizes.len()).collect());
    let max_fw = f_sizes.iter().map(|s| s[0]).fold(0., f64::max);

    let (below_pos, below_w, below_h) = if f_sizes.len() == 1 {
        (vec![[0., 0.]], f_sizes[0][0], f_sizes[0][1])
    } else {
        let w_lim = cw.max(max_fw).max(1.);
        if f_order.is_some() {
            fit_rows(&f_sizes, &f_seq, w_lim, gap)
        } else {
            let r = fit_rows(&f_sizes, &f_seq, w_lim, gap);
            let s = skyline(&f_sizes, &f_seq, w_lim, gap);
            if s.1 * s.2 < r.1 * r.2 * 0.97 { s } else { r }
        }
    };
    let tot_w_a = cw.max(below_w);
    let tot_h_a = ch + gap + below_h;
    let score_a = ((tot_w_a / tot_h_a.max(1e-6)) / target_aspect).ln().abs()
        + 0.5 * (1. - content_area / (tot_w_a * tot_h_a).max(1e-6));

    let right_aspect = ((ch * target_aspect - cw - gap).max(max_fw) / ch.max(1.)).clamp(0.25, 4.);
    let right_pos = if f_sizes.len() == 1 {
        vec![[0., 0.]]
    } else {
        fit_fixed(&f_sizes, f_order.as_deref(), gap, right_aspect)
    };
    let (right_w, right_h) = f_sizes
        .iter()
        .zip(&right_pos)
        .fold((0f64, 0f64), |(w, h), (s, p)| (w.max(p[0] + s[0]), h.max(p[1] + s[1])));
    let tot_w_b = cw + gap + right_w;
    let tot_h_b = ch.max(right_h);
    let score_b = ((tot_w_b / tot_h_b.max(1e-6)) / target_aspect).ln().abs()
        + 0.5 * (1. - content_area / (tot_w_b * tot_h_b).max(1e-6));

    let (chosen_pos, ox, oy) = if score_a <= score_b {
        (below_pos, 0., ch + gap)
    } else {
        (right_pos, cw + gap, 0.)
    };
    for (local, &orig) in fixed_idx.iter().enumerate() {
        out[orig] = ([ox + chosen_pos[local][0], oy + chosen_pos[local][1]], 1.);
    }
    out
}

/// Lay out `nodes` using Smart fit rules: scale images/videos into a hole-free collage, keep
/// non-media nodes at their exact size as fixed boxes.
fn fit_nodes(
    nodes: &[&Node],
    boxes: &[[f64; 4]],
    order: Option<&[usize]>,
    gap: f64,
    target_aspect: f64,
    keep_sizes: bool,
) -> Vec<Node> {
    let sizes: Vec<[f64; 2]> = boxes.iter().map(|b| [b[2], b[3]]).collect();
    let x = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
    let y = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);

    let mut scalable_idx = Vec::new();
    let mut fixed_idx = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if is_fit_scalable(n) && !is_tiny_size(sizes[i]) {
            scalable_idx.push(i);
        } else {
            fixed_idx.push(i);
        }
    }

    let placed: Vec<([f64; 2], f64)> = if scalable_idx.is_empty() || keep_sizes {
        fit_fixed(&sizes, order, gap, target_aspect).into_iter().map(|p| (p, 1.)).collect()
    } else if fixed_idx.is_empty() {
        smart_fit(&sizes, order, gap, target_aspect)
    } else {
        fit_mixed_sizes(&sizes, &scalable_idx, &fixed_idx, order, gap, target_aspect)
    };

    nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let (pos, factor) = placed[i];
            let mut next = if !is_fit_scalable(n) || (factor - 1.).abs() < 1e-9 {
                (*n).clone()
            } else {
                scale(n, factor)
            };
            let nb = bounds(&next);
            next.x += x + pos[0] - nb[0];
            next.y += y + pos[1] - nb[1];
            next
        })
        .collect()
}

/// Lay `nodes` out with smart fit at their top-left corner as one undo step without moving the camera.
/// `keep_sizes`: place the items in `order` without scaling any of them (sorts only move things).
fn commit_fit(core: &mut Core, nodes: &[Node], order: Option<&[usize]>, has_selection: bool, keep_sizes: bool) -> Vec<Effect> {
    if nodes.len() < 2 { return Vec::new(); }
    let boxes: Vec<_> = nodes.iter().map(bounds).collect();
    let aspect = fit_target_aspect(Some(core), &boxes, has_selection);
    let gap = gap_of(core);
    let refs: Vec<&Node> = nodes.iter().collect();
    let arranged = fit_nodes(&refs, &boxes, order, gap, aspect, keep_sizes);
    let Some(board) = &core.board else { return Vec::new() };
    let arranged_ids: BTreeSet<&str> = arranged.iter().map(|n| n.id.as_str()).collect();
    let mut updated: Vec<Node> = arranged.iter().filter(|n| board.get(&n.id) != Some(*n)).cloned().collect();
    // If a standalone Frame/Page was moved as a fixed box, carry any items contained inside it
    // (including co-selected children, which are not part of the layout pool).
    let mut carried: Vec<(Node, [f64; 2])> = Vec::new();
    for (orig, next) in nodes.iter().zip(&arranged) {
        if !container(orig) { continue; }
        let dx = next.x - orig.x;
        let dy = next.y - orig.y;
        if dx.abs() < 1e-6 && dy.abs() < 1e-6 { continue; }
        for child in board.items() {
            if !child.locked
                && !arranged_ids.contains(child.id.as_str())
                && contains(orig, child)
                && !carried.iter().any(|(c, _)| c.id == child.id)
            {
                carried.push((child.clone(), [dx, dy]));
            }
        }
    }
    // Every moved box (old rect -> new rect) so child connectors can map bound endpoints.
    let mut moved_rects: Vec<(String, [f64; 4], [f64; 4])> = Vec::new();
    for n in &arranged {
        if let Some(old) = board.committed(&n.id) {
            moved_rects.push((n.id.clone(), [old.x, old.y, old.width, old.height], [n.x, n.y, n.width, n.height]));
        }
    }
    for (child, d) in &carried {
        if child.kind != Kind::Connector {
            moved_rects.push((child.id.clone(), [child.x, child.y, child.width, child.height],
                [child.x + d[0], child.y + d[1], child.width, child.height]));
        }
    }
    let map_pt = |pt: [f64; 2], old: [f64; 4], new: [f64; 4]| -> [f64; 2] {
        let fx = if old[2] > 0. { (pt[0] - old[0]) / old[2] } else { 0. };
        let fy = if old[3] > 0. { (pt[1] - old[1]) / old[3] } else { 0. };
        [new[0] + if old[2] > 0. { fx * new[2] } else { pt[0] - old[0] },
         new[1] + if old[3] > 0. { fy * new[3] } else { pt[1] - old[1] }]
    };
    for (child, d) in carried {
        let mut moved = child.clone();
        if child.kind == Kind::Connector && child.points.len() >= 2 {
            // Bound endpoints follow their targets; free endpoints travel with the frame.
            for (end, binding) in [(0usize, &child.start_binding), (1usize, &child.end_binding)] {
                let abs = [child.x + child.points[end][0], child.y + child.points[end][1]];
                let target = binding.as_deref().and_then(|id| moved_rects.iter().find(|(m, _, _)| m == id));
                let new_abs = match (binding.as_deref(), target) {
                    (_, Some((_, old, new))) => map_pt(abs, *old, *new),
                    (Some(id), None) if board.get(id).is_some() => abs,
                    _ => [abs[0] + d[0], abs[1] + d[1]],
                };
                moved.points[end] = [new_abs[0] - child.x, new_abs[1] - child.y];
            }
        } else {
            moved.x += d[0];
            moved.y += d[1];
        }
        if !updated.iter().any(|u| u.id == moved.id) {
            updated.push(moved);
        }
    }
    let mut effects = Vec::new();
    if !updated.is_empty() {
        crate::follow_connectors_at(board, &mut updated, core.camera.zoom);
        effects = core.commit_board(Command::Put { items: updated });
    }
    if !effects.contains(&Effect::View) { effects.push(Effect::View); }
    effects
}

/// Sizes that can't be scaled into a row (zero or invalid); thin items still scale.
fn is_tiny_size(s: [f64; 2]) -> bool {
    !(s[0] > 0. && s[1] > 0. && s[0].is_finite() && s[1].is_finite() && (s[0] * s[1]).is_finite())
}

/// Sizes for [`justify`]: an item whose own width or height is zero can't go through [`scale`], so it is
/// laid out as a fixed-width, zero-height item and keeps its size.
fn justify_sizes(nodes: &[&Node], boxes: &[[f64; 4]]) -> Vec<[f64; 2]> {
    nodes.iter().zip(boxes).map(|(n, b)| if n.width > 0. && n.height > 0. { [b[2], b[3]] } else { [b[2], 0.] }).collect()
}

/// Row-partition DP. Row heights must stay within `spread` of each other: the DP runs inside a few
/// height windows (`[lo, lo * spread]`, centred around `target_h`) and keeps the cheapest feasible
/// partition. When no window admits a partition (e.g. 3 squares: one row or 2+1), the unconstrained
/// DP result is used and the caller's score decides.
fn justify_partition_dp(
    n: usize,
    pref_r: &[f64],
    pref_f: &[f64],
    width: f64,
    target_h: f64,
    gap: f64,
    spread: f64,
    dp: &mut [f64],
    prev: &mut [usize],
    rows: &mut Vec<(usize, usize)>,
) {
    let centers: &[f64] = if n <= 60 { &[0.6, 0.8, 1.0, 1.25, 1.6] } else if n <= 160 { &[0.8, 1.0, 1.25] } else { &[1.0] };
    let half = spread.max(1.).sqrt();
    let mut best_cost = f64::INFINITY;
    let mut best_rows: Vec<(usize, usize)> = Vec::new();
    for &c in centers {
        let window = Some((target_h * c / half, target_h * c * half));
        if justify_dp_pass(n, pref_r, pref_f, width, target_h, gap, window, dp, prev) && dp[n] < best_cost {
            best_cost = dp[n];
            justify_dp_rows(n, prev, &mut best_rows);
        }
    }
    if best_rows.is_empty() {
        justify_dp_pass(n, pref_r, pref_f, width, target_h, gap, None, dp, prev);
        justify_dp_rows(n, prev, &mut best_rows);
    }
    rows.clear();
    rows.extend_from_slice(&best_rows);
}

fn justify_dp_rows(n: usize, prev: &[usize], rows: &mut Vec<(usize, usize)>) {
    rows.clear();
    let mut cur = n;
    while cur > 0 {
        let start = prev[cur];
        rows.push((start, cur));
        cur = start;
    }
    rows.reverse();
}

/// One DP pass; returns whether a full partition exists. `window` bounds every scalable row height.
fn justify_dp_pass(
    n: usize,
    pref_r: &[f64],
    pref_f: &[f64],
    width: f64,
    target_h: f64,
    gap: f64,
    window: Option<(f64, f64)>,
    dp: &mut [f64],
    prev: &mut [usize],
) -> bool {
    dp.fill(f64::INFINITY);
    prev.fill(0);
    dp[0] = 0.;
    for a in 0..n {
        let base = dp[a];
        if !base.is_finite() { continue; }
        for b in (a + 1)..=n {
            let k = b - a;
            let sum_r = pref_r[b] - pref_r[a];
            let sum_f = pref_f[b] - pref_f[a];
            let avail = width - gap * (k - 1) as f64 - sum_f;
            if avail <= 1e-6 && k > 1 { break; }
            let h_row = if sum_r > 0. { avail.max(1e-3) / sum_r } else { target_h };
            if let Some((lo, hi)) = window {
                if sum_r > 0. {
                    if h_row < lo { break; }
                    if h_row > hi { continue; }
                }
            }
            let ratio = (h_row / target_h).clamp(1e-4, 1e4);
            let diff = ratio - 1. / ratio;
            let row_cost = diff * diff;
            let cand = base + row_cost;
            if cand < dp[b] {
                dp[b] = cand;
                prev[b] = a;
            }
            if window.is_none() && sum_r > 0. && h_row < target_h * 0.35 { break; }
        }
    }
    dp[n].is_finite()
}

fn justify_partition_greedy(
    n: usize,
    pref_r: &[f64],
    pref_f: &[f64],
    width: f64,
    target_h: f64,
    gap: f64,
    rows: &mut Vec<(usize, usize)>,
) {
    rows.clear();
    let row_err = |h: f64| {
        let ratio = (h / target_h).clamp(1e-4, 1e4);
        (ratio - 1. / ratio).abs()
    };
    let mut a = 0;
    while a < n {
        let mut best_b = a + 1;
        let mut prev_err = f64::INFINITY;
        for b in (a + 1)..=n {
            let k = b - a;
            let sum_r = pref_r[b] - pref_r[a];
            let sum_f = pref_f[b] - pref_f[a];
            let avail = width - gap * (k - 1) as f64 - sum_f;
            if avail <= 1e-6 {
                if k > 1 { break; }
                best_b = b;
                break;
            }
            let h_row = if sum_r > 0. { avail / sum_r } else { target_h };
            let err = row_err(h_row);
            if b == a + 1 || err < prev_err {
                best_b = b;
                prev_err = err;
            }
            if sum_r > 0. && h_row <= target_h { break; }
        }
        rows.push((a, best_b));
        a = best_b;
    }
}

/// Max allowed ratio between the tallest and shortest justified row.
const JUSTIFY_SPREAD: f64 = 1.6;

fn justify_eval(
    rows: &[(usize, usize)],
    pref_r: &[f64],
    pref_f: &[f64],
    pref_tiny_area: &[f64],
    width: f64,
    target_h: f64,
    gap: f64,
    aspect: f64,
) -> f64 {
    let m = rows.len();
    if m == 0 { return f64::NEG_INFINITY; }
    let mut area = 0.;
    let mut block_w = 0f64;
    let mut block_h = 0.;
    let mut cost_sum = 0.;
    let mut min_h = f64::INFINITY;
    let mut max_h = 0f64;
    for &(a, b) in rows.iter() {
        let k = b - a;
        let sum_r = pref_r[b] - pref_r[a];
        let sum_f = pref_f[b] - pref_f[a];
        let tiny_area = pref_tiny_area[b] - pref_tiny_area[a];
        let avail = (width - gap * (k - 1) as f64 - sum_f).max(0.);
        // Every row, the last included, fills the block width.
        let row_h = if sum_r > 0. { avail.max(1e-3) / sum_r } else { target_h };
        let ratio = (row_h / target_h).clamp(1e-4, 1e4);
        let diff = ratio - 1. / ratio;
        cost_sum += diff * diff;
        if sum_r > 0. {
            min_h = min_h.min(row_h);
            max_h = max_h.max(row_h);
        }
        let row_w = row_h * sum_r + sum_f + gap * (k - 1) as f64;
        area += sum_r * row_h * row_h + tiny_area;
        block_w = block_w.max(row_w);
        block_h += row_h;
    }
    block_h += gap * (m - 1) as f64;
    let avg_cost = cost_sum / m as f64;
    // Row heights should stay within ~1.6x of each other: past that the spread is penalised hard.
    let spread = if min_h.is_finite() && min_h > 0. { max_h / min_h } else { 1. };
    let spread_pen = if spread > JUSTIFY_SPREAD { 1. + 6. * (spread / JUSTIFY_SPREAD - 1.) } else { 1. };
    fill_score(area, block_w, block_h, aspect) / ((1. + 0.02 * avg_cost) * spread_pen)
}

fn justify_place(
    sizes: &[[f64; 2]],
    ratios: &[f64],
    fixed_w: &[f64],
    seq: &[usize],
    rows: &[(usize, usize)],
    width: f64,
    target_h: f64,
    gap: f64,
) -> Vec<([f64; 2], f64)> {
    let m = rows.len();
    let mut row_heights = Vec::with_capacity(m);
    let mut row_widths = Vec::with_capacity(m);
    let mut block_w = 0f64;
    for &(a, b) in rows.iter() {
        let k = b - a;
        let sum_r: f64 = seq[a..b].iter().map(|&i| ratios[i]).sum();
        let sum_f: f64 = seq[a..b].iter().map(|&i| fixed_w[i]).sum();
        let avail = (width - gap * (k - 1) as f64 - sum_f).max(0.);
        let row_h = if sum_r > 0. { avail.max(1e-3) / sum_r } else { target_h };
        let row_w = row_h * sum_r + sum_f + gap * (k - 1) as f64;
        block_w = block_w.max(row_w);
        row_heights.push(row_h);
        row_widths.push(row_w);
    }
    let mut out = vec![([0., 0.], 1.); sizes.len()];
    let mut y = 0.;
    for (idx, &(a, b)) in rows.iter().enumerate() {
        let row_h = row_heights[idx];
        let row_w = row_widths[idx];
        let mut x = ((block_w - row_w) / 2.).max(0.);
        for &i in &seq[a..b] {
            if ratios[i] > 0. {
                let factor = row_h / sizes[i][1];
                let w = sizes[i][0] * factor;
                out[i] = ([x, y], factor);
                x += w + gap;
            } else {
                let h = if sizes[i][1].is_finite() { sizes[i][1].max(0.) } else { 0. };
                out[i] = ([x, y + (row_h - h).max(0.) / 2.], 1.);
                x += fixed_w[i] + gap;
            }
        }
        y += row_h + gap;
    }
    out
}

/// Justified rows: resize items uniformly so every item in a row shares a height and every row
/// spans the same block width, choosing the block width (and ordering when `order` is `None`) whose
/// zoom-to-fit in an `aspect`:1 window shows items largest. The last row fills the width too (no
/// holes, one rectangle); the partition scores it like the others and penalises row heights more than
/// ~1.6x apart.
fn justify(sizes: &[[f64; 2]], order: Option<&[usize]>, gap: f64, aspect: f64) -> Vec<([f64; 2], f64)> {
    let n = sizes.len();
    if n == 0 { return Vec::new(); }
    if n == 1 { return vec![([0., 0.], 1.)]; }
    let gap = if gap.is_finite() { gap.max(0.) } else { 0. };
    let aspect = if aspect.is_finite() && aspect > 0. { aspect } else { 16. / 9. };

    let mut ratios = vec![0.; n];
    let mut fixed_w = vec![0.; n];
    let mut tiny_area = vec![0.; n];
    let mut total_r = 0.;
    let mut total_fixed = 0.;
    let mut max_fixed = 0f64;
    let mut total_area = 0.;
    for (i, &s) in sizes.iter().enumerate() {
        if is_tiny_size(s) {
            let fw = if s[0].is_finite() { s[0].max(0.) } else { 0. };
            let fh = if s[1].is_finite() { s[1].max(0.) } else { 0. };
            fixed_w[i] = fw;
            tiny_area[i] = fw * fh;
            total_fixed += fw;
            max_fixed = max_fixed.max(fw);
        } else {
            let r = s[0] / s[1];
            ratios[i] = r;
            total_r += r;
            total_area += s[0] * s[1];
        }
    }

    // All items tiny/zero-size: lay out in a single unscaled row without NaN.
    if total_r <= 0. {
        let mut out = vec![([0., 0.], 1.); n];
        let mut x = 0.;
        let iter: Vec<usize> = order.map_or_else(|| (0..n).collect(), |o| o.to_vec());
        for i in iter {
            out[i] = ([x, 0.], 1.);
            x += fixed_w[i] + gap;
        }
        return out;
    }

    let target_h = (total_area / total_r).sqrt().max(1.);
    let min_w = (max_fixed + 1.).max(1.);
    let width_for_rows = |r: f64| -> f64 {
        (target_h * (total_r / r) + total_fixed / r + gap * (n as f64 / r - 1.).max(0.)).max(min_w)
    };

    // Binary-search the gap-aware continuous row count matching `aspect`.
    let (mut lo, mut hi) = (1.0f64, n as f64);
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        let est_w = width_for_rows(mid);
        let est_h = mid * target_h + gap * (mid - 1.).max(0.);
        if est_w / est_h.max(1e-6) > aspect { lo = mid; } else { hi = mid; }
    }
    let ideal_rows = 0.5 * (lo + hi);

    let mut row_targets = Vec::new();
    let push_log = |dst: &mut Vec<f64>, r_min: f64, r_max: f64, steps: usize| {
        let span = (r_max / r_min.max(1.)).max(1.);
        for k in 0..=steps {
            dst.push(r_min * span.powf(k as f64 / steps.max(1) as f64));
        }
    };
    if n <= 40 {
        push_log(&mut row_targets, 1., n as f64, 24);
        let base = ideal_rows.round() as isize;
        for d in -3..=3 {
            let r = (base + d).clamp(1, n as isize) as f64;
            row_targets.push(r);
        }
        for mult in [0.75, 0.85, 0.92, 1.0, 1.08, 1.15, 1.25] {
            row_targets.push((ideal_rows * mult).clamp(1., n as f64));
        }
    } else if n <= 400 {
        let r_min = (ideal_rows * 0.5).max(1.);
        let r_max = (ideal_rows * 2.0).min(n as f64);
        push_log(&mut row_targets, r_min, r_max, 20);
        let base = ideal_rows.round() as isize;
        for d in -2..=2 {
            row_targets.push((base + d).clamp(1, n as isize) as f64);
        }
    } else {
        let r_min = (ideal_rows * 0.7).max(1.);
        let r_max = (ideal_rows * 1.4).min(n as f64);
        push_log(&mut row_targets, r_min, r_max, 8);
        row_targets.push(ideal_rows.floor().clamp(1., n as f64));
        row_targets.push(ideal_rows.ceil().clamp(1., n as f64));
    }

    let mut widths: Vec<f64> = row_targets.into_iter().map(width_for_rows).collect();
    widths.sort_by(f64::total_cmp);
    widths.dedup_by(|a, b| (*a - *b).abs() <= b.abs() * 1e-3);

    let orders: Vec<Vec<usize>> = if let Some(order) = order {
        vec![order.to_vec()]
    } else if n > 400 {
        vec![(0..n).collect()]
    } else {
        let input: Vec<usize> = (0..n).collect();
        let mut by_ratio: Vec<usize> = (0..n).collect();
        by_ratio.sort_by(|&a, &b| ratios[b].total_cmp(&ratios[a]).then(a.cmp(&b)));
        let mut interleaved = Vec::with_capacity(n);
        let (mut l, mut r) = (0usize, n);
        while l < r {
            interleaved.push(by_ratio[l]);
            l += 1;
            if l < r {
                r -= 1;
                interleaved.push(by_ratio[r]);
            }
        }
        vec![input, interleaved, by_ratio]
    };

    let use_dp = n <= 400;
    let mut dp = if use_dp { vec![0.; n + 1] } else { Vec::new() };
    let mut prev = if use_dp { vec![0usize; n + 1] } else { Vec::new() };
    let mut pref_r = vec![0.; n + 1];
    let mut pref_f = vec![0.; n + 1];
    let mut pref_ta = vec![0.; n + 1];
    let mut rows = Vec::with_capacity(32);

    let mut best_score = f64::NEG_INFINITY;
    let mut best_order = 0usize;
    let mut best_width = widths[0];
    let mut best_rows: Vec<(usize, usize)> = Vec::new();

    for (ord_idx, seq) in orders.iter().enumerate() {
        pref_r[0] = 0.;
        pref_f[0] = 0.;
        pref_ta[0] = 0.;
        for (t, &i) in seq.iter().enumerate() {
            pref_r[t + 1] = pref_r[t] + ratios[i];
            pref_f[t + 1] = pref_f[t] + fixed_w[i];
            pref_ta[t + 1] = pref_ta[t] + tiny_area[i];
        }
        for &w in &widths {
            if use_dp {
                justify_partition_dp(n, &pref_r, &pref_f, w, target_h, gap, JUSTIFY_SPREAD, &mut dp, &mut prev, &mut rows);
            } else {
                justify_partition_greedy(n, &pref_r, &pref_f, w, target_h, gap, &mut rows);
            }
            let score = justify_eval(&rows, &pref_r, &pref_f, &pref_ta, w, target_h, gap, aspect);
            if score > best_score {
                best_score = score;
                best_order = ord_idx;
                best_width = w;
                best_rows.clear();
                best_rows.extend_from_slice(&rows);
            }
        }
    }

    justify_place(sizes, &ratios, &fixed_w, &orders[best_order], &best_rows, best_width, target_h, gap)
}

/// Lay `nodes` out with justified rows at their top-left corner as one undo step without moving the camera.
fn commit_justify(core: &mut Core, nodes: &[Node], order: Option<&[usize]>) -> Vec<Effect> {
    if nodes.len() < 2 { return Vec::new(); }
    let boxes: Vec<_> = nodes.iter().map(bounds).collect();
    let sizes = justify_sizes(&nodes.iter().collect::<Vec<_>>(), &boxes);
    let x = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
    let y = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
    let aspect = fit_area(core).map_or(16. / 9., |a| a[2] / a[3]);
    let gap = gap_of(core);
    let placed = justify(&sizes, order, gap, aspect);
    let arranged: Vec<Node> = nodes.iter().enumerate().map(|(i, n)| {
        let (pos, factor) = placed[i];
        let mut next = if (factor - 1.).abs() < 1e-9 || n.width <= 0. || n.height <= 0. {
            n.clone()
        } else {
            scale(n, factor)
        };
        let nb = bounds(&next);
        next.x += x + pos[0] - nb[0];
        next.y += y + pos[1] - nb[1];
        next
    }).collect();
    let Some(board) = &core.board else { return Vec::new() };
    let mut updated: Vec<Node> = arranged.iter().filter(|n| board.get(&n.id) != Some(*n)).cloned().collect();
    let mut effects = Vec::new();
    if !updated.is_empty() {
        crate::follow_connectors_at(board, &mut updated, core.camera.zoom);
        effects = core.commit_board(Command::Put { items: updated });
    }
    if !effects.contains(&Effect::View) { effects.push(Effect::View); }
    effects
}

fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let a = a.to_lowercase();
    let b = b.to_lowercase();
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (ai, bj) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() { i += 1; }
            while j < b.len() && b[j].is_ascii_digit() { j += 1; }
            let mut av = &a[ai..i];
            let mut bv = &b[bj..j];
            while av.len() > 1 && av[0] == b'0' { av = &av[1..]; }
            while bv.len() > 1 && bv[0] == b'0' { bv = &bv[1..]; }
            let cmp = av.len().cmp(&bv.len()).then(av.cmp(bv));
            if !cmp.is_eq() { return cmp }
        } else {
            let cmp = a[i].cmp(&b[j]);
            if !cmp.is_eq() { return cmp }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn inside(nodes: &[&Node], sizes: &[[f64; 2]], frame: &Node) -> Vec<Node> {
    let f = bounds(frame);
    let head = if frame.kind == Kind::Frame { 40. } else { 28. };
    let rect = [f[0] + 24., f[1] + head, (f[2] - 48.).max(40.), (f[3] - head - 24.).max(40.)];
    let layout = |h: f64| {
        let (mut x, mut y) = (0., 0.);
        let mut out = Vec::new();
        let mut fits_width = true;
        for size in sizes {
            let factor = h / size[1].max(0.001);
            let w = size[0] * factor;
            if x > 0. && x + w > rect[2] + 0.01 { x = 0.; y += h + 12.; }
            out.push(([x, y], factor));
            fits_width &= w <= rect[2] + 0.01;
            x += w + 12.;
        }
        (out, y + h, fits_width)
    };
    let fits = |h| { let (_, total, width) = layout(h); total <= rect[3] && width };
    let mut lo = rect[3];
    while lo > 0.05 && !fits(lo) { lo *= 0.96; }
    let mut hi = rect[3].min(lo / 0.96);
    for _ in 0..24 { let mid = (lo + hi) / 2.; if fits(mid) { lo = mid; } else { hi = mid; } }
    let (mut placed, total, _) = layout(lo);
    let dy = ((rect[3] - total) / 2.).max(0.);
    let mut start = 0;
    while start < placed.len() {
        let mut end = start + 1;
        while end < placed.len() && (placed[end].0[1] - placed[start].0[1]).abs() < 0.05 { end += 1; }
        let last = end - 1;
        let dx = ((rect[2] - placed[last].0[0] - sizes[last][0] * placed[last].1) / 2.).max(0.);
        for p in &mut placed[start..end] { p.0[0] += dx; p.0[1] += dy; }
        start = end;
    }
    nodes.iter().enumerate().map(|(i, node)| {
        let (pos, factor) = placed[i];
        let mut next = scale(node, factor);
        next.x = rect[0] + pos[0] + (sizes[i][0] * factor - next.width) / 2.;
        next.y = rect[1] + pos[1] + (sizes[i][1] * factor - next.height) / 2.;
        next
    }).collect()
}

/// Calculate layout changes without mutating document state.
pub fn apply(items: &[&Node], mode: Layout, frame: Option<&Node>, seed: u64) -> Vec<Node> {
    apply_spaced(items, mode, frame, seed, arrange_gap())
}

/// Arrange one or more newly dropped items into a tidy non-overlapping pack centered at `center`.
pub(crate) fn pack_centered(items: &mut [Node], center: [f64; 2], gap: f64) {
    if items.is_empty() {
        return;
    }
    if items.len() == 1 {
        let item = &mut items[0];
        item.x = center[0] - item.width / 2.0;
        item.y = center[1] - item.height / 2.0;
        return;
    }
    let refs: Vec<&Node> = items.iter().collect();
    let packed = apply_spaced(&refs, Layout::Pack, None, 1, gap);
    if packed.len() != items.len() {
        return;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for node in &packed {
        let b = bounds(node);
        min_x = min_x.min(b[0]);
        min_y = min_y.min(b[1]);
        max_x = max_x.max(b[0] + b[2]);
        max_y = max_y.max(b[1] + b[3]);
    }
    let dx = center[0] - (min_x + max_x) / 2.0;
    let dy = center[1] - (min_y + max_y) / 2.0;
    for (slot, mut node) in items.iter_mut().zip(packed) {
        node.x += dx;
        node.y += dy;
        *slot = node;
    }
}

fn apply_spaced(items: &[&Node], mode: Layout, frame: Option<&Node>, mut seed: u64, gap: f64) -> Vec<Node> {
    use Layout::*;
    let nodes: Vec<_> = items.iter().copied()
        .filter(|n| !n.locked && !container(n) && n.kind != Kind::Connector).collect();
    if nodes.is_empty() { return Vec::new() }
    let boxes: Vec<_> = nodes.iter().map(|n| bounds(n)).collect();
    let sizes: Vec<_> = boxes.iter().map(|b| [b[2], b[3]]).collect();
    let x = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
    let y = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
    let w = boxes.iter().map(|b| b[0] + b[2]).fold(f64::NEG_INFINITY, f64::max) - x;
    let h = boxes.iter().map(|b| b[1] + b[3]).fold(f64::NEG_INFINITY, f64::max) - y;
    let count = nodes.len();
    if mode == Inside { return frame.map_or_else(Vec::new, |f| inside(&nodes, &sizes, f)) }
    if mode == Fit {
        let aspect = fit_target_aspect(None, &boxes, nodes.len() >= 2);
        return fit_nodes(&nodes, &boxes, None, gap, aspect, false);
    }
    if mode == Justify {
        let placed = justify(&justify_sizes(&nodes, &boxes), None, gap, 16. / 9.);
        return nodes.iter().enumerate().map(|(i, n)| {
            let (pos, factor) = placed[i];
            let mut next = if (factor - 1.).abs() < 1e-9 || n.width <= 0. || n.height <= 0. {
                (*n).clone()
            } else {
                scale(n, factor)
            };
            let nb = bounds(&next);
            next.x += x + pos[0] - nb[0];
            next.y += y + pos[1] - nb[1];
            next
        }).collect();
    }
    if matches!(mode, Width | Height | Size | Area) {
        let metrics: Vec<_> = boxes.iter().map(|b| match mode {
            Width => b[2], Height => b[3], Size => b[2].max(b[3]), _ => (b[2] * b[3]).sqrt(),
        }).collect();
        let target = metrics.iter().sum::<f64>() / count as f64;
        return nodes.iter().enumerate().map(|(i, n)| {
            let mut next = scale(n, target / metrics[i].max(1e-6));
            next.x = n.x + (n.width - next.width) / 2.;
            next.y = n.y + (n.height - next.height) / 2.;
            next
        }).collect();
    }
    let mut out: Vec<_> = nodes.iter().map(|n| (*n).clone()).collect();
    if matches!(mode, Left | Right | Top | Bottom | CenterH | CenterV | Stack) {
        let step = boxes.iter().map(|b| b[2].min(b[3])).fold(f64::INFINITY, f64::min) * 0.06;
        let z = items.iter().map(|n| n.z).fold(0., f64::max);
        for (i, n) in out.iter_mut().enumerate() {
            let b = boxes[i];
            match mode {
                Left => n.x += x - b[0], Right => n.x += x + w - b[0] - b[2],
                Top => n.y += y - b[1], Bottom => n.y += y + h - b[1] - b[3],
                CenterH => n.x += x + w / 2. - b[0] - b[2] / 2.,
                CenterV => n.y += y + h / 2. - b[1] - b[3] / 2.,
                _ => {
                    n.x += boxes[0][0] + step.max(4.) * i as f64 - b[0];
                    n.y += boxes[0][1] + step.max(4.) * i as f64 - b[1];
                    n.z = z + 1. + i as f64;
                }
            }
        }
        return out;
    }
    let mut order: Vec<_> = (0..count).collect();
    if matches!(mode, DistributeH | DistributeV) {
        let axis = usize::from(mode == DistributeV);
        order.sort_by(|&a, &b| (boxes[a][axis] + sizes[a][axis] / 2.)
            .total_cmp(&(boxes[b][axis] + sizes[b][axis] / 2.)));
        let gap = (if axis == 0 { w } else { h } - sizes.iter().map(|s| s[axis]).sum::<f64>())
            / (count.saturating_sub(1).max(1)) as f64;
        let mut at = if axis == 0 { x } else { y };
        for i in order {
            if axis == 0 { out[i].x += at - boxes[i][0]; } else { out[i].y += at - boxes[i][1]; }
            at += sizes[i][axis] + gap;
        }
        return out;
    }
    let area = sizes.iter().map(|s| (s[0] + gap) * (s[1] + gap)).sum::<f64>();
    let widest = sizes.iter().map(|s| s[0]).fold(0., f64::max);
    let positions = match mode {
        Pack => {
            order.sort_by(|&a, &b| sizes[b][1].total_cmp(&sizes[a][1]));
            let mut best = (f64::INFINITY, Vec::new());
            for step in 0..24 {
                let width = widest.max(area.sqrt() * (0.6 + step as f64 * 0.1));
                let (pos, pw, ph) = shelf(&sizes, &order, width, gap);
                let score = pw * ph / area.max(1.) * (1. + ((pw / ph.max(1.) / (16. / 9.)).ln()).abs() * 0.5);
                if score < best.0 { best = (score, pos); }
            }
            best.1
        }
        Row | Column => {
            let axis = usize::from(mode == Column);
            let mut at = 0.;
            sizes.iter().map(|s| {
                let mut p = [0.; 2]; p[axis] = at; p[1 - axis] = (if axis == 0 { h } else { w } - s[1 - axis]) / 2.; at += s[axis] + gap; p
            }).collect()
        }
        Fit => fit_fixed(&sizes, None, gap, 16. / 9.),
        Name | Path | Order | Addition | Random => {
            if matches!(mode, Name | Path) {
                let key = |i: usize| if mode == Path {
                    nodes[i].url.as_deref().filter(|s| !s.is_empty()).unwrap_or(&nodes[i].name)
                } else { &nodes[i].name };
                order.sort_by(|&a, &b| natural(key(a), key(b)));
            } else if mode == Addition { order.sort_by(|&a, &b| nodes[a].z.total_cmp(&nodes[b].z)); }
            else if mode == Random {
                for i in (1..count).rev() {
                    seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
                    order.swap(i, (seed % (i as u64 + 1)) as usize);
                }
            }
            shelf(&sizes, &order, widest.max(area.sqrt() * 1.4), gap).0
        }
        _ => {
            let ch = sizes.iter().map(|s| s[1]).fold(0., f64::max);
            let cols = ((count as f64 * ch / widest.max(1.) * (16. / 9.)).sqrt().ceil() as usize)
                .clamp(1, count);
            sizes.iter().enumerate().map(|(i, s)| [
                (i % cols) as f64 * (widest + gap) + (widest - s[0]) / 2.,
                (i / cols) as f64 * (ch + gap) + (ch - s[1]) / 2.,
            ]).collect()
        }
    };
    for (i, n) in out.iter_mut().enumerate() {
        n.x += x + positions[i][0] - boxes[i][0];
        n.y += y + positions[i][1] - boxes[i][1];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::ui::{Panel, Value};
    use crate::{Event, Store};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct MemStore(Arc<Mutex<HashMap<String, Vec<u8>>>>);
    impl Store for MemStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.lock().unwrap().get(name).cloned() }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(name.into(), bytes.to_vec());
            Ok(())
        }
    }

    fn png_bytes(w: u32, h: u32, left_rgb: [u8; 3], right_rgb: [u8; 3], split_x: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, _| {
            let c = if x < split_x { left_rgb } else { right_rgb };
            image::Rgba([c[0], c[1], c[2], 255])
        });
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        buf.into_inner()
    }

    fn make_node(id: &str, kind: Kind, x: f64, y: f64, z: f64, name: &str, fill: &str, asset: Option<String>) -> Node {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": match kind { Kind::Image => "image", _ => "rectangle" },
            "x": x, "y": y, "width": 100, "height": 100,
            "rotation": 0, "opacity": 1, "z": z, "locked": false, "name": name,
            "fill": fill, "stroke": "transparent", "strokeWidth": 0, "text": "",
            "fontSize": 16, "points": [], "asset": asset, "url": null, "comment": ""
        }))
        .unwrap()
    }

    fn order_by_x(core: &Core, ids: &[&str]) -> Vec<String> {
        let board = core.board().unwrap();
        let mut pairs: Vec<(f64, f64, String)> = ids
            .iter()
            .map(|id| {
                let n = board.get(id).unwrap();
                (n.y, n.x, (*id).to_owned())
            })
            .collect();
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        pairs.into_iter().map(|(_, _, id)| id).collect()
    }

    fn sized(id: &str, x: f64, y: f64, w: f64, h: f64, z: f64) -> Node {
        let mut n = make_node(id, Kind::Rectangle, x, y, z, id, "#888888", None);
        n.width = w;
        n.height = h;
        n
    }

    /// Scalable media node (Smart fit scales Image; Rectangle would take the fixed-box path).
    fn sized_img(id: &str, x: f64, y: f64, w: f64, h: f64, z: f64) -> Node {
        let mut n = make_node(id, Kind::Image, x, y, z, id, "#888888", None);
        n.width = w;
        n.height = h;
        n
    }

    /// A messy reference set: landscapes, portraits, squares and a few small swatches.
    fn mixed_sizes() -> Vec<[f64; 2]> {
        vec![[640., 360.], [300., 450.], [420., 420.], [800., 300.], [200., 600.], [360., 240.],
             [120., 120.], [500., 700.], [150., 90.], [380., 520.], [90., 160.], [700., 400.], [240., 240.], [60., 60.]]
    }

    fn overlaps(sizes: &[[f64; 2]], pos: &[[f64; 2]]) -> bool {
        (0..sizes.len()).any(|i| (i + 1..sizes.len()).any(|j| {
            pos[i][0] + sizes[i][0] > pos[j][0] + 1e-6 && pos[j][0] + sizes[j][0] > pos[i][0] + 1e-6
                && pos[i][1] + sizes[i][1] > pos[j][1] + 1e-6 && pos[j][1] + sizes[j][1] > pos[i][1] + 1e-6
        }))
    }


    fn norm_core(items: Vec<Node>, from_first: bool, selection: &[&str]) -> Core {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        for (i, w) in [1000.0, 500.0, 2000.0].into_iter().enumerate() {
            let id = format!("a{i}");
            core.library.assets.insert(id.clone(), crate::library::Asset {
                id, name: String::new(), mime: "image/png".into(), size: 1, width: w, height: w,
                duration: None, poster: None, storage: String::new(), dhash: None, animated: false,
            });
        }
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Set("normalizeFromFirst".into(), crate::settings::Value::Bool(from_first)), &Default::default());
        core.selection = selection.iter().map(|s| (*s).to_owned()).collect();
        core
    }

    /// Three images of different sizes; asset `aN` has `[1000, 500, 2000]` source pixels.
    fn norm_items() -> Vec<Node> {
        [("i0", 0., 200.), ("i1", 400., 300.), ("i2", 900., 100.)].iter().enumerate().map(|(i, (id, x, w))| {
            let mut n = sized_img(id, *x, 0., *w, *w / 2., i as f64);
            n.asset = Some(format!("a{i}"));
            n
        }).collect()
    }

    fn run_norm(core: &mut Core, layout: Layout) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(layout)), &state)
    }

    fn centre(n: &Node) -> [f64; 2] { [n.x + n.width / 2., n.y + n.height / 2.] }

    #[test]
    fn normalize_layouts_average_or_match_first_keep_centres_and_undo_in_one_step() {
        let ids = ["i0", "i1", "i2"];
        let cases: [(Layout, fn(&Node) -> f64); 5] = [
            (Layout::Width, |n| n.width),
            (Layout::Height, |n| n.height),
            (Layout::Size, |n| n.width.max(n.height)),
            (Layout::Area, |n| (n.width * n.height).sqrt()),
            (Layout::Scale, |n| n.width),
        ];
        for (layout, metric) in cases {
            for from_first in [false, true] {
                let mut core = norm_core(norm_items(), from_first, &ids);
                let before: Vec<Node> = ids.iter().map(|i| core.board().unwrap().get(i).unwrap().clone()).collect();
                run_norm(&mut core, layout);
                let after: Vec<Node> = ids.iter().map(|i| core.board().unwrap().get(i).unwrap().clone()).collect();
                let key = |n: &Node, core: &Core| if layout == Layout::Scale {
                    let a = core.library.assets.get(n.asset.as_ref().unwrap()).unwrap();
                    n.width / a.width
                } else { metric(n) };
                let want = if from_first { key(&before[0], &core) } else {
                    before.iter().map(|n| key(n, &core)).sum::<f64>() / 3. };
                for (i, n) in after.iter().enumerate() {
                    if from_first && i == 0 { assert_eq!(n, &before[0], "{layout:?}: first unchanged"); }
                    assert!((key(n, &core) - want).abs() < 1e-6 * want.max(1.), "{layout:?} first={from_first} item {i}");
                    let (c0, c1) = (centre(&before[i]), centre(n));
                    assert!((c0[0] - c1[0]).abs() < 1e-6 && (c0[1] - c1[1]).abs() < 1e-6, "{layout:?}: centre kept");
                }
                let state = core.ui_state(false, false);
                core.dispatch(Event::Run(Action::Undo), &state);
                for b in &before { assert_eq!(core.board().unwrap().get(&b.id), Some(b), "{layout:?}: one undo step"); }
            }
        }
    }

    #[test]
    fn normalize_from_first_accepts_a_locked_reference_and_skips_locked_targets() {
        let mut items = norm_items();
        items[0].locked = true;
        items[1].locked = true;
        let mut core = norm_core(items, true, &["i0", "i1", "i2"]);
        run_norm(&mut core, Layout::Width);
        let b = core.board().unwrap();
        assert_eq!(b.get("i0").unwrap().width, 200., "locked reference untouched");
        assert_eq!(b.get("i1").unwrap().width, 300., "locked target skipped");
        assert!((b.get("i2").unwrap().width - 200.).abs() < 1e-6);
        // No unlocked target: nothing changes.
        let mut items = norm_items();
        for n in &mut items { n.locked = true; }
        let mut core = norm_core(items, true, &["i0", "i1"]);
        run_norm(&mut core, Layout::Width);
        assert_eq!(core.board().unwrap().get("i1").unwrap().width, 300.);
    }

    #[test]
    fn normalize_scale_uses_the_cropped_source_width_and_reports_missing_dimensions() {
        // i0: 200 px shown from the full 1000 px (0.2); i1 shows half of 500 px at 100 wide (0.4).
        let mut items = norm_items();
        items[1].width = 100.;
        items[1].height = 50.;
        items[1].crop = Some([0., 0., 0.5, 1.]);
        let mut core = norm_core(items, true, &["i0", "i1"]);
        run_norm(&mut core, Layout::Scale);
        let n = core.board().unwrap().get("i1").unwrap().clone();
        assert!((n.width - 0.2 * 0.5 * 500.).abs() < 1e-6, "width {}", n.width);

        // Unknown assets: nothing moves, notice shown.
        let mut items = norm_items();
        for n in &mut items { n.asset = Some("missing".into()); }
        let before = items[1].clone();
        let mut core = norm_core(items, false, &["i0", "i1", "i2"]);
        let out = run_norm(&mut core, Layout::Scale);
        assert!(out.contains(&Effect::Notice("Original image dimensions are unavailable.".into())));
        assert_eq!(core.board().unwrap().get("i1"), Some(&before));
        // One image with dimensions among others without: the others are skipped.
        let mut items = norm_items();
        items[2].asset = Some("missing".into());
        let before = items[2].clone();
        let mut core = norm_core(items, false, &["i0", "i1", "i2"]);
        run_norm(&mut core, Layout::Scale);
        assert_eq!(core.board().unwrap().get("i2"), Some(&before));
        assert!((core.board().unwrap().get("i0").unwrap().width / 1000.
            - core.board().unwrap().get("i1").unwrap().width / 500.).abs() < 1e-9);
    }

    #[test]
    fn smart_fit_follows_the_window_shape_and_beats_fixed_widescreen_pack() {
        let sizes = mixed_sizes();
        let order: Vec<usize> = (0..sizes.len()).collect();
        let mut shapes = Vec::new();
        for aspect in [0.5, 1.0, 16. / 9., 3.2] {
            let placed = smart_fit(&sizes, None, 12., aspect);
            let scaled: Vec<[f64; 2]> = sizes.iter().zip(&placed).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
            let pos: Vec<[f64; 2]> = placed.iter().map(|&(p, _)| p).collect();
            assert!(!overlaps(&scaled, &pos), "overlap at aspect {aspect}");
            let area: f64 = scaled.iter().map(|s| s[0] * s[1]).sum();
            let orig_area: f64 = sizes.iter().map(|s| s[0] * s[1]).sum();
            assert!(((area - orig_area) / orig_area).abs() < 0.01, "total area drift at aspect {aspect}: {area} vs {orig_area}");
            let (w, h) = block_size(&scaled, &pos);
            shapes.push(w / h);
            // Against the old fixed 16:9 shelf pack, smart fit shows items at least as large in this window.
            let mut by_h = order.clone();
            by_h.sort_by(|&a, &b| sizes[b][1].total_cmp(&sizes[a][1]));
            let widest = sizes.iter().map(|s| s[0]).fold(0., f64::max);
            let gapped: f64 = sizes.iter().map(|s| (s[0] + 12.) * (s[1] + 12.)).sum();
            let old = (0..24).map(|k| shelf(&sizes, &by_h, widest.max(gapped.sqrt() * (0.6 + k as f64 * 0.1)), 12.))
                .min_by(|a, b| {
                    let sc = |r: &(Vec<[f64; 2]>, f64, f64)| r.1 * r.2 / gapped * (1. + ((r.1 / r.2 / (16. / 9.)).ln()).abs() * 0.5);
                    sc(a).total_cmp(&sc(b))
                }).unwrap();
            assert!(fill_score(area, w, h, aspect) + 1e-9 >= fill_score(orig_area, old.1, old.2, aspect), "aspect {aspect}");
        }
        assert!(shapes.windows(2).all(|p| p[0] < p[1]), "block shape should widen with the window: {shapes:?}");
        assert!(shapes[0] < 1. && shapes[3] > 1.8, "{shapes:?}");
    }

    #[test]
    fn smart_fit_keeps_reading_order_after_a_sort() {
        let sizes = mixed_sizes();
        let order: Vec<usize> = (0..sizes.len()).rev().collect();
        let placed = smart_fit(&sizes, Some(&order), 10., 1.5);
        let scaled: Vec<[f64; 2]> = sizes.iter().zip(&placed).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
        let pos: Vec<[f64; 2]> = placed.iter().map(|&(p, _)| p).collect();
        assert!(!overlaps(&scaled, &pos));
        // Reading order: each next item is to the right on the same row, or on a lower row.
        for pair in order.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let same_row = (pos[a][1] - pos[b][1]).abs() < 0.05;
            assert!(if same_row { pos[b][0] > pos[a][0] } else { pos[b][1] > pos[a][1] });
        }
    }

    #[test]
    fn smart_fit_command_fills_a_portrait_window_keeps_camera_and_undoes_in_one_step() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items: Vec<Node> = mixed_sizes().iter().enumerate()
            .map(|(i, s)| sized_img(&format!("n{i}"), i as f64 * 900., 0., s[0], s[1], i as f64)).collect();
        let before = items.clone();
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 600., 1100.]), &Default::default());
        let cam_before = crate::camera::Camera { x: -120., y: 45., zoom: 0.4, flip_x: false };
        core.set_camera(cam_before);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(Layout::Fit)), &state);
        assert_eq!(core.camera, cam_before, "Smart fit must not move the camera");
        let board = core.board().unwrap();
        let nodes: Vec<&Node> = board.items().into_iter().collect();
        let sizes: Vec<_> = nodes.iter().map(|n| [n.width, n.height]).collect();
        let pos: Vec<_> = nodes.iter().map(|n| [n.x, n.y]).collect();
        assert!(!overlaps(&sizes, &pos));
        let ext = crate::camera::extent(&nodes).unwrap();
        assert!((ext[2] - ext[0]) < (ext[3] - ext[1]), "portrait window gets a portrait block");
        assert_eq!(core.setting_drafts.get(":props:arrange").map(String::as_str), Some("fit"));
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        for item in &before {
            assert_eq!(core.board().unwrap().get(&item.id), Some(item));
        }
    }

    fn group_rows(sizes: &[[f64; 2]], placed: &[([f64; 2], f64)]) -> Vec<Vec<usize>> {
        let mut idx: Vec<usize> = (0..sizes.len()).collect();
        idx.sort_by(|&a, &b| placed[a].0[1].total_cmp(&placed[b].0[1]).then(placed[a].0[0].total_cmp(&placed[b].0[0])));
        let mut rows: Vec<Vec<usize>> = Vec::new();
        for i in idx {
            let y = placed[i].0[1];
            match rows.last_mut() {
                Some(r) if (placed[r[0]].0[1] - y).abs() < 0.05 => r.push(i),
                _ => rows.push(vec![i]),
            }
        }
        for r in &mut rows {
            r.sort_by(|&a, &b| placed[a].0[0].total_cmp(&placed[b].0[0]));
        }
        rows
    }

    #[test]
    fn justify_rows_span_equal_width_share_height_keep_aspect_and_gaps() {
        let sizes = mixed_sizes();
        let gap = 12.;
        for aspect in [0.5, 1.0, 16. / 9., 3.2] {
            let placed = justify(&sizes, None, gap, aspect);
            let scaled_sizes: Vec<[f64; 2]> = sizes.iter().zip(&placed).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
            let pos: Vec<[f64; 2]> = placed.iter().map(|&(p, _)| p).collect();
            assert!(!overlaps(&scaled_sizes, &pos), "overlap at aspect {aspect}");
            for (i, (s, &(_, sc))) in sizes.iter().zip(&placed).enumerate() {
                assert!(sc.is_finite() && sc > 0., "bad scale {sc} for {i}");
                let ratio_before = s[0] / s[1];
                let ratio_after = scaled_sizes[i][0] / scaled_sizes[i][1];
                assert!((ratio_before - ratio_after).abs() < 1e-6, "aspect drift at {i}");
            }
            let rows = group_rows(&sizes, &placed);
            assert!(!rows.is_empty());
            let row_w = |r: &[usize]| -> f64 {
                let first = r[0];
                let last = *r.last().unwrap();
                pos[last][0] + scaled_sizes[last][0] - pos[first][0]
            };
            let block_w = rows.iter().map(|r| row_w(r)).fold(0., f64::max);
            for r in &rows {
                assert!((row_w(r) - block_w).abs() < 0.01, "full row width mismatch at aspect {aspect}: {} vs {block_w}", row_w(r));
                assert!(pos[r[0]][0].abs() < 0.01, "full row should start at x=0");
            }
            for r in &rows {
                let h0 = scaled_sizes[r[0]][1];
                for &i in r {
                    assert!((scaled_sizes[i][1] - h0).abs() < 0.01, "row height mismatch at aspect {aspect}");
                }
                for pair in r.windows(2) {
                    let actual_gap = pos[pair[1]][0] - (pos[pair[0]][0] + scaled_sizes[pair[0]][0]);
                    assert!((actual_gap - gap).abs() < 0.01, "horizontal gap {actual_gap} != {gap}");
                }
            }
            for pair in rows.windows(2) {
                let a = pair[0][0];
                let b = pair[1][0];
                let vgap = pos[b][1] - (pos[a][1] + scaled_sizes[a][1]);
                assert!((vgap - gap).abs() < 0.01, "vertical gap {vgap} != {gap}");
            }
        }
    }

    /// Every row (last included) spans one block width, keeps aspect ratios, and heights stay within 1.6x.
    fn assert_one_rectangle(sizes: &[[f64; 2]], order: &[usize], gap: f64, aspect: f64) {
        let placed = justify(sizes, Some(order), gap, aspect);
        let rows = group_rows(sizes, &placed);
        assert!(rows.len() >= 2, "expected multiple rows, got {}", rows.len());
        let scaled: Vec<[f64; 2]> = sizes.iter().zip(&placed).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
        let row_w = |r: &Vec<usize>| {
            let (f, l) = (r[0], *r.last().unwrap());
            placed[l].0[0] + scaled[l][0] - placed[f].0[0]
        };
        let w0 = row_w(&rows[0]);
        let hs: Vec<f64> = rows.iter().map(|r| scaled[r[0]][1]).collect();
        for r in &rows {
            assert!((row_w(r) - w0).abs() < 0.5, "row width {} != {w0} (aspect {aspect})", row_w(r));
            assert!(placed[r[0]].0[0].abs() < 0.5, "row must start at x=0");
        }
        for (i, s) in sizes.iter().enumerate() {
            assert!((s[0] / s[1] - scaled[i][0] / scaled[i][1]).abs() < 1e-6, "aspect drift at {i}");
        }
        let (mn, mx) = hs.iter().fold((f64::INFINITY, 0f64), |(a, b), &h| (a.min(h), b.max(h)));
        assert!(mx / mn <= 1.6 + 1e-6, "row heights {hs:?} spread {}", mx / mn);
    }

    #[test]
    fn justify_last_row_fills_the_width_for_wide_plus_narrow_groups() {
        // 3 wide + 3 narrow (sharks) and 3 + 2 (mermaids): no centred short tail, no holes.
        let mut sharks = vec![[300., 150.]; 3];
        sharks.extend(vec![[100., 150.]; 3]);
        assert_one_rectangle(&sharks, &(0..6).collect::<Vec<_>>(), 10., 16. / 9.);
        let mut mermaids = vec![[300., 150.]; 3];
        mermaids.extend(vec![[100., 150.]; 2]);
        assert_one_rectangle(&mermaids, &(0..5).collect::<Vec<_>>(), 10., 16. / 9.);
    }

    #[test]
    fn justify_keeps_reading_order_and_guards_tiny_items() {
        let sizes = mixed_sizes();
        let order: Vec<usize> = (0..sizes.len()).rev().collect();
        let placed = justify(&sizes, Some(&order), 10., 1.5);
        let scaled: Vec<[f64; 2]> = sizes.iter().zip(&placed).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
        let pos: Vec<[f64; 2]> = placed.iter().map(|&(p, _)| p).collect();
        assert!(!overlaps(&scaled, &pos));
        for pair in order.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let same_row = (pos[a][1] - pos[b][1]).abs() < 0.05;
            assert!(if same_row { pos[b][0] > pos[a][0] } else { pos[b][1] > pos[a][1] });
        }
        // Guard zero-size items: never NaN, zero-size items keep scale 1.0; thin items scale like any other.
        let tricky = vec![[0., 0.], [100., 0.], [0.5, 100.], [100., 0.5], [1., 1.], [400., 200.], [200., 300.]];
        let out = justify(&tricky, None, 10., 16. / 9.);
        for (i, &(p, sc)) in out.iter().enumerate() {
            assert!(p[0].is_finite() && p[1].is_finite() && sc.is_finite(), "non-finite at {i}");
            if i < 2 { assert!((sc - 1.).abs() < 1e-9, "zero-size item {i} scaled by {sc}"); }
        }
        // A 1px-wide, very tall item among photos is scaled into its row instead of spilling into the next.
        let mut thin = vec![[400., 300.]; 9];
        thin.insert(4, [1., 600.]);
        let out = justify(&thin, None, 10., 16. / 9.);
        let scaled: Vec<[f64; 2]> = thin.iter().zip(&out).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
        let pos: Vec<[f64; 2]> = out.iter().map(|&(p, _)| p).collect();
        assert!(!overlaps(&scaled, &pos), "thin item overlaps");
    }

    #[test]
    fn justify_fills_16_9_window_at_least_as_much_as_smart_fit() {
        let sizes = mixed_sizes();
        let aspect = 16. / 9.;
        let fixed_pos = fit_fixed(&sizes, None, 12., aspect);
        let fixed_area: f64 = sizes.iter().map(|s| s[0] * s[1]).sum();
        let (fw, fh) = block_size(&sizes, &fixed_pos);
        let fixed_fill = fill_score(fixed_area, fw, fh, aspect);

        let j_placed = justify(&sizes, None, 12., aspect);
        let j_sizes: Vec<[f64; 2]> = sizes.iter().zip(&j_placed).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
        let j_pos: Vec<[f64; 2]> = j_placed.iter().map(|&(p, _)| p).collect();
        let j_area: f64 = j_sizes.iter().map(|s| s[0] * s[1]).sum();
        let (jw, jh) = block_size(&j_sizes, &j_pos);
        let j_fill = fill_score(j_area, jw, jh, aspect);
        assert!(j_fill >= fixed_fill, "justify {j_fill:.4} < fit_fixed {fixed_fill:.4}");
    }

    #[test]
    fn justify_command_resizes_keeps_camera_and_undoes_in_one_step() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items: Vec<Node> = mixed_sizes().iter().enumerate()
            .map(|(i, s)| sized(&format!("n{i}"), i as f64 * 900., 0., s[0], s[1], i as f64)).collect();
        let before = items.clone();
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 600., 1100.]), &Default::default());
        let cam_before = crate::camera::Camera { x: 80., y: -250., zoom: 0.75, flip_x: false };
        core.set_camera(cam_before);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(Layout::Justify)), &state);
        assert_eq!(core.camera, cam_before, "Justified rows must not move the camera");
        let board = core.board().unwrap();
        let nodes: Vec<&Node> = board.items().into_iter().collect();
        let sizes: Vec<_> = nodes.iter().map(|n| [n.width, n.height]).collect();
        let pos: Vec<_> = nodes.iter().map(|n| [n.x, n.y]).collect();
        assert!(!overlaps(&sizes, &pos));
        // At least some items were actually resized while keeping their aspect ratios.
        assert!(before.iter().any(|old| {
            let cur = board.get(&old.id).unwrap();
            (cur.width - old.width).abs() > 1. || (cur.height - old.height).abs() > 1.
        }));
        for old in &before {
            let cur = board.get(&old.id).unwrap();
            assert!((old.width / old.height - cur.width / cur.height).abs() < 1e-6);
        }
        let ext = crate::camera::extent(&nodes).unwrap();
        assert!((ext[2] - ext[0]) < (ext[3] - ext[1]), "portrait window gets a portrait block");
        assert_eq!(core.setting_drafts.get(":props:arrange").map(String::as_str), Some("justify"));
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        for item in &before {
            assert_eq!(core.board().unwrap().get(&item.id), Some(item));
        }
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn arrange_from_selection_bar_never_moves_camera_while_fit_selection_does() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items = vec![
            sized("a", 900., 500., 300., 220., 1.),
            sized("b", 1400., 700., 280., 360., 2.),
            sized("c", 1100., 950., 400., 180., 3.),
            sized("d", 1600., 450., 240., 240., 4.),
        ];
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        core.selection = vec!["a".into(), "b".into(), "c".into(), "d".into()];

        // Zoomed-in camera where part of the arranged result sits off-screen.
        let cam = crate::camera::Camera { x: -700., y: -350., zoom: 1.1, flip_x: false };
        core.set_camera(cam);

        for control in [
            "sel:arrange:fit",
            "sel:arrange:sort:name",
            "sel:arrange:justify",
            "sel:arrange:sort:reverse",
            "sel:arrange:pack",
            "sel:arrange:grid",
            "sel:arrange:row",
            "sel:arrange:column",
        ] {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Ui(Panel::Selection, control.into(), Value::Click), &state);
            assert_eq!(core.camera, cam, "{control} must not move the camera");
        }

        // Explicit zoom-to-selection still fits the camera onto the selected items.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::FitSelection), &state);
        assert_ne!(core.camera, cam, "explicit FitSelection must move the camera");
    }

    #[test]
    fn arrange_layouts_use_even_board_gaps_and_keep_camera_across_zooms() {
        let expected_gap = arrange_gap();
        // 12 mixed-size items matching the 9682.pur Assets cluster (skyline path in Smart fit).
        let assets_12: &[[f64; 2]] = &[
            [1704., 959.], [504., 517.], [1568., 910.], [429., 429.],
            [1241., 740.], [1285., 734.], [653., 653.], [653., 653.],
            [1009., 1009.], [1003., 1003.], [943., 953.], [535., 925.],
        ];
        // 12 equal-height mixed-width items (fit_rows path in Smart fit + exact edge gaps in Grid/Justify).
        let row_12: &[[f64; 2]] = &[
            [600., 600.], [1000., 600.], [600., 600.], [820., 600.],
            [1040., 600.], [580., 600.], [1050., 600.], [350., 600.],
            [600., 600.], [600., 600.], [600., 600.], [600., 600.],
        ];
        let equal_12 = vec![[400., 300.]; 12];

        // Rectangles on purpose: this test covers the fixed-box (rows/skyline) Smart fit path.
        let run_case = |sizes: &[[f64; 2]], layout: Layout, zoom: f64| -> Vec<[f64; 4]> {
            let mut core = Core::new(Box::new(MemStore::default()), 1);
            let items: Vec<Node> = sizes
                .iter()
                .enumerate()
                .map(|(i, s)| sized(&format!("n{i}"), 1000. + i as f64 * 1800., 500. + (i % 3) as f64 * 400., s[0], s[1], i as f64))
                .collect();
            let ids: Vec<String> = items.iter().map(|n| n.id.clone()).collect();
            core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
            core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
            core.selection = ids.clone();
            let cam = crate::camera::Camera { x: -240., y: 110., zoom, flip_x: false };
            core.set_camera(cam);
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::Arrange(layout)), &state);
            assert_eq!(core.camera, cam, "{layout:?} at zoom {zoom} must not move the camera");
            let board = core.board().unwrap();
            let boxes: Vec<[f64; 4]> = ids.iter().map(|id| bounds(board.get(id).unwrap())).collect();
            let placed_sizes: Vec<[f64; 2]> = boxes.iter().map(|b| [b[2], b[3]]).collect();
            let placed_pos: Vec<[f64; 2]> = boxes.iter().map(|b| [b[0], b[1]]).collect();
            assert!(!overlaps(&placed_sizes, &placed_pos), "{layout:?} at zoom {zoom} overlapped");
            boxes
        };

        let check_rows_gaps = |boxes: &[[f64; 4]], label: &str| {
            let mut idx: Vec<usize> = (0..boxes.len()).collect();
            idx.sort_by(|&a, &b| boxes[a][1].total_cmp(&boxes[b][1]).then(boxes[a][0].total_cmp(&boxes[b][0])));
            let mut rows: Vec<Vec<usize>> = Vec::new();
            for i in idx {
                match rows.last_mut() {
                    Some(r) if (boxes[r[0]][1] - boxes[i][1]).abs() < 0.5 => r.push(i),
                    _ => rows.push(vec![i]),
                }
            }
            for r in &mut rows {
                r.sort_by(|&a, &b| boxes[a][0].total_cmp(&boxes[b][0]));
                for pair in r.windows(2) {
                    let g = boxes[pair[1]][0] - (boxes[pair[0]][0] + boxes[pair[0]][2]);
                    assert!((g - expected_gap).abs() <= 0.5, "{label}: horizontal gap {g} != {expected_gap}");
                }
            }
            for pair in rows.windows(2) {
                let prev_bottom = pair[0].iter().map(|&i| boxes[i][1] + boxes[i][3]).fold(f64::NEG_INFINITY, f64::max);
                let next_top = pair[1].iter().map(|&i| boxes[i][1]).fold(f64::INFINITY, f64::min);
                let vg = next_top - prev_bottom;
                assert!((vg - expected_gap).abs() <= 0.5, "{label}: vertical gap {vg} != {expected_gap}");
            }
        };

        let zooms = [0.07, 0.5, 1.0, 4.0];

        // 1. Smart fit on mixed 9682.pur-scale items (skyline): tight packing, exact board gaps, zoom-invariant.
        let mut fit_ref: Option<Vec<[f64; 4]>> = None;
        for &zoom in &zooms {
            let boxes = run_case(assets_12, Layout::Fit, zoom);
            let min_x = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
            let min_y = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
            let max_x = boxes.iter().map(|b| b[0] + b[2]).fold(f64::NEG_INFINITY, f64::max);
            let max_y = boxes.iter().map(|b| b[1] + b[3]).fold(f64::NEG_INFINITY, f64::max);
            let area: f64 = boxes.iter().map(|b| b[2] * b[3]).sum();
            let fill = area / ((max_x - min_x) * (max_y - min_y));
            assert!(fill >= 0.75, "Smart fit at zoom {zoom} packed too loosely: fill={fill:.3}");
            for (i, b) in boxes.iter().enumerate() {
                if (b[0] - min_x).abs() > 0.5 {
                    let has_left = boxes.iter().enumerate().any(|(j, o)| {
                        j != i && ((b[0] - (o[0] + o[2])) - expected_gap).abs() <= 0.5
                    });
                    assert!(has_left, "Smart fit at zoom {zoom}: item {i} not spaced by {expected_gap} horizontally");
                }
                if (b[1] - min_y).abs() > 0.5 {
                    let has_above = boxes.iter().enumerate().any(|(j, o)| {
                        j != i
                            && o[0] < b[0] + b[2] - 1e-6
                            && b[0] < o[0] + o[2] - 1e-6
                            && ((b[1] - (o[1] + o[3])) - expected_gap).abs() <= 0.5
                    });
                    assert!(has_above, "Smart fit at zoom {zoom}: item {i} not spaced by {expected_gap} vertically");
                }
            }
            if let Some(prev) = &fit_ref {
                assert_eq!(&boxes, prev, "Smart fit must be zoom-invariant (zoom={zoom})");
            } else {
                fit_ref = Some(boxes);
            }
        }

        // 2. Smart fit on equal-height rows (fit_rows path) + Justify + Pack at every zoom.
        for (layout, sizes, name) in [
            (Layout::Fit, row_12, "Fit(rows)"),
            (Layout::Justify, assets_12, "Justify"),
            (Layout::Pack, assets_12, "Pack"),
            (Layout::Grid, equal_12.as_slice(), "Grid"),
        ] {
            let mut first: Option<Vec<[f64; 4]>> = None;
            for &zoom in &zooms {
                let boxes = run_case(sizes, layout, zoom);
                check_rows_gaps(&boxes, &format!("{name}@{zoom}"));
                if let Some(prev) = &first {
                    assert_eq!(&boxes, prev, "{name} must be zoom-invariant (zoom={zoom})");
                } else {
                    first = Some(boxes);
                }
            }
        }

        // 3. Row and Column at every zoom.
        for &zoom in &zooms {
            let mut row_boxes = run_case(assets_12, Layout::Row, zoom);
            row_boxes.sort_by(|a, b| a[0].total_cmp(&b[0]));
            for pair in row_boxes.windows(2) {
                let g = pair[1][0] - (pair[0][0] + pair[0][2]);
                assert!((g - expected_gap).abs() <= 0.5, "Row@{zoom}: gap {g} != {expected_gap}");
            }

            let mut col_boxes = run_case(assets_12, Layout::Column, zoom);
            col_boxes.sort_by(|a, b| a[1].total_cmp(&b[1]));
            for pair in col_boxes.windows(2) {
                let g = pair[1][1] - (pair[0][1] + pair[0][3]);
                assert!((g - expected_gap).abs() <= 0.5, "Column@{zoom}: gap {g} != {expected_gap}");
            }
        }
    }

    #[test]
    #[ignore]
    fn justify_bench_400_items_and_fill_table() {
        let sizes = mixed_sizes();
        for (label, aspect) in [("1:2", 0.5), ("1:1", 1.0), ("16:9", 16. / 9.), ("3.2:1", 3.2)] {
            let fp = smart_fit(&sizes, None, 12., aspect);
            let fs: Vec<[f64; 2]> = sizes.iter().zip(&fp).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
            let fpos: Vec<[f64; 2]> = fp.iter().map(|&(p, _)| p).collect();
            let fa: f64 = fs.iter().map(|s| s[0] * s[1]).sum();
            let (fw, fh) = block_size(&fs, &fpos);
            let ff = fill_score(fa, fw, fh, aspect) * 100.;

            let jp = justify(&sizes, None, 12., aspect);
            let js: Vec<[f64; 2]> = sizes.iter().zip(&jp).map(|(s, &(_, sc))| [s[0] * sc, s[1] * sc]).collect();
            let jpos: Vec<[f64; 2]> = jp.iter().map(|&(p, _)| p).collect();
            let ja: f64 = js.iter().map(|s| s[0] * s[1]).sum();
            let (jw, jh) = block_size(&js, &jpos);
            let jf = fill_score(ja, jw, jh, aspect) * 100.;
            println!("{label:5}  smart_fit={ff:5.1}%  justify={jf:5.1}%");
        }
        let many: Vec<[f64; 2]> = (0..400).map(|i| sizes[i % sizes.len()]).collect();
        let t0 = std::time::Instant::now();
        let out = justify(&many, None, 12., 16. / 9.);
        let dt = t0.elapsed();
        assert_eq!(out.len(), 400);
        println!("400 items: {:.2} ms", dt.as_secs_f64() * 1000.);
    }

    #[test]
    fn color_sort_orders_images_and_shapes_caches_and_undoes_in_one_step() {
        let store = MemStore::default();
        let mut core = Core::new(Box::new(store), 1);
        let red_png = png_bytes(40, 40, [230, 30, 30], [255, 255, 255], 30);
        let blue_png = png_bytes(40, 40, [30, 80, 235], [20, 20, 20], 30);
        let grey_png = png_bytes(40, 40, [140, 140, 140], [140, 140, 140], 40);
        let red_asset = crate::library::store_blob(&mut core, "red.png", &red_png).unwrap();
        let blue_asset = crate::library::store_blob(&mut core, "blue.png", &blue_png).unwrap();
        let grey_asset = crate::library::store_blob(&mut core, "grey.png", &grey_png).unwrap();

        let items = vec![
            make_node("grey", Kind::Image, 120., 80., 1., "c.png", "transparent", Some(grey_asset.id.clone())),
            make_node("blue", Kind::Image, 260., 80., 2., "b.png", "transparent", Some(blue_asset.id.clone())),
            make_node("green_rect", Kind::Rectangle, 400., 80., 3., "d", "#22cc44", None),
            make_node("red", Kind::Image, 540., 80., 4., "a.png", "transparent", Some(red_asset.id.clone())),
        ];
        let before = items.clone();
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        // Empty selection falls back to all items; Row mode keeps a single horizontal line anchored at (120, 80).
        core.arrange.mode = ArrangeMode::Row;
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(Layout::Color)), &state);

        assert_eq!(order_by_x(&core, &["red", "green_rect", "blue", "grey"]), vec!["red", "green_rect", "blue", "grey"]);
        let red_node = core.board().unwrap().get("red").unwrap();
        assert!((red_node.x - 120.).abs() < 1e-6 && (red_node.y - 80.).abs() < 1e-6);
        assert!(core.arrange.dominant_colors.contains_key(&red_asset.id));
        assert!(core.arrange.dominant_colors.contains_key(&blue_asset.id));
        assert!(core.arrange.dominant_colors.contains_key(&grey_asset.id));

        // Single undo step restores every item's exact original position.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        for item in &before {
            assert_eq!(core.board().unwrap().get(&item.id), Some(item));
        }
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn async_color_sort_emits_effect_completes_once_and_caches() {
        let store = MemStore::default();
        let mut core = Core::new(Box::new(store), 1);
        core.set_async_color_sort(true);
        let red_png = png_bytes(32, 32, [220, 40, 40], [220, 40, 40], 32);
        let blue_png = png_bytes(32, 32, [40, 80, 220], [40, 80, 220], 32);
        let red_asset = crate::library::store_blob(&mut core, "red.png", &red_png).unwrap();
        let blue_asset = crate::library::store_blob(&mut core, "blue.png", &blue_png).unwrap();

        let items = vec![
            make_node("blue", Kind::Image, 50., 60., 1., "blue.png", "transparent", Some(blue_asset.id.clone())),
            make_node("red", Kind::Image, 200., 60., 2., "red.png", "transparent", Some(red_asset.id.clone())),
        ];
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.arrange.mode = ArrangeMode::Row;
        let state = core.ui_state(false, false);
        let fx = core.dispatch(Event::Run(Action::Arrange(Layout::Color)), &state);
        let (job_id, hashes) = fx.iter().find_map(|e| match e {
            Effect::ComputeDominantColors { job_id, hashes, .. } => Some((*job_id, hashes.clone())),
            _ => None,
        }).expect("emits async ComputeDominantColors");
        assert_eq!(hashes.len(), 2);
        assert_eq!(core.busy(), Some(COLOR_SORT_BUSY));

        let computed: Vec<_> = hashes
            .into_iter()
            .map(|h| {
                let rgb = crate::library::blob(&core, &h).and_then(|b| color::dominant_color_from_bytes(&b));
                (h, rgb)
            })
            .collect();
        core.dispatch(Event::DominantColors { job_id, colors: computed }, &state);
        assert_eq!(core.busy(), None);
        assert_eq!(order_by_x(&core, &["red", "blue"]), vec!["red", "blue"]);

        // Undo then sort again: cache hit runs synchronously without ComputeDominantColors.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(order_by_x(&core, &["red", "blue"]), vec!["blue", "red"]);
        let state = core.ui_state(false, false);
        let fx2 = core.dispatch(Event::Run(Action::Arrange(Layout::Color)), &state);
        assert!(!fx2.iter().any(|e| matches!(e, Effect::ComputeDominantColors { .. })));
        assert_eq!(order_by_x(&core, &["red", "blue"]), vec!["red", "blue"]);
    }

    #[test]
    fn sort_submenu_name_date_shuffle_reverse_are_single_undo_steps() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items = vec![
            make_node("a", Kind::Rectangle, 100., 50., 3., "charlie", "#ff0000", None),
            make_node("b", Kind::Rectangle, 250., 50., 1., "alpha", "#00ff00", None),
            make_node("c", Kind::Rectangle, 400., 50., 2., "bravo", "#0000ff", None),
        ];
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.arrange.mode = ArrangeMode::Row;

        // Open Object -> Arrange submenu (positions only) and verify the sort entries exist.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:top:object".into(), Value::Click), &state);
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:sub:object:arrange".into(), Value::Click), &state);
        let tree = core.panel(Panel::MainMenu).unwrap();
        for id in ["menu:sort:color", "menu:sort:name", "menu:sort:addition", "menu:sort:random", "menu:sort:reverse"] {
            assert!(tree.find(id).is_some(), "missing {id}");
        }

        // Sort by name: alpha (b), bravo (c), charlie (a).
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:sort:name".into(), Value::Click), &state);
        assert_eq!(order_by_x(&core, &["a", "b", "c"]), vec!["b", "c", "a"]);

        // Reverse order: a, c, b.
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:sort:reverse".into(), Value::Click), &state);
        assert_eq!(order_by_x(&core, &["a", "b", "c"]), vec!["a", "c", "b"]);

        // Sort by date added (z: 1=b, 2=c, 3=a).
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:sort:addition".into(), Value::Click), &state);
        assert_eq!(order_by_x(&core, &["a", "b", "c"]), vec!["b", "c", "a"]);

        // Shuffle changes order and undoes in one step.
        let before_shuffle = order_by_x(&core, &["a", "b", "c"]);
        core.dispatch(Event::Ui(Panel::MainMenu, "menu:sort:random".into(), Value::Click), &state);
        assert_ne!(order_by_x(&core, &["a", "b", "c"]), before_shuffle);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(order_by_x(&core, &["a", "b", "c"]), before_shuffle);
    }

    #[test]
    fn same_sort_twice_reverses_and_padding_sets_gap() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items = vec![
            make_node("a", Kind::Rectangle, 100., 50., 3., "charlie", "#ff0000", None),
            make_node("b", Kind::Rectangle, 250., 50., 1., "alpha", "#00ff00", None),
            make_node("c", Kind::Rectangle, 400., 50., 2., "bravo", "#0000ff", None),
        ];
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.arrange.mode = ArrangeMode::Row;
        core.selection = vec!["a".into(), "b".into(), "c".into()];
        core.settings.set("alignmentPadding", crate::settings::Value::Int(40)).unwrap();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(Layout::Name)), &state);
        assert_eq!(order_by_x(&core, &["a", "b", "c"]), vec!["b", "c", "a"]);
        let board = core.board().unwrap();
        let (b, c) = (board.get("b").unwrap(), board.get("c").unwrap());
        assert!((c.x - b.x - b.width - 40.).abs() < 1e-9, "gap follows alignmentPadding");
        core.dispatch(Event::Run(Action::Arrange(Layout::Name)), &state);
        assert_eq!(order_by_x(&core, &["a", "b", "c"]), vec!["a", "c", "b"], "second identical sort reverses");
        core.dispatch(Event::Run(Action::Arrange(Layout::Name)), &state);
        assert_eq!(order_by_x(&core, &["a", "b", "c"]), vec!["b", "c", "a"], "third flips back");
    }

    #[test]
    fn align_and_normalize_with_no_selection_act_on_every_loose_image() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items = vec![
            make_node("a", Kind::Rectangle, 100., 50., 1., "a", "#ff0000", None),
            make_node("b", Kind::Rectangle, 250., 90., 2., "b", "#00ff00", None),
            make_node("c", Kind::Rectangle, 400., 20., 3., "c", "#0000ff", None),
        ];
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.selection.clear();
        let state = core.ui_state(false, false);
        assert!(crate::action::enabled(Action::Arrange(Layout::Left), &state), "enabled with items and no selection");
        core.dispatch(Event::Run(Action::Arrange(Layout::Left)), &state);
        let board = core.board().unwrap();
        let xs: Vec<f64> = ["a", "b", "c"].iter().map(|id| board.get(id).unwrap().x).collect();
        assert!(xs.iter().all(|x| (x - xs[0]).abs() < 1e-9), "all three share one left edge: {xs:?}");
        assert!(core.selection.is_empty(), "the selection stays empty");
    }

    #[test]
    fn expand_groups_replaces_parent_with_members() {
        let mut g = make_node("g", Kind::Rectangle, 0., 0., 1., "g", "#000000", None);
        (g.kind, g.parent_id) = (Kind::Frame, None);
        let mut k1 = make_node("k1", Kind::Rectangle, 0., 0., 2., "k1", "#000000", None);
        k1.parent_id = Some("g".into());
        let mut k2 = make_node("k2", Kind::Rectangle, 0., 0., 3., "k2", "#000000", None);
        k2.parent_id = Some("g".into());
        let lone = make_node("x", Kind::Rectangle, 0., 0., 4., "x", "#000000", None);
        let all = [&g, &k1, &k2, &lone];
        assert_eq!(expand_groups(&all, &["g".into(), "x".into()]), vec!["k1", "k2", "x"]);
        assert_eq!(expand_groups(&all, &["k2".into()]), vec!["k2"]);
        // An image with an attached caption note stays the content.
        let img = make_node("img", Kind::Image, 0., 0., 5., "img", "#000000", None);
        let mut note = make_node("note", Kind::Note, 0., 0., 6., "note", "#000000", None);
        note.parent_id = Some("img".into());
        assert_eq!(expand_groups(&[&img, &note], &["img".into()]), vec!["img", "note"]);
    }

    fn typed_node(id: &str, kind: &str, x: f64, y: f64, w: f64, h: f64, z: f64) -> Node {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": kind,
            "x": x, "y": y, "width": w, "height": h,
            "rotation": 0, "opacity": 1, "z": z, "locked": false, "name": id,
            "fill": "#888888", "stroke": "transparent", "strokeWidth": 0,
            "text": if kind == "note" || kind == "text" { "hello note" } else { "" },
            "fontSize": 16, "points": [], "asset": null, "url": null, "comment": ""
        }))
        .unwrap()
    }

    /// Verify a hole-free guillotine collage: no overlaps, aspect ratios kept, equal `gap` between
    /// touching neighbours, and expanded union area (items + half-gaps clamped to bbox) equals bbox
    /// area within 0.5%.
    fn assert_collage_tight(orig_sizes: &[[f64; 2]], boxes: &[[f64; 4]], gap: f64, label: &str) {
        assert_eq!(orig_sizes.len(), boxes.len());
        let placed_sizes: Vec<[f64; 2]> = boxes.iter().map(|b| [b[2], b[3]]).collect();
        let placed_pos: Vec<[f64; 2]> = boxes.iter().map(|b| [b[0], b[1]]).collect();
        assert!(!overlaps(&placed_sizes, &placed_pos), "{label}: items overlap");

        let min_x = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
        let min_y = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
        let max_x = boxes.iter().map(|b| b[0] + b[2]).fold(f64::NEG_INFINITY, f64::max);
        let max_y = boxes.iter().map(|b| b[1] + b[3]).fold(f64::NEG_INFINITY, f64::max);
        let bbox_area = (max_x - min_x) * (max_y - min_y);
        assert!(bbox_area > 0., "{label}: degenerate bbox");

        // Aspect ratio preservation and total item area preservation.
        let mut orig_total = 0.;
        let mut new_total = 0.;
        for (i, (orig, b)) in orig_sizes.iter().zip(boxes).enumerate() {
            assert!(b[2] > 0. && b[3] > 0. && b[2].is_finite() && b[3].is_finite(), "{label}: bad box {i}");
            let r0 = orig[0] / orig[1];
            let r1 = b[2] / b[3];
            assert!(((r1 - r0) / r0).abs() < 1e-5, "{label}: aspect drift at {i}: {r0} vs {r1}");
            orig_total += orig[0] * orig[1];
            new_total += b[2] * b[3];
        }
        assert!(
            ((new_total - orig_total) / orig_total).abs() < 0.02,
            "{label}: total area drifted: {new_total:.1} vs {orig_total:.1}"
        );

        // Expand each item by gap/2 clamped to the bounding box: in a hole-free guillotine layout
        // with uniform gaps, these expanded tiles are disjoint and cover 100% of the bounding box.
        let half = gap * 0.5;
        let expanded: Vec<[f64; 4]> = boxes
            .iter()
            .map(|b| {
                let x0 = (b[0] - half).max(min_x);
                let y0 = (b[1] - half).max(min_y);
                let x1 = (b[0] + b[2] + half).min(max_x);
                let y1 = (b[1] + b[3] + half).min(max_y);
                [x0, y0, x1 - x0, y1 - y0]
            })
            .collect();
        let exp_sizes: Vec<[f64; 2]> = expanded.iter().map(|b| [b[2], b[3]]).collect();
        let exp_pos: Vec<[f64; 2]> = expanded.iter().map(|b| [b[0], b[1]]).collect();
        assert!(!overlaps(&exp_sizes, &exp_pos), "{label}: gaps narrower than {gap}");
        let exp_area: f64 = expanded.iter().map(|b| b[2] * b[3]).sum();
        let hole_frac = (bbox_area - exp_area).abs() / bbox_area;
        assert!(hole_frac < 0.005, "{label}: holes detected (frac={hole_frac:.5}, exp={exp_area:.1}, bbox={bbox_area:.1})");

        // Equal gaps: every non-boundary item has a left/top neighbour at exact distance `gap`.
        for (i, b) in boxes.iter().enumerate() {
            if (b[0] - min_x).abs() > 0.5 {
                let has_left = boxes.iter().enumerate().any(|(j, o)| {
                    j != i
                        && o[1] < b[1] + b[3] - 1e-3
                        && b[1] < o[1] + o[3] - 1e-3
                        && ((b[0] - (o[0] + o[2])) - gap).abs() <= 0.5
                });
                assert!(has_left, "{label}: item {i} missing exact horizontal gap {gap}");
            }
            if (b[1] - min_y).abs() > 0.5 {
                let has_above = boxes.iter().enumerate().any(|(j, o)| {
                    j != i
                        && o[0] < b[0] + b[2] - 1e-3
                        && b[0] < o[0] + o[2] - 1e-3
                        && ((b[1] - (o[1] + o[3])) - gap).abs() <= 0.5
                });
                assert!(has_above, "{label}: item {i} missing exact vertical gap {gap}");
            }
        }
    }

    #[test]
    fn smart_fit_collage_differs_from_justify_and_keeps_big_item_largest() {
        // 1 big image + 4 small images: Smart fit makes a nested collage (big spans beside smalls)
        // rather than equal-height Justify rows.
        let sizes = vec![[600., 600.], [200., 200.], [200., 200.], [200., 200.], [200., 200.]];
        let gap = arrange_gap();
        let aspect = 16. / 9.;

        let fit = smart_fit(&sizes, None, gap, aspect);
        let just = justify(&sizes, None, gap, aspect);

        let fit_boxes: Vec<[f64; 4]> = sizes
            .iter()
            .zip(&fit)
            .map(|(s, &(p, sc))| [p[0], p[1], s[0] * sc, s[1] * sc])
            .collect();
        assert_collage_tight(&sizes, &fit_boxes, gap, "1-big+4-small");

        // Big item keeps strictly the largest area (at least 3x larger than any small item).
        let big_area = fit_boxes[0][2] * fit_boxes[0][3];
        let max_small_area = fit_boxes[1..].iter().map(|b| b[2] * b[3]).fold(0., f64::max);
        assert!(
            big_area > max_small_area * 3.0,
            "big item should stay much larger than smalls: big={big_area:.1} vs small={max_small_area:.1}"
        );

        // Result must differ materially from justify() (scale and/or positions).
        let max_diff = fit
            .iter()
            .zip(&just)
            .map(|((fp, fs), (jp, js))| {
                (fp[0] - jp[0]).abs().max((fp[1] - jp[1]).abs()).max((fs - js).abs() * 100.)
            })
            .fold(0., f64::max);
        assert!(max_diff > 20., "Smart fit should differ from justify() on 1-big+4-small (diff={max_diff:.2})");
    }

    #[test]
    fn fit_frame_shrinks_around_contents_and_keeps_them_in_place() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items = vec![
            typed_node("f", "frame", 0., 0., 800., 600., 0.),
            typed_node("a", "image", 100., 100., 100., 80., 1.),
            typed_node("b", "image", 300., 200., 100., 100., 2.),
            typed_node("o", "image", 900., 900., 50., 50., 3.),
        ];
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        let fx = fit_frame_to_contents(&mut core, "f");
        assert!(!fx.is_empty());
        let board = core.board().unwrap();
        let f = board.get("f").unwrap();
        assert_eq!((f.x, f.y, f.width, f.height), (100. - FRAME_FIT_PAD, 100. - FRAME_FIT_PAD, 300. + 2. * FRAME_FIT_PAD, 200. + 2. * FRAME_FIT_PAD));
        assert_eq!((board.get("a").unwrap().x, board.get("o").unwrap().x), (100., 900.));
    }

    #[test]
    fn smart_fit_six_image_collage_fills_rect_anchors_keeps_camera_and_undoes_all() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        // 6 images modelled on shot-smartfit2.png (1 big square, 2 portraits, 1 wide, 2 small landscapes).
        let items = vec![
            typed_node("img0", "image", 120., 80., 420., 400., 1.),
            typed_node("img1", "image", 568., 80., 180., 230., 2.),
            typed_node("img2", "image", 776., 80., 410., 210., 3.),
            typed_node("img3", "image", 120., 508., 270., 160., 4.),
            typed_node("img4", "image", 418., 508., 280., 150., 5.),
            typed_node("img5", "image", 776., 318., 170., 200., 6.),
        ];
        let orig_sizes: Vec<[f64; 2]> = items.iter().map(|n| [n.width, n.height]).collect();
        let before = items.clone();
        let ids: Vec<String> = items.iter().map(|n| n.id.clone()).collect();
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        core.selection = ids.clone();

        let cam_before = crate::camera::Camera { x: -45., y: 30., zoom: 0.85, flip_x: false };
        core.set_camera(cam_before);

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(Layout::Fit)), &state);
        assert_eq!(core.camera, cam_before, "Smart fit must not move the camera");

        let board = core.board().unwrap();
        let boxes: Vec<[f64; 4]> = ids.iter().map(|id| bounds(board.get(id).unwrap())).collect();
        assert_collage_tight(&orig_sizes, &boxes, arrange_gap(), "6-image-collage");

        // Top-left anchored at selection's previous top-left (120, 80).
        let min_x = boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
        let min_y = boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
        assert!((min_x - 120.).abs() < 1e-4 && (min_y - 80.).abs() < 1e-4, "anchor shifted: ({min_x}, {min_y})");

        // Actually resized items (not just repositioned).
        assert!(
            before.iter().any(|old| {
                let cur = board.get(&old.id).unwrap();
                (cur.width - old.width).abs() > 1. || (cur.height - old.height).abs() > 1.
            }),
            "Smart fit must resize images to remove holes"
        );

        // One undo step restores every item's exact position AND size.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        for item in &before {
            assert_eq!(core.board().unwrap().get(&item.id), Some(item));
        }
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn smart_fit_mixed_selection_keeps_note_text_table_and_frame_sizes() {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items = vec![
            typed_node("img1", "image", 100., 100., 500., 400., 1.),
            typed_node("img2", "image", 640., 100., 220., 300., 2.),
            typed_node("vid1", "video", 900., 100., 320., 180., 3.),
            typed_node("note1", "note", 100., 540., 240., 140., 4.),
            typed_node("text1", "text", 380., 540., 180., 60., 5.),
            typed_node("tbl1", "table", 600., 540., 300., 200., 6.),
            typed_node("frame1", "frame", 940., 540., 360., 260., 7.),
        ];
        let before = items.clone();
        let ids: Vec<String> = items.iter().map(|n| n.id.clone()).collect();
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        core.selection = ids.clone();

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(Layout::Fit)), &state);

        let board = core.board().unwrap();
        // Fixed items keep their exact sizes and text_scale.
        for fixed_id in ["note1", "text1", "tbl1", "frame1"] {
            let old = before.iter().find(|n| n.id == fixed_id).unwrap();
            let cur = board.get(fixed_id).unwrap();
            assert!((cur.width - old.width).abs() < 1e-6, "{fixed_id} width changed: {} vs {}", cur.width, old.width);
            assert!((cur.height - old.height).abs() < 1e-6, "{fixed_id} height changed: {} vs {}", cur.height, old.height);
            assert!((cur.text_scale - old.text_scale).abs() < 1e-6, "{fixed_id} text_scale changed");
        }

        // Media items (images + video) form a tight hole-free collage preserving aspect ratios.
        let media_ids = ["img1", "img2", "vid1"];
        let media_orig: Vec<[f64; 2]> = media_ids
            .iter()
            .map(|id| {
                let n = before.iter().find(|n| n.id == *id).unwrap();
                [n.width, n.height]
            })
            .collect();
        let media_boxes: Vec<[f64; 4]> = media_ids.iter().map(|id| bounds(board.get(id).unwrap())).collect();
        assert_collage_tight(&media_orig, &media_boxes, arrange_gap(), "mixed-media");

        // All arranged items (including the standalone frame) do not overlap.
        let all_boxes: Vec<[f64; 4]> = ids.iter().map(|id| bounds(board.get(id).unwrap())).collect();
        let all_sizes: Vec<[f64; 2]> = all_boxes.iter().map(|b| [b[2], b[3]]).collect();
        let all_pos: Vec<[f64; 2]> = all_boxes.iter().map(|b| [b[0], b[1]]).collect();
        assert!(!overlaps(&all_sizes, &all_pos), "mixed selection items overlapped");

        // Single undo restores all items.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        for item in &before {
            assert_eq!(core.board().unwrap().get(&item.id), Some(item));
        }
    }

    #[test]
    fn smart_fit_sixty_items_is_hole_free_and_fast() {
        let base = mixed_sizes();
        let sizes: Vec<[f64; 2]> = (0..60).map(|i| base[i % base.len()]).collect();
        let gap = arrange_gap();
        let t0 = std::time::Instant::now();
        let placed = smart_fit(&sizes, None, gap, 16. / 9.);
        let dt = t0.elapsed();
        let boxes: Vec<[f64; 4]> = sizes
            .iter()
            .zip(&placed)
            .map(|(s, &(p, sc))| [p[0], p[1], s[0] * sc, s[1] * sc])
            .collect();
        assert_collage_tight(&sizes, &boxes, gap, "60-items");
        // Budget is < 30 ms in release (generous ceiling in unoptimized debug tests).
        let max_ms = if cfg!(debug_assertions) { 500. } else { 30. };
        assert!(dt.as_secs_f64() * 1000. < max_ms, "60-item smart_fit too slow: {:.2} ms", dt.as_secs_f64() * 1000.);
    }

    fn all_finite(p: &[([f64; 2], f64)]) -> bool {
        p.iter().all(|(pos, f)| pos[0].is_finite() && pos[1].is_finite() && f.is_finite() && *f > 0.)
    }

    #[test]
    fn smart_fit_and_fit_fixed_never_panic_on_degenerate_sizes() {
        let nan = f64::NAN;
        let cases: Vec<Vec<[f64; 2]>> = vec![
            vec![[nan, 10.], [20., nan], [30., 30.]],
            vec![[f64::INFINITY, 5.], [10., 10.]],
            vec![[0., 0.], [0., 0.]],
            vec![[1e9, 1.], [1., 1e9], [100., 100.]],
            vec![[1e200, 1e200], [1e200, 1e200], [5., 5.]],
            (0..300).map(|i| [40. + (i % 17) as f64 * 13., 30. + (i % 11) as f64 * 17.]).collect(),
        ];
        for sizes in &cases {
            let n = sizes.len();
            let order: Vec<usize> = (0..n).rev().collect();
            for ord in [None, Some(order.as_slice())] {
                assert_eq!(fit_fixed(sizes, ord, 10., 1.5).len(), n);
                let placed = smart_fit(sizes, ord, 10., 1.5);
                assert_eq!(placed.len(), n);
                assert!(all_finite(&placed), "non-finite placement for {:?}", &sizes[..sizes.len().min(3)]);
            }
        }
    }

    #[test]
    fn justify_unavoidable_spread_cases_stay_within_two_x() {
        for (n, aspect) in [(3usize, 1.0), (5, 0.5)] {
            let sizes = vec![[100., 100.]; n];
            let placed = justify(&sizes, None, 10., aspect);
            let hs: Vec<f64> = placed.iter().map(|&(_, f)| 100. * f).collect();
            let (lo, hi) = hs.iter().fold((f64::MAX, 0f64), |(l, h), &v| (l.min(v), h.max(v)));
            assert!(hi / lo <= 2.0 + 1e-6, "{n} squares at {aspect}: spread {}", hi / lo);
        }
    }

    #[test]
    fn scale_keeps_the_exact_placed_size_without_a_one_pixel_floor() {
        let n = sized_img("t", 0., 0., 100., 2., 1.);
        let s = scale(&n, 0.1);
        assert!((s.width - 10.).abs() < 1e-9 && (s.height - 0.2).abs() < 1e-9, "{}x{}", s.width, s.height);
    }

    #[test]
    fn mixed_fit_follows_reading_order_across_scalable_and_fixed_items() {
        let sizes = [[100., 100.], [300., 200.], [200., 100.], [80., 80.]];
        let order = [0usize, 1, 2, 3];
        // 0 and 3 are fixed boxes; 1 and 2 scalable.
        let placed = fit_mixed_sizes(&sizes, &[1, 2], &[0, 3], Some(&order), 10., 1.5);
        let y = |i: usize| placed[i].0[1];
        assert!(y(0) < y(1) && y(2) < y(3), "order broken: {:?}", placed);
        assert_eq!((placed[0].1, placed[3].1), (1., 1.));
    }

    fn frame_board() -> Core {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let mut conn = typed_node("conn", "connector", 150., 150., 550., 1., 9.);
        conn.points = vec![[0., 0.], [550., 0.]];
        conn.start_binding = Some("kid".into());
        conn.end_binding = Some("out".into());
        let items = vec![
            typed_node("frame", "frame", 0., 0., 300., 300., 1.),
            typed_node("kid", "image", 100., 100., 100., 100., 2.),
            typed_node("out", "image", 600., 100., 200., 100., 3.),
            typed_node("img2", "image", 600., 300., 100., 200., 4.),
            conn,
        ];
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        core.selection = ["frame", "kid", "out", "img2"].iter().map(|s| s.to_string()).collect();
        core
    }

    #[test]
    fn fit_keeps_selected_frame_carries_co_selected_child_and_maps_connector() {
        let mut core = frame_board();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(Layout::Fit)), &state);
        let b = core.board().unwrap();
        let (f, k, o, c) = (b.get("frame").unwrap(), b.get("kid").unwrap(), b.get("out").unwrap(), b.get("conn").unwrap());
        assert_eq!((f.width, f.height, k.width, k.height), (300., 300., 100., 100.));
        assert!((k.x - f.x - 100.).abs() < 1e-6 && (k.y - f.y - 100.).abs() < 1e-6, "child left its frame");
        let (expected_start, expected_end) =
            crate::markup::resolve_connector_endpoints(k, o, crate::markup::CONNECTOR_GAP_PX);
        let start = [c.x + c.points[0][0], c.y + c.points[0][1]];
        let end = [c.x + c.points[1][0], c.y + c.points[1][1]];
        assert!((start[0] - expected_start[0]).abs() < 1e-6 && (start[1] - expected_start[1]).abs() < 1e-6,
            "start {start:?} != {expected_start:?}");
        assert!((end[0] - expected_end[0]).abs() < 1e-6 && (end[1] - expected_end[1]).abs() < 1e-6,
            "end {end:?} != {expected_end:?}");
        let ob = bounds(o);
        let kb = bounds(k);
        assert!(end[0] < ob[0] || end[0] > ob[0] + ob[2] || end[1] < ob[1] || end[1] > ob[1] + ob[3],
            "connector end {end:?} must sit outside target {ob:?}");
        assert!(start[0] < kb[0] || start[0] > kb[0] + kb[2] || start[1] < kb[1] || start[1] > kb[1] + kb[3],
            "connector start {start:?} must sit outside source {kb:?}");
    }

    #[test]
    fn sorting_in_fit_mode_keeps_the_selected_frame_in_the_layout() {
        let mut core = frame_board();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(Layout::Fit)), &state);
        core.dispatch(Event::Run(Action::Arrange(Layout::Reverse)), &state);
        let b = core.board().unwrap();
        let fb = bounds(b.get("frame").unwrap());
        for id in ["out", "img2"] {
            let ob = bounds(b.get(id).unwrap());
            let apart = ob[0] >= fb[0] + fb[2] || fb[0] >= ob[0] + ob[2] || ob[1] >= fb[1] + fb[3] || fb[1] >= ob[1] + ob[3];
            assert!(apart, "{id} overlaps the frame after a Fit-mode sort: the frame was dropped from the layout");
        }
    }

    fn sizes_of(core: &Core) -> Vec<(String, [f64; 2])> {
        let mut v: Vec<_> = core.board().unwrap().items().into_iter().map(|n| (n.id.clone(), [n.width, n.height])).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    fn mix_core() -> Core {
        let mut core = Core::new(Box::new(MemStore::default()), 1);
        let items: Vec<Node> = mixed_sizes().iter().enumerate()
            .map(|(i, s)| sized_img(&format!("n{i}"), i as f64 * 900., 0., s[0], s[1], i as f64)).collect();
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        core
    }

    #[test]
    fn arrange_and_align_modes_never_rescale_items() {
        let layouts = [
            Layout::Pack, Layout::Stack, Layout::Name, Layout::Addition, Layout::Random, Layout::Reverse,
            Layout::Left, Layout::Right, Layout::Top, Layout::Bottom, Layout::CenterH, Layout::CenterV,
            Layout::DistributeH, Layout::DistributeV,
        ];
        for layout in layouts {
            let mut core = mix_core();
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::SelectAll), &state);
            let state = core.ui_state(false, false);
            // Normalize first, then the positions-only mode: the earlier sizes must survive.
            core.dispatch(Event::Run(Action::Arrange(Layout::Width)), &state);
            let normalized = sizes_of(&core);
            core.dispatch(Event::Run(Action::Arrange(layout)), &state);
            assert_eq!(sizes_of(&core), normalized, "{layout:?} changed item sizes");
        }
    }

    #[test]
    fn sorting_after_smart_fit_or_justify_keeps_sizes() {
        for first in [Layout::Fit, Layout::Justify] {
            for sort in [Layout::Name, Layout::Reverse, Layout::Random] {
                let mut core = mix_core();
                let state = core.ui_state(false, false);
                let original = sizes_of(&core);
                core.dispatch(Event::Run(Action::Arrange(first)), &state);
                let fitted = sizes_of(&core);
                assert_ne!(fitted, original, "{first:?} should rescale for this test to mean anything");
                core.dispatch(Event::Run(Action::Arrange(sort)), &state);
                assert_eq!(sizes_of(&core), fitted, "{sort:?} after {first:?} rescaled items");
            }
        }
    }
}
