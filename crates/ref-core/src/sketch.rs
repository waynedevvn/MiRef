//! Algorithms used by the Preview-style Pen and Sketch tools.
//!
//! The recognizer intentionally returns only geometry. Gesture handling decides
//! how that geometry is represented as a `ref_editor::Node`.

#[derive(Debug, Clone, PartialEq)]
pub enum RecognizedShape {
    Line([f64; 2], [f64; 2]),
    Arrow([f64; 2], [f64; 2]),
    Rectangle([f64; 4]),
    Ellipse([f64; 4]),
    Polygon {
        bounds: [f64; 4],
        sides: u8,
    },
    Star {
        bounds: [f64; 4],
        points: u8,
        ratio: f64,
    },
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length_squared = dx * dx + dy * dy;
    if length_squared == 0.0 {
        return distance(p, a);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length_squared).clamp(0.0, 1.0);
    distance(p, [a[0] + t * dx, a[1] + t * dy])
}

fn simplified_indices(
    len: usize,
    error: impl Fn(usize, usize, usize) -> f64,
    epsilon: f64,
) -> Vec<usize> {
    if len < 2 {
        return (0..len).collect();
    }
    let mut indices = vec![0];
    let mut spans = vec![(0, len - 1)];
    while let Some((start, end)) = spans.pop() {
        let mut split = None;
        let mut max_error = epsilon;
        for i in start + 1..end {
            let distance = error(i, start, end);
            if distance > max_error {
                split = Some(i);
                max_error = distance;
            }
        }
        if let Some(mid) = split {
            spans.push((mid, end));
            spans.push((start, mid));
        } else {
            indices.push(end);
        }
    }
    indices
}

fn geometric_indices(points: &[[f64; 2]], epsilon: f64) -> Vec<usize> {
    simplified_indices(
        points.len(),
        |i, a, b| segment_distance(points[i], points[a], points[b]),
        epsilon,
    )
}

// Shared by freehand drawing and lasso crop contours.
pub(crate) fn simplify(points: &[[f64; 2]], epsilon: f64) -> Vec<[f64; 2]> {
    geometric_indices(points, epsilon)
        .into_iter()
        .map(|i| points[i])
        .collect()
}

const CATMULL_ROM_STEPS: u32 = 4;

fn catmull_rom(points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let mut out = Vec::with_capacity(points.len() * CATMULL_ROM_STEPS as usize);
    out.push(points[0]);
    for i in 0..points.len() - 1 {
        let p0 = if i == 0 { points[i] } else { points[i - 1] };
        let p1 = points[i];
        let p2 = points[i + 1];
        let p3 = if i + 2 < points.len() {
            points[i + 2]
        } else {
            p2
        };
        for step in 1..=CATMULL_ROM_STEPS {
            let t = f64::from(step) / f64::from(CATMULL_ROM_STEPS);
            let t2 = t * t;
            let t3 = t2 * t;
            out.push([
                0.5 * ((2.0 * p1[0])
                    + (-p0[0] + p2[0]) * t
                    + (2.0 * p0[0] - 5.0 * p1[0] + 4.0 * p2[0] - p3[0]) * t2
                    + (-p0[0] + 3.0 * p1[0] - 3.0 * p2[0] + p3[0]) * t3),
                0.5 * ((2.0 * p1[1])
                    + (-p0[1] + p2[1]) * t
                    + (2.0 * p0[1] - 5.0 * p1[1] + 4.0 * p2[1] - p3[1]) * t2
                    + (-p0[1] + 3.0 * p1[1] - 3.0 * p2[1] + p3[1]) * t3),
            ]);
        }
    }
    out
}

/// Smooth a freehand stroke with radial deduplication, RDP, and Catmull-Rom.
pub fn smooth_freehand(
    points: &[[f64; 2]],
    pressures: Option<&[u8]>,
    zoom: f64,
) -> (Vec<[f64; 2]>, Option<Vec<u8>>) {
    let scale = zoom.max(1e-3);
    let pressures = pressures.filter(|input| input.len() == points.len());
    let mut sampled: Vec<([f64; 2], u8)> = Vec::new();
    let mut previous = None;
    for (i, &point) in points.iter().enumerate() {
        if !point.iter().all(|p| p.is_finite()) {
            continue;
        }
        let sample = (point, pressures.map_or(0, |values| values[i]));
        // Keep fine spatial samples when their pressure differs materially.
        if sampled.last().is_none_or(|&(p, pressure)| {
            distance(p, point) >= 1.5 / scale || pressure.abs_diff(sample.1) >= 4
        }) {
            sampled.push(sample);
        }
        previous = Some(sample);
    }
    if let Some(last) = previous
        && sampled.last().is_some_and(|sample| sample.0 != last.0)
    {
        sampled.push(last);
    }
    let mut lengths = vec![0.0];
    for pair in sampled.windows(2) {
        lengths.push(lengths.last().unwrap() + distance(pair[0].0, pair[1].0));
    }
    let indices = simplified_indices(
        sampled.len(),
        |i, a, b| {
            let position_error =
                segment_distance(sampled[i].0, sampled[a].0, sampled[b].0) * scale / 0.75;
            let span_length = lengths[b] - lengths[a];
            let t = if span_length > 0.0 {
                (lengths[i] - lengths[a]) / span_length
            } else {
                0.0
            };
            let expected = lerp_pressure(sampled[a].1, sampled[b].1, t);
            let pressure_error = (f64::from(sampled[i].1) - expected).abs() / 3.0;
            position_error.max(pressure_error)
        },
        1.0,
    );
    let simplified: Vec<_> = indices.iter().map(|&i| sampled[i].0).collect();
    let smoothed = catmull_rom(&simplified);
    let pressure_out = pressures.and_then(|_| {
        let mut values: Vec<_> = indices.iter().map(|&i| sampled[i].1).collect();
        if !values.windows(2).any(|pair| pair[0] != pair[1]) {
            return None;
        }
        if values.len() >= 3 {
            let mut interpolated = Vec::with_capacity(smoothed.len());
            interpolated.push(values[0]);
            for pair in values.windows(2) {
                for step in 1..=CATMULL_ROM_STEPS {
                    let t = f64::from(step) / f64::from(CATMULL_ROM_STEPS);
                    interpolated.push(lerp_pressure(pair[0], pair[1], t).round() as u8);
                }
            }
            values = interpolated;
        }
        Some(values)
    });
    (smoothed, pressure_out)
}

fn lerp_pressure(start: u8, end: u8, t: f64) -> f64 {
    f64::from(start) + t * (f64::from(end) - f64::from(start))
}

fn arc_length(points: &[[f64; 2]]) -> f64 {
    points.windows(2).map(|w| distance(w[0], w[1])).sum()
}

fn polygon_area(poly: &[[f64; 2]]) -> f64 {
    poly.iter()
        .enumerate()
        .map(|(i, p)| {
            let q = poly[(i + 1) % poly.len()];
            p[0] * q[1] - q[0] * p[1]
        })
        .sum::<f64>()
        .abs()
        * 0.5
}

fn corner_angles(poly: &[[f64; 2]]) -> Vec<f64> {
    (0..poly.len())
        .map(|i| {
            let a = poly[(i + poly.len() - 1) % poly.len()];
            let b = poly[i];
            let c = poly[(i + 1) % poly.len()];
            let u = [a[0] - b[0], a[1] - b[1]];
            let v = [c[0] - b[0], c[1] - b[1]];
            let den = (u[0].hypot(u[1]) * v[0].hypot(v[1])).max(1e-9);
            (u[0] * v[0] + u[1] * v[1]) / den
        })
        .collect()
}

fn axis_aligned(poly: &[[f64; 2]]) -> bool {
    let limit = 18.0_f64.to_radians();
    poly.iter().enumerate().all(|(i, a)| {
        let b = poly[(i + 1) % poly.len()];
        let angle = (b[1] - a[1])
            .atan2(b[0] - a[0])
            .rem_euclid(std::f64::consts::PI / 2.0);
        angle.min(std::f64::consts::PI / 2.0 - angle) <= limit
    })
}

fn arrow_shape(points: &[[f64; 2]], corners: &[usize], total: f64) -> Option<RecognizedShape> {
    let start = points[0];
    for (i, &tip_index) in corners.iter().enumerate().skip(1) {
        let head = &corners[i + 1..];
        if !matches!(head.len(), 1 | 3) {
            continue;
        }
        let tip = points[tip_index];
        let shaft = distance(start, tip);
        if shaft < total * 0.5 || shaft / arc_length(&points[..=tip_index]) < 0.92 {
            continue;
        }
        let [dx, dy] = [(tip[0] - start[0]) / shaft, (tip[1] - start[1]) / shaft];
        let wing = |index: usize| -> Option<f64> {
            let [x, y] = [points[index][0] - tip[0], points[index][1] - tip[1]];
            let length = x.hypot(y);
            let side = dx * y - dy * x;
            ((total * 0.05..=total * 0.35).contains(&length)
                && dx * x + dy * y < -0.35 * length
                && side.abs() >= 0.12 * length)
                .then_some(side)
        };
        let valid = match *head {
            [end] => wing(end).is_some() && arc_length(&points[tip_index..]) <= total * 0.35,
            [first, revisit, end] => {
                // A full V is drawn wing-to-tip-to-wing after the shaft.
                distance(tip, points[revisit]) <= total * 0.035
                    && arc_length(&points[tip_index..]) <= total * 0.5
                    && matches!((wing(first), wing(end)), (Some(a), Some(b)) if a * b < 0.0)
            }
            _ => false,
        };
        if valid {
            return Some(RecognizedShape::Arrow(start, tip));
        }
    }
    None
}

fn turn(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
}

fn turns(corners: &[[f64; 2]]) -> impl Iterator<Item = f64> + '_ {
    let n = corners.len();
    (0..n).map(move |i| turn(corners[(i + n - 1) % n], corners[i], corners[(i + 1) % n]))
}

fn radial_center(corners: &[[f64; 2]]) -> [f64; 2] {
    let sum = corners
        .iter()
        .fold([0.0, 0.0], |[x, y], p| [x + p[0], y + p[1]]);
    sum.map(|v| v / corners.len() as f64)
}

// A simple radial contour advances in one direction and goes around exactly once.
fn winds_once(corners: &[[f64; 2]], center: [f64; 2]) -> bool {
    let mut positive = 0.0;
    let mut negative = 0.0;
    let angle = |p: [f64; 2]| (p[1] - center[1]).atan2(p[0] - center[0]);
    for i in 0..corners.len() {
        let delta = angle(corners[(i + 1) % corners.len()]) - angle(corners[i]);
        let step =
            (delta + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
        positive += step.max(0.0);
        negative += (-step).max(0.0);
    }
    positive.min(negative) <= 1e-6 && (positive.max(negative) - std::f64::consts::TAU).abs() <= 1e-6
}

fn star_ratio(corners: &[[f64; 2]], center: [f64; 2]) -> Option<f64> {
    let count = corners.len();
    if !(6..=48).contains(&count) || count % 2 != 0 {
        return None;
    }
    let first_positive = turns(corners).next()? > 0.0;
    if !turns(corners)
        .enumerate()
        .all(|(i, cross)| cross != 0.0 && (cross > 0.0) == (first_positive == (i % 2 == 0)))
    {
        return None;
    }
    let radii: Vec<_> = corners.iter().map(|&p| distance(center, p)).collect();
    let mean = |parity| radii.iter().skip(parity).step_by(2).sum::<f64>() / (count / 2) as f64;
    let means = [mean(0), mean(1)];
    let outer = means[0].max(means[1]);
    let ratio = means[0].min(means[1]) / outer;
    let consistent = (0..2).all(|parity| {
        let variance = radii
            .iter()
            .skip(parity)
            .step_by(2)
            .map(|r| ((r - means[parity]) / outer).powi(2))
            .sum::<f64>()
            / (count / 2) as f64;
        variance.sqrt() <= 0.14
    });
    (consistent && (0.1..=0.72).contains(&ratio)).then_some(ratio)
}

fn closed_shape(
    mut points: Vec<[f64; 2]>,
    bounds: [f64; 4],
    diagonal: f64,
    epsilon: f64,
) -> Option<RecognizedShape> {
    if bounds[2].min(bounds[3]) <= 0.0 || distance(points[0], *points.last()?) > diagonal * 0.16 {
        return None;
    }
    if distance(points[0], *points.last()?) <= epsilon {
        points.pop();
    }
    // Move the seam away from the arbitrary pen-down point to a dominant corner.
    let start = points
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| distance(points[0], **a).total_cmp(&distance(points[0], **b)))?
        .0;
    points.rotate_left(start);
    points.push(points[0]);

    let indices = geometric_indices(&points, epsilon);
    let contour: Vec<_> = indices[..indices.len() - 1]
        .iter()
        .map(|&i| points[i])
        .collect();
    if contour.len() < 3 || !winds_once(&contour, radial_center(&contour)) {
        return None;
    }

    // A nearly collinear RDP split is not a corner. Score the merged spans
    // against the original samples before accepting a straight-edged shape.
    let mut corner_indices: Vec<_> = indices
        .into_iter()
        .zip(corner_angles(&contour))
        .filter_map(|(i, cosine)| (i == 0 || cosine > -0.94).then_some(i))
        .collect();
    let corners: Vec<_> = corner_indices.iter().map(|&i| points[i]).collect();
    corner_indices.push(points.len() - 1);
    let straight_edges = corners.len() >= 3
        && corner_indices.windows(2).all(|span| {
            let (start, end) = (span[0], span[1]);
            let samples = &points[start..=end];
            let mut squared_error = 0.0;
            for &point in samples {
                let error = segment_distance(point, points[start], points[end]);
                if error > epsilon {
                    return false;
                }
                squared_error += error * error;
            }
            distance(points[start], points[end]) >= arc_length(samples) * 0.94
                && squared_error <= (diagonal * 0.013).powi(2) * samples.len() as f64
        });
    if straight_edges {
        let sides = corners.len();
        let convex =
            turns(&corners).all(|cross| cross > 0.0) || turns(&corners).all(|cross| cross < 0.0);
        let angles = corner_angles(&corners);
        if convex && (3..=8).contains(&sides) && angles.iter().all(|&cosine| cosine > -0.94) {
            if sides == 4
                && polygon_area(&corners) >= 0.72 * bounds[2] * bounds[3]
                && axis_aligned(&corners)
                && angles.iter().all(|c| c.abs() < 0.35)
            {
                return Some(RecognizedShape::Rectangle(bounds));
            }
            return Some(RecognizedShape::Polygon {
                bounds,
                sides: sides as u8,
            });
        }
        if let Some(ratio) = star_ratio(&corners, radial_center(&corners)) {
            return Some(RecognizedShape::Star {
                bounds,
                points: sides as u8 / 2,
                ratio,
            });
        }
    }

    let [x, y, width, height] = bounds;
    let residual = points
        .iter()
        .map(|p| {
            let rx = 2.0 * (p[0] - x) / width - 1.0;
            let ry = 2.0 * (p[1] - y) / height - 1.0;
            (rx.hypot(ry) - 1.0).abs()
        })
        .sum::<f64>()
        / points.len() as f64;
    (contour.len() >= 8 && residual <= 0.10).then_some(RecognizedShape::Ellipse(bounds))
}

/// Recognize a noisy, single-stroke geometric shape at 1:1 zoom.
pub fn recognize(points: &[[f64; 2]]) -> Option<RecognizedShape> {
    recognize_at_zoom(points, 1.0)
}

pub(crate) fn recognize_at_zoom(points: &[[f64; 2]], zoom: f64) -> Option<RecognizedShape> {
    let zoom = zoom.max(1e-3);
    let mut clean = Vec::new();
    for &point in points.iter().filter(|p| p.iter().all(|v| v.is_finite())) {
        if clean
            .last()
            .is_none_or(|&p| distance(p, point) >= 0.01 / zoom)
        {
            clean.push(point);
        }
    }
    let first = *clean.first()?;
    let last = *clean.last()?;
    let total = arc_length(&clean);
    if total * zoom < 24.0 {
        return None;
    }
    let bounds = crate::select::contour_bounds(&clean)?;
    let diagonal = bounds[2].hypot(bounds[3]);
    let epsilon = (diagonal * 0.025).max(1.0 / zoom);
    let chord = distance(first, last);
    if chord <= total * 0.28 {
        return closed_shape(clean, bounds, diagonal, epsilon);
    }
    let corners = geometric_indices(&clean, epsilon);
    arrow_shape(&clean, &corners, total)
        .or_else(|| (chord >= total * 0.94).then_some(RecognizedShape::Line(first, last)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn noisy(poly: &[[f64; 2]]) -> Vec<[f64; 2]> {
        poly.iter()
            .enumerate()
            .map(|(i, p)| [p[0] + (i % 3) as f64 * 0.2, p[1] - (i % 2) as f64 * 0.15])
            .collect()
    }
    fn sample_edges(corners: &[[f64; 2]]) -> Vec<[f64; 2]> {
        let mut samples = Vec::new();
        for edge in corners.windows(2) {
            for i in 0..8 {
                let t = f64::from(i) / 8.0;
                samples.push(std::array::from_fn(|axis| {
                    edge[0][axis] + (edge[1][axis] - edge[0][axis]) * t
                }));
            }
        }
        samples.push(*corners.last().unwrap());
        noisy(&samples)
    }

    #[test]
    fn recognizes_line_and_arrow() {
        assert!(matches!(
            recognize(&noisy(&[[0., 0.], [30., 0.], [60., 1.], [100., 0.]])),
            Some(RecognizedShape::Line(_, _))
        ));
        assert!(matches!(
            recognize(&[
                [0., 0.],
                [30., 0.],
                [70., 0.],
                [100., 0.],
                [85., -12.],
                [100., 0.],
                [85., 12.]
            ]),
            Some(RecognizedShape::Arrow(_, _))
        ));
    }
    #[test]
    fn recognizes_noisy_rectangle_with_samples_between_corners() {
        let rectangle = sample_edges(&[
            [40., 0.],
            [100., 0.],
            [100., 60.],
            [0., 60.],
            [0., 0.],
            [40., 0.],
        ]);
        assert!(matches!(
            recognize(&rectangle),
            Some(RecognizedShape::Rectangle(_))
        ));
    }

    #[test]
    fn recognizes_closed_shapes() {
        let ellipse: Vec<_> = (0..32)
            .map(|i| {
                let a = i as f64 * std::f64::consts::TAU / 32.;
                [50. + 50. * a.cos(), 40. + 25. * a.sin()]
            })
            .collect();
        assert!(matches!(
            recognize(&noisy(&ellipse)),
            Some(RecognizedShape::Ellipse(_))
        ));
        for sides in 3..=8 {
            let p: Vec<_> = (0..=sides)
                .map(|i| {
                    let a = i as f64 * std::f64::consts::TAU / sides as f64;
                    [50. + 40. * a.cos(), 50. + 40. * a.sin()]
                })
                .collect();
            let shape = recognize(&sample_edges(&p));
            assert!(
                matches!(shape, Some(RecognizedShape::Polygon { sides: s, .. }) if s == sides),
                "{sides}-sided polygon was recognized as {shape:?}"
            );
        }
        let star: Vec<_> = (0..=10)
            .map(|i| {
                let a = -std::f64::consts::FRAC_PI_2 + i as f64 * std::f64::consts::PI / 5.;
                let r = if i % 2 == 0 { 45. } else { 20. };
                [50. + r * a.cos(), 50. + r * a.sin()]
            })
            .collect();
        assert!(matches!(
            recognize(&sample_edges(&star)),
            Some(RecognizedShape::Star { points: 5, .. })
        ));
    }
    #[test]
    fn scribble_is_not_recognized() {
        assert!(recognize(&[[0., 0.], [10., 20.], [20., 0.], [30., 20.], [40., 0.]]).is_none());
    }
    #[test]
    fn closed_scribble_is_not_recognized() {
        let scribble = [
            [50., 50.],
            [80., 20.],
            [100., 50.],
            [80., 80.],
            [50., 50.],
            [20., 20.],
            [0., 50.],
            [20., 80.],
            [50., 50.],
        ];
        assert_eq!(recognize(&sample_edges(&scribble)), None);
    }

    #[test]
    fn recognizes_arrow_with_a_rounded_tip() {
        let shape = recognize(&[
            [0., 0.],
            [40., 0.],
            [96., 0.],
            [99., 0.4],
            [100., 1.6],
            [99., 3.],
            [96., 5.],
            [85., 14.],
        ]);
        assert!(
            matches!(shape, Some(RecognizedShape::Arrow(_, [x, _])) if x >= 98.),
            "{shape:?}"
        );
    }

    #[test]
    fn backward_jitter_preserves_the_full_line() {
        assert_eq!(
            recognize(&[[0., 0.], [40., 0.], [80., 0.], [79.5, 0.1], [100., 0.]]),
            Some(RecognizedShape::Line([0., 0.], [100., 0.])),
        );
    }

    #[test]
    fn curved_shaft_does_not_make_an_arrow() {
        assert_eq!(
            recognize(&[[0., 0.], [30., 20.], [60., -20.], [100., 0.], [80., 13.]]),
            None
        );
    }

    #[test]
    fn acute_closed_triangle_does_not_make_an_arrow() {
        let shape = recognize(&[[0., 0.], [100., 0.], [140., 40.], [0., 0.]]);
        assert!(matches!(
            shape,
            Some(RecognizedShape::Polygon { sides: 3, .. })
        ));
    }

    #[test]
    fn recognition_length_gate_is_in_screen_pixels() {
        for zoom in [0.1, 1.0, 4.0] {
            assert!(matches!(
                recognize_at_zoom(&[[0., 0.], [72. / zoom, 0.]], zoom),
                Some(RecognizedShape::Line(..))
            ));
            assert_eq!(recognize_at_zoom(&[[0., 0.], [3. / zoom, 0.]], zoom), None);
        }
    }

    #[test]
    fn dedupe_ignores_subpixel_jitter_at_each_zoom() {
        let mut samples = vec![[0.0, 0.0]; 5_000];
        for (i, point) in samples.iter_mut().enumerate() {
            point[0] = (i % 2) as f64 * 0.008;
        }
        samples.push([23.0, 0.0]);
        for zoom in [0.1, 1.0, 4.0] {
            let world: Vec<_> = samples.iter().map(|p| [p[0] / zoom, p[1] / zoom]).collect();
            assert_eq!(recognize_at_zoom(&world, zoom), None);
        }
    }

    #[test]
    fn smoothing_keeps_pressure_in_stroke_order_at_a_crossing() {
        let points = [[0., 0.], [20., 20.], [40., 0.], [20., 20.], [0., 40.]];
        let (path, pressure) = smooth_freehand(&points, Some(&[20, 40, 75, 220, 240]), 1.0);
        let pressure = pressure.unwrap();
        assert_eq!(pressure.len(), path.len());
        let crossing: Vec<_> = path
            .iter()
            .zip(&pressure)
            .filter_map(|(p, &value)| (*p == [20., 20.]).then_some(value))
            .collect();
        assert_eq!(crossing, [40, 220]);
        assert_eq!(&pressure[..5], &[20, 25, 30, 35, 40]);
    }

    #[test]
    fn smoothing_preserves_pressure_peak_within_dedupe_radius() {
        let (points, pressures) =
            smooth_freehand(&[[0., 0.], [0.5, 0.], [20., 0.]], Some(&[30, 230, 30]), 1.0);
        assert!(points.iter().all(|p| p[1] == 0.0));
        assert_eq!(pressures.unwrap()[4], 230);
    }

    #[test]
    fn smooth_preserves_endpoints_and_pressure_variation() {
        let (p, pressure) = smooth_freehand(
            &[[0., 0.], [0.1, 0.], [10., 0.], [20., 1.]],
            Some(&[64, 80, 180, 220]),
            1.0,
        );
        assert!(p.len() >= 2);
        assert_eq!(p.first(), Some(&[0., 0.]));
        assert!(pressure.is_some());
    }
}
