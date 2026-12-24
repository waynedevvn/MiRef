//! MiRef's own caption buttons on Windows (Minimise, Maximise/Restore, Close), drawn in the tab
//! strip so they look the same on Windows 10 and 11. `WM_NCHITTEST` `WindowControlArea` regions keep
//! the system behaviour (Snap Layouts on Maximise hover, double-click, Aero Snap).
use crate::{col, raw_col};
use gpui_kit::*;
use ref_core::theme;

/// A caption glyph: gpui svgs take their own colour (they do not inherit the parent's text colour),
/// so the hover colour follows the button through its group.
fn caption_glyph(path: &'static str, group: &'static str, hover_ink: u32, active: bool) -> Svg {
    let hover = if hover_ink == theme::WIN_CAPTION_CLOSE_HOVER_INK { raw_col(hover_ink) } else { col(hover_ink) };
    svg()
        .path(path)
        .size(px(theme::WIN_CAPTION_ICON_SIZE))
        .flex_none()
        .text_color(inactive_ink(col(theme::INK), active))
        .group_hover(group, move |s| s.text_color(hover))
}

/// One caption button: the whole strip-high column is the hit area (`WindowControlArea`, so Snap
/// Layouts still open on Maximise), and a rounded pill inside it lights up on hover, like MiRef's
/// other strip buttons. The same look on every Windows version.
fn caption_button(
    id: &'static str,
    area: WindowControlArea,
    glyph: &'static str,
    close: bool,
    active: bool,
) -> Stateful<Div> {
    let (hover_bg, hover_ink) = if close {
        (raw_col(theme::WIN_CAPTION_CLOSE_HOVER_BG), theme::WIN_CAPTION_CLOSE_HOVER_INK)
    } else {
        (col(theme::WIN_CAPTION_HOVER_BG), theme::INK_STRONG)
    };
    let pill = div()
        .w(px(theme::WIN_CAPTION_PILL_W))
        .h(px(theme::WIN_CAPTION_PILL_H))
        .rounded(px(theme::R_SM))
        .flex()
        .items_center()
        .justify_center()
        .group_hover(id, move |d| d.bg(hover_bg))
        .child(caption_glyph(glyph, id, hover_ink, active));
    div()
        .id(id)
        .group(id)
        .w(px(theme::WIN_CAPTION_BTN_W))
        .h(px(theme::WIN_CAPTION_BTN_H))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .window_control_area(area)
        .active(|d| d.opacity(theme::OPACITY_PRESSED))
        .child(pill)
}

/// Render the top-right caption buttons, or `None` when window chrome is hidden (overlay mode,
/// focus mode, slideshow, fullscreen).
pub fn render_window_controls(
    window: &Window,
    hidden: bool,
    _explicit_locked: bool,
) -> Option<AnyElement> {
    if hidden || window.is_fullscreen() {
        return None;
    }
    let active = window.is_window_active();
    let max_icon = if window.is_maximized() { "win-restore.svg" } else { "win-maximize.svg" };
    Some(
        div()
            .id("win-caption-controls")
            .absolute()
            .top_0()
            .right(px(theme::WIN_CAPTION_EDGE_PAD))
            .flex()
            .items_center()
            .occlude()
            .child(caption_button("win-caption-min", WindowControlArea::Min, "win-minimize.svg", false, active))
            .child(caption_button("win-caption-max", WindowControlArea::Max, max_icon, false, active))
            .child(caption_button("win-caption-close", WindowControlArea::Close, "win-close.svg", true, active))
            .into_any_element(),
    )
}

/// Windows dims caption glyphs while the window is inactive.
const INACTIVE_GLYPH_ALPHA: f32 = 0.6;

fn inactive_ink(mut c: Rgba, active: bool) -> Rgba {
    if !active {
        c.a *= INACTIVE_GLYPH_ALPHA;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::inactive_ink;

    #[test]
    fn inactive_ink_dims_only_when_inactive() {
        let c = crate::col(0xffff_ffff);
        assert_eq!(inactive_ink(c, true).a, 1.0);
        assert!((inactive_ink(c, false).a - 0.6).abs() < 1e-6);
    }
}
