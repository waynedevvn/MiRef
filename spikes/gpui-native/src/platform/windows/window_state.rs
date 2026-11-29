//! Windows window size, position, and maximized-state extraction, display clamping, and persistence.
use gpui_kit::{App, Bounds, DisplayId, Window, WindowBounds, point, px, size};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use ref_core::theme;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const STATE_FILE: &str = "window.json";
const MAX_WINDOW_DIM: f32 = 16384.0;

thread_local! {
    static LAST_SAVED: RefCell<WindowStateCache> = RefCell::new(WindowStateCache::default());
}

/// Restored logical window bounds, maximized flag, and optional display identity for any desktop window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindowState {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_uuid: Option<String>,
}

/// Connected display work-area rectangle in logical coordinates (`[x, y, width, height]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl DisplayRect {
    fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }
}

/// Result of clamping a [`SavedWindowState`] onto connected displays.
#[derive(Clone, Debug, PartialEq)]
pub struct ClampedWindowBounds {
    pub state: SavedWindowState,
    pub display_index: usize,
    pub was_offscreen: bool,
}

/// Per-window deduplication cache for `save_window_bounds`, keyed by `(hwnd_raw, root)`.
#[derive(Default)]
pub(super) struct WindowStateCache {
    saved: HashMap<(isize, PathBuf), SavedWindowState>,
}

impl WindowStateCache {
    pub(super) fn should_save(&self, hwnd: isize, root: &Path, state: &SavedWindowState) -> bool {
        self.saved.get(&(hwnd, root.to_path_buf())) != Some(state)
    }

    pub(super) fn record(&mut self, hwnd: isize, root: PathBuf, state: SavedWindowState) {
        self.saved.insert((hwnd, root), state);
    }

    pub(super) fn forget_window(&mut self, hwnd: isize) {
        self.saved.retain(|(k_hwnd, _), _| *k_hwnd != hwnd);
    }
}

/// Drop cached save state for a destroyed window HWND.
pub(super) fn forget_window_state(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    LAST_SAVED.with(|cache| cache.borrow_mut().forget_window(hwnd));
}

/// Extract normalized restored bounds and maximized flag from GPUI [`WindowBounds`].
/// Returns `None` for fullscreen, non-finite, or undersized transient bounds.
pub fn extract_from_gpui_bounds(wb: WindowBounds) -> Option<SavedWindowState> {
    let (bounds, maximized) = match wb {
        WindowBounds::Windowed(b) => (b, false),
        WindowBounds::Maximized(b) => (b, true),
        WindowBounds::Fullscreen(_) => return None,
    };
    let x = f32::from(bounds.origin.x);
    let y = f32::from(bounds.origin.y);
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if width < theme::WINDOW_MIN_W || height < theme::WINDOW_MIN_H {
        return None;
    }
    Some(SavedWindowState {
        x: x.round(),
        y: y.round(),
        width: width.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM).round(),
        height: height.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM).round(),
        maximized,
        display_uuid: None,
    })
}

#[cfg(target_os = "windows")]
fn monitor_device_name(hmonitor: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> Option<String> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO, MONITORINFOEXW};
    if hmonitor.is_null() {
        return None;
    }
    let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe {
        GetMonitorInfoW(hmonitor, (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>())
    };
    if ok == 0 {
        return None;
    }
    let len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
    if len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&info.szDevice[..len]))
}

#[cfg(target_os = "windows")]
fn monitor_device_name_from_display_id(display_id: DisplayId) -> Option<String> {
    use windows_sys::Win32::Graphics::Gdi::HMONITOR;
    let raw = u64::from(display_id) as usize;
    if raw == 0 {
        return None;
    }
    monitor_device_name(raw as HMONITOR)
}

#[cfg(target_os = "windows")]
fn window_monitor_id(window: &Window) -> Option<String> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    let raw = hwnd_key_from_window(window);
    if raw == 0 {
        return None;
    }
    let hmonitor = unsafe { MonitorFromWindow(raw as HWND, MONITOR_DEFAULTTONEAREST) };
    monitor_device_name(hmonitor)
}

/// Extract normalized restored bounds, maximized flag, and owning display identity from any live
/// GPUI [`Window`].
pub fn extract_window_bounds(window: &Window) -> Option<SavedWindowState> {
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut state = extract_from_gpui_bounds(window.window_bounds())?;
    #[cfg(target_os = "windows")]
    {
        state.display_uuid = window_monitor_id(window);
    }
    Some(state)
}

fn overlap_area(x: f32, y: f32, w: f32, h: f32, d: DisplayRect) -> Option<f64> {
    let overlap_x = (x + w).min(d.x + d.width) - x.max(d.x);
    let overlap_y = (y + h).min(d.y + d.height) - y.max(d.y);
    (overlap_x > 0.0 && overlap_y > 0.0).then(|| f64::from(overlap_x) * f64::from(overlap_y))
}

/// Clamp `saved` into `preferred_display` when it is valid and overlaps `saved` (disambiguating
/// mixed-DPI displays whose logical `DisplayRect`s overlap), otherwise into the largest-overlap
/// connected display work area, or center on `preferred_display` / the first valid display when
/// completely off-screen (e.g. disconnected monitor).
/// Returns `None` when `saved` contains non-finite numbers or no valid display exists.
pub fn clamp_bounds_to_displays(
    saved: SavedWindowState,
    displays: &[DisplayRect],
    preferred_display: Option<usize>,
) -> Option<ClampedWindowBounds> {
    if !saved.x.is_finite()
        || !saved.y.is_finite()
        || !saved.width.is_finite()
        || !saved.height.is_finite()
    {
        return None;
    }
    let w = saved.width.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM);
    let h = saved.height.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM);

    let preferred_valid = preferred_display.and_then(|idx| {
        let d = *displays.get(idx)?;
        d.is_valid().then_some((idx, d))
    });

    if let Some((idx, d)) = preferred_valid
        && overlap_area(saved.x, saved.y, w, h, d).is_some()
    {
        let clamped_w = w.min(d.width).max(theme::WINDOW_MIN_W.min(d.width));
        let clamped_h = h.min(d.height).max(theme::WINDOW_MIN_H.min(d.height));
        let max_x = (d.x + d.width - clamped_w).max(d.x);
        let max_y = (d.y + d.height - clamped_h).max(d.y);
        let clamped_x = saved.x.clamp(d.x, max_x);
        let clamped_y = saved.y.clamp(d.y, max_y);
        return Some(ClampedWindowBounds {
            state: SavedWindowState {
                x: clamped_x.round(),
                y: clamped_y.round(),
                width: clamped_w.round(),
                height: clamped_h.round(),
                maximized: saved.maximized,
                display_uuid: saved.display_uuid,
            },
            display_index: idx,
            was_offscreen: false,
        });
    }

    let mut first_valid: Option<(usize, DisplayRect)> = None;
    let mut best_overlap: Option<(f64, usize, DisplayRect)> = None;

    for (idx, &d) in displays.iter().enumerate() {
        if !d.is_valid() {
            continue;
        }
        if first_valid.is_none() {
            first_valid = Some((idx, d));
        }
        if let Some(area) = overlap_area(saved.x, saved.y, w, h, d)
            && best_overlap.is_none_or(|(best_area, _, _)| area > best_area)
        {
            best_overlap = Some((area, idx, d));
        }
    }

    if let Some((_, idx, d)) = best_overlap {
        let clamped_w = w.min(d.width).max(theme::WINDOW_MIN_W.min(d.width));
        let clamped_h = h.min(d.height).max(theme::WINDOW_MIN_H.min(d.height));
        let max_x = (d.x + d.width - clamped_w).max(d.x);
        let max_y = (d.y + d.height - clamped_h).max(d.y);
        let clamped_x = saved.x.clamp(d.x, max_x);
        let clamped_y = saved.y.clamp(d.y, max_y);
        return Some(ClampedWindowBounds {
            state: SavedWindowState {
                x: clamped_x.round(),
                y: clamped_y.round(),
                width: clamped_w.round(),
                height: clamped_h.round(),
                maximized: saved.maximized,
                display_uuid: None,
            },
            display_index: idx,
            was_offscreen: false,
        });
    }

    let (idx, d) = preferred_valid.or(first_valid)?;
    let clamped_w = w.min(d.width).max(theme::WINDOW_MIN_W.min(d.width));
    let clamped_h = h.min(d.height).max(theme::WINDOW_MIN_H.min(d.height));
    let centered_x = d.x + ((d.width - clamped_w) * 0.5).max(0.0);
    let centered_y = d.y + ((d.height - clamped_h) * 0.5).max(0.0);
    Some(ClampedWindowBounds {
        state: SavedWindowState {
            x: centered_x.round(),
            y: centered_y.round(),
            width: clamped_w.round(),
            height: clamped_h.round(),
            maximized: saved.maximized,
            display_uuid: if preferred_display == Some(idx) { saved.display_uuid } else { None },
        },
        display_index: idx,
        was_offscreen: true,
    })
}

/// Clamp arbitrary restored window bounds against the currently connected displays in `cx`.
pub fn clamp_window_bounds(
    saved: SavedWindowState,
    cx: &App,
) -> (WindowBounds, Option<DisplayId>) {
    let displays = cx.displays();
    let rects: Vec<DisplayRect> = displays
        .iter()
        .map(|display| {
            let vis = display.visible_bounds();
            DisplayRect {
                x: f32::from(vis.origin.x),
                y: f32::from(vis.origin.y),
                width: f32::from(vis.size.width),
                height: f32::from(vis.size.height),
            }
        })
        .collect();
    let preferred_display = saved.display_uuid.as_deref().and_then(|wanted| {
        displays.iter().position(|display| {
            if display.uuid().ok().is_some_and(|u| u.to_string() == wanted) {
                return true;
            }
            #[cfg(target_os = "windows")]
            if monitor_device_name_from_display_id(display.id()).as_deref() == Some(wanted) {
                return true;
            }
            false
        })
    });

    let orig_x = saved.x;
    let orig_y = saved.y;
    let orig_w = saved.width;
    let orig_h = saved.height;
    let orig_max = saved.maximized;

    if let Some(clamped) = clamp_bounds_to_displays(saved, &rects, preferred_display) {
        let s = clamped.state;
        let bounds = Bounds {
            origin: point(px(s.x), px(s.y)),
            size: size(px(s.width), px(s.height)),
        };
        let display_id = displays[clamped.display_index].id();
        if clamped.was_offscreen {
            eprintln!(
                "miref: saved window position ({:.0},{:.0}) off-screen; centering {:.0}x{:.0} on display {:?} (maximized={})",
                orig_x, orig_y, s.width, s.height, display_id, s.maximized
            );
        } else {
            eprintln!(
                "miref: clamped window bounds ({:.0},{:.0} {:.0}x{:.0}, maximized={}) on display {:?}",
                s.x, s.y, s.width, s.height, s.maximized, display_id
            );
        }
        let wb = if s.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        };
        (wb, Some(display_id))
    } else {
        let w = if orig_w.is_finite() {
            orig_w.clamp(theme::WINDOW_MIN_W, MAX_WINDOW_DIM)
        } else {
            theme::WINDOW_MIN_W
        };
        let h = if orig_h.is_finite() {
            orig_h.clamp(theme::WINDOW_MIN_H, MAX_WINDOW_DIM)
        } else {
            theme::WINDOW_MIN_H
        };
        let centered = Bounds::centered(None, size(px(w), px(h)), cx);
        let wb = if orig_max {
            WindowBounds::Maximized(centered)
        } else {
            WindowBounds::Windowed(centered)
        };
        (wb, None)
    }
}

/// Load remembered window bounds and target display from `<root>/window.json`, falling back to
/// centered `default_size` when missing, corrupt, or non-finite.
pub fn load_window_bounds(
    root: &Path,
    default_size: [f32; 2],
    cx: &App,
) -> (WindowBounds, Option<DisplayId>) {
    let fallback = || {
        (
            WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(default_size[0]), px(default_size[1])),
                cx,
            )),
            None,
        )
    };
    let path = root.join(STATE_FILE);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return fallback();
    };
    let Ok(saved) = serde_json::from_str::<SavedWindowState>(&raw) else {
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
    clamp_window_bounds(saved, cx)
}

fn hwnd_key_from_window(window: &Window) -> isize {
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return 0 };
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => h.hwnd.get(),
        _ => 0,
    }
}

/// Save the window's restored size, position, and maximized flag to `<root>/window.json`
/// whenever they differ from the last persisted state for that window.
pub fn save_window_bounds(root: &Path, window: &Window) {
    let Some(state) = extract_window_bounds(window) else {
        return;
    };
    let hwnd_key = hwnd_key_from_window(window);
    if !LAST_SAVED.with(|cache| cache.borrow().should_save(hwnd_key, root, &state)) {
        return;
    }
    let path = root.join(STATE_FILE);
    if let Err(err) = std::fs::create_dir_all(root) {
        eprintln!("miref: failed to create dir for window state {}: {err}", root.display());
        return;
    }
    let Ok(json) = serde_json::to_string_pretty(&state) else {
        return;
    };
    let tmp = root.join(format!(".{STATE_FILE}.{}.tmp", std::process::id()));
    if let Err(err) = std::fs::write(&tmp, &json) {
        eprintln!("miref: failed to write temp window state {}: {err}", tmp.display());
        return;
    }
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        if let Err(err2) = std::fs::write(&path, &json) {
            eprintln!("miref: failed to save window state {}: {err} / {err2}", path.display());
            return;
        }
    }
    #[cfg(target_os = "windows")]
    if hwnd_key != 0 {
        let _ = super::ensure_parent_subclass(hwnd_key);
    }
    let (x, y, width, height, maximized) =
        (state.x, state.y, state.width, state.height, state.maximized);
    LAST_SAVED.with(|cache| cache.borrow_mut().record(hwnd_key, root.to_path_buf(), state));
    eprintln!(
        "miref: saved window bounds ({:.0},{:.0} {:.0}x{:.0}, maximized={})",
        x, y, width, height, maximized
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(x: f32, y: f32, width: f32, height: f32, maximized: bool) -> SavedWindowState {
        SavedWindowState { x, y, width, height, maximized, display_uuid: None }
    }

    #[test]
    fn extract_from_gpui_bounds_handles_windowed_maximized_fullscreen_and_invalid() {
        let normal = Bounds {
            origin: point(px(120.4), px(80.6)),
            size: size(px(1024.2), px(768.7)),
        };
        assert_eq!(
            extract_from_gpui_bounds(WindowBounds::Windowed(normal)),
            Some(state(120.0, 81.0, 1024.0, 769.0, false))
        );
        assert_eq!(
            extract_from_gpui_bounds(WindowBounds::Maximized(normal)),
            Some(state(120.0, 81.0, 1024.0, 769.0, true))
        );
        assert_eq!(extract_from_gpui_bounds(WindowBounds::Fullscreen(normal)), None);

        let tiny = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(theme::WINDOW_MIN_W - 1.0), px(theme::WINDOW_MIN_H)),
        };
        assert_eq!(extract_from_gpui_bounds(WindowBounds::Windowed(tiny)), None);

        let non_finite = Bounds {
            origin: point(px(f32::NAN), px(0.0)),
            size: size(px(1000.0), px(700.0)),
        };
        assert_eq!(extract_from_gpui_bounds(WindowBounds::Windowed(non_finite)), None);
    }

    #[test]
    fn clamp_bounds_to_displays_handles_multi_monitor_partial_and_offscreen() {
        let displays = [
            DisplayRect { x: 0.0, y: 0.0, width: 1920.0, height: 1040.0 },
            DisplayRect { x: -1920.0, y: 0.0, width: 1920.0, height: 1080.0 },
        ];

        // Fully visible on secondary negative-X display.
        let on_left = state(-1600.0, 120.0, 1000.0, 700.0, false);
        assert_eq!(
            clamp_bounds_to_displays(on_left.clone(), &displays, None),
            Some(ClampedWindowBounds {
                state: on_left.clone(),
                display_index: 1,
                was_offscreen: false,
            })
        );

        // Partially pushed off top & right edges of primary monitor and oversized height.
        let partial = state(1500.0, -60.0, 1200.0, 1400.0, true);
        assert_eq!(
            clamp_bounds_to_displays(partial, &displays, None),
            Some(ClampedWindowBounds {
                state: state(720.0, 0.0, 1200.0, 1040.0, true),
                display_index: 0,
                was_offscreen: false,
            })
        );

        // Completely off-screen (disconnected monitor) -> centered on primary display.
        let offscreen = state(4200.0, 2000.0, 1000.0, 600.0, false);
        assert_eq!(
            clamp_bounds_to_displays(offscreen, &displays, None),
            Some(ClampedWindowBounds {
                state: state(460.0, 220.0, 1000.0, 600.0, false),
                display_index: 0,
                was_offscreen: true,
            })
        );

        // Empty display list or non-finite coords -> None.
        assert_eq!(clamp_bounds_to_displays(on_left.clone(), &[], None), None);
        let bad = SavedWindowState { x: f32::INFINITY, ..on_left };
        assert_eq!(clamp_bounds_to_displays(bad, &displays, None), None);
    }

    #[test]
    fn clamp_bounds_disambiguates_positive_x_mixed_dpi_displays_via_preferred_display() {
        // Primary monitor: 1920x1080 at 100% -> logical work area [0..1920, 0..1040].
        // Right monitor: 3840x2160 at 200% starting at physical x=1920 -> GPUI divides origin
        // and size by 2.0 -> logical work area [960..2880, 0..1040], overlapping primary on [960..1920].
        let displays = [
            DisplayRect { x: 0.0, y: 0.0, width: 1920.0, height: 1040.0 },
            DisplayRect { x: 960.0, y: 0.0, width: 1920.0, height: 1040.0 },
        ];
        // Window saved on Monitor 1's left half: physical (2000, 100) 1600x1400 -> logical (1000, 50) 800x700.
        let on_right = SavedWindowState {
            x: 1000.0,
            y: 50.0,
            width: 800.0,
            height: 700.0,
            maximized: false,
            display_uuid: Some(r"\\.\DISPLAY2".into()),
        };

        // Preferred display 1 wins over equal-overlap Monitor 0.
        assert_eq!(
            clamp_bounds_to_displays(on_right.clone(), &displays, Some(1)),
            Some(ClampedWindowBounds {
                state: on_right.clone(),
                display_index: 1,
                was_offscreen: false,
            })
        );

        // If Monitor 1 is disconnected (only Monitor 0 present, preferred_display = None),
        // falls back cleanly onto Monitor 0 without leaving stale display_uuid.
        let fallback = clamp_bounds_to_displays(on_right, &displays[..1], None).unwrap();
        assert_eq!(fallback.display_index, 0);
        assert!(!fallback.was_offscreen);
        assert_eq!(fallback.state.display_uuid, None);
    }

    #[test]
    fn saved_window_state_display_uuid_serde_is_backward_compatible() {
        let legacy_json = r#"{"x":100.0,"y":200.0,"width":900.0,"height":700.0,"maximized":false}"#;
        let parsed: SavedWindowState = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed, state(100.0, 200.0, 900.0, 700.0, false));
        let serialized = serde_json::to_string(&parsed).unwrap();
        assert!(!serialized.contains("display_uuid"));

        let with_id = SavedWindowState {
            display_uuid: Some("display-2-uuid".into()),
            ..parsed
        };
        let roundtrip: SavedWindowState =
            serde_json::from_str(&serde_json::to_string(&with_id).unwrap()).unwrap();
        assert_eq!(roundtrip, with_id);
    }

    #[test]
    fn window_state_cache_isolates_multiple_windows() {
        let mut cache = WindowStateCache::default();
        let root = Path::new("/cfg");
        let st = state(100.0, 100.0, 900.0, 700.0, false);
        assert!(cache.should_save(0xA, root, &st));
        assert!(cache.should_save(0xB, root, &st));
        cache.record(0xA, root.to_path_buf(), st.clone());
        assert!(!cache.should_save(0xA, root, &st));
        assert!(cache.should_save(0xB, root, &st));
        cache.record(0xB, root.to_path_buf(), st.clone());
        cache.forget_window(0xA);
        assert!(cache.should_save(0xA, root, &st));
        assert!(!cache.should_save(0xB, root, &st));
    }
}
