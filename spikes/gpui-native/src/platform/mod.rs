//! Platform abstraction layer for the GPUI desktop shell.
//!
//! Splits OS-specific concerns (canvas host, clipboard, open URL / reveal path, file dialogs,
//! drag-and-drop registration, updater host hooks, and local time offset) into `macos`, `windows`,
//! and `linux` modules behind one small set of functions per concern.
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "linux")]
mod linux;

/// Platform-neutral single-instance handoff (wire format, queue, retry); Windows and macOS add the
/// IPC glue.
pub(crate) mod activation;
/// Platform-neutral Windows `CF_DIB`/`CF_DIBV5` -> lossless PNG decoder (unit-tested on all OSes).
pub(crate) mod dib;

#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(target_os = "windows")]
use windows as imp;
#[cfg(target_os = "linux")]
use linux as imp;

// The native adapters own their platform-specific event shapes. Keep the public shell surface
// small here so the window host can register and tear down one pointer observer per native window.
#[cfg(target_os = "macos")]
pub use macos::tab_pointer;

#[cfg(target_os = "windows")]
pub use windows::tab_pointer;

use gpui_kit::{Context, Window};
use ref_core::drop::{DropFile, DropItem, DropPayload, RawImage};
use ref_core::i18n::{tr, trf};
use ref_core::library::{MAX_FILE_BYTES, MAX_MEDIA_FILE_BYTES};
use ref_core::update::VerifiedRelease;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Whether the OS asks for reduced motion (view animations then jump).
#[cfg(target_os = "macos")]
pub fn reduced_motion() -> bool {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    unsafe {
        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        if workspace.is_null() {
            return false;
        }
        let on: Bool = msg_send![workspace, accessibilityDisplayShouldReduceMotion];
        on.as_bool()
    }
}

/// Whether the OS asks for reduced motion (not read on this platform yet).
#[cfg(not(target_os = "macos"))]
pub fn reduced_motion() -> bool {
    false
}

/// Return the OS preferred interface locales in priority order (e.g. `["vi-VN", "en-US"]`).
pub fn system_locales() -> Vec<String> {
    sys_locale::get_locales().collect()
}

/// Platform canvas surface handle returned by [`attach_canvas`] and handed to `ref_canvas::Renderer`.
pub type CanvasSurface = imp::CanvasSurface;

/// RAII guard registering native external drag-and-drop hooks on the host window.
pub struct DragHookGuard(#[allow(dead_code)] Option<imp::DragHookGuard>);

#[derive(Default)]
struct HostDropWindows(HashMap<gpui_kit::WindowId, usize>);

impl HostDropWindows {
    fn add(&mut self, id: gpui_kit::WindowId) {
        *self.0.entry(id).or_default() += 1;
    }

    fn remove(&mut self, id: gpui_kit::WindowId) {
        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.0.entry(id) {
            *entry.get_mut() -= 1;
            if *entry.get() == 0 {
                entry.remove();
            }
        }
    }

    fn owns(&self, id: gpui_kit::WindowId) -> bool {
        self.0.contains_key(&id)
    }
}

thread_local! {
    static HOST_DROP_WINDOWS: std::cell::RefCell<HostDropWindows> = std::cell::RefCell::default();
}

impl DragHookGuard {
    pub fn install(
        window: &Window,
        enabled: Arc<AtomicBool>,
        sink: impl Fn(NativeDragEvent) + Send + Sync + 'static,
    ) -> Self {
        let id = window.window_handle().window_id();
        let owned = HOST_DROP_WINDOWS.with(|windows| windows.borrow().owns(id));
        Self((!owned).then(|| imp::DragHookGuard::install(window, enabled, sink)))
    }
}

/// The host owns the native drop registration for the lifetime of its window. Creating or
/// dropping an offscreen Studio must leave this registration and its enabled flag alone.
pub struct HostDragHookGuard {
    id: gpui_kit::WindowId,
    _native: imp::DragHookGuard,
}

impl Drop for HostDragHookGuard {
    fn drop(&mut self) {
        HOST_DROP_WINDOWS.with(|windows| windows.borrow_mut().remove(self.id));
    }
}

pub fn install_host_drag_hooks(
    window: &Window,
    enabled: Arc<AtomicBool>,
    sink: impl Fn(NativeDragEvent) + Send + Sync + 'static,
) -> HostDragHookGuard {
    let id = window.window_handle().window_id();
    HOST_DROP_WINDOWS.with(|windows| windows.borrow_mut().add(id));
    HostDragHookGuard { id, _native: imp::DragHookGuard::install(window, enabled, sink) }
}

#[cfg(target_os = "macos")]
pub type TabPointerWindowGuard = macos::tab_pointer::WindowPointerGuard;

#[cfg(not(target_os = "macos"))]
pub struct TabPointerWindowGuard;

#[cfg(target_os = "macos")]
pub fn register_tab_pointer_window(
    id: crate::workspace::WindowId,
    window: &Window,
) -> Option<TabPointerWindowGuard> {
    macos::tab_pointer::register_window(id, window)
}

#[cfg(not(target_os = "macos"))]
pub fn register_tab_pointer_window(
    _id: crate::workspace::WindowId,
    _window: &Window,
) -> Option<TabPointerWindowGuard> {
    Some(TabPointerWindowGuard)
}

#[cfg(target_os = "windows")]
pub use windows::{
    begin_tab_pointer, end_tab_pointer, set_tab_pointer_exclude,
    set_window_move_observation, tab_pointer_events,
};

#[cfg(any(target_os = "windows", target_os = "macos"))]
#[allow(unused_imports)] // `PendingActivations` is destructured by startup.
pub use imp::{
    PendingActivations, WarmActivation, WarmStart, begin_warm_activation, take_warm_activations,
    warm_activation_wake,
};

#[cfg(target_os = "macos")]
pub fn set_window_move_observation(_window: &Window, _enabled: bool) {}

#[cfg(target_os = "linux")]
pub use linux::{begin_tab_pointer, end_tab_pointer, set_window_move_observation};

#[cfg(target_os = "windows")]
pub(crate) mod win_tab_pointer {
    use super::windows;
    use ::windows::Win32::Foundation::HWND as DwmHwnd;
    use ::windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use crate::workspace::drag::Point;
    use gpui_kit::Window;
    use windows::tab_pointer::{
        PhysicalPoint, WindowGeometry, WindowProbe, client_px_to_logical, dpi_scale, probe_windows,
        rect_contains,
    };
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GW_HWNDNEXT, GWL_EXSTYLE, GetClientRect, GetTopWindow, GetWindow, GetWindowLongW,
        GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SWP_NOACTIVATE,
        SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WS_EX_TRANSPARENT,
    };

    pub(crate) use windows::window_hwnd_raw as window_key;

    pub(crate) fn press(window: &Window, local: Point) -> Option<(Point, Point, [i32; 4])> {
        let hwnd = window_key(window)? as HWND;
        let mut client_origin = POINT::default();
        let mut rect = RECT::default();
        // SAFETY: The GPUI window is live on this thread and both output pointers are valid.
        if unsafe {
            ClientToScreen(hwnd, &mut client_origin) == 0 || GetWindowRect(hwnd, &mut rect) == 0
        } {
            return None;
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let [x, y] = client_px_to_logical(client_origin.x, client_origin.y, dpi);
        let [dx, dy] = client_px_to_logical(
            client_origin.x - rect.left, client_origin.y - rect.top, dpi,
        );
        Some((
            Point::new(x + local.x, y + local.y),
            Point::new(dx + local.x, dy + local.y),
            [rect.left, rect.top, rect.right, rect.bottom],
        ))
    }

    pub(crate) fn move_window(window: &Window, pointer: PhysicalPoint, dpi: u32, grab: Point) {
        if let Some(hwnd) = window_key(window) {
            let scale = dpi_scale(dpi);
            set_origin(hwnd as HWND, pointer[0] - (grab.x * scale).round() as i32,
                pointer[1] - (grab.y * scale).round() as i32);
        }
    }

    pub(crate) fn restore_origin(window: &Window, frame: [i32; 4]) {
        if let Some(hwnd) = window_key(window) {
            set_origin(hwnd as HWND, frame[0], frame[1]);
        }
    }

    fn set_origin(hwnd: HWND, x: i32, y: i32) {
        // SAFETY: The live host owns this HWND on the GUI thread.
        unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), x, y, 0, 0,
            SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER) };
    }

    fn caption_geometry(mut geometry: WindowGeometry, ex_style: u32, cloaked: u32) -> WindowGeometry {
        geometry.visible &= ex_style & WS_EX_TRANSPARENT == 0 && cloaked == 0;
        geometry
    }

    /// Measure covering windows in live Z order and share held-drag hit testing. A foreign window
    /// or owned popup can still block a strip behind it.
    pub(crate) fn window_below(pointer: PhysicalPoint, exclude: isize) -> Option<WindowProbe> {
        let mut geometries = Vec::new();
        // SAFETY: Win32 validates the enumerated HWNDs and all output pointers are stack locals.
        unsafe {
            let pid = GetCurrentProcessId();
            let mut hwnd = GetTopWindow(std::ptr::null_mut());
            while !hwnd.is_null() {
                let candidate = hwnd;
                hwnd = GetWindow(hwnd, GW_HWNDNEXT);
                let mut rect = RECT::default();
                if candidate as isize == exclude || IsWindowVisible(candidate) == 0
                    || IsIconic(candidate) != 0 || GetWindowRect(candidate, &mut rect) == 0
                {
                    continue;
                }
                let window_rect = [rect.left, rect.top, rect.right, rect.bottom];
                if !rect_contains(window_rect, pointer) {
                    continue;
                }
                let mut client = RECT::default();
                let mut origin = POINT::default();
                if GetClientRect(candidate, &mut client) == 0
                    || ClientToScreen(candidate, &mut origin) == 0
                {
                    continue;
                }
                let mut cloaked = 0u32;
                if DwmGetWindowAttribute(
                    DwmHwnd(candidate),
                    DWMWA_CLOAKED,
                    (&mut cloaked as *mut u32).cast(),
                    size_of::<u32>() as u32,
                ).is_err() {
                    cloaked = 0;
                }
                let mut owner = 0;
                GetWindowThreadProcessId(candidate, &mut owner);
                geometries.push(caption_geometry(
                    WindowGeometry {
                        hwnd: candidate as isize,
                        client_origin: [origin.x, origin.y],
                        client_size: [client.right - client.left, client.bottom - client.top],
                        window_rect,
                        dpi: GetDpiForWindow(candidate),
                        visible: true,
                        own: owner == pid,
                    },
                    GetWindowLongW(candidate, GWL_EXSTYLE) as u32,
                    cloaked,
                ));
            }
        }
        probe_windows(&geometries, pointer, Some(exclude))
            .into_iter()
            .find(|probe| probe.contains_pointer)
    }

    #[cfg(test)]
    #[test]
    fn tab_move_caption_hit_skips_empty_transparent_and_cloaked_windows() {
        let target = WindowGeometry {
            hwnd: 1,
            client_origin: [0, 0],
            client_size: [100, 100],
            window_rect: [0, 0, 100, 100],
            dpi: 96,
            visible: true,
            own: true,
        };
        let overlay = WindowGeometry { hwnd: 2, own: false, ..target };
        let empty = WindowGeometry { client_size: [0, 0], ..overlay };
        let transparent = caption_geometry(overlay, WS_EX_TRANSPARENT, 0);
        let cloaked = caption_geometry(overlay, 0, 1);
        for cover in [empty, transparent, cloaked] {
            let probes = probe_windows(&[cover, target], [20, 20], None);
            assert!(probes.iter().any(|probe| probe.hwnd == target.hwnd && probe.contains_pointer));
        }
        let probes = probe_windows(&[overlay, target], [20, 20], None);
        assert!(probes.iter().all(|probe| !probe.contains_pointer));
    }
}

/// RAII guard owning one window's native canvas surface registration.
///
/// Every window attaches its own surface and keeps this guard for as long as it presents a board;
/// dropping it tears down only that window's canvas view/child surface, leaving the other windows'
/// layers, drag hooks, click-through state and custom cursors intact.
#[cfg(not(target_os = "linux"))]
#[allow(dead_code)] // The field is only dropped; its cleanup runs in `imp::WindowSurfaceGuard::drop`.
pub struct WindowSurfaceGuard(imp::WindowSurfaceGuard);

/// Linux needs no native canvas surface registration: the canvas is GPUI's own window layer.
#[cfg(target_os = "linux")]
pub struct WindowSurfaceGuard;

/// Default signed update feed URL for the current OS.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub const UPDATE_FEED: &str = imp::UPDATE_FEED;

/// Update manifest platform key for the current OS.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub const UPDATE_PLATFORM: &str = imp::UPDATE_PLATFORM;

/// Events emitted by the native drag destination hooks back to `Services` / `Studio`.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub enum NativeDragEvent {
    Entered(Option<(String, usize)>),
    Exited,
    Dropped(DropPayload),
}

/// Synchronous clipboard or drag snapshot collected on the UI thread before async file reads.
#[derive(Default)]
pub struct SyncSnapshot {
    pub(crate) items: Vec<SyncItem>,
}

#[derive(Default)]
pub(crate) struct SyncItem {
    pub(crate) promised_files: Vec<DropFile>,
    pub(crate) local_paths: Vec<PathBuf>,
    pub(crate) images: Vec<RawImage>,
    pub(crate) urls: Vec<String>,
    pub(crate) html: Vec<String>,
    pub(crate) text: Option<String>,
    pub(crate) pureref_binary: Option<Vec<u8>>,
}

impl SyncSnapshot {
    /// Keep dropped files that the source deletes when the drag ends. The macOS screenshot
    /// thumbnail hands over a file in `TemporaryItems/NSIRD_screencaptureui_*`, removed as soon
    /// as the drop returns, so the off-thread read found nothing ("No such file") and only the
    /// small preview image was left. Call this synchronously inside the drop: each such file
    /// is hard-linked (instant on the same volume) or copied into a folder of our own, and its
    /// path swapped. Returns that folder; the caller removes it after reading.
    pub fn keep_transient_paths(&mut self) -> Option<PathBuf> {
        let mut dir: Option<PathBuf> = None;
        let mut n = 0usize;
        for item in &mut self.items {
            for path in &mut item.local_paths {
                if !is_transient_drop_path(path) {
                    continue;
                }
                let base = dir.get_or_insert_with(|| {
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_nanos());
                    std::env::temp_dir().join(format!("miref-drop-{}-{stamp}", std::process::id()))
                });
                let slot = base.join(n.to_string());
                n += 1;
                let Some(name) = path.file_name() else { continue };
                if std::fs::create_dir_all(&slot).is_err() {
                    continue;
                }
                let kept = slot.join(name);
                if std::fs::hard_link(&*path, &kept).is_ok() || std::fs::copy(&*path, &kept).is_ok() {
                    *path = kept;
                }
            }
        }
        dir
    }

    pub fn has_local_paths(&self) -> bool {
        self.items.iter().any(|item| !item.local_paths.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.items.iter().all(|item| {
            item.promised_files.is_empty()
                && item.local_paths.is_empty()
                && item.images.is_empty()
                && item.urls.is_empty()
                && item.html.is_empty()
                && item.text.as_deref().is_none_or(|t| t.is_empty())
                && item.pureref_binary.is_none()
        })
    }

    /// Convert a snapshot with no local file paths directly into a core [`DropPayload`].
    pub fn into_payload_no_files(self, at: Option<[f64; 2]>, from_paste: bool) -> DropPayload {
        let items = self
            .items
            .into_iter()
            .map(|item| DropItem {
                promised_files: item.promised_files,
                images: item.images,
                local_files: Vec::new(),
                urls: item.urls,
                html: item.html,
                text: item.text,
                pureref_binary: item.pureref_binary,
            })
            .collect();
        DropPayload { items, errors: Vec::new(), at, from_paste }
    }

    /// Read all local files and optional promised files off-thread into one core [`DropPayload`].
    pub fn finish_with_files(
        self,
        promised_paths: Vec<PathBuf>,
        promise_errors: Vec<String>,
        at: Option<[f64; 2]>,
        from_paste: bool,
    ) -> DropPayload {
        let mut errors = Vec::new();
        let mut promised_files = Vec::new();
        let multi_promised = promised_paths.len() > 1;
        for path in promised_paths {
            match read_disk_file(&path, multi_promised) {
                Ok(Some(file)) => promised_files.push(file),
                Ok(None) => {}
                Err(err) => errors.push(err),
            }
        }
        if promised_files.is_empty() {
            errors.extend(promise_errors);
        }

        let total_local: usize = self.items.iter().map(|i| i.local_paths.len()).sum();
        let multi_local = total_local > 1;
        let mut items: Vec<DropItem> = self
            .items
            .into_iter()
            .map(|item| {
                let mut local_files = Vec::new();
                for path in item.local_paths {
                    match read_disk_file(&path, multi_local) {
                        Ok(Some(file)) => local_files.push(file),
                        Ok(None) => {}
                        Err(err) => errors.push(err),
                    }
                }
                DropItem {
                    promised_files: item.promised_files,
                    images: item.images,
                    local_files,
                    urls: item.urls,
                    html: item.html,
                    text: item.text,
                    pureref_binary: item.pureref_binary,
                }
            })
            .collect();

        if !promised_files.is_empty() {
            if promised_files.len() == items.len() {
                for (item, file) in items.iter_mut().zip(promised_files) {
                    item.promised_files.push(file);
                }
            } else {
                // Keep all promised files together in item 0 and drop duplicate fallback items.
                let mut primary = items.into_iter().next().unwrap_or_default();
                primary.promised_files = promised_files;
                items = vec![primary];
            }
        }

        DropPayload { items, errors, at, from_paste }
    }
}

/// A dropped path the source deletes once the drag ends (macOS item-replacement folders).
fn is_transient_drop_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.contains("/TemporaryItems/") || text.contains("/NSIRD_")
}

fn read_disk_file(path: &Path, multi: bool) -> Result<Option<DropFile>, String> {
    let is_board = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "pur" | "mir"));
    let limit = if is_board { MAX_FILE_BYTES } else { MAX_MEDIA_FILE_BYTES };
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.is_dir() {
            return if multi {
                Ok(None)
            } else {
                Err(tr("Folders cannot be dropped directly. Drop files instead.").into_owned())
            };
        }
        if meta.len() > limit {
            let mb = (limit / 1024 / 1024).to_string();
            return Err(trf("This file is too large to import (max {mb} MB).", &[("mb", &mb)]));
        }
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image")
        .to_owned();
    let bytes = std::fs::read(path)
        .map_err(|err| trf("Could not read file: {error}", &[("error", &err.to_string())]))?;
    if bytes.len() as u64 > limit {
        let mb = (limit / 1024 / 1024).to_string();
        return Err(trf("This file is too large to import (max {mb} MB).", &[("mb", &mb)]));
    }
    Ok(Some(DropFile { name, bytes }))
}

/// Largest raw image read from a clipboard that also holds a PureRef payload (the composite the
/// fallback crops from); checked before any byte is copied.
pub(crate) const MAX_PUREREF_COMPANION_IMAGE_BYTES: usize = 256 * 1024 * 1024;

/// Byte cap for a clipboard item's raw image: bounded next to a PureRef payload, otherwise the
/// ordinary media limit applies later in core.
pub(crate) fn clipboard_image_cap(has_pureref: bool) -> usize {
    if has_pureref { MAX_PUREREF_COMPANION_IMAGE_BYTES } else { usize::MAX }
}

/// Read at most `max` bytes from `reader`; `None` when it holds more (or the read fails).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn read_bounded(reader: impl std::io::Read, max: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut out = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut out).ok()?;
    (out.len() <= max).then_some(out)
}

// ---------------------------------------------------------------------------
// Process initialization, DPI, window bounds & chrome
// ---------------------------------------------------------------------------

/// Run early process-wide OS initialization before any window is created (Per-Monitor V2 DPI on Windows).
pub fn init_process() {
    imp::init_process();
}

/// Log the window's DPI and client geometry for diagnostics (Windows only).
pub fn log_window_dpi(window: &Window, reason: &str) {
    imp::log_window_dpi(window, reason);
}

/// Render custom platform window caption controls (Windows 11 minimise/maximise/close; `None` on macOS).
pub fn render_window_controls(window: &Window, hidden: bool) -> Option<gpui_kit::AnyElement> {
    imp::render_window_controls(window, hidden)
}

/// Load persisted window bounds and target display, or center at `default_size`.
pub fn load_window_bounds(
    root: &Path,
    default_size: [f32; 2],
    cx: &gpui_kit::App,
) -> (gpui_kit::WindowBounds, Option<gpui_kit::DisplayId>) {
    imp::load_window_bounds(root, default_size, cx)
}

/// Persist the window's restored size, position, and maximized state.
pub fn save_window_bounds(root: &Path, window: &Window) {
    imp::save_window_bounds(root, window);
}

/// Persisted logical window bounds in unified global top-left desktop coordinates.
///
/// This is the platform-neutral shape multi-window session restore persists per window: reading a
/// live window and clamping restored bounds both go through the same type on every OS.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
    /// Windows: the display the window was on, which disambiguates mixed-DPI displays that share
    /// logical coordinates. `None` on macOS/Linux, where the display is resolved by overlap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_uuid: Option<String>,
}

/// Read one live window's restored bounds (global top-left coordinates) and maximized flag.
///
/// Returns `None` for a transient state (fullscreen, non-finite or undersized bounds) that must not
/// be restored, exactly like the single-window `query_window_bounds` it wraps.
#[allow(dead_code)] // Multi-window session restore (Wave 3/4) reads each live window's bounds.
pub fn query_window_bounds(window: &Window) -> Option<WindowRect> {
    #[cfg(target_os = "macos")]
    {
        return imp::query_window_bounds(window).map(|bounds| WindowRect {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width,
            height: bounds.height,
            maximized: bounds.maximized,
            display_uuid: None,
        });
    }
    #[cfg(target_os = "windows")]
    {
        return imp::extract_window_bounds(window).map(|bounds| WindowRect {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width,
            height: bounds.height,
            maximized: bounds.maximized,
            display_uuid: bounds.display_uuid,
        });
    }
    #[cfg(target_os = "linux")]
    {
        return imp::query_window_bounds(window);
    }
}

#[cfg(any(target_os = "linux", test))]
fn clamp_to_work_area<D: Copy>(
    [x, y, width, height]: [f32; 4],
    displays: &[(D, f32, f32, f32, f32)],
) -> ([f32; 4], Option<D>) {
    let center = (x + width / 2., y + height / 2.);
    let hosting = displays.iter().copied().find(|&(_, dx, dy, dw, dh)| {
        center.0 >= dx && center.0 < dx + dw && center.1 >= dy && center.1 < dy + dh
    });
    let Some((id, dx, dy, dw, dh)) = hosting.or_else(|| displays.first().copied()) else {
        let x = if x.is_finite() { x } else { 0. };
        let y = if y.is_finite() { y } else { 0. };
        return ([x, y, width, height], None);
    };

    let width = width.min(dw);
    let height = height.min(dh);
    let max_x = dx + (dw - width);
    let max_y = dy + (dh - height);
    let (x, y) = if hosting.is_some() {
        (x.clamp(dx, max_x), y.clamp(dy, max_y))
    } else {
        (dx + (dw - width) / 2., dy + (dh - height) / 2.)
    };
    ([x, y, width, height], Some(id))
}

/// Clamp restored bounds onto the connected displays' visible work areas.
///
/// Returns display-local GPUI window bounds plus the display to open the window on, so a window
/// restored from a disconnected monitor lands visible instead of off-screen.
#[allow(dead_code)] // Multi-window session restore clamps restored bounds onto connected displays.
pub fn clamp_window_bounds(
    bounds: WindowRect,
    default_size: [f32; 2],
    cx: &gpui_kit::App,
) -> (gpui_kit::WindowBounds, Option<gpui_kit::DisplayId>) {
    #[cfg(target_os = "macos")]
    {
        let restored = imp::RestoredWindowBounds {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width,
            height: bounds.height,
            maximized: bounds.maximized,
        };
        return imp::clamp_window_bounds(restored, default_size, cx);
    }
    #[cfg(target_os = "windows")]
    {
        let saved = imp::SavedWindowState {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width,
            height: bounds.height,
            maximized: bounds.maximized,
            display_uuid: bounds.display_uuid,
        };
        return imp::clamp_window_bounds(saved, cx);
    }
    #[cfg(target_os = "linux")]
    {
        return imp::clamp_window_bounds(bounds, default_size, cx);
    }
}

// ---------------------------------------------------------------------------
// Canvas host & window chrome
// ---------------------------------------------------------------------------

/// Attach the native canvas surface beneath GPUI's transparent content view.
///
/// The registration is not scoped: prefer [`attach_canvas_host`], which returns the RAII guard a
/// multi-window shell must keep so closing one window cannot tear down another window's canvas.
#[allow(dead_code)]
pub fn attach_canvas(window: &Window) -> Result<CanvasSurface, String> {
    imp::attach_canvas(window)
}

/// Attach one window's canvas surface and return the guard that owns its registration.
pub fn attach_canvas_host(window: &Window) -> Result<(CanvasSurface, WindowSurfaceGuard), String> {
    #[cfg(target_os = "macos")]
    {
        let surface = imp::attach_canvas(window)?;
        return match imp::register_window(window) {
            Some(guard) => Ok((surface, WindowSurfaceGuard(guard))),
            None => {
                // No owning `NSWindow` means no guard to keep the layer consistent: undo the attach.
                imp::detach_canvas(window);
                Err("The canvas view has no owning window".to_owned())
            }
        };
    }
    #[cfg(target_os = "windows")]
    {
        return imp::attach_canvas_guarded(window)
            .map(|(surface, guard)| (surface, WindowSurfaceGuard(guard)));
    }
    #[cfg(target_os = "linux")]
    {
        return imp::attach_canvas(window).map(|surface| (surface, WindowSurfaceGuard));
    }
}

/// Tear down one window's native canvas/surface registrations, leaving every other window intact.
///
/// This is the explicit path for a window that closes before its [`WindowSurfaceGuard`] drops; both
/// are safe to call, and neither touches another window's surface, hooks or click-through state.
pub fn unregister_window(window: &Window) {
    #[cfg(target_os = "macos")]
    imp::unregister_window(window);
    #[cfg(target_os = "windows")]
    imp::detach_canvas(window);
    #[cfg(target_os = "linux")]
    let _ = window;
}

/// Ensure the platform canvas host matches the parent window's client bounds.
pub fn sync_canvas_bounds(window: &Window) {
    imp::sync_canvas_bounds(window);
}

/// Round the OS window corners (Windows 11 DWM; macOS windows already carry the system radius).
pub fn set_window_corners(window: &Window) {
    #[cfg(target_os = "windows")]
    imp::set_window_corners(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Show or hide the native window chrome buttons (overlay, focus, and slideshow hide them).
pub fn set_window_buttons(window: &Window, hidden: bool) {
    imp::set_window_buttons(window, hidden);
}

/// Whether the window is minimized (iconic) rather than merely hidden or occluded.
///
/// Windows keeps a minimized window "visible" to `IsWindowVisible` but not to GPUI, so the shell
/// asks this to keep the canvas textures instead of releasing them behind a long minimize.
pub fn window_minimized(window: &Window) -> bool {
    imp::window_minimized(window)
}

/// Whether the window is currently maximized (zoomed on macOS, maximized on Windows/Linux).
pub fn window_is_maximized(window: &Window) -> bool {
    imp::window_is_maximized(window)
}

/// Toggle the window between maximized and restored bounds (no-op while the window is locked).
pub fn toggle_maximize_window(window: &Window, cx: &mut gpui_kit::App) {
    if window_locked(window) {
        return;
    }
    imp::toggle_maximize_window(window, cx);
}

thread_local! {
    /// Windows whose geometry is locked (`Lock window`), for every platform's move/zoom paths.
    static LOCKED_WINDOWS: std::cell::RefCell<std::collections::HashSet<gpui_kit::WindowId>> =
        std::cell::RefCell::default();
}

/// Lock or unlock native window movement and border resizing for `window`.
pub fn set_window_locked(window: &Window, locked: bool) {
    let id = window.window_handle().window_id();
    LOCKED_WINDOWS.with(|set| {
        let mut set = set.borrow_mut();
        if locked { set.insert(id) } else { set.remove(&id) }
    });
    imp::set_window_locked(window, locked);
}

/// Whether `window`'s geometry is locked: titlebar drags, double-click zoom, maximize and
/// resize-to-selection must leave it alone (Linux has no native lock, so this is its only guard).
pub fn window_locked(window: &Window) -> bool {
    let id = window.window_handle().window_id();
    LOCKED_WINDOWS.with(|set| set.borrow().contains(&id))
}

/// Visible work area (`[x, y, width, height]` in global top-left logical points) of the display
/// currently hosting `window`.
pub fn window_work_area(window: &Window, cx: &gpui_kit::App) -> Option<[f32; 4]> {
    imp::window_work_area(window, cx)
}

/// macOS: the mouse position in global top-left logical coordinates (the space of [`query_window_bounds`]).
#[cfg(target_os = "macos")]
pub fn mouse_screen_location() -> Option<[f32; 2]> {
    imp::mouse_screen_location()
}

/// Move and resize `window` to global top-left logical rectangle `[x, y, width, height]`.
/// Deferred outside the active `Window` borrow so OS resize callbacks never re-enter GPUI.
pub fn set_window_frame(window: &Window, rect: [f32; 4], cx: &mut gpui_kit::App) {
    imp::set_window_frame(window, rect, cx);
}

/// Logical window-space rectangle (`[x, y, width, height]`, top-left origin in points/DIPs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InteractiveRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl InteractiveRect {
    /// Whether logical window-local point `(px, py)` lies inside this non-empty rectangle.
    pub fn contains(&self, px: f32, py: f32) -> bool {
        self.width > 0.0
            && self.height > 0.0
            && px >= self.x
            && px < self.x + self.width
            && py >= self.y
            && py < self.y + self.height
    }
}

/// Returns `true` when window-local logical point `(px, py)` should pass through to apps below
/// (i.e. `click_through` is enabled and `(px, py)` is outside every interactive overlay rect).
pub fn should_pass_through(click_through: bool, rects: &[InteractiveRect], px: f32, py: f32) -> bool {
    click_through && !rects.iter().any(|r| r.contains(px, py))
}

/// Apply core window flags: stacking level, transparency, click-through, shadow, and opacity.
pub fn set_window_flags(
    window: &Window,
    level: ref_core::modes::WindowLevel,
    transparent: bool,
    click_through: bool,
    opacity: f64,
) {
    imp::set_window_flags(window, level, transparent, click_through, opacity);
}

/// List running applications or top-level windows for "Always on top of…" (empty on Linux).
pub fn list_app_windows() -> Vec<ref_core::modes::AppWindow> {
    imp::list_app_windows()
}

/// Update the interactive overlay control rects (logical window coordinates) that stay clickable
/// while click-through is enabled.
pub fn set_overlay_interactive_rects(window: &Window, rects: Vec<InteractiveRect>) {
    imp::set_overlay_interactive_rects(window, rects);
}

/// Bind the channel notified when the global click-through escape hotkey fires.
pub fn init_click_through_hotkey(tx: async_channel::Sender<()>) {
    imp::init_click_through_hotkey(tx);
}

/// Register or unregister the global click-through escape hotkey.
pub fn set_click_through_hotkey(active: bool) {
    imp::set_click_through_hotkey(active);
}

/// Register or unregister the click-through escape hotkey for one window.
///
/// The hotkey stays installed while *any* registered window has `click_through == true`; dropping
/// one window releases only its own claim (macOS refcounts it per `NSWindow`).
#[allow(dead_code)] // The window host claims the hotkey per window (Wave 3).
pub fn set_click_through_hotkey_for_window(window: &Window, active: bool) {
    #[cfg(target_os = "macos")]
    imp::set_click_through_hotkey_for_window(window, active);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        imp::set_click_through_hotkey(active);
    }
}

/// Show a custom rotated double-arrow cursor at `angle_deg`, or pass `None` to restore GPUI's cursor.
pub fn set_rotate_cursor(angle_deg: Option<f64>) {
    imp::set_rotate_cursor(angle_deg);
}

/// Window-scoped [`set_rotate_cursor`]: another window's custom cursor keeps its own shape.
pub fn set_rotate_cursor_for_window(window: &Window, angle_deg: Option<f64>) {
    #[cfg(target_os = "macos")]
    imp::set_rotate_cursor_for_window(window, angle_deg);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        imp::set_rotate_cursor(angle_deg);
    }
}

/// Install native external drag destination hooks for exactly one window.
///
/// The returned guard removes only this window's hooks, so a second window can register its own
/// destination without the first window losing Finder/browser drops.
#[allow(dead_code)]
pub fn install_drag_hooks(
    window: &Window,
    enabled: Arc<AtomicBool>,
    sink: impl Fn(NativeDragEvent) + Send + Sync + 'static,
) -> DragHookGuard {
    DragHookGuard::install(window, enabled, sink)
}

// ---------------------------------------------------------------------------
// Clipboard
// ---------------------------------------------------------------------------

/// Read files, raw images, web URLs, HTML, or plain text from the system clipboard.
pub fn read_clipboard() -> SyncSnapshot {
    imp::read_clipboard()
}

/// Bumped by every clipboard write MiRef makes: a slow rendition only lands when nothing newer was copied.
static CLIPBOARD_WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn note_clipboard_write() {
    CLIPBOARD_WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Identifies the clipboard's current contents: MiRef's own write count plus the system's change counter
/// (another app copied) where the platform has one. Equal stamps mean the clipboard still holds that write.
pub fn clipboard_stamp() -> (u64, u64) {
    (CLIPBOARD_WRITES.load(std::sync::atomic::Ordering::Relaxed), imp::clipboard_change_count())
}

/// Upright PNG rendition of a non-PNG image for apps that only paste bitmaps, bounded by
/// `ref_core::export::MAX_COMPAT_PIXELS` before any decode. The platform decoder (ImageIO on macOS) covers
/// what Rust cannot decode (HEIC). Run it off the UI thread.
pub fn compat_png(bytes: &[u8]) -> Option<Vec<u8>> {
    // The header's upright size: an unreadable header is never decoded (no cap could hold).
    let (_, w, h) = ref_core::library::probe_media(bytes)?;
    if !(w > 0.0 && h > 0.0) || w * h > ref_core::export::MAX_COMPAT_PIXELS as f64 {
        return None;
    }
    ref_core::export::compat_png(bytes).or_else(|| imp::native_compat_png(bytes, w.max(h).ceil() as u32))
}

/// Copy plain text to the system clipboard.
pub fn write_clipboard_text(text: String, cx: &mut Context<crate::Studio>) {
    note_clipboard_write();
    imp::write_clipboard_text(text, cx);
}

/// Put one encoded image (`mime`) on the clipboard as ONE item: its exact flavor, a PNG/bitmap rendition next to
/// non-PNG bytes (`compat`), and the MiRef payload when `text` is set (Linux keeps the text, as for rich copies).
pub fn write_clipboard_image(
    text: String, mime: String, bytes: Vec<u8>, compat: Option<Vec<u8>>, cx: &mut Context<crate::Studio>,
) {
    note_clipboard_write();
    imp::write_clipboard_image(text, mime, bytes, compat, cx);
}

/// Put text and a PNG render on the clipboard as ONE item (macOS and Windows); Linux keeps the text.
pub fn write_clipboard_rich(text: String, png: Option<Vec<u8>>, cx: &mut Context<crate::Studio>) {
    note_clipboard_write();
    imp::write_clipboard_rich(text, png, cx);
}

// ---------------------------------------------------------------------------
// Interactive screen region capture
// ---------------------------------------------------------------------------

/// Hide the host window before an interactive screen capture, returning whether it was hidden.
pub fn hide_for_capture(window: &Window) -> bool {
    imp::hide_for_capture(window)
}

/// Restore the host window after an interactive screen capture finishes.
pub fn restore_after_capture(window: &Window, was_hidden: bool) {
    imp::restore_after_capture(window, was_hidden);
}

/// Run an interactive screen region capture off the UI thread.
/// Returns `Ok(Some(png_bytes))` on capture, `Ok(None)` when cancelled, or `Err(message)` on failure.
pub fn capture_screen_region() -> Result<Option<Vec<u8>>, String> {
    #[cfg(target_os = "windows")]
    {
        #[link(name = "dwmapi")]
        unsafe extern "system" {
            fn DwmFlush() -> i32;
        }
        // SAFETY: DwmFlush takes no arguments and waits for the compositor to commit pending work.
        if unsafe { DwmFlush() } < 0 {
            return Err(tr("Could not capture the screen image.").into_owned());
        }
    }
    imp::capture_screen_region()
}

/// The windows one interactive screen capture hid, with the focus to restore afterward.
#[derive(Debug)]
pub struct HiddenWindows<W = gpui_kit::AnyWindowHandle> {
    windows: Vec<W>,
    focused: Option<W>,
}

impl<W: Copy> HiddenWindows<W> {
    fn restore(self, mut restore: impl FnMut(W, bool)) {
        if self.windows.is_empty() {
            return;
        }
        for handle in self.windows {
            restore(handle, false);
        }
        if let Some(handle) = self.focused {
            restore(handle, true);
        }
    }
}

fn hide_capture_windows<W: Copy + Eq>(
    invoking: W,
    windows: impl IntoIterator<Item = W>,
    focused: Option<W>,
    mut hide: impl FnMut(W) -> Result<bool, String>,
) -> Result<HiddenWindows<W>, (HiddenWindows<W>, String)> {
    let mut hidden = HiddenWindows { windows: Vec::new(), focused };
    for handle in std::iter::once(invoking).chain(windows.into_iter().filter(|&handle| handle != invoking)) {
        match hide(handle) {
            Ok(true) => hidden.windows.push(handle),
            Ok(false) => {}
            Err(error) => return Err((hidden, error)),
        }
    }
    Ok(hidden)
}

/// Hide all visible MiRef windows before capture, including the live window inside its GPUI update.
pub fn hide_all_for_capture(invoking: &Window, cx: &mut gpui_kit::App) -> Result<HiddenWindows, String> {
    let invoking_handle = invoking.window_handle();
    let windows = cx.windows();
    let focused = if capture_window_has_focus(invoking) {
        Some(invoking_handle)
    } else {
        windows.iter().copied().filter(|&handle| handle != invoking_handle).find(|handle| {
            handle.update(cx, |_, window, _| capture_window_has_focus(window)).unwrap_or(false)
        })
    };
    let result = hide_capture_windows(invoking_handle, windows, focused, |handle| {
        if handle == invoking_handle {
            hide_capture_window(invoking)
        } else {
            handle.update(cx, |_, window, _| hide_capture_window(window))
                .map_err(|_| capture_hide_error())?
        }
    });
    match result {
        Ok(hidden) => Ok(hidden),
        Err((hidden, error)) => {
            restore_capture_windows(cx, hidden, Some(invoking));
            Err(error)
        }
    }
}

/// Bring back the windows hidden by the matching capture and reactivate the original focus once.
pub fn restore_all_after_capture(cx: &mut gpui_kit::App, hidden: HiddenWindows) {
    restore_capture_windows(cx, hidden, None);
}

fn restore_capture_windows(cx: &mut gpui_kit::App, hidden: HiddenWindows, invoking: Option<&Window>) {
    hidden.restore(|handle, activate| {
        let action = if activate { activate_capture_window } else { show_capture_window };
        if let Some(window) = invoking.filter(|window| window.window_handle() == handle) {
            action(window);
        } else {
            let _ = handle.update(cx, |_, window, _| action(window));
        }
    });
}

fn capture_hide_error() -> String {
    tr("Could not hide every MiRef window for screen capture.").into_owned()
}

#[cfg(target_os = "macos")]
fn appkit_window(window: &Window) -> Option<objc2::rc::Retained<objc2_app_kit::NSWindow>> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
    // SAFETY: GPUI exposes a live NSView on the main thread for the borrowed Window.
    unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() }.window()
}

#[cfg(target_os = "macos")]
fn capture_window_has_focus(window: &Window) -> bool {
    use objc2::{class, msg_send, runtime::{AnyObject, Bool}};
    appkit_window(window).is_some_and(|native| {
        // SAFETY: AppKit queries run on the main thread.
        unsafe {
            let app: &AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let active: Bool = msg_send![app, isActive];
            active.as_bool() && native.isKeyWindow()
        }
    })
}

#[cfg(target_os = "windows")]
fn capture_window_has_focus(window: &Window) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    imp::window_hwnd_raw(window).is_some_and(|hwnd| {
        // SAFETY: querying the foreground HWND takes no arguments.
        hwnd == unsafe { GetForegroundWindow() } as isize
    })
}

#[cfg(target_os = "linux")]
fn capture_window_has_focus(_window: &Window) -> bool { false }

#[cfg(target_os = "macos")]
fn hide_capture_window(window: &Window) -> Result<bool, String> {
    let native = appkit_window(window).ok_or_else(capture_hide_error)?;
    if !native.isVisible() || native.isMiniaturized() {
        return Ok(false);
    }
    if native.styleMask().contains(objc2_app_kit::NSWindowStyleMask::FullScreen) {
        return Err(tr("Exit full screen before capturing a screen region.").into_owned());
    }
    native.orderOut(None);
    if native.isVisible() { Err(capture_hide_error()) } else { Ok(true) }
}

#[cfg(target_os = "macos")]
fn show_capture_window(window: &Window) {
    if let Some(native) = appkit_window(window) {
        native.orderFrontRegardless();
    }
}

#[cfg(target_os = "macos")]
fn activate_capture_window(window: &Window) {
    use objc2::{class, msg_send, runtime::{AnyObject, Bool}};
    if let Some(native) = appkit_window(window) {
        native.makeKeyAndOrderFront(None);
        // SAFETY: the shared AppKit application and its window are used on the main thread.
        unsafe {
            let app: &AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![app, activateIgnoringOtherApps: Bool::YES];
        }
    }
}

#[cfg(target_os = "windows")]
fn hide_capture_window(window: &Window) -> Result<bool, String> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindow, IsWindowVisible, SW_HIDE, ShowWindow,
    };
    let hwnd = imp::window_hwnd_raw(window).ok_or_else(capture_hide_error)? as HWND;
    // SAFETY: this is the native handle of the window currently borrowed on the UI thread.
    unsafe {
        if IsWindow(hwnd) == 0 {
            return Err(capture_hide_error());
        }
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return Ok(false);
        }
        ShowWindow(hwnd, SW_HIDE);
        if IsWindowVisible(hwnd) == 0 { Ok(true) } else { Err(capture_hide_error()) }
    }
}

#[cfg(target_os = "windows")]
fn show_capture_window(window: &Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOWNA, ShowWindow};
    if let Some(hwnd) = imp::window_hwnd_raw(window) {
        // SAFETY: the handle comes from a live Window on the UI thread.
        unsafe { ShowWindow(hwnd as _, SW_SHOWNA) };
    }
}

#[cfg(target_os = "windows")]
fn activate_capture_window(window: &Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    if let Some(hwnd) = imp::window_hwnd_raw(window) {
        // SAFETY: the handle comes from a live Window on the UI thread.
        unsafe { SetForegroundWindow(hwnd as _) };
    }
}

#[cfg(target_os = "linux")]
fn hide_capture_window(_window: &Window) -> Result<bool, String> {
    Err(tr("Screen capture is unavailable because this desktop cannot hide MiRef windows.").into_owned())
}

#[cfg(target_os = "linux")]
fn show_capture_window(_window: &Window) {}

#[cfg(target_os = "linux")]
fn activate_capture_window(_window: &Window) {}

// ---------------------------------------------------------------------------
// Open URL, reveal path & file dialogs
// ---------------------------------------------------------------------------

/// Open a web URL in the default system browser.
pub fn open_url(url: &str, cx: &mut Context<crate::Studio>) {
    imp::open_url(url, cx);
}

/// Reveal a local file or folder in the OS file manager (Finder / Explorer).
#[allow(dead_code)]
pub fn reveal_path(path: &Path) {
    imp::reveal_path(path);
}

/// Open a native file picker filtered to `extensions`, starting in `start` when given.
pub fn open_file_dialog(
    extensions: &[String],
    multiple: bool,
    start: Option<PathBuf>,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    imp::open_file_dialog(extensions, multiple, start)
}

/// Open a native folder picker for selecting a directory.
pub fn open_folder_dialog() -> async_channel::Receiver<Option<PathBuf>> {
    imp::open_folder_dialog()
}

/// Open a native file picker owned by `window`, filtered to `extensions`.
#[allow(dead_code)]
pub fn open_file_dialog_for_window(
    window: Option<&Window>,
    extensions: &[String],
    multiple: bool,
    start: Option<PathBuf>,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    #[cfg(target_os = "macos")]
    {
        match window {
            Some(window) => open_macos_sheet(window, extensions, multiple, start, false, Some),
            None => imp::open_file_dialog(extensions, multiple, start),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        imp::open_file_dialog_for_window(window, extensions, multiple, start)
    }
}

/// Open a native folder picker owned by `window`.
#[allow(dead_code)]
pub fn open_folder_dialog_for_window(
    window: Option<&Window>,
) -> async_channel::Receiver<Option<PathBuf>> {
    #[cfg(target_os = "macos")]
    {
        match window {
            Some(window) => open_macos_sheet(window, &[], false, None, true, |paths| paths.into_iter().next()),
            None => imp::open_folder_dialog(),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        imp::open_folder_dialog_for_window(window)
    }
}

#[cfg(target_os = "macos")]
fn open_macos_sheet<T: 'static>(
    window: &Window,
    extensions: &[String],
    multiple: bool,
    start: Option<PathBuf>,
    folder: bool,
    selection: impl Fn(Vec<PathBuf>) -> Option<T> + 'static,
) -> async_channel::Receiver<Option<T>> {
    use block2::RcBlock;
    use objc2::{class, msg_send, rc::Retained, runtime::{AnyClass, AnyObject, Bool}};
    use objc2_foundation::{NSArray, NSString, NSURL};

    let (tx, rx) = async_channel::bounded(1);
    let Some(owner) = appkit_window(window) else { return rx };
    // SAFETY: AppKit panels and their completion handlers run on the main thread.
    unsafe {
        let panel: Option<Retained<AnyObject>> = msg_send![class!(NSOpenPanel), openPanel];
        let Some(panel) = panel else { return rx };
        let _: () = msg_send![&*panel, setCanChooseDirectories: Bool::new(folder)];
        let _: () = msg_send![&*panel, setCanChooseFiles: Bool::new(!folder)];
        let _: () = msg_send![&*panel, setAllowsMultipleSelection: Bool::new(multiple)];
        let _: () = msg_send![&*panel, setCanCreateDirectories: Bool::YES];
        let _: () = msg_send![&*panel, setResolvesAliases: Bool::new(folder)];
        if let Some(url) = start.and_then(NSURL::from_directory_path) {
            let _: () = msg_send![&*panel, setDirectoryURL: &*url];
        }
        let extensions: Vec<_> = extensions.iter()
            .map(|ext| ext.trim().trim_start_matches('.'))
            .filter(|ext| !ext.is_empty())
            .map(NSString::from_str)
            .collect();
        if !extensions.is_empty() {
            let mut types: Vec<Retained<AnyObject>> = Vec::new();
            if let Some(ut_type) = AnyClass::get(c"UTType") {
                types.extend(extensions.iter().filter_map(|ext| {
                    let ty: Option<Retained<AnyObject>> = msg_send![ut_type, typeWithFilenameExtension: &**ext];
                    ty
                }));
            }
            if types.is_empty() {
                let extensions = NSArray::from_retained_slice(&extensions);
                let _: () = msg_send![&*panel, setAllowedFileTypes: &*extensions];
            } else {
                let types = NSArray::from_retained_slice(&types);
                let _: () = msg_send![&*panel, setAllowedContentTypes: &*types];
            }
        }
        let output = panel.clone();
        let handler = RcBlock::new(move |response: isize| {
            let result = if response == 1 { // NSModalResponseOK
                let urls: Retained<NSArray<NSURL>> = msg_send![&*output, URLs];
                selection(urls.iter()
                    .filter(|url| url.isFileURL())
                    .filter_map(|url| url.to_file_path())
                    .collect())
            } else {
                None
            };
            let _ = tx.try_send(result);
        });
        let _: () = msg_send![&*panel, beginSheetModalForWindow: &*owner, completionHandler: &*handler];
    }
    rx
}

/// Open a native save dialog owned by `window` with an initial folder and suggested filename.
///
/// Not available on macOS, which saves through the board/app export flows instead.
#[cfg(any(target_os = "windows", target_os = "linux"))]
#[allow(dead_code)]
pub fn save_file_dialog_for_window(
    window: Option<&Window>,
    dir: &Path,
    suggested_name: &str,
) -> async_channel::Receiver<Option<PathBuf>> {
    imp::save_file_dialog_for_window(window, dir, suggested_name)
}

/// Open a native save dialog with initial folder and suggested filename on Windows and Linux.
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub fn save_file_dialog(
    dir: &Path,
    suggested_name: &str,
) -> async_channel::Receiver<Option<PathBuf>> {
    imp::save_file_dialog(dir, suggested_name)
}

/// Whether the OS firewall appears to block local LAN discovery/connections for this executable.
#[cfg(target_os = "windows")]
pub fn lan_firewall_blocked() -> bool {
    imp::lan_firewall_blocked()
}

// ---------------------------------------------------------------------------
// Updater host integration
// ---------------------------------------------------------------------------

/// Notify the native updater helper that the updated app started and rendered healthily.
pub fn report_update_health() {
    imp::report_update_health();
}

/// Whether this installation supports verified in-place replacement.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn can_install_update_in_place() -> bool {
    imp::can_install_update_in_place()
}

/// Download, verify, and stage an update archive into `root`.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn stage_update(
    root: &Path,
    release: &VerifiedRelease,
    on_progress: impl FnMut(u64, u64),
) -> anyhow::Result<tempfile::TempDir> {
    imp::stage_update(root, release, on_progress)
}

/// Launch the native updater handoff for a staged update.
pub fn apply_staged_update(stage: &Path, release: &VerifiedRelease) -> anyhow::Result<(std::process::Child, PathBuf)> {
    imp::apply_staged_update(stage, release)
}

/// Clean up any platform-specific mount inside a stale update stage directory before removal.
pub fn cleanup_stale_update_mount(stage_dir: &Path) -> anyhow::Result<()> {
    imp::cleanup_stale_update_mount(stage_dir)
}

// ---------------------------------------------------------------------------
// Device local time offset
// ---------------------------------------------------------------------------

/// Return the local timezone offset from UTC (`local - UTC`) in milliseconds at `now_secs`.
pub fn local_utc_offset_ms(now_secs: i64) -> i64 {
    imp::local_utc_offset_ms(now_secs)
}

#[cfg(test)]
mod tests {
    use super::{InteractiveRect, should_pass_through};

    /// A `w` × `h` JPEG whose EXIF says to turn it (`orientation`).
    fn jpeg_with_exif_orientation(w: u32, h: u32, orientation: u16) -> Vec<u8> {
        let mut raw = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(w, h, image::Rgb([120, 160, 200])).write_to(&mut raw, image::ImageFormat::Jpeg).unwrap();
        let jpeg = raw.into_inner();
        let mut exif = b"Exif\0\0II".to_vec();
        exif.extend_from_slice(&42u16.to_le_bytes());
        exif.extend_from_slice(&8u32.to_le_bytes());
        exif.extend_from_slice(&1u16.to_le_bytes());
        exif.extend_from_slice(&0x0112u16.to_le_bytes());
        exif.extend_from_slice(&3u16.to_le_bytes());
        exif.extend_from_slice(&1u32.to_le_bytes());
        exif.extend_from_slice(&orientation.to_le_bytes());
        exif.extend_from_slice(&[0; 6]);
        let mut out = jpeg[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&exif);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn compat_png_needs_a_readable_header_and_comes_out_upright() {
        // No parsable size means no pixel cap could hold: never decoded.
        let jpeg = jpeg_with_exif_orientation(4, 2, 6);
        assert_eq!(super::compat_png(&jpeg[..jpeg.len().min(40)]), None);
        let dims = |png: Vec<u8>| image::load_from_memory(&png).map(|i| (i.width(), i.height())).unwrap();
        assert_eq!(super::compat_png(&jpeg).map(dims), Some((2, 4)));
        // ImageIO (HEIC on macOS) bakes the orientation in too.
        #[cfg(target_os = "macos")]
        assert_eq!(super::imp::native_compat_png(&jpeg, 4).map(dims), Some((2, 4)));
    }

    #[test]
    fn window_host_drop_hooks_remain_owned_until_the_last_guard_is_released() {
        let mut windows = super::HostDropWindows::default();
        let host = 1u64.into();
        let other = 2u64.into();
        windows.add(host);
        windows.add(other);
        windows.add(host);
        windows.remove(host);
        assert!(windows.owns(host));
        windows.remove(host);
        assert!(!windows.owns(host));
        assert!(windows.owns(other));
    }

    #[test]
    fn linux_restore_clamps_a_titlebar_even_when_the_window_center_is_on_screen() {
        let displays = [(0, 0., 0., 1920., 1040.), (1, -1280., 24., 1280., 840.)];
        let (rect, display) = super::clamp_to_work_area([-1240., -300., 1000., 800.], &displays);
        assert_eq!(rect, [-1240., 24., 1000., 800.]);
        assert_eq!(display, Some(1));
    }

    #[test]
    fn linux_restore_fits_an_oversized_window_on_the_fallback_display() {
        let displays = [(0, 20., 30., 1000., 720.)];
        let (rect, display) = super::clamp_to_work_area([5000., 5000., 1600., 1200.], &displays);
        assert_eq!(rect, [20., 30., 1000., 720.]);
        assert_eq!(display, Some(0));
    }

    #[test]
    fn capture_includes_the_live_invoker_and_restores_only_hidden_windows() {
        let mut attempted = Vec::new();
        let hidden = super::hide_capture_windows("invoking", ["minimized", "focused"], Some("focused"), |window| {
            attempted.push(window);
            Ok(window != "minimized")
        }).unwrap();
        assert_eq!(attempted, ["invoking", "minimized", "focused"]);

        let mut restored = Vec::new();
        hidden.restore(|window, activate| restored.push((window, activate)));
        assert_eq!(restored, [("invoking", false), ("focused", false), ("focused", true)]);
    }

    #[test]
    fn an_unavailable_capture_window_rolls_back_before_starting_capture() {
        let mut attempted = Vec::new();
        let (hidden, error) = super::hide_capture_windows(1, [1, 2, 3], Some(1), |window| {
            attempted.push(window);
            if window == 2 { Err("Window cannot be hidden".into()) } else { Ok(true) }
        }).unwrap_err();
        assert_eq!(error, "Window cannot be hidden");
        assert_eq!(attempted, [1, 2]);

        let mut restored = Vec::new();
        hidden.restore(|window, activate| restored.push((window, activate)));
        assert_eq!(restored, [(1, false), (1, true)]);
    }

    #[test]
    fn restored_window_rect_round_trips_without_a_display_id() {
        let rect = super::WindowRect {
            x: -120.0,
            y: 480.5,
            width: 1440.0,
            height: 900.0,
            maximized: true,
            display_uuid: None,
        };
        let json = serde_json::to_string(&rect).unwrap();
        assert!(!json.contains("display_uuid"), "macOS/Linux persist no Windows display id: {json}");
        assert_eq!(serde_json::from_str::<super::WindowRect>(&json).unwrap(), rect);
    }

    #[test]
    fn click_through_passes_outside_rects_and_blocks_inside() {
        let rects = [
            InteractiveRect { x: 100.0, y: 12.0, width: 320.0, height: 40.0 },
            InteractiveRect { x: 200.0, y: 500.0, width: 180.0, height: 36.0 },
        ];
        // Click-through off: never pass through, regardless of cursor position.
        assert!(!should_pass_through(false, &rects, 0.0, 0.0));
        assert!(!should_pass_through(false, &rects, 150.0, 20.0));

        // Click-through on, inside first or second interactive rect -> stays clickable (no pass-through).
        assert!(!should_pass_through(true, &rects, 100.0, 12.0));
        assert!(!should_pass_through(true, &rects, 250.0, 30.0));
        assert!(!should_pass_through(true, &rects, 250.0, 520.0));

        // Exclusive right/bottom edges pass through; empty rects pass through.
        assert!(should_pass_through(true, &rects, 420.0, 30.0));
        assert!(should_pass_through(true, &rects, 150.0, 52.0));
        assert!(should_pass_through(true, &rects, 10.0, 10.0));
        assert!(should_pass_through(true, &[], 150.0, 20.0));

        // Degenerate zero-size rect never captures clicks.
        let empty = [InteractiveRect { x: 50.0, y: 50.0, width: 0.0, height: 40.0 }];
        assert!(should_pass_through(true, &empty, 50.0, 60.0));
    }

    #[test]
    fn a_screenshot_file_deleted_after_the_drop_is_still_read() {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join("TemporaryItems").join("NSIRD_screencaptureui_x");
        std::fs::create_dir_all(&staging).unwrap();
        let shot = staging.join("Screenshot 1.png");
        std::fs::write(&shot, b"png bytes").unwrap();
        let other = root.path().join("keep.png");
        std::fs::write(&other, b"other").unwrap();
        let mut snapshot = super::SyncSnapshot {
            items: vec![super::SyncItem { local_paths: vec![shot.clone(), other.clone()], ..Default::default() }],
        };
        let kept = snapshot.keep_transient_paths().expect("a folder for the kept file");
        std::fs::remove_dir_all(&staging).unwrap(); // the drag ended
        assert_eq!(snapshot.items[0].local_paths[1], other, "ordinary files are read in place");
        let payload = snapshot.finish_with_files(Vec::new(), Vec::new(), None, false);
        assert!(payload.errors.is_empty(), "{:?}", payload.errors);
        assert_eq!(payload.items[0].local_files[0].bytes, b"png bytes");
        assert_eq!(payload.items[0].local_files[0].name, "Screenshot 1.png");
        std::fs::remove_dir_all(kept).unwrap();
    }

    #[test]
    fn pureref_payload_never_triggers_a_local_file_read() {
        // A path named inside the payload is not a file reference from the OS: it is never read.
        let raw = include_bytes!("../../../../crates/ref-pur/tests/fixtures/pureref-clip.bin").to_vec();
        let snapshot = super::SyncSnapshot {
            items: vec![super::SyncItem { pureref_binary: Some(raw), ..Default::default() }],
        };
        assert!(!snapshot.is_empty());
        assert!(!snapshot.has_local_paths());
        assert_eq!(super::clipboard_image_cap(true), super::MAX_PUREREF_COMPANION_IMAGE_BYTES);

        // Bounded reader keeps up to `max` and refuses more.
        assert_eq!(super::read_bounded(&b"abcd"[..], 4).unwrap(), b"abcd");
        assert!(super::read_bounded(&b"abcde"[..], 4).is_none());
    }
}
