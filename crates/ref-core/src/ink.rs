//! Canonical outline geometry and incremental input for variable-width Pen strokes.

use std::ops::Range;

#[path = "ink/freedraw_outline.rs"]
mod freedraw_outline;

use freedraw::{InputPoint, StrokeOptions, TaperOptions, TaperType};
use ref_editor::Ink;
use serde::{Deserialize, Serialize};

pub const PART_POINTS: usize = 128;
pub const MAX_POINTS: usize = 16_384;
pub const MAX_UNRETAINED_POINTS: usize = 4_096;

type Point = [f64; 2];
type Contours = Vec<Vec<[f32; 2]>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PenPreset {
    #[default]
    FineLiner,
    Brush,
    Marker,
}

impl PenPreset {
    pub const fn key(self) -> &'static str {
        match self {
            Self::FineLiner => "fine-liner",
            Self::Brush => "brush",
            Self::Marker => "marker",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [Self::FineLiner, Self::Brush, Self::Marker]
            .into_iter()
            .find(|preset| preset.key() == key)
    }

    pub const fn label_key(self) -> &'static str {
        match self {
            Self::FineLiner => "Fine liner",
            Self::Brush => "Brush",
            Self::Marker => "Marker",
        }
    }

    pub const fn params(self) -> (Ink, f64) {
        let (thinning, smoothing, taper_start, taper_end, streamline) = match self {
            Self::FineLiner => (0.25, 0.5, 0.0, 0.0, 0.5),
            Self::Brush => (0.6, 0.55, 4.0, 6.0, 0.6),
            Self::Marker => (0.0, 0.3, 0.0, 0.0, 0.45),
        };
        (
            Ink {
                thinning,
                smoothing,
                taper_start,
                taper_end,
            },
            streamline,
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BuildOpts {
    pub streamline: f64,
    pub size: f64,
    pub min_step: f64,
    pub ink: Ink,
    pub retained: bool,
    pub max_points: usize,
}

pub struct LiveInk<'a> {
    pub serial: u64,
    pub origin: Point,
    pub retained: bool,
    pub parts: &'a [Contours],
    pub tail: &'a [Vec<[f32; 2]>],
    pub points: &'a [Point],
    pub pressures: &'a [u8],
    pub width: f64,
    pub ink: Ink,
    pub stroke: &'a str,
    pub shadow: bool,
}

#[derive(Clone, Debug)]
pub struct InkBuilder {
    opts: BuildOpts,
    serial: u64,
    stroke: String,
    shadow: bool,
    points: Vec<Point>,
    pressures: Vec<u8>,
    lengths: Vec<f64>,
    parts: Vec<Contours>,
    tail: Contours,
    boundary: usize,
    accepted: Point,
    raw_settled: Point,
    real_pressure: bool,
    tip_pressure: f64,
    simulated_pressure: f64,
    #[cfg(test)]
    recomputed: usize,
}

impl InkBuilder {
    pub fn new(first: Point, pressure: Option<f32>, opts: BuildOpts) -> Self {
        let p = pressure.map_or(0.5, f64::from);
        let mut builder = Self {
            opts,
            serial: 0,
            stroke: "#2458d3".into(),
            shadow: false,
            // The second sample is the movable tip, even for a dot.
            points: vec![first; 2],
            pressures: vec![bake_pressure(p); 2],
            lengths: vec![0.0; 2],
            parts: Vec::new(),
            tail: Vec::new(),
            boundary: 0,
            accepted: first,
            raw_settled: first,
            real_pressure: pressure.is_some(),
            tip_pressure: p,
            simulated_pressure: 0.5,
            #[cfg(test)]
            recomputed: 0,
        };
        builder.refresh();
        builder
    }

    pub(crate) fn set_style(&mut self, serial: u64, stroke: String, shadow: bool) {
        self.serial = serial;
        self.stroke = stroke;
        self.shadow = shadow;
    }

    pub fn push(&mut self, world: Point, pressure: Option<f32>) -> bool {
        let tip = self.points.len() - 1;
        if !world.iter().all(|v| v.is_finite() && v.abs() <= 1e8)
            || self.points.len() >= self.opts.max_points.min(MAX_POINTS)
        {
            return false;
        }
        let old_tip = self.points[tip];
        let pressure = pressure
            .filter(|p| p.is_finite())
            .map_or(self.tip_pressure, f64::from);
        if world == old_tip && (!self.real_pressure || pressure == self.tip_pressure) {
            return false;
        }

        let mut next_tip = tip;
        if world != old_tip && distance(self.accepted, world) >= self.opts.min_step {
            self.accepted = world;
            let previous = self.points[tip - 1];
            // The streamline recurrence and pressure update follow perfect-freehand.
            let t = 0.15 + (1.0 - self.opts.streamline) * 0.85;
            let settled = std::array::from_fn(|i| previous[i] + (old_tip[i] - previous[i]) * t);
            if settled != previous {
                let sp = (distance(self.raw_settled, old_tip) / self.opts.size).min(1.0);
                self.simulated_pressure += (1.0 - sp - self.simulated_pressure) * sp * 0.275;
                self.raw_settled = old_tip;
                self.points[tip] = settled;
                if !self.real_pressure {
                    self.pressures[tip] = bake_pressure(self.simulated_pressure);
                }
                self.lengths[tip] = self.lengths[tip - 1] + distance(previous, settled);
                next_tip += 1;
                self.points.push(world);
                self.pressures.push(0);
                self.lengths.push(0.0);
            }
        }
        if self.real_pressure {
            self.tip_pressure = pressure;
        } else {
            self.tip_pressure = self.simulated_pressure;
        }
        self.points[next_tip] = world;
        self.pressures[next_tip] = bake_pressure(self.tip_pressure);
        self.lengths[next_tip] =
            self.lengths[next_tip - 1] + distance(self.points[next_tip - 1], world);
        self.refresh();
        true
    }

    pub fn live(&self) -> LiveInk<'_> {
        LiveInk {
            serial: self.serial,
            origin: self.points[0],
            retained: self.opts.retained,
            parts: &self.parts,
            tail: &self.tail,
            points: &self.points,
            pressures: &self.pressures,
            width: self.opts.size,
            ink: self.opts.ink,
            stroke: &self.stroke,
            shadow: self.shadow,
        }
    }

    pub fn finish(self) -> (Vec<Point>, Vec<u8>) {
        (self.points, self.pressures)
    }

    fn refresh(&mut self) {
        #[cfg(test)]
        {
            self.recomputed = 0;
        }
        let tip = self.points.len() - 1;
        let width = self.opts.size;
        let end_guard = taper_guard(self.opts.ink.taper_end, width);
        let mut next = next_boundary(&self.lengths, self.boundary, width, &self.opts.ink);
        while next < tip && self.lengths[tip - 1] - self.lengths[next] >= end_guard {
            let contours = self.outline(self.boundary, next, false);
            self.parts.push(contours);
            self.boundary = next;
            next += PART_POINTS;
        }

        self.tail.clear();
        let mut start = self.boundary;
        while next < tip && self.lengths[tip] - self.lengths[next] >= end_guard {
            let contours = self.outline(start, next, false);
            self.tail.extend(contours);
            start = next;
            next += PART_POINTS;
        }
        let contours = self.outline(start, tip, true);
        self.tail.extend(contours);
    }

    fn outline(&mut self, start: usize, end: usize, last: bool) -> Contours {
        #[cfg(test)]
        {
            self.recomputed += 1;
        }
        let range = lead_in(&self.lengths, start, self.opts.size)..end + 1;
        part_contours(
            &self.points[range.clone()],
            Some(&self.pressures[range]),
            self.points[0],
            self.opts.size,
            &self.opts.ink,
            start == 0,
            last,
        )
    }
}

fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn bake_pressure(p: f64) -> u8 {
    ((p as f32).clamp(0.05, 1.0) * 255.0).round() as u8
}

fn taper_guard(taper: f32, width: f64) -> f64 {
    (f64::from(taper) + 1.0) * width
}

fn next_boundary(lengths: &[f64], start: usize, width: f64, ink: &Ink) -> usize {
    if start > 0 {
        return start + PART_POINTS;
    }
    let first = lengths.partition_point(|&length| length < taper_guard(ink.taper_start, width));
    first.div_ceil(PART_POINTS).max(1) * PART_POINTS
}

fn lead_in(lengths: &[f64], boundary: usize, width: f64) -> usize {
    lengths[..boundary].partition_point(|&length| length < lengths[boundary] - width)
}

/// Part slices include their ending boundary and overlap their neighbours.
pub fn part_ranges(lengths: &[f64], width: f64, ink: &Ink) -> Vec<Range<usize>> {
    let Some(last) = lengths.len().checked_sub(1) else {
        return Vec::new();
    };
    let guard = taper_guard(ink.taper_end, width);
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut end = next_boundary(lengths, start, width, ink);
    while end < last && lengths[last] - lengths[end] >= guard {
        ranges.push(lead_in(lengths, start, width)..end + 1);
        start = end;
        end += PART_POINTS;
    }
    ranges.push(lead_in(lengths, start, width)..lengths.len());
    ranges
}

/// Closed contours of an ink stroke, in the coordinate system of the supplied centreline.
pub fn contours(points: &[Point], pressures: Option<&[u8]>, width: f64, ink: &Ink) -> Contours {
    if !(2..=MAX_POINTS).contains(&points.len())
        || !width.is_finite()
        || width <= 0.0
        || points.iter().flatten().any(|v| !v.is_finite())
        || [ink.thinning, ink.smoothing, ink.taper_start, ink.taper_end]
            .iter()
            .any(|v| !v.is_finite())
    {
        return Vec::new();
    }
    let pressures = pressures.filter(|p| p.len() == points.len());
    let mut lengths = Vec::with_capacity(points.len());
    let mut length = 0.0;
    lengths.push(length);
    for pair in points.windows(2) {
        length += distance(pair[0], pair[1]);
        lengths.push(length);
    }
    if !length.is_finite() {
        return Vec::new();
    }

    let mut result = Vec::new();
    let mut first = true;
    for range in part_ranges(&lengths, width, ink) {
        let last = range.end == points.len();
        result.extend(part_contours(
            &points[range.clone()],
            pressures.map(|p| &p[range]),
            [0.0, 0.0],
            width,
            ink,
            first,
            last,
        ));
        first = false;
    }
    result
}

fn part_contours(
    points: &[Point],
    pressures: Option<&[u8]>,
    origin: Point,
    width: f64,
    ink: &Ink,
    first: bool,
    last: bool,
) -> Contours {
    let local = |point: Point| [point[0] - origin[0], point[1] - origin[1]];
    let start = local(points[0]);
    let mut result = Vec::new();
    // Near-duplicate neighbours make freedraw normalize a zero vector (NaN outline): keep one of each run.
    let mut kept = vec![0];
    for i in 1..points.len() {
        if distance(points[kept[kept.len() - 1]], points[i]) >= 1e-9 {
            kept.push(i);
        }
    }
    if kept.len() < 2 {
        if first && last {
            let circle = (0..32).map(|i| {
                let (sin, cos) = (std::f64::consts::TAU * f64::from(i) / 32.0).sin_cos();
                [start[0] + cos * width * 0.5, start[1] + sin * width * 0.5]
            });
            result.extend(closed_contour(circle));
        }
        return result;
    }
    let input: Vec<_> = kept
        .iter()
        .map(|&i| InputPoint::Array(local(points[i]), pressures.map(|p| f64::from(p[i]) / 255.0)))
        .collect();
    let taper_start = if first {
        f64::from(ink.taper_start).clamp(0.0, 64.0) * width
    } else {
        0.0
    };
    let taper_end = if last {
        f64::from(ink.taper_end).clamp(0.0, 64.0) * width
    } else {
        0.0
    };
    let options = StrokeOptions {
        size: Some(width),
        thinning: Some(f64::from(ink.thinning).clamp(0.0, 1.0)),
        smoothing: Some(f64::from(ink.smoothing).clamp(0.0, 1.0)),
        streamline: Some(0.0),
        simulate_pressure: Some(false),
        last: Some(true),
        start: Some(TaperOptions {
            cap: Some(taper_start == 0.0),
            taper: Some(TaperType::Number(taper_start)),
            easing: None,
        }),
        end: Some(TaperOptions {
            cap: Some(true),
            taper: Some(TaperType::Number(taper_end)),
            easing: None,
        }),
        ..Default::default()
    };
    // The builder already regularizes input spacing. Skip the crate's initial spacing filter,
    // which drops early samples and counts their distances repeatedly in the start taper.
    let point_options = StrokeOptions {
        size: Some(0.0),
        ..options.clone()
    };
    let centreline = freedraw::get_stroke_points(&input, &point_options);
    let mut outline = freedraw_outline::get_stroke_outline_points(&centreline, &options);
    if outline.len() < 3 {
        return result;
    }
    if outline.first() == outline.last() {
        outline.pop();
    }
    result.extend(closed_contour(flatten_midpoints(
        &outline,
        width,
        taper_start > 0.0,
        4 * points.len() + 64,
    )));
    result
}

fn flatten_midpoints(
    outline: &[Point],
    width: f64,
    pointed_start: bool,
    budget: usize,
) -> Vec<Point> {
    let midpoint = |a: Point, b: Point| [a[0] + (b[0] - a[0]) * 0.5, a[1] + (b[1] - a[1]) * 0.5];
    let chord_limit = (width / 12.0).max(0.5);
    let mut from = midpoint(outline[outline.len() - 1], outline[0]);
    let mut points = Vec::with_capacity(outline.len());
    points.push(from);
    for (i, &control) in outline.iter().enumerate() {
        let to = midpoint(control, outline[(i + 1) % outline.len()]);
        if i == 0 && pointed_start {
            points.extend([control, to]);
            from = to;
            continue;
        }
        let chord = distance(from, to);
        let bend = ((to[0] - from[0]) * (control[1] - from[1])
            - (to[1] - from[1]) * (control[0] - from[0]))
            .abs();
        let count = if bend > chord * chord_limit * 0.1 {
            (chord / chord_limit).ceil().clamp(1.0, 6.0) as u32
        } else {
            1
        };
        for step in 1..=count {
            let t = f64::from(step) / f64::from(count);
            let u = 1.0 - t;
            points.push(std::array::from_fn(|axis| {
                u * u * from[axis] + 2.0 * u * t * control[axis] + t * t * to[axis]
            }));
        }
        from = to;
    }
    if points.len() <= budget {
        return points;
    }

    // A tight zigzag can add both a join arc and extra samples in every span.
    // Keep the closed seam and the exact Brush tip while bounding the emitted polygon.
    let prefix = 1 + usize::from(pointed_start);
    let remaining = budget - prefix;
    let mut reduced = Vec::with_capacity(budget);
    reduced.extend_from_slice(&points[..prefix]);
    reduced.extend((0..remaining).map(|i| {
        let offset = i as u64 * (points.len() - prefix - 1) as u64 / (remaining - 1) as u64;
        points[prefix + offset as usize]
    }));
    reduced
}

fn closed_contour(points: impl IntoIterator<Item = Point>) -> Option<Vec<[f32; 2]>> {
    let mut points: Vec<_> = points.into_iter().map(|p| p.map(|v| v as f32)).collect();
    points.dedup();
    if points.len() < 3 || points.iter().flatten().any(|v| !v.is_finite()) {
        return None;
    }
    if points.first() != points.last() {
        points.push(points[0]);
    }
    let origin = points[0].map(f64::from);
    let area: f64 = points
        .windows(2)
        .map(|pair| {
            let [ax, ay] = pair[0].map(f64::from);
            let [bx, by] = pair[1].map(f64::from);
            (ax - origin[0]) * (by - origin[1]) - (ay - origin[1]) * (bx - origin[0])
        })
        .sum();
    if area == 0.0 {
        return None;
    }
    if area < 0.0 {
        points.reverse();
    }
    Some(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(preset: PenPreset, size: f64) -> BuildOpts {
        let (ink, streamline) = preset.params();
        BuildOpts {
            ink,
            streamline,
            size,
            retained: true,
            min_step: 0.75,
            max_points: MAX_POINTS,
        }
    }

    #[test]
    fn frozen_parts_match_the_canonical_outline_at_every_push() {
        let opts = options(PenPreset::Brush, 16.0);
        let mut builder = InkBuilder::new([0.0, 0.0], None, opts);
        let mut frozen = Vec::new();
        let corners = [[0., 0.], [75., 55.], [0., 60.], [75., 0.]];
        for i in 1..=5_000 {
            let segment = (i / 12) % corners.len();
            let from = corners[segment];
            let to = corners[(segment + 1) % corners.len()];
            let t = (i % 12) as f64 / 12.;
            let point = std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * t);
            assert!(builder.push(point, None));
            let live = builder.live();
            assert_eq!(frozen, live.parts[..frozen.len()], "push {i}");
            let new_part = live.parts.len() > frozen.len();
            frozen.extend_from_slice(&live.parts[frozen.len()..]);
            // The full outline is O(points): compare it at the start, whenever a part freezes,
            // and at the end, so the test stays fast while every frozen part is still checked.
            if i <= 512 || new_part || i > 4_990 {
                let canonical = contours(live.points, Some(live.pressures), opts.size, &opts.ink);
                assert!(
                    live.parts.iter().flatten().chain(live.tail).eq(&canonical),
                    "push {i}"
                );
            }
            if i > 4_900 {
                assert!(
                    builder.recomputed <= 2,
                    "push {i}: {} parts",
                    builder.recomputed
                );
            }
        }
        assert!(frozen.len() > 30);
    }

    #[test]
    fn stroke_shape_is_closed_bounded_and_tapered() {
        let mut stroke = crate::library::item("shape", ref_editor::Kind::Path, 0.0, 0.0);
        stroke.stroke = "#2458d3".into();
        stroke.stroke_width = 16.0;
        let points: Vec<_> = (0..=220).map(|i| [f64::from(i) * 2.0, 0.0]).collect();
        for preset in [PenPreset::FineLiner, PenPreset::Brush, PenPreset::Marker] {
            let (ink, _) = preset.params();
            stroke.ink = Some(ink);
            let radius = crate::markup::stroke_radius(&stroke);
            let shape = contours(&points, None, stroke.stroke_width, &ink);
            assert!(shape.len() >= 2, "{preset:?}");
            for contour in &shape {
                assert_eq!(contour.first(), contour.last());
                assert!(contour.iter().flatten().all(|v| v.is_finite()));
                let signed_area: f32 = contour
                    .windows(2)
                    .map(|p| p[0][0] * p[1][1] - p[0][1] * p[1][0])
                    .sum();
                assert!(signed_area > 0.0);
                for &p in contour {
                    let p = p.map(f64::from);
                    assert!(
                        (p[0] - p[0].clamp(0.0, 440.0)).hypot(p[1]) <= radius + 1e-3,
                        "{p:?}"
                    );
                }
            }
            if preset == PenPreset::Brush {
                let tip_band = |x: f32| {
                    shape
                        .iter()
                        .flatten()
                        .filter(|p| (p[0] - x).abs() <= 1.0)
                        .map(|p| p[1].abs())
                        .fold(0.0f32, f32::max)
                };
                assert!(shape.iter().flatten().any(|p| *p == [0.0, 0.0]));
                assert!(tip_band(0.0) <= 0.5 && tip_band(440.0) <= 0.5);
            }
        }
    }

    #[test]
    fn dots_and_invalid_geometry_are_handled() {
        let ink = PenPreset::Brush.params().0;
        let shape = contours(&[[2.0, 3.0]; 2], None, 16.0, &ink);
        let [dot] = shape.as_slice() else {
            panic!("expected a single dot")
        };
        assert_eq!(dot[0], [10.0, 3.0]);
        assert_eq!(dot.first(), dot.last());
        assert!(contours(&[[0.0, 0.0]], None, 16.0, &ink).is_empty());
        assert!(contours(&[[0.0, 0.0], [f64::NAN, 0.0]], None, 16.0, &ink).is_empty());
        assert!(contours(&[[0.0, 0.0], [1.0, 1.0]], None, 0.0, &ink).is_empty());
        assert!(contours(&[[0.0, 0.0]; MAX_POINTS + 1], None, 16.0, &ink).is_empty());
    }

    #[test]
    fn reaching_the_cap_freezes_the_tip_and_outline() {
        let opts = BuildOpts {
            max_points: 8,
            ..options(PenPreset::FineLiner, 6.0)
        };
        let mut builder = InkBuilder::new([0.0, 0.0], None, opts);
        for i in 1..8 {
            assert!(builder.push([f64::from(i) * 2.0, 0.0], None));
        }
        let before = builder.live().tail.to_vec();
        assert_eq!(builder.live().points.len(), opts.max_points);
        assert!(!builder.push([100.0, 100.0], None));
        assert_eq!(builder.live().tail, before);
        let (points, pressures) = builder.finish();
        assert_eq!(points.last(), Some(&[14.0, 0.0]));
        assert_eq!(pressures.len(), points.len());
    }

    #[test]
    fn legacy_pressure_outline_and_ink_resize_keep_their_samples() {
        use crate::{markup, resize, select::Handle};
        let mut stroke = crate::library::item("stroke", ref_editor::Kind::Path, 0., 0.);
        stroke.width = 60.0;
        stroke.height = 40.0;
        stroke.stroke_width = 6.0;
        stroke.points = vec![[0., 0.], [30., 40.], [60., 20.]];
        let pressures = vec![42, 210, 64];
        stroke.pressures = Some(pressures.clone());
        let raw: Vec<_> = stroke.points.iter().map(|p| p.map(|v| v as f32)).collect();
        assert_eq!(
            markup::path_fill_contours(&stroke, &[]),
            [markup::pressure_ribbon(&raw, &pressures, 6.)]
        );
        stroke.ink = Some(PenPreset::FineLiner.params().0);
        let frame = crate::library::item("group", ref_editor::Kind::Rectangle, 0., 0.);
        let single = resize::resize(&stroke, Handle::BottomRight, [60., 40.], [120., 80.], false);
        let group = resize::resize_group(
            &frame,
            &[stroke.clone()],
            Handle::BottomRight,
            [frame.width, frame.height],
            [2. * frame.width, 2. * frame.height],
        );
        for resized in [single, group.into_iter().next().unwrap()] {
            assert_ne!(resized.points, stroke.points);
            assert_eq!(resized.ink, stroke.ink);
            assert_eq!(resized.pressures.as_deref(), Some(pressures.as_slice()));
            assert_eq!(
                resized.pressures.as_ref().unwrap().len(),
                resized.points.len()
            );
        }
    }
}
