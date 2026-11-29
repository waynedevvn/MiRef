//! Windows Per-Monitor V2 High DPI awareness and diagnostics.
use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Once;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, HWND, RECT};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    PROCESS_PER_MONITOR_DPI_AWARE, SetProcessDpiAwareness, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

static INIT_DPI: Once = Once::new();

/// Enable Per-Monitor V2 DPI awareness for the process before any window or graphics context is created.
pub fn init_process() {
    INIT_DPI.call_once(|| {
        // SAFETY: Called once at process startup before any Win32 window exists.
        let ok = unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
        };
        if ok != 0 {
            eprintln!("miref: enabled Per-Monitor V2 DPI awareness");
            return;
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED {
            eprintln!("miref: DPI awareness already configured by process manifest/host");
            return;
        }
        // Fallback for older Windows 10 releases without Per-Monitor V2.
        let hr = unsafe { SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE) };
        if hr == 0 {
            eprintln!("miref: enabled Per-Monitor V1 DPI awareness (V2 error={err})");
        } else {
            eprintln!("miref: failed to set Per-Monitor DPI awareness (v2_err={err}, v1_hr={hr:#x})");
        }
    });
}

/// Log the window's Win32 DPI, physical client pixels, and GPUI scale factor to stderr.
pub fn log_window_dpi(window: &Window, reason: &str) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
    let hwnd = handle.hwnd.get() as HWND;
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    let (w, h) = if unsafe { GetClientRect(hwnd, &mut rc) } != 0 {
        ((rc.right - rc.left).max(0), (rc.bottom - rc.top).max(0))
    } else {
        (0, 0)
    };
    let scale = window.scale_factor();
    let pct = ((dpi as f32 / 96.0) * 100.0).round() as u32;
    eprintln!(
        "miref: dpi [{reason}] hwnd={hwnd:?} dpi={dpi} ({pct}%) client={w}x{h} gpui_scale={scale:.2}"
    );
}
