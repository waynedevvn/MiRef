//! Linux platform implementation (Wayland + X11 through `gpui-fast-linux`):
//! Vulkan/GLES canvas surface handles, XDG desktop portal file/folder/screenshot dialogs
//! with `zenity`/`kdialog` fallback, `xdg-open` + `FileManager1` reveal, clipboard via GPUI
//! and `wl-copy`/`wl-paste`/`xclip`, libc `localtime_r`, and manual-download updater notice.
use super::{NativeDragEvent, SyncItem, SyncSnapshot};
use anyhow::{Result, bail};
use ashpd::WindowIdentifier;
use ashpd::desktop::ResponseError;
use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use ashpd::desktop::screenshot::Screenshot;
use gpui_kit::{Context, Window};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use ref_core::drop::RawImage;
use ref_core::i18n::tr;
use ref_core::update::{self, VerifiedRelease};
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};

pub type CanvasSurface = ref_canvas::linux::Surface;

#[allow(dead_code)]
pub const UPDATE_FEED: &str = update::FEED_LINUX;
#[allow(dead_code)]
pub const UPDATE_PLATFORM: &str = update::PLATFORM_LINUX;

const LINUX_UPDATE_DISABLED_MSG: &str =
    "Automatic updates are not available on Linux. Download new releases manually.";

static WARN_HOTKEY: Once = Once::new();
static WARN_FLAGS: Once = Once::new();
static WARN_ROTATE_CURSOR: Once = Once::new();
static WAYLAND_LEVEL_NOTICED: AtomicBool = AtomicBool::new(false);
static PENDING_NOTICE: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));
static X11_ABOVE_FOLLOWS: LazyLock<Mutex<HashMap<u32, (u64, bool)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static X11_WATCHER_STARTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static MAXIMIZE_OVER_TASKBAR: std::cell::RefCell<HashSet<gpui_kit::WindowId>> =
        std::cell::RefCell::default();
}

const WAYLAND_LEVEL_NOTICE: &str = ref_core::i18n::tr_key(
    "Wayland does not allow apps to change window stacking (Always on top/bottom). Use an X11 session or your compositor's window rules.",
);

/// No-op RAII drag guard on Linux: GPUI's `ExternalPaths` drag-and-drop already delivers external
/// file drops on both Wayland and X11.
pub struct DragHookGuard;

impl DragHookGuard {
    pub fn install(
        _window: &Window,
        _enabled: Arc<AtomicBool>,
        _sink: impl Fn(NativeDragEvent) + Send + Sync + 'static,
    ) -> Self {
        Self
    }
}

// GPUI supplies same-window pointer events on Linux. Window managers own native move loops.
pub fn begin_tab_pointer(_window: &Window) -> bool { true }

pub fn end_tab_pointer() {}

pub fn set_window_move_observation(_window: &Window, _enabled: bool) {}

// ---------------------------------------------------------------------------
// Process initialization, DPI, window bounds & chrome
// ---------------------------------------------------------------------------

pub fn init_process() {}

pub fn log_window_dpi(_window: &Window, _reason: &str) {}

/// Linux relies on native window manager / compositor chrome rather than custom caption buttons.
pub fn render_window_controls(
    _window: &Window,
    _hidden: bool,
    _explicit_locked: bool,
) -> Option<gpui_kit::AnyElement> {
    None
}

/// Center the window at `default_size` on Linux.
pub fn load_window_bounds(
    _root: &Path,
    default_size: [f32; 2],
    cx: &gpui_kit::App,
) -> (gpui_kit::WindowBounds, Option<gpui_kit::DisplayId>) {
    (
        gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
            None,
            gpui_kit::size(gpui_kit::px(default_size[0]), gpui_kit::px(default_size[1])),
            cx,
        )),
        None,
    )
}

pub fn save_window_bounds(_root: &Path, _window: &Window) {}

const MAX_WINDOW_DIM: f32 = 16384.0;

/// Read one live window's restored bounds (global top-left) and maximized flag.
///
/// Wayland does not expose programmatic placement, so this is what the compositor reported through
/// GPUI; the bounds are still persisted so session restore can reopen at the same size.
pub fn query_window_bounds(window: &Window) -> Option<super::WindowRect> {
    let (bounds, maximized) = match window.window_bounds() {
        gpui_kit::WindowBounds::Windowed(bounds) => (bounds, false),
        gpui_kit::WindowBounds::Maximized(bounds) => (bounds, true),
        gpui_kit::WindowBounds::Fullscreen(_) => return None,
    };
    let (x, y, width, height) = (
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    );
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if width < ref_core::theme::WINDOW_MIN_W || height < ref_core::theme::WINDOW_MIN_H {
        return None;
    }
    Some(super::WindowRect {
        x: x.round(),
        y: y.round(),
        width: width.clamp(ref_core::theme::WINDOW_MIN_W, MAX_WINDOW_DIM).round(),
        height: height.clamp(ref_core::theme::WINDOW_MIN_H, MAX_WINDOW_DIM).round(),
        maximized,
        display_uuid: None,
    })
}

/// Fit restored bounds within the hosting display, or center them on the first connected display.
pub fn clamp_window_bounds(
    bounds: super::WindowRect,
    default_size: [f32; 2],
    cx: &gpui_kit::App,
) -> (gpui_kit::WindowBounds, Option<gpui_kit::DisplayId>) {
    let width = if bounds.width.is_finite() {
        bounds.width.clamp(ref_core::theme::WINDOW_MIN_W, MAX_WINDOW_DIM)
    } else {
        default_size[0].clamp(ref_core::theme::WINDOW_MIN_W, MAX_WINDOW_DIM)
    };
    let height = if bounds.height.is_finite() {
        bounds.height.clamp(ref_core::theme::WINDOW_MIN_H, MAX_WINDOW_DIM)
    } else {
        default_size[1].clamp(ref_core::theme::WINDOW_MIN_H, MAX_WINDOW_DIM)
    };
    let mut displays = Vec::new();
    for display in cx.displays() {
        let visible = display.visible_bounds();
        displays.push((
            display.id(),
            f32::from(visible.origin.x),
            f32::from(visible.origin.y),
            f32::from(visible.size.width),
            f32::from(visible.size.height),
        ));
    }
    let ([x, y, width, height], display_id) =
        super::clamp_to_work_area([bounds.x, bounds.y, width, height], &displays);
    let rect = gpui_kit::Bounds {
        origin: gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y)),
        size: gpui_kit::size(gpui_kit::px(width), gpui_kit::px(height)),
    };
    let windowed = if bounds.maximized {
        gpui_kit::WindowBounds::Maximized(rect)
    } else {
        gpui_kit::WindowBounds::Windowed(rect)
    };
    (windowed, display_id)
}

// ---------------------------------------------------------------------------
// Canvas host & window chrome
// ---------------------------------------------------------------------------

pub fn attach_canvas(window: &Window) -> Result<CanvasSurface, String> {
    let display = HasDisplayHandle::display_handle(window)
        .map_err(|e| format!("Could not obtain Linux display handle: {e}"))?;
    let win = HasWindowHandle::window_handle(window)
        .map_err(|e| format!("Could not obtain Linux window handle: {e}"))?;
    let viewport = window.viewport_size();
    let scale = window.scale_factor().max(0.5);
    let width = (f32::from(viewport.width) * scale).round().max(1.0) as u32;
    let height = (f32::from(viewport.height) * scale).round().max(1.0) as u32;
    Ok(CanvasSurface {
        raw_display_handle: display.as_raw(),
        raw_window_handle: win.as_raw(),
        width,
        height,
    })
}

pub fn sync_canvas_bounds(_window: &Window) {}

pub fn unregister_window(window: &Window) {
    let id = window.window_handle().window_id();
    MAXIMIZE_OVER_TASKBAR.with(|set| {
        set.borrow_mut().remove(&id);
    });
    if let Some(xid) = x11_window_id(window)
        && let Ok(mut follows) = X11_ABOVE_FOLLOWS.lock()
    {
        follows.remove(&xid);
    }
}

pub fn set_rounded_corners(_window: &Window, _rounded: bool) {}

pub fn set_maximize_over_taskbar(window: &Window, over_taskbar: bool) {
    let id = window.window_handle().window_id();
    MAXIMIZE_OVER_TASKBAR.with(|set| {
        let mut set = set.borrow_mut();
        if over_taskbar {
            set.insert(id);
        } else {
            set.remove(&id);
        }
    });
}

pub fn set_resize_border_width(_window: &Window, _width_px: u32) {}

pub fn focus_window(window: &Window) {
    if let Some(xid) = x11_window_id(window) {
        let _ = x11_activate_window(xid);
    }
    window.activate_window();
}

pub fn take_platform_notice() -> Option<String> {
    PENDING_NOTICE.lock().ok().and_then(|mut slot| slot.take())
}

pub fn sync_pur_assoc(_file_assoc: bool, _thumbnails: bool) -> std::result::Result<(), String> {
    Ok(())
}

pub fn set_window_buttons(_window: &Window, _hidden: bool) {}

pub fn window_minimized(_window: &Window) -> bool {
    false
}

pub fn window_is_maximized(window: &Window) -> bool {
    window.is_maximized() || window.is_fullscreen()
}

/// macOS/Linux minimize through the platform window (`SW_MINIMIZE` style repair is Windows-only).
pub fn minimize_window(window: &Window) {
    window.minimize_window();
}

pub fn toggle_maximize_window(window: &Window, _cx: &mut gpui_kit::App) {
    if window.is_fullscreen() {
        window.toggle_fullscreen();
        return;
    }
    let id = window.window_handle().window_id();
    let over_taskbar = MAXIMIZE_OVER_TASKBAR.with(|set| set.borrow().contains(&id));
    if over_taskbar {
        window.toggle_fullscreen();
    } else {
        window.zoom_window();
    }
}

pub fn set_window_locked(_window: &Window, _locked: bool) {}

pub fn window_work_area(window: &Window, cx: &gpui_kit::App) -> Option<[f32; 4]> {
    let display = window.display(cx).or_else(|| cx.displays().into_iter().next())?;
    let v = display.visible_bounds();
    Some([
        f32::from(v.origin.x),
        f32::from(v.origin.y),
        f32::from(v.size.width),
        f32::from(v.size.height),
    ])
}

pub fn set_window_frame(window: &Window, rect: [f32; 4], cx: &mut gpui_kit::App) {
    if !rect.iter().all(|v| v.is_finite()) || rect[2] < 1.0 || rect[3] < 1.0 {
        return;
    }
    let handle = window.window_handle();
    let w = rect[2];
    let h = rect[3];
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, _| {
            // A maximized window ignores resize requests: restore it first.
            if window.is_maximized() {
                window.zoom_window();
            }
            window.resize(gpui_kit::size(gpui_kit::px(w), gpui_kit::px(h)));
        });
    });
}

fn x11_window_id(window: &Window) -> Option<u32> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok(),
        _ => None,
    }
}

fn is_wayland_window(window: &Window) -> bool {
    HasWindowHandle::window_handle(window)
        .map(|h| matches!(h.as_raw(), RawWindowHandle::Wayland(_)))
        .unwrap_or_else(|_| is_wayland_session())
}

fn emit_wayland_level_notice_once() {
    if !WAYLAND_LEVEL_NOTICED.swap(true, Ordering::Relaxed) {
        let msg = tr(WAYLAND_LEVEL_NOTICE).into_owned();
        eprintln!("miref: {msg}");
        if let Ok(mut slot) = PENDING_NOTICE.lock() {
            *slot = Some(msg);
        }
    }
}

struct X11Atoms {
    net_wm_state: x11rb::protocol::xproto::Atom,
    state_above: x11rb::protocol::xproto::Atom,
    state_below: x11rb::protocol::xproto::Atom,
    active_window: x11rb::protocol::xproto::Atom,
    client_list: x11rb::protocol::xproto::Atom,
    wm_name: x11rb::protocol::xproto::Atom,
    net_wm_name: x11rb::protocol::xproto::Atom,
    wm_pid: x11rb::protocol::xproto::Atom,
    window_type: x11rb::protocol::xproto::Atom,
    window_type_normal: x11rb::protocol::xproto::Atom,
}

impl X11Atoms {
    fn intern(conn: &impl x11rb::protocol::xproto::ConnectionExt) -> Option<Self> {
        let atom = |name: &[u8]| conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom);
        Some(Self {
            net_wm_state: atom(b"_NET_WM_STATE")?,
            state_above: atom(b"_NET_WM_STATE_ABOVE")?,
            state_below: atom(b"_NET_WM_STATE_BELOW")?,
            active_window: atom(b"_NET_ACTIVE_WINDOW")?,
            client_list: atom(b"_NET_CLIENT_LIST")?,
            wm_name: atom(b"WM_NAME")?,
            net_wm_name: atom(b"_NET_WM_NAME")?,
            wm_pid: atom(b"_NET_WM_PID")?,
            window_type: atom(b"_NET_WM_WINDOW_TYPE")?,
            window_type_normal: atom(b"_NET_WM_WINDOW_TYPE_NORMAL")?,
        })
    }
}

fn x11_send_state_message(
    conn: &(impl x11rb::connection::Connection + x11rb::protocol::xproto::ConnectionExt),
    root: x11rb::protocol::xproto::Window,
    xid: u32,
    net_wm_state: x11rb::protocol::xproto::Atom,
    data: [u32; 5],
) -> Option<()> {
    use x11rb::protocol::xproto::{ClientMessageEvent, EventMask};
    let event = ClientMessageEvent::new(32, xid, net_wm_state, data);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .ok()?;
    conn.flush().ok()?;
    Some(())
}

fn x11_activate_window(xid: u32) -> Option<()> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let active_atom = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").ok()?.reply().ok()?.atom;
    let event = ClientMessageEvent::new(
        32,
        xid,
        active_atom,
        [super::x11_ewmh::NET_WM_SOURCE_APPLICATION, 0, 0, 0, 0],
    );
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )
    .ok()?;
    conn.flush().ok()?;
    Some(())
}

fn x11_active_window(
    conn: &impl x11rb::protocol::xproto::ConnectionExt,
    root: x11rb::protocol::xproto::Window,
    atom_active: x11rb::protocol::xproto::Atom,
) -> u32 {
    use x11rb::protocol::xproto::AtomEnum;
    conn.get_property(false, root, atom_active, AtomEnum::WINDOW, 0, 1)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| r.value32()?.next())
        .unwrap_or(0)
}

fn ensure_x11_active_watcher() {
    if X11_WATCHER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("miref-x11-levels".into()).spawn(|| {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::Event as XEvent;
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, EventMask};
        let Ok((conn, screen_num)) = x11rb::connect(None) else {
            X11_WATCHER_STARTED.store(false, Ordering::Release);
            return;
        };
        let root = conn.setup().roots[screen_num].root;
        let Some(atoms) = X11Atoms::intern(&conn) else {
            X11_WATCHER_STARTED.store(false, Ordering::Release);
            return;
        };
        if conn
            .change_window_attributes(
                root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .ok()
            .and_then(|c| c.check().ok())
            .is_none()
        {
            X11_WATCHER_STARTED.store(false, Ordering::Release);
            return;
        }
        loop {
            match conn.wait_for_event() {
                Ok(XEvent::PropertyNotify(ev)) if ev.atom == atoms.active_window => {
                    let active = x11_active_window(&conn, root, atoms.active_window);
                    let mut updates = Vec::new();
                    if let Ok(mut follows) = X11_ABOVE_FOLLOWS.lock() {
                        let own_xids: Vec<u32> = follows.keys().copied().collect();
                        for (&xid, (target, currently_above)) in follows.iter_mut() {
                            let next = super::x11_ewmh::above_app_should_float(
                                *target,
                                active,
                                &own_xids,
                                *currently_above,
                            );
                            if next != *currently_above {
                                *currently_above = next;
                                updates.push((xid, next));
                            }
                        }
                    }
                    for (xid, float) in updates {
                        let action = if float {
                            super::x11_ewmh::NET_WM_STATE_ADD
                        } else {
                            super::x11_ewmh::NET_WM_STATE_REMOVE
                        };
                        let _ = x11_send_state_message(
                            &conn,
                            root,
                            xid,
                            atoms.net_wm_state,
                            [action, atoms.state_above, 0, super::x11_ewmh::NET_WM_SOURCE_APPLICATION, 0],
                        );
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    X11_WATCHER_STARTED.store(false, Ordering::Release);
                    break;
                }
            }
        }
    });
    if spawned.is_err() {
        X11_WATCHER_STARTED.store(false, Ordering::Release);
    }
}

fn x11_apply_window_level(xid: u32, level: ref_core::modes::WindowLevel) -> Option<()> {
    use x11rb::connection::Connection as _;
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let atoms = X11Atoms::intern(&conn)?;
    for msg in super::x11_ewmh::plan_level_messages(level, atoms.state_above, atoms.state_below) {
        let _ = x11_send_state_message(&conn, root, xid, atoms.net_wm_state, msg.0);
    }
    match level {
        ref_core::modes::WindowLevel::AboveApp(target) => {
            let active = x11_active_window(&conn, root, atoms.active_window);
            let float = {
                let mut follows = X11_ABOVE_FOLLOWS.lock().ok()?;
                let own_xids: Vec<u32> = follows.keys().copied().chain(std::iter::once(xid)).collect();
                let next = super::x11_ewmh::above_app_should_float(target, active, &own_xids, false);
                follows.insert(xid, (target, next));
                next
            };
            let action = if float {
                super::x11_ewmh::NET_WM_STATE_ADD
            } else {
                super::x11_ewmh::NET_WM_STATE_REMOVE
            };
            let _ = x11_send_state_message(
                &conn,
                root,
                xid,
                atoms.net_wm_state,
                [action, atoms.state_above, 0, super::x11_ewmh::NET_WM_SOURCE_APPLICATION, 0],
            );
            ensure_x11_active_watcher();
        }
        _ => {
            if let Ok(mut follows) = X11_ABOVE_FOLLOWS.lock() {
                follows.remove(&xid);
            }
        }
    }
    Some(())
}

pub fn set_window_flags(
    window: &Window,
    level: ref_core::modes::WindowLevel,
    transparent: bool,
    click_through: bool,
    opacity: f64,
) {
    if let Some(xid) = x11_window_id(window) {
        let _ = x11_apply_window_level(xid, level);
    } else if is_wayland_window(window) && level != ref_core::modes::WindowLevel::Normal {
        emit_wayland_level_notice_once();
    }
    if transparent || click_through || (opacity - 1.0).abs() > f64::EPSILON {
        WARN_FLAGS.call_once(|| {
            eprintln!("miref: window overlay/transparency flags are not yet supported on Linux");
        });
    }
}

pub fn list_app_windows() -> Vec<ref_core::modes::AppWindow> {
    if is_wayland_session() {
        return Vec::new();
    }
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let root = conn.setup().roots[screen_num].root;
    let Some(atoms) = X11Atoms::intern(&conn) else {
        return Vec::new();
    };
    let Ok(list_cookie) = conn.get_property(false, root, atoms.client_list, AtomEnum::WINDOW, 0, 1024) else {
        return Vec::new();
    };
    let Ok(list_reply) = list_cookie.reply() else {
        return Vec::new();
    };
    let Some(xids) = list_reply.value32() else {
        return Vec::new();
    };
    let own_pid = std::process::id();
    let mut raw = Vec::new();
    for xid in xids {
        let pid = conn
            .get_property(false, xid, atoms.wm_pid, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32()?.next());
        let types: Vec<u32> = conn
            .get_property(false, xid, atoms.window_type, AtomEnum::ATOM, 0, 8)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|it| it.collect()))
            .unwrap_or_default();
        let normal_type = types.is_empty() || types.contains(&atoms.window_type_normal);
        let title = conn
            .get_property(false, xid, atoms.net_wm_name, AtomEnum::ANY, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|r| !r.value.is_empty())
            .map(|r| String::from_utf8_lossy(&r.value).into_owned())
            .or_else(|| {
                conn.get_property(false, xid, atoms.wm_name, AtomEnum::ANY, 0, 256)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .filter(|r| !r.value.is_empty())
                    .map(|r| String::from_utf8_lossy(&r.value).into_owned())
            })
            .unwrap_or_default();
        raw.push(super::x11_ewmh::RawX11Window { xid, pid, normal_type, title });
    }
    super::x11_ewmh::filter_x11_windows(raw, own_pid)
}

pub fn set_overlay_interactive_rects(_window: &Window, _rects: Vec<super::InteractiveRect>) {}

pub fn init_click_through_hotkey(_tx: async_channel::Sender<()>) {
    WARN_HOTKEY.call_once(|| {
        eprintln!("miref: global click-through hotkey is not supported on Linux");
    });
}

pub fn set_click_through_hotkey(active: bool) {
    if active {
        WARN_HOTKEY.call_once(|| {
            eprintln!("miref: global click-through hotkey is not supported on Linux");
        });
    }
}

pub fn set_rotate_cursor(angle_deg: Option<f64>) {
    if angle_deg.is_some() {
        WARN_ROTATE_CURSOR.call_once(|| {
            eprintln!("miref: custom rotate cursor is not yet supported on Linux");
        });
    }
}

// ---------------------------------------------------------------------------
// Clipboard (GPUI text + wl-copy / wl-paste / xclip for PNG & rich reads)
// ---------------------------------------------------------------------------

fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

const CLIP_IMAGE_MIMES: &[&str] = &[
    "image/gif",
    "image/webp",
    "image/png",
    "image/jpeg",
    "image/tiff",
];
const MIREF_CLIPBOARD_MIME: &str = "application/x-miref+json";

fn clipboard_companion_path() -> PathBuf {
    crate::store::temp_dir(&crate::store::FileStore::config_root()).join("miref-clipboard-items.txt")
}

fn write_clipboard_companion(image_bytes: Option<&[u8]>, items: Option<&str>) {
    let path = clipboard_companion_path();
    if let (Some(bytes), Some(payload)) = (image_bytes, items)
        && let Some(record) = super::encode_clipboard_companion(bytes, payload)
    {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, record);
    } else {
        let _ = std::fs::remove_file(&path);
    }
}

fn read_clipboard_companion(image_bytes: &[u8]) -> Option<String> {
    let record = std::fs::read(clipboard_companion_path()).ok()?;
    super::match_clipboard_companion(&record, image_bytes)
}

fn run_clip_read(wayland: bool, args: &[&str]) -> Option<Vec<u8>> {
    let cmd = if wayland { "wl-paste" } else { "xclip" };
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

fn read_clip_targets(wayland: bool) -> Option<Vec<String>> {
    let bytes = if wayland {
        run_clip_read(true, &["--list-types"])
    } else {
        run_clip_read(false, &["-selection", "clipboard", "-t", "TARGETS", "-o"])
    }?;
    let text = String::from_utf8_lossy(&bytes);
    let targets: Vec<String> = text.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
    (!targets.is_empty()).then_some(targets)
}

fn read_clip_mime(wayland: bool, mime: &str) -> Option<Vec<u8>> {
    if wayland {
        run_clip_read(true, &["--no-newline", "--type", mime])
    } else {
        run_clip_read(false, &["-selection", "clipboard", "-t", mime, "-o"])
    }
}

/// Read one clipboard target through a bounded stdout reader: the helper is killed and the target
/// dropped once it produces more than `max` bytes, so an oversized payload is never buffered.
fn read_clip_mime_max(wayland: bool, mime: &str, max: usize) -> Option<Vec<u8>> {
    let (cmd, args): (&str, Vec<&str>) = if wayland {
        ("wl-paste", vec!["--no-newline", "--type", mime])
    } else {
        ("xclip", vec!["-selection", "clipboard", "-t", mime, "-o"])
    };
    let mut child = Command::new(cmd)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let read = super::read_bounded(stdout, max);
    if read.is_none() {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    let bytes = read?;
    (status.success() && !bytes.is_empty()).then_some(bytes)
}

pub fn read_clipboard() -> SyncSnapshot {
    let order: &[bool] = if is_wayland_session() { &[true, false] } else { &[false, true] };
    let Some((wayland, targets)) = order.iter().find_map(|&w| read_clip_targets(w).map(|t| (w, t)))
    else {
        return SyncSnapshot::default();
    };
    let has = |mime: &str| targets.iter().any(|t| t.eq_ignore_ascii_case(mime));
    let mut item = SyncItem::default();

    if has(MIREF_CLIPBOARD_MIME)
        && let Some(raw) = read_clip_mime(wayland, MIREF_CLIPBOARD_MIME)
        && let Ok(text) = String::from_utf8(raw)
        && let Some(text) = super::clipboard_items_text(text)
    {
        return SyncSnapshot { items: vec![SyncItem { text: Some(text), ..Default::default() }] };
    }

    if has("text/uri-list")
        && let Some(raw) = read_clip_mime(wayland, "text/uri-list")
    {
        for line in String::from_utf8_lossy(&raw).lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(path) = file_uri_to_path(trimmed) {
                item.local_paths.push(path);
            } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                item.urls.push(trimmed.to_owned());
            }
        }
    }

    // Next to a PureRef payload the companion image is read through a bounded reader.
    let pureref = ["pureref/binary", "application/x-qt-windows-mime;value=\"pureref/binary\""];
    let image_cap = super::clipboard_image_cap(pureref.iter().any(|m| has(m)));
    for &mime in CLIP_IMAGE_MIMES {
        if has(mime)
            && let Some(bytes) = if image_cap == usize::MAX {
                read_clip_mime(wayland, mime)
            } else {
                read_clip_mime_max(wayland, mime, image_cap)
            }
        {
            if let Some(payload) = read_clipboard_companion(&bytes) {
                return SyncSnapshot { items: vec![SyncItem { text: Some(payload), ..Default::default() }] };
            }
            item.images.push(RawImage { uti: mime.to_owned(), bytes });
            break;
        }
    }

    if has("text/html")
        && let Some(raw) = read_clip_mime(wayland, "text/html")
    {
        let html = String::from_utf8_lossy(&raw).into_owned();
        if !html.trim().is_empty() {
            item.html.push(html);
        }
    }

    for mime in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"] {
        if has(mime)
            && let Some(raw) = read_clip_mime(wayland, mime)
        {
            let text = String::from_utf8_lossy(&raw).into_owned();
            if !text.is_empty() {
                item.text = Some(text);
                break;
            }
        }
    }

    for mime in pureref {
        if has(mime)
            && let Some(bytes) = read_clip_mime_max(wayland, mime, 16 * 1024 * 1024)
            && !bytes.is_empty()
        {
            item.pureref_binary = Some(bytes);
            break;
        }
    }

    if item.local_paths.is_empty()
        && item.images.is_empty()
        && item.urls.is_empty()
        && item.html.is_empty()
        && item.text.is_none()
        && item.pureref_binary.is_none()
    {
        SyncSnapshot::default()
    } else {
        SyncSnapshot { items: vec![item] }
    }
}

/// No system change counter here: only MiRef's own writes order the clipboard.
pub fn clipboard_change_count() -> u64 {
    0
}

/// No platform decoder beyond the Rust ones on Linux.
pub fn native_compat_png(_bytes: &[u8], _side: u32) -> Option<Vec<u8>> {
    None
}

pub fn write_clipboard_text(text: String, cx: &mut Context<crate::Studio>) {
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
}

fn pipe_to_command(program: &str, args: &[&str], data: &[u8]) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(data).is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    }
    child.wait().is_ok_and(|s| s.success())
}

fn write_clipboard_mime_bytes(mime: String, bytes: Vec<u8>, thread_name: &str) {
    let wayland = is_wayland_session();
    let _ = std::thread::Builder::new().name(thread_name.into()).spawn(move || {
        let ok = if wayland {
            pipe_to_command("wl-copy", &["--type", &mime], &bytes)
        } else {
            pipe_to_command("xclip", &["-selection", "clipboard", "-t", &mime, "-i"], &bytes)
        };
        if !ok {
            eprintln!("miref: could not copy {mime} to clipboard (install wl-clipboard or xclip)");
        }
    });
}

/// Put a PNG image or private MiRef payload on the system clipboard. Single-MIME Linux CLI tools
/// (`wl-copy`/`xclip`) expose the PNG to other apps while a hash-keyed companion file lets MiRef
/// restore the real items on paste (same window, another tab/window, or after restart).
pub fn write_clipboard_rich(text: String, png: Option<Vec<u8>>, cx: &mut Context<crate::Studio>) {
    let plan = super::plan_rich_clipboard(&text, png.as_deref());
    if plan.is_empty() {
        return;
    }
    if let Some(png_bytes) = plan.png {
        write_clipboard_companion(Some(png_bytes), plan.items);
        if let Some(png) = png {
            write_clipboard_png(png, cx);
        }
    } else if let Some(items) = plan.items {
        write_clipboard_companion(None, None);
        write_clipboard_mime_bytes(MIREF_CLIPBOARD_MIME.into(), items.as_bytes().to_vec(), "miref-clip-items");
    }
}

/// Put an image (PNG rendition or exact MIME) on the clipboard; never writes the MiRef JSON as plain text.
pub fn write_clipboard_image(
    text: String, mime: String, bytes: Vec<u8>, compat: Option<Vec<u8>>, cx: &mut Context<crate::Studio>,
) {
    let plan = super::plan_image_clipboard(&text, &mime, &bytes, compat.as_deref());
    if plan.is_empty() {
        return;
    }
    if let Some(png_bytes) = plan.png {
        write_clipboard_companion(Some(png_bytes), plan.items);
        let owned_png = if mime == "image/png" { bytes } else { compat.unwrap_or_default() };
        write_clipboard_png(owned_png, cx);
    } else if let Some((exact_mime, exact_bytes)) = plan.exact {
        let exact_mime = exact_mime.to_owned();
        write_clipboard_companion(Some(exact_bytes), plan.items);
        write_clipboard_mime_bytes(exact_mime, bytes, "miref-clip-image");
    } else if let Some(items) = plan.items {
        write_clipboard_companion(None, None);
        write_clipboard_mime_bytes(MIREF_CLIPBOARD_MIME.into(), items.as_bytes().to_vec(), "miref-clip-items");
    }
}

pub fn write_clipboard_png(png: Vec<u8>, _cx: &mut Context<crate::Studio>) {
    let wayland = is_wayland_session();
    let _ = std::thread::Builder::new().name("miref-clip-png".into()).spawn(move || {
        let ok = if wayland {
            pipe_to_command("wl-copy", &["--type", "image/png"], &png)
                || pipe_to_command("xclip", &["-selection", "clipboard", "-t", "image/png", "-i"], &png)
        } else {
            pipe_to_command("xclip", &["-selection", "clipboard", "-t", "image/png", "-i"], &png)
                || pipe_to_command("wl-copy", &["--type", "image/png"], &png)
        };
        if !ok {
            eprintln!("miref: could not copy PNG to clipboard (install wl-clipboard or xclip)");
        }
    });
}

/// Put staged file paths on the Linux clipboard as `text/uri-list` (`#113`).
pub fn write_clipboard_file_paths(paths: &[PathBuf]) -> std::result::Result<(), String> {
    if paths.is_empty() {
        return Err("No file paths to copy".into());
    }
    let mut uri_list = String::new();
    for path in paths {
        uri_list.push_str(&path_to_file_uri(path));
        uri_list.push_str("\r\n");
    }
    let bytes = uri_list.into_bytes();
    let wayland = is_wayland_session();
    let ok = if wayland {
        pipe_to_command("wl-copy", &["--type", "text/uri-list"], &bytes)
            || pipe_to_command("xclip", &["-selection", "clipboard", "-t", "text/uri-list", "-i"], &bytes)
    } else {
        pipe_to_command("xclip", &["-selection", "clipboard", "-t", "text/uri-list", "-i"], &bytes)
            || pipe_to_command("wl-copy", &["--type", "text/uri-list"], &bytes)
    };
    if ok {
        Ok(())
    } else {
        Err("Could not copy file list to clipboard (install wl-clipboard or xclip)".into())
    }
}

/// Query the live window top-left origin in global logical coordinates (including fullscreen).
pub fn content_screen_origin(window: &Window) -> Option<[f64; 2]> {
    if let Some(xid) = x11_window_id(window)
        && let Some([px, py]) = x11_window_root_origin(xid)
    {
        let scale = f64::from(window.scale_factor()).max(1.0);
        return Some([f64::from(px) / scale, f64::from(py) / scale]);
    }
    let bounds = match window.window_bounds() {
        gpui_kit::WindowBounds::Windowed(b)
        | gpui_kit::WindowBounds::Maximized(b)
        | gpui_kit::WindowBounds::Fullscreen(b) => b,
    };
    let (x, y) = (f64::from(f32::from(bounds.origin.x)), f64::from(f32::from(bounds.origin.y)));
    if x.is_finite() && y.is_finite() { Some([x, y]) } else { None }
}

fn x11_window_root_origin(xid: u32) -> Option<[i32; 2]> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let reply = conn.translate_coordinates(xid, root, 0, 0).ok()?.reply().ok()?;
    Some([i32::from(reply.dst_x), i32::from(reply.dst_y)])
}

/// Sample one 1×1 screen pixel at window-local logical coordinates on Linux X11 (`#43`).
pub fn sample_screen_pixel_for_window(
    window: &Window,
    local_logical: [f64; 2],
) -> super::ScreenPixelSample {
    if is_wayland_session() {
        return super::ScreenPixelSample::Unavailable;
    }
    let Some(xid) = x11_window_id(window) else {
        return super::ScreenPixelSample::Unavailable;
    };
    let Some([ox, oy]) = x11_window_root_origin(xid) else {
        return super::ScreenPixelSample::Unavailable;
    };
    let scale = f64::from(window.scale_factor()).max(1.0);
    let Some([px, py]) = super::window_local_to_screen_point([f64::from(ox), f64::from(oy)], local_logical, scale) else {
        return super::ScreenPixelSample::Unavailable;
    };
    sample_screen_pixel([px, py])
}

/// Sample one 1×1 screen pixel on Linux X11 via `x11rb` `get_image` (`#43`).
/// Wayland forbids unprompted screen reads outside the app, returning `Unavailable`.
pub fn sample_screen_pixel(global_logical: [f64; 2]) -> super::ScreenPixelSample {
    if is_wayland_session() {
        return super::ScreenPixelSample::Unavailable;
    }
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat};
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return super::ScreenPixelSample::Unavailable;
    };
    let screen = &conn.setup().roots[screen_num];
    let Some(visual) = screen
        .allowed_depths
        .iter()
        .flat_map(|d| d.visuals.iter())
        .find(|v| v.visual_id == screen.root_visual)
    else {
        return super::ScreenPixelSample::Unavailable;
    };
    let x = global_logical[0].round().clamp(i16::MIN as f64, i16::MAX as f64) as i16;
    let y = global_logical[1].round().clamp(i16::MIN as f64, i16::MAX as f64) as i16;
    let Ok(cookie) = conn.get_image(ImageFormat::Z_PIXMAP, screen.root, x, y, 1, 1, u32::MAX) else {
        return super::ScreenPixelSample::Unavailable;
    };
    let Ok(reply) = cookie.reply() else {
        return super::ScreenPixelSample::Unavailable;
    };
    match super::x11_ewmh::decode_zpixmap_pixel(
        &reply.data,
        visual.red_mask,
        visual.green_mask,
        visual.blue_mask,
    ) {
        Some(rgba) => super::ScreenPixelSample::Color(rgba),
        None => super::ScreenPixelSample::Unavailable,
    }
}

// ---------------------------------------------------------------------------
// Interactive screen region capture (XDG Screenshot portal)
// ---------------------------------------------------------------------------

pub fn hide_for_overlay(window: &Window) -> bool {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    let Some(xid) = x11_window_id(window) else { return false };
    let Ok((conn, _)) = x11rb::connect(None) else { return false };
    if conn.unmap_window(xid).is_ok() {
        let _ = conn.flush();
        true
    } else {
        false
    }
}

pub fn restore_from_overlay(window: &Window, activate: bool) {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    if let Some(xid) = x11_window_id(window)
        && let Ok((conn, _)) = x11rb::connect(None)
    {
        let _ = conn.map_window(xid);
        let _ = conn.flush();
        // Round-trip sync so the X server processes MapWindow before EWMH _NET_WM_STATE messages.
        let _ = conn.get_input_focus().ok().and_then(|c| c.reply().ok());
        if activate {
            let _ = x11_activate_window(xid);
        }
    }
}

pub fn hide_for_capture(_window: &Window) -> bool {
    false
}

pub fn restore_after_capture(_window: &Window, _was_hidden: bool) {}

/// Use the desktop portal's interactive colour picker on Wayland and X11.
pub fn pick_screen_color() -> async_channel::Receiver<Result<Option<[u8; 4]>, ()>> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = std::thread::Builder::new().name("miref-color-picker".into()).spawn(move || {
        let result = async_io::block_on(async {
            ashpd::desktop::Color::pick().send().await?.response()
        });
        let result = match result {
            Ok(color) => {
                let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                Ok(Some([channel(color.red()), channel(color.green()), channel(color.blue()), 255]))
            }
            Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(None),
            Err(_) => Err(()),
        };
        let _ = tx.try_send(result);
    });
    rx
}

pub fn capture_screen_region() -> std::result::Result<Option<Vec<u8>>, String> {
    let response = async_io::block_on(async {
        Screenshot::request()
            .interactive(true)
            .modal(true)
            .send()
            .await?
            .response()
    });
    match response {
        Ok(shot) => {
            let uri = shot.uri().as_str();
            let path = file_uri_to_path(uri)
                .ok_or_else(|| format!("Screenshot portal returned an unsupported URI: {uri}"))?;
            let bytes = std::fs::read(&path)
                .map_err(|e| format!("Could not read captured screenshot: {e}"))?;
            Ok(Some(bytes))
        }
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(None),
        Err(ashpd::Error::PortalNotFound(_)) => Err(
            "Screen capture is not available on this desktop (xdg-desktop-portal screenshot backend not found)."
                .into(),
        ),
        Err(err) => Err(format!("Screen capture failed: {err}")),
    }
}

// ---------------------------------------------------------------------------
// Open URL, reveal path & file / folder dialogs
// ---------------------------------------------------------------------------

pub fn open_url(url: &str, _cx: &mut Context<crate::Studio>) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    let allowed = trimmed.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:"));
    if !allowed {
        eprintln!("miref: refused to open unsupported URL scheme");
        return;
    }
    let target = trimmed.to_owned();
    let _ = std::thread::Builder::new().name("miref-open-url".into()).spawn(move || {
        let status = Command::new("xdg-open")
            .arg(&target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(err) = status {
            eprintln!("miref: xdg-open {target} failed: {err}");
        }
    });
}

#[allow(dead_code)]
pub fn reveal_path(path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    let target = path.to_path_buf();
    let _ = std::thread::Builder::new().name("miref-reveal".into()).spawn(move || {
        let resolved = target.canonicalize().unwrap_or(target);
        let uri = path_to_file_uri(&resolved);
        let dbus_ok = Command::new("dbus-send")
            .args([
                "--session",
                "--print-reply",
                "--dest=org.freedesktop.FileManager1",
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1.ShowItems",
                &format!("array:string:{uri}"),
                "string:",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if dbus_ok {
            return;
        }
        let folder = if resolved.is_dir() {
            resolved.as_path()
        } else {
            resolved.parent().unwrap_or(resolved.as_path())
        };
        if let Err(err) = Command::new("xdg-open")
            .arg(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            eprintln!("miref: could not reveal {}: {err}", resolved.display());
        }
    });
}

pub fn open_file_dialog(
    extensions: &[String],
    multiple: bool,
    start: Option<PathBuf>,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    open_file_dialog_for_window(None, extensions, multiple, start)
}

pub fn save_file_dialog(dir: &Path, suggested_name: &str) -> async_channel::Receiver<Option<PathBuf>> {
    save_file_dialog_for_window(None, dir, suggested_name)
}

pub fn open_folder_dialog() -> async_channel::Receiver<Option<PathBuf>> {
    open_folder_dialog_for_window(None)
}

enum DialogParent {
    X11(libc::c_ulong),
    Wayland(WindowIdentifier),
}

impl DialogParent {
    fn for_window(window: Option<&Window>) -> Result<Option<Self>, ()> {
        let Some(window) = window else { return Ok(None) };
        let failed = || {
            eprintln!("miref: {}", tr("Could not attach the file picker to its MiRef window."));
        };
        let handle = HasWindowHandle::window_handle(window).map_err(|_| failed())?;
        let owner = match handle.as_raw() {
            RawWindowHandle::Wayland(handle) => {
                let display = window.display_handle().map_err(|_| failed())?;
                let RawDisplayHandle::Wayland(display) = display.as_raw() else { return Err(failed()) };
                // SAFETY: export completes while the GPUI Window and display are borrowed.
                // The app's Wayland connection outlives the exported portal identifier.
                unsafe {
                    async_io::block_on(WindowIdentifier::from_wayland_raw(
                        handle.surface.as_ptr(), display.display.as_ptr(),
                    ))
                }.map(Self::Wayland)
            }
            raw => x11_dialog_parent(raw).map(Self::X11),
        };
        owner.map(Some).ok_or_else(failed)
    }

    fn into_identifier(self) -> WindowIdentifier {
        match self {
            Self::X11(id) => WindowIdentifier::from_xid(id),
            Self::Wayland(id) => id,
        }
    }
}

fn x11_dialog_parent(handle: RawWindowHandle) -> Option<libc::c_ulong> {
    match handle {
        RawWindowHandle::Xcb(handle) => Some(handle.window.get().into()),
        RawWindowHandle::Xlib(handle) => Some(handle.window),
        _ => None,
    }
}

fn spawn_dialog<T: Send + 'static>(
    name: &str,
    window: Option<&Window>,
    run: impl FnOnce(Option<DialogParent>) -> Option<T> + Send + 'static,
) -> async_channel::Receiver<Option<T>> {
    let (tx, rx) = async_channel::bounded(1);
    if let Ok(parent) = DialogParent::for_window(window) {
        let _ = std::thread::Builder::new().name(name.into()).spawn(move || {
            let _ = tx.try_send(run(parent));
        });
    }
    rx
}

pub fn open_file_dialog_for_window(
    window: Option<&Window>,
    extensions: &[String],
    multiple: bool,
    start: Option<PathBuf>,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    let extensions: Vec<String> = extensions.iter()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    spawn_dialog("miref-file-open", window, move |parent| {
        run_open_dialog(parent, &extensions, multiple, start.as_deref())
    })
}

pub fn open_folder_dialog_for_window(window: Option<&Window>) -> async_channel::Receiver<Option<PathBuf>> {
    spawn_dialog("miref-folder-open", window, run_folder_dialog)
}

pub fn save_file_dialog_for_window(
    window: Option<&Window>,
    dir: &Path,
    suggested_name: &str,
) -> async_channel::Receiver<Option<PathBuf>> {
    let dir = dir.to_path_buf();
    let suggested_name = suggested_name.to_owned();
    spawn_dialog("miref-file-save", window, move |parent| {
        run_save_dialog(parent, &dir, &suggested_name)
    })
}

fn filter_label(extensions: &[String]) -> &'static str {
    if extensions.iter().all(|e| matches!(e.as_str(), "pur" | "mir")) {
        "MiRef & PureRef boards"
    } else {
        "Supported files"
    }
}

#[derive(Clone, Copy)]
enum DialogFallback {
    Unowned,
    X11(libc::c_ulong),
    Unavailable,
}

impl From<&Option<DialogParent>> for DialogFallback {
    fn from(parent: &Option<DialogParent>) -> Self {
        match parent {
            Some(DialogParent::X11(id)) => Self::X11(*id),
            Some(DialogParent::Wayland(_)) => Self::Unavailable,
            None => Self::Unowned,
        }
    }
}

impl DialogFallback {
    fn command(self, program: &str) -> Option<Command> {
        let mut cmd = Command::new(program);
        match self {
            Self::Unowned => {}
            Self::X11(id) => { cmd.arg("--attach").arg(id.to_string()); }
            Self::Unavailable => return None,
        }
        Some(cmd)
    }
}

fn run_open_dialog(parent: Option<DialogParent>, extensions: &[String], multiple: bool, start: Option<&Path>) -> Option<Vec<PathBuf>> {
    let fallback = DialogFallback::from(&parent);
    let identifier = parent.map(DialogParent::into_identifier);
    let portal = async_io::block_on(async {
        let mk = || {
            SelectedFiles::open_file()
                .title(if multiple { "Open files" } else { "Open file" })
                .modal(true)
                .multiple(multiple)
        };
        let mut req = mk();
        if let Some(dir) = start {
            req = mk().current_folder(dir).unwrap_or_else(|_| mk());
        }
        if !extensions.is_empty() {
            let mut primary = FileFilter::new(filter_label(extensions));
            for ext in extensions {
                primary = primary.glob(&format!("*.{ext}"));
            }
            let all = FileFilter::new("All files").glob("*");
            req = req.filter(primary).filter(all);
        }
        req.identifier(identifier).send().await?.response()
    });
    match portal {
        Ok(selected) => {
            let paths: Vec<PathBuf> = selected
                .uris()
                .iter()
                .filter_map(|u| file_uri_to_path(u.as_str()))
                .collect();
            return (!paths.is_empty()).then_some(paths);
        }
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => return None,
        Err(err) => eprintln!("miref: file chooser portal unavailable ({err}); trying zenity/kdialog"),
    }

    if let Some(paths) = run_zenity_open(fallback, extensions, multiple, start) {
        return paths;
    }
    if let Some(paths) = run_kdialog_open(fallback, extensions, multiple, start) {
        return paths;
    }
    eprintln!("miref: no file dialog available (install xdg-desktop-portal, zenity, or kdialog)");
    None
}

fn run_save_dialog(parent: Option<DialogParent>, dir: &Path, suggested_name: &str) -> Option<PathBuf> {
    let ext = Path::new(suggested_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty());
    let fallback = DialogFallback::from(&parent);
    let identifier = parent.map(DialogParent::into_identifier);
    let portal = async_io::block_on(async {
        let mut req = SelectedFiles::save_file().title("Save file").modal(true);
        if !suggested_name.is_empty() {
            req = req.current_name(suggested_name);
        }
        if let Ok(req_with_dir) = req.current_folder(dir) {
            req = req_with_dir;
        } else {
            req = SelectedFiles::save_file().title("Save file").modal(true);
            if !suggested_name.is_empty() {
                req = req.current_name(suggested_name);
            }
        }
        if let Some(ext) = &ext {
            let primary = FileFilter::new(&format!("{} files", ext.to_ascii_uppercase()))
                .glob(&format!("*.{ext}"));
            let all = FileFilter::new("All files").glob("*");
            req = req.filter(primary).filter(all);
        }
        req.identifier(identifier).send().await?.response()
    });
    match portal {
        Ok(selected) => {
            return selected.uris().first().and_then(|u| file_uri_to_path(u.as_str()));
        }
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => return None,
        Err(err) => eprintln!("miref: save file portal unavailable ({err}); trying zenity/kdialog"),
    }

    let initial = if suggested_name.is_empty() {
        dir.to_path_buf()
    } else {
        dir.join(suggested_name)
    };
    if let Some(path) = run_zenity_save(fallback, &initial, ext.as_deref()) {
        return path;
    }
    if let Some(path) = run_kdialog_save(fallback, &initial, ext.as_deref()) {
        return path;
    }
    eprintln!("miref: no save dialog available (install xdg-desktop-portal, zenity, or kdialog)");
    None
}

fn run_folder_dialog(parent: Option<DialogParent>) -> Option<PathBuf> {
    let fallback = DialogFallback::from(&parent);
    let identifier = parent.map(DialogParent::into_identifier);
    let portal = async_io::block_on(async {
        SelectedFiles::open_file()
            .title("Select folder")
            .modal(true)
            .directory(true)
            .identifier(identifier)
            .send()
            .await?
            .response()
    });
    match portal {
        Ok(selected) => {
            return selected.uris().first().and_then(|u| file_uri_to_path(u.as_str()));
        }
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => return None,
        Err(err) => eprintln!("miref: folder chooser portal unavailable ({err}); trying zenity/kdialog"),
    }

    if let Some(mut cmd) = fallback.command("zenity")
        && let Ok(out) = cmd
        .args(["--file-selection", "--directory", "--title=Select folder"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        return (out.status.success() && !p.is_empty()).then(|| PathBuf::from(p));
    }
    if let Some(mut cmd) = fallback.command("kdialog")
        && let Ok(out) = cmd
        .args(["--getexistingdirectory", "--title", "Select folder"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        return (out.status.success() && !p.is_empty()).then(|| PathBuf::from(p));
    }
    eprintln!("miref: no folder dialog available (install xdg-desktop-portal, zenity, or kdialog)");
    None
}

fn run_zenity_open(fallback: DialogFallback, extensions: &[String], multiple: bool, start: Option<&Path>) -> Option<Option<Vec<PathBuf>>> {
    let mut cmd = fallback.command("zenity")?;
    cmd.arg("--file-selection").arg(if multiple { "--title=Open files" } else { "--title=Open file" });
    if multiple {
        cmd.args(["--multiple", "--separator=\n"]);
    }
    if let Some(dir) = start {
        // A trailing slash makes zenity open the folder instead of selecting it.
        cmd.arg(format!("--filename={}/", dir.display()));
    }
    if !extensions.is_empty() {
        let patterns = extensions.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(" ");
        cmd.arg(format!("--file-filter={} | {patterns}", filter_label(extensions)));
        cmd.arg("--file-filter=All files | *");
    }
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return Some(None);
    }
    let paths: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    Some((!paths.is_empty()).then_some(paths))
}

fn run_kdialog_open(fallback: DialogFallback, extensions: &[String], multiple: bool, start: Option<&Path>) -> Option<Option<Vec<PathBuf>>> {
    let mut cmd = fallback.command("kdialog")?;
    cmd.arg("--getopenfilename");
    if multiple {
        cmd.args(["--multiple", "--separate-output"]);
    }
    cmd.arg(start.unwrap_or(Path::new(".")));
    if !extensions.is_empty() {
        let patterns = extensions.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(" ");
        cmd.arg(format!("{} ({patterns});;All files (*)", filter_label(extensions)));
    }
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return Some(None);
    }
    let paths: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    Some((!paths.is_empty()).then_some(paths))
}

fn run_zenity_save(fallback: DialogFallback, initial: &Path, ext: Option<&str>) -> Option<Option<PathBuf>> {
    let mut cmd = fallback.command("zenity")?;
    cmd.args(["--file-selection", "--save", "--confirm-overwrite", "--title=Save file"]);
    cmd.arg(format!("--filename={}", initial.display()));
    if let Some(ext) = ext {
        cmd.arg(format!("--file-filter={} files | *.{ext}", ext.to_ascii_uppercase()));
        cmd.arg("--file-filter=All files | *");
    }
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return Some(None);
    }
    let p = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Some((!p.is_empty()).then(|| PathBuf::from(p)))
}

fn run_kdialog_save(fallback: DialogFallback, initial: &Path, ext: Option<&str>) -> Option<Option<PathBuf>> {
    let mut cmd = fallback.command("kdialog")?;
    cmd.arg("--getsavefilename").arg(initial);
    if let Some(ext) = ext {
        cmd.arg(format!("{} files (*.{ext});;All files (*)", ext.to_ascii_uppercase()));
    }
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return Some(None);
    }
    let p = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Some((!p.is_empty()).then(|| PathBuf::from(p)))
}

// ---------------------------------------------------------------------------
// File URI helpers (RFC 8089 percent-encoding / decoding)
// ---------------------------------------------------------------------------

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
        format!("/{after_host}")
    } else if rest.starts_with('/') {
        rest.to_owned()
    } else {
        return None;
    };
    let bytes = percent_decode(&path_part);
    use std::os::unix::ffi::OsStringExt as _;
    let os = std::ffi::OsString::from_vec(bytes);
    (!os.is_empty()).then(|| PathBuf::from(os))
}

fn percent_decode(input: &str) -> Vec<u8> {
    let raw = input.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let (Some(hi), Some(lo)) = (hex_val(raw[i + 1]), hex_val(raw[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn path_to_file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Updater host integration (disabled on Linux; manual downloads)
// ---------------------------------------------------------------------------

pub fn report_update_health() {}

#[allow(dead_code)]
pub fn can_install_update_in_place() -> bool {
    false
}

#[allow(dead_code)]
pub fn stage_update(
    _root: &Path,
    _release: &VerifiedRelease,
    _on_progress: impl FnMut(u64, u64),
) -> Result<tempfile::TempDir> {
    bail!("{LINUX_UPDATE_DISABLED_MSG}")
}

pub fn apply_staged_update(_stage: &Path, _release: &VerifiedRelease) -> Result<(std::process::Child, PathBuf)> {
    bail!("{LINUX_UPDATE_DISABLED_MSG}")
}

pub fn cleanup_stale_update_mount(_stage_dir: &Path) -> Result<()> {
    Ok(())
}

// ---------------------------------------------------------------------------
// Device local time offset
// ---------------------------------------------------------------------------

pub fn local_utc_offset_ms(now_secs: i64) -> i64 {
    let t = now_secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` only writes to the `tm` struct we own.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return 0;
    }
    (tm.tm_gmtoff as i64) * 1000
}

#[cfg(test)]
mod dialog_tests {
    use super::*;
    use std::num::NonZeroU32;

    #[test]
    fn x11_pickers_keep_the_owner_for_the_portal_and_command_fallback() {
        let handle = RawWindowHandle::Xcb(raw_window_handle::XcbWindowHandle::new(NonZeroU32::new(42).unwrap()));
        let id = x11_dialog_parent(handle).unwrap();
        let parent = Some(DialogParent::X11(id));
        let fallback = DialogFallback::from(&parent);
        assert_eq!(parent.unwrap().into_identifier().to_string(), "x11:2a");
        for program in ["zenity", "kdialog"] {
            let command = fallback.command(program).unwrap();
            assert_eq!(command.get_args().collect::<Vec<_>>(), ["--attach", "42"]);
        }
        let unowned = DialogFallback::from(&None).command("zenity").unwrap();
        assert_eq!(unowned.get_args().count(), 0);
    }
}
