//! Pure item resizing ported from Studio's `resizeItem` and resize drag math.
use std::collections::BTreeMap;

use crate::select::Handle;
use ref_editor::{Kind, Node};

/// Resize `item` by dragging `handle` from `from` to `to` in world coordinates.
///
/// Only the dragged delta matters, so a handle on the selection box of an open path (inflated by
/// half the stroke, see [`crate::markup::ink_bounds`]) resizes the underlying path box by exactly
/// that delta: the stroke padding stays put and the frame follows the pointer edge.
///
/// Any handle (side or corner) changes width and height independently unless the item's ratio is
/// locked ([`ratio_locked`]); a note or text then keeps its font size and re-wraps. Shift inverts the
/// lock: it keeps the ratio of an unlocked item (a table excepted) and frees a locked one.
/// Whether a single-item resize keeps the item's aspect ratio given `shift`.
pub(crate) fn keeps_ratio(item: &Node, shift: bool) -> bool {
    // A table never keeps a ratio: its tracks have their own limits.
    ratio_locked(item) != (shift && item.kind != Kind::Table)
}

/// Whether a single-item resize re-wraps a note or text instead of scaling its type.
pub(crate) fn rewraps_text(item: &Node, shift: bool) -> bool {
    !keeps_ratio(item, shift) && matches!(item.kind, Kind::Text | Kind::Note)
}

/// PureRef `canvas_first` plain text keeps its ratio when selected (`!editing_text`).
/// Notes reflow on an ordinary drag in both shells.
pub(crate) fn keeps_ratio_for(item: &Node, shift: bool, canvas_first: bool, editing_text: bool) -> bool {
    if canvas_first && !editing_text && item.kind == Kind::Text {
        !item.free_ratio != shift
    } else {
        keeps_ratio(item, shift)
    }
}

/// Mode-aware counterpart to [`rewraps_text`].
pub(crate) fn rewraps_text_for(item: &Node, shift: bool, canvas_first: bool, editing_text: bool) -> bool {
    if canvas_first && !editing_text && item.kind == Kind::Text {
        false
    } else {
        rewraps_text(item, shift)
    }
}

pub fn resize(item: &Node, handle: Handle, from: [f64; 2], to: [f64; 2], shift: bool) -> Node {
    resize_for(item, handle, from, to, shift, false, false)
}

/// Resize one item with PureRef's two-mode plain text rule when `canvas_first` is enabled.
pub fn resize_for(
    item: &Node,
    handle: Handle,
    from: [f64; 2],
    to: [f64; 2],
    shift: bool,
    canvas_first: bool,
    editing_text: bool,
) -> Node {
    let keep_ratio = keeps_ratio_for(item, shift, canvas_first, editing_text);
    let mut next = resize_box(item, handle, from, to, keep_ratio);
    if !keep_ratio && matches!(item.kind, Kind::Text | Kind::Note) {
        rewrap(item, &mut next, handle);
    }
    next
}

/// One dimension typed into the properties panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Dim {
    Width(f64),
    Height(f64),
}

/// The properties panel W or H field: the same rule as the Right or Bottom side handle. A locked
/// ratio scales the other dimension too; otherwise only that dimension changes and a note or text
/// keeps its font size and re-wraps. Contents (path points, table tracks) scale with the box. The
/// top-left corner stays put (on a rotated note or text, its own top-left corner). A connector's
/// box follows its endpoints, so its size is not editable.
pub(crate) fn set_size(item: &Node, dim: Dim) -> Node {
    if item.kind == Kind::Connector {
        return item.clone();
    }
    let mut next = item.clone();
    let locked = ratio_locked(item) && item.width > 0. && item.height > 0.;
    let (want_w, want_h) = match dim {
        Dim::Width(w) => (w, item.height),
        Dim::Height(h) => (item.width, h),
    };
    if locked {
        let raw = match dim {
            Dim::Width(w) => w / item.width,
            Dim::Height(h) => h / item.height,
        };
        let short = item.width.min(item.height);
        let scale = raw.max(min_side(short) / short).min(MAX_SIDE / item.width.max(item.height));
        (next.width, next.height) = (item.width * scale, item.height * scale);
    } else {
        let [wl, hl] = size_limits(item);
        (next.width, next.height) = (clamp(want_w, wl), clamp(want_h, hl));
    }
    if !locked && matches!(item.kind, Kind::Text | Kind::Note) {
        rewrap(item, &mut next, if matches!(dim, Dim::Width(_)) { Handle::Right } else { Handle::Bottom });
    } else {
        scale_single(item, &mut next);
    }
    // The item's own top-left corner stays put, whatever its rotation.
    [next.x, next.y] = anchored(item, next.width, next.height, 1., 1.);
    next
}

/// Largest width or height `ref_editor::validate` accepts.
const MAX_SIDE: f64 = 1e8;
/// Smallest side (world units) a resize shrinks an item to; an item already smaller keeps its size.
const MIN_SIDE: f64 = 4.;

/// The smallest side a resize may give an item whose current side is `current`.
fn min_side(current: f64) -> f64 {
    MIN_SIDE.min(current).max(1.)
}

/// Narrowest box (in the note's own pixels, before its scale) a note or text may be wrapped into:
/// its padding plus two glyphs, so a word never breaks into one letter per line.
pub(crate) fn min_text_width(item: &Node) -> f64 {
    let font = if item.font_size > 0. { item.font_size } else { 16. };
    2. * crate::text::padding(item)[0] + 2. * font.max(8.)
}
/// The table column and row sizes `ref_editor::validate` accepts.
const TRACKS: [f64; 2] = [1., 1e6];

/// `v` within `[lo, hi]`; the upper bound wins if the range is empty.
fn clamp(v: f64, [lo, hi]: [f64; 2]) -> f64 {
    v.max(lo).min(hi)
}

/// The scales that keep every track of a table within [`TRACKS`].
fn track_scales(tracks: &[f64]) -> Option<[f64; 2]> {
    let min = tracks.iter().copied().fold(f64::INFINITY, f64::min);
    let max = tracks.iter().copied().fold(0., f64::max);
    (min > 0. && max.is_finite()).then(|| [TRACKS[0] / min, TRACKS[1] / max])
}

/// The widths and heights a single-item resize may give `item`: at least one unit and at most
/// [`MAX_SIDE`]; a table also keeps every column and row within [`TRACKS`] while its title strip
/// keeps its height (see [`scale_single`]).
fn size_limits(item: &Node) -> [[f64; 2]; 2] {
    let (mut w, mut h) = ([min_side(item.width), MAX_SIDE], [min_side(item.height), MAX_SIDE]);
    if let Some(table) = &item.table {
        if let Some([lo, hi]) = track_scales(&table.columns) {
            w = [w[0].max(item.width * lo), w[1].min(item.width * hi)];
        }
        let rows: f64 = table.heights.iter().sum();
        let title = crate::table_style::title_height(item);
        if let Some([lo, hi]) = track_scales(&table.heights) {
            h = [h[0].max(title + rows * lo), h[1].min(title + rows * hi)];
        }
    }
    [w, h]
}

/// Scale the contents of a single item resized from `item` to `next`'s box. A table's font does
/// not scale, so its title strip keeps its height and only the rows take the height change.
fn scale_single(item: &Node, next: &mut Node) {
    let sx = if item.width > 0. { next.width / item.width } else { 1. };
    let sy = if item.height > 0. { next.height / item.height } else { 1. };
    let rows_sy = match &item.table {
        Some(table) => {
            let rows: f64 = table.heights.iter().sum();
            let title = crate::table_style::title_height(item);
            if rows > 0. { (next.height - title) / rows } else { sy }
        }
        None => sy,
    };
    scale_contents(next, sx, sy, rows_sy);
}

/// The top-left of a `width` x `height` box resized from `item` with its edge opposite
/// `(horiz, vert)` fixed in the item's own axes (`0` keeps that axis centred).
fn anchored(item: &Node, width: f64, height: f64, horiz: f64, vert: f64) -> [f64; 2] {
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let cx = (width - item.width) / 2. * horiz;
    let cy = (height - item.height) / 2. * vert;
    [
        item.x + item.width / 2. + cx * ca - cy * sa - width / 2.,
        item.y + item.height / 2. + cx * sa + cy * ca - height / 2.,
    ]
}

/// Kinds with a "Keep aspect ratio" control (selection bar, context menu, properties): their ratio
/// is locked until the user turns it off. Every other kind has no lock, so its sides stretch.
pub(crate) fn ratio_locked(item: &Node) -> bool {
    !item.free_ratio && matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed)
}

/// A free drag on a note or text keeps its font size: the wrap width (or the minimum height) follows
/// the box, the text lays out again and the box takes the measured size. A width change keeps the top
/// edge where it was; a height change never shrinks the box below its text. A corner does both.
fn rewrap(item: &Node, next: &mut Node, handle: Handle) {
    let scale = if item.text_scale > 0. { item.text_scale } else { 1. };
    next.text_scale = scale;
    let horizontal = !matches!(handle, Handle::Top | Handle::Bottom);
    let vertical = !matches!(handle, Handle::Left | Handle::Right);
    let (iw, ih) = (next.width / scale, next.height / scale);
    next.text_box = match item.text_box {
        Some([_, bh]) if !vertical => Some([iw, bh]),
        None if !vertical => Some([iw, 0.]),
        Some([bw, _]) if !horizontal => Some([bw, ih]),
        Some(_) => Some([iw, ih]),
        // Auto width stays auto width: a vertical drag cannot give it a minimum height.
        None if !horizontal => None,
        None => Some([iw, ih]),
    };
    if horizontal {
        // The wrap width keeps at least two glyphs beside the padding, so the text never breaks into
        // one letter per line and always stays inside the box `fit` measures.
        let min = min_text_width(item);
        if let Some(b) = &mut next.text_box
            && b[0] < min
        {
            b[0] = min;
            next.width = min * scale;
        }
    }
    let width = next.width;
    crate::text::fit(next);
    // Measured width can differ from the dragged one only by layout rounding; keep the drag.
    if horizontal {
        next.width = width;
    }
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    // Offset of the new centre from the old one, in the item's own axes, anchored at the edge opposite
    // the handle (and at the top edge across a width change).
    let (horiz, vert) = handle_axes(handle);
    let cx = horiz * (next.width - item.width) / 2.;
    let cy = if vert < 0. { -1. } else { 1. } * (next.height - item.height) / 2.;
    next.x = item.x + item.width / 2. + cx * ca - cy * sa - next.width / 2.;
    next.y = item.y + item.height / 2. + cx * sa + cy * ca - next.height / 2.;
}

/// The box change of a handle drag; `keep_ratio` scales uniformly.
fn resize_box(item: &Node, handle: Handle, from: [f64; 2], to: [f64; 2], keep_ratio: bool) -> Node {
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let wx = to[0] - from[0];
    let wy = to[1] - from[1];
    let dx = wx * ca + wy * sa;
    let dy = -wx * sa + wy * ca;
    let (horiz, vert) = handle_axes(handle);
    let width = item.width + horiz * dx;
    let height = item.height + vert * dy;

    let (width, height) = if keep_ratio && item.width > 0. && item.height > 0. {
        // Side handles scale uniformly too; the shorter side stays at least one world unit and
        // the longer one at most [`MAX_SIDE`].
        let (w, h) = (item.width, item.height);
        let range = [min_side(w.min(h)) / w.min(h), MAX_SIDE / w.max(h)];
        let scale = if vert == 0.0 {
            width / w
        } else if horiz == 0.0 {
            height / h
        } else {
            // Project the signed corner position onto the original diagonal.
            (w * width + h * height) / (w * w + h * h)
        };
        let scale = clamp(scale, range);
        (w * scale, h * scale)
    } else {
        let [wl, hl] = size_limits(item);
        (clamp(width, wl), clamp(height, hl))
    };

    let mut next = item.clone();
    next.width = width;
    next.height = height;
    [next.x, next.y] = anchored(item, width, height, horiz, vert);
    scale_single(item, &mut next);
    if next.kind == Kind::Connector {
        next.start_binding = None;
        next.end_binding = None;
    }
    next
}

/// Which way a handle moves its edges in the item's own axes: `-1` left/top, `1` right/bottom.
fn handle_axes(handle: Handle) -> (f64, f64) {
    let horiz = match handle {
        Handle::TopLeft | Handle::Left | Handle::BottomLeft => -1.0,
        Handle::TopRight | Handle::Right | Handle::BottomRight => 1.0,
        Handle::Top | Handle::Bottom => 0.0,
    };
    let vert = match handle {
        Handle::TopLeft | Handle::Top | Handle::TopRight => -1.0,
        Handle::BottomLeft | Handle::Bottom | Handle::BottomRight => 1.0,
        Handle::Left | Handle::Right => 0.0,
    };
    (horiz, vert)
}

/// Largest note or text type scale `ref_editor` accepts.
const MAX_TEXT_SCALE: f64 = 1e6;

/// Scale every member using the same anchored change to the group's frame (at unit camera zoom).
#[cfg(test)]
pub(crate) fn resize_group(
    frame: &Node,
    members: &[Node],
    handle: Handle,
    from: [f64; 2],
    to: [f64; 2],
) -> Vec<Node> {
    resize_group_at_zoom(frame, members, handle, from, to, 1.)
}

fn group_scale_range(frame: &Node, members: &[Node], zoom: f64) -> [f64; 2] {
    let valid_zoom = zoom.is_finite() && zoom > 0.;
    let stored_k = |item: &Node| if item.keep_screen_size && valid_zoom { zoom } else { 1. };
    // Every member stays valid: sides at most [`MAX_SIDE`], table tracks within [`TRACKS`], type scale
    // at most [`MAX_TEXT_SCALE`], and no side shrinks below one unit (one already smaller stays).
    let mut range = [0., MAX_SIDE / frame.width.max(frame.height)];
    for item in members {
        let k = stored_k(item);
        range[1] = range[1].min(MAX_SIDE / (item.width.max(item.height) * k.max(1.)));
        let side = [item.width, item.height].into_iter().filter(|v| *v > 0.).fold(f64::INFINITY, f64::min);
        if side.is_finite() {
            let min_s = side.min(side * k);
            range[0] = range[0].max((1. / min_s).min(1.));
        }
        if matches!(item.kind, Kind::Text | Kind::Note) {
            let base = if item.text_scale == 0. { 1. } else { item.text_scale * k };
            range[1] = range[1].min(MAX_TEXT_SCALE / base);
        }
        if let Some(table) = &item.table {
            for [lo, hi] in [track_scales(&table.columns), track_scales(&table.heights)].into_iter().flatten() {
                range = [range[0].max(lo), range[1].min(hi)];
            }
        }
    }
    range
}

fn apply_group_scale(frame: &Node, members: &[Node], scale: f64, [rx, ry]: [f64; 2], zoom: f64) -> Vec<Node> {
    let valid_zoom = zoom.is_finite() && zoom > 0.;
    let stored_k = |item: &Node| if item.keep_screen_size && valid_zoom { zoom } else { 1. };
    members
        .iter()
        .map(|item| {
            let k = stored_k(item);
            let mut next = item.clone();
            next.x = rx + (item.x - frame.x) * scale;
            next.y = ry + (item.y - frame.y) * scale;
            next.width *= scale;
            next.height *= scale;
            next.stroke_width = (item.stroke_width * scale).min(4096. / k);
            if next.stroke_width * k > 4096. {
                next.stroke_width = f64::from_bits(next.stroke_width.to_bits() - 1);
            }
            next.corner_radius = next.corner_radius.map(|r| r * scale);
            if !matches!(item.kind, Kind::Text | Kind::Note | Kind::Swatch | Kind::Chip) {
                next.font_size = (item.font_size * scale).min(4096.);
            }
            scale_contents(&mut next, scale, scale, scale);
            if matches!(item.kind, Kind::Text | Kind::Note) && next.text_scale * k > MAX_TEXT_SCALE {
                next.text_scale = MAX_TEXT_SCALE / k;
                if next.text_scale * k > MAX_TEXT_SCALE {
                    next.text_scale = f64::from_bits(next.text_scale.to_bits() - 1);
                }
            }
            next
        })
        .collect()
}

/// Scale every member using the same anchored change to the group's frame at camera `zoom`.
///
/// "Keep size on screen" members enter `members` in on-screen world units (`text::on_screen`) and
/// are converted back to stored units by `text::from_screen(..., zoom)` before commit, so every
/// persisted limit (`MAX_SIDE`, `MAX_TEXT_SCALE`, `stroke_width`, minimum side) is derived from
/// their stored values (`* zoom`).
pub(crate) fn resize_group_at_zoom(
    frame: &Node,
    members: &[Node],
    handle: Handle,
    from: [f64; 2],
    to: [f64; 2],
    zoom: f64,
) -> Vec<Node> {
    if !(frame.width > 0. && frame.height > 0.) {
        return members.to_vec();
    }
    // A uniform scale keeps rotated members representable as rectangles without shear, so every
    // group handle (sides too) scales the whole group whatever its members' ratio locks say.
    let resized = resize_box(frame, handle, from, to, true);
    let range = group_scale_range(frame, members, zoom);
    let scale = resized.width / frame.width;
    if !scale.is_finite() || scale <= 0. || range[0] > range[1] {
        return members.to_vec();
    }
    let scale = clamp(scale, range);
    if scale == 1. {
        return members.to_vec();
    }
    let (horiz, vert) = handle_axes(handle);
    let anchor = anchored(frame, frame.width * scale, frame.height * scale, horiz, vert);
    apply_group_scale(frame, members, scale, anchor, zoom)
}

/// Scale every member uniformly by `factor` about the centre of `frame` at camera `zoom`.
pub(crate) fn scale_group_about_center(frame: &Node, members: &[Node], factor: f64, zoom: f64) -> Vec<Node> {
    if !(frame.width > 0. && frame.height > 0.) || !factor.is_finite() || factor <= 0. {
        return members.to_vec();
    }
    let range = group_scale_range(frame, members, zoom);
    if range[0] > range[1] {
        return members.to_vec();
    }
    let scale = clamp(factor, range);
    if scale == 1. {
        return members.to_vec();
    }
    let rx = frame.x + frame.width * (1. - scale) * 0.5;
    let ry = frame.y + frame.height * (1. - scale) * 0.5;
    apply_group_scale(frame, members, scale, [rx, ry], zoom)
}

/// Where a handle drag scales from, chosen by the modifiers held during the drag (PureRef 2.1):
/// plain = the opposite handle, `⌥` = the selection's centre, `⇧⌥` = each item's own centre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pivot {
    Handle,
    Center,
    EachCenter,
}

impl Pivot {
    pub(crate) fn from_mods(shift: bool, alt: bool) -> Self {
        match (alt, shift) {
            (false, _) => Self::Handle,
            (true, false) => Self::Center,
            (true, true) => Self::EachCenter,
        }
    }
}

/// The drag mirrored through `from`: scaling about the centre moves both sides by the pointer delta.
fn doubled(from: [f64; 2], to: [f64; 2]) -> [f64; 2] {
    [2. * to[0] - from[0], 2. * to[1] - from[1]]
}

/// Resize one item with `pivot`: about its centre for `⌥` / `⇧⌥` (`shift` still toggles the ratio lock).
pub(crate) fn resize_with_pivot(item: &Node, handle: Handle, from: [f64; 2], to: [f64; 2], shift: bool, pivot: Pivot) -> Node {
    resize_for_with_pivot(item, handle, from, to, shift, pivot, false, false)
}

/// Mode-aware resize with `pivot` (`canvas_first` note scale-vs-reflow + `⌥`/`⇧⌥` centre pivot).
pub(crate) fn resize_for_with_pivot(
    item: &Node,
    handle: Handle,
    from: [f64; 2],
    to: [f64; 2],
    shift: bool,
    pivot: Pivot,
    canvas_first: bool,
    editing_text: bool,
) -> Node {
    if pivot == Pivot::Handle {
        return resize_for(item, handle, from, to, shift, canvas_first, editing_text);
    }
    let mut next = resize_for(item, handle, from, doubled(from, to), shift, canvas_first, editing_text);
    let [cx, cy] = crate::transform::center(item);
    let [nx, ny] = crate::transform::center(&next);
    next.x += cx - nx;
    next.y += cy - ny;
    next
}

/// One member's drawn extent and the padding between it and the group background's edge.
///
/// `pad` is [`crate::group_fill::PAD`] times the number of non-ink nesting levels the member's bounds
/// are rolled through (see `group_fill::group_geometry`). A group background is the union of its
/// members' extents, each grown by its own `pad`, so the padding stays constant while the members scale.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GroupExtent {
    /// World `[x0, y0, x1, y1]` of the item as drawn (stroke, speech tail and page heading included).
    pub extent: [f64; 4],
    /// [`crate::group_fill::PAD`] times the nesting levels between this member and the background edge.
    pub pad: f64,
}

/// The drawn extents of `root`'s visible members, with one PAD per non-ink group they sit below.
///
/// An attached ink group (`attach::PREFIX`) rolls into its parent raw (`group_fill::group_geometry`),
/// so it adds no level.
pub(crate) fn group_extents<'a>(
    groups: &BTreeMap<String, ref_editor::Group>,
    root: &str,
    members: impl IntoIterator<Item = &'a Node>,
) -> Vec<GroupExtent> {
    let pad = crate::group_fill::PAD;
    members
        .into_iter()
        .filter_map(|item| {
            let chain = crate::doc::group_chain(groups, item.group.as_deref()?);
            let at = chain.iter().position(|id| *id == root).unwrap_or(chain.len());
            let levels = chain[..at].iter().filter(|id| !id.starts_with(crate::attach::PREFIX)).count();
            Some(GroupExtent { extent: crate::camera::item_extent(item), pad: pad * (levels + 1) as f64 })
        })
        .collect()
}

/// One background side's part in a side-handle drag: the anchored member edge and, per nesting pad,
/// the furthest and nearest member edges in a coordinate mirrored so the members grow outward.
struct AxisTerms {
    u0: f64,
    /// `(pad, furthest edge, nearest edge)` per distinct nesting level.
    levels: Vec<(f64, f64, f64)>,
    /// Background span along this axis right now.
    span: f64,
    /// `+1` for the right/bottom handle, `-1` for the left/top one.
    outward: f64,
}

impl AxisTerms {
    fn new(extents: &[GroupExtent], axis: usize, outward: f64, member_frame: &Node) -> Option<Self> {
        let anchored = match axis {
            0 if outward > 0. => member_frame.x,
            0 => member_frame.x + member_frame.width,
            1 if outward > 0. => member_frame.y,
            _ => member_frame.y + member_frame.height,
        };
        let u0 = outward * anchored;
        let mut levels: Vec<(f64, f64, f64)> = Vec::new();
        for item in extents {
            let e = item.extent;
            let (near, far) = match (axis, outward > 0.) {
                (0, true) => (e[0], e[2]),
                (0, false) => (-e[2], -e[0]),
                (_, true) => (e[1], e[3]),
                (_, false) => (-e[3], -e[1]),
            };
            match levels.iter_mut().find(|(pad, _, _)| *pad == item.pad) {
                Some((_, f, n)) => {
                    *f = f.max(far);
                    *n = n.min(near);
                }
                None => levels.push((item.pad, far, near)),
            }
        }
        if levels.is_empty() {
            return None;
        }
        let far = |(pad, edge, _): &(f64, f64, f64)| edge + pad;
        let near = |(pad, _, edge): &(f64, f64, f64)| edge - pad;
        let span = levels.iter().map(far).fold(f64::NEG_INFINITY, f64::max)
            - levels.iter().map(near).fold(f64::INFINITY, f64::min);
        Some(Self { u0, levels, span, outward })
    }

    /// The background edge at the anchor at `scale`, before the pinning translation.
    fn near(&self, scale: f64) -> f64 {
        self.levels
            .iter()
            .map(|(pad, _, edge)| self.u0 + (edge - self.u0) * scale - pad)
            .fold(f64::INFINITY, f64::min)
    }

    /// The scale that grows the background span by `outward * delta`.
    ///
    /// Every padded extent is affine in the scale, so the span is the max of
    /// `(far - near) * scale + pad + pad` over the level pairs: convex and increasing, and its value at
    /// scale 0 is `2 * pad` of the deepest level (the backgrounds of the collapsed members). A pair's
    /// own crossing is at or past the real scale (the span is at least that pair's line), so the
    /// smallest crossing is the scale where the span equals the wanted value exactly. Below the
    /// padding floor no scale exists: the background cannot shrink past its nested padding.
    fn solve(&self, delta: f64) -> Option<f64> {
        let want = self.span + self.outward * delta;
        let floor = 2. * self.levels.iter().map(|(pad, _, _)| *pad).fold(f64::NEG_INFINITY, f64::max);
        if want <= floor {
            return None;
        }
        let mut best = f64::INFINITY;
        for (outer, far, _) in &self.levels {
            for (inner, _, near) in &self.levels {
                let slope = far - near;
                if slope <= 1e-9 {
                    continue;
                }
                let scale = (want - outer - inner) / slope;
                if scale.is_finite() && scale > 0. && scale < best {
                    best = scale;
                }
            }
        }
        best.is_finite().then_some(best)
    }

    /// The world translation along this axis that keeps the anchored background edge where it was.
    fn shift(&self, scale: f64) -> f64 {
        self.outward * (self.near(1.) - self.near(scale))
    }
}

/// Resize a filled group from its background: a side handle solves the scale on the background's own
/// piecewise-linear extent (the members' drawn bounds plus one PAD per nesting level of the real group
/// tree), so the dragged edge lands on the pointer while the anchored edge keeps its padding; corner and
/// pivot drags keep the uniform projection of the members' frame (one pointer cannot pin two background
/// edges at once).
pub(crate) fn resize_filled_group_with_pivot(
    member_frame: &Node,
    members: &[Node],
    extents: &[GroupExtent],
    handle: Handle,
    from: [f64; 2],
    to: [f64; 2],
    zoom: f64,
    pivot: Pivot,
) -> Vec<Node> {
    if pivot != Pivot::Handle || !(member_frame.width > 0. && member_frame.height > 0.) || extents.is_empty() {
        return resize_group_with_pivot(member_frame, members, handle, from, to, zoom, pivot);
    }
    let (horiz, vert) = handle_axes(handle);
    let (axis, outward) = match (horiz, vert) {
        (_, 0.) => (0, horiz),
        (0., v) => (1, v),
        _ => return resize_group_with_pivot(member_frame, members, handle, from, to, zoom, pivot),
    };
    let Some(terms) = AxisTerms::new(extents, axis, outward, member_frame) else {
        return resize_group_with_pivot(member_frame, members, handle, from, to, zoom, pivot);
    };
    let Some(scale) = terms.solve(to[axis] - from[axis]) else {
        return resize_group_with_pivot(member_frame, members, handle, from, to, zoom, pivot);
    };
    let range = group_scale_range(member_frame, members, zoom);
    let scale = clamp(scale, range);
    if (scale - 1.).abs() < 1e-12 {
        return members.to_vec();
    }
    let shift = terms.shift(scale);
    let anchor = anchored(member_frame, member_frame.width * scale, member_frame.height * scale, horiz, vert);
    let anchor = if axis == 0 { [anchor[0] + shift, anchor[1]] } else { [anchor[0], anchor[1] + shift] };
    apply_group_scale(member_frame, members, scale, anchor, zoom)
}

/// Scale a group or multi-selection with `pivot`: the anchored handle rule, about the frame's
/// centre (`⌥`), or every member about its own centre by the same clamped factor (`⇧⌥`).
pub(crate) fn resize_group_with_pivot(
    frame: &Node,
    members: &[Node],
    handle: Handle,
    from: [f64; 2],
    to: [f64; 2],
    zoom: f64,
    pivot: Pivot,
) -> Vec<Node> {
    if pivot == Pivot::Handle {
        return resize_group_at_zoom(frame, members, handle, from, to, zoom);
    }
    if !(frame.width > 0. && frame.height > 0.) {
        return members.to_vec();
    }
    let factor = resize_box(frame, handle, from, doubled(from, to), true).width / frame.width;
    if pivot == Pivot::Center {
        return scale_group_about_center(frame, members, factor, zoom);
    }
    let range = group_scale_range(frame, members, zoom);
    if !factor.is_finite() || factor <= 0. || range[0] > range[1] {
        return members.to_vec();
    }
    let scale = clamp(factor, range);
    if scale == 1. {
        return members.to_vec();
    }
    members
        .iter()
        .map(|item| {
            let anchor = [item.x + item.width * (1. - scale) * 0.5, item.y + item.height * (1. - scale) * 0.5];
            apply_group_scale(item, std::slice::from_ref(item), scale, anchor, zoom).remove(0)
        })
        .collect()
}

/// Scale path points, table tracks (rows by `rows_sy`) and a note or text's type with its box.
fn scale_contents(next: &mut Node, sx: f64, sy: f64, rows_sy: f64) {
    for point in &mut next.points {
        point[0] *= sx;
        point[1] *= sy;
    }
    if let Some(table) = &mut next.table {
        for col in &mut table.columns {
            *col *= sx;
        }
        for row_h in &mut table.heights {
            *row_h *= rows_sy;
        }
    }
    if matches!(next.kind, Kind::Text | Kind::Note) {
        let base_scale = if next.text_scale == 0. { 1. } else { next.text_scale };
        next.text_scale = base_scale * sx;
        if let Some([bw, bh]) = next.text_box {
            next.text_box = Some([bw, bh * sy / sx]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{Tool, place};

    fn image_node(free_ratio: bool) -> Node {
        let mut node = place(Tool::Rectangle, [100., 50.], 1., 0).unwrap();
        node.id = "img1".into();
        node.kind = Kind::Image;
        node.x = 0.;
        node.y = 0.;
        node.width = 200.;
        node.height = 100.;
        node.free_ratio = free_ratio;
        node
    }

    #[test]
    fn resize_keeps_image_ratio() {
        let img = image_node(false);
        let kept = resize(&img, Handle::BottomRight, [200., 100.], [400., 140.], false);
        assert_eq!((kept.width, kept.height), (376., 188.));
        assert_eq!((kept.x, kept.y), (0., 0.));

        let shifted = resize(&img, Handle::BottomRight, [200., 100.], [400., 140.], true);
        assert_eq!((shifted.width, shifted.height), (400., 140.));

        let free = image_node(true);
        let free_resized = resize(&free, Handle::BottomRight, [200., 100.], [400., 140.], false);
        assert_eq!((free_resized.width, free_resized.height), (400., 140.));

        // Only media has a ratio lock: a sticker's corner is free and Shift keeps its ratio.
        let sticker = Node { kind: Kind::Sticker, ..free };
        let freed = resize(&sticker, Handle::BottomRight, [200., 100.], [400., 140.], false);
        assert_eq!((freed.width, freed.height), (400., 140.));
        let kept = resize(&sticker, Handle::BottomRight, [200., 100.], [400., 140.], true);
        assert_eq!((kept.width, kept.height), (376., 188.));
    }

    #[test]
    fn corners_are_free_on_unlocked_items_keep_ratio_on_locked_and_shift_inverts() {
        for kind in [Kind::Rectangle, Kind::Ellipse, Kind::Sticker, Kind::Path, Kind::Frame] {
            let item = kind_node(kind, false);
            let free = resize(&item, Handle::BottomRight, [200., 100.], [260., 120.], false);
            assert_eq!([free.width, free.height], [260., 120.], "{kind:?} free");
            let kept = resize(&item, Handle::BottomRight, [200., 100.], [260., 120.], true);
            assert_eq!(kept.width / kept.height, 2., "{kind:?} Shift keeps the ratio");
        }
        for kind in [Kind::Image, Kind::Gif, Kind::Video, Kind::Embed] {
            let item = kind_node(kind, false);
            let kept = resize(&item, Handle::TopLeft, [0., 0.], [-60., -20.], false);
            assert_eq!(kept.width / kept.height, 2., "{kind:?} locked keeps the ratio");
            assert_eq!([kept.x + kept.width, kept.y + kept.height], [200., 100.], "{kind:?} anchor");
            let free = resize(&item, Handle::TopLeft, [0., 0.], [-60., -20.], true);
            assert_eq!([free.width, free.height], [260., 120.], "{kind:?} Shift frees");
        }
    }

    #[test]
    fn a_shrinking_drag_stops_at_the_minimum_size_of_each_kind() {
        for kind in [Kind::Image, Kind::Rectangle, Kind::Sticker] {
            let item = kind_node(kind, true);
            let next = resize(&item, Handle::BottomRight, [200., 100.], [-900., -900.], false);
            assert_eq!([next.width, next.height], [MIN_SIDE, MIN_SIDE], "{kind:?}");
        }
        // An item already thinner than the minimum keeps its size on the axis not dragged.
        let line = Node { height: 2., ..kind_node(Kind::Path, false) };
        let next = resize(&line, Handle::Right, [200., 1.], [-900., 1.], false);
        assert_eq!([next.width, next.height], [MIN_SIDE, 2.]);
    }

    const SIDES: [(Handle, [f64; 2], [f64; 2]); 4] = [
        (Handle::Right, [200., 50.], [60., 0.]),
        (Handle::Left, [0., 50.], [-60., 0.]),
        (Handle::Bottom, [100., 100.], [0., 60.]),
        (Handle::Top, [100., 0.], [0., -60.]),
    ];

    fn kind_node(kind: Kind, free_ratio: bool) -> Node {
        Node { kind, ..image_node(free_ratio) }
    }

    #[test]
    fn side_handles_change_one_dimension_unless_the_ratio_is_locked() {
        let unlocked = [
            kind_node(Kind::Image, true),
            kind_node(Kind::Video, true),
            kind_node(Kind::Embed, true),
            kind_node(Kind::Rectangle, false),
            kind_node(Kind::Ellipse, false),
            kind_node(Kind::Sticker, false),
            kind_node(Kind::Path, false),
            kind_node(Kind::Frame, false),
            kind_node(Kind::Swatch, false),
            kind_node(Kind::Page, false),
            kind_node(Kind::Chip, false),
            kind_node(Kind::Table, false),
        ];
        let locked = [
            kind_node(Kind::Image, false),
            kind_node(Kind::Gif, false),
            kind_node(Kind::Video, false),
            kind_node(Kind::Embed, false),
        ];
        for (handle, from, [dx, dy]) in SIDES {
            let to = [from[0] + dx, from[1] + dy];
            let (x, w) = if handle == Handle::Left { (-60., 260.) } else { (0., 200. + dx) };
            let (y, h) = if handle == Handle::Top { (-60., 160.) } else { (0., 100. + dy) };
            for item in &unlocked {
                let next = resize(item, handle, from, to, false);
                assert_eq!([next.x, next.y, next.width, next.height], [x, y, w, h], "{:?} {handle:?}", item.kind);
            }
            for item in &locked {
                let next = resize(item, handle, from, to, false);
                // The dragged edge moves, the opposite edge stays and the other axis stays centred.
                let scale = if dx != 0. { w / 200. } else { h / 100. };
                let (lw, lh) = (200. * scale, 100. * scale);
                let lx = match handle { Handle::Left => 200. - lw, Handle::Right => 0., _ => 100. - lw / 2. };
                let ly = match handle { Handle::Top => 100. - lh, Handle::Bottom => 0., _ => 50. - lh / 2. };
                assert_eq!([next.x, next.y, next.width, next.height], [lx, ly, lw, lh], "{:?} {handle:?}", item.kind);
                let free = resize(item, handle, from, to, true);
                assert_eq!([free.width, free.height], [w, h], "Shift frees {:?} {handle:?}", item.kind);
            }
        }
    }

    #[test]
    fn locked_ratio_never_drops_a_side_below_the_minimum() {
        let img = Node { width: 400., height: 100., ..kind_node(Kind::Image, false) };
        // Dragging the left edge past the right one: 4:1 kept at its smallest size.
        let side = resize(&img, Handle::Left, [0., 50.], [900., 50.], false);
        assert_eq!([side.x, side.width, side.height], [384., 16., 4.]);
        let side = resize(&img, Handle::Bottom, [200., 100.], [200., -500.], false);
        assert_eq!([side.width, side.height], [16., 4.]);
        // Typing W = 1 and then W = 400 gives the 4:1 image back.
        let small = set_size(&img, Dim::Width(1.));
        assert_eq!([small.width, small.height], [16., 4.]);
        let back = set_size(&small, Dim::Width(400.));
        assert_eq!([back.width, back.height], [400., 100.]);
    }

    #[test]
    fn set_size_scales_contents_and_skips_connectors() {
        let mut path = Node { kind: Kind::Path, ..image_node(true) };
        path.points = vec![[0., 0.], [200., 100.]];
        let wide = set_size(&path, Dim::Width(400.));
        assert_eq!((wide.width, wide.height, wide.points.clone()), (400., 100., vec![[0., 0.], [400., 100.]]));
        let short = set_size(&path, Dim::Height(50.));
        assert_eq!(short.points, vec![[0., 0.], [200., 50.]]);

        let mut table = place(Tool::Table, [0., 0.], 1., 0).unwrap();
        let t = table.table.clone().expect("a placed table has tracks");
        let (cols, rows): (f64, f64) = (t.columns.iter().sum(), t.heights.iter().sum());
        (table.width, table.height) = (cols, rows);
        let next = set_size(&table, Dim::Width(cols * 2.));
        let nt = next.table.unwrap();
        assert_eq!(nt.columns, t.columns.iter().map(|c| c * 2.).collect::<Vec<_>>());
        assert_eq!(nt.heights, t.heights);

        let mut conn = Node { kind: Kind::Connector, ..image_node(true) };
        conn.points = vec![[0., 0.], [200., 0.]];
        assert_eq!(set_size(&conn, Dim::Width(400.)), conn);
    }

    /// The size rules `ref_editor::validate` applies to a committed item.
    fn assert_valid(n: &Node, case: &str) {
        assert!(n.width >= 1. && n.height >= 1. && n.width <= MAX_SIDE && n.height <= MAX_SIDE, "{case}: {} x {}", n.width, n.height);
        if let Some(t) = &n.table {
            let tracks: Vec<f64> = t.columns.iter().chain(&t.heights).copied().collect();
            assert!(tracks.iter().all(|x| (1. ..=1e6).contains(x)), "{case}: tracks {tracks:?}");
            let (cols, rows): (f64, f64) = (t.columns.iter().sum(), t.heights.iter().sum());
            assert!((cols - n.width).abs() < 1e-6, "{case}: columns {cols} fill the width {}", n.width);
            assert!(rows <= n.height + 1e-6, "{case}: rows {rows} fit the height {}", n.height);
        }
    }

    #[test]
    fn resizes_keep_every_size_valid_and_a_table_title_its_height() {
        let mut table = place(Tool::Table, [0., 0.], 1., 0).unwrap();
        (table.x, table.y) = (0., 0.);
        table.name.clear();
        let mut uneven = table.clone();
        uneven.table.as_mut().unwrap().columns = vec![16., 200., 200.];
        uneven.width = 416.;
        let rect = kind_node(Kind::Rectangle, false);
        let image = kind_node(Kind::Image, false);
        for item in [&table, &uneven, &rect, &image] {
            for v in [-5., 1., 2., 1e7, 1e9] {
                assert_valid(&set_size(item, Dim::Width(v)), &format!("{:?} W={v}", item.kind));
                assert_valid(&set_size(item, Dim::Height(v)), &format!("{:?} H={v}", item.kind));
            }
            let (w, h) = (item.width, item.height);
            for (handle, from, to) in [
                (Handle::Right, [w, h / 2.], [-1e3, h / 2.]),
                (Handle::Left, [0., h / 2.], [w + 1e3, h / 2.]),
                (Handle::Bottom, [w / 2., h], [w / 2., -1e3]),
                (Handle::BottomRight, [w, h], [-1e3, -1e3]),
                (Handle::BottomRight, [w, h], [1e10, 1e10]),
            ] {
                let next = resize(item, handle, from, to, false);
                assert_valid(&next, &format!("{:?} {handle:?} to {to:?}", item.kind));
                assert_valid(&resize(item, handle, from, to, true), &format!("{:?} {handle:?} Shift", item.kind));
                // A drag past the limit stops there with the opposite edge still in place.
                if handle == Handle::Left {
                    assert!((next.x + next.width - w).abs() < 1e-6, "{:?} right edge stays", item.kind);
                }
            }
            // A group holding the item stops at the smallest and largest valid scale too.
            let frame = Node { x: 0., y: 0., ..item.clone() };
            for to in [[-1e3, -1e3], [1e10, 1e10]] {
                let out = resize_group(&frame, std::slice::from_ref(item), Handle::BottomRight, [w, h], to);
                assert_valid(&out[0], &format!("{:?} group to {to:?}", item.kind));
                assert!(out[0].x.abs() < 1e-6 && out[0].y.abs() < 1e-6, "{:?} group keeps its top-left", item.kind);
            }
        }

        // A labelled table keeps its one-line title strip; only the rows take the height change.
        let mut titled = table.clone();
        titled.name = "Spec".into();
        titled.height += 32.;
        let rows = titled.height - 32.;
        for v in [3. * titled.height, 22., 1.] {
            let next = set_size(&titled, Dim::Height(v));
            assert_valid(&next, &format!("titled H={v}"));
            assert_eq!(crate::table_style::title_height(&next), 32., "H={v}");
            if v > 32. + 3. {
                let t = next.table.unwrap();
                assert!((t.heights.iter().sum::<f64>() - (v - 32.)).abs() < 1e-9, "H={v}: rows fill below the title");
            }
        }
        let tall = resize(&titled, Handle::Bottom, [270., titled.height], [270., titled.height + rows], false);
        assert_eq!((tall.height, crate::table_style::title_height(&tall)), (titled.height + rows, 32.));
    }

    fn wrapped_note(tool: Tool) -> Node {
        let mut item = place(tool, [100., 100.], 1., 0).unwrap();
        item.text = "Add your thoughts and a few more words to wrap".into();
        item.font_size = 36.;
        item.text_scale = 1.5;
        item.text_box = Some([200., 40.]);
        crate::text::fit(&mut item);
        item
    }

    #[test]
    fn narrow_text_drags_stop_at_two_glyphs_and_the_text_stays_inside_the_frame() {
        for tool in [Tool::Text, Tool::Note] {
            let item = wrapped_note(tool);
            let min = min_text_width(&item) * item.text_scale;
            for (handle, from, to) in [
                (Handle::Right, [item.width, 20.], [-900., 20.]),
                (Handle::BottomRight, [item.width, item.height], [-900., 10.]),
                (Handle::TopLeft, [0., 0.], [900., 900.]),
            ] {
                let next = resize(&item, handle, from, to, false);
                assert!(next.width >= min - 1e-6, "{tool:?} {handle:?}: {} < {min}", next.width);
                assert_eq!(next.text_scale, item.text_scale, "{tool:?} {handle:?} keeps the font size");
                let laid = crate::text::layout(&next);
                assert!(
                    laid.height * next.text_scale <= next.height + 0.5,
                    "{tool:?} {handle:?}: text {} overflows frame {}",
                    laid.height * next.text_scale,
                    next.height
                );
                let mut refit = next.clone();
                crate::text::fit(&mut refit);
                assert!((refit.height - next.height).abs() < 0.5, "{tool:?} {handle:?}: box is the measured size");
            }
        }
    }

    #[test]
    fn grid_snap_preserves_shift_wrap_box_and_two_glyph_minimum() {
        struct NullStore;
        impl crate::Store for NullStore {
            fn read(&self, _: &str) -> Option<Vec<u8>> { None }
            fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
        }
        let mut core = crate::Core::new(Box::new(NullStore), 1);
        core.dispatch(
            crate::Event::Set("snap".into(), crate::settings::Value::Bool(true)),
            &Default::default(),
        );
        core.dispatch(
            crate::Event::Set("gridSize".into(), crate::settings::Value::Int(24)),
            &Default::default(),
        );

        // 1. Shift-resized wrapped text keeps its wrap box (scales type instead of re-wrapping).
        let item = wrapped_note(Tool::Text);
        let to = [item.width + 120., item.height + 60.];
        let mut scaled = resize(&item, Handle::BottomRight, [item.width, item.height], to, true);
        let orig_box = item.text_box;
        let orig_scale = item.text_scale;
        assert!(!rewraps_text(&item, true));
        crate::modes::snap_nodes(&core, std::slice::from_mut(&mut scaled), true, rewraps_text(&item, true));
        assert_eq!(scaled.text_box, orig_box, "Shift + grid snap must keep the wrap box intact");
        assert!(scaled.text_scale > orig_scale, "Shift + grid snap scales text_scale instead");

        // 2. Free resize with 12-unit padding and 16-unit type reaches its 56-unit minimum and
        //    must not snap back down to 48 on a 24-unit grid.
        let mut narrow = place(Tool::Text, [100., 100.], 1., 0).unwrap();
        narrow.text = "abcdefghijkl".into();
        narrow.font_size = 16.;
        narrow.text_scale = 1.;
        narrow.text_box = Some([200., 40.]);
        narrow.text_format = Some(ref_editor::TextFormat {
            runs: vec![crate::text::base_run(&narrow)],
            paras: Vec::new(),
            padding: [12., 12.],
        });
        crate::text::fit(&mut narrow);
        let min = min_text_width(&narrow);
        assert_eq!(min, 56.);
        let mut shrunk = resize(&narrow, Handle::Right, [narrow.width, 20.], [-500., 20.], false);
        assert!((shrunk.width - 56.).abs() < 1e-6);
        crate::modes::snap_nodes(&core, std::slice::from_mut(&mut shrunk), true, rewraps_text(&narrow, false));
        assert!(shrunk.width >= min, "snapped width {} dropped below min {min}", shrunk.width);
        assert!(
            shrunk.text_box.unwrap()[0] >= min,
            "snapped text_box {} dropped below min {min}",
            shrunk.text_box.unwrap()[0]
        );
        assert!((shrunk.width % 24.).abs() < 1e-6, "snapped width {} stays on the 24-unit grid", shrunk.width);
    }

    #[test]
    fn small_boxes_keep_their_corner_handles_drop_crowded_sides_and_hide_tiny_corners() {
        let mut item = kind_node(Kind::Rectangle, false);
        let handles = |item: &Node, zoom| -> Vec<Handle> {
            crate::select::resize_handles(item, zoom).into_iter().map(|(h, _)| h).collect()
        };
        assert_eq!(handles(&item, 1.).len(), 8);
        // 200 x 100 at zoom 0.1 is 20 x 10 on screen: corners only.
        assert_eq!(handles(&item, 0.1).len(), 4);
        // A narrow tall box keeps the left and right handles of its long axis.
        item.width = 20.;
        item.height = 200.;
        let tall = handles(&item, 1.);
        assert!(tall.contains(&Handle::Left) && tall.contains(&Handle::Right) && !tall.contains(&Handle::Top));
        assert_eq!(tall.len(), 6);

        // A 4x4 px rectangle suppresses overlapping corner handles in both hit-testing and overlay
        // drawing so dragging its centre moves it instead of resizing it.
        let mut tiny = kind_node(Kind::Rectangle, false);
        tiny.x = 100.;
        tiny.y = 100.;
        tiny.width = 4.;
        tiny.height = 4.;
        let cam = crate::camera::Camera::default();
        assert!(handles(&tiny, 1.).is_empty());
        assert!(crate::select::overlay(&tiny, &cam, None).handles.is_empty());
        assert_eq!(
            crate::select::handle_at_with(&tiny, &cam, [102., 102.], crate::select::handle_metrics(false)),
            None,
            "dragging the centre of a 4x4 rectangle must not hit a corner handle",
        );

        // Thin open paths keep their separate two end-handle rule even when tiny in thickness.
        let mut path = kind_node(Kind::Path, false);
        path.x = 100.;
        path.y = 100.;
        path.width = 10.;
        path.height = 2.;
        path.stroke_width = 2.;
        path.points = vec![[0., 1.], [10., 1.]];
        assert_eq!(handles(&path, 1.), vec![Handle::Left, Handle::Right]);
    }

    /// World position of a point given in the item's own (unrotated, top-left based) axes.
    fn world(n: &Node, [lx, ly]: [f64; 2]) -> [f64; 2] {
        let (sa, ca) = n.rotation.to_radians().sin_cos();
        let (dx, dy) = (lx - n.width / 2., ly - n.height / 2.);
        [n.x + n.width / 2. + dx * ca - dy * sa, n.y + n.height / 2. + dx * sa + dy * ca]
    }

    #[test]
    fn rotated_and_flipped_side_resizes_keep_the_opposite_edge() {
        let mut note = wrapped_note(Tool::Note);
        note.rotation = 90.;
        let mut flipped = kind_node(Kind::Image, true);
        (flipped.rotation, flipped.flip_x, flipped.crop) = (30., true, Some([0.1, 0., 0.9, 1.]));
        type Anchor = fn(&Node) -> [f64; 2];
        let top_left: Anchor = |_| [0., 0.];
        let top_right: Anchor = |n| [n.width, 0.];
        let left_mid: Anchor = |n| [0., n.height / 2.];
        let bottom_mid: Anchor = |n| [n.width / 2., n.height];
        let (w, h) = (note.width, note.height);
        // (item, handle, drag from and to in the item's own axes, the point that must stay put)
        let rect = Node { rotation: 90., ..kind_node(Kind::Rectangle, false) };
        let cases: [(&Node, Handle, [f64; 2], [f64; 2], Anchor); 5] = [
            (&rect, Handle::Right, [200., 50.], [260., 50.], left_mid),
            (&note, Handle::Right, [w, h / 2.], [w + 60., h / 2.], top_left),
            (&note, Handle::Left, [0., h / 2.], [60., h / 2.], top_right),
            (&flipped, Handle::Right, [200., 50.], [260., 50.], left_mid),
            (&flipped, Handle::Top, [100., 0.], [100., -60.], bottom_mid),
        ];
        for (item, handle, from, to, fixed) in cases {
            let next = resize(item, handle, world(item, from), world(item, to), false);
            assert_eq!((next.flip_x, next.crop, next.rotation), (item.flip_x, item.crop, item.rotation));
            assert!(next.width != item.width || next.height != item.height, "{:?} {handle:?} resized", item.kind);
            let ([ax, ay], [bx, by]) = (world(item, fixed(item)), world(&next, fixed(&next)));
            assert!((ax - bx).abs() < 1e-6 && (ay - by).abs() < 1e-6, "{:?} {handle:?}: {ax},{ay} -> {bx},{by}", item.kind);
        }
        // The properties W and H fields keep a rotated item's own top-left corner, locked or not.
        let image = Node { rotation: 90., ..kind_node(Kind::Image, false) };
        for item in [&note, &rect, &image, &flipped] {
            for dim in [Dim::Width(item.width + 60.), Dim::Height(item.height + 40.)] {
                let typed = set_size(item, dim);
                assert!(typed.width != item.width || typed.height != item.height, "{:?} {dim:?} resized", item.kind);
                let ([ax, ay], [bx, by]) = (world(item, [0., 0.]), world(&typed, [0., 0.]));
                assert!((ax - bx).abs() < 1e-6 && (ay - by).abs() < 1e-6, "{:?} {dim:?}: {ax},{ay} -> {bx},{by}", item.kind);
            }
        }
    }

    #[test]
    fn rewrap_edge_cases_keep_the_box_measurable() {
        // A legacy zero text scale lays out at scale 1 instead of collapsing the box.
        let mut legacy = wrapped_note(Tool::Note);
        legacy.text_scale = 0.;
        let next = resize(&legacy, Handle::Right, [legacy.width, 10.], [legacy.width + 50., 10.], false);
        assert_eq!(next.text_scale, 1.);
        assert!(next.height >= 1. && next.width == legacy.width + 50.);

        // Squeezed to nothing, a note stays wide enough for its padding and `fit` keeps that width.
        let note = wrapped_note(Tool::Note);
        let right = note.x + note.width;
        let tiny = resize(&note, Handle::Left, [note.x, 10.], [right + 500., 10.], false);
        let pad = crate::text::padding(&note)[0];
        assert_eq!(tiny.text_box.unwrap()[0], 2. * pad + 2. * note.font_size);
        assert!((tiny.x + tiny.width - right).abs() < 1e-9, "right edge stays");
        let mut refit = tiny.clone();
        crate::text::fit(&mut refit);
        assert!((refit.width - tiny.width).abs() < 1e-9 && refit.height == tiny.height);

        // Auto-width text stays auto width on a vertical drag and becomes a wrap box on a side drag.
        let mut auto = place(Tool::Text, [100., 100.], 1., 0).unwrap();
        auto.text = "One line of pasted text".into();
        auto.text_box = None;
        auto.text_scale = 3.;
        crate::text::fit(&mut auto);
        let tall = resize(&auto, Handle::Bottom, [auto.x, auto.y + auto.height], [auto.x, auto.y + auto.height + 10.], false);
        assert_eq!((tall.text_box, tall.width, tall.height), (None, auto.width, auto.height));
        let wide = resize(&auto, Handle::Right, [auto.x + auto.width, auto.y], [auto.x + auto.width + 30., auto.y], false);
        assert_eq!(wide.text_box, Some([(auto.width + 30.) / 3., 0.]));
    }

    #[test]
    fn side_handles_rewrap_note_and_text_at_the_same_font_size() {
        for tool in [Tool::Note, Tool::Text] {
            let item = wrapped_note(tool);
            let (w0, h0) = (item.width, item.height);
            let right = [item.x + w0, item.y + h0 / 2.];

            let wide = resize(&item, Handle::Right, right, [right[0] + 300., right[1]], false);
            assert_eq!((wide.font_size, wide.text_scale), (36., 1.5), "{tool:?} keeps its font");
            assert_eq!((wide.x, wide.y, wide.width), (item.x, item.y, w0 + 300.));
            assert_eq!(wide.text_box.unwrap()[0], (w0 + 300.) / 1.5);
            assert!(wide.height < h0, "{tool:?} wider text takes fewer lines");

            let narrow = resize(&item, Handle::Left, [item.x, right[1]], [item.x + 120., right[1]], false);
            assert_eq!(narrow.text_scale, 1.5);
            assert_eq!((narrow.x + narrow.width, narrow.y), (item.x + w0, item.y), "right and top edges stay");
            assert!(narrow.height > h0, "{tool:?} narrower text wraps onto more lines");

            let bottom = [item.x + w0 / 2., item.y + h0];
            let tall = resize(&item, Handle::Bottom, bottom, [bottom[0], bottom[1] + 200.], false);
            assert_eq!((tall.width, tall.height, tall.y, tall.text_scale), (w0, h0 + 200., item.y, 1.5));
            let short = resize(&item, Handle::Bottom, bottom, [bottom[0], item.y + 1.], false);
            assert_eq!(short.height, h0, "{tool:?} never shrinks below its text");

            // A corner re-wraps too (never shrinking below its text); only Shift scales the text with its box.
            let to = [item.x + 2. * w0, item.y + 2. * h0];
            let corner = resize(&item, Handle::BottomRight, [item.x + w0, item.y + h0], to, false);
            assert_eq!(corner.text_scale, 1.5);
            assert_eq!((corner.x, corner.y, corner.width), (item.x, item.y, 2. * w0));
            assert!(corner.height >= crate::text::layout(&corner).height * corner.text_scale - 0.5);
            let scaled = resize(&item, Handle::BottomRight, [item.x + w0, item.y + h0], to, true);
            assert!((scaled.text_scale - 3.).abs() < 1e-9);
        }
    }

    #[test]
    fn group_side_handle_scales_the_group_uniformly() {
        let frame = kind_node(Kind::Sticker, false);
        let member = Node { width: 80., height: 40., ..kind_node(Kind::Rectangle, false) };
        let out = resize_group(&frame, std::slice::from_ref(&member), Handle::Right, [200., 50.], [300., 50.]);
        assert_eq!([out[0].x, out[0].y, out[0].width, out[0].height], [0., -25., 120., 60.]);
    }

    #[test]
    fn group_scale_keeps_type_scale_valid_and_every_member_at_least_one_unit() {
        // Shrinking a 4000 box to 4 stops where its 10 x 10 member is 1 x 1.
        let frame = Node { x: 0., y: 0., width: 4000., height: 4000., ..kind_node(Kind::Sticker, false) };
        let small = Node { id: "s".into(), x: 0., y: 0., width: 10., height: 10., ..kind_node(Kind::Rectangle, false) };
        let big = Node { id: "b".into(), x: 0., y: 0., width: 4000., height: 4000., ..kind_node(Kind::Rectangle, false) };
        let out = resize_group(&frame, &[small, big], Handle::BottomRight, [4000., 4000.], [4., 4.]);
        assert!((out[0].width - 1.).abs() < 1e-9 && (out[1].width - 400.).abs() < 1e-9, "{} {}", out[0].width, out[1].width);
        // Growing a note whose type is already enlarged stops at the largest valid type scale.
        let frame = Node { x: 0., y: 0., width: 100., height: 100., ..kind_node(Kind::Sticker, false) };
        let note = Node { x: 0., y: 0., width: 100., height: 100., text_scale: 5e5, ..kind_node(Kind::Note, false) };
        let out = resize_group(&frame, std::slice::from_ref(&note), Handle::BottomRight, [100., 100.], [1000., 1000.]);
        assert_eq!((out[0].text_scale, out[0].width), (MAX_TEXT_SCALE, 200.));
    }

    #[test]
    fn group_side_handles_keep_aspect_opposite_edge_and_centre_for_every_member() {
        let frame = Node { x: 0., y: 0., width: 200., height: 100., ..kind_node(Kind::Sticker, false) };
        let members = [
            Node { x: 0., y: 0., width: 80., height: 40., ..kind_node(Kind::Image, false) },
            Node { id: "n".into(), x: 120., y: 30., width: 80., height: 70., ..kind_node(Kind::Note, false) },
            Node { id: "r".into(), x: 40., y: 60., width: 30., height: 40., ..kind_node(Kind::Rectangle, true) },
        ];
        for (handle, from, to, scale, [fx, fy, fw, fh]) in [
            (Handle::Right, [200., 50.], [300., 50.], 1.5, [0., -25., 300., 150.]),
            (Handle::Left, [0., 50.], [100., 50.], 0.5, [100., 25., 100., 50.]),
            (Handle::Bottom, [100., 100.], [100., 200.], 2., [-100., 0., 400., 200.]),
            (Handle::Top, [100., 0.], [100., 50.], 0.5, [50., 50., 100., 50.]),
        ] {
            let out = resize_group(&frame, &members, handle, from, to);
            for (old, new) in members.iter().zip(&out) {
                let want = [
                    fx + old.x * scale,
                    fy + old.y * scale,
                    old.width * scale,
                    old.height * scale,
                ];
                for (a, b) in [new.x, new.y, new.width, new.height].into_iter().zip(want) {
                    assert!((a - b).abs() < 1e-9, "{handle:?} {}: {a} != {b}", old.id);
                }
                assert!((new.width / new.height - old.width / old.height).abs() < 1e-9);
            }
            // The scaled union is the expected box: opposite edge fixed, other axis centred.
            let union = [fx, fy, fx + fw, fy + fh];
            let left = out.iter().map(|n| n.x).fold(f64::INFINITY, f64::min);
            let top = out.iter().map(|n| n.y).fold(f64::INFINITY, f64::min);
            assert!((left - union[0]).abs() < 1e-9 && (top - union[1]).abs() < 1e-9, "{handle:?} origin");
        }
    }

    #[test]
    fn alt_scales_about_the_centre_and_shift_alt_scales_each_item_about_its_own() {
        // One item, ⌥: the opposite corner mirrors the drag, so the centre stays put.
        let img = image_node(true);
        let next = resize_with_pivot(&img, Handle::BottomRight, [200., 100.], [250., 120.], false, Pivot::Center);
        assert_eq!((next.width, next.height, next.x, next.y), (300., 140., -50., -20.));
        assert_eq!(Pivot::from_mods(true, false), Pivot::Handle);
        assert_eq!(Pivot::from_mods(false, true), Pivot::Center);
        assert_eq!(Pivot::from_mods(true, true), Pivot::EachCenter);

        // Two items side by side, frame 0..400 × 0..100; drag the right side 50 (mirrored: 100) → ×1.25.
        let a = Node { id: "a".into(), ..image_node(true) };
        let b = Node { id: "b".into(), x: 200., ..image_node(true) };
        let members = [a.clone(), b.clone()];
        let frame = Node { width: 400., ..image_node(true) };
        let center = resize_group_with_pivot(&frame, &members, Handle::Right, [400., 50.], [450., 50.], 1., Pivot::Center);
        assert_eq!((center[0].x, center[1].x, center[1].width), (-50., 200., 250.));
        let each = resize_group_with_pivot(&frame, &members, Handle::Right, [400., 50.], [450., 50.], 1., Pivot::EachCenter);
        for (orig, next) in members.iter().zip(&each) {
            assert_eq!(crate::transform::center(next), crate::transform::center(orig), "{}", orig.id);
            assert_eq!((next.width, next.height), (250., 125.));
        }
        let plain = resize_group_with_pivot(&frame, &members, Handle::Right, [400., 50.], [450., 50.], 1., Pivot::Handle);
        assert_eq!(plain, resize_group_at_zoom(&frame, &members, Handle::Right, [400., 50.], [450., 50.], 1.));
    }

    #[test]
    fn resize_group_ignores_degenerate_frame() {
        for (w, h) in [(0., 40.), (40., 0.), (0., 0.)] {
            let mut frame = image_node(false);
            frame.width = w;
            frame.height = h;
            let member = frame.clone();
            let out = resize_group(&frame, std::slice::from_ref(&member), Handle::BottomRight, [w, h], [w + 20., h + 20.]);
            assert_eq!(out, vec![member]);
            assert!(out[0].x.is_finite() && out[0].y.is_finite() && out[0].width.is_finite());
        }
    }

    #[test]
    fn locked_ratio_corner_resize_projects_signed_drag_and_keeps_anchor() {
        let frame = image_node(false);
        let a = Node { width: 80., height: 40., ..frame.clone() };
        let b = Node { id: "img2".into(), x: 120., y: 60., ..a.clone() };
        let members = [a, b];
        for (handle, from, hx, hy) in CORNERS {
            for (case, [dx, dy], [w, h]) in [
                ("horizontal inward", [-50., 0.], [160., 80.]),
                ("horizontal outward", [50., 0.], [240., 120.]),
                ("vertical inward", [0., -50.], [180., 90.]),
                ("vertical outward", [0., 50.], [220., 110.]),
                ("diagonal inward", [-80., -40.], [120., 60.]),
                ("past one anchor axis", [-250., 40.], [16., 8.]),
                ("past the anchor", [-250., -150.], [8., 4.]),
            ] {
                let to = [from[0] + hx * dx, from[1] + hy * dy];
                let x = if hx < 0. { 200. - w } else { 0. };
                let y = if hy < 0. { 100. - h } else { 0. };
                let next = resize(&frame, handle, from, to, false);
                let assert_box = |item: &Node, expected: [f64; 4]| {
                    for (actual, want) in [item.x, item.y, item.width, item.height].into_iter().zip(expected) {
                        assert!((actual - want).abs() < 1e-9, "{handle:?}, {case}: {actual} != {want}");
                    }
                };
                assert_box(&next, [x, y, w, h]);

                let output = resize_group(&frame, &members, handle, from, to);
                assert_box(&output[0], [x, y, w * 0.4, h * 0.4]);
                assert_box(&output[1], [x + w * 0.6, y + h * 0.6, w * 0.4, h * 0.4]);
            }
        }
    }

    const CORNERS: [(Handle, [f64; 2], f64, f64); 4] = [
        (Handle::BottomRight, [200., 100.], 1., 1.),
        (Handle::TopLeft, [0., 0.], -1., -1.),
        (Handle::TopRight, [200., 0.], 1., -1.),
        (Handle::BottomLeft, [0., 100.], -1., 1.),
    ];

    #[test]
    fn locked_ratio_corner_resize_moves_at_most_one_pixel_per_input_pixel() {
        let frame = image_node(false);
        for (handle, from, hx, hy) in CORNERS {
            for [dx, dy] in [[1., 0.], [0., 1.]] {
                // Cross the opposing-delta region and the minimum size in one sweep.
                let resize_at = |step: i32| {
                    let to = [
                        from[0] + hx * (20. + f64::from(step) * dx),
                        from[1] + hy * (20. + f64::from(step) * dy),
                    ];
                    resize(&frame, handle, from, to, false)
                };
                let mut prev = resize_at(-600);
                for step in -599..=30 {
                    let next = resize_at(step);
                    let jump = (next.width - prev.width).hypot(next.height - prev.height);
                    assert!(jump <= 1.0 + 1e-9, "{handle:?} along [{dx}, {dy}] jumped by {jump} at step {step}");
                    prev = next;
                }
            }
        }
    }

    #[test]
    fn canvas_first_text_scales_when_selected_and_reflows_when_editing() {
        let mut note = wrapped_note(Tool::Text);
        note.compact = false;
        let orig_ratio = note.width / note.height;

        // 1. canvas_first + selected (!editing): corner scales uniformly and grows text_scale.
        let scaled = resize_for(
            &note,
            Handle::BottomRight,
            [note.x + note.width, note.y + note.height],
            [note.x + note.width * 2., note.y + note.height * 2.],
            false,
            true,
            false,
        );
        assert!(!rewraps_text_for(&note, false, true, false));
        assert!((scaled.text_scale - note.text_scale * 2.).abs() < 1e-6);
        assert!((scaled.width / scaled.height - orig_ratio).abs() < 1e-6);
        assert_eq!(scaled.text_box, note.text_box);

        // 2. canvas_first + editing (caret active): side drag changes box width and reflows at same text_scale.
        assert!(rewraps_text_for(&note, false, true, true));
        let reflowed = resize_for(
            &note,
            Handle::Right,
            [note.x + note.width, note.y + note.height / 2.],
            [note.x + note.width + 180., note.y + note.height / 2.],
            false,
            true,
            true,
        );
        assert_eq!(reflowed.text_scale, note.text_scale);
        assert!(reflowed.width > note.width + 170.);
        assert!(reflowed.height < note.height);

        // 3. Web mode (!canvas_first): preserves reflow unless Shift scales.
        assert!(rewraps_text_for(&note, false, false, false));
        assert!(!rewraps_text_for(&note, true, false, false));

    }

    #[test]
    fn notes_reflow_at_the_same_size_and_anchor_in_both_shells() {
        for compact in [false, true] {
            let mut note = wrapped_note(Tool::Note);
            note.compact = compact;
            crate::text::fit(&mut note);
            for (canvas_first, editing_text) in [(false, false), (true, false), (true, true)] {
                assert!(rewraps_text_for(&note, false, canvas_first, editing_text));
                let start = [note.x + note.width, note.y + note.height / 2.];
                let wide = resize_for(
                    &note, Handle::Right, start, [start[0] + 180., start[1]], false, canvas_first, editing_text,
                );
                assert_eq!((wide.font_size, wide.text_scale, wide.compact), (note.font_size, note.text_scale, compact));
                assert_eq!((wide.x, wide.y, wide.width), (note.x, note.y, note.width + 180.));
                assert!(wide.height < note.height);
            }
        }
    }
}
