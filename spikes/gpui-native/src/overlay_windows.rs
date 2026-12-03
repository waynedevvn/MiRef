//! Borderless per-image overlay child windows (`#101`).
//!
//! When Overlay mode activates with `overlayPerImageWindow == true` and 1..=32 visible unlocked
//! media items selected, each selected image/GIF/video opens in its own borderless transparent
//! always-on-top GPUI popup window. Dragging moves the item and scrolling scales it around its
//! centre; exiting Overlay mode commits every moved/resized item to `Core` in a single undo step
//! and closes every child window. Selections above [`MAX_OVERLAY_ITEM_WINDOWS`] fall back to the
//! single-board overlay with a notice.

use crate::platform;
use crate::window_host;
use crate::workspace::TabId;
use gpui_kit::*;
use ref_core::action::Action;
use ref_core::camera::Camera;
use ref_core::modes::{OverlayItemWindow, WindowLevel};
use ref_core::{Core, Effect, Event, ui};
use ref_editor::{Kind, Node};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

/// Maximum per-image overlay child windows spawned before falling back to single-board overlay.
pub(crate) const MAX_OVERLAY_ITEM_WINDOWS: usize = 32;
/// Minimum screen size (logical px) for a per-image overlay child window.
const MIN_WINDOW_PX: f64 = 32.0;
/// Maximum screen size (logical px) for a per-image overlay child window.
const MAX_WINDOW_PX: f64 = 8192.0;

/// Initial geometry and media identity for one per-image overlay child window.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OverlayItemSpec {
    /// Board item id.
    pub id: String,
    /// Content-addressed media blob hash, if any.
    pub asset: Option<String>,
    /// World rect `[x, y, width, height]` when overlay started.
    pub initial_world: [f64; 4],
    /// Global top-left logical screen rect `[x, y, width, height]`.
    pub screen_rect: [f64; 4],
    /// Initial window opacity (`0.05..=1.0`).
    pub opacity: f64,
}

/// Decision for entering Overlay mode on desktop.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OverlayPlan {
    /// Use the existing single-board transparent overlay window.
    SingleBoard {
        /// Set when the selection exceeded [`MAX_OVERLAY_ITEM_WINDOWS`] so the shell shows a notice.
        capped_count: Option<usize>,
    },
    /// Spawn 1..=[`MAX_OVERLAY_ITEM_WINDOWS`] per-image borderless child windows.
    PerItem(Vec<OverlayItemSpec>),
}

/// High-level per-image overlay session transition derived from `was_overlay -> now_overlay`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OverlayTransition {
    /// Overlay state did not cross an enter/exit boundary (or parent window is not presented).
    None,
    /// Overlay just activated on a presented board window.
    Enter(OverlayPlan),
    /// Overlay just deactivated; close any per-image child windows, restore parent, and commit edits.
    Exit,
}

/// Compute the pure per-image overlay transition after a `Core::dispatch` step.
#[allow(clippy::too_many_arguments)]
pub(crate) fn overlay_transition(
    was_overlay: bool,
    now_overlay: bool,
    presented: bool,
    per_image_enabled: bool,
    items: &[&Node],
    selected_before: &[String],
    camera: Camera,
    window_origin: [f64; 2],
    opacity: f64,
) -> OverlayTransition {
    if !was_overlay && now_overlay && presented {
        OverlayTransition::Enter(plan_overlay_windows(
            per_image_enabled,
            items,
            selected_before,
            camera,
            window_origin,
            opacity,
        ))
    } else if was_overlay && !now_overlay {
        OverlayTransition::Exit
    } else {
        OverlayTransition::None
    }
}

/// Idempotent event dispatched by a per-image overlay child window to leave overlay mode.
///
/// Uses `Panel::Overlay`'s `"overlay:exit"` command rather than toggling `Action::OverlayMode`,
/// so duplicate exit triggers can never bounce overlay back on as a single-board overlay.
pub(crate) fn overlay_exit_event() -> Event {
    Event::Ui(ui::Panel::Overlay, "overlay:exit".into(), ui::Value::Click)
}

/// How a per-image overlay child window handles a key-down event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayChildKeyAction {
    /// Ignore and allow normal propagation.
    Ignore,
    /// Stop propagation without dispatching another exit (e.g. key repeat while held).
    ConsumeOnly,
    /// Stop propagation and dispatch [`overlay_exit_event`] to the owning board tab.
    ExitOverlay,
}

/// Classify a keystroke delivered to a per-image overlay child window.
///
/// Matches `Escape`, `Cmd+Y`, and `Ctrl+Y`. Every matching keystroke (including key repeat) must
/// stop propagation so macOS AppKit does not fall through from `performKeyEquivalent:` to the
/// `View -> Overlay mode` menu item and toggle single-board overlay back on.
pub(crate) fn classify_child_key(
    key: &str,
    platform: bool,
    control: bool,
    alt: bool,
    shift: bool,
    is_held: bool,
) -> OverlayChildKeyAction {
    let is_escape = key == "escape" && !platform && !control && !alt;
    let is_overlay_chord =
        key.eq_ignore_ascii_case("y") && (platform || control) && !alt && !shift;
    if !is_escape && !is_overlay_chord {
        return OverlayChildKeyAction::Ignore;
    }
    if is_held {
        OverlayChildKeyAction::ConsumeOnly
    } else {
        OverlayChildKeyAction::ExitOverlay
    }
}

/// Mutable live state of one per-image overlay child window while overlay is active.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OverlayItemState {
    pub spec: OverlayItemSpec,
    /// Current global top-left logical screen rect `[x, y, width, height]`.
    pub current_screen: [f64; 4],
    /// Current board world rect `[x, y, width, height]`.
    pub current_world: [f64; 4],
    /// Whether the user dragged or wheel-scaled this child window.
    pub dirty: bool,
}

impl OverlayItemState {
    pub(crate) fn new(spec: OverlayItemSpec) -> Self {
        let current_screen = spec.screen_rect;
        let current_world = spec.initial_world;
        Self { spec, current_screen, current_world, dirty: false }
    }
}

/// World-space geometry update to commit back to `Core` when exiting per-image overlay.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OverlayItemCommit {
    pub id: String,
    pub world: [f64; 4],
}

/// Decide whether Overlay mode should open per-image child windows or stay on single-board overlay.
///
/// Only visible, unlocked media items (`Image`, `Gif`, `Video`) among `selected` (expanding any
/// selected group members) qualify. Returns `PerItem` for `1..=32` items and falls back to
/// `SingleBoard { capped_count: Some(n) }` above 32 items.
pub(crate) fn plan_overlay_windows(
    enabled: bool,
    items: &[&Node],
    selected: &[String],
    camera: Camera,
    window_origin: [f64; 2],
    opacity: f64,
) -> OverlayPlan {
    if !enabled || selected.is_empty() || !camera.zoom.is_finite() || camera.zoom <= 0.0 {
        return OverlayPlan::SingleBoard { capped_count: None };
    }
    let mut expanded: Vec<String> = Vec::with_capacity(selected.len());
    for id in selected {
        if !expanded.iter().any(|existing| existing == id) {
            expanded.push(id.clone());
        }
        // Expand any selected group id or group member into all visible members of that group.
        for node in items {
            if node.group.as_deref() == Some(id.as_str())
                && !expanded.iter().any(|existing| existing == &node.id)
            {
                expanded.push(node.id.clone());
            }
        }
    }
    let mut media: Vec<&Node> = Vec::new();
    for id in &expanded {
        if let Some(node) = items.iter().copied().find(|n| &n.id == id)
            && !node.hidden
            && !node.locked
            && matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video)
            && !media.iter().any(|existing| existing.id == node.id)
        {
            media.push(node);
        }
    }
    if media.is_empty() {
        return OverlayPlan::SingleBoard { capped_count: None };
    }
    if media.len() > MAX_OVERLAY_ITEM_WINDOWS {
        return OverlayPlan::SingleBoard { capped_count: Some(media.len()) };
    }
    let clamped_opacity = if opacity.is_finite() { opacity.clamp(0.05, 1.0) } else { 1.0 };
    let specs = media
        .into_iter()
        .map(|node| {
            let a = camera.to_screen([node.x, node.y]);
            let b = camera.to_screen([node.x + node.width, node.y + node.height]);
            let sx = window_origin[0] + a[0].min(b[0]);
            let sy = window_origin[1] + a[1].min(b[1]);
            let sw = (b[0] - a[0]).abs().clamp(MIN_WINDOW_PX, MAX_WINDOW_PX);
            let sh = (b[1] - a[1]).abs().clamp(MIN_WINDOW_PX, MAX_WINDOW_PX);
            OverlayItemSpec {
                id: node.id.clone(),
                asset: node.asset.clone(),
                initial_world: [node.x, node.y, node.width, node.height],
                screen_rect: [sx, sy, sw, sh],
                opacity: clamped_opacity,
            }
        })
        .collect();
    OverlayPlan::PerItem(specs)
}

/// Apply a screen-space pointer drag delta to an overlay child item and mirror it to world space.
pub(crate) fn apply_drag_delta(state: &mut OverlayItemState, screen_delta: [f64; 2], camera: Camera) {
    let [dx, dy] = screen_delta;
    if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) || !camera.zoom.is_finite() || camera.zoom <= 0.0 {
        return;
    }
    state.current_screen[0] += dx;
    state.current_screen[1] += dy;
    let world_dx = if camera.flip_x { -dx / camera.zoom } else { dx / camera.zoom };
    let world_dy = dy / camera.zoom;
    state.current_world[0] += world_dx;
    state.current_world[1] += world_dy;
    state.dirty = true;
}

/// Apply a scroll-wheel delta to scale an overlay child item proportionally around its centre.
pub(crate) fn apply_wheel_scale(state: &mut OverlayItemState, scroll_dy: f64, camera: Camera) {
    if !scroll_dy.is_finite() || scroll_dy == 0.0 || !camera.zoom.is_finite() || camera.zoom <= 0.0 {
        return;
    }
    let factor = (1.0 + scroll_dy.clamp(-120.0, 120.0) * 0.0025).clamp(0.5, 2.0);
    let old_sw = state.current_screen[2].max(1.0);
    let old_sh = state.current_screen[3].max(1.0);
    // Clamp the uniform scale factor so both dimensions stay within [MIN_WINDOW_PX, MAX_WINDOW_PX].
    let min_scale = (MIN_WINDOW_PX / old_sw).max(MIN_WINDOW_PX / old_sh);
    let max_scale = (MAX_WINDOW_PX / old_sw).min(MAX_WINDOW_PX / old_sh);
    let scale = if min_scale <= max_scale {
        factor.clamp(min_scale, max_scale)
    } else {
        1.0
    };
    if (scale - 1.0).abs() < 1e-6 {
        return;
    }
    let new_sw = old_sw * scale;
    let new_sh = old_sh * scale;
    let cx = state.current_screen[0] + old_sw * 0.5;
    let cy = state.current_screen[1] + old_sh * 0.5;
    state.current_screen = [cx - new_sw * 0.5, cy - new_sh * 0.5, new_sw, new_sh];

    let old_ww = state.current_world[2].max(1.0);
    let old_wh = state.current_world[3].max(1.0);
    let new_ww = old_ww * scale;
    let new_wh = old_wh * scale;
    let wcx = state.current_world[0] + old_ww * 0.5;
    let wcy = state.current_world[1] + old_wh * 0.5;
    state.current_world = [wcx - new_ww * 0.5, wcy - new_wh * 0.5, new_ww, new_wh];
    state.dirty = true;
}

/// Collect only items whose world geometry actually changed during per-image overlay.
pub(crate) fn collect_commits(states: &[OverlayItemState]) -> Vec<OverlayItemCommit> {
    states
        .iter()
        .filter(|s| {
            s.dirty
                && s.current_world
                    .iter()
                    .zip(s.spec.initial_world.iter())
                    .any(|(a, b)| (a - b).abs() > 1e-4)
        })
        .map(|s| OverlayItemCommit { id: s.spec.id.clone(), world: s.current_world })
        .collect()
}

/// Commit every moved/scaled per-image overlay item back to `core` in a **single undo step**,
/// preserving the user's prior selection instead of clearing it.
pub(crate) fn commit_edits(core: &mut Core, commits: &[OverlayItemCommit]) -> Vec<Effect> {
    if commits.is_empty() || core.board().is_none() {
        return Vec::new();
    }
    let prior_selection: Vec<String> = core.selection().to_vec();
    let mut effects = Vec::new();
    let state = core.ui_state(false, false);
    // `Event::TextStart` opens a single Loro undo group (`Board::begin_group`), closed by `Event::TextEnd`.
    effects.extend(core.dispatch(Event::TextStart, &state));
    for commit in commits {
        let Some((cur_x, cur_y, cur_w, cur_h, free_ratio, locked)) = core.board().and_then(|b| {
            b.get(&commit.id)
                .map(|n| (n.x, n.y, n.width, n.height, n.free_ratio, n.locked))
        }) else {
            continue;
        };
        if locked {
            continue;
        }
        let s = core.ui_state(false, false);
        effects.extend(core.dispatch(
            Event::Ui(ui::Panel::Layers, format!("layers:item:{}", commit.id), ui::Value::Click),
            &s,
        ));
        let [x, y, w, h] = commit.world;
        if (x - cur_x).abs() > 1e-4 {
            let s = core.ui_state(false, false);
            effects.extend(core.dispatch(
                Event::Ui(ui::Panel::Properties, "properties:x".into(), ui::Value::Text(format!("{x:.3}"))),
                &s,
            ));
        }
        if (y - cur_y).abs() > 1e-4 {
            let s = core.ui_state(false, false);
            effects.extend(core.dispatch(
                Event::Ui(ui::Panel::Properties, "properties:y".into(), ui::Value::Text(format!("{y:.3}"))),
                &s,
            ));
        }
        if (w - cur_w).abs() > 1e-4 {
            let s = core.ui_state(false, false);
            effects.extend(core.dispatch(
                Event::Ui(ui::Panel::Properties, "properties:width".into(), ui::Value::Text(format!("{w:.3}"))),
                &s,
            ));
        }
        // Locked-ratio items already scaled height alongside width; only write height if still needed.
        if (free_ratio || (w - cur_w).abs() <= 1e-4) && (h - cur_h).abs() > 1e-4 {
            let s = core.ui_state(false, false);
            effects.extend(core.dispatch(
                Event::Ui(ui::Panel::Properties, "properties:height".into(), ui::Value::Text(format!("{h:.3}"))),
                &s,
            ));
        }
    }
    let end_state = core.ui_state(false, false);
    effects.extend(core.dispatch(Event::TextEnd, &end_state));
    if prior_selection.is_empty() {
        let clear_state = core.ui_state(false, false);
        effects.extend(core.dispatch(Event::Run(Action::ClearSelection), &clear_state));
    } else {
        effects.extend(core.restore_selection(prior_selection));
    }
    effects
}

// ---------------------------------------------------------------------------
// Live GPUI borderless popup child windows
// ---------------------------------------------------------------------------

/// Focus and parent-visibility policy for a per-image overlay session (`#101`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OverlayFocusPolicy {
    /// Request OS + GPUI keyboard focus on the first child popup (`index == 0`) so
    /// `Ctrl+Y`/`Cmd+Y`/`Escape` immediately exit overlay without needing a click first.
    pub focus_first_child: bool,
    /// Hide the parent `Studio` window (`orderOut:` / `SW_HIDE` / `unmap_window`) while child
    /// popups are active. Never hide the parent when click-through is enabled without a global
    /// hotkey, so the parent remains a reachable key target and never traps the user.
    pub hide_parent: bool,
}

/// Decide whether a per-image overlay session should focus child 0 and hide the parent window.
pub(crate) const fn overlay_focus_policy(
    click_through: bool,
    has_global_hotkey: bool,
) -> OverlayFocusPolicy {
    if click_through && !has_global_hotkey {
        OverlayFocusPolicy { focus_first_child: false, hide_parent: false }
    } else {
        OverlayFocusPolicy { focus_first_child: true, hide_parent: true }
    }
}

struct OverlaySession {
    items: Rc<RefCell<Vec<OverlayItemState>>>,
    handles: Vec<WindowHandle<OverlayChildView>>,
}

thread_local! {
    static SESSIONS: RefCell<HashMap<TabId, OverlaySession>> = RefCell::new(HashMap::new());
    static SYNCED_HANDLES: RefCell<Vec<WindowHandle<OverlayChildView>>> = const { RefCell::new(Vec::new()) };
}

fn image_format_from_bytes(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(ImageFormat::Webp)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        None
    }
}

fn load_item_image(library_root: &Path, board_id: Option<&str>, asset: Option<&str>) -> Option<Arc<gpui_kit::Image>> {
    let hash = asset?;
    if !ref_core::library::valid_blob_hash(hash) {
        return None;
    }
    let bytes = board_id
        .and_then(|id| ref_core::library::blob_path(Some(id), hash))
        .and_then(|rel| std::fs::read(library_root.join(rel)).ok())
        .or_else(|| {
            ref_core::library::legacy_blob_path(hash)
                .and_then(|rel| std::fs::read(library_root.join(rel)).ok())
        })?;
    let format = image_format_from_bytes(&bytes)?;
    Some(Arc::new(gpui_kit::Image::from_bytes(format, bytes)))
}

struct OverlayChildView {
    owner: Option<TabId>,
    index: usize,
    camera: Camera,
    items: Rc<RefCell<Vec<OverlayItemState>>>,
    image: Option<Arc<gpui_kit::Image>>,
    drag_last_screen: Option<[f64; 2]>,
    focus: FocusHandle,
}

impl Render for OverlayChildView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: AnyElement = match &self.image {
            Some(image) => img(image.clone())
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            None => div()
                .size_full()
                .bg(rgba(0x161920cc))
                .border_1()
                .border_color(rgba(0xffffff33))
                .into_any_element(),
        };
        div()
            .id(("overlay-child", self.index))
            .track_focus(&self.focus)
            .size_full()
            .bg(transparent_black())
            .cursor_grab()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                let mods = event.keystroke.modifiers;
                match classify_child_key(
                    event.keystroke.key.as_str(),
                    mods.platform,
                    mods.control,
                    mods.alt,
                    mods.shift,
                    event.is_held,
                ) {
                    OverlayChildKeyAction::Ignore => {}
                    OverlayChildKeyAction::ConsumeOnly => {
                        cx.stop_propagation();
                    }
                    OverlayChildKeyAction::ExitOverlay => {
                        cx.stop_propagation();
                        if let Some(owner) = this.owner {
                            cx.defer(move |cx| {
                                if let Some(win) = cx.global::<window_host::DesktopWorkspace>().tabs.active_owner(owner) {
                                    window_host::deliver_to_active_tab(win, overlay_exit_event(), cx);
                                }
                            });
                        }
                    }
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, window, cx| {
                this.focus.focus(window, cx);
                let screen_pt = platform::content_screen_origin(window).map(|origin| {
                    [
                        origin[0] + f64::from(f32::from(e.position.x)),
                        origin[1] + f64::from(f32::from(e.position.y)),
                    ]
                });
                this.drag_last_screen = screen_pt;
            }))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                if e.pressed_button != Some(MouseButton::Left) {
                    this.drag_last_screen = None;
                    return;
                }
                let Some(prev) = this.drag_last_screen else { return };
                let Some(origin) = platform::content_screen_origin(window) else { return };
                let now = [
                    origin[0] + f64::from(f32::from(e.position.x)),
                    origin[1] + f64::from(f32::from(e.position.y)),
                ];
                let delta = [now[0] - prev[0], now[1] - prev[1]];
                if delta[0].abs() < 0.01 && delta[1].abs() < 0.01 {
                    return;
                }
                this.drag_last_screen = Some(now);
                let next_frame = {
                    let mut items = this.items.borrow_mut();
                    let Some(item) = items.get_mut(this.index) else { return };
                    apply_drag_delta(item, delta, this.camera);
                    [
                        item.current_screen[0] as f32,
                        item.current_screen[1] as f32,
                        item.current_screen[2] as f32,
                        item.current_screen[3] as f32,
                    ]
                };
                platform::set_window_frame(window, next_frame, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, _| {
                this.drag_last_screen = None;
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
                let dy = match e.delta {
                    ScrollDelta::Pixels(delta) => f64::from(f32::from(delta.y)),
                    ScrollDelta::Lines(delta) => f64::from(delta.y) * 24.0,
                };
                if dy == 0.0 {
                    return;
                }
                let next_frame = {
                    let mut items = this.items.borrow_mut();
                    let Some(item) = items.get_mut(this.index) else { return };
                    apply_wheel_scale(item, dy, this.camera);
                    [
                        item.current_screen[0] as f32,
                        item.current_screen[1] as f32,
                        item.current_screen[2] as f32,
                        item.current_screen[3] as f32,
                    ]
                };
                platform::set_window_frame(window, next_frame, cx);
            }))
            .child(content)
    }
}

fn spawn_child_window(
    owner: Option<TabId>,
    index: usize,
    camera: Camera,
    items: Rc<RefCell<Vec<OverlayItemState>>>,
    spec: &OverlayItemSpec,
    image: Option<Arc<gpui_kit::Image>>,
    level: WindowLevel,
    click_through: bool,
    focus_initial: bool,
    cx: &mut App,
) -> Option<WindowHandle<OverlayChildView>> {
    let [x, y, w, h] = spec.screen_rect;
    let bounds = Bounds::new(
        point(px(x as f32), px(y as f32)),
        size(px(w as f32), px(h as f32)),
    );
    let options = WindowOptions {
        kind: WindowKind::PopUp,
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_background: WindowBackgroundAppearance::Transparent,
        titlebar: None,
        focus: focus_initial,
        show: true,
        is_movable: false,
        ..Default::default()
    };
    let opacity = spec.opacity;
    cx.open_window(options, move |window, cx| {
        platform::set_window_flags(window, level, true, click_through, opacity);
        let focus = cx.focus_handle();
        // Arm GPUI focus inside every child window (OS window activation is still controlled by
        // `WindowOptions.focus` / `focus_first_child`) so any focused child handles exit keys.
        focus.focus(window, cx);
        cx.new(|_| OverlayChildView {
            owner,
            index,
            camera,
            items,
            image,
            drag_last_screen: None,
            focus,
        })
    })
    .ok()
}

fn close_handles(handles: Vec<WindowHandle<OverlayChildView>>, cx: &mut App) {
    for handle in handles {
        let _ = handle.update(cx, |_, window, _| {
            platform::unregister_window(window);
            window.remove_window();
        });
    }
}

/// Open borderless transparent child popup windows for `specs` owned by `owner`.
pub(crate) fn open_session(
    owner: TabId,
    specs: Vec<OverlayItemSpec>,
    camera: Camera,
    library_root: &Path,
    board_id: Option<&str>,
    level: WindowLevel,
    click_through: bool,
    focus_first_child: bool,
    cx: &mut App,
) {
    close_for_tab(owner, cx);
    let capped: Vec<OverlayItemSpec> = specs.into_iter().take(MAX_OVERLAY_ITEM_WINDOWS).collect();
    if capped.is_empty() {
        return;
    }
    let states: Vec<OverlayItemState> = capped.iter().cloned().map(OverlayItemState::new).collect();
    let shared = Rc::new(RefCell::new(states));
    let mut handles = Vec::with_capacity(capped.len());
    for (index, spec) in capped.iter().enumerate() {
        let image = load_item_image(library_root, board_id, spec.asset.as_deref());
        if let Some(handle) = spawn_child_window(
            Some(owner),
            index,
            camera,
            shared.clone(),
            spec,
            image,
            level,
            click_through,
            focus_first_child && index == 0,
            cx,
        ) {
            handles.push(handle);
        }
    }
    if handles.is_empty() {
        return;
    }
    SESSIONS.with(|sessions| {
        sessions.borrow_mut().insert(owner, OverlaySession { items: shared, handles });
    });
}

/// Focus the first child popup of `owner` so `Ctrl+Y`/`Cmd+Y`/`Escape` immediately exit overlay.
pub(crate) fn focus_first_child(owner: TabId, cx: &mut App) {
    let first = SESSIONS.with(|sessions| {
        sessions.borrow().get(&owner).and_then(|s| s.handles.first().copied())
    });
    if let Some(handle) = first {
        let _ = handle.update(cx, |view, window, cx| {
            window.activate_window();
            platform::focus_window(window);
            view.focus.focus(window, cx);
        });
    }
}

/// Update opacity, level, and click-through flags on every active child window owned by `owner`.
pub(crate) fn update_session_flags(
    owner: TabId,
    level: WindowLevel,
    click_through: bool,
    opacity: f64,
    cx: &mut App,
) {
    let handles: Vec<WindowHandle<OverlayChildView>> = SESSIONS.with(|sessions| {
        sessions
            .borrow()
            .get(&owner)
            .map(|s| s.handles.clone())
            .unwrap_or_default()
    });
    for handle in handles {
        let _ = handle.update(cx, |_, window, _| {
            platform::set_window_flags(window, level, true, click_through, opacity);
        });
    }
}

/// Whether `owner` currently has an active per-image overlay child session.
pub(crate) fn has_session(owner: TabId) -> bool {
    SESSIONS.with(|sessions| sessions.borrow().contains_key(&owner))
}

/// Close all child overlay windows owned by `owner` and return any world-space edits to commit.
pub(crate) fn close_and_collect_edits(owner: TabId, cx: &mut App) -> Vec<OverlayItemCommit> {
    let session = SESSIONS.with(|sessions| sessions.borrow_mut().remove(&owner));
    let Some(session) = session else {
        return Vec::new();
    };
    let commits = collect_commits(&session.items.borrow());
    close_handles(session.handles, cx);
    commits
}

/// Close all child overlay windows owned by `owner` without committing (tab unmount/close).
pub(crate) fn close_for_tab(owner: TabId, cx: &mut App) {
    let session = SESSIONS.with(|sessions| sessions.borrow_mut().remove(&owner));
    if let Some(session) = session {
        close_handles(session.handles, cx);
    }
}

/// Close every open per-image overlay child window across all tabs (app shutdown).
pub(crate) fn close_all(cx: &mut App) {
    let all_handles: Vec<WindowHandle<OverlayChildView>> = SESSIONS.with(|sessions| {
        sessions
            .borrow_mut()
            .drain()
            .flat_map(|(_, s)| s.handles)
            .collect()
    });
    close_handles(all_handles, cx);
    let synced = SYNCED_HANDLES.with(|handles| std::mem::take(&mut *handles.borrow_mut()));
    close_handles(synced, cx);
}

/// `Effect::SyncOverlayWindows`: open, move or close child windows to match `windows` (empty = close all).
pub(crate) fn sync(windows: Vec<OverlayItemWindow>, library_root: &Path, board_id: Option<&str>, cx: &mut App) {
    let old = SYNCED_HANDLES.with(|handles| std::mem::take(&mut *handles.borrow_mut()));
    close_handles(old, cx);
    if windows.is_empty() || windows.len() > MAX_OVERLAY_ITEM_WINDOWS {
        return;
    }
    let specs: Vec<OverlayItemSpec> = windows
        .into_iter()
        .map(|w| OverlayItemSpec {
            id: w.id,
            asset: w.asset,
            initial_world: w.rect,
            screen_rect: [
                w.rect[0],
                w.rect[1],
                w.rect[2].clamp(MIN_WINDOW_PX, MAX_WINDOW_PX),
                w.rect[3].clamp(MIN_WINDOW_PX, MAX_WINDOW_PX),
            ],
            opacity: 1.0,
        })
        .collect();
    let shared = Rc::new(RefCell::new(
        specs.iter().cloned().map(OverlayItemState::new).collect(),
    ));
    let camera = Camera::default();
    let mut handles = Vec::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        let image = load_item_image(library_root, board_id, spec.asset.as_deref());
        if let Some(handle) = spawn_child_window(
            None,
            index,
            camera,
            shared.clone(),
            spec,
            image,
            WindowLevel::Top,
            false,
            false,
            cx,
        ) {
            handles.push(handle);
        }
    }
    SYNCED_HANDLES.with(|slot| *slot.borrow_mut() = handles);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_core::doc::Board;
    use ref_core::tool::Tool;

    struct NullStore;
    impl ref_core::Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    fn make_image(id: &str, x: f64, y: f64, w: f64, h: f64) -> Node {
        let mut node = ref_core::tool::place(Tool::Rectangle, [x, y], 1., 0).unwrap();
        node.id = id.into();
        node.kind = Kind::Image;
        node.x = x;
        node.y = y;
        node.width = w;
        node.height = h;
        node.asset = Some(format!("a{}", id));
        node
    }

    #[std::prelude::v1::test]
    fn overlay_plan_respects_32_item_cap_and_falls_back() {
        let cam = Camera { x: 100.0, y: 50.0, zoom: 2.0, flip_x: false };
        let origin = [40.0, 20.0];

        // 32 items -> PerItem with all 32 specs and accurate screen rects.
        let nodes_32: Vec<Node> = (0..32)
            .map(|i| make_image(&format!("img-{i}"), i as f64 * 10.0, 20.0, 100.0, 50.0))
            .collect();
        let refs_32: Vec<&Node> = nodes_32.iter().collect();
        let ids_32: Vec<String> = nodes_32.iter().map(|n| n.id.clone()).collect();
        match plan_overlay_windows(true, &refs_32, &ids_32, cam, origin, 0.85) {
            OverlayPlan::PerItem(specs) => {
                assert_eq!(specs.len(), 32);
                assert_eq!(specs[0].id, "img-0");
                // screen_x = origin.x + cam.x + x * zoom = 40 + 100 + 0 = 140
                // screen_y = origin.y + cam.y + y * zoom = 20 + 50 + 40 = 110
                assert_eq!(specs[0].screen_rect, [140.0, 110.0, 200.0, 100.0]);
                assert!((specs[0].opacity - 0.85).abs() < 1e-9);
            }
            other => panic!("expected PerItem for 32 items, got {other:?}"),
        }

        // 33 items -> SingleBoard fallback with capped_count = Some(33).
        let nodes_33: Vec<Node> = (0..33)
            .map(|i| make_image(&format!("img-{i}"), 0.0, 0.0, 100.0, 50.0))
            .collect();
        let refs_33: Vec<&Node> = nodes_33.iter().collect();
        let ids_33: Vec<String> = nodes_33.iter().map(|n| n.id.clone()).collect();
        assert_eq!(
            plan_overlay_windows(true, &refs_33, &ids_33, cam, origin, 1.0),
            OverlayPlan::SingleBoard { capped_count: Some(33) }
        );

        // Disabled setting or empty selection -> SingleBoard with no cap notice.
        assert_eq!(
            plan_overlay_windows(false, &refs_32, &ids_32, cam, origin, 1.0),
            OverlayPlan::SingleBoard { capped_count: None }
        );
        assert_eq!(
            plan_overlay_windows(true, &refs_32, &[], cam, origin, 1.0),
            OverlayPlan::SingleBoard { capped_count: None }
        );
    }

    #[std::prelude::v1::test]
    fn overlay_drag_wheel_and_single_undo_commit() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let a = make_image("a", 10.0, 20.0, 200.0, 100.0);
        let b = make_image("b", 300.0, 40.0, 100.0, 100.0);
        let c = make_image("c", 500.0, 60.0, 120.0, 80.0);
        core.dispatch(
            Event::Open(Board::from_items("OverlayTest", vec![a, b, c], 1).unwrap()),
            &Default::default(),
        );
        core.dispatch(Event::Viewport([0.0, 0.0, 1440.0, 900.0]), &Default::default());

        let cam = Camera { x: 0.0, y: 0.0, zoom: 2.0, flip_x: false };
        let specs = {
            let board = core.board().unwrap();
            let items = board.items();
            match plan_overlay_windows(
                true,
                &items,
                &["a".into(), "b".into(), "c".into()],
                cam,
                [0.0, 0.0],
                1.0,
            ) {
                OverlayPlan::PerItem(specs) => specs,
                other => panic!("expected PerItem, got {other:?}"),
            }
        };
        let mut states: Vec<OverlayItemState> = specs.into_iter().map(OverlayItemState::new).collect();

        // Drag `a` by (+40, -20) screen px at zoom 2 -> (+20, -10) world units.
        apply_drag_delta(&mut states[0], [40.0, -20.0], cam);
        assert_eq!(states[0].current_world, [30.0, 10.0, 200.0, 100.0]);

        // Scale `b` up by wheel scroll around its centre; leave `c` untouched.
        apply_wheel_scale(&mut states[1], 80.0, cam); // factor = 1.2
        assert!((states[1].current_world[2] - 120.0).abs() < 1e-6);
        assert!((states[1].current_world[3] - 120.0).abs() < 1e-6);
        assert!((states[1].current_world[0] - 290.0).abs() < 1e-6);
        assert!((states[1].current_world[1] - 30.0).abs() < 1e-6);

        let commits = collect_commits(&states);
        assert_eq!(commits.len(), 2, "untouched item c is omitted");

        // Pre-select `a` and `c`: commit_edits must preserve the prior selection and emit item effects.
        core.restore_selection(vec!["a".into(), "c".into()]);
        let effects = commit_edits(&mut core, &commits);
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Items { .. })),
            "commit_edits must return Effects so the shell persists and syncs them: {effects:?}"
        );
        assert_eq!(core.selection(), &["a".to_string(), "c".to_string()], "prior selection must be preserved");

        {
            let board = core.board().unwrap();
            let na = board.get("a").unwrap();
            let nb = board.get("b").unwrap();
            let nc = board.get("c").unwrap();
            assert!((na.x - 30.0).abs() < 1e-2 && (na.y - 10.0).abs() < 1e-2);
            assert!((nb.width - 120.0).abs() < 1e-2 && (nb.height - 120.0).abs() < 1e-2);
            assert!((nc.x - 500.0).abs() < 1e-2 && (nc.y - 60.0).abs() < 1e-2);
        }

        // One single Undo must revert BOTH `a` and `b` back to their original rects.
        let s = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &s);
        let board = core.board().unwrap();
        let na = board.get("a").unwrap();
        let nb = board.get("b").unwrap();
        assert!((na.x - 10.0).abs() < 1e-2 && (na.y - 20.0).abs() < 1e-2);
        assert!((nb.x - 300.0).abs() < 1e-2 && (nb.y - 40.0).abs() < 1e-2);
        assert!((nb.width - 100.0).abs() < 1e-2 && (nb.height - 100.0).abs() < 1e-2);
    }

    #[std::prelude::v1::test]
    fn overlay_focus_policy_never_drops_exit_key_focus_or_traps_click_through() {
        // Without click-through: hide parent and focus child 0 on every platform.
        assert_eq!(
            overlay_focus_policy(false, false),
            OverlayFocusPolicy { focus_first_child: true, hide_parent: true }
        );
        assert_eq!(
            overlay_focus_policy(false, true),
            OverlayFocusPolicy { focus_first_child: true, hide_parent: true }
        );
        // Click-through with a global escape hotkey (macOS): hide parent, still focus child 0 for Cmd+Y/Esc.
        assert_eq!(
            overlay_focus_policy(true, true),
            OverlayFocusPolicy { focus_first_child: true, hide_parent: true }
        );
        // Click-through without a global escape hotkey (Windows/Linux): keep parent visible & focused.
        assert_eq!(
            overlay_focus_policy(true, false),
            OverlayFocusPolicy { focus_first_child: false, hide_parent: false }
        );
        // Invariant: never hide the parent unless child 0 receives keyboard focus.
        for click_through in [false, true] {
            for has_global_hotkey in [false, true] {
                let p = overlay_focus_policy(click_through, has_global_hotkey);
                assert!(
                    !p.hide_parent || p.focus_first_child,
                    "hiding parent without focusing child 0 drops exit keys ({click_through}, {has_global_hotkey})"
                );
            }
        }
    }

    #[std::prelude::v1::test]
    fn overlay_per_item_single_exit_restores_mode_and_level() {
        // Key classification: Cmd+Y, Ctrl+Y, and Escape exit (and stop propagation); held repeats
        // still consume without re-dispatching; unrelated chords propagate normally.
        let key_cases = [
            ("y", true, false, false, false, false, OverlayChildKeyAction::ExitOverlay),
            ("Y", true, false, false, false, false, OverlayChildKeyAction::ExitOverlay),
            ("y", false, true, false, false, false, OverlayChildKeyAction::ExitOverlay),
            ("escape", false, false, false, false, false, OverlayChildKeyAction::ExitOverlay),
            ("y", true, false, false, false, true, OverlayChildKeyAction::ConsumeOnly),
            ("y", false, true, false, false, true, OverlayChildKeyAction::ConsumeOnly),
            ("escape", false, false, false, false, true, OverlayChildKeyAction::ConsumeOnly),
            ("y", false, false, false, false, false, OverlayChildKeyAction::Ignore),
            ("y", true, false, false, true, false, OverlayChildKeyAction::Ignore),
            ("y", true, false, true, false, false, OverlayChildKeyAction::Ignore),
            ("escape", true, false, false, false, false, OverlayChildKeyAction::Ignore),
            ("a", false, false, false, false, false, OverlayChildKeyAction::Ignore),
        ];
        for (key, platform, control, alt, shift, is_held, expected) in key_cases {
            assert_eq!(
                classify_child_key(key, platform, control, alt, shift, is_held),
                expected,
                "key={key} platform={platform} control={control} alt={alt} shift={shift} is_held={is_held}"
            );
        }

        // Pure enter/exit state machine for a selected group of 3 images (<= 32): one Cmd+Y,
        // Ctrl+Y, or Escape from a child window leaves overlay == false, removes the overlay HUD,
        // restores the prior WindowLevel, and commits edits in a single undo step.
        let cases = [
            (WindowLevel::Normal, "y", true, false),
            (WindowLevel::Normal, "y", false, true),
            (WindowLevel::Normal, "escape", false, false),
            (WindowLevel::Top, "y", true, false),
            (WindowLevel::Top, "escape", false, false),
        ];
        for (prior_level, exit_key, platform, control) in cases {
            let mut core = Core::new(Box::new(NullStore), 1);
            let mut a = make_image("a", 10.0, 20.0, 200.0, 100.0);
            let mut b = make_image("b", 240.0, 20.0, 160.0, 100.0);
            let mut c = make_image("c", 420.0, 20.0, 140.0, 100.0);
            a.group = Some("grp-1".into());
            b.group = Some("grp-1".into());
            c.group = Some("grp-1".into());
            core.dispatch(
                Event::Open(Board::from_items("OverlayExitTest", vec![a, b, c], 1).unwrap()),
                &Default::default(),
            );
            core.dispatch(Event::Viewport([0.0, 0.0, 1440.0, 900.0]), &Default::default());

            if prior_level == WindowLevel::Top {
                let s = core.ui_state(false, false);
                core.dispatch(Event::Run(Action::AlwaysOnTop), &s);
            }
            assert!(!core.modes().overlay);
            assert_eq!(core.modes().effective_level(), prior_level);

            // Enter overlay with the 3-image group selected -> PerItem(3).
            core.restore_selection(vec!["a".into(), "b".into(), "c".into()]);
            let was_overlay = core.modes().overlay;
            let selected_before = core.selection().to_vec();
            let s = core.ui_state(false, false);
            let enter_effects = core.dispatch(Event::Run(Action::OverlayMode), &s);
            assert!(core.modes().overlay);
            assert!(enter_effects.iter().any(|e| matches!(
                e,
                Effect::Window { level: WindowLevel::Top, transparent: true, .. }
            )));

            let cam = core.camera();
            let specs = {
                let items = core.board().unwrap().items();
                match overlay_transition(
                    was_overlay,
                    core.modes().overlay,
                    true,
                    true,
                    &items,
                    &selected_before,
                    cam,
                    [0.0, 0.0],
                    core.modes().opacity,
                ) {
                    OverlayTransition::Enter(OverlayPlan::PerItem(specs)) => specs,
                    other => panic!("expected Enter(PerItem), got {other:?}"),
                }
            };
            assert_eq!(specs.len(), 3, "all 3 group members open as child windows");

            // Simulate dragging child 0 during per-image overlay.
            let mut states: Vec<OverlayItemState> = specs.into_iter().map(OverlayItemState::new).collect();
            apply_drag_delta(&mut states[0], [20.0, 10.0], cam);
            let commits = collect_commits(&states);
            assert_eq!(commits.len(), 1);

            // Single exit keystroke from a child window.
            assert_eq!(
                classify_child_key(exit_key, platform, control, false, false, false),
                OverlayChildKeyAction::ExitOverlay
            );
            let was_overlay = core.modes().overlay;
            let s = core.ui_state(false, false);
            let exit_effects = core.dispatch(overlay_exit_event(), &s);
            assert_eq!(
                overlay_transition(
                    was_overlay,
                    core.modes().overlay,
                    true,
                    true,
                    &[],
                    &[],
                    cam,
                    [0.0, 0.0],
                    core.modes().opacity,
                ),
                OverlayTransition::Exit
            );
            assert!(
                !core.modes().overlay,
                "single {exit_key} exit must leave overlay == false"
            );
            assert_eq!(
                core.modes().effective_level(),
                prior_level,
                "prior window level must be restored"
            );
            assert!(
                exit_effects.iter().any(|e| matches!(
                    e,
                    Effect::Window { level, transparent: false, click_through: false, .. }
                        if *level == prior_level
                )),
                "exit must emit Window effect restoring {prior_level:?}: {exit_effects:?}"
            );
            assert!(
                core.panel(ui::Panel::Overlay).is_none(),
                "overlay HUD must be gone after exit"
            );

            // Committing child edits applies them in a single undo step without re-enabling overlay.
            let _ = commit_edits(&mut core, &commits);
            assert!(!core.modes().overlay);
            assert!((core.board().unwrap().get("a").unwrap().x - (10.0 + 20.0 / cam.zoom)).abs() < 1e-2);
            let s = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::Undo), &s);
            assert!((core.board().unwrap().get("a").unwrap().x - 10.0).abs() < 1e-2);

            // Idempotency: a duplicate exit event must be a no-op and never bounce overlay back on.
            let s = core.ui_state(false, false);
            let dup_effects = core.dispatch(overlay_exit_event(), &s);
            assert!(dup_effects.is_empty(), "duplicate exit must be a no-op: {dup_effects:?}");
            assert!(!core.modes().overlay);
            assert_eq!(core.modes().effective_level(), prior_level);
            assert!(core.panel(ui::Panel::Overlay).is_none());
        }
    }
}
