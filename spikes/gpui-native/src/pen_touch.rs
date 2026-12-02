//! Pen pressure/eraser and touchscreen gestures from the platform (`#53`, `#163`).
//!
//! * Pen: [`install`] watches the OS's tablet events (macOS `NSEvent` tablet points/proximity, Windows
//!   `WM_POINTER*` pen info) and keeps the latest [`PenSample`]; pointer events built by the shell read
//!   it through [`current`] for `Pointer::pressure`, and an eraser tip flips to the Eraser draw mode via
//!   [`PenState::eraser_action`].
//! * Touch (Windows touchscreens; macOS trackpads already arrive as gpui scroll/pinch events):
//!   [`TouchTracker`] turns raw contacts into two-finger pan (`Event::Wheel`, precise), pinch
//!   (`Event::Pinch`) and long-press (a right click, which opens the context menu). One-finger touches
//!   stay with the OS's mouse promotion, so taps and drags behave as clicks and drags.
#![allow(dead_code)]

use ref_core::Event;
use ref_core::gesture::{Button, Pointer, Wheel};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A finger held this long without moving is a long press.
pub(crate) const LONG_PRESS: Duration = Duration::from_millis(500);
/// Movement (logical px) that turns a press into a drag.
pub(crate) const SLOP: f64 = 8.;

/// Normalized pen pressure (`0.0..=1.0`) from a raw platform value.
pub(crate) fn pressure(raw: f32) -> f32 {
    if raw.is_finite() { raw.clamp(0.0, 1.0) } else { 0.0 }
}

/// The pen's state at its latest report.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PenSample {
    /// `0.0..=1.0`.
    pub pressure: f32,
    /// The eraser end (or the eraser button) is down.
    pub eraser: bool,
}

static PEN: Mutex<Option<PenSample>> = Mutex::new(None);

fn set_pen(sample: Option<PenSample>) {
    *PEN.lock().unwrap_or_else(|e| e.into_inner()) = sample;
}

/// The pen's latest sample while it is near the tablet; `None` for mouse and touch input.
pub(crate) fn current() -> Option<PenSample> {
    *PEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tracks eraser-tip changes so the draw mode follows the pen end in use.
#[derive(Default)]
pub(crate) struct PenState {
    eraser: bool,
}

impl PenState {
    /// The draw-mode action to run when the pen switches between tip and eraser.
    pub(crate) fn eraser_action(&mut self, sample: PenSample) -> Option<ref_core::action::Action> {
        use ref_core::{action::Action, tool::DrawMode};
        if sample.eraser == self.eraser {
            return None;
        }
        self.eraser = sample.eraser;
        Some(Action::DrawMode(if sample.eraser { DrawMode::Eraser } else { DrawMode::Pen }))
    }
}

/// Turns touchscreen contacts into canvas gestures. Coordinates are logical window pixels.
#[derive(Default)]
pub(crate) struct TouchTracker {
    contacts: BTreeMap<u32, [f64; 2]>,
    /// One finger down: where and when it landed, and whether it may still become a long press.
    press: Option<(u32, [f64; 2], Instant, bool)>,
    /// Two fingers down: centroid and spread at the last report.
    pair: Option<([f64; 2], f64)>,
}

fn pointer(at: [f64; 2], button: Button) -> Pointer {
    Pointer { at, button, shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None }
}

impl TouchTracker {
    /// Whether two or more fingers are down (the shell then keeps the contacts from mouse promotion).
    pub(crate) fn multi(&self) -> bool {
        self.contacts.len() >= 2
    }

    fn two(&self) -> Option<([f64; 2], f64)> {
        let mut it = self.contacts.values();
        let (a, b) = (it.next()?, it.next()?);
        let centre = [(a[0] + b[0]) / 2., (a[1] + b[1]) / 2.];
        Some((centre, (a[0] - b[0]).hypot(a[1] - b[1])))
    }

    /// A finger touched down.
    pub(crate) fn down(&mut self, id: u32, at: [f64; 2], now: Instant) -> Vec<Event> {
        self.contacts.insert(id, at);
        match self.contacts.len() {
            1 => {
                self.press = Some((id, at, now, true));
                Vec::new()
            }
            _ => {
                self.press = None;
                self.pair = self.two();
                // The first finger was promoted to a mouse press: drop that gesture before panning.
                vec![Event::PointerCancel]
            }
        }
    }

    /// A finger moved (or the digitizer re-reported a resting finger).
    pub(crate) fn moved(&mut self, id: u32, at: [f64; 2], now: Instant) -> Vec<Event> {
        let Some(slot) = self.contacts.get_mut(&id) else { return Vec::new() };
        *slot = at;
        let mut out = Vec::new();
        if let Some((pid, start, _, armed)) = &mut self.press
            && *pid == id
            && *armed
            && (at[0] - start[0]).hypot(at[1] - start[1]) > SLOP
        {
            *armed = false;
        }
        out.extend(self.tick(now));
        if let (Some((prev_c, prev_d)), Some((c, d))) = (self.pair, self.two()) {
            let (dx, dy) = (c[0] - prev_c[0], c[1] - prev_c[1]);
            if dx != 0. || dy != 0. {
                // Content follows the fingers, like a trackpad's natural scroll (see `wheel_input`).
                out.push(Event::Wheel(Wheel { at: c, dx: -dx, dy: -dy, ctrl: false, shift: false, alt: false, lines: false, precise: true }));
            }
            if prev_d > 0. && d > 0. && d != prev_d {
                out.push(Event::Pinch { at: c, delta: d / prev_d - 1., alt: false });
            }
            self.pair = Some((c, d));
        }
        out
    }

    /// A finger lifted or the OS cancelled it.
    pub(crate) fn up(&mut self, id: u32) {
        self.contacts.remove(&id);
        self.press = self.press.filter(|(pid, ..)| *pid != id);
        // Lifting one of three fingers keeps a pair: measure from the remaining two.
        self.pair = self.two();
    }

    /// Fire a long press once a single resting finger has been held for [`LONG_PRESS`].
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<Event> {
        match &mut self.press {
            Some((_, at, since, armed)) if *armed && now.duration_since(*since) >= LONG_PRESS => {
                *armed = false;
                let at = *at;
                vec![Event::PointerCancel, Event::PointerDown(pointer(at, Button::Right)), Event::PointerUp(pointer(at, Button::Right))]
            }
            _ => Vec::new(),
        }
    }
}

/// Start the platform pen/touch hooks for a window. `on_event` receives touch gestures (Windows) and
/// runs on the UI thread; pen samples go to [`current`].
#[cfg(target_os = "macos")]
pub(crate) fn install(_window: raw_window_handle::RawWindowHandle, on_event: impl Fn(Event) + 'static) {
    drop(on_event);
    mac::install_pen_monitor();
}

#[cfg(target_os = "windows")]
pub(crate) fn install(window: raw_window_handle::RawWindowHandle, on_event: impl Fn(Event) + 'static) {
    if let raw_window_handle::RawWindowHandle::Win32(handle) = window {
        win::install(handle.hwnd.get() as _, Box::new(on_event));
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn install(_window: raw_window_handle::RawWindowHandle, on_event: impl Fn(Event) + 'static) {
    drop(on_event);
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use block2::RcBlock;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventSubtype, NSEventType, NSPointingDeviceType};
    use std::ptr::NonNull;
    use std::sync::Once;

    /// One app-wide local monitor: it only observes and returns every event unchanged.
    pub(super) fn install_pen_monitor() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let eraser = std::cell::Cell::new(false);
            let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
                // SAFETY: AppKit passes a live event for the duration of the handler.
                let e = unsafe { event.as_ref() };
                let kind = e.r#type();
                let proximity = kind == NSEventType::TabletProximity
                    || (kind != NSEventType::TabletPoint && e.subtype() == NSEventSubtype::TabletProximity);
                if proximity {
                    if e.isEnteringProximity() {
                        eraser.set(e.pointingDeviceType() == NSPointingDeviceType::Eraser);
                        set_pen(Some(PenSample { pressure: 0., eraser: eraser.get() }));
                    } else {
                        set_pen(None);
                    }
                } else if kind == NSEventType::TabletPoint || e.subtype() == NSEventSubtype::TabletPoint {
                    set_pen(Some(PenSample { pressure: pressure(e.pressure()), eraser: eraser.get() }));
                }
                event.as_ptr()
            });
            let mask = NSEventMask::TabletPoint
                | NSEventMask::TabletProximity
                | NSEventMask::LeftMouseDown
                | NSEventMask::LeftMouseDragged
                | NSEventMask::LeftMouseUp;
            // SAFETY: the handler returns the event it was given; the monitor lives for the app's lifetime.
            let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
            std::mem::forget(monitor);
            std::mem::forget(block);
        });
    }
}

#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use std::cell::RefCell;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::Pointer::{
        GetPointerInfo, GetPointerPenInfo, GetPointerType, POINTER_INFO, POINTER_PEN_INFO,
    };
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PT_PEN, PT_TOUCH, WM_NCDESTROY, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN,
        WM_POINTERLEAVE, WM_POINTERUP, WM_POINTERUPDATE,
    };

    const SUBCLASS_ID: usize = 0x4d52_5054; // "MRPT"

    struct Hook {
        tracker: RefCell<TouchTracker>,
        on_event: Box<dyn Fn(Event)>,
    }

    pub(super) fn install(hwnd: HWND, on_event: Box<dyn Fn(Event)>) {
        let hook = Box::new(Hook { tracker: RefCell::new(TouchTracker::default()), on_event });
        let data = Box::into_raw(hook) as usize;
        // SAFETY: `hwnd` is a live window owned by this thread; `data` is freed on WM_NCDESTROY.
        if unsafe { SetWindowSubclass(hwnd, Some(proc_), SUBCLASS_ID, data) } == 0 {
            // SAFETY: the subclass was not installed, so nothing else owns `data`.
            drop(unsafe { Box::from_raw(data as *mut Hook) });
        }
    }

    fn client_at(hwnd: HWND, info: &POINTER_INFO) -> [f64; 2] {
        let mut p = POINT { x: info.ptPixelLocation.x, y: info.ptPixelLocation.y };
        // SAFETY: plain Win32 calls on a live window.
        let dpi = unsafe {
            ScreenToClient(hwnd, &mut p);
            GetDpiForWindow(hwnd)
        };
        let scale = if dpi == 0 { 1. } else { f64::from(dpi) / 96. };
        [f64::from(p.x) / scale, f64::from(p.y) / scale]
    }

    unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, data: usize) -> LRESULT {
        // SAFETY: `data` is the `Hook` installed above and lives until WM_NCDESTROY.
        let hook = unsafe { &*(data as *const Hook) };
        if msg == WM_NCDESTROY {
            // SAFETY: last message for this window: remove the subclass, then free the hook.
            unsafe {
                RemoveWindowSubclass(hwnd, Some(proc_), SUBCLASS_ID);
                drop(Box::from_raw(data as *mut Hook));
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
        }
        if matches!(msg, WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERLEAVE | WM_POINTERCAPTURECHANGED) {
            let id = (wparam & 0xffff) as u32;
            let mut kind = 0;
            // SAFETY: pointer queries for the id in this message.
            if unsafe { GetPointerType(id, &mut kind) } != 0 {
                if kind == PT_PEN {
                    let mut pen: POINTER_PEN_INFO = unsafe { std::mem::zeroed() };
                    if matches!(msg, WM_POINTERLEAVE | WM_POINTERCAPTURECHANGED) {
                        set_pen(None);
                    } else if unsafe { GetPointerPenInfo(id, &mut pen) } != 0 {
                        let eraser = pen.penFlags & (PEN_FLAG_ERASER | PEN_FLAG_INVERTED) != 0;
                        set_pen(Some(PenSample { pressure: pressure(pen.pressure as f32 / 1024.), eraser }));
                    }
                } else if kind == PT_TOUCH {
                    let mut info: POINTER_INFO = unsafe { std::mem::zeroed() };
                    let at = (unsafe { GetPointerInfo(id, &mut info) } != 0).then(|| client_at(hwnd, &info));
                    let now = Instant::now();
                    let events = {
                        let mut t = hook.tracker.borrow_mut();
                        match (msg, at) {
                            (WM_POINTERDOWN, Some(at)) => t.down(id, at, now),
                            (WM_POINTERUPDATE, Some(at)) => t.moved(id, at, now),
                            _ => {
                                t.up(id);
                                Vec::new()
                            }
                        }
                    };
                    let multi = hook.tracker.borrow().multi();
                    for event in events {
                        (hook.on_event)(event);
                    }
                    // Two-finger gestures are ours: keep them from being promoted to mouse input.
                    if multi {
                        return 0;
                    }
                }
            }
        }
        // SAFETY: forward everything else to the next window procedure.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_and_eraser_follow_the_pen() {
        use ref_core::{action::Action, tool::DrawMode};
        assert_eq!(pressure(1.4), 1.);
        assert_eq!(pressure(-0.2), 0.);
        assert_eq!(pressure(f32::NAN), 0.);
        let mut pen = PenState::default();
        let tip = PenSample { pressure: 0.4, eraser: false };
        let eraser = PenSample { pressure: 0.4, eraser: true };
        assert_eq!(pen.eraser_action(tip), None);
        assert_eq!(pen.eraser_action(eraser), Some(Action::DrawMode(DrawMode::Eraser)));
        assert_eq!(pen.eraser_action(eraser), None, "only the switch runs the action");
        assert_eq!(pen.eraser_action(tip), Some(Action::DrawMode(DrawMode::Pen)));
    }

    #[test]
    fn two_fingers_pan_and_pinch() {
        let t0 = Instant::now();
        let mut t = TouchTracker::default();
        assert!(t.down(1, [100., 100.], t0).is_empty());
        assert!(matches!(t.down(2, [200., 100.], t0)[..], [Event::PointerCancel]));
        assert!(t.multi());
        // Both fingers move right by 10, one report each: each report pans by half (content follows).
        t.moved(1, [110., 100.], t0);
        let pan = t.moved(2, [210., 100.], t0);
        assert!(pan.iter().any(|e| matches!(e, Event::Wheel(Wheel { dx, dy, precise: true, .. }) if *dx == -5. && *dy == 0.)));
        // Spread from 100 to 120 about a fixed centre: a pinch of +20 %.
        let pinch = t.moved(2, [230., 100.], t0);
        assert!(pinch.iter().any(|e| matches!(e, Event::Pinch { delta, .. } if (*delta - 0.2).abs() < 1e-9)));
        t.up(1);
        assert!(!t.multi());
        assert!(t.moved(2, [240., 100.], t0).is_empty(), "one finger left: back to mouse promotion");
    }

    #[test]
    fn long_press_fires_once_unless_the_finger_moves() {
        let t0 = Instant::now();
        let mut t = TouchTracker::default();
        t.down(1, [50., 50.], t0);
        assert!(t.tick(t0 + LONG_PRESS / 2).is_empty());
        let fired = t.moved(1, [52., 51.], t0 + LONG_PRESS);
        assert!(matches!(fired[..], [Event::PointerCancel, Event::PointerDown(p), Event::PointerUp(_)] if p.button == Button::Right && p.at == [50., 50.]));
        assert!(t.tick(t0 + LONG_PRESS * 2).is_empty(), "fires once");
        t.up(1);
        t.down(1, [50., 50.], t0);
        t.moved(1, [70., 50.], t0 + LONG_PRESS / 4);
        assert!(t.tick(t0 + LONG_PRESS * 2).is_empty(), "a drag is not a long press");
    }
}
