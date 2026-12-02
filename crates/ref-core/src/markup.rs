//! Procedural vector geometry for parametric shapes, stroke styles, on-canvas handles, and
//! shape text inset boxes. Shared by scene rendering (`ref-scene`) and SVG/PNG export (`export.rs`)
//! so desktop wgpu, web PixiJS, and exported outputs match vertex-for-vertex.

use ref_editor::{Kind, Node, ShapeKind, StrokeStyle};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI, TAU};

/// Default rounded-rectangle corner radius in item-local units.
pub const DEFAULT_CORNER_RADIUS: f64 = 16.0;
/// Default point count for a star shape.
pub const DEFAULT_STAR_POINTS: u8 = 5;
/// Default vertex count for a regular polygon shape.
pub const DEFAULT_POLYGON_POINTS: u8 = 6;
/// Default inner/outer radius ratio for a star shape.
pub const DEFAULT_STAR_RATIO: f64 = 0.45;
/// Default speech-bubble tail tip in normalized item-local coordinates (`[x/w, y/h]`).
pub const DEFAULT_TAIL: [f64; 2] = [0.25, 1.25];

const CORNER_ARC_SEGMENTS: usize = 8;
const ELLIPSE_SEGMENTS: usize = 64;
const SKETCHY_MAX_SEG_LEN: f32 = 16.0;
const SKETCHY_CORNER_OVERSHOOT: f32 = 1.5;
const SKETCHY_CORNER_DOT_THRESHOLD: f32 = 0.75;
const MAX_SUBDIV_STEPS: usize = 16_384;
const MAX_DASH_COUNT: usize = 65_536;

/// Deterministic 2D Euclidean length using IEEE-754 `f64::sqrt` (correctly rounded across
/// `wasm32` and native targets without intermediate `f32` overflow/underflow).
#[inline]
fn hypot_f32(dx: f32, dy: f32) -> f32 {
    let dx = f64::from(dx);
    let dy = f64::from(dy);
    (dx * dx + dy * dy).sqrt() as f32
}

/// Parametric on-canvas handle kind for a selected shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamHandleKind {
    /// Top-left inner corner handle (`[r, 0]`) for dragging `corner_radius`.
    CornerRadius,
    /// Speech-bubble tail tip handle (`[tail[0] * w, tail[1] * h]`) for dragging `tail`.
    TailTip,
    /// First inner star vertex handle for dragging `shape_ratio`.
    StarInner,
}

/// Resolve the effective [`ShapeKind`] of a node, falling back to its [`Kind`] and `rounded` flag
/// when `node.shape` is `None`.
pub fn resolved_shape(node: &Node) -> ShapeKind {
    if let Some(shape) = node.shape {
        shape
    } else if node.kind == Kind::Ellipse {
        ShapeKind::Ellipse
    } else if node.rounded {
        ShapeKind::RoundedRect
    } else {
        ShapeKind::Rectangle
    }
}

fn effective_corner_radius(node: &Node) -> f64 {
    let w = node.width.max(0.0);
    let h = node.height.max(0.0);
    let raw = node
        .corner_radius
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_CORNER_RADIUS);
    raw.clamp(0.0, w.min(h) * 0.5)
}

fn effective_speech_bubble_radius(w: f64, h: f64) -> f64 {
    let min_dim = w.max(0.0).min(h.max(0.0));
    (min_dim * 0.15).clamp(4.0, 24.0).min(min_dim * 0.5)
}

fn effective_star_points(node: &Node) -> u8 {
    node.shape_points.unwrap_or(DEFAULT_STAR_POINTS).clamp(3, 24)
}

fn effective_polygon_points(node: &Node) -> u8 {
    node.shape_points
        .unwrap_or(DEFAULT_POLYGON_POINTS)
        .clamp(3, 24)
}

fn effective_star_ratio(node: &Node) -> f64 {
    node.shape_ratio
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_STAR_RATIO)
        .clamp(0.1, 0.9)
}

fn effective_tail(node: &Node) -> [f64; 2] {
    match node.tail {
        Some([x, y]) if x.is_finite() && y.is_finite() => [x.clamp(-3.0, 4.0), y.clamp(-3.0, 4.0)],
        _ => DEFAULT_TAIL,
    }
}

fn push_dedup(out: &mut Vec<[f32; 2]>, pt: [f32; 2]) {
    if let Some(prev) = out.last() {
        if hypot_f32(prev[0] - pt[0], prev[1] - pt[1]) <= 1e-4 {
            return;
        }
    }
    out.push(pt);
}

fn trim_closing_dup(out: &mut Vec<[f32; 2]>) {
    while out.len() > 2 {
        let first = out[0];
        let last = *out.last().unwrap();
        if hypot_f32(first[0] - last[0], first[1] - last[1]) <= 1e-4 {
            out.pop();
        } else {
            break;
        }
    }
}

fn push_quarter_arc(out: &mut Vec<[f32; 2]>, cx: f64, cy: f64, r: f64, start_angle: f64, end_angle: f64) {
    for i in 0..=CORNER_ARC_SEGMENTS {
        let t = (i as f64) / (CORNER_ARC_SEGMENTS as f64);
        let a = start_angle + (end_angle - start_angle) * t;
        push_dedup(out, [(cx + r * a.cos()) as f32, (cy + r * a.sin()) as f32]);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BubbleEdge {
    Top,
    Right,
    Bottom,
    Left,
}

fn speech_bubble_tail_geometry(
    w: f64,
    h: f64,
    tail_norm: [f64; 2],
) -> Option<(BubbleEdge, [[f64; 2]; 3])> {
    let r = effective_speech_bubble_radius(w, h);
    let tx = tail_norm[0] * w;
    let ty = tail_norm[1] * h;

    let nx = if w > 1e-6 { tail_norm[0] - 0.5 } else { 0.0 };
    let ny = if h > 1e-6 { tail_norm[1] - 0.5 } else { 0.5 };
    let edge = if ny.abs() >= nx.abs() {
        if ny >= 0.0 {
            BubbleEdge::Bottom
        } else {
            BubbleEdge::Top
        }
    } else if nx >= 0.0 {
        BubbleEdge::Right
    } else {
        BubbleEdge::Left
    };

    let tail_base = |coord: f64, edge_start: f64, edge_end: f64| -> (f64, f64) {
        let span = edge_end - edge_start;
        // Keep the wedge proportional at every zoom and leave room for the rounded corners.
        let base_w = (w.min(h) * 0.23).min(span * 0.8);
        let half = base_w * 0.5;
        let center = coord.clamp(edge_start + half, (edge_end - half).max(edge_start + half));
        (center - half, center + half)
    };

    match edge {
        BubbleEdge::Top if ty < 0.0 => {
            let (a, b) = tail_base(tx, r, (w - r).max(r));
            Some((BubbleEdge::Top, [[a, 0.0], [tx, ty], [b, 0.0]]))
        }
        BubbleEdge::Right if tx > w => {
            let (a, b) = tail_base(ty, r, (h - r).max(r));
            Some((BubbleEdge::Right, [[w, a], [tx, ty], [w, b]]))
        }
        BubbleEdge::Bottom if ty > h => {
            let (a, b) = tail_base(tx, r, (w - r).max(r));
            Some((BubbleEdge::Bottom, [[b, h], [tx, ty], [a, h]]))
        }
        BubbleEdge::Left if tx < 0.0 => {
            let (a, b) = tail_base(ty, r, (h - r).max(r));
            Some((BubbleEdge::Left, [[0.0, b], [tx, ty], [0.0, a]]))
        }
        _ => None,
    }
}

/// Return the outward speech-bubble tail triangle `[base0, tip, base1]` in item-local `[f64; 2]`
/// coordinates when `node` is a `SpeechBubble` whose tail extends outside `[0..w, 0..h]`.
pub fn speech_bubble_tail_triangle(node: &Node) -> Option<[[f64; 2]; 3]> {
    if !matches!(node.kind, Kind::Rectangle | Kind::Ellipse)
        || resolved_shape(node) != ShapeKind::SpeechBubble
    {
        return None;
    }
    let w = node.width.max(0.0);
    let h = node.height.max(0.0);
    speech_bubble_tail_geometry(w, h, effective_tail(node)).map(|(_, tri)| tri)
}

fn speech_bubble_outline(w: f64, h: f64, tail_norm: [f64; 2]) -> Vec<[f32; 2]> {
    let r = effective_speech_bubble_radius(w, h);
    let tail = speech_bubble_tail_geometry(w, h, tail_norm);

    let mut pts = Vec::with_capacity(CORNER_ARC_SEGMENTS * 4 + 8);

    // 1. Top-left corner arc: (0, r) -> (r, 0)
    push_quarter_arc(&mut pts, r, r, r, PI, PI + FRAC_PI_2);
    // Top edge: (r, 0) -> (w - r, 0)
    if let Some((BubbleEdge::Top, tri)) = tail {
        for p in tri {
            push_dedup(&mut pts, [p[0] as f32, p[1] as f32]);
        }
    }

    // 2. Top-right corner arc: (w - r, 0) -> (w, r)
    push_quarter_arc(&mut pts, w - r, r, r, -FRAC_PI_2, 0.0);
    // Right edge: (w, r) -> (w, h - r)
    if let Some((BubbleEdge::Right, tri)) = tail {
        for p in tri {
            push_dedup(&mut pts, [p[0] as f32, p[1] as f32]);
        }
    }

    // 3. Bottom-right corner arc: (w, h - r) -> (w - r, h)
    push_quarter_arc(&mut pts, w - r, h - r, r, 0.0, FRAC_PI_2);
    // Bottom edge: (w - r, h) -> (r, h)
    if let Some((BubbleEdge::Bottom, tri)) = tail {
        for p in tri {
            push_dedup(&mut pts, [p[0] as f32, p[1] as f32]);
        }
    }

    // 4. Bottom-left corner arc: (r, h) -> (0, h - r)
    push_quarter_arc(&mut pts, r, h - r, r, FRAC_PI_2, PI);
    // Left edge: (0, h - r) -> (0, r)
    if let Some((BubbleEdge::Left, tri)) = tail {
        for p in tri {
            push_dedup(&mut pts, [p[0] as f32, p[1] as f32]);
        }
    }

    trim_closing_dup(&mut pts);
    pts
}

/// Build the closed item-local outline polyline(s) for a shape node in `[0..w, 0..h]` coordinates
/// (with `SpeechBubble` tail tip extending to `[tail[0] * w, tail[1] * h]`).
///
/// Closed loops omit the repeated closing vertex to match Lyon's `builder.end(true)`.
pub fn shape_outline(node: &Node) -> Vec<Vec<[f32; 2]>> {
    let w = node.width.max(0.0);
    let h = node.height.max(0.0);
    let wf = w as f32;
    let hf = h as f32;

    let outline = match resolved_shape(node) {
        ShapeKind::Rectangle => vec![[0.0, 0.0], [wf, 0.0], [wf, hf], [0.0, hf]],
        ShapeKind::RoundedRect => {
            let r = effective_corner_radius(node);
            if r <= 1e-4 {
                vec![[0.0, 0.0], [wf, 0.0], [wf, hf], [0.0, hf]]
            } else {
                let mut pts = Vec::with_capacity((CORNER_ARC_SEGMENTS + 1) * 4);
                push_quarter_arc(&mut pts, w - r, r, r, -FRAC_PI_2, 0.0);
                push_quarter_arc(&mut pts, w - r, h - r, r, 0.0, FRAC_PI_2);
                push_quarter_arc(&mut pts, r, h - r, r, FRAC_PI_2, PI);
                push_quarter_arc(&mut pts, r, r, r, PI, PI + FRAC_PI_2);
                trim_closing_dup(&mut pts);
                pts
            }
        }
        ShapeKind::Ellipse => {
            let (cx, cy) = (w * 0.5, h * 0.5);
            let (rx, ry) = (w * 0.5, h * 0.5);
            (0..ELLIPSE_SEGMENTS)
                .map(|i| {
                    let a = TAU * (i as f64) / (ELLIPSE_SEGMENTS as f64);
                    [(cx + rx * a.cos()) as f32, (cy + ry * a.sin()) as f32]
                })
                .collect()
        }
        ShapeKind::SpeechBubble => speech_bubble_outline(w, h, effective_tail(node)),
        ShapeKind::Star => {
            let n = usize::from(effective_star_points(node));
            let inner = effective_star_ratio(node);
            let (cx, cy) = (w * 0.5, h * 0.5);
            let (rx, ry) = (w * 0.5, h * 0.5);
            (0..2 * n)
                .map(|k| {
                    let a = -FRAC_PI_2 + PI * (k as f64) / (n as f64);
                    let scale = if k % 2 == 0 { 1.0 } else { inner };
                    [
                        (cx + rx * scale * a.cos()) as f32,
                        (cy + ry * scale * a.sin()) as f32,
                    ]
                })
                .collect()
        }
        ShapeKind::Polygon => {
            let n = usize::from(effective_polygon_points(node));
            let (cx, cy) = (w * 0.5, h * 0.5);
            let (rx, ry) = (w * 0.5, h * 0.5);
            (0..n)
                .map(|k| {
                    let a = -FRAC_PI_2 + TAU * (k as f64) / (n as f64);
                    [(cx + rx * a.cos()) as f32, (cy + ry * a.sin()) as f32]
                })
                .collect()
        }
    };

    vec![outline]
}

/// Return the parametric handle kind and its item-local position `[x, y]` for a shape node,
/// or `None` when the node has no parametric handle.
pub fn shape_param_handle(node: &Node) -> Option<(ParamHandleKind, [f64; 2])> {
    if !matches!(node.kind, Kind::Rectangle | Kind::Ellipse) {
        return None;
    }
    let w = node.width.max(0.0);
    let h = node.height.max(0.0);
    match resolved_shape(node) {
        ShapeKind::RoundedRect => Some((ParamHandleKind::CornerRadius, [effective_corner_radius(node), 0.0])),
        ShapeKind::SpeechBubble => {
            let tail = effective_tail(node);
            Some((ParamHandleKind::TailTip, [tail[0] * w, tail[1] * h]))
        }
        ShapeKind::Star => {
            let n = f64::from(effective_star_points(node));
            let ratio = effective_star_ratio(node);
            let a = -FRAC_PI_2 + PI / n;
            let (cx, cy) = (w * 0.5, h * 0.5);
            Some((
                ParamHandleKind::StarInner,
                [cx + cx * ratio * a.cos(), cy + cy * ratio * a.sin()],
            ))
        }
        ShapeKind::Rectangle | ShapeKind::Ellipse | ShapeKind::Polygon => None,
    }
}

/// Update `node`'s parametric field after dragging `kind` to item-local `local_pt`, clamped to
/// valid document ranges.
pub fn apply_param_handle_drag(node: &mut Node, kind: ParamHandleKind, local_pt: [f64; 2]) {
    match kind {
        ParamHandleKind::CornerRadius => {
            let max_r = (node.width.max(0.0).min(node.height.max(0.0)) * 0.5).min(2048.0);
            let x = if local_pt[0].is_finite() { local_pt[0] } else { 0.0 };
            node.corner_radius = Some(x.clamp(0.0, max_r));
        }
        ParamHandleKind::TailTip => {
            let w = node.width.max(1e-6);
            let h = node.height.max(1e-6);
            let tx = if local_pt[0].is_finite() {
                (local_pt[0] / w).clamp(-3.0, 4.0)
            } else {
                DEFAULT_TAIL[0]
            };
            let ty = if local_pt[1].is_finite() {
                (local_pt[1] / h).clamp(-3.0, 4.0)
            } else {
                DEFAULT_TAIL[1]
            };
            node.tail = Some([tx, ty]);
        }
        ParamHandleKind::StarInner => {
            let rx = (node.width * 0.5).max(1e-6);
            let ry = (node.height * 0.5).max(1e-6);
            let nx = (local_pt[0] - rx) / rx;
            let ny = (local_pt[1] - ry) / ry;
            let n = f64::from(effective_star_points(node));
            let a = -FRAC_PI_2 + PI / n;
            let ratio = if nx.is_finite() && ny.is_finite() {
                (nx * a.cos() + ny * a.sin()).clamp(0.1, 0.9)
            } else {
                DEFAULT_STAR_RATIO
            };
            node.shape_ratio = Some(ratio);
        }
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Deterministic uniform float in `[0.0, 1.0)`.
    fn next_unit(&mut self) -> f32 {
        (((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))) as f32
    }

    /// Deterministic uniform float in `[-1.0, 1.0]`.
    fn next_signed(&mut self) -> f32 {
        self.next_unit() * 2.0 - 1.0
    }
}

fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    hypot_f32(b[0] - a[0], b[1] - a[1])
}

fn build_open_vertices(pts: &[[f32; 2]], closed: bool) -> Vec<[f32; 2]> {
    let mut clean: Vec<[f32; 2]> = Vec::with_capacity(pts.len() + usize::from(closed));
    for &p in pts {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        if clean.last().is_none_or(|&prev| dist(prev, p) > 1e-5) {
            clean.push(p);
        }
    }
    if closed && clean.len() >= 2 && dist(clean[0], *clean.last().unwrap()) > 1e-5 {
        clean.push(clean[0]);
    }
    clean
}

fn resample_dashed(pts: &[[f32; 2]], dash: f32, gap: f32, closed: bool, out: &mut Vec<Vec<[f32; 2]>>) {
    let verts = build_open_vertices(pts, closed);
    if verts.len() < 2 {
        return;
    }

    let mut cum = Vec::with_capacity(verts.len());
    cum.push(0.0f32);
    for w in verts.windows(2) {
        let last = *cum.last().unwrap();
        cum.push(last + dist(w[0], w[1]));
    }
    let total = *cum.last().unwrap();
    if !total.is_finite() {
        return;
    }
    if total <= 1e-4 {
        out.push(verts);
        return;
    }

    let point_at = |s: f32| -> [f32; 2] {
        let s = s.clamp(0.0, total);
        let idx = cum.partition_point(|&c| c < s);
        if idx == 0 {
            return verts[0];
        }
        if idx >= verts.len() {
            return *verts.last().unwrap();
        }
        let s0 = cum[idx - 1];
        let s1 = cum[idx];
        let seg = s1 - s0;
        if seg <= 1e-6 {
            return verts[idx];
        }
        let t = (s - s0) / seg;
        let a = verts[idx - 1];
        let b = verts[idx];
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
    };

    let extract = |s0: f32, s1: f32| -> Vec<[f32; 2]> {
        let mut seg = Vec::new();
        seg.push(point_at(s0));
        let start_idx = cum.partition_point(|&c| c <= s0 + 1e-4);
        let end_idx = cum.partition_point(|&c| c < s1 - 1e-4);
        for &v in &verts[start_idx..end_idx] {
            if dist(*seg.last().unwrap(), v) > 1e-5 {
                seg.push(v);
            }
        }
        let end_pt = point_at(s1);
        if dist(*seg.last().unwrap(), end_pt) > 1e-5 {
            seg.push(end_pt);
        }
        seg
    };

    let period = dash + gap;
    if !period.is_finite() || period <= 1e-4 {
        return;
    }
    if closed {
        let raw_count = (total / period).round().max(1.0);
        if !raw_count.is_finite() {
            return;
        }
        let count = (raw_count as usize).min(MAX_DASH_COUNT);
        if count == 1 && total <= dash {
            out.push(verts);
            return;
        }
        let scale = total / ((count as f32) * period);
        let adj_dash = dash * scale;
        let adj_period = period * scale;
        for i in 0..count {
            let s0 = (i as f32) * adj_period;
            let s1 = (s0 + adj_dash).min(total);
            let seg = extract(s0, s1);
            if seg.len() >= 2 {
                out.push(seg);
            }
        }
    } else {
        let mut pos = 0.0f32;
        let mut emitted = 0usize;
        while pos < total - 1e-4 && emitted < MAX_DASH_COUNT {
            let s1 = (pos + dash).min(total);
            let seg = extract(pos, s1);
            if seg.len() >= 2 {
                out.push(seg);
            }
            let next_pos = pos + period;
            if next_pos <= pos {
                break;
            }
            pos = next_pos;
            emitted += 1;
        }
    }
}

fn unit_dir(a: [f32; 2], b: [f32; 2]) -> Option<[f32; 2]> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = hypot_f32(dx, dy);
    (len.is_finite() && len > 1e-5).then_some([dx / len, dy / len])
}

/// Split `pts` at sharp corners (`dot < SKETCHY_CORNER_DOT_THRESHOLD`).
///
/// Each returned item is `(chain_vertices, is_smooth_loop)`. `is_smooth_loop` is `true` only
/// when `closed` is `true` and the loop has no sharp corners (e.g. `Ellipse`, `RoundedRect`).
fn split_at_sharp_corners(pts: &[[f32; 2]], closed: bool) -> Vec<(Vec<[f32; 2]>, bool)> {
    let mut clean: Vec<[f32; 2]> = Vec::with_capacity(pts.len());
    for &p in pts {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        if clean.last().is_none_or(|&prev| dist(prev, p) > 1e-5) {
            clean.push(p);
        }
    }
    if closed && clean.len() > 2 && dist(clean[0], *clean.last().unwrap()) <= 1.0 {
        clean.pop();
    }
    if clean.len() < 2 {
        return Vec::new();
    }

    if closed && clean.len() >= 3 {
        let n = clean.len();
        let mut corners = Vec::new();
        for i in 0..n {
            let prev = clean[(i + n - 1) % n];
            let curr = clean[i];
            let next = clean[(i + 1) % n];
            if let (Some(d0), Some(d1)) = (unit_dir(prev, curr), unit_dir(curr, next)) {
                let dot = d0[0] * d1[0] + d0[1] * d1[1];
                if dot < SKETCHY_CORNER_DOT_THRESHOLD {
                    corners.push(i);
                }
            }
        }
        if corners.is_empty() {
            let mut loop_pts = clean;
            loop_pts.push(loop_pts[0]);
            return vec![(loop_pts, true)];
        }
        let mut chains = Vec::with_capacity(corners.len());
        for c in 0..corners.len() {
            let start = corners[c];
            let end = corners[(c + 1) % corners.len()];
            let mut chain = Vec::new();
            let mut idx = start;
            loop {
                chain.push(clean[idx]);
                if idx == end && chain.len() > 1 {
                    break;
                }
                idx = (idx + 1) % n;
            }
            chains.push((chain, false));
        }
        chains
    } else {
        let mut chains = Vec::new();
        let mut start = 0usize;
        for i in 1..clean.len() - 1 {
            if let (Some(d0), Some(d1)) = (unit_dir(clean[i - 1], clean[i]), unit_dir(clean[i], clean[i + 1])) {
                let dot = d0[0] * d1[0] + d0[1] * d1[1];
                if dot < SKETCHY_CORNER_DOT_THRESHOLD {
                    chains.push((clean[start..=i].to_vec(), false));
                    start = i;
                }
            }
        }
        chains.push((clean[start..].to_vec(), false));
        chains
    }
}

fn subdivide_chain(chain: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut out = Vec::with_capacity(chain.len() * 2);
    if chain.is_empty() {
        return out;
    }
    out.push(chain[0]);
    for w in chain.windows(2) {
        let d = dist(w[0], w[1]);
        if !d.is_finite() {
            continue;
        }
        let steps = (((d - 1e-4).max(0.0) / SKETCHY_MAX_SEG_LEN)
            .ceil()
            .max(1.0) as usize)
            .min(MAX_SUBDIV_STEPS);
        for s in 1..=steps {
            let t = (s as f32) / (steps as f32);
            out.push([
                w[0][0] + (w[1][0] - w[0][0]) * t,
                w[0][1] + (w[1][1] - w[0][1]) * t,
            ]);
        }
    }
    out
}

fn expand_sketchy_subpath(
    pts: &[[f32; 2]],
    width: f32,
    seed_id: &str,
    subpath_idx: usize,
    closed: bool,
    out: &mut Vec<Vec<[f32; 2]>>,
) {
    let chains = split_at_sharp_corners(pts, closed);
    if chains.is_empty() {
        return;
    }
    let mut rng = SplitMix64(fnv1a_64(seed_id.as_bytes()) ^ (subpath_idx as u64));
    let amp = (width * 0.35).clamp(0.6, 3.5);

    for (chain, is_smooth_loop) in &chains {
        let sub = subdivide_chain(chain);
        let n = sub.len();
        if n < 2 {
            continue;
        }
        let chain_len: f32 = sub.windows(2).map(|w| dist(w[0], w[1])).sum();
        let max_overshoot = SKETCHY_CORNER_OVERSHOOT.min(chain_len * 0.15);

        let tangents: Vec<[f32; 2]> = (0..n)
            .map(|i| {
                let d_prev = if i > 0 {
                    unit_dir(sub[i - 1], sub[i])
                } else if *is_smooth_loop && n >= 3 {
                    unit_dir(sub[n - 2], sub[0])
                } else {
                    None
                };
                let d_next = if i + 1 < n {
                    unit_dir(sub[i], sub[i + 1])
                } else if *is_smooth_loop && n >= 3 {
                    unit_dir(sub[0], sub[1])
                } else {
                    None
                };
                match (d_prev, d_next) {
                    (Some(a), Some(b)) => {
                        let tx = a[0] + b[0];
                        let ty = a[1] + b[1];
                        let len = hypot_f32(tx, ty);
                        if len > 1e-5 { [tx / len, ty / len] } else { a }
                    }
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => [1.0, 0.0],
                }
            })
            .collect();

        for _pass in 0..2 {
            let mut pass_pts = Vec::with_capacity(n);
            let mut prev_offset = 0.0f32;
            let mut first_offset = 0.0f32;
            let count = if *is_smooth_loop && n >= 3 { n - 1 } else { n };
            for i in 0..count {
                let p = sub[i];
                let raw = rng.next_signed() * amp;
                let offset = if i == 0 {
                    first_offset = raw;
                    raw
                } else if *is_smooth_loop && n >= 4 && i + 1 == count {
                    0.5 * (0.5 * prev_offset + 0.5 * raw) + 0.5 * first_offset
                } else {
                    0.5 * prev_offset + 0.5 * raw
                };
                prev_offset = offset;
                let t = tangents[i];
                let normal = [-t[1], t[0]];
                pass_pts.push([p[0] + normal[0] * offset, p[1] + normal[1] * offset]);
            }
            if *is_smooth_loop && n >= 3 {
                pass_pts.push(pass_pts[0]);
            } else if max_overshoot > 1e-4 {
                let ov0 = max_overshoot * (0.6 + 0.4 * rng.next_unit());
                let ov1 = max_overshoot * (0.6 + 0.4 * rng.next_unit());
                let t0 = tangents[0];
                let t1 = *tangents.last().unwrap();
                pass_pts[0][0] -= t0[0] * ov0;
                pass_pts[0][1] -= t0[1] * ov0;
                let last = pass_pts.len() - 1;
                pass_pts[last][0] += t1[0] * ov1;
                pass_pts[last][1] += t1[1] * ov1;
            }
            out.push(pass_pts);
        }
    }
}

/// Expand one or more polylines according to `style`.
///
/// - [`StrokeStyle::Solid`] passes `paths` through unchanged.
/// - [`StrokeStyle::Dashed`] and [`StrokeStyle::Dotted`] resample each subpath by arc length into
///   open stroke segments, adjusting period on closed loops so seams close without a runt dash.
/// - [`StrokeStyle::Sketchy`] produces a deterministic double-pass hand-drawn stroke seeded by
///   FNV-1a 64-bit + SplitMix64 on `seed_id` and subpath index.
pub fn expand_stroke_style(
    paths: &[Vec<[f32; 2]>],
    style: StrokeStyle,
    width: f32,
    seed_id: &str,
    closed: bool,
) -> Vec<Vec<[f32; 2]>> {
    let w = if width.is_finite() && width > 0.0 { width } else { 1.0 };
    match style {
        StrokeStyle::Solid => paths.to_vec(),
        StrokeStyle::Dashed => {
            let dash = (w * 3.0).max(6.0);
            let gap = (w * 2.0).max(4.0);
            let mut out = Vec::new();
            for path in paths {
                resample_dashed(path, dash, gap, closed, &mut out);
            }
            out
        }
        StrokeStyle::Dotted => {
            let dash = w.max(1.5);
            let gap = (w * 2.0).max(4.0);
            let mut out = Vec::new();
            for path in paths {
                resample_dashed(path, dash, gap, closed, &mut out);
            }
            out
        }
        StrokeStyle::Sketchy => {
            let mut out = Vec::new();
            for (idx, path) in paths.iter().enumerate() {
                expand_sketchy_subpath(path, w, seed_id, idx, closed, &mut out);
            }
            out
        }
    }
}

/// Seed for hand-drawn stroke styles. A stroke being drawn carries the ID it will be committed
/// under in `name`, so its Sketchy wobble does not change on release; stored items use their ID.
pub fn stroke_seed(node: &ref_editor::Node) -> &str {
    if node.id == crate::gesture::PREVIEW_CREATE_ID && !node.name.is_empty() {
        &node.name
    } else {
        &node.id
    }
}

/// Build a closed outline for a variable-pressure freehand stroke, filled with non-zero winding.
pub fn pressure_ribbon(points: &[[f32; 2]], pressures: &[u8], stroke_width: f32) -> Vec<[f32; 2]> {
    if points.len() < 2
        || points.len() != pressures.len()
        || !stroke_width.is_finite()
        || stroke_width <= 0.0
    {
        return Vec::new();
    }
    let width = stroke_width.max(0.001);
    let mut left = Vec::with_capacity(points.len());
    let mut right = Vec::with_capacity(points.len());
    for i in 0..points.len() {
        let prev = if i == 0 { points[0] } else { points[i - 1] };
        let next = if i + 1 == points.len() { points[i] } else { points[i + 1] };
        let mut dx = next[0] - prev[0];
        let mut dy = next[1] - prev[1];
        if hypot_f32(dx, dy) <= 1e-5 {
            dx = if i > 0 { points[i][0] - points[i - 1][0] } else { 1.0 };
            dy = if i > 0 { points[i][1] - points[i - 1][1] } else { 0.0 };
        }
        let len = hypot_f32(dx, dy).max(1e-5);
        let nx = -dy / len;
        let ny = dx / len;
        let pressure = f32::from(pressures[i]) / 255.0;
        let radius = width * (0.15 + 0.85 * pressure) * 0.5;
        left.push([points[i][0] + nx * radius, points[i][1] + ny * radius]);
        right.push([points[i][0] - nx * radius, points[i][1] - ny * radius]);
    }
    right.reverse();
    left.extend(right);
    if let Some(first) = left.first().copied() {
        left.push(first);
    }
    left
}

/// Highlighter strokes use a translucent alpha regardless of the selected colour opacity.
pub fn highlighter_alpha(opacity: f64) -> f64 {
    if opacity.is_finite() { opacity.clamp(0.0, 0.45) } else { 0.0 }
}

/// A round stroke as same-winding contours, to be filled as a union with one alpha.
pub fn highlighter_outline(paths: &[Vec<[f32; 2]>], width: f32) -> Vec<Vec<[f32; 2]>> {
    const SIDES: usize = 16;
    let radius = width * 0.5;
    let circle: [[f32; 2]; SIDES] = std::array::from_fn(|i| {
        let (sin, cos) = (std::f32::consts::TAU * i as f32 / SIDES as f32).sin_cos();
        [radius * cos, radius * sin]
    });
    let mut outline = Vec::new();
    for path in paths.iter().filter(|path| path.len() >= 2) {
        for segment in path.windows(2) {
            let [[ax, ay], [bx, by]] = [segment[0], segment[1]];
            let (dx, dy) = (bx - ax, by - ay);
            let length = hypot_f32(dx, dy);
            if length > 0.0 {
                let (nx, ny) = (-dy * radius / length, dx * radius / length);
                outline.push(vec![
                    [ax - nx, ay - ny], [bx - nx, by - ny],
                    [bx + nx, by + ny], [ax + nx, ay + ny],
                ]);
            }
        }
        for (i, &[x, y]) in path.iter().enumerate() {
            if i > 0 && path[i - 1] == [x, y] {
                continue;
            }
            outline.push(circle.iter().map(|&[dx, dy]| [x + dx, y + dy]).collect());
        }
    }
    outline
}

/// Half the width of a visible item stroke in local units.
pub fn stroke_radius(item: &Node) -> f64 {
    if item.stroke_width.is_finite()
        && item.stroke_width > 0.0
        && crate::theme::parse_hex_rgba(&item.stroke).is_some_and(|rgba| rgba & 255 != 0)
    {
        item.stroke_width * item.ink.map_or(0.5, |ink| 0.5 + 0.5 * f64::from(ink.thinning))
    } else {
        0.0
    }
}

/// Whether `item` is an open path: a Pen/Sketch/Highlighter stroke or a line/arrow shape.
///
/// Open paths keep their centreline points inside a box that is usually far smaller than the ink
/// they paint (half the stroke plus any line-end decoration spills outside).
pub fn is_open_path(item: &Node) -> bool {
    item.kind == Kind::Path && !item.points.is_empty() && !item.is_closed_path()
}

/// Item-local selection rectangle `[x, y, w, h]` around an item's visible ink.
///
/// Only open paths overhang their own box, so they grow by half the stroke on every side and by
/// the arrow/dot/bar line ends; every other kind is selected by its box (the frame sits on the
/// shape outline, as in Preview). Used by the selection frame, resize handles, hit testing,
/// board extent and the floating selection bar, so desktop and web agree.
pub fn ink_bounds(item: &Node) -> [f64; 4] {
    let width = item.width.max(0.0);
    let height = item.height.max(0.0);
    if !is_open_path(item) {
        return [0.0, 0.0, width, height];
    }
    let pad = stroke_radius(item);
    let (mut left, mut top) = (-pad, -pad);
    let (mut right, mut bottom) = (width + pad, height + pad);
    if pad > 0.0 {
        for head in crate::heads::shapes(item) {
            let (points, reach) = match head {
                crate::heads::HeadShape::Open(points) => (points.to_vec(), pad),
                crate::heads::HeadShape::Bar(points) => (points.to_vec(), pad),
                crate::heads::HeadShape::Dot(center, radius) => (vec![center], radius),
            };
            for [x, y] in points {
                left = left.min(x - reach);
                top = top.min(y - reach);
                right = right.max(x + reach);
                bottom = bottom.max(y + reach);
            }
        }
    }
    [left, top, (right - left).max(0.0), (bottom - top).max(0.0)]
}

/// Visual clearance between a bound item's outer outline and a connector endpoint in screen pixels.
pub const CONNECTOR_GAP_PX: f64 = 4.0;

/// World-space connector endpoint gap matching [`CONNECTOR_GAP_PX`] at `zoom`.
pub fn connector_gap(zoom: f64) -> f64 {
    let z = if zoom.is_finite() && zoom > 0.0 {
        zoom.clamp(0.05, 64.0)
    } else {
        1.0
    };
    CONNECTOR_GAP_PX / z
}

fn ray_box_distance(lx: f64, ly: f64, hw: f64, hh: f64) -> f64 {
    let denom = (lx.abs() / hw).max(ly.abs() / hh);
    if denom > 1e-12 { 1.0 / denom } else { 0.0 }
}

fn ray_rounded_rect_distance(lx: f64, ly: f64, hw: f64, hh: f64, r: f64) -> f64 {
    let t_box = ray_box_distance(lx, ly, hw, hh);
    let r = r.clamp(0.0, hw.min(hh));
    if r <= 1e-6 {
        return t_box;
    }
    let ax = lx.abs();
    let ay = ly.abs();
    let cx = hw - r;
    let cy = hh - r;
    if t_box * ax <= cx + 1e-9 || t_box * ay <= cy + 1e-9 {
        return t_box;
    }
    let a = ax * ax + ay * ay;
    let b = ax * cx + ay * cy;
    let c = cx * cx + cy * cy - r * r;
    let disc = (b * b - a * c).max(0.0);
    if a > 1e-12 {
        (b + disc.sqrt()) / a
    } else {
        t_box
    }
}

fn ray_polygon_farthest_distance(origin: [f64; 2], dir: [f64; 2], loops: &[Vec<[f32; 2]>]) -> Option<f64> {
    let cross = |u: [f64; 2], v: [f64; 2]| u[0] * v[1] - u[1] * v[0];
    let dir_sq = dir[0] * dir[0] + dir[1] * dir[1];
    if dir_sq <= 1e-12 {
        return None;
    }
    let mut best: Option<f64> = None;
    for poly in loops {
        let n = poly.len();
        if n < 2 {
            continue;
        }
        for i in 0..n {
            let a = [f64::from(poly[i][0]), f64::from(poly[i][1])];
            let b = [f64::from(poly[(i + 1) % n][0]), f64::from(poly[(i + 1) % n][1])];
            let e = [b[0] - a[0], b[1] - a[1]];
            let w = [a[0] - origin[0], a[1] - origin[1]];
            let denom = cross(dir, e);
            if denom.abs() > 1e-12 {
                let t = cross(w, e) / denom;
                let u = cross(w, dir) / denom;
                if t >= 0.0 && (-1e-7..=1.0 + 1e-7).contains(&u) {
                    best = Some(best.map_or(t, |prev| prev.max(t)));
                }
            } else if cross(w, dir).abs() <= 1e-6 {
                for pt in [a, b] {
                    let t = ((pt[0] - origin[0]) * dir[0] + (pt[1] - origin[1]) * dir[1]) / dir_sq;
                    if t >= 0.0 {
                        best = Some(best.map_or(t, |prev| prev.max(t)));
                    }
                }
            }
        }
    }
    best
}

/// Distance in world units from `node`'s centre along unit `world_dir` to its outermost outline.
///
/// Supports rectangles, rounded rectangles, ellipses, rotated/flipped items, parametric shapes
/// (`SpeechBubble`, `Star`, `Polygon`) via [`shape_outline`], and all other item kinds by box.
pub fn connector_boundary_distance(node: &Node, world_dir: [f64; 2]) -> f64 {
    let len = world_dir[0].hypot(world_dir[1]);
    if !len.is_finite() || len <= 1e-9 {
        return 0.0;
    }
    let ux = world_dir[0] / len;
    let uy = world_dir[1] / len;
    let (sa, ca) = (-node.rotation).to_radians().sin_cos();
    let rx = ux * ca - uy * sa;
    let ry = ux * sa + uy * ca;
    let lx = if node.flip_x { -rx } else { rx };
    let ly = if node.flip_y { -ry } else { ry };
    let hw = (node.width * 0.5).max(1e-6);
    let hh = (node.height * 0.5).max(1e-6);

    if matches!(node.kind, Kind::Rectangle | Kind::Ellipse) {
        match resolved_shape(node) {
            ShapeKind::Rectangle => ray_box_distance(lx, ly, hw, hh),
            ShapeKind::RoundedRect => {
                ray_rounded_rect_distance(lx, ly, hw, hh, effective_corner_radius(node))
            }
            ShapeKind::Ellipse => {
                let r = ((lx / hw).powi(2) + (ly / hh).powi(2)).sqrt();
                if r > 1e-12 { 1.0 / r } else { 0.0 }
            }
            ShapeKind::SpeechBubble | ShapeKind::Star | ShapeKind::Polygon => {
                let outline = shape_outline(node);
                ray_polygon_farthest_distance([hw, hh], [lx, ly], &outline)
                    .unwrap_or_else(|| ray_box_distance(lx, ly, hw, hh))
            }
        }
    } else {
        ray_box_distance(lx, ly, hw, hh)
    }
}

/// Compute the world-space point on `node`'s outer boundary facing `toward`, inset outward by `gap`.
///
/// If `toward` lies inside `node`'s outer boundary, returns `toward` so a live preview does not
/// draw a stray segment back inside the item.
pub fn connector_boundary_point(node: &Node, toward: [f64; 2], gap: f64) -> [f64; 2] {
    let center = [node.x + node.width * 0.5, node.y + node.height * 0.5];
    let dx = toward[0] - center[0];
    let dy = toward[1] - center[1];
    let dist = dx.hypot(dy);
    if !dist.is_finite() || dist <= 1e-6 {
        return toward;
    }
    let dir = [dx / dist, dy / dist];
    let edge = connector_boundary_distance(node, dir) + stroke_radius(node);
    let clear = dist - edge;
    if clear <= 0.0 {
        return toward;
    }
    let g = gap.max(0.0);
    let eff_gap = if clear > g + 1.0 { g } else { (clear * 0.25).min(g) };
    let d = edge + eff_gap;
    [center[0] + dir[0] * d, center[1] + dir[1] * d]
}

/// Compute the clipped `(start, end)` world-space segment between two bound items' outer outlines,
/// leaving `gap` world units at each end so arrowheads touch the outline without entering either item.
pub fn resolve_connector_endpoints(from: &Node, to: &Node, gap: f64) -> ([f64; 2], [f64; 2]) {
    let ca = [from.x + from.width * 0.5, from.y + from.height * 0.5];
    let cb = [to.x + to.width * 0.5, to.y + to.height * 0.5];
    let dx = cb[0] - ca[0];
    let dy = cb[1] - ca[1];
    let dist = dx.hypot(dy);
    if !dist.is_finite() || dist <= 1e-6 {
        return (ca, ca);
    }
    let dir = [dx / dist, dy / dist];
    let ea = connector_boundary_distance(from, dir) + stroke_radius(from);
    let eb = connector_boundary_distance(to, [-dir[0], -dir[1]]) + stroke_radius(to);
    let clear = dist - ea - eb;
    if clear <= 0.0 {
        let mid_d = 0.5 * (ea + (dist - eb));
        let mid = [ca[0] + dir[0] * mid_d, ca[1] + dir[1] * mid_d];
        return (mid, mid);
    }
    let g = gap.max(0.0);
    let eff_gap = if clear > 2.0 * g + 1.0 {
        g
    } else {
        (clear * 0.25).min(g)
    };
    let a = [ca[0] + dir[0] * (ea + eff_gap), ca[1] + dir[1] * (ea + eff_gap)];
    let b = [cb[0] - dir[0] * (eb + eff_gap), cb[1] - dir[1] * (eb + eff_gap)];
    (a, b)
}

/// World-space position of connector endpoint `end` (`0` = start, `1` = end).
pub fn connector_endpoint_world(conn: &Node, end: usize) -> [f64; 2] {
    let local = if end == 0 {
        conn.points.first().copied().unwrap_or([0.0, 0.0])
    } else {
        conn.points.last().copied().unwrap_or([conn.width, conn.height])
    };
    let x = if conn.flip_x { conn.width - local[0] } else { local[0] };
    let y = if conn.flip_y { conn.height - local[1] } else { local[1] };
    crate::select::to_world(conn, [x, y])
}

/// Update `conn`'s bounding box and two local endpoints from world-space `(a, b)`.
pub fn set_connector_segment(conn: &mut Node, a: [f64; 2], b: [f64; 2]) {
    let min_x = a[0].min(b[0]);
    let min_y = a[1].min(b[1]);
    let max_x = a[0].max(b[0]);
    let max_y = a[1].max(b[1]);
    conn.x = min_x;
    conn.y = min_y;
    conn.width = (max_x - min_x).max(1.0);
    conn.height = (max_y - min_y).max(1.0);
    conn.rotation = 0.0;
    conn.flip_x = false;
    conn.flip_y = false;
    conn.points = vec![[a[0] - min_x, a[1] - min_y], [b[0] - min_x, b[1] - min_y]];
}

/// Resolve a connector node against its bound items (when present) using `gap` world units.
///
/// Unbound or missing-end connectors from older boards keep their stored free endpoints untouched.
pub fn resolve_connector_node(
    conn: &Node,
    from: Option<&Node>,
    to: Option<&Node>,
    gap: f64,
) -> Node {
    if conn.kind != Kind::Connector {
        return conn.clone();
    }
    match (from, to) {
        (Some(a), Some(b)) => {
            let (p0, p1) = resolve_connector_endpoints(a, b, gap);
            let mut next = conn.clone();
            set_connector_segment(&mut next, p0, p1);
            next
        }
        (Some(a), None) => {
            let p1 = connector_endpoint_world(conn, 1);
            let p0 = connector_boundary_point(a, p1, gap);
            let mut next = conn.clone();
            set_connector_segment(&mut next, p0, p1);
            next
        }
        (None, Some(b)) => {
            let p0 = connector_endpoint_world(conn, 0);
            let p1 = connector_boundary_point(b, p0, gap);
            let mut next = conn.clone();
            set_connector_segment(&mut next, p0, p1);
            next
        }
        (None, None) => conn.clone(),
    }
}

/// RGB and stroke alpha before applying item opacity. A highlighter caps the colour alpha.
pub fn path_ink(item: &Node) -> Option<(u32, f64)> {
    if item.points.len() < 2 || !item.stroke_width.is_finite() || item.stroke_width <= 0.0 {
        return None;
    }
    let rgba = crate::theme::parse_hex_rgba(&item.stroke)?;
    let alpha = f64::from(rgba & 255) / 255.0;
    (alpha > 0.0).then(|| {
        (rgba >> 8, if item.highlighter { highlighter_alpha(alpha) } else { alpha })
    })
}

/// Non-zero winding contour of an item's pressure ribbon, empty for a regular stroke.
pub fn path_ribbon(item: &Node) -> Vec<[f32; 2]> {
    let Some(pressures) = &item.pressures else { return Vec::new() };
    let points: Vec<_> = item.points.iter().map(|p| [p[0] as f32, p[1] as f32]).collect();
    pressure_ribbon(&points, pressures, item.stroke_width as f32)
}

/// Closed contours to fill together for pressure strokes and highlighters.
pub fn path_fill_contours(item: &Node, centerlines: &[Vec<[f32; 2]>]) -> Vec<Vec<[f32; 2]>> {
    if let Some(ink) = &item.ink {
        return crate::ink::contours(&item.points, item.pressures.as_deref(), item.stroke_width, ink);
    }
    let ribbon = path_ribbon(item);
    if !ribbon.is_empty() {
        vec![ribbon]
    } else if item.highlighter {
        highlighter_outline(centerlines, item.stroke_width as f32)
    } else {
        Vec::new()
    }
}

fn inset_box(w: f64, h: f64, ix: f64, iy: f64) -> [f64; 4] {
    let ix = ix.clamp(0.0, w * 0.45);
    let iy = iy.clamp(0.0, h * 0.45);
    [ix, iy, (w - 2.0 * ix).max(0.0), (h - 2.0 * iy).max(0.0)]
}

/// Return the inset `[x, y, w, h]` rectangle inside a shape for laying out text so text stays clear
/// of strokes, rounded corners, ellipse curvature, and star/polygon valleys.
pub fn shape_text_box(node: &Node) -> [f64; 4] {
    let w = node.width.max(0.0);
    let h = node.height.max(0.0);
    let half_stroke = if node.stroke_width.is_finite() && node.stroke_width > 0.0 {
        node.stroke_width * 0.5
    } else {
        0.0
    };
    let corner_factor = 1.0 - FRAC_1_SQRT_2;

    match resolved_shape(node) {
        ShapeKind::Rectangle => inset_box(w, h, half_stroke, half_stroke),
        ShapeKind::RoundedRect => {
            let r = effective_corner_radius(node);
            let pad = r * corner_factor + half_stroke;
            inset_box(w, h, pad, pad)
        }
        ShapeKind::SpeechBubble => {
            let r = effective_speech_bubble_radius(w, h);
            let pad = r * corner_factor + half_stroke;
            inset_box(w, h, pad, pad)
        }
        ShapeKind::Ellipse => {
            let ix = w * 0.5 * corner_factor + half_stroke;
            let iy = h * 0.5 * corner_factor + half_stroke;
            inset_box(w, h, ix, iy)
        }
        ShapeKind::Polygon => {
            let n = f64::from(effective_polygon_points(node));
            let k = (PI / n).cos() * FRAC_1_SQRT_2;
            let ix = w * 0.5 * (1.0 - k) + half_stroke;
            let iy = h * 0.5 * (1.0 - k) + half_stroke;
            inset_box(w, h, ix, iy)
        }
        ShapeKind::Star => {
            let k = effective_star_ratio(node) * FRAC_1_SQRT_2;
            let ix = w * 0.5 * (1.0 - k) + half_stroke;
            let iy = h * 0.5 * (1.0 - k) + half_stroke;
            inset_box(w, h, ix, iy)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape_node(kind: Kind, shape: Option<ShapeKind>, w: f64, h: f64) -> Node {
        let mut node: Node = serde_json::from_value(serde_json::json!({
            "id": "n1",
            "kind": kind,
            "x": 0.0,
            "y": 0.0,
            "width": w,
            "height": h,
            "rotation": 0.0,
            "opacity": 1.0,
            "z": 1.0,
            "locked": false,
            "name": "",
            "fill": "#ffffff",
            "stroke": "#111111",
            "strokeWidth": 2.0,
            "text": "",
            "fontSize": 16.0,
            "points": [],
            "asset": null,
            "url": null,
            "comment": ""
        }))
        .expect("shape node fixture");
        node.shape = shape;
        node
    }

    fn bbox(pts: &[[f32; 2]]) -> [f32; 4] {
        let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
        let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for &[x, y] in pts {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        [min_x, min_y, max_x, max_y]
    }

    fn signed_area(pts: &[[f32; 2]]) -> f64 {
        let mut sum = 0.0;
        for i in 0..pts.len() {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            sum += f64::from(a[0]) * f64::from(b[1]) - f64::from(b[0]) * f64::from(a[1]);
        }
        sum * 0.5
    }

    #[test]
    fn shape_outlines_vertex_counts_and_bounding_boxes() {
        let rect = shape_outline(&shape_node(Kind::Rectangle, Some(ShapeKind::Rectangle), 200.0, 120.0));
        assert_eq!(rect.len(), 1);
        assert_eq!(rect[0].len(), 4);
        assert_eq!(bbox(&rect[0]), [0.0, 0.0, 200.0, 120.0]);

        let rr = shape_outline(&shape_node(Kind::Rectangle, Some(ShapeKind::RoundedRect), 200.0, 120.0));
        assert_eq!(rr.len(), 1);
        assert_eq!(rr[0].len(), (CORNER_ARC_SEGMENTS + 1) * 4);
        let bb = bbox(&rr[0]);
        assert!((bb[0]).abs() < 1e-3 && (bb[1]).abs() < 1e-3);
        assert!((bb[2] - 200.0).abs() < 1e-3 && (bb[3] - 120.0).abs() < 1e-3);

        let mut sharp_rr = shape_node(Kind::Rectangle, Some(ShapeKind::RoundedRect), 200.0, 120.0);
        sharp_rr.corner_radius = Some(0.0);
        assert_eq!(shape_outline(&sharp_rr)[0].len(), 4);

        let ellipse = shape_outline(&shape_node(Kind::Ellipse, Some(ShapeKind::Ellipse), 180.0, 100.0));
        assert_eq!(ellipse.len(), 1);
        assert_eq!(ellipse[0].len(), ELLIPSE_SEGMENTS);
        let bb = bbox(&ellipse[0]);
        assert!((bb[0]).abs() < 1e-3 && (bb[1]).abs() < 1e-3);
        assert!((bb[2] - 180.0).abs() < 1e-3 && (bb[3] - 100.0).abs() < 1e-3);

        let bubble = shape_outline(&shape_node(Kind::Rectangle, Some(ShapeKind::SpeechBubble), 200.0, 100.0));
        assert_eq!(bubble.len(), 1);
        let bb = bbox(&bubble[0]);
        assert!((bb[0]).abs() < 1e-3 && (bb[1]).abs() < 1e-3);
        assert!((bb[2] - 200.0).abs() < 1e-3 && (bb[3] - 125.0).abs() < 1e-3);

        let star = shape_outline(&shape_node(Kind::Rectangle, Some(ShapeKind::Star), 160.0, 160.0));
        assert_eq!(star[0].len(), 10);
        assert!((star[0][0][0] - 80.0).abs() < 1e-3 && star[0][0][1].abs() < 1e-3, "star top point upright");
        let bb = bbox(&star[0]);
        assert!(bb[0] >= -1e-3 && bb[1] >= -1e-3 && bb[2] <= 160.0 + 1e-3 && bb[3] <= 160.0 + 1e-3);

        let poly = shape_outline(&shape_node(Kind::Rectangle, Some(ShapeKind::Polygon), 160.0, 120.0));
        assert_eq!(poly[0].len(), 6);
        assert!((poly[0][0][0] - 80.0).abs() < 1e-3 && poly[0][0][1].abs() < 1e-3, "polygon top point upright");
        let bb = bbox(&poly[0]);
        assert!(bb[0] >= -1e-3 && bb[1] >= -1e-3 && bb[2] <= 160.0 + 1e-3 && bb[3] <= 120.0 + 1e-3);
    }

    #[test]
    fn speech_bubble_tail_attaches_to_all_four_edges() {
        let (w, h) = (1800.0, 1200.0);
        let r = effective_speech_bubble_radius(w, h) as f32;
        let cases: [([f64; 2], &str); 4] = [
            ([0.5, -0.35], "top"),
            ([1.3, 0.5], "right"),
            ([0.25, 1.25], "bottom"),
            ([-0.3, 0.55], "left"),
        ];

        for (tail, label) in cases {
            let mut node = shape_node(Kind::Rectangle, Some(ShapeKind::SpeechBubble), w, h);
            node.tail = Some(tail);
            let pts = &shape_outline(&node)[0];
            let expected_tip = [(tail[0] * w) as f32, (tail[1] * h) as f32];
            let tip_idx = pts
                .iter()
                .position(|&p| dist(p, expected_tip) < 1e-3)
                .unwrap_or_else(|| panic!("missing tail tip on {label} edge"));
            let prev = pts[(tip_idx + pts.len() - 1) % pts.len()];
            let next = pts[(tip_idx + 1) % pts.len()];
            let base_width = dist(prev, next);
            assert!(((h * 0.20) as f32..=(h * 0.25) as f32).contains(&base_width),
                "{label} wedge base is too narrow or wide: {base_width}");

            match label {
                "top" => {
                    assert!(prev[1].abs() < 1e-3 && next[1].abs() < 1e-3);
                    assert!(prev[0] >= r - 1e-3 && next[0] <= w as f32 - r + 1e-3 && prev[0] < next[0]);
                }
                "right" => {
                    assert!((prev[0] - w as f32).abs() < 1e-3 && (next[0] - w as f32).abs() < 1e-3);
                    assert!(prev[1] >= r - 1e-3 && next[1] <= h as f32 - r + 1e-3 && prev[1] < next[1]);
                }
                "bottom" => {
                    assert!((prev[1] - h as f32).abs() < 1e-3 && (next[1] - h as f32).abs() < 1e-3);
                    assert!(next[0] >= r - 1e-3 && prev[0] <= w as f32 - r + 1e-3 && prev[0] > next[0]);
                }
                "left" => {
                    assert!(prev[0].abs() < 1e-3 && next[0].abs() < 1e-3);
                    assert!(next[1] >= r - 1e-3 && prev[1] <= h as f32 - r + 1e-3 && prev[1] > next[1]);
                }
                _ => unreachable!(),
            }
            assert!(signed_area(pts) > 0.0, "{label} speech bubble must remain clockwise (Y-down)");
        }
    }

    #[test]
    fn star_and_polygon_point_counts_3_to_24_and_clamping() {
        for n in 3u8..=24 {
            let mut star = shape_node(Kind::Rectangle, Some(ShapeKind::Star), 100.0, 100.0);
            star.shape_points = Some(n);
            star.shape_ratio = Some(0.4);
            let s_pts = &shape_outline(&star)[0];
            assert_eq!(s_pts.len(), 2 * usize::from(n));
            for (k, &p) in s_pts.iter().enumerate() {
                let r = (p[0] - 50.0).hypot(p[1] - 50.0);
                let expected = if k % 2 == 0 { 50.0 } else { 20.0 };
                assert!((r - expected).abs() < 1e-3, "star n={n} k={k}: r={r}");
            }

            let mut poly = shape_node(Kind::Rectangle, Some(ShapeKind::Polygon), 100.0, 100.0);
            poly.shape_points = Some(n);
            let p_pts = &shape_outline(&poly)[0];
            assert_eq!(p_pts.len(), usize::from(n));
            for &p in p_pts {
                let r = (p[0] - 50.0).hypot(p[1] - 50.0);
                assert!((r - 50.0).abs() < 1e-3, "polygon n={n}: r={r}");
            }
        }

        // Clamping out-of-range point counts and inner ratio.
        let mut low = shape_node(Kind::Rectangle, Some(ShapeKind::Star), 100.0, 100.0);
        low.shape_points = Some(1);
        low.shape_ratio = Some(0.01);
        let low_pts = &shape_outline(&low)[0];
        assert_eq!(low_pts.len(), 6);
        assert!(((low_pts[1][0] - 50.0).hypot(low_pts[1][1] - 50.0) - 5.0).abs() < 1e-3);

        let mut high = shape_node(Kind::Rectangle, Some(ShapeKind::Polygon), 100.0, 100.0);
        high.shape_points = Some(99);
        assert_eq!(shape_outline(&high)[0].len(), 24);
    }

    #[test]
    fn param_handles_position_and_drag_round_trip() {
        // RoundedRect corner radius handle
        let mut rr = shape_node(Kind::Rectangle, Some(ShapeKind::RoundedRect), 200.0, 80.0);
        assert_eq!(shape_param_handle(&rr), Some((ParamHandleKind::CornerRadius, [16.0, 0.0])));
        apply_param_handle_drag(&mut rr, ParamHandleKind::CornerRadius, [30.0, 5.0]);
        assert_eq!(rr.corner_radius, Some(30.0));
        assert_eq!(shape_param_handle(&rr), Some((ParamHandleKind::CornerRadius, [30.0, 0.0])));
        apply_param_handle_drag(&mut rr, ParamHandleKind::CornerRadius, [500.0, 0.0]);
        assert_eq!(rr.corner_radius, Some(40.0), "clamped to min(w,h)/2");

        // SpeechBubble tail tip handle (including external coords and clamping)
        let mut sb = shape_node(Kind::Rectangle, Some(ShapeKind::SpeechBubble), 200.0, 100.0);
        assert_eq!(shape_param_handle(&sb), Some((ParamHandleKind::TailTip, [50.0, 125.0])));
        apply_param_handle_drag(&mut sb, ParamHandleKind::TailTip, [260.0, -50.0]);
        assert_eq!(sb.tail, Some([1.3, -0.5]));
        assert_eq!(shape_param_handle(&sb), Some((ParamHandleKind::TailTip, [260.0, -50.0])));
        apply_param_handle_drag(&mut sb, ParamHandleKind::TailTip, [10_000.0, -10_000.0]);
        assert_eq!(sb.tail, Some([4.0, -3.0]));

        // Star inner vertex handle
        let mut star = shape_node(Kind::Rectangle, Some(ShapeKind::Star), 100.0, 100.0);
        let Some((ParamHandleKind::StarInner, pt)) = shape_param_handle(&star) else {
            panic!("expected star inner handle");
        };
        let outline = &shape_outline(&star)[0];
        assert!((pt[0] - f64::from(outline[1][0])).abs() < 1e-4);
        assert!((pt[1] - f64::from(outline[1][1])).abs() < 1e-4);
        apply_param_handle_drag(&mut star, ParamHandleKind::StarInner, pt);
        assert!((star.shape_ratio.unwrap() - DEFAULT_STAR_RATIO).abs() < 1e-6);
        apply_param_handle_drag(&mut star, ParamHandleKind::StarInner, [50.0, 50.0]);
        assert_eq!(star.shape_ratio, Some(0.1), "clamps at minimum inner ratio");

        // Shapes without parametric handles
        assert!(shape_param_handle(&shape_node(Kind::Rectangle, Some(ShapeKind::Rectangle), 100.0, 100.0)).is_none());
        assert!(shape_param_handle(&shape_node(Kind::Ellipse, Some(ShapeKind::Ellipse), 100.0, 100.0)).is_none());
        assert!(shape_param_handle(&shape_node(Kind::Rectangle, Some(ShapeKind::Polygon), 100.0, 100.0)).is_none());
        assert!(shape_param_handle(&shape_node(Kind::Path, None, 100.0, 100.0)).is_none());
    }

    #[test]
    fn expand_stroke_style_solid_dashed_dotted() {
        let line = vec![vec![[0.0, 0.0], [100.0, 0.0]]];

        // Solid passes through unchanged.
        assert_eq!(expand_stroke_style(&line, StrokeStyle::Solid, 2.0, "id", false), line);

        // Dashed open line: width=2 => dash=6, gap=4, period=10 => 10 dashes across 100 units.
        let dashed = expand_stroke_style(&line, StrokeStyle::Dashed, 2.0, "id", false);
        assert_eq!(dashed.len(), 10);
        for seg in &dashed {
            let len: f32 = seg.windows(2).map(|w| dist(w[0], w[1])).sum();
            assert!((len - 6.0).abs() < 1e-3, "expected dash length 6, got {len}");
        }

        // Dashed closed loop adjusts period so all dashes have identical length (no runt dash).
        let rect = vec![vec![[0.0, 0.0], [53.0, 0.0], [53.0, 50.0], [0.0, 50.0]]];
        let closed_dashed = expand_stroke_style(&rect, StrokeStyle::Dashed, 2.0, "id", true);
        assert!(closed_dashed.len() >= 10);
        let first_len: f32 = closed_dashed[0].windows(2).map(|w| dist(w[0], w[1])).sum();
        for seg in &closed_dashed {
            let len: f32 = seg.windows(2).map(|w| dist(w[0], w[1])).sum();
            assert!((len - first_len).abs() < 1e-2, "closed loop dash lengths must match: {len} vs {first_len}");
        }

        // Dotted open line: width=2 => dot=2.0, gap=4.0, period=6.0.
        let dotted = expand_stroke_style(&line, StrokeStyle::Dotted, 2.0, "id", false);
        assert!(dotted.len() >= 16);
        let dot0_len: f32 = dotted[0].windows(2).map(|w| dist(w[0], w[1])).sum();
        assert!((dot0_len - 2.0).abs() < 1e-3, "expected dot length 2, got {dot0_len}");
    }

    #[test]
    fn sketchy_stroke_is_deterministic_subdivided_and_bounded() {
        let line = vec![vec![[0.0, 0.0], [100.0, 0.0]]];
        let a = expand_stroke_style(&line, StrokeStyle::Sketchy, 4.0, "item-42", false);
        let b = expand_stroke_style(&line, StrokeStyle::Sketchy, 4.0, "item-42", false);
        let c = expand_stroke_style(&line, StrokeStyle::Sketchy, 4.0, "item-99", false);

        assert_eq!(a, b, "Sketchy must be bit-for-bit deterministic for the same seed ID");
        assert_ne!(a, c, "Different seed IDs must produce distinct Sketchy strokes");
        assert_eq!(a.len(), 2, "single open line yields 2 offset passes");

        let amp = (4.0f32 * 0.35).clamp(0.6, 3.5);
        for pass in &a {
            // 100 units subdivided at <= 16 units => ceil(100/16) = 7 segments => 8 vertices.
            assert_eq!(pass.len(), 8);
            for &[x, y] in pass {
                assert!(y.abs() <= amp + 1e-4, "normal offset {y} exceeds amp {amp}");
                assert!(x >= -SKETCHY_CORNER_OVERSHOOT - 1e-3 && x <= 100.0 + SKETCHY_CORNER_OVERSHOOT + 1e-3);
            }
        }

        // Closed rectangle splits at its 4 sharp corners into 2 passes × 4 edges.
        let rect = shape_outline(&shape_node(Kind::Rectangle, Some(ShapeKind::Rectangle), 100.0, 60.0));
        let sketchy_rect = expand_stroke_style(&rect, StrokeStyle::Sketchy, 2.0, "rect-1", true);
        let sketchy_rect_again = expand_stroke_style(&rect, StrokeStyle::Sketchy, 2.0, "rect-1", true);
        assert_eq!(sketchy_rect, sketchy_rect_again);
        assert_eq!(sketchy_rect.len(), 8);
    }

    #[test]
    fn shape_text_box_insets_every_shape_within_bounds() {
        let (w, h) = (200.0, 120.0);
        let shapes = [
            (Kind::Rectangle, ShapeKind::Rectangle),
            (Kind::Rectangle, ShapeKind::RoundedRect),
            (Kind::Ellipse, ShapeKind::Ellipse),
            (Kind::Rectangle, ShapeKind::SpeechBubble),
            (Kind::Rectangle, ShapeKind::Star),
            (Kind::Rectangle, ShapeKind::Polygon),
        ];

        let mut boxes = Vec::new();
        for (kind, sk) in shapes {
            let node = shape_node(kind, Some(sk), w, h);
            let b = shape_text_box(&node);
            assert!(b[0] >= 0.0 && b[1] >= 0.0 && b[2] > 0.0 && b[3] > 0.0, "{sk:?}: {b:?}");
            assert!(b[0] + b[2] <= w + 1e-9 && b[1] + b[3] <= h + 1e-9, "{sk:?}: {b:?}");
            assert!(((b[0] + b[2] * 0.5) - w * 0.5).abs() < 1e-6, "{sk:?} horizontally centered");
            assert!(((b[1] + b[3] * 0.5) - h * 0.5).abs() < 1e-6, "{sk:?} vertically centered");
            boxes.push((sk, b));
        }

        let rect_w = boxes[0].1[2];
        let rr_w = boxes[1].1[2];
        let ellipse_w = boxes[2].1[2];
        let star_w = boxes[4].1[2];
        let poly_w = boxes[5].1[2];
        assert!(rr_w < rect_w, "rounded corners inset text further than sharp rectangle");
        assert!(ellipse_w < rr_w, "ellipse inscribes tighter text box than rounded rect");
        assert!(poly_w < ellipse_w, "hexagon inscribes tighter than ellipse");
        assert!(star_w < poly_w, "star core inscribes tighter than hexagon");
    }

    #[test]
    fn non_finite_and_extreme_coords_never_hang_or_panic() {
        // effective_tail clamps out-of-range finite coords to validate() range [-3.0, 4.0].
        let mut extreme = shape_node(Kind::Rectangle, Some(ShapeKind::SpeechBubble), 200.0, 100.0);
        extreme.tail = Some([1e40, -1e40]);
        assert_eq!(effective_tail(&extreme), [4.0, -3.0]);
        let outline = shape_outline(&extreme);
        assert!(outline[0].iter().all(|p| p[0].is_finite() && p[1].is_finite()));

        // Non-finite and overflowing-distance vertices in Dashed, Dotted, and Sketchy.
        let bad_cases = [
            vec![vec![[0.0, 0.0], [f32::INFINITY, 0.0]]],
            vec![vec![[0.0, 0.0], [f32::NAN, 10.0], [20.0, 0.0]]],
            vec![vec![[0.0, 0.0], [3e38, 0.0], [-3e38, 0.0]]],
            vec![vec![[0.0, 0.0], [3e19, 0.0]]],
        ];
        for paths in &bad_cases {
            for style in [StrokeStyle::Dashed, StrokeStyle::Dotted, StrokeStyle::Sketchy] {
                for closed in [false, true] {
                    let res = expand_stroke_style(paths, style, 2.0, "bad-id", closed);
                    for sub in &res {
                        assert!(sub.iter().all(|p| p[0].is_finite() && p[1].is_finite()));
                    }
                }
            }
        }
    }

    #[test]
    fn sketchy_smooth_closed_shapes_close_seam_without_corner_overshoot() {
        let width = 10.0f32;
        let amp = (width * 0.35).clamp(0.6, 3.5);

        let ellipse = shape_outline(&shape_node(Kind::Ellipse, Some(ShapeKind::Ellipse), 180.0, 100.0));
        let sketchy_ellipse = expand_stroke_style(&ellipse, StrokeStyle::Sketchy, width, "ell-1", true);
        assert_eq!(sketchy_ellipse.len(), 2, "smooth closed ellipse emits 2 closed passes");
        for pass in &sketchy_ellipse {
            assert_eq!(pass.first(), pass.last(), "smooth loop pass must close exactly at seam");
            // Seam is at [180.0, 50.0] with vertical tangent (0, 1) and horizontal normal (-1, 0):
            // no corner overshoot in y and radial offset bounded by amp.
            let p0 = pass[0];
            assert!((p0[1] - 50.0).abs() <= 1e-3, "no tangent corner overshoot at ellipse seam: {p0:?}");
            assert!((p0[0] - 180.0).abs() <= amp + 1e-3, "normal offset bounded by amp: {p0:?}");
        }

        let rr = shape_outline(&shape_node(Kind::Rectangle, Some(ShapeKind::RoundedRect), 200.0, 120.0));
        let sketchy_rr = expand_stroke_style(&rr, StrokeStyle::Sketchy, width, "rr-1", true);
        assert_eq!(sketchy_rr.len(), 2, "smooth closed rounded rect emits 2 closed passes");
        for pass in &sketchy_rr {
            assert_eq!(pass.first(), pass.last(), "rounded rect pass must close exactly at seam");
            // Seam starts at top-right arc entry [184, 0]; displacement must be purely normal
            // (bounded by amp, with no tangent corner overshoot).
            let p0 = pass[0];
            assert!(dist(p0, [184.0, 0.0]) <= amp + 1e-3, "seam offset exceeds amp: {p0:?}");
            // Verify smooth step across seam (no 2*amp radial jump).
            let prev_pt = pass[pass.len() - 2];
            assert!(dist(prev_pt, p0) <= SKETCHY_MAX_SEG_LEN + amp + 1e-2);
        }
    }

    #[test]
    fn sketchy_closed_path_pops_closing_vertex_within_one_unit() {
        // Endpoint [0.2, 0.2] is ~0.28 units from [0.0, 0.0] (<= 1.0, matching Node::is_closed_path()).
        let tri = vec![vec![[0.0, 0.0], [50.0, 0.0], [50.0, 50.0], [0.2, 0.2]]];
        let sketchy = expand_stroke_style(&tri, StrokeStyle::Sketchy, 2.0, "tri-1", true);
        // 3 sharp corners -> 3 chains × 2 passes = 6 strokes (no spurious 4th chain for 0.28-unit chord).
        assert_eq!(sketchy.len(), 6);
    }

    #[test]
    fn subdivide_chain_boundary_epsilon_prevents_spurious_split() {
        let exact = subdivide_chain(&[[0.0, 0.0], [16.0, 0.0]]);
        let plus_ulp = subdivide_chain(&[[0.0, 0.0], [16.000002, 0.0]]);
        assert_eq!(exact.len(), 2);
        assert_eq!(plus_ulp.len(), 2);
    }

    #[test]
    fn speech_bubble_tail_inside_or_on_edge_omits_tail_excursion() {
        let (w, h) = (200.0, 100.0);
        // Tail collinear on bottom edge beyond corner arc [0.95, 1.0] must not fold back.
        let mut on_edge = shape_node(Kind::Rectangle, Some(ShapeKind::SpeechBubble), w, h);
        on_edge.tail = Some([0.95, 1.0]);
        assert!(speech_bubble_tail_triangle(&on_edge).is_none());
        let on_edge_pts = &shape_outline(&on_edge)[0];
        assert!(on_edge_pts.iter().all(|p| p[0] >= -1e-3 && p[0] <= w as f32 + 1e-3 && p[1] >= -1e-3 && p[1] <= h as f32 + 1e-3));
        assert!(on_edge_pts.iter().all(|p| (p[0] - 190.0).abs() > 1e-2 || (p[1] - 100.0).abs() > 1e-2));

        // Tail inside the bubble body [0.5, 0.8] must not cut an inward notch.
        let mut inside = shape_node(Kind::Rectangle, Some(ShapeKind::SpeechBubble), w, h);
        inside.tail = Some([0.5, 0.8]);
        assert!(speech_bubble_tail_triangle(&inside).is_none());
        let inside_pts = &shape_outline(&inside)[0];
        assert_eq!(inside_pts.len(), on_edge_pts.len());
        assert!(inside_pts.iter().all(|p| dist(*p, [100.0, 80.0]) > 1.0));
        assert!(signed_area(inside_pts) > 0.0);
    }
}


#[cfg(test)]
mod wave_b_tests {
    use super::*;

    #[test]
    fn open_path_ink_bounds_cover_stroke_and_arrowheads() {
        let mut highlighter = crate::library::item("h1", Kind::Path, 10., 20.);
        highlighter.width = 300.;
        highlighter.height = 1.;
        highlighter.points = vec![[0., 0.], [300., 0.]];
        highlighter.stroke = "#ffd64f".into();
        highlighter.stroke_width = 22.;
        highlighter.highlighter = true;
        // Half the 22 px stroke on every side, not the 1 px centreline box.
        assert_eq!(ink_bounds(&highlighter), [-11., -11., 322., 23.]);

        // A straight arrow's wings sweep wider than its stroke.
        let mut arrow = highlighter.clone();
        arrow.highlighter = false;
        arrow.stroke_width = 4.;
        arrow.end_head = Some(ref_editor::LineEnd::Arrow);
        let wing = crate::heads::size(4.) * 0.5f64.sin();
        let [_, top, _, height] = ink_bounds(&arrow);
        assert!((top - (-wing - 2.)).abs() < 1e-9, "top={top}");
        assert!((height - 2. * (wing + 2.)).abs() < 1e-9, "height={height}");

        // Closed paths and every other kind keep their own box.
        let mut rect = crate::library::item("r1", Kind::Rectangle, 0., 0.);
        rect.stroke_width = 22.;
        assert_eq!(ink_bounds(&rect), [0., 0., 240., 160.]);
        let mut closed = highlighter.clone();
        closed.highlighter = false;
        closed.points = vec![[0., 0.], [300., 0.], [300., 1.], [0., 0.]];
        assert!(closed.is_closed_path());
        assert_eq!(ink_bounds(&closed), [0., 0., 300., 1.]);
        assert!(!is_open_path(&closed));
    }

    #[test]
    fn pressure_ribbon_is_closed_and_follows_pressure() {
        let outline = pressure_ribbon(&[[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]], &[0, 128, 255], 10.0);
        assert_eq!(outline.first(), outline.last());
        assert_eq!(outline.len(), 7);
        let low = (outline[0][1] - outline[5][1]).abs();
        let high = (outline[2][1] - outline[3][1]).abs();
        assert_eq!(low, 1.5);
        assert!((outline[1][1] - outline[4][1] - 5.766_667).abs() < 1e-5);
        assert_eq!(high, 10.0);
        assert!(pressure_ribbon(&[[0.0, 0.0]], &[128], 10.0).is_empty());
        assert!(pressure_ribbon(&[[0.0, 0.0], [1.0, 0.0]], &[128], 10.0).is_empty());
    }
    #[test]
    fn highlighter_alpha_is_translucent_and_clamped() {
        assert_eq!(highlighter_alpha(0.2), 0.2);
        assert_eq!(highlighter_alpha(1.0), 0.45);
        assert_eq!(highlighter_alpha(-1.0), 0.0);
        assert_eq!(highlighter_alpha(f64::NAN), 0.0);
    }

    #[test]
    fn connector_endpoints_clip_rect_rounded_ellipse_rotated_and_parametric_shapes() {
        let mk = |id: &str, kind: Kind, shape: Option<ShapeKind>, x: f64, y: f64, w: f64, h: f64| {
            let mut n: Node = serde_json::from_value(serde_json::json!({
                "id": id, "kind": kind, "x": x, "y": y, "width": w, "height": h,
                "rotation": 0.0, "opacity": 1.0, "z": 1.0, "locked": false, "name": "",
                "fill": "#ffffff", "stroke": "#111111", "strokeWidth": 0.0, "text": "",
                "fontSize": 16.0, "points": [], "asset": null, "url": null, "comment": ""
            }))
            .unwrap();
            n.shape = shape;
            n
        };

        // 1. Axis-aligned rectangles: endpoints sit 4px outside each edge.
        let r1 = mk("r1", Kind::Rectangle, Some(ShapeKind::Rectangle), 0., 0., 200., 100.);
        let r2 = mk("r2", Kind::Rectangle, Some(ShapeKind::Rectangle), 400., 0., 200., 100.);
        let (a, b) = resolve_connector_endpoints(&r1, &r2, CONNECTOR_GAP_PX);
        assert!((a[0] - 204.).abs() < 1e-6 && (a[1] - 50.).abs() < 1e-6, "a={a:?}");
        assert!((b[0] - 396.).abs() < 1e-6 && (b[1] - 50.).abs() < 1e-6, "b={b:?}");

        // 2. Rounded rectangle diagonal clips closer to centre than sharp corner.
        let mut rr = mk("rr", Kind::Rectangle, Some(ShapeKind::RoundedRect), 0., 0., 100., 100.);
        rr.corner_radius = Some(30.);
        let diag_target = mk("dt", Kind::Rectangle, Some(ShapeKind::Rectangle), 300., 300., 100., 100.);
        let d_sharp = connector_boundary_distance(&mk("sq", Kind::Rectangle, Some(ShapeKind::Rectangle), 0., 0., 100., 100.), [1., 1.]);
        let d_round = connector_boundary_distance(&rr, [1., 1.]);
        assert!(d_round < d_sharp - 8., "rounded corner {d_round} must sit inside sharp corner {d_sharp}");
        let (ra, _) = resolve_connector_endpoints(&rr, &diag_target, CONNECTOR_GAP_PX);
        let dist_from_center = (ra[0] - 50.).hypot(ra[1] - 50.);
        assert!((dist_from_center - (d_round + CONNECTOR_GAP_PX)).abs() < 1e-6);

        // 3. Ellipse diagonal hits exact ellipse radius (x/rx)^2 + (y/ry)^2 = 1 + gap.
        let ell = mk("e", Kind::Ellipse, Some(ShapeKind::Ellipse), 0., 0., 200., 100.);
        let (ea, _) = resolve_connector_endpoints(&ell, &diag_target, CONNECTOR_GAP_PX);
        let dir: [f64; 2] = [350. - 100., 350. - 50.];
        let u = [dir[0] / dir[0].hypot(dir[1]), dir[1] / dir[0].hypot(dir[1])];
        let on_ell = [ea[0] - u[0] * CONNECTOR_GAP_PX - 100., ea[1] - u[1] * CONNECTOR_GAP_PX - 50.];
        let eq = (on_ell[0] / 100.).powi(2) + (on_ell[1] / 50.).powi(2);
        assert!((eq - 1.0).abs() < 1e-6, "ellipse boundary equation={eq}");

        // 4. Rotated 45° rectangle: horizontal ray exits at rotated corner distance sqrt(50^2+50^2) = 50*sqrt(2).
        let mut rot = mk("rot", Kind::Rectangle, Some(ShapeKind::Rectangle), 0., 0., 100., 100.);
        rot.rotation = 45.;
        let d_rot = connector_boundary_distance(&rot, [1., 0.]);
        assert!((d_rot - 50. * 2f64.sqrt()).abs() < 1e-6, "d_rot={d_rot}");

        // 5. Parametric shapes: Star valley sits inside bounding box; SpeechBubble tail extends beyond box.
        let star = mk("st", Kind::Rectangle, Some(ShapeKind::Star), 0., 0., 100., 100.);
        let d_star_top = connector_boundary_distance(&star, [0., -1.]);
        assert!((d_star_top - 50.).abs() < 1e-3, "star top tip at 50: {d_star_top}");
        let d_star_bottom = connector_boundary_distance(&star, [0., 1.]);
        assert!((d_star_bottom - 50. * DEFAULT_STAR_RATIO).abs() < 1e-2, "star bottom valley: {d_star_bottom}");

        let mut bubble = mk("sb", Kind::Rectangle, Some(ShapeKind::SpeechBubble), 0., 0., 200., 100.);
        bubble.tail = Some([0.5, 1.5]); // tail tip at [100, 150], distance 100 below center [100, 50]
        let d_bubble_tail = connector_boundary_distance(&bubble, [0., 1.]);
        assert!((d_bubble_tail - 100.).abs() < 1e-2, "ray through bubble tail exits at tip: {d_bubble_tail}");

        // 6. Image/Note/Frame use their box; overlapping shapes collapse cleanly with no stray arrowhead.
        let img = mk("im", Kind::Image, None, 0., 0., 200., 100.);
        let frame = mk("fr", Kind::Frame, None, 400., 0., 200., 100.);
        let (ia, fb) = resolve_connector_endpoints(&img, &frame, CONNECTOR_GAP_PX);
        assert!((ia[0] - 204.).abs() < 1e-6 && (fb[0] - 396.).abs() < 1e-6);

        let overlap_b = mk("ov", Kind::Rectangle, Some(ShapeKind::Rectangle), 50., 0., 200., 100.);
        let (oa, ob) = resolve_connector_endpoints(&r1, &overlap_b, CONNECTOR_GAP_PX);
        assert_eq!(oa, ob, "overlapping shapes collapse without crossing");
        let mut conn = mk("c", Kind::Connector, None, 0., 0., 1., 1.);
        conn.stroke_width = 2.;
        set_connector_segment(&mut conn, oa, ob);
        assert!(crate::heads::shapes(&conn).is_empty(), "collapsed connector draws no stray arrowhead");
    }
}
