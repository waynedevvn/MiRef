//! Generic renderer for trees produced by `ref-core`, styled strictly from `ref_core::theme`.
use super::*;
use gpui_kit::base::Selectable;
use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::component::popover::Popover;
use ref_core::theme::{self, Shadow, TextStyle};
use ref_core::ui::{
    AvatarItem, BadgeTone, BoardMark, BrandKind, ButtonKind, Choice, Node, Panel, SwatchStyle, TabStyle,
    TextStyle as UiTextStyle, ToastTone, Tone, Value, Widget,
};
use std::rc::Rc;

/// Per-field synchronization metadata kept alongside `Studio::ui_inputs`.
pub(crate) struct InputMeta {
    _sub: Subscription,
    pub(crate) panel: Panel,
    node_id: String,
    commit_on_blur: bool,
    last_core_value: String,
    last_placeholder: String,
    max_len: Rc<Cell<usize>>,
    dirty: Rc<Cell<bool>>,
    syncing: Rc<Cell<bool>>,
}

#[derive(Clone, Copy)]
struct RenderCtx {
    panel: Panel,
    anchor: Anchor,
    in_row: bool,
    /// Direct child of the Tool Options Bar / Selection Bar row (32 px controls).
    in_toolbar: bool,
    in_menu: bool,
    in_page: bool,
    in_card: bool,
    in_vertical_dock: bool,
    /// Thumbnail cards use the normal frame height even when pinned (recent and search grids).
    flat_thumbs: bool,
    container_width: f32,
    container_bounds: Option<Bounds<Pixels>>,
}

/// Convert `ref_core::theme::Shadow` layers into GPUI `BoxShadow` values for the active appearance.
pub(crate) fn shadows(layers: &[Shadow]) -> Vec<BoxShadow> {
    let light = is_light_theme();
    let accent = active_accent();
    layers
        .iter()
        .map(|s| {
            let s = theme::resolve_shadow_with(*s, light, &accent);
            BoxShadow {
                inset: s.inset,
                color: raw_col(s.color).into(),
                offset: point(px(s.x), px(s.y)),
                blur_radius: px(s.blur),
                spread_radius: px(s.spread),
            }
        })
        .collect()
}

/// Build `var(--spec-top)` followed by the given drop-shadow layers for the active appearance.
pub(crate) fn shadows_with_spec(layers: &[Shadow]) -> Vec<BoxShadow> {
    let light = is_light_theme();
    let accent = active_accent();
    let mut out = Vec::with_capacity(1 + layers.len());
    let spec = theme::resolve_shadow_with(theme::SPEC_TOP, light, &accent);
    out.push(BoxShadow {
        inset: spec.inset,
        color: raw_col(spec.color).into(),
        offset: point(px(spec.x), px(spec.y)),
        blur_radius: px(spec.blur),
        spread_radius: px(spec.spread),
    });
    out.extend(shadows(layers));
    out
}

pub(crate) fn focus_ring_shadow() -> Vec<BoxShadow> {
    shadows(&theme::SHADOW_FOCUS_RING)
}

static KIT_THEME_APPLIED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// Left edge (window px) of each main-menu title (`menu:top:*`), recorded while it paints.
    static MENUBAR_TITLE_X: std::cell::RefCell<std::collections::HashMap<String, f32>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// Last painted window rect `[x, y, w, h]` of context-menu surfaces and submenu trigger rows.
    static CTX_RECTS: std::cell::RefCell<std::collections::HashMap<String, [f32; 4]>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Where the main-menu title `menu:top:{category}` was last painted, if it has been.
pub(crate) fn menubar_title_x(category: &str) -> Option<f32> {
    MENUBAR_TITLE_X.with(|m| m.borrow().get(&format!("menu:top:{category}")).copied())
}

/// Last painted window rect `[x, y, w, h]` for a context-menu surface or trigger row.
pub(crate) fn ctx_rect(id: &str) -> Option<[f32; 4]> {
    CTX_RECTS.with(|m| m.borrow().get(id).copied())
}

/// Record a context-menu surface or trigger row rect, refreshing only when it moves by >0.5 px.
pub(crate) fn record_ctx_rect(id: String, rect: [f32; 4], window: &mut Window) {
    let changed = CTX_RECTS.with(|m| {
        let mut map = m.borrow_mut();
        match map.get(&id).copied() {
            Some(prev)
                if (prev[0] - rect[0]).abs() <= 0.5
                    && (prev[1] - rect[1]).abs() <= 0.5
                    && (prev[2] - rect[2]).abs() <= 0.5
                    && (prev[3] - rect[3]).abs() <= 0.5 =>
            {
                false
            }
            _ => {
                map.insert(id, rect);
                true
            }
        }
    });
    if changed {
        window.refresh();
    }
}

/// Configure `gpui-kit`'s global theme once at startup so kit defaults match Studio tokens.
pub fn configure_kit_theme(cx: &mut App) {
    KIT_THEME_APPLIED.store(true, std::sync::atomic::Ordering::Relaxed);
    gpui_kit::component::Theme::update(cx, |t| {
        t.font_family = theme::FONT_SANS.into();
        t.mono_font_family = theme::FONT_MONO.into();
        t.font_size = px(theme::TEXT_BASE);
        t.mono_font_size = px(theme::TEXT_XS);
        t.radius = px(theme::R_SM);
        t.radius_lg = px(theme::R_MD);
        t.colors.foreground = col(theme::INK).into();
        t.colors.muted_foreground = col(theme::SUBTLE).into();
        t.colors.popover = col(theme::ISLAND_SOLID).into();
        t.colors.popover_foreground = col(theme::INK).into();
        t.colors.input = col(theme::WELL_BG).into();
        t.colors.border = col(theme::LINE).into();
        t.colors.ring = col(theme::ACCENT).into();
        t.colors.selection = col(theme::ACCENT_SOFT).into();
        t.colors.caret = col(theme::ACCENT).into();
    });
}

/// Key context of a comment composer: a focus scope whose Tab must not leave it.
pub(crate) const COMPOSER_CONTEXT: &str = "CommentComposer";

/// Keep Tab and Shift-Tab inside the comment composers, once at startup.
///
/// GPUI resolves key bindings *before* element key listeners, so the window root's global `tab`
/// binding moved focus out of the composer (into the board title editor) before the composer's own
/// `on_key_down` could see the key — the same on every platform. A `NoAction` binding in the
/// composer's own key context outranks that binding and suppresses it, so Tab falls through to the
/// composer listener, which keeps focus on the composer's input.
pub fn init_keys(cx: &mut App) {
    cx.bind_keys(composer_tab_bindings());
}

/// The composer Tab bindings registered by [`init_keys`], kept separate so a test can resolve them.
fn composer_tab_bindings() -> [KeyBinding; 2] {
    [
        KeyBinding::new("tab", NoAction, Some(COMPOSER_CONTEXT)),
        KeyBinding::new("shift-tab", NoAction, Some(COMPOSER_CONTEXT)),
    ]
}

fn ensure_kit_theme(cx: &mut Context<Studio>) {
    if !KIT_THEME_APPLIED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        cx.defer(configure_kit_theme);
    }
}

pub(crate) fn tabular_nums() -> FontFeatures {
    static TNUM: std::sync::OnceLock<FontFeatures> = std::sync::OnceLock::new();
    TNUM.get_or_init(|| FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)]))).clone()
}

pub(crate) fn style_text(el: Div, ts: TextStyle) -> Div {
    el.font_family(if ts.mono { theme::FONT_MONO } else { theme::FONT_SANS })
        .text_size(px(ts.size))
        .font_weight(FontWeight(ts.weight as f32))
        .line_height(relative(ts.line_height))
}

pub(crate) fn style_tnum(el: Div, ts: TextStyle) -> Div {
    style_text(el, ts).font_features(tabular_nums())
}

pub(crate) fn style_input(input: Input, ts: TextStyle, color: u32) -> Input {
    input
        .appearance(false)
        .small()
        .py_0()
        .font_family(if ts.mono { theme::FONT_MONO } else { theme::FONT_SANS })
        .text_size(px(ts.size))
        .font_weight(FontWeight(ts.weight as f32))
        .line_height(relative(ts.line_height))
        .text_color(col(color))
}

#[derive(Clone)]
struct LayerDrag {
    id: String,
    label: String,
}

struct LayerDragGhost {
    label: String,
}

impl Render for LayerDragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        style_text(div(), theme::TYPE_CONTROL)
            .px(px(theme::SPACE_10))
            .py(px(theme::SPACE_5))
            .rounded(px(theme::R_SM))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::ACCENT_BORDER))
            .text_color(col(theme::ACCENT))
            .shadow(shadows(&theme::SHADOW_POPOVER))
            .child(self.label.clone())
    }
}

struct StudioTooltipView {
    text: SharedString,
    shortcut: Option<SharedString>,
}

impl Render for StudioTooltipView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        render_tooltip_box(&self.text, self.shortcut.as_deref())
    }
}

pub(crate) fn build_tooltip(text: impl Into<SharedString>, shortcut: Option<SharedString>, cx: &mut App) -> AnyView {
    let text = text.into();
    cx.new(move |_| StudioTooltipView { text, shortcut }).into()
}

fn render_tooltip_box(text: &str, shortcut: Option<&str>) -> Div {
    let mut box_el = div()
        .px(px(theme::SPACE_9))
        .py(px(theme::SPACE_5))
        .rounded(px(theme::R_SM))
        .bg(col(theme::ISLAND_SOLID))
        .border_1()
        .border_color(col(theme::LINE_STRONG))
        .shadow(shadows(&theme::SHADOW_POPOVER))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_6))
        .child(
            style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                .text_color(col(theme::INK_STRONG))
                .whitespace_nowrap()
                .child(text.to_owned()),
        );
    if let Some(sc) = shortcut
        && !sc.is_empty()
    {
        box_el = box_el.child(render_kbd_chip(sc, true));
    }
    box_el
}

/// Render one core panel tree using Studio-styled GPUI widgets.
pub fn render(
    studio: &mut Studio,
    node: &Node,
    panel: Panel,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    render_anchored(studio, node, panel, Anchor::TopLeft, window, cx)
}

/// Home fills the window (owner 16/12: no empty bands on the sides); this only stops cards from
/// spreading over a very wide display.
const HOME_MAX_W: f32 = 3200.0;
const SETTINGS_NAV_W: f32 = 170.0;
const SETTINGS_PANE_TOP: f32 = theme::SPACE_6;
const SETTINGS_ROW_H: f32 = 44.0;
const VERSIONS_ASIDE_W: f32 = 298.0;
const PINNED_THUMB_H: f32 = 174.0;
const SEARCH_HOME_W: f32 = 264.0;
const FILTER_SHORTCUTS_W: f32 = 220.0;

struct DialogSpec {
    width: f32,
    fixed_height: Option<f32>,
    min_height: Option<f32>,
    max_height: f32,
    top_offset: f32,
}

fn is_online_off_choices(node: &Node) -> bool {
    node.id == "devices:online-off"
        && (node.find("devices:online-off:keep-choice").is_some()
            || node.find("devices:online-off:delete-choice").is_some())
}

fn dialog_size(panel: Panel, node: &Node) -> (f32, Option<f32>, Option<f32>, f32) {
    match panel {
        Panel::About => (486.0, None, None, 760.0),
        Panel::Settings if node.id == "settings:library-confirm" => (480.0, None, None, 400.0),
        Panel::Overlay | Panel::Settings if matches!(node.id.as_str(), "transparent-to-mouse" | "settings:restore-confirm") => {
            (theme::DIALOG_CONFIRM_W, None, None, 400.0)
        }
        Panel::Settings => (760.0, Some(560.0), None, 560.0),
        Panel::Shortcuts | Panel::Versions => (940.0, Some(640.0), None, 640.0),
        Panel::Share if has_join_card(node) => (JOIN_CARD_W, None, None, 400.0),
        Panel::Share => (560.0, Some(660.0), None, 660.0),
        Panel::ExportImages | Panel::ExportScene => (theme::DIALOG_W, Some(420.0), None, 420.0),
        Panel::ManageImages => (theme::DIALOG_W, Some(620.0), None, 620.0),
        Panel::Lan => (620.0, None, None, 840.0),
        Panel::ImportMedia => (492.0, Some(600.0), None, 600.0),
        Panel::ImportProgress => (604.0, None, None, 720.0),
        Panel::Devices if node.id == "devices:online-off" => {
            if is_online_off_choices(node) {
                (theme::DIALOG_W, Some(440.0), None, 440.0)
            } else {
                (theme::DIALOG_CONFIRM_W, None, None, 440.0)
            }
        }
        Panel::Devices if node.id == "devices:add" => (460.0, Some(400.0), None, 400.0),
        Panel::Devices => (520.0, None, None, 640.0),
        Panel::Library => (808.0, Some(theme::LIBRARY_DIALOG_FIXED_H), None, 720.0),
        // Command palette: 560 wide; head + field + 10 rows of 32 px, longer lists scroll.
        Panel::Palette => (560.0, None, None, 520.0),
        _ => (theme::DIALOG_W, None, None, theme::DIALOG_MAX_H),
    }
}

/// Width of the card shown while a shared board opens or asks for a sign-in.
const JOIN_CARD_W: f32 = 380.0;
/// Its height without the account row: every state has the same lines.
const JOIN_CARD_H: f32 = 244.0;
const JOIN_ACCOUNT_H: f32 = 52.0;

fn is_join_card(id: &str) -> bool {
    matches!(id, "share:wait-card" | "share:signin-card")
}

fn has_join_card(node: &Node) -> bool {
    node.children.iter().any(|child| is_join_card(&child.id))
}

/// Lines of fixed height, so nothing moves when the state changes; the password field makes the card taller below.
fn render_join_card(
    studio: &mut Studio,
    node: &Node,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let mut card = div().w_full().px(px(28.0)).pt(px(30.0)).pb(px(26.0)).flex().flex_col().items_center();
    let has_field = node.find("share:password:input").is_some();
    for child in &node.children {
        let line = match (&child.widget, child.id.as_str()) {
            (Widget::Text { text, .. }, "share:waiting" | "share:identity") => style_text(div(), theme::TYPE_SECTION_HEAD)
                .mt(px(14.0)).h(px(24.0)).text_size(px(18.0)).line_height(px(24.0)).whitespace_nowrap()
                .text_color(col(theme::INK_STRONG)).child(text.clone()).into_any_element(),
            (Widget::Text { text, tone }, _) => style_text(div(), theme::TYPE_CONTROL_BODY)
                .mt(px(6.0)).h(px(20.0)).line_height(px(20.0)).whitespace_nowrap()
                .text_color(col(if *tone == Tone::Error { theme::DANGER } else { theme::MUTED })).child(text.clone()).into_any_element(),
            // In the space above the buttons, which stay where they are without it.
            (Widget::Progress { .. }, _) => div().w(px(168.0)).mt(px(9.0)).mb(px(-12.0))
                .child(render_node(studio, child, ctx, window, cx)).into_any_element(),
            (Widget::Field { .. }, _) => div().w_full().mt(px(14.0)).child(render_node(studio, child, ctx, window, cx)).into_any_element(),
            (Widget::Row { .. }, _) => div().w_full().mt(px(if has_field { 10.0 } else { 18.0 }))
                .child(render_node(studio, child, ctx, window, cx)).into_any_element(),
            _ => render_node(studio, child, ctx, window, cx),
        };
        card = card.child(line);
    }
    card.into_any_element()
}

/// A thin bar: filled to `percent`, or a piece that runs along it while the size is not known.
fn render_progress(id: &str, percent: Option<u32>) -> AnyElement {
    let piece = div().absolute().top_0().h_full().rounded_full().bg(col(theme::ACCENT));
    let piece = match percent {
        Some(done) => piece.left_0().w(relative(done.min(100) as f32 / 100.0)).into_any_element(),
        None if crate::platform::reduced_motion() => piece.left(relative(0.3)).w(relative(0.4)).into_any_element(),
        None => piece.w(relative(0.4)).with_animation(
            SharedString::from(format!("progress-{id}")),
            Animation::new(std::time::Duration::from_millis(1400)).repeat(),
            |piece, delta| piece.left(relative(1.4 * delta - 0.4)),
        ).into_any_element(),
    };
    div().relative().w_full().h(px(3.0)).rounded_full().overflow_hidden().bg(col(theme::LINE_STRONG)).child(piece).into_any_element()
}

/// The small board of the join card: three tiles and a badge.
fn render_board_mark(state: BoardMark) -> AnyElement {
    let tile = |index: usize, x: f32, y: f32, w: f32, h: f32, color: u32| {
        let base = div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h)).rounded(px(3.0));
        match state {
            BoardMark::Opening if !crate::platform::reduced_motion() => base.bg(col(color)).with_animation(
                SharedString::from(format!("board-mark-{index}")),
                Animation::new(std::time::Duration::from_millis(1600)).repeat(),
                move |tile, delta| {
                    let at = (delta - index as f32 * 0.125).rem_euclid(1.0);
                    let lit = if at < 0.4 { at / 0.4 } else { 1.0 - (at - 0.4) / 0.6 };
                    tile.opacity(0.25 + 0.75 * lit)
                },
            ).into_any_element(),
            BoardMark::Opening => base.bg(col(color)).into_any_element(),
            BoardMark::Ended => base.bg(col(theme::SUBTLE)).opacity(0.45).into_any_element(),
            _ => base.bg(col(color)).opacity(0.55).into_any_element(),
        }
    };
    let badge = match state {
        BoardMark::Opening => None,
        BoardMark::Locked => Some((theme::PEER_0, "lock.svg")),
        BoardMark::Waiting => Some((theme::WARN, "clock.svg")),
        BoardMark::Problem => Some((theme::WARN, "exclaim.svg")),
        BoardMark::Ended => Some((theme::MUTED, "minus.svg")),
    };
    div()
        .relative()
        .flex_shrink_0()
        .w(px(80.0))
        .h(px(64.0))
        .child(div().absolute().left(px(5.0)).top(px(3.0)).w(px(66.0)).h(px(50.0)).rounded(px(9.0))
            .bg(col(theme::WELL_BG)).border_1().border_color(col(theme::LINE_STRONG)))
        .child(tile(0, 13.0, 11.0, 22.0, 34.0, theme::PEER_2))
        .child(tile(1, 39.0, 11.0, 24.0, 15.0, theme::PEER_1))
        .child(tile(2, 39.0, 30.0, 24.0, 15.0, theme::PEER_4))
        .when_some(badge, |mark, (color, icon)| mark.child(
            div().absolute().left(px(54.5)).top(px(39.5)).size(px(25.0)).rounded_full().bg(col(theme::ISLAND_SOLID))
                .flex().items_center().justify_center()
                .child(div().size(px(20.0)).rounded_full().bg(col(color)).flex().items_center().justify_center()
                    .child(svg().path(icon).size(px(12.0)).text_color(col(theme::AVATAR_INK)))),
        ))
        .into_any_element()
}

fn dialog_spec(panel: Panel, node: &Node, top_offset: f32, window: &Window) -> DialogSpec {
    let vp = window.viewport_size();
    clamp_dialog_size(panel, node, top_offset, f32::from(vp.width), f32::from(vp.height))
}

fn clamp_dialog_size(panel: Panel, node: &Node, top_offset: f32, viewport_w: f32, viewport_h: f32) -> DialogSpec {
    let (w, fixed_h, min_h, max_h) = dialog_size(panel, node);
    let (max_w, max_h_vp) = if fixed_h.is_some() {
        ((viewport_w - 48.0).max(0.0), (viewport_h - 48.0_f32.max(top_offset)).max(0.0))
    } else {
        ((viewport_w - theme::SPACE_32).max(320.0), (viewport_h - top_offset - theme::SPACE_32).max(240.0))
    };
    DialogSpec {
        width: w.min(max_w),
        fixed_height: fixed_h.map(|h: f32| h.min(max_h_vp)),
        min_height: min_h.map(|h: f32| h.min(max_h_vp)),
        max_height: max_h.min(max_h_vp),
        top_offset,
    }
}

fn render_empty_home_page(
    studio: &mut Studio,
    node: &Node,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let viewport_w = f32::from(window.viewport_size().width);
    let stage_w = (viewport_w - theme::SPACE_40 * 2.).clamp(0., theme::PAGE_MAX_W);
    let ctx = RenderCtx {
        panel: Panel::Library,
        anchor: Anchor::TopLeft,
        in_row: false,
        in_toolbar: false,
        in_menu: false,
        in_page: true,
        in_card: false,
        in_vertical_dock: false,
        flat_thumbs: false,
        container_width: stage_w,
        container_bounds: None,
    };
    let top_node = node.children.iter().find(|c| c.id == "library:top");
    let page_bar_node = node.children.iter().find(|c| c.id == "library:page-bar");
    let footer_node = node.children.iter().find(|c| c.id == "library:footer");
    let stage_children: Vec<AnyElement> = node
        .children
        .iter()
        .filter(|c| !matches!(c.id.as_str(), "library:top" | "library:page-bar" | "library:footer"))
        .map(|c| render_node(studio, c, ctx, window, cx))
        .collect();
    let strip_offset = crate::shell::tab_strip::offset(studio);
    let page_bar = page_bar_node.map(|bar| {
        let el = render_node(studio, bar, RenderCtx { in_row: true, ..ctx }, window, cx);
        div()
            .w_full()
            .px(px(theme::SPACE_32))
            .pt(px(theme::SPACE_12))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .child(el)
    });
    let top_bar = top_node.map(|top| {
        let el = render_node(studio, top, ctx, window, cx);
        let caption_w = studio.core.win_caption_clear_w();
        let pr = if caption_w > 0.0 { theme::SPACE_16 + caption_w } else { theme::SPACE_32 };
        let bar = div()
            .id("empty-home-top")
            .relative()
            .w_full()
            .pl(px(theme::SPACE_32))
            .pr(px(pr))
            .pt(px(theme::SPACE_12))
            .flex_shrink_0();
        if studio.core.platform().is_windows() {
            bar.child(
                div()
                    .id("empty-home-drag")
                    .absolute()
                    .inset_0()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(el)
        } else {
            bar.on_mouse_down(MouseButton::Left, |e: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                if e.click_count == 1 && !crate::platform::window_locked(window) {
                    window.start_window_move();
                }
            })
            .child(el)
        }
    });
    let footer_bar = footer_node.map(|foot| {
        let row_ctx = RenderCtx { in_row: true, ..ctx };
        let first = foot.children.first().map(|c| render_node(studio, c, row_ctx, window, cx));
        let rest: Vec<AnyElement> = foot
            .children
            .iter()
            .skip(1)
            .map(|c| render_node(studio, c, row_ctx, window, cx))
            .collect();
        div()
            .w_full()
            .px(px(theme::SPACE_32))
            .pb(px(theme::SPACE_18))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_16))
            .children(first)
            .child(div().flex().items_center().gap(px(theme::SPACE_16)).children(rest))
    });
    div()
        .id(SharedString::from(format!("page-{}", node.id)))
        .absolute()
        .inset_0()
        .when(strip_offset > 0.0, |d| d.pt(px(strip_offset)))
        .bg(col(theme::GRAPHITE_VOID))
        .flex()
        .flex_col()
        .occlude()
        .child(ui_custom::render_dot_grid_backdrop())
        .children(top_bar)
        .children(page_bar)
        .child(
            div()
                .id("empty-home-stage")
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(theme::SPACE_40))
                .pt(px(theme::SPACE_16))
                .pb(px(theme::SPACE_24))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_24))
                .children(stage_children),
        )
        .children(footer_bar)
        .into_any_element()
}

/// Render a panel full-window (used for `Panel::Library` and `Panel::Gallery`).
pub fn render_page(
    studio: &mut Studio,
    node: &Node,
    panel: Panel,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    ensure_kit_theme(cx);
    if panel == Panel::Library && node.find("library:empty:preview").is_some() {
        return render_empty_home_page(studio, node, window, cx);
    }
    let is_home = panel == Panel::Library;
    let page_max_w = if is_home { HOME_MAX_W } else { theme::PAGE_MAX_W };
    let viewport_w = f32::from(window.viewport_size().width);
    let container_width = (viewport_w - theme::SPACE_32 * 2.).clamp(0., page_max_w);
    let ctx = RenderCtx {
        panel,
        anchor: Anchor::TopLeft,
        in_row: false,
        in_toolbar: false,
        in_menu: false,
        in_page: true,
        in_card: false,
        in_vertical_dock: false,
        flat_thumbs: false,
        container_width,
        container_bounds: None,
    };
    if is_home {
        let top_node = node.children.iter().find(|c| c.id == "library:top");
        let body_nodes: Vec<&Node> = node
            .children
            .iter()
            .filter(|c| c.id != "library:top" && c.id != "library:utility:divider")
            .collect();
        let top_bar = top_node.map(|top| {
            let el = render_node(studio, top, ctx, window, cx);
            // The caption buttons live in the tab strip when it is shown; only clear them without it.
            let caption_w = if crate::shell::tab_strip::visible(studio) { 0.0 } else { studio.core.win_caption_clear_w() };
            let pr = if caption_w > 0.0 { theme::SPACE_16 + caption_w } else { theme::SPACE_32 };
            let bar = div()
                .id("home-top")
                .relative()
                .w_full()
                .pl(px(theme::SPACE_32))
                .pr(px(pr))
                .pt(px(theme::SPACE_12))
                .flex_shrink_0();
            if studio.core.platform().is_windows() {
                bar.child(
                    div()
                        .id("home-top-drag")
                        .absolute()
                        .inset_0()
                        .window_control_area(WindowControlArea::Drag),
                )
                .child(el)
            } else {
                bar.on_mouse_down(MouseButton::Left, |e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if e.click_count == 1 && !crate::platform::window_locked(window) {
                        window.start_window_move();
                    }
                })
                .child(el)
            }
        });
        // Without the tab strip and the title bar the first line would sit under the window's own buttons: the title on
        // macOS (left), the search field and New board on Windows (right). Both sets are as tall as the strip.
        let window_buttons = studio.core.traffic_light_clear_w().max(studio.core.win_caption_clear_w());
        let strip_offset = match crate::shell::tab_strip::offset(studio) {
            0.0 if top_bar.is_none() && window_buttons > 0.0 => crate::shell::tab_strip::STRIP_H,
            offset => offset,
        };
        let body_els: Vec<AnyElement> = body_nodes
            .into_iter()
            .map(|c| render_node(studio, c, ctx, window, cx))
            .collect();
        return div()
            .id(SharedString::from(format!("page-{}", node.id)))
            .absolute()
            .inset_0()
            .when(strip_offset > 0.0, |d| d.pt(px(strip_offset)))
            .bg(col(theme::GRAPHITE_VOID))
            .flex()
            .flex_col()
            .occlude()
            .children(top_bar)
            .child(
                div()
                    .id(SharedString::from(format!("page-scroll-{}", node.id)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(theme::SPACE_32))
                    .pt(px(theme::SPACE_12))
                    .pb(px(theme::SPACE_24))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(HOME_MAX_W))
                            .mx_auto()
                            .flex()
                            .flex_col()
                            .gap(px(theme::SPACE_12))
                            .children(body_els),
                    ),
            )
            .into_any_element();
    }
    let mut inner = div()
        .w_full()
        .max_w(px(page_max_w))
        .mx_auto()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_24));
    match &node.widget {
        Widget::Dialog { title } => {
            if !title.is_empty() {
                inner = inner.child(
                    style_text(div(), theme::TYPE_DISPLAY)
                        .text_color(col(theme::INK_STRONG))
                        .child(title.clone()),
                );
            }
            inner = inner.children(render_children(studio, &node.children, ctx, window, cx));
        }
        Widget::Stack { gap } => {
            inner = inner.gap(px(*gap));
            let mut rest = node.children.as_slice();
            if let Some((first, tail)) = rest.split_first()
                && let Widget::Row { gap: row_gap } = first.widget
                && let Some((head, actions)) = first.children.split_first()
                && let Widget::Text { text, tone: Tone::Normal } = &head.widget
            {
                let header_ctx = RenderCtx { in_row: true, ..ctx };
                let bar = div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(row_gap))
                    .child(
                        style_text(div(), theme::TYPE_DISPLAY)
                            .text_color(col(theme::INK_STRONG))
                            .child(text.clone()),
                    )
                    .children(render_children(studio, actions, header_ctx, window, cx));
                inner = inner.child(bar);
                rest = tail;
            }
            inner = inner.children(render_children(studio, rest, ctx, window, cx));
        }
        _ => {
            inner = inner.child(render_node(studio, node, ctx, window, cx));
        }
    }
    div()
        .id(SharedString::from(format!("page-{}", node.id)))
        .absolute()
        .inset_0()
        .bg(col(theme::GRAPHITE_VOID))
        .flex()
        .flex_col()
        .occlude()
        .child(
            div()
                .id("page-titlebar")
                .h(px(theme::TITLEBAR_H))
                .w_full()
                .flex_shrink_0()
                .on_mouse_down(MouseButton::Left, |e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if e.click_count == 1 && !crate::platform::window_locked(window) {
                        window.start_window_move();
                    }
                }),
        )
        .child(
            div()
                .id(SharedString::from(format!("page-scroll-{}", node.id)))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(theme::SPACE_32))
                .pt(px(theme::SPACE_8))
                .pb(px(theme::SPACE_40))
                .child(inner),
        )
        .into_any_element()
}

/// Render a panel as a modal dialog even if its root node is not a `Widget::Dialog`.
pub fn render_modal(
    studio: &mut Studio,
    node: &Node,
    panel: Panel,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    ensure_kit_theme(cx);
    if matches!(node.widget, Widget::Dialog { .. }) {
        return render(studio, node, panel, window, cx);
    }
    let spec = dialog_spec(panel, node, crate::shell::tab_strip::offset(studio), window);
    let bounds_state = window.use_keyed_state(
        SharedString::from(format!("dialog-body-bounds-{}", node.id)),
        cx,
        |_, _| None::<Bounds<Pixels>>,
    );
    let ctx = RenderCtx {
        panel,
        anchor: Anchor::TopLeft,
        in_row: false,
        in_toolbar: false,
        in_menu: false,
        in_page: false,
        in_card: false,
        in_vertical_dock: false,
        flat_thumbs: false,
        container_width: (spec.width - theme::SPACE_20 * 2.).max(200.0),
        container_bounds: *bounds_state.read(cx),
    };
    let content = vec![render_node(studio, node, ctx, window, cx)];
    render_dialog_frame(
        &node.id,
        "",
        None,
        None,
        None,
        DialogBody::Scroll {
            pad_x: theme::SPACE_20,
            pad_top: theme::SPACE_16,
            pad_bot: theme::SPACE_16,
            gap: theme::SPACE_16,
            children: content,
            bounds_state: Some(bounds_state),
        },
        None,
        None,
        spec,
        panel,
        window,
        cx,
    )
}

/// Render one core panel tree with a preferred anchor for popovers.
pub fn render_anchored(
    studio: &mut Studio,
    node: &Node,
    panel: Panel,
    anchor: Anchor,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    ensure_kit_theme(cx);
    let ctx = RenderCtx {
        panel,
        anchor,
        in_row: false,
        in_toolbar: false,
        in_menu: false,
        in_page: false,
        in_card: false,
        in_vertical_dock: false,
        flat_thumbs: false,
        container_width: f32::from(window.viewport_size().width),
        container_bounds: None,
    };
    render_node(studio, node, ctx, window, cx)
}

fn render_node(
    studio: &mut Studio,
    node: &Node,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    match &node.widget {
        Widget::Stack { gap } => render_stack(studio, node, *gap, ctx, window, cx),
        Widget::Row { gap } => render_row(studio, node, *gap, ctx, window, cx),
        Widget::Grid { min_width, max_rows } => {
            render_grid(studio, node, *min_width, *max_rows, ctx, window, cx)
        }
        Widget::Group { title } => render_group(studio, node, title, ctx, window, cx),
        Widget::Dialog { title } => render_dialog(studio, node, title, ctx, window, cx),
        Widget::Text { text, tone } if node.id == "shortcuts:subtitle" => {
            let notes = global_hotkey_notes(cx);
            div().flex().flex_col().child(render_text(&node.id, text, *tone, None, ctx)).child(notes).into_any_element()
        }
        Widget::Text { text, tone } => render_text(&node.id, text, *tone, None, ctx),
        Widget::TextStyled { text, tone, style } => render_text(&node.id, text, *tone, Some(*style), ctx),
        Widget::Button { label, icon, shortcut, selected, disabled, danger, swatch } => {
            if node.id.starts_with("sel:table-style:preset:")
                || node.id.starts_with("sel:table-style:custom:")
            {
                render_table_style_swatch(studio, &node.id, label, *selected, *disabled, ctx, cx)
            } else {
                render_button(
                    &node.id,
                    label,
                    icon.as_deref(),
                    swatch.as_deref(),
                    shortcut.as_deref(),
                    *selected,
                    *disabled,
                    *danger,
                    &node.highlight,
                    node.checked,
                    ctx,
                    cx,
                )
            }
        }
        Widget::ActionButton { label, icon, shortcut, kind, disabled } => render_action_button(
            &node.id,
            label,
            icon.as_deref(),
            shortcut.as_deref(),
            *kind,
            *disabled,
            ctx.panel,
            ctx.in_toolbar,
            cx,
        ),
        Widget::IconButton { icon, tooltip, selected, disabled } => {
            render_icon_button(&node.id, icon, tooltip, *selected, *disabled, ctx, cx)
        }
        Widget::DragHandle { tooltip } => render_drag_handle(&node.id, tooltip, studio.shell_ui.dragging_bar.is_some(), ctx, cx),
        Widget::StrokeRow { label, text, value, width, length, paths, dots, height, color, selected, disabled } => {
            render_stroke_row(
                &node.id, label, text, value, *width, *length, paths, dots, *height, color, *selected, *disabled,
                ctx, cx,
            )
        }
        Widget::StrokeButton { label, text, width, length, paths, dots, height, color, arrow, selected, disabled } => {
            render_stroke_button(
                &node.id, label, text, *width, *length, paths, dots, *height, color, arrow, *selected, *disabled,
                ctx, cx,
            )
        }
        Widget::SwatchButton { label, swatch, style, selected, disabled } => {
            render_swatch_button(&node.id, label, swatch, *style, *selected, *disabled, ctx, cx)
        }
        Widget::Toggle { label, value, disabled } => {
            render_toggle(&node.id, label, *value, *disabled, ctx.panel, cx)
        }
        Widget::Field { label, value, placeholder, max_len, error, disabled } => render_field(
            studio,
            &node.id,
            label,
            value,
            placeholder,
            *max_len,
            error,
            *disabled,
            ctx,
            window,
            cx,
        ),
        Widget::TableCell { value, max_len, disabled, role, status, .. } => {
            render_table_cell(studio, &node.id, value, *max_len, *disabled, *role, *status, ctx, window, cx)
        }
        Widget::Stepper { label, value, can_decrease, can_increase, options } => {
            render_stepper(&node.id, label, value, *can_decrease, *can_increase, options, ctx.panel, ctx.in_toolbar, cx)
        }
        Widget::Segmented { label, options, value, show_label } => {
            render_segmented(&node.id, label, options, value, *show_label, ctx, window, cx)
        }
        Widget::Select { label, options, value }
            if ctx.in_toolbar && matches!(node.id.as_str(), "sel:font-size" | "sel:font-family") =>
        {
            render_combo(studio, &node.id, label, options, value, ctx, window, cx)
        }
        Widget::Select { label, options, value } => {
            render_select(studio, &node.id, label, options, value, ctx, window, cx)
        }
        Widget::Colors { label, swatches, value, compact, clearable, hex_input, spectrum, error } => {
            if *compact {
                return div()
                    .w_full()
                    .min_h(px(if node.id.starts_with("settings:role:") { SETTINGS_ROW_H } else { theme::CTL_H }))
                    .when(node.id.starts_with("settings:role:"), |row| {
                        row.border_b_1().border_color(col(theme::LINE_SOFT))
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::SPACE_8))
                    .child(render_pref_copy(label, None))
                    .child(render_color_well_popover(node, ctx, cx))
                    .into_any_element();
            }
            if ctx.panel == Panel::Settings && node.id == "setting:accentColor" && !ctx.in_row {
                return render_accent_color_row(node, label, swatches, value, error, ctx, cx);
            }
            if ctx.panel == Panel::Settings && !label.is_empty() && !ctx.in_row {
                let well = render_color_well_popover(node, ctx, cx);
                return div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_4))
                    .child(
                        div()
                            .w_full()
                            .min_h(px(theme::CTL_H))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(theme::SPACE_16))
                            .child(render_pref_copy(label, None))
                            .child(well),
                    )
                    .when(!error.is_empty(), |d| {
                        d.child(
                            style_text(div(), theme::TYPE_CAPTION)
                                .text_color(col(theme::DANGER))
                                .child(error.clone()),
                        )
                    })
                    .into_any_element();
            }
            render_colors(
                studio,
                &node.id,
                label,
                swatches,
                value,
                *clearable,
                *hex_input,
                *spectrum,
                error,
                ctx,
                window,
                cx,
            )
        }
        Widget::Popover { trigger, open, width } => render_popover(studio, node, trigger, *open, *width, ctx, cx),
        Widget::Spacer => div().flex_1().min_w_0().into_any_element(),
        Widget::Menu => {
            let child_ctx = RenderCtx { in_row: false, in_menu: true, in_vertical_dock: false, ..ctx };
            let mut children = render_children(studio, &node.children, child_ctx, window, cx);
            if ctx.panel == Panel::ContextMenu
                && node.id == "ctx:item"
                && studio.tabs_enabled()
                && studio.core.board_visible()
                && !studio.core.selection().is_empty()
            {
                let targets = crate::item_drag::copy_targets_for(
                    studio.tab,
                    studio.core.board_id(),
                    cx,
                );
                if !targets.is_empty() {
                    let source_tab = studio.tab;
                    children.push(render_divider("ctx:copy-to-board:div", child_ctx));
                    let mut target_rows = Vec::with_capacity(targets.len());
                    for (target_tab, title) in targets {
                        let label = ref_core::i18n::trf("Copy to {board}", &[("board", &title)]);
                        target_rows.push(
                            div()
                                .id(("ctx-copy-to-board", target_tab.get()))
                                .h(px(theme::CTL_SM))
                                .w_full()
                                .px(px(theme::SPACE_8))
                                .rounded(px(theme::R_XS))
                                .flex()
                                .items_center()
                                .gap(px(theme::SPACE_8))
                                .cursor_pointer()
                                .hover(|d| d.bg(col(theme::ISLAND_RAISED)))
                                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.dispatch_event(Event::Run(Action::ClosePopover), window, cx);
                                    cx.defer(move |cx| {
                                        crate::item_drag::copy_selection_to_tab(source_tab, target_tab, cx);
                                    });
                                }))
                                .child(
                                    svg()
                                        .path("copy.svg")
                                        .size(px(theme::ICO_SM))
                                        .flex_shrink_0()
                                        .text_color(col(theme::MUTED)),
                                )
                                .child(
                                    style_text(div(), theme::TYPE_CONTROL)
                                        .min_w_0()
                                        .flex_1()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(col(theme::INK))
                                        .child(label),
                                )
                                .into_any_element(),
                        );
                    }
                    children.push(
                        div()
                            .id("ctx-copy-targets-scroll")
                            .w_full()
                            .max_h(px(crate::item_drag::copy_targets_list_max_h()))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(theme::SPACE_1))
                            .children(target_rows)
                            .into_any_element(),
                    );
                }
            }
            div().flex().flex_col().gap(px(theme::SPACE_1)).children(children).into_any_element()
        }
        Widget::Divider => render_divider(&node.id, ctx),
        Widget::Card { title, subtitle, selected } => {
            render_card(studio, node, title, subtitle, *selected, ctx, window, cx)
        }
        Widget::Island { solid, gap } => render_island(studio, node, *solid, *gap, ctx, window, cx),
        Widget::Dock { vertical } => render_dock(studio, node, *vertical, ctx, window, cx),
        Widget::Avatar { initials, peer_index, medium, online, image } => {
            let loaded = image.as_deref().and_then(|p| load_avatar_image(studio, p));
            render_avatar(initials, *peer_index, *medium, *online, None, loaded).into_any_element()
        }
        Widget::AvatarStack { members } => render_avatar_stack(studio, &node.id, members, ctx.panel, cx),
        Widget::Badge { label, tone, icon, dot } => {
            render_badge(&node.id, label, *tone, icon.as_deref(), *dot).into_any_element()
        }
        Widget::Slider { label, value, min, max, display, disabled } => {
            render_slider(studio, &node.id, label, *value, *min, *max, display, *disabled, ctx.panel, cx)
        }
        Widget::BoardMark { state } => render_board_mark(*state),
        Widget::Progress { percent } => render_progress(&node.id, *percent),
        Widget::Kbd { keys, boxed } => {
            if matches!(
                node.id.as_str(),
                "about:version"
                    | "player:current"
                    | "player:duration"
                    | "player:frames"
                    | "toasts:update-banner:ver"
            ) {
                style_tnum(div(), theme::TYPE_MONO)
                    .when(node.id == "player:current", |d| d.min_w(px(theme::PLAYER_TIME_W)).text_right())
                    .when(node.id == "player:duration", |d| d.min_w(px(theme::PLAYER_TIME_W)).text_left())
                    .when(node.id == "player:frames", |d| d.min_w(px(theme::PLAYER_FRAMES_W)).text_center())
                    .text_color(col(theme::MUTED))
                    .whitespace_nowrap()
                    .flex_shrink_0()
                    .child(keys.clone())
                    .into_any_element()
            } else {
                render_kbd_chip(keys, *boxed).into_any_element()
            }
        }
        Widget::ThumbnailCard { title, subtitle, badge, badge_live, preview_color, pinned, selected } => {
            render_thumbnail_card(
                studio,
                node,
                title,
                subtitle,
                badge.as_deref(),
                *badge_live,
                preview_color.as_deref(),
                *pinned,
                *selected,
                ctx,
                window,
                cx,
            )
        }
        Widget::Tabs { options, value, style } => {
            render_tabs(&node.id, options, value, *style, ctx.panel, window, cx)
        }
        Widget::Tooltip { text, shortcut } => {
            render_tooltip_box(text, shortcut.as_deref()).into_any_element()
        }
        Widget::Toast { title, body, tone, dismissible } => {
            render_toast(studio, node, title, body, *tone, *dismissible, ctx, window, cx)
        }
        Widget::Brand { kind } => render_brand(&node.id, *kind),
        Widget::Custom { kind, data } => match kind.as_str() {
            "version-graph" => ui_custom::render_version_graph(&node.id, data, ctx.panel, cx),
            "empty-home-preview" => ui_custom::render_empty_home_preview(),
            "type-scale" => render_type_scale_specimen(studio.core.platform()),
            "slide-dot" => render_slide_dot(&node.id, data, ctx.panel, cx),
            "minimap" => ui_custom::render_minimap(studio, data, cx),
            "adjust-histogram" => ui_custom::render_adjust_histogram(studio, &node.id, data, ctx.panel, window, cx),
            _ => Empty.into_any_element(),
        },
    }
}

fn render_slide_dot(id: &str, active: &str, panel: Panel, cx: &mut Context<Studio>) -> AnyElement {
    let is_active = active == "true";
    let event_id = id.to_owned();
    let pill = div()
        .w(px(if is_active { theme::SPACE_16 } else { theme::SPACE_6 }))
        .h(px(theme::SPACE_6))
        .rounded(px(theme::R_PILL))
        .bg(col(if is_active { theme::ACCENT } else { theme::LINE_STRONG }))
        .flex_shrink_0();
    div()
        .id(SharedString::from(format!("ui-custom-{id}")))
        .py(px(theme::SPACE_6))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(!is_active, |d| d.hover(|h| h.opacity(theme::OPACITY_PRESSED)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, window, cx| {
            this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
        }))
        .child(pill)
        .into_any_element()
}

fn wrap_well_rows(items: Vec<AnyElement>, px_pad: f32, py_pad: f32, row_py: f32) -> Div {
    let total = items.len();
    let wrapped = items.into_iter().enumerate().map(|(idx, child)| {
        let is_last = idx + 1 == total;
        div()
            .w_full()
            .py(px(row_py))
            .when(!is_last, |d| d.border_b_1().border_color(col(theme::LINE_SOFT)))
            .child(child)
    });
    div()
        .w_full()
        .px(px(px_pad))
        .py(px(py_pad))
        .rounded(px(theme::R_MD))
        .bg(col(theme::WELL_BG))
        .border_1()
        .border_color(col(theme::LINE_SOFT))
        .flex()
        .flex_col()
        .children(wrapped)
}

fn render_accent_color_row(
    color_node: &Node,
    label: &str,
    swatches: &[Choice],
    value: &str,
    error: &str,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let light = is_light_theme();
    let is_custom = !swatches.iter().any(|c| value.eq_ignore_ascii_case(&c.value));
    let mut controls = div()
        .flex()
        .items_center()
        .gap(px(theme::ACCENT_SWATCH_GAP))
        .flex_shrink_0();
    for (index, choice) in swatches.iter().enumerate() {
        let chosen = value.eq_ignore_ascii_case(&choice.value);
        let pal = theme::accent_palette(&choice.value);
        let fill = if light { pal.light.base } else { pal.dark.base };
        let event_id = color_node.id.clone();
        let choice_value = choice.value.clone();
        let tip = choice.label.clone();
        controls = controls.child(
            div()
                .id(SharedString::from(format!("ui-accent-preset-{index}")))
                .size(px(theme::ACCENT_SWATCH_SIZE))
                .p(px(theme::ACCENT_SWATCH_PAD))
                .rounded(px(theme::R_SM))
                .bg(col(theme::WELL_BG))
                .cursor_pointer()
                .flex_shrink_0()
                .border_1()
                .when(chosen, |d| d.border_color(col(theme::ACCENT)).shadow(focus_ring_shadow()))
                .when(!chosen, |d| {
                    d.border_color(col(theme::LINE))
                        .hover(|h| h.border_color(col(theme::LINE_STRONG)))
                })
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dispatch_event(
                        Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                        window,
                        cx,
                    );
                }))
                .child(div().size_full().rounded(px(theme::R_CHIP)).bg(raw_col(fill))),
        );
    }
    let custom_pal = active_accent();
    let custom_fill = if light { custom_pal.light.base } else { custom_pal.dark.base };
    let custom_chip = if is_custom {
        div()
            .size(px(theme::SPACE_18))
            .rounded(px(theme::R_CHIP))
            .bg(raw_col(custom_fill))
            .border_1()
            .border_color(col(theme::SWATCH_BORDER))
            .flex_shrink_0()
            .into_any_element()
    } else {
        div()
            .size(px(theme::SPACE_18))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(
                svg()
                    .path("tool-swatch.svg")
                    .size(px(theme::ICO_SM))
                    .text_color(col(theme::MUTED)),
            )
            .into_any_element()
    };
    let custom_content = div()
        .h_full()
        .pl(px(theme::SPACE_6))
        .pr(px(theme::SPACE_10))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_6))
        .child(custom_chip)
        .child(
            style_text(div(), theme::TYPE_CONTROL)
                .text_color(col(if is_custom { theme::INK_STRONG } else { theme::INK }))
                .whitespace_nowrap()
                .child(ref_core::i18n::tr(ref_core::panels::settings::ACCENT_CUSTOM_LABEL)),
        )
        .into_any_element();
    let custom_trigger = PopTrigger {
        id: SharedString::from(format!("ui-pop-trig-{}:custom", color_node.id)).into(),
        selected: is_custom,
        open: false,
        disabled: false,
        danger: false,
        square: false,
        color_well: true,
        avatar: false,
        in_toolbar: false,
        raised: false,
        height: theme::CTL_H,
        hover_bg: theme::ISLAND_HOVER,
        tooltip: Some(ref_core::i18n::tr(ref_core::panels::settings::ACCENT_CUSTOM_LABEL).into()),
        child: custom_content,
        measure: None,
    };
    let custom_popover = build_color_popover(color_node, custom_trigger, ctx, cx);
    controls = controls.child(custom_popover);
    let controls_w = swatches.len() as f32 * (theme::ACCENT_SWATCH_SIZE + theme::ACCENT_SWATCH_GAP) + 96.0;
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_4))
        .child(render_settings_row(label, None, controls.into_any_element(), controls_w, ctx.container_width, false))
        .when(!error.is_empty(), |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION)
                    .text_color(col(theme::DANGER))
                    .child(error.to_owned()),
            )
        })
        .into_any_element()
}

fn render_color_well_popover(
    color_node: &Node,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let Widget::Colors { label, value, compact, spectrum, .. } = &color_node.widget else {
        return Empty.into_any_element();
    };
    let is_clear = value.trim().is_empty() || value.eq_ignore_ascii_case("transparent");
    let (trigger_label, trigger_swatch) = if is_clear {
        if color_node.id == "setting:canvasBackground" {
            let void = spectrum
                .map(|s| theme::format_hex_rgb(s.current_rgba))
                .unwrap_or_else(|| theme::format_hex_rgb(theme::resolve_color(theme::VOID_DARK, is_light_theme())));
            (void.clone(), void)
        } else {
            (ref_core::i18n::tr(ref_core::panels::selection::NO_FILL).into_owned(), "transparent".to_owned())
        }
    } else {
        (ref_core::color::display_hex(value), value.clone())
    };
    let synth_trigger = Node::leaf(
        format!("{}:well", color_node.id),
        Widget::Button {
            label: trigger_label,
            icon: None,
            shortcut: None,
            selected: false,
            disabled: false,
            danger: false,
            swatch: Some(trigger_swatch),
        },
    );
    let (mut pop_trigger, _) = build_popover_trigger(None, &synth_trigger, false, false, theme::ISLAND_HOVER);
    if *compact {
        pop_trigger.color_well = false;
        pop_trigger.tooltip = Some(label.clone().into());
        pop_trigger.child = div()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_6))
            .child(
                div()
                    .size(px(theme::SPACE_18))
                    .rounded(px(theme::R_CHIP))
                    .bg(raw_col(frame::color(value)))
                    .border_1()
                    .border_color(col(theme::SWATCH_BORDER)),
            )
            .child(
                style_text(div(), theme::TYPE_CAPTION)
                    .text_color(col(theme::MUTED))
                    .child(ref_core::color::display_hex(value)),
            )
            .into_any_element();
    }
    if color_node.id == "properties:text:highlight" { pop_trigger.height = theme::HIGHLIGHT_CONTROL_H; }
    build_color_popover(color_node, pop_trigger, ctx, cx)
}

fn track_local_popover(
    studio: &gpui_kit::WeakEntity<Studio>,
    key: &str,
    panel: Panel,
    open: bool,
    cx: &mut gpui_kit::App,
) {
    let _ = studio.update(cx, |this, cx| {
        if open {
            this.shell_ui.open_local_popovers.insert(key.to_owned(), panel);
        } else {
            this.shell_ui.open_local_popovers.remove(key);
        }
        cx.notify();
    });
}

fn build_color_popover(
    color_node: &Node,
    pop_trigger: PopTrigger,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let Widget::Colors { label, .. } = &color_node.widget else {
        return Empty.into_any_element();
    };
    let studio = cx.entity().downgrade();
    let studio_open = studio.clone();
    let panel = ctx.panel;
    let node_id = color_node.id.clone();
    let fallback = color_node.clone();
    let heading = label.clone();
    let pop_key = format!("ui-color-well-{}", color_node.id);
    let pop_key_track = pop_key.clone();
    Popover::new(SharedString::from(pop_key))
        .p_0()
        .anchor(Anchor::TopRight)
        .offset(px(theme::SPACE_6))
        .bg(col(theme::MENU_BG))
        .border_1()
        .border_color(col(theme::LINE_STRONG))
        .rounded(px(theme::R_MD))
        .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
        .on_open_change(move |next_open, _, cx| {
            track_local_popover(&studio_open, &pop_key_track, panel, *next_open, cx);
        })
        .trigger(pop_trigger)
        .content(move |pop_state, window, cx| {
            let pop_focus = pop_state.focus_handle(cx);
            let pop_entity = cx.entity().downgrade();
            let pop_ctx = RenderCtx {
                panel,
                anchor: Anchor::TopRight,
                in_row: false,
                in_toolbar: false,
                in_menu: false,
                in_page: false,
                in_card: false,
                in_vertical_dock: false,
                flat_thumbs: false,
                container_width: theme::TEXT_COLOR_W,
                container_bounds: None,
            };
            let title_text = heading.clone();
            let close_id = SharedString::from(format!("ui-color-well-close-{node_id}"));
            let rendered = studio.update(cx, |this, cx| {
                this.shell_ui.popover_focus = Some(pop_focus);
                let live = this
                    .core
                    .panel(panel)
                    .and_then(|root| root.find(&node_id).cloned())
                    .unwrap_or_else(|| fallback.clone());
                let content = if let Widget::Colors {
                    swatches,
                    value,
                    clearable,
                    hex_input,
                    spectrum,
                    error,
                    ..
                } = &live.widget
                {
                    render_colors(
                        this,
                        &live.id,
                        "",
                        swatches,
                        value,
                        *clearable,
                        *hex_input,
                        *spectrum,
                        error,
                        pop_ctx,
                        window,
                        cx,
                    )
                } else {
                    Empty.into_any_element()
                };
                let head = (!title_text.is_empty()).then(|| {
                    let dismiss_target = pop_entity.clone();
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(theme::SPACE_6))
                        .child(
                            style_text(div(), theme::TYPE_CONTROL_STRONG)
                                .text_color(col(theme::INK_STRONG))
                                .child(title_text),
                        )
                        .child(
                            div()
                                .id(close_id)
                                .size(px(theme::SWATCH_SIZE))
                                .rounded(px(theme::R_XS))
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .cursor_pointer()
                                .hover(|d| d.bg(col(theme::ISLAND_HOVER)))
                                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| {
                                    let _ = dismiss_target.update(cx, |s, cx| s.dismiss(window, cx));
                                })
                                .child(
                                    svg()
                                        .path("close.svg")
                                        .size(px(theme::ICO_XS))
                                        .text_color(col(theme::MUTED)),
                                ),
                        )
                });
                style_text(div(), theme::TYPE_BODY)
                    .w(px(theme::TEXT_COLOR_W))
                    .p(px(theme::SPACE_12))
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_8))
                    .text_color(col(theme::INK))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .children(head)
                    .child(content)
                    .into_any_element()
            });
            rendered.unwrap_or_else(|_| div().into_any_element())
        })
        .into_any_element()
}

const SETTINGS_LABEL_MIN_W: f32 = 240.0;

fn render_pref_copy_inner(title: &str, desc: Option<&str>, min_w: Option<f32>, full_w: bool) -> Div {
    div()
        .when(full_w, |d| d.w_full().min_w_0())
        .when(!full_w, |d| match min_w {
            Some(w) => d.flex_1().min_w(px(w)),
            None => d.flex_1().min_w_0(),
        })
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_1))
        .child(
            style_text(div(), theme::TYPE_CONTROL)
                .text_color(col(theme::INK_STRONG))
                .child(title.to_owned()),
        )
        .when_some(desc.filter(|d| !d.is_empty()), |d, text| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION)
                    .text_color(col(theme::SUBTLE))
                    .child(text.to_owned()),
            )
        })
}

fn render_pref_copy(title: &str, desc: Option<&str>) -> Div {
    render_pref_copy_inner(title, desc, None, false)
}

fn render_settings_row(
    title: &str,
    desc: Option<&str>,
    control: AnyElement,
    control_w: f32,
    container_w: f32,
    force_stack: bool,
) -> AnyElement {
    let stack = force_stack || container_w < SETTINGS_LABEL_MIN_W + theme::SPACE_16 + control_w;
    if stack {
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(theme::SPACE_8))
            .child(render_pref_copy_inner(title, desc, None, true))
            .child(control)
            .into_any_element()
    } else {
        div()
            .w_full()
            .min_h(px(theme::SETTINGS_ROW_CONTENT_MIN_H))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_16))
            .child(render_pref_copy_inner(title, desc, Some(SETTINGS_LABEL_MIN_W), false))
            .child(div().flex_shrink_0().child(control))
            .into_any_element()
    }
}

const SHARE_PERSON_ROW_H: f32 = 48.0;

fn render_stack(
    studio: &mut Studio,
    node: &Node,
    gap: f32,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, ..ctx };
    if matches!(node.id.as_str(), "library:shared:empty" | "library:trash:none") {
        return div().w_full().py(px(theme::SPACE_40 * 3.)).flex().flex_col().items_center().gap(px(gap))
            .children(render_children(studio, &node.children, child_ctx, window, cx))
            .into_any_element();
    }
    if node.id == "devices:add:body" {
        return div().w_full().flex().flex_col().items_center().gap(px(gap))
            .children(render_children(studio, &node.children, child_ctx, window, cx))
            .into_any_element();
    }
    if node.id == "share:people" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        let last = children.len().saturating_sub(1);
        return div()
            .id("share-people-scroll")
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .overflow_y_scroll()
            .rounded(px(theme::R_MD))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(theme::LINE))
            .flex()
            .flex_col()
            .children(children.into_iter().enumerate().map(|(index, row)| {
                div()
                    .flex_shrink_0()
                    .child(row)
                    .when(index < last, |d| {
                        d.child(div().h(px(theme::BORDER_W)).bg(col(theme::LINE_SOFT)))
                    })
            }))
            .into_any_element();
    }
    if node.id == "share:advanced:body" || node.id == "share:advanced:danger" {
        let danger = node.id == "share:advanced:danger";
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .p(px(theme::SPACE_12))
            .rounded(px(theme::R_MD))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(if danger { theme::DANGER_BORDER } else { theme::LINE }))
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id.ends_with(":expiry-pop") {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .p(px(theme::SPACE_12))
            .rounded(px(theme::R_MD))
            .bg(col(theme::LISTBOX_BG))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .shadow(shadows(&theme::SHADOW_POPOVER))
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "share:confirm" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .id("share-confirm-card")
            .w_full()
            .max_w(px(460.0))
            .p(px(theme::SPACE_20))
            .rounded(px(theme::R_LG))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .shadow(shadows_with_spec(&theme::SHADOW_DIALOG))
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "share:link-band" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if is_join_card(&node.id) {
        return render_join_card(studio, node, child_ctx, window, cx);
    }
    if node.id == "about:hero" {
        // One left edge for the whole dialog: the wordmark leads, the version sits on the same line at the right.
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_12))
            .children(children)
            .into_any_element();
    }
    if node.id == "about:update" {
        // No card: the update section shares the dialog's left edge; hairlines separate the sections.
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_10))
            .children(children)
            .into_any_element();
    }
    if node.id == "about:update:body" {
        // Same two-line height as `about:update:copy` so Downloading never changes dialog height.
        let line_h = theme::TYPE_CAPTION.size * 1.45;
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        let mut iter = children.into_iter();
        let bar = iter.next();
        let copy = iter.next();
        return div()
            .w_full()
            .h(px(line_h * 2.0))
            .flex()
            .flex_col()
            .justify_between()
            .when_some(bar, |d, b| d.child(div().w_full().h(px(line_h)).flex().items_center().child(b)))
            .when_some(copy, |d, c| d.child(div().w_full().h(px(line_h)).flex().items_center().child(c)))
            .into_any_element();
    }
    if node.id == "about:licence" {
        // Left edge like every other section; the links carry no padding so they line up with the text.
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(theme::SPACE_6))
            .children(children)
            .into_any_element();
    }
    if node.id == "about:meta" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return wrap_well_rows(children, theme::SPACE_14, theme::SPACE_6, 7.0).into_any_element();
    }
    if node.id == "library:header" && ctx.in_page {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .max_w(px(620.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::SPACE_12))
            .children(children)
            .into_any_element();
    }
    if node.id == "settings:row:canvasBackground"
        && let Some(color_node) = node.children.first()
        && let Widget::Colors { label, error, .. } = &color_node.widget
    {
        let well = render_color_well_popover(color_node, child_ctx, cx);
        let btn = node
            .children
            .get(1)
            .map(|c| render_node(studio, c, RenderCtx { in_row: true, ..child_ctx }, window, cx));
        let controls = div().flex().items_center().gap(px(theme::SPACE_8)).child(well).children(btn).into_any_element();
        let row = render_settings_row(label, None, controls, 190.0, ctx.container_width, false);
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(row)
            .when(!error.is_empty(), |d| {
                d.child(
                    style_text(div(), theme::TYPE_CAPTION)
                        .text_color(col(theme::DANGER))
                        .child(error.clone()),
                )
            })
            .into_any_element();
    }
    if node.id == "settings:row:textureBudget"
        && let Some(select_node) = node.children.first()
        && let Widget::Select { label, options, value } = &select_node.widget
    {
        let desc = node.children.get(1).and_then(|c| match &c.widget {
            Widget::Text { text, .. } => Some(text.as_str()),
            _ => None,
        });
        let row_ctx = RenderCtx { in_row: true, ..child_ctx };
        let sel = render_select(studio, &select_node.id, "", options, value, row_ctx, window, cx);
        return render_settings_row(label, desc, sel, 216.0, ctx.container_width, false);
    }
    if node.id.starts_with("settings:row:")
        && let Some(select_node) = node.children.first()
        && let Widget::Select { label, options, value } = &select_node.widget
    {
        let desc = node.children.get(1).and_then(|c| match &c.widget {
            Widget::Text { text, .. } => Some(text.as_str()),
            _ => None,
        });
        let row_ctx = RenderCtx { in_row: true, ..child_ctx };
        let sel = render_select(studio, &select_node.id, "", options, value, row_ctx, window, cx);
        let max_chars = options.iter().map(|o| o.label.chars().count()).max().unwrap_or(8);
        let est_w = (max_chars as f32 * 7.5 + 48.0).max(160.0);
        let force_stack = select_node.id
            .strip_prefix("setting:")
            .is_some_and(ref_core::panels::settings::control_on_own_line);
        let row = render_settings_row(label, desc, sel, est_w, ctx.container_width, force_stack);
        if let Some(slider_node) = node.children.get(2) {
            let slider = render_node(studio, slider_node, child_ctx, window, cx);
            return div().w_full().flex().flex_col().gap(px(theme::SPACE_6)).child(row).child(slider).into_any_element();
        }
        return row;
    }
    if node.id == "settings:row:syncRelayUrl"
        && let Some(field_node) = node.children.first()
        && let Widget::Field { label, value, placeholder, max_len, error, disabled } = &field_node.widget
    {
        let desc = node.children.get(1).and_then(|c| match &c.widget {
            Widget::Text { text, .. } => Some(text.as_str()),
            _ => None,
        });
        let row_ctx = RenderCtx { in_row: true, ..child_ctx };
        let field_el = render_field(studio, &field_node.id, "", value, placeholder, *max_len, error, *disabled, row_ctx, window, cx);
        return render_settings_row(label, desc, field_el, 200.0, ctx.container_width, false);
    }
    if node.id == "settings:row:libraryFolder"
        && let Some(label_node) = node.children.first()
        && let Some(desc_node) = node.children.get(1)
        && let Some(action_node) = node.children.get(2)
    {
        let label = match &label_node.widget {
            Widget::Text { text, .. } => text.as_str(),
            _ => "",
        };
        let desc = match &desc_node.widget {
            Widget::Text { text, .. } => Some(text.as_str()),
            _ => None,
        };
        let row_ctx = RenderCtx { in_row: true, ..child_ctx };
        let action = render_node(studio, action_node, row_ctx, window, cx);
        return render_settings_row(
            label,
            desc,
            action,
            240.0,
            ctx.container_width,
            ref_core::panels::settings::control_on_own_line("libraryFolder"),
        );
    }
    if (node.id == "settings:row:releaseCache" || node.id == "settings:row:cleanMedia")
        && let Some(label_node) = node.children.first()
        && let Some(desc_node) = node.children.get(1)
        && let Some(action_node) = node.children.get(2)
    {
        let label = match &label_node.widget {
            Widget::Text { text, .. } => text.as_str(),
            _ => "",
        };
        let desc = match &desc_node.widget {
            Widget::Text { text, .. } => Some(text.as_str()),
            _ => None,
        };
        let row_ctx = RenderCtx { in_row: true, ..child_ctx };
        let action = render_node(studio, action_node, row_ctx, window, cx);
        return render_settings_row(label, desc, action, 190.0, ctx.container_width, false);
    }
    if node.id == "settings:row:account" {
        if node.children.len() == 2
            && let Some(identity_node) = node.children.first()
            && let Some(action_node) = node.children.get(1)
        {
            let row_ctx = RenderCtx { in_row: true, ..child_ctx };
            let identity = render_node(studio, identity_node, row_ctx, window, cx);
            let action = render_node(studio, action_node, row_ctx, window, cx);
            let stack = ctx.container_width < SETTINGS_LABEL_MIN_W + theme::SPACE_16 + 110.0;
            if stack {
                return div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(theme::SPACE_8))
                    .child(identity)
                    .child(action)
                    .into_any_element();
            }
            return div()
                .w_full()
                .min_h(px(theme::SETTINGS_ROW_CONTENT_MIN_H))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_16))
                .child(div().flex_1().min_w(px(SETTINGS_LABEL_MIN_W)).child(identity))
                .child(div().flex_shrink_0().child(action))
                .into_any_element();
        }
        if let Some(label_node) = node.children.first()
            && let Some(desc_node) = node.children.get(1)
            && let Some(action_node) = node.children.get(2)
        {
            let label = match &label_node.widget {
                Widget::Text { text, .. } => text.as_str(),
                _ => "",
            };
            let desc = match &desc_node.widget {
                Widget::Text { text, .. } => Some(text.as_str()),
                _ => None,
            };
            let row_ctx = RenderCtx { in_row: true, ..child_ctx };
            let action = render_node(studio, action_node, row_ctx, window, cx);
            return render_settings_row(label, desc, action, 170.0, ctx.container_width, false);
        }
    }
    if (node.id.starts_with("settings:row:") || node.id == "lan:toggle")
        && let Some(first) = node.children.first()
        && let Widget::Toggle { label, value, disabled } = &first.widget
    {
        let desc = node.children.get(1).and_then(|c| match &c.widget {
            Widget::Text { text, .. } => Some(text.as_str()),
            _ => None,
        });
        return render_toggle_row(&first.id, label, desc, *value, *disabled, ctx.panel, cx);
    }
    if node.id == "versions:aside:dl" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .px(px(theme::SPACE_12))
            .py(px(theme::SPACE_10))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_6))
            .children(children)
            .into_any_element();
    }
    if node.id.starts_with("versions:diff:") && node.children.len() == 2 {
        let (num_text, num_color) = match &node.children[0].widget {
            Widget::Badge { label, tone, .. } => {
                let c = match tone {
                    BadgeTone::Live => theme::LIVE,
                    BadgeTone::Danger => theme::DANGER,
                    _ => theme::INK_STRONG,
                };
                (label.clone(), c)
            }
            _ => (String::new(), theme::INK_STRONG),
        };
        let lbl_text = match &node.children[1].widget {
            Widget::Text { text, .. } => text.clone(),
            _ => String::new(),
        };
        return div()
            .w_full()
            .px(px(theme::SPACE_10))
            .py(px(theme::SPACE_9))
            .rounded(px(theme::R_SM))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::LINE))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                style_tnum(div(), theme::TYPE_MD)
                    .font_weight(FontWeight::BOLD)
                    .line_height(relative(1.2))
                    .whitespace_nowrap()
                    .text_color(col(num_color))
                    .child(num_text),
            )
            .child(
                style_text(div(), theme::TYPE_CHIP)
                    .font_weight(FontWeight::NORMAL)
                    .text_color(col(theme::SUBTLE))
                    .child(lbl_text),
            )
            .into_any_element();
    }
    if node.id == "import-media:formats" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .px(px(theme::SPACE_12))
            .py(px(theme::SPACE_10))
            .rounded(px(theme::R_SM))
            .bg(col(theme::KBD_BOX_BG))
            .border_1()
            .border_color(col(theme::LINE))
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "import-progress:warn-list" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .id("import-progress-warn-list")
            .w_full()
            .max_h(px(212.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if matches!(
        node.id.as_str(),
        "import-progress:progress"
            | "import-progress:warnings"
            | "import-media:url-band"
            | "import-media:kind-band"
    ) {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .px(px(theme::SPACE_14))
            .py(px(13.0))
            .rounded(px(theme::R_MD))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    // `.well-band`: each part of the LAN dialog sits in its own quiet box.
    if matches!(node.id.as_str(), "lan:session-band" | "lan:peers" | "lan:transfer" | "lan:join-band" | "lan:advanced") {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div().w_full().px(px(theme::BAND_PAD_X)).py(px(theme::SPACE_11)).rounded(px(theme::R_MD))
            .bg(col(theme::WELL_BG)).border_1().border_color(col(theme::LINE_SOFT))
            .flex().flex_col().gap(px(gap)).children(children).into_any_element();
    }
    if node.id.starts_with("import-progress:stat:") {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .px(px(theme::SPACE_11))
            .py(px(theme::SPACE_9))
            .rounded(px(theme::R_SM))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .children(children)
            .into_any_element();
    }
    if node.id == "toasts:alerts" {
        let mut stacked = Vec::new();
        let mut pinned = Vec::new();
        for child in &node.children {
            let el = render_node(studio, child, child_ctx, window, cx);
            if matches!(child.id.as_str(), "toasts:busy" | "toasts:startup-error") {
                pinned.push(el);
            } else {
                stacked.push(el);
            }
        }
        return div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(gap))
            .children(stacked)
            .when(!pinned.is_empty(), |d| d.child(div().absolute().children(pinned)))
            .into_any_element();
    }
    if node.id == "empty:stage" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w(px(440.0))
            .max_w(px((ctx.container_width - theme::SPACE_32).max(260.0)))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id.starts_with("comments:entry:open:") || node.id.starts_with("comments:entry:resolved:") {
        let resolved = node.id.starts_with("comments:entry:resolved:");
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .px(px(theme::SPACE_11))
            .py(px(theme::SPACE_10))
            .rounded(px(theme::R_SM))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(theme::LINE))
            .when(resolved, |d| d.opacity(0.62))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_6))
            .children(children)
            .into_any_element();
    }
    if node.id.starts_with("comments:replies:") {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .pl(px(theme::SPACE_10))
            .pt(px(theme::SPACE_6))
            .border_t_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "overlay" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id.starts_with("comments:item-group:") || node.id.starts_with("comments:reply:") {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "properties:metrics" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .px(px(theme::SPACE_10))
            .py(px(theme::SPACE_8))
            .rounded(px(theme::R_SM))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .children(children)
            .into_any_element();
    }
    if node.id == "properties" {
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    let children = render_children(studio, &node.children, child_ctx, window, cx);
    if node.id.starts_with("settings:content:") {
        return div()
            .w_full()
            .flex()
            .flex_col()
            .children(node.children.iter().zip(children).map(|(child, row)| {
                if child.id.starts_with("settings:page:") || child.id == "group:Colours" {
                    return row;
                }
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .flex_shrink_0()
                    .min_h(px(SETTINGS_ROW_H))
                    .py(px(theme::SPACE_6))
                    .border_b_1()
                    .border_color(col(theme::LINE_SOFT))
                    .child(row)
                    .into_any_element()
            }))
            .into_any_element();
    }
    div()
        .when(node.id == "share:people-section", |d| {
            // The dialog scrolls as a fallback when its other sections leave less room.
            if node.find("share:people").is_some_and(|list| list.children.len() >= 3) {
                let heading_h = theme::TYPE_CAPTION.size * theme::TYPE_CAPTION.line_height;
                d.min_h(px(heading_h + gap + 3.0 * (SHARE_PERSON_ROW_H + theme::BORDER_W) + 2.0 * theme::BORDER_W))
            } else {
                d.flex_shrink_0()
            }
        })
        .when(
            node.id == "versions:aside"
                || node.id == "toasts:stack"
                || node.id.starts_with("shortcuts:col:")
                || node.id.ends_with(":info"),
            |d| d.w_full().min_w_0(),
        )
        .when(node.id.ends_with(":info") || node.id.ends_with(":meta"), |d| {
            d.flex_1().min_w_0().overflow_hidden()
        })
        .flex()
        .flex_col()
        .gap(px(gap))
        .children(children)
        .into_any_element()
}

/// Cards of boards, all drawn alike wherever they are listed.
fn is_board_grid(id: &str) -> bool {
    matches!(id, "library:all:grid" | "library:recent:grid") || (id.starts_with("library:shared:") && id.ends_with(":grid"))
}

fn is_space_between_row(id: &str, panel: Panel) -> bool {
    if (id.starts_with("sel:color:") && id.ends_with(":head"))
        || id == "sel:highlight:head"
        || id == "sel:attach-link:head"
    {
        return true;
    }
    if matches!(
        id,
        "library:top"
            | "library:header"
            | "library:utility"
            | "about:update:head"
            | "versions:toolbar"
            | "import-progress:head"
            | "import-progress:warn-head"
            | "table:titlebar"
            | "properties:metrics:pixels"
            | "properties:metrics:scale"
            | "properties:crop:head"
            | "share:link-info"
            | "share:link-row"
            | "share:other-links"
            | "share:status-row"
            | "share:save-code"
            | "share:invite-row"
            | "library:trash:header"
            | "devices:delete:who"
    ) {
        return true;
    }
    if id.starts_with("comments:entry:head:") || id.starts_with("comments:reply:head:") {
        return true;
    }
    if id == "empty:foot" {
        return false;
    }
    if id.starts_with("about:meta:")
        || id.ends_with(":footer")
        || id.ends_with(":foot")
        || id.starts_with("share:member:")
        || id.starts_with("share:guest:")
        || id.starts_with("share:rlink:")
        || id.starts_with("share:domain:")
        || id.starts_with("share:request:")
        || id.starts_with("lan:peer:")
    {
        return !id.ends_with(":controls") && !id.ends_with(":actions");
    }
    if panel == Panel::Shortcuts
        && id.starts_with("shortcuts:")
        && !id.ends_with(":keys")
        && !id.ends_with(":hint")
        && !id.ends_with(":actions")
    {
        return true;
    }
    false
}

fn render_row(
    studio: &mut Studio,
    node: &Node,
    gap: f32,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    // One toolbar row: every direct control is 32 px tall, like the other bars.
    if node.id == "selection" {
        let child_ctx = RenderCtx { in_row: true, in_toolbar: true, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div().flex().items_center().gap(px(gap)).children(children).into_any_element();
    }
    // Device ids are long: they wrap onto more lines inside the dialog instead of running past it.
    if node.id == "lan:nodes" {
        let children = render_children(studio, &node.children, RenderCtx { in_row: true, ..ctx }, window, cx);
        return div().w_full().min_w_0().flex().flex_wrap().gap_x(px(gap)).gap_y(px(theme::SPACE_4))
            .children(children).into_any_element();
    }
    // `.session-bar` and `.peer-row`: solid rows inside the LAN bands.
    let peer_row = node.id.starts_with("lan:peer:") && node.id.matches(':').count() == 2;
    if node.id == "lan:session-bar" || peer_row {
        let children = render_children(studio, &node.children, RenderCtx { in_row: true, ..ctx }, window, cx);
        let row = div().w_full().min_w_0().flex().items_center().gap(px(gap)).rounded(px(theme::R_SM)).bg(col(theme::ISLAND_SOLID))
            .border_1().children(children);
        return if peer_row {
            row.px(px(theme::SPACE_9)).py(px(theme::PEER_ROW_PAD_Y)).border_color(col(theme::LINE_SOFT))
        } else {
            row.justify_between().px(px(theme::SPACE_10)).py(px(theme::SPACE_8)).border_color(col(theme::LINE))
        }.into_any_element();
    }
    if ctx.in_menu {
        let child_ctx = RenderCtx { in_row: true, in_menu: true, in_vertical_dock: false, ..ctx };
        if node.id == "dock:select:smart-lasso" {
            let mut children = render_children(studio, &node.children, child_ctx, window, cx).into_iter();
            return div().w_full().pr(px(theme::SPACE_4)).flex().items_center().gap(px(gap))
                .child(div().flex_1().min_w_0().children(children.next()))
                .children(children.map(|badge| div().flex_shrink_0().child(badge)))
                .into_any_element();
        }
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        let cols = (node.children.len() as u16).max(1);
        return div()
            .w_full()
            .px(px(theme::SPACE_4))
            .pt(px(theme::SPACE_3))
            .pb(px(theme::SPACE_5))
            .grid()
            .grid_cols(cols)
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "empty:fan" {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let c1 = node.children.first().map(|c| render_node(studio, c, child_ctx, window, cx));
        let c2 = node.children.get(1).map(|c| render_node(studio, c, child_ctx, window, cx));
        let c3 = node.children.get(2).map(|c| render_node(studio, c, child_ctx, window, cx));
        return div()
            .relative()
            .w(px(156.0))
            .h(px(92.0))
            .mb(px(theme::SPACE_6))
            .when_some(c1, |d, el| {
                d.child(div().absolute().left(px(theme::SPACE_14)).top(px(theme::SPACE_10)).child(el))
            })
            .when_some(c3, |d, el| d.child(div().absolute().left(px(80.0)).top(px(theme::SPACE_10)).child(el)))
            .when_some(c2, |d, el| d.child(div().absolute().left(px(47.0)).top(px(theme::SPACE_2)).child(el)))
            .into_any_element();
    }
    if node.id == "empty:actions" || node.id == "empty:foot" {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        let mt = if node.id == "empty:actions" { theme::SPACE_6 } else { theme::SPACE_4 };
        return div()
            .mt(px(mt))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "versions:diff" || node.id == "import-progress:stats" {
        let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        let cols = (node.children.len() as u16).clamp(1, 3);
        return div()
            .w_full()
            .grid()
            .grid_cols(cols)
            .gap(px(theme::SPACE_8))
            .children(children)
            .into_any_element();
    }
    if (node.id.starts_with("library:shared:row:") || node.id.starts_with("library:trash:row:")) && node.children.len() >= 2 && !node.id.ends_with(":actions") {
        return render_shared_row(studio, node, ctx, window, cx);
    }
    // Title (and the All / Shared switch beside it), count, actions.
    if node.id == "library:header" && matches!(node.children.len(), 3 | 4) {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let (actions, lead) = node.children.split_last().expect("header children");
        let tab_at = lead.iter().position(|c| c.id == "library:tab");
        let lead: Vec<AnyElement> = lead
            .iter()
            .enumerate()
            // The Shared list has its own section heads; a count of boards says nothing there.
            .filter(|(_, c)| {
                c.id != "library:count"
                    || !tab_at.is_some_and(|i| matches!(&node.children[i].widget, Widget::Segmented { value, .. } if value == "shared"))
            })
            .map(|(_, c)| render_node(studio, c, child_ctx, window, cx))
            .collect();
        let actions_el = render_node(studio, actions, child_ctx, window, cx);
        return div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_20))
            .child(div().flex().items_center().gap(px(theme::SPACE_12)).children(lead))
            .child(actions_el)
            .into_any_element();
    }
    if node.id == "library:brand" {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let clear_w = if crate::shell::tab_strip::visible(studio) {
            0.0
        } else {
            studio.core.traffic_light_clear_w()
        };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_10))
            .when(clear_w > 0.0, |d| {
                d.child(div().w(px(clear_w)).h(px(theme::CTL_H)).flex_shrink_0())
            })
            .children(children)
            .into_any_element();
    }
    if node.id == "library:user" {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .flex()
            .items_center()
            .gap(px(gap))
            .when(studio.core.platform().is_windows(), |d| d.occlude())
            .children(children)
            .into_any_element();
    }
    if node.id.starts_with("recent:") && node.id.ends_with(":chip") {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .h(px(theme::CTL_SM))
            .pl(px(theme::SPACE_10))
            .pr(px(theme::SPACE_4))
            .rounded(px(theme::R_PILL))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(theme::LINE))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_4))
            .flex_shrink_0()
            .children(children)
            .into_any_element();
    }
    if node.id == "library:utility" {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .pb(px(theme::SPACE_12))
            .border_b_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            // The Shared list has no templates: the account controls stay on the right.
            .when(node.children.len() == 1 && node.children[0].id == "library:user", |d| d.justify_end())
            .gap(px(theme::SPACE_16))
            .children(children)
            .into_any_element();
    }
    if node.id == "about:update:head" {
        let children = render_children(studio, &node.children, RenderCtx { in_row: true, ..ctx }, window, cx);
        return div()
            .w_full()
            .h(px(theme::AVATAR_SM))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "share:actions" {
        let children = render_children(studio, &node.children, RenderCtx { in_row: true, ..ctx }, window, cx);
        return div().w_full().h(px(theme::SPACE_40)).flex().items_center().justify_center().gap(px(gap)).children(children).into_any_element();
    }
    if node.id == "share:account" {
        let children = render_children(studio, &node.children, RenderCtx { in_row: true, ..ctx }, window, cx);
        return div()
            .w_full()
            .min_w_0()
            .h(px(JOIN_ACCOUNT_H))
            .px(px(theme::SPACE_20))
            .border_t_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .items_center()
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id.starts_with("layers:row:") || node.id.starts_with("layers:page:") {
        let is_layer_row = node.id.starts_with("layers:row:");
        let indented = node.id.starts_with("layers:row:indent:");
        let has_toggle = node.children.iter().any(|c| c.id.starts_with("layers:toggle:"));
        let is_renaming = node.children.iter().any(|c| c.id.starts_with("layers:rename:"));
        let is_hidden = node.children.iter().any(|c| {
            c.id.starts_with("layers:vis:") && matches!(c.widget, Widget::IconButton { selected: true, .. })
        });
        let row_selected = is_layer_row
            && node
                .children
                .iter()
                .any(|c| matches!(c.widget, Widget::Button { selected: true, .. }));
        let target_id = node
            .id
            .strip_prefix("layers:row:indent:")
            .or_else(|| node.id.strip_prefix("layers:row:"))
            .or_else(|| node.id.strip_prefix("layers:page:"))
            .unwrap_or("")
            .to_owned();
        let drag_label = node
            .children
            .iter()
            .find_map(|c| match &c.widget {
                Widget::Button { label, .. } => Some(label.clone()),
                Widget::Field { value, .. } => Some(value.clone()),
                _ => None,
            })
            .unwrap_or_else(|| target_id.clone());
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let src_id = target_id.clone();
        let dst_id = target_id;
        let row_children: Vec<AnyElement> = if is_layer_row && !is_renaming {
            let mut lead_nodes = Vec::new();
            let mut active_badges = Vec::new();
            let mut action_nodes = Vec::new();
            for c in &node.children {
                if c.id.starts_with("layers:vis:")
                    || c.id.starts_with("layers:rename-btn:")
                    || c.id.starts_with("layers:lock:")
                    || c.id.starts_with("layers:delete:")
                {
                    if (c.id.starts_with("layers:lock:") || c.id.starts_with("layers:vis:"))
                        && matches!(c.widget, Widget::IconButton { selected: true, .. })
                    {
                        active_badges.push(c.clone());
                    }
                    action_nodes.push(c.clone());
                } else {
                    lead_nodes.push(c.clone());
                }
            }
            let lead = render_children(studio, &lead_nodes, child_ctx, window, cx);
            let badges = render_children(studio, &active_badges, child_ctx, window, cx);
            let actions = render_children(studio, &action_nodes, child_ctx, window, cx);
            let mut out = vec![
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(gap))
                    .when(is_hidden, |d| d.opacity(theme::OPACITY_DISABLED))
                    .children(lead)
                    .into_any_element(),
            ];
            if !badges.is_empty() {
                out.push(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(gap))
                        .group_hover("layers-row", |h| h.opacity(0.0))
                        .children(badges)
                        .into_any_element(),
                );
            }
            let tray_bg = div()
                .flex()
                .items_center()
                .gap(px(gap))
                .pl(px(theme::SPACE_4))
                .pr(px(theme::SPACE_2))
                .rounded(px(theme::R_XS))
                .bg(col(if row_selected { theme::ACCENT_SOFT } else { theme::ISLAND_RAISED }))
                .children(actions);
            out.push(
                div()
                    .absolute()
                    .right(px(theme::SPACE_4))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .opacity(0.0)
                    .group_hover("layers-row", |h| h.opacity(1.0))
                    .child(
                        div()
                            .rounded(px(theme::R_XS))
                            .bg(col(theme::ISLAND_SOLID))
                            .child(tray_bg),
                    )
                    .into_any_element(),
            );
            out
        } else {
            render_children(studio, &node.children, child_ctx, window, cx)
        };
        return div()
            .id(SharedString::from(format!("ui-lrow-{}", node.id)))
            .group("layers-row")
            .relative()
            .w_full()
            .flex_shrink_0()
            .when(is_layer_row, |d| {
                d.h(px(theme::CTL_H))
                    .rounded(px(theme::R_XS))
                    .border_1()
                    .pr(px(theme::SPACE_6))
                    .pl(px(if indented {
                        theme::LAYERS_INDENT_PL
                    } else if has_toggle {
                        theme::SPACE_4
                    } else {
                        theme::SPACE_9
                    }))
                    .when(row_selected, |d| d.bg(col(theme::ACCENT_SOFT)).border_color(col(theme::ACCENT_BORDER)))
                    .when(!row_selected, |d| d.hover(|h| h.bg(col(theme::ISLAND_RAISED))))
            })
            .flex()
            .items_center()
            .gap(px(gap))
            .on_drag(LayerDrag { id: src_id, label: drag_label }, |drag, _, _, cx| {
                cx.new(|_| LayerDragGhost { label: drag.label.clone() })
            })
            .drag_over::<LayerDrag>(|d, _, _, _| d.border_t_2().border_color(col(theme::ACCENT)))
            .on_drop::<LayerDrag>(cx.listener(move |this, drag: &LayerDrag, window, cx| {
                this.dispatch_event(
                    Event::Ui(Panel::Layers, format!("layers:reorder:{}:{dst_id}", drag.id), Value::Click),
                    window,
                    cx,
                );
            }))
            .children(row_children)
            .into_any_element();
    }
    if node.id == "properties:geometry" || node.id == "properties:crop:grid" {
        let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .grid()
            .grid_cols(4)
            .gap(px(theme::SPACE_6))
            .children(children)
            .into_any_element();
    }
    if node.id == "properties:stroke-row" {
        let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, ..ctx };
        let stroke_el = node.children.first().map(|c| {
            let lbl = match &c.widget {
                Widget::Colors { label, .. } => label.clone(),
                _ => String::new(),
            };
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_4))
                .when(!lbl.is_empty(), |d| {
                    d.child(
                        style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                            .text_color(col(theme::MUTED))
                            .child(lbl),
                    )
                })
                .child(render_color_well_popover(c, child_ctx, cx))
        });
        let width_el = node.children.get(1).map(|c| {
            let lbl = match &c.widget {
                Widget::Field { label, .. } => label.clone(),
                _ => String::new(),
            };
            div()
                .w(px(78.0))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_4))
                .when(!lbl.is_empty(), |d| {
                    d.child(
                        style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                            .text_color(col(theme::MUTED))
                            .child(lbl),
                    )
                })
                .child(render_node(studio, c, child_ctx, window, cx))
        });
        return div()
            .w_full()
            .flex()
            .items_end()
            .gap(px(theme::SPACE_8))
            .children(stroke_el)
            .children(width_el)
            .into_any_element();
    }
    if node.id == "properties:media-play" || node.id == "properties:arrange-grid" {
        let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .grid()
            .grid_cols(2)
            .gap(px(gap))
            .children(children)
            .into_any_element();
    }
    if node.id == "properties:text:highlight-row"
        && let Some(color_node) = node.children.first()
        && let Widget::Colors { label, error, .. } = &color_node.widget
    {
        let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, ..ctx };
        let well = render_color_well_popover(color_node, child_ctx, cx);
        let btn = node
            .children
            .get(1)
            .map(|c| render_node(studio, c, RenderCtx { in_row: true, ..child_ctx }, window, cx));
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(
                div()
                    .w_full()
                    .min_h(px(theme::CTL_H))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::SPACE_10))
                    .child(
                        style_text(div(), theme::TYPE_CONTROL_BODY)
                            .text_color(col(theme::INK))
                            .child(label.clone()),
                    )
                    .child(div().flex().items_center().gap(px(theme::SPACE_6)).child(well).children(btn)),
            )
            .when(!error.is_empty(), |d| {
                d.child(
                    style_text(div(), theme::TYPE_CAPTION)
                        .text_color(col(theme::DANGER))
                        .child(error.clone()),
                )
            })
            .into_any_element();
    }
    if node.id == "properties:text:padding" {
        let children = render_children(studio, &node.children, RenderCtx { in_row: false, ..ctx }, window, cx);
        return div().w_full().grid().grid_cols(2).gap(px(theme::SPACE_8)).children(children).into_any_element();
    }
    if node.id == "properties:text:paper-name" {
        let children = render_children(studio, &node.children, RenderCtx { in_row: true, ..ctx }, window, cx);
        return div().w_full().flex().items_center().justify_between().gap(px(theme::SPACE_8)).children(children).into_any_element();
    }
    if node.id == "properties:align-grid" {
        let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .grid()
            .grid_cols(4)
            .gap(px(theme::SPACE_4))
            .children(children)
            .into_any_element();
    }
    if node.id == "properties:media-actions" {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let children: Vec<AnyElement> = node
            .children
            .iter()
            .map(|c| {
                let el = render_node(studio, c, child_ctx, window, cx);
                if c.id == "properties:grayscale" {
                    div().flex_1().min_w_0().child(el).into_any_element()
                } else {
                    el
                }
            })
            .collect();
        return div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_6))
            .children(children)
            .into_any_element();
    }
    if node.id == "comments:prio:row" {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_8))
            .children(children)
            .into_any_element();
    }
    if node.id.starts_with("comments:entry:actions:") || node.id.starts_with("comments:reply:actions:") {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .ml(px(-theme::SPACE_6))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_4))
            .children(children)
            .into_any_element();
    }
    if node.id.starts_with("import-progress:warning:") {
        let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .px(px(theme::SPACE_11))
            .py(px(theme::SPACE_9))
            .rounded(px(theme::R_SM))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .items_start()
            .gap(px(theme::SPACE_9))
            .children(children)
            .into_any_element();
    }
    let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
    // Rows made from a fixed icon/badge and a copy stack need the copy column to
    // absorb the remaining width so its text can wrap inside the row.
    let is_icon_copy_row = node.children.len() == 2
        && matches!(node.children[0].widget, Widget::Badge { .. })
        && matches!(node.children[1].widget, Widget::Stack { .. });
    let children = if is_icon_copy_row {
        vec![
            render_node(studio, &node.children[0], child_ctx, window, cx),
            div()
                .flex_1()
                .min_w_0()
                .child(render_node(studio, &node.children[1], child_ctx, window, cx))
                .into_any_element(),
        ]
    } else {
        render_children(studio, &node.children, child_ctx, window, cx)
    };
    let space_between = is_space_between_row(&node.id, ctx.panel);
    let is_dl = node.id.starts_with("versions:dl:");
    let is_save_form = node.id == "versions:save-form";
    let is_legend = node.id == "versions:legend";
    let is_who = node.id.starts_with("comments:entry:who:");
    let is_controls = node.id.ends_with(":controls") || node.id.ends_with(":actions");
    let is_wide_form = matches!(
        node.id.as_str(),
        "share:invite-form" | "share:link-row" | "share:status-row" | "lan:join-row" | "lan:link-row"
    ) || node.id == "share:stop-error"
        || ((node.id.starts_with("share:rlink:") || node.id.starts_with("share:link:"))
            && (node.id.ends_with(":expiry-row") || node.id.ends_with(":password-row")));
    let is_share_status_row = matches!(node.id.as_str(), "share:status-row" | "share:save-code" | "devices:delete:who");
    let is_share_member_or_guest_row = (node.id.starts_with("share:member:")
        || node.id.starts_with("share:guest:"))
        && !is_controls
        && !node.id.contains(":menu")
        && !node.id.contains(":expiry-pop")
        && !node.id.ends_with(":wrap");
    let is_share_person_row = is_share_member_or_guest_row
        || (node.id.starts_with("share:request:")
            && !is_controls
            && !node.id.contains(":menu")
            && !node.id.contains(":expiry-pop")
            && !node.id.ends_with(":wrap"));
    let tabs_enabled = studio.tabs_enabled();
    let row_el = div()
        .flex()
        .when(space_between || is_dl || is_wide_form, |d| d.w_full().min_w_0())
        .when(
            node.id == "share:stop-error"
                || ((node.id.starts_with("share:rlink:") || node.id.starts_with("share:link:"))
                    && (node.id.ends_with(":expiry-row") || node.id.ends_with(":password-row"))),
            |d| d.justify_between(),
        )
        .when(space_between, |d| d.justify_between())
        .when(is_share_status_row, |d| {
            d.px(px(theme::SPACE_12))
                .py(px(theme::SPACE_8))
                .rounded(px(theme::R_SM))
                .bg(col(theme::WELL_BG))
                .border_1()
                .border_color(col(theme::LINE_SOFT))
        })
        .when(is_share_person_row, |d| {
            d.min_h(px(SHARE_PERSON_ROW_H))
                .px(px(theme::SPACE_12))
                .py(px(theme::SPACE_6))
                .when(!is_share_member_or_guest_row, |d| d.border_b_1().border_color(col(theme::LINE_SOFT)))
                .hover(|d| d.bg(col(theme::ROW_HOVER_BG)))
        })
        .when(is_save_form, |d| d.flex_1().min_w_0().max_w(px(440.0)))
        .when(is_legend, |d| d.flex_1().min_w_0().overflow_hidden())
        .when(is_who, |d| d.flex_1().min_w_0().overflow_hidden())
        .when(is_controls, |d| d.flex_shrink_0())
        .when(ctx.in_page && !space_between, |d| d.flex_wrap())
        .when(is_dl, |d| d.items_start())
        .when(!is_dl, |d| d.items_center())
        .when(is_icon_copy_row, |d| d.items_start().py(px(theme::SPACE_10)))
        .gap(px(if is_legend { theme::SPACE_14 } else { gap }))
        .children(children);

    if tabs_enabled
        && node.id == "library:actions"
        && node.children.iter().any(|c| c.id == "library:import")
    {
        let menu_trigger = PopTrigger {
            id: SharedString::from("library:import:more").into(),
            selected: false,
            open: false,
            disabled: false,
            danger: false,
            square: true,
            color_well: false,
            avatar: false,
            in_toolbar: false,
            raised: false,
            height: theme::CTL_H,
            hover_bg: theme::ISLAND_HOVER,
            tooltip: None,
            child: svg()
                .path("chevron-down.svg")
                .size(px(theme::ICO_XS))
                .text_color(col(theme::MUTED))
                .into_any_element(),
            measure: None,
        };
        let studio_weak = cx.entity().downgrade();
        let file_menu = Popover::new("library:import:menu")
            .anchor(Anchor::TopRight)
            .trigger(menu_trigger)
            .appearance(false)
            .content(move |_, _, cx| {
                let pop_entity = cx.entity();
                let make_item = |id: &'static str, label: String, disposition: ref_core::OpenDisposition| {
                    let weak = studio_weak.clone();
                    let pop = pop_entity.clone();
                    style_text(div(), theme::TYPE_CONTROL)
                        .id(id)
                        .w_full()
                        .h(px(theme::CTL_SM))
                        .px(px(theme::SPACE_10))
                        .rounded(px(theme::R_XS))
                        .text_color(col(theme::INK))
                        .hover(|d| d.bg(col(theme::ROW_HOVER_BG)).text_color(col(theme::INK_STRONG)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            pop.update(cx, |state, cx| state.dismiss(window, cx));
                            if let Some(tab) = weak.upgrade().map(|entity| entity.read(cx).tab) {
                                open_routing::pick_board_file(tab, disposition, window, cx);
                            }
                        })
                        .child(label)
                };
                div()
                    .min_w(px(theme::POPOVER_MENU_W))
                    .p(px(theme::SPACE_4))
                    .rounded(px(theme::R_MD))
                    .bg(col(theme::ISLAND_SOLID))
                    .border_1()
                    .border_color(col(theme::LINE_STRONG))
                    .shadow(shadows(&theme::SHADOW_POPOVER))
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .child(make_item(
                        "library:import:current",
                        ref_core::i18n::tr("Open in current tab").into_owned(),
                        ref_core::OpenDisposition::CurrentTab,
                    ))
                    .child(make_item(
                        "library:import:new-tab",
                        ref_core::i18n::tr("Open in new tab").into_owned(),
                        ref_core::OpenDisposition::NewTab,
                    ))
            });
        return row_el.child(file_menu).into_any_element();
    }

    row_el.into_any_element()
}

fn library_board_grid_columns(width: f32) -> u16 {
    let gap = theme::SPACE_16;
    (((width + gap) / (240.0 + gap)).floor() as u16).clamp(1, 10)
}

fn render_grid(
    studio: &mut Studio,
    node: &Node,
    min_width: f32,
    max_rows: Option<u16>,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let (gap, cols) = match node.id.as_str() {
        "library:pinned:grid" => {
            let g = theme::SPACE_18;
            let c = (((ctx.container_width + g) / (280.0 + g)).floor() as u16).clamp(1, 8);
            (g, c)
        }
        id if is_board_grid(id) => {
            (theme::SPACE_16, library_board_grid_columns(ctx.container_width))
        }
        "library:templates:grid" => {
            let g = theme::SPACE_14;
            let c = (((ctx.container_width + g) / (196.0 + g)).floor() as u16).clamp(1, 12);
            (g, c)
        }
        "dock:shapes:grid" | "dock:select:grid" | "dock:draw:grid" | "dock:sticker:grid" => (theme::SPACE_4, 2),
        // The phone More sheet is wider, so its nine stickers make a 3×3 block.
        "dock:stickers:grid" => (theme::SPACE_4, 3),
        "shortcuts:body" => {
            let g = theme::SPACE_16;
            let max_cols = (node.children.len() as u16).clamp(1, 3);
            let c = if ctx.container_width >= 680.0 {
                max_cols
            } else {
                (((ctx.container_width + g) / (min_width.max(1.) + g)).floor() as u16).clamp(1, max_cols)
            };
            (g, c)
        }
        _ => {
            let g = theme::SPACE_12;
            let c = (((ctx.container_width + g) / (min_width.max(1.) + g)).floor() as u16).max(1);
            (g, c)
        }
    };
    let flat_thumbs = is_board_grid(&node.id);
    let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, flat_thumbs, ..ctx };
    let mut children = node.children.as_slice();
    if let Some(rows) = max_rows {
        let limit = usize::from(rows) * usize::from(cols);
        children = &children[..children.len().min(limit)];
    }
    let children = render_children(studio, children, child_ctx, window, cx);
    div()
        .w_full()
        .grid()
        .grid_cols(cols)
        .gap(px(gap))
        .children(children)
        .into_any_element()
}

fn render_group(
    studio: &mut Studio,
    node: &Node,
    title: &str,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let child_ctx = RenderCtx { in_row: false, in_menu: false, in_vertical_dock: false, ..ctx };
    if node.id.starts_with("devices:online-off:") && node.id.ends_with("-choice") {
        let danger = node.id == "devices:online-off:delete-choice";
        let (border, bg) = if danger {
            (theme::DANGER_BORDER, theme::DANGER_BG)
        } else {
            (theme::LINE, theme::WELL_BG)
        };
        return div().w_full().p(px(theme::SPACE_14)).rounded(px(theme::R_MD))
            .border_1().border_color(col(border)).bg(col(bg))
            .flex().flex_col().gap(px(theme::SPACE_12))
            .children(render_children(studio, &node.children, child_ctx, window, cx))
            .into_any_element();
    }
    if ctx.panel == Panel::Settings {
        if node.id == "group:Colours" {
            let rows = render_children(studio, &node.children, child_ctx, window, cx);
            return div().w_full().flex().flex_col().children(rows).into_any_element();
        }
        let mut slice = node.children.as_slice();
        let subtitle = if let Some((first, tail)) = slice.split_first()
            && first.id.starts_with("settings:desc:")
            && let Widget::Text { text, .. } = &first.widget
        {
            slice = tail;
            Some(text.clone())
        } else {
            None
        };
        let hint = if let Some((last, init)) = slice.split_last()
            && last.id.starts_with("settings:hint:")
            && let Widget::Text { text, .. } = &last.widget
        {
            slice = init;
            Some(text.clone())
        } else {
            None
        };
        let well_ctx = RenderCtx {
            container_width: (ctx.container_width - 2.0 * theme::SPACE_12 - 2.0).max(0.0),
            ..child_ctx
        };
        let rows = render_children(studio, slice, well_ctx, window, cx);
        let head = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                style_text(div(), theme::TYPE_SECTION_HEAD)
                    .text_color(col(theme::INK_STRONG))
                    .child(title.to_owned()),
            )
            .when_some(subtitle, |d, text| {
                d.child(
                    style_text(div(), theme::TYPE_CAPTION)
                        .text_color(col(theme::MUTED))
                        .child(text),
                )
            });
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_10))
            .child(head)
            .child(wrap_well_rows(rows, theme::SPACE_12, theme::SPACE_2, theme::SPACE_6))
            .when_some(hint, |d, text| {
                d.child(
                    style_text(div(), theme::TYPE_CAPTION)
                        .text_color(col(theme::SUBTLE))
                        .child(text),
                )
            })
            .into_any_element();
    }
    if ctx.panel == Panel::Shortcuts {
        let rows = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_5))
            .child(
                style_text(div(), theme::TYPE_CAPTION_STRONG)
                    .mb(px(theme::SPACE_1))
                    .text_color(col(theme::MUTED))
                    .child(title.to_owned()),
            )
            .child(wrap_well_rows(rows, theme::SPACE_10, theme::SPACE_4, theme::SPACE_4))
            .into_any_element();
    }
    if ctx.panel == Panel::Library
        && (matches!(node.id.as_str(), "library:pinned" | "library:recent" | "library:all" | "library:templates")
            || node.id.starts_with("library:shared:"))
    {
        let mut slice = node.children.as_slice();
        let header_right: Option<AnyElement> = if let Some((first, tail)) = slice.split_first() {
            match first.id.as_str() {
                "library:drop-hint" => match &first.widget {
                    Widget::Text { text, .. } => {
                        slice = tail;
                        Some(
                            style_tnum(div(), theme::TYPE_CAPTION)
                                .min_w(px(theme::SHOWING_COUNT_W))
                                .text_right()
                                .whitespace_nowrap()
                                .flex_shrink_0()
                                .text_color(col(theme::SUBTLE))
                                .child(text.clone())
                                .into_any_element(),
                        )
                    }
                    _ => None,
                },
                "library:clear-recent" => {
                    if let Widget::ActionButton { label, .. } = &first.widget {
                        slice = tail;
                        let panel = ctx.panel;
                        let event_id = first.id.clone();
                        Some(
                            style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                                .id("ui-lib-clear-recent")
                                .px(px(theme::SPACE_6))
                                .py(px(theme::SPACE_2))
                                .rounded(px(theme::R_XS))
                                .whitespace_nowrap()
                                .flex_shrink_0()
                                .text_color(col(theme::MUTED))
                                .cursor_pointer()
                                .hover(|h| h.bg(col(theme::ISLAND_RAISED)).text_color(col(theme::INK_STRONG)))
                                .active(|h| h.opacity(theme::OPACITY_PRESSED))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
                                }))
                                .child(label.clone())
                                .into_any_element(),
                        )
                    } else {
                        None
                    }
                }
                "library:all:toggle" => {
                    slice = tail;
                    let columns = usize::from(library_board_grid_columns(ctx.container_width));
                    if let Widget::ActionButton { label, .. } = &first.widget
                        && tail.first().is_some_and(|grid| grid.children.len() > columns)
                    {
                        let panel = ctx.panel;
                        let event_id = first.id.clone();
                        let collapsed = tail.first().is_some_and(|grid| {
                            matches!(grid.widget, Widget::Grid { max_rows: Some(1), .. })
                        });
                        Some(
                            style_tnum(div(), theme::TYPE_CAPTION)
                                .id("ui-lib-all-toggle")
                                .min_w(px(theme::SHOWING_COUNT_W))
                                .text_right()
                                .whitespace_nowrap()
                                .flex_shrink_0()
                                .rounded(px(theme::R_XS))
                                .text_color(col(theme::SUBTLE))
                                .cursor_pointer()
                                .when(collapsed, |d| d.tooltip(|_, cx| {
                                    build_tooltip(ref_core::i18n::tr(ref_core::panels::library::SHOW_ALL_TOOLTIP), None, cx)
                                }))
                                .hover(|h| h.text_color(col(theme::INK_STRONG)))
                                .active(|h| h.opacity(theme::OPACITY_PRESSED))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
                                }))
                                .child(label.clone())
                                .into_any_element(),
                        )
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        let is_starter = node.id == "library:templates";
        let children = render_children(studio, slice, child_ctx, window, cx);
        return div()
            .w_full()
            .when(is_starter, |d| d.max_w(px(theme::PAGE_MAX_W)))
            .flex()
            .flex_col()
            .gap(px(if is_starter { theme::SPACE_12 } else { theme::SPACE_10 }))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(theme::SPACE_12))
                    .child(
                        style_text(div(), theme::TYPE_CONTROL_STRONG)
                            .text_color(col(theme::MUTED))
                            .child(title.to_owned()),
                    )
                    .children(header_right),
            )
            .children(children)
            .into_any_element();
    }
    if matches!(ctx.panel, Panel::Share | Panel::Lan) {
        let mut slice = node.children.as_slice();
        let right_meta = if let Some((first, tail)) = slice.split_first()
            && first.id.ends_with(":count")
            && let Widget::Text { text, .. } = &first.widget
        {
            slice = tail;
            Some(text.clone())
        } else {
            None
        };
        let children = render_children(studio, slice, child_ctx, window, cx);
        let list_gap = if ctx.panel == Panel::Share { theme::SPACE_2 } else { theme::SPACE_8 };
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_7))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        style_text(div(), theme::TYPE_CAPTION_STRONG)
                            .text_color(col(theme::MUTED))
                            .child(title.to_owned()),
                    )
                    .when_some(right_meta, |d, text| {
                        d.child(
                            style_tnum(div(), theme::TYPE_CAPTION_MEDIUM)
                                .min_w(px(theme::COUNT_META_MIN_W))
                                .text_right()
                                .whitespace_nowrap()
                                .flex_shrink_0()
                                .text_color(col(theme::SUBTLE))
                                .child(text),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .px(px(theme::SPACE_12))
                    .py(px(theme::SPACE_10))
                    .rounded(px(theme::R_MD))
                    .bg(col(theme::WELL_BG))
                    .border_1()
                    .border_color(col(theme::LINE_SOFT))
                    .flex()
                    .flex_col()
                    .gap(px(list_gap))
                    .children(children),
            )
            .into_any_element();
    }
    if ctx.panel == Panel::Properties {
        if node.id.starts_with("properties:sec:") {
            let is_last = node.id == "properties:sec:modes";
            let body = render_children(studio, &node.children, child_ctx, window, cx);
            return div()
                .w_full()
                .px(px(theme::SPACE_14))
                .py(px(theme::SPACE_12))
                .when(!is_last, |d| d.border_b_1().border_color(col(theme::LINE_SOFT)))
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_9))
                .child(
                    style_text(div(), theme::TYPE_CAPTION_STRONG)
                        .text_color(col(theme::MUTED))
                        .child(title.to_owned()),
                )
                .children(body)
                .into_any_element();
        }
        let body = render_children(studio, &node.children, child_ctx, window, cx);
        return div()
            .w_full()
            .pt(px(theme::SPACE_10))
            .border_t_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_8))
            .child(
                style_text(div(), theme::TYPE_STEPPER)
                    .text_color(col(theme::INK))
                    .child(title.to_owned()),
            )
            .children(body)
            .into_any_element();
    }
    let children = render_children(studio, &node.children, child_ctx, window, cx);
    // Line-popover sections: tight rows, and the title starts at the rows' content edge (their padding).
    let line_section = node.id.starts_with("sel:line:");
    div()
        .when(ctx.in_page, |d| d.w_full())
        .flex()
        .flex_col()
        .gap(px(if line_section { theme::SPACE_2 } else { theme::SPACE_10 }))
        .child(
            style_text(div(), theme::TYPE_CAPTION_STRONG)
                .when(line_section, |d| d.px(px(theme::SPACE_8)).pt(px(theme::SPACE_4)))
                .text_color(col(theme::MUTED))
                .child(title.to_owned()),
        )
        .children(children)
        .into_any_element()
}

fn render_divider(id: &str, ctx: RenderCtx) -> AnyElement {
    if id == "share:invite-divider" {
        return div()
            .h(px(theme::BORDER_W))
            .w_full()
            .my(px(theme::SPACE_8))
            .bg(col(theme::LINE_SOFT))
            .into_any_element();
    }
    if ctx.in_row && !ctx.in_vertical_dock {
        div()
            .w(px(theme::BORDER_W))
            .h(px(if ctx.in_toolbar { theme::TOOLBAR_DIVIDER_H } else { theme::ISLAND_SEP_H }))
            .mx(px(if ctx.in_toolbar { theme::TOOLBAR_DIVIDER_MX } else { theme::SPACE_4 }))
            .bg(col(if ctx.in_toolbar { theme::TOOLBAR_DIVIDER } else { theme::LINE }))
            .flex_shrink_0()
            .into_any_element()
    } else if ctx.in_vertical_dock {
        div()
            .w(px(theme::ISLAND_SEP_W))
            .h(px(theme::BORDER_W))
            .my(px(theme::SPACE_4))
            .mx_auto()
            .bg(col(theme::LINE))
            .flex_shrink_0()
            .into_any_element()
    } else {
        div()
            .h(px(theme::BORDER_W))
            .w_full()
            .my(px(theme::SPACE_4))
            .bg(col(if ctx.in_menu { theme::LINE_SOFT } else { theme::LINE }))
            .into_any_element()
    }
}

fn render_children(
    studio: &mut Studio,
    nodes: &[Node],
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> Vec<AnyElement> {
    nodes.iter().map(|child| render_node(studio, child, ctx, window, cx)).collect()
}

fn render_island(
    studio: &mut Studio,
    node: &Node,
    solid: bool,
    gap: f32,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let child_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
    let device_request = node.id.starts_with("devices:request:");
    if device_request || matches!(node.id.as_str(), "toasts:access-request" | "toasts:access-wait" | "toasts:invite-ask" | "toasts:board-gone" | "toasts:board-offer") {
        let body_els: Vec<AnyElement> = node
            .children
            .iter()
            .map(|c| {
                let el = render_node(studio, c, child_ctx, window, cx);
                if c.id.ends_with(":copy") {
                    div().flex_1().min_w_0().child(el).into_any_element()
                } else {
                    el
                }
            })
            .collect();
        return div()
            .id(SharedString::from(format!("ui-island-{}", node.id)))
            .when(device_request, |d| d.w(px(380.0)))
            .when(!device_request, |d| d.min_w(px(500.0)).max_w(px(620.0)))
            .pl(px(theme::SPACE_14))
            .pr(px(theme::SPACE_11))
            .py(px(theme::SPACE_9))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
            .flex()
            .items_center()
            .gap(px(gap))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(body_els)
            .into_any_element();
    }
    if node.id == "toasts:loading" {
        // A fixed width, numbers in columns of their own, so nothing moves while they run.
        let part = |i: usize| match node.children.get(i).map(|c| &c.widget) {
            Some(Widget::Text { text, .. } | Widget::TextStyled { text, .. }) => text.clone(),
            _ => String::new(),
        };
        let number = |text: String| style_tnum(div(), theme::TYPE_CONTROL).font_features(tabular_nums()).flex_shrink_0()
            .flex().justify_end().whitespace_nowrap().text_color(col(theme::INK)).child(text);
        return div()
            .id("ui-island-toasts-loading")
            .relative()
            .w(px(280.0))
            .h(px(46.0))
            .px(px(theme::SPACE_14))
            .pb(px(9.0))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_SOLID_FLOAT))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
            .flex()
            .items_center()
            .gap(px(gap))
            .child(style_text(div(), theme::TYPE_CONTROL).flex_1().min_w_0().overflow_hidden().text_ellipsis()
                .whitespace_nowrap().text_color(col(theme::MUTED)).child(part(0)))
            .child(number(part(1)))
            .child(number(part(2)).w(px(36.0)))
            .children(node.find("toasts:loading:bar").and_then(|bar| match bar.widget {
                Widget::Progress { percent } => Some(div().absolute().left(px(theme::SPACE_14)).right(px(theme::SPACE_14))
                    .bottom(px(9.0)).child(render_progress(&bar.id, percent))),
                _ => None,
            }))
            .into_any_element();
    }
    if node.id == "toasts:busy" {
        let vp_w = f32::from(window.viewport_size().width);
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        let pill = div()
            .id("ui-island-toasts-busy")
            .min_w(px(theme::BUSY_PILL_MIN_W))
            .max_w(px(theme::BUSY_PILL_MAX_W))
            .h(px(38.0))
            .px(px(theme::SPACE_14))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_SOLID_FLOAT))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
            .flex()
            .items_center()
            .gap(px(gap))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(children);
        return anchored()
            .position(point(px(0.0), px(theme::SPACE_12)))
            .anchor(Anchor::TopLeft)
            .child(div().w(px(vp_w)).flex().justify_center().child(pill))
            .into_any_element();
    }
    if node.id == "toasts:startup-error" {
        let vp_w = f32::from(window.viewport_size().width);
        let body_els: Vec<AnyElement> = node
            .children
            .iter()
            .map(|c| {
                let el = render_node(studio, c, child_ctx, window, cx);
                if c.id.ends_with(":copy") {
                    div().flex_1().min_w_0().child(el).into_any_element()
                } else {
                    el
                }
            })
            .collect();
        let card = div()
            .id("ui-island-toasts-startup-error")
            .min_w(px(536.0))
            .max_w(px((vp_w - theme::SPACE_32).max(280.0)))
            .px(px(theme::SPACE_14))
            .py(px(theme::SPACE_12))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_SOLID_FLOAT))
            .border_1()
            .border_color(col(theme::DANGER_BORDER))
            .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
            .flex()
            .items_center()
            .gap(px(gap))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(body_els);
        return anchored()
            .position(point(px(0.0), px(64.0)))
            .anchor(Anchor::TopLeft)
            .child(div().w(px(vp_w)).flex().justify_center().child(card))
            .into_any_element();
    }
    if node.id == "toasts:update-banner" {
        let vp = window.viewport_size();
        let vp_w = f32::from(vp.width);
        let vp_h = f32::from(vp.height);
        let children = render_children(studio, &node.children, child_ctx, window, cx);
        let banner = div()
            .id("ui-island-toasts-update-banner")
            .pl(px(theme::SPACE_14))
            .pr(px(theme::SPACE_8))
            .py(px(theme::SPACE_6))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_SOLID_FLOAT))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
            .flex()
            .items_center()
            .gap(px(gap))
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(children);
        return anchored()
            .position(point(px(0.0), px((vp_h - 64.0).max(0.0))))
            .anchor(Anchor::BottomLeft)
            .child(div().w(px(vp_w)).flex().justify_center().child(banner))
            .into_any_element();
    }
    if node.id == "empty:drop-hint" {
        let mut main_els = Vec::new();
        let mut preview_el = None;
        for c in &node.children {
            let el = render_node(studio, c, child_ctx, window, cx);
            if c.id == "empty:drop-hint:preview" {
                preview_el = Some(el);
            } else if c.id == "empty:drop-hint:copy" {
                main_els.push(div().flex_1().min_w_0().child(el).into_any_element());
            } else {
                main_els.push(el);
            }
        }
        return div()
            .id("ui-island-empty-drop-hint")
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::SPACE_10))
            .child(
                div()
                    .w(px(416.0))
                    .max_w(px((ctx.container_width - theme::SPACE_32).max(260.0)))
                    .px(px(theme::SPACE_22))
                    .py(px(theme::SPACE_18))
                    .rounded(px(theme::R_LG))
                    .bg(col(theme::ISLAND_SOLID_FLOAT))
                    .border_1()
                    .border_color(col(theme::ACCENT_BORDER))
                    .shadow(shadows_with_spec(&theme::SHADOW_DIALOG))
                    .flex()
                    .items_center()
                    .gap(px(gap))
                    .block_mouse_except_scroll()
                    .children(main_els),
            )
            .children(preview_el)
            .into_any_element();
    }
    let children = render_children(studio, &node.children, child_ctx, window, cx);
    let (bg, border, sh) = if solid {
        (theme::ISLAND_SOLID_FLOAT, theme::LINE_STRONG, shadows_with_spec(&theme::SHADOW_POPOVER))
    } else {
        (theme::ISLAND_QUIET_BG, theme::ISLAND_QUIET_LINE, shadows_with_spec(&theme::SHADOW_ISLAND))
    };
    let (bg, border, sh) = if studio.core.chrome_receded()
        && matches!(ctx.panel, Panel::TopBar | Panel::Pages | Panel::Camera) {
        (theme::RECEDED_BG, theme::RECEDED_LINE, shadows(&theme::SHADOW_RECEDED))
    } else { (bg, border, sh) };
    // The top actions live flat in the tab strip row (no card) while the strip is shown.
    let flat_strip = node.id == "topbar:right" && crate::shell::tab_strip::visible(studio);
    let is_slide_hud = node.id == "slideshow:hud";
    let is_player = node.id == "player";
    let viewport_w = f32::from(window.viewport_size().width);
    let player_min_w = if is_player && node.find("player:volume").is_some() {
        Some(688.0_f32.min((viewport_w - theme::SPACE_32).max(320.0)).min(viewport_w))
    } else {
        None
    };
    div()
        .id(SharedString::from(format!("ui-island-{}", node.id)))
        .when(ctx.panel == Panel::Pages, |d| d.max_w(px(theme::PAGES_BAR_MAX_W)).overflow_hidden())
        .when(is_slide_hud, |d| d.px(px(theme::SPACE_10)).py(px(theme::SPACE_5)))
        .when(is_player, |d| {
            d.max_w(px(viewport_w)).overflow_x_scroll().px(px(theme::SPACE_8)).py(px(theme::SPACE_5))
        })
        .when(is_player, |d| {
            d.track_focus(&studio.player_focus)
                .capture_any_mouse_down(cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    if e.button == MouseButton::Left {
                        this.player_focus.focus(window, cx);
                    }
                }))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    let mods = e.keystroke.modifiers;
                    if mods.shift || mods.control || mods.alt || mods.platform {
                        return;
                    }
                    let id = match e.keystroke.key.as_str() {
                        "left" => "player:prev-frame",
                        "right" => "player:next-frame",
                        _ => return,
                    };
                    cx.stop_propagation();
                    this.dispatch_event(Event::Ui(Panel::Player, id.into(), Value::Click), window, cx);
                }))
        })
        .when(!is_slide_hud && !is_player && !flat_strip, |d| d.p(px(theme::SPACE_4)))
        .when_some(player_min_w, |d, mw| d.min_w(px(mw)))
        .when(!flat_strip, |d| d.rounded(px(theme::R_MD)).bg(col(bg)).border_1().border_color(col(border)).shadow(sh))
        .flex()
        .items_center()
        .gap(px(gap))
        .block_mouse_except_scroll()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .when(
            node.id == "topbar:left"
                && !crate::shell::tab_strip::visible(studio)
                && studio.core.traffic_light_clear_w() > 0.0,
            |d| {
                let clear_w = (studio.core.traffic_light_clear_w() - gap).max(0.0);
                d.child(div().w(px(clear_w)).h(px(theme::CTL_H)).flex_shrink_0())
            },
        )
        .children(children)
        .into_any_element()
}

fn render_dock(
    studio: &mut Studio,
    node: &Node,
    vertical: bool,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let child_ctx = RenderCtx {
        in_row: !vertical,
        in_menu: false,
        in_vertical_dock: vertical,
        ..ctx
    };
    let children = render_children(studio, &node.children, child_ctx, window, cx);
    div()
        .id(SharedString::from(format!("ui-dock-{}", node.id)))
        .p(px(theme::SPACE_4))
        .rounded(px(theme::R_MD))
        .bg(col(theme::ISLAND_QUIET_BG))
        .border_1()
        .border_color(col(theme::ISLAND_QUIET_LINE))
        .shadow(shadows_with_spec(&theme::SHADOW_ISLAND))
        .when(studio.core.chrome_receded(), |d| d.bg(col(theme::RECEDED_BG))
            .border_color(col(theme::RECEDED_LINE)).shadow(shadows(&theme::SHADOW_RECEDED)))
        .flex()
        .when(vertical, |d| d.flex_col())
        .items_center()
        .gap(px(theme::SPACE_3))
        .block_mouse_except_scroll()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .children(children)
        .into_any_element()
}

enum DialogBody {
    Scroll {
        pad_x: f32,
        pad_top: f32,
        pad_bot: f32,
        gap: f32,
        children: Vec<AnyElement>,
        bounds_state: Option<Entity<Option<Bounds<Pixels>>>>,
    },
    Raw(AnyElement),
}

fn render_dialog(
    studio: &mut Studio,
    node: &Node,
    title: &str,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let spec = dialog_spec(ctx.panel, node, crate::shell::tab_strip::offset(studio), window);
    let inner_w = (spec.width - theme::SPACE_22 * 2.).max(200.0);
    let child_ctx = RenderCtx {
        in_row: false,
        in_menu: false,
        in_page: false,
        in_card: false,
        in_vertical_dock: false,
        flat_thumbs: false,
        container_width: inner_w,
        ..ctx
    };
    let mut slice = node.children.as_slice();
    let mut subtitle: Option<AnyElement> = None;
    let mut header_right: Option<AnyElement> = None;
    let mut settings_sub_page = false;
    if let Some((first, tail)) = slice.split_first() {
        if first.id == "settings:back" {
            settings_sub_page = true;
            header_right = Some(render_node(
                studio, first, RenderCtx { in_row: true, ..child_ctx }, window, cx,
            ));
            slice = tail;
        } else if first.id == "shortcuts:header" {
            if let Some(sub) = first.children.first()
                && let Widget::Text { text, .. } = &sub.widget
            {
                subtitle = Some(
                    style_text(div(), theme::TYPE_CAPTION)
                        .mt(px(theme::SPACE_2))
                        .text_color(col(theme::MUTED))
                        .child(text.clone())
                        .into_any_element(),
                );
            }
            if let Some(filter) = first.children.get(1) {
                header_right = Some(render_node(
                    studio,
                    filter,
                    RenderCtx { in_row: true, ..child_ctx },
                    window,
                    cx,
                ));
            }
            slice = tail;
        } else if first.id == "import-progress:meta" {
            subtitle = Some(
                div()
                    .mt(px(theme::SPACE_3))
                    .child(render_node(studio, first, child_ctx, window, cx))
                    .into_any_element(),
            );
            slice = tail;
        } else if first.id.ends_with(":subtitle")
            && let Widget::Text { text, .. } = &first.widget
        {
            subtitle = Some(
                style_text(div(), theme::TYPE_CAPTION)
                    .mt(px(theme::SPACE_2))
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(col(theme::MUTED))
                    .child(text.clone())
                    .into_any_element(),
            );
            slice = tail;
        }
    }

    let compact_confirm = ctx.panel == Panel::Devices
        && node.id == "devices:online-off"
        && spec.fixed_height.is_none();
    let mut footer: Option<AnyElement> = None;
    if let Some((last, init)) = slice.split_last()
        && (last.id.ends_with(":footer") || last.id.ends_with(":foot"))
    {
        let all_buttons = last
            .children
            .iter()
            .all(|c| matches!(c.widget, Widget::ActionButton { .. } | Widget::Button { .. }));
        let split_footer = false;
        let foot_px = match ctx.panel {
            Panel::Shortcuts | Panel::Lan | Panel::ImportProgress => theme::SPACE_22,
            _ => theme::SPACE_20,
        };
        let foot_ctx = RenderCtx { in_row: true, ..child_ctx };
        let items = render_children(studio, &last.children, foot_ctx, window, cx);
        footer = Some(
            div()
                .w_full()
                .px(px(foot_px))
                .when(compact_confirm, |d| d.pt(px(0.0)).pb(px(theme::SPACE_20)))
                .when(!compact_confirm, |d| {
                    d.py(px(theme::SPACE_12))
                        .border_t_1()
                        .border_color(col(theme::LINE_SOFT))
                })
                .flex()
                .items_center()
                .when(all_buttons && !split_footer, |d| d.justify_end().gap(px(theme::SPACE_8)))
                .when(!all_buttons || split_footer, |d| d.justify_between().gap(px(theme::SPACE_12)))
                .flex_shrink_0()
                .children(items)
                .into_any_element(),
        );
        slice = init;
        if let Some((div_last, before_div)) = slice.split_last()
            && matches!(div_last.widget, Widget::Divider)
        {
            slice = before_div;
        }
    }

    if ctx.panel == Panel::Settings && node.id == "settings" {
        let nav_node = slice.iter().find(|c| c.id == "settings:nav");
        let pane_nodes: Vec<&Node> = slice.iter().filter(|c| c.id != "settings:nav").collect();
        let pane_bounds = window.use_keyed_state(
            SharedString::from(format!("settings-pane-bounds-{}", node.id)),
            cx,
            |_, _| None::<Bounds<Pixels>>,
        );
        let pane_ctx = RenderCtx {
            flat_thumbs: false,
            container_width: (spec.width - SETTINGS_NAV_W - theme::SPACE_20 * 2.).max(200.0),
            container_bounds: *pane_bounds.read(cx),
            ..child_ctx
        };
        let nav_el = nav_node.map(|n| render_node(studio, n, child_ctx, window, cx));
        let pane_id = pane_nodes.first().map_or(node.id.as_str(), |pane| pane.id.as_str()).to_owned();
        let pane_els: Vec<AnyElement> = pane_nodes
            .into_iter()
            .map(|n| render_node(studio, n, pane_ctx, window, cx))
            .collect();
        let navigation = window.use_keyed_state("settings-navigation", cx, |_, _| {
            (String::new(), false, false)
        });
        let slide = if navigation.read(cx).0 == pane_id {
            navigation.read(cx).2
        } else {
            navigation.update(cx, |(previous, was_sub_page, slide), _| {
                *slide = !previous.is_empty()
                    && (*was_sub_page || settings_sub_page)
                    && cfg!(any(target_os = "macos", target_os = "windows"))
                    && !crate::platform::reduced_motion();
                *was_sub_page = settings_sub_page;
                *previous = pane_id.clone();
                *slide
            })
        };
        let pane_content = div().relative().w_full().flex_shrink_0().children(pane_els);
        let pane_content = if slide {
            pane_content.with_animation(
                SharedString::from(format!("settings-slide-{pane_id}")),
                Animation::new(std::time::Duration::from_millis(180))
                    .with_easing(|progress| 1.0 - (1.0 - progress).powi(3)),
                |pane, progress| pane.left(px(24.0 * (1.0 - progress))).opacity(progress),
            ).into_any_element()
        } else {
            pane_content.into_any_element()
        };
        let scroll_handle = window
            .use_keyed_state(SharedString::from(format!("settings-scroll-{pane_id}")), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        let pane_bounds_writer = pane_bounds.clone();
        let split = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .child(
                div()
                    .w(px(SETTINGS_NAV_W))
                    .flex_shrink_0()
                    .p(px(theme::SPACE_10))
                    .border_r_1()
                    .border_color(col(theme::LINE_SOFT))
                    .flex()
                    .flex_col()
                    .children(nav_el),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id(SharedString::from(pane_id))
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&scroll_handle)
                            .px(px(theme::SPACE_20))
                            .pt(px(SETTINGS_PANE_TOP))
                            .pb(px(theme::SPACE_16))
                            .flex()
                            .flex_col()
                            .child(pane_content),
                    )
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let inner = Bounds::new(
                                    point(
                                        bounds.origin.x + px(theme::SPACE_20),
                                        bounds.origin.y + px(SETTINGS_PANE_TOP),
                                    ),
                                    size(
                                        (bounds.size.width - px(theme::SPACE_20 * 2.0)).max(px(0.0)),
                                        (bounds.size.height - px(SETTINGS_PANE_TOP + theme::SPACE_16))
                                            .max(px(0.0)),
                                    ),
                                );
                                let prev = *pane_bounds_writer.read(cx);
                                if prev != Some(inner) {
                                    pane_bounds_writer.update(cx, |slot, _| *slot = Some(inner));
                                    if prev.is_none() {
                                        window.request_animation_frame();
                                    }
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .child(dialog_scrollbar(&scroll_handle)),
            )
            .into_any_element();
        return render_dialog_frame(
            &node.id,
            title,
            subtitle,
            header_right,
            None,
            DialogBody::Raw(split),
            footer,
            None,
            spec,
            ctx.panel,
            window,
            cx,
        );
    }

    if ctx.panel == Panel::Versions {
        let toolbar_el = slice.iter().find(|c| c.id == "versions:toolbar").map(|tb| {
            div()
                .w_full()
                .px(px(theme::SPACE_20))
                .py(px(theme::SPACE_11))
                .border_b_1()
                .border_color(col(theme::LINE_SOFT))
                .flex_shrink_0()
                .child(render_node(studio, tb, child_ctx, window, cx))
                .into_any_element()
        });
        let graph_el = slice
            .iter()
            .find(|c| c.id == "versions:graph")
            .map(|g| render_node(studio, g, child_ctx, window, cx));
        let aside_w = VERSIONS_ASIDE_W.min(spec.width * 0.42);
        let aside_ctx = RenderCtx { container_width: aside_w - theme::SPACE_18 * 2., ..child_ctx };
        let aside_scroll = window
            .use_keyed_state("versions-aside-scroll", cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        let graph_scroll = window
            .use_keyed_state("versions-graph-scroll", cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        let aside_el = slice
            .iter()
            .find(|c| c.id == "versions:aside")
            .map(|a| {
                let mut els = Vec::new();
                let mut restore_btn: Option<AnyElement> = None;
                for ch in &a.children {
                    if ch.id == "versions:restore" {
                        restore_btn = Some(render_node(studio, ch, aside_ctx, window, cx));
                    } else {
                        els.push(render_node(studio, ch, aside_ctx, window, cx));
                    }
                }
                div()
                    .id("versions-aside-viewport")
                    .relative()
                    .w(px(aside_w))
                    .flex_shrink_0()
                    .h_full()
                    .min_h_0()
                    .bg(col(theme::WELL_BG))
                    .border_l_1()
                    .border_color(col(theme::LINE_SOFT))
                    .child(
                        div()
                            .id("versions-aside-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&aside_scroll)
                            .p(px(theme::SPACE_18))
                            .flex()
                            .flex_col()
                            .gap(px(theme::SPACE_12))
                            .children(els)
                            .when_some(restore_btn, |d, btn| d.child(div().mt_auto().w_full().child(btn))),
                    )
                    .child(dialog_scrollbar(&aside_scroll))
            });
        let split = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .child(
                div()
                    .id("versions-graph-viewport")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .bg(col(theme::ISLAND_SOLID))
                    .child(
                        div()
                            .id("versions-graph-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&graph_scroll)
                            .children(graph_el),
                    )
                    .child(dialog_scrollbar(&graph_scroll)),
            )
            .children(aside_el)
            .into_any_element();
        return render_dialog_frame(
            &node.id,
            title,
            subtitle,
            header_right,
            toolbar_el,
            DialogBody::Raw(split),
            footer,
            None,
            spec,
            ctx.panel,
            window,
            cx,
        );
    }

    let (pad_x, pad_top, pad_bot, gap) = match ctx.panel {
        Panel::About => (theme::SPACE_22, theme::SPACE_22, theme::SPACE_20, theme::SPACE_18),
        Panel::Shortcuts => (theme::SPACE_20, theme::SPACE_14, theme::SPACE_16, theme::SPACE_14),
        Panel::Share => {
            if has_join_card(node) {
                (0.0, 0.0, 0.0, 0.0)
            } else {
                (theme::SPACE_20, theme::SPACE_12, theme::SPACE_16, theme::SPACE_12)
            }
        }
        Panel::Lan => {
            (theme::SPACE_22, theme::SPACE_14, theme::SPACE_16, theme::SPACE_12)
        }
        Panel::ImportProgress => {
            (theme::SPACE_22, theme::SPACE_16, theme::SPACE_18, theme::SPACE_14)
        }
        Panel::ImportMedia => (theme::SPACE_20, theme::SPACE_16, theme::SPACE_18, theme::SPACE_12),
        Panel::Devices if compact_confirm => (theme::SPACE_20, 0.0, theme::SPACE_20, theme::SPACE_6),
        _ => (theme::SPACE_20, theme::SPACE_16, theme::SPACE_16, theme::SPACE_16),
    };
    let bounds_state = window.use_keyed_state(
        SharedString::from(format!("dialog-body-bounds-{}", node.id)),
        cx,
        |_, _| None::<Bounds<Pixels>>,
    );
    let body_ctx = RenderCtx {
        container_bounds: *bounds_state.read(cx),
        ..child_ctx
    };
    let confirm_node = (ctx.panel == Panel::Share)
        .then(|| slice.iter().find(|c| c.id == "share:confirm"))
        .flatten();
    let body_nodes: Vec<&Node> = if confirm_node.is_some() {
        slice.iter().filter(|c| c.id != "share:confirm").collect()
    } else {
        slice.iter().collect()
    };
    let has_people = body_nodes.iter().any(|child| child.id == "share:people-section");
    let children: Vec<AnyElement> = body_nodes
        .into_iter()
        .map(|child| {
            let element = render_node(studio, child, body_ctx, window, cx);
            if has_people && child.id != "share:people-section" {
                div().flex_shrink_0().child(element).into_any_element()
            } else {
                element
            }
        })
        .collect();
    let overlay_el = if ctx.panel == Panel::Share {
        let confirm_focus_state = window.use_keyed_state(
            SharedString::from("share-confirm-focus"),
            cx,
            |_, cx| (cx.focus_handle(), None::<gpui_kit::FocusHandle>, false),
        );
        let (confirm_handle, prev_focus, was_open) = confirm_focus_state.read(cx).clone();
        if let Some(cn) = confirm_node {
            if !was_open {
                let saved = window.focused(cx);
                confirm_focus_state.update(cx, |slot, _| {
                    slot.1 = saved;
                    slot.2 = true;
                });
                confirm_handle.focus(window, cx);
            }
            let close_id = node.id.clone();
            let panel = ctx.panel;
            let card = render_node(studio, cn, body_ctx, window, cx);
            Some(
                div()
                    .id("share-confirm-overlay")
                    .track_focus(&confirm_handle)
                    .absolute()
                    .inset_0()
                    .bg(col(theme::MODAL_SCRIM))
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(theme::SPACE_20))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.dispatch_event(Event::Ui(panel, close_id.clone(), Value::Click), window, cx);
                        }
                    }))
                    .child(card)
                    .into_any_element(),
            )
        } else {
            if was_open {
                confirm_focus_state.update(cx, |slot, _| {
                    slot.1 = None;
                    slot.2 = false;
                });
                if let Some(prev) = prev_focus {
                    prev.focus(window, cx);
                }
            }
            None
        }
    } else {
        None
    };
    render_dialog_frame(
        &node.id,
        title,
        subtitle,
        header_right,
        None,
        DialogBody::Scroll { pad_x, pad_top, pad_bot, gap, children, bounds_state: Some(bounds_state) },
        footer,
        overlay_el,
        spec,
        ctx.panel,
        window,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_card(
    studio: &mut Studio,
    node: &Node,
    title: &str,
    subtitle: &str,
    selected: bool,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let event_id = node.id.clone();
    if node.id.starts_with("comments:item:") {
        return div()
            .id(SharedString::from(format!("ui-card-{}", node.id)))
            .w_full()
            .px(px(theme::SPACE_11))
            .py(px(theme::SPACE_10))
            .rounded(px(theme::R_SM))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(if selected { theme::ACCENT_BORDER } else { theme::LINE }))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::SPACE_8))
                    .child(
                        style_text(div(), theme::TYPE_CONTROL_STRONG)
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(col(theme::INK_STRONG))
                            .child(subtitle.to_owned()),
                    )
                    .child(
                        style_text(div(), theme::TYPE_CAPTION)
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(col(theme::MUTED))
                            .child(title.to_owned()),
                    ),
            )
            .into_any_element();
    }
    if node.id.starts_with("library:template:") {
        let thumb = ui_custom::render_starter_thumb(&node.id);
        let mid_event_id = event_id.clone();
        return div()
            .id(SharedString::from(format!("ui-card-{}", node.id)))
            .w_full()
            .min_w_0()
            .p(px(theme::SPACE_12))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(if selected { theme::ACCENT_BORDER } else { theme::LINE }))
            .shadow(shadows(&[theme::SPEC_TOP]))
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_10))
            .cursor_pointer()
            .hover(|d| d.bg(col(theme::ISLAND_RAISED)).border_color(col(theme::LINE_STRONG)))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                if this.tabs_enabled() {
                    cx.stop_propagation();
                    this.dispatch_event(
                        Event::Ui(panel, format!("{mid_event_id}:new-tab"), Value::Click),
                        window,
                        cx,
                    );
                }
            }))
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                let target_id = if this.tabs_enabled()
                    && (e.modifiers().platform || e.modifiers().control)
                {
                    format!("{event_id}:new-tab")
                } else if this.tabs_enabled() && e.modifiers().shift {
                    format!("{event_id}:current")
                } else {
                    event_id.clone()
                };
                this.dispatch_event(Event::Ui(panel, target_id, Value::Click), window, cx);
            }))
            .child(thumb)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .child(
                        style_text(div(), theme::TYPE_CONTROL_STRONG)
                            .text_color(col(theme::INK_STRONG))
                            .child(title.to_owned()),
                    )
                    .when(!subtitle.is_empty(), |d| {
                        d.child(
                            style_text(div(), theme::TYPE_CAPTION)
                                .line_height(relative(1.35))
                                .text_color(col(theme::SUBTLE))
                                .child(subtitle.to_owned()),
                        )
                    }),
            )
            .into_any_element();
    }
    if node.id.starts_with("board:corrupt:") {
        let action_ctx = RenderCtx {
            anchor: Anchor::TopRight,
            in_row: true,
            in_menu: false,
            in_card: true,
            in_vertical_dock: false,
            ..ctx
        };
        let actions = render_children(studio, &node.children, action_ctx, window, cx);
        return div()
            .w_full()
            .min_w_0()
            .px(px(theme::SPACE_14))
            .py(px(theme::SPACE_12))
            .rounded(px(theme::R_CARD))
            .bg(col(theme::DANGER_BG))
            .border_1()
            .border_color(col(theme::DANGER_BORDER))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_12))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(theme::SPACE_10))
                    .child(
                        svg()
                            .path("error-circle.svg")
                            .size(px(theme::ICO))
                            .flex_shrink_0()
                            .mt(px(theme::SPACE_2))
                            .text_color(col(theme::DANGER)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(theme::SPACE_3))
                            .child(
                                style_text(div(), theme::TYPE_BODY_STRONG)
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(col(theme::INK_STRONG))
                                    .child(title.to_owned()),
                            )
                            .when(!subtitle.is_empty(), |d| {
                                d.child(
                                    style_text(div(), theme::TYPE_CAPTION)
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_color(col(theme::DANGER))
                                        .child(subtitle.to_owned()),
                                )
                            }),
                    ),
            )
            .when(!actions.is_empty(), |d| {
                d.child(div().flex().items_center().flex_shrink_0().children(actions))
            })
            .into_any_element();
    }
    if node.id.starts_with("import-media:") {
        let icon_name = node
            .children
            .first()
            .and_then(|r| r.children.first())
            .and_then(|n| match &n.widget {
                Widget::Badge { icon, .. } => icon.clone(),
                _ => None,
            });
        return div()
            .id(SharedString::from(format!("ui-card-{}", node.id)))
            .w_full()
            .px(px(theme::SPACE_14))
            .py(px(13.0))
            .rounded(px(theme::R_MD))
            .bg(col(if selected { theme::ISLAND_RAISED } else { theme::WELL_BG }))
            .border_1()
            .border_color(col(if selected { theme::ACCENT } else { theme::LINE }))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_12))
            .cursor_pointer()
            .hover(|d| d.bg(col(theme::ISLAND_RAISED)).border_color(col(theme::LINE_STRONG)))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }))
            .when_some(icon_name, |d, path| {
                d.child(
                    div()
                        .size(px(34.0))
                        .rounded(px(theme::R_SM))
                        .bg(col(if selected { theme::ACCENT_SOFT } else { theme::ISLAND_SOLID }))
                        .border_1()
                        .border_color(col(if selected { theme::ACCENT_BORDER } else { theme::LINE }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .child(
                            spin_icon(is_spinner(&path), svg()
                                .path(path)
                                .size(px(theme::ICO))
                                .text_color(col(if selected { theme::ACCENT } else { theme::INK }))),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .child(
                        style_text(div(), theme::TYPE_BODY_STRONG)
                            .text_color(col(theme::INK_STRONG))
                            .child(title.to_owned()),
                    )
                    .when(!subtitle.is_empty(), |d| {
                        d.child(
                            style_text(div(), theme::TYPE_CAPTION)
                                .text_color(col(theme::MUTED))
                                .child(subtitle.to_owned()),
                        )
                    }),
            )
            .child(
                svg()
                    .path("chevron-right.svg")
                    .size(px(theme::ICO_SM))
                    .flex_shrink_0()
                    .text_color(col(theme::SUBTLE)),
            )
            .into_any_element();
    }
    let action_ctx = RenderCtx {
        anchor: Anchor::TopRight,
        in_row: true,
        in_menu: false,
        in_card: true,
        in_vertical_dock: false,
        ..ctx
    };
    let actions = render_children(studio, &node.children, action_ctx, window, cx);
    let has_actions = !actions.is_empty();
    let body = div()
        .id(SharedString::from(format!("ui-card-{}", node.id)))
        .flex_1()
        .min_w_0()
        .pl(px(theme::SPACE_14))
        .py(px(theme::SPACE_12))
        .pr(px(if has_actions { theme::SPACE_6 } else { theme::SPACE_14 }))
        .flex()
        .flex_col()
        .justify_between()
        .gap(px(theme::SPACE_8))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, window, cx| {
            this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
        }))
        .child(
            style_text(div(), theme::TYPE_BODY_STRONG)
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(col(if selected { theme::ACCENT } else { theme::INK_STRONG }))
                .child(title.to_owned()),
        )
        .when(!subtitle.is_empty(), |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION)
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(col(theme::MUTED))
                    .child(subtitle.to_owned()),
            )
        });
    div()
        .w_full()
        .min_w_0()
        .min_h(px(theme::CARD_MIN_H))
        .rounded(px(theme::R_CARD))
        .border_1()
        .border_color(col(if selected { theme::ACCENT_BORDER } else { theme::LINE }))
        .when(selected, |d| {
            d.bg(col(theme::ACCENT_SOFT)).hover(|d| d.bg(col(theme::ACCENT_SOFT_HOVER)))
        })
        .when(!selected, |d| {
            d.bg(col(theme::ISLAND_SOLID))
                .hover(|d| d.bg(col(theme::ISLAND_RAISED)).border_color(col(theme::LINE_STRONG)))
        })
        .flex()
        .items_stretch()
        .child(body)
        .when(has_actions, |d| {
            d.child(
                div()
                    .pt(px(theme::SPACE_8))
                    .pr(px(theme::SPACE_8))
                    .flex()
                    .items_start()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .children(actions),
            )
        })
        .into_any_element()
}

fn saved_cloud(id: &str, tooltip: &str) -> AnyElement {
    let tooltip = tooltip.to_owned();
    div()
        .id(SharedString::from(id.to_owned()))
        .flex_shrink_0()
        .tooltip(move |_, cx| build_tooltip(tooltip.clone(), None, cx))
        .child(canvas(|_, _, _| {}, |bounds, _, window, _| {
            let at = |x, y| bounds.origin + point(px(x), px(y));
            let mut cloud = PathBuilder::stroke(px(1.4));
            cloud.move_to(at(4.5, 12.5));
            cloud.cubic_bezier_to(at(4.2, 6.5), at(0.8, 12.5), at(0.6, 7.0));
            cloud.cubic_bezier_to(at(12.0, 6.8), at(5.4, 1.0), at(12.3, 2.3));
            cloud.cubic_bezier_to(at(11.5, 12.5), at(15.9, 7.4), at(15.3, 12.5));
            cloud.close();
            if let Ok(path) = cloud.build() {
                window.paint_path(path, col(theme::MUTED));
            }
        }).size(px(theme::SPACE_16)))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
const SHARED_THUMB_W: f32 = 68.0;
const SHARED_THUMB_H: f32 = 44.0;
const SHARED_ROW_H: f32 = 62.0;

fn request_pill(count: String) -> gpui::Div {
    style_tnum(div(), theme::TYPE_CHIP)
        .h(px(theme::SPACE_18))
        .min_w(px(theme::SPACE_18))
        .px(px(theme::SPACE_5))
        .rounded(px(theme::R_PILL))
        .bg(col(theme::ACCENT_SOFT))
        .border_1()
        .border_color(col(theme::ACCENT_BORDER))
        .text_color(col(theme::ACCENT))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .child(count)
}

/// A line of the Shared list: picture, name over a note, actions on the right.
fn render_shared_row(
    studio: &mut Studio,
    node: &Node,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let row_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
    let mut thumb = None;
    let mut name = None;
    let mut note = String::new();
    let mut actions: &[Node] = &[];
    // A waiting join's name is a button: the whole line continues it.
    let mut press = None;
    for child in &node.children {
        if let Widget::Custom { data, .. } = &child.widget {
            thumb = ui_custom::render_board_thumbnail_collage(studio, data).map(|(art, _)| art);
        } else if child.id.ends_with(":copy") {
            for line in &child.children {
                match &line.widget {
                    Widget::Text { text, .. } if line.id.ends_with(":note") => note = text.clone(),
                    Widget::Text { text, .. } => name = Some(text.clone()),
                    Widget::ActionButton { label, .. } => {
                        name = Some(label.clone());
                        press = Some(line.id.clone());
                    }
                    _ => {}
                }
            }
        } else if child.id.ends_with(":actions") {
            actions = &child.children;
        }
    }
    let actions = render_children(studio, actions, row_ctx, window, cx);
    let picture = div()
        .w(px(SHARED_THUMB_W))
        .h(px(SHARED_THUMB_H))
        .flex_shrink_0()
        .relative()
        .overflow_hidden()
        .rounded(px(theme::R_XS))
        .map(|d| match thumb {
            Some(art) => d.bg(col(theme::CARD_FRAME_BG)).child(art),
            None => d.border_1().border_dashed().border_color(col(theme::LINE_STRONG)),
        });
    div()
        .id(SharedString::from(format!("ui-shared-{}", node.id)))
        .w_full()
        .min_h(px(SHARED_ROW_H))
        .px(px(theme::SPACE_10))
        .py(px(theme::SPACE_8))
        .rounded(px(theme::R_MD))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_14))
        .hover(|h| h.bg(col(theme::ISLAND_SOLID)))
        .when_some(press, |d, event_id| {
            d.cursor_pointer().on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }))
        })
        .child(picture)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    style_text(div(), theme::TYPE_CONTROL_STRONG)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(col(theme::INK_STRONG))
                        .children(name),
                )
                .child(
                    style_text(div(), theme::TYPE_CAPTION)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(col(theme::MUTED))
                        .child(note),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(theme::SPACE_8))
                // A press on a button is not a press on the line.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(actions),
        )
        .into_any_element()
}

fn render_thumbnail_card(
    studio: &mut Studio,
    node: &Node,
    title: &str,
    subtitle: &str,
    badge: Option<&str>,
    badge_live: bool,
    preview_color: Option<&str>,
    pinned: bool,
    selected: bool,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let event_id = node.id.clone();
    let action_ctx = RenderCtx {
        anchor: Anchor::TopRight,
        in_row: true,
        in_menu: false,
        in_card: true,
        in_vertical_dock: false,
        ..ctx
    };
    let mut collage: Option<AnyElement> = None;
    let mut is_pinned_frame = pinned && !ctx.flat_thumbs;
    let mut actions = Vec::new();
    let mut online_status = None;
    let mut board_menu = None;
    // How many people wait to be let in.
    let mut requests: Option<String> = None;
    let mut name_field = None;
    for child in &node.children {
        if let Widget::Custom { kind, data } = &child.widget
            && kind == "board-thumbnail"
        {
            if let Some((art, data_pinned)) = ui_custom::render_board_thumbnail_collage(studio, data) {
                collage = Some(art);
                is_pinned_frame = is_pinned_frame || (data_pinned && !ctx.flat_thumbs);
            }
            continue;
        }
        if child.id.starts_with("board:") && child.id.ends_with(":keep") {
            online_status = Some(match &child.widget {
                Widget::IconButton { tooltip, .. } => saved_cloud(&child.id, tooltip),
                _ => render_node(studio, child, action_ctx, window, cx),
            });
            continue;
        }
        if (child.id.starts_with("board:") || child.id.starts_with("library:shared:continue:")) && child.id.ends_with(":more") {
            board_menu = Some(render_node(studio, child, action_ctx, window, cx));
            continue;
        }
        if is_card_name(&child.id) {
            name_field = Some(render_node(studio, child, RenderCtx { in_card: true, in_row: false, ..action_ctx }, window, cx));
            continue;
        }
        if child.id.starts_with("board:")
            && child.id.ends_with(":requests")
            && let Widget::Badge { label, .. } = &child.widget
        {
            requests = Some(label.clone());
            continue;
        }
        actions.push(render_node(studio, child, action_ctx, window, cx));
    }
    if name_field.is_none() {
        // The next edit starts from the name it has then, not from what was typed and dropped.
        let key = format!("{}:name", node.id);
        studio.ui_inputs.remove(&key);
        studio.ui_input_meta.remove(&key);
    }
    let renaming = name_field.is_some();
    // The board's main colour fills the frame only when there is no art to show.
    let frame_bg = preview_color.filter(|_| collage.is_none()).map(frame::color).unwrap_or(theme::CARD_FRAME_BG);
    let frame_h = if is_pinned_frame { PINNED_THUMB_H } else { theme::THUMB_H };
    let mut overlay = div()
        .absolute()
        .top(px(theme::SPACE_9))
        .left(px(theme::SPACE_9))
        .right(px(theme::SPACE_9))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::SPACE_6));
    if let Some(chip) = badge
        && !chip.is_empty()
    {
        overlay = overlay.child(
            style_text(div(), theme::TYPE_CHIP)
                .h(px(theme::SPACE_22))
                .px(px(theme::SPACE_8))
                .rounded(px(theme::R_PILL))
                .bg(col(theme::BADGE_OVERLAY_BG))
                .border_1()
                .border_color(col(theme::BADGE_OVERLAY_LINE))
                .text_color(col(theme::INK_STRONG))
                .flex()
                .items_center()
                .gap(px(theme::SPACE_5))
                .when(badge_live, |d| {
                    d.child(
                        div()
                            .size(px(theme::DOT_SIZE))
                            .rounded(px(theme::R_PILL))
                            .bg(col(theme::LIVE))
                            .flex_shrink_0(),
                    )
                })
                .child(chip.to_owned()),
        );
    } else {
        overlay = overlay.child(div());
    }
    if pinned {
        overlay = overlay.child(
            div()
                .size(px(theme::AVATAR_SM))
                .rounded(px(theme::R_PILL))
                .bg(col(theme::BADGE_OVERLAY_BG))
                .border_1()
                .border_color(col(theme::BADGE_OVERLAY_LINE))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path("pin-board.svg")
                        .size(px(theme::ICO_XS))
                        .text_color(col(theme::INK)),
                ),
        );
    }
    let preview_event_id = event_id.clone();
    let preview_mid_id = event_id.clone();
    let title_event_id = event_id.clone();
    let title_mid_id = event_id.clone();
    let meta_event_id = event_id.clone();
    let meta_mid_id = event_id;
    let board_click_id = |base: &str, mods: Modifiers, tabs: bool| -> String {
        if tabs && (mods.platform || mods.control) {
            format!("{base}:open-new-tab")
        } else if tabs && mods.shift {
            format!("{base}:open-current")
        } else {
            base.to_owned()
        }
    };
    let preview = div()
        .id(SharedString::from(format!("ui-thumb-preview-{}", node.id)))
        .relative()
        .w_full()
        .h(px(frame_h))
        .rounded(px(theme::R_CARD))
        .overflow_hidden()
        .bg(col(frame_bg))
        .border_1()
        .border_color(col(if selected { theme::ACCENT } else { theme::LINE }))
        .when(!selected, |d| d.hover(|d| d.border_color(col(theme::LINE_STRONG))))
        .cursor_pointer()
        .active(|d| d.opacity(theme::OPACITY_PRESSED))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
            if this.tabs_enabled() {
                cx.stop_propagation();
                this.dispatch_event(
                    Event::Ui(panel, format!("{preview_mid_id}:open-new-tab"), Value::Click),
                    window,
                    cx,
                );
            }
        }))
        .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
            let id = board_click_id(&preview_event_id, e.modifiers(), this.tabs_enabled());
            this.dispatch_event(Event::Ui(panel, id, Value::Click), window, cx);
        }))
        .children(collage)
        .child(overlay);
    let meta_row = (!subtitle.is_empty()).then(|| {
        let row = if let Some((left, right)) = subtitle.split_once('\t') {
            style_tnum(div(), theme::TYPE_CAPTION)
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_8))
                .text_color(col(theme::SUBTLE))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(left.to_owned()),
                )
                .child(div().flex_shrink_0().whitespace_nowrap().child(right.to_owned()))
        } else {
            style_tnum(div(), theme::TYPE_CAPTION)
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(col(theme::SUBTLE))
                .child(subtitle.to_owned())
        };
        row.id(SharedString::from(format!("ui-thumb-meta-{}", node.id)))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                if this.tabs_enabled() {
                    cx.stop_propagation();
                    this.dispatch_event(
                        Event::Ui(panel, format!("{meta_mid_id}:open-new-tab"), Value::Click),
                        window,
                        cx,
                    );
                }
            }))
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                let id = board_click_id(&meta_event_id, e.modifiers(), this.tabs_enabled());
                this.dispatch_event(Event::Ui(panel, id, Value::Click), window, cx);
            }))
    });
    let has_actions = !actions.is_empty();
    let info = div()
        .px(px(theme::SPACE_2))
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_3))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_8))
                .relative()
                // Over the title, which keeps its place: nothing moves when the edit starts or ends.
                .children(name_field.map(|field| {
                    div().absolute().left(px(-theme::SPACE_8)).right_0().top(px(-theme::SPACE_6)).child(field)
                }))
                .child(
                    style_text(div(), theme::TYPE_BODY_STRONG)
                        .when(renaming, |d| d.opacity(0.0))
                        .id(SharedString::from(format!("ui-thumb-title-{}", node.id)))
                        .tooltip({
                            let full = title.to_owned();
                            move |_, cx| build_tooltip(full.clone(), None, cx)
                        })
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(col(if selected { theme::ACCENT } else { theme::INK_STRONG }))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                            if this.tabs_enabled() {
                                cx.stop_propagation();
                                this.dispatch_event(
                                    Event::Ui(panel, format!("{title_mid_id}:open-new-tab"), Value::Click),
                                    window,
                                    cx,
                                );
                            }
                        }))
                        .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                            let id = board_click_id(&title_event_id, e.modifiers(), this.tabs_enabled());
                            this.dispatch_event(Event::Ui(panel, id, Value::Click), window, cx);
                        }))
                        .child(title.to_owned()),
                )
                .when(has_actions, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .children(actions),
                    )
                }),
        )
        .children(meta_row);
    div()
        .id(SharedString::from(format!("ui-thumb-{}", node.id)))
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_8))
        .child(preview)
        .child(div().flex().items_center().gap(px(theme::SPACE_8))
            .child(div().flex_1().min_w_0().child(info))
            .children(requests.map(request_pill))
            .children(online_status))
        .when_some(board_menu, |d, menu| {
            d.relative().child(div().absolute().right(px(theme::SPACE_8)).top(px(theme::SPACE_8)).child(menu))
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn dialog_scrollbar(handle: &ScrollHandle) -> Scrollbar {
    Scrollbar::vertical(handle)
        .mode(ScrollbarMode::Always)
        .styles(|styles| styles.thumb(|thumb| thumb.bg(col(theme::LINE_STRONG)).width(px(theme::SPACE_6))))
}

fn render_dialog_frame(
    id: &str,
    title: &str,
    subtitle: Option<AnyElement>,
    header_right: Option<AnyElement>,
    toolbar: Option<AnyElement>,
    body_kind: DialogBody,
    footer: Option<AnyElement>,
    overlay: Option<AnyElement>,
    spec: DialogSpec,
    panel: Panel,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    // The join card says everything itself: only the close button floats over its corner.
    let bare = panel == Panel::Share && spec.width <= JOIN_CARD_W;
    let title = if bare { "" } else { title };
    let close_id = id.to_owned();
    let backdrop_id = id.to_owned();
    let close_button = div()
        .id(SharedString::from(format!("dialog-close-{id}")))
        .size(px(theme::CTL_H))
        .rounded(px(theme::R_SM))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .cursor_pointer()
        .tooltip(|_, cx| {
            build_tooltip(
                ref_core::i18n::tr(ref_core::ui::CLOSE_TOOLTIP),
                Some(ref_core::ui::CLOSE_SHORTCUT.into()),
                cx,
            )
        })
        .hover(|d| d.bg(col(theme::ISLAND_RAISED)).text_color(col(theme::INK_STRONG)))
        .active(|d| d.bg(col(theme::ACCENT_SOFT)).opacity(theme::OPACITY_PRESSED))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, window, cx| {
            this.dispatch_event(Event::Ui(panel, close_id.clone(), Value::Click), window, cx);
        }))
        .child(
            svg()
                .path("close.svg")
                .size(px(theme::ICO))
                .text_color(col(theme::MUTED)),
        );
    let compact_confirm = panel == Panel::Devices
        && id == "devices:online-off"
        && spec.fixed_height.is_none();
    let head_px = match panel {
        Panel::Shortcuts | Panel::Lan | Panel::ImportProgress => theme::SPACE_22,
        Panel::Settings if id == "settings" => theme::SPACE_18,
        _ => theme::SPACE_20,
    };
    let (head_top, head_bottom) = if compact_confirm {
        (theme::SPACE_20, theme::SPACE_8)
    } else if id == "settings" {
        (theme::SPACE_9, theme::SPACE_9)
    } else if panel == Panel::Lan {
        (theme::SPACE_14 + theme::SPACE_1, theme::SPACE_12 + theme::SPACE_1)
    } else {
        (theme::SPACE_16, theme::SPACE_14)
    };
    let (header_left, header_right) = if id == "settings" { (header_right, None) } else { (None, header_right) };
    let head_align_start = subtitle.is_some() && header_right.is_none();
    let header = div()
        .px(px(head_px))
        .pt(px(head_top))
        .pb(px(head_bottom))
        .flex()
        .when(head_align_start, |d| d.items_start())
        .when(!head_align_start, |d| d.items_center())
        .justify_between()
        .gap(px(if id == "settings" { theme::SPACE_10 } else { theme::SPACE_16 }))
        .flex_shrink_0()
        .children(header_left)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    style_text(div(), theme::TYPE_DIALOG_TITLE)
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(col(theme::INK_STRONG))
                        .child(title.to_owned()),
                )
                .children(subtitle),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme::SPACE_10))
                .flex_shrink_0()
                .children(header_right)
                .when(id != "devices:online-off", |d| d.child(close_button)),
        );
    let body_el = match body_kind {
        DialogBody::Scroll { pad_x, pad_top, pad_bot, gap, children, bounds_state } => {
            let scroll_handle = spec.fixed_height.map(|_| {
                window.use_keyed_state(
                    SharedString::from(format!("dialog-scroll-{id}")), cx, |_, _| ScrollHandle::new(),
                ).read(cx).clone()
            });
            let scroll = div()
                .id(SharedString::from(format!("dialog-body-{id}")))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .when_some(scroll_handle.as_ref(), |d, handle| d.track_scroll(handle))
                .px(px(pad_x))
                .pt(px(pad_top))
                .pb(px(pad_bot))
                .flex()
                .flex_col()
                .gap(px(gap))
                .children(if id == "devices:add" {
                    vec![div().my_auto().w_full().flex().flex_col().items_center().children(children).into_any_element()]
                } else {
                    children
                });
            if let Some(bounds_state) = bounds_state {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(scroll)
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let inner = Bounds::new(
                                    point(bounds.origin.x + px(pad_x), bounds.origin.y + px(pad_top)),
                                    size(
                                        (bounds.size.width - px(pad_x * 2.0)).max(px(0.0)),
                                        (bounds.size.height - px(pad_top + pad_bot)).max(px(0.0)),
                                    ),
                                );
                                let prev = *bounds_state.read(cx);
                                if prev != Some(inner) {
                                    bounds_state.update(cx, |slot, _| *slot = Some(inner));
                                    if prev.is_none() {
                                        window.request_animation_frame();
                                    }
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .children(scroll_handle.as_ref().map(dialog_scrollbar))
                    .into_any_element()
            } else {
                scroll.into_any_element()
            }
        }
        DialogBody::Raw(el) => el,
    };
    let (header, corner) = if bare {
        (None, Some(div().absolute().top_0().right_0().child(header)))
    } else {
        (Some(header), None)
    };
    let card = div()
        .id(SharedString::from(format!("dialog-card-{id}")))
        .relative()
        .w(px(spec.width))
        .when_some(spec.fixed_height, |d, h| d.h(px(h)))
        .when_some(spec.min_height, |d, h| d.min_h(px(h)))
        .max_h(px(spec.max_height))
        .overflow_hidden()
        .flex()
        .flex_col()
        .rounded(px(theme::R_LG))
        .bg(col(theme::ISLAND_SOLID))
        .border_1()
        .border_color(col(theme::LINE_STRONG))
        // Nothing lies behind the join card: a wide shadow on the empty dark window only shows as rings.
        .shadow(shadows_with_spec(if bare { &theme::SHADOW_DIALOG[1..] } else { &theme::SHADOW_DIALOG }))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .children(header)
        .when(!compact_confirm && !bare, |d| {
            d.child(div().h(px(theme::BORDER_W)).w_full().bg(col(theme::LINE_SOFT)).flex_shrink_0())
        })
        .children(toolbar)
        .child(body_el)
        .children(footer)
        .children(corner)
        .children(overlay);
    div()
        .id(SharedString::from(format!("dialog-backdrop-{id}")))
        .absolute()
        .inset_0()
        .when(spec.top_offset > 0.0, |d| d.pt(px(spec.top_offset)))
        .flex()
        .map(|d| if bare {
            // It hangs from a fixed top, so a taller state grows downwards.
            let room = f32::from(window.viewport_size().height) - spec.top_offset;
            d.items_start().pt(px(spec.top_offset + ((room - JOIN_CARD_H - JOIN_ACCOUNT_H) / 2.0).max(theme::SPACE_16)))
        } else {
            d.items_center()
        })
        .justify_center()
        .bg(col(theme::MODAL_SCRIM))
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.dispatch_event(Event::Ui(panel, backdrop_id.clone(), Value::Click), window, cx);
            }),
        )
        .child(card)
        .into_any_element()
}

fn brand_mark_image() -> Arc<gpui_kit::Image> {
    static IMG: std::sync::OnceLock<Arc<gpui_kit::Image>> = std::sync::OnceLock::new();
    IMG.get_or_init(|| {
        Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Svg,
            include_bytes!("../assets/miref-mark.svg").to_vec(),
        ))
    })
    .clone()
}

fn brand_wordmark_dark_image() -> Arc<gpui_kit::Image> {
    static IMG: std::sync::OnceLock<Arc<gpui_kit::Image>> = std::sync::OnceLock::new();
    IMG.get_or_init(|| {
        Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Svg,
            include_bytes!("../assets/miref-wordmark.svg").to_vec(),
        ))
    })
    .clone()
}

fn brand_wordmark_light_image() -> Arc<gpui_kit::Image> {
    static IMG: std::sync::OnceLock<Arc<gpui_kit::Image>> = std::sync::OnceLock::new();
    IMG.get_or_init(|| {
        Arc::new(gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Svg,
            include_bytes!("../assets/miref-wordmark-light.svg").to_vec(),
        ))
    })
    .clone()
}

fn render_brand(id: &str, kind: BrandKind) -> AnyElement {
    match kind {
        BrandKind::Mark => {
            let mark = img(brand_mark_image())
                .size(px(theme::BRAND_MARK_SIZE))
                .object_fit(ObjectFit::Contain)
                .flex_shrink_0();
            if id == "topbar:brand" {
                div().mr(px(theme::SPACE_2)).flex().items_center().flex_shrink_0().child(mark).into_any_element()
            } else {
                mark.into_any_element()
            }
        }
        BrandKind::Wordmark => {
            let image = if is_light_theme() {
                brand_wordmark_light_image()
            } else {
                brand_wordmark_dark_image()
            };
            let (w, h) = if id == "about:brand" {
                (theme::BRAND_HERO_WORDMARK_W, theme::BRAND_HERO_WORDMARK_H)
            } else {
                (theme::BRAND_WORDMARK_W, theme::BRAND_WORDMARK_H)
            };
            img(image)
                .w(px(w))
                .h(px(h))
                .object_fit(ObjectFit::Contain)
                .flex_shrink_0()
                .into_any_element()
        }
    }
}

fn render_text(id: &str, text: &str, tone: Tone, style: Option<UiTextStyle>, ctx: RenderCtx) -> AnyElement {
    if id == "share:people:empty" {
        return style_text(div(), theme::TYPE_CONTROL_BODY)
            .min_h(px(theme::CTL_H))
            .px(px(theme::SPACE_4 + theme::SPACE_7))
            .flex()
            .items_center()
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("devices:request:") && id.ends_with(":title") {
        return style_text(div(), theme::TYPE_CONTROL_STRONG)
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "devices:add:code" {
        return style_text(div(), theme::TYPE_MONO_MEDIUM)
            .mt(px(theme::SPACE_8))
            .px(px(theme::SPACE_22))
            .py(px(theme::SPACE_8))
            .rounded(px(theme::R_MD))
            .border_1()
            .border_color(col(theme::LINE))
            .bg(col(theme::WELL_BG))
            .font_weight(FontWeight::SEMIBOLD)
            .font_features(tabular_nums())
            .text_size(px(28.0))
            .text_color(col(theme::INK_STRONG))
            .text_align(TextAlign::Center)
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(id, "devices:add:title" | "devices:add:problem" | "devices:add:left") {
        let title = id == "devices:add:title";
        let max_w = if title { 390.0 } else { 380.0 };
        return style_text(div(), if title { theme::TYPE_DIALOG_TITLE } else { theme::TYPE_CONTROL_BODY })
            .w_full()
            .max_w(px(max_w))
            .text_align(TextAlign::Center)
            .when(title, |d| d.text_size(px(15.0)).font_weight(FontWeight::BOLD))
            .text_color(col(if title { theme::INK_STRONG } else { theme::MUTED }))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "devices:online-off:offline" {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::WARN))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "devices:online-off:date" {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if style == Some(UiTextStyle::CaptionWrap) {
        return style_text(div(), theme::TYPE_CAPTION)
            .flex_1()
            .min_w_0()
            .line_height(relative(1.4))
            .text_color(col(theme::SUBTLE))
            .child(text.to_owned())
            .into_any_element();
    }
    if style == Some(UiTextStyle::TabularValue) {
        return style_tnum(div(), theme::TYPE_CONTROL_BODY)
            .min_w(px(theme::LAN_PCT_W + theme::SPACE_8))
            .font_features(tabular_nums())
            .text_color(col(theme::INK))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if ctx.in_menu {
        return style_text(div(), theme::TYPE_CAPTION_STRONG)
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .px(px(theme::SPACE_9))
            .pt(px(theme::SPACE_5))
            .pb(px(theme::SPACE_4))
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "layers:foot" || id.starts_with("table:hint:") {
        return style_tnum(div(), theme::TYPE_CAPTION_MEDIUM)
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("properties:metrics:") && id.ends_with(":k") {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("properties:metrics:") && id.ends_with(":v") {
        return style_tnum(div(), theme::TYPE_MONO_MEDIUM)
            .text_color(col(theme::INK))
            .text_right()
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "properties:crop:title" {
        return div()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_6))
            .child(svg().path("crop.svg").size(px(theme::ICO_SM)).text_color(col(theme::MUTED)))
            .child(
                style_text(div(), theme::TYPE_STEPPER)
                    .text_color(col(theme::INK))
                    .child(text.to_owned()),
            )
            .into_any_element();
    }
    if id == "comments:prio:lbl" {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_size(px(11.5))
            .text_color(col(theme::MUTED))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "comments:prio:name" {
        return style_text(div(), theme::TYPE_CAPTION)
            .ml_auto()
            .text_size(px(11.5))
            .text_color(col(theme::INK))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("comments:entry:author:") || id.starts_with("comments:reply:author:") {
        return style_text(div(), theme::TYPE_STEPPER)
            .text_color(col(theme::INK_STRONG))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("comments:entry:when:")
        || id.starts_with("comments:entry:edited:")
        || id.starts_with("comments:reply:when:")
        || id.starts_with("comments:reply:edited:")
    {
        return style_tnum(div(), theme::TYPE_CHIP)
            .font_weight(FontWeight::NORMAL)
            .text_color(col(theme::MUTED))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("comments:entry:body:") || id.starts_with("comments:reply:body:") {
        return style_text(div(), theme::TYPE_CONTROL_BODY)
            .line_height(relative(1.46))
            .text_color(col(theme::INK))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "ctx:head" || id.starts_with("ctx:sec:") {
        let label = if id.starts_with("ctx:sec:") { text.to_uppercase() } else { text.to_owned() };
        return style_text(div(), theme::TYPE_CAPTION_STRONG)
            .h(px(22.0))
            .px(px(theme::SPACE_9))
            .flex()
            .items_center()
            .text_color(col(theme::MUTED))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(label)
            .into_any_element();
    }
    if id == "comments:items:head" {
        return style_tnum(div(), theme::TYPE_CAPTION_STRONG)
            .text_color(col(theme::MUTED))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(id, "overlay:ct-label" | "overlay:ct-tail") {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::MUTED))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "topbar:save" {
        let failed = tone == Tone::Error;
        let el = style_text(div(), theme::TYPE_CAPTION_MEDIUM)
            .flex().flex_row().items_center().gap(px(theme::SPACE_5))
            .min_w(px(theme::SAVE_STATUS_W))
            .pl(px(theme::SPACE_2))
            .pr(px(theme::SPACE_8))
            .text_color(col(if failed { theme::DANGER } else { theme::SUBTLE }))
            .whitespace_nowrap()
            .flex_shrink_0()
            .when(failed, |d| d.child(div().size(px(theme::DOT_SIZE)).rounded_full().bg(col(theme::DANGER)).flex_shrink_0()))
            .child(text.to_owned());
        return el.into_any_element();
    }
    if id == "toasts:busy:label" {
        return style_tnum(div(), theme::TYPE_CONTROL)
            .flex_1()
            .min_w_0()
            .text_color(col(theme::INK_STRONG))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "toasts:startup-error:title" {
        return style_text(div(), theme::TYPE_CONTROL_STRONG)
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "toasts:startup-error:body" {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_size(px(11.5))
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "slideshow:counter" {
        return style_tnum(div(), theme::TYPE_CAPTION_STRONG)
            .min_w(px(theme::SLIDESHOW_COUNTER_W))
            .text_center()
            .px(px(theme::SPACE_4))
            .text_color(col(theme::INK_STRONG))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "slideshow:name" {
        return style_text(div(), theme::TYPE_CAPTION)
            .max_w(px(240.0))
            .text_color(col(theme::MUTED))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "slideshow:move" {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "player:name" {
        return style_text(div(), theme::TYPE_CAPTION_STRONG)
            .max_w(px(172.0))
            .px(px(theme::SPACE_4))
            .text_color(col(theme::INK_STRONG))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "empty:title" {
        return style_text(div(), theme::TYPE_DISPLAY)
            .text_size(px(20.0))
            .text_center()
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "empty:body" {
        return style_text(div(), theme::TYPE_BODY)
            .line_height(relative(1.52))
            .text_center()
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(id, "empty:foot:pre" | "empty:foot:post") {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_size(px(11.5))
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "empty:drop-hint:title" {
        return style_text(div(), theme::TYPE_BODY_STRONG)
            .text_size(px(13.5))
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "empty:drop-hint:body" {
        return style_text(div(), theme::TYPE_CONTROL_BODY)
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "sel:media-name" {
        return style_text(div(), theme::TYPE_CAPTION_MEDIUM)
            .max_w(px(theme::TEXT_ROW_MAX_W))
            .pl(px(theme::SPACE_8))
            .pr(px(theme::SPACE_6))
            .text_color(col(theme::INK))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(id, "library:title" | "library:trash:title") {
        let size = if ctx.in_row { 24.0 } else { 26.0 };
        let lh = if ctx.in_row { 1.1 } else { 1.15 };
        return style_text(div(), theme::TYPE_DISPLAY)
            .text_size(px(size))
            .line_height(relative(lh))
            .text_color(col(theme::INK_STRONG))
            .when(!ctx.in_row, |d| d.text_center())
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "library:count" {
        return style_tnum(div(), theme::TYPE_CONTROL)
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "library:brand:team" {
        return style_text(div(), theme::TYPE_CAPTION)
            .pl(px(theme::SPACE_8))
            .border_l_1()
            .border_color(col(theme::LINE))
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "library:user-name" {
        return style_text(div(), theme::TYPE_CONTROL)
            .ml(px(theme::SPACE_2))
            .max_w(px(theme::USER_NAME_MAX_W))
            .overflow_hidden()
            .text_ellipsis()
            .text_color(col(theme::INK))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(id, "library:templates:label" | "library:recent:label") {
        return style_text(div(), theme::TYPE_CAPTION_MEDIUM)
            .mr(px(theme::SPACE_2))
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "library:empty" && ctx.in_page {
        return style_text(div(), theme::TYPE_BODY)
            .max_w(px(470.0))
            .line_height(relative(1.5))
            .text_center()
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "about:licence:text" {
        return style_text(div(), theme::TYPE_CONTROL_BODY)
            .max_w(px(420.0))
            .line_height(relative(1.45))
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "about:tagline" {
        return style_text(div(), theme::TYPE_CONTROL_BODY)
            .mt(px(theme::SPACE_2))
            .max_w(px(340.0))
            .line_height(relative(1.45))
            .text_center()
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "about:update:copy" {
        // Always two lines tall, so About keeps its height across every update state.
        let line_h = theme::TYPE_CAPTION.size * 1.45;
        let color = match tone {
            Tone::Normal => theme::INK,
            Tone::Muted => theme::MUTED,
            Tone::Error => theme::DANGER,
        };
        return style_text(div(), theme::TYPE_CAPTION)
            .line_height(relative(1.45))
            .h(px(line_h * 2.0))
            .min_h(px(line_h * 2.0))
            .overflow_hidden()
            .line_clamp(2)
            .text_color(col(color))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "about:update:progress-copy" {
        return style_tnum(div(), theme::TYPE_CAPTION)
            .w_full()
            .line_height(relative(1.45))
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("about:meta:") && id.ends_with(":key") {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("about:meta:") && id.ends_with(":val") {
        return style_text(div(), theme::TYPE_CAPTION_MEDIUM)
            .text_color(col(theme::INK))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("shortcuts:") && id.ends_with(":label") {
        return style_text(div(), theme::TYPE_CAPTION)
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_color(col(theme::INK))
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("shortcuts:") && id.contains(":s") {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_size(px(10.0))
            .text_color(col(theme::SUBTLE))
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "versions:aside:title" {
        return style_text(div(), theme::TYPE_MD)
            .font_weight(FontWeight::BOLD)
            .line_height(relative(1.3))
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "versions:aside:diff-head" {
        return style_text(div(), theme::TYPE_CAPTION_STRONG)
            .mt(px(theme::SPACE_4))
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "versions:aside:note" {
        return style_text(div(), theme::TYPE_CAPTION)
            .line_height(relative(1.48))
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("versions:dl:") && id.ends_with(":key") {
        return style_text(div(), theme::TYPE_CAPTION)
            .w(px(46.0))
            .flex_shrink_0()
            .text_color(col(theme::SUBTLE))
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("versions:dl:") && id.ends_with(":val") {
        return style_tnum(div(), theme::TYPE_CAPTION)
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_color(col(theme::INK))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "import-progress:file" {
        return style_text(div(), theme::TYPE_MONO)
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .text_color(col(theme::MUTED))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "import-media:formats:title" {
        return style_text(div(), theme::TYPE_CAPTION_MEDIUM)
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "import-media:formats:body" {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::SUBTLE))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "import-progress:pct" {
        return style_tnum(div(), theme::TYPE_MD)
            .font_weight(FontWeight::BOLD)
            .min_w(px(theme::PROGRESS_PCT_W))
            .text_right()
            .whitespace_nowrap()
            .flex_shrink_0()
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("import-progress:stat:") && id.ends_with(":label") {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::SUBTLE))
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("import-progress:stat:") && id.ends_with(":value") {
        return style_tnum(div(), theme::TYPE_SECTION_HEAD)
            .whitespace_nowrap()
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "topbar:waiting-home" {
        return style_text(div(), theme::TYPE_BODY_STRONG)
            .px(px(theme::SPACE_10))
            .text_color(col(theme::INK_STRONG))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "share:identity" {
        return style_text(div(), theme::TYPE_MD)
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "share:identity-help" {
        return style_text(div(), theme::TYPE_CONTROL_BODY)
            .line_height(relative(1.5))
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(
        id,
        "share:account:name"
            | "lan:transfer:title"
            | "import-progress:phase"
            | "toasts:access-request:title"
            | "toasts:access-wait:title"
            | "toasts:invite-ask:title"
            | "toasts:board-gone:title"
            | "toasts:board-offer:title"
            | "share:save-code:title"
            | "versions:current:label"
            | "sel:typography:title"
    )
        || (id.starts_with("share:member:") && id.ends_with(":name"))
        || (id.starts_with("share:guest:") && id.ends_with(":name"))
        || (id.starts_with("share:request:") && id.ends_with(":name"))
        || (id.starts_with("lan:peer:") && id.ends_with(":name"))
        || (id.starts_with("sel:color:") && id.ends_with(":title"))
        || id == "sel:highlight:title"
    {
        return style_tnum(div(), if id.starts_with("lan:peer:") { theme::LAN_PEER_NAME } else { theme::TYPE_CONTROL_STRONG })
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_color(col(theme::INK_STRONG))
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "import-media:url-note" {
        return style_text(div(), theme::TYPE_CAPTION)
            .line_height(relative(1.45))
            .text_color(col(theme::SUBTLE))
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(id, "share:link-info:text" | "share:other-links:text") {
        return style_text(div(), theme::TYPE_CAPTION)
            .flex_1()
            .min_w_0()
            .line_height(relative(1.45))
            .text_color(col(theme::MUTED))
            .child(text.to_owned())
            .into_any_element();
    }
    // `.band-head h2` and `.band-head span`.
    if matches!(id, "lan:peers:title" | "lan:join:title" | "lan:advanced:title") {
        return style_text(div(), theme::TYPE_CAPTION_STRONG).text_color(col(theme::MUTED)).whitespace_nowrap()
            .child(text.to_owned()).into_any_element();
    }
    if (id.starts_with("share:member:") || id.starts_with("share:guest:")) && id.ends_with(":role") {
        return style_text(div(), theme::TYPE_CAPTION_MEDIUM)
            .w(px(140.0))
            .pr(px(theme::SPACE_9 + theme::SPACE_6 + theme::ICO_XS + theme::BORDER_W))
            .text_right()
            .text_color(col(theme::MUTED))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(id, "lan:peers:aside" | "lan:join:aside" | "lan:advanced:aside") {
        return style_tnum(div(), theme::TYPE_CAPTION)
            .when(id == "lan:peers:aside", |d| {
                d.min_w(px(theme::COUNT_META_MIN_W)).text_right().flex_shrink_0()
            })
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "lan:transfer:stats" {
        return style_tnum(div(), theme::TYPE_CAPTION)
            .min_w(px(theme::LAN_BYTES_W))
            .text_right()
            .text_color(col(theme::MUTED))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if id == "lan:transfer:pct" {
        return style_tnum(div(), theme::TYPE_CAPTION_STRONG)
            .min_w(px(theme::LAN_PCT_W))
            .text_right()
            .text_color(col(theme::INK_STRONG))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("lan:node:") {
        return style_text(div(), theme::TYPE_KBD)
            .font_weight(FontWeight::NORMAL)
            .line_height(relative(1.4))
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    if id.starts_with("import-progress:warning:") && id.ends_with(":text") {
        return style_text(div(), theme::TYPE_CAPTION)
            .flex_1()
            .min_w_0()
            .line_height(relative(1.45))
            .text_color(col(theme::INK))
            .child(text.to_owned())
            .into_any_element();
    }
    if matches!(
        id,
        "about:legal"
            | "settings:foot-note"
            | "share:foot-note"
            | "share:account:email"
            | "import-progress:warn-count"
            | "versions:current:meta"
    ) || id.starts_with("shortcuts:footer:")
        || id.starts_with("library:footer:")
        || (id.starts_with("share:member:") && id.ends_with(":email"))
        || (id.starts_with("share:guest:") && id.ends_with(":kind"))
        || (id.starts_with("share:request:") && id.ends_with(":email"))
        || (id.starts_with("lan:peer:") && id.ends_with(":email"))
    {
        return style_tnum(div(), theme::TYPE_CAPTION)
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .when(id == "import-progress:warn-count", |d| {
                d.min_w(px(theme::COUNT_META_MIN_W)).text_right().flex_shrink_0()
            })
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .child(text.to_owned())
            .into_any_element();
    }
    let color = match tone {
        Tone::Normal if ctx.in_row => theme::INK_STRONG,
        Tone::Normal => theme::INK,
        Tone::Muted => theme::MUTED,
        Tone::Error => theme::DANGER,
    };
    let ts = if ctx.in_row {
        if tone == Tone::Muted { theme::TYPE_CAPTION } else { theme::TYPE_CONTROL }
    } else if tone == Tone::Normal {
        theme::TYPE_BODY
    } else {
        theme::TYPE_CAPTION
    };
    let compact_toolbar = ctx.in_row && matches!(ctx.panel, Panel::Selection | Panel::TopBar);
    let mut el = style_text(div(), ts).text_color(col(color));
    if compact_toolbar {
        el = el
            .max_w(px(if id == "sel:crop:name" { theme::CROP_FILE_W } else { theme::TEXT_ROW_MAX_W }))
            .px(px(theme::SPACE_6))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap();
    }
    if id == "sel:crop:dims" {
        el = el
            .font_family(theme::FONT_MONO)
            .text_size(px(theme::TYPE_MONO.size))
            .min_w(px(theme::CROP_DIMS_W))
            .text_center()
            .flex_shrink_0();
    }
    if id == "sel:count" {
        el = el
            .font_features(tabular_nums())
            .min_w(px(theme::SEL_COUNT_W))
            .flex_shrink_0();
    }
    el.child(text.to_owned()).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_action_button(
    id: &str,
    label: &str,
    icon: Option<&str>,
    shortcut: Option<&str>,
    kind: ButtonKind,
    disabled: bool,
    panel: Panel,
    in_toolbar: bool,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let settings_link = id.starts_with("settings:page:");
    let settings_back = id == "settings:back";
    if settings_link || settings_back || id == "properties:advanced:toggle" {
        let event_id = id.to_owned();
        let head = style_text(div(), if settings_link || settings_back { theme::TYPE_CONTROL } else { theme::TYPE_CAPTION_STRONG })
            .id(SharedString::from(format!("ui-abtn-{id}")))
            .when(!settings_back, |d| d.w_full())
            .when(settings_link, |d| {
                d.min_h(px(SETTINGS_ROW_H))
                    .flex_shrink_0()
                    .py(px(theme::SPACE_6))
                    .border_b_1()
                    .border_color(col(theme::LINE_SOFT))
            })
            .when(settings_back, |d| d.max_w(relative(0.4)).h(px(theme::CTL_SM)))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_4))
            .text_color(col(if settings_back { theme::ACCENT } else if settings_link { theme::INK_STRONG } else { theme::INK }))
            .cursor_pointer()
            .hover(|d| d.text_color(col(if settings_link || settings_back { theme::ACCENT_HOVER } else { theme::INK_STRONG })))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
        let chevron = icon.map(|path| {
            svg().path(path.to_owned()).size(px(theme::ICO_XS)).flex_shrink_0()
                .when(!settings_back, |icon| icon.text_color(col(theme::MUTED)))
        });
        let mut head = head.child(
            div().min_w_0().when(!settings_back, |d| d.flex_1())
                .when(settings_back, |d| d.overflow_hidden().text_ellipsis().whitespace_nowrap())
                .child(label.to_owned()),
        );
        if settings_back {
            head = head.flex_row_reverse();
        } else if settings_link {
            head = head.children(shortcut.map(|hint| {
                style_text(div(), theme::TYPE_CAPTION).text_color(col(theme::MUTED)).child(hint.to_owned())
            }));
        }
        head = head.children(chevron);
        return head.into_any_element();
    }
    if id == "focus:exit" {
        let event_id = id.to_owned();
        let mut pill = style_text(div(), theme::TYPE_CAPTION_MEDIUM)
            .id("ui-abtn-focus-exit")
            .h(px(theme::CTL_H))
            .px(px(theme::SPACE_11))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_QUIET_BG))
            .border_1()
            .border_color(col(theme::ISLAND_QUIET_LINE))
            .shadow(shadows(&theme::SHADOW_ISLAND))
            .text_color(col(theme::MUTED))
            .flex()
            .items_center()
            .gap(px(7.0))
            .whitespace_nowrap()
            .cursor_pointer()
            .block_mouse_except_scroll()
            .hover(|d| {
                d.bg(col(theme::ISLAND_SOLID))
                    .border_color(col(theme::LINE_STRONG))
                    .text_color(col(theme::INK_STRONG))
            })
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
        if let Some(path) = icon {
            pill = pill.child(
                ui_icon(svg().path(path.to_owned()).size(px(theme::ICO_SM)).flex_shrink_0().text_color(col(theme::MUTED)), &path),
            );
        }
        pill = pill.child(label.to_owned());
        if let Some(sc) = shortcut
            && !sc.is_empty()
        {
            pill = pill.child(render_kbd_chip(sc, true));
        }
        return pill.into_any_element();
    }
    let is_invite = id == "share:invite";
    let (bg, hover_bg, border, hover_border, fg, hover_fg, ts, sh) = match kind {
        ButtonKind::Surface => (
            Some(theme::ISLAND_RAISED),
            Some(theme::ISLAND_HOVER),
            Some(theme::LINE),
            Some(theme::LINE_STRONG),
            theme::INK_STRONG,
            theme::INK_STRONG,
            theme::TYPE_CONTROL,
            Vec::new(),
        ),
        ButtonKind::Ghost => (
            None,
            Some(theme::ISLAND_RAISED),
            None,
            None,
            theme::MUTED,
            theme::INK_STRONG,
            theme::TYPE_CONTROL,
            Vec::new(),
        ),
        ButtonKind::Gold if is_invite && disabled => (
            Some(theme::ISLAND_RAISED),
            None,
            Some(theme::LINE),
            None,
            theme::INK_STRONG,
            theme::INK_STRONG,
            theme::TYPE_CONTROL_STRONG,
            Vec::new(),
        ),
        ButtonKind::Gold if is_invite => (
            Some(theme::LIGHT_ACCENT),
            Some(theme::LIGHT_ACCENT_HOVER),
            None,
            None,
            theme::LIGHT_ACCENT_INK,
            theme::LIGHT_ACCENT_INK,
            theme::TYPE_CONTROL_STRONG,
            shadows(&theme::SHADOW_BTN_ACCENT),
        ),
        ButtonKind::Gold => (
            Some(theme::ACCENT),
            Some(theme::ACCENT_HOVER),
            None,
            None,
            theme::ACCENT_INK,
            theme::ACCENT_INK,
            theme::TYPE_CONTROL_STRONG,
            shadows(&theme::SHADOW_BTN_ACCENT),
        ),
        ButtonKind::GoldSoft => (
            Some(theme::ACCENT_SOFT),
            Some(theme::ACCENT_SOFT_HOVER),
            Some(theme::ACCENT_BORDER),
            Some(theme::ACCENT_BORDER),
            theme::ACCENT,
            theme::ACCENT,
            theme::TYPE_CONTROL_STRONG,
            Vec::new(),
        ),
        ButtonKind::DangerQuiet => (
            None,
            Some(theme::DANGER_BG),
            None,
            None,
            theme::DANGER,
            theme::DANGER,
            theme::TYPE_CONTROL,
            Vec::new(),
        ),
    };
    let (fg, ts) = if kind == ButtonKind::Surface && id.starts_with("topbar:share") {
        (theme::INK, theme::TYPE_CONTROL_STRONG)
    } else { (fg, ts) };
    let is_zoom = id == "camera:zoom";
    let is_live_share = id == "topbar:share:live";
    let is_template_pill = id.starts_with("library:template:");
    let is_recent_link = id.starts_with("recent:");
    // About's licence links read as text links on the dialog's left edge: no padding, fill or border.
    let is_about_link = (id.starts_with("about:licence:") && id != "about:licence:text") || id == "about:update:whats-new";
    let is_recent_open = is_recent_link && !id.ends_with(":pin");
    let is_clear_recent = id == "library:clear-recent";
    let is_restore = id == "versions:restore";
    let is_speed = id == "player:speed";
    let is_overlay_fit = matches!(id, "overlay:fit" | "overlay:click-through");
    let is_overlay_exit = id == "overlay:exit";
    let is_slide_exit = id == "slideshow:exit";
    let is_slide_interval = id == "slideshow:interval-cycle";
    let is_empty_import = id == "empty:import";
    let is_empty_sample = id == "empty:sample";
    let is_compact_ghost = id == "properties:reset-crop"
        || id.starts_with("shortcuts:bind:")
        || id.starts_with("shortcuts:reset:")
        || id.starts_with("shortcuts:conflict:")
        || id.starts_with("comments:resolve:")
        || id.starts_with("comments:delete:")
        || id.starts_with("comments:reply-open:")
        || id.starts_with("comments:edit-open:")
        || id.starts_with("comments:edit-save:")
        || id.starts_with("comments:edit-cancel:")
        || id.starts_with("comments:reply-post:")
        || id.starts_with("comments:reply-cancel:")
        || id.starts_with("comments:reply-edit-open:")
        || id.starts_with("comments:reply-edit-save:")
        || id.starts_with("comments:reply-edit-cancel:")
        || id.starts_with("comments:reply-delete:");
    let is_signin = id == "share:sign-in";
    let is_inline_clear = id == "properties:text:clear-highlight";
    let adjust_action = matches!(id, "sel:adjust:auto" | "sel:adjust:reset" | "properties:adjust:auto" | "properties:adjust:reset");
    let is_prop_btn = (panel == Panel::Properties && !is_compact_ghost && !is_inline_clear && !adjust_action)
        || id.starts_with("comments:post:")
        || id == "layers:add-page";
    let fg = if is_zoom || is_speed || is_slide_interval {
        theme::INK_STRONG
    } else if is_template_pill || is_recent_link || (is_overlay_fit && kind == ButtonKind::Ghost) || is_slide_exit {
        theme::INK
    } else if is_clear_recent {
        theme::SUBTLE
    } else {
        fg
    };
    let ts = if is_zoom || is_slide_interval {
        theme::TYPE_CAPTION_STRONG
    } else if is_speed {
        theme::TYPE_MONO_MEDIUM
    } else if is_template_pill || is_recent_link || is_clear_recent || is_compact_ghost {
        theme::TYPE_CAPTION_MEDIUM
    } else {
        ts
    };
    let bg = if is_template_pill {
        Some(theme::KBD_BOX_BG)
    } else if is_recent_link || is_about_link {
        None
    } else {
        bg
    };
    let border = if is_recent_link || is_about_link {
        None
    } else if id == "devices:online-off:delete" {
        Some(theme::DANGER_BORDER)
    } else {
        border
    };
    let hover_bg = if is_recent_link || is_about_link { None } else { hover_bg };
    let event_id = id.to_owned();
    let tip_text = if is_zoom {
        ref_core::i18n::tr(ref_core::panels::camera::RESET_ZOOM_TOOLTIP).into_owned()
    } else if is_speed {
        ref_core::i18n::tr(ref_core::panels::player::SPEED_TOOLTIP).into_owned()
    } else if is_slide_interval {
        ref_core::i18n::tr(ref_core::panels::slideshow::INTERVAL_TOOLTIP).into_owned()
    } else {
        label.to_owned()
    };
    let tip_sc = shortcut.map(SharedString::from);
    let mut el = style_text(div(), ts)
        .when(is_zoom || is_speed || is_slide_interval, |d| d.font_features(tabular_nums()))
        .when(is_speed, |d| d.text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD))
        .id(SharedString::from(format!("ui-abtn-{id}")))
        .when(is_restore || is_prop_btn, |d| d.w_full())
        .when(adjust_action, |d| d.min_w(px(120.)).self_center())
        .when(is_inline_clear, |d| d.flex_shrink_0())
        .when(is_signin, |d| d.min_w(px(theme::SIGNIN_BUTTON_W)).self_start())
        .when(is_compact_ghost, |d| d.h(px(theme::AVATAR_SM)).px(px(theme::SPACE_7)).rounded(px(theme::R_XS)))
        .when(is_template_pill || is_clear_recent || is_slide_interval, |d| d.h(px(theme::CTL_SM)))
        .when(is_recent_link, |d| d.h(px(theme::AVATAR_SM)).max_w(px(136.0)).overflow_hidden())
        .when(is_about_link, |d| d.h(px(theme::AVATAR_SM)).px(px(0.)))
        .when(
            !is_template_pill
                && !is_about_link
                && !is_recent_link
                && !is_clear_recent
                && !is_compact_ghost
                && !is_slide_interval,
            |d| {
                d.h(px(if is_inline_clear {
                    theme::HIGHLIGHT_CONTROL_H
                } else if in_toolbar {
                    theme::TOOLBAR_CTL_H
                } else {
                    theme::CTL_H
                }))
            },
        )
        .when(is_zoom, |d| d.min_w(px(theme::ZOOM_BTN_W)).px(px(theme::SPACE_6)))
        .when(is_slide_interval, |d| d.min_w(px(theme::SLIDESHOW_INTERVAL_W)).px(px(theme::SPACE_6)).rounded(px(theme::R_SM)))
        .when(is_speed, |d| d.min_w(px(theme::PLAYER_SPEED_W)).px(px(theme::SPACE_8)).rounded(px(theme::R_SM)))
        .when(is_overlay_fit, |d| d.px(px(theme::SPACE_9)).rounded(px(theme::R_SM)))
        .when(is_overlay_exit, |d| d.px(px(theme::SPACE_10)).rounded(px(theme::R_SM)))
        .when(is_empty_import, |d| d.px(px(theme::SPACE_14)).rounded(px(theme::R_SM)))
        .when(is_template_pill, |d| d.px(px(theme::SPACE_11)).rounded(px(theme::R_PILL)))
        .when(is_clear_recent, |d| d.px(px(theme::SPACE_8)).rounded(px(theme::R_XS)))
        .when(
            !is_zoom
                && !is_speed
                && !is_slide_interval
                && !is_overlay_fit
                && !is_overlay_exit
                && !is_empty_import
                && !is_template_pill
                && !is_recent_link
                && !is_about_link
                && !is_clear_recent
                && !is_compact_ghost,
            |d| d.px(px(if is_inline_clear { theme::SPACE_9 } else { theme::SPACE_12 })).rounded(px(theme::R_SM)),
        )
        .when(matches!(id, "share:invite" | "share:copy"), |d| d.w(px(162.0)))
        .when(!is_recent_link && !is_about_link, |d| d.border_1())
        .when_some(border, |d, b| d.border_color(col(b)))
        .when_some(bg, |d, fill| d.bg(col(fill)))
        .when(!sh.is_empty(), |d| d.shadow(sh))
        .text_color(col(fg))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(if is_template_pill { theme::SPACE_5 } else { theme::SPACE_6 }))
        .whitespace_nowrap()
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if !tip_text.is_empty() {
        el = el.tooltip(move |_, cx| build_tooltip(tip_text.clone(), tip_sc.clone(), cx));
    }
    if disabled {
        el = el.when(!is_invite, |d| d.opacity(theme::OPACITY_DISABLED)).cursor_default();
    } else {
        let is_library_import = id == "library:import";
        let mid_event_id = event_id.clone();
        el = el
            .cursor_pointer()
            .hover(move |mut d| {
                if let Some(hbg) = hover_bg {
                    d = d.bg(col(hbg));
                }
                if let Some(hb) = hover_border {
                    d = d.border_color(col(hb));
                }
                d.text_color(col(hover_fg))
            })
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                if !this.tabs_enabled() {
                    return;
                }
                if is_template_pill || is_recent_open {
                    cx.stop_propagation();
                    this.dispatch_event(
                        Event::Ui(panel, format!("{mid_event_id}:new-tab"), Value::Click),
                        window,
                        cx,
                    );
                } else if is_library_import {
                    cx.stop_propagation();
                    open_routing::pick_board_file(this.tab, ref_core::OpenDisposition::NewTab, window, cx);
                }
            }))
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                if this.tabs_enabled() {
                    let mods = e.modifiers();
                    if is_template_pill || is_recent_open {
                        let target = if mods.platform || mods.control {
                            format!("{event_id}:new-tab")
                        } else if mods.shift {
                            format!("{event_id}:current")
                        } else {
                            event_id.clone()
                        };
                        this.dispatch_event(Event::Ui(panel, target, Value::Click), window, cx);
                        return;
                    }
                    if is_library_import {
                        if mods.platform || mods.control {
                            open_routing::pick_board_file(
                                this.tab,
                                ref_core::OpenDisposition::NewTab,
                                window,
                                cx,
                            );
                            return;
                        }
                        if mods.shift {
                            open_routing::pick_board_file(
                                this.tab,
                                ref_core::OpenDisposition::CurrentTab,
                                window,
                                cx,
                            );
                            return;
                        }
                    }
                }
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
    }
    // The Share dot is always there so the button keeps one width: dim when the board is not live,
    // bright when it is (owner feedback 28/11: the dot appearing pushed the top bar around).
    if id.starts_with("topbar:share") {
        let (dot_col, dot_alpha) = if is_live_share {
            (if kind == ButtonKind::Gold { 0xffff_ffff } else { theme::LIVE }, 1.0)
        } else {
            (fg, 0.3)
        };
        el = el.child(
            div()
                .size(px(theme::DOT_SIZE))
                .rounded(px(theme::R_PILL))
                .bg(col(dot_col))
                .opacity(dot_alpha)
                .flex_shrink_0(),
        );
    }
    if !is_empty_sample
        && let Some(path) = icon
    {
        el = el.child(
            spin_icon(is_spinner(&path), svg()
                .path(path.to_owned())
                .size(px(theme::ICO_SM))
                .flex_shrink_0()
                .text_color(col(fg))),
        );
    }
    el = el.child(
        div()
            .min_w_0()
            .flex_shrink_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(label.to_owned()),
    );
    if is_empty_sample
        && let Some(path) = icon
    {
        el = el.child(
            spin_icon(is_spinner(&path), svg()
                .path(path.to_owned())
                .size(px(theme::ICO_SM))
                .flex_shrink_0()
                .text_color(col(fg))),
        );
    }
    if let Some(sc) = shortcut
        && !sc.is_empty()
    {
        el = el.child(render_kbd_chip(sc, is_slide_exit));
    }
    el.into_any_element()
}

#[allow(clippy::too_many_arguments)]
/// A row label with `highlight` char ranges (palette fuzzy-match spans) emphasised; plain text when empty.
fn highlighted_label(label: &str, highlight: &[(usize, usize)]) -> AnyElement {
    if highlight.is_empty() {
        return label.to_owned().into_any_element();
    }
    let byte_at: Vec<usize> = label.char_indices().map(|(i, _)| i).chain(std::iter::once(label.len())).collect();
    let style = HighlightStyle { color: Some(col(theme::ACCENT).into()), font_weight: Some(FontWeight::BOLD), ..Default::default() };
    let spans: Vec<(std::ops::Range<usize>, HighlightStyle)> = highlight
        .iter()
        .filter_map(|&(start, end)| {
            let (start, end) = (*byte_at.get(start)?, *byte_at.get(end.min(byte_at.len() - 1))?);
            (start < end).then(|| (start..end, style))
        })
        .collect();
    StyledText::new(label.to_owned()).with_highlights(spans).into_any_element()
}

/// Global-hotkey registration failures and, on macOS without Accessibility trust, the grant button.
fn global_hotkey_notes(cx: &mut Context<Studio>) -> AnyElement {
    let failures = crate::global_hotkeys::failures();
    let needs_grant = cfg!(target_os = "macos") && !failures.is_empty() && !crate::global_hotkeys::accessibility_trusted(false);
    if failures.is_empty() {
        return div().into_any_element();
    }
    div()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_2))
        .mt(px(theme::SPACE_4))
        .children(failures.into_iter().map(|(chord, reason)| {
            style_text(div(), theme::TYPE_CAPTION)
                .text_color(col(theme::DANGER))
                .child(format!("{chord}: {reason}"))
        }))
        .when(needs_grant, |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION_STRONG)
                    .id("shortcuts-grant-accessibility")
                    .cursor_pointer()
                    .text_color(col(theme::ACCENT))
                    .on_click(cx.listener(|_, _, _, _| {
                        crate::global_hotkeys::accessibility_trusted(true);
                    }))
                    .child(ref_core::i18n::tr("Grant Accessibility…").into_owned()),
            )
        })
        .into_any_element()
}

fn render_button(
    id: &str,
    label: &str,
    icon: Option<&str>,
    swatch: Option<&str>,
    shortcut: Option<&str>,
    selected: bool,
    disabled: bool,
    danger: bool,
    highlight: &[(usize, usize)],
    checked: Option<bool>,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    // Reuse the square checkbox in menus and the mouse transparency confirmation.
    let checkbox = if ctx.in_menu || ctx.panel == Panel::Overlay { checked } else { None };
    let selected = selected && (ctx.in_menu || checkbox.is_none());
    let (icon, swatch) = if checkbox.is_some() { (None, None) } else { (icon, swatch) };
    if id.starts_with("comments:prio:")
        && let Some(hex) = swatch
    {
        let event_id = id.to_owned();
        let panel = ctx.panel;
        let tip = label.to_owned();
        let dot = div()
            .size(px(theme::SPACE_16))
            .rounded(px(theme::R_PILL))
            .bg(raw_col(frame::color(hex)))
            .border_1()
            .border_color(col(theme::SWATCH_BORDER));
        let mut wrap = div()
            .id(SharedString::from(format!("ui-btn-{id}")))
            .rounded(px(theme::R_PILL))
            .when(selected, |d| {
                d.p(px(theme::SPACE_2))
                    .bg(col(theme::ISLAND_SOLID))
                    .border_2()
                    .border_color(col(theme::INK_STRONG))
            })
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if disabled {
            wrap = wrap.opacity(theme::OPACITY_DISABLED).cursor_default();
        } else {
            wrap = wrap
                .cursor_pointer()
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
                }));
        }
        return wrap.child(dot).into_any_element();
    }
    if id == "properties:source" {
        let event_id = id.to_owned();
        let panel = ctx.panel;
        let mut row = style_text(div(), theme::TYPE_CAPTION)
            .text_size(px(11.5))
            .id("ui-btn-properties-source")
            .w_full()
            .h(px(theme::CTL_H))
            .px(px(theme::SPACE_10))
            .rounded(px(theme::R_SM))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(theme::LINE))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_8))
            .text_color(col(theme::INK))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if disabled {
            row = row.opacity(theme::OPACITY_DISABLED).cursor_default();
        } else {
            row = row
                .cursor_pointer()
                .hover(|d| d.bg(col(theme::ISLAND_RAISED)).border_color(col(theme::LINE_STRONG)))
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
                }));
        }
        return row
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(label.to_owned()),
            )
            .when_some(icon, |d, path| {
                d.child(ui_icon(svg().path(path.to_owned()).size(px(theme::ICO_XS)).text_color(col(theme::MUTED)), &path))
            })
            .into_any_element();
    }
    if id.starts_with("layers:item:") || id.starts_with("comments:board:") {
        let is_layer = id.starts_with("layers:item:");
        let event_id = id.to_owned();
        let panel = ctx.panel;
        let fg = if selected { theme::ACCENT } else { theme::INK };
        let ico_fg = if selected { theme::ACCENT } else { theme::MUTED };
        let mut row = style_text(
            div(),
            if selected {
                theme::TYPE_CONTROL_STRONG
            } else if is_layer {
                theme::TYPE_CONTROL_BODY
            } else {
                theme::TYPE_CONTROL
            },
        )
        .id(SharedString::from(format!("ui-btn-{id}")))
        .when(is_layer, |d| d.flex_1().min_w_0().h_full())
        .when(!is_layer, |d| {
            d.w_full()
                .h(px(theme::CTL_H))
                .pl(px(theme::SPACE_9))
                .pr(px(theme::SPACE_9))
                .rounded(px(theme::R_XS))
                .border_1()
                .when(selected, |d| d.bg(col(theme::ACCENT_SOFT)).border_color(col(theme::ACCENT_BORDER)))
                .when(!selected, |d| d.hover(|h| h.bg(col(theme::ISLAND_RAISED)).text_color(col(theme::INK_STRONG))))
        })
        .text_color(col(fg))
        .flex()
        .items_center()
        .gap(px(if is_layer { theme::SPACE_9 } else { theme::SPACE_8 }))
        .cursor_pointer()
        .active(|d| d.opacity(theme::OPACITY_PRESSED))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
            let value = if e.click_count() >= 2 { Value::DoubleClick } else { Value::Click };
            this.dispatch_event(Event::Ui(panel, event_id.clone(), value), window, cx);
        }));
        if let Some(path) = icon {
            row = row.child(
                ui_icon(svg().path(path.to_owned()).size(px(theme::ICO_SM)).flex_shrink_0().text_color(col(ico_fg)), &path),
            );
        }
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(highlighted_label(label, highlight)),
        );
        if let Some(sc) = shortcut
            && !sc.is_empty()
        {
            row = row.child(
                style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                    .px(px(theme::SPACE_6))
                    .rounded(px(theme::R_PILL))
                    .bg(col(theme::ISLAND_RAISED))
                    .text_color(col(theme::MUTED))
                    .child(sc.to_owned()),
            );
        }
        return row.into_any_element();
    }
    let is_menubar_top = !ctx.in_menu && id.starts_with("menu:top:");
    let is_ctl_pill = !ctx.in_menu && matches!(id, "sel:alt" | "sel:raw-size");
    let is_prop_full = !ctx.in_menu
        && (ctx.panel == Panel::Properties
            || id.starts_with("sel:line:")
            || id.starts_with("dock:shape:")
            || matches!(id, "dock:rectangle" | "dock:ellipse"));
    let is_submenu = ctx.in_menu && shortcut == Some(">");
    let row_active = selected && (!ctx.in_menu || is_submenu) && checkbox.is_none();
    // The table's row and column menus have no check marks, so their rows start at the edge (20-table.html).
    // Text-only rows in the right-click and main menus sit flush left (owner 02/12); ticks and checkboxes go right.
    let flush_menu = matches!(ctx.panel, Panel::ContextMenu | Panel::MainMenu | Panel::Selection | Panel::Library);
    let has_left_gutter = ctx.in_menu
        && !flush_menu
        && ctx.panel != Panel::Table
        && icon.is_none()
        && swatch.is_none()
        && checkbox.is_none();
    let icon_color = if danger {
        theme::DANGER
    } else if row_active {
        theme::ACCENT
    } else if ctx.in_toolbar || (ctx.in_menu && ctx.panel == Panel::Selection) {
        theme::TOOLBAR_INK
    } else {
        theme::MUTED
    };
    let text_color = if danger {
        theme::DANGER
    } else if row_active {
        theme::ACCENT
    } else if ctx.in_toolbar || (ctx.in_menu && ctx.panel == Panel::Selection) {
        theme::TOOLBAR_INK
    } else if ctx.in_menu || is_ctl_pill {
        theme::INK
    } else {
        theme::INK_STRONG
    };
    let event_id = id.to_owned();
    let panel = ctx.panel;
    let tip_text = label.to_owned();
    let tip_sc = shortcut.filter(|s| !s.is_empty()).map(SharedString::from);
    let ts = if !ctx.in_menu && id == "sel:raw-size" {
        theme::TYPE_MONO_MEDIUM
    } else if is_ctl_pill {
        theme::TYPE_CAPTION_MEDIUM
    } else if row_active && !danger && !ctx.in_menu && !ctx.in_row {
        theme::TYPE_CONTROL_STRONG
    } else {
        theme::TYPE_CONTROL
    };
    let mut el = style_text(div(), ts)
        .id(SharedString::from(format!("ui-btn-{id}")))
        .flex()
        .items_center()
        .when(checkbox.is_none(), |d| d.whitespace_nowrap())
        .text_color(col(text_color))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if !tip_text.is_empty() && !ctx.in_menu && !is_menubar_top {
        let tip = match id {
            "sel:alt" => ref_core::i18n::tr(ref_core::panels::selection::ALT_TOOLTIP).into_owned(),
            "sel:raw-size" => ref_core::i18n::tr(ref_core::panels::selection::RAW_SIZE_TOOLTIP).into_owned(),
            _ => tip_text,
        };
        el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), tip_sc.clone(), cx));
    }
    if ctx.in_menu {
        el = el
            .w_full()
            .when(checkbox.is_none(), |d| d.h(px(theme::CTL_SM)))
            .when(checkbox.is_some(), |d| d.min_h(px(theme::CTL_SM)).py(px(theme::SPACE_4)))
            .px(px(theme::SPACE_9))
            .rounded(px(theme::R_XS))
            .gap(px(theme::SPACE_8));
        if disabled {
            el = el.opacity(theme::OPACITY_DISABLED).cursor_default();
        } else {
            el = el
                .cursor_pointer()
                .when(row_active && !danger, |d| {
                    d.bg(col(theme::ACCENT_SOFT)).hover(|d| d.bg(col(theme::ACCENT_SOFT_HOVER)))
                })
                .when(!row_active && !danger, |d| {
                    let hover_bg = if panel == Panel::Selection { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_HOVER };
                    let hover_fg = if panel == Panel::Selection { theme::TOOLBAR_INK } else { theme::INK_STRONG };
                    d.hover(move |d| d.bg(col(hover_bg)).text_color(col(hover_fg)))
                })
                .when(danger, |d| d.hover(|d| d.bg(col(theme::DANGER_BG))))
                .active(|d| d.opacity(theme::OPACITY_PRESSED));
            // Menus cascade like PureRef: hovering a `>` row opens its submenu at once (a click does the
            // same and never closes it); hovering a plain row closes every deeper column.
            let hover_id = match (panel, is_submenu) {
                (Panel::ContextMenu | Panel::MainMenu | Panel::Selection, true) => Some(event_id.clone()),
                (Panel::ContextMenu, false) => Some(format!("ctx:hover:{event_id}")),
                (Panel::MainMenu, false) => Some(format!("menu:hover:{event_id}")),
                (Panel::Selection, false) => Some(format!("sel:more:hover:{event_id}")),
                _ => None,
            };
            if let Some(hover_id) = hover_id {
                el = el.on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                    if *hovered {
                        this.dispatch_event(Event::Ui(panel, hover_id.clone(), Value::Click), window, cx);
                    }
                }));
            }
            el = el.on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
        }
        if is_submenu && panel == Panel::ContextMenu {
            let row_key = id.to_owned();
            el = el.relative().child(
                canvas(
                    move |bounds, window, _| {
                        record_ctx_rect(
                            row_key.clone(),
                            [
                                f32::from(bounds.origin.x),
                                f32::from(bounds.origin.y),
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            ],
                            window,
                        );
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
        }
    } else if is_menubar_top {
        // Remember where this title sits so its dropdown opens right under it (`menubar_title_x`).
        let title_id = id.to_owned();
        el = el
            .relative()
            .child(
                canvas(
                    move |bounds, window, _| {
                        let x = f32::from(bounds.origin.x);
                        let changed = MENUBAR_TITLE_X.with(|m| m.borrow_mut().insert(title_id.clone(), x) != Some(x));
                        if changed {
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .h(px(theme::CTL_H))
            .px(px(theme::SPACE_11))
            .rounded(px(theme::R_SM))
            .justify_center()
            .flex_shrink_0()
            .border_1()
            .when(selected, |d| {
                d.bg(col(theme::ACCENT_SOFT))
                    .border_color(col(theme::ACCENT_BORDER))
                    .text_color(col(theme::ACCENT))
            })
            .when(!selected, |d| {
                d.text_color(col(theme::INK))
                    .hover(|d| d.bg(col(theme::ISLAND_RAISED)).text_color(col(theme::INK_STRONG)))
            })
            .cursor_pointer()
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
    } else {
        let border_color = if danger {
            theme::DANGER_BORDER
        } else if selected {
            theme::ACCENT_BORDER
        } else if ctx.in_toolbar {
            theme::TOOLBAR_CTL_LINE
        } else {
            theme::LINE
        };
        let idle_bg = if ctx.in_toolbar { theme::TOOLBAR_CTL_BG } else { theme::ISLAND_RAISED };
        let hover_bg = if ctx.in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_HOVER };
        let hover_border = if ctx.in_toolbar { theme::TOOLBAR_LINE } else { theme::LINE_STRONG };
        el = el
            .when(is_prop_full, |d| d.w_full())
            .h(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_H } else { theme::CTL_H }))
            .px(px(if is_ctl_pill { theme::SPACE_9 } else if ctx.in_toolbar { theme::SPACE_8 } else { theme::SPACE_12 }))
            .rounded(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
            .gap(px(if is_ctl_pill { theme::SPACE_5 } else { theme::SPACE_6 }))
            .justify_center()
            .flex_shrink_0()
            .border_1()
            .border_color(col(border_color));
        if disabled {
            el = el.bg(col(idle_bg)).opacity(theme::OPACITY_DISABLED).cursor_default();
        } else {
            el = el
                .cursor_pointer()
                .when(danger, |d| d.bg(col(theme::DANGER_BG)).hover(|d| d.opacity(theme::OPACITY_PRESSED)))
                .when(selected && !danger, |d| {
                    d.bg(col(theme::ACCENT_SOFT)).hover(|d| d.bg(col(theme::ACCENT_SOFT_HOVER)))
                })
                .when(!selected && !danger, |d| {
                    d.bg(col(idle_bg))
                        .hover(move |d| d.bg(col(hover_bg)).border_color(col(hover_border)))
                })
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
                }));
        }
    }
    if let Some(on) = checkbox
        && !flush_menu
    {
        el = el.child(render_menu_checkbox(on));
    }
    if let Some(colour) = swatch {
        el = el.child(
            div()
                .size(px(theme::SWATCH_INLINE))
                .rounded(px(theme::R_SWATCH))
                .flex_shrink_0()
                .bg(raw_col(frame::color(colour)))
                .border_1()
                .border_color(col(theme::SWATCH_BORDER)),
        );
    } else if let Some(path) = icon {
        el = el.child(
            spin_icon(is_spinner(&path), svg()
                .path(path.to_owned())
                .size(px(theme::ICO_SM))
                .flex_shrink_0()
                .text_color(col(icon_color))),
        );
    } else if has_left_gutter {
        let mut slot = div()
            .w(px(theme::ICO_SM))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0();
        if selected && !is_submenu && !danger {
            slot = slot.child(
                svg()
                    .path("check.svg")
                    .size(px(theme::ICO_XS))
                    .text_color(col(theme::ACCENT)),
            );
        }
        el = el.child(slot);
    }
    if ctx.in_menu {
        el = el.child(
            div()
                .flex_1()
                .min_w_0()
                .when(checkbox.is_none(), |d| d.overflow_hidden().text_ellipsis().whitespace_nowrap())
                .child(label.to_owned()),
        );
        if is_submenu {
            el = el.child(
                svg()
                    .path("chevron-right.svg")
                    .size(px(theme::ICO_XS))
                    .flex_shrink_0()
                    .text_color(col(if selected { theme::ACCENT } else { theme::SUBTLE })),
            );
        } else {
            if selected && !danger && !has_left_gutter && checkbox.is_none() {
                el = el.child(
                    svg()
                        .path("check.svg")
                        .size(px(theme::ICO_XS))
                        .flex_shrink_0()
                        .text_color(col(theme::ACCENT)),
                );
            }
            if let Some(sc) = shortcut
                && !sc.is_empty()
            {
                el = el.child(render_menu_kbd(sc));
            }
            if let Some(on) = checkbox
                && flush_menu
            {
                el = el.child(render_menu_checkbox(on));
            }
        }
    } else {
        el = el.child(
        div()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(label.to_owned()),
    );
        if let Some(sc) = shortcut
            && !sc.is_empty()
        {
            el = el.child(render_kbd_chip(sc, false));
        }
    }
    el.into_any_element()
}

/// Stroke colour sent by the core (`#rrggbb`), or the theme ink when empty.
fn stroke_preview_color(color: &str) -> Rgba {
    if color.is_empty() {
        raw_col(theme::INK_STRONG)
    } else {
        raw_col(frame::color(color))
    }
}

/// Paint the core-expanded stroke geometry; rows and the trigger share this.
fn stroke_preview_canvas(
    length: f32,
    height: f32,
    width: f32,
    paths: &[Vec<[f32; 2]>],
    dots: &[[f32; 3]],
    color: &str,
) -> AnyElement {
    let line = width.max(1.);
    let ink = stroke_preview_color(color);
    let (paths, dots) = (paths.to_vec(), dots.to_vec());
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            for points in &paths {
                if points.len() < 2 {
                    continue;
                }
                let mut pb = PathBuilder::stroke(px(line));
                pb.move_to(point(px(ox + points[0][0]), px(oy + points[0][1])));
                for p in &points[1..] {
                    pb.line_to(point(px(ox + p[0]), px(oy + p[1])));
                }
                if let Ok(path) = pb.build() {
                    window.paint_path(path, ink);
                }
            }
            for &[cx0, cy0, r] in &dots {
                if r <= 0. {
                    continue;
                }
                let mut pb = PathBuilder::fill();
                for step in 0..=12 {
                    let a = std::f32::consts::TAU * step as f32 / 12.;
                    let p = point(px(ox + cx0 + r * a.cos()), px(oy + cy0 + r * a.sin()));
                    if step == 0 { pb.move_to(p); } else { pb.line_to(p); }
                }
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, ink);
                }
            }
        },
    )
    .w(px(length))
    .h(px(height))
    .flex_shrink_0()
    .into_any_element()
}

/// Paint one [[Widget::StrokeRow]]: a stroke preview, a name/value, and a fixed check column.
#[allow(clippy::too_many_arguments)]
fn render_stroke_row(
    id: &str,
    label: &str,
    text: &str,
    value: &str,
    width: f32,
    length: f32,
    paths: &[Vec<[f32; 2]>],
    dots: &[[f32; 3]],
    height: f32,
    color: &str,
    selected: bool,
    disabled: bool,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let event_id = id.to_owned();
    let tip = label.to_owned();
    let preview = stroke_preview_canvas(length, height, width, paths, dots, color);
    let mut el = div()
        .id(SharedString::from(format!("ui-stroke-row-{id}")))
        .w_full()
        .h(px(height))
        .px(px(theme::SPACE_8))
        .rounded(px(theme::R_SM))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_8))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if !tip.is_empty() {
        el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
    }
    if disabled {
        el = el.opacity(theme::OPACITY_DISABLED).cursor_default();
    } else {
        el = el
            .cursor_pointer()
            .when(selected, |d| d.bg(col(theme::ACCENT_SOFT)).hover(|d| d.bg(col(theme::ACCENT_SOFT_HOVER))))
            .when(!selected, |d| d.hover(|d| d.bg(col(theme::ISLAND_HOVER))))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
    }
    el.child(preview)
        .child(
            style_text(div(), theme::TYPE_CONTROL_BODY)
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(col(theme::INK_STRONG))
                .child(text.to_owned()),
        )
        .when(!value.is_empty(), |d| {
            d.child(
                style_tnum(div(), theme::TYPE_CAPTION)
                    .whitespace_nowrap()
                    .text_color(col(theme::INK))
                    .child(value.to_owned()),
            )
        })
        .child(
            div()
                .w(px(theme::ICO_SM))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |d| d.child(svg().path("check.svg").size(px(theme::ICO_SM)).text_color(col(theme::ACCENT)))),
        )
        .into_any_element()
}

/// The square checkbox of a menu checkbox row: filled accent with a tick when `on`, an empty outline when off.
fn render_menu_checkbox(on: bool) -> Div {
    div()
        .size(px(theme::ICO_SM + 2.0))
        .flex_shrink_0()
        .rounded(px(theme::R_XS / 2.0))
        .border_1()
        .flex()
        .items_center()
        .justify_center()
        .when(on, |d| {
            d.bg(col(theme::ACCENT))
                .border_color(col(theme::ACCENT))
                .child(svg().path("check.svg").size(px(theme::ICO_XS)).text_color(col(theme::ACCENT_INK)))
        })
        .when(!on, |d| d.border_color(col(theme::LINE_STRONG)))
}

/// Width of a menu that holds checkbox rows: the longest label (estimated at 0.56 em per glyph) plus the
/// checkbox, paddings and shortcut gutter, between the normal menu width and `CHECK_MENU_MAX_W`.
fn checkbox_menu_width(labels: impl Iterator<Item = usize>, base: f32) -> f32 {
    let em = theme::TYPE_CONTROL.size;
    let longest = labels.max().unwrap_or(0) as f32;
    let chrome = 2.0 * theme::SPACE_5 + 2.0 * theme::SPACE_9 + theme::ICO_SM + 2.0 + theme::SPACE_8 + 4.0;
    (longest * em * 0.56 + chrome).clamp(base, CHECK_MENU_MAX_W.max(base))
}

/// Widest a checkbox menu grows before its labels wrap.
const CHECK_MENU_MAX_W: f32 = 420.0;

/// Paint one [[Widget::StrokeButton]]: the toolbar line trigger with the current value.
#[allow(clippy::too_many_arguments)]
fn render_stroke_button(
    id: &str,
    label: &str,
    text: &str,
    width: f32,
    length: f32,
    paths: &[Vec<[f32; 2]>],
    dots: &[[f32; 3]],
    height: f32,
    color: &str,
    arrow: &str,
    selected: bool,
    disabled: bool,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let event_id = id.to_owned();
    let tip = label.to_owned();
    let preview = stroke_preview_canvas(length, height, width, paths, dots, color);
    let mut el = style_text(div(), theme::TYPE_CONTROL)
        .id(SharedString::from(format!("ui-stroke-btn-{id}")))
        .h(px(height))
        .px(px(theme::SPACE_8))
        .rounded(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
        .border_1()
        .when(selected, |d| {
            d.bg(col(theme::ACCENT_SOFT))
                .border_color(col(theme::ACCENT_BORDER))
                .hover(|d| d.bg(col(theme::ACCENT_SOFT_HOVER)))
        })
        .when(!selected, |d| {
            let bg = if ctx.in_toolbar { theme::TOOLBAR_CTL_BG } else { 0 };
            let hover_bg = if ctx.in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_RAISED };
            let border = if ctx.in_toolbar { theme::TOOLBAR_CTL_LINE } else { theme::LINE };
            let hover_border = if ctx.in_toolbar { theme::TOOLBAR_LINE } else { theme::LINE_STRONG };
            d.when(ctx.in_toolbar, |d| d.bg(col(bg)))
                .border_color(col(border))
                .hover(move |d| d.bg(col(hover_bg)).border_color(col(hover_border)))
        })
        .flex()
        .items_center()
        .gap(px(theme::SPACE_8))
        .whitespace_nowrap()
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if !tip.is_empty() {
        el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
    }
    if disabled {
        el = el.opacity(theme::OPACITY_DISABLED).cursor_default();
    } else {
        el = el.cursor_pointer().active(|d| d.opacity(theme::OPACITY_PRESSED)).on_click(
            cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }),
        );
    }
    el.child(preview)
        .child(
            // Fixed slot (like the web's tabular-nums min-width): a new width never resizes the bar.
            div()
                .min_w(px(theme::STROKE_VALUE_W))
                .font_features(tabular_nums())
                .text_color(col(if ctx.in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG }))
                .child(text.to_owned()),
        )
        .when(!arrow.is_empty(), |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                    .min_w(px(theme::STROKE_ARROW_W))
                    .flex()
                    .justify_center()
                    .text_color(col(if ctx.in_toolbar { theme::TOOLBAR_INK_SUBTLE } else { theme::MUTED }))
                    .child(arrow.to_owned()),
            )
        })
        .into_any_element()
}

/// Paint the inner face of a [`Widget::SwatchButton`]: either a filled rounded square (`Fill`) or
/// an `"A"` glyph with a colour underline bar (`Text`).
fn render_swatch_face(swatch: &str, style: SwatchStyle) -> AnyElement {
    match style {
        SwatchStyle::Fill => {
            if swatch.is_empty() {
                checker_box(theme::SPACE_18, theme::R_CHIP).into_any_element()
            } else {
                div()
                    .size(px(theme::SPACE_18))
                    .rounded(px(theme::R_CHIP))
                    .bg(raw_col(frame::color(swatch)))
                    .border_1()
                    .border_color(col(theme::SWATCH_BORDER))
                    .into_any_element()
            }
        }
        SwatchStyle::Text => {
            let bar = if swatch.is_empty() {
                div()
                    .w(px(theme::SPACE_16))
                    .h(px(theme::SPACE_3))
                    .rounded(px(theme::SPACE_2))
                    .overflow_hidden()
                    .flex()
                    .border_1()
                    .border_color(col(theme::LINE))
                    .flex_shrink_0()
                    .child(div().flex_1().h_full().bg(col(theme::SUBTLE)))
                    .child(div().flex_1().h_full().bg(col(theme::INK)))
                    .child(div().flex_1().h_full().bg(col(theme::SUBTLE)))
                    .child(div().flex_1().h_full().bg(col(theme::INK)))
                    .into_any_element()
            } else {
                div()
                    .w(px(theme::SPACE_16))
                    .h(px(theme::SPACE_3))
                    .rounded(px(theme::SPACE_2))
                    .bg(raw_col(frame::color(swatch)))
                    .border_1()
                    .border_color(col(theme::SWATCH_BORDER))
                    .flex_shrink_0()
                    .into_any_element()
            };
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_1))
                .child(
                    style_text(div(), theme::TYPE_CONTROL_STRONG)
                        .line_height(px(theme::SPACE_14))
                        .text_color(col(theme::TOOLBAR_INK))
                        .child("A"),
                )
                .child(bar)
                .into_any_element()
        }
    }
}

/// Paint one [[Widget::SwatchButton]]: the colour chip only, never the hex text.
fn render_swatch_button(
    id: &str,
    label: &str,
    swatch: &str,
    style: SwatchStyle,
    selected: bool,
    disabled: bool,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let event_id = id.to_owned();
    let tip = label.to_owned();
    let chip = render_swatch_face(swatch, style);
    let mut el = div()
        .id(SharedString::from(format!("ui-swatch-{id}")))
        .size(px(theme::TOOLBAR_CTL_H))
        .rounded(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
        .border_1()
        .when(selected, |d| {
            d.bg(col(theme::ACCENT_SOFT))
                .border_color(col(theme::ACCENT_BORDER))
                .hover(|d| d.bg(col(theme::ACCENT_SOFT_HOVER)))
        })
        .when(!selected, |d| {
            if ctx.in_toolbar {
                d.hover(|d| d.bg(col(theme::TOOLBAR_CTL_HOVER_BG)).border_color(col(theme::TOOLBAR_CTL_LINE)))
            } else {
                d.border_color(col(theme::LINE))
                    .hover(|d| d.bg(col(theme::ISLAND_RAISED)).border_color(col(theme::LINE_STRONG)))
            }
        })
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if !tip.is_empty() {
        el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
    }
    if disabled {
        el = el.opacity(theme::OPACITY_DISABLED).cursor_default();
    } else {
        el = el.cursor_pointer().active(|d| d.opacity(theme::OPACITY_PRESSED)).on_click(
            cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }),
        );
    }
    el.child(chip).into_any_element()
}

/// The variant tiles in `dock:shapes:grid`, `dock:select:grid`, `dock:draw:grid` and `dock:sticker:grid` are 36 px
/// Preview-style tiles with 20 px icons or sticker artwork.
fn is_dock_palette_tile(panel: Panel, id: &str) -> bool {
    panel == Panel::Dock && ref_core::panels::dock::is_palette_tile(id)
}

/// Paint one [[Widget::DragHandle]]: the grip on a floating bar's left edge. Press and drag moves the bar
/// (the shell reports the new top-left as `Value::Point`), double-click resets it; the press never reaches the canvas.
fn render_drag_handle(id: &str, tooltip: &str, dragging: bool, ctx: RenderCtx, cx: &mut Context<Studio>) -> AnyElement {
    let panel = ctx.panel;
    let event_id = id.to_owned();
    let tip = tooltip.to_owned();
    let mut el = div()
        .id(SharedString::from(format!("ui-drag-handle-{id}")))
        .w(px(if ctx.in_toolbar { theme::TOOLBAR_GRIP_W } else { theme::BAR_GRIP_W }))
        .h(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_H } else { theme::CTL_H }))
        .rounded(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .cursor(if dragging {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        })
        .hover(|d| d.bg(col(if ctx.in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_RAISED })))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                if e.click_count >= 2 {
                    this.shell_ui.dragging_bar = None;
                    this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::DoubleClick), window, cx);
                    return;
                }
                this.shell_ui.dragging_bar = Some(shell::BarDrag {
                    start_mouse: [f32::from(e.position.x), f32::from(e.position.y)],
                    start_bar: [this.selection_ui.bar_x, this.selection_ui.bar_y],
                    kind: ref_core::bars::selection_panel_kind(&this.core).unwrap_or(ref_core::bars::BarKind::ToolOptions),
                });
            }),
        );
    if !tip.is_empty() {
        el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
    }
    el.child(
        svg()
            .path("grip-horizontal.svg")
            .size(px(theme::ICO_SM))
            .text_color(col(if ctx.in_toolbar { theme::TOOLBAR_INK_SUBTLE } else { theme::MUTED })),
    )
    .into_any_element()
}

/// A panel icon; the busy `spinner.svg` (checking, downloading, verifying, restarting, progress
/// toasts) turns continuously instead of standing still.
fn ui_icon(icon: Svg, path: impl AsRef<str>) -> AnyElement {
    spin_icon(is_spinner(path), icon)
}

/// The busy spinner (`spinner.svg`) turns once every 900 ms wherever an icon shows it.
fn is_spinner(path: impl AsRef<str>) -> bool {
    path.as_ref() == "spinner.svg"
}

fn spin_icon(spin: bool, icon: Svg) -> AnyElement {
    if !spin {
        return icon.into_any_element();
    }
    icon.with_animation(
        "ui-icon-spin",
        Animation::new(std::time::Duration::from_millis(900)).repeat(),
        |icon, delta| icon.with_transformation(Transformation::rotate(percentage(delta))),
    )
    .into_any_element()
}

fn render_icon_button(
    id: &str,
    icon: &str,
    tooltip: &str,
    selected: bool,
    disabled: bool,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let is_palette_tile = is_dock_palette_tile(panel, id);
    let sticker = ref_core::sticker::from_icon(icon);
    if id == "overlay:drag" {
        let event_id = id.to_owned();
        let tip = tooltip.to_owned();
        let mut el = div()
            .id("ui-icon-overlay-drag")
            .w(px(28.0))
            .h(px(theme::CTL_H))
            .rounded(px(theme::R_SM))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .cursor(CursorStyle::OpenHand)
            .hover(|d| d.bg(col(theme::ISLAND_RAISED)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
                }),
            );
        if !tip.is_empty() {
            el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
        }
        return el
            .child(ui_icon(svg().path(icon.to_owned()).size(px(theme::ICO_SM)).text_color(col(theme::MUTED)), &icon))
            .into_any_element();
    }
    if matches!(id, "slideshow:prev" | "slideshow:next") {
        let event_id = id.to_owned();
        let tip = tooltip.to_owned();
        let mut el = div()
            .id(SharedString::from(format!("ui-icon-{id}")))
            .size(px(42.0))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_QUIET_BG))
            .border_1()
            .border_color(col(theme::LINE))
            .shadow(shadows(&theme::SHADOW_ISLAND))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .cursor_pointer()
            .block_mouse_except_scroll()
            .hover(|d| d.bg(col(theme::ISLAND_SOLID)).border_color(col(theme::LINE_STRONG)))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
        if !tip.is_empty() {
            el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
        }
        return el
            .child(ui_icon(svg().path(icon.to_owned()).size(px(theme::ICO)).text_color(col(theme::INK)), &icon))
            .into_any_element();
    }
    if id.starts_with("recent:") && id.ends_with(":pin") {
        let event_id = id.to_owned();
        let tip = tooltip.to_owned();
        let mut el = div()
            .id(SharedString::from(format!("ui-icon-{id}")))
            .size(px(theme::BADGE_H))
            .rounded(px(theme::R_PILL))
            .when(selected, |d| d.bg(col(theme::ISLAND_RAISED)))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .cursor_pointer()
            .hover(|d| d.bg(col(theme::ISLAND_RAISED)))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
        if !tip.is_empty() {
            el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
        }
        let fg = if selected { theme::INK_STRONG } else { theme::SUBTLE };
        return el
            .child(ui_icon(svg().path(icon.to_owned()).size(px(theme::ICO_XS)).text_color(col(fg)), &icon))
            .into_any_element();
    }
    if panel == Panel::Layers && id.starts_with("layers:toggle:") {
        let event_id = id.to_owned();
        let tip = tooltip.to_owned();
        let mut el = div()
            .id(SharedString::from(format!("ui-icon-{id}")))
            .w(px(theme::SPACE_18))
            .h(px(theme::AVATAR_SM))
            .rounded(px(theme::R_CHIP))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .cursor_pointer()
            .hover(|h| h.bg(col(theme::ISLAND_HOVER)))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
        if !tip.is_empty() {
            el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
        }
        return el
            .child(ui_icon(svg().path(icon.to_owned()).size(px(theme::ICO_XS)).text_color(col(theme::MUTED)), &icon))
            .into_any_element();
    }
    if panel == Panel::Layers
        && (id.starts_with("layers:lock:")
            || id.starts_with("layers:vis:")
            || id.starts_with("layers:rename-btn:")
            || id.starts_with("layers:page-up:")
            || id.starts_with("layers:page-down:")
            || id.starts_with("layers:delete-page:")
            || id.starts_with("layers:delete:"))
    {
        let event_id = id.to_owned();
        let tip = tooltip.to_owned();
        let is_del = id.starts_with("layers:delete-page:") || id.starts_with("layers:delete:");
        let fg = if is_del {
            theme::DANGER
        } else if selected {
            theme::INK
        } else {
            theme::SUBTLE
        };
        let mut el = div()
            .id(SharedString::from(format!("ui-icon-{id}")))
            .size(px(theme::AVATAR_SM))
            .rounded(px(theme::R_CHIP))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .when(!selected && !disabled, |d| {
                d.opacity(0.65).hover(|h| h.opacity(1.0).bg(col(theme::ISLAND_HOVER)))
            })
            .when(selected && !disabled, |d| d.hover(|h| h.bg(col(theme::ISLAND_HOVER))))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if !tip.is_empty() {
            el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
        }
        if disabled {
            el = el.opacity(0.25).cursor_default();
        } else {
            el = el
                .cursor_pointer()
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
                }));
        }
        return el
            .child(ui_icon(svg().path(icon.to_owned()).size(px(theme::ICO_XS)).text_color(col(fg)), &icon))
            .into_any_element();
    }
    let is_react = ctx.in_menu && ctx.in_row;
    let is_pop_close = (id.starts_with("sel:color:") && id.ends_with(":close"))
        || id == "sel:highlight:close"
        || id == "sel:attach-link:close";
    let is_prop_align = id.starts_with("properties:align:");
    let is_prop_raised = is_prop_align
        || matches!(id, "properties:flip-h" | "properties:flip-v" | "properties:pixel-sharp");
    let is_slide_play = id == "slideshow:play";
    let icon_color = if selected {
        theme::ACCENT
    } else if is_react {
        theme::INK
    } else if ctx.in_toolbar {
        theme::TOOLBAR_INK
    } else {
        theme::MUTED
    };
    let icon_size = if is_palette_tile {
        theme::SHAPE_ICON
    } else if sticker.is_some() {
        // The dock trigger keeps the dock's glyph size; the selection bar's sticker row is one step larger.
        if panel == Panel::Selection { 20.0 } else { theme::ICO }
    } else if is_pop_close {
        theme::ICO_XS
    } else if is_react
        || is_slide_play
        || matches!(panel, Panel::Selection | Panel::Camera | Panel::Player | Panel::Properties)
        || matches!(id, "pages:add" | "overlay:top")
    {
        theme::ICO_SM
    } else {
        theme::ICO
    };
    let event_id = id.to_owned();
    let tip = tooltip.to_owned();
    let mut el = div()
        .id(SharedString::from(format!("ui-icon-{id}")))
        .when(is_react, |d| {
            d.w_full()
                .h(px(theme::CTL_H))
                .rounded(px(theme::R_XS))
                .bg(col(theme::ISLAND_RAISED))
                .border_1()
                .border_color(col(theme::LINE_SOFT))
        })
        .when(!is_react && is_prop_align, |d| {
            d.w_full()
                .h(px(theme::CTL_H))
                .rounded(px(theme::R_SM))
                .border_1()
                .when(selected, |d| d.bg(col(theme::ACCENT_SOFT)).border_color(col(theme::ACCENT_BORDER)))
                .when(!selected, |d| d.bg(col(theme::ISLAND_RAISED)).border_color(col(theme::LINE)))
        })
        .when(!is_react && !is_prop_align, |d| {
            let btn_size = if is_palette_tile {
                theme::SHAPE_TILE
            } else if is_pop_close {
                theme::AVATAR_SM
            } else if is_slide_play {
                theme::CTL_SM
            } else if ctx.in_toolbar {
                theme::TOOLBAR_CTL_H
            } else {
                theme::CTL_H
            };
            d.size(px(btn_size))
                .rounded(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
                .border_1()
                .when(selected, |d| d.border_color(col(theme::ACCENT_BORDER)))
                .when(!selected && is_prop_raised, |d| {
                    d.bg(col(theme::ISLAND_RAISED)).border_color(col(theme::LINE))
                })
        })
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if !tip.is_empty() {
        el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
    }
    if disabled {
        el = el.opacity(theme::OPACITY_DISABLED).cursor_default();
    } else {
        el = el
            .cursor_pointer()
            .when(selected, |d| {
                d.bg(col(theme::ACCENT_SOFT))
                    .hover(|d| d.bg(col(theme::ACCENT_SOFT_HOVER)))
                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
            })
            .when(!selected, |d| {
                let hover_bg = if ctx.in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_RAISED };
                let hover_border = if ctx.in_toolbar { theme::TOOLBAR_CTL_LINE } else { theme::LINE_STRONG };
                let hover_fg = if ctx.in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG };
                d.hover(move |d| {
                    d.bg(col(hover_bg))
                        .border_color(col(hover_border))
                        .text_color(col(hover_fg))
                })
                .active(|d| d.bg(col(theme::ACCENT_SOFT)).opacity(theme::OPACITY_PRESSED))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
    }
    // `.dot-neutral-badge`: an unread or open thread behind the button.
    let badge = id.ends_with(":unread");
    // `sticker:<key>` icons are reaction artwork the core draws from its own polylines, not an SVG asset.
    let art = match sticker {
        Some(key) => ui_custom::render_sticker(key, icon_size),
        None => ui_icon(svg().path(icon.to_owned()).size(px(icon_size)).text_color(col(icon_color)), &icon).into_any_element(),
    };
    el.relative()
        .child(art)
        .when(badge, |d| {
            d.child(div().absolute().top(px(5.)).right(px(5.)).size(px(5.5)).rounded_full()
                .bg(col(theme::INK)).opacity(0.78))
        })
        .into_any_element()
}

fn build_switch_track(value: bool) -> Div {
    let knob = div()
        .size(px(theme::SWITCH_KNOB))
        .rounded(px(theme::R_PILL))
        .bg(col(if value { theme::ACCENT_INK } else { theme::MUTED }));
    div()
        .w(px(theme::SWITCH_W))
        .h(px(theme::SWITCH_H))
        .p(px(theme::SPACE_2))
        .rounded(px(theme::R_PILL))
        .border_1()
        .border_color(col(if value { theme::ACCENT } else { theme::LINE_STRONG }))
        .bg(col(if value { theme::ACCENT } else { theme::ISLAND_RAISED }))
        .flex()
        .items_center()
        .flex_shrink_0()
        .when(value, |d| d.justify_end())
        .when(!value, |d| d.justify_start())
        .child(knob)
}

fn render_toggle_row(
    id: &str,
    label: &str,
    desc: Option<&str>,
    value: bool,
    disabled: bool,
    panel: Panel,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let event_id = id.to_owned();
    let next = !value;
    let track = build_switch_track(value);
    let mut row = div()
        .id(SharedString::from(format!("ui-toggle-{id}")))
        .w_full()
        .when(panel != Panel::Lan, |d| d.min_h(px(if panel == Panel::Settings { theme::SETTINGS_ROW_CONTENT_MIN_H } else { theme::SPACE_40 })))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::SPACE_16))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if disabled {
        row = row.opacity(theme::OPACITY_DISABLED).cursor_default();
    } else {
        row = row
            .cursor_pointer()
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Bool(next)), window, cx);
            }));
    }
    row.child(render_pref_copy(label, desc)).child(track).into_any_element()
}

fn render_toggle(
    id: &str,
    label: &str,
    value: bool,
    disabled: bool,
    panel: Panel,
    cx: &mut Context<Studio>,
) -> AnyElement {
    if panel == Panel::Settings {
        return render_toggle_row(id, label, None, value, disabled, panel, cx);
    }
    let is_flush = id.starts_with("comments:highlight:") || id.starts_with("properties:mode:");
    let is_line_shadow = id == "sel:line:shadow";
    let event_id = id.to_owned();
    let next = !value;
    let track = build_switch_track(value);
    let mut row = div()
        .id(SharedString::from(format!("ui-toggle-{id}")))
        .w_full()
        .min_h(px(if is_flush {
            theme::AVATAR_SM
        } else if is_line_shadow {
            theme::LINE_ROW_H
        } else {
            theme::CTL_H
        }))
        .when(!is_flush, |d| {
            d.px(px(if is_line_shadow { theme::SPACE_8 } else { theme::SPACE_6 }))
                .rounded(px(theme::R_SM))
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::SPACE_12))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if disabled {
        row = row.opacity(theme::OPACITY_DISABLED).cursor_default();
    } else {
        row = row
            .cursor_pointer()
            .when(!is_flush, |d| d.hover(|d| d.bg(col(theme::ISLAND_RAISED))))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Bool(next)), window, cx);
            }));
    }
    row.child(
        style_text(div(), theme::TYPE_CONTROL_BODY)
            .text_color(col(theme::INK))
            .child(label.to_owned()),
    )
    .child(track)
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_field(
    studio: &mut Studio,
    id: &str,
    label: &str,
    value: &str,
    placeholder: &str,
    max_len: usize,
    error: &str,
    disabled: bool,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    if ctx.panel == Panel::Table {
        if id == "table:title" || id.starts_with("table:title:") {
            let shown = if value.trim().is_empty() { placeholder } else { value };
            if disabled {
                return style_text(div(), theme::TYPE_PANEL_HEAD)
                    .flex_1()
                    .min_w_0()
                    .text_color(col(theme::INK_STRONG))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(shown.to_owned())
                    .into_any_element();
            }
            let state = ensure_input(studio, id, id, ctx.panel, value, placeholder, max_len, true, false, window, cx);
            let focused = state.read(cx).focus_handle(cx).is_focused(window);
            return style_text(div(), theme::TYPE_PANEL_HEAD)
                .flex_1()
                .min_w_0()
                .h(px(theme::CTL_SM))
                .px(px(theme::SPACE_4))
                .rounded(px(theme::R_XS))
                .when(focused, |d| {
                    d.bg(col(theme::WELL_BG)).border_1().border_color(col(theme::ACCENT))
                })
                .flex()
                .items_center()
                .text_color(col(theme::INK_STRONG))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div().flex_1().min_w_0().child(
                        style_input(Input::new(&state), theme::TYPE_PANEL_HEAD, theme::INK_STRONG)
                            .px(px(theme::SPACE_4)),
                    ),
                )
                .into_any_element();
        }
    }
    if ctx.panel == Panel::Properties
        && (matches!(
            id,
            "properties:x" | "properties:y" | "properties:width" | "properties:height" | "properties:stroke-width"
        ) || id.starts_with("properties:crop:"))
    {
        let prefix = if id == "properties:stroke-width" { "px" } else { label };
        if disabled {
            return div()
                .w_full()
                .h(px(theme::CTL_H))
                .px(px(7.0))
                .rounded(px(theme::R_SM))
                .bg(col(theme::WELL_BG))
                .border_1()
                .border_color(col(theme::LINE))
                .opacity(theme::OPACITY_DISABLED)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_4))
                .child(
                    style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                        .text_color(col(theme::SUBTLE))
                        .child(prefix.to_owned()),
                )
                .child(
                    style_text(div(), theme::TYPE_MONO_MEDIUM)
                        .text_color(col(theme::INK_STRONG))
                        .child(value.to_owned()),
                )
                .into_any_element();
        }
        let state = ensure_input(studio, id, id, ctx.panel, value, placeholder, max_len, true, false, window, cx);
        let focused = state.read(cx).focus_handle(cx).is_focused(window);
        return div()
            .w_full()
            .h(px(theme::CTL_H))
            .px(px(7.0))
            .rounded(px(theme::R_SM))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(if focused { theme::ACCENT } else { theme::LINE }))
            .when(focused, |d| d.shadow(focus_ring_shadow()))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_4))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                    .text_color(col(theme::SUBTLE))
                    .flex_shrink_0()
                    .child(prefix.to_owned()),
            )
            .child(
                style_text(div(), theme::TYPE_MONO_MEDIUM)
                    .flex_1()
                    .min_w_0()
                    .text_color(col(theme::INK_STRONG))
                    .child(style_input(Input::new(&state), theme::TYPE_MONO_MEDIUM, theme::INK_STRONG).px_0()
                        // `.num-cell` puts the value at the right edge.
                        .text_align(gpui_kit::TextAlign::Right)),
            )
            .into_any_element();
    }
    if id.starts_with("comments:draft:")
        || id.starts_with("comments:edit-draft:")
        || id.starts_with("comments:reply-draft:")
        || id.starts_with("comments:reply-edit-draft:")
    {
        let panel = ctx.panel;
        let field_min_h = if id.starts_with("comments:draft:") { 64.0 } else { theme::COMMENT_INLINE_FIELD_H };
        if disabled {
            return style_text(div(), theme::TYPE_CONTROL_BODY)
                .w_full()
                .min_h(px(field_min_h))
                .px(px(theme::SPACE_10))
                .py(px(theme::SPACE_8))
                .rounded(px(theme::R_SM))
                .bg(col(theme::WELL_BG))
                .border_1()
                .border_color(col(theme::LINE))
                .opacity(theme::OPACITY_DISABLED)
                .text_color(col(theme::SUBTLE))
                .child(placeholder.to_owned())
                .into_any_element();
        }
        let state = ensure_input(studio, id, id, ctx.panel, value, placeholder, max_len, false, true, window, cx);
        let focused = state.read(cx).focus_handle(cx).is_focused(window);
        let state_for_key = state.clone();
        let state_for_mouse = state.clone();
        let draft_id = id.to_owned();
        return style_text(div(), theme::TYPE_CONTROL_BODY)
            .w_full()
            .min_h(px(field_min_h))
            .px(px(theme::SPACE_8))
            .py(px(theme::SPACE_6))
            .rounded(px(theme::R_SM))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(if focused { theme::ACCENT } else { theme::LINE }))
            .when(focused, |d| d.shadow(focus_ring_shadow()))
            .text_color(col(theme::INK_STRONG))
            // A composer is a focus scope: Tab resolves here (see [`init_keys`]) and this listener
            // keeps focus on the composer's own input instead of letting it reach the title editor.
            .key_context(COMPOSER_CONTEXT)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                // The outer canvas owns the window's default click focus. Claim focus here so
                // the first click in a composer is text input rather than a canvas shortcut.
                state_for_mouse.update(cx, |input, cx| input.focus(window, cx));
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                // Tab/Shift-Tab never leave the composer: it has one control, so they keep it.
                if e.keystroke.key == "tab" {
                    state_for_key.update(cx, |input, cx| input.focus(window, cx));
                    cx.stop_propagation();
                    return;
                }
                let raw = state_for_key.read(cx).value().to_string();
                if this.dispatch_event(
                    Event::UiKey {
                        panel,
                        id: draft_id.clone(),
                        chord: chord(&e.keystroke),
                        text: raw,
                    },
                    window,
                    cx,
                ) {
                    cx.stop_propagation();
                }
            }))
            .child(
                style_input(Input::new(&state), theme::TYPE_CONTROL_BODY, theme::INK_STRONG)
                    .line_height(relative(1.45))
                    .px(px(theme::SPACE_2)),
            )
            .into_any_element();
    }
    let is_title = id == "topbar:title";
    let is_home_search = id == "library:search";
    let is_sc_filter = id == "shortcuts:filter";
    let is_layers_search = id == "layers:search";
    let is_layers_rename = id.starts_with("layers:rename:");
    let is_search = is_home_search || is_sc_filter || is_layers_search;
    let is_deep_input = id == "share:invite-email";
    let is_recovery_field = id == "devices:add:code-field";
    let is_mono_field = matches!(
        id,
        "import-media:url-input" | "lan:join-link" | "sel:attach-link:url"
    ) || is_recovery_field;
    let is_flex_row = (ctx.in_row
        && matches!(ctx.panel, Panel::Versions | Panel::Share | Panel::Lan)
        && !is_search
        && !is_title)
        || is_layers_rename;
    let is_settings_field = ctx.panel == Panel::Settings && id.starts_with("setting:") && !is_search && !is_title;
    let is_settings_row = is_settings_field && !label.is_empty() && !ctx.in_row;
    let box_bg = if is_home_search {
        theme::ISLAND_SOLID
    } else if is_deep_input {
        theme::INPUT_DEEP_BG
    } else {
        theme::WELL_BG
    };
    let text_style = if is_title {
        theme::TYPE_BODY_STRONG
    } else if is_mono_field {
        theme::TYPE_MONO
    } else {
        theme::TYPE_CONTROL_BODY
    };
    let search_icon = || {
        svg()
            .path("search.svg")
            .size(px(theme::ICO_SM))
            .ml(px(theme::SPACE_6))
            .mr(px(theme::SPACE_2))
            .flex_shrink_0()
            .text_color(col(theme::SUBTLE))
    };
    if disabled {
        let shown = if value.is_empty() { placeholder } else { value };
        let title_max = ref_core::panels::topbar::title_max_width(&studio.core, false);
        let box_el = style_text(div(), text_style)
            .h(px(theme::CTL_H))
            .when(is_title, |d| d.w(px(title_width(shown, false, title_max))).px(px(theme::SPACE_9)))
            .when(is_home_search, |d| d.w(px(SEARCH_HOME_W)).px(px(theme::SPACE_8)))
            .when(is_sc_filter, |d| d.w(px(FILTER_SHORTCUTS_W)).px(px(theme::SPACE_8)))
            .when(is_layers_search, |d| d.w_full().px(px(theme::SPACE_8)))
            .when(is_settings_field, |d| d.w(px(200.0)).px(px(theme::SPACE_11)))
            .when(is_flex_row, |d| d.w_full().min_w(px(80.0)).px(px(theme::SPACE_11)))
            .when(!is_title && !is_search && !is_settings_field && !is_flex_row && ctx.in_row, |d| {
                d.w(px(theme::FIELD_ROW_W)).px(px(theme::SPACE_11))
            })
            .when(!is_title && !is_search && !is_settings_field && !ctx.in_row, |d| {
                d.w_full().px(px(theme::SPACE_11))
            })
            .rounded(px(theme::R_SM))
            .when(!is_title, |d| d.bg(col(box_bg)).border_1().border_color(col(theme::LINE)))
            .flex()
            .items_center()
            .overflow_hidden()
            .when(is_search, |d| d.child(search_icon()))
            .when(!is_title, |d| d.opacity(theme::OPACITY_DISABLED))
            .text_color(col(if is_title { theme::INK_STRONG } else { theme::SUBTLE }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(shown.to_owned()),
            );
        if is_settings_row {
            return render_settings_row(label, None, box_el.into_any_element(), 200.0, ctx.container_width, false);
        }
        return div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .when(is_flex_row, |d| d.flex_1().min_w_0())
            .when(!ctx.in_row, |d| d.w_full())
            .when(!label.is_empty(), |d| {
                d.child(
                    style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                        .text_color(col(theme::MUTED))
                        .child(label.to_owned()),
                )
            })
            .child(box_el)
            .into_any_element();
    }
    let live_change = is_recovery_field || ref_core::ui::field_is_live(id);
    let pending_title = if is_title {
        studio.pending_title_for_open_board().map(str::to_owned)
    } else {
        None
    };
    let state = ensure_input(
        studio,
        id,
        id,
        ctx.panel,
        value,
        placeholder,
        max_len,
        true,
        live_change,
        window,
        cx,
    );
    if let Some(pending) = pending_title.as_deref() {
        let restore = studio.ui_input_meta.get(id).is_some_and(|meta| !meta.dirty.get());
        if restore {
            if let Some(meta) = studio.ui_input_meta.get(id) {
                meta.syncing.set(true);
                let next = pending.to_owned();
                state.update(cx, |s, cx| s.set_value(next, window, cx));
                meta.syncing.set(false);
                meta.dirty.set(true);
            }
        }
    }
    let display_value = pending_title.as_deref().unwrap_or(value);
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    let border_color = if !error.is_empty() {
        theme::DANGER
    } else if focused {
        theme::ACCENT
    } else {
        theme::LINE
    };
    // GPUI resolves the Input's own up/down/enter actions before a bubbling listener, so the
    // palette takes its keys in the capture phase.
    let palette_listener = (id == "palette:query").then(|| {
        let palette_state = state.clone();
        cx.listener(move |this, e: &KeyDownEvent, window, cx| {
            let ch = chord(&e.keystroke);
            let plain = !ch.cmd && !ch.ctrl && !ch.alt && !ch.shift;
            let toggle = (ch.key == "f3" && plain) || (ch.key == "p" && ch.shift && !ch.alt && (ch.cmd || ch.ctrl));
            let nav = matches!(ch.key.as_str(), "up" | "down" | "arrowup" | "arrowdown") && plain;
            let enter = ch.key == "enter" && plain;
            if !(toggle || nav || enter || ref_core::keys::is_cancel_chord(&ch)) {
                return;
            }
            let raw = palette_state.read(cx).value().to_string();
            this.dispatch_event(
                Event::UiKey { panel: Panel::Palette, id: "palette:query".into(), chord: ch, text: raw },
                window,
                cx,
            );
            window.prevent_default();
            cx.stop_propagation();
        })
    });
    let forward_ui_key = is_layers_rename || is_card_name(id) || id == "sel:attach-link:url";
    let key_panel = ctx.panel;
    let key_id = id.to_owned();
    let state_for_key = state.clone();
    let title_max = ref_core::panels::topbar::title_max_width(&studio.core, focused);
    let input_box = style_text(div(), text_style)
        .h(px(if is_recovery_field { 38.0 } else { theme::CTL_H }))
        .when(is_title, |d| d.w(px(title_width(display_value, focused, title_max))).px(px(theme::SPACE_4)))
        .when(is_home_search, |d| d.w(px(SEARCH_HOME_W)).px(px(theme::SPACE_4)))
        .when(is_sc_filter, |d| d.w(px(FILTER_SHORTCUTS_W)).px(px(theme::SPACE_4)))
        .when(is_layers_search, |d| d.w_full().px(px(theme::SPACE_4)))
        .when(is_settings_field, |d| d.w(px(200.0)).px(px(theme::SPACE_4)))
        .when(is_recovery_field, |d| d.w(px(292.0)).mt(px(theme::SPACE_8)).px(px(theme::SPACE_4)))
        .when(is_flex_row, |d| d.w_full().min_w(px(80.0)).px(px(theme::SPACE_4)))
        .when(!is_title && !is_search && !is_settings_field && !is_recovery_field && !is_flex_row && ctx.in_row, |d| {
            d.w(px(theme::FIELD_ROW_W)).px(px(theme::SPACE_4))
        })
        .when(!is_title && !is_search && !is_settings_field && !is_recovery_field && !ctx.in_row, |d| {
            d.w_full().px(px(theme::SPACE_4))
        })
        .rounded(px(theme::R_SM))
        .when(is_title && !focused, |d| d.hover(|h| h.bg(col(theme::ISLAND_RAISED))))
        .when(!is_title || focused, |d| {
            d.bg(col(box_bg)).border_1().border_color(col(border_color))
        })
        .when(focused && error.is_empty(), |d| d.shadow(focus_ring_shadow()))
        .flex()
        .items_center()
        .overflow_hidden()
        .text_color(col(theme::INK_STRONG))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when_some(palette_listener, |d, l| d.capture_key_down(l))
        .when(forward_ui_key, |d| {
            d.on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                let raw = state_for_key.read(cx).value().to_string();
                if this.dispatch_event(
                    Event::UiKey {
                        panel: key_panel,
                        id: key_id.clone(),
                        chord: chord(&e.keystroke),
                        text: raw,
                    },
                    window,
                    cx,
                ) {
                    cx.stop_propagation();
                }
            }))
        })
        .when(is_search, |d| d.child(search_icon()))
        .child(if !field_renders_editor(id, focused) {
            // The board title is an editor only while it is being edited. Unfocused it is plain
            // text, so keyboard traversal (Tab) can never land in it and rename the board; a click
            // starts editing, exactly as before. GPUI registers a tab stop per rendered editor, so
            // not rendering one is what keeps it out of the tab order.
            let shown = if display_value.is_empty() { placeholder } else { display_value };
            let state_for_click = state.clone();
            div()
                .id("topbar:title-text")
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(shown.to_owned())
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    state_for_click.update(cx, |input, cx| input.focus(window, cx));
                    cx.stop_propagation();
                })
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .child(
                    style_input(Input::new(&state), text_style, theme::INK_STRONG)
                        .px(px(if is_search { theme::SPACE_6 } else { theme::SPACE_7 })),
                )
                .into_any_element()
        });
    if is_settings_row {
        let row = if ctx.panel == Panel::Settings {
            render_settings_row(label, None, input_box.into_any_element(), 200.0, ctx.container_width, false)
        } else {
            div()
                .w_full()
                .min_h(px(theme::SPACE_40))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_16))
                .child(render_pref_copy(label, None))
                .child(input_box)
                .into_any_element()
        };
        return div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(row)
            .when(!error.is_empty(), |d| {
                d.child(
                    style_text(div(), theme::TYPE_CAPTION)
                        .text_color(col(theme::DANGER))
                        .child(error.to_owned()),
                )
            })
            .into_any_element();
    }
    div()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_4))
        .when(is_flex_row, |d| d.flex_1().min_w_0())
        .when(ctx.in_menu, |d| d.px(px(theme::SPACE_6)).py(px(theme::SPACE_6)))
        .when(!ctx.in_row, |d| d.w_full())
        .when(!label.is_empty(), |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                    .text_color(col(theme::MUTED))
                    .child(label.to_owned()),
            )
        })
        .child(input_box)
        .when(!error.is_empty(), |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION)
                    .text_color(col(theme::DANGER))
                    .child(error.to_owned()),
            )
        })
        .into_any_element()
}

fn render_stepper(
    id: &str,
    label: &str,
    value: &str,
    can_decrease: bool,
    can_increase: bool,
    options: &[Choice],
    panel: Panel,
    in_toolbar: bool,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let dec_tip = ref_core::ui::stepper_decrease_tooltip(label);
    let inc_tip = ref_core::ui::stepper_increase_tooltip(label);
    let dec = stepper_button(
        format!("ui-step-dec-{id}"),
        id.to_owned(),
        "minus.svg",
        dec_tip,
        can_decrease,
        -1.0,
        panel,
        in_toolbar,
        cx,
    );
    let inc = stepper_button(
        format!("ui-step-inc-{id}"),
        id.to_owned(),
        "plus.svg",
        inc_tip,
        can_increase,
        1.0,
        panel,
        in_toolbar,
        cx,
    );
    let readout = if options.is_empty() {
        stepper_readout(value.to_owned(), in_toolbar).into_any_element()
    } else {
        render_stepper_list(id, value, options, panel, in_toolbar, cx)
    };
    div()
        .h(px(if in_toolbar { theme::TOOLBAR_CTL_H } else { theme::CTL_H }))
        .rounded(px(if in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
        .bg(col(if in_toolbar { theme::TOOLBAR_CTL_BG } else { theme::WELL_BG }))
        .border_1()
        .border_color(col(if in_toolbar { theme::TOOLBAR_CTL_LINE } else { theme::LINE }))
        .overflow_hidden()
        .flex()
        .items_center()
        .flex_shrink_0()
        .child(dec)
        .child(readout)
        .child(inc)
        .into_any_element()
}

/// The number between the stepper's buttons.
fn stepper_readout(value: String, in_toolbar: bool) -> Div {
    style_tnum(div(), theme::TYPE_STEPPER)
        .min_w(px(theme::STEPPER_VALUE_W))
        .h_full()
        .px(px(theme::SPACE_6))
        .border_l_1()
        .border_r_1()
        .border_color(col(if in_toolbar { theme::TOOLBAR_CTL_LINE } else { theme::LINE_SOFT }))
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .text_color(col(if in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG }))
        .child(value)
}

#[derive(IntoElement)]
struct StepperValueTrigger {
    id: ElementId,
    value: SharedString,
    in_toolbar: bool,
    selected: bool,
    open: bool,
}

impl Selectable for StepperValueTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }

    fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

impl RenderOnce for StepperValueTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let open = self.open;
        let in_toolbar = self.in_toolbar;
        stepper_readout(self.value.to_string(), in_toolbar)
            .id(self.id)
            .cursor_pointer()
            .when(open, |d| d.bg(col(if in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_HOVER })))
            .hover(move |d| d.bg(col(if in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_RAISED })))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
    }
}

/// The stepper's number as a trigger for a list of preset values (same rows as a `Select`);
/// choosing one reports `Value::Text`. The number cell keeps its width, so the bar does not change size.
fn render_stepper_list(
    id: &str,
    value: &str,
    options: &[Choice],
    panel: Panel,
    in_toolbar: bool,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let studio_weak = cx.entity().downgrade();
    let studio_open = studio_weak.clone();
    let event_id = id.to_owned();
    let choices = options.to_vec();
    let current = value.to_owned();
    let pop_key = format!("ui-stepper-pop-{id}");
    let pop_key_track = pop_key.clone();
    Popover::new(SharedString::from(pop_key))
        .anchor(Anchor::TopCenter)
        .appearance(false)
        .offset(px(theme::SPACE_5))
        .bg(col(if in_toolbar { theme::TOOLBAR_MENU_BG } else { theme::LISTBOX_BG }))
        .border_1()
        .border_color(col(if in_toolbar { theme::TOOLBAR_LINE } else { theme::LINE_STRONG }))
        .rounded(px(theme::MENU_R))
        .shadow(shadows(&theme::SHADOW_POPOVER))
        .on_open_change(move |next_open, _, cx| {
            track_local_popover(&studio_open, &pop_key_track, panel, *next_open, cx);
        })
        .trigger(StepperValueTrigger {
            id: SharedString::from(format!("ui-stepper-val-{id}")).into(),
            value: value.to_owned().into(),
            in_toolbar,
            selected: false,
            open: false,
        })
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let list_fg = if in_toolbar { theme::TOOLBAR_INK } else { theme::INK };
            let row_hover_bg = if in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_HOVER };
            let row_hover_fg = if in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG };
            let rows = choices.iter().enumerate().map(|(index, choice)| {
                let chosen = choice.value == current;
                let studio = studio_weak.clone();
                let pop = pop.clone();
                let event_id = event_id.clone();
                let choice_value = choice.value.clone();
                style_text(div(), theme::TYPE_CONTROL)
                    .id(SharedString::from(format!("ui-stepper-opt-{event_id}-{index}")))
                    .w_full()
                    .h(px(theme::CTL_SM))
                    .px(px(theme::SPACE_9))
                    .rounded(px(theme::R_XS))
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_8))
                    .cursor_pointer()
                    .when(chosen, |d| d.bg(col(theme::ACCENT_SOFT)).text_color(col(theme::ACCENT)))
                    .when(!chosen, |d| {
                        d.text_color(col(list_fg))
                            .hover(move |d| d.bg(col(row_hover_bg)).text_color(col(row_hover_fg)))
                    })
                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        pop.update(cx, |state, cx| state.dismiss(window, cx));
                        let _ = studio.update(cx, |this, cx| {
                            this.dispatch_event(
                                Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                                window,
                                cx,
                            );
                        });
                    })
                    .child(div().flex_1().whitespace_nowrap().child(choice.label.clone()))
                    .when(chosen, |d| {
                        d.child(
                            svg()
                                .path("check.svg")
                                .size(px(theme::ICO_XS))
                                .flex_shrink_0()
                                .text_color(col(theme::ACCENT)),
                        )
                    })
            });
            style_text(div(), theme::TYPE_CONTROL)
                .id(SharedString::from(format!("ui-stepper-list-{event_id}")))
                .text_color(col(theme::INK))
                .min_w(px(theme::STEPPER_VALUE_W * 2.))
                .max_h(px(theme::SELECT_LIST_MAX_H))
                .overflow_y_scroll()
                .p(px(theme::SPACE_4))
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_2))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .children(rows)
                .into_any_element()
        })
        .into_any_element()
}


/// Wraps the combo's field + chevron so the whole box is the popover's anchor: the list opens
/// directly under the field, left-aligned to it.
#[derive(IntoElement)]
struct ComboTrigger {
    body: AnyElement,
    open: bool,
}

impl Selectable for ComboTrigger {
    fn selected(self, _selected: bool) -> Self {
        self
    }

    fn is_selected(&self) -> bool {
        false
    }

    fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

impl RenderOnce for ComboTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.body
    }
}

/// Editable combo box for the text bar's font size and font family: a text field (type, Enter or
/// blur applies; Up/Down step the size by 1) plus a chevron that opens the preset list directly
/// under the field. The family list is filtered by what is typed. The current value is ticked.
#[allow(clippy::too_many_arguments)]
fn render_combo(
    studio: &mut Studio,
    id: &str,
    label: &str,
    options: &[Choice],
    value: &str,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let is_font = id == "sel:font-family";
    let field_w = if is_font { theme::TOOLBAR_FONT_FAMILY_W } else { theme::TOOLBAR_FONT_SIZE_W };
    // Tight like PureRef's "16 ⌄": small chevron slot, 4 px text inset.
    let chevron_w = theme::SPACE_12;
    let key = format!("combo:{id}");
    let state = ensure_input(studio, &key, id, ctx.panel, value, "", 64, true, false, window, cx);
    let focus = state.read(cx).focus_handle(cx);
    let focused = focus.is_focused(window);
    let open_state = window.use_keyed_state(SharedString::from(format!("combo-open-{id}")), cx, |_, _| false);
    let typed = state.read(cx).value().to_string();
    let typing = is_font && focused && typed != value;
    if typing && !*open_state.read(cx) {
        open_state.update(cx, |open, _| *open = true);
    }
    let open = *open_state.read(cx);
    let shown: Arc<Vec<Choice>> = Arc::new(if typing {
        ref_core::panels::selection::filter_font_choices(&typed, options)
    } else {
        options.to_vec()
    });
    let chevron_open = open_state.clone();
    let chevron = div()
        .id(SharedString::from(format!("ui-combo-chev-{id}")))
        .w(px(chevron_w))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .cursor_pointer()
        .hover(|d| d.bg(col(theme::TOOLBAR_CTL_HOVER_BG)))
        .on_click(move |_, _, cx| chevron_open.update(cx, |open, _| *open = !*open))
        .child(
            svg()
                .path(if open { "chevron-up.svg" } else { "chevron-down.svg" })
                .size(px(theme::ICO_XS))
                .text_color(col(theme::TOOLBAR_INK)),
        );
    let key_state = open_state.clone();
    let step_panel = ctx.panel;
    let step_id = id.to_owned();
    let field = div()
        .id(SharedString::from(format!("ui-combo-{id}")))
        .h(px(theme::TOOLBAR_CTL_H))
        .w(px(field_w + chevron_w))
        .rounded(px(theme::TOOLBAR_CTL_R))
        .bg(col(theme::TOOLBAR_CTL_BG))
        .border_1()
        .border_color(col(if focused || open { theme::ACCENT } else { theme::TOOLBAR_CTL_LINE }))
        .overflow_hidden()
        .flex()
        .items_center()
        .flex_shrink_0()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
            match e.keystroke.key.as_str() {
                "up" | "down" if !is_font => {
                    let delta = if e.keystroke.key == "up" { 1.0 } else { -1.0 };
                    this.dispatch_event(Event::Ui(step_panel, step_id.clone(), Value::Number(delta)), window, cx);
                    cx.stop_propagation();
                }
                "enter" | "escape" => key_state.update(cx, |open, _| *open = false),
                _ => {}
            }
        }))
        .child(
            div().flex_1().min_w_0().child(
                style_input(Input::new(&state), theme::TYPE_CONTROL, theme::TOOLBAR_INK).pl(px(theme::SPACE_4)).pr_0(),
            ),
        )
        .child(
            div()
                .on_mouse_down(MouseButton::Left, |_, _, _| {})
                .child(chevron),
        );
    let trigger = ComboTrigger {
        body: match (ctx.in_toolbar && !label.is_empty()).then(|| SharedString::from(label.to_owned())) {
            Some(tip) if !open => field.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx)).into_any_element(),
            _ => field.into_any_element(),
        },
        open: false,
    };
    let studio_weak = cx.entity().downgrade();
    let panel = ctx.panel;
    let event_id = id.to_owned();
    let input_key = key.clone();
    let current = value.to_owned();
    let current_index = shown.iter().position(|c| c.value.eq_ignore_ascii_case(value)).unwrap_or(0);
    let scroll = window
        .use_keyed_state(SharedString::from(format!("combo-scroll-{id}")), cx, |_, _| UniformListScrollHandle::new())
        .read(cx)
        .clone();
    if open {
        scroll.scroll_to_item(current_index, ScrollStrategy::Top);
    }
    let close_state = open_state.clone();
    let studio_open = studio_weak.clone();
    let pop_key = format!("ui-combo-pop-{id}");
    let pop_key_track = pop_key.clone();
    let list_w = field_w + chevron_w;
    Popover::new(SharedString::from(pop_key))
        .anchor(Anchor::TopLeft)
        .appearance(false)
        .offset(px(theme::SPACE_2))
        .open(open)
        .track_focus(&focus)
        .bg(col(theme::TOOLBAR_MENU_BG))
        .border_1()
        .border_color(col(theme::TOOLBAR_LINE))
        .rounded(px(theme::MENU_R))
        .shadow(shadows(&theme::SHADOW_POPOVER))
        .on_open_change(move |next, _, cx| {
            close_state.update(cx, |open, _| *open = *next);
            track_local_popover(&studio_open, &pop_key_track, panel, *next, cx);
        })
        .trigger(trigger)
        .content(move |_, window, _| {
            let rows_h = shown.len() as f32 * theme::CTL_SM;
            let height = rows_h.min(theme::SELECT_LIST_MAX_H).max(theme::CTL_SM);
            let rows = {
                let shown = shown.clone();
                let studio_weak = studio_weak.clone();
                let event_id = event_id.clone();
                let input_key = input_key.clone();
                let current = current.clone();
                let open_state = open_state.clone();
                uniform_list(
                    SharedString::from(format!("ui-combo-rows-{event_id}")),
                    shown.len(),
                    move |range, _, _| {
                        range
                            .filter_map(|index| shown.get(index).map(|choice| (index, choice.clone())))
                            .map(|(index, choice)| {
                                let chosen = choice.value.eq_ignore_ascii_case(&current);
                                let studio = studio_weak.clone();
                                let event_id = event_id.clone();
                                let input_key = input_key.clone();
                                let open_state = open_state.clone();
                                let choice_value = choice.value.clone();
                                style_text(div(), theme::TYPE_CONTROL)
                                    .id(SharedString::from(format!("ui-combo-opt-{event_id}-{index}")))
                                    .w_full()
                                    .h(px(theme::CTL_SM))
                                    .px(px(theme::SPACE_9))
                                    .rounded(px(theme::R_XS))
                                    .flex()
                                    .items_center()
                                    .gap(px(theme::SPACE_8))
                                    .cursor_pointer()
                                    .when(event_id == "sel:font-family", |d| {
                                        d.font_family(SharedString::from(choice.label.clone()))
                                    })
                                    .when(chosen, |d| d.bg(col(theme::ACCENT_SOFT)).text_color(col(theme::ACCENT)))
                                    .when(!chosen, |d| {
                                        d.text_color(col(theme::TOOLBAR_INK)).hover(|d| {
                                            d.bg(col(theme::TOOLBAR_CTL_HOVER_BG)).text_color(col(theme::TOOLBAR_INK))
                                        })
                                    })
                                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(move |_, window, cx| {
                                        open_state.update(cx, |open, _| *open = false);
                                        let _ = studio.update(cx, |this, cx| {
                                            if let Some(meta) = this.ui_input_meta.get(&input_key) {
                                                meta.dirty.set(false);
                                            }
                                            this.dispatch_event(
                                                Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                                                window,
                                                cx,
                                            );
                                            this.focus.focus(window, cx);
                                        });
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(choice.label.clone()),
                                    )
                                    .when(chosen, |d| {
                                        d.child(
                                            svg()
                                                .path("check.svg")
                                                .size(px(theme::ICO_XS))
                                                .flex_shrink_0()
                                                .text_color(col(theme::ACCENT)),
                                        )
                                    })
                            })
                            .collect::<Vec<_>>()
                    },
                )
                .track_scroll(&scroll)
                .w_full()
                .h(px(height))
            };
            let _ = window;
            style_text(div(), theme::TYPE_CONTROL)
                .id(SharedString::from(format!("ui-combo-list-{event_id}")))
                .text_color(col(theme::TOOLBAR_INK))
                .w(px(list_w.max(if is_font { theme::FONT_LIST_W } else { list_w })))
                .p(px(theme::SPACE_4))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(rows)
                .into_any_element()
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn stepper_button(
    element_id: String,
    event_id: String,
    icon: &'static str,
    tip: String,
    enabled: bool,
    delta: f64,
    panel: Panel,
    in_toolbar: bool,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let mut el = div()
        .id(SharedString::from(element_id))
        .w(px(theme::CTL_SM))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if enabled {
        el = el
            .cursor_pointer()
            .hover(move |d| d.bg(col(if in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_RAISED })))
            .active(|d| d.bg(col(theme::ACCENT_SOFT)).opacity(theme::OPACITY_PRESSED))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(
                    Event::Ui(panel, event_id.clone(), Value::Number(delta)),
                    window,
                    cx,
                );
            }));
    } else {
        el = el.opacity(theme::OPACITY_DISABLED).cursor_default();
    }
    el.child(
        spin_icon(is_spinner(&icon), svg()
            .path(icon)
            .size(px(theme::ICO_XS))
            .text_color(col(if in_toolbar { theme::TOOLBAR_INK } else { theme::MUTED }))),
    )
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_segmented(
    id: &str,
    label: &str,
    options: &[Choice],
    value: &str,
    show_label: bool,
    ctx: RenderCtx,
    window: &Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let panel = ctx.panel;
    let is_settings_row = (panel == Panel::Settings || id == "properties:text:align") && !label.is_empty() && !ctx.in_row;
    let ts = theme::TYPE_CAPTION_MEDIUM;
    let padding = if is_settings_row { theme::SPACE_11 } else { theme::SPACE_9 };
    let content_w = options.iter().map(|choice| {
        if choice.icon.is_some() {
            theme::ICO_SM
        } else {
            measure_text_px(&choice.label, theme::FONT_SANS, ts.size, FontWeight(ts.weight as f32), window)
        }
    }).fold(0.0_f32, f32::max);
    let segment_w = content_w.ceil() + 2.0 * (padding + theme::BORDER_W);
    let track_w = segment_w * options.len() as f32
        + theme::SPACE_2 * options.len().saturating_sub(1) as f32
        + 2.0 * (theme::SPACE_2 + theme::BORDER_W);
    let buttons = options.iter().enumerate().map(|(index, choice)| {
        let selected = choice.value == value;
        let event_id = id.to_owned();
        let choice_value = choice.value.clone();
        let tip = choice.label.clone();
        let mut btn = style_text(div(), ts)
            .id(SharedString::from(format!("ui-seg-{id}-{index}")))
            .w(px(segment_w))
            .flex_shrink_0()
            .h(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_H - 4. } else { theme::CTL_SM }))
            .px(px(padding))
            .rounded(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_R - 1. } else { theme::R_XS }))
            .border_1()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(theme::SPACE_5))
            .whitespace_nowrap()
            .cursor_pointer()
            .when(selected, |d| {
                d.bg(col(theme::ACCENT_SOFT))
                    .border_color(col(theme::ACCENT_BORDER))
                    .text_color(col(theme::ACCENT))
            })
            .when(!selected, |d| {
                let fg = if ctx.in_toolbar { theme::TOOLBAR_INK } else { theme::MUTED };
                let hover_bg = if ctx.in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_RAISED };
                let hover_fg = if ctx.in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG };
                d.text_color(col(fg))
                    .hover(move |d| d.bg(col(hover_bg)).text_color(col(hover_fg)))
            })
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(
                    Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                    window,
                    cx,
                );
            }));
        if let Some(icon) = &choice.icon {
            let icon_fg = if selected {
                theme::ACCENT
            } else if ctx.in_toolbar {
                theme::TOOLBAR_INK
            } else {
                theme::MUTED
            };
            btn = btn
                .tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx))
                .child(
                    spin_icon(is_spinner(&icon), svg()
                        .path(icon.clone())
                        .size(px(theme::ICO_SM))
                        .text_color(col(icon_fg))),
                );
        } else {
            btn = btn.child(choice.label.clone());
        }
        btn
    });
    let track = div()
        .w(px(track_w))
        .when(ctx.in_toolbar, |d| d.h(px(theme::TOOLBAR_CTL_H)))
        .p(px(theme::SPACE_2))
        .rounded(px(if ctx.in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
        .bg(col(if ctx.in_toolbar { theme::TOOLBAR_CTL_BG } else { theme::ISLAND_SOLID }))
        .border_1()
        .border_color(col(if ctx.in_toolbar { theme::TOOLBAR_CTL_LINE } else { theme::LINE }))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_2))
        .flex_shrink_0()
        .children(buttons);
    if is_settings_row {
        if panel == Panel::Settings {
            return render_settings_row(label, None, track.into_any_element(), track_w, ctx.container_width, false);
        }
        return div()
            .w_full()
            .min_h(px(if id.starts_with("properties:text:") { theme::CTL_H } else { theme::SETTINGS_ROW_CONTENT_MIN_H }))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_16))
            .child(render_pref_copy(label, None))
            .child(track)
            .into_any_element();
    }
    div()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_4))
        .when(!ctx.in_row, |d| d.w_full())
        .when(!ctx.in_toolbar && show_label && !label.is_empty(), |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                    .text_color(col(theme::MUTED))
                    .child(label.to_owned()),
            )
        })
        .child(track)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_table_style_swatch(
    studio: &Studio,
    id: &str,
    label: &str,
    selected: bool,
    disabled: bool,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let is_custom = id.starts_with("sel:table-style:custom:");
    let colors: Option<(String, String, String, String)> = if let Some(slug) = id.strip_prefix("sel:table-style:preset:") {
        ref_core::table_style::preset_by_id(slug).map(|p| {
            (p.header.into(), p.band1.into(), p.band2.into(), p.border.into())
        })
    } else if let Some(cid) = id.strip_prefix("sel:table-style:custom:") {
        studio.core.settings().table_styles().iter().find(|s| s.id == cid).map(|s| {
            (s.header.clone(), s.band1.clone(), s.band2.clone(), s.border.clone())
        })
    } else {
        None
    };
    let (hdr, b1, b2, edge) = colors.unwrap_or_else(|| {
        ("#788292".into(), "#ffffff".into(), "#f3f5f8".into(), "#cfd6e2".into())
    });
    let panel = ctx.panel;
    let event_id = id.to_owned();
    let tip = label.to_owned();
    let preview = div()
        .w(px(36.))
        .h(px(26.))
        .rounded(px(theme::R_XS))
        .overflow_hidden()
        .border_1()
        .border_color(raw_col(frame::color(&edge)))
        .flex()
        .flex_col()
        .flex_shrink_0()
        .child(div().w_full().h(px(8.)).bg(raw_col(frame::color(&hdr))))
        .child(div().w_full().h(px(6.)).bg(raw_col(frame::color(&b1))))
        .child(div().w_full().h(px(6.)).bg(raw_col(frame::color(&b2))))
        .child(div().w_full().flex_1().bg(raw_col(frame::color(&b1))));
    let mut btn = div()
        .id(SharedString::from(format!("ui-tbl-style-{id}")))
        .rounded(px(theme::R_SM))
        .p(px(theme::SPACE_2))
        .border(px(if selected { 2. } else { 1. }))
        .border_color(col(if selected { theme::ACCENT } else { theme::LINE_SOFT }))
        .bg(col(if selected { theme::ACCENT_SOFT } else { theme::ISLAND_SOLID }))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_8))
        .when(is_custom, |d| d.flex_1().min_w_0().px(px(theme::SPACE_6)))
        .when(!is_custom, |d| d.justify_center())
        .tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if disabled {
        btn = btn.opacity(theme::OPACITY_DISABLED).cursor_default();
    } else {
        btn = btn
            .cursor_pointer()
            .hover(|d| d.border_color(col(theme::ACCENT)))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, event_id.clone(), Value::Click), window, cx);
            }));
    }
    btn = btn.child(preview);
    if is_custom {
        btn = btn.child(
            style_text(div(), theme::TYPE_CAPTION)
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(col(theme::INK))
                .child(label.to_owned()),
        );
    }
    btn.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_table_cell(
    studio: &mut Studio,
    id: &str,
    value: &str,
    max_len: usize,
    disabled: bool,
    role: ref_core::ui::TableCellRole,
    status: Option<ref_core::ui::TableStatusTone>,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let (owner, r, c) = ref_core::panels::table::parse_cell_id(id).unwrap_or((None, 0, 0));
    let cam = studio.core.shown_camera();
    let item = owner
        .or_else(|| studio.core.editing_table())
        .or_else(|| studio.core.selection().first().map(String::as_str))
        .and_then(|tid| studio.core.board()?.get(tid))
        .cloned();
    let (font_size, zoom, ink_rgba, is_bold) = if let Some(ref item) = item {
        let cs = ref_core::table_style::resolve_cell_style(item, r, c);
        (item.font_size, cam.zoom, frame::color(&cs.ink), cs.bold)
    } else {
        let bold = matches!(role, ref_core::ui::TableCellRole::HeaderRow | ref_core::ui::TableCellRole::HeaderCol);
        (16., 1., frame::color(ref_core::table_style::INK_DARK), bold)
    };
    let layout = ref_core::table_style::CellLayout::new(font_size, is_bold);
    let font_px = (font_size * zoom) as f32;
    let pad_px = (layout.padding * zoom) as f32;
    let line_px = (layout.line_height * zoom) as f32;
    let weight = FontWeight(if is_bold { 600. } else { 400. });
    // A status dot marks text; an empty cell shows none.
    let status_color = status.filter(|_| !value.trim().is_empty()).map(|tone| match tone {
        ref_core::ui::TableStatusTone::Approved => theme::LIVE,
        ref_core::ui::TableStatusTone::Draft => theme::MUTED,
        ref_core::ui::TableStatusTone::Queued => theme::SUBTLE,
    });
    let dot_sz = (layout.dot_size * zoom) as f32;
    let dot_line_px = (layout.dot_line_height * zoom) as f32;
    let status_gap = ((layout.status_width - layout.dot_size) * zoom) as f32;
    let status_dot = || {
        status_color.map(|ink| div().size(px(dot_sz)).mt(px((dot_line_px - dot_sz) / 2.)).rounded_full().bg(col(ink)).flex_shrink_0())
    };
    if disabled {
        return div()
            .size_full()
            .px(px(pad_px))
            .py(px(pad_px))
            .font_family("Open Sans")
            .text_size(px(font_px))
            .font_weight(weight)
            .line_height(px(line_px))
            .flex()
            .items_start()
            .text_color(raw_col(ink_rgba))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .gap(px(status_gap))
            .children(status_dot())
            .child(div().min_w_0().overflow_hidden().text_ellipsis().child(value.to_owned()))
            .into_any_element();
    }
    let state = ensure_input(studio, id, id, ctx.panel, value, "", max_len, true, false, window, cx);
    let focus = state.read(cx).focus_handle(cx);
    let focused = focus.is_focused(window);
    let cell_key = id.to_owned();
    let state_for_key = state.clone();
    let focus_inset = if focused { 2. } else { 0. };
    let pad_eff = (pad_px - focus_inset).max(0.);
    div()
        .size_full()
        .px(px(pad_eff))
        .py(px(pad_eff))
        .font_family("Open Sans")
        .text_size(px(font_px))
        .font_weight(weight)
        .line_height(px(line_px))
        .when(focused, |d| d.border_2().border_color(col(theme::ACCENT)))
        .flex()
        .items_start()
        .text_color(raw_col(ink_rgba))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            // The input handles caret placement on its text line. Padding and empty
            // space below it can also take focus through the full-size cell wrapper.
            focus.focus(window, cx);
            cx.stop_propagation();
        })
        .capture_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
            let ch = chord(&e.keystroke);
            if ref_core::keys::is_cancel_chord(&ch) {
                if let Some(meta) = this.ui_input_meta.get(&cell_key) {
                    meta.dirty.set(false);
                    meta.syncing.set(true);
                    let restored = meta.last_core_value.clone();
                    state_for_key.update(cx, |s, cx| s.set_value(restored, window, cx));
                    meta.syncing.set(false);
                }
                this.dispatch_event(
                    Event::UiKey {
                        panel: Panel::Table,
                        id: cell_key.clone(),
                        chord: ch,
                        text: String::new(),
                    },
                    window,
                    cx,
                );
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            let is_enter = ch.key == "enter" && !ch.alt && !ch.shift;
            if is_enter || ref_core::keys::is_tab_chord(&ch).is_some() {
                let raw = state_for_key.read(cx).value().to_string();
                if let Some(meta) = this.ui_input_meta.get(&cell_key) {
                    meta.dirty.set(false);
                }
                this.dispatch_event(
                    Event::UiKey {
                        panel: Panel::Table,
                        id: cell_key.clone(),
                        chord: ch,
                        text: raw,
                    },
                    window,
                    cx,
                );
                window.prevent_default();
                cx.stop_propagation();
            }
        }))
        .gap(px(status_gap))
        .children(status_dot())
        .child(
            div().flex_1().min_w_0().child(
                Input::new(&state)
                    .appearance(false)
                    .h(px(line_px))
                    .py_0()
                    .px_0()
                    .font_family("Open Sans")
                    .text_size(px(font_px))
                    .font_weight(weight)
                    .line_height(px(line_px))
                    .text_color(raw_col(ink_rgba)),
            ),
        )
        .into_any_element()
}

fn render_tabs(
    id: &str,
    options: &[Choice],
    value: &str,
    style: TabStyle,
    panel: Panel,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let page_scroll_handle = matches!(style, TabStyle::Page).then(|| {
        window
            .use_keyed_state(
                SharedString::from(format!("ui-tabs-page-scroll-{id}")),
                cx,
                |_, _| ScrollHandle::new(),
            )
            .read(cx)
            .clone()
    });
    let items = options.iter().enumerate().map(|(index, choice)| {
        let active = choice.value == value;
        let event_id = id.to_owned();
        let choice_value = choice.value.clone();
        match style {
            TabStyle::Sidebar => {
                let ts = if active { theme::TYPE_CONTROL_STRONG } else { theme::TYPE_CONTROL };
                style_text(div(), ts)
                    .id(SharedString::from(format!("ui-tab-{id}-{index}")))
                    .w_full()
                    .h(px(theme::CTL_H))
                    .px(px(theme::SPACE_10))
                    .rounded(px(theme::R_SM))
                    .border_1()
                    .when(active, |d| {
                        d.bg(col(theme::ACCENT_SOFT))
                            .border_color(col(theme::ACCENT_BORDER))
                            .text_color(col(theme::ACCENT))
                    })
                    .when(!active, |d| {
                        d.text_color(col(theme::MUTED))
                            .hover(|d| d.bg(col(theme::ISLAND_RAISED)).text_color(col(theme::INK_STRONG)))
                    })
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_9))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dispatch_event(
                            Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                            window,
                            cx,
                        );
                    }))
                    .when_some(choice.icon.clone(), |d, path| {
                        d.child(
                            spin_icon(is_spinner(&path), svg()
                                .path(path)
                                .size(px(theme::ICO_SM))
                                .flex_shrink_0()
                                .text_color(col(if active { theme::ACCENT } else { theme::MUTED }))),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(choice.label.clone()),
                    )
            }
            TabStyle::Page => {
                let ts = if active { theme::TYPE_CAPTION_STRONG } else { theme::TYPE_CAPTION_MEDIUM };
                style_text(div(), ts)
                    .id(SharedString::from(format!("ui-tab-{id}-{index}")))
                    .h(px(theme::CTL_H))
                    .px(px(theme::SPACE_11))
                    .rounded(px(theme::R_SM))
                    .border_1()
                    .when(active, |d| {
                        d.bg(col(theme::ACCENT_SOFT))
                            .border_color(col(theme::ACCENT_BORDER))
                            .text_color(col(theme::ACCENT))
                    })
                    .when(!active, |d| {
                        d.text_color(col(theme::MUTED))
                            .hover(|d| d.bg(col(theme::ISLAND_RAISED)).text_color(col(theme::INK_STRONG)))
                    })
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_6))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dispatch_event(
                            Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                            window,
                            cx,
                        );
                    }))
                    .when_some(choice.icon.clone(), |d, path| {
                        d.child(
                            spin_icon(is_spinner(&path), svg()
                                .path(path)
                                .size(px(theme::ICO_XS))
                                .flex_shrink_0()
                                .text_color(col(if active { theme::ACCENT } else { theme::MUTED }))),
                        )
                    })
                    .child(
                        div()
                            .max_w(px(theme::PAGE_TAB_MAX_W))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(choice.label.clone()),
                    )
            }
            TabStyle::Panel => {
                let ts = if active { theme::TYPE_CONTROL_STRONG } else { theme::TYPE_CONTROL };
                let (title_part, count_part) = if id == "layers:tabs"
                    && let Some((head, tail)) = choice.label.rsplit_once(' ')
                    && tail.chars().all(|c| c.is_ascii_digit())
                {
                    (head.to_owned(), Some(tail.to_owned()))
                } else {
                    (choice.label.clone(), None)
                };
                style_text(div(), ts)
                    .id(SharedString::from(format!("ui-tab-{id}-{index}")))
                    .flex_1()
                    .min_w_0()
                    .h(px(theme::CTL_SM))
                    .px(px(theme::SPACE_10))
                    .rounded(px(theme::R_XS))
                    .when(active, |d| {
                        d.bg(col(theme::ISLAND_RAISED)).text_color(col(theme::INK_STRONG))
                    })
                    .when(!active, |d| {
                        d.text_color(col(theme::MUTED))
                            .hover(|d| d.bg(col(theme::ISLAND_SOLID)).text_color(col(theme::INK)))
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(theme::SPACE_6))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dispatch_event(
                            Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                            window,
                            cx,
                        );
                    }))
                    .when_some(choice.icon.clone(), |d, path| {
                        d.child(
                            spin_icon(is_spinner(&path), svg()
                                .path(path)
                                .size(px(theme::ICO_XS))
                                .flex_shrink_0()
                                .text_color(col(if active { theme::INK_STRONG } else { theme::MUTED }))),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(title_part),
                    )
                    .when_some(count_part, |d, count| {
                        d.child(
                            style_tnum(div(), theme::TYPE_CAPTION)
                                .min_w(px(theme::TAB_COUNT_W))
                                .text_left()
                                .flex_shrink_0()
                                .text_color(col(theme::SUBTLE))
                                .child(count),
                        )
                    })
            }
        }
    });
    match style {
        TabStyle::Sidebar => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .children(items)
            .into_any_element(),
        TabStyle::Page => {
            let scroll_handle = page_scroll_handle.expect("page scroll handle");
            div()
                .id(SharedString::from(format!("ui-tabs-page-{id}")))
                .min_w_0()
                .overflow_x_scroll()
                .track_scroll(&scroll_handle)
                .on_scroll(move |e: &ScrollEvent, _, cx| {
                    let zoom_mod = e.modifiers.control
                        || (cfg!(target_os = "macos") && e.modifiers.platform);
                    if should_consume_horizontal_scroll(f32::from(scroll_handle.max_offset().x), zoom_mod) {
                        cx.stop_propagation();
                    }
                })
                .flex()
                .items_center()
                .gap(px(theme::SPACE_3))
                .children(items)
                .into_any_element()
        }
        TabStyle::Panel => div()
            .w_full()
            .p(px(theme::SPACE_3))
            .rounded(px(theme::R_SM))
            .bg(col(theme::WELL_BG))
            .border_1()
            .border_color(col(theme::LINE_SOFT))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_3))
            .children(items)
            .into_any_element(),
    }
}

/// Whether a horizontally scrollable strip inside a floating island should consume a wheel event
/// instead of letting it pass through to pan/zoom the canvas underneath.
fn should_consume_horizontal_scroll(max_offset_x: f32, zoom_modifier: bool) -> bool {
    !zoom_modifier && max_offset_x > 0.5
}

fn select_listbox_height(option_count: usize) -> f32 {
    let rows = option_count.max(1) as f32;
    let content = theme::SPACE_4 * 2.0
        + rows * theme::CTL_SM
        + (rows - 1.0) * theme::SPACE_2;
    content.min(theme::SELECT_LIST_MAX_H) + theme::BORDER_W * 2.0
}

fn resolve_select_anchor(
    trigger: Bounds<Pixels>,
    container: Bounds<Pixels>,
    option_count: usize,
) -> Anchor {
    let margin = px(theme::SPACE_8);
    let top_limit = container.top() + margin;
    let bottom_limit = container.bottom() - margin;
    let space_below = bottom_limit - trigger.bottom();
    let space_above = trigger.top() - top_limit;
    let needed_h = px(select_listbox_height(option_count) + theme::SPACE_5);
    let open_above = space_below < needed_h && space_above > space_below;

    let list_w = px(theme::SELECT_LIST_MIN_W);
    let align_right = trigger.right() - list_w >= container.left()
        || (trigger.left() + list_w > container.right()
            && (trigger.right() - container.left()) >= (container.right() - trigger.left()));

    match (open_above, align_right) {
        (false, false) => Anchor::TopLeft,
        (false, true) => Anchor::TopRight,
        (true, false) => Anchor::BottomLeft,
        (true, true) => Anchor::BottomRight,
    }
}

#[derive(IntoElement)]
struct SelectTrigger {
    id: ElementId,
    label: SharedString,
    tooltip: Option<SharedString>,
    min_w: f32,
    in_toolbar: bool,
    align_end: bool,
    selected: bool,
    open: bool,
    bounds_state: Entity<Option<Bounds<Pixels>>>,
    container: Bounds<Pixels>,
    option_count: usize,
    used_anchor: Anchor,
}

impl Selectable for SelectTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }

    fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

impl RenderOnce for SelectTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let active = self.open || self.selected;
        let bounds_state = self.bounds_state;
        let container = self.container;
        let option_count = self.option_count;
        let used_anchor = self.used_anchor;
        let open = self.open;
        let in_toolbar = self.in_toolbar;
        let idle_bg = if in_toolbar { theme::TOOLBAR_CTL_BG } else { theme::ISLAND_RAISED };
        let active_bg = if in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_HOVER };
        let idle_border = if in_toolbar { theme::TOOLBAR_CTL_LINE } else { theme::LINE };
        let hover_border = if in_toolbar { theme::TOOLBAR_LINE } else { theme::LINE_STRONG };
        let fg = if in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG };
        let chevron_fg = if in_toolbar { theme::TOOLBAR_INK } else { theme::MUTED };
        let mut el = div()
            .relative()
            .id(self.id)
            .w_full()
            .min_w(px(self.min_w))
            .h(px(if in_toolbar { theme::TOOLBAR_CTL_H } else { theme::CTL_H }))
            .pl(px(if in_toolbar { theme::SPACE_8 } else { theme::SPACE_11 }))
            .pr(px(if in_toolbar { theme::SPACE_6 } else { theme::SPACE_9 }))
            .rounded(px(if in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
            .bg(col(if active { active_bg } else { idle_bg }))
            .border_1()
            .border_color(col(if active { theme::ACCENT } else { idle_border }))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(if in_toolbar { theme::SPACE_4 } else { theme::SPACE_6 }))
            .cursor_pointer()
            .hover(move |d| d.bg(col(active_bg)).border_color(col(hover_border)))
            .active(|d| d.opacity(theme::OPACITY_PRESSED))
            .child(
                style_text(div(), theme::TYPE_CONTROL)
                    .when(self.align_end, |d| d.text_right())
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(col(fg))
                    .child(self.label),
            )
            .child(
                svg()
                    .path(if open { "chevron-up.svg" } else { "chevron-down.svg" })
                    .size(px(theme::ICO_XS))
                    .flex_shrink_0()
                    .text_color(col(chevron_fg)),
            )
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let prev = *bounds_state.read(cx);
                        if prev != Some(bounds) {
                            bounds_state.update(cx, |slot, _| *slot = Some(bounds));
                            if open
                                && resolve_select_anchor(bounds, container, option_count) != used_anchor
                            {
                                window.request_animation_frame();
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        if let Some(tip) = self.tooltip
            && !tip.is_empty()
            && !open
        {
            el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
        }
        el
    }
}

#[allow(clippy::too_many_arguments)]
/// Trigger width that fits the widest option label: padding, gap, chevron and border included.
/// The shell has no text measuring here, so it estimates on the generous side: a wide (CJK)
/// character counts as a full em, any other as 0.62 em.
fn widest_option_trigger_w(options: &[Choice]) -> f32 {
    let size = theme::TYPE_CONTROL.size;
    let label_w = |text: &str| -> f32 {
        text.chars().map(|c| if (c as u32) >= 0x2E80 { 1.0 } else { 0.62 }).sum::<f32>() * size
    };
    let widest = options.iter().map(|o| label_w(&o.label)).fold(0.0, f32::max);
    (widest + theme::SPACE_11 + theme::SPACE_9 + theme::SPACE_6 + theme::ICO_XS + 2.0).ceil()
}

fn render_select(
    studio: &Studio,
    id: &str,
    label: &str,
    options: &[Choice],
    value: &str,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let current_label = options
        .iter()
        .find(|choice| choice.value == value)
        .map(|choice| choice.label.clone())
        .unwrap_or_else(|| value.to_owned());
    let is_settings_row = (ctx.panel == Panel::Settings || id.starts_with("properties:text:")) && !label.is_empty() && !ctx.in_row;
    let trigger_min_w = if id == "properties:text:font" { theme::TEXT_FONT_W
    } else if id.starts_with("properties:text:") { theme::TEXT_SELECT_W
    } else if id == "sel:font-size" {
        theme::TOOLBAR_FONT_SIZE_W
    } else if id == "sel:font-family" {
        theme::TOOLBAR_FONT_FAMILY_W
    } else if id == "sel:note-style" {
        108.0
    } else if ctx.in_toolbar {
        theme::TOOLBAR_SELECT_MIN_W
    } else if id == "setting:textureBudget" {
        164.0
    } else if is_settings_row {
        112.0
    } else if ctx.panel == Panel::Share {
        // Single uniform select width across the Share dialog so every control ends on one edge.
        140.0
    } else {
        theme::SELECT_TRIGGER_MIN_W
    };
    let bounds_state = window.use_keyed_state(
        SharedString::from(format!("select-trigger-bounds-{id}")),
        cx,
        |_, _| None::<Bounds<Pixels>>,
    );
    let container = ctx
        .container_bounds
        .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), window.viewport_size()));
    let anchor = bounds_state
        .read(cx)
        .map(|tb| resolve_select_anchor(tb, container, options.len()))
        .unwrap_or(ctx.anchor);
    let initial_open = studio.core.popover_id() == Some(id);
    let trigger = SelectTrigger {
        id: SharedString::from(format!("ui-select-trigger-{id}")).into(),
        label: current_label.into(),
        tooltip: (ctx.in_toolbar && !label.is_empty()).then(|| SharedString::from(label.to_owned())),
        min_w: trigger_min_w,
        in_toolbar: ctx.in_toolbar,
        align_end: (id.starts_with("share:member:") || id.starts_with("share:guest:")) && id.ends_with(":role"),
        selected: false,
        open: false,
        bounds_state,
        container,
        option_count: options.len(),
        used_anchor: anchor,
    };
    let studio_weak = cx.entity().downgrade();
    let studio_close = cx.entity().downgrade();
    let panel = ctx.panel;
    let event_id = id.to_owned();
    let close_id = id.to_owned();
    let choices = Arc::new(options.to_vec());
    let current = value.to_owned();
    let is_font = matches!(id, "sel:font-family" | "properties:text:font");
    let font_scroll = window
        .use_keyed_state(SharedString::from(format!("select-font-scroll-{id}")), cx, |_, _| {
            UniformListScrollHandle::new()
        })
        .read(cx)
        .clone();
    let current_index = options.iter().position(|choice| choice.value == value).unwrap_or(0);
    if is_font && initial_open {
        font_scroll.scroll_to_item(current_index, ScrollStrategy::Center);
    }
    let scroll_on_open = font_scroll.clone();
    let list_min_w = if id == "sel:font-size" {
        theme::TOOLBAR_FONT_SIZE_LIST_MIN_W
    } else {
        theme::SELECT_LIST_MIN_W
    };
    let list_bg = if ctx.in_toolbar { theme::TOOLBAR_MENU_BG } else { theme::LISTBOX_BG };
    let list_line = if ctx.in_toolbar { theme::TOOLBAR_LINE } else { theme::LINE_STRONG };
    let list_fg = if ctx.in_toolbar { theme::TOOLBAR_INK } else { theme::INK };
    let row_hover_bg = if ctx.in_toolbar { theme::TOOLBAR_CTL_HOVER_BG } else { theme::ISLAND_HOVER };
    let row_hover_fg = if ctx.in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG };
    let pop_key = format!("ui-select-pop-{id}");
    let pop_key_track = pop_key.clone();
    let studio_open = studio_weak.clone();
    let picker = Popover::new(SharedString::from(pop_key))
        .default_open(initial_open)
        .anchor(anchor)
        .appearance(false)
        .offset(px(theme::SPACE_5))
        .bg(col(list_bg))
        .border_1()
        .border_color(col(list_line))
        .rounded(px(theme::MENU_R))
        .shadow(shadows(&theme::SHADOW_POPOVER))
        .on_open_change(move |next_open, window, cx| {
            track_local_popover(&studio_open, &pop_key_track, panel, *next_open, cx);
            if *next_open && is_font {
                scroll_on_open.scroll_to_item(current_index, ScrollStrategy::Center);
            }
            if !*next_open {
                let _ = studio_close.update(cx, |this, cx| {
                    if this.core.popover_id() == Some(close_id.as_str()) {
                        this.dispatch_event(Event::Run(Action::ClosePopover), window, cx);
                    }
                });
            }
        })
        .trigger(trigger)
        .content(move |_, window, cx| {
            let pop = cx.entity();
            let build_row = {
                let studio_weak = studio_weak.clone();
                let event_id = event_id.clone();
                let current = current.clone();
                std::rc::Rc::new(move |index: usize, choice: &Choice| {
                    let chosen = choice.value == current;
                    let is_remove = choice.value == "__remove__";
                    let is_expires = choice.value == "__expires__";
                    let studio = studio_weak.clone();
                    let pop = pop.clone();
                    let event_id = event_id.clone();
                    let choice_value = choice.value.clone();
                    style_text(div(), theme::TYPE_CONTROL)
                        .id(SharedString::from(format!("ui-select-opt-{event_id}-{index}")))
                        .w_full()
                        .h(px(theme::CTL_SM))
                        .px(px(theme::SPACE_9))
                        .when(is_expires, |d| d.mt(px(theme::SPACE_4)).border_t_1().border_color(col(theme::LINE)))
                        .rounded(px(theme::R_XS))
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_8))
                        .cursor_pointer()
                        // The font picker draws each family name in its own typeface.
                        .when(is_font, |d| d.font_family(SharedString::from(choice.label.clone())))
                        .when(chosen, |d| d.bg(col(theme::ACCENT_SOFT)).text_color(col(theme::ACCENT)))
                        .when(!chosen && is_remove, |d| {
                            d.text_color(col(theme::DANGER))
                                .hover(|d| d.bg(col(theme::DANGER_BG)).text_color(col(theme::DANGER)))
                        })
                        .when(!chosen && !is_remove, |d| {
                            d.text_color(col(list_fg))
                                .hover(move |d| d.bg(col(row_hover_bg)).text_color(col(row_hover_fg)))
                        })
                        .active(|d| d.opacity(theme::OPACITY_PRESSED))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            pop.update(cx, |state, cx| state.dismiss(window, cx));
                            let _ = studio.update(cx, |this, cx| {
                                this.dispatch_event(
                                    Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                                    window,
                                    cx,
                                );
                            });
                        })
                        .when_some(choice.icon.clone(), |d, path| {
                            d.child(
                                spin_icon(is_spinner(&path), svg()
                                    .path(path)
                                    .size(px(theme::ICO_SM))
                                    .flex_shrink_0()
                                    .text_color(col(if chosen { theme::ACCENT } else { theme::MUTED }))),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(choice.label.clone()),
                        )
                        .when(chosen, |d| {
                            d.child(
                                svg()
                                    .path("check.svg")
                                    .size(px(theme::ICO_XS))
                                    .flex_shrink_0()
                                    .text_color(col(theme::ACCENT)),
                            )
                        })
                })
            };
            let list = style_text(div(), theme::TYPE_CONTROL)
                .id(SharedString::from(format!("ui-select-list-{event_id}")))
                .text_color(col(list_fg))
                .min_w(px(list_min_w))
                .max_w(px(theme::SELECT_LIST_MAX_W))
                .p(px(theme::SPACE_4))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
            if is_font {
                // Hundreds of installed families: only the visible rows are built, in a list of at most
                // 60% of the window that opens scrolled to the current family.
                let rows_h = choices.len() as f32 * theme::CTL_SM;
                let max_h = (f32::from(window.viewport_size().height) * 0.6).max(theme::CTL_SM * 4.0);
                let height = rows_h.min(max_h);
                let rows = {
                    let choices = choices.clone();
                    let build_row = build_row.clone();
                    uniform_list(
                        SharedString::from(format!("ui-select-font-rows-{event_id}")),
                        choices.len(),
                        move |range, _, _| {
                            range
                                .filter_map(|index| choices.get(index).map(|choice| build_row(index, choice)))
                                .collect::<Vec<_>>()
                        },
                    )
                    .track_scroll(&font_scroll)
                    .w(px(theme::FONT_LIST_W))
                    .h(px(height))
                };
                return list.w(px(theme::FONT_LIST_W + 2.0 * theme::SPACE_4)).child(rows).into_any_element();
            }
            list.max_h(px(theme::SELECT_LIST_MAX_H))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_2))
                .children(choices.iter().enumerate().map(|(index, choice)| build_row(index, choice)))
                .into_any_element()
        });
    if is_settings_row {
        if ctx.panel == Panel::Settings {
            let max_chars = options.iter().map(|o| o.label.chars().count()).max().unwrap_or(8);
            let est_w = (max_chars as f32 * 7.5 + 48.0).max(trigger_min_w);
            let force_stack = id
                .strip_prefix("setting:")
                .is_some_and(ref_core::panels::settings::control_on_own_line);
            return render_settings_row(label, None, picker.into_any_element(), est_w, ctx.container_width, force_stack);
        }
        return div()
            .w_full()
            .min_h(px(if id.starts_with("properties:text:") { theme::CTL_H } else { theme::SETTINGS_ROW_CONTENT_MIN_H }))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_16))
            .child(render_pref_copy(label, None))
            .child(div().flex_shrink_0().child(picker))
            .into_any_element();
    }
    div()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_4))
        .when(!ctx.in_row, |d| d.w_full())
        .when(ctx.in_row, |d| d.flex_shrink_0())
        .when(!ctx.in_toolbar && !label.is_empty(), |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                    .text_color(col(theme::MUTED))
                    .child(label.to_owned()),
            )
        })
        .child(picker)
        .into_any_element()
}

fn load_avatar_image(studio: &mut Studio, path: &str) -> Option<Arc<gpui_kit::Image>> {
    if path.is_empty() {
        return None;
    }
    if let Some(cached) = studio.avatar_cache.get(path) {
        return cached.clone();
    }
    let loaded = std::fs::read(path).ok().and_then(|bytes| {
        let format = crate::ui_custom::sniff_image_format(&bytes)?;
        Some(Arc::new(gpui_kit::Image::from_bytes(format, bytes)))
    });
    if studio.avatar_cache.len() > 128 {
        studio.avatar_cache.clear();
    }
    studio.avatar_cache.insert(path.to_owned(), loaded.clone());
    loaded
}

fn render_avatar(
    initials: &str,
    peer_index: u8,
    medium: bool,
    online: Option<bool>,
    ring_bg: Option<u32>,
    image: Option<Arc<gpui_kit::Image>>,
) -> Div {
    let fill = theme::PEER_COLORS[(peer_index as usize) % theme::PEER_COLORS.len()];
    let size = if medium { theme::AVATAR_MD } else { theme::AVATAR_SM };
    let ts = if medium { theme::TYPE_AVATAR_MD } else { theme::TYPE_AVATAR };
    let mut circle = if let Some(img_arc) = image {
        div()
            .size(px(size))
            .rounded(px(theme::R_PILL))
            .bg(col(fill))
            .overflow_hidden()
            .flex_shrink_0()
            .child(img(img_arc).size_full().object_fit(ObjectFit::Cover))
    } else {
        style_text(div(), ts)
            .size(px(size))
            .rounded(px(theme::R_PILL))
            .bg(col(fill))
            .text_color(col(theme::AVATAR_INK))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(initials.to_owned())
    };
    if let Some(ring) = ring_bg {
        circle = circle.border_2().border_color(col(ring));
    }
    let mut wrap = div().relative().flex().flex_shrink_0().child(circle);
    if let Some(is_online) = online {
        wrap = wrap.child(
            div()
                .absolute()
                .right(px(-theme::SPACE_1))
                .bottom(px(-theme::SPACE_1))
                .size(px(theme::PRESENCE_DOT_SIZE))
                .rounded(px(theme::R_PILL))
                .bg(col(if is_online { theme::LIVE } else { theme::PRESENCE_OFFLINE }))
                .border_2()
                .border_color(col(theme::PRESENCE_RING)),
        );
    }
    wrap
}

fn render_avatar_stack(
    studio: &mut Studio,
    id: &str,
    members: &[AvatarItem],
    panel: Panel,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let visible = members.len().min(theme::AVATAR_STACK_MAX);
    let overflow = members.len().saturating_sub(visible);
    let items: Vec<_> = members.iter().take(visible).enumerate().map(|(idx, member)| {
        let ring = if member.active { theme::ACCENT } else { theme::ISLAND_SOLID };
        let loaded = member.image.as_deref().and_then(|p| load_avatar_image(studio, p));
        let mut av = render_avatar(
            &member.initials,
            member.peer_index,
            false,
            member.online,
            Some(ring),
            loaded,
        )
        .id(SharedString::from(format!("ui-avstack-{id}-{idx}")));
        if idx > 0 {
            av = av.ml(px(-theme::AVATAR_OVERLAP));
        }
        if !member.id.is_empty() {
            let stack_id = id.to_owned();
            let peer_id = member.id.clone();
            av = av
                .cursor_pointer()
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dispatch_event(
                        Event::Ui(panel, stack_id.clone(), Value::Text(peer_id.clone())),
                        window,
                        cx,
                    );
                }));
        }
        if !member.name.is_empty() {
            let name = member.name.clone();
            av = av.tooltip(move |_, cx| build_tooltip(name.clone(), None, cx));
        }
        av
    }).collect();
    let more = (overflow > 0).then(|| {
        let tip = ref_core::ui::avatar_overflow_tooltip(overflow);
        style_tnum(div(), theme::TYPE_AVATAR)
            .id("ui-avstack-more")
            .ml(px(-theme::AVATAR_OVERLAP))
            .size(px(theme::AVATAR_SM))
            .rounded(px(theme::R_PILL))
            .bg(col(theme::ISLAND_RAISED))
            .border_2()
            .border_color(col(theme::ISLAND_SOLID))
            .text_color(col(theme::INK_STRONG))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx))
            .child(format!("+{overflow}"))
    });
    div()
        .px(px(theme::SPACE_3))
        .flex()
        .items_center()
        .children(items)
        .children(more)
        .into_any_element()
}

fn render_badge(id: &str, label: &str, tone: BadgeTone, icon: Option<&str>, dot: bool) -> Div {
    if id == "devices:add:icon" {
        if icon == Some("device-pair.svg") {
            return div().w(px(88.0)).h(px(30.0)).mb(px(theme::SPACE_6))
                .flex().items_center().justify_center().flex_shrink_0()
                .child(svg().path("device-pair.svg").w(px(88.0)).h(px(30.0)).text_color(col(theme::MUTED)));
        }
        let (fg, bg, border) = match tone {
            BadgeTone::Live => (theme::LIVE, theme::LIVE_SOFT, theme::LIVE_BORDER),
            BadgeTone::Danger => (theme::DANGER, theme::DANGER_BG, theme::DANGER_BORDER),
            BadgeTone::Warn => (theme::WARN, theme::WARN_SOFT, theme::WARN_BORDER),
            _ => (theme::MUTED, theme::WELL_BG, theme::LINE_STRONG),
        };
        return div().size(px(44.0)).mb(px(theme::SPACE_6)).rounded_full()
            .bg(col(bg)).border_1().border_color(col(border))
            .flex().items_center().justify_center().flex_shrink_0()
            .when_some(icon, |d, path| {
                d.child(ui_icon(svg().path(path.to_owned()).size(px(22.0)).text_color(col(fg)), path))
            });
    }
    // How many people wait to be let in, beside Share.
    if id == "topbar:share-count" {
        return div().min_w(px(theme::ICO)).h(px(theme::ICO)).px(px(theme::SPACE_4)).flex_shrink_0()
            .rounded_full().flex().items_center().justify_center()
            .bg(col(theme::DANGER_BG)).text_color(col(theme::DANGER))
            .text_size(px(theme::TYPE_BADGE.size))
            .child(label.to_owned());
    }
    // `.status-strip`: a toned dot and the whole status line, wrapping, no pill.
    if id == "share:status" {
        let dot_c = match tone {
            BadgeTone::Live => theme::LIVE,
            BadgeTone::Warn => theme::WARN,
            BadgeTone::Danger => theme::DANGER,
            BadgeTone::Gold => theme::ACCENT,
            _ => theme::SUBTLE,
        };
        return style_text(div(), theme::TYPE_CAPTION)
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_8))
            .text_color(col(theme::INK))
            .when(dot, |d| {
                d.child(div().size(px(8.0)).rounded_full().bg(col(dot_c)).flex_shrink_0())
            })
            .child(div().flex_1().min_w_0().line_height(relative(1.45)).child(label.to_owned()));
    }
    // `.session-left`: the live dot and the sharing line, no pill.
    if id == "lan:state" {
        let ink = if tone == BadgeTone::Live { theme::LIVE } else { theme::MUTED };
        return style_text(div(), theme::TYPE_CAPTION).flex().items_center().gap(px(theme::SPACE_6)).text_color(col(theme::INK))
            .when(dot, |d| d.child(div().size(px(theme::DOT_SIZE)).rounded_full().bg(col(ink))))
            .child(label.to_owned());
    }
    // `.foot-status`: a quiet line with its icon, no pill.
    if id == "lan:foot-status" {
        return style_text(div(), theme::TYPE_CAPTION).flex().items_center().gap(px(theme::SPACE_6)).text_color(col(theme::MUTED))
            .when_some(icon, |d, path| d.child(ui_icon(svg().path(path.to_owned()).size(px(theme::ICO_SM)).text_color(col(theme::MUTED)), &path)))
            .child(label.to_owned());
    }
    if id.starts_with("comments:entry:prio:") {
        let dot_col = match tone {
            BadgeTone::Danger => theme::DANGER,
            BadgeTone::Gold => theme::ACCENT,
            BadgeTone::Live => theme::LIVE,
            BadgeTone::Neutral => theme::COMMENT_PRIO_NOTE,
            BadgeTone::Warn => theme::WARN,
            BadgeTone::Peer(idx) => theme::PEER_COLORS[(idx as usize) % theme::PEER_COLORS.len()],
        };
        return style_text(div(), theme::TYPE_CHIP)
            .text_color(col(theme::INK))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_4))
            .whitespace_nowrap()
            .child(
                div()
                    .size(px(theme::DOT_SIZE))
                    .rounded(px(theme::R_PILL))
                    .bg(col(dot_col))
                    .flex_shrink_0(),
            )
            .child(label.to_owned());
    }
    if id == "about:update:status" {
        let dot_col = match tone {
            BadgeTone::Live => theme::LIVE,
            BadgeTone::Warn => theme::WARN,
            BadgeTone::Danger => theme::DANGER,
            BadgeTone::Gold => theme::ACCENT,
            BadgeTone::Peer(idx) => theme::PEER_COLORS[(idx as usize) % theme::PEER_COLORS.len()],
            BadgeTone::Neutral => theme::MUTED,
        };
        return style_text(div(), theme::TYPE_CONTROL_STRONG)
            .text_color(col(theme::INK_STRONG))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_8))
            .whitespace_nowrap()
            .when(dot, |d| {
                d.child(
                    div()
                        .size(px(theme::DOT_SIZE))
                        .rounded(px(theme::R_PILL))
                        .bg(col(dot_col))
                        .flex_shrink_0(),
                )
            })
            .when_some(icon, |d, path| {
                d.child(
                    spin_icon(is_spinner(&path), svg()
                        .path(path.to_owned())
                        .size(px(theme::ICO_SM))
                        .flex_shrink_0()
                        .text_color(col(theme::MUTED))),
                )
            })
            .child(label.to_owned());
    }
    if let Some(idx_str) = id.strip_prefix("versions:lane:")
        && let Ok(idx) = idx_str.parse::<usize>()
    {
        let dot_col = match tone {
            BadgeTone::Peer(p) => theme::PEER_COLORS[(p as usize) % theme::PEER_COLORS.len()],
            _ => theme::PEER_COLORS[idx % theme::PEER_COLORS.len()],
        };
        return style_text(div(), theme::TYPE_CAPTION)
            .text_color(col(theme::MUTED))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_6))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(
                div()
                    .size(px(theme::SPACE_8))
                    .rounded(px(theme::R_PILL))
                    .bg(col(dot_col))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .max_w(px(theme::LANE_TAG_MAX_W))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(label.to_owned()),
            );
    }
    if id == "versions:aside:hash" {
        return div()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_6))
            .flex_shrink_0()
            .when_some(icon, |d, path| {
                d.child(
                    spin_icon(is_spinner(&path), svg()
                        .path(path.to_owned())
                        .size(px(theme::ICO_SM))
                        .text_color(col(theme::MUTED))),
                )
            })
            .child(
                style_text(div(), theme::TYPE_MONO)
                    .text_color(col(theme::SUBTLE))
                    .whitespace_nowrap()
                    .child(label.to_owned()),
            );
    }
    if id == "import-progress:warn-title" {
        return style_text(div(), theme::TYPE_CONTROL_STRONG)
            .text_color(col(theme::INK_STRONG))
            .flex()
            .items_center()
            .gap(px(7.0))
            .whitespace_nowrap()
            .when_some(icon, |d, path| {
                d.child(
                    spin_icon(is_spinner(&path), svg()
                        .path(path.to_owned())
                        .size(px(theme::ICO_SM))
                        .text_color(col(theme::WARN))),
                )
            })
            .child(label.to_owned());
    }
    if id == "import-progress:warn-dropped" {
        let fg = if tone == BadgeTone::Live { theme::LIVE } else { theme::DANGER };
        return style_tnum(div(), theme::TYPE_CAPTION_MEDIUM)
            .text_color(col(fg))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(label.to_owned());
    }
    if id.starts_with("import-progress:warning:") && id.ends_with(":icon") {
        return div()
            .pt(px(theme::SPACE_2))
            .flex_shrink_0()
            .when_some(icon, |d, path| {
                d.child(
                    spin_icon(is_spinner(&path), svg()
                        .path(path.to_owned())
                        .size(px(theme::ICO_XS))
                        .text_color(col(theme::WARN))),
                )
            });
    }
    if id == "toasts:busy:icon" {
        return div()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .when_some(icon, |d, path| {
                d.child(ui_icon(svg().path(path.to_owned()).size(px(theme::ICO)).text_color(col(theme::ACCENT)), &path))
            });
    }
    if id == "toasts:startup-error:icon" {
        return div()
            .size(px(theme::TOAST_ICO_SIZE))
            .rounded(px(theme::R_SM))
            .bg(col(theme::DANGER_BG))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .when_some(icon, |d, path| {
                d.child(ui_icon(svg().path(path.to_owned()).size(px(theme::ICO)).text_color(col(theme::DANGER)), &path))
            });
    }
    if id == "toasts:update-banner:badge" {
        let dot_col = match tone {
            BadgeTone::Live => theme::LIVE,
            BadgeTone::Gold => theme::ACCENT,
            BadgeTone::Warn => theme::WARN,
            BadgeTone::Danger => theme::DANGER,
            _ => theme::MUTED,
        };
        return style_tnum(div(), theme::TYPE_CONTROL)
            .text_color(col(theme::INK_STRONG))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_8))
            .whitespace_nowrap()
            .flex_shrink_0()
            .when(dot, |d| {
                d.child(div().size(px(theme::DOT_SIZE)).rounded(px(theme::R_PILL)).bg(col(dot_col)).flex_shrink_0())
            })
            .when_some(icon, |d, path| {
                d.child(ui_icon(svg().path(path.to_owned()).size(px(theme::ICO_SM)).flex_shrink_0().text_color(col(dot_col)), &path))
            })
            .child(label.to_owned());
    }
    if id == "empty:drop-hint:icon" {
        return div()
            .size(px(42.0))
            .rounded(px(theme::R_CARD))
            .bg(col(theme::ACCENT_SOFT))
            .border_1()
            .border_color(col(theme::ACCENT_BORDER))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .when_some(icon, |d, path| {
                d.child(ui_icon(svg().path(path.to_owned()).size(px(theme::ICO)).text_color(col(theme::ACCENT)), &path))
            });
    }
    if matches!(id, "empty:fan:1" | "empty:fan:2" | "empty:fan:3") {
        let fg = if id == "empty:fan:2" { theme::INK_STRONG } else { theme::MUTED };
        return div()
            .w(px(62.0))
            .h(px(76.0))
            .rounded(px(theme::R_CARD))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .shadow(shadows(&theme::SHADOW_ISLAND))
            .flex()
            .items_center()
            .justify_center()
            .when_some(icon, |d, path| {
                d.child(ui_icon(svg().path(path.to_owned()).size(px(theme::ICO)).text_color(col(fg)), &path))
            });
    }
    if id == "empty:drop-hint:file" {
        return style_text(div(), theme::TYPE_CAPTION)
            .text_size(px(11.5))
            .max_w(px(theme::DROP_FILE_MAX_W))
            .h(px(28.0))
            .px(px(theme::SPACE_10))
            .rounded(px(theme::R_SM))
            .bg(col(theme::ISLAND_SOLID_FLOAT))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .shadow(shadows(&theme::SHADOW_POPOVER))
            .text_color(col(theme::INK_STRONG))
            .flex()
            .items_center()
            .gap(px(7.0))
            .whitespace_nowrap()
            .when_some(icon, |d, path| {
                d.child(ui_icon(svg().path(path.to_owned()).size(px(theme::ICO_SM)).flex_shrink_0().text_color(col(theme::MUTED)), &path))
            })
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(label.to_owned()),
            );
    }
    if id == "empty:drop-hint:extra" {
        return style_tnum(div(), theme::TYPE_BADGE)
            .px(px(theme::SPACE_6))
            .py(px(theme::SPACE_1))
            .rounded(px(theme::R_PILL))
            .bg(col(theme::ISLAND_RAISED))
            .border_1()
            .border_color(col(theme::LINE_STRONG))
            .text_color(col(theme::INK_STRONG))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(label.to_owned());
    }
    if matches!(id, "toasts:access-request:icon" | "toasts:access-wait:icon" | "toasts:invite-ask:icon" | "toasts:board-gone:icon" | "toasts:board-offer:icon") {
        return div()
            .size(px(theme::TOAST_ICO_SIZE))
            .rounded(px(theme::R_SM))
            .bg(col(theme::ISLAND_RAISED))
            .border_1()
            .border_color(col(theme::LINE))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .when_some(icon, |d, path| {
                d.child(
                    spin_icon(is_spinner(&path), svg()
                        .path(path.to_owned())
                        .size(px(theme::ICO))
                        .text_color(col(theme::INK))),
                )
            });
    }
    let is_quiet_pill = id == "camera:snap";
    let is_v_tag = id == "versions:aside:tag";
    let is_size_pill = id == "import-progress:size";
    let is_status_ink = id == "lan:state";
    let is_peer_activity = id.starts_with("lan:peer:") && id.ends_with(":activity");
    let is_caption_pill = is_peer_activity;
    let (bg, border, fg, dot_color) = if is_quiet_pill {
        (theme::ISLAND_QUIET_BG, theme::LINE_SOFT, theme::MUTED, theme::MUTED)
    } else if is_size_pill {
        (theme::WELL_BG, theme::LINE, theme::MUTED, theme::MUTED)
    } else if is_status_ink {
        let dot_c = match tone {
            BadgeTone::Live => theme::LIVE,
            BadgeTone::Warn => theme::WARN,
            BadgeTone::Danger => theme::DANGER,
            BadgeTone::Gold => theme::ACCENT,
            _ => theme::MUTED,
        };
        (theme::ISLAND_RAISED, theme::LINE, theme::INK, dot_c)
    } else {
        match tone {
            BadgeTone::Neutral => (theme::ISLAND_RAISED, theme::LINE, theme::MUTED, theme::MUTED),
            BadgeTone::Gold => (theme::ACCENT_SOFT, theme::ACCENT_BORDER, theme::ACCENT, theme::ACCENT),
            BadgeTone::Live => (theme::LIVE_SOFT, theme::LIVE_BORDER, theme::LIVE, theme::LIVE),
            BadgeTone::Warn => (theme::WARN_SOFT, theme::WARN_BORDER, theme::WARN, theme::WARN),
            BadgeTone::Danger => (theme::DANGER_BG, theme::DANGER_BORDER, theme::DANGER, theme::DANGER),
            BadgeTone::Peer(idx) => {
                let p = theme::PEER_COLORS[(idx as usize) % theme::PEER_COLORS.len()];
                (theme::ISLAND_RAISED, theme::LINE, theme::MUTED, p)
            }
        }
    };
    let ts = if is_quiet_pill || is_caption_pill || is_status_ink {
        theme::TYPE_CAPTION
    } else if is_size_pill {
        theme::TYPE_KBD
    } else {
        theme::TYPE_BADGE
    };
    let mut pill = style_tnum(div(), ts)
        .when(is_size_pill, |d| {
            d.font_weight(FontWeight::NORMAL).min_w(px(theme::BYTES_BADGE_MIN_W)).justify_center()
        })
        .when(is_peer_activity, |d| d.min_w(px(theme::PEER_ACTIVITY_W)).justify_center())
        .h(px(if is_quiet_pill {
            theme::AVATAR_SM
        } else if is_v_tag {
            theme::TAG_H
        } else {
            theme::BADGE_H
        }))
        .px(px(if is_quiet_pill {
            theme::SPACE_9
        } else if is_v_tag {
            theme::SPACE_6
        } else {
            theme::SPACE_8
        }))
        .rounded(px(if is_quiet_pill {
            theme::R_SM
        } else if is_v_tag {
            theme::R_CHIP
        } else {
            theme::R_PILL
        }))
        .bg(col(bg))
        .border_1()
        .border_color(col(border))
        .text_color(col(fg))
        .flex()
        .items_center()
        .gap(px(if is_quiet_pill { theme::SPACE_6 } else { theme::SPACE_5 }))
        .whitespace_nowrap()
        .flex_shrink_0();
    if dot {
        pill = pill.child(
            div()
                .size(px(theme::DOT_SIZE))
                .rounded(px(theme::R_PILL))
                .bg(col(dot_color))
                .flex_shrink_0(),
        );
    }
    if let Some(path) = icon {
        pill = pill.child(
            spin_icon(is_spinner(&path), svg()
                .path(path.to_owned())
                .size(px(theme::ICO_XS))
                .flex_shrink_0()
                .text_color(col(fg))),
        );
    }
    if id == "topbar:following:label" {
        return pill.child(
            div()
                .max_w(px(theme::FOLLOW_LABEL_MAX_W))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(label.to_owned()),
        );
    }
    pill.child(label.to_owned())
}

/// Split a display shortcut into key cells: multi-char ASCII tokens (`F2`, `Esc`, `Ctrl`, `1:1`) stay
/// grouped in one auto-width cell; every modifier/arrow/symbol/single letter gets its own fixed cell.
fn split_shortcut_cells(keys: &str) -> Vec<&str> {
    let mut cells = Vec::new();
    let trimmed = keys.trim();
    if trimmed.is_empty() {
        return cells;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &trimmed[i..];
        let Some(ch) = rest.chars().next() else { break };
        if ch.is_whitespace() || (ch == '+' && trimmed.len() > 1) {
            i += ch.len_utf8();
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            let start = i;
            let mut end = i + ch.len_utf8();
            while end < bytes.len() {
                let nb = bytes[end];
                if nb.is_ascii_alphanumeric() || nb == b':' {
                    end += 1;
                } else {
                    break;
                }
            }
            let token = &trimmed[start..end];
            if token.len() > 1 && token.chars().all(|c| c.is_ascii_alphanumeric() || c == ':') {
                cells.push(token);
                i = end;
            } else {
                cells.push(&trimmed[start..start + ch.len_utf8()]);
                i = start + ch.len_utf8();
            }
        } else {
            cells.push(&trimmed[i..i + ch.len_utf8()]);
            i += ch.len_utf8();
        }
    }
    cells
}

/// Measure the natural advance width of `text` using GPUI's active text system.
fn measure_text_px(
    text: &str,
    font_family: &'static str,
    size: f32,
    weight: FontWeight,
    window: &Window,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: text.len(),
        font: Font {
            family: font_family.into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight,
            style: FontStyle::Normal,
        },
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(window.text_system().shape_line(text.to_owned().into(), px(size), &[run], None).width)
}

/// Measure the outer width of a menu surface so every row fits without truncating
/// (`icon + label natural width + >=24px gap + shortcut cells or chevron/check + padding`),
/// clamping only between `min_w` and `max_w` (window width minus margins).
pub(crate) fn measure_menu_width(
    node: &Node,
    extra_labels: &[String],
    min_w: f32,
    max_w: f32,
    window: &Window,
) -> f32 {
    let row_pad = 2.0 * theme::SPACE_9;
    let ctrl_weight = FontWeight(theme::TYPE_CONTROL.weight as f32);
    let cap_weight = FontWeight(theme::TYPE_CAPTION_STRONG.weight as f32);
    let mut widest = 0.0_f32;
    for child in &node.children {
        let w = match &child.widget {
            Widget::Button { label, icon, shortcut, selected, danger, swatch, .. } => {
                let left = if icon.is_some() || swatch.is_some() {
                    theme::ICO_SM + theme::SPACE_8
                } else {
                    0.0
                };
                let label_w = measure_text_px(label, theme::FONT_SANS, theme::TYPE_CONTROL.size, ctrl_weight, window);
                let trailing = if shortcut.as_deref() == Some(">") {
                    theme::MENU_KBD_GAP + theme::ICO_XS
                } else {
                    let mut t = 0.0_f32;
                    if child.checked.is_some() {
                        t += theme::SPACE_8 + theme::ICO_SM + 2.0;
                    } else if *selected && !*danger {
                        t += theme::SPACE_8 + theme::ICO_XS;
                    }
                    if let Some(sc) = shortcut.as_deref().filter(|s| !s.is_empty()) {
                        let cells = split_shortcut_cells(sc);
                        let cells_w: f32 = cells
                            .iter()
                            .map(|c| {
                                measure_text_px(
                                    c,
                                    theme::FONT_SANS,
                                    theme::TYPE_KBD_MENU.size,
                                    FontWeight::NORMAL,
                                    window,
                                )
                                // Key symbols (⌥⇧⌘↑) are not in the sans face: unfallen shaping under-reports
                                // them, while the renderer falls back to a ~1em symbol glyph.
                                .max(theme::TYPE_KBD_MENU.size)
                            })
                            .sum();
                        let gaps = theme::MENU_KBD_CELL_GAP * cells.len().saturating_sub(1) as f32;
                        // Row flex gap (SPACE_8) + the cells' own left padding (MENU_KBD_GAP).
                        t += theme::SPACE_8 + theme::MENU_KBD_GAP + cells_w + gaps;
                    }
                    t
                };
                row_pad + left + label_w + trailing
            }
            Widget::Text { text, .. } => {
                let s = if child.id.starts_with("ctx:sec:") { text.to_uppercase() } else { text.clone() };
                row_pad + measure_text_px(&s, theme::FONT_SANS, theme::TYPE_CAPTION_STRONG.size, cap_weight, window)
            }
            Widget::Row { gap, .. } if child.id == "ctx:reactions" => {
                2.0 * theme::SPACE_4
                    + child.children.len() as f32 * theme::CTL_SM
                    + child.children.len().saturating_sub(1) as f32 * gap
            }
            _ => 0.0,
        };
        widest = widest.max(w);
    }
    for label in extra_labels {
        let w = row_pad
            + theme::ICO_SM
            + theme::SPACE_8
            + measure_text_px(label, theme::FONT_SANS, theme::TYPE_CONTROL.size, ctrl_weight, window);
        widest = widest.max(w);
    }
    let outer_pad = 2.0 * (theme::SPACE_5 + theme::BORDER_W) + 2.0;
    (widest + outer_pad).ceil().clamp(min_w.min(max_w), max_w)
}

/// Menu hotkey rendered as a tight row of centred key cells (13px, glyph's own advance, 1px gap),
/// right-aligned with at least `MENU_KBD_GAP` from the label so the last cell aligns across every row.
fn render_menu_kbd(keys: &str) -> Div {
    let mut row = div()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(theme::MENU_KBD_CELL_GAP))
        .flex_shrink_0()
        .pl(px(theme::MENU_KBD_GAP));
    for cell in split_shortcut_cells(keys) {
        let box_el = style_text(div(), theme::TYPE_KBD_MENU)
            .font_family(theme::FONT_SANS)
            .font_weight(FontWeight::NORMAL)
            .text_color(col(theme::MUTED))
            .h(px(18.0))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .flex_shrink_0();
        row = row.child(box_el.child(cell.to_owned()));
    }
    row
}

fn render_kbd_chip(keys: &str, boxed: bool) -> Div {
    if boxed {
        style_text(div(), theme::TYPE_KBD)
            .min_w(px(theme::KBD_MIN_W))
            .h(px(theme::KBD_H))
            .px(px(theme::SPACE_6))
            .rounded(px(theme::R_CHIP))
            .bg(col(theme::ISLAND_RAISED))
            .border_1()
            .border_color(col(theme::LINE))
            .text_color(col(theme::INK_STRONG))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(keys.to_owned())
    } else {
        style_text(div(), theme::TYPE_KBD)
            .font_weight(FontWeight::NORMAL)
            .text_color(col(theme::SUBTLE))
            .whitespace_nowrap()
            .flex_shrink_0()
            .child(keys.to_owned())
    }
}

#[allow(clippy::too_many_arguments)]
fn render_slider(
    studio: &mut Studio,
    id: &str,
    label: &str,
    value: f32,
    min: f32,
    max: f32,
    display: &str,
    disabled: bool,
    panel: Panel,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let span = (max - min).max(f32::EPSILON);
    let frac = ((value - min) / span).clamp(0.0, 1.0);
    let adjust_slider = id.starts_with("sel:adjust:") || id.starts_with("properties:adjust:");
    if matches!(id, "import-progress:bar" | "lan:transfer:bar" | "about:update:bar") {
        let lan = id == "lan:transfer:bar";
        let h = if id == "import-progress:bar" { theme::IMPORT_PROGRESS_H } else { theme::LAN_PROGRESS_H };
        return div()
            .w_full()
            .h(px(h))
            .rounded(px(theme::R_PILL))
            .bg(col(theme::ISLAND_RAISED))
            .overflow_hidden()
            .child(
                div()
                    .h_full()
                    .w(relative(frac))
                    .rounded(px(theme::R_PILL))
                    .bg(col(if lan { theme::LIVE } else { theme::ACCENT })),
            )
            .into_any_element();
    }
    let bounds_cell = studio
        .ui_sliders
        .entry(id.to_owned())
        .or_insert_with(|| Rc::new(Cell::new(None)))
        .clone();
    let measure_cell = bounds_cell.clone();
    let measure = canvas(
        move |area, _, _| measure_cell.set(Some(area)),
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .size_full();

    let fill = div()
        .h_full()
        .w(relative(frac))
        .rounded(px(theme::R_PILL))
        .bg(col(if adjust_slider { 0x8f969aff } else { theme::ACCENT }));
    let thumb_width = if adjust_slider { 9. } else { theme::SLIDER_THUMB_SIZE };
    let thumb = div()
        .w(px(thumb_width))
        .h(px(if adjust_slider { 17. } else { theme::SLIDER_THUMB_SIZE }))
        .ml(px(-thumb_width / 2.0))
        .rounded(px(theme::R_PILL))
        .bg(col(if adjust_slider { 0xe3e5e6ff } else { theme::INK_STRONG }))
        .when(!adjust_slider, |d| d.border_2().border_color(col(theme::ACCENT)))
        .shadow(shadows(&theme::SHADOW_SLIDER_THUMB))
        .flex_shrink_0();
    let track = div()
        .relative()
        .w_full()
        .h(px(theme::SLIDER_TRACK_H))
        .rounded(px(theme::R_PILL))
        .bg(col(theme::SLIDER_TRACK_BG))
        .flex()
        .items_center()
        .child(fill)
        .child(thumb);

    let event_id_down = id.to_owned();
    let down_bounds = bounds_cell;
    let fixed_width = match id {
        "player:seek" => Some(176.0),
        "player:volume" => Some(66.0),
        "overlay:opacity" => Some(theme::OVERLAY_SLIDER_W),
        _ => None,
    };
    let mut hit = div()
        .id(SharedString::from(format!("ui-slider-{id}")))
        .relative()
        .when_some(fixed_width, |d, w| d.w(px(w)).flex_shrink_0())
        .when(fixed_width.is_none(), |d| d.flex_1())
        .h(px(theme::CTL_SM))
        .flex()
        .items_center()
        .child(track)
        .child(measure);
    if fixed_width.is_some() && !label.is_empty() {
        let tip = label.to_owned();
        hit = hit.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
    }
    if disabled {
        hit = hit.opacity(theme::OPACITY_DISABLED).cursor_default();
    } else {
        hit = hit
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let drag = shell::SliderDrag {
                        panel,
                        id: event_id_down.clone(),
                        min,
                        max,
                        bounds: down_bounds.clone(),
                    };
                    this.shell_ui.dragging_slider = Some(drag.clone());
                    this.apply_slider_drag(&drag, e.position, window, cx);
                }),
            );
    }

    if id == "overlay:opacity" {
        return div()
            .px(px(theme::SPACE_6))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_6))
            .flex_shrink_0()
            .child(hit)
            .child(
                style_tnum(div(), theme::TYPE_MONO)
                    .min_w(px(theme::OVERLAY_OPACITY_W))
                    .text_right()
                    .text_color(col(theme::MUTED))
                    .whitespace_nowrap()
                    .flex_shrink_0()
                    .child(display.to_owned()),
            )
            .into_any_element();
    }

    if fixed_width.is_some() {
        return hit.into_any_element();
    }

    if id.starts_with("sel:color:") {
        return div().w_full().flex().items_center().gap(px(theme::SPACE_8))
            .child(style_text(div(), theme::TYPE_CAPTION).w(px(theme::SPACE_16)).text_color(col(theme::MUTED)).child(label.to_owned()))
            .child(hit)
            .child(style_text(div(), theme::TYPE_MONO).w(px(theme::COLOR_READOUT_W)).text_right().text_color(col(theme::INK)).child(display.to_owned()))
            .into_any_element();
    }
    let mut row = div()
        .w_full()
        .when(adjust_slider, |d| {
            if id.ends_with(":temperature") { d.flex_1().min_w_0() } else { d.pr(px(theme::CTL_H + theme::SPACE_6)) }
        })
        .when(id.starts_with("menu:filter:"), |d| d.px(px(theme::SPACE_8)).py(px(theme::SPACE_2)))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_10))
        .when(disabled, |d| d.opacity(theme::OPACITY_DISABLED));
    if !label.is_empty() {
        row = row.child(
            style_text(div(), theme::TYPE_CAPTION)
                .text_size(px(11.5))
                .min_w(px(theme::SLIDER_VALUE_W))
                .when(adjust_slider, |d| d.w(px(85.)).flex_shrink_0().text_right())
                .text_color(col(theme::MUTED))
                .child(label.to_owned()),
        );
    }
    row = row.child(hit);
    if !display.is_empty() {
        row = row.child(
            style_text(div(), theme::TYPE_MONO)
                .min_w(px(theme::SLIDER_VALUE_W))
                .h(px(theme::CTL_SM))
                .px(px(theme::SPACE_6))
                .rounded(px(theme::R_XS))
                .bg(col(theme::WELL_BG))
                .border_1()
                .border_color(col(theme::LINE))
                .text_color(col(theme::INK_STRONG))
                .flex()
                .items_center()
                .justify_end()
                .flex_shrink_0()
                .child(display.to_owned()),
        );
    }
    row.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_toast(
    studio: &mut Studio,
    node: &Node,
    title: &str,
    body: &str,
    tone: ToastTone,
    dismissible: bool,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let is_version_alert = matches!(node.id.as_str(), "toasts:version-alert" | "toasts:board-lock");
    let (ico_bg, ico_fg, icon_path, border) = match tone {
        ToastTone::Notice => (theme::LIVE_SOFT, theme::LIVE, "check.svg", theme::LINE_STRONG),
        ToastTone::Progress => (theme::ISLAND_RAISED, theme::MUTED, "spinner.svg", theme::LINE_STRONG),
        ToastTone::Warn => (
            theme::WARN_SOFT,
            theme::WARN,
            "shield-alert.svg",
            if is_version_alert { theme::LINE_STRONG } else { theme::WARN_BORDER },
        ),
        ToastTone::Error => (theme::DANGER_BG, theme::DANGER, "error-circle.svg", theme::DANGER_BORDER),
    };
    let action_ctx = RenderCtx { in_row: true, in_menu: false, in_vertical_dock: false, ..ctx };
    let actions = render_children(studio, &node.children, action_ctx, window, cx);
    let badge = div()
        .size(px(theme::TOAST_ICO_SIZE))
        .rounded(px(theme::R_SM))
        .bg(col(ico_bg))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(ui_icon(svg().path(icon_path).size(px(theme::ICO)).text_color(col(ico_fg)), &icon_path));
    let copy = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(if is_version_alert { theme::SPACE_1 } else { theme::SPACE_2 }))
        .child(
            style_tnum(div(), theme::TYPE_CONTROL_STRONG)
                .line_height(relative(1.3))
                .text_color(col(theme::INK_STRONG))
                .when(is_version_alert, |d| {
                    d.min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
                })
                .child(title.to_owned()),
        )
        .when(!body.is_empty(), |d| {
            d.child(
                style_text(div(), theme::TYPE_CAPTION)
                    .line_height(relative(1.38))
                    .text_color(col(theme::MUTED))
                    .when(is_version_alert, |d| {
                        d.min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
                    })
                    .child(body.to_owned()),
            )
        });
    let panel = ctx.panel;
    let dismiss_id = node.id.clone();
    div()
        .id(SharedString::from(format!("ui-toast-{}", node.id)))
        .when(is_version_alert, |d| {
            d.max_w(px(660.0))
                .pl(px(theme::SPACE_14))
                .pr(px(theme::SPACE_11))
                .py(px(theme::SPACE_9))
                .gap(px(theme::SPACE_12))
        })
        .when(!is_version_alert, |d| {
            // As wide as the message (up to the stack width), right-aligned in the stack.
            d.max_w(px(theme::TOAST_W))
                .ml_auto()
                .pl(px(theme::SPACE_10))
                .pr(px(theme::SPACE_8))
                .py(px(theme::SPACE_8))
                .gap(px(theme::SPACE_10))
        })
        .rounded(px(theme::R_MD))
        .bg(col(theme::ISLAND_SOLID))
        .border_1()
        .border_color(col(border))
        .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
        .flex()
        .items_center()
        .block_mouse_except_scroll()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(badge)
        .child(copy)
        .children(actions)
        .when(dismissible, |d| {
            d.child(
                div()
                    .id(SharedString::from(format!("ui-toast-close-{}", node.id)))
                    .size(px(theme::CTL_SM))
                    .rounded(px(theme::R_XS))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .cursor_pointer()
                    .tooltip(|_, cx| build_tooltip(ref_core::i18n::tr(ref_core::ui::DISMISS_TOOLTIP), None, cx))
                    .hover(|d| d.bg(col(theme::ISLAND_RAISED)))
                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dispatch_event(
                            Event::Ui(panel, dismiss_id.clone(), Value::Click),
                            window,
                            cx,
                        );
                    }))
                    .child(
                        svg()
                            .path("close.svg")
                            .size(px(theme::ICO_SM))
                            .text_color(col(theme::MUTED)),
                    ),
            )
        })
        .into_any_element()
}

fn blur_color_inputs(studio: &Studio, window: &mut Window, cx: &mut App) {
    if let Some(handle) = studio.shell_ui.popover_focus.clone() {
        handle.focus(window, cx);
    } else {
        window.blur(cx);
    }
}

fn color_marker_shadows() -> Vec<BoxShadow> {
    let mut out = Vec::with_capacity(2);
    out.push(BoxShadow {
        inset: false,
        color: col(theme::COLOR_MARKER_OUTLINE).into(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(theme::BORDER_W),
    });
    out.extend(shadows(&theme::SHADOW_COLOR_MARKER));
    out
}

#[allow(clippy::too_many_arguments)]
fn render_colors(
    studio: &mut Studio,
    id: &str,
    label: &str,
    swatches: &[Choice],
    value: &str,
    clearable: bool,
    hex_input: bool,
    spectrum: Option<ref_core::color::Spectrum>,
    error: &str,
    ctx: RenderCtx,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let is_clear = value.is_empty() || value.eq_ignore_ascii_case("transparent");
    let panel = ctx.panel;
    let mut out = if spectrum.is_none() {
        let swatch_items = swatches.iter().enumerate().map(|(index, choice)| {
            let chosen = !is_clear && value.eq_ignore_ascii_case(&choice.value);
            let event_id = id.to_owned();
            let choice_value = choice.value.clone();
            let tip = choice.label.clone();
            div()
                .id(SharedString::from(format!("ui-swatch-{id}-{index}")))
                .w_full()
                .h(px(22.0))
                .rounded(px(theme::R_CHIP))
                .bg(raw_col(frame::color(&choice.value)))
                .cursor_pointer()
                .border_1()
                .when(chosen, |d| d.border_color(col(theme::ACCENT)).shadow(focus_ring_shadow()))
                .when(!chosen, |d| d.border_color(col(theme::SWATCH_BORDER)))
                .tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx))
                .hover(|d| d.border_color(col(theme::INK_STRONG)))
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dispatch_event(
                        Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                        window,
                        cx,
                    );
                }))
        });
        let cols = if swatches.len() >= 8 { 8 } else { swatches.len().max(1) as u16 };
        let mut out = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .when(!label.is_empty(), |d| {
                d.child(
                    style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                        .text_color(col(theme::MUTED))
                        .child(label.to_owned()),
                )
            })
            .child(div().w_full().grid().grid_cols(cols).gap(px(theme::SPACE_5)).children(swatch_items));
        if clearable {
            let event_id = id.to_owned();
            let none_btn = style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                .id(SharedString::from(format!("ui-color-none-{id}")))
                .h(px(theme::CTL_SM))
                .px(px(theme::SPACE_8))
                .rounded(px(theme::R_XS))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_5))
                .cursor_pointer()
                .border_1()
                .border_color(col(if is_clear { theme::ACCENT_BORDER } else { theme::LINE }))
                .when(is_clear, |d| d.bg(col(theme::ACCENT_SOFT)).text_color(col(theme::ACCENT)))
                .when(!is_clear, |d| {
                    d.bg(col(theme::ISLAND_RAISED))
                        .text_color(col(theme::INK))
                        .hover(|d| d.bg(col(theme::ISLAND_HOVER)))
                })
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dispatch_event(
                        Event::Ui(panel, event_id.clone(), Value::Text(String::new())),
                        window,
                        cx,
                    );
                }))
                .child(
                    svg()
                        .path("fill-none.svg")
                        .size(px(theme::ICO_XS))
                        .flex_shrink_0()
                        .text_color(col(if is_clear { theme::ACCENT } else { theme::MUTED })),
                )
                .child(ref_core::i18n::tr(ref_core::panels::selection::NO_FILL));
            out = out.child(none_btn);
        }
        out
    } else {
        let spec = spectrum.expect("spectrum present");
        let sv_bounds = studio
            .ui_sliders
            .entry(format!("{id}:sv"))
            .or_insert_with(|| Rc::new(Cell::new(None)))
            .clone();
        let sv_measure = sv_bounds.clone();
        let sv_hue_rgba = spec.hue_rgba;
        let sv_canvas = canvas(
            move |area, _, _| sv_measure.set(Some(area)),
            move |bounds, _, window, _| {
                window.paint_quad(PaintQuad {
                    bounds,
                    corner_radii: Corners::default(),
                    background: linear_gradient(
                        90.0,
                        linear_color_stop(raw_col(theme::COLOR_SPECTRUM_WHITE), 0.0),
                        linear_color_stop(raw_col(sv_hue_rgba), 1.0),
                    ),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
                window.paint_quad(PaintQuad {
                    bounds,
                    corner_radii: Corners::default(),
                    background: linear_gradient(
                        180.0,
                        linear_color_stop(col(theme::COLOR_SPECTRUM_CLEAR), 0.0),
                        linear_color_stop(col(theme::COLOR_SPECTRUM_BLACK), 1.0),
                    ),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::Solid,
                });
            },
        )
        .size_full();
        let sv_marker = div()
            .absolute()
            .left(relative(spec.sat))
            .top(relative(1.0 - spec.val))
            .ml(px(-theme::COLOR_MARKER_SIZE / 2.0))
            .mt(px(-theme::COLOR_MARKER_SIZE / 2.0))
            .size(px(theme::COLOR_MARKER_SIZE))
            .rounded(px(theme::R_PILL))
            .bg(raw_col(spec.current_rgba))
            .border_2()
            .border_color(raw_col(theme::COLOR_MARKER_RING))
            .shadow(color_marker_shadows());
        let sv_id = id.to_owned();
        let sv_down_bounds = sv_bounds;
        let sv_box = div()
            .id(SharedString::from(format!("ui-color-sv-{id}")))
            .relative()
            .w_full()
            .h(px(theme::COLOR_SPECTRUM_H))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    blur_color_inputs(this, window, cx);
                    let drag = shell::ColorDrag {
                        panel,
                        base_id: sv_id.clone(),
                        kind: shell::ColorDragKind::Sv,
                        bounds: sv_down_bounds.clone(),
                    };
                    this.shell_ui.dragging_color = Some(drag.clone());
                    this.apply_color_drag(&drag, e.position, window, cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::COLOR_SPECTRUM_R))
                    .overflow_hidden()
                    .border_1()
                    .border_color(col(theme::SWATCH_BORDER))
                    .child(sv_canvas),
            )
            .child(sv_marker);

        let hue_bounds = studio
            .ui_sliders
            .entry(format!("{id}:hue"))
            .or_insert_with(|| Rc::new(Cell::new(None)))
            .clone();
        let hue_measure = hue_bounds.clone();
        let hue_canvas = canvas(
            move |area, _, _| hue_measure.set(Some(area)),
            |bounds, _, window, _| {
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let stops = ref_core::color::HUE_STOPS;
                for i in 0..6 {
                    let x0 = ox + w * (i as f32 / 6.0);
                    let x1 = ox + w * ((i + 1) as f32 / 6.0);
                    let seg_w = (x1 - x0) + if i < 5 { 0.5 } else { 0.0 };
                    window.paint_quad(PaintQuad {
                        bounds: Bounds { origin: point(px(x0), px(oy)), size: size(px(seg_w), px(h)) },
                        corner_radii: Corners::default(),
                        background: linear_gradient(
                            90.0,
                            linear_color_stop(raw_col(stops[i]), 0.0),
                            linear_color_stop(raw_col(stops[i + 1]), 1.0),
                        ),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                }
            },
        )
        .size_full();
        let hue_frac = (spec.hue / 360.0).clamp(0.0, 1.0);
        let hue_marker = div()
            .absolute()
            .left(relative(hue_frac))
            .top(px((theme::COLOR_HUE_H - theme::COLOR_MARKER_SIZE) / 2.0))
            .ml(px(-theme::COLOR_MARKER_SIZE / 2.0))
            .size(px(theme::COLOR_MARKER_SIZE))
            .rounded(px(theme::R_PILL))
            .bg(raw_col(spec.hue_rgba))
            .border_2()
            .border_color(raw_col(theme::COLOR_MARKER_RING))
            .shadow(color_marker_shadows());
        let hue_id = id.to_owned();
        let hue_down_bounds = hue_bounds;
        let hue_bar = div()
            .id(SharedString::from(format!("ui-color-hue-{id}")))
            .relative()
            .w_full()
            .h(px(theme::COLOR_HUE_H))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    blur_color_inputs(this, window, cx);
                    let drag = shell::ColorDrag {
                        panel,
                        base_id: hue_id.clone(),
                        kind: shell::ColorDragKind::Hue,
                        bounds: hue_down_bounds.clone(),
                    };
                    this.shell_ui.dragging_color = Some(drag.clone());
                    this.apply_color_drag(&drag, e.position, window, cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::R_PILL))
                    .overflow_hidden()
                    .border_1()
                    .border_color(col(theme::SWATCH_BORDER))
                    .child(hue_canvas),
            )
            .child(hue_marker);

        let mut out = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_8))
            .when(!label.is_empty(), |d| {
                d.child(
                    style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                        .text_color(col(theme::MUTED))
                        .child(label.to_owned()),
                )
            })
            .child(sv_box)
            .child(hue_bar);

        if !swatches.is_empty() {
            let swatch_items = swatches.iter().enumerate().map(|(index, choice)| {
                let chosen = !is_clear && value.eq_ignore_ascii_case(&choice.value);
                let event_id = format!("{id}:swatch");
                let choice_value = choice.value.clone();
                let tip = choice.label.clone();
                div()
                    .id(SharedString::from(format!("ui-swatch-{id}-{index}")))
                    .w_full()
                    .h(px(theme::SWATCH_SIZE))
                    .rounded(px(theme::R_CHIP))
                    .bg(raw_col(frame::color(&choice.value)))
                    .cursor_pointer()
                    .border_1()
                    .when(chosen, |d| d.border_color(col(theme::ACCENT)).shadow(focus_ring_shadow()))
                    .when(!chosen, |d| d.border_color(col(theme::SWATCH_BORDER)))
                    .tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx))
                    .hover(|d| d.border_color(col(theme::INK_STRONG)))
                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        blur_color_inputs(this, window, cx);
                        this.dispatch_event(
                            Event::Ui(panel, event_id.clone(), Value::Text(choice_value.clone())),
                            window,
                            cx,
                        );
                    }))
            });
            let cols = if swatches.len() >= 8 { 8 } else { swatches.len().max(1) as u16 };
            out = out.child(
                div()
                    .w_full()
                    .grid()
                    .grid_cols(cols)
                    .gap(px(theme::SPACE_5))
                    .children(swatch_items),
            );
        }

        let mut channel_rows = Vec::with_capacity(3);
        for (ch, ch_label) in ref_core::ui::RGB_CHANNELS.into_iter().enumerate() {
            let frac = (spec.rgb[ch] as f32 / 255.0).clamp(0.0, 1.0);
            let ch_key = format!("{id}:rgb:{ch}");
            let ch_bounds = studio
                .ui_sliders
                .entry(ch_key.clone())
                .or_insert_with(|| Rc::new(Cell::new(None)))
                .clone();
            let ch_measure = ch_bounds.clone();
            let measure = canvas(
                move |area, _, _| ch_measure.set(Some(area)),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full();
            let track = div()
                .relative()
                .w_full()
                .h(px(theme::SLIDER_TRACK_H))
                .rounded(px(theme::R_PILL))
                .bg(col(theme::SLIDER_TRACK_BG))
                .flex()
                .items_center()
                .child(
                    div()
                        .h_full()
                        .w(relative(frac))
                        .rounded(px(theme::R_PILL))
                        .bg(col(theme::ACCENT)),
                )
                .child(
                    div()
                        .size(px(theme::SLIDER_THUMB_SIZE))
                        .ml(px(-theme::SLIDER_THUMB_SIZE / 2.0))
                        .rounded(px(theme::R_PILL))
                        .bg(col(theme::INK_STRONG))
                        .border_2()
                        .border_color(col(theme::ACCENT))
                        .shadow(shadows(&theme::SHADOW_SLIDER_THUMB))
                        .flex_shrink_0(),
                );
            let base_for_drag = id.to_owned();
            let hit = div()
                .id(SharedString::from(format!("ui-color-ch-{id}-{ch}")))
                .relative()
                .flex_1()
                .h(px(theme::COLOR_CHANNEL_H))
                .flex()
                .items_center()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        blur_color_inputs(this, window, cx);
                        let drag = shell::ColorDrag {
                            panel,
                            base_id: base_for_drag.clone(),
                            kind: shell::ColorDragKind::Channel(ch),
                            bounds: ch_bounds.clone(),
                        };
                        this.shell_ui.dragging_color = Some(drag.clone());
                        this.apply_color_drag(&drag, e.position, window, cx);
                    }),
                )
                .child(track)
                .child(measure);
            let ch_val = spec.rgb[ch].to_string();
            let ch_input_state = ensure_input_live(
                studio,
                &ch_key,
                &ch_key,
                panel,
                &ch_val,
                "0",
                3,
                true,
                InputLive::Byte,
                window,
                cx,
            );
            let ch_focused = ch_input_state.read(cx).focus_handle(cx).is_focused(window);
            let ch_box = style_text(div(), theme::TYPE_MONO)
                .w(px(theme::COLOR_CHANNEL_W))
                .h(px(theme::COLOR_CHANNEL_H))
                .px(px(theme::SPACE_2))
                .rounded(px(theme::R_SWATCH))
                .flex_shrink_0()
                .flex()
                .items_center()
                .border_1()
                .border_color(col(if ch_focused { theme::ACCENT } else { theme::LIVE_LABEL_LINE }))
                .when(ch_focused, |d| d.bg(col(theme::WELL_BG)).shadow(focus_ring_shadow()))
                .when(!ch_focused, |d| d.hover(|h| h.bg(col(theme::WELL_BG)).border_color(col(theme::LINE))))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div().flex_1().min_w_0().child(
                        style_input(Input::new(&ch_input_state), theme::TYPE_MONO, theme::INK)
                            .px(px(theme::SPACE_2)),
                    ),
                );
            channel_rows.push(
                div()
                    .w_full()
                    .h(px(theme::COLOR_CHANNEL_H))
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_8))
                    .child(
                        style_text(div(), theme::TYPE_CAPTION)
                            .w(px(theme::SPACE_16))
                            .flex_shrink_0()
                            .text_color(col(theme::MUTED))
                            .child(ch_label),
                    )
                    .child(hit)
                    .child(ch_box),
            );
        }
        out = out.child(
            div()
                .w_full()
                .py(px(theme::SPACE_8))
                .border_t_1()
                .border_b_1()
                .border_color(col(theme::LINE_SOFT))
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_4))
                .children(channel_rows),
        );
        out
    };

    if hex_input || (clearable && spectrum.is_some()) {
        let mut row = div()
            .w_full()
            .h(px(theme::CTL_SM))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_6));
        if hex_input {
            let sample = if is_clear {
                checker_box(theme::CTL_SM, theme::R_XS).into_any_element()
            } else {
                div()
                    .size(px(theme::CTL_SM))
                    .rounded(px(theme::R_XS))
                    .bg(raw_col(spectrum.map_or_else(|| frame::color(value), |spec| spec.current_rgba)))
                    .border_1()
                    .border_color(col(theme::LINE_STRONG))
                    .flex_shrink_0()
                    .into_any_element()
            };
            let key = format!("{id}:hex");
            let display_val = if is_clear { "" } else { value };
            let placeholder = if clearable {
                ref_core::i18n::tr(ref_core::panels::selection::NO_FILL)
            } else {
                std::borrow::Cow::Borrowed(ref_core::ui::HEX_PLACEHOLDER)
            };
            let hex_state = ensure_input_live(
                studio,
                &key,
                &key,
                panel,
                display_val,
                &placeholder,
                16,
                true,
                InputLive::Hex6,
                window,
                cx,
            );
            let focused = hex_state.read(cx).focus_handle(cx).is_focused(window);
            let hex_box = style_text(div(), theme::TYPE_MONO)
                .flex_1()
                .min_w(px(theme::HEX_INPUT_MIN_W))
                .h(px(theme::CTL_SM))
                .px(px(theme::SPACE_4))
                .rounded(px(theme::R_XS))
                .bg(col(theme::WELL_BG))
                .border_1()
                .border_color(col(if focused { theme::ACCENT } else { theme::LINE }))
                .when(focused, |d| d.shadow(focus_ring_shadow()))
                .text_color(col(theme::INK_STRONG))
                .flex()
                .items_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div().flex_1().min_w_0().child(
                        style_input(Input::new(&hex_state), theme::TYPE_MONO, theme::INK_STRONG)
                            .px(px(theme::SPACE_4)),
                    ),
                );
            row = row.child(sample).child(hex_box);
        }
        if clearable && spectrum.is_some() {
            let event_id = format!("{id}:swatch");
            let none_btn = style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                .id(SharedString::from(format!("ui-color-none-{id}")))
                .h(px(theme::CTL_SM))
                .px(px(theme::SPACE_8))
                .rounded(px(theme::R_XS))
                .flex()
                .items_center()
                .flex_shrink_0()
                .cursor_pointer()
                .border_1()
                .border_color(col(if is_clear { theme::ACCENT_BORDER } else { theme::LINE }))
                .when(is_clear, |d| d.bg(col(theme::ACCENT_SOFT)).text_color(col(theme::ACCENT)))
                .when(!is_clear, |d| {
                    d.bg(col(theme::ISLAND_RAISED))
                        .text_color(col(theme::INK))
                        .hover(|d| d.bg(col(theme::ISLAND_HOVER)))
                })
                .active(|d| d.opacity(theme::OPACITY_PRESSED))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    blur_color_inputs(this, window, cx);
                    this.dispatch_event(
                        Event::Ui(panel, event_id.clone(), Value::Text(String::new())),
                        window,
                        cx,
                    );
                }))
                .child(ref_core::i18n::tr(ref_core::panels::selection::NO_FILL));
            row = row.child(none_btn);
        }
        out = out.child(row);
    }
    if !error.is_empty() {
        out = out.child(
            style_text(div(), theme::TYPE_CAPTION)
                .text_color(col(theme::DANGER))
                .child(error.to_owned()),
        );
    }
    if panel == Panel::Gallery {
        return div()
            .w(px(theme::TEXT_COLOR_W))
            .p(px(theme::SPACE_12))
            .rounded(px(theme::R_MD))
            .bg(col(theme::ISLAND_SOLID))
            .border_1()
            .border_color(col(theme::LINE))
            .child(out)
            .into_any_element();
    }
    out.into_any_element()
}

fn checker_box(size_px: f32, radius: f32) -> Div {
    let half = size_px / 2.;
    div()
        .size(px(size_px))
        .rounded(px(radius))
        .overflow_hidden()
        .flex()
        .flex_col()
        .border_1()
        .border_color(col(theme::LINE))
        .flex_shrink_0()
        .child(
            div()
                .flex()
                .child(div().size(px(half)).bg(col(theme::SUBTLE)))
                .child(div().size(px(half)).bg(col(theme::INK))),
        )
        .child(
            div()
                .flex()
                .child(div().size(px(half)).bg(col(theme::INK)))
                .child(div().size(px(half)).bg(col(theme::SUBTLE))),
        )
}

#[derive(IntoElement)]
struct PopTrigger {
    id: ElementId,
    selected: bool,
    open: bool,
    disabled: bool,
    danger: bool,
    square: bool,
    color_well: bool,
    avatar: bool,
    in_toolbar: bool,
    raised: bool,
    height: f32,
    hover_bg: u32,
    tooltip: Option<SharedString>,
    child: AnyElement,
    measure: Option<AnyElement>,
}

impl Selectable for PopTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }

    fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

impl RenderOnce for PopTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let on = self.selected || self.open;
        if self.avatar {
            let mut el = div()
                .id(self.id)
                .rounded(px(theme::R_PILL))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .cursor_pointer()
                .when(on, |d| d.shadow(focus_ring_shadow()))
                .active(|d| d.opacity(theme::OPACITY_PRESSED));
            if let Some(tip) = self.tooltip
                && !tip.is_empty()
            {
                el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
            }
            return el.child(self.child);
        }
        if self.color_well {
            let mut el = div()
                .id(self.id)
                .h(px(self.height))
                .rounded(px(theme::R_SM))
                .bg(col(theme::ISLAND_RAISED))
                .border_1()
                .border_color(col(if self.selected || on { theme::ACCENT } else { theme::LINE }))
                .when(self.selected || on, |d| d.shadow(focus_ring_shadow()))
                .overflow_hidden()
                .flex()
                .items_center()
                .flex_shrink_0();
            if let Some(tip) = self.tooltip
                && !tip.is_empty()
            {
                el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
            }
            if self.disabled {
                el = el.opacity(theme::OPACITY_DISABLED).cursor_default();
            } else {
                el = el
                    .cursor_pointer()
                    .when(!on, |d| {
                        d.hover(|h| h.bg(col(theme::ISLAND_HOVER)).border_color(col(theme::LINE_STRONG)))
                    })
                    .active(|d| d.opacity(theme::OPACITY_PRESSED));
            }
            return el.child(self.child);
        }
        let mut el = style_text(div(), theme::TYPE_CONTROL)
            .id(self.id)
            .h(px(self.height))
            .rounded(px(if self.in_toolbar { theme::TOOLBAR_CTL_R } else { theme::R_SM }))
            .border_1()
            .when(on, |d| d.border_color(col(theme::ACCENT_BORDER)))
            .when(!on && self.raised && self.in_toolbar, |d| {
                d.bg(col(theme::TOOLBAR_CTL_BG)).border_color(col(theme::TOOLBAR_CTL_LINE))
            })
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .flex_shrink_0();
        if self.square {
            el = el.w(px(self.height));
        } else {
            el = el.px(px(if self.in_toolbar { theme::SPACE_6 } else { theme::SPACE_9 }))
                .gap(px(if self.in_toolbar { theme::SPACE_4 } else { theme::SPACE_6 }));
        }
        if let Some(tip) = self.tooltip
            && !tip.is_empty()
        {
            el = el.tooltip(move |_, cx| build_tooltip(tip.clone(), None, cx));
        }
        if self.disabled {
            el = el.opacity(theme::OPACITY_DISABLED).cursor_default();
        } else {
            let fg = if self.danger {
                theme::DANGER
            } else if on {
                theme::ACCENT
            } else if self.in_toolbar {
                theme::TOOLBAR_INK
            } else if self.square {
                theme::MUTED
            } else {
                theme::INK
            };
            let hover_fg = if self.in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG };
            el = el
                .cursor_pointer()
                .text_color(col(fg))
                .when(on, |d| {
                    d.bg(col(theme::ACCENT_SOFT))
                        .hover(|d| d.bg(col(theme::ACCENT_SOFT_HOVER)))
                        .active(|d| d.opacity(theme::OPACITY_PRESSED))
                })
                .when(!on, |d| {
                    let hover_bg = self.hover_bg;
                    let raised_toolbar = self.raised && self.in_toolbar;
                    d.hover(move |d| {
                        let d = d.bg(col(hover_bg)).text_color(col(hover_fg));
                        if raised_toolbar { d.border_color(col(theme::TOOLBAR_LINE)) } else { d }
                    })
                    .active(|d| d.bg(col(theme::ACCENT_SOFT)).opacity(theme::OPACITY_PRESSED))
                });
        }
        el.child(self.child).when_some(self.measure, |el, measure| el.relative().child(measure))
    }
}

fn build_popover_trigger(
    studio: Option<&mut Studio>,
    trigger: &Node,
    open: bool,
    in_toolbar: bool,
    hover_bg: u32,
) -> (PopTrigger, bool) {
    let trigger_height = if in_toolbar { theme::TOOLBAR_CTL_H } else { theme::CTL_H };
    match &trigger.widget {
        Widget::IconButton { icon, tooltip, selected, disabled } => {
            let active = *selected || open;
            let idle_fg = if in_toolbar { theme::TOOLBAR_INK } else { theme::MUTED };
            // `sticker:<key>` is reaction art drawn from the core's polylines, not an SVG asset.
            let content = match ref_core::sticker::from_icon(icon) {
                Some(key) => ui_custom::render_sticker(key, theme::ICO_SM + 2.0),
                None => spin_icon(is_spinner(&icon), svg()
                    .path(icon.clone())
                    .size(px(theme::ICO_SM))
                    .text_color(col(if active { theme::ACCENT } else { idle_fg }))),
            };
            let widget = PopTrigger {
                id: SharedString::from(format!("ui-pop-trig-{}", trigger.id)).into(),
                selected: *selected,
                open,
                disabled: *disabled,
                danger: false,
                square: true,
                color_well: false,
                avatar: false,
                in_toolbar,
                raised: false,
                height: trigger_height,
                hover_bg,
                tooltip: (!open).then(|| tooltip.clone().into()),
                child: content,
                measure: None,
            };
            (widget, *disabled)
        }
        Widget::Avatar { initials, peer_index, medium, online, image } => {
            let loaded = studio.and_then(|s| image.as_deref().and_then(|p| load_avatar_image(s, p)));
            let content = render_avatar(initials, *peer_index, *medium, *online, None, loaded).into_any_element();
            let widget = PopTrigger {
                id: SharedString::from(format!("ui-pop-trig-{}", trigger.id)).into(),
                selected: false,
                open,
                disabled: false,
                danger: false,
                square: false,
                color_well: false,
                avatar: true,
                in_toolbar,
                raised: false,
                height: if *medium { theme::AVATAR_MD } else { theme::AVATAR_SM },
                hover_bg,
                tooltip: (!open).then(|| ref_core::i18n::tr(ref_core::panels::library::ACCOUNT_TOOLTIP).into()),
                child: content,
                measure: None,
            };
            (widget, false)
        }
        Widget::Button { label, icon, swatch, selected, disabled, danger, .. } => {
            if let Some(colour) = swatch {
                let is_clear = colour.is_empty() || colour.eq_ignore_ascii_case("transparent");
                let chip = if is_clear {
                    checker_box(theme::SPACE_18, theme::R_CHIP).into_any_element()
                } else {
                    div()
                        .size(px(theme::SPACE_18))
                        .rounded(px(theme::R_CHIP))
                        .bg(raw_col(frame::color(colour)))
                        .border_1()
                        .border_color(col(theme::SWATCH_BORDER))
                        .into_any_element()
                };
                let content = div()
                    .h_full()
                    .pl(px(theme::SPACE_6))
                    .pr(px(theme::SPACE_10))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(chip)
                    .child(
                        style_text(div(), theme::TYPE_CONTROL)
                            .text_color(col(theme::INK_STRONG))
                            .whitespace_nowrap()
                            .child(label.clone()),
                    )
                    .into_any_element();
                let widget = PopTrigger {
                    id: SharedString::from(format!("ui-pop-trig-{}", trigger.id)).into(),
                    selected: *selected,
                    open,
                    disabled: *disabled,
                    danger: *danger,
                    square: false,
                    color_well: true,
                    avatar: false,
                    in_toolbar,
                    raised: false,
                    height: trigger_height,
                    hover_bg,
                    tooltip: (!open).then(|| label.clone().into()),
                    child: content,
                    measure: None,
                };
                return (widget, *disabled);
            }
            let active = *selected || open;
            let icon_color = if *danger {
                theme::DANGER
            } else if active {
                theme::ACCENT
            } else if in_toolbar {
                theme::TOOLBAR_INK
            } else {
                theme::MUTED
            };
            let content = div()
                .flex()
                .items_center()
                .gap(px(theme::SPACE_6))
                .when_some(icon.clone(), |d, path| {
                    d.child(
                        spin_icon(is_spinner(&path), svg()
                            .path(path)
                            .size(px(theme::ICO_SM))
                            .flex_shrink_0()
                            .text_color(col(icon_color))),
                    )
                })
                .child(label.clone())
                .when(trigger.id == "sel:arrange:trigger", |d| d.child(svg().path("chevron-down.svg").size(px(theme::ICO_XS)).text_color(col(icon_color))))
                .into_any_element();
            let widget = PopTrigger {
                id: SharedString::from(format!("ui-pop-trig-{}", trigger.id)).into(),
                selected: *selected,
                open,
                disabled: *disabled,
                danger: *danger,
                square: false,
                color_well: false,
                avatar: false,
                in_toolbar,
                raised: trigger.id == "sel:arrange:trigger",
                height: trigger_height,
                hover_bg,
                tooltip: (!open).then(|| label.clone().into()),
                child: content,
                measure: None,
            };
            (widget, *disabled)
        }
        Widget::StrokeButton { label, text, width, length, paths, dots, height, color, arrow, selected, disabled } => {
            let content = div()
                .flex()
                .items_center()
                .gap(px(if in_toolbar { theme::SPACE_4 } else { theme::SPACE_6 }))
                .child(stroke_preview_canvas(*length, *height, *width, paths, dots, color))
                .child(
                    // Fixed slots: a new width or arrow never resizes the bar.
                    style_tnum(div(), theme::TYPE_CONTROL)
                        .min_w(px(theme::STROKE_VALUE_W))
                        .text_color(col(if in_toolbar { theme::TOOLBAR_INK } else { theme::INK_STRONG }))
                        .whitespace_nowrap()
                        .child(text.clone()),
                )
                .when(!arrow.is_empty(), |d| {
                    d.child(
                        style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                            .min_w(px(theme::STROKE_ARROW_W))
                            .flex()
                            .justify_center()
                            .text_color(col(if in_toolbar { theme::TOOLBAR_INK_SUBTLE } else { theme::MUTED }))
                            .child(arrow.clone()),
                    )
                })
                .into_any_element();
            let widget = PopTrigger {
                id: SharedString::from(format!("ui-pop-trig-{}", trigger.id)).into(),
                selected: *selected,
                open,
                disabled: *disabled,
                danger: false,
                square: false,
                color_well: false,
                avatar: false,
                in_toolbar,
                raised: true,
                height: *height,
                hover_bg,
                tooltip: (!open).then(|| label.clone().into()),
                child: content,
                measure: None,
            };
            (widget, *disabled)
        }
        Widget::SwatchButton { label, swatch, style, selected, disabled } => {
            let chip = render_swatch_face(swatch, *style);
            let widget = PopTrigger {
                id: SharedString::from(format!("ui-pop-trig-{}", trigger.id)).into(),
                selected: *selected,
                open,
                disabled: *disabled,
                danger: false,
                square: true,
                color_well: false,
                avatar: false,
                in_toolbar,
                raised: false,
                height: trigger_height,
                hover_bg,
                tooltip: (!open).then(|| label.clone().into()),
                child: chip,
                measure: None,
            };
            (widget, *disabled)
        }
        _ => {
            let widget = PopTrigger {
                id: SharedString::from(format!("ui-pop-trig-{}", trigger.id)).into(),
                selected: false,
                open,
                disabled: false,
                danger: false,
                square: false,
                color_well: false,
                avatar: false,
                in_toolbar,
                raised: false,
                height: trigger_height,
                hover_bg,
                tooltip: None,
                child: div().child(trigger.id.clone()).into_any_element(),
                measure: None,
            };
            (widget, false)
        }
    }
}

/// Render the open Selection Bar Adjust Color popover at its core-computed window position
/// (above/below the bar, or beside the image when neither vertical side has room).
pub fn render_floating_adjust_popover(
    studio: &mut Studio,
    node: &Node,
    layout: ref_core::panels::selection::AdjustPopoverLayout,
    bar: [f32; 4],
    gap: f32,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let adjust_width = ref_core::panels::selection::ADJUST_POPOVER_WIDTH;
    let (anchor, anchor_y) = match layout.side {
        Some(ref_core::panels::selection::PopoverSide::Above) => (Anchor::BottomLeft, bar[1] - gap),
        Some(ref_core::panels::selection::PopoverSide::Below) => (Anchor::TopLeft, bar[1] + bar[3] + gap),
        None => (Anchor::TopLeft, layout.pos[1]),
    };
    let content_ctx = RenderCtx {
        panel: Panel::Selection,
        anchor,
        in_row: false,
        in_toolbar: false,
        in_menu: false,
        in_page: false,
        in_card: false,
        in_vertical_dock: false,
        flat_thumbs: false,
        container_width: adjust_width,
        container_bounds: None,
    };
    let items = render_children(studio, &node.children, content_ctx, window, cx);
    let chrome_pad = 2. * (theme::SPACE_12 + theme::BORDER_W);
    let max_h = (layout.max_height - chrome_pad).max(120.);
    let surface = style_text(div(), theme::TYPE_BODY)
        .text_color(col(theme::INK))
        .w(px(adjust_width))
        .p(px(theme::SPACE_12))
        .bg(col(theme::TOOLBAR_MENU_BG))
        .border_1()
        .border_color(col(theme::TOOLBAR_LINE))
        .rounded(px(theme::MENU_R))
        .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
        .occlude()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_8))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("adjust-color-scroll")
                .w_full()
                .max_h(px(max_h))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_8))
                .children(items),
        );
    anchored()
        .position(point(px(layout.pos[0]), px(anchor_y)))
        .anchor(anchor)
        .child(surface)
        .into_any_element()
}

fn popover_submenu_offset(menu: &Node, anchor: Option<&str>) -> f32 {
    let mut y = 0.0_f32;
    for child in &menu.children {
        if anchor.is_some_and(|id| child.id == id) {
            break;
        }
        y += match child.widget {
            Widget::Divider => theme::BORDER_W + theme::SPACE_4 * 2.0 + theme::SPACE_1,
            _ => theme::CTL_SM + theme::SPACE_1,
        };
    }
    y
}

/// Width of a menu column: the popover width, widened for checkbox rows.
pub(crate) fn menu_column_width(menu: &Node) -> f32 {
    let rows = &menu.children;
    if rows.iter().any(|r| r.checked.is_some()) {
        checkbox_menu_width(
            rows.iter().filter_map(|r| match &r.widget {
                Widget::Button { label, .. } if r.checked.is_some() => Some(label.chars().count()),
                _ => None,
            }),
            theme::POPOVER_MENU_W,
        )
    } else {
        theme::POPOVER_MENU_W
    }
}

/// Outer height of a menu column (padding, border and rows).
pub(crate) fn menu_column_height(menu: &Node) -> f32 {
    let rows = popover_submenu_offset(menu, None) - theme::SPACE_1;
    rows.max(0.0) + 2.0 * (theme::SPACE_5 + theme::BORDER_W)
}

/// Distance from a menu column's top edge to the top of the row `anchor`.
pub(crate) fn menu_column_row_top(menu: &Node, anchor: Option<&str>) -> f32 {
    theme::SPACE_5 + theme::BORDER_W + popover_submenu_offset(menu, anchor)
}

/// Paint one column of the floating More menu at its window rect.
fn more_menu_column(
    studio: &mut Studio,
    id: &'static str,
    menu: &Node,
    rect: [f32; 4],
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let ctx = RenderCtx {
        panel: Panel::Selection,
        anchor: Anchor::TopLeft,
        in_row: false,
        in_toolbar: false,
        in_menu: false,
        in_page: false,
        in_card: false,
        in_vertical_dock: false,
        flat_thumbs: false,
        container_width: rect[2],
        container_bounds: None,
    };
    let content = render_node(studio, menu, ctx, window, cx);
    let surface = style_text(div(), theme::TYPE_BODY)
        .id(id)
        .text_color(col(theme::TOOLBAR_INK))
        .w(px(rect[2]))
        .p(px(theme::SPACE_5))
        .bg(col(theme::TOOLBAR_MENU_BG))
        .border_1()
        .border_color(col(theme::TOOLBAR_LINE))
        .rounded(px(theme::MENU_R))
        .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(content);
    anchored()
        .position(point(px(rect[0]), px(rect[1])))
        .anchor(Anchor::TopLeft)
        .child(surface)
        .into_any_element()
}

/// The open More menu: the parent column and, beside its trigger row, the submenu column.
pub(crate) fn render_floating_more_menu(
    studio: &mut Studio,
    pop_node: &Node,
    layout: &crate::selection_bar::MoreLayout,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> Vec<AnyElement> {
    let mut out = Vec::with_capacity(2);
    if let Some(primary) = pop_node.children.first() {
        out.push(more_menu_column(studio, "sel-more-menu", primary, layout.parent, window, cx));
    }
    if let (Some(sub), Some(rect)) = (pop_node.children.get(1), layout.sub) {
        out.push(more_menu_column(studio, "sel-more-submenu", sub, rect, window, cx));
    }
    out
}

fn render_popover(
    studio: &mut Studio,
    node: &Node,
    trigger: &Node,
    open: bool,
    width: Option<f32>,
    ctx: RenderCtx,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let hover_bg = if ctx.in_toolbar {
        theme::TOOLBAR_CTL_HOVER_BG
    } else if ctx.in_card {
        theme::ISLAND_HOVER
    } else {
        theme::ISLAND_RAISED
    };
    let (mut pop_trigger, disabled) = build_popover_trigger(Some(studio), trigger, open, ctx.in_toolbar, hover_bg);

    if node.id == "sel:adjust:popover" {
        let measured_x = studio.selection_ui.adjust_trigger_x.clone();
        let bar_x = studio.selection_ui.bar_x;
        pop_trigger.measure = Some(canvas(
            move |bounds, window, _| {
                let x = f32::from(bounds.origin.x) - bar_x;
                if measured_x.get().is_none_or(|previous| (x - previous).abs() > 0.5) {
                    measured_x.set(Some(x));
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        ).absolute().inset_0().size_full().into_any_element());
        if disabled {
            return div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(pop_trigger)
                .into_any_element();
        }
        // The floating Adjust Color surface is rendered by `selection_bar` at the exact
        // core-computed window rect (above, below, or beside the image), so the trigger here
        // simply toggles it open/closed without binding to GPUI's trigger-relative Popover.
        let panel = ctx.panel;
        let trigger_id = trigger.id.clone();
        return div()
            .id("ui-sel-adjust-trigger")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, trigger_id.clone(), Value::Click), window, cx);
            }))
            .child(pop_trigger)
            .into_any_element();
    }
    if node.id == "sel:more:popover" {
        // The More menu is floated by `selection_bar` at a position computed once when it opens
        // (menu and submenu are separate surfaces); the trigger only reports its window rect and toggles.
        let cell = studio.selection_ui.more_trigger.clone();
        pop_trigger.measure = Some(canvas(
            move |bounds, window, _| {
                let rect = [
                    f32::from(bounds.origin.x),
                    f32::from(bounds.origin.y),
                    f32::from(bounds.size.width),
                    f32::from(bounds.size.height),
                ];
                if cell.get().is_none_or(|prev| prev.iter().zip(rect).any(|(a, b)| (a - b).abs() > 0.5)) {
                    cell.set(Some(rect));
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        ).absolute().inset_0().size_full().into_any_element());
        if disabled {
            return div()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(pop_trigger)
                .into_any_element();
        }
        let panel = ctx.panel;
        let trigger_id = trigger.id.clone();
        return div()
            .id("ui-sel-more-trigger")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.dispatch_event(Event::Ui(panel, trigger_id.clone(), Value::Click), window, cx);
            }))
            .child(pop_trigger)
            .into_any_element();
    }
    if disabled {
        return div()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(pop_trigger)
            .into_any_element();
    }
    let panel = ctx.panel;
    // The four grouped dock slots (Select, Shapes, Draw, Sticker) share one Preview-style icon palette.
    let palette = matches!(node.id.as_str(), "dock:select" | "dock:shapes" | "dock:draw" | "dock:sticker");
    let anchor = if node.id == "library:account" {
        Anchor::TopRight
    } else if palette {
        // Compact Preview-style palette opens centred above the slot.
        Anchor::BottomCenter
    } else if ctx.panel == Panel::Dock {
        Anchor::BottomLeft
    } else {
        ctx.anchor
    };
    let pop_id = node.id.clone();
    let content_pop_id = node.id.clone();
    let trigger_id = trigger.id.clone();
    let fallback_children = node.children.clone();
    let menu_width = match node.id.as_str() {
        "sel:arrange:popover" => theme::ARRANGE_MENU_W,
        _ => theme::POPOVER_MENU_W,
    };
    let menu_width = width.unwrap_or(menu_width);
    let colour = node.id.starts_with("sel:color:") || node.id == "sel:highlight:popover";
    let table_style = node.id == "sel:table-style:popover";
    let typography = node.id == "sel:typography:popover";
    let attach_link = node.id == "sel:attach-link:popover";
    let line = node.id == "sel:line:popover";
    let text_style = node.id == "sel:text-style:popover";
    let adjust = matches!(node.id.as_str(), "sel:adjust:popover" | "properties:adjust:popover");
    let adjust_width = ref_core::panels::selection::ADJUST_POPOVER_WIDTH;
    let offset = if node.id == "sel:adjust:popover" {
        theme::SPACE_6 + theme::SPACE_4 + theme::BORDER_W
    } else {
        theme::SPACE_6
    };
    let is_menu_popover = node.children.first().is_some_and(|n| matches!(n.widget, Widget::Menu));
    let pop_bg = if ctx.in_toolbar || ctx.panel == Panel::Selection {
        theme::TOOLBAR_MENU_BG
    } else {
        theme::MENU_BG
    };
    let pop_line = if ctx.in_toolbar || ctx.panel == Panel::Selection {
        theme::TOOLBAR_LINE
    } else {
        theme::LINE_STRONG
    };
    let pop_fg = if ctx.in_toolbar || ctx.panel == Panel::Selection {
        theme::TOOLBAR_INK
    } else {
        theme::INK
    };
    let studio = cx.entity().downgrade();
    let popover = Popover::new(SharedString::from(format!("ui-pop-{}", node.id)))
        .when(colour || palette || adjust || is_menu_popover, |p| p.p_0())
        .when(is_menu_popover, |p| p.appearance(false))
        .open(open)
        .anchor(anchor)
        .offset(px(offset))
        .bg(col(pop_bg))
        .border_1()
        .border_color(col(pop_line))
        .rounded(px(theme::MENU_R))
        .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
        .on_open_change(cx.listener(move |this, next_open: &bool, window, cx| {
            let live_open = this
                .core
                .panel(panel)
                .and_then(|root| root.find(&pop_id).cloned())
                .is_some_and(|n| matches!(n.widget, Widget::Popover { open: true, .. }));
            if *next_open != live_open {
                this.dispatch_event(
                    Event::Ui(panel, trigger_id.clone(), Value::Click),
                    window,
                    cx,
                );
            }
        }))
        .trigger(pop_trigger)
        .content(move |pop_state, window, cx| {
            let pop_focus = pop_state.focus_handle(cx);
            let content_ctx = RenderCtx {
                panel,
                anchor,
                in_row: false,
                in_toolbar: false,
                in_menu: false,
                in_page: false,
                in_card: false,
                in_vertical_dock: false,
                flat_thumbs: false,
                container_width: if palette {
                    theme::SHAPES_POPOVER_W
                } else if colour || table_style || text_style {
                    theme::TEXT_COLOR_W
                } else if attach_link {
                    theme::LINK_POPOVER_W
                } else if adjust {
                    adjust_width
                } else {
                    menu_width
                },
                container_bounds: None,
            };
            let rendered = studio.update(cx, |this, cx| {
                if colour {
                    this.shell_ui.popover_focus = Some(pop_focus);
                }
                let live_children = this
                    .core
                    .panel(panel)
                    .and_then(|root| root.find(&content_pop_id).map(|n| n.children.clone()))
                    .unwrap_or_else(|| fallback_children.clone());
                let primary_menu = live_children.first().filter(|n| matches!(n.widget, Widget::Menu));
                let is_menu = primary_menu.is_some();
                let menu_width_for = |menu_node: &Node| {
                    let rows = &menu_node.children;
                    if rows.iter().any(|r| r.checked.is_some()) {
                        checkbox_menu_width(
                            rows.iter().filter_map(|r| match &r.widget {
                                Widget::Button { label, .. } if r.checked.is_some() => Some(label.chars().count()),
                                _ => None,
                            }),
                            menu_width,
                        )
                    } else {
                        menu_width
                    }
                };
                let primary_w = primary_menu.map(menu_width_for).unwrap_or(menu_width);
                let items = render_children(this, &live_children, content_ctx, window, cx);
                // The table style popover is tall (presets, custom styles, colour fields): scroll it inside
                // a bounded height instead of running off the window.
                let items = if table_style || adjust || line {
                    let height = f32::from(window.viewport_size().height);
                    let max_h = if adjust {
                        // Selection-bar panels get the clear height computed by core; the panel
                        // scrolls inside it instead of clamping over the selected image.
                        match this.shell_ui.popover_max_height.get(&content_pop_id).copied() {
                            Some(room) => (room - 2. * (theme::SPACE_12 + theme::BORDER_W)).max(0.),
                            None => (height - 130.).clamp(180., 520.),
                        }
                    } else if line {
                        // Use the room down to the window edge (the bar sits at the top), so the whole menu
                        // incl. Shadow fits on a normal window; it only scrolls on short windows.
                        (height - 150.).max(220.)
                    } else {
                        (height * 0.6).clamp(240., 520.)
                    };
                    vec![
                        div()
                            .id(if adjust {
                                "adjust-color-scroll"
                            } else if line {
                                "line-popover-scroll"
                            } else {
                                "table-style-scroll"
                            })
                            .max_h(px(max_h))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(theme::SPACE_8))
                            .children(items)
                            .into_any_element(),
                    ]
                } else {
                    items
                };
                style_text(div(), theme::TYPE_BODY)
                    .text_color(col(pop_fg))
                    .when(is_menu, |d| {
                        d.w(px(primary_w))
                            .p(px(theme::SPACE_5))
                            .bg(col(pop_bg))
                            .border_1()
                            .border_color(col(pop_line))
                            .rounded(px(theme::MENU_R))
                            .shadow(shadows_with_spec(&theme::SHADOW_POPOVER))
                    })
                    .when(colour || table_style || text_style, |d| d.w(px(theme::TEXT_COLOR_W)))
                    .when(palette, |d| d.w(px(theme::SHAPES_POPOVER_W)))
                    .when(typography, |d| d.w(px(theme::POPOVER_MENU_W)))
                    .when(line, |d| d.w(px(theme::LINE_POPOVER_W)))
                    .when(attach_link, |d| d.w(px(theme::LINK_POPOVER_W)))
                    .when(adjust, |d| d.w(px(adjust_width)))
                    .when(!is_menu, |d| d.p(px(if palette || line { theme::SPACE_8 } else { theme::SPACE_12 })))
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_8))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .children(items)
                    .into_any_element()
            });
            rendered.unwrap_or_else(|_| div().into_any_element())
        });
    if node.id == "library:account" {
        return div()
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(popover)
            .into_any_element();
    }
    popover.into_any_element()
}

fn collect_pending_blur_inputs<'a>(
    entries: impl Iterator<Item = (&'a String, Panel, &'a str, bool, &'a Cell<bool>)>,
) -> Vec<(String, Panel, String)> {
    let mut pending = Vec::new();
    for (key, panel, node_id, commit_on_blur, dirty) in entries {
        if commit_on_blur && dirty.get() {
            dirty.set(false);
            pending.push((key.clone(), panel, node_id.to_owned()));
        }
    }
    pending
}

/// Commit one UI field value to the core, retaining an open board's title when a library rename
/// fails (e.g. disconnected library drive) so switching tabs or blurring never discards the edit.
fn commit_field_value(
    studio: &mut Studio,
    key: &str,
    panel: Panel,
    node_id: String,
    raw: String,
    window: &mut Window,
    cx: &mut Context<Studio>,
) {
    let is_title = panel == Panel::TopBar && node_id == "topbar:title";
    let board_id = is_title.then(|| studio.core.board_id().map(str::to_owned)).flatten();
    let trimmed = is_title.then(|| raw.trim().to_owned());
    studio.dispatch_event(Event::Ui(panel, node_id, Value::Text(raw)), window, cx);
    if is_title {
        let retained = trimmed.as_deref().is_some_and(|title| {
            !title.is_empty()
                && board_id.is_some()
                && studio.core.board_id() == board_id.as_deref()
                && !ref_core::sync::read_only(&studio.core)
                && studio.core.board().is_some_and(|board| board.title() != title)
        });
        if retained {
            if let (Some(id), Some(title)) = (board_id, trimmed) {
                studio.pending_title = Some((id, title));
            }
            if let Some(meta) = studio.ui_input_meta.get(key) {
                meta.dirty.set(true);
            }
        } else {
            studio.pending_title = None;
        }
    }
}

/// Start renaming the open board inline in its desktop tab: the same `topbar:title` input state,
/// commit path and retained-title handling the top-bar field used, rendered by the tab strip.
pub(crate) fn begin_title_rename(studio: &mut Studio, window: &mut Window, cx: &mut Context<Studio>) {
    let Some(title) = studio.core.board().map(|board| board.title().to_owned()) else { return };
    let value = studio.pending_title_for_open_board().map(str::to_owned).unwrap_or(title);
    let placeholder = ref_core::i18n::tr("Untitled board").into_owned();
    let state = ensure_input(
        studio, "topbar:title", "topbar:title", Panel::TopBar, &value, &placeholder, 120, true, false, window, cx,
    );
    if let Some(meta) = studio.ui_input_meta.get("topbar:title") {
        meta.syncing.set(true);
        let next = value.clone();
        state.update(cx, |s, cx| s.set_value(next, window, cx));
        meta.syncing.set(false);
    }
    studio.title_rename = true;
    state.update(cx, |s, cx| s.focus(window, cx));
    cx.notify();
}

/// Abandon an inline tab rename (Esc): the typed text is dropped and the board keeps its title.
pub(crate) fn cancel_title_rename(studio: &mut Studio, window: &mut Window, cx: &mut Context<Studio>) {
    studio.title_rename = false;
    studio.pending_title = None;
    let title = studio.core.board().map(|board| board.title().to_owned()).unwrap_or_default();
    if let (Some(state), Some(meta)) = (studio.ui_inputs.get("topbar:title").cloned(), studio.ui_input_meta.get("topbar:title")) {
        meta.dirty.set(false);
        meta.syncing.set(true);
        state.update(cx, |s, cx| s.set_value(title, window, cx));
        meta.syncing.set(false);
    }
    studio.focus.focus(window, cx);
    cx.notify();
}

/// Commit any dirty `commit_on_blur` UI inputs into the core before closing or hiding a tab.
pub(crate) fn commit_pending_blur_inputs(
    studio: &mut Studio,
    window: &mut Window,
    cx: &mut Context<Studio>,
) {
    let _ = commit_pending_blur_inputs_except_title(studio, false, window, cx);
}

/// Like [`commit_pending_blur_inputs`]; with `defer_title` a dirty board title is returned instead
/// of renamed (a rename saves at once), so the restart save applies it in the same write.
pub(crate) fn commit_pending_blur_inputs_except_title(
    studio: &mut Studio,
    defer_title: bool,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> Option<String> {
    let pending = collect_pending_blur_inputs(studio.ui_input_meta.iter().map(|(key, meta)| {
        (key, meta.panel, meta.node_id.as_str(), meta.commit_on_blur, &*meta.dirty)
    }));
    let mut title = None;
    for (key, panel, node_id) in pending {
        if let Some(state) = studio.ui_inputs.get(&key).cloned() {
            let raw = state.read(cx).value().to_string();
            if defer_title && panel == Panel::TopBar && node_id == "topbar:title" {
                title = Some(raw);
                continue;
            }
            commit_field_value(studio, &key, panel, node_id, raw, window, cx);
        }
    }
    title
}

/// Commit any uncommitted table cell or title edits before canvas focus/selection changes.
pub(crate) fn flush_dirty_table_inputs(
    studio: &mut Studio,
    window: &mut Window,
    cx: &mut Context<Studio>,
) {
    let dirty_keys: Vec<String> = studio
        .ui_input_meta
        .iter()
        .filter(|(k, meta)| {
            meta.dirty.get()
                && (k.starts_with("table:cell:") || k.as_str() == "table:title" || k.starts_with("table:title:"))
        })
        .map(|(k, _)| k.clone())
        .collect();
    for key in dirty_keys {
        if let Some(meta) = studio.ui_input_meta.get(&key) {
            meta.dirty.set(false);
        }
        if let Some(state) = studio.ui_inputs.get(&key).cloned() {
            let raw = state.read(cx).value().to_string();
            studio.dispatch_event(Event::Ui(Panel::Table, key, Value::Text(raw)), window, cx);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputLive {
    Off,
    Always,
    Hex6,
    Byte,
}

/// Whether `id` is one of the comments composers: their text is a live draft the core already owns,
/// and it submits through the composer's own key listener rather than an Enter commit.
fn is_comment_composer(id: &str) -> bool {
    [
        "comments:draft:",
        "comments:edit-draft:",
        "comments:reply-draft:",
        "comments:reply-edit-draft:",
    ]
    .iter()
    .any(|prefix| id.starts_with(prefix))
}

#[allow(clippy::too_many_arguments)]
fn ensure_input(
    studio: &mut Studio,
    key: &str,
    node_id: &str,
    panel: Panel,
    value: &str,
    placeholder: &str,
    max_len: usize,
    commit_on_blur: bool,
    live_change: bool,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> Entity<InputState> {
    ensure_input_live(
        studio,
        key,
        node_id,
        panel,
        value,
        placeholder,
        max_len,
        commit_on_blur,
        if live_change { InputLive::Always } else { InputLive::Off },
        window,
        cx,
    )
}

/// The name of a board while it is edited on its card.
fn is_card_name(id: &str) -> bool { id.starts_with("board:") && id.ends_with(":name") }

fn is_share_password_field(id: &str) -> bool {
    matches!(id, "share:password:input" | "share:rlink:view:password" | "share:rlink:comment:password" | "share:rlink:edit:password")
}

#[allow(clippy::too_many_arguments)]
fn ensure_input_live(
    studio: &mut Studio,
    key: &str,
    node_id: &str,
    panel: Panel,
    value: &str,
    placeholder: &str,
    max_len: usize,
    commit_on_blur: bool,
    live_mode: InputLive,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> Entity<InputState> {
    if !studio.ui_inputs.contains_key(key) {
        let initial_value = value.to_owned();
        let initial_placeholder = placeholder.to_owned();
        let state = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(is_share_password_field(node_id))
                .placeholder(initial_placeholder)
                .default_value(initial_value)
        });
        let max_len_cell = Rc::new(Cell::new(max_len));
        let dirty = Rc::new(Cell::new(false));
        let syncing = Rc::new(Cell::new(false));
        let max_len_sub = max_len_cell.clone();
        let dirty_sub = dirty.clone();
        let syncing_sub = syncing.clone();
        let event_id = node_id.to_owned();
        let input_key = key.to_owned();
        let sub = cx.subscribe_in(&state, window, move |this, state, event: &InputEvent, window, cx| {
            match event {
                InputEvent::Change => {
                    if syncing_sub.get() {
                        return;
                    }
                    let mut current = state.read(cx).value().to_string();
                    let limit = max_len_sub.get();
                    if limit > 0 && current.chars().count() > limit {
                        current = current.chars().take(limit).collect();
                        syncing_sub.set(true);
                        let clamped = current.clone();
                        state.update(cx, |s, cx| s.set_value(clamped, window, cx));
                        syncing_sub.set(false);
                    }
                    let should_dispatch = match live_mode {
                        InputLive::Off => false,
                        InputLive::Always => true,
                        InputLive::Hex6 => {
                            let trimmed = current.trim();
                            let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
                            hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                        }
                        InputLive::Byte => current.trim().parse::<u8>().is_ok(),
                    };
                    if should_dispatch {
                        dirty_sub.set(false);
                        this.dispatch_event(
                            Event::Ui(panel, event_id.clone(), Value::Text(current)),
                            window,
                            cx,
                        );
                    } else {
                        dirty_sub.set(true);
                        if event_id.starts_with("sel:font-") {
                            // The combo list filters by what is typed.
                            cx.notify();
                        }
                    }
                }
                InputEvent::PressEnter { .. } => {
                    let raw = state.read(cx).value().to_string();
                    dirty_sub.set(false);
                    if panel == Panel::Table && event_id.starts_with("table:cell:") {
                        this.dispatch_event(
                            Event::UiKey {
                                panel,
                                id: event_id.clone(),
                                chord: ref_core::keys::Chord {
                                    key: "enter".into(),
                                    cmd: false,
                                    ctrl: false,
                                    alt: false,
                                    shift: false,
                                },
                                text: raw,
                            },
                            window,
                            cx,
                        );
                    } else {
                        // The comments composers submit through their own key listener, which sends
                        // `Event::UiKey` when the key arrives; the core has already posted the
                        // comment and dropped its draft by the time this press lands. Writing the
                        // field's text back as a draft would refill the box with the posted comment.
                        if !is_comment_composer(&event_id) {
                            commit_field_value(this, &input_key, panel, event_id.clone(), raw, window, cx);
                        }
                        if matches!(live_mode, InputLive::Hex6 | InputLive::Byte) {
                            blur_color_inputs(this, window, cx);
                        } else {
                            this.focus.focus(window, cx);
                        }
                    }
                }
                // A name on a card stops being edited when it is left, changed or not.
                InputEvent::Blur if commit_on_blur && (dirty_sub.get() || is_card_name(&event_id)) => {
                    dirty_sub.set(false);
                    let raw = state.read(cx).value().to_string();
                    commit_field_value(this, &input_key, panel, event_id.clone(), raw, window, cx);
                    if input_key == "topbar:title" {
                        this.title_rename = false;
                    }
                    cx.notify();
                }
                InputEvent::Blur if input_key == "topbar:title" => {
                    this.title_rename = false;
                    cx.notify();
                }
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
            }
        });
        studio.ui_inputs.insert(key.to_owned(), state.clone());
        studio.ui_input_meta.insert(
            key.to_owned(),
            InputMeta {
                _sub: sub,
                panel,
                node_id: node_id.to_owned(),
                commit_on_blur,
                last_core_value: value.to_owned(),
                last_placeholder: placeholder.to_owned(),
                max_len: max_len_cell,
                dirty,
                syncing,
            },
        );
        if studio.shell_ui.pending_focus.as_deref() == Some(key) {
            studio.shell_ui.pending_focus = None;
            state.update(cx, |s, cx| s.focus(window, cx));
            if is_card_name(key) {
                // Typing replaces the whole name.
                cx.on_next_frame(window, |_, window, cx| {
                    window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx);
                });
            }
        }
        return state;
    }
    let state = studio.ui_inputs.get(key).expect("input state exists").clone();
    if studio.shell_ui.pending_focus.as_deref() == Some(key) {
        studio.shell_ui.pending_focus = None;
        state.update(cx, |s, cx| s.focus(window, cx));
    }
    let meta = studio.ui_input_meta.get_mut(key).expect("input meta exists");
    meta.panel = panel;
    meta.node_id = node_id.to_owned();
    meta.commit_on_blur = commit_on_blur;
    meta.max_len.set(max_len);
    if meta.last_placeholder != placeholder {
        meta.last_placeholder = placeholder.to_owned();
        let next_placeholder = placeholder.to_owned();
        state.update(cx, |s, cx| s.set_placeholder(next_placeholder, window, cx));
    }
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    let core_changed = meta.last_core_value != value;
    if core_changed {
        meta.last_core_value = value.to_owned();
    }
    let needs_sync = if focused {
        core_changed && value.is_empty()
    } else {
        core_changed || (!meta.dirty.get() && state.read(cx).value().as_str() != value)
    };
    if needs_sync && state.read(cx).value().as_str() != value {
        meta.syncing.set(true);
        let next_value = value.to_owned();
        state.update(cx, |s, cx| s.set_value(next_value, window, cx));
        meta.syncing.set(false);
        meta.dirty.set(false);
    }
    state
}

fn render_type_scale_specimen(platform: ref_core::Platform) -> AnyElement {
    let rows = ref_core::panels::gallery::type_scale_samples(platform).into_iter().map(|(meta, ts, sample)| {
        div()
            .flex()
            .items_baseline()
            .gap(px(theme::SPACE_16))
            .child(
                style_text(div(), theme::TYPE_MONO)
                    .w(px(theme::POPOVER_MENU_W))
                    .flex_shrink_0()
                    .text_color(col(theme::SUBTLE))
                    .child(meta),
            )
            .child(
                style_text(div(), ts)
                    .text_color(col(theme::INK_STRONG))
                    .child(sample),
            )
    });
    div()
        .w_full()
        .p(px(theme::SPACE_14))
        .rounded(px(theme::R_MD))
        .bg(col(theme::ISLAND_SOLID))
        .border_1()
        .border_color(col(theme::LINE))
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_8))
        .children(rows)
        .into_any_element()
}

/// `.board-name-edit` hugs the name (9px each side); while typing it keeps room to grow, clamped
/// to `topbar::title_max_width` so `topbar:left` + `topbar:right` fit under tab chrome at 720 px.
fn title_width(value: &str, focused: bool, max_w: f32) -> f32 {
    let style = theme::TYPE_BODY_STRONG;
    let font = ref_text::Style { family: "Plus Jakarta Sans".into(), size: style.size as f64, weight: style.weight,
        italic: false, spacing: (style.letter_spacing_em * style.size) as f64 };
    // The input adds its own inset around the text.
    let text = ref_text::measure(value, &font) as f32 + 2. * theme::SPACE_9 + theme::SPACE_6;
    if focused {
        let min_w = theme::POPOVER_MENU_W.min(max_w);
        text.clamp(min_w, max_w)
    } else {
        text.ceil().min(max_w)
    }
}

/// Whether `render_field` renders an editor (which GPUI registers as a tab stop) for this field.
///
/// The board title is an editor only while it is focused: the reader starts editing with a click, so
/// keyboard traversal can never land in it and rename the board by accident.
fn field_renders_editor(id: &str, focused: bool) -> bool {
    id != "topbar:title" || focused
}

#[cfg(test)]
mod tests {
    // No `use super::*;` here: this file's glob-import chain is deep enough that a wildcard import
    // in a `#[cfg(test)]` module trips the crate's macro recursion limit while expanding `#[test]`.
    use super::{
        COMPOSER_CONTEXT, checkbox_menu_width, collect_pending_blur_inputs, composer_tab_bindings,
        clamp_dialog_size, dialog_size, field_renders_editor, is_share_password_field, popover_submenu_offset,
    };
    /// A real action standing in for the window root's Tab -> focus traversal binding.
    use crate::Quit as FocusNextTabStop;
    use gpui_kit::{KeyBinding, KeyContext, Keymap, Keystroke};
    use ref_core::{Core, Event, library, ui::{Panel, Value}};
    use std::cell::Cell;

    #[test]
    fn dialog_size_hugs_static_dialogs_and_keeps_dynamic_frames_fixed() {
        use ref_core::ui::{Node, Widget};
        let dlg = |id: &str, children: Vec<Node>| {
            Node::with(id, Widget::Dialog { title: String::new() }, children)
        };
        let leaf = |id: &str| Node::leaf(id, Widget::Divider);

        let cases = [
            // Static confirmations hug their content.
            (
                "transparent-to-mouse",
                Panel::Overlay,
                dlg("transparent-to-mouse", vec![]),
                (ref_core::theme::DIALOG_CONFIRM_W, None, None, 400.0),
            ),
            (
                "settings:restore-confirm",
                Panel::Settings,
                dlg("settings:restore-confirm", vec![]),
                (ref_core::theme::DIALOG_CONFIRM_W, None, None, 400.0),
            ),
            (
                "settings:library-confirm",
                Panel::Settings,
                dlg("settings:library-confirm", vec![]),
                (480.0, None, None, 400.0),
            ),
            ("about", Panel::About, dlg("about", vec![]), (486.0, None, None, 760.0)),
            ("lan", Panel::Lan, dlg("lan", vec![]), (620.0, None, None, 840.0)),
            ("devices:recovery", Panel::Devices, dlg("devices:recovery", vec![]), (520.0, None, None, 640.0)),
            ("devices:delete", Panel::Devices, dlg("devices:delete", vec![]), (520.0, None, None, 640.0)),
            (
                "devices:online-off compact",
                Panel::Devices,
                dlg("devices:online-off", vec![]),
                (ref_core::theme::DIALOG_CONFIRM_W, None, None, 440.0),
            ),
            (
                "unsavedPrompt",
                Panel::UnsavedPrompt,
                dlg("unsavedPrompt", vec![]),
                (ref_core::theme::DIALOG_W, None, None, ref_core::theme::DIALOG_MAX_H),
            ),
            // Dynamic dialogs keep fixed frames; the join card is as tall as its fixed lines.
            ("share", Panel::Share, dlg("share", vec![]), (560.0, Some(660.0), None, 660.0)),
            ("share waiting", Panel::Share, dlg("share", vec![leaf("share:wait-card")]), (380.0, None, None, 400.0)),
            ("share signed out", Panel::Share, dlg("share", vec![leaf("share:signin-card")]), (380.0, None, None, 400.0)),
            ("export images", Panel::ExportImages, dlg("exportImages", vec![]), (460.0, Some(420.0), None, 420.0)),
            ("export scene", Panel::ExportScene, dlg("exportScene", vec![]), (460.0, Some(420.0), None, 420.0)),
            ("manage images", Panel::ManageImages, dlg("manageImages", vec![]), (460.0, Some(620.0), None, 620.0)),
            ("import media", Panel::ImportMedia, dlg("import-media", vec![]), (492.0, Some(600.0), None, 600.0)),
            ("import from web", Panel::ImportMedia, dlg("import-media", vec![leaf("import-media:url-input")]), (492.0, Some(600.0), None, 600.0)),
            (
                "devices:add",
                Panel::Devices,
                dlg("devices:add", vec![]),
                (460.0, Some(400.0), None, 400.0),
            ),
            (
                "devices:online-off choices",
                Panel::Devices,
                dlg("devices:online-off", vec![leaf("devices:online-off:keep-choice")]),
                (ref_core::theme::DIALOG_W, Some(440.0), None, 440.0),
            ),
            (
                "library",
                Panel::Library,
                dlg("library", vec![]),
                (808.0, Some(ref_core::theme::LIBRARY_DIALOG_FIXED_H), None, 720.0),
            ),
            ("versions", Panel::Versions, dlg("versions", vec![]), (940.0, Some(640.0), None, 640.0)),
            (
                "shortcuts",
                Panel::Shortcuts,
                dlg("shortcuts", vec![]),
                (940.0, Some(640.0), None, 640.0),
            ),
        ];

        for (name, panel, node, expected) in cases {
            assert_eq!(dialog_size(panel, &node), expected, "unexpected dialog size for {name}");
        }
    }

    #[test]
    fn settings_frame_stays_fixed_across_tabs_and_sub_pages() {
        use ref_core::ui::{Node, Widget};

        for page in [
            "general", "look", "canvas", "images", "account", "updates", "windows", "storage",
            "colours", "behaviour", "view-tools", "groups", "editing", "display", "backup",
        ] {
            let node = Node::with(
                "settings",
                Widget::Dialog { title: String::new() },
                vec![Node::leaf(format!("settings:content:{page}"), Widget::Stack { gap: 8.0 })],
            );
            let full = clamp_dialog_size(Panel::Settings, &node, 40.0, 1200.0, 800.0);
            assert_eq!((full.width, full.fixed_height), (760.0, Some(560.0)), "{page}");
            let clamped = clamp_dialog_size(Panel::Settings, &node, 40.0, 700.0, 480.0);
            assert_eq!((clamped.width, clamped.fixed_height), (652.0, Some(432.0)), "{page}");
        }
    }

    #[test]
    fn share_password_fields_are_masked() {
        for id in ["share:password:input", "share:rlink:view:password", "share:rlink:comment:password", "share:rlink:edit:password"] {
            assert!(is_share_password_field(id));
        }
        assert!(!is_share_password_field("share:domain:input"));
    }

    #[test]
    fn checkbox_menu_width_fits_the_longest_label_up_to_the_cap() {
        let base = ref_core::theme::POPOVER_MENU_W;
        let long = "Remove items dragged out of a group".chars().count();
        let w = checkbox_menu_width([long, 5].into_iter(), base);
        assert!(w > base && w < 420., "grows past the base width, under the cap: {w}");
        assert_eq!(checkbox_menu_width([500].into_iter(), base), 420.);
        assert_eq!(checkbox_menu_width([3].into_iter(), base), base);
    }

    #[test]
    fn the_board_title_is_an_editor_only_once_it_is_focused() {
        assert!(!field_renders_editor("topbar:title", false), "Tab must not land in the title editor");
        assert!(field_renders_editor("topbar:title", true), "a clicked title edits");
        assert!(field_renders_editor("comments:draft:item", false), "other fields keep their editor");
    }

    #[test]
    fn tab_traversal_is_suppressed_inside_a_composer() {
        // The window root binds Tab to focus traversal; the composer adds a `NoAction` binding in
        // its own deeper key context, which outranks and suppresses it. Without the composer in
        // the context stack, traversal still runs.
        let mut keymap = Keymap::new(vec![KeyBinding::new("tab", FocusNextTabStop, Some("Root"))]);
        keymap.add_bindings(composer_tab_bindings());
        let tab = [Keystroke::parse("tab").unwrap()];
        let composer = [KeyContext::parse(&format!("Root Studio {COMPOSER_CONTEXT}")).unwrap()];
        assert!(
            keymap.bindings_for_input(&tab, &composer).0.is_empty(),
            "Tab inside a composer must resolve to no traversal binding"
        );

        let outside = [KeyContext::parse("Root Studio").unwrap()];
        let (bindings, pending) = keymap.bindings_for_input(&tab, &outside);
        assert!(!pending);
        assert!(
            bindings.iter().any(|binding| binding.action().partial_eq(&FocusNextTabStop)),
            "Tab outside a composer still moves focus"
        );
    }

    #[test]
    fn pending_blur_inputs_are_committed_into_core_before_restart_save() {
        let keys = [
            "topbar:title".to_owned(),
            "table:cell:t1:0:0".to_owned(),
            "prop:clean".to_owned(),
            "comments:draft:n1".to_owned(),
        ];
        let dirty_title = Cell::new(true);
        let dirty_cell = Cell::new(true);
        let clean_prop = Cell::new(false);
        let live_comment = Cell::new(true);
        let entries = [
            (&keys[0], Panel::TopBar, "topbar:title", true, &dirty_title),
            (&keys[1], Panel::Table, "table:cell:t1:0:0", true, &dirty_cell),
            (&keys[2], Panel::Properties, "prop:clean", true, &clean_prop),
            (&keys[3], Panel::Comments, "comments:draft:n1", false, &live_comment),
        ];
        let pending = collect_pending_blur_inputs(entries.into_iter());
        assert_eq!(
            pending,
            vec![
                ("topbar:title".to_owned(), Panel::TopBar, "topbar:title".to_owned()),
                ("table:cell:t1:0:0".to_owned(), Panel::Table, "table:cell:t1:0:0".to_owned()),
            ]
        );
        assert!(!dirty_title.get() && !dirty_cell.get());
        assert!(live_comment.get(), "non-blur-commit inputs stay untouched");

        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::FileStore::with_root(dir.path().to_owned());
        let mut core = Core::new(Box::new(store), 1);
        let mut note = ref_core::tool::place(ref_core::tool::Tool::Note, [220., 180.], 1., 0).unwrap();
        note.id = "n1".into();
        library::create_fixture(&mut core, "Before", vec![note]);
        let _ = library::save(&mut core);

        let state = core.ui_state(false, false);
        let _ = core.dispatch(Event::Viewport([0., 0., 800., 600.]), &state);
        let _ = core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &state);
        assert_eq!(core.selection().len(), 1);
        let _ = core.dispatch(
            Event::Ui(Panel::Properties, "properties:name".into(), Value::Text("Hero".into())),
            &state,
        );
        assert_eq!(core.board().unwrap().items()[0].name, "Hero");
        // The restart save writes the committed field in place.
        crate::restart_flush(&mut core, None, |_| {}).unwrap();
        let id = core.board_id().unwrap().to_owned();
        let mut reader = Core::new(Box::new(crate::store::FileStore::with_root(dir.path().to_owned())), 2);
        let _ = library::open(&mut reader, &id);
        assert_eq!(reader.board().unwrap().items()[0].name, "Hero");
    }

    #[test]
    fn horizontal_scroll_strip_only_consumes_wheel_when_overflowing_and_not_zooming() {
        assert!(!super::should_consume_horizontal_scroll(0.0, false));
        assert!(!super::should_consume_horizontal_scroll(0.5, false));
        assert!(super::should_consume_horizontal_scroll(12.0, false));
        assert!(!super::should_consume_horizontal_scroll(12.0, true));
    }

    #[test]
    fn popover_submenu_offset_sums_preceding_rows_and_dividers() {
        use ref_core::ui::{Node, Widget};
        let row = |id: &str| Node::leaf(id, Widget::Button {
            label: id.into(), icon: None, shortcut: None, selected: false,
            disabled: false, danger: false, swatch: None,
        });
        let menu = Node::with("menu", Widget::Stack { gap: ref_core::theme::SPACE_1 }, vec![
            row("r0"),
            Node::leaf("d0", Widget::Divider),
            row("r1"),
            row("r2"),
        ]);
        assert_eq!(popover_submenu_offset(&menu, Some("r0")), 0.0);
        assert_eq!(popover_submenu_offset(&menu, None), popover_submenu_offset(&menu, Some("missing")));
        let expected_r1 = (ref_core::theme::CTL_SM + ref_core::theme::SPACE_1)
            + (ref_core::theme::BORDER_W + ref_core::theme::SPACE_4 * 2.0 + ref_core::theme::SPACE_1);
        assert_eq!(popover_submenu_offset(&menu, Some("r1")), expected_r1);
    }

    #[test]
    fn split_shortcut_cells_separates_glyphs_and_keeps_multi_char_keys() {
        assert_eq!(super::split_shortcut_cells("⌥⇧⌘↑"), vec!["⌥", "⇧", "⌘", "↑"]);
        assert_eq!(super::split_shortcut_cells("⌥⇧⌘↓"), vec!["⌥", "⇧", "⌘", "↓"]);
        assert_eq!(super::split_shortcut_cells("⌘F2"), vec!["⌘", "F2"]);
        assert_eq!(super::split_shortcut_cells("F2"), vec!["F2"]);
        assert_eq!(super::split_shortcut_cells("⌫"), vec!["⌫"]);
        assert_eq!(super::split_shortcut_cells("Ctrl+Shift+S"), vec!["Ctrl", "Shift", "S"]);
        assert_eq!(super::split_shortcut_cells("1:1"), vec!["1:1"]);
    }
}
