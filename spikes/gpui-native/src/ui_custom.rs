//! Custom GPUI visual renderers for Home previews, board thumbnail collages, and Version history graphs.
use super::*;
use ref_core::theme;
use ref_core::ui::{AdjustHistogram, Panel, Value};
use std::rc::Rc;
use std::sync::Arc;

const GRAPH_W: f32 = 116.0;
const GRAPH_ROW_H: f32 = 54.0;
const GRAPH_LANE_X0: f32 = 18.0;
const GRAPH_LANE_STEP: f32 = 18.0;
const GRAPH_RESTORE_X: f32 = 94.0;
const EMPTY_PREVIEW_W: f32 = 320.0;
const EMPTY_PREVIEW_H: f32 = 142.0;
const STARTER_THUMB_H: f32 = 102.0;
const GRID_STEP: f32 = 24.0;

/// Arrow-key step for an Adjust Color histogram handle: one percent of the track per press.
fn histogram_key_step(key: &str) -> Option<f32> {
    match key {
        "left" => Some(-0.01),
        "right" => Some(0.01),
        _ => None,
    }
}

pub(crate) fn render_adjust_histogram(
    studio: &mut Studio,
    id: &str,
    data: &str,
    panel: Panel,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let Ok(histogram) = serde_json::from_str::<AdjustHistogram>(data) else { return Empty.into_any_element() };
    let positions = histogram.positions();
    let bars = histogram.bars.clone();
    let area_cell = Rc::new(Cell::new(None));
    let measure = area_cell.clone();
    let chart = canvas(
        move |area, _, _| measure.set(Some(area)),
        move |area, _, window, _| {
            let width = area.size.width / bars.len().max(1) as f32;
            for (i, &bin) in bars.iter().enumerate().filter(|(_, bin)| **bin > 0) {
                let height = area.size.height * (f32::from(bin) / 100.);
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(
                        point(area.origin.x + width * i as f32, area.bottom() - height),
                        size(width, height),
                    ),
                    corner_radii: Corners::all(px(0.)),
                    border_widths: Edges::all(px(0.)),
                    border_color: col(theme::LINE_STRONG).into(),
                    border_style: BorderStyle::default(),
                    background: col(0x4c5f7fff).into(),
                });
            }
        },
    ).w_full().h(px(94.));
    let crowded = positions.windows(2).any(|pair| pair[1] - pair[0] < 0.07);
    let (levels_black, levels_white) = (histogram.levels_black, histogram.levels_white);
    let handles = (0..AdjustHistogram::HANDLES.len()).map(|i| {
        let position = positions[i];
        let id = format!("{id}:{}", AdjustHistogram::HANDLES[i]);
        let area_cell = area_cell.clone();
        let swatch = [0x24282dff, 0x7d8288ff, 0xe9edf0ff][i];
        let label = histogram.labels[i].clone();
        let focus = studio
            .histogram_focus
            .entry(id.clone())
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let focused = focus.is_focused(window);
        let focus_on_down = focus.clone();
        let focus_for_key = focus.clone();
        let key_id = id.clone();
        let grip = canvas(|_, _, _| (), move |area, _, window, _| {
            let x = area.origin.x;
            let y = area.origin.y;
            let mut path = PathBuilder::fill();
            path.move_to(point(x + px(12.), y + px(2.)));
            path.line_to(point(x + px(18.), y + px(9.)));
            path.line_to(point(x + px(18.), y + px(15.)));
            path.line_to(point(x + px(6.), y + px(15.)));
            path.line_to(point(x + px(6.), y + px(9.)));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, col(theme::INK_STRONG));
            }
            window.paint_quad(PaintQuad {
                bounds: Bounds::new(point(x + px(8.), y + px(10.)), size(px(8.), px(3.))),
                corner_radii: Corners::all(px(0.)),
                border_widths: Edges::all(px(0.)),
                border_color: col(swatch).into(),
                border_style: BorderStyle::default(),
                background: col(swatch).into(),
            });
        }).size_full();
        div()
            .id(SharedString::from(id.clone()))
            .absolute()
            .left(relative(position))
            .top(px(if crowded { 16. * i as f32 } else { 0. }))
            .ml(px(-12.))
            .size(px(24.))
            .track_focus(&focus)
            .tab_stop(true)
            .when(focused, |d| d.rounded(px(theme::R_SM)).shadow(ui_view::focus_ring_shadow()))
            .cursor(CursorStyle::ResizeLeftRight)
            .tooltip(move |_, cx| ui_view::build_tooltip(label.clone(), None, cx))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                focus_on_down.focus(window, cx);
                let Some(mut bounds) = area_cell.get() else { return };
                // Preserve the pointer's offset inside the grip so grabbing it does not move the level.
                bounds.origin.x = e.position.x - bounds.size.width * position;
                this.shell_ui.dragging_slider = Some(shell::SliderDrag {
                    panel, id: id.clone(), min: 0., max: 1., bounds: Rc::new(Cell::new(Some(bounds))),
                });
            }))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                let chord = chord(&e.keystroke);
                if this.dispatch_event(
                    Event::UiKey { panel, id: key_id.clone(), chord, text: String::new() },
                    window,
                    cx,
                ) {
                    cx.stop_propagation();
                    return;
                }
                let step = match histogram_key_step(e.keystroke.key.as_str()) {
                    Some(step) => step,
                    None => return,
                };
                cx.stop_propagation();
                focus_for_key.focus(window, cx);
                let next = ref_core::ui::clamp_adjust_handle(i, position + step, levels_black, levels_white);
                if this.dispatch_event(
                    Event::Ui(panel, key_id.clone(), Value::Number(f64::from(next))),
                    window,
                    cx,
                ) {
                    this.dispatch_event(Event::Ui(panel, key_id.clone(), Value::Click), window, cx);
                }
            }))
            .child(grip)
    });
    div().w_full().px(px(8.)).flex().flex_col()
        .child(div().w_full().border_1().border_color(col(0xe0e5ecff)).bg(col(0xbac0c8ff)).child(chart))
        .child(div().relative().w_full().h(px(if crowded { 56. } else { 24. })).children(handles))
        .into_any_element()
}

fn style_text(el: Div, ts: theme::TextStyle) -> Div {
    ui_view::style_text(el, ts)
}

/// Paint the subtle 24px dot-grid backdrop (`--graphite-grid`) used on `02-home-empty.html`.
pub(crate) fn render_dot_grid_backdrop() -> AnyElement {
    canvas(
        |_, _, _| {},
        |bounds, _, window, _| {
            let dot_color = col(theme::GRAPHITE_GRID);
            let origin_x = f32::from(bounds.origin.x);
            let origin_y = f32::from(bounds.origin.y);
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let mut y = 12.0;
            while y < height {
                let mut x = 12.0;
                while x < width {
                    let rect = Bounds {
                        origin: point(px(origin_x + x - 1.0), px(origin_y + y - 1.0)),
                        size: size(px(2.0), px(2.0)),
                    };
                    window.paint_quad(PaintQuad {
                        bounds: rect,
                        corner_radii: Corners::all(px(1.0)),
                        background: dot_color.into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                    x += GRID_STEP;
                }
                y += GRID_STEP;
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

/// Render the 320×142 wireframe preview card (`empty-home-preview` in `02-home-empty.html`).
pub(crate) fn render_empty_home_preview() -> AnyElement {
    let paint = canvas(
        |_, _, _| {},
        |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let sx = f32::from(bounds.size.width) / 312.0;
            let sy = f32::from(bounds.size.height) / 134.0;
            let box_q = |window: &mut Window, x: f32, y: f32, w: f32, h: f32, r: f32, bg: u32, stroke: u32| {
                let b = Bounds {
                    origin: point(px(ox + x * sx), px(oy + y * sy)),
                    size: size(px(w * sx), px(h * sy)),
                };
                window.paint_quad(PaintQuad {
                    bounds: b,
                    corner_radii: Corners::all(px(r * sx.min(sy))),
                    background: col(bg).into(),
                    border_widths: if stroke == 0 { Edges::default() } else { Edges::all(px(1.0)) },
                    border_color: if stroke == 0 { transparent_black() } else { col(stroke).into() },
                    border_style: BorderStyle::Solid,
                });
            };
            let circle_q = |window: &mut Window, cx: f32, cy: f32, r: f32, bg: u32| {
                box_q(window, cx - r, cy - r, r * 2.0, r * 2.0, r, bg, 0);
            };
            let poly = |window: &mut Window, pts: &[(f32, f32)], bg: u32| {
                let mut pb = PathBuilder::fill();
                if let Some((x0, y0)) = pts.first() {
                    pb.move_to(point(px(ox + x0 * sx), px(oy + y0 * sy)));
                    for (x, y) in &pts[1..] {
                        pb.line_to(point(px(ox + x * sx), px(oy + y * sy)));
                    }
                    pb.close();
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, col(bg));
                    }
                }
            };

            // Left column: image, 3 swatches, note card
            box_q(window, 0., 0., 84., 58., 5., theme::WELL_BG, theme::LINE);
            circle_q(window, 26., 24., 7., theme::LINE);
            poly(window, &[(12., 48.), (34., 30.), (50., 42.), (62., 34.), (74., 48.)], theme::TAG_CHIP_BG);
            box_q(window, 0., 68., 24., 22., 3., theme::ISLAND_RAISED, 0);
            box_q(window, 30., 68., 24., 22., 3., theme::ISLAND_HOVER, 0);
            box_q(window, 60., 68., 24., 22., 3., theme::PRESENCE_OFFLINE, 0);
            box_q(window, 0., 98., 84., 36., 5., theme::ISLAND_SOLID, theme::LINE);
            box_q(window, 10., 109., 46., 4., 2., theme::WIN_DOT, 0);
            box_q(window, 10., 119., 60., 3., 1.5, theme::LINE, 0);

            // Center column: hero landscape + 2 lower frames
            box_q(window, 96., 0., 132., 90., 5., theme::WELL_BG, theme::LINE_STRONG);
            poly(window, &[(110., 74.), (144., 40.), (170., 62.), (192., 46.), (216., 74.)], theme::LINE);
            circle_q(window, 196., 24., 9., theme::BADGE_OVERLAY_LINE);
            box_q(window, 96., 100., 62., 34., 5., theme::WELL_BG, theme::LINE);
            box_q(window, 166., 100., 62., 34., 5., theme::WELL_BG, theme::LINE);

            // Right column: upper preview + lower text card
            box_q(window, 240., 0., 72., 62., 5., theme::WELL_BG, theme::LINE);
            box_q(window, 252., 14., 48., 34., 3., theme::TAG_CHIP_BG, 0);
            box_q(window, 240., 72., 72., 62., 5., theme::WELL_BG, theme::LINE);
            box_q(window, 252., 88., 38., 4., 2., theme::WIN_DOT, 0);
            box_q(window, 252., 98., 48., 3., 1.5, theme::LINE, 0);
            box_q(window, 252., 107., 32., 3., 1.5, theme::LINE, 0);
        },
    )
    .size_full();
    div()
        .w(px(EMPTY_PREVIEW_W))
        .h(px(EMPTY_PREVIEW_H))
        .p(px(theme::SPACE_12))
        .mb(px(theme::SPACE_4))
        .rounded(px(theme::R_LG))
        .bg(col(theme::ISLAND_SOLID))
        .border_1()
        .border_color(col(theme::LINE))
        .shadow(ui_view::shadows_with_spec(&theme::SHADOW_ISLAND))
        .child(paint)
        .into_any_element()
}

/// Render the 102px miniature wireframe thumbnail for a starter template card (`02-home-empty.html`).
pub(crate) fn render_starter_thumb(id: &str) -> AnyElement {
    let kind = id.strip_prefix("library:template:").unwrap_or("three-pages").to_owned();
    let art = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let sx = f32::from(bounds.size.width) / 200.0;
            let sy = f32::from(bounds.size.height) / 102.0;
            let box_q = |window: &mut Window, x: f32, y: f32, w: f32, h: f32, r: f32, bg: u32, stroke: u32| {
                let b = Bounds {
                    origin: point(px(ox + x * sx), px(oy + y * sy)),
                    size: size(px(w * sx), px(h * sy)),
                };
                window.paint_quad(PaintQuad {
                    bounds: b,
                    corner_radii: Corners::all(px(r * sx.min(sy))),
                    background: col(bg).into(),
                    border_widths: if stroke == 0 { Edges::default() } else { Edges::all(px(1.0)) },
                    border_color: if stroke == 0 { transparent_black() } else { col(stroke).into() },
                    border_style: BorderStyle::Solid,
                });
            };
            let poly = |window: &mut Window, pts: &[(f32, f32)], bg: u32| {
                let mut pb = PathBuilder::fill();
                if let Some((x0, y0)) = pts.first() {
                    pb.move_to(point(px(ox + x0 * sx), px(oy + y0 * sy)));
                    for (x, y) in &pts[1..] {
                        pb.line_to(point(px(ox + x * sx), px(oy + y * sy)));
                    }
                    pb.close();
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, col(bg));
                    }
                }
            };
            match kind.as_str() {
                "three-pages" => {
                    for x in [12., 74., 136.] {
                        box_q(window, x, 14., 52., 74., 3., theme::ISLAND_SOLID, theme::LINE);
                        box_q(window, x + 6., 22., 24., 4., 1.5, theme::WIN_DOT, 0);
                    }
                }
                "hyper-casual" => {
                    box_q(window, 14., 14., 76., 74., 3., theme::ISLAND_SOLID, theme::LINE);
                    poly(window, &[(52., 28.), (74., 40.), (52., 52.), (30., 40.)], theme::WIN_DOT);
                    poly(window, &[(30., 40.), (52., 52.), (52., 74.), (30., 62.)], theme::LINE);
                    poly(window, &[(74., 40.), (52., 52.), (52., 74.), (74., 62.)], theme::TAG_CHIP_BG);
                    box_q(window, 98., 14., 40., 34., 3., theme::ISLAND_SOLID, theme::LINE);
                    box_q(window, 146., 14., 40., 34., 3., theme::ISLAND_SOLID, theme::LINE);
                    box_q(window, 98., 54., 88., 34., 3., theme::ISLAND_SOLID, theme::LINE);
                }
                "web" => {
                    box_q(window, 14., 14., 110., 44., 3., theme::ISLAND_SOLID, theme::LINE);
                    box_q(window, 22., 24., 56., 6., 2., theme::WIN_DOT, 0);
                    box_q(window, 22., 36., 88., 4., 1.5, theme::LINE, 0);
                    box_q(window, 132., 14., 54., 74., 3., theme::ISLAND_SOLID, theme::LINE);
                    box_q(window, 14., 64., 32., 24., 3., theme::ISLAND_RAISED, 0);
                    box_q(window, 52., 64., 32., 24., 3., theme::ISLAND_HOVER, 0);
                    box_q(window, 90., 64., 34., 24., 3., theme::PRESENCE_OFFLINE, 0);
                }
                _ => {
                    // Demo board colourful composition (tokens palette)
                    box_q(window, 14., 14., 66., 46., 3., theme::ISLAND_RAISED, theme::LINE);
                    box_q(window, 49., 21., 18., 18., 9., theme::PEER_1, 0);
                    box_q(window, 86., 14., 46., 46., 3., theme::ISLAND_HOVER, theme::LINE);
                    let ring = Bounds {
                        origin: point(px(ox + 97. * sx), px(oy + 25. * sy)),
                        size: size(px(24. * sx), px(24. * sy)),
                    };
                    window.paint_quad(PaintQuad {
                        bounds: ring,
                        corner_radii: Corners::all(px(12. * sx.min(sy))),
                        background: transparent_black().into(),
                        border_widths: Edges::all(px(3.0)),
                        border_color: col(theme::ACCENT).into(),
                        border_style: BorderStyle::Solid,
                    });
                    box_q(window, 138., 14., 48., 74., 3., theme::ISLAND_SOLID, theme::LINE);
                    poly(window, &[(162., 32.), (174., 50.), (162., 68.), (150., 50.)], theme::LIVE);
                    box_q(window, 14., 66., 118., 22., 3., theme::PEER_0, 0);
                }
            }
        },
    )
    .size_full();
    div()
        .w_full()
        .h(px(STARTER_THUMB_H))
        .rounded(px(theme::R_SM))
        .bg(col(theme::WELL_BG))
        .border_1()
        .border_color(col(theme::LINE_SOFT))
        .overflow_hidden()
        .child(art)
        .into_any_element()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardThumbData {
    #[serde(default)]
    board_id: String,
    #[serde(default)]
    blobs: Vec<String>,
    #[serde(default)]
    swatches: Vec<String>,
    #[serde(default)]
    tiles: Vec<ref_core::library::PreviewTile>,
    #[serde(default)]
    pinned: bool,
}

/// `.art-frame svg`: the board drawn small, its 440 x 240 space cropped to the frame (`slice`).
fn mini_board(studio: &mut Studio, board_id: &str, tiles: &[ref_core::library::PreviewTile]) -> AnyElement {
    let tiles: Vec<AnyElement> = tiles.iter().map(|t| {
        let image = t.blob.as_deref().and_then(|hash| load_thumb_image(studio, board_id, hash));
        let fill = t.fill.as_deref().map(frame::color).filter(|&c| c != 0);
        let [x, y, w, h] = t.rect;
        let tile = div().absolute().left(relative(x)).top(relative(y)).w(relative(w)).h(relative(h))
            .overflow_hidden().bg(fill.map_or_else(|| col(theme::WELL_BG), raw_col));
        let tile = if t.round { tile.rounded_full() } else { tile.rounded(px(theme::MINI_R)) };
        tile.children(image.map(|i| img(i).size_full().object_fit(ObjectFit::Cover))).into_any_element()
    }).collect();
    div().size_full().flex().items_center().justify_center().overflow_hidden()
        .child(div().relative().w_full().flex_shrink_0().aspect_ratio(theme::MINI_W / theme::MINI_H).children(tiles))
        .into_any_element()
}

pub(crate) fn sniff_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else if bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        Some(ImageFormat::Tiff)
    } else {
        None
    }
}

fn load_thumb_image(studio: &mut Studio, board_id: &str, hash: &str) -> Option<Arc<gpui_kit::Image>> {
    let key = (board_id.to_owned(), hash.to_owned());
    if let Some(cached) = studio.thumb_cache.get(&key) {
        return cached.clone();
    }
    let loaded = ref_core::library::board_blob(&studio.core, board_id, hash).and_then(|bytes| {
        let format = sniff_image_format(&bytes)?;
        Some(Arc::new(gpui_kit::Image::from_bytes(format, bytes)))
    });
    if studio.thumb_cache.len() > 256 {
        studio.thumb_cache.clear();
    }
    studio.thumb_cache.insert(key, loaded.clone());
    loaded
}

fn image_tile(image: Arc<gpui_kit::Image>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .rounded(px(theme::R_SWATCH))
        .bg(col(theme::WELL_BG))
        .child(img(image).size_full().object_fit(ObjectFit::Cover))
}

/// Build the image + swatch collage inside `.art-frame` from a `"board-thumbnail"` custom node.
pub(crate) fn render_board_thumbnail_collage(
    studio: &mut Studio,
    data: &str,
) -> Option<(AnyElement, bool)> {
    let parsed = serde_json::from_str::<BoardThumbData>(data).ok()?;
    if !parsed.tiles.is_empty() {
        return Some((mini_board(studio, &parsed.board_id, &parsed.tiles), parsed.pinned));
    }
    let images: Vec<Arc<gpui_kit::Image>> = parsed
        .blobs
        .iter()
        .take(4)
        .filter_map(|hash| load_thumb_image(studio, &parsed.board_id, hash))
        .collect();
    let swatches: Vec<u32> = parsed
        .swatches
        .iter()
        .take(5)
        .map(|s| frame::color(s))
        .filter(|&c| c != 0)
        .collect();

    if images.is_empty() && swatches.is_empty() {
        return None;
    }

    let content = if !images.is_empty() {
        let collage = match images.len() {
            1 => div().size_full().child(image_tile(images[0].clone())),
            2 => div()
                .size_full()
                .flex()
                .gap(px(theme::SPACE_3))
                .child(image_tile(images[0].clone()))
                .child(image_tile(images[1].clone())),
            3 => div()
                .size_full()
                .flex()
                .gap(px(theme::SPACE_3))
                .child(div().flex_1().min_w_0().h_full().flex().child(image_tile(images[0].clone())))
                .child(
                    div()
                        .w(relative(0.38))
                        .h_full()
                        .flex()
                        .flex_col()
                        .gap(px(theme::SPACE_3))
                        .child(image_tile(images[1].clone()))
                        .child(image_tile(images[2].clone())),
                ),
            _ => div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_3))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .gap(px(theme::SPACE_3))
                        .child(image_tile(images[0].clone()))
                        .child(image_tile(images[1].clone())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .gap(px(theme::SPACE_3))
                        .child(image_tile(images[2].clone()))
                        .child(image_tile(images[3].clone())),
                ),
        };
        div()
            .relative()
            .size_full()
            .p(px(theme::SPACE_4))
            .child(collage)
            .when(!swatches.is_empty(), |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(theme::SPACE_8))
                        .bottom(px(theme::SPACE_8))
                        .p(px(theme::SPACE_2))
                        .rounded(px(theme::R_CHIP))
                        .bg(col(theme::BADGE_OVERLAY_BG))
                        .border_1()
                        .border_color(col(theme::BADGE_OVERLAY_LINE))
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_3))
                        .children(swatches.into_iter().map(|c| {
                            div()
                                .size(px(theme::SPACE_12))
                                .rounded(px(theme::R_SWATCH))
                                .bg(raw_col(c))
                                .border_1()
                                .border_color(col(theme::SWATCH_BORDER))
                        })),
                )
            })
            .into_any_element()
    } else {
        // Swatch-only board preview: studio colour tiles arranged cleanly inside the frame.
        let tiles = swatches.into_iter().map(|c| {
            div()
                .flex_1()
                .h_full()
                .rounded(px(theme::R_XS))
                .bg(raw_col(c))
                .border_1()
                .border_color(col(theme::SWATCH_BORDER))
        });
        div()
            .size_full()
            .p(px(theme::SPACE_14))
            .flex()
            .items_stretch()
            .gap(px(theme::SPACE_8))
            .children(tiles)
            .into_any_element()
    };

    Some((content, parsed.pinned))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionGraphData {
    #[serde(default)]
    selected: Option<String>,
    #[serde(default)]
    current: Option<CurrentRow>,
    #[serde(default)]
    lanes: Vec<LaneInfo>,
    #[serde(default)]
    versions: Vec<VersionEntry>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CurrentRow {
    #[serde(default)]
    label: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    subtitle: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaneInfo {
    #[serde(default)]
    peer_index: usize,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionEntry {
    id: String,
    #[serde(default)]
    short_hash: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    tag_icon: Option<String>,
    #[serde(default)]
    who: String,
    #[serde(default)]
    when: String,
    #[serde(default)]
    delta: String,
    #[serde(default)]
    delta_kind: String,
    #[serde(default)]
    lane: usize,
    #[serde(default)]
    restored_from: Option<String>,
}

struct GraphNodePaint {
    x: f32,
    y: f32,
    color: u32,
    kind: String,
    selected: bool,
    is_current: bool,
}

struct GraphEdgePaint {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: u32,
}

struct RestoreArcPaint {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

fn eval_cubic(p0: [f32; 2], p1: [f32; 2], p2: [f32; 2], p3: [f32; 2], t: f32) -> [f32; 2] {
    let u = 1.0 - t;
    let tt = t * t;
    let uu = u * u;
    let uuu = uu * u;
    let ttt = tt * t;
    [
        uuu * p0[0] + 3.0 * uu * t * p1[0] + 3.0 * u * tt * p2[0] + ttt * p3[0],
        uuu * p0[1] + 3.0 * uu * t * p1[1] + 3.0 * u * tt * p2[1] + ttt * p3[1],
    ]
}

fn paint_cubic_stroke(
    window: &mut Window,
    ox: f32,
    oy: f32,
    p0: [f32; 2],
    p1: [f32; 2],
    p2: [f32; 2],
    p3: [f32; 2],
    width: f32,
    color: u32,
) {
    let mut pb = PathBuilder::stroke(px(width));
    pb.move_to(point(px(ox + p0[0]), px(oy + p0[1])));
    const STEPS: usize = 14;
    for s in 1..=STEPS {
        let p = eval_cubic(p0, p1, p2, p3, s as f32 / STEPS as f32);
        pb.line_to(point(px(ox + p[0]), px(oy + p[1])));
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, col(color));
    }
}

fn paint_dashed_polyline(window: &mut Window, ox: f32, oy: f32, pts: &[[f32; 2]], color: u32) {
    const DASH: f32 = 2.5;
    const GAP: f32 = 4.5;
    let period = DASH + GAP;
    let mut dist = 0.0f32;
    for seg in pts.windows(2) {
        let a = seg[0];
        let b = seg[1];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if len < 0.001 {
            continue;
        }
        let mut s = 0.0f32;
        while s < len {
            let phase = (dist + s) % period;
            if phase < DASH {
                let take = (DASH - phase).min(len - s);
                let t0 = s / len;
                let t1 = (s + take) / len;
                let mut pb = PathBuilder::stroke(px(2.0));
                pb.move_to(point(px(ox + a[0] + dx * t0), px(oy + a[1] + dy * t0)));
                pb.line_to(point(px(ox + a[0] + dx * t1), px(oy + a[1] + dy * t1)));
                if let Ok(path) = pb.build() {
                    window.paint_path(path, col(color));
                }
                s += take;
            } else {
                s += (period - phase).min(len - s);
            }
        }
        dist += len;
    }
}

fn paint_circle(
    window: &mut Window,
    cx: f32,
    cy: f32,
    radius: f32,
    fill: u32,
    stroke: u32,
    stroke_w: f32,
) {
    let outer = radius + stroke_w / 2.0;
    let bounds = Bounds {
        origin: point(px(cx - outer), px(cy - outer)),
        size: size(px(outer * 2.0), px(outer * 2.0)),
    };
    window.paint_quad(PaintQuad {
        bounds,
        corner_radii: Corners::all(px(outer)),
        background: if fill == 0 { transparent_black().into() } else { col(fill).into() },
        border_widths: if stroke == 0 || stroke_w <= 0.0 {
            Edges::default()
        } else {
            Edges::all(px(stroke_w))
        },
        border_color: if stroke == 0 { transparent_black() } else { col(stroke).into() },
        border_style: BorderStyle::Solid,
    });
}

/// Render the multi-lane Version history commit graph (`30-versions.html`).
pub(crate) fn render_version_graph(
    id: &str,
    data: &str,
    panel: Panel,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let Ok(graph) = serde_json::from_str::<VersionGraphData>(data) else {
        return Empty.into_any_element();
    };
    let has_current = graph.current.is_some();
    if !has_current && graph.versions.is_empty() {
        return Empty.into_any_element();
    }

    let lane_count = graph.lanes.len().max(1);
    let lane_step = if lane_count > 4 {
        ((GRAPH_RESTORE_X - 18.0 - GRAPH_LANE_X0) / (lane_count - 1) as f32).max(10.0)
    } else {
        GRAPH_LANE_STEP
    };
    let lane_x = |lane: usize| GRAPH_LANE_X0 + (lane as f32) * lane_step;
    let lane_color = |lane: usize| {
        let p = graph.lanes.get(lane).map_or(lane, |l| l.peer_index);
        theme::PEER_COLORS[p % theme::PEER_COLORS.len()]
    };

    let selected_id = graph.selected.as_deref().unwrap_or("");
    let mut nodes: Vec<GraphNodePaint> = Vec::new();
    let row_offset = usize::from(has_current);
    if has_current {
        nodes.push(GraphNodePaint {
            x: lane_x(0),
            y: GRAPH_ROW_H / 2.0,
            color: lane_color(0),
            kind: "current".into(),
            selected: false,
            is_current: true,
        });
    }
    for (idx, entry) in graph.versions.iter().enumerate() {
        let r = idx + row_offset;
        nodes.push(GraphNodePaint {
            x: lane_x(entry.lane),
            y: (r as f32) * GRAPH_ROW_H + GRAPH_ROW_H / 2.0,
            color: lane_color(entry.lane),
            kind: entry.kind.clone(),
            selected: !entry.id.is_empty() && entry.id == selected_id,
            is_current: false,
        });
    }

    let mut edges: Vec<GraphEdgePaint> = Vec::new();
    for pair in nodes.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        let edge_color = if (b.x - GRAPH_LANE_X0).abs() > 0.5 { b.color } else { a.color };
        edges.push(GraphEdgePaint { x0: a.x, y0: a.y, x1: b.x, y1: b.y, color: edge_color });
    }

    let mut restores: Vec<RestoreArcPaint> = Vec::new();
    for (idx, entry) in graph.versions.iter().enumerate() {
        if let Some(target_id) = &entry.restored_from
            && let Some(target_idx) = graph.versions.iter().position(|v| &v.id == target_id)
        {
            let src = &nodes[idx + row_offset];
            let dst = &nodes[target_idx + row_offset];
            restores.push(RestoreArcPaint { x0: src.x, y0: src.y, x1: dst.x, y1: dst.y });
        }
    }

    let node_count = nodes.len();
    let total_h = (node_count as f32) * GRAPH_ROW_H;
    let svg_overlay = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            for e in &edges {
                let mid_y = (e.y0 + e.y1) / 2.0;
                paint_cubic_stroke(
                    window,
                    ox,
                    oy,
                    [e.x0, e.y0],
                    [e.x0, mid_y],
                    [e.x1, mid_y],
                    [e.x1, e.y1],
                    2.0,
                    e.color,
                );
            }
            for arc in &restores {
                let mut pts = Vec::with_capacity(32);
                let top_bend = arc.y0 + 24.0;
                let bot_bend = arc.y1 - 24.0;
                for s in 0..=8 {
                    let t = s as f32 / 8.0;
                    pts.push(eval_cubic(
                        [arc.x0, arc.y0],
                        [GRAPH_RESTORE_X, arc.y0],
                        [GRAPH_RESTORE_X, arc.y0],
                        [GRAPH_RESTORE_X, top_bend],
                        t,
                    ));
                }
                pts.push([GRAPH_RESTORE_X, bot_bend]);
                for s in 1..=8 {
                    let t = s as f32 / 8.0;
                    pts.push(eval_cubic(
                        [GRAPH_RESTORE_X, bot_bend],
                        [GRAPH_RESTORE_X, arc.y1],
                        [GRAPH_RESTORE_X, arc.y1],
                        [arc.x1, arc.y1],
                        t,
                    ));
                }
                paint_dashed_polyline(window, ox, oy, &pts, theme::SUBTLE);
            }
            for n in &nodes {
                let cx = ox + n.x;
                let cy = oy + n.y;
                if n.is_current {
                    paint_circle(window, cx, cy, 8.0, 0, theme::PEER_0, 1.5);
                    paint_circle(window, cx, cy, 4.5, theme::PEER_0, theme::ISLAND_SOLID, 2.0);
                    continue;
                }
                if n.selected {
                    paint_circle(window, cx, cy, 9.0, 0, theme::ACCENT, 1.75);
                }
                match n.kind.as_str() {
                    "guard" => paint_circle(window, cx, cy, 5.5, theme::WARN, theme::ISLAND_SOLID, 2.0),
                    "manual" => paint_circle(window, cx, cy, 5.5, n.color, theme::ISLAND_SOLID, 2.0),
                    "safety" => paint_circle(window, cx, cy, 4.5, theme::ISLAND_SOLID, n.color, 2.0),
                    "first" => paint_circle(window, cx, cy, 4.5, n.color, theme::ISLAND_SOLID, 2.0),
                    _ => paint_circle(window, cx, cy, 4.0, n.color, theme::ISLAND_SOLID, 2.0),
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .w(px(GRAPH_W))
    .h(px(total_h));

    let mut rows: Vec<AnyElement> = Vec::with_capacity(node_count);
    if let Some(current) = graph.current {
        let label = if current.label.is_empty() { ref_core::i18n::tr("Current board").into_owned() } else { current.label };
        let tag = if current.tag.is_empty() { ref_core::i18n::tr("Now").into_owned() } else { current.tag };
        rows.push(
            div()
                .id(SharedString::from(format!("ui-vg-cur-{id}")))
                .w_full()
                .h(px(GRAPH_ROW_H))
                .pl(px(GRAPH_W))
                .pr(px(theme::SPACE_16))
                .border_b_1()
                .border_color(col(theme::LINE_SOFT))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_12))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(theme::SPACE_2))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.0))
                                .min_w_0()
                                .child(
                                    style_text(div(), theme::TYPE_CONTROL_STRONG)
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_color(col(theme::INK_STRONG))
                                        .child(label),
                                )
                                .child(
                                    style_text(div(), theme::TYPE_BADGE)
                                        .h(px(theme::TAG_H))
                                        .px(px(theme::SPACE_6))
                                        .rounded(px(theme::R_CHIP))
                                        .bg(col(theme::LIVE_SOFT))
                                        .border_1()
                                        .border_color(col(theme::LIVE_BORDER))
                                        .text_color(col(theme::LIVE))
                                        .flex()
                                        .items_center()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child(tag),
                                ),
                        )
                        .child(
                            ui_view::style_tnum(div(), theme::TYPE_CAPTION)
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_color(col(theme::SUBTLE))
                                .child(current.subtitle),
                        ),
                )
                .into_any_element(),
        );
    }

    for (index, entry) in graph.versions.into_iter().enumerate() {
        let selected = !entry.id.is_empty() && entry.id == selected_id;
        let event_id = id.to_owned();
        let version_id = entry.id.clone();
        let is_guard = entry.kind == "guard";
        let tag_el = entry.tag.map(|tag_text| {
            let (bg, border, fg) = if is_guard {
                (theme::WARN_SOFT, theme::WARN_BORDER, theme::WARN)
            } else {
                (theme::ISLAND_RAISED, theme::LINE, theme::MUTED)
            };
            style_text(div(), theme::TYPE_BADGE)
                .h(px(theme::TAG_H))
                .px(px(theme::SPACE_6))
                .rounded(px(theme::R_CHIP))
                .bg(col(bg))
                .border_1()
                .border_color(col(border))
                .text_color(col(fg))
                .flex()
                .items_center()
                .gap(px(theme::SPACE_4))
                .flex_shrink_0()
                .when_some(entry.tag_icon, |d, icon| {
                    d.child(svg().path(icon).size(px(theme::ICO_XS)).text_color(col(fg)))
                })
                .child(tag_text)
        });
        let delta_color = match entry.delta_kind.as_str() {
            "plus" => theme::LIVE,
            "minus" => theme::DANGER,
            _ => theme::SUBTLE,
        };
        let row = div()
            .id(SharedString::from(format!("ui-vg-{id}-{index}")))
            .w_full()
            .h(px(GRAPH_ROW_H))
            .pl(px(GRAPH_W))
            .pr(px(theme::SPACE_16))
            .border_b_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_12))
            .cursor_pointer()
            .when(selected, |d| d.bg(col(theme::ACCENT_SOFT)))
            .when(!selected, |d| d.hover(|d| d.bg(col(theme::KBD_BOX_BG))))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(
                    Event::Ui(panel, event_id.clone(), Value::Text(version_id.clone())),
                    window,
                    cx,
                );
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .min_w_0()
                            .child(
                                style_text(div(), theme::TYPE_CONTROL_STRONG)
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(col(theme::INK_STRONG))
                                    .child(entry.label),
                            )
                            .children(tag_el),
                    )
                    .child(
                        style_text(div(), theme::TYPE_CAPTION)
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(theme::SPACE_12))
                            .text_color(col(theme::SUBTLE))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(entry.who),
                            )
                            .when(!entry.when.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .font_features(ui_view::tabular_nums())
                                        .child(entry.when),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_10))
                    .flex_shrink_0()
                    .when(!entry.delta.is_empty(), |d| {
                        d.child(
                            ui_view::style_tnum(div(), theme::TYPE_CAPTION_STRONG)
                                .min_w(px(theme::VERSION_DELTA_W))
                                .text_right()
                                .whitespace_nowrap()
                                .text_color(col(delta_color))
                                .child(entry.delta),
                        )
                    })
                    .when(!entry.short_hash.is_empty(), |d| {
                        d.child(
                            style_text(div(), theme::TYPE_MONO)
                                .min_w(px(theme::VERSION_HASH_W))
                                .text_right()
                                .whitespace_nowrap()
                                .text_color(col(theme::SUBTLE))
                                .child(entry.short_hash),
                        )
                    }),
            );
        rows.push(row.into_any_element());
    }

    div()
        .relative()
        .w_full()
        .min_h(px(total_h))
        .bg(col(theme::ISLAND_SOLID))
        .flex()
        .flex_col()
        .children(rows)
        .child(svg_overlay)
        .into_any_element()
}

/// Paint one full-colour reaction sticker from `ref_core::sticker::pieces` into a square box.
pub(crate) fn render_sticker(key: &str, size_px: f32) -> AnyElement {
    let pieces = ref_core::sticker::pieces(key);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let sx = f32::from(bounds.size.width) / 120.0;
            let sy = f32::from(bounds.size.height) / 120.0;
            let scale = sx.min(sy);
            for piece in &pieces {
                if piece.fill != 0 {
                    for (closed, pts) in &piece.paths {
                        if !*closed || pts.len() < 3 {
                            continue;
                        }
                        let mut pb = PathBuilder::fill();
                        pb.move_to(point(px(ox + pts[0][0] as f32 * sx), px(oy + pts[0][1] as f32 * sy)));
                        for p in &pts[1..] {
                            pb.line_to(point(px(ox + p[0] as f32 * sx), px(oy + p[1] as f32 * sy)));
                        }
                        pb.close();
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, col(piece.fill));
                        }
                    }
                }
                if piece.stroke != 0 && piece.width > 0.0 {
                    let w = (piece.width as f32 * scale).max(1.0);
                    for (closed, pts) in &piece.paths {
                        if pts.len() < 2 {
                            continue;
                        }
                        let mut pb = PathBuilder::stroke(px(w));
                        pb.move_to(point(px(ox + pts[0][0] as f32 * sx), px(oy + pts[0][1] as f32 * sy)));
                        for p in &pts[1..] {
                            pb.line_to(point(px(ox + p[0] as f32 * sx), px(oy + p[1] as f32 * sy)));
                        }
                        if *closed {
                            pb.close();
                        }
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, col(piece.stroke));
                        }
                    }
                }
            }
        },
    )
    .size(px(size_px))
    .flex_shrink_0()
    .into_any_element()
}

/// A box with a dashed border, placed by the caller.
pub(crate) fn dashed_box(radius: f32, width: f32, border: u32, fill: u32) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            window.paint_quad(PaintQuad {
                bounds,
                corner_radii: Corners::all(px(radius)),
                background: col(fill).into(),
                border_widths: Edges::all(px(width)),
                border_color: col(border).into(),
                border_style: BorderStyle::Dashed,
            });
        },
    )
}

/// Paint the dashed gold `.drop-perimeter` frame while dragging files (`26-empty-board.html`).
pub(crate) fn render_drop_perimeter() -> AnyElement {
    canvas(
        |_, _, _| {},
        |bounds, _, window, _| {
            let mut tint: Hsla = col(theme::ACCENT_SOFT).into();
            tint.a *= 0.125;
            window.paint_quad(PaintQuad {
                bounds,
                corner_radii: Corners::all(px(theme::R_LG)),
                background: tint.into(),
                border_widths: Edges::all(px(1.5)),
                border_color: col(theme::ACCENT_BORDER).into(),
                border_style: BorderStyle::Dashed,
            });
        },
    )
    .absolute()
    .top(px(62.0))
    .right(px(theme::SPACE_24))
    .bottom(px(66.0))
    .left(px(theme::SPACE_24))
    .into_any_element()
}

/// Render the bottom-right board navigator minimap from a `"minimap"` custom node.
pub(crate) fn render_minimap(
    studio: &mut Studio,
    data: &str,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let model = match &studio.shell_ui.minimap_cache {
        Some((cached, model)) if cached == data => model.clone(),
        _ => {
            let Ok(parsed) = serde_json::from_str::<ref_core::panels::minimap::Model>(data) else {
                return Empty.into_any_element();
            };
            let arc = Arc::new(parsed);
            studio.shell_ui.minimap_cache = Some((data.to_owned(), arc.clone()));
            arc
        }
    };
    let width = model.width;
    let height = model.height;
    let bounds_cell = studio.shell_ui.minimap_bounds.clone();
    let measure_cell = bounds_cell.clone();
    let paint_model = model;
    let paint = canvas(
        move |bounds, _, _| {
            measure_cell.set(Some(bounds));
        },
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let sx = f32::from(bounds.size.width) / paint_model.width.max(1.0);
            let sy = f32::from(bounds.size.height) / paint_model.height.max(1.0);
            let mut neutral: Hsla = col(theme::SUBTLE).into();
            neutral.a *= 0.55;
            for item in &paint_model.items {
                let [x, y, w, h] = item.rect;
                let rw = (w * sx).max(1.5);
                let rh = (h * sy).max(1.5);
                let radius = if item.round { rw.min(rh) / 2.0 } else { 1.0 };
                let rect = Bounds {
                    origin: point(px(ox + x * sx), px(oy + y * sy)),
                    size: size(px(rw), px(rh)),
                };
                if item.outline {
                    window.paint_quad(PaintQuad {
                        bounds: rect,
                        corner_radii: Corners::all(px(radius)),
                        background: transparent_black().into(),
                        border_widths: Edges::all(px(1.0)),
                        border_color: col(theme::LINE_STRONG).into(),
                        border_style: BorderStyle::Solid,
                    });
                } else {
                    let fill: Hsla = item
                        .fill
                        .as_deref()
                        .map(frame::color)
                        .filter(|&c| c != 0)
                        .map(|c| Hsla::from(raw_col(c)))
                        .unwrap_or(neutral);
                    window.paint_quad(PaintQuad {
                        bounds: rect,
                        corner_radii: Corners::all(px(radius)),
                        background: fill.into(),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                }
            }
            if let Some([vx, vy, vw, vh]) = paint_model.viewport {
                let vcx = ox + (vx + vw / 2.0) * sx;
                let vcy = oy + (vy + vh / 2.0) * sy;
                let rw = (vw * sx).max(6.0);
                let rh = (vh * sy).max(6.0);
                let vp_rect = Bounds {
                    origin: point(px(vcx - rw / 2.0), px(vcy - rh / 2.0)),
                    size: size(px(rw), px(rh)),
                };
                window.paint_quad(PaintQuad {
                    bounds: vp_rect,
                    corner_radii: Corners::all(px(2.0)),
                    background: col(theme::ACCENT_SOFT).into(),
                    border_widths: Edges::all(px(1.5)),
                    border_color: col(theme::ACCENT).into(),
                    border_style: BorderStyle::Solid,
                });
            }
        },
    )
    .size_full();

    let dragging = studio.shell_ui.dragging_minimap.is_some();
    let down_bounds = bounds_cell;
    div()
        .id("minimap-canvas")
        .relative()
        .w(px(width))
        .h(px(height))
        .rounded(px(theme::R_MD))
        .bg(col(theme::ISLAND_QUIET_BG))
        .border_1()
        .border_color(col(theme::ISLAND_QUIET_LINE))
        .shadow(ui_view::shadows_with_spec(&theme::SHADOW_ISLAND))
        .overflow_hidden()
        .occlude()
        .cursor(if dragging { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let drag = shell::MinimapDrag { bounds: down_bounds.clone() };
                this.shell_ui.dragging_minimap = Some(drag.clone());
                this.apply_minimap_drag(&drag, e.position, window, cx);
            }),
        )
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
            cx.stop_propagation();
            let area = this.viewport_area();
            let at = [area[0] + area[2] / 2.0, area[1] + area[3] / 2.0];
            this.dispatch_event(Event::Wheel(crate::wheel_input(e, at)), window, cx);
        }))
        .on_pinch(cx.listener(|this, e: &PinchEvent, window, cx| {
            cx.stop_propagation();
            let area = this.viewport_area();
            let at = [area[0] + area[2] / 2.0, area[1] + area[3] / 2.0];
            this.dispatch_event(Event::Pinch { at, delta: f64::from(e.delta), alt: e.modifiers.alt }, window, cx);
        }))
        .child(paint)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::histogram_key_step;

    #[test]
    fn adjust_histogram_arrows_step_one_percent_and_ignore_other_keys() {
        assert_eq!(histogram_key_step("left"), Some(-0.01));
        assert_eq!(histogram_key_step("right"), Some(0.01));
        assert_eq!(histogram_key_step("up"), None);
        assert_eq!(histogram_key_step("enter"), None);
    }
}
