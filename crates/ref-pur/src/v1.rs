//! PureRef 1.x layout (QDataStream, big-endian), after FyorDev/PureRef-format:
//! 224-byte header, raw PNGs (+ 4-byte "same image as item N" entries),
//! GraphicsImageItem / GraphicsTextItem records, folder string, then a table
//! coupling item ids to image byte ranges.

use crate::geom::put_qstring;
use crate::geom::{Aff, Placement, f64_at, png_len, qstring, slice, u32_at, u64_at};
use crate::{PurBoard, PurImage, PurText};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;

const HEADER: usize = 224;
const IMAGE_ITEM: &str = "GraphicsImageItem";
const TEXT_ITEM: &str = "GraphicsTextItem";
/// Font size (world px) a 1.x text item has at matrix scale 1. Unconfirmed;
/// the writer and reader use the same value so sizes round-trip.
const TEXT_BASE_PX: f64 = 16.0;

fn item_kind(d: &[u8], p: usize) -> Option<&'static str> {
    let n = u32_at(d, p + 8).ok()? as usize;
    let (name, _) = qstring(d, p + 8).ok()?;
    match (n, name.as_str()) {
        (34, IMAGE_ITEM) => Some(IMAGE_ITEM),
        (32, TEXT_ITEM) => Some(TEXT_ITEM),
        _ => None,
    }
}

/// [m11, m12, m21, m22] from a 48-byte stored matrix (m13 / m23 skipped).
fn matrix(d: &[u8], p: usize) -> Result<[f64; 4]> {
    Ok([
        f64_at(d, p)?,
        f64_at(d, p + 8)?,
        f64_at(d, p + 24)?,
        f64_at(d, p + 32)?,
    ])
}

struct ImgItem {
    id: u32,
    name: String,
    aff: Aff, // centred-local → world
    z: f64,
    points: Vec<(f64, f64)>,
}

struct TextItem {
    text: String,
    x: f64,
    y: f64,
    scale: f64,
    z: f64,
    color: [u8; 4],
    background: Option<[u8; 4]>,
}

fn read_text(d: &[u8], p: usize, out: &mut Vec<TextItem>) -> Result<usize> {
    let end = u64_at(d, p)? as usize;
    let (_, mut q) = qstring(d, p + 8)?;
    let (text, q2) = qstring(d, q)?;
    q = q2;
    let m = matrix(d, q)?;
    q += 48;
    let (x, y) = (f64_at(d, q)?, f64_at(d, q + 8)?);
    q += 24;
    q += 4; // id
    let z = f64_at(d, q)?;
    q += 8;
    let hsv = slice(d, q, 1)?[0] == 2;
    let c16 = |i: usize| -> Result<u16> { crate::geom::u16_at(d, q + 1 + i * 2) };
    let (op, r, g, b) = (c16(0)?, c16(1)?, c16(2)?, c16(3)?);
    let rgb = if hsv { hsv_to_rgb(r, g, b) } else { [r, g, b] };
    let color = [
        (rgb[0] >> 8) as u8,
        (rgb[1] >> 8) as u8,
        (rgb[2] >> 8) as u8,
        (op >> 8) as u8,
    ];
    q += 9;
    // The two bytes after foreground are QColor's padding ushort, not a text
    // style field.  v1 has no verified bold slot; never infer bold from it.
    q += 2;
    let hsv = slice(d, q, 1)?[0] == 2;
    let c16 = |i: usize| -> Result<u16> { crate::geom::u16_at(d, q + 1 + i * 2) };
    let (a, r, g, b) = (c16(0)?, c16(1)?, c16(2)?, c16(3)?);
    let rgb = if hsv { hsv_to_rgb(r, g, b) } else { [r, g, b] };
    let background = [
        (rgb[0] >> 8) as u8,
        (rgb[1] >> 8) as u8,
        (rgb[2] >> 8) as u8,
        (a >> 8) as u8,
    ];
    q += 9 + 2;
    let children = u32_at(d, q)?;
    if end <= p || end > d.len() {
        bail!("text item at {p} has bad end {end}");
    }
    out.push(TextItem {
        text,
        x,
        y,
        scale: m[0].hypot(m[1]),
        z,
        color,
        background: (background[3] != 0).then_some(background),
    });
    let mut q = end;
    for _ in 0..children {
        q = read_text(d, q, out)?;
    }
    Ok(q)
}

fn hsv_to_rgb(h: u16, s: u16, v: u16) -> [u16; 3] {
    let (h, s, v) = (
        h as f64 / 35900.0 * 6.0,
        s as f64 / 65535.0,
        v as f64 / 65535.0,
    );
    let i = h.floor();
    let f = h - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match i as i32 % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [r, g, b].map(|c| (c * 65535.0) as u16)
}

fn read_image(d: &[u8], p: usize, texts: &mut Vec<TextItem>) -> Result<(ImgItem, usize)> {
    let end = u64_at(d, p)? as usize;
    let (_, mut q) = qstring(d, p + 8)?;
    let brute = u32_at(d, q)? == 0;
    if brute {
        q += 4;
    }
    let mut name = String::new();
    if u32_at(d, q)? == u32::MAX {
        q += 4;
    } else {
        let (s, q2) = qstring(d, q)?;
        name = s;
        q = q2;
    }
    if !brute {
        if u32_at(d, q)? == u32::MAX {
            q += 4;
        } else {
            let (s, q2) = qstring(d, q)?;
            if !s.is_empty() {
                name = s;
            }
            q = q2;
        }
    }
    q += 8;
    let m = matrix(d, q)?;
    q += 48;
    let (x, y) = (f64_at(d, q)?, f64_at(d, q + 8)?);
    q += 24;
    let id = u32_at(d, q)?;
    let z = f64_at(d, q + 4)?;
    q += 12 + 48 + 24; // id, z, matrix before crop, crop x/y/scale
    let n = u32_at(d, q)? as usize;
    q += 4;
    let mut points = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        points.push((f64_at(d, q + 4)?, f64_at(d, q + 12)?));
        q += 20;
    }
    let children = u32_at(d, q + 21)?;
    if end <= p || end > d.len() {
        bail!("image item at {p} has bad end {end}");
    }
    let mut q = end;
    for _ in 0..children {
        q = read_text(d, q, texts)?;
    }
    let name = name.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    Ok((
        ImgItem {
            id,
            name,
            aff: Aff {
                a: m[0],
                b: m[1],
                c: m[2],
                d: m[3],
                tx: x,
                ty: y,
            },
            z,
            points,
        },
        q,
    ))
}

pub fn read(d: &[u8]) -> Result<PurBoard> {
    let (version, _) = qstring(d, 0)?;
    let mut warnings = Vec::new();
    // stored PNGs and "duplicate" entries (4-byte id of the item that owns the PNG)
    enum Blob {
        Png(usize, usize),
        Dup(u32),
    }
    let mut blobs: HashMap<usize, Blob> = HashMap::new();
    let mut p = HEADER;
    while item_kind(d, p).is_none() {
        if slice(d, p, 8)? == b"\x89PNG\r\n\x1a\n" {
            let n = png_len(d, p)?;
            blobs.insert(p, Blob::Png(p, p + n));
            p += n;
        } else {
            blobs.insert(p, Blob::Dup(u32_at(d, p)?));
            p += 4;
        }
    }
    let mut items = Vec::new();
    let mut texts = Vec::new();
    while let Some(k) = item_kind(d, p) {
        if k == IMAGE_ITEM {
            let (it, q) = read_image(d, p, &mut texts)?;
            items.push(it);
            p = q;
        } else {
            p = read_text(d, p, &mut texts)?;
        }
    }
    let (_folder, mut p) = qstring(d, p).context("folder string")?;
    let mut src: HashMap<u32, usize> = HashMap::new(); // item id → blob start
    for _ in 0..items.len() {
        let id = u32_at(d, p)?;
        src.insert(id, u64_at(d, p + 4)? as usize);
        p += 20;
    }
    let resolve = |id: u32| -> Option<(usize, usize)> {
        let mut id = id;
        for _ in 0..8 {
            match blobs.get(src.get(&id)?)? {
                Blob::Png(a, b) => return Some((*a, *b)),
                Blob::Dup(o) => id = *o,
            }
        }
        None
    };
    let mut images = Vec::new();
    for it in items {
        let Some((a, b)) = resolve(it.id) else {
            warnings.push(format!("image item {}: no image data", it.id));
            continue;
        };
        let bytes = d[a..b].to_vec();
        let (w, h) = (u32_at(&bytes, 16)? as f64, u32_at(&bytes, 20)? as f64);
        let pix = Aff::translate(-w / 2.0, -h / 2.0).then(&it.aff);
        let mut crop = [0.0, 0.0, w, h];
        if it.points.len() >= 4 {
            let xs = it.points.iter().map(|p| p.0 + w / 2.0);
            let ys = it.points.iter().map(|p| p.1 + h / 2.0);
            crop = [
                xs.clone().fold(f64::MAX, f64::min).max(0.0),
                ys.clone().fold(f64::MAX, f64::min).max(0.0),
                xs.fold(f64::MIN, f64::max).min(w),
                ys.fold(f64::MIN, f64::max).min(h),
            ];
        }
        let pl = Placement { pix, crop, w, h }.to_placed();
        let placed = !pl.skew && crop[2] > crop[0] && crop[3] > crop[1];
        if !placed {
            warnings.push(format!(
                "{}: skewed or empty transform, not placed",
                it.name
            ));
        }
        images.push(PurImage {
            source_id: None,
            bytes,
            ext: "png".into(),
            name: if it.name.is_empty() {
                format!("image-{}", it.id)
            } else {
                it.name
            },
            x: pl.x,
            y: pl.y,
            scale_x: pl.sx,
            scale_y: pl.sy,
            rotation: pl.rot,
            crop: pl.crop,
            z: it.z,
            grayscale: false,
            placed,
            source: String::new(),
            origin: String::new(),
            source_path: String::new(),
            opacity: 1.0,
            locked: false,
            comment: None,
            playback_state: 0,
            playback_frame: 0,
            playback_speed: 1.0,
            smooth: true,
        });
    }
    let texts = texts
        .into_iter()
        .map(|t| {
            let size = TEXT_BASE_PX * t.scale;
            let (px, py) = crate::metrics::PAD_COMFORTABLE;
            let (w, h) = crate::metrics::estimate_box(&t.text, size, false, px, py);
            // These dimensions are only an estimate: v1 has no verified note
            // box field, so do not promote them to a hard wrap on reimport.
            PurText {
                text: t.text,
                x: t.x,
                y: t.y,
                w,
                h,
                size: size as f32,
                color: t.color,
                background: t.background,
                bold: false,
                fixed_size: false,
                z: t.z,
                ..Default::default()
            }
        })
        .collect();
    Ok(PurBoard {
        version,
        images,
        texts,
        groups: vec![],
        drawings: vec![],
        scene: Default::default(),
        warnings,
    })
}

// ---------------------------------------------------------------- writer

fn put_f64(o: &mut Vec<u8>, v: f64) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn put_u32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn put_matrix(o: &mut Vec<u8>, a: &Aff) {
    for v in [a.a, a.b, 0.0, a.c, a.d, 0.0] {
        put_f64(o, v);
    }
}
fn put_color(o: &mut Vec<u8>, c: [u8; 4]) {
    o.push(1); // RGB
    for v in [c[3], c[0], c[1], c[2]] {
        o.extend_from_slice(&(v as u16 * 257).to_be_bytes());
    }
}

/// PNG bytes for an image (re-encoded when not PNG or when grayscale is baked).
fn png_for(i: &PurImage) -> Result<(Vec<u8>, u32, u32)> {
    // An upright PNG goes as is; one with an `eXIf` turn is re-encoded upright, since 1.x
    // ignores EXIF and would show it sideways.
    if !i.grayscale
        && let Some(p) = crate::probe::probe(&i.bytes)
        && p.mime == "image/png"
        && p.orientation == 1
    {
        return Ok((i.bytes.clone(), p.width, p.height));
    }
    let mut img =
        crate::probe::decode_upright(&i.bytes).with_context(|| format!("decode {}", i.name))?;
    if i.grayscale {
        img = image::DynamicImage::ImageLumaA8(img.to_luma_alpha8());
    }
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)?;
    Ok((out, img.width(), img.height()))
}

pub fn write(board: &PurBoard) -> Result<Vec<u8>> {
    // unique PNGs, each with the placements that use it
    struct Stored {
        png: Vec<u8>,
        w: f64,
        h: f64,
        uses: Vec<usize>,
        start: usize,
        end: usize,
    }
    let mut stored: Vec<Stored> = Vec::new();
    let mut by_key: HashMap<(md5::Digest, bool), usize> = HashMap::new();
    for (k, i) in board.images.iter().enumerate() {
        let key = (md5::compute(&i.bytes), i.grayscale);
        if let Some(&s) = by_key.get(&key) {
            stored[s].uses.push(k);
            continue;
        }
        let (png, w, h) = png_for(i)?;
        by_key.insert(key, stored.len());
        stored.push(Stored {
            png,
            w: w as f64,
            h: h as f64,
            uses: vec![k],
            start: 0,
            end: 0,
        });
    }
    // item ids: images first (in stored order), then texts
    let mut img_id = vec![0u32; board.images.len()];
    let mut next = 0u32;
    for s in &stored {
        for &k in &s.uses {
            img_id[k] = next;
            next += 1;
        }
    }
    let n_images = next;
    let total = n_images + board.texts.len() as u32;

    let mut o = vec![0u8; HEADER];
    let mut h = Vec::new();
    put_qstring(&mut h, "1.10");
    o[..h.len()].copy_from_slice(&h);
    o[12..14].copy_from_slice(&(total.min(u16::MAX as u32) as u16).to_be_bytes());
    o[14..16].copy_from_slice(&(n_images.min(u16::MAX as u32) as u16).to_be_bytes());
    let mut h = Vec::new();
    put_qstring(&mut h, "1.11.1");
    o[24..24 + h.len()].copy_from_slice(&h);
    o[40..44].copy_from_slice(&64u32.to_be_bytes());
    o[108..112].copy_from_slice(&total.to_be_bytes());

    for s in &mut stored {
        s.start = o.len();
        o.extend_from_slice(&s.png);
        s.end = o.len();
        let owner = img_id[s.uses[0]];
        for _ in 1..s.uses.len() {
            put_u32(&mut o, owner);
        }
    }

    // bounds for the canvas rect
    let (mut x0, mut y0, mut x1, mut y1) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for s in &stored {
        for &k in &s.uses {
            let i = &board.images[k];
            let pl = Placement::from_image(i, s.w, s.h);
            let local = Aff::translate(s.w / 2.0, s.h / 2.0).then(&pl.pix); // centred-local → world
            for (u, v) in [
                (pl.crop[0], pl.crop[1]),
                (pl.crop[2], pl.crop[3]),
                (pl.crop[0], pl.crop[3]),
                (pl.crop[2], pl.crop[1]),
            ] {
                let (x, y) = pl.pix.apply(u, v);
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
            let start = o.len();
            o.extend_from_slice(&[0; 8]);
            put_qstring(&mut o, IMAGE_ITEM);
            let name = if i.name.is_empty() { "image" } else { &i.name };
            put_qstring(&mut o, name); // source
            put_qstring(&mut o, name); // name
            put_f64(&mut o, 1.0);
            put_matrix(&mut o, &local);
            put_f64(&mut o, local.tx);
            put_f64(&mut o, local.ty);
            put_f64(&mut o, 1.0);
            put_u32(&mut o, img_id[k]);
            put_f64(&mut o, i.z);
            put_matrix(&mut o, &Aff::ID);
            put_f64(&mut o, -s.w / 2.0);
            put_f64(&mut o, -s.h / 2.0);
            put_f64(&mut o, 1.0);
            let [cx0, cy0, cx1, cy1] = pl.crop;
            let (hw, hh) = (s.w / 2.0, s.h / 2.0);
            let pts = [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1), (cx0, cy0)];
            put_u32(&mut o, pts.len() as u32);
            for (n, (u, v)) in pts.iter().enumerate() {
                put_u32(&mut o, u32::from(n != 0));
                put_f64(&mut o, u - hw);
                put_f64(&mut o, v - hh);
            }
            put_f64(&mut o, 0.0);
            put_u32(&mut o, 1);
            o.push(0);
            o.extend_from_slice(&(-1i64).to_be_bytes());
            put_u32(&mut o, 0); // text children
            let end = o.len() as u64;
            o[start..start + 8].copy_from_slice(&end.to_be_bytes());
        }
    }
    for (n, t) in board.texts.iter().enumerate() {
        let start = o.len();
        o.extend_from_slice(&[0; 8]);
        put_qstring(&mut o, TEXT_ITEM);
        put_qstring(&mut o, &t.text);
        let s = (t.size as f64 / TEXT_BASE_PX).max(1e-3);
        put_matrix(
            &mut o,
            &Aff {
                a: s,
                d: s,
                ..Aff::ID
            },
        );
        put_f64(&mut o, t.x);
        put_f64(&mut o, t.y);
        put_f64(&mut o, 1.0);
        put_u32(&mut o, n_images + n as u32);
        put_f64(&mut o, t.z);
        put_color(&mut o, t.color);
        // QColor stream padding. v1 has no verified bold representation;
        // preserve the color stream and intentionally drop bold.
        o.extend_from_slice(&[0; 2]);
        put_color(&mut o, t.background.unwrap_or([0, 0, 0, 0]));
        o.extend_from_slice(&[0; 2]);
        put_u32(&mut o, 0);
        let end = o.len() as u64;
        o[start..start + 8].copy_from_slice(&end.to_be_bytes());
        (x0, y0, x1, y1) = (x0.min(t.x), y0.min(t.y), x1.max(t.x), y1.max(t.y));
    }
    put_qstring(&mut o, "");
    let refs = o.len() as u64;
    o[16..24].copy_from_slice(&refs.to_be_bytes());
    for s in &stored {
        for (n, &k) in s.uses.iter().enumerate() {
            put_u32(&mut o, img_id[k]);
            let (a, b) = if n == 0 {
                (s.start, s.end)
            } else {
                (s.end + (n - 1) * 4, s.end + n * 4)
            };
            o.extend_from_slice(&(a as u64).to_be_bytes());
            o.extend_from_slice(&(b as u64).to_be_bytes());
        }
    }
    // canvas rect, zoom, view centre
    let m = 2000.0;
    for (k, v) in [x0 - m, y0 - m, x1 + m, y1 + m].into_iter().enumerate() {
        o[112 + k * 8..120 + k * 8].copy_from_slice(&v.to_be_bytes());
    }
    o[144..152].copy_from_slice(&1.0f64.to_be_bytes());
    o[176..184].copy_from_slice(&1.0f64.to_be_bytes());
    o[208..216].copy_from_slice(&1.0f64.to_be_bytes());
    o[216..220].copy_from_slice(&(((x0 + x1) / 2.0) as i32).to_be_bytes());
    o[220..224].copy_from_slice(&(((y0 + y1) / 2.0) as i32).to_be_bytes());
    // checksum: MD5 hex of everything after byte 108, as a UTF-16BE string body
    let sum = format!("{:x}", md5::compute(&o[108..]));
    let mut h = Vec::new();
    put_qstring(&mut h, &sum);
    o[40..108].copy_from_slice(&h);
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upright_color_png_passes_through_untouched() {
        let mut png = Vec::new();
        image::RgbImage::from_pixel(5, 3, image::Rgb([200, 10, 90]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let img = PurImage {
            source_id: None,
            bytes: png.clone(),
            ext: "png".into(),
            name: "p".into(),
            x: 0.0,
            y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            crop: None,
            z: 0.0,
            grayscale: false,
            placed: true,
            source: String::new(),
            origin: String::new(),
            source_path: String::new(),
            opacity: 1.0,
            locked: false,
            comment: None,
            playback_state: 0,
            playback_frame: 0,
            playback_speed: 1.0,
            smooth: true,
        };
        assert_eq!(png_for(&img).unwrap().0, png);
        let board = PurBoard {
            version: String::new(),
            images: vec![img],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        };
        let file = crate::write_v1_bytes(&board).unwrap();
        assert!(file.windows(png.len()).any(|w| w == png.as_slice()), "original PNG bytes in the file");
    }
}
