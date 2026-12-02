//! macOS window stacking levels beyond Normal/Top: "Always on bottom" and per-window
//! "Always on top of…" (`#99`) via `CGWindowListCopyWindowInfo` + `NSWindow.orderWindow:relativeTo:`.
//! Main-thread only. Per-window state is keyed by the `NSWindow` pointer like the click-through manager.
//!
//! Never calls `CGWindowListCreateImage` here so macOS never prompts for Screen Recording just to
//! list or follow another application's window.
use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{class, msg_send};
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSRunningApplication, NSWindow, NSWindowLevel,
    NSWindowOrderingMode, NSWorkspace, NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol, NSRect, NSString};
use ref_core::modes::{AppWindow, WindowLevel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::NonNull;

const CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const CG_NULL_WINDOW_ID: u32 = 0;
const CF_NUMBER_SINT64_TYPE: isize = 4;
const CF_NUMBER_FLOAT64_TYPE: isize = 6;
/// Minimum regular window extent (points) to exclude hidden helper/1×1 sentinel windows.
const MIN_WINDOW_DIM: f64 = 32.0;
/// Active poll interval while following a target window on the same Space (plan §2.2).
const FOLLOW_POLL_SECS: f64 = 0.25;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGWindowNumber: *const c_void;
    static kCGWindowOwnerPID: *const c_void;
    static kCGWindowOwnerName: *const c_void;
    static kCGWindowName: *const c_void;
    static kCGWindowLayer: *const c_void;
    static kCGWindowBounds: *const c_void;
    static kCGWindowAlpha: *const c_void;
    static kCGWindowIsOnscreen: *const c_void;

    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *const c_void;
    fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut NSRect) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, idx: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(number: *const c_void, kind: isize, value_ptr: *mut c_void) -> bool;
    fn CFStringGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(boolean: *const c_void) -> bool;
}

struct CfOwned(*const c_void);

impl CfOwned {
    fn new(ptr: *const c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a non-null owned CF reference returned by a Copy/Create API.
        unsafe { CFRelease(self.0) };
    }
}

/// One on-screen window entry parsed from `CGWindowListCopyWindowInfo`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RawCgWindow {
    pub number: u32,
    pub owner_pid: i32,
    pub owner_name: Option<String>,
    pub title: Option<String>,
    pub layer: i32,
    pub width: f64,
    pub height: f64,
    pub alpha: f64,
    pub onscreen: bool,
}

/// The static AppKit level for a mode. `AboveApp` stays at `NSNormalWindowLevel` and uses
/// `orderWindow(NSWindowAbove, relativeTo: target)` so other frontmost apps can still cover both.
pub(super) fn static_level(level: WindowLevel) -> NSWindowLevel {
    match level {
        WindowLevel::Top => objc2_app_kit::NSFloatingWindowLevel,
        WindowLevel::Bottom => objc2_app_kit::NSNormalWindowLevel - 1,
        WindowLevel::Normal | WindowLevel::AboveApp(_) => objc2_app_kit::NSNormalWindowLevel,
    }
}

/// Filter `CGWindowListCopyWindowInfo` entries into selectable regular windows on the current Space:
/// `id = kCGWindowNumber`, `label = "<OwnerName> — <Title or W×H>"`, preserving front-to-back order.
pub(super) fn filter_cg_windows(raw: Vec<RawCgWindow>, own_pid: i32) -> Vec<AppWindow> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for w in raw {
        if w.number == 0
            || w.owner_pid <= 0
            || w.owner_pid == own_pid
            || w.layer != 0
            || !w.onscreen
            || !w.alpha.is_finite()
            || w.alpha <= 0.0
            || !w.width.is_finite()
            || !w.height.is_finite()
            || w.width < MIN_WINDOW_DIM
            || w.height < MIN_WINDOW_DIM
            || !seen.insert(w.number)
        {
            continue;
        }
        let Some(owner) = w.owner_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let suffix = match w.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(title) => title.to_owned(),
            None => format!("{}×{}", w.width.round() as i64, w.height.round() as i64),
        };
        out.push(AppWindow {
            id: u64::from(w.number),
            label: format!("{owner} — {suffix}"),
        });
    }
    out
}

/// Decide whether MiRef's window (`own_window_number`) needs `orderWindow(Above, relativeTo: target)`
/// given the front-to-back on-screen `CGWindowListCopyWindowInfo` snapshot on the current Space.
///
/// - Target not on screen (closed, minimized, or on another Space): `false`.
/// - MiRef itself not on screen: `false`.
/// - MiRef is behind `target`: `true` (raise directly above `target`).
/// - MiRef is already immediately above `target`: `false` (no redundant AppKit call).
/// - Other windows sit between MiRef and `target`: `false` while MiRef is key (user is interacting
///   with MiRef), `true` once another app takes focus so MiRef tucks right above `target` instead
///   of floating above unrelated apps.
pub(super) fn needs_reorder(
    own_window_number: i64,
    target: u64,
    own_is_key: bool,
    onscreen_windows: &[RawCgWindow],
) -> bool {
    if own_window_number <= 0 || target == 0 || target > u64::from(u32::MAX) {
        return false;
    }
    let own_num = own_window_number as u32;
    let target_num = target as u32;
    let mut own_idx = None;
    let mut target_idx = None;
    let mut normal_pos = 0usize;
    for w in onscreen_windows {
        if w.layer != 0 || !w.onscreen {
            continue;
        }
        if w.number == own_num && own_idx.is_none() {
            own_idx = Some(normal_pos);
        }
        if w.number == target_num && target_idx.is_none() {
            target_idx = Some(normal_pos);
        }
        normal_pos += 1;
    }
    let (Some(own_i), Some(target_i)) = (own_idx, target_idx) else {
        return false;
    };
    if own_i > target_i {
        return true;
    }
    if own_i + 1 == target_i {
        return false;
    }
    !own_is_key
}

/// Fallback when `CGWindowListCopyWindowInfo` returns no regular windows: keep regular (Dock) apps
/// other than MiRef, sorted by label. Entries are `(pid, regular, name)`.
pub(super) fn filter_apps(apps: Vec<(i32, bool, Option<String>)>, own_pid: i32) -> Vec<AppWindow> {
    let mut out: Vec<AppWindow> = apps
        .into_iter()
        .filter(|(pid, regular, _)| *regular && *pid != own_pid && *pid > 0)
        .filter_map(|(pid, _, name)| {
            let label = name?.trim().to_string();
            (!label.is_empty()).then_some(AppWindow { id: pid as u64, label })
        })
        .collect();
    out.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()).then(a.id.cmp(&b.id)));
    out
}

unsafe fn dict_i64(dict: *const c_void, key: *const c_void) -> Option<i64> {
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out = 0i64;
    unsafe { CFNumberGetValue(val, CF_NUMBER_SINT64_TYPE, (&mut out as *mut i64).cast()) }
        .then_some(out)
}

unsafe fn dict_f64(dict: *const c_void, key: *const c_void) -> Option<f64> {
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out = 0.0f64;
    unsafe { CFNumberGetValue(val, CF_NUMBER_FLOAT64_TYPE, (&mut out as *mut f64).cast()) }
        .then_some(out)
}

unsafe fn dict_bool(dict: *const c_void, key: *const c_void) -> Option<bool> {
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() {
        return None;
    }
    let tid = unsafe { CFGetTypeID(val) };
    if tid == unsafe { CFBooleanGetTypeID() } {
        return Some(unsafe { CFBooleanGetValue(val) });
    }
    if tid == unsafe { CFNumberGetTypeID() } {
        let mut out = 0i64;
        if unsafe { CFNumberGetValue(val, CF_NUMBER_SINT64_TYPE, (&mut out as *mut i64).cast()) } {
            return Some(out != 0);
        }
    }
    None
}

unsafe fn dict_string(dict: *const c_void, key: *const c_void) -> Option<String> {
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFStringGetTypeID() } {
        return None;
    }
    // SAFETY: CFString is toll-free bridged to NSString; `val` is borrowed for the lifetime of `dict`.
    let ns = unsafe { &*(val as *const NSString) };
    Some(ns.to_string())
}

unsafe fn dict_bounds(dict: *const c_void) -> (f64, f64) {
    let val = unsafe { CFDictionaryGetValue(dict, kCGWindowBounds) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFDictionaryGetTypeID() } {
        return (0.0, 0.0);
    }
    let mut rect = NSRect::default();
    if unsafe { CGRectMakeWithDictionaryRepresentation(val, &mut rect) } {
        (rect.size.width, rect.size.height)
    } else {
        (0.0, 0.0)
    }
}

fn copy_onscreen_cg_windows() -> Vec<RawCgWindow> {
    let opts = CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
    let Some(array) = CfOwned::new(unsafe { CGWindowListCopyWindowInfo(opts, CG_NULL_WINDOW_ID) }) else {
        return Vec::new();
    };
    let count = unsafe { CFArrayGetCount(array.0) }.max(0);
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let dict = unsafe { CFArrayGetValueAtIndex(array.0, idx) };
        if dict.is_null() || unsafe { CFGetTypeID(dict) != CFDictionaryGetTypeID() } {
            continue;
        }
        let number = unsafe { dict_i64(dict, kCGWindowNumber) }
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        let owner_pid = unsafe { dict_i64(dict, kCGWindowOwnerPID) }
            .and_then(|p| i32::try_from(p).ok())
            .unwrap_or(0);
        let layer = unsafe { dict_i64(dict, kCGWindowLayer) }
            .and_then(|l| i32::try_from(l).ok())
            .unwrap_or(-1);
        let owner_name = unsafe { dict_string(dict, kCGWindowOwnerName) };
        let title = unsafe { dict_string(dict, kCGWindowName) };
        let (width, height) = unsafe { dict_bounds(dict) };
        let alpha = unsafe { dict_f64(dict, kCGWindowAlpha) }.unwrap_or(1.0);
        let onscreen = unsafe { dict_bool(dict, kCGWindowIsOnscreen) }.unwrap_or(true);
        out.push(RawCgWindow { number, owner_pid, owner_name, title, layer, width, height, alpha, onscreen });
    }
    out
}

pub(super) fn list_app_windows() -> Vec<AppWindow> {
    let own = std::process::id() as i32;
    let cg = filter_cg_windows(copy_onscreen_cg_windows(), own);
    if !cg.is_empty() {
        return cg;
    }
    let apps = NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .map(|a: Retained<NSRunningApplication>| {
            (
                a.processIdentifier(),
                a.activationPolicy() == NSApplicationActivationPolicy::Regular && !a.isTerminated(),
                a.localizedName().map(|n| n.to_string()),
            )
        })
        .collect();
    filter_apps(apps, own)
}

struct Follow {
    target: u64,
    window: Weak<NSWindow>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    timer: Retained<AnyObject>,
}

thread_local! {
    static FOLLOWS: RefCell<HashMap<usize, Follow>> = RefCell::new(HashMap::new());
}

fn center() -> Retained<NSNotificationCenter> {
    NSWorkspace::sharedWorkspace().notificationCenter()
}

fn stop(key: usize) {
    if let Some(f) = FOLLOWS.with(|m| m.borrow_mut().remove(&key)) {
        // SAFETY: `token` came from `addObserverForName:..` on this center, `timer` is a main-thread NSTimer.
        unsafe {
            let _: () = msg_send![&*f.timer, invalidate];
            center().removeObserver(&*(Retained::as_ptr(&f.token) as *const AnyObject));
        }
    }
}

/// The window was closed (AppKit keeps it alive, so its weak ref never dies): drop its observer & timer.
pub(super) fn forget(key: usize) {
    stop(key);
}

fn sync_above_target(window: &NSWindow, target: u64) {
    if window.level() != objc2_app_kit::NSNormalWindowLevel {
        window.setLevel(objc2_app_kit::NSNormalWindowLevel);
    }
    let own_num: isize = unsafe { msg_send![window, windowNumber] };
    let onscreen = copy_onscreen_cg_windows();
    if needs_reorder(own_num as i64, target, window.isKeyWindow(), &onscreen) {
        // SAFETY: main thread, live NSWindow, `target` was verified present on the current Space.
        unsafe {
            let _: () = msg_send![window, orderWindow: NSWindowOrderingMode::Above, relativeTo: target as isize];
        }
    }
}

fn follow(ns_window: &Retained<NSWindow>, key: usize, target: u64) {
    let already = FOLLOWS.with(|m| {
        m.borrow().get(&key).is_some_and(|f| {
            f.target == target
                && f.window
                    .load()
                    .is_some_and(|w| Retained::as_ptr(&w) == Retained::as_ptr(ns_window))
        })
    });
    if already {
        sync_above_target(ns_window, target);
        return;
    }
    stop(key);
    sync_above_target(ns_window, target);
    let weak: Weak<NSWindow> = Weak::from_retained(ns_window);

    let obs_weak = weak.clone();
    let obs_block = RcBlock::new(move |_note: NonNull<NSNotification>| {
        let Some(window) = obs_weak.load() else {
            stop(key);
            return;
        };
        sync_above_target(&window, target);
    });
    // SAFETY: observer is removed in `stop`; the block runs on the main thread (workspace posts there).
    let token = unsafe {
        center().addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
            None,
            &obs_block,
        )
    };

    let timer_weak = weak.clone();
    let timer_block = RcBlock::new(move |_timer: NonNull<AnyObject>| {
        let Some(window) = timer_weak.load() else {
            stop(key);
            return;
        };
        sync_above_target(&window, target);
    });
    // SAFETY: scheduled on the main run loop; invalidated in `stop` / `forget`.
    let timer: Retained<AnyObject> = unsafe {
        msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: FOLLOW_POLL_SECS,
            repeats: Bool::YES,
            block: &*timer_block,
        ]
    };

    FOLLOWS.with(|m| m.borrow_mut().insert(key, Follow { target, window: weak, token, timer }));
}

/// Applies `level` to `ns_window`, installing or removing the activation observer + poll timer.
pub(super) fn apply(ns_window: &Retained<NSWindow>, key: usize, level: WindowLevel) {
    match level {
        WindowLevel::AboveApp(target) => follow(ns_window, key, target),
        other => {
            stop(key);
            ns_window.setLevel(static_level(other));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_app_kit::{NSFloatingWindowLevel as FLOAT, NSNormalWindowLevel as NORMAL};

    fn raw(number: u32, pid: i32, owner: &str, title: Option<&str>, w: f64, h: f64) -> RawCgWindow {
        RawCgWindow {
            number,
            owner_pid: pid,
            owner_name: Some(owner.to_owned()),
            title: title.map(str::to_owned),
            layer: 0,
            width: w,
            height: h,
            alpha: 1.0,
            onscreen: true,
        }
    }

    #[test]
    fn static_levels_map() {
        assert_eq!(static_level(WindowLevel::Normal), NORMAL);
        assert_eq!(static_level(WindowLevel::Top), FLOAT);
        assert_eq!(static_level(WindowLevel::Bottom), NORMAL - 1);
        assert_eq!(static_level(WindowLevel::AboveApp(7)), NORMAL);
    }

    #[test]
    fn cg_window_filter_formats_titles_and_dimensions_and_excludes_noise() {
        let mut status_bar = raw(10, 20, "ControlCenter", Some("Clock"), 100.0, 24.0);
        status_bar.layer = 25;
        let mut hidden = raw(11, 21, "Finder", Some("Hidden"), 400.0, 300.0);
        hidden.onscreen = false;
        let mut transparent = raw(12, 22, "Helper", Some("Ghost"), 400.0, 300.0);
        transparent.alpha = 0.0;
        let tiny = raw(13, 23, "Overlay", Some("Dot"), 12.0, 12.0);
        let own = raw(14, 1, "MiRef", Some("Board"), 1200.0, 800.0);
        let blender_a = raw(101, 30, "Blender", Some("character.blend"), 1440.0, 900.0);
        let blender_b = raw(102, 30, "Blender", None, 1280.4, 720.6);
        let dup = raw(101, 30, "Blender", Some("duplicate"), 1440.0, 900.0);

        let out = filter_cg_windows(
            vec![status_bar, hidden, transparent, tiny, own, blender_a, blender_b, dup],
            1,
        );
        assert_eq!(
            out,
            vec![
                AppWindow { id: 101, label: "Blender — character.blend".into() },
                AppWindow { id: 102, label: "Blender — 1280×721".into() },
            ]
        );
    }

    #[test]
    fn reorder_logic_keeps_miref_directly_above_target_only() {
        let other = raw(50, 2, "Safari", Some("Docs"), 1000.0, 800.0);
        let miref = raw(10, 1, "MiRef", Some("Ref"), 600.0, 400.0);
        let target = raw(20, 3, "Blender", Some("Scene"), 1200.0, 900.0);

        // MiRef behind target -> must reorder above target.
        assert!(needs_reorder(10, 20, false, &[target.clone(), miref.clone()]));
        assert!(needs_reorder(10, 20, true, &[target.clone(), miref.clone()]));

        // MiRef immediately above target -> already in place, no redundant orderWindow call.
        assert!(!needs_reorder(10, 20, false, &[other.clone(), miref.clone(), target.clone()]));

        // Another window sits between MiRef and target: tuck down when MiRef is not key, keep while key.
        assert!(needs_reorder(10, 20, false, &[miref.clone(), other.clone(), target.clone()]));
        assert!(!needs_reorder(10, 20, true, &[miref.clone(), other.clone(), target.clone()]));

        // Target not on current Space -> never reorder.
        assert!(!needs_reorder(10, 99, false, &[miref.clone(), target.clone()]));
    }

    #[test]
    fn fallback_list_keeps_regular_other_apps_sorted() {
        let apps = vec![
            (10, true, Some("Safari".to_string())),
            (11, false, Some("Agent".to_string())),
            (1, true, Some("MiRef".to_string())),
            (12, true, Some("finder".to_string())),
            (13, true, None),
            (14, true, Some("  ".to_string())),
        ];
        let out = filter_apps(apps, 1);
        let ids: Vec<u64> = out.iter().map(|a| a.id).collect();
        assert_eq!(ids, vec![12, 10]);
        assert_eq!(out[0].label, "finder");
    }
}
