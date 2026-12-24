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

/// Whether Windows has disabled animation effects.
#[cfg(target_os = "windows")]
pub fn reduced_motion() -> bool {
    use ::windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    use ::windows::core::BOOL;

    let mut enabled = BOOL(0);
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(std::ptr::from_mut(&mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    result.is_err() || !enabled.as_bool()
}

/// Whether the OS asks for reduced motion (not read on this platform yet).
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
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
    /// An OS file drop carrying the non-transient local paths alongside the resolved payload so
    /// Link mode keeps exact OS file provenance (never set for paste, promises or temp copies).
    DroppedWithPaths { payload: DropPayload, paths: Vec<PathBuf> },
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

    /// Real OS file paths from this drag (excludes transient folders like macOS screenshot drops).
    pub(crate) fn linkable_local_paths(&self) -> Vec<PathBuf> {
        self.items
            .iter()
            .flat_map(|item| item.local_paths.iter())
            .filter(|path| !is_transient_drop_path(path))
            .cloned()
            .collect()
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
pub fn render_window_controls(
    window: &Window,
    hidden: bool,
    explicit_locked: bool,
) -> Option<gpui_kit::AnyElement> {
    imp::render_window_controls(window, hidden, explicit_locked)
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
        let _ = default_size; // Windows clamps onto the saved display, not a default size.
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
    let id = window.window_handle().window_id();
    LOCKED_WINDOWS.with(|set| { set.borrow_mut().remove(&id); });
    MAXIMIZE_OVER_TASKBAR.with(|set| { set.borrow_mut().remove(&id); });
    RESIZE_BORDER_WIDTHS.with(|map| { map.borrow_mut().remove(&id); });
    FOCUS_ON_DROP.with(|map| { map.borrow_mut().remove(&id); });
    #[cfg(target_os = "macos")]
    imp::unregister_window(window);
    #[cfg(target_os = "windows")]
    imp::detach_canvas(window);
    #[cfg(target_os = "linux")]
    imp::unregister_window(window);
}

/// Ensure the platform canvas host matches the parent window's client bounds.
pub fn sync_canvas_bounds(window: &Window) {
    imp::sync_canvas_bounds(window);
}

/// Toggle OS rounded window corners and PureRef-style square borderless chrome (`#119`: `windowStyle` setting).
/// On Windows 11 uses `DWMWA_WINDOW_CORNER_PREFERENCE` (`DWMWCP_ROUND` / `DWMWCP_DONOTROUND`) and
/// `DWMWA_BORDER_COLOR` (`DWMWA_COLOR_DEFAULT` / `DWMWA_COLOR_NONE`); on macOS switches between
/// titled rounded chrome with shadow and a borderless resizable square window without shadow.
#[allow(dead_code)]
pub fn set_rounded_corners(window: &Window, rounded: bool) {
    imp::set_rounded_corners(window, rounded);
}

#[cfg(target_os = "macos")]
pub(crate) use macos::window_display;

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

/// Minimize the window to the taskbar/dock.
///
/// Windows re-asserts the minimize style first: `ShowWindow(SW_MINIMIZE)` is a no-op (and `IsIconic`
/// stays false) for a window without `WS_MINIMIZEBOX`, which a failed fullscreen-style restore can
/// leave behind.
pub fn minimize_window(window: &Window) {
    imp::minimize_window(window)
}

/// Toggle the window between maximized and restored bounds (no-op while the window is locked).
pub fn toggle_maximize_window(window: &Window, cx: &mut gpui_kit::App) {
    if window_locked(window) {
        return;
    }
    imp::toggle_maximize_window(window, cx);
}

/// Minimum, maximum, and default logical resize border width (`#133`, matches `settings.rs`).
#[allow(dead_code)]
pub const MIN_RESIZE_BORDER_WIDTH: u32 = 2;
#[allow(dead_code)]
pub const MAX_RESIZE_BORDER_WIDTH: u32 = 24;
#[allow(dead_code)]
pub const DEFAULT_RESIZE_BORDER_WIDTH: u32 = 10;

/// Clamp a configured resize border width to `[2, 24]` logical pixels.
#[allow(dead_code)]
pub fn clamp_resize_border_width(width: u32) -> u32 {
    width.clamp(MIN_RESIZE_BORDER_WIDTH, MAX_RESIZE_BORDER_WIDTH)
}

/// Outer resize border hit-test result for frameless windows (`#133`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Hit-test screen point `pt` against the outer `border_px` band of `rect = [left, top, right, bottom]`.
#[allow(dead_code)]
pub fn hit_test_resize_border(rect: [i32; 4], pt: [i32; 2], border_px: i32) -> Option<ResizeEdge> {
    let [left, top, right, bottom] = rect;
    let [x, y] = pt;
    let w = right.saturating_sub(left);
    let h = bottom.saturating_sub(top);
    if border_px <= 0 || w <= 0 || h <= 0 || x < left || x >= right || y < top || y >= bottom {
        return None;
    }
    let b = border_px.min(w / 2).min(h / 2).max(1);
    let on_left = x < left + b;
    let on_right = x >= right - b;
    let on_top = y < top + b;
    let on_bottom = y >= bottom - b;
    match (on_left, on_right, on_top, on_bottom) {
        (true, _, true, _) => Some(ResizeEdge::TopLeft),
        (_, true, true, _) => Some(ResizeEdge::TopRight),
        (true, _, _, true) => Some(ResizeEdge::BottomLeft),
        (_, true, _, true) => Some(ResizeEdge::BottomRight),
        (true, _, _, _) => Some(ResizeEdge::Left),
        (_, true, _, _) => Some(ResizeEdge::Right),
        (_, _, true, _) => Some(ResizeEdge::Top),
        (_, _, _, true) => Some(ResizeEdge::Bottom),
        _ => None,
    }
}

/// A `WM_NCHITTEST` outcome, translated to platform-neutral terms so the resize/caption rules can be
/// tested off Windows.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitTest {
    Client,
    Caption,
    Minimize,
    Maximize,
    Close,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    /// Any other non-client code (menu, border, transparent, ...) — left untouched.
    Other,
}

impl HitTest {
    /// Whether this is one of the eight sizing-border results.
    #[allow(dead_code)]
    pub const fn is_resize(self) -> bool {
        matches!(
            self,
            Self::Left
                | Self::Right
                | Self::Top
                | Self::Bottom
                | Self::TopLeft
                | Self::TopRight
                | Self::BottomLeft
                | Self::BottomRight
        )
    }

    /// Whether this is one of the three caption buttons.
    #[allow(dead_code)]
    pub const fn is_caption_button(self) -> bool {
        matches!(self, Self::Minimize | Self::Maximize | Self::Close)
    }
}

#[allow(dead_code)]
impl From<ResizeEdge> for HitTest {
    fn from(edge: ResizeEdge) -> Self {
        match edge {
            ResizeEdge::Left => Self::Left,
            ResizeEdge::Right => Self::Right,
            ResizeEdge::Top => Self::Top,
            ResizeEdge::Bottom => Self::Bottom,
            ResizeEdge::TopLeft => Self::TopLeft,
            ResizeEdge::TopRight => Self::TopRight,
            ResizeEdge::BottomLeft => Self::BottomLeft,
            ResizeEdge::BottomRight => Self::BottomRight,
        }
    }
}

/// Window movement/resize lock state, separating `lockWindowMaximized` from explicit `LockWindow`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowLock {
    /// Blocks moving, border resizing and maximizing (`explicit_locked || (maximized && lockWindowMaximized)`).
    pub move_locked: bool,
    /// User explicitly enabled `Action::LockWindow` (`#129`), which also blocks restore from maximized.
    pub explicit_locked: bool,
}

impl WindowLock {
    /// Whether movement and edge resizing are blocked.
    pub const fn is_locked(self) -> bool {
        self.move_locked || self.explicit_locked
    }
}

/// Win32 `WM_SYSCOMMAND` constants (`winuser.h`), kept target-independent for unit testing.
#[allow(dead_code)]
pub const SC_CMD_SIZE: usize = 0xF000;
#[allow(dead_code)]
pub const SC_CMD_MOVE: usize = 0xF010;
#[allow(dead_code)]
pub const SC_CMD_MAXIMIZE: usize = 0xF030;
#[allow(dead_code)]
pub const SC_CMD_RESTORE: usize = 0xF120;

/// Whether `WM_SYSCOMMAND` (`wparam & 0xFFF0`) must be suppressed (`return 0`) for `lock`.
///
/// - `SC_MOVE` / `SC_SIZE` / `SC_MAXIMIZE` are always blocked while locked.
/// - `SC_RESTORE` from minimized (`iconic`) stays allowed so a locked window is never stuck in the
///   taskbar. Restoring a maximized (`zoomed`) window stays allowed under `lockWindowMaximized`
///   (`Win+Down` / System Menu -> Restore), and is blocked under explicit `Action::LockWindow`.
#[allow(dead_code)]
pub const fn block_syscommand(cmd: usize, lock: WindowLock, iconic: bool, zoomed: bool) -> bool {
    if !lock.is_locked() {
        return false;
    }
    if cmd == SC_CMD_MOVE || cmd == SC_CMD_SIZE || cmd == SC_CMD_MAXIMIZE {
        return true;
    }
    if cmd == SC_CMD_RESTORE {
        return !iconic && (lock.explicit_locked || !zoomed);
    }
    false
}

/// Resolve a frameless window's `WM_NCHITTEST` result.
///
/// - A locked window reports `Client` for the caption drag, maximize and every sizing border, so
///   dragging neither moves nor resizes it (`Lock window`); Minimize and Close stay reachable.
///   Under `lockWindowMaximized` (without explicit `LockWindow`), restoring an already-maximized
///   window via its Restore caption button stays reachable.
/// - Otherwise caption buttons (`Minimize`/`Maximize`/`Close`) win: they sit inside the resize band
///   of the top-right corner, and Windows only sends the NC press (and therefore only runs
///   minimise/maximise/close) when the hit test says so.
/// - A maximized window keeps the native result (it cannot be resized; Windows handles un-maximise).
/// - Otherwise the configured `border_px` band wins. **A native sizing-border hit is never turned
///   into `Client`**: when the configured band is thinner than the frame Windows itself reports
///   (e.g. `resizeBorderWidth = 2`), doing so made the outer edge dead — neither resize nor client —
///   and the window could not be resized at all.
#[allow(dead_code)]
pub fn resolve_hit_test(
    native: HitTest,
    lock: WindowLock,
    maximized: bool,
    rect: [i32; 4],
    pt: [i32; 2],
    border_px: i32,
) -> HitTest {
    if lock.is_locked() {
        return match native {
            HitTest::Maximize if maximized && !lock.explicit_locked => HitTest::Maximize,
            HitTest::Caption | HitTest::Maximize => HitTest::Client,
            native if native.is_resize() => HitTest::Client,
            native => native,
        };
    }
    if native.is_caption_button() {
        return native;
    }
    if maximized {
        return native;
    }
    match hit_test_resize_border(rect, pt, border_px) {
        Some(edge) => HitTest::from(edge),
        None => native,
    }
}

/// `WS_*` window-style bits needed for a frameless top-level window to be resizable and minimizable.
/// The values are the stable Win32 ABI constants (`winuser.h`).
#[allow(dead_code)]
pub const WS_STYLE_SYSMENU: u32 = 0x0008_0000;
#[allow(dead_code)]
pub const WS_STYLE_THICKFRAME: u32 = 0x0004_0000;
#[allow(dead_code)]
pub const WS_STYLE_MINIMIZEBOX: u32 = 0x0002_0000;
#[allow(dead_code)]
pub const WS_STYLE_MAXIMIZEBOX: u32 = 0x0001_0000;
#[allow(dead_code)]
pub const WS_STYLE_POPUP: u32 = 0x8000_0000;
#[allow(dead_code)]
pub const WS_EX_STYLE_TOOLWINDOW: u32 = 0x0000_0080;

/// Window styles a frameless, movable top-level window needs for mouse resize and minimize.
///
/// Windows cannot resize a window without `WS_THICKFRAME` and cannot minimize one without
/// `WS_MINIMIZEBOX` (`ShowWindow(SW_MINIMIZE)` and `IsIconic` both stay put). Both are normally set
/// when gpui creates the window; a fullscreen round trip strips them and a failed restore would
/// leave the window permanently unresizable and unminimizable, so the shell re-asserts them before
/// it installs the hit-test border and before it minimizes. Returns the corrected style, or `None`
/// when the window is not a normal top-level window (popups/tool windows such as per-image overlays
/// must keep their borderless style) or already has every bit.
#[allow(dead_code)]
pub fn chrome_style_bits(style: u32, ex_style: u32) -> Option<u32> {
    if style & WS_STYLE_POPUP != 0 || ex_style & WS_EX_STYLE_TOOLWINDOW != 0 {
        return None;
    }
    let wanted = WS_STYLE_SYSMENU | WS_STYLE_THICKFRAME | WS_STYLE_MINIMIZEBOX | WS_STYLE_MAXIMIZEBOX;
    (style & wanted != wanted).then_some(style | wanted)
}

thread_local! {
    /// Windows whose geometry is locked (`Lock window`), for every platform's move/zoom paths.
    static LOCKED_WINDOWS: std::cell::RefCell<std::collections::HashSet<gpui_kit::WindowId>> =
        std::cell::RefCell::default();
    /// Windows configured to maximize over the taskbar / in their own Space (`#130`).
    static MAXIMIZE_OVER_TASKBAR: std::cell::RefCell<std::collections::HashSet<gpui_kit::WindowId>> =
        std::cell::RefCell::default();
    /// Per-window logical resize border widths (`#133`).
    static RESIZE_BORDER_WIDTHS: std::cell::RefCell<HashMap<gpui_kit::WindowId, u32>> =
        std::cell::RefCell::default();
    /// Per-window `focusOnDrop` preference (`#128`, defaults to `true`).
    static FOCUS_ON_DROP: std::cell::RefCell<HashMap<gpui_kit::WindowId, bool>> =
        std::cell::RefCell::default();
}

/// Configure whether maximizing `window` covers the taskbar (Windows) or enters its own Space (macOS, `#130`).
#[allow(dead_code)]
pub fn set_maximize_over_taskbar(window: &Window, over_taskbar: bool) {
    let id = window.window_handle().window_id();
    MAXIMIZE_OVER_TASKBAR.with(|set| {
        let mut set = set.borrow_mut();
        if over_taskbar { set.insert(id) } else { set.remove(&id) }
    });
    imp::set_maximize_over_taskbar(window, over_taskbar);
}

/// Whether `window` is configured to maximize over the taskbar / in its own Space (`#130`).
#[allow(dead_code)]
pub fn maximize_over_taskbar(window: &Window) -> bool {
    let id = window.window_handle().window_id();
    MAXIMIZE_OVER_TASKBAR.with(|set| set.borrow().contains(&id))
}

/// Configure the outer edge resize hit-test width in logical pixels (`#133`, clamped to `2..=24`).
#[allow(dead_code)]
pub fn set_resize_border_width(window: &Window, width_px: u32) {
    let width = clamp_resize_border_width(width_px);
    let id = window.window_handle().window_id();
    RESIZE_BORDER_WIDTHS.with(|map| {
        map.borrow_mut().insert(id, width);
    });
    imp::set_resize_border_width(window, width);
}

/// Current configured logical resize border width for `window` (`#133`, default `10`).
#[allow(dead_code)]
pub fn resize_border_width(window: &Window) -> u32 {
    let id = window.window_handle().window_id();
    RESIZE_BORDER_WIDTHS.with(|map| map.borrow().get(&id).copied().unwrap_or(DEFAULT_RESIZE_BORDER_WIDTH))
}

/// Configure whether external file/image drops activate and focus `window` (`#128`, default `true`).
pub fn set_focus_on_drop(window: &Window, enabled: bool) {
    let id = window.window_handle().window_id();
    FOCUS_ON_DROP.with(|map| {
        map.borrow_mut().insert(id, enabled);
    });
}

/// Whether external file/image drops should focus `window` (`#128`, default `true`).
pub fn focus_on_drop(window: &Window) -> bool {
    let id = window.window_handle().window_id();
    FOCUS_ON_DROP.with(|map| map.borrow().get(&id).copied().unwrap_or(true))
}

/// Activate and bring `window` to the foreground (used when `focusOnDrop` is enabled, `#128`).
pub fn focus_window(window: &Window) {
    imp::focus_window(window);
}

/// Query the live content/client area's top-left origin in global logical screen coordinates.
/// Unlike [`query_window_bounds`] (which returns restored pre-maximize/pre-fullscreen geometry for
/// session persistence), this always reflects the window's live on-screen position.
pub fn content_screen_origin(window: &Window) -> Option<[f64; 2]> {
    imp::content_screen_origin(window)
}

/// Drain a one-time platform notice (such as the Wayland window-stacking notice, `#100`).
#[allow(dead_code)]
pub fn take_platform_notice() -> Option<String> {
    imp::take_platform_notice()
}

/// Sync Windows `.pur` file association (`#170`) and Explorer thumbnail handler (`#171`) registry
/// entries under `HKCU\Software\Classes`. No-op on macOS and Linux.
#[allow(dead_code)]
pub fn sync_pur_assoc(file_assoc: bool, thumbnails: bool) -> Result<(), String> {
    imp::sync_pur_assoc(file_assoc, thumbnails)
}

/// Lock or unlock native window movement and border resizing for `window`.
pub fn set_window_locked(window: &Window, locked: bool) {
    set_window_lock(window, WindowLock { move_locked: locked, explicit_locked: false });
}

/// Apply split window lock (`move_locked` vs explicit `LockWindow`) for `window`.
pub fn set_window_lock(window: &Window, lock: WindowLock) {
    let locked = lock.is_locked();
    let id = window.window_handle().window_id();
    LOCKED_WINDOWS.with(|set| {
        let mut set = set.borrow_mut();
        if locked { set.insert(id) } else { set.remove(&id) }
    });
    #[cfg(target_os = "windows")]
    imp::set_window_lock(window, lock);
    #[cfg(not(target_os = "windows"))]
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

/// Least width of title bar that must sit on a display so the window can still be dragged.
const REACHABLE_TITLE_W: f32 = 120.0;

/// A frame for a window whose title bar is on no display any more (a display was unplugged or
/// changed resolution), or `None` while it is still reachable. The window moves onto the display it
/// overlaps most (else the first) and shrinks to fit its work area. All rects are `[x, y, w, h]`
/// in global top-left logical points.
pub(crate) fn reachable_frame(frame: [f32; 4], work_areas: &[[f32; 4]], titlebar_h: f32) -> Option<[f32; 4]> {
    let [x, y, w, h] = frame;
    if !frame.iter().all(|v| v.is_finite()) || w < 1.0 || h < 1.0 || work_areas.is_empty() {
        return None;
    }
    let reachable = work_areas.iter().any(|&[ax, ay, aw, ah]| {
        let visible_w = (x + w).min(ax + aw) - x.max(ax);
        visible_w >= REACHABLE_TITLE_W.min(aw) && y >= ay && y + titlebar_h <= ay + ah
    });
    if reachable {
        return None;
    }
    let overlap = |&[ax, ay, aw, ah]: &[f32; 4]| {
        ((x + w).min(ax + aw) - x.max(ax)).max(0.0) * ((y + h).min(ay + ah) - y.max(ay)).max(0.0)
    };
    let target = work_areas
        .iter()
        .copied()
        .max_by(|a, b| overlap(a).total_cmp(&overlap(b)))
        .filter(|a| overlap(a) > 0.0)
        .unwrap_or(work_areas[0]);
    let [ax, ay, aw, ah] = target;
    let (nw, nh) = (w.min(aw), h.min(ah));
    Some([x.clamp(ax, ax + aw - nw), y.clamp(ay, ay + ah - nh), nw, nh])
}

/// macOS: bring `window` back when no display shows its title bar (after a display change AppKit
/// does not move borderless or full-size-content windows itself). Skipped while a mouse button is
/// held, so a window being dragged across displays is left alone.
#[cfg(target_os = "macos")]
pub fn keep_window_reachable(window: &Window, cx: &mut gpui_kit::App) {
    if window.is_fullscreen() || window.is_maximized() || imp::mouse_button_held() {
        return;
    }
    let Some(b) = query_window_bounds(window) else { return };
    let areas: Vec<[f32; 4]> = imp::connected_display_work_areas(cx)
        .into_iter()
        .map(|a| [a.visible.x, a.visible.y, a.visible.width, a.visible.height])
        .filter(|a| a[2] > 0.0 && a[3] > 0.0)
        .collect();
    if let Some(rect) = reachable_frame([b.x, b.y, b.width, b.height], &areas, ref_core::theme::TITLEBAR_H) {
        set_window_frame(window, rect, cx);
    }
}

/// Other platforms move windows back onto a display themselves.
#[cfg(not(target_os = "macos"))]
pub fn keep_window_reachable(_window: &Window, _cx: &mut gpui_kit::App) {}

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

/// Pass the private flavour through the core's existing items-paste path, skipping its preview.
pub(crate) fn clipboard_items_text(payload: String) -> Option<String> {
    payload.trim_start().starts_with(ref_core::ops::CLIPBOARD_ITEMS_PREFIX).then_some(payload)
}

/// Flavour plan for a rich clipboard write (`Effect::CopyRich`: board items, groups, notes, cuts,
/// or PNG-only `CopyAsImage`). The MiRef payload stays in the private flavour only; plain text is
/// emitted only for ungrouped note/text selections, never as JSON.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RichClipboardPlan<'a> {
    pub items: Option<&'a str>,
    pub plain_text: Option<String>,
    pub png: Option<&'a [u8]>,
}

impl RichClipboardPlan<'_> {
    pub fn is_empty(&self) -> bool {
        self.items.is_none() && self.plain_text.is_none() && self.png.is_none()
    }
}

pub(crate) fn plan_rich_clipboard<'a>(text: &'a str, png: Option<&'a [u8]>) -> RichClipboardPlan<'a> {
    let items = (!text.is_empty()).then_some(text);
    let plain_text = items.and_then(ref_core::ops::clipboard_plain_text);
    RichClipboardPlan { items, plain_text, png: png.filter(|b| !b.is_empty()) }
}

/// Flavour plan for a single-image clipboard write (`Effect::CopyImage`). The MiRef payload goes
/// into the private flavour only (never plain text); non-PNG originals keep exact bytes plus an
/// optional PNG rendition.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ImageClipboardPlan<'a> {
    pub items: Option<&'a str>,
    pub exact: Option<(&'a str, &'a [u8])>,
    pub png: Option<&'a [u8]>,
}

impl ImageClipboardPlan<'_> {
    pub fn is_empty(&self) -> bool {
        self.items.is_none() && self.exact.is_none() && self.png.is_none()
    }
}

pub(crate) fn plan_image_clipboard<'a>(
    text: &'a str,
    mime: &'a str,
    bytes: &'a [u8],
    compat: Option<&'a [u8]>,
) -> ImageClipboardPlan<'a> {
    let items = (!text.is_empty()).then_some(text);
    let (exact, png) = if mime == "image/png" {
        (None, (!bytes.is_empty()).then_some(bytes))
    } else {
        ((!bytes.is_empty()).then_some((mime, bytes)), compat.filter(|b| !b.is_empty()))
    };
    ImageClipboardPlan { items, exact, png }
}

/// Hash-keyed companion record so single-MIME Linux clipboard tools (`wl-copy`/`xclip`) can put
/// the image on the OS clipboard for other apps while MiRef still restores the real items on paste.
#[allow(dead_code)]
pub(crate) fn encode_clipboard_companion(image_bytes: &[u8], payload: &str) -> Option<Vec<u8>> {
    if image_bytes.is_empty() || !payload.trim_start().starts_with(ref_core::ops::CLIPBOARD_ITEMS_PREFIX) {
        return None;
    }
    let hex = blake3::hash(image_bytes).to_hex();
    let mut out = Vec::with_capacity(hex.len() + 1 + payload.len());
    out.extend_from_slice(hex.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(payload.as_bytes());
    Some(out)
}

#[allow(dead_code)]
pub(crate) fn match_clipboard_companion(record: &[u8], image_bytes: &[u8]) -> Option<String> {
    if image_bytes.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(record).ok()?;
    let (hash, payload) = text.split_once('\n')?;
    if hash != blake3::hash(image_bytes).to_hex().as_str() {
        return None;
    }
    clipboard_items_text(payload.to_owned())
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
/// non-PNG bytes (`compat`), and the private MiRef payload when `text` is set (never plain text).
pub fn write_clipboard_image(
    text: String, mime: String, bytes: Vec<u8>, compat: Option<Vec<u8>>, cx: &mut Context<crate::Studio>,
) {
    note_clipboard_write();
    imp::write_clipboard_image(text, mime, bytes, compat, cx);
}

/// Put the private MiRef payload and an optional PNG render on the clipboard.
pub fn write_clipboard_rich(text: String, png: Option<Vec<u8>>, cx: &mut Context<crate::Studio>) {
    note_clipboard_write();
    imp::write_clipboard_rich(text, png, cx);
}

/// Stage `(filename, bytes)` entries into a temporary folder with sanitized filenames and put their
/// OS file paths on the clipboard (`NSFilenamesPboardType`/`NSURL` on macOS, `CF_HDROP` on Windows,
/// `text/uri-list` on Linux, `#113`). Returns the staged file paths on success.
pub fn write_clipboard_files(files: &[(String, Vec<u8>)]) -> Result<Vec<PathBuf>, String> {
    let base = crate::store::temp_dir(&crate::store::FileStore::config_root()).join("miref-copy-files");
    let (batch_dir, paths) = stage_clipboard_files(&base, files)?;
    note_clipboard_write();
    if let Err(err) = imp::write_clipboard_file_paths(&paths) {
        let _ = std::fs::remove_dir_all(&batch_dir);
        return Err(err);
    }
    prune_old_staged_clipboard_dirs(&base, &batch_dir, 3);
    Ok(paths)
}

static CLIPBOARD_FILE_BATCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn is_windows_reserved_device_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(upper.as_bytes(), [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9'])
}

/// Sanitize a single filename for `CopyAsFile` temp staging (strips traversal, separators, control
/// chars, Windows-forbidden characters, and Windows reserved device names; falls back to `image-<n>.png`).
pub(crate) fn sanitize_clipboard_filename(raw: &str, fallback_index: usize) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = leaf
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches(|c| c == '.' || c == ' ');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return format!("image-{}.png", fallback_index + 1);
    }
    let safe = {
        let stem = trimmed.split('.').next().unwrap_or(trimmed);
        if is_windows_reserved_device_stem(stem) {
            format!("_{trimmed}")
        } else {
            trimmed.to_owned()
        }
    };
    const MAX_CHARS: usize = 120;
    if safe.chars().count() <= MAX_CHARS {
        return safe;
    }
    if let Some((stem, ext)) = safe.rsplit_once('.')
        && !stem.is_empty()
        && ext.len() <= 12
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
    {
        let keep = MAX_CHARS.saturating_sub(ext.len() + 1).max(1);
        let short_stem: String = stem.chars().take(keep).collect();
        return format!("{short_stem}.{ext}");
    }
    safe.chars().take(MAX_CHARS).collect()
}

/// Stage `(filename, bytes)` files under a unique batch directory inside `base_dir`.
#[allow(dead_code)]
pub(crate) fn stage_clipboard_files(
    base_dir: &Path,
    files: &[(String, Vec<u8>)],
) -> Result<(PathBuf, Vec<PathBuf>), String> {
    if files.is_empty() {
        return Err(tr("No files to copy.").into_owned());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let seq = CLIPBOARD_FILE_BATCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let batch_dir = base_dir.join(format!("miref-clip-{}-{stamp}-{seq}", std::process::id()));
    std::fs::create_dir_all(&batch_dir)
        .map_err(|err| format!("Could not prepare temporary clipboard folder: {err}"))?;
    let mut used = std::collections::HashSet::new();
    let mut paths = Vec::with_capacity(files.len());
    for (idx, (raw_name, bytes)) in files.iter().enumerate() {
        let base_name = sanitize_clipboard_filename(raw_name, idx);
        let unique = dedup_staged_name(&base_name, &mut used);
        let path = batch_dir.join(&unique);
        std::fs::write(&path, bytes)
            .map_err(|err| format!("Could not stage clipboard file {unique}: {err}"))?;
        paths.push(path);
    }
    Ok((batch_dir, paths))
}

fn dedup_staged_name(name: &str, used: &mut std::collections::HashSet<String>) -> String {
    if used.insert(name.to_ascii_lowercase()) {
        return name.to_owned();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    for n in 2usize.. {
        let candidate = match ext {
            Some(e) => format!("{stem}-{n}.{e}"),
            None => format!("{stem}-{n}"),
        };
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

/// Keep at most `max_keep` newest `miref-clip-*` subdirectories under `base_dir` (always keeping `keep`).
#[allow(dead_code)]
pub(crate) fn prune_old_staged_clipboard_dirs(base_dir: &Path, keep: &Path, max_keep: usize) {
    let Ok(entries) = std::fs::read_dir(base_dir) else { return };
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.starts_with("miref-clip-") || path == keep || !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    let keep_others = max_keep.saturating_sub(1);
    for (_, old_dir) in dirs.into_iter().skip(keep_others) {
        let _ = std::fs::remove_dir_all(old_dir);
    }
}

/// Encode a list of paths as a Win32 `CF_HDROP` (`DROPFILES` header + double-NUL UTF-16LE paths).
#[cfg(any(target_os = "windows", test))]
#[allow(dead_code)]
pub(crate) fn encode_cf_hdrop(paths: &[PathBuf]) -> Vec<u8> {
    // Win32 DROPFILES struct: pFiles (u32 = 20), pt.x (i32 = 0), pt.y (i32 = 0), fNC (u32 = 0), fWide (u32 = 1).
    let mut out = Vec::with_capacity(20 + paths.len() * 64);
    out.extend_from_slice(&20u32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    for path in paths {
        let raw = path.to_string_lossy();
        let trimmed = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        for unit in trimmed.encode_utf16().filter(|&u| u != 0) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Result of sampling a single 1×1 screen pixel outside the MiRef window (`#43`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenPixelSample {
    /// Sampled sRGB `[r, g, b, 255]` pixel at the requested global logical point.
    Color([u8; 4]),
    /// Screen-recording permission is missing (macOS) or unsupported on this compositor.
    PermissionDenied(String),
    /// Coordinate was invalid/out of bounds or no pixel could be read.
    Unavailable,
}

/// Convert a window-local logical coordinate into a global screen coordinate given the window's
/// live content origin and coordinate scale (`1.0` for logical points, display scale for physical pixels).
pub(crate) fn window_local_to_screen_point(
    origin: [f64; 2],
    local_logical: [f64; 2],
    scale: f64,
) -> Option<[f64; 2]> {
    if !origin[0].is_finite()
        || !origin[1].is_finite()
        || !local_logical[0].is_finite()
        || !local_logical[1].is_finite()
        || !scale.is_finite()
        || scale <= 0.0
    {
        return None;
    }
    Some([origin[0] + local_logical[0] * scale, origin[1] + local_logical[1] * scale])
}

/// Align a global logical point to a backing-pixel origin and step size (`1 / scale`) on HiDPI/Retina displays.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn align_logical_sample_rect(global_logical: [f64; 2], scale: f64) -> ([f64; 2], f64) {
    let s = if scale.is_finite() && scale >= 1.0 { scale } else { 1.0 };
    let step = (1.0 / s).max(0.25);
    let x = (global_logical[0] * s).floor() / s;
    let y = (global_logical[1] * s).floor() / s;
    ([x, y], step)
}

/// Whole-point capture cell (origin, always 1×1 pt) containing `global_logical`, plus the fractional
/// position inside it in `[0, 1)`. Capturing a whole-point cell keeps CoreGraphics from rounding a
/// fractional rect, so the returned image is exactly `scale × scale` backing pixels.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn capture_cell(global_logical: [f64; 2]) -> ([f64; 2], [f64; 2]) {
    let ox = global_logical[0].floor();
    let oy = global_logical[1].floor();
    ([ox, oy], [global_logical[0] - ox, global_logical[1] - oy])
}

/// Decode the pixel at fractional position `frac` from a top-row-first BGRA (little-endian
/// premultiplied-first) buffer of `w × h` pixels with `stride` bytes per row. Returns straight sRGB.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn decode_bgra_pixel(buf: &[u8], w: usize, h: usize, stride: usize, frac: [f64; 2]) -> Option<[u8; 4]> {
    if w == 0 || h == 0 || stride < w * 4 || buf.len() < stride * (h - 1) + w * 4 {
        return None;
    }
    let ix = ((frac[0].clamp(0.0, 0.999_999) * w as f64) as usize).min(w - 1);
    let iy = ((frac[1].clamp(0.0, 0.999_999) * h as f64) as usize).min(h - 1);
    let o = iy * stride + ix * 4;
    let (b, g, r, a) = (buf[o], buf[o + 1], buf[o + 2], buf[o + 3]);
    if a == 0 {
        return Some([0, 0, 0, 255]);
    }
    let un = |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
    Some([un(r), un(g), un(b), 255])
}

#[cfg(target_os = "macos")]
pub fn pick_screen_color(finish: impl Fn(Option<[u8; 4]>) + 'static) {
    macos::pick_screen_color(finish);
}

#[cfg(target_os = "linux")]
pub fn pick_screen_color() -> async_channel::Receiver<Result<Option<[u8; 4]>, ()>> {
    linux::pick_screen_color()
}

/// Sample a single 1×1 screen pixel at window-local logical point `[x, y]` relative to `window` (`#43`).
pub fn sample_screen_pixel_for_window(window: &Window, local_logical: [f64; 2]) -> ScreenPixelSample {
    if !local_logical[0].is_finite() || !local_logical[1].is_finite() {
        return ScreenPixelSample::Unavailable;
    }
    imp::sample_screen_pixel_for_window(window, local_logical)
}

/// Sample a single 1×1 screen pixel at global logical point `[x, y]` (`#43`).
#[allow(dead_code)]
pub fn sample_screen_pixel(global_logical: [f64; 2]) -> ScreenPixelSample {
    if !global_logical[0].is_finite() || !global_logical[1].is_finite() {
        return ScreenPixelSample::Unavailable;
    }
    imp::sample_screen_pixel(global_logical)
}

/// Portable Windows platform helpers (shared with `platform/windows.rs` and `assoc.rs`, unit-tested on all OSes).
#[cfg(any(target_os = "windows", test))]
#[allow(dead_code)]
pub(crate) mod win_helpers {
    pub const PROGID_BOARD: &str = "MiRef.Board";
    pub const THUMB_SHELLEX_IID: &str = "{e357fccd-a995-4576-b01f-234630154e96}";
    /// Must match `CLSID_STR` in `crates/miref-thumbs-win/src/lib.rs`.
    pub const THUMB_CLSID: &str = "{B7D9E3A4-4C81-4E2F-9A63-5D1F82C4E710}";

    /// Map `windowStyle` (`rounded` vs `square`) to Win32 `DWM_WINDOW_CORNER_PREFERENCE`.
    /// `2` = `DWMWCP_ROUND`, `1` = `DWMWCP_DONOTROUND`.
    pub const fn dwm_corner_preference(rounded: bool) -> i32 {
        if rounded { 2 } else { 1 }
    }

    /// Map `windowStyle` (`rounded` vs `square`) to Win32 `DWMWA_BORDER_COLOR`.
    /// `0xFFFF_FFFF` = `DWMWA_COLOR_DEFAULT`, `0xFFFF_FFFE` = `DWMWA_COLOR_NONE`.
    pub const fn dwm_border_color(rounded: bool) -> u32 {
        if rounded { 0xFFFF_FFFF } else { 0xFFFF_FFFE }
    }

    /// Compute `WM_GETMINMAXINFO` `(ptMaxPosition, ptMaxSize)` for a monitor `[l, t, r, b]` and
    /// work area `[l, t, r, b]` depending on `maximizeOverTaskbar` (`#130`).
    pub fn maximize_minmax_rect(
        monitor: [i32; 4],
        work: [i32; 4],
        over_taskbar: bool,
    ) -> ([i32; 2], [i32; 2]) {
        if over_taskbar {
            ([0, 0], [(monitor[2] - monitor[0]).max(1), (monitor[3] - monitor[1]).max(1)])
        } else {
            (
                [work[0] - monitor[0], work[1] - monitor[1]],
                [(work[2] - work[0]).max(1), (work[3] - work[1]).max(1)],
            )
        }
    }

    /// Convert a 32-bit GDI `BGRA` DIB pixel to opaque sRGB `[R, G, B, 255]`.
    pub const fn unpack_bgra_pixel(bgra: [u8; 4]) -> [u8; 4] {
        [bgra[2], bgra[1], bgra[0], 255]
    }

    /// Declarative registry mutation emitted by [`plan_pur_assoc_ops`] for `#170` & `#171`.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum RegOp {
        SetSz { subkey: String, name: String, value: String },
        /// Write `value` only when the key/value does not exist, is empty, or already equals `value`
        /// (ASCII case-insensitive), so another app's (e.g. PureRef's) registration is never overwritten.
        SetSzIfUnowned { subkey: String, name: String, value: String },
        /// Delete a named value (empty `name` = default value) only if it equals `expected` (ASCII case-insensitive).
        DeleteValueIfEquals { subkey: String, name: String, expected: String },
        /// Delete a subkey tree only if its default value equals `expected` (ASCII case-insensitive).
        DeleteKeyIfDefaultEquals { subkey: String, expected: String },
    }

    /// Whether a registry value may be written without clobbering another application's registration.
    pub fn should_write_unowned_reg_value(existing: Option<&str>, desired: &str) -> bool {
        match existing.map(str::trim) {
            None | Some("") => true,
            Some(current) => current.eq_ignore_ascii_case(desired),
        }
    }

    /// Plan the `HKCU\Software\Classes` registry mutations for `.pur` file association (`#170`) and
    /// Explorer `.pur` thumbnails (`#171`).
    ///
    /// Always keeps `.pur\OpenWithProgids\MiRef.Board` registered, and never overwrites or removes
    /// another application's (e.g. PureRef's) `.pur` ProgID or `.pur\ShellEx` thumbnail handler.
    pub fn plan_pur_assoc_ops(
        file_assoc: bool,
        thumbnails: bool,
        thumb_dll: Option<&str>,
    ) -> Vec<RegOp> {
        let mut ops = Vec::new();
        ops.push(RegOp::SetSz {
            subkey: r"Software\Classes\.pur\OpenWithProgids".into(),
            name: PROGID_BOARD.into(),
            value: String::new(),
        });
        if file_assoc {
            ops.push(RegOp::SetSzIfUnowned {
                subkey: r"Software\Classes\.pur".into(),
                name: String::new(),
                value: PROGID_BOARD.into(),
            });
        } else {
            ops.push(RegOp::DeleteValueIfEquals {
                subkey: r"Software\Classes\.pur".into(),
                name: String::new(),
                expected: PROGID_BOARD.into(),
            });
        }

        let pur_shellex = format!(r"Software\Classes\.pur\ShellEx\{THUMB_SHELLEX_IID}");
        if thumbnails {
            if let Some(dll) = thumb_dll.filter(|s| !s.is_empty()) {
                ops.push(RegOp::SetSz {
                    subkey: format!(r"Software\Classes\CLSID\{THUMB_CLSID}"),
                    name: String::new(),
                    value: "MiRef Thumbnail Provider".into(),
                });
                let inproc = format!(r"Software\Classes\CLSID\{THUMB_CLSID}\InprocServer32");
                ops.push(RegOp::SetSz {
                    subkey: inproc.clone(),
                    name: String::new(),
                    value: dll.to_owned(),
                });
                ops.push(RegOp::SetSz {
                    subkey: inproc,
                    name: "ThreadingModel".into(),
                    value: "Apartment".into(),
                });
                ops.push(RegOp::SetSzIfUnowned {
                    subkey: pur_shellex,
                    name: String::new(),
                    value: THUMB_CLSID.into(),
                });
            }
        } else {
            ops.push(RegOp::DeleteKeyIfDefaultEquals {
                subkey: pur_shellex,
                expected: THUMB_CLSID.into(),
            });
        }
        ops
    }
}

/// Portable Linux X11 EWMH helpers (shared with `platform/linux.rs`, unit-tested on all OSes).
#[cfg(any(target_os = "linux", test))]
#[allow(dead_code)]
pub(crate) mod x11_ewmh {
    use ref_core::modes::{AppWindow, WindowLevel};

    pub const NET_WM_STATE_REMOVE: u32 = 0;
    pub const NET_WM_STATE_ADD: u32 = 1;
    pub const NET_WM_SOURCE_APPLICATION: u32 = 1;

    /// One `_NET_WM_STATE` client-message payload `[action, prop1, prop2, source, 0]`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct StateMessage(pub [u32; 5]);

    /// Build the `_NET_WM_STATE` client-message payloads needed to transition to `level`.
    /// For `AboveApp`, removes `_BELOW` first and lets the `_NET_ACTIVE_WINDOW` watcher toggle `_ABOVE`.
    pub fn plan_level_messages(
        level: WindowLevel,
        atom_above: u32,
        atom_below: u32,
    ) -> Vec<StateMessage> {
        match level {
            WindowLevel::Top => vec![
                StateMessage([NET_WM_STATE_REMOVE, atom_below, 0, NET_WM_SOURCE_APPLICATION, 0]),
                StateMessage([NET_WM_STATE_ADD, atom_above, 0, NET_WM_SOURCE_APPLICATION, 0]),
            ],
            WindowLevel::Bottom => vec![
                StateMessage([NET_WM_STATE_REMOVE, atom_above, 0, NET_WM_SOURCE_APPLICATION, 0]),
                StateMessage([NET_WM_STATE_ADD, atom_below, 0, NET_WM_SOURCE_APPLICATION, 0]),
            ],
            WindowLevel::Normal => vec![StateMessage([
                NET_WM_STATE_REMOVE,
                atom_above,
                atom_below,
                NET_WM_SOURCE_APPLICATION,
                0,
            ])],
            WindowLevel::AboveApp(_) => vec![StateMessage([
                NET_WM_STATE_REMOVE,
                atom_below,
                0,
                NET_WM_SOURCE_APPLICATION,
                0,
            ])],
        }
    }

    /// Decide whether an X11 `AboveApp(target)` window should currently carry `_NET_WM_STATE_ABOVE`
    /// given `_NET_ACTIVE_WINDOW`.
    pub fn above_app_should_float(
        target: u64,
        active_xid: u32,
        own_xids: &[u32],
        currently_above: bool,
    ) -> bool {
        if active_xid == 0 || own_xids.contains(&active_xid) {
            return currently_above;
        }
        u64::from(active_xid) == target
    }

    /// One `_NET_CLIENT_LIST` window entry read over X11.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct RawX11Window {
        pub xid: u32,
        pub pid: Option<u32>,
        pub normal_type: bool,
        pub title: String,
    }

    /// Filter X11 client-list windows into selectable non-MiRef titled normal windows.
    pub fn filter_x11_windows(raw: Vec<RawX11Window>, own_pid: u32) -> Vec<AppWindow> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for w in raw {
            if w.xid == 0 || !w.normal_type || w.pid == Some(own_pid) || !seen.insert(w.xid) {
                continue;
            }
            let label = w.title.trim();
            if label.is_empty() {
                continue;
            }
            out.push(AppWindow { id: u64::from(w.xid), label: label.to_owned() });
        }
        out
    }

    /// Extract an opaque sRGB `[R, G, B, 255]` pixel from a 1×1 X11 `ZPixmap` reply using the root
    /// visual's RGB channel masks.
    pub fn decode_zpixmap_pixel(
        data: &[u8],
        red_mask: u32,
        green_mask: u32,
        blue_mask: u32,
    ) -> Option<[u8; 4]> {
        let pixel = if data.len() >= 4 {
            u32::from_ne_bytes([data[0], data[1], data[2], data[3]])
        } else if data.len() == 3 {
            u32::from(data[0]) | (u32::from(data[1]) << 8) | (u32::from(data[2]) << 16)
        } else {
            return None;
        };
        let extract = |mask: u32| -> Option<u8> {
            if mask == 0 {
                return None;
            }
            let shift = mask.trailing_zeros();
            let max = mask >> shift;
            if max == 0 {
                return None;
            }
            let val = (pixel & mask) >> shift;
            Some(((val * 255 + max / 2) / max).min(255) as u8)
        };
        Some([extract(red_mask)?, extract(green_mask)?, extract(blue_mask)?, 255])
    }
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

/// Hide the parent host window while per-image overlay child windows are active (`#101`).
pub fn hide_for_overlay(window: &Window) -> bool {
    imp::hide_for_overlay(window)
}

/// Show the hidden overlay host. Entering click-through keeps the current key window.
pub fn restore_from_overlay(window: &Window, activate: bool) {
    imp::restore_from_overlay(window, activate);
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
    fn reachable_frame_leaves_a_reachable_window_and_brings_back_a_lost_one() {
        let laptop = [0.0, 25.0, 1512.0, 920.0];
        // Fully on screen, or hanging off the right/bottom with the title bar showing: untouched.
        assert_eq!(super::reachable_frame([100.0, 40.0, 800.0, 600.0], &[laptop], 40.0), None);
        assert_eq!(super::reachable_frame([1300.0, 600.0, 900.0, 900.0], &[laptop], 40.0), None);
        // A window sized for a big external display, now taller and wider than the laptop and
        // with its title bar above the menu bar: moved and shrunk to the work area.
        assert_eq!(
            super::reachable_frame([-300.0, -200.0, 2400.0, 1400.0], &[laptop], 40.0),
            Some([0.0, 25.0, 1512.0, 920.0])
        );
        // Left on an unplugged display far to the right: lands on the remaining one, size kept.
        assert_eq!(
            super::reachable_frame([3000.0, 100.0, 800.0, 600.0], &[laptop], 40.0),
            Some([712.0, 100.0, 800.0, 600.0])
        );
        // With two displays, a title bar on the second one counts as reachable.
        let external = [1512.0, -200.0, 2560.0, 1415.0];
        assert_eq!(super::reachable_frame([2000.0, -150.0, 900.0, 700.0], &[laptop, external], 40.0), None);
        assert_eq!(super::reachable_frame([0.0, 0.0, f32::NAN, 10.0], &[laptop], 40.0), None);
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

    #[cfg(target_os = "macos")] // NSIRD screenshot staging is a macOS drop behaviour.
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

    #[test]
    fn clipboard_file_staging_sanitizes_dedups_and_prunes_old_batches() {
        assert_eq!(super::sanitize_clipboard_filename("../../etc/passwd", 0), "passwd");
        assert_eq!(super::sanitize_clipboard_filename(r"C:\bad:name*?.png", 0), "bad_name__.png");
        assert_eq!(super::sanitize_clipboard_filename("...", 2), "image-3.png");
        let long = format!("{}.webp", "a".repeat(200));
        let clean_long = super::sanitize_clipboard_filename(&long, 0);
        assert!(clean_long.ends_with(".webp") && clean_long.chars().count() <= 120);

        let root = tempfile::tempdir().unwrap();
        let (b1, p1) = super::stage_clipboard_files(
            root.path(),
            &[("photo.png".into(), b"one".to_vec()), ("photo.png".into(), b"two".to_vec())],
        )
        .unwrap();
        assert_eq!(p1.len(), 2);
        assert_eq!(p1[0].file_name().unwrap(), "photo.png");
        assert_eq!(p1[1].file_name().unwrap(), "photo-2.png");
        assert_eq!(std::fs::read(&p1[0]).unwrap(), b"one");
        assert_eq!(std::fs::read(&p1[1]).unwrap(), b"two");

        // Create 3 more batches and prune down to 2: latest batch stays.
        let (b2, _) = super::stage_clipboard_files(root.path(), &[("a.png".into(), b"a".to_vec())]).unwrap();
        let (b3, _) = super::stage_clipboard_files(root.path(), &[("b.png".into(), b"b".to_vec())]).unwrap();
        super::prune_old_staged_clipboard_dirs(root.path(), &b3, 2);
        assert!(b3.exists());
        let remaining = std::fs::read_dir(root.path()).unwrap().count();
        assert!(remaining <= 2, "expected at most 2 staged dirs, found {remaining} ({b1:?}, {b2:?})");
    }

    #[test]
    fn cf_hdrop_encodes_dropfiles_header_and_double_nul_utf16_paths() {
        let paths = vec![
            std::path::PathBuf::from(r"\\?\C:\Temp\a.png"),
            std::path::PathBuf::from(r"C:\Temp\b.jpg"),
        ];
        let buf = super::encode_cf_hdrop(&paths);
        assert_eq!(u32::from_le_bytes(buf[0..4].try_into().unwrap()), 20, "pFiles offset");
        assert_eq!(u32::from_le_bytes(buf[16..20].try_into().unwrap()), 1, "fWide = TRUE");
        let units: Vec<u16> = buf[20..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let decoded: Vec<String> = units
            .split(|&u| u == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf16(s).unwrap())
            .collect();
        assert_eq!(decoded, vec![r"C:\Temp\a.png", r"C:\Temp\b.jpg"]);
        assert_eq!(&units[units.len() - 2..], &[0, 0], "double-NUL terminated");
    }

    #[test]
    fn windows_pur_assoc_plan_respects_toggles_and_never_hijacks_other_apps() {
        use super::win_helpers::{
            PROGID_BOARD, RegOp, THUMB_CLSID, THUMB_SHELLEX_IID, plan_pur_assoc_ops,
            should_write_unowned_reg_value,
        };

        let pur_shellex = format!(r"Software\Classes\.pur\ShellEx\{THUMB_SHELLEX_IID}");

        // Ownership predicate: write only when absent, empty, or already ours (never clobber PureRef).
        assert!(should_write_unowned_reg_value(None, PROGID_BOARD));
        assert!(should_write_unowned_reg_value(Some(""), PROGID_BOARD));
        assert!(should_write_unowned_reg_value(Some("miref.board"), PROGID_BOARD));
        assert!(!should_write_unowned_reg_value(Some("PureRef.Scene"), PROGID_BOARD));
        assert!(!should_write_unowned_reg_value(Some("{11111111-2222-3333-4444-555555555555}"), THUMB_CLSID));

        // Default (file_assoc = false, thumbnails = true): OpenWith kept, default .pur deleted only if ours,
        // thumbnail CLSID + .pur ShellEx registered ONLY if unowned (never overwrites PureRef).
        let ops = plan_pur_assoc_ops(false, true, Some(r"C:\MiRef\miref_thumbs_win.dll"));
        assert!(ops.contains(&RegOp::SetSz {
            subkey: r"Software\Classes\.pur\OpenWithProgids".into(),
            name: PROGID_BOARD.into(),
            value: String::new(),
        }));
        assert!(ops.contains(&RegOp::DeleteValueIfEquals {
            subkey: r"Software\Classes\.pur".into(),
            name: String::new(),
            expected: PROGID_BOARD.into(),
        }));
        assert!(ops.contains(&RegOp::SetSzIfUnowned {
            subkey: pur_shellex.clone(),
            name: String::new(),
            value: THUMB_CLSID.into(),
        }));
        assert!(!ops.iter().any(|op| matches!(op, RegOp::SetSz { subkey, .. } if subkey == &pur_shellex)));

        // Both on -> associates .pur default + thumbnails without overwriting another app's handler.
        let ops_on = plan_pur_assoc_ops(true, true, Some(r"C:\MiRef\miref_thumbs_win.dll"));
        assert!(ops_on.contains(&RegOp::SetSzIfUnowned {
            subkey: r"Software\Classes\.pur".into(),
            name: String::new(),
            value: PROGID_BOARD.into(),
        }));
        assert!(!ops_on.iter().any(|op| matches!(op, RegOp::SetSz { subkey, .. } if subkey == r"Software\Classes\.pur")));

        // Both off -> removes only MiRef's own entries, keeping OpenWithProgids.
        let ops_off = plan_pur_assoc_ops(false, false, Some(r"C:\MiRef\miref_thumbs_win.dll"));
        assert!(ops_off.contains(&RegOp::DeleteKeyIfDefaultEquals {
            subkey: pur_shellex,
            expected: THUMB_CLSID.into(),
        }));
        assert!(!ops_off.iter().any(|op| matches!(op, RegOp::SetSz { subkey, .. } | RegOp::SetSzIfUnowned { subkey, .. } if subkey == r"Software\Classes\.pur")));
    }

    #[test]
    fn screen_pixel_coordinate_offset_and_retina_alignment() {
        use super::{align_logical_sample_rect, sanitize_clipboard_filename, window_local_to_screen_point};

        // Window origin offset + scale (1.0 logical, 2.0 Retina/HiDPI physical).
        assert_eq!(window_local_to_screen_point([100.0, 50.0], [-20.0, 30.0], 1.0), Some([80.0, 80.0]));
        assert_eq!(window_local_to_screen_point([200.0, 100.0], [-10.0, 15.0], 2.0), Some([180.0, 130.0]));
        assert_eq!(window_local_to_screen_point([f64::NAN, 0.0], [1.0, 1.0], 1.0), None);
        assert_eq!(window_local_to_screen_point([0.0, 0.0], [1.0, 1.0], 0.0), None);

        // Retina 2x logical backing-pixel alignment.
        assert_eq!(align_logical_sample_rect([100.75, 50.25], 2.0), ([100.5, 50.0], 0.5));
        assert_eq!(align_logical_sample_rect([100.75, 50.25], 1.0), ([100.0, 50.0], 1.0));
        // Retina probe: content origin (145,100) + local (1515, 400) → global (1660, 500) points.
        let g = window_local_to_screen_point([145.0, 100.0], [1515.0, 400.0], 1.0).unwrap();
        assert_eq!(g, [1660.0, 500.0]);
        assert_eq!(super::capture_cell([1660.25, 500.75]), ([1660.0, 500.0], [0.25, 0.75]));
        // 2×2 BGRA (top row first, stride 8): px(0,0)=#16181c, others distinct.
        let buf = [
            0x1c, 0x18, 0x16, 0xff, 0x00, 0x00, 0xff, 0xff, // row 0: #16181c, #ff0000
            0x00, 0xff, 0x00, 0xff, 0xff, 0x00, 0x00, 0xff, // row 1: #00ff00, #0000ff
        ];
        let d = |f| super::decode_bgra_pixel(&buf, 2, 2, 8, f);
        assert_eq!(d([0.25, 0.25]), Some([0x16, 0x18, 0x1c, 255]));
        assert_eq!(d([0.75, 0.25]), Some([255, 0, 0, 255]));
        assert_eq!(d([0.25, 0.75]), Some([0, 255, 0, 255]));
        assert_eq!(d([0.75, 0.75]), Some([0, 0, 255, 255]));
        assert_eq!(super::decode_bgra_pixel(&buf[..7], 2, 2, 8, [0.0, 0.0]), None);
        // Premultiplied half alpha un-premultiplies.
        assert_eq!(super::decode_bgra_pixel(&[0x40, 0x40, 0x40, 0x80], 1, 1, 4, [0.0, 0.0]), Some([128, 128, 128, 255]));

        // Windows reserved device stems in CopyAsFile staging.
        assert_eq!(sanitize_clipboard_filename("CON.png", 0), "_CON.png");
        assert_eq!(sanitize_clipboard_filename("nul.jpg", 1), "_nul.jpg");
        assert_eq!(sanitize_clipboard_filename("COM1.webp", 2), "_COM1.webp");
        assert_eq!(sanitize_clipboard_filename("photo.png", 3), "photo.png");
    }

    #[test]
    fn windows_dwm_corners_minmax_bgra_and_resize_border_hit_test() {
        use super::win_helpers::{
            dwm_border_color, dwm_corner_preference, maximize_minmax_rect, unpack_bgra_pixel,
        };
        use super::{ResizeEdge, clamp_resize_border_width, hit_test_resize_border};

        assert_eq!(dwm_corner_preference(true), 2);
        assert_eq!(dwm_corner_preference(false), 1);
        assert_eq!(dwm_border_color(true), 0xFFFF_FFFF);
        assert_eq!(dwm_border_color(false), 0xFFFF_FFFE);
        assert_eq!(unpack_bgra_pixel([10, 20, 30, 0]), [30, 20, 10, 255]);

        // Taskbar at bottom (40 px) on a secondary monitor starting at x = 1920.
        let mon = [1920, 0, 3840, 1080];
        let work = [1920, 0, 3840, 1040];
        assert_eq!(maximize_minmax_rect(mon, work, false), ([0, 0], [1920, 1040]));
        assert_eq!(maximize_minmax_rect(mon, work, true), ([0, 0], [1920, 1080]));

        assert_eq!(clamp_resize_border_width(0), 2);
        assert_eq!(clamp_resize_border_width(10), 10);
        assert_eq!(clamp_resize_border_width(99), 24);

        let rect = [100, 50, 500, 350];
        assert_eq!(hit_test_resize_border(rect, [102, 52], 10), Some(ResizeEdge::TopLeft));
        assert_eq!(hit_test_resize_border(rect, [495, 55], 10), Some(ResizeEdge::TopRight));
        assert_eq!(hit_test_resize_border(rect, [105, 345], 10), Some(ResizeEdge::BottomLeft));
        assert_eq!(hit_test_resize_border(rect, [498, 349], 10), Some(ResizeEdge::BottomRight));
        assert_eq!(hit_test_resize_border(rect, [104, 200], 10), Some(ResizeEdge::Left));
        assert_eq!(hit_test_resize_border(rect, [492, 200], 10), Some(ResizeEdge::Right));
        assert_eq!(hit_test_resize_border(rect, [300, 54], 10), Some(ResizeEdge::Top));
        assert_eq!(hit_test_resize_border(rect, [300, 345], 10), Some(ResizeEdge::Bottom));
        assert_eq!(hit_test_resize_border(rect, [300, 200], 10), None);
        assert_eq!(hit_test_resize_border(rect, [99, 200], 10), None);
    }

    #[test]
    fn windows_nchittest_resolution_keeps_caption_and_native_resize_hits() {
        use super::{
            HitTest, SC_CMD_MAXIMIZE, SC_CMD_MOVE, SC_CMD_RESTORE, SC_CMD_SIZE, WindowLock,
            block_syscommand, chrome_style_bits, resolve_hit_test, WS_EX_STYLE_TOOLWINDOW,
            WS_STYLE_MAXIMIZEBOX, WS_STYLE_MINIMIZEBOX, WS_STYLE_POPUP, WS_STYLE_SYSMENU,
            WS_STYLE_THICKFRAME,
        };

        let unlocked = WindowLock::default();
        let max_lock = WindowLock { move_locked: true, explicit_locked: false };
        let explicit_lock = WindowLock { move_locked: true, explicit_locked: true };
        let rect = [100, 50, 500, 350];
        // The caption buttons sit inside the top-right resize band: they must win, otherwise a
        // click on Minimise starts a resize and Windows never sees the NC press.
        assert_eq!(resolve_hit_test(HitTest::Minimize, unlocked, false, rect, [495, 55], 10), HitTest::Minimize);
        assert_eq!(resolve_hit_test(HitTest::Maximize, unlocked, false, rect, [470, 55], 10), HitTest::Maximize);
        assert_eq!(resolve_hit_test(HitTest::Close, unlocked, false, rect, [498, 52], 10), HitTest::Close);

        // The configured band extends the native border on every edge and corner.
        assert_eq!(resolve_hit_test(HitTest::Client, unlocked, false, rect, [102, 200], 10), HitTest::Left);
        assert_eq!(resolve_hit_test(HitTest::Caption, unlocked, false, rect, [300, 54], 10), HitTest::Top);
        assert_eq!(resolve_hit_test(HitTest::Client, unlocked, false, rect, [498, 349], 10), HitTest::BottomRight);
        assert_eq!(resolve_hit_test(HitTest::Client, unlocked, false, rect, [300, 200], 10), HitTest::Client);

        // Regression: a native sizing-border hit outside a thinner configured band stays a resize
        // hit. Turning it into Client made the frame band dead (no resize, no client input).
        assert_eq!(resolve_hit_test(HitTest::Left, unlocked, false, rect, [104, 200], 2), HitTest::Left);
        assert_eq!(resolve_hit_test(HitTest::Bottom, unlocked, false, rect, [300, 346], 2), HitTest::Bottom);

        // A locked window neither moves nor resizes; minimise and close stay reachable.
        assert_eq!(resolve_hit_test(HitTest::Caption, explicit_lock, false, rect, [300, 54], 10), HitTest::Client);
        assert_eq!(resolve_hit_test(HitTest::Left, explicit_lock, false, rect, [102, 200], 10), HitTest::Client);
        assert_eq!(resolve_hit_test(HitTest::Minimize, explicit_lock, true, rect, [495, 55], 10), HitTest::Minimize);
        assert_eq!(resolve_hit_test(HitTest::Maximize, explicit_lock, false, rect, [470, 55], 10), HitTest::Client);
        assert_eq!(
            resolve_hit_test(HitTest::Maximize, max_lock, true, rect, [470, 55], 10),
            HitTest::Maximize,
            "restore stays possible under lockWindowMaximized"
        );
        assert_eq!(
            resolve_hit_test(HitTest::Maximize, explicit_lock, true, rect, [470, 55], 10),
            HitTest::Client,
            "explicit LockWindow blocks restore on a maximized window"
        );
        assert_eq!(resolve_hit_test(HitTest::Close, explicit_lock, false, rect, [498, 52], 10), HitTest::Close);
        // Maximized: no resize band (Windows owns restore), native result kept.
        assert_eq!(resolve_hit_test(HitTest::Client, unlocked, true, rect, [102, 200], 10), HitTest::Client);

        // WM_SYSCOMMAND: lockWindowMaximized allows zoomed SC_RESTORE; explicit LockWindow blocks it.
        assert!(!block_syscommand(SC_CMD_MOVE, unlocked, false, false));
        assert!(block_syscommand(SC_CMD_MOVE, max_lock, false, true));
        assert!(block_syscommand(SC_CMD_SIZE, explicit_lock, false, false));
        assert!(block_syscommand(SC_CMD_MAXIMIZE, explicit_lock, false, false));
        assert!(!block_syscommand(SC_CMD_RESTORE, max_lock, false, true));
        assert!(block_syscommand(SC_CMD_RESTORE, explicit_lock, false, true));
        assert!(block_syscommand(SC_CMD_RESTORE, explicit_lock, false, false));
        assert!(!block_syscommand(SC_CMD_RESTORE, explicit_lock, true, true));

        // Frameless windows keep their styles; fullscreen/restore failures are repaired.
        let wanted = WS_STYLE_SYSMENU | WS_STYLE_THICKFRAME | WS_STYLE_MINIMIZEBOX | WS_STYLE_MAXIMIZEBOX;
        assert_eq!(chrome_style_bits(wanted, 0), None, "already complete");
        assert_eq!(chrome_style_bits(WS_STYLE_SYSMENU, 0), Some(wanted));
        assert_eq!(
            chrome_style_bits(WS_STYLE_SYSMENU | WS_STYLE_POPUP, 0),
            None,
            "popups (per-image overlay) stay borderless"
        );
        assert_eq!(
            chrome_style_bits(WS_STYLE_SYSMENU, WS_EX_STYLE_TOOLWINDOW),
            None,
            "tool windows stay borderless"
        );
    }

    #[test]
    fn x11_ewmh_levels_client_filter_and_zpixmap_pixel_decode() {
        use super::x11_ewmh::{
            NET_WM_SOURCE_APPLICATION, NET_WM_STATE_ADD, NET_WM_STATE_REMOVE, RawX11Window,
            StateMessage, above_app_should_float, decode_zpixmap_pixel, filter_x11_windows,
            plan_level_messages,
        };
        use ref_core::modes::{AppWindow, WindowLevel};

        const ABOVE: u32 = 101;
        const BELOW: u32 = 102;
        assert_eq!(
            plan_level_messages(WindowLevel::Top, ABOVE, BELOW),
            vec![
                StateMessage([NET_WM_STATE_REMOVE, BELOW, 0, NET_WM_SOURCE_APPLICATION, 0]),
                StateMessage([NET_WM_STATE_ADD, ABOVE, 0, NET_WM_SOURCE_APPLICATION, 0]),
            ]
        );
        assert_eq!(
            plan_level_messages(WindowLevel::Bottom, ABOVE, BELOW),
            vec![
                StateMessage([NET_WM_STATE_REMOVE, ABOVE, 0, NET_WM_SOURCE_APPLICATION, 0]),
                StateMessage([NET_WM_STATE_ADD, BELOW, 0, NET_WM_SOURCE_APPLICATION, 0]),
            ]
        );
        assert_eq!(
            plan_level_messages(WindowLevel::Normal, ABOVE, BELOW),
            vec![StateMessage([NET_WM_STATE_REMOVE, ABOVE, BELOW, NET_WM_SOURCE_APPLICATION, 0])]
        );

        assert!(above_app_should_float(42, 42, &[10], false));
        assert!(!above_app_should_float(42, 99, &[10], true));
        assert!(above_app_should_float(42, 10, &[10], true), "MiRef itself keeps float state");
        assert!(!above_app_should_float(42, 0, &[10], false));

        let filtered = filter_x11_windows(
            vec![
                RawX11Window { xid: 1, pid: Some(7), normal_type: true, title: "MiRef".into() },
                RawX11Window { xid: 2, pid: Some(8), normal_type: false, title: "Dock".into() },
                RawX11Window { xid: 3, pid: Some(9), normal_type: true, title: "  ".into() },
                RawX11Window { xid: 4, pid: Some(10), normal_type: true, title: "Krita".into() },
                RawX11Window { xid: 4, pid: Some(10), normal_type: true, title: "Dup".into() },
            ],
            7,
        );
        assert_eq!(filtered, vec![AppWindow { id: 4, label: "Krita".into() }]);

        // 24-bit TrueColor BGRX pixel (R=0x12, G=0x34, B=0x56).
        let px = 0x0012_3456u32.to_ne_bytes();
        assert_eq!(decode_zpixmap_pixel(&px, 0x00FF_0000, 0x0000_FF00, 0x0000_00FF), Some([0x12, 0x34, 0x56, 255]));
    }

    #[test]
    fn clipboard_flavour_plans_keep_miref_payload_private() {
        let img_payload = "miref-items:v2:{\"items\":[{\"kind\":\"image\",\"text\":\"\"}]}";
        let group_payload =
            "miref-items:v2:{\"items\":[{\"kind\":\"note\",\"text\":\"Hi\"}],\"groups\":{\"g1\":{\"name\":\"G\"}}}";
        let note_payload = "miref-items:v2:{\"items\":[{\"kind\":\"note\",\"text\":\"  Buy milk  \"}]}";
        let png = b"\x89PNG\r\n\x1a\npng";
        let jpg = b"\xff\xd8\xffjpg";

        // Rich copy: images and groups NEVER emit plain text; ungrouped notes emit human-readable text.
        assert_eq!(
            super::plan_rich_clipboard(img_payload, Some(png)),
            super::RichClipboardPlan { items: Some(img_payload), plain_text: None, png: Some(png) }
        );
        assert_eq!(
            super::plan_rich_clipboard(group_payload, Some(png)),
            super::RichClipboardPlan { items: Some(group_payload), plain_text: None, png: Some(png) }
        );
        assert_eq!(
            super::plan_rich_clipboard(note_payload, Some(png)),
            super::RichClipboardPlan {
                items: Some(note_payload),
                plain_text: Some("Buy milk".to_owned()),
                png: Some(png),
            }
        );
        // Cut (no PNG render): private items only, no plain text for images.
        assert_eq!(
            super::plan_rich_clipboard(img_payload, None),
            super::RichClipboardPlan { items: Some(img_payload), plain_text: None, png: None }
        );
        // CopyAsImage (no items payload): PNG only.
        assert_eq!(
            super::plan_rich_clipboard("", Some(png)),
            super::RichClipboardPlan { items: None, plain_text: None, png: Some(png) }
        );
        assert!(super::plan_rich_clipboard("", None).is_empty());

        // Single image copy: private items + exact bytes / PNG rendition, never plain text.
        assert_eq!(
            super::plan_image_clipboard(img_payload, "image/png", png, None),
            super::ImageClipboardPlan { items: Some(img_payload), exact: None, png: Some(png) }
        );
        assert_eq!(
            super::plan_image_clipboard(img_payload, "image/jpeg", jpg, Some(png)),
            super::ImageClipboardPlan {
                items: Some(img_payload),
                exact: Some(("image/jpeg", jpg)),
                png: Some(png),
            }
        );
        assert_eq!(
            super::plan_image_clipboard("", "image/jpeg", jpg, None),
            super::ImageClipboardPlan { items: None, exact: Some(("image/jpeg", jpg)), png: None }
        );

        // Private flavour validation & Linux companion image-hash matching.
        assert_eq!(super::clipboard_items_text(format!("  {img_payload}")).as_deref(), Some(format!("  {img_payload}").as_str()));
        assert_eq!(super::clipboard_items_text("#ff00aa".to_owned()), None);
        let rec = super::encode_clipboard_companion(png, img_payload).expect("companion");
        assert_eq!(super::match_clipboard_companion(&rec, png).as_deref(), Some(img_payload));
        assert_eq!(super::match_clipboard_companion(&rec, jpg), None);
        assert_eq!(super::encode_clipboard_companion(png, "plain text"), None);
    }
}
