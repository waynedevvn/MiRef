//! Reads a real board, never writes it, and draws its items by the same rules as Studio's scene.
use crate::frame::{Draw, Frame, Node, Picture, ROOT, Run, Shape, color};
use crate::text;
use ref_editor::{Kind, Node as Item, ShapeKind, StrokeStyle, TagShape, TextRun};
use ref_core::heads::HeadShape;
use ref_core::{markup, theme};
use std::path::Path;

pub const WORLD: u32 = 1;
pub const GRID: u32 = 2;
pub const SELECTION: u32 = 3;
pub const SHEET: u32 = 4;
/// Second grid layer, drawn over the sheet with the stronger ink PureRef uses on its Canvas.
pub const GRID_SHEET: u32 = 5;
/// First node ID of the group background fills (one per slot); far above item IDs, below live ink.
pub const GROUP_FILL: u32 = 0x3000_0000;
const FIRST: u32 = 16;
// Item IDs end well below this range (four nodes per item, 100,000 items).
pub(crate) const LIVE_INK: u32 = 0x4000_0000;
const LIVE_INK_TAIL: u32 = LIVE_INK + 1;
const LIVE_INK_PARTS: u32 = LIVE_INK + 2;
const IDENTITY: [f64; 6] = [1., 0., 0., 1., 0., 0.];
const SHADOW_COLOR: u32 = 0x0000_0026;
const SHADOW_OFFSET: [f64; 2] = [6., 8.];


pub fn is_text(item: &Item) -> bool { matches!(item.kind, Kind::Text | Kind::Note) }
fn swatch_band(i: &Item) -> f64 { ref_core::text::swatch_rows(i).band }
fn is_media(item: &Item) -> bool { matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video) }
pub(crate) fn body(index: usize) -> u32 { FIRST + index as u32 * 4 }

fn transform(i: &Item) -> [f64; 6] {
    let (s, c) = i.rotation.to_radians().sin_cos();
    let (fx, fy) = (if i.flip_x { -1. } else { 1. }, if i.flip_y { -1. } else { 1. });
    let (a, b, cc, d) = (c * fx, s * fx, -s * fy, c * fy);
    let (w, h) = (i.width / 2., i.height / 2.);
    [a, b, cc, d, i.x + w - a * w - cc * h, i.y + h - b * w - d * h]
}
pub fn place(f: &mut Frame, index: usize, i: &Item, visible: bool, cropping: bool) {
    let kind = if is_media(i) && i.asset.is_some() { 2 } else { 1 };
    let mut m = transform(i);
    if kind == 2 && cropping {
        let [x, y, _, _] = ref_core::transform::crop_preview_rect(i);
        m[4] += m[0] * x + m[2] * y;
        m[5] += m[1] * x + m[3] * y;
    }
    f.node(&Node { id: body(index), parent: WORLD, kind, visible, z: i.z, order: index as u32, m, alpha: i.opacity.clamp(0., 1.) as f32 });
}
fn child(f: &mut Frame, id: u32, parent: u32, kind: u8, visible: bool, z: f64, m: [f64; 6]) {
    f.node(&Node { id, parent, kind, visible, z, order: 0, m, alpha: 1. });
}

/// Draws the local ink stroke in progress. A retained stroke sends each frozen part once as its own
/// node (`parts_sent` of them are already on screen) and re-sends only the tail; a translucent or
/// shadowed stroke sends every contour in one tail draw so overlaps never blend twice. Graphics of
/// parts at `parts_sent..stale` belong to an earlier stroke and are emptied. Returns the parts on screen.
pub(crate) fn live_ink(f: &mut Frame, ink: Option<ref_core::ink::LiveInk<'_>>, parts_sent: usize, stale: usize) -> usize {
    let origin = ink.as_ref().map_or([0.0, 0.0], |ink| ink.origin);
    child(f, LIVE_INK, WORLD, 1, ink.is_some(), 9_007_199_254_740_992., [1., 0., 0., 1., origin[0], origin[1]]);
    child(f, LIVE_INK_TAIL, LIVE_INK, 1, ink.is_some(), 0., IDENTITY);
    let clear = |f: &mut Frame, parts: std::ops::Range<usize>| {
        for index in parts {
            f.graphics(LIVE_INK_PARTS + index as u32, &[]);
        }
    };
    let Some(ink) = ink.filter(|ink| color(ink.stroke) & 255 != 0) else {
        f.graphics(LIVE_INK_TAIL, &[]);
        clear(f, 0..parts_sent.max(stale));
        return 0;
    };
    let color = color(ink.stroke);
    if !ink.retained {
        clear(f, 0..parts_sent.max(stale));
        let contours = ink.parts.iter().flatten().chain(ink.tail);
        let outline = to_subpaths(contours.clone(), true, [0., 0.]);
        let mut draws = Vec::with_capacity(2);
        let shadow;
        if ink.shadow {
            shadow = to_subpaths(contours, true, SHADOW_OFFSET);
            draws.push(Draw { shape: Shape::WindingPaths(&shadow), fill: SHADOW_COLOR, stroke: 0, width: 0. });
        }
        draws.push(Draw { shape: Shape::WindingPaths(&outline), fill: color, stroke: 0, width: 0. });
        f.graphics(LIVE_INK_TAIL, &draws);
        return 0;
    }
    let sent = parts_sent.min(ink.parts.len());
    for (index, part) in ink.parts.iter().enumerate().skip(sent) {
        let id = LIVE_INK_PARTS + index as u32;
        let outline = to_subpaths(part.iter(), true, [0., 0.]);
        child(f, id, LIVE_INK, 1, true, index as f64 + 1., IDENTITY);
        f.graphics(id, &[Draw { shape: Shape::WindingPaths(&outline), fill: color, stroke: 0, width: 0. }]);
    }
    clear(f, ink.parts.len()..stale);
    let outline = to_subpaths(ink.tail.iter(), true, [0., 0.]);
    f.graphics(LIVE_INK_TAIL, &[Draw { shape: Shape::WindingPaths(&outline), fill: color, stroke: 0, width: 0. }]);
    ink.parts.len()
}

pub fn content(f: &mut Frame, index: usize, i: &Item, hide_text: bool, cropping: bool, style: ref_core::CanvasStyle) {
    let id = body(index);
    let (w, h) = (i.width as f32, i.height as f32);
    if let Some(source) = i.asset.as_deref().filter(|_| is_media(i)) {
        media_content(f, index, i, cropping, source, false, false);
    } else if matches!(i.kind, Kind::Table) {
        table(f, id, i);
    } else if i.kind == Kind::Chip {
        tag_shape(f, id, i, w, h);
    } else {
        shapes(f, id, i, w, h, style);
    }
    if is_text(i) || matches!(i.kind, Kind::Rectangle | Kind::Ellipse) { rich_text(f, id, i, hide_text); }
    else if matches!(i.kind, Kind::Frame | Kind::Page | Kind::Chip | Kind::Swatch | Kind::Embed) { label(f, id, i, style); }
}

fn tag_shape(f: &mut Frame, id: u32, item: &Item, w: f32, h: f32) {
    let fill = color(&item.fill);
    let rect = [0., 0., w, h];
    let radius = (h * 0.16).min(w / 2.);
    let flag;
    let draw = match item.tag_shape {
        TagShape::Pill => Draw { shape: Shape::Round(rect, (h / 2.).min(w / 2.)), fill, stroke: 0, width: 0. },
        TagShape::Label => Draw { shape: Shape::Round(rect, radius), fill, stroke: 0, width: 0. },
        TagShape::Flag => {
            let tip = ref_core::text::tag_flag_tip(item);
            let (x, y) = (f64::from(w), f64::from(h));
            flag = [(true, vec![[0., 0.], [x - tip, 0.], [x, y / 2.], [x - tip, y], [0., y]])];
            Draw { shape: Shape::Paths(&flag), fill, stroke: 0, width: 0. }
        }
        TagShape::Dot => {
            let dot = ref_core::text::tag_dot_diameter(item) as f32;
            let x = (item.font_size as f32 * 10. / 11.).min(w - dot);
            Draw { shape: Shape::Ellipse([x, (h - dot) / 2., dot, dot]), fill, stroke: 0, width: 0. }
        }
        TagShape::Outline => {
            let line = (item.font_size as f32 / 11.).min(w.min(h) / 2.);
            let inset = line / 2.;
            Draw { shape: Shape::Round([inset, inset, w - line, h - line], radius), fill: 0, stroke: fill, width: line }
        }
    };
    f.graphics(id, &[draw]);
}

fn tag_ink(item: &Item, style: ref_core::CanvasStyle) -> &str {
    if let Some(ink) = item.text_color.as_deref() {
        return ink;
    }
    let board = if style.sheet_fill & 255 == 0 { style.void_color } else { style.sheet_fill };
    let fill = if matches!(item.tag_shape, TagShape::Dot | TagShape::Outline) { 0 } else { color(&item.fill) };
    let opacity = f64::from(fill & 255) / 255.;
    let linear = |shift| {
        let background = if board & 255 == 0 { if style.dark_canvas { 24. } else { 245. } } else { f64::from((board >> shift) & 255u32) };
        let srgb = (f64::from((fill >> shift) & 255u32) * opacity + background * (1. - opacity)) / 255.;
        if srgb <= 0.04045 { srgb / 12.92 } else { ((srgb + 0.055) / 1.055).powf(2.4) }
    };
    let luminance = 0.2126 * linear(24) + 0.7152 * linear(16) + 0.0722 * linear(8);
    if luminance > 0.179 { "#000000" } else { "#ffffff" }
}

/// Draw image pixels using the item's geometry and the resolved source's media type.
pub(crate) fn media_content(f: &mut Frame, index: usize, i: &Item, cropping: bool, source: &str, preview: bool, arriving: bool) {
    let media = match (preview, i.kind) { (false, Kind::Gif) => 1, (false, Kind::Video) => 2, _ => 0 };
    let crop = if cropping { [0., 0., 1., 1.] } else { i.crop.unwrap_or([0., 0., 1., 1.]) }.map(|v| v as f32);
    let size = if cropping {
        let [_, _, w, h] = ref_core::transform::crop_preview_rect(i);
        [w as f32, h as f32]
    } else {
        [i.width as f32, i.height as f32]
    };
    let flags = i.nearest as u8 | (i.grayscale as u8) << 1 | ((media != 0) as u8) << 2 | (arriving as u8) << 6;
    let (crop_shape, crop_mask) = if cropping {
        (0, None)
    } else {
        match i.crop_shape {
            ref_editor::CropShape::Rect => (0, None),
            ref_editor::CropShape::Ellipse => (1, None),
            ref_editor::CropShape::Lasso => (2, i.crop_mask.as_deref()),
        }
    };
    f.image(body(index), &Picture {
        source, media, size, crop, flags,
        crop_shape, crop_mask, adjust: i.adjust.as_ref(), radius: if i.rounded && !cropping { 12. } else { 0. },
    });
}

fn to_subpaths<'a>(
    paths: impl IntoIterator<Item = &'a Vec<[f32; 2]>>,
    closed: bool,
    offset: [f64; 2],
) -> Vec<(bool, Vec<[f64; 2]>)> {
    paths
        .into_iter()
        .filter(|pts| pts.len() >= 2)
        .map(|pts| {
            let converted = pts
                .iter()
                .map(|p| [f64::from(p[0]) + offset[0], f64::from(p[1]) + offset[1]])
                .collect();
            (closed, converted)
        })
        .collect()
}

/// Whether a note's box is painted (its corner radius then follows the zoom).
pub fn has_box(i: &Item) -> bool {
    let boxed = matches!(i.kind, Kind::Note) || (matches!(i.kind, Kind::Text) && i.text_color.is_some());
    boxed && (color(&i.fill) & 255 != 0 || i.stroke_width > 0.)
}

/// Re-draw only a note's box (the zoom changed its screen-constant corner radius); the text nodes stay as they are.
pub fn note_box(f: &mut Frame, index: usize, i: &Item, style: ref_core::CanvasStyle) {
    shapes(f, body(index), i, i.width as f32, i.height as f32, style);
}

/// Text-note corner radius in screen points (PureRef side by side, 02/12: ~4 pt at any zoom; compact notes ~8 pt).
const NOTE_RADIUS: f32 = 4.;
const NOTE_RADIUS_COMPACT: f32 = 8.;
/// Zoomed out, PureRef's note corners shrink with the note (nearly square), not pills: cap at 8% of its height.
const NOTE_RADIUS_MAX_FRACTION: f32 = 0.08;

/// Fill, border colour and border width of a frame: its own where set, else a soft default.
fn frame_look(i: &Item, fill: u32, stroke: u32, line: f32, style: ref_core::CanvasStyle) -> (u32, u32, f32) {
    let border = if stroke != 0 && line > 0. {
        stroke
    } else if fill & 0xff != 0 {
        fill | 0xff
    } else {
        color("#a3aebe")
    };
    let line = if line > 0. && stroke != 0 { line } else { (1.5 / style.zoom.max(0.05)) as f32 };
    // The tint stays faint whatever colour the picker stored.
    // A compact frame is a screen of a layout, not a section: its fill is its background.
    let alpha = if fill & 0xff == 0 { 0x14 } else if i.compact { fill & 0xff } else { (fill & 0xff).min(0x24) };
    let base = if fill & 0xff != 0 { fill } else { border };
    ((base & 0xffff_ff00) | alpha, border, line)
}

fn shapes(f: &mut Frame, id: u32, i: &Item, w: f32, h: f32, style: ref_core::CanvasStyle) {
    // A text item uses `fill` as its ink until it has `textColor`; only then is `fill` a box behind the text.
    let boxed = matches!(i.kind, Kind::Note) || (matches!(i.kind, Kind::Text) && i.text_color.is_some());
    let fill = if matches!(i.kind, Kind::Text) && !boxed { 0 } else { color(&i.fill) };
    let (stroke, line) = if i.stroke_width > 0. { (color(&i.stroke), i.stroke_width as f32) } else { (0, 0.) };
    // A frame is a section: it always shows a border and a faint tint, even when saved with neither.
    let (fill, stroke, line) = if i.kind == Kind::Frame { frame_look(i, fill, stroke, line, style) } else { (fill, stroke, line) };
    let radius = if is_text(i) { (h * NOTE_RADIUS_MAX_FRACTION).min(if i.compact { NOTE_RADIUS_COMPACT } else { NOTE_RADIUS } / ref_core::group_fill::radius_zoom(style.zoom) as f32) } else if i.rounded { 12. } else { 0. };
    let rect = [0., 0., w, h];

    let is_shape = matches!(i.kind, Kind::Rectangle | Kind::Ellipse);
    let is_path = matches!(i.kind, Kind::Path | Kind::Connector);
    let path_ink = if is_path {
        markup::path_ink(i).map_or(0, |(rgb, alpha)| (rgb << 8) | (alpha * 255.0).round() as u32)
    } else {
        0
    };
    let shape_kind = if is_shape { markup::resolved_shape(i) } else { ShapeKind::Rectangle };
    let outline_f32 = if is_shape { markup::shape_outline(i) } else { Vec::new() };
    let outline_closed = if is_shape { to_subpaths(&outline_f32, true, [0., 0.]) } else { Vec::new() };
    let shape_stroke_expanded = if is_shape && stroke != 0 && line > 0. && i.stroke_style != StrokeStyle::Solid {
        markup::expand_stroke_style(&outline_f32, i.stroke_style, line, markup::stroke_seed(i), true)
    } else {
        Vec::new()
    };
    let shape_stroke_paths = to_subpaths(&shape_stroke_expanded, false, [0., 0.]);
    let shadow_shape_fill_paths = if is_shape
        && i.shadow
        && fill != 0
        && !(shape_kind == ShapeKind::Ellipse && i.stroke_style == StrokeStyle::Solid)
    {
        to_subpaths(&outline_f32, true, SHADOW_OFFSET)
    } else {
        Vec::new()
    };
    let shadow_shape_stroke_paths = if is_shape && i.shadow && fill == 0 && stroke != 0 && line > 0. {
        if i.stroke_style != StrokeStyle::Solid {
            to_subpaths(&shape_stroke_expanded, false, SHADOW_OFFSET)
        } else if shape_kind != ShapeKind::Ellipse {
            to_subpaths(&outline_f32, true, SHADOW_OFFSET)
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let path_expanded = if path_ink != 0 && i.stroke_style != StrokeStyle::Solid {
        let raw = vec![i.points.iter().map(|p| [p[0] as f32, p[1] as f32]).collect::<Vec<_>>()];
        markup::expand_stroke_style(&raw, i.stroke_style, line, markup::stroke_seed(i), i.is_closed_path())
    } else {
        Vec::new()
    };
    let path_stroke_subpaths = to_subpaths(&path_expanded, false, [0., 0.]);
    let shadow_path_subpaths = if i.shadow && !i.highlighter && !path_expanded.is_empty() {
        to_subpaths(&path_expanded, false, SHADOW_OFFSET)
    } else {
        Vec::new()
    };
    let shadow_path_points: Vec<[f64; 2]> = if path_ink != 0 && i.shadow && !i.highlighter && i.stroke_style == StrokeStyle::Solid {
        i.points.iter().map(|p| [p[0] + SHADOW_OFFSET[0], p[1] + SHADOW_OFFSET[1]]).collect()
    } else {
        Vec::new()
    };
    let heads = if path_ink != 0 { ref_core::heads::shapes(i) } else { Vec::new() };
    let shadow_head_lines: Vec<Vec<[f64; 2]>> = if i.shadow {
        heads.iter().filter_map(|h| match h {
            HeadShape::Open(p) => Some(p.iter().map(|q| [q[0] + SHADOW_OFFSET[0], q[1] + SHADOW_OFFSET[1]]).collect()),
            HeadShape::Bar(p) => Some(p.iter().map(|q| [q[0] + SHADOW_OFFSET[0], q[1] + SHADOW_OFFSET[1]]).collect()),
            HeadShape::Dot(..) => None,
        }).collect()
    } else {
        Vec::new()
    };
    let head_lines: Vec<Vec<[f64; 2]>> = heads.iter().filter_map(|h| match h {
        HeadShape::Open(p) => Some(p.to_vec()), HeadShape::Bar(p) => Some(p.to_vec()), HeadShape::Dot(..) => None,
    }).collect();

    let sticker: Vec<_> = if matches!(i.kind, Kind::Sticker) {
        let (sx, sy) = (i.width / 120., i.height / 120.);
        ref_core::sticker::pieces(i.sticker.as_deref().unwrap_or(ref_core::sticker::DEFAULT)).into_iter().map(|p| {
            let paths: Vec<_> = p.paths.into_iter().map(|(c, pts)| (c, pts.into_iter().map(|q| [q[0] * sx, q[1] * sy]).collect())).collect();
            (paths, p.fill, p.stroke, (p.width * sx.min(sy)) as f32)
        }).collect()
    } else { Vec::new() };

    let mut draws = Vec::new();
    let (ink_outline, shadow_ink_outline);
    if i.shadow && !is_shape && !is_path && !matches!(i.kind, Kind::Text | Kind::Sticker) {
        draws.push(Draw { shape: Shape::Round([6., 8., w, h], if i.rounded { 12. } else { 0. }), fill: SHADOW_COLOR, stroke: 0, width: 0. });
    }
    match i.kind {
        Kind::Sticker => {
            for (paths, fill, stroke, width) in &sticker {
                draws.push(Draw { shape: Shape::Paths(paths), fill: *fill, stroke: *stroke, width: *width });
            }
        }
        Kind::Rectangle | Kind::Ellipse => {
            if i.shadow {
                if fill != 0 {
                    if shape_kind == ShapeKind::Ellipse && i.stroke_style == StrokeStyle::Solid {
                        draws.push(Draw { shape: Shape::Ellipse([w / 2. + 6., h / 2. + 8., w / 2., h / 2.]), fill: SHADOW_COLOR, stroke: 0, width: 0. });
                    } else if !shadow_shape_fill_paths.is_empty() {
                        draws.push(Draw { shape: Shape::Paths(&shadow_shape_fill_paths), fill: SHADOW_COLOR, stroke: 0, width: 0. });
                    }
                } else if stroke != 0 && line > 0. {
                    if shape_kind == ShapeKind::Ellipse && i.stroke_style == StrokeStyle::Solid {
                        draws.push(Draw { shape: Shape::Ellipse([w / 2. + 6., h / 2. + 8., w / 2., h / 2.]), fill: 0, stroke: SHADOW_COLOR, width: line });
                    } else if !shadow_shape_stroke_paths.is_empty() {
                        draws.push(Draw { shape: Shape::Paths(&shadow_shape_stroke_paths), fill: 0, stroke: SHADOW_COLOR, width: line });
                    }
                }
            }
            if shape_kind == ShapeKind::Ellipse && i.stroke_style == StrokeStyle::Solid {
                draws.push(Draw { shape: Shape::Ellipse([w / 2., h / 2., w / 2., h / 2.]), fill, stroke, width: line });
            } else if i.stroke_style == StrokeStyle::Solid {
                if !outline_closed.is_empty() {
                    draws.push(Draw { shape: Shape::Paths(&outline_closed), fill, stroke, width: line });
                }
            } else {
                if fill != 0 && !outline_closed.is_empty() {
                    draws.push(Draw { shape: Shape::Paths(&outline_closed), fill, stroke: 0, width: 0. });
                }
                if stroke != 0 && line > 0. && !shape_stroke_paths.is_empty() {
                    draws.push(Draw { shape: Shape::Paths(&shape_stroke_paths), fill: 0, stroke, width: line });
                }
            }
        }
        Kind::Swatch => {
            // `.swatch-tile`: a colour band over a foot that carries the code and name.
            let band = swatch_band(i) as f32;
            let r = (4. * i.font_size as f32 / 9.5).min(w / 2.).min(band / 2.);
            let foot = theme::resolve_color(theme::CANVAS_SWATCH_FOOT, style.light_ui);
            draws.push(Draw { shape: Shape::Round(rect, r), fill: foot, stroke, width: line });
            draws.push(Draw { shape: Shape::Round([0., 0., w, band], r), fill, stroke: 0, width: 0. });
            draws.push(Draw { shape: Shape::Rect([0., r, w, band - r]), fill, stroke: 0, width: 0. });
        }
        Kind::Path | Kind::Connector if path_ink != 0 => {
            let raw;
            let centerlines = if i.highlighter && i.stroke_style == StrokeStyle::Solid {
                raw = [i.points.iter().map(|p| [p[0] as f32, p[1] as f32]).collect()];
                &raw[..]
            } else {
                &path_expanded
            };
            let contours = markup::path_fill_contours(i, centerlines);
            if i.shadow {
                if (i.highlighter || i.ink.is_some()) && !contours.is_empty() {
                    shadow_ink_outline = to_subpaths(&contours, true, SHADOW_OFFSET);
                    draws.push(Draw { shape: Shape::WindingPaths(&shadow_ink_outline), fill: SHADOW_COLOR, stroke: 0, width: 0. });
                } else if !shadow_path_points.is_empty() {
                    draws.push(Draw { shape: Shape::Path(&shadow_path_points), fill: 0, stroke: SHADOW_COLOR, width: line });
                } else if !shadow_path_subpaths.is_empty() {
                    draws.push(Draw { shape: Shape::Paths(&shadow_path_subpaths), fill: 0, stroke: SHADOW_COLOR, width: line });
                }
                draws.extend(shadow_head_lines.iter().map(|p| Draw { shape: Shape::Path(p), fill: 0, stroke: SHADOW_COLOR, width: line }));
                for h in &heads {
                    if let HeadShape::Dot(c, r) = h {
                        draws.push(Draw {
                            shape: Shape::Ellipse([(c[0] + SHADOW_OFFSET[0]) as f32, (c[1] + SHADOW_OFFSET[1]) as f32, *r as f32, *r as f32]),
                            fill: SHADOW_COLOR,
                            stroke: 0,
                            width: 0.,
                        });
                    }
                }
            }
            if !contours.is_empty() {
                ink_outline = to_subpaths(&contours, true, [0., 0.]);
                draws.push(Draw { shape: Shape::WindingPaths(&ink_outline), fill: path_ink, stroke: 0, width: 0. });
            } else if i.stroke_style == StrokeStyle::Solid {
                draws.push(Draw { shape: Shape::Path(&i.points), fill: 0, stroke: path_ink, width: line });
            } else if !path_stroke_subpaths.is_empty() {
                draws.push(Draw { shape: Shape::Paths(&path_stroke_subpaths), fill: 0, stroke: path_ink, width: line });
            }
        }
        Kind::Path | Kind::Connector => {}
        _ if radius > 0. => draws.push(Draw { shape: Shape::Round(rect, radius), fill, stroke, width: line }),
        _ => draws.push(Draw { shape: Shape::Rect(rect), fill, stroke, width: line }),
    }
    draws.extend(head_lines.iter().map(|p| Draw { shape: Shape::Path(p), fill: 0, stroke: path_ink, width: line }));
    for h in &heads {
        if let HeadShape::Dot(c, r) = h { draws.push(Draw { shape: Shape::Ellipse([c[0] as f32, c[1] as f32, *r as f32, *r as f32]), fill: path_ink, stroke: 0, width: 0. }); }
    }
    f.graphics(id, &draws);
}

fn runs_for<'a>(fragments: impl Iterator<Item = (&'a str, f64, f64, &'a TextRun, String)>) -> Vec<(&'a str, f64, f64, &'a TextRun, String)> {
    fragments.filter(|f| !f.0.trim().is_empty()).collect()
}
fn write_runs(f: &mut Frame, id: u32, list: &[(&str, f64, f64, &TextRun, String)]) {
    let runs: Vec<Run> = list.iter().map(|(value, x, baseline, style, family)| Run {
        text: value, family, size: style.size as f32, weight: text::weight_of(style), italic: style.italic, color: color(&style.color),
        spacing: style.spacing as f32, x: *x as f32, baseline: *baseline as f32,
    }).collect();
    f.text(id, &runs);
}

fn rich_text(f: &mut Frame, id: u32, i: &Item, hide: bool) {
    let scale = i.text_scale;
    let m = [scale, 0., 0., scale, 0., 0.];
    let laid = text::layout(i);
    child(f, id + 2, id, 1, !hide, 1., m);
    child(f, id + 1, id, 3, !hide, 2., m);
    let mut decor = Vec::new();
    for part in &laid.fragments {
        let s = &laid.runs[part.run];
        let (x, y, w, size) = (part.x as f32, part.y as f32, part.width as f32, s.size as f32);
        if let Some(highlight) = &s.highlight { decor.push(Draw { shape: Shape::Rect([x, y, w, size * 1.4]), fill: color(highlight), stroke: 0, width: 0. }); }
        let thick = (size / 16.).max(1.);
        if s.underline { decor.push(Draw { shape: Shape::Rect([x, y + size * 1.1, w, thick]), fill: color(&s.color), stroke: 0, width: 0. }); }
        if s.strike { decor.push(Draw { shape: Shape::Rect([x, y + size * 0.6, w, thick]), fill: color(&s.color), stroke: 0, width: 0. }); }
    }
    checkboxes(&mut decor, i, scale);
    f.graphics(id + 2, &decor);
    let list = runs_for(laid.fragments.iter().map(|p| { let s = &laid.runs[p.run]; (p.text.as_str(), p.x, p.baseline, s, text::family_of(s)) }));
    write_runs(f, id + 1, &list);
}

const MISSING_FILL: u32 = 0x2b30_38ff;
const MISSING_EDGE: u32 = 0x5a63_70ff;

/// The badge follows the media's retained node, including crop preview transforms.
pub(crate) fn link_badge(f: &mut Frame, index: usize, item: &Item, cropping: bool, label: Option<&str>) {
    let id = body(index);
    child(f, id + 2, id, 1, label.is_some(), 1., IDENTITY);
    child(f, id + 1, id, 3, label.is_some(), 2., IDENTITY);
    let Some(label) = label else { return };
    let [w, h] = if cropping {
        let [_, _, w, h] = ref_core::transform::crop_preview_rect(item);
        [w, h]
    } else {
        [item.width, item.height]
    };
    let font = (w.min(h) / 12.).min(22.);
    let pad = font * 0.4;
    let label = fit_label(label, font, (w - 4. * pad).max(0.), 0.65);
    let width = (label.chars().count() as f64 * font * 0.65 + 2. * pad).min(w - pad);
    f.graphics(id + 2, &[Draw {
        shape: Shape::Round([pad as f32, pad as f32, width as f32, (font + 2. * pad) as f32], pad as f32),
        fill: 0x2b30_38ee, stroke: 0, width: 0.,
    }]);
    f.text(id + 1, &[Run {
        text: &label, family: "", size: font as f32, weight: 600, italic: false,
        color: 0xffff_ffff, spacing: 0., x: (2. * pad) as f32, baseline: (font + pad) as f32,
    }]);
}

/// The placeholder for media whose blob is missing (#32): a dark slate card naming the file and
/// saying "Missing" (`Relink…` finds it again). Call [`place`] with `asset` cleared first.
pub fn missing_card(f: &mut Frame, index: usize, i: &Item, name: &str) {
    missing_card_status(f, index, i, name, None);
}

pub(crate) fn missing_card_status(f: &mut Frame, index: usize, i: &Item, name: &str, status: Option<&'static str>) {
    let id = body(index);
    let (w, h) = (i.width as f32, i.height as f32);
    let edge = (w.min(h) / 200.).max(1.);
    f.graphics(id, &[Draw { shape: Shape::Round([0., 0., w, h], (w.min(h) * 0.04).min(12.)), fill: MISSING_FILL, stroke: MISSING_EDGE, width: edge }]);
    let mut card = i.clone();
    card.kind = Kind::Text;
    card.asset = None;
    card.text_format = None;
    card.text = format!("{name}\n{}", ref_core::i18n::tr(status.unwrap_or("Missing")));
    card.text_scale = 1.;
    card.font_size = (i.height / 12.).clamp(8., 96.);
    card.text_color = Some(hex(0xc8cf_d9ff));
    rich_text(f, id, &card, false);
}

/// Vector checkboxes over a checklist's `"☐ "` / `"☑ "` lines (`text::checkbox_boxes`, item-local),
/// drawn in the text layer's scaled space: a rounded outline, filled with a check when ticked.
fn checkboxes(decor: &mut Vec<Draw<'_>>, i: &Item, scale: f64) {
    let boxes = ref_core::text::checkbox_boxes(i);
    if boxes.is_empty() || !(scale.is_finite() && scale > 0.) {
        return;
    }
    let ink = color(i.text_format.as_ref().and_then(|f| f.runs.first()).map_or("#1f1d1aff", |r| r.color.as_str()));
    for ([x, y, w, h], on) in boxes {
        let r = [(x / scale) as f32, (y / scale) as f32, (w / scale) as f32, (h / scale) as f32];
        let radius = r[2].min(r[3]) * 0.2;
        decor.push(Draw { shape: Shape::Round(r, radius), fill: if on { ink } else { 0 }, stroke: ink, width: (r[2] / 10.).max(1.) });
        if on {
            // A white tick inside the filled box: two strokes as one thin quad strip each.
            let [bx, by, bw, bh] = r;
            let t = (bw / 8.).max(1.);
            decor.push(Draw { shape: Shape::Rect([bx + bw * 0.22, by + bh * 0.5, bw * 0.22, t]), fill: 0xffff_ffff, stroke: 0, width: 0. });
            decor.push(Draw { shape: Shape::Rect([bx + bw * 0.4, by + bh * 0.28, t, bh * 0.4]), fill: 0xffff_ffff, stroke: 0, width: 0. });
        }
    }
}

const UI_FONT: &str = "Plus Jakarta Sans";
const MONO_FONT: &str = "IBM Plex Mono";
fn hex(rgba: u32) -> String { format!("#{rgba:08x}") }

/// Shorten `text` with an ellipsis so its estimated width fits `max_w` at `size` points.
///
/// Canvas labels are drawn with exact run positions and no layout box (`write_runs`), so a name
/// wider than its card paints past the edge. Only the string is shortened; glyphs stay exact.
fn fit_label(text: &str, size: f64, max_w: f64, advance: f64) -> String {
    let per_char = size * advance;
    if per_char <= 0.0 || max_w <= 0.0 {
        return String::new();
    }
    let mut budget = (max_w / per_char).floor() as usize;
    if text.chars().count() <= budget {
        return text.to_owned();
    }
    if budget == 0 {
        return String::new();
    }
    budget -= 1;
    let mut out: String = text.chars().take(budget).collect();
    out.push('…');
    out
}

fn fit_canvas_label(text: &str, size: f64, max_w: f64, family: &str, weight: u16) -> String {
    if max_w <= 0. || text.is_empty() {
        return String::new();
    }
    let style = ref_text::Style { family: family.into(), size, weight, italic: false, spacing: 0. };
    if ref_text::measure(text, &style) <= max_w {
        return text.to_owned();
    }
    if ref_text::measure("…", &style) > max_w {
        return String::new();
    }
    let ends: Vec<_> = text.char_indices().map(|(end, _)| end).collect();
    let shortened = |end| format!("{}…", text[..end].trim_end());
    let fits = ends.partition_point(|&end| ref_text::measure(&shortened(end), &style) <= max_w);
    shortened(ends[fits - 1])
}

/// Canvas labels follow `.art-heading`, `.swatch-foot` and `.tag-chip` of the approved board demo.
fn label(f: &mut Frame, id: u32, i: &Item, style: ref_core::CanvasStyle) {
    use ref_core::theme;
    // (text, x, top, size, weight, colour, family)
    let mut rows: Vec<(String, f64, f64, f64, u16, String, &str)> = Vec::new();
    match i.kind {
        Kind::Frame | Kind::Page => {
            let k = i.text_scale;
            let ink = i.text_color.clone().unwrap_or_else(|| hex(theme::resolve_color(theme::CANVAS_HEADING, !style.dark_canvas)));
            if i.kind == Kind::Frame && i.name.trim().is_empty() {
                // An unnamed frame reads "Frame", dimmed.
                let dim = hex(theme::resolve_color(theme::SUBTLE, style.light_ui));
                rows.push((ref_core::i18n::tr("Frame").into_owned(), 2. * k, -25. * k, 11.5 * k, 600, dim, UI_FONT));
            } else {
                rows.push((i.name.clone(), 2. * k, -25. * k, 11.5 * k, 600, ink, UI_FONT));
            }
        }
        Kind::Swatch => {
            use ref_core::text::{field_text, swatch_rows, InlineField, BLANK_GUARD};
            let sw = swatch_rows(i);
            if let Some([x, top, w, _]) = sw.hex {
                let code = fit_canvas_label(&field_text(i, InlineField::SwatchHex), sw.hex_size, w, MONO_FONT, 400);
                rows.push((code, x, top, sw.hex_size, 400, hex(theme::resolve_color(theme::INK, style.light_ui)), MONO_FONT));
            }
            if let Some([x, top, w, _]) = sw.label {
                let name = fit_canvas_label(&i.name.replace(BLANK_GUARD, ""), sw.label_size, w, UI_FONT, 400);
                rows.push((name, x, top, sw.label_size, 400, hex(theme::resolve_color(theme::SUBTLE, style.light_ui)), UI_FONT));
            }
        }
        Kind::Chip => {
            let size = i.font_size;
            let line = size * 1.3;
            if line <= i.height {
                let [left, right] = ref_core::text::tag_insets(i);
                let label = fit_canvas_label(&ref_core::text::single_line_tag(&i.text), size, i.width - left - right, UI_FONT, 500);
                rows.push((label, left, (i.height - line) / 2., size, 500, tag_ink(i, style).into(), UI_FONT));
            }
        }
        _ => {
            let k = i.text_scale;
            let ink = i.text_color.clone().unwrap_or_else(|| "#1b2432".into());
            rows.push((i.name.clone(), 12. * k, 12. * k, 14. * k, 400, ink, "Open Sans"));
        }
    }
    let styles: Vec<TextRun> = rows.iter().map(|r| {
        let mut style = text::plain_run(r.3, r.4, &r.5);
        style.font = r.6.into();
        style
    }).collect();
    child(f, id + 1, id, 3, true, 2., IDENTITY);
    let list = runs_for(rows.iter().zip(&styles).map(|(r, style)| {
        let (ascent, descent) = text::metrics(style);
        let line = r.3 * 1.3;
        (r.0.as_str(), r.1, r.2 + ascent + (line - ascent - descent) / 2., style, r.6.to_owned())
    }));
    write_runs(f, id + 1, &list);
}

fn table(f: &mut Frame, id: u32, i: &Item) {
    let Some(table) = &i.table else { return f.graphics(id, &[]) };
    let scale = (i.font_size / 16.).max(0.25);
    let pad = ref_core::table_style::CellLayout::new(i.font_size, false).padding;
    let title = ref_core::table_style::title_height(i);
    let (mut draws, mut cells, mut y) = (Vec::new(), Vec::new(), title);
    if title > 0. {
        // The title strip the inline editor shows, so the reserved space is never an empty gap.
        let fill = i.table_style.as_ref().map_or(ref_core::table_style::DEFAULT_HEADER, |s| s.header.as_str());
        let ink = ref_core::table_style::ink_for_fill(fill);
        let border = ref_core::table_style::resolve_cell_style(i, 0, 0).border;
        let total: f64 = table.columns.iter().sum();
        draws.push(Draw { shape: Shape::Rect([0., 0., total as f32, title as f32]), fill: color(fill), stroke: color(&border), width: scale.max(1.) as f32 });
        let style = text::plain_run(i.font_size, 600, ink);
        let (ascent, descent) = text::metrics(&style);
        cells.push((vec![i.name.clone()], pad, (title - (ascent + descent)) / 2., style));
    }
    for (r, &height) in table.heights.iter().enumerate() {
        let mut x = 0.;
        for (c, &width) in table.columns.iter().enumerate() {
            let cell = table.rows.get(r).and_then(|row| row.get(c));
            let cs = ref_core::table_style::resolve_cell_style(i, r, c);
            draws.push(Draw {
                shape: Shape::Rect([x as f32, y as f32, width as f32, height as f32]),
                fill: color(&cs.fill),
                stroke: color(&cs.border),
                width: scale.max(1.) as f32,
            });
            let style = text::plain_run(i.font_size, if cs.bold { 600 } else { 400 }, &cs.ink);
            let layout = ref_core::table_style::CellLayout::new(i.font_size, cs.bold);
            let line = layout.dot_line_height;
            let limit = (((height - pad * 1.5) / line).floor() as usize).max(1);
            let status_tone = cell.and_then(|v| ref_core::ui::table_status_tone(&v.text));
            let status_space = if status_tone.is_some() { layout.status_width } else { 0. };
            let mut rows = text::wrap(cell.map_or("", |v| v.text.as_str()), &style, (width - pad * 2. - status_space).max(1.));
            if rows.len() > limit { rows.truncate(limit); if let Some(last) = rows.last_mut() { last.pop(); last.push('…'); } }
            let status_color = status_tone.map(|tone| match tone {
                ref_core::ui::TableStatusTone::Approved => theme::LIVE,
                ref_core::ui::TableStatusTone::Draft => theme::MUTED,
                ref_core::ui::TableStatusTone::Queued => theme::SUBTLE,
            });
            if let Some(fill) = status_color {
                let dot = layout.dot_center();
                draws.push(Draw { shape: Shape::Ellipse([
                    (x + dot[0]) as f32,
                    (y + dot[1]) as f32,
                    (layout.dot_size / 2.) as f32,
                    (layout.dot_size / 2.) as f32,
                ]), fill, stroke: fill, width: 0. });
            }
            let origin = layout.text_origin(status_tone.is_some());
            cells.push((rows, x + origin[0], y + origin[1], style));
            x += width;
        }
        y += height;
    }
    f.graphics(id, &draws);
    child(f, id + 1, id, 3, true, 2., IDENTITY);
    let list: Vec<_> = cells.iter().flat_map(|(rows, x, y, style)| {
        let (ascent, descent) = text::metrics(style);
        rows.iter().enumerate().filter(|(_, row)| !row.trim().is_empty()).map(move |(n, row)| (row.as_str(), *x, *y + n as f64 * (ascent + descent) + ascent, style, "Open Sans".to_owned()))
    }).collect();
    write_runs(f, id + 1, &list);
}

pub fn world(f: &mut Frame, x: f64, y: f64, zoom: f64, flip_x: bool) {
    let sx = if flip_x { -zoom } else { zoom };
    f.node(&Node { id: WORLD, parent: ROOT, kind: 0, visible: true, z: 0., order: 0, m: [sx, 0., 0., zoom, x, y], alpha: 1. });
}
/// Where and how the text box sits on screen while its text is edited.
pub struct EditBox { pub at: [f64; 2], pub size: [f64; 2], pub font: f32, pub line: f32, pub weight: u16, pub ink: u32 }
pub fn edit_box(i: &Item, camera: ref_core::camera::Camera) -> EditBox {
    let zoom = camera.zoom;
    let text_scale = if i.text_scale.is_finite() && i.text_scale > 0. { i.text_scale } else { 1. };
    let scale = text_scale * zoom;
    let run = i.text_format.as_ref().and_then(|f| f.runs.first()).cloned().unwrap_or_else(|| text::base_run(i));
    let (ascent, descent) = text::metrics(&run);
    let (world_rect, pad) = if matches!(i.kind, Kind::Rectangle | Kind::Ellipse) {
        let [bx, by, bw, bh] = markup::shape_text_box(i);
        let [px, py] = text::padding(i);
        let w_unscaled = (bw / text_scale).max(1.0);
        let h_unscaled = (bh / text_scale).max(1.0);
        let pad = [px.min(w_unscaled * 0.25) * scale, py.min(h_unscaled * 0.25) * scale];
        ([i.x + bx, i.y + by, bw, bh], pad)
    } else {
        ([i.x, i.y, i.width, i.height], text::padding(i).map(|v| v * scale))
    };
    let r = camera.rect_to_screen(world_rect);
    EditBox {
        at: [r[0] + pad[0], r[1] + pad[1]],
        size: [(r[2] - pad[0] * 2.).max(80.), (r[3] - pad[1] * 2.).max((ascent + descent) * scale)],
        font: (run.size * scale) as f32, line: ((ascent + descent) * scale) as f32, weight: text::weight_of(&run), ink: color(&run.color),
    }
}

/// Writes item boxes for the comparison script.
pub fn dump(path: &Path, items: &[Item]) {
    let mut items = items.to_vec();
    if std::env::var_os("MIREF_CHECK_RAW").is_none() {
        for item in items.iter_mut().filter(|i| is_text(i)) { text::fit_centered(item); }
    }
    let l = |i: &Item| { if !is_text(i) { return (String::new(), 0., 0., 0.) } let d = text::layout(i); let r = d.runs.first().cloned().unwrap_or_else(|| text::base_run(i)); let m = text::metrics(&r); (r.font.clone(), r.size, m.0, m.1) };
    #[derive(serde::Serialize)]
    struct Row<'a> { index: usize, kind: String, x: f64, y: f64, width: f64, height: f64, rotation: f64, z: f64, fill: &'a str, text: &'a str, scale: f64, pad: [f64; 2], font: String, size: f64, ascent: f64, descent: f64, factor: f64, lines: usize, indents: Vec<f64>, compact: bool, ink: String, alpha: f64 }
    let rows: Vec<Row> = items.iter().enumerate().map(|(index, i)| Row { index, kind: format!("{:?}", i.kind), x: i.x, y: i.y, width: i.width, height: i.height,
        rotation: i.rotation, z: i.z, fill: &i.fill, text: &i.text, scale: i.text_scale, pad: text::padding(i),
        font: l(i).0, size: l(i).1, ascent: l(i).2, descent: l(i).3, factor: i.text_format.as_ref().and_then(|f| f.paras.first()).map_or(1., |p| p.line_height),
        lines: if is_text(i) { let mut y: Vec<i64> = text::layout(i).fragments.iter().map(|f| (f.baseline * 8.) as i64).collect(); y.dedup(); y.len() } else { 0 },
        indents: i.text_format.as_ref().map_or(Vec::new(), |f| f.paras.iter().map(|p| p.indent).collect()), compact: i.compact,
        ink: if is_text(i) { text::layout(i).runs.first().map_or(String::new(), |r| r.color.clone()) } else { String::new() }, alpha: i.opacity }).collect();
    if let Ok(json) = serde_json::to_vec(&rows) { let _ = std::fs::write(path, json); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_canvas::protocol::{Content, Op, decode};
    use ref_editor::CropShape;

    fn style() -> ref_core::CanvasStyle {
        ref_core::CanvasStyle {
            void_color: 0, sheet_fill: 0, sheet_edge: 0, grid_style: None,
            dark_canvas: false, light_ui: true, zoom: 1.,
        }
    }

    fn item(tool: ref_core::tool::Tool) -> Item {
        ref_core::tool::place(tool, [50., 40.], 1., 0).unwrap()
    }

    #[test]
    fn swatch_render_compacts_empty_label_without_changing_colour_area() {
        use ref_canvas::protocol::Geometry;
        use ref_core::edit::{Edit, apply};

        let mut swatch = item(ref_core::tool::Tool::Swatch);
        swatch.width = 300.;
        swatch.height = 400.;
        swatch.name = "Sky".into();
        let render = |item: &Item| {
            let mut frame = Frame::new(1, 600., 600., 1., 0, false);
            content(&mut frame, 0, item, false, false, style());
            let decoded = decode(&frame.finish()).unwrap();
            let band = decoded.ops.iter().find_map(|op| match op {
                Op::Content(_, Content::Graphics(draws)) => match draws[1].geometry {
                    Geometry::RoundRect(rect, _) => Some(rect[3]),
                    _ => None,
                },
                _ => None,
            }).unwrap();
            let runs = decoded.ops.into_iter().find_map(|op| match op {
                Op::Content(_, Content::Text(runs)) => Some(runs),
                _ => None,
            }).unwrap();
            (band, runs)
        };
        let (band, labeled) = render(&swatch);
        assert_eq!(labeled.iter().map(|run| run.text.as_str()).collect::<Vec<_>>(), ["#9fceff", "Sky"]);
        apply(&mut swatch, &Edit::Name(String::new()));
        let (compact_band, compact) = render(&swatch);
        assert!((band - compact_band).abs() < 0.001);
        assert_eq!(compact.len(), 1);
        assert_eq!(compact[0].text, "#9fceff");

        let k = swatch.font_size / 9.5;
        let mut run = text::plain_run(9. * k, 400, "#000000");
        run.font = MONO_FONT.into();
        let (ascent, descent) = text::metrics(&run);
        let line_top = f64::from(compact[0].baseline) - ascent - (9. * k * 1.3 - ascent - descent) / 2.;
        let expected = f64::from(compact_band) + (swatch.height - f64::from(compact_band) - 9. * k * 1.3) / 2.;
        assert!((line_top - expected).abs() < 0.001, "hex line is centred in the compact foot");
    }

    #[test]
    fn table_status_canvas_matches_inline_cell_layout() {
        let mut item = item(ref_core::tool::Tool::Table);
        item.name.clear();
        item.font_size = 13.;
        let table_data = item.table.as_mut().unwrap();
        table_data.rows[0][0].text = "Approved".into();
        let bold = ref_core::table_style::resolve_cell_style(&item, 0, 0).bold;
        let layout = ref_core::table_style::CellLayout::new(item.font_size, bold);
        let mut frame = Frame::new(1, 400., 300., 1., 0, false);
        table(&mut frame, 10, &item);
        let decoded = decode(&frame.finish()).unwrap();
        let dot = decoded.ops.iter().find_map(|op| match op {
            Op::Content(_, Content::Graphics(draws)) => draws.iter().find_map(|d| match d.geometry {
                ref_canvas::protocol::Geometry::Ellipse(v) => Some(v), _ => None,
            }),
            _ => None,
        }).unwrap();
        let run = decoded.ops.iter().find_map(|op| match op {
            Op::Content(_, Content::Text(runs)) => runs.iter().find(|r| r.text == "Approved"),
            _ => None,
        }).unwrap();
        let origin = layout.text_origin(true);
        let center = layout.dot_center();
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-4, "{a} != {b}");
        near(run.x as f64, origin[0]);
        near(run.baseline as f64, origin[1] + layout.ascent);
        near(dot[0] as f64, center[0]);
        near(dot[1] as f64, center[1]);
        // GPUI positions its dot inside the same line box and the input at this origin.
        near(origin[0], layout.padding + layout.dot_size + (layout.status_width - layout.dot_size));
        near(center[1], layout.padding + (layout.dot_line_height - layout.dot_size) / 2. + layout.dot_size / 2.);
    }

    #[test]
    fn markup_render_crop_mode_preserves_the_crop_size_and_position() {
        let mut image = item(ref_core::tool::Tool::Rectangle);
        image.kind = Kind::Image;
        image.asset = Some("asset".into());
        image.crop = Some([0.125, 0.25, 0.5, 0.625]);
        image.rotation = 37.;
        image.flip_x = true;
        image.flip_y = true;
        image.rounded = true;
        for crop_shape in [CropShape::Rect, CropShape::Ellipse, CropShape::Lasso] {
            image.crop_shape = crop_shape;
            image.crop_mask = (crop_shape == CropShape::Lasso)
                .then(|| vec![[0., 0.], [1., 0.], [0.5, 1.]]);
            let mut frame = Frame::new(1, 400., 300., 1., 0, false);
            place(&mut frame, 0, &image, true, false);
            content(&mut frame, 0, &image, false, false, style());
            place(&mut frame, 0, &image, true, true);
            content(&mut frame, 0, &image, false, true, style());
            let decoded = decode(&frame.finish()).unwrap();
            let [Op::Node(normal_node), Op::Content(_, Content::Image(normal)),
                 Op::Node(preview_node), Op::Content(_, Content::Image(preview))] = decoded.ops.as_slice() else {
                panic!("expected a crop preview");
            };
            assert_eq!(preview.crop, [0., 0., 1., 1.]);
            assert_eq!(preview.flags & 0x30, 0);
            assert!(preview.lasso.is_none());
            assert_eq!(preview.radius, 0.);
            for [u, v] in [[0., 0.], [0.5, 0.5], [1., 1.]] {
                let world = |node: &ref_canvas::protocol::Node, x: f32, y: f32| {
                    let [a, b, c, d, tx, ty] = node.transform.0;
                    let (x, y) = (f64::from(x), f64::from(y));
                    [a * x + c * y + tx, b * x + d * y + ty]
                };
                let normal_point = world(normal_node, u * normal.size[0], v * normal.size[1]);
                let preview_point = world(
                    preview_node,
                    (normal.crop[0] + u * normal.crop[2]) * preview.size[0],
                    (normal.crop[1] + v * normal.crop[3]) * preview.size[1],
                );
                assert!(normal_point.iter().zip(preview_point).all(|(a, b)| (a - b).abs() < 1e-4));
            }
        }
    }

    #[test]
    fn swatch_and_tag_labels_keep_their_size_and_anchor_when_resized() {
        use ref_core::{resize::resize, select::Handle, tool::Tool};
        let render = |item: &Item| {
            let mut frame = Frame::new(1, 600., 400., 1., 0, false);
            content(&mut frame, 0, item, false, false, style());
            let decoded = decode(&frame.finish()).unwrap();
            assert!(decoded.ops.iter().any(|op| matches!(op, Op::Node(n)
                if n.id == body(0) + 1 && n.transform.0 == IDENTITY)));
            decoded.ops.into_iter().find_map(|op| match op {
                Op::Content(_, Content::Text(runs)) => Some(runs),
                _ => None,
            }).unwrap()
        };
        for tool in [Tool::Swatch, Tool::Chip] {
            let mut original = item(tool);
            let caption = "WWW Colour Palette";
            original.name = caption.into();
            original.text = caption.into();
            let wide = resize(&original, Handle::Right, [0., 0.], [400., 0.], false);
            let narrow = resize(&original, Handle::Right, [0., 0.], [90. - original.width, 0.], false);
            let short = resize(&original, Handle::Bottom, [0., 0.], [0., 4. - original.height], false);
            let wide_runs = render(&wide);
            let narrow_runs = render(&narrow);
            assert_eq!(wide_runs.last().unwrap().text, caption, "{tool:?}");
            assert!(narrow_runs.last().unwrap().text.ends_with('…'), "{tool:?}");
            assert_eq!(wide_runs.len(), narrow_runs.len());
            for (wide_run, narrow_run) in wide_runs.iter().zip(&narrow_runs) {
                assert_eq!((wide_run.size, wide_run.x, wide_run.baseline),
                    (narrow_run.size, narrow_run.x, narrow_run.baseline), "{tool:?}");
                let spec = ref_text::Style {
                    family: narrow_run.family.clone(), size: narrow_run.size.into(),
                    weight: narrow_run.weight, italic: false, spacing: 0.,
                };
                let width = ref_text::measure(&narrow_run.text, &spec);
                assert!(width + f64::from(narrow_run.x) <= narrow.width, "{tool:?}");
            }
            assert!(render(&short).is_empty(), "{tool:?}");
        }
    }

    #[test]
    fn tag_label_prefers_its_text_colour_over_automatic_contrast() {
        let mut item = item(ref_core::tool::Tool::Chip);
        item.fill = "#112244".into();
        item.text_color = Some("#e58958".into());
        for shape in [TagShape::Pill, TagShape::Dot] {
            item.tag_shape = shape;
            assert_eq!(tag_ink(&item, style()), "#e58958");
        }
    }

    #[test]
    fn tag_shapes_draw_distinct_geometry_and_keep_their_font_size() {
        use ref_canvas::protocol::Geometry;
        let mut item = item(ref_core::tool::Tool::Chip);
        item.fill = "#112244".into();
        let mut style = style();
        style.sheet_fill = 0xffffffff;
        for shape in [TagShape::Pill, TagShape::Label, TagShape::Flag, TagShape::Dot, TagShape::Outline] {
            item.tag_shape = shape;
            for width in [120., 240.] {
                item.width = width;
                let mut frame = Frame::new(1, 600., 400., 1., 0, false);
                content(&mut frame, 0, &item, false, false, style);
                let decoded = decode(&frame.finish()).unwrap();
                let draw = decoded.ops.iter().find_map(|op| match op {
                    Op::Content(id, Content::Graphics(draws)) if *id == body(0) => draws.first(),
                    _ => None,
                }).unwrap();
                match (shape, &draw.geometry) {
                    (TagShape::Pill, Geometry::RoundRect(_, radius)) => assert_eq!(*radius, item.height as f32 / 2.),
                    (TagShape::Label, Geometry::RoundRect(_, radius)) => assert!(*radius > 0. && *radius < item.height as f32 / 2.),
                    (TagShape::Flag, Geometry::Path { paths, .. }) => assert_eq!(paths[0].points[2], [width as f32, item.height as f32 / 2.]),
                    (TagShape::Dot, Geometry::Ellipse([_, _, w, h])) => assert_eq!(w, h),
                    (TagShape::Outline, Geometry::RoundRect(_, _)) => assert_eq!((draw.fill, draw.stroke), (0, 0x112244ff)),
                    _ => panic!("unexpected geometry for {shape:?}: {:?}", draw.geometry),
                }
                if shape != TagShape::Outline { assert_eq!((draw.fill, draw.stroke), (0x112244ff, 0)); }
                let runs = decoded.ops.iter().find_map(|op| match op {
                    Op::Content(_, Content::Text(runs)) => Some(runs),
                    _ => None,
                }).unwrap();
                assert_eq!(runs[0].size, item.font_size as f32);
                let ink = if matches!(shape, TagShape::Dot | TagShape::Outline) { 0x000000ff } else { 0xffffffff };
                assert_eq!(runs[0].color, ink);
            }
        }
    }

    #[test]
    fn markup_render_board_highlighter_preserves_low_and_zero_stroke_alpha() {
        let mut path = item(ref_core::tool::Tool::Draw);
        path.points = vec![[0., 0.], [40., 0.]];
        path.highlighter = true;
        path.shadow = true;
        for (stroke, width, expected) in [
            ("#ffcc0033", 22., Some(0xffcc0033)),
            ("#ffcc00", 22., Some(0xffcc0073)),
            ("#ffcc0000", 22., None),
            ("transparent", 22., None),
            ("#ffcc00", 0., None),
        ] {
            path.stroke = stroke.into();
            path.stroke_width = width;
            let mut frame = Frame::new(1, 400., 300., 1., 0, false);
            content(&mut frame, 0, &path, false, false, style());
            let decoded = decode(&frame.finish()).unwrap();
            let [Op::Content(_, Content::Graphics(draws))] = decoded.ops.as_slice() else {
                panic!("expected path graphics");
            };
            assert_eq!(draws.len(), if expected.is_some() { 2 } else { 0 });
            assert_eq!(draws.last().map(|draw| draw.fill), expected);
        }
    }

    #[test]
    fn markup_render_highlighter_sends_one_round_fill_for_a_bend() {
        let mut path = item(ref_core::tool::Tool::Draw);
        path.points = vec![[0., 0.], [40., 0.], [40., 40.]];
        path.highlighter = true;
        path.stroke = "#ffcc00".into();
        path.stroke_width = 20.;
        let mut frame = Frame::new(1, 400., 300., 1., 0, false);
        content(&mut frame, 0, &path, false, false, style());
        let decoded = decode(&frame.finish()).unwrap();
        let [Op::Content(_, Content::Graphics(draws))] = decoded.ops.as_slice() else {
            panic!("expected highlighter graphics");
        };
        let [draw] = draws.as_slice() else { panic!("expected one fill"); };
        let ref_canvas::protocol::Geometry::WindingPath(paths) = &draw.geometry else {
            panic!("expected non-zero contours");
        };
        assert_eq!((draw.fill, draw.stroke), (0xffcc0073, 0));
        assert!(paths.iter().all(|path| path.closed));
        assert!(paths.iter().any(|path| path.points.contains(&[50., 0.])));
    }
}
