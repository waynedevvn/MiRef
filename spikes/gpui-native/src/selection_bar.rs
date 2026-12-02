//! Placement glue for the core-described selection toolbar.
use super::*;
use ref_core::panels::selection;
use ref_core::theme;
use ref_core::ui::Panel;
use std::rc::Rc;

const BAR_EST_W: f32 = 420.;
const BAR_EST_H: f32 = 40.;

/// Measured toolbar dimensions for placement around the selected item.
pub struct SelectionUi {
    pub(super) bar_size: Rc<Cell<[f32; 2]>>,
    pub(super) adjust_trigger_x: Rc<Cell<Option<f32>>>,
    pub(super) bar_x: f32,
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
            bar_y: 0.,
            last_key: None,
        }
    }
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
            // Keep the last measured size as the first-frame guess: resetting it to the estimate placed the bar at a
            // different x for one frame on every tool/sub-mode change (a visible jump, 25/11). The measure below
            // corrects any real width change on the next frame.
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
        let measure = canvas(
            move |bounds, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let prev = size_cell.get();
                if w > 0.
                    && h > 0.
                    && ((w - prev[0]).abs() > 1. || (h - prev[1]).abs() > 1.)
                {
                    size_cell.set([w, h]);
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();
        // While the bar is not pushed against an edge, centre it by layout around the selection's
        // centre: its new width is laid out in the same frame, so a selection change that makes it
        // wider or narrower no longer shows one frame at the old width's x (a jump, 26/11).
        let moved = self.core.bar_moved(ref_core::bars::selection_panel_kind(&self.core));
        let clamped = moved
            || pos[0] <= area[0] + 0.5
            || pos[0] + measured[0] >= area[0] + area[2] - 0.5;
        let centre = pos[0] + measured[0] / 2.;
        let half = (centre - area[0]).min(area[0] + area[2] - centre).max(0.);
        let bar_el = div()
                .id("selection-bar")
                .max_w(px(area[2]))
                .p(px(theme::SPACE_4))
                .flex()
                .items_center()
                .rounded(px(theme::R_MD))
                .bg(col(theme::ISLAND_SOLID_FLOAT))
                .border_1()
                .border_color(col(theme::LINE_STRONG))
                .shadow(ui_view::shadows_with_spec(&theme::SHADOW_POPOVER))
                .block_mouse_except_scroll()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(content)
                .child(measure);
        let placed = if clamped {
            bar_el.absolute().left(px(pos[0])).top(px(pos[1])).into_any_element()
        } else {
            div()
                .absolute()
                .left(px(centre - half))
                .top(px(pos[1]))
                .w(px(half * 2.))
                .flex()
                .justify_center()
                .child(bar_el.flex_none())
                .into_any_element()
        };
        let mut out = vec![placed];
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
