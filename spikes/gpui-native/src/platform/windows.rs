//! Windows platform implementation: per-HWND child DX12 canvas hosts, Win32 timezone offset,
//! per-HWND OLE drag-and-drop, clipboard, owner-HWND native file dialogs, Explorer reveal,
//! firewall check, window chrome, per-monitor DPI, multi-window bounds clamping, updater, and the
//! Wave 3 tab-pointer (`capture + 16 ms VK_LBUTTON poll`) and warm activation handoff surfaces.
pub mod activation;
pub mod tab_pointer;

mod dialogs;
mod drag;
mod levels;
mod window_state;

#[cfg(target_os = "windows")]
mod assoc;
#[cfg(target_os = "windows")]
mod capture;
#[cfg(target_os = "windows")]
mod chrome;
#[cfg(target_os = "windows")]
mod clipboard;
#[cfg(target_os = "windows")]
mod dpi;
#[cfg(target_os = "windows")]
mod firewall;

use std::collections::{HashMap, HashSet};

/// Logical client-space rectangle (`[x, y, width, height]`, top-left origin in DIPs).
/// Mirrors `platform::InteractiveRect` so per-HWND click-through isolation stays unit-testable
/// across host OS targets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(self) struct HitRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl HitRect {
    fn contains(&self, px: f32, py: f32) -> bool {
        self.width > 0.0
            && self.height > 0.0
            && px >= self.x
            && px < self.x + self.width
            && py >= self.y
            && py < self.y + self.height
    }
}

pub(self) fn dpi_scale_f32(dpi: u32) -> f32 {
    if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 }
}

#[derive(Default)]
struct WinClickThroughState {
    active: bool,
    rects: Vec<HitRect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SurfaceEntry {
    token: u64,
    child_hwnd: isize,
}

/// Per-HWND registry of attached DX12 child canvas surfaces, overlay click-through state, and
/// parent subclass installation. Replaces the legacy single-window `CANVAS_CHILD` and
/// `WIN_CLICK_THROUGH` singletons.
pub(self) struct SurfaceRegistry {
    next_token: u64,
    surfaces: HashMap<isize, SurfaceEntry>,
    click_through: HashMap<isize, WinClickThroughState>,
    window_locked: HashMap<isize, super::WindowLock>,
    maximize_over_taskbar: HashSet<isize>,
    resize_border_width: HashMap<isize, u32>,
    subclassed: HashSet<isize>,
}

impl SurfaceRegistry {
    pub(self) fn new() -> Self {
        Self {
            next_token: 1,
            surfaces: HashMap::new(),
            click_through: HashMap::new(),
            window_locked: HashMap::new(),
            maximize_over_taskbar: HashSet::new(),
            resize_border_width: HashMap::new(),
            subclassed: HashSet::new(),
        }
    }

    pub(self) fn is_subclassed(&self, parent_hwnd: isize) -> bool {
        parent_hwnd != 0 && self.subclassed.contains(&parent_hwnd)
    }

    pub(self) fn mark_subclassed(&mut self, parent_hwnd: isize) -> bool {
        parent_hwnd != 0 && self.subclassed.insert(parent_hwnd)
    }

    /// Register `(parent_hwnd -> child_hwnd)` with a fresh monotonic token, returning
    /// `(token, replaced_child_hwnd)`.
    pub(self) fn register_surface(
        &mut self,
        parent_hwnd: isize,
        child_hwnd: isize,
    ) -> Option<(u64, Option<isize>)> {
        if parent_hwnd == 0 || child_hwnd == 0 {
            return None;
        }
        let token = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let replaced = self
            .surfaces
            .insert(parent_hwnd, SurfaceEntry { token, child_hwnd })
            .map(|old| old.child_hwnd)
            .filter(|&old| old != child_hwnd);
        Some((token, replaced))
    }

    pub(self) fn child_hwnd(&self, parent_hwnd: isize) -> Option<isize> {
        self.surfaces.get(&parent_hwnd).map(|entry| entry.child_hwnd)
    }

    /// Remove only the attached child surface for `parent_hwnd`, leaving click-through state and
    /// parent subclass registration intact while the parent window remains open.
    pub(self) fn unregister_surface(&mut self, parent_hwnd: isize) -> Option<isize> {
        self.surfaces.remove(&parent_hwnd).map(|e| e.child_hwnd)
    }

    /// ABA-safe RAII child surface removal: removes only the surface if `parent_hwnd` still holds
    /// `token`, leaving click-through state and parent subclass registration intact.
    pub(self) fn unregister_surface_by_token(
        &mut self,
        parent_hwnd: isize,
        token: u64,
    ) -> Option<isize> {
        if self.surfaces.get(&parent_hwnd).is_none_or(|e| e.token != token) {
            return None;
        }
        self.surfaces.remove(&parent_hwnd).map(|e| e.child_hwnd)
    }

    /// Remove `child_hwnd` if it is still the registered child of `parent_hwnd`.
    pub(self) fn unregister_surface_by_child(&mut self, parent_hwnd: isize, child_hwnd: isize) -> bool {
        if self
            .surfaces
            .get(&parent_hwnd)
            .is_some_and(|entry| entry.child_hwnd == child_hwnd)
        {
            self.surfaces.remove(&parent_hwnd);
            true
        } else {
            false
        }
    }

    /// Unconditionally clear surface, click-through, window-lock, and subclass state for a destroyed parent HWND.
    pub(self) fn unregister_window(&mut self, parent_hwnd: isize) -> Option<isize> {
        self.click_through.remove(&parent_hwnd);
        self.window_locked.remove(&parent_hwnd);
        self.maximize_over_taskbar.remove(&parent_hwnd);
        self.resize_border_width.remove(&parent_hwnd);
        self.subclassed.remove(&parent_hwnd);
        self.surfaces.remove(&parent_hwnd).map(|e| e.child_hwnd)
    }

    pub(self) fn set_maximize_over_taskbar(&mut self, parent_hwnd: isize, enabled: bool) {
        if parent_hwnd == 0 {
            return;
        }
        if enabled {
            self.maximize_over_taskbar.insert(parent_hwnd);
        } else {
            self.maximize_over_taskbar.remove(&parent_hwnd);
        }
    }

    pub(self) fn is_maximize_over_taskbar(&self, parent_hwnd: isize) -> bool {
        parent_hwnd != 0 && self.maximize_over_taskbar.contains(&parent_hwnd)
    }

    pub(self) fn set_resize_border_width(&mut self, parent_hwnd: isize, width_px: u32) {
        if parent_hwnd == 0 {
            return;
        }
        self.resize_border_width.insert(parent_hwnd, super::clamp_resize_border_width(width_px));
    }

    pub(self) fn resize_border_width(&self, parent_hwnd: isize) -> Option<u32> {
        self.resize_border_width.get(&parent_hwnd).copied()
    }

    pub(self) fn set_window_lock(&mut self, parent_hwnd: isize, lock: super::WindowLock) {
        if parent_hwnd == 0 {
            return;
        }
        if lock.is_locked() {
            self.window_locked.insert(parent_hwnd, lock);
        } else {
            self.window_locked.remove(&parent_hwnd);
        }
    }

    pub(self) fn window_lock(&self, parent_hwnd: isize) -> super::WindowLock {
        if parent_hwnd == 0 {
            return super::WindowLock::default();
        }
        self.window_locked.get(&parent_hwnd).copied().unwrap_or_default()
    }

    pub(self) fn set_click_through(&mut self, parent_hwnd: isize, active: bool) {
        if parent_hwnd == 0 {
            return;
        }
        if active {
            self.click_through.entry(parent_hwnd).or_default().active = true;
        } else {
            self.click_through.remove(&parent_hwnd);
        }
    }

    /// Replace interactive overlay rectangles for `parent_hwnd`, returning whether click-through
    /// is currently active on `parent_hwnd`.
    pub(self) fn set_interactive_rects(
        &mut self,
        parent_hwnd: isize,
        rects: Vec<HitRect>,
    ) -> bool {
        if parent_hwnd == 0 {
            return false;
        }
        let state = self.click_through.entry(parent_hwnd).or_default();
        state.rects = rects;
        state.active
    }

    pub(self) fn is_click_through_active(&self, parent_hwnd: isize) -> bool {
        self.click_through
            .get(&parent_hwnd)
            .is_some_and(|state| state.active)
    }

    pub(self) fn any_click_through_active(&self) -> bool {
        self.click_through.values().any(|state| state.active)
    }

    pub(self) fn should_pass_through_client_px(
        &self,
        parent_hwnd: isize,
        client_x: i32,
        client_y: i32,
        dpi: u32,
    ) -> bool {
        let Some(state) = self.click_through.get(&parent_hwnd) else {
            return false;
        };
        if !state.active {
            return false;
        }
        let scale = dpi_scale_f32(dpi);
        let lx = client_x as f32 / scale;
        let ly = client_y as f32 / scale;
        !state.rects.iter().any(|r| r.contains(lx, ly))
    }
}

/// Which subsystem currently tracks a live top-level GPUI HWND.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(self) enum OwnerSource {
    Surface,
    Drag,
    ClickThrough,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnerEntry {
    hwnd: isize,
    surface: bool,
    drag: bool,
    click_through: bool,
}

/// Recency-ordered registry of live top-level GPUI HWNDs, replacing the `MAIN_HWND` singleton.
pub(self) struct OwnerHwndRegistry {
    entries: Vec<OwnerEntry>,
}

impl OwnerHwndRegistry {
    pub(self) fn new() -> Self {
        Self { entries: Vec::new() }
    }

    pub(self) fn register(&mut self, hwnd: isize, source: OwnerSource) {
        if hwnd == 0 {
            return;
        }
        let mut entry = if let Some(pos) = self.entries.iter().position(|e| e.hwnd == hwnd) {
            self.entries.remove(pos)
        } else {
            OwnerEntry { hwnd, surface: false, drag: false, click_through: false }
        };
        match source {
            OwnerSource::Surface => entry.surface = true,
            OwnerSource::Drag => entry.drag = true,
            OwnerSource::ClickThrough => entry.click_through = true,
        }
        self.entries.push(entry);
    }

    pub(self) fn unregister(&mut self, hwnd: isize, source: OwnerSource) {
        let Some(pos) = self.entries.iter().position(|e| e.hwnd == hwnd) else {
            return;
        };
        match source {
            OwnerSource::Surface => self.entries[pos].surface = false,
            OwnerSource::Drag => self.entries[pos].drag = false,
            OwnerSource::ClickThrough => self.entries[pos].click_through = false,
        }
        if !self.entries[pos].surface
            && !self.entries[pos].drag
            && !self.entries[pos].click_through
        {
            self.entries.remove(pos);
        }
    }

    pub(self) fn remove_window(&mut self, hwnd: isize) {
        self.entries.retain(|e| e.hwnd != hwnd);
    }

    /// Return `foreground` when it is a live registered application window, otherwise the
    /// most-recently registered live HWND passing `is_valid`, pruning dead entries.
    pub(self) fn fallback_owner(
        &mut self,
        foreground: Option<isize>,
        is_valid: impl Fn(isize) -> bool,
    ) -> Option<isize> {
        self.entries.retain(|e| is_valid(e.hwnd));
        if let Some(fg) = foreground
            && fg != 0
            && self.entries.iter().any(|e| e.hwnd == fg)
        {
            return Some(fg);
        }
        self.entries.last().map(|e| e.hwnd)
    }

    pub(self) fn live_hwnds(&self) -> Vec<isize> {
        self.entries.iter().map(|e| e.hwnd).collect()
    }
}

#[cfg(target_os = "windows")]
fn wide_literal(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{HitRect, OwnerHwndRegistry, OwnerSource, SurfaceRegistry, wide_literal};
    use super::super::SyncSnapshot;
    use super::{
        activation, assoc, capture, chrome, clipboard, dialogs, dpi, drag, firewall, tab_pointer,
        window_state,
    };
    use anyhow::{Context as _, Result, bail, ensure};
    use gpui_kit::{Context, Window};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use ref_core::update::{self, VerifiedRelease};
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::sync::{LazyLock, Mutex, Once};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT, ScreenToClient};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GWL_STYLE, GetClientRect,
        GetCursorPos, GetForegroundWindow, GetParent, GetWindowLongPtrW, GetWindowRect, HTBOTTOM,
        HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTCLOSE, HTLEFT, HTMAXBUTTON, HTMINBUTTON,
        HTNOWHERE, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HTTRANSPARENT, HWND_BOTTOM, IsWindow, IsZoomed,
        KillTimer, MA_NOACTIVATE, RegisterClassW, SC_MOVE, SC_SIZE, SIZE_MINIMIZED, SW_HIDE,
        SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOOWNERZORDER, SWP_NOREDRAW, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
        SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, ShowWindowAsync,
        WM_CAPTURECHANGED, WM_CHAR, WM_DEADCHAR, WM_DESTROY, WM_DPICHANGED, WM_ENTERSIZEMOVE,
        WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE,
        WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVING, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT,
        WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_SIZE, WM_SYSCHAR,
        WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_UNICHAR, WM_WINDOWPOSCHANGED,
        WM_WINDOWPOSCHANGING, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS,
        WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY, WS_EX_TRANSPARENT, WS_VISIBLE,
    };

    pub use chrome::render_window_controls;
    pub use dpi::log_window_dpi;
    pub use drag::DragHookGuard;
    pub use window_state::{load_window_bounds, save_window_bounds};
    #[allow(unused_imports)]
    pub use window_state::{
        ClampedWindowBounds, DisplayRect, SavedWindowState, clamp_bounds_to_displays,
        clamp_window_bounds, extract_window_bounds,
    };

    pub fn init_process() {
        dpi::init_process();
        assoc::register_if_normal_launch();
    }

    // Win32 GetTimeZoneInformation return codes (TIME_ZONE_ID_*).
    const TIME_ZONE_ID_UNKNOWN: u32 = 0;
    const TIME_ZONE_ID_STANDARD: u32 = 1;
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

    const CANVAS_SUBCLASS_ID: usize = 0x4D52_4356; // "MRCV"
    const CLICK_THROUGH_TIMER_ID: usize = 0x4D52_4354; // "MRCT"
    const CLICK_THROUGH_TIMER_MS: u32 = 16;

    pub type CanvasSurface = ref_canvas::windows::Surface;

    pub const UPDATE_FEED: &str = update::FEED_WINDOWS;
    pub const UPDATE_PLATFORM: &str = update::PLATFORM_WINDOWS;

    static WARN_HOTKEY: Once = Once::new();
    static WARN_FLAGS: Once = Once::new();
    static WARN_ROTATE_CURSOR: Once = Once::new();
    static REGISTER_CANVAS_CLASS: Once = Once::new();

    thread_local! {
        static SURFACES: RefCell<SurfaceRegistry> = RefCell::new(SurfaceRegistry::new());
    }

    static LIVE_OWNERS: LazyLock<Mutex<OwnerHwndRegistry>> =
        LazyLock::new(|| Mutex::new(OwnerHwndRegistry::new()));

    pub(in super) fn register_owner_hwnd(hwnd: isize, source: OwnerSource) {
        if let Ok(mut reg) = LIVE_OWNERS.lock() {
            reg.register(hwnd, source);
        }
    }

    pub(in super) fn unregister_owner_hwnd(hwnd: isize, source: OwnerSource) {
        if let Ok(mut reg) = LIVE_OWNERS.lock() {
            reg.unregister(hwnd, source);
        }
    }

    fn remove_owner_hwnd(hwnd: isize) {
        if let Ok(mut reg) = LIVE_OWNERS.lock() {
            reg.remove_window(hwnd);
        }
    }

    pub(in super) fn fallback_owner_hwnd_raw() -> Option<isize> {
        let fg = unsafe { GetForegroundWindow() } as isize;
        let foreground = (fg != 0).then_some(fg);
        let mut reg = LIVE_OWNERS.lock().ok()?;
        reg.fallback_owner(foreground, |raw| raw != 0 && unsafe { IsWindow(raw as HWND) } != 0)
    }

    /// Idempotently install `parent_subclass_proc` on `parent_raw` so click-through polling,
    /// child-surface resizing, and `WM_DESTROY`/`WM_NCDESTROY` cleanup run regardless of whether
    /// a DX12 child canvas surface is currently attached. Removed only in `WM_NCDESTROY`.
    pub(in super) fn ensure_parent_subclass(parent_raw: isize) -> bool {
        if parent_raw == 0 {
            return false;
        }
        if SURFACES.with(|reg| reg.borrow().is_subclassed(parent_raw)) {
            return true;
        }
        let parent_hwnd = parent_raw as HWND;
        if parent_hwnd.is_null() || unsafe { IsWindow(parent_hwnd) } == 0 {
            return false;
        }
        let ok = unsafe {
            SetWindowSubclass(parent_hwnd, Some(parent_subclass_proc), CANVAS_SUBCLASS_ID, 0)
        };
        if ok != 0 {
            SURFACES.with(|reg| {
                reg.borrow_mut().mark_subclassed(parent_raw);
            });
            true
        } else {
            false
        }
    }

    /// Return the currently registered live parent HWNDs in registration/recency order.
    #[allow(dead_code)]
    pub fn registered_window_hwnds() -> Vec<isize> {
        LIVE_OWNERS
            .lock()
            .map(|reg| {
                reg.live_hwnds()
                    .into_iter()
                    .filter(|&raw| raw != 0 && unsafe { IsWindow(raw as HWND) } != 0)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Extract the Win32 `HWND` numeric value for any GPUI [`Window`].
    pub fn window_hwnd_raw(window: &Window) -> Option<isize> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return None };
        let raw = handle.hwnd.get();
        (raw != 0).then_some(raw)
    }

    pub(in super) fn canvas_child_hwnd_raw(parent_hwnd: isize) -> Option<isize> {
        SURFACES.with(|reg| reg.borrow().child_hwnd(parent_hwnd))
    }

    // -----------------------------------------------------------------------
    // Tab pointer (tear-off / docking) façade — Wave 5 drag coordinator
    // -----------------------------------------------------------------------

    #[allow(unused_imports)] // Consumed by the Wave 5 drag coordinator through `platform`.
    pub use super::tab_pointer::{
        PointerCancel, PointerSample, TabPointerEvent, WindowMovePhase, WindowMoveSample,
        WindowProbe,
    };

    /// Process-wide pointer events for the tab drag coordinator (`workspace::drag`), which maps
    /// each `hwnd` to its `WindowId` and feeds `PointerFrame` samples to `TabDrag`.
    pub fn tab_pointer_events() -> async_channel::Receiver<tab_pointer::TabPointerEvent> {
        tab_pointer::events()
    }

    /// Start Win32 mouse capture and the 16 ms `GetCursorPos`/`VK_LBUTTON` poll for a held tab press
    /// or drag in `window`. Idempotent per process; the previous drag, if any, is stopped.
    pub fn begin_tab_pointer(window: &Window) -> bool {
        window_hwnd_raw(window).is_some_and(tab_pointer::begin)
    }

    /// Stop tracking (drop committed or cancelled): release capture and the poll timer once.
    pub fn end_tab_pointer() {
        tab_pointer::end();
    }

    /// Exclude the floating torn-off window from its own dock targets (`None` clears it). Call after
    /// the tear-off window exists, and again when it is destroyed.
    pub fn set_tab_pointer_exclude(window: Option<&Window>) {
        tab_pointer::set_exclude(window.and_then(window_hwnd_raw));
    }

    /// Observe native caption drags (`WM_MOVING`/`WM_EXITSIZEMOVE`) of a single-tab window so it can
    /// be docked by its titlebar while ordinary movement, maximize and Snap stay on GPUI's path.
    pub fn set_window_move_observation(window: &Window, enabled: bool) {
        if let Some(raw) = window_hwnd_raw(window) {
            tab_pointer::set_move_observation(raw, enabled);
        }
    }

    // -----------------------------------------------------------------------
    // Warm Explorer file/link handoff (pipe + mutex scoped by SID and config root)
    // -----------------------------------------------------------------------

    pub use super::activation::{WarmActivation, PendingActivations, WarmStart};

    /// Forward this launch's file/link targets to an already running MiRef over the SID/config-root
    /// scoped named pipe, or become the primary instance that listens for later launches.
    ///
    /// Keep a [`WarmStart::Primary`] guard for the process lifetime; exit on
    /// [`WarmStart::Forwarded`] **after** the primary acknowledged the handoff. [`WarmStart::Unavailable`]
    /// means this launch runs normally (screenshot/check/gallery/dev flags, or Win32 refused the objects).
    pub fn begin_warm_activation(items: &[WarmActivation]) -> WarmStart {
        // Same canonical config root the workspace manifest uses (honours MIREF_HOME; MIREF_SCREEN
        // runs never reach here because the handoff gate disables them).
        activation::begin(items, &crate::store::FileStore::config_root())
    }

    /// What a secondary launch left for this instance: file/link targets plus whether a plain
    /// second launch only asked for the window to come to the front. Drain on
    /// [`warm_activation_wake`] and once at startup, then route it through normal open routing.
    pub fn take_warm_activations() -> PendingActivations {
        activation::take_pending()
    }

    /// Wake signal fired when a secondary launch queued activations.
    pub fn warm_activation_wake() -> async_channel::Receiver<()> {
        activation::wake_receiver()
    }

    /// Whether any registered Windows window currently has overlay click-through enabled.
    #[allow(dead_code)]
    pub fn any_click_through_active() -> bool {
        SURFACES.with(|reg| reg.borrow().any_click_through_active())
    }

    fn should_pass_through_screen_pt(hwnd: HWND, screen_x: i32, screen_y: i32) -> bool {
        let mut pt = POINT { x: screen_x, y: screen_y };
        if unsafe { ScreenToClient(hwnd, &mut pt) } == 0 {
            return false;
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        SURFACES.with(|reg| {
            reg.borrow()
                .should_pass_through_client_px(hwnd as isize, pt.x, pt.y, dpi)
        })
    }

    fn sync_windows_click_through(hwnd: HWND) {
        if hwnd.is_null() {
            return;
        }
        let active = SURFACES.with(|reg| reg.borrow().is_click_through_active(hwnd as isize));
        let pass_through = if active {
            let mut pt = POINT { x: 0, y: 0 };
            if unsafe { GetCursorPos(&mut pt) } != 0 {
                should_pass_through_screen_pt(hwnd, pt.x, pt.y)
            } else {
                true
            }
        } else {
            false
        };
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        // GPUI presents through DirectComposition on a no-redirection HWND. Leave the
        // compositor styles intact and pair WS_EX_TRANSPARENT with WM_NCHITTEST below.
        let has_trans = (ex & (WS_EX_TRANSPARENT as isize)) != 0;
        if pass_through != has_trans {
            let next = if pass_through {
                ex | (WS_EX_TRANSPARENT as isize)
            } else {
                ex & !(WS_EX_TRANSPARENT as isize)
            };
            unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next) };
        }
    }

    /// Clear `WS_EX_TRANSPARENT` if currently set on `hwnd`.
    fn clear_click_through_style(hwnd: HWND) {
        if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
            return;
        }
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        if (ex & (WS_EX_TRANSPARENT as isize)) != 0 {
            unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_TRANSPARENT as isize)) };
        }
    }

    /// RAII guard owning one window's attached DX12 child surface and its child drag registration.
    /// Dropping it tears down only this window's child surface, leaving the parent subclass and
    /// any active click-through or drag state intact until `WM_DESTROY`/`WM_NCDESTROY`.
    #[allow(dead_code)]
    pub struct WindowSurfaceGuard {
        parent_hwnd: isize,
        token: u64,
    }

    impl Drop for WindowSurfaceGuard {
        fn drop(&mut self) {
            if self.parent_hwnd == 0 || self.token == 0 {
                return;
            }
            let child_raw = SURFACES.with(|reg| {
                reg.borrow_mut()
                    .unregister_surface_by_token(self.parent_hwnd, self.token)
            });
            let Some(child_raw) = child_raw else {
                return;
            };
            teardown_child_surface(self.parent_hwnd, child_raw);
            unregister_owner_hwnd(self.parent_hwnd, OwnerSource::Surface);
        }
    }

    fn teardown_child_surface(parent_raw: isize, child_raw: isize) {
        let child_hwnd = child_raw as HWND;
        drag::unregister_child_hwnd(parent_raw, child_raw);
        if !child_hwnd.is_null() && unsafe { IsWindow(child_hwnd) } != 0 {
            unsafe { DestroyWindow(child_hwnd) };
        }
    }

    // -----------------------------------------------------------------------
    // Canvas host & window chrome
    // -----------------------------------------------------------------------

    /// Syncs `child_hwnd` to cover the exact client rectangle of `parent_hwnd`, ordered at the bottom
    /// of any child windows (gpui's topmost DirectComposition target composites above all child HWNDs).
    unsafe fn resize_child_to_parent(parent_hwnd: HWND, child_hwnd: HWND) {
        if parent_hwnd.is_null() || child_hwnd.is_null() {
            return;
        }
        let mut parent_rc: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(parent_hwnd, &mut parent_rc) } == 0 {
            return;
        }
        let w = (parent_rc.right - parent_rc.left).max(1);
        let h = (parent_rc.bottom - parent_rc.top).max(1);
        let mut child_rc: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(child_hwnd, &mut child_rc) } != 0
            && (child_rc.right - child_rc.left) == w
            && (child_rc.bottom - child_rc.top) == h
        {
            return;
        }
        unsafe {
            SetWindowPos(
                child_hwnd,
                HWND_BOTTOM,
                0,
                0,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOREDRAW,
            );
        }
    }

    unsafe extern "system" fn canvas_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_NCDESTROY => {
                let parent = unsafe { GetParent(hwnd) };
                if !parent.is_null() {
                    let parent_raw = parent as isize;
                    let child_raw = hwnd as isize;
                    SURFACES.with(|reg| {
                        reg.borrow_mut().unregister_surface_by_child(parent_raw, child_raw);
                    });
                    drag::unregister_child_hwnd(parent_raw, child_raw);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            // Every hit-test falls through to the parent gpui window, matching macOS CanvasView hitTest: -> nil.
            WM_NCHITTEST => HTTRANSPARENT as LRESULT,
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_SETFOCUS => {
                let parent = unsafe { GetParent(hwnd) };
                if !parent.is_null() {
                    unsafe { SetFocus(parent) };
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
                unsafe {
                    BeginPaint(hwnd, &mut ps);
                    EndPaint(hwnd, &ps);
                }
                0
            }
            // Forward any stray pointer or keyboard messages directly to gpui's parent HWND.
            // The child sits at (0, 0) of the parent's client area, so client coordinates match 1:1.
            WM_MOUSEMOVE
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_MBUTTONDBLCLK
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
            | WM_KEYDOWN
            | WM_KEYUP
            | WM_SYSKEYDOWN
            | WM_SYSKEYUP
            | WM_CHAR
            | WM_DEADCHAR
            | WM_SYSCHAR
            | WM_UNICHAR => {
                let parent = unsafe { GetParent(hwnd) };
                if !parent.is_null() {
                    unsafe { SendMessageW(parent, msg, wparam, lparam) }
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    unsafe extern "system" fn parent_subclass_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        uid_subclass: usize,
        _dw_ref_data: usize,
    ) -> LRESULT {
        let parent_raw = hwnd as isize;
        // Tab pointer teardown runs while the HWND is still alive so capture/timer are released.
        if msg == WM_DESTROY {
            tab_pointer::on_window_destroyed(parent_raw);
            super::levels::forget(parent_raw);
            let _ = unsafe { KillTimer(hwnd, CLICK_THROUGH_TIMER_ID) };
            SURFACES.with(|reg| {
                let mut reg = reg.borrow_mut();
                reg.set_click_through(parent_raw, false);
                reg.set_window_lock(parent_raw, super::super::WindowLock::default());
            });
            clear_click_through_style(hwnd);
            // Revoke OLE targets while both parent and child HWNDs are still valid.
            drag::unregister_window_hwnd(parent_raw);
            remove_owner_hwnd(parent_raw);
            window_state::forget_window_state(parent_raw);
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        if msg == WM_NCDESTROY {
            tab_pointer::on_window_destroyed(parent_raw);
            super::levels::forget(parent_raw);
            let _ = unsafe { KillTimer(hwnd, CLICK_THROUGH_TIMER_ID) };
            SURFACES.with(|reg| {
                reg.borrow_mut().unregister_window(parent_raw);
            });
            drag::unregister_window_hwnd(parent_raw);
            remove_owner_hwnd(parent_raw);
            window_state::forget_window_state(parent_raw);
            unsafe { RemoveWindowSubclass(hwnd, Some(parent_subclass_proc), uid_subclass) };
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        if msg == WM_TIMER && wparam == tab_pointer::TIMER_ID {
            // 16 ms held-tab poll: samples the cursor without entering a Win32 modal move loop.
            tab_pointer::on_timer(parent_raw);
            return 0;
        }
        if msg == WM_TIMER && wparam == CLICK_THROUGH_TIMER_ID {
            sync_windows_click_through(hwnd);
            return 0;
        }
        if msg == WM_CAPTURECHANGED {
            // GPUI releases capture immediately before dispatching WM_LBUTTONUP, so this is the
            // tab drag's release unless capture was stolen while the button is still held.
            tab_pointer::on_capture_changed(parent_raw, wparam as isize);
        }
        if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && wparam == VK_ESCAPE as usize {
            if tab_pointer::on_escape(parent_raw) {
                return 0;
            }
        }
        if msg == WM_ENTERSIZEMOVE {
            // Native caption drag of a single-tab window (Snap and double-click zoom preserved):
            // report the move so the workspace can hit-test strips beneath it. A border resize is
            // bracketed by the same messages but sends no WM_MOVING, so the gesture starts there and
            // only a tracked move reports Started/Ended.
            tab_pointer::on_window_move(parent_raw, tab_pointer::MoveMessage::Entered, None);
        } else if msg == WM_MOVING {
            let proposed = if lparam == 0 {
                None
            } else {
                let rect = unsafe { *(lparam as *const RECT) };
                Some([rect.left, rect.top, rect.right, rect.bottom])
            };
            tab_pointer::on_window_move(parent_raw, tab_pointer::MoveMessage::Moving, proposed);
        } else if msg == WM_EXITSIZEMOVE {
            tab_pointer::on_window_move(parent_raw, tab_pointer::MoveMessage::Exited, None);
        }
        if msg == WM_WINDOWPOSCHANGING && super::levels::is_bottom(parent_raw) {
            // SAFETY: `lparam` is the `WINDOWPOS*` of this message.
            unsafe { super::levels::force_bottom(lparam) };
        }
        if msg == WM_SYSCOMMAND {
            use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SC_MAXIMIZE, SC_RESTORE};
            const _: () = assert!(SC_SIZE as usize == super::super::SC_CMD_SIZE);
            const _: () = assert!(SC_MOVE as usize == super::super::SC_CMD_MOVE);
            const _: () = assert!(SC_MAXIMIZE as usize == super::super::SC_CMD_MAXIMIZE);
            const _: () = assert!(SC_RESTORE as usize == super::super::SC_CMD_RESTORE);
            let cmd = wparam & 0xFFF0;
            let lock = SURFACES.with(|reg| reg.borrow().window_lock(parent_raw));
            if super::super::block_syscommand(
                cmd,
                lock,
                unsafe { IsIconic(hwnd) } != 0,
                unsafe { IsZoomed(hwnd) } != 0,
            ) {
                return 0;
            }
        }
        if msg == WM_NCHITTEST {
            let active = SURFACES.with(|reg| reg.borrow().is_click_through_active(parent_raw));
            if active {
                let sx = (lparam & 0xFFFF) as i16 as i32;
                let sy = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                if should_pass_through_screen_pt(hwnd, sx, sy) {
                    return HTTRANSPARENT as LRESULT;
                }
            }
        }
        let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_GETMINMAXINFO
            && lparam != 0
            && SURFACES.with(|reg| reg.borrow().is_maximize_over_taskbar(parent_raw))
        {
            use windows_sys::Win32::Graphics::Gdi::{
                GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            };
            use windows_sys::Win32::UI::WindowsAndMessaging::MINMAXINFO;
            let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            if !mon.is_null() {
                let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
                info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if unsafe { GetMonitorInfoW(mon, &mut info) } != 0 {
                    let (pos, size) = super::super::win_helpers::maximize_minmax_rect(
                        [info.rcMonitor.left, info.rcMonitor.top, info.rcMonitor.right, info.rcMonitor.bottom],
                        [info.rcWork.left, info.rcWork.top, info.rcWork.right, info.rcWork.bottom],
                        true,
                    );
                    let mmi = unsafe { &mut *(lparam as *mut MINMAXINFO) };
                    mmi.ptMaxPosition = POINT { x: pos[0], y: pos[1] };
                    mmi.ptMaxSize = POINT { x: size[0], y: size[1] };
                }
            }
        }
        if msg == WM_NCHITTEST {
            // One resolution for the lock, the configured resize band and the app-drawn caption
            // buttons (`resolve_hit_test`): a caption button always wins over the resize band, a
            // locked window reports the client for drag/resize, and a native sizing-border hit is
            // never turned into `HTCLIENT` (which left the outer frame dead when the configured
            // band was thinner than the frame).
            let native = hit_test_from_code(result as u32);
            let lock = SURFACES.with(|reg| reg.borrow().window_lock(parent_raw));
            let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let rect = if unsafe { GetWindowRect(hwnd, &mut rc) } != 0 {
                [rc.left, rc.top, rc.right, rc.bottom]
            } else {
                [0, 0, 0, 0]
            };
            let border_px = SURFACES.with(|reg| reg.borrow().resize_border_width(parent_raw)).map_or(0, |logical| {
                let scale = super::dpi_scale_f32(unsafe { GetDpiForWindow(hwnd) });
                (logical as f32 * scale).round().max(1.0) as i32
            });
            let sx = (lparam & 0xFFFF) as i16 as i32;
            let sy = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let resolved = super::super::resolve_hit_test(
                native,
                lock,
                unsafe { IsZoomed(hwnd) } != 0,
                rect,
                [sx, sy],
                border_px,
            );
            if resolved != native {
                return hit_test_code(resolved);
            }
        }
        if (msg == WM_SIZE && wparam != SIZE_MINIMIZED as usize)
            || msg == WM_WINDOWPOSCHANGED
            || msg == WM_DPICHANGED
        {
            if let Some(child_raw) = canvas_child_hwnd_raw(parent_raw) {
                unsafe { resize_child_to_parent(hwnd, child_raw as HWND) };
            }
            if msg == WM_DPICHANGED
                && SURFACES.with(|reg| reg.borrow().is_click_through_active(parent_raw))
            {
                sync_windows_click_through(hwnd);
            }
        }
        result
    }

    fn attach_canvas_inner(window: &Window) -> Result<(CanvasSurface, WindowSurfaceGuard), String> {
        let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return Err("Not a Win32 window".into());
        };
        let parent_raw = handle.hwnd.get();
        if parent_raw == 0 {
            return Err("Null Win32 parent HWND".into());
        }
        let parent_hwnd = parent_raw as HWND;
        let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class_name = wide_literal("MiRefCanvasHost");

        REGISTER_CANVAS_CLASS.call_once(|| {
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(canvas_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            unsafe { RegisterClassW(&wc) };
        });

        let mut rc: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(parent_hwnd, &mut rc) };
        let width = (rc.right - rc.left).max(1);
        let height = (rc.bottom - rc.top).max(1);
        let dpi = unsafe { GetDpiForWindow(parent_hwnd) };

        let child_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                0,
                0,
                width,
                height,
                parent_hwnd,
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            )
        };
        if child_hwnd.is_null() {
            let err = std::io::Error::last_os_error();
            return Err(format!("CreateWindowExW(MiRefCanvasHost) failed: {err}"));
        }

        unsafe {
            SetWindowPos(
                child_hwnd,
                HWND_BOTTOM,
                0,
                0,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOREDRAW,
            );
        }
        if !ensure_parent_subclass(parent_raw) {
            unsafe { DestroyWindow(child_hwnd) };
            return Err("SetWindowSubclass(MiRefCanvasHost) failed".into());
        }

        let child_raw = child_hwnd as isize;
        let (token, replaced_child) = SURFACES
            .with(|reg| reg.borrow_mut().register_surface(parent_raw, child_raw))
            .ok_or_else(|| "Could not register Windows canvas surface".to_owned())?;
        if let Some(old_child) = replaced_child {
            drag::unregister_child_hwnd(parent_raw, old_child);
            if unsafe { IsWindow(old_child as HWND) } != 0 {
                unsafe { DestroyWindow(old_child as HWND) };
            }
        }
        register_owner_hwnd(parent_raw, OwnerSource::Surface);
        drag::register_child_hwnd(parent_raw, child_raw);

        eprintln!(
            "miref: attached Windows canvas child HWND={:?} under parent HWND={:?} ({}x{}, dpi={})",
            child_hwnd, parent_hwnd, width, height, dpi
        );

        let surface = CanvasSurface {
            hwnd: child_raw,
            hinstance: hinstance as isize,
            width: width as u32,
            height: height as u32,
        };
        Ok((surface, WindowSurfaceGuard { parent_hwnd: parent_raw, token }))
    }

    /// Attach a per-window DX12 child surface beneath GPUI's host window and return an RAII guard
    /// that cleans up the child surface, subclass, click-through timer, and drag hook on drop.
    #[allow(dead_code)]
    pub fn attach_canvas_guarded(
        window: &Window,
    ) -> Result<(CanvasSurface, WindowSurfaceGuard), String> {
        attach_canvas_inner(window)
    }

    /// Attach a per-window DX12 child surface beneath GPUI's host window; lifetime is automatically
    /// torn down when the parent HWND receives `WM_DESTROY`/`WM_NCDESTROY`.
    pub fn attach_canvas(window: &Window) -> Result<CanvasSurface, String> {
        let (surface, guard) = attach_canvas_inner(window)?;
        // Ownership transfers to `parent_subclass_proc`'s `WM_DESTROY`/`WM_NCDESTROY` cleanup
        // for callers using the legacy unguarded `attach_canvas` signature.
        std::mem::forget(guard);
        Ok(surface)
    }

    /// Explicitly detach a window's DX12 child surface before `WM_NCDESTROY`, leaving the parent
    /// subclass and any click-through or drag state intact while the window remains open.
    #[allow(dead_code)]
    pub fn detach_canvas(window: &Window) {
        let Some(parent_raw) = window_hwnd_raw(window) else { return };
        let child_raw = SURFACES.with(|reg| reg.borrow_mut().unregister_surface(parent_raw));
        if let Some(child_raw) = child_raw {
            teardown_child_surface(parent_raw, child_raw);
        }
        unregister_owner_hwnd(parent_raw, OwnerSource::Surface);
    }

    /// Ensures this window's canvas child HWND matches its parent window's client rectangle, and
    /// repairs top-level chrome styles if a fullscreen/restore round trip dropped them.
    pub fn sync_canvas_bounds(window: &Window) {
        let Some(parent_raw) = window_hwnd_raw(window) else { return };
        ensure_chrome_styles(parent_raw as HWND, window.is_fullscreen());
        let Some(child_raw) = canvas_child_hwnd_raw(parent_raw) else { return };
        unsafe { resize_child_to_parent(parent_raw as HWND, child_raw as HWND) };
    }

    pub fn set_window_buttons(_window: &Window, _hidden: bool) {}

    /// Windows 11: ask DWM for round or square corners (`DWMWA_WINDOW_CORNER_PREFERENCE`, `#119`)
    /// and suppress the DWM window border in square mode (`DWMWA_BORDER_COLOR = DWMWA_COLOR_NONE`).
    /// DWM squares rounded windows itself while maximized. Older Windows ignores these attributes.
    pub fn set_rounded_corners(window: &Window, rounded: bool) {
        use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
        const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
        const DWMWA_BORDER_COLOR: u32 = 34;
        let corner: i32 = super::super::win_helpers::dwm_corner_preference(rounded);
        let border_color: u32 = super::super::win_helpers::dwm_border_color(rounded);
        let Some(raw) = window_hwnd_raw(window) else { return };
        // SAFETY: `raw` is this live window's HWND and both attributes take 4-byte values.
        unsafe {
            DwmSetWindowAttribute(
                raw as HWND,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner).cast(),
                std::mem::size_of::<i32>() as u32,
            );
            DwmSetWindowAttribute(
                raw as HWND,
                DWMWA_BORDER_COLOR,
                (&raw const border_color).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    #[allow(dead_code)]
    pub fn set_window_corners(window: &Window) {
        set_rounded_corners(window, true);
    }

    /// Configure whether maximizing `window` covers the taskbar (`WM_GETMINMAXINFO`, `#130`).
    pub fn set_maximize_over_taskbar(window: &Window, over_taskbar: bool) {
        let Some(parent_raw) = window_hwnd_raw(window) else { return };
        if over_taskbar && !ensure_parent_subclass(parent_raw) {
            return;
        }
        SURFACES.with(|reg| reg.borrow_mut().set_maximize_over_taskbar(parent_raw, over_taskbar));
        let hwnd = parent_raw as HWND;
        if unsafe { IsZoomed(hwnd) != 0 } {
            // Re-maximize so the updated WM_GETMINMAXINFO takes effect immediately.
            unsafe {
                ShowWindow(hwnd, SW_RESTORE);
                ShowWindow(hwnd, SW_MAXIMIZE);
            }
        }
    }

    /// Configure the outer edge resize hit-test band in logical DIPs (`WM_NCHITTEST`, `#133`).
    pub fn set_resize_border_width(window: &Window, width_px: u32) {
        let Some(parent_raw) = window_hwnd_raw(window) else { return };
        if !ensure_parent_subclass(parent_raw) {
            return;
        }
        // A window without `WS_THICKFRAME` ignores every sizing-border hit test, so repair the
        // chrome styles before installing the band.
        ensure_chrome_styles(parent_raw as HWND, window.is_fullscreen());
        SURFACES.with(|reg| reg.borrow_mut().set_resize_border_width(parent_raw, width_px));
    }

    /// Bring `window` to the foreground and focus it (`focusOnDrop`, `#128`).
    pub fn focus_window(window: &Window) {
        let Some(raw) = window_hwnd_raw(window) else { return };
        let hwnd = raw as HWND;
        // SAFETY: live HWND on the UI thread.
        unsafe {
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
        }
    }

    pub fn take_platform_notice() -> Option<String> {
        None
    }

    pub fn sync_pur_assoc(file_assoc: bool, thumbnails: bool) -> std::result::Result<(), String> {
        assoc::sync_pur_assoc(file_assoc, thumbnails).map_err(|e| e.to_string())
    }

    pub fn list_app_windows() -> Vec<ref_core::modes::AppWindow> {
        super::levels::list_app_windows()
    }

    /// Whether the window is iconic (minimized): `IsWindowVisible` stays true, GPUI reports hidden.
    pub fn window_minimized(window: &Window) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsIconic;
        let Some(raw) = window_hwnd_raw(window) else { return false };
        // SAFETY: the handle comes from a live Window on the UI thread.
        unsafe { IsIconic(raw as HWND) != 0 }
    }

    /// Whether the window is maximized (`IsZoomed` or GPUI state).
    pub fn window_is_maximized(window: &Window) -> bool {
        window_hwnd_raw(window).is_some_and(|raw| unsafe { IsZoomed(raw as HWND) != 0 })
            || window.is_maximized()
    }

    /// Toggle Windows maximize/restore cleanly (`ShowWindowAsync` avoids modal re-entrancy).
    pub fn toggle_maximize_window(window: &Window, _cx: &mut gpui_kit::App) {
        if window.is_fullscreen() {
            window.toggle_fullscreen();
            if let Some(raw) = window_hwnd_raw(window) {
                ensure_chrome_styles(raw as HWND, window.is_fullscreen());
            }
            return;
        }
        let Some(raw) = window_hwnd_raw(window) else {
            window.zoom_window();
            return;
        };
        let hwnd = raw as HWND;
        ensure_chrome_styles(hwnd, window.is_fullscreen());
        let cmd = if unsafe { IsZoomed(hwnd) != 0 } { SW_RESTORE } else { SW_MAXIMIZE };
        unsafe { ShowWindowAsync(hwnd, cmd) };
    }

    /// Minimize to the taskbar after re-asserting `WS_MINIMIZEBOX`: Windows neither minimizes nor
    /// reports `IsIconic` for a window without it, so a style lost in a fullscreen round trip makes
    /// the in-app Minimize action silently do nothing.
    pub fn minimize_window(window: &Window) {
        let Some(raw) = window_hwnd_raw(window) else {
            window.minimize_window();
            return;
        };
        let hwnd = raw as HWND;
        ensure_chrome_styles(hwnd, window.is_fullscreen());
        unsafe { ShowWindowAsync(hwnd, SW_MINIMIZE) };
    }

    /// Re-assert the window styles a frameless top-level window needs for mouse resize and minimize
    /// (`WS_THICKFRAME` / `WS_MINIMIZEBOX` and friends, see [`super::super::chrome_style_bits`]).
    /// Popups and tool windows (per-image overlays) keep their borderless style.
    fn ensure_chrome_styles(hwnd: HWND, fullscreen: bool) {
        if hwnd.is_null() || fullscreen || unsafe { IsWindow(hwnd) } == 0 {
            return;
        }
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        let Some(next) = super::super::chrome_style_bits(style, ex_style) else { return };
        unsafe { SetWindowLongPtrW(hwnd, GWL_STYLE, next as isize) };
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
        };
    }

    /// `WM_NCHITTEST` code → platform-neutral [`super::super::HitTest`].
    fn hit_test_from_code(code: u32) -> super::super::HitTest {
        use super::super::HitTest;
        match code {
            HTCLIENT => HitTest::Client,
            HTCAPTION => HitTest::Caption,
            HTMINBUTTON => HitTest::Minimize,
            HTMAXBUTTON => HitTest::Maximize,
            HTCLOSE => HitTest::Close,
            HTLEFT => HitTest::Left,
            HTRIGHT => HitTest::Right,
            HTTOP => HitTest::Top,
            HTBOTTOM => HitTest::Bottom,
            HTTOPLEFT => HitTest::TopLeft,
            HTTOPRIGHT => HitTest::TopRight,
            HTBOTTOMLEFT => HitTest::BottomLeft,
            HTBOTTOMRIGHT => HitTest::BottomRight,
            _ => HitTest::Other,
        }
    }

    /// Platform-neutral [`super::super::HitTest`] → `WM_NCHITTEST` code.
    fn hit_test_code(hit: super::super::HitTest) -> LRESULT {
        use super::super::HitTest;
        let code = match hit {
            HitTest::Client => HTCLIENT,
            HitTest::Caption => HTCAPTION,
            HitTest::Minimize => HTMINBUTTON,
            HitTest::Maximize => HTMAXBUTTON,
            HitTest::Close => HTCLOSE,
            HitTest::Left => HTLEFT,
            HitTest::Right => HTRIGHT,
            HitTest::Top => HTTOP,
            HitTest::Bottom => HTBOTTOM,
            HitTest::TopLeft => HTTOPLEFT,
            HitTest::TopRight => HTTOPRIGHT,
            HitTest::BottomLeft => HTBOTTOMLEFT,
            HitTest::BottomRight => HTBOTTOMRIGHT,
            HitTest::Other => HTNOWHERE,
        };
        code as LRESULT
    }

    /// Lock or unlock Win32 caption dragging, border resizing and (when explicit) restore via the parent subclass.
    pub fn set_window_lock(window: &Window, lock: super::super::WindowLock) {
        let Some(parent_raw) = window_hwnd_raw(window) else { return };
        if lock.is_locked() && !ensure_parent_subclass(parent_raw) {
            return;
        }
        SURFACES.with(|reg| reg.borrow_mut().set_window_lock(parent_raw, lock));
    }

    /// Visible work area (`[x, y, w, h]` in logical DIPs) of the monitor hosting `window`.
    pub fn window_work_area(window: &Window, cx: &gpui_kit::App) -> Option<[f32; 4]> {
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        };
        if let Some(raw) = window_hwnd_raw(window) {
            let hwnd = raw as HWND;
            let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            if !mon.is_null() {
                let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
                info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if unsafe { GetMonitorInfoW(mon, &mut info) } != 0 {
                    let scale = super::dpi_scale_f32(unsafe { GetDpiForWindow(hwnd) });
                    let w = (info.rcWork.right - info.rcWork.left) as f32 / scale;
                    let h = (info.rcWork.bottom - info.rcWork.top) as f32 / scale;
                    if w > 0.0 && h > 0.0 {
                        return Some([
                            info.rcWork.left as f32 / scale,
                            info.rcWork.top as f32 / scale,
                            w,
                            h,
                        ]);
                    }
                }
            }
        }
        cx.displays().into_iter().next().map(|d| {
            let v = d.visible_bounds();
            [
                f32::from(v.origin.x),
                f32::from(v.origin.y),
                f32::from(v.size.width),
                f32::from(v.size.height),
            ]
        })
    }

    /// Move and resize `window` to logical DIP rectangle `[x, y, w, h]`.
    pub fn set_window_frame(window: &Window, rect: [f32; 4], cx: &mut gpui_kit::App) {
        if !rect.iter().all(|v| v.is_finite()) || rect[2] < 1.0 || rect[3] < 1.0 {
            return;
        }
        let Some(raw) = window_hwnd_raw(window) else { return };
        cx.defer(move |_| {
            let hwnd = raw as HWND;
            unsafe {
                if IsWindow(hwnd) == 0 {
                    return;
                }
                if IsZoomed(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                let scale = super::dpi_scale_f32(GetDpiForWindow(hwnd));
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    (rect[0] * scale).round() as i32,
                    (rect[1] * scale).round() as i32,
                    (rect[2] * scale).round().max(1.0) as i32,
                    (rect[3] * scale).round().max(1.0) as i32,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        });
    }

    pub fn set_window_flags(
        window: &Window,
        level: ref_core::modes::WindowLevel,
        transparent: bool,
        click_through: bool,
        opacity: f64,
    ) {
        if transparent || (opacity - 1.0).abs() > f64::EPSILON {
            WARN_FLAGS.call_once(|| {
                eprintln!("miref: window overlay/transparency flags not yet on Windows");
            });
        }
        let Some(parent_raw) = window_hwnd_raw(window) else { return };
        let hwnd = parent_raw as HWND;
        if matches!(level, ref_core::modes::WindowLevel::Bottom) && !ensure_parent_subclass(parent_raw) {
            eprintln!("miref: could not install window-level subclass on HWND={hwnd:?}");
            super::levels::forget(parent_raw);
        } else {
            super::levels::apply(parent_raw, level);
        }
        if click_through {
            if !ensure_parent_subclass(parent_raw) {
                eprintln!(
                    "miref: could not install click-through subclass on HWND={hwnd:?}; skipping click-through"
                );
                return;
            }
            SURFACES.with(|reg| reg.borrow_mut().set_click_through(parent_raw, true));
            register_owner_hwnd(parent_raw, OwnerSource::ClickThrough);
            unsafe { SetTimer(hwnd, CLICK_THROUGH_TIMER_ID, CLICK_THROUGH_TIMER_MS, None) };
        } else {
            SURFACES.with(|reg| reg.borrow_mut().set_click_through(parent_raw, false));
            unregister_owner_hwnd(parent_raw, OwnerSource::ClickThrough);
            let _ = unsafe { KillTimer(hwnd, CLICK_THROUGH_TIMER_ID) };
        }
        sync_windows_click_through(hwnd);
    }

    pub fn set_overlay_interactive_rects(
        window: &Window,
        rects: Vec<super::super::InteractiveRect>,
    ) {
        let Some(parent_raw) = window_hwnd_raw(window) else { return };
        let hwnd = parent_raw as HWND;
        let _ = ensure_parent_subclass(parent_raw);
        let hit_rects: Vec<HitRect> = rects
            .into_iter()
            .map(|r| HitRect { x: r.x, y: r.y, width: r.width, height: r.height })
            .collect();
        let active = SURFACES
            .with(|reg| reg.borrow_mut().set_interactive_rects(parent_raw, hit_rects));
        if active {
            sync_windows_click_through(hwnd);
        }
    }

    pub fn init_click_through_hotkey(_tx: async_channel::Sender<()>) {
        WARN_HOTKEY.call_once(|| {
            eprintln!("miref: global click-through hotkey not yet on Windows");
        });
    }

    pub fn set_click_through_hotkey(active: bool) {
        if active {
            WARN_HOTKEY.call_once(|| {
                eprintln!("miref: global click-through hotkey not yet on Windows");
            });
        }
    }

    pub fn set_rotate_cursor(angle_deg: Option<f64>) {
        if angle_deg.is_some() {
            WARN_ROTATE_CURSOR.call_once(|| {
                eprintln!("miref: custom rotate cursor not yet on Windows");
            });
        }
    }

    // -----------------------------------------------------------------------
    // Drag-and-drop, clipboard, dialogs & firewall (delegated to submodules)
    // -----------------------------------------------------------------------

    pub fn read_clipboard() -> SyncSnapshot {
        clipboard::read_clipboard()
    }

    pub fn write_clipboard_text(text: String, _cx: &mut Context<crate::Studio>) {
        clipboard::write_clipboard_text(&text);
    }

    /// The system clipboard sequence number: it moves whenever any app writes the clipboard.
    pub fn clipboard_change_count() -> u64 {
        u64::from(unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() })
    }

    /// Windows decodes HEIC through WIC on import; the clipboard rendition stays the Rust decoders' only.
    pub fn native_compat_png(_bytes: &[u8], _side: u32) -> Option<Vec<u8>> {
        None
    }

    pub fn write_clipboard_image(
        text: String,
        mime: String,
        bytes: Vec<u8>,
        compat: Option<Vec<u8>>,
        _cx: &mut Context<crate::Studio>,
    ) {
        clipboard::write_clipboard_image(&text, &mime, &bytes, compat.as_deref());
    }

    pub fn write_clipboard_rich(
        text: String,
        png: Option<Vec<u8>>,
        _cx: &mut Context<crate::Studio>,
    ) {
        clipboard::write_clipboard_rich(&text, png.as_deref());
    }

    /// Put staged file paths on the Windows clipboard as `CF_HDROP` (`DROPFILES`, `#113`).
    pub fn write_clipboard_file_paths(paths: &[PathBuf]) -> std::result::Result<(), String> {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
        };
        use windows::Win32::System::Memory::{
            GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
        };
        use windows::Win32::System::Ole::CF_HDROP;
        use windows::core::Owned;

        if paths.is_empty() {
            return Err("No file paths to copy".into());
        }
        let payload = super::super::encode_cf_hdrop(paths);
        let mut opened = false;
        for attempt in 0..6 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                opened = true;
                break;
            }
            if attempt + 1 < 6 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if !opened {
            return Err("Could not open Windows clipboard".into());
        }
        struct ClipGuard;
        impl Drop for ClipGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseClipboard();
                }
            }
        }
        let _guard = ClipGuard;
        unsafe { EmptyClipboard() }.map_err(|e| format!("EmptyClipboard failed: {e}"))?;
        let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, payload.len()) }
            .map(|g| unsafe { Owned::new(g) })
            .map_err(|e| format!("GlobalAlloc(CF_HDROP) failed: {e}"))?;
        let ptr = unsafe { GlobalLock(*global) };
        if ptr.is_null() {
            return Err("GlobalLock(CF_HDROP) failed".into());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(payload.as_ptr(), ptr.cast::<u8>(), payload.len());
            let _ = GlobalUnlock(*global);
        }
        match unsafe { SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(global.0))) } {
            Ok(_) => {
                // Windows owns the HGLOBAL after a successful SetClipboardData.
                std::mem::forget(global);
                Ok(())
            }
            Err(e) => Err(format!("SetClipboardData(CF_HDROP) failed: {e}")),
        }
    }

    /// Query the live client-area top-left origin in global logical DIP coordinates.
    pub fn content_screen_origin(window: &Window) -> Option<[f64; 2]> {
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        let hwnd = window_hwnd_raw(window)? as HWND;
        let mut pt = POINT { x: 0, y: 0 };
        if unsafe { ClientToScreen(hwnd, &mut pt) } == 0 {
            return None;
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let scale = f64::from(super::dpi_scale_f32(dpi)).max(1.0);
        Some([f64::from(pt.x) / scale, f64::from(pt.y) / scale])
    }

    /// Sample one 1×1 screen pixel at window-local logical DIPs relative to `window` (`#43`).
    /// Converts directly through `ClientToScreen(hwnd, (0, 0))` + `GetDpiForWindow(hwnd)` so
    /// mixed-DPI multi-monitor setups sample the exact physical pixel.
    pub fn sample_screen_pixel_for_window(
        window: &Window,
        local_logical: [f64; 2],
    ) -> super::super::ScreenPixelSample {
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        let Some(raw) = window_hwnd_raw(window) else {
            return super::super::ScreenPixelSample::Unavailable;
        };
        let hwnd = raw as HWND;
        let mut origin = POINT { x: 0, y: 0 };
        if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
            return super::super::ScreenPixelSample::Unavailable;
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let scale = f64::from(super::dpi_scale_f32(dpi)).max(1.0);
        let Some([px_f, py_f]) = super::super::window_local_to_screen_point(
            [f64::from(origin.x), f64::from(origin.y)],
            local_logical,
            scale,
        ) else {
            return super::super::ScreenPixelSample::Unavailable;
        };
        sample_screen_pixel_physical(px_f.round() as i32, py_f.round() as i32)
    }

    /// Sample one 1×1 screen pixel at global logical point `[x, y]` via GDI `BitBlt` (`#43`).
    pub fn sample_screen_pixel(global_logical: [f64; 2]) -> super::super::ScreenPixelSample {
        use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};

        let approx_pt = POINT {
            x: global_logical[0].round() as i32,
            y: global_logical[1].round() as i32,
        };
        let dpi = unsafe {
            let mon = MonitorFromPoint(approx_pt, MONITOR_DEFAULTTONEAREST);
            let mut dpi_x = 0u32;
            let mut dpi_y = 0u32;
            if !mon.is_null() && GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0 && dpi_x > 0 {
                dpi_x
            } else {
                GetDpiForSystem()
            }
        };
        let scale = f64::from(super::dpi_scale_f32(dpi));
        let px = (global_logical[0] * scale).round() as i32;
        let py = (global_logical[1] * scale).round() as i32;
        sample_screen_pixel_physical(px, py)
    }

    fn sample_screen_pixel_physical(px: i32, py: i32) -> super::super::ScreenPixelSample {
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
            CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC,
            HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
        };

        let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
        if screen_dc.is_null() {
            return super::super::ScreenPixelSample::Unavailable;
        }
        struct DcGuard(HDC);
        impl Drop for DcGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { ReleaseDC(std::ptr::null_mut(), self.0) };
                }
            }
        }
        let _screen_guard = DcGuard(screen_dc);

        let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
        if mem_dc.is_null() {
            return super::super::ScreenPixelSample::Unavailable;
        }
        let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: -1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bmp: HBITMAP = unsafe {
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0)
        };
        if bmp.is_null() || bits.is_null() {
            unsafe {
                if !bmp.is_null() {
                    DeleteObject(bmp as HGDIOBJ);
                }
                DeleteDC(mem_dc);
            }
            return super::super::ScreenPixelSample::Unavailable;
        }
        let old = unsafe { SelectObject(mem_dc, bmp as HGDIOBJ) };
        let ok = unsafe { BitBlt(mem_dc, 0, 0, 1, 1, screen_dc, px, py, SRCCOPY | CAPTUREBLT) } != 0;
        let bgra = if ok {
            let slice = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), 4) };
            [slice[0], slice[1], slice[2], slice[3]]
        } else {
            [0; 4]
        };
        unsafe {
            SelectObject(mem_dc, old);
            DeleteObject(bmp as HGDIOBJ);
            DeleteDC(mem_dc);
        }
        if ok {
            super::super::ScreenPixelSample::Color(super::super::win_helpers::unpack_bgra_pixel(bgra))
        } else {
            super::super::ScreenPixelSample::Unavailable
        }
    }

    pub fn hide_for_overlay(window: &Window) -> bool {
        hide_for_capture(window)
    }

    pub fn restore_from_overlay(window: &Window, activate: bool) {
        if activate {
            restore_after_capture(window, true);
        } else if let Some(raw) = window_hwnd_raw(window) {
            unsafe { ShowWindow(raw as HWND, windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNA) };
        }
    }

    pub fn hide_for_capture(window: &Window) -> bool {
        let Some(raw) = window_hwnd_raw(window) else { return false };
        unsafe { ShowWindow(raw as HWND, SW_HIDE) };
        true
    }

    pub fn restore_after_capture(window: &Window, was_hidden: bool) {
        if !was_hidden {
            return;
        }
        let Some(raw) = window_hwnd_raw(window) else { return };
        let hwnd = raw as HWND;
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
    }

    pub fn capture_screen_region() -> std::result::Result<Option<Vec<u8>>, String> {
        capture::capture_screen_region()
    }

    pub fn open_url(url: &str, _cx: &mut Context<crate::Studio>) {
        dialogs::open_url(url);
    }

    #[allow(dead_code)]
    pub fn reveal_path(path: &Path) {
        dialogs::reveal_path(path);
    }

    #[allow(dead_code)]
    pub fn open_file_dialog_for_window(
        window: Option<&Window>,
        extensions: &[String],
        multiple: bool,
        start: Option<PathBuf>,
    ) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
        dialogs::open_file_dialog_for_owner(
            window.and_then(window_hwnd_raw),
            extensions,
            multiple,
            start,
        )
    }

    pub fn open_file_dialog(
        extensions: &[String],
        multiple: bool,
        start: Option<PathBuf>,
    ) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
        dialogs::open_file_dialog(extensions, multiple, start)
    }

    #[allow(dead_code)]
    pub fn open_folder_dialog_for_window(
        window: Option<&Window>,
    ) -> async_channel::Receiver<Option<PathBuf>> {
        dialogs::open_folder_dialog_for_owner(window.and_then(window_hwnd_raw))
    }

    pub fn open_folder_dialog() -> async_channel::Receiver<Option<PathBuf>> {
        dialogs::open_folder_dialog()
    }

    #[allow(dead_code)]
    pub fn save_file_dialog_for_window(
        window: Option<&Window>,
        dir: &Path,
        suggested_name: &str,
    ) -> async_channel::Receiver<Option<PathBuf>> {
        dialogs::save_file_dialog_for_owner(window.and_then(window_hwnd_raw), dir, suggested_name)
    }

    pub fn save_file_dialog(
        dir: &Path,
        suggested_name: &str,
    ) -> async_channel::Receiver<Option<PathBuf>> {
        dialogs::save_file_dialog(dir, suggested_name)
    }

    pub fn lan_firewall_blocked() -> bool {
        firewall::is_lan_blocked()
    }

    // -----------------------------------------------------------------------
    // Updater host integration: verified zip (MiRef.exe + MiRefUpdater.exe), handed to the helper
    // -----------------------------------------------------------------------

    /// The helper restarts the new exe and rolls back if it exits within 5 seconds, so a running
    /// app is already the health report.
    pub fn report_update_health() {}

    /// The installed executable, when it is `MiRef.exe` (the name the helper replaces).
    fn installed_exe() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        (exe.file_name()? == "MiRef.exe").then_some(exe)
    }

    pub fn can_install_update_in_place() -> bool {
        let Some(parent) = installed_exe().and_then(|e| e.parent().map(Path::to_path_buf)) else {
            return false;
        };
        tempfile::Builder::new().prefix(".MiRef-write-check-").tempdir_in(parent).is_ok()
    }

    pub fn stage_update(
        root: &Path,
        release: &VerifiedRelease,
        mut on_progress: impl FnMut(u64, u64),
    ) -> Result<tempfile::TempDir> {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Write};
        ensure!(release.platform == update::PLATFORM_WINDOWS, "Release is for another platform");
        ensure!(update::is_allowed_release_url(&release.url), "Unsafe release download URL");
        ensure!(
            release.size > 0 && release.size <= update::MAX_ARCHIVE_BYTES,
            "Invalid release archive size"
        );
        std::fs::create_dir_all(root)?;
        ensure!(!std::fs::symlink_metadata(root)?.file_type().is_symlink(), "Invalid update directory");
        let stage = tempfile::Builder::new().prefix("stage-").tempdir_in(root.canonicalize()?)?;
        let archive = stage.path().join("archive.zip");
        let mut file = std::fs::File::options().write(true).create_new(true).open(&archive)?;
        let mut response = crate::updater::http_client(None)?
            .get(&release.url)
            .send()
            .and_then(|r| r.error_for_status())
            .with_context(|| {
                ref_core::i18n::tr("Could not download the update archive.").into_owned()
            })?;
        if let Some(len) = response.content_length() {
            ensure!(len == release.size, "Download length mismatch");
        }
        let (mut received, mut hash, mut buf) = (0u64, Sha256::new(), vec![0u8; 64 * 1024]);
        loop {
            let n = response.read(&mut buf)?;
            if n == 0 {
                break;
            }
            received += n as u64;
            ensure!(received <= release.size, "Download exceeds declared size");
            file.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            on_progress(received, release.size);
        }
        ensure!(received == release.size, "Incomplete update download");
        ensure!(<[u8; 32]>::from(hash.finalize()) == release.sha256, "Archive SHA-256 mismatch");
        file.sync_all()?;
        drop(file);
        extract_release_zip(&archive, stage.path())?;
        std::fs::remove_file(&archive)?;
        std::fs::write(stage.path().join("release.version"), &release.version)?;
        Ok(stage)
    }

    /// Extract `MiRef.exe`, `MiRefUpdater.exe`, and optional `miref_thumbs_win.dll`, checking every header before writing.
    fn extract_release_zip(archive: &Path, dir: &Path) -> Result<()> {
        use std::io::{Read, Write};
        let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)?;
        ensure!(
            matches!(zip.len(), 2 | 3),
            "Archive must contain MiRef.exe, MiRefUpdater.exe, and optional miref_thumbs_win.dll"
        );
        let mut names = std::collections::HashSet::new();
        let mut total = 0u64;
        for i in 0..zip.len() {
            let entry = zip.by_index(i)?;
            ensure!(
                matches!(entry.name(), "MiRef.exe" | "MiRefUpdater.exe" | "miref_thumbs_win.dll"),
                "Unexpected archive path"
            );
            ensure!(names.insert(entry.name().to_owned()), "Duplicate executable");
            total = total.checked_add(entry.size()).context("Archive size overflow")?;
            ensure!(
                entry.size() > 0 && total <= update::MAX_ARCHIVE_BYTES * 4,
                "Expanded archive too large"
            );
        }
        ensure!(
            names.contains("MiRef.exe") && names.contains("MiRefUpdater.exe"),
            "Archive must contain MiRef.exe and MiRefUpdater.exe"
        );
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let expected = entry.size();
            let mut out = std::fs::File::options()
                .write(true)
                .create_new(true)
                .open(dir.join(entry.name()))?;
            let copied = std::io::copy(&mut (&mut entry).take(expected + 1), &mut out)?;
            ensure!(copied == expected, "Expanded size mismatch");
            out.flush()?;
            out.sync_all()?;
        }
        Ok(())
    }

    pub fn apply_staged_update(stage: &Path, release: &VerifiedRelease) -> Result<(std::process::Child, PathBuf)> {
        let target = installed_exe().with_context(|| {
            ref_core::i18n::tr("Run MiRef.exe from its own folder, then try again").into_owned()
        })?;
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("Secure random unavailable"))?;
        let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
        std::fs::write(stage.join("handoff.token"), &token)?;
        let mut child = std::process::Command::new(stage.join("MiRefUpdater.exe"))
            .arg("--pid")
            .arg(std::process::id().to_string())
            .arg("--target")
            .arg(&target)
            .arg("--staged")
            .arg(stage)
            .arg("--version")
            .arg(&release.version)
            .arg("--token")
            .arg(&token)
            .spawn()
            .with_context(|| {
                ref_core::i18n::tr(
                    "Could not start the updater. Move MiRef to a folder you can write to.",
                )
                .into_owned()
            })?;
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(15) {
            if std::fs::read_to_string(stage.join("handoff.ready")).is_ok_and(|s| s == token) {
                let candidate = target.with_file_name(format!(".MiRef-new-{token}.exe"));
                return Ok((child, candidate));
            }
            if child.try_wait()?.is_some() {
                bail!(
                    "{}",
                    ref_core::i18n::tr(
                        "The updater could not prepare the installation. Check disk space and folder permissions."
                    )
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        bail!(
            "{}",
            ref_core::i18n::tr("The updater did not answer; the installed app is unchanged.")
        )
    }

    pub fn cleanup_stale_update_mount(_stage_dir: &Path) -> Result<()> {
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Device local time offset
    // -----------------------------------------------------------------------

    /// Return the local timezone offset from UTC (`local - UTC`) in milliseconds via Win32 `GetTimeZoneInformation`.
    pub fn local_utc_offset_ms(_now_secs: i64) -> i64 {
        let mut info: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is valid writable memory of size `TIME_ZONE_INFORMATION`.
        let id = unsafe { GetTimeZoneInformation(&mut info) };
        let bias_minutes: i64 = match id {
            TIME_ZONE_ID_STANDARD => i64::from(info.Bias) + i64::from(info.StandardBias),
            TIME_ZONE_ID_DAYLIGHT => i64::from(info.Bias) + i64::from(info.DaylightBias),
            TIME_ZONE_ID_UNKNOWN => i64::from(info.Bias),
            // TIME_ZONE_ID_INVALID (0xFFFF_FFFF): call failed.
            _ => return 0,
        };
        // Win32 defines `UTC = local + bias`, whereas `Device::utc_offset_ms` returns `local - UTC`.
        -bias_minutes * 60_000
    }
}

#[cfg(target_os = "windows")]
pub use imp::*;

#[cfg(target_os = "windows")]
use imp::{
    canvas_child_hwnd_raw, ensure_parent_subclass, fallback_owner_hwnd_raw, register_owner_hwnd,
    unregister_owner_hwnd,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_and_owner_registries_isolate_windows_and_guard_aba() {
        let mut surfaces = SurfaceRegistry::new();
        let mut owners = OwnerHwndRegistry::new();

        let (tok_a, replaced) = surfaces.register_surface(0x100, 0x200).unwrap();
        assert!(replaced.is_none());
        owners.register(0x100, OwnerSource::Surface);
        owners.register(0x100, OwnerSource::Drag);

        let (_tok_b, replaced) = surfaces.register_surface(0x101, 0x201).unwrap();
        assert!(replaced.is_none());
        owners.register(0x101, OwnerSource::Surface);

        assert_eq!(surfaces.child_hwnd(0x100), Some(0x200));
        assert_eq!(surfaces.child_hwnd(0x101), Some(0x201));
        assert_eq!(owners.fallback_owner(None, |_| true), Some(0x101));

        // Destroy A via token; B stays intact.
        assert_eq!(surfaces.unregister_surface_by_token(0x100, tok_a), Some(0x200));
        assert_eq!(surfaces.child_hwnd(0x100), None);
        assert_eq!(surfaces.child_hwnd(0x101), Some(0x201));

        // Partial unregister of A's surface keeps A listed until drag also unregisters or window dies.
        owners.unregister(0x100, OwnerSource::Surface);
        assert_eq!(owners.live_hwnds(), vec![0x100, 0x101]);
        owners.unregister(0x100, OwnerSource::Drag);
        assert_eq!(owners.live_hwnds(), vec![0x101]);

        // ABA check: reuse HWND 0x100 with child 0x300, stale tok_a cannot remove it.
        let (tok_a2, _) = surfaces.register_surface(0x100, 0x300).unwrap();
        assert_ne!(tok_a, tok_a2);
        assert_eq!(surfaces.unregister_surface_by_token(0x100, tok_a), None);
        assert_eq!(surfaces.child_hwnd(0x100), Some(0x300));

        // Destroy B unconditionally; fallback owner returns 0x100 if live, then None when all dead.
        owners.register(0x100, OwnerSource::Surface);
        owners.remove_window(0x101);
        assert_eq!(owners.fallback_owner(None, |h| h == 0x100), Some(0x100));
        assert_eq!(owners.fallback_owner(None, |_| false), None);
    }

    #[test]
    fn fallback_owner_prefers_live_foreground_registered_window() {
        let mut owners = OwnerHwndRegistry::new();
        owners.register(0xA00, OwnerSource::Surface);
        owners.register(0xB00, OwnerSource::Surface);

        // Window B was registered last, but Window A is focused -> prefer A.
        assert_eq!(owners.fallback_owner(Some(0xA00), |_| true), Some(0xA00));
        // Unregistered external foreground window -> fall back to most recently registered (B).
        assert_eq!(owners.fallback_owner(Some(0x9999), |_| true), Some(0xB00));
        // No foreground window -> fall back to B.
        assert_eq!(owners.fallback_owner(None, |_| true), Some(0xB00));
        // Dead foreground A is pruned and falls back to live B.
        assert_eq!(owners.fallback_owner(Some(0xA00), |h| h == 0xB00), Some(0xB00));
        assert_eq!(owners.live_hwnds(), vec![0xB00]);
    }

    #[test]
    fn surface_detach_preserves_subclass_and_click_through_until_window_destroy() {
        let mut surfaces = SurfaceRegistry::new();
        let win = 0x500;

        // Canvas-less window enables click-through and installs parent subclass before attach_canvas.
        assert!(surfaces.mark_subclassed(win));
        assert!(!surfaces.mark_subclassed(win)); // idempotent
        surfaces.set_click_through(win, true);
        surfaces.set_interactive_rects(
            win,
            vec![HitRect { x: 0.0, y: 0.0, width: 60.0, height: 30.0 }],
        );
        assert!(surfaces.is_subclassed(win));
        assert!(surfaces.is_click_through_active(win));
        assert!(surfaces.any_click_through_active());

        // Attach a child surface, then detach it via token (WindowSurfaceGuard::drop) while open.
        let (tok1, _) = surfaces.register_surface(win, 0x601).unwrap();
        assert_eq!(surfaces.unregister_surface_by_token(win, tok1), Some(0x601));
        assert_eq!(surfaces.child_hwnd(win), None);
        assert!(surfaces.is_subclassed(win));
        assert!(surfaces.is_click_through_active(win));
        assert!(!surfaces.should_pass_through_client_px(win, 10, 10, 96));

        // Re-attach and explicitly detach_canvas (unregister_surface): still keeps subclass + click-through.
        let (_tok2, _) = surfaces.register_surface(win, 0x602).unwrap();
        assert_eq!(surfaces.unregister_surface(win), Some(0x602));
        assert!(surfaces.is_subclassed(win));
        assert!(surfaces.is_click_through_active(win));

        // Only WM_NCDESTROY (unregister_window) clears subclass, click-through, and surface.
        surfaces.unregister_window(win);
        assert!(!surfaces.is_subclassed(win));
        assert!(!surfaces.is_click_through_active(win));
        assert!(!surfaces.any_click_through_active());
    }

    #[test]
    fn per_hwnd_click_through_isolation_and_mixed_dpi_hit_testing() {
        let mut surfaces = SurfaceRegistry::new();
        let (win_a, win_b) = (0xA00, 0xB00);

        surfaces.set_click_through(win_a, true);
        let active_a = surfaces.set_interactive_rects(
            win_a,
            vec![HitRect { x: 10.0, y: 10.0, width: 100.0, height: 40.0 }],
        );
        assert!(active_a);
        assert!(surfaces.is_click_through_active(win_a));
        assert!(!surfaces.is_click_through_active(win_b));
        assert!(surfaces.any_click_through_active());

        // Window A at 96 DPI (1.0x): inside rect stays clickable, outside passes through.
        assert!(!surfaces.should_pass_through_client_px(win_a, 50, 25, 96));
        assert!(surfaces.should_pass_through_client_px(win_a, 110, 25, 96));
        // Window A at 192 DPI (2.0x): physical (20, 20) -> logical (10, 10) inside; (220, 20) -> (110, 10) outside.
        assert!(!surfaces.should_pass_through_client_px(win_a, 20, 20, 192));
        assert!(surfaces.should_pass_through_client_px(win_a, 220, 20, 192));

        // Window B is disabled: never passes through regardless of A's state/rects.
        assert!(!surfaces.should_pass_through_client_px(win_b, 500, 500, 96));

        // Enable click-through on Window B with a disjoint interactive rect.
        surfaces.set_click_through(win_b, true);
        assert!(surfaces.set_interactive_rects(
            win_b,
            vec![HitRect { x: 200.0, y: 300.0, width: 80.0, height: 32.0 }],
        ));
        // Inside A's rect passes through on B; inside B's rect at 144 DPI (1.5x) stays clickable on B.
        assert!(surfaces.should_pass_through_client_px(win_b, 50, 25, 96));
        assert!(!surfaces.should_pass_through_client_px(win_b, 300, 450, 144)); // (200, 300) logical
        assert!(surfaces.should_pass_through_client_px(win_b, 420, 450, 144)); // (280, 300) exclusive edge

        // Destroy A -> A's click-through cleared, B remains completely intact.
        surfaces.unregister_window(win_a);
        assert!(!surfaces.is_click_through_active(win_a));
        assert!(surfaces.is_click_through_active(win_b));
        assert!(surfaces.any_click_through_active());
        assert!(!surfaces.should_pass_through_client_px(win_b, 300, 450, 144));

        // Disable B -> no window has click-through active.
        surfaces.set_click_through(win_b, false);
        assert!(!surfaces.any_click_through_active());
    }
}
