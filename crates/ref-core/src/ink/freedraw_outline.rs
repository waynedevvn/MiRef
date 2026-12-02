// From freedraw 1.0.4 (https://github.com/ducflair/freedraw).
// Copyright (c) 2021 Stephen Ruiz Ltd
// Copyright (c) 2025 Ducflair
// SPDX-License-Identifier: MIT. See THIRD_PARTY_NOTICES.md.

use freedraw::{StrokeOptions, StrokePoint, TaperType, get_stroke_radius};

#[path = "freedraw_vec.rs"]
mod vector;
use std::f64::consts::PI;
use vector::{add, dist2, dpr, mul, neg, per, rot_around};

// This is the rate of change for simulated pressure. It could be an option.
const RATE_OF_PRESSURE_CHANGE: f64 = 0.275;

const CAP_STEPS: u32 = 16;

/// Get an array of points (as `[x, y]`) representing the outline of a stroke.
///
/// # Arguments
/// * `points` - An array of StrokePoints as returned from `get_stroke_points`
/// * `options` - Options for the stroke generation
///
/// # Returns
/// An array of points (as `[x, y]`) that define the outline of the stroke
pub(super) fn get_stroke_outline_points(
    points: &[StrokePoint],
    options: &StrokeOptions,
) -> Vec<[f64; 2]> {
    let size = options.size.unwrap_or(16.0);
    let smoothing = options.smoothing.unwrap_or(0.5);
    let thinning = options.thinning.unwrap_or(0.5);
    let simulate_pressure = options.simulate_pressure.unwrap_or(true);
    let _is_complete = options.last.unwrap_or(false);

    // Define the easing function or use the default (identity function)
    let easing_fn = options.easing.unwrap_or(|t| t);

    // Get start and end options with defaults
    let start_options = options.start.clone().unwrap_or_default();
    let end_options = options.end.clone().unwrap_or_default();

    // Cap and taper settings
    let cap_start = start_options.cap.unwrap_or(true);
    let cap_end = end_options.cap.unwrap_or(true);

    // Taper start easing
    let taper_start_ease = start_options.easing.unwrap_or(|t| t * (2.0 - t));

    // Taper end easing
    let taper_end_ease = end_options.easing.unwrap_or(|t| 1.0 - (1.0 - t).powi(3));

    // We can't do anything with an empty array or a stroke with negative size
    if points.is_empty() || size <= 0.0 {
        return vec![];
    }

    // The total length of the line
    let total_length = points.last().map(|p| p.running_length).unwrap_or(0.0);

    // The minimum allowed distance between points (squared)
    let min_distance = (size * smoothing).powi(2);

    // Our collected left and right points
    let mut left_pts: Vec<[f64; 2]> = Vec::new();
    let mut right_pts: Vec<[f64; 2]> = Vec::new();

    // Previous pressure (start with average of first five pressures,
    // in order to prevent fat starts for every line. Drawn lines
    // almost always start slow!
    let mut prev_pressure = points
        .iter()
        .take(10)
        .fold(points[0].pressure, |acc, curr| {
            let mut pressure = curr.pressure;

            if simulate_pressure {
                // Speed of change - how fast should the the pressure changing?
                let sp = f64::min(1.0, curr.distance / size);
                // Rate of change - how much of a change is there?
                let rp = f64::min(1.0, 1.0 - sp);
                // Accelerate the pressure
                pressure = f64::min(1.0, acc + (rp - acc) * (sp * RATE_OF_PRESSURE_CHANGE));
            }

            (acc + pressure) / 2.0
        });

    // Calculate the first point's radius for the start cap
    let first_point_radius = if thinning > 0.0 {
        get_stroke_radius(size, thinning, points[0].pressure, Some(easing_fn))
    } else {
        size / 2.0
    };

    // Previous vector
    let mut prev_vector = points[0].vector;
    let mut prev_radius = first_point_radius;

    // Previous left and right points
    let mut pl = points[0].point;
    let mut pr = pl;

    // Determine taper settings
    let taper_start = match &start_options.taper {
        Some(taper) => match taper {
            TaperType::Bool(false) => 0.0,
            TaperType::Bool(true) => f64::max(size, total_length),
            TaperType::Number(value) => *value,
        },
        None => 0.0,
    };

    let taper_end = match &end_options.taper {
        Some(taper) => match taper {
            TaperType::Bool(false) => 0.0,
            TaperType::Bool(true) => f64::max(size, total_length),
            TaperType::Number(value) => *value,
        },
        None => 0.0,
    };

    // Iterate through the points and generate the outline
    for (i, curr) in points.iter().enumerate() {
        // Skip the first point
        if i == 0 {
            continue;
        }

        // Get the current point and vector
        let point = curr.point;
        let vector = curr.vector;
        let distance = curr.distance;
        let running_length = curr.running_length;

        // Calculate the current pressure
        let mut pressure = curr.pressure;

        // Simulate pressure if needed
        if thinning > 0.0 && simulate_pressure {
            let sp = f64::min(1.0, distance / size);
            let rp = f64::min(1.0, 1.0 - sp);
            pressure = f64::min(
                1.0,
                prev_pressure + (rp - prev_pressure) * (sp * RATE_OF_PRESSURE_CHANGE),
            );
        }

        prev_pressure = pressure;

        // Calculate the current radius
        let radius = if thinning > 0.0 {
            get_stroke_radius(size, thinning, pressure, Some(easing_fn))
        } else {
            size / 2.0
        };

        // Apply tapering if needed
        let ts = if running_length < taper_start {
            taper_start_ease(running_length / taper_start)
        } else {
            1.0
        };

        let te = if total_length - running_length < taper_end {
            taper_end_ease((total_length - running_length) / taper_end)
        } else {
            1.0
        };

        let radius = (0.01f64).min(size / 2.0).max(radius * f64::min(ts, te));

        // Calculate the normal vector for this point
        let normal_vector = per(vector);

        // Calculate the offset points for this point
        let offset_vector = mul(normal_vector, radius);
        let left_point = add(point, offset_vector);
        let right_point = add(point, neg(offset_vector));

        let dot = dpr(prev_vector, vector);
        let previous_normal = per(prev_vector);
        if i > 1 && dot < 0.5 {
            // Sweep the outer edge around the actual turn, which is at the previous sample.
            let pivot = points[i - 1].point;
            let turn = (prev_vector[0] * vector[1] - prev_vector[1] * vector[0]).atan2(dot);
            let (outer, sign) = if turn > 0.0 {
                (&mut right_pts, -1.0)
            } else {
                (&mut left_pts, 1.0)
            };
            let edge = add(pivot, mul(previous_normal, prev_radius * sign));
            let steps = (turn.abs() / (PI / 8.0)).ceil() as u32;
            for step in 0..=steps {
                outer.push(rot_around(
                    edge,
                    pivot,
                    turn * f64::from(step) / f64::from(steps),
                ));
            }
            pl = left_pts.last().copied().unwrap_or(pl);
            pr = right_pts.last().copied().unwrap_or(pr);
        } else {
            // Bridge the offset directions on gentle turns.
            let offset_a = mul(previous_normal, radius);
            let tl = add(point, offset_a);
            let tr = add(point, neg(offset_a));
            if dist2(pl, tl) > min_distance {
                left_pts.push(tl);
                pl = tl;
            }
            if dist2(pr, tr) > min_distance {
                right_pts.push(tr);
                pr = tr;
            }
        }

        // Keep both sides of the first and last cross-sections, even on short strokes.
        let endpoint = i == 1 || i == points.len() - 1;
        if (endpoint || dist2(pl, left_point) > min_distance)
            && left_pts.last() != Some(&left_point)
        {
            left_pts.push(left_point);
            pl = left_point;
        }
        if (endpoint || dist2(pr, right_point) > min_distance)
            && right_pts.last() != Some(&right_point)
        {
            right_pts.push(right_point);
            pr = right_point;
        }
        prev_vector = vector;
        prev_radius = radius;
    }

    // Add caps if needed
    let mut result = Vec::new();

    // Get the closed flag
    let close_path = options.closed.unwrap_or(false);

    // Start cap, or the zero-width tip at the head of a tapered stroke.
    let first = &points[0];
    if cap_start {
        let start_left = add(first.point, mul(per(first.vector), first_point_radius));
        for step in 0..=CAP_STEPS {
            result.push(rot_around(
                start_left,
                first.point,
                PI * f64::from(step) / f64::from(CAP_STEPS),
            ));
        }
    } else if taper_start > 0.0 {
        result.push(first.point);
    }

    // Add right side points (from start to end)
    for p in right_pts.iter() {
        result.push(*p);
    }

    // End cap
    if cap_end && !right_pts.is_empty() {
        let last_point = points.last().map(|p| p.point).unwrap_or_default();
        let last_vector = points.last().map(|p| p.vector).unwrap_or_default();
        let last_normal = per(last_vector);

        let last_radius = if points.len() > 1 {
            let last_pressure = points.last().map(|p| p.pressure).unwrap_or(0.5);
            if thinning > 0.0 {
                get_stroke_radius(size, thinning, last_pressure, Some(easing_fn))
            } else {
                size / 2.0
            }
        } else {
            first_point_radius
        };

        let tapered_radius = if taper_end > 0.0 {
            (0.01f64).min(size / 2.0)
        } else {
            last_radius
        };

        let offset_vector = mul(last_normal, tapered_radius);
        let end_right = add(last_point, neg(offset_vector));
        let end_left = add(last_point, offset_vector);

        // Add semicircular cap (from right to left)
        if points.len() > 1 {
            for step in 0..=CAP_STEPS {
                let t = f64::from(step) / f64::from(CAP_STEPS);
                result.push(rot_around(end_right, last_point, t * PI));
            }
        } else {
            result.push(end_left);
        }
    }

    // Add left side points (from end to start)
    for p in left_pts.iter().rev() {
        result.push(*p);
    }

    // Close the path if needed
    if close_path && !result.is_empty() && result.len() > 1 {
        result.push(result[0]);
    }
    // If not explicitly closed, ensure we close it for testing purposes
    else if !result.is_empty() && result.len() > 1 && result[0] != result[result.len() - 1] {
        result.push(result[0]);
    }

    result
}
