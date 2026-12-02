//! Line-end shapes (arrow, dot, bar) for connectors and straight lines, in item-local units.
//! The canvas, SVG export and PNG export all draw from these, so they match at any zoom.
use ref_editor::{LineEnd, Node};

/// One decoration at a line end.
#[derive(Clone, Debug, PartialEq)]
pub enum HeadShape {
    /// Open chevron, stroked: wing, tip, wing.
    Open([[f64; 2]; 3]),
    /// Filled disc: centre and radius.
    Dot([f64; 2], f64),
    /// Stroked segment across the line.
    Bar([[f64; 2]; 2]),
}

/// Head length for a stroke width; the classic 12-unit arrow up to width 2, then grows with the line.
pub fn size(stroke_width: f64) -> f64 { 12. * (stroke_width / 2.).max(1.) }

/// Shape for `end` at `tip`, with the line arriving from `from`.
pub fn shape(end: LineEnd, from: [f64; 2], tip: [f64; 2], stroke_width: f64) -> Option<HeadShape> {
    let s = size(stroke_width);
    let a = (tip[1] - from[1]).atan2(tip[0] - from[0]);
    let back = |angle: f64, len: f64| [tip[0] - len * angle.cos(), tip[1] - len * angle.sin()];
    match end {
        LineEnd::None => None,
        LineEnd::Arrow => Some(HeadShape::Open([back(a - 0.5, s), tip, back(a + 0.5, s)])),
        LineEnd::Dot => Some(HeadShape::Dot(tip, s * 0.3)),
        LineEnd::Bar => {
            let (n, h) = (a + std::f64::consts::FRAC_PI_2, s * 0.5);
            Some(HeadShape::Bar([[tip[0] + h * n.cos(), tip[1] + h * n.sin()], [tip[0] - h * n.cos(), tip[1] - h * n.sin()]]))
        }
    }
}

/// Shapes for both ends of a connector or open path (`points` relative to the item).
pub fn shapes(item: &Node) -> Vec<HeadShape> {
    let p = &item.points;
    if !item.has_heads() || p.len() < 2 {
        return Vec::new();
    }
    let [start, end] = item.heads();
    let start_tip = p[0];
    let start_from = p[1..]
        .iter()
        .copied()
        .find(|q| (q[0] - start_tip[0]).hypot(q[1] - start_tip[1]) >= 1.0)
        .unwrap_or(p[1]);
    let end_tip = p[p.len() - 1];
    let end_from = p[..p.len() - 1]
        .iter()
        .rev()
        .copied()
        .find(|q| (q[0] - end_tip[0]).hypot(q[1] - end_tip[1]) >= 1.0)
        .unwrap_or(p[p.len() - 2]);
    let start_len = (start_tip[0] - start_from[0]).hypot(start_tip[1] - start_from[1]);
    let end_len = (end_tip[0] - end_from[0]).hypot(end_tip[1] - end_from[1]);
    [
        (start_len >= 1e-3)
            .then(|| shape(start, start_from, start_tip, item.stroke_width))
            .flatten(),
        (end_len >= 1e-3)
            .then(|| shape(end, end_from, end_tip, item.stroke_width))
            .flatten(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path_node(pts: &[[f64; 2]], start_head: Option<LineEnd>, end_head: Option<LineEnd>) -> Node {
        let mut node: Node = serde_json::from_value(serde_json::json!({
            "id": "p1",
            "kind": "path",
            "x": 0.0,
            "y": 0.0,
            "width": 100.0,
            "height": 100.0,
            "rotation": 0.0,
            "opacity": 1.0,
            "z": 1.0,
            "locked": false,
            "name": "",
            "fill": "transparent",
            "stroke": "#111111",
            "strokeWidth": 2.0,
            "text": "",
            "fontSize": 16.0,
            "points": pts,
            "asset": null,
            "url": null,
            "comment": ""
        }))
        .expect("path node fixture");
        node.start_head = start_head;
        node.end_head = end_head;
        node
    }

    #[test]
    fn heads_scale_with_stroke_and_point_along_the_line() {
        let Some(HeadShape::Open([l, tip, r])) = shape(LineEnd::Arrow, [0., 0.], [100., 0.], 2.) else { panic!() };
        assert_eq!(tip, [100., 0.]);
        assert!(l[0] < 100. && r[0] < 100. && (l[1] + r[1]).abs() < 1e-9);
        assert_eq!(shape(LineEnd::Dot, [0., 0.], [0., 50.], 8.), Some(HeadShape::Dot([0., 50.], size(8.) * 0.3)));
        assert!(size(8.) > size(2.));
        let Some(HeadShape::Bar([a, b])) = shape(LineEnd::Bar, [0., 0.], [100., 0.], 2.) else { panic!() };
        assert!((a[0] - 100.).abs() < 1e-9 && (b[0] - 100.).abs() < 1e-9 && (a[1] + b[1]).abs() < 1e-9);
        assert_eq!(shape(LineEnd::None, [0., 0.], [1., 1.], 2.), None);
    }

    #[test]
    fn open_curved_five_point_path_orients_both_heads_along_end_segments() {
        // Starts going downward (0,0)->(0,30), curves right, ends going rightward (60,60)->(100,60).
        let item = path_node(
            &[[0., 0.], [0., 30.], [30., 60.], [60., 60.], [100., 60.]],
            Some(LineEnd::Arrow),
            Some(LineEnd::Arrow),
        );
        let out = shapes(&item);
        assert_eq!(out.len(), 2);

        // Start head points UP (-pi/2): wings lie below tip y=0 and symmetric around x=0.
        let HeadShape::Open([sl, stip, sr]) = &out[0] else { panic!("expected start arrow") };
        assert_eq!(*stip, [0., 0.]);
        assert!(sl[1] > 0. && sr[1] > 0. && (sl[0] + sr[0]).abs() < 1e-9);

        // End head points RIGHT (0 rad): wings lie left of tip x=100 and symmetric around y=60.
        let HeadShape::Open([el, etip, er]) = &out[1] else { panic!("expected end arrow") };
        assert_eq!(*etip, [100., 60.]);
        assert!(el[0] < 100. && er[0] < 100. && ((el[1] - 60.) + (er[1] - 60.)).abs() < 1e-9);
    }

    #[test]
    fn duplicate_end_vertices_walk_inward_past_coincident_points() {
        // Vertical stroke with coincident and sub-unit points at both start and end.
        let item = path_node(
            &[[0., 0.], [0., 0.], [0., 0.4], [0., 50.], [0., 99.6], [0., 100.], [0., 100.]],
            Some(LineEnd::Arrow),
            Some(LineEnd::Arrow),
        );
        let out = shapes(&item);
        assert_eq!(out.len(), 2);

        // Start arrow must point UP (-pi/2), not 0.0 rad (rightward).
        let HeadShape::Open([sl, stip, sr]) = &out[0] else { panic!("expected start arrow") };
        assert_eq!(*stip, [0., 0.]);
        assert!(sl[1] > 5. && sr[1] > 5. && (sl[0] + sr[0]).abs() < 1e-9);

        // End arrow must point DOWN (+pi/2), not 0.0 rad (rightward).
        let HeadShape::Open([el, etip, er]) = &out[1] else { panic!("expected end arrow") };
        assert_eq!(*etip, [0., 100.]);
        assert!(el[1] < 95. && er[1] < 95. && (el[0] + er[0]).abs() < 1e-9);
    }

    #[test]
    fn arrow_styled_freehand_stroke_gets_an_end_head_only() {
        let pts: Vec<[f64; 2]> = (0..12).map(|i| [i as f64 * 8., (i as f64 * 0.7).sin() * 10.]).collect();
        let node = path_node(&pts, None, Some(LineEnd::Arrow));
        let heads = shapes(&node);
        assert_eq!(heads.len(), 1, "one end head on a multi-point stroke");
    }

    #[test]
    fn closed_path_emits_no_heads() {
        let closed = path_node(
            &[[0., 0.], [50., 0.], [50., 50.], [0.2, 0.2]],
            Some(LineEnd::Arrow),
            Some(LineEnd::Arrow),
        );
        assert!(closed.is_closed_path() && !closed.has_heads());
        assert!(shapes(&closed).is_empty());
    }
}
