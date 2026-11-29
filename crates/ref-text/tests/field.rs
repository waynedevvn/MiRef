//! Distance-field cell tests, A2/A3 reference render tests, and the S1/S1b measurement report.
use ref_text::field::{
    self, EM, EM_COMPLEX, ForcedFailure, GUARD, Made, Outline, Params, RANGE, WEIGHT_BIAS,
    generate, generate_from_outline, generate_timed, generate_with, glyph_segment_count,
    grow_with, ink, outline_perimeter, outset, render, render_with, shaped_face_ids,
};
use ref_text::{Mask, Style, add_font, covering, darken, face, font_epoch, raster};
use std::path::PathBuf;
use std::sync::OnceLock;
use zeno::{Command, Vector};

// Acceptance limits from spec section 14 (A2 and A3). Never loosen to make a test pass.
const A2_MAD_LARGE: f64 = 0.015; // ppem >= 24, shape against field::outset (exact reference)
const A2_INK_LARGE: f64 = 0.02;  // ppem >= 24 (2%), weight against ref_text::raster
const A2_MAD_SMALL: f64 = 0.03;  // 12 <= ppem < 24, shape against field::outset (exact reference)
const A2_INK_SMALL: f64 = 0.05;  // 12 <= ppem < 24 (5%), weight against ref_text::raster
const A3_EDGE_DISP: f64 = 0.35;  // zoom >= 1, device pixels against ref_text::raster
const A3_STEM_WIDTH: f64 = 1.3;  // zoom >= 1, 10%-90% vertical stem width in device pixels
const A3_INK_TINY: f64 = 0.10;   // 8 ppem (zoom 0.25), 10% weight against ref_text::raster

const A2_PPEMS: [f64; 10] = [12., 14., 16., 18., 20., 24., 28., 32., 36., 48.];
const FULL_CLIP: [f64; 4] = [-2000., -2000., 8000., 2000.];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn init_fonts() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let root = repo_root();
        let files = [
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Regular.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Medium.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-SemiBold.ttf",
            "spikes/gpui-native/assets/fonts/PlusJakartaSans-Bold.ttf",
            "spikes/gpui-native/assets/fonts/IBMPlexMono-Regular.ttf",
            "spikes/gpui-native/assets/fonts/IBMPlexMono-Medium.ttf",
            "crates/ref-text/fonts/NotoSans.ttf",
        ];
        for rel in files {
            let path = root.join(rel);
            let data = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("failed to read test font {}: {e}", path.display()));
            add_font(data);
        }
    });
}

fn style(family: &str, size: f64, weight: u16, italic: bool) -> Style {
    Style { family: family.into(), size, weight, italic, spacing: 0.0 }
}

fn has_cjk_font() -> bool {
    let s = style("Open Sans", 24., 400, false);
    covering('日', &s).is_some()
        && covering('漢', &s).is_some()
        && raster("日本語", &s, 1.0, FULL_CLIP).is_some()
}

struct Metrics {
    mad: f64,
    ink_ratio: f64,
    ink_rel_err: f64,
    edge_disp: f64,
}

fn compare_masks(r: &Mask, f: &Mask, perimeter: f64) -> Metrics {
    let u_left = r.left.min(f.left);
    let u_top = r.top.min(f.top);
    let u_right = (r.left + r.width as i32).max(f.left + f.width as i32);
    let u_bottom = (r.top + r.height as i32).max(f.top + f.height as i32);

    let get = |m: &Mask, x: i32, y: i32| -> u8 {
        if x < m.left || y < m.top || x >= m.left + m.width as i32 || y >= m.top + m.height as i32 {
            0
        } else {
            m.alpha[((y - m.top) as u32 * m.width + (x - m.left) as u32) as usize]
        }
    };

    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut sum_abs = 0.0f64;
    let mut ink_r = 0.0f64;
    let mut ink_f = 0.0f64;
    let mut diff_area = 0u64;

    for y in u_top..u_bottom {
        for x in u_left..u_right {
            let rv = get(r, x, y);
            let fv = get(f, x, y);
            if rv > 0 || fv > 0 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
            let rf = f64::from(rv) / 255.0;
            let ff = f64::from(fv) / 255.0;
            sum_abs += (rf - ff).abs();
            ink_r += rf;
            ink_f += ff;
            if (rv >= 128) != (fv >= 128) {
                diff_area += 1;
            }
        }
    }

    let box_area = if min_x <= max_x && min_y <= max_y {
        ((max_x - min_x + 1) as f64) * ((max_y - min_y + 1) as f64)
    } else {
        1.0
    };
    let mad = sum_abs / box_area;
    let ink_ratio = if ink_r > 0.0 { ink_f / ink_r } else { 1.0 };
    let ink_rel_err = if ink_r > 0.0 { (ink_f - ink_r).abs() / ink_r } else { 0.0 };
    let edge_disp = if perimeter > 0.0 { diff_area as f64 / perimeter } else { 0.0 };
    Metrics { mad, ink_ratio, ink_rel_err, edge_disp }
}

/// Measures the 10%-90% transition width (in device pixels) of a vertical stem edge of `'I'`
/// at `ppem` using fine 0.02-px sub-pixel sampling of `field::coverage` (avoids integer-grid
/// clamping distortion when an edge transitions over 1 pixel `[0.0, 0.5, 1.0]`).
fn vertical_stem_10_90_width(ppem: f32) -> f64 {
    let f = face(&style("Open Sans", f64::from(ppem), 400, false));
    let gid = f.font.charmap().map_unicode('I').unwrap().to_u32();
    let Made::Cell(cell) = generate(&f, gid) else { panic!("'I' must produce a Cell") };
    let tpp = cell.em / ppem;
    let jac = [tpp, 0.0, 0.0, tpp];
    let v = cell.height as f32 * 0.5;
    let step_px = 0.02f32;
    let n = ((cell.width as f32 / tpp) / step_px).ceil() as usize;
    let scan: Vec<f64> = (0..=n)
        .map(|i| {
            let u = (i as f32 * step_px) * tpp;
            f64::from(field::coverage(&cell, [u, v], jac, false))
        })
        .collect();

    let mut x_lo = None;
    let mut x_hi = None;
    for i in 0..scan.len().saturating_sub(1) {
        let a = scan[i];
        let b = scan[i + 1];
        if x_lo.is_none() && a <= 0.10 && b >= 0.10 && b > a {
            x_lo = Some((i as f64 + (0.10 - a) / (b - a)) * f64::from(step_px));
        }
        if x_hi.is_none() && a <= 0.90 && b >= 0.90 && b > a {
            x_hi = Some((i as f64 + (0.90 - a) / (b - a)) * f64::from(step_px));
            break;
        }
    }
    let rising = (x_hi.expect("rising 0.90") - x_lo.expect("rising 0.10")).abs();

    let mut x_hi2 = None;
    let mut x_lo2 = None;
    for i in 0..scan.len().saturating_sub(1) {
        let a = scan[i];
        let b = scan[i + 1];
        if x_hi2.is_none() && a >= 0.90 && b <= 0.90 && a > b {
            x_hi2 = Some((i as f64 + (0.90 - a) / (b - a)) * f64::from(step_px));
        }
        if x_hi2.is_some() && x_lo2.is_none() && a >= 0.10 && b <= 0.10 && a > b {
            x_lo2 = Some((i as f64 + (0.10 - a) / (b - a)) * f64::from(step_px));
            break;
        }
    }
    let falling = (x_lo2.expect("falling 0.10") - x_hi2.expect("falling 0.90")).abs();
    rising.max(falling)
}

fn median3_u8(r: u8, g: u8, b: u8) -> u8 {
    r.min(g).max(r.max(g).min(b))
}

fn a2_samples() -> Vec<(&'static str, &'static str, Style)> {
    let fake_bold_style = style("IBM Plex Mono", 16., 700, false);
    assert!(
        face(&fake_bold_style).fake_bold,
        "IBM Plex Mono 700 must be fake_bold (only Regular and Medium are loaded)"
    );
    let mut v = vec![
        ("Open Sans 300", "Sphinx of black quartz 0123456789", style("Open Sans", 16., 300, false)),
        ("Open Sans 400", "Sphinx of black quartz 0123456789", style("Open Sans", 16., 400, false)),
        ("Open Sans 700", "Sphinx of black quartz 0123456789", style("Open Sans", 16., 700, false)),
        ("Open Sans 400 italic", "Sphinx of black quartz 0123456789", style("Open Sans", 16., 400, true)),
        ("Plus Jakarta Sans 600", "Design Boards & Notes 2026", style("Plus Jakarta Sans", 16., 600, false)),
        ("IBM Plex Mono 400", "fn coverage(uv: [f32; 2]) -> f32", style("IBM Plex Mono", 16., 400, false)),
        ("IBM Plex Mono 700 (fake bold)", "fn coverage(uv: [f32; 2]) -> f32", fake_bold_style),
        ("Vietnamese stacked", "Tiếng Việt: Ắ Ặ Ệ Ổ Ự ữ ệ ấ ồ ử", style("Open Sans", 16., 400, false)),
    ];
    if has_cjk_font() {
        v.push(("CJK (system)", "日本語のテスト漢字", style("Open Sans", 16., 400, false)));
    }
    v
}

/// Computes the exact supersampled outset reference matching the two `grow` values `coverage_with`
/// uses at `ppem = style.size * scale` (spec 15, test 2).
fn exact_outset(text: &str, s: &Style, scale: f64, params: &Params) -> Mask {
    let ppem = (s.size * scale) as f32;
    let g_plain = grow_with(ppem, params.em, false, params);
    let g_bold = grow_with(ppem, params.em, true, params);
    let min_grow = g_plain.min(g_bold).max(1e-4);
    let n = (1.5 / min_grow).ceil().max(4.0) as u32;
    outset(text, s, scale, FULL_CLIP, [g_plain, g_bold], n).expect("outset mask")
}

/// Replaces ASCII and UTF-16BE occurrences of `from` with equal-length `to` in TTF bytes.
fn rename_ttf_family(mut data: Vec<u8>, from: &str, to: &str) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let from_a = from.as_bytes();
    let to_a = to.as_bytes();
    let mut i = 0;
    while i + from_a.len() <= data.len() {
        if &data[i..i + from_a.len()] == from_a {
            data[i..i + from_a.len()].copy_from_slice(to_a);
            i += from_a.len();
        } else {
            i += 1;
        }
    }
    let from_u16: Vec<u8> = from.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let to_u16: Vec<u8> = to.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut j = 0;
    while j + from_u16.len() <= data.len() {
        if &data[j..j + from_u16.len()] == from_u16.as_slice() {
            data[j..j + from_u16.len()].copy_from_slice(&to_u16);
            j += from_u16.len();
        } else {
            j += 1;
        }
    }
    data
}

// ---------- Test Plan Item 1: Cell tests ----------

#[test]
fn cell_outline_space_borders_and_determinism() {
    init_fonts();
    let f = face(&style("Open Sans", 16., 400, false));
    let gid_a = f.font.charmap().map_unicode('A').expect("'A' glyph").to_u32();
    let gid_space = f.font.charmap().map_unicode(' ').expect("' ' glyph").to_u32();

    assert!(matches!(generate(&f, gid_space), Made::Empty), "space must be Empty");

    let Made::Cell(c1) = generate(&f, gid_a) else { panic!("'A' must produce a Cell") };
    let Made::Cell(c2) = generate(&f, gid_a) else { panic!("second 'A' must produce a Cell") };

    assert!(!c1.plain, "Open Sans 'A' should not fall back to plain SDF");
    assert_eq!(c1.rgba.len(), (c1.width * c1.height * 4) as usize);
    assert_eq!(c1.rgba, c2.rgba, "generate must be deterministic");
    assert_eq!((c1.width, c1.height, c1.em, c1.left, c1.top), (c2.width, c2.height, c2.em, c2.left, c2.top));

    // Border texels must be fully outside (median(RGB) == 0 and A == 0).
    for y in 0..c1.height {
        for x in 0..c1.width {
            if x == 0 || y == 0 || x == c1.width - 1 || y == c1.height - 1 {
                let i = ((y * c1.width + x) * 4) as usize;
                let med = median3_u8(c1.rgba[i], c1.rgba[i + 1], c1.rgba[i + 2]);
                let a = c1.rgba[i + 3];
                assert_eq!(
                    (med, a),
                    (0, 0),
                    "border texel ({x},{y}) not fully outside: rgba={:?}",
                    &c1.rgba[i..i + 4]
                );
            }
        }
    }
}

#[test]
fn ink_formula_values_and_continuity() {
    let cases = [
        (0.168f32, 0.0564f32),
        (0.35, 0.2444),
        (0.83, 0.8228),
        (1.07, 1.07),
    ];
    for (h, expected) in cases {
        let got = ink(h);
        assert!(
            (got - expected).abs() <= 0.0005,
            "ink({h}) = {got:.6}, expected {expected:.4} +/- 0.0005"
        );
    }
    // No step at the two branch joins h = 1/3 and h = 1.
    let eps = 1e-5f32;
    for knot in [1.0f32 / 3.0, 1.0] {
        let lo = ink(knot - eps);
        let mid = ink(knot);
        let hi = ink(knot + eps);
        assert!(lo <= mid && mid <= hi, "ink not monotonic across {knot}: {lo}, {mid}, {hi}");
        assert!(
            (hi - lo).abs() < 1e-4,
            "step at knot {knot}: ink(-)={lo:.6}, ink(+)={hi:.6}"
        );
    }
}

#[test]
fn cell_true_distance_analytic_rect_and_circle_and_straight_rgb_match() {
    // 1. Rectangle with non-integer texel edges [0.113, -0.687] .. [0.789, -0.017] in ems (y-down)
    // so the 4x AA sub-pixel seeding branch (`0 < raw < 255` -> `signed_edge_offset`) runs on all 4 sides.
    let (rx0, ry0, rx1, ry1) = (0.113f32, -0.687f32, 0.789f32, -0.017f32);
    let rect = Outline {
        commands: vec![
            Command::MoveTo(Vector::new(rx0, ry0)),
            Command::LineTo(Vector::new(rx1, ry0)),
            Command::LineTo(Vector::new(rx1, ry1)),
            Command::LineTo(Vector::new(rx0, ry1)),
            Command::Close,
        ],
        bounds: [rx0, ry0, rx1, ry1],
        segments: 4,
    };
    let Made::Cell(rc) = generate_from_outline(&rect, &Params::DEFAULT) else {
        panic!("rect must produce a Cell");
    };
    assert!(!rc.plain);

    let cx0 = (rx0 - rc.left) * rc.em;
    let cy0 = (ry0 - rc.top) * rc.em;
    let cx1 = (rx1 - rc.left) * rc.em;
    let cy1 = (ry1 - rc.top) * rc.em;
    let half_w = (cx1 - cx0) * 0.5;
    let half_h = (cy1 - cy0) * 0.5;
    let mid_x = (cx0 + cx1) * 0.5;
    let mid_y = (cy0 + cy1) * 0.5;

    let mut max_rect_err = 0.0f32;
    let mut max_rect_info = (0u32, 0u32, 0.0f32, 0.0f32);
    let mut max_straight_rgb_diff = 0u8;
    let mut straight_checked = 0usize;
    for y in 0..rc.height {
        for x in 0..rc.width {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let qx = (px - mid_x).abs() - half_w;
            let qy = (py - mid_y).abs() - half_h;
            // Signed distance positive inside, negative outside (in texels).
            let exact = -(qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0));
            let i = ((y * rc.width + x) * 4) as usize;
            let a_u8 = rc.rgba[i + 3];
            if exact.abs() < RANGE * 0.5 - 0.5 {
                let decoded = (a_u8 as f32 / 255.0 - 0.5) * RANGE;
                let err = (decoded - exact).abs();
                if err > max_rect_err {
                    max_rect_err = err;
                    max_rect_info = (x, y, decoded, exact);
                }
            }
            // Away from the 4 corners along straight edges, RGB median must match A within 1/255.
            let near_vert = (px - cx0).abs().min((px - cx1).abs()) < 2.0
                && py > cy0 + 2.5
                && py < cy1 - 2.5;
            let near_horiz = (py - cy0).abs().min((py - cy1).abs()) < 2.0
                && px > cx0 + 2.5
                && px < cx1 - 2.5;
            if (near_vert || near_horiz) && a_u8 > 5 && a_u8 < 250 {
                let med = median3_u8(rc.rgba[i], rc.rgba[i + 1], rc.rgba[i + 2]);
                max_straight_rgb_diff = max_straight_rgb_diff.max(med.abs_diff(a_u8));
                straight_checked += 1;
            }
        }
    }
    assert!(straight_checked > 50, "expected >50 rect straight-edge texels, got {straight_checked}");
    assert!(
        max_rect_err <= 0.06,
        "rect A-channel max error {max_rect_err:.4} texels > 0.06 at ({},{}) decoded={:.4} exact={:.4} rect=[{cx0},{cy0}]..[{cx1},{cy1}]",
        max_rect_info.0, max_rect_info.1, max_rect_info.2, max_rect_info.3
    );
    assert!(
        max_straight_rgb_diff <= 1,
        "rect straight edge |median(RGB) - A| = {max_straight_rgb_diff}/255 > 1/255"
    );

    // 2. Tilted straight-edged parallelogram (exercises AA seeding + Sobel normal on slanted edges).
    let pv = [
        Vector::new(0.283f32, -0.713f32),
        Vector::new(0.817f32, -0.627f32),
        Vector::new(0.617f32, -0.037f32),
        Vector::new(0.083f32, -0.123f32),
    ];
    let para = Outline {
        commands: vec![
            Command::MoveTo(pv[0]),
            Command::LineTo(pv[1]),
            Command::LineTo(pv[2]),
            Command::LineTo(pv[3]),
            Command::Close,
        ],
        bounds: [0.083, -0.713, 0.817, -0.037],
        segments: 4,
    };
    let Made::Cell(pc) = generate_from_outline(&para, &Params::DEFAULT) else {
        panic!("parallelogram must produce a Cell");
    };
    assert!(!pc.plain);
    let tv: [[f32; 2]; 4] = pv.map(|v| [(v.x - pc.left) * pc.em, (v.y - pc.top) * pc.em]);
    let mut max_para_err = 0.0f32;
    let mut max_para_info = (0u32, 0u32, 0.0f32, 0.0f32);
    let mut max_para_rgb_diff = 0u8;
    let mut para_straight_checked = 0usize;
    for y in 0..pc.height {
        for x in 0..pc.width {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let mut min_d = f32::INFINITY;
            let mut all_pos = true;
            let mut all_neg = true;
            let mut min_corner_d = f32::INFINITY;
            for k in 0..4 {
                let a = tv[k];
                let b = tv[(k + 1) % 4];
                min_corner_d = min_corner_d.min((px - a[0]).hypot(py - a[1]));
                let abx = b[0] - a[0];
                let aby = b[1] - a[1];
                let apx = px - a[0];
                let apy = py - a[1];
                let cross = abx * apy - aby * apx;
                if cross < 0.0 {
                    all_pos = false;
                }
                if cross > 0.0 {
                    all_neg = false;
                }
                let t = ((apx * abx + apy * aby) / (abx * abx + aby * aby)).clamp(0.0, 1.0);
                let d = (apx - abx * t).hypot(apy - aby * t);
                min_d = min_d.min(d);
            }
            let exact = if all_pos || all_neg { min_d } else { -min_d };
            let i = ((y * pc.width + x) * 4) as usize;
            let a_u8 = pc.rgba[i + 3];
            if exact.abs() < RANGE * 0.5 - 0.5 {
                let decoded = (a_u8 as f32 / 255.0 - 0.5) * RANGE;
                let err = (decoded - exact).abs();
                if err > max_para_err {
                    max_para_err = err;
                    max_para_info = (x, y, decoded, exact);
                }
            }
            if exact.abs() < 2.0 && min_corner_d > 3.5 && a_u8 > 5 && a_u8 < 250 {
                let med = median3_u8(pc.rgba[i], pc.rgba[i + 1], pc.rgba[i + 2]);
                max_para_rgb_diff = max_para_rgb_diff.max(med.abs_diff(a_u8));
                para_straight_checked += 1;
            }
        }
    }
    assert!(
        para_straight_checked > 50,
        "expected >50 parallelogram straight-edge texels, got {para_straight_checked}"
    );
    assert!(
        max_para_err <= 0.06,
        "parallelogram A-channel max error {max_para_err:.4} texels > 0.06 at ({},{}) decoded={:.4} exact={:.4}",
        max_para_info.0, max_para_info.1, max_para_info.2, max_para_info.3
    );
    assert!(
        max_para_rgb_diff <= 1,
        "parallelogram straight edge |median(RGB) - A| = {max_para_rgb_diff}/255 > 1/255"
    );

    // 3. Circle centered at (0.4, -0.4), radius 0.35 em (4 cubic Bezier quadrants).
    let (ccx, ccy, rad) = (0.4f32, -0.4f32, 0.35f32);
    let k = 0.55228475f32 * rad;
    let circle = Outline {
        commands: vec![
            Command::MoveTo(Vector::new(ccx + rad, ccy)),
            Command::CurveTo(
                Vector::new(ccx + rad, ccy + k),
                Vector::new(ccx + k, ccy + rad),
                Vector::new(ccx, ccy + rad),
            ),
            Command::CurveTo(
                Vector::new(ccx - k, ccy + rad),
                Vector::new(ccx - rad, ccy + k),
                Vector::new(ccx - rad, ccy),
            ),
            Command::CurveTo(
                Vector::new(ccx - rad, ccy - k),
                Vector::new(ccx - k, ccy - rad),
                Vector::new(ccx, ccy - rad),
            ),
            Command::CurveTo(
                Vector::new(ccx + k, ccy - rad),
                Vector::new(ccx + rad, ccy - k),
                Vector::new(ccx + rad, ccy),
            ),
            Command::Close,
        ],
        bounds: [ccx - rad, ccy - rad, ccx + rad, ccy + rad],
        segments: 4,
    };
    let Made::Cell(cc) = generate_from_outline(&circle, &Params::DEFAULT) else {
        panic!("circle must produce a Cell");
    };
    let tcx = (ccx - cc.left) * cc.em;
    let tcy = (ccy - cc.top) * cc.em;
    let trad = rad * cc.em;
    let mut max_circle_err = 0.0f32;
    for y in 0..cc.height {
        for x in 0..cc.width {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let exact = trad - (px - tcx).hypot(py - tcy);
            if exact.abs() < RANGE * 0.5 - 0.5 {
                let i = ((y * cc.width + x) * 4) as usize;
                let decoded = (cc.rgba[i + 3] as f32 / 255.0 - 0.5) * RANGE;
                max_circle_err = max_circle_err.max((decoded - exact).abs());
            }
        }
    }
    assert!(
        max_circle_err <= 0.06,
        "circle A-channel max error {max_circle_err:.4} texels > 0.06"
    );
}

#[test]
fn cell_forced_fdsm_failure_gives_plain_sdf() {
    init_fonts();
    let f = face(&style("Open Sans", 16., 400, false));
    let gid = f.font.charmap().map_unicode('G').unwrap().to_u32();

    // Exercise both guards inside `build_msdf`'s `catch_unwind` closure: panic and non-finite output.
    for mode in [ForcedFailure::Panic, ForcedFailure::NonFinite] {
        let params = Params { force_fdsm_failure: mode, ..Params::DEFAULT };
        let Made::Cell(cell) = generate_with(&f, gid, &params) else {
            panic!("expected cell for {mode:?}")
        };
        assert!(cell.plain, "forced failure {mode:?} must set cell.plain = true");
        for px in cell.rgba.chunks_exact(4) {
            assert_eq!(px[0], px[3]);
            assert_eq!(px[1], px[3]);
            assert_eq!(px[2], px[3]);
        }
    }

    // Also verify `generate_timed` runs the exact same code path as `generate_with` (including cleared borders).
    let Made::Cell(normal) = generate_with(&f, gid, &Params::DEFAULT) else { panic!() };
    let (Made::Cell(timed), _, _) = generate_timed(&f, gid, &Params::DEFAULT) else { panic!() };
    assert_eq!(normal.rgba, timed.rgba, "generate_timed must produce identical bytes to generate_with");
}

#[test]
fn face_id_shared_across_fake_styles_and_epoch_bumps() {
    init_fonts();
    let upright = face(&style("Open Sans", 16., 400, false));
    let fake_italic = face(&style("Open Sans", 16., 400, true));
    let bold = face(&style("Open Sans", 16., 700, false));
    assert!(fake_italic.fake_italic);
    assert_eq!(upright.id, fake_italic.id, "upright and fake-italic must share Face.id");
    assert_ne!(upright.id, bold.id, "distinct outlines must have distinct Face.id");

    // IBM Plex Mono has Regular + Medium (500), no Bold -> weight 700 is fake_bold on the same face.
    let mono_reg = face(&style("IBM Plex Mono", 16., 400, false));
    let mono_reg_it = face(&style("IBM Plex Mono", 16., 400, true));
    assert_eq!(mono_reg.id, mono_reg_it.id);

    let mono_med = face(&style("IBM Plex Mono", 16., 500, false));
    let mono_fake_bold = face(&style("IBM Plex Mono", 16., 700, false));
    assert!(mono_fake_bold.fake_bold, "IBM Plex Mono 700 must be fake_bold");
    assert_eq!(mono_med.id, mono_fake_bold.id, "fake-bold wrapper must share Face.id");

    // Verify `add_font` bumps `font_epoch()` AND clears `shape::cache()` so a previously shaped
    // run for an unloaded family switches to the newly added `Face.id`.
    let custom_style = style("MiRef TestFam", 16., 400, false);
    let ids_before = shaped_face_ids("Hello world", &custom_style);
    assert!(!ids_before.is_empty());
    assert!(
        ids_before.iter().all(|&id| id == upright.id),
        "unloaded family should shape with fallback Open Sans id {}, got {:?}",
        upright.id,
        ids_before
    );

    let before = font_epoch();
    let raw = std::fs::read(repo_root().join("spikes/gpui-native/assets/fonts/IBMPlexMono-Regular.ttf")).unwrap();
    let renamed = rename_ttf_family(raw, "IBM Plex Mono", "MiRef TestFam");
    add_font(renamed);
    assert!(font_epoch() > before, "add_font must raise font_epoch()");

    let new_face = face(&custom_style);
    assert_ne!(new_face.id, upright.id, "added font must get its own Face.id");
    let ids_after = shaped_face_ids("Hello world", &custom_style);
    assert!(
        ids_after.iter().all(|&id| id == new_face.id),
        "shape cache must be cleared by add_font: expected new Face.id {}, got {:?}",
        new_face.id,
        ids_after
    );
}

// ---------- Test Plan Item 2: Reference render tests (Self-check, A2 & A3) ----------

#[test]
fn outset_self_check_reproduces_raster() {
    init_fonts();
    let samples = a2_samples();
    for (name, text, base_style) in &samples {
        for &ppem in &[16.0f64, 32.0] {
            let mut s = base_style.clone();
            s.size = ppem;
            let r = raster(text, &s, 1.0, FULL_CLIP).expect("raster mask");
            let w = darken(ppem as f32);
            let half = [w, w + 0.015 * ppem as f32];
            let o = outset(text, &s, 1.0, FULL_CLIP, half, 1).expect("outset n=1 mask");
            assert_eq!(
                (o.left, o.top, o.width, o.height, o.complete),
                (r.left, r.top, r.width, r.height, r.complete),
                "outset(n=1) rect mismatch for {name} @ {ppem}ppem"
            );
            let max_diff = o
                .alpha
                .iter()
                .zip(&r.alpha)
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            assert!(
                max_diff <= 1,
                "outset(n=1) differs from raster by {max_diff} levels (> 1) for {name} @ {ppem}ppem"
            );
        }
    }
}

#[test]
fn reference_render_a2_matrix() {
    init_fonts();
    let samples = a2_samples();
    let mut failures = Vec::new();
    for (name, text, base_style) in &samples {
        for &ppem in &A2_PPEMS {
            let mut s = base_style.clone();
            s.size = ppem;
            let r = raster(text, &s, 1.0, FULL_CLIP).expect("raster mask");
            let o = exact_outset(text, &s, 1.0, &Params::DEFAULT);
            let f = render(text, &s, 1.0, FULL_CLIP).expect("field mask");
            let perim = outline_perimeter(text, &s, 1.0);
            let m_raster = compare_masks(&r, &f, perim);
            let m_outset = compare_masks(&o, &f, perim);
            let (mad_lim, ink_lim) = if ppem >= 24.0 {
                (A2_MAD_LARGE, A2_INK_LARGE)
            } else {
                (A2_MAD_SMALL, A2_INK_SMALL)
            };
            if m_outset.mad > mad_lim || m_raster.ink_rel_err > ink_lim {
                failures.push(format!(
                    "{name} @ {ppem}ppem: mad_outset={:.4} (lim {mad_lim}), ink_err={:+.2}% (lim {:.0}%, ratio={:.4}), mad_raster={:.4}",
                    m_outset.mad,
                    (m_raster.ink_ratio - 1.0) * 100.0,
                    ink_lim * 100.0,
                    m_raster.ink_ratio,
                    m_raster.mad,
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "A2 limits exceeded ({} cases):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn reference_render_a3_zoom_matrix() {
    init_fonts();
    let s = style("Open Sans", 16.0, 400, false);
    let text = "Sphinx of black quartz 0123456789";
    let mut failures = Vec::new();

    for &zoom in &[0.25f64, 0.5, 1.0, 2.0, 4.0, 8.0] {
        let scale = zoom * 2.0; // dpr 2
        let r = raster(text, &s, scale, FULL_CLIP).expect("raster");
        let f = render(text, &s, scale, FULL_CLIP).expect("field");
        let perim = outline_perimeter(text, &s, scale);
        let m_raster = compare_masks(&r, &f, perim);

        if zoom >= 1.0 {
            let stem_w = vertical_stem_10_90_width((16.0 * scale) as f32);
            if m_raster.edge_disp > A3_EDGE_DISP || stem_w > A3_STEM_WIDTH {
                failures.push(format!(
                    "zoom {zoom}x ({}ppem): edge_disp={:.3} (lim {A3_EDGE_DISP}), stem_10_90={:.3} (lim {A3_STEM_WIDTH})",
                    16.0 * scale,
                    m_raster.edge_disp,
                    stem_w
                ));
            }
        } else if (zoom - 0.5).abs() < 1e-6 {
            let o = exact_outset(text, &s, scale, &Params::DEFAULT);
            let m_outset = compare_masks(&o, &f, perim);
            if m_outset.mad > A2_MAD_SMALL || m_raster.ink_rel_err > A2_INK_SMALL {
                failures.push(format!(
                    "zoom 0.5x (16ppem): mad_outset={:.4} (lim {A2_MAD_SMALL}), ink_err={:+.2}% (lim 5%)",
                    m_outset.mad,
                    (m_raster.ink_ratio - 1.0) * 100.0
                ));
            }
        } else if m_raster.ink_rel_err > A3_INK_TINY {
            failures.push(format!(
                "zoom 0.25x (8ppem): ink_err={:+.2}% (lim 10%)",
                (m_raster.ink_ratio - 1.0) * 100.0
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "A3 limits exceeded:\n{}",
        failures.join("\n")
    );
}

// ---------- Step 5: S1b Measurement Report ----------

#[test]
#[ignore]
fn report() {
    init_fonts();
    let samples = a2_samples();
    let s16 = style("Open Sans", 16.0, 400, false);
    let a3_text = "Sphinx of black quartz 0123456789";

    println!("=== S1b FIELD-WEIGHT REPORT ===");
    println!(
        "Constants: EM={EM}, EM_COMPLEX={EM_COMPLEX}, COMPLEX_SEGMENTS={}, RANGE={RANGE}, PAD={}, GUARD={GUARD}, WEIGHT_BIAS={WEIGHT_BIAS}",
        field::COMPLEX_SEGMENTS, field::PAD
    );
    println!("CJK system font available: {}\n", has_cjk_font());

    // Precompute raster masks and perimeters for A2 and small A3 zooms.
    let mut a2_rasters: Vec<Vec<(Mask, f64)>> = Vec::new();
    for (_, text, base_style) in &samples {
        let mut row = Vec::new();
        for &ppem in &A2_PPEMS {
            let mut s = base_style.clone();
            s.size = ppem;
            let r = raster(text, &s, 1.0, FULL_CLIP).unwrap();
            let perim = outline_perimeter(text, &s, 1.0);
            row.push((r, perim));
        }
        a2_rasters.push(row);
    }
    let a3_025_r = raster(a3_text, &s16, 0.5, FULL_CLIP).unwrap();
    let a3_025_p = outline_perimeter(a3_text, &s16, 0.5);
    let a3_050_r = raster(a3_text, &s16, 1.0, FULL_CLIP).unwrap();
    let a3_050_p = outline_perimeter(a3_text, &s16, 1.0);

    // 1. WEIGHT_BIAS sweep (spec 12: 0 to 0.024 in steps of 0.004 over A2 matrix + A3 0.5x & 0.25x)
    println!("## 1. WEIGHT_BIAS sweep (spec 12)");
    println!("bias  | worst_ratio | worst_cell                               | ink_err% | lim% | max_lg% | max_sm% | a3_025% | pass");
    let mut best_bias = WEIGHT_BIAS;
    let mut best_ratio = f64::INFINITY;
    for step in 0..=6 {
        let bias = step as f32 * 0.004;
        let p = Params { weight_bias: bias, ..Params::DEFAULT };
        let mut worst_ratio = 0.0f64;
        let mut worst_cell = String::new();
        let mut worst_signed = 0.0f64;
        let mut worst_lim = 0.0f64;
        let mut max_lg = 0.0f64;
        let mut max_sm = 0.0f64;
        for (si, (name, text, base_style)) in samples.iter().enumerate() {
            for (pi, &ppem) in A2_PPEMS.iter().enumerate() {
                let mut s = base_style.clone();
                s.size = ppem;
                let (ref r, perim) = a2_rasters[si][pi];
                let f = render_with(text, &s, 1.0, FULL_CLIP, &p).unwrap();
                let m = compare_masks(r, &f, perim);
                let lim = if ppem >= 24.0 {
                    max_lg = max_lg.max(m.ink_rel_err);
                    A2_INK_LARGE
                } else {
                    max_sm = max_sm.max(m.ink_rel_err);
                    A2_INK_SMALL
                };
                let ratio = m.ink_rel_err / lim;
                if ratio > worst_ratio {
                    worst_ratio = ratio;
                    worst_cell = format!("{name} @ {ppem:.0}ppem");
                    worst_signed = (m.ink_ratio - 1.0) * 100.0;
                    worst_lim = lim * 100.0;
                }
            }
        }
        // Two small A3 zooms: 0.5x (16 ppem, lim 5%) and 0.25x (8 ppem, lim 10%).
        let f050 = render_with(a3_text, &s16, 1.0, FULL_CLIP, &p).unwrap();
        let m050 = compare_masks(&a3_050_r, &f050, a3_050_p);
        if m050.ink_rel_err / A2_INK_SMALL > worst_ratio {
            worst_ratio = m050.ink_rel_err / A2_INK_SMALL;
            worst_cell = "A3 0.5x (16ppem)".into();
            worst_signed = (m050.ink_ratio - 1.0) * 100.0;
            worst_lim = A2_INK_SMALL * 100.0;
        }
        let f025 = render_with(a3_text, &s16, 0.5, FULL_CLIP, &p).unwrap();
        let m025 = compare_masks(&a3_025_r, &f025, a3_025_p);
        if m025.ink_rel_err / A3_INK_TINY > worst_ratio {
            worst_ratio = m025.ink_rel_err / A3_INK_TINY;
            worst_cell = "A3 0.25x (8ppem)".into();
            worst_signed = (m025.ink_ratio - 1.0) * 100.0;
            worst_lim = A3_INK_TINY * 100.0;
        }
        if worst_ratio < best_ratio - 1e-9 {
            best_ratio = worst_ratio;
            best_bias = bias;
        }
        println!(
            "{bias:.3} |      {:6.3} | {:40} |  {:+6.2}% | {:3.0}% |  {:5.2}% |  {:5.2}% | {:+6.2}% | {}",
            worst_ratio,
            worst_cell,
            worst_signed,
            worst_lim,
            max_lg * 100.0,
            max_sm * 100.0,
            (m025.ink_ratio - 1.0) * 100.0,
            if worst_ratio <= 1.0 { "PASS" } else { "FAIL" }
        );
    }
    println!("Best WEIGHT_BIAS by spec 12 rule: {best_bias:.3} (worst_ratio={best_ratio:.3})\n");

    let chosen = Params { weight_bias: best_bias, ..Params::DEFAULT };

    // 2. Full A2 matrix at chosen WEIGHT_BIAS (and precompute outset masks for errC comparison too)
    println!("## 2. A2 matrix with chosen WEIGHT_BIAS={best_bias:.3}");
    let mut a2_outsets: Vec<Vec<Mask>> = Vec::new();
    let mut a2_mad_off: Vec<Vec<f64>> = Vec::new();
    let (mut worst_mad_lg, mut worst_mad_lg_cell) = (0.0f64, String::new());
    let (mut worst_ink_lg, mut worst_ink_lg_cell) = (0.0f64, String::new());
    let (mut worst_mad_sm, mut worst_mad_sm_cell) = (0.0f64, String::new());
    let (mut worst_ink_sm, mut worst_ink_sm_cell) = (0.0f64, String::new());
    let mut worst_mad_raster_lg = 0.0f64;
    let mut worst_mad_raster_sm = 0.0f64;

    for (si, (name, text, base_style)) in samples.iter().enumerate() {
        println!("\nSample: {name}");
        println!("ppem | ink_ratio | ink_err% | MAD_outset | MAD_raster | status");
        let mut o_row = Vec::new();
        let mut m_row = Vec::new();
        for (pi, &ppem) in A2_PPEMS.iter().enumerate() {
            let mut s = base_style.clone();
            s.size = ppem;
            let (ref r, perim) = a2_rasters[si][pi];
            let o = exact_outset(text, &s, 1.0, &chosen);
            let f = render_with(text, &s, 1.0, FULL_CLIP, &chosen).unwrap();
            let mr = compare_masks(r, &f, perim);
            let mo = compare_masks(&o, &f, perim);
            let (mad_lim, ink_lim) = if ppem >= 24.0 {
                if mo.mad > worst_mad_lg {
                    worst_mad_lg = mo.mad;
                    worst_mad_lg_cell = format!("{name} @ {ppem:.0}ppem");
                }
                if mr.ink_rel_err > worst_ink_lg {
                    worst_ink_lg = mr.ink_rel_err;
                    worst_ink_lg_cell = format!("{name} @ {ppem:.0}ppem ({:+.2}%)", (mr.ink_ratio - 1.0) * 100.0);
                }
                worst_mad_raster_lg = worst_mad_raster_lg.max(mr.mad);
                (A2_MAD_LARGE, A2_INK_LARGE)
            } else {
                if mo.mad > worst_mad_sm {
                    worst_mad_sm = mo.mad;
                    worst_mad_sm_cell = format!("{name} @ {ppem:.0}ppem");
                }
                if mr.ink_rel_err > worst_ink_sm {
                    worst_ink_sm = mr.ink_rel_err;
                    worst_ink_sm_cell = format!("{name} @ {ppem:.0}ppem ({:+.2}%)", (mr.ink_ratio - 1.0) * 100.0);
                }
                worst_mad_raster_sm = worst_mad_raster_sm.max(mr.mad);
                (A2_MAD_SMALL, A2_INK_SMALL)
            };
            let ok = if mo.mad <= mad_lim && mr.ink_rel_err <= ink_lim { "PASS" } else { "FAIL" };
            println!(
                "{ppem:4.0} |    {:6.4} |  {:+6.2}% |     {:6.4} |     {:6.4} | {ok}",
                mr.ink_ratio,
                (mr.ink_ratio - 1.0) * 100.0,
                mo.mad,
                mr.mad
            );
            o_row.push(o);
            m_row.push(mo.mad);
        }
        a2_outsets.push(o_row);
        a2_mad_off.push(m_row);
    }
    println!(
        "\nA2 worsts (WEIGHT_BIAS={best_bias:.3}):\n  ppem>=24: mad_outset={worst_mad_lg:.4} ({worst_mad_lg_cell}, lim <=0.015), ink_err={:.2}% ({worst_ink_lg_cell}, lim <=2%), mad_raster_max={worst_mad_raster_lg:.4}\n  12..24:   mad_outset={worst_mad_sm:.4} ({worst_mad_sm_cell}, lim <=0.03), ink_err={:.2}% ({worst_ink_sm_cell}, lim <=5%), mad_raster_max={worst_mad_raster_sm:.4}\n",
        worst_ink_lg * 100.0,
        worst_ink_sm * 100.0
    );

    // 3. Fake-bold sample detail (IBM Plex Mono 700)
    println!("## 3. Fake-bold sample detail (IBM Plex Mono 700)");
    println!("ppem |     w |     h | ink(h) |  grow0 | ink_ratio | ink_err% | MAD_outset | MAD_raster");
    let fb_idx = samples.iter().position(|(n, _, _)| n.contains("fake bold")).unwrap();
    let (_, fb_text, ref fb_style) = samples[fb_idx];
    for (pi, &ppem) in A2_PPEMS.iter().enumerate() {
        let mut s = fb_style.clone();
        s.size = ppem;
        let w = darken(ppem as f32);
        let h = w + 0.015 * ppem as f32;
        let ih = ink(h);
        let g0 = ih + chosen.weight_bias;
        let (ref r, perim) = a2_rasters[fb_idx][pi];
        let f = render_with(fb_text, &s, 1.0, FULL_CLIP, &chosen).unwrap();
        let mr = compare_masks(r, &f, perim);
        let mo = compare_masks(&a2_outsets[fb_idx][pi], &f, perim);
        println!(
            "{ppem:4.0} | {:5.3} | {:5.3} | {:6.4} | {:6.4} |    {:6.4} |  {:+6.2}% |     {:6.4} |     {:6.4}",
            w, h, ih, g0, mr.ink_ratio, (mr.ink_ratio - 1.0) * 100.0, mo.mad, mr.mad
        );
    }

    // 4. Reference self-check (outset n=1 vs raster at 16 and 32 ppem)
    println!("\n## 4. Reference self-check (outset n=1 vs raster)");
    let mut self_max_diff = 0u8;
    let mut self_rects_ok = 0usize;
    let mut self_total = 0usize;
    for (_, text, base_style) in &samples {
        for &ppem in &[16.0f64, 32.0] {
            let mut s = base_style.clone();
            s.size = ppem;
            let r = raster(text, &s, 1.0, FULL_CLIP).unwrap();
            let w = darken(ppem as f32);
            let o = outset(text, &s, 1.0, FULL_CLIP, [w, w + 0.015 * ppem as f32], 1).unwrap();
            self_total += 1;
            if (o.left, o.top, o.width, o.height, o.complete) == (r.left, r.top, r.width, r.height, r.complete) {
                self_rects_ok += 1;
            }
            let d = o.alpha.iter().zip(&r.alpha).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
            self_max_diff = self_max_diff.max(d);
        }
    }
    println!("Rect matches: {self_rects_ok}/{self_total}, max pixel level diff: {self_max_diff} (limit <= 1)\n");

    // 5. A3 zooms at chosen WEIGHT_BIAS + 3200%
    println!("## 5. A3 zooms (16px @ dpr 2) with WEIGHT_BIAS={best_bias:.3}");
    println!("zoom   |  ppem | MAD_outset | MAD_raster | ink_ratio | ink_err% | edge_disp | stem_10_90");
    for &zoom in &[0.25f64, 0.5, 1.0, 2.0, 4.0, 8.0] {
        let scale = zoom * 2.0;
        let r = raster(a3_text, &s16, scale, FULL_CLIP).unwrap();
        let f = render_with(a3_text, &s16, scale, FULL_CLIP, &chosen).unwrap();
        let perim = outline_perimeter(a3_text, &s16, scale);
        let mr = compare_masks(&r, &f, perim);
        let mad_o = if (zoom - 0.5).abs() < 1e-6 {
            let o = exact_outset(a3_text, &s16, scale, &chosen);
            compare_masks(&o, &f, perim).mad
        } else {
            0.0
        };
        let stem_w = if zoom >= 1.0 {
            // Measure stem 10-90 width with chosen params
            let face_os = face(&style("Open Sans", 16.0 * scale, 400, false));
            let gid = face_os.font.charmap().map_unicode('I').unwrap().to_u32();
            let Made::Cell(cell) = generate_with(&face_os, gid, &chosen) else { panic!() };
            let ppem = (16.0 * scale) as f32;
            let tpp = cell.em / ppem;
            let jac = [tpp, 0.0, 0.0, tpp];
            let v = cell.height as f32 * 0.5;
            let step_px = 0.02f32;
            let n = ((cell.width as f32 / tpp) / step_px).ceil() as usize;
            let scan: Vec<f64> = (0..=n)
                .map(|i| f64::from(field::coverage_with(&cell, [(i as f32 * step_px) * tpp, v], jac, false, &chosen)))
                .collect();
            let (mut x_lo, mut x_hi) = (None, None);
            for i in 0..scan.len().saturating_sub(1) {
                let (a, b) = (scan[i], scan[i + 1]);
                if x_lo.is_none() && a <= 0.10 && b >= 0.10 && b > a {
                    x_lo = Some((i as f64 + (0.10 - a) / (b - a)) * f64::from(step_px));
                }
                if x_hi.is_none() && a <= 0.90 && b >= 0.90 && b > a {
                    x_hi = Some((i as f64 + (0.90 - a) / (b - a)) * f64::from(step_px));
                    break;
                }
            }
            let rising = (x_hi.unwrap() - x_lo.unwrap()).abs();
            let (mut x_hi2, mut x_lo2) = (None, None);
            for i in 0..scan.len().saturating_sub(1) {
                let (a, b) = (scan[i], scan[i + 1]);
                if x_hi2.is_none() && a >= 0.90 && b <= 0.90 && a > b {
                    x_hi2 = Some((i as f64 + (0.90 - a) / (b - a)) * f64::from(step_px));
                }
                if x_hi2.is_some() && x_lo2.is_none() && a >= 0.10 && b <= 0.10 && a > b {
                    x_lo2 = Some((i as f64 + (0.10 - a) / (b - a)) * f64::from(step_px));
                    break;
                }
            }
            let falling = (x_lo2.unwrap() - x_hi2.unwrap()).abs();
            rising.max(falling)
        } else {
            0.0
        };
        println!(
            "{zoom:6.2} | {:5.0} |     {:6.4} |     {:6.4} |    {:6.4} |  {:+6.2}% |    {:6.3} | {:6.3}",
            16.0 * scale,
            mad_o,
            mr.mad,
            mr.ink_ratio,
            (mr.ink_ratio - 1.0) * 100.0,
            mr.edge_disp,
            stem_w
        );
    }

    // 6. correct_error_msdf ON vs OFF in the right order (correct_sign_msdf BEFORE correct_error_msdf)
    println!("\n## 6. correct_error_msdf ON vs OFF (right order: sign before error)");
    let p_ec_on = Params { error_correction: true, ..chosen };
    let p_ec_off = Params { error_correction: false, ..chosen };

    // 6a. A2 shape MAD difference (MAD_off - MAD_on; positive means errC=on improved MAD)
    let mut max_improve = f64::NEG_INFINITY;
    let mut max_improve_cell = String::new();
    let mut max_regress = f64::NEG_INFINITY;
    let mut max_regress_cell = String::new();
    let (mut ec_on_mad_lg, mut ec_on_mad_sm) = (0.0f64, 0.0f64);
    for (si, (name, text, base_style)) in samples.iter().enumerate() {
        for (pi, &ppem) in A2_PPEMS.iter().enumerate() {
            let mut s = base_style.clone();
            s.size = ppem;
            let f_on = render_with(text, &s, 1.0, FULL_CLIP, &p_ec_on).unwrap();
            let mo_on = compare_masks(&a2_outsets[si][pi], &f_on, a2_rasters[si][pi].1);
            let mad_off = a2_mad_off[si][pi];
            let improve = mad_off - mo_on.mad;
            if improve > max_improve {
                max_improve = improve;
                max_improve_cell = format!("{name} @ {ppem:.0}ppem (off={mad_off:.4} -> on={:.4})", mo_on.mad);
            }
            if -improve > max_regress {
                max_regress = -improve;
                max_regress_cell = format!("{name} @ {ppem:.0}ppem (off={mad_off:.4} -> on={:.4})", mo_on.mad);
            }
            if ppem >= 24.0 {
                ec_on_mad_lg = ec_on_mad_lg.max(mo_on.mad);
            } else {
                ec_on_mad_sm = ec_on_mad_sm.max(mo_on.mad);
            }
        }
    }
    println!(
        "A2 shape MAD (errC=on vs off): max improvement = {:+.4} at {max_improve_cell} (spec 12 threshold >= 0.0005); max regression = {:+.4} at {max_regress_cell}",
        max_improve, max_regress
    );
    println!(
        "A2 worst MAD: errC=off lg={worst_mad_lg:.4} sm={worst_mad_sm:.4} | errC=on lg={ec_on_mad_lg:.4} sm={ec_on_mad_sm:.4}"
    );

    // 6b. Overlapping contours seam check on .SF NS (research doc section 6)
    let var_candidates = [
        "SF Pro", "SF Pro Text", ".SF NS", "New York", "Noto Sans", "Avenir Next", "Skia",
    ];
    let mut found_var = None;
    for fam in var_candidates {
        let f = face(&style(fam, 64.0, 700, false));
        if !f.font.axes().is_empty() {
            found_var = Some(fam);
            break;
        }
    }
    if let Some(fam) = found_var {
        let txt = "H A N M W X + 4 # &";
        for &wt in &[400u16, 700] {
            let st = style(fam, 128.0, wt, false);
            let r = raster(txt, &st, 1.0, FULL_CLIP).unwrap();
            let perim = outline_perimeter(txt, &st, 1.0);
            let count_seams = |fm: &Mask| -> usize {
                let mut n = 0;
                for y in 0..r.height as i32 {
                    for x in 0..r.width as i32 {
                        let rv = r.alpha[(y as u32 * r.width + x as u32) as usize];
                        if rv == 255 {
                            let gx = r.left + x;
                            let gy = r.top + y;
                            let fv = if gx >= fm.left
                                && gy >= fm.top
                                && gx < fm.left + fm.width as i32
                                && gy < fm.top + fm.height as i32
                            {
                                fm.alpha[((gy - fm.top) as u32 * fm.width + (gx - fm.left) as u32) as usize]
                            } else {
                                0
                            };
                            if fv < 200 {
                                n += 1;
                            }
                        }
                    }
                }
                n
            };
            for (label, base_p) in [("errC=off", p_ec_off), ("errC=on ", p_ec_on)] {
                let p0 = Params { guard: 0.0, ..base_p };
                let pg = Params { guard: GUARD, ..base_p };
                let f0 = render_with(txt, &st, 1.0, FULL_CLIP, &p0).unwrap();
                let fg = render_with(txt, &st, 1.0, FULL_CLIP, &pg).unwrap();
                let m0 = compare_masks(&r, &f0, perim);
                let mg = compare_masks(&r, &fg, perim);
                println!(
                    "Variable font '{fam}' w={wt} @ 128ppem [{label}]: guard=0.0 seams={} disp={:.3} mad={:.4} | guard={GUARD:.3} seams={} disp={:.3} mad={:.4}",
                    count_seams(&f0), m0.edge_disp, m0.mad, count_seams(&fg), mg.edge_disp, mg.mad
                );
            }
        }
    } else {
        println!("Variable font: none found among candidates");
    }

    // 7. Per-glyph timing & plain count (with fixed errC=on passing error_correction: true!)
    println!("\n## 7. Per-glyph timing (run with --release!) and plain-SDF count");
    let os_reg = face(&style("Open Sans", 16.0, 400, false));
    let mut latin_chars: Vec<char> = Vec::new();
    for cp in 0x0021u32..=0x007E {
        if let Some(ch) = char::from_u32(cp) {
            latin_chars.push(ch);
        }
    }
    for cp in 0x00A1u32..=0x00FF {
        if let Some(ch) = char::from_u32(cp) {
            latin_chars.push(ch);
        }
    }
    for cp in [0x0110u32, 0x0111, 0x0102, 0x0103, 0x01A0, 0x01A1, 0x01AF, 0x01B0]
        .into_iter()
        .chain(0x1EA0u32..=0x1EF9)
    {
        if let Some(ch) = char::from_u32(cp) {
            latin_chars.push(ch);
        }
    }
    let mut seen_gids = std::collections::HashSet::new();
    let mut latin_gids = Vec::new();
    for ch in latin_chars {
        if let Some(gid) = os_reg.font.charmap().map_unicode(ch) {
            if seen_gids.insert(gid.to_u32()) {
                latin_gids.push(gid.to_u32());
            }
        }
    }

    let bench_params = |label: &str, f: &ref_text::Face, gids: &[u32], p: &Params| {
        let mut totals_ms = Vec::new();
        let mut fdsm_ms = Vec::new();
        let mut segs = Vec::new();
        let mut plain_count = 0usize;
        let mut non_empty = 0usize;
        let mut over_complex = 0usize;
        for &gid in gids {
            let sc = glyph_segment_count(f, gid);
            let (made, tot, fd) = generate_timed(f, gid, p);
            if let Made::Cell(cell) = made {
                non_empty += 1;
                if cell.plain {
                    plain_count += 1;
                }
                if sc > p.complex_segments {
                    over_complex += 1;
                }
                totals_ms.push(tot * 1000.0);
                fdsm_ms.push(fd * 1000.0);
                segs.push(sc);
            }
        }
        totals_ms.sort_by(f64::total_cmp);
        segs.sort_unstable();
        let sum_tot: f64 = totals_ms.iter().sum();
        let sum_fdsm: f64 = fdsm_ms.iter().sum();
        let pct = |v: &[f64], q: f64| -> f64 {
            if v.is_empty() { 0.0 } else { v[((v.len() - 1) as f64 * q).round() as usize] }
        };
        let spct = |v: &[usize], q: f64| -> usize {
            if v.is_empty() { 0 } else { v[((v.len() - 1) as f64 * q).round() as usize] }
        };
        println!(
            "{label}: n={non_empty}, plain={plain_count}, over_complex(>{})={over_complex} | total ms: p50={:.3}, p95={:.3}, max={:.3} | fdsm share={:.1}% | segs: p50={}, p90={}, max={}",
            p.complex_segments,
            pct(&totals_ms, 0.50),
            pct(&totals_ms, 0.95),
            pct(&totals_ms, 1.00),
            if sum_tot > 0.0 { sum_fdsm / sum_tot * 100.0 } else { 0.0 },
            spct(&segs, 0.50),
            spct(&segs, 0.90),
            spct(&segs, 1.00),
        );
    };

    bench_params("Open Sans Regular (EM=40, errC=on) ", &os_reg, &latin_gids, &p_ec_on);
    bench_params("Open Sans Regular (EM=40, errC=off)", &os_reg, &latin_gids, &p_ec_off);

    if let Some(cjk_face) = covering('漢', &style("Open Sans", 16.0, 400, false)) {
        let mut cjk_gids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for cp in 0x4E00u32..=0x9FFF {
            if let Some(ch) = char::from_u32(cp) {
                if let Some(gid) = cjk_face.font.charmap().map_unicode(ch) {
                    if seen.insert(gid.to_u32()) {
                        cjk_gids.push(gid.to_u32());
                        if cjk_gids.len() >= 200 {
                            break;
                        }
                    }
                }
            }
        }
        bench_params("CJK 200 Han (EM=40/64, errC=on)    ", &cjk_face, &cjk_gids, &p_ec_on);
        bench_params("CJK 200 Han (EM=40/64, errC=off)   ", &cjk_face, &cjk_gids, &p_ec_off);
    } else {
        println!("CJK system font: skipped (none installed)");
    }
}

fn find_diff_clusters(a: &Mask, b: &Mask, thresh: u8) -> Vec<Vec<(i32, i32, u8, u8)>> {
    let u_left = a.left.min(b.left);
    let u_top = a.top.min(b.top);
    let u_right = (a.left + a.width as i32).max(b.left + b.width as i32);
    let u_bottom = (a.top + a.height as i32).max(b.top + b.height as i32);
    let w = (u_right - u_left).max(0) as usize;
    let h = (u_bottom - u_top).max(0) as usize;
    let get = |m: &Mask, x: i32, y: i32| -> u8 {
        if x < m.left || y < m.top || x >= m.left + m.width as i32 || y >= m.top + m.height as i32 {
            0
        } else {
            m.alpha[((y - m.top) as u32 * m.width + (x - m.left) as u32) as usize]
        }
    };
    let mut bad = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let gx = u_left + x as i32;
            let gy = u_top + y as i32;
            if get(a, gx, gy).abs_diff(get(b, gx, gy)) > thresh {
                bad[y * w + x] = true;
            }
        }
    }
    let mut vis = vec![false; w * h];
    let mut clusters = Vec::new();
    for y in 0..h {
        for x in 0..w {
            if !bad[y * w + x] || vis[y * w + x] {
                continue;
            }
            let mut stack = vec![(x, y)];
            vis[y * w + x] = true;
            let mut cl = Vec::new();
            while let Some((cx, cy)) = stack.pop() {
                let gx = u_left + cx as i32;
                let gy = u_top + cy as i32;
                cl.push((gx, gy, get(a, gx, gy), get(b, gx, gy)));
                for (dx, dy) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
                    let nx = cx as isize + dx;
                    let ny = cy as isize + dy;
                    if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                        let ni = ny as usize * w + nx as usize;
                        if bad[ni] && !vis[ni] {
                            vis[ni] = true;
                            stack.push((nx as usize, ny as usize));
                        }
                    }
                }
            }
            if cl.len() >= 3 {
                clusters.push(cl);
            }
        }
    }
    clusters.sort_by_key(|c| std::cmp::Reverse(c.len()));
    clusters
}

/// Regression test for T4 corner artifacts: A, N, G, D of Open Sans Bold at 40–120 px must have
/// no 8-connected cluster of 3+ pixels differing from `field::outset` by more than 64/255.
#[test]
fn open_sans_bold_corners_match_exact_outset() {
    init_fonts();
    let mut failures = Vec::new();
    for glyph in ["A", "N", "G", "D"] {
        for &ppem in &[40.0f64, 60.0, 80.0, 100.0, 120.0] {
            let s = style("Open Sans", ppem, 700, false);
            let expected = exact_outset(glyph, &s, 1.0, &Params::DEFAULT);
            let actual = render(glyph, &s, 1.0, FULL_CLIP).expect("field mask");
            let clusters = find_diff_clusters(&expected, &actual, 64);
            if !clusters.is_empty() {
                let sizes: Vec<usize> = clusters.iter().map(Vec::len).collect();
                let sample = clusters[0][0];
                let max_diff = clusters[0].iter().map(|p| p.2.abs_diff(p.3)).max().unwrap_or(0);
                failures.push(format!(
                    "'{glyph}' @ {ppem:.0}px: {} cluster(s) sizes={sizes:?}, e.g. ({},{}) outset={} field={} max_diff={max_diff}",
                    clusters.len(), sample.0, sample.1, sample.2, sample.3
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "Open Sans Bold corner clusters (>64/255, 3+ adjacent px):\n{}",
        failures.join("\n")
    );
}
