//! Screen-space DOM overlay list built from `ref-core` presentation data.
//!
//! Covers the chrome that sits above the canvas frame on web (spec 6.3): drag ghosts and active ring,
//! snap and alignment guides, X/Y and angle HUDs, snap pill, gap badges, text selection and caret,
//! crop frame and badge, peer cursors and selections, media badges and captions, selection dimensions,
//! plus the mouse cursor name and floating-panel anchors (`selectionBox`, `topLabelLift`, `contextMenuAt`).
use crate::scene::frame_covered;
use ref_core::select::CanvasCursor;
use ref_core::{Core, theme};
use ref_editor::{Kind, Node as Item};
use serde::Serialize;

/// Maximum number of individual drag ghost rectangles emitted before collapsing into one union box.
pub const MAX_GHOSTS: usize = 64;

/// Complete DOM overlay description for one animation frame (`serde`, camelCase).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overlay {
    /// Mouse cursor name derived from [`ref_core::select::CanvasCursor`] (`"default"`, `"grab"`,
    /// `"grabbing"`, `"crosshair"`, `"ew-resize"`, `"ns-resize"`, `"nwse-resize"`, `"nesw-resize"`,
    /// or `"rotate-<deg>"` in 15° steps).
    pub cursor: String,
    /// Axis-aligned screen bounding box `[x, y, width, height]` of the active selection for placing
    /// `Panel::Selection` on desktop/tablet widths, or `None` when nothing is selected.
    pub selection_box: Option<[f32; 4]>,
    /// Extra vertical clearance above `selection_box[1]` for frame or page headings.
    pub top_label_lift: f32,
    /// Stable item and camera key used to pin the toolbar during a text edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_edit_key: Option<String>,
    /// Screen position `[x, y]` of the open context menu (`Panel::ContextMenu`), if open.
    pub context_menu_at: Option<[f32; 2]>,
    /// Flat list of screen-space overlay primitives in back-to-front paint order.
    pub parts: Vec<Part>,
}

/// How a [`Part::Label`] is anchored relative to its `at` coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LabelAnchor {
    /// `at` is the label's top-left corner (`left: x; top: y`).
    TopLeft,
    /// `at` is the midpoint of the label's top edge (`left: x; top: y; translateX(-50%)`).
    TopCenter,
    /// `at` is the label's centre (`left: x; top: y; translate(-50%, -50%)`).
    Center,
    /// `at` is the label's bottom-left corner (`left: x; top: y; translateY(-100%)`).
    BottomLeft,
    /// `at` is the label's bottom-right corner (`left: x; top: y; translate(-100%, -100%)`).
    BottomRight,
    /// `at` is `[right, bottom]` inset from the overlay viewport's bottom-right corner.
    ViewportBottomRight,
}

/// Visual preset for a [`Part::Label`] so the shell applies matching theme typography and padding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LabelStyle {
    /// Drag X/Y coordinate HUD or rotate angle HUD (mono readout + optional secondary hint/snap).
    Hud,
    /// Quiet translucent mode pill (e.g. "Snap to grid").
    QuietPill,
    /// Compact monospace chip (gap marker, crop pixel dimensions, selection dimensions).
    Badge,
    /// Video/GIF playback status chip in an item corner.
    MediaBadge,
    /// Collaborator name tag attached to a peer selection frame.
    PeerTag,
    /// Plain muted caption centred below a media item.
    Caption,
}

/// One screen-space primitive drawn by the DOM overlay layer.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Part {
    /// Axis-aligned rectangle with optional fill, border, corner radius and dashed stroke.
    #[serde(rename_all = "camelCase")]
    Rect {
        key: String,
        rect: [f32; 4],
        #[serde(skip_serializing_if = "Option::is_none")]
        fill: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stroke: Option<String>,
        stroke_width: f32,
        radius: f32,
        dashed: bool,
        /// Clockwise rotation in radians about the rect centre (text selection of a rotated item).
        #[serde(skip_serializing_if = "is_zero")]
        angle: f32,
    },
    /// Straight screen-space line segment.
    #[serde(rename_all = "camelCase")]
    Line {
        key: String,
        from: [f32; 2],
        to: [f32; 2],
        color: String,
        width: f32,
        dashed: bool,
    },
    /// Text pill, badge, HUD, peer tag or caption.
    #[serde(rename_all = "camelCase")]
    Label {
        key: String,
        at: [f32; 2],
        anchor: LabelAnchor,
        style: LabelStyle,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        secondary: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        bg: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        border: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        dot: Option<String>,
        opacity: f32,
    },
    /// Collaborator arrow cursor with name tag.
    #[serde(rename_all = "camelCase")]
    Cursor {
        key: String,
        at: [f32; 2],
        name: String,
        color: String,
        edge: String,
        ink: String,
        opacity: f32,
    },
    /// Text editing caret rectangle (also anchors the hidden `<textarea>` IME sink on web).
    #[serde(rename_all = "camelCase")]
    Caret {
        key: String,
        rect: [f32; 4],
        color: String,
        collapsed: bool,
        /// Clockwise rotation in radians about the rect centre (caret of a rotated item).
        #[serde(skip_serializing_if = "is_zero")]
        angle: f32,
        /// Distance of the baseline below the top of `rect` (the pivot of `slant`).
        #[serde(skip_serializing_if = "is_zero")]
        baseline: f32,
        /// Rightward lean in radians about the baseline (italic runs); `rect` stays the upright box.
        #[serde(skip_serializing_if = "is_zero")]
        slant: f32,
    },
}

/// CSS colour of a run's stored `#rrggbb[aa]` text colour, forced opaque (the caret never fades).
pub fn caret_css_color(raw: &str) -> Option<String> {
    let (rgb, _) = ref_core::color::parse_hex_alpha(raw)?;
    Some(css_color(ref_core::color::rgb_u32(rgb)))
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

/// Map a core [`CanvasCursor`] into a CSS/web cursor name.
///
/// Resize cursors quantize to the 4 CSS bidirectional resize cursors (`ew`, `nwse`, `ns`, `nesw`)
/// matching desktop; rotate cursors quantize to 15° steps (`"rotate-0"`..`"rotate-345"`).
pub fn cursor_name(cursor: CanvasCursor) -> String {
    match cursor {
        CanvasCursor::Default => "default".into(),
        CanvasCursor::Grab => "grab".into(),
        CanvasCursor::Grabbing => "grabbing".into(),
        CanvasCursor::Crosshair => "crosshair".into(),
        CanvasCursor::Resize(deg) => match ((deg.rem_euclid(180.0) / 45.0).round() as usize) % 4 {
            0 => "ew-resize".into(),
            1 => "nwse-resize".into(),
            2 => "ns-resize".into(),
            _ => "nesw-resize".into(),
        },
        CanvasCursor::Rotate(deg) => {
            let step = (((deg.rem_euclid(360.0) / 15.0).round() as u32) % 24) * 15;
            format!("rotate-{step}")
        }
    }
}

/// Build the screen-space DOM overlay list from `core` (without hover pointer or explicit viewport size).
pub fn overlay(core: &Core) -> Overlay {
    overlay_with(core, None, None, false)
}

/// Build the screen-space DOM overlay list from `core` with optional logical viewport size,
/// hover pointer position, and spacebar pan state.
pub fn overlay_with(
    core: &Core,
    viewport: Option<[f32; 2]>,
    pointer: Option<[f64; 2]>,
    space: bool,
) -> Overlay {
    let cursor = cursor_name(core.canvas_cursor(pointer, space));
    if !core.board_visible() || core.waiting_for_access() {
        return Overlay {
            cursor,
            selection_box: None,
            top_label_lift: 0.0,
            selection_edit_key: None,
            context_menu_at: None,
            parts: Vec::new(),
        };
    }

    let context_menu_at = ref_core::panels::context::position(core).map(|(pos, _)| pos);
    let (selection_box, top_label_lift) = ref_core::panels::selection::selection_anchor(core)
        .map_or((None, 0.0), |(b, l)| (Some(b), l));

    if core.modes().slideshow.is_some() {
        return Overlay {
            cursor,
            selection_box: None,
            top_label_lift: 0.0,
            selection_edit_key: None,
            context_menu_at,
            parts: Vec::new(),
        };
    }

    let style = core.canvas_style();
    let light = style.light_ui;
    let accent_pal = core.accent_palette();
    let resolve = |token: u32| css_color(theme::resolve_color_with(token, light, &accent_pal));
    let cam = core.shown_camera();

    let mut parts: Vec<Part> = Vec::new();

    for (i, highlight) in core.comment_highlights().into_iter().enumerate() {
        let [x, y, w, h] = highlight.rect.map(|v| v as f32);
        let color = css_color(highlight.color);
        let halo = (highlight.color & 0xffff_ff00) | theme::HIGHLIGHT_HALO_ALPHA;
        for (suffix, inset, stroke, stroke_width) in [
            ("halo", 5.0, css_color(halo), 5.0),
            ("ring", 2.0, color.clone(), 2.0),
        ] {
            parts.push(Part::Rect {
                key: format!("comment-{i}-{suffix}"),
                rect: [x - inset, y - inset, w + inset * 2.0, h + inset * 2.0],
                fill: None,
                stroke: Some(stroke),
                stroke_width,
                radius: 7.0 + inset,
                dashed: false,
                angle: 0.0,
            });
        }
        parts.push(Part::Label {
            key: format!("comment-{i}-priority"),
            at: [x + 5.0, y + 5.0],
            anchor: LabelAnchor::TopLeft,
            style: LabelStyle::MediaBadge,
            text: highlight.label,
            secondary: None,
            bg: Some(resolve(theme::HIGHLIGHT_CHIP_BG)),
            border: Some(color.clone()),
            color: Some(resolve(theme::INK_STRONG)),
            dot: Some(color.clone()),
            opacity: 1.0,
        });
        parts.push(Part::Label {
            key: format!("comment-{i}-count"),
            at: [x + w, y],
            anchor: LabelAnchor::Center,
            style: LabelStyle::Badge,
            text: highlight.count.to_string(),
            secondary: None,
            bg: Some(color),
            border: None,
            color: Some(css_color(theme::AVATAR_INK)),
            dot: None,
            opacity: 1.0,
        });
    }

    // 1. Collaborator selection frames and marquees.
    for (i, sel) in core.peer_selections().into_iter().enumerate() {
        let [x, y, w, h] = sel.rect.map(|v| v as f32);
        let fill = sel.marquee.then(|| css_color((sel.color & 0xffff_ff00) | theme::PEER_MARQUEE_ALPHA));
        parts.push(Part::Rect {
            key: format!("peer-sel-{i}"),
            rect: [x, y, w, h],
            fill,
            stroke: Some(css_color(sel.color)),
            stroke_width: if sel.marquee { theme::BORDER_W } else { theme::PEER_SEL_BORDER_W },
            radius: theme::PEER_SEL_RADIUS,
            dashed: false,
            angle: 0.0,
        });
        if !sel.name.is_empty() {
            parts.push(Part::Label {
                key: format!("peer-sel-tag-{i}"),
                at: [x, y - theme::PEER_SEL_TAG_TOP],
                anchor: LabelAnchor::TopLeft,
                style: LabelStyle::PeerTag,
                text: sel.name,
                secondary: None,
                bg: Some(css_color(sel.color)),
                border: None,
                color: Some(css_color(theme::PEER_TAG_INK)),
                dot: None,
                opacity: 1.0,
            });
        }
    }

    // 2. Media playback badges (GIF / video).
    for (i, badge) in core.media_badges().into_iter().enumerate() {
        let [x, y, w, h] = badge.rect.map(|v| v as f32);
        if let Some(state) = badge.state {
            let inset = theme::VIDEO_BADGE[3];
            parts.push(Part::Label {
                key: format!("media-badge-{i}"),
                at: [x + inset, y + h - inset],
                anchor: LabelAnchor::BottomLeft,
                style: LabelStyle::MediaBadge,
                text: state.into(),
                secondary: Some(badge.text),
                bg: Some(resolve(theme::MEDIA_BADGE_BG)),
                border: Some(resolve(theme::LINE)),
                color: Some(resolve(theme::INK_STRONG)),
                dot: Some(resolve(if badge.playing { theme::LIVE } else { theme::MUTED })),
                opacity: 1.0,
            });
        } else {
            let inset = theme::GIF_BADGE[3];
            parts.push(Part::Label {
                key: format!("media-badge-{i}"),
                at: [x + w - inset, y + h - inset],
                anchor: LabelAnchor::BottomRight,
                style: LabelStyle::MediaBadge,
                text: badge.text,
                secondary: None,
                bg: Some(resolve(theme::MEDIA_BADGE_BG)),
                border: Some(resolve(theme::LINE)),
                color: Some(resolve(theme::MUTED)),
                dot: None,
                opacity: 1.0,
            });
        }
    }

    // 3. Rotate angle HUD or active drag ghosts, guides, coordinate HUD and snap pill.
    if let Some(rot) = core.rotate_view() {
        parts.push(Part::Label {
            key: "rotate-hud".into(),
            at: [rot.hud[0] as f32, rot.hud[1] as f32],
            anchor: LabelAnchor::TopCenter,
            style: LabelStyle::Hud,
            text: rot.angle,
            secondary: Some(rot.hint.into()),
            bg: Some(resolve(theme::DRAG_HUD_BG)),
            border: Some(resolve(theme::ACCENT_BORDER)),
            color: Some(resolve(theme::ACCENT)),
            dot: None,
            opacity: 1.0,
        });
    } else if let Some(view) = core.drag_view() {
        let [ax, ay, aw, ah] = view.active.map(|v| v as f32);
        let ring = theme::DRAG_ACTIVE_RING;
        parts.push(Part::Rect {
            key: "drag-active".into(),
            rect: [ax - ring, ay - ring, aw + ring * 2.0, ah + ring * 2.0],
            fill: None,
            stroke: Some(resolve(theme::ACCENT)),
            stroke_width: ring,
            radius: theme::DRAG_GHOST_RADIUS,
            dashed: false,
            angle: 0.0,
        });

        if view.ghosts.len() <= MAX_GHOSTS {
            for (i, [x, y, w, h]) in view.ghosts.iter().enumerate() {
                parts.push(Part::Rect {
                    key: format!("drag-ghost-{i}"),
                    rect: [*x as f32, *y as f32, *w as f32, *h as f32],
                    fill: Some(resolve(theme::DRAG_GHOST_BG)),
                    stroke: Some(resolve(theme::DRAG_GHOST_LINE)),
                    stroke_width: 1.0,
                    radius: theme::DRAG_GHOST_RADIUS,
                    dashed: true,
                    angle: 0.0,
                });
            }
        } else if let Some(union) = union_rects(&view.ghosts) {
            parts.push(Part::Rect {
                key: "drag-ghost-union".into(),
                rect: union,
                fill: Some(resolve(theme::DRAG_GHOST_BG)),
                stroke: Some(resolve(theme::DRAG_GHOST_LINE)),
                stroke_width: 1.0,
                radius: theme::DRAG_GHOST_RADIUS,
                dashed: true,
                angle: 0.0,
            });
        }

        let guide_color = resolve(theme::DRAG_GUIDE);
        if let Some([gx, gy]) = view.guides {
            let (gx, gy) = (gx as f32, gy as f32);
            let [vw, vh] = viewport
                .filter(|s| s[0] > 0.0 && s[1] > 0.0)
                .unwrap_or([(ax + aw + 600.0).max(1280.0), (ay + ah + 600.0).max(800.0)]);
            let y0 = theme::DRAG_GUIDE_INSET_Y;
            let y1 = (vh - theme::DRAG_GUIDE_INSET_Y).max(y0);
            let x0 = theme::DRAG_GUIDE_INSET_X;
            let x1 = (vw - theme::DRAG_GUIDE_INSET_X).max(x0);
            parts.push(Part::Line {
                key: "drag-guide-v".into(),
                from: [gx, y0],
                to: [gx, y1],
                color: guide_color.clone(),
                width: theme::DRAG_GUIDE_WIDTH,
                dashed: false,
            });
            parts.push(Part::Line {
                key: "drag-guide-h".into(),
                from: [x0, gy],
                to: [x1, gy],
                color: guide_color.clone(),
                width: theme::DRAG_GUIDE_WIDTH,
                dashed: false,
            });
        }

        for (i, seg) in view.align_guides.iter().enumerate() {
            let a = cam.to_screen(seg.from);
            let b = cam.to_screen(seg.to);
            parts.push(Part::Line {
                key: format!("align-guide-{i}"),
                from: [a[0] as f32, a[1] as f32],
                to: [b[0] as f32, b[1] as f32],
                color: guide_color.clone(),
                width: theme::DRAG_GUIDE_WIDTH,
                dashed: false,
            });
        }

        parts.push(Part::Label {
            key: "drag-hud".into(),
            at: [view.hud[0] as f32, view.hud[1] as f32],
            anchor: LabelAnchor::TopCenter,
            style: LabelStyle::Hud,
            text: format!(
                "{} {}  {} {}",
                ref_core::drag_view::X_LABEL,
                view.x,
                ref_core::drag_view::Y_LABEL,
                view.y,
            ),
            secondary: view.snap_label,
            bg: Some(resolve(theme::DRAG_HUD_BG)),
            border: Some(resolve(theme::ACCENT_BORDER)),
            color: Some(resolve(theme::INK_STRONG)),
            dot: None,
            opacity: 1.0,
        });

        if let Some(label) = core.snap_pill() {
            parts.push(Part::Label {
                key: "snap-pill".into(),
                at: [theme::SPACE_14, theme::DRAG_PILL_BOTTOM],
                anchor: LabelAnchor::ViewportBottomRight,
                style: LabelStyle::QuietPill,
                text: label.into(),
                secondary: None,
                bg: Some(resolve(theme::DRAG_PILL_BG)),
                border: Some(resolve(theme::LINE_SOFT)),
                color: Some(resolve(theme::MUTED)),
                dot: None,
                opacity: theme::QUIET_PILL_OPACITY,
            });
        }
    }

    // 4. Equal-gap badges between multi-selected items.
    for (i, (at, label)) in core.selection_gaps().into_iter().enumerate() {
        parts.push(Part::Label {
            key: format!("gap-{i}"),
            at,
            anchor: LabelAnchor::Center,
            style: LabelStyle::Badge,
            text: label,
            secondary: None,
            bg: Some(resolve(theme::BADGE_OVERLAY_BG)),
            border: Some(resolve(theme::ACCENT_BORDER)),
            color: Some(resolve(theme::ACCENT)),
            dot: None,
            opacity: 1.0,
        });
    }

    // 5. Text selection highlights and caret.
    let mut has_text_edit = false;
    if let Some(shape) = core.edit_caret_shape() {
        let caret = shape.rect;
        has_text_edit = true;
        let mut text_angle = 0.0f32;
        if let Some(board) = core.board()
            && let [selected_id] = core.selection()
            && let Some(item) = board.get(selected_id)
            && matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse)
        {
            let on_scr = ref_core::text::on_screen(item, cam.zoom);
            text_angle = ref_core::text::screen_angle(&on_scr, &cam) as f32;
            let mut sel_idx = 0usize;
            for (rect, is_caret) in core.text_selection_rects(&on_scr) {
                if !is_caret {
                    parts.push(Part::Rect {
                        key: format!("text-sel-{sel_idx}"),
                        rect,
                        fill: Some(resolve(theme::ACCENT_SOFT)),
                        stroke: None,
                        stroke_width: 0.0,
                        radius: 0.0,
                        dashed: false,
                        angle: text_angle,
                    });
                    sel_idx += 1;
                }
            }
        }
        parts.push(Part::Caret {
            key: "caret".into(),
            rect: caret.map(|v| v as f32),
            color: caret_css_color(&shape.color).unwrap_or_else(|| resolve(theme::INK)),
            collapsed: core.text_selection().as_ref().is_none_or(|r| r.is_empty()),
            angle: text_angle,
            baseline: shape.baseline as f32,
            slant: shape.slant as f32,
        });
    }

    // 6. Crop frame, rule-of-thirds guides, handles and pixel badge; or captions & dimensions badge.
    if let Some(board) = core.board() {
        if core.cropping() {
            if let Some(item) = core.selection().first().and_then(|id| core.render_item_by_id(id)) {
                push_crop_overlay(&mut parts, core, &item, &resolve);
            }
        } else {
            let mut cap_idx = 0usize;
            for raw in board.items() {
                if !core.modes().shows(raw) {
                    continue;
                }
                let item = core.render_item(raw);
                if let Some((sbox, caption)) = ref_core::select::media_caption(&item, &cam) {
                    parts.push(Part::Label {
                        key: format!("caption-{cap_idx}"),
                        at: [
                            (sbox[0] + sbox[2] / 2.0) as f32,
                            (sbox[1] + sbox[3]) as f32 + theme::SPACE_9,
                        ],
                        anchor: LabelAnchor::TopCenter,
                        style: LabelStyle::Caption,
                        text: caption,
                        secondary: None,
                        bg: None,
                        border: None,
                        color: Some(resolve(theme::MUTED)),
                        dot: None,
                        opacity: 1.0,
                    });
                    cap_idx += 1;
                }
            }
            if !has_text_edit
                && !frame_covered(core)
                && let [selected_id] = core.selection()
                && let Some(rendered) = core.render_item_by_id(selected_id)
                && core.modes().shows(&rendered)
            {
                let item = ref_core::text::on_screen(&rendered, cam.zoom);
                let ov = ref_core::select::overlay(&item, &cam, core.source_size(&item));
                if let Some(dims) = ov.dimensions {
                    parts.push(Part::Label {
                        key: "sel-dims".into(),
                        at: [
                            (ov.screen_box[0] + ov.screen_box[2]) as f32 - theme::SPACE_10,
                            (ov.screen_box[1] + ov.screen_box[3]) as f32 - theme::SPACE_10,
                        ],
                        anchor: LabelAnchor::BottomRight,
                        style: LabelStyle::Badge,
                        text: dims,
                        secondary: None,
                        bg: Some(resolve(theme::BADGE_OVERLAY_BG)),
                        border: Some(resolve(theme::ACCENT_BORDER)),
                        color: Some(resolve(theme::ACCENT)),
                        dot: None,
                        opacity: 1.0,
                    });
                }
            }
        }
    }

    // 7. Collaborator cursors (always topmost).
    let edge = css_color(if light { theme::LIGHT_PEER_CURSOR_EDGE } else { theme::PEER_CURSOR_EDGE });
    let tag_ink = css_color(theme::PEER_TAG_INK);
    for (i, peer) in core.peer_cursors().into_iter().enumerate() {
        parts.push(Part::Cursor {
            key: format!("peer-cursor-{i}"),
            at: [peer.at[0] as f32, peer.at[1] as f32],
            name: peer.name,
            color: css_color(peer.color),
            edge: edge.clone(),
            ink: tag_ink.clone(),
            opacity: if peer.receded { theme::PEER_CURSOR_RECEDED_OPACITY } else { 1.0 },
        });
    }

    push_window_state(&mut parts, core, viewport, &resolve);

    Overlay {
        cursor,
        selection_box,
        top_label_lift,
        selection_edit_key: ref_core::panels::selection::edit_bar_key(core),
        context_menu_at,
        parts,
    }
}

/// The window states PureRef reports: always on top / bottom, click-through, locked window.
pub(crate) fn window_states(modes: &ref_core::modes::State) -> Vec<&'static str> {
    use ref_core::modes::WindowLevel;
    let mut out = Vec::new();
    match modes.effective_level() {
        WindowLevel::Top | WindowLevel::AboveApp(_) => out.push("Always on top"),
        WindowLevel::Bottom => out.push("Always on bottom"),
        WindowLevel::Normal => {}
    }
    if modes.effective_click_through() {
        out.push("Click-through");
    }
    if modes.window_locked {
        out.push("Window locked");
    }
    out
}

fn setting_on(core: &Core, key: &str, default: bool) -> bool {
    match core.settings().get(key) {
        Some(ref_core::settings::Value::Bool(on)) => *on,
        _ => default,
    }
}

/// `windowStatePopup` (#127): a pill naming the current window state at the top centre (its key
/// changes with the state, so the shell shows it afresh and may fade it); `sceneStatusIcon` (#136):
/// one compact glyph per active state in the chosen viewport corner.
fn push_window_state(parts: &mut Vec<Part>, core: &Core, viewport: Option<[f32; 2]>, resolve: &dyn Fn(u32) -> String) {
    let states = window_states(core.modes());
    let Some([vw, vh]) = viewport else { return };
    if states.is_empty() || core.modes().overlay || core.modes().slideshow.is_some() {
        return;
    }
    if setting_on(core, "windowStatePopup", true) {
        let text = states.join(" · ");
        parts.push(Part::Label {
            key: format!("window-state:{text}"),
            at: [vw / 2., theme::SPACE_14],
            anchor: LabelAnchor::TopCenter,
            style: LabelStyle::QuietPill,
            text,
            secondary: None,
            bg: Some(resolve(theme::DRAG_PILL_BG)),
            border: Some(resolve(theme::LINE_SOFT)),
            color: Some(resolve(theme::MUTED)),
            dot: None,
            opacity: theme::QUIET_PILL_OPACITY,
        });
    }
    let corner = match core.settings().get("sceneStatusIcon") {
        Some(ref_core::settings::Value::Text(v)) => v.as_str(),
        _ => "bottomRight",
    };
    let glyphs: String = states
        .iter()
        .map(|s| match *s {
            "Always on top" => '⤒',
            "Always on bottom" => '⤓',
            "Click-through" => '◌',
            _ => '🔒',
        })
        .collect();
    let inset = theme::SPACE_14;
    // A `TopRight` anchor does not exist: estimate the glyph run's width from its count.
    let width = glyphs.chars().count() as f32 * 14. + 12.;
    let (at, anchor) = match corner {
        "off" => return,
        "bottomLeft" => ([inset, vh - inset], LabelAnchor::BottomLeft),
        "topLeft" => ([inset, inset], LabelAnchor::TopLeft),
        "topRight" => ([vw - inset - width - core.win_caption_clear_w(), inset], LabelAnchor::TopLeft),
        _ => ([vw - inset, vh - inset], LabelAnchor::BottomRight),
    };
    parts.push(Part::Label {
        key: "scene-status".into(),
        at,
        anchor,
        style: LabelStyle::Badge,
        text: glyphs,
        secondary: Some(states.join(", ")),
        bg: Some(resolve(theme::DRAG_PILL_BG)),
        border: Some(resolve(theme::LINE_SOFT)),
        color: Some(resolve(theme::MUTED)),
        dot: None,
        opacity: theme::QUIET_PILL_OPACITY,
    });
}

fn push_crop_overlay(parts: &mut Vec<Part>, core: &Core, item: &Item, resolve: &dyn Fn(u32) -> String) {
    let [[x, y, w, h], [l, t, cw, ch]] =
        ref_core::transform::crop_screen_rects(item, core.shown_camera());

    let dim = resolve(theme::CROP_DIM);
    let scrims = [
        [x, y, w, (t - y).max(0.0)],
        [x, t + ch, w, (y + h - (t + ch)).max(0.0)],
        [x, t, (l - x).max(0.0), ch],
        [l + cw, t, (x + w - (l + cw)).max(0.0), ch],
    ];
    for (i, rect) in scrims.into_iter().enumerate() {
        parts.push(Part::Rect {
            key: format!("crop-dim-{i}"),
            rect,
            fill: Some(dim.clone()),
            stroke: None,
            stroke_width: 0.0,
            radius: 0.0,
            dashed: false,
            angle: 0.0,
        });
    }

    let accent = resolve(theme::ACCENT);
    parts.push(Part::Rect {
        key: "crop-frame".into(),
        rect: [l, t, cw, ch],
        fill: None,
        stroke: Some(accent.clone()),
        stroke_width: 1.0,
        radius: 0.0,
        dashed: false,
        angle: 0.0,
    });

    let thirds = css_color(theme::CROP_THIRDS);
    for (i, f) in [1.0_f32 / 3.0, 2.0_f32 / 3.0].into_iter().enumerate() {
        parts.push(Part::Line {
            key: format!("crop-third-v{i}"),
            from: [l + cw * f, t],
            to: [l + cw * f, t + ch],
            color: thirds.clone(),
            width: theme::SPACE_1,
            dashed: false,
        });
        parts.push(Part::Line {
            key: format!("crop-third-h{i}"),
            from: [l, t + ch * f],
            to: [l + cw, t + ch * f],
            color: thirds.clone(),
            width: theme::SPACE_1,
            dashed: false,
        });
    }

    let mut corner_idx = 0usize;
    for (hx, hy) in [(l, t), (l + cw, t), (l + cw, t + ch), (l, t + ch)] {
        let dx = if hx == l { 0.0 } else { -theme::CROP_CORNER };
        let dy = if hy == t { 0.0 } else { -theme::CROP_CORNER };
        parts.push(Part::Rect {
            key: format!("crop-corner-{corner_idx}"),
            rect: [hx + dx, hy, theme::CROP_CORNER, theme::CROP_LINE],
            fill: Some(accent.clone()),
            stroke: None,
            stroke_width: 0.0,
            radius: 0.0,
            dashed: false,
            angle: 0.0,
        });
        corner_idx += 1;
        parts.push(Part::Rect {
            key: format!("crop-corner-{corner_idx}"),
            rect: [hx, hy + dy, theme::CROP_LINE, theme::CROP_CORNER],
            fill: Some(accent.clone()),
            stroke: None,
            stroke_width: 0.0,
            radius: 0.0,
            dashed: false,
            angle: 0.0,
        });
        corner_idx += 1;
    }

    let edges = [
        [l + cw / 2.0 - theme::CROP_EDGE / 2.0, t, theme::CROP_EDGE, theme::CROP_LINE],
        [l + cw / 2.0 - theme::CROP_EDGE / 2.0, t + ch, theme::CROP_EDGE, theme::CROP_LINE],
        [l, t + ch / 2.0 - theme::CROP_EDGE / 2.0, theme::CROP_LINE, theme::CROP_EDGE],
        [l + cw, t + ch / 2.0 - theme::CROP_EDGE / 2.0, theme::CROP_LINE, theme::CROP_EDGE],
    ];
    for (i, rect) in edges.into_iter().enumerate() {
        parts.push(Part::Rect {
            key: format!("crop-edge-{i}"),
            rect,
            fill: Some(accent.clone()),
            stroke: None,
            stroke_width: 0.0,
            radius: 0.0,
            dashed: false,
            angle: 0.0,
        });
    }

    parts.push(Part::Label {
        key: "crop-badge".into(),
        at: [l + cw / 2.0, t + ch + theme::SPACE_12],
        anchor: LabelAnchor::TopCenter,
        style: LabelStyle::Badge,
        text: core.crop_badge(item),
        secondary: None,
        bg: Some(resolve(theme::BADGE_OVERLAY_BG)),
        border: None,
        color: Some(accent),
        dot: None,
        opacity: 1.0,
    });
}

fn union_rects(rects: &[[f64; 4]]) -> Option<[f32; 4]> {
    let first = *rects.first()?;
    let mut min_x = first[0];
    let mut min_y = first[1];
    let mut max_x = first[0] + first[2];
    let mut max_y = first[1] + first[3];
    for r in &rects[1..] {
        min_x = min_x.min(r[0]);
        min_y = min_y.min(r[1]);
        max_x = max_x.max(r[0] + r[2]);
        max_y = max_y.max(r[1] + r[3]);
    }
    Some([min_x as f32, min_y as f32, (max_x - min_x) as f32, (max_y - min_y) as f32])
}

fn css_color(rgba: u32) -> String {
    let r = (rgba >> 24) & 0xff;
    let g = (rgba >> 16) & 0xff;
    let b = (rgba >> 8) & 0xff;
    let a = rgba & 0xff;
    if a == 0xff {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        let alpha = (a as f64 / 255.0 * 1000.0).round() / 1000.0;
        format!("rgba({r}, {g}, {b}, {alpha})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_core::{Event, Platform, Store, action::Action, settings::Value};

    #[derive(Default)]
    struct EmptyStore;
    impl Store for EmptyStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn scene_status_top_right_clears_windows_caption_buttons() {
        let mut core = Core::new(Box::new(EmptyStore), 1);
        core.set_capabilities(ref_core::Capabilities::all());
        let board = ref_core::doc::Board::from_items("Test", Vec::new(), 1).expect("board");
        let _ = core.dispatch(Event::Open(board), &Default::default());
        let _ = core.dispatch(Event::Viewport([0., 0., 1280., 800.]), &Default::default());
        let _ = core.dispatch(
            Event::Set("sceneStatusIcon".into(), Value::Text("topRight".into())),
            &Default::default(),
        );
        let _ = core.dispatch(Event::Run(Action::AlwaysOnTop), &Default::default());

        let status_x = |c: &Core| {
            overlay_with(c, Some([1280., 800.]), None, false)
                .parts
                .into_iter()
                .find_map(|p| match p {
                    Part::Label { key, at, .. } if key == "scene-status" => Some(at[0]),
                    _ => None,
                })
                .expect("scene-status label")
        };

        core.set_platform(Platform::Mac);
        let mac_x = status_x(&core);
        core.set_platform(Platform::Windows);
        let win_x = status_x(&core);
        assert_eq!(mac_x - win_x, theme::win_caption_clear_w(Platform::Windows));
    }
}
