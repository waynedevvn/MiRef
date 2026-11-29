//! macOS app-local pointer and native window-move coordinator for board tab dragging, tear-off,
//! and cross-window item drags.
//!
//! Design invariants:
//! - **Zero global input-monitoring permissions**: uses only AppKit app-local event monitors
//!   (`NSEvent::addLocalMonitorForEventsMatchingMask_handler`), `NSEvent::mouseLocation()`,
//!   `NSEvent::pressedMouseButtons()`, `NSNotificationCenter`, and `NSWindow::windowNumberAtPoint`.
//! - **Continuous tear-off bridging**: the local monitor lives at the `NSApplication` level rather
//!   than on the origin `NSView`, so spawning and focusing a floating tear-off `NSWindow` while the
//!   primary mouse button stays held continues feeding pointer moves and the final release through
//!   the same tracking session.
//! - **OS drag preservation**: mouse drag/up events always pass through unchanged so GPUI's own
//!   `last_left_mouse_down_event` state and inbound/outbound OS `NSDraggingSession`s stay intact.
//!   Only `Escape` is consumed, and only when it cancels an active tracked gesture.
//! - **Re-entrancy safety**: no `RefCell` borrow is ever held across user callbacks or AppKit
//!   calls that can synchronously re-enter notifications or teardown hooks.
//!
//! Wave 3 implements this adapter; Wave 5 (`tabs-live-move`, `tabs-item-drag`) wires it through
//! `platform/mod.rs`.
#![allow(dead_code)]

use super::{
    DisplayRect, DisplayWorkArea, RestoredWindowBounds, appkit_frame_to_global_top_left,
    ns_view_from_window, ns_window_from_window, primary_screen_height, screen_display_number,
};
use crate::workspace::WindowId;
use crate::workspace::drag::{CancelReason, Point};
use block2::RcBlock;
use gpui_kit::Window;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, class, msg_send};
use objc2_app_kit::{NSApplication, NSEvent, NSEventMask, NSEventType, NSView, NSWindow};
use objc2_foundation::{NSArray, NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};
use ref_core::theme;
use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::rc::Rc;

const K_VK_ESCAPE: u16 = 53;
const PRIMARY_MOUSE_BUTTON_MASK: usize = 1;
const TRACKING_TIMER_INTERVAL_SECS: f64 = 0.016;
const MAX_HIT_TEST_DEPTH: usize = 32;
const SIZE_EPSILON: f64 = 0.5;
const MAX_WINDOW_DIM: f32 = 16384.0;

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    static NSRunLoopCommonModes: *const AnyObject;
}

// ---------------------------------------------------------------------------
// Public geometry, display, and event types
// ---------------------------------------------------------------------------

/// Connected display geometry and backing scale in unified global top-left logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayMetrics {
    pub display_id: Option<gpui_kit::DisplayId>,
    /// Full display frame in unified global top-left logical points.
    pub frame: DisplayRect,
    /// Visible work area (excluding menu bar / Dock) in unified global top-left logical points.
    pub visible: DisplayRect,
    /// AppKit `NSScreen.backingScaleFactor` (`1.0` standard, `2.0` Retina, etc.).
    pub backing_scale: f32,
}

impl DisplayMetrics {
    /// Convert to [`DisplayWorkArea`] for bounds clamping helpers in `platform::macos`.
    pub const fn work_area(self) -> DisplayWorkArea {
        DisplayWorkArea {
            display_id: self.display_id,
            frame: self.frame,
            visible: self.visible,
        }
    }
}

/// One registered window's geometry snapshot for pure z-ordered hit testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowHitTarget {
    pub window_id: WindowId,
    pub window_number: isize,
    /// Outer window frame in unified global top-left logical points.
    pub frame: DisplayRect,
    /// Content view frame in unified global top-left logical points (origin for logical client points).
    pub content_frame: DisplayRect,
    /// Target window's `backingScaleFactor`.
    pub backing_scale: f32,
    pub visible: bool,
    pub miniaturized: bool,
}

/// One entry in front-to-back desktop z-order for pure hit testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZOrderWindow {
    Registered(WindowHitTarget),
    /// Another application's window or an unregistered modal/sheet occluding MiRef windows behind it.
    Foreign { frame: DisplayRect },
}

/// Result of hit-testing a registered MiRef window beneath the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowHit {
    pub window_id: WindowId,
    /// Pointer in `window_id`'s logical client coordinates (top-left origin, in points).
    pub client: Point,
    /// Target window's `backingScaleFactor`.
    pub backing_scale: f32,
    /// Target window's outer frame in unified global top-left logical points.
    pub window_frame: DisplayRect,
}

/// One platform pointer sample in unified global top-left screen coordinates plus the hit-tested
/// registered window beneath the pointer (excluding any dragged/floating window).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerSample {
    /// Cursor position in unified global top-left logical screen points.
    pub screen: Point,
    /// Backing scale factor of the display currently containing `screen` (defaults to `1.0`).
    pub display_scale: f32,
    /// Frontmost visible registered MiRef window beneath the pointer (excluding the dragged window),
    /// with the pointer converted into that window's logical client points.
    pub target: Option<WindowHit>,
}

/// App-local pointer events delivered to the gesture router during an active tracked drag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerEvent {
    /// Pointer moved while the primary mouse button is held.
    Dragged(PointerSample),
    /// Primary mouse button released; tracking ends after this event.
    Released(PointerSample),
    /// Periodic tick while tracking (drives 350 ms tab hover even while the cursor is stationary).
    Tick(PointerSample),
    /// Drag interrupted by `Escape`, capture/focus loss, or window destruction; tracking ends.
    Cancelled { reason: CancelReason },
}

/// Native `NSWindow` drag events for moving a whole window (e.g., single-tab titlebar drag).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowMoveEvent {
    /// A registered window moved during a user-initiated native titlebar drag.
    Moved {
        window: WindowId,
        /// Current outer frame of the moving window in unified global top-left logical points.
        window_frame: DisplayRect,
        /// Current cursor sample hit-tested beneath `window` (excluding `window`).
        sample: PointerSample,
    },
    /// The user-initiated native titlebar drag ended (primary mouse button released).
    Ended {
        window: WindowId,
        window_frame: DisplayRect,
        sample: PointerSample,
    },
    /// The native titlebar drag was cancelled (`Escape`, app deactivation, or window closed).
    Cancelled {
        window: WindowId,
        reason: CancelReason,
    },
}

/// Disposition returned for a local AppKit event after feeding the tracker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventDisposition {
    /// Forward the event unchanged to AppKit/GPUI (required for mouse drag/up and OS drags).
    PassThrough,
    /// Consume the event (used only for `Escape` that cancelled an active gesture).
    Consume,
}

// ---------------------------------------------------------------------------
// Pure coordinate conversion & mixed-DPI helpers
// ---------------------------------------------------------------------------

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn rect_contains_point(rect: DisplayRect, point: Point) -> bool {
    point.x.is_finite()
        && point.y.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
        && point.x >= rect.x
        && point.x < rect.x + rect.width
        && point.y >= rect.y
        && point.y < rect.y + rect.height
}

fn rect_distance_sq(rect: DisplayRect, point: Point) -> f32 {
    let nx = point.x.clamp(rect.x, rect.x + rect.width.max(0.0));
    let ny = point.y.clamp(rect.y, rect.y + rect.height.max(0.0));
    let dx = point.x - nx;
    let dy = point.y - ny;
    dx * dx + dy * dy
}

/// Convert an AppKit global bottom-left `NSPoint` into unified global top-left logical points
/// using the primary screen's height (`[NSScreen screens][0].frame.size.height`).
pub fn appkit_point_to_global_top_left(point: NSPoint, primary_screen_height: f64) -> Point {
    Point::new(point.x as f32, (primary_screen_height - point.y) as f32)
}

/// Convert a unified global top-left logical screen point into an AppKit global bottom-left `NSPoint`.
pub fn global_top_left_to_appkit_point(point: Point, primary_screen_height: f64) -> NSPoint {
    NSPoint::new(point.x as f64, primary_screen_height - point.y as f64)
}

/// Convert a unified global top-left logical rectangle into an AppKit global bottom-left `NSRect`.
pub fn global_top_left_rect_to_appkit(rect: DisplayRect, primary_screen_height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(
            rect.x as f64,
            primary_screen_height - (rect.y as f64 + rect.height as f64),
        ),
        NSSize::new(rect.width as f64, rect.height as f64),
    )
}

/// Convert an AppKit global bottom-left screen point directly into a window's logical client
/// coordinates (top-left origin) given its content view rectangle in AppKit screen points.
pub fn appkit_screen_point_to_client(screen_point: NSPoint, content_screen_rect: NSRect) -> Point {
    let client_x = screen_point.x - content_screen_rect.origin.x;
    let client_y =
        (content_screen_rect.origin.y + content_screen_rect.size.height) - screen_point.y;
    Point::new(client_x as f32, client_y as f32)
}

/// Convert a unified global top-left screen point into a window's logical client coordinates
/// (top-left origin) given its content view rectangle in unified global top-left points.
pub fn global_top_left_to_client(screen_point: Point, content_global_rect: DisplayRect) -> Point {
    Point::new(
        screen_point.x - content_global_rect.x,
        screen_point.y - content_global_rect.y,
    )
}

/// Convert an AppKit `NSView`-local point into GPUI logical client coordinates (top-left origin),
/// handling both flipped and standard bottom-left AppKit views and non-zero bounds origins.
pub fn view_point_to_client(view_point: NSPoint, view_bounds: NSRect, is_flipped: bool) -> Point {
    let lx = view_point.x - view_bounds.origin.x;
    let local_y = view_point.y - view_bounds.origin.y;
    let ly = if is_flipped {
        local_y
    } else {
        view_bounds.size.height - local_y
    };
    Point::new(lx as f32, ly as f32)
}

/// Convert logical client/screen points into physical backing pixels for a display/window scale.
pub fn logical_to_backing_pixels(point: Point, backing_scale: f32) -> Point {
    let scale = sanitize_scale(backing_scale);
    Point::new(point.x * scale, point.y * scale)
}

/// Convert physical backing pixels into logical client/screen points for a display/window scale.
pub fn backing_pixels_to_logical(pixels: Point, backing_scale: f32) -> Point {
    let scale = sanitize_scale(backing_scale);
    Point::new(pixels.x / scale, pixels.y / scale)
}

/// Find the display containing unified global top-left `point`, falling back to the nearest
/// connected display when `point` sits on an outer border or in a dead corner between displays.
pub fn display_for_global_point(point: Point, displays: &[DisplayMetrics]) -> Option<DisplayMetrics> {
    if displays.is_empty() {
        return None;
    }
    if !point.x.is_finite() || !point.y.is_finite() {
        return displays.first().copied();
    }
    if let Some(hit) = displays
        .iter()
        .copied()
        .find(|d| rect_contains_point(d.frame, point))
    {
        return Some(hit);
    }
    displays.iter().copied().min_by(|a, b| {
        rect_distance_sq(a.frame, point).total_cmp(&rect_distance_sq(b.frame, point))
    })
}

/// Compute unified global top-left bounds and target [`gpui_kit::DisplayId`] for spawning a
/// tear-off window under `screen_point` with logical `grab_offset`, clamped onto the cursor
/// display's visible work area so the titlebar stays reachable across mixed-DPI displays.
pub fn tear_off_bounds_at_pointer(
    screen_point: Point,
    grab_offset: Point,
    size: [f32; 2],
    displays: &[DisplayMetrics],
) -> (RestoredWindowBounds, Option<gpui_kit::DisplayId>) {
    let raw_w = if size[0].is_finite() {
        size[0].clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM)
    } else {
        theme::WINDOW_MIN_W
    };
    let raw_h = if size[1].is_finite() {
        size[1].clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM)
    } else {
        theme::WINDOW_MIN_H
    };
    let grab_x = if grab_offset.x.is_finite() {
        grab_offset.x.clamp(0.0, raw_w)
    } else {
        0.0
    };
    let grab_y = if grab_offset.y.is_finite() {
        grab_offset.y.clamp(0.0, raw_h)
    } else {
        0.0
    };
    let desired_x = if screen_point.x.is_finite() {
        screen_point.x - grab_x
    } else {
        0.0
    };
    let desired_y = if screen_point.y.is_finite() {
        screen_point.y - grab_y
    } else {
        0.0
    };

    let Some(display) = display_for_global_point(screen_point, displays) else {
        return (
            RestoredWindowBounds {
                x: desired_x.round(),
                y: desired_y.round(),
                width: raw_w.round(),
                height: raw_h.round(),
                maximized: false,
            },
            None,
        );
    };

    let vis = display.visible;
    let w = raw_w.min(vis.width.max(1.0));
    let h = raw_h.min(vis.height.max(1.0));
    let max_x = (vis.x + vis.width - w).max(vis.x);
    let max_y = (vis.y + vis.height - h).max(vis.y);
    let x = desired_x.clamp(vis.x, max_x).round();
    let y = desired_y.clamp(vis.y, max_y).round();
    (
        RestoredWindowBounds {
            x,
            y,
            width: w.round(),
            height: h.round(),
            maximized: false,
        },
        display.display_id,
    )
}

/// Convenience wrapper over [`tear_off_bounds_at_pointer`] returning display-local GPUI
/// [`gpui_kit::WindowBounds`] and target [`gpui_kit::DisplayId`] ready for `cx.open_window`.
pub fn tear_off_window_bounds(
    screen_point: Point,
    grab_offset: Point,
    size: [f32; 2],
    displays: &[DisplayMetrics],
) -> (gpui_kit::WindowBounds, Option<gpui_kit::DisplayId>) {
    let (restored, display_id) = tear_off_bounds_at_pointer(screen_point, grab_offset, size, displays);
    let (origin_x, origin_y) = display_for_global_point(screen_point, displays)
        .map(|d| (restored.x - d.frame.x, restored.y - d.frame.y))
        .unwrap_or((restored.x, restored.y));
    let local = gpui_kit::Bounds {
        origin: gpui_kit::point(gpui_kit::px(origin_x.round()), gpui_kit::px(origin_y.round())),
        size: gpui_kit::size(gpui_kit::px(restored.width), gpui_kit::px(restored.height)),
    };
    (gpui_kit::WindowBounds::Windowed(local), display_id)
}

/// Compute the unified global top-left origin for a floating window following `screen_point`
/// continuously across displays. Unlike initial spawn clamping, horizontal movement is free across
/// display seams while the top edge stays below the cursor display's menu bar (`visible.y`).
pub fn floating_origin_for_pointer(
    screen_point: Point,
    grab_offset: Point,
    displays: &[DisplayMetrics],
) -> Point {
    let x = if screen_point.x.is_finite() && grab_offset.x.is_finite() {
        screen_point.x - grab_offset.x
    } else {
        0.0
    };
    let mut y = if screen_point.y.is_finite() && grab_offset.y.is_finite() {
        screen_point.y - grab_offset.y
    } else {
        0.0
    };
    if let Some(display) = display_for_global_point(screen_point, displays) {
        if y < display.visible.y {
            y = display.visible.y;
        }
    }
    Point::new(x.round(), y.round())
}

/// Pure front-to-back z-order hit test against desktop windows, excluding `exclude` (typically the
/// floating or natively moving window) and stopping when an occluding foreign window or modal sits
/// above MiRef windows at `screen_point`.
pub fn hit_test_z_order(
    screen_point: Point,
    ordered: &[ZOrderWindow],
    exclude: Option<WindowId>,
) -> Option<WindowHit> {
    if !screen_point.x.is_finite() || !screen_point.y.is_finite() {
        return None;
    }
    let candidates = ordered.iter().filter_map(|entry| match *entry {
        ZOrderWindow::Registered(w) if rect_contains_point(w.frame, screen_point) => {
            Some(WindowAtPoint::Registered {
                id: w.window_id,
                visible: w.visible && !w.miniaturized,
                window: w,
            })
        }
        ZOrderWindow::Foreign { frame } if rect_contains_point(frame, screen_point) => {
            Some(WindowAtPoint::Occluder)
        }
        _ => None,
    });
    let window = select_window_at_point(candidates, exclude)?;
    Some(WindowHit {
        window_id: window.window_id,
        client: global_top_left_to_client(screen_point, window.content_frame),
        backing_scale: sanitize_scale(window.backing_scale),
        window_frame: window.frame,
    })
}

enum WindowAtPoint<T> {
    Registered {
        id: WindowId,
        visible: bool,
        window: T,
    },
    ExcludedChild,
    Occluder,
}

// Both WindowServer and test geometry supply only windows under the point, front to back.
fn select_window_at_point<T>(
    candidates: impl IntoIterator<Item = WindowAtPoint<T>>,
    exclude: Option<WindowId>,
) -> Option<T> {
    for candidate in candidates {
        match candidate {
            WindowAtPoint::Registered { id, visible, window }
                if visible && Some(id) != exclude =>
            {
                return Some(window);
            }
            WindowAtPoint::Occluder => return None,
            WindowAtPoint::Registered { .. } | WindowAtPoint::ExcludedChild => (),
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Pure event-routing state machine (unit-tested without WindowServer)
// ---------------------------------------------------------------------------

struct ActiveDrag {
    session_id: u64,
    origin_window: WindowId,
    excluded_window: Option<WindowId>,
    /// True once hardware left button has been observed down; prevents synthetic test drags
    /// (without physical mouse button down) from being spuriously terminated on timer ticks.
    saw_hardware_button_down: bool,
    handler: Rc<dyn Fn(PointerEvent)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveNativeMove {
    window_id: WindowId,
    last_screen: Point,
    last_target: Option<WindowId>,
}

#[derive(Default)]
struct TrackingCore {
    next_session_id: u64,
    active_drag: Option<ActiveDrag>,
    active_native_move: Option<ActiveNativeMove>,
    native_move_cancelled_until_button_up: bool,
}

struct StartDragResult {
    session_id: u64,
    cancelled_drag: Option<(Rc<dyn Fn(PointerEvent)>, CancelReason)>,
    cancelled_move: Option<(WindowId, CancelReason)>,
}

#[derive(Default)]
struct FinishOutcome {
    drag_event: Option<(Rc<dyn Fn(PointerEvent)>, PointerEvent)>,
    move_event: Option<WindowMoveEvent>,
}

impl TrackingCore {
    fn needs_live_monitors(&self) -> bool {
        self.active_drag.is_some()
            || self.active_native_move.is_some()
            || self.native_move_cancelled_until_button_up
    }

    fn is_drag_active(&self) -> bool {
        self.active_drag.is_some()
    }

    fn drag_excluded_window(&self) -> Option<WindowId> {
        self.active_drag.as_ref().and_then(|d| d.excluded_window)
    }

    fn active_native_move_window(&self) -> Option<WindowId> {
        self.active_native_move.as_ref().map(|m| m.window_id)
    }

    fn start_drag(
        &mut self,
        origin_window: WindowId,
        excluded_window: Option<WindowId>,
        saw_hardware_button_down: bool,
        handler: Rc<dyn Fn(PointerEvent)>,
    ) -> StartDragResult {
        self.next_session_id = self.next_session_id.wrapping_add(1).max(1);
        let session_id = self.next_session_id;
        let cancelled_drag = self
            .active_drag
            .take()
            .map(|prev| (prev.handler, CancelReason::CaptureLost));
        let cancelled_move = self
            .take_cancelled_native_move()
            .map(|prev| (prev.window_id, CancelReason::CaptureLost));
        self.active_drag = Some(ActiveDrag {
            session_id,
            origin_window,
            excluded_window,
            saw_hardware_button_down,
            handler,
        });
        StartDragResult {
            session_id,
            cancelled_drag,
            cancelled_move,
        }
    }

    /// Bridge an active drag session onto a newly spawned floating tear-off window (or clear it
    /// when re-docking) without interrupting tracking or changing session identity.
    fn bridge_drag_to_window(&mut self, dragged_window: Option<WindowId>) -> bool {
        let Some(drag) = self.active_drag.as_mut() else {
            return false;
        };
        drag.excluded_window = dragged_window;
        true
    }

    fn stop_drag(&mut self, expected_session: Option<u64>) -> Option<ActiveDrag> {
        if let Some(id) = expected_session
            && self.active_drag.as_ref().is_none_or(|drag| drag.session_id != id)
        {
            return None;
        }
        self.active_drag.take()
    }

    fn cancel_drag(&mut self, reason: CancelReason) -> Option<(Rc<dyn Fn(PointerEvent)>, PointerEvent)> {
        let drag = self.active_drag.take()?;
        Some((drag.handler, PointerEvent::Cancelled { reason }))
    }

    fn on_mouse_dragged(
        &mut self,
        sample: PointerSample,
        hardware_button_down: bool,
    ) -> Option<(Rc<dyn Fn(PointerEvent)>, PointerEvent)> {
        let drag = self.active_drag.as_mut()?;
        if hardware_button_down {
            drag.saw_hardware_button_down = true;
        }
        Some((drag.handler.clone(), PointerEvent::Dragged(sample)))
    }

    fn on_mouse_up(
        &mut self,
        drag_sample: impl FnOnce(Option<WindowId>) -> PointerSample,
        move_sample: impl FnOnce(WindowId) -> Option<(DisplayRect, PointerSample)>,
    ) -> FinishOutcome {
        self.native_move_cancelled_until_button_up = false;
        if let Some(drag) = self.active_drag.take() {
            let sample = drag_sample(drag.excluded_window);
            return FinishOutcome {
                drag_event: Some((drag.handler, PointerEvent::Released(sample))),
                move_event: None,
            };
        }
        if let Some(mv) = self.active_native_move.take() {
            let move_event = if let Some((window_frame, sample)) = move_sample(mv.window_id) {
                Some(WindowMoveEvent::Ended {
                    window: mv.window_id,
                    window_frame,
                    sample,
                })
            } else {
                Some(WindowMoveEvent::Cancelled {
                    window: mv.window_id,
                    reason: CancelReason::WindowDestroyed,
                })
            };
            return FinishOutcome {
                drag_event: None,
                move_event,
            };
        }
        FinishOutcome::default()
    }

    fn on_mouse_down(&mut self) {
        self.native_move_cancelled_until_button_up = false;
    }

    fn on_observed_button_up(
        &mut self,
        drag_sample: impl FnOnce(Option<WindowId>) -> PointerSample,
        move_sample: impl FnOnce(WindowId) -> Option<(DisplayRect, PointerSample)>,
    ) -> Option<FinishOutcome> {
        let was_suppressed = std::mem::take(&mut self.native_move_cancelled_until_button_up);
        if self.active_native_move.is_some()
            || self.active_drag.as_ref().is_some_and(|d| d.saw_hardware_button_down)
        {
            return Some(self.on_mouse_up(drag_sample, move_sample));
        }
        was_suppressed.then(FinishOutcome::default)
    }

    fn take_cancelled_native_move(&mut self) -> Option<ActiveNativeMove> {
        let native_move = self.active_native_move.take()?;
        self.native_move_cancelled_until_button_up = true;
        Some(native_move)
    }

    fn on_escape(&mut self) -> (EventDisposition, FinishOutcome) {
        if let Some(drag) = self.active_drag.take() {
            return (
                EventDisposition::Consume,
                FinishOutcome {
                    drag_event: Some((
                        drag.handler,
                        PointerEvent::Cancelled {
                            reason: CancelReason::Escape,
                        },
                    )),
                    move_event: None,
                },
            );
        }
        if let Some(mv) = self.take_cancelled_native_move() {
            return (
                EventDisposition::Consume,
                FinishOutcome {
                    drag_event: None,
                    move_event: Some(WindowMoveEvent::Cancelled {
                        window: mv.window_id,
                        reason: CancelReason::Escape,
                    }),
                },
            );
        }
        (
            EventDisposition::PassThrough,
            FinishOutcome {
                drag_event: None,
                move_event: None,
            },
        )
    }

    fn on_capture_lost(&mut self) -> FinishOutcome {
        let drag_event = self.active_drag.take().map(|drag| {
            (
                drag.handler,
                PointerEvent::Cancelled {
                    reason: CancelReason::CaptureLost,
                },
            )
        });
        let move_event = self.take_cancelled_native_move().map(|mv| WindowMoveEvent::Cancelled {
            window: mv.window_id,
            reason: CancelReason::CaptureLost,
        });
        FinishOutcome {
            drag_event,
            move_event,
        }
    }

    fn on_window_closed(&mut self, window_id: WindowId) -> FinishOutcome {
        let cancel_drag = self.active_drag.as_ref().is_some_and(|drag| {
            drag.excluded_window == Some(window_id)
                || (drag.excluded_window.is_none() && drag.origin_window == window_id)
        });
        let drag_event = if cancel_drag {
            self.active_drag.take().map(|drag| {
                (
                    drag.handler,
                    PointerEvent::Cancelled {
                        reason: CancelReason::WindowDestroyed,
                    },
                )
            })
        } else {
            None
        };
        let move_event = if self
            .active_native_move
            .as_ref()
            .is_some_and(|mv| mv.window_id == window_id)
        {
            self.take_cancelled_native_move().map(|mv| WindowMoveEvent::Cancelled {
                window: mv.window_id,
                reason: CancelReason::WindowDestroyed,
            })
        } else {
            None
        };
        FinishOutcome {
            drag_event,
            move_event,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_native_window_moved(
        &mut self,
        window_id: WindowId,
        suppressed: bool,
        in_live_resize: bool,
        size_changed: bool,
        button_down: bool,
        window_frame: DisplayRect,
        sample: PointerSample,
    ) -> Option<WindowMoveEvent> {
        if suppressed
            || in_live_resize
            || size_changed
            || !button_down
            || self.active_drag.is_some()
            || self.native_move_cancelled_until_button_up
        {
            return None;
        }
        // Only one window can be dragged natively at a time; ignore notifications for another window.
        if let Some(active) = self.active_native_move
            && active.window_id != window_id
        {
            return None;
        }
        self.active_native_move = Some(ActiveNativeMove {
            window_id,
            last_screen: sample.screen,
            last_target: sample.target.map(|t| t.window_id),
        });
        Some(WindowMoveEvent::Moved {
            window: window_id,
            window_frame,
            sample,
        })
    }

    fn on_timer_tick(
        &mut self,
        app_active: bool,
        hardware_button_down: bool,
        drag_sample: impl Fn(Option<WindowId>) -> PointerSample,
        move_sample: impl Fn(WindowId) -> Option<(DisplayRect, PointerSample)>,
    ) -> FinishOutcome {
        if !app_active {
            let outcome = self.on_capture_lost();
            if !hardware_button_down {
                self.native_move_cancelled_until_button_up = false;
            }
            return outcome;
        }
        if !hardware_button_down
            && let Some(outcome) = self.on_observed_button_up(&drag_sample, &move_sample)
        {
            return outcome;
        }
        if let Some(drag) = self.active_drag.as_mut() {
            if hardware_button_down {
                drag.saw_hardware_button_down = true;
            }
            let sample = drag_sample(drag.excluded_window);
            return FinishOutcome {
                drag_event: Some((drag.handler.clone(), PointerEvent::Tick(sample))),
                move_event: None,
            };
        }
        if let Some(mv) = self.active_native_move {
            if let Some((window_frame, sample)) = move_sample(mv.window_id) {
                let target_id = sample.target.map(|t| t.window_id);
                let changed = (sample.screen.x - mv.last_screen.x).abs() > 0.25
                    || (sample.screen.y - mv.last_screen.y).abs() > 0.25
                    || target_id != mv.last_target;
                if changed {
                    self.active_native_move = Some(ActiveNativeMove {
                        window_id: mv.window_id,
                        last_screen: sample.screen,
                        last_target: target_id,
                    });
                    return FinishOutcome {
                        drag_event: None,
                        move_event: Some(WindowMoveEvent::Moved {
                            window: mv.window_id,
                            window_frame,
                            sample,
                        }),
                    };
                }
            }
        }
        FinishOutcome::default()
    }
}

// ---------------------------------------------------------------------------
// RAII wrappers for AppKit monitors, timers, and NSNotificationCenter tokens
// ---------------------------------------------------------------------------

struct NotificationObserver(Option<Retained<AnyObject>>);

impl NotificationObserver {
    unsafe fn register(
        name: &str,
        object: *const AnyObject,
        handler: impl Fn(*mut AnyObject) + 'static,
    ) -> Self {
        let center: *mut AnyObject =
            unsafe { msg_send![class!(NSNotificationCenter), defaultCenter] };
        if center.is_null() {
            return Self(None);
        }
        let ns_name = NSString::from_str(name);
        let block = RcBlock::new(move |notif: std::ptr::NonNull<AnyObject>| {
            handler(notif.as_ptr());
        });
        let token: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                center,
                addObserverForName: &*ns_name,
                object: object,
                queue: std::ptr::null::<AnyObject>(),
                usingBlock: &*block
            ]
        };
        Self(token)
    }
}

impl Drop for NotificationObserver {
    fn drop(&mut self) {
        if let Some(token) = self.0.take() {
            unsafe {
                let center: *mut AnyObject =
                    msg_send![class!(NSNotificationCenter), defaultCenter];
                if !center.is_null() {
                    let _: () = msg_send![center, removeObserver: &*token];
                }
            }
        }
    }
}

struct LocalEventMonitor(Option<Retained<AnyObject>>);

impl Drop for LocalEventMonitor {
    fn drop(&mut self) {
        if let Some(monitor) = self.0.take() {
            // SAFETY: `monitor` was returned by `addLocalMonitorForEventsMatchingMask_handler` on main thread.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
    }
}

struct MainRunLoopTimer(Option<Retained<AnyObject>>);

impl MainRunLoopTimer {
    unsafe fn start(interval_secs: f64, handler: impl Fn() + 'static) -> Self {
        let block = RcBlock::new(move |_timer: std::ptr::NonNull<AnyObject>| {
            handler();
        });
        let timer: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                class!(NSTimer),
                timerWithTimeInterval: interval_secs,
                repeats: Bool::YES,
                block: &*block
            ]
        };
        if let Some(ref t) = timer {
            unsafe {
                let run_loop: *mut AnyObject = msg_send![class!(NSRunLoop), mainRunLoop];
                let mode = NSRunLoopCommonModes;
                if !run_loop.is_null() && !mode.is_null() {
                    let _: () = msg_send![run_loop, addTimer: &**t, forMode: mode];
                }
            }
        }
        Self(timer)
    }
}

impl Drop for MainRunLoopTimer {
    fn drop(&mut self) {
        if let Some(timer) = self.0.take() {
            unsafe {
                let _: () = msg_send![&*timer, invalidate];
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Live AppKit coordinator state (main-thread-only)
// ---------------------------------------------------------------------------

struct RegisteredWindow {
    window_id: WindowId,
    window_key: usize,
    generation: u64,
    ns_window: Weak<NSWindow>,
    content_view: Weak<NSView>,
    in_live_resize: bool,
    last_frame_size: Option<(f64, f64)>,
    observers: Vec<NotificationObserver>,
}

struct LiveMonitors {
    local_monitor: LocalEventMonitor,
    app_observers: Vec<NotificationObserver>,
    timer: MainRunLoopTimer,
}

#[derive(Default)]
struct Coordinator {
    windows_by_id: HashMap<WindowId, RegisteredWindow>,
    id_by_key: HashMap<usize, WindowId>,
    next_window_generation: u64,
    tracking: TrackingCore,
    window_move_handler: Option<(u64, Rc<dyn Fn(WindowMoveEvent)>)>,
    next_move_handler_id: u64,
    programmatic_move_window: Option<WindowId>,
    live_monitors: Option<LiveMonitors>,
}

impl Coordinator {
    fn next_window_generation(&mut self) -> u64 {
        self.next_window_generation = self.next_window_generation.wrapping_add(1).max(1);
        self.next_window_generation
    }

    fn replace_window(&mut self, reg: RegisteredWindow) -> [Option<RegisteredWindow>; 2] {
        let prev_id = self.remove_window_by_id(reg.window_id);
        let prev_key = self.remove_window_by_key(reg.window_key);
        self.id_by_key.insert(reg.window_key, reg.window_id);
        self.windows_by_id.insert(reg.window_id, reg);
        [prev_id, prev_key]
    }

    fn remove_window_by_id(&mut self, window_id: WindowId) -> Option<RegisteredWindow> {
        let reg = self.windows_by_id.remove(&window_id)?;
        if self.id_by_key.get(&reg.window_key) == Some(&window_id) {
            self.id_by_key.remove(&reg.window_key);
        }
        Some(reg)
    }

    fn remove_window_by_key(&mut self, window_key: usize) -> Option<RegisteredWindow> {
        let window_id = self.id_by_key.remove(&window_key)?;
        self.windows_by_id.remove(&window_id)
    }

    fn prune_dead(&mut self) -> Vec<RegisteredWindow> {
        let dead_ids: Vec<WindowId> = self
            .windows_by_id
            .iter()
            .filter_map(|(&id, reg)| reg.ns_window.load().is_none().then_some(id))
            .collect();
        dead_ids
            .into_iter()
            .filter_map(|id| self.remove_window_by_id(id))
            .collect()
    }
}

thread_local! {
    static COORDINATOR: RefCell<Coordinator> = RefCell::new(Coordinator::default());
}

// ---------------------------------------------------------------------------
// AppKit query helpers
// ---------------------------------------------------------------------------

fn is_primary_mouse_button_down() -> bool {
    (NSEvent::pressedMouseButtons() & PRIMARY_MOUSE_BUTTON_MASK) != 0
}

fn is_app_active() -> bool {
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return true;
        }
        let active: Bool = msg_send![app, isActive];
        active.as_bool()
    }
}

fn window_backing_scale(ns_window: &NSWindow) -> f32 {
    let scale: f64 = unsafe { msg_send![ns_window, backingScaleFactor] };
    sanitize_scale(scale as f32)
}

fn window_number(ns_window: &NSWindow) -> isize {
    unsafe { msg_send![ns_window, windowNumber] }
}

fn window_in_live_resize(ns_window: &NSWindow) -> bool {
    let resizing: Bool = unsafe { msg_send![ns_window, inLiveResize] };
    resizing.as_bool()
}

fn convert_appkit_point_to_live_window_client(
    ns_window: &NSWindow,
    content_view: Option<&NSView>,
    appkit_point: NSPoint,
) -> Point {
    if let Some(view) = content_view {
        let win_pt = ns_window.convertPointFromScreen(appkit_point);
        let view_pt = view.convertPoint_fromView(win_pt, None);
        view_point_to_client(view_pt, view.bounds(), view.isFlipped())
    } else {
        appkit_screen_point_to_client(appkit_point, ns_window.frame())
    }
}

/// Query all currently connected displays with their unified global top-left frames, visible work
/// areas, and `backingScaleFactor` directly from AppKit (`[NSScreen screens]`).
pub fn connected_display_metrics_from_appkit() -> Vec<DisplayMetrics> {
    let mut out = Vec::new();
    let Some(primary_h) = primary_screen_height() else {
        return out;
    };
    unsafe {
        let screens: Option<Retained<NSArray<AnyObject>>> = msg_send![class!(NSScreen), screens];
        let Some(screens) = screens else {
            return out;
        };
        for i in 0..screens.len() {
            let screen: Option<Retained<AnyObject>> = msg_send![&*screens, objectAtIndex: i];
            let Some(screen) = screen else { continue };
            let raw_frame: NSRect = msg_send![&*screen, frame];
            let raw_visible: NSRect = msg_send![&*screen, visibleFrame];
            let scale: f64 = msg_send![&*screen, backingScaleFactor];
            let display_id = screen_display_number(&screen).map(|n| gpui_kit::DisplayId::from(n as u64));
            out.push(DisplayMetrics {
                display_id,
                frame: appkit_frame_to_global_top_left(raw_frame, primary_h),
                visible: appkit_frame_to_global_top_left(raw_visible, primary_h),
                backing_scale: sanitize_scale(scale as f32),
            });
        }
    }
    out
}

/// Query all currently connected displays with GPUI-matched [`gpui_kit::DisplayId`]s and backing scales.
pub fn connected_display_metrics(cx: &gpui_kit::App) -> Vec<DisplayMetrics> {
    let gpui_displays = cx.displays();
    let mut metrics = connected_display_metrics_from_appkit();
    for m in &mut metrics {
        if let Some(expected) = m.display_id {
            m.display_id = gpui_displays
                .iter()
                .find(|d| d.id() == expected)
                .map(|d| d.id());
        }
    }
    metrics
}

/// Return the current cursor position in unified global top-left logical screen points.
pub fn current_screen_pointer() -> Option<Point> {
    let primary_h = primary_screen_height()?;
    let raw = NSEvent::mouseLocation();
    let pt = appkit_point_to_global_top_left(raw, primary_h);
    (pt.x.is_finite() && pt.y.is_finite()).then_some(pt)
}

/// Snapshot of registered live windows needed outside the `RefCell` borrow.
struct LiveWindowEntry {
    window_id: WindowId,
    window_key: usize,
    ns_window: Retained<NSWindow>,
    content_view: Option<Retained<NSView>>,
}

fn snapshot_registered_windows() -> Vec<LiveWindowEntry> {
    let dead = COORDINATOR.with(|cell| cell.borrow_mut().prune_dead());
    drop(dead);
    COORDINATOR.with(|cell| {
        let coord = cell.borrow();
        coord
            .windows_by_id
            .values()
            .filter_map(|reg| {
                let ns_window = reg.ns_window.load()?;
                Some(LiveWindowEntry {
                    window_id: reg.window_id,
                    window_key: reg.window_key,
                    ns_window,
                    content_view: reg.content_view.load(),
                })
            })
            .collect()
    })
}

fn collect_child_window_numbers(excluded_win: &NSWindow) -> Vec<isize> {
    let mut nums = Vec::with_capacity(4);
    unsafe {
        let children: Option<Retained<NSArray<AnyObject>>> = msg_send![excluded_win, childWindows];
        if let Some(children) = children {
            for i in 0..children.len() {
                let child: Option<Retained<AnyObject>> = msg_send![&*children, objectAtIndex: i];
                if let Some(child) = child {
                    let cnum: isize = msg_send![&*child, windowNumber];
                    if cnum > 0 && !nums.contains(&cnum) {
                        nums.push(cnum);
                    }
                }
            }
        }
    }
    nums
}

fn is_child_of_excluded(win_num: isize, excluded_ptr: *const AnyObject) -> bool {
    if excluded_ptr.is_null() || win_num <= 0 {
        return false;
    }
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return false;
        }
        let win: *mut AnyObject = msg_send![app, windowWithWindowNumber: win_num];
        if win.is_null() {
            return false;
        }
        let parent: *mut AnyObject = msg_send![win, parentWindow];
        std::ptr::eq(parent, excluded_ptr)
    }
}

/// Hit-test the frontmost visible, unoccluded registered MiRef window beneath `screen_point`
/// (in unified global top-left logical points), excluding `exclude` (typically the dragged window).
pub fn hit_test_window_at_screen_point(
    screen_point: Point,
    exclude: Option<WindowId>,
) -> Option<WindowHit> {
    if !screen_point.x.is_finite() || !screen_point.y.is_finite() {
        return None;
    }
    let primary_h = primary_screen_height()?;
    let appkit_point = global_top_left_to_appkit_point(screen_point, primary_h);
    let live = snapshot_registered_windows();
    if live.is_empty() {
        return None;
    }

    let excluded_entry = exclude.and_then(|id| live.iter().find(|e| e.window_id == id));
    let excluded_children = excluded_entry
        .map(|e| collect_child_window_numbers(&e.ns_window))
        .unwrap_or_default();
    let excluded_ptr = excluded_entry
        .map(|e| Retained::as_ptr(&e.ns_window).cast::<AnyObject>())
        .unwrap_or(std::ptr::null());

    let mut below: isize = 0;
    let candidates = std::iter::from_fn(|| {
        let num: isize = unsafe {
            msg_send![
                class!(NSWindow),
                windowNumberAtPoint: appkit_point,
                belowWindowWithWindowNumber: below
            ]
        };
        if num <= 0 || num == below {
            return None;
        }
        below = num;
        if excluded_children.contains(&num) || is_child_of_excluded(num, excluded_ptr) {
            return Some(WindowAtPoint::ExcludedChild);
        }
        let Some(entry) = live.iter().find(|e| window_number(&e.ns_window) == num) else {
            return Some(WindowAtPoint::Occluder);
        };
        Some(WindowAtPoint::Registered {
            id: entry.window_id,
            visible: entry.ns_window.isVisible() && !entry.ns_window.isMiniaturized(),
            window: entry,
        })
    });
    let entry = select_window_at_point(candidates.take(MAX_HIT_TEST_DEPTH), exclude)?;
    Some(WindowHit {
        window_id: entry.window_id,
        client: convert_appkit_point_to_live_window_client(
            &entry.ns_window,
            entry.content_view.as_deref(),
            appkit_point,
        ),
        backing_scale: window_backing_scale(&entry.ns_window),
        window_frame: appkit_frame_to_global_top_left(entry.ns_window.frame(), primary_h),
    })
}

/// Convert unified global top-left `screen_point` into `window_id`'s logical client coordinates,
/// even when the pointer lies outside `window_id` or over another window (used for `PointerFrame::docked`).
pub fn screen_point_to_window_client(window_id: WindowId, screen_point: Point) -> Option<Point> {
    if !screen_point.x.is_finite() || !screen_point.y.is_finite() {
        return None;
    }
    let primary_h = primary_screen_height()?;
    let (ns_window, content_view) = COORDINATOR.with(|cell| {
        let coord = cell.borrow();
        let reg = coord.windows_by_id.get(&window_id)?;
        Some((reg.ns_window.load()?, reg.content_view.load()))
    })?;
    let appkit_point = global_top_left_to_appkit_point(screen_point, primary_h);
    Some(convert_appkit_point_to_live_window_client(
        &ns_window,
        content_view.as_deref(),
        appkit_point,
    ))
}

/// Return `window_id`'s current outer frame in unified global top-left logical points.
pub fn window_frame(window_id: WindowId) -> Option<DisplayRect> {
    let primary_h = primary_screen_height()?;
    let ns_window = COORDINATOR.with(|cell| {
        cell.borrow()
            .windows_by_id
            .get(&window_id)
            .and_then(|reg| reg.ns_window.load())
    })?;
    Some(appkit_frame_to_global_top_left(ns_window.frame(), primary_h))
}

/// Return registered MiRef windows in AppKit front-to-back z-order (`[NSApp orderedWindows]`).
pub fn ordered_registered_windows() -> Vec<WindowId> {
    let live = snapshot_registered_windows();
    if live.is_empty() {
        return Vec::new();
    }
    let mut ordered = Vec::with_capacity(live.len());
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return ordered;
        }
        let windows: Option<Retained<NSArray<AnyObject>>> = msg_send![app, orderedWindows];
        let Some(windows) = windows else {
            return ordered;
        };
        for i in 0..windows.len() {
            let win: Option<Retained<AnyObject>> = msg_send![&*windows, objectAtIndex: i];
            let Some(win) = win else { continue };
            let ptr = Retained::as_ptr(&win) as usize;
            if let Some(entry) = live.iter().find(|e| e.window_key == ptr)
                && entry.ns_window.isVisible()
                && !entry.ns_window.isMiniaturized()
            {
                ordered.push(entry.window_id);
            }
        }
    }
    ordered
}

/// Programmatically move `window_id` so its top-left corner sits at unified global top-left
/// `top_left`, suppressing native-move notifications for this call so continuous tear-off follow
/// never recurses into the single-tab titlebar-docking observer.
pub fn move_window_to_top_left(window_id: WindowId, top_left: Point) -> bool {
    if !top_left.x.is_finite() || !top_left.y.is_finite() {
        return false;
    }
    let Some(primary_h) = primary_screen_height() else {
        return false;
    };
    let Some(ns_window) = COORDINATOR.with(|cell| {
        cell.borrow()
            .windows_by_id
            .get(&window_id)
            .and_then(|reg| reg.ns_window.load())
    }) else {
        return false;
    };
    let frame = ns_window.frame();
    let appkit_origin = NSPoint::new(
        top_left.x as f64,
        primary_h - (top_left.y as f64 + frame.size.height),
    );
    let prev = COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        coord.programmatic_move_window.replace(window_id)
    });
    // SAFETY: Main-thread AppKit call with finite coordinates, outside any RefCell borrow.
    unsafe {
        let _: () = msg_send![&*ns_window, setFrameOrigin: appkit_origin];
    }
    COORDINATOR.with(|cell| {
        cell.borrow_mut().programmatic_move_window = prev;
    });
    true
}

fn empty_pointer_sample() -> PointerSample {
    PointerSample {
        screen: Point::default(),
        display_scale: 1.0,
        target: None,
    }
}

fn sample_current_pointer(exclude: Option<WindowId>) -> PointerSample {
    sample_pointer_at(current_screen_pointer().unwrap_or_default(), exclude)
}

fn sample_pointer_at(screen: Point, exclude: Option<WindowId>) -> PointerSample {
    let displays = connected_display_metrics_from_appkit();
    let display_scale = display_for_global_point(screen, &displays)
        .map_or(1.0, |d| sanitize_scale(d.backing_scale));
    let target = hit_test_window_at_screen_point(screen, exclude);
    PointerSample {
        screen,
        display_scale,
        target,
    }
}

fn mouse_event_screen_pointer(
    event: &NSEvent,
    primary_height: f64,
    to_screen: impl FnOnce(NSPoint) -> NSPoint,
) -> Point {
    appkit_point_to_global_top_left(to_screen(event.locationInWindow()), primary_height)
}

fn sample_mouse_event(
    event: &NSEvent,
    mtm: MainThreadMarker,
    exclude: Option<WindowId>,
) -> PointerSample {
    let Some(primary_height) = primary_screen_height() else {
        return empty_pointer_sample();
    };
    let screen = mouse_event_screen_pointer(event, primary_height, |location| {
        // AppKit reports screen coordinates directly for mouse events with no window.
        event
            .window(mtm)
            .map_or(location, |win| win.convertPointToScreen(location))
    });
    sample_pointer_at(screen, exclude)
}

fn sample_moving_window(window_id: WindowId) -> Option<(DisplayRect, PointerSample)> {
    let frame = window_frame(window_id)?;
    let sample = sample_current_pointer(Some(window_id));
    Some((frame, sample))
}

// ---------------------------------------------------------------------------
// Monitor & notification lifecycle
// ---------------------------------------------------------------------------

fn sync_live_monitors() {
    let (should_run, existing_to_drop) = COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        let need = coord.tracking.needs_live_monitors();
        if !need {
            (false, coord.live_monitors.take())
        } else if coord.live_monitors.is_some() {
            (false, None)
        } else {
            (true, None)
        }
    });
    // Drop removed monitors outside the RefCell borrow.
    drop(existing_to_drop);
    if !should_run {
        return;
    }
    let mtm = MainThreadMarker::new().expect("pointer monitors must install on the main thread");

    let monitor_block = RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
        let disposition = handle_local_ns_event(unsafe { event.as_ref() }, mtm);
        match disposition {
            EventDisposition::PassThrough => event.as_ptr(),
            EventDisposition::Consume => std::ptr::null_mut(),
        }
    });
    let mask = NSEventMask::LeftMouseDown
        | NSEventMask::LeftMouseDragged
        | NSEventMask::LeftMouseUp
        | NSEventMask::MouseMoved
        | NSEventMask::KeyDown;
    // SAFETY: Main thread; mouse events pass through unchanged and only Escape cancelling an active
    // gesture returns null.
    let local_monitor = LocalEventMonitor(unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &monitor_block)
    });

    let app_observers = unsafe {
        vec![
            NotificationObserver::register(
                "NSApplicationDidResignActiveNotification",
                std::ptr::null(),
                |_| handle_app_capture_lost(),
            ),
            NotificationObserver::register(
                "NSApplicationDidHideNotification",
                std::ptr::null(),
                |_| handle_app_capture_lost(),
            ),
            NotificationObserver::register(
                "NSMenuDidBeginTrackingNotification",
                std::ptr::null(),
                |_| handle_app_capture_lost(),
            ),
        ]
    };

    let timer = unsafe {
        MainRunLoopTimer::start(TRACKING_TIMER_INTERVAL_SECS, move || handle_tracking_timer(mtm))
    };

    let live = LiveMonitors {
        local_monitor,
        app_observers,
        timer,
    };
    let unneeded = COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        if coord.tracking.needs_live_monitors() && coord.live_monitors.is_none() {
            coord.live_monitors = Some(live);
            None
        } else {
            Some(live)
        }
    });
    drop(unneeded);
}

fn dispatch_outcome(outcome: FinishOutcome) {
    let move_handler = outcome.move_event.and_then(|ev| {
        COORDINATOR.with(|cell| {
            cell.borrow()
                .window_move_handler
                .as_ref()
                .map(|(_, cb)| (cb.clone(), ev))
        })
    });
    sync_live_monitors();
    if let Some((handler, ev)) = outcome.drag_event {
        handler(ev);
    }
    if let Some((handler, ev)) = move_handler {
        handler(ev);
    }
}

fn handle_local_ns_event(event: &NSEvent, mtm: MainThreadMarker) -> EventDisposition {
    let kind = event.r#type();
    match kind {
        NSEventType::LeftMouseDown => {
            COORDINATOR.with(|cell| cell.borrow_mut().tracking.on_mouse_down());
            sync_live_monitors();
            EventDisposition::PassThrough
        }
        NSEventType::LeftMouseDragged => {
            let excluded = COORDINATOR.with(|cell| {
                let coord = cell.borrow();
                coord.tracking.is_drag_active().then(|| coord.tracking.drag_excluded_window())
            });
            if let Some(excluded) = excluded {
                let sample = sample_mouse_event(event, mtm, excluded);
                let button_down = is_primary_mouse_button_down();
                let ev = COORDINATOR.with(|cell| {
                    cell.borrow_mut().tracking.on_mouse_dragged(sample, button_down)
                });
                if let Some((handler, ev)) = ev {
                    handler(ev);
                }
            }
            EventDisposition::PassThrough
        }
        NSEventType::LeftMouseUp | NSEventType::MouseMoved => {
            let explicit_release = kind == NSEventType::LeftMouseUp;
            if !explicit_release && is_primary_mouse_button_down() {
                return EventDisposition::PassThrough;
            }
            let (drag_excl, move_win) = COORDINATOR.with(|cell| {
                let coord = cell.borrow();
                (
                    coord.tracking.is_drag_active().then(|| coord.tracking.drag_excluded_window()),
                    coord.tracking.active_native_move_window(),
                )
            });
            let drag_sample = drag_excl.map(|exclude| sample_mouse_event(event, mtm, exclude));
            let move_sample = move_win.and_then(|id| {
                Some((window_frame(id)?, sample_mouse_event(event, mtm, Some(id))))
            });
            let outcome = COORDINATOR.with(|cell| {
                let tracking = &mut cell.borrow_mut().tracking;
                let sample_drag = |_| drag_sample.unwrap_or_else(empty_pointer_sample);
                let sample_move = |_| move_sample;
                if explicit_release {
                    Some(tracking.on_mouse_up(sample_drag, sample_move))
                } else {
                    tracking.on_observed_button_up(sample_drag, sample_move)
                }
            });
            if let Some(outcome) = outcome {
                dispatch_outcome(outcome);
            }
            EventDisposition::PassThrough
        }
        NSEventType::KeyDown => {
            let key_code: u16 = unsafe { msg_send![event, keyCode] };
            if key_code == K_VK_ESCAPE {
                let (disposition, outcome) =
                    COORDINATOR.with(|cell| cell.borrow_mut().tracking.on_escape());
                dispatch_outcome(outcome);
                return disposition;
            }
            EventDisposition::PassThrough
        }
        _ => EventDisposition::PassThrough,
    }
}

fn handle_app_capture_lost() {
    let outcome = COORDINATOR.with(|cell| cell.borrow_mut().tracking.on_capture_lost());
    dispatch_outcome(outcome);
}

fn handle_tracking_timer(mtm: MainThreadMarker) {
    let (drag_excl, move_win, needs_monitor) = COORDINATOR.with(|cell| {
        let coord = cell.borrow();
        (
            coord.tracking.is_drag_active().then(|| coord.tracking.drag_excluded_window()),
            coord.tracking.active_native_move_window(),
            coord.tracking.needs_live_monitors(),
        )
    });
    if !needs_monitor {
        sync_live_monitors();
        return;
    }
    let active = is_app_active();
    let button_down = is_primary_mouse_button_down();
    // Window creation may let the timer run before AppKit delivers the queued mouse-up.
    // Leave the event in the queue so the local monitor can use its exact release position.
    if active && !button_down && queued_mouse_up(mtm) {
        return;
    }
    let drag_sample = drag_excl.map(sample_current_pointer);
    let move_sample = move_win.and_then(sample_moving_window);
    let outcome = COORDINATOR.with(|cell| {
        cell.borrow_mut().tracking.on_timer_tick(
            active,
            button_down,
            |_| drag_sample.unwrap_or_else(empty_pointer_sample),
            |_| move_sample,
        )
    });
    dispatch_outcome(outcome);
}

fn queued_mouse_up(mtm: MainThreadMarker) -> bool {
    NSRunLoop::currentRunLoop().currentMode().is_some_and(|mode| {
        NSApplication::sharedApplication(mtm)
            .nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::LeftMouseUp,
                Some(&NSDate::distantPast()),
                &mode,
                false,
            )
            .is_some()
    })
}

fn handle_window_did_move_notification(window_id: WindowId) {
    let (suppressed, in_live_resize, size_changed, ns_window) = COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        let suppressed = coord.programmatic_move_window == Some(window_id);
        let Some(reg) = coord.windows_by_id.get_mut(&window_id) else {
            return (true, false, false, None);
        };
        let Some(win) = reg.ns_window.load() else {
            return (true, false, false, None);
        };
        let cur_size = {
            let f = win.frame().size;
            (f.width, f.height)
        };
        let size_changed = reg.last_frame_size.is_some_and(|(w, h)| {
            (w - cur_size.0).abs() > SIZE_EPSILON || (h - cur_size.1).abs() > SIZE_EPSILON
        });
        reg.last_frame_size = Some(cur_size);
        (suppressed, reg.in_live_resize, size_changed, Some(win))
    });
    let Some(ns_window) = ns_window else {
        return;
    };
    let live_resize = in_live_resize || window_in_live_resize(&ns_window);
    let button_down = is_primary_mouse_button_down();
    if suppressed || live_resize || size_changed || !button_down {
        return;
    }
    let Some((window_frame, sample)) = sample_moving_window(window_id) else {
        return;
    };
    let move_event = COORDINATOR.with(|cell| {
        cell.borrow_mut().tracking.on_native_window_moved(
            window_id,
            suppressed,
            live_resize,
            size_changed,
            button_down,
            window_frame,
            sample,
        )
    });
    if let Some(ev) = move_event {
        dispatch_outcome(FinishOutcome {
            drag_event: None,
            move_event: Some(ev),
        });
    }
}

fn handle_window_live_resize_state(window_id: WindowId, active: bool) {
    COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        if let Some(reg) = coord.windows_by_id.get_mut(&window_id) {
            reg.in_live_resize = active;
            if let Some(win) = reg.ns_window.load() {
                let s = win.frame().size;
                reg.last_frame_size = Some((s.width, s.height));
            }
        }
    });
}

fn handle_window_did_resize_notification(window_id: WindowId) {
    COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        if let Some(reg) = coord.windows_by_id.get_mut(&window_id)
            && let Some(win) = reg.ns_window.load()
        {
            let s = win.frame().size;
            reg.last_frame_size = Some((s.width, s.height));
        }
    });
}

// ---------------------------------------------------------------------------
// Public registration, tracking, and teardown API
// ---------------------------------------------------------------------------

/// RAII guard registering one native macOS window with the tab-pointer coordinator and its
/// `NSWindow` move/resize/close notifications. Dropping it removes only this window's observers.
pub struct WindowPointerGuard {
    window_id: WindowId,
    generation: u64,
    _main_thread: PhantomData<Rc<()>>,
}

impl Drop for WindowPointerGuard {
    fn drop(&mut self) {
        unregister_window_internal(self.window_id, Some(self.generation));
    }
}

/// Register `window` under `window_id` for hit-testing, client coordinate conversion, and native
/// `NSWindow` move/end observation.
pub fn register_window(window_id: WindowId, window: &Window) -> Option<WindowPointerGuard> {
    MainThreadMarker::new()?;
    let ns_window = ns_window_from_window(window)?;
    let content_view = ns_view_from_window(window);
    let window_key = Retained::as_ptr(&ns_window) as usize;
    let obj_ptr = Retained::as_ptr(&ns_window).cast::<AnyObject>();
    let size = ns_window.frame().size;
    let generation = COORDINATOR.with(|cell| cell.borrow_mut().next_window_generation());

    let observers = unsafe {
        vec![
            NotificationObserver::register("NSWindowDidMoveNotification", obj_ptr, move |_| {
                handle_window_did_move_notification(window_id);
            }),
            NotificationObserver::register("NSWindowDidResizeNotification", obj_ptr, move |_| {
                handle_window_did_resize_notification(window_id);
            }),
            NotificationObserver::register(
                "NSWindowWillStartLiveResizeNotification",
                obj_ptr,
                move |_| {
                    handle_window_live_resize_state(window_id, true);
                },
            ),
            NotificationObserver::register(
                "NSWindowDidEndLiveResizeNotification",
                obj_ptr,
                move |_| {
                    handle_window_live_resize_state(window_id, false);
                },
            ),
            NotificationObserver::register("NSWindowWillCloseNotification", obj_ptr, move |_| {
                on_ns_window_closed(window_key);
            }),
        ]
    };

    let reg = RegisteredWindow {
        window_id,
        window_key,
        generation,
        ns_window: Weak::from_retained(&ns_window),
        content_view: content_view
            .as_ref()
            .map(Weak::from_retained)
            .unwrap_or_default(),
        in_live_resize: window_in_live_resize(&ns_window),
        last_frame_size: Some((size.width, size.height)),
        observers,
    };

    let replaced = COORDINATOR.with(|cell| cell.borrow_mut().replace_window(reg));
    drop(replaced);

    Some(WindowPointerGuard {
        window_id,
        generation,
        _main_thread: PhantomData,
    })
}

/// Explicitly unregister `window_id`, removing its observers and cancelling any drag or native move
/// owned by it while leaving sibling windows intact.
pub fn unregister_window(window_id: WindowId) {
    unregister_window_internal(window_id, None);
}

fn unregister_window_internal(window_id: WindowId, expected_generation: Option<u64>) {
    let (removed, outcome) = COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        if let Some(generation) = expected_generation
            && coord
                .windows_by_id
                .get(&window_id)
                .is_some_and(|reg| reg.generation != generation)
        {
            return (None, None);
        }
        let removed = coord.remove_window_by_id(window_id);
        let outcome = removed
            .as_ref()
            .map(|_| coord.tracking.on_window_closed(window_id));
        (removed, outcome)
    });
    drop(removed);
    if let Some(outcome) = outcome {
        dispatch_outcome(outcome);
    }
}

/// Called from `macos::unregister_window_key` / `on_gpui_window_closed` when AppKit closes an
/// `NSWindow`, even when `setReleasedWhenClosed: NO` keeps the object alive.
pub(crate) fn on_ns_window_closed(window_key: usize) {
    let (removed, outcome) = COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        let removed = coord.remove_window_by_key(window_key);
        let outcome = removed
            .as_ref()
            .map(|reg| coord.tracking.on_window_closed(reg.window_id));
        (removed, outcome)
    });
    drop(removed);
    if let Some(outcome) = outcome {
        dispatch_outcome(outcome);
    }
}

/// RAII guard for the process-wide native window-move observer callback.
pub struct WindowMoveObserverGuard {
    id: u64,
    _main_thread: PhantomData<Rc<()>>,
}

impl Drop for WindowMoveObserverGuard {
    fn drop(&mut self) {
        let removed = COORDINATOR.with(|cell| {
            let mut coord = cell.borrow_mut();
            if coord
                .window_move_handler
                .as_ref()
                .is_some_and(|(id, _)| *id == self.id)
            {
                coord.window_move_handler.take()
            } else {
                None
            }
        });
        drop(removed);
    }
}

/// Install the callback receiving user-initiated native `NSWindow` move/end/cancel events.
pub fn set_window_move_handler(
    handler: impl Fn(WindowMoveEvent) + 'static,
) -> WindowMoveObserverGuard {
    MainThreadMarker::new().expect("window move handlers must install on the main thread");
    let (id, prev) = COORDINATOR.with(|cell| {
        let mut coord = cell.borrow_mut();
        coord.next_move_handler_id = coord.next_move_handler_id.wrapping_add(1).max(1);
        let id = coord.next_move_handler_id;
        let prev = coord.window_move_handler.replace((id, Rc::new(handler)));
        (id, prev)
    });
    drop(prev);
    WindowMoveObserverGuard {
        id,
        _main_thread: PhantomData,
    }
}

/// RAII guard keeping an app-local drag tracking session alive until released, cancelled, or dropped.
pub struct DragTrackingGuard {
    session_id: u64,
    _main_thread: PhantomData<Rc<()>>,
}

impl DragTrackingGuard {
    pub fn session_id(&self) -> u64 {
        self.session_id
    }
}

impl Drop for DragTrackingGuard {
    fn drop(&mut self) {
        stop_drag_tracking_internal(Some(self.session_id));
    }
}

/// Start app-local mouse/keyboard tracking for a held drag (tab strip reorder/tear-off or
/// cross-window canvas item drag). Does not require macOS global Input Monitoring permission.
pub fn begin_drag_tracking(
    origin_window: WindowId,
    excluded_window: Option<WindowId>,
    handler: impl Fn(PointerEvent) + 'static,
) -> DragTrackingGuard {
    MainThreadMarker::new().expect("drag tracking must start on the main thread");
    let saw_button = is_primary_mouse_button_down();
    let res = COORDINATOR.with(|cell| {
        cell.borrow_mut().tracking.start_drag(
            origin_window,
            excluded_window,
            saw_button,
            Rc::new(handler),
        )
    });
    let move_cancel = res.cancelled_move.and_then(|(window, reason)| {
        COORDINATOR.with(|cell| {
            cell.borrow()
                .window_move_handler
                .as_ref()
                .map(|(_, cb)| (cb.clone(), WindowMoveEvent::Cancelled { window, reason }))
        })
    });
    sync_live_monitors();
    if let Some((prev_handler, reason)) = res.cancelled_drag {
        prev_handler(PointerEvent::Cancelled { reason });
    }
    if let Some((move_handler, ev)) = move_cancel {
        move_handler(ev);
    }
    DragTrackingGuard {
        session_id: res.session_id,
        _main_thread: PhantomData,
    }
}

/// Bridge the active drag session onto a newly spawned tear-off window (or `None` when re-docking)
/// while the primary mouse button remains held. Keeps the same AppKit local event monitor running
/// without interruption so a mouse-up queued during window creation can supply its release point.
pub fn bridge_drag_to_window(dragged_window: Option<WindowId>) -> bool {
    COORDINATOR.with(|cell| cell.borrow_mut().tracking.bridge_drag_to_window(dragged_window))
}

/// Explicitly cancel the active drag tracking session, delivering [`PointerEvent::Cancelled`] once.
pub fn cancel_drag_tracking(reason: CancelReason) {
    let ev = COORDINATOR.with(|cell| cell.borrow_mut().tracking.cancel_drag(reason));
    sync_live_monitors();
    if let Some((handler, ev)) = ev {
        handler(ev);
    }
}

/// Silently stop the active drag tracking session (for example when a press ended as a click).
pub fn stop_drag_tracking() {
    stop_drag_tracking_internal(None);
}

fn stop_drag_tracking_internal(expected_session: Option<u64>) {
    let stopped = COORDINATOR.with(|cell| cell.borrow_mut().tracking.stop_drag(expected_session));
    if let Some(drag) = stopped {
        drop(drag);
        sync_live_monitors();
    }
}

/// Whether an app-local drag tracking session is currently active.
pub fn is_drag_tracking_active() -> bool {
    COORDINATOR.with(|cell| cell.borrow().tracking.is_drag_active())
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::Workspace;
    use std::cell::RefCell;

    fn make_window_ids(count: usize) -> Vec<WindowId> {
        let mut ws: Workspace<()> = Workspace::new();
        (0..count).map(|_| ws.create_window()).collect()
    }

    fn mixed_dpi_displays() -> Vec<DisplayMetrics> {
        // Primary: 1440x900 @ 2.0x Retina (menu bar 25 pt, Dock 70 pt).
        // Right:   1920x1080 @ 1.0x external, bottom-aligned at AppKit (1440, 0) -> global y = -180..900.
        // Left:    2560x1440 @ 1.0x external, AppKit (-2560, -270) -> global y = -270..1170.
        // Above:   1600x900 @ 1.5x scaled display, AppKit (0, 900) -> global y = -900..0.
        let primary_h = 900.0;
        vec![
            DisplayMetrics {
                display_id: Some(gpui_kit::DisplayId::from(1u64)),
                frame: appkit_frame_to_global_top_left(
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)),
                    primary_h,
                ),
                visible: appkit_frame_to_global_top_left(
                    NSRect::new(NSPoint::new(0.0, 70.0), NSSize::new(1440.0, 805.0)),
                    primary_h,
                ),
                backing_scale: 2.0,
            },
            DisplayMetrics {
                display_id: Some(gpui_kit::DisplayId::from(2u64)),
                frame: appkit_frame_to_global_top_left(
                    NSRect::new(NSPoint::new(1440.0, 0.0), NSSize::new(1920.0, 1080.0)),
                    primary_h,
                ),
                visible: appkit_frame_to_global_top_left(
                    NSRect::new(NSPoint::new(1440.0, 0.0), NSSize::new(1920.0, 1055.0)),
                    primary_h,
                ),
                backing_scale: 1.0,
            },
            DisplayMetrics {
                display_id: Some(gpui_kit::DisplayId::from(3u64)),
                frame: appkit_frame_to_global_top_left(
                    NSRect::new(NSPoint::new(-2560.0, -270.0), NSSize::new(2560.0, 1440.0)),
                    primary_h,
                ),
                visible: appkit_frame_to_global_top_left(
                    NSRect::new(NSPoint::new(-2560.0, -270.0), NSSize::new(2560.0, 1415.0)),
                    primary_h,
                ),
                backing_scale: 1.0,
            },
            DisplayMetrics {
                display_id: Some(gpui_kit::DisplayId::from(4u64)),
                frame: appkit_frame_to_global_top_left(
                    NSRect::new(NSPoint::new(0.0, 900.0), NSSize::new(1600.0, 900.0)),
                    primary_h,
                ),
                visible: appkit_frame_to_global_top_left(
                    NSRect::new(NSPoint::new(0.0, 900.0), NSSize::new(1600.0, 875.0)),
                    primary_h,
                ),
                backing_scale: 1.5,
            },
        ]
    }

    #[test]
    fn appkit_bottom_left_and_mixed_dpi_display_boundaries_convert_continuously() {
        let primary_h = 900.0;
        let displays = mixed_dpi_displays();

        // Round-trip across all four displays (primary, right, negative-X left, upper negative-Y).
        for raw in [
            NSPoint::new(0.0, 900.0),      // Primary top-left -> (0, 0)
            NSPoint::new(1439.5, 678.0),   // Just left of 2x/1x seam
            NSPoint::new(1440.5, 678.0),   // Just right of 2x/1x seam
            NSPoint::new(-120.0, -200.0),  // Left display, below primary bottom
            NSPoint::new(400.0, 1780.0),   // Upper display near top
        ] {
            let global = appkit_point_to_global_top_left(raw, primary_h);
            let back = global_top_left_to_appkit_point(global, primary_h);
            assert!((back.x - raw.x).abs() < 1e-3);
            assert!((back.y - raw.y).abs() < 1e-3);
        }

        // Display boundary lookup transitions cleanly from 2.0x primary to 1.0x right external.
        let left_of_seam = appkit_point_to_global_top_left(NSPoint::new(1439.5, 678.0), primary_h);
        let right_of_seam = appkit_point_to_global_top_left(NSPoint::new(1440.5, 678.0), primary_h);
        assert_eq!(left_of_seam, Point::new(1439.5, 222.0));
        assert_eq!(right_of_seam, Point::new(1440.5, 222.0));
        assert_eq!(display_for_global_point(left_of_seam, &displays).unwrap().backing_scale, 2.0);
        assert_eq!(display_for_global_point(right_of_seam, &displays).unwrap().backing_scale, 1.0);

        // Upper boundary seam: AppKit y = 901 (global y = -1) is on the 1.5x display above primary.
        let above_seam = appkit_point_to_global_top_left(NSPoint::new(200.0, 901.0), primary_h);
        let below_seam = appkit_point_to_global_top_left(NSPoint::new(200.0, 899.0), primary_h);
        assert_eq!(display_for_global_point(above_seam, &displays).unwrap().backing_scale, 1.5);
        assert_eq!(display_for_global_point(below_seam, &displays).unwrap().backing_scale, 2.0);

        // Window straddling the 2.0x / 1.0x boundary converts continuously with zero jump.
        let straddle_appkit = NSRect::new(NSPoint::new(1140.0, 200.0), NSSize::new(600.0, 500.0));
        let straddle_global = appkit_frame_to_global_top_left(straddle_appkit, primary_h);
        assert_eq!(
            global_top_left_rect_to_appkit(straddle_global, primary_h),
            straddle_appkit
        );
        let c_left = appkit_screen_point_to_client(NSPoint::new(1439.5, 678.0), straddle_appkit);
        let c_right = appkit_screen_point_to_client(NSPoint::new(1440.5, 678.0), straddle_appkit);
        assert_eq!(c_left, Point::new(299.5, 22.0));
        assert_eq!(c_right, Point::new(300.5, 22.0));
        assert_eq!(global_top_left_to_client(left_of_seam, straddle_global), c_left);
        assert_eq!(global_top_left_to_client(right_of_seam, straddle_global), c_right);

        // Flipped vs standard AppKit NSView conversion + backing-pixel scaling.
        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0));
        assert_eq!(
            view_point_to_client(NSPoint::new(120.0, 578.0), bounds, false),
            Point::new(120.0, 22.0)
        );
        assert_eq!(
            view_point_to_client(NSPoint::new(120.0, 22.0), bounds, true),
            Point::new(120.0, 22.0)
        );
        assert_eq!(
            logical_to_backing_pixels(Point::new(150.0, 22.0), 2.0),
            Point::new(300.0, 44.0)
        );
        assert_eq!(
            backing_pixels_to_logical(Point::new(300.0, 44.0), 2.0),
            Point::new(150.0, 22.0)
        );
        assert_eq!(
            backing_pixels_to_logical(Point::new(150.0, 22.0), 0.0),
            Point::new(150.0, 22.0)
        );
    }

    #[test]
    fn tear_off_bounds_and_floating_follow_respect_mixed_dpi_displays() {
        let displays = mixed_dpi_displays();

        // Tearing off near the top of the right 1.0x monitor (global y = -180, menu bar ends at -155)
        // clamps the window cleanly below that display's menu bar and targets display 2.
        let (bounds, disp) = tear_off_bounds_at_pointer(
            Point::new(1800.0, -170.0),
            Point::new(100.0, 22.0),
            [1000.0, 700.0],
            &displays,
        );
        assert_eq!(disp, Some(gpui_kit::DisplayId::from(2u64)));
        assert_eq!(bounds.x, 1700.0);
        assert_eq!(bounds.y, -155.0);
        assert_eq!(bounds.width, 1000.0);
        assert_eq!(bounds.height, 700.0);

        // Continuous floating follow can straddle the primary/right boundary horizontally while
        // still respecting the cursor display's menu bar.
        let origin = floating_origin_for_pointer(
            Point::new(1460.0, -170.0),
            Point::new(100.0, 22.0),
            &displays,
        );
        assert_eq!(origin, Point::new(1360.0, -155.0));
    }

    #[test]
    fn z_order_hit_test_excludes_dragged_window_and_respects_foreign_occlusion() {
        let ids = make_window_ids(3);
        let (w_drag, w_back_a, w_back_b) = (ids[0], ids[1], ids[2]);

        let dragged = WindowHitTarget {
            window_id: w_drag,
            window_number: 101,
            frame: DisplayRect { x: 1400.0, y: 0.0, width: 800.0, height: 600.0 },
            content_frame: DisplayRect { x: 1400.0, y: 0.0, width: 800.0, height: 600.0 },
            backing_scale: 1.0,
            visible: true,
            miniaturized: false,
        };
        let back_a = WindowHitTarget {
            window_id: w_back_a,
            window_number: 102,
            frame: DisplayRect { x: 1500.0, y: 10.0, width: 900.0, height: 700.0 },
            content_frame: DisplayRect { x: 1500.0, y: 38.0, width: 900.0, height: 672.0 },
            backing_scale: 1.0,
            visible: true,
            miniaturized: false,
        };
        let back_b = WindowHitTarget {
            window_id: w_back_b,
            window_number: 103,
            frame: DisplayRect { x: 100.0, y: 50.0, width: 900.0, height: 700.0 },
            content_frame: DisplayRect { x: 100.0, y: 50.0, width: 900.0, height: 700.0 },
            backing_scale: 2.0,
            visible: true,
            miniaturized: false,
        };

        // Dragged window is on top; excluding it hits `back_a` directly underneath with content-local coords.
        let ordered = vec![
            ZOrderWindow::Registered(dragged),
            ZOrderWindow::Registered(back_a),
            ZOrderWindow::Registered(back_b),
        ];
        let hit = hit_test_z_order(Point::new(1650.0, 60.0), &ordered, Some(w_drag))
            .expect("should hit back_a beneath dragged window");
        assert_eq!(hit.window_id, w_back_a);
        assert_eq!(hit.client, Point::new(150.0, 22.0));
        assert_eq!(hit.backing_scale, 1.0);

        // Without exclusion, `dragged` itself is hit.
        let self_hit = hit_test_z_order(Point::new(1650.0, 60.0), &ordered, None).unwrap();
        assert_eq!(self_hit.window_id, w_drag);

        // Foreign app (or modal sheet) between `dragged` and `back_a` occludes `back_a`.
        let occluded = vec![
            ZOrderWindow::Registered(dragged),
            ZOrderWindow::Foreign {
                frame: DisplayRect { x: 1450.0, y: 0.0, width: 600.0, height: 500.0 },
            },
            ZOrderWindow::Registered(back_a),
        ];
        assert_eq!(
            hit_test_z_order(Point::new(1650.0, 60.0), &occluded, Some(w_drag)),
            None
        );

        // Miniaturized or hidden front window is skipped in favor of visible sibling behind it.
        let hidden_front = vec![
            ZOrderWindow::Registered(WindowHitTarget { miniaturized: true, ..back_a }),
            ZOrderWindow::Registered(WindowHitTarget { frame: back_a.frame, content_frame: back_a.frame, ..back_b }),
        ];
        let hit_under = hit_test_z_order(Point::new(1650.0, 60.0), &hidden_front, Some(w_drag)).unwrap();
        assert_eq!(hit_under.window_id, w_back_b);
        assert_eq!(hit_under.backing_scale, 2.0);
    }

    #[test]
    fn drag_tracking_bridges_across_tear_off_and_cancels_once_on_escape_or_capture_loss() {
        let ids = make_window_ids(3);
        let (win_origin, win_floating, win_target) = (ids[0], ids[1], ids[2]);
        let events: Rc<RefCell<Vec<PointerEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = {
            let events = events.clone();
            Rc::new(move |ev| events.borrow_mut().push(ev))
        };

        let mut core = TrackingCore::default();
        let started = core.start_drag(win_origin, None, true, sink);
        assert!(started.cancelled_drag.is_none());
        assert!(core.is_drag_active());
        assert_eq!(core.drag_excluded_window(), None);

        // 1. Drag inside origin window before tear-off.
        let s1 = PointerSample {
            screen: Point::new(200.0, 22.0),
            display_scale: 2.0,
            target: Some(WindowHit {
                window_id: win_origin,
                client: Point::new(100.0, 22.0),
                backing_scale: 2.0,
                window_frame: DisplayRect { x: 100.0, y: 0.0, width: 900.0, height: 700.0 },
            }),
        };
        let (cb, ev) = core.on_mouse_dragged(s1, true).unwrap();
        cb(ev);

        // 2. Spawn tear-off window mid-drag while button stays down: bridge keeps session live.
        assert!(core.bridge_drag_to_window(Some(win_floating)));
        assert_eq!(core.drag_excluded_window(), Some(win_floating));
        assert!(core.is_drag_active());

        // Closing the origin window after tear-off must NOT cancel the floating drag.
        let origin_closed = core.on_window_closed(win_origin);
        assert!(origin_closed.drag_event.is_none());
        assert!(core.is_drag_active());

        // 3. Continue dragging over target window on secondary monitor, then release once.
        let s2 = PointerSample {
            screen: Point::new(1650.0, 22.0),
            display_scale: 1.0,
            target: Some(WindowHit {
                window_id: win_target,
                client: Point::new(150.0, 22.0),
                backing_scale: 1.0,
                window_frame: DisplayRect { x: 1500.0, y: 0.0, width: 900.0, height: 700.0 },
            }),
        };
        let (cb, ev) = core.on_mouse_dragged(s2, true).unwrap();
        cb(ev);

        let released = core.on_mouse_up(|excl| {
            assert_eq!(excl, Some(win_floating));
            s2
        }, |_| None);
        let (cb, ev) = released.drag_event.unwrap();
        cb(ev);
        assert!(!core.is_drag_active());
        // Duplicate release or Escape after terminal release emits nothing and passes Escape through.
        assert!(core.on_mouse_up(|_| s2, |_| None).drag_event.is_none());
        let (disp, esc_after) = core.on_escape();
        assert_eq!(disp, EventDisposition::PassThrough);
        assert!(esc_after.drag_event.is_none());

        assert_eq!(
            *events.borrow(),
            vec![
                PointerEvent::Dragged(s1),
                PointerEvent::Dragged(s2),
                PointerEvent::Released(s2),
            ]
        );

        // 4. Escape cancels an active drag once and consumes the Escape event.
        events.borrow_mut().clear();
        let sink2 = {
            let events = events.clone();
            Rc::new(move |ev| events.borrow_mut().push(ev))
        };
        core.start_drag(win_origin, Some(win_floating), true, sink2);
        let (disp, esc) = core.on_escape();
        assert_eq!(disp, EventDisposition::Consume);
        let (cb, ev) = esc.drag_event.unwrap();
        cb(ev);
        assert_eq!(
            *events.borrow(),
            vec![PointerEvent::Cancelled { reason: CancelReason::Escape }]
        );

        // 5. App deactivation and closing the floating window cancel the drag.
        events.borrow_mut().clear();
        let sink3 = {
            let events = events.clone();
            Rc::new(move |ev| events.borrow_mut().push(ev))
        };
        core.start_drag(win_origin, None, true, sink3);
        let (cb, ev) = core.on_capture_lost().drag_event.unwrap();
        cb(ev);
        assert_eq!(
            *events.borrow(),
            vec![PointerEvent::Cancelled { reason: CancelReason::CaptureLost }]
        );

        events.borrow_mut().clear();
        let sink4 = {
            let events = events.clone();
            Rc::new(move |ev| events.borrow_mut().push(ev))
        };
        core.start_drag(win_origin, Some(win_floating), true, sink4);
        let destroyed = core.on_window_closed(win_floating);
        let (cb, ev) = destroyed.drag_event.unwrap();
        cb(ev);
        assert_eq!(
            *events.borrow(),
            vec![PointerEvent::Cancelled { reason: CancelReason::WindowDestroyed }]
        );
    }

    #[test]
    fn mouse_events_use_their_recorded_location() {
        use objc2_app_kit::NSEventModifierFlags;

        let ids = make_window_ids(2);
        let primary_height = 900.0;
        let window = |window_id, window_number, x, backing_scale| {
            let frame = DisplayRect {
                x,
                y: 100.0,
                width: 400.0,
                height: 400.0,
            };
            ZOrderWindow::Registered(WindowHitTarget {
                window_id,
                window_number,
                frame,
                content_frame: frame,
                backing_scale,
                visible: true,
                miniaturized: false,
            })
        };
        let windows = [window(ids[0], 1, 1500.0, 1.0), window(ids[1], 2, 100.0, 2.0)];
        // The cursor has since moved over the other display; each queued event still targets A.
        assert_eq!(
            hit_test_z_order(Point::new(200.0, 120.0), &windows, None)
                .unwrap()
                .window_id,
            ids[1]
        );
        for kind in [NSEventType::LeftMouseDragged, NSEventType::LeftMouseUp] {
            let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind, NSPoint::new(60.0, 375.0), NSEventModifierFlags::empty(), 0.0, 0, None, 0, 1, 0.0,
            ).unwrap();
            let screen = mouse_event_screen_pointer(&event, primary_height, |point| {
                NSPoint::new(point.x + 1500.0, point.y + 400.0)
            });
            let hit = hit_test_z_order(screen, &windows, None).unwrap();
            assert_eq!(hit.window_id, ids[0]);
            assert_eq!(hit.client, Point::new(60.0, 25.0));
        }
    }

    #[test]
    fn swallowed_mouse_up_releases_once_in_either_observation_order() {
        let window = make_window_ids(1)[0];
        let sample = PointerSample {
            screen: Point::new(30.0, 50.0),
            ..empty_pointer_sample()
        };
        for mouse_moved_first in [true, false] {
            let mut core = TrackingCore::default();
            core.start_drag(window, None, true, Rc::new(|_| {}));
            let mut observe = |mouse_moved| {
                let outcome = if mouse_moved {
                    core.on_observed_button_up(|_| sample, |_| None)
                        .unwrap_or_default()
                } else {
                    core.on_timer_tick(true, false, |_| sample, |_| None)
                };
                outcome.drag_event.map(|(_, event)| event)
            };
            assert_eq!(
                observe(mouse_moved_first),
                Some(PointerEvent::Released(sample))
            );
            assert_eq!(observe(!mouse_moved_first), None);
            assert!(core.on_mouse_up(|_| sample, |_| None).drag_event.is_none());
        }
    }

    #[test]
    fn native_window_move_filters_resize_and_programmatic_moves_and_ends_on_button_up() {
        let ids = make_window_ids(2);
        let (w_move, w_other) = (ids[0], ids[1]);
        let mut core = TrackingCore::default();
        let frame = DisplayRect { x: 400.0, y: 120.0, width: 800.0, height: 600.0 };
        let sample = PointerSample {
            screen: Point::new(520.0, 140.0),
            display_scale: 2.0,
            target: Some(WindowHit {
                window_id: w_other,
                client: Point::new(120.0, 20.0),
                backing_scale: 2.0,
                window_frame: DisplayRect { x: 400.0, y: 120.0, width: 900.0, height: 700.0 },
            }),
        };

        // Suppressed (programmatic), live resize, size-changed zoom/Snap, or button-up moves are ignored.
        assert!(core.on_native_window_moved(w_move, true, false, false, true, frame, sample).is_none());
        assert!(core.on_native_window_moved(w_move, false, true, false, true, frame, sample).is_none());
        assert!(core.on_native_window_moved(w_move, false, false, true, true, frame, sample).is_none());
        assert!(core.on_native_window_moved(w_move, false, false, false, false, frame, sample).is_none());
        assert!(!core.needs_live_monitors());

        // Real user-initiated titlebar drag emits Moved and activates end-detection monitoring.
        let ev = core
            .on_native_window_moved(w_move, false, false, false, true, frame, sample)
            .expect("genuine titlebar drag emits Moved");
        assert_eq!(ev, WindowMoveEvent::Moved { window: w_move, window_frame: frame, sample });
        assert!(core.needs_live_monitors());

        // When `performWindowDragWithEvent:` swallows `LeftMouseUp`, the timer detects button-up
        // and emits `Ended` exactly once.
        let ended = core.on_timer_tick(true, false, |_| sample, |id| {
            assert_eq!(id, w_move);
            Some((frame, sample))
        });
        assert_eq!(
            ended.move_event,
            Some(WindowMoveEvent::Ended { window: w_move, window_frame: frame, sample })
        );
        assert!(!core.needs_live_monitors());
        assert!(core.on_timer_tick(true, false, |_| sample, |_| Some((frame, sample))).move_event.is_none());
    }

    #[test]
    fn escape_suppresses_native_move_until_button_up_or_fresh_press() {
        let window = make_window_ids(1)[0];
        let frame = DisplayRect {
            x: 0.0,
            y: 0.0,
            width: 900.0,
            height: 700.0,
        };
        let sample = empty_pointer_sample();
        let moved = |core: &mut TrackingCore| {
            core.on_native_window_moved(window, false, false, false, true, frame, sample)
        };
        for restart in [
            NSEventType::LeftMouseUp,
            NSEventType::LeftMouseDown,
            NSEventType::MouseMoved,
        ] {
            let mut core = TrackingCore::default();
            assert!(matches!(moved(&mut core), Some(WindowMoveEvent::Moved { .. })));
            let (disposition, cancelled) = core.on_escape();
            assert_eq!(disposition, EventDisposition::Consume);
            assert_eq!(
                cancelled.move_event,
                Some(WindowMoveEvent::Cancelled {
                    window,
                    reason: CancelReason::Escape,
                })
            );
            assert!(core.needs_live_monitors());
            assert!(moved(&mut core).is_none());
            assert!(core.on_timer_tick(true, true, |_| sample, |_| Some((frame, sample))).move_event.is_none());

            match restart {
                NSEventType::LeftMouseUp => assert!(core.on_mouse_up(|_| sample, |_| Some((frame, sample))).move_event.is_none()),
                NSEventType::LeftMouseDown => core.on_mouse_down(),
                _ => assert!(core.on_observed_button_up(|_| sample, |_| Some((frame, sample))).unwrap().move_event.is_none()),
            }
            assert!(!core.needs_live_monitors());
            assert!(matches!(moved(&mut core), Some(WindowMoveEvent::Moved { .. })));
        }
    }

    #[test]
    fn external_drag_hook_stays_registered_across_pointer_tracking_state_changes() {
        use super::super::drag::DragHookGuard;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        unsafe extern "C" {
            fn gpui_macos_has_external_drag_hooks_for_window(window: *mut AnyObject) -> bool;
        }

        // This test exercises hook lifetime. Finder delivery with AppKit monitors requires macOS QA.
        let win_obj: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
        let win_ptr = Retained::as_ptr(&win_obj).cast_mut();
        let drag_guard = DragHookGuard::install_for_window_key(
            win_ptr as usize,
            Arc::new(AtomicBool::new(true)),
            |_| {},
        );
        unsafe {
            assert!(gpui_macos_has_external_drag_hooks_for_window(win_ptr));
        }

        let ids = make_window_ids(2);
        let received = Rc::new(RefCell::new(Vec::new()));
        let recv_cb = received.clone();
        COORDINATOR.with(|cell| {
            cell.borrow_mut().tracking.start_drag(
                ids[0], None, false, Rc::new(move |ev| recv_cb.borrow_mut().push(ev)),
            );
        });
        assert!(is_drag_tracking_active());
        assert!(bridge_drag_to_window(Some(ids[1])));
        cancel_drag_tracking(CancelReason::Escape);
        assert!(!is_drag_tracking_active());
        assert_eq!(
            *received.borrow(),
            vec![PointerEvent::Cancelled { reason: CancelReason::Escape }]
        );
        unsafe {
            assert!(
                gpui_macos_has_external_drag_hooks_for_window(win_ptr),
                "tab pointer tracking must leave OS external drag hooks intact"
            );
        }
        drop(drag_guard);
        assert!(!unsafe { gpui_macos_has_external_drag_hooks_for_window(win_ptr) });
    }

    #[test]
    fn tear_off_window_bounds_converts_into_display_local_gpui_bounds_across_displays() {
        let displays = mixed_dpi_displays();

        // Right 1.0x display (global frame origin (1440, -180), visible y = -155).
        let (wb, disp) = tear_off_window_bounds(
            Point::new(1800.0, -170.0),
            Point::new(100.0, 22.0),
            [1000.0, 700.0],
            &displays,
        );
        assert_eq!(disp, Some(gpui_kit::DisplayId::from(2u64)));
        match wb {
            gpui_kit::WindowBounds::Windowed(b) => {
                assert_eq!(f32::from(b.origin.x), 260.0); // 1700 - 1440
                assert_eq!(f32::from(b.origin.y), 25.0);  // -155 - (-180)
                assert_eq!(f32::from(b.size.width), 1000.0);
                assert_eq!(f32::from(b.size.height), 700.0);
            }
            other => panic!("expected Windowed, got {other:?}"),
        }

        // Left negative-X 1.0x display (global frame origin (-2560, -270), visible y = -245).
        let (wb_left, disp_left) = tear_off_window_bounds(
            Point::new(-2000.0, 100.0),
            Point::new(80.0, 20.0),
            [900.0, 600.0],
            &displays,
        );
        assert_eq!(disp_left, Some(gpui_kit::DisplayId::from(3u64)));
        match wb_left {
            gpui_kit::WindowBounds::Windowed(b) => {
                assert_eq!(f32::from(b.origin.x), 480.0); // -2080 - (-2560)
                assert_eq!(f32::from(b.origin.y), 350.0); // 80 - (-270)
                assert_eq!(f32::from(b.size.width), 900.0);
                assert_eq!(f32::from(b.size.height), 600.0);
            }
            other => panic!("expected Windowed, got {other:?}"),
        }
    }

    #[test]
    fn mixed_dpi_tear_off_and_dock_pipeline_feeds_workspace_tab_drag() {
        use crate::workspace::TabSlot;
        use crate::workspace::drag::{DragEffect, DropTarget, PointerFrame, Rect, StripLayout, TabBounds, TabDrag};

        let primary_h = 900.0;
        let mut ws: Workspace<()> = Workspace::new();
        let win_a = ws.create_window();
        let tab_a1 = ws.add_tab(win_a, TabSlot::Home).unwrap();
        let tab_a2 = ws.add_tab(win_a, TabSlot::Home).unwrap();
        let win_float = ws.create_window();
        let win_b = ws.create_window();
        let tab_b1 = ws.add_tab(win_b, TabSlot::Home).unwrap();

        // Window A on primary 2.0x Retina display: AppKit (100, 150, 900, 700) -> global (100, 50, 900, 700).
        let frame_a = appkit_frame_to_global_top_left(
            NSRect::new(NSPoint::new(100.0, 150.0), NSSize::new(900.0, 700.0)),
            primary_h,
        );
        // Window B on right 1.0x external display: AppKit (1500, 100, 900, 700) -> global (1500, 100, 900, 700).
        let frame_b = appkit_frame_to_global_top_left(
            NSRect::new(NSPoint::new(1500.0, 100.0), NSSize::new(900.0, 700.0)),
            primary_h,
        );
        let strip_a = StripLayout::new(
            win_a,
            Rect::new(0.0, 0.0, 900.0, 44.0),
            vec![
                TabBounds::new(tab_a1, Rect::new(0.0, 0.0, 150.0, 44.0)),
                TabBounds::new(tab_a2, Rect::new(150.0, 0.0, 150.0, 44.0)),
            ],
        );
        let strip_b = StripLayout::new(
            win_b,
            Rect::new(0.0, 0.0, 900.0, 44.0),
            vec![TabBounds::new(tab_b1, Rect::new(0.0, 0.0, 150.0, 44.0))],
        );

        // Press tab_a2 at AppKit (320, 828) -> global (320, 72) -> Window A client (220, 22).
        let press_screen = appkit_point_to_global_top_left(NSPoint::new(320.0, 828.0), primary_h);
        let mut drag = TabDrag::press(tab_a2, &strip_a, 1, press_screen);

        // Tear off 60 pt below Window A's strip: AppKit (320, 746) -> global (320, 154) -> client (220, 104).
        let tear_screen = appkit_point_to_global_top_left(NSPoint::new(320.0, 746.0), primary_h);
        let tear_docked = global_top_left_to_client(tear_screen, frame_a);
        let tear_effects = drag.moved(&PointerFrame::new(
            tear_screen,
            Some((&strip_a, tear_docked)),
            Some(tear_docked),
        ));
        assert_eq!(tear_effects, [DragEffect::Armed, DragEffect::TearOff { at: tear_screen }]);

        // Drag floating window across the 2.0x -> 1.0x boundary directly over Window B's strip:
        // AppKit (1690, 778) -> global (1690, 122) -> Window B client (190, 22) (past tab_b1 midpoint 75 -> slot 1).
        let dock_screen = appkit_point_to_global_top_left(NSPoint::new(1690.0, 778.0), primary_h);
        let z_stack = vec![
            ZOrderWindow::Registered(WindowHitTarget {
                window_id: win_float,
                window_number: 201,
                frame: DisplayRect { x: 1610.0, y: 100.0, width: 900.0, height: 700.0 },
                content_frame: DisplayRect { x: 1610.0, y: 100.0, width: 900.0, height: 700.0 },
                backing_scale: 1.0,
                visible: true,
                miniaturized: false,
            }),
            ZOrderWindow::Registered(WindowHitTarget {
                window_id: win_b,
                window_number: 202,
                frame: frame_b,
                content_frame: frame_b,
                backing_scale: 1.0,
                visible: true,
                miniaturized: false,
            }),
            ZOrderWindow::Registered(WindowHitTarget {
                window_id: win_a,
                window_number: 203,
                frame: frame_a,
                content_frame: frame_a,
                backing_scale: 2.0,
                visible: true,
                miniaturized: false,
            }),
        ];
        let hit = hit_test_z_order(dock_screen, &z_stack, Some(win_float)).unwrap();
        assert_eq!(hit.window_id, win_b);
        assert_eq!(hit.client, Point::new(190.0, 22.0));
        assert_eq!(hit.backing_scale, 1.0);

        let dock_frame = PointerFrame::new(dock_screen, Some((&strip_b, hit.client)), None);
        assert_eq!(
            drag.moved(&dock_frame),
            [DragEffect::Insertion { window: win_b, slot: 1 }]
        );
        assert_eq!(
            drag.release(&dock_frame),
            [DragEffect::Drop { target: DropTarget::Strip { window: win_b, slot: 1 } }]
        );
    }

    #[test]
    fn reentrant_coordinator_calls_inside_callbacks_do_not_panic() {
        let ids = make_window_ids(2);
        let (origin, floating) = (ids[0], ids[1]);
        let reentered = Rc::new(RefCell::new(false));
        let reentered_cb = reentered.clone();
        let callback = move |ev| {
            if matches!(ev, PointerEvent::Cancelled { .. }) {
                // Re-enter coordinator state queries and stop/bridge calls from inside the callback.
                assert!(!is_drag_tracking_active());
                assert!(!bridge_drag_to_window(Some(floating)));
                stop_drag_tracking();
                *reentered_cb.borrow_mut() = true;
            }
        };
        COORDINATOR.with(|cell| {
            cell.borrow_mut().tracking.start_drag(origin, None, false, Rc::new(callback));
        });
        cancel_drag_tracking(CancelReason::Escape);
        assert!(*reentered.borrow());
    }

    #[test]
    fn stopping_tracking_drops_callback_after_releasing_coordinator_borrow() {
        let window = make_window_ids(1)[0];
        for from_guard in [false, true] {
            let session_id = COORDINATOR.with(|cell| {
                let mut coord = cell.borrow_mut();
                coord.window_move_handler = Some((1, Rc::new(|_| {})));
                let guard = WindowMoveObserverGuard { id: 1, _main_thread: PhantomData };
                coord.tracking.start_drag(window, None, false, Rc::new(move |_| {
                    // The callback owns the only guard for the move handler.
                    let _guard = &guard;
                })).session_id
            });
            if from_guard {
                drop(DragTrackingGuard { session_id, _main_thread: PhantomData });
            } else {
                stop_drag_tracking();
            }
            COORDINATOR.with(|cell| {
                let coord = cell.borrow();
                assert!(coord.window_move_handler.is_none());
                assert!(!coord.tracking.is_drag_active());
            });
        }
    }

    #[test]
    fn stale_window_guard_preserves_replacement_and_active_drag() {
        let window_id = make_window_ids(1)[0];
        let register = || {
            let generation = COORDINATOR.with(|cell| {
                let mut coord = cell.borrow_mut();
                let generation = coord.next_window_generation();
                coord.replace_window(RegisteredWindow {
                    window_id,
                    window_key: 1,
                    generation,
                    ns_window: Weak::default(),
                    content_view: Weak::default(),
                    in_live_resize: false,
                    last_frame_size: None,
                    observers: Vec::new(),
                });
                generation
            });
            WindowPointerGuard { window_id, generation, _main_thread: PhantomData }
        };
        let mut guard = register();
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        COORDINATOR.with(|cell| {
            cell.borrow_mut().tracking.start_drag(window_id, None, false, Rc::new(move |event| {
                sink.borrow_mut().push(event);
            }));
        });

        let old_generation = guard.generation;
        guard = register();
        assert_ne!(guard.generation, old_generation);
        assert!(is_drag_tracking_active());
        assert!(events.borrow().is_empty());

        drop(guard);
        assert!(!is_drag_tracking_active());
        assert_eq!(*events.borrow(), [PointerEvent::Cancelled { reason: CancelReason::WindowDestroyed }]);
    }

    #[test]
    fn pointer_guards_are_thread_bound_and_tracking_rejects_worker_threads() {
        // Ambiguous inference if the guard implements the specified auto trait.
        macro_rules! assert_not_implemented {
            ($guard:ty, $auto_trait:ident) => {{
                trait AmbiguousIfImplemented<A> { fn check() {} }
                impl<T: ?Sized> AmbiguousIfImplemented<()> for T {}
                impl<T: ?Sized + $auto_trait> AmbiguousIfImplemented<u8> for T {}
                let _ = <$guard as AmbiguousIfImplemented<_>>::check;
            }};
        }
        assert_not_implemented!(WindowPointerGuard, Send);
        assert_not_implemented!(WindowPointerGuard, Sync);
        assert_not_implemented!(WindowMoveObserverGuard, Send);
        assert_not_implemented!(WindowMoveObserverGuard, Sync);
        assert_not_implemented!(DragTrackingGuard, Send);
        assert_not_implemented!(DragTrackingGuard, Sync);

        std::thread::spawn(|| {
            let window = make_window_ids(1)[0];
            assert!(std::panic::catch_unwind(|| begin_drag_tracking(window, None, |_| {})).is_err());
            assert!(!is_drag_tracking_active());
            assert!(std::panic::catch_unwind(|| set_window_move_handler(|_| {})).is_err());
        }).join().unwrap();
    }
}
