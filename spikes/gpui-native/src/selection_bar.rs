//! Placement glue for the core-described selection toolbar.
use super::*;
use ref_core::panels::selection;
use ref_core::theme;
use ref_core::ui::Panel;
use std::rc::Rc;

const BAR_EST_W: f32 = 420.;
const BAR_EST_H: f32 = 38.;

/// Measured toolbar dimensions for placement around the selected item.
pub struct SelectionUi {
    pub(super) bar_size: Rc<Cell<[f32; 2]>>,
    pub(super) adjust_trigger_x: Rc<Cell<Option<f32>>>,
    pub(super) bar_x: f32,
    /// Window rect `[x, y, w, h]` of the More (…) trigger, reported by its measure canvas.
    pub(super) more_trigger: Rc<Cell<Option<[f32; 4]>>>,
    /// Window rect of the open More menu, computed when it opened and kept until it closes.
    more_latch: Option<[f32; 4]>,
    /// Top of the bar as last placed (the grip's drag starts from `[bar_x, bar_y]`).
    pub(super) bar_y: f32,
    last_key: Option<String>,
}

impl Default for SelectionUi {
    fn default() -> Self {
        Self {
            bar_size: Rc::new(Cell::new([BAR_EST_W, BAR_EST_H])),
            adjust_trigger_x: Rc::new(Cell::new(None)),
            bar_x: 0.,
            more_trigger: Rc::new(Cell::new(None)),
            more_latch: None,
            bar_y: 0.,
            last_key: None,
        }
    }
}

/// Only prepaint a toolbar at a position computed for its current layout.
fn measured_position(
    size: &Cell<[f32; 2]>,
    positioned_size: [f32; 2],
    measured_size: [f32; 2],
    position: [f32; 2],
) -> Option<[f32; 2]> {
    size.set(measured_size);
    (positioned_size == measured_size).then_some(position)
}

impl Studio {
    /// Render the floating Selection Bar, or the top-centred Tool Options Bar when nothing is selected,
    /// from `core.panel(Panel::Selection)`, plus any detached floating Adjust Color popover.
    pub(super) fn selection_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if self.bare || self.size[0] <= 0. || self.size[1] <= 0. {
            return Vec::new();
        }
        // Never paint a bar (or reuse a measured position) while an item is being moved, resized or rotated.
        if self.core.working() && !self.core.selection().is_empty() {
            return Vec::new();
        }
        let Some(node) = self.core.panel(Panel::Selection) else {
            return Vec::new();
        };
        let selected_id = self.core.selection().join(",");
        // The bar switches between the Tool Options Bar (`selection.is_empty()`) and the Selection Bar,
        // and its width depends on the active tool/sub-mode, so re-measure on either change.
        let key = format!(
            "{selected_id}:{:?}:{:?}:{:?}:{}",
            self.core.tool(),
            self.core.shape_tool(),
            self.core.draw_mode(),
            self.core.cropping(),
        );
        if self.selection_ui.last_key.as_deref() != Some(key.as_str()) {
            self.selection_ui.last_key = Some(key);
            self.selection_ui.adjust_trigger_x.set(None);
        }
        let measured = self.selection_ui.bar_size.get();
        let strip_offset = shell::tab_strip::offset(self);
        let Some((pos, area)) =
            selection::toolbar_position_with_top_offset(&self.core, measured, self.size, strip_offset)
        else {
            return Vec::new();
        };
        self.selection_ui.bar_x = pos[0];
        self.selection_ui.bar_y = pos[1];
        let bar = [pos[0], pos[1], measured[0], measured[1]];
        let mut adjust_layout = None;
        // One rule for every popover opened from this bar (see `selection::popover_side`).
        let anchor = match selection::selection_anchor(&self.core) {
            Some((item_box, _)) => {
                let open_id = self.core.open_popover().map(str::to_owned);
                let size = selection::popover_size_estimate(open_id.as_deref());
                let win = self.size;
                let side = if open_id.as_deref() == Some("sel:adjust:popover") {
                    let trigger_x = bar[0] + self.selection_ui.adjust_trigger_x.get().unwrap_or(0.);
                    let layout = if strip_offset > 0.0 {
                        let margin = theme::SPACE_8;
                        let min_top = margin + strip_offset;
                        let safe = [
                            margin,
                            min_top,
                            (win[0] - margin).max(margin),
                            (win[1] - margin).max(min_top),
                        ];
                        selection::adjust_popover_layout_in(
                            bar,
                            trigger_x,
                            item_box,
                            selection::ADJUST_POPOVER_WIDTH + 2. * theme::BORDER_W,
                            selection::ADJUST_POPOVER_PREFERRED_HEIGHT,
                            safe,
                            theme::SPACE_6,
                        )
                    } else {
                        selection::adjust_popover_layout(
                            bar,
                            trigger_x,
                            item_box,
                            selection::ADJUST_POPOVER_WIDTH + 2. * theme::BORDER_W,
                            selection::ADJUST_POPOVER_PREFERRED_HEIGHT,
                            win,
                            theme::SPACE_6,
                        )
                    };
                    self.shell_ui.popover_max_height.insert("sel:adjust:popover".into(), layout.max_height);
                    adjust_layout = Some(layout);
                    layout.side.unwrap_or(selection::PopoverSide::Below)
                } else {
                    selection::popover_side(bar, bar[0], item_box, size, win, theme::SPACE_6)
                };
                match side {
                    selection::PopoverSide::Above => Anchor::BottomLeft,
                    selection::PopoverSide::Below => Anchor::TopLeft,
                }
            }
            None => {
                // Tool Options Bar: no item to avoid; flip above when the bar was dragged near the bottom.
                let open_id = self.core.open_popover().map(str::to_owned);
                let size = selection::popover_size_estimate(open_id.as_deref());
                let below = self.size[1] - (bar[1] + bar[3] + theme::SPACE_6);
                let above = bar[1] - strip_offset;
                if open_id.is_some() && below < size[1] && above > below {
                    Anchor::BottomLeft
                } else {
                    Anchor::TopLeft
                }
            }
        };
        let content = ui_view::render_anchored(self, &node, Panel::Selection, anchor, window, cx);
        let size_cell = self.selection_ui.bar_size.clone();
        let mut bar_el = div()
            .id("selection-bar")
            .max_w(px(area[2]))
            .p(px(theme::TOOLBAR_PAD))
            .flex()
            .items_center()
            .rounded(px(theme::TOOLBAR_R))
            .bg(col(theme::TOOLBAR_BG))
            .border_1()
            .border_color(col(theme::TOOLBAR_LINE))
            .shadow(ui_view::shadows_with_spec(&theme::SHADOW_POPOVER))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(content)
            .into_any_element();
        // Placement and the popover anchor depend on both dimensions. If layout changes either,
        // let the next render place the bar before it contributes hit targets or pixels.
        let placed = canvas(
            move |bounds, window, cx| {
                let size = bar_el.layout_as_root(
                    gpui_kit::size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                    window,
                    cx,
                );
                let Some([x, y]) = measured_position(
                    &size_cell,
                    measured,
                    [size.width.into(), size.height.into()],
                    pos,
                ) else {
                    window.request_animation_frame();
                    return None;
                };
                bar_el.prepaint_at(bounds.origin + point(px(x), px(y)), window, cx);
                Some(bar_el)
            },
            |_, bar, window, cx| {
                if let Some(mut bar) = bar {
                    bar.paint(window, cx);
                }
            },
        )
        .absolute()
        .inset_0()
        .into_any_element();
        let mut out = Vec::new();
        let more_open = node
            .find("sel:more:popover")
            .filter(|n| matches!(n.widget, ref_core::ui::Widget::Popover { open: true, .. }));
        if more_open.is_none() {
            self.selection_ui.more_latch = None;
        } else {
            // Catches the click outside the menu (the bar and menu are painted above it).
            out.push(shell::menu_dismiss_backdrop("sel-more-backdrop", cx));
        }
        out.push(placed);
        if let Some(pop_node) = more_open
            && let Some(primary) = pop_node.children.first()
        {
            let trigger = self.selection_ui.more_trigger.get().unwrap_or([bar[0], bar[1], 0., bar[3]]);
            let sub = pop_node.children.get(1).map(|sub| {
                (
                    ui_view::menu_column_row_top(primary, sub.anchor.as_deref()),
                    [ui_view::menu_column_width(sub), ui_view::menu_column_height(sub)],
                )
            });
            let layout = more_menu_layout(
                trigger,
                [ui_view::menu_column_width(primary), ui_view::menu_column_height(primary)],
                sub,
                self.size,
                theme::SPACE_8 + strip_offset,
                self.selection_ui.more_latch,
            );
            self.selection_ui.more_latch = Some(layout.parent);
            out.extend(ui_view::render_floating_more_menu(self, pop_node, &layout, window, cx));
        }
        if let Some(layout) = adjust_layout
            && let Some(pop_node) = node.find("sel:adjust:popover")
            && matches!(pop_node.widget, ref_core::ui::Widget::Popover { open: true, .. })
        {
            out.push(ui_view::render_floating_adjust_popover(
                self,
                pop_node,
                layout,
                bar,
                theme::SPACE_6,
                window,
                cx,
            ));
        }
        out
    }
}

/// Window rects of the floating More menu columns.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MoreLayout {
    pub parent: [f32; 4],
    pub sub: Option<[f32; 4]>,
}

/// Place the More menu: the parent column under its trigger (above when there is no room), clamped
/// to the window, is fixed once (`latched`) and never depends on the submenu; the submenu is its own
/// column beside the parent, top aligned to its trigger row (`sub.0` below the parent's top), flipped
/// to the left at the window edge.
pub(crate) fn more_menu_layout(
    trigger: [f32; 4],
    parent_size: [f32; 2],
    sub: Option<(f32, [f32; 2])>,
    win: [f32; 2],
    min_top: f32,
    latched: Option<[f32; 4]>,
) -> MoreLayout {
    let margin = theme::SPACE_8;
    let gap = theme::SPACE_6;
    let parent = latched.unwrap_or_else(|| {
        let [w, h] = parent_size;
        let below = trigger[1] + trigger[3] + gap;
        let above = trigger[1] - gap - h;
        let y = if below + h + margin <= win[1] || above < min_top { below } else { above };
        let x = trigger[0].min(win[0] - w - margin).max(margin);
        let y = y.min(win[1] - h - margin).max(min_top);
        [x, y, w, h]
    });
    let sub = sub.map(|(row_top, [w, h])| {
        let right = parent[0] + parent[2] + gap;
        let x = if right + w + margin > win[0] { (parent[0] - w - gap).max(margin) } else { right };
        let y = (parent[1] + row_top).min(win[1] - h - margin).max(min_top);
        [x, y, w, h]
    });
    MoreLayout { parent, sub }
}

#[cfg(test)]
mod tests {
    use super::{SelectionUi, measured_position, more_menu_layout, selection};

    const WIN: [f32; 2] = [900., 700.];

    #[test]
    fn selection_bar_first_paint_uses_the_settled_position() {
        let bar = SelectionUi::default();
        let place = |size| {
            selection::place_left_aligned([620., 240., 100., 100.], 0., size, [14., 60., 872., 580.])
        };
        let frame = |actual| {
            let size = bar.bar_size.get();
            measured_position(&bar.bar_size, size, actual, place(size))
        };
        for actual in [[500., 40.], [430., 42.]] {
            assert_ne!(place(bar.bar_size.get()), place(actual));
            assert_eq!(frame(actual), None);
            let first_visible = frame(actual).expect("bar is ready to paint");
            assert_eq!(first_visible, place(actual));
            assert_eq!(frame(actual), Some(first_visible));
        }
    }

    #[test]
    fn the_parent_menu_rect_is_the_same_with_and_without_a_submenu() {
        // The toolbar sits at the window's left edge, the case that used to make the menu jump.
        let trigger = [60., 300., 28., 28.];
        let sub = Some((70., [180., 140.]));
        let alone = more_menu_layout(trigger, [196., 230.], None, WIN, 8., None);
        let with_sub = more_menu_layout(trigger, [196., 230.], sub, WIN, 8., None);
        assert_eq!(alone.parent, with_sub.parent);
        // Once latched, even a changed trigger or submenu cannot move it.
        let moved = more_menu_layout([5., 5., 28., 28.], [196., 230.], sub, WIN, 8., Some(alone.parent));
        assert_eq!(moved.parent, alone.parent);
    }

    #[test]
    fn the_submenu_sits_beside_its_trigger_row_and_flips_left_at_the_edge() {
        let parent = [100., 200., 196., 230.];
        let sub = Some((70., [180., 140.]));
        let right = more_menu_layout([100., 160., 28., 28.], [196., 230.], sub, WIN, 8., Some(parent));
        let r = right.sub.unwrap();
        assert_eq!(r[1], 270.);
        assert!(r[0] >= parent[0] + parent[2]);
        let edge = [WIN[0] - 220., 200., 196., 230.];
        let left = more_menu_layout([edge[0], 160., 28., 28.], [196., 230.], sub, WIN, 8., Some(edge)).sub.unwrap();
        assert!(left[0] + left[2] <= edge[0]);
    }

    #[test]
    fn the_parent_menu_stays_inside_the_window_and_flips_above_a_bottom_bar() {
        let near_bottom = more_menu_layout([20., 660., 28., 28.], [196., 230.], None, WIN, 8., None).parent;
        assert!(near_bottom[1] + near_bottom[3] <= 660.);
        assert!(near_bottom[1] >= 8.);
        let right_edge = more_menu_layout([880., 100., 28., 28.], [196., 230.], None, WIN, 8., None).parent;
        assert!(right_edge[0] + right_edge[2] <= WIN[0]);
    }
}
