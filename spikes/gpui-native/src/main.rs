//! Native GPUI shell for MiRef over the Metal canvas.
// Release builds on Windows are a GUI app: no console window next to MiRef.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod access_alerts;
mod board;
mod cli_batch;
mod device;
mod drop_order;
mod frame;
mod item_drag;
#[cfg(target_os = "macos")]
mod native_menu;
mod global_hotkeys;
mod log_sink;
mod media_prep;
mod open_routing;
mod overlay_windows;
mod pen_touch;
mod portable_ini;
mod spacemouse;
mod os_notify;
mod platform;
mod selection_bar;
mod services;
mod session;
mod shell;
mod store;
mod ui_custom;
mod ui_view;
mod updater;
mod notices;
mod screens;
mod window_host;
mod workspace;

mod icons {
    include!(concat!(env!("OUT_DIR"), "/icons.rs"));
}

use frame::Frame;
use session::{BoardSession, OrderedDrop};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ref_canvas::{Bounds as CanvasBounds, Renderer, Stats, TextMode};
use ref_core::action::{self, Action};
use ref_core::camera::Camera;
use ref_core::gesture::{Button, Pointer, Wheel};
use ref_core::{Effect, Event, theme};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use window_host::DesktopWorkspace;
use workspace::{BoardKey, SessionId, TabId};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;
unsafe extern "C" {
    fn mi_collect(force: bool);
    #[cfg(target_os = "macos")]
    fn mi_option_set(option: i32, value: std::ffi::c_long);
}

// Same allocator settings as the Studio app, set before its first allocation, so memory numbers compare fairly.
#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static TUNE_ALLOCATOR: extern "C" fn() = {
    extern "C" fn tune() { for (option, value) in [(3, 0), (4, 0), (5, 1), (12, 1), (15, 0)] { unsafe { mi_option_set(option, value) }; } }
    tune
};

#[cfg(not(target_os = "macos"))]
actions!(miref_gpui, [Quit]);
#[cfg(target_os = "macos")]
use native_menu::{MenuCommand, Quit};

static LIGHT_THEME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static GLASS_PRESET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ACTIVE_ACCENT_RGB: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(theme::ACCENT);
static ACTIVE_ACCENT: std::sync::RwLock<theme::AccentPalette> =
    std::sync::RwLock::new(theme::AccentPalette::DEFAULT);

/// Whether the Light Studio UI appearance is currently active.
pub(crate) fn is_light_theme() -> bool {
    LIGHT_THEME.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the Glass appearance preset (`themePreset == "glass"`, `#121`) is currently active.
pub(crate) fn is_glass_preset() -> bool {
    GLASS_PRESET.load(std::sync::atomic::Ordering::Relaxed)
}

/// Active runtime dark+light accent palette.
pub(crate) fn active_accent() -> theme::AccentPalette {
    *ACTIVE_ACCENT.read().unwrap()
}

/// Resolve a dark Studio `0xRRGGBBAA` UI chrome token into its active theme + accent `0xRRGGBBAA`.
pub(crate) fn resolve_u32(hex: u32) -> u32 {
    theme::resolve_color_with(hex, is_light_theme(), &active_accent())
}

/// Convert a dark Studio `0xRRGGBBAA` UI chrome token into a GPUI [`Rgba`] colour for the active theme.
/// Show a local board's folder (`<library>/boards/<id>`) in Finder / Explorer.
pub(crate) fn reveal_board(id: &str, cx: &App) {
    if id.is_empty() || id.contains(['/', '\\']) || id.contains("..") {
        return;
    }
    let library = window_host::DesktopWorkspace::roots(cx).1;
    let dir = library.read().map(|root| root.join("boards").join(id));
    if let Ok(dir) = dir
        && dir.exists()
    {
        platform::reveal_path(&dir);
    }
}

/// How long a hidden window keeps its board's GPU textures before releasing them.
const HIDDEN_CANVAS_SUSPEND_AFTER: Duration = Duration::from_secs(120);

/// Whether a minimized window keeps its textures instead of releasing them after the hidden delay.
///
/// Windows reports a minimized window as hidden (`IsWindowVisible && !IsIconic` in GPUI), so the
/// hidden path would release the board's textures 120 s into a minimize and the restore then
/// reloads every image (~8 s of placeholders on the QA VM, win-report W6). macOS keeps the existing
/// 120 s hidden-window policy.
const KEEP_TEXTURES_WHILE_MINIMIZED: bool = cfg!(target_os = "windows");

/// Delay before a hidden window drops its GPU canvas textures, or `None` to keep them.
fn hidden_suspend_after(minimized: bool, keep_while_minimized: bool) -> Option<Duration> {
    if minimized && keep_while_minimized { None } else { Some(HIDDEN_CANVAS_SUSPEND_AFTER) }
}

pub(crate) fn col(hex: u32) -> Rgba {
    rgba(resolve_u32(hex))
}

/// Convert a literal data colour (`0xRRGGBBAA`, e.g. user swatch or peer colour) into a GPUI [`Rgba`] without theme remapping.
pub(crate) fn raw_col(hex: u32) -> Rgba {
    rgba(hex)
}

/// Embedded SVG icon assets extracted verbatim from `docs/design/final/*.html`.
struct Assets;
impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            "miref-mark.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/miref-mark.svg")))),
            "miref-wordmark.svg" => return Ok(Some(Cow::Borrowed(include_bytes!("../assets/miref-wordmark.svg")))),
            "miref-wordmark-light.svg" => {
                return Ok(Some(Cow::Borrowed(include_bytes!("../assets/miref-wordmark-light.svg"))));
            }
            _ => {}
        }
        if let Some(bytes) = icons::get(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out = gpui_kit::assets::Assets.list(path)?;
        if path.is_empty() || path == "icons" {
            out.extend(icons::ALL.iter().map(|&name| SharedString::from(name)));
        }
        Ok(out)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Source {
    Library,
    BoardId(String),
    Link(String),
    CheckBoard(Option<String>),
    File(std::path::PathBuf),
}
/// Settings for comparing renders: no interface over the canvas, a set window size, and a camera read from a file.
struct Check { size: [f32; 2], camera: Option<std::path::PathBuf>, dump: Option<std::path::PathBuf> }

struct Editing {
    id: String,
    state: Entity<TextareaState>,
    last_activity: Instant,
    started: Instant,
    opened_on_release: bool,
    _events: Subscription,
    _selection: Subscription,
}

/// Shortest gap between two sends of local edits.
const SEND_GAP: Duration = Duration::from_millis(50);

struct CanvasHost<R = Renderer, S = platform::WindowSurfaceGuard> {
    // Rust drops fields in order. The render thread must stop before its native surface is destroyed.
    renderer: R,
    _surface: S,
    stats: Arc<Mutex<Stats>>,
}

enum CanvasDetach {
    Park,
    Release,
}

impl CanvasDetach {
    fn for_tab_change(canvas_visible: bool) -> Self {
        if canvas_visible { Self::Park } else { Self::Release }
    }
}

struct Studio {
    /// Durable board state: the core, frame builder, ordered drops and send throttle. It survives
    /// moving the board to another window; only `mount`/`unmount` change around it.
    session: BoardSession,
    /// Last pen end seen (tip or eraser) so the draw mode follows it.
    pen: pen_touch::PenState,
    tab: TabId,
    session_id: SessionId,
    mounted: Option<AnyWindowHandle>,
    stage_claim: Option<Rc<Cell<bool>>>,
    board_identity: Option<String>,
    /// Board ID being imported asynchronously (`Effect::RunBoardImport`), until it finishes or cancels.
    importing_board: Option<String>,
    /// Last `Effect::Error` text produced by `dispatch_event` (used by `open_routing`).
    last_dispatch_error: Option<String>,
    /// Whether the last `dispatch_event` requested a sign-in or identity token (`require_token`).
    last_dispatch_auth_requested: bool,
    canvas: Option<Rc<CanvasHost>>,
    canvas_visible: bool,
    /// The renderer dropped this board's GPU textures (hidden long enough, or unmounted).
    canvas_suspended: bool,
    /// Bumped on every visibility change so a delayed suspend can tell it is stale.
    hide_token: u64,
    media_nodes: HashMap<String, String>,
    media_intent: HashMap<String, ref_canvas::Media>,
    drop_enabled: Option<Arc<AtomicBool>>,
    config_root: std::path::PathBuf,
    library_root: Arc<std::sync::RwLock<std::path::PathBuf>>,
    size: [f32; 2],
    dpr: f32,
    /// The macOS window buttons are hidden (overlay, focus and slideshow show none).
    buttons_hidden: bool,
    /// Last tab-strip visibility applied to `BoardSession::viewport_area`.
    strip_viewport_active: bool,
    /// Last `window.is_fullscreen()` observed, so exiting fullscreen always syncs chrome styles.
    fullscreen: bool,
    /// Pointer is at (or held inside) the top / bottom / left / right window edge: reveals that edge's chrome.
    edge_top: bool,
    edge_bottom: bool,
    edge_left: bool,
    edge_right: bool,
    /// Temporary hold keeping an edge side panel revealed when opened or focused while UI is unpinned.
    left_panel_hold: bool,
    right_panel_hold: bool,
    /// Last hovered-edge flags `[top, bottom, left, right]` evaluated by `track_edges`.
    edge_want: [bool; 4],
    /// Opacity of the edge chrome (150 ms fade; unmounted when fully hidden).
    fade_top: Cell<EdgeFade>,
    fade_bottom: Cell<EdgeFade>,
    fade_left: Cell<EdgeFade>,
    fade_right: Cell<EdgeFade>,
    /// Pending hide of an edge after the pointer left it (~180 ms), by generation.
    edge_hide_gen: u64,
    /// Cursor moved recently inside the window (`titleBarVisibility = "cursorMove"`, `#117`).
    cursor_moved_reveal: bool,
    /// Pending hide generation for `cursorMove` idle timeout.
    cursor_hide_gen: u64,
    space: bool,
    /// Letter held for PureRef "Left MB + key" controls (V/Z/S/C/D), copied into `Pointer::held`.
    held_keys: ref_core::gesture::HeldKeys,
    canvas_hovered: bool,
    pointer_at: Option<[f64; 2]>,
    canvas_cursor: ref_core::select::CanvasCursor,
    editing: Option<Editing>,
    stats: Arc<Mutex<Stats>>,
    shown: Stats,
    focus: FocusHandle,
    player_focus: FocusHandle,
    bare: bool,
    dump: Option<std::path::PathBuf>,
    gallery: bool,
    shell_ui: shell::ShellUi,
    selection_ui: selection_bar::SelectionUi,
    ui_inputs: HashMap<String, Entity<InputState>>,
    /// Unsaved board title retained when a library rename fails (e.g. disconnected drive) so
    /// switching tabs or blurring never discards the typed title. Keyed by board id.
    pending_title: Option<(String, String)>,
    /// The desktop tab strip shows the inline board-title editor for this tab.
    title_rename: bool,
    /// Focus handles for the Adjust Color histogram level handles, keyed by handle node id.
    histogram_focus: HashMap<String, FocusHandle>,
    /// The screen harness holds a file drag that no OS drag backs (26-empty-board).
    held_file_drag: bool,
    /// Active native macOS external drag (browser or Finder) over this window.
    native_drag_active: bool,
    ui_input_meta: HashMap<String, ui_view::InputMeta>,
    ui_sliders: HashMap<String, std::rc::Rc<Cell<Option<Bounds<Pixels>>>>>,
    thumb_cache: HashMap<(String, String), Option<Arc<gpui_kit::Image>>>,
    /// Tab-strip favicon of the open board, read by the window host.
    pub(crate) favicon: shell::favicon::FaviconState,
    /// The window whose GPU atlas still holds `thumb_cache` after a visible tab switch; a later
    /// mount in another window drops them there.
    thumb_window: Option<AnyWindowHandle>,
    avatar_cache: HashMap<String, Option<Arc<gpui_kit::Image>>>,
    /// The parent window was hidden while per-image overlay child windows are active (`#101`).
    overlay_parent_hidden: bool,
    /// Outside-window screen-pixel permission/unavailable notice already shown this session (`#43`).
    screen_pixel_notice_shown: bool,
    services: services::Services,
    #[cfg(target_os = "macos")]
    last_native_menu: Option<native_menu::MenuSnapshot>,
    #[cfg(target_os = "macos")]
    /// Core state the native menu reads may have changed since the last rebuild.
    menu_dirty: bool,
}

// The durable half of `Studio` is the board session. Deref keeps every existing board-facing call
// site (`self.core`, `studio.scene`, `self.drops`, ...) reading the session's state, while the
// window-bound presentation stays on `Studio` itself.
impl std::ops::Deref for Studio {
    type Target = BoardSession;
    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

impl std::ops::DerefMut for Studio {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

fn is_link(arg: &str) -> bool {
    arg.starts_with("miref://") || arg.starts_with("https://") || arg.starts_with("http://")
}

fn is_board_file_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "mir" | "pur"))
}

fn classify_source(first: Option<&str>, second: Option<&str>, has_check: bool) -> Source {
    match first {
        Some("--pur") => Source::File(second.unwrap_or_default().into()),
        Some(arg) if has_check => Source::CheckBoard(Some(arg.to_owned())),
        None if has_check => Source::CheckBoard(None),
        Some(arg) if is_link(arg) => Source::Link(arg.to_owned()),
        Some(arg) if is_board_file_path(std::path::Path::new(arg)) && std::path::Path::new(arg).is_file() => {
            Source::File(arg.into())
        }
        Some(arg) => Source::BoardId(arg.to_owned()),
        None => Source::Library,
    }
}

/// Free an image's decoded texture in `window` and its cached asset.
pub(crate) fn drop_gpu_image(image: &Arc<gpui_kit::Image>, window: &mut Window, cx: &mut App) {
    if let Some(rendered) = image.clone().get_render_image(window, cx) {
        let _ = window.drop_image(rendered);
    }
    image.clone().remove_asset(cx);
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn file_url_to_path(url: &str) -> Option<std::path::PathBuf> {
    let rest = url
        .strip_prefix("file://localhost")
        .or_else(|| url.strip_prefix("file://"))?;
    let decoded = percent_decode_utf8(rest)?;
    #[cfg(windows)]
    let decoded = {
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            decoded[1..].to_owned()
        } else {
            decoded
        }
    };
    Some(std::path::PathBuf::from(decoded))
}

/// Translate a GPUI keystroke into the core's normalized shortcut representation.
fn chord(key: &gpui_kit::Keystroke) -> ref_core::keys::Chord {
    // GPUI folds Shift into printable punctuation on macOS.
    let (name, shift) = match key.key.as_str() {
        "{" => ("[".into(), true),
        "}" => ("]".into(), true),
        // Shift+= arrives as "+" with Shift held: keep Shift when a primary/alt modifier is also held (`⇧⌘+`).
        "+" if !(key.modifiers.platform || key.modifiers.control || key.modifiers.alt) => ("+".into(), false),
        name => (name.to_ascii_lowercase(), key.modifiers.shift),
    };
    ref_core::keys::Chord {
        key: name,
        cmd: key.modifiers.platform,
        ctrl: key.modifiers.control,
        alt: key.modifiers.alt,
        shift,
    }
}

fn pointer_button(button: MouseButton) -> Button {
    match button {
        MouseButton::Middle => Button::Middle,
        MouseButton::Right => Button::Right,
        MouseButton::Navigate(NavigationDirection::Forward) => Button::Aux2,
        MouseButton::Navigate(_) => Button::Aux,
        _ => Button::Left,
    }
}

/// Resolve a callback's original session through the tab's current registry location.
fn current_session_location<H: PartialEq>(
    tabs: &workspace::Workspace<H>,
    tab: TabId,
    session: &H,
    home_view: impl FnOnce() -> Option<H>,
) -> Option<workspace::TabLocation> {
    let is_current = match tabs.tab(tab)?.slot().handle() {
        Some(handle) => handle == session,
        // Home can have a Studio before the tab has a live board slot.
        None => home_view().as_ref() == Some(session),
    };
    if !is_current {
        return None;
    }
    tabs.locate(tab)
}

enum OwnerUpdate {
    Delivered,
    Retry,
    Closed,
}

fn finish_send_timer(session: &mut BoardSession, is_current: impl FnOnce() -> bool) -> bool {
    session.clear_send_timer();
    !session.is_closed() && is_current()
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn screen_color_event(request: u32, result: Option<Option<[u8; 4]>>) -> Event {
    match result {
        Some(rgba) => Event::ScreenColor { request, rgba },
        None => Event::ScreenColorUnavailable { request },
    }
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn finish_screen_color_without_window(
    session: &mut BoardSession,
    stamp: services::delivery::SessionStamp,
    request: u32,
    result: Option<Option<[u8; 4]>>,
) -> Vec<Effect> {
    if !session.matches_stamp(stamp) {
        return Vec::new();
    }
    let state = session.core.ui_state(false, false);
    session.core.dispatch(screen_color_event(request, result), &state)
}

impl Studio {
    fn update_at_owner(
        tab: TabId,
        this: &WeakEntity<Self>,
        cx: &mut App,
        update: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) -> OwnerUpdate {
        let Some(view) = this.upgrade() else { return OwnerUpdate::Closed };
        if view.read(cx).session.is_closed() {
            return OwnerUpdate::Closed;
        }
        let Some(ws) = cx.try_global::<DesktopWorkspace>() else { return OwnerUpdate::Retry };
        if current_session_location(&ws.tabs, tab, &view, || ws.view(tab)).is_none() {
            return OwnerUpdate::Retry;
        }
        let Some(owner) = DesktopWorkspace::owner(tab, cx) else { return OwnerUpdate::Retry };
        match owner.update(cx, |_, window, cx| {
            view.update(cx, |studio, cx| update(studio, window, cx));
        }) {
            Ok(()) => OwnerUpdate::Delivered,
            Err(_) => OwnerUpdate::Retry,
        }
    }

    fn new(
        tab: TabId,
        session_id: SessionId,
        check: Option<&Check>,
        gallery: bool,
        live_stats: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_screen = std::env::var_os("MIREF_SCREEN").is_some();
        let (config_root, library_root, broker, custom_folder) = DesktopWorkspace::roots(cx);
        let initial_lib = library_root.read().unwrap().clone();
        let store = store::FileStore::with_roots(config_root.clone(), library_root.clone());
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        let mut core = ref_core::Core::new(Box::new(store), seed);
        // Drop-in `lang/*.json` packs; bad files become one notice, never a crash.
        static LANG_PACKS: std::sync::Once = std::sync::Once::new();
        LANG_PACKS.call_once(|| {
            if let Some(message) = portable_ini::register_lang_packs(&portable_ini::lang_dirs(&config_root)) {
                log_sink::write(&format!("warn: {message}"));
                core.push_notice(message, "");
            }
        });
        ref_core::library::set_session_id(&mut core, session_id.get());
        core.set_platform(ref_core::Platform::current());
        #[cfg(target_os = "macos")]
        core.set_capabilities(ref_core::Capabilities::macos().with_canvas_first());
        #[cfg(not(target_os = "macos"))]
        core.set_capabilities(ref_core::Capabilities::all().with_canvas_first());
        // Canvas-first window (PureRef style): chrome hidden until hovered or pinned. The gallery and
        // screenshot harnesses keep the full chrome.
        if !gallery && !is_screen {
            core.set_capabilities(core.capabilities().with_canvas_first());
        }
        // Saved Global shortcuts are registered at start-up, not only when toggled in the panel.
        for effect in core.startup_global_hotkeys() {
            if let Effect::SyncGlobalHotkeys(bindings) = effect {
                global_hotkeys::sync(bindings);
            }
        }
        core.set_system_locales(platform::system_locales());
        core.set_async_import(true);
        core.set_async_color_sort(true);
        let mut desktop = device::DesktopDevice::new(&config_root);
        if is_screen { desktop = desktop.frozen_at(screens::SCREEN_NOW_MS); }
        core.set_device(Box::new(desktop));
        let (library_coord, transfers, import_cancels) = DesktopWorkspace::coordinators(cx);
        let services = services::Services::new_with_shared(
            &config_root,
            library_root.clone(),
            library_coord,
            transfers,
            import_cancels,
            broker,
            tab,
            window,
            cx,
        );
        // `WindowHost` owns external OS drops per window; keep `Services`' legacy hook disabled so
        // background/staged `Studio` instances never intercept drops meant for the active tab.
        services.set_drop_enabled(false);
        // The screen harness sets the signed-in user itself; a real status reply would replace it.
        if !is_screen {
            services.run_auth(ref_core::auth::Out::Status);
            let create_root = !custom_folder;
            if let Err(err) = store::FileStore::probe_library_root(&initial_lib, create_root) {
                let title = if custom_folder {
                    ref_core::i18n::tr("Could not open library folder")
                } else {
                    ref_core::i18n::tr("Could not open local workspace storage")
                };
                let _ = core.set_startup_error(Some((title.into(), err.to_string())));
            }
        }

        let stats = Arc::new(Mutex::new(Stats::default()));
        let bare = check.is_some();
        let mut session = BoardSession::init(core, session_id.get());
        session.tabs_chrome_enabled =
            session.core.capabilities().tabs && !bare && !gallery && !is_screen;
        let strip_viewport_active = session.strip_visible();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let alive = cx.update(|cx| {
                let Some(owner) = DesktopWorkspace::owner(tab, cx) else { return false };
                owner.update(cx, |_, window, cx| {
                    this.update(cx, |studio, cx| {
                        if studio.mounted == Some(window.window_handle()) {
                            if !studio.core.modes().overlay {
                                platform::keep_window_reachable(window, cx);
                            }
                            open_routing::note_window_bounds(
                                studio.tab,
                                window,
                                studio.core.modes().overlay,
                                cx,
                            );
                        }
                        if studio.canvas_visible
                            && !studio.core.modes().overlay
                            && DesktopWorkspace::can_save_window_bounds(window.window_handle(), cx)
                        {
                            platform::save_window_bounds(&studio.config_root, window);
                        }
                        studio.dispatch_event(Event::Tick, window, cx);
                        studio.periodic_save(window, cx);
                    }).is_ok()
                }).unwrap_or(false)
            });
            if !alive { break; }
        }).detach();
        if live_stats {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    let now = *this.stats.lock().unwrap();
                    if now.gpu_bytes != this.shown.gpu_bytes || now.textures != this.shown.textures { this.shown = now; cx.notify(); }
                });
                if alive.is_err() { break; }
            }).detach();
        }
        // Debug driver for frame timing: `MIREF_AUTO_NAV=1` replays pinch zoom and trackpad pan at 120 Hz
        // through the normal dispatch path; `MIREF_AUTO_NAV_SECS=n` quits after n seconds.
        if std::env::var_os("MIREF_AUTO_NAV").is_some_and(|v| v == "1") {
            let secs: f64 = std::env::var("MIREF_AUTO_NAV_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(f64::INFINITY);
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                let start = Instant::now();
                loop {
                    cx.background_executor().timer(Duration::from_millis(8)).await;
                    let t = start.elapsed().as_secs_f64();
                    let alive = this.update_in(cx, |studio, window, cx| {
                        if t > secs { cx.defer(window_host::request_quit); return; }
                        let area = studio.viewport_area();
                        let at = [area[0] + area[2] * 0.5, area[1] + area[3] * 0.5];
                        // 3 s pinch, 1 s still, 3 s two-finger pan, 1 s still.
                        let phase = t % 8.;
                        if (3. ..4.).contains(&phase) || phase >= 7. { return; }
                        let event = if phase < 3. {
                            Event::Pinch { at, delta: 0.03 * (phase * std::f64::consts::TAU / 1.5).cos(), alt: false }
                        } else {
                            let a = phase * std::f64::consts::TAU;
                            Event::Wheel(Wheel { at, dx: 14. * a.cos(), dy: 14. * a.sin(), ctrl: false, shift: false, alt: false, lines: false, precise: true })
                        };
                        studio.dispatch_event(event, window, cx);
                    });
                    if alive.is_err() { break; }
                }
            })
            .detach();
        }
        // Comparison runs: the camera follows a small text file, "x y zoom".
        if let Some(path) = check.and_then(|c| c.camera.clone()) {
            cx.spawn(async move |this, cx| {
                let mut last = String::new();
                loop {
                    cx.background_executor().timer(Duration::from_millis(150)).await;
                    let now = std::fs::read_to_string(&path).unwrap_or_default();
                    if now == last { continue; }
                    let v: Vec<f64> = now.split_whitespace().filter_map(|n| n.parse().ok()).collect();
                    last = now;
                    if v.len() != 3 { continue; }
                    let alive = this.update(cx, |this, cx| {
                        let flip_x = this.core.view_flipped();
                        this.core.set_camera(Camera { x: v[0], y: v[1], zoom: v[2], flip_x });
                        this.fitted = true;
                        this.send_view();
                        cx.notify();
                    });
                    if alive.is_err() { break; }
                }
            }).detach();
        }
        let dump = check.and_then(|check| check.dump.clone());
        let focus = cx.focus_handle();
        Self {
            session,
            tab,
            session_id,
            mounted: None,
            stage_claim: None,
            board_identity: None,
            importing_board: None,
            pen: pen_touch::PenState::default(),
            last_dispatch_error: None,
            last_dispatch_auth_requested: false,
            canvas: None,
            canvas_visible: false,
            canvas_suspended: true,
            hide_token: 0,
            media_nodes: HashMap::new(),
            media_intent: HashMap::new(),
            drop_enabled: None,
            config_root,
            library_root,
            size: [0., 0.],
            dpr: 2.,
            buttons_hidden: false,
            strip_viewport_active,
            fullscreen: false,
            edge_top: false,
            edge_bottom: false,
            edge_left: false,
            edge_right: false,
            left_panel_hold: false,
            right_panel_hold: false,
            edge_want: [false; 4],
            fade_top: Cell::new(EdgeFade::new()),
            fade_bottom: Cell::new(EdgeFade::new()),
            fade_left: Cell::new(EdgeFade::new()),
            fade_right: Cell::new(EdgeFade::new()),
            edge_hide_gen: 0,
            cursor_moved_reveal: false,
            cursor_hide_gen: 0,
            space: false,
            held_keys: Default::default(),
            canvas_hovered: false,
            pointer_at: None,
            canvas_cursor: ref_core::select::CanvasCursor::Default,
            editing: None,
            stats,
            shown: Stats::default(),
            focus,
            player_focus: cx.focus_handle(),
            bare,
            dump,
            gallery,
            shell_ui: Default::default(),
            selection_ui: Default::default(),
            ui_inputs: HashMap::new(),
            pending_title: None,
            title_rename: false,
            histogram_focus: HashMap::new(),
            held_file_drag: false,
            native_drag_active: false,
            ui_input_meta: HashMap::new(),
            ui_sliders: HashMap::new(),
            thumb_cache: HashMap::new(),
            favicon: Default::default(),
            thumb_window: None,
            avatar_cache: HashMap::new(),
            overlay_parent_hidden: false,
            screen_pixel_notice_shown: false,
            services,
            #[cfg(target_os = "macos")]
            last_native_menu: None,
            #[cfg(target_os = "macos")]
            menu_dirty: true,
        }
    }

    fn start(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        let screen = std::env::var_os("MIREF_SCREEN");
        self.sync_theme(cx);
        window_host::texture_budget_changed(self.core.texture_budget_bytes(), cx);
        if let Some(screen) = screen.and_then(|v| v.into_string().ok()) {
            screens::apply(self, &screen, window, cx);
            self.sync_theme(cx);
            self.sync_renderer_settings(cx);
            self.sync_native_menus(window, cx);
        }
        if self.gallery {
            window.set_window_title(&ref_core::i18n::tr("MiRef — Widget Gallery"));
            return;
        }
        if self.bare {
            // `--bare` windows never `mount` through a window host; apply the saved app opacity here.
            self.apply_window_policy(window);
        }
        let event = match source {
            Source::CheckBoard(id) => id
                .or_else(|| ref_core::library::list(&self.core).first().map(|b| b.id.clone()))
                .map(Event::OpenBoard),
            Source::File(path) => {
                self.begin_external_pur_open(Some(path.clone()));
                self.services.import_paths("import".into(), vec![path], vec![], window, cx);
                None
            }
            Source::BoardId(id) => Some(Event::OpenBoard(id)),
            Source::Link(link) => Some(Event::OpenLink(link)),
            Source::Library => None,
        };
        if let Some(event) = event {
            self.dispatch_event(event, window, cx);
        }
    }

    /// Mount the retained session on the owner's canvas with fresh window UI.
    fn mount(
        &mut self,
        canvas: Option<Rc<CanvasHost>>,
        drop_enabled: Arc<AtomicBool>,
        stage_claim: Rc<Cell<bool>>,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(canvas) = &canvas {
            self.stats = canvas.stats.clone();
        }
        self.canvas = canvas;
        if let Some(old) = self.thumb_window.take()
            && old != window.window_handle()
        {
            let images: Vec<_> = self.thumb_cache.drain().filter_map(|(_, image)| image).collect();
            let _ = cx.update_window(old, |_, old_window, cx| {
                for image in images {
                    if let Some(rendered) = image.clone().get_render_image(old_window, cx) {
                        let _ = old_window.drop_image(rendered);
                    }
                    image.remove_asset(cx);
                }
            });
        }
        self.mounted = Some(window.window_handle());
        open_routing::note_window_drop_enabled(self.tab, drop_enabled.clone(), window, cx);
        self.drop_enabled = Some(drop_enabled);
        self.stage_claim = Some(stage_claim);
        self.canvas_visible = visible;
        self.fullscreen = window.is_fullscreen();
        // Another tab may have changed window-wide chrome settings (`appOpacity`, `uiPinned`, `titleBarVisibility`).
        self.core.reload_app_opacity();
        self.core.reload_chrome_settings();
        self.focus = cx.focus_handle();
        let hide_buttons = self.hides_window_buttons();
        self.buttons_hidden = hide_buttons;
        platform::set_window_buttons(window, hide_buttons);
        // Each tab keeps its own in-memory settings: take the window-wide platform settings
        // (`windowStyle`, ...) from the shared file so a stale tab cannot flip the OS window back.
        self.core.reload_platform_window_settings();
        self.apply_platform_window_settings(window);
        self.show_platform_notice();
        self.apply_window_policy(window);
        self.sync_stage(self.core.modes().slideshow.is_some(), window);
        platform::sync_canvas_bounds(window);
        platform::log_window_dpi(window, "viewport");
        self.rebind_canvas(window);
        self.sync_window_title(window);
        self.sync_renderer_settings(cx);
        self.focus.focus(window, cx);
        self.refresh_native_menus(window, cx);
        cx.notify();
    }

    fn hides_window_buttons(&self) -> bool {
        let m = self.core.modes();
        m.overlay || m.focus || m.slideshow.is_some() || !self.titlebar_revealed()
    }

    /// Whether the Windows caption controls (minimise / maximise / close) must be hidden.
    ///
    /// They follow only the chrome-hiding modes, **not** the hover reveal. A borderless window has no
    /// OS caption, so these app-drawn buttons are the only mouse way to minimise, restore or close
    /// it; tying them to `titleBarVisibility = "hover"` (the default since Beta 36) left the window
    /// with no visible minimise button whenever the title bar was hidden. The top-right island
    /// already reserves `win_caption_clear_w()` for them.
    pub(crate) fn hides_caption_controls(&self, window: &Window) -> bool {
        let m = self.core.modes();
        hide_caption_controls(
            m.overlay,
            m.focus,
            m.slideshow.is_some(),
            window.is_fullscreen(),
            m.effective_click_through(),
        )
    }

    pub(crate) fn titlebar_visibility(&self) -> shell::tab_strip::TitleBarVisibility {
        let raw = self.core.settings().get("titleBarVisibility").and_then(|v| match v {
            ref_core::settings::Value::Text(s) => Some(s.as_str()),
            _ => None,
        });
        shell::tab_strip::TitleBarVisibility::from_setting(raw)
    }

    pub(crate) fn move_window_threshold(&self) -> f32 {
        match self.core.settings().get("moveWindowThreshold") {
            Some(ref_core::settings::Value::Int(px)) => (*px).clamp(0, 32) as f32,
            _ => 5.0,
        }
    }

    pub(crate) fn double_click_title_maximize(&self) -> bool {
        self.core.settings().get("doubleClickTitleMaximize")
            != Some(&ref_core::settings::Value::Bool(false))
    }

    pub(crate) fn lock_window_maximized(&self) -> bool {
        self.core.settings().get("lockWindowMaximized")
            != Some(&ref_core::settings::Value::Bool(false))
    }

    pub(crate) fn window_border_enabled(&self) -> bool {
        !ref_core::settings::WindowStyle::from_lookup(|key| self.core.settings().get(key)).is_square()
    }

    pub(crate) fn overlay_per_image_enabled(&self) -> bool {
        self.core.settings().get("overlayPerImageWindow")
            != Some(&ref_core::settings::Value::Bool(false))
    }

    /// Reconcile native window lock with manual `LockWindow` and `lockWindowMaximized` (`#129`).
    pub(crate) fn sync_window_lock(&self, window: &Window) {
        let explicit_locked = self.core.modes().window_locked;
        let move_locked = window_host::effective_window_locked(
            explicit_locked,
            platform::window_is_maximized(window),
            self.lock_window_maximized(),
        );
        platform::set_window_lock(window, platform::WindowLock { move_locked, explicit_locked });
    }

    fn top_held(&self) -> bool {
        self.native_drag_active
            || self.title_rename
            || self.core.menu_open()
            || self.core.context_menu_open()
            || self.core.popover_id().is_some_and(|p| p.starts_with("topbar:"))
            || self.shell_ui.open_local_popovers.values().any(|p| *p == ref_core::ui::Panel::TopBar)
            || self.shell_ui.pending_focus.as_deref().is_some_and(|id| id.starts_with("topbar:"))
    }

    /// Whether the titlebar/tab strip/window buttons should be revealed. Single place for the rule so
    /// `titleBarVisibility` (`#117`) and hidden-chrome stay unified.
    pub(crate) fn titlebar_revealed(&self) -> bool {
        let mode = self.titlebar_visibility();
        if mode == shell::tab_strip::TitleBarVisibility::Never {
            return false;
        }
        let shown = shell::tab_strip::titlebar_shown(
            mode,
            shell::tab_strip::TitleBarInputs {
                hides_chrome: self.core.modes().hides_chrome(),
                canvas_first: self.core.capabilities().canvas_first,
                pinned: self.core.chrome_pinned(),
                edge_hovered: self.edge_top,
                cursor_active: self.cursor_moved_reveal,
                held: self.top_held(),
            },
        );
        EdgeFade::step(&self.fade_top, shown)
    }

    /// Whether `Panel::TopBar` islands are shown: tracks the titlebar when present, and falls back to
    /// `uiPinned`/hover reveal under `TitleBarVisibility::Never` so `topbar:pin`, Share and Comments stay reachable.
    pub(crate) fn topbar_revealed(&self, window: &Window, cx: &App) -> bool {
        let mode = self.titlebar_visibility();
        if mode != shell::tab_strip::TitleBarVisibility::Never {
            return self.titlebar_revealed();
        }
        let held = self.top_held() || self.panel_input_focused(ref_core::ui::Panel::TopBar, window, cx);
        let shown = edge_chrome_shown(
            &EdgeChrome {
                hides_chrome: self.core.modes().hides_chrome(),
                canvas_first: self.core.capabilities().canvas_first,
                pinned: self.core.chrome_pinned(),
                edge: self.edge_top,
            },
            held,
        );
        EdgeFade::step(&self.fade_top, shown)
    }

    /// Whether the bottom chrome (dock, pages, camera, minimap, player) is shown.
    pub(crate) fn bottom_revealed(&self) -> bool {
        let is_bottom_panel = |p: ref_core::ui::Panel| {
            matches!(
                p,
                ref_core::ui::Panel::Dock
                    | ref_core::ui::Panel::Pages
                    | ref_core::ui::Panel::Camera
                    | ref_core::ui::Panel::Player
            )
        };
        let held = self.core.menu_open()
            || self.core.context_menu_open()
            || self.core.popover_id().is_some_and(|p| {
                p.starts_with("dock:") || p.starts_with("pages:") || p.starts_with("camera:") || p.starts_with("player:")
            })
            || self.shell_ui.open_local_popovers.values().any(|p| is_bottom_panel(*p))
            || self.shell_ui.dragging_minimap.is_some()
            || self.shell_ui.dragging_slider.as_ref().is_some_and(|d| is_bottom_panel(d.panel));
        let shown = edge_chrome_shown(
            &EdgeChrome {
                hides_chrome: self.core.modes().hides_chrome(),
                canvas_first: self.core.capabilities().canvas_first,
                pinned: self.core.chrome_pinned(),
                edge: self.edge_bottom,
            },
            held,
        );
        EdgeFade::step(&self.fade_bottom, shown)
    }

    fn panel_input_focused(&self, panel: ref_core::ui::Panel, window: &Window, cx: &App) -> bool {
        self.ui_input_meta.iter().any(|(key, meta)| {
            meta.panel == panel
                && self.ui_inputs.get(key).is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window))
        })
    }

    /// Whether the docked left side panel (Layers) is shown.
    pub(crate) fn left_panel_revealed(&self, window: &Window, cx: &App) -> bool {
        let held = self.left_panel_hold
            || self.core.menu_open()
            || self.core.context_menu_open()
            || self.core.popover_id().is_some_and(|p| p.starts_with("layers:"))
            || self.shell_ui.open_local_popovers.values().any(|p| *p == ref_core::ui::Panel::Layers)
            || self.shell_ui.dragging_color.as_ref().is_some_and(|d| d.panel == ref_core::ui::Panel::Layers)
            || self.shell_ui.dragging_slider.as_ref().is_some_and(|d| d.panel == ref_core::ui::Panel::Layers)
            || self.shell_ui.pending_focus.as_deref().is_some_and(|id| id.starts_with("layers:"))
            || self.panel_input_focused(ref_core::ui::Panel::Layers, window, cx);
        let shown = edge_chrome_shown(
            &EdgeChrome {
                hides_chrome: self.core.modes().hides_chrome(),
                canvas_first: self.core.capabilities().canvas_first,
                pinned: self.core.chrome_pinned(),
                edge: self.edge_left,
            },
            held,
        );
        EdgeFade::step(&self.fade_left, shown)
    }

    /// Whether the docked right side panel (Properties / Comments) is shown.
    pub(crate) fn right_panel_revealed(&self, window: &Window, cx: &App) -> bool {
        let is_right_panel = |p: ref_core::ui::Panel| {
            matches!(p, ref_core::ui::Panel::Properties | ref_core::ui::Panel::Comments)
        };
        let held = self.right_panel_hold
            || self.core.menu_open()
            || self.core.context_menu_open()
            || self.core.popover_id().is_some_and(|p| p.starts_with("properties:") || p.starts_with("comments:"))
            || self.shell_ui.open_local_popovers.values().any(|p| is_right_panel(*p))
            || self.panel_input_focused(ref_core::ui::Panel::Properties, window, cx)
            || self.panel_input_focused(ref_core::ui::Panel::Comments, window, cx)
            || self.shell_ui.dragging_color.as_ref().is_some_and(|d| is_right_panel(d.panel))
            || self.shell_ui.dragging_slider.as_ref().is_some_and(|d| is_right_panel(d.panel))
            || self
                .shell_ui
                .pending_focus
                .as_deref()
                .is_some_and(|id| id.starts_with("properties:") || id.starts_with("comments:"));
        let shown = edge_chrome_shown(
            &EdgeChrome {
                hides_chrome: self.core.modes().hides_chrome(),
                canvas_first: self.core.capabilities().canvas_first,
                pinned: self.core.chrome_pinned(),
                edge: self.edge_right,
            },
            held,
        );
        EdgeFade::step(&self.fade_right, shown)
    }

    /// Current opacity of each edge's chrome.
    pub(crate) fn top_alpha(&self) -> f32 { self.fade_top.get().alpha(Instant::now()) }
    pub(crate) fn bottom_alpha(&self) -> f32 { self.fade_bottom.get().alpha(Instant::now()) }
    pub(crate) fn left_alpha(&self) -> f32 { self.fade_left.get().alpha(Instant::now()) }
    pub(crate) fn right_alpha(&self) -> f32 { self.fade_right.get().alpha(Instant::now()) }

    /// Whether an edge fade is still running (the view must keep redrawing).
    pub(crate) fn edge_fading(&self) -> bool {
        let now = Instant::now();
        self.fade_top.get().animating(now)
            || self.fade_bottom.get().animating(now)
            || self.fade_left.get().animating(now)
            || self.fade_right.get().animating(now)
    }

    fn schedule_edge_leave(&mut self, cx: &mut Context<Self>) {
        self.edge_hide_gen += 1;
        let generation = self.edge_hide_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(EDGE_LEAVE_MS)).await;
            let _ = this.update(cx, |studio, cx| {
                if studio.edge_hide_gen == generation {
                    studio.edge_top = studio.edge_want[0];
                    studio.edge_bottom = studio.edge_want[1];
                    studio.edge_left = studio.edge_want[2];
                    studio.edge_right = studio.edge_want[3];
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Clear edge hover intent and schedule edge hide when the pointer leaves or the window deactivates.
    pub(crate) fn clear_edge_hover(&mut self, cx: &mut Context<Self>) {
        self.edge_want = [false; 4];
        if self.edge_top || self.edge_bottom || self.edge_left || self.edge_right {
            self.schedule_edge_leave(cx);
        }
        if self.cursor_moved_reveal {
            self.cursor_hide_gen += 1;
            self.cursor_moved_reveal = false;
            cx.notify();
        }
    }

    /// Track the pointer against the window edge triggers (with a leave delay).
    fn track_edges(&mut self, x: f32, y: f32, pressed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let [w, h] = self.size;
        if w <= 0. || h <= 0. || !self.core.capabilities().canvas_first {
            return;
        }
        let pinned = self.core.chrome_pinned();
        let top_zone = if self.edge_top || pinned { theme::TITLEBAR_H * 2. + 24. } else { EDGE_TRIGGER };
        let bottom_zone = if self.edge_bottom || pinned {
            let upper_row = if self.shell_ui.pages_up.get() { theme::DOCK_ISLAND_H + theme::SPACE_8 } else { 0. };
            theme::DOCK_ISLAND_H + 48. + upper_row
        } else {
            EDGE_TRIGGER
        };
        let left_zone = match self.left_panel_width() {
            Some(pw) => if self.edge_left || pinned { pw + 24. } else { EDGE_TRIGGER },
            None => 0.,
        };
        let right_zone = match self.right_panel_width() {
            Some(pw) => if self.edge_right || pinned { pw + 24. } else { EDGE_TRIGGER },
            None => 0.,
        };
        let mut top = y <= top_zone;
        let mut bottom = y >= h - bottom_zone;
        let mut left = left_zone > 0. && x <= left_zone;
        let mut right = right_zone > 0. && x >= w - right_zone;
        let ui_drag = self.shell_ui.dragging_slider.is_some()
            || self.shell_ui.dragging_color.is_some()
            || self.shell_ui.dragging_minimap.is_some()
            || self.shell_ui.dragging_table_resize.is_some()
            || self.shell_ui.dragging_bar.is_some();
        if !ui_drag && (self.core.gesture_active() || self.shell_ui.right_drag_pan || self.shell_ui.locked_left_pan || pressed) {
            top &= self.edge_top;
            bottom &= self.edge_bottom;
            left &= self.edge_left;
            right &= self.edge_right;
        }
        if self.left_panel_hold && left {
            self.left_panel_hold = false;
        }
        if self.right_panel_hold && right {
            self.right_panel_hold = false;
        }
        self.edge_want = [top, bottom, left, right];
        let revealed_new = (top && !self.edge_top)
            || (bottom && !self.edge_bottom)
            || (left && !self.edge_left)
            || (right && !self.edge_right);
        if top || bottom || left || right {
            self.edge_hide_gen += 1;
            self.edge_top |= top;
            self.edge_bottom |= bottom;
            self.edge_left |= left;
            self.edge_right |= right;
            if revealed_new {
                // The tab strip (painted by the window host before this view) reads the traffic-light
                // clearance, so update it and the native buttons now rather than at the next render.
                let hide_buttons = self.hides_window_buttons();
                self.buttons_hidden = hide_buttons;
                platform::set_window_buttons(window, hide_buttons);
                self.core.set_traffic_lights_shown(!window.is_fullscreen() && !hide_buttons);
                cx.notify();
            }
        }
        if (self.edge_top && !top)
            || (self.edge_bottom && !bottom)
            || (self.edge_left && !left)
            || (self.edge_right && !right)
        {
            self.schedule_edge_leave(cx);
        }
        // `titleBarVisibility = "cursorMove"` (#117): reveal on any cursor motion and hide after idle.
        if self.titlebar_visibility() == shell::tab_strip::TitleBarVisibility::CursorMove {
            self.cursor_hide_gen += 1;
            let generation = self.cursor_hide_gen;
            if !self.cursor_moved_reveal {
                self.cursor_moved_reveal = true;
                let hide_buttons = self.hides_window_buttons();
                self.buttons_hidden = hide_buttons;
                platform::set_window_buttons(window, hide_buttons);
                self.core.set_traffic_lights_shown(!window.is_fullscreen() && !hide_buttons);
                cx.notify();
            }
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(CURSOR_MOVE_HIDE_MS)).await;
                let _ = this.update(cx, |studio, cx| {
                    if studio.cursor_hide_gen == generation && studio.cursor_moved_reveal {
                        studio.cursor_moved_reveal = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    fn renderer(&self) -> Option<&Renderer> {
        self.canvas.as_ref().filter(|_| self.canvas_visible).map(|canvas| &canvas.renderer)
    }

    /// Apply the per-window platform settings (`#119`, `#130`, `#133`, `#128`) at mount and on change.
    fn apply_platform_window_settings(&self, window: &Window) {
        let s = PlatformWindowSettings::from_lookup(|key| self.core.settings().get(key));
        platform::set_rounded_corners(window, !s.window_style.is_square());
        platform::set_maximize_over_taskbar(window, s.maximize_over_taskbar);
        platform::set_resize_border_width(window, s.resize_border_width);
        platform::set_focus_on_drop(window, s.focus_on_drop);
    }

    /// Show a one-time platform notice (Wayland limits) as a normal notice.
    fn show_platform_notice(&mut self) {
        if let Some(message) = platform::take_platform_notice() {
            self.core.push_notice(message, "");
            self.dirty_view = true;
        }
    }

    pub(crate) fn apply_window_policy(&self, window: &Window) {
        let modes = self.core.modes();
        let click_through = modes.effective_click_through();
        let opacity = if modes.overlay {
            modes.opacity
        } else {
            let app = ref_core::theme::app_opacity(&self.core) as f64 / 100.;
            window_host::remember_app_opacity(app);
            app
        };
        platform::set_window_flags(
            window,
            modes.effective_level(),
            modes.overlay,
            click_through,
            opacity,
        );
        platform::set_click_through_hotkey_for_window(window, click_through);
        self.sync_window_lock(window);
    }

    fn resize_window_to_selection(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        // Fullscreen/slideshow stages and a locked window keep their geometry; bail before the
        // camera moves so it never desyncs from a window that did not resize.
        if window.is_fullscreen()
            || platform::window_locked(window)
            || self.core.modes().window_locked
            || self.core.modes().slideshow.is_some()
        {
            return false;
        }
        let top_inset = shell::tab_strip::offset(self);
        let Some(board) = self.core.board() else { return false };
        let modes = self.core.modes();
        let sel = self.core.selection();
        let items: Vec<_> = if sel.is_empty() {
            board.items().into_iter().filter(|n| modes.shows(n)).collect()
        } else {
            sel.iter()
                .filter_map(|id| board.get(id))
                .filter(|n| modes.shows(n))
                .collect()
        };
        let Some(extent) = ref_core::camera::extent(&items) else { return false };
        let Some(work_area) = platform::window_work_area(window, cx) else { return false };
        // A maximized window fills the work area; the saved bounds are its pre-zoom frame.
        let win_rect = if platform::window_is_maximized(window) {
            work_area
        } else {
            platform::query_window_bounds(window)
                .map(|r| [r.x, r.y, r.width, r.height])
                .unwrap_or([work_area[0], work_area[1], self.size[0], self.size[1]])
        };
        let Some(plan) = window_host::plan_resize_to_selection(
            win_rect,
            extent,
            self.core.camera(),
            work_area,
            [theme::WINDOW_MIN_W, theme::WINDOW_MIN_H],
            16.0,
            top_inset,
        ) else {
            return false;
        };
        self.core.set_camera(plan.camera);
        platform::set_window_frame(window, plan.frame, cx);
        true
    }

    fn sync_stage(&self, stage: bool, window: &Window) {
        if !self.bare && !self.gallery && std::env::var_os("MIREF_SCREEN").is_none()
            && let Some(claim) = self.stage_claim.as_ref()
        {
            window_host::set_stage_fullscreen(claim, stage, window);
        }
    }

    fn rebind_canvas(&mut self, window: &Window) {
        let bounds = canvas_bounds(window);
        self.size = [bounds.width as f32, bounds.height as f32];
        self.dpr = bounds.dpr as f32;
        let state = self.ui_state();
        let camera = self.core.camera();
        let mut effects = self.session.resize_canvas(bounds, &state);
        // The first mount may adjust the viewport, but moving an existing camera must keep it.
        if self.fitted && self.core.camera() != camera {
            self.core.set_camera(camera);
        }
        if bounds.width > 0. && bounds.height > 0. {
            effects.extend(self.session.fit_canvas_once(&state));
        }
        self.run_presentation_effects(effects);
        self.sent = false;
        self.dirty_view = true;
        if let Some(canvas) = self.canvas.clone() {
            let renderer = &canvas.renderer;
            if !self.canvas_visible {
                self.session.binding_gen = renderer.suspend();
                self.canvas_suspended = true;
                return;
            }
            self.canvas_suspended = false;
            let has_scene = self.core.board_visible() || self.core.waiting_for_access();
            let frame = if has_scene { self.session.frame_all() } else { Some(self.session.clear_frame()) };
            let next = renderer.binding_gen().saturating_add(1);
            let board = self.session.canvas_board(self.library_root().join("boards"), next);
            match renderer.rebind_with_frame(board.clone(), bounds, frame) {
                Ok(generation) => {
                    self.session.binding_gen = generation;
                    self.sent = has_scene;
                    self.dirty_view = false;
                    self.restore_media(renderer);
                }
                Err(error) => {
                    // Rejecting a frame must never leave the outgoing tab's pixels bound.
                    self.session.binding_gen = renderer.rebind(board, bounds);
                    self.core.push_error(ref_core::i18n::tr("Canvas renderer unavailable"), error);
                }
            }
        }
    }

    fn set_canvas_visible(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.canvas_visible = visible;
        self.fullscreen = window.is_fullscreen();
        self.hide_token = self.hide_token.wrapping_add(1);
        if visible {
            if self.canvas_suspended {
                self.rebind_canvas(window);
            } else if let Some(canvas) = self.canvas.clone() {
                // Hidden only briefly: the textures are still on the GPU, so resend the scene for
                // the same binding without resetting the render state.
                if let Some(frame) = self.session.frame_all() {
                    let _ = canvas.renderer.frame_for(self.session.binding_gen, frame);
                }
                self.dirty_view = true;
            }
            if let Some(enabled) = &self.drop_enabled {
                enabled.store(true, Ordering::Relaxed);
            }
            self.sync_renderer_settings(cx);
        } else {
            if let Some(enabled) = &self.drop_enabled {
                enabled.store(false, Ordering::Relaxed);
            }
            // Keep the GPU textures while the window is hidden for a short while (switching apps,
            // another window on top, a quick minimise): drop them only if it stays hidden. A
            // minimized window keeps them (see `hidden_suspend_after`), so restoring never reloads.
            let delay = hidden_suspend_after(platform::window_minimized(window), KEEP_TEXTURES_WHILE_MINIMIZED);
            let token = self.hide_token;
            if let Some(delay) = delay {
                cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = this.update_in(cx, |studio, window, cx| {
                        if !studio.canvas_visible && studio.hide_token == token && !studio.canvas_suspended {
                            studio.suspend_canvas();
                            studio.clear_board_thumbnails(window, cx);
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn suspend_canvas(&mut self) {
        self.detach_canvas(CanvasDetach::Release);
    }

    fn detach_canvas(&mut self, detach: CanvasDetach) {
        self.canvas_suspended = true;
        self.media_nodes.clear();
        if let Some(canvas) = &self.canvas {
            self.session.binding_gen = match detach {
                CanvasDetach::Park => canvas.renderer.park(),
                CanvasDetach::Release => canvas.renderer.suspend(),
            };
        }
        self.sent = false;
        self.dirty_view = true;
    }

    fn clear_board_thumbnails(&mut self, window: &mut Window, cx: &mut App) {
        self.thumb_window = None;
        for image in self.thumb_cache.drain().filter_map(|(_, image)| image) {
            drop_gpu_image(&image, window, cx);
        }
    }

    /// Keep the tab favicon in step with the board's lead image. A revision check per call; the
    /// blob is read and downscaled only when that image changed.
    fn refresh_favicon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use shell::favicon::{self, Step};
        // `core` is reached through `Deref`, so take the state out while the board is borrowed.
        let mut state = std::mem::take(&mut self.favicon);
        let step = match self.core.board() {
            Some(board) => state.refresh(self.core.board_id(), board.revision(), || {
                board.items().into_iter().cloned().collect()
            }),
            None => Step::Clear(state.take()),
        };
        self.favicon = state;
        match step {
            Step::Idle => {}
            Step::Clear(old) => {
                if let Some(old) = old {
                    drop_gpu_image(&old.image, window, cx);
                }
                cx.notify();
            }
            Step::Load(key) => {
                let bytes = ref_core::library::board_blob(&self.core, &key.board_id, &key.hash);
                cx.spawn_in(window, async move |this, cx| {
                    let png = match bytes {
                        Some(bytes) => cx.background_executor().spawn(async move { favicon::downscale(&bytes) }).await,
                        None => None,
                    };
                    let image = png.map(|png| Arc::new(gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, png)));
                    let _ = this.update_in(cx, |studio, window, cx| {
                        if let Some(old) = studio.favicon.finish(key, image) {
                            drop_gpu_image(&old.image, window, cx);
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    fn run_presentation_effects(&mut self, effects: Vec<Effect>) {
        // The incoming full frame or outgoing detach handles visual effects.
        for effect in effects {
            if let Effect::Net(out) = effect {
                self.services.run_net(out);
            }
        }
    }

    /// Detach this window's presentation while the durable session stays alive.
    ///
    /// This is the hide/tear-off step: composed text is committed through the editor path, then the
    /// renderer, canvas registration, text box, UI inputs and focus go away. The core keeps its
    /// document, undo, selection, camera, sync membership, ordered drops and send throttle, so no
    /// `FitAll`, save, `close_board` or sync leave happens here.
    /// This studio's manifest-relevant state, for workspace snapshots taken while it is leased.
    fn leased_state(&self) -> open_routing::LeasedStudio {
        open_routing::LeasedStudio {
            tab: self.tab,
            persistable: self.core.board().is_some() && !self.core.waiting_for_access(),
            overlay: self.core.modes().overlay,
        }
    }

    pub(crate) fn pending_title_for_open_board(&self) -> Option<&str> {
        let (board_id, title) = self.pending_title.as_ref()?;
        if self.core.board_id() != Some(board_id.as_str()) || ref_core::sync::read_only(&self.core) {
            return None;
        }
        if self.core.board().is_some_and(|board| board.title() == title) {
            return None;
        }
        Some(title.as_str())
    }

    fn unmount(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unmount_inner(true, window, cx);
    }

    fn unmount_for_finalize(&mut self, skipped: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.unmount_inner(!skipped, window, cx);
    }

    fn unmount_inner(&mut self, commit_edits: bool, window: &mut Window, cx: &mut Context<Self>) {
        let leased = self.leased_state();
        open_routing::note_tab_unmount(self.tab, window, leased, cx);
        if commit_edits {
            self.commit_edit(window, cx);
            // A field committed on blur must reach the core before its input goes away below.
            ui_view::commit_pending_blur_inputs(self, window, cx);
        }
        let state = self.ui_state();
        let effects = self.session.unmount(&state);
        self.run_presentation_effects(effects);
        self.space = false;
        self.held_keys.clear();
        self.ui_inputs.clear();
        self.title_rename = false;
        self.ui_input_meta.clear();
        self.histogram_focus.clear();
        self.ui_sliders.clear();
        self.shell_ui = Default::default();
        self.selection_ui = Default::default();
        if let Some(drop_enabled) = self.drop_enabled.take() {
            drop_enabled.store(false, Ordering::Relaxed);
        }
        self.services.set_drop_enabled(false);
        self.native_drag_active = false;
        self.held_file_drag = false;
        self.canvas_hovered = false;
        self.pointer_at = None;
        self.canvas_cursor = ref_core::select::CanvasCursor::Default;
        platform::set_rotate_cursor_for_window(window, None);
        // A visible tab switch keeps the Home thumbnails so coming back does not reload them
        // (owner 28/11: Recent flickered when switching between two Home tabs).
        if self.canvas_visible {
            self.thumb_window = Some(window.window_handle());
        } else {
            self.clear_board_thumbnails(window, cx);
        }
        self.detach_canvas(CanvasDetach::for_tab_change(self.canvas_visible));
        self.canvas = None;
        self.canvas_visible = false;
        self.buttons_hidden = false;
        self.mounted = None;
        self.stage_claim = None;
        self.shell_ui.right_down = None;
        self.shell_ui.right_move_grab = None;
        self.shell_ui.right_drag_pan = false;
        self.shell_ui.locked_left_pan = false;
        platform::set_overlay_interactive_rects(window, Vec::new());
        platform::set_click_through_hotkey_for_window(window, false);
        platform::set_window_locked(window, false);
        overlay_windows::close_for_tab(self.tab, cx);
        if std::mem::take(&mut self.overlay_parent_hidden) {
            platform::restore_from_overlay(window, true);
            self.apply_window_policy(window);
        }
        #[cfg(target_os = "macos")]
        {
            self.last_native_menu = None;
            self.menu_dirty = true;
        }
        cx.notify();
    }

    /// Apply the core's canvas settings (texture budget, text mode) to this window's renderer.
    fn sync_renderer_settings(&self, cx: &App) {
        {
            use ref_core::settings::Value;
            let settings = self.core.settings();
            let mode = match settings.get("performanceMode") { Some(Value::Text(v)) => v.clone(), _ => String::new() };
            let pct = match settings.get("cpuAllocationPct") { Some(Value::Int(v)) => (*v).clamp(10, 100) as u8, _ => 100 };
            let profile = matches!(settings.get("useScreenColorProfile"), Some(Value::Bool(true)));
            Self::apply_perf(&mode, pct, profile);
        }
        if let Some(renderer) = self.renderer() {
            renderer.set_texture_budget(window_host::visible_texture_budget(self.core.texture_budget_bytes(), cx));
            renderer.set_text_mode(if self.core.sharp_text() { TextMode::Field } else { TextMode::Raster });
        }
    }

    /// Record the external `.pur` origin queued for an in-flight open/import on this tab.
    pub(crate) fn begin_external_pur_open(&mut self, path: Option<std::path::PathBuf>) {
        self.session.begin_external_pur_open(path);
    }

    /// The external `.pur` periodic save: a due tick dispatches its effects (a save job or a warning).
    fn periodic_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let unix_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let mut notify = false;
        for effect in self.session.periodic_save_tick(unix_ms) {
            match effect {
                Effect::SaveExternalPur => {
                    if let Some(job) = self.session.external_pur_save_job() {
                        self.services.save_external_pur(job, window, cx);
                    } else {
                        self.dispatch_event(
                            Event::ExternalPurSaved { mark: None, error: Some(String::new()) },
                            window,
                            cx,
                        );
                    }
                }
                Effect::Notice(message) => {
                    self.core.push_notice(message, "");
                    notify = true;
                }
                _ => {}
            }
        }
        if notify {
            self.dirty_view = true;
            cx.notify();
        }
    }

    /// `performanceMode`, `cpuAllocationPct` and `useScreenColorProfile`: canvas modes plus the media worker share.
    fn apply_perf(mode: &str, cpu_pct: u8, screen_profile: bool) {
        ref_canvas::set_reduced_motion(crate::platform::reduced_motion());
        ref_canvas::configure_perf(mode, cpu_pct, screen_profile);
        media_prep::set_cpu_allocation_pct(cpu_pct);
    }

    /// `Effect::ExtractMediaFrame`: the renderer's current frame as PNG, answered with `Event::FramePng`.
    fn extract_media_frame(&mut self, id: String, drag_out: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::bounded::<Result<Vec<u8>, String>>(1);
        let queued = self.renderer().is_some_and(|renderer| {
            renderer.extract_media_frame_for(self.session.binding_gen, id.clone(), move |result| {
                let _ = tx.try_send(result);
            })
        });
        if !queued {
            self.set_error(ref_core::i18n::tr("Couldn't extract frame.").into_owned(), cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.recv().await.unwrap_or_else(|_| Err("Renderer closed".into()));
            let _ = this.update_in(cx, |studio, window, cx| match result {
                Ok(bytes) => {
                    studio.dispatch_event(Event::FramePng { id, bytes, drag_out }, window, cx);
                }
                Err(error) => {
                    log_sink::write(&format!("error: extract frame: {error}"));
                    studio.set_error(ref_core::i18n::tr("Couldn't extract frame.").into_owned(), cx);
                }
            });
        })
        .detach();
    }

    fn open_external_urls(&mut self, urls: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs_enabled() {
            cx.defer(move |cx| open_routing::route_external_urls(urls, cx));
            return;
        }
        let mut board_paths = Vec::new();
        let mut links = Vec::new();
        for url in urls {
            if is_link(&url) {
                links.push(url);
                continue;
            }
            let path = file_url_to_path(&url).or_else(|| {
                let p = std::path::PathBuf::from(&url);
                p.is_file().then_some(p)
            });
            if let Some(path) = path
                && is_board_file_path(&path)
            {
                board_paths.push(path);
            }
        }
        if !board_paths.is_empty() {
            self.services.import_paths(
                "import".into(),
                board_paths,
                vec!["mir".into(), "pur".into()],
                window,
                cx,
            );
        }
        for link in links {
            self.dispatch_event(Event::OpenLink(link), window, cx);
        }
    }

    fn preflight_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.mounted == Some(window.window_handle()) {
            self.commit_edit(window, cx);
            ui_view::commit_pending_blur_inputs(self, window, cx);
        }
        if let Some(pending) = self.pending_title_for_open_board().map(str::to_owned) {
            let board_id = self.core.board_id().map(str::to_owned);
            self.dispatch_event(
                Event::Ui(ref_core::ui::Panel::TopBar, "topbar:title".into(), ref_core::ui::Value::Text(pending.clone())),
                window,
                cx,
            );
            let still_unapplied = board_id.is_some()
                && self.core.board_id() == board_id.as_deref()
                && !ref_core::sync::read_only(&self.core)
                && self.core.board().is_some_and(|board| board.title() != pending);
            if still_unapplied {
                self.core.push_error(ref_core::i18n::tr("Could not save board. Try again."), "");
                cx.notify();
                return false;
            }
            self.pending_title = None;
        }
        if let Err(error) = flush_for_close(&mut self.session.core, |out| self.services.run_net(out)) {
            self.core.push_error(ref_core::i18n::tr("Could not save board. Try again."), error);
            cx.notify();
            return false;
        }
        // An external `.pur` scene with unsaved edits saves, discards or asks first (`closeBehavior`).
        if let Some(effects) = self.session.close_request() {
            if effects.contains(&Effect::SaveExternalPur) {
                // Closing: write now and close only once the file is on disk (a failure keeps it open).
                let (mark, wrote) = match self.session.external_pur_save_job() {
                    Some(job) => (job.mark.clone(), job.write()),
                    // The export already reported its error.
                    None => (None, Err(String::new())),
                };
                if let Err(message) = &wrote && !message.is_empty() {
                    log_sink::write(&format!("error: {message}"));
                }
                let saved = wrote.is_ok();
                // Commit the save result directly in `core` (marking clean or pushing the error toast)
                // without re-emitting `CloseTab`: our caller already owns the close/replace transition.
                let state = self.ui_state();
                let _ = self.core.dispatch(Event::ExternalPurSaved { mark, error: wrote.err() }, &state);
                if !saved {
                    self.dirty_view = true;
                    cx.notify();
                    return false;
                }
            } else if !effects.is_empty() {
                self.dirty_view = true;
                cx.notify();
                return false;
            }
        }
        true
    }

    /// Save this tab in place for an update restart, synchronously through the regular save and
    /// flush that quit uses, so ordering with sync and Keeper markers is unchanged. Unlike close,
    /// a writable board whose claim cannot be verified fails instead of being skipped.
    fn save_for_restart(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<ref_core::library::RestartSaveOutcome, String> {
        let mut title = None;
        if self.mounted == Some(window.window_handle()) {
            self.commit_edit(window, cx);
            title = ui_view::commit_pending_blur_inputs_except_title(self, true, window, cx);
        }
        let title = title.or_else(|| self.pending_title_for_open_board().map(str::to_owned));
        match restart_flush(&mut self.session.core, title.as_deref(), |out| self.services.run_net(out)) {
            Ok(outcome) => {
                self.pending_title = None;
                Ok(outcome)
            }
            Err(error) => {
                if let Some(pending) = self.pending_title_for_open_board()
                    && self.core.board().is_some_and(|board| board.title() == pending)
                {
                    self.pending_title = None;
                }
                Err(error)
            }
        }
    }

    fn apply_shared_auth(&mut self, change: &workspace::config::AuthChange, cx: &mut Context<Self>) {
        let effects = ref_core::auth::apply_shared(&mut self.core, change.user.clone(), &change.client_id);
        if effects.is_empty() { return; }
        let board_changed = effects.iter().any(|effect| matches!(effect, Effect::BoardChanged));
        if board_changed && !self.record_board_identity(cx) {
            cx.notify();
            return;
        }
        self.run_presentation_effects(effects);
        self.dirty_view = true;
        self.sent = false;
        let tab = self.tab;
        cx.defer(move |cx| window_host::refresh_tab_binding(tab, cx));
        cx.notify();
    }

    fn native_drop(&mut self, event: platform::NativeDragEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            platform::NativeDragEvent::Entered(preview) => {
                self.native_drag_active = true;
                if !self.core.set_dragging_files(true, preview).is_empty() { cx.notify(); }
            }
            platform::NativeDragEvent::Exited => {
                self.native_drag_active = false;
                if self.core.dragging_files() { self.dispatch_event(Event::DragFiles(false), window, cx); }
            }
            platform::NativeDragEvent::Dropped(payload) => {
                if platform::focus_on_drop(window) {
                    platform::focus_window(window);
                }
                self.dispatch_drop(payload, window, cx);
            }
            platform::NativeDragEvent::DroppedWithPaths { payload, paths } => {
                if platform::focus_on_drop(window) {
                    platform::focus_window(window);
                }
                self.dispatch_drop_with_paths(payload, paths, window, cx);
            }
        }
    }

    /// Flush any live text-editor state with `App` access before closing this session on quit.
    fn flush_before_quit_with_cx(&mut self, cx: &App) {
        if self.session.is_closed() {
            return;
        }
        if let Some(edit) = self.editing.as_ref() {
            let event = Event::Text(edit.id.clone(), edit.state.read(cx).value().to_string());
            let state = self.ui_state();
            let effects = self.core.dispatch(event, &state);
            self.run_presentation_effects(effects);
        }
        self.flush_before_quit();
    }

    /// Release this session's board and subscription once.
    fn flush_before_quit(&mut self) {
        self.close_before_quit(false);
    }

    /// Release this session's board and subscription once; when `skipped` is true (a viewer or
    /// foreign-locked tab skipped by update restart), release locks without ticking or saving.
    fn close_before_quit(&mut self, skipped: bool) {
        self.canvas = None;
        if self.session.is_closed() {
            return;
        }
        if skipped {
            self.editing = None;
            let _ = self.session.close_skipped();
        } else {
            if self.editing.take().is_some() {
                let _ = self.core.dispatch(Event::TextEnd, &Default::default());
            }
            for effect in self.session.close_final() {
                if let Effect::Net(out) = effect {
                    self.services.run_net(out);
                }
            }
        }
        self.services.shutdown();
    }

    fn set_busy(&mut self, label: Option<String>, cx: &mut Context<Self>) {
        let effects = self.core.set_busy(label);
        if effects.contains(&Effect::ApplyUpdate) {
            let tab = self.tab;
            cx.defer(move |cx| window_host::apply_update(tab, cx));
        }
        if !effects.is_empty() {
            cx.notify();
        }
    }

    /// Drain completed background sync, auth, media, and native drag events into the core.
    pub(crate) fn drain_services(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.services.set_board(self.core.board_id());
        for drained in self.services.drain() {
            match drained {
                services::DrainedEvent::Core(Event::Drop(payload)) => self.dispatch_drop(payload, window, cx),
                services::DrainedEvent::Core(event) => {
                    self.dispatch_event(event, window, cx);
                }
                services::DrainedEvent::DropResolved { seq, target, primed, drop } => {
                    self.complete_ordered_drop(
                        seq,
                        OrderedDrop::Resolved { target, primed, drop },
                        window,
                        cx,
                    );
                }
                services::DrainedEvent::DropFailed { seq } => {
                    self.set_error(ref_core::i18n::tr("Could not prepare the drop. Try again.").into_owned(), cx);
                    self.complete_ordered_drop(seq, OrderedDrop::None, window, cx);
                }
                services::DrainedEvent::Fetched { purpose, name, prepared, board, root } => {
                    // The blob was stored for the board (and library folder) the download started on.
                    // Prime that metadata only while it is still the same board: otherwise the asset it
                    // describes belongs to a board the user has left.
                    if board.as_deref() == self.core.board_id() && self.library_root() == root {
                        self.core.prime_media(prepared.media);
                    }
                    // Delivered either way: the core forgets the request and releases its busy state.
                    self.dispatch_event(
                        Event::FilePrepared { purpose, name, hash: prepared.hash },
                        window,
                        cx,
                    );
                }
                services::DrainedEvent::Reading(label) => {
                    self.set_busy(label, cx);
                }
                services::DrainedEvent::DragEntered(preview) => {
                    self.native_drop(platform::NativeDragEvent::Entered(preview), window, cx);
                }
                services::DrainedEvent::DragExited => {
                    self.native_drop(platform::NativeDragEvent::Exited, window, cx);
                }
                services::DrainedEvent::DropWithPaths { payload, paths } => {
                    self.dispatch_drop_with_paths(payload, paths, window, cx);
                }
                services::DrainedEvent::OpenUrl(url) => self.services.open_url(&url, cx),
                services::DrainedEvent::QuitForUpdate(handoff) => {
                    cx.defer(move |cx| window_host::quit_for_update(handoff, cx));
                    return;
                }
            }
        }
    }

    /// Deliver a drop or paste. On an editable board the payload is resolved, stored and dhashed on a
    /// worker thread (never on the UI thread) and applied as `Event::DropResolved` in submission order;
    /// Home and view-only boards take the ordinary path, which creates a board or explains the refusal
    /// before any blob is written.
    pub(crate) fn dispatch_drop(&mut self, payload: ref_core::drop::DropPayload, window: &mut Window, cx: &mut Context<Self>) {
        let Some(board) = self.core.board_id().map(str::to_owned) else {
            self.dispatch_event(Event::Drop(payload), window, cx);
            return;
        };
        // A view-only board must not receive blobs it can never reference.
        if !self.core.accepts_drop() {
            self.dispatch_event(Event::Drop(payload), window, cx);
            return;
        }
        let target = services::DropTarget {
            board,
            root: self.library_root(),
            // Captured now: panning, or another positioned paste, cannot move these items later.
            target: self.core.drop_target(payload.at, payload.from_paste),
            optimize: ref_core::library::AutoOptimize::from_core(&self.core),
        };
        let seq = self.session.ordered_drops.submit();
        if let Err((payload, err)) = self.services.prepare_drop(payload, target, seq) {
            self.set_error(
                ref_core::i18n::trf("Could not prepare the drop: {error}", &[("error", &err.to_string())]),
                cx,
            );
            // The drop is not lost: it takes the ordinary path, still in submission order.
            self.complete_ordered_drop(seq, OrderedDrop::Sync(payload), window, cx);
        }
    }

    /// Deliver an OS file drop carrying non-transient local paths. Link mode only uses the paths
    /// when the payload is purely local files (never paste, promises, URLs, images or board files).
    pub(crate) fn dispatch_drop_with_paths(
        &mut self,
        payload: ref_core::drop::DropPayload,
        paths: Vec<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_non_file = payload.from_paste
            || payload.items.iter().any(|item| {
                !item.promised_files.is_empty()
                    || !item.images.is_empty()
                    || !item.urls.is_empty()
                    || !item.html.is_empty()
                    || item.pureref_binary.is_some()
            });
        let has_board = paths.iter().any(|p| is_board_file_path(p));
        let link_mode = ref_core::linked_images::storage_for_import(&self.core)
            == ref_core::linked_images::Storage::Link;
        if link_mode && !has_non_file && !has_board && !paths.is_empty() && self.core.accepts_drop() {
            self.drop_paths_at(paths, payload.at, window, cx);
        } else {
            self.dispatch_drop(payload, window, cx);
        }
    }

    /// Deliver the single local file path picked for Manage Images Embed → Link without losing OS bytes.
    pub(crate) fn finish_link_file_pick(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let effects = ref_core::linked_images::manage::on_file_path_picked(&mut self.core, path);
        let mut need_view = false;
        for effect in effects {
            match effect {
                Effect::CheckLinkedImages(job) => self.services.check_linked_images(job),
                Effect::ScanLinkedFolder(job) => self.services.scan_linked_folder(job),
                Effect::CancelLinkedJob(job_id) => self.services.cancel_linked_job(job_id),
                Effect::Error(message) => {
                    self.core.push_error(message, "");
                    need_view = true;
                }
                Effect::Notice(message) => {
                    self.core.push_notice(message, "");
                    need_view = true;
                }
                Effect::View => need_view = true,
                _ => {}
            }
        }
        if need_view {
            let _ = window;
            cx.notify();
        }
    }

    /// Start a linked-image import job from picked OS files. Returns `false` when Link mode is
    /// unavailable so the caller falls back to embedding.
    pub(crate) fn start_linked_import(
        &mut self,
        inputs: Vec<ref_core::linked_images::ImportInput>,
        at: Option<[f64; 2]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(effects) = ref_core::linked_images::import::start_import(&mut self.core, inputs, at)
        else {
            return false;
        };
        let mut need_view = false;
        for effect in effects {
            match effect {
                Effect::ImportLinkedImages(job) => self.services.import_linked_images(job),
                Effect::Error(message) => {
                    self.core.push_error(message, "");
                    need_view = true;
                }
                Effect::View => need_view = true,
                _ => {}
            }
        }
        if need_view {
            let _ = window;
            cx.notify();
        }
        true
    }

    /// Deliver files dropped through GPUI's `ExternalPaths` handler (Linux and fallback path drops).
    ///
    /// Everything that decides where the batch lands - the board, the library folder, the world point
    /// and its submission sequence - is captured here, at input time, and the reads happen on the drop
    /// worker under it. A 400 MB video read that ends after a board switch, a close or a pan therefore
    /// cannot land on the board open now, and a paste submitted while it reads cannot take its place in
    /// the submission order. Home and a refused board have no board to bind to: they take the ordinary
    /// read path, which creates (or explains the refusal for) a board when the files arrive.
    pub(crate) fn drop_paths(&mut self, paths: Vec<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_paths_at(paths, None, window, cx);
    }

    pub(crate) fn drop_paths_at(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        at: Option<[f64; 2]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(board) = self.core.board_id().map(str::to_owned) else {
            self.services.drop_paths(paths, window, cx);
            return;
        };
        if !self.core.accepts_drop() {
            self.services.drop_paths(paths, window, cx);
            return;
        }
        let target = services::DropTarget {
            board,
            root: self.library_root(),
            target: self.core.drop_target(at, false),
            optimize: ref_core::library::AutoOptimize::from_core(&self.core),
        };
        let seq = self.session.ordered_drops.submit();
        let link_mode = ref_core::linked_images::storage_for_import(&self.core)
            == ref_core::linked_images::Storage::Link;
        let started = if link_mode {
            let limits = self.core.media_limits();
            self.services.prepare_drop_paths_linked(
                paths,
                target,
                seq,
                services::LinkDropOptions {
                    // High bit keeps drop-originated link jobs disjoint from core's job counter.
                    job: (1u64 << 63) | seq,
                    max_file_bytes: limits.max_file_bytes,
                    max_pixels: limits.max_pixels,
                },
            )
        } else {
            self.services.prepare_drop_paths(paths, target, seq)
        };
        if let Err((paths, err)) = started {
            self.set_error(
                ref_core::i18n::trf("Could not prepare the drop: {error}", &[("error", &err.to_string())]),
                cx,
            );
            // The drop is not lost: it is read and dispatched as before, still in submission order.
            self.complete_ordered_drop(seq, OrderedDrop::None, window, cx);
            self.services.drop_paths(paths, window, cx);
        }
    }

    /// Complete `seq` on the unified `session.ordered_drops` queue and apply every released OS drop
    /// and cross-board transfer in exact submission order. A result prepared for a board (or library
    /// folder) the user has since left is discarded: its blobs belong to the old one.
    fn complete_ordered_drop(
        &mut self,
        seq: u64,
        outcome: OrderedDrop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ready = self.session.ordered_drops.complete(seq, outcome);
        for item in ready {
            match item {
                OrderedDrop::None => {}
                OrderedDrop::Sync(payload) => {
                    self.dispatch_event(Event::Drop(payload), window, cx);
                }
                OrderedDrop::Resolved { target, primed, drop } => {
                    if self.library_root() != target.root || self.core.board_id() != Some(target.board.as_str()) {
                        continue;
                    }
                    for media in primed {
                        self.core.prime_media(media);
                    }
                    self.dispatch_event(Event::DropResolved(drop), window, cx);
                }
                OrderedDrop::Transfer(prepared) => {
                    item_drag::apply_released_transfer_in_studio(self, prepared, cx);
                }
                OrderedDrop::TransferFailed { message } => {
                    self.set_error(message, cx);
                }
            }
        }
    }

    /// Route a shell-originated error into the core toast queue.
    pub(crate) fn set_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.core.push_error(message, "");
        cx.notify();
    }

    /// Build a board frame for PNG export (`transparent` = clipboard copy, no backdrop).
    fn png_frame(&self, rect: [f64; 4], scale: f64, items: &[String], transparent: bool) -> Option<Vec<u8>> {
        if !scale.is_finite() || scale <= 0. || rect.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let width = (rect[2].abs() * scale).round().clamp(1., 16384.) as f32;
        let height = (rect[3].abs() * scale).round().clamp(1., 16384.) as f32;
        let style = self.core.canvas_style();
        let mut frame = Frame::new(0, width, height, 1., 0, style.dark_canvas);
        if transparent {
            frame = frame.transparent();
        }
        board::world(&mut frame, -rect[0] * scale, -rect[1] * scale, scale, false);
        if let Some(board) = self.core.board() {
            for (index, item) in board.items().iter().enumerate() {
                if item.hidden || (!items.is_empty() && !items.contains(&item.id)) { continue; }
                board::place(&mut frame, index, item, true, false);
                board::content(&mut frame, index, item, false, false, style);
            }
        }
        Some(frame.finish())
    }

    fn sync_window_title(&self, window: &mut Window) {
        if self.gallery {
            return;
        }
        let waiting = self.core.waiting_for_access();
        let name = if waiting {
            String::new()
        } else {
            self.core
                .board()
                .map(|board| board.title().to_owned())
                .unwrap_or_default()
        };
        let win_title = if name.is_empty() { "MiRef" } else { name.as_str() };
        window.set_window_title(win_title);
    }

    fn library_root(&self) -> std::path::PathBuf {
        self.library_root.read().unwrap().clone()
    }

    pub(crate) fn on_library_root_changed(&mut self) {
        self.thumb_cache.clear();
        self.suspend_canvas();
    }

    fn on_board_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mounted == Some(window.window_handle()) {
            self.finish_edit(window, cx);
            self.clear_board_thumbnails(window, cx);
        }
        self.scene.marquee = None;
        self.scene.forget_extent();
        if !self.record_board_identity(cx) {
            return;
        }
        if ref_canvas::timing::enabled() && self.core.board_id().is_some() {
            ref_canvas::timing::mark(ref_canvas::timing::BOARD_OPENED);
        }
        self.sent = false;
        self.dirty_view = true;
        if self.mounted == Some(window.window_handle()) {
            self.rebind_canvas(window);
            self.sync_window_title(window);
        }
    }

    fn record_board_identity(&mut self, cx: &mut Context<Self>) -> bool {
        let board_id = self.core.board_id().map(str::to_owned);
        if self.board_identity != board_id {
            self.board_identity = board_id.clone();
            self.media_intent.clear();
            self.fitted = false;
        }
        let board = board_id.map(|id| {
            let root = self.library_root();
            BoardKey::new(root.canonicalize().unwrap_or(root), id)
        });
        if DesktopWorkspace::session_changed(self.tab, self.session_id, cx.entity(), board, cx) {
            true
        } else {
            self.board_identity = None;
            self.media_intent.clear();
            self.fitted = false;
            self.detach_canvas(CanvasDetach::for_tab_change(self.canvas_visible));
            false
        }
    }

    pub(crate) fn viewport_area(&self) -> [f64; 4] {
        self.session.viewport_area()
    }
    /// Apply the initial appearance or an appearance change from the settings mutation.
    ///
    /// Never from `render`: swapping the process-wide kit theme per frame made every window fight
    /// over the global theme state and re-entered `Theme::change` inside painting.
    fn sync_theme(&self, cx: &mut Context<Self>) {
        let light = self.core.is_light_theme();
        let prev_light = LIGHT_THEME.swap(light, std::sync::atomic::Ordering::Relaxed);
        let glass = ref_core::theme::current_preset(&self.core) == ref_core::action::ThemePreset::Glass;
        GLASS_PRESET.store(glass, std::sync::atomic::Ordering::Relaxed);
        let palette = self.core.accent_palette();
        let prev_accent = ACTIVE_ACCENT_RGB.swap(palette.dark.base, std::sync::atomic::Ordering::Relaxed);
        if prev_accent != palette.dark.base {
            *ACTIVE_ACCENT.write().unwrap() = palette;
        }
        if prev_light != light {
            let mode = if light {
                gpui_kit::component::ThemeMode::Light
            } else {
                gpui_kit::component::ThemeMode::Dark
            };
            gpui_kit::component::Theme::change(mode, None, cx);
        }
        if prev_light != light || prev_accent != palette.dark.base {
            ui_view::configure_kit_theme(cx);
        }
    }

    fn send(&self, bytes: Vec<u8>) {
        if let Some(renderer) = self.renderer() {
            if self.session.canvas_sources_changed() {
                renderer.board(self.session.canvas_board(self.library_root().join("boards"), self.session.binding_gen));
            }
            let _ = renderer.frame_for(self.session.binding_gen, bytes);
        }
    }
    fn send_view(&mut self) { let _span = ref_canvas::timing::frame::span("h.scene"); let bytes = self.session.frame_view(); self.send(bytes); }
    /// What decides which items the canvas shows; a change re-sends every item.
    fn mode_key(&self) -> ref_scene::ModeKey { ref_scene::mode_key(&self.core) }
    fn send_all(&mut self) {
        if self.renderer().is_none() { self.dirty_view = true; return; }
        let _span = ref_canvas::timing::frame::span("h.scene_all");
        if let Some(bytes) = self.session.frame_all() {
            self.send(bytes);
            self.sent = true;
            self.dirty_view = false;
        }
    }
    fn send_items(&mut self, ids: &[String]) { let _span = ref_canvas::timing::frame::span("h.scene"); let bytes = self.session.frame_items(ids); self.send(bytes); }
    fn ids_changed(&self) -> bool { self.session.ids_changed() }

    fn begin_edit(&mut self, id: String, opened_on_release: bool, window: &mut Window, cx: &mut Context<Self>) {
        let range = self.core.text_selection();
        self.finish_edit(window, cx);
        if let Some(range) = range { let _ = self.core.dispatch(Event::TextSelection(range), &Default::default()); }
        let Some(text) = self.core.edit_text(&id) else {
            return;
        };
        let chars = self.core.initial_edit_selection(&id);
        let char_to_byte = |pos: usize| text.char_indices().nth(pos).map_or(text.len(), |(i, _)| i);
        let start = char_to_byte(chars.start);
        let end = char_to_byte(chars.end);
        let state = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
        state.update(cx, |state, cx| state.set_selected_range(start..end, cx));
        let _ = self.core.dispatch(Event::TextSelection(chars), &Default::default());
        let edit_id = id.clone();
        let events = cx.subscribe_in(&state, window, move |this, state, e: &InputEvent, window, cx| match e {
            InputEvent::Change => {
                let value = state.read(cx).value().to_string();
                if let Some(edit) = &mut this.editing { edit.last_activity = Instant::now(); }
                this.dispatch_event(Event::Text(edit_id.clone(), value), window, cx);
            }
            InputEvent::Blur => {},
            _ => {}
        });
        state.read(cx).focus_handle(cx).focus(window, cx);
        // Everything typed until the box closes is one undo step.
        let _ = self.core.dispatch(Event::TextStart, &Default::default());
        let selection = cx.observe(&state, |this, state, cx| {
            let text = state.read(cx).value().to_string();
            let bytes = state.read(cx).selected_range();
            let start = text.get(..bytes.start).unwrap_or("").chars().count();
            let end = text.get(..bytes.end).unwrap_or("").chars().count();
            if this.core.text_selection() != Some(start..end) {
                if let Some(edit) = &mut this.editing { edit.last_activity = Instant::now(); }
                let _ = this.core.dispatch(Event::TextSelection(start..end), &Default::default());
                cx.notify();
            }
        });
        let started = Instant::now();
        self.editing = Some(Editing { id: id.clone(), state, last_activity: started, started, opened_on_release, _events: events, _selection: selection });
        let blink_id = id.clone();
        cx.spawn_in(window, async move |this, cx| {
          let mut visible = true;
          loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let alive = this.update_in(cx, |studio, window, cx| {
                if studio.editing.as_ref().is_none_or(|edit| edit.id != blink_id || edit.started != started) { return false; }
                let next = !window.is_window_active() || (studio.editing.as_ref().unwrap().last_activity.elapsed().as_millis() / 530) % 2 == 0;
                if next != visible { visible = next; cx.notify(); }
                true
            });
            if !matches!(alive, Ok(true)) { break; }
          }
        }).detach();
        if self.sent {
            self.send_items(&[id]);
        }
        cx.notify();
    }

    fn sync_editor_selection(&mut self, cx: &mut Context<Self>) {
        let Some(range) = self.core.text_selection() else { return };
        let Some(edit) = &mut self.editing else { return };
        let value = edit.state.read(cx).value();
        let char_to_byte = |pos: usize| value.char_indices().nth(pos).map_or(value.len(), |(i, _)| i);
        let target = char_to_byte(range.start)..char_to_byte(range.end);
        let state = edit.state.clone();
        if state.read(cx).selected_range() != target {
            edit.last_activity = Instant::now();
            state.update(cx, |state, cx| state.set_selected_range(target, cx));
        }
    }

    fn editor_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.button != MouseButton::Left {
            return;
        }
        let mut pointer = self.pointer_from_down(e);
        self.pointer_at = Some(pointer.at);
        let Some(edit) = &mut self.editing else { return };
        // The first click on a selected item can mount the textarea before the second press arrives.
        // Keep that second press part of edit entry, where it places a caret instead of selecting a word.
        if std::mem::take(&mut edit.opened_on_release)
            && pointer.clicks >= 2
            && !pointer.shift && !pointer.alt && !pointer.cmd && !pointer.ctrl && !pointer.space
        {
            pointer.clicks = 1;
        }
        let state = edit.state.clone();
        // Route clicks, drags, double- and triple-clicks through ref-core's layout-accurate text_pointer.
        self.dispatch_event(Event::PointerDown(pointer), window, cx);
        if self.editing.is_some() {
            self.sync_editor_selection(cx);
            state.read(cx).focus_handle(cx).focus(window, cx);
        }
        let _ = self.sync_cursor(window);
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }
    /// Send local edits now, not on the next 1 s tick (which made every edit wait 0.5 s on average). Edits closer
    /// than `SEND_GAP` (typing, wheel-scaling a crop) go out together from one timer. A no-op unless the board's
    /// version moved; imported remote edits are never echoed.
    fn send_edits(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        match self.session.send_slot(now, SEND_GAP) {
            session::SendSlot::Waiting => return,
            session::SendSlot::After(wait) => {
                let tab = self.tab;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    cx.update(|cx| {
                        let _ = this.update(cx, |studio, cx| {
                            if finish_send_timer(&mut studio.session, || {
                                let view = cx.entity();
                                cx.try_global::<DesktopWorkspace>().is_some_and(|ws| {
                                    current_session_location(&ws.tabs, tab, &view, || ws.view(tab)).is_some()
                                })
                            }) {
                                studio.send_edits(cx);
                            }
                        });
                    });
                })
                .detach();
                return;
            }
            session::SendSlot::Now => {}
        }
        let effects = self.core.send_pending();
        if effects.is_empty() {
            return;
        }
        self.session.mark_sent(now);
        for effect in effects {
            match effect {
                Effect::Net(out) => self.services.run_net(out),
                Effect::Error(message) => self.set_error(message, cx),
                _ => {}
            }
        }
    }

    fn commit_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = self.editing.as_ref() {
            let event = Event::Text(edit.id.clone(), edit.state.read(cx).value().to_string());
            let state = self.ui_state();
            let effects = self.core.dispatch(event, &state);
            self.run_presentation_effects(effects);
        }
        self.finish_edit(window, cx);
    }

    fn finish_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.editing.take() else { return };
        let effects = self.core.dispatch(Event::TextEnd, &Default::default());
        let mut removed = false;
        for effect in effects {
            match effect {
                Effect::Error(message) => self.last_dispatch_error = Some(message),
                Effect::Items { deleted, .. } => removed |= !deleted.is_empty(),
                Effect::Net(out) => self.services.run_net(out),
                _ => {}
            }
        }
        self.send_edits(cx);
        if self.sent {
            if removed {
                self.scene.forget_extent();
                self.send_all();
            } else {
                self.send_items(&[edit.id]);
            }
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    // GPUI's MousePressureEvent measures macOS trackpad click force. Treat mouse and trackpad
    // drawing as fixed-width input so the Pen keeps its chosen width through release.
    fn pointer_from_down(&self, e: &MouseDownEvent) -> Pointer {
        Pointer {
            at: [f64::from(f32::from(e.position.x)), f64::from(f32::from(e.position.y))],
            button: pointer_button(e.button),
            shift: e.modifiers.shift,
            alt: e.modifiers.alt,
            cmd: e.modifiers.platform,
            ctrl: e.modifiers.control,
            clicks: e.click_count as u32,
            space: self.space, held: self.held_keys.get(),
            pressure: pen_touch::current().map(|s| s.pressure.into()),
        }
    }
    fn pointer_from_move(&self, e: &MouseMoveEvent) -> Pointer {
        Pointer {
            at: [f64::from(f32::from(e.position.x)), f64::from(f32::from(e.position.y))],
            button: e.pressed_button.map_or(Button::Left, pointer_button),
            shift: e.modifiers.shift,
            alt: e.modifiers.alt,
            cmd: e.modifiers.platform,
            ctrl: e.modifiers.control,
            clicks: 0,
            space: self.space, held: self.held_keys.get(),
            pressure: pen_touch::current().map(|s| s.pressure.into()),
        }
    }
    fn pointer_from_up(&self, e: &MouseUpEvent) -> Pointer {
        Pointer {
            at: [f64::from(f32::from(e.position.x)), f64::from(f32::from(e.position.y))],
            button: pointer_button(e.button),
            shift: e.modifiers.shift,
            alt: e.modifiers.alt,
            cmd: e.modifiers.platform,
            ctrl: e.modifiers.control,
            clicks: e.click_count as u32,
            space: self.space, held: self.held_keys.get(),
            pressure: pen_touch::current().map(|s| s.pressure.into()),
        }
    }

    fn pan_pointer(at: [f64; 2]) -> Pointer {
        Pointer {
            at,
            button: Button::Aux,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks: 1,
            space: false,
            held: None,
            pressure: None,
        }
    }

    fn sync_cursor(&mut self, window: &Window) -> bool {
        let at = if self.canvas_hovered || self.core.rotating() { self.pointer_at } else { None };
        let mut next = self.core.canvas_cursor(at, self.space);
        let canvas_locked = self.core.settings().get("canvasLocked")
            == Some(&ref_core::settings::Value::Bool(true));
        if self.core.modes().window_locked
            && !canvas_locked
            && !self.core.gesture_active()
            && self.canvas_hovered
            && self.core.tool() == ref_core::tool::Tool::Select
            && !ref_core::modes::is_crop_mode(&self.core)
            && self.editing.is_none()
            && next == ref_core::select::CanvasCursor::Default
            && at.is_some_and(|p| self.core.empty_canvas_at(p))
        {
            next = ref_core::select::CanvasCursor::Grab;
        }
        match next {
            ref_core::select::CanvasCursor::Rotate(angle) => {
                platform::set_rotate_cursor_for_window(window, Some(angle))
            }
            _ => platform::set_rotate_cursor_for_window(window, None),
        }
        if next != self.canvas_cursor {
            self.canvas_cursor = next;
            true
        } else {
            false
        }
    }

    /// Send a normalized pointer position for an active range slider drag.
    pub(crate) fn apply_slider_drag(
        &mut self,
        drag: &shell::SliderDrag,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(area) = drag.bounds.get() else { return };
        let w = f32::from(area.size.width).max(1.0);
        let t = ((f32::from(position.x) - f32::from(area.origin.x)) / w).clamp(0.0, 1.0);
        let span = (drag.max - drag.min).max(f32::EPSILON);
        let next = f64::from(drag.min + t * span);
        self.dispatch_event(
            Event::Ui(drag.panel, drag.id.clone(), ref_core::ui::Value::Number(next)),
            window,
            cx,
        );
    }

    /// Send a normalized pointer position for an active colour picker drag.
    pub(crate) fn apply_color_drag(
        &mut self,
        drag: &shell::ColorDrag,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(area) = drag.bounds.get() else { return };
        let w = f32::from(area.size.width).max(1.0);
        let h = f32::from(area.size.height).max(1.0);
        let nx = ((f32::from(position.x) - f32::from(area.origin.x)) / w).clamp(0.0, 1.0);
        let ny = ((f32::from(position.y) - f32::from(area.origin.y)) / h).clamp(0.0, 1.0);
        let event = match drag.kind {
            shell::ColorDragKind::Sv => Event::Ui(
                drag.panel,
                format!("{}:sv", drag.base_id),
                ref_core::ui::Value::Point(nx, ny),
            ),
            shell::ColorDragKind::Hue => Event::Ui(
                drag.panel,
                format!("{}:hue", drag.base_id),
                ref_core::ui::Value::Number(f64::from(nx)),
            ),
            shell::ColorDragKind::Channel(ch) => Event::Ui(
                drag.panel,
                format!("{}:rgb:{ch}", drag.base_id),
                ref_core::ui::Value::Number(f64::from(nx * 255.0)),
            ),
        };
        self.dispatch_event(event, window, cx);
    }

    /// Send a normalized pointer position for an active minimap pan drag.
    pub(crate) fn apply_minimap_drag(
        &mut self,
        drag: &shell::MinimapDrag,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(area) = drag.bounds.get() else { return };
        let w = f32::from(area.size.width).max(1.0);
        let h = f32::from(area.size.height).max(1.0);
        let nx = ((f32::from(position.x) - f32::from(area.origin.x)) / w).clamp(0.0, 1.0);
        let ny = ((f32::from(position.y) - f32::from(area.origin.y)) / h).clamp(0.0, 1.0);
        self.dispatch_event(
            Event::Ui(
                ref_core::ui::Panel::Minimap,
                "minimap:canvas".into(),
                ref_core::ui::Value::Point(nx, ny),
            ),
            window,
            cx,
        );
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Focus is set here, so the default focus-on-click must not take it back from a text box opened below.
        window.prevent_default();
        ui_view::flush_dirty_table_inputs(self, window, cx);
        let at = [f64::from(f32::from(e.position.x)), f64::from(f32::from(e.position.y))];
        let keep_edit_for_handle = e.button == MouseButton::Left
            && self.editing.is_some()
            && self.core.is_editing_resize_handle_at(at);
        let keep_edit_for_body = e.button == MouseButton::Left
            && self.editing.is_some()
            && self.core.is_editing_text_body_at(at);
        let was_editing_table = self.core.editing_table().is_some();
        if !keep_edit_for_handle && !keep_edit_for_body {
            self.finish_edit(window, cx);
            if !was_editing_table {
                self.focus.focus(window, cx);
            }
        }
        self.shell_ui.right_move_grab = None;
        self.shell_ui.right_drag_pan = false;
        self.shell_ui.locked_left_pan = false;
        if e.button == MouseButton::Right {
            self.shell_ui.right_down = Some([f32::from(e.position.x), f32::from(e.position.y)]);
        } else {
            self.shell_ui.right_down = None;
        }
        if let Some(sample) = pen_touch::current()
            && let Some(action) = self.pen.eraser_action(sample)
        {
            self.dispatch_event(Event::Run(action), window, cx);
        }
        let pointer = self.pointer_from_down(e);
        self.pointer_at = Some(pointer.at);
        let locked = self.core.modes().window_locked;
        if e.button == MouseButton::Left
            && locked
            && window_host::should_pan_left_while_locked(window_host::LeftPress {
                window_locked: locked,
                canvas_locked: self.core.settings().get("canvasLocked")
                    == Some(&ref_core::settings::Value::Bool(true)),
                tool: self.core.tool(),
                crop_mode: ref_core::modes::is_crop_mode(&self.core),
                editing_text: self.editing.is_some() || self.core.editing_table().is_some(),
                modifiers: e.modifiers.shift || e.modifiers.alt || e.modifiers.control || e.modifiers.platform,
                held: self.held_keys.get(),
                clicks: e.click_count,
                empty_canvas: self.core.empty_canvas_at(pointer.at),
            })
        {
            self.shell_ui.locked_left_pan = true;
            self.dispatch_event(Event::PointerDown(Self::pan_pointer(pointer.at)), window, cx);
        } else {
            self.dispatch_event(Event::PointerDown(pointer), window, cx);
            if keep_edit_for_body && self.editing.is_some() {
                self.sync_editor_selection(cx);
            }
            if e.button == MouseButton::Left {
                item_drag::begin_canvas_press(self, window, cx);
            }
        }
        if was_editing_table && self.core.editing_table().is_none() && self.editing.is_none() {
            self.focus.focus(window, cx);
        }
        if self.sync_cursor(window) {
            cx.notify();
        }
    }
    /// macOS right-drag window move: follow the cursor while Right is held, end the grab otherwise.
    /// Returns true while the grab consumed the event.
    #[cfg(target_os = "macos")]
    fn right_grab_step(&mut self, right_held: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((mouse0, [x, y, w, h])) = self.shell_ui.right_move_grab else { return false };
        if !right_held {
            self.shell_ui.right_move_grab = None;
            return false;
        }
        if let Some(m) = platform::mouse_screen_location() {
            platform::set_window_frame(window, window_host::right_grab_frame(mouse0, [x, y, w, h], m), cx);
        }
        true
    }
    fn mouse_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if self.right_grab_step(e.pressed_button == Some(MouseButton::Right), window, cx) {
            return;
        }
        let pointer = self.pointer_from_move(e);
        self.pointer_at = Some(pointer.at);
        if e.pressed_button.is_none()
            && (self.shell_ui.right_drag_pan || self.shell_ui.locked_left_pan)
        {
            self.shell_ui.right_drag_pan = false;
            self.shell_ui.locked_left_pan = false;
            self.shell_ui.right_down = None;
            self.dispatch_event(Event::PointerUp(Self::pan_pointer(pointer.at)), window, cx);
            if self.sync_cursor(window) {
                cx.notify();
            }
            return;
        }
        if e.pressed_button.is_none() && self.core.gesture_active() {
            let mut up = pointer;
            if let Some(btn) = self.core.active_gesture_button() {
                up.button = btn;
            }
            self.dispatch_event(Event::PointerUp(up), window, cx);
            if self.sync_cursor(window) {
                cx.notify();
            }
            return;
        }
        if self.shell_ui.locked_left_pan || self.shell_ui.right_drag_pan {
            if self.dispatch_event(Event::PointerMove(Self::pan_pointer(pointer.at)), window, cx) {
                cx.stop_propagation();
            }
            if self.sync_cursor(window) {
                cx.notify();
            }
            return;
        }
        // PureRef right-drag moves the window when windowed/unlocked, pans when maximized, and
        // stays still when locked; clicks below `moveWindowThreshold` open the context menu on release.
        let move_threshold = self.move_window_threshold();
        if e.pressed_button == Some(MouseButton::Right)
            && let Some(start) = self.shell_ui.right_down
            && shell::tab_strip::exceeded_move_threshold(
                start,
                [f32::from(e.position.x), f32::from(e.position.y)],
                move_threshold,
            )
        {
            let drag_moves = self.core.drag_moves_window(
                Button::Right, e.modifiers.shift, e.modifiers.alt, e.modifiers.control, e.modifiers.platform,
            );
            match window_host::route_right_drag(
                drag_moves,
                platform::window_is_maximized(window),
                self.core.modes().window_locked,
            ) {
                window_host::RightDragAction::MoveWindow => {
                    self.shell_ui.right_down = None;
                    // macOS performWindowDragWithEvent: ignores a right-button drag: move the frame by hand.
                    #[cfg(target_os = "macos")]
                    if let Some(b) = platform::query_window_bounds(window) {
                        // Grab point = the press point on screen (window origin + window-local press), so the cursor
                        // source for the drag is only NSEvent::mouseLocation and the slop is not lost.
                        let mouse0 = window_host::right_grab_origin([b.x, b.y], start);
                        self.shell_ui.right_move_grab = Some((mouse0, [b.x, b.y, b.width, b.height]));
                        self.right_grab_step(true, window, cx);
                        return;
                    }
                    window.start_window_move();
                    return;
                }
                window_host::RightDragAction::PanCanvas => {
                    self.shell_ui.right_down = None;
                    self.shell_ui.right_drag_pan = true;
                    self.dispatch_event(
                        Event::PointerDown(Self::pan_pointer([f64::from(start[0]), f64::from(start[1])])),
                        window,
                        cx,
                    );
                    if self.dispatch_event(Event::PointerMove(Self::pan_pointer(pointer.at)), window, cx) {
                        cx.stop_propagation();
                    }
                    if self.sync_cursor(window) {
                        cx.notify();
                    }
                    return;
                }
                window_host::RightDragAction::Ignore if drag_moves => {
                    self.shell_ui.right_down = None;
                    return;
                }
                window_host::RightDragAction::Ignore => {}
            }
        }
        if self.dispatch_event(Event::PointerMove(pointer), window, cx) {
            cx.stop_propagation();
        }
        if self.sync_cursor(window) {
            cx.notify();
        }
    }
    fn mouse_up(&mut self, e: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.button == MouseButton::Right {
            self.shell_ui.right_move_grab = None;
        }
        if (e.button == MouseButton::Left && self.shell_ui.locked_left_pan)
            || (e.button == MouseButton::Right && self.shell_ui.right_drag_pan)
        {
            if e.button == MouseButton::Left {
                self.shell_ui.locked_left_pan = false;
            } else {
                self.shell_ui.right_drag_pan = false;
                self.shell_ui.right_down = None;
            }
            let pointer = self.pointer_from_up(e);
            self.pointer_at = Some(pointer.at);
            self.dispatch_event(Event::PointerUp(Self::pan_pointer(pointer.at)), window, cx);
            if self.sync_cursor(window) {
                cx.notify();
            }
            return;
        }
        let move_threshold = self.move_window_threshold();
        let right_click = if e.button == MouseButton::Right {
            self.shell_ui.right_down.take().and_then(|start| {
                let pos = [f32::from(e.position.x), f32::from(e.position.y)];
                (!shell::tab_strip::exceeded_move_threshold(start, pos, move_threshold)).then_some(pos)
            })
        } else {
            None
        };
        let pointer = self.pointer_from_up(e);
        self.pointer_at = Some(pointer.at);
        // The held letter outlives the drag: only its key-up, blur or focus loss clears it.
        self.dispatch_event(Event::PointerUp(pointer), window, cx);
        if self.sync_cursor(window) {
            cx.notify();
        }
        if let Some([x, y]) = right_click {
            self.dispatch_event(
                Event::Ui(
                    ref_core::ui::Panel::ContextMenu,
                    format!("ctx:open:{x:.0},{y:.0}"),
                    ref_core::ui::Value::Click,
                ),
                window,
                cx,
            );
        }
    }
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Letters typed in a text box bubble up here too.
        if !self.focus.is_focused(window) {
            return;
        }
        let mods = event.keystroke.modifiers;
        if event.keystroke.key == "space"
            && !mods.control
            && !mods.alt
            && !mods.platform
            && self.editing.is_none()
            && !self.core.is_capturing_shortcut()
            && !self.core.import_choice_open()
            // The slideshow uses Space to pause or step.
            && self.core.modes().slideshow.is_none()
        {
            self.space = true;
            cx.notify();
            // Space still reaches the core (PureRef Focus image) on the first press; key repeat and a
            // press during a drag only keep the pan modifier.
            if event.is_held || self.core.gesture_active() {
                cx.stop_propagation();
                return;
            }
        }
        // PureRef "Left MB + key": track V/Z/S/C/D while no text box or shortcut capture owns the keyboard.
        if !mods.control && !mods.alt && !mods.platform && self.editing.is_none() && !self.core.is_capturing_shortcut() {
            self.held_keys.key_down(&event.keystroke.key);
        }
        if self.dispatch_event(Event::Key(chord(&event.keystroke)), window, cx) {
            cx.stop_propagation();
        }
    }
    fn key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ch) = self.held_keys.key_up(&event.keystroke.key) {
            self.dispatch_event(Event::HeldKeyUp(ch), window, cx);
            if self.sync_cursor(window) {
                cx.notify();
            }
        }
        if event.keystroke.key == "space" && self.space {
            self.space = false;
            cx.notify();
        }
    }

    /// Whether a floating editor sits on the selection in place of its frame and handles.
    fn frame_covered(&self) -> bool { ref_scene::frame_covered(&self.core) }

    /// `.item-highlight-ring`, `.highlight-chip` and `.comment-pin` around commented items.
    /// `.video-badge`: playback readouts in the corners of videos.
    fn media_badges(&self) -> Vec<AnyElement> {
        if self.bare { return Vec::new(); }
        self.core.media_badges().into_iter().map(|b| {
            let [x, y, w, h] = b.rect.map(|v| v as f32);
            let [height, pad, radius, inset] = theme::VIDEO_BADGE;
            let chip = div().absolute().bottom(px(inset)).h(px(height)).px(px(pad)).rounded(px(radius))
                .bg(col(theme::MEDIA_BADGE_BG)).border_1().border_color(col(theme::LINE))
                .flex().items_center().gap(px(theme::SPACE_6)).whitespace_nowrap();
            let chip = chip.left(px(inset)).text_size(px(theme::TEXT_XS)).text_color(col(theme::INK_STRONG))
                .child(div().size(px(theme::DOT_SIZE)).rounded_full().bg(col(if b.playing { theme::LIVE } else { theme::MUTED })).flex_shrink_0())
                .child(div().min_w(px(theme::MEDIA_STATE_W)).child(b.state))
                .child(div().font_family(theme::FONT_MONO).font_features(ui_view::tabular_nums())
                    .min_w(px(theme::MEDIA_TIME_SPAN_W)).text_right()
                    .text_color(col(theme::MUTED)).child(b.text));
            div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h)).child(chip).into_any_element()
        }).collect()
    }

    fn comment_highlights(&self) -> Vec<AnyElement> {
        if self.bare { return Vec::new(); }
        let shadow = |color: u32, y: f32, blur: f32, spread: f32| BoxShadow {
            color: rgba(color).into(), offset: point(px(0.), px(y)), blur_radius: px(blur), spread_radius: px(spread), inset: false,
        };
        self.core.comment_highlights().into_iter().map(|h| {
            let [x, y, w, height] = h.rect.map(|v| v as f32);
            let halo = (h.color & 0xffff_ff00) | theme::HIGHLIGHT_HALO_ALPHA;
            // CSS box shadows stay outside the box; here they are two outer borders, so the art is not tinted.
            div()
                .absolute()
                .left(px(x - 7.))
                .top(px(y - 7.))
                .w(px(w + 14.))
                .h(px(height + 14.))
                .rounded(px(12.))
                .border(px(5.))
                .border_color(raw_col(halo))
                .child(
                    div().absolute().inset(px(0.)).rounded(px(7.)).border_2().border_color(raw_col(h.color)),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(12.))
                        .left(px(12.))
                        .h(px(24.))
                        .px(px(9.))
                        .rounded_full()
                        .bg(col(theme::HIGHLIGHT_CHIP_BG))
                        .border_1()
                        .border_color(raw_col((h.color & 0xffff_ff00) | (theme::ACCENT_BORDER & 0xff)))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(col(theme::INK_STRONG))
                        .whitespace_nowrap()
                        .child(div().size(px(theme::DOT_SIZE)).rounded_full().bg(raw_col(h.color)).flex_shrink_0())
                        .child(h.label),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(-9.))
                        .right(px(-9.))
                        .size(px(24.))
                        .rounded_full()
                        .bg(raw_col(h.color))
                        .shadow(vec![shadow(theme::HIGHLIGHT_PIN_SHADOW, 4., 12., 0.)])
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .font_features(ui_view::tabular_nums())
                        .text_color(raw_col(theme::AVATAR_INK))
                        .child(h.count.to_string()),
                )
                .into_any_element()
        }).collect()
    }

    /// Board-working ghosts, snap guides and readouts from core presentation data.
    fn drag_overlays(&self) -> Vec<AnyElement> {
        if self.bare { return Vec::new(); }
        // `.angle-hud`: the turning item's angle and the Shift snap hint.
        if let Some(rot) = self.core.rotate_view() {
            let hud = div().flex().items_center().flex_shrink_0().whitespace_nowrap()
                .h(px(theme::CTL_SM)).px(px(theme::SPACE_10)).gap(px(theme::SPACE_8))
                .rounded(px(theme::R_SM)).bg(col(theme::DRAG_HUD_BG))
                .border_1().border_color(col(theme::ACCENT_BORDER)).shadow(ui_view::shadows(&theme::SHADOW_POPOVER))
                .text_size(px(theme::TEXT_XS))
                .child(
                    div().min_w(px(theme::ROTATE_HUD_ANGLE_W)).flex().justify_end()
                        .font_family(theme::FONT_MONO).font_weight(FontWeight::SEMIBOLD)
                        .text_color(col(theme::ACCENT)).child(rot.angle),
                )
                .child(div().text_color(col(theme::MUTED)).child(rot.hint));
            return vec![div().absolute().left(px(rot.hud[0] as f32)).top(px(rot.hud[1] as f32))
                .w_0().flex().justify_center().child(hud).into_any_element()];
        }
        if let Some(hud) = self.core.hud_view() {
            let pill = div().flex().items_center().flex_shrink_0().whitespace_nowrap()
                .h(px(theme::CTL_SM)).px(px(theme::SPACE_10)).gap(px(theme::SPACE_8))
                .rounded(px(theme::R_SM)).bg(col(theme::DRAG_HUD_BG))
                .border_1().border_color(col(theme::ACCENT_BORDER)).shadow(ui_view::shadows(&theme::SHADOW_POPOVER))
                .font_family(theme::FONT_MONO).font_features(ui_view::tabular_nums())
                .text_size(px(theme::TEXT_XS)).font_weight(FontWeight::MEDIUM)
                .text_color(col(theme::INK_STRONG))
                .when_some(hud.swatch, |d, [r, g, b]| {
                    let swatch_rgba = (u32::from(r) << 24) | (u32::from(g) << 16) | (u32::from(b) << 8) | 0xff;
                    d.child(
                        div().size(px(12.)).rounded(px(3.)).flex_shrink_0()
                            .bg(raw_col(swatch_rgba))
                            .border_1().border_color(col(theme::LINE)),
                    )
                })
                .child(hud.text);
            return vec![div().absolute().left(px(hud.at[0] as f32)).top(px(hud.at[1] as f32))
                .w_0().flex().justify_center().child(pill).into_any_element()];
        }
        let Some(view) = self.core.drag_view() else { return Vec::new() };
        let mut out = Vec::new();
        // `.drag-active`: the moving artwork carries a gold ring in place of its handles.
        let [ax, ay, aw, ah] = view.active.map(|v| v as f32);
        let ring = theme::DRAG_ACTIVE_RING;
        out.push(div().absolute().left(px(ax - ring)).top(px(ay - ring)).w(px(aw + ring * 2.)).h(px(ah + ring * 2.))
            .rounded(px(theme::DRAG_GHOST_RADIUS)).border(px(ring)).border_color(col(theme::ACCENT)).into_any_element());
        for [x, y, w, h] in view.ghosts {
            out.push(ui_custom::dashed_box(theme::DRAG_GHOST_RADIUS, 1., theme::DRAG_GHOST_LINE, theme::DRAG_GHOST_BG)
                .absolute().left(px(x as f32)).top(px(y as f32)).w(px(w as f32)).h(px(h as f32))
                .into_any_element());
        }
        if let Some([x, y]) = view.guides {
            out.push(div().absolute().left(px(x as f32)).top(px(theme::DRAG_GUIDE_INSET_Y))
                .bottom(px(theme::DRAG_GUIDE_INSET_Y)).w(px(theme::DRAG_GUIDE_WIDTH))
                .bg(col(theme::DRAG_GUIDE)).into_any_element());
            out.push(div().absolute().top(px(y as f32)).left(px(theme::DRAG_GUIDE_INSET_X))
                .right(px(theme::DRAG_GUIDE_INSET_X)).h(px(theme::DRAG_GUIDE_WIDTH))
                .bg(col(theme::DRAG_GUIDE)).into_any_element());
        }
        let camera = self.core.shown_camera();
        for seg in view.align_guides {
            let a = camera.to_screen(seg.from);
            let b = camera.to_screen(seg.to);
            let left = a[0].min(b[0]) as f32;
            let top = a[1].min(b[1]) as f32;
            let w = (a[0] - b[0]).abs() as f32;
            let h = (a[1] - b[1]).abs() as f32;
            if w <= h {
                out.push(div().absolute().left(px(left)).top(px(top))
                    .w(px(theme::DRAG_GUIDE_WIDTH)).h(px(h.max(theme::DRAG_GUIDE_WIDTH)))
                    .bg(col(theme::DRAG_GUIDE)).into_any_element());
            } else {
                out.push(div().absolute().left(px(left)).top(px(top))
                    .w(px(w.max(theme::DRAG_GUIDE_WIDTH))).h(px(theme::DRAG_GUIDE_WIDTH))
                    .bg(col(theme::DRAG_GUIDE)).into_any_element());
            }
        }
        let hud = div().flex().items_center().flex_shrink_0().whitespace_nowrap()
            .h(px(theme::CTL_SM)).px(px(theme::SPACE_10)).gap(px(theme::SPACE_8))
            .rounded(px(theme::R_SM)).bg(col(theme::DRAG_HUD_BG))
            .border_1().border_color(col(theme::ACCENT_BORDER)).shadow(ui_view::shadows(&theme::SHADOW_POPOVER))
            .font_family(theme::FONT_MONO).text_size(px(theme::TEXT_XS)).font_weight(FontWeight::MEDIUM)
            .text_color(col(theme::INK_STRONG))
            .child(div().text_color(col(theme::MUTED)).child(ref_core::drag_view::X_LABEL))
            .child(div().min_w(px(theme::DRAG_COORD_W)).text_right().child(view.x.to_string()))
            .child(div().text_color(col(theme::MUTED)).child(ref_core::drag_view::Y_LABEL))
            .child(div().min_w(px(theme::DRAG_COORD_W)).text_right().child(view.y.to_string()))
            .when_some(view.snap_label, |d, label| d.child(div().text_color(col(theme::ACCENT))
                .font_weight(FontWeight::SEMIBOLD).child(label)));
        out.push(div().absolute().left(px(view.hud[0] as f32)).top(px(view.hud[1] as f32))
            .w_0().flex().justify_center().child(hud).into_any_element());
        if let Some(label) = self.core.snap_pill() {
            out.push(div().absolute().right(px(theme::SPACE_14)).bottom(px(theme::DRAG_PILL_BOTTOM))
                .h(px(theme::SPACE_24)).px(px(theme::SPACE_9)).rounded(px(theme::R_SM))
                .bg(col(theme::DRAG_PILL_BG)).border_1().border_color(col(theme::LINE_SOFT))
                .text_color(col(theme::MUTED)).text_size(px(theme::TEXT_XS))
                .opacity(theme::QUIET_PILL_OPACITY).flex().items_center().gap(px(theme::SPACE_6))
                .child(svg().path("snap-grid.svg").size(px(theme::ICO_XS)).text_color(col(theme::MUTED)))
                .child(label).into_any_element());
        }
        out
    }

    /// Live collaborator selection frames and marquee rectangles with peer name chips.
    fn peer_selections(&self) -> Vec<AnyElement> {
        if self.bare { return Vec::new(); }
        self.core.peer_selections().into_iter().map(|sel| {
            let [x, y, w, h] = sel.rect.map(|v| v as f32);
            let fill = (sel.color & 0xffff_ff00) | theme::PEER_MARQUEE_ALPHA;
            let tag = (!sel.name.is_empty()).then(|| {
                div()
                    .absolute()
                    .left_0()
                    .top(px(-theme::PEER_SEL_TAG_TOP))
                    .px(px(theme::PEER_TAG_PAD_X))
                    .py(px(theme::PEER_TAG_PAD_Y))
                    .rounded(px(theme::PEER_TAG_RADIUS))
                    .bg(col(sel.color))
                    .text_size(px(theme::PEER_TAG_TEXT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(col(theme::PEER_TAG_INK))
                    .max_w(px(theme::PEER_TAG_MAX_W))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .shadow(vec![BoxShadow {
                        color: rgba(theme::PEER_TAG_SHADOW).into(),
                        offset: point(px(0.), px(theme::SPACE_3)),
                        blur_radius: px(theme::SPACE_10),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .child(sel.name)
            });
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .rounded(px(theme::PEER_SEL_RADIUS))
                .border(px(if sel.marquee { theme::BORDER_W } else { theme::PEER_SEL_BORDER_W }))
                .border_color(col(sel.color))
                .when(sel.marquee, |d| d.bg(col(fill)))
                .children(tag)
                .into_any_element()
        }).collect()
    }

    /// `.peer-cursor`: a peer-coloured arrow with the peer's name in a tag below it.
    fn peer_cursors(&self) -> Vec<AnyElement> {
        if self.bare { return Vec::new(); }
        let hex = |c: u32| format!("#{:06x}", c >> 8);
        let edge = if is_light_theme() { theme::LIGHT_PEER_CURSOR_EDGE } else { theme::PEER_CURSOR_EDGE };
        self.core.peer_cursors().into_iter().map(|peer| {
            let arrow = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 18 18" width="30" height="30"><path d="M2 2 L15 7.5 L9.5 9.8 L7 15.5 Z" fill="{}" stroke="{}" stroke-width="1.2"/></svg>"#,
                hex(peer.color), hex(edge),
            );
            let image = Arc::new(gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Svg, arrow.into_bytes()));
            div()
                .absolute()
                .left(px(peer.at[0] as f32))
                .top(px(peer.at[1] as f32))
                .when(peer.receded, |d| d.opacity(theme::PEER_CURSOR_RECEDED_OPACITY))
                .flex()
                .items_start()
                .child(img(image).size(px(theme::PEER_CURSOR_SIZE)).flex_shrink_0())
                .child(
                    div()
                        .mt(px(theme::PEER_TAG_OFFSET_Y))
                        .ml(px(-theme::PEER_TAG_OFFSET_X))
                        .px(px(theme::PEER_TAG_PAD_X))
                        .py(px(theme::PEER_TAG_PAD_Y))
                        .rounded(px(theme::PEER_TAG_RADIUS))
                        .bg(col(peer.color))
                        .text_size(px(theme::PEER_TAG_TEXT))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(raw_col(theme::PEER_TAG_INK))
                        .max_w(px(theme::PEER_TAG_MAX_W))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .shadow(vec![BoxShadow {
                            color: rgba(theme::PEER_TAG_SHADOW).into(), offset: point(px(0.), px(theme::SPACE_3)), blur_radius: px(theme::SPACE_10), spread_radius: px(0.), inset: false,
                        }])
                        .child(peer.name),
                )
                .into_any_element()
        }).collect()
    }

    fn canvas_selection_overlays(&self, window_active: bool) -> Vec<AnyElement> {
        // A slide shows the art alone (`14-slideshow.html`).
        if self.bare || self.gallery || self.core.modes().slideshow.is_some() {
            return Vec::new();
        }
        let Some(board) = self.core.board() else {
            return Vec::new();
        };
        let cam = self.core.shown_camera();
        let mut out = Vec::new();
        for (at, label) in self.core.selection_gaps() {
            out.push(div().absolute().left(px(at[0] - theme::SPACE_22)).top(px(at[1] - theme::GAP_BADGE_H / 2.))
                .min_w(px(theme::GAP_BADGE_MIN_W)).h(px(theme::GAP_BADGE_H)).px(px(theme::SPACE_6)).rounded(px(theme::R_CHIP))
                .bg(col(theme::BADGE_OVERLAY_BG)).border_1().border_color(col(theme::ACCENT_BORDER))
                .flex().items_center().justify_center().whitespace_nowrap()
                .text_color(col(theme::ACCENT)).font_family(theme::FONT_MONO)
                .text_size(px(theme::TYPE_BADGE.size)).child(label).into_any_element());
        }
        if let Some(edit) = &self.editing {
            if let Some(item) = board.get(&edit.id) {
                let shown = ref_core::text::on_screen(item, cam.zoom);
                let mut rects = self.core.text_selection_rects(&shown);
                if window_active && (edit.last_activity.elapsed().as_millis() / 530) % 2 == 1 {
                    rects.retain(|(_, caret)| !caret);
                }
                let angle = ref_core::text::screen_angle(&shown, &cam) as f32;
                // The caret is drawn from its own shape: run colour, ascent+descent tall, leaning with the run.
                let shape = rects.iter().any(|(_, caret)| *caret).then(|| self.core.edit_caret_shape()).flatten();
                rects.retain(|(_, caret)| !caret);
                let caret_fill = shape.as_ref()
                    .and_then(|c| ref_core::color::parse_hex_alpha(&c.color))
                    .map_or_else(|| col(theme::INK), |(rgb, _)| col(ref_core::color::rgb_u32(rgb)));
                if angle == 0. && shape.as_ref().is_none_or(|c| c.slant == 0.) {
                    for (rect, _) in &rects {
                        out.push(div().absolute().left(px(rect[0])).top(px(rect[1])).w(px(rect[2])).h(px(rect[3]))
                            .bg(col(theme::ACCENT_SOFT)).into_any_element());
                    }
                    if let Some(c) = &shape {
                        let r = c.rect;
                        out.push(div().absolute().left(px(r[0] as f32)).top(px(r[1] as f32)).w(px(r[2] as f32)).h(px(r[3] as f32))
                            .bg(caret_fill).into_any_element());
                    }
                } else {
                    // Rotated item and/or italic caret: each upright rect turns by `angle` about its own
                    // centre; the caret first leans by its slant about the baseline.
                    let (sa, ca) = angle.sin_cos();
                    let caret = shape.map(|c| (c.rect.map(|v| v as f32), c.baseline as f32, (c.slant as f32).tan()));
                    out.push(canvas(|_, _, _| {}, move |bounds, _, window, _| {
                        let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                        let mut paint = |r: [f32; 4], baseline: f32, lean: f32, fill: Rgba| {
                            let (cx, cy) = (ox + r[0] + r[2] / 2., oy + r[1] + r[3] / 2.);
                            let (hw, hh) = (r[2] / 2., r[3] / 2.);
                            let dy = baseline - hh;
                            let corner = |dx: f32, dy0: f32| {
                                let dx = dx - lean * (dy0 - dy);
                                point(px(cx + dx * ca - dy0 * sa), px(cy + dx * sa + dy0 * ca))
                            };
                            let mut pb = PathBuilder::fill();
                            pb.move_to(corner(-hw, -hh));
                            pb.line_to(corner(hw, -hh));
                            pb.line_to(corner(hw, hh));
                            pb.line_to(corner(-hw, hh));
                            pb.close();
                            if let Ok(path) = pb.build() {
                                window.paint_path(path, fill);
                            }
                        };
                        for (r, _) in &rects {
                            paint(*r, 0., 0., col(theme::ACCENT_SOFT));
                        }
                        if let Some((r, baseline, lean)) = caret {
                            paint(r, baseline, lean, caret_fill);
                        }
                    }).absolute().inset_0().into_any_element());
                }
            }
        }
        if self.core.cropping() {
            if let Some(item) = self.core.selection().first().and_then(|id| board.get(id)) {
                let [[x, y, w, h], [left, top, cw, ch]] =
                    ref_core::transform::crop_screen_rects(item, cam);
                let (l, t) = ((left - x).max(0.), (top - y).max(0.));
                let mut stage = div().absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h));
                for rect in [[0., 0., w, t], [0., t + ch, w, (h - t - ch).max(0.)], [0., t, l, ch], [l + cw, t, (w - l - cw).max(0.), ch]] {
                    stage = stage.child(div().absolute().left(px(rect[0])).top(px(rect[1])).w(px(rect[2])).h(px(rect[3])).bg(col(theme::CROP_DIM)));
                }
                let mut crop = div().absolute().left(px(l)).top(px(t)).w(px(cw)).h(px(ch)).border_1().border_color(col(theme::ACCENT));
                for f in [1. / 3., 2. / 3.] {
                    crop = crop.child(div().absolute().left(px(cw * f)).top_0().w(px(theme::SPACE_1)).h_full().bg(col(theme::CROP_THIRDS)))
                        .child(div().absolute().top(px(ch * f)).left_0().h(px(theme::SPACE_1)).w_full().bg(col(theme::CROP_THIRDS)));
                }
                for (hx, hy) in [(0., 0.), (cw, 0.), (cw, ch), (0., ch)] {
                    let dx = if hx == 0. { 0. } else { -theme::CROP_CORNER };
                    let dy = if hy == 0. { 0. } else { -theme::CROP_CORNER };
                    crop = crop.child(div().absolute().left(px(hx + dx)).top(px(hy)).w(px(theme::CROP_CORNER)).h(px(theme::CROP_LINE)).bg(col(theme::ACCENT)))
                        .child(div().absolute().left(px(hx)).top(px(hy + dy)).w(px(theme::CROP_LINE)).h(px(theme::CROP_CORNER)).bg(col(theme::ACCENT)));
                }
                for (ex, ey, ew, eh) in [(cw / 2. - theme::CROP_EDGE / 2., 0., theme::CROP_EDGE, theme::CROP_LINE),
                    (cw / 2. - theme::CROP_EDGE / 2., ch, theme::CROP_EDGE, theme::CROP_LINE),
                    (0., ch / 2. - theme::CROP_EDGE / 2., theme::CROP_LINE, theme::CROP_EDGE),
                    (cw, ch / 2. - theme::CROP_EDGE / 2., theme::CROP_LINE, theme::CROP_EDGE)] {
                    crop = crop.child(div().absolute().left(px(ex)).top(px(ey)).w(px(ew)).h(px(eh)).bg(col(theme::ACCENT)));
                }
                stage = stage.child(crop).child(div().absolute().left(px(l)).top(px(t + ch + theme::SPACE_12)).w(px(cw)).flex().justify_center()
                    .child(div().min_w(px(theme::CROP_BADGE_MIN_W)).px(px(theme::SPACE_8)).h(px(theme::SPACE_24)).rounded(px(theme::R_CHIP))
                        .bg(col(theme::BADGE_OVERLAY_BG)).flex().items_center().justify_center().whitespace_nowrap()
                        .text_color(col(theme::ACCENT)).font_family(theme::FONT_MONO).text_size(px(theme::TYPE_BADGE.size)).child(self.core.crop_badge(item))));
                out.push(stage.into_any_element());
            }
            return out;
        }
        for item in board.items() {
            if let Some((sbox, caption)) = ref_core::select::media_caption(item, &cam) {
                out.push(
                    div()
                        .absolute()
                        .left(px(sbox[0] as f32))
                        .top(px(sbox[1] as f32 + sbox[3] as f32 + theme::SPACE_9))
                        .w(px(sbox[2] as f32))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .max_w_full()
                                .text_size(px(11.5))
                                .text_color(col(theme::MUTED))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(caption),
                        )
                        .into_any_element(),
                );
            }
        }
        if self.editing.is_none()
            && !self.frame_covered()
            && let [selected_id] = self.core.selection()
            && let Some(item) = board.get(selected_id)
        {
            let item = &*ref_core::text::on_screen(item, cam.zoom);
            let ov = ref_core::select::overlay(item, &cam, self.core.source_size(item));
            if let Some(dims) = ov.dimensions {
                out.push(
                    div()
                        .absolute()
                        .left(px(ov.screen_box[0] as f32))
                        .top(px(ov.screen_box[1] as f32))
                        .w(px(ov.screen_box[2] as f32))
                        .h(px(ov.screen_box[3] as f32))
                        .child(
                            div()
                                .absolute()
                                .right(px(theme::SPACE_10))
                                .bottom(px(theme::SPACE_10))
                                .min_w(px(theme::SEL_DIMS_MIN_W))
                                .h(px(theme::SPACE_22))
                                .px(px(theme::SPACE_8))
                                .rounded(px(theme::R_CHIP))
                                .bg(col(theme::BADGE_OVERLAY_BG))
                                .border_1()
                                .border_color(col(theme::ACCENT_BORDER))
                                .font_family(theme::FONT_MONO)
                                .text_size(px(theme::TYPE_BADGE.size))
                                .font_weight(FontWeight(theme::TYPE_BADGE.weight as f32))
                                .text_color(col(theme::ACCENT))
                                .flex()
                                .items_center()
                                .justify_center()
                                .whitespace_nowrap()
                                .child(dims),
                        )
                        .into_any_element(),
                );
            }
        }
        out
    }

    fn ui_state(&self) -> action::State {
        self.core.ui_state(false, self.editing.is_some())
    }

    /// Read one straight-alpha RGBA pixel of a media blob at normalized UV computed by core.
    fn sample_asset_pixel(&self, asset: &str, uv: [f64; 2]) -> Option<[u8; 4]> {
        let board_id = self.core.board_id();
        let path = ref_canvas::assets::find_blob(&self.library_root().join("boards"), board_id, board_id, asset)
            .or_else(|| ref_core::linked_images::import::source_path(&self.core, asset).map(std::path::Path::to_path_buf))?;
        ref_canvas::sample_pixel(&path, uv)
    }

    fn capture_region(&mut self, window: &Window, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicBool, Ordering};

        static CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(false);
        struct CaptureLease;
        impl Drop for CaptureLease {
            fn drop(&mut self) { CAPTURE_ACTIVE.store(false, Ordering::Release); }
        }

        if CAPTURE_ACTIVE.swap(true, Ordering::AcqRel) {
            return;
        }
        let lease = CaptureLease;
        let owner = window.window_handle();
        let hidden = match platform::hide_all_for_capture(window, cx) {
            Ok(hidden) => hidden,
            Err(error) => {
                self.set_error(error, cx);
                return;
            }
        };
        let (tx, rx) = async_channel::bounded(1);
        let spawned = std::thread::Builder::new().name("miref-capture".into()).spawn(move || {
            let _ = tx.try_send(platform::capture_screen_region());
        });
        // App-scoped cleanup also runs if the owning board window closes during the capture.
        cx.spawn(async move |this, cx| {
            let outcome = match spawned {
                Ok(_) => rx.recv().await.unwrap_or_else(|_| {
                    Err(ref_core::i18n::tr("Screen capture failed.").into_owned())
                }),
                Err(err) => Err(ref_core::i18n::trf(
                    "Could not start screen capture: {error}", &[("error", &err.to_string())],
                )),
            };
            cx.update(|cx| {
                platform::restore_all_after_capture(cx, hidden);
                drop(lease);
                let _ = owner.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |studio, cx| {
                        studio.dispatch_event(Event::CapturedRegion(outcome), window, cx);
                    });
                });
            });
        }).detach();
    }

    /// Dispatch `Event::ExecuteOpen(source)` and return the structured outcome for `open_routing`.
    fn dispatch_open_source(
        &mut self,
        source: ref_core::OpenSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> open_routing::OpenDispatchOutcome {
        let _ = self.dispatch_event(Event::ExecuteOpen(source), window, cx);
        open_routing::OpenDispatchOutcome {
            board_id: self.core.board_id().map(str::to_owned),
            importing_board: self.importing_board.clone(),
            waiting_for_access: self.core.waiting_for_access(),
            share_panel_open: self.core.panel(ref_core::ui::Panel::Share).is_some(),
            auth_requested: self.last_dispatch_auth_requested,
            error: self.last_dispatch_error.clone(),
        }
    }

    fn dispatch_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.session.is_closed() { return false; }
        self.last_dispatch_error = None;
        self.last_dispatch_auth_requested = false;
        let presented = self.mounted == Some(window.window_handle());
        let tab_action = match &event {
            Event::Run(action) => Some(*action),
            Event::Ui(ref_core::ui::Panel::MainMenu, id, ref_core::ui::Value::Click) => {
                ref_core::panels::menu::action_for_id(id)
            }
            _ => None,
        };
        if let Some(action) = tab_action.filter(|action| window_host::is_tab_action(*action)) {
            if presented && self.tabs_enabled()
                && !self.core.is_capturing_shortcut()
                && action::enabled_for(action, &self.ui_state(), self.core.capabilities())
            {
                if let Event::Ui(..) = event {
                    // Let the existing hamburger menu close its popover before switching tabs.
                    let state = self.ui_state();
                    let _ = self.core.dispatch(event, &state);
                }
                window_host::dispatch_tab_action(self.tab, action, cx);
                cx.notify();
                return true;
            }
            return false;
        }
        let shared_auth = match &event {
            Event::Auth(ref_core::auth::In::Status { user, client_id }) => Some(workspace::config::AuthChange {
                user: user.clone(), client_id: client_id.clone(),
            }),
            _ => None,
        };
        if let Event::MediaProgress { id, playing, time, .. } = &event {
            if !presented || !self.canvas_visible { return false; }
            if let Some(media) = self.media_intent.get_mut(id) {
                media.playing = *playing;
                media.time = *time;
                media.seek = None;
            }
        }
        if let Event::AvatarCached { path: Some(ref p), .. } = event {
            self.avatar_cache.remove(p);
        }
        if matches!(event, Event::Wheel(_) | Event::Pinch { .. }) { ref_canvas::timing::frame::interval("h.nav_gap", &NAV_GAP); }
        let _span = ref_canvas::timing::frame::span("h.dispatch");
        if matches!(&event, Event::Ui(ref_core::ui::Panel::Selection, id, _) if id == "sel:done") {
            self.finish_edit(window, cx);
        }
        let state = match &event {
            Event::Wheel(_) | Event::Pinch { .. } | Event::PointerMove(_) | Event::PointerHold(_) => {
                action::State { editing_text: self.editing.is_some(), ..Default::default() }
            }
            _ => self.ui_state(),
        };
        let mode_before = self.mode_key();
        let board_was_visible = self.core.board_visible();
        let waiting_before = self.core.waiting_for_access();
        let budget_before = self.core.texture_budget_bytes();
        let appearance_before = (
            self.core.is_light_theme(),
            self.core.accent_palette(),
            ref_core::theme::current_preset(&self.core),
        );
        let app_opacity_before = ref_core::theme::app_opacity(&self.core);
        let chrome_before = (self.core.chrome_pinned(), self.titlebar_visibility());
        let dialog_before = self.core.active_dialog();
        let was_overlay = self.core.modes().overlay;
        let selected_before: Vec<String> = self.core.selection().to_vec();
        let editing_table_before = self.core.editing_table().map(str::to_owned);
        let editing_before = self.editing.is_some();
        let text_selection_before = self.core.text_selection();
        let sync_selection_event = matches!(&event, Event::PointerDown(_) | Event::PointerMove(_) | Event::TextKey(_));
        let lan_open_before = self.core.panel(ref_core::ui::Panel::Lan).is_some();
        let was_import_finish_err = matches!(&event, Event::ImportFinish { result: Err(_), .. });
        let was_auth_terminal = matches!(
            &event,
            Event::Auth(ref_core::auth::In::Failed(_) | ref_core::auth::In::Status { user: None, .. })
        );
        let kept_waiting_in_background = waiting_before
            && matches!(
                &event,
                Event::Ui(ref_core::ui::Panel::Share, id, ref_core::ui::Value::Click)
                    if matches!(id.as_str(), "share" | "share:done" | "share:keep-waiting")
            );
        if matches!(event, Event::ImportFinish { .. }) {
            self.importing_board = None;
        }
        let activate_on_open_intent = should_activate_on_open_intent(
            matches!(&event, Event::Drop(payload) if !payload.from_paste),
            platform::focus_on_drop(window),
        );
        let edit_on_release = matches!(event, Event::PointerUp(_));
        let effects = self.core.dispatch(event, &state);
        if self.player_focus.is_focused(window) && self.core.active_media().is_none() {
            self.focus.focus(window, cx);
        }
        // Before any effect: the lead must not upload a board this tab just opened.
        self.services.set_board(self.core.board_id());
        let core = &self.session.core;
        self.shell_ui.open_local_popovers.retain(|_, p| core.panel(*p).is_some());
        let dialog_after = self.core.active_dialog();
        let pinned_after = self.core.chrome_pinned();
        if pinned_after || (chrome_before.0 && !pinned_after) {
            self.left_panel_hold = false;
            self.right_panel_hold = false;
        } else if dialog_after != dialog_before {
            self.left_panel_hold = dialog_after == Some(ref_core::ui::Panel::Layers);
            self.right_panel_hold = matches!(
                dialog_after,
                Some(ref_core::ui::Panel::Properties | ref_core::ui::Panel::Comments)
            );
        }
        DesktopWorkspace::catalog_changed(self.tab, cx);
        if let Some(auth) = shared_auth {
            open_routing::note_shared_auth(auth.clone(), cx);
            DesktopWorkspace::auth_changed(self.tab, auth, cx);
        }
        if !lan_open_before && self.core.panel(ref_core::ui::Panel::Lan).is_some() {
            self.services.check_lan_firewall();
        }
        if effects.is_empty() {
            return false;
        }
        if effects.iter().all(|e| matches!(e, Effect::Net(ref_core::net::Out::Presence { .. }))) {
            for effect in effects {
                if let Effect::Net(out) = effect {
                    self.services.run_net(out);
                }
            }
            return false;
        }
        // Reject a duplicate board before running net effects or rebinding so a second tab can
        // never claim sync ownership or paint pixels for a board already live elsewhere.
        if effects.iter().any(|e| matches!(e, Effect::BoardChanged)) && !self.record_board_identity(cx) {
            self.session.cancel_external_pur_open();
            if presented {
                self.finish_edit(window, cx);
                self.clear_board_thumbnails(window, cx);
            }
            self.scene.marquee = None;
            self.scene.forget_extent();
            cx.notify();
            return true;
        }
        // A zoom or pan changes nothing to send; skip the sync and keeper checks on every wheel step.
        let view_only = self.core.last_event_view_only();
        if !view_only {
            self.send_edits(cx);
        }
        let mut need_view = false;
        let mut board_changed = false;
        let mut title_changed = false;
        let mut changed_ids: Vec<String> = Vec::new();
        if editing_table_before.as_deref() != self.core.editing_table() {
            if let Some(prev) = editing_table_before {
                changed_ids.push(prev);
            }
            if let Some(next) = self.core.editing_table()
                && !changed_ids.iter().any(|id| id == next)
            {
                changed_ids.push(next.to_owned());
            }
        }
        let mut pending_edit: Option<String> = None;
        let mut pending_end_edit = false;
        let mut pending_focus: Option<Option<String>> = None;
        let mut pending_pixel: Option<[u8; 4]> = None;
        let mut pending_paste = false;
        let mut pending_retry_startup = false;
        let mut pending_list_app_windows = false;
        let mut pending_media = Vec::new();
        let mut pending_open_intents: Vec<ref_core::OpenIntent> = Vec::new();
        let mut pending_log: Option<String> = None;
        let mut pending_events: Vec<Event> = Vec::new();
        let mut cancelled_import = false;
        log_sink::record_effects(&effects);
        let mut need_all = self.mode_key() != mode_before;
        for effect in effects {
            match effect {
                Effect::Perform(Action::EditText) => {
                    if let Some(id) = self.core.selection().first().cloned() {
                        pending_edit = Some(id);
                    }
                }
                Effect::Perform(Action::Maximize) => {
                    if presented {
                        // `lockWindowMaximized` must not block un-maximizing via Action::Maximize;
                        // only an explicit `Action::LockWindow` blocks maximize/restore.
                        if !self.core.modes().window_locked && platform::window_locked(window) {
                            platform::set_window_locked(window, false);
                        }
                        platform::toggle_maximize_window(window, cx);
                        self.sync_window_lock(window);
                    }
                }
                Effect::Perform(Action::Minimize) => {
                    if presented {
                        platform::minimize_window(window);
                    }
                }
                Effect::Perform(Action::LockWindow) => {
                    if presented {
                        self.sync_window_lock(window);
                    }
                    need_view = true;
                }
                Effect::Perform(Action::RenameBoard) => {
                    if presented {
                        ui_view::begin_title_rename(self, window, cx);
                    }
                    need_view = true;
                }
                Effect::Perform(Action::NewWindow) => {
                    let origin = presented.then(|| window.window_handle());
                    cx.defer(move |cx| window_host::open_new_window(origin, cx));
                }
                Effect::Perform(Action::ResizeToSelection) => {
                    if presented && self.resize_window_to_selection(window, cx) {
                        need_view = true;
                    }
                }
                Effect::Perform(Action::CloseTab) => {
                    if self.tabs_enabled() {
                        window_host::dispatch_tab_action(self.tab, Action::CloseTab, cx);
                    } else {
                        window.remove_window();
                    }
                }
                Effect::Perform(_) => {}
                Effect::PickPixel { asset, uv } => pending_pixel = self.sample_asset_pixel(&asset, uv),
                Effect::PickScreenColor { request } => {
                    #[cfg(any(target_os = "macos", target_os = "linux"))]
                    {
                        #[cfg(target_os = "macos")]
                        let rx = {
                            let (tx, rx) = async_channel::bounded::<Result<Option<[u8; 4]>, ()>>(1);
                            platform::pick_screen_color(move |rgba| { let _ = tx.try_send(Ok(rgba)); });
                            rx
                        };
                        #[cfg(target_os = "linux")]
                        let rx = platform::pick_screen_color();
                        let stamp = self.session.stamp();
                        let tab = self.tab;
                        // A picker can finish after the canvas was rebound or the tab moved.
                        cx.spawn(async move |this, cx| {
                            let result = rx.recv().await.ok().and_then(Result::ok);
                            cx.update(|cx| {
                                let status = Self::update_at_owner(tab, &this, cx, |studio, window, cx| {
                                    if studio.session.matches_stamp(stamp) {
                                        studio.dispatch_event(screen_color_event(request, result), window, cx);
                                    }
                                });
                                if matches!(status, OwnerUpdate::Retry) {
                                    let _ = this.update(cx, |studio, cx| {
                                        let effects = finish_screen_color_without_window(&mut studio.session, stamp, request, result);
                                        studio.run_presentation_effects(effects);
                                        cx.notify();
                                    });
                                }
                            });
                        }).detach();
                    }
                    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                    pending_events.push(Event::ScreenColorUnavailable { request });
                }
                Effect::Window { level, transparent, click_through, opacity } => {
                    if presented {
                        let mut restore_parent_after_flags = false;
                        let mut hide_parent_after_flags = false;
                        let mut focus_child_after_flags = false;
                        if !transparent {
                            window_host::remember_app_opacity(opacity);
                            if ref_core::theme::app_opacity(&self.core) != app_opacity_before {
                                let tab = self.tab;
                                cx.defer(move |cx| window_host::broadcast_app_opacity(tab, opacity, cx));
                            }
                        } else if overlay_windows::has_session(self.tab) {
                            overlay_windows::update_session_flags(self.tab, level, click_through, opacity, cx);
                            let policy = overlay_windows::overlay_focus_policy(click_through);
                            if !policy.hide_parent && std::mem::take(&mut self.overlay_parent_hidden) {
                                restore_parent_after_flags = true;
                            } else if policy.hide_parent && !self.overlay_parent_hidden {
                                hide_parent_after_flags = true;
                                focus_child_after_flags = policy.focus_first_child;
                            }
                        }
                        platform::set_window_flags(window, level, transparent, click_through, opacity);
                        platform::set_click_through_hotkey_for_window(window, click_through);
                        if restore_parent_after_flags {
                            platform::restore_from_overlay(window, false);
                        } else if hide_parent_after_flags {
                            self.overlay_parent_hidden = platform::hide_for_overlay(window);
                            if focus_child_after_flags {
                                overlay_windows::focus_first_child(self.tab, cx);
                            }
                        }
                        self.show_platform_notice();
                    }
                    need_all = true;
                }
                Effect::ListAppWindows => pending_list_app_windows = true,
                Effect::ReleaseImageCache => {
                    self.avatar_cache.clear();
                    if let Some(renderer) = self.renderer() { renderer.release_images(); }
                }
                Effect::DragWindow => {
                    if presented
                        && !self.core.modes().window_locked
                        && !platform::window_is_maximized(window)
                    {
                        window.start_window_move();
                    }
                }
                Effect::Media { id, playing, time, seek, looping, muted, volume, speed } => {
                    pending_media.push((id, ref_canvas::Media {
                        id: String::new(), playing, time, seek, looping, muted, volume, speed,
                    }));
                }
                Effect::Fetch { url, purpose } => {
                    let board = self.core.board_id().map(str::to_owned);
                    let optimize = ref_core::library::AutoOptimize::from_core(&self.core)
                        .filter(|_| ref_core::media::fetch_imports_media(&purpose));
                    self.services.fetch(url, purpose, board, optimize);
                }
                Effect::RenderPng { name, rect, scale, items } => {
                    let Some(frame) = self.png_frame(rect, scale, &items, false) else {
                        self.set_error(ref_core::i18n::tr("Invalid PNG export bounds or scale").into_owned(), cx);
                        continue;
                    };
                    if let Some(renderer) = self.renderer() {
                        self.services.render_png(renderer, name, frame, window, cx);
                    } else { self.set_error(ref_core::i18n::tr("Canvas renderer is unavailable").into_owned(), cx); }
                }
                Effect::CopyRich { text, render } => {
                    // Desktop rasterizes with the same GPU path as Export selection as PNG; a failed
                    // render falls back to the private items payload.
                    let frame = render
                        .as_ref()
                        .and_then(|request| self.png_frame(request.rect, request.scale, &request.items, true));
                    match (frame, self.renderer()) {
                        (Some(frame), Some(renderer)) => self.services.copy_rich(renderer, text, frame, window, cx),
                        _ => self.services.copy_rich_text(text, cx),
                    }
                }
                Effect::SaveFiles { folder, files } => self.services.save_files(folder, files, window, cx),
                // Non-interactive runs stay offline and deterministic.
                Effect::CheckUpdates if !background_checks_allowed(self.bare, self.gallery, std::env::var_os("MIREF_SCREEN").is_some()) => {}
                Effect::CheckUpdates => self.services.check_updates(),
                Effect::CheckNotices if !background_checks_allowed(self.bare, self.gallery, std::env::var_os("MIREF_SCREEN").is_some()) => {}
                Effect::CheckNotices => self.services.check_notices(),
                Effect::DismissNotice(id) => self.services.dismiss_notice(&id),
                Effect::ApplyUpdate => {
                    let tab = self.tab;
                    cx.defer(move |cx| window_host::apply_update(tab, cx));
                }
                Effect::RetryStartup => {
                    pending_retry_startup = true;
                }
                Effect::RunBoardImport { job_id, board_id, name, bytes } => {
                    // A page import's scratch board is not a board the tab opens.
                    if !self.core.is_page_import_scratch(&board_id) {
                        self.importing_board = Some(board_id.clone());
                    }
                    self.services.run_board_import(job_id, board_id, name, bytes);
                }
                Effect::CancelBoardImport(job_id) => {
                    self.importing_board = None;
                    cancelled_import = true;
                    self.services.cancel_board_import(job_id);
                }
                Effect::CaptureRegion => if presented { self.capture_region(window, cx); },
                Effect::ComputeDominantColors { job_id, board_id, hashes } => {
                    self.services.compute_dominant_colors(job_id, board_id, hashes);
                }
                Effect::View | Effect::Selection => need_view = true,
                Effect::SettingsChanged => {
                    // Theme/accent/Glass and canvas settings change per mutation, not per rendered frame.
                    if appearance_before != (
                        self.core.is_light_theme(),
                        self.core.accent_palette(),
                        ref_core::theme::current_preset(&self.core),
                    ) {
                        self.sync_theme(cx);
                    }
                    let budget = self.core.texture_budget_bytes();
                    if budget != budget_before {
                        window_host::texture_budget_changed(budget, cx);
                    }
                    self.sync_renderer_settings(cx);
                    // `appOpacity` (settings page, presets, `settings.json` reload) is window-wide.
                    if presented {
                        self.apply_window_policy(window);
                        self.apply_platform_window_settings(window);
                        let tab = self.tab;
                        cx.defer(move |cx| window_host::broadcast_platform_window_settings(tab, cx));
                        self.show_platform_notice();
                        let hide_buttons = self.hides_window_buttons();
                        self.buttons_hidden = hide_buttons;
                        platform::set_window_buttons(window, hide_buttons);
                        self.core.set_traffic_lights_shown(!window.is_fullscreen() && !hide_buttons);
                        let app_opacity_now = ref_core::theme::app_opacity(&self.core);
                        if app_opacity_now != app_opacity_before {
                            let tab = self.tab;
                            let alpha = app_opacity_now as f64 / 100.;
                            cx.defer(move |cx| window_host::broadcast_app_opacity(tab, alpha, cx));
                        }
                        if (self.core.chrome_pinned(), self.titlebar_visibility()) != chrome_before {
                            let tab = self.tab;
                            cx.defer(move |cx| window_host::broadcast_chrome_settings(tab, cx));
                        }
                    }
                    need_view = true;
                }
                Effect::Marquee(rect) => {
                    self.scene.marquee = rect;
                    need_view = true;
                }
                Effect::Items { changed, deleted } => {
                    self.scene.forget_extent();
                    if !deleted.is_empty() {
                        need_all = true;
                    } else {
                        changed_ids.extend(changed);
                    }
                }
                Effect::BeginEdit(id) => pending_edit = Some(id),
                Effect::EndEdit => pending_end_edit = true,
                Effect::FocusUi(target) => pending_focus = Some(target),
                Effect::Error(msg) => {
                    self.last_dispatch_error = Some(msg);
                }
                Effect::Notice(_) => {}
                Effect::Fullscreen(stage) => if presented { self.sync_stage(stage, window); },
                Effect::KeepAwake(_) => {}
                Effect::Title(_) => title_changed = true,
                Effect::BoardChanged => board_changed = true,
                Effect::PickFile { purpose, extensions } => {
                    self.services.pick_file(purpose, extensions, window, cx);
                }
                Effect::PickFolder { purpose } => {
                    self.services.pick_folder(purpose, window, cx);
                }
                Effect::SwitchLibraryFolder { path, move_boards } => {
                    self.services.switch_library_folder(path, move_boards, window, cx);
                }
                Effect::SaveFile { name, bytes } => {
                    self.services.save_file(name, bytes, window, cx);
                }
                Effect::SaveFileAs { name, bytes } => {
                    let board_id = self.core.board_id().map(str::to_owned);
                    self.services.save_file_as(name, bytes, board_id, window, cx);
                }
                Effect::OpenUrl(url) => self.services.open_url(&url, cx),
                Effect::RevealBoard(id) => reveal_board(&id, cx),
                Effect::OpenIntent(intent) => {
                    if self.tabs_enabled() {
                        pending_open_intents.push(intent);
                    } else {
                        let origin = open_routing::resolve_origin_path(&intent.source, None);
                        self.begin_external_pur_open(origin);
                        let _ = self.dispatch_event(Event::ExecuteOpen(intent.source), window, cx);
                    }
                }
                Effect::Copy(text) => self.services.copy_text(text, cx),
                Effect::CopyImage { bytes, mime, text } => self.services.copy_image(bytes, mime, text, cx),
                // Desktop cores read media bytes themselves; per-image references are a web-shell effect.
                Effect::ImageOutputs { .. } => {}
                Effect::ReadClipboard => pending_paste = true,
                Effect::Net(out) => self.services.run_net(out),
                Effect::Account(out) => self.services.run_account(out),
                Effect::Auth(out) => {
                    if matches!(out, ref_core::auth::Out::Token { .. } | ref_core::auth::Out::SignIn) {
                        self.last_dispatch_auth_requested = true;
                    }
                    self.services.run_auth(out);
                }
                Effect::FetchAvatar { url } => self.services.fetch_avatar(url),
                // v2 parity effects: stubs until their desktop task lands (docs/plans/2026-12-02-v2.md §4).
                Effect::SyncGlobalHotkeys(bindings) => global_hotkeys::sync(bindings),
                Effect::SyncOverlayWindows(windows) => {
                    let lib = self.library_root();
                    let board_id = self.core.board_id().map(str::to_owned);
                    overlay_windows::sync(windows, &lib, board_id.as_deref(), cx);
                }
                Effect::ReadLog => {
                    if let Some(text) = log_sink::read() {
                        pending_log = Some(text);
                    }
                }
                Effect::ImportLinkedImages(job) => self.services.import_linked_images(job),
                Effect::MakeSmall(job) => self.services.make_small(job),
                Effect::CheckLinkedImages(job) => self.services.check_linked_images(job),
                Effect::ScanLinkedFolder(job) => self.services.scan_linked_folder(job),
                Effect::ReadLinkedOriginals(job) => self.services.read_linked_originals(job),
                Effect::CancelLinkedJob(job_id) => self.services.cancel_linked_job(job_id),
                Effect::SaveExternalPur => {
                    if let Some(job) = self.session.external_pur_save_job() {
                        self.services.save_external_pur(job, window, cx);
                    } else {
                        // Always reply when no save job is started (export error or no external `.pur` path)
                        // so `core` never stays stuck in a pending save state.
                        pending_events.push(Event::ExternalPurSaved { mark: None, error: Some(String::new()) });
                    }
                }
                Effect::OpenLocalPath(path) => self.services.open_local_path(&path, cx),
                Effect::ExtractMediaFrame { id, drag_out } => self.extract_media_frame(id, drag_out, window, cx),
                Effect::ConfigurePerf { mode, cpu_pct, screen_profile } => Self::apply_perf(&mode, cpu_pct, screen_profile),
                Effect::CopyFiles(files) => self.services.copy_files(&files, cx),
                Effect::SampleScreenPixel(at) => match screen_pixel_outcome(platform::sample_screen_pixel_for_window(window, at)) {
                    Ok(rgba) => pending_events.push(Event::ScreenPixel(rgba)),
                    Err(message) => {
                        if should_emit_screen_pixel_notice(&mut self.screen_pixel_notice_shown) {
                            self.core.push_notice(message, "");
                            need_view = true;
                        }
                    }
                },
                Effect::SyncPurAssoc { file_assoc, thumbnails } => {
                    if let Some((assoc, thumbs)) = pur_assoc_request(cfg!(windows), file_assoc, thumbnails)
                        && let Err(error) = platform::sync_pur_assoc(assoc, thumbs)
                    {
                        crate::log_sink::write(&format!("error: pur association: {error}"));
                        self.core.push_error(error, "");
                        need_view = true;
                    }
                }
            }
        }
        let permission_changed = board_was_visible != self.core.board_visible();
        if board_changed {
            self.importing_board = None;
            self.session.commit_board_change_external_pur();
            self.on_board_changed(window, cx);
            if let Some(path) = self.dump.as_ref()
                && let Some(board) = self.core.board()
            {
                let items: Vec<_> = board.items().into_iter().cloned().collect();
                board::dump(path, &items);
            }
        } else {
            if was_import_finish_err || cancelled_import {
                self.session.cancel_external_pur_open();
            }
            if (was_import_finish_err || cancelled_import || was_auth_terminal)
                && self.core.board_id().is_none()
                && !self.core.waiting_for_access()
                && !self.last_dispatch_auth_requested
            {
                // Release any placeholder `TabSlot::Live` back to `TabSlot::Home` when an async import
                // cancels/errors or a pending link auth terminates without opening a board.
                let _ = self.record_board_identity(cx);
            } else if presented && permission_changed {
                self.rebind_canvas(window);
                self.sync_window_title(window);
            }
        }
        open_routing::note_grant_transition(
            self.tab,
            waiting_before,
            self.core.waiting_for_access(),
            self.core.board_visible(),
            kept_waiting_in_background,
            cx,
        );
        if !pending_open_intents.is_empty() {
            let tab = self.tab;
            cx.defer(move |cx| {
                open_routing::route_open_intents_with_focus(tab, pending_open_intents, activate_on_open_intent, cx);
            });
        }
        if let Some(text) = pending_log {
            let _ = self.dispatch_event(Event::LogContent(text), window, cx);
        }
        for event in pending_events {
            let _ = self.dispatch_event(event, window, cx);
        }
        for (id, media) in pending_media {
            if let Some(canvas) = self.canvas.clone().filter(|_| self.canvas_visible) {
                self.apply_media(&canvas.renderer, &id, media.clone());
            }
            if self.core.board().is_some_and(|board| board.get(&id).is_some()) {
                self.media_intent.insert(id, media);
            } else {
                self.media_intent.remove(&id);
            }
        }
        if presented {
            if pending_end_edit {
                self.finish_edit(window, cx);
            }
            let opened_edit = pending_edit.is_some();
            if let Some(id) = pending_edit {
                self.begin_edit(id, edit_on_release, window, cx);
            }
            if let Some(edit) = self.editing.as_ref()
                && (need_all || changed_ids.iter().any(|c| c == &edit.id))
                && let Some(next_text) = self.core.edit_text(&edit.id)
                && edit.state.read(cx).value().to_string() != next_text
            {
                let range = self.core.text_selection().unwrap_or(0..0);
                let char_to_byte = |pos: usize| next_text.char_indices().nth(pos).map_or(next_text.len(), |(i, _)| i);
                let start = char_to_byte(range.start);
                let end = char_to_byte(range.end);
                let state = edit.state.clone();
                state.update(cx, |s, cx| {
                    s.set_value(next_text, window, cx);
                    s.set_selected_range(start..end, cx);
                });
            }
            if editing_before
                && !opened_edit
                && self.editing.is_some()
                && sync_selection_event
                && self.core.text_selection() != text_selection_before
            {
                self.sync_editor_selection(cx);
            }
            if let Some(target) = pending_focus {
                match target {
                    Some(id) => {
                        if !self.core.chrome_pinned() {
                            if id.starts_with("layers:") {
                                self.left_panel_hold = true;
                            } else if id.starts_with("properties:") || id.starts_with("comments:") {
                                self.right_panel_hold = true;
                            }
                        }
                        if let Some(input) = self.ui_inputs.get(&id).cloned() {
                            self.shell_ui.pending_focus = None;
                            input.update(cx, |s, cx| s.focus(window, cx));
                        } else {
                            self.shell_ui.pending_focus = Some(id);
                        }
                    }
                    None => {
                        self.shell_ui.pending_focus = None;
                        self.focus.focus(window, cx);
                    }
                }
            }
        } else if need_all || need_view || !changed_ids.is_empty() {
            self.dirty_view = true;
        }
        if let Some(rgba) = pending_pixel {
            self.dispatch_event(Event::Pixel(rgba), window, cx);
        }
        if pending_paste
            && let Some(ev) = self.services.read_clipboard()
        {
            match ev {
                Event::Drop(payload) => self.dispatch_drop(payload, window, cx),
                ev => {
                    self.dispatch_event(ev, window, cx);
                }
            }
        }
        if pending_retry_startup {
            let lib = self.library_root();
            let outcome = store::FileStore::probe_library_root(&lib, lib == self.config_root)
                .map_err(|e| e.to_string());
            if outcome.is_ok() {
                self.thumb_cache.clear();
            }
            self.dispatch_event(Event::StartupRetried(outcome), window, cx);
        }
        if pending_list_app_windows {
            let windows = platform::list_app_windows();
            self.dispatch_event(Event::AppWindows(windows), window, cx);
        }
        // Per-image overlay child windows (`#101`): open on enter (1..=32 selected media items),
        // fall back to single-board overlay above 32 with a notice, commit one undo step on exit.
        let now_overlay = self.core.modes().overlay;
        let overlay_transition = if !was_overlay && now_overlay && presented {
            let origin = platform::content_screen_origin(window).unwrap_or([0.0, 0.0]);
            let items = self.core.board().map(|b| b.items()).unwrap_or_default();
            overlay_windows::overlay_transition(
                was_overlay,
                now_overlay,
                presented,
                self.overlay_per_image_enabled(),
                &items,
                &selected_before,
                self.core.camera(),
                origin,
                self.core.modes().opacity,
            )
        } else {
            overlay_windows::overlay_transition(
                was_overlay,
                now_overlay,
                presented,
                false,
                &[],
                &[],
                self.core.camera(),
                [0.0, 0.0],
                self.core.modes().opacity,
            )
        };
        match overlay_transition {
            overlay_windows::OverlayTransition::None => {}
            overlay_windows::OverlayTransition::Enter(plan) => match plan {
                overlay_windows::OverlayPlan::SingleBoard { capped_count: Some(count) } => {
                    self.core.push_notice(
                        ref_core::i18n::tr("Overlay mode"),
                        ref_core::i18n::trf(
                            "Selected {count} images (limit {limit}) — using single-window overlay.",
                            &[
                                ("count", &count.to_string()),
                                ("limit", &overlay_windows::MAX_OVERLAY_ITEM_WINDOWS.to_string()),
                            ],
                        ),
                    );
                    need_view = true;
                }
                overlay_windows::OverlayPlan::SingleBoard { capped_count: None } => {}
                overlay_windows::OverlayPlan::PerItem(specs) => {
                    let lib = self.library_root();
                    let board_id = self.core.board_id().map(str::to_owned);
                    let modes = self.core.modes();
                    let click_through = modes.effective_click_through();
                    let policy = overlay_windows::overlay_focus_policy(click_through);
                    overlay_windows::open_session(
                        self.tab,
                        specs,
                        self.core.camera(),
                        &lib,
                        board_id.as_deref(),
                        modes.effective_level(),
                        click_through,
                        policy.focus_first_child,
                        cx,
                    );
                    if overlay_windows::has_session(self.tab) {
                        if policy.hide_parent {
                            self.overlay_parent_hidden = platform::hide_for_overlay(window);
                        }
                        if policy.focus_first_child {
                            overlay_windows::focus_first_child(self.tab, cx);
                        }
                    }
                }
            },
            overlay_windows::OverlayTransition::Exit => {
                let had_session = overlay_windows::has_session(self.tab);
                let commits = overlay_windows::close_and_collect_edits(self.tab, cx);
                if std::mem::take(&mut self.overlay_parent_hidden) {
                    platform::restore_from_overlay(window, true);
                    if presented {
                        // Re-apply window level/flags after remapping so X11 _NET_WM_STATE is restored.
                        self.apply_window_policy(window);
                    }
                    self.focus.focus(window, cx);
                } else if had_session && presented {
                    self.focus.focus(window, cx);
                }
                if !commits.is_empty() {
                    let commit_effects = overlay_windows::commit_edits(&mut self.core, &commits);
                    log_sink::record_effects(&commit_effects);
                    for effect in commit_effects {
                        match effect {
                            Effect::Net(out) => self.services.run_net(out),
                            Effect::Error(msg) => {
                                self.last_dispatch_error = Some(msg);
                            }
                            Effect::Items { .. } => {
                                self.scene.forget_extent();
                            }
                            _ => {}
                        }
                    }
                    self.send_edits(cx);
                    title_changed = true;
                    need_all = true;
                    need_view = true;
                }
            }
        }
        self.refresh_favicon(window, cx);
        if presented && !board_changed && (title_changed || need_view && !view_only) {
            self.sync_window_title(window);
        }
        if !board_changed && !permission_changed && self.sent {
            if need_all || self.ids_changed() {
                self.send_all();
            } else if !changed_ids.is_empty() {
                self.send_items(&changed_ids);
            } else if need_view {
                self.send_view();
            }
        }
        if !view_only || board_changed {
            #[cfg(target_os = "macos")]
            {
                self.menu_dirty = true;
            }
            if presented { self.sync_native_menus(window, cx); }
        }
        cx.notify();
        true
    }

    fn apply_media(&mut self, renderer: &Renderer, id: &str, mut media: ref_canvas::Media) {
        if let Some(index) = self.core.board().and_then(|board| board.index_of(id)) {
            media.id = (16 + index as u32 * 4).to_string();
            self.media_nodes.insert(media.id.clone(), id.to_owned());
            let _ = renderer.media_for(self.session.binding_gen, media);
        }
    }

    fn restore_media(&mut self, renderer: &Renderer) {
        self.media_nodes.clear();
        let intents = std::mem::take(&mut self.media_intent);
        for (id, intent) in &intents {
            let mut command = intent.clone();
            command.seek = Some(intent.seek.unwrap_or(intent.time));
            self.apply_media(renderer, id, command);
        }
        self.media_intent = intents;
    }

    fn media_progress(&mut self, progress: ref_canvas::MediaProgress, window: &mut Window, cx: &mut Context<Self>) {
        if progress.binding_gen != self.session.binding_gen || !self.canvas_visible { return; }
        if let Some(id) = self.media_nodes.get(&progress.id).cloned() {
            self.dispatch_event(Event::MediaProgress {
                id, playing: progress.playing, time: progress.time, duration: progress.duration,
            }, window, cx);
        }
    }

    fn tabs_enabled(&self) -> bool {
        self.core.capabilities().tabs && !self.bare && !self.gallery && std::env::var_os("MIREF_SCREEN").is_none()
    }

    fn text_focused(&self, window: &Window, cx: &App) -> bool {
        self.editing.is_some()
            || self.ui_inputs.values().any(|input| input.read(cx).focus_handle(cx).is_focused(window))
    }

    fn refresh_native_menus(&mut self, window: &Window, cx: &mut App) {
        #[cfg(target_os = "macos")]
        {
            self.last_native_menu = None;
            self.menu_dirty = true;
        }
        self.sync_native_menus(window, cx);
    }

    pub(crate) fn dispatch_menu_command(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A drag owns the keyboard: menu shortcuts must not change the board under its preview.
        if self.core.gesture_active() {
            return;
        }
        self.dispatch_event(
            Event::Ui(ref_core::ui::Panel::MainMenu, id.to_owned(), ref_core::ui::Value::Click),
            window,
            cx,
        );
    }

    #[cfg(target_os = "macos")]
    fn sync_native_menus(&mut self, window: &Window, cx: &mut App) {
        if !window.is_window_active() { return; }
        let editing_text = self.editing.is_some();
        let text_focused = self.text_focused(window, cx);
        let fullscreen = window.is_fullscreen();
        let tabs_enabled = self.tabs_enabled();
        let capturing_shortcut = self.core.is_capturing_shortcut();
        let dirty = std::mem::take(&mut self.menu_dirty);
        // Field-level split: the menu cache is window state, the core is session state.
        native_menu::sync(
            &self.session.core,
            editing_text,
            text_focused,
            fullscreen,
            tabs_enabled,
            capturing_shortcut,
            dirty,
            &mut self.last_native_menu,
            cx,
        );
    }

    #[cfg(not(target_os = "macos"))]
    fn sync_native_menus(&mut self, _window: &Window, _cx: &mut App) {}
}

/// Restart save for one core: the verified in-place save, then (unless skipped as read-only or
/// foreign-locked) the regular flush that sends pending sync and Keeper edits.
fn restart_flush(
    core: &mut ref_core::Core,
    title: Option<&str>,
    send: impl FnMut(ref_core::net::Out),
) -> Result<ref_core::library::RestartSaveOutcome, String> {
    let outcome = ref_core::library::save_for_restart(core, title).map_err(|error| error.to_string())?;
    if outcome == ref_core::library::RestartSaveOutcome::Skipped {
        return Ok(outcome);
    }
    flush_for_close(core, send)?;
    Ok(outcome)
}

fn flush_for_close(
    core: &mut ref_core::Core,
    mut send: impl FnMut(ref_core::net::Out),
) -> Result<(), String> {
    let mut result = Ok(());
    for effect in core.flush() {
        match effect {
            Effect::Error(error) => result = Err(error),
            Effect::Net(out) => send(out),
            _ => {}
        }
    }
    result
}

impl Drop for Studio {
    fn drop(&mut self) {
        // Per-window native state (canvas, click-through claim, Escape hotkey refcount, cursor) is
        // released by the window's own guard, so dropping one window never resets the others.
        self.flush_before_quit();
    }
}

static NAV_GAP: Mutex<Option<Instant>> = Mutex::new(None);
static RENDER_GAP: Mutex<Option<Instant>> = Mutex::new(None);

const MODAL_PANELS: [ref_core::ui::Panel; 19] = [
    ref_core::ui::Panel::Overlay,
    ref_core::ui::Panel::Settings,
    ref_core::ui::Panel::Shortcuts,
    ref_core::ui::Panel::About,
    ref_core::ui::Panel::Versions,
    ref_core::ui::Panel::Share,
    ref_core::ui::Panel::Lan,
    ref_core::ui::Panel::ImportMedia,
    ref_core::ui::Panel::ImportProgress,
    ref_core::ui::Panel::ImportChoice,
    ref_core::ui::Panel::Palette,
    ref_core::ui::Panel::ManageImages,
    ref_core::ui::Panel::ExportImages,
    ref_core::ui::Panel::ExportScene,
    ref_core::ui::Panel::HelpOverlay,
    ref_core::ui::Panel::LogViewer,
    ref_core::ui::Panel::UnsavedPrompt,
    ref_core::ui::Panel::Devices,
    ref_core::ui::Panel::Library,
];

fn canvas_bounds(window: &Window) -> CanvasBounds {
    let size = window.viewport_size();
    CanvasBounds {
        width: f64::from(size.width),
        height: f64::from(size.height),
        dpr: f64::from(window.scale_factor()),
    }
}

/// Set once the first healthy frame was reported to the update helper (once per process).
/// Pointer distance from the window's edge that reveals that edge's chrome.
const EDGE_TRIGGER: f32 = ref_core::theme::CHROME_EDGE_TRIGGER;
/// Delay before revealed chrome hides after the pointer leaves it.
const EDGE_LEAVE_MS: u64 = ref_core::theme::CHROME_EDGE_LEAVE_MS;
/// Idle delay before the titlebar hides under `titleBarVisibility = "cursorMove"` (`#117`).
const CURSOR_MOVE_HIDE_MS: u64 = 1500;

/// Per-window platform settings read from the core settings (`#119`, `#130`, `#133`, `#128`).
#[derive(Debug, PartialEq, Eq)]
struct PlatformWindowSettings {
    window_style: ref_core::settings::WindowStyle,
    maximize_over_taskbar: bool,
    resize_border_width: u32,
    focus_on_drop: bool,
}

impl PlatformWindowSettings {
    fn from_lookup<'a>(get: impl Fn(&str) -> Option<&'a ref_core::settings::Value>) -> Self {
        use ref_core::settings::Value;
        let flag = |key: &str, default: bool| match get(key) {
            Some(Value::Bool(v)) => *v,
            _ => default,
        };
        let width = match get("resizeBorderWidth") {
            Some(Value::Int(v)) => (*v).clamp(0, i64::from(u32::MAX)) as u32,
            _ => 10,
        };
        Self {
            window_style: ref_core::settings::WindowStyle::from_lookup(&get),
            maximize_over_taskbar: flag("maximizeOverTaskbar", false),
            resize_border_width: platform::clamp_resize_border_width(width),
            focus_on_drop: flag("focusOnDrop", true),
        }
    }
}

/// Map a screen sample to the core event payload, or a user notice when it cannot be read.
fn screen_pixel_outcome(sample: platform::ScreenPixelSample) -> Result<[u8; 4], String> {
    match sample {
        platform::ScreenPixelSample::Color(rgba) => Ok(rgba),
        platform::ScreenPixelSample::PermissionDenied(why) => Err(why),
        platform::ScreenPixelSample::Unavailable => {
            Err(ref_core::i18n::tr("Could not read the colour at that point.").into_owned())
        }
    }
}

/// Gate outside-window screen-pixel permission/unavailable notices to fire at most once per session (`#43`).
fn should_emit_screen_pixel_notice(shown: &mut bool) -> bool {
    if *shown {
        false
    } else {
        *shown = true;
        true
    }
}

/// Whether an `Effect::OpenIntent` may activate its window (`focusOnDrop = false` suppresses activation
/// only for external drops, not pastes or normal file opens, `#128`).
const fn should_activate_on_open_intent(from_external_drop: bool, focus_on_drop: bool) -> bool {
    !from_external_drop || focus_on_drop
}

/// The `.pur` association request to run: Windows only, and nothing is registered unless a flag is on
/// (`associatePurFiles` defaults to off).
const fn pur_assoc_request(windows: bool, file_assoc: bool, thumbnails: bool) -> Option<(bool, bool)> {
    if windows { Some((file_assoc, thumbnails)) } else { None }
}

/// Whether the Windows caption controls (`Minimize`/`Maximize`/`Close`) must be hidden.
const fn hide_caption_controls(
    overlay: bool,
    focus: bool,
    slideshow: bool,
    fullscreen: bool,
    click_through: bool,
) -> bool {
    overlay || focus || slideshow || fullscreen || click_through
}

/// Whether the 1 px window border should be painted (`windowBorder`, `#118`).
const fn show_window_border(
    canvas_first: bool,
    setting_enabled: bool,
    fullscreen: bool,
    maximized: bool,
    overlay: bool,
    click_through: bool,
) -> bool {
    canvas_first && setting_enabled && !fullscreen && !maximized && !overlay && !click_through
}

/// Subtle translucent surface tint painted when the Glass preset (`#121`) is active.
fn glass_surface_tint(light: bool) -> Rgba {
    if light { rgba(0xeaf2ff16) } else { rgba(0x9ec5ff10) }
}

/// Whether the user is holding `Ctrl` at process launch (`autoOpenLastScene` bypass, `#108`).
fn launch_ctrl_held() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_app_kit::NSEvent::modifierFlags_class()
            .contains(objc2_app_kit::NSEventModifierFlags::Control)
    }
    #[cfg(target_os = "windows")]
    {
        // VK_CONTROL = 0x11; high bit set indicates the key is down.
        unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x11) < 0 }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

use ref_core::modes::{EdgeChrome, edge_chrome_shown};

/// Duration of the edge chrome fade.
const EDGE_FADE_MS: f32 = ref_core::theme::CHROME_EDGE_FADE_MS as f32;

/// Opacity animation of one edge's chrome: linear 150 ms toward shown (1) or hidden (0), instant under
/// reduced motion. The first state seen is taken as is (no fade at launch).
#[derive(Clone, Copy, Debug, PartialEq)]
struct EdgeFade {
    from: f32,
    to: f32,
    since: Option<Instant>,
    seen: bool,
}

impl EdgeFade {
    const fn new() -> Self { Self { from: 0., to: 0., since: None, seen: false } }

    fn alpha(&self, now: Instant) -> f32 {
        match self.since {
            Some(t) => {
                let k = (now.saturating_duration_since(t).as_secs_f32() * 1000. / EDGE_FADE_MS).min(1.);
                self.from + (self.to - self.from) * k
            }
            None => self.to,
        }
    }

    fn animating(&self, now: Instant) -> bool {
        self.since.is_some_and(|t| now.saturating_duration_since(t).as_secs_f32() * 1000. < EDGE_FADE_MS)
    }

    /// Mounted while shown or still fading out; unmounted (not drawn, not hit-tested) once at 0.
    fn mounted(&self, now: Instant) -> bool { self.to > 0. || self.alpha(now) > 0. }

    /// Aim at `shown` from `now`; `instant` skips the animation.
    fn set(&mut self, shown: bool, now: Instant, instant: bool) {
        let to = if shown { 1. } else { 0. };
        if !self.seen {
            *self = Self { from: to, to, since: None, seen: true };
            return;
        }
        if to == self.to { return; }
        self.from = self.alpha(now);
        self.to = to;
        self.since = if instant { None } else { Some(now) };
    }

    /// Update `cell` toward `shown` and return whether the chrome is mounted.
    fn step(cell: &Cell<EdgeFade>, shown: bool) -> bool {
        let now = Instant::now();
        let mut fade = cell.get();
        let changes = !fade.seen || (shown != (fade.to > 0.));
        let instant = changes && platform::reduced_motion();
        fade.set(shown, now, instant);
        cell.set(fade);
        fade.mounted(now)
    }
}

static UPDATE_HEALTH_REPORTED: AtomicBool = AtomicBool::new(false);

/// Health means "a window with a working canvas rendered a frame"; never under harness runs.
fn should_report_update_health(bare: bool, gallery: bool, screen: bool, has_canvas: bool, reported: &AtomicBool) -> bool {
    !bare && !gallery && !screen && has_canvas && !reported.swap(true, Ordering::Relaxed)
}

impl Render for Studio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ref_canvas::timing::frame::interval("h.render_gap", &RENDER_GAP);
        let render_start = ref_canvas::timing::frame::enabled().then(Instant::now);
        let _span = ref_canvas::timing::frame::span("h.render");
        self.shell_ui.overlay_rects.borrow_mut().clear();
        let hide_buttons = self.hides_window_buttons();
        // Every render, not only on change: it also puts the lights back if AppKit re-laid them.
        self.buttons_hidden = hide_buttons;
        platform::set_window_buttons(window, hide_buttons);
        // Native traffic lights are absent in macOS fullscreen: reserve their space only while shown.
        self.core.set_traffic_lights_shown(!window.is_fullscreen() && !hide_buttons);
        self.sync_native_menus(window, cx);
        let bounds = canvas_bounds(window);
        static IS_SCREEN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let is_screen = *IS_SCREEN.get_or_init(|| std::env::var_os("MIREF_SCREEN").is_some());
        if should_report_update_health(
            self.bare,
            self.gallery,
            is_screen,
            self.canvas.is_some(),
            &UPDATE_HEALTH_REPORTED,
        ) {
            self.services.report_update_health();
        }
        #[cfg(target_os = "macos")]
        if let (Some(renderer), Some(id)) = (self.renderer(), platform::window_display(window)) { renderer.display(id); }
        let (size, dpr) = ([bounds.width as f32, bounds.height as f32], bounds.dpr as f32);
        let strip_now = self.session.strip_visible();
        let fullscreen = window.is_fullscreen();
        if size != self.size
            || dpr != self.dpr
            || strip_now != self.strip_viewport_active
            || fullscreen != self.fullscreen
        {
            let size_changed = size != self.size;
            (self.size, self.dpr, self.strip_viewport_active, self.fullscreen) =
                (size, dpr, strip_now, fullscreen);
            if size_changed {
                self.apply_platform_window_settings(window);
            }
            self.sync_window_lock(window);
            platform::sync_canvas_bounds(window);
            platform::log_window_dpi(window, "viewport");
            if let Some(renderer) = self.renderer() { renderer.bounds(bounds); }
            let state = self.ui_state();
            let _ = self.session.resize_canvas(bounds, &state);
            if self.core.board_visible() {
                let _ = self.session.fit_canvas_once(&state);
                if self.sent { self.send_view(); } else { self.send_all(); }
            } else if self.core.waiting_for_access() {
                self.send_all();
            }
        }
        let has_board = self.core.board().is_some();
        let board_visible = self.core.board_visible();
        let waiting = self.core.waiting_for_access();
        // The focus toggle animates the camera with the clock: redraw the view every frame while it
        // runs and once more when it settles.
        // The OS reduced-motion setting is read at session start and whenever the window comes back to
        // the front (the user may have changed it meanwhile), not every frame.
        let active = window.is_window_active();
        let motion_settled = if active && !self.motion_active {
            self.core.set_reduced_motion(platform::reduced_motion())
        } else {
            false
        };
        self.motion_active = active;
        let animating = self.core.camera_animating();
        if (animating || self.view_anim || motion_settled) && self.sent && board_visible {
            self.send_view();
        }
        if animating {
            window.request_animation_frame();
        }
        self.view_anim = animating;
        let cam = self.core.shown_camera();
        let editor = if board_visible {
            self.editing.as_ref().and_then(|edit| {
                let item = self.core.board()?.get(&edit.id)?;
                let shown = if self.core.field_for(&edit.id) == ref_core::text::InlineField::Text {
                    ref_core::text::on_screen(item, cam.zoom).into_owned()
                } else {
                    self.core.edited_text_item()?
                };
                let place = board::edit_box(&shown, cam);
                // The kit's text area keeps 10 by 8 pixels of inner padding; the box grows by that so the text lands on the canvas text.
                Some(div().absolute().left(px(place.at[0] as f32 - 10.)).top(px(place.at[1] as f32 - 8.)).w(px(place.size[0] as f32 + 20.)).h(px(place.size[1] as f32 + 16.))
                    .opacity(0.).occlude().cursor_text().font_family("Open Sans").font_weight(FontWeight(place.weight as f32)).text_color(rgba(place.ink))
                    .capture_any_mouse_down(cx.listener(Self::editor_mouse_down))
                    .on_mouse_move(cx.listener(Self::mouse_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
                    .child(Textarea::new(&edit.state).appearance(false).size_full().p_0().text_size(px(place.font)).line_height(px(place.line))))
            })
        } else {
            None
        };
        let gallery_page = if self.gallery {
            self.core.panel(ref_core::ui::Panel::Gallery).map(|node| {
                ui_view::render_page(self, &node, ref_core::ui::Panel::Gallery, window, cx)
            })
        } else {
            None
        };
        let canvas_overlays = if !self.gallery && board_visible {
            let mut overlays = self.canvas_selection_overlays(window.is_window_active());
            overlays.extend(self.media_badges());
            // `.miref-overlay-win`: the overlay window's own dashed edge over a faint wash.
            if self.core.modes().overlay {
                overlays.push(ui_custom::dashed_box(theme::OVERLAY_FRAME_R, 1., theme::OVERLAY_FRAME_LINE, theme::OVERLAY_FRAME_BG)
                    .absolute().inset_0().into_any_element());
            }
            overlays.extend(self.comment_highlights());
            overlays.extend(self.drag_overlays());
            overlays.extend(self.peer_selections());
            overlays.extend(self.peer_cursors());
            overlays
        } else {
            Vec::new()
        };
        if let Some(enabled) = &self.drop_enabled {
            enabled.store(
                self.canvas_visible && !self.gallery && !self.bare && !waiting && self.core.modes().slideshow.is_none(),
                Ordering::Relaxed,
            );
        }
        if !self.bare && !self.gallery {
            self.sync_file_drag(cx);
        }
        let shell = if !self.gallery && (board_visible || waiting) { self.shell(window, cx) } else { Vec::new() };
        let selection_bar = if !self.gallery && board_visible { self.selection_bar(window, cx) } else { Vec::new() };
        let library_page = if !self.gallery && !has_board && !waiting {
            self.core.panel(ref_core::ui::Panel::Library).map(|node| {
                ui_view::render_page(self, &node, ref_core::ui::Panel::Library, window, cx)
            })
        } else {
            None
        };
        let home_menu = if library_page.is_some()
            && self.core.menu_open()
            && let Some(menu) = self.core.panel(ref_core::ui::Panel::MainMenu)
        {
            self.render_main_menu(&menu, window, cx)
        } else {
            Vec::new()
        };
        let home_drop_overlay = if !self.gallery && !self.bare && !has_board && !waiting
            && let Some(empty) = self.core.panel(ref_core::ui::Panel::Empty)
        {
            self.render_empty_panel(&empty, window, cx)
        } else {
            Vec::new()
        };
        let file_drop_target = (!self.gallery && !self.bare && !waiting && !self.core.modes().hides_chrome()).then(|| {
            div()
                .id("window-file-drop")
                .absolute()
                .inset_0()
                .on_drag_move::<ExternalPaths>(cx.listener(
                    |this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                        let paths = e.drag(cx).paths();
                        let preview = paths
                            .first()
                            .and_then(|p| p.file_name())
                            .and_then(|n| n.to_str())
                            .map(|first| (first.to_owned(), paths.len().saturating_sub(1)));
                        if !this.core.set_dragging_files(true, preview).is_empty() {
                            cx.notify();
                        }
                    },
                ))
                .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                    if this.core.dragging_files() {
                        this.dispatch_event(Event::DragFiles(false), window, cx);
                    }
                    let dropped = paths.paths().to_vec();
                    if !dropped.is_empty() {
                        if platform::focus_on_drop(window) {
                            platform::focus_window(window);
                        }
                        // One payload for the whole batch: one preparation pass, one shared scale, one
                        // undo step, and read errors travel with it.
                        this.drop_paths(dropped, window, cx);
                    }
                }))
                .into_any_element()
        });
        let modal_candidates = if board_visible {
            &MODAL_PANELS[..]
        } else {
            &MODAL_PANELS[..MODAL_PANELS.len() - 1]
        };
        let modal = if self.gallery {
            None
        } else {
            modal_candidates.iter().find_map(|&panel| {
                if panel == ref_core::ui::Panel::Overlay && self.core.active_dialog() != Some(panel) {
                    return None;
                }
                let node = self.core.panel(panel)?;
                Some(ui_view::render_modal(self, &node, panel, window, cx))
            })
        };
        let toast_bottom = theme::TITLEBAR_H + theme::SPACE_22;
        let mut toast_alerts: Vec<AnyElement> = Vec::new();
        let mut toast_stack: Vec<AnyElement> = Vec::new();
        if !self.gallery
            && let Some(node) = self.core.panel(ref_core::ui::Panel::Toasts)
        {
            if node.id == "toasts" {
                for child in &node.children {
                    let content = ui_view::render(self, child, ref_core::ui::Panel::Toasts, window, cx);
                    if child.id == "toasts:alerts" {
                        toast_alerts.push(
                            div()
                                .absolute()
                                .top(px(toast_bottom))
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .child(content)
                                .into_any_element(),
                        );
                    } else if child.id == "toasts:stack" {
                        toast_stack.push(
                            div()
                                .absolute()
                                .right(px(theme::SPACE_16))
                                .bottom(px(toast_bottom))
                                .w(px(theme::TOAST_W))
                                .child(content)
                                .into_any_element(),
                        );
                    } else {
                        toast_alerts.push(
                            div()
                                .absolute()
                                .right(px(theme::SPACE_16))
                                .bottom(px(toast_bottom))
                                .w(px(theme::TOAST_W))
                                .child(content)
                                .into_any_element(),
                        );
                    }
                }
            } else {
                let content = ui_view::render(self, &node, ref_core::ui::Panel::Toasts, window, cx);
                toast_stack.push(
                    div()
                        .absolute()
                        .right(px(theme::SPACE_16))
                        .bottom(px(toast_bottom))
                        .w(px(theme::TOAST_W))
                        .child(content)
                        .into_any_element(),
                );
            }
        }
        let color_drag_capture = {
            let down_entity = cx.entity().downgrade();
            let move_entity = cx.entity().downgrade();
            let up_entity = cx.entity().downgrade();
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let down_studio = down_entity.clone();
                    window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || e.button != MouseButton::Left {
                            return;
                        }
                        let _ = down_studio.update(cx, |this, cx| {
                            if this.editing.is_some() {
                                let pointer = this.pointer_from_down(e);
                                if this.core.is_editing_resize_handle_at(pointer.at) {
                                    this.pointer_at = Some(pointer.at);
                                    this.dispatch_event(Event::PointerDown(pointer), window, cx);
                                    let _ = this.sync_cursor(window);
                                    cx.stop_propagation();
                                }
                            }
                        });
                    });
                    let move_studio = move_entity.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let _ = move_studio.update(cx, |this, cx| {
                            this.track_edges(f32::from(e.position.x), f32::from(e.position.y), e.pressed_button.is_some(), window, cx);
                            #[cfg(target_os = "macos")]
                            if this.right_grab_step(e.pressed_button == Some(MouseButton::Right), window, cx) {
                                cx.stop_propagation();
                                return;
                            }
                            if let Some(drag) = this.shell_ui.dragging_table_resize {
                                if e.pressed_button != Some(MouseButton::Left) {
                                    this.shell_ui.dragging_table_resize = None;
                                    this.dispatch_event(
                                        Event::Ui(ref_core::ui::Panel::Table, "table:resize-commit".into(), ref_core::ui::Value::Click),
                                        window,
                                        cx,
                                    );
                                    return;
                                }
                                cx.stop_propagation();
                                let pos = if drag.is_row { f32::from(e.position.y) } else { f32::from(e.position.x) };
                                let delta = f64::from(pos - drag.start_pos);
                                let id = if drag.is_row {
                                    format!("table:row-resize:{}", drag.index)
                                } else {
                                    format!("table:col-resize:{}", drag.index)
                                };
                                this.dispatch_event(
                                    Event::Ui(ref_core::ui::Panel::Table, id, ref_core::ui::Value::Number(delta)),
                                    window,
                                    cx,
                                );
                                return;
                            }
                            if let Some(drag) = this.shell_ui.dragging_color.clone() {
                                if e.pressed_button != Some(MouseButton::Left) {
                                    this.shell_ui.dragging_color = None;
                                    this.dispatch_event(
                                        Event::Ui(drag.panel, format!("{}:commit", drag.base_id), ref_core::ui::Value::Click),
                                        window,
                                        cx,
                                    );
                                    return;
                                }
                                cx.stop_propagation();
                                this.apply_color_drag(&drag, e.position, window, cx);
                                return;
                            }
                            if let Some(drag) = this.shell_ui.dragging_minimap.clone() {
                                if e.pressed_button != Some(MouseButton::Left) {
                                    this.shell_ui.dragging_minimap = None;
                                    return;
                                }
                                cx.stop_propagation();
                                this.apply_minimap_drag(&drag, e.position, window, cx);
                                return;
                            }
                            if let Some(drag) = this.shell_ui.dragging_bar {
                                if e.pressed_button != Some(MouseButton::Left)
                                    || ref_core::bars::selection_panel_kind(&this.core) != Some(drag.kind)
                                {
                                    this.shell_ui.dragging_bar = None;
                                    return;
                                }
                                cx.stop_propagation();
                                let at = ref_core::bars::clamp(
                                    [
                                        drag.start_bar[0] + f32::from(e.position.x) - drag.start_mouse[0],
                                        drag.start_bar[1] + f32::from(e.position.y) - drag.start_mouse[1],
                                    ],
                                    this.selection_ui.bar_size.get(),
                                    ref_core::bars::bounds(this.size, shell::tab_strip::offset(this)),
                                );
                                this.dispatch_event(
                                    Event::Ui(
                                        ref_core::ui::Panel::Selection,
                                        ref_core::bars::GRIP_ID.into(),
                                        ref_core::ui::Value::Point(at[0], at[1]),
                                    ),
                                    window,
                                    cx,
                                );
                                return;
                            }
                            if let Some(drag) = this.shell_ui.dragging_slider.clone() {
                                if e.pressed_button != Some(MouseButton::Left) {
                                    this.shell_ui.dragging_slider = None;
                                    this.dispatch_event(
                                        Event::Ui(drag.panel, drag.id, ref_core::ui::Value::Click),
                                        window,
                                        cx,
                                    );
                                    return;
                                }
                                cx.stop_propagation();
                                this.apply_slider_drag(&drag, e.position, window, cx);
                                return;
                            }
                            if item_drag::handle_window_mouse_move(this, e, window, cx) {
                                cx.stop_propagation();
                                return;
                            }
                            if this.editing.is_some() {
                                let pointer = this.pointer_from_move(e);
                                if this.core.gesture_active() {
                                    this.pointer_at = Some(pointer.at);
                                    this.dispatch_event(Event::PointerMove(pointer), window, cx);
                                    let _ = this.sync_cursor(window);
                                    cx.notify();
                                    cx.stop_propagation();
                                } else if this.canvas_hovered || this.core.is_editing_resize_handle_at(pointer.at) {
                                    this.pointer_at = Some(pointer.at);
                                    if this.sync_cursor(window) {
                                        cx.notify();
                                    }
                                }
                            }
                            // Held-S colour probe dragged off the canvas or window: the canvas move listener
                            // is hover-gated and never sees these, so forward them (#43).
                            if this.editing.is_none()
                                && !this.canvas_hovered
                                && e.pressed_button == Some(MouseButton::Left)
                                && this.core.color_probe_active()
                            {
                                let pointer = this.pointer_from_move(e);
                                this.pointer_at = Some(pointer.at);
                                this.dispatch_event(Event::PointerMove(pointer), window, cx);
                                cx.notify();
                            }
                        });
                    });
                    let up_studio = up_entity.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let _ = up_studio.update(cx, |this, cx| {
                                if this.core.gesture_active() {
                                    let btn = pointer_button(e.button);
                                    if this.core.active_gesture_button().is_none_or(|active| active == btn) {
                                        let pointer = this.pointer_from_up(e);
                                        this.pointer_at = Some(pointer.at);
                                        this.dispatch_event(Event::PointerUp(pointer), window, cx);
                                        if let Some(edit) = &this.editing {
                                            edit.state.read(cx).focus_handle(cx).focus(window, cx);
                                        }
                                        if this.sync_cursor(window) {
                                            cx.notify();
                                        }
                                    }
                                }
                            });
                            return;
                        }
                        if phase == DispatchPhase::Capture && e.button == MouseButton::Right {
                            // Release anywhere (over chrome that occludes the canvas, outside the window) ends the grab.
                            let _ = up_studio.update(cx, |this, cx| {
                                if this.shell_ui.right_move_grab.take().is_some() {
                                    this.shell_ui.right_down = None;
                                    cx.stop_propagation();
                                }
                            });
                            return;
                        }
                        if phase != DispatchPhase::Capture || e.button != MouseButton::Left {
                            return;
                        }
                        let _ = up_studio.update(cx, |this, cx| {
                            if item_drag::handle_window_mouse_up(this, e, window, cx) {
                                cx.stop_propagation();
                                return;
                            }
                            if this.shell_ui.dragging_table_resize.take().is_some() {
                                cx.stop_propagation();
                                this.dispatch_event(
                                    Event::Ui(ref_core::ui::Panel::Table, "table:resize-commit".into(), ref_core::ui::Value::Click),
                                    window,
                                    cx,
                                );
                                return;
                            }
                            if let Some(drag) = this.shell_ui.dragging_color.take() {
                                cx.stop_propagation();
                                this.dispatch_event(
                                    Event::Ui(drag.panel, format!("{}:commit", drag.base_id), ref_core::ui::Value::Click),
                                    window,
                                    cx,
                                );
                            }
                            if this.shell_ui.dragging_minimap.take().is_some() {
                                cx.stop_propagation();
                                return;
                            }
                            if this.shell_ui.dragging_bar.take().is_some() {
                                cx.stop_propagation();
                                return;
                            }
                            if let Some(drag) = this.shell_ui.dragging_slider.take() {
                                cx.stop_propagation();
                                this.dispatch_event(
                                    Event::Ui(drag.panel, drag.id, ref_core::ui::Value::Click),
                                    window,
                                    cx,
                                );
                            }
                        });
                    });
                },
            )
            .absolute()
            .size_0()
        };
        let window_controls = if self.bare || shell::tab_strip::visible(self) {
            None
        } else {
            platform::render_window_controls(window, self.hides_caption_controls(window), self.core.modes().window_locked)
        };
        let item_drag_overlay = item_drag::render_overlay(self, cx);
        let glass_active = is_glass_preset() && !self.core.modes().overlay;
        // Subtle Glass preset surface tint (`#121`) over the translucent window.
        let glass_tint = glass_active.then(|| {
            div().absolute().inset_0().bg(glass_surface_tint(is_light_theme())).into_any_element()
        });
        // 1 px low-contrast window border inside the OS corners; gated by `windowBorder` (#118)
        // and absent when maximized, fullscreen, overlay or click-through.
        let window_border = show_window_border(
            self.core.capabilities().canvas_first,
            self.window_border_enabled(),
            window.is_fullscreen(),
            platform::window_is_maximized(window),
            self.core.modes().overlay,
            self.core.modes().effective_click_through(),
        )
        .then(|| {
            let border_color = if glass_active { rgba(0x9ec5ff38) } else { col(theme::LINE_STRONG) };
            div().absolute().inset_0().border_1().border_color(border_color).into_any_element()
        });
        let _ = self.sync_cursor(window);
        let cursor = shell::canvas_cursor(self.canvas_cursor);
        let root = div()
            .key_context("Studio")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .font_family(theme::FONT_SANS)
            .text_color(col(theme::INK))
            .text_size(px(theme::TEXT_BASE))
            .child(color_drag_capture)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| this.key(e, window, cx)))
            .on_key_up(cx.listener(|this, e: &KeyUpEvent, window, cx| this.key_up(e, window, cx)));
        #[cfg(target_os = "macos")]
        let root = root
            .on_action(cx.listener(|this, cmd: &MenuCommand, window, cx| {
                this.dispatch_menu_command(&cmd.id, window, cx);
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::Undo, window, cx| {
                this.dispatch_menu_command("menu:edit:undo", window, cx);
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::Redo, window, cx| {
                this.dispatch_menu_command("menu:edit:redo", window, cx);
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::Cut, window, cx| {
                this.dispatch_menu_command("menu:edit:cut", window, cx);
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::Copy, window, cx| {
                this.dispatch_menu_command("menu:edit:copy", window, cx);
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::Paste, window, cx| {
                this.dispatch_menu_command("menu:edit:paste", window, cx);
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::component::input::SelectAll, window, cx| {
                this.dispatch_menu_command("menu:edit:select-all", window, cx);
            }));
        root
            .capture_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let ch = chord(&e.keystroke);
                if this.core.active_dialog() == Some(ref_core::ui::Panel::Overlay)
                    && matches!(ch.key.as_str(), "enter" | "escape")
                {
                    this.dispatch_event(Event::Key(ch), window, cx);
                    cx.stop_propagation();
                    return;
                }
                if ref_core::keys::is_cancel_chord(&ch) && this.shell_ui.dragging_bar.take().is_some() {
                    cx.stop_propagation();
                    return;
                }
                if ref_core::keys::is_cancel_chord(&ch) && item_drag::handle_escape(cx) {
                    cx.stop_propagation();
                    return;
                }
                // A drag swallows every chord but Escape before GPUI key bindings (menu shortcuts,
                // ⌘Z, F-keys) can act; Space stays the pan/snap modifier.
                if this.editing.is_none() && this.core.gesture_active() {
                    let m = e.keystroke.modifiers;
                    if e.keystroke.key == "space" && !m.control && !m.alt && !m.platform && !this.space {
                        this.space = true;
                        cx.notify();
                    }
                    if ref_core::keys::is_cancel_chord(&ch) {
                        this.dispatch_event(Event::Key(ch), window, cx);
                        if this.sync_cursor(window) {
                            cx.notify();
                        }
                    }
                    cx.stop_propagation();
                    return;
                }
                if this.core.is_capturing_shortcut()
                    || (this.core.adjust_pick_generation().is_some() && ref_core::keys::is_cancel_chord(&ch))
                {
                    this.dispatch_event(Event::Key(ch), window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.editing.is_some()
                    && this.dispatch_event(Event::TextKey(ch), window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .child(div().id("canvas").absolute().inset_0()
                .cursor(cursor)
                .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                    this.canvas_hovered = *hovered;
                    if !hovered && !this.core.rotating() {
                        this.pointer_at = None;
                    }
                    if this.sync_cursor(window) {
                        cx.notify();
                    }
                }))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
                .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(Self::mouse_down))
                .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(Self::mouse_down))
                .on_mouse_move(cx.listener(Self::mouse_move))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
                .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
                .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
                .on_mouse_up(MouseButton::Navigate(NavigationDirection::Back), cx.listener(Self::mouse_up))
                .on_mouse_up(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(Self::mouse_up))
                .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
                    let at = [f64::from(f32::from(e.position.x)), f64::from(f32::from(e.position.y))];
                    this.dispatch_event(Event::Wheel(wheel_input(e, at)), window, cx);
                }))
                // `div().on_pinch` gates on `hitbox.is_hovered`, which `block_mouse_except_scroll`
                // clears behind floating toolbars; gate on `should_handle_scroll` so pinch-zoom
                // passes through non-scrollable toolbars just like two-finger scroll/pan.
                .child({
                    let view = cx.entity().downgrade();
                    canvas(
                        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                        move |_, hitbox, window, _| {
                            let view = view.clone();
                            window.on_mouse_event(move |e: &PinchEvent, phase, window, cx| {
                                if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                                    let at = [
                                        f64::from(f32::from(e.position.x)),
                                        f64::from(f32::from(e.position.y)),
                                    ];
                                    let _ = view.update(cx, |this, cx| {
                                        this.dispatch_event(
                                            Event::Pinch {
                                                at,
                                                delta: f64::from(e.delta),
                                                alt: e.modifiers.alt,
                                            },
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            });
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full()
                }))
            .children(glass_tint)
            .children(canvas_overlays)
            .children(editor)
            .children(shell)
            .children(selection_bar)
            .children(library_page)
            .children(home_drop_overlay)
            .children(home_menu)
            .children(gallery_page)
            .children(toast_alerts)
            .children(modal)
            .children(window_controls)
            .children(item_drag_overlay)
            .children(window_border)
            .children(toast_stack)
            .children(file_drop_target)
            .when(self.core.modes().effective_click_through(), |root| {
                let rects = self.shell_ui.overlay_rects.clone();
                root.child(
                    canvas(
                        move |_, window, _| {
                            platform::set_overlay_interactive_rects(window, rects.borrow().clone());
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_0(),
                )
            })
            // Frame log: render start to the paint of this last element = build + layout + prepaint + paint.
            .when_some(render_start, |root, render_start| root.child(canvas(|_, _, _| {}, move |_, _, _, _| {
                ref_canvas::timing::frame::record("h.ui_frame", render_start.elapsed().as_secs_f64() * 1000.);
            }).absolute().size_0()))
    }
}

/// A gpui scroll as core input. Pixel deltas come from a trackpad or Magic Mouse (precise, so
/// they pan); line deltas from a notched wheel. Cmd+scroll zooms on macOS like Ctrl+scroll.
pub(crate) fn wheel_input(e: &ScrollEvent, at: [f64; 2]) -> Wheel {
    let (dx, dy, lines) = match e.delta {
        ScrollDelta::Pixels(p) => (-f64::from(f32::from(p.x)), -f64::from(f32::from(p.y)), false),
        ScrollDelta::Lines(p) => (-f64::from(p.x), -f64::from(p.y), true),
    };
    Wheel {
        at,
        dx,
        dy,
        ctrl: e.modifiers.control || (cfg!(target_os = "macos") && e.modifiers.platform),
        shift: e.modifiers.shift,
        alt: e.modifiers.alt,
        lines,
        precise: !lines,
    }
}

fn background_checks_allowed(bare: bool, gallery: bool, screen: bool) -> bool {
    !bare && !gallery && !screen
}

/// Normalize only file targets for handoff to a primary with a different working directory.
#[cfg(any(target_os = "windows", target_os = "macos", test))]
fn warm_activation_targets(
    targets: &[open_routing::ExternalTarget],
) -> std::io::Result<Vec<String>> {
    use open_routing::ExternalTarget;
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for target in targets {
        let target = match target {
            ExternalTarget::BoardId(target) | ExternalTarget::Link(target) => target.clone(),
            ExternalTarget::File(path) if path.is_absolute() => path.to_string_lossy().into_owned(),
            ExternalTarget::File(path) => std::path::absolute(path)?.to_string_lossy().into_owned(),
        };
        if seen.insert(target.clone()) {
            items.push(target);
        }
    }
    Ok(items)
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn drain_warm_activations(cx: &mut App) {
    let platform::PendingActivations { items, activate } = platform::take_warm_activations();
    let targets: Vec<String> = items.into_iter().map(|activation| activation.target).collect();
    if !targets.is_empty() {
        open_routing::route_warm_activations(targets, cx);
    } else if activate {
        // A plain second launch (no file, no link): bring the running window to the front.
        let _ = open_routing::activate_running_instance(cx);
    }
}

fn main() {
    ref_canvas::timing::start();
    ref_canvas::timing::frame::start();
    platform::init_process();
    let all_args: Vec<String> = std::env::args().skip(1).collect();
    let ctrl_bypass = launch_ctrl_held();
    log_sink::init(&store::FileStore::default_root());
    match cli_batch::classify_args(&all_args) {
        cli_batch::CliOutcome::RunBatch(batch) => {
            std::process::exit(cli_batch::run(&batch));
        }
        cli_batch::CliOutcome::Error(message) => {
            eprintln!("miref: {message}");
            log_sink::write(&format!("cli: {message}"));
            std::process::exit(1);
        }
        cli_batch::CliOutcome::Gui => {}
    }
    if let Some(file) = cli_batch::settings_arg(&all_args) {
        if let Err(err) = portable_ini::ensure_settings_file(&file) {
            log_sink::write(&format!("error: settings file {}: {err}", file.display()));
        }
        store::set_settings_file(file);
    } else if let Some(file) = portable_ini::portable_file() {
        store::set_settings_file(file);
    }
    let raw_args = cli_batch::strip_args(&all_args);
    let first = raw_args.first().cloned();
    let second = raw_args.get(1).cloned();
    // Colour-managed like PureRef: the canvas converts sRGB file colours to the Display P3 layer. Raw values made
    // every fill and image look over-saturated next to PureRef (#ca1584 showed as #d6007f, 02/12).
    ref_canvas::use_display_values(false);
    // Text comes from the font files through the Rust core, the same on every platform.
    ref_canvas::use_rust_text(true);
    let live_stats = std::env::var_os("MIREF_QUIET").is_none();
    let gallery = std::env::var_os("MIREF_GALLERY").is_some_and(|v| v == "1");
    let path = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
    let check = std::env::var("MIREF_CHECK_SIZE").ok().and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some(Check { size: [w.parse().ok()?, h.parse().ok()?], camera: path("MIREF_CHECK_CAMERA"), dump: path("MIREF_CHECK_DUMP") })
    });
    let source = classify_source(first.as_deref(), second.as_deref(), check.is_some());
    let cli_targets = open_routing::parse_cli_targets(&raw_args, check.is_some());
    let non_interactive_run = ["MIREF_SCREEN", "MIREF_CHECK_SIZE", "MIREF_GALLERY"]
        .into_iter()
        .any(|name| std::env::var_os(name).is_some());
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let warm_activation_guard = if non_interactive_run {
        None
    } else {
        // CLI classification has already decoded file URLs. The platform encodes the complete
        // batch and checks the wire limits before opening the pipe or taking the instance mutex.
        let items = warm_activation_targets(&cli_targets).and_then(|targets| {
            targets
                .into_iter()
                .map(|target| {
                    platform::WarmActivation::new(target)
                        .ok_or_else(|| std::io::Error::other("invalid warm activation target"))
                })
                .collect::<std::io::Result<Vec<_>>>()
        });
        match items {
            Ok(items) => match platform::begin_warm_activation(&items) {
                platform::WarmStart::Forwarded => return,
                platform::WarmStart::Primary(guard) => Some(guard),
                platform::WarmStart::Unavailable => None,
            },
            Err(error) => {
                eprintln!("miref: opening activation targets locally: {error}");
                None
            }
        }
    };
    // Keep the primary guard in main for the lifetime of the application event loop.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let listen_for_warm_activations = warm_activation_guard.is_some();
    let (open_urls_tx, open_urls_rx) = async_channel::unbounded::<Vec<String>>();
    let app = gpui_kit::application().with_quit_mode(QuitMode::Explicit);
    app.on_open_urls(move |urls| {
        let _ = open_urls_tx.try_send(urls);
    });
    app.with_assets(Assets).run(move |cx| {
        gpui_kit::init(cx);
        ref_canvas::set_memory_release(|| unsafe { mi_collect(false) });
        DesktopWorkspace::init(cx);
        if !non_interactive_run {
            window_host::start_input_devices(cx);
        }
        open_routing::init(live_stats, cx);
        item_drag::init(cx);
        // Studio UI fonts (Plus Jakarta Sans variable + IBM Plex Mono) plus Open Sans for inline canvas text editing.
        let fonts = [
            include_bytes!("../assets/fonts/PlusJakartaSans-Regular.ttf").as_slice(),
            include_bytes!("../assets/fonts/PlusJakartaSans-Medium.ttf").as_slice(),
            include_bytes!("../assets/fonts/PlusJakartaSans-SemiBold.ttf").as_slice(),
            include_bytes!("../assets/fonts/PlusJakartaSans-Bold.ttf").as_slice(),
            include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf").as_slice(),
            include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf").as_slice(),
            include_bytes!("../../../crates/ref-text/fonts/OpenSans-Regular.ttf").as_slice(),
            include_bytes!("../../../crates/ref-text/fonts/OpenSans-Bold.ttf").as_slice(),
        ];
        // Canvas labels (frame headings, swatches, chips) use the same UI faces.
        for font in &fonts[..6] { ref_text::add_font(font.to_vec()); }
        // Windows' system emoji font uses COLR. The canvas needs a PNG-strike face. Its OFL text travels inside
        // MiRef.exe (the font's own name table and the string below), not as a ZIP entry: the updater of every
        // installed build accepts only MiRef.exe, MiRefUpdater.exe and miref_thumbs_win.dll.
        #[cfg(target_os = "windows")]
        {
            #[used]
            static NOTO_LICENSE: &str = include_str!("../assets/fonts/NotoColorEmoji-LICENSE.txt");
            ref_text::add_font(include_bytes!("../assets/fonts/NotoColorEmoji.ttf").to_vec());
        }
        cx.text_system().add_fonts(fonts.into_iter().map(Cow::Borrowed).collect()).expect("fonts load");
        #[cfg(target_os = "windows")]
        eprintln!(
            "miref: registered {} bundled font faces (UI={}, Mono={}, Canvas=Open Sans)",
            fonts.len(),
            theme::FONT_SANS,
            theme::FONT_MONO
        );
        gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, cx);
        ui_view::configure_kit_theme(cx);
        // Tab must stay inside a comment composer and never reach the board title editor.
        ui_view::init_keys(cx);
        #[cfg(target_os = "macos")]
        {
            native_menu::register_global_actions(cx);
            cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
            cx.set_menus(vec![Menu::new("MiRef").items([MenuItem::action(
                ref_core::i18n::tr("Quit MiRef"),
                Quit,
            )])]);
        }
        #[cfg(not(target_os = "macos"))]
        {
            cx.bind_keys([KeyBinding::new("ctrl-q", Quit, None)]);
            cx.on_action(|_: &Quit, cx| cx.defer(window_host::request_quit));
        }
        let is_screen = std::env::var_os("MIREF_SCREEN").is_some();
        let bypass_restore = check.is_some() || is_screen || gallery;
        if bypass_restore {
            let wanted = check.as_ref().map_or([theme::WINDOW_DEFAULT_W, theme::WINDOW_DEFAULT_H], |c| c.size);
            let (window_bounds, display_id) = if check.is_none() && !is_screen {
                platform::load_window_bounds(&store::FileStore::default_root(), wanted, cx)
            } else {
                (WindowBounds::Windowed(Bounds::centered(None, size(px(wanted[0]), px(wanted[1])), cx)), None)
            };
            window_host::open_window(
                Some((source, check, gallery)), window_bounds, display_id, live_stats, live_stats, cx,
            ).expect("window opens");
        } else {
            let mut cold_urls = Vec::new();
            while let Ok(batch) = open_urls_rx.try_recv() {
                cold_urls.extend(batch);
            }
            open_routing::startup_restore_or_open(cli_targets, cold_urls, live_stats, ctrl_bypass, cx);
        }
        DesktopWorkspace::finish_startup(cx);
        if !non_interactive_run {
            let center = cx.global::<DesktopWorkspace>().broker.notices();
            let center_events = center.clone();
            os_notify::init(cx, move |event, cx| {
                if let Some(action) = os_notify::handle_event(event, &center_events) {
                    if let os_notify::ClickAction::ShowRequest(board) = &action {
                        access_alerts::show(board, cx);
                        return;
                    }
                    let window = open_routing::activate_running_instance(cx);
                    if let (Some(window), os_notify::ClickAction::ActivateAndShowUpdate(event)) =
                        (window, action)
                    {
                        window_host::deliver_to_active_tab(window, event, cx);
                    }
                }
            });
            // Join requests reach background tabs and boards too, so they are read on a timer.
            let now_ms = || SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let mut requests = access_alerts::Tracker::load(
                cx.global::<DesktopWorkspace>().config_root.join("access-alerts.json"), now_ms());
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    cx.update(|cx| access_alerts::sync(&mut requests, now_ms(), cx));
                }
            })
            .detach();
            let (eval_tx, eval_rx) = async_channel::bounded::<()>(1);
            center.set_evaluator(eval_tx);
            cx.spawn(async move |cx| {
                while eval_rx.recv().await.is_ok() {
                    cx.update(|cx| {
                        let focused = os_notify::app_is_frontmost(cx);
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        let lang = ref_core::i18n::lang().code();
                        for note in center.due_notes(focused, now_ms, lang) {
                            os_notify::post(cx, &note);
                        }
                    });
                }
            })
            .detach();
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if listen_for_warm_activations {
            let wake = platform::warm_activation_wake();
            drain_warm_activations(cx);
            cx.spawn(async move |cx| {
                while wake.recv().await.is_ok() {
                    cx.update(drain_warm_activations);
                }
            }).detach();
        }
        cx.spawn(async move |cx| {
            while let Ok(urls) = open_urls_rx.recv().await {
                cx.update(|cx| {
                    if bypass_restore {
                        window_host::deliver_external_urls(urls, cx);
                    } else {
                        open_routing::route_external_urls(urls, cx);
                    }
                });
            }
        }).detach();
        if live_stats { cx.activate(true); }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn screen_color_reply_releases_cancelled_pick_after_canvas_rebind() {
        let root = tempfile::tempdir().unwrap();
        let mut core = ref_core::Core::new(Box::new(store::FileStore::with_root(root.path().into())), 1);
        core.dispatch(Event::Open(ref_core::doc::Board::from_items("Board", vec![], 1).unwrap()), &Default::default());
        let mut session = BoardSession::init(core, 1);
        let state = session.core.ui_state(false, false);
        let effects = session.core.dispatch(Event::Run(Action::Tool(ref_core::tool::Tool::Eyedropper)), &state);
        let request = effects.iter().find_map(|effect| match effect {
            Effect::PickScreenColor { request } => Some(*request),
            _ => None,
        }).unwrap();
        let stamp = session.stamp();
        session.unmount(&state);
        session.binding_gen = session.binding_gen.wrapping_add(1);
        let stale = services::delivery::SessionStamp::new(stamp.session_id + 1, stamp.generation);
        assert!(finish_screen_color_without_window(&mut session, stale, request, Some(None)).is_empty());
        assert!(session.core.dispatch(Event::Run(Action::Tool(ref_core::tool::Tool::Eyedropper)), &state).is_empty());
        assert!(finish_screen_color_without_window(&mut session, stamp, request, Some(None)).is_empty());
        let effects = session.core.dispatch(Event::Run(Action::Tool(ref_core::tool::Tool::Eyedropper)), &state);
        assert!(effects.iter().any(|effect| matches!(effect, Effect::PickScreenColor { .. })));
    }

    #[std::prelude::v1::test]
    fn edge_chrome_is_hidden_until_hovered_pinned_or_held_and_never_in_focus_modes() {
        let c = |hides_chrome, canvas_first, pinned, edge| EdgeChrome { hides_chrome, canvas_first, pinned, edge };
        // Not canvas-first (gallery, screenshots): always shown.
        assert!(edge_chrome_shown(&c(false, false, false, false), false));
        // Canvas-first default: canvas only.
        assert!(!edge_chrome_shown(&c(false, true, false, false), false));
        // Edge hover, pin, or an open menu / tab drag reveal it.
        assert!(edge_chrome_shown(&c(false, true, false, true), false));
        assert!(edge_chrome_shown(&c(false, true, true, false), false));
        assert!(edge_chrome_shown(&c(false, true, false, false), true));
        // Focus / overlay / slideshow suppress it even when pinned or hovered.
        assert!(!edge_chrome_shown(&c(true, true, true, true), true));
        assert!(!edge_chrome_shown(&c(true, false, false, false), false));
    }

    #[std::prelude::v1::test]
    fn platform_window_settings_defaults_and_overrides() {
        use ref_core::settings::{Value, WindowStyle};
        let none = PlatformWindowSettings::from_lookup(|_| None);
        assert_eq!(
            none,
            PlatformWindowSettings {
                window_style: WindowStyle::Rounded,
                maximize_over_taskbar: false,
                resize_border_width: 10,
                focus_on_drop: true,
            }
        );
        let map = std::collections::HashMap::from([
            ("windowStyle", Value::Text("square".into())),
            ("maximizeOverTaskbar", Value::Bool(true)),
            ("resizeBorderWidth", Value::Int(16)),
            ("focusOnDrop", Value::Bool(false)),
        ]);
        let set = PlatformWindowSettings::from_lookup(|k| map.get(k));
        assert_eq!(set.window_style, WindowStyle::Square);
        assert!(set.maximize_over_taskbar && !set.focus_on_drop);
        assert_eq!(set.resize_border_width, platform::clamp_resize_border_width(16));

        let legacy = std::collections::HashMap::from([("roundedWindowCorners", Value::Bool(false))]);
        assert_eq!(PlatformWindowSettings::from_lookup(|k| legacy.get(k)).window_style, WindowStyle::Square);
    }

    #[std::prelude::v1::test]
    fn screen_pixel_sample_maps_to_event_or_notice() {
        use platform::ScreenPixelSample as S;
        assert_eq!(screen_pixel_outcome(S::Color([1, 2, 3, 255])), Ok([1, 2, 3, 255]));
        assert_eq!(screen_pixel_outcome(S::PermissionDenied("no access".into())), Err("no access".into()));
        assert!(screen_pixel_outcome(S::Unavailable).is_err());

        // Permission / unavailable notice must fire at most once per session (never spam at 60–120 Hz).
        let mut shown = false;
        assert!(should_emit_screen_pixel_notice(&mut shown));
        assert!(!should_emit_screen_pixel_notice(&mut shown));
        assert!(!should_emit_screen_pixel_notice(&mut shown));
    }

    #[std::prelude::v1::test]
    fn focus_on_drop_gating_respects_setting_only_for_external_drops() {
        assert!(should_activate_on_open_intent(true, true), "focusOnDrop=true focuses on drop");
        assert!(!should_activate_on_open_intent(true, false), "focusOnDrop=false suppresses focus on drop");
        assert!(should_activate_on_open_intent(false, false), "non-drop opens still activate");
        assert!(should_activate_on_open_intent(false, true));
    }

    #[std::prelude::v1::test]
    fn pur_assoc_runs_on_windows_only_and_passes_flags_through() {
        assert_eq!(pur_assoc_request(true, false, false), Some((false, false)), "off registers nothing, only cleans up");
        assert_eq!(pur_assoc_request(true, true, false), Some((true, false)));
        assert_eq!(pur_assoc_request(false, true, true), None);
    }

    #[std::prelude::v1::test]
    fn window_border_respects_setting_and_window_modes() {
        assert!(show_window_border(true, true, false, false, false, false));
        assert!(!show_window_border(true, false, false, false, false, false), "windowBorder=false hides border");
        assert!(!show_window_border(false, true, false, false, false, false));
        assert!(!show_window_border(true, true, true, false, false, false));
        assert!(!show_window_border(true, true, false, true, false, false));
        assert!(!show_window_border(true, true, false, false, true, false));
        assert!(!show_window_border(true, true, false, false, false, true));
    }

    #[std::prelude::v1::test]
    fn windows_caption_controls_hide_for_modes_fullscreen_and_click_through() {
        assert!(!hide_caption_controls(false, false, false, false, false));
        for case in [
            (true, false, false, false, false),
            (false, true, false, false, false),
            (false, false, true, false, false),
            (false, false, false, true, false),
            (false, false, false, false, true),
        ] {
            assert!(hide_caption_controls(case.0, case.1, case.2, case.3, case.4));
        }
    }

    #[std::prelude::v1::test]
    fn edge_fade_runs_150_ms_then_unmounts_and_is_instant_when_asked() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut f = EdgeFade::new();
        f.set(false, t0, false);
        assert!(!f.mounted(t0), "first state is taken as is");
        f.set(true, t0, false);
        assert!(f.mounted(t0) && f.alpha(t0) == 0. && f.animating(t0));
        assert!((f.alpha(ms(75)) - 0.5).abs() < 0.01);
        assert!(f.alpha(ms(150)) == 1. && !f.animating(ms(150)));
        f.set(false, ms(200), false);
        assert!(f.mounted(ms(300)), "still fading out");
        assert!(f.alpha(ms(300)) > 0. && f.alpha(ms(300)) < 1.);
        assert!(!f.mounted(ms(350)), "fully hidden: not mounted");
        f.set(true, ms(400), true);
        assert!(f.alpha(ms(400)) == 1. && !f.animating(ms(400)), "reduced motion jumps");
    }

    #[std::prelude::v1::test]
    fn update_health_reports_once_and_only_with_a_canvas_outside_harness_runs() {
        let flag = AtomicBool::new(false);
        // Harness runs and canvas-less windows never report and never consume the one-shot.
        assert!(!should_report_update_health(true, false, false, true, &flag));
        assert!(!should_report_update_health(false, true, false, true, &flag));
        assert!(!should_report_update_health(false, false, true, true, &flag));
        assert!(!should_report_update_health(false, false, false, false, &flag));
        assert!(should_report_update_health(false, false, false, true, &flag));
        assert!(!should_report_update_health(false, false, false, true, &flag));
    }

    #[std::prelude::v1::test]
    fn a_minimized_window_keeps_its_textures_instead_of_releasing_them() {
        // Windows: a minimized window never arms the hidden-window release, so restore is instant.
        assert_eq!(hidden_suspend_after(true, true), None);
        assert_eq!(hidden_suspend_after(false, true), Some(HIDDEN_CANVAS_SUSPEND_AFTER));
        // macOS keeps the existing 120 s policy for hidden and minimized windows alike.
        assert_eq!(hidden_suspend_after(true, false), Some(HIDDEN_CANVAS_SUSPEND_AFTER));
        assert_eq!(hidden_suspend_after(false, false), Some(HIDDEN_CANVAS_SUSPEND_AFTER));
    }

    #[std::prelude::v1::test]
    fn tab_change_detach_parks_a_visible_canvas_and_releases_a_hidden_one() {
        assert!(matches!(CanvasDetach::for_tab_change(true), CanvasDetach::Park));
        assert!(matches!(CanvasDetach::for_tab_change(false), CanvasDetach::Release));
    }

    #[std::prelude::v1::test]
    fn current_session_location_follows_an_inactive_tab_after_its_source_closes() {
        let mut tabs = workspace::Workspace::new();
        let source = tabs.create_window();
        let destination = tabs.create_window();
        let session = tabs.new_session();
        let tab = tabs
            .add_tab(source, workspace::TabSlot::Live {
                board: BoardKey::new("library", "board"),
                session,
                handle: session,
            })
            .unwrap();
        let home = tabs.add_tab(destination, workspace::TabSlot::Home).unwrap();

        tabs.move_tab(tab, destination, 1).unwrap();
        tabs.close_window_if_empty(source).unwrap();
        tabs.set_active(destination, home).unwrap();

        let current = |tabs: &workspace::Workspace<SessionId>| {
            current_session_location(tabs, tab, &session, || None).map(|location| location.window)
        };
        assert_eq!(current(&tabs), Some(destination));
        tabs.close_tab(tab).unwrap();
        assert_eq!(current(&tabs), None);
    }

    #[std::prelude::v1::test]
    fn current_session_location_accepts_the_home_view_before_a_live_slot_exists() {
        let mut tabs = workspace::Workspace::new();
        let window = tabs.create_window();
        let session = tabs.new_session();
        let tab = tabs.add_tab(window, workspace::TabSlot::Home).unwrap();

        let location = current_session_location(&tabs, tab, &session, || Some(session)).unwrap();
        assert_eq!(location.window, window);
        assert!(current_session_location(&tabs, tab, &session, || None).is_none());
    }

    #[std::prelude::v1::test]
    fn current_session_location_rejects_the_replaced_session_under_the_same_tab() {
        let mut tabs = workspace::Workspace::new();
        let window = tabs.create_window();
        let original = tabs.new_session();
        let replacement = tabs.new_session();
        let live = |session| workspace::TabSlot::Live {
            board: BoardKey::new("library", "board"),
            session,
            handle: session,
        };
        let tab = tabs.add_tab(window, live(original)).unwrap();
        tabs.replace_slot(tab, live(replacement)).unwrap();

        assert!(current_session_location(&tabs, tab, &original, || Some(original)).is_none());
        assert!(current_session_location(&tabs, tab, &replacement, || None).is_some());
    }

    #[std::prelude::v1::test]
    fn send_timer_clears_the_throttle_for_a_current_session_without_a_native_window() {
        let root = tempfile::tempdir().unwrap();
        let core = ref_core::Core::new(Box::new(store::FileStore::with_root(root.path().into())), 1);
        let mut session = BoardSession::init(core, 1);
        let mut tabs = workspace::Workspace::new();
        let window = tabs.create_window();
        let tab = tabs.add_tab(window, workspace::TabSlot::Home).unwrap();
        let view = tabs.new_session();
        let is_current = || current_session_location(&tabs, tab, &view, || Some(view)).is_some();

        session.send_timer = true;
        assert!(finish_send_timer(&mut session, is_current));
        assert!(!session.send_timer);

        session.send_timer = true;
        assert!(!finish_send_timer(&mut session, || false));
        assert!(!session.send_timer);
        session.close_final();
        assert!(!finish_send_timer(&mut session, is_current));
    }

    #[std::prelude::v1::test]
    fn background_checks_skip_non_interactive_runs() {
        for (bare, gallery, screen, allowed) in [
            (false, false, false, true), (true, false, false, false),
            (false, true, false, false), (false, false, true, false),
        ] {
            assert_eq!(background_checks_allowed(bare, gallery, screen), allowed);
        }
    }

    #[std::prelude::v1::test]
    fn windows_warm_activation_preserves_bare_board_ids() {
        use open_routing::{ExternalTarget, parse_cli_targets, parse_warm_activation_targets};
        let targets = parse_cli_targets(&["-board_id".into()], false);
        let items = warm_activation_targets(&targets).unwrap();
        assert_eq!(items, ["-board_id"]);
        assert_eq!(
            parse_warm_activation_targets(&items),
            [ExternalTarget::BoardId("-board_id".into())],
        );
    }

    #[std::prelude::v1::test]
    fn windows_warm_activation_keeps_mixed_targets_ordered_and_deduplicated() {
        use open_routing::{ExternalTarget, parse_cli_targets, parse_warm_activation_targets};
        let cwd = std::env::current_dir().unwrap();
        let relative_file = cwd.join("relative board.mir");
        let absolute_file = cwd.join("another board.pur");
        let url_path = absolute_file.to_string_lossy().replace('\\', "/").replace(' ', "%20");
        let file_url = format!("file:///{}", url_path.trim_start_matches('/'));
        let link = "miref://example/board#t=abc";
        let args = [
            "board_id".into(),
            "relative board.mir".into(),
            link.into(),
            file_url,
            relative_file.to_string_lossy().into_owned(),
            "board_id".into(),
        ];

        let targets = parse_cli_targets(&args, false);
        let items = warm_activation_targets(&targets).unwrap();
        assert_eq!(
            parse_warm_activation_targets(&items),
            [
                ExternalTarget::BoardId("board_id".into()),
                ExternalTarget::File(relative_file),
                ExternalTarget::Link(link.into()),
                ExternalTarget::File(absolute_file),
            ],
        );
    }

    #[std::prelude::v1::test]
    fn dropping_a_canvas_host_stops_the_renderer_before_releasing_its_surface() {
        struct DropProbe<'a>(&'static str, &'a std::cell::RefCell<Vec<&'static str>>);

        impl Drop for DropProbe<'_> {
            fn drop(&mut self) { self.1.borrow_mut().push(self.0); }
        }

        let order = std::cell::RefCell::new(Vec::new());
        drop(CanvasHost {
            renderer: DropProbe("renderer", &order),
            _surface: DropProbe("surface", &order),
            stats: Default::default(),
        });
        assert_eq!(order.into_inner(), ["renderer", "surface"]);
    }

    #[std::prelude::v1::test]
    fn classify_source_distinguishes_board_files_links_flags_and_ids() {
        let dir = tempfile::tempdir().unwrap();
        let mir_path = dir.path().join("Moodboard.mir");
        let pur_path = dir.path().join("Legacy.PUR");
        std::fs::write(&mir_path, b"mir").unwrap();
        std::fs::write(&pur_path, b"pur").unwrap();

        assert_eq!(classify_source(None, None, false), Source::Library);
        assert_eq!(classify_source(Some("--pur"), Some("a/b.pur"), false), Source::File("a/b.pur".into()));
        assert_eq!(classify_source(Some("miref://board/123"), None, false), Source::Link("miref://board/123".into()));
        assert_eq!(classify_source(Some(concat!("https://app.miref.", "studio", "/b/1")), None, false), Source::Link(concat!("https://app.miref.", "studio", "/b/1").into()));
        assert_eq!(classify_source(Some("abc-123"), None, false), Source::BoardId("abc-123".into()));
        assert_eq!(
            classify_source(Some(mir_path.to_str().unwrap()), None, false),
            Source::File(mir_path.clone())
        );
        assert_eq!(
            classify_source(Some(pur_path.to_str().unwrap()), None, false),
            Source::File(pur_path)
        );
        // Non-existent .mir path is not treated as an existing file.
        let missing = dir.path().join("Missing.mir");
        assert_eq!(
            classify_source(Some(missing.to_str().unwrap()), None, false),
            Source::BoardId(missing.to_str().unwrap().to_owned())
        );
        assert_eq!(classify_source(Some("abc"), None, true), Source::CheckBoard(Some("abc".into())));
        assert_eq!(classify_source(None, None, true), Source::CheckBoard(None));
    }

    #[std::prelude::v1::test]
    fn file_url_to_path_decodes_percent_encoded_file_urls() {
        assert_eq!(
            file_url_to_path("file:///Users/ana/My%20Board.mir"),
            Some(std::path::PathBuf::from("/Users/ana/My Board.mir"))
        );
        assert_eq!(
            file_url_to_path("file://localhost/tmp/test.pur"),
            Some(std::path::PathBuf::from("/tmp/test.pur"))
        );
        assert_eq!(file_url_to_path("miref://board/123"), None);
    }
}
