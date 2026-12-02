//! Desktop tab strip: the `TITLEBAR_H` Chrome-style row rendered by [`WindowHost`] over every
//! mounted `Studio` (Board, Waiting and Home alike).
//!
//! The strip owns three things and nothing else:
//! - **geometry** — one pure [`layout`] function turns the window width plus the platform insets
//!   into tab, close, `+`, scroll-viewport and guaranteed blank drag-gap rectangles, so the same
//!   numbers drive both painting and hit testing at every width down to `WINDOW_MIN_W` (`720px`),
//! - **state** — horizontal scroll (the active tab revealed when the selection changes, not on
//!   every paint), the hovered tab, the insertion marker used by tab drags, and the open per-tab
//!   context menu,
//! - **publication** — [`Hits`] is stored per native window in `DesktopWorkspace` for the platform
//!   pointer adapters (Wave 5) and the Windows `WM_NCHITTEST` path.
//!
//! Platform clearance contract (see `theme`):
//! - macOS keeps its native traffic lights at `(24, 25)`: the tab area starts
//!   `LIGHTS_X + LIGHTS_W + LIGHTS_GAP` (`91px`) from the left edge while
//!   they are shown, exactly where the top-left island's content starts.
//! - Windows reserves `win_caption_clear_w()` (`138px`) plus `SPACE_8` on the right for the
//!   minimise/maximise/close buttons and Snap.
//! - Only the blank titlebar gap and the lead spacer report `WindowControlArea::Drag`. Tabs, close
//!   buttons, `+` and the scrolling tab area never do, so a tab press on Windows is a normal GPUI
//!   mouse press instead of a caption move loop.
//! - The platform caption controls are painted by `WindowHost` *above* the strip row, so the
//!   opaque bar never buries or steals the Minimise/Maximise/Close hit boxes.

use crate::window_host::{
    DesktopWorkspace, WindowHost, activate, close_tab, dispatch_tab_action, new_home_tab,
    publish_transfer,
};
use crate::workspace::tab_move::move_to_existing_window;
use crate::shell::favicon::Favicon;
use crate::workspace::{TabId, WindowId};
use crate::{Studio, col, ui_view};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, ElementId, Entity, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ScrollDelta, ScrollEvent, Window,
    ObjectFit, WindowControlArea, div, img, px, rgba, svg,
};
use ref_core::{Platform, action::Action, i18n::tr, theme};

/// Corner radius of a tab's favicon thumbnail.
const FAVICON_RADIUS: f32 = 3.0;

/// Strip height, matching the window titlebar row every board is laid out against.
pub(crate) const STRIP_H: f32 = theme::TITLEBAR_H;
/// Space above the tab row; tabs run from here to the strip's bottom edge (Chrome-style), so the
/// active tab joins the board area below it.
pub(crate) const TAB_TOP: f32 = 6.0;
/// Tab height inside the strip: from `TAB_TOP` down to the strip's bottom edge.
pub(crate) const TAB_H: f32 = STRIP_H - TAB_TOP;
/// Gap between two tabs and between the last tab and `+` (tabs touch; dividers separate them).
pub(crate) const TAB_GAP: f32 = 0.0;
/// A tab never grows wider than this, so a lone tab still reads as a tab.
pub(crate) const TAB_MAX_W: f32 = 240.0;
/// Radius of the active tab's top corners and of the outward curves at its bottom corners.
const TAB_R: f32 = theme::SPACE_8;
/// Vertical centre of tab content (icon, title, close, `+`, dividers) measured from the strip top.
/// Chrome centres content on the traffic lights (20pt), above the tab's geometric centre, because
/// the bottom of the tab blends into the area below.
const CONTENT_CY: f32 = 19.0;
/// Bottom padding that moves flex-centred tab content up to `CONTENT_CY`.
const CONTENT_PAD_B: f32 = 2.0 * (TAB_TOP + TAB_H - CONTENT_CY) - TAB_H;
/// macOS traffic-light group origin x (see `WindowHost` window options).
pub(crate) const LIGHTS_X: f32 = 13.0;
/// Native traffic-light top inset in points (also re-applied whenever the buttons are shown).
pub(crate) const LIGHTS_Y: f32 = 13.5;
/// Width of the three macOS traffic lights.
const LIGHTS_W: f32 = 58.0;
/// Gap between the traffic lights and the first tab.
const LIGHTS_GAP: f32 = 20.0;
/// Inset of an inactive tab's hover fill from the tab edges (Chrome's hover pill).
const HOVER_INSET: f32 = 3.0;
/// Width of the fade that masks the end of a tab title.
const FADE_W: f32 = 24.0;
/// Height of the thin divider between two inactive tabs.
const DIVIDER_H: f32 = 15.0;
/// Below this width a tab stops shrinking and the strip starts scrolling, like Chrome.
pub(crate) const TAB_MIN_W: f32 = 96.0;
/// Leading inset inside a tab, before its title.
pub(crate) const TAB_PAD_L: f32 = theme::SPACE_8;
/// Trailing inset inside a tab, after its close button.
pub(crate) const TAB_PAD_R: f32 = theme::SPACE_8;
/// Square hit box around the close glyph.
pub(crate) const CLOSE_BOX: f32 = 16.0;
/// `+` button edge (a round, borderless button like Chrome's).
pub(crate) const PLUS_SIZE: f32 = 28.0;
/// Space between the last tab and `+` (Chrome: 6pt).
pub(crate) const PLUS_GAP: f32 = 6.0;
/// Guaranteed blank, draggable titlebar gap between `+` and the caption buttons.
pub(crate) const GAP_MIN_W: f32 = 56.0;
/// Window-edge inset on both sides of the strip when no platform chrome needs clearing.
pub(crate) const EDGE_PAD: f32 = theme::SPACE_8;
/// Width of the per-tab context menu.
pub(crate) const MENU_W: f32 = 240.0;
/// Vertical offset of the tab row inside the strip.
const TAB_Y: f32 = TAB_TOP;
/// Vertical offset of the `+` button: centred on the tab row.
const PLUS_Y: f32 = CONTENT_CY - PLUS_SIZE * 0.5;
/// Scroll distance for one notched-wheel line.
const LINE_SCROLL: f32 = 24.0;

/// What one tab of the strip shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabKind {
    /// A settled board with a live session.
    Board,
    /// The Home/library tab.
    Home,
    /// A board restored from the clean-quit manifest, not hydrated yet.
    Restored,
    /// An open in flight before its board session exists.
    Opening,
    /// An open or hydration that failed; the tab reports the error.
    Failed,
}

/// Whether a tab paints its close glyph. The button itself is always mounted so the DOM hit box
/// matches [`Hits::closes`] (and a background tab on an unfocused window closes on the first click)
/// and so hovering never shifts the title layout.
fn close_shown(active: bool, hovered: bool) -> bool {
    active || hovered
}

impl TabKind {
    /// Whether the tab exists before its session does (muted title until hydration).
    pub(crate) fn is_pending(self) -> bool {
        matches!(self, Self::Restored | Self::Opening)
    }
}

/// One tab as the strip presents it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TabView {
    pub id: TabId,
    pub title: String,
    pub kind: TabKind,
    pub active: bool,
    /// Whether the tab's board can receive transferred items right now (`Core::accepts_drop`:
    /// editable, not read-only, not foreign-locked, not waiting for access).
    pub can_accept_transfer: bool,
    /// Thumbnail of the board's lead image, painted instead of the board icon (compared by
    /// board + blob hash, never by pixels).
    pub favicon: Option<Favicon>,
    /// The board title is being renamed inline: the tab paints this editor instead of the title.
    pub rename: Option<Entity<gpui_kit::component::input::InputState>>,
}

/// Per-window strip state owned by [`WindowHost`].
#[derive(Default)]
pub(crate) struct State {
    /// Horizontal scroll offset of the tab row, clamped by [`Layout::max_scroll`].
    pub(crate) scroll: f32,
    /// Active tab whose selection the current scroll offset was last revealed for. The active tab is
    /// scrolled into view only when this differs from the painted active tab, so wheel-scrolling
    /// away from the selection is not undone by the next paint.
    pub(crate) revealed_active: Option<TabId>,
    /// Tab under the pointer (shows its close button and hover fill).
    pub(crate) hovered: Option<TabId>,
    /// Insertion slot shown while a tab drag is in flight (Wave 5).
    pub(crate) insertion: Option<usize>,
    /// Open per-tab context menu.
    pub(crate) menu: Option<Menu>,
    /// Window-local press position awaiting `moveWindowThreshold` before starting a titlebar move.
    pub(crate) drag_start: Option<[f32; 2]>,
}

/// PureRef `titleBarVisibility` modes (`#117`) for when the top tab strip and traffic lights reveal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TitleBarVisibility {
    /// Always visible unless a hiding mode (focus, overlay, slideshow) is active.
    #[default]
    Always,
    /// Hidden until the pointer hovers the top window edge, toolbars are pinned, or held by a menu/drag.
    Hover,
    /// Hidden while idle; reveals whenever the cursor moves in the window (or hovered/pinned/held).
    CursorMove,
    /// Always hidden.
    Never,
}

impl TitleBarVisibility {
    /// Parse the `titleBarVisibility` setting value, defaulting to [`Self::Always`].
    pub(crate) fn from_setting(raw: Option<&str>) -> Self {
        match raw {
            Some("hover") => Self::Hover,
            Some("cursorMove") => Self::CursorMove,
            Some("always") => Self::Always,
            Some("never") => Self::Never,
            _ => Self::Hover,
        }
    }
}

/// Pure inputs to [`titlebar_shown`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TitleBarInputs {
    pub hides_chrome: bool,
    pub canvas_first: bool,
    pub pinned: bool,
    pub edge_hovered: bool,
    pub cursor_active: bool,
    pub held: bool,
}

/// Whether the title bar (tab strip, top actions, native window buttons) should be revealed.
pub(crate) const fn titlebar_shown(mode: TitleBarVisibility, i: TitleBarInputs) -> bool {
    if i.hides_chrome {
        return false;
    }
    match mode {
        TitleBarVisibility::Always => true,
        TitleBarVisibility::Hover => !i.canvas_first || i.pinned || i.edge_hovered || i.held,
        TitleBarVisibility::CursorMove => {
            !i.canvas_first || i.pinned || i.edge_hovered || i.cursor_active || i.held
        }
        TitleBarVisibility::Never => false,
    }
}

/// Interaction and surface policy for the titlebar tab strip (`#52, #121, #129, #131, #134`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TitlebarPolicy {
    /// Minimum pointer travel in logical pixels before a titlebar drag starts moving the window.
    pub move_threshold: f32,
    /// Whether double-clicking a blank titlebar region maximizes/restores the window.
    pub double_click_maximize: bool,
    /// Whether window movement is currently locked (explicit lock or maximized + `lockWindowMaximized`).
    pub move_locked: bool,
    /// Whether the user explicitly locked the window (`Action::LockWindow`), blocking maximize too.
    pub explicit_locked: bool,
    /// Whether the Glass preset translucent surface tint is active.
    pub glass_tint: bool,
}

impl Default for TitlebarPolicy {
    fn default() -> Self {
        Self {
            move_threshold: 5.0,
            double_click_maximize: true,
            move_locked: false,
            explicit_locked: false,
            glass_tint: false,
        }
    }
}

/// Action to take on a left-button press over a blank titlebar drag region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TitlebarPressAction {
    Ignore,
    StartMoveImmediately,
    ArmMoveThreshold,
    ToggleMaximize,
}

/// Whether dragging from `start` to `pos` has met or exceeded `threshold` logical pixels.
pub(crate) fn exceeded_move_threshold(start: [f32; 2], pos: [f32; 2], threshold: f32) -> bool {
    let dist = (pos[0] - start[0]).hypot(pos[1] - start[1]);
    if threshold <= 0.0 { dist > 0.0 } else { dist >= threshold }
}

/// Pure routing for a left-button click on a blank titlebar drag area.
pub(crate) fn classify_titlebar_press(
    click_count: usize,
    policy: TitlebarPolicy,
) -> TitlebarPressAction {
    match click_count {
        1 => {
            if policy.move_locked {
                TitlebarPressAction::Ignore
            } else if policy.move_threshold <= 0.0 {
                TitlebarPressAction::StartMoveImmediately
            } else {
                TitlebarPressAction::ArmMoveThreshold
            }
        }
        2 => {
            if policy.double_click_maximize && !policy.explicit_locked {
                TitlebarPressAction::ToggleMaximize
            } else {
                TitlebarPressAction::Ignore
            }
        }
        _ => TitlebarPressAction::Ignore,
    }
}

/// The open per-tab context menu of one native window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Menu {
    pub tab: TabId,
}

/// One row of the per-tab context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuEntry {
    pub command: MenuCommand,
    pub label: String,
    pub enabled: bool,
    /// Draw a divider above this row.
    pub divider: bool,
}

/// Commands the per-tab context menu publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuCommand {
    CloseTab,
    MoveToNewWindow,
    MoveToWindow(WindowId),
    CopySelection,
    /// Show the board's folder in Finder / Explorer.
    Reveal,
}

/// Whether the strip is drawn for this window's current studio.
///
/// The strip spans Board, Waiting and Home; it disappears when the desktop tab capabilities are
/// off (`tabs_enabled` already folds in the check, gallery and `MIREF_SCREEN` harnesses) or the
/// view hides window chrome (focus, overlay, slideshow).
pub(crate) fn visible(studio: &Studio) -> bool {
    is_visible(studio.tabs_enabled(), studio.core.modes().hides_chrome()) && studio.titlebar_revealed()
}

/// Pure form of [`visible`]: the strip exists only with tab capabilities and visible window chrome.
pub(crate) const fn is_visible(tabs_enabled: bool, hides_chrome: bool) -> bool {
    tabs_enabled && !hides_chrome
}

/// Vertical offset board chrome adds below the window's top edge while the strip is visible.
///
/// Floating top-bar islands, the docked side panels, the main-menu bar and Home's page content
/// start under the strip so nothing competes with the tabs; the board canvas itself stays
/// full-window underneath.
pub(crate) fn offset(studio: &Studio) -> f32 {
    if visible(studio) { STRIP_H } else { 0.0 }
}

/// Strip outer insets `(lead, trail)` in logical points.
///
/// `traffic_lights` is `Core::traffic_light_clear_w()` (`69px` on macOS while the native buttons
/// are shown, `0` in fullscreen) and `caption_w` is `Core::win_caption_clear_w()` (`138px` on
/// Windows).
pub(crate) fn insets(traffic_lights: f32, caption_w: f32) -> (f32, f32) {
    let lead = if traffic_lights > 0.0 {
        // Chrome-like: traffic lights at `LIGHTS_X`, then an 18px gap before the first tab.
        let _ = traffic_lights;
        LIGHTS_X + LIGHTS_W + LIGHTS_GAP
    } else {
        EDGE_PAD
    };
    let trail = if caption_w > 0.0 { caption_w + EDGE_PAD } else { EDGE_PAD };
    (lead, trail)
}

/// Strip insets for a host with no mounted studio (an active tab that is still opening, restoring,
/// failed or unmounted).
///
/// Even without a `Studio` the strip must keep the native window chrome reachable while it is
/// painted: macOS traffic lights (unless fullscreen) and the Windows caption buttons.
pub(crate) fn default_insets(fullscreen: bool, platform: Platform) -> (f32, f32) {
    insets(
        if fullscreen { 0.0 } else { theme::traffic_light_clear_w(platform) },
        theme::win_caption_clear_w(platform),
    )
}

/// Resolved strip geometry for one window width, in window-logical points.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Layout {
    /// Whole titlebar row.
    pub strip: [f32; 4],
    /// Scrollable tab row; tabs outside it are clipped.
    pub viewport: [f32; 4],
    /// Tab rectangles in window coordinates, already scrolled.
    pub tabs: Vec<[f32; 4]>,
    /// `+` button.
    pub plus: [f32; 4],
    /// Guaranteed blank draggable titlebar gap after `+`.
    pub gap: [f32; 4],
    /// Blank lead spacer before the first tab (traffic lights on macOS).
    pub lead: [f32; 4],
    pub tab_w: f32,
    /// Clamped scroll offset this layout was resolved with.
    pub scroll: f32,
    pub max_scroll: f32,
    pub overflow: bool,
}

/// Lay the strip out for `count` tabs in a window `width` logical points wide.
///
/// `active` is the index of the tab to scroll into view (the selection that just changed), or
/// `None` to keep the requested `scroll` offset (clamped to the row's range).
pub(crate) fn layout(
    width: f32,
    lead_w: f32,
    trail_w: f32,
    count: usize,
    active: Option<usize>,
    scroll: f32,
) -> Layout {
    let width = if width.is_finite() { width.max(1.0) } else { theme::WINDOW_MIN_W };
    let lead_w = lead_w.clamp(0.0, width);
    let trail_w = trail_w.clamp(0.0, (width - lead_w).max(0.0));
    let strip = [0.0, 0.0, width, STRIP_H];
    let avail = (width - lead_w - trail_w).max(0.0);
    // `+` and the minimum blank gap are reserved before the tabs get their budget.
    let tabs_room = (avail - PLUS_SIZE - PLUS_GAP).max(0.0);
    let budget = (tabs_room - GAP_MIN_W).max(0.0);
    let gaps = count.saturating_sub(1) as f32 * TAB_GAP;
    let min_total = count as f32 * TAB_MIN_W + gaps;
    let (tab_w, total, overflow) = if count == 0 {
        (0.0, 0.0, false)
    } else if min_total <= budget {
        let w = ((budget - gaps) / count as f32).clamp(TAB_MIN_W, TAB_MAX_W);
        (w, w * count as f32 + gaps, false)
    } else {
        // Not even minimum-width tabs fit: scroll instead of shrinking further.
        (TAB_MIN_W, min_total, true)
    };
    let tabs_area = if overflow { budget } else { total };
    let max_scroll = (total - tabs_area).max(0.0);
    let mut scroll = scroll.clamp(0.0, max_scroll);
    if let Some(active) = active.filter(|active| *active < count) {
        let start = active as f32 * (tab_w + TAB_GAP);
        let end = start + tab_w;
        if start < scroll {
            scroll = start;
        } else if end > scroll + tabs_area {
            scroll = (end - tabs_area).min(max_scroll);
        }
    }
    let tabs: Vec<[f32; 4]> = (0..count)
        .map(|index| {
            [lead_w + index as f32 * (tab_w + TAB_GAP) - scroll, TAB_Y, tab_w, TAB_H]
        })
        .collect();
    let plus = [lead_w + tabs_area + PLUS_GAP, PLUS_Y, PLUS_SIZE, PLUS_SIZE];
    let gap_x = plus[0] + PLUS_SIZE;
    let gap = [gap_x, 0.0, (width - trail_w - gap_x).max(0.0), STRIP_H];
    Layout {
        strip,
        viewport: [lead_w, TAB_Y, tabs_area, TAB_H],
        tabs,
        plus,
        gap,
        lead: [0.0, 0.0, lead_w, STRIP_H],
        tab_w,
        scroll,
        max_scroll,
        overflow,
    }
}

/// Close-button rectangle inside one tab, inset by the tab's own padding.
pub(crate) fn close_rect(tab: [f32; 4]) -> Option<[f32; 4]> {
    let box_w = CLOSE_BOX.min((tab[2] - TAB_PAD_L).max(0.0));
    (box_w > 0.0).then(|| {
        [
            tab[0] + tab[2] - TAB_PAD_R - box_w,
            tab[1] + (tab[3] - box_w) * 0.5,
            box_w,
            box_w,
        ]
    })
}

/// Insertion slot (`0..=count`) for a pointer at window `x`, splitting tabs at their midpoint.
///
/// Wave 5's tab drag feeds the live pointer x through this helper.
#[allow(dead_code)] // Consumed by `tabs-live-move`'s drag coordinator.
pub(crate) fn slot_at(layout: &Layout, x: f32) -> usize {
    layout
        .tabs
        .iter()
        .position(|tab| x < tab[0] + tab[2] * 0.5)
        .unwrap_or(layout.tabs.len())
}

/// Logical window-local hit rectangles the strip publishes for one window.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Hits {
    pub window: WindowId,
    pub strip: [f32; 4],
    pub viewport: [f32; 4],
    pub lead: [f32; 4],
    pub gap: [f32; 4],
    pub plus: [f32; 4],
    pub tabs: Vec<(TabId, [f32; 4])>,
    pub closes: Vec<(TabId, [f32; 4])>,
}

/// What the pointer is over inside a window's strip.
#[allow(dead_code)] // Consumed by `tabs-live-move`'s platform pointer adapters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StripHit {
    None,
    /// Strip background that is not a control (no drag, no tab).
    Strip,
    /// Blank titlebar area: moves the window, never starts a tab drag.
    Lead,
    /// Guaranteed blank titlebar gap after `+`: moves the window, never starts a tab drag.
    Gap,
    Plus,
    Tab(TabId),
    Close(TabId),
}

#[allow(dead_code)] // Consumed by `tabs-live-move`'s platform pointer adapters.
impl Hits {
    /// What `at` (window-logical points) hits. Close buttons win over their tab, and the scrolling
    /// tab row is clipped to its viewport so scrolled-away tabs are never hit.
    pub(crate) fn hit(&self, at: [f32; 2]) -> StripHit {
        if !contains(self.strip, at) {
            return StripHit::None;
        }
        if contains(self.viewport, at) {
            for (tab, rect) in &self.closes {
                if contains(*rect, at) {
                    return StripHit::Close(*tab);
                }
            }
        }
        if contains(self.plus, at) {
            return StripHit::Plus;
        }
        if contains(self.viewport, at) {
            for (tab, rect) in &self.tabs {
                if contains(*rect, at) {
                    return StripHit::Tab(*tab);
                }
            }
        }
        if contains(self.gap, at) {
            return StripHit::Gap;
        }
        if contains(self.lead, at) {
            return StripHit::Lead;
        }
        StripHit::Strip
    }

    /// Whether a press at `at` must start a native window move instead of a tab gesture.
    ///
    /// This is the only region allowed to report `WindowControlArea::Drag` on Windows.
    pub(crate) fn is_drag_area(&self, at: [f32; 2]) -> bool {
        matches!(self.hit(at), StripHit::Gap | StripHit::Lead)
    }

    /// Tab under `at`, ignoring close buttons.
    pub(crate) fn tab_at(&self, at: [f32; 2]) -> Option<TabId> {
        match self.hit(at) {
            StripHit::Tab(tab) | StripHit::Close(tab) => Some(tab),
            _ => None,
        }
    }
}

/// Whether a window-logical point lies inside a non-empty rectangle.
#[allow(dead_code)] // Used by `Hits::hit`, which Wave 5 reads.
pub(crate) fn contains(rect: [f32; 4], at: [f32; 2]) -> bool {
    rect[2] > 0.0
        && rect[3] > 0.0
        && at[0] >= rect[0]
        && at[1] >= rect[1]
        && at[0] < rect[0] + rect[2]
        && at[1] < rect[1] + rect[3]
}

/// Per-tab context menu rows for `target`.
///
/// The copy row is the explicit fallback for cross-board transfer (Wave 5 runs the copy pipeline);
/// it stays disabled without a selection, on the source tab itself and on tabs whose board cannot
/// accept a transfer (`Core::accepts_drop`: read-only viewer, foreign-locked, waiting for access,
/// not hydrated yet).
pub(crate) fn menu_model(
    target: &TabView,
    active: Option<TabId>,
    has_selection: bool,
    destinations: &[(WindowId, String)],
) -> Vec<MenuEntry> {
    let transfer = has_selection && target.can_accept_transfer && Some(target.id) != active;
    let mut rows = vec![
        MenuEntry {
            command: MenuCommand::CloseTab,
            label: tr("Close tab").into_owned(),
            enabled: true,
            divider: false,
        },
        MenuEntry {
            command: MenuCommand::MoveToNewWindow,
            label: tr("Move tab to new window").into_owned(),
            enabled: true,
            divider: false,
        },
    ];
    rows.extend(destinations.iter().map(|(window, title)| MenuEntry {
        command: MenuCommand::MoveToWindow(*window),
        label: format!("{}: {title}", tr("Move to window")),
        enabled: true,
        divider: false,
    }));
    rows.push(MenuEntry {
        command: MenuCommand::CopySelection,
        label: tr("Copy selection to this board").into_owned(),
        enabled: transfer,
        divider: true,
    });
    if matches!(target.kind, TabKind::Board | TabKind::Restored) {
        rows.push(MenuEntry {
            command: MenuCommand::Reveal,
            label: ref_core::panels::library::reveal_label(Platform::current()),
            enabled: true,
            divider: false,
        });
    }
    rows
}

/// Wheel/trackpad delta as horizontal tab scroll, positive to the right.
///
/// GPUI reports scroll deltas opposite to the content movement (`wheel_input` negates them the same
/// way), so a wheel notch or trackpad swipe toward the end of the row arrives negative.
fn scroll_step(event: &ScrollEvent) -> f32 {
    let delta = match event.delta {
        ScrollDelta::Pixels(delta) => f32::from(delta.x) + f32::from(delta.y),
        ScrollDelta::Lines(delta) => (f32::from(delta.x) + f32::from(delta.y)) * LINE_SCROLL,
    };
    -delta
}

/// Resolve one paint's layout and commit the strip scroll state.
///
/// The active tab is scrolled into view only when the selection changed since the last paint
/// ([`State::revealed_active`]); otherwise the user's wheel position would be reset on every frame,
/// making tabs beyond the initially visible range unreachable.
fn resolve_scroll(tabs: &[TabView], width: f32, lead: f32, trail: f32, state: &mut State) -> Layout {
    let active_index = tabs.iter().position(|tab| tab.active);
    let active = active_index.and_then(|index| tabs.get(index)).map(|tab| tab.id);
    let reveal = if state.revealed_active == active { None } else { active_index };
    let layout = layout(width, lead, trail, tabs.len(), reveal, state.scroll);
    state.scroll = layout.scroll;
    state.revealed_active = active;
    layout
}

/// Render the strip for one native window, plus its open context menu.
///
/// `lead`/`trail` come from [`insets`] and `windows` selects the platform's titlebar-drag
/// mechanism. Returns the strip element and, while a tab menu is open, its dismiss backdrop and
/// menu surface; `WindowHost` appends them after the mounted studio so they paint above it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render(
    id: WindowId,
    tabs: &[TabView],
    lead: f32,
    trail: f32,
    windows: bool,
    has_selection: bool,
    policy: TitlebarPolicy,
    state: &mut State,
    window: &mut Window,
    cx: &mut Context<WindowHost>,
) -> Vec<AnyElement> {
    let width = f32::from(window.viewport_size().width);
    let active = tabs.iter().find(|tab| tab.active).map(|tab| tab.id);
    let layout = resolve_scroll(tabs, width, lead, trail, state);
    if state.menu.is_some_and(|menu| !tabs.iter().any(|tab| tab.id == menu.tab)) {
        state.menu = None;
    }

    let hits = Hits {
        window: id,
        strip: layout.strip,
        viewport: layout.viewport,
        lead: layout.lead,
        gap: layout.gap,
        plus: layout.plus,
        tabs: tabs.iter().map(|tab| tab.id).zip(layout.tabs.iter().copied()).collect(),
        closes: layout
            .tabs
            .iter()
            .zip(tabs.iter())
            .filter_map(|(rect, tab)| Some((tab.id, close_rect(*rect)?)))
            .collect(),
    };
    cx.global_mut::<DesktopWorkspace>().tab_strips.insert(id, hits);

    let strip_bg = if policy.glass_tint {
        rgba(0x0b1018b8)
    } else {
        col(theme::TAB_STRIP_BG)
    };

    let mut out = Vec::new();
    out.push(
        div()
            .id(("tab-strip", id.get()))
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(STRIP_H))
            .bg(strip_bg)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // Wheel events over the strip must not also pan the board canvas underneath it.
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(titlebar_drag_area(
                ("tab-lead", id.get()),
                layout.lead,
                windows,
                policy,
                cx,
            ))
            .child(titlebar_drag_area(("tab-gap", id.get()), layout.gap, windows, policy, cx))
            .child(tab_viewport(id, tabs, &layout, state, cx))
            .child(plus_button(id, layout.plus, layout.overflow, cx))
            .into_any_element(),
    );

    if let Some(menu) = state.menu {
        out.extend(menu_elements(
            id,
            tabs,
            active,
            has_selection,
            &layout,
            f32::from(window.viewport_size().height),
            menu,
            cx,
        ));
    }
    out
}

/// A blank titlebar area: native caption drag on Windows when unlocked with default double-click,
/// threshold-gated `start_window_move` and `doubleClickTitleMaximize` everywhere else.
fn titlebar_drag_area(
    id: impl Into<ElementId>,
    rect: [f32; 4],
    windows: bool,
    policy: TitlebarPolicy,
    cx: &mut Context<WindowHost>,
) -> AnyElement {
    let area = div()
        .id(id)
        .absolute()
        .left(px(rect[0]))
        .top(px(rect[1]))
        .w(px(rect[2]))
        .h(px(rect[3]))
        .when(rect[2] > 0.0, |d| d.occlude());
    // Keep Windows native `HTCAPTION` Aero Snap when unlocked and double-click maximize is enabled.
    let use_native_win_drag = windows
        && !policy.move_locked
        && !policy.explicit_locked
        && policy.double_click_maximize
        && policy.move_threshold <= 5.0;
    let area = if use_native_win_drag {
        area.window_control_area(WindowControlArea::Drag)
    } else {
        area.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |host, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                // Respect native lock when no studio is mounted as well as the studio's policy.
                let effective_policy = TitlebarPolicy {
                    move_locked: policy.move_locked || crate::platform::window_locked(window),
                    ..policy
                };
                match classify_titlebar_press(event.click_count, effective_policy) {
                    TitlebarPressAction::Ignore => {
                        host.strip.drag_start = None;
                    }
                    TitlebarPressAction::StartMoveImmediately => {
                        host.strip.drag_start = None;
                        window.start_window_move();
                    }
                    TitlebarPressAction::ArmMoveThreshold => {
                        host.strip.drag_start = Some([
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                        ]);
                    }
                    TitlebarPressAction::ToggleMaximize => {
                        host.strip.drag_start = None;
                        // If only maximized-lock held the native lock, release it so double-click
                        // restores the window cleanly (`lockWindowMaximized` + `doubleClickTitleMaximize`).
                        if !policy.explicit_locked && crate::platform::window_locked(window) {
                            crate::platform::set_window_locked(window, false);
                        }
                        if cfg!(target_os = "macos") {
                            window.titlebar_double_click();
                        } else {
                            crate::platform::toggle_maximize_window(window, cx);
                        }
                    }
                }
            }),
        )
        .on_mouse_move(cx.listener(move |host, event: &MouseMoveEvent, window, _| {
            if event.pressed_button != Some(MouseButton::Left) {
                host.strip.drag_start = None;
                return;
            }
            let Some(start) = host.strip.drag_start else {
                return;
            };
            let pos = [f32::from(event.position.x), f32::from(event.position.y)];
            if exceeded_move_threshold(start, pos, policy.move_threshold) {
                host.strip.drag_start = None;
                if !policy.move_locked && !crate::platform::window_locked(window) {
                    window.start_window_move();
                }
            }
        }))
        .on_mouse_up(MouseButton::Left, cx.listener(|host, _: &MouseUpEvent, _, _| {
            host.strip.drag_start = None;
        }))
    };
    area.into_any_element()
}

/// The clipped, horizontally scrollable row of tabs.
fn tab_viewport(
    id: WindowId,
    tabs: &[TabView],
    layout: &Layout,
    state: &mut State,
    cx: &mut Context<WindowHost>,
) -> AnyElement {
    let max_scroll = layout.max_scroll;
    // Paint area: the scroll viewport widened by `TAB_R` on both sides so the active tab's outward
    // bottom curves are not clipped at the strip ends. Hit-testing keeps `layout.viewport`.
    let vp = [
        layout.viewport[0] - TAB_R,
        layout.viewport[1],
        layout.viewport[2] + 2.0 * TAB_R,
        layout.viewport[3],
    ];
    let offset = vp[0];
    let viewport = div()
        .id(("tab-viewport", id.get()))
        .absolute()
        .left(px(vp[0]))
        .top(px(vp[1]))
        .w(px(vp[2]))
        .h(px(vp[3]))
        .overflow_hidden()
        .when(layout.overflow, |d| {
            d.on_scroll(cx.listener(move |host, event: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                let next = (host.strip.scroll + scroll_step(event)).clamp(0.0, max_scroll);
                if next != host.strip.scroll {
                    host.strip.scroll = next;
                    cx.notify();
                }
            }))
        })
        .children(dividers(tabs, layout, vp, state.hovered))
        .children(tabs.iter().zip(layout.tabs.iter()).filter(|(tab, _)| tab.active).flat_map(
            |(_, rect)| active_flares(viewport_local(*rect, vp)),
        ))
        .children(tabs.iter().zip(layout.tabs.iter()).map(|(tab, rect)| {
            tab_element(
                id,
                tab,
                viewport_local(*rect, vp),
                state.hovered == Some(tab.id),
                cx,
            )
        }))
        .when_some(state.insertion.filter(|slot| *slot <= layout.tabs.len()), |d, slot| {
            d.child(insertion_marker(layout, slot, offset))
        });
    viewport.into_any_element()
}

/// The two outward curves at the active tab's bottom corners, which make it flow into the board
/// area below (Chrome's tab shape). Each is a `TAB_R` square of the tab colour with a strip-coloured
/// quarter circle on top.
fn active_flares(rect: [f32; 4]) -> [AnyElement; 2] {
    let y = rect[1] + rect[3] - TAB_R;
    let flare = |x: f32, left: bool| {
        let cut = div().size_full().bg(col(theme::TAB_STRIP_BG));
        let cut = if left { cut.rounded_br(px(TAB_R)) } else { cut.rounded_bl(px(TAB_R)) };
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .size(px(TAB_R))
            .bg(col(theme::WELL_BG))
            .child(cut)
            .into_any_element()
    };
    [flare(rect[0] - TAB_R, true), flare(rect[0] + rect[2], false)]
}

/// Thin vertical dividers between neighbouring inactive, unhovered tabs (Chrome-style).
fn dividers(tabs: &[TabView], layout: &Layout, vp: [f32; 4], hovered: Option<TabId>) -> Vec<AnyElement> {
    let quiet = |i: usize| !tabs[i].active && hovered != Some(tabs[i].id);
    let n = tabs.len().min(layout.tabs.len());
    // Between two quiet tabs, plus one after the last tab (before `+`) when it is quiet.
    let mut xs: Vec<[f32; 4]> = (1..n)
        .filter(|&i| quiet(i) && quiet(i - 1))
        .map(|i| viewport_local(layout.tabs[i], vp))
        .collect();
    if n > 0 && quiet(n - 1) {
        let last = viewport_local(layout.tabs[n - 1], vp);
        xs.push([last[0] + last[2] - theme::BORDER_W, last[1], 0.0, last[3]]);
    }
    xs.into_iter()
        .map(|rect| {
            div()
                .absolute()
                .left(px(rect[0]))
                .top(px(rect[1] + CONTENT_CY - TAB_TOP - DIVIDER_H * 0.5))
                .w(px(theme::BORDER_W))
                .h(px(DIVIDER_H))
                .bg(col(theme::LINE_STRONG))
                .into_any_element()
        })
        .collect()
}

/// Move a window-space tab rectangle into the scroll viewport's own coordinate space.
///
/// The viewport is absolutely positioned at `viewport[0..2]` and clips its children, so a tab drawn
/// from the window-space rectangle would be offset twice: vertically under the strip and clipped at
/// its bottom edge.
fn viewport_local(rect: [f32; 4], viewport: [f32; 4]) -> [f32; 4] {
    [rect[0] - viewport[0], rect[1] - viewport[1], rect[2], rect[3]]
}

/// One tab: title, optional pending/error marker and its own close button.
fn tab_element(
    id: WindowId,
    tab: &TabView,
    rect: [f32; 4],
    hovered: bool,
    cx: &mut Context<WindowHost>,
) -> AnyElement {
    let tab_id = tab.id;
    let active = tab.active;
    let can_rename = tab.kind == TabKind::Board && tab.rename.is_none();
    // Chrome-style: the active tab takes the board's own background and joins it; inactive tabs
    // sit flat on the darker strip and only get a soft fill on hover.
    let (fill, ink) = if active {
        (theme::WELL_BG, theme::INK_STRONG)
    } else if hovered {
        (0, theme::INK_STRONG)
    } else if tab.kind.is_pending() {
        (0, theme::SUBTLE)
    } else if tab.kind == TabKind::Failed {
        (0, theme::DANGER)
    } else {
        (0, theme::INK)
    };
    // Chrome keeps one weight for every tab; only the colour changes.
    let text = ui_view::style_text(div(), theme::TYPE_CAPTION_MEDIUM);
    // Title fade (Chrome masks the end of a long title instead of an ellipsis): a gradient from
    // the tab's own background (transparent) to opaque over the title's last `FADE_W` points.
    let fade_bg: gpui_kit::Hsla = col(if active {
        theme::WELL_BG
    } else if hovered {
        theme::ISLAND_RAISED
    } else {
        theme::TAB_STRIP_BG
    })
    .into();
    let fade_clear = gpui_kit::Hsla { a: 0.0, ..fade_bg };
    let mut element = div()
        .id(("tab", tab_id.get()))
        .absolute()
        .left(px(rect[0]))
        .top(px(rect[1]))
        .w(px(rect[2]))
        .h(px(rect[3]))
        .px(px(TAB_PAD_R))
        .pl(px(TAB_PAD_L))
        .rounded_t(px(TAB_R))
        .pb(px(CONTENT_PAD_B))
        .bg(col(fill))
        .when(hovered && !active, |d| {
            d.child(
                div()
                    .absolute()
                    .left(px(HOVER_INSET))
                    .right(px(HOVER_INSET))
                    // Centred on the content line (`CONTENT_CY`), clear of the tab's bottom.
                    .top(px(CONTENT_CY - TAB_TOP - 12.0))
                    .bottom(px(TAB_TOP + TAB_H - CONTENT_CY - 12.0))
                    .rounded(px(theme::R_SM))
                    .bg(col(theme::ISLAND_RAISED)),
            )
        })
        .flex()
        .items_center()
        .gap(px(theme::SPACE_8))
        .overflow_hidden()
        .cursor_pointer()
        .on_hover(cx.listener(move |host, hovered: &bool, _, cx| {
            let next = if *hovered { Some(tab_id) } else { None };
            if next.is_some() && host.strip.hovered != next {
                host.strip.hovered = next;
                cx.notify();
            } else if !*hovered && host.strip.hovered == Some(tab_id) {
                host.strip.hovered = None;
                cx.notify();
            }
        }))
        .on_mouse_down(MouseButton::Left, cx.listener(move |host, event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            host.strip.menu = None;
            if event.click_count == 2 && active && can_rename {
                // Double-click renames the board in place; same core path as `Action::RenameBoard`.
                if let Some(studio) = crate::window_host::live_studio(id, tab_id, cx) {
                    studio.update(cx, |studio, cx| {
                        studio.dispatch_event(ref_core::Event::Run(Action::RenameBoard), window, cx);
                    });
                }
                return;
            }
            activate(id, tab_id, cx);
        }))
        .on_mouse_down(MouseButton::Right, cx.listener(move |host, _: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            host.strip.menu = Some(Menu { tab: tab_id });
            cx.notify();
        }));
    let (icon, icon_ink) = match tab.kind {
        TabKind::Failed => ("alert-triangle.svg", theme::DANGER),
        TabKind::Home => ("boards-grid.svg", ink),
        TabKind::Opening => ("hourglass.svg", ink),
        TabKind::Board | TabKind::Restored => ("board.svg", ink),
    };
    element = match (&tab.favicon, tab.kind) {
        (Some(favicon), TabKind::Board) => element.child(
            div()
                .size(px(theme::ICO))
                .flex_shrink_0()
                .rounded(px(FAVICON_RADIUS))
                .overflow_hidden()
                .child(img(favicon.image.clone()).size_full().object_fit(ObjectFit::Cover)),
        ),
        _ => element.child(
            svg()
                .path(icon)
                .size(px(theme::ICO))
                .flex_shrink_0()
                .text_color(col(icon_ink)),
        ),
    };
    element
        .child(
            div()
                .relative()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .child(match tab.rename.clone() {
                    Some(input) => div()
                        .capture_key_down(cx.listener(move |host, event: &KeyDownEvent, window, cx| {
                            if event.keystroke.key == "escape" {
                                if let Some(studio) = crate::window_host::live_studio(id, tab_id, cx) {
                                    studio.update(cx, |studio, cx| ui_view::cancel_title_rename(studio, window, cx));
                                }
                                host.strip.menu = None;
                                window.prevent_default();
                                cx.stop_propagation();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(ui_view::style_input(
                            gpui_kit::component::input::Input::new(&input),
                            theme::TYPE_CAPTION_MEDIUM,
                            theme::INK_STRONG,
                        ))
                        .into_any_element(),
                    None => text
                        .whitespace_nowrap()
                        .text_color(col(ink))
                        .child(tab.title.clone())
                        .into_any_element(),
                })
                .when(tab.rename.is_none(), |d| d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(FADE_W))
                        .bg(gpui_kit::linear_gradient(
                            90.0,
                            gpui_kit::linear_color_stop(fade_clear, 0.0),
                            gpui_kit::linear_color_stop(fade_bg, 1.0),
                        )),
                )),
        )
        .child(close_button(id, tab_id, close_shown(active, hovered), cx))
        .into_any_element()
}

/// Independent close hit box; pressing it never activates the tab.
///
/// `shown` only hides the glyph of an inactive, unhovered tab; the 20×20 hit box stays mounted so
/// clicking where `Hits::closes` says there is a close button always closes the tab.
fn close_button(id: WindowId, tab: TabId, shown: bool, cx: &mut Context<WindowHost>) -> AnyElement {
    div()
        .id(("tab-close", tab.get()))
        .size(px(CLOSE_BOX))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .cursor_pointer()
        .hover(|d| d.bg(col(theme::ISLAND_RAISED)))
        .active(|d| d.opacity(theme::OPACITY_PRESSED))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |host, _, _, cx| {
            cx.stop_propagation();
            host.strip.menu = None;
            host.strip.hovered = None;
            cx.defer(move |cx| close_tab(id, tab, cx));
        }))
        .child(
            svg()
                .path("close.svg")
                .size(px(theme::ICO_XS))
                .text_color(col(theme::INK))
                .when(!shown, |d| d.opacity(0.0)),
        )
        .into_any_element()
}

/// `+` opens Home in a new tab of this window.
fn plus_button(
    id: WindowId,
    rect: [f32; 4],
    overflow: bool,
    cx: &mut Context<WindowHost>,
) -> AnyElement {
    div()
        .id(("tab-plus", id.get()))
        .absolute()
        .left(px(rect[0]))
        .top(px(rect[1]))
        .w(px(rect[2]))
        .h(px(rect[3]))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .cursor_pointer()
        .hover(|d| d.bg(col(theme::ROW_HOVER_BG)))
        .active(|d| d.opacity(theme::OPACITY_PRESSED))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |host, _, _, cx| {
            host.strip.menu = None;
            // Keep the tab row scrolled to the end so the new Home tab is visible.
            if overflow {
                host.strip.scroll = f32::MAX;
            }
            // Defer: this listener holds the host, and `new_home_tab` updates it.
            cx.defer(move |cx| new_home_tab(id, cx));
        }))
        .child(
            svg()
                .path("plus.svg")
                .size(px(theme::ICO))
                .text_color(col(theme::MUTED)),
        )
        .into_any_element()
}

/// Accent bar at the insertion slot of a tab drag (Wave 5 sets [`State::insertion`]).
fn insertion_marker(layout: &Layout, slot: usize, offset: f32) -> AnyElement {
    let x = if slot == 0 {
        layout.viewport[0]
    } else {
        layout.tabs[slot - 1][0] + layout.tabs[slot - 1][2] + TAB_GAP * 0.5 - 1.0
    };
    div()
        .id("tab-insert")
        .absolute()
        .left(px((x - offset).max(0.0)))
        .top(px(theme::SPACE_4))
        .w(px(theme::BORDER_W * 2.0))
        .h(px(TAB_H - theme::SPACE_8))
        .rounded(px(theme::R_XS))
        .bg(col(theme::ACCENT))
        .into_any_element()
}

fn menu_divider() -> gpui_kit::Div {
    div()
        .h(px(theme::BORDER_W))
        .w_full()
        .flex_shrink_0()
        .my(px(theme::SPACE_4))
        .bg(col(theme::LINE_SOFT))
}

/// Dismiss backdrop plus the per-tab context menu surface.
#[allow(clippy::too_many_arguments)]
fn menu_elements(
    id: WindowId,
    tabs: &[TabView],
    active: Option<TabId>,
    has_selection: bool,
    layout: &Layout,
    height: f32,
    menu: Menu,
    cx: &mut Context<WindowHost>,
) -> Vec<AnyElement> {
    let Some(target) = tabs.iter().find(|tab| tab.id == menu.tab) else {
        return Vec::new();
    };
    let width = layout.strip[2];
    let left = layout
        .tabs
        .iter()
        .zip(tabs.iter())
        .find(|(_, tab)| tab.id == menu.tab)
        .map(|(rect, _)| (*rect)[0])
        .unwrap_or(layout.viewport[0])
        .clamp(theme::SPACE_8, (width - MENU_W - theme::SPACE_8).max(theme::SPACE_8));
    let ws = cx.global::<DesktopWorkspace>();
    let destinations: Vec<_> = ws
        .tabs
        .windows()
        .iter()
        .map(|window| window.id())
        .filter(|&window| window != id && ws.has_host(window))
        .filter_map(|window| {
            let active = ws.tab_views(window, cx).into_iter().find(|tab| tab.active)?;
            Some((window, active.title))
        })
        .collect();
    let entries = menu_model(target, active, has_selection, &destinations);
    let top = STRIP_H + theme::SPACE_4;
    let max_height = (height - top - theme::SPACE_8).clamp(0.0, theme::DIALOG_MAX_H);
    let mut menu_surface_el = super::menu_surface("tab-menu", MENU_W)
        .absolute()
        .left(px(left))
        .top(px(top))
        .max_h(px(max_height))
        .flex()
        .flex_col();
    for entry in entries {
        if entry.divider {
            menu_surface_el = menu_surface_el.child(menu_divider());
        }
        let command = entry.command;
        let mut row = div()
            .id(match command {
                MenuCommand::CloseTab => ElementId::from("tab-menu-close"),
                MenuCommand::MoveToNewWindow => ElementId::from("tab-menu-move-window"),
                MenuCommand::MoveToWindow(window) => ("tab-menu-move-to-window", window.get()).into(),
                MenuCommand::CopySelection => ElementId::from("tab-menu-copy"),
                MenuCommand::Reveal => ElementId::from("tab-menu-reveal"),
            })
            .h(px(theme::CTL_SM))
            .w_full()
            .flex_shrink_0()
            .px(px(theme::SPACE_8))
            .rounded(px(theme::R_XS))
            .flex()
            .items_center()
            .when(entry.enabled, |d| {
                d.cursor_pointer()
                    .hover(|d| d.bg(col(theme::ISLAND_RAISED)))
                    .active(|d| d.opacity(theme::OPACITY_PRESSED))
            })
            .when(!entry.enabled, |d| d.opacity(theme::OPACITY_DISABLED))
            .child(
                ui_view::style_text(div(), theme::TYPE_CONTROL)
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(col(theme::INK))
                    .child(entry.label),
            );
        if entry.enabled {
            row = row.on_click(cx.listener(move |host, _, _, cx| {
                cx.stop_propagation();
                host.strip.menu = None;
                host.strip.hovered = None;
                cx.notify();
                match command {
                    MenuCommand::CloseTab => {
                        let tab = menu.tab;
                        cx.defer(move |cx| close_tab(id, tab, cx));
                    }
                    MenuCommand::MoveToNewWindow => {
                        dispatch_tab_action(menu.tab, Action::MoveTabToNewWindow, cx)
                    }
                    MenuCommand::MoveToWindow(target) => cx.defer(move |cx| {
                        let ws = cx.global::<DesktopWorkspace>();
                        if let Some(window) = ws.tabs.window(target) {
                            move_to_existing_window(menu.tab, target, window.len(), cx);
                        }
                    }),
                    MenuCommand::CopySelection => publish_transfer(id, menu.tab, cx),
                    MenuCommand::Reveal => {
                        let dir = cx
                            .global::<DesktopWorkspace>()
                            .tabs
                            .tab(menu.tab)
                            .and_then(|tab| tab.slot().board())
                            .map(|key| key.root.join("boards").join(&key.board));
                        if let Some(dir) = dir.filter(|dir| dir.exists()) {
                            crate::platform::reveal_path(&dir);
                        }
                    }
                }
            }));
        }
        menu_surface_el = menu_surface_el.child(row);
    }
    vec![
        div()
            .id(("tab-menu-backdrop", id.get()))
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|host, _, _, cx| {
                cx.stop_propagation();
                host.strip.menu = None;
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(|host, _, _, cx| {
                cx.stop_propagation();
                host.strip.menu = None;
                cx.notify();
            }))
            .into_any_element(),
        menu_surface_el.into_any_element(),
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn context_submenu_sits_beside_trigger_row_and_flips_left() {
        use super::super::submenu_origin;
        let (l, t) = submenu_origin(100., 240., 236., 1200., 40.);
        assert_eq!((l, t), (100. + 236. + theme::SPACE_6, 240.));
        let (l, _) = submenu_origin(900., 240., 236., 1200., 40.);
        assert_eq!(l, 900. - 236. - theme::SPACE_6);
        assert_eq!(submenu_origin(100., 10., 236., 1200., 40.).1, 40.);
    }

    use super::*;

    fn windows_insets() -> (f32, f32) {
        insets(0.0, theme::win_caption_clear_w(ref_core::Platform::Windows))
    }

    fn macos_insets() -> (f32, f32) {
        insets(theme::traffic_light_clear_w(ref_core::Platform::Mac), 0.0)
    }

    /// A registered window and `count` Home tabs: real monotonic ids for the rectangles.
    fn new_ids(count: usize) -> (WindowId, Vec<TabId>) {
        let mut workspace = crate::workspace::Workspace::<()>::new();
        let window = workspace.create_window();
        let tabs = (0..count)
            .map(|_| {
                workspace
                    .add_tab(window, crate::workspace::TabSlot::Home)
                    .expect("new window accepts tabs")
            })
            .collect();
        (window, tabs)
    }

    fn strip_hits(window: WindowId, layout: &Layout, ids: &[TabId]) -> Hits {
        Hits {
            window,
            strip: layout.strip,
            viewport: layout.viewport,
            lead: layout.lead,
            gap: layout.gap,
            plus: layout.plus,
            tabs: ids
                .iter()
                .copied()
                .zip(layout.tabs.iter().copied())
                .collect(),
            closes: layout
                .tabs
                .iter()
                .zip(ids.iter())
                .filter_map(|(rect, tab)| Some((*tab, close_rect(*rect)?)))
                .collect(),
        }
    }

    /// Presentation rows for `ids`, with `active` selected.
    fn views(ids: &[TabId], active: Option<TabId>) -> Vec<TabView> {
        ids.iter()
            .map(|&id| TabView {
                id,
                title: "Board".into(),
                kind: TabKind::Board,
                active: Some(id) == active,
                can_accept_transfer: true,
                favicon: None,
                rename: None,
            })
            .collect()
    }

    #[test]
    fn insets_clear_mac_traffic_lights_and_windows_captions() {
        let (lead, trail) = macos_insets();
        // Same content origin as the top bar island (14 + 1 + 4) plus the 69px light clearance.
        assert_eq!(lead, 91.0);
        assert!(lead >= theme::TRAFFIC_LIGHT_RIGHT_X + theme::SPACE_10);
        assert_eq!(trail, theme::SPACE_8);
        // Fullscreen macOS hides the lights: only the edge inset remains.
        let (lead, _) = insets(0.0, 0.0);
        assert_eq!(lead, theme::SPACE_8);

        let (lead, trail) = windows_insets();
        assert_eq!(lead, theme::SPACE_8);
        assert_eq!(
            trail,
            theme::win_caption_clear_w(ref_core::Platform::Windows) + theme::SPACE_8
        );
        assert!(theme::win_caption_clear_w(ref_core::Platform::Windows) >= theme::WIN_CAPTION_BAR_W);
    }

    #[test]
    fn tabs_fit_or_scroll_cleanly_at_every_window_width() {
        for ((lead, trail), platform) in [
            (macos_insets(), ref_core::Platform::Mac),
            (windows_insets(), ref_core::Platform::Windows),
        ] {
            for width in [theme::WINDOW_MIN_W, 900.0, theme::WINDOW_DEFAULT_W] {
                for count in 1..=10usize {
                    let strip = layout(width, lead, trail, count, Some(0), 0.0);
                    let what = format!("{platform:?} width={width} count={count}");
                    assert_eq!(strip.tabs.len(), count, "{what}");
                    if strip.overflow {
                        // Full row: minimum-width tabs that fit the scroll viewport exactly.
                        assert_eq!(strip.tab_w, TAB_MIN_W, "{what}");
                        assert!(strip.max_scroll > 0.0, "{what}");
                        assert!((strip.gap[2] - GAP_MIN_W).abs() <= 0.01, "{what}");
                    } else {
                        // Every tab fits, inside the tab width range and clear of the insets.
                        assert!(strip.tab_w >= TAB_MIN_W && strip.tab_w <= TAB_MAX_W, "{what}");
                        assert!(strip.gap[2] >= GAP_MIN_W - 0.01, "{what}");
                    }
                    for (index, tab) in strip.tabs.iter().enumerate() {
                        let inside = tab[0] + tab[2] <= strip.viewport[0] + strip.viewport[2] + 0.01;
                        assert!(
                            tab[0] >= strip.viewport[0] - 0.01,
                            "tab {index} starts before the tab row ({what})"
                        );
                        if !strip.overflow {
                            assert!(inside, "tab {index} overflows the row ({what})");
                        }
                        if let Some(next) = strip.tabs.get(index + 1) {
                            assert!(
                                tab[0] + tab[2] + TAB_GAP <= next[0] + 0.01,
                                "tabs overlap ({what})"
                            );
                        }
                        // Close buttons stay inside their tab.
                        let close = close_rect(*tab).expect("closable tab");
                        assert!(
                            close[0] >= tab[0] && close[0] + close[2] <= tab[0] + tab[2] + 0.01,
                            "{what}"
                        );
                    }
                    // `+` follows the visible row (or the last tab when everything fits) and
                    // nothing runs under the Windows caption buttons.
                    if !strip.overflow {
                        let last = strip.tabs.last().expect("count >= 1");
                        assert!(strip.plus[0] >= last[0] + last[2] + TAB_GAP - 0.01, "{what}");
                    } else {
                        assert!(strip.plus[0] >= lead + strip.viewport[2] + TAB_GAP - 0.01, "{what}");
                    }
                    assert!(strip.plus[0] + strip.plus[2] <= width - trail + 0.01, "{what}");
                    assert!((strip.gap[0] + strip.gap[2] - (width - trail)).abs() <= 0.01, "{what}");
                }
            }
        }
    }

    #[test]
    fn tabs_are_placed_inside_the_clipped_viewport() {
        let (lead, trail) = windows_insets();
        let strip = layout(theme::WINDOW_MIN_W, lead, trail, 3, Some(0), 0.0);
        // The viewport is vertically centred in the strip; tabs must start at its own top edge,
        // otherwise they would be shifted a second TAB_Y down and clipped at the bottom.
        assert_eq!(strip.viewport[1], TAB_Y);
        for rect in &strip.tabs {
            let local = viewport_local(*rect, strip.viewport);
            assert_eq!(local[1], 0.0);
            assert!(local[1] + local[3] <= strip.viewport[3] + 0.01);
            assert!((local[0] - (rect[0] - strip.viewport[0])).abs() <= 0.01);
        }
    }

    #[test]
    fn manual_scroll_survives_until_the_selection_moves() {
        let (lead, trail) = windows_insets();
        let (_, ids) = new_ids(14);
        let mut state = State::default();

        // Tab 0 is revealed on the first paint; the user can then wheel to the end of the row and
        // the next paint keeps that offset instead of snapping back to the selection.
        let first = views(&ids, Some(ids[0]));
        let base = resolve_scroll(&first, theme::WINDOW_MIN_W, lead, trail, &mut state);
        assert!(base.overflow);
        assert_eq!(base.scroll, 0.0);
        assert_eq!(state.revealed_active, Some(ids[0]));
        state.scroll = base.max_scroll;
        let scrolled = resolve_scroll(&first, theme::WINDOW_MIN_W, lead, trail, &mut state);
        assert_eq!(scrolled.scroll, base.max_scroll);

        // Selecting the last tab reveals it; wheeling back to the start then sticks there too.
        let last = views(&ids, Some(ids[13]));
        let revealed = resolve_scroll(&last, theme::WINDOW_MIN_W, lead, trail, &mut state);
        assert_eq!(revealed.scroll, base.max_scroll);
        state.scroll = 0.0;
        let at_start = resolve_scroll(&last, theme::WINDOW_MIN_W, lead, trail, &mut state);
        assert_eq!(at_start.scroll, 0.0);
        assert!(at_start.tabs[13][0] >= at_start.viewport[0] + at_start.viewport[2]);

        // Moving the selection back to tab 0 reveals it again.
        let back = resolve_scroll(&first, theme::WINDOW_MIN_W, lead, trail, &mut state);
        assert_eq!(back.scroll, 0.0);
        assert_eq!(back.tabs[0][0], back.viewport[0]);
    }

    #[test]
    fn wheel_towards_the_row_end_scrolls_right() {
        // GPUI reports the opposite of the content movement, like `wheel_input` in the canvas.
        let wheel_down = ScrollEvent {
            delta: ScrollDelta::Pixels(gpui_kit::point(px(-4.0), px(-8.0))),
            ..ScrollEvent::default()
        };
        assert_eq!(scroll_step(&wheel_down), 12.0);
        let wheel_up = ScrollEvent {
            delta: ScrollDelta::Pixels(gpui_kit::point(px(4.0), px(8.0))),
            ..ScrollEvent::default()
        };
        assert_eq!(scroll_step(&wheel_up), -12.0);
        let trackpad = ScrollEvent {
            delta: ScrollDelta::Lines(gpui_kit::point(-1.0, -2.0)),
            ..ScrollEvent::default()
        };
        assert_eq!(scroll_step(&trackpad), 3.0 * LINE_SCROLL);
    }

    #[test]
    fn active_tab_is_revealed_in_both_directions() {
        let (lead, trail) = windows_insets();
        let count = 14;
        let base = layout(theme::WINDOW_MIN_W, lead, trail, count, Some(0), 0.0);
        assert_eq!(base.scroll, 0.0);
        // Selecting the last tab scrolls it fully into view.
        let last = layout(theme::WINDOW_MIN_W, lead, trail, count, Some(count - 1), 0.0);
        assert!(last.scroll > 0.0);
        let active = last.tabs[count - 1];
        assert!(active[0] >= last.viewport[0] - 0.01);
        assert!(active[0] + active[2] <= last.viewport[0] + last.viewport[2] + 0.01);
        // Selecting the first tab again scrolls back to the start.
        let first = layout(theme::WINDOW_MIN_W, lead, trail, count, Some(0), last.scroll);
        assert_eq!(first.scroll, 0.0);
        assert_eq!(first.tabs[0][0], first.viewport[0]);
    }

    #[test]
    fn hit_test_prefers_close_then_plus_then_tab_and_never_drag_on_controls() {
        let (lead, trail) = windows_insets();
        let (window, tab_ids) = new_ids(2);
        let strip = layout(theme::WINDOW_MIN_W, lead, trail, 2, Some(0), 0.0);
        let hit_map = strip_hits(window, &strip, &tab_ids);

        let tab = strip.tabs[0];
        let close = close_rect(tab).expect("close");
        assert_eq!(
            hit_map.hit([tab[0] + theme::SPACE_2, tab[1] + TAB_H * 0.5]),
            StripHit::Tab(tab_ids[0])
        );
        assert_eq!(
            hit_map.hit([close[0] + close[2] * 0.5, close[1] + close[3] * 0.5]),
            StripHit::Close(tab_ids[0])
        );
        assert_eq!(
            hit_map.hit([strip.plus[0] + 2.0, strip.plus[1] + 2.0]),
            StripHit::Plus
        );
        assert_eq!(
            hit_map.hit([strip.gap[0] + 4.0, STRIP_H * 0.5]),
            StripHit::Gap
        );
        assert!(hit_map.is_drag_area([strip.gap[0] + 4.0, STRIP_H * 0.5]));
        // Every actual control is a non-drag hit, so Windows never enters its caption move loop.
        assert!(!hit_map.is_drag_area([tab[0] + 2.0, tab[1] + 2.0]));
        assert!(!hit_map.is_drag_area([strip.plus[0] + 2.0, strip.plus[1] + 2.0]));
        assert!(!hit_map.is_drag_area([close[0] + 1.0, close[1] + 1.0]));
        // Outside the titlebar row nothing is claimed; the band above a tab is strip background
        // (no tab, no drag), while tabs run down to the strip's bottom edge (Chrome-style).
        assert_eq!(hit_map.hit([10.0, STRIP_H + 10.0]), StripHit::None);
        assert_eq!(hit_map.hit([tab[0] + 2.0, 2.0]), StripHit::Strip);
        assert_eq!(hit_map.hit([tab[0] + 2.0, STRIP_H - 2.0]), StripHit::Tab(tab_ids[0]));
    }

    #[test]
    fn overflow_scroll_hit_testing_matches_the_painted_tabs() {
        let (lead, trail) = windows_insets();
        let (window, tab_ids) = new_ids(14);
        let strip = layout(theme::WINDOW_MIN_W, lead, trail, 14, Some(13), 0.0);
        let hit_map = strip_hits(window, &strip, &tab_ids);
        for (index, rect) in strip.tabs.iter().enumerate() {
            let center = [rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5];
            if center[0] < strip.viewport[0]
                || center[0] >= strip.viewport[0] + strip.viewport[2]
            {
                continue;
            }
            assert_eq!(hit_map.hit(center), StripHit::Tab(tab_ids[index]));
        }
        // The selected tab is scrolled into view and stays hittable.
        let active = strip.tabs[13];
        assert_eq!(
            hit_map.hit([active[0] + active[2] * 0.5, active[1] + active[3] * 0.5]),
            StripHit::Tab(tab_ids[13])
        );
    }

    #[test]
    fn insertion_slot_splits_tabs_at_their_midpoint() {
        let (lead, trail) = macos_insets();
        let strip = layout(900.0, lead, trail, 3, Some(1), 0.0);
        assert_eq!(slot_at(&strip, strip.tabs[0][0] - 20.0), 0);
        assert_eq!(slot_at(&strip, strip.tabs[0][0] + 1.0), 0);
        assert_eq!(slot_at(&strip, strip.tabs[0][0] + strip.tab_w - 1.0), 1);
        assert_eq!(slot_at(&strip, strip.tabs[2][0] + 1.0), 2);
        assert_eq!(slot_at(&strip, strip.tabs[2][0] + strip.tab_w + 40.0), 3);
    }

    #[test]
    fn menu_rows_disable_copy_without_a_selection_or_droppable_target() {
        let (_, tab_ids) = new_ids(2);
        let (source, other) = (tab_ids[0], tab_ids[1]);
        let target = TabView {
            id: other,
            title: "Alpha".into(),
            kind: TabKind::Board,
            active: false,
            can_accept_transfer: true,
            favicon: None,
            rename: None,
        };
        let rows = menu_model(&target, Some(source), false, &[]);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3].command, MenuCommand::Reveal, "board tabs offer Show in Finder/Explorer");
        assert_eq!(rows[0].command, MenuCommand::CloseTab);
        assert!(rows[0].enabled && rows[1].enabled, "tab commands always work");
        assert!(!rows[2].enabled, "no selection to copy");
        assert!(rows[2].divider);

        let rows = menu_model(&target, Some(source), true, &[]);
        assert!(rows[2].enabled);

        // The active tab is the copy source: copying onto itself stays disabled.
        let active = TabView { active: true, ..target.clone() };
        assert!(!menu_model(&active, Some(active.id), true, &[])[2].enabled);

        // Read-only, foreign-locked, waiting-for-access and not-yet-hydrated tabs never take a drop
        // (`WindowHost` derives the flag from `Core::accepts_drop` and the registry slot kind).
        let read_only = TabView { can_accept_transfer: false, ..target.clone() };
        assert!(!menu_model(&read_only, Some(source), true, &[])[2].enabled);
        let restored = TabView { kind: TabKind::Restored, can_accept_transfer: false, ..target };
        assert!(!menu_model(&restored, Some(source), true, &[])[2].enabled);
        let home = TabView { kind: TabKind::Home, id: source, can_accept_transfer: false, ..restored };
        assert!(!menu_model(&home, Some(other), true, &[])[2].enabled);
    }

    #[test]
    fn menu_rows_identify_each_destination_by_its_active_title() {
        let mut tabs = crate::workspace::Workspace::<()>::new();
        let source = tabs.create_window();
        let first = tabs.create_window();
        let second = tabs.create_window();
        let target = TabView {
            id: tabs.add_tab(source, crate::workspace::TabSlot::Home).unwrap(),
            title: "Home".into(),
            kind: TabKind::Home,
            active: true,
            can_accept_transfer: false,
            favicon: None,
            rename: None,
        };
        let destinations = [(first, "Alpha".into()), (second, "Beta".into())];
        let rows = menu_model(&target, Some(target.id), false, &destinations);
        let moves: Vec<_> = rows
            .iter()
            .filter_map(|row| match row.command {
                MenuCommand::MoveToWindow(window) => Some((window, row.label.as_str())),
                _ => None,
            })
            .collect();
        let label = tr("Move to window");
        assert_eq!(
            moves,
            [
                (first, format!("{label}: Alpha").as_str()),
                (second, format!("{label}: Beta").as_str()),
            ],
        );
    }

    #[test]
    fn menu_divider_keeps_its_height_in_a_constrained_menu() {
        assert_eq!(menu_divider().style().flex_shrink, Some(0.));
    }

    #[test]
    fn close_glyph_follows_the_active_or_hovered_tab() {
        assert!(close_shown(true, false));
        assert!(close_shown(true, true));
        assert!(close_shown(false, true));
        assert!(!close_shown(false, false));
        // Every tab publishes a close rect, whether or not it paints the glyph.
        let (lead, trail) = windows_insets();
        let strip = layout(theme::WINDOW_MIN_W, lead, trail, 3, Some(0), 0.0);
        assert!(strip.tabs.iter().all(|tab| close_rect(*tab).is_some()));
    }

    #[test]
    fn unmounted_strip_keeps_the_platform_chrome_clear_of_tabs() {
        // Fullscreen macOS hides the traffic lights, so only the edge pad remains on the left.
        assert_eq!(default_insets(true, Platform::Mac), (theme::SPACE_8, theme::SPACE_8));
        assert_eq!(default_insets(false, Platform::Mac), macos_insets());
        // Windows keeps its caption buttons reachable even when no studio is mounted.
        assert_eq!(default_insets(false, Platform::Windows), windows_insets());
    }

    #[test]
    fn strip_visible_only_with_tabs_and_window_chrome() {
        assert!(is_visible(true, false));
        // Check/bare, gallery, `MIREF_SCREEN` and the web profiles all clear `tabs_enabled`.
        assert!(!is_visible(false, false));
        // Focus, overlay and slideshow hide every piece of window chrome.
        assert!(!is_visible(true, true));
    }

    #[test]
    fn titlebar_visibility_state_transitions() {
        let base = TitleBarInputs {
            hides_chrome: false,
            canvas_first: true,
            pinned: false,
            edge_hovered: false,
            cursor_active: false,
            held: false,
        };
        assert_eq!(TitleBarVisibility::from_setting(Some("always")), TitleBarVisibility::Always);
        assert_eq!(TitleBarVisibility::from_setting(Some("hover")), TitleBarVisibility::Hover);
        assert_eq!(TitleBarVisibility::from_setting(Some("cursorMove")), TitleBarVisibility::CursorMove);
        assert_eq!(TitleBarVisibility::from_setting(Some("never")), TitleBarVisibility::Never);
        assert_eq!(TitleBarVisibility::from_setting(None), TitleBarVisibility::Hover, "canvas-first default");

        // Always: visible at rest, suppressed only by hides_chrome (focus/overlay/slideshow).
        assert!(titlebar_shown(TitleBarVisibility::Always, base));
        assert!(!titlebar_shown(TitleBarVisibility::Always, TitleBarInputs { hides_chrome: true, ..base }));

        // Hover: hidden at rest and on plain cursor movement; reveals on top-edge hover, pin, or held.
        assert!(!titlebar_shown(TitleBarVisibility::Hover, base));
        assert!(!titlebar_shown(TitleBarVisibility::Hover, TitleBarInputs { cursor_active: true, ..base }));
        assert!(titlebar_shown(TitleBarVisibility::Hover, TitleBarInputs { edge_hovered: true, ..base }));
        assert!(titlebar_shown(TitleBarVisibility::Hover, TitleBarInputs { pinned: true, ..base }));
        assert!(titlebar_shown(TitleBarVisibility::Hover, TitleBarInputs { held: true, ..base }));
        assert!(!titlebar_shown(
            TitleBarVisibility::Hover,
            TitleBarInputs { hides_chrome: true, edge_hovered: true, pinned: true, ..base },
        ));

        // CursorMove: hidden while idle; reveals on any cursor motion, edge hover, pin, or held.
        assert!(!titlebar_shown(TitleBarVisibility::CursorMove, base));
        assert!(titlebar_shown(TitleBarVisibility::CursorMove, TitleBarInputs { cursor_active: true, ..base }));
        assert!(titlebar_shown(TitleBarVisibility::CursorMove, TitleBarInputs { edge_hovered: true, ..base }));
        assert!(!titlebar_shown(
            TitleBarVisibility::CursorMove,
            TitleBarInputs { hides_chrome: true, cursor_active: true, ..base },
        ));

        // Never: stays hidden even when hovered, moving, or pinned.
        assert!(!titlebar_shown(TitleBarVisibility::Never, base));
        assert!(!titlebar_shown(
            TitleBarVisibility::Never,
            TitleBarInputs { edge_hovered: true, cursor_active: true, pinned: true, held: true, ..base },
        ));
    }

    #[test]
    fn titlebar_press_and_move_threshold() {
        let default = TitlebarPolicy::default();
        assert_eq!(classify_titlebar_press(1, default), TitlebarPressAction::ArmMoveThreshold);
        assert_eq!(classify_titlebar_press(2, default), TitlebarPressAction::ToggleMaximize);

        // Zero threshold moves immediately on press; positive threshold requires distance >= threshold.
        assert_eq!(
            classify_titlebar_press(1, TitlebarPolicy { move_threshold: 0.0, ..default }),
            TitlebarPressAction::StartMoveImmediately,
        );
        assert!(!exceeded_move_threshold([10.0, 10.0], [13.0, 10.0], 5.0));
        assert!(exceeded_move_threshold([10.0, 10.0], [13.0, 14.0], 5.0));
        assert!(!exceeded_move_threshold([10.0, 10.0], [10.0, 10.0], 0.0));
        assert!(exceeded_move_threshold([10.0, 10.0], [10.5, 10.0], 0.0));

        // doubleClickTitleMaximize = false disables double-click zoom.
        assert_eq!(
            classify_titlebar_press(2, TitlebarPolicy { double_click_maximize: false, ..default }),
            TitlebarPressAction::Ignore,
        );

        // lockWindowMaximized locks single-drag move while keeping double-click restore allowed;
        // explicit LockWindow blocks both.
        let max_locked = TitlebarPolicy { move_locked: true, explicit_locked: false, ..default };
        assert_eq!(classify_titlebar_press(1, max_locked), TitlebarPressAction::Ignore);
        assert_eq!(classify_titlebar_press(2, max_locked), TitlebarPressAction::ToggleMaximize);
        let explicit = TitlebarPolicy { move_locked: true, explicit_locked: true, ..default };
        assert_eq!(classify_titlebar_press(1, explicit), TitlebarPressAction::Ignore);
        assert_eq!(classify_titlebar_press(2, explicit), TitlebarPressAction::Ignore);
    }
}
