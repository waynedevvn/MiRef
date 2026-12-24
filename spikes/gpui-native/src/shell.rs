//! Floating board chrome and panel placement over the Metal canvas (`10-board`, `11-board-working`,
//! `12-focus-mode`, `13-overlay-mode`, `14-slideshow`, `17-properties`, `18-context-menu`,
//! `19-main-menu`, `20-table`, `21-comments`, `22-layers`, `23-media-player`, `25-arrange`,
//! `26-empty-board`). All labels, icons and availability live in `ref-core`.
use super::*;
use ref_core::panels::{context, menu, player};
use ref_core::select::CanvasCursor;
use ref_core::theme;
use ref_core::ui::{Node as UiNode, Panel, Value, Widget};

/// Tab favicon: board thumbnail state and downscaling.
pub(crate) mod favicon;

/// The desktop window's `TITLEBAR_H` tab strip (`D/shell/tab_strip.rs`): geometry, hit rectangles
/// and presentation shared with `WindowHost`.
pub(crate) mod tab_strip;

/// Width of the open main-menu dropdown (`.main-dropdown` in `19-main-menu.html`).
const MAIN_DROPDOWN_W: f32 = 264.;
/// Width of an open main-menu submenu (`.sub-dropdown` in `19-main-menu.html`).
const SUB_DROPDOWN_W: f32 = 226.;
/// Width of the item right-click menu (`.ctx-menu-item` in `18-context-menu.html`).
const CTX_ITEM_W: f32 = 242.;
/// Width of the canvas right-click menu (`.ctx-menu-canvas` in `18-context-menu.html`).
const CTX_CANVAS_W: f32 = 236.;
/// Minimum width of a context submenu (`.miref-slot-context-submenu`).
const CTX_SUBMENU_MIN_W: f32 = 210.;
/// Width of the single-selection properties inspector (`.prop-inspector` in `17-properties.html`).
const PROP_SINGLE_W: f32 = 304.;
/// Width of the multi-selection properties inspector (`.multi-inspector` in `25-arrange.html`).
const PROP_MULTI_W: f32 = 288.;
/// Width of the layers & pages panel (`.layers-panel` in `22-layers.html`).
const LAYERS_W: f32 = 282.;
/// Width of the comments panel (`.board-comments-panel` in `21-comments.html`).
const COMMENTS_W: f32 = 318.;
/// `.item-comments-panel` width.
const ITEM_COMMENTS_W: f32 = 318.;
/// Top inset for docked side panels: flush to the window edge (canvas-first), below the tab strip while shown.
const SIDE_TOP: f32 = 0.;
/// Bottom inset for docked side panels: flush to the window edge.
const SIDE_BOTTOM: f32 = 0.;

/// Where the bottom row puts the tool dock (its left edge), and whether the page bar moves up above it. The dock is
/// centred; on a narrower window it slides left to keep clear of the camera island. The page bar sits left of it while
/// there is room for both, so a tool never covers a page's name.
fn bottom_row(viewport_w: f32, pages_w: Option<f32>, dock_w: Option<f32>) -> (f32, bool) {
    let Some(dock_w) = dock_w else { return (theme::SPACE_14, false) };
    let free = viewport_w - dock_w;
    let dock_x = (free / 2.).min(free - theme::DOCK_CAMERA_CLEAR_W).max(theme::SPACE_14);
    let pages_up = pages_w.is_some_and(|w| theme::SPACE_14 + w + theme::SPACE_10 > dock_x);
    (dock_x, pages_up)
}
/// Width of the inline table row/column action menu (`.row-menu` in `20-table.html`).
const TABLE_MENU_W: f32 = 198.;

/// Choose the GPUI cursor style for a core canvas cursor intent (custom rotate cursors are applied via AppKit).
pub fn canvas_cursor(cursor: CanvasCursor) -> CursorStyle {
    match cursor {
        CanvasCursor::Default | CanvasCursor::Rotate(_) => CursorStyle::Arrow,
        CanvasCursor::Grab => CursorStyle::OpenHand,
        CanvasCursor::Grabbing => CursorStyle::ClosedHand,
        CanvasCursor::Crosshair => CursorStyle::Crosshair,
        CanvasCursor::Resize(deg) => match ((deg.rem_euclid(180.0) / 45.0).round() as usize) % 4 {
            0 => CursorStyle::ResizeLeftRight,
            1 => CursorStyle::ResizeUpLeftDownRight,
            2 => CursorStyle::ResizeUpDown,
            _ => CursorStyle::ResizeUpRightDownLeft,
        },
    }
}

/// Which part of a colour picker is currently being dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorDragKind {
    /// Saturation/brightness 2D square.
    Sv,
    /// Horizontal hue bar.
    Hue,
    /// RGB channel slider (`0` = R, `1` = G, `2` = B).
    Channel(usize),
}

/// Active pointer drag inside a colour picker, tracked window-wide until mouse-up.
#[derive(Clone)]
pub(crate) struct ColorDrag {
    pub(crate) panel: Panel,
    pub(crate) base_id: String,
    pub(crate) kind: ColorDragKind,
    pub(crate) bounds: std::rc::Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// Active table column or row border resize drag, tracked window-wide until mouse-up.
#[derive(Clone, Copy)]
pub(crate) struct TableResizeDrag {
    pub(crate) is_row: bool,
    pub(crate) index: usize,
    pub(crate) start_pos: f32,
}

/// Active pointer drag on a range slider, tracked window-wide until mouse-up.
#[derive(Clone)]
pub(crate) struct SliderDrag {
    pub(crate) panel: Panel,
    pub(crate) id: String,
    pub(crate) min: f32,
    pub(crate) max: f32,
    pub(crate) bounds: std::rc::Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// Active drag of a floating bar's grip, tracked window-wide until mouse-up.
#[derive(Clone, Copy)]
pub(crate) struct BarDrag {
    /// Pointer position at press time.
    pub(crate) start_mouse: [f32; 2],
    /// The bar's top-left at press time.
    pub(crate) start_bar: [f32; 2],
    /// The bar kind the drag started on; moves are ignored once the panel shows another kind.
    pub(crate) kind: ref_core::bars::BarKind,
}

/// Active pointer drag inside the minimap navigator, tracked window-wide until mouse-up.
#[derive(Clone)]
pub(crate) struct MinimapDrag {
    pub(crate) bounds: std::rc::Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// Minimal shell gesture and transient overlay tracking.
#[derive(Default)]
pub struct ShellUi {
    /// Screen position where the right mouse button was pressed, if currently down.
    pub(super) right_down: Option<[f32; 2]>,
    /// macOS: `(screen mouse, window origin)` at the start of a Right-MB window move. AppKit's window drag only
    /// follows the left button, so the shell moves the frame itself by the screen mouse delta.
    pub(super) right_move_grab: Option<([f32; 2], [f32; 4])>,
    /// True while a maximized Right-MB drag is panning the canvas instead of moving the window.
    pub(super) right_drag_pan: bool,
    /// True while a locked-window Left-MB drag is panning the canvas.
    pub(super) locked_left_pan: bool,
    /// Slider currently being dragged window-wide so cursor drift keeps tracking until mouse-up.
    pub(crate) dragging_slider: Option<SliderDrag>,
    /// Floating bar being moved by its grip.
    pub(crate) dragging_bar: Option<BarDrag>,
    /// Active colour picker spectrum/hue/channel drag.
    pub(crate) dragging_color: Option<ColorDrag>,
    /// Active table column/row drag-resize gesture.
    pub(crate) dragging_table_resize: Option<TableResizeDrag>,
    /// Active pointer drag inside the minimap navigator.
    pub(crate) dragging_minimap: Option<MinimapDrag>,
    /// Measured screen bounds of the minimap canvas surface.
    pub(crate) minimap_bounds: std::rc::Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The page bar is on a second row above the tool dock (`bottom_row`): the bottom edge zone reaches that far.
    pub(crate) pages_up: std::rc::Rc<Cell<bool>>,
    /// Cached parsed minimap model keyed by core's JSON payload.
    pub(crate) minimap_cache: Option<(String, std::sync::Arc<ref_core::panels::minimap::Model>)>,
    /// Focus handle of the currently open colour popover so dragging blurs text inputs without breaking Escape.
    pub(crate) popover_focus: Option<FocusHandle>,
    /// Local GPUI widget popovers (`ColorWell`, `Stepper`, `Combobox`, `Select`) currently open, keyed
    /// by widget id -> owning panel, so auto-hide chrome stays revealed while interacting with them.
    pub(crate) open_local_popovers: std::collections::HashMap<String, Panel>,
    /// Outer height the Adjust Color panel may use, keyed by popover id, so it never covers the selected image.
    pub(crate) popover_max_height: std::collections::HashMap<String, f32>,
    /// Scroll handle for the Layers & pages list so the selected row scrolls into view.
    pub(crate) layers_scroll: ScrollHandle,
    /// Last selected item id scrolled into view in the Layers panel.
    pub(crate) layers_scrolled_id: Option<String>,
    /// UI input ID waiting to be focused once mounted on the next render (e.g. double-clicked table cell).
    pub(crate) pending_focus: Option<String>,
    /// Logical window bounds of interactive overlay controls collected during prepaint while click-through is on.
    pub(crate) overlay_rects: std::rc::Rc<std::cell::RefCell<Vec<platform::InteractiveRect>>>,
    /// Left edge of the app-menu button inside the tab strip (set by `WindowHost` each frame), so the
    /// menu bar opens right under it.
    pub(crate) strip_lead_x: Cell<f32>,
}

fn dropdown_left(category: &str) -> f32 {
    match category {
        "file" => theme::SPACE_14,
        "edit" => 64.,
        "insert" => 116.,
        "object" => 184.,
        "view" => 254.,
        "help" => 312.,
        _ => theme::SPACE_14,
    }
}

fn menu_surface(id: &'static str, width: f32) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .p(px(theme::SPACE_5))
        .rounded(px(theme::MENU_R))
        .bg(col(theme::MENU_BG))
        .border_1()
        .border_color(col(theme::LINE_STRONG))
        .shadow(ui_view::shadows_with_spec(&theme::SHADOW_POPOVER))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// Height of the rows above the trigger: the `anchor` row when given, else the selected `>` row.
fn submenu_offset(dropdown: &ref_core::ui::Node, anchor: Option<&str>) -> f32 {
    let mut y = 0.;
    for child in &dropdown.children {
        let is_trigger = match anchor {
            Some(id) => child.id == id,
            None => matches!(&child.widget, ref_core::ui::Widget::Button { selected: true, shortcut: Some(sc), .. } if sc == ">"),
        };
        if is_trigger {
            break;
        }
        y += match child.widget {
            ref_core::ui::Widget::Divider => theme::BORDER_W + theme::SPACE_4 * 2. + theme::SPACE_1,
            ref_core::ui::Widget::Text { .. } if child.id == "ctx:head" || child.id.starts_with("ctx:sec:") => 22. + theme::SPACE_1,
            ref_core::ui::Widget::Row { .. } if child.id == "ctx:reactions" => theme::CTL_SM + theme::SPACE_3 + theme::SPACE_5 + theme::SPACE_1,
            _ => theme::CTL_SM + theme::SPACE_1,
        };
    }
    y
}

/// Estimated width of the flat top-actions group (icon buttons, dividers, Share, avatars).
fn strip_actions_width(right: &UiNode) -> f32 {
    let gap = theme::SPACE_3;
    let mut w = 0.0;
    for (i, c) in right.children.iter().enumerate() {
        w += match &c.widget {
            Widget::Divider => theme::SPACE_6,
            Widget::ActionButton { .. } => 76.0,
            Widget::AvatarStack { members } => 22.0 * members.len().min(4) as f32 + 8.0,
            _ => theme::CTL_H,
        };
        if i > 0 {
            w += gap;
        }
    }
    w + theme::SPACE_8
}

/// Placement result for a cascading submenu beside its parent menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SubmenuPlacement {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) max_h: f32,
    pub(crate) flipped: bool,
}

/// Place a cascading submenu beside its parent menu:
/// - Lines the submenu's first item up with the hovered row (`row_top - first_item_offset`).
/// - Shifts UP just enough if it would overflow the bottom edge with `margin`, never down
///   (except clamping to `min_top`).
/// - Flips to the left side of the parent menu when there is no room on the right.
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_submenu(
    parent_left: f32,
    parent_width: f32,
    row_top: f32,
    first_item_offset: f32,
    sub_width: f32,
    sub_height: f32,
    window_size: [f32; 2],
    min_top: f32,
    margin: f32,
    gap: f32,
) -> SubmenuPlacement {
    let right = parent_left + parent_width + gap;
    let max_right = window_size[0] - margin;
    let flipped = right + sub_width > max_right;
    let raw_left = if flipped { parent_left - sub_width - gap } else { right };
    let max_left = (max_right - sub_width).max(margin);
    // A left flip keeps its gap to the parent before the window margin: the margin may shrink
    // to 0 so the panels never touch.
    let min_left = if flipped { raw_left.clamp(0.0, margin) } else { margin };
    let left = raw_left.clamp(min_left, max_left.max(min_left));

    let max_bottom = window_size[1] - margin;
    let avail_h = (max_bottom - min_top).max(0.0);
    let used_h = sub_height.min(avail_h);
    let desired_top = row_top - first_item_offset;
    let max_top = (max_bottom - used_h).max(min_top);
    let top = desired_top.min(max_top).max(min_top);
    let max_h = (max_bottom - top).max(0.0);
    SubmenuPlacement { left, top, max_h, flipped }
}

/// Offset from a submenu surface's top edge to the top of its first clickable item.
fn submenu_first_item_offset(sub: &ref_core::ui::Node) -> f32 {
    let pad = theme::SPACE_5 + theme::BORDER_W;
    if sub.children.first().is_some_and(|n| n.id.starts_with("ctx:sec:")) {
        pad + 22.0 + theme::SPACE_1
    } else {
        pad
    }
}

fn panel_surface(id: &'static str, width: f32) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .bg(col(theme::ISLAND_SOLID_FLOAT))
        .border_1()
        .border_color(col(theme::LINE_STRONG))
        .flex()
        .flex_col()
        .overflow_hidden()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

impl Studio {
    /// A click outside closes every open menu level at once (Esc still closes one level).
    fn dismiss_all_menus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // ClosePopover drops one level per call (deepest submenu first); repeat until nothing is open.
        for _ in 0..6 {
            if self.core.popover_id().is_none() {
                break;
            }
            self.dispatch_event(Event::Run(Action::ClosePopover), window, cx);
        }
    }
}

pub(crate) fn menu_dismiss_backdrop(id: &'static str, cx: &mut Context<Studio>) -> AnyElement {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.dismiss_all_menus(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, _, window, cx| {
                cx.stop_propagation();
                this.dismiss_all_menus(window, cx);
            }),
        )
        .into_any_element()
}

fn panel_close_button(
    id: &'static str,
    panel: Panel,
    event_id: &'static str,
    cx: &mut Context<Studio>,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(theme::CTL_SM))
        .rounded(px(theme::R_XS))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .cursor_pointer()
        .hover(|d| d.bg(col(theme::ISLAND_RAISED)))
        .active(|d| d.opacity(theme::OPACITY_PRESSED))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, window, cx| {
            this.dispatch_event(Event::Ui(panel, event_id.into(), Value::Click), window, cx);
        }))
        .child(svg().path("close.svg").size(px(theme::ICO_SM)).text_color(col(theme::MUTED)))
}

fn extract_title_and_body(node: &UiNode, title_id: &str) -> (String, UiNode) {
    let mut title = String::new();
    let mut rest = Vec::with_capacity(node.children.len());
    for child in &node.children {
        if child.id == title_id
            && let Widget::Text { text, .. } = &child.widget
        {
            title = text.clone();
        } else {
            rest.push(child.clone());
        }
    }
    (title, UiNode::with(node.id.clone(), node.widget.clone(), rest))
}

impl Studio {
    pub(super) fn sync_file_drag(&mut self, cx: &App) {
        if !cx.has_active_drag() && !self.held_file_drag && !self.native_drag_active && self.core.dragging_files() {
            let state = self.ui_state();
            let _ = self.core.dispatch(Event::DragFiles(false), &state);
        }
    }

    /// The top-bar actions as a flat group for the tab strip row, with an estimated width.
    pub(crate) fn strip_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(AnyElement, f32)> {
        let topbar = self.core.panel(Panel::TopBar)?;
        let right = topbar.children.iter().find(|n| n.id == "topbar:right")?;
        let width = strip_actions_width(right);
        let el = ui_view::render(self, right, Panel::TopBar, window, cx);
        Some((el, width))
    }

    /// The app-menu button (`topbar:menu`) for the tab strip's leading edge, with its width. With the
    /// strip shown it lives there and opens the menu downward, instead of floating over the board.
    /// Shells with a native system menu bar (macOS) have no in-app menu button.
    pub(crate) fn strip_lead(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(AnyElement, f32)> {
        if cfg!(target_os = "macos") {
            return None;
        }
        let button = ref_core::panels::topbar::app_menu_button(&self.core);
        let el = ui_view::render(self, &button, Panel::TopBar, window, cx);
        Some((el, theme::CTL_H + theme::SPACE_8))
    }

    pub(crate) fn left_panel_width(&self) -> Option<f32> {
        self.core.panel(Panel::Layers).map(|_| LAYERS_W)
    }

    pub(crate) fn right_panel_width(&self) -> Option<f32> {
        if self.core.panel(Panel::Properties).is_some() {
            let multi = self.core.selection().len() > 1;
            let text = self
                .core
                .selection()
                .first()
                .and_then(|id| self.core.board()?.get(id))
                .is_some_and(board::is_text);
            Some(if multi { PROP_MULTI_W } else if text { theme::TEXT_INSPECTOR_W } else { PROP_SINGLE_W })
        } else if self.core.panel(Panel::Comments).is_some() {
            Some(COMMENTS_W)
        } else {
            None
        }
    }

    /// Render the floating board islands, side/inline panels, mode HUDs and open menus.
    pub(super) fn shell(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.bare {
            return Vec::new();
        }
        let working = self.core.working();
        let receded = self.core.chrome_receded();
        let (titlebar_shown, top_shown, bottom_shown) = (
            self.titlebar_revealed(),
            self.topbar_revealed(window, cx),
            self.bottom_revealed(),
        );
        let (left_shown, right_shown) = (self.left_panel_revealed(window, cx), self.right_panel_revealed(window, cx));
        // Edge chrome fades 150 ms in and out; fully hidden it is not mounted at all.
        let (top_alpha, bottom_alpha) = (self.top_alpha(), self.bottom_alpha());
        let (left_alpha, right_alpha) = (self.left_alpha(), self.right_alpha());
        if self.edge_fading() {
            window.request_animation_frame();
        }
        let mut out = Vec::new();

        // Top window-drag hit strip between the top-left and top-right islands (hidden in overlay mode
        // or while the window is locked in place).
        // On Windows, `WindowControlArea::Drag` returns `HTCAPTION` from `WM_NCHITTEST` so native
        // Aero Snap, dragging, and double-click maximize work without consuming `WM_NCLBUTTONDBLCLK`.
        if titlebar_shown && !self.core.modes().overlay && !self.core.modes().window_locked {
            let drag_strip = div()
                .id("win-drag-strip")
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(theme::TITLEBAR_H));
            let drag_strip = if self.core.platform().is_windows() {
                drag_strip.block_mouse_except_scroll().window_control_area(WindowControlArea::Drag)
            } else {
                drag_strip.on_mouse_down(MouseButton::Left, |e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if e.click_count == 1 {
                        window.start_window_move();
                    }
                })
            };
            out.push(drag_strip.into_any_element());
        }

        // Empty board stage and drag-over drop hint (26-empty-board.html).
        if let Some(empty) = self.core.panel(Panel::Empty) {
            out.extend(self.render_empty_panel(&empty, window, cx));
        }

        // Inline table editor and row/column menu over the selected table (20-table.html).
        if !working
            && self.core.selection().len() == 1
            && let Some(table_node) = self.core.panel(Panel::Table)
        {
            out.extend(self.render_table_editor(&table_node, window, cx));
        }

        // Top-Left & Top-Right floating islands (.ui3-tl, .ui3-tr). They sit below the desktop tab
        // strip when it is shown, so tabs and islands never compete for the titlebar row.
        let strip_top = tab_strip::offset(self);
        let topbar = self.core.panel(Panel::TopBar).filter(|_| top_shown);
        if let Some(topbar) = &topbar {
            // With the strip shown, the app-menu button sits in it (`strip_lead`), not here.
            let left = topbar.children.iter().find(|n| n.id == "topbar:left").map(|left| {
                let mut left = left.clone();
                if tab_strip::visible(self) {
                    left.children.retain(|c| c.id != "topbar:menu");
                }
                left
            });
            if let Some(left) = left.filter(|l| !l.children.is_empty()) {
                let el = ui_view::render(self, &left, Panel::TopBar, window, cx);
                out.push(
                    div()
                        .absolute()
                        .top(px(strip_top + theme::SPACE_12))
                        .left(px(theme::SPACE_14))
                        .when(top_alpha < 1., |d| d.opacity(top_alpha))
                        .when(receded, |d| d.opacity(theme::RECEDED_OPACITY))
                        .child(el)
                        .into_any_element(),
                );
            }
            let right_inset = theme::SPACE_14 + self.core.win_caption_clear_w();
            // With the tab strip the right-hand actions are drawn inside the strip row (`WindowHost`).
            if let Some(right) = topbar.children.iter().find(|n| n.id == "topbar:right").filter(|_| !tab_strip::visible(self)) {
                let el = ui_view::render(self, right, Panel::TopBar, window, cx);
                out.push(
                    div()
                        .absolute()
                        .top(px(strip_top + theme::SPACE_12))
                        .right(px(right_inset))
                        .when(top_alpha < 1., |d| d.opacity(top_alpha))
                        .when(receded, |d| d.opacity(theme::RECEDED_OPACITY))
                        .child(el)
                        .into_any_element(),
                );
            }
            if let Some(following) = topbar.children.iter().find(|n| n.id == "topbar:following") {
                let el = ui_view::render(self, following, Panel::TopBar, window, cx);
                out.push(
                    div()
                        .absolute()
                        .top(px(strip_top + theme::FOLLOW_PILL_TOP))
                        .right(px(right_inset))
                        .when(top_alpha < 1., |d| d.opacity(top_alpha))
                        .when(receded, |d| d.opacity(theme::RECEDED_OPACITY))
                        .child(el)
                        .into_any_element(),
                );
            }
        }

        // Bottom-Left floating page bar island (.ui3-bl) and Bottom-Center floating tool dock (.ui3-bc), placed together
        // by their real widths: `bottom_row`.
        let viewport_w = f32::from(window.viewport_size().width);
        let pages = self.core.panel(Panel::Pages).filter(|_| bottom_shown).map(|pages| {
            let el = ui_view::render(self, &pages, Panel::Pages, window, cx);
            // On a narrow window the camera island is on the same upper row: the page bar ends before it.
            let max_w = if viewport_w < theme::DOCK_SHARED_ROW_MIN_W {
                viewport_w - theme::DOCK_CAMERA_CLEAR_W - theme::SPACE_14
            } else {
                theme::PAGES_BAR_MAX_W
            };
            div()
                .flex()
                .max_w(px(max_w))
                .when(bottom_alpha < 1., |d| d.opacity(bottom_alpha))
                .when(receded, |d| d.opacity(theme::RECEDED_OPACITY))
                .child(div().min_w_0().child(el))
                .into_any_element()
        });
        let dock = self.core.panel(Panel::Dock).filter(|_| bottom_shown).map(|dock| {
            let el = ui_view::render_anchored(self, &dock, Panel::Dock, Anchor::BottomLeft, window, cx);
            div()
                .when(bottom_alpha < 1., |d| d.opacity(bottom_alpha))
                .child(div().when(receded, |d| d.opacity(theme::RECEDED_OPACITY)).child(el))
                .into_any_element()
        });
        if pages.is_some() || dock.is_some() {
            let pages_up_cell = self.shell_ui.pages_up.clone();
            out.push(
                canvas(
                    move |bounds, window, cx| {
                        let mut measured = [pages, dock].map(|el| {
                            el.map(|mut el| {
                                let size = el.layout_as_root(
                                    gpui_kit::size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                                    window,
                                    cx,
                                );
                                (el, [f32::from(size.width), f32::from(size.height)])
                            })
                        });
                        let widths = [0, 1].map(|i| measured[i].as_ref().map(|(_, size)| size[0]));
                        let (dock_x, pages_up) = bottom_row(f32::from(bounds.size.width), widths[0], widths[1]);
                        pages_up_cell.set(pages_up);
                        let lift = if pages_up { theme::DOCK_ISLAND_H + theme::SPACE_8 } else { 0. };
                        for (at, (x, up)) in measured.iter_mut().zip([(theme::SPACE_14, lift), (dock_x, 0.)]) {
                            if let Some((el, size)) = at {
                                let y = f32::from(bounds.size.height) - theme::SPACE_14 - up - size[1];
                                el.prepaint_at(bounds.origin + point(px(x), px(y)), window, cx);
                            }
                        }
                        measured
                    },
                    |_, measured, window, cx| {
                        for (mut el, _) in measured.into_iter().flatten() {
                            el.paint(window, cx);
                        }
                    },
                )
                .absolute()
                .inset_0()
                .into_any_element(),
            );
        }

        // Bottom-Right camera controls floating island (.ui3-br), quiet Snap to grid pill, and minimap.
        // On narrow windows it sits above the dock instead of beside it.
        let camera_bottom = if f32::from(window.viewport_size().width) < theme::DOCK_SHARED_ROW_MIN_W
            && self.core.panel(Panel::Dock).is_some() && bottom_shown
        {
            theme::SPACE_14 + theme::DOCK_ISLAND_H + theme::SPACE_8
        } else {
            theme::SPACE_14
        };
        let right_panel_w = right_shown.then(|| self.right_panel_width()).flatten();
        let minimap_el = self
            .core
            .panel(Panel::Minimap)
            .filter(|_| bottom_shown)
            .map(|m| ui_view::render(self, &m, Panel::Minimap, window, cx));
        let (stacked_minimap, offset_minimap) = match (minimap_el, right_panel_w) {
            (Some(el), Some(w)) => (None, Some((el, w))),
            (el, None) => (el, None),
            (None, _) => (None, None),
        };
        if let Some((el, panel_w)) = offset_minimap {
            out.push(
                div()
                    .absolute()
                    .bottom(px(camera_bottom.max(SIDE_BOTTOM)))
                    .right(px(theme::SPACE_14 + panel_w + theme::SPACE_10))
                    .when(receded, |d| d.opacity(theme::RECEDED_OPACITY))
                    .child(el)
                    .into_any_element(),
            );
        }
        if let Some(camera) = self.core.panel(Panel::Camera).filter(|_| bottom_shown) {
            let mut stack = div()
                .absolute()
                .bottom(px(camera_bottom))
                .right(px(theme::SPACE_14))
                .flex()
                .flex_col()
                .items_end()
                .when(bottom_alpha < 1., |d| d.opacity(bottom_alpha))
                .gap(px(theme::SPACE_6));
            if let Some(el) = stacked_minimap {
                stack = stack.child(div().when(receded, |d| d.opacity(theme::RECEDED_OPACITY)).child(el));
            }
            if camera.id == "camera:wrap" && camera.children.len() == 2 {
                let quiet = camera.children[0].id == "camera:snap";
                let pill = ui_view::render(self, &camera.children[0], Panel::Camera, window, cx);
                let island = ui_view::render(self, &camera.children[1], Panel::Camera, window, cx);
                stack = stack
                    .child(div().when(quiet, |d| d.opacity(theme::QUIET_PILL_OPACITY)).child(pill))
                    .child(div().when(receded, |d| d.opacity(theme::RECEDED_OPACITY)).child(island));
            } else {
                let el = ui_view::render(self, &camera, Panel::Camera, window, cx);
                stack = stack.child(div().when(receded, |d| d.opacity(theme::RECEDED_OPACITY)).child(el));
            }
            out.push(stack.into_any_element());
        } else if let Some(el) = stacked_minimap {
            out.push(
                div()
                    .absolute()
                    .bottom(px(camera_bottom))
                    .right(px(theme::SPACE_14))
                    .when(receded, |d| d.opacity(theme::RECEDED_OPACITY))
                    .child(el)
                    .into_any_element(),
            );
        }

        // Floating media playback bar (23-media-player.html).
        if let Some(media_box) = player::media_screen_box(&self.core)
            && let Some(node) = self.core.panel(Panel::Player)
        {
            let rendered = ui_view::render(self, &node, Panel::Player, window, cx);
            let mut el = self.track_interactive_rect(rendered);
            out.push(
                canvas(
                    move |bounds, window, cx| {
                        let measured = el.layout_as_root(
                            gpui_kit::size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                            window,
                            cx,
                        );
                        let [x, y] = player::place(
                            media_box,
                            [measured.width.into(), measured.height.into()],
                            [0., strip_top, bounds.size.width.into(), (f32::from(bounds.size.height) - strip_top).max(0.)],
                        );
                        el.prepaint_at(bounds.origin + point(px(x), px(y)), window, cx);
                        el
                    },
                    |_, mut el, window, cx| el.paint(window, cx),
                )
                .absolute()
                .inset_0()
                .into_any_element(),
            );
        }

        // Docked side panels: Layers (left), Properties (right), Comments (right).
        out.extend(self.render_side_panels(left_shown, right_shown, left_alpha, right_alpha, window, cx));

        // Overlay HUD and Focus mode exit hint (12-focus-mode.html, 13-overlay-mode.html).
        if self.core.active_dialog() != Some(Panel::Overlay)
            && let Some(overlay) = self.core.panel(Panel::Overlay)
        {
            out.push(self.render_overlay_panel(&overlay, window, cx));
        }

        // Standalone click-through ("Transparent to mouse", ⌘T) interactive escape pill.
        if self.core.modes().transparent_to_mouse && !self.core.modes().overlay {
            let pill = div()
                .id("transparent-to-mouse-pill")
                .h(px(theme::CTL_SM))
                .px(px(theme::SPACE_10))
                .rounded(px(theme::R_PILL))
                .bg(col(theme::ISLAND_SOLID_FLOAT))
                .border_1()
                .border_color(col(theme::LINE_STRONG))
                .shadow(ui_view::shadows_with_spec(&theme::SHADOW_POPOVER))
                .flex()
                .items_center()
                .gap(px(theme::SPACE_6))
                .cursor_pointer()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.dispatch_event(crate::window_host::click_through_off(), window, cx);
                }))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .text_color(col(theme::INK))
                        .child(ref_core::i18n::tr("Click-through").into_owned()),
                )
                .child(svg().path("close.svg").size(px(theme::ICO_SM)).text_color(col(theme::MUTED)))
                .into_any_element();
            let tracked = self.track_interactive_rect(pill);
            out.push(
                div()
                    .absolute()
                    .top(px(strip_top + theme::SPACE_12))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(tracked)
                    .into_any_element(),
            );
        }

        // Slideshow navigation, exit and status HUD (14-slideshow.html).
        if let Some(slideshow) = self.core.panel(Panel::Slideshow) {
            out.extend(self.render_slideshow_panel(&slideshow, window, cx));
        }

        // Expanded Application Menubar & Dropdowns (19-main-menu.html).
        if self.core.menu_open()
            && let Some(tree) = self.core.panel(Panel::MainMenu)
        {
            out.extend(self.render_main_menu(&tree, window, cx));
        }

        // Right-Click Context Menu (18-context-menu.html).
        if self.core.context_menu_open()
            && let Some(tree) = self.core.panel(Panel::ContextMenu)
        {
            out.extend(self.render_context_menu(&tree, window, cx));
        }

        out
    }

    pub(super) fn render_empty_panel(
        &mut self,
        tree: &UiNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let stage = tree.children.iter().find(|c| c.id == "empty:stage");
        let hint = tree.children.iter().find(|c| c.id == "empty:drop-hint");
        if hint.is_some() {
            out.push(ui_custom::render_drop_perimeter());
        }
        if let Some(stage_node) = stage {
            let el = ui_view::render(self, stage_node, Panel::Empty, window, cx);
            let top = 174.0_f32.min((self.size[1] - 320.).max(72.));
            out.push(
                div()
                    .absolute()
                    .top(px(top))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(el)
                    .into_any_element(),
            );
        }
        if let Some(hint_node) = hint {
            let el = ui_view::render(self, hint_node, Panel::Empty, window, cx);
            let wrap = if stage.is_some() {
                let top = 528.0_f32.min((self.size[1] - 160.).max(320.));
                div().absolute().top(px(top)).left_0().right_0().flex().justify_center().child(el)
            } else {
                div().absolute().inset_0().flex().items_center().justify_center().child(el)
            };
            out.push(wrap.into_any_element());
        }
        out
    }

    fn track_interactive_rect(&self, el: AnyElement) -> AnyElement {
        if !self.core.modes().effective_click_through() {
            return el;
        }
        let rects = self.shell_ui.overlay_rects.clone();
        let measure = canvas(
            move |bounds, _, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                if w > 0.0 && h > 0.0 {
                    rects.borrow_mut().push(platform::InteractiveRect {
                        x: f32::from(bounds.origin.x),
                        y: f32::from(bounds.origin.y),
                        width: w,
                        height: h,
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full();
        div().relative().child(el).child(measure).into_any_element()
    }

    fn render_overlay_panel(
        &mut self,
        node: &UiNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if node.id == "overlay" {
            let el = if self.core.modes().click_through
                && let Widget::Stack { gap } = node.widget
                && let Some((hud_node, rest)) = node.children.split_first()
            {
                let hud_rendered = ui_view::render(self, hud_node, Panel::Overlay, window, cx);
                let hud = self.track_interactive_rect(hud_rendered);
                let tail: Vec<AnyElement> = rest
                    .iter()
                    .map(|c| ui_view::render(self, c, Panel::Overlay, window, cx))
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(gap))
                    .child(hud)
                    .children(tail)
                    .into_any_element()
            } else {
                ui_view::render(self, node, Panel::Overlay, window, cx)
            };
            div()
                .absolute()
                .top(px(theme::SPACE_12))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(el)
                .into_any_element()
        } else {
            let el = ui_view::render(self, node, Panel::Overlay, window, cx);
            div()
                .absolute()
                .right(px(theme::SPACE_16))
                .bottom(px(theme::SPACE_16))
                .child(el)
                .into_any_element()
        }
    }

    fn render_slideshow_panel(
        &mut self,
        tree: &UiNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(exit) = tree.children.iter().find(|c| c.id == "slideshow:exit") {
            let el = ui_view::render(self, exit, Panel::Slideshow, window, cx);
            out.push(
                div()
                    .absolute()
                    .top(px(theme::SPACE_18))
                    .right(px(theme::SPACE_18))
                    .p(px(theme::SPACE_4))
                    .rounded(px(theme::R_MD))
                    .bg(col(theme::ISLAND_QUIET_BG))
                    .border_1()
                    .border_color(col(theme::ISLAND_QUIET_LINE))
                    .shadow(ui_view::shadows_with_spec(&theme::SHADOW_ISLAND))
                    .block_mouse_except_scroll()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(el)
                    .into_any_element(),
            );
        }
        if let Some(prev) = tree.children.iter().find(|c| c.id == "slideshow:prev") {
            let el = ui_view::render(self, prev, Panel::Slideshow, window, cx);
            out.push(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(26.))
                    .flex()
                    .items_center()
                    .child(el)
                    .into_any_element(),
            );
        }
        if let Some(next) = tree.children.iter().find(|c| c.id == "slideshow:next") {
            let el = ui_view::render(self, next, Panel::Slideshow, window, cx);
            out.push(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(26.))
                    .flex()
                    .items_center()
                    .child(el)
                    .into_any_element(),
            );
        }
        if let Some(Widget::Custom { data, .. }) = tree.children.iter()
            .find(|c| c.id == "slideshow:countdown").map(|c| &c.widget)
        {
            let left: f32 = data.parse().unwrap_or(0.);
            out.push(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w(relative(left.clamp(0., 1.)))
                    .h(px(2.))
                    .bg(col(theme::ACCENT))
                    .into_any_element(),
            );
        }
        if let Some(hud) = tree.children.iter().find(|c| c.id == "slideshow:hud") {
            let el = ui_view::render(self, hud, Panel::Slideshow, window, cx);
            out.push(
                div()
                    .absolute()
                    .bottom(px(theme::SPACE_22))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(el)
                    .into_any_element(),
            );
        }
        out
    }

    fn render_side_panels(
        &mut self,
        left_shown: bool,
        right_shown: bool,
        left_alpha: f32,
        right_alpha: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let props = self.core.panel(Panel::Properties);
        let layers = self.core.panel(Panel::Layers);
        let comments = self.core.panel(Panel::Comments);
        // The core opens at most one side panel (`Core::dialog`); draw whichever one it builds.
        let chosen = if props.is_some() {
            Some(Panel::Properties)
        } else if layers.is_some() {
            Some(Panel::Layers)
        } else if comments.is_some() {
            Some(Panel::Comments)
        } else {
            self.shell_ui.layers_scrolled_id = None;
            return Vec::new();
        };
        if chosen != Some(Panel::Layers) {
            self.shell_ui.layers_scrolled_id = None;
        }
        let mut out = Vec::new();
        match chosen {
            Some(Panel::Layers) if left_shown && let Some(node) = layers => {
                let el = self.render_layers_panel(&node, window, cx);
                out.push(if left_alpha < 1. { div().opacity(left_alpha).child(el).into_any_element() } else { el });
            }
            Some(Panel::Properties) if right_shown && let Some(node) = props => {
                let el = self.render_properties_panel(&node, window, cx);
                out.push(if right_alpha < 1. { div().opacity(right_alpha).child(el).into_any_element() } else { el });
            }
            Some(Panel::Comments) if right_shown && let Some(node) = comments => {
                let el = self.render_comments_panel(&node, Panel::Comments, window, cx);
                out.push(if right_alpha < 1. { div().opacity(right_alpha).child(el).into_any_element() } else { el });
            }
            _ => {}
        }
        if let Some(node) = self.core.panel(Panel::ItemComments) {
            out.push(self.render_comments_panel(&node, Panel::ItemComments, window, cx));
        }
        out
    }

    fn render_layers_panel(
        &mut self,
        node: &UiNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let side_top = SIDE_TOP + tab_strip::offset(self);
        let (title, _) = extract_title_and_body(node, "layers:title");
        let shortcut = node
            .children
            .iter()
            .find(|c| c.id == "layers:shortcut")
            .map(|c| ui_view::render_anchored(self, c, Panel::Layers, Anchor::TopLeft, window, cx));
        let tabs = node
            .children
            .iter()
            .find(|c| c.id == "layers:tabs")
            .map(|c| ui_view::render_anchored(self, c, Panel::Layers, Anchor::TopLeft, window, cx));
        let search = node
            .children
            .iter()
            .find(|c| c.id == "layers:search")
            .map(|c| ui_view::render_anchored(self, c, Panel::Layers, Anchor::TopLeft, window, cx));
        let list_node = node.children.iter().find(|c| c.id == "layers:list");
        let selected_idx = list_node.and_then(|list| {
            list.children.iter().position(|row| {
                row.children.iter().any(|c| matches!(c.widget, Widget::Button { selected: true, .. }))
            })
        });
        let current_sel = self.core.selection().first().cloned();
        if current_sel != self.shell_ui.layers_scrolled_id {
            self.shell_ui.layers_scrolled_id = current_sel;
            if let Some(idx) = selected_idx {
                self.shell_ui.layers_scroll.scroll_to_item(idx);
            }
        }
        let list_rows: Vec<AnyElement> = list_node
            .map(|list| {
                list.children
                    .iter()
                    .map(|c| ui_view::render_anchored(self, c, Panel::Layers, Anchor::TopLeft, window, cx))
                    .collect()
            })
            .unwrap_or_default();
        let foot = node
            .children
            .iter()
            .find(|c| c.id == "layers:foot")
            .map(|c| ui_view::render_anchored(self, c, Panel::Layers, Anchor::TopLeft, window, cx));
        let head = div()
            .w_full()
            .px(px(theme::SPACE_12))
            .py(px(theme::SPACE_10))
            .border_b_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_8))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_8))
                    .child(svg().path("layers.svg").size(px(theme::ICO_SM)).flex_shrink_0().text_color(col(theme::MUTED)))
                    .child(
                        ui_view::style_tnum(div(), theme::TYPE_PANEL_HEAD)
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(col(theme::INK_STRONG))
                            .child(title),
                    )
                    .children(shortcut),
            )
            .child(panel_close_button("layers-close", Panel::Layers, "layers:close", cx));
        panel_surface("layers-panel", LAYERS_W)
            .absolute()
            .left_0()
            .top(px(side_top))
            .bottom(px(SIDE_BOTTOM))
            .child(head)
            .when_some(tabs, |d, el| d.child(div().px(px(theme::SPACE_12)).py(px(theme::SPACE_10)).child(el)))
            .when_some(search, |d, el| d.child(div().px(px(theme::SPACE_12)).pb(px(theme::SPACE_10)).child(el)))
            .child(
                div()
                    .id("layers-scroll")
                    .track_scroll(&self.shell_ui.layers_scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(theme::SPACE_8))
                    .pb(px(theme::SPACE_8))
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .children(list_rows),
            )
            .when_some(foot, |d, el| {
                d.child(
                    div()
                        .w_full()
                        .px(px(theme::SPACE_14))
                        .py(px(theme::SPACE_9))
                        .border_t_1()
                        .border_color(col(theme::LINE_SOFT))
                        .flex_shrink_0()
                        .child(el),
                )
            })
            .into_any_element()
    }

    fn right_dock_top(&self, window: &Window) -> f32 {
        let windows_caption_visible = self.core.win_caption_clear_w() > 0.0
            && !self.bare
            && !self.hides_caption_controls(window);
        right_dock_top(tab_strip::offset(self), windows_caption_visible)
    }

    fn render_properties_panel(
        &mut self,
        node: &UiNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let side_top = self.right_dock_top(window);
        let multi = self.core.selection().len() > 1;
        let text = self.core.selection().first().and_then(|id| self.core.board()?.get(id)).is_some_and(board::is_text);
        let width = if multi { PROP_MULTI_W } else if text { theme::TEXT_INSPECTOR_W } else { PROP_SINGLE_W };
        let (title, body_node) = extract_title_and_body(node, "properties:title");
        let body = ui_view::render_anchored(self, &body_node, Panel::Properties, Anchor::TopRight, window, cx);
        let head = div()
            .w_full()
            .px(px(theme::SPACE_12))
            .py(px(theme::SPACE_10))
            .border_b_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_8))
            .flex_shrink_0()
            .child(
                ui_view::style_tnum(div(), theme::TYPE_PANEL_HEAD)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(col(theme::INK_STRONG))
                    .child(title),
            )
            .child(panel_close_button("properties-close", Panel::Properties, "properties:close", cx));
        let max_h = (self.size[1] - side_top - SIDE_BOTTOM).max(160.);
        panel_surface("properties-panel", width)
            .absolute()
            .top(px(side_top))
            .right_0()
            .when(!multi && !text, |d| d.bottom(px(SIDE_BOTTOM)))
            .when(multi || text, |d| d.max_h(px(max_h)))
            .child(head)
            .child(
                div()
                    .id("properties-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(!multi && !text, |d| d.px(px(13.)).py(px(theme::SPACE_11)))
                    .child(body),
            )
            .into_any_element()
    }

    fn render_comments_panel(
        &mut self,
        node: &UiNode,
        panel: Panel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let side_top = SIDE_TOP + tab_strip::offset(self);
        let is_item = panel == Panel::ItemComments;
        let head_icon = if is_item { "grip-vertical.svg" } else { "comment.svg" };
        let mut title = String::new();
        let mut compose: Option<&UiNode> = None;
        let mut mid_nodes = Vec::new();
        for child in &node.children {
            if child.id == "comments:title"
                && let Widget::Text { text, .. } = &child.widget
            {
                title = text.clone();
            } else if child.id == "comments:compose" {
                compose = Some(child);
            } else {
                mid_nodes.push(child.clone());
            }
        }
        let body_node = UiNode::with(node.id.clone(), node.widget.clone(), mid_nodes);
        let body = ui_view::render_anchored(self, &body_node, panel, Anchor::TopRight, window, cx);
        let compose_el =
            compose.map(|c| ui_view::render_anchored(self, c, panel, Anchor::TopRight, window, cx));
        let head = div()
            .w_full()
            .pb(px(theme::SPACE_9))
            .border_b_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_8))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(svg().path(head_icon).size(px(theme::ICO_SM)).flex_shrink_0().text_color(col(theme::MUTED)))
                    .child(
                        ui_view::style_tnum(div(), theme::TYPE_PANEL_HEAD)
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(col(theme::INK_STRONG))
                            .child(title),
                    ),
            )
            .child(panel_close_button(
                if is_item { "item-comments-close" } else { "comments-close" },
                panel,
                if is_item { "comments:item-close" } else { "comments:close" },
                cx,
            ));
        if is_item {
            // `.item-comments-panel`: 318px wide, beside the item, never under the top islands.
            let rect = self.core.selection().first().and_then(|id| self.core.board()?.get(id))
                .map(|item| self.core.screen_rect(item)).unwrap_or([0.; 4]);
            let (vw, vh) = (f64::from(f32::from(window.viewport_size().width)), f64::from(f32::from(window.viewport_size().height)));
            let left = (rect[0] + rect[2] + 34.).min(vw - ITEM_COMMENTS_W as f64 - COMMENTS_W as f64 - 28.).max(14.);
            let top = (rect[1] - 81.)
                .clamp(f64::from(side_top), (vh - 420.).max(f64::from(side_top)));
            let max_h = (vh - top - f64::from(SIDE_BOTTOM)).max(f64::from(theme::ITEM_COMMENTS_MIN_H)) as f32;
            return panel_surface("item-comments-panel", ITEM_COMMENTS_W)
                .absolute()
                .left(px(left as f32))
                .top(px(top as f32))
                .max_h(px(max_h))
                .px(px(theme::SPACE_14))
                .py(px(theme::SPACE_12))
                .gap(px(theme::SPACE_10))
                .child(head)
                .child(
                    div()
                        .id("item-comments-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(body),
                )
                .when_some(compose_el, |d, el| d.child(div().flex_shrink_0().child(el)))
                .into_any_element();
        }
        panel_surface("comments-panel", COMMENTS_W)
            .absolute()
            .top(px(self.right_dock_top(window)))
            .right_0()
            .bottom(px(SIDE_BOTTOM))
            .px(px(theme::SPACE_14))
            .py(px(theme::SPACE_12))
            .gap(px(theme::SPACE_10))
            .child(head)
            .child(
                div()
                    .id("comments-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .when_some(compose_el, |d, el| d.child(div().flex_shrink_0().pt(px(theme::SPACE_4)).child(el)))
            .into_any_element()
    }

    fn render_table_editor(
        &mut self,
        tree: &UiNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let [item_id] = self.core.selection() else {
            return Vec::new();
        };
        let item_id = item_id.clone();
        let Some(item) = self.core.board().and_then(|b| b.get(&item_id)).cloned() else {
            return Vec::new();
        };
        let Some(table) = item.table.as_ref() else {
            return Vec::new();
        };
        let cam = self.core.shown_camera();
        // Align to the table's unrotated screen box (exact match when unrotated; centered on rotated tables
        // since GPUI inputs do not support arbitrary DOM rotation, while the canvas table hides underneath).
        let rect = cam
            .rect_to_screen([item.x, item.y, item.width, item.height])
            .map(|v| v as f32);
        if rect[2] < 24. || rect[3] < 16. || table.columns.is_empty() || table.heights.is_empty() {
            return Vec::new();
        }
        let mirror_x = cam.flip_x ^ item.flip_x;
        let col_order: Vec<usize> = if mirror_x {
            (0..table.columns.len()).rev().collect()
        } else {
            (0..table.columns.len()).collect()
        };
        let scale = (item.font_size / 16.).max(0.25);
        let col_widths: Vec<f32> = table.columns.iter().map(|&w| (w * cam.zoom) as f32).collect();
        let row_heights: Vec<f32> = table.heights.iter().map(|&h| (h * cam.zoom) as f32).collect();
        let total_w: f32 = col_widths.iter().sum();
        let total_h: f32 = row_heights.iter().sum();
        let title_world = ref_core::table_style::title_height(&item);
        let titlebar_h = if !item.name.is_empty() && title_world > 0. {
            (title_world * cam.zoom) as f32
        } else {
            0.
        };
        let border_w = ((scale.max(1.) * cam.zoom) as f32).max(1.);
        let base_cs = ref_core::table_style::resolve_cell_style(&item, 0, 0);
        let outer_border = frame::color(&base_cs.border);

        let titlebar_el = (titlebar_h > 0.).then(|| {
            let title_bg = item
                .table_style
                .as_ref()
                .map_or(ref_core::table_style::DEFAULT_HEADER, |s| s.header.as_str());
            let title_ink = ref_core::table_style::ink_for_fill(title_bg);
            let pad = (8. * scale * cam.zoom) as f32;
            let inner = tree
                .find("table:titlebar")
                .map(|n| ui_view::render(self, n, Panel::Table, window, cx));
            div()
                .w(px(total_w))
                .h(px(titlebar_h))
                .flex_shrink_0()
                .px(px(pad))
                .bg(raw_col(frame::color(title_bg)))
                .text_color(raw_col(frame::color(title_ink)))
                .border_b(px(border_w))
                .border_color(raw_col(outer_border))
                .flex()
                .items_center()
                .children(inner)
        });

        let mut grid_rows = Vec::with_capacity(row_heights.len());
        for (r, &rh) in row_heights.iter().enumerate() {
            let is_last_row = r + 1 == row_heights.len();
            let mut cells = Vec::with_capacity(col_widths.len());
            for (vis_idx, &c) in col_order.iter().enumerate() {
                let cw = col_widths[c];
                let is_last_vis_col = vis_idx + 1 == col_order.len();
                let cell_id = ref_core::panels::table::cell_id(&item_id, r, c);
                let cs = ref_core::table_style::resolve_cell_style(&item, r, c);
                let cell_bg = raw_col(frame::color(&cs.fill));
                let cell_fg = raw_col(frame::color(&cs.ink));
                let cell_edge = raw_col(frame::color(&cs.border));
                let cell_el = tree
                    .find(&cell_id)
                    .map(|n| ui_view::render(self, n, Panel::Table, window, cx));
                cells.push(
                    div()
                        .w(px(cw))
                        .h(px(rh))
                        .flex_shrink_0()
                        .bg(cell_bg)
                        .text_color(cell_fg)
                        .when(!is_last_vis_col, |d| d.border_r(px(border_w)).border_color(cell_edge))
                        .when(!is_last_row, |d| d.border_b(px(border_w)).border_color(cell_edge))
                        .flex()
                        .items_start()
                        .overflow_hidden()
                        .children(cell_el),
                );
            }
            grid_rows.push(div().flex().w(px(total_w)).h(px(rh)).flex_shrink_0().children(cells));
        }

        let active_menu = ref_core::panels::table::active_menu(&self.core);
        let col_handles = div()
            .absolute()
            .left_0()
            .top(px(-22. - border_w))
            .flex()
            .children(col_order.iter().map(|&c| {
                let cw = col_widths[c];
                let is_open = active_menu == Some((false, c));
                let handle_id = format!("table:col-handle:{c}");
                div().w(px(cw)).flex_shrink_0().flex().justify_center().child(
                    div()
                        .id(SharedString::from(format!("tbl-col-h-{c}")))
                        .w(px(28.))
                        .h(px(14.))
                        .rounded(px(theme::SPACE_4))
                        .bg(col(if is_open { theme::ACCENT_SOFT } else { theme::ISLAND_SOLID }))
                        .border_1()
                        .border_color(col(if is_open { theme::ACCENT } else { theme::LINE }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.dispatch_event(
                                Event::Ui(Panel::Table, handle_id.clone(), Value::Click),
                                window,
                                cx,
                            );
                        }))
                        .child(svg().path("grip-horizontal.svg").size(px(theme::ICO_XS)).text_color(col(
                            if is_open { theme::ACCENT } else { theme::SUBTLE },
                        ))),
                )
            }));

        let row_handles = div()
            .absolute()
            .left(px(-26. - border_w))
            .top(px(titlebar_h))
            .flex()
            .flex_col()
            .children(row_heights.iter().enumerate().map(|(r, &rh)| {
                let is_open = active_menu == Some((true, r));
                let handle_id = format!("table:row-handle:{r}");
                // The core gives a header row no handle.
                if tree.find(&handle_id).is_none() {
                    return div().h(px(rh)).flex_shrink_0();
                }
                div().h(px(rh)).flex_shrink_0().flex().items_center().child(
                    div()
                        .id(SharedString::from(format!("tbl-row-h-{r}")))
                        .w(px(18.))
                        .h(px(24.))
                        .rounded(px(theme::R_CHIP))
                        .bg(col(if is_open { theme::ACCENT_SOFT } else { theme::ISLAND_SOLID }))
                        .border_1()
                        .border_color(col(if is_open { theme::ACCENT } else { theme::LINE }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.dispatch_event(
                                Event::Ui(Panel::Table, handle_id.clone(), Value::Click),
                                window,
                                cx,
                            );
                        }))
                        .child(svg().path("grip-vertical.svg").size(px(theme::ICO_XS)).text_color(col(
                            if is_open { theme::ACCENT } else { theme::SUBTLE },
                        ))),
                )
            }));

        let card_h = total_h + titlebar_h;
        let can_resize = !item.locked && self.core.capabilities().edit;
        let mut resize_strips: Vec<AnyElement> = Vec::new();
        if can_resize {
            let hit = theme::TABLE_RESIZE_HIT;
            let active_drag = self.shell_ui.dragging_table_resize;
            let mut x_acc = 0.0_f32;
            for &c in &col_order {
                let cw = col_widths[c];
                let edge_x = if mirror_x { x_acc } else { x_acc + cw };
                x_acc += cw;
                let active = active_drag.is_some_and(|d| !d.is_row && d.index == c);
                resize_strips.push(
                    div()
                        .id(SharedString::from(format!("tbl-col-res-{c}")))
                        .absolute()
                        .left(px(edge_x - hit / 2.))
                        .top(px(titlebar_h))
                        .w(px(hit))
                        .h(px(total_h))
                        .flex()
                        .justify_center()
                        .block_mouse_except_scroll()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.shell_ui.dragging_table_resize = Some(TableResizeDrag {
                                    is_row: false,
                                    index: c,
                                    start_pos: f32::from(e.position.x),
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(theme::SPACE_2))
                                .h_full()
                                .when(active, |d| d.bg(col(theme::ACCENT)))
                                .when(!active, |d| d.hover(|h| h.bg(col(theme::ACCENT_BORDER)))),
                        )
                        .into_any_element(),
                );
            }
            let mut y_acc = 0.0_f32;
            for (r, &rh) in row_heights.iter().enumerate() {
                y_acc += rh;
                let active = active_drag.is_some_and(|d| d.is_row && d.index == r);
                resize_strips.push(
                    div()
                        .id(SharedString::from(format!("tbl-row-res-{r}")))
                        .absolute()
                        .left_0()
                        .top(px(titlebar_h + y_acc - hit / 2.))
                        .w(px(total_w))
                        .h(px(hit))
                        .flex()
                        .items_center()
                        .block_mouse_except_scroll()
                        .cursor(CursorStyle::ResizeUpDown)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.shell_ui.dragging_table_resize = Some(TableResizeDrag {
                                    is_row: true,
                                    index: r,
                                    start_pos: f32::from(e.position.y),
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(theme::SPACE_2))
                                .when(active, |d| d.bg(col(theme::ACCENT)))
                                .when(!active, |d| d.hover(|h| h.bg(col(theme::ACCENT_BORDER)))),
                        )
                        .into_any_element(),
                );
            }
        }
        // Draw the outer border outside the `total_w × card_h` grid so border-box sizing never
        // shifts or shrinks the inner cells relative to the canvas table and resize strips.
        let card = div()
            .id("table-inline-card")
            .absolute()
            .left(px(-border_w))
            .top(px(-border_w))
            .w(px(total_w + border_w * 2.))
            .h(px(card_h + border_w * 2.))
            .border(px(border_w))
            .border_color(raw_col(outer_border))
            .overflow_hidden()
            .flex()
            .flex_col()
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(titlebar_el)
            .children(grid_rows);

        let mut out = vec![
            div()
                .absolute()
                .left(px(rect[0]))
                .top(px(rect[1]))
                .w(px(total_w))
                .h(px(card_h))
                .child(card)
                .child(col_handles)
                .child(row_handles)
                .children(resize_strips)
                .into_any_element(),
        ];

        if let Some(hint_node) = tree.find("table:hint") {
            let hint_el = ui_view::render(self, hint_node, Panel::Table, window, cx);
            out.push(
                div()
                    .absolute()
                    .left(px(rect[0]))
                    .top(px(rect[1] + card_h + border_w + theme::TABLE_HINT_GAP))
                    .child(hint_el)
                    .into_any_element(),
            );
        }

        if let Some((is_row, idx)) = active_menu
            && let Some(menu_node) = tree.find("table:action-menu")
        {
            let max_x = (self.size[0] - TABLE_MENU_W - theme::SPACE_14).max(theme::SPACE_14);
            let side_top = SIDE_TOP + tab_strip::offset(self);
            let max_y = (self.size[1] - 280.).max(side_top);
            let (menu_x, menu_y) = if is_row {
                let y_off: f32 = row_heights.iter().take(idx).sum();
                (
                    (rect[0] - 26. - border_w - TABLE_MENU_W - theme::SPACE_14).clamp(theme::SPACE_14, max_x),
                    (rect[1] + titlebar_h + y_off).clamp(side_top, max_y),
                )
            } else {
                let x_off: f32 = col_order
                    .iter()
                    .take_while(|&&c| c != idx)
                    .map(|&c| col_widths[c])
                    .sum();
                (
                    (rect[0] + x_off).clamp(theme::SPACE_14, max_x),
                    (rect[1] + theme::SPACE_8).clamp(side_top, max_y),
                )
            };
            let content = ui_view::render(self, menu_node, Panel::Table, window, cx);
            out.push(menu_dismiss_backdrop("table-menu-backdrop", cx));
            out.push(
                menu_surface("table-row-menu", TABLE_MENU_W)
                    .absolute()
                    .left(px(menu_x))
                    .top(px(menu_y))
                    .child(content)
                    .into_any_element(),
            );
        }

        out
    }

    pub(super) fn render_main_menu(
        &mut self,
        tree: &ref_core::ui::Node,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut elements = vec![menu_dismiss_backdrop("main-menu-backdrop", cx)];
        // Under the floating menu button, or straight under the tab strip that holds it.
        let in_strip = tab_strip::visible(self);
        let top_bar_y = if in_strip {
            tab_strip::offset(self) + theme::SPACE_6
        } else {
            theme::TITLEBAR_H + theme::SPACE_12
        };
        let bar_left = if in_strip { self.shell_ui.strip_lead_x.get() } else { theme::SPACE_14 };
        if let Some(bar) = tree.children.first() {
            let bar_el = ui_view::render(self, bar, Panel::MainMenu, window, cx);
            elements.push(
                div()
                    .absolute()
                    .top(px(top_bar_y))
                    .left(px(bar_left))
                    .child(bar_el)
                    .into_any_element(),
            );
        }
        let cat = menu::active_category(&self.core).unwrap_or("file");
        let title_x = ui_view::menubar_title_x(cat).unwrap_or_else(|| dropdown_left(cat));
        let max_menu_w = (self.size[0] - 2.0 * theme::SPACE_8).max(120.0);
        let drop_w = tree
            .children
            .get(1)
            .map(|d| ui_view::measure_menu_width(d, &[], MAIN_DROPDOWN_W, max_menu_w, window))
            .unwrap_or(MAIN_DROPDOWN_W);
        let drop_x = title_x.min((self.size[0] - drop_w - theme::SPACE_8).max(theme::SPACE_8));
        let drop_y = top_bar_y + theme::TITLEBAR_H;
        if let Some(dropdown) = tree.children.get(1) {
            let content = ui_view::render(self, dropdown, Panel::MainMenu, window, cx);
            elements.push(
                menu_surface("main-dropdown", drop_w)
                    .absolute()
                    .top(px(drop_y))
                    .left(px(drop_x))
                    .child(content)
                    .into_any_element(),
            );
        }
        if let (Some(dropdown), Some(submenu)) = (tree.children.get(1), tree.children.get(2)) {
            let sub_w = ui_view::measure_menu_width(submenu, &[], SUB_DROPDOWN_W, max_menu_w, window);
            let sub_h = crate::item_drag::menu_panel_height(submenu);
            let row_top = drop_y + theme::SPACE_5 + theme::BORDER_W + submenu_offset(dropdown, None);
            let place = place_submenu(
                drop_x,
                drop_w,
                row_top,
                submenu_first_item_offset(submenu),
                sub_w,
                sub_h,
                self.size,
                drop_y,
                theme::SPACE_8,
                theme::SPACE_6,
            );
            let content = ui_view::render(self, submenu, Panel::MainMenu, window, cx);
            elements.push(
                menu_surface("sub-dropdown", sub_w)
                    .absolute()
                    .top(px(place.top))
                    .left(px(place.left))
                    .child(content)
                    .into_any_element(),
            );
        }
        elements
    }

    fn render_context_menu(
        &mut self,
        full: &ref_core::ui::Node,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        // Trailing `ctx:submenu` / `ctx:submenu2` children are open cascading columns painted beside their parent.
        let mut primary = full.clone();
        let take_col = |primary: &mut ref_core::ui::Node, id: &str| {
            primary.children.iter().position(|c| c.id == id).map(|i| primary.children.remove(i))
        };
        let submenu = take_col(&mut primary, "ctx:submenu");
        let submenu2 = take_col(&mut primary, context::SUBMENU2);
        let tree = &primary;
        let Some(([x, y], is_item)) = context::position(&self.core) else {
            return Vec::new();
        };
        let min_primary_w = if is_item { CTX_ITEM_W } else { CTX_CANVAS_W };
        let max_menu_w = (self.size[0] - 2.0 * theme::SPACE_8).max(120.0);
        let extra_labels: Vec<String> = if is_item && self.tabs_enabled() && self.core.board_visible() && !self.core.selection().is_empty() {
            crate::item_drag::copy_targets_for(self.tab, self.core.board_id(), cx)
                .into_iter()
                .map(|(_, title)| ref_core::i18n::trf("Copy to {board}", &[("board", &title)]))
                .collect()
        } else {
            Vec::new()
        };
        let extra_targets = extra_labels.len();
        let width = ui_view::measure_menu_width(tree, &extra_labels, min_primary_w, max_menu_w, window);
        let min_top = theme::SPACE_8 + tab_strip::offset(self);
        let layout = crate::item_drag::context_menu_layout(
            [x, y],
            self.size,
            min_top,
            width,
            tree,
            extra_targets,
        );
        let content = ui_view::render(self, tree, Panel::ContextMenu, window, cx);
        // `anchored` measures the real menu and snaps it inside the window (8px margin).
        let snap = |left: f32, top: f32, surface: Stateful<Div>| {
            anchored()
                .position(point(px(left), px(top)))
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(Edges {
                    top: px(min_top),
                    right: px(theme::SPACE_8),
                    bottom: px(theme::SPACE_8),
                    left: px(theme::SPACE_8),
                })
                .child(surface)
                .into_any_element()
        };
        let surface_with_probe = |surface_id: &'static str, w: f32, content: AnyElement| {
            let key = surface_id.to_owned();
            menu_surface(surface_id, w)
                .relative()
                .child(
                    gpui::canvas(
                        move |bounds, window, _| {
                            let rect = [
                                f32::from(bounds.origin.x),
                                f32::from(bounds.origin.y),
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            ];
                            ui_view::record_ctx_rect(key.clone(), rect, window);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(content)
        };
        let mut out = vec![
            menu_dismiss_backdrop("context-menu-backdrop", cx),
            snap(
                layout.left,
                layout.top,
                surface_with_probe("context-menu", width, content),
            ),
        ];
        // Each open level is its own column beside the previous one; first item lines up with the hovered row.
        let mut parent: (&str, &ref_core::ui::Node, f32, f32, f32) = ("context-menu", tree, layout.left, layout.top, width);
        let submenu_levels = [("context-submenu", submenu.as_ref()), ("context-submenu-2", submenu2.as_ref())];
        for (surface_id, col) in submenu_levels {
            let Some(sub) = col else { break };
            let (parent_surface_id, parent_node, est_parent_left, est_parent_top, est_parent_w) = parent;
            // Left/width come from our own placement: the probe rect sits inside the panel padding,
            // which shifted every submenu by the padding (wide gap on the right, none on a left flip).
            let parent_top = ui_view::ctx_rect(parent_surface_id).map_or(est_parent_top, |[_, y, _, _]| y);
            let (parent_left, parent_w) = (est_parent_left, est_parent_w);
            let row_top = sub
                .anchor
                .as_deref()
                .and_then(|id| ui_view::ctx_rect(id).map(|[_, ry, _, _]| ry))
                .unwrap_or_else(|| {
                    parent_top + theme::SPACE_5 + theme::BORDER_W + submenu_offset(parent_node, sub.anchor.as_deref())
                });
            let sub_w = ui_view::measure_menu_width(sub, &[], CTX_SUBMENU_MIN_W, max_menu_w, window);
            // Measure panel height strictly from this submenu's rows + padding (never reuse another submenu's cached height).
            let sub_h = crate::item_drag::menu_panel_height(sub);
            let place = place_submenu(
                parent_left,
                parent_w,
                row_top,
                submenu_first_item_offset(sub),
                sub_w,
                sub_h,
                self.size,
                min_top,
                theme::SPACE_8,
                theme::SPACE_6,
            );
            let content = ui_view::render(self, sub, Panel::ContextMenu, window, cx);
            out.push(
                surface_with_probe(surface_id, sub_w, content)
                    .absolute()
                    .left(px(place.left))
                    .top(px(place.top))
                    .into_any_element(),
            );
            parent = (surface_id, sub, place.left, place.top, sub_w);
        }
        out
    }
}

/// Top inset for right-docked side panels: below the tab strip when shown, and never under
/// the always-visible Windows caption buttons (`top: 0, right: 0`) when the strip is hidden.
const fn right_dock_top(strip_offset: f32, windows_caption_visible: bool) -> f32 {
    let base = SIDE_TOP + strip_offset;
    if windows_caption_visible && base < theme::WIN_CAPTION_BTN_H {
        theme::WIN_CAPTION_BTN_H
    } else {
        base
    }
}

#[cfg(test)]
mod strip_actions_tests {
    use super::{right_dock_top, strip_actions_width, UiNode, Widget};
    use ref_core::theme;

    #[test]
    fn right_dock_top_clears_always_visible_windows_caption_buttons() {
        assert_eq!(right_dock_top(0.0, true), theme::WIN_CAPTION_BTN_H);
        assert_eq!(right_dock_top(theme::TITLEBAR_H, true), theme::TITLEBAR_H);
        assert_eq!(right_dock_top(0.0, false), 0.0);
        assert_eq!(right_dock_top(theme::TITLEBAR_H, false), theme::TITLEBAR_H);
    }

    #[test]
    fn strip_actions_are_found_by_id_when_the_left_island_is_absent() {
        // Canvas-first boards without a title have no `topbar:left`: right is the first child.
        let right = UiNode::with("topbar:right", Widget::Divider, vec![UiNode::leaf("topbar:sep", Widget::Divider)]);
        let topbar = UiNode::with("topbar", Widget::Divider, vec![right]);
        assert!(topbar.children.iter().find(|n| n.id == "topbar:left").is_none());
        let found = topbar.children.iter().find(|n| n.id == "topbar:right").unwrap();
        assert!(strip_actions_width(found) > 0.0);
    }

    #[test]
    fn place_submenu_aligns_first_item_clamps_bottom_and_flips_left() {
        let win = [1280.0, 800.0];
        let top = super::place_submenu(200.0, 242.0, 120.0, 6.0, 220.0, 160.0, win, 12.0, 8.0, 6.0);
        assert!(!top.flipped);
        assert_eq!(top.left, 200.0 + 242.0 + 6.0);
        assert_eq!(top.top, 114.0);
        assert_eq!(top.top + 6.0, 120.0);

        let headed = super::place_submenu(200.0, 242.0, 180.0, 28.0, 436.0, 320.0, win, 12.0, 8.0, 6.0);
        assert_eq!(headed.top, 152.0);
        assert!(!headed.flipped);

        let bottom = super::place_submenu(200.0, 242.0, 700.0, 6.0, 220.0, 240.0, win, 12.0, 8.0, 6.0);
        assert_eq!(bottom.top, 800.0 - 8.0 - 240.0);
        assert_eq!(bottom.top + 240.0, 792.0);

        let flipped = super::place_submenu(950.0, 242.0, 200.0, 6.0, 220.0, 160.0, win, 12.0, 8.0, 6.0);
        assert!(flipped.flipped);
        assert_eq!(flipped.left, 950.0 - 220.0 - 6.0);

        let tall = super::place_submenu(200.0, 242.0, 400.0, 6.0, 220.0, 950.0, win, 12.0, 8.0, 6.0);
        assert_eq!(tall.top, 12.0);
        assert_eq!(tall.max_h, 800.0 - 8.0 - 12.0);
    }

    #[test]
    fn three_row_submenu_near_window_bottom_fits_all_rows_with_8px_margin() {
        let btn = |id: &str, label: &str, sc: Option<&str>| UiNode {
            id: id.into(),
            widget: Widget::Button {
                label: label.into(),
                icon: None,
                shortcut: sc.map(str::to_owned),
                selected: false,
                danger: false,
                disabled: false,
                swatch: None,
            },
            children: Vec::new(),
            highlight: Vec::new(),
            anchor: None,
            checked: None,
        };
        let export_sub = UiNode::with(
            "ctx:submenu",
            Widget::Menu,
            vec![
                btn("ctx:copy-as-image", "Copy as image", None),
                btn("ctx:export-each", "Export each image…", None),
                btn("ctx:export-png", "Export selection as PNG…", Some("⌘E")),
            ],
        );
        let win = [1280.0, 800.0];
        let min_top = theme::SPACE_8;
        let margin = theme::SPACE_8;
        let row_top = win[1] - 20.0;
        let sub_h = crate::item_drag::menu_panel_height(&export_sub);
        let min_expected_h = 3.0 * theme::CTL_SM + 2.0 * (theme::SPACE_5 + theme::BORDER_W);
        assert!(sub_h >= min_expected_h, "sub_h {sub_h} < 3 rows + padding {min_expected_h}");

        let place = super::place_submenu(
            200.0,
            242.0,
            row_top,
            super::submenu_first_item_offset(&export_sub),
            260.0,
            sub_h,
            win,
            min_top,
            margin,
            theme::SPACE_6,
        );
        assert!(place.top >= min_top);
        assert!(place.top + sub_h <= win[1] - margin + 0.01, "bottom {} > {}", place.top + sub_h, win[1] - margin);
        assert!(place.max_h >= sub_h - 0.01, "max_h {} < sub_h {}", place.max_h, sub_h);
    }
}

#[cfg(test)]
mod bottom_row_tests {
    use super::{bottom_row, theme};

    #[test]
    fn the_page_bar_never_goes_under_the_tools() {
        // Room for both: one row, the dock centred.
        assert_eq!(bottom_row(1440., Some(310.), Some(560.)), (440., false));
        // The dock slides left for the camera island and would reach the pages: they move up.
        let (x, up) = bottom_row(1024., Some(310.), Some(560.));
        assert_eq!((x, up), (1024. - 560. - theme::DOCK_CAMERA_CLEAR_W, true));
        // Never off the left edge, and one short page name still fits beside the dock.
        assert_eq!(bottom_row(720., Some(310.), Some(560.)).0, theme::SPACE_14);
        assert_eq!(bottom_row(1024., Some(100.), Some(560.)), (140., false));
        // Viewers have no dock: the pages stay at the bottom.
        assert_eq!(bottom_row(720., Some(310.), None), (theme::SPACE_14, false));
        assert!(!bottom_row(1024., None, Some(560.)).1);
    }
}
