//! Windows tab-drag pointer tracking and docking hit-testing.
//!
//! A tab drag owns the pointer outside every MiRef window, so the source window keeps Win32 mouse
//! capture and a 16 ms [`POLL_INTERVAL_MS`] timer that samples `GetCursorPos` +
//! `GetAsyncKeyState(VK_LBUTTON)`. Polling instead of a Win32 modal move loop keeps GPUI's message
//! pump (and the OLE drop targets, the caption buttons and Snap) alive while a tab is held, and it
//! keeps delivering samples after the tab has been torn off into a new window that was never the
//! mouse-down target.
//!
//! Everything the drag state machine in [`crate::workspace::drag`] needs is reported here:
//!
//! - The cursor in physical desktop pixels, in desktop logical points at the drag's start DPI, and in
//!   the logical points of the display it is actually over, so slop and floating-window placement
//!   never mix two displays' scales.
//! - Every visible MiRef window with the cursor converted into **that** window's logical client
//!   points using its own per-monitor DPI, plus whether it is the one window that receives the hit.
//!   The walk follows the real desktop Z order across *all* processes: a MiRef strip hidden behind
//!   Explorer is never a dock target, so releasing over Explorer floats the tab instead of docking
//!   into a strip the user cannot see. Strip layouts, hit regions and the window under the pointer
//!   are recomputed on every sample, so a window that moved, resized or scrolled mid-drag is measured
//!   at its current geometry.
//! - `WM_ENTERSIZEMOVE`/`WM_MOVING`/`WM_EXITSIZEMOVE` notifications for native single-tab titlebar
//!   drags, so a whole window can be docked by its titlebar without touching the caption/Snap path.
//!
//! Escape, a stolen capture and a destroyed window cancel the held drag exactly once. GPUI releases
//! our capture immediately before dispatching `WM_LBUTTONUP`, so a capture change with the physical
//! button already up is the drag's release at the final cursor position, not a lost capture.
//!
//! The pure geometry/poll logic below has no Win32 imports and is unit-tested on every host through
//! `tests/windows_tab_pointer_activation.rs`; only [`win`] calls user32.
//!
//! Wave 3 scaffold: the drag coordinator that consumes [`events`] lands in Wave 5 (`tabs-live-move`);
//! drop the `dead_code` allowance once it calls `begin_tab_pointer`/`tab_pointer_events`.
#![allow(dead_code)]

use std::sync::OnceLock;

use async_channel::{Receiver, Sender};

/// Cadence of the held-drag cursor poll, in milliseconds (about one frame at 60 Hz).
pub const POLL_INTERVAL_MS: u32 = 16;

/// Timer id owned by the tab pointer on each GPUI parent HWND ("MRTP"). Distinct from GPUI's own
/// size-move timer (id 1) and from the click-through timer ("MRCT").
pub(in super) const TIMER_ID: usize = 0x4D52_5450;

/// Bounded ring of pending pointer events; [`deliver`] evicts the oldest event when the host is
/// behind, so the newest position and every terminal event always land.
pub const EVENT_BUFFER: usize = 64;

/// A point in physical desktop pixels, the `GetCursorPos` frame.
pub type PhysicalPoint = [i32; 2];

/// One top-level window measured in physical desktop pixels, in Z order (topmost first).
///
/// [`probe_windows`] takes the whole desktop, not only MiRef's windows: another process's window in
/// front of a strip absorbs the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowGeometry {
    pub hwnd: isize,
    /// Physical screen position of the client area's top-left corner (`ClientToScreen(0, 0)`).
    pub client_origin: PhysicalPoint,
    /// Physical client size (`GetClientRect`), zero when the window has no client area.
    pub client_size: [i32; 2],
    /// Whole-window rectangle `[left, top, right, bottom]` (`GetWindowRect`): caption, borders and
    /// frame included. The pointer landing here belongs to this window even outside its client area.
    pub window_rect: [i32; 4],
    /// Per-monitor DPI of the window (`GetDpiForWindow`); zero falls back to 1.0x.
    pub dpi: u32,
    /// A hidden or minimized window is not a dock target.
    pub visible: bool,
    /// MiRef's own top-level window: the only kind that can be a dock target. A window of another
    /// process only absorbs the pointer, so a strip hidden behind Explorer can never be hit.
    pub own: bool,
}

/// One visible MiRef window with the cursor in that window's logical client points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowProbe {
    pub hwnd: isize,
    pub dpi: u32,
    /// Cursor in this window's logical (DIP) client points, inside or outside its client area.
    pub client: [f32; 2],
    /// This window is the topmost window receiving the pointer *and* the cursor is inside its client
    /// area: the single dock target of the sample.
    pub contains_pointer: bool,
    /// Set when the cursor is inside this window's client area but a window above it receives the
    /// hit (a strip behind Explorer, or behind another MiRef window). `client` is still reported so
    /// tear-off hysteresis stays measurable; the window is simply not a dock target.
    pub occluded_by: Option<isize>,
}

/// One display in physical desktop pixels, as Win32 reports it for the cursor's monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayGeometry {
    /// Physical top-left corner of the display (`MONITORINFO::rcMonitor`), nonzero for every display
    /// right of or below the primary one.
    pub origin: PhysicalPoint,
    /// Effective DPI of the display; zero falls back to 1.0x.
    pub dpi: u32,
}

/// Win32 DPI to scale factor, with the documented `0` fallback of 1.0x.
pub fn dpi_scale(dpi: u32) -> f32 {
    if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
}

/// Convert physical client pixels to logical (DIP) client points at `dpi`.
pub fn client_px_to_logical(px: i32, py: i32, dpi: u32) -> [f32; 2] {
    let scale = dpi_scale(dpi);
    [px as f32 / scale, py as f32 / scale]
}

/// Convert a physical desktop point to desktop logical points at `dpi`.
pub fn physical_to_desktop_logical(physical: PhysicalPoint, dpi: u32) -> [f32; 2] {
    client_px_to_logical(physical[0], physical[1], dpi)
}

/// A display's top-left corner in that display's own logical points.
///
/// Per-monitor DPI-aware code works in physical pixels, and a window placed on a display is placed in
/// *that* display's logical points, whose origin is the physical origin divided by the same scale.
pub fn display_logical_origin(origin: PhysicalPoint, dpi: u32) -> [f32; 2] {
    client_px_to_logical(origin[0], origin[1], dpi)
}

/// The cursor in the logical points of the display it is over (`display.origin` + its local offset
/// at `display.dpi`).
///
/// Placing a torn-off window at this point (minus the grab offset) puts it under the cursor on that
/// display. Dividing instead by the drag-start DPI, as the slop frame does, would offset the window
/// by the ratio of the two scales when the cursor crosses a DPI boundary.
pub fn display_logical_point(physical: PhysicalPoint, display: DisplayGeometry) -> [f32; 2] {
    let scale = dpi_scale(display.dpi);
    let origin = display_logical_origin(display.origin, display.dpi);
    [
        origin[0] + (physical[0] - display.origin[0]) as f32 / scale,
        origin[1] + (physical[1] - display.origin[1]) as f32 / scale,
    ]
}

/// Whether a physical point is inside `[left, top, right, bottom]` (half-open, like Win32 rects).
pub fn rect_contains(rect: [i32; 4], physical: PhysicalPoint) -> bool {
    physical[0] >= rect[0]
        && physical[1] >= rect[1]
        && physical[0] < rect[2]
        && physical[1] < rect[3]
}

/// Probe every visible window in `windows` (supplied in Z order, topmost first), excluding `exclude`
/// (the floating torn-off window that follows the pointer, which must never be its own dock target).
///
/// The walk decides *which* window receives the pointer first: the topmost window whose whole-window
/// rectangle contains it. Only that window may be a dock target, and only when the pointer is inside
/// its client area and it is one of ours. A foreign window in that spot (Explorer) ends the walk, so a
/// MiRef strip hidden behind it reports [`WindowProbe::occluded_by`] instead of `contains_pointer`.
///
/// Windows *not* receiving the pointer are still reported with the cursor converted into their logical
/// client points: `TabDrag` needs the pointer in the window that owns the currently docked strip even
/// when it is far outside it, to keep the tear-off band measurable and never tear a tab off just
/// because the pointer crossed the window edge. Each conversion uses that window's own per-monitor DPI.
pub fn probe_windows(
    windows: &[WindowGeometry],
    physical: PhysicalPoint,
    exclude: Option<isize>,
) -> Vec<WindowProbe> {
    let mut probes = Vec::new();
    // The window that receives the hit: the first one in Z order whose frame contains the pointer,
    // no matter which process owns it.
    let mut hit: Option<isize> = None;
    for window in windows {
        if !window.visible || window.client_size[0] <= 0 || window.client_size[1] <= 0 {
            continue;
        }
        if exclude == Some(window.hwnd) {
            // The floating torn-off window follows the pointer, so it must neither be its own dock
            // target nor hide the window the user is releasing over.
            continue;
        }
        if hit.is_none() && rect_contains(window.window_rect, physical) {
            hit = Some(window.hwnd);
        }
        if !window.own {
            continue;
        }
        let x = physical[0] - window.client_origin[0];
        let y = physical[1] - window.client_origin[1];
        let inside_client =
            x >= 0 && y >= 0 && x < window.client_size[0] && y < window.client_size[1];
        let receives_pointer = hit == Some(window.hwnd) && inside_client;
        probes.push(WindowProbe {
            hwnd: window.hwnd,
            dpi: window.dpi,
            client: client_px_to_logical(x, y, window.dpi),
            contains_pointer: receives_pointer,
            occluded_by: (inside_client && !receives_pointer).then_some(hit).flatten(),
        });
    }
    probes
}

/// One pointer sample: the physical cursor, its slop frame, its placement frame, and every MiRef
/// window with the cursor in its logical client points.
#[derive(Clone, Debug, PartialEq)]
pub struct PointerSample {
    /// `GetCursorPos` frame.
    pub physical: PhysicalPoint,
    /// Desktop logical points at the drag's start DPI (the `TabDrag` screen frame). Press-relative
    /// distances only: slop, drag thresholds and tear-off bands.
    pub screen: [f32; 2],
    /// The physical cursor in the logical points of the display under it
    /// ([`display_logical_point`]). Place and follow the torn-off window from this frame.
    pub placement: [f32; 2],
    /// Effective DPI of the display under the pointer.
    pub pointer_dpi: u32,
    /// Physical origin of the display under the pointer, so a caller can reconstruct the display's
    /// logical origin with [`display_logical_origin`].
    pub pointer_display_origin: PhysicalPoint,
    /// Every visible MiRef window with the pointer in its logical client points, topmost first.
    /// `contains_pointer` marks the dock target; the floating torn-off window is excluded.
    pub windows: Vec<WindowProbe>,
}

/// Build one [`PointerSample`] from the physical cursor, the display under it and the Z-ordered
/// desktop.
pub fn pointer_sample(
    physical: PhysicalPoint,
    start_dpi: u32,
    display: DisplayGeometry,
    windows: &[WindowGeometry],
    exclude: Option<isize>,
) -> PointerSample {
    PointerSample {
        physical,
        screen: physical_to_desktop_logical(physical, start_dpi),
        placement: display_logical_point(physical, display),
        pointer_dpi: display.dpi,
        pointer_display_origin: display.origin,
        windows: probe_windows(windows, physical, exclude),
    }
}

/// What a [`HeldDrag`] poll tick decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollAction {
    /// Nothing new: the button is still held and the cursor did not move.
    Idle,
    /// The cursor moved while the button is held.
    Sample,
    /// The left button came up: publish the final position, then stop the timer.
    Release,
}

/// Whether a `GetAsyncKeyState(VK_LBUTTON)` reading says the left button is down.
///
/// Only the high bit (currently down) matters; the low bit reports "pressed since the last call"
/// and is irrelevant to a held-drag poll.
pub fn button_down(async_key_state: i16) -> bool {
    (async_key_state as u16 & 0x8000) != 0
}

/// The single-use outcome of a 16 ms poll tick.
pub fn poll_action(button_down: bool, last: Option<PhysicalPoint>, now: PhysicalPoint) -> PollAction {
    if !button_down {
        PollAction::Release
    } else if last != Some(now) {
        PollAction::Sample
    } else {
        PollAction::Idle
    }
}

/// Outcome of losing mouse capture while a tab is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureChange {
    /// The drag already finished; the change belongs to someone else.
    Ignored,
    /// The button is already up, so the capture change is the release (GPUI releases capture before
    /// dispatching `WM_LBUTTONUP`).
    Released,
    /// Capture was stolen while the button is still held: roll the drag back.
    Cancelled,
}

/// One held tab drag on one origin window, in physical pixels. Pure and copyable, so the Win32
/// tracker can take it out of its thread-local slot, release the borrow, and then make OS calls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeldDrag {
    origin_hwnd: isize,
    start_dpi: u32,
    exclude: Option<isize>,
    last: Option<PhysicalPoint>,
    finished: bool,
}

impl HeldDrag {
    pub fn new(origin_hwnd: isize, start_dpi: u32) -> Self {
        Self {
            origin_hwnd,
            start_dpi: if start_dpi > 0 { start_dpi } else { 96 },
            exclude: None,
            last: None,
            finished: false,
        }
    }

    pub fn origin_hwnd(&self) -> isize {
        self.origin_hwnd
    }

    pub fn start_dpi(&self) -> u32 {
        self.start_dpi
    }

    /// The floating torn-off window that must never be its own dock target.
    pub fn set_exclude(&mut self, exclude: Option<isize>) {
        self.exclude = exclude.filter(|&hwnd| hwnd != 0);
    }

    pub fn exclude(&self) -> Option<isize> {
        self.exclude
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn last(&self) -> Option<PhysicalPoint> {
        self.last
    }

    /// Desktop logical point at the drag's start DPI: the screen frame `TabDrag::press` uses for slop
    /// and press-relative distances. Floating-window placement uses
    /// [`PointerSample::placement`] instead, because the start scale is wrong on another display.
    pub fn desktop_point(&self, physical: PhysicalPoint) -> [f32; 2] {
        physical_to_desktop_logical(physical, self.start_dpi)
    }

    /// Feed one 16 ms tick. Marks the drag finished on release, so a later tick or capture change
    /// cannot publish a second release.
    pub fn on_poll(&mut self, button_down: bool, now: PhysicalPoint) -> PollAction {
        if self.finished {
            return PollAction::Idle;
        }
        match poll_action(button_down, self.last, now) {
            PollAction::Idle => PollAction::Idle,
            PollAction::Sample => {
                self.last = Some(now);
                PollAction::Sample
            }
            PollAction::Release => {
                self.last = Some(now);
                self.finished = true;
                PollAction::Release
            }
        }
    }

    /// Feed a `WM_CAPTURECHANGED` that took capture away from the origin window.
    pub fn on_capture_changed(&mut self, button_down: bool) -> CaptureChange {
        if self.finished {
            return CaptureChange::Ignored;
        }
        self.finished = true;
        if button_down { CaptureChange::Cancelled } else { CaptureChange::Released }
    }

    /// Stop tracking (drop committed, Escape handled, window destroyed).
    pub fn finish(&mut self) {
        self.finished = true;
    }
}

/// One message of a native caption/size move loop as Win32 delivers it.
///
/// `WM_ENTERSIZEMOVE`/`WM_EXITSIZEMOVE` bracket a **resize** as well, and a resize sends no
/// `WM_MOVING` at all, so the gesture is started by the first move message and only a tracked move
/// reports an end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveMessage {
    /// `WM_ENTERSIZEMOVE`: a caption drag or a border resize begins (no event yet).
    Entered,
    /// `WM_MOVING`: the window is being dragged by its caption.
    Moving,
    /// `WM_EXITSIZEMOVE`: the loop ended, for a move or for a resize.
    Exited,
}

/// Phases of a native caption/size move reported by Win32.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMovePhase {
    Started,
    Moved,
    Ended,
}

/// Per-window state machine for the native move loop: the gesture starts on the first `WM_MOVING`
/// and `Ended` is emitted only for a move that actually started.
///
/// A border resize sends `WM_ENTERSIZEMOVE`/`WM_EXITSIZEMOVE` without a single `WM_MOVING`, and a
/// cancelled move (Escape or a click without moving) never sends one either. Neither may emit a
/// complete docking gesture: `Started` without a `Moved` would let the coordinator commit a dock the
/// user never made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MoveGesture {
    tracking: bool,
}

impl MoveGesture {
    /// `WM_ENTERSIZEMOVE`: nothing is reported until a `WM_MOVING` proves this is a move.
    pub fn on_enter(&mut self) {}

    /// `WM_MOVING`: `Started` for the first move message of the gesture, `Moved` for the rest.
    pub fn on_moving(&mut self) -> WindowMovePhase {
        if self.tracking {
            WindowMovePhase::Moved
        } else {
            self.tracking = true;
            WindowMovePhase::Started
        }
    }

    /// `WM_EXITSIZEMOVE`: `Ended` only when a move was tracked; a resize-only or cancelled move ends
    /// silently.
    pub fn on_exit(&mut self) -> Option<WindowMovePhase> {
        std::mem::take(&mut self.tracking).then_some(WindowMovePhase::Ended)
    }

    /// Whether a `WM_MOVING` has been seen for the current gesture.
    pub fn is_tracking(&self) -> bool {
        self.tracking
    }
}

/// One native window-move observation, in physical desktop pixels.
///
/// `rect` is the proposed `WM_MOVING` rectangle when Win32 supplied one, otherwise the live window
/// rectangle. The client origin/size and DPI let the host convert into the moving window's logical
/// points and hit-test the strips of every other window with their own DPIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowMoveSample {
    pub hwnd: isize,
    pub phase: WindowMovePhase,
    /// Window rectangle `[left, top, right, bottom]` in physical desktop pixels.
    pub rect: [i32; 4],
    pub client_origin: PhysicalPoint,
    pub client_size: [i32; 2],
    pub dpi: u32,
    pub pointer: PhysicalPoint,
}

/// Why a held tab drag was rolled back by the platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerCancel {
    Escape,
    CaptureLost,
    WindowDestroyed,
}

/// Events published to the drag coordinator on [`events`].
#[derive(Clone, Debug, PartialEq)]
pub enum TabPointerEvent {
    /// The held cursor moved.
    Sample(PointerSample),
    /// The left button came up at this point; the drag must drop here.
    Released(PointerSample),
    /// Escape, a stolen capture or the origin window being destroyed.
    Cancelled(PointerCancel),
    /// A native caption/size move of an observed single-tab window.
    WindowMove(WindowMoveSample),
}

static EVENTS: OnceLock<(Sender<TabPointerEvent>, Receiver<TabPointerEvent>)> = OnceLock::new();

/// Subscribe to pointer events. One receiver is enough for the process-wide drag coordinator; the
/// channel is created on first use and lives for the process.
pub fn events() -> Receiver<TabPointerEvent> {
    EVENTS.get_or_init(|| async_channel::bounded(EVENT_BUFFER)).1.clone()
}

/// Queue one event for the drag coordinator without ever waiting.
///
/// The ring keeps its newest events: when it is full the **oldest** event is evicted instead of the
/// new one. A caption drag runs inside Win32's modal move loop, so a long drag can queue one update
/// per `WM_MOVING` while the consumer gets no turn; the terminal `WindowMove(Ended)`, `Released` and
/// `Cancelled` events must still be there when it resumes, and only the stale head of the backlog is
/// lost.
pub fn deliver(sender: &Sender<TabPointerEvent>, event: TabPointerEvent) -> bool {
    sender.force_send(event).is_ok()
}

/// [`deliver`] on the process-wide [`events`] ring.
pub fn publish(event: TabPointerEvent) {
    // Create the channel on the first event too, so a coordinator that subscribes slightly late still
    // finds the buffered samples instead of losing the first drag ticks.
    let (sender, _) = EVENTS.get_or_init(|| async_channel::bounded(EVENT_BUFFER));
    let _ = deliver(sender, event);
}

#[cfg(target_os = "windows")]
mod win {
    //! Win32 side of the tab pointer: capture, 16 ms poll timer, Z-ordered desktop probes and native
    //! move-loop observation. Every function runs on the GPUI window thread (the subclass and timer
    //! callbacks), so the tracker lives in a thread-local slot.

    use std::cell::RefCell;
    use std::collections::HashMap;

    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows_sys::Win32::UI::HiDpi::{
        GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, MDT_EFFECTIVE_DPI,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, VK_LBUTTON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetCursorPos, GetDesktopWindow, GetWindow, GetWindowRect,
        GetWindowThreadProcessId, GW_CHILD, GW_HWNDNEXT, IsIconic, IsWindow, IsWindowVisible, KillTimer,
        SetTimer,
    };

    use super::super::ensure_parent_subclass;
    use super::{
        CaptureChange, DisplayGeometry, HeldDrag, MoveGesture, MoveMessage, PhysicalPoint,
        PointerCancel, PointerSample, PollAction, TIMER_ID, TabPointerEvent, WindowGeometry,
        WindowMoveSample, button_down, pointer_sample, publish,
    };

    // Everything the subclass callbacks know about one observed window.
    thread_local! {
        static TRACKER: RefCell<Tracker> = RefCell::new(Tracker::default());
    }

    #[derive(Default)]
    struct Tracker {
        drag: Option<HeldDrag>,
        move_watch: HashMap<isize, MoveGesture>,
    }

    fn is_alive(raw: isize) -> bool {
        raw != 0 && unsafe { IsWindow(raw as HWND) } != 0
    }

    fn cursor() -> Option<PhysicalPoint> {
        let mut point = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } != 0 { Some([point.x, point.y]) } else { None }
    }

    fn left_button_down() -> bool {
        button_down(unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } as i16)
    }

    /// The display under `physical`: its physical origin and effective DPI, with the system DPI as
    /// the fallback when the monitor query fails.
    fn display_at(physical: PhysicalPoint) -> DisplayGeometry {
        let mut origin = [0, 0];
        let mut dpi = 0u32;
        let monitor = unsafe {
            MonitorFromPoint(
                POINT { x: physical[0], y: physical[1] },
                MONITOR_DEFAULTTONEAREST,
            )
        };
        if !monitor.is_null() {
            let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
                origin = [info.rcMonitor.left, info.rcMonitor.top];
            }
            let mut dpi_x = 0u32;
            let mut dpi_y = 0u32;
            if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } == 0
                && dpi_x > 0
            {
                dpi = dpi_x;
            }
        }
        if dpi == 0 {
            dpi = unsafe { GetDpiForSystem() };
        }
        DisplayGeometry { origin, dpi: if dpi > 0 { dpi } else { 96 } }
    }

    /// Measured geometry of one top-level window, `own` when this process owns it.
    fn geometry_of(hwnd: HWND, own: bool) -> Option<WindowGeometry> {
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut frame = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut origin = POINT { x: 0, y: 0 };
        if unsafe { GetClientRect(hwnd, &mut client) } == 0
            || unsafe { ClientToScreen(hwnd, &mut origin) } == 0
            || unsafe { GetWindowRect(hwnd, &mut frame) } == 0
        {
            return None;
        }
        Some(WindowGeometry {
            hwnd: hwnd as isize,
            client_origin: [origin.x, origin.y],
            client_size: [client.right - client.left, client.bottom - client.top],
            window_rect: [frame.left, frame.top, frame.right, frame.bottom],
            dpi: unsafe { GetDpiForWindow(hwnd) },
            visible: unsafe { IsWindowVisible(hwnd) } != 0 && unsafe { IsIconic(hwnd) } == 0,
            own,
        })
    }

    /// Every visible top-level window of the whole desktop in Z order, topmost first.
    ///
    /// The walk deliberately covers other processes: the Z order is what decides whether a MiRef
    /// strip is actually visible under the pointer or hidden behind Explorer, so filtering to our own
    /// process first would let a release over Explorer dock into a strip the user cannot see. Windows
    /// of ours that never attached a canvas or click-through state are included, so Home and Waiting
    /// windows are dock targets too; our canvas child HWNDs are children, not top-levels, and are
    /// never enumerated. Geometry is rebuilt on every sample, so a window that moved, resized or
    /// scrolled mid-drag is measured at its current rectangles; no hit region is cached.
    fn window_geometries() -> Vec<WindowGeometry> {
        let pid = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
        let mut geometries = Vec::new();
        let mut hwnd = unsafe { GetWindow(GetDesktopWindow(), GW_CHILD) };
        while !hwnd.is_null() {
            if unsafe { IsWindowVisible(hwnd) } != 0 {
                let mut owner = 0u32;
                unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
                if let Some(geometry) = geometry_of(hwnd, owner == pid) {
                    geometries.push(geometry);
                }
            }
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
        }
        geometries
    }

    fn sample(drag: &HeldDrag, physical: PhysicalPoint) -> PointerSample {
        pointer_sample(
            physical,
            drag.start_dpi(),
            display_at(physical),
            &window_geometries(),
            drag.exclude(),
        )
    }

    /// Cancel the poll timer and drop *our* capture, never another window's.
    fn stop_polling(raw: isize) {
        let hwnd = raw as HWND;
        unsafe {
            KillTimer(hwnd, TIMER_ID);
        }
        if unsafe { GetCapture() } == hwnd {
            unsafe {
                ReleaseCapture();
            }
        }
    }

    fn take_drag() -> Option<HeldDrag> {
        TRACKER.with(|tracker| tracker.borrow_mut().drag.take())
    }

    /// Start tracking a held tab drag on `parent_raw`: install the parent subclass (idempotent),
    /// take Win32 mouse capture and arm the 16 ms poll.
    pub(in super::super) fn begin(parent_raw: isize) -> bool {
        if !is_alive(parent_raw) || !ensure_parent_subclass(parent_raw) {
            return false;
        }
        let dpi = unsafe { GetDpiForWindow(parent_raw as HWND) };
        if let Some(old) = TRACKER.with(|tracker| tracker.borrow_mut().drag.take()) {
            stop_polling(old.origin_hwnd());
        }
        let drag = HeldDrag::new(parent_raw, dpi);
        // GPUI also captures the mouse on every press; capturing our origin window again is
        // idempotent and keeps the promised capture contract explicit.
        unsafe {
            SetCapture(parent_raw as HWND);
        }
        if unsafe { SetTimer(parent_raw as HWND, TIMER_ID, super::POLL_INTERVAL_MS, None) } == 0 {
            stop_polling(parent_raw);
            return false;
        }
        TRACKER.with(|tracker| tracker.borrow_mut().drag = Some(drag));
        true
    }

    /// Stop tracking, releasing capture and the poll timer. Idempotent, and safe to call from the
    /// drop/cancel path before the window closes.
    pub(in super::super) fn end() {
        if let Some(drag) = take_drag() {
            stop_polling(drag.origin_hwnd());
        }
    }

    /// Exclude the floating torn-off window from its own dock targets.
    pub(in super::super) fn set_exclude(exclude: Option<isize>) {
        TRACKER.with(|tracker| {
            if let Some(drag) = tracker.borrow_mut().drag.as_mut() {
                drag.set_exclude(exclude);
            }
        });
    }

    /// One 16 ms poll tick for `parent_raw`.
    pub(in super::super) fn on_timer(parent_raw: isize) {
        let Some(drag) = TRACKER.with(|tracker| tracker.borrow().drag) else { return };
        if drag.origin_hwnd() != parent_raw || drag.is_finished() {
            return;
        }
        let Some(physical) = cursor() else {
            cancel(parent_raw, PointerCancel::CaptureLost);
            return;
        };
        let mut drag = drag;
        match drag.on_poll(left_button_down(), physical) {
            PollAction::Idle => {}
            PollAction::Sample => {
                TRACKER.with(|tracker| tracker.borrow_mut().drag = Some(drag));
                publish(TabPointerEvent::Sample(sample(&drag, physical)));
            }
            PollAction::Release => {
                TRACKER.with(|tracker| tracker.borrow_mut().drag = None);
                stop_polling(parent_raw);
                publish(TabPointerEvent::Released(sample(&drag, physical)));
            }
        }
    }

    /// `WM_CAPTURECHANGED` delivered to the origin window: the button being up means the release
    /// already happened (GPUI releases capture before dispatching `WM_LBUTTONUP`).
    pub(in super::super) fn on_capture_changed(parent_raw: isize, new_capture: isize) {
        if new_capture == parent_raw {
            return;
        }
        let Some(mut drag) = TRACKER.with(|tracker| tracker.borrow().drag) else { return };
        if drag.origin_hwnd() != parent_raw {
            return;
        }
        let down = left_button_down();
        let change = drag.on_capture_changed(down);
        if change == CaptureChange::Ignored {
            return;
        }
        let physical = cursor().or(drag.last());
        TRACKER.with(|tracker| tracker.borrow_mut().drag = None);
        stop_polling(parent_raw);
        match (change, physical) {
            (CaptureChange::Released, Some(physical)) => {
                publish(TabPointerEvent::Released(sample(&drag, physical)));
            }
            _ => publish(TabPointerEvent::Cancelled(PointerCancel::CaptureLost)),
        }
    }

    /// `Escape` while a tab is held. Returns whether the key was consumed by the cancelled drag.
    pub(in super::super) fn on_escape(parent_raw: isize) -> bool {
        let Some(drag) = TRACKER.with(|tracker| tracker.borrow().drag) else { return false };
        if drag.origin_hwnd() != parent_raw || drag.is_finished() {
            return false;
        }
        TRACKER.with(|tracker| tracker.borrow_mut().drag = None);
        stop_polling(parent_raw);
        publish(TabPointerEvent::Cancelled(PointerCancel::Escape));
        true
    }

    /// The origin (or any observed) window is being destroyed.
    pub(in super::super) fn on_window_destroyed(parent_raw: isize) {
        TRACKER.with(|tracker| tracker.borrow_mut().move_watch.remove(&parent_raw));
        let Some(drag) = TRACKER.with(|tracker| tracker.borrow().drag) else { return };
        if drag.origin_hwnd() != parent_raw || drag.is_finished() {
            return;
        }
        TRACKER.with(|tracker| tracker.borrow_mut().drag = None);
        stop_polling(parent_raw);
        publish(TabPointerEvent::Cancelled(PointerCancel::WindowDestroyed));
    }

    /// Roll back the held drag once (Escape/lost capture/destroyed window).
    fn cancel(parent_raw: isize, reason: PointerCancel) {
        let Some(drag) = TRACKER.with(|tracker| tracker.borrow().drag) else { return };
        if drag.origin_hwnd() != parent_raw || drag.is_finished() {
            return;
        }
        TRACKER.with(|tracker| tracker.borrow_mut().drag = None);
        stop_polling(parent_raw);
        publish(TabPointerEvent::Cancelled(reason));
    }

    /// Watch native caption/size moves of `parent_raw` for whole-window docking.
    pub(in super::super) fn set_move_observation(parent_raw: isize, enabled: bool) {
        if enabled {
            let _ = ensure_parent_subclass(parent_raw);
            TRACKER.with(|tracker| {
                tracker.borrow_mut().move_watch.entry(parent_raw).or_default();
            });
        } else {
            TRACKER.with(|tracker| {
                tracker.borrow_mut().move_watch.remove(&parent_raw);
            });
        }
    }

    /// `WM_ENTERSIZEMOVE`/`WM_MOVING`/`WM_EXITSIZEMOVE` for an observed single-tab window.
    ///
    /// `proposed` is the `WM_MOVING` rectangle (physical screen pixels) when Win32 supplies one. A
    /// resize-only or cancelled gesture publishes nothing (see [`MoveGesture`]).
    pub(in super::super) fn on_window_move(
        parent_raw: isize,
        message: MoveMessage,
        proposed: Option<[i32; 4]>,
    ) {
        let phase = TRACKER.with(|tracker| {
            let mut tracker = tracker.borrow_mut();
            let gesture = tracker.move_watch.get_mut(&parent_raw)?;
            match message {
                MoveMessage::Entered => {
                    gesture.on_enter();
                    None
                }
                MoveMessage::Moving => Some(gesture.on_moving()),
                MoveMessage::Exited => gesture.on_exit(),
            }
        });
        let Some(phase) = phase else { return };
        if !is_alive(parent_raw) {
            return;
        }
        let hwnd = parent_raw as HWND;
        let mut frame = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if unsafe { GetWindowRect(hwnd, &mut frame) } == 0 {
            return;
        }
        let rect = proposed.unwrap_or([frame.left, frame.top, frame.right, frame.bottom]);
        let Some(geometry) = geometry_of(hwnd, true) else { return };
        let Some(pointer) = cursor() else { return };
        publish(TabPointerEvent::WindowMove(WindowMoveSample {
            hwnd: parent_raw,
            phase,
            rect,
            client_origin: geometry.client_origin,
            client_size: geometry.client_size,
            dpi: geometry.dpi,
            pointer,
        }));
    }
}

#[cfg(target_os = "windows")]
pub(in super) use win::{
    begin, end, on_capture_changed, on_escape, on_timer, on_window_destroyed, on_window_move,
    set_exclude, set_move_observation,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry(
        hwnd: isize,
        client_origin: PhysicalPoint,
        client_size: [i32; 2],
        dpi: u32,
    ) -> WindowGeometry {
        WindowGeometry {
            hwnd,
            client_origin,
            client_size,
            window_rect: [
                client_origin[0],
                client_origin[1],
                client_origin[0] + client_size[0],
                client_origin[1] + client_size[1],
            ],
            dpi,
            visible: true,
            own: true,
        }
    }

    /// A window of another process: `rect` is its whole-window frame, its client area is inset like a
    /// real caption and border are.
    fn foreign(hwnd: isize, rect: [i32; 4]) -> WindowGeometry {
        WindowGeometry {
            hwnd,
            client_origin: [rect[0] + 8, rect[1] + 30],
            client_size: [(rect[2] - rect[0] - 16).max(0), (rect[3] - rect[1] - 38).max(0)],
            window_rect: rect,
            dpi: 96,
            visible: true,
            own: false,
        }
    }

    fn hold_at(point: PhysicalPoint) -> HeldDrag {
        let mut drag = HeldDrag::new(0xA00, 96);
        assert_eq!(drag.on_poll(true, point), PollAction::Sample);
        drag
    }

    fn one_hundred_percent(origin: PhysicalPoint) -> DisplayGeometry {
        DisplayGeometry { origin, dpi: 96 }
    }

    fn move_sample(x: i32, phase: WindowMovePhase) -> TabPointerEvent {
        TabPointerEvent::WindowMove(WindowMoveSample {
            hwnd: 0xA00,
            phase,
            rect: [x, 10, x + 400, 40],
            client_origin: [x, 40],
            client_size: [400, 300],
            dpi: 96,
            pointer: [x + 20, 20],
        })
    }

    #[test]
    fn mixed_dpi_hit_testing_keeps_z_order_and_converts_each_window_by_its_own_dpi() {
        // Topmost first: B overlaps A, C is partly off the negative side of the desktop.
        let windows = [
            geometry(0xB0, [1800, 100], [400, 300], 144),
            geometry(0xA0, [100, 100], [1900, 600], 96),
            geometry(0xC0, [-2600, 0], [1200, 900], 192),
            geometry(0xD0, [100, 100], [10, 10], 0),
        ];

        // One physical point inside B (150%) and outside A's 100% client rect: both are probed
        // (the docked window keeps its conversion), only B is the dock target.
        let probes = probe_windows(&windows, [2100, 250], None);
        assert_eq!(probes.len(), 4, "every visible window keeps a conversion");
        let hit: Vec<_> = probes.iter().filter(|p| p.contains_pointer).collect();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].hwnd, 0xB0);
        assert_eq!(hit[0].dpi, 144);
        assert_eq!(hit[0].client, [200.0, 100.0]);
        assert!(!probes[1].contains_pointer);
        assert_eq!(probes[1].client, [2000.0, 150.0], "A is measured even outside its rect");

        // The overlapping point keeps Win32's Z order: only the topmost window receives the pointer,
        // while the one below keeps its converted client point and reports what hides it.
        let probes = probe_windows(&windows, [1900, 200], None);
        assert_eq!(
            probes.iter().map(|p| p.hwnd).collect::<Vec<_>>(),
            vec![0xB0, 0xA0, 0xC0, 0xD0]
        );
        assert_eq!(probes[0].client, [200.0 / 3.0, 200.0 / 3.0]);
        assert_eq!(probes[1].client, [1800.0, 100.0]);
        assert!(probes[0].contains_pointer);
        assert!(!probes[1].contains_pointer);
        assert_eq!(probes[1].occluded_by, Some(0xB0));
        assert!(!probes[2].contains_pointer && !probes[3].contains_pointer);

        // Negative desktop coordinates on a 200% display.
        let probes = probe_windows(&windows, [-2400, 100], None);
        let hit: Vec<_> = probes.iter().filter(|p| p.contains_pointer).collect();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].hwnd, 0xC0);
        assert_eq!(hit[0].client, [100.0, 50.0]);

        // Outside every client rect (titlebar shadow / desktop gap): nothing is a dock target.
        assert!(probe_windows(&windows, [5000, 5000], None).iter().all(|p| !p.contains_pointer));
    }

    #[test]
    fn hidden_minimized_and_excluded_windows_are_not_dock_targets() {
        let mut hidden = geometry(0xB0, [0, 0], [400, 300], 96);
        hidden.visible = false;
        let windows = [
            geometry(0xA0, [0, 0], [400, 300], 96),
            hidden,
            geometry(0xC0, [0, 0], [400, 300], 96),
            geometry(0xD0, [0, 0], [0, 0], 96),
        ];

        // A and C overlap: the topmost one takes the pointer, C keeps its client conversion only.
        let probes = probe_windows(&windows, [20, 20], None);
        assert_eq!(probes.iter().map(|p| p.hwnd).collect::<Vec<_>>(), vec![0xA0, 0xC0]);
        assert_eq!(
            probes.iter().map(|p| p.contains_pointer).collect::<Vec<_>>(),
            vec![true, false]
        );
        assert_eq!(probes[1].occluded_by, Some(0xA0));

        // The floating torn-off window follows the pointer but must never dock into itself, and it
        // must not hide the window the user releases over.
        let probes = probe_windows(&windows, [20, 20], Some(0xA0));
        assert_eq!(probes.iter().map(|p| p.hwnd).collect::<Vec<_>>(), vec![0xC0]);
        assert!(probes[0].contains_pointer);

        // A zero-DPI window still converts at the documented 1.0x fallback.
        let probes = probe_windows(&[geometry(0xE0, [10, 10], [40, 40], 0)], [30, 30], None);
        assert_eq!(probes[0].client, [20.0, 20.0]);
        assert!(probes[0].contains_pointer);
    }

    #[test]
    fn a_window_of_another_process_in_front_of_a_strip_absorbs_the_pointer() {
        let mi_ref = geometry(0xA0, [100, 100], [1200, 800], 96);

        // Explorer is maximized in front of the strip: the release must float, not dock into a strip
        // the user cannot see, while the strip keeps its client point for tear-off hysteresis.
        let explorer = foreign(0xE0, [0, 0, 2560, 1440]);
        let probes = probe_windows(&[explorer, mi_ref], [400, 400], None);
        assert_eq!(probes.len(), 1, "foreign windows are not probes");
        assert!(!probes[0].contains_pointer);
        assert_eq!(probes[0].occluded_by, Some(0xE0));
        assert_eq!(probes[0].client, [300.0, 300.0]);

        // A pointer over the desktop beside the maximized window is not a dock target either even
        // though the strip's client rect contains it.
        let corner = foreign(0xE0, [3000, 0, 3200, 100]);
        assert!(probe_windows(&[corner, mi_ref], [400, 400], None)[0].contains_pointer);

        // Explorer's caption and border absorb the pointer too: a release over its titlebar must not
        // dock into the strip underneath.
        let titlebar = foreign(0xE1, [380, 300, 900, 700]);
        let probes = probe_windows(&[titlebar, mi_ref], [385, 310], None);
        assert!(!probes[0].contains_pointer);
        assert_eq!(probes[0].occluded_by, Some(0xE1));

        // A MiRef window above the foreign one still receives the pointer and remains the target.
        let above = geometry(0xB0, [300, 300], [400, 300], 96);
        let probes = probe_windows(&[above, explorer, mi_ref], [400, 400], None);
        assert_eq!(
            probes.iter().map(|p| p.hwnd).collect::<Vec<_>>(),
            vec![0xB0, 0xA0]
        );
        assert!(probes[0].contains_pointer);
        assert_eq!(probes[0].occluded_by, None);
        assert!(!probes[1].contains_pointer, "the strip under both windows is not a target");
        assert_eq!(probes[1].occluded_by, Some(0xB0));
    }

    #[test]
    fn poll_reports_one_sample_per_new_position_then_the_release_once() {
        let mut drag = HeldDrag::new(0xA00, 96);
        // First tick always reports where the held cursor is.
        assert_eq!(drag.on_poll(true, [100, 100]), PollAction::Sample);
        assert_eq!(drag.last(), Some([100, 100]));

        // A still cursor at 60 Hz must not flood the coordinator.
        assert_eq!(drag.on_poll(true, [100, 100]), PollAction::Idle);

        assert_eq!(drag.on_poll(true, [160, 140]), PollAction::Sample);
        assert_eq!(drag.on_poll(false, [160, 140]), PollAction::Release);
        assert!(drag.is_finished());
        // The release is single-use: later ticks and capture changes are ignored.
        assert_eq!(drag.on_poll(false, [160, 140]), PollAction::Idle);
        assert_eq!(drag.on_capture_changed(false), CaptureChange::Ignored);
    }

    #[test]
    fn a_capture_change_is_a_release_when_the_button_is_already_up() {
        // GPUI releases capture immediately before dispatching WM_LBUTTONUP.
        let mut released = HeldDrag::new(0xA00, 96);
        released.on_poll(true, [10, 10]);
        assert_eq!(released.on_capture_changed(false), CaptureChange::Released);
        assert!(released.is_finished());

        // Capture stolen mid-drag rolls the move back.
        let mut stolen = HeldDrag::new(0xA00, 96);
        stolen.on_poll(true, [10, 10]);
        assert_eq!(stolen.on_capture_changed(true), CaptureChange::Cancelled);
        assert!(stolen.is_finished());

        // A capture change before the first tick is still a release when the button is up.
        let mut early = HeldDrag::new(0xA00, 96);
        assert_eq!(early.on_capture_changed(false), CaptureChange::Released);
    }

    #[test]
    fn async_key_state_uses_the_currently_down_bit() {
        assert!(button_down(0x8000u16 as i16));
        assert!(button_down(-32768));
        // Pressed-and-released since the last poll is not held.
        assert!(!button_down(0x0001));
        assert!(!button_down(0));
    }

    #[test]
    fn desktop_screen_points_use_the_drag_start_dpi_while_client_points_use_each_window_dpi() {
        // Dragging on a 150% display: the screen frame divides by the start scale.
        let drag = HeldDrag::new(0xA00, 144);
        assert_eq!(drag.start_dpi(), 144);
        assert_eq!(drag.desktop_point([300, 150]), [200.0, 100.0]);
        assert_eq!(drag.desktop_point([-300, 0]), [-200.0, 0.0]);

        // A zero-DPI origin falls back to 1.0x instead of dividing by zero.
        let fallback = HeldDrag::new(0xA00, 0);
        assert_eq!(fallback.desktop_point([300, 150]), [300.0, 150.0]);

        // The same physical point probed on a 200% window becomes a smaller logical client point.
        let windows = [geometry(0xC0, [1000, 500], [800, 600], 192)];
        let probes = probe_windows(&windows, [1080, 540], None);
        assert_eq!(probes[0].client, [40.0, 20.0]);
        assert!(probes[0].contains_pointer);
    }

    #[test]
    fn crossing_a_dpi_boundary_places_the_floating_window_on_the_target_display() {
        // Drag started at 96 DPI on the 100% display at (0, 0); the cursor is now on the 200% display
        // whose physical origin is (1920, 0).
        let drag = HeldDrag::new(0xA00, 96);
        let target = DisplayGeometry { origin: [1920, 0], dpi: 192 };
        let sample = pointer_sample([2000, 120], drag.start_dpi(), target, &[], None);

        // The slop frame keeps the start scale, exactly as `TabDrag::press` recorded it.
        assert_eq!(sample.screen, [2000.0, 120.0]);
        assert_eq!(drag.desktop_point([2000, 120]), sample.screen);

        // Placement uses the display the cursor is actually on: that display's origin is divided by
        // its own scale, so a window placed at `placement` is under the cursor...
        assert_eq!(sample.pointer_dpi, 192);
        assert_eq!(sample.pointer_display_origin, [1920, 0]);
        assert_eq!(sample.placement, [1000.0, 60.0]);
        let display_origin = display_logical_origin([1920, 0], 192);
        assert_eq!(display_origin, [960.0, 0.0]);
        assert_eq!(
            [sample.placement[0] - display_origin[0], sample.placement[1] - display_origin[1]],
            [40.0, 60.0],
            "the cursor stays 40x60 points right of the display's logical origin"
        );
        // ... whereas the start-scale slop frame would put it 1040 points away from the display origin
        // (1000 points from the cursor), the bug this frame split fixes.
        assert_eq!(sample.screen[0] - display_origin[0], 1040.0);

        // On one display the two frames agree; a 0-DPI display falls back to 1.0x.
        let one = pointer_sample([2000, 120], drag.start_dpi(), one_hundred_percent([0, 0]), &[], None);
        assert_eq!(one.screen, one.placement);
        let unknown = pointer_sample([30, 40], 96, DisplayGeometry { origin: [0, 0], dpi: 0 }, &[], None);
        assert_eq!(unknown.placement, [30.0, 40.0]);
        assert_eq!(unknown.pointer_dpi, 0);
    }

    #[test]
    fn a_resize_only_or_cancelled_move_never_reports_a_docked_gesture() {
        // Border resize: Win32 sends WM_ENTERSIZEMOVE/WM_EXITSIZEMOVE and no WM_MOVING at all.
        let mut resize = MoveGesture::default();
        resize.on_enter();
        assert_eq!(resize.on_exit(), None, "a resize is not a caption drag");
        assert!(!resize.is_tracking());

        // A cancelled move (Escape or a click without moving) never sends WM_MOVING either.
        let mut cancelled = MoveGesture::default();
        cancelled.on_enter();
        assert_eq!(cancelled.on_exit(), None);

        // A real caption drag starts on the first WM_MOVING and ends exactly once.
        let mut drag = MoveGesture::default();
        drag.on_enter();
        assert_eq!(drag.on_moving(), WindowMovePhase::Started);
        assert!(drag.is_tracking());
        assert_eq!(drag.on_moving(), WindowMovePhase::Moved);
        assert_eq!(drag.on_exit(), Some(WindowMovePhase::Ended));
        assert_eq!(drag.on_exit(), None, "the end is reported once");
        assert!(!drag.is_tracking());

        // A second gesture reports its own start and end.
        drag.on_enter();
        assert_eq!(drag.on_moving(), WindowMovePhase::Started);
        assert_eq!(drag.on_exit(), Some(WindowMovePhase::Ended));

        // A resize that follows a completed move reports nothing.
        drag.on_enter();
        assert_eq!(drag.on_exit(), None);
    }

    #[test]
    fn a_full_event_queue_keeps_the_end_of_a_move_and_drops_only_stale_positions() {
        let (sender, receiver) = async_channel::bounded(EVENT_BUFFER);
        // A caption drag runs inside Win32's modal move loop, so a long drag queues one update per
        // WM_MOVING while the consumer never gets a turn.
        for x in 0..EVENT_BUFFER as i32 {
            assert!(deliver(&sender, move_sample(x, WindowMovePhase::Moved)));
        }

        // The terminal message must still be delivered: it evicts the stale head of the backlog.
        let ended = move_sample(EVENT_BUFFER as i32, WindowMovePhase::Ended);
        assert!(deliver(&sender, ended.clone()));
        let drained: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
        assert_eq!(drained.len(), EVENT_BUFFER, "the ring stays bounded");
        assert_eq!(drained.first(), Some(&move_sample(1, WindowMovePhase::Moved)));
        assert_eq!(drained.last(), Some(&ended));

        // A release behind a backlog of samples is never lost either (drops and Escape are as
        // terminal as the end of a move).
        let press = pointer_sample([10, 20], 96, one_hundred_percent([0, 0]), &[], None);
        for x in 0..EVENT_BUFFER as i32 {
            assert!(deliver(&sender, move_sample(x, WindowMovePhase::Moved)));
        }
        assert!(deliver(&sender, TabPointerEvent::Released(press.clone())));
        let drained: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
        assert_eq!(drained.len(), EVENT_BUFFER);
        assert_eq!(drained.last(), Some(&TabPointerEvent::Released(press)));
    }

    #[test]
    fn the_pointer_sample_reports_the_target_window_and_the_physical_cursor() {
        // Two windows on the same 100% display: only the one under the pointer is the dock target and
        // the sample keeps both the physical pixel and the start-scale point.
        let windows = [geometry(0xA0, [0, 0], [800, 600], 96), geometry(0xB0, [900, 0], [800, 600], 96)];
        let drag = hold_at([950, 100]);
        let sample = super::pointer_sample(
            [950, 100],
            drag.start_dpi(),
            one_hundred_percent([0, 0]),
            &windows,
            None,
        );
        assert_eq!(sample.physical, [950, 100]);
        assert_eq!(sample.windows.len(), 2);
        assert_eq!(sample.windows[0].hwnd, 0xA0);
        assert!(!sample.windows[0].contains_pointer);
        assert_eq!(sample.windows[1].hwnd, 0xB0);
        assert!(sample.windows[1].contains_pointer);
        assert_eq!(sample.windows[1].client, [50.0, 100.0]);
        assert_eq!(sample.screen, [950.0, 100.0]);
    }
}
