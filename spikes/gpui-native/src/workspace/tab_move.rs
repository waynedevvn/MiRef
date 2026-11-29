//! A tab relocation keeps the original registry slot and holds its session through attachment.

use super::drag::{
    CancelReason, DragEffect, DropTarget, Placement, Point, PointerFrame, Rect, StripLayout,
    TabBounds, TabDrag,
};
use super::{MoveOutcome, TabError, TabId, TabMove, WindowId, Workspace};
use crate::Studio;
use crate::platform;
use crate::shell::tab_strip::{Hits, StripHit};
use crate::window_host::{
    self, DesktopWorkspace, activate, finish_move_window, open_window, refresh_host, update_host,
};
use gpui_kit::{
    AnyElement, App, DispatchPhase, Entity, Global, IntoElement, MouseButton, MouseDownEvent,
    Pixels, Styled, Window, canvas,
};
use ref_core::i18n::tr;

struct LiveMove<H> {
    origin: TabMove,
    session: Option<H>,
}

impl<H: PartialEq> LiveMove<H> {
    fn begin(tabs: &Workspace<H>, tab: TabId, session: Option<H>) -> Option<Self> {
        Some(Self {
            origin: tabs.begin_move(tab)?,
            session,
        })
    }

    fn matches_session(&self, current: Option<&H>) -> bool {
        self.session
            .as_ref()
            .is_none_or(|held| current == Some(held))
    }

    fn attach(
        &self,
        tabs: &mut Workspace<H>,
        target: WindowId,
        slot: usize,
    ) -> Result<MoveOutcome, TabError> {
        tabs.move_tab(self.origin.tab, target, slot)
    }

    fn rollback(&self, tabs: &mut Workspace<H>) -> Result<MoveOutcome, TabError> {
        tabs.rollback(&self.origin)
    }

    fn needs_new_window(&self, tabs: &Workspace<H>) -> bool {
        tabs.window(self.origin.origin.window)
            .is_some_and(|window| window.len() > 1)
    }
}

type SessionMove = LiveMove<Entity<Studio>>;
type Insertion = (WindowId, usize);
type ClientHit = (WindowId, Point);

#[derive(Default)]
struct Coordinator {
    next_id: u64,
    held: Option<Held>,
    preview: Option<Insertion>,
    native_window: Option<WindowId>,
    #[cfg(target_os = "macos")]
    _move_observer: Option<platform::tab_pointer::WindowMoveObserverGuard>,
    #[cfg(target_os = "windows")]
    last_native_rect: Option<[i32; 4]>,
}

impl Global for Coordinator {}

struct Held {
    id: u64,
    movement: SessionMove,
    drag: TabDrag,
    floating: Option<WindowId>,
    #[cfg(not(target_os = "linux"))]
    grab: Point,
    #[cfg(not(target_os = "linux"))]
    tab_offset: f32,
    #[cfg(target_os = "macos")]
    start_origin: Point,
    #[cfg(target_os = "windows")]
    start_origin: [i32; 4],
    #[cfg(target_os = "macos")]
    capture: Option<platform::tab_pointer::DragTrackingGuard>,
}

struct Sample {
    screen: Point,
    target: Option<ClientHit>,
    docked: Option<Point>,
    #[cfg(target_os = "windows")]
    physical: [i32; 2],
    #[cfg(target_os = "windows")]
    dpi: u32,
}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(Coordinator::default());
    #[cfg(target_os = "macos")]
    {
        let (tx, rx) = async_channel::unbounded();
        cx.global_mut::<Coordinator>()._move_observer = Some(
            platform::tab_pointer::set_window_move_handler(move |event| {
                let _ = tx.try_send(event);
            }),
        );
        cx.spawn(async move |cx| {
            while let Ok(event) = rx.recv().await {
                cx.update(|cx| mac_window_move(event, cx));
            }
        })
        .detach();
    }
    #[cfg(target_os = "windows")]
    {
        let rx = platform::tab_pointer_events();
        cx.spawn(async move |cx| {
            while let Ok(event) = rx.recv().await {
                cx.update(|cx| win_event(event, cx));
            }
        })
        .detach();
    }
}

#[cfg(test)]
pub(crate) fn init_for_test(cx: &mut App) {
    cx.set_global(Coordinator::default());
}

pub(crate) fn pointer_listener(id: WindowId) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == MouseButton::Left
                    && event.click_count == 1
                    && press(id, event.position, window, cx)
                {
                    cx.stop_propagation();
                }
            });
            #[cfg(target_os = "linux")]
            {
                window.on_mouse_event(move |event: &gpui_kit::MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        if event.pressed_button == Some(MouseButton::Left) {
                            local_pointer(id, event.position, false, cx);
                        } else {
                            local_capture_lost(id, cx);
                        }
                    }
                });
                window.on_mouse_event(move |event: &gpui_kit::MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        local_pointer(id, event.position, true, cx);
                    }
                });
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

fn press(
    window_id: WindowId,
    local: gpui_kit::Point<Pixels>,
    window: &Window,
    cx: &mut App,
) -> bool {
    let local = Point::new(local.x.into(), local.y.into());
    let ws = cx.global::<DesktopWorkspace>();
    if current_held(cx).is_some()
        || ws.broker.is_restarting()
        || !ws.can_dock(window_id, cx)
    {
        return false;
    }
    let Some(hits) = ws.tab_strip_hits(window_id) else {
        return false;
    };
    let StripHit::Tab(tab) = hits.hit([local.x, local.y]) else {
        return false;
    };
    let Some(movement) = LiveMove::begin(&ws.tabs, tab, ws.view(tab)) else {
        return false;
    };
    let origin = strip_layout(hits);
    #[cfg(not(target_os = "linux"))]
    let tab_offset = hits
        .tabs
        .iter()
        .find(|(id, _)| *id == tab)
        .map_or(0., |(_, rect)| rect[0] - hits.viewport[0]);

    #[cfg(target_os = "macos")]
    let (screen, grab, start_origin) = {
        let Some(frame) = platform::tab_pointer::window_frame(window_id) else {
            return false;
        };
        let start = Point::new(frame.x, frame.y);
        (mac_press_screen(start, local), local, start)
    };
    #[cfg(target_os = "windows")]
    let Some((screen, grab, start_origin)) = platform::win_tab_pointer::press(window, local) else {
        return false;
    };
    #[cfg(target_os = "linux")]
    let screen = local;

    #[cfg(not(target_os = "macos"))]
    if !platform::begin_tab_pointer(window) {
        return false;
    }
    #[cfg(target_os = "macos")]
    let _ = window;

    let state = cx.global_mut::<Coordinator>();
    state.next_id += 1;
    let id = state.next_id;
    let drag = TabDrag::press(tab, &origin, movement.origin.origin.index, screen);
    #[cfg(target_os = "macos")]
    let capture = {
        let (tx, rx) = async_channel::unbounded();
        let guard = platform::tab_pointer::begin_drag_tracking(window_id, None, move |event| {
            let tick_button_down = matches!(event, platform::tab_pointer::PointerEvent::Tick(_))
                && objc2_app_kit::NSEvent::pressedMouseButtons() & 1 != 0;
            let _ = tx.try_send((event, tick_button_down));
        });
        cx.spawn(async move |cx| {
            while let Ok((event, tick_button_down)) = rx.recv().await {
                cx.update(|cx| mac_held_event(id, event, tick_button_down, cx));
            }
        })
        .detach();
        Some(guard)
    };
    cx.global_mut::<Coordinator>().held = Some(Held {
        id,
        movement,
        drag,
        floating: None,
        #[cfg(not(target_os = "linux"))]
        grab,
        #[cfg(not(target_os = "linux"))]
        tab_offset,
        #[cfg(not(target_os = "linux"))]
        start_origin,
        #[cfg(target_os = "macos")]
        capture,
    });
    true
}

#[cfg(target_os = "macos")]
fn mac_press_screen(frame_origin: Point, local: Point) -> Point {
    // GPUI reports a top-left point in MiRef's full-size AppKit content view.
    Point::new(frame_origin.x + local.x, frame_origin.y + local.y)
}

fn strip_layout(hits: &Hits) -> StripLayout {
    // The lead and trailing insets belong to native traffic lights and captions. Include the
    // blank gap so dropping beyond the last tab can still insert at the end.
    let left = hits.viewport[0];
    let viewport_right = hits.viewport[0] + hits.viewport[2];
    let right = hits.gap[0] + hits.gap[2];
    let strip = Rect::new(left, hits.strip[1], (right - left).max(0.), hits.strip[3]);
    let tabs = hits
        .tabs
        .iter()
        .map(|&(tab, [x, y, w, h])| {
            // Clip scrolled-off-right tabs to the viewport edge so dropping on `+` or the blank
            // gap past an overflowing tab row always appends at the end.
            let tab_left = x.min(viewport_right);
            let tab_right = (x + w).min(viewport_right);
            TabBounds::new(tab, Rect::new(tab_left, y, (tab_right - tab_left).max(0.), h))
        })
        .collect();
    StripLayout::new(hits.window, strip, tabs)
}

fn layout_at(target: ClientHit, cx: &App) -> Option<(StripLayout, Point)> {
    let ws = cx.global::<DesktopWorkspace>();
    if !ws.can_dock(target.0, cx) {
        return None;
    }
    Some((strip_layout(ws.tab_strip_hits(target.0)?), target.1))
}

#[cfg(not(target_os = "linux"))]
fn exact_slot(layout: &StripLayout, at: Point) -> Option<Insertion> {
    layout
        .strip
        .contains(at)
        .then(|| (layout.window, layout.insertion_slot(at.x)))
}

fn held_insertion(drag: &TabDrag) -> Option<Insertion> {
    match drag.placement() {
        Placement::Strip { window, slot } if drag.armed() => Some((window, slot)),
        _ => None,
    }
}

fn set_preview(next: Option<Insertion>, cx: &mut App) {
    let previous = std::mem::replace(&mut cx.global_mut::<Coordinator>().preview, next);
    if previous == next {
        return;
    }
    if let Some((window, _)) = previous
        && next.is_none_or(|(next_window, _)| next_window != window)
    {
        let _ = update_host(window, cx, |host, _, cx| {
            host.strip.insertion = None;
            cx.notify();
        });
    }
    if let Some((window, slot)) = next {
        let _ = update_host(window, cx, |host, _, cx| {
            host.strip.insertion = Some(slot);
            cx.notify();
        });
    }
}

fn current_held(cx: &App) -> Option<&Held> {
    cx.global::<Coordinator>().held.as_ref()
}

fn pointer(id: u64, sample: Sample, released: bool, cx: &mut App) {
    if current_held(cx).is_none_or(|held| held.id != id) {
        return;
    }
    let mut held = cx.global_mut::<Coordinator>().held.take().unwrap();
    if !session_is_current(&held.movement, cx) {
        stop_capture(&mut held);
        set_preview(None, cx);
        return;
    }
    let layout = sample.target.and_then(|target| layout_at(target, cx));
    let target = layout.as_ref().map(|(layout, at)| (layout, *at));
    let docked = match held.drag.placement() {
        Placement::Strip { window, .. } if cx.global::<DesktopWorkspace>().can_dock(window, cx) => {
            sample.docked
        }
        _ => None,
    };
    let frame = PointerFrame::new(sample.screen, target, docked);
    let effects = if released {
        held.drag.release(&frame)
    } else {
        held.drag.moved(&frame)
    };
    let origin = held.movement.origin.origin.window;
    let tab = held.movement.origin.tab;
    for effect in effects {
        match effect {
            DragEffect::TearOff { .. } => {
                if !tear_off(&mut held, cx) {
                    cancel(held, CancelReason::InvalidTarget, cx);
                    return;
                }
            }
            DragEffect::Drop { target: drop } => {
                stop_capture(&mut held);
                set_preview(None, cx);
                let destination = match drop {
                    DropTarget::Strip { window, slot } => {
                        if relocate(&held.movement, window, slot, false, cx).is_none() {
                            rollback_held(&held, cx);
                            return;
                        }
                        window
                    }
                    DropTarget::Floating { .. } => {
                        let Some(floating) = held.floating else {
                            return;
                        };
                        follow(floating, &held, &sample, cx);
                        floating
                    }
                };
                if let Some(floating) = held
                    .floating
                    .filter(|&id| id != origin && id != destination)
                {
                    finish_move_window(floating, cx);
                }
                if destination != origin {
                    finish_move_window(origin, cx);
                }
                finish_move_window(destination, cx);
                focus_window(destination, cx);
                return;
            }
            DragEffect::Cancel { reason } => return cancel(held, reason, cx),
            _ => {}
        }
    }
    if released {
        stop_capture(&mut held);
        set_preview(None, cx);
        if target.is_some_and(|(layout, at)| layout.window == origin && layout.strip.contains(at)) {
            activate(origin, tab, cx);
        }
        return;
    }
    if let Some(window) = held.floating {
        follow(window, &held, &sample, cx);
    }
    set_preview(held_insertion(&held.drag), cx);
    cx.global_mut::<Coordinator>().held = Some(held);
}

fn session_is_current(movement: &SessionMove, cx: &App) -> bool {
    let ws = cx.global::<DesktopWorkspace>();
    ws.tabs.locate(movement.origin.tab).is_some()
        && movement.matches_session(ws.view(movement.origin.tab).as_ref())
}

/// Swap registry ownership on the foreground thread. Provisional moves leave the source host
/// alive. The outgoing view is detached first so its bounds and edit finalization use its owner.
fn relocate(
    movement: &SessionMove,
    target: WindowId,
    slot: usize,
    rollback: bool,
    cx: &mut App,
) -> Option<MoveOutcome> {
    if !session_is_current(movement, cx) {
        return None;
    }
    let tab = movement.origin.tab;
    let from = cx.global::<DesktopWorkspace>().tabs.locate(tab)?.window;
    update_host(target, cx, |_, _, _| ())?;
    if from != target {
        update_host(from, cx, |host, window, cx| {
            host.detach_tab(tab, window, cx)
        })?;
    }

    // A snapshot of the immediate source also lets us undo a failed presentation attach.
    let tabs = &mut cx.global_mut::<DesktopWorkspace>().tabs;
    let previous = tabs.begin_move(tab)?;
    let previous_target_active = tabs.window(target)?.active();
    let outcome = if rollback {
        movement.rollback(tabs)
    } else {
        movement.attach(tabs, target, slot)
    };
    let Ok(outcome) = outcome else {
        refresh_host(from, cx);
        return None;
    };
    if !refresh_host(target, cx) {
        let tabs = &mut cx.global_mut::<DesktopWorkspace>().tabs;
        let _ = tabs.rollback(&previous);
        if let Some(active) = previous_target_active {
            let _ = tabs.set_active(target, active);
        }
        refresh_host(from, cx);
        return None;
    }
    if from != target {
        refresh_host(from, cx);
    }
    Some(outcome)
}

fn new_window(movement: &SessionMove, grab: Option<Point>, cx: &mut App) -> Option<WindowId> {
    let origin = movement.origin.origin.window;
    let (bounds, display) = update_host(origin, cx, |_, window, cx| match grab {
        Some(grab) => window_host::cursor_bounds_with_grab(window, [grab.x, grab.y], cx),
        None => window_host::cursor_bounds(window, cx),
    })?;
    let opened = open_window(None, bounds, display, false, false, cx).inspect_err(|_| {
        if let Some(view) = DesktopWorkspace::active_view(origin, cx) {
            view.update(cx, |studio, cx| {
                studio.set_error(tr("Could not open window").into_owned(), cx)
            });
        }
    });
    attach_opened_window(
        opened.ok(),
        cx,
        |window, cx| relocate(movement, window, 0, false, cx).is_some(),
        finish_move_window,
    )
}

fn attach_opened_window<C>(
    opened: Option<WindowId>,
    cx: &mut C,
    attach: impl FnOnce(WindowId, &mut C) -> bool,
    discard: impl FnOnce(WindowId, &mut C),
) -> Option<WindowId> {
    let window = opened?;
    if !attach(window, cx) {
        discard(window, cx);
        return None;
    }
    Some(window)
}

fn tear_off(held: &mut Held, cx: &mut App) -> bool {
    #[cfg(target_os = "linux")]
    {
        let _ = (held, cx);
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        if cx.global::<DesktopWorkspace>().broker.is_restarting() {
            return false;
        }
        let origin = held.movement.origin.origin.window;
        held.floating = if held
            .movement
            .needs_new_window(&cx.global::<DesktopWorkspace>().tabs)
        {
            // In a new window this tab moves to the front of the strip. Keep the pointer at
            // the same position within the tab even if it was grabbed far along a scrolled row.
            held.grab.x -= held.tab_offset;
            new_window(&held.movement, Some(held.grab), cx)
        } else {
            Some(origin)
        };
        let Some(floating) = held.floating else {
            return false;
        };
        #[cfg(target_os = "macos")]
        platform::tab_pointer::bridge_drag_to_window(Some(floating));
        #[cfg(target_os = "windows")]
        let _ = update_host(floating, cx, |_, window, _| {
            platform::set_tab_pointer_exclude(Some(window))
        });
        true
    }
}

fn follow(window: WindowId, held: &Held, sample: &Sample, cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let _ = cx;
        use platform::tab_pointer as native;
        let displays = native::connected_display_metrics_from_appkit();
        let origin = native::floating_origin_for_pointer(sample.screen, held.grab, &displays);
        native::move_window_to_top_left(window, origin);
    }
    #[cfg(target_os = "windows")]
    let _ = update_host(window, cx, |_, window, _| {
        platform::win_tab_pointer::move_window(window, sample.physical, sample.dpi, held.grab);
    });
    #[cfg(target_os = "linux")]
    let _ = (window, held, sample, cx);
}

fn stop_capture(held: &mut Held) {
    #[cfg(target_os = "macos")]
    drop(held.capture.take());
    #[cfg(not(target_os = "macos"))]
    {
        let _ = held;
        #[cfg(target_os = "windows")]
        platform::set_tab_pointer_exclude(None);
        platform::end_tab_pointer();
    }
}

fn rollback_held(held: &Held, cx: &mut App) {
    let origin = held.movement.origin.origin.window;
    let Some(floating) = held.floating else {
        return;
    };
    if floating == origin {
        #[cfg(target_os = "macos")]
        platform::tab_pointer::move_window_to_top_left(origin, held.start_origin);
        #[cfg(target_os = "windows")]
        let _ = update_host(origin, cx, |_, window, _| {
            platform::win_tab_pointer::restore_origin(window, held.start_origin);
        });
    } else if relocate(&held.movement, origin, 0, true, cx).is_some() {
        finish_move_window(floating, cx);
        focus_window(origin, cx);
    }
}

fn cancel(mut held: Held, reason: CancelReason, cx: &mut App) {
    held.drag.cancel(reason);
    stop_capture(&mut held);
    set_preview(None, cx);
    rollback_held(&held, cx);
}

fn cancel_id(id: u64, reason: CancelReason, cx: &mut App) {
    let state = cx.global_mut::<Coordinator>();
    if state.held.as_ref().is_some_and(|held| held.id == id) {
        let held = state.held.take().unwrap();
        cancel(held, reason, cx);
    }
}

pub(crate) fn cancel_from_key(cx: &mut App) -> bool {
    if let Some(held) = current_held(cx) {
        let id = held.id;
        cx.defer(move |cx| cancel_id(id, CancelReason::Escape, cx));
        return true;
    }
    false
}

pub(crate) fn cancel_for_quit(cx: &mut App) {
    let held = cx.global_mut::<Coordinator>().held.take();
    if let Some(held) = held {
        cancel(held, CancelReason::CaptureLost, cx);
    }
}

pub(crate) fn cancel_before_close(window: WindowId, cx: &mut App) -> bool {
    let Some(held) = current_held(cx) else {
        return false;
    };
    let origin = held.movement.origin.origin.window;
    if held.floating != Some(window)
        || origin == window
        || !cx.global::<DesktopWorkspace>().has_host(origin)
    {
        return false;
    }
    let id = held.id;
    cx.defer(move |cx| cancel_id(id, CancelReason::WindowDestroyed, cx));
    true
}

pub(crate) fn tab_closed(tab: TabId, cx: &mut App) {
    if let Some(held) = current_held(cx).filter(|held| held.movement.origin.tab == tab) {
        let id = held.id;
        cx.defer(move |cx| cancel_id(id, CancelReason::SourceClosed, cx));
    }
}

pub(crate) fn window_closed(window: WindowId, cx: &mut App) {
    let state = cx.global_mut::<Coordinator>();
    let was_target = state.preview.is_some_and(|(id, _)| id == window);
    if was_target {
        state.preview = None;
    }
    if state.native_window == Some(window) {
        state.native_window = None;
        cx.defer(|cx| set_preview(None, cx));
    }
    if let Some(held) = current_held(cx).filter(|held| {
        was_target || held.movement.origin.origin.window == window || held.floating == Some(window)
    }) {
        let id = held.id;
        cx.defer(move |cx| cancel_id(id, CancelReason::WindowDestroyed, cx));
    }
}

pub(crate) fn can_start_tab_move(cx: &App) -> bool {
    current_held(cx).is_none() && !cx.global::<DesktopWorkspace>().broker.is_restarting()
}

pub(crate) fn move_to_new_window(tab: TabId, cx: &mut App) {
    if !can_start_tab_move(cx) {
        return;
    }
    let ws = cx.global::<DesktopWorkspace>();
    let Some(movement) = LiveMove::begin(&ws.tabs, tab, ws.view(tab)) else {
        return;
    };
    if !movement.needs_new_window(&ws.tabs) {
        focus_window(movement.origin.origin.window, cx);
        return;
    }
    if let Some(window) = new_window(&movement, None, cx) {
        finish_move_window(movement.origin.origin.window, cx);
        activate(window, tab, cx);
        focus_window(window, cx);
    }
}

pub(crate) fn move_to_existing_window(tab: TabId, target: WindowId, slot: usize, cx: &mut App) {
    if !can_start_tab_move(cx) {
        return;
    }
    let ws = cx.global::<DesktopWorkspace>();
    let Some(movement) = LiveMove::begin(&ws.tabs, tab, ws.view(tab)) else {
        return;
    };
    if let Some(outcome) = relocate(&movement, target, slot, false, cx) {
        if outcome.from.window != target {
            finish_move_window(outcome.from.window, cx);
        }
        activate(target, tab, cx);
        focus_window(target, cx);
    }
}

fn focus_window(id: WindowId, cx: &mut App) {
    cx.global_mut::<DesktopWorkspace>().tabs.focus(id);
    let _ = update_host(id, cx, |_, window, _| window.activate_window());
}

#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeMoveDecision {
    Ignore,
    Preview(Option<Insertion>),
    Dock {
        tab: TabId,
        target: WindowId,
        slot: usize,
    },
    Clear,
}

#[cfg(not(target_os = "linux"))]
fn step_native_move<H>(
    native_window: &mut Option<WindowId>,
    tabs: &Workspace<H>,
    window: WindowId,
    target: Option<ClientHit>,
    ended: bool,
    layout_for: impl FnOnce(ClientHit) -> Option<(StripLayout, Point)>,
) -> NativeMoveDecision {
    let tab = tabs
        .window(window)
        .filter(|w| w.len() == 1)
        .and_then(|w| w.active());
    let dock = tab
        .and_then(|_| target.filter(|(id, _)| *id != window))
        .and_then(layout_for)
        .and_then(|(layout, at)| exact_slot(&layout, at));
    if ended {
        if *native_window != Some(window) {
            return NativeMoveDecision::Ignore;
        }
        *native_window = None;
        match (tab, dock) {
            (Some(tab), Some((target, slot))) => NativeMoveDecision::Dock { tab, target, slot },
            _ => NativeMoveDecision::Clear,
        }
    } else {
        *native_window = tab.map(|_| window);
        NativeMoveDecision::Preview(dock)
    }
}

#[cfg(not(target_os = "linux"))]
fn native_move(window: WindowId, target: Option<ClientHit>, ended: bool, cx: &mut App) {
    if current_held(cx).is_some() {
        return;
    }
    let mut tracked = cx.global::<Coordinator>().native_window;
    let decision = {
        let ws = cx.global::<DesktopWorkspace>();
        step_native_move(&mut tracked, &ws.tabs, window, target, ended, |hit| {
            layout_at(hit, cx)
        })
    };
    cx.global_mut::<Coordinator>().native_window = tracked;
    match decision {
        NativeMoveDecision::Ignore => {}
        NativeMoveDecision::Preview(dock) => set_preview(dock, cx),
        NativeMoveDecision::Clear => set_preview(None, cx),
        NativeMoveDecision::Dock { tab, target, slot } => {
            set_preview(None, cx);
            move_to_existing_window(tab, target, slot, cx);
        }
    }
}

#[cfg(target_os = "macos")]
fn mac_pointer_update(
    event: platform::tab_pointer::PointerEvent,
    armed: bool,
    tick_button_down: bool,
) -> Result<Option<(platform::tab_pointer::PointerSample, bool)>, CancelReason> {
    use platform::tab_pointer::PointerEvent;
    match event {
        PointerEvent::Cancelled { reason } => Err(reason),
        // A polling sample can update an armed drag, but only a real mouse event can arm one.
        PointerEvent::Tick(_) if !tick_button_down => Err(CancelReason::CaptureLost),
        PointerEvent::Tick(_) if !armed => Ok(None),
        PointerEvent::Dragged(sample) | PointerEvent::Tick(sample) => Ok(Some((sample, false))),
        PointerEvent::Released(sample) => Ok(Some((sample, true))),
    }
}

#[cfg(target_os = "macos")]
fn mac_held_event(
    id: u64,
    event: platform::tab_pointer::PointerEvent,
    tick_button_down: bool,
    cx: &mut App,
) {
    use platform::tab_pointer as native;
    let Some(held) = current_held(cx).filter(|held| held.id == id) else {
        return;
    };
    let (sample, released) = match mac_pointer_update(event, held.drag.armed(), tick_button_down) {
        Ok(Some(update)) => update,
        Ok(None) => return,
        Err(reason) => return cancel_id(id, reason, cx),
    };
    let docked = match held.drag.placement() {
        Placement::Strip { window, .. } => {
            native::screen_point_to_window_client(window, sample.screen)
        }
        Placement::Floating { .. } => None,
    };
    let target = sample
        .target
        .filter(|hit| Some(hit.window_id) != held.floating)
        .map(|hit| (hit.window_id, hit.client));
    pointer(
        id,
        Sample {
            screen: sample.screen,
            target,
            docked,
        },
        released,
        cx,
    );
}

#[cfg(target_os = "macos")]
fn mac_window_move(event: platform::tab_pointer::WindowMoveEvent, cx: &mut App) {
    use platform::tab_pointer::WindowMoveEvent;
    match event {
        WindowMoveEvent::Moved { window, sample, .. }
        | WindowMoveEvent::Ended { window, sample, .. } => {
            let target = sample.target.map(|hit| (hit.window_id, hit.client));
            native_move(
                window,
                target,
                matches!(event, WindowMoveEvent::Ended { .. }),
                cx,
            );
        }
        WindowMoveEvent::Cancelled { window, .. } => native_move(window, None, true, cx),
    }
}

#[cfg(target_os = "windows")]
fn win_event(event: platform::tab_pointer::TabPointerEvent, cx: &mut App) {
    use platform::tab_pointer::{PointerCancel, TabPointerEvent, WindowMovePhase};
    let ws = cx.global::<DesktopWorkspace>();
    let released = matches!(event, TabPointerEvent::Released(_));
    let sample = match event {
        TabPointerEvent::Cancelled(reason) => {
            if let Some(held) = current_held(cx) {
                let reason = match reason {
                    PointerCancel::Escape => CancelReason::Escape,
                    PointerCancel::CaptureLost => CancelReason::CaptureLost,
                    PointerCancel::WindowDestroyed => CancelReason::WindowDestroyed,
                };
                cancel_id(held.id, reason, cx);
            }
            return;
        }
        TabPointerEvent::WindowMove(sample) => {
            let Some(window) = ws.window_for_hwnd(sample.hwnd) else {
                return;
            };
            let ended = sample.phase == WindowMovePhase::Ended;
            // Escape and Snap can replace the last proposed rectangle in the native loop.
            let settled = !ended
                || cx
                    .global::<Coordinator>()
                    .last_native_rect
                    .is_some_and(|last| {
                        last.iter()
                            .zip(sample.rect)
                            .all(|(&a, b)| a.abs_diff(b) <= 4)
                    });
            let target = settled
                .then(|| platform::win_tab_pointer::window_below(sample.pointer, sample.hwnd))
                .flatten()
                .and_then(|probe| {
                    Some((
                        ws.window_for_hwnd(probe.hwnd)?,
                        Point::new(probe.client[0], probe.client[1]),
                    ))
                });
            cx.global_mut::<Coordinator>().last_native_rect = (!ended).then_some(sample.rect);
            native_move(window, target, ended, cx);
            return;
        }
        TabPointerEvent::Sample(sample) | TabPointerEvent::Released(sample) => sample,
    };
    let Some(held) = current_held(cx) else {
        return;
    };
    let id = held.id;
    let mut target = None;
    let mut docked = None;
    let docked_window = match held.drag.placement() {
        Placement::Strip { window, .. } => Some(window),
        Placement::Floating { .. } => None,
    };
    for probe in sample.windows {
        if let Some(window) = ws.window_for_hwnd(probe.hwnd) {
            let at = Point::new(probe.client[0], probe.client[1]);
            if probe.contains_pointer && Some(window) != held.floating {
                target = Some((window, at));
            }
            if Some(window) == docked_window {
                docked = Some(at);
            }
        }
    }
    pointer(
        id,
        Sample {
            screen: Point::new(sample.screen[0], sample.screen[1]),
            target,
            docked,
            physical: sample.physical,
            dpi: sample.pointer_dpi,
        },
        released,
        cx,
    );
}

#[cfg(target_os = "linux")]
fn local_pointer(window: WindowId, at: gpui_kit::Point<Pixels>, released: bool, cx: &mut App) {
    let Some(held) = current_held(cx).filter(|held| held.movement.origin.origin.window == window)
    else {
        return;
    };
    let id = held.id;
    let screen = Point::new(at.x.into(), at.y.into());
    cx.defer(move |cx| {
        pointer(
            id,
            Sample {
                screen,
                target: Some((window, screen)),
                docked: Some(screen),
            },
            released,
            cx,
        )
    });
}

#[cfg(target_os = "linux")]
pub(crate) fn local_capture_lost(window: WindowId, cx: &mut App) {
    if let Some(held) = current_held(cx).filter(|held| held.movement.origin.origin.window == window)
    {
        let id = held.id;
        cx.defer(move |cx| cancel_id(id, CancelReason::CaptureLost, cx));
    }
}

#[cfg(test)]
mod tests;
