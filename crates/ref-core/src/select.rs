//! Hit testing, marquee intersection, resize handles, and edge/corner rotate zones.
use crate::camera::Camera;
use ref_editor::{Kind, Node};
use std::collections::HashSet;

/// Hit radius for corner resize handles in screen pixels.
const CORNER_HANDLE_RADIUS: f64 = 8.0;
/// Hit radius for edge-midpoint resize handles in screen pixels (covers the 8x8 square).
const EDGE_HANDLE_RADIUS: f64 = 6.0;
/// Hit radius for corner, edge, and rotate handles on coarse (touch) pointers (44 px target).
const COARSE_HANDLE_RADIUS: f64 = 22.0;
/// Default drawn square handle side length in screen pixels (fine pointer).
const FINE_HANDLE_DRAWN_SIZE: f32 = 8.0;
/// Drawn square handle side length in screen pixels on coarse (touch) pointers.
const COARSE_HANDLE_DRAWN_SIZE: f32 = 12.0;
/// Outward distance in screen pixels from the top edge midpoint to an explicit coarse rotate handle.
pub const ROTATE_HANDLE_OFFSET: f64 = 28.0;

/// Screen-pixel handle sizing and rotate-handle visibility derived from pointer coarseness.
///
/// Contract (spec 6.3, E2, E5):
/// - Fine pointer (`coarse == false`, desktop default): corner `hit_radius = 8.0`,
///   `edge_hit_radius = 6.0`, `drawn_size = 8.0`, `rotate_handle = false`.
/// - Coarse pointer (`coarse == true`): `hit_radius = 22.0` (44 px target),
///   `edge_hit_radius = 22.0`, `drawn_size = 12.0`, `rotate_handle = true` positioned
///   `rotate_offset` screen pixels outward from the top edge midpoint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandleMetrics {
    /// Corner resize handle hit radius in screen pixels.
    pub hit_radius: f64,
    /// Edge-midpoint resize handle hit radius in screen pixels.
    pub edge_hit_radius: f64,
    /// Drawn square handle side length in screen pixels.
    pub drawn_size: f32,
    /// Whether an explicit rotate handle is shown and hit-tested above the top edge midpoint.
    pub rotate_handle: bool,
    /// Outward screen-pixel distance from the top edge midpoint to the explicit rotate handle centre.
    pub rotate_offset: f64,
}

impl HandleMetrics {
    /// Scale the hit radii by `gizmoHandleSize` (`scale` 1.0 = default); 0 disables hits (`gizmoEnabled` off).
    pub fn with_hit_scale(self, scale: f64) -> Self {
        Self {
            hit_radius: self.hit_radius * scale,
            edge_hit_radius: self.edge_hit_radius * scale,
            rotate_handle: self.rotate_handle && scale > 0.,
            ..self
        }
    }
}

/// Return resize and rotate handle metrics for the given pointer coarseness.
pub const fn handle_metrics(coarse: bool) -> HandleMetrics {
    if coarse {
        HandleMetrics {
            hit_radius: COARSE_HANDLE_RADIUS,
            edge_hit_radius: COARSE_HANDLE_RADIUS,
            drawn_size: COARSE_HANDLE_DRAWN_SIZE,
            rotate_handle: true,
            rotate_offset: ROTATE_HANDLE_OFFSET,
        }
    } else {
        HandleMetrics {
            hit_radius: CORNER_HANDLE_RADIUS,
            edge_hit_radius: EDGE_HANDLE_RADIUS,
            drawn_size: FINE_HANDLE_DRAWN_SIZE,
            rotate_handle: false,
            rotate_offset: ROTATE_HANDLE_OFFSET,
        }
    }
}
/// Outward distance from an edge midpoint where its rotate zone starts, in screen pixels.
const ROTATE_ZONE_INNER: f64 = 6.0;
/// Depth of each rotate zone outward along the edge normal, in screen pixels.
const ROTATE_ZONE_DEPTH: f64 = 16.0;
/// Maximum half-width of each rotate zone along its edge tangent, in screen pixels (32 px wide).
const ROTATE_ZONE_HALF_WIDTH: f64 = 16.0;
/// Minimum half-width of each rotate zone along its edge tangent for small items, in screen pixels.
const ROTATE_ZONE_MIN_HALF_WIDTH: f64 = 8.0;
/// Outward distance along a corner diagonal where its rotate zone starts, in screen pixels.
const CORNER_ROTATE_INNER: f64 = 6.0;
/// Depth of each corner rotate zone outward along the corner diagonal, in screen pixels.
const CORNER_ROTATE_DEPTH: f64 = 22.0;
/// Half-width of each corner rotate zone perpendicular to the corner diagonal, in screen pixels.
const CORNER_ROTATE_HALF_WIDTH: f64 = 14.0;

/// A corner or edge-midpoint resize handle on a selected item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// Top-left corner in item-local space.
    TopLeft,
    /// Top edge midpoint in item-local space.
    Top,
    /// Top-right corner in item-local space.
    TopRight,
    /// Right edge midpoint in item-local space.
    Right,
    /// Bottom-right corner in item-local space.
    BottomRight,
    /// Bottom edge midpoint in item-local space.
    Bottom,
    /// Bottom-left corner in item-local space.
    BottomLeft,
    /// Left edge midpoint in item-local space.
    Left,
}

impl Handle {
    /// Clockwise resize axis angle in degrees relative to horizontal (`0°` = E-W, `45°` = NW-SE, `90°` = N-S, `135°` = NE-SW).
    pub fn angle_offset(self) -> f64 {
        match self {
            Handle::Left | Handle::Right => 0.0,
            Handle::TopLeft | Handle::BottomRight => 45.0,
            Handle::Top | Handle::Bottom => 90.0,
            Handle::TopRight | Handle::BottomLeft => 135.0,
        }
    }

    /// Whether this handle sits on a corner rather than an edge midpoint.
    fn is_corner(self) -> bool {
        matches!(self, Handle::TopLeft | Handle::TopRight | Handle::BottomRight | Handle::BottomLeft)
    }
}

/// Screen-pixel short side below which an open path's selection box shows only its two end handles.
///
/// Eight square handles on a box a few pixels tall overlap, so a thin open path (highlighter over a
/// line of text, a straight arrow) keeps just the handles at the ends of its long axis, far apart.
pub const THIN_PATH_BOX_PX: f64 = 24.0;

/// Screen-pixel side length below which an edge-midpoint handle is dropped: three handles' worth
/// (two corners and the midpoint between them), so small items keep reachable corner handles.
pub const SIDE_HANDLES_MIN_PX: f64 = 36.0;

/// Screen-pixel long side below which corner resize handles are suppressed: opposite corners would
/// sit within two fine corner hit radii of each other and swallow the item's centre, making a tiny
/// item impossible to drag-move.
pub const CORNER_HANDLES_MIN_PX: f64 = 18.0;

/// Whether an open path's inked selection box is too thin on screen to keep eight handles apart.
fn thin_selection_box(item: &Node, zoom: f64) -> bool {
    if !crate::markup::is_open_path(item) {
        return false;
    }
    let [_, _, width, height] = crate::markup::ink_bounds(item);
    (width * zoom).min(height * zoom) < THIN_PATH_BOX_PX
}

/// Resize handle centres in item-local coordinates, in `NW, N, NE, E, SE, S, SW, W` order.
///
/// Open paths use [`crate::markup::ink_bounds`], so the frame and handles cover the ink rather than
/// the centreline. A box thinner than [`THIN_PATH_BOX_PX`] on screen keeps only the two handles at
/// the ends of its long axis (left/right for a wide box, top/bottom for a tall one). A non-path
/// box whose longest screen side is below [`CORNER_HANDLES_MIN_PX`] suppresses all handles so its
/// centre remains draggable to move.
pub(crate) fn resize_handles(item: &Node, zoom: f64) -> Vec<(Handle, [f64; 2])> {
    let [bx, by, bw, bh] = crate::markup::ink_bounds(item);
    let (cx, cy) = (bx + bw / 2.0, by + bh / 2.0);
    if thin_selection_box(item, zoom) {
        return if bw >= bh {
            vec![(Handle::Left, [bx, cy]), (Handle::Right, [bx + bw, cy])]
        } else {
            vec![(Handle::Top, [cx, by]), (Handle::Bottom, [cx, by + bh])]
        };
    }
    let (sw, sh) = (bw * zoom, bh * zoom);
    if sw.max(sh) < CORNER_HANDLES_MIN_PX {
        return Vec::new();
    }
    // A side handle needs room beside its two corners: on a box narrower than SIDE_HANDLES_MIN_PX
    // the top and bottom handles would crowd the corners, so only the corners (and the side
    // handles of the long axis) stay.
    let wide = sw >= SIDE_HANDLES_MIN_PX;
    let tall = sh >= SIDE_HANDLES_MIN_PX;
    [
        (Handle::TopLeft, [bx, by], true),
        (Handle::Top, [cx, by], wide),
        (Handle::TopRight, [bx + bw, by], true),
        (Handle::Right, [bx + bw, cy], tall),
        (Handle::BottomRight, [bx + bw, by + bh], true),
        (Handle::Bottom, [cx, by + bh], wide),
        (Handle::BottomLeft, [bx, by + bh], true),
        (Handle::Left, [bx, cy], tall),
    ]
    .into_iter()
    .filter_map(|(handle, at, shown)| shown.then_some((handle, at)))
    .collect()
}

/// Axis-aligned world bounds `[x0, y0, x1, y1]` of an item's selection ink, rotation included.
pub fn world_ink_bounds(item: &Node) -> [f64; 4] {
    let [bx, by, bw, bh] = crate::markup::ink_bounds(item);
    let mut out = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for local in [[bx, by], [bx + bw, by], [bx + bw, by + bh], [bx, by + bh]] {
        let [x, y] = to_world(item, local);
        out = [out[0].min(x), out[1].min(y), out[2].max(x), out[3].max(y)];
    }
    out
}

/// Which edge midpoint or outside corner a rotate zone sits outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RotateEdge {
    /// Outside the top edge midpoint.
    Top,
    /// Outside the right edge midpoint.
    Right,
    /// Outside the bottom edge midpoint.
    Bottom,
    /// Outside the left edge midpoint.
    Left,
    /// Outside the top-left corner handle.
    TopLeft,
    /// Outside the top-right corner handle.
    TopRight,
    /// Outside the bottom-right corner handle.
    BottomRight,
    /// Outside the bottom-left corner handle.
    BottomLeft,
}

impl RotateEdge {
    /// Clockwise angle offset in degrees from the top edge (`0°` = top, `45°` = top-right,
    /// `90°` = right, `135°` = bottom-right, `180°` = bottom, `225°` = bottom-left,
    /// `270°` = left, `315°` = top-left).
    pub fn angle_offset(self) -> f64 {
        match self {
            RotateEdge::Top => 0.0,
            RotateEdge::TopRight => 45.0,
            RotateEdge::Right => 90.0,
            RotateEdge::BottomRight => 135.0,
            RotateEdge::Bottom => 180.0,
            RotateEdge::BottomLeft => 225.0,
            RotateEdge::Left => 270.0,
            RotateEdge::TopLeft => 315.0,
        }
    }
}

/// Oriented screen-space rotate hit zone sitting just outside an edge-midpoint resize handle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RotateZone {
    /// Edge midpoint this zone sits outside.
    pub edge: RotateEdge,
    /// Center of the rotate zone in screen pixels.
    pub center: [f64; 2],
    /// Outward unit normal of the edge in screen pixels.
    pub normal: [f64; 2],
    /// Unit tangent vector along the edge in screen pixels.
    pub tangent: [f64; 2],
    /// Half-width along `tangent` in screen pixels.
    pub half_width: f64,
    /// Half-depth along `normal` in screen pixels.
    pub half_depth: f64,
}

impl RotateZone {
    /// Return whether `screen` falls inside this rotate zone.
    pub fn contains(&self, screen: [f64; 2]) -> bool {
        let dx = screen[0] - self.center[0];
        let dy = screen[1] - self.center[1];
        let along = dx * self.tangent[0] + dy * self.tangent[1];
        let out = dx * self.normal[0] + dy * self.normal[1];
        along.abs() <= self.half_width && out.abs() <= self.half_depth
    }
}

/// Platform-neutral cursor intent for the board canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CanvasCursor {
    /// Standard arrow cursor.
    Default,
    /// Open hand cursor for pan mode.
    Grab,
    /// Closed hand cursor while actively panning.
    Grabbing,
    /// Crosshair cursor for drawing or placement tools.
    Crosshair,
    /// Two-way resize cursor oriented at the given clockwise degrees from horizontal.
    Resize(f64),
    /// Curved rotate cursor oriented at the given clockwise degrees from the top edge.
    Rotate(f64),
}

/// Which endpoint handle of a connector is hit or dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectorEnd {
    /// Start endpoint (`points[0]`, `start_binding`).
    Start,
    /// End endpoint (`points[last]`, `end_binding`).
    End,
}

/// Compute the 4 edge-midpoint and 4 outside-corner rotate zones in screen pixels;
/// empty when the item is locked or a connector.
pub fn rotate_zones(item: &Node, camera: &Camera) -> Vec<RotateZone> {
    if item.locked || item.kind == Kind::Connector {
        return Vec::new();
    }
    let [bx, by, bw, bh] = crate::markup::ink_bounds(item);
    let hw = bw / 2.;
    let hh = bh / 2.;
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let half_depth = ROTATE_ZONE_DEPTH / 2.;
    let center_out = ROTATE_ZONE_INNER + half_depth;
    let specs = [
        (RotateEdge::Top, [bx + hw, by], [sa, -ca], [ca, sa], bw * camera.zoom),
        (RotateEdge::Right, [bx + bw, by + hh], [ca, sa], [-sa, ca], bh * camera.zoom),
        (RotateEdge::Bottom, [bx + hw, by + bh], [-sa, ca], [ca, sa], bw * camera.zoom),
        (RotateEdge::Left, [bx, by + hh], [-ca, -sa], [-sa, ca], bh * camera.zoom),
    ];
    let flip = if camera.flip_x { -1. } else { 1. };
    let mut zones: Vec<RotateZone> = specs
        .into_iter()
        .map(|(edge, local, normal, tangent, edge_len)| {
            let mid = camera.to_screen(to_world(item, local));
            let normal = [normal[0] * flip, normal[1]];
            let tangent = [tangent[0] * flip, tangent[1]];
            let half_width = (edge_len * 0.5 - 4.0).clamp(ROTATE_ZONE_MIN_HALF_WIDTH, ROTATE_ZONE_HALF_WIDTH);
            RotateZone {
                edge,
                center: [mid[0] + normal[0] * center_out, mid[1] + normal[1] * center_out],
                normal,
                tangent,
                half_width,
                half_depth,
            }
        })
        .collect();

    let diag = std::f64::consts::FRAC_1_SQRT_2;
    let corner_half_depth = CORNER_ROTATE_DEPTH / 2.;
    let corner_out = CORNER_ROTATE_INNER + corner_half_depth;
    let corners = [
        (RotateEdge::TopLeft, [bx, by], [(-ca + sa) * diag, (-sa - ca) * diag]),
        (RotateEdge::TopRight, [bx + bw, by], [(ca + sa) * diag, (sa - ca) * diag]),
        (RotateEdge::BottomRight, [bx + bw, by + bh], [(ca - sa) * diag, (sa + ca) * diag]),
        (RotateEdge::BottomLeft, [bx, by + bh], [(-ca - sa) * diag, (-sa + ca) * diag]),
    ];
    for (edge, local, raw_normal) in corners {
        let corner = camera.to_screen(to_world(item, local));
        let normal = [raw_normal[0] * flip, raw_normal[1]];
        let tangent = [-normal[1], normal[0]];
        zones.push(RotateZone {
            edge,
            center: [corner[0] + normal[0] * corner_out, corner[1] + normal[1] * corner_out],
            normal,
            tangent,
            half_width: CORNER_ROTATE_HALF_WIDTH,
            half_depth: corner_half_depth,
        });
    }
    zones
}

/// Return which edge's rotate zone contains `screen`, giving resize handles precedence.
pub fn rotate_zone_at(item: &Node, camera: &Camera, screen: [f64; 2]) -> Option<RotateEdge> {
    rotate_zone_at_with(item, camera, screen, handle_metrics(false))
}

/// Screen-pixel centre of the explicit coarse rotate handle above the top edge midpoint.
fn rotate_handle_center(item: &Node, camera: &Camera, metrics: HandleMetrics) -> Option<[f64; 2]> {
    if item.locked || item.kind == Kind::Connector || !metrics.rotate_handle {
        return None;
    }
    let [bx, by, bw, _] = crate::markup::ink_bounds(item);
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let flip = if camera.flip_x { -1. } else { 1. };
    let mid = camera.to_screen(to_world(item, [bx + bw / 2., by]));
    let normal = [sa * flip, -ca];
    Some([mid[0] + normal[0] * metrics.rotate_offset, mid[1] + normal[1] * metrics.rotate_offset])
}

/// Like [`rotate_zone_at`], parameterized by [`HandleMetrics`].
///
/// When `metrics.rotate_handle` is `true` (coarse pointer), hit-tests the explicit rotate handle
/// above the top edge midpoint (returning `Some(RotateEdge::Top)`) with radius `metrics.hit_radius`
/// instead of invisible hover zones; resize handles checked via [`handle_at_with`] keep precedence.
pub fn rotate_zone_at_with(
    item: &Node,
    camera: &Camera,
    screen: [f64; 2],
    metrics: HandleMetrics,
) -> Option<RotateEdge> {
    if item.locked || handle_at_with(item, camera, screen, metrics).is_some() {
        return None;
    }
    if let Some(center) = rotate_handle_center(item, camera, metrics) {
        let dist = (screen[0] - center[0]).hypot(screen[1] - center[1]);
        return (dist <= metrics.hit_radius).then_some(RotateEdge::Top);
    }
    let mut best: Option<(RotateEdge, f64)> = None;
    for zone in rotate_zones(item, camera) {
        if zone.contains(screen) {
            let dist = (screen[0] - zone.center[0]).hypot(screen[1] - zone.center[1]);
            if best.is_none_or(|(_, prev)| dist < prev) {
                best = Some((zone.edge, dist));
            }
        }
    }
    best.map(|(edge, _)| edge)
}

/// Hit tolerance along a page or frame border in screen pixels.
const CONTAINER_EDGE_TOL: f64 = 8.0;

/// Find the topmost unlocked, visible item at `world` using `Studio::hit` rules.
/// Pages and frames are hit only on their header or border edge (never empty interior),
/// and non-container items always take precedence over containers.
pub fn hit(items: &[&Node], world: [f64; 2]) -> Option<usize> {
    hit_at(items, world, 1.0)
}

/// Find the topmost unlocked, visible non-connector item at `world` that a connector can bind to.
pub fn connector_target_at(items: &[&Node], world: [f64; 2], zoom: f64) -> Option<usize> {
    let content = items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            !item.locked
                && !item.hidden
                && !matches!(item.kind, Kind::Page | Kind::Frame | Kind::Connector)
                && point_in_item(item, world)
        })
        .max_by(|a, b| a.1.z.total_cmp(&b.1.z).then(a.0.cmp(&b.0)))
        .map(|(index, _)| index);
    if content.is_some() {
        return content;
    }
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            !item.locked
                && !item.hidden
                && matches!(item.kind, Kind::Page | Kind::Frame)
                && point_on_container_edge_or_header(item, world, zoom)
        })
        .max_by(|a, b| a.1.z.total_cmp(&b.1.z).then(a.0.cmp(&b.0)))
        .map(|(index, _)| index)
}

/// Return which connector endpoint handle is hit at `screen`, or `None` when not a connector or out of range.
pub fn connector_end_at(
    item: &Node,
    camera: &Camera,
    screen: [f64; 2],
    metrics: HandleMetrics,
) -> Option<ConnectorEnd> {
    if item.locked || item.kind != Kind::Connector || item.points.len() < 2 {
        return None;
    }
    let start = camera.to_screen(crate::markup::connector_endpoint_world(item, 0));
    let end = camera.to_screen(crate::markup::connector_endpoint_world(item, 1));
    let ds = (screen[0] - start[0]).hypot(screen[1] - start[1]);
    let de = (screen[0] - end[0]).hypot(screen[1] - end[1]);
    let radius = metrics.hit_radius;
    match (ds <= radius, de <= radius) {
        (true, true) => Some(if ds <= de { ConnectorEnd::Start } else { ConnectorEnd::End }),
        (true, false) => Some(ConnectorEnd::Start),
        (false, true) => Some(ConnectorEnd::End),
        (false, false) => None,
    }
}

/// Find the topmost unlocked, visible item at `world` at the given camera `zoom`.
pub fn hit_at(items: &[&Node], world: [f64; 2], zoom: f64) -> Option<usize> {
    hit_at_filtered(items, world, zoom, false)
}

/// Find the topmost visible item at `world` at the given camera `zoom`, including locked items.
///
/// Uses the same container precedence as [`hit_at`] (content items beat page/frame headers and
/// edges, and empty container interiors never hit) so read-only viewers and locked-item cross-board
/// drags can target selectable items without allowing edits.
pub fn hit_any_at(items: &[&Node], world: [f64; 2], zoom: f64) -> Option<usize> {
    hit_at_filtered(items, world, zoom, true)
}

fn hit_at_filtered(items: &[&Node], world: [f64; 2], zoom: f64, include_locked: bool) -> Option<usize> {
    let content = items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            (include_locked || !item.locked)
                && !item.hidden
                && !matches!(item.kind, Kind::Page | Kind::Frame)
                && point_in_item(item, world)
        })
        .max_by(|a, b| a.1.z.total_cmp(&b.1.z).then(a.0.cmp(&b.0)))
        .map(|(index, _)| index);
    if content.is_some() {
        return content;
    }
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            (include_locked || !item.locked)
                && !item.hidden
                && matches!(item.kind, Kind::Page | Kind::Frame)
                && point_on_container_edge_or_header(item, world, zoom)
        })
        .max_by(|a, b| a.1.z.total_cmp(&b.1.z).then(a.0.cmp(&b.0)))
        .map(|(index, _)| index)
}

/// Return indices of visible items intersecting marquee `rect` (`[x, y, w, h]` in world units).
pub fn in_rect(items: &[&Node], rect: [f64; 4]) -> Vec<usize> {
    let rx0 = rect[0].min(rect[0] + rect[2]);
    let ry0 = rect[1].min(rect[1] + rect[3]);
    let rx1 = rect[0].max(rect[0] + rect[2]);
    let ry1 = rect[1].max(rect[1] + rect[3]);
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            if item.hidden {
                return false;
            }
            let [ix0, iy0, ix1, iy1] = padded_bounds(item);
            ix0 <= rx1 && ix1 >= rx0 && iy0 <= ry1 && iy1 >= ry0
        })
        .map(|(index, _)| index)
        .collect()
}

/// World-space geometry for a live marquee or shaped crop outline.
#[derive(Clone, Debug, PartialEq)]
pub enum Marquee {
    /// Axis-aligned box as `[x, y, width, height]`.
    Rect([f64; 4]),
    /// Ellipse with its rotation in clockwise degrees.
    Ellipse { center: [f64; 2], radii: [f64; 2], rotation: f64 },
    /// Vertices of an implicitly closed contour.
    Lasso(Vec<[f64; 2]>),
}

/// Return selectable items whose oriented bounds or path segments intersect an axis-aligned ellipse.
pub fn items_in_ellipse(items: &[&Node], center: [f64; 2], radii: [f64; 2]) -> Vec<usize> {
    if !radii.iter().all(|r| r.is_finite() && *r > 0.0) {
        return Vec::new();
    }
    let bounds = [center[0] - radii[0], center[1] - radii[1], center[0] + radii[0], center[1] + radii[1]];
    let unit = |p: [f64; 2]| [(p[0] - center[0]) / radii[0], (p[1] - center[1]) / radii[1]];
    let crosses = |a, b| segment_in_unit_circle(unit(a), unit(b));
    shaped_selection(items, bounds, |item| {
        if let Some(points) = world_path(item) {
            return path_intersects(points, |p| {
                let point = unit(p);
                dot(point, point) <= 1.0
            }, crosses);
        }
        item_polygons_intersect(item, |polygon| {
            point_in_polygon(polygon, center) || polygon_edges(polygon).any(|(a, b)| crosses(a, b))
        })
    })
}

/// Return selectable items intersecting an implicitly closed lasso with nonzero winding.
pub fn items_in_lasso(items: &[&Node], polygon: &[[f64; 2]]) -> Vec<usize> {
    let Some([x, y, width, height]) = contour_bounds(polygon) else { return Vec::new() };
    if !has_polygon_area(polygon) {
        return Vec::new();
    }
    let crosses = |a, b| polygon_edges(polygon).any(|(c, d)| segments_intersect(a, b, c, d));
    let contains = |p| point_in_polygon(polygon, p);
    shaped_selection(items, [x, y, x + width, y + height], |item| {
        if let Some(points) = world_path(item) {
            return path_intersects(points, contains, crosses);
        }
        item_polygons_intersect(item, |outline| {
            outline.iter().copied().any(contains)
                || point_in_polygon(outline, polygon[0])
                || polygon_edges(outline).any(|(a, b)| crosses(a, b))
        })
    })
}

fn segment_in_unit_circle(a: [f64; 2], b: [f64; 2]) -> bool {
    let delta = [b[0] - a[0], b[1] - a[1]];
    let t = (-dot(a, delta) / dot(delta, delta).max(f64::MIN_POSITIVE)).clamp(0.0, 1.0);
    let nearest = [a[0] + t * delta[0], a[1] + t * delta[1]];
    dot(nearest, nearest) <= 1.0
}

fn path_intersects(
    mut points: impl Iterator<Item = [f64; 2]>,
    contains: impl Fn([f64; 2]) -> bool,
    crosses: impl Fn([f64; 2], [f64; 2]) -> bool,
) -> bool {
    let Some(mut previous) = points.next() else { return false };
    contains(previous) || points.any(|point| {
        let hit = crosses(previous, point);
        previous = point;
        hit
    })
}

fn item_polygons_intersect(item: &Node, intersects: impl Fn(&[[f64; 2]]) -> bool) -> bool {
    let corners = [[0.0, 0.0], [item.width, 0.0], [item.width, item.height], [0.0, item.height]]
        .map(|p| to_world(item, p));
    intersects(&corners)
        || crate::markup::speech_bubble_tail_triangle(item)
            .is_some_and(|tail| intersects(&tail.map(|p| to_world(item, p))))
}

fn shaped_selection(items: &[&Node], bounds: [f64; 4], intersects: impl Fn(&Node) -> bool) -> Vec<usize> {
    items.iter().enumerate()
        .filter(|(_, item)| {
            !item.hidden && !item.locked && overlaps_selection_bounds(item, bounds) && intersects(item)
        })
        .map(|(index, _)| index)
        .collect()
}

fn overlaps_selection_bounds(item: &Node, bounds: [f64; 4]) -> bool {
    let overlaps = |[left, top, right, bottom]: [f64; 4]| {
        left <= bounds[2] && right >= bounds[0] && top <= bounds[3] && bottom >= bounds[1]
    };
    if overlaps(padded_bounds(item)) {
        return true;
    }
    // Imported paths can have points outside the nominal node frame.
    world_path(item).and_then(|mut points| {
        let [x, y] = points.next()?;
        Some(points.fold([x, y, x, y], |[l, t, r, b], [x, y]| [l.min(x), t.min(y), r.max(x), b.max(y)]))
    }).is_some_and(overlaps)
}

fn world_path(item: &Node) -> Option<impl Iterator<Item = [f64; 2]> + '_> {
    (matches!(item.kind, Kind::Path | Kind::Connector) && !item.points.is_empty()).then(|| {
        item.points.iter().map(|&[x, y]| {
            let x = if item.flip_x { item.width - x } else { x };
            let y = if item.flip_y { item.height - y } else { y };
            to_world(item, [x, y])
        })
    })
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn polygon_edges(polygon: &[[f64; 2]]) -> impl Iterator<Item = ([f64; 2], [f64; 2])> + '_ {
    polygon.iter().copied().zip(polygon.iter().copied().cycle().skip(1))
}

fn orientation(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

pub(crate) fn has_polygon_area(points: &[[f64; 2]]) -> bool {
    let Some((&first, rest)) = points.split_first() else { return false };
    let Some(&second) = rest.iter().find(|&&p| p != first) else { return false };
    rest.iter().any(|&p| orientation(first, second, p).abs() > 1e-12)
}

fn within_segment_bounds(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> bool {
    (0..2).all(|axis| (a[axis].min(b[axis])..=a[axis].max(b[axis])).contains(&p[axis]))
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let u = orientation(a, b, c);
    let v = orientation(a, b, d);
    let s = orientation(c, d, a);
    let t = orientation(c, d, b);
    (u * v < 0.0 && s * t < 0.0)
        || (u == 0.0 && within_segment_bounds(c, a, b))
        || (v == 0.0 && within_segment_bounds(d, a, b))
        || (s == 0.0 && within_segment_bounds(a, c, d))
        || (t == 0.0 && within_segment_bounds(b, c, d))
}

fn point_in_polygon(polygon: &[[f64; 2]], point: [f64; 2]) -> bool {
    let y = point[1];
    let mut winding = 0;
    for (a, b) in polygon_edges(polygon) {
        let side = orientation(a, b, point);
        if side == 0.0 && within_segment_bounds(point, a, b) {
            return true;
        }
        if a[1] <= y && b[1] > y && side > 0.0 {
            winding += 1;
        } else if a[1] > y && b[1] <= y && side < 0.0 {
            winding -= 1;
        }
    }
    winding != 0
}

/// Bounds of a non-empty set of points as `[x, y, width, height]`.
pub(crate) fn contour_bounds(points: &[[f64; 2]]) -> Option<[f64; 4]> {
    let (&first, rest) = points.split_first()?;
    let [mut left, mut top] = first;
    let [mut right, mut bottom] = first;
    for &[x, y] in rest {
        left = left.min(x);
        top = top.min(y);
        right = right.max(x);
        bottom = bottom.max(y);
    }
    Some([left, top, right - left, bottom - top])
}

/// Return the corner or edge-midpoint resize handle hit at `screen`, giving corners precedence.
pub fn handle_at(item: &Node, camera: &Camera, screen: [f64; 2]) -> Option<Handle> {
    handle_at_with(item, camera, screen, handle_metrics(false))
}

/// Like [`handle_at`], using the hit radii from `metrics`.
///
/// Contract (spec 6.3, E2): corners use `metrics.hit_radius` and edge midpoints use
/// `metrics.edge_hit_radius`, with corners taking precedence over edge midpoints.
pub fn handle_at_with(
    item: &Node,
    camera: &Camera,
    screen: [f64; 2],
    metrics: HandleMetrics,
) -> Option<Handle> {
    handle_at_with_dist(item, camera, screen, metrics, true).map(|(handle, _)| handle)
}

/// Like [`handle_at_with`], but a press that is part of a double-click (`band == false`) skips the
/// grab band along the sides, so double-clicking a border still focuses.
pub(crate) fn handle_at_with_band(
    item: &Node,
    camera: &Camera,
    screen: [f64; 2],
    metrics: HandleMetrics,
    band: bool,
) -> Option<Handle> {
    handle_at_with_dist(item, camera, screen, metrics, band).map(|(handle, _)| handle)
}

/// Like [`handle_at_with`], also returning the screen-pixel distance to the winning resize handle.
pub(crate) fn handle_at_with_dist(
    item: &Node,
    camera: &Camera,
    screen: [f64; 2],
    metrics: HandleMetrics,
    band: bool,
) -> Option<(Handle, f64)> {
    if item.locked || item.kind == Kind::Connector {
        return None;
    }
    // On coarse (touch) pointers, cap handle hit radius by a quarter of the item's shorter
    // screen side so small selected items keep an interior region that moves instead of resizing.
    // A thin open path shows only its two well-separated end handles, so it keeps the full radius.
    let [_, _, bw, bh] = crate::markup::ink_bounds(item);
    let short_side = (bw * camera.zoom).min(bh * camera.zoom).max(0.0);
    let cap = metrics.rotate_handle && !thin_selection_box(item, camera.zoom);
    let corner_radius = if cap { metrics.hit_radius.min(short_side / 4.0) } else { metrics.hit_radius };
    let edge_radius = if cap { metrics.edge_hit_radius.min(short_side / 4.0) } else { metrics.edge_hit_radius };
    let handles = resize_handles(item, camera.zoom);
    let mut best: Option<(Handle, f64)> = None;
    for corner_pass in [true, false] {
        for (handle, local) in handles.iter().copied().filter(|(handle, _)| handle.is_corner() == corner_pass) {
            let radius = if corner_pass { corner_radius } else { edge_radius };
            let pt = camera.to_screen(to_world(item, local));
            let dist = (screen[0] - pt[0]).hypot(screen[1] - pt[1]);
            if dist <= radius && best.is_none_or(|(_, prev)| dist < prev) {
                best = Some((handle, dist));
            }
        }
        if best.is_some() {
            return best;
        }
    }
    if !band || thin_selection_box(item, camera.zoom) {
        return None;
    }
    side_band_hit(item, camera, screen, cap.then_some(short_side / 4.0), &handles)
}

/// Screen-pixel depth of the grab band inside each side of a selection box (PureRef: any point on a
/// side scales, not only its midpoint handle). Shallower than [`ROTATE_ZONE_INNER`], so the rotate
/// zones outside the midpoints stay reachable.
pub const SIDE_BAND_PX: f64 = 5.0;
/// Screen pixels the band reaches outside the side, so the drawn border line itself is grabbed.
const SIDE_BAND_OUT_PX: f64 = 1.0;

/// The side handle whose whole edge (not only its midpoint) lies under `screen`. Only sides that
/// show a midpoint handle take part, so a small box keeps its centre for moving; `cap` shrinks the
/// band on coarse pointers like the other hit radii. The distance ranks after every point handle.
fn side_band_hit(
    item: &Node,
    camera: &Camera,
    screen: [f64; 2],
    cap: Option<f64>,
    handles: &[(Handle, [f64; 2])],
) -> Option<(Handle, f64)> {
    let depth = cap.map_or(SIDE_BAND_PX, |c| SIDE_BAND_PX.min(c));
    let [bx, by, bw, bh] = crate::markup::ink_bounds(item);
    let [lx, ly] = to_local(item, camera.to_world(screen));
    let z = camera.zoom;
    // (handle, pixels inside the side, position along the side within the box)
    let sides = [
        (Handle::Top, (ly - by) * z, lx >= bx && lx <= bx + bw),
        (Handle::Bottom, (by + bh - ly) * z, lx >= bx && lx <= bx + bw),
        (Handle::Left, (lx - bx) * z, ly >= by && ly <= by + bh),
        (Handle::Right, (bx + bw - lx) * z, ly >= by && ly <= by + bh),
    ];
    let mut best: Option<(Handle, f64)> = None;
    for (handle, inside, along) in sides {
        if !along || !(-SIDE_BAND_OUT_PX..=depth).contains(&inside) || !handles.iter().any(|(h, _)| *h == handle) {
            continue;
        }
        let dist = SIDE_BAND_RANK + inside.abs();
        if best.is_none_or(|(_, prev)| dist < prev) {
            best = Some((handle, dist));
        }
    }
    best
}

/// Offset that ranks a side-band hit after any corner, midpoint or shape-parameter handle.
const SIDE_BAND_RANK: f64 = 1000.0;

/// Screen-space geometry and labels for the canvas-side selection overlay (`15-selection-image.html`).
#[derive(Clone, Debug, PartialEq)]
pub struct SelectionOverlay {
    /// Four corners of the selected item in screen pixels (`[tl, tr, br, bl]`).
    pub corners: [[f64; 2]; 4],
    /// Eight resize handle centers (`NW, N, NE, E, SE, S, SW, W`) in screen pixels; empty when locked.
    pub handles: Vec<[f64; 2]>,
    /// Four edge-midpoint rotate zones in screen pixels; empty when locked.
    pub rotate_zones: Vec<RotateZone>,
    /// Explicit rotate handle centre above the top edge midpoint in screen pixels when coarse-pointer
    /// metrics enable it (`None` on fine pointers or locked items; populated by E2).
    pub rotate_handle: Option<[f64; 2]>,
    /// Axis-aligned screen bounding box `[x, y, w, h]`.
    pub screen_box: [f64; 4],
    /// Formatted dimensions badge (`"{w} × {h}"`) for media items when large enough on screen.
    pub dimensions: Option<String>,
    /// Caption text shown centered below a media item when `show_label` is enabled.
    pub caption: Option<String>,
}

/// Build the canvas-side selection overlay (corners, 8 resize handles, 4 rotate zones, dimensions, caption).
/// `source` is the media's own pixel size, shown in the dimensions badge when known.
pub fn overlay(item: &Node, camera: &Camera, source: Option<(f64, f64)>) -> SelectionOverlay {
    overlay_with(item, camera, source, handle_metrics(false))
}

/// Like [`overlay`], parameterized by [`HandleMetrics`].
///
/// When `metrics.rotate_handle` is `true` and `!item.locked`, populates
/// `SelectionOverlay::rotate_handle` at `metrics.rotate_offset` screen pixels outward from the
/// top edge midpoint along its outward unit normal.
pub fn overlay_with(
    item: &Node,
    camera: &Camera,
    source: Option<(f64, f64)>,
    metrics: HandleMetrics,
) -> SelectionOverlay {
    let [bx, by, bw, bh] = crate::markup::ink_bounds(item);
    let corners = [
        camera.to_screen(to_world(item, [bx, by])),
        camera.to_screen(to_world(item, [bx + bw, by])),
        camera.to_screen(to_world(item, [bx + bw, by + bh])),
        camera.to_screen(to_world(item, [bx, by + bh])),
    ];
    let min_x = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let min_y = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let max_y = corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
    let screen_box = [min_x, min_y, max_x - min_x, max_y - min_y];

    let (handles, rotate_zones) = if item.locked {
        (Vec::new(), Vec::new())
    } else if item.kind == Kind::Connector && item.points.len() >= 2 {
        let handles = vec![
            camera.to_screen(crate::markup::connector_endpoint_world(item, 0)),
            camera.to_screen(crate::markup::connector_endpoint_world(item, 1)),
        ];
        (handles, Vec::new())
    } else {
        let handles = resize_handles(item, camera.zoom)
            .into_iter()
            .map(|(_, local)| camera.to_screen(to_world(item, local)))
            .collect();
        (handles, rotate_zones(item, camera))
    };
    let rotate_handle = rotate_handle_center(item, camera, metrics);

    let is_media = matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video);
    let dimensions = if is_media && screen_box[2] >= 84. && screen_box[3] >= 36. {
        let (w, h) = source.unwrap_or((item.width, item.height));
        let (w, h) = (w.round().max(1.) as i64, h.round().max(1.) as i64);
        Some(format!("{w} × {h}"))
    } else {
        None
    };
    let caption = media_caption(item, camera).map(|(_, text)| text);

    SelectionOverlay { corners, handles, rotate_zones, rotate_handle, screen_box, dimensions, caption }
}

/// Return the screen box and caption text for a media item when its caption should be shown below it.
pub fn media_caption(item: &Node, camera: &Camera) -> Option<([f64; 4], String)> {
    if !matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video) || !item.show_label {
        return None;
    }
    let text = item.name.trim();
    if text.is_empty() {
        return None;
    }
    let corners = [
        camera.to_screen(to_world(item, [0., 0.])),
        camera.to_screen(to_world(item, [item.width, 0.])),
        camera.to_screen(to_world(item, [item.width, item.height])),
        camera.to_screen(to_world(item, [0., item.height])),
    ];
    let min_x = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let min_y = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let max_y = corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
    let (sw, sh) = (max_x - min_x, max_y - min_y);
    if sw < 32. || sh < 24. {
        return None;
    }
    Some(([min_x, min_y, sw, sh], text.to_owned()))
}

pub(crate) fn to_local(item: &Node, world: [f64; 2]) -> [f64; 2] {
    if item.rotation == 0. {
        [world[0] - item.x, world[1] - item.y]
    } else {
        let (sa, ca) = (-item.rotation).to_radians().sin_cos();
        let dx = world[0] - item.x - item.width / 2.;
        let dy = world[1] - item.y - item.height / 2.;
        [dx * ca - dy * sa + item.width / 2., dx * sa + dy * ca + item.height / 2.]
    }
}

fn point_in_triangle(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if area2.abs() <= 1e-9 {
        return false;
    }
    let cross = |u: [f64; 2], v: [f64; 2], q: [f64; 2]| {
        (v[0] - u[0]) * (q[1] - u[1]) - (v[1] - u[1]) * (q[0] - u[0])
    };
    let d1 = cross(a, b, p);
    let d2 = cross(b, c, p);
    let d3 = cross(c, a, p);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// Eraser radius in screen pixels.
pub const ERASE_RADIUS_PX: f64 = 6.0;

/// Fill contours of the strokes an eraser gesture has looked at, in item-local units (computed once each).
#[derive(Default)]
pub struct EraseCache(std::collections::HashMap<String, Vec<Vec<[f64; 2]>>>);

/// Strokes the eraser can remove: visible, unlocked paths.
fn erasable(item: &Node) -> bool {
    item.kind == Kind::Path && !item.locked && !item.hidden && !item.points.is_empty()
}

fn erase_local(item: &Node, world: [f64; 2]) -> [f64; 2] {
    let mut local = to_local(item, world);
    if item.flip_x {
        local[0] = item.width - local[0];
    }
    if item.flip_y {
        local[1] = item.height - local[1];
    }
    local
}

fn fill_contours(item: &Node) -> Vec<Vec<[f64; 2]>> {
    let centerlines: Vec<Vec<[f32; 2]>> = if item.highlighter {
        vec![item.points.iter().map(|p| [p[0] as f32, p[1] as f32]).collect()]
    } else {
        Vec::new()
    };
    crate::markup::path_fill_contours(item, &centerlines)
        .into_iter()
        .map(|c| c.into_iter().map(|[x, y]| [f64::from(x), f64::from(y)]).collect())
        .collect()
}

fn point_segment_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let t = (dot([p[0] - a[0], p[1] - a[1]], d) / dot(d, d).max(f64::MIN_POSITIVE)).clamp(0.0, 1.0);
    (p[0] - a[0] - t * d[0]).hypot(p[1] - a[1] - t * d[1])
}

fn segments_cross(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let side = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]);
    side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
}

fn segment_dist(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> f64 {
    if segments_cross(a, b, c, d) {
        return 0.0;
    }
    point_segment_dist(a, c, d)
        .min(point_segment_dist(b, c, d))
        .min(point_segment_dist(c, a, b))
        .min(point_segment_dist(d, a, b))
}

fn inside_contour(p: [f64; 2], contour: &[[f64; 2]]) -> bool {
    let mut winding = 0;
    for (&a, &b) in contour.iter().zip(contour.iter().cycle().skip(1)) {
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            winding += if b[1] > a[1] { 1 } else { -1 };
        }
    }
    winding != 0
}

/// Whether the eraser swept from `a` to `b` (world points, radius `radius` world units) touches ink of `item`.
///
/// A stroke with fill contours (ink, pressure ribbon, highlighter) is hit only where ink is drawn, so a
/// tapered tip is not hit beside it; any other path is hit within half its width of the centreline.
fn erase_hits_item(item: &Node, a: [f64; 2], b: [f64; 2], radius: f64, cache: &mut EraseCache) -> bool {
    let [x0, y0, x1, y1] = world_ink_bounds(item);
    let (lo, hi) = ([a[0].min(b[0]), a[1].min(b[1])], [a[0].max(b[0]), a[1].max(b[1])]);
    if hi[0] < x0 - radius || lo[0] > x1 + radius || hi[1] < y0 - radius || lo[1] > y1 + radius {
        return false;
    }
    let (la, lb) = (erase_local(item, a), erase_local(item, b));
    let contours = cache.0.entry(item.id.clone()).or_insert_with(|| fill_contours(item));
    if !contours.is_empty() {
        return contours.iter().any(|c| {
            inside_contour(la, c)
                || inside_contour(lb, c)
                || (0..c.len()).any(|i| segment_dist(la, lb, c[i], c[(i + 1) % c.len()]) <= radius)
        });
    }
    let reach = item.stroke_width.max(0.0) / 2.0 + radius;
    let points = &item.points;
    if points.len() == 1 {
        return point_segment_dist(points[0], la, lb) <= reach;
    }
    points.windows(2).any(|w| segment_dist(la, lb, w[0], w[1]) <= reach)
}

/// Item ids protected from erasure by locked connectors.
pub(crate) fn locked_connector_bindings<'a>(items: impl IntoIterator<Item = &'a Node>) -> HashSet<&'a str> {
    items.into_iter()
        .filter(|item| item.kind == Kind::Connector && item.locked)
        .flat_map(|item| [item.start_binding.as_deref(), item.end_binding.as_deref()])
        .flatten()
        .collect()
}

/// Indices of the eligible strokes the eraser touches between world points `a` and `b`, topmost last.
pub fn erase_hits(
    items: &[&Node], a: [f64; 2], b: [f64; 2], zoom: f64, pinned: &HashSet<&str>, cache: &mut EraseCache,
) -> Vec<usize> {
    let radius = ERASE_RADIUS_PX / zoom.max(0.05);
    let mut hits: Vec<usize> = (0..items.len())
        .filter(|&i| erasable(items[i]) && !pinned.contains(items[i].id.as_str()) && erase_hits_item(items[i], a, b, radius, cache))
        .collect();
    hits.sort_by(|&x, &y| items[x].z.total_cmp(&items[y].z).then(x.cmp(&y)));
    hits
}

/// The topmost stroke under the eraser at world point `at`.
pub fn erase_top(items: &[&Node], at: [f64; 2], zoom: f64, pinned: &HashSet<&str>, cache: &mut EraseCache) -> Option<usize> {
    erase_hits(items, at, at, zoom, pinned, cache).pop()
}

pub(crate) fn point_in_item(item: &Node, world: [f64; 2]) -> bool {
    let local = to_local(item, world);
    if crate::markup::is_open_path(item) {
        // Open paths are hit on their inked box: half the stroke plus any arrowhead reaches
        // outside the centreline box, and the line menu's width applies to all of it.
        let [bx, by, bw, bh] = crate::markup::ink_bounds(item);
        if local[0] >= bx && local[1] >= by && local[0] <= bx + bw && local[1] <= by + bh {
            return true;
        }
    } else {
        let pad = crate::markup::stroke_radius(item);
        if local[0] >= -pad && local[1] >= -pad
            && local[0] <= item.width + pad && local[1] <= item.height + pad
        {
            return true;
        }
    }
    if let Some([a, b, c]) = crate::markup::speech_bubble_tail_triangle(item) {
        return point_in_triangle(local, a, b, c);
    }
    false
}

fn point_on_container_edge_or_header(item: &Node, world: [f64; 2], zoom: f64) -> bool {
    let local = to_local(item, world);
    let tol = CONTAINER_EDGE_TOL / zoom.max(0.05);
    let scale = if item.text_scale.is_finite() && item.text_scale > 0. { item.text_scale } else { 1.0 };
    if !item.name.trim().is_empty() {
        let header_h = f64::from(crate::theme::CANVAS_HEADING_LIFT) * scale + tol;
        let header_w = (item.name.chars().count().max(4) as f64 * 8.5 * scale + 24. * scale)
            .min(item.width)
            .max(tol * 2.);
        if local[0] >= -tol && local[0] <= header_w + tol && local[1] >= -header_h && local[1] <= tol {
            return true;
        }
    }
    let in_outer = local[0] >= -tol
        && local[0] <= item.width + tol
        && local[1] >= -tol
        && local[1] <= item.height + tol;
    if !in_outer {
        return false;
    }
    local[0].abs() <= tol
        || (local[0] - item.width).abs() <= tol
        || local[1].abs() <= tol
        || (local[1] - item.height).abs() <= tol
}

pub(crate) fn to_world(item: &Node, local: [f64; 2]) -> [f64; 2] {
    if item.rotation == 0. {
        return [item.x + local[0], item.y + local[1]];
    }
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let dx = local[0] - item.width / 2.;
    let dy = local[1] - item.height / 2.;
    [item.x + item.width / 2. + dx * ca - dy * sa, item.y + item.height / 2. + dx * sa + dy * ca]
}

/// Axis-aligned world bounds `[x0, y0, x1, y1]` including selection ink and stroke overhang.
pub(crate) fn padded_bounds(item: &Node) -> [f64; 4] {
    // Open paths are selected by their painted ink (half the stroke + line ends), not by the
    // centreline box, so a marquee or lasso must reach the overhang.
    if crate::markup::is_open_path(item) {
        return world_ink_bounds(item);
    }
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let w = (item.width * ca).abs() + (item.height * sa).abs();
    let h = (item.width * sa).abs() + (item.height * ca).abs();
    let pad = crate::markup::stroke_radius(item);
    let x = item.x + (item.width - w) / 2. - pad;
    let y = item.y + (item.height - h) / 2. - pad;
    let mut rect = [x, y, x + w + 2. * pad, y + h + 2. * pad];
    if let Some([_, tip, _]) = crate::markup::speech_bubble_tail_triangle(item) {
        let wt = to_world(item, tip);
        rect[0] = rect[0].min(wt[0] - pad);
        rect[1] = rect[1].min(wt[1] - pad);
        rect[2] = rect[2].max(wt[0] + pad);
        rect[3] = rect[3].max(wt[1] + pad);
    }
    rect
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{Tool, place};

    fn node(tool: Tool, id: &str, x: f64, y: f64, z: f64, locked: bool) -> Node {
        let mut n = place(tool, [x + 120., y + 80.], 1., 0).unwrap();
        n.id = id.into();
        n.x = x;
        n.y = y;
        n.width = 240.;
        n.height = 160.;
        n.z = z;
        n.locked = locked;
        n
    }

    #[test]
    fn markup_render_hit_bounds_include_visible_stroke() {
        let mut path = crate::library::item("stroke", Kind::Path, 0., 0.);
        path.width = 100.;
        path.height = 1.;
        path.rotation = 90.;
        path.points = vec![[0., 0.], [100., 0.]];
        path.stroke = "#ffcc00".into();
        path.stroke_width = 22.;
        path.highlighter = true;
        let on_stroke = to_world(&path, [50., -8.]);
        let outside_stroke = to_world(&path, [50., -12.]);
        assert!(point_in_item(&path, on_stroke));
        assert!(!point_in_item(&path, outside_stroke));
        path.stroke = "#ffcc0000".into();
        assert!(!point_in_item(&path, on_stroke));
    }

    fn highlighter_path(id: &str) -> Node {
        let mut path = crate::library::item(id, Kind::Path, 100., 100.);
        path.width = 300.;
        path.height = 1.;
        path.points = vec![[0., 0.], [300., 0.]];
        path.stroke = "#ffd64f".into();
        path.stroke_width = 22.;
        path.highlighter = true;
        path
    }

    #[test]
    fn highlighter_selection_covers_ink_with_apart_end_handles() {
        let path = highlighter_path("h1");
        let cam = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let ov = overlay(&path, &cam, None);
        // The frame covers the 22 px ink instead of the 1 px centreline box.
        assert_eq!(ov.corners[0], [89., 89.]);
        assert_eq!(ov.corners[2], [411., 112.]);
        assert_eq!(ov.screen_box, [89., 89., 322., 23.]);
        // 23 px tall on screen: two end handles at the box centre line, 322 px apart.
        assert_eq!(ov.handles, vec![[89., 100.5], [411., 100.5]]);
        assert_eq!(handle_at(&path, &cam, [89., 100.5]), Some(Handle::Left));
        assert_eq!(handle_at(&path, &cam, [411., 100.5]), Some(Handle::Right));
        // The collapsed centreline corners are no longer handles.
        assert_eq!(handle_at(&path, &cam, [89., 89.]), None);
        assert_eq!(handle_at(&path, &cam, [100., 100.]), None);

        // Zoomed in the box is 46 px tall, so all eight handles come back on the ink box.
        let zoomed = Camera { x: 0., y: 0., zoom: 2., flip_x: false };
        let up = overlay(&path, &zoomed, None);
        assert_eq!(up.handles.len(), 8);
        assert_eq!(up.handles[0], [178., 178.]);
        assert_eq!(up.handles[2], [822., 178.]);

        // A tall thin path keeps its two handles at the top and bottom instead.
        let mut vertical = highlighter_path("v1");
        vertical.width = 1.;
        vertical.height = 300.;
        vertical.points = vec![[0., 0.], [0., 300.]];
        assert_eq!(overlay(&vertical, &cam, None).handles, vec![[100.5, 89.], [100.5, 411.]]);
    }

    #[test]
    fn open_path_hit_and_marquee_cover_arrowhead_wings() {
        let mut arrow = highlighter_path("a1");
        arrow.highlighter = false;
        arrow.stroke_width = 4.;
        arrow.end_head = Some(ref_editor::LineEnd::Arrow);
        // A wing tip sweeps 11.5 units off the line, past the 2-unit stroke padding.
        let s = crate::heads::size(4.);
        let wing = [300. - s * 0.5f64.cos(), s * 0.5f64.sin()];
        assert!(point_in_item(&arrow, to_world(&arrow, wing)));
        let [x, y] = to_world(&arrow, wing);
        assert_eq!(in_rect(&[&arrow], [x - 3., y - 3., 6., 6.]), vec![0]);
        // Without the head that point is outside the ink.
        arrow.end_head = None;
        assert!(!point_in_item(&arrow, [x, y]));
    }

    #[test]
    fn resizing_from_an_ink_box_handle_changes_the_path_box() {
        let path = highlighter_path("p1");
        let handles = resize_handles(&path, 1.);
        // Thin box: only the two end handles, at the ink box centre line.
        assert_eq!(handles, vec![(Handle::Left, [-11., 0.5]), (Handle::Right, [311., 0.5])]);
        let from = to_world(&path, handles[1].1);
        assert_eq!(from, [411., 100.5]);
        // Dragging the inflated right handle by 20 units only widens the path by 20 units.
        let next = crate::resize::resize(&path, handles[1].0, from, [from[0] + 20., from[1]], false);
        assert_eq!((next.x, next.y, next.width, next.height), (100., 100., 320., 1.));
        assert_eq!(next.stroke_width, 22.);
        assert_eq!(next.points, vec![[0., 0.], [320., 0.]]);
    }

    #[test]
    fn shaped_selection_rejects_distant_items_before_geometry_checks() {
        let mut path = node(Tool::Draw, "path", 1_000., 1_000., 0., false);
        path.points = vec![[0., 0.], [25., 25.]];
        let distant = node(Tool::Rectangle, "rect", -1_000., 1_000., 0., false);
        let bounds = [0., 0., 10., 10.];
        assert!(shaped_selection(&[&path, &distant], bounds, |_| panic!("distant geometry")).is_empty());

        path.points.push([-1_000., -1_000.]);
        assert_eq!(items_in_ellipse(&[&path], [0., 0.], [5., 5.]), [0]);
    }

    #[test]
    fn ellipse_checks_rotated_corners_instead_of_axis_aligned_bounds() {
        let mut rect = node(Tool::Rectangle, "rect", 0., 0., 0., false);
        rect.width = 200.;
        rect.height = 20.;
        rect.rotation = 45.;
        assert!(items_in_ellipse(&[&rect], [45., 65.], [5., 5.]).is_empty());
        assert_eq!(items_in_ellipse(&[&rect], [100., 10.], [5., 5.]), [0]);
    }

    #[test]
    fn shaped_selection_hits_the_speech_bubble_tail() {
        let mut bubble = node(Tool::Rectangle, "bubble", 100., 100., 0., false);
        bubble.width = 200.;
        bubble.height = 100.;
        bubble.shape = Some(ref_editor::ShapeKind::SpeechBubble);
        bubble.tail = Some([0.25, 1.5]);
        let lasso = [[146., 239.], [154., 239.], [154., 247.], [146., 247.]];
        assert_eq!(items_in_lasso(&[&bubble], &lasso), [0]);
        assert_eq!(items_in_ellipse(&[&bubble], [150., 243.], [4., 4.]), [0]);
        assert!(items_in_ellipse(&[&bubble], [170., 243.], [4., 4.]).is_empty());
    }

    #[test]
    fn lasso_keeps_the_overlap_of_two_loops_in_the_same_direction() {
        let mut item = node(Tool::Rectangle, "overlap", 65., 60., 0., false);
        item.width = 10.;
        item.height = 10.;
        let lasso = [
            [0., 0.], [100., 0.], [100., 100.], [0., 100.], [0., 0.],
            [120., 0.], [120., 120.], [20., 120.], [20., 0.],
        ];
        assert_eq!(items_in_lasso(&[&item], &lasso), [0]);
    }

    #[test]
    fn hit_skips_locked_frames_and_pages() {
        let bottom = node(Tool::Note, "bottom", 0., 0., 1., false);
        let locked = node(Tool::Note, "locked", 0., 0., 5., true);
        let frame = node(Tool::Frame, "frame", 0., 0., 6., false);
        let page = node(Tool::Page, "page", 0., 0., 7., false);
        let items = [&bottom, &locked, &frame, &page];
        assert_eq!(hit(&items, [50., 50.]), Some(0));

        let top = node(Tool::Rectangle, "top", 0., 0., 2., false);
        let items = [&bottom, &top, &locked, &frame, &page];
        assert_eq!(hit(&items, [50., 50.]), Some(1));
        assert_eq!(hit(&[&locked, &frame, &page], [50., 50.]), None);
    }

    #[test]
    fn container_hits_header_and_edge_not_interior_and_skips_hidden() {
        let mut frame = node(Tool::Frame, "frame", 100., 100., 1., false);
        frame.name = "Hero frame".into();
        let mut hidden_note = node(Tool::Note, "hidden", 100., 100., 5., false);
        hidden_note.hidden = true;
        let items = [&frame, &hidden_note];
        // Empty interior does not select the frame; hidden note is ignored.
        assert_eq!(hit_at(&items, [200., 180.], 1.0), None);
        assert!(in_rect(&items, [120., 120., 220., 220.]).iter().all(|&i| i != 1));
        // Border edge and header label select the frame.
        assert_eq!(hit_at(&items, [101., 180.], 1.0), Some(0));
        assert_eq!(hit_at(&items, [130., 84.], 1.0), Some(0));
    }

    #[test]
    fn handle_at_uses_screen_pixels() {
        let item = node(Tool::Rectangle, "r1", 100., 200., 1., false);
        for zoom in [0.1, 4.0] {
            let cam = Camera { x: 30., y: -20., zoom, flip_x: false };
            let corner = cam.to_screen([item.x + item.width, item.y]);
            assert_eq!(handle_at(&item, &cam, [corner[0] + 5., corner[1]]), Some(Handle::TopRight));
            assert_eq!(handle_at(&item, &cam, [corner[0] + 12., corner[1]]), None);
        }
    }

    #[test]
    fn side_band_grabs_the_whole_edge_inside_without_stealing_rotate_zones_or_small_boxes() {
        let cam = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let mut item = node(Tool::Rectangle, "img", 100., 200., 1., false);
        item.kind = Kind::Image;
        let (w, h) = (item.width, item.height);
        let (right, bottom) = (item.x + w, item.y + h);
        // Anywhere along a side, a few pixels inside it, not only at the midpoint handle.
        assert_eq!(handle_at(&item, &cam, [right - 3., item.y + 40.]), Some(Handle::Right));
        assert_eq!(handle_at(&item, &cam, [item.x + 30., item.y + 3.]), Some(Handle::Top));
        assert_eq!(handle_at(&item, &cam, [item.x + 30., bottom - 3.]), Some(Handle::Bottom));
        assert_eq!(handle_at(&item, &cam, [item.x + 3., item.y + 40.]), Some(Handle::Left));
        // Corner wins at the corner; the interior and the outside beyond 1 px do not resize.
        assert_eq!(handle_at(&item, &cam, [right - 3., item.y + 3.]), Some(Handle::TopRight));
        assert_eq!(handle_at(&item, &cam, [right - 12., item.y + 40.]), None);
        assert_eq!(handle_at(&item, &cam, [right + 3., item.y + 40.]), None);
        // The double-click press skips the band so a border double-click still focuses.
        let m = handle_metrics(false);
        assert_eq!(handle_at_with_band(&item, &cam, [right - 3., item.y + 40.], m, false), None);
        // A rotated item's band follows its side.
        item.rotation = 90.;
        let [cx, cy] = [item.x + w / 2., item.y + h / 2.];
        // Local Right side maps to the world bottom side after a quarter turn.
        assert_eq!(handle_at(&item, &cam, [cx + 30., cy + w / 2. - 3.]), Some(Handle::Right));
        // A side shorter than SIDE_HANDLES_MIN_PX on screen keeps its centre for moving.
        let tiny = Camera { zoom: 0.2, ..cam };
        item.rotation = 0.;
        assert_eq!(handle_at(&item, &tiny, tiny.to_screen([right - 2., item.y + 80.])), None);
    }

    #[test]
    fn overlay_computes_eight_handles_rotate_zones_dims_and_caption() {
        let mut item = node(Tool::Rectangle, "img", 100., 200., 1., false);
        item.kind = Kind::Image;
        item.width = 500.;
        item.height = 300.;
        item.name = "Moonlit ghost galleon".into();
        item.show_label = true;
        let cam = Camera { x: 0., y: 0., zoom: 1., flip_x: false };
        let ov = overlay(&item, &cam, None);
        assert_eq!(ov.handles.len(), 8);
        assert_eq!(ov.handles[1], [350., 200.]);
        assert_eq!(ov.rotate_zones.len(), 8);
        assert_eq!(ov.rotate_zones[0].edge, RotateEdge::Top);
        assert_eq!(ov.rotate_zones[0].center, [350., 186.]);
        assert_eq!(ov.rotate_zones[4].edge, RotateEdge::TopLeft);
        assert_eq!(ov.dimensions.as_deref(), Some("500 × 300"));
        assert_eq!(ov.caption.as_deref(), Some("Moonlit ghost galleon"));

        item.locked = true;
        let locked_ov = overlay(&item, &cam, None);
        assert!(locked_ov.handles.is_empty());
        assert!(locked_ov.rotate_zones.is_empty());
    }

    #[test]
    fn rotate_zones_hit_outside_edge_midpoints_and_respect_handles_rotation_zoom_and_lock() {
        let mut item = node(Tool::Rectangle, "r1", 100., 200., 1., false);
        let cam = Camera { x: 20., y: -10., zoom: 2., flip_x: false };
        let mid_top = cam.to_screen([item.x + item.width / 2., item.y]);
        let mid_right = cam.to_screen([item.x + item.width, item.y + item.height / 2.]);
        let mid_bottom = cam.to_screen([item.x + item.width / 2., item.y + item.height]);
        let mid_left = cam.to_screen([item.x, item.y + item.height / 2.]);

        // Inside each of the 4 zones (14 px outward in screen space, regardless of 2x zoom).
        assert_eq!(rotate_zone_at(&item, &cam, [mid_top[0] + 10., mid_top[1] - 14.]), Some(RotateEdge::Top));
        assert_eq!(rotate_zone_at(&item, &cam, [mid_right[0] + 14., mid_right[1]]), Some(RotateEdge::Right));
        assert_eq!(rotate_zone_at(&item, &cam, [mid_bottom[0], mid_bottom[1] + 14.]), Some(RotateEdge::Bottom));
        assert_eq!(rotate_zone_at(&item, &cam, [mid_left[0] - 14., mid_left[1]]), Some(RotateEdge::Left));

        // Outside the depth (26 px out) or tangent span (24 px sideways) misses.
        assert_eq!(rotate_zone_at(&item, &cam, [mid_top[0], mid_top[1] - 26.]), None);
        assert_eq!(rotate_zone_at(&item, &cam, [mid_top[0] + 24., mid_top[1] - 14.]), None);
        // On the edge-midpoint handle itself or on a corner: handle wins, not rotate.
        assert_eq!(handle_at(&item, &cam, mid_top), Some(Handle::Top));
        assert_eq!(rotate_zone_at(&item, &cam, mid_top), None);
        assert_eq!(rotate_zone_at(&item, &cam, cam.to_screen([item.x, item.y])), None);

        // Rotated 90° clockwise: local top edge moves to the right side (+x normal).
        item.rotation = 90.;
        let cam1 = Camera::default();
        let top_rotated = cam1.to_screen(to_world(&item, [item.width / 2., 0.]));
        assert_eq!(rotate_zone_at(&item, &cam1, [top_rotated[0] + 14., top_rotated[1]]), Some(RotateEdge::Top));
        assert_eq!(rotate_zone_at(&item, &cam1, [top_rotated[0], top_rotated[1] - 14.]), None);

        // Locked item gets no rotate zones or handles.
        item.locked = true;
        assert_eq!(rotate_zone_at(&item, &cam1, [top_rotated[0] + 14., top_rotated[1]]), None);
        assert_eq!(handle_at(&item, &cam1, top_rotated), None);
    }

    #[test]
    fn corner_rotate_zones_hit_outside_corners_only_and_respect_handles_rotation_and_flip() {
        let mut item = node(Tool::Rectangle, "r1", 100., 200., 1., false);
        let cam = Camera { x: 20., y: -10., zoom: 2., flip_x: false };
        let tl = cam.to_screen([item.x, item.y]);
        let tr = cam.to_screen([item.x + item.width, item.y]);
        let br = cam.to_screen([item.x + item.width, item.y + item.height]);
        let bl = cam.to_screen([item.x, item.y + item.height]);

        // Outside each of the 4 corner handles (~14 px out in screen space regardless of zoom).
        assert_eq!(rotate_zone_at(&item, &cam, [tl[0] - 14., tl[1] - 14.]), Some(RotateEdge::TopLeft));
        assert_eq!(rotate_zone_at(&item, &cam, [tr[0] + 14., tr[1] - 14.]), Some(RotateEdge::TopRight));
        assert_eq!(rotate_zone_at(&item, &cam, [br[0] + 14., br[1] + 14.]), Some(RotateEdge::BottomRight));
        assert_eq!(rotate_zone_at(&item, &cam, [bl[0] - 14., bl[1] + 14.]), Some(RotateEdge::BottomLeft));

        // On the corner handle itself (or within 8 px) -> resize handle wins, not rotate.
        assert_eq!(handle_at(&item, &cam, tl), Some(Handle::TopLeft));
        assert_eq!(rotate_zone_at(&item, &cam, tl), None);
        assert_eq!(handle_at(&item, &cam, [tl[0] - 5., tl[1] - 5.]), Some(Handle::TopLeft));
        assert_eq!(rotate_zone_at(&item, &cam, [tl[0] - 5., tl[1] - 5.]), None);

        // Inside the box or far beyond the corner zone -> neither handle nor rotate zone.
        assert_eq!(rotate_zone_at(&item, &cam, [tl[0] + 14., tl[1] + 14.]), None);
        assert_eq!(handle_at(&item, &cam, [tl[0] + 14., tl[1] + 14.]), None);
        assert_eq!(rotate_zone_at(&item, &cam, [tl[0] - 25., tl[1] - 25.]), None);
        // Plain hover outside an edge away from corners and midpoints -> none.
        assert_eq!(rotate_zone_at(&item, &cam, [tl[0] + 60., tl[1] - 14.]), None);

        // Rotated 90° clockwise: local TopLeft corner moves to the visual top-right.
        item.rotation = 90.;
        let cam1 = Camera::default();
        let tl_rot = cam1.to_screen(to_world(&item, [0., 0.]));
        assert_eq!(rotate_zone_at(&item, &cam1, [tl_rot[0] + 14., tl_rot[1] - 14.]), Some(RotateEdge::TopLeft));
        assert_eq!(rotate_zone_at(&item, &cam1, [tl_rot[0] - 14., tl_rot[1] + 14.]), None);

        // Horizontally mirrored camera flips the outward corner direction on screen.
        item.rotation = 0.;
        let flipped = Camera { x: 800., y: 0., zoom: 1., flip_x: true };
        let tl_flip = flipped.to_screen([item.x, item.y]);
        assert_eq!(rotate_zone_at(&item, &flipped, [tl_flip[0] + 14., tl_flip[1] - 14.]), Some(RotateEdge::TopLeft));
        assert_eq!(rotate_zone_at(&item, &flipped, [tl_flip[0] - 14., tl_flip[1] - 14.]), None);

        // Locked item gets no corner rotate zones.
        item.locked = true;
        assert_eq!(rotate_zone_at(&item, &cam1, cam1.to_screen([item.x, item.y]).map(|v| v - 14.)), None);
    }

    #[test]
    fn unselected_speech_bubble_external_tail_hits_and_marquees() {
        let mut bubble = node(Tool::Rectangle, "sb1", 100., 100., 1., false);
        bubble.width = 200.;
        bubble.height = 100.;
        bubble.shape = Some(ref_editor::ShapeKind::SpeechBubble);
        bubble.tail = Some([0.25, 1.5]); // tip at local [50, 150], world [150, 250]
        let items = [&bubble];

        // Clicking inside the protruding tail hits even when unselected; outside misses.
        assert_eq!(hit_at(&items, [150., 235.], 1.0), Some(0));
        assert_eq!(hit_at(&items, [260., 235.], 1.0), None);

        // Marquee covering only the protruding tail selects the bubble.
        assert_eq!(in_rect(&items, [140., 225., 20., 30.]), vec![0]);

        // Rotated 90° clockwise: local [50, 150] maps around center [200, 150] to world [100, 100] ->
        // dx = -50, dy = 100 => rotated = (200 - 100, 150 - 50) = [100, 100] wait:
        // let's use to_world directly for an interior point of the tail triangle.
        bubble.rotation = 90.;
        let tail_mid_world = to_world(&bubble, [50., 130.]);
        let items_rot = [&bubble];
        assert_eq!(hit_at(&items_rot, tail_mid_world, 1.0), Some(0));
        assert_eq!(
            in_rect(&items_rot, [tail_mid_world[0] - 5., tail_mid_world[1] - 5., 10., 10.]),
            vec![0]
        );
    }

    fn line_stroke(id: &str, ink: Option<ref_editor::Ink>) -> Node {
        let mut n = crate::fixtures::item(id, Kind::Path, 100., 100.);
        n.points = (0..=30).map(|i| [f64::from(i) * 10., 50.]).collect();
        (n.width, n.height, n.stroke_width, n.stroke) = (300., 100., 30., "#112233".into());
        n.ink = ink;
        n
    }

    fn erase_once(item: &Node, a: [f64; 2], b: [f64; 2]) -> bool {
        !erase_hits(&[item], a, b, 1., &HashSet::new(), &mut EraseCache::default()).is_empty()
    }

    #[test]
    fn erase_hit_uses_the_drawn_contour_not_the_widest_point() {
        let brush = line_stroke("brush", Some(ref_editor::Ink { thinning: 0.6, smoothing: 0.55, taper_start: 4., taper_end: 6. }));
        // Centreline y = 150. A pass over the thick middle hits.
        assert!(erase_once(&brush, [250., 135.], [250., 165.]));
        // 8 px beside the thin start tip misses: the contour there is only a pixel or two wide.
        assert!(!erase_once(&brush, [101., 158.], [101., 190.]));
        // The same pass beside a plain stroke of the same width (half width 15) hits.
        let plain = line_stroke("plain", None);
        assert!(erase_once(&plain, [101., 158.], [101., 190.]));
    }

    #[test]
    fn erase_contour_uses_nonzero_winding_in_self_overlap() {
        let square = [[0., 0.], [20., 0.], [20., 20.], [0., 20.]];
        let doubled: Vec<_> = square.iter().copied().cycle().take(8).collect();
        assert!(inside_contour([10., 10.], &doubled));
        assert!(!inside_contour([30., 10.], &doubled));
    }

    #[test]
    fn erase_hit_follows_rotation_and_flip() {
        let mut stroke = line_stroke("s", None);
        stroke.points = (0..=10).map(|i| [f64::from(i) * 10., 10.]).collect();
        (stroke.width, stroke.height, stroke.stroke_width) = (100., 20., 4.);
        // Local line (0..100, y 10) at x=100,y=100 turned a quarter: drawn as a vertical line through
        // the box centre (150, 110), from y 60 to 160.
        stroke.rotation = 90.;
        assert!(erase_once(&stroke, [150., 70.], [150., 70.]));
        assert!(!erase_once(&stroke, [110., 70.], [110., 70.]));
        // A line on the top edge of its box is drawn on the bottom edge after a vertical flip.
        stroke.rotation = 0.;
        stroke.points = vec![[0., 0.], [100., 0.]];
        stroke.flip_y = true;
        assert!(erase_once(&stroke, [150., 120.], [150., 120.]));
        assert!(!erase_once(&stroke, [150., 100.], [150., 100.]));
    }

    #[test]
    fn erase_skips_locked_hidden_and_non_stroke_items() {
        let (mut locked, mut hidden) = (line_stroke("l", None), line_stroke("h", None));
        (locked.locked, hidden.hidden) = (true, true);
        let rect = crate::fixtures::item("r", Kind::Rectangle, 100., 100.);
        let ok = line_stroke("ok", None);
        let items = [&locked, &hidden, &rect, &ok];
        let hits = erase_hits(&items, [200., 150.], [200., 150.], 1., &HashSet::new(), &mut EraseCache::default());
        assert_eq!(hits, vec![3]);
    }
}
