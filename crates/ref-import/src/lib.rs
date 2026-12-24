//! Shared legacy conversion for Web, Desktop and Mobile. Media is fetched one
//! unique resource at a time; the original container stays attached to the board.
mod drawing;
use anyhow::Result;
use ref_editor::{Group, Kind, Node, TextFormat, TextPara, TextRun};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    pub key: String,
    pub name: String,
    pub mime: String,
    pub width: f64,
    pub height: f64,
    /// Several frames under a still-image MIME (animated WebP): placed as an animated item.
    pub animated: bool,
}
#[derive(Serialize)]
pub struct Import {
    pub items: Vec<Node>,
    pub groups: BTreeMap<String, Group>,
    pub media: Vec<Media>,
    pub warnings: Vec<String>,
    pub version: String,
    pub source_id: Option<String>,
    #[serde(skip)]
    pub blobs: HashMap<String, Vec<u8>>,
}
fn rgba_color([r, g, b, a]: [u8; 4]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
}
/// Browser-independent conversion for formats that WebViews cannot display.
/// Limit both dimensions and allocation before decoding untrusted legacy media.
pub fn normalize_image(bytes: &[u8]) -> Result<Vec<u8>> {
    let format = image::guess_format(bytes)?;
    if cfg!(feature = "embed") || !matches!(format, image::ImageFormat::Tiff | image::ImageFormat::Qoi) {
        return Ok(bytes.to_vec());
    }
    let (mut rgba, premultiplied) = decode_rgba(bytes)?;
    if premultiplied {
        unpremultiply(&mut rgba);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgba).write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

/// Decode untrusted image bytes to RGBA8 within the legacy limits (32768 px a side, 32 megapixels,
/// 256 MiB). The flag is `true` when the pixels are premultiplied: a TIFF whose `ExtraSamples` says
/// associated alpha (macOS PureRef's `public.tiff`), which the decoder returns as stored.
pub fn decode_rgba(bytes: &[u8]) -> Result<(image::RgbaImage, bool)> {
    let format = image::guess_format(bytes)?;
    #[cfg(feature = "embed")]
    {
        let image = ref_pur::probe::load(bytes)?;
        return Ok((image.into_rgba8(), false));
    }
    #[cfg(not(feature = "embed"))]
    {
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode()?;
    anyhow::ensure!(
        u64::from(image.width()) * u64::from(image.height()) <= 32 * 1024 * 1024,
        "Legacy image exceeds 32 megapixels"
    );
    let premultiplied = format == image::ImageFormat::Tiff && tiff_has_associated_alpha(bytes);
    Ok((image.into_rgba8(), premultiplied))
    }
}

/// Premultiplied RGBA8 to straight alpha in place (a transparent pixel becomes transparent black).
pub fn unpremultiply(rgba: &mut image::RgbaImage) {
    for px in rgba.as_mut().chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let a32 = u32::from(a);
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a32 / 2) / a32).min(255) as u8;
            }
        }
    }
}

fn tiff_has_associated_alpha(bytes: &[u8]) -> bool {
    if bytes.len() < 8 {
        return false;
    }
    let le = match &bytes[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let s: [u8; 2] = bytes.get(o..o + 2)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(s) } else { u16::from_be_bytes(s) })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let s: [u8; 4] = bytes.get(o..o + 4)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(s) } else { u32::from_be_bytes(s) })
    };
    let u64_at = |o: usize| -> Option<u64> {
        let s: [u8; 8] = bytes.get(o..o + 8)?.try_into().ok()?;
        Some(if le { u64::from_le_bytes(s) } else { u64::from_be_bytes(s) })
    };
    let Some(magic) = u16_at(2) else { return false };
    if magic == 42 {
        let Some(ifd) = u32_at(4).map(|v| v as usize) else { return false };
        let Some(count) = u16_at(ifd).map(|v| (v as usize).min(4096)) else { return false };
        for i in 0..count {
            let entry = ifd + 2 + i * 12;
            if u16_at(entry) == Some(338) && u16_at(entry + 2) == Some(3) {
                let n = u32_at(entry + 4).unwrap_or(0);
                if n == 1 {
                    return u16_at(entry + 8) == Some(1);
                } else if n > 1 {
                    let off = u32_at(entry + 8).unwrap_or(0) as usize;
                    return u16_at(off) == Some(1);
                }
            }
        }
    } else if magic == 43 && bytes.len() >= 16 {
        let Some(ifd) = u64_at(8).and_then(|v| usize::try_from(v).ok()) else { return false };
        let Some(count) = u64_at(ifd).and_then(|v| usize::try_from(v).ok()).map(|v| v.min(4096)) else { return false };
        for i in 0..count {
            let entry = ifd + 8 + i * 20;
            if u16_at(entry) == Some(338) && u16_at(entry + 2) == Some(3) {
                let n = u64_at(entry + 4).unwrap_or(0);
                if n >= 1 && n <= 4 {
                    return u16_at(entry + 12) == Some(1);
                } else if n > 4 {
                    let off = u64_at(entry + 12).and_then(|v| usize::try_from(v).ok()).unwrap_or(0);
                    return u16_at(off) == Some(1);
                }
            }
        }
    }
    false
}
fn node(id: String) -> Node {
    serde_json::from_value(serde_json::json!({"id":id,"kind":"rectangle","x":0,"y":0,"width":240,"height":160,"rotation":0,"opacity":1,"z":0,"locked":false,"name":"Imported item","fill":"transparent","stroke":"transparent","strokeWidth":0,"text":"","fontSize":24,"points":[],"asset":null,"url":null,"comment":""})).unwrap()
}
/// Real MIME, upright natural size (EXIF/`irot` turns applied once) and whether it animates. An
/// unreadable header keeps the bytes with a 512 × 512 layout guess, since the file is still the
/// user's original.
fn probe(data: &[u8]) -> (f64, f64, &'static str, bool) {
    match ref_pur::probe::probe(data) {
        Some(p) => {
            let (w, h) = p.upright();
            (w as f64, h as f64, p.mime, p.animated)
        }
        None => (512., 512., "application/octet-stream", false),
    }
}
#[derive(Clone, Debug, Default)]
pub struct ImportStep {
    pub media_done: usize,
    pub media_total: usize,
    pub notes: usize,
    pub dropped_images: usize,
    pub warnings: Vec<String>,
}

pub fn pur(bytes: &[u8]) -> Result<Import> {
    pur_with_progress(bytes, |_| true)
}

pub fn pur_with_progress<F>(bytes: &[u8], mut on_progress: F) -> Result<Import>
where
    F: FnMut(ImportStep) -> bool,
{
    let board = ref_pur::read_bytes(bytes)?;
    let group_ids: std::collections::HashSet<_> =
        board.groups.iter().filter_map(|g| g.source_id).collect();
    let group_parents: HashMap<i64, i64> = board
        .groups
        .iter()
        .filter_map(|g| Some((g.source_id?, g.parent_id?)))
        .collect();
    let group_for = |id: Option<i64>| -> Option<String> {
        let mut current = id?;
        let mut seen = std::collections::HashSet::from([current]);
        for _ in 0..100 {
            let parent = board
                .scene
                .get(&current)
                .map(|e| e.parent_id)
                .or_else(|| group_parents.get(&current).copied())?;
            if !seen.insert(parent) {
                break;
            }
            if group_ids.contains(&parent) {
                return Some(format!("pur-group-{parent}"));
            }
            current = parent;
        }
        None
    };
    let mut imported_groups = BTreeMap::new();
    for g in &board.groups {
        let Some(id) = g.source_id else { continue };
        imported_groups.insert(
            format!("pur-group-{id}"),
            Group {
                name: g.name.clone(),
                parent: group_for(Some(id)),
                fill: g.background.and_then(|[r, g, b, a]| match a {
                    0 => None,
                    255 => Some(format!("#{r:02x}{g:02x}{b:02x}")),
                    _ => Some(rgba_color([r, g, b, a])),
                }),
                ..Default::default()
            },
        );
    }
    let media_total = board.images.len();
    let notes_total = board.texts.len();
    let mut dropped_images = 0usize;
    let mut result = Import {
        items: vec![],
        groups: imported_groups,
        media: vec![],
        warnings: board.warnings,
        version: board.version,
        source_id: None,
        blobs: HashMap::new(),
    };
    if !on_progress(ImportStep {
        media_done: 0,
        media_total,
        notes: notes_total,
        dropped_images: 0,
        warnings: result.warnings.clone(),
    }) {
        anyhow::bail!("Import cancelled");
    }
    let mut metadata = HashMap::new();
    let mut unplaced = vec![];
    let mut placed_right = 0f64;
    let mut placed_top = f64::INFINITY;
    for (index, image) in board.images.into_iter().enumerate() {
        // The embedded file is the original: keep its bytes and format (TIFF, QOI, AVIF, …);
        // hosts convert only for display.
        let key = format!("{:x}", md5::compute(&image.bytes));
        let (w, h, mime, animated) = metadata
            .entry(key.clone())
            .or_insert_with(|| {
                let (w, h, mime, animated) = probe(&image.bytes);
                (w, h, mime.to_owned(), animated)
            })
            .clone();
        let mut n = node(format!("pur-image-{index}"));
        n.kind = if mime == "image/gif" || animated {
            Kind::Gif
        } else {
            Kind::Image
        };
        n.name = image.name.clone();
        n.group = group_for(image.source_id);
        n.x = image.x;
        n.y = image.y;
        n.crop = image.crop.map(|c| c.map(f64::from));
        let c = n.crop.unwrap_or([0., 0., 1., 1.]);
        n.width = (w * c[2] * image.scale_x.abs()).max(1.);
        n.height = (h * c[3] * image.scale_y.abs()).max(1.);
        n.flip_x = image.scale_x < 0.;
        n.flip_y = image.scale_y < 0.;
        n.grayscale = image.grayscale;
        n.nearest = !image.smooth;
        n.rotation = image.rotation;
        n.opacity = image.opacity.clamp(0., 1.);
        n.z = image.z;
        n.locked = image.locked;
        n.comment = image.comment.unwrap_or_default();
        if !image.bytes.is_empty() {
            n.asset = Some(key.clone());
            if !result.blobs.contains_key(&key) {
                result.media.push(Media {
                    key: key.clone(),
                    name: image.name,
                    mime,
                    width: w,
                    height: h,
                    animated,
                });
                result.blobs.insert(key, image.bytes);
            }
        } else {
            dropped_images += 1;
            n.fill = "#343940".into(); n.show_label=true;
            if image.source_path.starts_with("https://") || image.source_path.starts_with("http://") {n.url=Some(image.source_path.clone());}
            if !image.source_path.is_empty() {
                result.warnings.push(format!(
                    "{}: linked image is missing; import its file separately. Source: {}",
                    n.name, image.source_path
                ));
            }
        }
        if image.placed {placed_right=placed_right.max(n.x+n.width);placed_top=placed_top.min(n.y);}
        else {unplaced.push(result.items.len());}
        result.items.push(n);
        if !on_progress(ImportStep {
            media_done: index + 1,
            media_total,
            notes: notes_total,
            dropped_images,
            warnings: result.warnings.clone(),
        }) {
            anyhow::bail!("Import cancelled");
        }
    }
    if !unplaced.is_empty(){
        let origin=if placed_top.is_finite(){[placed_right+400.,placed_top]}else{[0.,0.]};
        let cols=(unplaced.len() as f64).sqrt().ceil() as usize;
        let mut widths=vec![0f64;cols];let mut heights=vec![0f64;unplaced.len().div_ceil(cols)];
        for (j,&i) in unplaced.iter().enumerate(){let n=&result.items[i];widths[j%cols]=widths[j%cols].max(n.width);heights[j/cols]=heights[j/cols].max(n.height);}
        for (j,&i) in unplaced.iter().enumerate(){result.items[i].x=origin[0]+widths[..j%cols].iter().sum::<f64>()+(j%cols) as f64*40.;result.items[i].y=origin[1]+heights[..j/cols].iter().sum::<f64>()+(j/cols) as f64*40.;}
        result.warnings.push(format!("{} images with unknown layout were packed beside placed content.",unplaced.len()));
    }
    for (index, note) in board.texts.into_iter().enumerate() {
        let mut n = node(format!("pur-note-{index}"));
        n.kind = Kind::Note;
        n.name = note.text.lines().next().unwrap_or("Note").chars().take(60).collect();
        let scale = note.source_scale.unwrap_or(1.).abs().max(1e-6);
        n.text_scale = scale;
        // QSizeF axes are independent: a fixed width with auto height still wraps.
        n.text_box = match note.fixed_dimensions {
            Some([w, h]) if w > 0. => Some([w, h.max(0.)]),
            Some(_) => None,
            None => note.fixed_size.then_some([note.w / scale, note.h / scale]),
        };
        n.compact = note.compact;
        if let Some(scene) = note.source_id.and_then(|id| board.scene.get(&id)) { n.rotation = scene.world[1].atan2(scene.world[0]).to_degrees(); }
        n.group = group_for(note.source_id);
        n.x = note.x;
        n.y = note.y;
        n.width = note.w.max(1.);
        n.height = note.h.max(1.);
        n.opacity = note.opacity.clamp(0., 1.);
        n.z = note.z;
        n.locked = note.locked;
        n.fill = note
            .background
            .map(rgba_color)
            .unwrap_or_else(|| "transparent".into());
        n.text_color = Some(rgba_color(note.color));
        n.text_format = Some(TextFormat {
            padding: [
                note.padding.max(0.) / scale,
                if note.pad_y > 0. {
                    note.pad_y / scale
                } else {
                    note.padding.max(0.) / scale
                },
            ],
            runs: if note.runs.is_empty() {
                vec![TextRun {
                    len: note.text.chars().count() as u32,
                    size: (f64::from(note.size) / scale).clamp(0.1, 4096.),
                    color: rgba_color(note.color),
                    bold: note.bold,
                    italic: false,
                    underline: false,
                    strike: false,
                    font: String::new(),
                    weight: if note.bold { 700 } else { 400 },
                    spacing: 0.,
                    highlight: None,
                }]
            } else {
                note.runs
                    .iter()
                    .map(|r| TextRun {
                        len: r.len,
                        size: (f64::from(r.size) / scale).clamp(0.1, 4096.),
                        color: rgba_color(r.color),
                        bold: r.bold,
                        italic: r.italic,
                        underline: r.underline,
                        strike: r.strike,
                        font: r.font.clone(),
                        weight: r.weight,
                        spacing: f64::from(r.spacing) / scale,
                        highlight: r.highlight.map(rgba_color),
                    })
                    .collect()
            },
            paras: note
                .paras
                .iter()
                .map(|p| TextPara {
                    align: p.align,
                    top: f64::from(p.top) / scale,
                    bottom: f64::from(p.bottom) / scale,
                    indent: f64::from(p.indent) / scale,
                    line_height: f64::from(p.line_height),
                })
                .collect(),
        });
        n.text = note.text;
        n.font_size = (f64::from(note.size) / scale).clamp(0.1, 4096.);
        n.comment = note.comment.unwrap_or_default();
        result.items.push(n);
    }
    for (index, d) in board.drawings.iter().enumerate() {
        let scene = d.source_id.and_then(|id| board.scene.get(&id));
        let m = scene.map(|s| s.world).unwrap_or([1., 0., 0., 1., 0., 0.]);
        match drawing::nodes(d, m, index) {
            Ok(nodes) => {
                for mut n in nodes {
                    n.z = scene.map(|s| s.z).unwrap_or(0.);
                    n.group = group_for(d.source_id);
                    result.items.push(n);
                }
            }
            Err(e) => result.warnings.push(format!(
                "Drawing {} remains in the source attachment: {e}",
                d.name
            )),
        }
    }

    Ok(result)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use ref_pur::{PurBoard, PurPara, PurRun, PurText};

    #[test]
    fn pur_v2_roundtrip_preserves_checklist_lines_runs_paras_and_compact() {
        let text = "\u{2610} Unchecked\n\u{2611} Checked".to_string();
        let note = PurText {
            text: text.clone(),
            x: 10.,
            y: 20.,
            w: 220.,
            h: 80.,
            size: 16.,
            color: [32, 41, 54, 255],
            background: Some([254, 249, 195, 255]),
            compact: true,
            runs: vec![PurRun {
                len: text.chars().count() as u32,
                size: 16.,
                color: [32, 41, 54, 255],
                bold: false,
                italic: false,
                underline: false,
                strike: false,
                weight: 400,
                font: "IBM Plex Mono".into(),
                highlight: None,
                spacing: 0.,
            }],
            paras: vec![
                PurPara {
                    align: 0,
                    top: 4.,
                    bottom: 6.,
                    indent: 0.,
                    line_height: 1.5,
                },
                PurPara {
                    align: 0,
                    top: 4.,
                    bottom: 6.,
                    indent: 40.,
                    line_height: 1.5,
                },
            ],
            ..Default::default()
        };
        let pur_board = PurBoard {
            version: "2.0.0".into(),
            images: Vec::new(),
            texts: vec![note],
            groups: Vec::new(),
            drawings: Vec::new(),
            scene: Default::default(),
            warnings: Vec::new(),
        };
        let bytes = ref_pur::write_v2_bytes(&pur_board, &[]).expect("write v2 pur");
        let imported = pur(&bytes).expect("import v2 pur");
        let item = &imported.items[0];
        assert_eq!(item.text, "\u{2610} Unchecked\n\u{2611} Checked");
        assert!(item.compact);
        let fmt = item.text_format.as_ref().expect("text_format");
        // The checklist prefix (`☐ `) is its own default-font run once read back from the HTML list.
        assert!(fmt.runs.iter().any(|r| r.font == "IBM Plex Mono"), "{:?}", fmt.runs);
        assert_eq!(fmt.paras.len(), 2);
        assert_eq!(fmt.paras[0].line_height, 1.5);
        assert_eq!(fmt.paras[1].indent, 40.);
    }
}

#[cfg(all(target_arch = "wasm32", not(feature = "embed")))]
mod wasm {
    use super::*;
    use wasm_bindgen::prelude::*;
    #[wasm_bindgen]
    pub struct LegacyImport(Import);
    #[wasm_bindgen]
    impl LegacyImport {
        pub fn normalize_image(bytes: &[u8]) -> std::result::Result<Vec<u8>, JsValue> {
            normalize_image(bytes).map_err(|e| JsValue::from_str(&format!("{e:#}")))
        }
        pub fn pur(bytes: &[u8]) -> std::result::Result<Self, JsValue> {
            pur(bytes)
                .map(Self)
                .map_err(|e| JsValue::from_str(&format!("{e:#}")))
        }
        pub fn manifest(&self) -> String {
            serde_json::to_string(&self.0).unwrap()
        }
        pub fn take_media(&mut self, key: &str) -> std::result::Result<Vec<u8>, JsValue> {
            self.0
                .blobs
                .remove(key)
                .ok_or_else(|| JsValue::from_str("Missing imported media"))
        }
    }
}
