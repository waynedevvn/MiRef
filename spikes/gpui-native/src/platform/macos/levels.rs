//! macOS window stacking levels beyond Normal/Top: "Always on bottom" and "Always on top of an app".
//! Main-thread only. Per-window state is keyed by the `NSWindow` pointer like the click-through manager.
use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSRunningApplication, NSWindow, NSWindowLevel, NSWorkspace,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};
use ref_core::modes::{AppWindow, WindowLevel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::NonNull;

/// The static AppKit level for a mode. `AboveApp` starts at Normal until its target is frontmost.
pub(super) fn static_level(level: WindowLevel) -> NSWindowLevel {
    match level {
        WindowLevel::Top => objc2_app_kit::NSFloatingWindowLevel,
        WindowLevel::Bottom => objc2_app_kit::NSNormalWindowLevel - 1,
        WindowLevel::Normal | WindowLevel::AboveApp(_) => objc2_app_kit::NSNormalWindowLevel,
    }
}

/// Which level an `AboveApp` window takes when `front_pid` activates: the target floats, another external
/// app drops it to Normal, MiRef itself (or nothing) keeps the current level.
pub(super) fn above_app_level(
    target: u64,
    front_pid: Option<i32>,
    own_pid: i32,
    current: NSWindowLevel,
) -> NSWindowLevel {
    match front_pid {
        Some(p) if p == own_pid => current,
        Some(p) if p >= 0 && p as u64 == target => objc2_app_kit::NSFloatingWindowLevel,
        Some(_) => objc2_app_kit::NSNormalWindowLevel,
        None => current,
    }
}

/// Keeps regular (Dock) apps other than MiRef, sorted by label. Entries are `(pid, regular, name)`.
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

pub(super) fn list_app_windows() -> Vec<AppWindow> {
    let own = std::process::id() as i32;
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
}

thread_local! {
    static FOLLOWS: RefCell<HashMap<usize, Follow>> = RefCell::new(HashMap::new());
}

fn center() -> Retained<NSNotificationCenter> {
    NSWorkspace::sharedWorkspace().notificationCenter()
}

fn stop(key: usize) {
    if let Some(f) = FOLLOWS.with(|m| m.borrow_mut().remove(&key)) {
        // SAFETY: `token` came from `addObserverForName:..` on this center; main thread.
        unsafe { center().removeObserver(&*(Retained::as_ptr(&f.token) as *const objc2::runtime::AnyObject)) };
    }
}

/// The window was closed (AppKit keeps it alive, so its weak ref never dies): drop its observer.
pub(super) fn forget(key: usize) {
    stop(key);
}

fn frontmost_pid() -> Option<i32> {
    NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier())
}

fn follow(ns_window: &Retained<NSWindow>, key: usize, target: u64) {
    let own = std::process::id() as i32;
    let already = FOLLOWS.with(|m| {
        m.borrow().get(&key).is_some_and(|f| {
            f.target == target && f.window.load().is_some_and(|w| Retained::as_ptr(&w) == Retained::as_ptr(ns_window))
        })
    });
    if already {
        // Same window, same target: keep the level the observer set (do not reset it on re-apply).
        return;
    }
    stop(key);
    ns_window.setLevel(above_app_level(target, frontmost_pid(), own, objc2_app_kit::NSNormalWindowLevel));
    let weak: Weak<NSWindow> = Weak::from_retained(ns_window);
    let block_weak = weak.clone();
    let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
        let Some(window) = block_weak.load() else {
            stop(key);
            return;
        };
        let level = above_app_level(target, frontmost_pid(), own, window.level());
        if level != window.level() {
            window.setLevel(level);
        }
    });
    // SAFETY: observer is removed in `stop`; the block runs on the main thread (workspace posts there).
    let token = unsafe {
        center().addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
            None,
            &block,
        )
    };
    FOLLOWS.with(|m| m.borrow_mut().insert(key, Follow { target, window: weak, token }));
}

/// Applies `level` to `ns_window`, installing or removing the activation observer as needed.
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

    #[test]
    fn static_levels_map() {
        assert_eq!(static_level(WindowLevel::Normal), NORMAL);
        assert_eq!(static_level(WindowLevel::Top), FLOAT);
        assert_eq!(static_level(WindowLevel::Bottom), NORMAL - 1);
        assert_eq!(static_level(WindowLevel::AboveApp(7)), NORMAL);
    }

    #[test]
    fn above_app_follows_target_only() {
        assert_eq!(above_app_level(7, Some(7), 1, NORMAL), FLOAT);
        assert_eq!(above_app_level(7, Some(9), 1, FLOAT), NORMAL);
        assert_eq!(above_app_level(7, Some(1), 1, FLOAT), FLOAT, "MiRef itself keeps the level");
        assert_eq!(above_app_level(7, Some(1), 1, NORMAL), NORMAL);
        assert_eq!(above_app_level(7, None, 1, FLOAT), FLOAT);
    }

    #[test]
    fn list_keeps_regular_other_apps_sorted() {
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
