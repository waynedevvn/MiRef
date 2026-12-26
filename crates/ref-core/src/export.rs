//! Board and selection export: SVG, PNG render requests, `.mir` bundles, folders and media zips.
use crate::doc::Board;
use crate::i18n::{tr, trf};
#[cfg(feature = "cpu-export")]
use crate::{camera, color, text};
use crate::{Core, Effect, library, media};
use anyhow::{Context, Result, ensure};
#[cfg(feature = "cpu-export")]
use base64::Engine;
#[cfg(feature = "cpu-export")]
use ref_editor::{Command, Editor, ImageAdjust, ShapeKind, StrokeStyle};
use ref_editor::{Kind, Node};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "cpu-export")]
use std::fmt::Write as _;
#[cfg(feature = "cpu-export")]
use std::io::{Cursor, Write};
#[cfg(feature = "cpu-export")]
use zip::write::SimpleFileOptions;
#[cfg(feature = "cpu-export")]
use zip::{CompressionMethod, ZipWriter};

#[cfg(feature = "cpu-export")]
const MAX_SVG_MEDIA_BYTES: usize = 64 * 1024 * 1024;
/// Fixed uniform world-space padding around exported PNG content.
pub const PNG_PADDING: f64 = 8.0;

// Check each binding, including same-hash twins, before any output is emitted.
#[cfg(feature = "cpu-export")]
pub(crate) fn linked_originals<'a>(
    core: &Core, board: Option<&str>, items: impl IntoIterator<Item = &'a Node>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut originals = BTreeMap::new();
    let mut errors = Vec::new();
    for item in items {
        let Some(link) = item.linked_image.as_ref().filter(|link| {
            item.asset.as_deref() == Some(link.for_asset.as_str())
        }) else { continue };
        match crate::linked_images::require_original(core, board.unwrap_or_default(), item) {
            Ok(bytes) => { originals.entry(link.for_asset.clone()).or_insert(bytes); }
            Err(error) => errors.push(error.to_string()),
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(originals)
}

fn read_output_original(core: &Core, item: &Node) -> Result<Vec<u8>> {
    read_stored_original(core, item).map(portable)
}

/// A stored picture as other programs open it.
fn portable(bytes: Vec<u8>) -> Vec<u8> {
    #[cfg(all(feature = "cpu-export", not(target_arch = "wasm32")))]
    let bytes = crate::pack::portable(bytes);
    bytes
}

fn read_stored_original(core: &Core, item: &Node) -> Result<Vec<u8>> {
    let hash = item.asset.as_deref().context(tr("Original image file is unavailable."))?;
    if !core.caps.media_bytes {
        anyhow::bail!("{}", tr("Original image file is unavailable."));
    }
    if let Some(board) = core.board_id.as_deref() {
        let result = crate::linked_images::require_original(core, board, item);
        if item.linked_image.as_ref().is_some_and(|link| link.for_asset == hash) {
            return result;
        }
        return result.map_err(|_| anyhow::anyhow!(tr("Original image file is unavailable.").into_owned()));
    }
    let bytes = library::blob(core, hash).context(tr("Original image file is unavailable."))?;
    ensure!(blake3::hash(&bytes).to_hex().as_str() == hash, "{}", tr("Original image file is unavailable."));
    Ok(bytes)
}

/// Decode an original for CPU export: the `image` formats as before, plus AVIF and SVG through
/// `ref-pur`'s pure-Rust decoders on desktop (upright, bounded).
#[cfg(feature = "cpu-export")]
fn decode_source(bytes: &[u8]) -> Result<image::DynamicImage> {
    // Crops and masks are normalized to the upright image (asset sizes are upright), so EXIF turns apply once here.
    let decoded = (|| -> image::ImageResult<image::DynamicImage> {
        let mut decoder = ref_pur::probe::decoder(bytes)?;
        let orientation = image::ImageDecoder::orientation(&mut decoder).unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut decoded = image::DynamicImage::from_decoder(decoder)?;
        decoded.apply_orientation(orientation);
        Ok(decoded)
    })();
    #[cfg(not(target_arch = "wasm32"))]
    let decoded = decoded.or_else(|e| ref_pur::decode::upright_any(bytes, 16384).map_err(|_| e));
    Ok(decoded?)
}

/// Sanitize a board title into a safe base filename matching Studio's export naming rules.
pub fn safe_title(title: &str, max_len: usize) -> String {
    let cleaned: String = title
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-'))
        .collect();
    let trimmed: String = cleaned.trim().chars().take(max_len).collect();
    if trimmed.is_empty() { "Board".into() } else { trimmed }
}

#[cfg(feature = "cpu-export")]
fn safe_entry_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    let clipped: String = trimmed.chars().take(120).collect();
    if clipped.trim().is_empty() { "media".into() } else { clipped }
}

/// Sanitize a filename (preserving its extension when safe) for OS save dialogs.
pub fn safe_filename_with_ext(name: &str, fallback: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    let clipped: String = trimmed.chars().take(160).collect();
    if clipped.trim().is_empty() {
        fallback.into()
    } else if windows_reserved_stem(&clipped) {
        // `con.png`, `NUL.txt`, `com1` … name devices on Windows and can not be saved there.
        format!("_{clipped}")
    } else {
        clipped
    }
}

/// Whether the part of `name` before its first `.` is a Windows device name (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM1`–`COM9`, `LPT1`–`LPT9`), compared case-insensitively.
fn windows_reserved_stem(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

#[cfg(feature = "cpu-export")]
fn missing_blob_notice(warnings: &[String]) -> Option<Effect> {
    if warnings.is_empty() {
        return None;
    }
    let count = warnings.len();
    let detail = warnings.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
    let suffix = if count > 3 {
        let more = (count - 3).to_string();
        format!(" {}", trf("(+{count} more)", &[("count", &more)]))
    } else {
        String::new()
    };
    let n = count.to_string();
    let msg = if count == 1 {
        trf("Exported with 1 missing media item skipped: {detail}", &[("detail", &detail)])
    } else {
        trf(
            "Exported with {count} missing media items skipped: {detail}{suffix}",
            &[("count", &n), ("detail", &detail), ("suffix", &suffix)],
        )
    };
    Some(Effect::Notice(msg))
}

fn is_container(kind: Kind) -> bool {
    matches!(kind, Kind::Frame | Kind::Page)
}

fn item_bounds(it: &Node) -> [f64; 4] {
    let (s, c) = it.rotation.to_radians().sin_cos();
    let w = (it.width * c).abs() + (it.height * s).abs();
    let h = (it.width * s).abs() + (it.height * c).abs();
    let x = it.x + (it.width - w) / 2.0;
    let y = it.y + (it.height - h) / 2.0;
    [x, y, x + w, y + h]
}

fn contains(container: &Node, child: &Node) -> bool {
    if container.id == child.id {
        return false;
    }
    let a = item_bounds(container);
    let b = item_bounds(child);
    let cx = (b[0] + b[2]) / 2.0;
    let cy = (b[1] + b[3]) / 2.0;
    cx >= a[0] && cx <= a[2] && cy >= a[1] && cy <= a[3]
}

/// Resolve the visible items targeted by an export: the selection (plus items inside selected frames/pages),
/// or the whole board when nothing is selected, sorted in ascending z order.
pub fn target_items(board: &Board, selection: &[String]) -> Vec<Node> {
    let all: Vec<&Node> = board.items().into_iter().filter(|it| !it.hidden).collect();
    let mut out: Vec<Node> = if selection.is_empty() {
        all.into_iter().cloned().collect()
    } else {
        let selected: Vec<&Node> = selection
            .iter()
            .filter_map(|id| board.get(id))
            .filter(|it| !it.hidden)
            .collect();
        let containers: Vec<&Node> = selected.iter().copied().filter(|it| is_container(it.kind)).collect();
        let mut ids: BTreeSet<String> = selected.iter().map(|it| it.id.clone()).collect();
        let mut items: Vec<Node> = selected.into_iter().cloned().collect();
        if !containers.is_empty() {
            for it in all {
                if !ids.contains(&it.id) && containers.iter().any(|c| contains(c, it)) {
                    ids.insert(it.id.clone());
                    items.push(it.clone());
                }
            }
        }
        items
    };
    out.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
    out
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn resolve_connectors(items: &[Node]) -> Vec<Node> {
    let by_id: BTreeMap<&str, &Node> = items.iter().map(|it| (it.id.as_str(), it)).collect();
    items
        .iter()
        .map(|it| {
            if it.kind != Kind::Connector {
                return it.clone();
            }
            let from = it.start_binding.as_deref().and_then(|id| by_id.get(id).copied());
            let to = it.end_binding.as_deref().and_then(|id| by_id.get(id).copied());
            crate::markup::resolve_connector_node(it, from, to, crate::markup::CONNECTOR_GAP_PX)
        })
        .collect()
}

const SHADOW_OFFSET: [f64; 2] = [6.0, 8.0];

/// One item as an SVG `<g>`: string work only, so shells without the CPU rasterizer (the web embed) have it too.
pub(crate) mod svg_item {
use super::*;
use crate::text;
use ref_editor::{ShapeKind, StrokeStyle};
use std::fmt::Write as _;
const SVG_SHADOW_COLOR: &str = "rgba(0,0,0,0.15)";

fn svg_paths_d(paths: &[Vec<[f32; 2]>], closed: bool, offset: [f64; 2]) -> String {
    let mut d = String::new();
    for pts in paths {
        if pts.len() < 2 {
            continue;
        }
        if !d.is_empty() {
            d.push(' ');
        }
        for (i, p) in pts.iter().enumerate() {
            if i > 0 {
                d.push(' ');
            }
            let cmd = if i == 0 { 'M' } else { 'L' };
            let _ = write!(d, "{cmd}{} {}", f64::from(p[0]) + offset[0], f64::from(p[1]) + offset[1]);
        }
        if closed {
            d.push('Z');
        }
    }
    d
}

fn svg_heads(body: &mut String, heads: &[crate::heads::HeadShape], stroke: &str, width: f64, offset: [f64; 2], opacity: f64) {
    let [ox, oy] = offset;
    for head in heads {
        let _ = match head {
            crate::heads::HeadShape::Dot(c, r) => write!(
                body,
                "<circle cx=\"{}\" cy=\"{}\" r=\"{r}\" fill=\"{stroke}\" opacity=\"{opacity}\"/>",
                c[0] + ox,
                c[1] + oy
            ),
            crate::heads::HeadShape::Open(p) => write!(
                body,
                "<path d=\"M{} {} L{} {} L{} {}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{width}\" \
                 stroke-linecap=\"round\" stroke-linejoin=\"round\" opacity=\"{opacity}\"/>",
                p[0][0] + ox, p[0][1] + oy, p[1][0] + ox, p[1][1] + oy, p[2][0] + ox, p[2][1] + oy
            ),
            crate::heads::HeadShape::Bar(p) => write!(
                body,
                "<path d=\"M{} {} L{} {}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{width}\" stroke-linecap=\"round\" opacity=\"{opacity}\"/>",
                p[0][0] + ox, p[0][1] + oy, p[1][0] + ox, p[1][1] + oy
            ),
        };
    }
}

fn svg_rich_text(body: &mut String, it: &Node, fit: bool) {
    let laid = text::layout(it);
    let mut inner = String::new();
    for frag in &laid.fragments {
        let Some(run) = laid.runs.get(frag.run) else { continue };
        if let Some(hi) = &run.highlight {
            let _ = write!(
                inner,
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\"/>",
                frag.x,
                frag.y,
                frag.width,
                run.size * 1.4,
                escape_xml(hi)
            );
        }
        let weight = text::weight_of(run);
        let font_style = if run.italic { "italic" } else { "normal" };
        let deco = match (run.underline, run.strike) {
            (true, true) => "underline line-through",
            (true, false) => "underline",
            (false, true) => "line-through",
            (false, false) => "none",
        };
        let font = if run.font.is_empty() { "Open Sans" } else { run.font.as_str() };
        let length = if fit && frag.width > 0.0 { format!(" textLength=\"{:.2}\" lengthAdjust=\"spacingAndGlyphs\"", frag.width) } else { String::new() };
        let _ = write!(
            inner,
            "<text x=\"{}\" y=\"{}\" font-family=\"{}, sans-serif\" font-size=\"{}\" \
             font-weight=\"{weight}\" font-style=\"{font_style}\" letter-spacing=\"{}\" \
             text-decoration=\"{deco}\" fill=\"{}\"{length} xml:space=\"preserve\">{}</text>",
            frag.x,
            frag.baseline,
            escape_xml(font),
            run.size,
            run.spacing,
            escape_xml(&run.color),
            escape_xml(&frag.text)
        );
    }
    let scale = if it.text_scale > 0.0 { it.text_scale } else { 1.0 };
    let _ = write!(body, "<g transform=\"scale({scale})\">{inner}</g>");
}

pub(crate) fn svg_node(it: &Node, href: Option<&str>) -> String {
    svg_node_fitted(it, href, false)
}

/// `fit`: every run states its width (`textLength`), so a reader without the board's fonts keeps the layout.
pub(crate) fn svg_node_fitted(it: &Node, href: Option<&str>, fit: bool) -> String {
    let text_bg = it.kind == Kind::Note || (it.kind == Kind::Text && it.text_color.is_some());
    let fill = if it.fill == "transparent" || (it.kind == Kind::Text && !text_bg) {
        "none"
    } else {
        it.fill.as_str()
    };
    let stroke = if it.stroke == "transparent" { "none" } else { it.stroke.as_str() };
    let style = format!(
        "fill=\"{}\" stroke=\"{}\" stroke-width=\"{}\"", escape_xml(fill), escape_xml(stroke), it.stroke_width,
    );
    let mut body = String::new();

    match it.kind {
        Kind::Rectangle | Kind::Ellipse => {
            let shape_kind = crate::markup::resolved_shape(it);
            let outline = crate::markup::shape_outline(it);
            let stroke_w = it.stroke_width.max(0.0);
            let has_fill = fill != "none";
            let has_stroke = stroke != "none" && stroke_w > 0.0;
            let expanded = if has_stroke && it.stroke_style != StrokeStyle::Solid {
                crate::markup::expand_stroke_style(&outline, it.stroke_style, stroke_w as f32, &it.id, true)
            } else {
                Vec::new()
            };
            if it.shadow {
                if shape_kind == ShapeKind::Ellipse && it.stroke_style == StrokeStyle::Solid {
                    let (cx, cy, rx, ry) = (it.width * 0.5 + SHADOW_OFFSET[0], it.height * 0.5 + SHADOW_OFFSET[1], it.width * 0.5, it.height * 0.5);
                    if has_fill {
                        let _ = write!(body, "<ellipse cx=\"{cx}\" cy=\"{cy}\" rx=\"{rx}\" ry=\"{ry}\" fill=\"{SVG_SHADOW_COLOR}\" stroke=\"none\"/>");
                    } else if has_stroke {
                        let _ = write!(body, "<ellipse cx=\"{cx}\" cy=\"{cy}\" rx=\"{rx}\" ry=\"{ry}\" fill=\"none\" stroke=\"{SVG_SHADOW_COLOR}\" stroke-width=\"{stroke_w}\"/>");
                    }
                } else if has_fill {
                    let d = svg_paths_d(&outline, true, SHADOW_OFFSET);
                    if !d.is_empty() {
                        let _ = write!(body, "<path d=\"{d}\" fill=\"{SVG_SHADOW_COLOR}\" stroke=\"none\"/>");
                    }
                } else if has_stroke {
                    let d = if it.stroke_style == StrokeStyle::Solid {
                        svg_paths_d(&outline, true, SHADOW_OFFSET)
                    } else {
                        svg_paths_d(&expanded, false, SHADOW_OFFSET)
                    };
                    if !d.is_empty() {
                        let _ = write!(
                            body,
                            "<path d=\"{d}\" fill=\"none\" stroke=\"{SVG_SHADOW_COLOR}\" stroke-width=\"{stroke_w}\" \
                             stroke-linecap=\"round\" stroke-linejoin=\"round\"/>"
                        );
                    }
                }
            }
            if shape_kind == ShapeKind::Ellipse && it.stroke_style == StrokeStyle::Solid {
                let _ = write!(
                    body,
                    "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" {style}/>",
                    it.width / 2.0,
                    it.height / 2.0,
                    it.width / 2.0,
                    it.height / 2.0
                );
            } else if it.stroke_style == StrokeStyle::Solid {
                let d = svg_paths_d(&outline, true, [0.0, 0.0]);
                if !d.is_empty() {
                    let _ = write!(body, "<path d=\"{d}\" {style} stroke-linecap=\"round\" stroke-linejoin=\"round\"/>");
                }
            } else {
                if has_fill {
                    let d = svg_paths_d(&outline, true, [0.0, 0.0]);
                    if !d.is_empty() {
                        let _ = write!(body, "<path d=\"{d}\" fill=\"{}\" stroke=\"none\"/>", escape_xml(fill));
                    }
                }
                if has_stroke {
                    let d = svg_paths_d(&expanded, false, [0.0, 0.0]);
                    if !d.is_empty() {
                        let _ = write!(
                            body,
                            "<path d=\"{d}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{stroke_w}\" \
                             stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
                            escape_xml(stroke)
                        );
                    }
                }
            }
            if !it.text.is_empty() {
                svg_rich_text(&mut body, it, fit);
            }
        }
        Kind::Path | Kind::Connector => {
            if let Some((rgb, alpha)) = crate::markup::path_ink(it) {
                let raw = vec![it.points.iter().map(|p| [p[0] as f32, p[1] as f32]).collect()];
                let stroke_paths = crate::markup::expand_stroke_style(
                    &raw, it.stroke_style, it.stroke_width as f32, &it.id, it.is_closed_path(),
                );
                let heads = crate::heads::shapes(it);
                let contours = crate::markup::path_fill_contours(it, &stroke_paths);
                let stroke = format!("#{rgb:06x}");
                if it.shadow {
                    if (it.highlighter || it.ink.is_some()) && !contours.is_empty() {
                        let d = svg_paths_d(&contours, true, SHADOW_OFFSET);
                        let _ = write!(body, "<path d=\"{d}\" fill=\"{SVG_SHADOW_COLOR}\" fill-rule=\"nonzero\" stroke=\"none\"/>");
                    } else {
                        let d = svg_paths_d(&stroke_paths, false, SHADOW_OFFSET);
                        if !d.is_empty() {
                            let _ = write!(
                                body,
                                "<path d=\"{d}\" fill=\"none\" stroke=\"{SVG_SHADOW_COLOR}\" stroke-width=\"{}\" \
                                 stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
                                it.stroke_width
                            );
                        }
                    }
                    svg_heads(&mut body, &heads, SVG_SHADOW_COLOR, it.stroke_width, SHADOW_OFFSET, 1.0);
                }
                if contours.is_empty() {
                    let d = svg_paths_d(&stroke_paths, false, [0.0, 0.0]);
                    if !d.is_empty() {
                        let _ = write!(
                            body,
                            "<path d=\"{d}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{}\" \
                             stroke-linecap=\"round\" stroke-linejoin=\"round\" opacity=\"{alpha}\"/>",
                            it.stroke_width
                        );
                    }
                } else {
                    let d = svg_paths_d(&contours, true, [0.0, 0.0]);
                    let _ = write!(body, "<path d=\"{d}\" fill=\"{stroke}\" fill-rule=\"nonzero\" stroke=\"none\" opacity=\"{alpha}\"/>");
                }
                svg_heads(&mut body, &heads, &stroke, it.stroke_width, [0.0, 0.0], alpha);
            }
        }
        Kind::Image | Kind::Gif | Kind::Video => {
            if let Some(href) = href {
                let c = it.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
                let cw = c[2].max(1e-6);
                let ch = c[3].max(1e-6);
                let w = it.width / cw;
                let h = it.height / ch;
                let clip = escape_xml(&format!("clip-{}", it.id));
                let tx = if it.flip_x { it.width } else { 0.0 };
                let ty = if it.flip_y { it.height } else { 0.0 };
                let sx = if it.flip_x { -1 } else { 1 };
                let sy = if it.flip_y { -1 } else { 1 };
                let filter = if it.grayscale { " style=\"filter:grayscale(1)\"" } else { "" };
                let clip_shape = match it.crop_shape {
                    ref_editor::CropShape::Ellipse => format!("<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\"/>", it.width / 2.0, it.height / 2.0, it.width / 2.0, it.height / 2.0),
                    ref_editor::CropShape::Lasso => {
                        let points = it.crop_mask.as_deref().unwrap_or(&[]).iter().map(|p| format!("{},{}", p[0] * it.width, p[1] * it.height)).collect::<Vec<_>>().join(" ");
                        if points.is_empty() { format!("<rect width=\"{}\" height=\"{}\"/>", it.width, it.height) } else { format!("<polygon points=\"{points}\"/>") }
                    }
                    ref_editor::CropShape::Rect => format!("<rect width=\"{}\" height=\"{}\"/>", it.width, it.height),
                };
                let _ = write!(
                    body,
                    "<defs><clipPath id=\"{clip}\">{clip_shape}</clipPath></defs>\
                     <g><g transform=\"translate({tx} {ty}) scale({sx} {sy})\" clip-path=\"url(#{clip})\">\
                     <image x=\"{}\" y=\"{}\" width=\"{w}\" height=\"{h}\" preserveAspectRatio=\"none\" \
                     href=\"{}\"{filter}/></g></g>",
                    -c[0] * w,
                    -c[1] * h,
                    escape_xml(href)
                );
            } else {
                let _ = write!(body, "<rect width=\"{}\" height=\"{}\" {style}/>", it.width, it.height);
            }
        }
        Kind::Text | Kind::Note => {
            if text_bg {
                let rx = if it.compact { 4.0 * it.text_scale.max(1e-6) } else { 0.0 };
                let _ = write!(body, "<rect width=\"{}\" height=\"{}\" rx=\"{rx}\" {style}/>", it.width, it.height);
            }
            svg_rich_text(&mut body, it, fit);
        }
        Kind::Table => {
            if let Some(tbl) = &it.table {
                let rows_h: f64 = tbl.heights.iter().sum();
                let title_h = if !it.name.is_empty() && it.height > rows_h + 4.0 {
                    (it.height - rows_h).min(32.0)
                } else {
                    0.0
                };
                if title_h > 0.0 {
                    let _ = write!(
                        body,
                        "<rect width=\"{}\" height=\"{}\" rx=\"6\" {style}/>\
                         <text x=\"10\" y=\"{}\" font-family=\"Open Sans, sans-serif\" font-size=\"{}\" \
                         font-weight=\"700\" fill=\"#f3f5fa\">{}</text>",
                        it.width,
                        it.height,
                        it.font_size + 3.0,
                        it.font_size,
                        escape_xml(&it.name)
                    );
                }
                let mut y = title_h;
                for (r, row) in tbl.rows.iter().enumerate() {
                    let h = tbl.heights.get(r).copied().unwrap_or(36.0);
                    let mut x = 0.0;
                    for (c, cell) in row.iter().enumerate() {
                        let w = tbl.columns.get(c).copied().unwrap_or(120.0);
                        let hdr = (tbl.header_row && r == 0) || (tbl.header_col && c == 0);
                        let bg = cell.fill.as_deref().unwrap_or(if hdr { "#eef2f7" } else { "#ffffff" });
                        let _ = write!(
                            body,
                            "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" fill=\"{}\" stroke=\"#cfd6e2\"/>",
                            escape_xml(bg)
                        );
                        if !cell.text.is_empty() {
                            let weight = if hdr { "600" } else { "400" };
                            for (j, line) in cell.text.lines().enumerate() {
                                let _ = write!(
                                    body,
                                    "<text x=\"{}\" y=\"{}\" font-family=\"Open Sans, sans-serif\" \
                                     font-size=\"{}\" font-weight=\"{weight}\" fill=\"#202936\">{}</text>",
                                    x + 8.0,
                                    y + 8.0 + it.font_size + j as f64 * it.font_size * 1.4,
                                    it.font_size,
                                    escape_xml(line)
                                );
                            }
                        }
                        x += w;
                    }
                    y += h;
                }
            }
        }
        Kind::Sticker => {
            let label = it.sticker.as_deref().unwrap_or("sticker");
            let accent = crate::theme::format_hex_rgb(crate::theme::ACCENT);
            let _ = write!(
                body,
                "<rect width=\"{}\" height=\"{}\" rx=\"12\" fill=\"#2d2925\" stroke=\"{}\" stroke-width=\"2\"/>\
                 <text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"Open Sans, sans-serif\" \
                 font-size=\"16\" fill=\"#f6f1e9\">{}</text>",
                it.width,
                it.height,
                accent,
                it.width / 2.0,
                it.height / 2.0 + 6.0,
                escape_xml(label)
            );
        }
        Kind::Frame | Kind::Page | Kind::Swatch | Kind::Chip | Kind::Embed => {
            let rx = if it.rounded {
                12.0
            } else if it.compact {
                4.0 * it.text_scale.max(1e-6)
            } else if it.kind == Kind::Chip {
                it.height / 2.0
            } else {
                0.0
            };
            let _ = write!(body, "<rect width=\"{}\" height=\"{}\" rx=\"{rx}\" {style}/>", it.width, it.height);
        }
    }

    if matches!(it.kind, Kind::Frame | Kind::Page | Kind::Video | Kind::Gif | Kind::Embed | Kind::Swatch | Kind::Chip) {
        let label = match it.kind {
            Kind::Chip => it.text.clone(),
            Kind::Swatch => format!("{} {}", it.name, it.fill.to_ascii_uppercase()),
            _ => it.name.clone(),
        };
        if !label.trim().is_empty() {
            // a screen of a layout (compact) carries its title at the size it has on the canvas
            let title = if it.kind == Kind::Frame && it.compact { it.text_scale.max(1e-6) } else { 1.0 };
            let y = match it.kind {
                Kind::Frame | Kind::Page => -8.0 * title,
                Kind::Swatch => it.height - 40.0,
                _ => 28.0,
            };
            let size = if it.kind == Kind::Chip { it.font_size } else { 14.0 * title };
            let color = it.text_color.as_deref().unwrap_or("#202936");
            let _ = write!(
                body,
                "<text x=\"12\" y=\"{y}\" font-family=\"Open Sans, sans-serif\" font-size=\"{size}\" \
                 fill=\"{}\">{}</text>",
                escape_xml(color),
                escape_xml(&label)
            );
        }
        if matches!(it.kind, Kind::Frame | Kind::Page) && !it.text.is_empty() {
            let _ = write!(
                body,
                "<text x=\"12\" y=\"24\" font-family=\"Open Sans, sans-serif\" font-size=\"14\" \
                 fill=\"#596679\">{}</text>",
                escape_xml(&it.text)
            );
        }
    }

    if let Some(url) = it.url.as_deref() && media::validate_http_url(url).is_ok() {
        body = format!("<a href=\"{}\">{body}</a>", escape_xml(url));
    }

    format!(
        "<g transform=\"translate({} {}) rotate({} {} {})\" opacity=\"{}\"><title>{}</title>{body}</g>",
        it.x,
        it.y,
        it.rotation,
        it.width / 2.0,
        it.height / 2.0,
        it.opacity,
        escape_xml(&it.name)
    )
}
}

#[cfg(feature = "cpu-export")]
mod cpu_svg {
use super::*;
pub(super) use super::svg_item::svg_node;
pub(super) fn adjust_source(image: &mut image::RgbaImage, adjust: &ImageAdjust, crop: Option<[f64; 4]>) {
    let (width, height) = image.dimensions();
    if let Some(crop) = crop.filter(|_| adjust.sharpness.abs() > 1e-4) {
        color::apply_image_adjust_rgba_in_crop(image.as_mut(), width, height, adjust, crop);
    } else {
        color::apply_image_adjust_rgba(image.as_mut(), width, height, adjust);
    }
}

pub(super) fn svg_sharpen_crop_key(it: &Node) -> Option<[u64; 4]> {
    // Sharpness depends on the crop rectangle even for identical source pixels.
    it.crop.filter(|_| it.adjust.is_some_and(|a| a.sharpness.abs() > 1e-4))
        .map(|crop| crop.map(f64::to_bits))
}

/// Build standalone SVG XML text for visible `items`, embedding local raster blobs as data URLs.
pub fn build_svg(core: &Core, items: &[Node]) -> Result<String> {
    let originals = linked_originals(core, core.board_id.as_deref(), items.iter().filter(|item| !item.hidden))?;
    build_svg_with_originals(core, items, &originals)
}

#[cfg(feature = "cpu-export")]
pub(super) fn build_svg_with_originals(
    core: &Core, items: &[Node], originals: &BTreeMap<String, Vec<u8>>,
) -> Result<String> {
    let visible: Vec<Node> = items.iter().filter(|it| !it.hidden).cloned().collect();
    ensure!(!visible.is_empty(), "{}", tr("Add something to the board before exporting."));
    let resolved = resolve_connectors(&visible);
    let refs: Vec<&Node> = resolved.iter().collect();
    let ext = camera::extent(&refs).context(tr("Add something to the board before exporting."))?;
    let x = ext[0] - 24.0;
    let y = ext[1] - 40.0;
    let w = (ext[2] - ext[0]) + 48.0;
    let h = (ext[3] - ext[1]) + 64.0;

    let mut data_urls = BTreeMap::new();
    let mut media_bytes = 0usize;
    let mut nodes_svg = String::new();

    for it in &resolved {
        let mut href: Option<String> = if it.kind == Kind::Image {
            it.url.as_deref().and_then(|u| media::validate_http_url(u).ok())
        } else {
            None
        };
        if let Some(asset_id) = it.asset.as_deref() {
            let blob_id = if matches!(it.kind, Kind::Gif | Kind::Video) {
                core.library
                    .assets
                    .get(asset_id)
                    .and_then(|a| a.poster.as_deref())
                    .or(Some(asset_id))
            } else {
                Some(asset_id)
            };
            if let Some(id) = blob_id {
                let adjust = it.adjust.filter(|adjust| !adjust.is_identity());
                let key = (id.to_owned(), it.adjust_key(), svg_sharpen_crop_key(it));
                if let std::collections::btree_map::Entry::Vacant(entry) = data_urls.entry(key.clone())
                    && let Some(mut bytes) = originals.get(id).cloned().or_else(|| library::blob(core, id)).map(super::portable)
                {
                    let original_mime = super::output_mime(core.library.assets.get(id), Some(&bytes));
                    // The SVG `<image>` stretches its href to the upright item size: an EXIF-turned original
                    // or a format SVG viewers cannot show (QOI, HEIC, TIFF, …) is embedded as an upright PNG.
                    let svg_safe = matches!(
                        original_mime.as_str(),
                        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/svg+xml"
                    );
                    let turned = ref_pur::probe::probe(&bytes).is_some_and(|p| p.orientation > 1);
                    let mime = if adjust.is_some() || !svg_safe || turned {
                        // Check the input before decoding and the embedded result after encoding.
                        ensure!(
                            media_bytes.saturating_add(bytes.len()) <= MAX_SVG_MEDIA_BYTES,
                            "{}",
                            tr("SVG media exceeds 64 MiB. Export a smaller selection or save the board instead.")
                        );
                        match decode_source(&bytes) {
                            Ok(decoded) => {
                                let mut image = decoded.into_rgba8();
                                if let Some(adjust) = adjust {
                                    cpu_svg::adjust_source(&mut image, &adjust, it.crop);
                                }
                                let mut encoded = Cursor::new(Vec::new());
                                image.write_to(&mut encoded, image::ImageFormat::Png)?;
                                bytes = encoded.into_inner();
                                "image/png".to_owned()
                            }
                            Err(e) if adjust.is_some() => return Err(e),
                            // No decoder here (HEIC without a platform codec): embed the original as it is.
                            Err(_) => original_mime,
                        }
                    } else {
                        original_mime
                    };
                    media_bytes = media_bytes.saturating_add(bytes.len());
                    ensure!(
                        media_bytes <= MAX_SVG_MEDIA_BYTES,
                        "{}",
                        tr("SVG media exceeds 64 MiB. Export a smaller selection or save the board instead.")
                    );
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    entry.insert(format!("data:{mime};base64,{b64}"));
                }
                if let Some(url) = data_urls.get(&key) {
                    href = Some(url.clone());
                }
            }
        }
        nodes_svg.push_str(&svg_node(it, href.as_deref()));
    }

    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{x} {y} {w} {h}\" shape-rendering=\"geometricPrecision\">\
         <desc>MiRef board. Video and GIF use poster frames. Linked assets require their source.</desc>\
         {nodes_svg}</svg>"
    ))
}

/// Export the selection (or whole board when nothing is selected) as `<title>.svg`.
pub fn export_svg(core: &Core) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else {
        return vec![Effect::Error(tr("No board is open.").into_owned())];
    };
    let items = target_items(board, &core.selection);
    match build_svg(core, &items) {
        Ok(svg) => {
            let ext = "svg";
            vec![Effect::SaveFile {
                name: format!("{}.{ext}", safe_title(board.title(), 100)),
                bytes: svg.into_bytes(),
            }]
        }
        Err(err) => vec![Effect::Error(err.to_string())],
    }
}
}

#[cfg(feature = "cpu-export")]
pub use cpu_svg::{build_svg, export_svg};

#[cfg(not(feature = "cpu-export"))]
pub fn export_svg(_core: &Core) -> Vec<Effect> { Vec::new() }

fn content_extent(items: &[&Node]) -> Option<[f64; 4]> {
    crate::camera::extent_with_headings(items, |item| {
        if matches!(item.kind, Kind::Page | Kind::Frame) && !item.name.trim().is_empty() {
            28.0 * item.text_scale
        } else {
            0.0
        }
    })
}

/// World rect and scale shared by Export selection as PNG and the rich clipboard copy.
fn selection_rect(items: &[Node]) -> Option<([f64; 4], f64)> {
    let resolved = resolve_connectors(items);
    let refs: Vec<&Node> = resolved.iter().collect();
    let ext = content_extent(&refs)?;
    let pad = PNG_PADDING;
    let rect = [
        ext[0] - pad,
        ext[1] - pad,
        (ext[2] - ext[0]) + pad * 2.0,
        (ext[3] - ext[1]) + pad * 2.0,
    ];
    let scale = 2.0f64
        .min(8192.0 / rect[2].max(rect[3]).max(1.0))
        .min((16_000_000.0 / (rect[2] * rect[3]).max(1.0)).sqrt());
    Some((rect, scale))
}

/// The selection's render request (same rect and 2x cap as Export selection as PNG).
pub(crate) fn selection_render(core: &Core) -> Option<crate::PngRequest> {
    let board = core.board.as_ref()?;
    let items = target_items(board, &core.selection);
    if items.is_empty() { return None; }
    let (rect, scale) = selection_rect(&items)?;
    let has_hidden = board.items().iter().any(|it| it.hidden);
    let ids = if core.selection.is_empty() && !has_hidden {
        Vec::new()
    } else {
        items.into_iter().map(|it| it.id).collect()
    };
    Some(crate::PngRequest { rect, scale, items: ids })
}

/// Ask the shell renderer to rasterize the selection (or whole board) into `<title>.png`.
pub fn export_png(core: &Core) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else {
        return vec![Effect::Error(tr("No board is open.").into_owned())];
    };
    let items = target_items(board, &core.selection);
    if items.is_empty() {
        return vec![Effect::Error(tr("Add something to the board before exporting.").into_owned())];
    }
    let Some((rect, scale)) = selection_rect(&items) else {
        return vec![Effect::Error(tr("Add something to the board before exporting.").into_owned())];
    };
    let has_hidden = board.items().iter().any(|it| it.hidden);
    let ids = if core.selection.is_empty() && !has_hidden {
        Vec::new()
    } else {
        items.into_iter().map(|it| it.id).collect()
    };
    let name = if core.selection.is_empty() {
        format!("{}.png", safe_title(board.title(), 100))
    } else {
        format!("{} selection.png", safe_title(board.title(), 90))
    };
    #[cfg(feature = "cpu-export")]
    if let Some(result) = linked_selection_png(core, &crate::PngRequest { rect, scale, items: ids.clone() }) {
        return match result {
            Ok(bytes) => vec![Effect::SaveFile { name, bytes }],
            Err(error) => vec![Effect::Error(error.to_string())],
        };
    }
    vec![Effect::RenderPng {
        name,
        rect,
        scale,
        items: ids,
    }]
}

fn mime_to_ext(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/avif" => Some("avif"),
        "image/bmp" | "image/x-ms-bmp" => Some("bmp"),
        "image/tiff" => Some("tiff"),
        "image/qoi" => Some("qoi"),
        "image/svg+xml" => Some("svg"),
        _ => None,
    }
}

fn ext_matches_mime(ext: &str, mime: &str) -> bool {
    let ext = ext.to_ascii_lowercase();
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => ext == "png",
        "image/jpeg" | "image/jpg" => matches!(ext.as_str(), "jpg" | "jpeg"),
        "image/webp" => ext == "webp",
        "image/gif" => ext == "gif",
        "image/avif" => ext == "avif",
        "image/bmp" | "image/x-ms-bmp" => ext == "bmp",
        "image/tiff" => matches!(ext.as_str(), "tif" | "tiff"),
        "image/qoi" => ext == "qoi",
        "image/svg+xml" => ext == "svg",
        _ => false,
    }
}

fn safe_ext(name: &str) -> Option<&str> {
    let (_, ext) = name.rsplit_once('.')?;
    (!ext.is_empty() && ext.len() <= 6 && ext.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(ext)
}

fn url_filename(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let rest = trimmed.split_once("://").map_or(trimmed, |(_, r)| r);
    let path_only = rest.split(['?', '#']).next().unwrap_or("");
    let (_, path) = path_only.split_once('/')?;
    let seg = path.trim_end_matches('/').rsplit('/').next()?.trim();
    if seg.is_empty() {
        return None;
    }
    let mut bytes = Vec::with_capacity(seg.len());
    let raw = seg.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            bytes.push(val);
            i += 3;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).unwrap_or_else(|_| seg.to_owned());
    let cleaned = decoded.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// Full-frame normalized crop.
const FULL_CROP: [f64; 4] = [0.0, 0.0, 1.0, 1.0];

/// Pixel edits of one image item, captured when an output is requested. Crop and lasso mask are normalized to the
/// upright source; [`edit_snapshot`] returns `None` when the item shows its source unchanged.
#[derive(Clone, Debug, PartialEq)]
pub struct EditSnapshot {
    /// Normalized `[x, y, width, height]` crop of the upright source.
    pub crop: [f64; 4],
    /// Crop outline.
    pub shape: ref_editor::CropShape,
    /// Lasso polygon in normalized crop coordinates (only for [`ref_editor::CropShape::Lasso`]).
    pub mask: Option<Vec<[f64; 2]>>,
    /// Mirror horizontally.
    pub flip_x: bool,
    /// Mirror vertically.
    pub flip_y: bool,
    /// Average RGB into gray.
    pub grayscale: bool,
    /// Non-identity Adjust Color settings.
    pub adjust: Option<ref_editor::ImageAdjust>,
}

/// The edits an output of `item` must apply, or `None` when the original file may pass through untouched.
///
/// Board layout (position, size, rotation), scene opacity and sampling never count: they describe placement.
pub fn edit_snapshot(item: &Node) -> Option<EditSnapshot> {
    let crop = item.crop.unwrap_or(FULL_CROP);
    let full = crop.iter().zip(FULL_CROP).all(|(a, b)| (a - b).abs() < 1e-9);
    let adjust = item.adjust.filter(|adjust| !adjust.is_identity());
    let shaped = match item.crop_shape {
        ref_editor::CropShape::Rect => false,
        ref_editor::CropShape::Ellipse => true,
        ref_editor::CropShape::Lasso => item.crop_mask.is_some(),
    };
    if full && !shaped && !item.flip_x && !item.flip_y && !item.grayscale && adjust.is_none() {
        return None;
    }
    Some(EditSnapshot {
        crop,
        shape: item.crop_shape,
        mask: (item.crop_shape == ref_editor::CropShape::Lasso).then(|| item.crop_mask.clone()).flatten(),
        flip_x: item.flip_x,
        flip_y: item.flip_y,
        grayscale: item.grayscale,
        adjust,
    })
}

/// Where a shell delivers [`Effect::ImageOutputs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputTarget {
    /// Save each file (browser download).
    Download,
    /// Put the one image on the clipboard.
    Clipboard,
}

/// `Event::FileFailed` purpose a shell uses to report how [`Effect::ImageOutputs`] went. The message is a
/// code: `"<failed>"` (that many could not be delivered), `"<failed>/<total>"` (a download batch finished),
/// or [`OUTPUT_COPIED_AS_PNG`].
pub const OUTPUT_FAILED: &str = "image-output";
/// `OUTPUT_FAILED` message: "Copy image" put a PNG rendition of a non-PNG original on the clipboard
/// (the browser cannot write the original's type).
pub const OUTPUT_COPIED_AS_PNG: &str = "png";

/// Tell the user how a shell's per-image outputs went: what was saved, what could not be delivered (their
/// originals were not reachable), or that a copy is a PNG rendition.
pub(crate) fn output_failed(message: &str) -> Vec<Effect> {
    let message = message.trim();
    if message == OUTPUT_COPIED_AS_PNG {
        return vec![
            Effect::Notice(tr("Copied as PNG. Use Save original… for the original file.").into_owned()),
            Effect::View,
        ];
    }
    let (failed, total) = match message.split_once('/') {
        Some((f, t)) => (f.trim().parse::<usize>().unwrap_or(0), t.trim().parse::<usize>().ok()),
        None => (message.parse::<usize>().unwrap_or(1), None),
    };
    let mut effects = Vec::new();
    if let Some(total) = total
        && total > failed
    {
        effects.push(Effect::Notice(exported_notice(total - failed)));
    }
    if failed > 0 || total.is_none() {
        let text = if failed <= 1 && total.is_none_or(|t| t <= 1) {
            tr("Original image file is unavailable.").into_owned()
        } else {
            trf("Skipped {count} images without a source file", &[("count", &failed.to_string())])
        };
        effects.push(Effect::Error(text));
    }
    effects.push(Effect::View);
    effects
}

/// "Exported 1 image" / "Exported {count} images", translated.
fn exported_notice(count: usize) -> String {
    if count == 1 {
        tr("Exported 1 image").into_owned()
    } else {
        trf("Exported {count} images", &[("count", &count.to_string())])
    }
}

/// One per-image output a shell resolves from its own blob store (web keeps media bytes out of the core).
#[derive(Clone, Debug, PartialEq)]
pub struct ImageOutput {
    /// Board the blob belongs to.
    pub board: String,
    /// Blob to read: the original, or the source frame the edits apply to (a GIF's poster).
    pub hash: String,
    /// Sniffed MIME of that blob.
    pub mime: String,
    /// File name with the extension of what is written (`.png` when `edit` is set).
    pub name: String,
    /// `None`: deliver the blob's exact bytes. `Some`: render a PNG at the crop's source resolution.
    pub edit: Option<EditSnapshot>,
}

fn single_image_item(core: &Core) -> Result<(&Node, Option<&library::Asset>)> {
    let board = core.board.as_ref().context(tr("No board is open."))?;
    let [id] = core.selection.as_slice() else {
        anyhow::bail!("{}", tr("Select a single image or GIF."));
    };
    let item = board.get(id).context(tr("Select a single image or GIF."))?;
    ensure!(matches!(item.kind, Kind::Image | Kind::Gif), "{}", tr("Select a single image or GIF."));
    let asset_id = item.asset.as_deref().context(tr("Original image file is unavailable."))?;
    Ok((item, core.library.assets.get(asset_id)))
}

/// The MIME type a picture leaves the board with: the sniffed one of `bytes`, else the catalog's.
fn output_mime(asset: Option<&library::Asset>, bytes: Option<&[u8]>) -> String {
    let sniffed = bytes.map(|b| library::sniff_mime_and_dims(b).0).filter(|m| m != "application/octet-stream");
    sniffed.or_else(|| asset.map(|a| library::file_mime(&a.mime).to_owned()).filter(|m| !m.is_empty()))
        .unwrap_or_else(|| "application/octet-stream".to_owned())
}

fn image_save_name(item: &Node, asset: Option<&library::Asset>, mime: &str) -> String {
    let asset_name = asset.map(|a| a.name.trim()).filter(|s| !s.is_empty());
    let raw_candidate = if !item.name.trim().is_empty() {
        item.name.trim().to_owned()
    } else if let Some(from_url) = item.url.as_deref().and_then(url_filename) {
        from_url
    } else if let Some(aname) = asset_name {
        aname.to_owned()
    } else {
        "image".to_owned()
    };
    let sanitized = safe_filename_with_ext(&raw_candidate, "image");
    let orig_ext = asset_name
        .and_then(safe_ext)
        .filter(|e| ext_matches_mime(e, mime))
        .map(|e| e.to_ascii_lowercase())
        .or_else(|| mime_to_ext(mime).map(str::to_owned))
        .or_else(|| asset_name.and_then(safe_ext).map(|e| e.to_ascii_lowercase()))
        .unwrap_or_else(|| if item.kind == Kind::Gif { "gif".into() } else { "png".into() });
    if let Some(existing) = safe_ext(&sanitized) {
        if ext_matches_mime(existing, mime) {
            return sanitized;
        }
        let lower = existing.to_ascii_lowercase();
        let replaceable = media::MEDIA_EXTENSIONS.contains(&lower.as_str())
            || matches!(lower.as_str(), "svg" | "php" | "html" | "htm" | "aspx" | "bin" | "tmp");
        if replaceable {
            let stem = &sanitized[..sanitized.len() - existing.len() - 1];
            let stem = if stem.trim().is_empty() { "image" } else { stem };
            return format!("{stem}.{orig_ext}");
        }
    }
    format!("{sanitized}.{orig_ext}")
}

/// "Save image as…" of an edited image keeps the item/source file name with a `.png` extension.
fn image_png_save_name(item: &Node, asset: Option<&library::Asset>, mime: &str) -> String {
    let original = image_save_name(item, asset, mime);
    let stem = original.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(&original);
    format!("{}.png", if stem.trim().is_empty() { "image" } else { stem })
}

/// The one identity-vs-edited decision behind Save image as…, Copy image, Export each and `Cmd/Ctrl+C`:
/// an unedited item passes its original through, an edited one becomes a PNG of its upright source.
pub fn image_output(core: &Core, item: &Node) -> Result<ImageOutput> {
    ensure!(crate::transform::is_image(item), "{}", tr("Select a single image or GIF."));
    let asset_id = item.asset.as_deref().context(tr("Original image file is unavailable."))?;
    let asset = core.library.assets.get(asset_id);
    let board = core.board_id.clone().unwrap_or_default();
    let mime = output_mime(asset, None);
    Ok(match edit_snapshot(item) {
        None => ImageOutput { board, hash: asset_id.to_owned(), name: image_save_name(item, asset, &mime), mime, edit: None },
        Some(edit) => {
            let source = if matches!(item.kind, Kind::Gif | Kind::Video) {
                asset.and_then(|a| a.poster.as_deref()).unwrap_or(asset_id)
            } else {
                asset_id
            };
            let source_mime = output_mime(core.library.assets.get(source), None);
            ImageOutput {
                board,
                hash: source.to_owned(),
                mime: source_mime,
                name: image_png_save_name(item, asset, &mime),
                edit: Some(edit),
            }
        }
    })
}

/// "Save original…" always names the original file, edits or not.
fn original_output(core: &Core, item: &Node) -> Result<ImageOutput> {
    let asset_id = item.asset.as_deref().context(tr("Original image file is unavailable."))?;
    let asset = core.library.assets.get(asset_id);
    let mime = output_mime(asset, None);
    Ok(ImageOutput {
        board: core.board_id.clone().unwrap_or_default(),
        hash: asset_id.to_owned(),
        name: image_save_name(item, asset, &mime),
        mime,
        edit: None,
    })
}

/// Bytes of one per-image output on desktop: the verified original (sniffed MIME and matching name), or the
/// edited PNG at the crop's source resolution. Returns `(name, mime, bytes)`.
#[cfg(feature = "cpu-export")]
pub fn image_output_bytes(core: &Core, item: &Node) -> Result<(String, String, Vec<u8>)> {
    let out = image_output(core, item)?;
    let asset = item.asset.as_deref().and_then(|id| core.library.assets.get(id));
    match out.edit {
        None => {
            let bytes = read_output_original(core, item)?;
            let mime = output_mime(asset, Some(&bytes));
            Ok((image_save_name(item, asset, &mime), mime, bytes))
        }
        Some(_) => {
            let png = processed_image(core, item).and_then(|image| png_bytes(&image))?;
            Ok((out.name, "image/png".to_owned(), png))
        }
    }
}

/// Largest image a clipboard compatibility rendition is decoded for (a 32-bit bitmap of it is 160 MB).
#[cfg(feature = "cpu-export")]
pub const MAX_COMPAT_PIXELS: u64 = 40_000_000;

/// Upright PNG rendition of an encoded non-PNG image for clipboard readers that only take PNG or bitmaps (Paint,
/// chat apps). `None` when it cannot be decoded here (HEIC) or is larger than [`MAX_COMPAT_PIXELS`]; the exact
/// bytes still go on the clipboard. Run it off the UI thread.
#[cfg(feature = "cpu-export")]
pub fn compat_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let (_, w, h) = library::probe_media(bytes)?;
    if w * h > MAX_COMPAT_PIXELS as f64 {
        return None;
    }
    png_bytes(&decode_source(bytes).ok()?.into_rgba8()).ok()
}

/// World rect and 2x-capped scale for one image item (no outer padding): the shell's fallback render.
fn single_image_render(item: &Node) -> Option<crate::PngRequest> {
    let b = item_bounds(item);
    let w = (b[2] - b[0]).max(1.0);
    let h = (b[3] - b[1]).max(1.0);
    let rect = [b[0], b[1], w, h];
    let scale = 2.0f64
        .min(8192.0 / w.max(h).max(1.0))
        .min((16_000_000.0 / (w * h).max(1.0)).sqrt());
    Some(crate::PngRequest { rect, scale, items: vec![item.id.clone()] })
}

/// Save the single selected image: its original when unedited, else a PNG with crop, mask, flip and adjustments.
#[cfg(feature = "cpu-export")]
pub fn save_image_as(core: &Core) -> Vec<Effect> {
    if !core.caps.media_bytes {
        return match single_image_item(core).and_then(|(item, _)| image_output(core, item)) {
            Ok(out) => vec![Effect::ImageOutputs { target: OutputTarget::Download, text: String::new(), items: vec![out], fallback: None }],
            Err(err) => vec![Effect::Error(err.to_string())],
        };
    }
    match single_image_item(core).and_then(|(item, _)| image_output_bytes(core, item)) {
        Ok((name, _, bytes)) => vec![Effect::SaveFile { name, bytes }],
        Err(err) => vec![Effect::Error(err.to_string())],
    }
}

/// Web: the shell reads the blob from its own store (and renders edits in a worker).
#[cfg(not(feature = "cpu-export"))]
pub fn save_image_as(core: &Core) -> Vec<Effect> {
    match single_image_item(core).and_then(|(item, _)| image_output(core, item)) {
        Ok(out) => vec![Effect::ImageOutputs { target: OutputTarget::Download, text: String::new(), items: vec![out], fallback: None }],
        Err(err) => vec![Effect::Error(err.to_string())],
    }
}

/// Save the single selected image or GIF using its untouched source blob bytes and file extension.
pub fn save_original(core: &Core) -> Vec<Effect> {
    let result = single_image_item(core).and_then(|(item, asset)| {
        if !core.caps.media_bytes {
            return original_output(core, item).map(|out| Effect::ImageOutputs {
                target: OutputTarget::Download, text: String::new(), items: vec![out], fallback: None,
            });
        }
        let bytes = read_output_original(core, item)?;
        let name = image_save_name(item, asset, &output_mime(asset, Some(&bytes)));
        Ok(Effect::SaveFile { name, bytes })
    });
    match result {
        Ok(effect) => vec![effect],
        Err(err) => vec![Effect::Error(err.to_string())],
    }
}

/// Copy the single selected image or GIF: its original file when unedited, else the edited PNG.
#[cfg(feature = "cpu-export")]
pub fn copy_image(core: &Core) -> Vec<Effect> {
    if !core.caps.media_bytes {
        return match single_image_item(core).and_then(|(item, _)| image_output(core, item).map(|out| (item, out))) {
            Ok((item, out)) => vec![Effect::ImageOutputs { target: OutputTarget::Clipboard, text: String::new(), items: vec![out], fallback: single_image_render(item) }],
            Err(err) => vec![Effect::Error(err.to_string())],
        };
    }
    match single_image_item(core).and_then(|(item, _)| image_output_bytes(core, item)) {
        Ok((_, mime, bytes)) => vec![Effect::CopyImage { bytes, mime, text: String::new() }],
        Err(err) => vec![Effect::Error(err.to_string())],
    }
}

/// Web: the shell writes the original (or the worker's edited PNG) inside the clipboard gesture.
#[cfg(not(feature = "cpu-export"))]
pub fn copy_image(core: &Core) -> Vec<Effect> {
    match single_image_item(core).and_then(|(item, _)| image_output(core, item).map(|out| (item, out))) {
        Ok((item, out)) => vec![Effect::ImageOutputs {
            target: OutputTarget::Clipboard,
            text: String::new(),
            items: vec![out],
            fallback: single_image_render(item),
        }],
        Err(err) => vec![Effect::Error(err.to_string())],
    }
}

/// `Cmd/Ctrl+C` of one image: the same identity-vs-edited image as Copy image plus the `miref-items:v2` payload
/// in ONE clipboard item. `None` when the selection is not one image (groups and mixed selections keep their render).
pub(crate) fn copy_single_image(
    core: &Core, items: &[Node], text: &str,
    #[cfg_attr(not(feature = "cpu-export"), allow(unused_variables))]
    originals: &BTreeMap<String, Vec<u8>>,
) -> Option<Effect> {
    let [item] = items else { return None };
    if !crate::transform::is_image(item) || item.asset.is_none() {
        return None;
    }
    if !core.caps.media_bytes {
        let out = image_output(core, item).ok()?;
        return Some(Effect::ImageOutputs { target: OutputTarget::Clipboard, text: text.to_owned(), items: vec![out], fallback: selection_render(core) });
    }
    #[cfg(feature = "cpu-export")]
    {
        let (mime, bytes) = if let Some(bytes) = item.asset.as_ref().and_then(|hash| originals.get(hash)) {
            if edit_snapshot(item).is_some() {
                let src = decode_source(bytes).ok()?.to_rgba8();
                let image = cpu_raster::process_image_pixels(item, src).ok()?;
                ("image/png".to_owned(), png_bytes(&image).ok()?)
            } else {
                let asset = item.asset.as_ref().and_then(|hash| core.library.assets.get(hash));
                (output_mime(asset, Some(bytes)), bytes.clone())
            }
        } else {
            let (_, mime, bytes) = image_output_bytes(core, item).ok()?;
            (mime, bytes)
        };
        Some(Effect::CopyImage { bytes, mime, text: text.to_owned() })
    }
    #[cfg(not(feature = "cpu-export"))]
    {
        let out = image_output(core, item).ok()?;
        Some(Effect::ImageOutputs {
            target: OutputTarget::Clipboard,
            text: text.to_owned(),
            items: vec![out],
            fallback: selection_render(core),
        })
    }
}

#[cfg(feature = "cpu-export")]
fn linked_selection_png(core: &Core, request: &crate::PngRequest) -> Option<Result<Vec<u8>>> {
    let items = core.board.as_ref()?.items();
    let targets = items.into_iter().filter(|item| {
        !item.hidden && (request.items.is_empty() || request.items.contains(&item.id))
    });
    if !targets.clone().any(|item| item.linked_image.is_some()) {
        return None;
    }
    Some(linked_originals(core, core.board_id.as_deref(), targets).and_then(|originals| {
        cpu_raster::render_request_with_originals(core, request, &originals)
            .context(tr("No images could be exported."))
    }))
}

/// Copy any selection (one item, many, or a group) to the clipboard as a PNG only.
pub fn copy_as_image(core: &Core) -> Vec<Effect> {
    match selection_render(core) {
        Some(render) => {
            #[cfg(feature = "cpu-export")]
            if let Some(result) = linked_selection_png(core, &render) {
                return match result {
                    Ok(bytes) => vec![Effect::CopyImage { bytes, mime: "image/png".into(), text: String::new() }],
                    Err(error) => vec![Effect::Error(error.to_string())],
                };
            }
            vec![Effect::CopyRich { text: String::new(), render: Some(render) }]
        }
        None => vec![Effect::Error(tr("Add something to the board before exporting.").into_owned())],
    }
}

/// Ask for a destination folder for [`Action::ExportEachImage`](crate::action::Action::ExportEachImage).
pub fn export_each_image(core: &Core) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else {
        return vec![Effect::Error(tr("No board is open.").into_owned())];
    };
    let images = selected_images(board, &core.selection);
    if images.len() < 2 {
        return vec![Effect::Error(tr("Select two or more images to export.").into_owned())];
    }
    // Browsers have no folder picker: hand the files to the shell's download sink immediately.
    if !core.caps.folder_picker {
        return export_each_files(core, String::new());
    }
    vec![Effect::PickFolder { purpose: "export-images".into() }]
}

fn selected_images<'a>(board: &'a Board, selection: &[String]) -> Vec<&'a Node> {
    selection
        .iter()
        .filter_map(|id| board.get(id))
        .filter(|item| crate::transform::is_image(item))
        .collect()
}

/// Write one file per selected image into the folder the user picked for `export-images`.
pub(crate) fn on_export_folder(core: &Core, folder: String) -> Vec<Effect> {
    let folder = folder.trim().to_owned();
    if folder.is_empty() {
        return Vec::new();
    }
    export_each_files(core, folder)
}

/// Each selected image as its original (unedited) or edited PNG, handed to the shell as named files.
#[cfg(feature = "cpu-export")]
fn export_each_files(core: &Core, folder: String) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else {
        return vec![Effect::Error(tr("No board is open.").into_owned())];
    };
    let mut used = BTreeSet::new();
    let mut files = Vec::new();
    let mut failed = 0usize;
    for item in selected_images(board, &core.selection) {
        let asset = item.asset.as_deref().and_then(|id| core.library.assets.get(id));
        match image_output_bytes(core, item) {
            Ok((name, _, bytes)) => {
                let ext = name.rsplit_once('.').map_or("png", |(_, ext)| ext);
                files.push((dedup_file_name(&image_original_stem(item, asset), ext, &mut used), bytes));
            }
            Err(error) if item.linked_image.is_some() => return vec![Effect::Error(error.to_string()), Effect::View],
            Err(_) => failed += 1,
        }
    }
    if files.is_empty() {
        return vec![
            Effect::Error(tr("No images could be exported.").into_owned()),
            Effect::View,
        ];
    }
    let notice = exported_notice(files.len());
    let mut effects = vec![
        Effect::SaveFiles { folder, files },
        Effect::Notice(notice),
        Effect::View,
    ];
    if failed > 0 {
        effects.insert(0, Effect::Notice(trf("Skipped {count} images without a source file", &[("count", &failed.to_string())])));
    }
    effects
}

/// Web: one batch of per-image outputs captured now; the shell reads each blob and reports partial failures.
#[cfg(not(feature = "cpu-export"))]
fn export_each_files(core: &Core, _folder: String) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else {
        return vec![Effect::Error(tr("No board is open.").into_owned())];
    };
    let mut used = BTreeSet::new();
    let mut items = Vec::new();
    let mut failed = 0usize;
    for item in selected_images(board, &core.selection) {
        let asset = item.asset.as_deref().and_then(|id| core.library.assets.get(id));
        match image_output(core, item) {
            Ok(mut out) => {
                let ext = out.name.rsplit_once('.').map_or("png", |(_, ext)| ext).to_owned();
                out.name = dedup_file_name(&image_original_stem(item, asset), &ext, &mut used);
                items.push(out);
            }
            Err(_) => failed += 1,
        }
    }
    if items.is_empty() {
        return vec![
            Effect::Error(tr("No images could be exported.").into_owned()),
            Effect::View,
        ];
    }
    let mut effects = Vec::new();
    if failed > 0 {
        effects.push(Effect::Notice(trf("Skipped {count} images without a source file", &[("count", &failed.to_string())])));
    }
    // "Exported N images" comes once the shell has read every blob (`OUTPUT_FAILED` with `"<failed>/<total>"`).
    effects.push(Effect::ImageOutputs { target: OutputTarget::Download, text: String::new(), items, fallback: None });
    effects.push(Effect::View);
    effects
}

/// Base file name for an image: the asset's original file name without its extension.
fn image_original_stem(item: &Node, asset: Option<&library::Asset>) -> String {
    let candidate = asset
        .map(|a| a.name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| item.url.as_deref().and_then(url_filename))
        .unwrap_or_else(|| item.name.clone());
    let base = candidate.rsplit(['/', '\\']).next().unwrap_or(&candidate).trim();
    let stem = match base.rsplit_once('.') {
        Some((stem, ext))
            if !stem.trim().is_empty() && !ext.is_empty() && ext.len() <= 6 && ext.bytes().all(|b| b.is_ascii_alphanumeric()) => stem,
        _ => base,
    };
    safe_filename_with_ext(stem, "image")
}

/// `stem.ext`, then `stem (2).ext`, `stem (3).ext`, … compared case-insensitively like the filesystems.
fn dedup_file_name(stem: &str, ext: &str, used: &mut BTreeSet<String>) -> String {
    let base = if stem.trim().is_empty() { "image" } else { stem };
    let mut name = format!("{base}.{ext}");
    let mut n = 2;
    while !used.insert(name.to_lowercase()) {
        name = format!("{base} ({n}).{ext}");
        n += 1;
    }
    name
}

#[cfg(feature = "cpu-export")]
mod cpu_raster {
use super::*;
use super::cpu_svg::adjust_source;

/// Decode one image item's source (a GIF or video uses its poster frame).
fn decode_item_source(core: &Core, item: &Node) -> Result<image::RgbaImage> {
    let asset_id = item.asset.as_deref().context(tr("Original image file is unavailable."))?;
    let blob_id = if matches!(item.kind, Kind::Gif | Kind::Video) {
        core.library.assets.get(asset_id).and_then(|a| a.poster.as_deref()).unwrap_or(asset_id)
    } else {
        asset_id
    };
    let bytes = if item.linked_image.is_some() || blob_id == asset_id {
        read_output_original(core, item)?
    } else {
        library::blob(core, blob_id).context(tr("Original image file is unavailable."))?
    };
    let decoded = decode_source(&bytes).context(tr("This image format can't be opened"))?;
    Ok(decoded.to_rgba8())
}

/// Crop, shaped mask, flip, grayscale and ImageAdjust applied at the crop's source pixel resolution.
///
/// Rotation stays live on the board, like SVG export: the saved pixels are never rotated.
pub fn processed_image(core: &Core, item: &Node) -> Result<image::RgbaImage> {
    ensure!(crate::transform::is_image(item), "{}", tr("Select a single image or GIF."));
    process_image_pixels(item, decode_item_source(core, item)?)
}

pub(super) fn process_image_pixels(item: &Node, mut src: image::RgbaImage) -> Result<image::RgbaImage> {
    if let Some(adjust) = item.adjust.filter(|adjust| !adjust.is_identity()) {
        adjust_source(&mut src, &adjust, item.crop);
    }
    let crop = item.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    // Full-frame, rectangular, upright images need no per-pixel resampling: keep the decoded pixels.
    if crop == [0.0, 0.0, 1.0, 1.0]
        && item.crop_shape == ref_editor::CropShape::Rect
        && !item.flip_x
        && !item.flip_y
    {
        if item.grayscale {
            for pixel in src.pixels_mut() { grayscale_pixel(&mut pixel.0); }
        }
        return Ok(src);
    }
    let (src_w, src_h) = src.dimensions();
    let width = ((crop[2] * f64::from(src_w)).round() as u32).clamp(1, src_w.max(1));
    let height = ((crop[3] * f64::from(src_h)).round() as u32).clamp(1, src_h.max(1));
    let bounds = sharpen_bounds(item, &src);
    let mut out = image::RgbaImage::new(width, height);
    for py in 0..height {
        for px in 0..width {
            let mut u = (f64::from(px) + 0.5) / f64::from(width);
            let mut v = (f64::from(py) + 0.5) / f64::from(height);
            if item.flip_x { u = 1.0 - u; }
            if item.flip_y { v = 1.0 - v; }
            if !inside_crop_shape(item, u, v) { continue; }
            let mut pixel = mapped_pixel(item, &src, u, v, bounds);
            if item.grayscale { grayscale_pixel(&mut pixel); }
            out.put_pixel(px, py, image::Rgba(pixel));
        }
    }
    Ok(out)
}

pub(super) fn png_bytes(image: &image::RgbaImage) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

pub(super) const THUMB_MAX_SIDE: f64 = 512.0;

pub(super) fn rgba_from_u32(c: u32) -> [u8; 4] {
    [(c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8, c as u8]
}

fn parse_css_rgba(s: &str) -> Option<[u8; 4]> {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("transparent") || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    crate::theme::parse_hex_rgba(trimmed).map(rgba_from_u32)
}

pub(super) fn blend_pixel(img: &mut image::RgbaImage, x: i32, y: i32, src: [u8; 4]) {
    if src[3] == 0 || x < 0 || y < 0 { return; }
    let (ux, uy) = (x as u32, y as u32);
    if ux >= img.width() || uy >= img.height() { return; }
    let dst = img.get_pixel_mut(ux, uy);
    if src[3] == 255 {
        *dst = image::Rgba(src);
        return;
    }
    let sa = u32::from(src[3]);
    let inv = 255 - sa;
    dst[0] = ((u32::from(src[0]) * sa + u32::from(dst[0]) * inv + 127) / 255) as u8;
    dst[1] = ((u32::from(src[1]) * sa + u32::from(dst[1]) * inv + 127) / 255) as u8;
    dst[2] = ((u32::from(src[2]) * sa + u32::from(dst[2]) * inv + 127) / 255) as u8;
    dst[3] = (sa + (u32::from(dst[3]) * inv + 127) / 255).min(255) as u8;
}

fn sample_bilinear(src: &image::RgbaImage, x: f64, y: f64) -> [u8; 4] {
    let (sw, sh) = (src.width(), src.height());
    if sw == 0 || sh == 0 { return [0; 4]; }
    let fx = x.clamp(0.0, f64::from(sw - 1));
    let fy = y.clamp(0.0, f64::from(sh - 1));
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(sw - 1);
    let y1 = (y0 + 1).min(sh - 1);
    let tx = fx - f64::from(x0);
    let ty = fy - f64::from(y0);
    let p00 = src.get_pixel(x0, y0).0;
    let p10 = src.get_pixel(x1, y0).0;
    let p01 = src.get_pixel(x0, y1).0;
    let p11 = src.get_pixel(x1, y1).0;
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let top = f64::from(p00[ch]) * (1.0 - tx) + f64::from(p10[ch]) * tx;
        let bot = f64::from(p01[ch]) * (1.0 - tx) + f64::from(p11[ch]) * tx;
        out[ch] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
    }
    out
}

fn item_pixel_bounds(it: &Node, origin: [f64; 2], scale: f64, img_w: u32, img_h: u32, pad_px: f64) -> Option<(i32, i32, i32, i32)> {
    let b = item_bounds(it);
    let min_x = (((b[0] - origin[0]) * scale - pad_px).floor() as i32).max(0);
    let min_y = (((b[1] - origin[1]) * scale - pad_px).floor() as i32).max(0);
    let max_x = (((b[2] - origin[0]) * scale + pad_px).ceil() as i32).min(img_w as i32);
    let max_y = (((b[3] - origin[1]) * scale + pad_px).ceil() as i32).min(img_h as i32);
    (min_x < max_x && min_y < max_y).then_some((min_x, min_y, max_x, max_y))
}

fn world_to_local(wx: f64, wy: f64, it: &Node, sin_neg: f64, cos_neg: f64) -> (f64, f64) {
    let cx = it.x + it.width * 0.5;
    let cy = it.y + it.height * 0.5;
    let dx = wx - cx;
    let dy = wy - cy;
    (dx * cos_neg - dy * sin_neg + it.width * 0.5, dx * sin_neg + dy * cos_neg + it.height * 0.5)
}

fn local_to_pixel(lx: f64, ly: f64, it: &Node, origin: [f64; 2], scale: f64) -> [f64; 2] {
    let (s, c) = it.rotation.to_radians().sin_cos();
    let dx = lx - it.width * 0.5;
    let dy = ly - it.height * 0.5;
    let wx = it.x + it.width * 0.5 + dx * c - dy * s;
    let wy = it.y + it.height * 0.5 + dx * s + dy * c;
    [(wx - origin[0]) * scale, (wy - origin[1]) * scale]
}

fn rounded_rect_sdf(lx: f64, ly: f64, w: f64, h: f64, r: f64) -> f64 {
    let r = r.clamp(0.0, (w * 0.5).min(h * 0.5));
    let qx = (lx - w * 0.5).abs() - (w * 0.5 - r);
    let qy = (ly - h * 0.5).abs() - (h * 0.5 - r);
    (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - r
}

fn draw_rect_or_ellipse(
    canvas: &mut image::RgbaImage, it: &Node, origin: [f64; 2], scale: f64,
    fill: Option<[u8; 4]>, stroke: Option<[u8; 4]>, radius: f64, is_ellipse: bool,
) {
    if fill.is_none() && stroke.is_none() { return; }
    let sw = if stroke.is_some() { it.stroke_width.max(0.0) } else { 0.0 };
    let pad_px = (sw * scale * 0.5).ceil() + 2.0;
    let Some((min_x, min_y, max_x, max_y)) = item_pixel_bounds(it, origin, scale, canvas.width(), canvas.height(), pad_px) else { return };
    let (sn, cn) = (-it.rotation.to_radians()).sin_cos();
    let opacity = it.opacity.clamp(0.0, 1.0);
    let hw = (it.width * 0.5).max(1e-6);
    let hh = (it.height * 0.5).max(1e-6);
    let inv_scale = 1.0 / scale.max(1e-6);
    for py in min_y..max_y {
        let wy = origin[1] + (f64::from(py) + 0.5) * inv_scale;
        for px in min_x..max_x {
            let wx = origin[0] + (f64::from(px) + 0.5) * inv_scale;
            let (lx, ly) = world_to_local(wx, wy, it, sn, cn);
            let dist = if is_ellipse {
                let nx = (lx - hw) / hw;
                let ny = (ly - hh) / hh;
                let norm = nx.hypot(ny);
                (norm - 1.0) * hw.min(hh)
            } else {
                rounded_rect_sdf(lx, ly, it.width, it.height, radius)
            };
            let aa = inv_scale;
            if let Some(mut c) = fill {
                let cov = ((0.5 * aa - dist) / aa).clamp(0.0, 1.0);
                if cov > 0.0 {
                    c[3] = (f64::from(c[3]) * opacity * cov).round() as u8;
                    blend_pixel(canvas, px, py, c);
                }
            }
            if let Some(mut c) = stroke && sw > 0.0 {
                let edge_dist = (dist + sw * 0.5).abs() - sw * 0.5;
                let cov = ((0.5 * aa - edge_dist) / aa).clamp(0.0, 1.0);
                if cov > 0.0 {
                    c[3] = (f64::from(c[3]) * opacity * cov).round() as u8;
                    blend_pixel(canvas, px, py, c);
                }
            }
        }
    }
}

fn draw_line_segment(canvas: &mut image::RgbaImage, a: [f64; 2], b: [f64; 2], width_px: f64, color: [u8; 4]) {
    let r = (width_px * 0.5).max(0.5);
    let min_x = (a[0].min(b[0]) - r - 1.0).floor().max(0.0) as i32;
    let min_y = (a[1].min(b[1]) - r - 1.0).floor().max(0.0) as i32;
    let max_x = (a[0].max(b[0]) + r + 1.0).ceil().min(canvas.width() as f64) as i32;
    let max_y = (a[1].max(b[1]) + r + 1.0).ceil().min(canvas.height() as f64) as i32;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len2 = (dx * dx + dy * dy).max(1e-9);
    for py in min_y..max_y {
        let fy = f64::from(py) + 0.5;
        for px in min_x..max_x {
            let fx = f64::from(px) + 0.5;
            let t = (((fx - a[0]) * dx + (fy - a[1]) * dy) / len2).clamp(0.0, 1.0);
            let dist = (fx - (a[0] + dx * t)).hypot(fy - (a[1] + dy * t));
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let mut c = color;
                c[3] = (f64::from(c[3]) * cov).round() as u8;
                blend_pixel(canvas, px, py, c);
            }
        }
    }
}

fn draw_filled_polygon(canvas: &mut image::RgbaImage, poly: &[[f64; 2]], color: [u8; 4]) {
    draw_filled_contours(canvas, [poly], color, 1);
}

fn draw_path_fill(
    canvas: &mut image::RgbaImage,
    contours: &[Vec<[f32; 2]>],
    item: &Node,
    origin: [f64; 2],
    scale: f64,
    offset: [f64; 2],
    color: [u8; 4],
) {
    let contours: Vec<Vec<_>> = contours.iter().map(|points| points.iter().map(|&[x, y]| {
        local_to_pixel(f64::from(x) + offset[0], f64::from(y) + offset[1], item, origin, scale)
    }).collect()).collect();
    draw_filled_contours(canvas, contours.iter().map(Vec::as_slice), color, 4);
}

/// Sample the non-zero union, then blend each pixel once with its total coverage.
fn draw_filled_contours<'a>(
    canvas: &mut image::RgbaImage,
    contours: impl IntoIterator<Item = &'a [[f64; 2]]>,
    color: [u8; 4],
    samples: u32,
) {
    if color[3] == 0 {
        return;
    }
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    let mut edges = Vec::new();
    for points in contours.into_iter().filter(|points| points.len() >= 3) {
        for (&a, &b) in points.iter().zip(points.iter().cycle().skip(1)) {
            for i in 0..2 {
                min[i] = min[i].min(a[i]);
                max[i] = max[i].max(a[i]);
            }
            if a[1] < b[1] {
                edges.push((a, b, 1));
            } else if a[1] > b[1] {
                edges.push((b, a, -1));
            }
        }
    }
    let x0 = min[0].floor().max(0.0) as u32;
    let y0 = min[1].floor().max(0.0) as u32;
    let x1 = max[0].ceil().min(f64::from(canvas.width())) as u32;
    let y1 = max[1].ceil().min(f64::from(canvas.height())) as u32;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    edges.sort_by(|a, b| a.0[1].total_cmp(&b.0[1]));
    let mut edges = edges.into_iter().peekable();
    let mut active = Vec::new();
    let mut crossings = Vec::new();
    let mut coverage = vec![0u32; (x1 - x0) as usize];
    let sample_count = samples * samples;
    let subpixel = |x: f64| {
        ((x - f64::from(x0)) * f64::from(samples) - 0.5).ceil() as u32
    };
    for py in y0..y1 {
        coverage.fill(0);
        for sample in 0..samples {
            let y = f64::from(py) + (f64::from(sample) + 0.5) / f64::from(samples);
            while edges.peek().is_some_and(|(top, _, _)| top[1] <= y) {
                active.push(edges.next().unwrap());
            }
            active.retain(|(_, bottom, _)| bottom[1] > y);
            crossings.clear();
            crossings.extend(active.iter().map(|&(top, bottom, direction)| {
                let t = (y - top[1]) / (bottom[1] - top[1]);
                (top[0] + t * (bottom[0] - top[0]), direction)
            }));
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            let mut start = 0;
            for &(x, direction) in &crossings {
                let edge = subpixel(x).min((x1 - x0) * samples);
                if winding == 0 {
                    start = edge;
                }
                winding += direction;
                if winding == 0 && edge > start {
                    for pixel in start / samples..edge.div_ceil(samples) {
                        let left = start.max(pixel * samples);
                        let right = edge.min((pixel + 1) * samples);
                        coverage[pixel as usize] += right - left;
                    }
                }
            }
        }
        for (column, &count) in coverage.iter().enumerate() {
            if count > 0 {
                let mut ink = color;
                ink[3] = ((u32::from(color[3]) * count + sample_count / 2) / sample_count) as u8;
                blend_pixel(canvas, x0 as i32 + column as i32, py as i32, ink);
            }
        }
    }
}

fn draw_polylines(
    canvas: &mut image::RgbaImage,
    paths: &[Vec<[f32; 2]>],
    closed: bool,
    it: &Node,
    origin: [f64; 2],
    scale: f64,
    offset: [f64; 2],
    width_px: f64,
    color: [u8; 4],
) {
    if color[3] == 0 {
        return;
    }
    for pts in paths {
        if pts.len() < 2 {
            continue;
        }
        for pair in pts.windows(2) {
            let a = local_to_pixel(f64::from(pair[0][0]) + offset[0], f64::from(pair[0][1]) + offset[1], it, origin, scale);
            let b = local_to_pixel(f64::from(pair[1][0]) + offset[0], f64::from(pair[1][1]) + offset[1], it, origin, scale);
            draw_line_segment(canvas, a, b, width_px, color);
        }
        if closed && pts.len() >= 3 {
            let last = *pts.last().unwrap();
            let first = pts[0];
            let a = local_to_pixel(f64::from(last[0]) + offset[0], f64::from(last[1]) + offset[1], it, origin, scale);
            let b = local_to_pixel(f64::from(first[0]) + offset[0], f64::from(first[1]) + offset[1], it, origin, scale);
            draw_line_segment(canvas, a, b, width_px, color);
        }
    }
}

fn draw_heads(
    canvas: &mut image::RgbaImage,
    heads: &[crate::heads::HeadShape],
    it: &Node,
    origin: [f64; 2],
    scale: f64,
    offset: [f64; 2],
    w_px: f64,
    color: [u8; 4],
) {
    let px = |p: [f64; 2]| local_to_pixel(p[0] + offset[0], p[1] + offset[1], it, origin, scale);
    for head in heads {
        match head {
            crate::heads::HeadShape::Dot(c, r) => {
                let c = px(*c);
                draw_line_segment(canvas, c, c, 2.0 * r * scale, color);
            }
            crate::heads::HeadShape::Open(p) => {
                p.windows(2).for_each(|w| draw_line_segment(canvas, px(w[0]), px(w[1]), w_px, color));
            }
            crate::heads::HeadShape::Bar(p) => draw_line_segment(canvas, px(p[0]), px(p[1]), w_px, color),
        }
    }
}

/// Whether normalized item-space `(u, v)` falls inside the item's crop shape.
fn inside_crop_shape(it: &Node, u: f64, v: f64) -> bool {
    match it.crop_shape {
        ref_editor::CropShape::Rect => true,
        ref_editor::CropShape::Ellipse => {
            let dx = (u - 0.5) * 2.0;
            let dy = (v - 0.5) * 2.0;
            dx * dx + dy * dy <= 1.0
        }
        ref_editor::CropShape::Lasso => it.crop_mask.as_deref().is_none_or(|poly| point_in_polygon_uv(poly, [u, v])),
    }
}

/// Sharpness samples clamp to the crop's texel limits so the canvas shader and export agree.
fn sharpen_bounds(it: &Node, src: &image::RgbaImage) -> Option<([f64; 2], [f64; 2])> {
    it.adjust.filter(|a| a.sharpness.abs() > 1e-4).map(|_| {
        let crop = it.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let x = color::crop_texel_limits(crop[0], crop[2], src.width());
        let y = color::crop_texel_limits(crop[1], crop[3], src.height());
        (x.map(|v| v as f64), y.map(|v| v as f64))
    })
}

/// One sampled source pixel for flipped item-space `(u, v)`, through the crop window.
fn mapped_pixel(
    it: &Node, src: &image::RgbaImage, u: f64, v: f64,
    bounds: Option<([f64; 2], [f64; 2])>,
) -> [u8; 4] {
    let crop = it.crop.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let width = f64::from(src.width());
    let height = f64::from(src.height());
    let su = crop[0] + u * crop[2];
    let sv = crop[1] + v * crop[3];
    if let Some(([left, right], [top, bottom])) = bounds {
        let x = su * width - 0.5;
        let y = sv * height - 0.5;
        let mut rgba = sample_bilinear(src, x, y);
        let clamped = [x.clamp(left, right), y.clamp(top, bottom)];
        if [x, y] != clamped {
            let inside = sample_bilinear(src, clamped[0], clamped[1]);
            rgba[..3].copy_from_slice(&inside[..3]);
        }
        rgba
    } else {
        sample_bilinear(src, su * (width - 1.0), sv * (height - 1.0))
    }
}

fn grayscale_pixel(c: &mut [u8; 4]) {
    let gray = ((u16::from(c[0]) + u16::from(c[1]) + u16::from(c[2]) + 1) / 3) as u8;
    c[..3].fill(gray);
}

pub(super) fn draw_image_item(canvas: &mut image::RgbaImage, it: &Node, src: &image::RgbaImage, origin: [f64; 2], scale: f64) {
    let Some((min_x, min_y, max_x, max_y)) = item_pixel_bounds(it, origin, scale, canvas.width(), canvas.height(), 1.0) else { return };
    let adjusted = it.adjust.filter(|adjust| !adjust.is_identity()).map(|adjust| {
        let mut adjusted = src.clone();
        adjust_source(&mut adjusted, &adjust, it.crop);
        adjusted
    });
    let src = adjusted.as_ref().unwrap_or(src);
    let (sn, cn) = (-it.rotation.to_radians()).sin_cos();
    let bounds = sharpen_bounds(it, src);
    let opacity = it.opacity.clamp(0.0, 1.0);
    let inv_w = 1.0 / it.width.max(1e-6);
    let inv_h = 1.0 / it.height.max(1e-6);
    let inv_scale = 1.0 / scale.max(1e-6);
    for py in min_y..max_y {
        let wy = origin[1] + (f64::from(py) + 0.5) * inv_scale;
        for px in min_x..max_x {
            let wx = origin[0] + (f64::from(px) + 0.5) * inv_scale;
            let (lx, ly) = world_to_local(wx, wy, it, sn, cn);
            if lx < 0.0 || lx > it.width || ly < 0.0 || ly > it.height { continue; }
            let mut u = lx * inv_w;
            let mut v = ly * inv_h;
            if it.flip_x { u = 1.0 - u; }
            if it.flip_y { v = 1.0 - v; }
            if !inside_crop_shape(it, u, v) { continue; }
            let mut c = mapped_pixel(it, src, u, v, bounds);
            if it.grayscale { grayscale_pixel(&mut c); }
            c[3] = (f64::from(c[3]) * opacity).round() as u8;
            blend_pixel(canvas, px, py, c);
        }
    }
}

fn point_in_polygon_uv(poly: &[[f64; 2]], point: [f64; 2]) -> bool {
    if poly.len() < 3 { return false; }
    let mut inside = false;
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        if (a[1] > point[1]) != (b[1] > point[1]) {
            let x = (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0];
            if point[0] < x { inside = !inside; }
        }
    }
    inside
}

fn draw_text_item(canvas: &mut image::RgbaImage, it: &Node, origin: [f64; 2], scale: f64) {
    let text_scale = if it.text_scale > 0.0 { it.text_scale } else { 1.0 };
    let laid = text::layout(it);
    let opacity = it.opacity.clamp(0.0, 1.0);
    let eff_scale = text_scale * scale;
    let clip = [-4096.0, -4096.0, 4096.0, 4096.0];
    let (s, c) = it.rotation.to_radians().sin_cos();
    let cx = it.x + it.width * 0.5;
    let cy = it.y + it.height * 0.5;
    for frag in &laid.fragments {
        let Some(run) = laid.runs.get(frag.run) else { continue };
        if run.size * eff_scale < 3.0 { continue; }
        let style = ref_text::Style {
            family: text::family_of(run),
            size: run.size,
            weight: text::weight_of(run),
            italic: run.italic,
            spacing: run.spacing,
        };
        let Some(mask) = ref_text::raster(&frag.text, &style, eff_scale, clip) else { continue };
        let col = parse_css_rgba(&run.color).unwrap_or([32, 41, 54, 255]);
        let base_lx = frag.x * text_scale;
        let base_ly = frag.baseline * text_scale;
        let dx0 = base_lx - it.width * 0.5;
        let dy0 = base_ly - it.height * 0.5;
        let base_px = (cx + dx0 * c - dy0 * s - origin[0]) * scale;
        let base_py = (cy + dx0 * s + dy0 * c - origin[1]) * scale;
        for my in 0..mask.height {
            let oy = f64::from(mask.top) + f64::from(my);
            for mx in 0..mask.width {
                let a = mask.alpha[(my * mask.width + mx) as usize];
                if a == 0 { continue; }
                let ox = f64::from(mask.left) + f64::from(mx);
                let px = (base_px + ox * c - oy * s).round() as i32;
                let py = (base_py + ox * s + oy * c).round() as i32;
                let mut out = col;
                out[3] = (f64::from(col[3]) * (f64::from(a) / 255.0) * opacity).round() as u8;
                blend_pixel(canvas, px, py, out);
            }
        }
    }
}

/// Rasterize the visible items tight to content into a PNG thumbnail with longest side <= 512 px.
pub fn render_thumbnail_png(core: &Core, items: &[Node]) -> Option<Vec<u8>> {
    render_thumbnail_with_originals(core, items, &BTreeMap::new())
}

fn render_thumbnail_with_originals(
    core: &Core, items: &[Node], originals: &BTreeMap<String, Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut visible: Vec<Node> = items.iter().filter(|it| !it.hidden).cloned().collect();
    if visible.is_empty() { return None; }
    visible.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
    let resolved = resolve_connectors(&visible);
    let refs: Vec<&Node> = resolved.iter().collect();
    let ext = content_extent(&refs)?;
    let pad = PNG_PADDING;
    let rect = [
        ext[0] - pad,
        ext[1] - pad,
        (ext[2] - ext[0]) + pad * 2.0,
        (ext[3] - ext[1]) + pad * 2.0,
    ];
    let longest = rect[2].max(rect[3]).max(1.0);
    let scale = (THUMB_MAX_SIDE / longest).min(2.0);
    let width = (rect[2] * scale).round().clamp(1.0, THUMB_MAX_SIDE) as u32;
    let height = (rect[3] * scale).round().clamp(1.0, THUMB_MAX_SIDE) as u32;
    let mut bg = rgba_from_u32(core.canvas_style().void_color);
    bg[3] = 255;
    let mut canvas = image::RgbaImage::from_pixel(width, height, image::Rgba(bg));
    rasterize_items(core, &resolved, [rect[0], rect[1]], scale, 1024.0, &mut canvas, originals);
    encode_png(&canvas)
}

/// Rasterize a [`crate::PngRequest`] with a transparent background.
///
/// Shells without a canvas export path (web) use this for the clipboard PNG; desktop renders with its
/// own GPU path instead. Images are decoded at full size, so a big source stays sharp at export scale.
pub fn render_request_png(core: &Core, request: &crate::PngRequest) -> Option<Vec<u8>> {
    render_request_with_originals(core, request, &BTreeMap::new())
}

pub(crate) fn render_request_with_originals(
    core: &Core, request: &crate::PngRequest, originals: &BTreeMap<String, Vec<u8>>,
) -> Option<Vec<u8>> {
    let rect = request.rect;
    let scale = request.scale;
    if !scale.is_finite() || scale <= 0.0 || rect.iter().any(|v| !v.is_finite()) { return None; }
    let width = (rect[2].abs() * scale).round().clamp(1.0, 8192.0) as u32;
    let height = (rect[3].abs() * scale).round().clamp(1.0, 8192.0) as u32;
    let board = core.board.as_ref()?;
    let mut items: Vec<Node> = board
        .items()
        .into_iter()
        .filter(|it| !it.hidden && (request.items.is_empty() || request.items.contains(&it.id)))
        .cloned()
        .collect();
    if items.is_empty() { return None; }
    items.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
    let resolved = resolve_connectors(&items);
    let mut canvas = image::RgbaImage::new(width, height);
    rasterize_items(core, &resolved, [rect[0], rect[1]], scale, f64::INFINITY, &mut canvas, originals);
    encode_png(&canvas)
}

fn encode_png(canvas: &image::RgbaImage) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    canvas.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// Draw `resolved` bottom-to-top; `origin`/`scale` map world to canvas pixels.
fn rasterize_items(
    core: &Core, resolved: &[Node], origin: [f64; 2], scale: f64, max_source: f64, canvas: &mut image::RgbaImage,
    originals: &BTreeMap<String, Vec<u8>>,
) {
    let mut decoded_blobs: BTreeMap<String, Option<image::RgbaImage>> = BTreeMap::new();

    for it in resolved {
        match it.kind {
            Kind::Image | Kind::Gif | Kind::Video => {
                let blob_id = it.asset.as_deref().and_then(|aid| {
                    if matches!(it.kind, Kind::Gif | Kind::Video) {
                        core.library.assets.get(aid).and_then(|a| a.poster.as_deref()).or(Some(aid))
                    } else {
                        Some(aid)
                    }
                });
                let decoded = blob_id.and_then(|id| {
                    decoded_blobs.entry(id.to_owned()).or_insert_with(|| {
                        let local;
                        let bytes = if let Some(bytes) = originals.get(id) { bytes } else {
                            local = library::blob(core, id)?;
                            &local
                        };
                        let img = decode_source(bytes).ok()?;
                        // Pre-downsample huge sources so bilinear sampling stays crisp and fast.
                        let img = if img.width() as f64 > max_source || img.height() as f64 > max_source {
                            img.resize(1024, 1024, image::imageops::FilterType::Triangle)
                        } else {
                            img
                        };
                        Some(img.to_rgba8())
                    }).as_ref()
                });
                if let Some(src) = decoded {
                    draw_image_item(canvas, it, src, origin, scale);
                } else {
                    let fallback = parse_css_rgba(&it.fill).or(Some([58, 54, 48, 255]));
                    draw_rect_or_ellipse(canvas, it, origin, scale, fallback, parse_css_rgba(&it.stroke), 0.0, false);
                }
            }
            Kind::Rectangle | Kind::Ellipse => {
                let outline = crate::markup::shape_outline(it);
                let opacity = it.opacity.clamp(0.0, 1.0);
                let fill_col = parse_css_rgba(&it.fill).map(|mut c| {
                    c[3] = (f64::from(c[3]) * opacity).round() as u8;
                    c
                });
                let stroke_col = if it.stroke_width > 0.0 {
                    parse_css_rgba(&it.stroke).map(|mut c| {
                        c[3] = (f64::from(c[3]) * opacity).round() as u8;
                        c
                    })
                } else {
                    None
                };
                let w_px = (it.stroke_width * scale).max(1.0);
                let expanded = if stroke_col.is_some() && it.stroke_style != StrokeStyle::Solid {
                    Some(crate::markup::expand_stroke_style(
                        &outline,
                        it.stroke_style,
                        it.stroke_width as f32,
                        &it.id,
                        true,
                    ))
                } else {
                    None
                };
                if it.shadow {
                    let shadow_col = [0, 0, 0, (38.0f64 * opacity).round() as u8];
                    if fill_col.is_some() {
                        for pts in &outline {
                            let poly: Vec<[f64; 2]> = pts
                                .iter()
                                .map(|p| local_to_pixel(f64::from(p[0]) + SHADOW_OFFSET[0], f64::from(p[1]) + SHADOW_OFFSET[1], it, origin, scale))
                                .collect();
                            draw_filled_polygon(canvas, &poly, shadow_col);
                        }
                    } else if stroke_col.is_some() {
                        if let Some(exp) = &expanded {
                            draw_polylines(canvas, exp, false, it, origin, scale, SHADOW_OFFSET, w_px, shadow_col);
                        } else {
                            draw_polylines(canvas, &outline, true, it, origin, scale, SHADOW_OFFSET, w_px, shadow_col);
                        }
                    }
                }
                if let Some(fc) = fill_col {
                    for pts in &outline {
                        let poly: Vec<[f64; 2]> = pts
                            .iter()
                            .map(|p| local_to_pixel(f64::from(p[0]), f64::from(p[1]), it, origin, scale))
                            .collect();
                        draw_filled_polygon(canvas, &poly, fc);
                    }
                }
                if let Some(sc) = stroke_col {
                    if let Some(exp) = &expanded {
                        draw_polylines(canvas, exp, false, it, origin, scale, [0.0, 0.0], w_px, sc);
                    } else {
                        draw_polylines(canvas, &outline, true, it, origin, scale, [0.0, 0.0], w_px, sc);
                    }
                }
                if !it.text.is_empty() {
                    draw_text_item(canvas, it, origin, scale);
                }
            }
            Kind::Path | Kind::Connector => {
                if let Some((rgb, alpha)) = crate::markup::path_ink(it) {
                    let opacity = it.opacity.clamp(0.0, 1.0);
                    let stroke = rgba_from_u32((rgb << 8) | (255.0 * alpha * opacity).round() as u32);
                    let w_px = (it.stroke_width * scale).max(1.0);
                    let raw = vec![it.points.iter().map(|p| [p[0] as f32, p[1] as f32]).collect()];
                    let stroke_paths = crate::markup::expand_stroke_style(
                        &raw, it.stroke_style, it.stroke_width as f32, &it.id, it.is_closed_path(),
                    );
                    let heads = crate::heads::shapes(it);
                    let contours = crate::markup::path_fill_contours(it, &stroke_paths);
                    if it.shadow {
                        let shadow_col = [0, 0, 0, (38.0f64 * opacity).round() as u8];
                        if (it.highlighter || it.ink.is_some()) && !contours.is_empty() {
                            draw_path_fill(canvas, &contours, it, origin, scale, SHADOW_OFFSET, shadow_col);
                        } else {
                            draw_polylines(canvas, &stroke_paths, false, it, origin, scale, SHADOW_OFFSET, w_px, shadow_col);
                        }
                        draw_heads(canvas, &heads, it, origin, scale, SHADOW_OFFSET, w_px, shadow_col);
                    }
                    if contours.is_empty() {
                        draw_polylines(canvas, &stroke_paths, false, it, origin, scale, [0.0, 0.0], w_px, stroke);
                    } else if it.highlighter || it.ink.is_some() {
                        draw_path_fill(canvas, &contours, it, origin, scale, [0.0, 0.0], stroke);
                    } else {
                        let poly: Vec<_> = contours[0].iter().map(|&[x, y]| {
                            local_to_pixel(f64::from(x), f64::from(y), it, origin, scale)
                        }).collect();
                        draw_filled_polygon(canvas, &poly, stroke);
                    }
                    draw_heads(canvas, &heads, it, origin, scale, [0.0, 0.0], w_px, stroke);
                }
            }
            Kind::Text | Kind::Note => {
                let text_bg = it.kind == Kind::Note || (it.kind == Kind::Text && it.text_color.is_some());
                if text_bg {
                    let rx = if it.compact { 4.0 * it.text_scale.max(1e-6) } else { 0.0 };
                    draw_rect_or_ellipse(canvas, it, origin, scale, parse_css_rgba(&it.fill), parse_css_rgba(&it.stroke), rx, false);
                }
                if !it.text.is_empty() {
                    draw_text_item(canvas, it, origin, scale);
                }
            }
            Kind::Table => {
                if let Some(tbl) = &it.table {
                    let rows_h: f64 = tbl.heights.iter().sum();
                    let title_h = if !it.name.is_empty() && it.height > rows_h + 4.0 {
                        (it.height - rows_h).min(32.0)
                    } else {
                        0.0
                    };
                    if title_h > 0.0 {
                        draw_rect_or_ellipse(canvas, it, origin, scale, parse_css_rgba(&it.fill), parse_css_rgba(&it.stroke), 6.0, false);
                    }
                    let mut y = title_h;
                    for (r, row) in tbl.rows.iter().enumerate() {
                        let h = tbl.heights.get(r).copied().unwrap_or(36.0);
                        let mut x = 0.0;
                        for (c, cell) in row.iter().enumerate() {
                            let w = tbl.columns.get(c).copied().unwrap_or(120.0);
                            let hdr = (tbl.header_row && r == 0) || (tbl.header_col && c == 0);
                            let bg_str = cell.fill.as_deref().unwrap_or(if hdr { "#eef2f7" } else { "#ffffff" });
                            let mut cell_node = it.clone();
                            cell_node.x = it.x + x;
                            cell_node.y = it.y + y;
                            cell_node.width = w;
                            cell_node.height = h;
                            cell_node.stroke_width = 1.0;
                            draw_rect_or_ellipse(canvas, &cell_node, origin, scale, parse_css_rgba(bg_str), Some([207, 214, 226, 255]), 0.0, false);
                            x += w;
                        }
                        y += h;
                    }
                } else {
                    draw_rect_or_ellipse(canvas, it, origin, scale, parse_css_rgba(&it.fill), parse_css_rgba(&it.stroke), 6.0, false);
                }
            }
            Kind::Sticker => {
                draw_rect_or_ellipse(canvas, it, origin, scale, Some([45, 41, 37, 255]), Some(rgba_from_u32(crate::theme::ACCENT)), 12.0, false);
            }
            Kind::Frame | Kind::Page | Kind::Swatch | Kind::Chip | Kind::Embed => {
                let rx = if it.rounded {
                    12.0
                } else if it.compact {
                    4.0 * it.text_scale.max(1e-6)
                } else if it.kind == Kind::Chip {
                    it.height * 0.5
                } else {
                    0.0
                };
                draw_rect_or_ellipse(canvas, it, origin, scale, parse_css_rgba(&it.fill), parse_css_rgba(&it.stroke), rx, false);
            }
        }
    }
}

fn build_bundle(
    core: &Core, id: &str, title: &str, items: &[Node], snapshot: &[u8],
    mut originals: BTreeMap<String, Vec<u8>>,
) -> Result<(Vec<u8>, Vec<String>)> {
    let mut item_names: BTreeMap<&str, &str> = BTreeMap::new();
    for it in items {
        if let Some(aid) = it.asset.as_deref() && !it.name.trim().is_empty() {
            item_names.entry(aid).or_insert(it.name.as_str());
        }
    }
    let mut asset_ids: BTreeSet<String> = items
        .iter()
        .flat_map(|it| it.asset.iter().chain(it.linked_image.iter().map(|link| &link.preview)).cloned())
        .collect();
    let thumbnail = render_thumbnail_with_originals(core, items, &originals);
    let mut queue: Vec<String> = asset_ids.iter().cloned().collect();
    let mut assets = Vec::new();
    let mut warnings = Vec::new();
    while let Some(aid) = queue.pop() {
        let Some(bytes) = originals.remove(&aid).or_else(|| library::blob(core, &aid)) else {
            let label = core
                .library
                .assets
                .get(&aid)
                .map(|a| a.name.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| item_names.get(aid.as_str()).copied())
                .unwrap_or(&aid);
            warnings.push(label.to_owned());
            continue;
        };
        let asset = core.library.assets.get(&aid).cloned().unwrap_or_else(|| {
            let (mime, width, height) = library::sniff_mime_and_dims(&bytes);
            library::Asset {
                id: aid.clone(),
                name: aid.clone(),
                animated: library::is_animated(&mime, &bytes),
                mime,
                size: bytes.len() as u64,
                width,
                height,
                duration: None,
                poster: None,
                storage: "native".into(),
                dhash: None,
            }
        });
        if let Some(poster) = &asset.poster && asset_ids.insert(poster.clone()) {
            queue.push(poster.clone());
        }
        assets.push((asset, bytes));
    }
    let manifest = serde_json::json!({
        "format": "miref-studio",
        "version": 2,
        "id": id,
        "title": title,
        "assets": assets.iter().map(|(a, _)| a).collect::<Vec<_>>(),
    });
    let mut buf = Cursor::new(Vec::new());
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    {
        let mut zip = ZipWriter::new(&mut buf);
        zip.start_file("manifest.json", opts)?;
        zip.write_all(&serde_json::to_vec(&manifest)?)?;
        zip.start_file("document.loro", opts)?;
        zip.write_all(snapshot)?;
        if let Some(png) = thumbnail {
            zip.start_file("thumbnail.png", opts)?;
            zip.write_all(&png)?;
        }
        for (asset, bytes) in assets {
            zip.start_file(format!("blobs/{}", asset.id), opts)?;
            zip.write_all(&bytes)?;
        }
        zip.finish()?;
    }
    Ok((buf.into_inner(), warnings))
}

/// Save the open board as a portable `.mir` bundle (`<title>.mir`) via [`Effect::SaveFile`].
pub fn save_board_file(core: &Core) -> Vec<Effect> {
    save_board_file_with_suffix(core, "", false)
}

/// Save the open board under a new name via [`Effect::SaveFileAs`]; the shell renames the board to
/// the chosen file stem once the file is saved.
pub fn save_board_as(core: &Core) -> Vec<Effect> {
    save_board_file_with_suffix(core, "", true)
}

/// Save a portable copy (`<title> copy.mir`) of the open board via [`Effect::SaveFile`],
/// leaving the open board untouched (MiRef boards auto-save locally without a file path).
pub fn save_board_copy(core: &Core) -> Vec<Effect> {
    save_board_file_with_suffix(core, " copy", false)
}

fn save_board_file_with_suffix(core: &Core, suffix: &str, rename_on_save: bool) -> Vec<Effect> {
    let result = (|| -> Result<Vec<Effect>> {
        let board = core.board.as_ref().context(tr("No board is open."))?;
        let snapshot = board.snapshot()?;
        let view = Editor::from_snapshot(&snapshot)?.view()?;
        let items = view.items;
        let originals = linked_originals(core, core.board_id.as_deref(), &items)?;
        let (bytes, warnings) = build_bundle(core, &view.id, board.title(), &items, &snapshot, originals)?;
        let stem = if suffix.is_empty() {
            safe_title(board.title(), 100)
        } else {
            format!("{}{suffix}", safe_title(board.title(), 100 - suffix.len()))
        };
        let name = format!("{stem}.mir");
        let save = if rename_on_save {
            Effect::SaveFileAs { name, bytes }
        } else {
            Effect::SaveFile { name, bytes }
        };
        let mut effects = vec![save];
        if let Some(notice) = missing_blob_notice(&warnings) {
            effects.push(notice);
        }
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// Export the selected items (and contained items of selected frames/pages) as `<title> selection.mir`.
pub fn export_selection(core: &Core) -> Vec<Effect> {
    let result = (|| -> Result<Vec<Effect>> {
        let board = core.board.as_ref().context(tr("No board is open."))?;
        ensure!(!core.selection.is_empty(), "{}", tr("Select what to export"));
        let raw = target_items(board, &core.selection);
        ensure!(!raw.is_empty(), "{}", tr("Select what to export"));
        let originals = linked_originals(core, core.board_id.as_deref(), &raw)?;
        let kept_ids: BTreeSet<&str> = raw.iter().map(|it| it.id.as_str()).collect();
        let mut group_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for it in &raw {
            if let Some(g) = it.group.as_deref() {
                *group_counts.entry(g).or_default() += 1;
            }
        }
        let board_groups = board.groups();
        let cleaned: Vec<Node> = raw
            .iter()
            .cloned()
            .map(|mut it| {
                it.linked_image = None;
                if it.group.as_deref().is_some_and(|g| {
                    !board_groups.contains_key(g) && group_counts.get(g).copied().unwrap_or(0) < 2
                }) {
                    it.group = None;
                }
                if it.start_binding.as_deref().is_some_and(|b| !kept_ids.contains(b)) {
                    it.start_binding = None;
                }
                if it.end_binding.as_deref().is_some_and(|b| !kept_ids.contains(b)) {
                    it.end_binding = None;
                }
                if it.parent_id.as_deref().is_some_and(|p| !kept_ids.contains(p)) {
                    it.parent_id = None;
                }
                it
            })
            .collect();
        let mut kept_groups = BTreeMap::new();
        for it in &cleaned {
            let mut cur = it.group.as_deref();
            let mut seen = std::collections::HashSet::new();
            while let Some(gid) = cur {
                if !seen.insert(gid) { break; }
                let Some(group) = board_groups.get(gid) else { break };
                kept_groups.insert(gid.to_owned(), group.clone());
                cur = group.parent.as_deref();
            }
        }
        let sub_id = format!("sel-{:016x}-{}", core.seed, core.device.now_ms());
        let sub_title = format!("{} (selection)", board.title());
        let mut staged = Editor::new(&sub_id, &sub_title)?;
        staged.execute(Command::Put { items: cleaned.clone() })?;
        if !kept_groups.is_empty() {
            staged.execute(Command::PutGroups { groups: kept_groups })?;
        }
        let snapshot = staged.snapshot()?;
        let (bytes, warnings) = build_bundle(core, &sub_id, &sub_title, &cleaned, &snapshot, originals)?;
        let name = format!("{}.mir", safe_title(&sub_title, 100));
        let mut effects = vec![Effect::SaveFile { name, bytes }];
        if let Some(notice) = missing_blob_notice(&warnings) {
            effects.push(notice);
        }
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// Export the board snapshot, best-effort SVG preview and original media into `<title>-folder.zip`.
pub fn export_board_folder(core: &Core) -> Vec<Effect> {
    let result = (|| -> Result<Vec<Effect>> {
        let board = core.board.as_ref().context(tr("No board is open."))?;
        let items: Vec<Node> = board.items().into_iter().cloned().collect();
        let mut originals = linked_originals(core, core.board_id.as_deref(), &items)?;
        let safe = safe_title(board.title(), 80);
        let snapshot = board.snapshot()?;
        let mut buf = Cursor::new(Vec::new());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let raw_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut warnings = Vec::new();
        {
            let mut zip = ZipWriter::new(&mut buf);
            zip.start_file(format!("{safe}/board.loro"), opts)?;
            zip.write_all(&snapshot)?;
            if let Ok(svg) = super::cpu_svg::build_svg_with_originals(core, &items, &originals) {
                let ext = "svg";
                zip.start_file(format!("{safe}/board.{ext}"), opts)?;
                zip.write_all(svg.as_bytes())?;
            }
            let mut seen = BTreeSet::new();
            let mut written = 0usize;
            for it in &items {
                let Some(aid) = it.asset.as_deref() else { continue };
                if !seen.insert(aid.to_owned()) {
                    continue;
                }
                let label = core
                    .library
                    .assets
                    .get(aid)
                    .map(|a| a.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&it.name);
                let Some(bytes) = originals.remove(aid).or_else(|| library::blob(core, aid)).map(portable) else {
                    warnings.push(if label.trim().is_empty() { aid.to_owned() } else { label.to_owned() });
                    continue;
                };
                written += 1;
                zip.start_file(format!("{safe}/images/{written}-{}", safe_entry_name(label)), raw_opts)?;
                zip.write_all(&bytes)?;
            }
            zip.finish()?;
        }
        let mut effects = vec![Effect::SaveFile { name: format!("{safe}-folder.zip"), bytes: buf.into_inner() }];
        if let Some(notice) = missing_blob_notice(&warnings) {
            effects.push(notice);
        }
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}

/// Export unique original local media blobs from the selection (or whole board) as `<title>-media.zip`.
pub fn export_original_media(core: &Core) -> Vec<Effect> {
    let result = (|| -> Result<Vec<Effect>> {
        let board = core.board.as_ref().context(tr("No board is open."))?;
        let items = target_items(board, &core.selection);
        let mut originals = linked_originals(core, core.board_id.as_deref(), &items)?;
        let safe = safe_title(board.title(), 80);
        let mut buf = Cursor::new(Vec::new());
        let raw_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut seen = BTreeSet::new();
        let mut written = 0usize;
        let mut warnings = Vec::new();
        {
            let mut zip = ZipWriter::new(&mut buf);
            for it in &items {
                let Some(aid) = it.asset.as_deref() else { continue };
                if !seen.insert(aid.to_owned()) {
                    continue;
                }
                let label = core
                    .library
                    .assets
                    .get(aid)
                    .map(|a| a.name.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&it.name);
                let Some(bytes) = originals.remove(aid).or_else(|| library::blob(core, aid)).map(portable) else {
                    warnings.push(if label.trim().is_empty() { aid.to_owned() } else { label.to_owned() });
                    continue;
                };
                written += 1;
                zip.start_file(format!("{written}-{}", safe_entry_name(label)), raw_opts)?;
                zip.write_all(&bytes)?;
            }
            zip.finish()?;
        }
        ensure!(!seen.is_empty(), "{}", tr("No local media in the selection"));
        ensure!(written > 0, "{}", tr("Missing local media files"));
        let mut effects = vec![Effect::SaveFile { name: format!("{safe}-media.zip"), bytes: buf.into_inner() }];
        if let Some(notice) = missing_blob_notice(&warnings) {
            effects.push(notice);
        }
        Ok(effects)
    })();
    result.unwrap_or_else(|e| vec![Effect::Error(e.to_string())])
}
}

#[cfg(feature = "cpu-export")]
pub use cpu_raster::{
    export_board_folder, export_original_media, export_selection, processed_image, render_request_png,
    render_thumbnail_png, save_board_as, save_board_copy, save_board_file,
};
#[cfg(feature = "cpu-export")]
use cpu_raster::png_bytes;
#[cfg(feature = "cpu-export")]
pub(crate) use cpu_raster::render_request_with_originals;

#[cfg(not(feature = "cpu-export"))]
pub fn save_board_file(_core: &Core) -> Vec<Effect> { Vec::new() }
#[cfg(not(feature = "cpu-export"))]
pub fn save_board_as(_core: &Core) -> Vec<Effect> { Vec::new() }
#[cfg(not(feature = "cpu-export"))]
pub fn save_board_copy(_core: &Core) -> Vec<Effect> { Vec::new() }
#[cfg(not(feature = "cpu-export"))]
pub fn export_selection(_core: &Core) -> Vec<Effect> { Vec::new() }
#[cfg(not(feature = "cpu-export"))]
pub fn export_board_folder(_core: &Core) -> Vec<Effect> { Vec::new() }
#[cfg(not(feature = "cpu-export"))]
pub fn export_original_media(_core: &Core) -> Vec<Effect> { Vec::new() }

#[cfg(all(test, feature = "cpu-export"))]
mod tests {
    use super::*;
    use super::cpu_raster::{THUMB_MAX_SIDE, blend_pixel, draw_image_item, rgba_from_u32};
    use super::cpu_svg::{svg_node, svg_sharpen_crop_key};
    use crate::library::tests::{dispatch_open, setup};
    use crate::Event;

    fn tiny_png() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(16, 12, image::Rgba([220, 167, 78, 255]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn add_export_image(core: &mut Core, bytes: Vec<u8>) -> Node {
        library::create(core, "Adjust Color export", "");
        core.dispatch(Event::File {
            purpose: "add-media".into(), name: "adjust.png".into(), bytes,
        }, &Default::default());
        core.board().unwrap().get(&core.selection()[0]).unwrap().clone()
    }

    fn svg_embedded_images(svg: &str) -> Vec<image::RgbaImage> {
        svg.split("data:image/png;base64,").skip(1).map(|part| {
            let data = base64::engine::general_purpose::STANDARD.decode(part.split('"').next().unwrap()).unwrap();
            image::load_from_memory(&data).unwrap().into_rgba8()
        }).collect()
    }

    #[test]
    fn image_adjust_svg_embeds_each_adjustment_for_a_shared_blob() {
        let (mut core, _, _) = setup();
        let mut bright = add_export_image(&mut core, tiny_png());
        let mut dark = bright.clone();
        dark.id = "dark".into();
        bright.adjust = Some(ImageAdjust { exposure: 0.5, ..Default::default() });
        dark.adjust = Some(ImageAdjust { exposure: -0.5, ..Default::default() });

        let mut cropped = bright.clone();
        cropped.crop = Some([0.25, 0., 0.5, 1.]);
        assert_eq!(svg_sharpen_crop_key(&cropped), None);
        cropped.adjust.as_mut().unwrap().sharpness = 1.0;
        let first_crop = svg_sharpen_crop_key(&cropped).unwrap();
        cropped.crop = Some([0., 0., 0.75, 1.]);
        assert_ne!(svg_sharpen_crop_key(&cropped).unwrap(), first_crop);

        let svg = build_svg(&core, &[bright, dark]).unwrap();
        let images = svg_embedded_images(&svg);
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].get_pixel(0, 0).0, [255, 255, 156, 255]);
        assert_eq!(images[1].get_pixel(0, 0).0, [110, 84, 39, 255]);
    }

    #[test]
    fn svg_embeds_an_unadjusted_turned_original_upright() {
        // Encoded 120 × 80 with EXIF 6: the item is 80 × 120, so a raw embed would be stretched sideways.
        let (mut core, _, _) = setup();
        let item = add_export_image(&mut core, crate::library::tests::portrait_jpeg());
        assert!(item.adjust.is_none());
        let svg = build_svg(&core, &[item]).unwrap();
        assert!(!svg.contains("data:image/jpeg"), "the turned JPEG is not embedded raw");
        let images = svg_embedded_images(&svg);
        assert_eq!(images.iter().map(|i| i.dimensions()).collect::<Vec<_>>(), [(80, 120)]);
    }

    #[test]
    fn image_adjust_thumbnail_grayscale_matches_the_shader_average() {
        let src = image::RgbaImage::from_pixel(1, 1, image::Rgba([220, 167, 78, 255]));
        let mut canvas = image::RgbaImage::new(1, 1);
        let mut item = library::item("gray", Kind::Image, 0., 0.);
        (item.width, item.height) = (1., 1.);
        item.grayscale = true;
        item.adjust = Some(ImageAdjust { exposure: -0.5, ..Default::default() });

        draw_image_item(&mut canvas, &item, &src, [0., 0.], 1.);
        assert_eq!(canvas.get_pixel(0, 0).0, [78, 78, 78, 255]);
    }

    #[test]
    fn image_adjust_thumbnail_clamps_the_outer_half_texel() {
        let src = image::RgbaImage::from_fn(4, 1, |x, _| {
            let gray = [240, 80, 160, 240][x as usize];
            image::Rgba([gray, gray, gray, 255])
        });
        let mut canvas = image::RgbaImage::new(8, 1);
        let mut item = library::item("sharp", Kind::Image, 0., 0.);
        (item.width, item.height) = (8., 1.);
        item.crop = Some([0.25, 0., 0.5, 1.]);
        item.adjust = Some(ImageAdjust { sharpness: -1.0, ..Default::default() });

        draw_image_item(&mut canvas, &item, &src, [0., 0.], 1.);
        assert_eq!(canvas.get_pixel(0, 0).0, [100, 100, 100, 255]);
        assert_eq!(canvas.get_pixel(7, 0).0, [140, 140, 140, 255]);
    }

    #[test]
    fn image_adjust_thumbnail_applies_exposure_to_the_sampled_image() {
        let (mut core, _, _) = setup();
        let mut item = add_export_image(&mut core, tiny_png());
        (item.width, item.height) = (40., 40.);
        item.adjust = Some(ImageAdjust { exposure: -0.5, ..Default::default() });
        let png = render_thumbnail_png(&core, &[item]).unwrap();
        let thumbnail = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(thumbnail.get_pixel(thumbnail.width() / 2, thumbnail.height() / 2).0, [110, 84, 39, 255]);
    }

    #[test]
    fn svg_text_preserves_emoji_selectors_and_joiners() {
        let (core, _, _) = setup();
        let mut item = library::item("emoji", Kind::Text, 0., 0.);
        let original = "A❤\u{fe0e} ❤\u{fe0f} 👩\u{200d}💻Z";
        item.text = original.into();
        let svg = build_svg(&core, &[item]).unwrap();
        let exported = svg.split("<text ").skip(1).map(|element| {
            let (_, content) = element.split_once('>').expect("text start tag");
            content.split_once("</text>").expect("text end tag").0
        }).collect::<String>();
        assert_eq!(exported, original);
    }

    #[test]
    fn export_svg_has_items_and_crops() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Art Direction!", "");
        core.dispatch(
            Event::File { purpose: "add-media".into(), name: "galleon.png".into(), bytes: tiny_png() },
            &Default::default(),
        );
        let img_id = core.selection()[0].clone();
        let mut cropped = core.board().unwrap().get(&img_id).unwrap().clone();
        cropped.crop = Some([0.25, 0.1, 0.5, 0.8]);
        cropped.grayscale = true;
        let mut note = library::item("n1", Kind::Note, 300.0, 40.0);
        note.name = "Lighting".into();
        note.text = "Warm lantern core".into();
        note.fill = "#ebd89c".into();
        core.commit_board(Command::Put { items: vec![cropped, note] });
        core.selection.clear();

        let effects = export_svg(&core);
        let (name, bytes) = effects
            .into_iter()
            .find_map(|e| match e {
                Effect::SaveFile { name, bytes } => Some((name, bytes)),
                _ => None,
            })
            .expect("expected SVG SaveFile");
        let ext = "svg";
        assert_eq!(name, format!("Art Direction.{ext}"));
        let svg = String::from_utf8(bytes).unwrap();
        assert!(svg.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?><svg "));
        assert!(svg.contains("<title>galleon.png</title>"));
        assert!(svg.contains(&format!("clipPath id=\"clip-{img_id}\"")));
        assert!(svg.contains("data:image/png;base64,"));
        assert!(svg.contains("filter:grayscale(1)"));
        assert!(svg.contains("Warm lantern core"));

        let png_effects = export_png(&core);
        assert!(png_effects.iter().any(|e| matches!(
            e,
            Effect::RenderPng { name, scale, .. } if name == "Art Direction.png" && *scale > 0.0 && *scale <= 2.0
        )));

        let bundle = save_board_file(&core);
        let (bname, bbytes) = bundle
            .into_iter()
            .find_map(|e| match e {
                Effect::SaveFile { name, bytes } => Some((name, bytes)),
                _ => None,
            })
            .unwrap();
        assert_eq!(bname, "Art Direction.mir");
        let mut archive = zip::ZipArchive::new(Cursor::new(bbytes)).unwrap();
        assert!(archive.by_name("manifest.json").is_ok());
        assert!(archive.by_name("document.loro").is_ok());
    }

    #[test]
    fn missing_blob_skips_with_warning_and_sanitizes_filenames() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Ship/Art:Draft?", "");
        core.dispatch(
            Event::File { purpose: "add-media".into(), name: "ok.png".into(), bytes: tiny_png() },
            &Default::default(),
        );
        let mut missing = library::item("missing-img", Kind::Image, 120.0, 0.0);
        missing.name = "missing:file?.png".into();
        missing.asset = Some("a".repeat(64));
        core.commit_board(Command::Put { items: vec![missing] });
        core.selection.clear();

        let svg_ext = "svg";
        let svg = export_svg(&core);
        assert!(svg.iter().any(|e| matches!(e, Effect::SaveFile { name, .. } if *name == format!("ShipArtDraft.{svg_ext}"))));
        let png = export_png(&core);
        assert!(png.iter().any(|e| matches!(e, Effect::RenderPng { name, .. } if name == "ShipArtDraft.png")));

        for effects in [save_board_file(&core), export_board_folder(&core), export_original_media(&core)] {
            assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
            assert!(
                effects.iter().any(|e| matches!(e, Effect::SaveFile { name, .. } if !name.contains(['/', ':', '?']))),
                "{effects:?}"
            );
            assert!(
                effects.iter().any(|e| matches!(e, Effect::Notice(m) if m.contains("1 missing media"))),
                "{effects:?}"
            );
        }
        let copy = save_board_copy(&core);
        assert!(
            copy.iter().any(|e| matches!(e, Effect::SaveFile { name, .. } if name == "ShipArtDraft copy.mir")),
            "{copy:?}"
        );
        let save_as = save_board_as(&core);
        assert!(
            save_as.iter().any(|e| matches!(e, Effect::SaveFileAs { name, .. } if name == "ShipArtDraft.mir")),
            "{save_as:?}"
        );
        assert!(!save_as.iter().any(|e| matches!(e, Effect::SaveFile { .. })), "{save_as:?}");
        assert_eq!(core.board().unwrap().title(), "Ship/Art:Draft?");
    }

    #[test]
    fn mir_roundtrip_keeps_items_and_blobs() {
        let (mut src, _, _) = setup();
        library::create(&mut src, "Ship Pack", "");
        let png = tiny_png();
        src.dispatch(
            Event::File { purpose: "add-media".into(), name: "galleon.png".into(), bytes: png.clone() },
            &Default::default(),
        );
        let img_id = src.selection()[0].clone();
        let img_hash = src.board().unwrap().get(&img_id).unwrap().asset.clone().unwrap();
        let mut cropped = src.board().unwrap().get(&img_id).unwrap().clone();
        cropped.crop = Some([0.1, 0.2, 0.5, 0.6]);
        let mut note = library::item("n1", Kind::Note, 320.0, 40.0);
        note.text = "Keep warm lantern light".into();
        let mut tag = library::item("tag", Kind::Chip, 320.0, 160.0);
        tag.text = "#lighting".into();
        tag.tag_shape = crate::TagShape::Flag;
        src.commit_board(Command::Put { items: vec![cropped, note, tag] });
        src.selection = vec![img_id.clone(), "tag".into()];

        // Full board `.mir` export -> re-open in a completely fresh core.
        let full_bytes = save_board_file(&src)
            .into_iter()
            .find_map(|e| match e {
                Effect::SaveFile { bytes, .. } => Some(bytes),
                _ => None,
            })
            .expect("expected SaveFile");
        let (mut dst, _, _) = setup();
        let effects = dispatch_open(
            &mut dst,
            Event::File { purpose: "import".into(), name: "Ship Pack.mir".into(), bytes: full_bytes },
        );
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        assert!(effects.contains(&Effect::BoardChanged));
        let board = dst.board().unwrap();
        assert_eq!(board.title(), "Ship Pack");
        assert_eq!(board.items().len(), 3);
        let imported_img = board.items().into_iter().find(|n| n.kind == Kind::Image).unwrap();
        assert_eq!(imported_img.asset.as_deref(), Some(img_hash.as_str()));
        assert_eq!(imported_img.crop, Some([0.1, 0.2, 0.5, 0.6]));
        assert_eq!(library::blob(&dst, &img_hash).as_deref(), Some(png.as_slice()));
        assert_eq!(dst.library.assets.get(&img_hash).map(|a| a.name.as_str()), Some("galleon.png"));
        assert!(board.items().into_iter().any(|n| n.text == "Keep warm lantern light"));
        assert_eq!(board.get("tag").unwrap().tag_shape, crate::TagShape::Flag);

        // Export selection `.mir` -> re-open via drop in a fresh core.
        let sel_bytes = export_selection(&src)
            .into_iter()
            .find_map(|e| match e {
                Effect::SaveFile { bytes, .. } => Some(bytes),
                _ => None,
            })
            .expect("expected selection SaveFile");
        let (mut dst2, _, _) = setup();
        let effects = dispatch_open(
            &mut dst2,
            Event::File { purpose: "drop".into(), name: "sel.mir".into(), bytes: sel_bytes },
        );
        assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{effects:?}");
        let sel_board = dst2.board().unwrap();
        assert_eq!(sel_board.items().len(), 2);
        assert!(sel_board.items().iter().any(|item| item.tag_shape == crate::TagShape::Flag));
        assert_eq!(library::blob(&dst2, &img_hash).as_deref(), Some(png.as_slice()));
    }

    #[test]
    fn mir_roundtrip_keeps_groups_in_board_and_selection_exports() {
        let (mut src, _, _) = setup();
        library::create(&mut src, "Grouped", "");
        let mut a = library::item("a", Kind::Note, 0.0, 0.0);
        a.text = "one".into();
        a.group = Some("g1".into());
        let mut b = library::item("b", Kind::Note, 100.0, 0.0);
        b.text = "two".into();
        b.group = Some("g1".into());
        src.commit_board(Command::Put { items: vec![a, b] });
        let mut groups = BTreeMap::new();
        groups.insert("g1".to_owned(), ref_editor::Group {
            name: "Ships".into(),
            fill: Some("#22334480".into()),
            ..Default::default()
        });
        src.commit_board(Command::PutGroups { groups: groups.clone() });
        src.selection = vec!["a".into(), "b".into()];
        let bytes_of = |effects: Vec<Effect>| {
            effects
                .into_iter()
                .find_map(|e| match e {
                    Effect::SaveFile { bytes, .. } => Some(bytes),
                    _ => None,
                })
                .expect("expected SaveFile")
        };
        for (label, bytes) in [("board", bytes_of(save_board_file(&src))), ("selection", bytes_of(export_selection(&src)))] {
            let (mut dst, _, _) = setup();
            let effects = dispatch_open(
                &mut dst,
                Event::File { purpose: "import".into(), name: "g.mir".into(), bytes },
            );
            assert!(!effects.iter().any(|e| matches!(e, Effect::Error(_))), "{label}: {effects:?}");
            let board = dst.board().unwrap();
            assert_eq!(board.items().len(), 2, "{label}");
            assert!(board.items().into_iter().all(|n| n.group.as_deref() == Some("g1")), "{label}");
            assert_eq!(board.groups(), &groups, "{label}");
        }
    }

    #[test]
    fn hidden_items_excluded_from_exports() {
        let (mut core, _, _) = setup();
        let mut vis = library::item("vis", Kind::Note, 0., 0.);
        vis.text = "Visible".into();
        let mut hid = library::item("hid", Kind::Note, 300., 0.);
        hid.text = "Secret".into();
        hid.hidden = true;
        core.dispatch(Event::Open(Board::from_items("Board", vec![vis, hid], 1).unwrap()), &Default::default());

        let svg_bytes = export_svg(&core)
            .into_iter()
            .find_map(|e| match e {
                Effect::SaveFile { bytes, .. } => Some(bytes),
                _ => None,
            })
            .expect("svg output");
        let svg = String::from_utf8(svg_bytes).unwrap();
        assert!(svg.contains("Visible"));
        assert!(!svg.contains("Secret"));

        let png_items = export_png(&core)
            .into_iter()
            .find_map(|e| match e {
                Effect::RenderPng { items, .. } => Some(items),
                _ => None,
            })
            .expect("png effect");
        assert_eq!(png_items, vec!["vis".to_string()]);
    }

    #[test]
    fn unedited_outputs_keep_the_original_and_edits_become_a_source_sized_png() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Refs", "");
        let img = image::RgbaImage::from_pixel(8, 6, image::Rgba([40, 120, 200, 255]));
        let mut webp_buf = Cursor::new(Vec::new());
        img.write_to(&mut webp_buf, image::ImageFormat::WebP).unwrap();
        let raw_webp = webp_buf.into_inner();
        core.dispatch(
            Event::File { purpose: "add-media".into(), name: "study.webp".into(), bytes: raw_webp.clone() },
            &Default::default(),
        );
        let id = core.selection()[0].clone();

        // A renamed, unedited item saves its original bytes under its own name with the real extension.
        let mut renamed = core.board().unwrap().get(&id).unwrap().clone();
        renamed.name = "Hero Pose".into();
        core.commit_board(Command::Put { items: vec![renamed] });
        let webp = || vec![Effect::SaveFile { name: "Hero Pose.webp".into(), bytes: raw_webp.clone() }];
        assert_eq!(save_image_as(&core), webp());
        assert_eq!(save_original(&core), webp());

        // Empty item name falls back to the source URL filename, with the extension of the bytes.
        let mut from_url = core.board().unwrap().get(&id).unwrap().clone();
        from_url.name = String::new();
        from_url.url = Some("https://cdn.example.com/art/dragon_01.jpg?w=1200#top".into());
        core.commit_board(Command::Put { items: vec![from_url] });
        let name = save_image_as(&core).into_iter().find_map(|e| match e {
            Effect::SaveFile { name, .. } => Some(name),
            _ => None,
        }).unwrap();
        assert_eq!(name, "dragon_01.webp");

        // Copy image of the unedited item is the original file with its MIME.
        assert_eq!(copy_image(&core), vec![Effect::CopyImage { bytes: raw_webp.clone(), mime: "image/webp".into(), text: String::new() }]);

        // Grayscale is an edit: a PNG at the source size, named `.png`; Save original still gives the WebP.
        let mut gray = core.board().unwrap().get(&id).unwrap().clone();
        gray.grayscale = true;
        core.commit_board(Command::Put { items: vec![gray] });
        let [Effect::SaveFile { name, bytes }]: [Effect; 1] = save_image_as(&core).try_into().unwrap() else { panic!("expected SaveFile") };
        assert_eq!(name, "dragon_01.png");
        assert!(bytes.starts_with(b"\x89PNG"));
        assert_eq!(image::load_from_memory(&bytes).unwrap().into_rgba8().dimensions(), (8, 6));
        let [Effect::CopyImage { mime, .. }]: [Effect; 1] = copy_image(&core).try_into().unwrap() else { panic!("expected CopyImage") };
        assert_eq!(mime, "image/png");
        assert!(matches!(&save_original(&core)[..], [Effect::SaveFile { bytes, .. }] if *bytes == raw_webp));
    }

    #[test]
    fn selection_png_bounds_equal_selection_bounds_plus_padding() {
        let (mut core, _, _) = setup();
        let mut a = library::item("a", Kind::Image, 100., 50.);
        a.width = 200.;
        a.height = 150.;
        let mut b = library::item("b", Kind::Image, 900., 800.);
        b.width = 300.;
        b.height = 250.;
        core.dispatch(Event::Open(Board::from_items("Mood", vec![a, b], 1).unwrap()), &Default::default());
        core.selection = vec!["a".into()];

        let fx = export_png(&core);
        let (name, rect, items) = fx
            .into_iter()
            .find_map(|e| match e {
                Effect::RenderPng { name, rect, items, .. } => Some((name, rect, items)),
                _ => None,
            })
            .expect("expected RenderPng");
        assert_eq!(name, "Mood selection.png");
        assert_eq!(items, vec!["a".to_string()]);
        assert_eq!(
            rect,
            [100. - PNG_PADDING, 50. - PNG_PADDING, 200. + PNG_PADDING * 2., 150. + PNG_PADDING * 2.]
        );
    }

    #[test]
    fn mir_bundle_embeds_valid_thumbnail_png_and_old_bundle_without_it_imports() {
        let (mut src, _, _) = setup();
        library::create(&mut src, "Thumb Board", "");
        let png = tiny_png();
        src.dispatch(
            Event::File { purpose: "add-media".into(), name: "hero.png".into(), bytes: png.clone() },
            &Default::default(),
        );
        let img_id = src.selection()[0].clone();
        let mut hero = src.board().unwrap().get(&img_id).unwrap().clone();
        hero.x = 0.0;
        hero.y = 0.0;
        hero.width = 1200.0;
        hero.height = 600.0;
        let mut note = library::item("n1", Kind::Note, 1300.0, 100.0);
        note.width = 300.0;
        note.height = 200.0;
        note.fill = "#ebd89c".into();
        note.text = "Notes".into();
        src.commit_board(Command::Put { items: vec![hero, note] });
        src.selection.clear();

        let bundle_bytes = save_board_file(&src)
            .into_iter()
            .find_map(|e| match e {
                Effect::SaveFile { bytes, .. } => Some(bytes),
                _ => None,
            })
            .expect("expected SaveFile");

        let mut archive = zip::ZipArchive::new(Cursor::new(bundle_bytes.as_slice())).unwrap();
        let manifest: serde_json::Value = {
            let mut raw = Vec::new();
            std::io::Read::read_to_end(&mut archive.by_name("manifest.json").unwrap(), &mut raw).unwrap();
            serde_json::from_slice(&raw).unwrap()
        };
        assert_eq!(manifest["format"], "miref-studio");
        assert_eq!(manifest["version"], 2);

        let mut thumb_bytes = Vec::new();
        std::io::Read::read_to_end(&mut archive.by_name("thumbnail.png").unwrap(), &mut thumb_bytes).unwrap();
        assert!(thumb_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory(&thumb_bytes).expect("thumbnail.png must decode as PNG");
        assert!(decoded.width().max(decoded.height()) <= 512);
        assert_eq!(decoded.width().max(decoded.height()), 512);
        assert!(decoded.width() > decoded.height());

        // Strip thumbnail.png to simulate a .mir without a thumbnail and verify it still imports cleanly.
        let mut without_thumb = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut without_thumb);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for i in 0..archive.len() {
                let mut entry = archive.by_index(i).unwrap();
                if entry.name() == "thumbnail.png" { continue; }
                writer.start_file(entry.name(), opts).unwrap();
                std::io::copy(&mut entry, &mut writer).unwrap();
            }
            writer.finish().unwrap();
        }
        let (mut dst, _, _) = setup();
        let fx = dispatch_open(
            &mut dst,
            Event::File { purpose: "import".into(), name: "Old.mir".into(), bytes: without_thumb.into_inner() },
        );
        assert!(!fx.iter().any(|e| matches!(e, Effect::Error(_))), "{fx:?}");
        assert_eq!(dst.board().unwrap().items().len(), 2);
    }

    #[test]
    fn export_svg_renders_shapes_stroke_styles_open_heads_shadows_and_shape_text() {
        use ref_editor::LineEnd;

        let (mut core, _, _) = setup();
        let mut rr = library::item("rr", Kind::Rectangle, 0., 0.);
        rr.width = 160.;
        rr.height = 100.;
        rr.shape = Some(ShapeKind::RoundedRect);
        rr.corner_radius = Some(20.);
        rr.stroke_style = StrokeStyle::Dashed;
        rr.stroke = "#111111".into();
        rr.stroke_width = 3.;
        rr.fill = "#fef3c7".into();
        rr.shadow = true;

        let mut star = library::item("star", Kind::Rectangle, 220., 0.);
        star.width = 280.;
        star.height = 280.;
        star.font_size = 16.;
        star.shape = Some(ShapeKind::Star);
        star.shape_points = Some(5);
        star.shape_ratio = Some(0.45);
        star.stroke_style = StrokeStyle::Sketchy;
        star.stroke = "#1d4ed8".into();
        star.stroke_width = 2.;
        star.fill = "#dbeafe".into();
        star.text = "Star label".into();

        let mut poly = library::item("poly", Kind::Rectangle, 420., 0.);
        poly.width = 120.;
        poly.height = 120.;
        poly.shape = Some(ShapeKind::Polygon);
        poly.shape_points = Some(6);
        poly.stroke_style = StrokeStyle::Dotted;
        poly.stroke = "#15803d".into();
        poly.stroke_width = 2.;
        poly.fill = "transparent".into();

        let mut path = library::item("open-arrow", Kind::Path, 0., 220.);
        path.width = 180.;
        path.height = 60.;
        path.fill = "transparent".into();
        path.stroke = "#dc2626".into();
        path.stroke_width = 4.;
        path.stroke_style = StrokeStyle::Dashed;
        path.points = vec![[0., 0.], [90., 40.], [180., 10.]];
        path.start_head = Some(LineEnd::Dot);
        path.end_head = Some(LineEnd::Arrow);
        path.shadow = true;

        core.dispatch(Event::Open(Board::from_items("Markup", vec![rr, star.clone(), poly, path], 1).unwrap()), &Default::default());
        let svg = build_svg(&core, &core.board().unwrap().items().into_iter().cloned().collect::<Vec<_>>()).unwrap();

        assert!(svg.contains("rgba(0,0,0,0.15)"), "expected drop shadows on shapes and paths");
        assert!(svg.contains("<circle "), "expected Dot start head on open path");
        assert!(svg.contains("Star") && svg.contains("label"), "expected shape text rendered in SVG");
        // Verify star text fragments wrap and sit inside markup::shape_text_box(&star).
        let [bx, by, bw, bh] = crate::markup::shape_text_box(&star);
        let laid = text::layout(&star);
        assert!(!laid.fragments.is_empty());
        for frag in &laid.fragments {
            assert!(frag.x >= bx - 0.5 && frag.x <= bx + bw + 0.5, "frag.x={} outside [{bx}, {}]", frag.x, bx + bw);
            assert!(frag.baseline >= by && frag.baseline <= by + bh + 20.0, "frag.baseline={} outside [{by}, {}]", frag.baseline, by + bh);
            assert!(svg.contains(&format!("<text x=\"{}\" y=\"{}\"", frag.x, frag.baseline)));
        }
        // Dashed / sketchy / dotted expand into multiple M commands in a single <path d="...">.
        assert!(svg.matches(" M").count() >= 6, "expected expanded dashed/dotted/sketchy subpaths");
    }

    #[test]
    fn export_png_and_svg_extent_include_speech_bubble_tail() {
        let (mut core, _, _) = setup();
        let mut bubble = library::item("b1", Kind::Rectangle, 100., 100.);
        bubble.width = 200.;
        bubble.height = 100.;
        bubble.shape = Some(ShapeKind::SpeechBubble);
        bubble.tail = Some([0.25, 1.8]); // local (50, 180) -> world (150, 280), 80 below box bottom (200).
        core.dispatch(Event::Open(Board::from_items("Bubble", vec![bubble.clone()], 1).unwrap()), &Default::default());

        let fx = export_png(&core);
        let rect = fx.into_iter().find_map(|e| match e {
            Effect::RenderPng { rect, .. } => Some(rect),
            _ => None,
        }).expect("RenderPng");
        let bottom = rect[1] + rect[3];
        assert!((bottom - (280.0 + PNG_PADDING)).abs() < 1e-6, "unrotated tail should extend bottom to 288, got {bottom}");

        // Rotate 90 deg CW: local (50, 180) around centre (100, 50) -> dx=-50, dy=130 -> rotated (-130, -50) -> world (70, 100).
        let mut rot_bubble = bubble;
        rot_bubble.rotation = 90.0;
        let ext = content_extent(&[&rot_bubble]).expect("extent");
        assert!((ext[0] - 70.0).abs() < 1e-6, "rotated tail should extend left to 70, got {}", ext[0]);

        let svg = build_svg(&core, &[rot_bubble]).unwrap();
        assert!(svg.contains("viewBox=\"46 "), "SVG viewBox should include rotated tail (70 - 24 = 46): {svg}");
    }

    #[test]
    fn render_thumbnail_png_draws_parametric_shapes_tail_strokes_shadows_and_text() {
        use ref_editor::LineEnd;

        let (core, _, _) = setup();
        let mut bubble = library::item("bubble", Kind::Rectangle, 0., 0.);
        bubble.width = 120.;
        bubble.height = 80.;
        bubble.shape = Some(ShapeKind::SpeechBubble);
        bubble.tail = Some([0.5, 1.5]); // tip at (60, 120)
        bubble.fill = "#ff0000".into();
        bubble.stroke = "#000000".into();
        bubble.stroke_width = 2.;
        bubble.text = "Hi".into();

        let mut path = library::item("p1", Kind::Path, 140., 10.);
        path.width = 100.;
        path.height = 60.;
        path.fill = "transparent".into();
        path.stroke = "#00ff00".into();
        path.stroke_width = 4.;
        path.stroke_style = StrokeStyle::Dashed;
        path.points = vec![[0., 30.], [50., 10.], [100., 30.]];
        path.end_head = Some(LineEnd::Arrow);
        path.shadow = true;

        let items = vec![bubble, path];
        let png = render_thumbnail_png(&core, &items).expect("thumbnail png");
        let img = image::load_from_memory(&png).expect("valid png").to_rgba8();
        let bg = rgba_from_u32(core.canvas_style().void_color);

        // Verify red pixels appear inside the speech bubble body AND down into the tail (below y=80).
        let ext = content_extent(&items.iter().collect::<Vec<_>>()).unwrap();
        let pad = PNG_PADDING;
        let rect = [ext[0] - pad, ext[1] - pad, (ext[2] - ext[0]) + pad * 2., (ext[3] - ext[1]) + pad * 2.];
        let scale = (THUMB_MAX_SIDE / rect[2].max(rect[3]).max(1.0)).min(2.0);
        let pixel = |x: f64, y: f64| img.get_pixel(
            ((x - rect[0]) * scale).round() as u32,
            ((y - rect[1]) * scale).round() as u32,
        ).0;
        for y in [79., 80., 81., 105.] {
            assert_eq!(pixel(60., y), [255, 0, 0, 255], "bubble fill must cross the tail base at y={y}");
        }
        // Verify green dashed arrow pixels are painted on the right half.
        let has_green = img.pixels().any(|p| p.0[1] > 200 && p.0[0] < 40 && p.0 != [bg[0], bg[1], bg[2], 255]);
        assert!(has_green, "expected green path/arrow pixels in thumbnail");
    }

    #[test]
    fn ink_exports_all_parts_to_svg_and_thumbnail() {
        let (core, _, _) = setup();
        let mut stroke = library::item("ink", Kind::Path, 0., 0.);
        stroke.stroke = "#f0af30".into();
        stroke.stroke_width = 10.;
        stroke.ink = Some(crate::ink::PenPreset::Marker.params().0);
        stroke.width = 280.;
        stroke.height = 1.;
        stroke.points = (0..=280).map(|i| [f64::from(i), 0.0]).collect();
        let svg = svg_node(&stroke, None);
        assert!(svg.contains(r##"fill="#f0af30" fill-rule="nonzero" stroke="none""##));
        assert_eq!(svg.matches('M').count(), 3, "all three contours in one fill");

        let png = render_thumbnail_png(&core, &[stroke]).unwrap();
        let image = image::load_from_memory(&png).unwrap().into_rgba8();
        let y = image.height() / 2;
        let painted: Vec<_> = (0..image.width()).filter(|&x| image.get_pixel(x, y).0 == [240, 175, 48, 255]).collect();
        assert!(painted.len() > (image.width() * 3 / 4) as usize, "the painted row spans every part");
    }

    #[test]
    fn svg_uses_shaped_crop_clip_and_pressure_ribbon() {
        let (_core, _, _) = setup();
        let mut image = library::item("img", Kind::Image, 0., 0.);
        image.width = 100.;
        image.height = 80.;
        image.crop = Some([0.1, 0.2, 0.7, 0.6]);
        image.crop_shape = ref_editor::CropShape::Lasso;
        image.crop_mask = Some(vec![[0., 0.], [1., 0.], [0.5, 1.]]);
        image.flip_x = true;
        let svg = svg_node(&image, Some("data:image/png;base64,AA=="));
        assert!(svg.contains("<polygon points=\"0,0 100,0 50,80\"/>"));
        assert!(svg.contains("clip-path=\"url(#clip-img)\""));
        assert!(svg.contains("scale(-1 1)"));
        image.crop_shape = ref_editor::CropShape::Ellipse;
        let svg = svg_node(&image, Some("data:image/png;base64,AA=="));
        assert!(svg.contains("<ellipse cx=\"50\" cy=\"40\" rx=\"50\" ry=\"40\"/>"));

        let mut path = library::item("p", Kind::Path, 0., 0.);
        path.stroke = "#ffcc00".into();
        path.stroke_width = 10.;
        path.points = vec![[0., 5.], [50., 5.], [100., 5.]];
        path.pressures = Some(vec![32, 255, 32]);
        path.highlighter = true;
        let svg = svg_node(&path, None);
        assert!(svg.contains("fill=\"#ffcc00\""));
        assert!(svg.contains("fill-rule=\"nonzero\""));
        assert!(svg.contains("opacity=\"0.45\""));
    }

    #[test]
    fn markup_render_svg_highlighter_emits_one_translucent_path() {
        let mut path = library::item("highlight", Kind::Path, 0., 0.);
        path.stroke = "#ffcc00".into();
        path.stroke_width = 22.;
        path.opacity = 0.25;
        path.highlighter = true;
        path.points = vec![[0., 0.], [100., 0.]];

        let svg = svg_node(&path, None);
        assert_eq!(svg.matches("<path ").count(), 1, "{svg}");
        assert!(svg.contains("fill=\"#ffcc00\" fill-rule=\"nonzero\" stroke=\"none\""), "{svg}");
        assert!(svg.contains("opacity=\"0.25\"><title>"), "{svg}");
        assert!(svg.contains("opacity=\"0.45\"/>"), "{svg}");

        path.stroke = "#ffcc0033".into();
        let svg = svg_node(&path, None);
        assert!(svg.contains("opacity=\"0.2\"/>"), "{svg}");
    }

    #[test]
    fn markup_render_png_bounds_include_wide_stroke() {
        let (mut core, _, _) = setup();
        let mut path = library::item("highlight", Kind::Path, 10., 20.);
        path.width = 80.;
        path.height = 1.;
        path.stroke = "#ffcc00".into();
        path.stroke_width = 48.;
        path.highlighter = true;
        path.points = vec![[0., 0.], [80., 0.]];
        let board = Board::from_items("Highlight", vec![path], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        let rect = export_png(&core).into_iter().find_map(|effect| match effect {
            Effect::RenderPng { rect, .. } => Some(rect),
            _ => None,
        });
        let pad = 24. + PNG_PADDING;
        assert_eq!(rect, Some([10. - pad, 20. - pad, 80. + 2. * pad, 1. + 2. * pad]));
    }

    #[test]
    fn markup_render_thumbnail_applies_shaped_crop_masks() {
        use ref_editor::CropShape;

        let (mut core, _, _) = setup();
        library::create(&mut core, "Crop masks", "");
        let red = image::Rgba([255, 0, 0, 255]);
        let mut data = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(8, 8, red).write_to(&mut data, image::ImageFormat::Png).unwrap();
        core.dispatch(Event::File {
            purpose: "add-media".into(), name: "source.png".into(), bytes: data.into_inner(),
        }, &Default::default());
        let id = &core.selection()[0];
        let mut item = core.board().unwrap().get(id).unwrap().clone();
        item.x = 0.;
        item.y = 0.;
        item.width = 40.;
        item.height = 40.;
        item.crop = Some([0.25, 0.25, 0.5, 0.5]);
        item.flip_x = true;
        let bg = image::Rgba(rgba_from_u32(core.canvas_style().void_color | 255));
        for (shape, mask, inside, outside) in [
            (CropShape::Ellipse, None, [20, 20], [2, 2]),
            (CropShape::Lasso, Some(vec![[0., 0.], [1., 0.], [0., 1.]]), [35, 10], [5, 35]),
        ] {
            item.crop_shape = shape;
            item.crop_mask = mask;
            let png = render_thumbnail_png(&core, std::slice::from_ref(&item)).unwrap();
            let rendered = image::load_from_memory(&png).unwrap().to_rgba8();
            let pixel = |[x, y]: [u32; 2]| {
                let pad = PNG_PADDING as u32;
                *rendered.get_pixel(2 * (x + pad), 2 * (y + pad))
            };
            assert_eq!(pixel(inside), red);
            assert_eq!(pixel(outside), bg);
        }
    }

    #[test]
    fn markup_render_thumbnail_blends_a_self_overlapping_ribbon_once() {
        let (core, _, _) = setup();
        let mut path = library::item("highlight", Kind::Path, 0., 0.);
        path.width = 40.;
        path.height = 40.;
        path.stroke = "#ff0000".into();
        path.stroke_width = 8.;
        path.highlighter = true;
        path.points = vec![
            [0., 0.], [40., 0.], [40., 40.], [0., 40.], [0., 0.],
            [40., 0.], [40., 40.], [0., 40.], [0., 0.],
        ];
        path.pressures = Some(vec![255, 192, 128, 192, 255, 192, 128, 192, 255]);

        let png = render_thumbnail_png(&core, &[path]).unwrap();
        let rendered = image::load_from_memory(&png).unwrap().to_rgba8();
        let mut expected = image::RgbaImage::from_pixel(1, 1, *rendered.get_pixel(0, 0));
        blend_pixel(&mut expected, 0, 0, [255, 0, 0, 115]);
        let pad = (PNG_PADDING + 4.0) as u32;
        assert_eq!(rendered.get_pixel(2 * (20 + pad), 2 * pad), expected.get_pixel(0, 0));
        assert_eq!(rendered.get_pixel(2 * (20 + pad), 2 * (20 + pad)), rendered.get_pixel(0, 0));
    }

    #[test]
    fn markup_render_thumbnail_highlighter_has_flat_ink_and_antialiased_outer_edge() {
        let (core, _, _) = setup();
        let mut path = library::item("highlight", Kind::Path, 0., 0.);
        path.width = 48.;
        path.height = 44.;
        path.stroke = "#ff0000".into();
        path.stroke_width = 16.;
        path.highlighter = true;
        path.points = vec![[0., 0.25], [20., 0.25], [48., 0.25], [48., 44.], [48., 12.]];

        let png = render_thumbnail_png(&core, &[path]).unwrap();
        let rendered = image::load_from_memory(&png).unwrap().to_rgba8();
        let bg = *rendered.get_pixel(0, 0);
        let mut expected = image::RgbaImage::from_pixel(1, 1, bg);
        blend_pixel(&mut expected, 0, 0, [255, 0, 0, 115]);
        let ink = expected.get_pixel(0, 0);
        let pad = (PNG_PADDING + 8.) as i32;
        let pixel = |x, y| rendered.get_pixel((x + 2 * pad) as u32, (y + 2 * pad) as u32);
        for (x, y) in [(36, 0), (36, -15), (50, 0), (94, 2), (96, 60), (111, 60)] {
            assert_eq!(pixel(x, y), ink, "fully covered pixel at ({x}, {y})");
        }
        let edge = pixel(36, -16);
        assert!((bg[0] + 1..ink[0]).contains(&edge[0]), "partial coverage: {edge:?}");
        assert_eq!(rendered.pixels().map(|p| p[0]).max(), Some(ink[0]));
    }

    #[test]
    fn markup_render_thumbnail_draws_pressure_connector_heads_and_shadows() {
        let (core, _, _) = setup();
        let mut connector = library::item("connector", Kind::Connector, 0., 0.);
        connector.width = 100.;
        connector.height = 1.;
        connector.stroke = "#00ff00".into();
        connector.stroke_width = 4.;
        connector.end_head = Some(ref_editor::LineEnd::Bar);
        connector.points = vec![[0., 0.], [100., 0.]];
        connector.pressures = Some(vec![128, 255]);
        connector.shadow = true;

        let png = render_thumbnail_png(&core, &[connector]).unwrap();
        let rendered = image::load_from_memory(&png).unwrap().to_rgba8();
        let pad = (PNG_PADDING + 2.0) as u32;
        assert_eq!(rendered.get_pixel(2 * (100 + pad), 2 * (9 + pad)).0, [0, 255, 0, 255]);
        assert_ne!(rendered.get_pixel(2 * (106 + pad), 2 * (9 + pad)), rendered.get_pixel(0, 0));
    }

    #[test]
    fn resolve_connectors_matches_core_outline_clipping_and_keeps_legacy_unbound() {
        let mut a = library::item("a", Kind::Rectangle, 0., 0.);
        a.width = 200.; a.height = 100.; a.stroke_width = 0.;
        let mut b = library::item("b", Kind::Ellipse, 400., 0.);
        b.width = 200.; b.height = 100.; b.stroke_width = 0.;
        let mut bound = library::item("c1", Kind::Connector, 100., 50.);
        bound.width = 400.; bound.height = 1.;
        bound.points = vec![[0., 0.], [400., 0.]];
        bound.start_binding = Some("a".into());
        bound.end_binding = Some("b".into());
        let mut legacy = library::item("c2", Kind::Connector, 10., 200.);
        legacy.width = 90.; legacy.height = 1.;
        legacy.points = vec![[0., 0.], [90., 0.]];

        let resolved = resolve_connectors(&[a.clone(), b.clone(), bound, legacy.clone()]);
        let c1 = resolved.iter().find(|n| n.id == "c1").unwrap();
        let (exp_a, exp_b) = crate::markup::resolve_connector_endpoints(&a, &b, crate::markup::CONNECTOR_GAP_PX);
        assert!((c1.x + c1.points[0][0] - exp_a[0]).abs() < 1e-6);
        assert!((c1.x + c1.points[1][0] - exp_b[0]).abs() < 1e-6);
        let c2 = resolved.iter().find(|n| n.id == "c2").unwrap();
        assert_eq!(c2, &legacy, "legacy unbound connector renders unchanged");
    }

    #[test]
    fn shell_output_reports_become_one_notice_each() {
        let texts = |msg: &str| -> Vec<String> {
            output_failed(msg).into_iter().filter_map(|e| match e {
                Effect::Notice(t) => Some(format!("notice: {t}")),
                Effect::Error(t) => Some(format!("error: {t}")),
                _ => None,
            }).collect()
        };
        assert_eq!(texts("1"), ["error: Original image file is unavailable."]);
        assert_eq!(texts("3"), ["error: Skipped 3 images without a source file"]);
        assert_eq!(texts("0/3"), ["notice: Exported 3 images"]);
        assert_eq!(texts("0/1"), ["notice: Exported 1 image"]);
        assert_eq!(texts("1/3"), ["notice: Exported 2 images", "error: Skipped 1 images without a source file"]);
        assert_eq!(texts("3/3"), ["error: Skipped 3 images without a source file"]);
        assert_eq!(texts("png"), ["notice: Copied as PNG. Use Save original… for the original file."]);
    }
}

// ---- v2: naming templates, Export images / Export scene, Copy as file, PureRef 1.x copy, CPU board render ----
// docs/plans/2026-12-02-v2.md §2.2 (#31, #110–#113, #141, #155, #176). Originals pass through byte for byte unless
// the user picked a format conversion or "include cropping" for an edited image.

/// Default naming template: the original file name.
pub const DEFAULT_NAME_TEMPLATE: &str = "%1";

/// A setting's boolean value, or `default` when it is missing.
pub(crate) fn setting_bool(core: &Core, key: &str, default: bool) -> bool {
    match core.settings.get(key) {
        Some(crate::settings::Value::Bool(value)) => *value,
        _ => default,
    }
}

/// A setting's whole-number value, or `default` when it is missing.
pub(crate) fn setting_int(core: &Core, key: &str, default: i64) -> i64 {
    match core.settings.get(key) {
        Some(crate::settings::Value::Int(value)) => *value,
        _ => default,
    }
}

/// Expand a PureRef naming template: `%0` sanitized board title, `%1` original stem, `%2` 1-based index
/// zero-padded to the count's width (at least two digits), `%3` `<w>x<h>`. Path separators and `..` are
/// stripped after expansion, so a template never leaves the chosen folder.
pub fn expand_name_template(template: &str, title: &str, stem: &str, index: usize, count: usize, size: (u32, u32)) -> String {
    let digits = count.max(1).to_string().len().max(2);
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        let token = if c == '%' { chars.peek().copied().filter(|d| ('0'..='3').contains(d)) } else { None };
        match token {
            Some(d) => {
                chars.next();
                match d {
                    '0' => out.push_str(&safe_title(title, 100)),
                    '1' => out.push_str(stem),
                    '2' => out.push_str(&format!("{index:0digits$}")),
                    _ => out.push_str(&format!("{}x{}", size.0, size.1)),
                }
            }
            None => out.push(c),
        }
    }
    let mut cleaned: String = out.chars().map(|c| if matches!(c, '/' | '\\') { '_' } else { c }).collect();
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", ".");
    }
    safe_filename_with_ext(&cleaned, "image")
}

/// File format of an exported or converted image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileFormat {
    /// The original file, byte for byte.
    #[default]
    Original,
    /// PNG.
    Png,
    /// JPEG (quality 95, alpha flattened on white).
    Jpg,
    /// BMP.
    Bmp,
}

impl FileFormat {
    /// Every format, in menu order.
    pub const ALL: [FileFormat; 4] = [FileFormat::Original, FileFormat::Png, FileFormat::Jpg, FileFormat::Bmp];

    /// Stable id used in dialogs.
    pub fn id(self) -> &'static str {
        match self {
            FileFormat::Original => "original",
            FileFormat::Png => "png",
            FileFormat::Jpg => "jpg",
            FileFormat::Bmp => "bmp",
        }
    }

    /// Parse [`FileFormat::id`].
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }

    /// File extension, `None` for the original's own.
    pub fn ext(self) -> Option<&'static str> {
        match self {
            FileFormat::Original => None,
            other => Some(other.id()),
        }
    }

    /// MIME of an encoded file in this format.
    pub fn mime(self) -> Option<&'static str> {
        match self {
            FileFormat::Original => None,
            FileFormat::Png => Some("image/png"),
            FileFormat::Jpg => Some("image/jpeg"),
            FileFormat::Bmp => Some("image/bmp"),
        }
    }
}

/// Encode RGBA pixels as `format` (`Original` means PNG here).
#[cfg(feature = "cpu-export")]
pub(crate) fn encode_as(image: &image::RgbaImage, format: FileFormat) -> Result<Vec<u8>> {
    encode_as_quality(image, format, 95)
}

/// [`encode_as`] with an explicit JPEG quality (`1..=100`).
#[cfg(feature = "cpu-export")]
pub(crate) fn encode_as_quality(image: &image::RgbaImage, format: FileFormat, quality: u8) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    match format {
        FileFormat::Jpg => {
            let mut rgb = image::RgbImage::new(image.width(), image.height());
            for (dst, src) in rgb.pixels_mut().zip(image.pixels()) {
                let a = u32::from(src[3]);
                for i in 0..3 {
                    dst[i] = ((u32::from(src[i]) * a + 255 * (255 - a) + 127) / 255) as u8;
                }
            }
            rgb.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100)))?;
        }
        FileFormat::Bmp => image.write_to(&mut out, image::ImageFormat::Bmp)?,
        FileFormat::Png | FileFormat::Original => image.write_to(&mut out, image::ImageFormat::Png)?,
    }
    Ok(out.into_inner())
}

/// Decode an original upright for a user-confirmed conversion (shared with Manage images).
#[cfg(feature = "cpu-export")]
pub(crate) fn decode_upright_rgba(bytes: &[u8]) -> Result<image::RgbaImage> {
    Ok(decode_source(bytes).context(tr("This image format can't be opened"))?.into_rgba8())
}

/// Options of the Export images dialog (`#110`).
#[derive(Clone, Debug, PartialEq)]
pub struct ImagesOptions {
    /// Output format.
    pub format: FileFormat,
    /// Apply crop, mask, flips and adjustments (edited images become a render of what the board shows).
    pub include_cropping: bool,
    /// `%0–%3` naming template.
    pub template: String,
}

impl Default for ImagesOptions {
    fn default() -> Self {
        Self { format: FileFormat::Original, include_cropping: true, template: DEFAULT_NAME_TEMPLATE.into() }
    }
}

/// Images an export writes: the selected images, else every visible image on the board, in board order.
pub fn image_targets<'a>(board: &'a Board, selection: &[String]) -> Vec<&'a Node> {
    let selected = selected_images(board, selection);
    let mut out: Vec<&Node> = if selected.is_empty() {
        board.items().into_iter().filter(|it| !it.hidden && crate::transform::is_image(it)).collect()
    } else {
        selected
    };
    out.retain(|it| it.asset.is_some());
    out
}

/// Pixel size an export of `item` writes, for `%3`.
fn output_size(core: &Core, item: &Node, include_cropping: bool) -> (u32, u32) {
    let asset = item.asset.as_deref().and_then(|id| core.library.assets.get(id));
    let (w, h) = asset.map_or((item.width, item.height), |a| (a.width, a.height));
    let crop = if include_cropping { item.crop.unwrap_or(FULL_CROP) } else { FULL_CROP };
    ((w * crop[2]).round().max(1.0) as u32, (h * crop[3]).round().max(1.0) as u32)
}

/// Names of the files an export writes (`%0–%3` expanded, deduplicated), with the extension each gets.
pub fn export_names(core: &Core, items: &[&Node], opts: &ImagesOptions) -> Vec<String> {
    let title = core.board.as_ref().map(|b| b.title().to_owned()).unwrap_or_default();
    let mut used = BTreeSet::new();
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let asset = item.asset.as_deref().and_then(|id| core.library.assets.get(id));
            let ext = match opts.format.ext() {
                Some(ext) => ext.to_owned(),
                None if opts.include_cropping && edit_snapshot(item).is_some() => "png".to_owned(),
                None => {
                    let name = image_save_name(item, asset, &output_mime(asset, None));
                    name.rsplit_once('.').map_or("png", |(_, ext)| ext).to_owned()
                }
            };
            let stem = expand_name_template(
                &opts.template, &title, &image_original_stem(item, asset), i + 1, items.len(),
                output_size(core, item, opts.include_cropping),
            );
            dedup_file_name(&stem, &ext, &mut used)
        })
        .collect()
}

/// Bytes one image exports as: the original whenever no conversion or cropping applies.
#[cfg(feature = "cpu-export")]
fn export_image_bytes(core: &Core, item: &Node, opts: &ImagesOptions) -> Result<Vec<u8>> {
    if opts.include_cropping && edit_snapshot(item).is_some() {
        let image = processed_image(core, item)?;
        return encode_as(&image, opts.format);
    }
    let hash = item.asset.as_deref().context(tr("Original image file is unavailable."))?;
    let bytes = read_output_original(core, item)?;
    let mime = output_mime(core.library.assets.get(hash), Some(&bytes));
    match opts.format.mime() {
        None => Ok(bytes),
        Some(target) if target == mime => Ok(bytes),
        Some(_) => encode_as(&decode_upright_rgba(&bytes)?, opts.format),
    }
}

/// Write the target images into `folder` (desktop) or hand them to the download sink (web).
pub fn export_images_to(core: &Core, folder: String, opts: &ImagesOptions) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else {
        return vec![Effect::Error(tr("No board is open.").into_owned())];
    };
    let items = image_targets(board, &core.selection);
    if items.is_empty() {
        return vec![Effect::Error(tr("No images could be exported.").into_owned()), Effect::View];
    }
    let names = export_names(core, &items, opts);
    #[cfg(feature = "cpu-export")]
    {
        let mut files = Vec::new();
        let mut failed = 0usize;
        for (item, name) in items.iter().zip(names) {
            match export_image_bytes(core, item, opts) {
                Ok(bytes) => files.push((name, bytes)),
                Err(error) if item.linked_image.is_some() => return vec![Effect::Error(error.to_string()), Effect::View],
                Err(_) => failed += 1,
            }
        }
        if files.is_empty() {
            return vec![Effect::Error(tr("No images could be exported.").into_owned()), Effect::View];
        }
        let mut effects = Vec::new();
        if failed > 0 {
            effects.push(Effect::Notice(trf("Skipped {count} images without a source file", &[("count", &failed.to_string())])));
        }
        let notice = exported_notice(files.len());
        effects.extend([Effect::SaveFiles { folder, files }, Effect::Notice(notice), Effect::View]);
        effects
    }
    #[cfg(not(feature = "cpu-export"))]
    {
        // Web: the shell reads each blob (and renders edits in its worker); format conversion is desktop-only.
        let _ = folder;
        let outputs: Vec<ImageOutput> = items
            .iter()
            .zip(names)
            .filter_map(|(item, name)| {
                let mut out = if opts.include_cropping { image_output(core, item) } else { original_output(core, item) }.ok()?;
                out.name = name;
                Some(out)
            })
            .collect();
        vec![Effect::ImageOutputs { target: OutputTarget::Download, text: String::new(), items: outputs, fallback: None }, Effect::View]
    }
}

/// Start Export images: ask for a folder where the platform has a picker, else download right away.
pub fn start_export_images(core: &Core, purpose: &str, opts: &ImagesOptions) -> Vec<Effect> {
    if core.caps.folder_picker {
        vec![Effect::PickFolder { purpose: purpose.into() }]
    } else {
        export_images_to(core, String::new(), opts)
    }
}

/// Options of the Export scene dialog (`#111`).
#[derive(Clone, Debug, PartialEq)]
pub struct SceneOptions {
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Fill with the canvas colour (else transparent).
    pub background: bool,
    /// Empty border in pixels around the content.
    pub border: u32,
    /// With a selection, also export items parented to the selected ones.
    pub include_children: bool,
}

impl Default for SceneOptions {
    fn default() -> Self {
        Self { width: 1920, height: 1080, background: true, border: 0, include_children: true }
    }
}

/// Largest Export scene side in pixels.
pub const MAX_SCENE_SIDE: u32 = 16384;

/// Items an Export scene draws: the whole board, or the selection (with frame contents and, when asked,
/// every descendant parented to a selected item).
pub fn scene_items(board: &Board, selection: &[String], include_children: bool) -> Vec<Node> {
    if selection.is_empty() {
        return target_items(board, selection);
    }
    let mut out = if include_children {
        target_items(board, selection)
    } else {
        selection.iter().filter_map(|id| board.get(id)).filter(|it| !it.hidden).cloned().collect()
    };
    if include_children {
        let mut ids: BTreeSet<String> = out.iter().map(|it| it.id.clone()).collect();
        loop {
            let added: Vec<Node> = board
                .items()
                .into_iter()
                .filter(|it| !it.hidden && !ids.contains(&it.id) && it.parent_id.as_ref().is_some_and(|p| ids.contains(p)))
                .cloned()
                .collect();
            if added.is_empty() {
                break;
            }
            ids.extend(added.iter().map(|it| it.id.clone()));
            out.extend(added);
        }
    }
    out.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
    out
}

/// Opaque canvas colour of the board.
#[cfg(all(feature = "cpu-export", not(target_arch = "wasm32")))]
fn canvas_rgba(core: &Core) -> [u8; 4] {
    let mut bg = cpu_raster::rgba_from_u32(core.canvas_style().void_color);
    bg[3] = 255;
    bg
}

/// Rasterize `items` in bounded-memory chunks with per-item downscaling to output pixel footprint, fitted
/// inside `width`×`height` minus `border`. `letterbox` keeps the exact output size (content centred);
/// otherwise the PNG is the fitted content plus the border. Works for boards well over `MAX_SVG_MEDIA_BYTES`.
#[cfg(all(feature = "cpu-export", not(target_arch = "wasm32")))]
fn render_items_png(
    core: &Core, items: &[Node], width: u32, height: u32, background: Option<[u8; 4]>, border: u32, letterbox: bool,
    prechecked: Option<&BTreeMap<String, Vec<u8>>>,
) -> Result<Vec<u8>> {
    const CHUNK_MEDIA_BYTES: usize = 16 * 1024 * 1024;
    let (width, height) = (width.clamp(1, MAX_SCENE_SIDE), height.clamp(1, MAX_SCENE_SIDE));
    let border = border.min(width.min(height).saturating_sub(1) / 2);
    let visible: Vec<Node> = items.iter().filter(|it| !it.hidden).cloned().collect();
    ensure!(!visible.is_empty(), "{}", tr("Add something to the board before exporting."));
    let checked;
    let originals = if let Some(prechecked) = prechecked { prechecked } else {
        checked = linked_originals(core, core.board_id.as_deref(), &visible)?;
        &checked
    };
    let resolved = resolve_connectors(&visible);
    let refs: Vec<&Node> = resolved.iter().collect();
    let ext = camera::extent(&refs).context(tr("Add something to the board before exporting."))?;
    let vx = ext[0] - 24.0;
    let vy = ext[1] - 40.0;
    let vw = ((ext[2] - ext[0]) + 48.0).max(1.0);
    let vh = ((ext[3] - ext[1]) + 64.0).max(1.0);
    let inner_w = f64::from(width - 2 * border);
    let inner_h = f64::from(height - 2 * border);
    let fit = (inner_w / vw).min(inner_h / vh);
    let pw = ((vw * fit).round() as u32).clamp(1, width - 2 * border);
    let ph = ((vh * fit).round() as u32).clamp(1, height - 2 * border);
    let max_side = pw.max(ph).max(1);
    let (cw, ch) = if letterbox { (width, height) } else { (pw + 2 * border, ph + 2 * border) };
    let mut canvas = image::RgbaImage::from_pixel(cw, ch, image::Rgba(background.unwrap_or([0; 4])));
    let ox = i64::from((cw.saturating_sub(pw)) / 2);
    let oy = i64::from((ch.saturating_sub(ph)) / 2);

    let flush = |nodes_svg: &mut String, chunk_bytes: &mut usize, canvas: &mut image::RgbaImage| -> Result<()> {
        if nodes_svg.is_empty() {
            return Ok(());
        }
        let svg = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{pw}\" height=\"{ph}\" \
             viewBox=\"{vx} {vy} {vw} {vh}\" shape-rendering=\"geometricPrecision\">{nodes_svg}</svg>"
        );
        nodes_svg.clear();
        *chunk_bytes = 0;
        let content = ref_pur::decode::svg_rgba(svg.as_bytes(), max_side)?;
        drop(svg);
        image::imageops::overlay(canvas, &content, ox, oy);
        Ok(())
    };

    let mut nodes_svg = String::new();
    let mut chunk_bytes = 0usize;
    let mut chunk_urls: BTreeMap<_, (String, bool)> = BTreeMap::new();

    for it in &resolved {
        let mut href: Option<String> = if it.kind == Kind::Image {
            it.url.as_deref().and_then(|u| media::validate_http_url(u).ok())
        } else {
            None
        };
        let mut pre_cropped = false;

        if let Some(asset_id) = it.asset.as_deref() {
            let blob_id = if matches!(it.kind, Kind::Gif | Kind::Video) {
                core.library
                    .assets
                    .get(asset_id)
                    .and_then(|a| a.poster.as_deref())
                    .or(Some(asset_id))
            } else {
                Some(asset_id)
            };
            if let Some(id) = blob_id {
                let target_w = ((it.width * fit).ceil() as u32).clamp(1, max_side);
                let target_h = ((it.height * fit).ceil() as u32).clamp(1, max_side);
                let adjust = it.adjust.filter(|a| !a.is_identity());
                let crop_bits = it.crop.map(|c| c.map(f64::to_bits));
                let key = (id.to_owned(), target_w, target_h, crop_bits, it.adjust_key());
                if let Some((cached_url, cached_cropped)) = chunk_urls.get(&key) {
                    href = Some(cached_url.clone());
                    pre_cropped = *cached_cropped;
                } else if let Some(bytes) = originals.get(id).cloned().or_else(|| library::blob(core, id)).map(portable) {
                    let original_mime = output_mime(core.library.assets.get(id), Some(&bytes));
                    let svg_safe = matches!(
                        original_mime.as_str(),
                        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/svg+xml"
                    );
                    let probed = ref_pur::probe::probe(&bytes);
                    let fast_keep = adjust.is_none()
                        && it.crop.is_none()
                        && svg_safe
                        && bytes.len() <= 256 * 1024
                        && probed.as_ref().is_some_and(|p| {
                            p.orientation <= 1 && p.width <= target_w && p.height <= target_h
                        });
                    let prepared: Option<(String, Vec<u8>, bool)> = if fast_keep {
                        Some((original_mime, bytes, false))
                    } else {
                        match decode_source(&bytes) {
                            Ok(decoded) => {
                                drop(bytes);
                                let mut image = decoded.into_rgba8();
                                if let Some(adjust) = adjust {
                                    cpu_svg::adjust_source(&mut image, &adjust, it.crop);
                                }
                                let mut cropped = false;
                                if let Some(c) = it.crop {
                                    let (iw, ih) = image.dimensions();
                                    if iw > 0 && ih > 0 {
                                        let cx = ((c[0].clamp(0.0, 1.0) * f64::from(iw)).floor() as u32)
                                            .min(iw.saturating_sub(1));
                                        let cy = ((c[1].clamp(0.0, 1.0) * f64::from(ih)).floor() as u32)
                                            .min(ih.saturating_sub(1));
                                        let cw_px = ((c[2].clamp(0.0, 1.0) * f64::from(iw)).round().max(1.0) as u32)
                                            .min(iw.saturating_sub(cx))
                                            .max(1);
                                        let ch_px = ((c[3].clamp(0.0, 1.0) * f64::from(ih)).round().max(1.0) as u32)
                                            .min(ih.saturating_sub(cy))
                                            .max(1);
                                        image = image::imageops::crop_imm(&image, cx, cy, cw_px, ch_px).to_image();
                                        cropped = true;
                                    }
                                }
                                let (rw, rh) = image.dimensions();
                                if rw > target_w || rh > target_h {
                                    image = image::imageops::resize(
                                        &image,
                                        rw.min(target_w),
                                        rh.min(target_h),
                                        image::imageops::FilterType::Triangle,
                                    );
                                }
                                let encoded = png_bytes(&image)?;
                                Some(("image/png".to_owned(), encoded, cropped))
                            }
                            Err(e) if adjust.is_some() => return Err(e),
                            Err(_) if svg_safe && bytes.len() <= CHUNK_MEDIA_BYTES => {
                                Some((original_mime, bytes, false))
                            }
                            Err(_) => None,
                        }
                    };
                    if let Some((mime, encoded, cropped)) = prepared {
                        if chunk_bytes > 0 && chunk_bytes.saturating_add(encoded.len()) > CHUNK_MEDIA_BYTES {
                            flush(&mut nodes_svg, &mut chunk_bytes, &mut canvas)?;
                            chunk_urls.clear();
                        }
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&encoded);
                        let url = format!("data:{mime};base64,{b64}");
                        chunk_bytes = chunk_bytes.saturating_add(encoded.len());
                        chunk_urls.insert(key, (url.clone(), cropped));
                        href = Some(url);
                        pre_cropped = cropped;
                    }
                }
            }
        }

        if pre_cropped {
            let mut stripped = it.clone();
            stripped.crop = None;
            nodes_svg.push_str(&cpu_svg::svg_node(&stripped, href.as_deref()));
        } else {
            nodes_svg.push_str(&cpu_svg::svg_node(it, href.as_deref()));
        }
        if chunk_bytes >= CHUNK_MEDIA_BYTES {
            flush(&mut nodes_svg, &mut chunk_bytes, &mut canvas)?;
            chunk_urls.clear();
        }
    }

    flush(&mut nodes_svg, &mut chunk_bytes, &mut canvas)?;
    png_bytes(&canvas)
}

/// CPU PNG of the whole board at exactly `width`×`height` on the canvas colour, for `.pur` thumbnails and
/// `-c exportScene` (`#155`, `#176`).
#[cfg(all(feature = "cpu-export", not(target_arch = "wasm32")))]
pub fn render_board_png_cpu(core: &Core, width: u32, height: u32) -> Result<Vec<u8>> {
    let board = core.board.as_ref().context(tr("No board is open."))?;
    let items = target_items(board, &[]);
    render_items_png(core, &items, width, height, Some(canvas_rgba(core)), 0, true, None)
}

/// CPU board rendering needs `resvg`, which only native builds carry.
#[cfg(not(all(feature = "cpu-export", not(target_arch = "wasm32"))))]
pub fn render_board_png_cpu(_core: &Core, _width: u32, _height: u32) -> Result<Vec<u8>> {
    anyhow::bail!("CPU board rendering is not available in this build")
}

/// Side of the scene thumbnail a `.pur` export embeds.
pub const SCENE_THUMB_SIDE: u32 = 256;

/// The `.pur` scene thumbnail (`generateSceneThumbnails`, `#155`): the board fitted in 256 px, or `None`.
#[cfg(all(feature = "cpu-export", not(target_arch = "wasm32")))]
#[cfg(test)]
pub(crate) fn scene_thumbnail_png(core: &Core, items: &[Node]) -> Option<Vec<u8>> {
    scene_thumbnail_with_originals(core, items, &BTreeMap::new())
}

#[cfg(all(feature = "cpu-export", not(target_arch = "wasm32")))]
pub(crate) fn scene_thumbnail_with_originals(
    core: &Core, items: &[Node], originals: &BTreeMap<String, Vec<u8>>,
) -> Option<Vec<u8>> {
    if !setting_bool(core, "generateSceneThumbnails", true) {
        return None;
    }
    let visible: Vec<Node> = items.iter().filter(|it| !it.hidden).cloned().collect();
    render_items_png(core, &visible, SCENE_THUMB_SIDE, SCENE_THUMB_SIDE, Some(canvas_rgba(core)), 0, false, Some(originals)).ok()
}

/// Export scene: a PNG of the board or selection at the dialog's size.
pub fn export_scene(core: &Core, opts: &SceneOptions) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else {
        return vec![Effect::Error(tr("No board is open.").into_owned())];
    };
    let items = scene_items(board, &core.selection, opts.include_children);
    if items.is_empty() {
        return vec![Effect::Error(tr("Add something to the board before exporting.").into_owned())];
    }
    let name = format!("{}.png", safe_title(board.title(), 100));
    #[cfg(all(feature = "cpu-export", not(target_arch = "wasm32")))]
    {
        let background = opts.background.then(|| canvas_rgba(core));
        match render_items_png(core, &items, opts.width, opts.height, background, opts.border, true, None) {
            Ok(bytes) => vec![Effect::SaveFile { name, bytes }, Effect::View],
            Err(err) => vec![Effect::Error(err.to_string()), Effect::View],
        }
    }
    #[cfg(not(all(feature = "cpu-export", not(target_arch = "wasm32"))))]
    {
        // Web: the shell renderer rasterizes the fitted rect (transparent, no letterbox).
        let Some((rect, _)) = selection_rect(&items) else {
            return vec![Effect::Error(tr("Add something to the board before exporting.").into_owned())];
        };
        let scale = (f64::from(opts.width.clamp(1, MAX_SCENE_SIDE)) / rect[2].max(1.0))
            .min(f64::from(opts.height.clamp(1, MAX_SCENE_SIDE)) / rect[3].max(1.0));
        vec![Effect::RenderPng { name, rect, scale, items: items.into_iter().map(|it| it.id).collect() }]
    }
}

/// `clipboardMaxImagePx` (`#141`): longest side of a rendered clipboard image, `0` = no limit.
pub fn clipboard_max_px(core: &Core) -> u32 {
    setting_int(core, "clipboardMaxImagePx", 10_000).clamp(0, 32_768) as u32
}

/// Scale a rendered PNG down so its longest side is at most `max_px` (`0` keeps it).
#[cfg(feature = "cpu-export")]
fn cap_render(bytes: Vec<u8>, max_px: u32) -> Vec<u8> {
    if max_px == 0 {
        return bytes;
    }
    let Ok(image) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) else { return bytes };
    let longest = image.width().max(image.height());
    if longest <= max_px {
        return bytes;
    }
    let f = f64::from(max_px) / f64::from(longest);
    let w = ((f64::from(image.width()) * f).round() as u32).max(1);
    let h = ((f64::from(image.height()) * f).round() as u32).max(1);
    let small = image::imageops::resize(&image.into_rgba8(), w, h, image::imageops::FilterType::Lanczos3);
    png_bytes(&small).unwrap_or(bytes)
}

/// `CopyAsFile` (`#113`): the selected images as files on the clipboard — originals byte for byte, edited
/// images as a PNG render capped by `clipboardMaxImagePx`.
#[cfg(feature = "cpu-export")]
pub fn copy_as_file(core: &mut Core) -> Vec<Effect> {
    let Some(board) = core.board.as_ref() else {
        return vec![Effect::Error(tr("No board is open.").into_owned())];
    };
    let images = selected_images(board, &core.selection);
    if images.is_empty() {
        return vec![Effect::Error(tr("Select a single image or GIF.").into_owned())];
    }
    let max_px = clipboard_max_px(core);
    let mut used = BTreeSet::new();
    let mut files = Vec::new();
    for item in images {
        let (name, _, bytes) = match image_output_bytes(core, item) {
            Ok(output) => output,
            Err(error) if item.linked_image.is_some() => return vec![Effect::Error(error.to_string())],
            Err(_) => continue,
        };
        let bytes = if edit_snapshot(item).is_some() { cap_render(bytes, max_px) } else { bytes };
        let asset = item.asset.as_deref().and_then(|id| core.library.assets.get(id));
        let ext = name.rsplit_once('.').map_or("png", |(_, ext)| ext).to_owned();
        files.push((dedup_file_name(&image_original_stem(item, asset), &ext, &mut used), bytes));
    }
    if files.is_empty() {
        return vec![Effect::Error(tr("Original image file is unavailable.").into_owned())];
    }
    vec![Effect::CopyFiles(files), Effect::View]
}

/// Web: browsers cannot put files on the clipboard, so this copies the image itself.
#[cfg(not(feature = "cpu-export"))]
pub fn copy_as_file(core: &mut Core) -> Vec<Effect> {
    copy_image(core)
}

/// `ExportPurLegacy` (`#112`): a PureRef 1.x `.pur` copy, warning when images become PNG in that copy.
pub fn export_pur_legacy(core: &mut Core) -> Vec<Effect> {
    library::export_pur_legacy(core)
}

#[cfg(all(test, feature = "cpu-export"))]
mod v2_tests {
    use super::*;
    use crate::library::tests::{setup, successful};

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 40, 255]));
        png_bytes(&img).unwrap()
    }

    fn board_with_images(names: &[(&str, Vec<u8>)]) -> Core {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "My Board", ""));
        for (name, bytes) in names {
            successful(library::file(&mut core, "add-media", name, bytes.clone()));
        }
        core.selection.clear();
        core
    }

    #[test]
    fn name_template_expands_tokens_and_strips_traversal() {
        let cases = [
            ("%1", "shot", 1, 3, "shot"),
            ("%0-%2", "shot", 4, 9, "My Board-04"),
            ("%2_%1", "a", 7, 120, "007_a"),
            ("%1@%3", "a", 1, 1, "a@640x480"),
            ("../../%1", "x", 1, 1, "_._x"),
            ("..\\%1/..", "x", 1, 1, "_x_"),
            ("100%", "x", 1, 1, "100%"),
            ("", "x", 1, 1, "image"),
            // Windows device names get a prefix; look-alikes do not.
            ("%1", "con", 1, 1, "_con"),
            ("%1", "Lpt9.v2", 1, 1, "_Lpt9.v2"),
            ("%1", "console", 1, 1, "console"),
            ("%1", "com0", 1, 1, "com0"),
        ];
        for (template, stem, index, count, want) in cases {
            let got = expand_name_template(template, "My Board", stem, index, count, (640, 480));
            assert_eq!(got, want, "{template}");
            assert!(!got.contains('/') && !got.contains('\\') && !got.contains(".."), "{got}");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_packed_png_leaves_the_board_as_a_png() {
        let (image, png) = crate::pack::tests::photo(true, None);
        let kept = crate::pack::pack(&png).unwrap();
        for (name, out_name, out_mime) in [("shot.png", "shot.png", "image/png"), ("shot", "shot.png", "image/png")] {
            let core = board_with_images(&[(name, kept.clone())]);
            let item = core.board().unwrap().items().into_iter().find(|n| n.kind == Kind::Image).unwrap().clone();
            let (saved, mime, bytes) = image_output_bytes(&core, &item).unwrap();
            assert_eq!((saved.as_str(), mime.as_str()), (out_name, out_mime));
            assert_eq!(image::load_from_memory(&bytes).unwrap().into_rgba8(), image);
            assert_eq!(export_names(&core, &[&item], &ImagesOptions::default()), [out_name]);
            assert_eq!(library::sniff_mime_and_dims(&export_image_bytes(&core, &item, &ImagesOptions::default()).unwrap()).0, out_mime);
        }
    }

    #[test]
    fn export_images_keep_originals_and_convert_only_when_asked() {
        let original = png(8, 6);
        let mut core = board_with_images(&[("red.png", original.clone()), ("blue.png", png(4, 4))]);
        let opts = ImagesOptions { template: "%0_%2".into(), ..ImagesOptions::default() };
        let effects = export_images_to(&core, "/tmp/out".into(), &opts);
        let files = effects.iter().find_map(|e| match e { Effect::SaveFiles { files, .. } => Some(files.clone()), _ => None }).unwrap();
        assert_eq!(files.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["My Board_01.png", "My Board_02.png"]);
        assert_eq!(files[0].1, original, "original bytes pass through untouched");

        let jpg = ImagesOptions { format: FileFormat::Jpg, ..ImagesOptions::default() };
        let effects = export_images_to(&core, "/tmp/out".into(), &jpg);
        let files = effects.iter().find_map(|e| match e { Effect::SaveFiles { files, .. } => Some(files.clone()), _ => None }).unwrap();
        assert_eq!(files[0].0, "red.jpg");
        assert_eq!(library::sniff_mime_and_dims(&files[0].1).0, "image/jpeg");

        // A cropped image: with cropping it exports the crop's pixels, without it the original.
        let id = core.board().unwrap().items().iter().find(|n| n.kind == Kind::Image).unwrap().id.clone();
        let mut node = core.board().unwrap().get(&id).unwrap().clone();
        node.crop = Some([0.0, 0.0, 0.5, 0.5]);
        successful(core.commit_board(ref_editor::Command::Put { items: vec![node] }));
        core.selection = vec![id];
        let cropped = export_images_to(&core, String::new(), &ImagesOptions { template: "%1 %3".into(), ..ImagesOptions::default() });
        let files = cropped.iter().find_map(|e| match e { Effect::SaveFiles { files, .. } => Some(files.clone()), _ => None }).unwrap();
        let (_, w, h) = library::sniff_mime_and_dims(&files[0].1);
        assert_eq!((files[0].0.as_str(), w, h), ("red 4x3.png", 4.0, 3.0));
        let uncropped = export_images_to(&core, String::new(), &ImagesOptions { include_cropping: false, ..ImagesOptions::default() });
        let files = uncropped.iter().find_map(|e| match e { Effect::SaveFiles { files, .. } => Some(files.clone()), _ => None }).unwrap();
        assert_eq!(files[0].1, original);
    }

    #[test]
    fn render_board_png_cpu_has_the_exact_size_and_scene_export_letterboxes() {
        let core = board_with_images(&[("red.png", png(40, 20))]);
        let bytes = render_board_png_cpu(&core, 200, 100).unwrap();
        let img = image::load_from_memory(&bytes).unwrap().into_rgba8();
        assert_eq!(img.dimensions(), (200, 100));
        let centre = img.get_pixel(100, 50).0;
        assert!(centre[0] > 150 && centre[1] < 80, "the image is drawn: {centre:?}");

        let opts = SceneOptions { width: 300, height: 300, background: false, border: 10, include_children: true };
        let effects = export_scene(&core, &opts);
        let Some(Effect::SaveFile { name, bytes }) = effects.first() else { panic!("{effects:?}") };
        let img = image::load_from_memory(bytes).unwrap().into_rgba8();
        assert_eq!((name.as_str(), img.dimensions()), ("My Board.png", (300, 300)));
        assert_eq!(img.get_pixel(0, 0).0[3], 0, "no background: transparent corners");
    }

    #[test]
    fn export_scene_and_cpu_render_handle_boards_over_64_mib() {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *slot = c;
        }
        let crc32 = |parts: &[&[u8]]| -> u32 {
            let mut crc = 0xffff_ffffu32;
            for part in parts {
                for &b in *part {
                    crc = table[((crc ^ u32::from(b)) & 0xff) as usize] ^ (crc >> 8);
                }
            }
            !crc
        };
        // Valid 128×128 PNG padded with a compliant ancillary `tEXt` chunk so each blob is ~3 MiB
        // (24 distinct blobs = ~72 MiB > 64 MiB MAX_SVG_MEDIA_BYTES) while decoding in milliseconds.
        let base = png(128, 128);
        let iend = base.len() - 12;
        let pad_zeros = vec![b'x'; 3_000_000];
        let padded_png = |tag: u8| -> Vec<u8> {
            let mut data = Vec::with_capacity(pad_zeros.len() + 6);
            data.extend_from_slice(&[b'p', b'0' + (tag / 10), b'0' + (tag % 10), 0]);
            data.extend_from_slice(&pad_zeros);
            let mut out = Vec::with_capacity(base.len() + data.len() + 12);
            out.extend_from_slice(&base[..iend]);
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(b"tEXt");
            out.extend_from_slice(&data);
            out.extend_from_slice(&crc32(&[b"tEXt", &data]).to_be_bytes());
            out.extend_from_slice(&base[iend..]);
            out
        };

        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Huge Board", ""));
        let mut total_bytes = 0usize;
        for i in 0..24u8 {
            let blob = padded_png(i);
            total_bytes += blob.len();
            successful(library::file(&mut core, "add-media", &format!("tile_{i:02}.png"), blob));
        }
        assert!(total_bytes > MAX_SVG_MEDIA_BYTES, "fixture must exceed 64 MiB ({total_bytes})");
        let items = target_items(core.board().unwrap(), &[]);
        assert!(build_svg(&core, &items).is_err(), "standalone SVG still enforces the 64 MiB cap");

        let cpu_png = render_board_png_cpu(&core, 640, 360).expect("CPU board render succeeds over 64 MiB");
        let img = image::load_from_memory(&cpu_png).unwrap().into_rgba8();
        assert_eq!(img.dimensions(), (640, 360));

        let opts = SceneOptions { width: 640, height: 360, background: true, border: 0, include_children: true };
        let effects = export_scene(&core, &opts);
        assert!(matches!(effects.first(), Some(Effect::SaveFile { bytes, .. }) if !bytes.is_empty()), "{effects:?}");
        assert!(scene_thumbnail_png(&core, &items).is_some(), ".pur scene thumbnail also succeeds over 64 MiB");
    }

    #[test]
    fn scene_items_follow_parents_only_with_include_children() {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Parents", ""));
        let parent = library::item("p", Kind::Note, 0., 0.);
        let mut child = library::item("c", Kind::Note, 400., 0.);
        child.parent_id = Some("p".into());
        let mut grandchild = library::item("g", Kind::Note, 800., 0.);
        grandchild.parent_id = Some("c".into());
        successful(core.commit_board(ref_editor::Command::Put { items: vec![parent, child, grandchild] }));
        let board = core.board().unwrap();
        let ids = |items: Vec<Node>| items.into_iter().map(|n| n.id).collect::<BTreeSet<_>>();
        assert_eq!(ids(scene_items(board, &["p".into()], true)), ["c", "g", "p"].map(String::from).into());
        assert_eq!(ids(scene_items(board, &["p".into()], false)), ["p"].map(String::from).into());
    }

    #[test]
    fn copy_as_file_copies_originals_and_caps_edited_renders() {
        let original = png(30, 10);
        let mut core = board_with_images(&[("wide.png", original.clone())]);
        let id = core.board().unwrap().items()[0].id.clone();
        core.selection = vec![id.clone()];
        let effects = copy_as_file(&mut core);
        assert!(matches!(effects.first(), Some(Effect::CopyFiles(files)) if files == &vec![("wide.png".to_owned(), original.clone())]), "{effects:?}");

        let mut node = core.board().unwrap().get(&id).unwrap().clone();
        node.flip_x = true;
        successful(core.commit_board(ref_editor::Command::Put { items: vec![node] }));
        core.settings.set("clipboardMaxImagePx", crate::settings::Value::Int(15)).unwrap();
        let effects = copy_as_file(&mut core);
        let Some(Effect::CopyFiles(files)) = effects.first() else { panic!("{effects:?}") };
        let (_, w, h) = library::sniff_mime_and_dims(&files[0].1);
        assert_eq!((w, h), (15.0, 5.0), "an edited render is capped to the clipboard limit");
    }
}
