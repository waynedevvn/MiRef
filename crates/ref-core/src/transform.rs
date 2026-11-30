//! Pure transforms shared by pointer gestures and toolbar actions.
use crate::select::{self, Marquee};
use ref_editor::{CropShape, Kind, Node};

/// An ephemeral transform frame around the selection ink, used by handles and menu commands.
pub(crate) fn group_frame<'a>(members: impl Iterator<Item = &'a Node>) -> Node {
    // A sticker has a plain rectangular frame and uses proportional resize handles.
    static TEMPLATE: std::sync::LazyLock<Node> = std::sync::LazyLock::new(|| {
        crate::tool::place(crate::tool::Tool::Sticker, [0., 0.], 1., 0).unwrap()
    });
    let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut frame = TEMPLATE.clone();
    for item in members {
        let [x0, y0, x1, y1] = select::world_ink_bounds(item);
        let [left, top, right, bottom] = bounds;
        bounds = [left.min(x0), top.min(y0), right.max(x1), bottom.max(y1)];
        frame.locked |= item.locked;
    }
    let [x0, y0, x1, y1] = bounds;
    (frame.x, frame.y, frame.width, frame.height) = (x0, y0, x1 - x0, y1 - y0);
    frame
}

pub(crate) fn center(item: &Node) -> [f64; 2] {
    [item.x + item.width / 2., item.y + item.height / 2.]
}

/// Orbit each item about a shared pivot and turn its local axes by the same angle.
pub(crate) fn rotate_about(item: &Node, pivot: [f64; 2], delta: f64) -> Node {
    let [cx, cy] = center(item);
    let (dx, dy) = (cx - pivot[0], cy - pivot[1]);
    let (sin, cos) = delta.to_radians().sin_cos();
    let mut next = rotate(item, delta, false);
    next.x += dx * (cos - 1.) - dy * sin;
    next.y += dx * sin + dy * (cos - 1.);
    next
}

/// Reflect an item across a shared horizontal or vertical axis in board coordinates.
pub(crate) fn flip_about(item: &Node, pivot: [f64; 2], horizontal: bool) -> Node {
    let mut next = flip(item, horizontal);
    next.rotation = normalize_rotation(-item.rotation);
    if horizontal {
        next.x += 2. * (pivot[0] - center(item)[0]);
    } else {
        next.y += 2. * (pivot[1] - center(item)[1]);
    }
    next
}

/// Rotate an item by `delta` degrees, optionally snapping to fifteen degrees.
pub fn rotate(item: &Node, delta: f64, snap: bool) -> Node {
    let mut next = item.clone();
    let value = item.rotation + delta;
    next.rotation = if snap { (value / 15.0).round() * 15.0 } else { value };
    next
}

/// Rotate an item by a fixed step in degrees, normalized into `(-180, 180]`.
pub fn rotate_step(item: &Node, delta: f64) -> Node {
    let mut next = item.clone();
    next.rotation = normalize_rotation(item.rotation + delta);
    next
}

pub(crate) fn normalize_rotation(degrees: f64) -> f64 {
    let mut angle = (degrees + 180.0).rem_euclid(360.0) - 180.0;
    if angle == -180.0 { angle = 180.0; }
    if angle.abs() < 1e-9 { 0.0 } else { angle }
}

/// Reset rotation to zero while preserving mirroring, crop, and geometry.
pub fn reset_rotation(item: &Node) -> Node {
    let mut next = item.clone();
    next.rotation = 0.0;
    next
}

/// Whether an item is a raster image or GIF targeted by batch image commands.
pub fn is_image(item: &Node) -> bool {
    matches!(item.kind, Kind::Image | Kind::Gif)
}

/// Toggle horizontal or vertical mirroring.
pub fn flip(item: &Node, horizontal: bool) -> Node {
    let mut next = item.clone();
    if horizontal { next.flip_x = !next.flip_x; } else { next.flip_y = !next.flip_y; }
    next
}

/// Reset rotation and mirroring while preserving crop and geometry.
pub fn reset_transform(item: &Node) -> Node {
    let mut next = item.clone();
    next.rotation = 0.0;
    next.flip_x = false;
    next.flip_y = false;
    next
}

/// Restore the uncropped image rectangle, growing the item box so the visible pixels keep their scale.
pub fn reset_crop(item: &Node) -> Node {
    let mut next = item.clone();
    next.crop = None;
    next.crop_shape = CropShape::Rect;
    next.crop_mask = None;
    place_crop_window(item, &mut next, FULL_CROP);
    next
}

const MIN_CROP: f64 = 0.0001;
const CROP_EPS: f64 = 1e-9;
const CROP_HANDLE_RADIUS: f64 = 14.0;
const FULL_CROP: [f64; 4] = [0.0, 0.0, 1.0, 1.0];

pub(crate) fn has_crop(item: &Node) -> bool {
    item.crop.is_some() || item.crop_shape != CropShape::Rect || item.crop_mask.is_some()
}

/// Store a crop rectangle and move the item box with it, so the visible pixels keep their scale and
/// aspect (`Placed scale` stays the same on both axes).
pub(crate) fn set_crop_box(item: &Node, crop: [f64; 4]) -> Node {
    let mut next = set_crop_rect(item, crop);
    place_crop_window(item, &mut next, crop);
    next
}

/// Store a crop rectangle without moving the item box. Only a uniform content zoom (pinch in crop
/// mode) may resize the crop window under a fixed frame; any one-sided change must use
/// [`set_crop_box`] or the visible pixels stretch.
pub(crate) fn set_crop_rect(item: &Node, crop: [f64; 4]) -> Node {
    let mut next = item.clone();
    if crop == item.crop.unwrap_or(FULL_CROP) {
        return next;
    }
    // A new box has no lasso contour in source-image coordinates.
    if next.crop_shape == CropShape::Lasso {
        next.crop_shape = CropShape::Rect;
        next.crop_mask = None;
    }
    next.crop = normalize_crop(crop, next.crop_shape);
    next
}

fn normalize_crop(c: [f64; 4], shape: CropShape) -> Option<[f64; 4]> {
    let full = c[0].abs() <= CROP_EPS
        && c[1].abs() <= CROP_EPS
        && (1.0 - c[2]).abs() <= CROP_EPS
        && (1.0 - c[3]).abs() <= CROP_EPS;
    (!full || shape != CropShape::Rect).then_some(c)
}

fn local_delta(item: &Node, delta: [f64; 2]) -> [f64; 2] {
    let (s, c) = (-item.rotation).to_radians().sin_cos();
    [delta[0] * c - delta[1] * s, delta[0] * s + delta[1] * c]
}

fn local_point(item: &Node, world: [f64; 2]) -> [f64; 2] {
    let cx = item.x + item.width / 2.0;
    let cy = item.y + item.height / 2.0;
    let d = local_delta(item, [world[0] - cx, world[1] - cy]);
    [d[0] + item.width / 2.0, d[1] + item.height / 2.0]
}

/// Full source rectangle in the item's local coordinates, before its rotation and flips.
/// The saved crop maps to the existing item rectangle inside this preview.
pub fn crop_preview_rect(item: &Node) -> [f64; 4] {
    let [u, v, cw, ch] = item.crop.unwrap_or(FULL_CROP);
    let w = item.width / cw.max(MIN_CROP);
    let h = item.height / ch.max(MIN_CROP);
    [-u * w, -v * h, w, h]
}

/// Source-image coordinates under a world point while showing the entire image in crop mode.
pub(crate) fn crop_uv(item: &Node, world: [f64; 2]) -> [f64; 2] {
    let [x, y] = local_point(item, world);
    let [left, top, w, h] = crop_preview_rect(item);
    let x = if item.flip_x { item.width - x } else { x };
    let y = if item.flip_y { item.height - y } else { y };
    [(x - left) / w, (y - top) / h]
}

/// Start a shaped crop inside the full image or within its screen-space edge tolerance.
pub(crate) fn crop_start_uv(item: &Node, world: [f64; 2], zoom: f64) -> Option<[f64; 2]> {
    let uv = crop_uv(item, world);
    let clamped = uv.map(|v| v.clamp(0.0, 1.0));
    let [_, _, w, h] = crop_preview_rect(item);
    let dx = (uv[0] - clamped[0]) * w;
    let dy = (uv[1] - clamped[1]) * h;
    (dx.hypot(dy) * zoom <= CROP_HANDLE_RADIUS).then_some(clamped)
}

fn crop_world_point(item: &Node, [u, v]: [f64; 2]) -> [f64; 2] {
    let [left, top, w, h] = crop_preview_rect(item);
    let x = left + u * w;
    let y = top + v * h;
    let x = if item.flip_x { item.width - x } else { x };
    let y = if item.flip_y { item.height - y } else { y };
    select::to_world(item, [x, y])
}

/// The full source and crop window screen bounds, for the dimming and crop controls.
pub fn crop_screen_rects(item: &Node, camera: crate::camera::Camera) -> [[f32; 4]; 2] {
    let corners = [[0., 0.], [0., 1.], [1., 0.], [1., 1.]]
        .map(|uv| camera.to_screen(crop_world_point(item, uv)));
    let source = select::contour_bounds(&corners).unwrap_or_default().map(|v| v as f32);
    [source, crate::panels::selection::screen_box(item, camera)]
}

// The new window follows the pointer while the underlying source stays at its current transform.
fn place_crop_window(item: &Node, next: &mut Node, [u, v, cw, ch]: [f64; 4]) {
    if Some([u, v, cw, ch]) == item.crop || (item.crop.is_none() && [u, v, cw, ch] == FULL_CROP) {
        return;
    }
    let [_, _, w, h] = crop_preview_rect(item);
    let [cx, cy] = crop_world_point(item, [u + cw / 2.0, v + ch / 2.0]);
    next.width = w * cw;
    next.height = h * ch;
    next.x = cx - next.width / 2.0;
    next.y = cy - next.height / 2.0;
}

/// Project a live crop's source coordinates to board geometry for the scene layer.
pub(crate) fn crop_outline(item: &Node, shape: CropShape, points: &[[f64; 2]]) -> Option<Marquee> {
    let [u, v, width, height] = select::contour_bounds(points)?;
    if shape != CropShape::Lasso && (width < MIN_CROP || height < MIN_CROP) {
        return None;
    }
    let [_, _, w, h] = crop_preview_rect(item);
    match shape {
        CropShape::Ellipse => Some(Marquee::Ellipse {
            center: crop_world_point(item, [u + width / 2.0, v + height / 2.0]),
            radii: [width * w / 2.0, height * h / 2.0],
            rotation: item.rotation,
        }),
        CropShape::Lasso => Some(Marquee::Lasso(points.iter().map(|&p| crop_world_point(item, p)).collect())),
        CropShape::Rect => {
            let corners = [[u, v], [u + width, v], [u + width, v + height], [u, v + height]]
                .map(|p| crop_world_point(item, p));
            if item.rotation == 0.0 {
                select::contour_bounds(&corners).map(Marquee::Rect)
            } else {
                Some(Marquee::Lasso(corners.to_vec()))
            }
        }
    }
}

/// Project a saved shaped mask onto the uncropped image shown in crop mode.
pub(crate) fn committed_crop_outline(item: &Node) -> Option<Marquee> {
    let [u, v, width, height] = item.crop.unwrap_or(FULL_CROP);
    match item.crop_shape {
        CropShape::Rect => None,
        CropShape::Ellipse => crop_outline(item, CropShape::Ellipse, &[[u, v], [u + width, v + height]]),
        CropShape::Lasso => {
            let mask = item.crop_mask.as_deref().filter(|mask| mask.len() >= 3)?;
            Some(Marquee::Lasso(mask.iter().map(|&[x, y]| {
                crop_world_point(item, [u + x * width, v + y * height])
            }).collect()))
        }
    }
}

/// Store a crop drawn in full-image UVs. Its lasso is encoded relative to the crop rectangle.
pub(crate) fn crop_region(item: &Node, shape: CropShape, points: &[[f64; 2]]) -> Option<Node> {
    let rect @ [u, v, width, height] = select::contour_bounds(points)?;
    if width < MIN_CROP || height < MIN_CROP {
        return None;
    }
    let crop_mask = if shape == CropShape::Lasso {
        let mut contour: Vec<_> = points.iter().map(|p| [
            ((p[0] - u) / width).clamp(0.0, 1.0),
            ((p[1] - v) / height).clamp(0.0, 1.0),
        ]).collect();
        contour.dedup();
        if contour.first() == contour.last() {
            contour.pop();
        }
        let mut epsilon = 0.001;
        let mut simplified = crate::sketch::simplify(&contour, epsilon);
        while simplified.len() > 256 {
            epsilon *= 2.0;
            simplified = crate::sketch::simplify(&contour, epsilon);
        }
        if !select::has_polygon_area(&simplified) {
            return None;
        }
        Some(simplified)
    } else {
        None
    };
    let mut next = item.clone();
    next.crop = normalize_crop(rect, shape);
    next.crop_shape = shape;
    next.crop_mask = crop_mask;
    place_crop_window(item, &mut next, rect);
    Some(next)
}

/// Crop an image edge in local coordinates. `edge` is left, top, right, bottom.
pub fn crop(item: &Node, edge: usize, delta: f64) -> Node {
    let mut c = item.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let amount = delta / if edge % 2 == 0 { item.width.max(1.0) } else { item.height.max(1.0) };
    move_crop_edge(&mut c, edge, amount);
    set_crop_box(item, c)
}

fn move_crop_edge(c: &mut [f64; 4], edge: usize, amount: f64) {
    match edge {
        0 => { let right = c[0] + c[2]; c[0] = (c[0] + amount).clamp(0.0, right - MIN_CROP); c[2] = right - c[0]; }
        1 => { let bottom = c[1] + c[3]; c[1] = (c[1] + amount).clamp(0.0, bottom - MIN_CROP); c[3] = bottom - c[1]; }
        2 => c[2] = (c[2] + amount).clamp(MIN_CROP, 1.0 - c[0]),
        3 => c[3] = (c[3] + amount).clamp(MIN_CROP, 1.0 - c[1]),
        _ => {}
    }
}

/// Whether an item can enter crop mode.
pub fn crop_capable(item: &Node) -> bool {
    matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video)
}

/// Return which crop midpoint (0..4) or corner (4..8) lies within 14 screen pixels of `world`.
pub fn crop_handle_at(item: &Node, world: [f64; 2], zoom: f64) -> Option<usize> {
    let local = local_point(item, world);
    let (l, t, r, b) = (0., 0., item.width, item.height);
    let edges = [
        [l, (t + b) / 2.0],
        [(l + r) / 2.0, t],
        [r, (t + b) / 2.0],
        [(l + r) / 2.0, b],
        [l, t],
        [r, t],
        [r, b],
        [l, b],
    ];
    edges.iter().position(|point| (local[0] - point[0]).hypot(local[1] - point[1]) * zoom <= CROP_HANDLE_RADIUS)
}

/// Whether `world` falls inside the item's active crop rectangle in item-local space.
pub fn point_in_crop_frame(item: &Node, world: [f64; 2]) -> bool {
    let [x, y] = local_point(item, world);
    (0.0..=item.width).contains(&x) && (0.0..=item.height).contains(&y)
}

/// Drag a crop midpoint (0..4) or corner (4..8) by a world-space delta.
pub fn crop_drag(item: &Node, handle: usize, delta: [f64; 2]) -> Node {
    let edges = match handle {
        0..=3 => &[handle][..],
        4 => &[0, 1],
        5 => &[2, 1],
        6 => &[2, 3],
        7 => &[0, 3],
        _ => return item.clone(),
    };
    let [dx, dy] = local_delta(item, delta);
    let [_, _, w, h] = crop_preview_rect(item);
    let mut rect = item.crop.unwrap_or(FULL_CROP);
    for &edge in edges {
        let (delta, flip) = if edge % 2 == 0 { (dx / w, item.flip_x) } else { (dy / h, item.flip_y) };
        let (edge, delta) = if flip { (edge ^ 2, -delta) } else { (edge, delta) };
        if delta != 0.0 {
            move_crop_edge(&mut rect, edge, delta);
        }
    }
    set_crop_box(item, rect)
}

/// Pan the image inside its fixed crop frame by a world-space drag delta.
/// Keeps the item's on-board frame unchanged and clamps so the image always covers the frame.
pub fn crop_pan(item: &Node, delta: [f64; 2]) -> Node {
    let mut next = item.clone();
    let Some(mut c) = item.crop else { return next; };
    let d = local_delta(item, delta);
    let sx = if item.flip_x { 1.0 } else { -1.0 };
    let sy = if item.flip_y { 1.0 } else { -1.0 };
    let [_, _, w, h] = crop_preview_rect(item);
    let max_x = (1.0 - c[2]).max(0.0);
    let max_y = (1.0 - c[3]).max(0.0);
    c[0] = (c[0] + sx * d[0] / w).clamp(0.0, max_x);
    c[1] = (c[1] + sy * d[1] / h).clamp(0.0, max_y);
    next.crop = normalize_crop(c, item.crop_shape);
    next
}

/// Scale the image inside its fixed crop frame around a world-space cursor point.
/// `scale > 1.0` magnifies the image (shrinking the crop rect); `scale < 1.0` zooms out.
/// Keeps the item's on-board frame unchanged and clamps uniformly so the image always covers the frame.
/// In crop mode the cursor may be anywhere over the full source, and resizing clears a lasso.
pub fn crop_scale(item: &Node, world: [f64; 2], scale: f64, full_view: bool) -> Node {
    if !scale.is_finite() || scale <= 0.0 || scale == 1.0 {
        return item.clone();
    }
    let c = item.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let cw0 = c[2].clamp(MIN_CROP, 1.0);
    let ch0 = c[3].clamp(MIN_CROP, 1.0);
    let min_k = (MIN_CROP / cw0).max(MIN_CROP / ch0);
    let max_k = (1.0 / cw0).min(1.0 / ch0);
    let k = (1.0 / scale).clamp(min_k, max_k);
    let cw = (cw0 * k).clamp(MIN_CROP, 1.0);
    let ch = (ch0 * k).clamp(MIN_CROP, 1.0);
    let [u, v] = crop_uv(item, world);
    let u = if full_view { u.clamp(0., 1.) } else { u.clamp(c[0], c[0] + cw0) };
    let v = if full_view { v.clamp(0., 1.) } else { v.clamp(c[1], c[1] + ch0) };
    // Keep the image point under the cursor at the same relative place in the crop rect.
    let cx = (u - (u - c[0]) * k).clamp(0.0, (1.0 - cw).max(0.0));
    let cy = (v - (v - c[1]) * k).clamp(0.0, (1.0 - ch).max(0.0));
    let crop = [cx, cy, cw, ch];
    if full_view {
        // Pinch over the full source zooms the source pixels uniformly around the cursor; the crop
        // window keeps its frame (uniform, so the visible aspect ratio never distorts).
        return set_crop_rect(item, crop);
    }
    let mut next = item.clone();
    next.crop = normalize_crop(crop, item.crop_shape);
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{place, Tool};

    fn image_node(x: f64, y: f64, width: f64, height: f64, crop: Option<[f64; 4]>) -> Node {
        let mut n = place(Tool::Rectangle, [x + width / 2.0, y + height / 2.0], 1.0, 0).unwrap();
        n.id = "img".into();
        n.kind = Kind::Image;
        n.x = x;
        n.y = y;
        n.width = width;
        n.height = height;
        n.crop = crop;
        n
    }

    fn assert_crop_near(actual: Option<[f64; 4]>, expected: [f64; 4]) {
        let c = actual.expect("expected Some(crop)");
        for (a, e) in c.iter().zip(expected) {
            assert!((a - e).abs() < 1e-9, "actual={c:?}, expected={expected:?}");
        }
    }

    #[test]
    fn lasso_crop_box_resizes_clear_the_mask_and_translations_keep_it() {
        let image = image_node(0., 0., 200., 100., None);
        let cropped = crop_region(&image, CropShape::Lasso, &[[0.25, 0.25], [0.75, 0.25], [0.5, 0.75]]).unwrap();
        let pan = crop_pan(&cropped, [10., 5.]);
        let content_zoom = crop_scale(&cropped, [100., 50.], 2., false);
        for moved in [pan, content_zoom] {
            assert_ne!(moved.crop, cropped.crop);
            assert_eq!(moved.crop_shape, CropShape::Lasso);
            assert_eq!(moved.crop_mask, cropped.crop_mask);
        }
        assert_eq!(crop(&cropped, 2, 0.), cropped);
        for resized in [crop(&cropped, 2, -20.), crop_scale(&cropped, [100., 50.], 2., true)] {
            assert_ne!(resized.crop, cropped.crop);
            assert_eq!(resized.crop_shape, CropShape::Rect);
            assert!(resized.crop_mask.is_none());
        }
    }

    #[test]
    fn lasso_crop_is_invariant_under_image_resize() {
        let image = image_node(100.0, 50.0, 200.0, 100.0, None);
        let cropped = crop_region(&image, CropShape::Lasso, &[[0.25, 0.25], [0.75, 0.25], [0.5, 0.75]]).unwrap();
        let resized = crate::resize::resize(&cropped, select::Handle::BottomRight, [250.0, 125.0], [350.0, 175.0], false);
        assert_eq!((resized.width, resized.height), (200.0, 100.0));
        assert_eq!(resized.crop, cropped.crop);
        assert_eq!(resized.crop_shape, CropShape::Lasso);
        assert_eq!(resized.crop_mask, cropped.crop_mask);
    }

    #[test]
    fn lasso_crop_simplifies_dense_contours_with_a_vertex_cap() {
        let image = image_node(0.0, 0.0, 200.0, 100.0, None);
        let mut points: Vec<_> = (0..512)
            .map(|i| [f64::from(i) / 511.0, f64::from(i % 2) * 0.02])
            .collect();
        points.extend([[1.0, 1.0], [0.0, 1.0]]);
        let cropped = crop_region(&image, CropShape::Lasso, &points).unwrap();
        let mask = cropped.crop_mask.unwrap();
        assert_eq!(cropped.crop, Some([0.0, 0.0, 1.0, 1.0]));
        assert!((3..=256).contains(&mask.len()));
        assert!(mask.iter().flatten().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    fn markup_render_committed_lasso_projects_into_the_full_flipped_rotated_image() {
        let mut image = crate::library::item("image", Kind::Image, 30., 40.);
        image.width = 100.;
        image.height = 80.;
        image.rotation = 90.;
        image.flip_x = true;
        image.flip_y = true;
        image.crop = Some([0.1, 0.25, 0.4, 0.5]);
        image.crop_shape = CropShape::Lasso;
        image.crop_mask = Some(vec![[0., 0.], [1., 0.], [0.5, 1.]]);

        let Some(Marquee::Lasso(outline)) = committed_crop_outline(&image) else {
            panic!("expected a projected lasso");
        };
        for ([x, y], [ex, ey]) in outline.into_iter().zip([[40., 130.], [40., 30.], [120., 80.]]) {
            assert!((x - ex).abs() < 1e-9 && (y - ey).abs() < 1e-9, "{x}, {y}");
        }
    }

    #[test]
    fn crop_pan_moves_crop_rect_keeps_frame_fixed_and_clamps() {
        let img = image_node(100., 50., 200., 100., Some([0.25, 0.25, 0.5, 0.5]));
        // Dragging image right by +40 (20% of width) shifts crop left by 0.20 * 0.5 = 0.10.
        let panned = crop_pan(&img, [40., -20.]);
        assert_eq!((panned.x, panned.y, panned.width, panned.height), (100., 50., 200., 100.));
        assert_crop_near(panned.crop, [0.15, 0.35, 0.5, 0.5]);

        // Dragging far beyond either edge clamps so the image always covers the frame.
        let clamped_tl = crop_pan(&img, [500., 500.]);
        assert_crop_near(clamped_tl.crop, [0.0, 0.0, 0.5, 0.5]);
        let clamped_br = crop_pan(&img, [-500., -500.]);
        assert_crop_near(clamped_br.crop, [0.5, 0.5, 0.5, 0.5]);

        // Uncropped image stays uncropped (cannot expose empty space).
        let full = image_node(100., 50., 200., 100., None);
        assert_eq!(crop_pan(&full, [40., 20.]).crop, None);
    }

    #[test]
    fn crop_pan_respects_rotation_and_flip() {
        // Rotated 90 deg clockwise: world +Y (down) maps to item-local +X (right).
        let mut rotated = image_node(100., 50., 200., 100., Some([0.25, 0.25, 0.5, 0.5]));
        rotated.rotation = 90.0;
        let panned = crop_pan(&rotated, [0., 40.]);
        assert_eq!((panned.x, panned.y, panned.width, panned.height, panned.rotation), (100., 50., 200., 100., 90.0));
        assert_crop_near(panned.crop, [0.15, 0.25, 0.5, 0.5]);

        // Horizontal flip reverses X pan direction in source UV space.
        let mut flipped = image_node(100., 50., 200., 100., Some([0.25, 0.25, 0.5, 0.5]));
        flipped.flip_x = true;
        let fp = crop_pan(&flipped, [40., 0.]);
        assert_crop_near(fp.crop, [0.35, 0.25, 0.5, 0.5]);
    }

    #[test]
    fn crop_scale_zooms_around_cursor_keeps_frame_fixed_and_clamps() {
        let img = image_node(100., 100., 200., 100., Some([0.2, 0.2, 0.4, 0.4]));
        // Cursor at (250, 125) -> u = 0.75, v = 0.25 -> source UV = (0.5, 0.3).
        let zoomed = crop_scale(&img, [250., 125.], 2.0, false);
        assert_eq!((zoomed.x, zoomed.y, zoomed.width, zoomed.height), (100., 100., 200., 100.));
        assert_crop_near(zoomed.crop, [0.35, 0.25, 0.2, 0.2]);
        let c = zoomed.crop.unwrap();
        // Verify source UV under cursor is unchanged.
        assert!((c[0] + 0.75 * c[2] - 0.5).abs() < 1e-9);
        assert!((c[1] + 0.25 * c[3] - 0.3).abs() < 1e-9);

        // Zooming out clamps uniformly at full coverage without distortion.
        let full = crop_scale(&zoomed, [250., 125.], 0.05, false);
        assert_eq!(full.crop, None);

        // Non-square crop clamped uniformly when one axis hits 1.0 first.
        let wide = image_node(0., 0., 200., 100., Some([0.2, 0.1, 0.4, 0.8]));
        let maxed = crop_scale(&wide, [100., 50.], 0.1, false);
        assert_crop_near(maxed.crop, [0.15, 0.0, 0.5, 1.0]);

        // Zooming in on an uncropped image starts a crop centered around the cursor.
        let uncropped = image_node(0., 0., 200., 100., None);
        let in_center = crop_scale(&uncropped, [100., 50.], 2.0, false);
        assert_crop_near(in_center.crop, [0.25, 0.25, 0.5, 0.5]);
        // Zooming out on an uncropped image stays None.
        assert_eq!(crop_scale(&uncropped, [100., 50.], 0.5, false).crop, None);
    }

    #[test]
    fn one_sided_crop_shrinks_the_item_box_and_keeps_the_pixel_scale() {
        let image = image_node(100., 50., 200., 100., None);
        // (edge, drag delta, x, y, width, height): the opposite edge stays put and the box follows
        // the crop window, so "Placed scale" stays identical on both axes.
        for (edge, delta, expected) in [
            (0usize, 50.0, (150., 50., 150., 100.)),
            (2, -50.0, (100., 50., 150., 100.)),
            (1, 25.0, (100., 75., 200., 75.)),
            (3, -25.0, (100., 50., 200., 75.)),
        ] {
            let cropped = crop(&image, edge, delta);
            assert_eq!(
                (cropped.x, cropped.y, cropped.width, cropped.height),
                expected,
                "edge {edge}"
            );
            let c = cropped.crop.expect("cropped");
            let scale_x = cropped.width / (image.width * c[2]);
            let scale_y = cropped.height / (image.height * c[3]);
            assert!(
                (scale_x - 1.0).abs() < 1e-9 && (scale_y - 1.0).abs() < 1e-9,
                "edge {edge}: placed scale {scale_x} x {scale_y}"
            );
        }

        // Reset grows the box back to the full source at the same pixel scale.
        let cropped = crop(&image, 0, 50.0);
        let reset = reset_crop(&cropped);
        assert_eq!(reset.crop, None);
        assert_eq!((reset.x, reset.y, reset.width, reset.height), (100., 50., 200., 100.));

        // Shaped crops take the same box change.
        let ellipse = crop_region(&image, CropShape::Ellipse, &[[0.25, 0.25], [0.75, 0.75]]).unwrap();
        assert_eq!((ellipse.x, ellipse.y, ellipse.width, ellipse.height), (150., 75., 100., 50.));
        assert_eq!(crop_uv(&ellipse, [200., 100.]), [0.5, 0.5]);
        // A freehand crop keeps its contour and shrinks the box the same way.
        let lasso = crop_region(&image, CropShape::Lasso, &[[0.25, 0.25], [0.75, 0.25], [0.5, 0.75]]).unwrap();
        assert_eq!((lasso.x, lasso.y, lasso.width, lasso.height), (150., 75., 100., 50.));
        assert!(lasso.crop_mask.is_some());
    }

    #[test]
    fn crop_mode_scales_around_cursor_on_the_full_source() {
        let img = image_node(100., 50., 200., 100., Some([0.25, 0.25, 0.5, 0.5]));
        // The visible window occupies UV [0.25, 0.75] in each axis.
        let zoomed = crop_scale(&img, [250., 75.], 2.0, true);
        assert_crop_near(zoomed.crop, [0.4375, 0.3125, 0.25, 0.25]);
        assert_eq!(crop_uv(&zoomed, [250., 75.]), crop_uv(&img, [250., 75.]));
    }

    #[test]
    fn crop_scale_works_for_rotated_item() {
        // Item at (100, 100) size 200x100, center (200, 150), rotated 90 deg CW.
        // World point (200, 200) is 50 units below center -> local (150, 50) -> u = 0.75, v = 0.5.
        let mut rotated = image_node(100., 100., 200., 100., Some([0.2, 0.2, 0.4, 0.4]));
        rotated.rotation = 90.0;
        let zoomed = crop_scale(&rotated, [200., 200.], 2.0, false);
        assert_eq!((zoomed.x, zoomed.y, zoomed.width, zoomed.height, zoomed.rotation), (100., 100., 200., 100., 90.0));
        let c = zoomed.crop.unwrap();
        // Original UV at (u=0.75, v=0.5) was (0.5, 0.4); must remain pinned.
        assert!((c[0] + 0.75 * c[2] - 0.5).abs() < 1e-9);
        assert!((c[1] + 0.5 * c[3] - 0.4).abs() < 1e-9);
    }
}
