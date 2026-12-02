#![cfg_attr(not(any(feature = "native", target_arch = "wasm32")), allow(unused_imports, dead_code))]
//! PureRef 2.x: an SQLite database whose first page header was moved to the
//! end of the file and replaced by a 1.x-style Qt header (see FORMAT.md).

#[cfg(all(target_arch = "wasm32", not(feature = "native")))]
use crate::browser_sqlite::{Connection, ValueRef};
use crate::geom::{Aff, Placement, f64_at, qstring, u16_at, u32_at, u64_at};
use crate::{
    IntegrityReport, PurBoard, PurDrawing, PurGroup, PurImage, PurPara, PurRun, PurText, html,
};
use anyhow::{Context, Result, bail};
#[cfg(feature = "native")]
use rusqlite::types::ValueRef;
#[cfg(feature = "native")]
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;

const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
const QT_TRANSFORM: u32 = 80; // QMetaType::QTransform (Qt 6)
const QT_SIZEF: u32 = 22; // QMetaType::QSizeF
const QT_USER: u32 = 0x400; // QMetaType::User: named type follows

/// Inspect a PureRef 2 container without changing or normalizing it.
#[cfg(feature = "native")]
pub fn integrity(data: &[u8]) -> Result<IntegrityReport> {
    let mut out = IntegrityReport::default();
    let Some(off) = sqlite_offset(data) else {
        return Ok(out);
    };
    let (format, p0) = qstring(data, 0)?;
    let db_size = u64_at(data, p0 + 4)? as usize;
    let (_, p1) = qstring(data, p0 + 12)?;
    let (checksum, end) = qstring(data, p1)?;
    out.checksum_present = !checksum.is_empty();
    out.checksum_valid =
        Some(format!("{:x}", md5::compute(&data[end..])) == checksum.to_ascii_lowercase());
    let header_end = if format == "2.0" {
        end
    } else {
        let thumb_len = u32_at(data, end)?;
        end.checked_add(4)
            .and_then(|p| {
                p.checked_add(if thumb_len == u32::MAX {
                    0
                } else {
                    thumb_len as usize
                })
            })
            .unwrap_or(usize::MAX)
    };
    out.header_valid = format.split('.').next() == Some("2")
        && db_size == off
        && header_end == data.len() - off
        && data.get(off..off + 16) == Some(SQLITE_MAGIC);
    if !out.header_valid {
        return Ok(out);
    }
    let db_bytes = sqlite_bytes(data, off);
    let tmp = crate::write_v2::TempDb::new()?;
    std::fs::write(&tmp.0, &db_bytes)?;
    let db = Connection::open_with_flags(&tmp.0, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let expected: &[(&str, &[&str])] = &[
        (
            "images",
            &[
                "id",
                "source_type",
                "origin",
                "source",
                "format",
                "checksum",
                "data",
                "width",
                "height",
            ],
        ),
        (
            "metadata",
            &[
                "id",
                "scene_rect",
                "application_version",
                "view_transform",
                "thumbnail",
                "horizontal_scroll",
                "vertical_scroll",
                "last_save_path",
                "last_load_path",
                "last_load_checksum",
                "saved",
            ],
        ),
        (
            "items",
            &[
                "parent",
                "id",
                "name",
                "transform",
                "sort_order",
                "z",
                "opacity",
                "locked",
                "comment",
            ],
        ),
        (
            "items_images",
            &[
                "image",
                "playback_speed",
                "id",
                "playback_state",
                "image_transform",
                "image_bounds",
                "playback_frame",
                "flags",
            ],
        ),
        ("items_drawings", &["id", "strokes"]),
        (
            "items_notes",
            &[
                "text_color",
                "id",
                "fixed_size",
                "background_color",
                "text",
                "style",
            ],
        ),
        ("items_groups", &["id", "background_color", "lock_mode"]),
    ];
    let mut known = std::collections::HashSet::new();
    for &(table, cols) in expected {
        known.insert(table);
        let actual: std::collections::HashSet<String> = db
            .prepare(&format!("PRAGMA table_info({table})"))?
            .query_map([], |r| r.get(1))?
            .collect::<rusqlite::Result<_>>()?;
        if actual.is_empty() {
            out.missing_columns.push(format!("{table} (table)"));
            continue;
        }
        for col in cols {
            if !actual.contains(*col) {
                out.missing_columns.push(format!("{table}.{col}"));
            }
        }
        for col in actual {
            if !cols.contains(&col.as_str()) {
                out.unknown_columns.push(format!("{table}.{col}"));
            }
        }
    }
    let mut st = db.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
    )?;
    for name in st.query_map([], |r| r.get::<_, String>(0))? {
        let name = name?;
        if !known.contains(name.as_str()) {
            out.unknown_tables.push(name);
        }
    }
    out.schema_valid = out.missing_columns.is_empty();
    out.missing_columns.sort();
    out.unknown_columns.sort();
    out.unknown_tables.sort();
    Ok(out)
}
/// Offset of the moved SQLite header, when this is a 2.x file.
pub fn sqlite_offset(d: &[u8]) -> Option<usize> {
    let (_, p) = qstring(d, 0).ok()?;
    let off = u64_at(d, p + 4).ok()? as usize;
    let moved = d.len().checked_sub(off)?;
    (moved >= 100 && moved <= off && d.get(off..off + 16) == Some(SQLITE_MAGIC)).then_some(off)
}

/// Undo PureRef's header swap: the tail goes back to the front.
pub(crate) fn sqlite_bytes(d: &[u8], off: usize) -> Vec<u8> {
    let moved = d.len() - off;
    let mut v = Vec::with_capacity(off);
    v.extend_from_slice(&d[off..]);
    v.extend_from_slice(&d[moved..off]);
    v
}

/// Byte columns are written by Qt either as BLOB or as TEXT holding the bytes
/// as Latin-1 code points (UTF-8 encoded by SQLite).
#[cfg(any(feature = "native", target_arch = "wasm32"))]
pub(crate) fn qbytes(v: ValueRef) -> Result<Vec<u8>> {
    Ok(match v {
        ValueRef::Blob(b) => b.to_vec(),
        ValueRef::Text(t) => std::str::from_utf8(t)?
            .chars()
            .map(|c| {
                u8::try_from(u32::from(c))
                    .map_err(|_| anyhow::anyhow!("non Latin-1 char {c:?} in byte column"))
            })
            .collect::<Result<_>>()?,
        ValueRef::Null => Vec::new(),
        other => bail!("unexpected column type {:?}", other.data_type()),
    })
}

#[cfg(any(feature = "native", target_arch = "wasm32"))]
fn text(v: ValueRef) -> String {
    match v {
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        _ => String::new(),
    }
}

/// QVariant header: (type id, payload offset); user types carry their name.
fn variant(b: &[u8], want_user: Option<&str>) -> Result<(u32, usize)> {
    let ty = u32_at(b, 0)?;
    let mut p = 5; // u32 type + u8 null flag
    if ty == QT_USER {
        let n = u32_at(b, p)? as usize;
        let name = crate::geom::slice(b, p + 4, n)?;
        let name = String::from_utf8_lossy(name.strip_suffix(b"\0").unwrap_or(name)).into_owned();
        if let Some(w) = want_user
            && name != w
        {
            bail!("expected QVariant<{w}>, got {name}");
        }
        p += 4 + n;
    }
    Ok((ty, p))
}

/// QVariant<QTransform>. Returns the affine part and whether it had perspective.
pub(crate) fn transform(b: &[u8]) -> Result<(Aff, bool)> {
    if b.is_empty() {
        return Ok((Aff::ID, false));
    }
    let (ty, p) = variant(b, None)?;
    if ty != QT_TRANSFORM {
        bail!("transform column holds QVariant type {ty}");
    }
    let m: Vec<f64> = (0..9)
        .map(|i| f64_at(b, p + i * 8))
        .collect::<Result<_>>()?;
    let persp = m[2] != 0.0 || m[5] != 0.0 || m[8] != 1.0;
    Ok((
        Aff {
            a: m[0],
            b: m[1],
            c: m[3],
            d: m[4],
            tx: m[6],
            ty: m[7],
        },
        persp,
    ))
}

/// QVariant<QPainterPath>: bounding box (x0,y0,x1,y1) and whether it is an
/// axis-aligned rectangle.
fn path_bounds(b: &[u8]) -> Result<Option<([f64; 4], bool)>> {
    if b.is_empty() {
        return Ok(None);
    }
    let (_, mut p) = variant(b, Some("QPainterPath"))?;
    let n = u32_at(b, p)? as usize;
    p += 4;
    if n == 0 {
        return Ok(None);
    }
    let mut pts = Vec::with_capacity(n);
    for _ in 0..n {
        let kind = u32_at(b, p)?;
        pts.push((kind, f64_at(b, p + 4)?, f64_at(b, p + 12)?));
        p += 20;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(_, x, y) in &pts {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let on_edge = |x: f64, y: f64| {
        ((x - x0).abs() < 1e-6 || (x - x1).abs() < 1e-6)
            && ((y - y0).abs() < 1e-6 || (y - y1).abs() < 1e-6)
    };
    let rect = pts.iter().all(|&(k, x, y)| k <= 1 && on_edge(x, y)) && n <= 5;
    Ok(Some(([x0, y0, x1, y1], rect)))
}

/// QVariant<QSizeF> (note box size).
fn size_f(b: &[u8]) -> Option<(f64, f64)> {
    let (ty, p) = variant(b, None).ok()?;
    if ty != QT_SIZEF {
        return None;
    }
    let (w, h) = (f64_at(b, p).ok()?, f64_at(b, p + 8).ok()?);
    Some((w, h))
}

struct Node {
    parent: i64,
    name: String,
    tf: Aff,
    z: f64,
    opacity: f64,
    locked: bool,
    comment: Option<String>,
    sort_order: Vec<u8>,
}

// Match purlib.decode_rational's numeric ordering while retaining the exact
// QVariant bytes in PurSceneItem for saves (including noninteger orders).
fn rational_value(b: &[u8]) -> f64 {
    let parse = || -> Result<f64> {
        let (_, mut p) = variant(b, Some("BigRational"))?;
        let mut integer = || -> Result<f64> {
            let sign = u32_at(b, p)?;
            let count = u64_at(b, p + 4)? as usize;
            p += 12;
            anyhow::ensure!(count <= 4096, "BigInteger too large");
            let mut n = 0.0;
            for j in 0..count {
                n += u32_at(b, p + j * 4)? as f64 * 2f64.powi((j * 32) as i32);
            }
            p += count * 4;
            Ok(if sign == 0 {
                0.0
            } else if sign == u32::MAX {
                -n
            } else {
                n
            })
        };
        let n = integer()?;
        let d = integer()?;
        Ok(if d == 0.0 { n } else { n / d })
    };
    parse().ok().filter(|v| v.is_finite()).unwrap_or(0.0)
}

#[cfg(feature = "native")]
pub fn read(data: &[u8], off: usize) -> Result<PurBoard> {
    let db_bytes = sqlite_bytes(data, off);
    let tmp = crate::write_v2::TempDb::new()?;
    std::fs::write(&tmp.0, &db_bytes).context("write temporary SQLite copy")?;
    drop(db_bytes);
    Connection::open_with_flags(
        &tmp.0,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .context("open PureRef 2 database")
    .and_then(|db| read_db(&db, data))
}

#[cfg(all(target_arch = "wasm32", not(feature = "native")))]
pub fn read(data: &[u8], off: usize) -> Result<PurBoard> {
    let db = Connection::open(&sqlite_bytes(data, off))?;
    read_db(&db, data)
}

#[cfg(any(feature = "native", target_arch = "wasm32"))]
fn read_db(db: &Connection, header: &[u8]) -> Result<PurBoard> {
    let mut warnings = Vec::new();
    let mut version = db
        .query_row(
            "SELECT application_version FROM metadata LIMIT 1",
            [],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
        .unwrap_or_default();
    if version.is_empty() {
        // header: format string, u16, u16, u64, then the app version string
        let (_, p) = qstring(header, 0)?;
        let _ = u16_at(header, p)?;
        version = qstring(header, p + 12)
            .map(|s| s.0)
            .unwrap_or_else(|_| "2.x".into());
    }

    // items: the scene tree (groups, images, notes)
    let mut nodes: HashMap<i64, Node> = HashMap::new();
    {
        let mut st = db.prepare(
            "SELECT id, parent, name, transform, z, opacity, locked, comment, sort_order FROM items",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let (tf, persp) = transform(&qbytes(r.get_ref(3)?)?)
                .with_context(|| format!("item {id} transform"))?;
            if persp {
                warnings.push(format!(
                    "item {id}: perspective transform flattened to affine"
                ));
            }
            nodes.insert(
                id,
                Node {
                    parent: r.get::<_, Option<i64>>(1)?.unwrap_or(-1),
                    name: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    tf,
                    z: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
                    opacity: r.get::<_, Option<f64>>(5)?.unwrap_or(1.0),
                    locked: r.get::<_, Option<i64>>(6)?.unwrap_or(0) != 0,
                    comment: r.get::<_, Option<String>>(7).ok().flatten(),
                    sort_order: qbytes(r.get_ref(8)?)?,
                },
            );
        }
    }
    // Paint order: MCP uses BigRational first, then z/id. Do not infer source
    // sort_order from a flattened app z rank.
    let mut kids: HashMap<i64, Vec<i64>> = HashMap::new();
    for (&id, n) in &nodes {
        let p = if nodes.contains_key(&n.parent) && n.parent != id {
            n.parent
        } else {
            -1
        };
        kids.entry(p).or_default().push(id);
    }
    for v in kids.values_mut() {
        v.sort_by(|a, b| {
            rational_value(&nodes[a].sort_order)
                .total_cmp(&rational_value(&nodes[b].sort_order))
                .then(nodes[a].z.total_cmp(&nodes[b].z))
                .then(a.cmp(b))
        });
    }
    let mut order: HashMap<i64, f64> = HashMap::new();
    let mut world: HashMap<i64, Aff> = HashMap::new();
    let mut stack: Vec<(i64, Aff)> = kids
        .get(&-1)
        .map(|v| v.iter().rev().map(|&i| (i, Aff::ID)).collect())
        .unwrap_or_default();
    while let Some((id, parent)) = stack.pop() {
        if order.contains_key(&id) {
            continue; // cycle guard
        }
        let w = nodes[&id].tf.then(&parent);
        order.insert(id, order.len() as f64);
        world.insert(id, w);
        if let Some(ch) = kids.get(&id) {
            stack.extend(ch.iter().rev().map(|&c| (c, w)));
        }
    }

    // stored images (shared by every placement)
    struct Stored {
        bytes: Vec<u8>,
        ext: String,
        w: f64,
        h: f64,
        origin: String,
        source: String,
    }
    let mut stored: HashMap<i64, Stored> = HashMap::new();
    {
        let mut st =
            db.prepare("SELECT id, format, data, width, height, origin, source FROM images")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let bytes = qbytes(r.get_ref(2)?)?;
            let fmt = text(r.get_ref(1)?).to_ascii_lowercase();
            let ext = match fmt.as_str() {
                "jpg" | "jpeg" => "jpg".to_string(),
                "" => image::guess_format(&bytes)
                    .ok()
                    .and_then(|f| f.extensions_str().first().map(|s| s.to_string()))
                    .unwrap_or_else(|| "bin".into()),
                f => f.to_string(),
            };
            let origin = text(r.get_ref(5)?);
            let source = text(r.get_ref(6)?);
            stored.insert(
                id,
                Stored {
                    bytes,
                    ext,
                    w: r.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
                    h: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
                    origin,
                    source,
                },
            );
        }
    }

    let mut images = Vec::new();
    {
        let mut st = db.prepare(
            "SELECT id, image, image_transform, image_bounds, flags, playback_state, playback_frame, playback_speed FROM items_images ORDER BY id",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let img_id: i64 = r.get(1)?;
            let Some(s) = stored.get(&img_id) else {
                warnings.push(format!("image item {id}: missing image {img_id}"));
                continue;
            };
            let node = nodes.get(&id);
            let name = node
                .map(|n| n.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| {
                    let base = s
                        .origin
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or("")
                        .split(['?', '#'])
                        .next()
                        .unwrap_or("");
                    let stem = base.rsplit_once('.').map_or(base, |(a, _)| a);
                    if stem.is_empty() {
                        format!("image-{img_id}")
                    } else {
                        stem.to_string()
                    }
                });
            let flags: i64 = r.get::<_, Option<i64>>(4)?.unwrap_or(0);
            let mut out = PurImage {
                source_id: Some(id),
                bytes: s.bytes.clone(),
                ext: s.ext.clone(),
                name,
                x: 0.0,
                y: 0.0,
                scale_x: 1.0,
                scale_y: 1.0,
                rotation: 0.0,
                crop: None,
                z: order.get(&id).copied().unwrap_or(0.0),
                grayscale: flags & 2 != 0,
                placed: false,
                source: s.origin.clone(),
                origin: s.origin.clone(),
                source_path: s.source.clone(),
                opacity: node.map_or(1.0, |n| n.opacity),
                locked: node.is_some_and(|n| n.locked),
                comment: node.and_then(|n| n.comment.clone()),
                playback_state: r.get::<_, Option<i64>>(5).unwrap_or(Some(0)).unwrap_or(0),
                playback_frame: r.get::<_, Option<i64>>(6).unwrap_or(Some(0)).unwrap_or(0),
                playback_speed: r
                    .get::<_, Option<f64>>(7)
                    .unwrap_or(Some(1.0))
                    .unwrap_or(1.0),
                smooth: flags & 1 != 0,
            };
            let placed = (|| -> Result<()> {
                let w = world.get(&id).copied().context("not in the scene tree")?;
                let (itf, persp) = transform(&qbytes(r.get_ref(2)?)?)?;
                if persp {
                    bail!("perspective image transform");
                }
                let (mut iw, mut ih) = (s.w, s.h);
                if iw <= 0.0 || ih <= 0.0 {
                    // Upright natural size, matching PureRef's auto-transformed reader.
                    let d = crate::probe::probe(&s.bytes)
                        .context("unreadable image header")?
                        .upright();
                    (iw, ih) = (d.0 as f64, d.1 as f64);
                }
                let pix = itf.then(&w);
                let mut crop = [0.0, 0.0, iw, ih];
                if let Some((b, rect)) = path_bounds(&qbytes(r.get_ref(3)?)?)? {
                    if !rect {
                        warnings.push(format!(
                            "{}: non-rectangular crop approximated by its bounding box",
                            out.name
                        ));
                    }
                    let inv = itf.inverse().context("singular image transform")?;
                    let (ax, ay) = inv.apply(b[0], b[1]);
                    let (bx, by) = inv.apply(b[2], b[3]);
                    crop = [
                        ax.min(bx).max(0.0),
                        ay.min(by).max(0.0),
                        ax.max(bx).min(iw),
                        ay.max(by).min(ih),
                    ];
                    if crop[2] <= crop[0] || crop[3] <= crop[1] {
                        bail!("empty crop");
                    }
                }
                let p = Placement {
                    pix,
                    crop,
                    w: iw,
                    h: ih,
                }
                .to_placed();
                if p.skew {
                    bail!("skewed transform cannot be expressed as scale + rotation");
                }
                (
                    out.x,
                    out.y,
                    out.scale_x,
                    out.scale_y,
                    out.rotation,
                    out.crop,
                ) = (p.x, p.y, p.sx, p.sy, p.rot, p.crop);
                Ok(())
            })();
            match placed {
                Ok(()) => out.placed = true,
                Err(e) => warnings.push(format!("{}: layout not placed ({e:#})", out.name)),
            }
            images.push(out);
        }
    }
    let mut texts = Vec::new();
    {
        let mut st = db.prepare("SELECT id, text, text_color, fixed_size, background_color, style FROM items_notes ORDER BY id")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let note = html::parse(&text(r.get_ref(1)?));
            let Some(w) = world.get(&id) else {
                warnings.push(format!("note {id}: not in the scene tree, skipped"));
                continue;
            };
            let (sx, _, rot, _) = w.parts();
            if rot != 0.0 {
                warnings.push(format!("note {id}: legacy box approximates rotation {rot:.1}°; full affine retained in scene"));
            }
            let k = sx.abs();
            let default_color = html::parse_color(&text(r.get_ref(2)?))
                .filter(|c| c[3] != 0)
                .unwrap_or(crate::metrics::DEFAULT_TEXT);
            let color = note.color.unwrap_or(default_color);
            // empty column = PureRef's default dark note fill; an explicit
            // colour with alpha 00 = no fill at all
            let bg_col = text(r.get_ref(4)?);
            let background = if bg_col.trim().is_empty() {
                Some(crate::metrics::DEFAULT_BG)
            } else {
                html::parse_color(&bg_col).filter(|c| c[3] != 0)
            };
            let compact = matches!(r.get_ref(5), Ok(ValueRef::Integer(1)));
            let (pad_x, pad_y) = if compact {
                crate::metrics::PAD_COMPACT
            } else {
                crate::metrics::PAD_COMFORTABLE
            };
            let size = note.size.unwrap_or(html::DEFAULT_SIZE) as f64 * k;
            let runs: Vec<PurRun> = note
                .runs
                .into_iter()
                .map(|mut run| {
                    run.size *= k as f32;
                    run.spacing *= k as f32;
                    if run.color[3] == 0 {
                        run.color = default_color;
                    }
                    run
                })
                .collect();
            let paras: Vec<PurPara> = note
                .paras
                .into_iter()
                .map(|mut p| {
                    p.top *= k as f32;
                    p.bottom *= k as f32;
                    p.indent *= k as f32;
                    p
                })
                .collect();
            let padding = pad_x * k;
            let pad_y = pad_y * k;
            // (-1, -1) = PureRef's "auto size": no wrap, natural box
            let fixed = size_f(&qbytes(r.get_ref(3)?)?);
            let natural = crate::metrics::estimate_box(&note.text, size, note.bold, padding, pad_y);
            let (bw, bh) = fixed.map_or(natural, |(bw, bh)| {
                (
                    if bw > 0.0 { bw * k } else { natural.0 },
                    if bh > 0.0 { bh * k } else { natural.1 },
                )
            });
            texts.push(PurText {
                source_id: Some(id),
                text: note.text,
                x: w.tx - bw / 2.0,
                y: w.ty - bh / 2.0,
                w: bw,
                h: bh,
                size: size as f32,
                color,
                background,
                bold: note.bold,
                fixed_size: fixed.is_some_and(|(w, h)| w > 0.0 && h > 0.0),
                fixed_dimensions: fixed.map(|(w, h)| [w, h]),
                z: order.get(&id).copied().unwrap_or(0.0),
                runs,
                paras,
                padding,
                pad_y,
                source_scale: Some(k),
                compact,
                raw_html: Some(text(r.get_ref(1)?)),
                opacity: nodes.get(&id).map_or(1.0, |n| n.opacity),
                locked: nodes.get(&id).is_some_and(|n| n.locked),
                comment: nodes.get(&id).and_then(|n| n.comment.clone()),
            });
        }
    }
    let mut groups = Vec::new();
    let mut drawings = Vec::new();
    {
        let mut st = db.prepare("SELECT id, background_color, lock_mode FROM items_groups")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let n = nodes.get(&id);
            groups.push(PurGroup {
                source_id: Some(id),
                name: n.map_or(String::new(), |n| n.name.clone()),
                parent_id: n.map(|n| n.parent),
                opacity: n.map_or(1.0, |n| n.opacity),
                locked: n.is_some_and(|n| n.locked),
                comment: n.and_then(|n| n.comment.clone()),
                background: html::parse_color(&text(r.get_ref(1)?)),
                lock_mode: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            });
        }
        let mut st = db.prepare("SELECT id, strokes FROM items_drawings")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let n = nodes.get(&id);
            drawings.push(PurDrawing {
                source_id: Some(id),
                name: n.map_or(String::new(), |n| n.name.clone()),
                parent_id: n.map(|n| n.parent),
                opacity: n.map_or(1.0, |n| n.opacity),
                locked: n.is_some_and(|n| n.locked),
                comment: n.and_then(|n| n.comment.clone()),
                strokes: qbytes(r.get_ref(1)?)?,
            });
        }
    }
    let array = |m: Aff| [m.a, m.b, m.c, m.d, m.tx, m.ty];
    let scene = nodes
        .iter()
        .map(|(&id, n)| {
            (
                id,
                crate::PurSceneItem {
                    parent_id: n.parent,
                    name: Some(n.name.clone()),
                    local: array(n.tf),
                    world: array(world.get(&id).copied().unwrap_or(n.tf)),
                    sort_order: n.sort_order.clone(),
                    z: n.z,
                    children: kids.get(&id).cloned().unwrap_or_default(),
                },
            )
        })
        .collect();
    Ok(PurBoard {
        version,
        images,
        texts,
        groups,
        drawings,
        scene,
        warnings,
    })
}
