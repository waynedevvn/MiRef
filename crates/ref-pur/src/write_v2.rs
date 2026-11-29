//! PureRef 2.1 writer, ported from the local PureRef MCP's purlib.

use crate::geom::{Aff, Placement, put_qstring};
use crate::{PurBoard, PurRun, PurText};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// Keep every column, including the currently unused drawing/group tables:
// PureRef rejects otherwise readable databases with an incomplete schema.
const SCHEMA: &str = "
CREATE TABLE images (id INTEGER PRIMARY KEY,source_type INTEGER,origin TEXT,source TEXT,format TEXT,checksum TEXT,data BLOB,width INTEGER,height INTEGER);
CREATE TABLE metadata (id INTEGER PRIMARY KEY,scene_rect TEXT,application_version TEXT,view_transform TEXT,thumbnail BLOB,horizontal_scroll INTEGER,vertical_scroll INTEGER,last_save_path TEXT,last_load_path TEXT,last_load_checksum TEXT,saved INTEGER);
CREATE TABLE items (parent INTEGER,id INTEGER PRIMARY KEY,name TEXT,transform BLOB,sort_order BLOB,z REAL,opacity REAL,locked INTEGER,comment INTEGER);
CREATE TABLE items_images (image INTEGER,playback_speed REAL,id INTEGER PRIMARY KEY,playback_state INTEGER,image_transform BLOB,image_bounds BLOB,playback_frame INTEGER,flags INTEGER);
CREATE TABLE items_drawings (id INTEGER PRIMARY KEY,strokes BLOB);
CREATE TABLE items_notes (text_color TEXT,id INTEGER PRIMARY KEY,fixed_size TEXT,background_color TEXT,text TEXT,style INTEGER);
CREATE TABLE items_groups (id INTEGER PRIMARY KEY,background_color TEXT,lock_mode INTEGER);
";

/// Serialize a board using the local PureRef MCP's 2.1 container, SQLite schema
/// and Qt cell encoding. World-space note metrics are converted back to local
/// metrics before applying the original item scale.
pub fn write(board: &PurBoard) -> Result<Vec<u8>> {
    let empty = PurBoard {
        version: String::new(),
        images: vec![],
        texts: vec![],
        groups: vec![],
        drawings: vec![],
        scene: Default::default(),
        warnings: vec![],
    };
    let source = write_flat(&empty)?;
    crate::patch::write(&source, &empty, board)
}

fn write_flat(board: &PurBoard) -> Result<Vec<u8>> {
    let temp = TempDb::new()?;
    let mut db = Connection::open(&temp.0).context("create PureRef SQLite database")?;
    db.execute_batch(
        "PRAGMA page_size=4096; PRAGMA auto_vacuum=FULL; PRAGMA encoding='UTF-8';
        PRAGMA application_id=940753918; PRAGMA user_version=200101;",
    )?;
    db.execute_batch(SCHEMA)?;
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO metadata (id, application_version, view_transform, horizontal_scroll,
        vertical_scroll, thumbnail, saved) VALUES (0, '2.1.3', ?, 0, 0, ?, 1)",
        params![transform(Aff::ID), &[] as &[u8]],
    )?;

    // Flatten the already-world-space model but retain the shared stacking order.
    let mut ordered: Vec<(f64, bool, usize)> = board
        .images
        .iter()
        .enumerate()
        .map(|(i, v)| (v.z, true, i))
        .chain(board.texts.iter().enumerate().map(|(i, v)| (v.z, false, i)))
        .collect();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut resources: HashMap<&[u8], i64> = HashMap::new();
    let mut scene = [0.0f64; 4];
    let mut include = |x: f64, y: f64| {
        scene[0] = scene[0].min(x);
        scene[1] = scene[1].min(y);
        scene[2] = scene[2].max(x);
        scene[3] = scene[3].max(y);
    };
    for (id, &(z, is_image, index)) in ordered.iter().enumerate() {
        let id = id as i64;
        ensure!(z.is_finite(), "non-finite item stacking order");
        let (world, name) = if is_image {
            let im = &board.images[index];
            let decoded =
                image::ImageReader::new(std::io::Cursor::new(&im.bytes)).with_guessed_format()?;
            let fmt = decoded.format().context("unknown embedded image format")?;
            let (w, h) = decoded
                .into_dimensions()
                .with_context(|| format!("image dimensions: {}", im.name))?;
            let p = Placement::from_image(im, w as f64, h as f64);
            let [x0, y0, x1, y1] = p.crop;
            ensure!(x1 > x0 && y1 > y0, "empty image crop: {}", im.name);
            let resource = if let Some(&rid) = resources.get(im.bytes.as_slice()) {
                rid
            } else {
                let rid = resources.len() as i64;
                let format = match fmt {
                    image::ImageFormat::Jpeg => "JPG".into(),
                    _ => format!("{fmt:?}").to_uppercase(),
                };
                tx.execute("INSERT INTO images (id, source_type, origin, source, format, checksum, data, width, height)
                    VALUES (?, 1, ?, ?, ?, ?, ?, ?, ?)", params![rid, im.source, im.source, format,
                        format!("{:x}", md5::compute(&im.bytes)), im.bytes, w, h])?;
                resources.insert(im.bytes.as_slice(), rid);
                rid
            };
            // Match MCP: source pixels are centred in item-local coordinates;
            // the item matrix plus image matrix equals Placement.pix exactly.
            let image_matrix = Aff::translate(-(w as f64) / 2.0, -(h as f64) / 2.0);
            let world = Aff::translate(w as f64 / 2.0, h as f64 / 2.0).then(&p.pix);
            let bounds = [
                x0 - w as f64 / 2.0,
                y0 - h as f64 / 2.0,
                x1 - w as f64 / 2.0,
                y1 - h as f64 / 2.0,
            ];
            tx.execute("INSERT INTO items_images (image, playback_speed, id, playback_state,
                image_transform, image_bounds, playback_frame, flags) VALUES (?, 1.0, ?, 0, ?, ?, 0, ?)",
                params![resource, id, transform(image_matrix), rect_path(bounds), 1 | if im.grayscale { 2 } else { 0 }])?;
            for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                let (x, y) = p.pix.apply(x, y);
                include(x, y);
            }
            (world, Some(im.name.as_str()))
        } else {
            let note = &board.texts[index];
            let k = note.source_scale.unwrap_or(1.0);
            ensure!(k.is_finite() && k > 0.0, "invalid note source scale {k}");
            ensure!(
                [note.x, note.y, note.w, note.h]
                    .iter()
                    .all(|v| v.is_finite()),
                "non-finite note geometry"
            );
            let size = if note.fixed_size {
                [note.w / k, note.h / k]
            } else {
                [-1.0, -1.0]
            };
            let background = note
                .background
                .map(argb)
                .unwrap_or_else(|| "#00000000".into());
            tx.execute("INSERT INTO items_notes (text_color, id, fixed_size, background_color, text, style)
                VALUES (?, ?, ?, ?, ?, ?)", params![argb(note.color), id, doubles(22, &size),
                    background, note_html(note, k), i64::from(note.compact)])?;
            include(note.x, note.y);
            include(note.x + note.w, note.y + note.h);
            (
                Aff::from_parts(k, k, 0.0, note.x + note.w / 2.0, note.y + note.h / 2.0),
                None,
            )
        };
        ensure!(
            [world.a, world.b, world.c, world.d, world.tx, world.ty]
                .iter()
                .all(|v| v.is_finite()),
            "non-finite image transform"
        );
        tx.execute("INSERT INTO items (parent, id, name, transform, sort_order, z, opacity, locked, comment)
            VALUES (-1, ?, ?, ?, ?, ?, 1.0, 0, NULL)", params![id, name, transform(world), rational(id+1), z])?;
    }
    tx.execute(
        "UPDATE metadata SET scene_rect=? WHERE id=0",
        params![doubles(
            20,
            &[scene[0], scene[1], scene[2] - scene[0], scene[3] - scene[1]]
        )],
    )?;
    tx.commit()?;
    db.execute_batch("VACUUM")?;
    drop(db);
    wrap(&std::fs::read(&temp.0).context("read PureRef SQLite database")?)
}

// rusqlite's serialize feature is not enabled in this workspace. A private,
// uniquely-created file matches purlib's temporary-file SQLite I/O fallback.
pub(crate) struct TempDb(pub(crate) PathBuf);
impl TempDb {
    pub(crate) fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "miref-write-v2-{}-{now}-{}.sqlite",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(_) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).context("create temporary PureRef database"),
            }
        }
    }
}
impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn wrap(db: &[u8]) -> Result<Vec<u8>> {
    let mut prefix = vec![];
    put_qstring(&mut prefix, "2.1");
    prefix.extend_from_slice(&0u32.to_be_bytes());
    prefix.extend_from_slice(&(db.len() as u64).to_be_bytes());
    put_qstring(&mut prefix, "2.1.3");
    let h = prefix.len() + 68 + 4; // QString(32 hex chars) + empty QByteArray
    ensure!(h <= db.len(), "PureRef header larger than database");
    let mut tail = vec![0; 4];
    tail.extend_from_slice(&db[h..]);
    tail.extend_from_slice(&db[..h]);
    put_qstring(&mut prefix, &format!("{:x}", md5::compute(&tail)));
    prefix.extend_from_slice(&tail);
    Ok(prefix)
}

fn variant(ty: u32, name: Option<&str>, payload: &[u8]) -> String {
    let mut raw = ty.to_be_bytes().to_vec();
    raw.push(0);
    if let Some(name) = name {
        raw.extend_from_slice(&((name.len() + 1) as u32).to_be_bytes());
        raw.extend_from_slice(name.as_bytes());
        raw.push(0);
    }
    raw.extend_from_slice(payload);
    // Not UTF-8 byte reinterpretation: each byte becomes one Latin-1 code point.
    raw.into_iter().map(char::from).collect()
}
pub(crate) fn doubles(ty: u32, values: &[f64]) -> String {
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
    variant(ty, None, &raw)
}
pub(crate) fn transform(m: Aff) -> String {
    doubles(80, &[m.a, m.b, 0.0, m.c, m.d, 0.0, m.tx, m.ty, 1.0])
}
pub(crate) fn rational(n: i64) -> String {
    let mut raw = vec![];
    for v in [n as u64, 1] {
        let count = if v == 0 {
            0u64
        } else if v <= u32::MAX as u64 {
            1
        } else {
            2
        };
        raw.extend_from_slice(&(u32::from(v != 0)).to_be_bytes());
        raw.extend_from_slice(&count.to_be_bytes());
        for i in 0..count {
            raw.extend_from_slice(&((v >> (32 * i)) as u32).to_be_bytes());
        }
    }
    variant(1024, Some("BigRational"), &raw)
}
pub(crate) fn rect_path([x0, y0, x1, y1]: [f64; 4]) -> String {
    let mut raw = 5u32.to_be_bytes().to_vec();
    for (i, (x, y)) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]
        .iter()
        .enumerate()
    {
        raw.extend_from_slice(&u32::from(i != 0).to_be_bytes());
        raw.extend_from_slice(&x.to_be_bytes());
        raw.extend_from_slice(&y.to_be_bytes());
    }
    raw.extend_from_slice(&[0; 8]); // last move index, fill rule
    variant(1024, Some("QPainterPath"), &raw)
}
pub(crate) fn argb([r, g, b, a]: [u8; 4]) -> String {
    format!("#{a:02x}{r:02x}{g:02x}{b:02x}")
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
fn run_css(r: &PurRun, k: f64) -> String {
    let weight = if r.weight == 0 {
        if r.bold { 700 } else { 400 }
    } else {
        r.weight
    };
    let family = if r.font.is_empty() {
        "Open Sans"
    } else {
        &r.font
    };
    let decoration = match (r.underline, r.strike) {
        (true, true) => "underline line-through",
        (true, false) => "underline",
        (false, true) => "line-through",
        _ => "none",
    };
    format!(
        "font-family:'{}';font-size:{}px;font-weight:{};font-style:{};text-decoration:{};color:{};letter-spacing:{}px;background-color:{};",
        escape(family),
        r.size as f64 / k,
        weight,
        if r.italic { "italic" } else { "normal" },
        decoration,
        argb(r.color),
        r.spacing as f64 / k,
        argb(r.highlight.unwrap_or([0; 4]))
    )
}
pub(crate) fn note_html(note: &PurText, k: f64) -> String {
    let fallback = PurRun {
        size: note.size,
        color: note.color,
        bold: note.bold,
        ..Default::default()
    };
    let mut html = format!(
        "<html><head><meta name=\"qrichtext\" content=\"1\" /><meta charset=\"utf-8\" /><style type=\"text/css\">p, li {{ white-space: pre-wrap; }}</style></head><body style=\"{}\">",
        run_css(&fallback, k)
    );
    let mut runs = note.runs.iter();
    let mut active = runs.next();
    let mut remaining = active.map_or(0, |r| r.len);
    for (i, line) in note.text.split('\n').enumerate() {
        let p = note.paras.get(i).cloned().unwrap_or_default();
        let align = match p.align {
            1 => "center",
            2 => "right",
            3 => "justify",
            _ => "left",
        };
        // Character styles belong on spans, never blocks: Qt propagates a
        // block's underline/highlight to the whole line despite span resets.
        html.push_str(&format!("<p style=\"margin-top:{}px;margin-bottom:{}px;margin-left:{}px;margin-right:0px;text-indent:0px;text-align:{};{}{}\">",
            p.top as f64/k, p.bottom as f64/k, p.indent as f64/k, align,
            if line.is_empty() { "-qt-paragraph-type:empty;" } else { "" },
            if p.line_height > 0.0 { format!("line-height:{}%;", p.line_height as f64*100.0) } else { String::new() }));
        // Consume the separator in the run stream as well (lengths are chars,
        // not UTF-8 bytes or UTF-16 units).
        let mut span_style: Option<&PurRun> = None;
        for c in line.chars().chain(std::iter::once('\n')) {
            while remaining == 0 && active.is_some() {
                active = runs.next();
                remaining = active.map_or(0, |r| r.len);
            }
            let style = active.unwrap_or(&fallback);
            if c != '\n' {
                if span_style != Some(style) {
                    if span_style.is_some() {
                        html.push_str("</span>");
                    }
                    html.push_str(&format!("<span style=\"{}\">", run_css(style, k)));
                    span_style = Some(style);
                }
                html.push_str(&escape(&c.to_string()));
            }
            remaining = remaining.saturating_sub(1);
        }
        if span_style.is_some() {
            html.push_str("</span>");
        }
        if line.is_empty() {
            html.push_str("<br />");
        }
        html.push_str("</p>");
    }
    html.push_str("</body></html>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PurImage, PurPara, PurRun, PurText};

    fn board() -> PurBoard {
        PurBoard {
            version: String::new(),
            images: vec![],
            texts: vec![],
            groups: vec![],
            drawings: vec![],
            scene: Default::default(),
            warnings: vec![],
        }
    }

    #[test]
    fn empty_board_is_v2_with_verified_checksum() {
        let bytes = write(&board()).unwrap();
        let (version, p) = crate::geom::qstring(&bytes, 0).unwrap();
        assert_eq!(version, "2.1");
        let n = crate::geom::u64_at(&bytes, p + 4).unwrap() as usize;
        let (app, p) = crate::geom::qstring(&bytes, p + 12).unwrap();
        assert_eq!(app, "2.1.3");
        let (checksum, p) = crate::geom::qstring(&bytes, p).unwrap();
        assert_eq!(checksum, format!("{:x}", md5::compute(&bytes[p..])));
        assert_eq!(bytes.len(), n + p + 4);
        assert_eq!(&bytes[n..n + 16], b"SQLite format 3\0");
        let back = crate::read_bytes(&bytes).unwrap();
        assert!(back.images.is_empty() && back.texts.is_empty());
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
    }

    fn rich_note() -> PurText {
        PurText {
            text: "Bold & Việt\nItalic <note>".into(),
            x: 30.0,
            y: 40.0,
            w: 640.0,
            h: 240.0,
            size: 36.0,
            color: [230, 210, 190, 255],
            background: Some([25, 45, 65, 220]),
            fixed_size: true,
            source_scale: Some(2.0),
            compact: true,
            runs: vec![
                PurRun {
                    len: 12,
                    size: 48.0,
                    color: [255, 80, 40, 255],
                    bold: true,
                    weight: 700,
                    font: "Open Sans".into(),
                    underline: true,
                    highlight: Some([80, 50, 20, 255]),
                    spacing: 1.0,
                    ..Default::default()
                },
                PurRun {
                    len: 13,
                    size: 36.0,
                    color: [100, 230, 200, 255],
                    weight: 400,
                    font: "Open Sans".into(),
                    italic: true,
                    strike: true,
                    ..Default::default()
                },
            ],
            paras: vec![
                PurPara {
                    align: 1,
                    top: 4.0,
                    bottom: 6.0,
                    indent: 8.0,
                    line_height: 1.25,
                },
                PurPara {
                    align: 2,
                    top: 2.0,
                    bottom: 0.0,
                    indent: 0.0,
                    line_height: 0.0,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn rich_note_roundtrip_preserves_local_scale_and_styles() {
        let note = rich_note();
        let mut input = board();
        input.texts.push(note.clone());
        let bytes = write(&input).unwrap();
        let back = crate::read_bytes(&bytes).unwrap();
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        let t = &back.texts[0];
        assert_eq!(t.text, note.text);
        assert_eq!((t.x, t.y, t.w, t.h), (note.x, note.y, note.w, note.h));
        assert_eq!(t.source_scale, note.source_scale);
        assert_eq!(
            (t.compact, t.fixed_size, t.background),
            (true, true, note.background)
        );
        assert_eq!(t.paras, note.paras);
        // Newline character formatting is normalized to the paragraph base;
        // compare every visible glyph (run boundaries may coalesce in Qt).
        let glyphs = |text: &PurText| {
            let mut chars = text.text.chars();
            let mut out = vec![];
            for r in &text.runs {
                for _ in 0..r.len {
                    if let Some(c) = chars.next()
                        && c != '\n'
                    {
                        out.push((
                            c,
                            PurRun {
                                len: 1,
                                ..r.clone()
                            },
                        ));
                    }
                }
            }
            out
        };
        assert_eq!(glyphs(t), glyphs(&note));
    }

    #[test]
    fn image_bytes_crop_mirror_rotation_grayscale_and_order_roundtrip() {
        let mut png = vec![];
        image::RgbImage::from_pixel(80, 40, image::Rgb([230, 70, 30]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let image = PurImage {
            source_id: None,
            bytes: png.clone(),
            ext: "png".into(),
            name: "cropped".into(),
            x: -80.0,
            y: 20.0,
            scale_x: -2.0,
            scale_y: 1.5,
            rotation: 35.0,
            crop: Some([0.25, 0.0, 0.5, 0.75]),
            z: 1.0,
            grayscale: true,
            placed: true,
            source: "/source/Việt.png".into(),
            origin: "/source/Việt.png".into(),
            source_path: "/source/Việt.png".into(),
            opacity: 1.0,
            locked: false,
            comment: None,
            playback_state: 0,
            playback_frame: 0,
            playback_speed: 1.0,
            smooth: true,
        };
        let mut input = board();
        input.images = vec![
            image.clone(),
            PurImage {
                name: "copy".into(),
                z: 3.0,
                ..image.clone()
            },
        ];
        input.texts.push(PurText {
            text: "between".into(),
            z: 2.0,
            ..rich_note()
        });
        let bytes = write(&input).unwrap();
        let temp = database(&bytes);
        let db = Connection::open(&temp.0).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM images", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            db.query_row("SELECT typeof(transform) FROM items LIMIT 1", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "text"
        );
        let back = crate::read_bytes(&bytes).unwrap();
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);
        assert_eq!(back.images.len(), 2);
        for im in &back.images {
            assert_eq!(im.bytes, png);
            assert_eq!(im.crop, image.crop);
            assert_eq!(im.source, image.source);
            assert!(im.grayscale && im.placed);
            for (a, b) in [
                (im.x, image.x),
                (im.y, image.y),
                (im.scale_x, image.scale_x),
                (im.scale_y, image.scale_y),
                (im.rotation, image.rotation),
            ] {
                assert!((a - b).abs() < 1e-9, "{a} != {b}");
            }
        }
        assert!(back.images[0].z < back.texts[0].z && back.texts[0].z < back.images[1].z);
        if let Some(path) = std::env::var_os("MIREF_V2_IMAGE_TEST_OUTPUT") {
            std::fs::write(path, &bytes).unwrap();
        }
    }

    #[test]
    fn auto_size_and_transparent_background_stay_explicit() {
        let mut input = board();
        input.texts.push(PurText {
            text: "Natural".into(),
            fixed_size: false,
            source_scale: None,
            background: None,
            ..rich_note()
        });
        let back = crate::read_bytes(&write(&input).unwrap()).unwrap();
        assert!(!back.texts[0].fixed_size);
        assert_eq!(back.texts[0].background, None);
        let t = &back.texts[0];
        assert_eq!((t.x + t.w / 2.0, t.y + t.h / 2.0), (350.0, 160.0));
    }

    fn database(bytes: &[u8]) -> TempDb {
        let (_, p) = crate::geom::qstring(bytes, 0).unwrap();
        let n = crate::geom::u64_at(bytes, p + 4).unwrap() as usize;
        let h = bytes.len() - n;
        let mut raw = bytes[n..].to_vec();
        raw.extend_from_slice(&bytes[h..n]);
        let temp = TempDb::new().unwrap();
        std::fs::write(&temp.0, raw).unwrap();
        temp
    }

    #[test]
    fn blank_lines_non_bmp_and_literal_markup_survive() {
        let mut input = board();
        input.texts.push(PurText {
            text: "🙂 & <tag>\n\n  spaces".into(),
            runs: vec![],
            paras: vec![],
            source_scale: Some(0.5),
            ..rich_note()
        });
        let back = crate::read_bytes(&write(&input).unwrap()).unwrap();
        assert_eq!(back.texts[0].text, input.texts[0].text);
        assert_eq!(back.texts[0].paras.len(), 3);
        assert_eq!(back.texts[0].size, input.texts[0].size);
        // The current shared HTML reader trims trailing whitespace. Check
        // the serialized HTML directly rather than hiding that reader limit.
        input.texts[0].text.push('\n');
        let bytes = write(&input).unwrap();
        let temp = database(&bytes);
        let db = Connection::open(&temp.0).unwrap();
        let html: String = db
            .query_row("SELECT text FROM items_notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(html.matches("<p style=").count(), 4);
        assert_eq!(html.matches("-qt-paragraph-type:empty;").count(), 2);
    }

    #[test]
    fn invalid_source_scales_are_errors_not_corrupt_files() {
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut input = board();
            input.texts.push(PurText {
                source_scale: Some(scale),
                ..rich_note()
            });
            assert!(
                write(&input)
                    .unwrap_err()
                    .to_string()
                    .contains("source scale")
            );
        }
    }
}
