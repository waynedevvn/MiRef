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
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Once};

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
pub fn render_window_controls(_window: &Window, _hidden: bool) -> Option<gpui_kit::AnyElement> {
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

pub fn set_window_buttons(_window: &Window, _hidden: bool) {}

pub fn window_minimized(_window: &Window) -> bool {
    false
}

pub fn window_is_maximized(window: &Window) -> bool {
    window.is_maximized()
}

pub fn toggle_maximize_window(window: &Window, _cx: &mut gpui_kit::App) {
    if window.is_fullscreen() {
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

pub fn set_window_flags(
    _window: &Window,
    level: ref_core::modes::WindowLevel,
    transparent: bool,
    click_through: bool,
    opacity: f64,
) {
    if level != ref_core::modes::WindowLevel::Normal
        || transparent
        || click_through
        || (opacity - 1.0).abs() > f64::EPSILON
    {
        WARN_FLAGS.call_once(|| {
            eprintln!("miref: window overlay/transparency flags are not yet supported on Linux");
        });
    }
}

pub fn list_app_windows() -> Vec<ref_core::modes::AppWindow> {
    Vec::new()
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

/// Put a PNG image on the system clipboard. GPUI's Linux backend currently writes text only,
/// so we use `wl-copy --type image/png` on Wayland and `xclip -selection clipboard -t image/png` on X11.
/// Linux clipboard tools copy one MIME type at a time: rich copy keeps the text, or the image alone.
pub fn write_clipboard_rich(text: String, png: Option<Vec<u8>>, cx: &mut Context<crate::Studio>) {
    if text.is_empty() {
        if let Some(png) = png {
            write_clipboard_png(png, cx);
        }
    } else {
        write_clipboard_text(text, cx);
    }
}

/// One clipboard owner offers one type here: the payload text for `Cmd/Ctrl+C`, else the PNG (the rendition of
/// a non-PNG original), else the exact bytes under their MIME.
pub fn write_clipboard_image(
    text: String, mime: String, bytes: Vec<u8>, compat: Option<Vec<u8>>, cx: &mut Context<crate::Studio>,
) {
    if !text.is_empty() {
        write_clipboard_text(text, cx);
    } else if mime == "image/png" {
        write_clipboard_png(bytes, cx);
    } else if let Some(png) = compat {
        write_clipboard_png(png, cx);
    } else {
        let wayland = is_wayland_session();
        let _ = std::thread::Builder::new().name("miref-clip-image".into()).spawn(move || {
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

// ---------------------------------------------------------------------------
// Interactive screen region capture (XDG Screenshot portal)
// ---------------------------------------------------------------------------

pub fn hide_for_capture(_window: &Window) -> bool {
    false
}

pub fn restore_after_capture(_window: &Window, _was_hidden: bool) {}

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
