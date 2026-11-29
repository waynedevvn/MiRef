//! Pure item resizing ported from Studio's `resizeItem` and resize drag math.
use crate::select::Handle;
use ref_editor::{Kind, Node};

/// Resize `item` by dragging `handle` from `from` to `to` in world coordinates.
///
/// Only the dragged delta matters, so a handle on the selection box of an open path (inflated by
/// half the stroke, see [`crate::markup::ink_bounds`]) resizes the underlying path box by exactly
/// that delta: the stroke padding stays put and the frame follows the pointer edge.
pub fn resize(item: &Node, handle: Handle, from: [f64; 2], to: [f64; 2], shift: bool) -> Node {
    let (sa, ca) = item.rotation.to_radians().sin_cos();
    let wx = to[0] - from[0];
    let wy = to[1] - from[1];
    let dx = wx * ca + wy * sa;
    let dy = -wx * sa + wy * ca;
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
    let mut width = (item.width + horiz * dx).max(1.);
    let mut height = (item.height + vert * dy).max(1.);

    let keep_ratio = !item.free_ratio
        && !shift
        && !matches!(item.kind, Kind::Frame | Kind::Page | Kind::Rectangle | Kind::Ellipse | Kind::Table);
    if keep_ratio && item.width > 0. && item.height > 0. {
        let ratio = item.width / item.height;
        if vert == 0.0 {
            height = width / ratio;
        } else if horiz == 0.0 {
            width = height * ratio;
        } else if (dx / item.width).abs() > (dy / item.height).abs() {
            height = width / ratio;
        } else {
            width = height * ratio;
        }
    }

    let cx = (width - item.width) / 2. * horiz;
    let cy = (height - item.height) / 2. * vert;
    let sx = if item.width > 0. { width / item.width } else { 1. };
    let sy = if item.height > 0. { height / item.height } else { 1. };

    let mut next = item.clone();
    next.width = width;
    next.height = height;
    next.x = item.x + item.width / 2. + cx * ca - cy * sa - width / 2.;
    next.y = item.y + item.height / 2. + cx * sa + cy * ca - height / 2.;
    for point in &mut next.points {
        point[0] *= sx;
        point[1] *= sy;
    }
    if let Some(table) = &mut next.table {
        for col in &mut table.columns {
            *col *= sx;
        }
        for row_h in &mut table.heights {
            *row_h *= sy;
        }
    }
    if matches!(next.kind, Kind::Text | Kind::Note) {
        let base_scale = if item.text_scale == 0. { 1. } else { item.text_scale };
        next.text_scale = base_scale * sx;
        if let Some([bw, bh]) = next.text_box {
            next.text_box = Some([bw, bh * sy / sx]);
        }
    }
    if next.kind == Kind::Connector {
        next.start_binding = None;
        next.end_binding = None;
    }
    next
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
        assert_eq!((kept.width, kept.height), (400., 200.));
        assert_eq!((kept.x, kept.y), (0., 0.));

        let shifted = resize(&img, Handle::BottomRight, [200., 100.], [400., 140.], true);
        assert_eq!((shifted.width, shifted.height), (400., 140.));

        let free = image_node(true);
        let free_resized = resize(&free, Handle::BottomRight, [200., 100.], [400., 140.], false);
        assert_eq!((free_resized.width, free_resized.height), (400., 140.));
    }

    #[test]
    fn edge_midpoint_handles_resize_from_opposite_edge() {
        let rect = image_node(true);
        let top = resize(&rect, Handle::Top, [100., 0.], [100., -40.], false);
        assert_eq!((top.x, top.y, top.width, top.height), (0., -40., 200., 140.));

        let right = resize(&rect, Handle::Right, [200., 50.], [260., 50.], false);
        assert_eq!((right.x, right.y, right.width, right.height), (0., 0., 260., 100.));

        let locked_ratio = image_node(false);
        let kept_top = resize(&locked_ratio, Handle::Top, [100., 0.], [100., -50.], false);
        assert_eq!((kept_top.x, kept_top.y, kept_top.width, kept_top.height), (-50., -50., 300., 150.));
    }
}
