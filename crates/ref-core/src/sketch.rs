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
    let mut indices = Vec::new();
    simplified_indices_into(len, error, epsilon, &mut indices, &mut Vec::new());
    indices
}

/// `simplified_indices` writing into caller-owned buffers so hot paths do not allocate.
fn simplified_indices_into(
    len: usize,
    error: impl Fn(usize, usize, usize) -> f64,
    epsilon: f64,
    indices: &mut Vec<usize>,
    spans: &mut Vec<(usize, usize)>,
) {
    indices.clear();
    spans.clear();
    if len < 2 {
        indices.extend(0..len);
        return;
    }
    indices.push(0);
    spans.push((0, len - 1));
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
/// Active sample buffer cap for incremental smoothing; keeps per-move RDP strictly O(tail).
const MAX_SMOOTHER_WINDOW: usize = 48;
/// Settle the oldest interior RDP control once at least this many simplified controls exist
/// in the active window (anchor + settled + 3 lookahead controls).
const SETTLE_MIN_CONTROLS: usize = 5;
/// Matches `ref_editor::validate`'s per-node pressure sample cap.
const MAX_PRESSURE_SAMPLES: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    point: [f64; 2],
    pressure: u8,
}

fn lerp2(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// Evaluate one centripetal Catmull-Rom segment (alpha = 0.5, Barry-Goldman) from `p1` to `p2`.
/// Centripetal parameterization prevents overshoots, cusps, and end hooks when control-point
/// spacing is uneven (e.g. a short trailing tip after a long segment).
fn eval_centripetal_catmull_rom(
    p0: [f64; 2],
    p1: [f64; 2],
    p2: [f64; 2],
    p3: [f64; 2],
    u: f64,
) -> [f64; 2] {
    let dt1 = distance(p1, p2).sqrt();
    if dt1 < 1e-9 {
        return p2;
    }
    let raw_dt0 = distance(p0, p1).sqrt();
    let (p0, dt0) = if raw_dt0 < 1e-9 {
        (p1, dt1)
    } else {
        (p0, raw_dt0)
    };
    let raw_dt2 = distance(p2, p3).sqrt();
    let (p3, dt2) = if raw_dt2 < 1e-9 {
        (p2, dt1)
    } else {
        (p3, raw_dt2)
    };
    let t0 = 0.0;
    let t1 = dt0;
    let t2 = t1 + dt1;
    let t3 = t2 + dt2;
    let t = t1 + u * dt1;

    let a1 = lerp2(p0, p1, (t - t0) / (t1 - t0));
    let a2 = lerp2(p1, p2, (t - t1) / (t2 - t1));
    let a3 = lerp2(p2, p3, (t - t2) / (t3 - t2));
    let b1 = lerp2(a1, a2, (t - t0) / (t2 - t0));
    let b2 = lerp2(a2, a3, (t - t1) / (t3 - t1));
    lerp2(b1, b2, (t - t1) / (t2 - t1))
}

fn push_catmull_rom_segment(
    out: &mut Vec<[f64; 2]>,
    p0: [f64; 2],
    p1: [f64; 2],
    p2: [f64; 2],
    p3: [f64; 2],
) {
    for step in 1..=CATMULL_ROM_STEPS {
        if step == CATMULL_ROM_STEPS {
            out.push(p2);
        } else {
            let u = f64::from(step) / f64::from(CATMULL_ROM_STEPS);
            out.push(eval_centripetal_catmull_rom(p0, p1, p2, p3, u));
        }
    }
}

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
        push_catmull_rom_segment(&mut out, p0, p1, p2, p3);
    }
    out
}

#[derive(Default, Clone, Debug)]
struct RdpScratch {
    lengths: Vec<f64>,
    indices: Vec<usize>,
    spans: Vec<(usize, usize)>,
}

fn rdp_sample_indices(sampled: &[Sample], scale: f64, use_pressure: bool) -> Vec<usize> {
    let mut scratch = RdpScratch::default();
    rdp_sample_indices_into(sampled, scale, use_pressure, &mut scratch);
    scratch.indices
}

/// Radial-deduped RDP over position (and pressure when `use_pressure`), reusing `scratch`.
fn rdp_sample_indices_into(sampled: &[Sample], scale: f64, use_pressure: bool, scratch: &mut RdpScratch) {
    let RdpScratch { lengths, indices, spans } = scratch;
    lengths.clear();
    if sampled.len() >= 2 {
        lengths.push(0.0);
        for pair in sampled.windows(2) {
            let next = lengths.last().copied().unwrap_or(0.0) + distance(pair[0].point, pair[1].point);
            lengths.push(next);
        }
    }
    let lengths = &*lengths;
    simplified_indices_into(
        sampled.len(),
        |i, a, b| {
            let position_error =
                segment_distance(sampled[i].point, sampled[a].point, sampled[b].point) * scale
                    / 0.75;
            if !use_pressure {
                return position_error;
            }
            let span_length = lengths[b] - lengths[a];
            let t = if span_length > 0.0 {
                (lengths[i] - lengths[a]) / span_length
            } else {
                0.0
            };
            let expected = lerp_pressure(sampled[a].pressure, sampled[b].pressure, t);
            let pressure_error = (f64::from(sampled[i].pressure) - expected).abs() / 3.0;
            position_error.max(pressure_error)
        },
        1.0,
        indices,
        spans,
    );
}

fn quantize_pressure(pressure: f32) -> u8 {
    (pressure.clamp(0.05, 1.0) * 255.0).round() as u8
}

/// A 5% standard deviation preserves light tapers while ignoring minor sensor noise.
const PRESSURE_NOISE_VARIANCE: f64 = 0.05 * 0.05;
/// Most output points the live tail (re-evaluated window + pending tip + release point) can add.
const MAX_TAIL_POINTS: usize = (MAX_SMOOTHER_WINDOW + 1) * CATMULL_ROM_STEPS as usize + 1;
/// Output cap: keeps points/pressures aligned within `ref_editor::validate`'s pressure limit
/// (which is also well under its 100,000-point limit).
const MAX_OUTPUT_POINTS: usize = MAX_PRESSURE_SAMPLES;

fn extend_bounds(bounds: &mut [f64; 4], points: &[[f64; 2]]) {
    for p in points {
        bounds[0] = bounds[0].min(p[0]);
        bounds[1] = bounds[1].min(p[1]);
        bounds[2] = bounds[2].max(p[0]);
        bounds[3] = bounds[3].max(p[1]);
    }
}

/// Incremental freehand smoother shared by live stroke preview and commit.
///
/// Freezes settled Catmull-Rom segments once enough lookahead controls exist and
/// only re-simplifies / re-evaluates a bounded trailing window on each pointer
/// move, so per-move work is O(tail), the endpoint always tracks the pointer,
/// and releasing the pointer never re-shapes the stroke.
#[derive(Clone, Debug)]
pub struct IncrementalSmoother {
    scale: f64,
    track_pressure: bool,

    // Running population variance of raw f32 pressures (Welford's algorithm).
    raw_pressure_count: u64,
    raw_pressure_mean: f64,
    raw_pressure_m2: f64,

    // Last three settled RDP control points: C[m-2], C[m-1], C[m] (where C[m] == window[0]).
    prev_prev_settled: Option<Sample>,
    prev_settled: Option<Sample>,
    last_settled: Option<Sample>,
    settled_control_count: usize,

    // Bounded active window of radial-deduped samples starting at `last_settled`.
    window: Vec<Sample>,
    // Latest raw sample if it did not cross the radial/pressure dedup threshold yet.
    pending_tip: Option<Sample>,

    // Full current smoothed output (`..settled_len` is frozen; `settled_len..` is the live tail).
    output_points: Vec<[f64; 2]>,
    output_pressures: Vec<u8>,
    settled_len: usize,
    // Bumped whenever the settled prefix is thinned (the only time it changes).
    prefix_epoch: u64,

    settled_pressure_min: u8,
    settled_pressure_max: u8,
    settled_bounds: Option<[f64; 4]>,
    last_raw_point: Option<[f64; 2]>,
    finished: bool,

    // Reused per-move buffers (no steady-state allocation).
    rdp: RdpScratch,
    active: Vec<Sample>,
    tail: Vec<Sample>,

    #[cfg(test)]
    last_rdp_len: usize,
}

impl IncrementalSmoother {
    /// Start an incremental freehand smoother at the given camera `zoom`.
    pub fn new(zoom: f64, track_pressure: bool) -> Self {
        Self {
            scale: zoom.max(1e-3),
            track_pressure,
            raw_pressure_count: 0,
            raw_pressure_mean: 0.0,
            raw_pressure_m2: 0.0,
            prev_prev_settled: None,
            prev_settled: None,
            last_settled: None,
            settled_control_count: 0,
            window: Vec::with_capacity(MAX_SMOOTHER_WINDOW + 1),
            pending_tip: None,
            output_points: Vec::new(),
            output_pressures: Vec::new(),
            settled_len: 0,
            prefix_epoch: 0,
            settled_pressure_min: u8::MAX,
            settled_pressure_max: 0,
            settled_bounds: None,
            last_raw_point: None,
            finished: false,
            rdp: RdpScratch::default(),
            active: Vec::with_capacity(MAX_SMOOTHER_WINDOW + 1),
            tail: Vec::with_capacity(MAX_SMOOTHER_WINDOW + 2),
            #[cfg(test)]
            last_rdp_len: 0,
        }
    }

    /// Track the live camera zoom for samples pushed from now on (pinch / wheel mid-stroke).
    /// The settled prefix is never re-evaluated.
    pub fn set_zoom(&mut self, zoom: f64) {
        if zoom.is_finite() {
            self.scale = zoom.max(1e-3);
        }
    }

    /// Whether pressure is varied enough (above sensor noise) to shape the geometry and output.
    fn pressure_active(&self) -> bool {
        self.track_pressure
            && self.raw_pressure_count >= 2
            && self.raw_pressure_m2 / self.raw_pressure_count as f64 > PRESSURE_NOISE_VARIANCE
    }

    /// Push one raw pointer sample in world coordinates. Returns `true` if the sample
    /// was accepted (finite and distinct from the previous raw point).
    pub fn push(&mut self, point: [f64; 2], raw_pressure: f32) -> bool {
        if self.finished || !point.iter().all(|v| v.is_finite()) {
            return false;
        }
        if self.last_raw_point == Some(point) {
            return false;
        }
        self.last_raw_point = Some(point);
        if self.track_pressure {
            let p = f64::from(raw_pressure);
            self.raw_pressure_count += 1;
            let delta = p - self.raw_pressure_mean;
            self.raw_pressure_mean += delta / self.raw_pressure_count as f64;
            let delta2 = p - self.raw_pressure_mean;
            self.raw_pressure_m2 += delta * delta2;
        }
        let sample = Sample {
            point,
            pressure: if self.track_pressure {
                quantize_pressure(raw_pressure)
            } else {
                0
            },
        };
        if self.window.is_empty() {
            self.window.push(sample);
            self.last_settled = Some(sample);
            self.settled_control_count = 1;
            self.output_points.push(sample.point);
            self.output_pressures.push(sample.pressure);
            self.settled_len = 1;
            self.settled_pressure_min = sample.pressure;
            self.settled_pressure_max = sample.pressure;
            self.settled_bounds = Some([point[0], point[1], point[0], point[1]]);
            return true;
        }

        let use_pressure = self.pressure_active();
        let last_accepted = *self.window.last().unwrap();
        let accept = distance(last_accepted.point, sample.point) >= 1.5 / self.scale
            || (use_pressure && last_accepted.pressure.abs_diff(sample.pressure) >= 4);
        if accept {
            self.window.push(sample);
            self.pending_tip = None;
            loop {
                rdp_sample_indices_into(&self.window, self.scale, use_pressure, &mut self.rdp);
                let indices = &self.rdp.indices;
                let settle_idx = if indices.len() >= SETTLE_MIN_CONTROLS
                    || (self.window.len() >= MAX_SMOOTHER_WINDOW && indices.len() >= 3)
                {
                    indices[1]
                } else if self.window.len() >= MAX_SMOOTHER_WINDOW {
                    // The window is one straight chord within tolerance. Promoting an interior
                    // sample would bend the displayed tail, so thin the samples instead: the
                    // chord (and so the displayed geometry) stays the same.
                    let last = self.window.len() - 1;
                    let mut i = 0;
                    self.window.retain(|_| {
                        let keep = i % 2 == 0 || i == last;
                        i += 1;
                        keep
                    });
                    break;
                } else {
                    break;
                };
                let settled = self.window[settle_idx];
                self.settle_control(settled);
                self.window.drain(..settle_idx);
            }
            if self.settled_len + MAX_TAIL_POINTS > MAX_OUTPUT_POINTS {
                self.thin_settled();
            }
        } else {
            self.pending_tip = (sample.point != last_accepted.point).then_some(sample);
        }
        self.rebuild_tail();
        true
    }

    /// End the stroke at the release position. A release point distinct from the last move
    /// is appended as a straight segment so the ink already on screen keeps its shape.
    pub fn finish(&mut self, point: [f64; 2], raw_pressure: f32) {
        if self.finished || !point.iter().all(|v| v.is_finite()) || self.output_points.is_empty() {
            return;
        }
        self.finished = true;
        if self.last_raw_point == Some(point) || self.output_points.last() == Some(&point) {
            return;
        }
        self.last_raw_point = Some(point);
        self.output_points.push(point);
        self.output_pressures.push(if self.track_pressure {
            quantize_pressure(raw_pressure)
        } else {
            0
        });
    }

    /// Current smoothed polyline in world coordinates (shared by preview and commit).
    pub fn points(&self) -> &[[f64; 2]] {
        &self.output_points
    }

    /// Length of the frozen prefix of `points()`; it only changes when `prefix_epoch` bumps.
    pub fn settled_len(&self) -> usize {
        self.settled_len
    }

    /// Bumped whenever the settled prefix of `points()` is thinned to respect the output cap.
    pub fn prefix_epoch(&self) -> u64 {
        self.prefix_epoch
    }

    /// Bounding box `[min_x, min_y, max_x, max_y]` of `points()` in O(tail).
    pub fn bounds(&self) -> Option<[f64; 4]> {
        let mut bounds = self.settled_bounds?;
        extend_bounds(&mut bounds, &self.output_points[self.settled_len..]);
        Some(bounds)
    }

    /// Per-point pressure values when Pen pressure varied meaningfully (> 5% std dev).
    /// Borrowed, aligned with `points()`.
    pub fn pressure_slice(&self) -> Option<&[u8]> {
        if !self.pressure_active()
            || self.output_pressures.len() < 2
            || self.output_pressures.len() > MAX_PRESSURE_SAMPLES
        {
            return None;
        }
        let first = self.output_pressures[0];
        let varies = self.settled_pressure_min < self.settled_pressure_max
            || self.output_pressures[self.settled_len..]
                .iter()
                .any(|&v| v != first);
        varies.then_some(self.output_pressures.as_slice())
    }

    /// Owned copy of `pressure_slice()`.
    pub fn pressures(&self) -> Option<Vec<u8>> {
        self.pressure_slice().map(<[u8]>::to_vec)
    }

    /// Halve the settled prefix (keeping its first and last point) so the whole output stays
    /// within `MAX_OUTPUT_POINTS`. Amortised O(1) per point: it runs once per doubling.
    fn thin_settled(&mut self) {
        let last = self.settled_len - 1;
        let keep = |i: usize| i % 2 == 0 || i == last;
        let mut write = 0;
        for read in 0..self.settled_len {
            if keep(read) {
                self.output_points[write] = self.output_points[read];
                self.output_pressures[write] = self.output_pressures[read];
                write += 1;
            }
        }
        self.output_points.truncate(write);
        self.output_pressures.truncate(write);
        self.settled_len = write;
        self.prefix_epoch += 1;
        let first = self.output_points[0];
        let mut bounds = [first[0], first[1], first[0], first[1]];
        extend_bounds(&mut bounds, &self.output_points);
        self.settled_bounds = Some(bounds);
        self.settled_pressure_min = self.output_pressures.iter().copied().min().unwrap_or(u8::MAX);
        self.settled_pressure_max = self.output_pressures.iter().copied().max().unwrap_or(0);
    }

    fn push_segment(&mut self, p0: Sample, p1: Sample, p2: Sample, p3: Sample, settled: bool) {
        let start = self.output_points.len();
        push_catmull_rom_segment(&mut self.output_points, p0.point, p1.point, p2.point, p3.point);
        for step in 1..=CATMULL_ROM_STEPS {
            let t = f64::from(step) / f64::from(CATMULL_ROM_STEPS);
            let pr = lerp_pressure(p1.pressure, p2.pressure, t).round() as u8;
            self.output_pressures.push(pr);
            if settled {
                self.settled_pressure_min = self.settled_pressure_min.min(pr);
                self.settled_pressure_max = self.settled_pressure_max.max(pr);
            }
        }
        if settled && let Some(bounds) = &mut self.settled_bounds {
            extend_bounds(bounds, &self.output_points[start..]);
        }
    }

    fn settle_control(&mut self, next: Sample) {
        self.output_points.truncate(self.settled_len);
        self.output_pressures.truncate(self.settled_len);
        if self.settled_control_count >= 2 {
            let p1 = self.prev_settled.unwrap();
            let p2 = self.last_settled.unwrap();
            let p0 = self.prev_prev_settled.unwrap_or(p1);
            self.push_segment(p0, p1, p2, next, true);
            self.settled_len = self.output_points.len();
        }
        self.prev_prev_settled = self.prev_settled;
        self.prev_settled = self.last_settled;
        self.last_settled = Some(next);
        self.settled_control_count += 1;
    }

    fn rebuild_tail(&mut self) {
        self.output_points.truncate(self.settled_len);
        self.output_pressures.truncate(self.settled_len);
        if self.settled_control_count == 0 {
            return;
        }
        let mut active = std::mem::take(&mut self.active);
        let mut tail = std::mem::take(&mut self.tail);
        active.clear();
        tail.clear();
        active.extend_from_slice(&self.window);
        if let Some(tip) = self.pending_tip {
            active.push(tip);
        }
        #[cfg(test)]
        {
            self.last_rdp_len = active.len();
        }
        rdp_sample_indices_into(&active, self.scale, self.pressure_active(), &mut self.rdp);
        let r = self.rdp.indices.len().saturating_sub(1);
        let total_controls = self.settled_control_count + r;
        if total_controls == 2 {
            let second = if r == 1 {
                active[self.rdp.indices[1]]
            } else {
                self.last_settled.unwrap()
            };
            self.output_points.push(second.point);
            self.output_pressures.push(second.pressure);
        } else if total_controls > 2 {
            let lead_p0 = if let Some(prev) = self.prev_settled {
                tail.push(prev);
                self.prev_prev_settled.unwrap_or(prev)
            } else {
                active[self.rdp.indices[0]]
            };
            tail.extend(self.rdp.indices.iter().map(|&idx| active[idx]));
            for j in 0..tail.len() - 1 {
                let p0 = if j == 0 { lead_p0 } else { tail[j - 1] };
                let p1 = tail[j];
                let p2 = tail[j + 1];
                let p3 = if j + 2 < tail.len() { tail[j + 2] } else { p2 };
                self.push_segment(p0, p1, p2, p3, false);
            }
        }
        debug_assert!(self.output_points.len() < MAX_OUTPUT_POINTS);
        self.active = active;
        self.tail = tail;
    }
}

/// Smooth a freehand stroke with radial deduplication, RDP, and Catmull-Rom.
pub fn smooth_freehand(
    points: &[[f64; 2]],
    pressures: Option<&[u8]>,
    zoom: f64,
) -> (Vec<[f64; 2]>, Option<Vec<u8>>) {
    let scale = zoom.max(1e-3);
    let pressures = pressures.filter(|input| input.len() == points.len());
    let mut sampled: Vec<Sample> = Vec::new();
    let mut previous = None;
    for (i, &point) in points.iter().enumerate() {
        if !point.iter().all(|p| p.is_finite()) {
            continue;
        }
        let sample = Sample {
            point,
            pressure: pressures.map_or(0, |values| values[i]),
        };
        // Keep fine spatial samples when their pressure differs materially.
        if sampled.last().is_none_or(|&prev| {
            distance(prev.point, point) >= 1.5 / scale
                || prev.pressure.abs_diff(sample.pressure) >= 4
        }) {
            sampled.push(sample);
        }
        previous = Some(sample);
    }
    if let Some(last) = previous
        && sampled.last().is_some_and(|sample| sample.point != last.point)
    {
        sampled.push(last);
    }
    let indices = rdp_sample_indices(&sampled, scale, pressures.is_some());
    let simplified: Vec<_> = indices.iter().map(|&i| sampled[i].point).collect();
    let smoothed = catmull_rom(&simplified);
    let pressure_out = pressures.and_then(|_| {
        let mut values: Vec<_> = indices.iter().map(|&i| sampled[i].pressure).collect();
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

    #[test]
    fn incremental_smoother_freezes_prefix_bounds_work_and_avoids_end_hook() {
        // 1. Short trailing tip after a long segment must not overshoot / hook backwards.
        let mut hook_check = IncrementalSmoother::new(1.0, false);
        hook_check.push([0.0, 0.0], 0.5);
        hook_check.push([100.0, 0.0], 0.5);
        hook_check.push([100.4, 1.2], 0.5);
        let pts = hook_check.points();
        assert_eq!(pts.first(), Some(&[0.0, 0.0]));
        assert_eq!(pts.last(), Some(&[100.4, 1.2]));
        assert!(
            pts.iter().all(|p| p[0] <= 100.45),
            "centripetal Catmull-Rom must not overshoot past release tip: {pts:?}"
        );

        // 2. 5,000-point mixed curved + straight stroke: per-move work is bounded by the
        // window (deterministic counts, no wall clock), the settled prefix is frozen, the
        // endpoint is exact, bounds are exact, and scratch buffers stop growing.
        let mut smoother = IncrementalSmoother::new(1.0, true);
        let mut frozen_prefix: Vec<[f64; 2]> = Vec::new();
        let mut last_pt = [0.0, 0.0];
        let mut warm_caps = None;
        for i in 0..5_000usize {
            let t = i as f64 * 0.08;
            let pt = if i < 2_500 {
                let r = 20.0 + i as f64 * 0.15;
                [r * t.cos() + (i % 3) as f64 * 0.2, r * t.sin() - (i % 2) as f64 * 0.2]
            } else {
                let dx = (i - 2_500) as f64 * 2.0;
                [395.0 + dx, ((i % 3) as f64 - 1.0) * 0.1]
            };
            last_pt = pt;
            let pressure = 0.3 + 0.5 * ((i % 200) as f32 / 200.0);
            smoother.push(pt, pressure);

            assert!(smoother.last_rdp_len <= MAX_SMOOTHER_WINDOW, "RDP window at i={i}: {}", smoother.last_rdp_len);
            assert!(smoother.points().len() - smoother.settled_len() <= MAX_TAIL_POINTS, "tail at i={i}");
            assert_eq!(smoother.prefix_epoch(), 0, "this stroke stays under the output cap");
            assert_eq!(
                &smoother.points()[..frozen_prefix.len()],
                frozen_prefix.as_slice(),
                "settled prefix mutated at i={i}"
            );
            frozen_prefix.extend_from_slice(&smoother.points()[frozen_prefix.len()..smoother.settled_len()]);
            if i == 1_000 {
                warm_caps = Some((smoother.active.capacity(), smoother.tail.capacity(), smoother.rdp.indices.capacity()));
            }
        }
        let caps = (smoother.active.capacity(), smoother.tail.capacity(), smoother.rdp.indices.capacity());
        assert_eq!(Some(caps), warm_caps, "per-move scratch buffers must not keep reallocating");
        assert!(frozen_prefix.len() > 100, "expected settled prefix to grow");
        assert_eq!(smoother.points().last(), Some(&last_pt));

        let pts = smoother.points();
        let expected = [
            pts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min),
            pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min),
            pts.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max),
            pts.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max),
        ];
        assert_eq!(smoother.bounds(), Some(expected));
    }

    fn dist_to_polyline(p: [f64; 2], line: &[[f64; 2]]) -> f64 {
        line.windows(2).map(|s| segment_distance(p, s[0], s[1])).fold(f64::INFINITY, f64::min)
    }

    #[test]
    fn incremental_smoother_window_cap_keeps_displayed_geometry() {
        // A straight run with one sub-tolerance bump at sample 24: crossing the 48-sample cap
        // must not promote the discarded bump into a control (the line stays straight).
        let mut straight = IncrementalSmoother::new(1.0, false);
        for i in 0..120 {
            let y = if i == 24 { 0.7 } else { 0.0 };
            straight.push([f64::from(i) * 2.0, y], 0.5);
            // (At i == 24 the bump is the pointer tip itself, which the stroke must follow.)
            if i != 24 {
                assert!(straight.points().iter().all(|p| p[1] == 0.0), "bent at i={i}: {:?}", straight.points());
            }
        }
        assert_eq!(straight.points(), [[0.0, 0.0], [238.0, 0.0]]);

        // L-corner, then a long straight run: no frame moves earlier ink by more than the
        // simplification tolerance (the cap used to snap it by ~4 px).
        let mut corner = IncrementalSmoother::new(1.0, false);
        let mut samples: Vec<[f64; 2]> = (0..=35).map(|i| [0.0, 52.5 - f64::from(i) * 1.5]).collect();
        samples.extend((1..=120).map(|i| [f64::from(i) * 1.5, 0.0]));
        let mut previous: Vec<[f64; 2]> = Vec::new();
        for (i, &pt) in samples.iter().enumerate() {
            corner.push(pt, 0.5);
            let now = corner.points().to_vec();
            if previous.len() >= 2 {
                let drift = previous.iter().map(|&p| dist_to_polyline(p, &now)).fold(0.0, f64::max);
                assert!(drift < 0.75, "frame {i} moved displayed ink by {drift}");
            }
            previous = now;
        }
    }

    #[test]
    fn incremental_smoother_edge_cases() {
        // Pressure noise under the 5% floor neither splits collinear geometry nor yields pressures.
        let mut noisy = IncrementalSmoother::new(1.0, true);
        for (x, p) in [(0.0, 0.48), (50.0, 0.52), (100.0, 0.48)] {
            noisy.push([x, 0.0], p);
        }
        assert_eq!(noisy.points(), [[0.0, 0.0], [100.0, 0.0]]);
        assert_eq!(noisy.pressures(), None);

        // A real taper still shapes the output.
        let mut taper = IncrementalSmoother::new(1.0, true);
        for (x, p) in [(0.0, 0.1), (50.0, 0.9), (100.0, 0.1)] {
            taper.push([x, 0.0], p);
        }
        assert!(taper.points().len() > 2);
        assert!(taper.pressures().is_some());

        // Mid-stroke zoom: samples pushed after zooming in use the new tolerance, so a 5 px
        // loop at 1x is kept instead of collapsing under the 0.1x dedup radius (15 units).
        let mut zoomed = IncrementalSmoother::new(0.1, false);
        zoomed.push([0.0, 0.0], 0.5);
        zoomed.set_zoom(1.0);
        for i in 1..=24 {
            let a = f64::from(i) / 24.0 * std::f64::consts::TAU;
            zoomed.push([5.0 * a.sin(), 5.0 - 5.0 * a.cos()], 0.5);
        }
        let [_, min_y, _, max_y] = zoomed.bounds().unwrap();
        assert!(max_y - min_y > 8.0, "loop collapsed: {:?}", zoomed.points());

        // A distinct release point is appended straight: the ink on screen keeps its shape.
        let mut release = IncrementalSmoother::new(1.0, false);
        for x in [0.0, 50.0, 100.0] {
            release.push([x, 0.0], 0.5);
        }
        let shown = release.points().to_vec();
        release.finish([100.0, 20.0], 0.5);
        assert_eq!(&release.points()[..shown.len()], shown.as_slice());
        assert_eq!(release.points()[shown.len()..], [[100.0, 20.0]]);
        assert!(!release.push([120.0, 20.0], 0.5), "finished smoother takes no more samples");

        // Non-finite samples are ignored; a lone sample stays a single finite point.
        let mut tap = IncrementalSmoother::new(1.0, true);
        tap.push([10.0, 10.0], 0.5);
        assert!(!tap.push([f64::NAN, 10.0], 0.5));
        tap.finish([f64::NAN, 1.0], 0.5);
        assert_eq!(tap.points(), [[10.0, 10.0]]);
    }

    #[test]
    fn incremental_smoother_caps_output_and_keeps_pressure_aligned() {
        // Dense zigzag shading with alternating light/heavy pressure: every sample is a
        // control, so without a cap the output would pass 16,384 points and drop pressures.
        let mut s = IncrementalSmoother::new(1.0, true);
        let mut had_pressure = false;
        for i in 0..6_000 {
            let y = if i % 2 == 0 { 0.0 } else { 10.0 };
            let p = if i % 4 < 2 { 0.2 } else { 0.9 };
            s.push([f64::from(i) * 2.0, y], p);
            assert!(s.points().len() <= MAX_OUTPUT_POINTS, "i={i}: {}", s.points().len());
            if let Some(pressures) = s.pressure_slice() {
                had_pressure = true;
                assert_eq!(pressures.len(), s.points().len());
            } else {
                assert!(!had_pressure, "pressure dropped mid-stroke at i={i}");
            }
        }
        assert!(s.prefix_epoch() > 0, "the cap must have thinned the settled prefix");
        assert_eq!(s.points().first(), Some(&[0.0, 0.0]));
        assert_eq!(s.points().last(), Some(&[11_998.0, 10.0]));
    }
}
