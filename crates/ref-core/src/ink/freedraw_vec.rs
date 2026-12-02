// From freedraw 1.0.4 (https://github.com/ducflair/freedraw).
// Copyright (c) 2021 Stephen Ruiz Ltd
// Copyright (c) 2025 Ducflair
// SPDX-License-Identifier: MIT. See THIRD_PARTY_NOTICES.md.

/// Negate a vector.
pub fn neg(a: [f64; 2]) -> [f64; 2] {
    [-a[0], -a[1]]
}

/// Add vectors.
pub fn add(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

/// Subtract vectors.
pub fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

/// Vector multiplication by scalar
pub fn mul(a: [f64; 2], n: f64) -> [f64; 2] {
    [a[0] * n, a[1] * n]
}

/// Perpendicular rotation of a vector A
pub fn per(a: [f64; 2]) -> [f64; 2] {
    [a[1], -a[0]]
}

/// Dot product
pub fn dpr(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

/// Length of the vector squared
pub fn len2(a: [f64; 2]) -> f64 {
    a[0] * a[0] + a[1] * a[1]
}

/// Dist length from A to B squared.
pub fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    len2(sub(a, b))
}

/// Rotate a vector around another vector by r (radians)
pub fn rot_around(a: [f64; 2], c: [f64; 2], r: f64) -> [f64; 2] {
    let s = r.sin();
    let c_val = r.cos();

    let px = a[0] - c[0];
    let py = a[1] - c[1];

    let nx = px * c_val - py * s;
    let ny = px * s + py * c_val;

    [nx + c[0], ny + c[1]]
}
