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
    let width = item.width + horiz * dx;
    let height = item.height + vert * dy;

    let keep_ratio = !item.free_ratio
        && !shift
        && !matches!(item.kind, Kind::Frame | Kind::Page | Kind::Rectangle | Kind::Ellipse | Kind::Table);
    let (width, height) = if keep_ratio && item.width > 0. && item.height > 0. {
        let ratio = item.width / item.height;
        if vert == 0.0 {
            let width = width.max(1.);
            (width, width / ratio)
        } else if horiz == 0.0 {
            let height = height.max(1.);
            (height * ratio, height)
        } else {
            // Project the signed corner position onto the original diagonal, then clamp
            // the uniform scale so the shorter side stays at least one world unit.
            let (w, h) = (item.width, item.height);
            let scale = ((w * width + h * height) / (w * w + h * h)).max(1. / w.min(h));
            (w * scale, h * scale)
        }
    } else {
        (width.max(1.), height.max(1.))
    };

    let cx = (width - item.width) / 2. * horiz;
    let cy = (height - item.height) / 2. * vert;
    let sx = if item.width > 0. { width / item.width } else { 1. };
    let sy = if item.height > 0. { height / item.height } else { 1. };

    let mut next = item.clone();
    next.width = width;
    next.height = height;
    next.x = item.x + item.width / 2. + cx * ca - cy * sa - width / 2.;
    next.y = item.y + item.height / 2. + cx * sa + cy * ca - height / 2.;
    scale_contents(&mut next, sx, sy);
    if next.kind == Kind::Connector {
        next.start_binding = None;
        next.end_binding = None;
    }
    next
}

/// Scale every member using the same anchored change to the group's frame.
pub(crate) fn resize_group(
    frame: &Node,
    members: &[Node],
    handle: Handle,
    from: [f64; 2],
    to: [f64; 2],
) -> Vec<Node> {
    if !(frame.width > 0. && frame.height > 0.) {
        return members.to_vec();
    }
    // A uniform scale keeps rotated members representable as rectangles without shear.
    let resized = resize(frame, handle, from, to, false);
    let scale = resized.width / frame.width;
    if !scale.is_finite() || scale <= 0. || scale == 1. {
        return members.to_vec();
    }
    members
        .iter()
        .map(|item| {
            let mut next = item.clone();
            next.x = resized.x + (item.x - frame.x) * scale;
            next.y = resized.y + (item.y - frame.y) * scale;
            next.width *= scale;
            next.height *= scale;
            next.stroke_width = (item.stroke_width * scale).min(4096.);
            next.corner_radius = next.corner_radius.map(|r| r * scale);
            if !matches!(item.kind, Kind::Text | Kind::Note) {
                next.font_size = (item.font_size * scale).min(4096.);
            }
            scale_contents(&mut next, scale, scale);
            next
        })
        .collect()
}

fn scale_contents(next: &mut Node, sx: f64, sy: f64) {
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
                ("past the anchor", [-250., -150.], [2., 1.]),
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
}
