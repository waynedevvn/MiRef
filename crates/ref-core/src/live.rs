//! Ephemeral live-edit previews and drafts carried inside peer presence.
//!
//! Nothing here writes to the CRDT or undo history: the sender snapshots its
//! transient `Board::preview` layer plus non-preview drafts (`crop_outline`,
//! `shaped_marquee`) into a bounded versioned postcard payload, and receivers
//! apply the validated overlay visually while rendering the canvas.

use crate::Core;
use crate::gesture::PREVIEW_CREATE_ID;
use crate::select::Marquee;
use ref_editor::{CropShape, ImageAdjust, Kind, Node, TableStyle, TextRun};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Wire schema version byte prefixed to [`crate::net::Presence::live`].
pub const LIVE_PRESENCE_VERSION: u8 = 1;
/// Hard byte cap matching `ref_sync::MAX_LIVE_PRESENCE_BYTES`.
pub const MAX_LIVE_PRESENCE_BYTES: usize = 64 * 1024;
/// Maximum individual items carried in a single live preview before falling back to a union ghost box.
pub const MAX_PREVIEW_ITEMS: usize = 256;
/// Maximum deduplicated selection IDs retained from a peer's presence.
pub const MAX_PEER_SELECTION_IDS: usize = 256;
/// Maximum polyline/lasso points carried in a live draft or path patch.
pub const MAX_DRAFT_POINTS: usize = 256;
/// Drop an active remote preview/draft if no presence arrives from that peer for this long.
pub const PEER_PREVIEW_TIMEOUT_MS: u64 = 6_000;

/// Deduplicate, validate, and bound a peer selection ID list in place.
pub(crate) fn sanitize_selection(ids: &mut Vec<String>) {
    let mut seen: HashSet<String> = HashSet::with_capacity(ids.len().min(MAX_PEER_SELECTION_IDS));
    ids.retain(|id| {
        seen.len() < MAX_PEER_SELECTION_IDS && valid_id(id) && seen.insert(id.clone())
    });
}

const MAX_ID_LEN: usize = 128;
const MAX_COLOR_LEN: usize = 64;
const MAX_TABLE_TRACKS: usize = 128;
const MAX_TEXT_RUNS: usize = 64;
const MAX_COORD: f64 = 1e7;
const MAX_SIZE: f64 = 1e7;
const MAX_ROTATION: f64 = 1e6;

/// Complete ephemeral live state broadcast by one peer inside `Presence::live`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LivePresence {
    pub preview: Option<LivePreview>,
    pub draft: Option<LiveDraft>,
    /// Ink shape of a `LiveDraft::Stroke`. Not part of the postcard body: it travels in the
    /// append-only [`LiveTail`] after it, which builds before ink v1 ignore.
    #[serde(skip)]
    pub ink: Option<LiveInkTail>,
}

/// Bytes after the postcard body of a presence message. Append-only: add optional fields at the end.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveTail {
    pub ink: Option<LiveInkTail>,
}

/// Pressures (sampled at the draft's point indices) and outline parameters of a live ink stroke.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveInkTail {
    pub pressures: Vec<u8>,
    pub ink: ref_editor::Ink,
}

/// Preview overlay for existing committed items (`Board::preview`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LivePreview {
    /// Plain translation of 1..=`MAX_PREVIEW_ITEMS` committed items.
    /// `base_first` is the sender's committed `[x, y]` of `ids[0]` so receivers
    /// never double-apply `delta` if the committed `DocUpdate` lands first.
    Move {
        ids: Vec<String>,
        delta: [f64; 2],
        base_first: [f64; 2],
    },
    /// Per-item geometry / style patches (1..=`MAX_PREVIEW_ITEMS`).
    Items(Vec<LiveItemPatch>),
    /// Moved union bounding box `[x, y, w, h]` in world coordinates when > `MAX_PREVIEW_ITEMS` items change.
    GhostBox([f64; 4]),
}

/// Per-run colour/highlight override for text-range colour previews.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveRunStyle {
    pub len: u32,
    pub color: String,
    pub highlight: Option<String>,
}

/// Postcard-safe table style with fixed field order and no `skip_serializing_if`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTableStyle {
    pub header: String,
    pub band1: String,
    pub band2: String,
    pub footer: Option<String>,
    pub border: String,
    pub footer_row: bool,
}

impl From<&TableStyle> for LiveTableStyle {
    fn from(ts: &TableStyle) -> Self {
        Self {
            header: ts.header.clone(),
            band1: ts.band1.clone(),
            band2: ts.band2.clone(),
            footer: ts.footer.clone(),
            border: ts.border.clone(),
            footer_row: ts.footer_row,
        }
    }
}

impl From<&LiveTableStyle> for TableStyle {
    fn from(ts: &LiveTableStyle) -> Self {
        Self {
            header: ts.header.clone(),
            band1: ts.band1.clone(),
            band2: ts.band2.clone(),
            footer: ts.footer.clone(),
            border: ts.border.clone(),
            footer_row: ts.footer_row,
        }
    }
}

/// Sparse visual diff for one existing item in `Board::preview`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveItemPatch {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation: f64,
    pub opacity: Option<f32>,
    pub crop: Option<Option<[f64; 4]>>,
    pub crop_shape_rect: bool,
    pub fill: Option<String>,
    pub stroke: Option<String>,
    pub stroke_width: Option<f64>,
    pub text_color: Option<Option<String>>,
    pub corner_radius: Option<Option<f64>>,
    pub shape_ratio: Option<Option<f64>>,
    pub tail: Option<Option<[f64; 2]>>,
    pub adjust: Option<Option<ImageAdjust>>,
    pub table_tracks: Option<(Vec<f64>, Vec<f64>)>,
    pub table_style: Option<Option<LiveTableStyle>>,
    pub points: Option<Vec<[f64; 2]>>,
    pub bindings: Option<(Option<String>, Option<String>)>,
    pub text_scale: Option<f64>,
    pub font_size: Option<f64>,
    pub text_box: Option<Option<[f64; 2]>>,
    pub run_styles: Option<Vec<LiveRunStyle>>,
}

/// Ephemeral marquee/crop outline in world coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LiveMarquee {
    Rect([f64; 4]),
    Ellipse { center: [f64; 2], radii: [f64; 2], rotation: f64 },
    Lasso(Vec<[f64; 2]>),
}

impl From<&LiveMarquee> for Marquee {
    fn from(m: &LiveMarquee) -> Self {
        match m {
            LiveMarquee::Rect(r) => Marquee::Rect(*r),
            LiveMarquee::Ellipse { center, radii, rotation } => {
                Marquee::Ellipse { center: *center, radii: *radii, rotation: *rotation }
            }
            LiveMarquee::Lasso(pts) => Marquee::Lasso(pts.clone()),
        }
    }
}

/// Non-committed ephemeral draft shown in the peer's colour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LiveDraft {
    /// Freehand pen / highlighter / sketch / shape-line stroke in progress (world coords).
    Stroke {
        points: Vec<[f64; 2]>,
        width: f32,
        highlighter: bool,
    },
    /// New connector being dragged from a source item (world coords).
    Connector {
        from: [f64; 2],
        to: [f64; 2],
    },
    /// Crop region draft while drawing a new crop shape (world coords).
    Crop(LiveMarquee),
    /// Shaped marquee (ellipse or lasso) in progress (world coords).
    Marquee(LiveMarquee),
}

/// Resolved per-item remote preview stored in a session's lookup map.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ResolvedItemPreview {
    Move {
        first_id: String,
        base_first: [f64; 2],
        delta: [f64; 2],
    },
    Patch(LiveItemPatch),
}

/// Encode a `LivePresence` with the version byte prefix, enforcing [`MAX_LIVE_PRESENCE_BYTES`].
/// An ink tail goes after the body only when the draft is a stroke and the whole message fits.
pub fn encode(live: &LivePresence) -> Vec<u8> {
    if live.preview.is_none() && live.draft.is_none() {
        return Vec::new();
    }
    let mut out = encode_body(live);
    if out.is_empty() {
        return out;
    }
    if let Some(ink) = &live.ink
        && matches!(&live.draft, Some(LiveDraft::Stroke { points, highlighter: false, .. }) if points.len() == ink.pressures.len())
        && let Ok(tail) = postcard::to_stdvec(&LiveTail { ink: Some(ink.clone()) })
        && out.len() + tail.len() <= MAX_LIVE_PRESENCE_BYTES
    {
        out.extend_from_slice(&tail);
    }
    out
}

fn encode_body(live: &LivePresence) -> Vec<u8> {
    let with_version = |body: Vec<u8>| {
        let mut out = Vec::with_capacity(1 + body.len());
        out.push(LIVE_PRESENCE_VERSION);
        out.extend_from_slice(&body);
        out
    };
    let Ok(body) = postcard::to_stdvec(live) else {
        return Vec::new();
    };
    if 1 + body.len() <= MAX_LIVE_PRESENCE_BYTES {
        return with_version(body);
    }
    // Oversized item patch list: fall back to a compact ghost box if possible.
    if let Some(LivePreview::Items(patches)) = &live.preview
        && let Some(rect) = patches_union_rect(patches)
    {
        let fallback = LivePresence {
            preview: Some(LivePreview::GhostBox(rect)),
            draft: live.draft.clone(),
            ink: None,
        };
        if let Ok(fb_body) = postcard::to_stdvec(&fallback)
            && 1 + fb_body.len() <= MAX_LIVE_PRESENCE_BYTES
        {
            return with_version(fb_body);
        }
    }
    Vec::new()
}

/// Decode and strictly validate untrusted `Presence::live` bytes. A tail that does not parse or
/// validate is dropped; it never invalidates the body.
pub fn decode(bytes: &[u8]) -> Option<LivePresence> {
    if bytes.is_empty() || bytes.len() > MAX_LIVE_PRESENCE_BYTES {
        return None;
    }
    if bytes[0] != LIVE_PRESENCE_VERSION {
        return None;
    }
    let (raw, rest): (LivePresence, &[u8]) = postcard::take_from_bytes(&bytes[1..]).ok()?;
    let mut live = validate(raw)?;
    if !rest.is_empty()
        && let Ok(tail) = postcard::from_bytes::<LiveTail>(rest)
    {
        live.ink = tail.ink.filter(|ink| valid_ink_tail(ink, live.draft.as_ref()));
    }
    Some(live)
}

fn valid_ink_tail(tail: &LiveInkTail, draft: Option<&LiveDraft>) -> bool {
    let Some(LiveDraft::Stroke { points, highlighter: false, .. }) = draft else { return false };
    let ink = &tail.ink;
    tail.pressures.len() == points.len()
        && (0.0..=1.0).contains(&ink.thinning)
        && (0.0..=1.0).contains(&ink.smoothing)
        && (0.0..=64.0).contains(&ink.taper_start)
        && (0.0..=64.0).contains(&ink.taper_end)
}

pub(crate) fn build_local(core: &Core) -> Option<LivePresence> {
    if core.waiting_for_access() || core.modes.slideshow.is_some() {
        return None;
    }
    let mut draft: Option<LiveDraft> = None;
    let mut preview: Option<LivePreview> = None;
    let mut ink_tail: Option<LiveInkTail> = None;

    if let Some(board) = core.board.as_ref()
        && board.has_preview()
    {
        let mut existing: Vec<(&Node, &Node)> = Vec::new();
        for node in board.preview_nodes() {
            if node.id == PREVIEW_CREATE_ID {
                draft = draft_from_create_node(node);
            } else if let Some(committed) = board.committed(&node.id)
                && !committed.locked
                && node != committed
            {
                existing.push((node, committed));
            }
        }
        if existing.len() > MAX_PREVIEW_ITEMS {
            let nodes: Vec<&Node> = existing.iter().map(|(n, _)| *n).collect();
            if let Some([x0, y0, x1, y1]) = crate::camera::extent(&nodes) {
                preview = Some(LivePreview::GhostBox([x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)]));
            }
        } else if !existing.is_empty() {
            preview = Some(build_preview(&existing));
        }
    }

    if draft.is_none() {
        if let Some(ink) = core.live_ink() {
            draft = stroke_draft(ink.points, [0.0, 0.0], ink.width, false);
            let pressures: Vec<u8> = draft_indices(ink.points.len()).map(|i| ink.pressures[i]).collect();
            if matches!(&draft, Some(LiveDraft::Stroke { points, .. }) if points.len() == pressures.len()) {
                ink_tail = Some(LiveInkTail { pressures, ink: ink.ink });
            }
        } else if let Some(outline) = core.crop_outline() {
            draft = marquee_to_live(outline).map(LiveDraft::Crop);
        } else if let Some(marquee) = core.shaped_marquee()
            && !matches!(marquee, Marquee::Rect(_))
        {
            draft = marquee_to_live(marquee).map(LiveDraft::Marquee);
        }
    }

    if preview.is_none() && draft.is_none() {
        None
    } else {
        Some(LivePresence { preview, draft, ink: ink_tail })
    }
}

fn draft_from_create_node(node: &Node) -> Option<LiveDraft> {
    if node.points.len() < 2 {
        return None;
    }
    if node.kind == Kind::Connector {
        let first = node.points.first()?;
        let last = node.points.last()?;
        let from = [node.x + first[0], node.y + first[1]];
        let to = [node.x + last[0], node.y + last[1]];
        if !finite_pt(from) || !finite_pt(to) {
            return None;
        }
        return Some(LiveDraft::Connector { from, to });
    }
    stroke_draft(&node.points, [node.x, node.y], node.stroke_width, node.highlighter)
}

/// Indices of the at most [`MAX_DRAFT_POINTS`] points a stroke draft samples.
fn draft_indices(len: usize) -> impl Iterator<Item = usize> {
    let count = len.min(MAX_DRAFT_POINTS);
    (0..count).map(move |i| if len <= MAX_DRAFT_POINTS { i } else { (i * (len - 1)) / (MAX_DRAFT_POINTS - 1) })
}

fn stroke_draft(points: &[[f64; 2]], origin: [f64; 2], width: f64, highlighter: bool) -> Option<LiveDraft> {
    // Pick the downsampled indices directly, without copying the whole stroke.
    let world_pts: Vec<[f64; 2]> = draft_indices(points.len())
        .map(|i| [origin[0] + points[i][0], origin[1] + points[i][1]])
        .filter(|&p| finite_pt(p))
        .collect();
    if world_pts.len() < 2 {
        return None;
    }
    let width = if width.is_finite() && width > 0.0 {
        width.clamp(0.5, 4096.0) as f32
    } else {
        2.0
    };
    Some(LiveDraft::Stroke {
        points: world_pts,
        width,
        highlighter,
    })
}

fn marquee_to_live(m: &Marquee) -> Option<LiveMarquee> {
    match m {
        Marquee::Rect(r) if finite_rect(*r) && (r[2] > 0.0 || r[3] > 0.0) => Some(LiveMarquee::Rect(*r)),
        Marquee::Ellipse { center, radii, rotation }
            if finite_pt(*center)
                && finite_coord(radii[0])
                && finite_coord(radii[1])
                && radii[0] > 0.0
                && radii[1] > 0.0
                && rotation.is_finite()
                && rotation.abs() <= MAX_ROTATION =>
        {
            Some(LiveMarquee::Ellipse { center: *center, radii: *radii, rotation: *rotation })
        }
        Marquee::Lasso(pts) if pts.len() >= 2 => {
            let clean: Vec<[f64; 2]> = pts.iter().copied().filter(|&p| finite_pt(p)).collect();
            (clean.len() >= 2).then(|| LiveMarquee::Lasso(downsample_points(&clean, MAX_DRAFT_POINTS)))
        }
        _ => None,
    }
}

fn build_preview(existing: &[(&Node, &Node)]) -> LivePreview {
    if let Some(mv) = try_plain_move(existing) {
        return mv;
    }
    let patches: Vec<LiveItemPatch> = existing.iter().map(|(cur, base)| diff_patch(cur, base)).collect();
    LivePreview::Items(patches)
}

fn try_plain_move(existing: &[(&Node, &Node)]) -> Option<LivePreview> {
    let (first_cur, first_base) = existing.first()?;
    let dx = first_cur.x - first_base.x;
    let dy = first_cur.y - first_base.y;
    if !finite_coord(dx) || !finite_coord(dy) || !finite_pt([first_base.x, first_base.y]) {
        return None;
    }
    for (cur, base) in existing {
        if ((cur.x - base.x) - dx).abs() > 1e-6 || ((cur.y - base.y) - dy).abs() > 1e-6 {
            return None;
        }
        if !only_position_changed(cur, base) {
            return None;
        }
    }
    Some(LivePreview::Move {
        ids: existing.iter().map(|(cur, _)| cur.id.clone()).collect(),
        delta: [dx, dy],
        base_first: [first_base.x, first_base.y],
    })
}

fn only_position_changed(cur: &Node, base: &Node) -> bool {
    cur.width == base.width
        && cur.height == base.height
        && cur.rotation == base.rotation
        && cur.opacity == base.opacity
        && cur.crop == base.crop
        && cur.crop_shape == base.crop_shape
        && cur.crop_mask == base.crop_mask
        && cur.fill == base.fill
        && cur.stroke == base.stroke
        && cur.stroke_width == base.stroke_width
        && cur.text_color == base.text_color
        && cur.corner_radius == base.corner_radius
        && cur.shape_ratio == base.shape_ratio
        && cur.tail == base.tail
        && cur.adjust == base.adjust
        && cur.points == base.points
        && cur.start_binding == base.start_binding
        && cur.end_binding == base.end_binding
        && cur.text_scale == base.text_scale
        && cur.font_size == base.font_size
        && cur.text_box == base.text_box
        && cur.text_format == base.text_format
        && cur.table == base.table
        && cur.table_style == base.table_style
}

fn diff_patch(cur: &Node, base: &Node) -> LiveItemPatch {
    let table_tracks = match (&cur.table, &base.table) {
        (Some(ct), Some(bt)) if ct.columns != bt.columns || ct.heights != bt.heights => {
            Some((ct.columns.clone(), ct.heights.clone()))
        }
        _ => None,
    };
    let points = (cur.points != base.points)
        .then(|| downsample_points(&cur.points, MAX_DRAFT_POINTS));
    let bindings = (cur.start_binding != base.start_binding || cur.end_binding != base.end_binding)
        .then(|| (cur.start_binding.clone(), cur.end_binding.clone()));
    let run_styles = (cur.text_format != base.text_format).then(|| {
        cur.text_format
            .as_ref()
            .map(|fmt| {
                fmt.runs
                    .iter()
                    .take(MAX_TEXT_RUNS)
                    .map(|r| LiveRunStyle { len: r.len, color: r.color.clone(), highlight: r.highlight.clone() })
                    .collect()
            })
            .unwrap_or_default()
    });
    let crop_shape_rect = cur.crop_shape == CropShape::Rect
        && (cur.crop_shape != base.crop_shape || (base.crop_mask.is_some() && cur.crop_mask.is_none()));
    LiveItemPatch {
        id: cur.id.clone(),
        x: cur.x,
        y: cur.y,
        width: cur.width,
        height: cur.height,
        rotation: cur.rotation,
        opacity: (cur.opacity != base.opacity).then_some(cur.opacity.clamp(0.0, 1.0) as f32),
        crop: (cur.crop != base.crop).then_some(cur.crop),
        crop_shape_rect,
        fill: (cur.fill != base.fill).then(|| cur.fill.clone()),
        stroke: (cur.stroke != base.stroke).then(|| cur.stroke.clone()),
        stroke_width: (cur.stroke_width != base.stroke_width).then_some(cur.stroke_width),
        text_color: (cur.text_color != base.text_color).then(|| cur.text_color.clone()),
        corner_radius: (cur.corner_radius != base.corner_radius).then_some(cur.corner_radius),
        shape_ratio: (cur.shape_ratio != base.shape_ratio).then_some(cur.shape_ratio),
        tail: (cur.tail != base.tail).then_some(cur.tail),
        adjust: (cur.adjust != base.adjust).then_some(cur.adjust),
        table_tracks,
        table_style: (cur.table_style != base.table_style)
            .then(|| cur.table_style.as_ref().map(LiveTableStyle::from)),
        points,
        bindings,
        text_scale: (cur.text_scale != base.text_scale).then_some(cur.text_scale),
        font_size: (cur.font_size != base.font_size).then_some(cur.font_size),
        text_box: (cur.text_box != base.text_box).then_some(cur.text_box),
        run_styles,
    }
}

/// Apply a validated remote preview patch onto a committed node without mutating lock/hidden/identity fields.
pub(crate) fn apply_resolved(
    base: &Node,
    patch: &ResolvedItemPreview,
    lookup_committed_pos: impl Fn(&str) -> Option<[f64; 2]>,
) -> Node {
    let mut next = base.clone();
    match patch {
        ResolvedItemPreview::Move { first_id, base_first, delta } => {
            let eff = if let Some([fx, fy]) = lookup_committed_pos(first_id) {
                let ex = (base_first[0] + delta[0]) - fx;
                let ey = (base_first[1] + delta[1]) - fy;
                if finite_coord(ex) && finite_coord(ey) { [ex, ey] } else { *delta }
            } else {
                *delta
            };
            if finite_coord(next.x + eff[0]) && finite_coord(next.y + eff[1]) {
                next.x += eff[0];
                next.y += eff[1];
            }
        }
        ResolvedItemPreview::Patch(p) => {
            next.x = p.x;
            next.y = p.y;
            next.width = p.width;
            next.height = p.height;
            next.rotation = p.rotation;
            if let Some(op) = p.opacity {
                next.opacity = f64::from(op.clamp(0.0, 1.0));
            }
            if let Some(crop) = p.crop {
                next.crop = crop;
            }
            if p.crop_shape_rect {
                next.crop_shape = CropShape::Rect;
                next.crop_mask = None;
            }
            if let Some(fill) = &p.fill {
                next.fill = fill.clone();
            }
            if let Some(stroke) = &p.stroke {
                next.stroke = stroke.clone();
            }
            if let Some(sw) = p.stroke_width {
                next.stroke_width = sw;
            }
            if let Some(tc) = &p.text_color {
                next.text_color = tc.clone();
            }
            if let Some(cr) = p.corner_radius {
                next.corner_radius = cr;
            }
            if let Some(sr) = p.shape_ratio {
                next.shape_ratio = sr;
            }
            if let Some(tail) = p.tail {
                next.tail = tail;
            }
            if let Some(adj) = p.adjust {
                next.adjust = adj.map(ImageAdjust::clamped);
            }
            if let Some((cols, heights)) = &p.table_tracks
                && let Some(table) = next.table.as_mut()
                && table.columns.len() == cols.len()
                && table.heights.len() == heights.len()
            {
                table.columns = cols.clone();
                table.heights = heights.clone();
            }
            if let Some(ts) = &p.table_style {
                next.table_style = ts.as_ref().map(TableStyle::from);
            }
            if let Some(pts) = &p.points {
                next.points = pts.clone();
            }
            if let Some((sb, eb)) = &p.bindings {
                next.start_binding = sb.clone();
                next.end_binding = eb.clone();
            }
            if let Some(ts) = p.text_scale {
                next.text_scale = ts;
            }
            if let Some(fs) = p.font_size {
                next.font_size = fs;
            }
            if let Some(tb) = p.text_box {
                next.text_box = tb;
            }
            if let Some(runs) = &p.run_styles {
                if runs.is_empty() {
                    next.text_format = None;
                } else {
                    let fmt = crate::edit::ensure_format(&mut next);
                    fmt.runs = overlay_run_styles(&fmt.runs, runs);
                }
            }
        }
    }
    next
}

/// Apply character-range color/highlight overrides onto `base` runs while preserving
/// every underlying run's font family, size, weight, bold, italic, underline and strike.
fn overlay_run_styles(base: &[TextRun], overrides: &[LiveRunStyle]) -> Vec<TextRun> {
    if base.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<TextRun> = Vec::with_capacity(base.len().max(overrides.len()));
    let mut b_idx = 0usize;
    let mut b_rem = base[0].len;
    let mut p_idx = 0usize;
    let mut p_rem = overrides.first().map_or(0, |r| r.len);
    while b_idx < base.len() {
        if b_rem == 0 {
            b_idx += 1;
            if b_idx < base.len() {
                b_rem = base[b_idx].len;
            }
            continue;
        }
        while p_idx < overrides.len() && p_rem == 0 {
            p_idx += 1;
            if p_idx < overrides.len() {
                p_rem = overrides[p_idx].len;
            }
        }
        if p_idx >= overrides.len() {
            let mut tail = base[b_idx].clone();
            tail.len = b_rem;
            out.push(tail);
            b_idx += 1;
            if b_idx < base.len() {
                b_rem = base[b_idx].len;
            }
            continue;
        }
        let take = b_rem.min(p_rem);
        let mut part = base[b_idx].clone();
        part.len = take;
        part.color = overrides[p_idx].color.clone();
        part.highlight = overrides[p_idx].highlight.clone();
        out.push(part);
        b_rem -= take;
        p_rem -= take;
    }
    crate::edit::merge_runs(out)
}

fn move_patch_from_node(node: &Node) -> LiveItemPatch {
    LiveItemPatch {
        id: node.id.clone(),
        x: node.x,
        y: node.y,
        width: node.width,
        height: node.height,
        rotation: node.rotation,
        opacity: None,
        crop: None,
        crop_shape_rect: false,
        fill: None,
        stroke: None,
        stroke_width: None,
        text_color: None,
        corner_radius: None,
        shape_ratio: None,
        tail: None,
        adjust: None,
        table_tracks: None,
        table_style: None,
        points: None,
        bindings: None,
        text_scale: None,
        font_size: None,
        text_box: None,
        run_styles: None,
    }
}

fn preview_to_patches(
    preview: &LivePreview,
    board: &crate::doc::Board,
    use_preview_layer: bool,
) -> Option<Vec<LiveItemPatch>> {
    match preview {
        LivePreview::Items(patches) => Some(patches.clone()),
        LivePreview::Move { ids, .. } => {
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                let Some(node) = (if use_preview_layer { board.get(id) } else { board.committed(id) }) else {
                    continue;
                };
                out.push(move_patch_from_node(node));
            }
            Some(out)
        }
        LivePreview::GhostBox(_) => None,
    }
}

fn preview_rect(preview: &LivePreview, board: &crate::doc::Board, use_preview_layer: bool) -> Option<[f64; 4]> {
    match preview {
        LivePreview::GhostBox(r) => Some(*r),
        other => preview_to_patches(other, board, use_preview_layer).and_then(|ps| patches_union_rect(&ps)),
    }
}

fn union_rect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let x0 = a[0].min(b[0]);
    let y0 = a[1].min(b[1]);
    let x1 = (a[0] + a[2]).max(b[0] + b[2]);
    let y1 = (a[1] + a[3]).max(b[1] + b[3]);
    [x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)]
}

/// Merge two local `LivePresence` values (`top` overrides `base` for overlapping items/drafts).
/// `base` is always committed in `board`; `top` reads `board.get` when `top_uses_preview` is true
/// (active drag/draft) or `board.committed` when false (newly committed gesture merged into `held_live`).
pub(crate) fn merge_live_presence(
    base: &LivePresence,
    top: &LivePresence,
    board: &crate::doc::Board,
    top_uses_preview: bool,
) -> LivePresence {
    let preview = match (&base.preview, &top.preview) {
        (None, None) => None,
        (Some(p), None) | (None, Some(p)) => Some(p.clone()),
        (Some(b), Some(t)) => match (preview_to_patches(b, board, false), preview_to_patches(t, board, top_uses_preview)) {
            (Some(mut merged), Some(top_patches)) => {
                for patch in top_patches {
                    if let Some(slot) = merged.iter_mut().find(|p| p.id == patch.id) {
                        *slot = patch;
                    } else {
                        merged.push(patch);
                    }
                }
                if merged.is_empty() {
                    None
                } else if merged.len() <= MAX_PREVIEW_ITEMS {
                    Some(LivePreview::Items(merged))
                } else {
                    patches_union_rect(&merged).map(LivePreview::GhostBox)
                }
            }
            _ => match (preview_rect(b, board, false), preview_rect(t, board, top_uses_preview)) {
                (Some(ra), Some(rb)) => Some(LivePreview::GhostBox(union_rect(ra, rb))),
                (Some(r), None) | (None, Some(r)) => Some(LivePreview::GhostBox(r)),
                (None, None) => None,
            },
        },
    };
    let (draft, ink) = match &top.draft {
        Some(draft) => (Some(draft.clone()), top.ink.clone()),
        None => (base.draft.clone(), base.ink.clone()),
    };
    LivePresence { preview, draft, ink }
}

/// Drop held commit previews whose committed board nodes were undone, deleted, or modified by an
/// unpreviewed local commit (e.g. Undo/Redo/Delete/Lock). Returns `true` if `held` changed.
pub(crate) fn prune_held_for_board(held: &mut Option<LivePresence>, board: &crate::doc::Board) -> bool {
    let Some(live) = held.as_mut() else { return false };
    let mut changed = false;
    if live.draft.take().is_some() {
        changed = true;
    }
    let clear_preview = match live.preview.as_mut() {
        Some(LivePreview::Move { ids, delta, base_first }) => {
            let orig_first = ids.first().cloned();
            let before = ids.len();
            ids.retain(|id| board.committed(id).is_some_and(|n| !n.locked));
            if ids.len() != before {
                changed = true;
            }
            if ids.is_empty() || orig_first.as_deref() != Some(ids[0].as_str()) {
                true
            } else {
                board.committed(&ids[0]).is_none_or(|first| {
                    (first.x - (base_first[0] + delta[0])).abs() > 1e-2
                        || (first.y - (base_first[1] + delta[1])).abs() > 1e-2
                })
            }
        }
        Some(LivePreview::Items(patches)) => {
            let before = patches.len();
            patches.retain(|p| {
                board.committed(&p.id).is_some_and(|n| !n.locked && patch_matches_committed(n, p))
            });
            if patches.len() != before {
                changed = true;
            }
            patches.is_empty()
        }
        Some(LivePreview::GhostBox(_)) => true,
        None => false,
    };
    if clear_preview && live.preview.take().is_some() {
        changed = true;
    }
    if live.preview.is_none() && live.draft.is_none() {
        *held = None;
        changed = true;
    }
    changed
}

/// Remove preview entries that were committed, locked, or deleted by an imported document update,
/// leaving unrelated or still-in-flight previews intact (e.g. when a peer forwards another peer's edit).
pub(crate) fn prune_live_for_import(
    live: &mut LivePresence,
    board: &crate::doc::Board,
    changed: &HashSet<&str>,
    deleted: &HashSet<&str>,
) -> bool {
    let Some(preview) = live.preview.as_mut() else { return false };
    let mut modified = false;
    let clear_preview = match preview {
        LivePreview::Move { ids, delta, base_first } => {
            let orig_first = ids.first().cloned();
            let before = ids.len();
            ids.retain(|id| {
                !deleted.contains(id.as_str())
                    && board.committed(id).is_some_and(|n| !n.locked)
            });
            if ids.len() != before {
                modified = true;
            }
            if ids.is_empty() {
                true
            } else if orig_first.as_deref() != Some(ids[0].as_str()) {
                // Original anchor `ids[0]` was deleted or locked: rebase `base_first` on the first
                // surviving member so `apply_resolved` applies `delta` cleanly without teleporting.
                if let Some(survivor) = board.committed(&ids[0])
                    && finite_pt([survivor.x, survivor.y])
                {
                    *base_first = [survivor.x, survivor.y];
                    modified = true;
                    false
                } else {
                    true
                }
            } else if changed.contains(ids[0].as_str())
                && let Some(first) = board.committed(&ids[0])
                && (first.x - (base_first[0] + delta[0])).abs() <= 1e-2
                && (first.y - (base_first[1] + delta[1])).abs() <= 1e-2
            {
                if ids.iter().all(|id| changed.contains(id.as_str())) {
                    true
                } else {
                    // Only a subset (including the anchor) committed to the target: drop those
                    // members and rebase `base_first` onto the first remaining survivor.
                    ids.retain(|id| !changed.contains(id.as_str()));
                    modified = true;
                    if let Some(survivor) = ids.first().and_then(|id| board.committed(id))
                        && finite_pt([survivor.x, survivor.y])
                    {
                        *base_first = [survivor.x, survivor.y];
                        false
                    } else {
                        true
                    }
                }
            } else {
                false
            }
        }
        LivePreview::Items(patches) => {
            let before = patches.len();
            patches.retain(|p| {
                if deleted.contains(p.id.as_str()) {
                    return false;
                }
                let Some(committed) = board.committed(&p.id) else {
                    return false;
                };
                if committed.locked {
                    return false;
                }
                if changed.contains(p.id.as_str()) && patch_matches_committed(committed, p) {
                    return false;
                }
                true
            });
            if patches.len() != before {
                modified = true;
            }
            patches.is_empty()
        }
        LivePreview::GhostBox(_) => false,
    };
    if clear_preview {
        live.preview = None;
        modified = true;
    }
    modified
}

fn patch_matches_committed(n: &Node, p: &LiveItemPatch) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-2;
    if !near(n.x, p.x)
        || !near(n.y, p.y)
        || !near(n.width, p.width)
        || !near(n.height, p.height)
        || !near(n.rotation, p.rotation)
    {
        return false;
    }
    if let Some(op) = p.opacity
        && (n.opacity - f64::from(op)).abs() > 1e-2
    {
        return false;
    }
    if let Some(crop) = p.crop
        && n.crop != crop
    {
        return false;
    }
    if p.crop_shape_rect && (n.crop_shape != CropShape::Rect || n.crop_mask.is_some()) {
        return false;
    }
    if let Some(fill) = &p.fill
        && &n.fill != fill
    {
        return false;
    }
    if let Some(stroke) = &p.stroke
        && &n.stroke != stroke
    {
        return false;
    }
    if let Some(sw) = p.stroke_width
        && !near(n.stroke_width, sw)
    {
        return false;
    }
    if let Some(tc) = &p.text_color
        && &n.text_color != tc
    {
        return false;
    }
    if let Some(cr) = p.corner_radius
        && n.corner_radius != cr
    {
        return false;
    }
    if let Some(sr) = p.shape_ratio
        && n.shape_ratio != sr
    {
        return false;
    }
    if let Some(tail) = p.tail
        && n.tail != tail
    {
        return false;
    }
    if let Some(adj) = p.adjust
        && n.adjust != adj.map(ImageAdjust::clamped)
    {
        return false;
    }
    if let Some((cols, heights)) = &p.table_tracks {
        let Some(table) = n.table.as_ref() else { return false };
        if table.columns != *cols || table.heights != *heights {
            return false;
        }
    }
    if let Some(ts) = &p.table_style
        && n.table_style != ts.as_ref().map(TableStyle::from)
    {
        return false;
    }
    if let Some(pts) = &p.points
        && n.points != *pts
        && !(n.points.len() > MAX_DRAFT_POINTS && n.points.first() == pts.first() && n.points.last() == pts.last())
    {
        return false;
    }
    if let Some((sb, eb)) = &p.bindings
        && (&n.start_binding != sb || &n.end_binding != eb)
    {
        return false;
    }
    if let Some(ts) = p.text_scale
        && !near(n.text_scale, ts)
    {
        return false;
    }
    if let Some(fs) = p.font_size
        && !near(n.font_size, fs)
    {
        return false;
    }
    if let Some(tb) = p.text_box
        && n.text_box != tb
    {
        return false;
    }
    if let Some(runs) = &p.run_styles {
        if runs.is_empty() {
            if n.text_format.is_some() {
                return false;
            }
        } else {
            let Some(fmt) = n.text_format.as_ref() else { return false };
            let cur: Vec<LiveRunStyle> = fmt
                .runs
                .iter()
                .take(MAX_TEXT_RUNS)
                .map(|r| LiveRunStyle { len: r.len, color: r.color.clone(), highlight: r.highlight.clone() })
                .collect();
            if cur != *runs {
                return false;
            }
        }
    }
    true
}

/// Build the merged per-item remote preview lookup across all active peers (last presence wins).
pub(crate) fn merge_peer_previews<'a>(
    peers_by_order: impl IntoIterator<Item = &'a LivePreview>,
) -> BTreeMap<String, ResolvedItemPreview> {
    let mut out = BTreeMap::new();
    for preview in peers_by_order {
        match preview {
            LivePreview::Move { ids, delta, base_first } => {
                let Some(first_id) = ids.first() else { continue };
                let resolved = ResolvedItemPreview::Move {
                    first_id: first_id.clone(),
                    base_first: *base_first,
                    delta: *delta,
                };
                for id in ids {
                    out.insert(id.clone(), resolved.clone());
                }
            }
            LivePreview::Items(patches) => {
                for patch in patches {
                    out.insert(patch.id.clone(), ResolvedItemPreview::Patch(patch.clone()));
                }
            }
            LivePreview::GhostBox(_) => {}
        }
    }
    out
}

fn patches_union_rect(patches: &[LiveItemPatch]) -> Option<[f64; 4]> {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in patches {
        if !finite_coord(p.x) || !finite_coord(p.y) || !finite_size(p.width) || !finite_size(p.height) {
            continue;
        }
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x + p.width);
        y1 = y1.max(p.y + p.height);
    }
    (x0.is_finite() && y0.is_finite() && x1 >= x0 && y1 >= y0)
        .then_some([x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)])
}

pub(crate) fn downsample_points(points: &[[f64; 2]], max: usize) -> Vec<[f64; 2]> {
    if points.len() <= max || max < 2 {
        return points.to_vec();
    }
    let last = points.len() - 1;
    let mut out = Vec::with_capacity(max);
    for i in 0..max {
        let idx = (i * last) / (max - 1);
        out.push(points[idx]);
    }
    out
}

fn finite_coord(v: f64) -> bool {
    v.is_finite() && v.abs() <= MAX_COORD
}

fn finite_size(v: f64) -> bool {
    v.is_finite() && (0.0..=MAX_SIZE).contains(&v)
}

fn finite_pos_size(v: f64) -> bool {
    v.is_finite() && (1e-3..=MAX_SIZE).contains(&v)
}

fn finite_pt(p: [f64; 2]) -> bool {
    finite_coord(p[0]) && finite_coord(p[1])
}

fn finite_rect(r: [f64; 4]) -> bool {
    finite_coord(r[0]) && finite_coord(r[1]) && finite_size(r[2]) && finite_size(r[3])
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LEN
}

fn valid_color(s: &str) -> bool {
    s.len() <= MAX_COLOR_LEN
}

fn valid_crop(c: [f64; 4]) -> bool {
    c.iter().all(|v| v.is_finite())
        && c[0] >= 0.0
        && c[1] >= 0.0
        && c[2] > 0.0
        && c[3] > 0.0
        && c[0] + c[2] <= 1.001
        && c[1] + c[3] <= 1.001
}

fn valid_table_style(ts: &LiveTableStyle) -> bool {
    valid_color(&ts.header)
        && valid_color(&ts.band1)
        && valid_color(&ts.band2)
        && ts.footer.as_deref().is_none_or(valid_color)
        && valid_color(&ts.border)
}

fn validate_marquee(m: LiveMarquee) -> Option<LiveMarquee> {
    match m {
        LiveMarquee::Rect(r) if finite_rect(r) && (r[2] > 0.0 || r[3] > 0.0) => Some(LiveMarquee::Rect(r)),
        LiveMarquee::Ellipse { center, radii, rotation }
            if finite_pt(center)
                && finite_pos_size(radii[0])
                && finite_pos_size(radii[1])
                && rotation.is_finite()
                && rotation.abs() <= MAX_ROTATION =>
        {
            Some(LiveMarquee::Ellipse { center, radii, rotation })
        }
        LiveMarquee::Lasso(pts)
            if (2..=MAX_DRAFT_POINTS).contains(&pts.len()) && pts.iter().all(|&p| finite_pt(p)) =>
        {
            Some(LiveMarquee::Lasso(pts))
        }
        _ => None,
    }
}

fn validate_draft(d: LiveDraft) -> Option<LiveDraft> {
    match d {
        LiveDraft::Stroke { points, width, highlighter }
            if (2..=MAX_DRAFT_POINTS).contains(&points.len())
                && points.iter().all(|&p| finite_pt(p))
                && width.is_finite()
                && width > 0.0
                && width <= 4096.0 =>
        {
            Some(LiveDraft::Stroke { points, width, highlighter })
        }
        LiveDraft::Connector { from, to } if finite_pt(from) && finite_pt(to) => {
            Some(LiveDraft::Connector { from, to })
        }
        LiveDraft::Crop(m) => validate_marquee(m).map(LiveDraft::Crop),
        LiveDraft::Marquee(m) => validate_marquee(m).map(LiveDraft::Marquee),
        _ => None,
    }
}

fn validate_patch(mut p: LiveItemPatch) -> Option<LiveItemPatch> {
    if !valid_id(&p.id)
        || !finite_coord(p.x)
        || !finite_coord(p.y)
        || !finite_pos_size(p.width)
        || !finite_pos_size(p.height)
        || !p.rotation.is_finite()
        || p.rotation.abs() > MAX_ROTATION
    {
        return None;
    }
    if let Some(op) = p.opacity {
        if !op.is_finite() {
            return None;
        }
        p.opacity = Some(op.clamp(0.0, 1.0));
    }
    if let Some(Some(crop)) = p.crop
        && !valid_crop(crop)
    {
        return None;
    }
    if p.fill.as_deref().is_some_and(|c| !valid_color(c)) {
        return None;
    }
    if p.stroke.as_deref().is_some_and(|c| !valid_color(c)) {
        return None;
    }
    if let Some(sw) = p.stroke_width
        && (!sw.is_finite() || !(0.0..=4096.0).contains(&sw))
    {
        return None;
    }
    if p.text_color.as_ref().and_then(|o| o.as_deref()).is_some_and(|c| !valid_color(c)) {
        return None;
    }
    if let Some(Some(cr)) = p.corner_radius
        && !finite_size(cr)
    {
        return None;
    }
    if let Some(Some(sr)) = p.shape_ratio {
        if !sr.is_finite() {
            return None;
        }
        p.shape_ratio = Some(Some(sr.clamp(0.1, 0.9)));
    }
    if let Some(Some(tail)) = p.tail
        && (!tail[0].is_finite() || !tail[1].is_finite() || tail[0].abs() > 10.0 || tail[1].abs() > 10.0)
    {
        return None;
    }
    if let Some(Some(adj)) = p.adjust {
        p.adjust = Some(Some(adj.clamped()));
    }
    if let Some((cols, heights)) = &p.table_tracks
        && (cols.len() > MAX_TABLE_TRACKS
            || heights.len() > MAX_TABLE_TRACKS
            || !cols.iter().all(|&v| finite_pos_size(v))
            || !heights.iter().all(|&v| finite_pos_size(v)))
    {
        return None;
    }
    if let Some(Some(ts)) = &p.table_style
        && !valid_table_style(ts)
    {
        return None;
    }
    if let Some(pts) = &p.points
        && (pts.len() > MAX_DRAFT_POINTS || !pts.iter().all(|&pt| finite_pt(pt)))
    {
        return None;
    }
    if let Some((sb, eb)) = &p.bindings
        && (sb.as_deref().is_some_and(|id| !valid_id(id)) || eb.as_deref().is_some_and(|id| !valid_id(id)))
    {
        return None;
    }
    if let Some(ts) = p.text_scale
        && (!ts.is_finite() || ts <= 0.0 || ts > 1e5)
    {
        return None;
    }
    if let Some(fs) = p.font_size
        && (!fs.is_finite() || fs <= 0.0 || fs > 1e5)
    {
        return None;
    }
    if let Some(Some(tb)) = p.text_box
        // A zero height is an auto-height box (pasted text, PureRef notes, side-handle re-wraps).
        && (!finite_pos_size(tb[0]) || !finite_size(tb[1]))
    {
        return None;
    }
    if let Some(runs) = &p.run_styles
        && (runs.len() > MAX_TEXT_RUNS
            || !runs.iter().all(|r| valid_color(&r.color) && r.highlight.as_deref().is_none_or(valid_color)))
    {
        return None;
    }
    Some(p)
}

fn validate_preview(preview: LivePreview) -> Option<LivePreview> {
    match preview {
        LivePreview::Move { ids, delta, base_first } => {
            if ids.is_empty()
                || ids.len() > MAX_PREVIEW_ITEMS
                || !finite_pt(delta)
                || !finite_pt(base_first)
                || !ids.iter().all(|id| valid_id(id))
            {
                return None;
            }
            Some(LivePreview::Move { ids, delta, base_first })
        }
        LivePreview::Items(patches) => {
            if patches.is_empty() || patches.len() > MAX_PREVIEW_ITEMS {
                return None;
            }
            let valid: Vec<LiveItemPatch> = patches.into_iter().filter_map(validate_patch).collect();
            (!valid.is_empty()).then_some(LivePreview::Items(valid))
        }
        LivePreview::GhostBox(r) => {
            (finite_rect(r) && (r[2] > 0.0 || r[3] > 0.0)).then_some(LivePreview::GhostBox(r))
        }
    }
}

fn validate(raw: LivePresence) -> Option<LivePresence> {
    let preview = raw.preview.and_then(validate_preview);
    let draft = raw.draft.and_then(validate_draft);
    (preview.is_some() || draft.is_some()).then_some(LivePresence { preview, draft, ink: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_move_patch_ghost_and_drafts() {
        let cases = vec![
            LivePresence {
                preview: Some(LivePreview::Move {
                    ids: vec!["a".into(), "b".into()],
                    delta: [12.5, -4.25],
                    base_first: [100.0, 200.0],
                }),
                draft: None,
                ink: None,
            },
            LivePresence {
                preview: Some(LivePreview::GhostBox([10.0, 20.0, 300.0, 400.0])),
                draft: Some(LiveDraft::Stroke {
                    points: vec![[0.0, 0.0], [10.0, 20.0], [30.0, 15.0]],
                    width: 4.0,
                    highlighter: true,
                }),
                ink: None,
            },
            LivePresence {
                preview: None,
                draft: Some(LiveDraft::Connector { from: [1.0, 2.0], to: [50.0, 60.0] }),
                ink: None,
            },
            LivePresence {
                preview: None,
                draft: Some(LiveDraft::Crop(LiveMarquee::Ellipse {
                    center: [50.0, 50.0],
                    radii: [20.0, 30.0],
                    rotation: 15.0,
                })),
                ink: None,
            },
            LivePresence {
                preview: None,
                draft: Some(LiveDraft::Marquee(LiveMarquee::Lasso(vec![[0.0, 0.0], [10.0, 0.0], [5.0, 10.0]]))),
                ink: None,
            },
        ];
        for case in cases {
            let bytes = encode(&case);
            assert_eq!(bytes[0], LIVE_PRESENCE_VERSION);
            assert_eq!(decode(&bytes), Some(case));
        }
    }

    fn ink_stroke(n: usize) -> LivePresence {
        let points: Vec<[f64; 2]> = (0..n).map(|i| [i as f64 * 3.0, (i as f64 * 0.4).sin() * 20.0]).collect();
        LivePresence {
            preview: None,
            draft: Some(LiveDraft::Stroke { points, width: 6.0, highlighter: false }),
            ink: Some(LiveInkTail {
                pressures: (0..n).map(|i| (40 + i * 2).min(255) as u8).collect(),
                ink: crate::ink::PenPreset::Brush.params().0,
            }),
        }
    }

    #[test]
    fn ink_tail_is_invisible_to_old_readers_and_optional_for_new_ones() {
        /// Today's (pre-ink) message type and decoder, frozen.
        #[derive(Debug, PartialEq, Deserialize)]
        struct OldPresence {
            preview: Option<LivePreview>,
            draft: Option<LiveDraft>,
        }
        let live = ink_stroke(40);
        let bytes = encode(&live);
        assert!(bytes.len() > encode_body(&live).len(), "tail appended");
        let old: OldPresence = postcard::from_bytes(&bytes[1..]).unwrap();
        assert_eq!(old, OldPresence { preview: live.preview.clone(), draft: live.draft.clone() });
        assert_eq!(decode(&bytes), Some(live.clone()));

        // An old sender (no tail) decodes in v1 with no ink.
        let plain = LivePresence { ink: None, ..live.clone() };
        assert_eq!(encode_body(&live), encode(&plain));
        assert_eq!(decode(&encode(&plain)), Some(plain));
    }

    #[test]
    fn bad_ink_tail_keeps_the_body_and_drops_the_tail() {
        let live = ink_stroke(40);
        let body = encode_body(&live);
        let tail = |ink: LiveInkTail| postcard::to_stdvec(&LiveTail { ink: Some(ink) }).unwrap();
        let good = live.ink.clone().unwrap();
        let mut bad = vec![
            tail(LiveInkTail { pressures: vec![128; 39], ..good.clone() }),
            vec![0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            vec![1],
        ];
        for edit in [
            |i: &mut ref_editor::Ink| i.thinning = 1.5,
            |i: &mut ref_editor::Ink| i.smoothing = -0.1,
            |i: &mut ref_editor::Ink| i.taper_start = f32::NAN,
            |i: &mut ref_editor::Ink| i.taper_end = 65.0,
        ] {
            let mut ink = good.clone();
            edit(&mut ink.ink);
            bad.push(tail(ink));
        }
        for extra in bad {
            let bytes = [body.as_slice(), &extra].concat();
            let decoded = decode(&bytes).expect("a bad tail never invalidates the body");
            assert_eq!(decoded, LivePresence { ink: None, ..live.clone() }, "tail {extra:?}");
        }
        // A tail on a highlighter draft is ignored too.
        let mut marker = live.clone();
        if let Some(LiveDraft::Stroke { highlighter, .. }) = marker.draft.as_mut() { *highlighter = true; }
        let bytes = [encode_body(&marker).as_slice(), &tail(good)].concat();
        assert_eq!(decode(&bytes).unwrap().ink, None);
    }

    #[test]
    fn ink_tail_counts_toward_the_size_limit() {
        let mut live = ink_stroke(MAX_DRAFT_POINTS);
        let tail_len = postcard::to_stdvec(&LiveTail { ink: live.ink.clone() }).unwrap().len();
        // Pad a move preview so the body alone leaves less room than the tail needs.
        let target = MAX_LIVE_PRESENCE_BYTES - tail_len + 1;
        let body_len = |live: &mut LivePresence, n: usize| {
            live.preview = Some(LivePreview::Move { ids: vec!["x".repeat(n)], delta: [1.0, 1.0], base_first: [0.0, 0.0] });
            encode_body(live).len()
        };
        let mut n = MAX_LIVE_PRESENCE_BYTES / 2;
        n = n + target - body_len(&mut live, n);
        while body_len(&mut live, n) > target { n -= 1; }
        while body_len(&mut live, n) < target { n += 1; }
        let bytes = encode(&live);
        assert_eq!(bytes, encode_body(&live), "tail left out");
        assert!(bytes.len() <= MAX_LIVE_PRESENCE_BYTES);
        body_len(&mut live, n - 1);
        assert_eq!(encode(&live).len(), MAX_LIVE_PRESENCE_BYTES, "the tail still fits one byte earlier");
    }

    #[test]
    fn rejects_invalid_versions_nan_oversized_and_uncapped_counts() {
        assert_eq!(decode(&[]), None);
        assert_eq!(decode(&[99, 0, 0]), None);
        assert_eq!(decode(&vec![LIVE_PRESENCE_VERSION; MAX_LIVE_PRESENCE_BYTES + 1]), None);

        let nan_move = LivePresence {
            preview: Some(LivePreview::Move {
                ids: vec!["a".into()],
                delta: [f64::NAN, 1.0],
                base_first: [0.0, 0.0],
            }),
            draft: None,
            ink: None,
        };
        assert_eq!(decode(&encode(&nan_move)), None);

        let too_many = LivePresence {
            preview: Some(LivePreview::Move {
                ids: (0..=MAX_PREVIEW_ITEMS).map(|i| format!("i{i}")).collect(),
                delta: [1.0, 2.0],
                base_first: [0.0, 0.0],
            }),
            draft: None,
            ink: None,
        };
        assert_eq!(decode(&encode(&too_many)), None);

        let bad_stroke = LivePresence {
            preview: None,
            draft: Some(LiveDraft::Stroke {
                points: vec![[0.0, 0.0], [f64::INFINITY, 1.0]],
                width: 2.0,
                highlighter: false,
            }),
            ink: None,
        };
        assert_eq!(decode(&encode(&bad_stroke)), None);
    }

    #[test]
    fn move_patch_avoids_double_jump_if_doc_update_lands_first() {
        let mut base = crate::library::item("a", Kind::Rectangle, 100.0, 200.0);
        let resolved = ResolvedItemPreview::Move {
            first_id: "a".into(),
            base_first: [100.0, 200.0],
            delta: [50.0, -30.0],
        };
        let moved = apply_resolved(&base, &resolved, |_| Some([base.x, base.y]));
        assert_eq!((moved.x, moved.y), (150.0, 170.0));

        // Now committed doc already received the commit at (150, 170).
        base.x = 150.0;
        base.y = 170.0;
        let settled = apply_resolved(&base, &resolved, |_| Some([base.x, base.y]));
        assert_eq!((settled.x, settled.y), (150.0, 170.0));
    }

    #[test]
    fn downsample_preserves_endpoints_and_bounds_count() {
        let pts: Vec<[f64; 2]> = (0..1000).map(|i| [i as f64, (i * 2) as f64]).collect();
        let ds = downsample_points(&pts, MAX_DRAFT_POINTS);
        assert_eq!(ds.len(), MAX_DRAFT_POINTS);
        assert_eq!(ds.first(), pts.first());
        assert_eq!(ds.last(), pts.last());
    }

    #[test]
    fn table_style_default_footer_disabled_round_trips_over_postcard() {
        let base = crate::library::item("tbl", Kind::Table, 10.0, 20.0);
        let mut cur = base.clone();
        cur.table_style = Some(TableStyle {
            header: "#1e293b".into(),
            band1: "#ffffff".into(),
            band2: "#f8fafc".into(),
            footer: None,
            border: "#cbd5e1".into(),
            footer_row: false,
        });
        let patch = diff_patch(&cur, &base);
        let live = LivePresence { preview: Some(LivePreview::Items(vec![patch])), draft: None, ink: None };
        let bytes = encode(&live);
        let decoded = decode(&bytes).expect("default footer-disabled table_style must round-trip");
        assert_eq!(decoded, live);
        let Some(LivePreview::Items(mut patches)) = decoded.preview else { panic!("expected Items") };
        let applied = apply_resolved(&base, &ResolvedItemPreview::Patch(patches.remove(0)), |_| None);
        assert_eq!(applied.table_style, cur.table_style);
    }

    #[test]
    fn group_scaled_stroke_width_and_lasso_crop_reset_round_trip() {
        // 1. Group-scaled stroke_width.
        let mut base = crate::library::item("s1", Kind::Rectangle, 10.0, 20.0);
        base.width = 100.0;
        base.height = 50.0;
        base.stroke_width = 2.0;
        let mut scaled = base.clone();
        scaled.width = 300.0;
        scaled.height = 150.0;
        scaled.stroke_width = 6.0;
        let live = LivePresence { preview: Some(build_preview(&[(&scaled, &base)])), draft: None, ink: None };
        let decoded = decode(&encode(&live)).unwrap();
        let Some(LivePreview::Items(mut patches)) = decoded.preview else { panic!("expected Items") };
        let applied = apply_resolved(&base, &ResolvedItemPreview::Patch(patches.remove(0)), |_| None);
        assert!((applied.stroke_width - 6.0).abs() < 1e-6);

        // 2. Lasso crop -> Rect crop transition clears crop_shape and crop_mask.
        let mut img_base = crate::library::item("img", Kind::Image, 0.0, 0.0);
        img_base.width = 200.0;
        img_base.height = 150.0;
        img_base.crop = Some([0.1, 0.1, 0.8, 0.8]);
        img_base.crop_shape = CropShape::Lasso;
        img_base.crop_mask = Some(vec![[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]]);
        let img_cur = crate::transform::set_crop_box(&img_base, [0.2, 0.1, 0.7, 0.8]);
        assert_eq!(img_cur.crop_shape, CropShape::Rect);
        assert!(img_cur.crop_mask.is_none());
        let live = LivePresence { preview: Some(build_preview(&[(&img_cur, &img_base)])), draft: None, ink: None };
        let decoded = decode(&encode(&live)).unwrap();
        let Some(LivePreview::Items(mut patches)) = decoded.preview else { panic!("expected Items") };
        let applied = apply_resolved(&img_base, &ResolvedItemPreview::Patch(patches.remove(0)), |_| None);
        assert_eq!(applied.crop_shape, CropShape::Rect);
        assert_eq!(applied.crop_mask, None);
        assert_eq!(applied.crop, img_cur.crop);
    }

    #[test]
    fn range_color_preview_preserves_other_runs_formatting() {
        let mut note = crate::library::item("n1", Kind::Note, 10.0, 10.0);
        note.text = "hello world!".into();
        note.text_format = Some(ref_editor::TextFormat {
            runs: vec![
                TextRun {
                    len: 6,
                    size: 16.0,
                    color: "#111111".into(),
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    font: "Inter".into(),
                    weight: 400,
                    spacing: 0.0,
                    highlight: None,
                },
                TextRun {
                    len: 6,
                    size: 24.0,
                    color: "#111111".into(),
                    bold: true,
                    italic: true,
                    underline: true,
                    strike: false,
                    font: "Georgia".into(),
                    weight: 700,
                    spacing: 0.0,
                    highlight: None,
                },
            ],
            paras: Vec::new(),
            padding: [12.0, 12.0],
        });
        let mut previewed = note.clone();
        // Color characters 2..9 (splitting BOTH the plain run and the bold/italic Georgia run).
        crate::edit::apply_range(
            &mut previewed,
            2..9,
            &crate::edit::Edit::Color(crate::edit::ColorTarget::TextColor, "#ff0000".into()),
        );
        let live = LivePresence { preview: Some(build_preview(&[(&previewed, &note)])), draft: None, ink: None };
        let decoded = decode(&encode(&live)).unwrap();
        let Some(LivePreview::Items(mut patches)) = decoded.preview else { panic!("expected Items") };
        let applied = apply_resolved(&note, &ResolvedItemPreview::Patch(patches.remove(0)), |_| None);
        let runs = &applied.text_format.as_ref().unwrap().runs;
        assert_eq!(runs.len(), 4);
        assert_eq!((runs[0].len, runs[0].color.as_str(), runs[0].bold, runs[0].size), (2, "#111111", false, 16.0));
        assert_eq!((runs[1].len, runs[1].color.as_str(), runs[1].bold, runs[1].size), (4, "#ff0000", false, 16.0));
        assert_eq!(
            (runs[2].len, runs[2].color.as_str(), runs[2].bold, runs[2].italic, runs[2].size, runs[2].font.as_str()),
            (3, "#ff0000", true, true, 24.0, "Georgia")
        );
        assert_eq!(
            (runs[3].len, runs[3].color.as_str(), runs[3].bold, runs[3].italic, runs[3].size, runs[3].font.as_str()),
            (3, "#111111", true, true, 24.0, "Georgia")
        );
    }

    #[test]
    fn sanitize_selection_deduplicates_validates_and_caps() {
        let mut ids: Vec<String> = Vec::new();
        ids.push(String::new());
        ids.push("x".repeat(MAX_ID_LEN + 1));
        for _ in 0..50 {
            ids.push("dup".into());
        }
        for i in 0..(MAX_PEER_SELECTION_IDS + 100) {
            ids.push(format!("id-{i}"));
        }
        sanitize_selection(&mut ids);
        assert_eq!(ids.len(), MAX_PEER_SELECTION_IDS);
        assert_eq!(ids[0], "dup");
        assert_eq!(ids[1], "id-0");
        assert_eq!(ids.iter().filter(|id| id.as_str() == "dup").count(), 1);
    }

    #[test]
    fn prune_live_for_import_rebases_move_anchor_on_delete_lock_and_partial_match() {
        let make_rect = |id: &str, x: f64, y: f64| {
            let mut n = crate::library::item(id, Kind::Rectangle, x, y);
            n.width = 80.0;
            n.height = 60.0;
            n
        };
        let mut r1 = make_rect("r1", 100.0, 100.0);
        let r2 = make_rect("r2", 400.0, 100.0);
        let mut board = crate::doc::Board::from_items("B", vec![r1.clone(), r2.clone()], 1).unwrap();

        // 1. Deleting ids[0] ("r1") rebases base_first onto survivor "r2" instead of teleporting it.
        let mut live = LivePresence {
            preview: Some(LivePreview::Move {
                ids: vec!["r1".into(), "r2".into()],
                delta: [50.0, 0.0],
                base_first: [100.0, 100.0],
            }),
            draft: None,
            ink: None,
        };
        board.commit(ref_editor::Command::Delete { ids: vec!["r1".into()] }).unwrap();
        let deleted = HashSet::from(["r1"]);
        assert!(prune_live_for_import(&mut live, &board, &HashSet::new(), &deleted));
        let merged = merge_peer_previews(live.preview.iter());
        let r2_resolved = merged.get("r2").expect("survivor r2 remains previewed");
        let applied = apply_resolved(board.committed("r2").unwrap(), r2_resolved, |id| {
            board.committed(id).map(|n| [n.x, n.y])
        });
        assert!((applied.x - 450.0).abs() < 1e-6, "r2 must stay at 450, got {}", applied.x);

        // 2. Changing only ids[0] ("r1") to the target without changing "r2" drops "r1" and keeps "r2" at 450.
        let mut board2 = crate::doc::Board::from_items("B", vec![r1.clone(), r2.clone()], 2).unwrap();
        let mut live2 = LivePresence {
            preview: Some(LivePreview::Move {
                ids: vec!["r1".into(), "r2".into()],
                delta: [50.0, 0.0],
                base_first: [100.0, 100.0],
            }),
            draft: None,
            ink: None,
        };
        r1.x = 150.0;
        board2.commit(ref_editor::Command::Put { items: vec![r1.clone()] }).unwrap();
        let changed = HashSet::from(["r1"]);
        assert!(prune_live_for_import(&mut live2, &board2, &changed, &HashSet::new()));
        let merged2 = merge_peer_previews(live2.preview.iter());
        assert!(!merged2.contains_key("r1"));
        let applied2 = apply_resolved(board2.committed("r2").unwrap(), merged2.get("r2").unwrap(), |id| {
            board2.committed(id).map(|n| [n.x, n.y])
        });
        assert!((applied2.x - 450.0).abs() < 1e-6, "r2 must remain at 450 when only r1 changed");

        // 3. Locking ids[0] ("r1") via import drops "r1" and rebases "r2"; locking an Items patch drops it too.
        let mut board3 = crate::doc::Board::from_items("B", vec![make_rect("r1", 100.0, 100.0), r2.clone()], 3).unwrap();
        let mut locked_r1 = board3.committed("r1").unwrap().clone();
        locked_r1.locked = true;
        board3.commit(ref_editor::Command::Put { items: vec![locked_r1] }).unwrap();
        let mut live3 = LivePresence {
            preview: Some(LivePreview::Move {
                ids: vec!["r1".into(), "r2".into()],
                delta: [50.0, 0.0],
                base_first: [100.0, 100.0],
            }),
            draft: None,
            ink: None,
        };
        assert!(prune_live_for_import(&mut live3, &board3, &HashSet::from(["r1"]), &HashSet::new()));
        let merged3 = merge_peer_previews(live3.preview.iter());
        assert!(!merged3.contains_key("r1"), "locked r1 must be dropped from Move preview");
        let applied3 = apply_resolved(board3.committed("r2").unwrap(), merged3.get("r2").unwrap(), |id| {
            board3.committed(id).map(|n| [n.x, n.y])
        });
        assert!((applied3.x - 450.0).abs() < 1e-6);

        let mut items_live = LivePresence {
            preview: Some(LivePreview::Items(vec![move_patch_from_node(board3.committed("r1").unwrap())])),
            draft: None,
            ink: None,
        };
        assert!(prune_live_for_import(&mut items_live, &board3, &HashSet::from(["r1"]), &HashSet::new()));
        assert!(items_live.preview.is_none(), "locked item patch must be dropped");
    }
}
