//! PureRef clipboard binary (`pureref/binary` / `com.trolltech.anymime.pureref--binary`) parser.
//!
//! PureRef writes a big-endian Qt `QDataStream` containing:
//! 1. Header: `QString` scene ID (32-char hex), `u32` item count, `4 × f64` world bounding rect
//!    `[x, y, width, height]`.
//! 2. `item_count` records, each starting with `u64` byte offset to the end of the record and a
//!    `QString` item kind (`"GraphicsImageItem"`, etc.).
//!
//! Reuses `crate::geom`'s QDataStream readers and affine/placement math (`Aff`, `Placement`).
//! Tolerant and strictly bounded: never panics on truncated, oversized, or garbage payloads.

use crate::geom::{Aff, Placement, f64_at, qstring, slice, u32_at, u64_at};
use anyhow::{Result, bail, ensure};

/// Maximum number of items accepted from one PureRef clipboard payload.
pub const MAX_CLIPBOARD_ITEMS: usize = 2_048;
/// Maximum byte length of a single `QString` in a PureRef clipboard payload.
pub const MAX_CLIPBOARD_STRING_BYTES: usize = 65_536;
/// Maximum number of crop path vertices per image item.
pub const MAX_CLIPBOARD_CROP_POINTS: usize = 4_096;
/// Maximum total payload size accepted (16 MiB).
pub const MAX_CLIPBOARD_BYTES: usize = 16 * 1024 * 1024;

const IMAGE_ITEM: &str = "GraphicsImageItem";

/// Group metadata decoded from a PureRef clipboard payload, when present.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipboardGroup {
    pub id: u32,
    pub name: String,
    pub parent_id: Option<u32>,
}

/// One image item parsed from a PureRef clipboard binary payload.
///
/// Geometry follows the same MiRef/`PurImage` convention:
/// * `(x, y)` is the world top-left of the unrotated, cropped box in PureRef world units.
/// * `(width, height)` is the unrotated, cropped box size (`source_w * crop_w * |scale_x|`, etc.).
/// * `rotation` is clockwise degrees about the box centre (y down).
/// * Negative `scale_x` / `scale_y` indicates a horizontal / vertical mirror before rotation.
/// * `crop` is normalized `[x0, y0, w, h]` in `0..=1`, or `None` when uncropped.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipboardImage {
    pub id: u32,
    /// Original URL or local file path recorded by PureRef (empty if unknown). Only an `http(s)`
    /// URL is ever used; a file path is ignored because the payload cannot prove PureRef wrote it.
    pub source: String,
    /// Display name / hash recorded by PureRef.
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation: f64,
    pub crop: Option<[f32; 4]>,
    /// Raw crop polygon points in item-local coordinates.
    pub crop_points: Vec<(f64, f64)>,
    /// Source pixel width recorded by PureRef (`0` if unavailable).
    pub source_width: u32,
    /// Source pixel height recorded by PureRef (`0` if unavailable).
    pub source_height: u32,
    pub opacity: f64,
    pub z: f64,
    /// Source-pixels → PureRef-world affine transform.
    pub pix_to_world: Aff,
    /// Axis-aligned bounding box in PureRef world space `[min_x, min_y, max_x, max_y]`.
    pub world_bounds: [f64; 4],
    /// PureRef parent group id from the record tail (`None` for top-level items).
    pub group_id: Option<u32>,
    /// Non-rectangular crop outline normalized inside `crop` (source pixel orientation), for
    /// MiRef's lasso crop; `None` when the crop polygon is its bounding rectangle.
    pub crop_mask: Option<Vec<[f64; 2]>>,
    /// `false` when MiRef cannot reproduce the item exactly (a skewed or projective transform);
    /// such items take the composite fallback instead of a distorted placement.
    pub exact: bool,
}

/// Complete scene parsed from a PureRef clipboard binary payload.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipboardScene {
    pub scene_id: String,
    /// World bounding box `[x, y, width, height]` of the copied selection.
    pub bounds: [f64; 4],
    pub items: Vec<ClipboardImage>,
    pub groups: Vec<ClipboardGroup>,
    /// Image records whose boundaries were intact but whose body could not be decoded. They have no
    /// geometry, so they cannot be recovered from the composite; callers count them as failures.
    pub skipped_images: usize,
    /// Records with pixels in the composite but no decoded bounds (undecodable images, notes and
    /// other kinds MiRef does not read). While any exist no region of the composite is known to
    /// show only one item, so a failed item is never recovered from a composite crop.
    pub unknown_regions: usize,
}

fn qstring_bounded(d: &[u8], p: usize) -> Result<(String, usize)> {
    let n = u32_at(d, p)?;
    if n != u32::MAX {
        ensure!(
            (n as usize) <= MAX_CLIPBOARD_STRING_BYTES,
            "QString length {n} exceeds limit at {p}"
        );
    }
    qstring(d, p)
}

/// Read a `QTransform`; the flag is `false` when it is projective (not representable as `Aff`).
fn read_qtransform(d: &[u8], p: usize) -> Result<(bool, Aff, usize)> {
    // Qt QTransform QDataStream layout: 9 × f64 = m11, m12, m13, m21, m22, m23, dx, dy, m33.
    let m11 = f64_at(d, p)?;
    let m12 = f64_at(d, p + 8)?;
    let m13 = f64_at(d, p + 16)?;
    let m21 = f64_at(d, p + 24)?;
    let m22 = f64_at(d, p + 32)?;
    let m23 = f64_at(d, p + 40)?;
    let dx = f64_at(d, p + 48)?;
    let dy = f64_at(d, p + 56)?;
    let m33 = f64_at(d, p + 64)?;
    for v in [m11, m12, m13, m21, m22, m23, dx, dy, m33] {
        ensure!(v.is_finite(), "non-finite transform component at {p}");
    }
    // Perspective (m13, m23) or a projective scale (m33 != 1) has no affine equivalent.
    let affine = m13.abs() <= 1e-12 && m23.abs() <= 1e-12 && (m33 - 1.0).abs() <= 1e-12;
    Ok((
        affine,
        Aff {
            a: m11,
            b: m12,
            c: m21,
            d: m22,
            tx: dx,
            ty: dy,
        },
        p + 72,
    ))
}

fn looks_like_scene_header(d: &[u8]) -> bool {
    if d.len() < 40 {
        return false;
    }
    let Ok(str_len) = u32_at(d, 0) else {
        return false;
    };
    let after_str = if str_len == u32::MAX {
        4usize
    } else {
        let n = str_len as usize;
        if n > MAX_CLIPBOARD_STRING_BYTES || !n.is_multiple_of(2) {
            return false;
        }
        let Some(end) = 4usize.checked_add(n) else {
            return false;
        };
        if end + 36 > d.len() {
            return false;
        }
        end
    };
    if after_str + 36 > d.len() {
        return false;
    }
    let Ok(count) = u32_at(d, after_str) else {
        return false;
    };
    if count == 0 || (count as usize) > MAX_CLIPBOARD_ITEMS {
        return false;
    }
    let first_item = after_str + 36;
    let Ok(end_off) = u64_at(d, first_item) else {
        return false;
    };
    let end_off = end_off as usize;
    end_off > first_item + 12 && end_off <= d.len()
}

/// Strip an optional 4-byte length prefix (BE or LE) if the raw buffer does not start with the
/// PureRef clipboard header directly.
fn strip_optional_length_prefix(data: &[u8]) -> &[u8] {
    if looks_like_scene_header(data) || data.len() < 44 {
        return data;
    }
    let rest = &data[4..];
    let len_be = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let len_le = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let plausible_prefix = (len_be > 0 && len_be <= rest.len()) || (len_le > 0 && len_le <= rest.len());
    if plausible_prefix && looks_like_scene_header(rest) {
        return rest;
    }
    data
}

/// Parse a PureRef clipboard binary payload (`pureref/binary` / `com.trolltech.anymime.pureref--binary`).
///
/// Tolerates trailing padding bytes (e.g. Windows `GlobalSize` alignment) and optional 4-byte
/// length prefixes. Returns an error on malformed, truncated, empty, or out-of-bounds input.
pub fn parse_clipboard(raw: &[u8]) -> Result<ClipboardScene> {
    ensure!(!raw.is_empty(), "empty PureRef clipboard payload");
    ensure!(
        raw.len() <= MAX_CLIPBOARD_BYTES,
        "PureRef clipboard payload exceeds {MAX_CLIPBOARD_BYTES} bytes"
    );

    let d = strip_optional_length_prefix(raw);
    let (scene_id, mut p) = qstring_bounded(d, 0)?;
    let count = u32_at(d, p)? as usize;
    p += 4;
    ensure!(count > 0, "PureRef clipboard contains no items");
    ensure!(
        count <= MAX_CLIPBOARD_ITEMS,
        "PureRef clipboard item count {count} exceeds cap {MAX_CLIPBOARD_ITEMS}"
    );

    let mut bounds = [
        f64_at(d, p)?,
        f64_at(d, p + 8)?,
        f64_at(d, p + 16)?,
        f64_at(d, p + 24)?,
    ];
    p += 32;

    let mut items = Vec::with_capacity(count.min(256));
    let mut skipped_images = 0usize;
    let mut unknown_regions = 0usize;
    let mut groups: Vec<ClipboardGroup> = Vec::new();

    for idx in 0..count {
        let end_off_u64 = u64_at(d, p)?;
        let end_off = usize::try_from(end_off_u64)
            .map_err(|_| anyhow::anyhow!("item {idx} end offset overflows usize"))?;
        ensure!(
            end_off > p + 8 && end_off <= d.len(),
            "item {idx} has invalid end offset {end_off} (at {p}, len {})",
            d.len()
        );

        let record = &d[..end_off];
        let (kind, q) = qstring_bounded(record, p + 8)?;
        if kind == IMAGE_ITEM {
            match parse_image_item(record, q, end_off, idx) {
                Ok(item) => items.push(item),
                Err(_) => {
                    skipped_images += 1;
                    unknown_regions += 1;
                }
            }
        } else if kind.contains("Group") {
            // Groups draw nothing of their own; one that cannot be decoded only loses its name.
            if let Ok(group) = parse_group_item(record, q, end_off)
                && !groups.iter().any(|g| g.id == group.id)
            {
                groups.push(group);
            }
        } else {
            // A note or another kind MiRef does not read still shows in the composite.
            unknown_regions += 1;
        }
        p = end_off;
    }

    ensure!(!items.is_empty(), "PureRef clipboard contained no readable image items");

    // Recompute bounds from parsed items if the header rect was non-finite or degenerate.
    if !bounds.iter().all(|v| v.is_finite()) || bounds[2] <= 0.0 || bounds[3] <= 0.0 {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for it in &items {
            min_x = min_x.min(it.world_bounds[0]);
            min_y = min_y.min(it.world_bounds[1]);
            max_x = max_x.max(it.world_bounds[2]);
            max_y = max_y.max(it.world_bounds[3]);
        }
        bounds = [min_x, min_y, (max_x - min_x).max(1.0), (max_y - min_y).max(1.0)];
    }

    // A parent named by an item or a group but not copied itself becomes an unnamed top-level group.
    let referenced: Vec<u32> = items
        .iter()
        .filter_map(|it| it.group_id)
        .chain(groups.iter().filter_map(|g| g.parent_id))
        .collect();
    for gid in referenced {
        if !groups.iter().any(|g| g.id == gid) {
            groups.push(ClipboardGroup { id: gid, name: String::new(), parent_id: None });
        }
    }
    // Break parent cycles (a malformed payload) so the hierarchy is always a forest.
    for i in 0..groups.len() {
        let mut seen = vec![groups[i].id];
        let mut cur = groups[i].parent_id;
        while let Some(pid) = cur {
            if seen.contains(&pid) {
                groups[i].parent_id = None;
                break;
            }
            seen.push(pid);
            cur = groups.iter().find(|g| g.id == pid).and_then(|g| g.parent_id);
        }
    }

    Ok(ClipboardScene {
        scene_id,
        bounds,
        items,
        groups,
        skipped_images,
        unknown_regions,
    })
}

/// Decode a group record. Layout (PureRef 2.x, modelled on the image record): `QString` name,
/// `f64` opacity, `QTransform`, `u32` id, `f64` z, then a tail whose last 4 bytes are the parent
/// group id as a big-endian `i32` (`-1` at the top level).
fn parse_group_item(d: &[u8], start: usize, end: usize) -> Result<ClipboardGroup> {
    let (name, mut q) = qstring_bounded(d, start)?;
    q += 8;
    let (_, _, q1) = read_qtransform(d, q)?;
    q = q1;
    let id = u32_at(d, q)?;
    ensure!(f64_at(d, q + 4)?.is_finite(), "non-finite group z");
    q += 12;
    ensure!(end >= q + 4, "group record has no parent id");
    let parent = u32_at(d, end - 4)? as i32;
    let parent_id = (parent >= 0 && parent as u32 != id).then_some(parent as u32);
    Ok(ClipboardGroup { id, name: name.trim().to_owned(), parent_id })
}

fn parse_image_item(d: &[u8], start: usize, end: usize, idx: usize) -> Result<ClipboardImage> {
    let mut q = start;
    let (source, q1) = qstring_bounded(d, q)?;
    q = q1;
    let (mut name, q2) = qstring_bounded(d, q)?;
    q = q2;

    let raw_opacity = f64_at(d, q)?;
    q += 8;
    // Both endpoints are valid: 0.0 is a deliberately invisible item.
    let opacity = if raw_opacity.is_finite() && (0.0..=1.0).contains(&raw_opacity) {
        raw_opacity
    } else {
        1.0
    };

    let (item_affine, item_aff, q3) = read_qtransform(d, q)?;
    q = q3;

    let id = u32_at(d, q)?;
    let z = f64_at(d, q + 4)?;
    ensure!(z.is_finite(), "non-finite z for item {idx}");
    q += 12;

    let (image_affine, image_aff, q4) = read_qtransform(d, q)?;
    q = q4;

    let n_pts = u32_at(d, q)? as usize;
    q += 4;
    ensure!(
        n_pts <= MAX_CLIPBOARD_CROP_POINTS,
        "crop point count {n_pts} exceeds cap"
    );
    let pts_bytes = n_pts
        .checked_mul(20)
        .ok_or_else(|| anyhow::anyhow!("crop points overflow"))?;
    let _ = slice(d, q, pts_bytes)?;
    let mut crop_points = Vec::with_capacity(n_pts.min(64));
    for _ in 0..n_pts {
        let px = f64_at(d, q + 4)?;
        let py = f64_at(d, q + 12)?;
        ensure!(px.is_finite() && py.is_finite(), "non-finite crop point");
        crop_points.push((px, py));
        q += 20;
    }

    // PureRef 2.x tail after crop points:
    //   +0..+8  : f64 (0.0) / QPainterPath cStart+fillRule
    //   +8..+12 : u32 (1)
    //   +12     : u8  (1)
    //   +13..+17: u32 source pixel width
    //   +17..+21: u32 source pixel height
    let mut source_width = 0u32;
    let mut source_height = 0u32;
    // PureRef 2.x tail (78 bytes in captured payloads) ends with the item's parent group id as a
    // big-endian i32, `-1` for top-level items.
    let mut group_id = None;
    if end >= q + 78 {
        let parent = u32_at(d, end - 4)? as i32;
        if parent >= 0 {
            group_id = Some(parent as u32);
        }
    }
    if q + 21 <= end {
        let tw = u32_at(d, q + 13)?;
        let th = u32_at(d, q + 17)?;
        if tw > 0 && th > 0 && tw <= 65_536 && th <= 65_536 {
            source_width = tw;
            source_height = th;
        }
    }

    // Fallback when tail didn't carry explicit source dimensions (e.g. PureRef 1.x clipboard):
    // PureRef centres images with image_transform = translate(-w/2, -h/2).
    let (w, h) = if source_width > 0 && source_height > 0 {
        (f64::from(source_width), f64::from(source_height))
    } else if image_aff.tx < -0.5 && image_aff.ty < -0.5 {
        ((-2.0 * image_aff.tx).round(), (-2.0 * image_aff.ty).round())
    } else if !crop_points.is_empty() {
        let min_x = crop_points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = crop_points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = crop_points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = crop_points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        ((max_x - min_x).max(1.0), (max_y - min_y).max(1.0))
    } else {
        bail!("cannot determine image dimensions for item {idx}");
    };
    ensure!(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite(), "invalid image dims");

    // Compose source-pixels -> item-local -> PureRef world.
    let pix_to_world = image_aff.then(&item_aff);
    let mut crop_pix = [0.0, 0.0, w, h];
    let mut crop_mask = None;
    if crop_points.len() >= 3 {
        let inv = image_aff
            .inverse()
            .unwrap_or_else(|| Aff::translate(w / 2.0, h / 2.0));
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for &(lx, ly) in &crop_points {
            let (u, v) = inv.apply(lx, ly);
            x0 = x0.min(u);
            y0 = y0.min(v);
            x1 = x1.max(u);
            y1 = y1.max(v);
        }
        let cx0 = x0.clamp(0.0, w);
        let cy0 = y0.clamp(0.0, h);
        let cx1 = x1.clamp(0.0, w);
        let cy1 = y1.clamp(0.0, h);
        if cx1 - cx0 >= 0.5 && cy1 - cy0 >= 0.5 {
            crop_pix = [cx0, cy0, cx1, cy1];
        }
        if !polygon_fills_rect(&crop_points, [x0, y0, x1, y1], &inv) {
            let [mx0, my0, mx1, my1] = crop_pix;
            let mut mask: Vec<[f64; 2]> = crop_points
                .iter()
                .map(|&(lx, ly)| {
                    let (u, v) = inv.apply(lx, ly);
                    [((u - mx0) / (mx1 - mx0)).clamp(0.0, 1.0), ((v - my0) / (my1 - my0)).clamp(0.0, 1.0)]
                })
                .collect();
            if mask.len() > 3 && mask.first() == mask.last() {
                mask.pop();
            }
            crop_mask = Some(mask);
        }
    }

    let placed = Placement {
        pix: pix_to_world,
        crop: crop_pix,
        w,
        h,
    }
    .to_placed();
    ensure!(
        placed.x.is_finite()
            && placed.y.is_finite()
            && placed.sx.is_finite()
            && placed.sy.is_finite()
            && placed.rot.is_finite(),
        "non-finite placement for item {idx}"
    );
    let exact = item_affine && image_affine && !placed.skew;

    let crop_w = crop_pix[2] - crop_pix[0];
    let crop_h = crop_pix[3] - crop_pix[1];
    let width = (crop_w * placed.sx.abs()).max(1.0);
    let height = (crop_h * placed.sy.abs()).max(1.0);

    // Compute exact axis-aligned world bounding box from the 4 cropped corners.
    let corners = [
        pix_to_world.apply(crop_pix[0], crop_pix[1]),
        pix_to_world.apply(crop_pix[2], crop_pix[1]),
        pix_to_world.apply(crop_pix[2], crop_pix[3]),
        pix_to_world.apply(crop_pix[0], crop_pix[3]),
    ];
    let world_bounds = [
        corners.iter().map(|c| c.0).fold(f64::INFINITY, f64::min),
        corners.iter().map(|c| c.1).fold(f64::INFINITY, f64::min),
        corners.iter().map(|c| c.0).fold(f64::NEG_INFINITY, f64::max),
        corners.iter().map(|c| c.1).fold(f64::NEG_INFINITY, f64::max),
    ];

    if name.trim().is_empty() {
        name = source
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("image-{id}"));
    }

    Ok(ClipboardImage {
        id,
        source,
        name,
        x: placed.x,
        y: placed.y,
        width,
        height,
        scale_x: placed.sx,
        scale_y: placed.sy,
        rotation: placed.rot,
        crop: placed.crop,
        crop_points,
        source_width,
        source_height,
        opacity,
        z,
        pix_to_world,
        world_bounds,
        group_id,
        crop_mask,
        exact,
    })
}

/// Whether a crop polygon (item-local points, mapped to pixels by `inv`) covers its bounding box
/// `[x0, y0, x1, y1]`, i.e. is the rectangle MiRef's crop can express. Uses the shoelace area.
fn polygon_fills_rect(points: &[(f64, f64)], bbox: [f64; 4], inv: &Aff) -> bool {
    let px: Vec<(f64, f64)> = points.iter().map(|&(x, y)| inv.apply(x, y)).collect();
    let mut twice_area = 0.0;
    for i in 0..px.len() {
        let (ax, ay) = px[i];
        let (bx, by) = px[(i + 1) % px.len()];
        twice_area += ax * by - bx * ay;
    }
    let poly = (twice_area / 2.0).abs();
    let rect = (bbox[2] - bbox[0]) * (bbox[3] - bbox[1]);
    rect > 0.0 && (rect - poly).abs() <= rect * 1e-6 + 0.5
}

/// Whether `source` looks like an `http://` or `https://` URL.
pub fn is_http_url(source: &str) -> bool {
    let trimmed = source.trim();
    trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || trimmed
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
}

/// Map an item's PureRef world bounding box `[min_x, min_y, max_x, max_y]` into pixel coordinates
/// `[x, y, width, height]` inside a composite image of dimensions `(comp_w, comp_h)`.
///
/// Returns `None` if the scene bounds are invalid, the composite's aspect ratio disagrees with
/// `scene_bounds` by more than 5%, the item reaches more than one pixel outside the composite (a
/// clipped region would be stretched to the full item size), or the rectangle is under `2×2` px.
pub fn composite_crop_rect(
    scene_bounds: [f64; 4],
    item_world_bounds: [f64; 4],
    comp_w: u32,
    comp_h: u32,
) -> Option<[u32; 4]> {
    let [bx, by, bw, bh] = scene_bounds;
    if comp_w < 2
        || comp_h < 2
        || !bw.is_finite()
        || !bh.is_finite()
        || bw <= 0.0
        || bh <= 0.0
        || !item_world_bounds.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let sx = f64::from(comp_w) / bw;
    let sy = f64::from(comp_h) / bh;
    if (sx - sy).abs() / sx.max(sy) > 0.05 {
        return None;
    }
    let (fw, fh) = (f64::from(comp_w), f64::from(comp_h));
    let fx0 = ((item_world_bounds[0] - bx) * sx).round();
    let fy0 = ((item_world_bounds[1] - by) * sy).round();
    let fx1 = ((item_world_bounds[2] - bx) * sx).round();
    let fy1 = ((item_world_bounds[3] - by) * sy).round();
    if fx0 < -1.0 || fy0 < -1.0 || fx1 > fw + 1.0 || fy1 > fh + 1.0 {
        return None;
    }
    let x0 = fx0.clamp(0.0, fw) as u32;
    let y0 = fy0.clamp(0.0, fh) as u32;
    let x1 = fx1.clamp(0.0, fw) as u32;
    let y1 = fy1.clamp(0.0, fh) as u32;
    let cw = x1.checked_sub(x0)?;
    let ch = y1.checked_sub(y0)?;
    (cw >= 2 && ch >= 2).then_some([x0, y0, cw, ch])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::put_qstring;

    const REAL_SAMPLE: &[u8] = include_bytes!("../tests/fixtures/pureref-clip.bin");

    fn put_f64(out: &mut Vec<u8>, v: f64) {
        out.extend_from_slice(&v.to_be_bytes());
    }
    fn put_u32(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_be_bytes());
    }
    fn put_qtransform(out: &mut Vec<u8>, a: Aff) {
        for v in [a.a, a.b, 0.0, a.c, a.d, 0.0, a.tx, a.ty, 1.0] {
            put_f64(out, v);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_synthetic_clipboard(
        items_spec: &[(&str, &str, f64, Aff, u32, f64, u32, u32, Option<[f64; 4]>)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        put_qstring(&mut out, "0123456789abcdef0123456789abcdef");
        put_u32(&mut out, items_spec.len() as u32);
        // Header bounds (recomputed below if left 0, or explicit)
        for _ in 0..4 {
            put_f64(&mut out, 0.0);
        }
        for &(source, name, opacity, item_aff, id, z, w, h, crop) in items_spec {
            let start = out.len();
            out.extend_from_slice(&[0u8; 8]);
            put_qstring(&mut out, IMAGE_ITEM);
            put_qstring(&mut out, source);
            put_qstring(&mut out, name);
            put_f64(&mut out, opacity);
            put_qtransform(&mut out, item_aff);
            put_u32(&mut out, id);
            put_f64(&mut out, z);
            let hw = f64::from(w) / 2.0;
            let hh = f64::from(h) / 2.0;
            put_qtransform(&mut out, Aff::translate(-hw, -hh));
            let [x0, y0, x1, y1] = crop.unwrap_or([-hw, -hh, hw, hh]);
            let pts = [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)];
            put_u32(&mut out, pts.len() as u32);
            for (i, &(px, py)) in pts.iter().enumerate() {
                put_u32(&mut out, u32::from(i != 0));
                put_f64(&mut out, px);
                put_f64(&mut out, py);
            }
            // Tail matching PureRef 2.x layout
            put_f64(&mut out, 0.0);
            put_u32(&mut out, 1);
            out.push(1);
            put_u32(&mut out, w);
            put_u32(&mut out, h);
            let end = out.len() as u64;
            out[start..start + 8].copy_from_slice(&end.to_be_bytes());
        }
        out
    }

    #[test]
    fn parses_real_pureref_clipboard_sample_exactly() {
        let scene = parse_clipboard(REAL_SAMPLE).expect("real PureRef sample parses");
        assert_eq!(scene.scene_id, "308363475da24be28c94064c59ea1223");
        assert_eq!(scene.items.len(), 13);
        assert!((scene.bounds[0] - 10569.201465258308).abs() < 1e-6);
        assert!((scene.bounds[1] - 9069.834124340183).abs() < 1e-6);
        assert!((scene.bounds[2] - 4033.82805400335).abs() < 1e-6);
        assert!((scene.bounds[3] - 2748.9086840362415).abs() < 1e-6);

        // Union of item world bounds equals header bounds to sub-micropixel precision.
        let min_x = scene.items.iter().map(|i| i.world_bounds[0]).fold(f64::INFINITY, f64::min);
        let min_y = scene.items.iter().map(|i| i.world_bounds[1]).fold(f64::INFINITY, f64::min);
        let max_x = scene.items.iter().map(|i| i.world_bounds[2]).fold(f64::NEG_INFINITY, f64::max);
        let max_y = scene.items.iter().map(|i| i.world_bounds[3]).fold(f64::NEG_INFINITY, f64::max);
        assert!((min_x - scene.bounds[0]).abs() < 1e-6);
        assert!((min_y - scene.bounds[1]).abs() < 1e-6);
        assert!(((max_x - min_x) - scene.bounds[2]).abs() < 1e-6);
        assert!(((max_y - min_y) - scene.bounds[3]).abs() < 1e-6);

        // Verify first and last items (Pinterest + ArtStation) preserve exact URLs, dims, scale, z.
        let first = &scene.items[0];
        assert_eq!(
            first.source,
            "https://i.pinimg.com/736x/0c/76/d4/0c76d4a9fdb62c295b0de901d73dbcc8.jpg"
        );
        assert_eq!((first.source_width, first.source_height), (564, 564));
        assert!((first.scale_x - 0.88747).abs() < 1e-4);
        assert!((first.rotation).abs() < 1e-6);
        assert_eq!(first.crop, None);
        assert_eq!(first.z, 0.0);

        let last = &scene.items[12];
        assert_eq!(
            last.source,
            "https://cdnb.artstation.com/p/assets/images/images/043/550/997/large/dragonfly-studio-entrance01.jpg?1637603369"
        );
        assert_eq!(last.name, "dragonfly-studio-entrance01");
        assert_eq!((last.source_width, last.source_height), (1920, 1080));
        assert_eq!(last.z, 12.0);
        // All 13 items map cleanly into the 4546x3098 composite rect.
        for it in &scene.items {
            assert!(is_http_url(&it.source));
            assert!(composite_crop_rect(scene.bounds, it.world_bounds, 4546, 3098).is_some());
        }
    }

    #[test]
    fn decodes_rotation_flip_crop_opacity_prefix_and_padding() {
        let rot_flip = Aff::from_parts(-1.5, 2.0, 35.0, 500.0, 300.0);
        let raw = build_synthetic_clipboard(&[(
            "C:\\Users\\art\\ref.png",
            "ref",
            0.65,
            rot_flip,
            42,
            7.0,
            200,
            100,
            Some([-50.0, -25.0, 50.0, 25.0]), // centre 100x50 crop of 200x100
        )]);

        // Direct parse
        let scene = parse_clipboard(&raw).expect("synthetic parses");
        assert_eq!(scene.items.len(), 1);
        let it = &scene.items[0];
        assert_eq!(it.id, 42);
        assert_eq!(it.z, 7.0);
        assert!((it.opacity - 0.65).abs() < 1e-6);
        assert!((it.scale_x - (-1.5)).abs() < 1e-6, "horizontal flip preserved");
        assert!((it.scale_y - 2.0).abs() < 1e-6);
        assert!((it.rotation - 35.0).abs() < 1e-6);
        let crop = it.crop.expect("crop decoded");
        assert!((crop[0] - 0.25).abs() < 1e-5);
        assert!((crop[1] - 0.25).abs() < 1e-5);
        assert!((crop[2] - 0.50).abs() < 1e-5);
        assert!((crop[3] - 0.50).abs() < 1e-5);
        assert!((it.width - 150.0).abs() < 1e-6, "cropped width = 100 * 1.5");
        assert!((it.height - 100.0).abs() < 1e-6, "cropped height = 50 * 2.0");

        // Windows GlobalSize trailing zero padding + optional 4-byte length prefix both parse.
        let mut padded = raw.clone();
        padded.extend_from_slice(&[0u8; 32]);
        assert_eq!(parse_clipboard(&padded).unwrap().items[0].id, 42);

        let mut prefixed = (raw.len() as u32).to_le_bytes().to_vec();
        prefixed.extend_from_slice(&raw);
        assert_eq!(parse_clipboard(&prefixed).unwrap().items[0].id, 42);
    }

    #[test]
    fn tolerant_and_bounded_on_garbage_and_truncation() {
        assert!(parse_clipboard(&[]).is_err());
        assert!(parse_clipboard(&[0u8; 4]).is_err());
        assert!(parse_clipboard(&[0xffu8; 256]).is_err());
        // Truncate the real sample at every 100-byte boundary: must never panic.
        for cut in (0..REAL_SAMPLE.len()).step_by(100) {
            let _ = parse_clipboard(&REAL_SAMPLE[..cut]);
        }
        // Absurd item count rejected cleanly.
        let mut huge_count = Vec::new();
        put_qstring(&mut huge_count, "abc");
        put_u32(&mut huge_count, 999_999);
        huge_count.extend_from_slice(&[0u8; 64]);
        assert!(parse_clipboard(&huge_count).is_err());

    }

    #[test]
    fn opacity_endpoints_skipped_records_and_inexact_geometry() {
        let id = Aff::translate(100.0, 100.0);
        // Zero opacity stays invisible; 1.0 stays opaque.
        let raw = build_synthetic_clipboard(&[
            ("https://a.example/a.png", "a", 0.0, id, 1, 0.0, 10, 10, None),
            ("https://a.example/b.png", "b", 1.0, id, 2, 1.0, 10, 10, None),
        ]);
        let scene = parse_clipboard(&raw).unwrap();
        assert_eq!(scene.items[0].opacity, 0.0);
        assert_eq!(scene.items[1].opacity, 1.0);
        assert!(scene.items.iter().all(|i| i.exact && i.group_id.is_none() && i.crop_mask.is_none()));
        assert_eq!(scene.skipped_images, 0);

        // A record whose boundary is intact but whose body is garbage is counted, not lost.
        let mut broken = raw.clone();
        // Header: 68-byte scene id + 4-byte count + 32-byte bounds; record 1 starts at 104.
        let second = u64::from_be_bytes(broken[104..112].try_into().unwrap()) as usize;
        // Corrupt the second record's source QString length so its body cannot parse.
        let src_len_at = second + 8 + 4 + IMAGE_ITEM.len() * 2;
        broken[src_len_at..src_len_at + 4].copy_from_slice(&0x7fff_fff0u32.to_be_bytes());
        let scene = parse_clipboard(&broken).unwrap();
        assert_eq!(scene.items.len(), 1);
        assert_eq!(scene.skipped_images, 1);

        // A skewed transform cannot be reproduced; a triangular crop becomes a lasso mask.
        let skew = Aff { c: 0.5, ..Aff::translate(0.0, 0.0) };
        let raw = build_synthetic_clipboard(&[("https://a.example/s.png", "s", 1.0, skew, 3, 0.0, 10, 10, None)]);
        assert!(!parse_clipboard(&raw).unwrap().items[0].exact);

        let mut out = Vec::new();
        put_qstring(&mut out, "0123456789abcdef0123456789abcdef");
        put_u32(&mut out, 1);
        for _ in 0..4 {
            put_f64(&mut out, 0.0);
        }
        let start = out.len();
        out.extend_from_slice(&[0u8; 8]);
        put_qstring(&mut out, IMAGE_ITEM);
        put_qstring(&mut out, "https://a.example/t.png");
        put_qstring(&mut out, "t");
        put_f64(&mut out, 1.0);
        put_qtransform(&mut out, Aff::translate(0.0, 0.0));
        put_u32(&mut out, 4);
        put_f64(&mut out, 0.0);
        put_qtransform(&mut out, Aff::translate(-5.0, -5.0));
        let tri = [(-5.0, -5.0), (5.0, -5.0), (-5.0, 5.0), (-5.0, -5.0)];
        put_u32(&mut out, tri.len() as u32);
        for (i, &(x, y)) in tri.iter().enumerate() {
            put_u32(&mut out, u32::from(i != 0));
            put_f64(&mut out, x);
            put_f64(&mut out, y);
        }
        // Full 2.x tail (78 bytes) with parent group 7 in its last 4 bytes.
        put_f64(&mut out, 0.0);
        put_u32(&mut out, 1);
        out.push(1);
        put_u32(&mut out, 10);
        put_u32(&mut out, 10);
        out.extend_from_slice(&[0u8; 53]);
        put_u32(&mut out, 7);
        let end = out.len() as u64;
        out[start..start + 8].copy_from_slice(&end.to_be_bytes());
        let scene = parse_clipboard(&out).unwrap();
        assert!(scene.items[0].exact, "a triangular crop is kept as a lasso mask");
        assert_eq!(scene.items[0].crop_mask, Some(vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]));
        assert_eq!(scene.items[0].group_id, Some(7));
        assert_eq!(scene.groups, vec![ClipboardGroup { id: 7, name: String::new(), parent_id: None }]);
    }

    /// One record: `u64` end offset, kind, then `body` written by the closure.
    fn put_record(out: &mut Vec<u8>, kind: &str, body: impl FnOnce(&mut Vec<u8>)) {
        let start = out.len();
        out.extend_from_slice(&[0u8; 8]);
        put_qstring(out, kind);
        body(out);
        let end = out.len() as u64;
        out[start..start + 8].copy_from_slice(&end.to_be_bytes());
    }

    /// A 10x10 image record with a raw 9-coefficient item transform and a parent group id.
    fn put_image(out: &mut Vec<u8>, id: u32, item_qt: [f64; 9], parent: i32) {
        put_record(out, IMAGE_ITEM, |out| {
            put_qstring(out, "https://a.example/i.png");
            put_qstring(out, "i");
            put_f64(out, 1.0);
            for v in item_qt {
                put_f64(out, v);
            }
            put_u32(out, id);
            put_f64(out, 0.0);
            put_qtransform(out, Aff::translate(-5.0, -5.0));
            put_u32(out, 0);
            put_f64(out, 0.0);
            put_u32(out, 1);
            out.push(1);
            put_u32(out, 10);
            put_u32(out, 10);
            out.extend_from_slice(&[0u8; 53]);
            put_u32(out, parent as u32);
        });
    }

    fn put_group(out: &mut Vec<u8>, id: u32, name: &str, parent: i32) {
        put_record(out, "GraphicsGroupItem", |out| {
            put_qstring(out, name);
            put_f64(out, 1.0);
            put_qtransform(out, Aff::translate(0.0, 0.0));
            put_u32(out, id);
            put_f64(out, 0.0);
            out.extend_from_slice(&[0u8; 8]);
            put_u32(out, parent as u32);
        });
    }

    fn scene_with(count: u32, body: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut out = Vec::new();
        put_qstring(&mut out, "0123456789abcdef0123456789abcdef");
        put_u32(&mut out, count);
        for _ in 0..4 {
            put_f64(&mut out, 0.0);
        }
        body(&mut out);
        out
    }

    #[test]
    fn named_nested_groups_projective_transforms_and_unknown_records() {
        const IDENT: [f64; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 100.0, 100.0, 1.0];
        let raw = scene_with(5, |out| {
            put_group(out, 50, "Refs", -1);
            put_group(out, 51, "Faces", 50);
            put_image(out, 1, IDENT, 51);
            // Perspective in m13: valid stream, but not something MiRef can place exactly.
            put_image(out, 2, [1.0, 0.0, 0.001, 0.0, 1.0, 0.0, 300.0, 100.0, 1.0], -1);
            put_record(out, "GraphicsTextItem", |out| out.extend_from_slice(&[7u8; 40]));
        });
        let scene = parse_clipboard(&raw).unwrap();
        assert_eq!(
            scene.groups,
            vec![
                ClipboardGroup { id: 50, name: "Refs".into(), parent_id: None },
                ClipboardGroup { id: 51, name: "Faces".into(), parent_id: Some(50) },
            ]
        );
        assert_eq!(scene.items[0].group_id, Some(51));
        assert!(scene.items[0].exact);
        assert!(!scene.items[1].exact, "projective transform takes the fallback");
        assert_eq!((scene.skipped_images, scene.unknown_regions), (0, 1), "the note has no known bounds");

        // m33 != 1 is projective too; a parent cycle is broken instead of looping.
        let raw = scene_with(3, |out| {
            put_group(out, 60, "A", 61);
            put_group(out, 61, "B", 60);
            put_image(out, 3, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 2.0], 60);
        });
        let scene = parse_clipboard(&raw).unwrap();
        assert!(!scene.items[0].exact);
        assert!(scene.groups.iter().any(|g| g.parent_id.is_none()), "cycle broken: {:?}", scene.groups);
    }

    #[test]
    fn composite_crop_refuses_clipped_items() {
        let bounds = [0.0, 0.0, 100.0, 50.0];
        assert_eq!(composite_crop_rect(bounds, [10.0, 10.0, 30.0, 40.0], 200, 100), Some([20, 20, 40, 60]));
        // Reaching outside the composite would stretch the visible part to the full item size.
        assert_eq!(composite_crop_rect(bounds, [-20.0, 10.0, 30.0, 40.0], 200, 100), None);
        assert_eq!(composite_crop_rect(bounds, [10.0, 10.0, 30.0, 60.0], 200, 100), None);
    }
}
