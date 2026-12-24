//! Cross-board item drag: canvas gesture hand-off, 350 ms tab hover and strict copy commit.
//!
//! Architecture:
//! - **Pure state machine** ([`ItemDragMachine`], [`should_claim_drag`], [`classify_probe`]):
//!   tracks cross-board drag hand-off from `State::Move` or `State::DragCopyOnly`, drives the
//!   shared 350 ms [`TabHover`] deadline, produces visual copy/reject feedback and guarantees
//!   single-use release/cancel semantics. Unit-tested deterministically with a fake clock.
//! - **Runtime coordinator** ([`ItemDragRouter`] GPUI global): bridges live canvas pointer events
//!   and desktop window hit-testing into `ItemDragMachine`, cancels the source board's uncommitted
//!   move preview on hand-off, hydrates/activates hovered tabs after 350 ms, drains explicit
//!   `DesktopWorkspace::take_tab_transfers()` menu commands, and commits every copy all-or-nothing
//!   through `services::transfer` + `DeliveryHub` + `DropOrder`.

use crate::device::DesktopDevice;
use crate::open_routing;
use crate::services::delivery::{
    self, BackgroundEffect, DeliveryFollowUp, DeliveryHub, DeliveryResult, RoutedEffects, SEND_GAP,
    SessionEvent, SessionStamp,
};
use crate::services::transfer::{
    self, PreparedTransfer, TransferCommit, TransferCoordinator, TransferFailure, TransferRequest,
    TransferSource, TransferTarget,
};
use crate::session::{BoardSession, OrderedDrop};
use crate::shell::tab_strip::{self, StripHit};
use crate::window_host::{self, DesktopWorkspace, TabTransfer};
use crate::workspace::drag::{CancelReason, Point, Rect, StripLayout, TabBounds, TabHover};
use crate::workspace::library::LibraryCoordinator;
use crate::workspace::{TabId, WindowId};
use crate::{MODAL_PANELS, Studio, col, ui_view};
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, Context, Entity, Global, MouseButton, MouseMoveEvent,
    MouseUpEvent, Window, div, prelude::*, px, svg,
};
use ref_core::gesture::ItemDragInfo;
use ref_core::i18n::{tr, trf};
use ref_core::ops::transfer::{self as core_transfer, Snapshot};
use ref_core::{Device as _, Event, theme};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Mouse travel (logical points) before a press can cross into a cross-board item drag.
const CLAIM_SLOP_PX: f64 = 3.0;
/// Poll interval from an eligible canvas press through drag completion.
const DRAG_POLL_INTERVAL: Duration = Duration::from_millis(16);
/// Give an in-flight native release two more poll intervals to arrive.
const NATIVE_RELEASE_GRACE: Duration = Duration::from_millis(32);
/// Discard a release that the coordinator could not service in time.
const RELEASE_TIMEOUT: Duration = Duration::from_millis(300);
/// Maximum number of `"Copy to {board}"` rows visible at once before the target list scrolls.
const MAX_VISIBLE_COPY_TARGETS: usize = 6;
/// Fallback window dimensions when computing placement for an unmounted background-hydrated target
/// whose owning window cannot be queried (e.g. headless tests).
const DEFAULT_UNMOUNTED_WINDOW_SIZE: [f32; 2] = [1280.0, 800.0];

// ---------------------------------------------------------------------------
// Pure cross-board item drag state machine (deterministic, unit-tested)
// ---------------------------------------------------------------------------

/// Why a drop onto a candidate target surface is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RejectReason {
    Home,
    Modal,
    Unauthorized,
    ReadOnly,
    NotABoard,
    StripChrome,
}

/// Classification of the active tab's canvas inside a hovered MiRef window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CanvasStatus {
    /// Editable board distinct from the source board, no modal covering it.
    Editable,
    /// The same board/tab the drag originated from (cancels quietly on release).
    SameBoard,
    /// Home / library screen.
    Home,
    /// A modal dialog, popover menu or slideshow covers the canvas.
    Modal,
    /// Board is waiting for access or not visible.
    Unauthorized,
    /// Board is read-only viewer or foreign-locked (`!core.accepts_drop()`).
    ReadOnly,
    /// Tab is lazy, opening or failed (no live board).
    NotABoard,
}

impl CanvasStatus {
    fn reject_reason(self) -> Option<RejectReason> {
        match self {
            Self::Home => Some(RejectReason::Home),
            Self::Modal => Some(RejectReason::Modal),
            Self::Unauthorized => Some(RejectReason::Unauthorized),
            Self::ReadOnly => Some(RejectReason::ReadOnly),
            Self::NotABoard => Some(RejectReason::NotABoard),
            Self::Editable | Self::SameBoard => None,
        }
    }
}

/// What lies directly beneath the pointer in MiRef's windows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TargetProbe {
    /// Outside every MiRef window or occluded by another application's window.
    Outside,
    /// Over a window's tab strip chrome (not a tab: blank gap, `+`, lead spacer, background).
    StripChrome { window: WindowId },
    /// Over a specific tab in a window's tab strip.
    StripTab {
        window: WindowId,
        tab: TabId,
        /// `true` when this tab is already the window's active, hydrated live tab.
        is_active_live: bool,
    },
    /// Over a window's canvas area below its tab strip.
    Canvas {
        window: WindowId,
        tab: TabId,
        client: [f32; 2],
        status: CanvasStatus,
    },
}

/// Immutable source metadata captured at the moment a canvas drag is claimed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClaimedMeta {
    pub(crate) source_window: WindowId,
    pub(crate) source_tab: TabId,
    pub(crate) source_board: Option<String>,
    pub(crate) grab_screen: [f64; 2],
    pub(crate) item_count: usize,
}

/// Visual feedback painted on the hovered target window while a cross-board drag is held.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum ItemDragFeedback {
    #[default]
    None,
    /// Pointer is over an editable target canvas ready to accept the copy.
    CopyHere {
        window: WindowId,
        tab: TabId,
        client: [f32; 2],
        count: usize,
    },
    /// Pointer is over a non-editable / blocked target surface.
    Rejected {
        window: WindowId,
        tab: TabId,
        client: [f32; 2],
        reason: RejectReason,
    },
    /// Pointer is hovering an inactive or lazy tab awaiting the 350 ms activation timer.
    HoveringTab {
        window: WindowId,
        tab: TabId,
    },
}

/// Decisions emitted by [`ItemDragMachine`] for the GPUI shell to execute in order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ItemDragEffect {
    /// The 350 ms tab-hover deadline elapsed: hydrate (if lazy) and activate `tab` in `window`.
    ActivateTab { window: WindowId, tab: TabId },
    /// Pointer released over an editable target canvas: commit the strict copy once.
    CommitDrop {
        target_window: WindowId,
        target_tab: TabId,
        client: [f32; 2],
    },
    /// Drag ended without copying (Escape, capture loss, destroyed window, or rejected target).
    Cancel {
        reason: CancelReason,
        reject: Option<RejectReason>,
    },
}

/// Decide whether an active core item drag (`State::Move` or `State::DragCopyOnly`) should be
/// handed off from same-board canvas dragging to a cross-board copy drag.
///
/// Leaves same-board moves, clicks within slop and non-item gestures untouched.
pub(crate) fn should_claim_drag(
    source_window: WindowId,
    drag_info: ItemDragInfo,
    current_client: [f32; 2],
    probe: &TargetProbe,
) -> bool {
    let moved_px = (f64::from(current_client[0]) - drag_info.start_screen[0])
        .hypot(f64::from(current_client[1]) - drag_info.start_screen[1]);
    if !drag_info.past_slop && moved_px <= CLAIM_SLOP_PX {
        return false;
    }
    match *probe {
        TargetProbe::StripTab { .. } | TargetProbe::StripChrome { .. } => true,
        TargetProbe::Canvas { window, .. } => window != source_window,
        TargetProbe::Outside => false,
    }
}

/// Classify a window-logical pointer point against the window's published strip hit rectangles and
/// active tab canvas status.
///
/// `strip_top` is the height of the tab-strip band while the strip is visible (`0.0` when the window
/// hides its chrome). It is the fallback for a window whose strip has not republished its hit
/// rectangles yet (a tab that was just activated by drag hover): without it a release left on the
/// strip would be classified as canvas and the copy would land at strip coordinates.
pub(crate) fn classify_probe(
    window: WindowId,
    client: [f32; 2],
    strip_hits: Option<&tab_strip::Hits>,
    strip_top: f32,
    active_tab: Option<(TabId, bool)>,
    canvas_status: CanvasStatus,
) -> TargetProbe {
    if let Some(hits) = strip_hits
        && tab_strip::contains(hits.strip, client)
    {
        return match hits.hit(client) {
            StripHit::Tab(tab) | StripHit::Close(tab) => TargetProbe::StripTab {
                window,
                tab,
                is_active_live: active_tab == Some((tab, true)),
            },
            _ => TargetProbe::StripChrome { window },
        };
    }
    if strip_top > 0.0 && client[1] < strip_top && client[1] >= 0.0 && client[0] >= 0.0 {
        return TargetProbe::StripChrome { window };
    }
    match active_tab {
        Some((tab, _)) => TargetProbe::Canvas { window, tab, client, status: canvas_status },
        None => TargetProbe::Outside,
    }
}

/// Fake-clock state machine for a claimed cross-board item drag.
#[derive(Debug, Default)]
pub(crate) struct ItemDragMachine {
    claimed: Option<ClaimedMeta>,
    hover: TabHover,
    feedback: ItemDragFeedback,
}

impl ItemDragMachine {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.claimed.is_some()
    }

    pub(crate) fn claimed(&self) -> Option<&ClaimedMeta> {
        self.claimed.as_ref()
    }

    pub(crate) fn feedback(&self) -> ItemDragFeedback {
        self.feedback
    }

    /// Claim an active canvas drag at `now` with the current pointer `probe`.
    pub(crate) fn claim(
        &mut self,
        meta: ClaimedMeta,
        now: Duration,
        probe: TargetProbe,
    ) -> Vec<ItemDragEffect> {
        self.claimed = Some(meta);
        self.hover.clear();
        self.feedback = ItemDragFeedback::None;
        self.moved(now, probe)
    }

    /// Feed a pointer move sample while claimed.
    pub(crate) fn moved(&mut self, now: Duration, probe: TargetProbe) -> Vec<ItemDragEffect> {
        let Some(meta) = self.claimed.as_ref() else {
            return Vec::new();
        };
        let count = meta.item_count;
        match probe {
            TargetProbe::StripTab { window, tab, is_active_live } => {
                if is_active_live {
                    self.hover.clear();
                    self.feedback = ItemDragFeedback::None;
                } else {
                    // Feed a 1-tab layout containing a synthetic point into `TabHover` so we reuse
                    // the exact `HOVER_ACTIVATE` (350 ms) deadline and single-fire rules.
                    let rect = Rect::new(0.0, 0.0, 100.0, 44.0);
                    let layout = StripLayout::new(window, rect, vec![TabBounds::new(tab, rect)]);
                    self.hover.observe(now, Some((&layout, Point::new(50.0, 22.0))), None);
                    self.feedback = ItemDragFeedback::HoveringTab { window, tab };
                }
            }
            TargetProbe::StripChrome { .. } | TargetProbe::Outside => {
                self.hover.clear();
                self.feedback = ItemDragFeedback::None;
            }
            TargetProbe::Canvas { window, tab, client, status } => {
                self.hover.clear();
                self.feedback = match status {
                    CanvasStatus::Editable => {
                        ItemDragFeedback::CopyHere { window, tab, client, count }
                    }
                    CanvasStatus::SameBoard => ItemDragFeedback::None,
                    other => match other.reject_reason() {
                        Some(reason) => ItemDragFeedback::Rejected { window, tab, client, reason },
                        None => ItemDragFeedback::None,
                    },
                };
            }
        }
        self.poll(now)
    }

    /// Poll the 350 ms hover deadline on periodic ticks (handles stationary cursor over a tab).
    pub(crate) fn poll(&mut self, now: Duration) -> Vec<ItemDragEffect> {
        if self.claimed.is_none() {
            return Vec::new();
        }
        if let Some((window, tab)) = self.hover.poll(now) {
            return vec![ItemDragEffect::ActivateTab { window, tab }];
        }
        Vec::new()
    }

    /// Release the mouse button at `probe`. Single-use: clears the active drag immediately.
    pub(crate) fn release(&mut self, probe: TargetProbe) -> Vec<ItemDragEffect> {
        if self.claimed.take().is_none() {
            return Vec::new();
        }
        self.hover.clear();
        self.feedback = ItemDragFeedback::None;
        match probe {
            TargetProbe::Canvas { window, tab, client, status: CanvasStatus::Editable } => {
                vec![ItemDragEffect::CommitDrop {
                    target_window: window,
                    target_tab: tab,
                    client,
                }]
            }
            TargetProbe::Canvas { status, .. } => vec![ItemDragEffect::Cancel {
                reason: CancelReason::InvalidTarget,
                reject: status.reject_reason(),
            }],
            TargetProbe::StripTab { .. } | TargetProbe::StripChrome { .. } => {
                vec![ItemDragEffect::Cancel {
                    reason: CancelReason::InvalidTarget,
                    reject: Some(RejectReason::StripChrome),
                }]
            }
            TargetProbe::Outside => vec![ItemDragEffect::Cancel {
                reason: CancelReason::InvalidTarget,
                reject: None,
            }],
        }
    }

    /// Cancel the active drag (`Escape`, capture loss, destroyed window). Single-use.
    pub(crate) fn cancel(&mut self, reason: CancelReason) -> Vec<ItemDragEffect> {
        if self.claimed.take().is_none() {
            return Vec::new();
        }
        self.hover.clear();
        self.feedback = ItemDragFeedback::None;
        vec![ItemDragEffect::Cancel { reason, reject: None }]
    }
}

/// State behind [`NativeReleaseTracker`]: correlates native `LeftMouseDown`/`LeftMouseUp` events
/// with the active cross-board drag generation so no release is ever dropped by install races or
/// double-delivered across paths.
#[derive(Debug)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct NativeReleaseState<P> {
    /// Monotonic counter incremented on every native `LeftMouseDown`.
    press_seq: u64,
    /// `press_seq` whose release has already ended/cancelled a drag, so a subsequent or
    /// re-delivered `LeftMouseUp` for the same press is ignored.
    consumed_press_seq: Option<u64>,
    /// Tracked drag generation (`0` when no canvas press is being tracked).
    active_drag_gen: u64,
    /// `press_seq` that was current when tracking began (`0` for synthetic input).
    active_press_seq: u64,
    /// Earliest recorded release for the active drag `(drag_gen, payload)`.
    pending_drag_release: Option<(u64, P)>,
    /// Earliest recorded release for `press_seq` that arrived before `begin_drag` completed
    /// (e.g. if AppKit delivers it while handling the canvas mouse-down).
    pending_press_release: Option<(u64, P)>,
    last_drag_sample: Option<P>,
}

impl<P> Default for NativeReleaseState<P> {
    fn default() -> Self {
        Self {
            press_seq: 0,
            consumed_press_seq: None,
            active_drag_gen: 0,
            active_press_seq: 0,
            pending_drag_release: None,
            pending_press_release: None,
            last_drag_sample: None,
        }
    }
}

/// Process-wide hand-off from the macOS app-local drag and release monitor.
///
/// Guarantees:
/// - a recorded release is never lost when AppKit's `NSWindow::sendEvent:` drops `mouseUp:`
///   on a cross-window or newly-activated target window,
/// - a `LeftMouseUp` that arrives for the current press *before* a large selection finishes
///   snapshotting/claiming is preserved for that press,
/// - a prior click's `LeftMouseUp` is cleared on the next `LeftMouseDown` (`on_press`) and can
///   never leak into a later drag,
/// - the earliest recorded event coordinates win and are never overwritten by later movement,
/// - once a drag ends (`end_drag`), any duplicate/late `LeftMouseUp` for that same press is
///   ignored so strictly one commit or cancel ever fires.
#[derive(Debug, Default)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct NativeReleaseTracker<P> {
    state: Mutex<NativeReleaseState<P>>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl<P: Copy> NativeReleaseTracker<P> {
    fn new() -> Self {
        Self { state: Mutex::new(NativeReleaseState::default()) }
    }

    /// Record a native `LeftMouseDown`: starts a fresh press sequence and discards any
    /// unconsumed release from an earlier click. Wake the old drag, if any, so a later click
    /// cannot complete it at the new click's position.
    fn on_press(&self) -> Option<u64> {
        let mut state = self.state.lock().unwrap();
        state.press_seq = state.press_seq.wrapping_add(1).max(1);
        state.consumed_press_seq = None;
        state.pending_press_release = None;
        (state.active_drag_gen != 0).then_some(state.active_drag_gen)
    }

    fn on_dragged(&self, point: P) {
        let mut state = self.state.lock().unwrap();
        if state.active_drag_gen != 0
            && state.active_press_seq == state.press_seq
            && state.pending_drag_release.is_none()
        {
            state.last_drag_sample = Some(point);
        }
    }

    fn take_sample_for(&self, drag_gen: u64) -> Option<P> {
        let mut state = self.state.lock().unwrap();
        if state.active_drag_gen == drag_gen {
            state.last_drag_sample.take()
        } else {
            None
        }
    }

    fn superseded(&self, drag_gen: u64) -> bool {
        let state = self.state.lock().unwrap();
        state.active_drag_gen == drag_gen && state.active_press_seq != state.press_seq
    }

    /// Record a native `LeftMouseUp` from the persistent app-local monitor.
    ///
    /// Returns `Some(active_drag_gen)` when a press is being tracked and this is the first
    /// release recorded for that generation (caller should wake the async drain task).
    fn on_release(&self, payload: P) -> Option<u64> {
        let mut state = self.state.lock().unwrap();
        if state.active_drag_gen != 0 && state.active_press_seq == state.press_seq {
            let active_gen = state.active_drag_gen;
            if state
                .pending_drag_release
                .as_ref()
                .is_some_and(|(g, _)| *g == active_gen)
            {
                return None;
            }
            state.pending_drag_release = Some((active_gen, payload));
            return Some(active_gen);
        }
        if state.press_seq != 0 && state.consumed_press_seq != Some(state.press_seq) {
            if !state
                .pending_press_release
                .as_ref()
                .is_some_and(|(seq, _)| *seq == state.press_seq)
            {
                state.pending_press_release = Some((state.press_seq, payload));
            }
        }
        None
    }

    /// Arm tracking for the canvas press `drag_gen`.
    ///
    /// If a `LeftMouseUp` for the current `LeftMouseDown` press was already recorded before
    /// `begin_drag` ran, promotes it into the slot for `drag_gen` and returns `true`.
    fn begin_drag(&self, drag_gen: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        state.active_drag_gen = drag_gen;
        state.active_press_seq = state.press_seq;
        state.last_drag_sample = None;
        if state
            .pending_drag_release
            .as_ref()
            .is_some_and(|(g, _)| *g < drag_gen)
        {
            state.pending_drag_release = None;
        }
        if state.press_seq != 0
            && state.consumed_press_seq != Some(state.press_seq)
            && let Some((seq, payload)) = state.pending_press_release
            && seq == state.press_seq
        {
            state.pending_press_release = None;
            if !state
                .pending_drag_release
                .as_ref()
                .is_some_and(|(g, _)| *g == drag_gen)
            {
                state.pending_drag_release = Some((drag_gen, payload));
            }
            return true;
        }
        false
    }

    /// Take the recorded release if and only if its generation matches `drag_gen`, pruning any
    /// stale entry from an earlier drag.
    fn take_for(&self, drag_gen: u64) -> Option<P> {
        let mut state = self.state.lock().unwrap();
        match state.pending_drag_release {
            Some((g, payload)) if g == drag_gen => {
                state.pending_drag_release = None;
                Some(payload)
            }
            Some((g, _)) if g < drag_gen => {
                state.pending_drag_release = None;
                None
            }
            _ => None,
        }
    }

    /// Mark `drag_gen` finished (committed or cancelled), disarming `active_drag_gen` and
    /// consuming its `press_seq` so any late/re-delivered `LeftMouseUp` for that press is ignored.
    fn end_drag(&self, drag_gen: u64) {
        let mut state = self.state.lock().unwrap();
        if state.active_drag_gen == drag_gen {
            state.active_drag_gen = 0;
            state.last_drag_sample = None;
            if state.active_press_seq != 0 {
                state.consumed_press_seq = Some(state.active_press_seq);
                if state
                    .pending_press_release
                    .as_ref()
                    .is_some_and(|(seq, _)| *seq == state.active_press_seq)
                {
                    state.pending_press_release = None;
                }
            }
            state.active_press_seq = 0;
        }
        if state
            .pending_drag_release
            .as_ref()
            .is_some_and(|(g, _)| *g <= drag_gen)
        {
            state.pending_drag_release = None;
        }
    }
}

/// Evaluate the [`CanvasStatus`] of a target [`Studio`] for a drag from `source_tab`/`source_board`.
fn evaluate_studio_canvas_status(
    source_tab: TabId,
    source_board: Option<&str>,
    target_tab: TabId,
    studio: &Studio,
) -> CanvasStatus {
    if target_tab == source_tab {
        return CanvasStatus::SameBoard;
    }
    if studio.gallery || studio.bare {
        return CanvasStatus::Modal;
    }
    if studio.core.waiting_for_access() || !studio.core.board_visible() {
        return if studio.core.board().is_none() && !studio.core.waiting_for_access() {
            CanvasStatus::Home
        } else {
            CanvasStatus::Unauthorized
        };
    }
    if studio.core.board().is_none() {
        return CanvasStatus::Home;
    }
    if has_blocking_modal(&studio.core) {
        return CanvasStatus::Modal;
    }
    if source_board.is_some() && studio.core.board_id() == source_board {
        return CanvasStatus::SameBoard;
    }
    if !studio.core.accepts_drop() {
        return CanvasStatus::ReadOnly;
    }
    CanvasStatus::Editable
}

/// Whether a modal dialog, popover menu or slideshow currently blocks drops on `core`'s canvas.
pub(crate) fn has_blocking_modal(core: &ref_core::Core) -> bool {
    core.modes().slideshow.is_some()
        || core.menu_open()
        || core.context_menu_open()
        || MODAL_PANELS.iter().any(|&panel| core.panel(panel).is_some())
}

// ---------------------------------------------------------------------------
// Native desktop window hit-testing (no edits to `platform/mod.rs` required)
// ---------------------------------------------------------------------------

/// An event position, in native screen coordinates when a platform window is available.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DragPoint {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    Screen([f64; 2]),
    Client(WindowId, [f32; 2]),
    Outside,
}

/// Collect `(WindowId, AnyWindowHandle)` for every window currently in `DesktopWorkspace`.
fn workspace_window_handles(cx: &App) -> Vec<(WindowId, AnyWindowHandle)> {
    let Some(ws) = cx.try_global::<DesktopWorkspace>() else {
        return Vec::new();
    };
    ws.tabs
        .windows()
        .iter()
        .filter_map(|win| {
            let tab = win.active().or_else(|| win.tabs().first().map(|t| t.id()))?;
            let handle = DesktopWorkspace::owner(tab, cx)?;
            Some((win.id(), handle))
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn is_app_active() -> bool {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};

    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            true
        } else {
            let active: Bool = msg_send![app, isActive];
            active.as_bool()
        }
    }
}

#[cfg(target_os = "macos")]
fn hit_test_macos_screen_point(
    screen_pt: objc2_foundation::NSPoint,
    current: Option<(WindowId, &Window)>,
    cx: &mut App,
) -> Option<(WindowId, [f32; 2])> {
    use objc2::rc::Retained;
    use objc2::{class, msg_send};
    use objc2_app_kit::{NSView, NSWindow};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let extract = |window: &Window| -> Option<(isize, Retained<NSWindow>, Retained<NSView>)> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
        // SAFETY: GPUI exposes a live NSView on the main thread for the borrowed Window.
        let view_ref = unsafe { h.ns_view.cast::<NSView>().as_ref() };
        let ns_window = view_ref.window()?;
        let view = unsafe { Retained::retain(h.ns_view.as_ptr().cast::<NSView>()) }?;
        let win_num: isize = unsafe { msg_send![&*ns_window, windowNumber] };
        Some((win_num, ns_window, view))
    };

    let mut live: Vec<(WindowId, isize, Retained<NSWindow>, Retained<NSView>)> = Vec::new();
    if let Some((cur_id, cur_win)) = current
        && let Some((num, ns_win, view)) = extract(cur_win)
    {
        live.push((cur_id, num, ns_win, view));
    }
    let cur_id = current.map(|(id, _)| id);
    for (win_id, handle) in workspace_window_handles(cx) {
        if Some(win_id) == cur_id {
            continue;
        }
        if let Ok(Some((num, ns_win, view))) = handle.update(cx, |_, w, _| extract(w)) {
            live.push((win_id, num, ns_win, view));
        }
    }

    let mut below: isize = 0;
    for _ in 0..32 {
        let num: isize = unsafe {
            msg_send![
                class!(NSWindow),
                windowNumberAtPoint: screen_pt,
                belowWindowWithWindowNumber: below
            ]
        };
        if num <= 0 || num == below {
            break;
        }
        below = num;
        if let Some((win_id, _, ns_win, view)) = live.iter().find(|entry| entry.1 == num) {
            if ns_win.isVisible() && !ns_win.isMiniaturized() {
                let win_pt = ns_win.convertPointFromScreen(screen_pt);
                let view_pt = view.convertPoint_fromView(win_pt, None);
                let bounds = view.bounds();
                let lx = (view_pt.x - bounds.origin.x) as f32;
                let local_y = view_pt.y - bounds.origin.y;
                let ly = if view.isFlipped() {
                    local_y
                } else {
                    bounds.size.height - local_y
                } as f32;
                return Some((*win_id, [lx, ly]));
            }
        } else {
            // An unregistered window (another app or modal sheet) occludes any MiRef window below.
            break;
        }
    }
    None
}

/// Convert an event's logical client point to native screen coordinates.
#[cfg(target_os = "macos")]
fn event_point(cur_win: WindowId, window: &Window, client: [f32; 2]) -> DragPoint {
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let screen = (|| {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
        let view_ref = unsafe { h.ns_view.cast::<NSView>().as_ref() };
        let ns_win = view_ref.window()?;
        let bounds = view_ref.bounds();
        let mut view_pt = bounds.origin;
        view_pt.x += f64::from(client[0]);
        view_pt.y = if view_ref.isFlipped() {
            bounds.origin.y + f64::from(client[1])
        } else {
            bounds.origin.y + bounds.size.height - f64::from(client[1])
        };
        let win_pt = view_ref.convertPoint_toView(view_pt, None);
        let pt = ns_win.convertPointToScreen(win_pt);
        Some(DragPoint::Screen([pt.x, pt.y]))
    })();
    screen.unwrap_or(DragPoint::Client(cur_win, client))
}

#[cfg(target_os = "macos")]
fn primary_button_down() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
    }
    const COMBINED_SESSION_STATE: i32 = 0;
    const LEFT_MOUSE_BUTTON: u32 = 0;
    // SAFETY: Queries WindowServer's current login-session state with the SDK's enum values.
    unsafe { CGEventSourceButtonState(COMBINED_SESSION_STATE, LEFT_MOUSE_BUTTON) }
}

#[cfg(target_os = "macos")]
fn poll_pointer() -> Option<DragPoint> {
    let point = objc2_app_kit::NSEvent::mouseLocation();
    Some(DragPoint::Screen([point.x, point.y]))
}

/// RAII wrapper for the app-local macOS press, drag and release monitor kept installed for
/// the lifetime of [`ItemDragRouter`]. Sees every left press/release delivered to `NSApplication`
/// BEFORE `NSWindow::sendEvent:` can drop `mouseUp:` on a cross-window or newly-activated window
/// whose `_lastLeftHit` is nil, passing every event through unchanged so GPUI's normal mouse
/// handling still runs.
#[cfg(target_os = "macos")]
struct MacReleaseMonitor {
    monitor: Option<objc2::rc::Retained<objc2::runtime::AnyObject>>,
}

#[cfg(target_os = "macos")]
impl Drop for MacReleaseMonitor {
    fn drop(&mut self) {
        if let Some(monitor) = self.monitor.take() {
            // SAFETY: `monitor` was returned by `NSEvent::addLocalMonitorForEventsMatchingMask_handler` on main thread.
            unsafe { objc2_app_kit::NSEvent::removeMonitor(&monitor) };
        }
    }
}

/// Extract global AppKit screen coordinates (bottom-left origin) from an `NSEvent`'s recorded
/// position (never samples live `NSEvent::mouseLocation()`).
#[cfg(target_os = "macos")]
fn macos_event_screen_point(
    ev: &objc2_app_kit::NSEvent,
    mtm: objc2::MainThreadMarker,
) -> Option<[f64; 2]> {
    let location = ev.locationInWindow();
    // AppKit reports screen coordinates directly for mouse events with no window.
    let screen = ev
        .window(mtm)
        .map_or(location, |win| win.convertPointToScreen(location));
    (screen.x.is_finite() && screen.y.is_finite()).then_some([screen.x, screen.y])
}

#[cfg(target_os = "windows")]
fn is_app_active() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            false
        } else {
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, &mut pid);
            pid == std::process::id()
        }
    }
}

#[cfg(target_os = "windows")]
fn hit_test_win32_screen_point(
    pt: windows_sys::Win32::Foundation::POINT,
    current: Option<(WindowId, &Window)>,
    cx: &mut App,
) -> Option<(WindowId, [f32; 2])> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, IsIconic, IsWindowVisible, WindowFromPoint,
    };

    let extract = |window: &Window| -> Option<isize> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(h) = handle.as_raw() else { return None };
        Some(h.hwnd.get())
    };

    let mut live: Vec<(WindowId, isize)> = Vec::new();
    if let Some((cur_id, cur_win)) = current
        && let Some(hwnd) = extract(cur_win)
    {
        live.push((cur_id, hwnd));
    }
    let cur_id = current.map(|(id, _)| id);
    for (win_id, handle) in workspace_window_handles(cx) {
        if Some(win_id) == cur_id {
            continue;
        }
        if let Ok(Some(hwnd)) = handle.update(cx, |_, w, _| extract(w)) {
            live.push((win_id, hwnd));
        }
    }

    let raw_hit = unsafe { WindowFromPoint(pt) };
    let root = if raw_hit.is_null() {
        raw_hit
    } else {
        let ancestor = unsafe { GetAncestor(raw_hit, GA_ROOT) };
        if ancestor.is_null() { raw_hit } else { ancestor }
    };
    if !root.is_null()
        && let Some((win_id, hwnd)) = live.iter().find(|entry| entry.1 == root as isize)
        && unsafe { IsWindowVisible(*hwnd as HWND) != 0 && IsIconic(*hwnd as HWND) == 0 }
    {
        let mut client = pt;
        if unsafe { ScreenToClient(*hwnd as HWND, &mut client) } != 0 {
            let dpi = unsafe { GetDpiForWindow(*hwnd as HWND) };
            let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
            return Some((*win_id, [client.x as f32 / scale, client.y as f32 / scale]));
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn event_point(cur_win: WindowId, window: &Window, client: [f32; 2]) -> DragPoint {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

    let screen = (|| {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(h) = handle.as_raw() else { return None };
        let hwnd = h.hwnd.get() as HWND;
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { f32::from(window.scale_factor()) };
        let mut pt = POINT {
            x: (client[0] * scale).round() as i32,
            y: (client[1] * scale).round() as i32,
        };
        (unsafe { ClientToScreen(hwnd, &mut pt) } != 0)
            .then_some(DragPoint::Screen([f64::from(pt.x), f64::from(pt.y)]))
    })();
    screen.unwrap_or(DragPoint::Client(cur_win, client))
}

#[cfg(target_os = "windows")]
fn primary_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};

    (unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } as u16 & 0x8000) != 0
}

#[cfg(target_os = "windows")]
fn poll_pointer() -> Option<DragPoint> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut point = POINT::default();
    (unsafe { GetCursorPos(&mut point) } != 0)
        .then_some(DragPoint::Screen([f64::from(point.x), f64::from(point.y)]))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn is_app_active() -> bool {
    true
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn event_point(cur_win: WindowId, _window: &Window, client: [f32; 2]) -> DragPoint {
    DragPoint::Client(cur_win, client)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn primary_button_down() -> bool {
    true
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn poll_pointer() -> Option<DragPoint> {
    None
}

type WindowHit = (WindowId, [f32; 2]);

fn hit_test_drag_point(
    point: DragPoint,
    _current: Option<(WindowId, &Window)>,
    _cx: &mut App,
) -> Option<WindowHit> {
    match point {
        #[cfg(target_os = "macos")]
        DragPoint::Screen([x, y]) => {
            hit_test_macos_screen_point(objc2_foundation::NSPoint::new(x, y), _current, _cx)
        }
        #[cfg(target_os = "windows")]
        DragPoint::Screen([x, y]) => {
            use windows_sys::Win32::Foundation::POINT;
            hit_test_win32_screen_point(POINT { x: x as i32, y: y as i32 }, _current, _cx)
        }
        DragPoint::Client(window, client) => Some((window, client)),
        DragPoint::Outside => None,
    }
}

/// The press owns its samples and release from mouse-down through claim and tab activation.
#[derive(Debug, Default)]
struct PressTracking {
    last_sample: Option<DragPoint>,
    event_sample_pending: bool,
    first_button_up: Option<Duration>,
    release: Option<DragPoint>,
    phase: PressPhase,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PressPhase {
    #[default]
    Armed,
    ClaimPending,
    Claimed,
    Activating(WindowId, TabId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PressPoll {
    Wait,
    Claim(DragPoint),
    Move(DragPoint),
    Hover,
    Finish,
    Cancel,
}

impl PressTracking {
    fn event_sample(&mut self, sample: DragPoint) {
        if self.first_button_up.is_none() && self.release.is_none() {
            self.last_sample = Some(sample);
            self.event_sample_pending = true;
        }
    }

    /// An event since the last poll wins this tick. If events stop while held, the live cursor
    /// drives both hit-testing and the fallback release position.
    fn held_sample(&mut self, live_point: impl FnOnce() -> Option<DragPoint>) -> Option<DragPoint> {
        if std::mem::take(&mut self.event_sample_pending) {
            return self.last_sample;
        }
        let live_point = live_point();
        if let Some(point) = live_point {
            self.last_sample = Some(point);
        }
        live_point
    }

    fn record_release(&mut self, point: Option<DragPoint>, now: Duration) {
        self.first_button_up.get_or_insert(now);
        self.release.get_or_insert(point.unwrap_or(DragPoint::Outside));
    }

    fn release_expired(&self, now: Duration) -> bool {
        self.first_button_up.is_some_and(|up| now - up >= RELEASE_TIMEOUT)
    }

    fn poll(
        &mut self,
        button_down: bool,
        app_active: bool,
        now: Duration,
        live_point: impl FnOnce() -> Option<DragPoint>,
    ) -> PressPoll {
        if !button_down {
            self.first_button_up.get_or_insert(now);
        }
        if self.release_expired(now) {
            return PressPoll::Cancel;
        }
        if let Some(up) = self.first_button_up {
            if now - up >= NATIVE_RELEASE_GRACE {
                self.record_release(self.last_sample, now);
            }
            if self.release.is_some() { PressPoll::Finish } else { PressPoll::Wait }
        } else if !app_active {
            PressPoll::Cancel
        } else {
            match (self.phase, self.held_sample(live_point)) {
                (PressPhase::Armed, Some(point)) => PressPoll::Claim(point),
                (PressPhase::Claimed, Some(point)) => PressPoll::Move(point),
                (PressPhase::Claimed, None) => PressPoll::Hover,
                _ => PressPoll::Wait,
            }
        }
    }

    fn can_claim(&self) -> bool {
        self.phase == PressPhase::Armed
            || (self.phase == PressPhase::ClaimPending && self.release.is_some())
    }
}

struct ItemPress {
    source_window: WindowId,
    source_tab: TabId,
    source_session: SessionStamp,
    tracking: PressTracking,
}

// ---------------------------------------------------------------------------
// GPUI Runtime Coordinator (`ItemDragRouter`)
// ---------------------------------------------------------------------------

struct ActiveDragPayload {
    source: TransferSource,
    snapshot: Snapshot,
}

struct ItemDragRouter {
    machine: ItemDragMachine,
    started_at: Instant,
    active_payload: Option<ActiveDragPayload>,
    press: Option<ItemPress>,
    /// Monotonic generation incremented on every eligible press so an async native
    /// release wake from a previous drag can never affect a later drag.
    drag_gen: u64,
    /// Last target feedback tab notified, so moving off a window triggers a repaint to clear it.
    last_feedback_tab: Option<TabId>,
    /// Shared process-wide library coordinator (same `Arc` as `DesktopWorkspace` & `Services`).
    library: Arc<Mutex<LibraryCoordinator>>,
    /// Shared process-wide transfer coordinator (same `Arc` as `DesktopWorkspace` & `Services`).
    transfers: Arc<TransferCoordinator>,
    delivery: DeliveryHub<WindowId>,
    poll_running: bool,
    /// Recorded macOS app-local `LeftMouseDown`/`LeftMouseUp` hand-off into GPUI.
    #[cfg(target_os = "macos")]
    native_release_tracker: Arc<NativeReleaseTracker<[f64; 2]>>,
    #[cfg(target_os = "macos")]
    native_release_tx: async_channel::Sender<u64>,
    #[cfg(target_os = "macos")]
    mac_release_monitor: Option<MacReleaseMonitor>,
    /// Optional explicit-menu transfer notices: `(target_session_id, seq) -> (source_tab, target_title)`.
    /// Kept until that exact `(target_session_id, seq)` is individually released and committed.
    explicit_notices: HashMap<(u64, u64), (TabId, String)>,
}

impl Global for ItemDragRouter {}

impl ItemDragRouter {
    fn now(&self) -> Duration {
        self.started_at.elapsed()
    }
}

/// Initialize the cross-board item-drag coordinator, transfer delivery pump and workspace observer.
pub(crate) fn init(cx: &mut App) {
    let (library, transfers, _) = DesktopWorkspace::coordinators(cx);
    let delivery = DeliveryHub::new();
    let wake_rx = delivery.wake_receiver();
    #[cfg(target_os = "macos")]
    let (native_release_tx, native_release_rx) = async_channel::unbounded::<u64>();
    cx.set_global(ItemDragRouter {
        machine: ItemDragMachine::new(),
        started_at: Instant::now(),
        active_payload: None,
        press: None,
        drag_gen: 0,
        last_feedback_tab: None,
        library,
        transfers,
        delivery,
        poll_running: false,
        #[cfg(target_os = "macos")]
        native_release_tracker: Arc::new(NativeReleaseTracker::new()),
        #[cfg(target_os = "macos")]
        native_release_tx,
        #[cfg(target_os = "macos")]
        mac_release_monitor: None,
        explicit_notices: HashMap::new(),
    });

    cx.observe_global::<DesktopWorkspace>(on_workspace_changed)
        .detach();

    #[cfg(target_os = "macos")]
    {
        ensure_mac_release_monitor(cx);
        cx.spawn(async move |cx| {
            while let Ok(drag_gen) = native_release_rx.recv().await {
                cx.update(|cx| drain_macos_native_release(drag_gen, cx));
            }
        })
        .detach();
    }

    // App-scoped pump delivering completed off-thread cross-board transfers to their target
    // `BoardSession`s in `DropOrder`, even if the target tab is hidden or moved to another window.
    cx.spawn(async move |cx| {
        while let Ok(session_id) = wake_rx.recv().await {
            cx.update(|cx| drain_transfer_delivery(session_id, cx));
        }
    })
    .detach();
}

/// Whether a cross-board item drag is currently claimed.
fn is_active(cx: &App) -> bool {
    cx.try_global::<ItemDragRouter>()
        .is_some_and(|r| r.machine.is_active())
}

/// Cancel any in-flight transfers targeting a session that is closing or being replaced.
pub(crate) fn on_session_closed(session_id: u64, cx: &mut App) {
    if !cx.has_global::<ItemDragRouter>() {
        return;
    }
    let router = cx.global_mut::<ItemDragRouter>();
    router.transfers.cancel_session(session_id);
    router.delivery.unregister(session_id, None);
    router
        .explicit_notices
        .retain(|&(target_sid, _), _| target_sid != session_id);
}

/// React to `DesktopWorkspace` mutations: drain any queued tab-strip `TabTransfer` intents (only
/// taking a mutable global borrow when the queue is non-empty so GPUI never loops notifications)
/// and invalidate hover/drag state if a referenced tab or window vanished.
fn on_workspace_changed(cx: &mut App) {
    let has_transfers = cx
        .try_global::<DesktopWorkspace>()
        .is_some_and(|ws| ws.has_tab_transfers());
    let transfers: Vec<TabTransfer> = if has_transfers {
        cx.global_mut::<DesktopWorkspace>().take_tab_transfers()
    } else {
        Vec::new()
    };
    if !transfers.is_empty() {
        cx.defer(move |cx| {
            for transfer in transfers {
                copy_selection_to_tab(transfer.source, transfer.target, cx);
            }
        });
    }

    // Cancel and unregister transfers for any session that has closed or been replaced.
    let stale_sessions: Vec<u64> = if let (Some(router), Some(ws)) = (
        cx.try_global::<ItemDragRouter>(),
        cx.try_global::<DesktopWorkspace>(),
    ) {
        let live: std::collections::HashSet<u64> =
            ws.tabs.live_sessions().into_iter().map(|s| s.get()).collect();
        router
            .delivery
            .live_stamps()
            .into_iter()
            .map(|stamp| stamp.session_id)
            .filter(|sid| !live.contains(sid))
            .collect()
    } else {
        Vec::new()
    };
    for sid in stale_sessions {
        on_session_closed(sid, cx);
    }

    // End presses whose source window or tab disappeared between pointer events.
    let reason = cx.try_global::<ItemDragRouter>().and_then(|router| {
        let press = router.press.as_ref()?;
        let ws = cx.try_global::<DesktopWorkspace>()?;
        if ws.tabs.window(press.source_window).is_none() {
            Some(CancelReason::WindowDestroyed)
        } else if ws.tabs.locate(press.source_tab).is_none() {
            Some(CancelReason::SourceClosed)
        } else {
            None
        }
    });
    if let Some(reason) = reason {
        cancel_press(reason, None, cx);
    }
}

/// Probe what lies under `hit` across `DesktopWorkspace`, reading `current_studio` directly if
/// `hit` lands on the currently borrowed `Studio` (avoids GPUI re-entrant entity reads).
fn build_target_probe(
    source_tab: TabId,
    source_board: Option<&str>,
    hit: Option<WindowHit>,
    current_studio: Option<&Studio>,
    cx: &App,
) -> TargetProbe {
    let Some((win_id, client)) = hit else {
        return TargetProbe::Outside;
    };
    let Some(ws) = cx.try_global::<DesktopWorkspace>() else {
        return TargetProbe::Outside;
    };
    let strip_hits = ws.tab_strip_hits(win_id);
    let active_tab = ws.tabs.window(win_id).and_then(|win| {
        let tab_id = win.active()?;
        let is_live = win.tab(tab_id).is_some_and(|t| t.slot().is_live());
        Some((tab_id, is_live))
    });
    let borrowed = current_studio.filter(|s| Some(s.tab) == active_tab.map(|(tab, _)| tab));
    let (canvas_status, strip_visible) = match active_tab {
        Some((tab_id, _)) => {
            if let Some(studio) = borrowed {
                (
                    evaluate_studio_canvas_status(source_tab, source_board, tab_id, studio),
                    studio.strip_visible(),
                )
            } else if let Some(view) = DesktopWorkspace::active_view(win_id, cx) {
                let studio = view.read(cx);
                (
                    evaluate_studio_canvas_status(source_tab, source_board, tab_id, studio),
                    studio.strip_visible(),
                )
            } else {
                (CanvasStatus::NotABoard, false)
            }
        }
        None => (CanvasStatus::NotABoard, false),
    };
    let strip_top = if strip_visible { tab_strip::STRIP_H } else { 0.0 };
    classify_probe(win_id, client, strip_hits, strip_top, active_tab, canvas_status)
}

/// Start release tracking as soon as the canvas arms an item gesture.
pub(crate) fn begin_canvas_press(
    studio: &mut Studio,
    window: &Window,
    cx: &mut Context<Studio>,
) {
    if !cx.has_global::<ItemDragRouter>() {
        return;
    }
    // A new press can arrive during the previous release's grace period.
    collect_native_input(cx);
    let router = cx.global_mut::<ItemDragRouter>();
    let now = router.now();
    if let Some(press) = router.press.as_mut() {
        press.tracking.record_release(press.tracking.last_sample, now);
    }
    finish_claimed_release_in_window(studio, window, cx);
    if cx.global::<ItemDragRouter>().press.is_some() {
        cancel_press(CancelReason::CaptureLost, Some(studio.tab), cx);
    }
    if !studio.tabs_enabled()
        || !studio.core.board_visible()
        || studio.core.active_item_drag().is_none()
    {
        return;
    }
    let Some(source_window) = owner_window(studio.tab, cx) else {
        return;
    };
    let router = cx.global_mut::<ItemDragRouter>();
    router.drag_gen = router.drag_gen.wrapping_add(1).max(1);
    router.press = Some(ItemPress {
        source_window,
        source_tab: studio.tab,
        source_session: studio.session.stamp(),
        tracking: PressTracking::default(),
    });
    #[cfg(target_os = "macos")]
    router.native_release_tracker.begin_drag(router.drag_gen);
    ensure_poll_timer(cx);
}

fn owner_window(tab: TabId, cx: &App) -> Option<WindowId> {
    cx.try_global::<DesktopWorkspace>()?.tabs.locate(tab).map(|loc| loc.window)
}

/// Handle a window-level capture mouse-move event. Only held drag events provide samples.
pub(crate) fn handle_window_mouse_move(
    studio: &mut Studio,
    e: &MouseMoveEvent,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> bool {
    let native_sample = collect_native_input(cx);
    if finish_claimed_release_in_window(studio, window, cx) {
        return true;
    }
    let Some(press) = cx.try_global::<ItemDragRouter>().and_then(|r| r.press.as_ref()) else {
        return false;
    };
    let source_tab = press.source_tab;
    let phase = press.tracking.phase;
    if press.tracking.first_button_up.is_some() {
        return true;
    }
    if e.pressed_button != Some(MouseButton::Left) {
        return phase != PressPhase::Armed;
    }
    #[cfg(target_os = "macos")]
    if native_sample.is_none()
        && cx.global::<ItemDragRouter>()
            .mac_release_monitor
            .as_ref()
            .is_some_and(|m| m.monitor.is_some())
    {
        // GPUI can replay its last held move every 16 ms for text selection. Only real AppKit
        // drag events take priority over a live poll point.
        return phase != PressPhase::Armed;
    }
    let Some(cur_win) = owner_window(studio.tab, cx) else {
        return false;
    };
    let client = [f32::from(e.position.x), f32::from(e.position.y)];
    let point = native_sample.unwrap_or_else(|| event_point(cur_win, window, client));
    cx.global_mut::<ItemDragRouter>()
        .press
        .as_mut()
        .unwrap()
        .tracking
        .event_sample(point);
    if matches!(phase, PressPhase::ClaimPending | PressPhase::Activating(..)) {
        return true;
    }

    if phase == PressPhase::Claimed {
        if update_claimed_target(point, Some((cur_win, window)), Some(studio), cx) {
            cx.notify();
        }
        return true;
    }

    // Keep same-board movement on the canvas path when there is no other surface to hit.
    if studio.tab != source_tab {
        return false;
    }
    let multi_window = cx
        .try_global::<DesktopWorkspace>()
        .is_some_and(|ws| ws.tabs.window_count() > 1);
    let in_strip_or_outside = client[1] < tab_strip::STRIP_H
        || client[0] < 0.0
        || client[1] < 0.0
        || client[0] >= studio.size[0]
        || client[1] >= studio.size[1];
    if !in_strip_or_outside && !multi_window {
        return false;
    }
    try_claim_drag(studio, window, point, cx)
}

fn try_claim_drag(
    studio: &mut Studio,
    window: &mut Window,
    point: DragPoint,
    cx: &mut Context<Studio>,
) -> bool {
    let Some(press) = cx.global::<ItemDragRouter>().press.as_ref() else {
        return false;
    };
    if press.source_tab != studio.tab
        || press.source_session != studio.session.stamp()
        || !press.tracking.can_claim()
        || press.tracking.release_expired(cx.global::<ItemDragRouter>().now())
        || !studio.tabs_enabled()
        || !studio.core.board_visible()
    {
        return false;
    }
    let Some(drag_info) = studio.core.active_item_drag() else {
        return false;
    };
    let source_tab = press.source_tab;
    let source_window = press.source_window;
    let start = drag_info.start_screen.map(|coord| coord as f32);
    let origin = event_point(source_window, window, start);
    let client = match (origin, point) {
        (DragPoint::Client(_, _), DragPoint::Client(_, client)) => client,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        (DragPoint::Screen(origin), DragPoint::Screen(point)) => {
            #[cfg(target_os = "windows")]
            let scale = f64::from(window.scale_factor());
            #[cfg(target_os = "macos")]
            let scale = 1.0;
            std::array::from_fn(|i| start[i] + ((point[i] - origin[i]) / scale) as f32)
        }
        _ => return false,
    };
    let hit = hit_test_drag_point(point, Some((source_window, window)), cx);
    let source_board = studio.core.board_id().map(str::to_owned);
    let probe = build_target_probe(source_tab, source_board.as_deref(), hit, Some(studio), cx);
    if press_release(cx).is_some()
        && !matches!(probe, TargetProbe::Canvas { status: CanvasStatus::Editable, .. })
    {
        return false;
    }
    if !should_claim_drag(source_window, drag_info, client, &probe) {
        return false;
    }

    let (library_root, root_generation) = {
        let lib = cx.global::<ItemDragRouter>().library.lock().unwrap();
        if lib.migrating() {
            return false;
        }
        (lib.root().to_path_buf(), lib.generation())
    };
    let drag_gen = {
        let router = cx.global_mut::<ItemDragRouter>();
        router.press.as_mut().unwrap().tracking.phase = PressPhase::ClaimPending;
        router.drag_gen
    };
    let Some(snapshot) = core_transfer::snapshot(&studio.core, drag_info.start_screen) else {
        cx.global_mut::<ItemDragRouter>().press.as_mut().unwrap().tracking.phase = PressPhase::Armed;
        return false;
    };
    let item_count = snapshot.items.len();
    let payload = ActiveDragPayload {
        source: TransferSource {
            session: studio.session.stamp(),
            board: snapshot.source_board.clone(),
            library_root,
            root_generation,
        },
        snapshot,
    };

    // Cancel the source preview before handing off, then consume any release recorded during claim.
    studio.dispatch_event(Event::PointerCancel, window, cx);
    let meta = ClaimedMeta {
        source_window,
        source_tab,
        source_board,
        grab_screen: drag_info.start_screen,
        item_count,
    };
    let effects = {
        let router = cx.global_mut::<ItemDragRouter>();
        let now = router.now();
        if router.drag_gen != drag_gen {
            return true;
        }
        let Some(press) = router.press.as_mut() else {
            return true;
        };
        press.tracking.phase = PressPhase::Claimed;
        router.active_payload = Some(payload);
        router.machine.claim(meta, now, probe)
    };
    collect_native_input(cx);
    if finish_claimed_release_in_window(studio, window, cx) {
        return true;
    }
    if notify_feedback_changes(Some(studio.tab), cx) {
        cx.notify();
    }
    apply_drag_effects(effects, cx);
    true
}

/// A native mouse-up is still authoritative when it reaches a GPUI window.
pub(crate) fn handle_window_mouse_up(
    studio: &mut Studio,
    e: &MouseUpEvent,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> bool {
    if e.button != MouseButton::Left {
        return false;
    }
    let Some(press) = cx.try_global::<ItemDragRouter>().and_then(|r| r.press.as_ref()) else {
        return false;
    };
    let phase = press.tracking.phase;
    let source_up = studio.tab == press.source_tab;
    collect_native_input(cx);
    let client = [f32::from(e.position.x), f32::from(e.position.y)];
    let point = owner_window(studio.tab, cx).map(|id| event_point(id, window, client));
    let router = cx.global_mut::<ItemDragRouter>();
    let now = router.now();
    let tracking = &mut router.press.as_mut().unwrap().tracking;
    tracking.record_release(point, now);
    let point = tracking.release.unwrap();
    if finish_claimed_release_in_window(studio, window, cx) {
        return true;
    }
    if source_up && try_claim_drag(studio, window, point, cx) {
        return true;
    }
    let current = owner_window(studio.tab, cx).map(|id| (id, &*window));
    let same_canvas = source_up
        && current.is_some_and(|(id, window)| {
            let hit = hit_test_drag_point(point, Some((id, window)), cx);
            matches!(
                build_target_probe(studio.tab, studio.core.board_id(), hit, Some(studio), cx),
                TargetProbe::Canvas { status: CanvasStatus::SameBoard, .. }
            )
        });
    if phase == PressPhase::Armed && same_canvas && !release_expired(cx) {
        // Let GPUI deliver the normal pointer-up for the local move.
        end_press(cx);
        return false;
    }
    // The target Studio is still borrowed here. Resolve the source and target once both
    // windows are available, using the release point already recorded above.
    let drag_gen = cx.global::<ItemDragRouter>().drag_gen;
    cx.defer(move |cx| {
        if cx.global::<ItemDragRouter>().drag_gen == drag_gen {
            finish_ready_release(cx);
        }
    });
    true
}

/// Cancel a cross-board drag on Escape. A normal canvas gesture handles its own Escape.
pub(crate) fn handle_escape(cx: &mut App) -> bool {
    if !is_active(cx) {
        return false;
    }
    cancel_press(CancelReason::Escape, None, cx);
    true
}

#[cfg(target_os = "macos")]
fn ensure_mac_release_monitor(cx: &mut App) {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventType};

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let (tracker, tx) = {
        let Some(router) = cx.try_global::<ItemDragRouter>() else {
            return;
        };
        if router.mac_release_monitor.is_some() {
            return;
        }
        (
            router.native_release_tracker.clone(),
            router.native_release_tx.clone(),
        )
    };

    let block = RcBlock::new(
        move |event: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit passes a live NSEvent on the main thread.
            let ev = unsafe { event.as_ref() };
            match ev.r#type() {
                NSEventType::LeftMouseDown => {
                    if let Some(drag_gen) = tracker.on_press() {
                        let _ = tx.try_send(drag_gen);
                    }
                }
                NSEventType::LeftMouseDragged => {
                    if let Some(point) = macos_event_screen_point(ev, mtm) {
                        tracker.on_dragged(point);
                    }
                }
                NSEventType::LeftMouseUp => {
                    if let Some(screen) = macos_event_screen_point(ev, mtm)
                        && let Some(drag_gen) = tracker.on_release(screen)
                    {
                        let _ = tx.try_send(drag_gen);
                    }
                }
                _ => {}
            }
            // Always pass through unchanged so GPUI's normal mouse handling still runs.
            event.as_ptr()
        },
    );
    let mask =
        NSEventMask::LeftMouseDown | NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
    // SAFETY: Installed on the main thread; returns the original event pointer unchanged.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
    let installed = MacReleaseMonitor { monitor };
    let unneeded = if cx.has_global::<ItemDragRouter>() {
        let router = cx.global_mut::<ItemDragRouter>();
        if router.mac_release_monitor.is_none() {
            router.mac_release_monitor = Some(installed);
            None
        } else {
            Some(installed)
        }
    } else {
        Some(installed)
    };
    drop(unneeded);
}

fn end_press(cx: &mut App) -> Option<ItemPress> {
    let router = cx.global_mut::<ItemDragRouter>();
    #[cfg(target_os = "macos")]
    router.native_release_tracker.end_drag(router.drag_gen);
    router.press.take()
}

/// Drain each native drag sample once. An old event must not mask later live cursor samples.
fn collect_native_input(_cx: &mut App) -> Option<DragPoint> {
    #[cfg(target_os = "macos")]
    {
        let router = _cx.try_global::<ItemDragRouter>()?;
        router.press.as_ref()?;
        let sample = router.native_release_tracker
            .take_sample_for(router.drag_gen)
            .map(DragPoint::Screen);
        let release = router.native_release_tracker.take_for(router.drag_gen);
        let superseded = router.native_release_tracker.superseded(router.drag_gen);
        if sample.is_none() && release.is_none() && !superseded {
            return None;
        }
        let router = _cx.global_mut::<ItemDragRouter>();
        let now = router.now();
        let tracking = &mut router.press.as_mut().unwrap().tracking;
        if let Some(sample) = sample {
            tracking.event_sample(sample);
        }
        if let Some(point) = release {
            tracking.record_release(Some(DragPoint::Screen(point)), now);
        } else if superseded {
            tracking.record_release(tracking.last_sample, now);
        }
        sample
    }
    #[cfg(not(target_os = "macos"))]
    None
}

#[cfg(target_os = "macos")]
fn drain_macos_native_release(drag_gen: u64, cx: &mut App) {
    if cx.try_global::<ItemDragRouter>().is_some_and(|r| r.drag_gen == drag_gen) {
        collect_native_input(cx);
        finish_ready_release(cx);
    }
}

fn press_release(cx: &App) -> Option<DragPoint> {
    cx.try_global::<ItemDragRouter>()?.press.as_ref()?.tracking.release
}

fn release_expired(cx: &App) -> bool {
    let router = cx.global::<ItemDragRouter>();
    router.press.as_ref().is_some_and(|press| press.tracking.release_expired(router.now()))
}

fn finish_claimed_release_in_window(
    studio: &mut Studio,
    window: &Window,
    cx: &mut Context<Studio>,
) -> bool {
    let Some(point) = press_release(cx).filter(|_| is_active(cx)) else {
        return false;
    };
    if release_expired(cx) {
        cancel_press(CancelReason::CaptureLost, None, cx);
        return true;
    }
    let current = owner_window(studio.tab, cx).map(|id| (id, window));
    let hit = hit_test_drag_point(point, current, cx);
    finish_active_drag_with_hit(studio, hit, cx)
}

fn finish_ready_release(cx: &mut App) {
    let Some(point) = press_release(cx) else {
        return;
    };
    if release_expired(cx) {
        cancel_press(CancelReason::CaptureLost, None, cx);
    } else if is_active(cx) {
        let hit = hit_test_drag_point(point, None, cx);
        finish_active_drag_detached(hit, cx);
    } else if !try_claim_from_source(point, cx) {
        cancel_press(CancelReason::InvalidTarget, None, cx);
    }
}

fn update_claimed_target(
    point: DragPoint,
    current: Option<(WindowId, &Window)>,
    current_studio: Option<&Studio>,
    cx: &mut App,
) -> bool {
    let hit = hit_test_drag_point(point, current, cx);
    let router = cx.global::<ItemDragRouter>();
    let Some(meta) = router.machine.claimed() else {
        return false;
    };
    let probe = build_target_probe(
        meta.source_tab,
        meta.source_board.as_deref(),
        hit,
        current_studio,
        cx,
    );
    let now = router.now();
    let router = cx.global_mut::<ItemDragRouter>();
    let prev = router.machine.feedback();
    let effects = router.machine.moved(now, probe);
    let notify_borrowed = prev != router.machine.feedback()
        && notify_feedback_changes(current_studio.map(|studio| studio.tab), cx);
    apply_drag_effects(effects, cx);
    notify_borrowed
}

fn finish_active_drag_with_hit(
    studio: &mut Studio,
    hit: Option<WindowHit>,
    cx: &mut Context<Studio>,
) -> bool {
    let (source_tab, source_board) = {
        let router = cx.global::<ItemDragRouter>();
        let Some(meta) = router.machine.claimed() else {
            return false;
        };
        (meta.source_tab, meta.source_board.clone())
    };
    let probe = build_target_probe(
        source_tab,
        source_board.as_deref(),
        hit,
        Some(studio),
        cx,
    );
    let (effects, payload) = {
        let router = cx.global_mut::<ItemDragRouter>();
        (router.machine.release(probe), router.active_payload.take())
    };
    end_press(cx);
    if notify_feedback_changes(Some(studio.tab), cx) {
        cx.notify();
    }
    for effect in effects {
        match effect {
            ItemDragEffect::CommitDrop { target_window, target_tab, client } => {
                if let Some(payload) = payload.as_ref() {
                    if target_tab == studio.tab {
                        // Hover switched this window to the destination tab: capture placement
                        // synchronously on the borrowed target `Studio`.
                        if let Err(failure) = submit_snapshot_into_studio(
                            payload.source.clone(),
                            payload.snapshot.clone(),
                            target_window,
                            studio,
                            client,
                            None,
                            None,
                            cx,
                        ) {
                            studio.set_error(failure.user_message(), cx);
                        }
                    } else {
                        // Target lives in another tab/window: capture its placement synchronously
                        // before any later focus change can redirect the drop.
                        let source = payload.source.clone();
                        let snapshot = payload.snapshot.clone();
                        submit_snapshot_to_tab(source, snapshot, target_window, target_tab, client, cx);
                    }
                }
            }
            ItemDragEffect::Cancel { reject: Some(RejectReason::ReadOnly), .. } => {
                // Surface a clear notice when dropping onto a view-only board.
                if let TargetProbe::Canvas { tab, .. } = probe
                    && tab == studio.tab
                {
                    studio.set_error(tr("You can view this board but not edit it.").into_owned(), cx);
                } else if let TargetProbe::Canvas { window: target_win, .. } = probe {
                    cx.defer(move |cx| {
                        if let Some(view) = DesktopWorkspace::active_view(target_win, cx) {
                            view.update(cx, |s, cx| {
                                s.set_error(tr("You can view this board but not edit it.").into_owned(), cx);
                            });
                        }
                    });
                }
            }
            ItemDragEffect::Cancel { .. } | ItemDragEffect::ActivateTab { .. } => {}
        }
    }
    true
}

fn finish_active_drag_detached(hit: Option<WindowHit>, cx: &mut App) -> bool {
    if !cx.has_global::<ItemDragRouter>() {
        return false;
    }
    let (source_tab, source_board) = {
        let router = cx.global::<ItemDragRouter>();
        let Some(meta) = router.machine.claimed() else {
            return false;
        };
        (meta.source_tab, meta.source_board.clone())
    };
    let probe = build_target_probe(source_tab, source_board.as_deref(), hit, None, cx);
    let (effects, payload) = {
        let router = cx.global_mut::<ItemDragRouter>();
        (router.machine.release(probe), router.active_payload.take())
    };
    end_press(cx);
    let _ = notify_feedback_changes(None, cx);
    for effect in effects {
        match effect {
            ItemDragEffect::CommitDrop { target_window, target_tab, client } => {
                if let Some(payload) = payload.as_ref() {
                    submit_snapshot_to_tab(
                        payload.source.clone(),
                        payload.snapshot.clone(),
                        target_window,
                        target_tab,
                        client,
                        cx,
                    );
                }
            }
            ItemDragEffect::Cancel { reject: Some(RejectReason::ReadOnly), .. } => {
                if let TargetProbe::Canvas { window: target_win, .. } = probe {
                    cx.defer(move |cx| {
                        if let Some(view) = DesktopWorkspace::active_view(target_win, cx) {
                            view.update(cx, |s, cx| {
                                s.set_error(
                                    tr("You can view this board but not edit it.").into_owned(),
                                    cx,
                                );
                            });
                        }
                    });
                }
            }
            ItemDragEffect::Cancel { .. } | ItemDragEffect::ActivateTab { .. } => {}
        }
    }
    true
}

fn ensure_poll_timer(cx: &mut App) {
    if !cx.has_global::<ItemDragRouter>() {
        return;
    }
    if cx.global::<ItemDragRouter>().poll_running {
        return;
    }
    cx.global_mut::<ItemDragRouter>().poll_running = true;
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(DRAG_POLL_INTERVAL).await;
        let keep_going = cx.update(|cx| poll_active_drag(cx));
        if !keep_going {
            break;
        }
    })
    .detach();
}

/// Poll from press time. Once button-up is observed, freeze the last held sample
/// and give native release delivery a short grace window.
fn poll_active_drag(cx: &mut App) -> bool {
    collect_native_input(cx);
    if let Some(router) = cx.try_global::<ItemDragRouter>()
        && router.press.is_some()
    {
        let button_down = primary_button_down();
        let app_active = is_app_active();
        let now = router.now();
        let action = cx
            .global_mut::<ItemDragRouter>()
            .press
            .as_mut()
            .unwrap()
            .tracking
            .poll(button_down, app_active, now, poll_pointer);
        match action {
            PressPoll::Claim(point) => {
                try_claim_from_source(point, cx);
            }
            PressPoll::Move(point) => {
                update_claimed_target(point, None, None, cx);
            }
            PressPoll::Finish => finish_ready_release(cx),
            PressPoll::Cancel => cancel_press(CancelReason::CaptureLost, None, cx),
            PressPoll::Hover => {
                let effects = cx.global_mut::<ItemDragRouter>().machine.poll(now);
                apply_drag_effects(effects, cx);
            }
            PressPoll::Wait => {}
        }
    }
    let router = cx.global_mut::<ItemDragRouter>();
    router.poll_running = router.press.is_some();
    router.poll_running
}

/// Enter the source view for a poll sample or a release delivered outside the source window.
fn try_claim_from_source(point: DragPoint, cx: &mut App) -> bool {
    let press = cx.global::<ItemDragRouter>().press.as_ref().unwrap();
    let source_tab = press.source_tab;
    let Some(view) = cx.global::<DesktopWorkspace>().view(source_tab) else {
        return false;
    };
    let Some(owner) = DesktopWorkspace::owner(source_tab, cx) else {
        return false;
    };
    owner
        .update(cx, |_, window, cx| {
            view.update(cx, |studio, cx| try_claim_drag(studio, window, point, cx))
        })
        .unwrap_or(false)
}

fn apply_drag_effects(effects: Vec<ItemDragEffect>, cx: &mut App) {
    for effect in effects {
        if let ItemDragEffect::ActivateTab { window, tab } = effect {
            let router = cx.global_mut::<ItemDragRouter>();
            let phase = PressPhase::Activating(window, tab);
            router.press.as_mut().unwrap().tracking.phase = phase;
            let drag_gen = router.drag_gen;
            cx.defer(move |cx| {
                if !cx.try_global::<ItemDragRouter>().is_some_and(|r| {
                    r.drag_gen == drag_gen
                        && r.press.as_ref().is_some_and(|p| p.tracking.phase == phase)
                }) {
                    return;
                }
                collect_native_input(cx);
                if press_release(cx).is_some() {
                    finish_ready_release(cx);
                    return;
                }
                let _ = open_routing::hydrate_tab_if_lazy(window, tab, cx);
                window_host::activate(window, tab, cx);
                if let Some(handle) = DesktopWorkspace::owner(tab, cx) {
                    let _ = handle.update(cx, |_, win, _| win.activate_window());
                }
                let router = cx.global_mut::<ItemDragRouter>();
                if router.drag_gen == drag_gen
                    && let Some(press) = router.press.as_mut()
                    && press.tracking.phase == phase
                {
                    press.tracking.phase = PressPhase::Claimed;
                }
                collect_native_input(cx);
                finish_ready_release(cx);
            });
        }
    }
}

fn cancel_press(reason: CancelReason, borrowed_tab: Option<TabId>, cx: &mut App) {
    cx.global_mut::<ItemDragRouter>().machine.cancel(reason);
    if let Some(press) = end_press(cx)
        && matches!(press.tracking.phase, PressPhase::Armed | PressPhase::ClaimPending)
        && borrowed_tab != Some(press.source_tab)
    {
        // Without a GPUI mouse-up, the original local move preview also needs to be cleared.
        cx.defer(move |cx| {
            if cx
                .global::<ItemDragRouter>()
                .press
                .as_ref()
                .is_some_and(|p| p.source_tab == press.source_tab)
            {
                return;
            }
            let Some(view) = cx.global::<DesktopWorkspace>().view(press.source_tab) else {
                return;
            };
            if let Some(owner) = DesktopWorkspace::owner(press.source_tab, cx) {
                let _ = owner.update(cx, |_, window, cx| {
                    view.update(cx, |studio, cx| {
                        if studio.session.stamp() == press.source_session
                            && studio.core.active_item_drag().is_some()
                        {
                            studio.dispatch_event(Event::PointerCancel, window, cx);
                            if studio.sync_cursor(window) {
                                cx.notify();
                            }
                        }
                    });
                });
            }
        });
    }
    cx.global_mut::<ItemDragRouter>().active_payload = None;
    let _ = notify_feedback_changes(None, cx);
}

/// Notify any `Studio` whose drag-feedback overlay changed. Returns `true` when
/// `skip_borrowed_tab` itself needs a `cx.notify()` on the caller's currently-borrowed `Studio`.
fn notify_feedback_changes(skip_borrowed_tab: Option<TabId>, cx: &mut App) -> bool {
    if !cx.has_global::<ItemDragRouter>() {
        return false;
    }
    let next_tab = match cx.global::<ItemDragRouter>().machine.feedback() {
        ItemDragFeedback::CopyHere { tab, .. } | ItemDragFeedback::Rejected { tab, .. } => {
            Some(tab)
        }
        ItemDragFeedback::HoveringTab { .. } | ItemDragFeedback::None => None,
    };
    let prev_tab = std::mem::replace(
        &mut cx.global_mut::<ItemDragRouter>().last_feedback_tab,
        next_tab,
    );
    let notify_borrowed = skip_borrowed_tab.is_some()
        && (prev_tab == skip_borrowed_tab || next_tab == skip_borrowed_tab);
    let mut to_notify = Vec::new();
    if let Some(t) = prev_tab
        && Some(t) != skip_borrowed_tab
    {
        to_notify.push(t);
    }
    if let Some(t) = next_tab
        && Some(t) != skip_borrowed_tab
        && !to_notify.contains(&t)
    {
        to_notify.push(t);
    }
    if !to_notify.is_empty() {
        cx.defer(move |cx| {
            let views: Vec<Entity<Studio>> = cx
                .try_global::<DesktopWorkspace>()
                .map(|ws| to_notify.iter().filter_map(|&tab| ws.view(tab)).collect())
                .unwrap_or_default();
            for view in views {
                view.update(cx, |_, cx| cx.notify());
            }
        });
    }
    notify_borrowed
}

// ---------------------------------------------------------------------------
// Strict copy submission & ordered delivery (`services::transfer`)
// ---------------------------------------------------------------------------

/// Ensure `target_session` is registered in `ItemDragRouter::delivery` under its current
/// `(session_id, generation)` stamp and return a `SessionSender`.
fn register_delivery_sender(
    session_id: u64,
    generation: u64,
    owner: Option<WindowId>,
    mounted: bool,
    cx: &mut App,
) -> crate::services::delivery::SessionSender {
    let router = cx.global_mut::<ItemDragRouter>();
    let existing = router.delivery.sender(session_id);
    if let Some(sender) = existing
        && sender.stamp() == SessionStamp::new(session_id, generation)
    {
        router.delivery.set_owner(session_id, owner, mounted);
        return sender;
    }
    router
        .delivery
        .register(session_id, generation, owner, mounted)
}

/// Compute a valid placement viewport for `target_session`: uses its cached `scene.size` once
/// mounted, or falls back to `owner_window_size` (and finally [`DEFAULT_UNMOUNTED_WINDOW_SIZE`])
/// for a restored tab hydrated in the background before its first mount (`scene.size == [0, 0]`).
pub(crate) fn effective_target_viewport(
    target_session: &BoardSession,
    owner_window_size: Option<[f32; 2]>,
) -> [f64; 4] {
    if target_session.scene.size[0] >= 1.0 && target_session.scene.size[1] >= 1.0 {
        return target_session.viewport_area();
    }
    let fallback = owner_window_size
        .filter(|s| s[0] >= 1.0 && s[1] >= 1.0)
        .unwrap_or(DEFAULT_UNMOUNTED_WINDOW_SIZE);
    target_session.viewport_area_for_size(fallback)
}

/// Validate and submit an already-captured drag `Snapshot` directly into a borrowed target `Studio`.
#[allow(clippy::too_many_arguments)]
fn submit_snapshot_into_studio(
    source: TransferSource,
    snapshot: Snapshot,
    target_window: WindowId,
    target_studio: &mut Studio,
    client: [f32; 2],
    viewport_override: Option<[f64; 4]>,
    explicit_notice: Option<(TabId, String)>,
    cx: &mut App,
) -> Result<(), TransferFailure> {
    if target_studio.session.is_closed() || target_studio.core.board().is_none() {
        return Err(TransferFailure::TargetNotEditable(
            tr("No board is open.").into_owned(),
        ));
    }
    if has_blocking_modal(&target_studio.core) {
        return Err(TransferFailure::TargetNotEditable(
            tr("Close the open dialog before copying items here.").into_owned(),
        ));
    }
    if !target_studio.core.accepts_drop() {
        return Err(TransferFailure::TargetNotEditable(
            tr("You can view this board but not edit it.").into_owned(),
        ));
    }
    let Some(target_board) = target_studio
        .core
        .board_id()
        .filter(|id| crate::store::transfer::valid_board_id(id))
        .map(str::to_owned)
    else {
        return Err(TransferFailure::TargetNotEditable(
            tr("Target board is unavailable.").into_owned(),
        ));
    };

    let target_cam = target_studio.core.shown_camera();
    let target_zoom = target_cam.zoom;
    let viewport = viewport_override
        .unwrap_or_else(|| effective_target_viewport(&target_studio.session, None));
    let anchor = target_cam.to_world([f64::from(client[0]), f64::from(client[1])]);

    let (library_arc, transfers_arc, library_root, root_generation) = {
        let router = cx.global::<ItemDragRouter>();
        let lib = router.library.lock().unwrap();
        if lib.migrating() {
            return Err(TransferFailure::LibraryMigrating);
        }
        (
            router.library.clone(),
            router.transfers.clone(),
            lib.root().to_path_buf(),
            lib.generation(),
        )
    };
    if source.library_root != library_root || source.root_generation != root_generation {
        return Err(TransferFailure::LibraryRootChanged);
    }

    let target_stamp = target_studio.session.stamp();
    let seq = target_studio.session.ordered_drops.submit();
    let request = TransferRequest {
        seq,
        source,
        target: TransferTarget {
            session: target_stamp,
            board: target_board,
            library_root,
            root_generation,
            target_zoom,
            viewport,
            anchor,
        },
        snapshot,
    };

    let sender = register_delivery_sender(
        target_stamp.session_id,
        target_stamp.generation,
        Some(target_window),
        target_studio.mounted.is_some(),
        cx,
    );
    if let Some(notice) = explicit_notice {
        cx.global_mut::<ItemDragRouter>()
            .explicit_notices
            .insert((target_stamp.session_id, seq), notice);
    }
    transfer::spawn_transfer(request, sender, library_arc, transfers_arc)
}

/// Submit an already-captured drag `Snapshot` into a target tab that is NOT currently borrowed.
fn submit_snapshot_to_tab(
    source: TransferSource,
    snapshot: Snapshot,
    target_window: WindowId,
    target_tab: TabId,
    client: [f32; 2],
    cx: &mut App,
) {
    let target_view = cx
        .try_global::<DesktopWorkspace>()
        .and_then(|ws| ws.tabs.tab(target_tab)?.slot().handle().cloned());
    let Some(target_view) = target_view else {
        return;
    };
    let owner_window_size = query_owner_window_size(target_window, target_tab, cx);
    let result = target_view.update(cx, |target_studio, cx| {
        let vp = effective_target_viewport(&target_studio.session, owner_window_size);
        submit_snapshot_into_studio(
            source,
            snapshot,
            target_window,
            target_studio,
            client,
            Some(vp),
            None,
            cx,
        )
    });
    if let Err(failure) = result {
        target_view.update(cx, |s, cx| s.set_error(failure.user_message(), cx));
    }
}

/// Query valid logical bounds for `target_tab`'s owning window before mutating an unmounted target.
fn query_owner_window_size(
    target_window: WindowId,
    target_tab: TabId,
    cx: &mut App,
) -> Option<[f32; 2]> {
    if let Some(handle) = DesktopWorkspace::owner(target_tab, cx)
        && let Ok(size) = handle.update(cx, |_, window, _| {
            let s = window.viewport_size();
            [f32::from(s.width), f32::from(s.height)]
        })
        && size[0] >= 1.0
        && size[1] >= 1.0
    {
        return Some(size);
    }
    if let Some(active) = DesktopWorkspace::active_view(target_window, cx) {
        let size = active.read(cx).size;
        if size[0] >= 1.0 && size[1] >= 1.0 {
            return Some(size);
        }
    }
    None
}

/// Candidate info for one non-source tab evaluated by [`collect_copy_targets`].
struct CopyTargetInfo {
    board_visible: bool,
    accepts_drop: bool,
    board_id: Option<String>,
    title: Option<String>,
}

/// Pure target-enumeration helper that guarantees `read_tab` is NEVER invoked for `source`
/// (preventing GPUI double-lease panics when called while `source`'s `Studio` is borrowed).
fn collect_copy_targets<I, F>(
    source: TabId,
    source_board: Option<&str>,
    tabs: I,
    mut read_tab: F,
) -> Vec<(TabId, String)>
where
    I: IntoIterator<Item = TabId>,
    F: FnMut(TabId) -> Option<CopyTargetInfo>,
{
    let mut out = Vec::new();
    for tab_id in tabs {
        if tab_id == source {
            continue;
        }
        let Some(info) = read_tab(tab_id) else {
            continue;
        };
        if !info.board_visible || !info.accepts_drop {
            continue;
        }
        if source_board.is_some() && info.board_id.as_deref() == source_board {
            continue;
        }
        let title = info
            .title
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| tr("Untitled board").into_owned());
        out.push((tab_id, title));
    }
    out
}

/// Explicit fallback: list all other open live editable boards across every window for the item
/// context menu ("Copy to {board}").
///
/// Accepts `source_board` from the already-borrowed `Studio` and never reads `source`'s entity.
pub(crate) fn copy_targets_for(
    source: TabId,
    source_board: Option<&str>,
    cx: &App,
) -> Vec<(TabId, String)> {
    let Some(ws) = cx.try_global::<DesktopWorkspace>() else {
        return Vec::new();
    };
    let tab_ids: Vec<TabId> = ws.tabs.tabs().map(|tab| tab.id()).collect();
    collect_copy_targets(source, source_board, tab_ids, |tab_id| {
        let handle = ws.tabs.tab(tab_id)?.slot().handle()?;
        let studio = handle.read(cx);
        Some(CopyTargetInfo {
            board_visible: studio.core.board_visible(),
            accepts_drop: studio.core.accepts_drop(),
            board_id: studio.core.board_id().map(str::to_owned),
            title: studio.core.board().map(|b| b.title().to_owned()),
        })
    })
}

/// Bounded height for the scrollable `"Copy to {board}"` section inside the item context menu.
pub(crate) fn copy_targets_list_max_h() -> f32 {
    (MAX_VISIBLE_COPY_TARGETS as f32) * (theme::CTL_SM + theme::SPACE_1)
}

/// Number of `"Copy to {board}"` targets that `ui_view` will append to `tree` in `Panel::ContextMenu`.
pub(crate) fn item_context_menu_target_count(
    studio: &Studio,
    tree: &ref_core::ui::Node,
    cx: &App,
) -> usize {
    if tree.id != "ctx:item"
        || !studio.tabs_enabled()
        || !studio.core.board_visible()
        || studio.core.selection().is_empty()
    {
        return 0;
    }
    copy_targets_for(studio.tab, studio.core.board_id(), cx).len()
}

/// Measured position and bounded height for a context menu popup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ContextMenuLayout {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) max_h: f32,
}

/// Exact height of a menu node's children inside `Widget::Menu` (`flex_col`, `gap(SPACE_1)`).
pub(crate) fn estimate_menu_content_height(node: &ref_core::ui::Node) -> f32 {
    let divider_h = theme::BORDER_W + theme::SPACE_4 * 2.0;
    let row_h = theme::CTL_SM;
    let head_h = 22.0;
    let mut total = 0.0_f32;
    for (i, child) in node.children.iter().enumerate() {
        if i > 0 {
            total += theme::SPACE_1;
        }
        total += match &child.widget {
            ref_core::ui::Widget::Divider => divider_h,
            ref_core::ui::Widget::Text { .. } if child.id == "ctx:head" || child.id.starts_with("ctx:sec:") => head_h,
            ref_core::ui::Widget::Row { .. } if child.id == "ctx:reactions" => theme::CTL_SM + theme::SPACE_3 + theme::SPACE_5,
            ref_core::ui::Widget::Row { .. } => child
                .children
                .iter()
                .map(estimate_menu_content_height)
                .fold(0.0_f32, f32::max),
            ref_core::ui::Widget::Stack { .. } => estimate_menu_content_height(child),
            _ => row_h,
        };
    }
    total
}

/// Outer panel height of a menu surface: sum of its rows and gaps plus top/bottom padding and border.
pub(crate) fn menu_panel_height(node: &ref_core::ui::Node) -> f32 {
    estimate_menu_content_height(node) + 2.0 * (theme::SPACE_5 + theme::BORDER_W)
}

/// Compute context-menu screen placement and bounded height, including any appended
/// `"Copy to {board}"` rows so the menu shifts upward near the bottom edge within an 8px margin.
pub(crate) fn context_menu_layout(
    pos: [f32; 2],
    window_size: [f32; 2],
    min_top: f32,
    width: f32,
    tree: &ref_core::ui::Node,
    extra_targets: usize,
) -> ContextMenuLayout {
    let divider_h = theme::BORDER_W + theme::SPACE_4 * 2.0 + theme::SPACE_1;
    let row_h = theme::CTL_SM + theme::SPACE_1;
    let core_h = estimate_menu_content_height(tree);
    let targets_h = if extra_targets > 0 {
        let visible_targets = extra_targets.min(MAX_VISIBLE_COPY_TARGETS) as f32;
        divider_h + visible_targets * row_h
    } else {
        0.0
    };
    let padding = theme::SPACE_5 * 2.0 + theme::BORDER_W * 2.0;
    let raw_est_h = core_h + targets_h + padding;

    let margin = theme::SPACE_8;
    let avail_h = (window_size[1] - min_top - margin).max(0.0);
    let est_h = raw_est_h.min(avail_h);

    let left = pos[0].clamp(
        margin,
        (window_size[0] - width - margin).max(margin),
    );
    let max_top = (window_size[1] - est_h - margin).max(min_top);
    let top = pos[1].clamp(min_top, max_top);
    let max_h = (window_size[1] - top - margin).max(0.0);

    ContextMenuLayout { left, top, max_h }
}

/// Explicit fallback: copy the current selection of `source_tab` into the center of `target_tab`'s
/// viewport via `services::transfer`. Drained from both `DesktopWorkspace::take_tab_transfers()`
/// (tab strip context menu) and the item context menu in `ui_view.rs`.
pub(crate) fn copy_selection_to_tab(source_tab: TabId, target_tab: TabId, cx: &mut App) {
    if source_tab == target_tab || !cx.has_global::<ItemDragRouter>() {
        return;
    }
    let (source_view, target_view, target_window) = {
        let Some(ws) = cx.try_global::<DesktopWorkspace>() else {
            return;
        };
        let src = ws.tabs.tab(source_tab).and_then(|t| t.slot().handle().cloned());
        let dst = ws.tabs.tab(target_tab).and_then(|t| t.slot().handle().cloned());
        let dst_win = ws.tabs.locate(target_tab).map(|loc| loc.window);
        (src, dst, dst_win)
    };
    let Some(source_view) = source_view else {
        return;
    };
    let Some((target_view, target_window)) = target_view.zip(target_window) else {
        source_view.update(cx, |s, cx| {
            s.set_error(tr("Target board is unavailable.").into_owned(), cx);
        });
        return;
    };

    // Snapshot committed selection from source centered on its world bounding box so the copied
    // items land centered in the target board's viewport.
    let source_snapshot = {
        let src = source_view.read(cx);
        if src.session.is_closed() || !src.core.board_visible() {
            Err(TransferFailure::SourceUnavailable(
                tr("You do not have access to copy from this board.").into_owned(),
            ))
        } else {
            let mut snap = core_transfer::snapshot(&src.core, [0.0, 0.0]).ok_or_else(|| {
                TransferFailure::InvalidSnapshot(tr("Nothing is selected to copy.").into_owned())
            });
            if let Ok(ref mut s) = snap {
                s.grab_offset = [
                    s.bounds[2] * s.source_zoom * 0.5,
                    s.bounds[3] * s.source_zoom * 0.5,
                ];
            }
            snap.and_then(|snapshot| {
                let router = cx.global::<ItemDragRouter>();
                let lib = router.library.lock().unwrap();
                if lib.migrating() {
                    return Err(TransferFailure::LibraryMigrating);
                }
                Ok((
                    TransferSource {
                        session: src.session.stamp(),
                        board: snapshot.source_board.clone(),
                        library_root: lib.root().to_path_buf(),
                        root_generation: lib.generation(),
                    },
                    snapshot,
                ))
            })
        }
    };

    let (source, snapshot) = match source_snapshot {
        Ok(pair) => pair,
        Err(failure) => {
            source_view.update(cx, |s, cx| s.set_error(failure.user_message(), cx));
            return;
        }
    };

    // Capture valid owning-window bounds BEFORE computing placement so an unmounted
    // background-hydrated tab (whose `scene.size` is still `[0, 0]`) never clamps to `1 × 1`.
    let owner_window_size = query_owner_window_size(target_window, target_tab, cx);
    let target_title = {
        let dst = target_view.read(cx);
        dst.core
            .board()
            .map(|b| b.title().trim().to_owned())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| tr("Untitled board").into_owned())
    };
    let result = target_view.update(cx, |target_studio, cx| {
        let vp = effective_target_viewport(&target_studio.session, owner_window_size);
        let center_client = [
            (vp[0] + vp[2] * 0.5) as f32,
            (vp[1] + vp[3] * 0.5) as f32,
        ];
        submit_snapshot_into_studio(
            source,
            snapshot,
            target_window,
            target_studio,
            center_client,
            Some(vp),
            Some((source_tab, target_title)),
            cx,
        )
    });
    if let Err(failure) = result {
        source_view.update(cx, |s, cx| s.set_error(failure.user_message(), cx));
    }
}

/// Apply a released batch of [`OrderedDrop`]s in exact submission order, checking EACH transfer's
/// own [`TransferSource`] immediately before publication and resolving per-`seq` explicit notices
/// strictly from that transfer's individual commit result.
pub(crate) fn commit_released_outcomes(
    outcomes: Vec<OrderedDrop>,
    target_session: &mut BoardSession,
    target_window: Option<WindowId>,
    library: &mut LibraryCoordinator,
    explicit_notices: &mut HashMap<(u64, u64), (TabId, String)>,
    mut source_check: impl FnMut(&TransferSource) -> Result<(), TransferFailure>,
    now: Instant,
) -> (
    RoutedEffects<WindowId>,
    Vec<(TabId, String)>,
    Vec<(u64, Result<TransferCommit, TransferFailure>)>,
) {
    let target_session_id = target_session.id();
    let mut routed = RoutedEffects::default();
    let mut confirmed_notices = Vec::new();
    let mut per_seq_results = Vec::new();

    for outcome in outcomes {
        match outcome {
            OrderedDrop::Transfer(prepared) => {
                let seq = prepared.seq;
                let check = source_check(&prepared.source);
                let (item_routed, mut results) = transfer::apply_ready_outcomes(
                    vec![OrderedDrop::Transfer(prepared)],
                    target_session,
                    target_window,
                    library,
                    |_| check.clone(),
                    now,
                );
                routed.extend(item_routed);
                let result = results.pop().unwrap_or(Err(TransferFailure::SessionStale));
                let notice = explicit_notices.remove(&(target_session_id, seq));
                if result.is_ok()
                    && let Some(n) = notice
                {
                    confirmed_notices.push(n);
                }
                per_seq_results.push((seq, result));
            }
            other => {
                let (item_routed, _) = transfer::apply_ready_outcomes(
                    vec![other],
                    target_session,
                    target_window,
                    library,
                    |_| Ok(()),
                    now,
                );
                routed.extend(item_routed);
            }
        }
    }

    (routed, confirmed_notices, per_seq_results)
}

/// Check live source access for `source` when no target `Studio` is currently borrowed (or using
/// `borrowed_target` when `source` refers to the already-borrowed target session).
fn check_source_access_in_workspace(
    source: &TransferSource,
    borrowed_target: Option<&BoardSession>,
    local_node_id: &str,
    cx: &App,
) -> Result<(), TransferFailure> {
    if let Some(target_session) = borrowed_target
        && target_session.id() == source.session.session_id
    {
        return transfer::check_live_source(Some(target_session), source, local_node_id);
    }
    let source_view = cx.try_global::<DesktopWorkspace>().and_then(|ws| {
        ws.tabs.tabs().find_map(|tab| {
            let slot = tab.slot();
            if slot.session().map(|s| s.get()) == Some(source.session.session_id) {
                slot.handle().cloned()
            } else {
                None
            }
        })
    });
    match source_view {
        Some(view) => {
            let src = view.read(cx);
            transfer::check_live_source(Some(&src.session), source, local_node_id)
        }
        None => transfer::check_live_source(None, source, local_node_id),
    }
}

fn schedule_send_flush(target_view: Entity<Studio>, wait: Duration, cx: &mut App) {
    let weak_target = target_view.downgrade();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        let _ = cx.update(|cx| {
            if let Some(view) = weak_target.upgrade() {
                view.update(cx, |studio, cx| {
                    studio.session.clear_send_timer();
                    let routed = delivery::flush_pending_edits::<WindowId>(
                        &mut studio.session,
                        Instant::now(),
                        SEND_GAP,
                    );
                    for bg in routed.background {
                        if let BackgroundEffect::Net(out) = bg {
                            studio.services.run_net(out);
                        }
                    }
                    cx.notify();
                });
            }
        });
    })
    .detach();
}

fn push_copied_notices(notices: Vec<(TabId, String)>, cx: &mut App) {
    for (source_tab, target_title) in notices {
        let source_view = cx
            .try_global::<DesktopWorkspace>()
            .and_then(|ws| ws.tabs.tab(source_tab)?.slot().handle().cloned());
        if let Some(view) = source_view {
            view.update(cx, |studio, cx| {
                studio
                    .core
                    .push_notice(trf("Copied to {board}", &[("board", &target_title)]), "");
                cx.notify();
            });
        }
    }
}

/// Apply a single buffered `OrderedDrop::Transfer` released when an earlier OS drop completes on
/// `studio`'s unified `session.ordered_drops` queue.
pub(crate) fn apply_released_transfer_in_studio(
    studio: &mut Studio,
    prepared: PreparedTransfer,
    cx: &mut Context<Studio>,
) {
    if !cx.has_global::<ItemDragRouter>() {
        return;
    }
    let config_root = studio.config_root.clone();
    let local_node_id = DesktopDevice::new(&config_root).node_id();
    let check = check_source_access_in_workspace(
        &prepared.source,
        Some(&studio.session),
        &local_node_id,
        cx,
    );
    let target_window = cx
        .try_global::<DesktopWorkspace>()
        .and_then(|ws| ws.tabs.locate(studio.tab))
        .map(|loc| loc.window);
    let library_arc = cx.global::<ItemDragRouter>().library.clone();
    let mut explicit_notices = std::mem::take(&mut cx.global_mut::<ItemDragRouter>().explicit_notices);
    let (routed, confirmed_notices, _) = {
        let mut lib = library_arc.lock().unwrap();
        commit_released_outcomes(
            vec![OrderedDrop::Transfer(prepared)],
            &mut studio.session,
            target_window,
            &mut lib,
            &mut explicit_notices,
            |_| check.clone(),
            Instant::now(),
        )
    };
    cx.global_mut::<ItemDragRouter>().explicit_notices = explicit_notices;

    for bg in routed.background {
        if let BackgroundEffect::Net(out) = bg {
            studio.services.run_net(out);
        }
    }
    if let Some(wait) = routed.arm_send_timer {
        let target_view = cx.entity().clone();
        cx.defer(move |cx| schedule_send_flush(target_view, wait, cx));
    }
    if studio.mounted.is_some() && studio.sent {
        studio.send_all();
    }
    #[cfg(target_os = "macos")]
    {
        studio.menu_dirty = true;
    }
    cx.notify();

    if !confirmed_notices.is_empty() {
        cx.defer(move |cx| push_copied_notices(confirmed_notices, cx));
    }
}

/// Drain ready `DeliveryHub` envelopes for `target_session_id` and apply every released
/// `OrderedDrop` in exact submission order, checking each transfer's actual source immediately
/// before publication and resolving explicit-copy notices strictly per sequence.
fn drain_transfer_delivery(target_session_id: u64, cx: &mut App) {
    let (target_view, target_window, config_root) = {
        let Some(ws) = cx.try_global::<DesktopWorkspace>() else {
            return;
        };
        let found = ws.tabs.tabs().find_map(|tab| {
            let slot = tab.slot();
            if slot.session().map(|s| s.get()) == Some(target_session_id) {
                let loc = ws.tabs.locate(tab.id())?;
                Some((slot.handle()?.clone(), loc.window))
            } else {
                None
            }
        });
        let Some((view, win)) = found else {
            return;
        };
        (view, win, ws.config_root.clone())
    };

    let events = target_view.update(cx, |target_studio, cx| {
        cx.global_mut::<ItemDragRouter>()
            .delivery
            .drain_for_session(&target_studio.session, None)
    });
    if events.is_empty() {
        return;
    }

    let local_node_id = DesktopDevice::new(&config_root).node_id();
    let library_arc = cx.global::<ItemDragRouter>().library.clone();
    let mut pending_notices: Vec<(TabId, String)> = Vec::new();

    for event in events {
        // An off-thread failure can never emit "Copied": prune its explicit notice immediately.
        // A `TransferPrepared` keeps its notice until `DropOrder` releases and commits that `seq`.
        if let SessionEvent::TransferFailed { seq, .. } = &event {
            cx.global_mut::<ItemDragRouter>()
                .explicit_notices
                .remove(&(target_session_id, *seq));
        }

        let current_root = library_arc.lock().unwrap().root().to_path_buf();
        let (stale, mut ready_outcomes, event_arm_wait) = target_view.update(cx, |target_studio, cx| {
            let stamp = target_studio.session.stamp();
            let delivered = delivery::deliver_event(
                &mut target_studio.session,
                stamp,
                event,
                Some(target_window),
                &current_root,
                Instant::now(),
            );
            match delivered {
                DeliveryResult::DroppedStale | DeliveryResult::DroppedStaleBinding => {
                    (true, Vec::new(), None)
                }
                DeliveryResult::Delivered { routed, follow_up } => {
                    for bg in routed.background {
                        if let BackgroundEffect::Net(out) = bg {
                            target_studio.services.run_net(out);
                        }
                    }
                    let mut ready = Vec::new();
                    for item in follow_up {
                        if let DeliveryFollowUp::ReadyDrops(outcomes) = item {
                            ready.extend(outcomes);
                        }
                    }
                    cx.notify();
                    (false, ready, routed.arm_send_timer)
                }
            }
        });

        if stale {
            cx.global_mut::<ItemDragRouter>()
                .explicit_notices
                .retain(|&(sid, _), _| sid != target_session_id);
            continue;
        }
        if let Some(wait) = event_arm_wait {
            schedule_send_flush(target_view.clone(), wait, cx);
        }

        // Apply each released `OrderedDrop` individually in exact `DropOrder` sequence so every
        // transfer's actual source grant is rechecked immediately before its own publication.
        for outcome in ready_outcomes.drain(..) {
            let precheck = match &outcome {
                OrderedDrop::Transfer(prepared)
                    if prepared.source.session.session_id != target_session_id =>
                {
                    Some(check_source_access_in_workspace(
                        &prepared.source,
                        None,
                        &local_node_id,
                        cx,
                    ))
                }
                _ => None,
            };

            let mut explicit_notices =
                std::mem::take(&mut cx.global_mut::<ItemDragRouter>().explicit_notices);
            let (arm_wait, confirmed) = target_view.update(cx, |target_studio, cx| {
                let resolved_check = match (&precheck, &outcome) {
                    (Some(res), _) => res.clone(),
                    (None, OrderedDrop::Transfer(prepared)) => transfer::check_live_source(
                        Some(&target_studio.session),
                        &prepared.source,
                        &local_node_id,
                    ),
                    (None, _) => Ok(()),
                };
                let mut lib = library_arc.lock().unwrap();
                let (routed, confirmed, _) = commit_released_outcomes(
                    vec![outcome],
                    &mut target_studio.session,
                    Some(target_window),
                    &mut lib,
                    &mut explicit_notices,
                    |_| resolved_check.clone(),
                    Instant::now(),
                );
                drop(lib);

                for bg in routed.background {
                    if let BackgroundEffect::Net(out) = bg {
                        target_studio.services.run_net(out);
                    }
                }
                if target_studio.mounted.is_some() && target_studio.sent {
                    target_studio.send_all();
                }
                #[cfg(target_os = "macos")]
                {
                    target_studio.menu_dirty = true;
                }
                cx.notify();
                (routed.arm_send_timer, confirmed)
            });
            cx.global_mut::<ItemDragRouter>().explicit_notices = explicit_notices;

            pending_notices.extend(confirmed);
            if let Some(wait) = arm_wait {
                schedule_send_flush(target_view.clone(), wait, cx);
            }
        }
    }

    push_copied_notices(pending_notices, cx);
}

// ---------------------------------------------------------------------------
// Visual copy feedback overlay (rendered inside the hovered target `Studio`)
// ---------------------------------------------------------------------------

/// Render copy/reject feedback on `studio` while a cross-board item drag hovers its canvas.
pub(crate) fn render_overlay(studio: &Studio, cx: &App) -> Vec<AnyElement> {
    if studio.bare || studio.gallery {
        return Vec::new();
    }
    let Some(router) = cx.try_global::<ItemDragRouter>() else {
        return Vec::new();
    };
    match router.machine.feedback() {
        ItemDragFeedback::CopyHere { tab, client, count, .. } if tab == studio.tab => {
            let label = if count == 1 {
                tr("Copy 1 item").into_owned()
            } else {
                let n = count.to_string();
                trf("Copy {count} items", &[("count", &n)])
            };
            let strip_top = tab_strip::offset(studio);
            let pill_x = (client[0] + 16.0).clamp(theme::SPACE_12, (studio.size[0] - 180.0).max(theme::SPACE_12));
            let pill_y = (client[1] + 16.0).clamp(
                strip_top + theme::SPACE_12,
                (studio.size[1] - 44.0).max(strip_top + theme::SPACE_12),
            );
            vec![
                // Subtle accent frame inset below the tab strip indicating an editable drop target.
                div()
                    .absolute()
                    .top(px(strip_top + theme::SPACE_6))
                    .left(px(theme::SPACE_6))
                    .right(px(theme::SPACE_6))
                    .bottom(px(theme::SPACE_6))
                    .rounded(px(theme::R_MD))
                    .border_2()
                    .border_color(col(theme::ACCENT_BORDER))
                    .into_any_element(),
                div()
                    .absolute()
                    .left(px(pill_x))
                    .top(px(pill_y))
                    .h(px(theme::CTL_SM))
                    .px(px(theme::SPACE_10))
                    .rounded(px(theme::R_SM))
                    .bg(col(theme::ISLAND_SOLID_FLOAT))
                    .border_1()
                    .border_color(col(theme::ACCENT_BORDER))
                    .shadow(ui_view::shadows_with_spec(&theme::SHADOW_POPOVER))
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_6))
                    .child(
                        svg()
                            .path("copy.svg")
                            .size(px(theme::ICO_XS))
                            .flex_shrink_0()
                            .text_color(col(theme::ACCENT)),
                    )
                    .child(
                        ui_view::style_text(div(), theme::TYPE_CAPTION_STRONG)
                            .text_color(col(theme::INK_STRONG))
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .into_any_element(),
            ]
        }
        ItemDragFeedback::Rejected { tab, client, reason, .. } if tab == studio.tab => {
            let label = match reason {
                RejectReason::ReadOnly => tr("You can view this board but not edit it.").into_owned(),
                _ => tr("Cannot copy here").into_owned(),
            };
            let strip_top = tab_strip::offset(studio);
            let pill_x = (client[0] + 16.0).clamp(theme::SPACE_12, (studio.size[0] - 220.0).max(theme::SPACE_12));
            let pill_y = (client[1] + 16.0).clamp(
                strip_top + theme::SPACE_12,
                (studio.size[1] - 44.0).max(strip_top + theme::SPACE_12),
            );
            vec![
                div()
                    .absolute()
                    .left(px(pill_x))
                    .top(px(pill_y))
                    .h(px(theme::CTL_SM))
                    .px(px(theme::SPACE_10))
                    .rounded(px(theme::R_SM))
                    .bg(col(theme::ISLAND_SOLID_FLOAT))
                    .border_1()
                    .border_color(col(theme::LINE_STRONG))
                    .shadow(ui_view::shadows_with_spec(&theme::SHADOW_POPOVER))
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_6))
                    .child(
                        ui_view::style_text(div(), theme::TYPE_CAPTION_MEDIUM)
                            .text_color(col(theme::MUTED))
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .into_any_element(),
            ]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{TabSlot, Workspace};
    use crate::workspace::drag::HOVER_ACTIVATE;

    fn make_ids() -> (WindowId, WindowId, TabId, TabId, TabId) {
        let mut ws = Workspace::<()>::new();
        let w1 = ws.create_window();
        let w2 = ws.create_window();
        let t1 = ws.add_tab(w1, TabSlot::Home).unwrap();
        let t2 = ws.add_tab(w1, TabSlot::Home).unwrap();
        let t3 = ws.add_tab(w2, TabSlot::Home).unwrap();
        (w1, w2, t1, t2, t3)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn sample_meta(w1: WindowId, t1: TabId) -> ClaimedMeta {
        ClaimedMeta {
            source_window: w1,
            source_tab: t1,
            source_board: Some("board-a".into()),
            grab_screen: [200.0, 200.0],
            item_count: 2,
        }
    }

    #[test]
    fn should_claim_only_past_slop_and_when_crossing_into_strip_or_other_window() {
        let (w1, w2, t1, t2, t3) = make_ids();
        let before_slop = ItemDragInfo {
            start_screen: [200.0, 46.0],
            past_slop: false,
            copy_only: false,
        };
        let strip_probe = TargetProbe::StripTab { window: w1, tab: t2, is_active_live: false };
        // Tiny 2 px jitter near top of canvas must not claim a click.
        assert!(!should_claim_drag(w1, before_slop, [200.0, 44.0], &strip_probe));

        // Same-window canvas move stays on normal State::Move even past slop.
        let past_slop = ItemDragInfo {
            start_screen: [200.0, 200.0],
            past_slop: true,
            copy_only: false,
        };
        let same_canvas = TargetProbe::Canvas {
            window: w1,
            tab: t1,
            client: [300.0, 250.0],
            status: CanvasStatus::SameBoard,
        };
        assert!(!should_claim_drag(w1, past_slop, [300.0, 250.0], &same_canvas));

        // Crossing into the window's tab strip claims Move and DragCopyOnly alike.
        assert!(should_claim_drag(w1, past_slop, [200.0, 20.0], &strip_probe));
        let copy_only = ItemDragInfo {
            start_screen: [200.0, 200.0],
            past_slop: true,
            copy_only: true,
        };
        assert!(should_claim_drag(w1, copy_only, [200.0, 20.0], &strip_probe));

        // Crossing into another window's canvas claims immediately.
        let other_canvas = TargetProbe::Canvas {
            window: w2,
            tab: t3,
            client: [120.0, 140.0],
            status: CanvasStatus::Editable,
        };
        assert!(should_claim_drag(w1, past_slop, [120.0, 140.0], &other_canvas));
        assert!(should_claim_drag(w1, copy_only, [120.0, 140.0], &other_canvas));

        // Outside every window never claims.
        assert!(!should_claim_drag(w1, past_slop, [-50.0, 200.0], &TargetProbe::Outside));
    }

    #[test]
    fn hovering_inactive_or_lazy_tab_for_350ms_activates_once_and_resets_on_leave() {
        let (w1, _, t1, t2, _) = make_ids();
        let mut machine = ItemDragMachine::new();
        let strip_t2 = TargetProbe::StripTab { window: w1, tab: t2, is_active_live: false };

        assert!(machine.claim(sample_meta(w1, t1), ms(0), strip_t2).is_empty());
        assert_eq!(machine.feedback(), ItemDragFeedback::HoveringTab { window: w1, tab: t2 });
        assert!(machine.poll(ms(349)).is_empty());
        assert_eq!(
            machine.poll(HOVER_ACTIVATE),
            vec![ItemDragEffect::ActivateTab { window: w1, tab: t2 }]
        );
        // Fires at most once while staying on the same tab.
        assert!(machine.poll(ms(900)).is_empty());

        // Leaving to strip chrome clears the timer; returning starts a fresh 350 ms window.
        assert!(machine.moved(ms(1000), TargetProbe::StripChrome { window: w1 }).is_empty());
        assert_eq!(machine.feedback(), ItemDragFeedback::None);
        assert!(machine.moved(ms(1050), strip_t2).is_empty());
        assert!(machine.poll(ms(1399)).is_empty());
        assert_eq!(
            machine.poll(ms(1400)),
            vec![ItemDragEffect::ActivateTab { window: w1, tab: t2 }]
        );
    }

    #[test]
    fn editable_target_commits_once_and_rejected_targets_cancel_cleanly() {
        let (w1, w2, t1, t2, t3) = make_ids();
        let mut machine = ItemDragMachine::new();
        let editable = TargetProbe::Canvas {
            window: w2,
            tab: t3,
            client: [410.0, 320.0],
            status: CanvasStatus::Editable,
        };

        machine.claim(sample_meta(w1, t1), ms(0), editable);
        assert_eq!(
            machine.feedback(),
            ItemDragFeedback::CopyHere { window: w2, tab: t3, client: [410.0, 320.0], count: 2 }
        );
        assert_eq!(
            machine.release(editable),
            vec![ItemDragEffect::CommitDrop {
                target_window: w2,
                target_tab: t3,
                client: [410.0, 320.0],
            }]
        );
        assert!(!machine.is_active());
        // Single-use: a second release emits nothing.
        assert!(machine.release(editable).is_empty());

        // Every blocked surface (Home, Modal, Unauthorized, ReadOnly, StripChrome, StripTab)
        // rejects with its reason and never emits CommitDrop.
        let rejected_cases = [
            (
                TargetProbe::Canvas {
                    window: w2,
                    tab: t3,
                    client: [100.0, 100.0],
                    status: CanvasStatus::Home,
                },
                Some(RejectReason::Home),
            ),
            (
                TargetProbe::Canvas {
                    window: w2,
                    tab: t3,
                    client: [100.0, 100.0],
                    status: CanvasStatus::Modal,
                },
                Some(RejectReason::Modal),
            ),
            (
                TargetProbe::Canvas {
                    window: w2,
                    tab: t3,
                    client: [100.0, 100.0],
                    status: CanvasStatus::Unauthorized,
                },
                Some(RejectReason::Unauthorized),
            ),
            (
                TargetProbe::Canvas {
                    window: w2,
                    tab: t3,
                    client: [100.0, 100.0],
                    status: CanvasStatus::ReadOnly,
                },
                Some(RejectReason::ReadOnly),
            ),
            (
                TargetProbe::StripTab { window: w1, tab: t2, is_active_live: false },
                Some(RejectReason::StripChrome),
            ),
            (TargetProbe::StripChrome { window: w1 }, Some(RejectReason::StripChrome)),
            (
                TargetProbe::Canvas {
                    window: w1,
                    tab: t1,
                    client: [220.0, 220.0],
                    status: CanvasStatus::SameBoard,
                },
                None,
            ),
        ];
        for (probe, expected_reject) in rejected_cases {
            machine.claim(sample_meta(w1, t1), ms(0), probe);
            assert_eq!(
                machine.release(probe),
                vec![ItemDragEffect::Cancel {
                    reason: CancelReason::InvalidTarget,
                    reject: expected_reject,
                }]
            );
        }
    }

    #[test]
    fn escape_and_source_close_cancel_once_and_block_late_drops() {
        let (w1, w2, t1, _, t3) = make_ids();
        let editable = TargetProbe::Canvas {
            window: w2,
            tab: t3,
            client: [200.0, 200.0],
            status: CanvasStatus::Editable,
        };

        let mut escaped = ItemDragMachine::new();
        escaped.claim(sample_meta(w1, t1), ms(0), editable);
        assert_eq!(
            escaped.cancel(CancelReason::Escape),
            vec![ItemDragEffect::Cancel { reason: CancelReason::Escape, reject: None }]
        );
        assert!(!escaped.is_active());
        assert!(escaped.release(editable).is_empty());

        let mut closed = ItemDragMachine::new();
        closed.claim(sample_meta(w1, t1), ms(0), editable);
        assert_eq!(
            closed.cancel(CancelReason::SourceClosed),
            vec![ItemDragEffect::Cancel { reason: CancelReason::SourceClosed, reject: None }]
        );
        assert!(closed.release(editable).is_empty());
    }

    #[test]
    fn classify_probe_uses_tab_strip_hit_geometry() {
        let (w1, _, t1, t2, _) = make_ids();
        let hits = tab_strip::Hits {
            window: w1,
            strip: [0.0, 0.0, 900.0, tab_strip::STRIP_H],
            viewport: [88.0, 4.0, 400.0, 36.0],
            lead: [0.0, 0.0, 88.0, tab_strip::STRIP_H],
            gap: [520.0, 0.0, 372.0, tab_strip::STRIP_H],
            plus: [492.0, 7.0, 30.0, 30.0],
            tabs: vec![(t1, [88.0, 4.0, 150.0, 36.0]), (t2, [242.0, 4.0, 150.0, 36.0])],
            closes: vec![(t1, [214.0, 12.0, 20.0, 20.0]), (t2, [368.0, 12.0, 20.0, 20.0])],
        };

        assert_eq!(
            classify_probe(
                w1,
                [120.0, 20.0],
                Some(&hits),
                tab_strip::STRIP_H,
                Some((t1, true)),
                CanvasStatus::SameBoard
            ),
            TargetProbe::StripTab { window: w1, tab: t1, is_active_live: true }
        );
        assert_eq!(
            classify_probe(
                w1,
                [280.0, 20.0],
                Some(&hits),
                tab_strip::STRIP_H,
                Some((t1, true)),
                CanvasStatus::SameBoard
            ),
            TargetProbe::StripTab { window: w1, tab: t2, is_active_live: false }
        );
        assert_eq!(
            classify_probe(
                w1,
                [500.0, 20.0],
                Some(&hits),
                tab_strip::STRIP_H,
                Some((t1, true)),
                CanvasStatus::SameBoard
            ),
            TargetProbe::StripChrome { window: w1 }
        );
        assert_eq!(
            classify_probe(
                w1,
                [200.0, 120.0],
                Some(&hits),
                tab_strip::STRIP_H,
                Some((t1, true)),
                CanvasStatus::Editable
            ),
            TargetProbe::Canvas {
                window: w1,
                tab: t1,
                client: [200.0, 120.0],
                status: CanvasStatus::Editable,
            }
        );

        // A hover-activated tab may not have republished its strip rectangles yet: a release left
        // on the strip band must still be chrome, never a canvas drop at strip coordinates (QA mac
        // bug 6: the copy landed under the toolbar island instead of at the release point).
        for hits in [None, Some(&hits)] {
            assert_eq!(
                classify_probe(
                    w1,
                    [760.0, 22.0],
                    hits,
                    tab_strip::STRIP_H,
                    Some((t1, true)),
                    CanvasStatus::Editable
                ),
                TargetProbe::StripChrome { window: w1 },
                "a strip-band release never commits a drop"
            );
        }
        // The same point with the strip hidden (single-board, slideshow) is real canvas.
        assert!(matches!(
            classify_probe(w1, [760.0, 22.0], None, 0.0, Some((t1, true)), CanvasStatus::Editable),
            TargetProbe::Canvas { client: [760.0, 22.0], .. }
        ));
    }

    #[test]
    fn has_blocking_modal_detects_dialogs_menus_and_slideshow() {
        let dir = tempfile::tempdir().unwrap();
        let lib_root = Arc::new(std::sync::RwLock::new(dir.path().to_path_buf()));
        let store = crate::store::FileStore::with_roots(dir.path().to_path_buf(), lib_root);
        let mut core = ref_core::Core::new(Box::new(store), 1);
        let mut slide = ref_core::tool::place(ref_core::tool::Tool::Rectangle, [100., 100.], 1., 0)
            .unwrap();
        slide.id = "slide-1".into();
        slide.kind = ref_editor::Kind::Image;
        ref_core::library::create_fixture(&mut core, "Board", vec![slide]);
        assert!(core.board_visible());
        assert!(!has_blocking_modal(&core));

        // Open dialog (Settings).
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(ref_core::action::Action::OpenSettings), &state);
        assert!(has_blocking_modal(&core), "Settings dialog must reject drops");

        let open_state = core.ui_state(false, false);
        core.dispatch(
            Event::Key(ref_core::keys::Chord {
                key: "escape".into(),
                cmd: false,
                ctrl: false,
                alt: false,
                shift: false,
            }),
            &open_state,
        );
        assert!(!has_blocking_modal(&core));

        // Open menu popover (MainMenu).
        let state = core.ui_state(false, false);
        core.dispatch(
            Event::Ui(ref_core::ui::Panel::MainMenu, "menu:top:view".into(), ref_core::ui::Value::Click),
            &state,
        );
        assert!(has_blocking_modal(&core), "Open menu popover must reject drops");
        let open_state = core.ui_state(false, false);
        core.dispatch(Event::Run(ref_core::action::Action::ClosePopover), &open_state);
        assert!(!has_blocking_modal(&core));

        // Slideshow mode.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(ref_core::action::Action::Slideshow), &state);
        assert!(has_blocking_modal(&core), "Slideshow mode must reject drops");
    }

    #[test]
    fn move_handoff_snapshots_committed_state_and_cancels_source_preview_before_up() {
        use crate::session::BoardSession;
        use ref_core::gesture::{Button, Pointer};
        use ref_core::tool::{Tool, place};
        use ref_core::{Capabilities, Core, Platform};
        use std::sync::atomic::AtomicBool;

        let dir = tempfile::tempdir().unwrap();
        let lib_root = Arc::new(std::sync::RwLock::new(dir.path().to_path_buf()));

        // Source board with one unlocked note and one locked note.
        let src_store = crate::store::FileStore::with_roots(dir.path().to_path_buf(), lib_root.clone());
        let mut src_core = Core::new(Box::new(src_store), 1);
        src_core.set_platform(Platform::Mac);
        src_core.set_capabilities(Capabilities::macos());
        let mut note = place(Tool::Note, [100., 100.], 1., 0).unwrap();
        note.id = "src-note".into();
        note.text = "Carry me".into();
        let mut locked = place(Tool::Note, [400., 100.], 1., 1).unwrap();
        locked.id = "src-locked".into();
        locked.locked = true;
        locked.text = "Locked note".into();
        ref_core::library::create_fixture(&mut src_core, "Source", vec![note, locked]);
        let state = src_core.ui_state(false, false);
        src_core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &state);
        let src_session = BoardSession::init(src_core, 10);

        // Target board (editable) at zoom = 0.5.
        let dst_store = crate::store::FileStore::with_roots(dir.path().to_path_buf(), lib_root);
        let mut dst_core = Core::new(Box::new(dst_store), 2);
        dst_core.set_platform(Platform::Mac);
        dst_core.set_capabilities(Capabilities::macos());
        ref_core::library::create_fixture(&mut dst_core, "Target", Vec::new());
        let dst_state = dst_core.ui_state(false, false);
        dst_core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &dst_state);
        dst_core.set_camera(ref_core::camera::Camera { x: 0., y: 0., zoom: 0.5, flip_x: false });
        let mut dst_session = BoardSession::init(dst_core, 11);

        // Start a real State::Move drag on the unlocked note and move it across slop so it previews.
        let mut src_session = src_session;
        let committed_before = src_session.core.board().unwrap().committed("src-note").unwrap().clone();
        let down_at = src_session.core.camera().to_screen([
            committed_before.x + committed_before.width / 2.,
            committed_before.y + committed_before.height / 2.,
        ]);
        let down = Pointer {
            at: down_at,
            button: Button::Left,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks: 1,
            space: false, held: None,
            pressure: None,
        };
        let moved = Pointer { at: [down_at[0] + 60., down_at[1] - 40.], ..down };
        src_session.core.dispatch(Event::PointerDown(down), &state);
        src_session.core.dispatch(Event::PointerMove(moved), &state);
        let drag_info = src_session.core.active_item_drag().expect("State::Move is active");
        assert!(drag_info.past_slop && !drag_info.copy_only);
        assert_ne!(
            src_session.core.board().unwrap().get("src-note").unwrap().x,
            committed_before.x,
            "live preview shifted before hand-off"
        );

        // Hand off: snapshot committed state, cancel source preview, verify late PointerUp commits nothing.
        let (w1, w2, _t1, _, t3) = make_ids();
        let target_probe = TargetProbe::Canvas {
            window: w2,
            tab: t3,
            client: [300., 250.],
            status: CanvasStatus::Editable,
        };
        assert!(should_claim_drag(w1, drag_info, [300., 250.], &target_probe));
        let snapshot = core_transfer::snapshot(&src_session.core, drag_info.start_screen)
            .expect("snapshot committed selection");
        assert_eq!(snapshot.items[0].x, committed_before.x, "snapshot uses committed coords, not preview");

        src_session.core.dispatch(Event::PointerCancel, &state);
        assert!(src_session.core.active_item_drag().is_none());
        assert_eq!(
            src_session.core.board().unwrap().get("src-note").unwrap().x,
            committed_before.x,
            "source preview reverted immediately on hand-off"
        );
        src_session.core.dispatch(Event::PointerUp(moved), &state);
        assert!(
            !src_session.core.board().unwrap().can_undo(),
            "late PointerUp must not commit a source move"
        );

        // Stage + commit onto target board at drop anchor and verify 1-step Undo.
        let mut lib = LibraryCoordinator::new(dir.path());
        let req = TransferRequest {
            seq: dst_session.ordered_drops.submit(),
            source: TransferSource {
                session: src_session.stamp(),
                board: snapshot.source_board.clone(),
                library_root: lib.root().to_path_buf(),
                root_generation: lib.generation(),
            },
            target: TransferTarget {
                session: dst_session.stamp(),
                board: dst_session.core.board_id().unwrap().to_owned(),
                library_root: lib.root().to_path_buf(),
                root_generation: lib.generation(),
                target_zoom: dst_session.core.camera().zoom,
                viewport: dst_session.viewport_area(),
                anchor: dst_session.core.camera().to_world([300., 250.]),
            },
            snapshot,
        };
        let cancel = AtomicBool::new(false);
        let prepared = transfer::stage_request(req, &cancel).expect("stage succeeds");
        let commit = transfer::commit_prepared(prepared, &mut dst_session, |_| Ok(()), &mut lib)
            .expect("commit succeeds");
        assert!(!commit.effects.is_empty());
        assert_eq!(dst_session.core.board().unwrap().items().len(), 1);
        assert_eq!(dst_session.core.board().unwrap().items()[0].text, "Carry me");
        assert!(dst_session.core.board().unwrap().can_undo());

        // Single-step Undo removes the copied bundle cleanly.
        let dst_state_after = dst_session.core.ui_state(false, false);
        dst_session
            .core
            .dispatch(Event::Run(ref_core::action::Action::Undo), &dst_state_after);
        assert!(dst_session.core.board().unwrap().items().is_empty());

        // Locked item starts DragCopyOnly without mutating source.
        let locked_before = src_session.core.board().unwrap().committed("src-locked").unwrap().clone();
        let locked_at = src_session.core.camera().to_screen([
            locked_before.x + locked_before.width / 2.,
            locked_before.y + locked_before.height / 2.,
        ]);
        let l_down = Pointer { at: locked_at, ..down };
        let l_move = Pointer { at: [locked_at[0] + 40., locked_at[1] + 20.], ..down };
        src_session.core.dispatch(Event::PointerDown(l_down), &state);
        src_session.core.dispatch(Event::PointerMove(l_move), &state);
        let locked_drag = src_session.core.active_item_drag().expect("DragCopyOnly armed for locked item");
        assert!(locked_drag.copy_only && locked_drag.past_slop);
        assert!(should_claim_drag(w1, locked_drag, [300., 250.], &target_probe));
        assert_eq!(src_session.core.board().unwrap().get("src-locked").unwrap().x, locked_before.x);
    }

    fn make_test_session(
        dir: &std::path::Path,
        session_id: u64,
        title: &str,
        notes: Vec<(&str, &str, [f64; 2])>,
    ) -> BoardSession {
        use ref_core::tool::{Tool, place};
        use ref_core::{Capabilities, Core, Platform};

        let lib_root = Arc::new(std::sync::RwLock::new(dir.to_path_buf()));
        let store = crate::store::FileStore::with_roots(dir.to_path_buf(), lib_root);
        let mut core = Core::new(Box::new(store), session_id);
        core.set_platform(Platform::Mac);
        core.set_capabilities(Capabilities::macos());
        let nodes: Vec<_> = notes
            .into_iter()
            .enumerate()
            .map(|(i, (id, text, at))| {
                let mut n = place(Tool::Note, at, 1., i).unwrap();
                n.id = id.into();
                n.text = text.into();
                n
            })
            .collect();
        ref_core::library::create_fixture(&mut core, title, nodes);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Viewport([0., 0., 1000., 800.]), &state);
        BoardSession::init(core, session_id)
    }

    fn stage_note_transfer(
        src: &mut BoardSession,
        _note_id: &str,
        dst: &mut BoardSession,
        lib: &LibraryCoordinator,
        anchor: [f64; 2],
    ) -> PreparedTransfer {
        use std::sync::atomic::AtomicBool;

        let state = src.core.ui_state(false, false);
        src.core.dispatch(Event::Run(ref_core::action::Action::SelectAll), &state);
        let snapshot = core_transfer::snapshot(&src.core, [0., 0.]).expect("snapshot");
        let seq = dst.ordered_drops.submit();
        let req = TransferRequest {
            seq,
            source: TransferSource {
                session: src.stamp(),
                board: snapshot.source_board.clone(),
                library_root: lib.root().to_path_buf(),
                root_generation: lib.generation(),
            },
            target: TransferTarget {
                session: dst.stamp(),
                board: dst.core.board_id().unwrap().to_owned(),
                library_root: lib.root().to_path_buf(),
                root_generation: lib.generation(),
                target_zoom: dst.core.camera().zoom,
                viewport: effective_target_viewport(dst, Some([1200., 800.])),
                anchor,
            },
            snapshot,
        };
        let cancel = AtomicBool::new(false);
        transfer::stage_request(req, &cancel).expect("stage succeeds")
    }

    #[test]
    fn two_source_out_of_order_completion_rechecks_each_source_and_resolves_notices_per_seq() {
        let dir = tempfile::tempdir().unwrap();
        let (w1, _w2, tab_a, tab_b, _tab_dst) = make_ids();
        let mut src_a = make_test_session(dir.path(), 101, "Source A", vec![("a1", "From A", [100., 100.])]);
        let mut src_b = make_test_session(dir.path(), 102, "Source B", vec![("b1", "From B", [100., 100.])]);
        let mut dst = make_test_session(dir.path(), 200, "Target", vec![]);
        let mut lib = LibraryCoordinator::new(dir.path());
        let mut notices: HashMap<(u64, u64), (TabId, String)> = HashMap::new();
        let mut revoked: std::collections::HashSet<u64> = std::collections::HashSet::new();

        // --- Scenario 1: B (seq 2) finishes before A (seq 1); B is revoked before A finishes ---
        let prep_a1 = stage_note_transfer(&mut src_a, "a1", &mut dst, &lib, [200., 200.]);
        let seq_a1 = prep_a1.seq;
        let prep_b1 = stage_note_transfer(&mut src_b, "b1", &mut dst, &lib, [400., 200.]);
        let seq_b1 = prep_b1.seq;
        notices.insert((dst.id(), seq_a1), (tab_a, "Target".into()));
        notices.insert((dst.id(), seq_b1), (tab_b, "Target".into()));

        // B arrives first: buffered by DropOrder; neither commits and BOTH notices stay pending.
        let ready = dst.ordered_drops.complete(seq_b1, OrderedDrop::Transfer(prep_b1));
        assert!(ready.is_empty(), "seq 2 must buffer while seq 1 is in flight");
        assert_eq!(notices.len(), 2, "buffered transfer must retain its notice until released");

        // Source B's permission is revoked while B is waiting in DropOrder.
        revoked.insert(src_b.id());

        // Now A arrives: DropOrder releases [A (seq 1), B (seq 2)].
        let ready = dst.ordered_drops.complete(seq_a1, OrderedDrop::Transfer(prep_a1));
        assert_eq!(ready.len(), 2);
        let (_, confirmed, results) = commit_released_outcomes(
            ready,
            &mut dst,
            Some(w1),
            &mut lib,
            &mut notices,
            |src| {
                if revoked.contains(&src.session.session_id) {
                    Err(TransferFailure::SourceUnavailable("revoked".into()))
                } else {
                    Ok(())
                }
            },
            Instant::now(),
        );
        assert_eq!(results.len(), 2);
        assert!(results[0].0 == seq_a1 && results[0].1.is_ok(), "A must commit");
        assert!(
            results[1].0 == seq_b1 && matches!(results[1].1, Err(TransferFailure::SourceUnavailable(_))),
            "revoked B must NOT inherit A's permission check"
        );
        assert_eq!(confirmed, vec![(tab_a, "Target".into())], "only A receives Copied notice");
        assert!(notices.is_empty(), "both seq notices consumed");
        let texts: Vec<_> = dst.core.board().unwrap().items().iter().map(|n| n.text.as_str()).collect();
        assert_eq!(texts, vec!["From A"]);

        // --- Scenario 2: A fails off-thread while buffered B is revoked -> neither commits ---
        let seq_a2 = dst.ordered_drops.submit();
        let prep_b2 = stage_note_transfer(&mut src_b, "b1", &mut dst, &lib, [500., 200.]);
        let seq_b2 = prep_b2.seq;
        notices.insert((dst.id(), seq_a2), (tab_a, "Target".into()));
        notices.insert((dst.id(), seq_b2), (tab_b, "Target".into()));

        assert!(dst.ordered_drops.complete(seq_b2, OrderedDrop::Transfer(prep_b2)).is_empty());
        // Failed A prunes its own notice and releases [TransferFailed(a2), Transfer(b2)].
        notices.remove(&(dst.id(), seq_a2));
        let ready = dst
            .ordered_drops
            .complete(seq_a2, OrderedDrop::TransferFailed { message: "boom".into() });
        let (_, confirmed, results) = commit_released_outcomes(
            ready,
            &mut dst,
            Some(w1),
            &mut lib,
            &mut notices,
            |src| {
                if revoked.contains(&src.session.session_id) {
                    Err(TransferFailure::SourceUnavailable("revoked".into()))
                } else {
                    Ok(())
                }
            },
            Instant::now(),
        );
        assert!(confirmed.is_empty(), "neither failed A nor revoked B may emit Copied");
        assert!(
            results.len() == 1
                && results[0].0 == seq_b2
                && matches!(results[0].1, Err(TransferFailure::SourceUnavailable(_))),
            "failed A must not supply Ok(()) for buffered B"
        );
        assert_eq!(dst.core.board().unwrap().items().len(), 1);
        assert!(notices.is_empty());

        // --- Scenario 3: A fails off-thread while buffered B is valid -> only B commits & gets notice ---
        revoked.remove(&src_b.id());
        let seq_a3 = dst.ordered_drops.submit();
        let prep_b3 = stage_note_transfer(&mut src_b, "b1", &mut dst, &lib, [600., 200.]);
        let seq_b3 = prep_b3.seq;
        notices.insert((dst.id(), seq_a3), (tab_a, "Target".into()));
        notices.insert((dst.id(), seq_b3), (tab_b, "Target".into()));

        assert!(dst.ordered_drops.complete(seq_b3, OrderedDrop::Transfer(prep_b3)).is_empty());
        notices.remove(&(dst.id(), seq_a3));
        let ready = dst
            .ordered_drops
            .complete(seq_a3, OrderedDrop::TransferFailed { message: "boom".into() });
        let (_, confirmed, results) = commit_released_outcomes(
            ready,
            &mut dst,
            Some(w1),
            &mut lib,
            &mut notices,
            |_| Ok(()),
            Instant::now(),
        );
        assert!(results.len() == 1 && results[0].0 == seq_b3 && results[0].1.is_ok());
        assert_eq!(confirmed, vec![(tab_b, "Target".into())], "only valid B receives Copied");
        assert!(notices.is_empty());
        let texts: Vec<_> = dst.core.board().unwrap().items().iter().map(|n| n.text.as_str()).collect();
        assert_eq!(texts, vec!["From A", "From B"]);
    }

    #[test]
    fn copy_targets_skips_source_tab_without_reading_source_entity() {
        let (_w1, _w2, t1, t2, t3) = make_ids();
        // Even with only one tab (the borrowed source), `read_tab` must never be invoked for `t1`.
        let single = collect_copy_targets(t1, Some("board-1"), [t1], |tab| {
            panic!("must never read borrowed source tab {tab:?}");
        });
        assert!(single.is_empty());

        // With multiple tabs, `t1` is never read; read-only/hidden/same-board tabs are filtered out.
        let multi = collect_copy_targets(t1, Some("board-1"), [t1, t2, t3], |tab| {
            assert_ne!(tab, t1, "source tab must never be leased");
            if tab == t2 {
                Some(CopyTargetInfo {
                    board_visible: true,
                    accepts_drop: true,
                    board_id: Some("board-2".into()),
                    title: Some("Design".into()),
                })
            } else {
                Some(CopyTargetInfo {
                    board_visible: true,
                    accepts_drop: false,
                    board_id: Some("board-3".into()),
                    title: Some("Read-only".into()),
                })
            }
        });
        assert_eq!(multi, vec![(t2, "Design".into())]);
    }

    #[test]
    fn shared_library_coordinator_preserves_generation_and_blocks_stale_transfer_after_migration() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir_old = tempfile::tempdir().unwrap();
        let dir_new = tempfile::tempdir().unwrap();
        let mut src = make_test_session(dir_old.path(), 301, "Source", vec![("s1", "Item", [100., 100.])]);
        let mut dst = make_test_session(dir_old.path(), 302, "Target", vec![]);

        let lib = Arc::new(Mutex::new(LibraryCoordinator::new(dir_old.path())));
        let transfers = Arc::new(TransferCoordinator::new());

        let initial_gen = lib.lock().unwrap().generation();
        let prepared = stage_note_transfer(&mut src, "s1", &mut dst, &lib.lock().unwrap(), [200., 200.]);

        // Simulate an active worker registered on the shared coordinators when a library migration starts.
        let cancel = Arc::new(AtomicBool::new(false));
        let job = lib.lock().unwrap().begin_job(crate::workspace::library::JobKind::Transfer).unwrap();
        transfers.insert_for_test((dst.id(), prepared.seq), cancel.clone(), job);

        let mig = lib.lock().unwrap().begin_migration(dir_new.path()).expect("begin migration");
        transfers.cancel_all();
        assert!(cancel.load(Ordering::Relaxed), "migration cancels shared transfer workers");
        assert!(!lib.lock().unwrap().drained(mig), "migration waits for active transfer lease");

        // Worker exits and releases its job lease.
        transfers.remove_for_test((dst.id(), prepared.seq));
        lib.lock().unwrap().finish_job(job);
        assert!(lib.lock().unwrap().drained(mig));
        lib.lock().unwrap().begin_copy(mig).unwrap();
        lib.lock().unwrap().finish_migration(mig, Ok(())).unwrap();

        assert_eq!(lib.lock().unwrap().root(), dir_new.path());
        assert_eq!(
            lib.lock().unwrap().generation(),
            initial_gen + 1,
            "generation must advance monotonically across migrations"
        );

        // Pre-migration transfer must be rejected with LibraryRootChanged on commit.
        let err = transfer::commit_prepared(prepared, &mut dst, |_| Ok(()), &mut lib.lock().unwrap())
            .expect_err("stale pre-migration transfer must fail");
        assert_eq!(err, TransferFailure::LibraryRootChanged);
        assert!(dst.core.board().unwrap().items().is_empty());
    }

    #[test]
    fn held_polls_claim_cross_window_and_release_once_at_the_last_sample() {
        let (w1, w2, t1, t2, _) = make_ids();
        let mut drag = PressTracking::default();
        let mut machine = ItemDragMachine::new();
        let info = ItemDragInfo {
            start_screen: [100.0, 100.0],
            past_slop: true,
            copy_only: false,
        };
        let probe_at = |point| {
            let DragPoint::Client(window, client) = point else { panic!("expected test client point") };
            TargetProbe::Canvas { window, tab: t2, client, status: CanvasStatus::Editable }
        };
        let first = DragPoint::Client(w2, [110.0, 210.0]);
        let PressPoll::Claim(sample) = drag.poll(true, true, ms(16), || Some(first)) else {
            panic!("an armed press should probe the live cursor for a claim");
        };
        let probe = probe_at(sample);
        assert!(drag.can_claim() && should_claim_drag(w1, info, [500.0, 200.0], &probe));
        machine.claim(sample_meta(w1, t1), ms(16), probe);
        drag.phase = PressPhase::Claimed;

        let last = DragPoint::Client(w2, [120.0, 220.0]);
        let PressPoll::Move(sample) = drag.poll(true, true, ms(32), || Some(last)) else {
            panic!("a claimed press should move its feedback using the live cursor");
        };
        machine.moved(ms(32), probe_at(sample));
        assert_eq!(drag.poll(false, true, ms(48), || None), PressPoll::Wait);
        drag.event_sample(DragPoint::Client(w1, [340.0, 440.0]));
        assert_eq!(
            drag.poll(false, true, ms(80), || panic!("live cursor must not be sampled on release")),
            PressPoll::Finish
        );
        assert_eq!(drag.release, Some(last));
        let target = probe_at(drag.release.unwrap());
        assert_eq!(
            machine.release(target),
            vec![ItemDragEffect::CommitDrop { target_window: w2, target_tab: t2, client: [120.0, 220.0] }]
        );
        assert_eq!(machine.feedback(), ItemDragFeedback::None);
        assert!(machine.release(target).is_empty());
    }

    #[test]
    fn poll_ends_unclaimed_press_without_any_move() {
        let mut drag = PressTracking::default();
        assert_eq!(drag.poll(true, true, ms(0), || None), PressPoll::Wait);
        assert_eq!(drag.poll(false, true, ms(16), || None), PressPoll::Wait);
        assert_eq!(drag.poll(false, true, ms(48), || None), PressPoll::Finish);
        assert_eq!(drag.release, Some(DragPoint::Outside));
    }

    #[test]
    fn poll_releases_over_non_key_target_after_undo() {
        let (w1, w2, t1, t2, _) = make_ids();
        let mut machine = ItemDragMachine::new();
        // The source remains key after Undo. Even if application focus is temporarily absent,
        // a button-up over the other window must take precedence over held-button capture loss.
        let target = TargetProbe::Canvas {
            window: w2, tab: t2, client: [410.0, 320.0], status: CanvasStatus::Editable,
        };
        machine.claim(sample_meta(w1, t1), ms(0), target);
        let point = DragPoint::Client(w2, [410.0, 320.0]);
        let mut drag = PressTracking { phase: PressPhase::Claimed, ..Default::default() };
        drag.event_sample(point);
        assert_eq!(drag.poll(true, true, ms(0), || Some(DragPoint::Client(w1, [500.0, 400.0]))), PressPoll::Move(point));
        assert_eq!(drag.poll(false, false, ms(16), || None), PressPoll::Wait);
        assert_eq!(drag.poll(false, false, ms(48), || None), PressPoll::Finish);
        assert_eq!(drag.release, Some(point));
        assert_eq!(
            machine.release(target),
            vec![ItemDragEffect::CommitDrop { target_window: w2, target_tab: t2, client: [410.0, 320.0] }]
        );
        assert_eq!(machine.feedback(), ItemDragFeedback::None);
    }

    #[test]
    fn poll_cancels_capture_loss_while_button_is_held() {
        let mut drag = PressTracking { phase: PressPhase::Claimed, ..Default::default() };
        assert_eq!(drag.poll(true, false, ms(16), || None), PressPoll::Cancel);
    }

    #[test]
    fn unified_ordered_drops_keeps_os_drop_before_faster_cross_board_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let (w1, _w2, _t1, _t2, _t3) = make_ids();
        let mut src = make_test_session(dir.path(), 401, "Source", vec![("s1", "Transfer second", [100., 100.])]);
        let mut dst = make_test_session(dir.path(), 402, "Target", vec![]);
        let mut lib = LibraryCoordinator::new(dir.path());
        let mut notices = HashMap::new();

        // 1. OS drop submitted FIRST on `dst.ordered_drops` (seq 1).
        let os_seq = dst.ordered_drops.submit();
        let os_target = crate::services::DropTarget {
            board: dst.core.board_id().unwrap().to_owned(),
            root: dir.path().to_path_buf(),
            target: [100., 100.],
            optimize: None,
        };
        let os_drop = ref_core::drop::ResolvedDrop {
            entries: vec![ref_core::drop::ResolvedEntry::PasteText("OS first".into())],
            errors: Vec::new(),
            at: None,
            target: Some([100., 100.]),
            from_paste: true,
            board: dst.core.board_id().map(str::to_owned),
        };

        // 2. Cross-board transfer submitted SECOND on the SAME `dst.ordered_drops` (seq 2).
        let prep = stage_note_transfer(&mut src, "s1", &mut dst, &lib, [300., 100.]);
        let transfer_seq = prep.seq;
        assert!(transfer_seq > os_seq);

        // 3. Smaller cross-board transfer finishes FIRST -> must buffer behind OS drop!
        let ready = dst.ordered_drops.complete(transfer_seq, OrderedDrop::Transfer(prep));
        assert!(ready.is_empty(), "faster board copy must not overtake earlier OS drop");
        assert!(dst.core.board().unwrap().items().is_empty());

        // 4. OS drop finishes SECOND -> releases [OS drop, Transfer] in submission order!
        let ready = dst.ordered_drops.complete(
            os_seq,
            OrderedDrop::Resolved {
                target: os_target,
                primed: Vec::new(),
                drop: os_drop,
            },
        );
        assert_eq!(ready.len(), 2);
        let _ = commit_released_outcomes(
            ready,
            &mut dst,
            Some(w1),
            &mut lib,
            &mut notices,
            |_| Ok(()),
            Instant::now(),
        );
        let texts: Vec<_> = dst.core.board().unwrap().items().iter().map(|n| n.text.as_str()).collect();
        assert_eq!(texts, vec!["OS first", "Transfer second"]);

        // Undo pops Transfer first, then OS drop second.
        let state = dst.core.ui_state(false, false);
        dst.core.dispatch(Event::Run(ref_core::action::Action::Undo), &state);
        let texts: Vec<_> = dst.core.board().unwrap().items().iter().map(|n| n.text.as_str()).collect();
        assert_eq!(texts, vec!["OS first"]);
        let state = dst.core.ui_state(false, false);
        dst.core.dispatch(Event::Run(ref_core::action::Action::Undo), &state);
        assert!(dst.core.board().unwrap().items().is_empty());
    }

    #[test]
    fn unmounted_background_hydrated_target_uses_owning_window_bounds_instead_of_1x1() {
        let dir = tempfile::tempdir().unwrap();
        let mut src = make_test_session(dir.path(), 501, "Source", vec![("s1", "Full size", [100., 100.])]);
        let mut dst = make_test_session(dir.path(), 502, "Hydrated", vec![]);
        let lib = LibraryCoordinator::new(dir.path());

        // Background-hydrated tab before first mount has `scene.size == [0, 0]`.
        assert_eq!(dst.scene.size, [0.0, 0.0]);
        let clamped_raw = dst.viewport_area();
        assert_eq!(clamped_raw[2], 1.0);
        assert_eq!(clamped_raw[3], 1.0);

        // `effective_target_viewport` captures valid bounds from the owning window.
        let vp = effective_target_viewport(&dst, Some([1200.0, 800.0]));
        assert!(vp[2] > 1000.0 && vp[3] > 600.0, "expected full window viewport, got {vp:?}");

        let orig = src.core.board().unwrap().get("s1").unwrap().clone();
        let prep = stage_note_transfer(&mut src, "s1", &mut dst, &lib, [vp[0] + vp[2] * 0.5, vp[1] + vp[3] * 0.5]);
        let mut lib = lib;
        transfer::commit_prepared(prep, &mut dst, |_| Ok(()), &mut lib).expect("commit succeeds");
        let copied = &dst.core.board().unwrap().items()[0];
        assert!(
            copied.width >= orig.width * 0.9 && copied.height >= orig.height * 0.9,
            "copied note must not shrink to <1px: orig=({}, {}) copied=({}, {})",
            orig.width,
            orig.height,
            copied.width,
            copied.height
        );
    }

    #[test]
    fn context_menu_layout_measures_added_copy_targets_and_bounds_height_near_bottom() {
        use ref_core::ui::{Node, Widget};

        let mut children = Vec::new();
        for i in 0..10 {
            children.push(Node {
                id: format!("ctx:row:{i}"),
                widget: Widget::Button {
                    label: format!("Action {i}"),
                    icon: None,
                    shortcut: None,
                    selected: false,
                    danger: false,
                    disabled: false,
                    swatch: None,
                },
                children: Vec::new(),
                highlight: Vec::new(),
                anchor: None,
                checked: None,
            });
        }
        let tree = Node {
            id: "ctx:item".into(),
            widget: Widget::Menu,
            children,
            highlight: Vec::new(),
            anchor: None,
            checked: None,
        };
        let window_size = [1280.0, 720.0];
        let min_top = theme::SPACE_12 + theme::TITLEBAR_H;
        let width = 220.0;

        // Right-clicking near the bottom: adding 4 copy targets must lift `top` upward so rows fit.
        let no_targets = context_menu_layout([600.0, 680.0], window_size, min_top, width, &tree, 0);
        let four_targets = context_menu_layout([600.0, 680.0], window_size, min_top, width, &tree, 4);
        assert!(
            four_targets.top < no_targets.top,
            "added destination rows must shift context menu upward near bottom edge"
        );
        assert!(four_targets.top >= min_top);
        assert!(four_targets.top + four_targets.max_h <= window_size[1] - theme::SPACE_8 + 0.01);

        // Many destinations (20) on a short window: bounded to available window height (8px margin).
        let short_window = [1280.0, 420.0];
        let many = context_menu_layout([600.0, 390.0], short_window, min_top, width, &tree, 20);
        assert!(many.top >= min_top);
        assert!(
            many.top + many.max_h <= short_window[1] - theme::SPACE_8 + 0.01,
            "menu max_h must stay within window bounds: {many:?}"
        );
        assert!(copy_targets_list_max_h() > theme::CTL_SM * 4.0);
    }

    #[test]
    fn release_at_exact_last_sample_position_commits_once_and_dedups_double_delivery() {
        let (w1, w2, t1, _t2, t3) = make_ids();
        let mut machine = ItemDragMachine::new();
        let tracker = NativeReleaseTracker::<[f64; 2]>::new();
        let target_pt = [410.0, 320.0];
        let target_probe = TargetProbe::Canvas {
            window: w2,
            tab: t3,
            client: target_pt,
            status: CanvasStatus::Editable,
        };

        // Drag onto another window's canvas and stay completely stationary at `target_pt`.
        tracker.on_press();
        assert!(machine.claim(sample_meta(w1, t1), ms(0), target_probe).is_empty());
        assert!(!tracker.begin_drag(1));
        assert!(machine.moved(ms(16), target_probe).is_empty());
        assert!(machine.poll(ms(32)).is_empty());
        assert!(machine.poll(ms(48)).is_empty());
        assert_eq!(
            machine.feedback(),
            ItemDragFeedback::CopyHere { window: w2, tab: t3, client: target_pt, count: 2 }
        );

        // App-local native LeftMouseUp lands at the exact same position (no nudge) and is recorded
        // for drag_gen = 1. A duplicate record for the same generation must not overwrite it.
        assert_eq!(tracker.on_release([f64::from(target_pt[0]), f64::from(target_pt[1])]), Some(1));
        assert_eq!(tracker.on_release([999.0, 999.0]), None);

        // Even if a poll or MouseMoved(!button_down) wakes up first, taking the recorded native
        // release commits once at the exact recorded position and clears feedback.
        let recorded = tracker.take_for(1).expect("recorded release present for drag_gen 1");
        assert_eq!(recorded, [410.0, 320.0]);
        assert_eq!(
            machine.release(TargetProbe::Canvas {
                window: w2,
                tab: t3,
                client: [recorded[0] as f32, recorded[1] as f32],
                status: CanvasStatus::Editable,
            }),
            vec![ItemDragEffect::CommitDrop {
                target_window: w2,
                target_tab: t3,
                client: target_pt,
            }]
        );
        tracker.end_drag(1);
        assert!(!machine.is_active());
        assert_eq!(machine.feedback(), ItemDragFeedback::None);

        // If GPUI's window MouseUpEvent also fires for the same release, it is a guaranteed no-op.
        assert!(machine.release(target_probe).is_empty());
        assert!(tracker.take_for(1).is_none());

        // A stale recording from drag_gen 1 can never release a subsequent drag (drag_gen 2).
        assert!(tracker.take_for(2).is_none());
    }

    #[test]
    fn release_finishes_each_non_claimed_phase_before_the_timeout() {
        let (_, w2, _, t2, _) = make_ids();
        let sample = DragPoint::Client(w2, [430.0, 350.0]);
        let native_point = DragPoint::Client(w2, [435.0, 350.0]);
        for phase in [PressPhase::Armed, PressPhase::ClaimPending, PressPhase::Activating(w2, t2)] {
            for native in [true, false] {
                let mut drag = PressTracking { phase, ..Default::default() };
                drag.event_sample(sample);
                assert_eq!(drag.poll(false, true, ms(16), || None), PressPoll::Wait);
                let (finish_at, expected) = if native {
                    drag.record_release(Some(native_point), ms(20));
                    (ms(20), native_point)
                } else {
                    (ms(16) + NATIVE_RELEASE_GRACE, sample)
                };
                assert_eq!(drag.poll(false, true, finish_at, || None), PressPoll::Finish, "{phase:?}");
                assert_eq!(drag.release, Some(expected));
                assert_eq!(drag.can_claim(), !matches!(phase, PressPhase::Activating(..)));
                // If dispatch is delayed past the cap, cancel even with a valid point recorded.
                assert_eq!(drag.poll(false, true, ms(16) + RELEASE_TIMEOUT, || None), PressPoll::Cancel);
            }
        }
    }

    #[test]
    fn native_tracker_isolates_presses_and_ignores_late_delivery() {
        let tracker = NativeReleaseTracker::<[f64; 2]>::new();
        tracker.on_press();
        assert_eq!(tracker.on_release([10.0, 10.0]), None);
        tracker.on_press();
        assert!(!tracker.begin_drag(1));
        assert!(tracker.take_for(1).is_none());
        tracker.on_dragged([15.0, 15.0]);
        assert_eq!(tracker.take_sample_for(1), Some([15.0, 15.0]));
        assert!(tracker.take_sample_for(1).is_none());
        assert_eq!(tracker.on_press(), Some(1));
        assert!(tracker.superseded(1));
        assert_eq!(tracker.on_release([17.0, 17.0]), None);
        assert!(tracker.take_for(1).is_none());
        tracker.end_drag(1);

        tracker.on_press();
        assert!(!tracker.begin_drag(2));
        assert!(tracker.take_sample_for(2).is_none());
        tracker.end_drag(2);

        tracker.on_press();
        assert_eq!(tracker.on_release([30.0, 30.0]), None);
        assert!(tracker.begin_drag(3));
        assert_eq!(tracker.take_for(3), Some([30.0, 30.0]));
    }

    #[test]
    fn release_during_hover_activation_finishes_without_another_move() {
        let (w1, _, t1, t2, _) = make_ids();
        let mut machine = ItemDragMachine::new();
        let strip = TargetProbe::StripTab { window: w1, tab: t2, is_active_live: false };
        machine.claim(sample_meta(w1, t1), ms(0), strip);
        assert!(machine.poll(ms(334)).is_empty());
        assert_eq!(
            machine.poll(HOVER_ACTIVATE),
            vec![ItemDragEffect::ActivateTab { window: w1, tab: t2 }]
        );

        let point = DragPoint::Client(w1, [300.0, 260.0]);
        let mut drag = PressTracking { phase: PressPhase::Activating(w1, t2), ..Default::default() };
        drag.record_release(Some(point), HOVER_ACTIVATE);
        assert_eq!(drag.poll(false, true, HOVER_ACTIVATE, || None), PressPoll::Finish);
        assert_eq!(drag.release, Some(point));
        let activated_canvas = TargetProbe::Canvas {
            window: w1, tab: t2, client: [300.0, 260.0], status: CanvasStatus::Editable,
        };
        assert_eq!(
            machine.release(activated_canvas),
            vec![ItemDragEffect::CommitDrop { target_window: w1, target_tab: t2, client: [300.0, 260.0] }]
        );
        assert_eq!(machine.feedback(), ItemDragFeedback::None);
        assert!(machine.release(activated_canvas).is_empty());
    }
}
