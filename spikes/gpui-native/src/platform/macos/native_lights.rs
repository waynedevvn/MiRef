//! Real AppKit traffic lights for square (borderless) windows.
//!
//! A borderless window has no titlebar, so AppKit gives it no close / minimize / zoom buttons.
//! The system's own buttons (`+[NSWindow standardWindowButton:forStyleMask:]`) are placed where a
//! titled window has them: they look, hover, dim and show the green button's tile menu ("Move &
//! Resize / Fill & Arrange / Full Screen") exactly like every other app, and AppKit tiles the
//! window itself. Their clicks are replayed to transparent GPUI hit areas underneath
//! (`render_window_controls`), so close, minimize, zoom and the window-lock rules stay in one place.

use gpui_kit::Window;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::NSWindow;
use objc2_foundation::{NSPoint, NSRect};
use std::cell::RefCell;
use std::collections::HashMap;

/// `NSWindowCloseButton`, `NSWindowMiniaturizeButton`, `NSWindowZoomButton`.
const BUTTON_KINDS: [usize; 3] = [0, 1, 2];
/// Titled | Closable | Miniaturizable | Resizable: the mask a normal window with traffic lights has.
const BUTTON_STYLE_MASK: usize = 1 | 2 | 4 | 8;
const FULL_SCREEN_PRIMARY: usize = 1 << 7;
const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
const FULL_SCREEN_NONE: usize = 1 << 9;
/// `NSViewMinYMargin`: keeps the button pinned to the top of a non-flipped content view.
const NS_VIEW_MIN_Y_MARGIN: usize = 8;
/// Centre of the first light, in points from `LIGHTS_X` / `LIGHTS_Y`, and the distance between
/// light centres (12 pt hit areas 8 pt apart, as in `render_window_controls`).
const FIRST_CENTRE_X: f64 = 6.0;
const CENTRE_Y: f64 = 6.0;
const CENTRE_STEP: f64 = 20.0;
/// Space around the lights inside their group view (half the group's height).
const GROUP_PAD: f64 = 10.0;

fn lights_x() -> f64 {
    f64::from(crate::shell::tab_strip::LIGHTS_X)
}

fn lights_y() -> f64 {
    f64::from(crate::shell::tab_strip::LIGHTS_Y)
}

define_class!(
    #[unsafe(super(objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    struct LightTarget;
    impl LightTarget {
        /// Replays the click to the transparent GPUI hit area under the button.
        #[unsafe(method(miref_light:))]
        fn light(&self, sender: *mut AnyObject) {
            if sender.is_null() {
                return;
            }
            unsafe { replay_click(sender) };
        }
    }
);

define_class!(
    /// Holds the three lights. AppKit draws their ×/−/+ glyphs while `_mouseInGroup:` is true, the
    /// way a titlebar's button group does.
    #[unsafe(super(objc2_app_kit::NSView))]
    #[thread_kind = MainThreadOnly]
    struct LightsGroup;
    impl LightsGroup {
        #[unsafe(method(_mouseInGroup:))]
        fn mouse_in_group(&self, _button: *mut AnyObject) -> Bool {
            Bool::new(HOVERED.with(|h| h.borrow().contains(&(self as *const Self as usize))))
        }
        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            unsafe {
                let areas: *mut AnyObject = msg_send![self, trackingAreas];
                let n: usize = msg_send![areas, count];
                for i in (0..n).rev() {
                    let a: *mut AnyObject = msg_send![areas, objectAtIndex: i];
                    let _: () = msg_send![self, removeTrackingArea: a];
                }
                // MouseEnteredAndExited | ActiveAlways | InVisibleRect
                let options: usize = 0x01 | 0x80 | 0x200;
                let bounds: NSRect = msg_send![self, bounds];
                let area: *mut AnyObject = msg_send![class!(NSTrackingArea), alloc];
                let area: *mut AnyObject = msg_send![area, initWithRect: bounds, options: options, owner: self, userInfo: std::ptr::null_mut::<AnyObject>()];
                let _: () = msg_send![self, addTrackingArea: area];
                let _: () = msg_send![area, release];
                let _: () = msg_send![super(self), updateTrackingAreas];
            }
        }
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: *mut AnyObject) {
            HOVERED.with(|h| h.borrow_mut().insert(self as *const Self as usize));
            self.redraw_lights();
        }
        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: *mut AnyObject) {
            HOVERED.with(|h| h.borrow_mut().remove(&(self as *const Self as usize)));
            self.redraw_lights();
        }
    }
);

impl LightsGroup {
    fn redraw_lights(&self) {
        unsafe {
            let subviews: *mut AnyObject = msg_send![self, subviews];
            let n: usize = msg_send![subviews, count];
            for i in 0..n {
                let v: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                // `_NSThemeWidget` re-reads `_mouseInGroup:` here (the titlebar group calls it).
                let responds: Bool = msg_send![v, respondsToSelector: sel!(mouseEnteredOrExited)];
                if responds.as_bool() {
                    let _: () = msg_send![v, mouseEnteredOrExited];
                }
                let _: () = msg_send![v, setNeedsDisplay: Bool::YES];
            }
        }
    }
}

struct Entry {
    group: Retained<LightsGroup>,
    window: Weak<NSWindow>,
}

thread_local! {
    static BUTTONS: RefCell<HashMap<usize, Entry>> = RefCell::new(HashMap::new());
    static HOVERED: RefCell<std::collections::HashSet<usize>> = RefCell::new(Default::default());
    static TARGET: RefCell<Option<Retained<LightTarget>>> = const { RefCell::new(None) };
}

/// Centre of light `index` (0 close, 1 minimize, 2 zoom) in a content view's coordinates.
pub(crate) fn light_centre(index: usize, view_height: f64, flipped: bool, lights_x: f64, lights_y: f64) -> NSPoint {
    let x = lights_x + FIRST_CENTRE_X + CENTRE_STEP * index as f64;
    let y_from_top = lights_y + CENTRE_Y;
    NSPoint::new(x, if flipped { y_from_top } else { view_height - y_from_top })
}

/// Shows (square window, controls visible) or hides the system traffic lights.
pub(crate) fn sync_native_lights(window: &Window, show: bool) {
    let Some(win) = super::ns_window_from_window(window) else { return };
    let key = Retained::as_ptr(&win) as usize;
    BUTTONS.with(|m| m.borrow_mut().retain(|_, e| e.window.load().is_some()));
    let existing = BUTTONS.with(|m| m.borrow().get(&key).map(|e| e.group.clone()));
    // SAFETY: main thread (GPUI render), live NSWindow and its content view.
    unsafe {
        if let Some(group) = existing {
            let _: () = msg_send![&*group, setHidden: Bool::new(!show)];
            return;
        }
        if !show {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else { return };
        let content: *mut AnyObject = msg_send![&*win, contentView];
        if content.is_null() {
            return;
        }
        let bounds: NSRect = msg_send![content, bounds];
        let flipped: Bool = msg_send![content, isFlipped];
        let target = TARGET.with(|t| {
            t.borrow_mut()
                .get_or_insert_with(|| msg_send![LightTarget::alloc(mtm), init])
                .clone()
        });
        // The group spans the three lights; each button is centred on its GPUI hit area.
        let first = light_centre(0, bounds.size.height, flipped.as_bool(), lights_x(), lights_y());
        let group_frame = NSRect::new(
            NSPoint::new(first.x - GROUP_PAD, first.y - GROUP_PAD),
            objc2_foundation::NSSize::new(CENTRE_STEP * 2.0 + 2.0 * GROUP_PAD, 2.0 * GROUP_PAD),
        );
        let group: Retained<LightsGroup> = msg_send![LightsGroup::alloc(mtm), initWithFrame: group_frame];
        if !flipped.as_bool() {
            let _: () = msg_send![&*group, setAutoresizingMask: NS_VIEW_MIN_Y_MARGIN];
        }
        for (index, kind) in BUTTON_KINDS.into_iter().enumerate() {
            let button: *mut AnyObject = msg_send![
                class!(NSWindow),
                standardWindowButton: kind,
                forStyleMask: BUTTON_STYLE_MASK
            ];
            let Some(button) = Retained::retain(button) else { continue };
            let frame: NSRect = msg_send![&*button, frame];
            // Group-local centre: GROUP_PAD in from the group's left/bottom, CENTRE_STEP apart.
            let cx = GROUP_PAD + CENTRE_STEP * index as f64;
            let origin = NSPoint::new(cx - frame.size.width / 2.0, GROUP_PAD - frame.size.height / 2.0);
            let _: () = msg_send![&*button, setFrameOrigin: origin];
            let _: () = msg_send![&*button, setTarget: &*target];
            let _: () = msg_send![&*button, setAction: sel!(miref_light:)];
            let _: () = msg_send![&*group, addSubview: &*button];
        }
        let _: () = msg_send![content, addSubview: &*group];
        // The tile menu lists "Full Screen" only for windows that can be a full-screen primary.
        let behaviour: usize = msg_send![&*win, collectionBehavior];
        let primary = (behaviour & !FULL_SCREEN_AUXILIARY & !FULL_SCREEN_NONE) | FULL_SCREEN_PRIMARY;
        let _: () = msg_send![&*win, setCollectionBehavior: primary];
        BUTTONS.with(|m| {
            m.borrow_mut().insert(key, Entry { group, window: Weak::from_retained(&win) });
        });
    }
}

/// Sends a left click at the button's centre to its window with the button hidden, so it lands on
/// the GPUI hit area underneath.
unsafe fn replay_click(button: *mut AnyObject) {
    unsafe {
        let window: *mut AnyObject = msg_send![button, window];
        if window.is_null() {
            return;
        }
        let frame: NSRect = msg_send![button, frame];
        let superview: *mut AnyObject = msg_send![button, superview];
        let centre = NSPoint::new(frame.origin.x + frame.size.width / 2.0, frame.origin.y + frame.size.height / 2.0);
        let in_window: NSPoint = msg_send![superview, convertPoint: centre, toView: std::ptr::null_mut::<AnyObject>()];
        let number: isize = msg_send![window, windowNumber];
        let ts: f64 = {
            let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
            msg_send![info, systemUptime]
        };
        let _: () = msg_send![button, setHidden: Bool::YES];
        for kind in [1usize /* NSEventTypeLeftMouseDown */, 2 /* NSEventTypeLeftMouseUp */] {
            let event: *mut AnyObject = msg_send![
                class!(NSEvent),
                mouseEventWithType: kind,
                location: in_window,
                modifierFlags: 0usize,
                timestamp: ts,
                windowNumber: number,
                context: std::ptr::null_mut::<AnyObject>(),
                eventNumber: 0isize,
                clickCount: 1isize,
                pressure: 1.0f32
            ];
            if !event.is_null() {
                let _: () = msg_send![window, sendEvent: event];
            }
        }
        let _: () = msg_send![button, setHidden: Bool::NO];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lights_sit_on_the_gpui_hit_areas() {
        // Hit areas: 12 pt, 8 pt apart from LIGHTS_X; centres at +6, +26, +46.
        let close = light_centre(0, 900.0, false, 13.0, 13.5);
        assert_eq!((close.x, close.y), (19.0, 900.0 - 19.5));
        let zoom = light_centre(2, 900.0, true, 13.0, 13.5);
        assert_eq!((zoom.x, zoom.y), (59.0, 19.5));
    }
}
