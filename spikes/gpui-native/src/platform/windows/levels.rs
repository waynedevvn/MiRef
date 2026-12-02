//! Windows "Always on bottom" and "Always on top of a window". UI thread only.
//! Bottom: `WM_WINDOWPOSCHANGING` in the parent subclass forces `HWND_BOTTOM` while the mode is on.
//! Above window: an out-of-context `EVENT_SYSTEM_FOREGROUND` hook toggles `HWND_TOPMOST`/`HWND_NOTOPMOST`
//! (never a cross-process owner via `GWLP_HWNDPARENT`).
use ref_core::modes::AppWindow;

/// One top-level window as the OS reports it, before filtering.
#[derive(Clone, Debug)]
pub(super) struct RawWindow {
    pub hwnd: u64,
    pub visible: bool,
    pub owned: bool,
    pub tool: bool,
    pub ours: bool,
    pub title: String,
}

/// Visible, titled, unowned, non-tool top-level windows that are not ours, in enumeration (z) order.
pub(super) fn filter_windows(raw: Vec<RawWindow>) -> Vec<AppWindow> {
    raw.into_iter()
        .filter(|w| w.visible && !w.owned && !w.tool && !w.ours && w.hwnd != 0)
        .filter_map(|w| {
            let label = w.title.trim().to_string();
            (!label.is_empty()).then_some(AppWindow { id: w.hwnd, label })
        })
        .collect()
}

/// Z-order slot for an `AboveApp` window: topmost while the target is foreground, else normal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    Topmost,
    NotTopmost,
    Keep,
}

/// `foreground_is_target`: the target is foreground; `foreground_external`: some other (non-MiRef) window is.
pub(super) fn above_slot(target_alive: bool, foreground_is_target: bool, foreground_external: bool) -> Slot {
    if !target_alive {
        Slot::NotTopmost
    } else if foreground_is_target {
        Slot::Topmost
    } else if foreground_external {
        Slot::NotTopmost
    } else {
        Slot::Keep
    }
}

#[cfg(target_os = "windows")]
pub(super) use sys::{apply, forget, is_bottom, list_app_windows, force_bottom};

#[cfg(target_os = "windows")]
mod sys {
    use super::{RawWindow, Slot, above_slot};
    use ref_core::modes::{AppWindow, WindowLevel};
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EVENT_SYSTEM_FOREGROUND, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow,
        GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId, HWND_BOTTOM, HWND_NOTOPMOST,
        HWND_TOPMOST, IsWindow, IsWindowVisible, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowPos, WINDOWPOS, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
        WS_EX_TOOLWINDOW,
    };

    struct Mode {
        bottom: bool,
        target: Option<u64>,
    }

    thread_local! {
        static MODES: RefCell<HashMap<isize, Mode>> = RefCell::new(HashMap::new());
        /// One thread-wide foreground hook shared by every `AboveApp` window.
        static HOOK: Cell<HWINEVENTHOOK> = const { Cell::new(std::ptr::null_mut()) };
    }

    fn own_pid() -> u32 {
        std::process::id()
    }

    unsafe fn pid_of(hwnd: HWND) -> u32 {
        let mut pid = 0u32;
        // SAFETY: plain query on any HWND value.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        pid
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: `lparam` is the `&mut Vec<RawWindow>` passed by `list_app_windows` for this call only.
        let out = unsafe { &mut *(lparam as *mut Vec<RawWindow>) };
        let mut buf = [0u16; 256];
        // SAFETY: window queries on an enumerated HWND with a correctly sized buffer.
        unsafe {
            let visible = IsWindowVisible(hwnd) != 0;
            let owned = !GetWindow(hwnd, GW_OWNER).is_null();
            let tool = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0;
            let ours = pid_of(hwnd) == own_pid();
            // Skip the title query for windows the filter drops anyway.
            let title = if visible && !owned && !tool && !ours {
                let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
                String::from_utf16_lossy(&buf[..n])
            } else {
                String::new()
            };
            out.push(RawWindow { hwnd: hwnd as usize as u64, visible, owned, tool, ours, title });
        }
        1
    }

    pub(in super::super) fn list_app_windows() -> Vec<AppWindow> {
        let mut raw: Vec<RawWindow> = Vec::new();
        // SAFETY: the callback runs synchronously inside this call and only touches `raw`.
        unsafe { EnumWindows(Some(enum_proc), &mut raw as *mut _ as LPARAM) };
        super::filter_windows(raw)
    }

    fn place(hwnd: HWND, slot: Slot) {
        let after = match slot {
            Slot::Topmost => HWND_TOPMOST,
            Slot::NotTopmost => HWND_NOTOPMOST,
            Slot::Keep => return,
        };
        // SAFETY: our own live HWND, UI thread; never activates and never moves/resizes.
        unsafe { SetWindowPos(hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
    }

    /// `event_fg`: the window the foreground event reported (null when unknown → query the OS).
    fn refresh(parent: isize, target: u64, event_fg: HWND) {
        // SAFETY: handle queries only.
        let slot = unsafe {
            let target_hwnd = target as usize as HWND;
            let fg = if event_fg.is_null() { GetForegroundWindow() } else { event_fg };
            above_slot(
                IsWindow(target_hwnd) != 0,
                !fg.is_null() && fg == target_hwnd,
                !fg.is_null() && pid_of(fg) != own_pid(),
            )
        };
        place(parent as HWND, slot);
    }

    unsafe extern "system" fn on_foreground(
        _hook: HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _thread: u32,
        _time: u32,
    ) {
        let follows: Vec<(isize, u64)> = MODES.with(|m| {
            m.borrow().iter().filter_map(|(k, v)| v.target.map(|t| (*k, t))).collect()
        });
        for (parent, target) in follows {
            refresh(parent, target, hwnd);
        }
    }

    /// Installs the shared hook while any window follows a target, removes it when none does.
    fn sync_hook() {
        let any = MODES.with(|m| m.borrow().values().any(|v| v.target.is_some()));
        HOOK.with(|h| {
            if any && h.get().is_null() {
                // SAFETY: out-of-context hook; needs the message loop of this (UI) thread; removed below.
                h.set(unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        std::ptr::null_mut(),
                        Some(on_foreground),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                });
            } else if !any && !h.get().is_null() {
                // SAFETY: `hook` came from `SetWinEventHook` on this thread.
                unsafe { UnhookWinEvent(h.get()) };
                h.set(std::ptr::null_mut());
            }
        });
    }

    /// Applies a level. `Top`/`Normal` leave the existing behaviour alone apart from undoing our own modes.
    pub(in super::super) fn apply(parent: isize, level: WindowLevel) {
        let hwnd = parent as HWND;
        let prev_target = MODES.with(|m| m.borrow().get(&parent).and_then(|x| x.target));
        match level {
            WindowLevel::Bottom => {
                MODES.with(|m| {
                    let mut m = m.borrow_mut();
                    let mode = m.entry(parent).or_insert(Mode { bottom: true, target: None });
                    mode.bottom = true;
                    mode.target = None;
                });
                sync_hook();
                if prev_target.is_some() {
                    place(hwnd, Slot::NotTopmost);
                }
                // SAFETY: our own live HWND, UI thread.
                unsafe { SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
            }
            WindowLevel::AboveApp(target) => {
                MODES.with(|m| {
                    let mut m = m.borrow_mut();
                    let mode = m.entry(parent).or_insert(Mode { bottom: false, target: None });
                    mode.bottom = false;
                    mode.target = Some(target);
                });
                sync_hook();
                if prev_target != Some(target) {
                    // A new target must not inherit the previous target's topmost slot.
                    place(hwnd, Slot::NotTopmost);
                }
                refresh(parent, target, std::ptr::null_mut());
            }
            WindowLevel::Top => {
                MODES.with(|m| m.borrow_mut().remove(&parent));
                sync_hook();
                place(hwnd, Slot::Topmost);
            }
            WindowLevel::Normal => {
                MODES.with(|m| m.borrow_mut().remove(&parent));
                sync_hook();
                place(hwnd, Slot::NotTopmost);
            }
        }
    }

    /// Window destroyed: drop the mode (and the shared hook when nothing follows any more).
    pub(in super::super) fn forget(parent: isize) {
        MODES.with(|m| m.borrow_mut().remove(&parent));
        sync_hook();
    }

    pub(in super::super) fn is_bottom(parent: isize) -> bool {
        MODES.with(|m| m.borrow().get(&parent).is_some_and(|x| x.bottom))
    }

    /// `WM_WINDOWPOSCHANGING` body: keep the window at the bottom of the z-order.
    ///
    /// # Safety
    /// `lparam` must be the `WINDOWPOS*` of a `WM_WINDOWPOSCHANGING` message.
    pub(in super::super) unsafe fn force_bottom(lparam: LPARAM) {
        if lparam == 0 {
            return;
        }
        // SAFETY: per the contract above.
        let pos = unsafe { &mut *(lparam as *mut WINDOWPOS) };
        pos.hwndInsertAfter = HWND_BOTTOM;
        pos.flags &= !SWP_NOZORDER;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(hwnd: u64, title: &str) -> RawWindow {
        RawWindow { hwnd, visible: true, owned: false, tool: false, ours: false, title: title.into() }
    }

    #[test]
    fn list_keeps_visible_titled_unowned_foreign_windows() {
        let mut hidden = w(2, "Hidden");
        hidden.visible = false;
        let mut owned = w(3, "Dialog");
        owned.owned = true;
        let mut tool = w(4, "Palette");
        tool.tool = true;
        let mut ours = w(5, "MiRef");
        ours.ours = true;
        let out = filter_windows(vec![w(1, "Notepad"), hidden, owned, tool, ours, w(6, "  "), w(0, "Null"), w(7, "Paint")]);
        assert_eq!(out, vec![AppWindow { id: 1, label: "Notepad".into() }, AppWindow { id: 7, label: "Paint".into() }]);
    }

    #[test]
    fn above_slot_follows_target() {
        assert_eq!(above_slot(true, true, true), Slot::Topmost);
        assert_eq!(above_slot(true, false, true), Slot::NotTopmost);
        assert_eq!(above_slot(true, false, false), Slot::Keep, "MiRef itself keeps its slot");
        assert_eq!(above_slot(false, true, true), Slot::NotTopmost, "gone target falls back to normal");
        let _ = WindowLevel::Normal;
    }
}
