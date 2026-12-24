//! macOS platform implementation: Metal canvas host, AppKit window flags, Carbon hotkey,
//! custom rotate cursor, NSOpenPanel, drag-and-drop & pasteboard, bundle updater, and local time.
mod drag;
pub mod tab_pointer;
pub mod activation;
mod levels;
mod native_lights;

pub use drag::DragHookGuard;

use super::SyncSnapshot;
use anyhow::{Context, Result, ensure};
use block2::RcBlock;
use gpui_kit::Window;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{MainThreadMarker, MainThreadOnly, class, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSEvent, NSEventMask, NSEventType, NSView, NSWindow,
    NSWindowOrderingMode,
};
use objc2_foundation::{NSArray, NSData, NSPoint, NSRect, NSSize, NSString, NSURL};
use objc2_quartz_core::CAMetalLayer;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use ref_core::theme;
use ref_core::update::{self, VerifiedRelease};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub type CanvasSurface = Retained<CAMetalLayer>;

fn retain_until_callback<T: 'static, A>(value: T, finish: impl Fn(A) + 'static) -> impl Fn(A) + 'static {
    let value = std::cell::RefCell::new(Some(value));
    move |result| {
        let _retained = value.borrow_mut().take();
        finish(result);
    }
}

/// AppKit's interactive sampler reads other apps without screen-recording permission.
pub fn pick_screen_color(finish: impl Fn(Option<[u8; 4]>) + 'static) {
    use objc2_app_kit::{NSColor, NSColorSampler, NSColorSpace};
    let sampler = NSColorSampler::new();
    // The callback owns the sampler until it runs, including when the user cancels.
    let finish = retain_until_callback(sampler.clone(), finish);
    let handler = RcBlock::new(move |color: *mut NSColor| {
        let rgba = unsafe { color.as_ref() }
            .and_then(|color| color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace()))
            .map(|color| {
                let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                [channel(color.redComponent()), channel(color.greenComponent()), channel(color.blueComponent()), 255]
            });
        finish(rgba);
    });
    unsafe { sampler.showSamplerWithSelectionHandler(&handler); }
}

pub const UPDATE_FEED: &str = update::FEED_MACOS;
pub const UPDATE_PLATFORM: &str = update::PLATFORM_MACOS;

const STATE_FILE: &str = "window.json";
const MAX_WINDOW_DIM: f32 = 16384.0;
const NS_WINDOW_STYLE_MASK_BORDERLESS: usize = 0;
const NS_WINDOW_STYLE_MASK_TITLED: usize = 1 << 0;
const NS_WINDOW_STYLE_MASK_CLOSABLE: usize = 1 << 1;
const NS_WINDOW_STYLE_MASK_MINIATURIZABLE: usize = 1 << 2;
const NS_WINDOW_STYLE_MASK_RESIZABLE: usize = 1 << 3;
const NS_WINDOW_STYLE_MASK_FULL_SCREEN: usize = 1 << 14;
const NS_WINDOW_STYLE_MASK_FULL_SIZE_CONTENT_VIEW: usize = 1 << 15;
const DEFAULT_TITLED_STYLE_MASK: usize = NS_WINDOW_STYLE_MASK_TITLED
    | NS_WINDOW_STYLE_MASK_CLOSABLE
    | NS_WINDOW_STYLE_MASK_MINIATURIZABLE
    | NS_WINDOW_STYLE_MASK_FULL_SIZE_CONTENT_VIEW;

// ---------------------------------------------------------------------------
// Canvas host & window chrome
// ---------------------------------------------------------------------------

unsafe extern "C" {
    fn gpui_macos_set_custom_cursor(cursor: *mut AnyObject);
    fn gpui_macos_set_render_while_occluded(window: *mut AnyObject, enabled: bool);
    fn gpui_macos_set_custom_cursor_for_window(window: *mut AnyObject, cursor: *mut AnyObject);
    fn gpui_macos_set_style_reconcile_hook(
        hook: Option<extern "C" fn(*mut AnyObject, *mut AnyObject)>,
    );
    fn gpui_macos_set_style_mask_keeping_focus(
        window: *mut AnyObject,
        view: *mut AnyObject,
        mask: usize,
    );
    fn gpui_macos_set_window_closed_hook(
        hook: Option<extern "C" fn(*mut AnyObject, *mut std::ffi::c_void)>,
        ctx: *mut std::ffi::c_void,
    );
}

pub(crate) fn ns_window_from_window(window: &Window) -> Option<Retained<NSWindow>> {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return None };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    content.window()
}

pub(crate) fn ns_window_key(window: &Window) -> Option<usize> {
    ns_window_from_window(window).map(|w| Retained::as_ptr(&w) as usize)
}

pub(crate) fn ns_view_from_window(window: &Window) -> Option<Retained<NSView>> {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return None };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    struct CanvasView;
    impl CanvasView {
        // Every click belongs to gpui.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView { std::ptr::null_mut() }
    }
);

struct CanvasLayerEntry {
    layer: Retained<CAMetalLayer>,
    canvas_view: Option<Weak<NSView>>,
    owner_window: Option<Weak<NSWindow>>,
}

thread_local! {
    static LAYERS: std::cell::RefCell<HashMap<usize, CanvasLayerEntry>> =
        std::cell::RefCell::new(HashMap::new());
}

fn prune_dead_layers(map: &mut HashMap<usize, CanvasLayerEntry>) {
    map.retain(|_, entry| {
        entry
            .owner_window
            .as_ref()
            .is_none_or(|w| w.load().is_some())
    });
}

pub fn attach_canvas(window: &Window) -> Result<Retained<CAMetalLayer>, String> {
    let mtm = MainThreadMarker::new().ok_or("The canvas view needs the main thread")?;
    let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return Err("Not an AppKit window".into()) };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let ns_window = content.window().ok_or("The content view has no window")?;
    let key = Retained::as_ptr(&ns_window) as usize;
    let parent = unsafe { content.superview() }.ok_or("The content view has no parent")?;
    let view: Retained<CanvasView> = unsafe { msg_send![CanvasView::alloc(mtm), initWithFrame: parent.bounds()] };
    let layer = CAMetalLayer::layer();
    layer.setOpaque(true);
    layer.setFramebufferOnly(true);
    layer.setDisplaySyncEnabled(true);
    layer.setMaximumDrawableCount(2);
    view.setLayer(Some(&layer));
    view.setWantsLayer(true);
    view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    parent.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, Some(content));
    let view_weak = unsafe { Retained::retain(Retained::as_ptr(&view) as *mut NSView) }
        .map(|r| Weak::from_retained(&r));
    let old_view = LAYERS.with(|l| {
        let mut map = l.borrow_mut();
        prune_dead_layers(&mut map);
        map.insert(
            key,
            CanvasLayerEntry {
                layer: layer.clone(),
                canvas_view: view_weak,
                owner_window: Some(Weak::from_retained(&ns_window)),
            },
        )
        .and_then(|old| old.canvas_view)
        .and_then(|w| w.load())
    });
    if let Some(old_view) = old_view {
        old_view.removeFromSuperview();
    }
    Ok(layer)
}

fn detach_canvas_key(key: usize) {
    let old_view = LAYERS.with(|l| {
        let mut map = l.borrow_mut();
        prune_dead_layers(&mut map);
        map.remove(&key)
            .and_then(|entry| entry.canvas_view)
            .and_then(|w| w.load())
    });
    if let Some(old_view) = old_view {
        old_view.removeFromSuperview();
    }
}

/// Remove the canvas `CAMetalLayer` registration and backing `CanvasView` for `window`,
/// leaving all other windows' surfaces intact.
#[allow(dead_code)]
pub fn detach_canvas(window: &Window) {
    if let Some(key) = ns_window_key(window) {
        detach_canvas_key(key);
    }
}

/// Look up the registered `CAMetalLayer` for `window`, if any.
#[allow(dead_code)]
pub fn layer_for_window(window: &Window) -> Option<Retained<CAMetalLayer>> {
    let key = ns_window_key(window)?;
    LAYERS.with(|l| l.borrow().get(&key).map(|e| e.layer.clone()))
}

/// RAII guard cleaning up per-window macOS platform state (canvas layer, click-through state,
/// restored bounds cache, custom cursor, and Escape hotkey refcount) when dropped.
#[allow(dead_code)]
pub struct WindowSurfaceGuard {
    window_key: usize,
    window: Weak<NSWindow>,
}

impl Drop for WindowSurfaceGuard {
    fn drop(&mut self) {
        unregister_window_key(self.window_key, self.window.load());
    }
}

/// Create an RAII [`WindowSurfaceGuard`] bound to `window`'s owning `NSWindow`.
#[allow(dead_code)]
pub fn register_window(window: &Window) -> Option<WindowSurfaceGuard> {
    let ns_window = ns_window_from_window(window)?;
    let window_key = Retained::as_ptr(&ns_window) as usize;
    Some(WindowSurfaceGuard {
        window_key,
        window: Weak::from_retained(&ns_window),
    })
}

/// Tear down all per-window macOS surface registrations (layer, click-through state,
/// restored bounds cache, and custom cursor) for `window`, leaving every other window intact.
#[allow(dead_code)]
pub fn unregister_window(window: &Window) {
    if let Some(ns_window) = ns_window_from_window(window) {
        let key = Retained::as_ptr(&ns_window) as usize;
        unregister_window_key(key, Some(ns_window));
    }
}

fn unregister_window_key(key: usize, live_window: Option<Retained<NSWindow>>) {
    tab_pointer::on_ns_window_closed(key);
    levels::forget(key);
    detach_canvas_key(key);
    LOCKED_WINDOWS.with(|set| {
        set.borrow_mut().remove(&key);
    });
    MAXIMIZE_OWN_SPACE.with(|set| {
        set.borrow_mut().remove(&key);
    });
    SAVED_STYLE_MASK.with(|map| {
        map.borrow_mut().remove(&key);
    });
    SQUARE_WINDOWS.with(|set| {
        set.borrow_mut().remove(&key);
    });
    RESIZE_BORDER_PX.with(|map| {
        map.borrow_mut().remove(&key);
    });
    EDGE_RESIZE.with(|cell| {
        let mut mgr = cell.borrow_mut();
        if mgr.active.as_ref().is_some_and(|a| a.window_key == key) {
            mgr.active = None;
        }
        if mgr.cursor_window_key == Some(key) {
            mgr.cursor_window_key = None;
        }
    });
    sync_edge_resize_monitor();
    TRANSPARENT_WINDOWS.with(|set| {
        set.borrow_mut().remove(&key);
    });
    LAST_RESTORED_BOUNDS.with(|cache| {
        cache.borrow_mut().remove(&key);
    });
    let (reset_window, hotkey_desired) = CLICK_THROUGH.with(|cell| {
        let mut mgr = cell.borrow_mut();
        mgr.prune_dead();
        let reset = mgr.unregister_window(key);
        sync_click_through_monitors(&mut mgr);
        (reset, mgr.should_hotkey_be_registered())
    });
    if let Some(win) = reset_window {
        win.setIgnoresMouseEvents(false);
    }
    sync_carbon_hotkey(hotkey_desired);
    if let Some(win) = live_window {
        unsafe {
            gpui_macos_set_custom_cursor_for_window(
                Retained::as_ptr(&win) as *mut AnyObject,
                std::ptr::null_mut(),
            );
        }
    }
}

/// Cocoa handles Retina DPI scaling automatically; register the window-close teardown hook.
pub fn init_process() {
    // SAFETY: Called on the main thread before any window is created. The hook function is a
    // static `extern "C"` callback and carries no context.
    unsafe {
        gpui_macos_set_window_closed_hook(Some(on_gpui_window_closed), std::ptr::null_mut());
        gpui_macos_set_style_reconcile_hook(Some(on_gpui_window_style_reconcile));
    }
    keep_size_across_displays();
}

/// Tear down a window's macOS surface registrations as soon as AppKit closes it.
///
/// `setReleasedWhenClosed: NO` keeps the closed `NSWindow` alive, so pruning dead weak references
/// would alone leave the window's click-through state (and the global Escape hotkey) and canvas
/// layer registered after the window is gone.
extern "C" fn on_gpui_window_closed(window: *mut AnyObject, _ctx: *mut std::ffi::c_void) {
    if window.is_null() {
        return;
    }
    unregister_window_key(window as usize, None);
}

/// No-op on macOS: diagnostic DPI logging is Windows-only.
pub fn log_window_dpi(_window: &Window, _reason: &str) {}

/// macOS uses native traffic lights in rounded mode, and subtle hover-revealed traffic lights
/// in square borderless mode (where `NSWindowStyleMaskTitled` is absent).
pub fn render_window_controls(
    window: &Window,
    hidden: bool,
    explicit_locked: bool,
) -> Option<gpui_kit::AnyElement> {
    let show = !hidden && !window.is_fullscreen() && is_square_window(window);
    native_lights::sync_native_lights(window, show);
    if !show {
        return None;
    }
    use gpui_kit::{InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, div, px};
    // Transparent hit areas: AppKit's own traffic lights sit on top (`native_lights`) and replay
    // their clicks here.
    let dot = |id: &'static str| div().id(id).w(px(12.0)).h(px(12.0));
    let close_btn = dot("mac-square-close").on_mouse_down(
        MouseButton::Left,
        |_e, window, cx| {
            // `windowShouldClose:` re-enters GPUI (`on_window_should_close` borrows the app and the
            // window), so it must not run inside this input handler where both are borrowed:
            // run it from a foreground task, outside the `AppCell` borrow.
            let handle = Window::window_handle(window);
            let weak = ns_window_from_window(window).map(|w| Weak::from_retained(&w));
            cx.spawn(async move |cx| {
                let should = match weak {
                    Some(weak) => {
                        let Some(win) = weak.load() else { return };
                        let ok: Bool = unsafe { msg_send![&*win, windowShouldClose: &*win] };
                        ok.as_bool()
                    }
                    None => true,
                };
                if should {
                    let _ = cx.update(|cx| {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    });
                }
            })
            .detach();
        },
    );
    let min_btn = dot("mac-square-min").on_mouse_down(
        MouseButton::Left,
        |_e, window, _cx| {
            window.minimize_window();
        },
    );
    let zoom_btn = dot("mac-square-zoom")
        // AppKit's green button shows the tile menu on hover; square windows have no system buttons.
        .on_mouse_down(
        MouseButton::Left,
        move |_e, window, cx| {
            // Same as `Action::MaximizeWindow` / title-bar double-click: only an explicit lock
            // blocks maximize; the maximized-only lock is released so a zoomed window restores.
            if !explicit_locked && super::window_locked(window) {
                // The shared lock registry (`super::window_locked`), not only the AppKit one.
                super::set_window_locked(window, false);
            }
            super::toggle_maximize_window(window, cx);
        },
    );
    Some(
        div()
            .id("mac-square-traffic-lights")
            .absolute()
            .left(px(crate::shell::tab_strip::LIGHTS_X))
            .top(px(crate::shell::tab_strip::LIGHTS_Y))
            .flex()
            .items_center()
            .gap(px(8.0))
            .occlude()
            .child(close_btn)
            .child(min_btn)
            .child(zoom_btn)
            .into_any_element(),
    )
}

// ---------------------------------------------------------------------------
// Window bounds query & connected-display clamping
// ---------------------------------------------------------------------------

/// Persisted/restored logical window bounds in unified global top-left coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RestoredWindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

/// Logical rectangle in unified global top-left desktop coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Connected display geometry in unified global top-left coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayWorkArea {
    pub display_id: Option<gpui_kit::DisplayId>,
    pub frame: DisplayRect,
    pub visible: DisplayRect,
}

thread_local! {
    // Keyed by owning `NSWindow`; the weak guard keeps a recycled `NSWindow` address from
    // inheriting a dead window's cached geometry.
    static LAST_RESTORED_BOUNDS: std::cell::RefCell<HashMap<usize, (Weak<NSWindow>, RestoredWindowBounds)>> =
        std::cell::RefCell::new(HashMap::new());
    static LAST_SAVED_BOUNDS: std::cell::Cell<Option<RestoredWindowBounds>> =
        const { std::cell::Cell::new(None) };
    static LOCKED_WINDOWS: std::cell::RefCell<std::collections::HashSet<usize>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
    /// Windows configured to maximize in their own macOS Space (`maximizeOverTaskbar`, `#130`).
    static MAXIMIZE_OWN_SPACE: std::cell::RefCell<std::collections::HashSet<usize>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
    /// Frame of a square window before it was maximized: AppKit forgets its own "user frame" when
    /// `zoom:` runs under a temporary Titled mask, so the second zoom would not restore it.
    static PRE_ZOOM_FRAME: std::cell::RefCell<HashMap<usize, NSRect>> =
        std::cell::RefCell::new(HashMap::new());
    /// Original non-fullscreen base `styleMask` (without `Resizable`) saved before switching to
    /// borderless square mode so toggling back to rounded restores the exact AppKit mask.
    static SAVED_STYLE_MASK: std::cell::RefCell<HashMap<usize, usize>> =
        std::cell::RefCell::new(HashMap::new());
    /// Windows currently styled as square/borderless (`windowStyle == "square"`).
    static SQUARE_WINDOWS: std::cell::RefCell<std::collections::HashSet<usize>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
    /// Per-window logical resize border widths for square borderless edge dragging (`#133`).
    static RESIZE_BORDER_PX: std::cell::RefCell<HashMap<usize, u32>> =
        std::cell::RefCell::new(HashMap::new());
    /// Active edge-resize monitor and drag state for borderless square windows.
    static EDGE_RESIZE: std::cell::RefCell<EdgeResizeManager> =
        std::cell::RefCell::new(EdgeResizeManager::default());
    /// Windows currently marked transparent by `set_window_flags` (overlay mode).
    static TRANSPARENT_WINDOWS: std::cell::RefCell<std::collections::HashSet<usize>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

fn remember_restored_bounds(
    key: usize,
    ns_window: &Retained<NSWindow>,
    bounds: RestoredWindowBounds,
) {
    LAST_RESTORED_BOUNDS.with(|cache| {
        cache
            .borrow_mut()
            .insert(key, (Weak::from_retained(ns_window), bounds));
    });
}

fn cached_restored_bounds(key: usize, ns_window: &NSWindow) -> Option<RestoredWindowBounds> {
    LAST_RESTORED_BOUNDS.with(|cache| {
        let (weak, bounds) = cache.borrow().get(&key).cloned()?;
        // A dead (or deallocating) `NSWindow`'s weak reference loads as `None`, and a reused
        // address cannot revive it, so the cached geometry can never cross windows.
        let live = weak.load()?;
        std::ptr::eq(&*live, ns_window).then_some(bounds)
    })
}

/// Convert an AppKit global bottom-left `NSRect` into unified global top-left coordinates
/// using the primary screen's height (`[NSScreen screens][0].frame.size.height`).
pub fn appkit_frame_to_global_top_left(frame: NSRect, primary_screen_height: f64) -> DisplayRect {
    DisplayRect {
        x: frame.origin.x as f32,
        y: (primary_screen_height - (frame.origin.y + frame.size.height)) as f32,
        width: frame.size.width as f32,
        height: frame.size.height as f32,
    }
}

/// Convert GPUI window bounds (display-local top-left, as reported by `MacWindow::bounds`) into
/// unified global top-left coordinates using that window's screen frame.
fn local_bounds_to_global(
    local: gpui_kit::Bounds<gpui_kit::Pixels>,
    screen_frame: NSRect,
    primary_screen_height: f64,
) -> DisplayRect {
    let screen = appkit_frame_to_global_top_left(screen_frame, primary_screen_height);
    DisplayRect {
        x: screen.x + f32::from(local.origin.x),
        y: screen.y + f32::from(local.origin.y),
        width: f32::from(local.size.width),
        height: f32::from(local.size.height),
    }
}

fn sanitize_restored_bounds(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    maximized: bool,
) -> Option<RestoredWindowBounds> {
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if width < theme::WINDOW_MIN_W || height < theme::WINDOW_MIN_H {
        return None;
    }
    Some(RestoredWindowBounds {
        x: x.round(),
        y: y.round(),
        width: width.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM).round(),
        height: height.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM).round(),
        maximized,
    })
}

/// The mouse position in global top-left logical coordinates (same space as `query_window_bounds`).
pub(crate) fn mouse_screen_location() -> Option<[f32; 2]> {
    let at = NSEvent::mouseLocation();
    Some([at.x as f32, (primary_screen_height()? - at.y) as f32])
}

pub(crate) fn primary_screen_height() -> Option<f64> {
    unsafe {
        let screens: Option<Retained<NSArray<AnyObject>>> = msg_send![class!(NSScreen), screens];
        let screens = screens?;
        if screens.is_empty() {
            return None;
        }
        let primary: Option<Retained<AnyObject>> = msg_send![&*screens, objectAtIndex: 0usize];
        let primary = primary?;
        let frame: NSRect = msg_send![&*primary, frame];
        (frame.size.height.is_finite() && frame.size.height > 0.0).then_some(frame.size.height)
    }
}

/// The system's id of the display the window is on.
pub(crate) fn window_display(window: &Window) -> Option<u32> {
    let ns_window = ns_window_from_window(window)?;
    // SAFETY: a live window, asked on the main thread.
    let screen: Option<Retained<AnyObject>> = unsafe { msg_send![&*ns_window, screen] };
    screen_display_number(&*screen?)
}

pub(crate) fn screen_display_number(screen: &AnyObject) -> Option<u32> {
    unsafe {
        let desc: Option<Retained<AnyObject>> = msg_send![screen, deviceDescription];
        let desc = desc?;
        let key = NSString::from_str("NSScreenNumber");
        let num: Option<Retained<AnyObject>> = msg_send![&*desc, objectForKey: &*key];
        let num = num?;
        let id: u32 = msg_send![&*num, unsignedIntValue];
        Some(id)
    }
}

/// Query all currently connected macOS displays and their visible work areas in unified
/// global top-left coordinates.
pub fn connected_display_work_areas(cx: &gpui_kit::App) -> Vec<DisplayWorkArea> {
    let gpui_displays = cx.displays();
    let mut areas = Vec::new();
    unsafe {
        let screens: Option<Retained<NSArray<AnyObject>>> = msg_send![class!(NSScreen), screens];
        if let Some(screens) = screens
            && !screens.is_empty()
        {
            let primary_h = primary_screen_height().unwrap_or(0.0);
            if primary_h > 0.0 {
                for i in 0..screens.len() {
                    let screen: Option<Retained<AnyObject>> = msg_send![&*screens, objectAtIndex: i];
                    let Some(screen) = screen else { continue };
                    let raw_frame: NSRect = msg_send![&*screen, frame];
                    let raw_visible: NSRect = msg_send![&*screen, visibleFrame];
                    let screen_num = screen_display_number(&screen);
                    let display_id = screen_num.and_then(|num| {
                        let expected = gpui_kit::DisplayId::from(num as u64);
                        gpui_displays
                            .iter()
                            .find(|d| d.id() == expected)
                            .map(|d| d.id())
                    });
                    areas.push(DisplayWorkArea {
                        display_id,
                        frame: appkit_frame_to_global_top_left(raw_frame, primary_h),
                        visible: appkit_frame_to_global_top_left(raw_visible, primary_h),
                    });
                }
            }
        }
    }
    if areas.is_empty() {
        // `MacDisplay::bounds()` reports a `(0, 0)` origin, so only the primary display's
        // display-local geometry matches global top-left coordinates. With `[NSScreen screens]`
        // empty during a reconfiguration, clamping secondary displays onto `(0, 0)` would shift
        // every window by the missing screen origin.
        if let Some(display) = gpui_displays.first() {
            let b = display.bounds();
            let v = display.visible_bounds();
            areas.push(DisplayWorkArea {
                display_id: Some(display.id()),
                frame: DisplayRect {
                    x: f32::from(b.origin.x),
                    y: f32::from(b.origin.y),
                    width: f32::from(b.size.width),
                    height: f32::from(b.size.height),
                },
                visible: DisplayRect {
                    x: f32::from(v.origin.x),
                    y: f32::from(v.origin.y),
                    width: f32::from(v.size.width),
                    height: f32::from(v.size.height),
                },
            });
        }
    }
    areas
}

/// Query the real `NSWindow` restored bounds (global top-left coordinates) and maximized flag.
///
/// While a window is zoomed or in native fullscreen, returns its last recorded non-zoomed
/// windowed bounds so clean-quit session restore preserves the true restored geometry rather than
/// the fullscreen/zoomed frame.
pub fn query_window_bounds(window: &Window) -> Option<RestoredWindowBounds> {
    let ns_window = ns_window_from_window(window)?;
    let key = Retained::as_ptr(&ns_window) as usize;
    let style_mask: usize = unsafe { msg_send![&*ns_window, styleMask] };
    let is_fullscreen = (style_mask & NS_WINDOW_STYLE_MASK_FULL_SCREEN) != 0;
    let maximized = window_is_maximized(window);

    if is_fullscreen {
        if let Some(cached) = cached_restored_bounds(key, &ns_window) {
            return Some(RestoredWindowBounds { maximized: false, ..cached });
        }
        if let gpui_kit::WindowBounds::Fullscreen(b) = window.window_bounds()
            && let Some(primary_h) = primary_screen_height()
        {
            let g = window_screen_local_to_global(&ns_window, b, primary_h);
            return sanitize_restored_bounds(g.x, g.y, g.width, g.height, false);
        }
        return None;
    }

    let current = if let Some(primary_h) = primary_screen_height() {
        let tl = appkit_frame_to_global_top_left(ns_window.frame(), primary_h);
        sanitize_restored_bounds(tl.x, tl.y, tl.width, tl.height, maximized)
    } else {
        match window.window_bounds() {
            gpui_kit::WindowBounds::Windowed(b) | gpui_kit::WindowBounds::Maximized(b) => {
                sanitize_restored_bounds(
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                    maximized,
                )
            }
            gpui_kit::WindowBounds::Fullscreen(_) => None,
        }
    };

    if maximized {
        // The platform's pre-zoom frame is authoritative: `gpui-fast-macos` updates it on every
        // un-zoomed move/resize, so a resize between two saves can never report stale geometry.
        if let Some(primary_h) = primary_screen_height()
            && let gpui_kit::WindowBounds::Maximized(b) = window.window_bounds()
        {
            let g = window_screen_local_to_global(&ns_window, b, primary_h);
            if let Some(bounds) = sanitize_restored_bounds(g.x, g.y, g.width, g.height, true) {
                let windowed = RestoredWindowBounds { maximized: false, ..bounds };
                remember_restored_bounds(key, &ns_window, windowed);
                return Some(bounds);
            }
        }
        // A window sized to the work area without AppKit's zoom has no platform restore frame;
        // fall back to the last windowed frame this process saw.
        if let Some(cached) = cached_restored_bounds(key, &ns_window) {
            return Some(RestoredWindowBounds { maximized: true, ..cached });
        }
        return current;
    }

    if let Some(bounds) = current {
        remember_restored_bounds(key, &ns_window, bounds);
    }
    current
}

/// Convert display-local GPUI bounds reported for `ns_window` into unified global top-left
/// coordinates using the frame of the screen the window currently sits on.
fn window_screen_local_to_global(
    ns_window: &NSWindow,
    local: gpui_kit::Bounds<gpui_kit::Pixels>,
    primary_screen_height: f64,
) -> DisplayRect {
    let screen: Option<Retained<AnyObject>> = unsafe { msg_send![ns_window, screen] };
    let screen_frame = screen.map_or(NSRect::ZERO, |s| unsafe { msg_send![&*s, frame] });
    local_bounds_to_global(local, screen_frame, primary_screen_height)
}

fn rect_intersection_area(ax: f32, ay: f32, aw: f32, ah: f32, b: DisplayRect) -> f32 {
    let x0 = ax.max(b.x);
    let y0 = ay.max(b.y);
    let x1 = (ax + aw).min(b.x + b.width);
    let y1 = (ay + ah).min(b.y + b.height);
    (x1 - x0).max(0.0) * (y1 - y0).max(0.0)
}

fn rect_center_dist_sq(cx: f32, cy: f32, r: DisplayRect) -> f32 {
    let nx = cx.clamp(r.x, r.x + r.width);
    let ny = cy.clamp(r.y, r.y + r.height);
    let dx = cx - nx;
    let dy = cy - ny;
    dx * dx + dy * dy
}

/// Clamp restored global top-left window bounds onto the best-matching connected display's
/// visible work area and return display-local GPUI [`gpui_kit::WindowBounds`] + target [`gpui_kit::DisplayId`].
pub fn clamp_bounds_to_displays(
    bounds: RestoredWindowBounds,
    displays: &[DisplayWorkArea],
    default_size: [f32; 2],
) -> (gpui_kit::WindowBounds, Option<gpui_kit::DisplayId>) {
    let valid_inputs = bounds.x.is_finite()
        && bounds.y.is_finite()
        && bounds.width.is_finite()
        && bounds.height.is_finite();
    let default_w = default_size[0].clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM);
    let default_h = default_size[1].clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM);

    let Some(primary) = displays.first().copied() else {
        let (x, y, w, h, max) = if valid_inputs {
            (
                bounds.x,
                bounds.y,
                bounds.width.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM),
                bounds.height.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM),
                bounds.maximized,
            )
        } else {
            (0.0, 0.0, default_w, default_h, false)
        };
        let b = gpui_kit::Bounds {
            origin: gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y)),
            size: gpui_kit::size(gpui_kit::px(w), gpui_kit::px(h)),
        };
        let wb = if max {
            gpui_kit::WindowBounds::Maximized(b)
        } else {
            gpui_kit::WindowBounds::Windowed(b)
        };
        return (wb, None);
    };

    if !valid_inputs {
        let vis = primary.visible;
        let w = default_w.min(vis.width.max(1.0));
        let h = default_h.min(vis.height.max(1.0));
        let gx = vis.x + ((vis.width - w) * 0.5).max(0.0);
        let gy = vis.y + ((vis.height - h) * 0.5).max(0.0);
        let b = gpui_kit::Bounds {
            origin: gpui_kit::point(gpui_kit::px(gx - primary.frame.x), gpui_kit::px(gy - primary.frame.y)),
            size: gpui_kit::size(gpui_kit::px(w), gpui_kit::px(h)),
        };
        return (gpui_kit::WindowBounds::Windowed(b), primary.display_id);
    }

    let raw_w = bounds.width.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM);
    let raw_h = bounds.height.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM);

    // Prefer the connected display with the largest visible overlap; otherwise pick the nearest display.
    let mut target = primary;
    let mut best_overlap = 0.0f32;
    for &display in displays {
        let overlap = rect_intersection_area(bounds.x, bounds.y, raw_w, raw_h, display.visible);
        if overlap > best_overlap {
            best_overlap = overlap;
            target = display;
        }
    }
    if best_overlap <= 0.0 {
        let cx = bounds.x + raw_w * 0.5;
        let cy = bounds.y + raw_h * 0.5;
        let mut best_dist = f32::INFINITY;
        for &display in displays {
            let d = rect_center_dist_sq(cx, cy, display.visible);
            if d < best_dist {
                best_dist = d;
                target = display;
            }
        }
    }

    let vis = target.visible;
    let max_w = vis.width.max(1.0);
    let max_h = vis.height.max(1.0);
    let w = raw_w.min(max_w);
    let h = raw_h.min(max_h);
    let max_x = (vis.x + vis.width - w).max(vis.x);
    let max_y = (vis.y + vis.height - h).max(vis.y);
    let gx = bounds.x.clamp(vis.x, max_x);
    let gy = bounds.y.clamp(vis.y, max_y);

    // GPUI calls `zoom()` right after opening a `WindowBounds::Maximized` window. Opening it
    // already at the full work area leaves AppKit no smaller user frame to un-zoom to, so start
    // from the centered default size and let `zoom()` maximize it (and remember it for un-zoom).
    let fills_visible = (w - vis.width).abs() < 0.5 && (h - vis.height).abs() < 0.5;
    let (local_x, local_y, local_w, local_h) = if bounds.maximized && fills_visible {
        let cw = default_w.min(max_w);
        let ch = default_h.min(max_h);
        let cgx = vis.x + ((vis.width - cw) * 0.5).max(0.0);
        let cgy = vis.y + ((vis.height - ch) * 0.5).max(0.0);
        (
            (cgx - target.frame.x).round(),
            (cgy - target.frame.y).round(),
            cw.round(),
            ch.round(),
        )
    } else {
        ((gx - target.frame.x).round(), (gy - target.frame.y).round(), w.round(), h.round())
    };

    let local_bounds = gpui_kit::Bounds {
        origin: gpui_kit::point(gpui_kit::px(local_x), gpui_kit::px(local_y)),
        size: gpui_kit::size(gpui_kit::px(local_w), gpui_kit::px(local_h)),
    };
    let wb = if bounds.maximized {
        gpui_kit::WindowBounds::Maximized(local_bounds)
    } else {
        gpui_kit::WindowBounds::Windowed(local_bounds)
    };
    (wb, target.display_id)
}

/// Clamp `bounds` against currently connected macOS displays via `cx`.
pub fn clamp_window_bounds(
    bounds: RestoredWindowBounds,
    default_size: [f32; 2],
    cx: &gpui_kit::App,
) -> (gpui_kit::WindowBounds, Option<gpui_kit::DisplayId>) {
    let areas = connected_display_work_areas(cx);
    clamp_bounds_to_displays(bounds, &areas, default_size)
}

/// Load persisted window bounds clamped to connected displays, or center at `default_size`.
pub fn load_window_bounds(
    root: &Path,
    default_size: [f32; 2],
    cx: &gpui_kit::App,
) -> (gpui_kit::WindowBounds, Option<gpui_kit::DisplayId>) {
    let fallback = || {
        (
            gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
                None,
                gpui_kit::size(gpui_kit::px(default_size[0]), gpui_kit::px(default_size[1])),
                cx,
            )),
            None,
        )
    };
    let path = root.join(STATE_FILE);
    let Ok(raw) = fs::read_to_string(&path) else {
        return fallback();
    };
    let Ok(saved) = serde_json::from_str::<RestoredWindowBounds>(&raw) else {
        eprintln!("miref: ignoring unreadable window state at {}", path.display());
        return fallback();
    };
    if !saved.x.is_finite()
        || !saved.y.is_finite()
        || !saved.width.is_finite()
        || !saved.height.is_finite()
    {
        return fallback();
    }
    clamp_window_bounds(saved, default_size, cx)
}

/// Persist the window's restored size, position, and maximized flag to `<root>/window.json`.
pub fn save_window_bounds(root: &Path, window: &Window) {
    let Some(state) = query_window_bounds(window) else {
        return;
    };
    if LAST_SAVED_BOUNDS.with(|slot| slot.get() == Some(state)) {
        return;
    }
    let path = root.join(STATE_FILE);
    if fs::create_dir_all(root).is_err() {
        return;
    }
    let Ok(json) = serde_json::to_string_pretty(&state) else {
        return;
    };
    let tmp = root.join(format!(".{STATE_FILE}.{}.tmp", std::process::id()));
    if fs::write(&tmp, &json).is_err() {
        return;
    }
    if fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
        if fs::write(&path, &json).is_err() {
            return;
        }
    }
    LAST_SAVED_BOUNDS.with(|slot| slot.set(Some(state)));
}

/// No-op on macOS: `CanvasView` uses AppKit's autoresizing mask to track the parent view bounds.
pub fn sync_canvas_bounds(_window: &Window) {}

/// Whether the window is miniaturized (`NSWindow.isMiniaturized`).
pub fn window_minimized(window: &Window) -> bool {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return false };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return false };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    content.window().is_some_and(|ns_window| ns_window.isMiniaturized())
}

/// Whether the window is zoomed (maximized) on macOS.
pub fn window_is_maximized(window: &Window) -> bool {
    // Never `isZoomed` alone: AppKit answers YES for every non-resizable window, so a window locked
    // while maximized stayed "maximized" and locked for good after it was made small again.
    ns_window_from_window(window).is_some_and(|w| zoom_fills_work_area(&w)) || window.is_maximized()
}

/// macOS/Linux minimize through the platform window (`SW_MINIMIZE` style repair is Windows-only).
pub fn minimize_window(window: &Window) {
    window.minimize_window();
}

/// The green Zoom button on a borderless-style window can leave `isZoomed` false; the window still fills
/// its screen's work area, which is what the square corners and the missing border follow.
fn zoom_fills_work_area(ns_window: &NSWindow) -> bool {
    let screen: Option<Retained<AnyObject>> = unsafe { msg_send![ns_window, screen] };
    let Some(screen) = screen else { return false };
    let frame: NSRect = unsafe { msg_send![ns_window, frame] };
    let visible: NSRect = unsafe { msg_send![&*screen, visibleFrame] };
    frame_fills(
        [frame.origin.x, frame.origin.y, frame.size.width, frame.size.height],
        [visible.origin.x, visible.origin.y, visible.size.width, visible.size.height],
    )
}

/// Whether `frame` covers `work` (both `[x, y, w, h]`) within 2 pt on every side.
fn frame_fills(frame: [f64; 4], work: [f64; 4]) -> bool {
    const TOL: f64 = 2.;
    work[2] > 0. && work[3] > 0.
        && frame[0] <= work[0] + TOL
        && frame[1] <= work[1] + TOL
        && frame[0] + frame[2] >= work[0] + work[2] - TOL
        && frame[1] + frame[3] >= work[1] + work[3] - TOL
}

/// Convert a live `NSView` (`content`) inside `ns_window` into global top-left logical coordinates
/// via `bounds` → `convertRect:toView:nil` → `convertRectToScreen:`.
///
/// Using the content view's own frame honours `NSWindowStyleMaskFullSizeContentView` (transparent
/// titlebar windows), whereas `-[NSWindow contentRectForFrameRect:]` ignores that style mask and
/// shifts the origin down by the ~28 pt titlebar height.
unsafe fn ns_view_screen_origin(
    content: &AnyObject,
    ns_window: &AnyObject,
    primary_h: f64,
) -> Option<[f64; 2]> {
    let bounds: NSRect = unsafe { msg_send![content, bounds] };
    let win_rect: NSRect =
        unsafe { msg_send![content, convertRect: bounds, toView: std::ptr::null::<AnyObject>()] };
    let screen_rect: NSRect = unsafe { msg_send![ns_window, convertRectToScreen: win_rect] };
    let tl = appkit_frame_to_global_top_left(screen_rect, primary_h);
    if tl.x.is_finite() && tl.y.is_finite() {
        Some([f64::from(tl.x), f64::from(tl.y)])
    } else {
        None
    }
}

/// Query the live content-view top-left origin in global top-left logical screen coordinates.
/// Unlike [`query_window_bounds`], this reflects the live on-screen frame even while maximized or
/// in native macOS fullscreen.
pub fn content_screen_origin(window: &Window) -> Option<[f64; 2]> {
    let content = ns_view_from_window(window)?;
    let ns_window = content.window()?;
    let primary_h = primary_screen_height()?;
    // SAFETY: main thread, live AppKit `NSView` and `NSWindow`.
    unsafe { ns_view_screen_origin(&content, &ns_window, primary_h) }
}

fn is_square_window(window: &Window) -> bool {
    ns_window_key(window)
        .is_some_and(|key| SQUARE_WINDOWS.with(|set| set.borrow().contains(&key)))
}

/// Compute the target `NSWindow.styleMask` for `windowStyle` (`square` vs `rounded`), lock state,
/// and fullscreen state. Fullscreen windows keep their current mask untouched.
pub(crate) fn macos_target_style_mask(
    current_mask: usize,
    saved_titled_base: Option<usize>,
    square: bool,
    locked: bool,
    is_fullscreen: bool,
) -> usize {
    if is_fullscreen {
        return current_mask;
    }
    if square {
        if locked {
            NS_WINDOW_STYLE_MASK_BORDERLESS
        } else {
            NS_WINDOW_STYLE_MASK_RESIZABLE
        }
    } else {
        let base = saved_titled_base.unwrap_or(DEFAULT_TITLED_STYLE_MASK)
            & !NS_WINDOW_STYLE_MASK_RESIZABLE
            & !NS_WINDOW_STYLE_MASK_FULL_SCREEN;
        if locked {
            base
        } else {
            base | NS_WINDOW_STYLE_MASK_RESIZABLE
        }
    }
}

/// Whether an `NSWindow` should show its system drop shadow (never in overlay or square mode).
pub(crate) const fn macos_has_shadow(transparent: bool, square: bool) -> bool {
    !transparent && !square
}

/// Switch between titled rounded chrome (`rounded == true`) and PureRef-style borderless square
/// chrome without shadow (`rounded == false`) at runtime on macOS.
///
/// Removing `NSWindowStyleMaskTitled` eliminates the macOS 26 system corner mask and glass outline;
/// `GPUIWindow` overrides `canBecomeKeyWindow` / `canBecomeMainWindow` so key focus stays intact.
pub fn set_rounded_corners(window: &Window, rounded: bool) {
    let Some(view) = ns_view_from_window(window) else { return };
    let Some(ns_window) = view.window() else { return };
    let key = Retained::as_ptr(&ns_window) as usize;
    let square = !rounded;
    SQUARE_WINDOWS.with(|set| {
        let mut set = set.borrow_mut();
        if square {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    });
    let hint = window.is_fullscreen() || window.is_simple_fullscreen();
    reconcile_window_style(&ns_window, &view, hint);
}

/// Whether a reconcile pass must re-assert the titled chrome: a transparent titlebar with a hidden
/// title for a rounded (non-square) window outside fullscreen and miniaturize. A temporary Titled
/// mask (zoom, fullscreen, minimize) resets both, and AppKit does not restore them on exit.
pub(crate) const fn macos_syncs_titled_chrome(
    square: bool,
    is_fullscreen: bool,
    miniaturized: bool,
) -> bool {
    !square && !is_fullscreen && !miniaturized
}

/// Re-apply the style mask, shadow and resize monitor that the registries (`SQUARE_WINDOWS`,
/// `LOCKED_WINDOWS`, `TRANSPARENT_WINDOWS`) call for. Idempotent. Fullscreen and miniaturized
/// windows keep their (temporary) mask; `gpui_macos_set_style_reconcile_hook` re-runs this once the
/// transition ends, so a style switch made mid-transition is never lost to a stale saved mask.
///
/// `view` is the GPUI view (the `NSView` subclass that implements `keyDown:` and
/// `NSTextInputClient`), never the plain `contentView` container: `setStyleMask:` resigns the first
/// responder and only the GPUI view can take it back.
fn reconcile_window_style(ns_window: &NSWindow, view: &NSView, fullscreen_hint: bool) {
    let key = ns_window as *const NSWindow as usize;
    let square = SQUARE_WINDOWS.with(|set| set.borrow().contains(&key));
    let current_mask: usize = unsafe { msg_send![ns_window, styleMask] };
    let is_fullscreen = fullscreen_hint || (current_mask & NS_WINDOW_STYLE_MASK_FULL_SCREEN) != 0;
    let miniaturized: Bool = unsafe { msg_send![ns_window, isMiniaturized] };
    let miniaturized = miniaturized.as_bool();
    let locked = LOCKED_WINDOWS.with(|set| set.borrow().contains(&key));
    if !is_fullscreen && !miniaturized {
        if square && (current_mask & NS_WINDOW_STYLE_MASK_TITLED) != 0 {
            let base = current_mask & !NS_WINDOW_STYLE_MASK_RESIZABLE & !NS_WINDOW_STYLE_MASK_FULL_SCREEN;
            SAVED_STYLE_MASK.with(|map| {
                map.borrow_mut().entry(key).or_insert(base);
            });
        }
        let saved_base = if square {
            None
        } else {
            SAVED_STYLE_MASK.with(|map| map.borrow_mut().remove(&key))
        };
        let next_mask = macos_target_style_mask(current_mask, saved_base, square, locked, false);
        if next_mask != current_mask {
            // SAFETY: main thread, live `NSWindow` and `NSView`. `setStyleMask:` resigns key-window
            // status and the first responder, so it goes through the shared helper that restores
            // the key window and the GPUI view.
            unsafe {
                let prev_frame = ns_window.frame();
                gpui_macos_set_style_mask_keeping_focus(
                    ns_window as *const NSWindow as *mut AnyObject,
                    view as *const NSView as *mut AnyObject,
                    next_mask,
                );
                let new_frame = ns_window.frame();
                if (new_frame.origin.x - prev_frame.origin.x).abs() > 0.5
                    || (new_frame.origin.y - prev_frame.origin.y).abs() > 0.5
                    || (new_frame.size.width - prev_frame.size.width).abs() > 0.5
                    || (new_frame.size.height - prev_frame.size.height).abs() > 0.5
                {
                    ns_window.setFrame_display_animate(prev_frame, true, false);
                }
            }
        }
        // SAFETY: main thread, live `NSWindow`. Lock state applies to both chromes.
        unsafe {
            let _: () = msg_send![ns_window, setMovable: Bool::new(!locked)];
        }
        // Adding or removing `NSWindowStyleMaskTitled` resets the titlebar transparency/visibility,
        // and a fullscreen-entry temporary Titled mask can leave the final mask unchanged, so the
        // rounded chrome is re-asserted on every reconcile instead of only when the mask changed.
        if macos_syncs_titled_chrome(square, is_fullscreen, miniaturized) {
            // SAFETY: main thread, live `NSWindow`.
            unsafe {
                let _: () = msg_send![ns_window, setTitlebarAppearsTransparent: Bool::YES];
                let _: () = msg_send![ns_window, setTitleVisibility: 1isize];
            }
        }
    }
    let transparent = TRANSPARENT_WINDOWS.with(|set| set.borrow().contains(&key));
    ns_window.setHasShadow(macos_has_shadow(transparent, square));
    sync_edge_resize_monitor();
    // Leave content_layer and CAMetalLayer unmasked so fullscreen and square mode have zero corner clip.
    unsafe {
        let content_layer: *mut AnyObject = msg_send![view, layer];
        if !content_layer.is_null() {
            let _: () = msg_send![content_layer, setCornerRadius: 0.0f64];
            let _: () = msg_send![content_layer, setMasksToBounds: Bool::NO];
        }
        LAYERS.with(|l| {
            if let Some(entry) = l.borrow().get(&key) {
                let _: () = msg_send![&*entry.layer, setCornerRadius: 0.0f64];
                let _: () = msg_send![&*entry.layer, setMasksToBounds: Bool::NO];
            }
        });
        let _: () = msg_send![ns_window, invalidateShadow];
    }
}

/// Called by `gpui-fast-macos` after fullscreen exit / failed fullscreen entry / deminiaturize
/// instead of restoring a stale pre-transition mask: re-derive the chrome from the current
/// window-style state and hand keyboard focus back to `native_view`.
extern "C" fn on_gpui_window_style_reconcile(
    window: *mut AnyObject,
    native_view: *mut AnyObject,
) {
    if window.is_null() {
        return;
    }
    // SAFETY: AppKit main thread; `window` is a live GPUI `NSWindow` and `native_view` its live GPUI
    // view for the callback's duration.
    unsafe {
        let ns_window: &NSWindow = &*(window as *const NSWindow);
        let view: Option<Retained<NSView>> = if native_view.is_null() {
            // Only a host passing no view can reach this; the container cannot hold focus, but the
            // chrome still has to be reconciled.
            msg_send![ns_window, contentView]
        } else {
            Retained::retain(native_view.cast::<NSView>())
        };
        let Some(view) = view else { return };
        // A deminiaturized / fullscreen-exiting window can reach this callback before AppKit has
        // re-keyed it (`isKeyWindow` is still false), so make the window key explicitly instead of
        // trusting the pre-transition state.
        let _: () = msg_send![ns_window, makeKeyAndOrderFront: std::ptr::null_mut::<AnyObject>()];
        reconcile_window_style(ns_window, &view, false);
        // The reconcile may have changed the mask again (`Rounded -> Square` on exit): restore the
        // first responder afterwards. It must be the GPUI view — `contentView` returns NO from
        // `acceptsFirstResponder`, which is what broke keyboard/IME here.
        let _: Bool = msg_send![ns_window, makeFirstResponder: Retained::as_ptr(&view)];
    }
}

/// Configure whether maximizing `window` opens in its own macOS Space (`#130`).
pub fn set_maximize_over_taskbar(window: &Window, own_space: bool) {
    let Some(ns_window) = ns_window_from_window(window) else { return };
    let key = Retained::as_ptr(&ns_window) as usize;
    MAXIMIZE_OWN_SPACE.with(|set| {
        let mut set = set.borrow_mut();
        if own_space {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    });
    if own_space {
        const FULL_SCREEN_PRIMARY: usize = 1 << 7;
        const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
        const FULL_SCREEN_NONE: usize = 1 << 9;
        // SAFETY: main thread, live NSWindow.
        unsafe {
            let cur: usize = msg_send![&*ns_window, collectionBehavior];
            let next = (cur & !(FULL_SCREEN_AUXILIARY | FULL_SCREEN_NONE)) | FULL_SCREEN_PRIMARY;
            if next != cur {
                let _: () = msg_send![&*ns_window, setCollectionBehavior: next];
            }
        }
    }
}

/// Keep a window's size when it is dragged to another display.
///
/// AppKit remembers one frame per display and puts the remembered size back when a window arrives
/// there, unless the user resized the window since. It only learns of a resize from its own edge
/// tracking; square windows are resized with `setFrame:` (`handle_edge_resize_event`), so they got
/// an old size back on every drop. Process-only default; call before the first window opens.
fn keep_size_across_displays() {
    let key = NSString::from_str("NSScreenLayoutAdjustOnWindowMove");
    // SAFETY: main thread at startup; plain Foundation calls with live objects.
    unsafe {
        let off: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: Bool::NO];
        let dict: *mut AnyObject = msg_send![class!(NSDictionary), dictionaryWithObject: off, forKey: &*key];
        let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
        let _: () = msg_send![defaults, registerDefaults: dict];
    }
}

/// Store the logical resize border width (`#133`) for borderless square edge dragging.
pub fn set_resize_border_width(window: &Window, width_px: u32) {
    let Some(key) = ns_window_key(window) else { return };
    RESIZE_BORDER_PX.with(|map| {
        map.borrow_mut().insert(key, width_px);
    });
}

#[derive(Clone)]
struct ActiveEdgeResize {
    window_key: usize,
    window: Weak<NSWindow>,
    edge: super::ResizeEdge,
    start_mouse: NSPoint,
    start_frame: [f64; 4],
    min_size: [f64; 2],
}

#[derive(Default)]
struct EdgeResizeManager {
    monitor: Option<Retained<AnyObject>>,
    active: Option<ActiveEdgeResize>,
    cursor_window_key: Option<usize>,
}

/// Height of the top resize band, and how far a corner reaches along its two edges (points).
const TOP_RESIZE_BAND: i32 = 8;
const CORNER_RESIZE_REACH: i32 = 24;

/// Hit-test a local top-left logical point inside a square borderless window of `size = [w, h]`.
/// Caps the top edge band at `TOP_RESIZE_BAND` so the tab strip and traffic lights (`LIGHTS_Y = 13.5`)
/// remain directly clickable. A corner reaches `CORNER_RESIZE_REACH` along both of its edges, inside
/// their bands, so a diagonal resize does not need a pixel-exact aim.
pub(crate) fn hit_test_square_resize_edge(
    size: [i32; 2],
    pt: [i32; 2],
    border_px: i32,
) -> Option<super::ResizeEdge> {
    let [w, h] = size;
    let [x, y] = pt;
    if border_px <= 0 || w <= 0 || h <= 0 || x < 0 || x >= w || y < 0 || y >= h {
        return None;
    }
    let b = border_px.min(w / 2).min(h / 2).max(1);
    let top_b = b.min(TOP_RESIZE_BAND);
    // Keep the hover-revealed traffic lights (left edge `LIGHTS_X`) clickable at any border width.
    let side_b = b.min(crate::shell::tab_strip::LIGHTS_X as i32);
    let on_left = x < side_b;
    let on_right = x >= w - b;
    let on_top = y < top_b;
    let on_bottom = y >= h - b;
    let reach = CORNER_RESIZE_REACH.max(b).min(w / 2).min(h / 2);
    let (near_left, near_right) = (x < reach, x >= w - reach);
    let (near_top, near_bottom) = (y < reach, y >= h - reach);
    let (on_left, on_right, on_top, on_bottom) = (
        on_left || (near_left && (on_top || on_bottom)),
        on_right || (near_right && (on_top || on_bottom)),
        on_top || (near_top && (on_left || on_right)),
        on_bottom || (near_bottom && (on_left || on_right)),
    );
    match (on_left, on_right, on_top, on_bottom) {
        (true, _, true, _) => Some(super::ResizeEdge::TopLeft),
        (_, true, true, _) => Some(super::ResizeEdge::TopRight),
        (true, _, _, true) => Some(super::ResizeEdge::BottomLeft),
        (_, true, _, true) => Some(super::ResizeEdge::BottomRight),
        (true, _, _, _) => Some(super::ResizeEdge::Left),
        (_, true, _, _) => Some(super::ResizeEdge::Right),
        (_, _, true, _) => Some(super::ResizeEdge::Top),
        (_, _, _, true) => Some(super::ResizeEdge::Bottom),
        _ => None,
    }
}

/// Compute the updated AppKit `[x, y, w, h]` window frame (bottom-left origin) when dragging
/// `edge` by `(dx, dy)` in AppKit screen points from `start`, clamped to `min_size`.
pub(crate) fn resize_appkit_frame_for_edge(
    start: [f64; 4],
    edge: super::ResizeEdge,
    dx: f64,
    dy: f64,
    min_size: [f64; 2],
) -> [f64; 4] {
    let [mut x, mut y, mut w, mut h] = start;
    let min_w = min_size[0].max(1.0);
    let min_h = min_size[1].max(1.0);
    let right = x + w;
    let top = y + h;
    use super::ResizeEdge as E;
    if matches!(edge, E::Left | E::TopLeft | E::BottomLeft) {
        let next_w = (w - dx).max(min_w);
        x = right - next_w;
        w = next_w;
    }
    if matches!(edge, E::Right | E::TopRight | E::BottomRight) {
        w = (w + dx).max(min_w);
    }
    if matches!(edge, E::Top | E::TopLeft | E::TopRight) {
        h = (h + dy).max(min_h);
    }
    if matches!(edge, E::Bottom | E::BottomLeft | E::BottomRight) {
        let next_h = (h - dy).max(min_h);
        y = top - next_h;
        h = next_h;
    }
    [x, y, w, h]
}

unsafe fn resize_cursor_for_edge(edge: super::ResizeEdge) -> *mut AnyObject {
    use super::ResizeEdge as E;
    unsafe {
        match edge {
            E::Left | E::Right => msg_send![class!(NSCursor), resizeLeftRightCursor],
            E::Top | E::Bottom => msg_send![class!(NSCursor), resizeUpDownCursor],
            E::TopLeft | E::BottomRight => {
                msg_send![class!(NSCursor), _windowResizeNorthWestSouthEastCursor]
            }
            E::TopRight | E::BottomLeft => {
                msg_send![class!(NSCursor), _windowResizeNorthEastSouthWestCursor]
            }
        }
    }
}

fn clear_owned_edge_cursor(expected_key: Option<usize>) {
    let prev = EDGE_RESIZE.with(|cell| {
        let mut mgr = cell.borrow_mut();
        // The cursor moved on (another window, or off an edge): release whichever window owns it.
        let _ = expected_key;
        mgr.cursor_window_key.take()
    });
    if let Some(key) = prev {
        unsafe {
            gpui_macos_set_custom_cursor_for_window(key as *mut AnyObject, std::ptr::null_mut());
            let arrow: *mut AnyObject = msg_send![class!(NSCursor), arrowCursor];
            if !arrow.is_null() {
                let _: () = msg_send![arrow, set];
            }
        }
    }
}

fn sync_edge_resize_monitor() {
    let any_square = SQUARE_WINDOWS.with(|s| !s.borrow().is_empty());
    if any_square {
        let need_install = EDGE_RESIZE.with(|cell| cell.borrow().monitor.is_none());
        if need_install {
            let block = RcBlock::new(|event_ptr: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
                let event = unsafe { event_ptr.as_ref() };
                if handle_edge_resize_event(event) {
                    std::ptr::null_mut()
                } else {
                    event_ptr.as_ptr()
                }
            });
            let mask = NSEventMask::MouseMoved
                | NSEventMask::LeftMouseDown
                | NSEventMask::LeftMouseDragged
                | NSEventMask::LeftMouseUp
                | NSEventMask::MouseExited;
            let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
            EDGE_RESIZE.with(|cell| {
                let mut mgr = cell.borrow_mut();
                if mgr.monitor.is_none() {
                    mgr.monitor = monitor;
                } else if let Some(m) = monitor {
                    unsafe { NSEvent::removeMonitor(&m) };
                }
            });
        }
    } else {
        let removed = EDGE_RESIZE.with(|cell| {
            let mut mgr = cell.borrow_mut();
            mgr.active = None;
            mgr.monitor.take()
        });
        clear_owned_edge_cursor(None);
        if let Some(m) = removed {
            unsafe { NSEvent::removeMonitor(&m) };
        }
    }
}

fn handle_edge_resize_event(event: &NSEvent) -> bool {
    let kind = event.r#type();
    if kind == NSEventType::LeftMouseDragged {
        let active = EDGE_RESIZE.with(|cell| cell.borrow().active.clone());
        if let Some(drag) = active {
            if let Some(win) = drag.window.load() {
                let cur = NSEvent::mouseLocation();
                let next = resize_appkit_frame_for_edge(
                    drag.start_frame,
                    drag.edge,
                    cur.x - drag.start_mouse.x,
                    cur.y - drag.start_mouse.y,
                    drag.min_size,
                );
                let rect = NSRect::new(
                    NSPoint::new(next[0], next[1]),
                    NSSize::new(next[2], next[3]),
                );
                win.setFrame_display_animate(rect, true, false);
            }
            return true;
        }
        return false;
    }
    if kind == NSEventType::LeftMouseUp {
        let had = EDGE_RESIZE.with(|cell| cell.borrow_mut().active.take().is_some());
        if had {
            clear_owned_edge_cursor(None);
            return true;
        }
        return false;
    }
    if kind == NSEventType::MouseExited {
        // Leaving the window without a final mouse-moved would leave the resize cursor stuck.
        clear_owned_edge_cursor(None);
        return false;
    }
    if kind != NSEventType::MouseMoved && kind != NSEventType::LeftMouseDown {
        return false;
    }
    let Some(ns_window) = (unsafe {
        let w: Option<Retained<NSWindow>> = msg_send![event, window];
        w
    }) else {
        clear_owned_edge_cursor(None);
        return false;
    };
    let key = Retained::as_ptr(&ns_window) as usize;
    let is_square = SQUARE_WINDOWS.with(|s| s.borrow().contains(&key));
    if !is_square {
        clear_owned_edge_cursor(Some(key));
        return false;
    }
    let locked = LOCKED_WINDOWS.with(|s| s.borrow().contains(&key));
    let click_through = CLICK_THROUGH.with(|c| {
        c.borrow().windows.get(&key).is_some_and(|s| s.active)
    });
    let style_mask: usize = unsafe { msg_send![&*ns_window, styleMask] };
    let fullscreen = (style_mask & NS_WINDOW_STYLE_MASK_FULL_SCREEN) != 0;
    // A zoomed window may be edge-resized unless it is locked (`lockWindowMaximized` off).
    if locked || click_through || fullscreen {
        clear_owned_edge_cursor(Some(key));
        return false;
    }
    let frame = ns_window.frame();
    let screen_pt = NSEvent::mouseLocation();
    let lx = (screen_pt.x - frame.origin.x).round() as i32;
    let ly = ((frame.origin.y + frame.size.height) - screen_pt.y).round() as i32;
    let border_px = RESIZE_BORDER_PX.with(|map| {
        map.borrow().get(&key).copied().unwrap_or(super::DEFAULT_RESIZE_BORDER_WIDTH)
    }) as i32;
    let Some(edge) = hit_test_square_resize_edge(
        [frame.size.width.round() as i32, frame.size.height.round() as i32],
        [lx, ly],
        border_px,
    ) else {
        clear_owned_edge_cursor(Some(key));
        return false;
    };
    unsafe {
        let cursor = resize_cursor_for_edge(edge);
        if !cursor.is_null() {
            gpui_macos_set_custom_cursor_for_window(key as *mut AnyObject, cursor);
            let _: () = msg_send![cursor, set];
            EDGE_RESIZE.with(|cell| {
                cell.borrow_mut().cursor_window_key = Some(key);
            });
        }
    }
    if kind == NSEventType::LeftMouseDown {
        let min_sz: NSSize = unsafe { msg_send![&*ns_window, contentMinSize] };
        let min_w = min_sz.width.max(f64::from(theme::WINDOW_MIN_W));
        let min_h = min_sz.height.max(f64::from(theme::WINDOW_MIN_H));
        EDGE_RESIZE.with(|cell| {
            cell.borrow_mut().active = Some(ActiveEdgeResize {
                window_key: key,
                window: Weak::from_retained(&ns_window),
                edge,
                start_mouse: screen_pt,
                start_frame: [frame.origin.x, frame.origin.y, frame.size.width, frame.size.height],
                min_size: [min_w, min_h],
            });
        });
        return true;
    }
    false
}

/// Activate MiRef and bring `window` to key focus (`focusOnDrop`, `#128`).
pub fn focus_window(window: &Window) {
    let Some(ns_window) = ns_window_from_window(window) else { return };
    ns_window.makeKeyAndOrderFront(None);
    // SAFETY: main thread, shared NSApplication.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if !app.is_null() {
            let _: () = msg_send![app, activateIgnoringOtherApps: Bool::YES];
        }
    }
}

pub fn take_platform_notice() -> Option<String> {
    None
}

pub fn sync_pur_assoc(_file_assoc: bool, _thumbnails: bool) -> Result<(), String> {
    Ok(())
}

/// Lock or unlock native macOS window movement and edge resizing.
pub fn set_window_locked(window: &Window, locked: bool) {
    let Some(ns_window) = ns_window_from_window(window) else { return };
    let key = Retained::as_ptr(&ns_window) as usize;
    LOCKED_WINDOWS.with(|set| {
        let mut set = set.borrow_mut();
        if locked {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    });
    unsafe {
        let _: () = msg_send![&*ns_window, setMovable: Bool::new(!locked)];
        let mask: usize = msg_send![&*ns_window, styleMask];
        let miniaturized: Bool = msg_send![&*ns_window, isMiniaturized];
        if (mask & NS_WINDOW_STYLE_MASK_FULL_SCREEN) != 0 || miniaturized.as_bool() {
            // The transition-end reconcile re-applies the lock from `LOCKED_WINDOWS`.
            return;
        }
        let next = if locked {
            mask & !NS_WINDOW_STYLE_MASK_RESIZABLE
        } else {
            mask | NS_WINDOW_STYLE_MASK_RESIZABLE
        };
        if next != mask {
            // `setStyleMask:` resigns key status and the first responder; the shared helper keeps
            // the window key and the GPUI view receiving keyboard/IME input.
            let view = ns_view_from_window(window)
                .map(|v| Retained::as_ptr(&v) as *mut AnyObject)
                .unwrap_or(std::ptr::null_mut());
            gpui_macos_set_style_mask_keeping_focus(
                Retained::as_ptr(&ns_window) as *mut AnyObject,
                view,
                next,
            );
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum SquareZoom {
    Zoom,
    Restore(NSRect),
}

/// Next step of the green-dot zoom toggle for a square window: restore the saved frame when the
/// window fills its screen's visible frame, otherwise zoom (and remember the frame).
pub(crate) fn square_zoom_step(frame: NSRect, visible: Option<NSRect>, saved: Option<NSRect>) -> SquareZoom {
    let fills = visible.is_some_and(|v| {
        (frame.origin.x - v.origin.x).abs() <= 2.0
            && (frame.origin.y - v.origin.y).abs() <= 2.0
            && (frame.size.width - v.size.width).abs() <= 2.0
            && (frame.size.height - v.size.height).abs() <= 2.0
    });
    match saved {
        Some(prev) if fills => SquareZoom::Restore(prev),
        _ => SquareZoom::Zoom,
    }
}

/// Toggle macOS window maximize (`zoom:` in current Space, or native fullscreen Space when
/// `maximizeOverTaskbar` / own Space is enabled, `#130`), temporarily re-enabling resizable style if locked.
pub fn toggle_maximize_window(window: &Window, cx: &mut gpui_kit::App) {
    if window.is_fullscreen() {
        window.toggle_fullscreen();
        return;
    }
    let Some(ns_window) = ns_window_from_window(window) else {
        window.zoom_window();
        return;
    };
    let key = Retained::as_ptr(&ns_window) as usize;
    let own_space = MAXIMIZE_OWN_SPACE.with(|set| set.borrow().contains(&key));
    if own_space {
        window.toggle_fullscreen();
        return;
    }
    if SQUARE_WINDOWS.with(|set| set.borrow().contains(&key)) {
        let frame = ns_window.frame();
        let visible = ns_window.screen().map(|s| s.visibleFrame());
        let saved = PRE_ZOOM_FRAME.with(|m| m.borrow().get(&key).copied());
        match square_zoom_step(frame, visible, saved) {
            SquareZoom::Restore(prev) => {
                PRE_ZOOM_FRAME.with(|m| m.borrow_mut().remove(&key));
                ns_window.setFrame_display_animate(prev, true, true);
                return;
            }
            SquareZoom::Zoom => {
                PRE_ZOOM_FRAME.with(|m| m.borrow_mut().insert(key, frame));
            }
        }
    }
    let locked = LOCKED_WINDOWS.with(|set| set.borrow().contains(&key));
    if !locked {
        window.zoom_window();
        return;
    }
    let weak = Weak::from_retained(&ns_window);
    // The GPUI view is retained by the window's content view, so it outlives this deferred block as
    // long as `weak` still loads.
    let view = ns_view_from_window(window)
        .map(|v| Retained::as_ptr(&v) as *mut AnyObject)
        .unwrap_or(std::ptr::null_mut());
    cx.defer(move |_| {
        let Some(win) = weak.load() else { return };
        unsafe {
            let mask: usize = msg_send![&*win, styleMask];
            // `zoom:` is a no-op without Titled + Resizable; borderless square windows get both
            // temporarily and the original mask back right after. Each `setStyleMask:` keeps the
            // window key and the GPUI view as first responder.
            let temp = mask
                | NS_WINDOW_STYLE_MASK_RESIZABLE
                | NS_WINDOW_STYLE_MASK_TITLED
                | NS_WINDOW_STYLE_MASK_FULL_SIZE_CONTENT_VIEW;
            let win_ptr = Retained::as_ptr(&win) as *mut AnyObject;
            if temp != mask {
                gpui_macos_set_style_mask_keeping_focus(win_ptr, view, temp);
            }
            let _: () = msg_send![&*win, zoom: std::ptr::null_mut::<AnyObject>()];
            if temp != mask {
                gpui_macos_set_style_mask_keeping_focus(win_ptr, view, mask);
            }
        }
    });
}

/// Visible work area (`[x, y, w, h]` in global top-left logical points) of `window`'s display.
pub fn window_work_area(window: &Window, cx: &gpui_kit::App) -> Option<[f32; 4]> {
    if let Some(ns_window) = ns_window_from_window(window)
        && let Some(primary_h) = primary_screen_height()
    {
        let screen: Option<Retained<AnyObject>> = unsafe { msg_send![&*ns_window, screen] };
        if let Some(screen) = screen {
            let visible: NSRect = unsafe { msg_send![&*screen, visibleFrame] };
            let r = appkit_frame_to_global_top_left(visible, primary_h);
            if r.width > 0.0 && r.height > 0.0 {
                return Some([r.x, r.y, r.width, r.height]);
            }
        }
    }
    connected_display_work_areas(cx)
        .into_iter()
        .next()
        .map(|a| [a.visible.x, a.visible.y, a.visible.width, a.visible.height])
}

/// Whether any mouse button is down right now (a window drag or resize may be in progress).
pub(crate) fn mouse_button_held() -> bool {
    NSEvent::pressedMouseButtons() != 0
}

/// Move and resize `window` to global top-left logical rectangle `[x, y, w, h]`.
pub fn set_window_frame(window: &Window, rect: [f32; 4], cx: &mut gpui_kit::App) {
    if !rect.iter().all(|v| v.is_finite()) || rect[2] < 1.0 || rect[3] < 1.0 {
        return;
    }
    let Some(ns_window) = ns_window_from_window(window) else { return };
    let Some(primary_h) = primary_screen_height() else { return };
    let frame = NSRect {
        origin: NSPoint {
            x: f64::from(rect[0]),
            y: primary_h - f64::from(rect[1] + rect[3]),
        },
        size: NSSize {
            width: f64::from(rect[2]),
            height: f64::from(rect[3]),
        },
    };
    let weak = Weak::from_retained(&ns_window);
    cx.defer(move |_| {
        let Some(win) = weak.load() else { return };
        unsafe {
            let style_mask: usize = msg_send![&*win, styleMask];
            if (style_mask & NS_WINDOW_STYLE_MASK_FULL_SCREEN) != 0 {
                return;
            }
            win.setFrame_display_animate(frame, true, false);
        }
    });
}

/// Shows or hides the macOS window buttons: overlay, focus and slideshow show none (13, 12, 14 demos).
pub fn set_window_buttons(window: &Window, hidden: bool) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = content.window() else { return };
    if is_square_window(window) {
        return;
    }
    use objc2_app_kit::NSWindowButton as B;
    let buttons = [B::CloseButton, B::MiniaturizeButton, B::ZoomButton].map(|b| ns_window.standardWindowButton(b));
    // Never toggle `hidden`: AppKit re-lays the titlebar after an unhide (and after our frame change),
    // which showed the lights ~4pt up-left for a few frames before gpui moved them back. Keep them laid
    // out at the strip's spot and only fade + disable them. AppKit can still re-lay them on its own
    // (seen 17:19), so the shell calls this every render and we re-place them whenever they drifted.
    for b in buttons.iter().flatten() {
        if b.isHidden() {
            b.setHidden(false);
        }
        if b.isEnabled() == hidden {
            b.setEnabled(!hidden);
        }
        let alpha = if hidden { 0.0 } else { 1.0 };
        if b.alphaValue() != alpha {
            b.setAlphaValue(alpha);
        }
    }
    if let Some(close) = &buttons[0] {
        let o = close.frame().origin;
        let (x, y) = (f64::from(crate::shell::tab_strip::LIGHTS_X), f64::from(crate::shell::tab_strip::LIGHTS_Y));
        if (o.x - x).abs() > 0.25 || (o.y - y).abs() > 0.25 {
            settle_traffic_lights(&ns_window, &buttons);
        }
    }
}

/// Lets AppKit finish laying out the titlebar, then moves the buttons to the strip's spot.
fn settle_traffic_lights(ns_window: &NSWindow, buttons: &[Option<Retained<objc2_app_kit::NSButton>>; 3]) {
    // SAFETY: main thread, live AppKit views.
    if let Some(theme_frame) = ns_window.contentView().and_then(|v| unsafe { v.superview() }) {
        theme_frame.layoutSubtreeIfNeeded();
    }
    place_traffic_lights(ns_window, buttons);
}

/// Frames for the traffic lights at `(x, y)` from the window top: titlebar container `(origin_y,
/// height)` and the three button x origins (same math gpui applies on layout).
pub(crate) fn traffic_light_layout(window_h: f64, btn_w: f64, btn_h: f64, pad: f64, x: f64, y: f64) -> (f64, f64, [f64; 3]) {
    let container_h = btn_h + y * 2.;
    let step = btn_w + pad;
    (window_h - container_h, container_h, [x, x + step, x + step * 2.])
}

fn place_traffic_lights(ns_window: &NSWindow, buttons: &[Option<Retained<objc2_app_kit::NSButton>>; 3]) {
    let [Some(close), Some(mini), Some(zoom)] = buttons else { return };
    // SAFETY: main thread, live AppKit views.
    unsafe {
        let Some(container) = close.superview().and_then(|v| v.superview()) else { return };
        let (cf, mf) = (close.frame(), mini.frame());
        let pad = mf.origin.x - cf.origin.x - cf.size.width;
        let (x, y) = (f64::from(crate::shell::tab_strip::LIGHTS_X), f64::from(crate::shell::tab_strip::LIGHTS_Y));
        let (oy, h, xs) = traffic_light_layout(ns_window.frame().size.height, cf.size.width, cf.size.height, pad, x, y);
        let mut frame = container.frame();
        frame.size.height = h;
        frame.origin.y = oy;
        container.setFrame(frame);
        for (b, bx) in [close, mini, zoom].into_iter().zip(xs) {
            b.setFrameOrigin(NSPoint::new(bx, y));
        }
    }
}

/// Running apps for "Always on top of…" (regular apps minus MiRef; no Screen Recording permission needed).
pub fn list_app_windows() -> Vec<ref_core::modes::AppWindow> {
    levels::list_app_windows()
}

/// Applies the core's window flags: level, see-through background, click-through, shadow and opacity.
pub fn set_window_flags(
    window: &Window,
    level: ref_core::modes::WindowLevel,
    transparent: bool,
    click_through: bool,
    opacity: f64,
) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = content.window() else { return };
    let key = Retained::as_ptr(&ns_window) as usize;
    TRANSPARENT_WINDOWS.with(|set| {
        let mut set = set.borrow_mut();
        if transparent {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    });
    let square = SQUARE_WINDOWS.with(|set| set.borrow().contains(&key));
    levels::apply(&ns_window, key, level);
    ns_window.setOpaque(!transparent);
    let clear = objc2_app_kit::NSColor::clearColor();
    let normal = objc2_app_kit::NSColor::windowBackgroundColor();
    ns_window.setBackgroundColor(Some(if transparent { &clear } else { &normal }));
    ns_window.setHasShadow(macos_has_shadow(transparent, square));
    ns_window.setAlphaValue(if opacity.is_finite() { opacity.clamp(0.05, 1.) } else { 1. });
    LAYERS.with(|l| {
        if let Some(entry) = l.borrow().get(&key) {
            entry.layer.setOpaque(!transparent);
        }
    });
    update_click_through_monitoring(&ns_window, content, click_through);
}

#[derive(Default)]
struct MacClickThroughState {
    active: bool,
    rects: Vec<super::InteractiveRect>,
    window: Option<Weak<NSWindow>>,
    view: Option<Weak<NSView>>,
    last_ignores: Option<bool>,
}

#[derive(Default)]
struct ClickThroughManager {
    windows: HashMap<usize, MacClickThroughState>,
    legacy_hotkey_active: bool,
    global_monitor: Option<Retained<AnyObject>>,
    local_monitor: Option<Retained<AnyObject>>,
}

impl ClickThroughManager {
    fn prune_dead(&mut self) {
        self.windows.retain(|_, state| {
            state.window.as_ref().is_none_or(|w| w.load().is_some())
        });
    }

    fn any_window_click_through(&self) -> bool {
        self.windows.values().any(|s| s.active)
    }

    fn should_hotkey_be_registered(&self) -> bool {
        self.legacy_hotkey_active || self.any_window_click_through()
    }

    fn set_window_active(
        &mut self,
        key: usize,
        active: bool,
        window: Option<Weak<NSWindow>>,
        view: Option<Weak<NSView>>,
    ) {
        let state = self.windows.entry(key).or_default();
        state.active = active;
        if let Some(w) = window {
            state.window = Some(w);
        }
        if let Some(v) = view {
            state.view = Some(v);
        }
        if !active {
            state.rects.clear();
        }
    }

    fn set_window_rects(
        &mut self,
        key: usize,
        rects: Vec<super::InteractiveRect>,
        window: Option<Weak<NSWindow>>,
        view: Option<Weak<NSView>>,
    ) -> bool {
        let state = self.windows.entry(key).or_default();
        state.rects = rects;
        if let Some(w) = window {
            state.window = Some(w);
        }
        if let Some(v) = view {
            state.view = Some(v);
        }
        state.active
    }

    fn unregister_window(&mut self, key: usize) -> Option<Retained<NSWindow>> {
        let removed = self.windows.remove(&key)?;
        if removed.last_ignores == Some(true) {
            removed.window.and_then(|w| w.load())
        } else {
            None
        }
    }
}

thread_local! {
    static CLICK_THROUGH: std::cell::RefCell<ClickThroughManager> =
        std::cell::RefCell::new(ClickThroughManager::default());
}

fn remove_click_through_monitors(mgr: &mut ClickThroughManager) {
    if let Some(monitor) = mgr.global_monitor.take() {
        // SAFETY: `monitor` was returned by `NSEvent::addGlobalMonitorForEventsMatchingMask_handler` on main thread.
        unsafe { NSEvent::removeMonitor(&monitor) };
    }
    if let Some(monitor) = mgr.local_monitor.take() {
        // SAFETY: `monitor` was returned by `NSEvent::addLocalMonitorForEventsMatchingMask_handler` on main thread.
        unsafe { NSEvent::removeMonitor(&monitor) };
    }
}

fn sync_click_through_monitors(mgr: &mut ClickThroughManager) {
    if mgr.any_window_click_through() {
        if mgr.global_monitor.is_none() {
            let block = RcBlock::new(|_event: std::ptr::NonNull<NSEvent>| {
                sync_macos_click_through();
            });
            mgr.global_monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
                NSEventMask::MouseMoved,
                &block,
            );
        }
        if mgr.local_monitor.is_none() {
            let block = RcBlock::new(|event: std::ptr::NonNull<NSEvent>| -> *mut NSEvent {
                sync_macos_click_through();
                event.as_ptr()
            });
            // SAFETY: Local monitor returns the original event pointer unchanged.
            mgr.local_monitor = unsafe {
                NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                    NSEventMask::MouseMoved
                        | NSEventMask::LeftMouseDragged
                        | NSEventMask::LeftMouseUp,
                    &block,
                )
            };
        }
    } else {
        remove_click_through_monitors(mgr);
    }
}

fn sync_macos_click_through() {
    let screen_pt = NSEvent::mouseLocation();
    let pressed = NSEvent::pressedMouseButtons();
    let (decisions, hotkey_desired) = CLICK_THROUGH.with(|cell| {
        let mut mgr = cell.borrow_mut();
        mgr.prune_dead();
        let mut updates: Vec<(Retained<NSWindow>, bool)> = Vec::new();
        for state in mgr.windows.values_mut() {
            if !state.active {
                if state.last_ignores != Some(false)
                    && let Some(win) = state.window.as_ref().and_then(Weak::load)
                {
                    state.last_ignores = Some(false);
                    updates.push((win, false));
                }
                continue;
            }
            // Keep mouse events active while a button is held (e.g. dragging slider or overlay bar).
            if state.last_ignores == Some(false) && pressed != 0 {
                continue;
            }
            let Some(win) = state.window.as_ref().and_then(Weak::load) else {
                continue;
            };
            let Some(view) = state.view.as_ref().and_then(Weak::load) else {
                continue;
            };
            let win_pt = win.convertPointFromScreen(screen_pt);
            let view_pt = view.convertPoint_fromView(win_pt, None);
            let view_bounds = view.bounds();
            let lx = view_pt.x as f32;
            let ly = if view.isFlipped() {
                view_pt.y as f32
            } else {
                (view_bounds.size.height - view_pt.y) as f32
            };
            let ignores = super::should_pass_through(true, &state.rects, lx, ly);
            if state.last_ignores != Some(ignores) {
                state.last_ignores = Some(ignores);
                updates.push((win, ignores));
            }
        }
        sync_click_through_monitors(&mut mgr);
        (updates, mgr.should_hotkey_be_registered())
    });
    for (win, ignores) in decisions {
        win.setIgnoresMouseEvents(ignores);
    }
    sync_carbon_hotkey(hotkey_desired);
}

fn update_click_through_monitoring(ns_window: &Retained<NSWindow>, content: &NSView, active: bool) {
    let key = Retained::as_ptr(ns_window) as usize;
    // The AppKit window stays ordered in and can keep presenting when a click raises another app.
    unsafe { gpui_macos_set_render_while_occluded(key as *mut AnyObject, active) };
    let win_weak = Weak::from_retained(ns_window);
    // SAFETY: `content` is a live NSView on the main thread.
    let view_weak = unsafe { Retained::retain(content as *const NSView as *mut NSView) }
        .map(|r| Weak::from_retained(&r));
    let hotkey_desired = CLICK_THROUGH.with(|cell| {
        let mut mgr = cell.borrow_mut();
        mgr.prune_dead();
        mgr.set_window_active(key, active, Some(win_weak), view_weak);
        sync_click_through_monitors(&mut mgr);
        mgr.should_hotkey_be_registered()
    });
    sync_carbon_hotkey(hotkey_desired);
    sync_macos_click_through();
}

/// Update interactive overlay control rects (logical window coordinates) that stay clickable
/// while click-through is enabled.
pub fn set_overlay_interactive_rects(window: &Window, rects: Vec<super::InteractiveRect>) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = content.window() else { return };
    let key = Retained::as_ptr(&ns_window) as usize;
    let win_weak = Weak::from_retained(&ns_window);
    let view_weak = unsafe { Retained::retain(content as *const NSView as *mut NSView) }
        .map(|r| Weak::from_retained(&r));
    let active = CLICK_THROUGH.with(|cell| {
        let mut mgr = cell.borrow_mut();
        mgr.prune_dead();
        mgr.set_window_rects(key, rects, Some(win_weak), view_weak)
    });
    if active {
        sync_macos_click_through();
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

type EventTargetRef = *mut std::ffi::c_void;
type EventHandlerCallRef = *mut std::ffi::c_void;
type EventRef = *mut std::ffi::c_void;
type EventHandlerRef = *mut std::ffi::c_void;
type EventHotKeyRef = *mut std::ffi::c_void;
type EventHandlerUPP = unsafe extern "C" fn(EventHandlerCallRef, EventRef, *mut std::ffi::c_void) -> i32;

const K_EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
const K_VK_ANSI_O: u32 = 0x1F;
const CONTROL_KEY: u32 = 1 << 12;
const OPTION_KEY: u32 = 1 << 11;
const HOTKEY_SIGNATURE: u32 = u32::from_be_bytes(*b"MREF");
const HOTKEY_ID_CLICK_THROUGH: u32 = 1;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> EventTargetRef;
    fn InstallEventHandler(
        in_target: EventTargetRef,
        in_handler: EventHandlerUPP,
        in_num_types: u32,
        in_list: *const EventTypeSpec,
        in_user_data: *mut std::ffi::c_void,
        out_ref: *mut EventHandlerRef,
    ) -> i32;
    fn RegisterEventHotKey(
        in_hot_key_code: u32,
        in_hot_key_modifiers: u32,
        in_hot_key_id: EventHotKeyID,
        in_target: EventTargetRef,
        in_options: u32,
        out_ref: *mut EventHotKeyRef,
    ) -> i32;
    fn UnregisterEventHotKey(in_hot_key: EventHotKeyRef) -> i32;
}

static HOTKEY_TX: std::sync::Mutex<Option<async_channel::Sender<()>>> = std::sync::Mutex::new(None);

thread_local! {
    static HOTKEY_HANDLER: std::cell::Cell<EventHandlerRef> = const { std::cell::Cell::new(std::ptr::null_mut()) };
    static HOTKEY_REF: std::cell::Cell<EventHotKeyRef> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

unsafe extern "C" fn on_carbon_hotkey(
    _next_handler: EventHandlerCallRef,
    _event: EventRef,
    _user_data: *mut std::ffi::c_void,
) -> i32 {
    if let Ok(guard) = HOTKEY_TX.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.try_send(());
    }
    0
}

/// Bind the channel notified when the macOS global click-through escape hotkey (`⌃⌥O`) fires.
pub fn init_click_through_hotkey(tx: async_channel::Sender<()>) {
    if let Ok(mut guard) = HOTKEY_TX.lock() {
        *guard = Some(tx);
    }
    HOTKEY_HANDLER.with(|slot| {
        if !slot.get().is_null() {
            return;
        }
        let spec = EventTypeSpec {
            event_class: K_EVENT_CLASS_KEYBOARD,
            event_kind: K_EVENT_HOT_KEY_PRESSED,
        };
        let mut handler_ref: EventHandlerRef = std::ptr::null_mut();
        // SAFETY: Called on the main thread with a valid static callback and event type spec.
        let status = unsafe {
            InstallEventHandler(
                GetApplicationEventTarget(),
                on_carbon_hotkey,
                1,
                &spec,
                std::ptr::null_mut(),
                &mut handler_ref,
            )
        };
        if status == 0 {
            slot.set(handler_ref);
        }
    });
}

/// Sync the Carbon global `⌃⌥O` hotkey registration to `active`.
fn sync_carbon_hotkey(active: bool) {
    HOTKEY_REF.with(|slot| {
        let current = slot.get();
        if active {
            if !current.is_null() {
                return;
            }
            let mut hk_ref: EventHotKeyRef = std::ptr::null_mut();
            let hk_id = EventHotKeyID {
                signature: HOTKEY_SIGNATURE,
                id: HOTKEY_ID_CLICK_THROUGH,
            };
            // SAFETY: Called on the main thread against the application Carbon event target.
            let status = unsafe {
                RegisterEventHotKey(
                    K_VK_ANSI_O,
                    CONTROL_KEY | OPTION_KEY,
                    hk_id,
                    GetApplicationEventTarget(),
                    0,
                    &mut hk_ref,
                )
            };
            if status == 0 {
                slot.set(hk_ref);
            }
        } else if !current.is_null() {
            // SAFETY: `current` was returned by `RegisterEventHotKey` on this thread.
            unsafe {
                let _ = UnregisterEventHotKey(current);
            }
            slot.set(std::ptr::null_mut());
        }
    });
}

/// Register (`active == true`) or unregister (`active == false`) the legacy global `⌃⌥O` hotkey
/// request. The hotkey remains registered as long as any registered window still has
/// `click_through == true`.
pub fn set_click_through_hotkey(active: bool) {
    let desired = CLICK_THROUGH.with(|cell| {
        let mut mgr = cell.borrow_mut();
        mgr.prune_dead();
        mgr.legacy_hotkey_active = active;
        mgr.should_hotkey_be_registered()
    });
    sync_carbon_hotkey(desired);
}

/// Update the click-through Escape hotkey contribution for a specific `window`, keeping the
/// global hotkey registered while *any* registered window has `click_through == true`.
#[allow(dead_code)]
pub fn set_click_through_hotkey_for_window(window: &Window, active: bool) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = content.window() else { return };
    update_click_through_monitoring(&ns_window, content, active);
}

const ROTATE_CURSOR_STEPS: usize = 24;
const ROTATE_CURSOR_PX: usize = 48;
const ROTATE_CURSOR_PT: f64 = 24.0;

thread_local! {
    static ROTATE_CURSORS: std::cell::RefCell<Option<[*mut AnyObject; ROTATE_CURSOR_STEPS]>> =
        const { std::cell::RefCell::new(None) };
}

fn rotate_cursor_ptr(angle_deg: Option<f64>) -> *mut AnyObject {
    let Some(angle) = angle_deg else {
        return std::ptr::null_mut();
    };
    let step = ((angle.rem_euclid(360.0) / 15.0).round() as usize) % ROTATE_CURSOR_STEPS;
    ROTATE_CURSORS.with(|cache| {
        let mut slot = cache.borrow_mut();
        let table = slot.get_or_insert_with(|| {
            std::array::from_fn(|i| build_rotate_cursor((i as f64) * 15.0))
        });
        table[step]
    })
}

/// Show a Photoshop-style curved double-arrow rotate cursor oriented at `angle_deg` clockwise
/// from the top edge on the active GPUI window, or pass `None` to restore GPUI's standard `CursorStyle`.
pub fn set_rotate_cursor(angle_deg: Option<f64>) {
    let cursor = rotate_cursor_ptr(angle_deg);
    unsafe { gpui_macos_set_custom_cursor(cursor) };
}

/// Window-scoped variant of [`set_rotate_cursor`]: sets or clears the custom rotate cursor
/// exclusively for `window` without disturbing sibling windows.
#[allow(dead_code)]
pub fn set_rotate_cursor_for_window(window: &Window, angle_deg: Option<f64>) {
    let Some(ns_window) = ns_window_from_window(window) else { return };
    let cursor = rotate_cursor_ptr(angle_deg);
    unsafe {
        gpui_macos_set_custom_cursor_for_window(Retained::as_ptr(&ns_window) as *mut AnyObject, cursor);
    }
}

fn build_rotate_cursor(angle_deg: f64) -> *mut AnyObject {
    let mut pixels = [0u8; ROTATE_CURSOR_PX * ROTATE_CURSOR_PX * 4];
    rasterize_rotate_cursor(angle_deg, &mut pixels);
    unsafe {
        let rep: *mut AnyObject = msg_send![class!(NSBitmapImageRep), alloc];
        let color_space: *mut AnyObject =
            msg_send![class!(NSString), stringWithUTF8String: c"NSCalibratedRGBColorSpace".as_ptr()];
        let rep: *mut AnyObject = msg_send![
            rep,
            initWithBitmapDataPlanes: std::ptr::null_mut::<*mut u8>(),
            pixelsWide: ROTATE_CURSOR_PX as isize,
            pixelsHigh: ROTATE_CURSOR_PX as isize,
            bitsPerSample: 8isize,
            samplesPerPixel: 4isize,
            hasAlpha: Bool::YES,
            isPlanar: Bool::NO,
            colorSpaceName: color_space,
            bytesPerRow: (ROTATE_CURSOR_PX * 4) as isize,
            bitsPerPixel: 32isize
        ];
        if rep.is_null() {
            return std::ptr::null_mut();
        }
        let dst: *mut u8 = msg_send![rep, bitmapData];
        if !dst.is_null() {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), dst, pixels.len());
        }
        let img: *mut AnyObject = msg_send![class!(NSImage), alloc];
        let img: *mut AnyObject = msg_send![img, initWithSize: NSSize::new(ROTATE_CURSOR_PT, ROTATE_CURSOR_PT)];
        let _: () = msg_send![img, addRepresentation: rep];
        let _: () = msg_send![rep, release];
        let cursor: *mut AnyObject = msg_send![class!(NSCursor), alloc];
        let cursor: *mut AnyObject =
            msg_send![cursor, initWithImage: img, hotSpot: NSPoint::new(ROTATE_CURSOR_PT / 2.0, ROTATE_CURSOR_PT / 2.0)];
        let _: () = msg_send![img, release];
        cursor
    }
}

fn rasterize_rotate_cursor(angle_deg: f64, out: &mut [u8]) {
    let (sa, ca) = (-angle_deg).to_radians().sin_cos();
    let smoothstep = |edge0: f64, edge1: f64, x: f64| -> f64 {
        let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let rotate_pt = |x: f64, y: f64| [x * ca - y * sa, x * sa + y * ca];
    let half = ROTATE_CURSOR_PT / 2.0;
    let step = ROTATE_CURSOR_PT / (ROTATE_CURSOR_PX as f64);

    for py in 0..ROTATE_CURSOR_PX {
        let sy = (py as f64 + 0.5) * step - half;
        for px in 0..ROTATE_CURSOR_PX {
            let sx = (px as f64 + 0.5) * step - half;
            let p = rotate_pt(sx, sy);
            let ps = rotate_pt(sx, sy - 0.7);
            let d = sd_rotate_arrow(p);
            let ds = sd_rotate_arrow(ps);
            let a_sh = smoothstep(2.3, 0.7, ds) * 0.30;
            let a_wh = smoothstep(1.45, 0.75, d);
            let a_in = smoothstep(0.35, -0.35, d);

            let c_wh = a_wh;
            let a_wo = a_wh + a_sh * (1.0 - a_wh);
            let c_final = 0.08 * a_in + c_wh * (1.0 - a_in);
            let a_final = a_in + a_wo * (1.0 - a_in);
            let c_u8 = (c_final.clamp(0.0, 1.0) * 255.0).round() as u8;
            let a_u8 = (a_final.clamp(0.0, 1.0) * 255.0).round() as u8;
            let idx = (py * ROTATE_CURSOR_PX + px) * 4;
            out[idx] = c_u8;
            out[idx + 1] = c_u8;
            out[idx + 2] = c_u8;
            out[idx + 3] = a_u8;
        }
    }
}

fn sd_rotate_arrow(p: [f64; 2]) -> f64 {
    const CY: f64 = 7.2;
    const R: f64 = 8.4;
    const ALPHA: f64 = 40.0 * std::f64::consts::PI / 180.0;
    let vx = p[0];
    let vy = p[1] - CY;
    let phi = vx.atan2(-vy).clamp(-ALPHA, ALPHA);
    let qx = R * phi.sin();
    let qy = CY - R * phi.cos();
    let d_arc = (p[0] - qx).hypot(p[1] - qy) - 0.95;

    let (sa, ca) = ALPHA.sin_cos();
    let px = R * sa;
    let py = CY - R * ca;
    let tx = ca;
    let ty = sa;
    let nx = sa;
    let ny = -ca;
    let tip = [px + 3.0 * tx, py + 3.0 * ty];
    let outer = [px - 1.3 * tx + 2.8 * nx, py - 1.3 * ty + 2.8 * ny];
    let inner = [px - 1.3 * tx - 2.8 * nx, py - 1.3 * ty - 2.8 * ny];
    let d_right = sd_triangle(p, tip, outer, inner);
    let d_left = sd_triangle([-p[0], p[1]], tip, outer, inner);
    d_arc.min(d_right).min(d_left)
}

fn sd_triangle(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    let e0 = [b[0] - a[0], b[1] - a[1]];
    let e1 = [c[0] - b[0], c[1] - b[1]];
    let e2 = [a[0] - c[0], a[1] - c[1]];
    let v0 = [p[0] - a[0], p[1] - a[1]];
    let v1 = [p[0] - b[0], p[1] - b[1]];
    let v2 = [p[0] - c[0], p[1] - c[1]];
    let dot = |u: [f64; 2], v: [f64; 2]| u[0] * v[0] + u[1] * v[1];
    let cross = |u: [f64; 2], v: [f64; 2]| u[0] * v[1] - u[1] * v[0];
    let seg = |e: [f64; 2], v: [f64; 2]| {
        let t = (dot(v, e) / dot(e, e)).clamp(0.0, 1.0);
        let q = [v[0] - e[0] * t, v[1] - e[1] * t];
        dot(q, q)
    };
    let dist = seg(e0, v0).min(seg(e1, v1)).min(seg(e2, v2)).sqrt();
    let s = cross(e0, e2).signum();
    let inside = (s * cross(v0, e0)).min(s * cross(v1, e1)).min(s * cross(v2, e2));
    if inside > 0.0 { -dist } else { dist }
}

// ---------------------------------------------------------------------------
// Clipboard, reveal path & file dialogs
// ---------------------------------------------------------------------------

pub fn read_clipboard() -> SyncSnapshot {
    drag::read_general_pasteboard()
}

pub fn write_clipboard_text(text: String, cx: &mut gpui_kit::Context<crate::Studio>) {
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
}

const MIREF_ITEMS_UTI: &str = "com.miref.items";

unsafe fn build_rich_pasteboard_item(plan: &super::RichClipboardPlan<'_>) -> Retained<AnyObject> {
    unsafe {
        let item: Retained<AnyObject> = msg_send![class!(NSPasteboardItem), new];
        if let Some(items) = plan.items {
            let value = NSData::with_bytes(items.as_bytes());
            let kind = NSString::from_str(MIREF_ITEMS_UTI);
            let _: Bool = msg_send![&*item, setData: &*value, forType: &*kind];
        }
        if let Some(plain) = &plan.plain_text {
            let value = NSString::from_str(plain);
            let kind = NSString::from_str("public.utf8-plain-text");
            let _: Bool = msg_send![&*item, setString: &*value, forType: &*kind];
        }
        if let Some(png) = plan.png {
            let value = NSData::with_bytes(png);
            let kind = NSString::from_str("public.png");
            let _: Bool = msg_send![&*item, setData: &*value, forType: &*kind];
        }
        item
    }
}

unsafe fn write_rich_to_pasteboard(pasteboard: *mut AnyObject, plan: &super::RichClipboardPlan<'_>) {
    if pasteboard.is_null() || plan.is_empty() {
        return;
    }
    unsafe {
        let _: isize = msg_send![pasteboard, clearContents];
        let item = build_rich_pasteboard_item(plan);
        let array = NSArray::from_retained_slice(&[item]);
        let _: Bool = msg_send![pasteboard, writeObjects: &*array];
    }
}

/// Write the private MiRef payload and optional `public.png` into one pasteboard item.
pub fn write_clipboard_rich(text: String, png: Option<Vec<u8>>, _cx: &mut gpui_kit::Context<crate::Studio>) {
    let plan = super::plan_rich_clipboard(&text, png.as_deref());
    if plan.is_empty() {
        return;
    }
    unsafe {
        let pasteboard: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        write_rich_to_pasteboard(pasteboard, &plan);
    }
}

/// Pasteboard type of an encoded image MIME (PNG is the rendition flavor itself; QOI has no system type).
fn image_uti(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/jpeg" => "public.jpeg",
        "image/gif" => "com.compuserve.gif",
        "image/webp" => "org.webmproject.webp",
        "image/avif" => "public.avif",
        "image/heic" => "public.heic",
        "image/heif" => "public.heif",
        "image/tiff" => "public.tiff",
        "image/bmp" => "com.microsoft.bmp",
        "image/svg+xml" => "public.svg-image",
        _ => return None,
    })
}

unsafe fn build_image_pasteboard_item(plan: &super::ImageClipboardPlan<'_>) -> Retained<AnyObject> {
    unsafe {
        let item: Retained<AnyObject> = msg_send![class!(NSPasteboardItem), new];
        let set = |kind: &str, data: &NSData| {
            let kind = NSString::from_str(kind);
            let _: Bool = msg_send![&*item, setData: data, forType: &*kind];
        };
        if let Some(items) = plan.items {
            set(MIREF_ITEMS_UTI, &NSData::with_bytes(items.as_bytes()));
        }
        if let Some((mime, bytes)) = plan.exact
            && let Some(uti) = image_uti(mime)
        {
            set(uti, &NSData::with_bytes(bytes));
        }
        if let Some(png) = plan.png {
            set("public.png", &NSData::with_bytes(png));
        }
        item
    }
}

unsafe fn write_image_to_pasteboard(pasteboard: *mut AnyObject, plan: &super::ImageClipboardPlan<'_>) {
    if pasteboard.is_null() || plan.is_empty() {
        return;
    }
    unsafe {
        let _: isize = msg_send![pasteboard, clearContents];
        let item = build_image_pasteboard_item(plan);
        let array = NSArray::from_retained_slice(&[item]);
        let _: Bool = msg_send![pasteboard, writeObjects: &*array];
    }
}

/// Write ONE pasteboard item: the private payload, the exact encoded image under its UTI, and a `public.png`
/// rendition next to non-PNG bytes (`compat`, decoded off the UI thread by `platform::compat_png`, which uses
/// ImageIO for what Rust cannot decode). Nothing is decoded here: this runs on the UI thread.
pub fn write_clipboard_image(
    text: String, mime: String, bytes: Vec<u8>, compat: Option<Vec<u8>>, _cx: &mut gpui_kit::Context<crate::Studio>,
) {
    let plan = super::plan_image_clipboard(&text, &mime, &bytes, compat.as_deref());
    if plan.is_empty() {
        return;
    }
    unsafe {
        let pasteboard: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        write_image_to_pasteboard(pasteboard, &plan);
    }
}

/// Put staged file paths on the general pasteboard as `NSURL` file objects plus legacy
/// `NSFilenamesPboardType` so both modern and legacy macOS apps accept file drops/pastes (`#113`).
pub fn write_clipboard_file_paths(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No file paths to copy".into());
    }
    let urls: Vec<Retained<NSURL>> = paths.iter().filter_map(NSURL::from_file_path).collect();
    if urls.is_empty() {
        return Err("Could not build file URLs for clipboard".into());
    }
    let path_strings: Vec<Retained<NSString>> = paths
        .iter()
        .map(|p| NSString::from_str(&p.to_string_lossy()))
        .collect();
    // SAFETY: AppKit NSPasteboard writes run on the main thread (or with thread-safe Foundation objects).
    unsafe {
        let pasteboard: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        if pasteboard.is_null() {
            return Err("System pasteboard is unavailable".into());
        }
        let _: isize = msg_send![pasteboard, clearContents];
        let url_array = NSArray::from_retained_slice(&urls);
        let ok: Bool = msg_send![pasteboard, writeObjects: &*url_array];
        let filenames_type = NSString::from_str("NSFilenamesPboardType");
        let type_arr = NSArray::from_retained_slice(&[filenames_type.clone()]);
        let _: isize = msg_send![pasteboard, addTypes: &*type_arr, owner: std::ptr::null::<AnyObject>()];
        let str_array = NSArray::from_retained_slice(&path_strings);
        let plist_ok: Bool = msg_send![pasteboard, setPropertyList: &*str_array, forType: &*filenames_type];
        if !ok.as_bool() && !plist_ok.as_bool() {
            return Err("Could not write file paths to macOS pasteboard".into());
        }
    }
    Ok(())
}

/// The general pasteboard's change count: it moves whenever any app writes the clipboard.
pub fn clipboard_change_count() -> u64 {
    unsafe {
        let pasteboard: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        if pasteboard.is_null() {
            return 0;
        }
        let count: isize = msg_send![pasteboard, changeCount];
        count as u64
    }
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImageSourceCreateThumbnailFromImageAlways: *const std::ffi::c_void;
    static kCGImageSourceCreateThumbnailWithTransform: *const std::ffi::c_void;
    static kCGImageSourceThumbnailMaxPixelSize: *const std::ffi::c_void;
    fn CGImageSourceCreateWithData(data: *const std::ffi::c_void, options: *const std::ffi::c_void) -> *const std::ffi::c_void;
    fn CGImageSourceGetCount(source: *const std::ffi::c_void) -> usize;
    fn CGImageSourceGetPrimaryImageIndex(source: *const std::ffi::c_void) -> usize;
    fn CGImageSourceCreateThumbnailAtIndex(
        source: *const std::ffi::c_void, index: usize, options: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
    fn CGImageDestinationCreateWithData(
        data: *const std::ffi::c_void, kind: *const std::ffi::c_void, count: usize, options: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
    fn CGImageDestinationAddImage(dest: *const std::ffi::c_void, image: *const std::ffi::c_void, props: *const std::ffi::c_void);
    fn CGImageDestinationFinalize(dest: *const std::ffi::c_void) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: *const std::ffi::c_void;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFRelease(object: *const std::ffi::c_void);
    fn CFDataCreate(alloc: *const std::ffi::c_void, bytes: *const u8, len: isize) -> *const std::ffi::c_void;
    fn CFDataCreateMutable(alloc: *const std::ffi::c_void, capacity: isize) -> *const std::ffi::c_void;
    fn CFDataGetLength(data: *const std::ffi::c_void) -> isize;
    fn CFDataGetBytePtr(data: *const std::ffi::c_void) -> *const u8;
    fn CFNumberCreate(alloc: *const std::ffi::c_void, kind: isize, value: *const std::ffi::c_void) -> *const std::ffi::c_void;
    fn CFDictionaryCreate(
        alloc: *const std::ffi::c_void, keys: *const *const std::ffi::c_void, values: *const *const std::ffi::c_void,
        count: isize, key_callbacks: *const u8, value_callbacks: *const u8,
    ) -> *const std::ffi::c_void;
}

/// A Core Foundation object released on drop; `None` for a null result.
struct Cf(*const std::ffi::c_void);

impl Cf {
    fn new(object: *const std::ffi::c_void) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

/// Upright PNG of an image ImageIO reads (HEIC/HEIF, which Rust does not decode): its primary image (never an
/// auxiliary or thumbnail item at index 0) with EXIF/`irot`/`imir` baked in, at `side` (the caller probed the
/// upright size and bounded the pixel count). ImageIO is thread-safe; this runs off the UI thread.
pub fn native_compat_png(bytes: &[u8], side: u32) -> Option<Vec<u8>> {
    unsafe {
        let data = Cf::new(CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize))?;
        let source = Cf::new(CGImageSourceCreateWithData(data.0, std::ptr::null()))?;
        let count = CGImageSourceGetCount(source.0);
        if count == 0 {
            return None;
        }
        let index = CGImageSourceGetPrimaryImageIndex(source.0).min(count - 1);
        let side = i64::from(side.clamp(1, 1 << 16));
        // kCFNumberSInt64Type
        let number = Cf::new(CFNumberCreate(std::ptr::null(), 4, (&side as *const i64).cast()))?;
        let keys = [
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,
        ];
        let values = [kCFBooleanTrue, kCFBooleanTrue, number.0];
        let options = Cf::new(CFDictionaryCreate(
            std::ptr::null(), keys.as_ptr(), values.as_ptr(), keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks,
        ))?;
        let image = Cf::new(CGImageSourceCreateThumbnailAtIndex(source.0, index, options.0))?;
        let out = Cf::new(CFDataCreateMutable(std::ptr::null(), 0))?;
        let kind = NSString::from_str("public.png");
        let kind_ref: *const NSString = &*kind;
        let dest = Cf::new(CGImageDestinationCreateWithData(out.0, kind_ref.cast(), 1, std::ptr::null()))?;
        CGImageDestinationAddImage(dest.0, image.0, std::ptr::null());
        if !CGImageDestinationFinalize(dest.0) {
            return None;
        }
        drop(dest);
        let len = usize::try_from(CFDataGetLength(out.0)).ok()?;
        let ptr = CFDataGetBytePtr(out.0);
        (!ptr.is_null() && len > 0).then(|| std::slice::from_raw_parts(ptr, len).to_vec())
    }
}

const SCREEN_RECORDING_NOTICE: &str =
    ref_core::i18n::tr_key("Allow MiRef in System Settings → Privacy & Security → Screen Recording, then try again.");

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: *const std::ffi::c_void;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGWindowListCreateImage(
        screen_bounds: NSRect,
        list_option: u32,
        window_id: u32,
        image_option: u32,
    ) -> *const std::ffi::c_void;
    fn CGImageGetWidth(image: *const std::ffi::c_void) -> usize;
    fn CGImageGetHeight(image: *const std::ffi::c_void) -> usize;
    fn CGColorSpaceCreateWithName(name: *const std::ffi::c_void) -> *const std::ffi::c_void;
    fn CGColorSpaceCreateDeviceRGB() -> *const std::ffi::c_void;
    fn CGBitmapContextCreate(
        data: *mut std::ffi::c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *const std::ffi::c_void,
        bitmap_info: u32,
    ) -> *const std::ffi::c_void;
    fn CGContextDrawImage(
        context: *const std::ffi::c_void,
        rect: NSRect,
        image: *const std::ffi::c_void,
    );
}

/// Sample one 1×1 screen pixel at window-local logical coordinates relative to `window` (`#43`).
/// Converts through the live content-view screen origin and aligns to the display's Retina scale.
pub fn sample_screen_pixel_for_window(window: &Window, local_logical: [f64; 2]) -> super::ScreenPixelSample {
    let Some(origin) = content_screen_origin(window) else {
        return super::ScreenPixelSample::Unavailable;
    };
    let Some(global_logical) = super::window_local_to_screen_point(origin, local_logical, 1.0) else {
        return super::ScreenPixelSample::Unavailable;
    };
    let scale = f64::from(window.scale_factor()).max(1.0);
    sample_screen_pixel_scaled(global_logical, scale)
}

/// Sample one 1×1 screen pixel at global top-left logical coordinates (`#43`).
/// Checks `CGPreflightScreenCaptureAccess()` first so denied permission falls back non-blockingly
/// with a notice instead of hanging or spamming prompts.
pub fn sample_screen_pixel(global_logical: [f64; 2]) -> super::ScreenPixelSample {
    sample_screen_pixel_scaled(global_logical, 1.0)
}

fn sample_screen_pixel_scaled(global_logical: [f64; 2], scale: f64) -> super::ScreenPixelSample {
    const CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const CG_NULL_WINDOW_ID: u32 = 0;
    const CG_WINDOW_IMAGE_BEST_RESOLUTION: u32 = 0;
    const CG_WINDOW_IMAGE_NOMINAL_RESOLUTION: u32 = 1 << 4;
    const CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST: u32 = 2;
    const CG_BITMAP_BYTE_ORDER_32_LITTLE: u32 = 2 << 12;

    if !unsafe { CGPreflightScreenCaptureAccess() } {
        // Ask once per process so macOS lists MiRef under Screen Recording; the notice explains the rest.
        static REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !REQUESTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            unsafe { CGRequestScreenCaptureAccess() };
        }
        return super::ScreenPixelSample::PermissionDenied(
            ref_core::i18n::tr(SCREEN_RECORDING_NOTICE).into_owned(),
        );
    }
    let ([sx, sy], frac) = super::capture_cell(global_logical);
    let image_option = if scale > 1.0 {
        CG_WINDOW_IMAGE_BEST_RESOLUTION
    } else {
        CG_WINDOW_IMAGE_NOMINAL_RESOLUTION
    };
    // Whole-point 1×1 cell: CoreGraphics returns `scale × scale` pixels without rounding the rect.
    let rect = NSRect {
        origin: NSPoint { x: sx, y: sy },
        size: NSSize { width: 1.0, height: 1.0 },
    };
    let Some(image) = Cf::new(unsafe {
        CGWindowListCreateImage(
            rect,
            CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
            CG_NULL_WINDOW_ID,
            image_option,
        )
    }) else {
        return super::ScreenPixelSample::Unavailable;
    };
    let (w, h) = unsafe { (CGImageGetWidth(image.0), CGImageGetHeight(image.0)) };
    if w == 0 || h == 0 || w > 16 || h > 16 {
        return super::ScreenPixelSample::Unavailable;
    }
    let space = Cf::new(unsafe { CGColorSpaceCreateWithName(kCGColorSpaceSRGB) })
        .or_else(|| Cf::new(unsafe { CGColorSpaceCreateDeviceRGB() }));
    let Some(space) = space else {
        return super::ScreenPixelSample::Unavailable;
    };
    // Draw at native size into a BGRA premultiplied buffer (no resampling), then pick the sub-pixel.
    let stride = w * 4;
    let mut buf = vec![0u8; stride * h];
    let Some(ctx) = Cf::new(unsafe {
        CGBitmapContextCreate(
            buf.as_mut_ptr().cast(),
            w,
            h,
            8,
            stride,
            space.0,
            CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST | CG_BITMAP_BYTE_ORDER_32_LITTLE,
        )
    }) else {
        return super::ScreenPixelSample::Unavailable;
    };
    let dst = NSRect {
        origin: NSPoint { x: 0.0, y: 0.0 },
        size: NSSize { width: w as f64, height: h as f64 },
    };
    // SAFETY: `ctx` writes into `buf`, which outlives `ctx`.
    unsafe { CGContextDrawImage(ctx.0, dst, image.0) };
    drop(ctx);
    match super::decode_bgra_pixel(&buf, w, h, stride, frac) {
        Some(px) => super::ScreenPixelSample::Color(px),
        None => super::ScreenPixelSample::Unavailable,
    }
}

/// Hide the host window while per-image overlay child windows are active (`#101`).
pub fn hide_for_overlay(window: &Window) -> bool {
    hide_for_capture(window)
}

pub fn restore_from_overlay(window: &Window, activate: bool) {
    if activate {
        restore_after_capture(window, true);
    } else if let Some(ns_window) = ns_window_from_window(window) {
        ns_window.orderFront(None);
    }
}

/// Hide the host window before interactive capture unless it is in native fullscreen.
pub fn hide_for_capture(window: &Window) -> bool {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return false };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return false };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = content.window() else { return false };
    let mask: usize = unsafe { msg_send![&*ns_window, styleMask] };
    if mask & NS_WINDOW_STYLE_MASK_FULL_SCREEN != 0 {
        return false;
    }
    let _: () = unsafe { msg_send![&*ns_window, orderOut: std::ptr::null::<AnyObject>()] };
    true
}

/// Bring the host window back to the front after interactive capture finishes.
pub fn restore_after_capture(window: &Window, was_hidden: bool) {
    if !was_hidden {
        return;
    }
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    // SAFETY: gpui's handle is its live content view, and this runs on the main thread.
    let content = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = content.window() else { return };
    let _: () = unsafe { msg_send![&*ns_window, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()] };
    let app: *mut AnyObject = unsafe { msg_send![class!(NSApplication), sharedApplication] };
    if !app.is_null() {
        let _: () = unsafe { msg_send![app, activateIgnoringOtherApps: Bool::YES] };
    }
}

/// Capture an interactive screen region on macOS using `/usr/sbin/screencapture -i -x -t png`.
pub fn capture_screen_region() -> Result<Option<Vec<u8>>, String> {
    let dir = tempfile::Builder::new()
        .prefix("miref-capture-")
        .tempdir()
        .map_err(|e| format!("Could not prepare screen capture: {e}"))?;
    let path = dir.path().join("capture.png");
    let output = Command::new("/usr/sbin/screencapture")
        .args(["-i", "-x", "-t", "png"])
        .arg(&path)
        .output()
        .map_err(|e| format!("Could not run screen capture: {e}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lower = stderr.to_ascii_lowercase();
    let permission_err = lower.contains("could not create image")
        || lower.contains("permission")
        || lower.contains("not permitted")
        || lower.contains("denied")
        || lower.contains("screen recording");
    if !path.exists() {
        if permission_err {
            return Err(ref_core::i18n::tr(SCREEN_RECORDING_NOTICE).into_owned());
        }
        if !output.status.success() && !stderr.trim().is_empty() {
            return Err(ref_core::i18n::trf("Screen capture failed: {error}", &[("error", stderr.trim())]));
        }
        return Ok(None);
    }
    let bytes = fs::read(&path)
        .map_err(|e| ref_core::i18n::trf("Could not read captured image: {error}", &[("error", &e.to_string())]))?;
    if permission_err || is_empty_or_black_png(&bytes) {
        return Err(ref_core::i18n::tr(SCREEN_RECORDING_NOTICE).into_owned());
    }
    Ok(Some(bytes))
}

fn is_empty_or_black_png(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let Ok(mut reader) = decoder.read_info() else {
        return true;
    };
    let Some(buf_size) = reader.output_buffer_size() else {
        return true;
    };
    if buf_size == 0 {
        return true;
    }
    let mut buf = vec![0u8; buf_size];
    let Ok(info) = reader.next_frame(&mut buf) else {
        return true;
    };
    if info.width == 0 || info.height == 0 {
        return true;
    }
    let data = &buf[..info.buffer_size()];
    match info.color_type {
        png::ColorType::Rgba => {
            let all_transparent = data.chunks_exact(4).all(|px| px[3] == 0);
            let all_black = data.chunks_exact(4).all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0);
            all_transparent || all_black
        }
        png::ColorType::Rgb => data.chunks_exact(3).all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0),
        png::ColorType::GrayscaleAlpha => {
            let all_transparent = data.chunks_exact(2).all(|px| px[1] == 0);
            let all_black = data.chunks_exact(2).all(|px| px[0] == 0);
            all_transparent || all_black
        }
        png::ColorType::Grayscale | png::ColorType::Indexed => data.iter().all(|&v| v == 0),
    }
}

pub fn open_url(url: &str, cx: &mut gpui_kit::Context<crate::Studio>) {
    cx.open_url(url);
}

#[allow(dead_code)]
pub fn reveal_path(path: &Path) {
    let _ = Command::new("/usr/bin/open").arg("-R").arg(path).spawn();
}

pub fn open_file_dialog(
    extensions: &[String],
    multiple: bool,
    start: Option<PathBuf>,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    let (tx, rx) = async_channel::bounded(1);
    unsafe {
        let panel: Option<Retained<AnyObject>> = msg_send![class!(NSOpenPanel), openPanel];
        let Some(panel) = panel else {
            let _ = tx.try_send(None);
            return rx;
        };
        let _: () = msg_send![&*panel, setCanChooseDirectories: Bool::NO];
        let _: () = msg_send![&*panel, setCanChooseFiles: Bool::YES];
        let _: () = msg_send![&*panel, setAllowsMultipleSelection: Bool::new(multiple)];
        let _: () = msg_send![&*panel, setCanCreateDirectories: Bool::YES];
        let _: () = msg_send![&*panel, setResolvesAliases: Bool::NO];
        if let Some(url) = start.and_then(|d| NSURL::from_directory_path(d)) {
            let _: () = msg_send![&*panel, setDirectoryURL: &*url];
        }

        let mut applied = false;
        if let Some(ut_type_cls) = AnyClass::get(c"UTType") {
            let mut ut_types: Vec<Retained<AnyObject>> = Vec::new();
            for ext in extensions {
                let clean = ext.trim().trim_start_matches('.');
                if clean.is_empty() {
                    continue;
                }
                let ns_ext = NSString::from_str(clean);
                let ut: Option<Retained<AnyObject>> =
                    msg_send![ut_type_cls, typeWithFilenameExtension: &*ns_ext];
                if let Some(ut) = ut {
                    ut_types.push(ut);
                }
            }
            if !ut_types.is_empty() {
                let refs: Vec<&AnyObject> = ut_types.iter().map(|u| &**u).collect();
                let arr = NSArray::from_slice(&refs);
                let _: () = msg_send![&*panel, setAllowedContentTypes: &*arr];
                applied = true;
            }
        }
        if !applied {
            let ns_exts: Vec<Retained<NSString>> = extensions
                .iter()
                .map(|e| e.trim().trim_start_matches('.'))
                .filter(|e| !e.is_empty())
                .map(NSString::from_str)
                .collect();
            if !ns_exts.is_empty() {
                let refs: Vec<&NSString> = ns_exts.iter().map(|s| &**s).collect();
                let arr = NSArray::from_slice(&refs);
                let _: () = msg_send![&*panel, setAllowedFileTypes: &*arr];
            }
        }

        let panel_for_cb = panel.clone();
        let tx_cell = std::cell::Cell::new(Some(tx));
        let handler = RcBlock::new(move |response: isize| {
            let Some(tx) = tx_cell.take() else {
                return;
            };
            // NSModalResponseOK == 1
            let paths = (response == 1).then(|| {
                let urls: Retained<NSArray<NSURL>> = msg_send![&*panel_for_cb, URLs];
                urls.iter()
                    .filter(|url| url.isFileURL())
                    .filter_map(|url| url.to_file_path())
                    .collect::<Vec<_>>()
            });
            let _ = tx.try_send(paths);
        });
        let _: () = msg_send![&*panel, beginWithCompletionHandler: &*handler];
    }
    rx
}

pub fn open_folder_dialog() -> async_channel::Receiver<Option<PathBuf>> {
    let (tx, rx) = async_channel::bounded(1);
    unsafe {
        let panel: Option<Retained<AnyObject>> = msg_send![class!(NSOpenPanel), openPanel];
        let Some(panel) = panel else {
            let _ = tx.try_send(None);
            return rx;
        };
        let _: () = msg_send![&*panel, setCanChooseDirectories: Bool::YES];
        let _: () = msg_send![&*panel, setCanChooseFiles: Bool::NO];
        let _: () = msg_send![&*panel, setAllowsMultipleSelection: Bool::NO];
        let _: () = msg_send![&*panel, setCanCreateDirectories: Bool::YES];
        let _: () = msg_send![&*panel, setResolvesAliases: Bool::YES];

        let panel_for_cb = panel.clone();
        let tx_cell = std::cell::Cell::new(Some(tx));
        let handler = RcBlock::new(move |response: isize| {
            let Some(tx) = tx_cell.take() else {
                return;
            };
            // NSModalResponseOK == 1
            let path = (response == 1).then(|| {
                let urls: Retained<NSArray<NSURL>> = msg_send![&*panel_for_cb, URLs];
                urls.iter()
                    .filter(|url| url.isFileURL())
                    .find_map(|url| url.to_file_path())
            }).flatten();
            let _ = tx.try_send(path);
        });
        let _: () = msg_send![&*panel, beginWithCompletionHandler: &*handler];
    }
    rx
}

// ---------------------------------------------------------------------------
// Updater host integration (macOS app bundle swap via MiRefUpdater)
// ---------------------------------------------------------------------------

pub fn report_update_health() {
    let _ = std::thread::Builder::new()
        .name("miref-updater-health".into())
        .spawn(|| {
            let _ = miref_updater::macos::report_health();
        });
}

fn installed_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let macos = exe.parent()?;
    if macos.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let app = contents.parent()?;
    if app.file_name().and_then(|n| n.to_str()) != Some("MiRef.app") {
        return None;
    }
    if app.to_string_lossy().contains("AppTranslocation") {
        return None;
    }
    Some(app.to_path_buf())
}

pub fn can_install_update_in_place() -> bool {
    let Some(app) = installed_app_bundle() else {
        return false;
    };
    let Some(parent) = app.parent() else {
        return false;
    };
    if miref_updater::macos::verify_bundle(&app, None, None).is_err() {
        return false;
    }
    tempfile::Builder::new().prefix(".MiRef-write-check-").tempdir_in(parent).is_ok()
}

pub fn stage_update(
    root: &Path,
    release: &VerifiedRelease,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<tempfile::TempDir> {
    ensure!(release.platform == update::PLATFORM_MACOS, "Release is for another platform");
    ensure!(update::is_allowed_release_url(&release.url), "Unsafe release download URL");
    ensure!(
        release.size > 0 && release.size <= update::MAX_ARCHIVE_BYTES,
        "Invalid release archive size"
    );
    fs::create_dir_all(root)?;
    ensure!(!fs::symlink_metadata(root)?.file_type().is_symlink(), "Invalid update directory");
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    let stage = tempfile::Builder::new()
        .prefix("stage-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(root.canonicalize()?)?;
    let archive = stage.path().join("archive.dmg");
    let mut file = fs::File::options().write(true).create_new(true).open(&archive)?;
    let mut response = crate::updater::http_client(None)?
        .get(&release.url)
        .send()
        .and_then(|r| r.error_for_status())
        .with_context(|| ref_core::i18n::tr("Could not download the update archive.").into_owned())?;
    if let Some(len) = response.content_length() {
        ensure!(len == release.size, "Download length mismatch");
    }
    let mut received = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = response.read(&mut buf)?;
        if n == 0 {
            break;
        }
        received += n as u64;
        ensure!(received <= release.size, "Download exceeds declared size");
        file.write_all(&buf[..n])?;
        on_progress(received, release.size);
    }
    ensure!(received == release.size, "Incomplete update download");
    file.sync_all()?;
    drop(file);
    verify_archive_digest(&archive, release)?;
    stage_macos_disk_image(stage, &archive, release)
}

fn verify_archive_digest(path: &Path, release: &VerifiedRelease) -> Result<()> {
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    ensure!(
        length == release.size && length > 0 && length <= update::MAX_ARCHIVE_BYTES,
        "Archive size mismatch"
    );
    let mut hash = Sha256::new();
    let count = std::io::copy(&mut (&mut file).take(length + 1), &mut hash)?;
    ensure!(
        count == length && <[u8; 32]>::from(hash.finalize()) == release.sha256,
        "Archive SHA-256 mismatch"
    );
    Ok(())
}

fn detach_mount(mount: &Path) -> Result<()> {
    let meta = match fs::symlink_metadata(mount) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    ensure!(meta.is_dir() && !meta.file_type().is_symlink(), "Invalid mount directory");
    if meta.dev() == fs::metadata(mount.parent().context("mount has no parent")?)?.dev() {
        return Ok(());
    }
    if Command::new("/usr/bin/hdiutil").arg("detach").arg(mount).output()?.status.success() {
        return Ok(());
    }
    ensure!(
        Command::new("/usr/bin/hdiutil")
            .args(["detach", "-force"])
            .arg(mount)
            .output()?
            .status
            .success(),
        "Could not unmount update disk image"
    );
    Ok(())
}

fn stage_macos_disk_image(
    stage: tempfile::TempDir,
    archive: &Path,
    release: &VerifiedRelease,
) -> Result<tempfile::TempDir> {
    let mount = stage.path().join("mount");
    fs::create_dir(&mount)?;
    let attached = Command::new("/usr/bin/hdiutil")
        .args([
            "attach",
            "-readonly",
            "-nobrowse",
            "-noautoopen",
            "-owners",
            "off",
            "-mountpoint",
        ])
        .arg(&mount)
        .arg(archive.canonicalize()?)
        .output();
    if !attached.is_ok_and(|o| o.status.success()) {
        if detach_mount(&mount).is_err() {
            let _ = stage.keep();
        }
        anyhow::bail!("Could not mount update disk image");
    }
    let copied = (|| -> Result<()> {
        let source = mount.join("MiRef.app");
        miref_updater::macos::verify_bundle(&source, Some(&release.version), Some(release.build))?;
        let app = stage.path().join("MiRef.app");
        ensure!(
            Command::new("/usr/bin/ditto").arg(&source).arg(&app).output()?.status.success(),
            "Could not stage update app"
        );
        miref_updater::macos::verify_bundle(&app, Some(&release.version), Some(release.build))?;
        Ok(())
    })();
    if detach_mount(&mount).is_err() {
        let _ = stage.keep();
        anyhow::bail!("Could not unmount update disk image");
    }
    copied?;
    fs::remove_dir(&mount)?;
    fs::remove_file(archive)?;
    fs::write(stage.path().join("release.version"), &release.version)?;
    fs::write(stage.path().join("release.build"), release.build.to_string())?;
    Ok(stage)
}

pub fn apply_staged_update(stage: &Path, release: &VerifiedRelease) -> Result<(std::process::Child, PathBuf)> {
    let target = installed_app_bundle()
        .with_context(|| ref_core::i18n::tr("Move MiRef.app to Applications, then try again").into_owned())?;
    let parent = target
        .parent()
        .with_context(|| ref_core::i18n::tr("Move MiRef.app to Applications, then try again").into_owned())?;
    let probe = tempfile::Builder::new()
        .prefix(".MiRef-write-check-")
        .tempdir_in(parent)
        .with_context(|| ref_core::i18n::tr("Installation folder is not writable").into_owned())?;
    drop(probe);
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("Secure random unavailable"))?;
    let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
    fs::write(stage.join("handoff.token"), &token)?;
    let mut child = Command::new(stage.join("MiRef.app/Contents/Helpers/MiRefUpdater"))
        .arg("--pid")
        .arg(std::process::id().to_string())
        .arg("--target")
        .arg(&target)
        .arg("--staged")
        .arg(stage)
        .arg("--version")
        .arg(&release.version)
        .arg("--build")
        .arg(release.build.to_string())
        .arg("--token")
        .arg(&token)
        .spawn()
        .with_context(|| ref_core::i18n::tr("Could not start MiRefUpdater").into_owned())?;
    let start = std::time::Instant::now();
    let result = (|| -> Result<()> {
        while start.elapsed() < Duration::from_secs(120) {
            if fs::read_to_string(stage.join("handoff.ready")).is_ok_and(|s| s == token) {
                return Ok(());
            }
            ensure!(child.try_wait()?.is_none(), "MiRefUpdater exited before handoff");
            std::thread::sleep(Duration::from_millis(50));
        }
        anyhow::bail!("MiRefUpdater did not acknowledge handoff in time")
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result.map(|()| (child, parent.join(format!(".MiRef-new-{token}.app"))))
}

pub fn cleanup_stale_update_mount(stage_dir: &Path) -> Result<()> {
    let mount = stage_dir.join("mount");
    if mount.exists() {
        detach_mount(&mount)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Device local time offset
// ---------------------------------------------------------------------------

pub fn local_utc_offset_ms(now_secs: i64) -> i64 {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` only writes the `tm` we own.
    if unsafe { libc::localtime_r(&now_secs, &mut tm) }.is_null() {
        return 0;
    }
    tm.tm_gmtoff * 1000
}

// ---------------------------------------------------------------------------
// Single-instance warm handoff (Unix socket + lock in the config root)
// ---------------------------------------------------------------------------

pub use activation::{PendingActivations, WarmActivation, WarmStart};

/// Forward this launch's file/link targets (or a plain activate) to a MiRef already running on the
/// same config root, or become the primary that listens for later launches. Keep the
/// [`WarmStart::Primary`] guard for the process lifetime; exit on [`WarmStart::Forwarded`].
pub fn begin_warm_activation(items: &[WarmActivation]) -> WarmStart {
    activation::begin(items, &crate::store::FileStore::config_root())
}

/// What a secondary launch left for this instance; drain on [`warm_activation_wake`].
pub fn take_warm_activations() -> PendingActivations {
    activation::take_pending()
}

/// Wake signal fired when a secondary launch queued activations.
pub fn warm_activation_wake() -> async_channel::Receiver<()> {
    activation::wake_receiver()
}


#[cfg(test)]
mod tests {
    #[test]
    fn screen_color_sampler_is_retained_through_completion() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct Resource(Rc<Cell<bool>>);
        impl Drop for Resource {
            fn drop(&mut self) { self.0.set(true); }
        }
        let dropped = Rc::new(Cell::new(false));
        let during_callback = dropped.clone();
        let handler = block2::RcBlock::new(super::retain_until_callback(Resource(dropped.clone()), move |_: i32| {
            assert!(!during_callback.get());
        }));
        assert!(!dropped.get());
        handler.call((0,));
        assert!(dropped.get());
    }

    #[test]
    fn square_zoom_restores_the_saved_frame_only_when_filling_the_screen() {
        use super::{SquareZoom, square_zoom_step};
        use objc2_foundation::{NSPoint, NSRect, NSSize};
        let r = |x: f64, y: f64, w: f64, h: f64| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let visible = Some(r(0.0, 0.0, 2304.0, 1266.0));
        let small = r(432.0, 183.0, 1440.0, 900.0);
        assert_eq!(square_zoom_step(small, visible, None), SquareZoom::Zoom);
        assert_eq!(square_zoom_step(r(0.0, 1.0, 2304.0, 1265.0), visible, Some(small)), SquareZoom::Restore(small));
        // Moved/resized by hand after zooming: zoom again instead of jumping back.
        assert_eq!(square_zoom_step(r(10.0, 10.0, 900.0, 700.0), visible, Some(small)), SquareZoom::Zoom);
    }
    #[test]
    fn traffic_lights_land_at_the_strip_spot() {
        let (oy, h, xs) = super::traffic_light_layout(900., 14., 16., 6., 13., 13.5);
        assert_eq!((oy, h), (900. - 43., 43.));
        assert_eq!(xs, [13., 33., 53.]);
    }

    #[test]
    fn a_frame_filling_the_work_area_counts_as_zoomed() {
        let work = [0., 70., 1440., 805.];
        assert!(super::frame_fills([0., 70., 1440., 805.], work));
        assert!(super::frame_fills([-1., 69., 1442., 807.], work), "within the 2 pt tolerance");
        assert!(!super::frame_fills([100., 100., 1000., 700.], work));
        assert!(!super::frame_fills([0., 70., 1440., 700.], work), "shorter than the work area");
    }

    use super::*;
    use crate::platform::InteractiveRect;
    use gpui_kit::WindowBounds;

    #[test]
    fn closing_either_window_keeps_survivor_layer_click_through_and_escape_hotkey_intact() {
        let win_a = 0x5100usize;
        let win_b = 0x5200usize;
        let layer_a = CAMetalLayer::layer();
        let layer_b = CAMetalLayer::layer();
        let ptr_a = Retained::as_ptr(&layer_a);
        let ptr_b = Retained::as_ptr(&layer_b);

        // Register two windows' CAMetalLayers independently.
        LAYERS.with(|l| {
            let mut map = l.borrow_mut();
            map.insert(
                win_a,
                CanvasLayerEntry { layer: layer_a.clone(), canvas_view: None, owner_window: None },
            );
            map.insert(
                win_b,
                CanvasLayerEntry { layer: layer_b.clone(), canvas_view: None, owner_window: None },
            );
        });

        // Mutating Window A's opacity only affects Window A's layer.
        LAYERS.with(|l| {
            if let Some(entry) = l.borrow().get(&win_a) {
                entry.layer.setOpaque(false);
            }
            if let Some(entry) = l.borrow().get(&win_b) {
                entry.layer.setOpaque(true);
            }
        });
        assert!(!layer_a.isOpaque());
        assert!(layer_b.isOpaque());

        // Register both windows with click-through and distinct interactive rects.
        let mut mgr = ClickThroughManager::default();
        let rect_a = InteractiveRect { x: 10.0, y: 10.0, width: 100.0, height: 30.0 };
        let rect_b = InteractiveRect { x: 200.0, y: 20.0, width: 140.0, height: 40.0 };
        mgr.set_window_active(win_a, true, None, None);
        mgr.set_window_rects(win_a, vec![rect_a], None, None);
        mgr.set_window_active(win_b, true, None, None);
        mgr.set_window_rects(win_b, vec![rect_b], None, None);
        assert!(mgr.any_window_click_through());
        assert!(mgr.should_hotkey_be_registered());

        // Close Window A: detach its layer and unregister its click-through state.
        detach_canvas_key(win_a);
        mgr.unregister_window(win_a);

        // Survivor Window B's layer, click-through rects, and global Escape hotkey stay intact.
        LAYERS.with(|l| {
            let map = l.borrow();
            assert!(!map.contains_key(&win_a));
            let survivor = map.get(&win_b).expect("Window B layer must survive");
            assert_eq!(Retained::as_ptr(&survivor.layer), ptr_b);
            assert_ne!(ptr_a, ptr_b);
            assert!(survivor.layer.isOpaque());
        });
        assert!(mgr.any_window_click_through());
        assert!(mgr.should_hotkey_be_registered());
        assert_eq!(mgr.windows.get(&win_b).unwrap().rects, vec![rect_b]);

        // Even a legacy windowless `set_click_through_hotkey(false)` must not drop the hotkey
        // while Window B still has click_through == true.
        mgr.legacy_hotkey_active = false;
        assert!(mgr.should_hotkey_be_registered());

        // Closing survivor Window B drops the layer and releases the global Escape hotkey.
        detach_canvas_key(win_b);
        mgr.unregister_window(win_b);
        LAYERS.with(|l| assert!(!l.borrow().contains_key(&win_b)));
        assert!(!mgr.any_window_click_through());
        assert!(!mgr.should_hotkey_be_registered());

        // Reverse order: closing a non-click-through window first leaves the click-through
        // survivor registered and keeps its global Escape hotkey.
        let win_c = 0x5300usize;
        let win_d = 0x5400usize;
        mgr.set_window_active(win_c, true, None, None);
        mgr.set_window_active(win_d, false, None, None);
        assert!(mgr.should_hotkey_be_registered());
        mgr.unregister_window(win_d);
        assert!(mgr.windows.contains_key(&win_c));
        assert!(
            mgr.should_hotkey_be_registered(),
            "closing a non-click-through window must keep the survivor's hotkey"
        );
        mgr.set_window_active(win_c, false, None, None);
        assert!(!mgr.should_hotkey_be_registered());
    }

    #[test]
    fn appkit_frame_converts_accurately_across_primary_and_secondary_displays() {
        // Primary display 1440x900 (origin 0,0), menu bar 25px, Dock 70px at bottom.
        let primary_h = 900.0;
        let vis_primary = appkit_frame_to_global_top_left(
            NSRect::new(NSPoint::new(0.0, 70.0), NSSize::new(1440.0, 805.0)),
            primary_h,
        );
        assert_eq!(vis_primary, DisplayRect { x: 0.0, y: 25.0, width: 1440.0, height: 805.0 });

        // Secondary 1920x1080 display to the right, bottom-aligned (AppKit origin = (1440, 0)).
        let sec_frame = appkit_frame_to_global_top_left(
            NSRect::new(NSPoint::new(1440.0, 0.0), NSSize::new(1920.0, 1080.0)),
            primary_h,
        );
        assert_eq!(sec_frame, DisplayRect { x: 1440.0, y: -180.0, width: 1920.0, height: 1080.0 });

        // Window on secondary display at AppKit (1540, 200) size 1000x700 -> top is 900 -> global y = 0.
        let win_tl = appkit_frame_to_global_top_left(
            NSRect::new(NSPoint::new(1540.0, 200.0), NSSize::new(1000.0, 700.0)),
            primary_h,
        );
        assert_eq!(win_tl, DisplayRect { x: 1540.0, y: 0.0, width: 1000.0, height: 700.0 });
    }

    #[test]
    fn clamp_bounds_preserves_visible_multi_monitor_and_clamps_disconnected_or_oversized() {
        let primary_id = gpui_kit::DisplayId::from(1u64);
        let secondary_id = gpui_kit::DisplayId::from(2u64);
        let primary = DisplayWorkArea {
            display_id: Some(primary_id),
            frame: DisplayRect { x: 0.0, y: 0.0, width: 1440.0, height: 900.0 },
            visible: DisplayRect { x: 0.0, y: 25.0, width: 1440.0, height: 805.0 },
        };
        let secondary = DisplayWorkArea {
            display_id: Some(secondary_id),
            frame: DisplayRect { x: 1440.0, y: -180.0, width: 1920.0, height: 1080.0 },
            visible: DisplayRect { x: 1440.0, y: -155.0, width: 1920.0, height: 1055.0 },
        };

        // 1. Window comfortably on secondary display preserves exact display-local coords & display ID.
        let on_sec = RestoredWindowBounds { x: 1540.0, y: 0.0, width: 1000.0, height: 700.0, maximized: false };
        let (wb, disp) = clamp_bounds_to_displays(on_sec, &[primary, secondary], [1200.0, 800.0]);
        assert_eq!(disp, Some(secondary_id));
        match wb {
            WindowBounds::Windowed(b) => {
                assert_eq!(f32::from(b.origin.x), 100.0);
                assert_eq!(f32::from(b.origin.y), 180.0);
                assert_eq!(f32::from(b.size.width), 1000.0);
                assert_eq!(f32::from(b.size.height), 700.0);
            }
            other => panic!("expected Windowed, got {other:?}"),
        }

        // 2. Secondary display unplugged: off-screen window clamps cleanly into primary visible work area.
        let (wb, disp) = clamp_bounds_to_displays(on_sec, &[primary], [1200.0, 800.0]);
        assert_eq!(disp, Some(primary_id));
        match wb {
            WindowBounds::Windowed(b) => {
                assert_eq!(f32::from(b.origin.x), 440.0); // 1440 - 1000
                assert_eq!(f32::from(b.origin.y), 25.0);  // clamped below 25px menu bar
                assert_eq!(f32::from(b.size.width), 1000.0);
                assert_eq!(f32::from(b.size.height), 700.0);
            }
            other => panic!("expected Windowed, got {other:?}"),
        }

        // 3. Oversized maximized window opens at the centered default size so AppKit has a smaller
        //    user frame to un-zoom to before GPUI zooms it, and keeps the maximized flag.
        let huge = RestoredWindowBounds { x: -500.0, y: -200.0, width: 3000.0, height: 2000.0, maximized: true };
        let (wb, disp) = clamp_bounds_to_displays(huge, &[primary], [1200.0, 800.0]);
        assert_eq!(disp, Some(primary_id));
        match wb {
            WindowBounds::Maximized(b) => {
                assert_eq!(f32::from(b.origin.x), 120.0);
                assert_eq!(f32::from(b.origin.y), 28.0);
                assert_eq!(f32::from(b.size.width), 1200.0);
                assert_eq!(f32::from(b.size.height), 800.0);
            }
            other => panic!("expected Maximized, got {other:?}"),
        }

        // 4. Non-finite bounds fall back to centered default size on primary display.
        let bad = RestoredWindowBounds { x: f32::NAN, y: 0.0, width: 1000.0, height: 700.0, maximized: true };
        let (wb, disp) = clamp_bounds_to_displays(bad, &[primary], [1000.0, 700.0]);
        assert_eq!(disp, Some(primary_id));
        match wb {
            WindowBounds::Windowed(b) => {
                assert_eq!(f32::from(b.origin.x), 220.0);
                assert_eq!(f32::from(b.origin.y), 77.5);
                assert_eq!(f32::from(b.size.width), 1000.0);
                assert_eq!(f32::from(b.size.height), 700.0);
            }
            other => panic!("expected Windowed fallback, got {other:?}"),
        }
    }

    #[test]
    fn closed_window_hook_releases_layer_click_through_and_escape_hotkey() {
        let win = 0x7100usize;
        LAYERS.with(|l| {
            l.borrow_mut().insert(
                win,
                CanvasLayerEntry {
                    layer: CAMetalLayer::layer(),
                    canvas_view: None,
                    owner_window: None,
                },
            );
        });
        LAST_RESTORED_BOUNDS.with(|cache| {
            cache.borrow_mut().insert(
                win,
                (
                    Weak::<NSWindow>::default(),
                    RestoredWindowBounds { x: 100.0, y: 50.0, width: 1000.0, height: 700.0, maximized: true },
                ),
            );
        });
        CLICK_THROUGH.with(|cell| {
            let mut mgr = cell.borrow_mut();
            mgr.set_window_active(win, true, None, None);
            mgr.set_window_rects(
                win,
                vec![InteractiveRect { x: 10.0, y: 10.0, width: 100.0, height: 30.0 }],
                None,
                None,
            );
            assert!(mgr.should_hotkey_be_registered());
        });

        // `setReleasedWhenClosed: NO` keeps a closed `NSWindow` alive, so pruning dead weak
        // references alone would keep the layer, click-through state and global Escape hotkey
        // registered; the AppKit close notification must tear them down.
        on_gpui_window_closed(win as *mut AnyObject, std::ptr::null_mut());

        LAYERS.with(|l| assert!(!l.borrow().contains_key(&win)));
        LAST_RESTORED_BOUNDS.with(|c| assert!(!c.borrow().contains_key(&win)));
        CLICK_THROUGH.with(|cell| {
            let mgr = cell.borrow();
            assert!(!mgr.windows.contains_key(&win));
            assert!(!mgr.should_hotkey_be_registered());
        });
    }

    #[test]
    fn maximized_bounds_round_trip_preserves_pre_zoom_geometry() {
        let primary_id = gpui_kit::DisplayId::from(1u64);
        let secondary_id = gpui_kit::DisplayId::from(2u64);
        let primary = DisplayWorkArea {
            display_id: Some(primary_id),
            frame: DisplayRect { x: 0.0, y: 0.0, width: 1440.0, height: 900.0 },
            visible: DisplayRect { x: 0.0, y: 25.0, width: 1440.0, height: 805.0 },
        };
        let secondary = DisplayWorkArea {
            display_id: Some(secondary_id),
            frame: DisplayRect { x: 1440.0, y: -180.0, width: 1920.0, height: 1080.0 },
            visible: DisplayRect { x: 1440.0, y: -155.0, width: 1920.0, height: 1055.0 },
        };

        // A zoomed window on the secondary display reports its pre-zoom 1000x700 frame in
        // display-local coordinates; it must convert back to the same global geometry.
        let local = gpui_kit::Bounds {
            origin: gpui_kit::point(gpui_kit::px(100.0), gpui_kit::px(180.0)),
            size: gpui_kit::size(gpui_kit::px(1000.0), gpui_kit::px(700.0)),
        };
        let global = local_bounds_to_global(
            local,
            NSRect::new(NSPoint::new(1440.0, 0.0), NSSize::new(1920.0, 1080.0)),
            900.0,
        );
        assert_eq!(global, DisplayRect { x: 1540.0, y: 0.0, width: 1000.0, height: 700.0 });

        // Restoring that saved maximized window keeps the pre-zoom size it had on that display.
        let saved = RestoredWindowBounds { x: global.x, y: global.y, width: global.width, height: global.height, maximized: true };
        let (wb, disp) = clamp_bounds_to_displays(saved, &[primary, secondary], [1200.0, 800.0]);
        assert_eq!(disp, Some(secondary_id));
        match wb {
            WindowBounds::Maximized(b) => {
                assert_eq!(f32::from(b.origin.x), 100.0);
                assert_eq!(f32::from(b.origin.y), 180.0);
                assert_eq!(f32::from(b.size.width), 1000.0);
                assert_eq!(f32::from(b.size.height), 700.0);
            }
            other => panic!("expected Maximized, got {other:?}"),
        }

        // A saved maximized window larger than the work area would otherwise open at the full
        // visible area; it opens at the centered default size so `zoom()` has a frame to return to.
        let (wb, _) = clamp_bounds_to_displays(
            RestoredWindowBounds { x: 1540.0, y: 0.0, width: 3000.0, height: 2000.0, maximized: true },
            &[primary, secondary],
            [1200.0, 800.0],
        );
        match wb {
            WindowBounds::Maximized(b) => {
                assert_eq!(f32::from(b.size.width), 1200.0);
                assert_eq!(f32::from(b.size.height), 800.0);
                assert!(f32::from(b.size.width) < secondary.visible.width);
            }
            other => panic!("expected Maximized, got {other:?}"),
        }
    }

    #[test]
    fn gpui_fast_macos_per_window_hooks_cursor_and_internal_drag_classification() {
        use objc2::runtime::{ClassBuilder, Sel};
        use objc2::sel;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        unsafe extern "C" {
            fn gpui_macos_has_external_drag_hooks_for_window(window: *mut AnyObject) -> bool;
            fn gpui_macos_clear_external_drag_hooks_for_window(
                window: *mut AnyObject,
                ctx: *mut std::ffi::c_void,
            );
            fn gpui_macos_custom_cursor_for_window(window: *mut AnyObject) -> *mut AnyObject;
            fn gpui_macos_clear_custom_cursors() -> usize;
            fn gpui_macos_is_internal_drag(
                window: *mut AnyObject,
                dragging_info: *mut AnyObject,
            ) -> bool;
        }

        extern "C" fn mock_dragging_source(info: &AnyObject, _: Sel) -> *mut AnyObject {
            unsafe {
                *info
                    .class()
                    .instance_variable(c"mirefTestSource")
                    .expect("mirefTestSource ivar")
                    .load::<*mut AnyObject>(info)
            }
        }

        extern "C" fn mock_is_kind_of_class(
            proxy: &AnyObject,
            _: Sel,
            cls: *const AnyClass,
        ) -> Bool {
            unsafe {
                let target = *proxy
                    .class()
                    .instance_variable(c"mirefPretendClass")
                    .expect("mirefPretendClass ivar")
                    .load::<*const AnyClass>(proxy);
                Bool::new(!target.is_null() && std::ptr::eq(cls, target))
            }
        }

        // 1. Per-window DragHookGuard isolation in the linked gpui-fast-macos crate; the install/drop
        //    halves are covered by `drag::tests::dropping_one_window_drag_guard_leaves_sibling_...`.
        let win_a_obj: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
        let win_b_obj: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
        let win_a_ptr = Retained::as_ptr(&win_a_obj).cast_mut();
        let win_b_ptr = Retained::as_ptr(&win_b_obj).cast_mut();

        // A replaced guard's stale clear must not wipe the newer registration for the same window.
        let guard_a2 = DragHookGuard::install_for_window_key(
            win_a_ptr as usize,
            Arc::new(AtomicBool::new(true)),
            |_| {},
        );
        unsafe {
            gpui_macos_clear_external_drag_hooks_for_window(
                win_a_ptr,
                std::ptr::without_provenance_mut::<std::ffi::c_void>(0xDEAD_BEEF),
            );
            assert!(
                gpui_macos_has_external_drag_hooks_for_window(win_a_ptr),
                "a stale ctx must not clear the newer window's hooks"
            );
        }
        drop(guard_a2);
        unsafe {
            assert!(!gpui_macos_has_external_drag_hooks_for_window(win_a_ptr));
        }

        // 2. Per-window CUSTOM_CURSOR isolation in the linked gpui-fast-macos crate.
        let cursor_a = 0xC001usize as *mut AnyObject;
        let cursor_b = 0xC002usize as *mut AnyObject;
        unsafe {
            gpui_macos_set_custom_cursor_for_window(win_a_ptr, cursor_a);
            gpui_macos_set_custom_cursor_for_window(win_b_ptr, cursor_b);
            assert_eq!(gpui_macos_custom_cursor_for_window(win_a_ptr), cursor_a);
            assert_eq!(gpui_macos_custom_cursor_for_window(win_b_ptr), cursor_b);

            // Clearing Window A's cursor leaves Window B's cursor intact.
            gpui_macos_set_custom_cursor_for_window(win_a_ptr, std::ptr::null_mut());
            assert!(gpui_macos_custom_cursor_for_window(win_a_ptr).is_null());
            assert_eq!(gpui_macos_custom_cursor_for_window(win_b_ptr), cursor_b);

            gpui_macos_set_custom_cursor_for_window(win_b_ptr, std::ptr::null_mut());
            assert!(gpui_macos_custom_cursor_for_window(win_b_ptr).is_null());

            // Legacy `gpui_macos_set_custom_cursor(None)` while no GPUI window is key/main drains
            // every window's cursor, so a stale rotate cursor cannot reappear when a window is
            // refocused with the pointer over its chrome.
            gpui_macos_set_custom_cursor_for_window(win_a_ptr, cursor_a);
            gpui_macos_set_custom_cursor_for_window(win_b_ptr, cursor_b);
            assert_eq!(gpui_macos_clear_custom_cursors(), 2);
            assert!(gpui_macos_custom_cursor_for_window(win_a_ptr).is_null());
            assert!(gpui_macos_custom_cursor_for_window(win_b_ptr).is_null());
        }

        // 3. Cross-window GPUI drag classification (Window A -> Window B is internal; OS/external is not).
        unsafe {
            let gpui_win_cls = AnyClass::get(c"GPUIWindow").expect("GPUIWindow registered by ctor");
            let gpui_panel_cls = AnyClass::get(c"GPUIPanel").expect("GPUIPanel registered by ctor");

            let info_cls = AnyClass::get(c"MiRefTestDraggingInfo").unwrap_or_else(|| {
                let mut b = ClassBuilder::new(c"MiRefTestDraggingInfo", class!(NSObject)).unwrap();
                b.add_ivar::<*mut AnyObject>(c"mirefTestSource");
                b.add_method(
                    sel!(draggingSource),
                    mock_dragging_source as extern "C" fn(_, Sel) -> *mut AnyObject,
                );
                b.register()
            });
            let proxy_cls = AnyClass::get(c"MiRefTestWindowProxy").unwrap_or_else(|| {
                let mut b = ClassBuilder::new(c"MiRefTestWindowProxy", class!(NSObject)).unwrap();
                b.add_ivar::<*const AnyClass>(c"mirefPretendClass");
                b.add_method(
                    sel!(isKindOfClass:),
                    mock_is_kind_of_class as extern "C" fn(_, Sel, *const AnyClass) -> Bool,
                );
                b.register()
            });

            let info: Retained<AnyObject> = msg_send![info_cls, new];
            let source_slot = info
                .class()
                .instance_variable(c"mirefTestSource")
                .unwrap()
                .load_ptr::<*mut AnyObject>(&info);
            let info_ptr = Retained::as_ptr(&info).cast_mut();

            let proxy_win_a: Retained<AnyObject> = msg_send![proxy_cls, new];
            proxy_win_a
                .class()
                .instance_variable(c"mirefPretendClass")
                .unwrap()
                .load_ptr::<*const AnyClass>(&proxy_win_a)
                .write(gpui_win_cls as *const AnyClass);

            let proxy_panel_a: Retained<AnyObject> = msg_send![proxy_cls, new];
            proxy_panel_a
                .class()
                .instance_variable(c"mirefPretendClass")
                .unwrap()
                .load_ptr::<*const AnyClass>(&proxy_panel_a)
                .write(gpui_panel_cls as *const AnyClass);

            // External OS drag (draggingSource == nil) -> external.
            source_slot.write(std::ptr::null_mut());
            assert!(!gpui_macos_is_internal_drag(win_b_ptr, info_ptr));

            // Arbitrary non-GPUI object -> external.
            source_slot.write(win_a_ptr);
            assert!(!gpui_macos_is_internal_drag(win_b_ptr, info_ptr));

            // Same window -> internal.
            source_slot.write(win_b_ptr);
            assert!(gpui_macos_is_internal_drag(win_b_ptr, info_ptr));

            // Different in-process GPUIWindow (Window A -> Window B) -> internal!
            source_slot.write(Retained::as_ptr(&proxy_win_a).cast_mut());
            assert!(gpui_macos_is_internal_drag(win_b_ptr, info_ptr));

            // Different in-process GPUIPanel -> Window B -> internal!
            source_slot.write(Retained::as_ptr(&proxy_panel_a).cast_mut());
            assert!(gpui_macos_is_internal_drag(win_b_ptr, info_ptr));
        }
    }

    #[test]
    fn macos_window_style_mask_and_shadow_respect_fullscreen_and_lock() {
        let titled = DEFAULT_TITLED_STYLE_MASK | NS_WINDOW_STYLE_MASK_RESIZABLE;
        assert_eq!(macos_target_style_mask(titled, None, true, false, false), NS_WINDOW_STYLE_MASK_RESIZABLE);
        assert_eq!(macos_target_style_mask(titled, None, true, true, false), NS_WINDOW_STYLE_MASK_BORDERLESS);
        assert_eq!(
            macos_target_style_mask(NS_WINDOW_STYLE_MASK_RESIZABLE, Some(DEFAULT_TITLED_STYLE_MASK), false, false, false),
            titled
        );
        assert_eq!(
            macos_target_style_mask(NS_WINDOW_STYLE_MASK_BORDERLESS, Some(DEFAULT_TITLED_STYLE_MASK), false, true, false),
            DEFAULT_TITLED_STYLE_MASK
        );
        let fullscreen_mask = titled | NS_WINDOW_STYLE_MASK_FULL_SCREEN;
        assert_eq!(macos_target_style_mask(fullscreen_mask, None, true, false, true), fullscreen_mask);

        assert!(macos_has_shadow(false, false));
        assert!(!macos_has_shadow(true, false));
        assert!(!macos_has_shadow(false, true));
        assert!(!macos_has_shadow(true, true));

        use super::super::ResizeEdge as E;
        assert_eq!(hit_test_square_resize_edge([800, 600], [3, 300], 10), Some(E::Left));
        assert_eq!(hit_test_square_resize_edge([800, 600], [795, 595], 10), Some(E::BottomRight));
        // Top edge caps at 8 pt so tab strip / traffic lights remain clickable.
        assert_eq!(hit_test_square_resize_edge([800, 600], [200, 4], 10), Some(E::Top));
        assert_eq!(hit_test_square_resize_edge([800, 600], [200, 8], 10), None);
        // A wide border never covers the Close dot (starts at x = LIGHTS_X = 13, y 13.5..25.5).
        assert_eq!(hit_test_square_resize_edge([800, 600], [14, 20], 24), None);
        assert_eq!(hit_test_square_resize_edge([800, 600], [12, 300], 24), Some(E::Left));
        // Corners reach 24 pt along both edges, but only inside the edge bands.
        assert_eq!(hit_test_square_resize_edge([800, 600], [20, 3], 10), Some(E::TopLeft));
        assert_eq!(hit_test_square_resize_edge([800, 600], [3, 20], 10), Some(E::TopLeft));
        assert_eq!(hit_test_square_resize_edge([800, 600], [780, 3], 10), Some(E::TopRight));
        assert_eq!(hit_test_square_resize_edge([800, 600], [797, 580], 10), Some(E::BottomRight));
        assert_eq!(hit_test_square_resize_edge([800, 600], [20, 595], 10), Some(E::BottomLeft));
        assert_eq!(hit_test_square_resize_edge([800, 600], [780, 580], 10), None);
        assert_eq!(hit_test_square_resize_edge([800, 600], [30, 595], 10), Some(E::Bottom));

        let start = [100.0, 200.0, 800.0, 600.0];
        let min = [720.0, 480.0];
        // Dragging Left edge right past min width clamps at 720 and keeps right edge at 900.
        assert_eq!(resize_appkit_frame_for_edge(start, E::Left, 200.0, 0.0, min), [180.0, 200.0, 720.0, 600.0]);
        // Dragging Bottom edge down (-50 in AppKit +y up) grows height to 650 and anchors top at 800.
        assert_eq!(resize_appkit_frame_for_edge(start, E::Bottom, 0.0, -50.0, min), [100.0, 150.0, 800.0, 650.0]);
        // Dragging TopRight corner outward (+30, +40) grows width and height while anchoring (100, 200).
        assert_eq!(resize_appkit_frame_for_edge(start, E::TopRight, 30.0, 40.0, min), [100.0, 200.0, 830.0, 640.0]);
    }

    #[test]
    fn only_a_screen_filling_window_counts_as_maximized() {
        let work = [0.0, 0.0, 1728.0, 1084.0];
        assert!(super::frame_fills(work, work));
        // "Fill" with tiled-window margins, and the window after it was made small again: neither
        // may be locked by `lockWindowMaximized`.
        assert!(!super::frame_fills([6.0, 2.0, 1715.0, 1075.0], work));
        assert!(!super::frame_fills([206.0, 77.0, 1264.0, 776.0], work));
    }

    #[test]
    fn appkit_does_not_put_back_a_remembered_size_on_another_display() {
        super::keep_size_across_displays();
        let key = NSString::from_str("NSScreenLayoutAdjustOnWindowMove");
        let (value, on): (*mut AnyObject, Bool) = unsafe {
            let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
            (msg_send![defaults, objectForKey: &*key], msg_send![defaults, boolForKey: &*key])
        };
        assert!(!value.is_null() && !on.as_bool());
    }

    #[test]
    fn macos_content_screen_origin_uses_content_view_not_titlebar_inset() {
        use objc2::runtime::{AnyClass, ClassBuilder, Sel};
        use objc2::sel;

        extern "C" fn mock_bounds(this: &AnyObject, _cmd: Sel) -> NSRect {
            unsafe { *this.class().instance_variable(c"mirefBounds").unwrap().load_ptr::<NSRect>(this) }
        }
        extern "C" fn mock_convert_to_view(
            this: &AnyObject,
            _cmd: Sel,
            rect: NSRect,
            to_view: *const AnyObject,
        ) -> NSRect {
            assert!(to_view.is_null(), "expected toView:nil for window base coordinates");
            let offset = unsafe {
                *this.class().instance_variable(c"mirefWinOffset").unwrap().load_ptr::<NSPoint>(this)
            };
            NSRect::new(
                NSPoint::new(rect.origin.x + offset.x, rect.origin.y + offset.y),
                rect.size,
            )
        }
        extern "C" fn mock_convert_to_screen(this: &AnyObject, _cmd: Sel, rect: NSRect) -> NSRect {
            let origin = unsafe {
                *this.class().instance_variable(c"mirefWinOrigin").unwrap().load_ptr::<NSPoint>(this)
            };
            NSRect::new(
                NSPoint::new(rect.origin.x + origin.x, rect.origin.y + origin.y),
                rect.size,
            )
        }

        unsafe {
            let view_cls = AnyClass::get(c"MiRefTestContentView").unwrap_or_else(|| {
                let mut b = ClassBuilder::new(c"MiRefTestContentView", class!(NSObject)).unwrap();
                b.add_ivar::<NSRect>(c"mirefBounds");
                b.add_ivar::<NSPoint>(c"mirefWinOffset");
                b.add_method(sel!(bounds), mock_bounds as extern "C" fn(_, Sel) -> NSRect);
                b.add_method(
                    sel!(convertRect:toView:),
                    mock_convert_to_view as extern "C" fn(_, Sel, NSRect, *const AnyObject) -> NSRect,
                );
                b.register()
            });
            let win_cls = AnyClass::get(c"MiRefTestScreenWindow").unwrap_or_else(|| {
                let mut b = ClassBuilder::new(c"MiRefTestScreenWindow", class!(NSObject)).unwrap();
                b.add_ivar::<NSPoint>(c"mirefWinOrigin");
                b.add_method(
                    sel!(convertRectToScreen:),
                    mock_convert_to_screen as extern "C" fn(_, Sel, NSRect) -> NSRect,
                );
                b.register()
            });

            let view: Retained<AnyObject> = msg_send![view_cls, new];
            let win: Retained<AnyObject> = msg_send![win_cls, new];
            let bounds_slot = view.class().instance_variable(c"mirefBounds").unwrap().load_ptr::<NSRect>(&view);
            let offset_slot = view.class().instance_variable(c"mirefWinOffset").unwrap().load_ptr::<NSPoint>(&view);
            let origin_slot = win.class().instance_variable(c"mirefWinOrigin").unwrap().load_ptr::<NSPoint>(&win);

            let primary_h = 900.0;
            // Window at AppKit (100, 200) size 800x600 => top edge is y=800 => global top-left y=100.
            origin_slot.write(NSPoint::new(100.0, 200.0));
            offset_slot.write(NSPoint::new(0.0, 0.0));

            // 1. FullSizeContentView window: content view spans the full 600 pt height (including the
            // 28 pt transparent titlebar), so origin must be [100, 100], NOT [100, 128].
            bounds_slot.write(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0)));
            assert_eq!(ns_view_screen_origin(&view, &win, primary_h), Some([100.0, 100.0]));

            // 2. Non-FullSizeContentView titled window: content view is 572 pt tall => origin [100, 128].
            bounds_slot.write(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 572.0)));
            assert_eq!(ns_view_screen_origin(&view, &win, primary_h), Some([100.0, 128.0]));

            // 3. Inset subview: convertRect:toView:nil offset (10, 20) reflects directly in screen origin.
            bounds_slot.write(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(780.0, 550.0)));
            offset_slot.write(NSPoint::new(10.0, 20.0));
            // Screen rect: x = 110, y_bottom = 220, h = 550 => top = 770 => global y = 900 - 770 = 130.
            assert_eq!(ns_view_screen_origin(&view, &win, primary_h), Some([110.0, 130.0]));
        }
    }

    #[test]
    fn macos_style_reconcile_reasserts_titled_chrome_only_outside_transitions() {
        // Rounded window resting in windowed mode: titlebar stays transparent, title hidden.
        assert!(macos_syncs_titled_chrome(false, false, false));
        // Square windows have no titled chrome to restore and no title to hide.
        assert!(!macos_syncs_titled_chrome(true, false, false));
        // A transition keeps its temporary Titled mask; the end-of-transition reconcile re-runs this.
        assert!(!macos_syncs_titled_chrome(false, true, false));
        assert!(!macos_syncs_titled_chrome(false, false, true));
        assert!(!macos_syncs_titled_chrome(false, true, true));
    }

    #[test]
    fn macos_style_reconcile_refocuses_gpui_view_not_content_view() {
        use objc2::runtime::{AnyClass, ClassBuilder, Sel};
        use objc2::sel;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static FOCUSED: AtomicUsize = AtomicUsize::new(0);
        static CONTENT_VIEW: AtomicUsize = AtomicUsize::new(0);

        extern "C" fn mock_no(_this: &AnyObject, _cmd: Sel) -> Bool {
            Bool::NO
        }
        extern "C" fn mock_resizable(_this: &AnyObject, _cmd: Sel) -> usize {
            NS_WINDOW_STYLE_MASK_RESIZABLE
        }
        extern "C" fn mock_frame(_this: &AnyObject, _cmd: Sel) -> NSRect {
            NSRect::new(NSPoint::new(0., 0.), NSSize::new(800., 600.))
        }
        extern "C" fn mock_void(_this: &AnyObject, _cmd: Sel) {}
        extern "C" fn mock_void_flag(_this: &AnyObject, _cmd: Sel, _flag: Bool) {}
        extern "C" fn mock_void_mask(_this: &AnyObject, _cmd: Sel, _mask: usize) {}
        extern "C" fn mock_void_title_visibility(_this: &AnyObject, _cmd: Sel, _visibility: isize) {}
        extern "C" fn mock_void_sender(_this: &AnyObject, _cmd: Sel, _sender: *mut AnyObject) {}
        extern "C" fn mock_null_layer(_this: &AnyObject, _cmd: Sel) -> *mut AnyObject {
            std::ptr::null_mut()
        }
        extern "C" fn mock_content_view(_this: &AnyObject, _cmd: Sel) -> *mut AnyObject {
            CONTENT_VIEW.load(Ordering::Relaxed) as *mut AnyObject
        }
        extern "C" fn mock_make_first_responder(
            _this: &AnyObject,
            _cmd: Sel,
            view: *mut AnyObject,
        ) -> Bool {
            FOCUSED.store(view as usize, Ordering::Relaxed);
            Bool::YES
        }

        unsafe {
            let cls = AnyClass::get(c"MiRefTestStyleReconcileObject").unwrap_or_else(|| {
                let mut b =
                    ClassBuilder::new(c"MiRefTestStyleReconcileObject", class!(NSObject)).unwrap();
                b.add_method(sel!(isMiniaturized), mock_no as extern "C" fn(_, Sel) -> Bool);
                b.add_method(sel!(isKeyWindow), mock_no as extern "C" fn(_, Sel) -> Bool);
                b.add_method(sel!(isMainWindow), mock_no as extern "C" fn(_, Sel) -> Bool);
                b.add_method(sel!(styleMask), mock_resizable as extern "C" fn(_, Sel) -> usize);
                b.add_method(sel!(frame), mock_frame as extern "C" fn(_, Sel) -> NSRect);
                b.add_method(
                    sel!(contentView),
                    mock_content_view as extern "C" fn(_, Sel) -> *mut AnyObject,
                );
                b.add_method(
                    sel!(layer),
                    mock_null_layer as extern "C" fn(_, Sel) -> *mut AnyObject,
                );
                b.add_method(
                    sel!(makeFirstResponder:),
                    mock_make_first_responder as extern "C" fn(_, Sel, *mut AnyObject) -> Bool,
                );
                b.add_method(
                    sel!(makeKeyAndOrderFront:),
                    mock_void_sender as extern "C" fn(_, Sel, *mut AnyObject),
                );
                b.add_method(sel!(makeMainWindow), mock_void as extern "C" fn(_, Sel));
                b.add_method(sel!(setStyleMask:), mock_void_mask as extern "C" fn(_, Sel, usize));
                b.add_method(sel!(setMovable:), mock_void_flag as extern "C" fn(_, Sel, Bool));
                b.add_method(sel!(setHasShadow:), mock_void_flag as extern "C" fn(_, Sel, Bool));
                b.add_method(
                    sel!(setTitlebarAppearsTransparent:),
                    mock_void_flag as extern "C" fn(_, Sel, Bool),
                );
                b.add_method(
                    sel!(setTitleVisibility:),
                    mock_void_title_visibility as extern "C" fn(_, Sel, isize),
                );
                b.add_method(sel!(invalidateShadow), mock_void as extern "C" fn(_, Sel));
                b.register()
            });

            let window: Retained<AnyObject> = msg_send![cls, new];
            let native_view: Retained<AnyObject> = msg_send![cls, new];
            let content: Retained<AnyObject> = msg_send![cls, new];
            CONTENT_VIEW.store(Retained::as_ptr(&content) as usize, Ordering::Relaxed);
            FOCUSED.store(0, Ordering::Relaxed);

            // Rounded window (not in `SQUARE_WINDOWS`) whose mask differs from the target, so the
            // reconcile changes `styleMask` and has to hand focus back to the GPUI view.
            on_gpui_window_style_reconcile(
                Retained::as_ptr(&window) as *mut AnyObject,
                Retained::as_ptr(&native_view) as *mut AnyObject,
            );

            assert_eq!(
                FOCUSED.load(Ordering::Relaxed),
                Retained::as_ptr(&native_view) as usize,
                "reconcile must restore first responder to the GPUI view, not [ns_window contentView]"
            );
        }
    }

    #[test]
    fn macos_pasteboard_writes_private_uti_without_plain_text_for_images_and_roundtrips() {
        unsafe fn obj_types(obj: *mut AnyObject) -> Vec<String> {
            let arr: *mut NSArray<NSString> = unsafe { msg_send![obj, types] };
            unsafe { arr.as_ref() }
                .map(|a| a.iter().map(|s| s.to_string()).collect())
                .unwrap_or_default()
        }

        unsafe {
            let png = b"\x89PNG\r\n\x1a\nfake-png";
            let jpg = b"\xff\xd8\xff\xe0fake-jpg";
            let img_payload = "miref-items:v2:{\"items\":[{\"kind\":\"image\",\"text\":\"\"}]}";
            let note_payload = "miref-items:v2:{\"items\":[{\"kind\":\"note\",\"text\":\"Hello\"}]}";
            let plain_type = NSString::from_str("public.utf8-plain-text");

            // 1. Rich copy of image/group: private UTI + public.png, NO public.utf8-plain-text.
            let plan = super::super::plan_rich_clipboard(img_payload, Some(png));
            let item = build_rich_pasteboard_item(&plan);
            let ptr = Retained::as_ptr(&item).cast_mut();
            let types = obj_types(ptr);
            assert!(types.iter().any(|t| t == MIREF_ITEMS_UTI), "missing private UTI: {types:?}");
            assert!(types.iter().any(|t| t == "public.png"), "missing PNG: {types:?}");
            assert!(
                !types.iter().any(|t| t == "public.utf8-plain-text" || t == "NSStringPboardType"),
                "image copy must not expose plain text: {types:?}"
            );
            let read = drag::extract_pasteboard_item(ptr);
            assert_eq!(read.text.as_deref(), Some(img_payload));
            assert!(read.images.is_empty(), "private payload skips preview PNG");

            // 2. Single-image exact copy (JPEG + compat PNG): private UTI + public.jpeg + public.png, NO plain text.
            let img_plan = super::super::plan_image_clipboard(img_payload, "image/jpeg", jpg, Some(png));
            let item = build_image_pasteboard_item(&img_plan);
            let ptr = Retained::as_ptr(&item).cast_mut();
            let types = obj_types(ptr);
            assert!(types.iter().any(|t| t == MIREF_ITEMS_UTI), "{types:?}");
            assert!(types.iter().any(|t| t == "public.jpeg"), "{types:?}");
            assert!(types.iter().any(|t| t == "public.png"), "{types:?}");
            assert!(!types.iter().any(|t| t == "public.utf8-plain-text"), "{types:?}");
            let read = drag::extract_pasteboard_item(ptr);
            assert_eq!(read.text.as_deref(), Some(img_payload));

            // 3. Ungrouped note copy: private UTI + human-readable plain text ("Hello", NOT JSON) + public.png;
            // reading back inside MiRef still recovers the real items payload, not "Hello".
            let note_plan = super::super::plan_rich_clipboard(note_payload, Some(png));
            let item = build_rich_pasteboard_item(&note_plan);
            let ptr = Retained::as_ptr(&item).cast_mut();
            let types = obj_types(ptr);
            assert!(types.iter().any(|t| t == MIREF_ITEMS_UTI), "{types:?}");
            assert!(types.iter().any(|t| t == "public.utf8-plain-text"), "{types:?}");
            let plain_ns: *mut NSString = msg_send![&*item, stringForType: &*plain_type];
            assert_eq!(plain_ns.as_ref().map(|s| s.to_string()).as_deref(), Some("Hello"));
            let read = drag::extract_pasteboard_item(ptr);
            assert_eq!(read.text.as_deref(), Some(note_payload));

            // 4. Legacy clipboard with miref-items:v2: in public.utf8-plain-text still reads back.
            let legacy_item: Retained<AnyObject> = msg_send![class!(NSPasteboardItem), new];
            let legacy_val = NSString::from_str(img_payload);
            let _: Bool = msg_send![&*legacy_item, setString: &*legacy_val, forType: &*plain_type];
            let read = drag::extract_pasteboard_item(Retained::as_ptr(&legacy_item).cast_mut());
            assert_eq!(read.text.as_deref(), Some(img_payload));

            // 5. Genuine plain text stays plain text.
            let text_item: Retained<AnyObject> = msg_send![class!(NSPasteboardItem), new];
            let hex_val = NSString::from_str("#ff00aa");
            let _: Bool = msg_send![&*text_item, setString: &*hex_val, forType: &*plain_type];
            let read = drag::extract_pasteboard_item(Retained::as_ptr(&text_item).cast_mut());
            assert_eq!(read.text.as_deref(), Some("#ff00aa"));

            // 6. Full NSPasteboard round-trip when the pasteboard server is reachable (outside strict sandboxes).
            let pb: *mut AnyObject = msg_send![class!(NSPasteboard), pasteboardWithUniqueName];
            if !pb.is_null() {
                write_rich_to_pasteboard(pb, &plan);
                let pb_types = obj_types(pb);
                assert!(pb_types.iter().any(|t| t == MIREF_ITEMS_UTI), "{pb_types:?}");
                assert!(pb_types.iter().any(|t| t == "public.png"), "{pb_types:?}");
                assert!(!pb_types.iter().any(|t| t == "public.utf8-plain-text"), "{pb_types:?}");
                let snap = drag::extract_pasteboard_sync(pb);
                assert_eq!(snap.items.len(), 1);
                assert_eq!(snap.items[0].text.as_deref(), Some(img_payload));
                assert!(snap.items[0].images.is_empty());
                let _: () = msg_send![pb, releaseGlobally];
            }
        }
    }
}
