//! Floating toolbar tree and event handling for the selected board item(s) and active markup tool.
use crate::action::{self, Action};
use crate::camera::Camera;
use crate::color::PickerAction;
use crate::edit::{self, ArrowPreset, ColorTarget, Edit};
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::keys;
use crate::markup;
use crate::panels::context::raw_dims;
use crate::ink::PenPreset;
use crate::tool::{DrawMode, LINE_WIDTH_PRESETS, ShapeTool, Tool, ToolStyleDefaults, spawn_scale};
use crate::ui::{AdjustHistogram, ButtonKind, Choice, Node, Panel, SwatchStyle, Tone, Value, Widget};
use crate::{Core, Effect, Event, theme};
use ref_editor::{Command, CropShape, ImageAdjust, Kind, LineEnd, Node as BoardNode, ShapeKind, StrokeStyle, TagShape};
use std::borrow::Cow;

/// The 16 Studio palette swatches shared by colour pickers (`16-selection-text.html`).
pub(crate) const PALETTE: [&str; 16] = [
    "#f6f1e9", "#d2d8e0", "#929cab", "#241e12", "#0b0e13", "#7c9cff", "#4aa3ff", "#60cda0",
    "#b0f2cb", "#ebd89c", "#dca74e", "#e58958", "#d96b68", "#b7628a", "#b6a0ee", "#876a54",
];

/// Text highlight swatch presets as `(hex, label)`.
pub const HIGHLIGHTS: [(&str, &str); 5] = [
    ("#ffd64f", tr_key("Yellow")),
    ("#b0f2cb", tr_key("Green")),
    ("#9ebaff", tr_key("Blue")),
    ("#ff9fb4", tr_key("Pink")),
    ("#ff9c66", tr_key("Orange")),
];

pub(crate) const CHIP_HIGHLIGHT: &str = "#ffd64f";
const TAG_COLOUR: &str = "sel:color:tag";
pub(super) const TAG_COLOUR_POPOVER: &str = "sel:color:tag:popover";
const TAG_SHAPE_POPOVER: &str = "sel:tag-shape";
const SHAPE_POPOVER: &str = "sel:shape-kind";
/// The shapes a drawn shape can turn into; its words, colours and size stay.
const SHAPE_KINDS: [(ShapeKind, &str, &str, &str); 6] = [
    (ShapeKind::Rectangle, "rectangle", tr_key("Rectangle"), "shape-rect.svg"),
    (ShapeKind::RoundedRect, "rounded-rect", tr_key("Rounded rectangle"), "shape-rounded-rect.svg"),
    (ShapeKind::Ellipse, "ellipse", tr_key("Ellipse"), "shape-ellipse.svg"),
    (ShapeKind::SpeechBubble, "speech-bubble", tr_key("Speech bubble"), "shape-speech-bubble.svg"),
    (ShapeKind::Star, "star", tr_key("Star"), "shape-star.svg"),
    (ShapeKind::Polygon, "polygon", tr_key("Polygon"), "shape-polygon.svg"),
];

fn shape_kind_control(core: &Core, item: &BoardNode) -> Node {
    let open = !item.locked && core.popover.as_deref() == Some(SHAPE_POPOVER);
    let now = markup::resolved_shape(item);
    let icon = SHAPE_KINDS.iter().find(|(kind, ..)| *kind == now).unwrap_or(&SHAPE_KINDS[0]).3;
    let trigger = icon_button("sel:shape-kind:trigger", icon, &tr("Shape"), open, item.locked);
    let rows = SHAPE_KINDS.into_iter().map(|(kind, key, label, icon)| Node::leaf(format!("sel:shape-kind:{key}"), Widget::Button {
        label: tr_str(label).into_owned(), icon: Some(icon.into()), shortcut: None, selected: kind == now, disabled: item.locked, danger: false, swatch: None,
    })).collect();
    Node::with(SHAPE_POPOVER, Widget::Popover { trigger: Box::new(trigger), open, width: None },
        vec![Node::with("sel:shape-kind:menu", Widget::Menu, rows)])
}

fn set_shape_kind(core: &mut Core, item: &BoardNode, key: &str) -> Vec<Effect> {
    if item.locked || crate::sync::read_only(core) { return Vec::new(); }
    let Some((kind, ..)) = SHAPE_KINDS.iter().find(|(_, name, ..)| *name == key) else { return Vec::new() };
    let mut effects = if markup::resolved_shape(item) == *kind { Vec::new() } else {
        core.commit_board(Command::Patch {
            ids: vec![item.id.clone()],
            fields: [("shape".into(), serde_json::Value::from(key)),
                ("rounded".into(), serde_json::Value::from(*kind == ShapeKind::RoundedRect)),
                ("shapePoints".into(), serde_json::Value::Null)].into_iter().collect(),
        })
    };
    if close_popover(core) { push_view(&mut effects); }
    effects
}
const TEXT_FONT_MIN: f64 = 1.;
const TEXT_FONT_MAX: f64 = 4096.;
const TABLE_FONT_MIN: f64 = 8.;
const TABLE_FONT_MAX: f64 = 96.;
const TEXT_STEP_THRESHOLD: f64 = 14.;
const FIELD_MAX_LEN: usize = 120;
const LINK_DRAFT_KEY: &str = ":sel:link";
const LINK_ERR_KEY: &str = ":sel:link";
const LINK_POPOVER_ID: &str = "sel:attach-link:popover";
const LINE_POPOVER_ID: &str = "sel:line:popover";
const TEXT_STYLE_POPOVER_ID: &str = "sel:text-style:popover";
const ADJUST_POPOVER_ID: &str = "sel:adjust:popover";
/// Width of the Preview-style Adjust Color panel, in logical pixels.
pub const ADJUST_POPOVER_WIDTH: f32 = 296.;
/// Minimum outer height for the Adjust Color panel so the histogram and scrollable sliders never collapse.
pub const ADJUST_POPOVER_MIN_HEIGHT: f32 = 280.;
/// Preferred outer height for the full Adjust Color panel (histogram, levels, nine sliders, Reset All).
pub const ADJUST_POPOVER_PREFERRED_HEIGHT: f32 = 540.;

/// Which side of its selection a floating bar sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarSide {
    /// Above the selection (PureRef's placement).
    Above,
    /// Below it, when there is no room above.
    Below,
}

/// Slack (logical px) around the point where the bar stops fitting above/below its selection. The
/// bar keeps the side it is already on inside this band, so a slow pan or a zoom that grazes the
/// boundary can never make it flip frame after frame (a visible jitter); it takes `BAR_FLIP_BAND`
/// of real overflow before it moves to the other side and `BAR_FLIP_BAND` of room to come back.
pub const BAR_FLIP_BAND: f32 = 16.;

/// Pixel-snap one coordinate. Every floating bar position is a whole logical pixel, so a camera or a
/// measured bar size carrying a fraction cannot move it by less than a pixel (and back next frame).
fn snap(v: f32) -> f32 {
    if v.is_finite() { v.round() } else { v }
}

/// The side a bar of `height` takes for a selection spanning `top..bottom` (screen px, `lift` clears
/// a frame heading), inside `area`, given the side it was placed on last frame (hysteresis).
fn bar_side(top: f32, bottom: f32, lift: f32, height: f32, area: [f32; 4], previous: Option<BarSide>) -> BarSide {
    let gap = theme::SELECTION_TOOL_GAP;
    let above = top - lift.max(0.) - height - gap;
    let below = bottom + gap;
    let room_above = above - area[1];
    let room_below = area[1] + area[3] - (below + height);
    let fits_above = room_above >= 0.;
    let fits_below = room_below >= 0.;
    match previous {
        // Already above: it only leaves once it overflows the band, and never when below has no room.
        Some(BarSide::Above) if room_above >= -BAR_FLIP_BAND || !fits_below => BarSide::Above,
        // Already below: it only comes back once above fits with the band's worth of room to spare.
        Some(BarSide::Below) if room_above < BAR_FLIP_BAND && fits_below => BarSide::Below,
        _ if fits_above || !fits_below => BarSide::Above,
        _ => BarSide::Below,
    }
}

/// Place a bar of `size` for the selection rect on `side`: `selection_box + a fixed offset`, snapped to
/// whole pixels and clamped inside `area`. `left_aligned` is the desktop rule (left edge on the
/// selection's left edge, shifted left only when it would overflow the right edge); otherwise the bar
/// is centred over the selection.
fn place_on(selection_box: [f32; 4], lift: f32, size: [f32; 2], area: [f32; 4], side: BarSide, left_aligned: bool) -> [f32; 2] {
    let clamp = |v: f32, min: f32, max: f32| snap(v.clamp(min, max.max(min)));
    let left = snap(selection_box[0]);
    let top = snap(selection_box[1]);
    let width = snap(selection_box[2]);
    let height = snap(selection_box[3]);
    let gap = theme::SELECTION_TOOL_GAP;
    let y = match side {
        BarSide::Above => top - snap(lift.max(0.)) - size[1] - gap,
        BarSide::Below => top + height + gap,
    };
    let x = if left_aligned { left } else { left + (width - size[0]) / 2. };
    [clamp(x, area[0], area[0] + area[2] - size[0]), clamp(y, area[1], area[1] + area[3] - size[1])]
}

/// Compute `[left, top]` for every floating selection toolbar: centred over `selection_box`,
/// `theme::SELECTION_TOOL_GAP` above its top edge (plus any `top_label_lift`), flipped below
/// when there is no room above, pixel-snapped and clamped inside `area`.
pub fn place(selection_box: [f32; 4], top_label_lift: f32, size: [f32; 2], area: [f32; 4]) -> [f32; 2] {
    let side = bar_side(
        snap(selection_box[1]),
        snap(selection_box[1]) + snap(selection_box[3]),
        snap(top_label_lift),
        size[1],
        area,
        None,
    );
    place_on(selection_box, top_label_lift, size, area, side, false)
}

/// Compute `[left, top]` for desktop (`canvas_first`) floating selection toolbars: left-aligned
/// with `selection_box`'s left edge, shifted left just enough when it would overflow the right edge
/// of `area` (clamped inside `area`), and keeping the same above/below vertical placement.
pub fn place_left_aligned(selection_box: [f32; 4], top_label_lift: f32, size: [f32; 2], area: [f32; 4]) -> [f32; 2] {
    let side = bar_side(
        snap(selection_box[1]),
        snap(selection_box[1]) + snap(selection_box[3]),
        snap(top_label_lift),
        size[1],
        area,
        None,
    );
    place_on(selection_box, top_label_lift, size, area, side, true)
}

/// Side of the selection tool bar on which a popover opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverSide {
    /// Above the tool bar (the popover's bottom edge sits `gap` over the bar).
    Above,
    /// Below the tool bar.
    Below,
}

/// Choose the side of the selection tool bar `bar` (`[x, y, w, h]`, window pixels) on which a popover of
/// `size` opens, so it covers neither the bar (and so its trigger button) nor the selected `item` box.
///
/// `button_x` is the trigger button's left edge: the popover is left-aligned with it. Every candidate is
/// first clamped into `window` exactly as the renderer does, and only that clamped rect is judged. A side
/// whose clamped rect covers the bar is a last resort; among the others the preferred side (away from the
/// item) wins when it is clear of the item, then the other side, and otherwise the least item overlap wins
/// (ties keep the preferred side).
pub fn popover_side(
    bar: [f32; 4],
    button_x: f32,
    item: [f32; 4],
    size: [f32; 2],
    window: [f32; 2],
    gap: f32,
) -> PopoverSide {
    let preferred = if item[1] + item[3] / 2. >= bar[1] + bar[3] / 2. { PopoverSide::Above } else { PopoverSide::Below };
    let other = if preferred == PopoverSide::Above { PopoverSide::Below } else { PopoverSide::Above };
    let x = button_x.clamp(0., (window[0] - size[0]).max(0.));
    let max_y = (window[1] - size[1]).max(0.);
    let rect = |side: PopoverSide| {
        let y = match side {
            PopoverSide::Above => bar[1] - gap - size[1],
            PopoverSide::Below => bar[1] + bar[3] + gap,
        };
        [x, y.clamp(0., max_y), size[0], size[1]]
    };
    let overlap = |r: [f32; 4], o: [f32; 4]| {
        let w = (r[0] + r[2]).min(o[0] + o[2]) - r[0].max(o[0]);
        let h = (r[1] + r[3]).min(o[1] + o[3]) - r[1].max(o[1]);
        if w > 0. && h > 0. { w * h } else { 0. }
    };
    // (area over the bar, area over the item): lexicographic, smaller is better.
    let score = |side: PopoverSide| {
        let r = rect(side);
        (overlap(r, bar), overlap(r, item))
    };
    let (sp, so) = (score(preferred), score(other));
    if so.0 < sp.0 || (so.0 == sp.0 && so.1 < sp.1) { other } else { preferred }
}

/// Window-space placement of the Adjust Color popover.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdjustPopoverLayout {
    /// Side of the selection bar when placed above or below it, or `None` when placed beside the image.
    pub side: Option<PopoverSide>,
    /// Window-space `[left, top]` for the popover surface.
    pub pos: [f32; 2],
    /// Maximum outer height available for the popover surface (histogram + sliders scroll inside if needed).
    pub max_height: f32,
}

/// Place the Adjust Color panel clear of the selected image without collapsing below its minimum height.
///
/// Tries above or below `bar` at the trigger's clamped x position first; when neither side has at least
/// [`ADJUST_POPOVER_MIN_HEIGHT`] clear of `item`, places the panel beside `item` on the side with more
/// room and full window height available (avoiding `bar` vertically when room allows).
pub fn adjust_popover_layout(
    bar: [f32; 4],
    button_x: f32,
    item: [f32; 4],
    width: f32,
    preferred_height: f32,
    window: [f32; 2],
    gap: f32,
) -> AdjustPopoverLayout {
    let margin = theme::SPACE_8;
    let safe = [
        margin,
        margin,
        (window[0] - margin).max(margin),
        (window[1] - margin).max(margin),
    ];
    adjust_popover_layout_in(bar, button_x, item, width, preferred_height, safe, gap)
}

/// [`adjust_popover_layout`] bounded by an explicit safe rect `[min_left, min_top, max_right, max_bottom]`.
pub fn adjust_popover_layout_in(
    bar: [f32; 4],
    button_x: f32,
    item: [f32; 4],
    width: f32,
    preferred_height: f32,
    safe: [f32; 4],
    gap: f32,
) -> AdjustPopoverLayout {
    let [min_left, min_top, max_right, max_bottom] = safe;
    let avail_h = (max_bottom - min_top).max(40.);
    let min_h = ADJUST_POPOVER_MIN_HEIGHT.min(avail_h);
    let pref_h = preferred_height.max(min_h).min(avail_h);
    let max_left = (max_right - width).max(min_left);

    let x = button_x.clamp(min_left, max_left);
    let top_edge = bar[1] - gap;
    let bottom_edge = bar[1] + bar[3] + gap;
    let mut above = top_edge - min_top;
    let mut below = max_bottom - bottom_edge;
    if x < item[0] + item[2] && x + width > item[0] {
        let item_bottom = item[1] + item[3];
        if item[1] < top_edge && item_bottom > min_top {
            above = above.min(top_edge - item_bottom);
        }
        if item_bottom > bottom_edge && item[1] < max_bottom {
            below = below.min(item[1] - bottom_edge);
        }
    }
    let (above, below) = (above.max(0.), below.max(0.));

    if above >= min_h || below >= min_h {
        let prefer_above = item[1] + item[3] / 2. >= bar[1] + bar[3] / 2.;
        let side = if above > below || (above == below && prefer_above) {
            PopoverSide::Above
        } else {
            PopoverSide::Below
        };
        let room = match side {
            PopoverSide::Above => above,
            PopoverSide::Below => below,
        };
        let used_h = preferred_height.min(room);
        let top = match side {
            PopoverSide::Above => (top_edge - used_h).max(min_top),
            PopoverSide::Below => bottom_edge,
        };
        return AdjustPopoverLayout { side: Some(side), pos: [x, top], max_height: room };
    }

    // No room above or below without covering the image or collapsing below min_h:
    // place beside the image on the side with more room, using the available window height.
    let left_room = (item[0] - gap - min_left).max(0.);
    let right_room = (max_right - (item[0] + item[2] + gap)).max(0.);
    let beside_x = if right_room >= left_room {
        (item[0] + item[2] + gap).clamp(min_left, max_left)
    } else {
        (item[0] - gap - width).clamp(min_left, max_left)
    };

    let overlaps_bar_x = beside_x < bar[0] + bar[2] && beside_x + width > bar[0];
    let (top, max_height) = if overlaps_bar_x {
        let below_bar_h = (max_bottom - bottom_edge).max(0.);
        let above_bar_h = (top_edge - min_top).max(0.);
        if below_bar_h >= pref_h || (below_bar_h >= above_bar_h && below_bar_h >= min_h) {
            (bottom_edge, below_bar_h)
        } else if above_bar_h >= min_h {
            ((top_edge - preferred_height.min(above_bar_h)).max(min_top), above_bar_h)
        } else {
            (min_top, avail_h)
        }
    } else {
        let ideal_top = item[1].clamp(min_top, (max_bottom - pref_h).max(min_top));
        (ideal_top, (max_bottom - ideal_top).max(min_h).min(avail_h))
    };

    AdjustPopoverLayout { side: None, pos: [beside_x, top], max_height: max_height.max(min_h) }
}

/// Side and usable height for the Adjust Color panel (convenience wrapper over [`adjust_popover_layout`]).
pub fn adjust_popover_fit(
    bar: [f32; 4],
    button_x: f32,
    item: [f32; 4],
    width: f32,
    window: [f32; 2],
    gap: f32,
) -> (Option<PopoverSide>, f32) {
    let layout = adjust_popover_layout(bar, button_x, item, width, ADJUST_POPOVER_PREFERRED_HEIGHT, window, gap);
    (layout.side, layout.max_height)
}

/// Estimated `[w, h]` of the popover with id `popover_id` (used before it is measured).
pub fn popover_size_estimate(popover_id: Option<&str>) -> [f32; 2] {
    match popover_id {
        Some(id) if id.starts_with("sel:color:") || id == "sel:highlight:popover" => [theme::TEXT_COLOR_W, 560.],
        Some(TEXT_STYLE_POPOVER_ID) => [theme::TEXT_COLOR_W, 380.],
        Some(LINE_POPOVER_ID) => [theme::LINE_POPOVER_W, 640.],
        Some(LINK_POPOVER_ID) => [theme::LINK_POPOVER_W, 160.],
        Some(ADJUST_POPOVER_ID) => [ADJUST_POPOVER_WIDTH, 480.],
        _ => [theme::POPOVER_MENU_W, 320.],
    }
}

fn top_label_lift(all_items: &[&BoardNode], selected: &[&BoardNode], sel_box: [f32; 4], cam: Camera) -> f32 {
    let mut lift = 0.0_f32;
    for item in selected {
        if matches!(item.kind, Kind::Frame | Kind::Page) && !item.name.trim().is_empty() {
            let h = (f64::from(theme::CANVAS_HEADING_LIFT) * item.text_scale * cam.zoom) as f32;
            lift = lift.max(h);
        }
    }
    for frame in all_items.iter().filter(|n| n.kind == Kind::Frame && !n.name.trim().is_empty()) {
        let fb = screen_box(frame, cam);
        let label_h = (f64::from(theme::CANVAS_HEADING_LIFT) * frame.text_scale * cam.zoom) as f32;
        let h_inside = sel_box[0] >= fb[0] - 4. && sel_box[0] + sel_box[2] <= fb[0] + fb[2] + 4.;
        let near_top = fb[1] <= sel_box[1] + 2. && sel_box[1] - fb[1] <= label_h;
        if h_inside && near_top {
            lift = lift.max((sel_box[1] - (fb[1] - label_h)).max(0.));
        }
    }
    lift
}

/// Screen bounding box `[x, y, width, height]` and extra heading clearance `top_label_lift`
/// for the active visible selection, or `None` when nothing visible is selected (or access is pending).
pub fn selection_anchor(core: &Core) -> Option<([f32; 4], f32)> {
    if core.waiting_for_access() {
        return None;
    }
    let board = core.board.as_ref()?;
    let items: Vec<std::borrow::Cow<'_, BoardNode>> = core
        .selection
        .iter()
        .filter_map(|id| core.render_item_by_id(id))
        .filter(|i| core.modes().shows(i))
        .collect();
    if items.is_empty() {
        return None;
    }
    let cam = core.shown_camera();
    let boxes: Vec<[f32; 4]> = items.iter().map(|n| screen_box(n, cam)).collect();
    let left = boxes.iter().map(|b| b[0]).fold(f32::INFINITY, f32::min);
    let top = boxes.iter().map(|b| b[1]).fold(f32::INFINITY, f32::min);
    let right = boxes.iter().map(|b| b[0] + b[2]).fold(f32::NEG_INFINITY, f32::max);
    let bottom = boxes.iter().map(|b| b[1] + b[3]).fold(f32::NEG_INFINITY, f32::max);
    let sel_box = core.multi_selection_box().unwrap_or([left, top, right - left, bottom - top]);
    let visible_owned: Vec<std::borrow::Cow<'_, BoardNode>> = board
        .items()
        .into_iter()
        .filter(|i| core.modes().shows(i))
        .map(|i| core.render_item(i))
        .collect();
    let visible: Vec<&BoardNode> = visible_owned.iter().map(|n| n.as_ref()).collect();
    let item_refs: Vec<&BoardNode> = items.iter().map(|n| n.as_ref()).collect();
    let lift = top_label_lift(&visible, &item_refs, sel_box, cam);
    Some((sel_box, lift))
}

/// Place the active selection's floating toolbar (or top-centered Tool Options Bar when no item
/// is selected and a markup/text tool is active) in screen pixels using the single core rule,
/// returning `([left, top], safe_area)` or `None` when the bar is not shown.
pub fn toolbar_position(core: &Core, bar_size: [f32; 2], window_size: [f32; 2]) -> Option<([f32; 2], [f32; 4])> {
    toolbar_position_with_top_offset(core, bar_size, window_size, 0.0)
}

/// Like [`toolbar_position`], adding `top_offset` (e.g. `theme::TITLEBAR_H` when the desktop tab
/// strip is visible) to the top clearance so the floating Selection Bar and Tool Options Bar clear
/// the lowered top-bar islands (`TITLEBAR_H + 12 ..`).
pub fn toolbar_position_with_top_offset(
    core: &Core,
    bar_size: [f32; 2],
    window_size: [f32; 2],
    top_offset: f32,
) -> Option<([f32; 2], [f32; 4])> {
    if window_size[0] <= 0. || window_size[1] <= 0. {
        return None;
    }
    let extra_top = if top_offset.is_finite() { top_offset.max(0.0) } else { 0.0 };
    let margin = theme::SPACE_14;
    let top_clear = theme::SPACE_12 + theme::CTL_H + theme::SPACE_4 * 2. + theme::BORDER_W * 2. + theme::SPACE_12 + extra_top;
    let bottom_clear = theme::SPACE_14 + theme::CTL_H + theme::SPACE_4 * 2. + theme::BORDER_W * 2. + theme::SPACE_12;
    let area = [
        margin,
        top_clear,
        (window_size[0] - margin * 2.).max(48.),
        (window_size[1] - top_clear - bottom_clear).max(40.),
    ];
    if let Some((sel_box, lift)) = selection_anchor(core) {
        let raw = pinned_place(core, sel_box, lift, bar_size, area, window_size, extra_top);
        if core.caps.canvas_first {
            return Some((raw, area));
        }
        // Web: the selection bar stays movable (grip), remembered until a double-click resets it.
        let bounds = crate::bars::bounds(window_size, extra_top);
        let at = crate::bars::place(core, crate::bars::BarKind::Selection, raw, bar_size, bounds);
        return Some((at, area));
    }
    if core.selection.is_empty() && build(core).is_some() {
        let left = ((window_size[0] - bar_size[0]) * 0.5)
            .clamp(area[0], (area[0] + area[2] - bar_size[0]).max(area[0]));
        let bounds = crate::bars::bounds(window_size, extra_top);
        let at = crate::bars::place(core, crate::bars::BarKind::ToolOptions, [left, top_clear], bar_size, bounds);
        return Some((at, area));
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
enum PinAnchor {
    /// Stable single-item origin/rotation plus explicit wrap/scale parameters that stay fixed
    /// while typing (even on a rotated text) and change on any move, rotate or explicit resize.
    Item {
        origin: [f64; 3],
        box_size: Option<[f64; 2]>,
        text_scale: f64,
    },
    /// Fallback bounds anchor when not editing a single resolved item.
    Bounds([f32; 4], f32),
}

fn pin_item_anchor(core: &Core) -> Option<(&str, PinAnchor)> {
    let [id] = core.selection.as_slice() else { return None };
    if !core.editing_text {
        return None;
    }
    let item = core.render_item_by_id(id)?;
    let (box_size, text_scale) = if matches!(item.kind, Kind::Text | Kind::Note) {
        (item.text_box, item.text_scale)
    } else {
        (Some([item.width, item.height]), 1.0)
    };
    Some((id, PinAnchor::Item { origin: [item.x, item.y, item.rotation], box_size, text_scale }))
}

/// Opaque placement key for the web toolbar, using the same item geometry and camera as desktop.
pub fn edit_bar_key(core: &Core) -> Option<String> {
    pin_item_anchor(core).map(|(id, anchor)| format!("{id:?}:{:?}:{anchor:?}", core.camera))
}

/// What the below-the-item bar position was computed for. While text is being edited only the item's
/// stable origin, rotation and explicit box/scale count, so growing text (even rotated) never changes
/// the key, while a newly measured `bar_size`, camera move, window resize or explicit resize does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarPin {
    selection: Vec<String>,
    camera: Camera,
    window: [f32; 2],
    bar_size: [f32; 2],
    top_offset: f32,
    editing: bool,
    anchor: PinAnchor,
    at: [f32; 2],
}

/// [`place`] for the selection bar, but a bar that had to go below the item stays where it was put
/// while the item's text is edited (the item grows downward and would push the bar away on every
/// keystroke). It is recomputed on a new selection, an item move/rotate/resize, a measured bar-size
/// change, zoom/pan or a window resize.
fn pinned_place(
    core: &Core,
    sel_box: [f32; 4],
    lift: f32,
    bar_size: [f32; 2],
    area: [f32; 4],
    window: [f32; 2],
    top_offset: f32,
) -> [f32; 2] {
    let editing = core.editing_text;
    let anchor = pin_item_anchor(core).map_or(PinAnchor::Bounds(sel_box, lift), |(_, anchor)| anchor);
    let mut slot = core.bar_pin.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pin) = slot.as_ref()
        && pin.selection == core.selection
        && pin.camera == core.camera
        && pin.window == window
        && pin.bar_size == bar_size
        && pin.top_offset == top_offset
        && pin.editing == editing
        && pin.anchor == anchor
    {
        return pin.at;
    }
    // Above/below keeps last frame's side inside the flip band (per selection), so a pan or zoom that
    // grazes the boundary cannot toggle the bar frame to frame.
    let previous = {
        let side = core.bar_side.lock().unwrap_or_else(|e| e.into_inner());
        side.as_ref().filter(|(sel, _)| *sel == core.selection).map(|(_, side)| *side)
    };
    let side = bar_side(
        snap(sel_box[1]),
        snap(sel_box[1]) + snap(sel_box[3]),
        snap(lift),
        bar_size[1],
        area,
        previous,
    );
    *core.bar_side.lock().unwrap_or_else(|e| e.into_inner()) = Some((core.selection.clone(), side));
    let at = place_on(sel_box, lift, bar_size, area, side, core.canvas_first());
    *slot = (editing && at[1] >= sel_box[1]).then(|| BarPin {
        selection: core.selection.clone(),
        camera: core.camera,
        window,
        bar_size,
        top_offset,
        editing,
        anchor,
        at,
    });
    at
}

/// Project an item's rotated selection-ink box into screen coordinates `[x, y, w, h]`.
/// Takes the stored item: a "keep size on screen" item is measured as drawn (see [`crate::text::on_screen`]).
/// Open paths use [`crate::markup::ink_bounds`], so the bar clears the whole highlighter stroke.
pub fn screen_box(item: &BoardNode, camera: Camera) -> [f32; 4] {
    let item = &*crate::text::on_screen(item, camera.zoom);
    let [x0, y0, x1, y1] = crate::select::world_ink_bounds(item);
    camera.rect_to_screen([x0, y0, x1 - x0, y1 - y0]).map(|v| v as f32)
}

/// Build the selection toolbar tree, or `None` when not exactly one item is selected or while dragging.
pub fn build(core: &Core) -> Option<Node> {
    if !core.caps.edit {
        let [id] = core.selection.as_slice() else { return None; };
        if !core.caps.comments || core.waiting_for_access() || core.modes().slideshow.is_some()
            || !core.board.as_ref()?.get(id).is_some_and(|item| core.modes().shows(item))
        {
            return None;
        }
        return Some(Node::with("selection", Widget::Row { gap: toolbar_gap(core) }, vec![
            icon_button("sel:comments", "comment.svg", &tr("Comments"),
                core.dialog == Some(Panel::Comments), false),
        ]));
    }
    let mut tree = build_bar(core)?;
    if !core.compact {
        // Only a movable bar carries a grip: Tool Options (nothing selected) everywhere, and the
        // selection bar on the web. Desktop bars that follow a selection have none.
        if crate::bars::selection_panel_kind(core).is_some() {
            tree.children.insert(0, crate::bars::grip(crate::bars::GRIP_ID));
        }
        return Some(tree);
    }
    if core.crop_mode {
        return Some(tree);
    }
    Some(lead_with_done(tree))
}

/// The phone style bar replaces the tool bar, so it starts with a "Done" button that clears the selection (spec
/// 2026-11-22). A text item's own Done button moves to the front instead of showing twice.
fn lead_with_done(mut tree: Node) -> Node {
    let existing = tree.children.iter().position(|n| n.id == "sel:done");
    let done = match existing {
        Some(index) => tree.children.remove(index),
        None => Node::leaf(
            "sel:done",
            Widget::ActionButton {
                label: tr("Done").into_owned(),
                icon: Some("check.svg".into()),
                shortcut: None,
                kind: ButtonKind::Gold,
                disabled: false,
            },
        ),
    };
    tree.children.insert(0, done);
    tree
}

/// Canvas-first chrome keeps floating controls for single objects with their own selection bar
/// and for active crops. Whole groups use their own bar.
fn canvas_first_bar_item(core: &Core) -> bool {
    let [id] = core.selection.as_slice() else { return false };
    let Some(item) = core.board.as_ref().and_then(|board| board.get(id)) else { return false };
    matches!(item.kind, Kind::Text | Kind::Note | Kind::Table | Kind::Swatch | Kind::Chip | Kind::Image | Kind::Frame)
        || (core.crop_mode && crate::transform::crop_capable(item))
}

fn toolbar_gap(core: &Core) -> f32 {
    if core.canvas_first() { theme::TOOLBAR_GAP } else { theme::SPACE_8 }
}

/// The group's own bar under canvas-first (the one exception to the text/note-only rule): background
/// colour, lock, zoom to group, ungroup and a More menu with the two drag-into/out-of-group checkboxes. Shown only when a whole
/// group (not one member) is selected; an image's attached ink group is not a user group.
fn group_bar(core: &Core) -> Option<Node> {
    let (root, members) = core.selected_group_members()?;
    if root.starts_with(crate::attach::PREFIX) {
        return None;
    }
    let read_only = !core.caps.edit || crate::sync::read_only(core);
    let all_locked = members.iter().all(|n| n.locked);
    let lock_tip = core.shortcut_tooltip(if all_locked { "Unlock" } else { "Lock" }, Action::ToggleLock);
    let children = vec![
        group_fill_control(core, root),
        Node::leaf("sel:divider", Widget::Divider),
        icon_button("sel:lock", if all_locked { "unlock.svg" } else { "lock.svg" }, &lock_tip, all_locked, read_only),
        icon_button("sel:group-zoom", "fit-all.svg", &core.shortcut_tooltip("Zoom to group", Action::EditText), false, false),
        icon_button("sel:ungroup", "ungroup.svg", &tr("Ungroup"), false, read_only),
        group_more_menu(core),
    ];
    Some(Node::with("selection", Widget::Row { gap: toolbar_gap(core) }, children))
}

/// The group bar's More (…) menu: the two drag options as checkbox rows (check shown when on).
fn group_more_menu(core: &Core) -> Node {
    let pop_id = "sel:group-more:popover";
    let open = core.popover.as_deref() == Some(pop_id);
    let row = |id: &str, label: &str, key: &str| {
        let on = crate::modes::setting(core, key);
        more_button(core, id, label, "check.svg", None, on, false).with_checked(on)
    };
    let rows = vec![
        row("sel:drop-into-groups", &tr("Add items dropped into a group"), "dragIntoGroups"),
        row("sel:drag-out-of-groups", &tr("Remove items dragged out of a group"), "dragOutOfGroups"),
    ];
    let trigger = icon_button("sel:group-more:trigger", "more.svg", &tr("More actions"), open, false);
    Node::with(pop_id, Widget::Popover { trigger: Box::new(trigger), open, width: None }, vec![Node::with("sel:group-more:menu", Widget::Menu, rows)])
}

fn build_bar(core: &Core) -> Option<Node> {
    // The app menu and the context menu cover the selection toolbar (19-main-menu, 18-context-menu).
    if core.menu_open() || core.context_menu_open() {
        return None;
    }
    // The Tool Options Bar stays up while drawing or creating (owner feedback 25/11: it vanished on every stroke);
    // the bar of a selected item still steps aside while that item is dragged.
    if core.working() && !core.selection.is_empty() {
        return None;
    }
    if core.selection.is_empty() {
        // On phone (`compact`), the bottom slot holds the dock until an item is selected;
        // showing a Tool Options Bar here would unmount the dock after picking a shape/draw tool.
        if core.compact || core.board.is_none() || !core.caps.edit || crate::sync::read_only(core) {
            return None;
        }
        let slot = core.active_tool_slot()?;
        return tool_options_bar(core, slot);
    }
    if core.canvas_first() && let Some(bar) = group_bar(core) { return Some(bar); }
    if core.canvas_first() && !canvas_first_bar_item(core) { return None; }
    if core.selection.len() > 1 { return Some(multi_controls(core)); }
    let [selected_id] = core.selection.as_slice() else { return None };
    let item = core.board.as_ref()?.get(selected_id)?;
    // An open side panel takes over the item's controls (17, 21, 22); text and text-bearing shapes keep their formatting bar (16).
    if core.dialog.is_some_and(|d| crate::SIDE_PANELS.contains(&d))
        && !matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse)
    {
        return None;
    }
    if core.crop_mode && crate::transform::crop_capable(item) { return Some(crop_controls(core, item)); }
    let mut children = match item.kind {
        Kind::Text | Kind::Note => text_controls(core, item),
        Kind::Image | Kind::Gif | Kind::Video | Kind::Embed => media_controls(core, item),
        Kind::Table if core.caps.tables => table_controls(core, item),
        Kind::Table => Vec::new(),
        Kind::Swatch => swatch_controls(core, item),
        Kind::Chip => chip_controls(core, item),
        Kind::Rectangle | Kind::Ellipse => shape_controls(core, item),
        Kind::Path | Kind::Connector => path_controls(core, item),
        Kind::Sticker => sticker_controls(item),
        Kind::Frame => frame_controls(core, item),
        Kind::Page => Vec::new(),
    };
    if !children.is_empty() {
        children.push(Node::leaf("sel:divider", Widget::Divider));
    }
    let comments_open = core.dialog == Some(crate::ui::Panel::Comments);
    let props_open = core.dialog == Some(crate::ui::Panel::Properties);
    let read_only = crate::sync::read_only(core);
    if can_attach_link(item.kind) {
        children.push(attach_link_control(core, item, read_only));
    }
    if (is_media(item.kind) || item.kind == Kind::Table) && core.caps.allows(Action::OpenComments) {
        children.push(icon_button("sel:comments", "comment.svg", &tr("Comments"), comments_open, false));
    }
    if core.popover.as_deref() == Some(crate::group_fill::POPOVER)
        && let Some(group) = core.fill_picker_group()
    {
        children.push(group_fill_control(core, &group));
    }
    children.push(lock_button(core, item));
    if is_media(item.kind) || is_text(item.kind) || matches!(item.kind, Kind::Table | Kind::Path | Kind::Connector) {
        children.push(icon_button("sel:properties", "sliders.svg", &tr("Properties"), props_open, false));
    }
    let more_extra = if is_media(item.kind) {
        media_more_items(core, item)
    } else if core.canvas_first() && is_text(item.kind) && matches!(item.kind, Kind::Text | Kind::Note) {
        text_more_items(core, item)
    } else {
        Vec::new()
    };
    let more_sub = if core.canvas_first() && matches!(item.kind, Kind::Text | Kind::Note) {
        text_more_submenu(core, item)
    } else {
        None
    };
    children.push(more_menu(core, item.locked, more_extra, more_sub));
    Some(Node::with("selection", Widget::Row { gap: toolbar_gap(core) }, children))
}

/// Handle keyboard input inside selection toolbar popovers (Enter to save, Escape to close).
pub fn handle_key(core: &mut Core, id: &str, chord: &keys::Chord, text: String) -> Vec<Effect> {
    if !core.caps.edit {
        return Vec::new();
    }
    if id != "sel:attach-link:url" {
        return Vec::new();
    }
    if keys::is_cancel_chord(chord) {
        core.setting_drafts.remove(LINK_DRAFT_KEY);
        core.setting_errors.remove(LINK_ERR_KEY);
        close_popover(core);
        return vec![Effect::FocusUi(None), Effect::View];
    }
    if keys::is_submit_chord(chord) {
        let [selected_id] = core.selection.as_slice() else { return Vec::new() };
        let Some(item) = core.board.as_ref().and_then(|b| b.get(selected_id)).cloned() else {
            return Vec::new();
        };
        if !can_attach_link(item.kind) || item.locked || crate::sync::read_only(core) {
            return Vec::new();
        }
        core.setting_drafts.insert(LINK_DRAFT_KEY.into(), text.clone());
        return save_attach_link(core, &item, &text);
    }
    Vec::new()
}

/// Apply a user interaction from the selection toolbar (or Tool Options Bar) to the selected item(s),
/// active tool defaults, or popover state.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if !core.caps.edit && id != "sel:comments" {
        return Vec::new();
    }
    if matches!(value, Value::Click) {
        let target = if id == "sel:swatch:sample" {
            Some("sel:color:swatch")
        } else if id.starts_with("sel:color:") || id == "sel:highlight:sample" {
            id.strip_suffix(":sample")
        } else {
            None
        };
        if let Some(target) = target {
            let locked = core.selection.iter().any(|id| core.board.as_ref()
                .and_then(|board| board.get(id)).is_none_or(|item| item.locked));
            if !locked {
                return core.pick_screen_color_for_ui(Panel::Selection, target);
            }
            return Vec::new();
        }
    }
    if id == crate::bars::GRIP_ID {
        return match crate::bars::selection_panel_kind(core) {
            Some(kind) => crate::bars::handle_grip(core, kind, value),
            None => Vec::new(),
        };
    }
    if core.selection.is_empty() {
        if id == "sel:done" && matches!(value, Value::Click) {
            close_popover(core);
            let state = core.ui_state(false, false);
            let mut effects = core.dispatch(Event::Run(Action::Tool(Tool::Select)), &state);
            push_view(&mut effects);
            return effects;
        }
        return handle_tool_options(core, id, value);
    }
    if core.compact && id == "sel:done" && matches!(value, Value::Click) && core.selection.len() > 1 {
        close_popover(core);
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(Event::Run(Action::ClearSelection), &state);
        push_view(&mut effects);
        return effects;
    }
    if id.starts_with("sel:color:group") {
        return handle_group_fill(core, id, value);
    }
    if core.selection.len() > 1 {
        let action = match id {
            "sel:more:duplicate" => Some(Action::Duplicate),
            "sel:more:front" => Some(Action::BringToFront),
            "sel:more:back" => Some(Action::SendToBack),
            "sel:more:delete" => Some(Action::Delete),
            "sel:grayscale" => Some(Action::ToggleGrayscale),
            "sel:pixel-sharp" => Some(Action::PixelArtSharp),
            "sel:flip-h" => Some(Action::FlipHorizontal),
            "sel:flip-v" => Some(Action::FlipVertical),
            "sel:rotate-left" => Some(Action::RotateLeft),
            "sel:rotate-right" => Some(Action::RotateRight),
            "sel:raw-size" => Some(Action::RawSize),
            "sel:reset-crop" => Some(Action::ResetCrop),
            "sel:reset-rotation" => Some(Action::ResetRotation),
            "sel:reset-transform" => Some(Action::ResetTransform),
            "sel:match-width" => Some(Action::MatchWidth),
            "sel:match-height" => Some(Action::MatchHeight),
            "sel:match-area" => Some(Action::MatchArea),
            _ => None,
        };
        if let Some(action) = action {
            let closed = close_popover(core);
            let mut effects = core.dispatch(Event::Run(action), &core.ui_state(false, false));
            if closed {
                push_view(&mut effects);
            }
            return effects;
        }
        if matches!(id, "sel:more:popover" | "sel:more:trigger") && matches!(value, Value::Click) {
            return toggle_popover(core, "sel:more:popover");
        }
        if id == "sel:wrap-frame" && matches!(value, Value::Click) { return crate::ops::wrap_selection(core); }
    }
    if id == "sel:group" && matches!(value, Value::Click) {
        return core.dispatch(Event::Run(Action::Group), &core.ui_state(false, false));
    }
    if id == "sel:detach-ink" && matches!(value, Value::Click) {
        return core.dispatch(Event::Run(Action::DetachInk), &core.ui_state(false, core.editing_text));
    }
    if id == "sel:ungroup" && matches!(value, Value::Click) {
        return core.dispatch(Event::Run(Action::Ungroup), &core.ui_state(false, false));
    }
    if id == "sel:group-lock" && matches!(value, Value::Click) {
        return core.dispatch(Event::Run(Action::ToggleGroupLock), &core.ui_state(false, false));
    }
    if matches!(id, "sel:arrange:popover" | "sel:arrange:trigger") && matches!(value, Value::Click) {
        return toggle_popover(core, "sel:arrange:popover");
    }
    if let Some(key) = id.strip_prefix("sel:arrange:") {
        if let Some((_, _, layout)) = SORT.iter().find(|(k, _, _)| *k == key) {
            core.popover = None;
            let mut effects = core.dispatch(Event::Run(Action::Arrange(*layout)), &core.ui_state(false, false));
            push_view(&mut effects);
            return effects;
        }
        if let Some((_, _, _)) = ARRANGE.iter().find(|(k, _, _)| *k == key) {
            core.popover = None;
            return crate::panels::properties::handle(core, &format!("properties:{key}"), value);
        }
    }
    if id == "sel:group-zoom" && matches!(value, Value::Click) {
        return core.dispatch(Event::Run(Action::EditText), &core.ui_state(false, false));
    }
    if matches!(id, "sel:group-more:popover" | "sel:group-more:trigger") && matches!(value, Value::Click) {
        return toggle_popover(core, "sel:group-more:popover");
    }
    // Checkbox rows: toggle the setting, the menu stays open.
    let option = match id {
        "sel:drop-into-groups" => Some("dragIntoGroups"),
        "sel:drag-out-of-groups" => Some("dragOutOfGroups"),
        _ => None,
    };
    if let Some(key) = option && matches!(value, Value::Click) {
        let next = !crate::modes::setting(core, key);
        let mut effects = core.dispatch(Event::Set(key.into(), crate::settings::Value::Bool(next)), &core.ui_state(false, false));
        push_view(&mut effects);
        return effects;
    }
    if core.selection.len() > 1 && id == "sel:properties" {
        return core.dispatch(Event::Run(Action::OpenProperties), &core.ui_state(false, false));
    }
    if core.selection.len() > 1 && id == "sel:lock" {
        return core.dispatch(Event::Run(Action::ToggleLock), &core.ui_state(false, false));
    }
    if core.selection.len() > 1 {
        return handle_multi_markup(core, id, value);
    }
    let [selected_id] = core.selection.as_slice() else { return Vec::new() };
    let item_id = selected_id.clone();
    let Some(item) = core.board.as_ref().and_then(|board| board.get(&item_id)).cloned() else {
        return Vec::new();
    };
    if id == "sel:adjust" || id.starts_with("sel:adjust:") {
        return handle_adjust(core, &item, "sel:adjust", id, value);
    }
    match (id, value) {
        ("sel:crop-shape", Value::Text(raw)) if core.crop_mode && is_media(item.kind) => {
            let Some(shape) = crop_shape_from_key(&raw) else { return Vec::new() };
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::CropShape(shape)), &state)
        }
        ("sel:crop:done", Value::Click) if core.crop_mode => {
            core.dispatch(Event::Run(Action::Crop), &core.ui_state(false, false))
        }
        ("sel:crop:reset", Value::Click) => core.dispatch(Event::Run(Action::ResetCrop), &core.ui_state(false, false)),
        ("sel:done", Value::Click) => {
            close_popover(core);
            let state = core.ui_state(false, false);
            let mut effects = core.dispatch(Event::Run(Action::ClearSelection), &state);
            push_view(&mut effects);
            effects
        }
        ("sel:lock", Value::Click) => {
            let mut effects = Vec::new();
            if !item.locked && close_popover(core) {
                effects.push(Effect::View);
            }
            let state = core.ui_state(false, false);
            effects.extend(core.dispatch(Event::Run(Action::ToggleLock), &state));
            effects
        }
        ("sel:more:popover" | "sel:more:trigger", Value::Click) => {
            if core.popover.as_deref().is_some_and(|p| p == "sel:more:popover" || p.starts_with("sel:more:popover:sub:")) {
                core.popover = None;
            } else {
                core.popover = Some("sel:more:popover".into());
            }
            vec![Effect::View]
        }
        (other, Value::Click) if other.starts_with("sel:more:sub:") => {
            let key = &other["sel:more:sub:".len()..];
            if !item.locked && matches!(key, "padding" | "typography") {
                core.popover = Some(format!("sel:more:popover:sub:{key}"));
                vec![Effect::View]
            } else {
                Vec::new()
            }
        }
        (other, Value::Click) if other.starts_with("sel:more:hover:") => {
            let row_id = &other["sel:more:hover:".len()..];
            if active_more_sub(core).is_some()
                && !build(core).is_some_and(|tree| tree.find("sel:more:submenu").is_some_and(|sub| sub.find(row_id).is_some()))
            {
                core.popover = Some("sel:more:popover".into());
                vec![Effect::View]
            } else {
                Vec::new()
            }
        }
        ("sel:more:duplicate", Value::Click) => run_more(core, &item, Action::Duplicate),
        ("sel:more:front", Value::Click) => run_more(core, &item, Action::BringToFront),
        ("sel:more:back", Value::Click) => run_more(core, &item, Action::SendToBack),
        ("sel:more:delete", Value::Click) => run_more(core, &item, Action::Delete),
        ("sel:play", Value::Click) if matches!(item.kind, Kind::Gif | Kind::Video) => {
            crate::media::toggle(core, &item_id)
        }
        ("sel:open-player", Value::Click) if matches!(item.kind, Kind::Gif | Kind::Video | Kind::Embed) => {
            crate::media::open(core, &item_id)
        }
        ("sel:attach-link:popover" | "sel:attach-link:trigger" | "sel:attach-link", Value::Click)
            if can_attach_link(item.kind) =>
        {
            if core.popover.as_deref() == Some(LINK_POPOVER_ID) {
                core.popover = None;
                core.setting_drafts.remove(LINK_DRAFT_KEY);
                core.setting_errors.remove(LINK_ERR_KEY);
                vec![Effect::View]
            } else {
                core.popover = Some(LINK_POPOVER_ID.into());
                core.setting_drafts.insert(LINK_DRAFT_KEY.into(), item.url.clone().unwrap_or_default());
                core.setting_errors.remove(LINK_ERR_KEY);
                if !item.locked && !crate::sync::read_only(core) {
                    vec![Effect::FocusUi(Some("sel:attach-link:url".into())), Effect::View]
                } else {
                    vec![Effect::View]
                }
            }
        }
        ("sel:attach-link:close", Value::Click) if can_attach_link(item.kind) => {
            core.setting_drafts.remove(LINK_DRAFT_KEY);
            core.setting_errors.remove(LINK_ERR_KEY);
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        ("sel:attach-link:open", Value::Click) if can_attach_link(item.kind) => {
            core.setting_drafts.remove(LINK_DRAFT_KEY);
            core.setting_errors.remove(LINK_ERR_KEY);
            let closed = close_popover(core);
            let mut effects = crate::text::open_item_link(core, &item);
            if closed {
                push_view(&mut effects);
            }
            effects
        }
        ("sel:comments", Value::Click) => {
            if !core.caps.allows(Action::OpenComments) {
                return Vec::new();
            }
            if core.dialog == Some(crate::ui::Panel::Comments) {
                core.dialog = None;
                return vec![Effect::View];
            }
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::OpenComments), &state)
        }
        ("sel:properties", Value::Click) => {
            if core.dialog == Some(crate::ui::Panel::Properties) {
                core.dialog = None;
                return vec![Effect::View];
            }
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::OpenProperties), &state)
        }
        _ if item.locked => Vec::new(),
        (other, Value::Click) if item.kind == Kind::Sticker && other.starts_with("sel:sticker:") => {
            let key = &other["sel:sticker:".len()..];
            let Some(key) = crate::sticker::existing(key) else { return Vec::new() };
            if item.sticker.as_deref() == Some(key) {
                return Vec::new();
            }
            // The Sticker tool remembers this pick, so the next reaction the dock places is the last one used.
            core.sticker = key;
            let mut next = item.clone();
            next.sticker = Some(key.to_owned());
            core.commit_board(Command::Put { items: vec![next] })
        }
        ("sel:font-size", Value::Number(delta)) => handle_font_step(core, &item, delta),
        ("sel:font-size", Value::Text(raw)) => handle_font_text(core, &item, &raw),
        ("sel:bold", Value::Click) if is_text(item.kind) => {
            let s = edit::summarize_range(&item, core.text_selection());
            apply_edit(core, item_id, Edit::Bold(!s.bold))
        }
        ("sel:italic", Value::Click) if is_text(item.kind) => {
            let s = edit::summarize_range(&item, core.text_selection());
            apply_edit(core, item_id, Edit::Italic(!s.italic))
        }
        ("sel:underline", Value::Click) if is_text(item.kind) => {
            let s = edit::summarize_range(&item, core.text_selection());
            apply_edit(core, item_id, Edit::Underline(!s.underline))
        }
        ("sel:strike" | "sel:strike-btn", Value::Click) if is_text(item.kind) => {
            let s = edit::summarize_range(&item, core.text_range.clone());
            apply_edit(core, item_id, Edit::Strike(!s.strike))
        }
        ("sel:bullets", Value::Click) if is_text(item.kind) => {
            apply_edit(core, item_id, Edit::Bullets)
        }
        ("sel:numbered", Value::Click) if is_text(item.kind) => {
            apply_edit(core, item_id, Edit::Numbered)
        }
        ("sel:checklist", Value::Click) if is_text(item.kind) => {
            apply_edit(core, item_id, Edit::Checklist)
        }
        ("sel:auto-size", Value::Click) if matches!(item.kind, Kind::Text | Kind::Note) => {
            crate::text::note_action(core, Action::ToggleNoteAutoSize)
        }
        ("sel:note-style", Value::Click) if matches!(item.kind, Kind::Text | Kind::Note) => {
            crate::text::note_action(core, Action::ToggleNoteStyle)
        }
        ("sel:copy-format", Value::Click) if is_text(item.kind) => {
            crate::text::note_action(core, Action::CopyTextFormatting)
        }
        ("sel:paste-format", Value::Click) if is_text(item.kind) => {
            crate::text::note_action(core, Action::PasteTextFormatting)
        }
        ("sel:line-height", Value::Text(raw)) if is_text(item.kind) => {
            let Some(lh) = parse_line_height(&raw) else { return Vec::new() };
            apply_edit(core, item_id, Edit::LineHeight(lh))
        }
        ("sel:para-top", Value::Text(raw)) if is_text(item.kind) => {
            let Some(px) = parse_px(&raw) else { return Vec::new() };
            apply_edit(core, item_id, Edit::ParaSpacing { top: Some(px), bottom: None })
        }
        ("sel:para-bottom", Value::Text(raw)) if is_text(item.kind) => {
            let Some(px) = parse_px(&raw) else { return Vec::new() };
            apply_edit(core, item_id, Edit::ParaSpacing { top: None, bottom: Some(px) })
        }
        ("sel:align", Value::Click) if is_text(item.kind) => {
            let s = edit::summarize_range(&item, core.text_range.clone());
            apply_edit(core, item_id, Edit::Align((s.align + 1) % 4))
        }
        ("sel:align" | "sel:typography:align", Value::Text(raw)) if is_text(item.kind) => {
            let Some(align) = parse_align(&raw) else { return Vec::new() };
            apply_edit(core, item_id, Edit::Align(align))
        }
        ("sel:typography:align:0" | "sel:typography:align:1" | "sel:typography:align:2" | "sel:typography:align:3", Value::Click)
            if is_text(item.kind) =>
        {
            let align = id.rsplit(':').next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(0);
            apply_edit(core, item_id, Edit::Align(align))
        }
        ("sel:reset-style", Value::Click) if is_text(item.kind) => {
            let mut effects = apply_edit(core, item_id, Edit::ResetStyle);
            if close_popover(core) {
                push_view(&mut effects);
            }
            effects
        }
        ("sel:highlight:popover" | "sel:highlight:trigger", Value::Click) if is_text(item.kind) => {
            toggle_popover(core, "sel:highlight:popover")
        }
        ("sel:highlight:close", Value::Click) if is_text(item.kind) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        ("sel:highlight:clear", Value::Click) if is_text(item.kind) => {
            let mut effects = handle_highlight(core, item_id, "");
            if close_popover(core) {
                push_view(&mut effects);
            }
            effects
        }
        (other, Value::Click) if is_text(item.kind) && other.starts_with("sel:highlight:swatch:") => {
            let hex = &other["sel:highlight:swatch:".len()..];
            let mut effects = handle_highlight(core, item_id, hex);
            if close_popover(core) {
                push_view(&mut effects);
            }
            effects
        }
        ("sel:highlight", Value::Text(raw)) if is_text(item.kind) => {
            handle_highlight(core, item_id, &raw)
        }
        (other, val) if is_text(item.kind) && other.starts_with("sel:highlight:") => {
            let current = edit::summarize_range(&item, core.text_range.clone()).highlight.unwrap_or_default();
            match core.color_pickers.handle_event("sel:highlight", other, &val, &current, true) {
                Some(PickerAction::Preview(hex)) => preview_edit(core, &item, Edit::Highlight(Some(hex))),
                Some(PickerAction::Commit(hex)) => apply_edit(
                    core,
                    item_id,
                    Edit::Highlight(if hex.is_empty() { None } else { Some(hex) }),
                ),
                Some(PickerAction::EndDrag) => commit_item_preview_highlight(core, &item_id),
                Some(PickerAction::InvalidHex(_)) | None => Vec::new(),
            }
        }
        ("sel:typography:popover" | "sel:typography:trigger", Value::Click) if is_text(item.kind) => {
            toggle_popover(core, "sel:typography:popover")
        }
        ("sel:note-style", Value::Text(raw)) if is_text(item.kind) => {
            apply_edit(core, item_id, Edit::NoteStyle(raw == "compact"))
        }
        ("sel:note-style:comfortable" | "sel:note-style:compact", Value::Click) if is_text(item.kind) => {
            let compact = id == "sel:note-style:compact";
            let mut effects = apply_edit(core, item_id, Edit::NoteStyle(compact));
            if close_popover(core) {
                push_view(&mut effects);
            }
            effects
        }
        ("sel:text-style:popover" | "sel:text-style:trigger", Value::Click) if is_text(item.kind) => {
            toggle_popover(core, TEXT_STYLE_POPOVER_ID)
        }
        ("sel:text-style:close", Value::Click) if is_text(item.kind) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        ("sel:font-family", Value::Text(family)) if is_text(item.kind) => {
            let Some(family) = resolve_font_family(&family) else { return Vec::new() };
            apply_edit(core, item_id, Edit::FontFamily(family))
        }
        (other, val) if other.starts_with("sel:line:") => {
            handle_line_popover(core, Some(&item), other, val)
        }
        ("sel:corner-radius", Value::Number(delta))
            if matches!(item.kind, Kind::Rectangle | Kind::Ellipse) && markup::resolved_shape(&item) == ShapeKind::RoundedRect =>
        {
            if !delta.is_finite() || delta == 0. {
                return Vec::new();
            }
            let current = item.corner_radius.unwrap_or(markup::DEFAULT_CORNER_RADIUS);
            let next = (current + delta.signum() * 4.).clamp(0., 2048.);
            if (next - current).abs() < 1e-6 {
                return Vec::new();
            }
            apply_edit(core, item_id, Edit::CornerRadius(next))
        }
        ("sel:corner-radius", Value::Text(raw))
            if matches!(item.kind, Kind::Rectangle | Kind::Ellipse) && markup::resolved_shape(&item) == ShapeKind::RoundedRect =>
        {
            let Ok(parsed) = raw.trim().trim_end_matches("px").trim().parse::<f64>() else {
                return Vec::new();
            };
            if !parsed.is_finite() {
                return Vec::new();
            }
            apply_edit(core, item_id, Edit::CornerRadius(parsed.clamp(0., 2048.)))
        }
        ("sel:shape-points", Value::Number(delta))
            if matches!(item.kind, Kind::Rectangle | Kind::Ellipse)
                && matches!(markup::resolved_shape(&item), ShapeKind::Star | ShapeKind::Polygon) =>
        {
            if !delta.is_finite() || delta == 0. {
                return Vec::new();
            }
            let default_pts = if markup::resolved_shape(&item) == ShapeKind::Polygon {
                markup::DEFAULT_POLYGON_POINTS
            } else {
                markup::DEFAULT_STAR_POINTS
            };
            let current = item.shape_points.unwrap_or(default_pts);
            let next = (i16::from(current) + if delta < 0. { -1 } else { 1 }).clamp(3, 24) as u8;
            if next == current {
                return Vec::new();
            }
            apply_edit(core, item_id, Edit::ShapePoints(next))
        }
        ("sel:shape-points", Value::Text(raw))
            if matches!(item.kind, Kind::Rectangle | Kind::Ellipse)
                && matches!(markup::resolved_shape(&item), ShapeKind::Star | ShapeKind::Polygon) =>
        {
            let Ok(parsed) = raw.trim().parse::<f64>() else { return Vec::new() };
            if !parsed.is_finite() {
                return Vec::new();
            }
            apply_edit(core, item_id, Edit::ShapePoints(parsed.round().clamp(3., 24.) as u8))
        }
        ("sel:replace", Value::Click) if is_media(item.kind) => {
            run_more(core, &item, Action::ReplaceMedia)
        }
        ("sel:alt", Value::Click) if is_media(item.kind) => {
            let closed = close_popover(core);
            let mut next = item.clone();
            next.show_label = !next.show_label;
            let mut effects = core.commit_board(Command::Put { items: vec![next] });
            if closed {
                push_view(&mut effects);
            }
            effects
        }
        ("sel:raw-size", Value::Click) if is_media(item.kind) => {
            run_more(core, &item, Action::RawSize)
        }
        ("sel:ratio", Value::Click) if is_media(item.kind) => {
            core.dispatch(Event::Run(Action::ToggleRatio), &core.ui_state(false, false))
        }
        ("sel:flip-h", Value::Click) if is_media(item.kind) => {
            run_more(core, &item, Action::FlipHorizontal)
        }
        ("sel:flip-v", Value::Click) if is_media(item.kind) => {
            run_more(core, &item, Action::FlipVertical)
        }
        ("sel:attach-link:url", Value::Text(raw)) if can_attach_link(item.kind) && !crate::sync::read_only(core) => {
            core.setting_drafts.insert(LINK_DRAFT_KEY.into(), raw);
            core.setting_errors.remove(LINK_ERR_KEY);
            vec![Effect::View]
        }
        ("sel:attach-link:save", Value::Click) if can_attach_link(item.kind) && !crate::sync::read_only(core) => {
            let raw = core
                .setting_drafts
                .get(LINK_DRAFT_KEY)
                .cloned()
                .unwrap_or_else(|| item.url.clone().unwrap_or_default());
            save_attach_link(core, &item, &raw)
        }
        ("sel:attach-link", Value::Text(raw)) if can_attach_link(item.kind) && !crate::sync::read_only(core) => {
            save_attach_link(core, &item, &raw)
        }
        ("sel:attach-link:clear", Value::Click) if can_attach_link(item.kind) && !crate::sync::read_only(core) => {
            save_attach_link(core, &item, "")
        }
        ("sel:wrap-frame", Value::Click) if is_media(item.kind) && !crate::sync::read_only(core) => {
            let closed = close_popover(core);
            let mut effects = crate::ops::wrap_selection(core);
            if closed {
                push_view(&mut effects);
            }
            effects
        }
        ("sel:annotate", Value::Click) if is_media(item.kind) && !crate::sync::read_only(core) => {
            let next_tool = if core.tool == crate::tool::Tool::Draw {
                crate::tool::Tool::Select
            } else {
                crate::tool::Tool::Draw
            };
            core.dispatch(Event::Run(Action::Tool(next_tool)), &core.ui_state(false, false))
        }
        ("sel:crop", Value::Click) if is_media(item.kind) => {
            run_more(core, &item, Action::Crop)
        }
        ("sel:grayscale", Value::Click)
            if matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video) =>
        {
            run_more(core, &item, Action::ToggleGrayscale)
        }
        ("sel:pixel-sharp", Value::Click)
            if matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video) =>
        {
            run_more(core, &item, Action::PixelArtSharp)
        }
        ("sel:rotate-left", Value::Click) if is_media(item.kind) => run_more(core, &item, Action::RotateLeft),
        ("sel:rotate-right", Value::Click) if is_media(item.kind) => run_more(core, &item, Action::RotateRight),
        ("sel:table:header-row", Value::Click) if item.kind == Kind::Table && core.caps.tables => {
            let on = item.table.as_ref().is_some_and(|table| table.header_row);
            apply_edit(core, item_id, Edit::HeaderRow(!on))
        }
        ("sel:table:header-col", Value::Click) if item.kind == Kind::Table && core.caps.tables => {
            let on = item.table.as_ref().is_some_and(|table| table.header_col);
            apply_edit(core, item_id, Edit::HeaderCol(!on))
        }
        ("sel:table:add-row", Value::Click) if item.kind == Kind::Table && core.caps.tables => {
            apply_edit(core, item_id, Edit::AddRow)
        }
        ("sel:table:del-row", Value::Click) if item.kind == Kind::Table && core.caps.tables => {
            if item.table.as_ref().is_some_and(|table| table.rows.len() >= 2) {
                apply_edit(core, item_id, Edit::RemoveRow)
            } else {
                Vec::new()
            }
        }
        ("sel:table:add-col", Value::Click) if item.kind == Kind::Table && core.caps.tables => {
            apply_edit(core, item_id, Edit::AddCol)
        }
        ("sel:table:del-col", Value::Click) if item.kind == Kind::Table && core.caps.tables => {
            if item.table.as_ref().is_some_and(|table| table.columns.len() >= 2) {
                apply_edit(core, item_id, Edit::RemoveCol)
            } else {
                Vec::new()
            }
        }
        (other, val) if item.kind == Kind::Table && core.caps.tables && other.starts_with("sel:table-style:") => {
            handle_table_style(core, &item, other, val)
        }
        ("sel:frame:fit", Value::Click) if item.kind == Kind::Frame => {
            let mut effects = crate::arrange::fit_frame_to_contents(core, &item_id);
            push_view(&mut effects);
            effects
        }
        ("sel:frame:arrange", Value::Click) if item.kind == Kind::Frame => {
            core.dispatch(Event::Run(Action::Arrange(crate::arrange::Layout::Inside)), &core.ui_state(false, false))
        }
        ("sel:frame:export", Value::Click) if item.kind == Kind::Frame => {
            core.dispatch(Event::Run(Action::ExportSelection), &core.ui_state(false, false))
        }
        ("sel:name", Value::Text(next)) if matches!(item.kind, Kind::Swatch | Kind::Frame) => {
            if next == item.name {
                Vec::new()
            } else {
                apply_edit(core, item_id, Edit::Name(next))
            }
        }
        ("sel:chip-text", Value::Text(next)) if item.kind == Kind::Chip => {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Text(item_id, next), &state)
        }
        ("sel:shape-kind:trigger", Value::Click) if core.caps.shape_switch => toggle_popover(core, SHAPE_POPOVER),
        (choice, Value::Click) if core.caps.shape_switch && matches!(item.kind, Kind::Rectangle | Kind::Ellipse)
            && choice.starts_with("sel:shape-kind:") => set_shape_kind(core, &item, &choice["sel:shape-kind:".len()..]),
        ("sel:tag-shape:trigger", Value::Click) if item.kind == Kind::Chip => {
            toggle_popover(core, TAG_SHAPE_POPOVER)
        }
        (choice, Value::Click) if item.kind == Kind::Chip && choice.starts_with("sel:tag-shape:") => {
            set_tag_shape(core, &choice["sel:tag-shape:".len()..])
        }
        (other, val) => handle_color(core, &item, other, val),
    }
}

fn text_controls(core: &Core, item: &BoardNode) -> Vec<Node> {
    let summary = edit::summarize_range(item, core.text_range.clone());
    let locked = item.locked;
    let hi_id = "sel:highlight:popover";
    let hi_open = !locked && core.popover.as_deref() == Some(hi_id);
    let hi_value = summary.highlight.as_deref().map(str::to_ascii_lowercase).unwrap_or_default();
    let highlight = Node::with(
        hi_id,
        Widget::Popover {
            trigger: Box::new(icon_button(
                "sel:highlight:trigger",
                "text-highlight.svg",
                &tr("Text highlight"),
                summary.highlight.is_some() || hi_open,
                locked,
            )),
            open: hi_open,
            width: None,
        },
        vec![color_panel(core, "sel:highlight", tr("Text highlight"), &hi_value, true)],
    );

    let all_numbered = !item.text.trim().is_empty()
        && item.text.split('\n').all(|l| l.trim().is_empty() || edit::parse_numbered_prefix(l).is_some());
    if core.canvas_first() {
        let default_font = crate::text::base_run(item).font;
        let font = item
            .text_format
            .as_ref()
            .and_then(|f| f.runs.first())
            .map_or(default_font.as_str(), |r| r.font.as_str());
        return vec![
            color_control(core, item, ColorTarget::TextColor),
            highlight,
            color_control(core, item, ColorTarget::BoxFill),
            Node::leaf("sel:text-sep-1", Widget::Divider),
            icon_button("sel:bold", "text-bold.svg", &tr("Bold"), summary.bold, locked),
            icon_button("sel:italic", "text-italic.svg", &tr("Italic"), summary.italic, locked),
            icon_button("sel:underline", "text-underline.svg", &tr("Underline"), summary.underline, locked),
            icon_button("sel:strike-btn", "text-strike.svg", &tr("Strikethrough"), summary.strike, locked),
            icon_button("sel:bullets", "text-list.svg", &tr("Bullet list"), false, locked),
            icon_button("sel:numbered", "text-list-ordered.svg", &tr("Numbered list"), all_numbered, locked),
            icon_button("sel:align", align_icon(summary.align), &align_label(summary.align), false, locked),
            Node::leaf("sel:text-sep-2", Widget::Divider),
            Node::leaf(
                "sel:font-size",
                Widget::Select {
                    label: tr("Font size").into_owned(),
                    options: font_size_options(),
                    value: format_size(summary.size),
                },
            ),
            Node::leaf(
                "sel:font-family",
                Widget::Select {
                    label: tr("Font").into_owned(),
                    options: font_family_choices(font),
                    value: font.into(),
                },
            ),
        ];
    }

    let para = edit::summarize_para(item);
    let line_height_val = if para.line_height > 0. {
        format!("{:.2}", para.line_height).trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        "1".into()
    };
    let top_val = format!("{}", para.top.round());
    let bottom_val = format!("{}", para.bottom.round());
    let all_checklist = !item.text.trim().is_empty()
        && item.text.split('\n').all(|l| l.trim().is_empty() || l.starts_with("☐ ") || l.starts_with("☑ "));
    let mut typo_children = vec![
        Node::leaf(
            "sel:typography:title",
            Widget::Text { text: tr("Typography").into_owned(), tone: Tone::Normal },
        ),
        Node::leaf(
            "sel:typography:align",
            Widget::Segmented {
                label: tr("Alignment").into_owned(),
                options: align_choices(),
                value: summary.align.min(3).to_string(),
                show_label: true,
            },
        ),
        Node::with(
            "sel:typography:spacing",
            Widget::Row { gap: 6. },
            vec![
                Node::leaf("sel:line-height", Widget::Field {
                    label: tr("Line height").into_owned(),
                    value: line_height_val,
                    placeholder: "1.0".into(),
                    max_len: 12,
                    error: String::new(),
                    disabled: locked,
                }),
                Node::leaf("sel:para-top", Widget::Field {
                    label: tr("Space before").into_owned(),
                    value: top_val,
                    placeholder: "0".into(),
                    max_len: 12,
                    error: String::new(),
                    disabled: locked,
                }),
                Node::leaf("sel:para-bottom", Widget::Field {
                    label: tr("Space after").into_owned(),
                    value: bottom_val,
                    placeholder: "0".into(),
                    max_len: 12,
                    error: String::new(),
                    disabled: locked,
                }),
            ],
        ),
        Node::with(
            "sel:typography:actions",
            Widget::Row { gap: 6. },
            vec![
                Node::leaf(
                    "sel:strike",
                    Widget::Button {
                        label: tr("Strike").into_owned(),
                        icon: Some("text-strike.svg".into()),
                        shortcut: None,
                        selected: summary.strike,
                        disabled: locked,
                        danger: false,
                        swatch: None,
                    },
                ),
                Node::leaf(
                    "sel:reset-style",
                    Widget::Button {
                        label: tr("Reset style").into_owned(),
                        icon: None,
                        shortcut: None,
                        selected: false,
                        disabled: locked,
                        danger: false,
                        swatch: None,
                    },
                ),
            ],
        ),
        Node::with(
            "sel:typography:format-copy",
            Widget::Row { gap: 6. },
            vec![
                Node::leaf(
                    "sel:copy-format",
                    Widget::Button {
                        label: tr("Copy style").into_owned(),
                        icon: None,
                        shortcut: core.shortcut_display(Action::CopyTextFormatting),
                        selected: false,
                        disabled: false,
                        danger: false,
                        swatch: None,
                    },
                ),
                Node::leaf(
                    "sel:paste-format",
                    Widget::Button {
                        label: tr("Paste style").into_owned(),
                        icon: None,
                        shortcut: core.shortcut_display(Action::PasteTextFormatting),
                        selected: false,
                        disabled: locked,
                        danger: false,
                        swatch: None,
                    },
                ),
            ],
        ),
    ];
    if matches!(item.kind, Kind::Text | Kind::Note) {
        typo_children.push(Node::with(
            "sel:typography:note-actions",
            Widget::Row { gap: 6. },
            vec![
                Node::leaf(
                    "sel:auto-size",
                    Widget::Button {
                        label: tr("Auto-size").into_owned(),
                        icon: None,
                        shortcut: core.shortcut_display(Action::ToggleNoteAutoSize),
                        selected: item.text_box.is_none(),
                        disabled: locked,
                        danger: false,
                        swatch: None,
                    },
                ),
                Node::leaf(
                    "sel:note-style",
                    Widget::Button {
                        label: tr("Compact").into_owned(),
                        icon: None,
                        shortcut: core.shortcut_display(Action::ToggleNoteStyle),
                        selected: item.compact,
                        disabled: locked,
                        danger: false,
                        swatch: None,
                    },
                ),
            ],
        ));
    }
    let typo_id = "sel:typography:popover";
    let typo_open = !locked && core.popover.as_deref() == Some(typo_id);
    let typography = Node::with(
        typo_id,
        Widget::Popover {
            trigger: Box::new(icon_button(
                "sel:typography:trigger",
                "tool-text.svg",
                &tr("Typography"),
                typo_open,
                locked,
            )),
            open: typo_open,
            width: None,
        },
        vec![Node::with(
            "sel:typography:panel",
            Widget::Stack { gap: 8. },
            typo_children,
        )],
    );

    vec![
        color_control(core, item, ColorTarget::TextColor),
        color_control(core, item, ColorTarget::BoxFill),
        Node::leaf(
            "sel:font-size",
            Widget::Stepper {
                label: tr("Font size").into_owned(),
                value: format_size(summary.size),
                can_decrease: !locked && summary.size > TEXT_FONT_MIN,
                can_increase: !locked && summary.size < TEXT_FONT_MAX,
                options: font_size_options(),
            },
        ),
        Node::leaf("sel:text-sep-1", Widget::Divider),
        icon_button("sel:bold", "text-bold.svg", &tr("Bold"), summary.bold, locked),
        icon_button("sel:italic", "text-italic.svg", &tr("Italic"), summary.italic, locked),
        icon_button("sel:underline", "text-underline.svg", &tr("Underline"), summary.underline, locked),
        icon_button("sel:strike-btn", "text-strike.svg", &tr("Strikethrough"), summary.strike, locked),
        highlight,
        icon_button("sel:bullets", "text-list.svg", &tr("Bullet list"), false, locked),
        icon_button("sel:numbered", "text-list-ordered.svg", &tr("Numbered list"), all_numbered, locked),
        icon_button("sel:checklist", "check.svg", &tr("Checklist"), all_checklist, locked),
        icon_button("sel:align", align_icon(summary.align), &align_label(summary.align), false, locked),
        typography,
    ]
}

fn media_controls(core: &Core, item: &BoardNode) -> Vec<Node> {
    let locked = item.locked;
    let mut controls = Vec::new();
    if matches!(item.kind, Kind::Gif | Kind::Video) {
        let playing = core.media.playback.get(&item.id).is_some_and(|p| p.playing);
        let active = core.active_media() == Some(item.id.as_str());
        controls.push(Node::leaf(
            "sel:play",
            Widget::Button {
                label: if playing { tr("Playing") } else { tr("Play") }.into_owned(),
                icon: Some(if playing { "pause.svg" } else { "play.svg" }.into()),
                shortcut: None,
                selected: playing,
                disabled: false,
                danger: false,
                swatch: None,
            },
        ));
        controls.push(Node::leaf(
            "sel:open-player",
            Widget::Button {
                label: tr("Open player").into_owned(),
                icon: None,
                shortcut: None,
                selected: active,
                disabled: false,
                danger: false,
                swatch: None,
            },
        ));
        controls.push(Node::leaf("sel:media-sep-1", Widget::Divider));
    }
    controls.extend([
        icon_button("sel:ratio", "aspect-ratio.svg", &tr("Keep aspect ratio"), !item.free_ratio, locked),
        icon_button(
            "sel:annotate",
            "tool-draw.svg",
            &tr("Annotate image"),
            core.tool == crate::tool::Tool::Draw,
            locked || crate::sync::read_only(core),
        ),
    ]);
    if item.kind == Kind::Image && core.caps.edit {
        controls.push(adjust_control(core, item, "sel:adjust"));
    }
    controls
}

fn media_more_items(core: &Core, item: &BoardNode) -> Vec<Node> {
    let locked = item.locked;
    let can_raw = !locked && raw_dims(core, item).is_some();
    let is_embed = matches!(item.kind, Kind::Embed);
    let crop_label = if item.kind == Kind::Video { tr("Crop video") } else { tr("Crop image") };
    // The toolbar names the file; the item's own name is its caption on the canvas.
    let name = if let Some(file) = core.source_name(item) {
        file.to_owned()
    } else if item.name.trim().is_empty() {
        match item.kind {
            Kind::Gif => "GIF".to_owned(),
            Kind::Video => tr("Video").into_owned(),
            Kind::Embed => tr("Embed").into_owned(),
            _ => tr("Image").into_owned(),
        }
    } else {
        item.name.clone()
    };
    let mut rows = vec![
        Node::leaf(
            "sel:more:name",
            Widget::Button {
                label: name,
                icon: None,
                shortcut: None,
                selected: false,
                disabled: true,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:crop",
            Widget::Button {
                label: crop_label.into_owned(),
                icon: Some("crop.svg".into()),
                shortcut: core.shortcut_display(Action::Crop),
                selected: false,
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:raw-size",
            Widget::Button {
                label: tr("Reset to raw size").into_owned(),
                icon: Some("fit-all.svg".into()),
                shortcut: core.shortcut_display(Action::RawSize).or_else(|| Some("1:1".into())),
                selected: false,
                disabled: !can_raw,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:flip-h",
            Widget::Button {
                label: tr("Flip horizontally").into_owned(),
                icon: Some("flip-horizontal.svg".into()),
                shortcut: core.shortcut_display(Action::FlipHorizontal),
                selected: item.flip_x,
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:flip-v",
            Widget::Button {
                label: tr("Flip vertically").into_owned(),
                icon: Some("flip-vertical.svg".into()),
                shortcut: core.shortcut_display(Action::FlipVertical),
                selected: item.flip_y,
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:rotate-left",
            Widget::Button {
                label: tr("Rotate 90° left").into_owned(),
                icon: Some("rotate-left.svg".into()),
                shortcut: core.shortcut_display(Action::RotateLeft),
                selected: false,
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:rotate-right",
            Widget::Button {
                label: tr("Rotate 90° right").into_owned(),
                icon: Some("rotate-right.svg".into()),
                shortcut: core.shortcut_display(Action::RotateRight),
                selected: false,
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:grayscale",
            Widget::Button {
                label: tr("Grayscale").into_owned(),
                icon: Some("grayscale.svg".into()),
                shortcut: core.shortcut_display(Action::ToggleGrayscale),
                selected: item.grayscale,
                disabled: locked || is_embed,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:pixel-sharp",
            Widget::Button {
                label: tr("Pixel-art sharp").into_owned(),
                icon: Some("pixel-sharp.svg".into()),
                shortcut: core.shortcut_display(Action::PixelArtSharp),
                selected: item.nearest,
                disabled: locked || is_embed,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:wrap-frame",
            Widget::Button {
                label: tr("Wrap in frame").into_owned(),
                icon: Some("tool-frame.svg".into()),
                shortcut: None,
                selected: false,
                disabled: locked || crate::sync::read_only(core),
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:alt",
            Widget::Button {
                label: tr(ALT_TOOLTIP).into_owned(),
                icon: Some("tool-text.svg".into()),
                shortcut: None,
                selected: item.show_label,
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ),
    ];
    if core.caps.allows(Action::ReplaceMedia) {
        rows.push(Node::leaf(
            "sel:replace",
            Widget::Button {
                label: tr("Replace media").into_owned(),
                icon: Some("replace-media.svg".into()),
                shortcut: core.shortcut_display(Action::ReplaceMedia),
                selected: false,
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ));
    }
    rows
}

// The first nine parameters in ImageAdjust::parameters, grouped as in Preview.
const ADJUST_SLIDERS: [(&str, &str, f32); 9] = [
    ("exposure", tr_key("Exposure"), -1.0),
    ("contrast", tr_key("Contrast"), -1.0),
    ("highlights", tr_key("Highlights"), -1.0),
    ("shadows", tr_key("Shadows"), -1.0),
    ("saturation", tr_key("Saturation"), -1.0),
    ("temperature", tr_key("Temperature"), -1.0),
    ("tint", tr_key("Tint"), -1.0),
    ("sepia", tr_key("Sepia"), 0.0),
    ("sharpness", tr_key("Sharpness"), -1.0),
];

fn adjust_action(id: String, label: &str, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton {
        label: label.into(), icon: None, shortcut: None, kind: ButtonKind::Surface, disabled,
    })
}

pub(super) fn adjust_control(core: &Core, item: &BoardNode, base: &str) -> Node {
    let id = |suffix: &str| format!("{base}:{suffix}");
    let popover_id = id("popover");
    let disabled = item.locked || crate::sync::read_only(core);
    let open = !disabled && core.popover_id() == Some(popover_id.as_str());
    // An icon like the bar's other tools; the name lives in its tooltip.
    let trigger = icon_button(base, "adjust-color.svg", &tr("Adjust Color"), open, disabled);
    let mut children = Vec::new();
    if open {
        let adjust = item.adjust.unwrap_or_default();
        let counts = core.adjust_luminance_counts(&item.id);
        let histogram = AdjustHistogram {
            bars: counts.as_ref().map(crate::color::normalize_luminance_bins).unwrap_or_default(),
            levels_black: adjust.levels_black,
            levels_mid: adjust.levels_black + adjust.levels_mid * (adjust.levels_white - adjust.levels_black),
            levels_white: adjust.levels_white,
            labels: [tr("Black point").into_owned(), tr("Midpoint").into_owned(), tr("White point").into_owned()],
        };
        children.extend([
            Node::leaf(id("title"), Widget::Text { text: tr("Adjust Color").into_owned(), tone: Tone::Normal }),
            Node::leaf(id("histogram"), Widget::Custom {
                kind: "adjust-histogram".into(),
                data: serde_json::to_string(&histogram).expect("serializable histogram"),
            }),
            adjust_action(id("auto"), &tr("Auto Levels"), counts.is_none()),
        ]);
        for ((field, key, min), value) in ADJUST_SLIDERS.into_iter().zip(adjust.parameters()) {
            if matches!(field, "exposure" | "saturation" | "sharpness") {
                children.push(Node::leaf(id(&format!("sep-{field}")), Widget::Divider));
            }
            let slider = Node::leaf(id(field), Widget::Slider {
                label: tr_str(key).into_owned(), value, min, max: 1.0, display: String::new(), disabled: false,
            });
            if field == "temperature" {
                children.push(Node::with(id("white-balance"), Widget::Row { gap: theme::SPACE_6 }, vec![
                    slider,
                    icon_button(&id("eyedropper"), "tool-eyedropper.svg", &tr("Sample white point"), false, item.asset.is_none()),
                ]));
            } else {
                children.push(slider);
            }
        }
        children.extend([
            Node::leaf(id("sep-reset"), Widget::Divider),
            adjust_action(id("reset"), &tr("Reset All"), adjust.is_identity()),
        ]);
        children = vec![Node::with(id("controls"), Widget::Stack { gap: theme::SPACE_5 }, children)];
    }
    Node::with(popover_id, Widget::Popover { trigger: Box::new(trigger), open, width: None }, children)
}

pub(super) fn handle_adjust(core: &mut Core, item: &BoardNode, base: &str, id: &str, value: Value) -> Vec<Effect> {
    if item.kind != Kind::Image || item.locked || !core.caps.edit || crate::sync::read_only(core) {
        return Vec::new();
    }
    let popover = format!("{base}:popover");
    if (id == base || id == popover) && matches!(value, Value::Click) {
        return toggle_popover(core, &popover);
    }
    let Some(field) = id.strip_prefix(base).and_then(|suffix| suffix.strip_prefix(':')) else { return Vec::new() };
    let field = field.strip_prefix("histogram:").unwrap_or(field);
    // A pointer release can arrive after the panel already closed (Escape, the trigger, a sheet close),
    // which would otherwise drop the drag's commit and leave `board.preview` leaked on the canvas.
    if core.popover_id() != Some(popover.as_str()) {
        let valid = ADJUST_SLIDERS.iter().any(|&(name, _, _)| name == field) || AdjustHistogram::HANDLES.contains(&field);
        return if valid && matches!(value, Value::Click) { core.commit_image_adjust() } else { Vec::new() };
    }
    let action = match (field, &value) {
        ("auto", Value::Click) => Some(Action::AutoLevels),
        ("reset", Value::Click) => Some(Action::ResetAdjust),
        ("eyedropper", Value::Click) if item.asset.is_some() => {
            close_popover(core);
            Some(Action::AdjustEyedropper)
        }
        _ => None,
    };
    if let Some(action) = action {
        return core.dispatch(Event::Run(action), &core.ui_state(false, false));
    }
    if !ADJUST_SLIDERS.iter().any(|&(name, _, _)| name == field) && !AdjustHistogram::HANDLES.contains(&field) {
        return Vec::new();
    }
    match value {
        Value::Click => core.commit_image_adjust(),
        Value::Number(next) if next.is_finite() => {
            let mut adjust = item.adjust.unwrap_or_default();
            update_adjust(&mut adjust, field, next.clamp(-1., 1.) as f32);
            core.preview_image_adjust(adjust)
        }
        _ => Vec::new(),
    }
}

pub(crate) fn is_adjust_histogram_handle(panel: Panel, id: &str, open_popover: Option<&str>) -> bool {
    let prefix = match (panel, open_popover) {
        (Panel::Selection, Some(ADJUST_POPOVER_ID)) => "sel:adjust:histogram:",
        (Panel::Properties, Some("properties:adjust:popover")) => "properties:adjust:histogram:",
        _ => return false,
    };
    id.strip_prefix(prefix).is_some_and(|handle| AdjustHistogram::HANDLES.contains(&handle))
}

fn update_adjust(adjust: &mut ImageAdjust, field: &str, value: f32) {
    match field {
        "exposure" => adjust.exposure = value,
        "contrast" => adjust.contrast = value,
        "highlights" => adjust.highlights = value,
        "shadows" => adjust.shadows = value,
        "saturation" => adjust.saturation = value,
        "temperature" => adjust.temperature = value,
        "tint" => adjust.tint = value,
        "sepia" => adjust.sepia = value,
        "sharpness" => adjust.sharpness = value,
        "levels_black" => adjust.levels_black = value.clamp(0., (adjust.levels_white - 0.01).max(0.)),
        "levels_mid" => adjust.levels_mid = (value - adjust.levels_black) / (adjust.levels_white - adjust.levels_black),
        "levels_white" => adjust.levels_white = value.clamp((adjust.levels_black + 0.01).min(1.), 1.),
        _ => unreachable!("validated adjustment control"),
    }
}

fn table_controls(core: &Core, item: &BoardNode) -> Vec<Node> {
    let locked = item.locked;
    let (hdr_row, hdr_col, rows, cols) = item
        .table
        .as_ref()
        .map_or((false, false, 0, 0), |t| (t.header_row, t.header_col, t.rows.len(), t.columns.len()));
    let hrow_tip = if hdr_row { tr("Remove header row") } else { tr("Add header row") };
    let hcol_tip = if hdr_col { tr("Remove header column") } else { tr("Add header column") };
    vec![
        table_style_control(core, item),
        color_control(core, item, ColorTarget::TableFill),
        icon_button("sel:table:header-row", "table-header-row.svg", &hrow_tip, hdr_row, locked),
        icon_button("sel:table:header-col", "table-header-col.svg", &hcol_tip, hdr_col, locked),
        Node::leaf("sel:table:divider", Widget::Divider),
        icon_button("sel:table:add-row", "table-add-row.svg", &tr("Add row below"), false, locked),
        icon_button("sel:table:del-row", "table-del-row.svg", &tr("Remove row"), false, locked || rows < 2),
        icon_button("sel:table:add-col", "table-add-col.svg", &tr("Add column right"), false, locked),
        icon_button("sel:table:del-col", "table-del-col.svg", &tr("Remove column"), false, locked || cols < 2),
        Node::leaf(
            "sel:font-size",
            Widget::Stepper {
                label: tr("Table font size").into_owned(),
                value: format_size(item.font_size.round()),
                can_decrease: !locked && item.font_size > TABLE_FONT_MIN,
                can_increase: !locked && item.font_size < TABLE_FONT_MAX,
                options: Vec::new(),
            },
        ),
    ]
}

const TABLE_STYLE_POPOVER_ID: &str = "sel:table-style:popover";

fn table_style_control(core: &Core, item: &BoardNode) -> Node {
    let locked = item.locked || crate::sync::read_only(core);
    let open = !locked && core.popover.as_deref() == Some(TABLE_STYLE_POPOVER_ID);
    let hdr_row = item.table.as_ref().is_some_and(|t| t.header_row);
    let current = crate::table_style::effective_style(item);
    let footer_row = item.table_style.as_ref().is_some_and(|s| s.footer_row);
    let trigger = icon_button(
        "sel:table-style:trigger",
        "tool-swatch.svg",
        &tr("Alternating colours"),
        open || item.table_style.is_some(),
        locked,
    );

    let head = Node::with(
        "sel:table-style:head",
        Widget::Row { gap: theme::SPACE_6 },
        vec![
            Node::leaf(
                "sel:table-style:title",
                Widget::Text { text: tr("Alternating colours").into_owned(), tone: Tone::Normal },
            ),
            icon_button("sel:table-style:close", "close.svg", &tr("Close"), false, false),
        ],
    );

    let preset_nodes: Vec<Node> = crate::table_style::PRESETS
        .iter()
        .map(|preset| {
            let selected = item
                .table_style
                .as_ref()
                .is_some_and(|st| crate::table_style::matches_preset(st, preset));
            Node::leaf(
                format!("sel:table-style:preset:{}", preset.id),
                Widget::Button {
                    label: tr_str(preset.name).into_owned(),
                    icon: None,
                    shortcut: None,
                    selected,
                    disabled: locked,
                    danger: false,
                    swatch: Some(preset.header.into()),
                },
            )
        })
        .collect();

    let mut panel_children = vec![
        head,
        Node::leaf(
            "sel:table-style:header-row",
            Widget::Toggle {
                label: tr("Header row").into_owned(),
                value: hdr_row,
                disabled: locked,
            },
        ),
        Node::leaf(
            "sel:table-style:footer-row",
            Widget::Toggle {
                label: tr("Footer row").into_owned(),
                value: footer_row,
                disabled: locked,
            },
        ),
        Node::leaf("sel:table-style:sep-1", Widget::Divider),
        Node::leaf(
            "sel:table-style:presets-lbl",
            Widget::Text { text: tr("Default styles").into_owned(), tone: Tone::Muted },
        ),
        Node::with("sel:table-style:presets", Widget::Grid { min_width: 48., max_rows: None }, preset_nodes),
    ];

    let saved = core.settings.table_styles();
    if !saved.is_empty() {
        panel_children.push(Node::leaf(
            "sel:table-style:custom-lbl",
            Widget::Text { text: tr("Custom styles").into_owned(), tone: Tone::Muted },
        ));
        let custom_rows: Vec<Node> = saved
            .iter()
            .map(|st| {
                let selected = item
                    .table_style
                    .as_ref()
                    .is_some_and(|cur| crate::table_style::matches_saved(cur, st));
                Node::with(
                    format!("sel:table-style:custom-row:{}", st.id),
                    Widget::Row { gap: theme::SPACE_4 },
                    vec![
                        Node::leaf(
                            format!("sel:table-style:custom:{}", st.id),
                            Widget::Button {
                                label: st.name.clone(),
                                icon: None,
                                shortcut: None,
                                selected,
                                disabled: locked,
                                danger: false,
                                swatch: Some(st.header.clone()),
                            },
                        ),
                        icon_button(
                            &format!("sel:table-style:delete:{}", st.id),
                            "trash.svg",
                            &tr("Delete style"),
                            false,
                            false,
                        ),
                    ],
                )
            })
            .collect();
        panel_children.push(Node::with(
            "sel:table-style:customs",
            Widget::Stack { gap: theme::SPACE_4 },
            custom_rows,
        ));
    }

    panel_children.push(Node::leaf("sel:table-style:sep-2", Widget::Divider));

    let color_field = |slot: &str, label: Cow<'static, str>, value: String| {
        Node::leaf(
            format!("sel:table-style:color:{slot}"),
            Widget::Field {
                label: label.into_owned(),
                value,
                placeholder: "#ffffff".into(),
                max_len: 7,
                error: String::new(),
                disabled: locked,
            },
        )
    };
    let mut color_fields = vec![
        color_field("header", tr("Header"), current.header.clone()),
        color_field("band1", tr("Colour 1"), current.band1.clone()),
        color_field("band2", tr("Colour 2"), current.band2.clone()),
    ];
    if footer_row {
        color_fields.push(color_field(
            "footer",
            tr("Footer"),
            current.footer.clone().unwrap_or_else(|| current.header.clone()),
        ));
    }
    color_fields.push(color_field("border", tr("Border"), current.border.clone()));
    panel_children.push(Node::with(
        "sel:table-style:colors",
        Widget::Stack { gap: theme::SPACE_6 },
        color_fields,
    ));

    let mut actions = vec![Node::leaf(
        "sel:table-style:save",
        Widget::ActionButton {
            label: tr("Save as style").into_owned(),
            icon: Some("plus.svg".into()),
            shortcut: None,
            kind: ButtonKind::Surface,
            disabled: locked,
        },
    )];
    if item.table_style.is_some() {
        actions.push(Node::leaf(
            "sel:table-style:reset",
            Widget::ActionButton {
                label: tr("Reset style").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: locked,
            },
        ));
    }
    panel_children.push(Node::with(
        "sel:table-style:actions",
        Widget::Row { gap: theme::SPACE_6 },
        actions,
    ));

    let panel = Node::with(
        "sel:table-style:panel",
        Widget::Stack { gap: theme::SPACE_8 },
        panel_children,
    );
    Node::with(
        TABLE_STYLE_POPOVER_ID,
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
        vec![panel],
    )
}

fn handle_table_style(core: &mut Core, item: &BoardNode, id: &str, value: Value) -> Vec<Effect> {
    let Some(rest) = id.strip_prefix("sel:table-style:") else { return Vec::new() };
    match (rest, value) {
        ("popover" | "trigger", Value::Click) => toggle_popover(core, TABLE_STYLE_POPOVER_ID),
        ("close", Value::Click) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        ("header-row", Value::Bool(v)) => apply_edit(core, item.id.clone(), Edit::HeaderRow(v)),
        ("header-row", Value::Click) => {
            let on = item.table.as_ref().is_some_and(|t| t.header_row);
            apply_edit(core, item.id.clone(), Edit::HeaderRow(!on))
        }
        ("footer-row", Value::Bool(v)) => apply_edit(core, item.id.clone(), Edit::FooterRow(v)),
        ("footer-row", Value::Click) => {
            let on = item.table_style.as_ref().is_some_and(|s| s.footer_row);
            apply_edit(core, item.id.clone(), Edit::FooterRow(!on))
        }
        ("reset", Value::Click) => {
            let mut effects = apply_edit(core, item.id.clone(), Edit::TableStyle(None));
            push_view(&mut effects);
            effects
        }
        ("save", Value::Click) => {
            let current = crate::table_style::effective_style(item);
            let existing = core.settings.table_styles();
            let mut idx = existing.len() + 1;
            let id_str = loop {
                let candidate = format!("custom-{idx}");
                if !existing.iter().any(|s| s.id == candidate) {
                    break candidate;
                }
                idx += 1;
            };
            let name = trf("Custom style {n}", &[("n", &idx.to_string())]);
            let saved = crate::table_style::SavedTableStyle {
                id: id_str,
                name,
                header: current.header,
                band1: current.band1,
                band2: current.band2,
                footer: current.footer,
                border: current.border,
            };
            core.save_table_style(saved)
        }
        (sub, Value::Click) if sub.starts_with("preset:") => {
            let slug = &sub["preset:".len()..];
            let Some(preset) = crate::table_style::preset_by_id(slug) else { return Vec::new() };
            let footer_on = item.table_style.as_ref().is_some_and(|s| s.footer_row);
            let mut effects = apply_edit(core, item.id.clone(), Edit::TableStyle(Some(preset.to_table_style(footer_on))));
            push_view(&mut effects);
            effects
        }
        (sub, Value::Click) if sub.starts_with("custom:") => {
            let custom_id = &sub["custom:".len()..];
            let Some(saved) = core.settings.table_styles().iter().find(|s| s.id == custom_id).cloned() else {
                return Vec::new();
            };
            let footer_on = item.table_style.as_ref().is_some_and(|s| s.footer_row);
            let mut effects = apply_edit(core, item.id.clone(), Edit::TableStyle(Some(saved.to_table_style(footer_on))));
            push_view(&mut effects);
            effects
        }
        (sub, Value::Click) if sub.starts_with("delete:") => {
            let custom_id = &sub["delete:".len()..];
            core.delete_table_style(custom_id)
        }
        (sub, Value::Text(raw)) if sub.starts_with("color:") => {
            let slot = &sub["color:".len()..];
            let Some(hex) = crate::table_style::normalize_hex(&raw) else { return Vec::new() };
            let mut next = crate::table_style::effective_style(item);
            match slot {
                "header" => next.header = hex,
                "band1" => next.band1 = hex,
                "band2" => next.band2 = hex,
                "footer" => next.footer = Some(hex),
                "border" => next.border = hex,
                _ => return Vec::new(),
            }
            let mut effects = apply_edit(core, item.id.clone(), Edit::TableStyle(Some(next)));
            push_view(&mut effects);
            effects
        }
        _ => Vec::new(),
    }
}

fn swatch_controls(core: &Core, item: &BoardNode) -> Vec<Node> {
    vec![
        color_control(core, item, ColorTarget::SwatchFill),
        icon_button("sel:swatch:sample", "tool-eyedropper.svg", &tr("Pick colour"), false, item.locked),
        Node::leaf(
            "sel:name",
            Widget::Field {
                label: String::new(),
                value: item.name.clone(),
                placeholder: tr("Label").into_owned(),
                max_len: FIELD_MAX_LEN,
                error: String::new(),
                disabled: item.locked,
            },
        ),
    ]
}

/// A frame's bar: name, colour | fit to contents, arrange inside, export.
fn frame_controls(core: &Core, item: &BoardNode) -> Vec<Node> {
    let read_only = crate::sync::read_only(core);
    let off = item.locked || read_only;
    vec![
        Node::leaf(
            "sel:name",
            Widget::Field {
                label: String::new(),
                value: item.name.clone(),
                placeholder: tr("Frame").into_owned(),
                max_len: FIELD_MAX_LEN,
                error: String::new(),
                disabled: off,
            },
        ),
        color_control(core, item, ColorTarget::ShapeFill),
        Node::leaf("sel:frame:divider", Widget::Divider),
        icon_button("sel:frame:fit", "fit-all.svg", &tr("Fit to contents"), false, off),
        icon_button("sel:frame:arrange", "arrange-grid.svg", &core.shortcut_tooltip("Arrange inside", Action::Arrange(crate::arrange::Layout::Inside)), false, off),
        icon_button("sel:frame:export", "download.svg", &tr("Export"), false, false),
    ]
}

fn sticker_controls(item: &BoardNode) -> Vec<Node> {
    let current = item.sticker.as_deref().unwrap_or(crate::sticker::DEFAULT);
    crate::sticker::STICKERS
        .iter()
        .map(|&(key, name, _)| {
            Node::leaf(
                format!("sel:sticker:{key}"),
                Widget::IconButton {
                    // Shells draw the sticker's own artwork from this icon name (no generic tool glyph).
                    icon: crate::sticker::icon(key),
                    tooltip: tr_str(name).into_owned(),
                    selected: current == key,
                    disabled: item.locked,
                },
            )
        })
        .collect()
}

const TAG_SHAPES: [(TagShape, &str, &str, &str); 5] = [
    (TagShape::Pill, "pill", tr_key("Pill"), "tag-pill.svg"),
    (TagShape::Label, "label", tr_key("Label"), "tag-label.svg"),
    (TagShape::Flag, "flag", tr_key("Flag"), "tag-flag.svg"),
    (TagShape::Dot, "dot", tr_key("Dot"), "tag-dot.svg"),
    (TagShape::Outline, "outline", tr_key("Outline"), "tag-outline.svg"),
];

pub(super) fn tag_shape_rows(prefix: &str, item: &BoardNode, disabled: bool) -> Vec<Node> {
    TAG_SHAPES.into_iter().map(|(shape, key, label, icon)| Node::leaf(
        format!("{prefix}{key}"),
        Widget::Button {
            label: tr_str(label).into_owned(), icon: Some(icon.into()), shortcut: None,
            selected: item.tag_shape == shape, disabled, danger: false, swatch: None,
        },
    )).collect()
}

pub(super) fn set_tag_shape(core: &mut Core, key: &str) -> Vec<Effect> {
    let [id] = core.selection.as_slice() else { return Vec::new() };
    let Some(item) = core.board.as_ref().and_then(|board| board.get(id)) else { return Vec::new() };
    if item.kind != Kind::Chip || item.locked || crate::sync::read_only(core) { return Vec::new(); }
    let Some((shape, ..)) = TAG_SHAPES.iter().find(|(_, name, ..)| *name == key) else { return Vec::new() };
    let mut effects = if item.tag_shape == *shape { Vec::new() } else {
        let width = crate::text::fitted_tag_width(item, *shape, &item.text);
        core.commit_board(Command::Patch {
            ids: vec![id.clone()],
            fields: [
                ("tagShape".into(), serde_json::Value::from(key)),
                ("width".into(), serde_json::Value::from(width)),
            ].into_iter().collect(),
        })
    };
    if close_popover(core) { push_view(&mut effects); }
    effects
}

fn chip_controls(core: &Core, item: &BoardNode) -> Vec<Node> {
    let open = !item.locked && core.popover.as_deref() == Some(TAG_SHAPE_POPOVER);
    let icon = TAG_SHAPES.iter().find(|(shape, ..)| *shape == item.tag_shape).unwrap_or(&TAG_SHAPES[0]).3;
    let trigger = icon_button("sel:tag-shape:trigger", icon, &tr("Shape"), open, item.locked);
    let menu = Node::with("sel:tag-shape:menu", Widget::Menu, tag_shape_rows("sel:tag-shape:", item, item.locked));
    vec![
        Node::leaf(
            "sel:chip-text",
            Widget::Field {
                label: String::new(),
                value: item.text.clone(),
                placeholder: tr("#tag").into_owned(),
                max_len: FIELD_MAX_LEN,
                error: String::new(),
                disabled: item.locked,
            },
        ),
        Node::with(TAG_SHAPE_POPOVER, Widget::Popover { trigger: Box::new(trigger), open, width: None }, vec![menu]),
        color_picker_node(core, "tag", tr("Colour"), tr("Colour"), &item.fill, false, item.locked, SwatchStyle::Fill, false),
    ]
}

/// Canonical values for the Draw-mode pills (also the `Segmented` values the shells report).
fn draw_mode_key(mode: DrawMode) -> &'static str {
    match mode {
        DrawMode::Pen => "pen",
        DrawMode::Sketch => "sketch",
        DrawMode::Highlighter => "highlighter",
        DrawMode::Eraser => "eraser",
    }
}

fn draw_mode_from_key(raw: &str) -> Option<DrawMode> {
    match raw {
        "pen" => Some(DrawMode::Pen),
        "sketch" => Some(DrawMode::Sketch),
        "highlighter" => Some(DrawMode::Highlighter),
        "eraser" => Some(DrawMode::Eraser),
        _ => None,
    }
}

fn draw_mode_label(mode: DrawMode) -> Cow<'static, str> {
    match mode {
        DrawMode::Pen => tr("Pen"),
        DrawMode::Sketch => tr("Sketch"),
        DrawMode::Highlighter => tr("Highlighter"),
        DrawMode::Eraser => tr("Eraser"),
    }
}

fn draw_mode_icon(mode: DrawMode) -> &'static str {
    match mode {
        DrawMode::Pen => "draw-pen.svg",
        DrawMode::Sketch => "draw-sketch.svg",
        DrawMode::Highlighter => "draw-highlighter.svg",
        DrawMode::Eraser => "draw-eraser.svg",
    }
}

fn pen_preset_label(preset: PenPreset) -> Cow<'static, str> {
    match preset {
        PenPreset::FineLiner => tr("Fine liner"),
        PenPreset::Brush => tr("Brush"),
        PenPreset::Marker => tr("Marker"),
    }
}

fn pen_preset_icon(preset: PenPreset) -> &'static str {
    match preset {
        PenPreset::FineLiner => "pen-fine.svg",
        PenPreset::Brush => "pen-brush.svg",
        PenPreset::Marker => "pen-marker.svg",
    }
}

const PEN_BRUSH_POPOVER_ID: &str = "sel:pen-brush:popover";

/// Pen brush (Fine liner, Brush, Marker): one icon button showing the current brush that opens a short list.
/// Always present, disabled outside Pen mode, so the bar keeps its size.
fn pen_brush_control(core: &Core, active: PenPreset, enabled: bool) -> Node {
    let open = enabled && core.popover.as_deref() == Some(PEN_BRUSH_POPOVER_ID);
    let trigger = icon_button(
        "sel:pen-brush:trigger",
        pen_preset_icon(active),
        &format!("{}: {}", tr("Pen style"), pen_preset_label(active)),
        open,
        !enabled,
    );
    let rows = [PenPreset::FineLiner, PenPreset::Brush, PenPreset::Marker]
        .into_iter()
        .map(|preset| {
            Node::leaf(
                format!("sel:pen-style:{}", preset.key()),
                Widget::Button {
                    label: pen_preset_label(preset).into_owned(),
                    icon: Some(pen_preset_icon(preset).into()),
                    shortcut: None,
                    selected: preset == active,
                    disabled: !enabled,
                    danger: false,
                    swatch: None,
                },
            )
        })
        .collect();
    let list = Node::with("sel:pen-style", Widget::Stack { gap: theme::SPACE_2 }, rows);
    Node::with(
        PEN_BRUSH_POPOVER_ID,
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
        vec![list],
    )
}

/// "Attach to image" switch; shows the saved setting, disabled in Eraser mode.
fn attach_ink_control(on: bool, enabled: bool) -> Node {
    icon_button(
        "sel:attach-ink",
        "attach-image.svg",
        &format!("{}: {}", tr("Attach to image"), tr("Strokes drawn on an image move with it")),
        on,
        !enabled,
    )
}

/// Four Preview-style pills shown while Draw is active: Pen, Sketch, Highlighter and Eraser.
fn draw_mode_pills(mode: DrawMode) -> Node {
    let options = [DrawMode::Pen, DrawMode::Sketch, DrawMode::Highlighter, DrawMode::Eraser]
        .into_iter()
        .map(|choice| Choice {
            value: draw_mode_key(choice).into(),
            label: draw_mode_label(choice).into_owned(),
            icon: Some(draw_mode_icon(choice).into()),
        })
        .collect();
    Node::leaf(
        "sel:draw-mode",
        Widget::Segmented {
            label: tr("Draw mode").into_owned(),
            options,
            value: draw_mode_key(mode).into(),
            show_label: false,
        },
    )
}

/// Canonical values for the crop-shape pills.
fn crop_shape_key(shape: CropShape) -> &'static str {
    match shape {
        CropShape::Rect => "rect",
        CropShape::Ellipse => "ellipse",
        CropShape::Lasso => "lasso",
    }
}

fn crop_shape_from_key(raw: &str) -> Option<CropShape> {
    match raw {
        "rect" => Some(CropShape::Rect),
        "ellipse" => Some(CropShape::Ellipse),
        "lasso" => Some(CropShape::Lasso),
        _ => None,
    }
}

fn crop_shape_label(shape: CropShape) -> Cow<'static, str> {
    match shape {
        CropShape::Rect => tr("Rectangle"),
        CropShape::Ellipse => tr("Ellipse"),
        CropShape::Lasso => tr("Lasso"),
    }
}

fn crop_shape_icon(shape: CropShape) -> &'static str {
    match shape {
        CropShape::Rect => "crop-rect.svg",
        CropShape::Ellipse => "crop-ellipse.svg",
        CropShape::Lasso => "crop-lasso.svg",
    }
}

/// Rect / Ellipse / Lasso crop-shape pills shown while the selected image is in crop mode.
fn crop_shape_pills(shape: CropShape) -> Node {
    let options = [CropShape::Rect, CropShape::Ellipse, CropShape::Lasso]
        .into_iter()
        .map(|choice| Choice {
            value: crop_shape_key(choice).into(),
            label: crop_shape_label(choice).into_owned(),
            icon: Some(crop_shape_icon(choice).into()),
        })
        .collect();
    Node::leaf(
        "sel:crop-shape",
        Widget::Segmented {
            label: tr("Crop shape").into_owned(),
            options,
            value: crop_shape_key(shape).into(),
            show_label: true,
        },
    )
}

fn tool_options_bar(core: &Core, slot: &str) -> Option<Node> {
    let defaults = core.defaults_for_slot(slot);
    let stroke_color = defaults.stroke_color.as_deref().unwrap_or("#2458d3");
    let children = match (core.tool, core.shape_tool) {
        (Tool::Rectangle | Tool::Ellipse, st) if !st.is_line() => {
            let mut row = vec![
                line_popover_control(
                    core,
                    defaults.stroke_width,
                    defaults.stroke_style,
                    None,
                    stroke_color,
                    defaults.shadow,
                    false,
                    1.0,
                ),
                color_control_raw(core, ColorTarget::StrokeColor, stroke_color, false, false),
                color_control_raw(
                    core,
                    ColorTarget::ShapeFill,
                    defaults.fill_color.as_deref().unwrap_or("transparent"),
                    false,
                    false,
                ),
                Node::leaf("sel:tool-divider-style", Widget::Divider),
                text_style_popover_defaults(core, &defaults, true, false),
            ];
            if st == ShapeTool::RoundedRect {
                row.push(corner_radius_stepper(defaults.corner_radius, false));
            } else if matches!(st, ShapeTool::Star | ShapeTool::Polygon) {
                row.push(shape_points_stepper(defaults.shape_points, false));
            }
            row
        }
        (Tool::Draw, _) => {
            let mode = core.draw_mode();
            let erasing = mode == DrawMode::Eraser;
            let pen_defaults = core.defaults_for_slot(DrawMode::Pen.slot());
            let pen_preset = pen_defaults.pen_preset;
            vec![
            draw_mode_pills(mode),
            pen_brush_control(core, pen_preset, mode == DrawMode::Pen),
            Node::leaf("sel:tool-divider-mode", Widget::Divider),
            line_popover_control(
                core,
                defaults.stroke_width,
                defaults.stroke_style,
                Some((defaults.start_head, defaults.end_head)),
                stroke_color,
                defaults.shadow,
                erasing,
                1.0,
            ),
            Node::leaf("sel:tool-divider-line", Widget::Divider),
            color_control_raw(core, ColorTarget::StrokeColor, stroke_color, false, erasing),
            Node::leaf("sel:tool-divider-attach", Widget::Divider),
            attach_ink_control(core.attach_to_image(), !erasing),
        ]
        }
        (Tool::Rectangle | Tool::Ellipse, _) | (Tool::Connector, _) => vec![
            line_popover_control(
                core,
                defaults.stroke_width,
                defaults.stroke_style,
                Some((defaults.start_head, defaults.end_head)),
                stroke_color,
                defaults.shadow,
                false,
                1.0,
            ),
            color_control_raw(core, ColorTarget::StrokeColor, stroke_color, false, false),
        ],
        (Tool::Text, _) => vec![
            color_control_raw(
                core,
                ColorTarget::TextColor,
                defaults.text_color.as_deref().unwrap_or("#f2ede4"),
                false,
                false,
            ),
            color_control_raw(
                core,
                ColorTarget::BoxFill,
                defaults.fill_color.as_deref().unwrap_or("transparent"),
                false,
                false,
            ),
            Node::leaf("sel:tool-divider-style", Widget::Divider),
            text_style_popover_defaults(core, &defaults, false, false),
        ],
        _ => return None,
    };
    Some(Node::with("selection", Widget::Row { gap: toolbar_gap(core) }, children))
}

fn shape_controls(core: &Core, item: &BoardNode) -> Vec<Node> {
    let stroke_color = edit::color_for_target(item, ColorTarget::StrokeColor);
    let mut row = vec![
        line_popover_control(
            core,
            item.stroke_width,
            item.stroke_style,
            None,
            &stroke_color,
            item.shadow,
            item.locked,
            spawn_scale(core.camera.zoom),
        ),
        color_control(core, item, ColorTarget::StrokeColor),
        color_control(core, item, ColorTarget::ShapeFill),
        Node::leaf("sel:tool-divider-style", Widget::Divider),
        text_style_popover_item(core, item),
    ];
    if core.caps.shape_switch {
        row.insert(0, shape_kind_control(core, item));
    }
    if matches!(item.kind, Kind::Rectangle | Kind::Ellipse) {
        match markup::resolved_shape(item) {
            ShapeKind::RoundedRect => {
                row.push(corner_radius_stepper(
                    item.corner_radius.unwrap_or(markup::DEFAULT_CORNER_RADIUS),
                    item.locked,
                ));
            }
            ShapeKind::Star => {
                row.push(shape_points_stepper(
                    item.shape_points.unwrap_or(markup::DEFAULT_STAR_POINTS).clamp(3, 24),
                    item.locked,
                ));
            }
            ShapeKind::Polygon => {
                row.push(shape_points_stepper(
                    item.shape_points.unwrap_or(markup::DEFAULT_POLYGON_POINTS).clamp(3, 24),
                    item.locked,
                ));
            }
            _ => {}
        }
    }
    row
}

fn path_controls(core: &Core, item: &BoardNode) -> Vec<Node> {
    let heads = item.has_heads().then(|| {
        let [s, e] = item.heads();
        (s, e)
    });
    let mut row = vec![
        line_popover_control(
            core,
            item.stroke_width,
            item.stroke_style,
            heads,
            &edit::color_for_target(item, ColorTarget::StrokeColor),
            item.shadow,
            item.locked,
            spawn_scale(core.camera.zoom),
        ),
        color_control(core, item, ColorTarget::StrokeColor),
    ];
    if detach_offered(core) {
        let read_only = !core.caps.edit || crate::sync::read_only(core);
        row.push(detach_ink_button(read_only || item.locked || core.editing_text));
    }
    row
}

/// Whether "Detach from image" would change something for the current selection.
fn detach_offered(core: &Core) -> bool {
    core.board.as_ref().is_some_and(|board| crate::attach::can_detach(board, &core.selection))
}

fn detach_ink_button(disabled: bool) -> Node {
    icon_button("sel:detach-ink", "attach-image.svg", &tr("Detach from image"), false, disabled)
}

pub(crate) fn stroke_style_key(style: StrokeStyle) -> &'static str {
    match style {
        StrokeStyle::Solid => "solid",
        StrokeStyle::Dashed => "dashed",
        StrokeStyle::Dotted => "dotted",
        StrokeStyle::Sketchy => "sketchy",
    }
}

pub(crate) fn stroke_style_from_key(raw: &str) -> Option<StrokeStyle> {
    match raw {
        "solid" => Some(StrokeStyle::Solid),
        "dashed" => Some(StrokeStyle::Dashed),
        "dotted" => Some(StrokeStyle::Dotted),
        "sketchy" => Some(StrokeStyle::Sketchy),
        _ => None,
    }
}

/// Thickness used by stroke-style previews (thick enough to read the pattern at 1x).
const LINE_PREVIEW_STYLE_W: f32 = 3.0;
/// Thickness used by arrow-end previews.
const LINE_PREVIEW_HEADS_W: f32 = 2.0;

/// Format a stroke width for the trigger and the width rows (`4 pt`, `0.5 pt`).
fn stroke_width_text(width: f64) -> String {
    let width = width.clamp(0., 256.);
    let shown = if (width - width.round()).abs() < 0.05 {
        format!("{:.0}", width)
    } else {
        format!("{width:.1}")
    };
    trf("{width} pt", &[("width", &shown)])
}

/// Arrow glyph shown after the width when the line has arrow ends.
fn arrow_glyph(heads: Option<(LineEnd, LineEnd)>) -> &'static str {
    let Some((start, end)) = heads else { return "" };
    match (matches!(start, LineEnd::Arrow), matches!(end, LineEnd::Arrow)) {
        (true, true) => "↔",
        (true, false) => "←",
        (false, true) => "→",
        // A no-break space keeps the trigger's arrow slot so the bar never resizes when arrows toggle.
        (false, false) => "\u{a0}",
    }
}

/// Expand one horizontal line into the same stroke geometry the canvas draws.
fn stroke_preview_geometry(
    id: &str,
    width: f32,
    style: StrokeStyle,
    heads: Option<(LineEnd, LineEnd)>,
    length: f32,
    height: f32,
) -> (Vec<Vec<[f32; 2]>>, Vec<[f32; 3]>) {
    let y = height * 0.5;
    let (x0, x1) = (theme::LINE_PREVIEW_INSET, (length - theme::LINE_PREVIEW_INSET).max(theme::LINE_PREVIEW_INSET + 1.));
    let mut paths = markup::expand_stroke_style(&[vec![[x0, y], [x1, y]]], style, width, id, false);
    let mut dots = Vec::new();
    if let Some((start, end)) = heads {
        for head in [
            crate::heads::shape(start, [x1 as f64, y as f64], [x0 as f64, y as f64], f64::from(width)),
            crate::heads::shape(end, [x0 as f64, y as f64], [x1 as f64, y as f64], f64::from(width)),
        ]
        .into_iter()
        .flatten()
        {
            match head {
                crate::heads::HeadShape::Open(p) => {
                    paths.push(p.iter().map(|q| [q[0] as f32, q[1] as f32]).collect());
                }
                crate::heads::HeadShape::Bar(p) => {
                    paths.push(p.iter().map(|q| [q[0] as f32, q[1] as f32]).collect());
                }
                crate::heads::HeadShape::Dot(c, r) => {
                    dots.push([c[0] as f32, c[1] as f32, r as f32]);
                }
            }
        }
    }
    (paths, dots)
}

/// One 32 px line-menu row: preview in the current stroke colour, name/value, fixed check column.
#[allow(clippy::too_many_arguments)]
fn line_preview_row(
    id: &str,
    label: &str,
    text: &str,
    value: &str,
    width: f32,
    style: StrokeStyle,
    heads: Option<(LineEnd, LineEnd)>,
    color: &str,
    selected: bool,
    locked: bool,
    height: f32,
) -> Node {
    let drawn_width = width.clamp(1., theme::LINE_PREVIEW_MAX_W);
    let (paths, dots) =
        stroke_preview_geometry(id, drawn_width, style, heads, theme::LINE_PREVIEW_LEN, height);
    Node::leaf(
        id,
        Widget::StrokeRow {
            label: label.into(),
            text: text.into(),
            value: value.into(),
            width: drawn_width,
            length: theme::LINE_PREVIEW_LEN,
            paths,
            dots,
            height,
            color: color.into(),
            selected,
            disabled: locked,
        },
    )
}

/// The trigger shows the current stroke instead of a generic menu icon.
fn line_trigger_node(
    stroke_width: f64,
    stroke_style: StrokeStyle,
    heads: Option<(LineEnd, LineEnd)>,
    color: &str,
    open: bool,
    locked: bool,
    height: f32,
) -> Node {
    let drawn_width = (stroke_width as f32).clamp(1., theme::LINE_PREVIEW_MAX_W);
    let (paths, dots) = stroke_preview_geometry(
        "sel:line:trigger",
        drawn_width,
        stroke_style,
        None,
        theme::LINE_TRIGGER_LEN,
        height,
    );
    Node::leaf(
        "sel:line:trigger",
        Widget::StrokeButton {
            label: tr("Line style").into_owned(),
            text: stroke_width_text(stroke_width),
            width: drawn_width,
            length: theme::LINE_TRIGGER_LEN,
            paths,
            dots,
            height,
            color: color.into(),
            arrow: arrow_glyph(heads).into(),
            selected: open,
            disabled: locked,
        },
    )
}

/// Stored stroke width → the width the line menu shows and checks, in on-screen points.
///
/// Strokes and shapes are spawned at `pt * crate::tool::spawn_scale(zoom)` item units, so a 22 pt
/// highlighter drawn far out is stored as hundreds of units. `pt_scale` is 1 for the next-draw
/// tool defaults (already remembered in points) and `spawn_scale(zoom)` for a selected item.
fn stroke_width_pt(stroke_width: f64, pt_scale: f64) -> f64 {
    if pt_scale.is_finite() && pt_scale > 0. {
        stroke_width / pt_scale
    } else {
        stroke_width
    }
}

/// Height of a toolbar control / line-popover row: compact on desktop, 32 px on the web.
fn toolbar_ctl_h(core: &Core) -> f32 {
    if core.caps.canvas_first { theme::TOOLBAR_CTL_H } else { theme::WEB_TOOLBAR_CTL_H }
}

fn line_popover_control(
    core: &Core,
    stroke_width: f64,
    stroke_style: StrokeStyle,
    heads: Option<(LineEnd, LineEnd)>,
    stroke_color: &str,
    shadow: bool,
    locked: bool,
    pt_scale: f64,
) -> Node {
    let open = !locked && core.popover.as_deref() == Some(LINE_POPOVER_ID);
    let shown_width = stroke_width_pt(stroke_width, pt_scale);
    let ctl_h = toolbar_ctl_h(core);
    let row_h = theme::LINE_ROW_H;
    let trigger = line_trigger_node(shown_width, stroke_style, heads, stroke_color, open, locked, ctl_h);

    // Preview-style menu: one full-width row per width, drawn at that width's real thickness (capped 12 px).
    let nearest_width = LINE_WIDTH_PRESETS
        .into_iter()
        .min_by(|a, b| (shown_width - a).abs().total_cmp(&(shown_width - b).abs()))
        .expect("line width presets");
    let width_rows: Vec<Node> = LINE_WIDTH_PRESETS
        .into_iter()
        .map(|w| {
            let text = stroke_width_text(w);
            line_preview_row(
                &format!("sel:line:width:{}", w as u32),
                &text,
                &text,
                "",
                w as f32,
                StrokeStyle::Solid,
                None,
                stroke_color,
                nearest_width == w,
                locked,
                row_h,
            )
        })
        .collect();

    let style_rows: Vec<Node> = [
        (StrokeStyle::Solid, tr("Solid"), "sel:line:style:solid"),
        (StrokeStyle::Dashed, tr("Dashed"), "sel:line:style:dashed"),
        (StrokeStyle::Dotted, tr("Dotted"), "sel:line:style:dotted"),
        (StrokeStyle::Sketchy, tr("Sketchy"), "sel:line:style:sketchy"),
    ]
    .into_iter()
    .map(|(style, label, id)| {
        line_preview_row(
            id,
            &label,
            &label,
            "",
            LINE_PREVIEW_STYLE_W,
            style,
            None,
            stroke_color,
            stroke_style == style,
            locked,
            row_h,
        )
    })
    .collect();

    let mut panel_children = vec![
        Node::with(
            "sel:line:width-group",
            Widget::Group { title: tr("Width").into_owned() },
            vec![Node::with("sel:line:widths", Widget::Stack { gap: theme::SPACE_2 }, width_rows)],
        ),
        Node::with(
            "sel:line:style-group",
            Widget::Group { title: tr("Style").into_owned() },
            vec![Node::with("sel:line:styles", Widget::Stack { gap: theme::SPACE_2 }, style_rows)],
        ),
    ];

    if let Some((start, end)) = heads {
        let active_preset = ArrowPreset::from_heads(start, end);
        let head_rows: Vec<Node> = [
            (ArrowPreset::None, tr("No arrows"), tr("None")),
            (ArrowPreset::Start, tr("Start arrow"), tr("Start")),
            (ArrowPreset::End, tr("End arrow"), tr("End")),
            (ArrowPreset::Both, tr("Both arrows"), tr("Both")),
        ]
        .into_iter()
        .map(|(preset, label, text)| {
            let (start, end) = preset.heads();
            line_preview_row(
                &format!("sel:line:heads:{}", preset.key()),
                &label,
                &text,
                "",
                LINE_PREVIEW_HEADS_W,
                StrokeStyle::Solid,
                Some((start, end)),
                stroke_color,
                active_preset == Some(preset),
                locked,
                row_h,
            )
        })
        .collect();
        panel_children.push(Node::with(
            "sel:line:heads-group",
            Widget::Group { title: tr("Arrows").into_owned() },
            vec![Node::with("sel:line:heads", Widget::Stack { gap: theme::SPACE_2 }, head_rows)],
        ));
    }

    panel_children.push(Node::leaf("sel:line:sep-shadow", Widget::Divider));
    panel_children.push(Node::leaf(
        "sel:line:shadow",
        Widget::Toggle {
            label: tr("Shadow").into_owned(),
            value: shadow,
            disabled: locked,
        },
    ));

    let panel = Node::with("sel:line:panel", Widget::Stack { gap: theme::SPACE_4 }, panel_children);
    Node::with(LINE_POPOVER_ID, Widget::Popover { trigger: Box::new(trigger), open, width: None }, vec![panel])
}

/// Font dropdown rows: the bundled families, then every installed family by name (desktop; the
/// list arrives once the background scan finishes), plus `current` when it is neither (the board
/// keeps a family another machine had).
pub fn font_family_choices(current: &str) -> Vec<Choice> {
    let bundled = ["Plus Jakarta Sans", "Open Sans", "IBM Plex Mono"];
    let installed = ref_text::installed_families();
    let mut names: Vec<&str> = bundled.to_vec();
    if let Some(list) = installed.as_deref() {
        names.extend(list.iter().map(String::as_str).filter(|n| !bundled.iter().any(|b| b.eq_ignore_ascii_case(n))));
    }
    if !current.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(current)) {
        names.push(current);
    }
    names.into_iter().map(|name| Choice { value: name.into(), label: name.into(), icon: None }).collect()
}

/// The family a typed font name stands for: an exact (case-insensitive) match, else the first
/// family that starts with it, else the first that contains it. Empty or unknown text is `None`.
pub fn pick_font_family(query: &str, choices: &[Choice]) -> Option<String> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let lower = |c: &Choice| c.value.to_lowercase();
    choices
        .iter()
        .find(|c| lower(c) == q)
        .or_else(|| choices.iter().find(|c| lower(c).starts_with(&q)))
        .or_else(|| choices.iter().find(|c| lower(c).contains(&q)))
        .map(|c| c.value.clone())
}

/// The families whose name contains the typed text (case-insensitive); all of them for empty text.
pub fn filter_font_choices(query: &str, choices: &[Choice]) -> Vec<Choice> {
    let q = query.trim().to_lowercase();
    choices.iter().filter(|c| c.value.to_lowercase().contains(&q)).cloned().collect()
}

fn resolve_font_family(query: &str) -> Option<String> {
    pick_font_family(query, &font_family_choices(""))
}

fn text_style_popover_item(core: &Core, item: &BoardNode) -> Node {
    let summary = edit::summarize_range(item, core.text_range.clone());
    let default_font = crate::text::base_run(item).font;
    let font = item
        .text_format
        .as_ref()
        .and_then(|f| f.runs.first())
        .map_or(default_font.as_str(), |r| r.font.as_str());
    text_style_popover_raw(
        core,
        font,
        summary.size,
        summary.bold,
        summary.italic,
        summary.underline,
        summary.strike,
        summary.align,
        &summary.color,
        summary.highlight.as_deref(),
        true,
        item.locked,
    )
}

fn text_style_popover_defaults(
    core: &Core,
    defaults: &ToolStyleDefaults,
    include_text_color: bool,
    locked: bool,
) -> Node {
    let fmt = defaults.parsed_text_format();
    let run = fmt.as_ref().and_then(|f| f.runs.first());
    let font = defaults
        .font_family
        .as_deref()
        .or_else(|| run.map(|r| r.font.as_str()))
        .unwrap_or("Open Sans");
    let size = run.map_or(defaults.font_size, |r| r.size);
    let bold = run.is_some_and(|r| r.bold || r.weight >= 600);
    let italic = run.is_some_and(|r| r.italic);
    let underline = run.is_some_and(|r| r.underline);
    let strike = run.is_some_and(|r| r.strike);
    let align = fmt.as_ref().and_then(|f| f.paras.first()).map_or(0, |p| p.align);
    let color = defaults
        .text_color
        .as_deref()
        .or_else(|| run.map(|r| r.color.as_str()))
        .unwrap_or("#202936");
    let highlight = run.and_then(|r| r.highlight.as_deref());
    text_style_popover_raw(
        core,
        font,
        size,
        bold,
        italic,
        underline,
        strike,
        align,
        color,
        highlight,
        include_text_color,
        locked,
    )
}

#[allow(clippy::too_many_arguments)]
fn text_style_popover_raw(
    core: &Core,
    font: &str,
    size: f64,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    align: u8,
    text_color: &str,
    highlight: Option<&str>,
    include_text_color: bool,
    locked: bool,
) -> Node {
    let open = !locked && core.popover.as_deref() == Some(TEXT_STYLE_POPOVER_ID);
    let trigger = Node::leaf(
        "sel:text-style:trigger",
        Widget::Button {
            label: "Aa".into(),
            icon: None,
            shortcut: None,
            selected: open,
            disabled: locked,
            danger: false,
            swatch: None,
        },
    );
    let head = Node::with(
        "sel:text-style:head",
        Widget::Row { gap: theme::SPACE_6 },
        vec![
            Node::leaf(
                "sel:text-style:title",
                Widget::Text { text: tr("Text style").into_owned(), tone: Tone::Normal },
            ),
            icon_button("sel:text-style:close", "close.svg", &tr("Close"), false, false),
        ],
    );
    let mut children = vec![
        head,
        Node::leaf(
            "sel:font-family",
            Widget::Select {
                label: tr("Font").into_owned(),
                options: font_family_choices(font),
                value: font.into(),
            },
        ),
        Node::leaf(
            "sel:font-size",
            Widget::Stepper {
                label: tr("Font size").into_owned(),
                value: format_size(size),
                can_decrease: !locked && size > TEXT_FONT_MIN,
                can_increase: !locked && size < TEXT_FONT_MAX,
                options: font_size_options(),
            },
        ),
        Node::with(
            "sel:text-style:format",
            Widget::Row { gap: theme::SPACE_4 },
            vec![
                icon_button("sel:bold", "text-bold.svg", &tr("Bold"), bold, locked),
                icon_button("sel:italic", "text-italic.svg", &tr("Italic"), italic, locked),
                icon_button("sel:underline", "text-underline.svg", &tr("Underline"), underline, locked),
                icon_button("sel:strike", "text-strike.svg", &tr("Strikethrough"), strike, locked),
            ],
        ),
        Node::leaf(
            "sel:align",
            Widget::Segmented {
                label: tr("Alignment").into_owned(),
                options: align_choices(),
                value: align.min(3).to_string(),
                show_label: true,
            },
        ),
    ];
    if include_text_color {
        let tc = if text_color == "transparent" {
            String::new()
        } else {
            text_color.to_ascii_lowercase()
        };
        children.push(Node::leaf(
            "sel:color:text",
            Widget::Colors {
                compact: false,
                label: tr("Text colour").into_owned(),
                swatches: palette_choices(),
                value: tc,
                clearable: false,
                hex_input: false,
                spectrum: None,
                error: String::new(),
            },
        ));
    }
    let hi_value = highlight.map(str::to_ascii_lowercase).unwrap_or_default();
    children.push(Node::leaf(
        "sel:highlight",
        Widget::Colors {
            compact: false,
            label: tr("Text highlight").into_owned(),
            swatches: highlight_choices(),
            value: hi_value,
            clearable: true,
            hex_input: false,
            spectrum: None,
            error: String::new(),
        },
    ));
    children.push(Node::leaf(
        "sel:reset-style",
        Widget::Button {
            label: tr("Reset style").into_owned(),
            icon: None,
            shortcut: None,
            selected: false,
            disabled: locked,
            danger: false,
            swatch: None,
        },
    ));
    let panel = Node::with("sel:text-style:panel", Widget::Stack { gap: theme::SPACE_8 }, children);
    Node::with(TEXT_STYLE_POPOVER_ID, Widget::Popover { trigger: Box::new(trigger), open, width: None }, vec![panel])
}

/// Sizes the font-size list offers, in points.
pub const FONT_SIZE_PRESETS: [u32; 16] = [8, 10, 12, 14, 16, 18, 20, 24, 28, 32, 36, 48, 64, 72, 96, 128];

/// The font-size list under the stepper's number (the checked row is the one equal to the stepper value).
fn font_size_options() -> Vec<Choice> {
    FONT_SIZE_PRESETS
        .into_iter()
        .map(|n| Choice { value: n.to_string(), label: n.to_string(), icon: None })
        .collect()
}

fn corner_radius_stepper(radius: f64, locked: bool) -> Node {
    Node::leaf(
        "sel:corner-radius",
        Widget::Stepper {
            label: tr("Corner radius").into_owned(),
            value: format_size(radius),
            can_decrease: !locked && radius > 0.,
            can_increase: !locked && radius < 2048.,
            options: Vec::new(),
        },
    )
}

fn shape_points_stepper(points: u8, locked: bool) -> Node {
    let pts = points.clamp(3, 24);
    Node::leaf(
        "sel:shape-points",
        Widget::Stepper {
            label: tr("Points").into_owned(),
            value: pts.to_string(),
            can_decrease: !locked && pts > 3,
            can_increase: !locked && pts < 24,
            options: Vec::new(),
        },
    )
}

fn color_control(core: &Core, item: &BoardNode, target: ColorTarget) -> Node {
    let current = edit::color_for_target(item, target);
    color_control_raw(core, target, &current, item.kind == Kind::Note, item.locked)
}

fn color_control_raw(
    core: &Core,
    target: ColorTarget,
    current: &str,
    is_note: bool,
    locked: bool,
) -> Node {
    let is_note_box = target == ColorTarget::BoxFill && is_note;
    let title = if is_note_box { tr("Note background") } else { tr_str(target.label()) };
    let (set_label, empty_label) = match target {
        ColorTarget::TextColor => (tr("Text color"), false),
        ColorTarget::BoxFill => (tr("Background"), false),
        _ => (tr_str(target.label()), true),
    };
    let style = if target == ColorTarget::TextColor { SwatchStyle::Text } else { SwatchStyle::Fill };
    color_picker_node(core, color_key(target), set_label, title, current, target.clearable(), locked, style, empty_label)
}

/// A swatch trigger plus its colour popover, keyed `sel:color:<key>`.
fn color_picker_node(
    core: &Core,
    key: &str,
    set_label: Cow<'static, str>,
    header_title: Cow<'static, str>,
    current: &str,
    clearable: bool,
    locked: bool,
    style: SwatchStyle,
    empty_label: bool,
) -> Node {
    let pop_id = format!("sel:color:{key}:popover");
    let open = !locked && core.popover.as_deref() == Some(pop_id.as_str());
    let value = if current == "transparent" { String::new() } else { current.to_ascii_lowercase() };
    let trigger_label = if value.is_empty() && empty_label { tr("No fill").into_owned() } else { set_label.into_owned() };
    let trigger = Node::leaf(
        format!("sel:color:{key}:trigger"),
        Widget::SwatchButton {
            label: trigger_label,
            swatch: value.clone(),
            style,
            selected: open,
            disabled: locked,
        },
    );
    let panel = color_panel(core, &format!("sel:color:{key}"), header_title, &value, clearable);
    Node::with(pop_id, Widget::Popover { trigger: Box::new(trigger), open, width: None }, vec![panel])
}

/// The shared colour picker panel (title + close, palette grid, sliders, hex, footer), ids `<base>:*`.
/// Text colour, highlight and fills all use it, so they differ only in ids and title.
fn color_panel(core: &Core, base_id: &str, header_title: Cow<'static, str>, value: &str, clearable: bool) -> Node {
    let header = Node::with(
        format!("{base_id}:head"),
        Widget::Row { gap: theme::SPACE_6 },
        vec![
            Node::leaf(
                format!("{base_id}:title"),
                Widget::Text { text: header_title.into_owned(), tone: Tone::Normal },
            ),
            icon_button(&format!("{base_id}:sample"), "tool-eyedropper.svg", &tr("Pick colour"), false, false),
            icon_button(&format!("{base_id}:close"), "close.svg", &tr("Close colour picker"), false, false),
        ],
    );
    let spectrum = core.color_pickers.spectrum(base_id, value);
    let value = if value.is_empty() { String::new() } else { crate::color::display_hex(value) };
    let picker = Node::leaf(
        base_id.to_owned(),
        Widget::Colors {
            compact: false,
            label: String::new(),
            swatches: if base_id == TAG_COLOUR {
                let mut presets = highlight_choices();
                presets.insert(0, Choice { value: "#e2eaff".into(), label: tr("Default").into_owned(), icon: None });
                presets
            } else { palette_choices() },
            value,
            clearable,
            hex_input: true,
            spectrum: Some(spectrum),
            error: String::new(),
        },
    );
    Node::with(
        format!("{base_id}:panel"),
        Widget::Stack { gap: theme::SPACE_8 },
        vec![header, picker],
    )
}

/// The group background bucket and its picker for the outermost group `group`.
pub(crate) fn group_fill_control(core: &Core, group: &str) -> Node {
    let locked = core.fill_picker_locked(group);
    let shown = core.fill_shown(group);
    color_picker_node(core, "group", tr("Group background"), tr("Group background"), &shown, true, locked, SwatchStyle::Fill, true)
}

/// Write a group's fill once, keeping its name and parent; `None` clears it.
pub(crate) fn commit_group_fill(core: &mut Core, group: &str, fill: Option<String>) -> Vec<Effect> {
    core.group_fill.preview = None;
    let fill = fill.map(|f| f.to_ascii_lowercase());
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let mut record = board.groups().get(group).cloned().unwrap_or_default();
    if record.fill == fill {
        return vec![Effect::View];
    }
    core.remember_group_fill(fill.as_deref());
    record.fill = fill;
    let mut effects = core.commit_board(Command::PutGroups { groups: [(group.to_owned(), record)].into() });
    push_view(&mut effects);
    effects
}

/// Handle the group background picker (`sel:color:group*`).
pub(crate) fn handle_group_fill(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    let Some(group) = core.fill_picker_group() else { return Vec::new() };
    if core.fill_picker_locked(&group) {
        return Vec::new();
    }
    let suffix = id.strip_prefix("sel:color:group").and_then(|r| r.strip_prefix(':'));
    let base_id = "sel:color:group";
    let shown = core.fill_shown(&group);
    let current = crate::color::display_hex(&shown);
    let current = if shown.is_empty() { "" } else { current.as_str() };
    if let Some(action) = core.color_pickers.handle_event(base_id, id, &value, current, true) {
        return match action {
            PickerAction::Preview(hex) => {
                core.group_fill.preview = Some((group, Some(hex)));
                vec![Effect::View]
            }
            PickerAction::Commit(hex) => commit_group_fill(core, &group, (!hex.is_empty()).then_some(hex)),
            PickerAction::EndDrag => match core.group_fill.preview.take() {
                Some((target, colour)) if target == group => commit_group_fill(core, &group, colour),
                _ => Vec::new(),
            },
            PickerAction::InvalidHex(_) => Vec::new(),
        };
    }
    if let (Some(channel), Value::Number(amount)) = (suffix.and_then(|s| s.strip_prefix("channel:")), &value)
        && let Ok(index) = channel.parse::<usize>()
        && let Some(hex) = core.color_pickers.set_channel(base_id, current, index, *amount)
    {
        return commit_group_fill(core, &group, Some(hex));
    }
    match (suffix, value) {
        (Some("popover" | "trigger"), Value::Click) => toggle_popover(core, crate::group_fill::POPOVER),
        (Some("close"), Value::Click) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        (None | Some("palette"), Value::Text(raw)) => {
            let trimmed = raw.trim();
            let parsed = if trimmed.is_empty() {
                "transparent".to_owned()
            } else if let Some(parsed) = edit::parse_hex_color(trimmed, true, true) {
                parsed
            } else {
                return Vec::new();
            };
            let next = (parsed != "transparent").then(|| parsed.clone());
            core.color_pickers.sync_external(base_id, if next.is_some() { &parsed } else { "" });
            let mut effects = commit_group_fill(core, &group, next);
            if close_popover(core) {
                push_view(&mut effects);
            }
            effects
        }
        _ => Vec::new(),
    }
}

fn attach_link_control(core: &Core, item: &BoardNode, read_only: bool) -> Node {
    let has_url = item.url.as_deref().is_some_and(|u| crate::text::validate_link_target(u).is_ok());
    let open = core.popover.as_deref() == Some(LINK_POPOVER_ID);
    let editable = !item.locked && !read_only;
    let link_tip = if has_url { tr("Source link") } else { tr("Attach link") };
    let trigger = icon_button(
        "sel:attach-link:trigger",
        "attach-link.svg",
        &link_tip,
        has_url || open,
        !has_url && !editable,
    );
    let value = core
        .setting_drafts
        .get(LINK_DRAFT_KEY)
        .cloned()
        .unwrap_or_else(|| item.url.clone().unwrap_or_default());
    let error = core.setting_errors.get(LINK_ERR_KEY).cloned().unwrap_or_default();
    let head = Node::with(
        "sel:attach-link:head",
        Widget::Row { gap: theme::SPACE_6 },
        vec![
            Node::leaf("sel:attach-link:title", Widget::Text { text: tr("Source link").into_owned(), tone: Tone::Normal }),
            icon_button("sel:attach-link:close", "close.svg", &tr("Close link popover"), false, false),
        ],
    );
    let mut actions = vec![Node::leaf(
        "sel:attach-link:save",
        Widget::ActionButton {
            label: tr("Save").into_owned(),
            icon: None,
            shortcut: None,
            kind: ButtonKind::Gold,
            disabled: !editable,
        },
    )];
    if has_url {
        actions.push(Node::leaf(
            "sel:attach-link:open",
            Widget::ActionButton {
                label: tr("Open").into_owned(),
                icon: Some("external-link.svg".into()),
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: false,
            },
        ));
        actions.push(Node::leaf(
            "sel:attach-link:clear",
            Widget::ActionButton {
                label: tr("Remove").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: !editable,
            },
        ));
    }
    let panel = Node::with(
        "sel:attach-link:panel",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![
            head,
            Node::leaf(
                "sel:attach-link:url",
                Widget::Field {
                    label: String::new(),
                    value,
                    placeholder: "https://example.com".into(),
                    max_len: 2048,
                    error,
                    disabled: !editable,
                },
            ),
            Node::with("sel:attach-link:actions", Widget::Row { gap: theme::SPACE_6 }, actions),
        ],
    );
    Node::with(LINK_POPOVER_ID, Widget::Popover { trigger: Box::new(trigger), open, width: None }, vec![panel])
}

pub(crate) fn save_attach_link(core: &mut Core, item: &BoardNode, raw: &str) -> Vec<Effect> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        core.setting_drafts.remove(LINK_DRAFT_KEY);
        core.setting_errors.remove(LINK_ERR_KEY);
        close_popover(core);
        if item.url.is_none() {
            return vec![Effect::View];
        }
        let mut next = item.clone();
        next.url = None;
        let mut effects = core.commit_board(Command::Put { items: vec![next] });
        push_view(&mut effects);
        return effects;
    }
    match crate::text::validate_link_target(trimmed) {
        Ok(valid) => {
            core.setting_drafts.remove(LINK_DRAFT_KEY);
            core.setting_errors.remove(LINK_ERR_KEY);
            close_popover(core);
            let mut next = item.clone();
            next.url = Some(valid);
            let mut effects = core.commit_board(Command::Put { items: vec![next] });
            push_view(&mut effects);
            effects
        }
        Err(msg) => {
            core.setting_errors.insert(LINK_ERR_KEY.into(), msg);
            vec![Effect::View]
        }
    }
}

fn lock_button(core: &Core, item: &BoardNode) -> Node {
    let tip = core.shortcut_tooltip(if item.locked { "Unlock" } else { "Lock" }, Action::ToggleLock);
    let icon = if item.locked { "unlock.svg" } else { "lock.svg" };
    icon_button("sel:lock", icon, &tip, item.locked, false)
}

fn more_button(core: &Core, id: &str, label: &str, icon: &str, action: Option<Action>, selected: bool, disabled: bool) -> Node {
    Node::leaf(id, Widget::Button {
        label: tr_str(label).into_owned(), icon: Some(icon.into()),
        shortcut: action.and_then(|a| core.shortcut_display(a)),
        selected, disabled, danger: false, swatch: None,
    })
}

fn active_more_sub(core: &Core) -> Option<&str> {
    core.popover.as_deref()?.strip_prefix("sel:more:popover:sub:")
}

fn text_more_items(core: &Core, item: &BoardNode) -> Vec<Node> {
    let sub = active_more_sub(core);
    let locked = item.locked;
    vec![
        Node::leaf(
            "sel:more:sub:padding",
            Widget::Button {
                label: tr("Padding").into_owned(),
                icon: Some("arrange-fit.svg".into()),
                shortcut: Some(">".into()),
                selected: sub == Some("padding"),
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ),
        Node::leaf(
            "sel:more:sub:typography",
            Widget::Button {
                label: tr("Typography").into_owned(),
                icon: Some("tool-text.svg".into()),
                shortcut: Some(">".into()),
                selected: sub == Some("typography"),
                disabled: locked,
                danger: false,
                swatch: None,
            },
        ),
    ]
}

fn text_more_submenu(core: &Core, item: &BoardNode) -> Option<Node> {
    if item.locked {
        return None;
    }
    let key = active_more_sub(core)?;
    let summary = edit::summarize_range(item, core.text_range.clone());
    let (anchor, rows) = match key {
        "padding" => (
            "sel:more:sub:padding",
            vec![
                Node::leaf(
                    "sel:note-style:comfortable",
                    Widget::Button {
                        label: tr("Comfortable").into_owned(),
                        icon: None,
                        shortcut: None,
                        selected: !item.compact,
                        disabled: false,
                        danger: false,
                        swatch: None,
                    },
                ),
                Node::leaf(
                    "sel:note-style:compact",
                    Widget::Button {
                        label: tr("Compact").into_owned(),
                        icon: None,
                        shortcut: None,
                        selected: item.compact,
                        disabled: false,
                        danger: false,
                        swatch: None,
                    },
                ),
            ],
        ),
        "typography" => {
            let mut list: Vec<Node> = align_choices()
                .into_iter()
                .enumerate()
                .map(|(i, c)| {
                    Node::leaf(
                        format!("sel:typography:align:{i}"),
                        Widget::Button {
                            label: c.label,
                            icon: c.icon,
                            shortcut: None,
                            selected: usize::from(summary.align) == i,
                            disabled: false,
                            danger: false,
                            swatch: None,
                        },
                    )
                })
                .collect();
            list.push(Node::leaf("sel:more:typography:sep-1", Widget::Divider));
            list.push(
                Node::leaf(
                    "sel:strike",
                    Widget::Button {
                        label: tr("Strikethrough").into_owned(),
                        icon: Some("text-strike.svg".into()),
                        shortcut: None,
                        selected: summary.strike,
                        disabled: false,
                        danger: false,
                        swatch: None,
                    },
                )
                .with_checked(summary.strike),
            );
            list.push(Node::leaf("sel:more:typography:sep-2", Widget::Divider));
            list.push(Node::leaf(
                "sel:reset-style",
                Widget::Button {
                    label: tr("Reset style").into_owned(),
                    icon: Some("reset.svg".into()),
                    shortcut: None,
                    selected: false,
                    disabled: false,
                    danger: false,
                    swatch: None,
                },
            ));
            ("sel:more:sub:typography", list)
        }
        _ => return None,
    };
    // Submenu rows are text only (colour swatches stay), like the right-click cascade.
    let rows = rows
        .into_iter()
        .map(|mut row| {
            if let Widget::Button { icon, .. } = &mut row.widget {
                *icon = None;
            }
            row
        })
        .collect();
    let mut sub = Node::with("sel:more:submenu", Widget::Menu, rows);
    sub.anchor = Some(anchor.into());
    Some(sub)
}

fn more_menu(core: &Core, locked: bool, extra: Vec<Node>, submenu: Option<Node>) -> Node {
    let pop_id = "sel:more:popover";
    let open = core.popover.as_deref() == Some(pop_id) || active_more_sub(core).is_some();
    let state = core.ui_state(false, false);
    let specs = action::specs();
    let entries = [
        ("sel:more:duplicate", Action::Duplicate),
        ("sel:more:front", Action::BringToFront),
        ("sel:more:back", Action::SendToBack),
        ("sel:more:delete", Action::Delete),
    ];
    let mut rows = Vec::with_capacity(5 + extra.len());
    for (node_id, action) in entries {
        if action == Action::Delete {
            if !extra.is_empty() {
                rows.push(Node::leaf("sel:more:img-sep", Widget::Divider));
                rows.extend(extra.clone());
            }
            rows.push(Node::leaf("sel:more:divider", Widget::Divider));
        }
        let spec = specs.iter().find(|spec| spec.action == action);
        let label = spec.map_or(String::new(), |spec| tr_str(spec.label).into_owned());
        let icon = spec.and_then(|spec| spec.icon).map(str::to_owned);
        let shortcut = core.shortcut_display(action);
        rows.push(Node::leaf(
            node_id,
            Widget::Button {
                label,
                icon,
                shortcut,
                selected: false,
                disabled: locked || !action::enabled(action, &state),
                danger: action == Action::Delete,
                swatch: None,
            },
        ));
    }
    let trigger = icon_button("sel:more:trigger", "more.svg", &tr("More actions"), open, false);
    let mut pop_children = vec![Node::with("sel:more:menu", Widget::Menu, rows)];
    if let Some(sub) = submenu {
        pop_children.push(sub);
    }
    Node::with(
        pop_id,
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
        pop_children,
    )
}

fn step_text_size(current: f64, delta: f64) -> Option<f64> {
    if !delta.is_finite() || delta == 0. {
        return None;
    }
    let step = if delta < 0. {
        if current <= TEXT_STEP_THRESHOLD { -1. } else { -2. }
    } else if current < TEXT_STEP_THRESHOLD {
        1.
    } else {
        2.
    };
    let clamped = (current + step).clamp(TEXT_FONT_MIN, TEXT_FONT_MAX);
    ((clamped - current).abs() >= 1e-6).then_some(clamped)
}

fn handle_tool_options(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if core.board.is_none() || !core.caps.edit || crate::sync::read_only(core) {
        return Vec::new();
    }
    let Some(slot) = core.active_tool_slot() else { return Vec::new() };
    let defaults = core.defaults_for_slot(slot);
    if id == "sel:draw-mode" {
        let Value::Text(raw) = value else { return Vec::new() };
        let Some(mode) = draw_mode_from_key(&raw) else { return Vec::new() };
        let state = core.ui_state(false, false);
        return core.dispatch(Event::Run(Action::DrawMode(mode)), &state);
    }
    if matches!(id, "sel:pen-brush:popover" | "sel:pen-brush:trigger") && matches!(value, Value::Click) {
        return toggle_popover(core, PEN_BRUSH_POPOVER_ID);
    }
    if let Some(key) = id.strip_prefix("sel:pen-style:") {
        let (Value::Click, Some(preset)) = (value, PenPreset::from_key(key)) else { return Vec::new() };
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(Event::Run(Action::PenPreset(preset)), &state);
        if close_popover(core) {
            push_view(&mut effects);
        }
        return effects;
    }
    if id == "sel:attach-ink" {
        if !matches!(value, Value::Click) {
            return Vec::new();
        }
        let state = core.ui_state(false, false);
        return core.dispatch(Event::Run(Action::ToggleAttachInk), &state);
    }
    if id.starts_with("sel:line:") {
        return handle_line_popover(core, None, id, value);
    }
    if id.starts_with("sel:color:") {
        return handle_tool_default_color(core, slot, &defaults, id, value);
    }
    let fmt = defaults.parsed_text_format();
    let run = fmt.as_ref().and_then(|f| f.runs.first());
    let bold = run.is_some_and(|r| r.bold || r.weight >= 600);
    let italic = run.is_some_and(|r| r.italic);
    let underline = run.is_some_and(|r| r.underline);
    let strike = run.is_some_and(|r| r.strike);
    let align = fmt.as_ref().and_then(|f| f.paras.first()).map_or(0, |p| p.align);
    let size = run.map_or(defaults.font_size, |r| r.size);
    match (id, value) {
        ("sel:text-style:popover" | "sel:text-style:trigger", Value::Click) => {
            toggle_popover(core, TEXT_STYLE_POPOVER_ID)
        }
        ("sel:text-style:close", Value::Click) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        ("sel:font-family", Value::Text(family)) => {
            let Some(family) = resolve_font_family(&family) else { return Vec::new() };
            apply_tool_edit(core, Edit::FontFamily(family))
        }
        ("sel:font-size", Value::Number(delta)) => {
            let Some(next) = step_text_size(size, delta) else { return Vec::new() };
            apply_tool_edit(core, Edit::FontSize(next))
        }
        ("sel:font-size", Value::Text(raw)) => {
            let Ok(parsed) = raw.trim().parse::<f64>() else { return Vec::new() };
            if !parsed.is_finite() {
                return Vec::new();
            }
            apply_tool_edit(core, Edit::FontSize(parsed.clamp(TEXT_FONT_MIN, TEXT_FONT_MAX)))
        }
        ("sel:bold", Value::Click) => apply_tool_edit(core, Edit::Bold(!bold)),
        ("sel:italic", Value::Click) => apply_tool_edit(core, Edit::Italic(!italic)),
        ("sel:underline", Value::Click) => apply_tool_edit(core, Edit::Underline(!underline)),
        ("sel:strike" | "sel:strike-btn", Value::Click) => apply_tool_edit(core, Edit::Strike(!strike)),
        ("sel:align", Value::Click) => apply_tool_edit(core, Edit::Align((align + 1) % 4)),
        ("sel:align", Value::Text(raw)) => {
            let Some(next) = parse_align(&raw) else { return Vec::new() };
            apply_tool_edit(core, Edit::Align(next))
        }
        ("sel:highlight", Value::Text(raw)) => {
            let trimmed = raw.trim();
            let next = if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed.eq_ignore_ascii_case("transparent")
            {
                None
            } else {
                let Some(color) = edit::parse_hex_color(trimmed, false, true) else { return Vec::new() };
                Some(color)
            };
            apply_tool_edit(core, Edit::Highlight(next))
        }
        ("sel:reset-style", Value::Click) => apply_tool_edit(core, Edit::ResetStyle),
        ("sel:corner-radius", Value::Number(delta)) => {
            if !delta.is_finite() || delta == 0. {
                return Vec::new();
            }
            let next = (defaults.corner_radius + delta.signum() * 4.).clamp(0., 2048.);
            if (next - defaults.corner_radius).abs() < 1e-6 {
                return Vec::new();
            }
            apply_tool_edit(core, Edit::CornerRadius(next))
        }
        ("sel:corner-radius", Value::Text(raw)) => {
            let Ok(parsed) = raw.trim().trim_end_matches("px").trim().parse::<f64>() else {
                return Vec::new();
            };
            if !parsed.is_finite() {
                return Vec::new();
            }
            apply_tool_edit(core, Edit::CornerRadius(parsed.clamp(0., 2048.)))
        }
        ("sel:shape-points", Value::Number(delta)) => {
            if !delta.is_finite() || delta == 0. {
                return Vec::new();
            }
            let next = (i16::from(defaults.shape_points) + if delta < 0. { -1 } else { 1 }).clamp(3, 24) as u8;
            if next == defaults.shape_points {
                return Vec::new();
            }
            apply_tool_edit(core, Edit::ShapePoints(next))
        }
        ("sel:shape-points", Value::Text(raw)) => {
            let Ok(parsed) = raw.trim().parse::<f64>() else { return Vec::new() };
            if !parsed.is_finite() {
                return Vec::new();
            }
            apply_tool_edit(core, Edit::ShapePoints(parsed.round().clamp(3., 24.) as u8))
        }
        _ => Vec::new(),
    }
}

fn handle_tool_default_color(
    core: &mut Core,
    slot: &str,
    defaults: &ToolStyleDefaults,
    id: &str,
    value: Value,
) -> Vec<Effect> {
    let Some(rest) = id.strip_prefix("sel:color:") else { return Vec::new() };
    let (key, suffix) = match rest.split_once(':') {
        Some((key, suffix)) => (key, Some(suffix)),
        None => (rest, None),
    };
    let Some(target) = target_for_key(key) else { return Vec::new() };
    if !matches!(
        target,
        ColorTarget::StrokeColor | ColorTarget::ShapeFill | ColorTarget::TextColor | ColorTarget::BoxFill
    ) {
        return Vec::new();
    }
    let base_id = format!("sel:color:{key}");
    let pop_id = format!("sel:color:{key}:popover");
    let current = match target {
        ColorTarget::StrokeColor => defaults.stroke_color.as_deref().unwrap_or("#2458d3"),
        ColorTarget::ShapeFill | ColorTarget::BoxFill => defaults.fill_color.as_deref().unwrap_or("transparent"),
        ColorTarget::TextColor => defaults.text_color.as_deref().unwrap_or("#202936"),
        _ => "",
    };
    let current_hex = if current == "transparent" { "" } else { current };
    if let Some(action) = core.color_pickers.handle_event(&base_id, id, &value, current_hex, target.clearable()) {
        return match action {
            PickerAction::Preview(hex) => {
                if slot == "text" && matches!(target, ColorTarget::BoxFill | ColorTarget::ShapeFill) {
                    let _ = core.set_board_text_fill(&hex, false);
                    return vec![Effect::View];
                }
                let entry = core
                    .tool_defaults
                    .entry(slot.into())
                    .or_insert_with(|| ToolStyleDefaults::for_slot(slot));
                entry.apply_edit(&Edit::Color(target, hex));
                vec![Effect::View]
            }
            PickerAction::Commit(hex) => {
                let next = if hex.is_empty() { "transparent".into() } else { hex };
                apply_tool_edit(core, Edit::Color(target, next))
            }
            PickerAction::EndDrag => {
                if slot == "text" && matches!(target, ColorTarget::BoxFill | ColorTarget::ShapeFill) {
                    return match core.board_text_fill.clone() {
                        Some(fill) => apply_tool_edit(core, Edit::Color(target, fill)),
                        None => vec![Effect::View],
                    };
                }
                match core.persist_tool_defaults() {
                    Ok(()) => vec![Effect::SettingsChanged, Effect::View],
                    Err(error) => vec![Effect::Error(error)],
                }
            }
            PickerAction::InvalidHex(_) => Vec::new(),
        };
    }
    if let (Some(channel), Value::Number(amount)) = (suffix.and_then(|s| s.strip_prefix("channel:")), &value) {
        if let Ok(index) = channel.parse::<usize>()
            && let Some(hex) = core.color_pickers.set_channel(&base_id, current_hex, index, *amount)
        {
            return apply_tool_edit(core, Edit::Color(target, hex));
        }
    }
    match (suffix, value) {
        (Some("popover" | "trigger"), Value::Click) => toggle_popover(core, &pop_id),
        (Some("close"), Value::Click) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        (None | Some("palette"), Value::Text(raw)) => {
            let trimmed = raw.trim();
            let color = if trimmed.is_empty() && target.clearable() {
                core.color_pickers.sync_external(&base_id, "");
                "transparent".into()
            } else if let Some(parsed) = edit::parse_hex_color(trimmed, target.clearable(), true) {
                core.color_pickers.sync_external(&base_id, if parsed == "transparent" { "" } else { &parsed });
                parsed
            } else {
                return Vec::new();
            };
            let mut effects = apply_tool_edit(core, Edit::Color(target, color));
            if core.popover.as_deref() == Some(pop_id.as_str()) && close_popover(core) {
                push_view(&mut effects);
            }
            effects
        }
        _ => Vec::new(),
    }
}

fn handle_multi_markup(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if crate::sync::read_only(core) {
        return Vec::new();
    }
    let items: Vec<BoardNode> = core
        .board
        .as_ref()
        .map(|b| core.selection.iter().filter_map(|i| b.get(i).cloned()).collect())
        .unwrap_or_default();
    let unlocked: Vec<&BoardNode> = items.iter().filter(|n| !n.locked).collect();
    if unlocked.is_empty() {
        return Vec::new();
    }
    let ids = core.selection.clone();
    if id.starts_with("sel:line:") {
        let first_markup = unlocked
            .iter()
            .copied()
            .find(|n| matches!(n.kind, Kind::Rectangle | Kind::Ellipse | Kind::Path | Kind::Connector))
            .unwrap_or(unlocked[0]);
        return handle_line_popover_multi(core, &ids, first_markup, id, value);
    }
    if id.starts_with("sel:color:") {
        return handle_multi_color(core, &ids, &unlocked, id, value);
    }
    let first_text = unlocked.iter().copied().find(|n| is_text(n.kind));
    match (id, value) {
        ("sel:text-style:popover" | "sel:text-style:trigger", Value::Click) if first_text.is_some() => {
            toggle_popover(core, TEXT_STYLE_POPOVER_ID)
        }
        ("sel:text-style:close", Value::Click) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        ("sel:font-family", Value::Text(family)) if first_text.is_some() => {
            let Some(family) = resolve_font_family(&family) else { return Vec::new() };
            apply_edits(core, ids, Edit::FontFamily(family))
        }
        ("sel:font-size", Value::Number(delta)) => {
            let Some(item) = first_text else { return Vec::new() };
            let Some(next) = step_text_size(edit::summarize_text(item).size, delta) else { return Vec::new() };
            apply_edits(core, ids, Edit::FontSize(next))
        }
        ("sel:font-size", Value::Text(raw)) if first_text.is_some() => {
            let Ok(parsed) = raw.trim().parse::<f64>() else { return Vec::new() };
            if !parsed.is_finite() {
                return Vec::new();
            }
            apply_edits(core, ids, Edit::FontSize(parsed.clamp(TEXT_FONT_MIN, TEXT_FONT_MAX)))
        }
        ("sel:bold", Value::Click) => {
            let Some(item) = first_text else { return Vec::new() };
            apply_edits(core, ids, Edit::Bold(!edit::summarize_text(item).bold))
        }
        ("sel:italic", Value::Click) => {
            let Some(item) = first_text else { return Vec::new() };
            apply_edits(core, ids, Edit::Italic(!edit::summarize_text(item).italic))
        }
        ("sel:underline", Value::Click) => {
            let Some(item) = first_text else { return Vec::new() };
            apply_edits(core, ids, Edit::Underline(!edit::summarize_text(item).underline))
        }
        ("sel:strike" | "sel:strike-btn", Value::Click) => {
            let Some(item) = first_text else { return Vec::new() };
            apply_edits(core, ids, Edit::Strike(!edit::summarize_text(item).strike))
        }
        ("sel:bullets", Value::Click) if first_text.is_some() => apply_edits(core, ids, Edit::Bullets),
        ("sel:numbered", Value::Click) if first_text.is_some() => apply_edits(core, ids, Edit::Numbered),
        ("sel:checklist", Value::Click) if first_text.is_some() => apply_edits(core, ids, Edit::Checklist),
        ("sel:auto-size", Value::Click) if first_text.is_some() => {
            crate::text::note_action(core, Action::ToggleNoteAutoSize)
        }
        ("sel:note-style", Value::Click) if first_text.is_some() => {
            crate::text::note_action(core, Action::ToggleNoteStyle)
        }
        ("sel:copy-format", Value::Click) if first_text.is_some() => {
            crate::text::note_action(core, Action::CopyTextFormatting)
        }
        ("sel:paste-format", Value::Click) if first_text.is_some() => {
            crate::text::note_action(core, Action::PasteTextFormatting)
        }
        ("sel:line-height", Value::Text(raw)) if first_text.is_some() => {
            let Some(lh) = parse_line_height(&raw) else { return Vec::new() };
            apply_edits(core, ids, Edit::LineHeight(lh))
        }
        ("sel:para-top", Value::Text(raw)) if first_text.is_some() => {
            let Some(px) = parse_px(&raw) else { return Vec::new() };
            apply_edits(core, ids, Edit::ParaSpacing { top: Some(px), bottom: None })
        }
        ("sel:para-bottom", Value::Text(raw)) if first_text.is_some() => {
            let Some(px) = parse_px(&raw) else { return Vec::new() };
            apply_edits(core, ids, Edit::ParaSpacing { top: None, bottom: Some(px) })
        }
        ("sel:align", Value::Click) => {
            let Some(item) = first_text else { return Vec::new() };
            apply_edits(core, ids, Edit::Align((edit::summarize_text(item).align + 1) % 4))
        }
        ("sel:align", Value::Text(raw)) if first_text.is_some() => {
            let Some(align) = parse_align(&raw) else { return Vec::new() };
            apply_edits(core, ids, Edit::Align(align))
        }
        ("sel:highlight", Value::Text(raw)) if first_text.is_some() => {
            let trimmed = raw.trim();
            let next = if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("none")
                || trimmed.eq_ignore_ascii_case("transparent")
            {
                None
            } else {
                let Some(color) = edit::parse_hex_color(trimmed, false, true) else { return Vec::new() };
                Some(color)
            };
            apply_edits(core, ids, Edit::Highlight(next))
        }
        ("sel:reset-style", Value::Click) if first_text.is_some() => apply_edits(core, ids, Edit::ResetStyle),
        _ => Vec::new(),
    }
}

fn handle_multi_color(
    core: &mut Core,
    ids: &[String],
    unlocked: &[&BoardNode],
    id: &str,
    value: Value,
) -> Vec<Effect> {
    let Some(rest) = id.strip_prefix("sel:color:") else { return Vec::new() };
    let (key, suffix) = match rest.split_once(':') {
        Some((key, suffix)) => (key, Some(suffix)),
        None => (rest, None),
    };
    let Some(target) = target_for_key(key) else { return Vec::new() };
    let Some(sample) = unlocked.iter().copied().find(|n| target_allowed(n.kind, target)) else {
        return Vec::new();
    };
    let base_id = format!("sel:color:{key}");
    let pop_id = format!("sel:color:{key}:popover");
    let current = edit::color_for_target(sample, target);
    let current_hex = if current == "transparent" { "" } else { current.as_str() };
    if let Some(action) = core.color_pickers.handle_event(&base_id, id, &value, current_hex, target.clearable()) {
        return match action {
            PickerAction::Preview(hex) => {
                let change = Edit::Color(target, hex);
                let next_items: Vec<BoardNode> = unlocked
                    .iter()
                    .copied()
                    .filter(|n| edit::is_compatible(n, &change))
                    .map(|n| {
                        let mut x = n.clone();
                        edit::apply(&mut x, &change);
                        x
                    })
                    .collect();
                if next_items.is_empty() {
                    return Vec::new();
                }
                let changed = next_items.iter().map(|n| n.id.clone()).collect();
                let is_draft = next_items.len() == 1 && core.is_draft(&next_items[0].id);
                if let Some(board) = core.board.as_mut() {
                    if is_draft {
                        board.set_draft(next_items.into_iter().next().unwrap());
                    } else {
                        board.preview(next_items);
                    }
                }
                vec![Effect::Items { changed, deleted: Vec::new() }, Effect::View]
            }
            PickerAction::Commit(hex) => {
                let next = if hex.is_empty() { "transparent".into() } else { hex };
                let mut effects = apply_edits(core, ids.to_vec(), Edit::Color(target, next));
                push_view(&mut effects);
                effects
            }
            PickerAction::EndDrag => {
                let Some(board) = core.board.as_mut() else { return Vec::new() };
                let previewed: Vec<BoardNode> = ids.iter().filter_map(|i| board.get(i).cloned()).collect();
                let changed = previewed.iter().zip(ids).any(|(n, i)| board.committed(i) != Some(n));
                board.clear_preview();
                if changed {
                    let committed_items = previewed.clone();
                    let mut effects = core.commit_board(Command::Put { items: previewed });
                    if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
                        let compatible: Vec<BoardNode> = committed_items
                            .into_iter()
                            .filter(|n| !n.locked && edit::is_compatible(n, &Edit::Color(target, String::new())))
                            .collect();
                        if let Some(sample) = compatible.first() {
                            let color = edit::color_for_target(sample, target);
                            effects.extend(core.record_item_defaults(&compatible, &Edit::Color(target, color)));
                        }
                    }
                    push_view(&mut effects);
                    effects
                } else {
                    Vec::new()
                }
            }
            PickerAction::InvalidHex(_) => Vec::new(),
        };
    }
    if let (Some(channel), Value::Number(amount)) = (suffix.and_then(|s| s.strip_prefix("channel:")), &value) {
        if let Ok(index) = channel.parse::<usize>()
            && let Some(hex) = core.color_pickers.set_channel(&base_id, current_hex, index, *amount)
        {
            return apply_edits(core, ids.to_vec(), Edit::Color(target, hex));
        }
    }
    match (suffix, value) {
        (Some("popover" | "trigger"), Value::Click) => toggle_popover(core, &pop_id),
        (Some("close"), Value::Click) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        (None | Some("palette"), Value::Text(raw)) => {
            let trimmed = raw.trim();
            let color = if trimmed.is_empty() && target.clearable() {
                core.color_pickers.sync_external(&base_id, "");
                "transparent".into()
            } else if let Some(parsed) = edit::parse_hex_color(trimmed, target.clearable(), true) {
                core.color_pickers.sync_external(&base_id, if parsed == "transparent" { "" } else { &parsed });
                parsed
            } else {
                return Vec::new();
            };
            let mut effects = apply_edits(core, ids.to_vec(), Edit::Color(target, color));
            if core.popover.as_deref() == Some(pop_id.as_str()) && close_popover(core) {
                push_view(&mut effects);
            }
            effects
        }
        _ => Vec::new(),
    }
}

fn parse_line_edit(id: &str, value: Value, current_shadow: bool, pt_scale: f64) -> Option<Edit> {
    let rest = id.strip_prefix("sel:line:")?;
    if let Some(raw_w) = rest.strip_prefix("width:")
        && matches!(value, Value::Click)
    {
        let w = raw_w.parse::<f64>().ok()?;
        // The menu lists on-screen points; an item stores `pt * spawn_scale(zoom)` units.
        let scale = if pt_scale.is_finite() && pt_scale > 0. { pt_scale } else { 1. };
        return w.is_finite().then(|| Edit::StrokeWidth((w * scale).clamp(0., 4096.)));
    }
    if let Some(style_key) = rest.strip_prefix("style:")
        && matches!(value, Value::Click)
    {
        return stroke_style_from_key(style_key).map(Edit::StrokeStyle);
    }
    if let Some(head_key) = rest.strip_prefix("heads:")
        && matches!(value, Value::Click)
    {
        return ArrowPreset::from_key(head_key).map(Edit::ArrowPreset);
    }
    if rest == "shadow" {
        return match value {
            Value::Click => Some(Edit::Shadow(!current_shadow)),
            Value::Bool(v) => Some(Edit::Shadow(v)),
            _ => None,
        };
    }
    None
}

fn handle_line_popover(core: &mut Core, item: Option<&BoardNode>, id: &str, value: Value) -> Vec<Effect> {
    if matches!(id, "sel:line:popover" | "sel:line:trigger") && matches!(value, Value::Click) {
        return toggle_popover(core, LINE_POPOVER_ID);
    }
    let current_shadow = match item {
        Some(n) => n.shadow,
        None => core.active_tool_defaults().is_some_and(|d| d.shadow),
    };
    // Next-draw defaults are already in points; a selected item stores `pt * spawn_scale(zoom)`.
    let pt_scale = if item.is_some() { spawn_scale(core.camera.zoom) } else { 1. };
    let Some(change) = parse_line_edit(id, value, current_shadow, pt_scale) else { return Vec::new() };
    match item {
        Some(n) => apply_edit(core, n.id.clone(), change),
        None => apply_tool_edit(core, change),
    }
}

fn handle_line_popover_multi(
    core: &mut Core,
    ids: &[String],
    sample: &BoardNode,
    id: &str,
    value: Value,
) -> Vec<Effect> {
    if matches!(id, "sel:line:popover" | "sel:line:trigger") && matches!(value, Value::Click) {
        return toggle_popover(core, LINE_POPOVER_ID);
    }
    let pt_scale = spawn_scale(core.camera.zoom);
    let Some(change) = parse_line_edit(id, value, sample.shadow, pt_scale) else { return Vec::new() };
    apply_edits(core, ids.to_vec(), change)
}

fn handle_font_step(core: &mut Core, item: &BoardNode, delta: f64) -> Vec<Effect> {
    if !delta.is_finite() || delta == 0. {
        return Vec::new();
    }
    let next = match item.kind {
        Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse => {
            let Some(clamped) = step_text_size(edit::summarize_text(item).size, delta) else {
                return Vec::new();
            };
            clamped
        }
        Kind::Table => {
            let step = if delta < 0. { -2. } else { 2. };
            let clamped = (item.font_size + step).round().clamp(TABLE_FONT_MIN, TABLE_FONT_MAX);
            if (clamped - item.font_size).abs() < 1e-6 {
                return Vec::new();
            }
            clamped
        }
        _ => return Vec::new(),
    };
    apply_edit(core, item.id.clone(), Edit::FontSize(next))
}

fn handle_font_text(core: &mut Core, item: &BoardNode, raw: &str) -> Vec<Effect> {
    let Ok(parsed) = raw.trim().parse::<f64>() else { return Vec::new() };
    if !parsed.is_finite() {
        return Vec::new();
    }
    let next = match item.kind {
        Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse => parsed.clamp(TEXT_FONT_MIN, TEXT_FONT_MAX),
        Kind::Table => parsed.clamp(TABLE_FONT_MIN, TABLE_FONT_MAX).round(),
        _ => return Vec::new(),
    };
    apply_edit(core, item.id.clone(), Edit::FontSize(next))
}

fn handle_highlight(core: &mut Core, item_id: String, raw: &str) -> Vec<Effect> {
    let trimmed = raw.trim();
    let next = if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("transparent")
    {
        core.color_pickers.sync_external("sel:highlight", "");
        None
    } else {
        let Some(color) = edit::parse_hex_color(trimmed, false, true) else { return Vec::new() };
        core.color_pickers.sync_external("sel:highlight", &color);
        Some(color)
    };
    let mut effects = apply_edit(core, item_id, Edit::Highlight(next));
    if core.popover.as_deref() == Some("sel:highlight:popover") && close_popover(core) {
        push_view(&mut effects);
    }
    effects
}

fn handle_color(core: &mut Core, item: &BoardNode, id: &str, value: Value) -> Vec<Effect> {
    let Some(rest) = id.strip_prefix("sel:color:") else { return Vec::new() };
    let (key, suffix) = match rest.split_once(':') {
        Some((key, suffix)) => (key, Some(suffix)),
        None => (rest, None),
    };
    let Some(target) = target_for_key(key) else { return Vec::new() };
    if key == "tag" && item.kind != Kind::Chip || key != "tag" && !target_allowed(item.kind, target) {
        return Vec::new();
    }
    let clearable = key != "tag" && target.clearable();
    let base_id = format!("sel:color:{key}");
    let pop_id = format!("sel:color:{key}:popover");
    let current = edit::color_for_target(item, target);
    let current_hex = if current == "transparent" { "" } else { current.as_str() };
    if let Some(action) = core.color_pickers.handle_event(&base_id, id, &value, current_hex, clearable) {
        return match action {
            PickerAction::Preview(hex) => preview_edit(core, item, Edit::Color(target, hex)),
            PickerAction::Commit(hex) => {
                let next = if hex.is_empty() { "transparent".into() } else { hex };
                let mut effects = apply_edit(core, item.id.clone(), Edit::Color(target, next));
                push_view(&mut effects);
                effects
            }
            PickerAction::EndDrag => commit_item_preview_color(core, &item.id, target),
            PickerAction::InvalidHex(_) => Vec::new(),
        };
    }
    if let (Some(channel), Value::Number(amount)) = (suffix.and_then(|s| s.strip_prefix("channel:")), &value) {
        if let Ok(index) = channel.parse::<usize>()
            && let Some(hex) = core.color_pickers.set_channel(&base_id, current_hex, index, *amount)
        {
            return apply_edit(core, item.id.clone(), Edit::Color(target, hex));
        }
    }
    match (suffix, value) {
        (Some("popover" | "trigger"), Value::Click) => toggle_popover(core, &pop_id),
        (Some("close"), Value::Click) => {
            if close_popover(core) { vec![Effect::View] } else { Vec::new() }
        }
        (None | Some("palette"), Value::Text(raw)) => {
            let trimmed = raw.trim();
            let color = if trimmed.is_empty() && clearable {
                core.color_pickers.sync_external(&base_id, "");
                "transparent".into()
            } else if let Some(parsed) = edit::parse_hex_color(trimmed, clearable, true) {
                core.color_pickers.sync_external(&base_id, if parsed == "transparent" { "" } else { &parsed });
                parsed
            } else {
                return Vec::new();
            };
            let mut effects = apply_edit(core, item.id.clone(), Edit::Color(target, color));
            if core.popover.as_deref() == Some(pop_id.as_str()) && close_popover(core) {
                push_view(&mut effects);
            }
            effects
        }
        _ => Vec::new(),
    }
}

fn preview_edit(core: &mut Core, item: &BoardNode, change: Edit) -> Vec<Effect> {
    let mut next = item.clone();
    if let Some(range) = core.text_range.clone().filter(|r| !r.is_empty()) {
        edit::apply_range(&mut next, range, &change);
    } else {
        edit::apply(&mut next, &change);
    }
    let id = next.id.clone();
    let is_draft = core.is_draft(&id);
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    if is_draft {
        board.set_draft(next);
    } else {
        board.preview(vec![next]);
    }
    vec![Effect::Items { changed: vec![id], deleted: Vec::new() }, Effect::View]
}

fn commit_item_preview_with(
    core: &mut Core,
    item_id: &str,
    default_edit: impl FnOnce(&BoardNode) -> Edit,
) -> Vec<Effect> {
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    let Some(previewed) = board.get(item_id).cloned() else { return Vec::new() };
    let changed = board.committed(item_id) != Some(&previewed);
    board.clear_preview();
    if changed {
        let change = default_edit(&previewed);
        let committed = previewed.clone();
        let mut effects = core.commit_board(Command::Put { items: vec![previewed] });
        if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
            effects.extend(core.record_item_defaults(&[committed], &change));
        }
        push_view(&mut effects);
        effects
    } else {
        Vec::new()
    }
}

fn commit_item_preview_color(core: &mut Core, item_id: &str, target: ColorTarget) -> Vec<Effect> {
    let range = core.text_range.clone();
    commit_item_preview_with(core, item_id, |node| {
        let color = if target == ColorTarget::TextColor {
            edit::summarize_range(node, range).color
        } else {
            edit::color_for_target(node, target)
        };
        Edit::Color(target, color)
    })
}

fn commit_item_preview_highlight(core: &mut Core, item_id: &str) -> Vec<Effect> {
    let range = core.text_range.clone();
    commit_item_preview_with(core, item_id, |node| {
        Edit::Highlight(edit::summarize_range(node, range).highlight)
    })
}

fn run_more(core: &mut Core, item: &BoardNode, action: Action) -> Vec<Effect> {
    if item.locked {
        return Vec::new();
    }
    let closed = close_popover(core);
    let state = core.ui_state(false, false);
    let mut effects = core.dispatch(Event::Run(action), &state);
    if closed {
        push_view(&mut effects);
    }
    effects
}

fn apply_edit(core: &mut Core, item_id: String, change: Edit) -> Vec<Effect> {
    let state = core.ui_state(false, false);
    core.dispatch(Event::Edit(vec![item_id], change), &state)
}

fn apply_edits(core: &mut Core, item_ids: Vec<String>, change: Edit) -> Vec<Effect> {
    let state = core.ui_state(false, false);
    core.dispatch(Event::Edit(item_ids, change), &state)
}

fn apply_tool_edit(core: &mut Core, change: Edit) -> Vec<Effect> {
    let state = core.ui_state(false, false);
    core.dispatch(Event::Edit(Vec::new(), change), &state)
}

fn toggle_popover(core: &mut Core, id: &str) -> Vec<Effect> {
    if core.popover.as_deref() == Some(id) {
        core.popover = None;
    } else {
        core.popover = Some(id.into());
    }
    vec![Effect::View]
}

fn close_popover(core: &mut Core) -> bool {
    core.popover.take().is_some()
}

fn push_view(effects: &mut Vec<Effect>) {
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
}

fn icon_button(id: &str, icon: &str, tooltip: &str, selected: bool, disabled: bool) -> Node {
    Node::leaf(
        id,
        Widget::IconButton {
            icon: icon.into(),
            tooltip: tooltip.into(),
            selected,
            disabled,
        },
    )
}

fn palette_choices() -> Vec<Choice> {
    PALETTE
        .into_iter()
        .map(|hex| Choice { value: hex.to_ascii_lowercase(), label: hex.into(), icon: None })
        .collect()
}

fn highlight_choices() -> Vec<Choice> {
    HIGHLIGHTS
        .into_iter()
        .map(|(hex, label)| Choice { value: hex.into(), label: tr_str(label).into_owned(), icon: None })
        .collect()
}

fn align_choices() -> Vec<Choice> {
    [
        ("0", tr("Align left"), "text-align-left.svg"),
        ("1", tr("Align centre"), "text-align-center.svg"),
        ("2", tr("Align right"), "text-align-right.svg"),
        ("3", tr("Justify"), "text-align-justify.svg"),
    ]
    .into_iter()
    .map(|(value, label, icon)| Choice {
        value: value.into(),
        label: label.into_owned(),
        icon: Some(icon.into()),
    })
    .collect()
}

fn align_label(align: u8) -> Cow<'static, str> {
    match align {
        1 => tr("Align centre"),
        2 => tr("Align right"),
        3 => tr("Justify"),
        _ => tr("Align left"),
    }
}

fn parse_align(raw: &str) -> Option<u8> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "left" => Some(0),
        "1" | "center" => Some(1),
        "2" | "right" => Some(2),
        "3" | "justify" => Some(3),
        _ => None,
    }
}

fn align_icon(align: u8) -> &'static str {
    match align {
        1 => "text-align-center.svg",
        2 => "text-align-right.svg",
        3 => "text-align-justify.svg",
        _ => "text-align-left.svg",
    }
}

fn format_size(size: f64) -> String {
    let rounded = (size * 100.).round() / 100.;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{}", rounded.round() as i64)
    } else {
        format!("{rounded}")
    }
}

fn color_key(target: ColorTarget) -> &'static str {
    match target {
        ColorTarget::TextColor => "text",
        ColorTarget::BoxFill => "box",
        ColorTarget::ShapeFill => "fill",
        ColorTarget::SwatchFill => "swatch",
        ColorTarget::TableFill => "table",
        ColorTarget::StrokeColor => "stroke",
    }
}

fn target_for_key(key: &str) -> Option<ColorTarget> {
    match key {
        "text" => Some(ColorTarget::TextColor),
        "box" => Some(ColorTarget::BoxFill),
        "fill" | "shape" | "tag" => Some(ColorTarget::ShapeFill),
        "swatch" => Some(ColorTarget::SwatchFill),
        "table" => Some(ColorTarget::TableFill),
        "stroke" => Some(ColorTarget::StrokeColor),
        _ => None,
    }
}

fn target_allowed(kind: Kind, target: ColorTarget) -> bool {
    match target {
        ColorTarget::TextColor => is_text(kind),
        ColorTarget::BoxFill => matches!(kind, Kind::Text | Kind::Note),
        ColorTarget::ShapeFill => matches!(kind, Kind::Rectangle | Kind::Ellipse | Kind::Chip),
        ColorTarget::SwatchFill => matches!(kind, Kind::Swatch),
        ColorTarget::TableFill => matches!(kind, Kind::Table),
        ColorTarget::StrokeColor => {
            matches!(kind, Kind::Rectangle | Kind::Ellipse | Kind::Path | Kind::Connector)
        }
    }
}

fn is_text(kind: Kind) -> bool {
    matches!(kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse)
}

fn is_media(kind: Kind) -> bool {
    matches!(kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Embed)
}

fn can_attach_link(kind: Kind) -> bool {
    is_media(kind) || matches!(kind, Kind::Text | Kind::Note)
}

fn parse_line_height(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    let val = if let Some(pct) = trimmed.strip_suffix('%') {
        pct.trim().parse::<f64>().ok()? / 100.
    } else {
        trimmed.trim_end_matches(['x', 'X']).trim().parse::<f64>().ok()?
    };
    (val.is_finite() && val >= 0.).then_some(val)
}

fn parse_px(raw: &str) -> Option<f64> {
    let val = raw.trim().trim_end_matches("px").trim().parse::<f64>().ok()?;
    (val.is_finite() && val >= 0.).then_some(val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::tool::{self, PenStyle, PenWidth, Tool};
    use crate::ui::Panel;
    use crate::Store;
    use ref_editor::{Cell, Table};

    struct NullStore;

    impl Store for NullStore {
        fn read(&self, _name: &str) -> Option<Vec<u8>> {
            None
        }

        fn write(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn crop_mode_requires_single_unlocked_media_and_exits_via_escape_or_toggle() {
        let mut core = core_with(make_item(Tool::Rectangle, "shape"));
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(!core.cropping());
        let mut image = make_item(Tool::Rectangle, "image"); image.kind = Kind::Image;
        let mut core = core_with(image);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(core.cropping());
        let crop_tree = core.panel(Panel::Selection).unwrap();
        assert!(crop_tree.find("sel:crop:done").is_none());
        core.dispatch(Event::Key(crate::keys::Chord {
            key: "escape".into(),
            cmd: false,
            ctrl: false,
            alt: false,
            shift: false,
        }), &state);
        assert!(!core.cropping());
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(core.cropping());
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(!core.cropping());
    }

    #[test]
    fn row_layout_uses_equal_visible_gaps_and_is_undoable() {
        let mut nodes = Vec::new();
        for i in 0..4 {
            let mut n = make_item(Tool::Rectangle, &format!("item-{i}"));
            n.x = i as f64 * 400.; n.y = i as f64 * 40.; n.width = 100.; n.height = 80.; nodes.push(n);
        }
        let mut core = core_with(nodes[0].clone());
        core.board = Some(Board::from_items("Board", nodes.clone(), 1).unwrap());
        core.selection = nodes.iter().map(|n| n.id.clone()).collect();
        core.camera.zoom = 0.64;
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Selection, "sel:arrange:row".into(), Value::Click), &state);
        let board = core.board().unwrap();
        for i in 1..4 {
            let previous = board.get(&format!("item-{}", i-1)).unwrap();
            let next = board.get(&format!("item-{i}")).unwrap();
            assert!(((next.x - previous.x - previous.width) - 10.).abs() < 1e-9);
            assert_eq!(next.y, previous.y);
        }
        assert_eq!(core.selection_gaps().len(), 3);
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        for n in nodes { assert_eq!(core.board().unwrap().get(&n.id), Some(&n)); }
    }

    fn core_with(item: BoardNode) -> Core {
        let id = item.id.clone();
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![item], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec![id];
        core
    }

    fn make_item(tool: Tool, id: &str) -> BoardNode {
        let mut item = tool::place(tool, [200., 200.], 1., 0).unwrap();
        item.id = id.into();
        item
    }

    fn send(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Selection, id.into(), value), &state)
    }

    #[test]
    fn screen_colour_sampler_applies_once_and_cancel_or_stale_response_do_nothing() {
        let mut item = make_item(Tool::Swatch, "swatch");
        item.fill = "#123456".into();
        let mut core = core_with(item);
        assert!(core.panel(Panel::Selection).unwrap().find("sel:swatch:sample").is_some());
        let pick = |core: &mut Core| {
            send(core, "sel:color:swatch:sample", Value::Click).into_iter().find_map(|effect| match effect {
                Effect::PickScreenColor { request } => Some(request),
                _ => None,
            }).expect("the shell is asked to pick a screen colour")
        };
        let request = pick(&mut core);
        core.dispatch(Event::ScreenColor { request, rgba: Some([0xab, 0xcd, 0xef, 255]) }, &Default::default());
        assert_eq!(core.board().unwrap().get("swatch").unwrap().fill, "#abcdef");
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().get("swatch").unwrap().fill, "#123456");
        let old = pick(&mut core);
        assert!(send(&mut core, "sel:color:swatch:sample", Value::Click).is_empty());
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &Default::default());
        core.dispatch(Event::ScreenColor { request: old, rgba: None }, &Default::default());
        let current = pick(&mut core);
        core.dispatch(Event::ScreenColor { request: old, rgba: Some([1, 2, 3, 255]) }, &Default::default());
        core.dispatch(Event::ScreenColor { request: current, rgba: None }, &Default::default());
        assert_eq!(core.board().unwrap().get("swatch").unwrap().fill, "#123456");
    }

    #[test]
    fn screen_colour_sampler_falls_back_to_canvas_and_restores_tool() {
        let mut item = make_item(Tool::Swatch, "swatch");
        item.fill = "#123456".into();
        let mut core = core_with(item);
        let request = send(&mut core, "sel:swatch:sample", Value::Click).into_iter().find_map(|effect| match effect {
            Effect::PickScreenColor { request } => Some(request),
            _ => None,
        }).unwrap();
        core.dispatch(Event::ScreenColorUnavailable { request }, &Default::default());
        assert_eq!(core.tool(), Tool::Eyedropper);
        assert!(core.dispatch(Event::Pixel([0, 0, 0, 0]), &Default::default()).is_empty());
        assert_eq!(core.tool(), Tool::Eyedropper);
        core.dispatch(Event::Pixel([16, 32, 48, 255]), &Default::default());
        assert_eq!(core.board().unwrap().get("swatch").unwrap().fill, "#102030");
        assert_eq!(core.tool(), Tool::Select);
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().get("swatch").unwrap().fill, "#123456");

        let request = send(&mut core, "sel:swatch:sample", Value::Click).into_iter().find_map(|effect| match effect {
            Effect::PickScreenColor { request } => Some(request),
            _ => None,
        }).unwrap();
        core.dispatch(Event::ScreenColorUnavailable { request }, &Default::default());
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &Default::default());
        assert_eq!(core.tool(), Tool::Select);
        core.dispatch(Event::ScreenColor { request, rgba: Some([1, 2, 3, 255]) }, &Default::default());
        assert_eq!(core.board().unwrap().get("swatch").unwrap().fill, "#123456");
    }

    #[test]
    fn changing_tag_shape_fits_the_label_and_undoes_width_with_shape() {
        for (key, shape, height) in [("dot", TagShape::Dot, 56.), ("flag", TagShape::Flag, 56.), ("flag", TagShape::Flag, 500.)] {
            let mut tag = make_item(Tool::Chip, "tag");
            tag.text = "Quarterly review".into();
            tag.height = height;
            let label_width = crate::text::measure_tag(&tag.text, &crate::text::tag_run(&tag));
            let [left, right] = crate::text::tag_insets(&tag);
            tag.width = label_width + left + right + 1.;
            let mut core = core_with(tag.clone());

            send(&mut core, &format!("sel:tag-shape:{key}"), Value::Click);
            let saved = core.board().unwrap().committed("tag").unwrap();
            let [left, right] = crate::text::tag_insets(saved);
            assert_eq!(saved.tag_shape, shape);
            assert!(saved.width > tag.width);
            assert!(saved.width - left - right >= label_width);

            core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
            let board = core.board().unwrap();
            assert_eq!(board.committed("tag"), Some(&tag));
            assert!(!board.can_undo());
        }
    }

    #[test]
    fn tag_colour_uses_the_shared_screen_sampler() {
        let mut tag = make_item(Tool::Chip, "tag");
        tag.fill = "#123456".into();
        let mut core = core_with(tag);
        let request = send(&mut core, "sel:color:tag:sample", Value::Click).into_iter().find_map(|effect| match effect {
            Effect::PickScreenColor { request } => Some(request),
            _ => None,
        }).unwrap();
        core.dispatch(Event::ScreenColor { request, rgba: Some([10, 20, 30, 255]) }, &Default::default());
        assert_eq!(core.board().unwrap().get("tag").unwrap().fill, "#0a141e");
        core.dispatch(Event::Run(Action::Undo), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().get("tag").unwrap().fill, "#123456");
    }

    fn grip_kind_ids(tree: &Node) -> Vec<String> {
        tree.children.iter().map(|c| c.id.clone()).collect()
    }

    #[test]
    fn only_the_tool_options_bar_has_a_grip() {
        let mut tools = Core::new(Box::new(NullStore), 1);
        tools.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        let state = tools.ui_state(false, false);
        tools.dispatch(Event::Run(Action::Tool(Tool::Draw)), &state);
        let first = tools.panel(Panel::Selection).unwrap().children[0].clone();
        assert_eq!(first.id, crate::bars::GRIP_ID);
        assert!(matches!(&first.widget, Widget::DragHandle { tooltip } if tooltip == "Drag to move"));
        // Bars that follow a selection (crop, group, text, item) have no grip.
        let mut image = make_item(Tool::Rectangle, "image");
        image.kind = Kind::Image;
        let mut crop = core_with(image);
        crop.crop_mode = true;
        let (a, b) = (make_item(Tool::Rectangle, "a"), make_item(Tool::Rectangle, "b"));
        let mut multi = core_with(a.clone());
        multi.board = Some(Board::from_items("Board", vec![a, b], 1).unwrap());
        multi.selection = vec!["a".into(), "b".into()];
        let mut text = core_with(make_item(Tool::Text, "t"));
        // The web keeps a grip on every floating selection bar.
        for (what, core) in [("crop", &crop), ("group", &multi), ("text", &text)] {
            assert!(core.panel(Panel::Selection).unwrap().find(crate::bars::GRIP_ID).is_some(), "web {what}");
        }
        for core in [&mut crop, &mut multi, &mut text] {
            core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        }
        for (what, core) in [("crop", &crop), ("group", &multi), ("text", &text)] {
            let tree = core.panel(Panel::Selection);
            assert!(tree.is_none_or(|tree| tree.find(crate::bars::GRIP_ID).is_none()), "{what}");
        }
        // The phone style bar is a sheet, not a floating bar.
        let mut phone = core_with(make_item(Tool::Rectangle, "r"));
        phone.compact = true;
        assert!(phone.panel(Panel::Selection).unwrap().find(crate::bars::GRIP_ID).is_none());
    }

    #[test]
    fn tool_options_bar_keeps_its_structure_across_option_changes() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Tool(Tool::Draw)), &state);
        let before = grip_kind_ids(&core.panel(Panel::Selection).unwrap());
        let arrow = |core: &Core| {
            let tree = core.panel(Panel::Selection).unwrap();
            match &tree.find("sel:line:popover").unwrap().widget {
                Widget::Popover { trigger, .. } => match &trigger.widget {
                    Widget::StrokeButton { arrow, .. } => arrow.clone(),
                    other => panic!("trigger {other:?}"),
                },
                other => panic!("popover {other:?}"),
            }
        };
        let none = arrow(&core);
        assert!(!none.is_empty(), "the arrow slot is reserved while the line has no arrows");
        for id in ["sel:line:width:1", "sel:line:width:9", "sel:line:style:dashed", "sel:line:heads:both"] {
            send(&mut core, id, Value::Click);
            assert_eq!(grip_kind_ids(&core.panel(Panel::Selection).unwrap()), before, "{id} changed the bar's parts");
        }
        assert_ne!(arrow(&core), none, "arrow glyph changes inside the same slot");
    }

    #[test]
    fn grip_drags_clamps_and_resets_per_bar_kind() {
        let window = [1440., 900.];
        let bar = [360., 40.];
        let grip = crate::bars::GRIP_ID;
        // Tool Options Bar.
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ShapeTool(ShapeTool::RoundedRect)), &state);
        let (home, _) = toolbar_position(&core, bar, window).unwrap();
        send(&mut core, grip, Value::Point(200., 300.));
        assert_eq!(toolbar_position(&core, bar, window).unwrap().0, [200., 300.]);
        // Clamped inside the window, also after the window shrinks.
        send(&mut core, grip, Value::Point(9000., -50.));
        let (far, _) = toolbar_position(&core, bar, window).unwrap();
        assert_eq!(far, [window[0] - theme::SPACE_8 - bar[0], theme::SPACE_8]);
        let (small, _) = toolbar_position(&core, bar, [500., 400.]).unwrap();
        assert!(small[0] + bar[0] <= 500. - theme::SPACE_8 + 0.01);
        send(&mut core, grip, Value::DoubleClick);
        assert_eq!(toolbar_position(&core, bar, window).unwrap().0, home);

        // Web: the selection bar moves with its grip and a double-click puts it back on its item.
        let mut item = make_item(Tool::Rectangle, "r");
        item.x = 300.; item.y = 400.;
        let mut web = core_with(item.clone());
        let (follow, _) = toolbar_position(&web, bar, window).unwrap();
        send(&mut web, grip, Value::Point(240., 320.));
        assert_eq!(toolbar_position(&web, bar, window).unwrap().0, [240., 320.]);
        send(&mut web, grip, Value::DoubleClick);
        assert_eq!(toolbar_position(&web, bar, window).unwrap().0, follow);

        // Desktop: a selection bar cannot be moved: grip events are ignored and it keeps following its item.
        let mut core = core_with(item);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        let (a, _) = toolbar_position(&core, bar, window).unwrap();
        send(&mut core, grip, Value::Point(100., 120.));
        assert_eq!(toolbar_position(&core, bar, window).unwrap().0, a);
        assert!(core.bar_places.get(crate::bars::BarKind::ToolOptions).is_none());
        core.camera.x += 80.;
        assert_ne!(toolbar_position(&core, bar, window).unwrap().0, a, "the bar follows its item");
    }

    #[test]
    fn bar_keeps_the_same_offset_to_its_selection_under_camera_pans() {
        let window = [1440., 900.];
        let bar = [320., 38.];
        let mut item = make_item(Tool::Rectangle, "r");
        item.x = 300.; item.y = 400.;
        let mut core = core_with(item);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        // Fractional pans (a trackpad) must never nudge the bar by a pixel relative to the selection.
        let mut offsets = Vec::new();
        for step in 0..40 {
            core.camera.x = 10. + f64::from(step) * 0.37;
            core.camera.y = 5. + f64::from(step) * 0.61;
            let (at, _) = toolbar_position(&core, bar, window).unwrap();
            let (sel, lift) = selection_anchor(&core).unwrap();
            assert_eq!(at[0].fract(), 0., "x is pixel-snapped");
            assert_eq!(at[1].fract(), 0., "y is pixel-snapped");
            offsets.push([at[0] - sel[0].round(), at[1] - (sel[1].round() - lift.round())]);
        }
        assert!(offsets.windows(2).all(|w| w[0] == w[1]), "{offsets:?}");
    }

    #[test]
    fn flip_below_uses_hysteresis_so_a_graze_does_not_toggle() {
        let area = [0., 0., 1000., 800.];
        let size = [320., 38.];
        let need = size[1] + theme::SELECTION_TOOL_GAP;
        // Selection top `need + x`: room above is x.
        let side = |x: f32, prev| bar_side(need + x, need + x + 100., 0., size[1], area, prev);
        assert_eq!(side(-4., Some(BarSide::Above)), BarSide::Above, "inside the band keeps above");
        assert_eq!(side(-BAR_FLIP_BAND - 4., Some(BarSide::Above)), BarSide::Below, "real overflow flips");
        assert_eq!(side(4., Some(BarSide::Below)), BarSide::Below, "inside the band keeps below");
        assert_eq!(side(BAR_FLIP_BAND + 4., Some(BarSide::Below)), BarSide::Above, "real room flips back");
        assert_eq!(side(-4., None), BarSide::Below, "no history: strict rule");
    }

    #[test]
    fn grip_input_never_reaches_the_canvas() {
        let mut core = core_with(make_item(Tool::Rectangle, "r"));
        let (board, selection) = (core.board().unwrap().get("r").cloned(), core.selection().to_vec());
        for value in [Value::Point(10., 10.), Value::Click, Value::DoubleClick] {
            let effects = send(&mut core, crate::bars::GRIP_ID, value);
            assert!(effects.iter().all(|e| matches!(e, Effect::View)), "{effects:?}");
        }
        assert!(core.board().unwrap().get("r").cloned() == board);
        assert_eq!(core.selection(), selection.as_slice());
    }

    #[test]
    fn font_step_rules() {
        let mut note = make_item(Tool::Note, "n1");
        note.font_size = 12.;
        let mut core = core_with(note);

        for expected in [13., 14., 16., 18.] {
            send(&mut core, "sel:font-size", Value::Number(1.));
            assert_eq!(core.board().unwrap().get("n1").unwrap().font_size, expected);
        }
        for expected in [16., 14., 13., 12.] {
            send(&mut core, "sel:font-size", Value::Number(-1.));
            assert_eq!(core.board().unwrap().get("n1").unwrap().font_size, expected);
        }

        send(&mut core, "sel:font-size", Value::Text("0".into()));
        assert_eq!(core.board().unwrap().get("n1").unwrap().font_size, 1.);
        let tree = core.panel(Panel::Selection).unwrap();
        let Widget::Stepper { value, can_decrease, can_increase, .. } =
            &tree.find("sel:font-size").unwrap().widget
        else {
            panic!("expected stepper");
        };
        assert_eq!(value, "1");
        assert!(!can_decrease);
        assert!(*can_increase);

        send(&mut core, "sel:font-size", Value::Text("9999".into()));
        assert_eq!(core.board().unwrap().get("n1").unwrap().font_size, 4096.);
        let tree = core.panel(Panel::Selection).unwrap();
        let Widget::Stepper { can_decrease, can_increase, .. } =
            &tree.find("sel:font-size").unwrap().widget
        else {
            panic!("expected stepper");
        };
        assert!(*can_decrease);
        assert!(!can_increase);
    }

    #[test]
    fn table_limits() {
        let mut tbl = make_item(Tool::Table, "t1");
        tbl.font_size = 16.;
        tbl.table = Some(Table {
            columns: vec![180., 180.],
            heights: vec![48., 48.],
            rows: vec![vec![Cell { text: String::new(), fill: None }; 2]; 2],
            header_row: false,
            header_col: false,
        });
        let mut core = core_with(tbl);

        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:table:del-row").unwrap().widget,
            Widget::IconButton { disabled: false, .. }
        ));
        assert!(matches!(
            tree.find("sel:table:del-col").unwrap().widget,
            Widget::IconButton { disabled: false, .. }
        ));

        send(&mut core, "sel:table:del-row", Value::Click);
        assert_eq!(core.board().unwrap().get("t1").unwrap().table.as_ref().unwrap().rows.len(), 1);
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:table:del-row").unwrap().widget,
            Widget::IconButton { disabled: true, .. }
        ));
        assert!(send(&mut core, "sel:table:del-row", Value::Click).is_empty());

        send(&mut core, "sel:table:del-col", Value::Click);
        assert_eq!(core.board().unwrap().get("t1").unwrap().table.as_ref().unwrap().columns.len(), 1);
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:table:del-col").unwrap().widget,
            Widget::IconButton { disabled: true, .. }
        ));
        assert!(send(&mut core, "sel:table:del-col", Value::Click).is_empty());

        send(&mut core, "sel:font-size", Value::Text("4".into()));
        assert_eq!(core.board().unwrap().get("t1").unwrap().font_size, 8.);
        assert!(send(&mut core, "sel:font-size", Value::Number(-1.)).is_empty());
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:font-size").unwrap().widget,
            Widget::Stepper { can_decrease: false, can_increase: true, .. }
        ));

        send(&mut core, "sel:font-size", Value::Text("200".into()));
        assert_eq!(core.board().unwrap().get("t1").unwrap().font_size, 96.);
        assert!(send(&mut core, "sel:font-size", Value::Number(1.)).is_empty());
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:font-size").unwrap().widget,
            Widget::Stepper { can_decrease: true, can_increase: false, .. }
        ));
    }

    #[test]
    fn locked_selection_is_read_only() {
        let mut note = make_item(Tool::Note, "n1");
        note.locked = true;
        let before = note.clone();
        let mut core = core_with(note);

        let tree = core.panel(Panel::Selection).unwrap();
        for id in [
            "sel:bold",
            "sel:italic",
            "sel:underline",
            "sel:bullets",
            "sel:numbered",
            "sel:align",
            "sel:highlight:trigger",
            "sel:typography:trigger",
        ] {
            assert!(
                matches!(tree.find(id).unwrap().widget, Widget::IconButton { disabled: true, .. }),
                "{id} should be disabled"
            );
        }
        for id in ["sel:color:text:trigger", "sel:color:box:trigger"] {
            assert!(
                matches!(tree.find(id).unwrap().widget, Widget::SwatchButton { disabled: true, .. }),
                "{id} should be disabled"
            );
        }
        for id in [
            "sel:strike",
            "sel:reset-style",
            "sel:more:duplicate",
            "sel:more:front",
            "sel:more:back",
            "sel:more:delete",
        ] {
            assert!(
                matches!(tree.find(id).unwrap().widget, Widget::Button { disabled: true, .. }),
                "{id} should be disabled"
            );
        }
        assert!(matches!(
            tree.find("sel:font-size").unwrap().widget,
            Widget::Stepper { can_decrease: false, can_increase: false, .. }
        ));
        assert!(matches!(
            tree.find("sel:lock").unwrap().widget,
            Widget::IconButton { selected: true, disabled: false, .. }
        ));

        for (id, value) in [
            ("sel:bold", Value::Click),
            ("sel:font-size", Value::Number(1.)),
            ("sel:font-size", Value::Text("40".into())),
            ("sel:color:text:popover", Value::Click),
            ("sel:color:text", Value::Text("#ff6b6b".into())),
            ("sel:highlight:popover", Value::Click),
            ("sel:highlight", Value::Text("#ffd64f".into())),
            ("sel:align", Value::Click),
            ("sel:more:delete", Value::Click),
        ] {
            assert!(send(&mut core, id, value).is_empty(), "{id} should do nothing while locked");
        }
        assert!(core.popover.is_none());
        assert_eq!(core.board().unwrap().get("n1").unwrap(), &before);
        assert!(!core.board().unwrap().can_undo());

        send(&mut core, "sel:lock", Value::Click);
        assert!(!core.board().unwrap().get("n1").unwrap().locked);
    }

    #[test]
    fn highlight_picker_has_the_text_colour_picker_layout() {
        fn shape(n: &Node, out: &mut Vec<String>) {
            out.push(match &n.widget {
                Widget::Colors { swatches, clearable, hex_input, spectrum, label, .. } => {
                    format!("Colors {swatches:?} {clearable} {hex_input} {} {label:?}", spectrum.is_some())
                }
                other => format!("{other:?}").split([' ', '{', '(']).next().unwrap_or("").to_owned(),
            });
            n.children.iter().for_each(|c| shape(c, out));
        }
        let mut note = make_item(Tool::Text, "n1");
        note.text = "Hello".into();
        let mut core = core_with(note);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        let tree = core.panel(Panel::Selection).unwrap();
        let panel = |id: &str| {
            let mut out = Vec::new();
            shape(tree.find(id).unwrap(), &mut out);
            out
        };
        let (colour, highlight) = (panel("sel:color:text:panel"), panel("sel:highlight:panel"));
        assert!(colour.iter().any(|s| s.starts_with("Colors") && s.contains("#f6f1e9")));
        assert_eq!(colour, highlight);
        let title = |id: &str| match &tree.find(id).unwrap().widget {
            Widget::Text { text, .. } => text.clone(),
            _ => panic!("{id} is not text"),
        };
        assert_ne!(title("sel:color:text:title"), title("sel:highlight:title"));
    }

    #[test]
    fn font_family_combo_resolves_typed_text_to_the_first_match() {
        let fonts: Vec<Choice> = ["Arial", "Open Sans", "Source Sans Pro", "Sans Forgetica"]
            .iter()
            .map(|n| Choice { value: (*n).into(), label: (*n).into(), icon: None })
            .collect();
        assert_eq!(pick_font_family("open sans", &fonts).as_deref(), Some("Open Sans"));
        assert_eq!(pick_font_family("san", &fonts).as_deref(), Some("Sans Forgetica"), "prefix beats contains");
        assert_eq!(pick_font_family("sans", &fonts).as_deref(), Some("Sans Forgetica"));
        assert_eq!(pick_font_family("ource", &fonts).as_deref(), Some("Source Sans Pro"));
        assert_eq!(pick_font_family("  ", &fonts), None);
        assert_eq!(pick_font_family("zzz", &fonts), None);
        let names: Vec<String> = filter_font_choices("SANS", &fonts).into_iter().map(|c| c.value).collect();
        assert_eq!(names, ["Open Sans", "Source Sans Pro", "Sans Forgetica"]);
        assert_eq!(filter_font_choices("", &fonts).len(), 4);
    }

    #[test]
    fn colour_popover_applies_and_closes() {
        let rect = make_item(Tool::Rectangle, "r1");
        let mut core = core_with(rect);

        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:color:fill:popover").unwrap().widget,
            Widget::Popover { open: false, .. }
        ));

        let open_effects = send(&mut core, "sel:color:fill:popover", Value::Click);
        assert_eq!(open_effects, vec![Effect::View]);
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:color:fill:popover").unwrap().widget,
            Widget::Popover { open: true, .. }
        ));

        let apply_effects = send(&mut core, "sel:color:fill", Value::Text("#FF6B6B".into()));
        assert!(apply_effects.contains(&Effect::View));
        assert!(apply_effects.contains(&Effect::Items {
            changed: vec!["r1".into()],
            deleted: Vec::new(),
        }));
        assert_eq!(core.board().unwrap().get("r1").unwrap().fill, "#ff6b6b");
        assert!(core.popover.is_none());
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:color:fill:popover").unwrap().widget,
            Widget::Popover { open: false, .. }
        ));

        send(&mut core, "sel:color:fill:trigger", Value::Click);
        assert_eq!(core.popover.as_deref(), Some("sel:color:fill:popover"));
        send(&mut core, "sel:color:fill", Value::Text(String::new()));
        assert_eq!(core.board().unwrap().get("r1").unwrap().fill, "transparent");
        assert!(core.popover.is_none());
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            &tree.find("sel:color:fill").unwrap().widget,
            Widget::Colors { value, clearable: true, hex_input: true, .. } if value.is_empty()
        ));
    }

    #[test]
    fn popover_opens_away_from_item_and_bar() {
        use PopoverSide::{Above, Below};
        let (win, gap) = ([1440., 900.], 6.);
        let bar = [400., 400., 600., 44.];
        let side = |bx: f32, item: [f32; 4], size: [f32; 2], win: [f32; 2], bar: [f32; 4]| popover_side(bar, bx, item, size, win, gap);
        // Item below the bar: open above it; item above the bar: open below it.
        assert_eq!(side(400., [500., 500., 200., 100.], [300., 250.], win, bar), Above);
        assert_eq!(side(400., [500., 200., 200., 100.], [300., 250.], win, bar), Below);
        // Preferred side has no room: take the other one when it is clear of the item.
        assert_eq!(side(400., [500., 400., 200., 100.], [300., 250.], win, [400., 40., 600., 44.]), Below);
        // Window too small for either side to clear the bar: tie on the bar, tie on the item, keep preferred.
        let (bar2, item2) = ([300., 260., 600., 44.], [320., 314., 200., 51.]);
        assert_eq!(side(300., item2, [248., 560.], [1440., 800.], bar2), Above);
        // Item below the bar: Above clamps onto the bar, so Below (clear of bar and item) wins.
        assert_eq!(side(300., item2, [248., 420.], [1440., 900.], bar2), Below);
        // Item above the bar and no room below: open above.
        assert_eq!(side(300., [320., 100., 200., 51.], [248., 420.], [1440., 560.], [300., 400., 600., 44.]), Above);
        // Small window: whichever side wins never covers the bar when one side can avoid it.
        let r = |s| match s { Above => 0., Below => 1. };
        assert_eq!(r(side(300., [320., 150., 200., 40.], [248., 150.], [1440., 400.], [300., 200., 600., 44.])), 1.);
        // Button near the right window edge: x is clamped, so the horizontal item overlap is judged there.
        assert_eq!(side(1400., [1250., 500., 190., 100.], [248., 300.], win, [800., 400., 640., 44.]), Above);
        assert_eq!(side(1400., [1250., 200., 190., 100.], [248., 300.], win, [800., 400., 640., 44.]), Below);
    }

    #[test]
    fn adjust_popover_places_beside_image_when_above_and_below_are_too_tight() {
        use PopoverSide::Below;
        let gap = 6.;
        let width = ADJUST_POPOVER_WIDTH + 2. * theme::BORDER_W;
        let pref_h = ADJUST_POPOVER_PREFERRED_HEIGHT;

        // 23-markup-adjust geometry: 1440x900 window, bar at top, hero image right under the bar.
        let window = [1440., 900.];
        let bar = [330., 66., 780., 40.];
        let item = [454., 173., 536., 314.];
        let layout = adjust_popover_layout(bar, 835., item, width, pref_h, window, gap);
        assert_eq!(layout.side, None, "must move beside the image instead of collapsing into the 60 px gap");
        assert!(layout.max_height >= ADJUST_POPOVER_MIN_HEIGHT);
        assert!(layout.max_height >= pref_h, "full height fits below the bar beside the image");
        // Must not overlap the image or the bar.
        let pop = [layout.pos[0], layout.pos[1], width, pref_h.min(layout.max_height)];
        let overlaps = |a: [f32; 4], b: [f32; 4]| {
            (a[0] + a[2]).min(b[0] + b[2]) > a[0].max(b[0])
                && (a[1] + a[3]).min(b[1] + b[3]) > a[1].max(b[1])
        };
        assert!(!overlaps(pop, item), "popover {pop:?} must stay clear of image {item:?}");
        assert!(!overlaps(pop, bar), "popover {pop:?} must stay clear of bar {bar:?}");

        // Image closer to left edge -> places on the right side (side with more room).
        let item_left = [200., 173., 500., 314.];
        let layout_right = adjust_popover_layout(bar, 500., item_left, width, pref_h, window, gap);
        assert_eq!(layout_right.side, None);
        assert!(layout_right.pos[0] >= item_left[0] + item_left[2] + gap);
        assert!(layout_right.max_height >= pref_h);

        // Short window where neither above nor below bar fits min_h: still never collapses below min_h.
        let short_window = [1440., 340.];
        let short_bar = [330., 150., 780., 40.];
        let short_item = [454., 200., 536., 120.];
        let short_layout = adjust_popover_layout(short_bar, 835., short_item, width, pref_h, short_window, gap);
        assert_eq!(short_layout.side, None);
        assert!(short_layout.max_height >= ADJUST_POPOVER_MIN_HEIGHT);

        // Wave C capture at 1280×800: trigger sits right of the small image with 443 px clear below.
        let window_c = [1280., 800.];
        let bar_c = [270., 303., 740., 40.];
        let item_c = [627., 383., 26., 34.];
        assert_eq!(adjust_popover_fit(bar_c, 753., item_c, 296., window_c, gap), (Some(Below), 443.));
    }

    #[test]
    fn focused_levels_handle_undoes_and_redoes_one_committed_drag() {
        let mut image = make_item(Tool::Rectangle, "img");
        image.kind = Kind::Image;
        let mut core = core_with(image);
        core.set_platform(crate::Platform::Windows);
        let handle = "sel:adjust:histogram:levels_black";
        send(&mut core, "sel:adjust", Value::Click);
        send(&mut core, handle, Value::Number(0.15));
        send(&mut core, handle, Value::Number(0.25));
        send(&mut core, handle, Value::Click);

        let mut press = |key: &str| {
            let state = core.ui_state(false, false);
            assert!(!core.dispatch(Event::UiKey {
                panel: Panel::Selection,
                id: handle.into(),
                chord: keys::parse(key).unwrap(),
                text: String::new(),
            }, &state).is_empty());
            assert_eq!(core.popover_id(), Some(ADJUST_POPOVER_ID));
            core.board().unwrap().get("img").unwrap().adjust
        };
        assert!(press("ctrl+z").is_none());
        assert_eq!(press("ctrl+shift+z").unwrap().levels_black, 0.25);
    }

    #[test]
    fn closing_adjust_popover_mid_drag_commits_the_preview_as_one_undo_step() {
        let mut image = make_item(Tool::Rectangle, "img");
        image.kind = Kind::Image;
        let mut core = core_with(image);
        send(&mut core, "sel:adjust", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:adjust:popover"));
        send(&mut core, "sel:adjust:exposure", Value::Number(0.4));
        assert!(!core.board().unwrap().can_undo(), "a live drag is not history");
        assert_eq!(core.board().unwrap().get("img").unwrap().adjust.unwrap().exposure, 0.4);
        // The trigger click closes the panel before the pointer release arrives.
        send(&mut core, "sel:adjust", Value::Click);
        assert_eq!(core.popover_id(), None);
        assert!(core.board().unwrap().can_undo(), "closing mid-drag commits the preview");
        assert_eq!(core.board().unwrap().committed("img").unwrap().adjust.unwrap().exposure, 0.4);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert!(core.board().unwrap().get("img").unwrap().adjust.is_none(), "one undo removes the whole drag");
    }

    #[test]
    fn escape_while_dragging_adjust_slider_commits_instead_of_leaking_preview() {
        let mut image = make_item(Tool::Rectangle, "img");
        image.kind = Kind::Image;
        let mut core = core_with(image);
        send(&mut core, "sel:adjust", Value::Click);
        send(&mut core, "sel:adjust:exposure", Value::Number(-0.35));
        let escape = keys::Chord { key: "escape".into(), cmd: false, ctrl: false, alt: false, shift: false };
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(escape), &state);
        assert_eq!(core.popover_id(), None);
        assert!(core.board().unwrap().can_undo());
        assert_eq!(core.board().unwrap().committed("img").unwrap().adjust.unwrap().exposure, -0.35);
    }

    #[test]
    fn adjust_release_after_the_popover_already_closed_still_commits() {
        let mut image = make_item(Tool::Rectangle, "img");
        image.kind = Kind::Image;
        let mut core = core_with(image);
        send(&mut core, "sel:adjust", Value::Click);
        send(&mut core, "sel:adjust:exposure", Value::Number(0.3));
        // A shell that cleared the popover without dispatching a close still gets the release commit.
        core.popover = None;
        send(&mut core, "sel:adjust:exposure", Value::Click);
        assert!(core.board().unwrap().can_undo());
        assert_eq!(core.board().unwrap().committed("img").unwrap().adjust.unwrap().exposure, 0.3);
    }

    #[test]
    fn place_flips_below_and_clamps() {
        let area = [14., 64., 1412., 770.];
        let g = theme::SELECTION_TOOL_GAP;
        assert_eq!(place([400., 300., 200., 100.], 0., [300., 40.], area), [350., 300. - 40. - g]);
        // Label lift pushes the toolbar further above the item's top edge.
        assert_eq!(place([400., 300., 200., 100.], 25., [300., 40.], area), [350., 300. - 25. - 40. - g]);
        // No room above -> flips below.
        assert_eq!(place([400., 80., 200., 100.], 0., [300., 40.], area), [350., 180. + g]);
        // Horizontal clamp to left/right window margin.
        assert_eq!(place([10., 300., 40., 100.], 0., [300., 40.], area), [14., 300. - 40. - g]);
        assert_eq!(place([1350., 300., 80., 100.], 0., [300., 40.], area), [1126., 300. - 40. - g]);
        // Taller than viewport -> clamped to top safe edge, never under the top bar.
        assert_eq!(place([400., 50., 200., 900.], 0., [300., 40.], area), [350., 64.]);
    }

    #[test]
    fn font_size_list_checks_the_current_size_and_dispatches_the_choice() {
        let mut note = make_item(Tool::Text, "n1");
        note.font_size = 14.;
        let mut core = core_with(note);
        let stepper = |core: &Core| {
            let tree = core.panel(Panel::Selection).unwrap();
            let Widget::Stepper { value, options, .. } = &tree.find("sel:font-size").unwrap().widget else {
                panic!("font size is a stepper")
            };
            (value.clone(), options.clone())
        };
        let (value, options) = stepper(&core);
        let sizes: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
        assert_eq!(sizes, ["8", "10", "12", "14", "16", "18", "20", "24", "28", "32", "36", "48", "64", "72", "96", "128"]);
        assert_eq!(value, "14", "the checked row is the one equal to the number");
        // The widest preset fits the number cell, so the bar keeps its width.
        assert!(options.iter().all(|o| o.label.len() <= 3));
        send(&mut core, "sel:font-size", Value::Text("128".into()));
        assert_eq!(core.board().unwrap().get("n1").unwrap().font_size, 128.);
        let (value, after) = stepper(&core);
        assert_eq!(value, "128");
        assert_eq!(after, options, "the list never changes with the size");
        send(&mut core, "sel:font-size", Value::Number(-1.));
        assert_ne!(stepper(&core).0, "128", "the minus button still steps");
    }

    #[test]
    fn bar_below_the_item_stays_put_while_text_is_typed() {
        let (bar, window) = ([300., 40.], [1440., 900.]);
        let mut item = make_item(Tool::Text, "t");
        item.x = 400.;
        item.y = 40.;
        let mut core = core_with(item.clone());
        core.editing_text = true;
        let (first, area) = toolbar_position(&core, bar, window).unwrap();
        assert!(first[1] >= (item.y + item.height) as f32, "no room above: the bar is below the item");
        assert!(first[1] + bar[1] <= area[1] + area[3]);
        // Typing five more lines grows the item downward.
        let mut grown = item.clone();
        grown.height += 5. * 24.;
        core.board = Some(Board::from_items("Board", vec![grown], 1).unwrap());
        assert_eq!(toolbar_position(&core, bar, window).unwrap().0, first, "typing never moves the bar");
        // Zoom/pan or a window resize recompute it.
        core.camera.x += 60.;
        assert_ne!(toolbar_position(&core, bar, window).unwrap().0, first);
        // After the edit the bar follows the item again.
        core.editing_text = false;
        assert!(toolbar_position(&core, bar, window).unwrap().0[1] > first[1]);

        // Rotated text near the top: typing shifts the projected AABB top-left, but the pin uses
        // the stable item origin/rotation and stays steady; a new measured bar_size or explicit
        // resize releases the pin so controls never end up offscreen or detached.
        let mut rot = make_item(Tool::Text, "r");
        rot.x = 1200.;
        rot.y = 40.;
        rot.rotation = 30.;
        let mut core = core_with(rot.clone());
        core.editing_text = true;
        let (rot_first, rot_area) = toolbar_position(&core, [200., 40.], window).unwrap();
        assert!(rot_first[1] >= screen_box(&rot, core.camera)[1]);
        let mut rot_grown = rot.clone();
        rot_grown.height += 5. * 24.;
        assert_ne!(
            screen_box(&rot_grown, core.camera)[0],
            screen_box(&rot, core.camera)[0],
            "sanity: rotated AABB shifts when height grows"
        );
        core.board = Some(Board::from_items("Board", vec![rot_grown.clone()], 1).unwrap());
        assert_eq!(
            toolbar_position(&core, [200., 40.], window).unwrap().0,
            rot_first,
            "typing in rotated text keeps the pin"
        );
        // Newly measured wider toolbar invalidates the pin and clamps inside the safe area.
        let (wider, _) = toolbar_position(&core, [520., 40.], window).unwrap();
        assert_ne!(wider[0], rot_first[0]);
        assert!(wider[0] + 520. <= rot_area[0] + rot_area[2] + 0.5);
        // Explicit resize (wrap box changes) releases the pin even with the same bar_size.
        let mut rot_resized = rot_grown;
        rot_resized.text_box = Some([360., 80.]);
        rot_resized.width = 360.;
        rot_resized.height = 180.;
        core.board = Some(Board::from_items("Board", vec![rot_resized], 1).unwrap());
        assert_ne!(toolbar_position(&core, [520., 40.], window).unwrap().0, wider);
    }

    #[test]
    fn place_above_does_not_move_when_text_grows_downward() {
        let area = [14., 64., 1412., 770.];
        let bar = [300., 40.];
        let initial = place([400., 300., 200., 40.], 0., bar, area);
        assert_eq!(initial, place([400., 300., 200., 200.], 0., bar, area));
    }

    #[test]
    fn place_left_aligned_aligns_left_and_shifts_at_right_edge_with_above_below_flip() {
        let area = [14., 64., 1412., 770.];
        let g = theme::SELECTION_TOOL_GAP;
        // Default: left-aligned with selection's left edge, above it.
        assert_eq!(place_left_aligned([400., 300., 200., 100.], 0., [320., 38.], area), [400., 300. - 38. - g]);
        // Label lift pushes toolbar further above.
        assert_eq!(place_left_aligned([400., 300., 200., 100.], 25., [320., 38.], area), [400., 300. - 25. - 38. - g]);
        // Overflowing right edge shifts left just enough to stay inside the right window margin (14 + 1412 = 1426).
        assert_eq!(place_left_aligned([1200., 300., 180., 100.], 0., [320., 38.], area), [1106., 300. - 38. - g]);
        // Left offscreen clamps to left window margin.
        assert_eq!(place_left_aligned([-40., 300., 180., 100.], 0., [320., 38.], area), [14., 300. - 38. - g]);
        // No room above -> flips below while remaining left-aligned.
        assert_eq!(place_left_aligned([400., 80., 200., 100.], 0., [320., 38.], area), [400., 180. + g]);
    }

    #[test]
    fn canvas_first_toolbar_position_is_left_aligned_for_text_and_groups_and_shifts_at_right_edge() {
        let window = [1440., 900.];
        let bar = [360., 38.];
        let mut note = make_item(Tool::Note, "n1");
        note.x = 300.;
        note.y = 300.;
        note.width = 160.;
        note.height = 80.;
        let mut core = core_with(note.clone());
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        let (pos, area) = toolbar_position(&core, bar, window).unwrap();
        assert_eq!(pos[0], 300., "left-aligned with selection left edge");
        assert!(pos[1] < 300., "placed above selection");

        // Near right edge: shifts left just enough so right edge == area[0] + area[2].
        let mut right_note = note;
        right_note.x = 1240.;
        core.board = Some(Board::from_items("Board", vec![right_note], 1).unwrap());
        let (right_pos, right_area) = toolbar_position(&core, bar, window).unwrap();
        assert_eq!(right_pos[0], right_area[0] + right_area[2] - bar[0]);

        // Group bar uses the same left-aligned rule under canvas_first.
        let mut a = make_item(Tool::Rectangle, "a");
        a.x = 220.;
        a.y = 260.;
        a.width = 100.;
        a.height = 80.;
        a.group = Some("g".into());
        let mut b = make_item(Tool::Rectangle, "b");
        b.x = 420.;
        b.y = 260.;
        b.width = 100.;
        b.height = 80.;
        b.group = Some("g".into());
        let mut gcore = Core::new(Box::new(NullStore), 1);
        gcore.set_capabilities(crate::Capabilities::all().with_canvas_first());
        gcore.dispatch(Event::Open(Board::from_items("G", vec![a, b], 1).unwrap()), &Default::default());
        gcore.selection = vec!["a".into(), "b".into()];
        let (gpos, _) = toolbar_position(&gcore, [220., 38.], window).unwrap();
        assert!((gpos[0] - 220.).abs() < 1.0, "group bar left-aligned with group left edge: {gpos:?}");

        // Non-canvas_first (web) remains horizontally centered.
        core.set_capabilities(crate::Capabilities::all());
        let (web_pos, _) = toolbar_position(&core, bar, window).unwrap();
        assert_eq!(web_pos[0], 1440. - 14. - bar[0]);
        let _ = area;
    }

    #[test]
    fn toolbar_position_lifts_above_frame_heading_and_clears_top_bar() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("9682 Art direction", crate::fixtures::board_items(), 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        crate::fixtures::demo_camera(&mut core);
        crate::fixtures::select_named(&mut core, &[crate::fixtures::HERO]);
        let (pos, area) = toolbar_position(&core, [700., 40.], [1440., 900.]).unwrap();
        // Centred over hero [454..990] (centre 722) -> left = 372; lifted above "03 Concept background" heading (146.1).
        assert!((pos[0] - 372.).abs() < 0.5);
        assert!(pos[1] >= area[1], "toolbar must never sit under top bar");
        // Bottom of toolbar clears "04 High-pay symbols & UI" label at y=106.1.
        assert!(pos[1] + 40. <= 106.5, "toolbar bottom {} should sit above 106.5", pos[1] + 40.);
    }

    #[test]
    fn toolbar_position_with_top_offset_clears_tab_strip_islands() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ShapeTool(ShapeTool::RoundedRect)), &state);

        let (base_pos, base_area) = toolbar_position(&core, [360., 40.], [1440., 900.]).unwrap();
        let (tabs_pos, tabs_area) =
            toolbar_position_with_top_offset(&core, [360., 40.], [1440., 900.], theme::TITLEBAR_H).unwrap();
        assert_eq!(tabs_area[1], base_area[1] + theme::TITLEBAR_H);
        assert_eq!(tabs_pos[1], base_pos[1] + theme::TITLEBAR_H);
        // Islands sit 12 px below the tab strip and are 40 px tall; the Tool Options Bar sits below.
        let islands_bottom = theme::TITLEBAR_H + theme::SPACE_12 + 40.;
        assert!(tabs_pos[1] >= islands_bottom + theme::SPACE_12, "expected y >= {}, got {}", islands_bottom + theme::SPACE_12, tabs_pos[1]);
        // Non-positive or non-finite offsets preserve single-board / web layout.
        assert_eq!(
            toolbar_position_with_top_offset(&core, [360., 40.], [1440., 900.], -10.0),
            Some((base_pos, base_area)),
        );
        assert_eq!(
            toolbar_position_with_top_offset(&core, [360., 40.], [1440., 900.], f32::NAN),
            Some((base_pos, base_area)),
        );
    }

    #[test]
    fn image_and_text_toolbars_match_demo_and_hide_while_working() {
        let mut img: BoardNode = serde_json::from_value(serde_json::json!({
            "id": "i1", "kind": "image", "x": 100, "y": 100, "width": 200, "height": 150,
            "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "ghost_ship.png",
            "fill": "transparent", "stroke": "transparent", "strokeWidth": 0, "text": "",
            "fontSize": 16, "points": [], "asset": null, "url": null, "comment": ""
        }))
        .unwrap();
        img.show_label = false;
        let mut core = core_with(img);

        let tree = core.panel(Panel::Selection).unwrap();
        assert!(tree.find("sel:replace").is_some());
        assert!(tree.find("sel:alt").is_some());
        assert!(tree.find("sel:raw-size").is_some());
        assert!(tree.find("sel:pixel-sharp").is_some());
        assert!(tree.find("sel:flip-h").is_some());
        assert!(tree.find("sel:properties").is_some());

        send(&mut core, "sel:flip-h", Value::Click);
        send(&mut core, "sel:pixel-sharp", Value::Click);
        send(&mut core, "sel:alt", Value::Click);
        let updated = core.board().unwrap().get("i1").unwrap();
        assert!(updated.flip_x && updated.nearest && updated.show_label);

        core.working = true;
        assert!(core.panel(Panel::Selection).is_none());

        let note = make_item(Tool::Note, "n1");
        let mut text_core = core_with(note);
        let text_tree = text_core.panel(Panel::Selection).unwrap();
        assert!(text_tree.find("sel:switch-type").is_none());
        assert!(text_tree.find("sel:strike-btn").is_some());
        assert!(text_tree.find("sel:done").is_none());

        let state = text_core.ui_state(false, false);
        text_core.dispatch(Event::Run(Action::ClearSelection), &state);
        assert!(text_core.selection().is_empty());
    }

    #[test]
    fn canvas_first_note_toolbar_keeps_highlight_beside_text_colour_and_moves_padding_typography_into_more() {
        let mut note = make_item(Tool::Text, "n1");
        note.text = "Hello\nworld".into();
        note.text_box = None;
        note.compact = false;
        crate::text::fit(&mut note);
        let comfortable_w = note.width;

        let mut core = core_with(note);
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        let tree = core.panel(Panel::Selection).unwrap();
        let bar = tree.find("selection").unwrap();
        let Widget::Row { gap } = bar.widget else { panic!("bar must be Row") };
        assert_eq!(gap, theme::TOOLBAR_GAP);

        // Padding and Typography ("T") must NOT sit directly on the floating bar.
        let direct_ids: Vec<&str> = bar.children.iter().map(|n| n.id.as_str()).collect();
        for moved in ["sel:note-style", "sel:typography:popover"] {
            assert!(!direct_ids.contains(&moved), "{moved} must not sit on the floating bar: {direct_ids:?}");
        }
        // PureRef order: text colour, text highlight, background fill, then B I U.
        let at = |id: &str| direct_ids.iter().position(|d| *d == id).unwrap_or_else(|| panic!("{id} missing: {direct_ids:?}"));
        assert_eq!(
            [at("sel:color:text:popover"), at("sel:highlight:popover"), at("sel:color:box:popover"), at("sel:bold")],
            [0, 1, 2, 4],
            "{direct_ids:?}"
        );
        // Font size & font family are compact Select dropdowns on the bar.
        assert!(matches!(
            tree.find("sel:font-size").unwrap().widget,
            Widget::Select { ref value, .. } if value == "22"
        ));
        assert!(matches!(
            tree.find("sel:font-family").unwrap().widget,
            Widget::Select { ref value, .. } if value == "Open Sans"
        ));
        send(&mut core, "sel:font-size", Value::Text("20".into()));
        send(&mut core, "sel:font-family", Value::Text("Plus Jakarta Sans".into()));
        assert_eq!(core.board().unwrap().get("n1").unwrap().font_size, 20.);
        assert_eq!(
            core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().runs[0].font,
            "Plus Jakarta Sans"
        );

        // Open More (…) menu -> Padding and Typography submenu rows are present; highlight is not.
        send(&mut core, "sel:more:trigger", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:more:popover"));
        let tree = core.panel(Panel::Selection).unwrap();
        let more = tree.find("sel:more:menu").unwrap();
        assert!(more.find("sel:more:sub:highlight").is_none(), "highlight lives on the bar, not in More");
        for id in ["sel:more:sub:padding", "sel:more:sub:typography"] {
            assert!(
                matches!(&more.find(id).unwrap().widget, Widget::Button { shortcut: Some(sc), .. } if sc == ">"),
                "{id} must be a submenu row in More",
            );
        }

        // Padding submenu: switch Compact <-> Comfortable.
        send(&mut core, "sel:more:sub:padding", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:more:popover:sub:padding"));
        let sub = core.panel(Panel::Selection).unwrap().find("sel:more:submenu").unwrap().clone();
        assert!(matches!(sub.find("sel:note-style:comfortable").unwrap().widget, Widget::Button { selected: true, .. }));
        assert!(matches!(sub.find("sel:note-style:compact").unwrap().widget, Widget::Button { selected: false, .. }));

        send(&mut core, "sel:note-style:compact", Value::Click);
        assert_eq!(core.popover_id(), None);
        let compact = core.board().unwrap().get("n1").unwrap().clone();
        assert!(compact.compact);
        assert_eq!(crate::text::padding(&compact), [4., 4.]);
        assert_eq!(compact.text_format.as_ref().unwrap().paras[0].align, 0);
        assert!(compact.width < comfortable_w);

        send(&mut core, "sel:more:trigger", Value::Click);
        send(&mut core, "sel:more:sub:padding", Value::Click);
        send(&mut core, "sel:note-style:comfortable", Value::Click);
        let restored = core.board().unwrap().get("n1").unwrap().clone();
        assert!(!restored.compact);
        assert_eq!(crate::text::padding(&restored), [16., 16.]);
        assert_eq!(restored.text_format.as_ref().unwrap().paras[0].align, 1);

        // Typography submenu: alignment, strikethrough checkbox row, reset style.
        send(&mut core, "sel:more:trigger", Value::Click);
        send(&mut core, "sel:more:sub:typography", Value::Click);
        let typo_sub = core.panel(Panel::Selection).unwrap().find("sel:more:submenu").unwrap().clone();
        assert_eq!(typo_sub.find("sel:strike").unwrap().checked, Some(false));
        send(&mut core, "sel:strike", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:more:popover:sub:typography"), "checkbox keeps submenu open");
        assert_eq!(
            core.panel(Panel::Selection).unwrap().find("sel:more:submenu").unwrap().find("sel:strike").unwrap().checked,
            Some(true),
        );
        send(&mut core, "sel:typography:align:2", Value::Click);
        assert_eq!(edit::summarize_text(core.board().unwrap().get("n1").unwrap()).align, 2);
        send(&mut core, "sel:reset-style", Value::Click);
        assert_eq!(core.popover_id(), None);
        assert!(!edit::summarize_text(core.board().unwrap().get("n1").unwrap()).strike);

        // Hovering a plain row closes an open submenu.
        send(&mut core, "sel:more:trigger", Value::Click);
        send(&mut core, "sel:more:sub:padding", Value::Click);
        send(&mut core, "sel:more:hover:sel:more:duplicate", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:more:popover"));

        // The bar's highlight swatch popover applies and clears the highlight.
        send(&mut core, "sel:highlight:popover", Value::Click);
        send(&mut core, "sel:highlight:swatch:#ffd64f", Value::Click);
        assert_eq!(
            edit::summarize_text(core.board().unwrap().get("n1").unwrap()).highlight.as_deref(),
            Some("#ffd64f")
        );
        send(&mut core, "sel:highlight:popover", Value::Click);
        send(&mut core, "sel:highlight:clear", Value::Click);
        assert_eq!(edit::summarize_text(core.board().unwrap().get("n1").unwrap()).highlight, None);

        // Non-canvas_first (web) leaves text selection toolbar unchanged.
        core.set_capabilities(crate::Capabilities::all());
        let web_tree = core.panel(Panel::Selection).unwrap();
        assert!(web_tree.find("sel:more:sub:note-style").is_none());
        assert!(!web_tree.children.iter().any(|n| n.id == "sel:note-style"));
        assert!(web_tree.find("sel:typography:popover").is_some());
        assert!(web_tree.find("sel:highlight:popover").is_some());
        assert!(matches!(web_tree.find("sel:font-size").unwrap().widget, Widget::Stepper { .. }));
    }

    #[test]
    fn media_bar_keeps_frequent_actions_and_moves_secondary_actions_to_more() {
        let mut img = make_item(Tool::Rectangle, "i1");
        img.kind = Kind::Image;
        img.name = "hero.png".into();
        img.show_label = false;
        let mut core = core_with(img);

        let tree = core.panel(Panel::Selection).unwrap();
        let direct_ids: Vec<&str> = tree.children.iter().map(|n| n.id.as_str()).collect();
        for moved in [
            "sel:media-name", "sel:replace", "sel:alt", "sel:raw-size", "sel:crop", "sel:flip-h", "sel:flip-v",
            "sel:rotate-left", "sel:rotate-right", "sel:grayscale", "sel:pixel-sharp", "sel:wrap-frame",
        ] {
            assert!(!direct_ids.contains(&moved), "{moved} must not sit directly on the image bar: {direct_ids:?}");
        }
        assert_eq!(
            direct_ids,
            vec![
                "sel:bar-grip",
                "sel:ratio",
                "sel:annotate",
                "sel:adjust:popover",
                "sel:divider",
                "sel:attach-link:popover",
                "sel:comments",
                "sel:lock",
                "sel:properties",
                "sel:more:popover",
            ],
        );

        let more = tree.find("sel:more:menu").expect("more menu");
        let Widget::Button { label: name_label, disabled, .. } = &more.find("sel:more:name").expect("name in More").widget else {
            panic!("name in More must be a Button");
        };
        assert_eq!((name_label.as_str(), *disabled), ("hero.png", true));
        for (id, icon) in [
            ("sel:crop", "crop.svg"),
            ("sel:raw-size", "fit-all.svg"),
            ("sel:flip-h", "flip-horizontal.svg"),
            ("sel:flip-v", "flip-vertical.svg"),
            ("sel:rotate-left", "rotate-left.svg"),
            ("sel:rotate-right", "rotate-right.svg"),
            ("sel:grayscale", "grayscale.svg"),
            ("sel:pixel-sharp", "pixel-sharp.svg"),
            ("sel:wrap-frame", "tool-frame.svg"),
            ("sel:alt", "tool-text.svg"),
            ("sel:replace", "replace-media.svg"),
        ] {
            let Widget::Button { icon: got_icon, .. } = &more.find(id).expect(id).widget else {
                panic!("{id} in More menu must be a Button");
            };
            assert_eq!(got_icon.as_deref(), Some(icon), "icon for {id}");
        }
        let Widget::Button { label: alt_label, .. } = &more.find("sel:alt").unwrap().widget else { unreachable!() };
        assert_eq!(alt_label, "Alt text and caption");
        let Widget::Button { shortcut: raw_sc, .. } = &more.find("sel:raw-size").unwrap().widget else { unreachable!() };
        // The row shows the keymap's Original size chord (PureRef Ctrl/Cmd+Alt+Down since the hotkeys merge).
        assert!(raw_sc.as_deref().is_some_and(|sc| !sc.is_empty()), "1:1 row shows its shortcut");

        // Clicking moved items from the open More menu runs the action and closes the popover.
        send(&mut core, "sel:more:trigger", Value::Click);
        assert_eq!(core.popover.as_deref(), Some("sel:more:popover"));
        send(&mut core, "sel:flip-v", Value::Click);
        assert!(core.popover.is_none());
        assert!(core.board().unwrap().get("i1").unwrap().flip_y);

        send(&mut core, "sel:more:trigger", Value::Click);
        send(&mut core, "sel:alt", Value::Click);
        assert!(core.popover.is_none());
        assert!(core.board().unwrap().get("i1").unwrap().show_label);

        send(&mut core, "sel:more:trigger", Value::Click);
        send(&mut core, "sel:crop", Value::Click);
        assert!(core.popover.is_none());
        assert!(core.crop_mode);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(!core.crop_mode);

        // Keyboard actions continue to work directly.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::FlipHorizontal), &state);
        assert!(core.board().unwrap().get("i1").unwrap().flip_x);

        // Video keeps Play / Open player + divider, and puts "Crop video" in More.
        let mut vid = make_item(Tool::Rectangle, "v1");
        vid.kind = Kind::Video;
        let vcore = core_with(vid);
        let vtree = vcore.panel(Panel::Selection).unwrap();
        let vdirect: Vec<&str> = vtree.children.iter().map(|n| n.id.as_str()).collect();
        assert!(vdirect.contains(&"sel:play") && vdirect.contains(&"sel:open-player"));
        assert!(!vdirect.contains(&"sel:media-name") && !vdirect.contains(&"sel:crop"));
        let Widget::Button { label: crop_label, .. } = &vtree.find("sel:more:menu").unwrap().find("sel:crop").unwrap().widget else {
            unreachable!()
        };
        assert_eq!(crop_label, "Crop video");

        // Multi-selection bar is unchanged.
        let mut i2 = make_item(Tool::Rectangle, "i2");
        i2.kind = Kind::Image;
        let mut i3 = make_item(Tool::Rectangle, "i3");
        i3.kind = Kind::Image;
        let mut mcore = Core::new(Box::new(NullStore), 1);
        mcore.dispatch(Event::Open(Board::from_items("B", vec![i2, i3], 1).unwrap()), &Default::default());
        mcore.selection = vec!["i2".into(), "i3".into()];
        let mtree = mcore.panel(Panel::Selection).unwrap();
        let mdirect: Vec<&str> = mtree.children.iter().map(|n| n.id.as_str()).collect();
        assert!(mdirect.contains(&"sel:count"));
        let mmore = mtree.find("sel:more:menu").expect("more menu");
        for (id, icon) in [
            ("sel:flip-h", "flip-horizontal.svg"),
            ("sel:flip-v", "flip-vertical.svg"),
            ("sel:rotate-left", "rotate-left.svg"),
            ("sel:rotate-right", "rotate-right.svg"),
            ("sel:grayscale", "grayscale.svg"),
            ("sel:pixel-sharp", "pixel-sharp.svg"),
            ("sel:wrap-frame", "tool-frame.svg"),
        ] {
            assert!(!mdirect.contains(&id), "{id} must not sit directly on the multi/group bar: {mdirect:?}");
            let Widget::Button { icon: got, .. } = &mmore.find(id).expect(id).widget else { panic!("{id} must be a Button") };
            assert_eq!(got.as_deref(), Some(icon), "icon for {id}");
        }
        // Same buttons stay out of the bar for a group of mixed shapes.
        let mut s1 = make_item(Tool::Rectangle, "s1");
        s1.group = Some("g".into());
        let mut s2 = make_item(Tool::Note, "s2");
        s2.group = Some("g".into());
        let mut gcore = Core::new(Box::new(NullStore), 1);
        gcore.dispatch(Event::Open(Board::from_items("G", vec![s1, s2], 1).unwrap()), &Default::default());
        gcore.selection = vec!["s1".into(), "s2".into()];
        let gtree = gcore.panel(Panel::Selection).unwrap();
        let gdirect: Vec<&str> = gtree.children.iter().map(|n| n.id.as_str()).collect();
        for id in ["sel:flip-h", "sel:flip-v", "sel:rotate-left", "sel:rotate-right", "sel:grayscale", "sel:pixel-sharp", "sel:wrap-frame"] {
            assert!(!gdirect.contains(&id), "{id} direct on group bar: {gdirect:?}");
        }
        let gmore = gtree.find("sel:more:menu").expect("group more menu");
        for id in ["sel:flip-h", "sel:flip-v", "sel:rotate-left", "sel:rotate-right", "sel:wrap-frame"] {
            assert!(gmore.find(id).is_some(), "{id} in group More");
        }
    }

    #[test]
    fn text_and_note_colour_swatches_are_distinct_with_explicit_tooltips() {
        for (tool, expect_empty_bg) in [(Tool::Text, true), (Tool::Note, false)] {
            let item = make_item(tool, "t1");
            let core = core_with(item);
            let tree = core.panel(Panel::Selection).unwrap();

            let Widget::SwatchButton { label: text_label, style: text_style, .. } =
                &tree.find("sel:color:text:trigger").unwrap().widget
            else {
                panic!("text colour trigger must be a SwatchButton");
            };
            assert_eq!(text_label, "Text color");
            assert_eq!(*text_style, SwatchStyle::Text);

            let Widget::SwatchButton { label: bg_label, swatch: bg_swatch, style: bg_style, .. } =
                &tree.find("sel:color:box:trigger").unwrap().widget
            else {
                panic!("background trigger must be a SwatchButton");
            };
            assert_eq!(bg_label, "Background");
            assert_eq!(*bg_style, SwatchStyle::Fill);
            assert_eq!(bg_swatch.is_empty(), expect_empty_bg);
        }
    }

    #[test]
    fn desktop_selection_toolbars_have_no_done_button() {
        fn has_done(node: &Node) -> bool {
            if node.id.ends_with(":done") {
                return true;
            }
            if let Widget::ActionButton { label, .. } | Widget::Button { label, .. } = &node.widget
                && label == "Done"
            {
                return true;
            }
            node.children.iter().any(has_done)
        }
        for tool in [Tool::Text, Tool::Note, Tool::Rectangle] {
            let core = core_with(make_item(tool, "item-1"));
            let tree = core.panel(Panel::Selection).unwrap();
            assert!(!has_done(&tree), "desktop selection toolbar for {tool:?} must not have Done");
        }
        let mut image = make_item(Tool::Rectangle, "img-1");
        image.kind = Kind::Image;
        let mut core = core_with(image);
        assert!(!has_done(&core.panel(Panel::Selection).unwrap()));
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(!has_done(&core.panel(Panel::Selection).unwrap()));
    }

    #[test]
    fn sticker_picker_sets_sticker_one_undo() {
        let mut st = make_item(Tool::Sticker, "s1");
        st.sticker = Some(crate::sticker::DEFAULT.into());
        let mut core = core_with(st);

        let tree = core.panel(Panel::Selection).unwrap();
        for (key, name, _) in crate::sticker::STICKERS {
            let node = tree.find(&format!("sel:sticker:{key}")).unwrap();
            assert!(matches!(
                &node.widget,
                Widget::IconButton { icon, tooltip, selected, disabled: false, .. }
                    if icon == &crate::sticker::icon(key)
                        && tooltip == name
                        && *selected == (key == crate::sticker::DEFAULT)
            ));
        }

        let effects = send(&mut core, "sel:sticker:fire", Value::Click);
        assert!(effects.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed == &["s1"])));
        assert_eq!(core.sticker_key(), "fire", "the Sticker tool remembers the last pick");
        assert_eq!(core.board().unwrap().get("s1").unwrap().sticker.as_deref(), Some("fire"));
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:sticker:fire").unwrap().widget,
            Widget::IconButton { selected: true, .. }
        ));
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(
            core.board().unwrap().get("s1").unwrap().sticker.as_deref(),
            Some(crate::sticker::DEFAULT),
        );
        assert!(!core.board().unwrap().can_undo());
    }

    #[test]
    fn multi_selection_popovers_toggle_only_on_click() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let a = make_item(Tool::Rectangle, "a");
        let b = make_item(Tool::Rectangle, "b");
        let board = Board::from_items("Board", vec![a, b], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.selection = vec!["a".into(), "b".into()];

        // Non-click values must not toggle popovers.
        send(&mut core, "sel:arrange:trigger", Value::Bool(true));
        assert_eq!(core.popover_id(), None);
        send(&mut core, "sel:more:trigger", Value::Text("ignored".into()));
        assert_eq!(core.popover_id(), None);

        // One click opens, second click closes.
        send(&mut core, "sel:arrange:trigger", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:arrange:popover"));
        send(&mut core, "sel:arrange:trigger", Value::Click);
        assert_eq!(core.popover_id(), None);
    }

    #[test]
    fn spectrum_drag_previews_commits_once_and_keeps_popover_open() {
        let rect = make_item(Tool::Rectangle, "r1");
        let mut core = core_with(rect);
        send(&mut core, "sel:color:fill:trigger", Value::Click);
        assert_eq!(core.popover.as_deref(), Some("sel:color:fill:popover"));

        // Drag hue to green (120°) and SV to top-right (full green).
        send(&mut core, "sel:color:fill:hue", Value::Number(120. / 360.));
        send(&mut core, "sel:color:fill:sv", Value::Point(1.0, 0.0));
        assert_eq!(core.board().unwrap().get("r1").unwrap().fill, "#00ff00");
        assert!(!core.board().unwrap().can_undo(), "drag previews without pushing undo");
        assert_eq!(core.popover.as_deref(), Some("sel:color:fill:popover"));

        // Drag to black: hue stays 120° so hue bar marker does not jump.
        send(&mut core, "sel:color:fill:sv", Value::Point(1.0, 1.0));
        assert_eq!(core.board().unwrap().get("r1").unwrap().fill, "#000000");
        let tree = core.panel(Panel::Selection).unwrap();
        let Widget::Colors { spectrum: Some(spec), .. } = &tree.find("sel:color:fill").unwrap().widget else {
            panic!("expected spectrum on sel:color:fill");
        };
        assert_eq!(spec.hue, 120.0);

        // Mouse up commits one undo step and keeps popover open.
        send(&mut core, "sel:color:fill:commit", Value::Click);
        assert!(core.board().unwrap().can_undo());
        assert_eq!(core.popover.as_deref(), Some("sel:color:fill:popover"));

        // Typing hex updates the colour and moves spectrum markers without closing.
        send(&mut core, "sel:color:fill:hex", Value::Text("#0000ff".into()));
        assert_eq!(core.board().unwrap().get("r1").unwrap().fill, "#0000ff");
        assert_eq!(core.popover.as_deref(), Some("sel:color:fill:popover"));
        let tree = core.panel(Panel::Selection).unwrap();
        let Widget::Colors { spectrum: Some(spec), .. } = &tree.find("sel:color:fill").unwrap().widget else {
            panic!("expected spectrum");
        };
        assert_eq!(spec.hue, 240.0);
        assert_eq!(spec.rgb, [0, 0, 255]);
    }

    #[test]
    fn tool_options_bar_renders_top_centered_and_updates_defaults() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        assert!(core.panel(Panel::Selection).is_none(), "Select tool has no Tool Options Bar");
        assert!(toolbar_position(&core, [360., 40.], [1440., 900.]).is_none());

        // Switch to RoundedRect -> Tool Options Bar appears top-centered with line, stroke, fill, Aa, corner-radius.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ShapeTool(ShapeTool::RoundedRect)), &state);
        assert!(core.selection().is_empty());
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(tree.find("sel:line:popover").is_some());
        assert!(tree.find("sel:line:heads").is_none(), "bounded shapes have no arrow-end rows");
        assert!(tree.find("sel:color:stroke").is_some());
        assert!(tree.find("sel:color:fill").is_some());
        assert!(tree.find("sel:text-style:popover").is_some());
        assert!(tree.find("sel:corner-radius").is_some());
        assert!(tree.find("sel:shape-points").is_none());

        let (pos, area) = toolbar_position(&core, [360., 40.], [1440., 900.]).unwrap();
        assert!((pos[0] - 540.).abs() < 0.5, "expected top-centered x=540, got {}", pos[0]);
        assert!((pos[1] - area[1]).abs() < 0.5, "expected top_clear y={}, got {}", area[1], pos[1]);

        // Edit line width, style, shadow, fill none, stroke color, corner radius -> persists to defaults without undo.
        send(&mut core, "sel:line:width:9", Value::Click);
        send(&mut core, "sel:line:style:dashed", Value::Click);
        send(&mut core, "sel:line:shadow", Value::Click);
        send(&mut core, "sel:color:fill", Value::Text("none".into()));
        send(&mut core, "sel:color:stroke", Value::Text("#cc3344".into()));
        send(&mut core, "sel:corner-radius", Value::Number(1.));
        assert!(!core.board().unwrap().can_undo());
        let rr = core.defaults_for_slot("shape:rounded-rect");
        assert_eq!(rr.stroke_width, 9.);
        assert_eq!(rr.stroke_style, StrokeStyle::Dashed);
        assert!(rr.shadow);
        assert_eq!(rr.fill_color, None);
        assert_eq!(rr.stroke_color.as_deref(), Some("#cc3344"));
        assert_eq!(rr.corner_radius, 20.);

        // Switch to Arrow -> exposes 4 arrow-end rows inside sel:line:popover.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ShapeTool(ShapeTool::Arrow)), &state);
        let arrow_tree = core.panel(Panel::Selection).unwrap();
        assert_eq!(arrow_tree.find("sel:line:widths").unwrap().children.len(), 7);
        assert_eq!(arrow_tree.find("sel:line:styles").unwrap().children.len(), 4);
        assert_eq!(arrow_tree.find("sel:line:heads").unwrap().children.len(), 4);
        send(&mut core, "sel:line:heads:both", Value::Click);
        let arrow_def = core.defaults_for_slot("shape:arrow");
        assert_eq!((arrow_def.start_head, arrow_def.end_head), (LineEnd::Arrow, LineEnd::Arrow));

        // Switch to Star -> exposes sel:shape-points stepper.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ShapeTool(ShapeTool::Star)), &state);
        let star_tree = core.panel(Panel::Selection).unwrap();
        let Widget::Stepper { label, value, can_increase, .. } =
            &star_tree.find("sel:shape-points").unwrap().widget
        else {
            panic!("Star must show the shared Points stepper on desktop and web");
        };
        assert_eq!(label, "Points");
        assert_eq!(value, "5");
        assert!(*can_increase);
        send(&mut core, "sel:shape-points", Value::Number(1.));
        assert_eq!(core.defaults_for_slot("shape:star").shape_points, 6);

        // Tool::Draw, Tool::Connector, and Tool::Text all render Tool Options Bar cleanly.
        for tool in [Tool::Draw, Tool::Connector] {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::Tool(tool)), &state);
            let t = core.panel(Panel::Selection).unwrap();
            assert!(t.find("sel:line:heads").is_some(), "{tool:?} should show arrow-end rows");
            assert!(t.find("sel:color:stroke").is_some());
        }
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Tool(Tool::Text)), &state);
        let text_opts = core.panel(Panel::Selection).unwrap();
        assert!(text_opts.find("sel:color:text").is_some());
        assert!(text_opts.find("sel:color:box").is_some());
        assert!(text_opts.find("sel:text-style:popover").is_some());
    }

    #[test]
    fn draw_tool_options_offer_pen_sketch_highlighter_and_eraser_pills() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Tool(Tool::Draw)), &state);

        let tree = core.panel(Panel::Selection).unwrap();
        let Widget::Segmented { label, options, value, show_label } =
            &tree.find("sel:draw-mode").unwrap().widget
        else {
            panic!("Draw must show mode pills");
        };
        assert_eq!(label, "Draw mode");
        assert!(!show_label, "the Draw bar has no caption row");
        assert_eq!(value, "pen");
        assert_eq!(
            options.iter().map(|o| (o.value.as_str(), o.icon.as_deref())).collect::<Vec<_>>(),
            vec![
                ("pen", Some("draw-pen.svg")),
                ("sketch", Some("draw-sketch.svg")),
                ("highlighter", Some("draw-highlighter.svg")),
                ("eraser", Some("draw-eraser.svg")),
            ],
        );
        assert_eq!(options[1].label, "Sketch");

        for (raw, mode) in [
            ("sketch", DrawMode::Sketch),
            ("highlighter", DrawMode::Highlighter),
            ("eraser", DrawMode::Eraser),
            ("pen", DrawMode::Pen),
        ] {
            let effects = send(&mut core, "sel:draw-mode", Value::Text(raw.into()));
            assert!(effects.contains(&Effect::View), "{raw} must redraw");
            assert_eq!(core.draw_mode(), mode);
            assert_eq!(core.active_tool_slot(), Some(mode.slot()));
            let tree = core.panel(Panel::Selection).unwrap();
            assert!(
                matches!(&tree.find("sel:draw-mode").unwrap().widget, Widget::Segmented { value, .. } if value == raw)
            );
            assert!(tree.find("sel:line:popover").is_some(), "draw keeps its stroke controls");
        }
    }

    /// The widget kind of every node, ignoring values: what decides the bar's size in a shell.
    fn bar_shape(node: &Node) -> Vec<(String, std::mem::Discriminant<Widget>)> {
        let mut out = vec![(node.id.clone(), std::mem::discriminant(&node.widget))];
        for child in &node.children {
            out.extend(bar_shape(child));
        }
        out
    }

    fn is_disabled(tree: &Node, id: &str) -> bool {
        match &tree.find(id).unwrap().widget {
            Widget::IconButton { disabled, .. }
            | Widget::StrokeButton { disabled, .. }
            | Widget::SwatchButton { disabled, .. } => *disabled,
            other => panic!("{id} has no disabled state: {other:?}"),
        }
    }

    #[test]
    fn draw_bar_keeps_one_shape_in_all_four_modes_and_disables_what_does_not_apply() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        core.dispatch(Event::Run(Action::Tool(Tool::Draw)), &Default::default());
        let pen_shape = bar_shape(core.panel(Panel::Selection).unwrap().find("selection").unwrap());
        for (raw, mode) in [
            ("pen", DrawMode::Pen),
            ("sketch", DrawMode::Sketch),
            ("highlighter", DrawMode::Highlighter),
            ("eraser", DrawMode::Eraser),
        ] {
            send(&mut core, "sel:draw-mode", Value::Text(raw.into()));
            let tree = core.panel(Panel::Selection).unwrap();
            assert_eq!(bar_shape(tree.find("selection").unwrap()), pen_shape, "{raw}: the bar keeps its size");
            let pen = mode == DrawMode::Pen;
            let erasing = mode == DrawMode::Eraser;
            assert_eq!(is_disabled(&tree, "sel:pen-brush:trigger"), !pen, "{raw}: brush only in Pen");
            assert_eq!(is_disabled(&tree, "sel:line:trigger"), erasing, "{raw}: line");
            assert_eq!(is_disabled(&tree, "sel:color:stroke:trigger"), erasing, "{raw}: colour");
            assert_eq!(is_disabled(&tree, "sel:attach-ink"), erasing, "{raw}: attach");
        }
    }

    #[test]
    fn pen_line_style_and_width_live_in_the_stroke_popover_not_in_text_chips() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        core.dispatch(Event::Run(Action::Tool(Tool::Draw)), &Default::default());
        let tree = core.panel(Panel::Selection).unwrap();
        for gone in ["sel:pen-line", "sel:pen-width:small", "sel:pen-line:dotted", "sel:tool-divider-pen"] {
            assert!(tree.find(gone).is_none(), "{gone} repeated the popover and is gone");
        }
        let checked = |core: &Core, group: &str| -> Vec<String> {
            let tree = core.panel(Panel::Selection).unwrap();
            tree.find(group)
                .unwrap()
                .children
                .iter()
                .filter_map(|n| match &n.widget {
                    Widget::StrokeRow { selected: true, .. } => Some(n.id.clone()),
                    _ => None,
                })
                .collect()
        };
        // The keys (1-3, width keys) still set the same defaults, and the popover shows them.
        assert_eq!(checked(&core, "sel:line:styles"), ["sel:line:style:solid"]);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::PenStyle(PenStyle::Dotted)), &state);
        assert_eq!(checked(&core, "sel:line:styles"), ["sel:line:style:dotted"]);
        core.dispatch(Event::Run(Action::PenStyle(PenStyle::Arrow)), &state);
        assert_eq!(checked(&core, "sel:line:heads"), ["sel:line:heads:end"]);
        core.dispatch(Event::Run(Action::PenWidth(PenWidth::Large)), &state);
        assert_eq!(checked(&core, "sel:line:widths"), ["sel:line:width:14"]);
    }

    #[test]
    fn pen_style_and_attach_controls_dispatch_and_show_the_saved_state() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        core.dispatch(Event::Run(Action::Tool(Tool::Draw)), &Default::default());
        let selected = |core: &Core, id: &str| match &core.panel(Panel::Selection).unwrap().find(id).unwrap().widget {
            Widget::IconButton { selected, .. } | Widget::Button { selected, .. } => *selected,
            other => panic!("{other:?}"),
        };
        assert!(selected(&core, "sel:attach-ink"), "attach is on by default");
        assert!(selected(&core, "sel:pen-style:fine-liner"));
        send(&mut core, "sel:pen-brush:trigger", Value::Click);
        assert_eq!(core.popover.as_deref(), Some(PEN_BRUSH_POPOVER_ID), "the brush trigger opens the list");
        send(&mut core, "sel:pen-style:brush", Value::Click);
        assert_eq!(core.defaults_for_slot(DrawMode::Pen.slot()).pen_preset, PenPreset::Brush);
        assert!(core.popover.is_none(), "picking a brush closes the list");
        assert!(selected(&core, "sel:pen-style:brush") && !selected(&core, "sel:pen-style:fine-liner"));
        send(&mut core, "sel:attach-ink", Value::Click);
        assert!(!core.attach_to_image());
        assert!(!selected(&core, "sel:attach-ink"));
        send(&mut core, "sel:attach-ink", Value::Click);
        assert!(core.attach_to_image() && selected(&core, "sel:attach-ink"));
    }

    #[test]
    fn a_stroke_tied_to_an_image_offers_detach_in_the_bar_and_the_object_menu() {
        let mut image = make_item(Tool::Rectangle, "image");
        image.kind = Kind::Image;
        image.group = Some("ink-image".into());
        let mut stroke = make_item(Tool::Draw, "stroke");
        stroke.kind = Kind::Path;
        stroke.points = vec![[0., 0.], [20., 10.]];
        stroke.group = Some("ink-image".into());
        let mut core = core_with(image);
        core.commit_board(Command::Put { items: vec![stroke] });
        for (label, caps, read_only, editing) in [
            ("viewer", crate::Capabilities::viewer(), false, false),
            ("locked board", crate::Capabilities::all(), true, false),
            ("editing text", crate::Capabilities::all(), false, true),
            ("editable", crate::Capabilities::all(), false, false),
        ] {
            core.set_capabilities(caps);
            core.library.locked_by = read_only.then(|| "other-device".into());
            core.editing_text = editing;
            let disabled = !caps.edit || read_only || editing;
            for ids in [vec!["stroke"], vec!["stroke", "image"]] {
                core.selection = ids.into_iter().map(str::to_owned).collect();
                let bar = core.panel(Panel::Selection);
                if !caps.edit {
                    assert!(bar.is_none(), "viewer has no editing toolbar");
                } else {
                    assert_eq!(is_disabled(&bar.unwrap(), "sel:detach-ink"), disabled, "{label}");
                }
            }

            let state = core.ui_state(false, editing);
            assert_eq!(action::enabled_for(Action::DetachInk, &state, caps), caps.edit && !editing);
            if caps.edit {
                let toggle_menu = Event::Ui(Panel::MainMenu, "menu:top:object".into(), Value::Click);
                core.dispatch(toggle_menu, &state);
                let menu = core.panel(Panel::MainMenu).unwrap();
                assert!(matches!(
                    menu.find("menu:obj:detach-ink").unwrap().widget,
                    Widget::Button { disabled: actual, .. } if actual == disabled
                ), "{label}");
                let id = if disabled { "menu:obj:detach-ink" } else { "menu:top:object" };
                let effects = core.dispatch(Event::Ui(Panel::MainMenu, id.into(), Value::Click), &state);
                assert!(!effects.iter().any(|effect| matches!(effect, Effect::Error(_))));
                assert_eq!(core.board.as_ref().unwrap().get("stroke").unwrap().group.as_deref(), Some("ink-image"));
            }
        }

        core.selection = vec!["stroke".into()];
        send(&mut core, "sel:detach-ink", Value::Click);
        assert_eq!(core.board.as_ref().unwrap().get("stroke").unwrap().group, None);
        assert!(core.panel(Panel::Selection).is_none_or(|t| t.find("sel:detach-ink").is_none()), "nothing left to detach");
    }

    #[test]
    fn crop_toolbar_offers_rect_ellipse_and_lasso_shape_pills() {
        let mut image = make_item(Tool::Rectangle, "image");
        image.kind = Kind::Image;
        let mut core = core_with(image);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Crop), &state);
        assert!(core.cropping());

        let tree = core.panel(Panel::Selection).unwrap();
        let Widget::Segmented { label, options, value, show_label } =
            &tree.find("sel:crop-shape").unwrap().widget
        else {
            panic!("crop mode must show shape pills");
        };
        assert_eq!(label, "Crop shape");
        assert!(show_label);
        assert_eq!(value, "rect");
        assert_eq!(
            options.iter().map(|o| (o.value.as_str(), o.icon.as_deref())).collect::<Vec<_>>(),
            vec![("rect", Some("crop-rect.svg")), ("ellipse", Some("crop-ellipse.svg")), ("lasso", Some("crop-lasso.svg"))],
        );

        for (raw, shape) in [
            ("ellipse", CropShape::Ellipse),
            ("lasso", CropShape::Lasso),
            ("rect", CropShape::Rect),
        ] {
            let effects = send(&mut core, "sel:crop-shape", Value::Text(raw.into()));
            assert!(effects.contains(&Effect::View), "{raw} must redraw");
            assert_eq!(core.crop_shape(), shape);
            assert!(core.cropping(), "choosing a shape keeps crop mode active");
            let tree = core.panel(Panel::Selection).unwrap();
            assert!(
                matches!(&tree.find("sel:crop-shape").unwrap().widget, Widget::Segmented { value, .. } if value == raw)
            );
        }
        assert!(!core.board().unwrap().can_undo(), "a crop-shape mode switch is not an edit");
    }

    #[test]
    fn phone_keeps_dock_usable_when_markup_tool_active_without_selection() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        core.set_compact_layout(true);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::ShapeTool(ShapeTool::Polygon)), &state);
        assert!(core.panel(Panel::Selection).is_none(), "compact layout must not replace the phone dock with a tool options bar");
        assert!(core.panel(Panel::Dock).is_some());

        // Selecting an actual item still mounts the compact style bar leading with Done.
        let shape = make_item(Tool::Rectangle, "s1");
        let mut core = core_with(shape);
        core.set_compact_layout(true);
        let tree = core.panel(Panel::Selection).unwrap();
        assert_eq!(tree.children[0].id, "sel:done");
        send(&mut core, "sel:done", Value::Click);
        assert!(core.selection().is_empty());
        assert!(core.panel(Panel::Selection).is_none());
    }

    #[test]
    fn shape_aa_popover_formats_rectangle_and_ellipse_text() {
        let mut rect = make_item(Tool::Rectangle, "r1");
        rect.text = "Hello".into();
        let mut core = core_with(rect);

        send(&mut core, "sel:text-style:trigger", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:text-style:popover"));
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(tree.find("sel:text-style:popover").unwrap().widget, Widget::Popover { open: true, .. }));
        assert!(tree.find("sel:bold").is_some());
        assert!(tree.find("sel:italic").is_some());
        assert!(tree.find("sel:underline").is_some());
        assert!(tree.find("sel:strike").is_some());
        assert!(tree.find("sel:align").is_some());
        assert!(tree.find("sel:font-size").is_some());
        assert!(tree.find("sel:highlight").is_some());
        assert!(tree.find("sel:color:text").is_some());

        send(&mut core, "sel:bold", Value::Click);
        send(&mut core, "sel:italic", Value::Click);
        send(&mut core, "sel:underline", Value::Click);
        send(&mut core, "sel:strike", Value::Click);
        send(&mut core, "sel:align", Value::Text("1".into()));
        send(&mut core, "sel:font-size", Value::Text("24".into()));
        send(&mut core, "sel:highlight", Value::Text("#ffd64f".into()));
        send(&mut core, "sel:color:text", Value::Text("#112233".into()));
        // Picking text colour or highlight inside Aa must keep sel:text-style:popover open.
        assert_eq!(core.popover_id(), Some("sel:text-style:popover"));

        let updated = core.board().unwrap().get("r1").unwrap();
        let s = edit::summarize_text(updated);
        assert!(s.bold && s.italic && s.underline && s.strike);
        assert_eq!(s.align, 1);
        assert_eq!(s.size, 24.);
        assert_eq!(s.highlight.as_deref(), Some("#ffd64f"));
        assert_eq!(s.color, "#112233");

        // Ellipse supports the same Aa formatting.
        let mut ellipse = make_item(Tool::Ellipse, "e1");
        ellipse.text = "Circle".into();
        let mut ecore = core_with(ellipse);
        send(&mut ecore, "sel:bold", Value::Click);
        send(&mut ecore, "sel:color:text", Value::Text("#445566".into()));
        let es = edit::summarize_text(ecore.board().unwrap().get("e1").unwrap());
        assert!(es.bold);
        assert_eq!(es.color, "#445566");
    }

    #[test]
    fn multi_select_markup_controls_batch_edit_in_one_undo_step() {
        let mut r1 = make_item(Tool::Rectangle, "r1");
        r1.stroke_width = 2.;
        let mut r2 = make_item(Tool::Ellipse, "r2");
        r2.stroke_width = 2.;
        let mut line = make_item(Tool::Connector, "l1");
        line.kind = Kind::Path;
        line.points = vec![[0., 0.], [100., 0.]];
        line.stroke_width = 2.;

        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![r1, r2, line], 1).unwrap()), &Default::default());
        core.selection = vec!["r1".into(), "r2".into(), "l1".into()];

        let tree = core.panel(Panel::Selection).unwrap();
        assert!(tree.find("sel:line:popover").is_some());
        assert!(tree.find("sel:line:heads").is_some(), "selection includes a head-capable open path");
        assert!(tree.find("sel:color:stroke").is_some());
        assert!(tree.find("sel:color:fill").is_some());
        assert!(tree.find("sel:text-style:popover").is_some());

        send(&mut core, "sel:line:width:14", Value::Click);
        send(&mut core, "sel:line:style:sketchy", Value::Click);
        send(&mut core, "sel:line:heads:both", Value::Click);
        send(&mut core, "sel:color:fill", Value::Text("none".into()));

        let board = core.board().unwrap();
        for id in ["r1", "r2", "l1"] {
            let n = board.get(id).unwrap();
            assert_eq!(n.stroke_width, 14.);
            assert_eq!(n.stroke_style, StrokeStyle::Sketchy);
        }
        assert_eq!(board.get("r1").unwrap().fill, "transparent");
        assert_eq!(board.get("r2").unwrap().fill, "transparent");
        assert_eq!(board.get("l1").unwrap().heads(), [LineEnd::Arrow, LineEnd::Arrow]);

        // Undo reverts the last batch edit across both shapes in one step.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_ne!(core.board().unwrap().get("r1").unwrap().fill, "transparent");
        assert_ne!(core.board().unwrap().get("r2").unwrap().fill, "transparent");
    }

    #[test]
    fn wave_a_icons_are_all_wired_into_panel_trees() {
        fn collect_icons(node: &Node, out: &mut std::collections::BTreeSet<String>) {
            match &node.widget {
                Widget::IconButton { icon, .. } => { out.insert(icon.clone()); }
                Widget::Button { icon: Some(icon), .. } | Widget::ActionButton { icon: Some(icon), .. } => {
                    out.insert(icon.clone());
                }
                Widget::Popover { trigger, .. } => collect_icons(trigger, out),
                _ => {}
            }
            for child in &node.children {
                collect_icons(child, out);
            }
        }

        let mut core = Core::new(Box::new(NullStore), 1);
        let mut rect = make_item(Tool::Rectangle, "r1");
        rect.fill = "transparent".into();
        let mut path = make_item(Tool::Connector, "p1");
        path.kind = Kind::Path;
        path.points = vec![[0., 0.], [100., 0.]];
        core.dispatch(Event::Open(Board::from_items("Board", vec![rect, path], 1).unwrap()), &Default::default());

        let mut icons = std::collections::BTreeSet::new();
        collect_icons(&core.panel(Panel::Dock).unwrap(), &mut icons);

        core.selection = vec!["r1".into()];
        let rect_bar = core.panel(Panel::Selection).unwrap();
        collect_icons(&rect_bar, &mut icons);

        // Stroke styles are Preview-style full-width stroke previews, not icons.
        let styles = rect_bar.find("sel:line:styles").unwrap();
        assert_eq!(styles.children.len(), 4);
        assert!(styles.children.iter().all(|n| matches!(n.widget, Widget::StrokeRow { .. })));

        core.selection = vec!["p1".into()];
        collect_icons(&core.panel(Panel::Selection).unwrap(), &mut icons);

        let expected = [
            "shape-line.svg",
            "shape-arrow.svg",
            "shape-rect.svg",
            "shape-rounded-rect.svg",
            "shape-ellipse.svg",
            "shape-speech-bubble.svg",
            "shape-star.svg",
            "shape-polygon.svg",
        ];
        for name in expected {
            assert!(icons.contains(name), "missing Wave A icon in rendered panel trees: {name}");
        }
    }

    fn stroke_rows<'a>(tree: &'a Node, id: &str) -> Vec<&'a Widget> {
        let rows = tree.find(id).expect("line popover row group");
        rows.children.iter().map(|n| &n.widget).collect()
    }

    #[test]
    fn line_width_rows_preview_each_width_capped_and_labelled() {
        let mut item = make_item(Tool::Rectangle, "r1");
        item.stroke_width = 6.;
        item.stroke = "#cc3344".into();
        let core = core_with(item);
        let tree = core.panel(Panel::Selection).unwrap();
        let rows = stroke_rows(&tree, "sel:line:widths");
        assert_eq!(rows.len(), LINE_WIDTH_PRESETS.len());
        for (row, preset) in rows.iter().zip(LINE_WIDTH_PRESETS) {
            let Widget::StrokeRow { text, value, width, paths, height, color, selected, .. } = row else {
                panic!("width rows must be stroke previews")
            };
            assert!(value.is_empty(), "every row keeps its label in the one left-aligned slot");
            assert_eq!(text, &format!("{preset:.0} pt"));
            assert!((f64::from(*width) - preset.min(f64::from(theme::LINE_PREVIEW_MAX_W))).abs() < 0.01);
            assert!(!paths.is_empty(), "no preview geometry for {preset} pt");
            assert_eq!(*height, theme::LINE_ROW_H, "every popover row has the same height");
            assert_eq!(color, "#cc3344", "previews use the current stroke colour");
            assert_eq!(*selected, (preset - 6.).abs() < 0.01, "check mark on the wrong width");
        }
    }

    #[test]
    fn selected_shape_bar_shows_live_stroke_values_and_swatch_only_triggers() {
        let mut rect = make_item(Tool::Rectangle, "r1");
        rect.stroke_width = 6.;
        rect.stroke = "#cc3344".into();
        rect.fill = "#e2eaff".into();
        let core = core_with(rect);
        let tree = core.panel(Panel::Selection).unwrap();
        let bar = tree.find("selection").unwrap();
        assert_eq!(bar.children.iter().filter(|n| matches!(n.widget, Widget::Divider)).count(), 2);
        let Widget::StrokeButton { text, width, color, .. } = &tree.find("sel:line:trigger").unwrap().widget else {
            panic!("shape bar must show its current stroke");
        };
        assert_eq!(text, "6 pt");
        assert_eq!(*width, 6.);
        assert_eq!(color, "#cc3344");
        let Widget::SwatchButton { label, swatch, .. } = &tree.find("sel:color:stroke:trigger").unwrap().widget else {
            panic!("stroke colour is a chip");
        };
        assert_eq!(label, "Stroke colour", "the hex is tooltip-only, not bar text");
        assert_eq!(swatch, "#cc3344");
        assert!(matches!(
            tree.find("sel:color:fill:trigger").unwrap().widget,
            Widget::SwatchButton { ref swatch, .. } if swatch == "#e2eaff"
        ));
    }

    #[test]
    fn line_popover_has_labelled_width_style_and_arrow_sections() {
        let mut path = make_item(Tool::Connector, "p1");
        path.kind = Kind::Path;
        path.points = vec![[0., 0.], [120., 0.]];
        path.stroke_width = 2.;
        path.stroke = "#cc3344".into();
        path.start_head = Some(LineEnd::Arrow);
        path.end_head = Some(LineEnd::Arrow);
        let mut core = core_with(path);
        core.popover = Some(LINE_POPOVER_ID.into());
        let tree = core.panel(Panel::Selection).unwrap();
        for (id, title) in [
            ("sel:line:width-group", "Width"),
            ("sel:line:style-group", "Style"),
            ("sel:line:heads-group", "Arrows"),
        ] {
            assert!(
                matches!(&tree.find(id).unwrap().widget, Widget::Group { title: t } if t == title),
                "{id} must be the {title} section"
            );
        }
        let style_names: Vec<_> = stroke_rows(&tree, "sel:line:styles")
            .into_iter()
            .map(|row| match row {
                Widget::StrokeRow { text, .. } => text.as_str(),
                _ => panic!("style rows must be stroke previews"),
            })
            .collect();
        assert_eq!(style_names, ["Solid", "Dashed", "Dotted", "Sketchy"]);
        let head_names: Vec<_> = stroke_rows(&tree, "sel:line:heads")
            .into_iter()
            .map(|row| match row {
                Widget::StrokeRow { text, .. } => text.as_str(),
                _ => panic!("arrow rows must be stroke previews"),
            })
            .collect();
        assert_eq!(head_names, ["None", "Start", "End", "Both"]);
        assert!(matches!(
            tree.find("sel:line:shadow").unwrap().widget,
            Widget::Toggle { value: false, .. }
        ));
        let trigger = tree.find("sel:line:trigger").unwrap();
        let Widget::StrokeButton { text, arrow, color, height, .. } = &trigger.widget else {
            panic!("the trigger shows the live stroke");
        };
        assert_eq!(text, "2 pt");
        assert_eq!(arrow, "↔");
        assert_eq!(color, "#cc3344");
        assert_eq!(*height, theme::WEB_TOOLBAR_CTL_H);
    }

    #[test]
    fn draw_bar_is_one_row_without_a_caption_and_with_group_dividers() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        core.dispatch(Event::Run(Action::Tool(Tool::Draw)), &Default::default());
        let tree = core.panel(Panel::Selection).unwrap();
        let bar = tree.find("selection").unwrap();
        let Widget::Row { gap } = bar.widget else { panic!("bar must be one row") };
        assert_eq!(gap, theme::SPACE_8, "8 px gaps between controls");
        let ids: Vec<_> = bar.children.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "sel:bar-grip",
                "sel:draw-mode",
                "sel:pen-brush:popover",
                "sel:tool-divider-mode",
                "sel:line:popover",
                "sel:tool-divider-line",
                "sel:color:stroke:popover",
                "sel:tool-divider-attach",
                "sel:attach-ink",
            ]
        );
        assert!(matches!(
            tree.find("sel:line:trigger").unwrap().widget,
            Widget::StrokeButton { .. }
        ));
        assert!(matches!(
            tree.find("sel:color:stroke:trigger").unwrap().widget,
            Widget::SwatchButton { .. }
        ));
    }

    #[test]
    fn line_menu_shows_and_picks_on_screen_points() {
        // The owner's stroke: a 22 pt highlighter drawn fully zoomed out stores ~825 item units.
        let mut path = make_item(Tool::Draw, "p1");
        path.kind = Kind::Path;
        path.width = 300.;
        path.height = 1.;
        path.points = vec![[0., 0.], [300., 0.]];
        path.stroke = "#ffd64f".into();
        path.highlighter = true;
        let scale = spawn_scale(0.02);
        assert_eq!(scale, 37.5);
        path.stroke_width = 22. * scale;
        let mut core = core_with(path);
        core.set_camera(crate::camera::Camera { x: 0., y: 0., zoom: 0.02, flip_x: false });

        let tree = core.panel(Panel::Selection).unwrap();
        let Widget::StrokeButton { text, width, .. } = &tree.find("sel:line:trigger").unwrap().widget else {
            panic!("the line trigger shows the current width")
        };
        assert_eq!(text, "22 pt");
        assert_eq!(*width, theme::LINE_PREVIEW_MAX_W, "the 165-unit preview is capped");
        let checked: Vec<&str> = stroke_rows(&tree, "sel:line:widths")
            .into_iter()
            .filter_map(|row| match row {
                Widget::StrokeRow { selected: true, text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(checked, ["22 pt"], "the picked preset is checked, not the stored units");

        // The floating bar anchors on the inked box, so it clears the 16.5 px stroke on screen.
        let (anchor, _) = selection_anchor(&core).expect("selection bar anchor");
        assert!((f64::from(anchor[3]) - (825. + 1.) * 0.02).abs() < 0.01, "{anchor:?}");

        // Picking another preset scales it back to the current zoom's item units, past the old
        // 256-unit cap (9 * 37.5 = 337.5) so the picked width really is 9 pt.
        send(&mut core, "sel:line:width:9", Value::Click);
        assert!((core.board().unwrap().get("p1").unwrap().stroke_width - 9. * scale).abs() < 1e-9);
        assert!((core.board().unwrap().get("p1").unwrap().stroke_width - 337.5).abs() < 1e-9);
        assert!(
            (core.defaults_for_slot(DrawMode::Highlighter.slot()).stroke_width - 9.).abs() < 1e-9,
            "the remembered default stays in points for the next spawn"
        );

        // Shapes are spawned with the same scale, so their menu is in points too.
        let mut rect = make_item(Tool::Rectangle, "r1");
        rect.stroke_width = 6. * scale;
        let mut shape_core = core_with(rect);
        shape_core.set_camera(crate::camera::Camera { x: 0., y: 0., zoom: 0.02, flip_x: false });
        let shape_tree = shape_core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            &shape_tree.find("sel:line:trigger").unwrap().widget,
            Widget::StrokeButton { text, .. } if text == "6 pt"
        ));
    }

    #[test]
    fn pen_line_menu_checks_the_nearest_width_preset() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        core.dispatch(Event::Run(Action::Tool(Tool::Draw)), &Default::default());
        core.popover = Some(LINE_POPOVER_ID.into());
        let tree = core.panel(Panel::Selection).unwrap();
        let checked: Vec<_> = stroke_rows(&tree, "sel:line:widths").into_iter()
            .filter_map(|row| match row {
                Widget::StrokeRow { selected: true, width, .. } => Some(*width),
                _ => None,
            })
            .collect();
        assert_eq!(checked, [4.], "the Pen default is a preset, so its own row is checked");
        assert_eq!(core.defaults_for_slot(DrawMode::Pen.slot()).stroke_width, 4.);
    }

    #[test]
    fn line_style_rows_preview_the_expanded_dash_geometry() {
        let core = core_with(make_item(Tool::Rectangle, "r1"));
        let tree = core.panel(Panel::Selection).unwrap();
        let rows = stroke_rows(&tree, "sel:line:styles");
        assert_eq!(rows.len(), 4);
        let path_counts: Vec<usize> = rows.iter().map(|row| match row {
            Widget::StrokeRow { paths, .. } => paths.len(),
            _ => panic!("style rows must be stroke previews"),
        }).collect();
        // Solid is one pass; dashed and dotted are resampled into many segments; sketchy draws two passes.
        assert_eq!(path_counts[0], 1, "solid");
        assert!(path_counts[1] > 1, "dashed preview has no dashes");
        assert!(path_counts[2] > 1, "dotted preview has no dots");
        assert_eq!(path_counts[3], 2, "sketchy draws its two passes");
        for (row, key) in rows.iter().zip(["solid", "dashed", "dotted", "sketchy"]) {
            let Widget::StrokeRow { label, .. } = row else { panic!() };
            // The tooltip is the same localized label the style button used.
            assert!(label.eq_ignore_ascii_case(key));
        }
    }

    #[test]
    fn line_head_rows_preview_arrow_presets_on_head_capable_items() {
        let mut path = make_item(Tool::Connector, "p1");
        path.kind = Kind::Path;
        path.points = vec![[0., 0.], [120., 0.]];
        path.stroke_width = 2.;
        path.start_head = Some(LineEnd::None);
        path.end_head = Some(LineEnd::Arrow);
        let core = core_with(path);
        let tree = core.panel(Panel::Selection).unwrap();
        let rows = stroke_rows(&tree, "sel:line:heads");
        assert_eq!(rows.len(), 4, "none/start/end/both");
        let path_counts: Vec<usize> = rows.iter().map(|row| match row {
            Widget::StrokeRow { paths, .. } => paths.len(),
            _ => panic!("head rows must be stroke previews"),
        }).collect();
        assert_eq!(path_counts, [1, 2, 2, 3], "line plus one chevron per arrow");
        let selected: Vec<bool> = rows.iter().map(|row| matches!(row, Widget::StrokeRow { selected: true, .. })).collect();
        assert_eq!(selected, [false, false, true, false], "check mark on the current arrow preset");
        assert!(tree.find("sel:line:heads:dot").is_none(), "arrow presets only");
    }

    #[test]
    fn properties_side_panel_keeps_selection_bar_visible_for_shapes() {
        for tool in [Tool::Rectangle, Tool::Ellipse] {
            let item = make_item(tool, "s1");
            let mut core = core_with(item);
            core.dialog = Some(Panel::Properties);
            let bar = core.panel(Panel::Selection).expect("shape keeps Selection Bar while Properties is open");
            assert!(bar.find("sel:text-style:popover").is_some());
            assert!(bar.find("sel:color:fill").is_some());
        }
    }

    #[test]
    fn multi_select_rgb_channel_stepper_updates_items_and_records_defaults() {
        let mut r1 = make_item(Tool::Rectangle, "r1");
        r1.shape = Some(ShapeKind::Rectangle);
        r1.stroke = "#102030".into();
        let mut r2 = make_item(Tool::Ellipse, "r2");
        r2.stroke = "#102030".into();

        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![r1, r2], 1).unwrap()), &Default::default());
        core.selection = vec!["r1".into(), "r2".into()];

        send(&mut core, "sel:color:stroke:channel:0", Value::Number(255.));
        assert_eq!(core.board().unwrap().get("r1").unwrap().stroke, "#ff2030");
        assert_eq!(core.board().unwrap().get("r2").unwrap().stroke, "#ff2030");
        assert_eq!(core.defaults_for_slot("shape:rectangle").stroke_color.as_deref(), Some("#ff2030"));
        assert_eq!(core.defaults_for_slot("shape:ellipse").stroke_color.as_deref(), Some("#ff2030"));

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("r1").unwrap().stroke, "#102030");
        assert_eq!(core.board().unwrap().get("r2").unwrap().stroke, "#102030");
    }

    #[test]
    fn media_wrap_annotate_attach_link_and_multi_ungroup_lock() {
        let mut img = make_item(Tool::Rectangle, "img");
        img.kind = Kind::Image;
        let mut core = core_with(img);

        // Single media wrap-in-frame is enabled and creates a frame.
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(tree.find("sel:wrap-frame").unwrap().widget, Widget::Button { disabled: false, .. }));
        send(&mut core, "sel:more:trigger", Value::Click);
        send(&mut core, "sel:wrap-frame", Value::Click);
        assert!(core.popover.is_none());
        assert!(core.board().unwrap().items().iter().any(|n| n.kind == Kind::Frame));

        // Annotate toggles Draw tool on/off.
        send(&mut core, "sel:annotate", Value::Click);
        assert_eq!(core.tool, Tool::Draw);
        send(&mut core, "sel:annotate", Value::Click);
        assert_eq!(core.tool, Tool::Select);

        // Attach link validates http/https, keeps popover open on error, saves valid URL, and clears.
        send(&mut core, "sel:attach-link:trigger", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:attach-link:popover"));
        send(&mut core, "sel:attach-link:url", Value::Text("javascript:alert(1)".into()));
        send(&mut core, "sel:attach-link:save", Value::Click);
        assert_eq!(core.popover_id(), Some("sel:attach-link:popover"));
        assert!(core.board().unwrap().get("img").unwrap().url.is_none());
        send(&mut core, "sel:attach-link:url", Value::Text("https://example.com/ref".into()));
        send(&mut core, "sel:attach-link:save", Value::Click);
        assert_eq!(core.popover_id(), None);
        assert_eq!(core.board().unwrap().get("img").unwrap().url.as_deref(), Some("https://example.com/ref"));
        send(&mut core, "sel:attach-link:trigger", Value::Click);
        send(&mut core, "sel:attach-link:clear", Value::Click);
        assert!(core.board().unwrap().get("img").unwrap().url.is_none());

        // Multi-select shows Ungroup when grouped, and Lock icon reflects locked state.
        let a = make_item(Tool::Rectangle, "a");
        let b = make_item(Tool::Rectangle, "b");
        core.dispatch(Event::Open(Board::from_items("Board", vec![a, b], 1).unwrap()), &Default::default());
        core.selection = vec!["a".into(), "b".into()];
        send(&mut core, "sel:group", Value::Click);
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(tree.find("sel:ungroup").is_some());
        send(&mut core, "sel:ungroup", Value::Click);
        assert!(core.board().unwrap().get("a").unwrap().group.is_none());
        send(&mut core, "sel:lock", Value::Click);
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:lock").unwrap().widget,
            Widget::IconButton { ref icon, selected: true, .. } if icon == "unlock.svg"
        ));
    }

    #[test]
    fn note_links_formatting_checklist_and_group_lock_controls() {
        let mut note = make_item(Tool::Note, "note");
        note.kind = Kind::Note;
        note.text = "Check item".into();
        let mut target = make_item(Tool::Note, "target");
        target.kind = Kind::Note;
        target.text = "Plain".into();
        let g1 = make_item(Tool::Rectangle, "g1");
        let g2 = make_item(Tool::Rectangle, "g2");

        let mut core = core_with(note.clone());
        core.dispatch(
            Event::Open(Board::from_items("Board", vec![note, target, g1, g2], 1).unwrap()),
            &Default::default(),
        );
        core.selection = vec!["note".into()];

        // Note attach-link enables LINK_POPOVER_ID on notes and validates HTTP(S) + local/.pur links.
        assert!(crate::text::validate_link_target("../refs/palette.pur").is_ok());
        assert!(crate::text::validate_link_target("file:///tmp/notes.txt").is_ok());
        send(&mut core, "sel:attach-link:trigger", Value::Click);
        assert_eq!(core.popover_id(), Some(LINK_POPOVER_ID));
        send(&mut core, "sel:attach-link:url", Value::Text("https://example.com/ref".into()));
        send(&mut core, "sel:attach-link:save", Value::Click);
        assert_eq!(core.popover_id(), None);
        assert_eq!(core.board().unwrap().get("note").unwrap().url.as_deref(), Some("https://example.com/ref"));
        let effects = send(&mut core, "sel:attach-link:open", Value::Click);
        assert!(effects.iter().any(|e| matches!(e, Effect::OpenUrl(u) if u == "https://example.com/ref")));

        // Checklist, line spacing, auto-size, compact note style, and copy/paste formatting.
        send(&mut core, "sel:checklist", Value::Click);
        assert_eq!(core.board().unwrap().get("note").unwrap().text, "☐ Check item");
        send(&mut core, "sel:line-height", Value::Text("1.6x".into()));
        send(&mut core, "sel:para-top", Value::Text("6".into()));
        send(&mut core, "sel:para-bottom", Value::Text("10".into()));
        let n_tf = core.board().unwrap().get("note").unwrap().text_format.as_ref().unwrap();
        assert_eq!(n_tf.paras[0].line_height, 1.6);
        assert_eq!(n_tf.paras[0].top, 6.);
        assert_eq!(n_tf.paras[0].bottom, 10.);

        let was_auto = core.board().unwrap().get("note").unwrap().text_box.is_none();
        send(&mut core, "sel:auto-size", Value::Click);
        assert_eq!(core.board().unwrap().get("note").unwrap().text_box.is_none(), !was_auto);
        send(&mut core, "sel:note-style", Value::Click);
        assert!(core.board().unwrap().get("note").unwrap().compact);

        send(&mut core, "sel:copy-format", Value::Click);
        core.selection = vec!["target".into()];
        send(&mut core, "sel:paste-format", Value::Click);
        let t_tf = core.board().unwrap().get("target").unwrap().text_format.as_ref().unwrap();
        assert_eq!(t_tf.paras[0].line_height, 1.6);
        assert_eq!(t_tf.paras[0].top, 6.);

        // Group bar exposes sel:group-lock and toggles Group.locked on click.
        core.selection = vec!["g1".into(), "g2".into()];
        send(&mut core, "sel:group", Value::Click);
        let gid = core.board().unwrap().get("g1").unwrap().group.clone().unwrap();
        assert!(!core.board().unwrap().groups().get(&gid).unwrap().locked);
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:group-lock").unwrap().widget,
            Widget::IconButton { selected: false, .. }
        ));
        send(&mut core, "sel:group-lock", Value::Click);
        assert!(core.board().unwrap().groups().get(&gid).unwrap().locked);
        let tree = core.panel(Panel::Selection).unwrap();
        assert!(matches!(
            tree.find("sel:group-lock").unwrap().widget,
            Widget::IconButton { selected: true, .. }
        ));
        send(&mut core, "sel:group-lock", Value::Click);
        assert!(!core.board().unwrap().groups().get(&gid).unwrap().locked);
    }

    #[test]
    fn multi_selection_box_matches_visible_union_on_9682_pur_and_agrees_with_bounds_consumers() {
        if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/9682.pur")).exists() { eprintln!("skipped: private fixture fixtures/9682.pur is not in this checkout"); return; }
        let pur_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/9682.pur");
        let bytes = std::fs::read(&pur_path).expect("read fixtures/9682.pur");
        let imported = ref_import::pur(&bytes).expect("import 9682.pur");

        let cropped: Vec<&BoardNode> = imported
            .items
            .iter()
            .filter(|n| n.kind == Kind::Image && !n.hidden && n.crop.is_some())
            .collect();
        assert!(!cropped.is_empty(), "9682.pur should contain cropped images");

        // Pick 6 spatially clustered small images (including cropped ones) like the screenshot.
        let mut anchor = cropped[0];
        for c in &cropped {
            if c.width.max(c.height) < anchor.width.max(anchor.height) {
                anchor = c;
            }
        }
        let mut by_dist: Vec<(&BoardNode, f64)> = imported
            .items
            .iter()
            .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif) && !n.hidden)
            .map(|n| {
                let dx = (n.x + n.width / 2.) - (anchor.x + anchor.width / 2.);
                let dy = (n.y + n.height / 2.) - (anchor.y + anchor.height / 2.);
                (n, dx.hypot(dy))
            })
            .collect();
        by_dist.sort_by(|a, b| a.1.total_cmp(&b.1));
        let picked: Vec<BoardNode> = by_dist.into_iter().take(6).map(|(n, _)| n.clone()).collect();
        assert_eq!(picked.len(), 6);
        assert!(picked.iter().any(|n| n.crop.is_some()), "selection includes cropped .pur images");

        let ids: Vec<String> = picked.iter().map(|n| n.id.clone()).collect();
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("9682", imported.items, 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());

        // Compute world union of the 6 picked items using arrange::bounds (rotated visible boxes).
        let world_boxes: Vec<[f64; 4]> = picked.iter().map(crate::arrange::bounds).collect();
        let wl = world_boxes.iter().map(|b| b[0]).fold(f64::INFINITY, f64::min);
        let wt = world_boxes.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
        let wr = world_boxes.iter().map(|b| b[0] + b[2]).fold(f64::NEG_INFINITY, f64::max);
        let wb = world_boxes.iter().map(|b| b[1] + b[3]).fold(f64::NEG_INFINITY, f64::max);
        let (ww, wh) = (wr - wl, wb - wt);

        // Set camera so the 6-item cluster spans ~150 logical px tall on screen (< old MULTI_MIN_H = 468).
        let zoom = (120.0 / wh.max(1.0)).clamp(crate::camera::ZOOM_MIN, 1.0);
        let cam = Camera {
            x: 640.0 - (wl + ww / 2.0) * zoom,
            y: 400.0 - (wt + wh / 2.0) * zoom,
            zoom,
            flip_x: false,
        };
        core.set_camera(cam);
        core.selection = ids.clone();

        let expected = cam.rect_to_screen([wl, wt, ww, wh]).map(|v| v as f32);
        let actual = core.multi_selection_box().expect("multi_selection_box");
        for i in 0..4 {
            assert!(
                (actual[i] - expected[i]).abs() < 0.5,
                "multi_selection_box[{i}]={} != expected {} (actual={actual:?}, expected={expected:?})",
                actual[i],
                expected[i],
            );
        }
        let (anchor_box, _) = selection_anchor(&core).expect("selection_anchor");
        for i in 0..4 {
            assert!((anchor_box[i] - expected[i]).abs() < 0.5);
        }

        // Export of selection uses the exact same world union (+ PNG_PADDING).
        let png_rect = crate::export::export_png(&core)
            .into_iter()
            .find_map(|e| match e {
                Effect::RenderPng { rect, .. } => Some(rect),
                _ => None,
            })
            .expect("RenderPng");
        let pad = crate::export::PNG_PADDING;
        for (a, e) in png_rect.iter().zip([wl - pad, wt - pad, ww + pad * 2., wh + pad * 2.]) {
            assert!((a - e).abs() < 1e-4, "export rect {png_rect:?} != expected");
        }

        // Snapping (`apply_move_snap`) computes the moving union with the exact same visible bounds.
        let mut target = make_item(Tool::Rectangle, "snap-target");
        target.x = wl - 200.0 / zoom;
        target.y = wt;
        target.width = 200.0 / zoom;
        target.height = wh;
        let mut snap_items = picked.clone();
        snap_items.push(target);
        let mut snap_core = Core::new(Box::new(NullStore), 1);
        snap_core.dispatch(Event::Open(Board::from_items("Snap", snap_items, 1).unwrap()), &Default::default());
        snap_core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        snap_core.set_camera(cam);
        let mut moving = picked.clone();
        let dx_near = 3.0 / zoom;
        for n in &mut moving {
            n.x += dx_near;
        }
        let guides = crate::drag_view::apply_move_snap(&snap_core, &mut moving, false);
        assert!(!guides.is_empty(), "expected smart guide snapping to target right edge at wl");
        let snapped_left = moving.iter().map(|n| crate::arrange::bounds(n)[0]).fold(f64::INFINITY, f64::min);
        assert!(
            (snapped_left - wl).abs() < 1e-4,
            "snapped union left {snapped_left} != {wl}",
        );

        // Align left uses the exact same visible bounds (all selected items land at wl).
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Arrange(crate::arrange::Layout::Left)), &state);
        for id in &ids {
            let n = core.board().unwrap().get(id).unwrap();
            if !n.locked {
                let b = crate::arrange::bounds(n);
                assert!((b[0] - wl).abs() < 1e-6, "aligned left {} != {wl}", b[0]);
            }
        }
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);

        // Explicit zoom-to-selection fits camera to the exact same world union.
        let cam_before = core.camera();
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::FitSelection), &state);
        let cam_after = core.camera();
        assert_ne!(cam_after, cam_before, "explicit FitSelection must move the camera");
        let expected_cam = Camera::fit_flipped([wl, wt, wr, wb], [0., 0., 1280., 800.], false);
        assert!((cam_after.x - expected_cam.x).abs() < 1e-6);
        assert!((cam_after.y - expected_cam.y).abs() < 1e-6);
        assert!((cam_after.zoom - expected_cam.zoom).abs() < 1e-6);
    }
}

const ARRANGE: [(&str, &str, crate::arrange::Layout); 13] = {
    use crate::arrange::Layout::*;
    [("fit", tr_key("Smart fit"), Fit), ("justify", tr_key("Justified rows"), Justify), ("pack", tr_key("Pack selection"), Pack), ("grid", tr_key("Grid"), Grid), ("row", tr_key("Row"), Row), ("column", tr_key("Column"), Column),
     ("align:left", tr_key("Align left"), Left), ("align:center-h", tr_key("Centre horizontally"), CenterH),
     ("align:center-v", tr_key("Centre vertically"), CenterV), ("align:dist-h", tr_key("Distribute horizontally"), DistributeH),
     ("equal:size", tr_key("Equal size"), Size), ("equal:width", tr_key("Equal width"), Width), ("equal:height", tr_key("Equal height"), Height)]
};
const SORT: [(&str, &str, crate::arrange::Layout); 5] = {
    use crate::arrange::Layout::*;
    [
        ("sort:color", "Sort by colour", Color),
        ("sort:name", "Sort by name", Name),
        ("sort:addition", "Sort by date added", Addition),
        ("sort:random", "Shuffle", Random),
        ("sort:reverse", "Reverse order", Reverse),
    ]
};
fn multi_controls(core: &Core) -> Node {
    let open = core.popover.as_deref() == Some("sel:arrange:popover");
    let read_only = !core.caps.edit || crate::sync::read_only(core);
    let group_locked = core.ui_state(false, false).group_locked;
    let items: Vec<&BoardNode> = core
        .board
        .as_ref()
        .map(|b| core.selection.iter().filter_map(|id| b.get(id)).collect())
        .unwrap_or_default();
    let has_group = items.iter().any(|n| n.group.is_some());
    let same_group = has_group
        && core.board.as_ref().is_some_and(|board| {
            items
                .first()
                .and_then(|n| board.item_outermost_group(n))
                .is_some_and(|g| items.iter().all(|n| board.item_outermost_group(n) == Some(g)))
        });
    let all_locked = !items.is_empty() && items.iter().all(|n| n.locked);
    let lock_icon = if all_locked { "unlock.svg" } else { "lock.svg" };
    let lock_tip = core.shortcut_tooltip(
        if all_locked { "Unlock selection" } else { "Lock selection" },
        Action::ToggleLock,
    );

    let images: Vec<&BoardNode> = items.iter().copied().filter(|n| crate::transform::is_image(n)).collect();
    let media_items: Vec<&BoardNode> = items.iter().copied()
        .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video))
        .collect();
    let mut menu = Vec::new();
    let icons = ["arrange-fit.svg", "arrange-justify.svg", "arrange-pack.svg", "arrange-grid.svg", "arrange-row.svg", "arrange-column.svg", "align-left.svg",
        "align-center-h.svg", "align-center-v.svg", "distribute-h.svg", "equal-size.svg", "arrange-row.svg", "arrange-column.svg"];
    for (i, (key, label, _)) in ARRANGE.iter().enumerate() {
        if i == 6 || i == 10 { menu.push(Node::leaf(format!("sel:arrange:sep-{i}"), Widget::Divider)); }
        menu.push(Node::leaf(format!("sel:arrange:{key}"), Widget::Button {
            label: tr_str(label).into_owned(), icon: Some(icons[i].into()), shortcut: None,
            selected: core.setting_drafts.get(":props:arrange").is_some_and(|s| s == key),
            disabled: false, danger: false, swatch: None,
        }));
    }
    let sort_icons = ["tool-swatch.svg", "tool-text.svg", "history.svg", "refresh.svg", "switch-type.svg"];
    let mut sort_rows = Vec::new();
    for (i, (key, label, layout)) in SORT.iter().enumerate() {
        if !core.caps.allows(Action::Arrange(*layout)) {
            continue;
        }
        sort_rows.push(Node::leaf(format!("sel:arrange:{key}"), Widget::Button {
            label: (*label).into(), icon: Some(sort_icons[i].into()), shortcut: None,
            selected: false, disabled: read_only || all_locked, danger: false, swatch: None,
        }));
    }
    if !sort_rows.is_empty() {
        menu.push(Node::leaf("sel:arrange:sep-sort", Widget::Divider));
        menu.extend(sort_rows);
    }
    if images.len() >= 2 {
        let can_match = !read_only && images[1..].iter().any(|n| !n.locked);
        menu.push(Node::leaf("sel:arrange:sep-match", Widget::Divider));
        for (id, label, icon) in [
            ("sel:match-width", tr("Match width"), "arrange-row.svg"),
            ("sel:match-height", tr("Match height"), "arrange-column.svg"),
            ("sel:match-area", tr("Match area"), "equal-size.svg"),
        ] {
            menu.push(Node::leaf(id, Widget::Button {
                label: label.into_owned(), icon: Some(icon.into()), shortcut: None,
                selected: false, disabled: !can_match, danger: false, swatch: None,
            }));
        }
    }
    let count_s = core.selection.len().to_string();
    let mut children = vec![
        Node::leaf("sel:count", Widget::Text { text: trf("{count} selected", &[("count", &count_s)]), tone: Tone::Normal }),
        Node::leaf("sel:multi-sep", Widget::Divider),
    ];
    if same_group {
        children.push(icon_button("sel:ungroup", "ungroup.svg", &tr("Ungroup selection"), true, read_only));
    } else {
        children.push(icon_button("sel:group", "group.svg", &tr("Group selection"), false, read_only));
        if has_group {
            children.push(icon_button("sel:ungroup", "ungroup.svg", &tr("Ungroup selection"), false, read_only));
        }
    }
    let outer_group_locked = if same_group {
        core.board.as_ref().and_then(|board| {
            let gid = items.first().and_then(|n| board.item_outermost_group(n))?;
            board.groups().get(gid).map(|g| g.locked)
        })
    } else {
        None
    };
    if let Some(gl) = outer_group_locked.or(group_locked) {
        let tip = core.shortcut_tooltip(
            if gl { "Unlock group" } else { "Lock group" },
            Action::ToggleGroupLock,
        );
        let icon = if gl { "unlock.svg" } else { "lock.svg" };
        children.push(icon_button("sel:group-lock", icon, &tip, gl, read_only));
    }
    if detach_offered(core) {
        children.push(detach_ink_button(read_only || core.editing_text));
    }
    children.push(Node::with("sel:arrange:popover", Widget::Popover {
        trigger: Box::new(Node::leaf("sel:arrange:trigger", Widget::Button { label: tr("Arrange").into_owned(), icon: Some("arrange-grid.svg".into()),
            shortcut: None, selected: open, disabled: false, danger: false, swatch: None })), open, width: None,
    }, vec![Node::with("sel:arrange:menu", Widget::Menu, menu)]));
    let mut extra_more = Vec::new();
    let mut more_gray_pixel: Vec<Node> = Vec::new();
    if group_locked.is_some() || !media_items.is_empty() {
        children.push(Node::leaf("sel:multi-img-sep", Widget::Divider));
        if !media_items.is_empty() {
            let unlocked_media: Vec<&BoardNode> = media_items.iter().copied().filter(|n| !n.locked).collect();
            let media_locked = read_only || unlocked_media.is_empty();
            let all_gray = !unlocked_media.is_empty() && unlocked_media.iter().all(|n| n.grayscale);
            let all_nearest = !unlocked_media.is_empty() && unlocked_media.iter().all(|n| n.nearest);
            let any_cropped = unlocked_media.iter().any(|n| crate::transform::has_crop(n));
            let any_raw = unlocked_media.iter().any(|n| raw_dims(core, n).is_some());
            more_gray_pixel = vec![
                more_button(core, "sel:grayscale", "Grayscale", "grayscale.svg", Some(Action::ToggleGrayscale), all_gray, media_locked),
                more_button(core, "sel:pixel-sharp", "Pixel-art sharp", "pixel-sharp.svg", Some(Action::PixelArtSharp), all_nearest, media_locked),
            ];
            extra_more.extend([
                Node::leaf("sel:raw-size", Widget::Button {
                    label: tr("Reset to raw size").into(), icon: Some("fit-all.svg".into()),
                    shortcut: core.shortcut_display(Action::RawSize).or_else(|| Some("1:1".into())),
                    selected: false, disabled: media_locked || !any_raw, danger: false, swatch: None,
                }),
                Node::leaf("sel:reset-crop", Widget::Button {
                    label: tr("Reset crop").into(), icon: Some("crop.svg".into()),
                    shortcut: core.shortcut_display(Action::ResetCrop),
                    selected: false, disabled: media_locked || !any_cropped, danger: false, swatch: None,
                }),
            ]);
        }
        let transform_locked = read_only || group_locked.unwrap_or(all_locked);
        extra_more.extend([
            more_button(core, "sel:flip-h", "Flip horizontally", "flip-horizontal.svg", Some(Action::FlipHorizontal), false, transform_locked),
            more_button(core, "sel:flip-v", "Flip vertically", "flip-vertical.svg", Some(Action::FlipVertical), false, transform_locked),
        ]);
        if group_locked.is_some() || !images.is_empty() {
            let unlocked_images: Vec<&BoardNode> = images.iter().copied().filter(|n| !n.locked).collect();
            let rotate_locked = read_only || group_locked.unwrap_or(unlocked_images.is_empty());
            let any_rotated = if group_locked.is_some() {
                items.iter().any(|n| n.rotation != 0.0)
            } else {
                unlocked_images.iter().any(|n| n.rotation != 0.0)
            };
            extra_more.extend([
                more_button(core, "sel:rotate-left", "Rotate 90° left", "rotate-left.svg", Some(Action::RotateLeft), false, rotate_locked),
                more_button(core, "sel:rotate-right", "Rotate 90° right", "rotate-right.svg", Some(Action::RotateRight), false, rotate_locked),
            ]);
            extra_more.push(Node::leaf("sel:reset-rotation", Widget::Button {
                label: tr("Reset rotation").into_owned(), icon: Some("reset.svg".into()), shortcut: None,
                selected: false, disabled: rotate_locked || !any_rotated, danger: false, swatch: None,
            }));
        }
        if let Some(gl) = group_locked {
            extra_more.push(Node::leaf("sel:reset-transform", Widget::Button {
                label: tr("Reset transform").into_owned(), icon: Some("reset.svg".into()),
                shortcut: core.shortcut_display(Action::ResetTransform),
                selected: false, disabled: read_only || gl, danger: false, swatch: None,
            }));
        }
    }
    let markup_items: Vec<&BoardNode> = items
        .iter()
        .copied()
        .filter(|n| matches!(n.kind, Kind::Rectangle | Kind::Ellipse | Kind::Path | Kind::Connector))
        .collect();
    if !markup_items.is_empty() {
        let markup_locked = read_only || markup_items.iter().all(|n| n.locked);
        let sample = markup_items.iter().copied().find(|n| !n.locked).unwrap_or(markup_items[0]);
        let heads = markup_items
            .iter()
            .copied()
            .find(|n| n.has_heads())
            .map(|n| {
                let [s, e] = n.heads();
                (s, e)
            });
        children.push(Node::leaf("sel:multi-markup-sep", Widget::Divider));
        children.push(line_popover_control(
            core,
            sample.stroke_width,
            sample.stroke_style,
            heads,
            &sample.stroke,
            sample.shadow,
            markup_locked,
            spawn_scale(core.camera.zoom),
        ));
        children.push(color_control_raw(
            core,
            ColorTarget::StrokeColor,
            &sample.stroke,
            false,
            markup_locked,
        ));
        if let Some(shape) = markup_items
            .iter()
            .copied()
            .find(|n| matches!(n.kind, Kind::Rectangle | Kind::Ellipse))
        {
            children.push(color_control_raw(
                core,
                ColorTarget::ShapeFill,
                &shape.fill,
                false,
                markup_locked,
            ));
            children.push(Node::leaf("sel:multi-markup-style-sep", Widget::Divider));
            let mut text_sample = shape.clone();
            text_sample.locked = markup_locked;
            children.push(text_style_popover_item(core, &text_sample));
        }
    }
    extra_more.extend(more_gray_pixel);
    extra_more.push(Node::leaf("sel:wrap-frame", Widget::Button {
        label: tr("Wrap in frame").into_owned(), icon: Some("tool-frame.svg".into()), shortcut: None,
        selected: false, disabled: read_only || all_locked, danger: false, swatch: None,
    }));
    if let Some(group) = core.fill_picker_group() {
        children.push(group_fill_control(core, &group));
    }
    children.extend([
        icon_button("sel:lock", lock_icon, &lock_tip, all_locked, read_only),
        icon_button("sel:properties", "sliders.svg", &tr("Properties"), core.dialog == Some(crate::ui::Panel::Properties), false),
        more_menu(core, all_locked, extra_more, None),
    ]);
    Node::with("selection", Widget::Row { gap: toolbar_gap(core) }, children)
}
fn crop_controls(core: &Core, item: &BoardNode) -> Node {
    Node::with("selection", Widget::Row { gap: toolbar_gap(core) }, vec![
        Node::leaf("sel:crop:name", Widget::Text { text: core.source_name(item).unwrap_or(&item.name).into(), tone: Tone::Normal }),
        Node::leaf("sel:crop:sep", Widget::Divider),
        icon_button("sel:crop", "crop.svg", &tr("Crop mode"), true, false),
        crop_shape_pills(core.crop_shape()),
        Node::leaf("sel:crop:reset", Widget::ActionButton { label: tr("Reset crop").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Ghost, disabled: false }),
        Node::leaf("sel:crop:dims", Widget::Text { text: core.crop_dimensions(item), tone: Tone::Muted }),
    ])
}

impl Core {
    /// Whether the selected media is being cropped.
    pub fn cropping(&self) -> bool { self.crop_mode }
    /// Pixel dimensions of the crop in the original source.
    pub fn crop_dimensions(&self, item: &BoardNode) -> String {
        let (w, h) = self.source_size(item).unwrap_or((item.width, item.height));
        let c = item.crop.unwrap_or([0., 0., 1., 1.]);
        format!("{} × {}", (w * c[2]).round(), (h * c[3]).round())
    }
    /// Crop pixel badge shown underneath the active crop window.
    pub fn crop_badge(&self, item: &BoardNode) -> String { format!("{} px", self.crop_dimensions(item)) }
}

impl Core {
    /// Multi-selection bounding box in screen coordinates: matches the transform frame of an
    /// ungrouped multi-selection (or selected group) at the shown camera, falling back to the union
    /// of visible selected items when nothing in the selection can scale.
    pub fn multi_selection_box(&self) -> Option<[f32; 4]> {
        if !self.caps.edit || self.waiting_for_access() || self.selection.len() < 2 { return None; }
        if self.board.is_none() { return None; }
        let cam = self.shown_camera();
        // A selected group is drawn with its padded background frame when it has a fill: the outline,
        // the handles and the toolbar anchor must all sit on that rect, so the box the user sees and
        // drags (the group side handle) is also the rect the press hit-tests.
        if let Some(frame) = self.selected_group_frame(cam.zoom) {
            return Some(cam.rect_to_screen([frame.x, frame.y, frame.width, frame.height]).map(|v| v as f32));
        }
        if let Some(frame) = self.multi_scale_frame(cam.zoom) {
            return Some(cam.rect_to_screen([frame.x, frame.y, frame.width, frame.height]).map(|v| v as f32));
        }
        let boxes: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| self.render_item_by_id(id))
            .filter(|n| self.modes().shows(n))
            .map(|n| screen_box(&n, cam))
            .collect();
        if boxes.len() < 2 { return None; }
        let l = boxes.iter().map(|b| b[0]).fold(f32::INFINITY, f32::min);
        let t = boxes.iter().map(|b| b[1]).fold(f32::INFINITY, f32::min);
        let r = boxes.iter().map(|b| b[0]+b[2]).fold(f32::NEG_INFINITY, f32::max);
        let bottom = boxes.iter().map(|b| b[1]+b[3]).fold(f32::NEG_INFINITY, f32::max);
        Some([l, t, r - l, bottom - t])
    }
    /// Equal horizontal gap labels between selected items; arbitrary spacing has no equal-gap badges.
    pub fn selection_gaps(&self) -> Vec<([f32; 2], String)> {
        if self.waiting_for_access() || self.board.is_none() { return Vec::new(); }
        let mut boxes: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| self.render_item_by_id(id))
            .filter(|n| self.modes().shows(n))
            .map(|n| screen_box(&n, self.shown_camera()))
            .collect();
        if boxes.len() < 3 { return Vec::new(); }
        boxes.sort_by(|a,b| a[0].total_cmp(&b[0]));
        let gaps: Vec<_> = boxes.windows(2).map(|b| b[1][0]-b[0][0]-b[0][2]).collect();
        if gaps[0] <= 0. || gaps.iter().any(|g| (*g-gaps[0]).abs()>0.5) { return Vec::new(); }
        boxes.windows(2).enumerate().map(|(i,b)| ([b[0][0]+b[0][2]+gaps[i]/2., b[0][1]+b[0][3]/2.], format!("{} px", gaps[i].round()))).collect()
    }
}

/// Clear colour action of `16-selection-text.html`.
pub const NO_FILL: &str = tr_key("No fill");
/// Tooltip shown on the selection bar Alt text pill (`sel:alt`).
pub const ALT_TOOLTIP: &str = tr_key("Alt text and caption");
/// Tooltip shown on the selection bar 1:1 raw size pill (`sel:raw-size`).
pub const RAW_SIZE_TOOLTIP: &str = tr_key("Reset to raw size (1:1)");
