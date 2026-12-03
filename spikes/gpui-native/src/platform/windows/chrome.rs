//! Windows 11 native-style caption buttons (Minimise, Maximise/Restore, Close) with
//! `WM_NCHITTEST` `WindowControlArea` regions (preserving Windows 11 Snap Layouts on Maximise hover).
use crate::{col, raw_col};
use gpui_kit::*;
use ref_core::theme;

/// A caption glyph: gpui svgs take their own colour (they do not inherit the parent's text colour),
/// so the hover colour follows the button through its group.
fn caption_glyph(path: &'static str, group: &'static str, hover_ink: u32) -> Svg {
    let hover = if hover_ink == theme::WIN_CAPTION_CLOSE_HOVER_INK { raw_col(hover_ink) } else { col(hover_ink) };
    svg()
        .path(path)
        .size(px(theme::WIN_CAPTION_ICON_SIZE))
        .flex_none()
        .text_color(col(theme::INK))
        .group_hover(group, move |s| s.text_color(hover))
}

/// Render the top-right Windows 11 caption buttons, or `None` when window chrome is hidden
/// (overlay mode, focus mode, slideshow).
pub fn render_window_controls(
    window: &Window,
    hidden: bool,
    _explicit_locked: bool,
) -> Option<AnyElement> {
    if hidden {
        return None;
    }
    let maximized = window.is_maximized();
    let max_icon = if maximized {
        "win-restore.svg"
    } else {
        "win-maximize.svg"
    };

    let min_btn = div()
        .id("win-caption-min")
        .w(px(theme::WIN_CAPTION_BTN_W))
        .h(px(theme::WIN_CAPTION_BTN_H))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .window_control_area(WindowControlArea::Min)
        .text_color(col(theme::INK))
        .hover(|d| d.bg(col(theme::WIN_CAPTION_HOVER_BG)).text_color(col(theme::INK_STRONG)))
        .active(|d| d.bg(col(theme::WIN_CAPTION_ACTIVE_BG)))
        .group("win-caption-min")
        .child(caption_glyph("win-minimize.svg", "win-caption-min", theme::INK_STRONG));

    let max_btn = div()
        .id("win-caption-max")
        .w(px(theme::WIN_CAPTION_BTN_W))
        .h(px(theme::WIN_CAPTION_BTN_H))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .window_control_area(WindowControlArea::Max)
        .text_color(col(theme::INK))
        .hover(|d| d.bg(col(theme::WIN_CAPTION_HOVER_BG)).text_color(col(theme::INK_STRONG)))
        .active(|d| d.bg(col(theme::WIN_CAPTION_ACTIVE_BG)))
        .group("win-caption-max")
        .child(caption_glyph(max_icon, "win-caption-max", theme::INK_STRONG));

    let close_btn = div()
        .id("win-caption-close")
        .w(px(theme::WIN_CAPTION_BTN_W))
        .h(px(theme::WIN_CAPTION_BTN_H))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .window_control_area(WindowControlArea::Close)
        .text_color(col(theme::INK))
        .hover(|d| {
            d.bg(raw_col(theme::WIN_CAPTION_CLOSE_HOVER_BG))
                .text_color(raw_col(theme::WIN_CAPTION_CLOSE_HOVER_INK))
        })
        .active(|d| {
            d.bg(raw_col(theme::WIN_CAPTION_CLOSE_ACTIVE_BG))
                .text_color(raw_col(theme::WIN_CAPTION_CLOSE_HOVER_INK))
        })
        .group("win-caption-close")
        .child(caption_glyph("win-close.svg", "win-caption-close", theme::WIN_CAPTION_CLOSE_HOVER_INK));

    Some(
        div()
            .id("win-caption-controls")
            .absolute()
            .top_0()
            .right_0()
            .flex()
            .items_center()
            .occlude()
            .child(min_btn)
            .child(max_btn)
            .child(close_btn)
            .into_any_element(),
    )
}
