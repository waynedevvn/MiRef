//! Native window ownership and presentation of the selected desktop tab.

use crate::workspace::{
    BoardKey, SessionId, TabError, TabId, TabLocation, TabSlot, WindowId, Workspace, tab_move,
};
use crate::{CanvasHost, Check, Source, Studio, platform, services, shell::tab_strip, store};
use async_channel::Receiver;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, Bounds, Context, DisplayId, Entity, Global, IntoElement,
    KeyContext, KeystrokeEvent, Render, Subscription, TitlebarOptions, WeakEntity, Window,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, div, point, prelude::*, px, size,
    transparent_black,
};
use ref_core::{Event, action::Action, i18n::tr, physical_ram_bytes, theme};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock, atomic::AtomicBool};

type View = Entity<Studio>;

/// A per-tab copy-selection request published by the tab strip's context menu.
///
/// Wave 4 publishes the intent so the menu row is visible, localized and hit-testable; Wave 5
/// (`tabs-item-drag`) drains it through `services::transfer` and commits on the target session.
#[allow(dead_code)] // Fields are read by the Wave 5 transfer wiring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TabTransfer {
    /// Tab that owns the selection (the window's active tab when the menu was used).
    pub source: TabId,
    /// Tab that receives the copied items.
    pub target: TabId,
}

#[derive(Clone)]
struct NativeHost {
    window: AnyWindowHandle,
    view: WeakEntity<WindowHost>,
    visible: bool,
    #[cfg(target_os = "windows")]
    hwnd: Option<isize>,
}

pub(crate) struct DesktopWorkspace {
    pub(crate) tabs: Workspace<View>,
    // Home is a registry placeholder, but its existing library UI still needs a Core.
    home: HashMap<TabId, View>,
    hosts: HashMap<WindowId, NativeHost>,
    /// Titlebar tab-strip hit rectangles per native window (logical window points).
    pub(crate) tab_strips: HashMap<WindowId, tab_strip::Hits>,
    /// Per-tab move/copy intents published by the strip's context menu (drained by Wave 5).
    tab_transfers: Vec<TabTransfer>,
    pub(crate) config_root: PathBuf,
    pub(crate) library_root: Arc<RwLock<PathBuf>>,
    pub(crate) broker: Arc<services::broker::Broker>,
    pub(crate) library_coord: Arc<Mutex<crate::workspace::library::LibraryCoordinator>>,
    pub(crate) transfers: Arc<services::transfer::TransferCoordinator>,
    pub(crate) import_cancels: Arc<services::ImportCancels>,
    custom_folder: bool,
    harness: bool,
    auth: Option<crate::workspace::config::AuthChange>,
    catalog_epoch: u64,
    texture_budget: Option<u64>,
    startup_complete: bool,
    quitting: bool,
}

impl Global for DesktopWorkspace {}

impl DesktopWorkspace {
    pub(crate) fn init(cx: &mut App) {
        let config_root = store::FileStore::config_root();
        let screen = std::env::var_os("MIREF_SCREEN").is_some();
        let custom = (!screen)
            .then(|| store::FileStore::read_configured_library_folder(&config_root))
            .flatten();
        let custom_folder = custom.is_some();
        let initial_root = custom.unwrap_or_else(|| config_root.clone());
        let library_root = Arc::new(RwLock::new(initial_root.clone()));
        // Page-import scratch folders left by a crash or a tab closed mid-import (no tab is open yet).
        let files = store::FileStore::with_roots(config_root.clone(), library_root.clone());
        ref_core::library::sweep_page_import_staging(&files);
        let library_coord = Arc::new(Mutex::new(
            crate::workspace::library::LibraryCoordinator::new(initial_root),
        ));
        let transfers = Arc::new(services::transfer::TransferCoordinator::new());
        let import_cancels = Arc::new(services::ImportCancels::new());
        let broker = Arc::new(services::broker::Broker::new(
            &config_root,
            library_root.clone(),
        ));
        let harness = std::env::var_os("MIREF_CHECK_SIZE").is_some()
            || std::env::var_os("MIREF_SCREEN").is_some()
            || std::env::var_os("MIREF_GALLERY").is_some_and(|v| v == "1");
        init_app_opacity(&config_root);
        cx.set_global(Self {
            tabs: Workspace::new(),
            home: HashMap::new(),
            hosts: HashMap::new(),
            tab_strips: HashMap::new(),
            tab_transfers: Vec::new(),
            config_root,
            library_root,
            broker,
            library_coord,
            transfers,
            import_cancels,
            custom_folder,
            harness,
            auth: None,
            catalog_epoch: ref_core::library::catalog_epoch(),
            texture_budget: None,
            startup_complete: false,
            quitting: false,
        });
        tab_move::init(cx);
        let (tx, rx) = async_channel::unbounded();
        platform::init_click_through_hotkey(tx);
        cx.spawn(async move |cx| {
            while rx.recv().await.is_ok() {
                cx.update(|cx| {
                    let hosts = cx
                        .global::<Self>()
                        .hosts
                        .keys()
                        .copied()
                        .collect::<Vec<_>>();
                    for id in hosts {
                        let _ = update_host(id, cx, |host, window, cx| {
                            if let Some((_, view)) = &host.mounted {
                                view.update(cx, |studio, cx| {
                                    let modes = studio.core.modes();
                                    if modes.effective_click_through() {
                                        studio.dispatch_event(click_through_off(), window, cx);
                                    }
                                });
                            }
                        });
                    }
                });
            }
        })
        .detach();
        cx.intercept_keystrokes(|event, window, cx| {
            if event.keystroke.key == "escape" && tab_move::cancel_from_key(cx) {
                cx.stop_propagation();
            } else {
                handle_tab_keystroke(event, window, cx);
            }
        })
        .detach();
        Self::observe_last_window_close(cx);
        cx.on_app_quit(|cx| {
            crate::overlay_windows::close_all(cx);
            crate::open_routing::persist_clean_quit_manifest(cx);
            let views = cx.global::<Self>().views();
            for view in views {
                view.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
            }
            cx.global::<Self>().broker.shutdown();
            platform::set_click_through_hotkey(false);
            platform::set_rotate_cursor(None);
            async {}
        })
        .detach();
    }

    fn observe_last_window_close(cx: &mut App) {
        cx.on_window_closed(|cx, _| {
            let ws = cx.global::<Self>();
            // Restore can discard its last candidate before opening the Home fallback.
            if ws.startup_complete && ws.tabs.is_empty() && cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    }

    pub(crate) fn finish_startup(cx: &mut App) {
        cx.global_mut::<Self>().startup_complete = true;
    }

    pub(crate) fn startup_complete(&self) -> bool {
        self.startup_complete
    }

    pub(crate) fn view(&self, tab: TabId) -> Option<View> {
        let tab = self.tabs.tab(tab)?;
        tab.slot()
            .handle()
            .or_else(|| self.home.get(&tab.id()))
            .cloned()
    }

    pub(crate) fn has_host(&self, id: WindowId) -> bool {
        self.hosts.contains_key(&id)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn window_for_hwnd(&self, hwnd: isize) -> Option<WindowId> {
        self.hosts.iter().find_map(|(&id, host)| (host.hwnd == Some(hwnd)).then_some(id))
    }

    pub(crate) fn can_dock(&self, id: WindowId, cx: &App) -> bool {
        self.hosts.get(&id).is_some_and(|host| {
            host_can_dock(
                host.visible,
                host_on_screen(id, host.visible),
                host.view
                    .upgrade()
                    .is_some_and(|view| view.read(cx).strip.menu.is_none()),
            )
        })
    }

    pub(crate) fn views(&self) -> Vec<View> {
        self.tabs
            .tabs()
            .filter_map(|tab| self.view(tab.id()))
            .collect()
    }

    fn window_views(&self, id: WindowId) -> Vec<(TabId, View)> {
        self.tabs
            .window(id)
            .into_iter()
            .flat_map(|window| window.tabs())
            .filter_map(|tab| Some((tab.id(), self.view(tab.id())?)))
            .collect()
    }

    pub(crate) fn roots(
        cx: &App,
    ) -> (
        PathBuf,
        Arc<RwLock<PathBuf>>,
        Arc<services::broker::Broker>,
        bool,
    ) {
        let ws = cx.global::<Self>();
        (
            ws.config_root.clone(),
            ws.library_root.clone(),
            ws.broker.clone(),
            ws.custom_folder,
        )
    }

    pub(crate) fn coordinators(
        cx: &App,
    ) -> (
        Arc<Mutex<crate::workspace::library::LibraryCoordinator>>,
        Arc<services::transfer::TransferCoordinator>,
        Arc<services::ImportCancels>,
    ) {
        let ws = cx.global::<Self>();
        (
            ws.library_coord.clone(),
            ws.transfers.clone(),
            ws.import_cancels.clone(),
        )
    }

    pub(crate) fn owner(tab: TabId, cx: &App) -> Option<AnyWindowHandle> {
        let ws = cx.try_global::<Self>()?;
        Some(ws.hosts.get(&ws.tabs.locate(tab)?.window)?.window)
    }

    fn menu_target(&self, native: Option<AnyWindowHandle>) -> Option<WindowId> {
        match native {
            Some(handle) => self
                .hosts
                .iter()
                .find_map(|(&id, host)| (host.window == handle).then_some(id)),
            None => self.tabs.focused_window(),
        }
    }

    pub(crate) fn focused_window(cx: &App) -> Option<WindowId> {
        cx.try_global::<Self>()?.menu_target(cx.active_window())
    }

    pub(crate) fn can_save_window_bounds(window: AnyWindowHandle, cx: &App) -> bool {
        let ws = cx.global::<Self>();
        !ws.harness
            && ws
                .tabs
                .focused_window()
                .and_then(|id| ws.hosts.get(&id))
                .is_some_and(|host| host.window == window)
    }

    pub(crate) fn active_view(window: WindowId, cx: &App) -> Option<View> {
        let ws = cx.try_global::<Self>()?;
        ws.view(ws.tabs.window(window)?.active()?)
    }

    /// Presentation model of one window's tabs for the titlebar tab strip.
    ///
    /// Titles come from the live board for mounted or background sessions, from the cached
    /// `board.json` summary for lazily restored tabs and from the open/error record before a
    /// session exists, so every tab of the registry can be painted before it is hydrated. A board
    /// that is waiting for access hides its title (like the top bar) and never offers itself as a
    /// transfer target; live sessions report whether their board can take a drop right now.
    pub(crate) fn tab_views(&self, window: WindowId, cx: &App) -> Vec<tab_strip::TabView> {
        let Some(registry) = self.tabs.window(window) else {
            return Vec::new();
        };
        // A lone Home slot is the window's landing page. It holds the Studio that
        // opens the first board and has no entry in the tab strip.
        if let [slot] = registry.tabs()
            && slot.slot().is_home()
        {
            return Vec::new();
        }
        let active = registry.active();
        registry
            .tabs()
            .iter()
            .map(|tab| {
                let slot = tab.slot();
                let (kind, title, can_accept_transfer, favicon) = match slot {
                    TabSlot::Live { handle, .. } => {
                        let core = &handle.read(cx).core;
                        let title = if core.waiting_for_access() {
                            Some(tr("Joining shared board").into_owned())
                        } else {
                            core.board().map(|board| board.title().to_owned())
                        };
                        (
                            tab_strip::TabKind::Board,
                            title,
                            core.accepts_drop(),
                            handle.read(cx).favicon.ready().cloned(),
                        )
                    }
                    TabSlot::Lazy { .. } => (
                        tab_strip::TabKind::Restored,
                        Some(slot.title().map_or_else(|| tr("Restoring…").into_owned(), str::to_owned)),
                        false,
                        None,
                    ),
                    TabSlot::Home => (tab_strip::TabKind::Home, Some(tr("Home").into_owned()), false, None),
                    TabSlot::Opening { .. } => (
                        tab_strip::TabKind::Opening,
                        Some(slot.title().map_or_else(|| tr("Opening…").into_owned(), str::to_owned)),
                        false,
                        None,
                    ),
                    TabSlot::Failed { title, message, .. } => {
                        (tab_strip::TabKind::Failed, Some(title.clone().unwrap_or_else(|| message.clone())), false, None)
                    }
                };
                let rename = match slot {
                    TabSlot::Live { handle, .. } => {
                        let studio = handle.read(cx);
                        studio.title_rename.then(|| studio.ui_inputs.get("topbar:title").cloned()).flatten()
                    }
                    _ => None,
                };
                let requests = match slot {
                    TabSlot::Live { handle, .. } => {
                        let core = &handle.read(cx).core;
                        core.board_id().map_or(0, |board| ref_core::panels::toasts::request_count(core, board))
                    }
                    _ => 0,
                };
                tab_strip::TabView {
                    requests,
                    id: tab.id(),
                    title: tab_title(title),
                    kind,
                    active: Some(tab.id()) == active,
                    can_accept_transfer,
                    favicon,
                    rename: rename.clone(),
                }
            })
            .collect()
    }

    /// Published tab-strip hit rectangles of one window, in logical window points.
    ///
    /// Read by the platform tab pointer adapters (Wave 5) and the Windows caption hit test; the
    /// rectangles are refreshed on every strip paint.
    pub(crate) fn tab_strip_hits(&self, window: WindowId) -> Option<&tab_strip::Hits> {
        self.tab_strips.get(&window)
    }

    /// Whether any per-tab move/copy intents are queued (immutable check for global observers).
    pub(crate) fn has_tab_transfers(&self) -> bool {
        !self.tab_transfers.is_empty()
    }

    /// Drain per-tab move/copy intents published by the strip's context menu.
    #[allow(dead_code)] // Wave 5 (`tabs-item-drag`) runs the transfer pipeline for each intent.
    pub(crate) fn take_tab_transfers(&mut self) -> Vec<TabTransfer> {
        std::mem::take(&mut self.tab_transfers)
    }

    pub(crate) fn session_changed(
        tab: TabId,
        session: SessionId,
        view: View,
        board: Option<BoardKey>,
        cx: &mut App,
    ) -> bool {
        let transition = {
            let ws = cx.global_mut::<Self>();
            record_session_change(&mut ws.tabs, &mut ws.home, tab, session, view.clone(), board)
        };
        match transition {
            SessionTransition::Updated => true,
            SessionTransition::Duplicate { existing } => {
                cx.defer(move |cx| resolve_duplicate_tab(tab, view, existing, cx));
                false
            }
        }
    }

    pub(crate) fn catalog_changed(tab: TabId, cx: &mut App) {
        let epoch = ref_core::library::catalog_epoch();
        if cx.global::<Self>().catalog_epoch == epoch {
            return;
        }
        let ws = cx.global_mut::<Self>();
        ws.catalog_epoch = epoch;
        let origin = ws.tabs.tab(tab).and_then(|tab| tab.slot().session());
        ws.tabs.catalog_changed(origin);
        let views = ws.views();
        let hosts: Vec<_> = ws.hosts.values().map(|host| host.view.clone()).collect();
        cx.defer(move |cx| {
            for view in views {
                view.update(cx, |_, cx| cx.notify());
            }
            // Board titles can change with a catalog mutation (rename/delete/clean): repaint the
            // tab strip of every window so a renamed tab is never stale.
            for host in hosts {
                if let Some(host) = host.upgrade() {
                    let _ = host.update(cx, |_, cx| cx.notify());
                }
            }
        });
    }

    pub(crate) fn auth_changed(
        origin: TabId,
        change: crate::workspace::config::AuthChange,
        cx: &mut App,
    ) {
        let ws = cx.global_mut::<Self>();
        if ws.auth.as_ref() == Some(&change) {
            return;
        }
        ws.auth = Some(change.clone());
        let siblings: Vec<_> = ws
            .tabs
            .tabs()
            .filter(|tab| tab.id() != origin)
            .filter_map(|tab| ws.view(tab.id()))
            .collect();
        cx.defer(move |cx| {
            for view in siblings {
                view.update(cx, |studio, cx| studio.apply_shared_auth(&change, cx));
            }
        });
    }
}

pub(crate) struct WindowHost {
    pub(crate) id: WindowId,
    mounted: Option<(TabId, View)>,
    /// Repaints this host whenever the mounted studio changes, so the tab strip follows board
    /// titles, mode changes (focus/overlay/slideshow hide the strip) and Home/board switches.
    _view_changed: Option<Subscription>,
    /// Titlebar tab strip scroll, hover, insertion and context-menu state.
    pub(crate) strip: tab_strip::State,
    canvas: Option<Rc<CanvasHost>>,
    media: Option<Receiver<ref_canvas::MediaProgress>>,
    drop_enabled: Arc<AtomicBool>,
    stage_claim: Rc<Cell<bool>>,
    drag: Option<platform::HostDragHookGuard>,
    pointer: Option<platform::TabPointerWindowGuard>,
    observing_move: bool,
    visible: bool,
    /// Whether `defaultWindowMode` (`#125`) has already been applied once for this window.
    applied_default_mode: bool,
    _activation: Subscription,
    _visibility: Subscription,
}

impl WindowHost {
    fn new(id: WindowId, window: &mut Window, cx: &mut Context<Self>) -> (Self, Option<String>) {
        let (media_tx, media_rx) = async_channel::unbounded();
        let stats = Arc::new(Mutex::new(ref_canvas::Stats::default()));
        let sink = stats.clone();
        let canvas = platform::attach_canvas_host(window).and_then(|(surface, guard)| {
            let renderer = ref_canvas::Renderer::start_with_callbacks(
                surface,
                move |stats| *sink.lock().unwrap() = stats,
                move |progress| {
                    let _ = media_tx.try_send(progress);
                },
            )?;
            Ok(Rc::new(CanvasHost {
                renderer,
                _surface: guard,
                stats,
            }))
        });
        let activation = cx.observe_window_activation(window, |host, window, cx| {
            if window.is_window_active() {
                cx.global_mut::<DesktopWorkspace>().tabs.focus(host.id);
                if let Some((_, view)) = &host.mounted {
                    view.update(cx, |studio, cx| {
                        studio.core.reload_chrome_settings();
                        studio.refresh_native_menus(window, cx);
                    });
                }
            } else {
                host.strip.drag_start = None;
                if let Some((_, view)) = &host.mounted {
                    view.update(cx, |studio, cx| {
                        studio.clear_edge_hover(cx);
                        studio.shell_ui.dragging_bar = None;
                        studio.shell_ui.right_down = None;
                        studio.shell_ui.right_move_grab = None;
                        studio.shell_ui.right_drag_pan = false;
                        studio.shell_ui.locked_left_pan = false;
                        studio.held_keys.clear();
                        studio.space = false;
                        // The key/mouse release happens in the other app: cancel the drag so its
                        // preview reverts and the HUD and key swallowing end.
                        if studio.core.gesture_active() {
                            studio.dispatch_event(Event::PointerCancel, window, cx);
                            studio.sync_cursor(window);
                        }
                        cx.notify();
                    });
                }
                #[cfg(target_os = "linux")]
                tab_move::local_capture_lost(host.id, cx);
            }
        });
        let visibility = cx.observe_window_visibility(window, |host, visibility, window, cx| {
            host.visibility_changed(visibility.is_visible(), window, cx);
        });
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |host, cx| host.try_close(window, cx))
                .unwrap_or(true)
        });
        let visible = effective_visible(window.is_visible(), cx.global::<DesktopWorkspace>().harness);
        let mut host = Self {
            id,
            mounted: None,
            _view_changed: None,
            strip: tab_strip::State::default(),
            canvas: canvas.as_ref().ok().cloned(),
            media: Some(media_rx),
            drop_enabled: Arc::new(AtomicBool::new(false)),
            stage_claim: Rc::default(),
            drag: None,
            pointer: platform::register_tab_pointer_window(id, window),
            observing_move: false,
            visible,
            applied_default_mode: false,
            _activation: activation,
            _visibility: visibility,
        };
        host.refresh(window, cx);
        (host, canvas.err())
    }

    fn start_media_delivery(&mut self, cx: &mut App) {
        let id = self.id;
        let Some(rx) = self.media.take() else { return };
        cx.spawn(async move |cx| {
            while let Ok(progress) = rx.recv().await {
                cx.update(|cx| {
                    let _ = update_host(id, cx, |host, window, cx| {
                        if let Some((_, view)) = &host.mounted {
                            view.update(cx, |studio, cx| {
                                studio.media_progress(progress, window, cx)
                            });
                        }
                    });
                });
            }
        })
        .detach();
    }

    fn install_drag(&mut self, window: &Window, cx: &mut App) {
        let id = self.id;
        let (tx, rx) = async_channel::unbounded();
        self.drag = Some(platform::install_host_drag_hooks(
            window,
            self.drop_enabled.clone(),
            move |event| {
                let _ = tx.try_send(event);
            },
        ));
        cx.spawn(async move |cx| {
            while let Ok(event) = rx.recv().await {
                cx.update(|cx| {
                    let _ = update_host(id, cx, |host, window, cx| {
                        if let Some((_, view)) = &host.mounted {
                            view.update(cx, |studio, cx| studio.native_drop(event, window, cx));
                        }
                    });
                });
            }
        })
        .detach();
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.global::<DesktopWorkspace>();
        let next = ws
            .tabs
            .window(self.id)
            .and_then(|win| win.active())
            .and_then(|tab| Some((tab, ws.view(tab)?)));
        let observing_move = !ws.harness && ws.tabs.window(self.id).is_some_and(|win| win.len() == 1);
        if self.observing_move != observing_move {
            platform::set_window_move_observation(window, observing_move);
            self.observing_move = observing_move;
        }
        cx.notify();
        if self.mounted == next {
            return;
        }
        self.detach(window, cx);
        if let Some((tab, view)) = next {
            let canvas = self.canvas.clone();
            let apply_default_mode = !self.applied_default_mode && !cx.global::<DesktopWorkspace>().harness;
            if apply_default_mode {
                self.applied_default_mode = true;
            }
            let host_id = self.id;
            view.update(cx, |studio, cx| {
                studio.mount(
                    canvas,
                    self.drop_enabled.clone(),
                    self.stage_claim.clone(),
                    self.visible,
                    window,
                    cx,
                );
                if apply_default_mode {
                    let mode = DefaultWindowMode::from_setting(
                        studio.core.settings().get("defaultWindowMode").and_then(|v| match v {
                            ref_core::settings::Value::Text(s) => Some(s.as_str()),
                            _ => None,
                        }),
                    );
                    let plan = default_window_mode_plan(mode);
                    if let Some(action) = plan.action {
                        let already = match action {
                            Action::AlwaysOnTop => studio.core.modes().level == ref_core::modes::WindowLevel::Top,
                            Action::AlwaysOnBottom => studio.core.modes().level == ref_core::modes::WindowLevel::Bottom,
                            Action::OverlayMode => studio.core.modes().overlay,
                            _ => false,
                        };
                        if !already {
                            studio.dispatch_event(Event::Run(action), window, cx);
                        }
                    }
                    if plan.maximize && !platform::window_is_maximized(window) && !window.is_fullscreen() {
                        cx.defer(move |cx| {
                            let _ = update_host(host_id, cx, |host, window, cx| {
                                if !platform::window_is_maximized(window) && !window.is_fullscreen() {
                                    platform::toggle_maximize_window(window, cx);
                                    if let Some((_, view)) = &host.mounted {
                                        view.update(cx, |studio, _| studio.sync_window_lock(window));
                                    }
                                }
                            });
                        });
                    }
                }
            });
            self._view_changed = Some(cx.observe(&view, |_, _, cx| cx.notify()));
            self.mounted = Some((tab, view));
        } else {
            // Opening/lazy/failed slots keep the window-wide app opacity instead of flashing to 1.0.
            platform::set_window_flags(window, ref_core::modes::WindowLevel::Normal, false, false, app_opacity());
            platform::set_click_through_hotkey_for_window(window, false);
            platform::set_window_locked(window, false);
            platform::set_window_buttons(window, false);
            set_stage_fullscreen(&self.stage_claim, false, window);
        }
    }

    pub(crate) fn detach_tab(&mut self, tab: TabId, window: &mut Window, cx: &mut App) {
        if self.mounted.as_ref().is_some_and(|(mounted, _)| *mounted == tab) {
            self.detach(window, cx);
        }
    }

    fn detach(&mut self, window: &mut Window, cx: &mut App) {
        self._view_changed = None;
        if let Some((_, view)) = self.mounted.take() {
            view.update(cx, |studio, cx| studio.unmount(window, cx));
        }
    }

    fn visibility_changed(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        let visible = effective_visible(visible, cx.global::<DesktopWorkspace>().harness);
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if let Some(host) = cx.global_mut::<DesktopWorkspace>().hosts.get_mut(&self.id) {
            host.visible = visible;
        }
        if let Some((_, view)) = &self.mounted {
            view.update(cx, |studio, cx| {
                studio.set_canvas_visible(visible, window, cx)
            });
        }
        rebalance_later(cx);
        cx.notify();
    }

    fn preflight(&self, window: &mut Window, cx: &mut App) -> Result<(), TabId> {
        let views = cx.global::<DesktopWorkspace>().window_views(self.id);
        preflight_tabs(&views, |view| {
            view.update(cx, |studio, cx| studio.preflight_close(window, cx))
        })
    }

    fn try_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if cx.global::<DesktopWorkspace>().broker.is_restarting() || tab_move::cancel_before_close(self.id, cx) {
            return false;
        }
        let outcome = self.preflight(window, cx);
        if activate_failed_preflight(
            &mut cx.global_mut::<DesktopWorkspace>().tabs,
            self.id,
            outcome,
        )
        .is_err()
        {
            self.refresh(window, cx);
            return false;
        }
        self.finalize(window, cx);
        true
    }

    fn finalize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finalize_with_skipped(&HashSet::new(), window, cx);
    }

    fn finalize_with_skipped(
        &mut self,
        skipped: &HashSet<TabId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let save_bounds = DesktopWorkspace::can_save_window_bounds(window.window_handle(), cx);
        if save_bounds
            && self
                .mounted
                .as_ref()
                .is_some_and(|(_, view)| !view.read(cx).core.modes().overlay)
        {
            platform::save_window_bounds(&store::FileStore::default_root(), window);
        }
        let views = cx.global::<DesktopWorkspace>().window_views(self.id);
        self._view_changed = None;
        if let Some((tab, view)) = self.mounted.take() {
            let tab_skipped = skipped.contains(&tab);
            view.update(cx, |studio, cx| studio.unmount_for_finalize(tab_skipped, window, cx));
        }
        let ws = cx.global_mut::<DesktopWorkspace>();
        ws.tabs.remove_window(self.id);
        ws.hosts.remove(&self.id);
        ws.tab_strips.remove(&self.id);
        for (tab, _) in &views {
            ws.home.remove(tab);
        }
        for (tab, view) in views {
            crate::overlay_windows::close_for_tab(tab, cx);
            let tab_skipped = skipped.contains(&tab);
            view.update(cx, |studio, _| studio.close_before_quit(tab_skipped));
        }
        platform::set_window_move_observation(window, false);
        self.pointer.take();
        tab_move::window_closed(self.id, cx);
        self.drag.take();
        self.canvas.take();
        platform::unregister_window(window);
        rebalance_later(cx);
        cx.notify();
    }
}

impl Render for WindowHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.mounted.as_ref().map(|(_, view)| view.clone());
        let platform = ref_core::Platform::current();
        // Without a mounted studio (an active tab that is opening, restoring or failed) the strip
        // still has to clear the native window chrome and must not paint in harness modes.
        let mut strip_visible = !cx.global::<DesktopWorkspace>().harness;
        let mut insets = tab_strip::default_insets(window.is_fullscreen(), platform);
        let mut windows = platform.is_windows();
        let mut has_selection = false;
        let mut strip_alpha = 1.0_f32;
        let mut caption_hidden = window.is_fullscreen();
        let mut policy = tab_strip::TitlebarPolicy {
            glass_tint: crate::is_glass_preset(),
            ..tab_strip::TitlebarPolicy::default()
        };
        if let Some(view) = &view {
            let studio = view.read(cx);
            strip_visible = tab_strip::visible(studio);
            strip_alpha = studio.top_alpha();
            caption_hidden = studio.hides_caption_controls(window);
            if studio.edge_fading() {
                window.request_animation_frame();
            }
            if strip_visible {
                insets = tab_strip::insets(
                    studio.core.traffic_light_clear_w(),
                    studio.core.win_caption_clear_w(),
                );
                windows = studio.core.platform().is_windows();
                has_selection = strip_has_selection(&studio.core);
                let maximized = platform::window_is_maximized(window);
                let explicit_locked = studio.core.modes().window_locked;
                let lock_max = studio.lock_window_maximized();
                policy = tab_strip::TitlebarPolicy {
                    move_threshold: studio.move_window_threshold(),
                    double_click_maximize: studio.double_click_title_maximize(),
                    move_locked: effective_window_locked(explicit_locked, maximized, lock_max),
                    explicit_locked,
                    glass_tint: crate::is_glass_preset(),
                };
            }
        }
        let mut actions: Option<AnyElement> = None;
        let mut lead: Option<AnyElement> = None;
        if strip_visible && let Some(view) = &view {
            let lead_x = insets.0;
            let shown = view.update(cx, |studio, scx| {
                studio.shell_ui.strip_lead_x.set(lead_x);
                studio.strip_lead(window, scx)
            });
            if let Some((el, w)) = shown {
                // The app-menu button leads the strip; the tabs start after it.
                lead = Some(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(lead_x))
                        .h(px(tab_strip::STRIP_H))
                        .flex()
                        .items_center()
                        .child(el)
                        .into_any_element(),
                );
                insets.0 += w;
            }
        }
        if strip_visible && let Some(view) = &view {
            let shown = view.update(cx, |studio, scx| studio.strip_actions(window, scx));
            if let Some((el, w)) = shown {
                // Tabs yield the room the actions take; the actions sit at the strip's trailing edge,
                // centred in the strip height so they keep space above and below.
                actions = Some(
                    div()
                        .absolute()
                        .top_0()
                        .right(px(insets.1))
                        .h(px(tab_strip::STRIP_H))
                        .flex()
                        .items_center()
                        .child(el)
                        .into_any_element(),
                );
                insets.1 += w;
            }
        }
        let view_hover = view.as_ref().map(|v| v.downgrade());
        let content: AnyElement = match view {
            Some(view) => div().absolute().inset_0().child(view).into_any_element(),
            None => div().absolute().inset_0().into_any_element(),
        };
        let mut layer = Vec::new();
        let mut window_controls = None;
        if strip_visible {
            let tabs = cx.global::<DesktopWorkspace>().tab_views(self.id, cx);
            layer = tab_strip::render(
                self.id,
                &tabs,
                insets.0,
                insets.1,
                windows,
                has_selection,
                policy,
                &mut self.strip,
                window,
                cx,
            );
            layer.extend(lead);
            layer.extend(actions);
            // The strip is an opaque titlebar row: the platform caption controls must be painted
            // above it (and above the studio's own copy, which the strip covers) without inheriting
            // the edge-reveal fade (`strip_alpha`), so Minimise, Maximise/Snap and Close never pop.
            window_controls = platform::render_window_controls(window, caption_hidden, policy.explicit_locked);
        }
        if !strip_visible {
            cx.global_mut::<DesktopWorkspace>().tab_strips.remove(&self.id);
        }
        let root = div()
            .id("window-host-root")
            .relative()
            .size_full()
            .on_hover(move |hovered, _window, cx| {
                if !*hovered
                    && let Some(view) = &view_hover
                {
                    let _ = view.update(cx, |studio, cx| studio.clear_edge_hover(cx));
                }
            });
        // The strip and its buttons occlude mouse hitboxes behind them. Observe the capture
        // phase without adding a hitbox so caption buttons, close, + and menus still own presses.
        let root = root.when(strip_visible, |root| root.child(tab_move::pointer_listener(self.id)));
        let root = if strip_alpha < 1. {
            // The edge reveal fades the strip together with the islands, never the caption buttons.
            root.child(content).child(div().absolute().inset_0().opacity(strip_alpha).children(layer))
        } else {
            root.child(content).children(layer)
        };
        root.children(window_controls)
    }
}

/// Display title for one tab: blank or whitespace-only titles fall back to `Untitled board`.
fn tab_title(title: Option<String>) -> String {
    title
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| tr("Untitled board").into_owned())
}

/// Whether the strip may offer selection transfer: a visible board with a non-empty selection.
fn strip_has_selection(core: &ref_core::Core) -> bool {
    core.board_visible() && !core.selection().is_empty()
}

fn effective_visible(window_visible: bool, harness: bool) -> bool {
    harness || window_visible
}

/// Whether a host window may receive a tab drag or dock drop.
///
/// `host_visible` tracks GPUI window visibility, which on macOS comes from
/// `NSWindowOcclusionState::Visible` and flips to `false` whenever the moving or floating window
/// itself covers the destination window. `on_screen` distinguishes occlusion from a minimized or
/// hidden window (platform hit-testing already rejects foreign-window occlusion and off-Space
/// windows).
fn host_can_dock(host_visible: bool, on_screen: bool, menu_closed: bool) -> bool {
    (host_visible || on_screen) && menu_closed
}

#[cfg(target_os = "macos")]
fn host_on_screen(id: WindowId, host_visible: bool) -> bool {
    host_visible || platform::tab_pointer::ordered_registered_windows().contains(&id)
}

#[cfg(not(target_os = "macos"))]
fn host_on_screen(_id: WindowId, host_visible: bool) -> bool {
    host_visible
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionTransition {
    Updated,
    Duplicate { existing: TabLocation },
}

fn record_session_change<H: Clone>(
    tabs: &mut Workspace<H>,
    home: &mut HashMap<TabId, H>,
    tab: TabId,
    session: SessionId,
    view: H,
    board: Option<BoardKey>,
) -> SessionTransition {
    let Some(existing) = tabs.tab(tab) else {
        return SessionTransition::Updated;
    };
    if existing.board() == board.as_ref() {
        return SessionTransition::Updated;
    }
    if let Some(board) = board {
        // Direct legacy open paths remain until open_routing stages and reserves their source.
        match tabs.replace_slot(
            tab,
            TabSlot::Live {
                board,
                session,
                handle: view.clone(),
            },
        ) {
            Ok(_) => {
                home.remove(&tab);
                SessionTransition::Updated
            }
            Err(TabError::BoardAlreadyOpen { existing, .. }) => {
                // Free any board previously owned by `tab` so it never wedges `board_owner`,
                // then let the caller swap out the duplicate session and focus `existing`.
                if tabs.replace_slot(tab, TabSlot::Home).is_ok() {
                    home.insert(tab, view);
                }
                SessionTransition::Duplicate { existing }
            }
            Err(_) => SessionTransition::Updated,
        }
    } else {
        if tabs.replace_slot(tab, TabSlot::Home).is_ok() {
            home.insert(tab, view);
        }
        SessionTransition::Updated
    }
}

fn resolve_duplicate_tab(tab: TabId, duplicate: View, existing: TabLocation, cx: &mut App) {
    let is_still_duplicate = cx
        .global::<DesktopWorkspace>()
        .home
        .get(&tab)
        .is_some_and(|view| view == &duplicate);
    if is_still_duplicate
        && let Some(loc) = cx.global::<DesktopWorkspace>().tabs.locate(tab)
    {
        let _ = update_host(loc.window, cx, |host, window, cx| {
            let (session, auth) = {
                let ws = cx.global_mut::<DesktopWorkspace>();
                (ws.tabs.new_session(), ws.auth.clone())
            };
            let fresh = cx.new(|cx| Studio::new(tab, session, None, false, false, window, cx));
            cx.global_mut::<DesktopWorkspace>()
                .home
                .insert(tab, fresh.clone());
            if let Some(auth) = auth {
                fresh.update(cx, |studio, cx| studio.apply_shared_auth(&auth, cx));
            }
            host.refresh(window, cx);
        });
        duplicate.update(cx, |studio, cx| studio.flush_before_quit_with_cx(cx));
    }
    if let Some(target) = cx.global::<DesktopWorkspace>().tabs.locate(existing.tab) {
        activate(target.window, target.tab, cx);
        let _ = update_host(target.window, cx, |_, window, _| window.activate_window());
    }
}

fn should_toggle_stage_fullscreen(
    claim: &Cell<bool>,
    stage: bool,
    is_fullscreen: bool,
    is_simple_fullscreen: bool,
    is_macos: bool,
) -> bool {
    if stage {
        if claim.get() || is_fullscreen || is_simple_fullscreen {
            return false;
        }
        claim.set(true);
        true
    } else {
        let was_claimed = claim.replace(false);
        let active_stage = if is_macos {
            is_simple_fullscreen
        } else {
            is_fullscreen
        };
        was_claimed && active_stage
    }
}

pub(crate) fn set_stage_fullscreen(claim: &Cell<bool>, stage: bool, window: &Window) {
    if should_toggle_stage_fullscreen(
        claim,
        stage,
        window.is_fullscreen(),
        window.is_simple_fullscreen(),
        cfg!(target_os = "macos"),
    ) {
        if cfg!(target_os = "macos") {
            window.toggle_simple_fullscreen();
        } else {
            window.toggle_fullscreen();
            crate::platform::sync_canvas_bounds(window);
        }
    }
}

thread_local! {
    /// Last applied window-wide app opacity (`appOpacity`, 0..=1) for slots with no mounted Studio.
    static APP_OPACITY: std::cell::Cell<f64> = const { std::cell::Cell::new(1.) };
}

/// Parse `appOpacity` (`10..=100`, default `100`) from `settings.json` bytes into `0.10..=1.0`.
pub(crate) fn app_opacity_from_json(bytes: &[u8]) -> f64 {
    let pct = serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|v| v.get("appOpacity")?.as_i64())
        .unwrap_or(100)
        .clamp(ref_core::theme::MIN_APP_OPACITY, 100);
    pct as f64 / 100.
}

/// Seed `APP_OPACITY` from the current settings file at startup so opening windows never flash 1.0.
pub(crate) fn init_app_opacity(config_root: &std::path::Path) {
    if let Some(bytes) = store::read_settings(config_root) {
        remember_app_opacity(app_opacity_from_json(&bytes));
    }
}

/// Broadcast a window-wide `appOpacity` change (`#120`) to every other live non-overlay window.
pub(crate) fn broadcast_app_opacity(source_tab: TabId, opacity: f64, cx: &mut App) {
    remember_app_opacity(opacity);
    let host_ids: Vec<WindowId> = cx
        .try_global::<DesktopWorkspace>()
        .map(|ws| ws.hosts.keys().copied().collect())
        .unwrap_or_default();
    for id in host_ids {
        let _ = update_host(id, cx, |host, window, cx| {
            match &host.mounted {
                Some((tab, _)) if *tab == source_tab => {}
                Some((_, view)) => {
                    view.update(cx, |studio, cx| {
                        studio.core.reload_app_opacity();
                        if !studio.core.modes().overlay {
                            studio.apply_window_policy(window);
                        }
                        cx.notify();
                    });
                }
                None => {
                    platform::set_window_flags(
                        window,
                        ref_core::modes::WindowLevel::Normal,
                        false,
                        false,
                        app_opacity(),
                    );
                }
            }
        });
    }
}

/// Push changed per-window platform settings (`windowStyle`, ...) to every other live window's
/// mounted tab, so a window-style switch in one window is not left stale in the others.
pub(crate) fn broadcast_platform_window_settings(source_tab: TabId, cx: &mut App) {
    let host_ids: Vec<WindowId> = cx
        .try_global::<DesktopWorkspace>()
        .map(|ws| ws.hosts.keys().copied().collect())
        .unwrap_or_default();
    for id in host_ids {
        let _ = update_host(id, cx, |host, window, cx| {
            if let Some((tab, view)) = &host.mounted
                && *tab != source_tab
            {
                view.update(cx, |studio, cx| {
                    if studio.core.reload_platform_window_settings() {
                        studio.apply_platform_window_settings(window);
                        cx.notify();
                    }
                });
            }
        });
    }
}

/// Broadcast window-wide UI chrome settings (`uiPinned`, `titleBarVisibility`) to other live windows.
pub(crate) fn broadcast_chrome_settings(source_tab: TabId, cx: &mut App) {
    let host_ids: Vec<WindowId> = cx
        .try_global::<DesktopWorkspace>()
        .map(|ws| ws.hosts.keys().copied().collect())
        .unwrap_or_default();
    for id in host_ids {
        let _ = update_host(id, cx, |host, _, cx| {
            if let Some((tab, view)) = &host.mounted
                && *tab != source_tab
            {
                view.update(cx, |studio, cx| {
                    if studio.core.reload_chrome_settings() {
                        cx.notify();
                    }
                });
            }
        });
    }
}

/// Default startup window mode (`defaultWindowMode`, `#125`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DefaultWindowMode {
    #[default]
    Normal,
    AlwaysOnTop,
    AlwaysOnBottom,
    Maximized,
    Overlay,
}

impl DefaultWindowMode {
    pub(crate) fn from_setting(raw: Option<&str>) -> Self {
        match raw {
            Some("alwaysOnTop") => Self::AlwaysOnTop,
            Some("alwaysOnBottom") => Self::AlwaysOnBottom,
            Some("maximized") => Self::Maximized,
            Some("overlay") => Self::Overlay,
            _ => Self::Normal,
        }
    }
}

/// One-time startup actions derived from [`DefaultWindowMode`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DefaultWindowModePlan {
    pub action: Option<Action>,
    pub maximize: bool,
}

pub(crate) const fn default_window_mode_plan(mode: DefaultWindowMode) -> DefaultWindowModePlan {
    match mode {
        DefaultWindowMode::Normal => DefaultWindowModePlan { action: None, maximize: false },
        DefaultWindowMode::AlwaysOnTop => {
            DefaultWindowModePlan { action: Some(Action::AlwaysOnTop), maximize: false }
        }
        DefaultWindowMode::AlwaysOnBottom => {
            DefaultWindowModePlan { action: Some(Action::AlwaysOnBottom), maximize: false }
        }
        DefaultWindowMode::Maximized => DefaultWindowModePlan { action: None, maximize: true },
        DefaultWindowMode::Overlay => {
            DefaultWindowModePlan { action: Some(Action::OverlayMode), maximize: false }
        }
    }
}

/// Whether the window's movement/resize geometry is currently locked (`#129`).
pub(crate) const fn effective_window_locked(
    explicit_locked: bool,
    maximized: bool,
    lock_while_maximized: bool,
) -> bool {
    explicit_locked || (maximized && lock_while_maximized)
}

/// Remember the window-wide app opacity a Studio last applied (normal, non-overlay windows).
pub(crate) fn remember_app_opacity(opacity: f64) {
    if opacity.is_finite() {
        APP_OPACITY.with(|cell| cell.set(opacity.clamp(0., 1.)));
    }
}

/// Window-wide app opacity to apply when no Studio is mounted in a window.
pub(crate) fn app_opacity() -> f64 {
    APP_OPACITY.with(std::cell::Cell::get)
}

/// Idempotent "turn click-through off" event: safe to send from several exits in one turn.
pub(crate) fn click_through_off() -> Event {
    Event::Ui(
        ref_core::ui::Panel::Overlay,
        ref_core::modes::CLICK_THROUGH_OFF.into(),
        ref_core::ui::Value::Click,
    )
}

pub(crate) fn update_host<T>(
    id: WindowId,
    cx: &mut App,
    update: impl FnOnce(&mut WindowHost, &mut Window, &mut Context<WindowHost>) -> T,
) -> Option<T> {
    let host = cx.global::<DesktopWorkspace>().hosts.get(&id)?.clone();
    host.window
        .update(cx, |_, window, cx| {
            host.view
                .update(cx, |host, cx| update(host, window, cx))
                .ok()
        })
        .ok()
        .flatten()
}

/// Construct a native host. An empty host is used while transferring an already-live tab.
pub(crate) fn open_window(
    initial: Option<(Source, Option<Check>, bool)>,
    bounds: WindowBounds,
    display: Option<DisplayId>,
    focus: bool,
    live_stats: bool,
    cx: &mut App,
) -> anyhow::Result<WindowId> {
    let id = cx.global_mut::<DesktopWorkspace>().tabs.create_window();
    let options = WindowOptions {
        window_bounds: Some(bounds),
        display_id: display,
        window_background: WindowBackgroundAppearance::Transparent,
        window_min_size: Some(size(px(theme::WINDOW_MIN_W), px(theme::WINDOW_MIN_H))),
        titlebar: Some(TitlebarOptions {
            title: Some("MiRef".into()),
            appears_transparent: true,
            traffic_light_position: cfg!(target_os = "macos").then(|| point(px(crate::shell::tab_strip::LIGHTS_X), px(crate::shell::tab_strip::LIGHTS_Y))),
        }),
        app_owns_titlebar_drag: true,
        focus,
        ..Default::default()
    };
    let mut unbound = None;
    let opened = cx.open_window(options, |window, cx| {
        let start = initial.map(|(source, check, gallery)| {
            let view = add_home(id, check.as_ref(), gallery, live_stats, window, cx);
            (view, source)
        });
        let host = cx.new(|cx| {
            let (host, error) = WindowHost::new(id, window, cx);
            unbound = error;
            host
        });
        let visible = effective_visible(window.is_visible(), cx.global::<DesktopWorkspace>().harness);
        cx.global_mut::<DesktopWorkspace>().hosts.insert(
            id,
            NativeHost {
                window: window.window_handle(),
                view: host.downgrade(),
                visible,
                #[cfg(target_os = "windows")]
                hwnd: platform::win_tab_pointer::window_key(window),
            },
        );
        if INPUT_TX.get().is_some()
            && let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(&*window)
        {
            crate::pen_touch::install(handle.as_raw(), push_input);
        }
        host.update(cx, |host, cx| {
            host.install_drag(window, cx);
            host.start_media_delivery(cx);
        });
        if let Some((view, source)) = start {
            view.update(cx, |studio, cx| {
                if let Some(error) = unbound.take() {
                    studio
                        .core
                        .push_error(tr("Canvas renderer unavailable"), error);
                }
                studio.start(source, window, cx);
            });
        }
        cx.new(|cx| gpui_kit::base::Root::new(host, window, cx).bg(transparent_black()))
    });
    if let Err(error) = opened {
        cx.global_mut::<DesktopWorkspace>().tabs.remove_window(id);
        return Err(error);
    }
    if let Some(error) = unbound {
        let _ = update_host(id, cx, |host, window, cx| {
            host.finalize(window, cx);
            window.remove_window();
        });
        anyhow::bail!(error);
    }
    rebalance_later(cx);
    Ok(id)
}

fn add_home(
    id: WindowId,
    check: Option<&Check>,
    gallery: bool,
    live_stats: bool,
    window: &mut Window,
    cx: &mut App,
) -> View {
    let (tab, session, auth) = {
        let ws = cx.global_mut::<DesktopWorkspace>();
        let tab = ws
            .tabs
            .add_tab(id, TabSlot::Home)
            .expect("new tab owns a registered window");
        (tab, ws.tabs.new_session(), ws.auth.clone())
    };
    let view = cx.new(|cx| Studio::new(tab, session, check, gallery, live_stats, window, cx));
    let ws = cx.global_mut::<DesktopWorkspace>();
    ws.home.insert(tab, view.clone());
    let _ = ws.tabs.set_active(id, tab);
    if let Some(auth) = auth {
        view.update(cx, |studio, cx| studio.apply_shared_auth(&auth, cx));
    }
    view
}

pub(crate) fn refresh_tab_binding(tab: TabId, cx: &mut App) {
    if let Some(id) = cx.global::<DesktopWorkspace>().tabs.active_owner(tab) {
        let _ = update_host(id, cx, |host, window, cx| {
            if let Some((_, view)) = &host.mounted {
                view.update(cx, |studio, cx| {
                    studio.rebind_canvas(window);
                    studio.sync_window_title(window);
                    studio.refresh_native_menus(window, cx);
                    cx.notify();
                });
            }
        });
    }
}

/// The live studio session behind a tab, if it has one.
pub(crate) fn live_studio(id: WindowId, tab: TabId, cx: &App) -> Option<Entity<Studio>> {
    let registry = cx.global::<DesktopWorkspace>().tabs.window(id)?;
    registry.tabs().iter().find(|t| t.id() == tab).and_then(|t| match t.slot() {
        TabSlot::Live { handle, .. } => Some(handle.clone()),
        _ => None,
    })
}

pub(crate) fn activate(id: WindowId, tab: TabId, cx: &mut App) {
    let ws = cx.global::<DesktopWorkspace>();
    if !ws.has_host(id) || ws.tabs.locate(tab).is_none_or(|location| location.window != id) {
        return;
    }
    // A strip listener may already hold this window and host. Hydration needs both available.
    if update_host(id, cx, |_, _, _| ()).is_none() {
        cx.defer(move |cx| activate(id, tab, cx));
        return;
    }
    let tabs = &mut cx.global_mut::<DesktopWorkspace>().tabs;
    if tabs.set_active(id, tab).is_err() {
        return;
    }
    if tabs.tab(tab).is_some_and(|tab| tab.slot().is_lazy()) {
        crate::open_routing::hydrate_tab_if_lazy(id, tab, cx);
    } else {
        refresh_host(id, cx);
    }
    rebalance_later(cx);
}

pub(crate) fn refresh_host(id: WindowId, cx: &mut App) -> bool {
    update_host(id, cx, |host, window, cx| host.refresh(window, cx)).is_some()
}

pub(crate) fn finish_move_window(id: WindowId, cx: &mut App) {
    if !close_empty_window(id, cx)
        && let Some(tab) = cx.global::<DesktopWorkspace>().tabs.window(id).and_then(|w| w.active())
    {
        activate(id, tab, cx);
    }
    rebalance_later(cx);
}

pub(crate) fn close_empty_window(id: WindowId, cx: &mut App) -> bool {
    let is_empty = cx.global::<DesktopWorkspace>().tabs.window(id).is_some_and(|w| w.is_empty());
    if is_empty {
        let _ = update_host(id, cx, |host, window, cx| {
            host.finalize(window, cx);
            window.remove_window();
        });
    }
    is_empty
}

fn can_close_tab(restarting: bool) -> bool {
    !restarting
}

pub(crate) fn close_tab(id: WindowId, tab: TabId, cx: &mut App) {
    if !can_close_tab(cx.global::<DesktopWorkspace>().broker.is_restarting()) {
        return;
    }
    if cx
        .global::<DesktopWorkspace>()
        .tabs
        .locate(tab)
        .is_none_or(|loc| loc.window != id)
    {
        return;
    }
    if update_host(id, cx, |host, window, cx| {
        let registry = cx.global::<DesktopWorkspace>().tabs.window(id);
        if let Some([entry]) = registry.map(|win| win.tabs())
            && entry.slot().is_home()
        {
            if host.try_close(window, cx) {
                window.remove_window();
            }
            return;
        }
        let view = cx.global::<DesktopWorkspace>().view(tab);
        if let Some(view) = &view
            && !view.update(cx, |studio, cx| studio.preflight_close(window, cx))
        {
            let _ = cx.global_mut::<DesktopWorkspace>().tabs.set_active(id, tab);
            host.refresh(window, cx);
            return;
        }
        if let Some(view) = &view
            && let Some(favicon) = view.update(cx, |studio, _| studio.favicon.take())
        {
            crate::drop_gpu_image(&favicon.image, window, cx);
        }
        let ws = cx.global_mut::<DesktopWorkspace>();
        let emptied = ws.tabs.close_tab(tab).is_some_and(|closed| closed.emptied);
        ws.home.remove(&tab);
        if emptied {
            add_home(id, None, false, false, window, cx);
        }
        tab_move::tab_closed(tab, cx);
        host.refresh(window, cx);
        if let Some(view) = view {
            view.update(cx, |studio, _| studio.flush_before_quit());
        }
        rebalance_later(cx);
    }).is_none() && cx.global::<DesktopWorkspace>().has_host(id) {
        cx.defer(move |cx| close_tab(id, tab, cx));
    }
}

fn preflight_tabs<H>(tabs: &[(TabId, H)], mut save: impl FnMut(&H) -> bool) -> Result<(), TabId> {
    tabs.iter()
        .try_for_each(|(id, handle)| if save(handle) { Ok(()) } else { Err(*id) })
}

fn activate_failed_preflight<W>(
    tabs: &mut Workspace<W>,
    window: WindowId,
    outcome: Result<(), TabId>,
) -> Result<(), TabId> {
    if let Err(tab) = outcome {
        let _ = tabs.set_active(window, tab);
    }
    outcome
}

fn preflight_workspace(cx: &mut App) -> Option<Vec<WindowId>> {
    let windows: Vec<_> = cx
        .global::<DesktopWorkspace>()
        .tabs
        .windows()
        .iter()
        .map(|window| window.id())
        .collect();
    for &id in &windows {
        if let Err(tab) = update_host(id, cx, |host, window, cx| host.preflight(window, cx))? {
            activate(id, tab, cx);
            let _ = update_host(id, cx, |_, window, _| window.activate_window());
            return None;
        }
    }
    Some(windows)
}

struct RestartStartGuard(Option<Arc<services::broker::Broker>>);

impl Drop for RestartStartGuard {
    fn drop(&mut self) {
        if let Some(broker) = self.0.take() {
            broker.fail_update_restart(tr("Could not save board. Try again.").into_owned());
        }
    }
}

pub(crate) fn apply_update(tab: TabId, cx: &mut App) {
    let ws = cx.global::<DesktopWorkspace>();
    let Some(view) = ws.view(tab) else { return };
    let status = view.read(cx).core.settings().update_status().clone();
    if ws.quitting || !matches!(status, ref_core::settings::UpdateStatus::Restarting { .. })
        || !ws.broker.begin_update_restart(status)
    {
        return;
    }
    let requester = view.read(cx).services.subscriber_id();
    let broker = ws.broker.clone();
    tab_move::cancel_for_quit(cx);
    let guard = RestartStartGuard(Some(broker.clone()));
    let mut start = Some(move |cx: &mut App| {
        // Moving the guard makes the start run once; disarm it now that the save runs.
        let mut guard = guard;
        guard.0.take();
        if cx.global::<DesktopWorkspace>().quitting {
            return;
        }
        match save_workspace_for_restart(cx) {
            Ok(_) => broker.apply_update(requester),
            Err(error) => broker.fail_update_restart(error),
        }
    });
    // Let the disabled "Restarting…" state draw and present for one frame before the synchronous
    // save. GPUI runs `on_next_frame` inside an update of that window before drawing it, so spawn
    // on the app's foreground executor to run after the window update returns and the frame is
    // presented.
    if let Some(owner) = DesktopWorkspace::owner(tab, cx) {
        let _ = owner.update(cx, |_, window, _| {
            if window.is_visible() {
                window.refresh();
                let start = start.take().unwrap();
                window.on_next_frame(move |_, cx| {
                    if cx.global::<DesktopWorkspace>().quitting {
                        start(cx);
                        return;
                    }
                    cx.spawn(async move |cx| {
                        let _ = cx.update(|cx| start(cx));
                    })
                    .detach();
                });
            }
        });
    }
    if let Some(start) = start {
        start(cx);
    }
}

struct RestartPreflight {
    windows: Vec<WindowId>,
    skipped: HashSet<TabId>,
}

/// The helper has verified the update. Save again in place (the workspace can change while the
/// helper works), then hand off and quit; nothing quits before the save and the handoff succeed.
pub(crate) fn quit_for_update(handoff: crate::updater::Handoff, cx: &mut App) {
    tab_move::cancel_for_quit(cx);
    let broker = cx.global::<DesktopWorkspace>().broker.clone();
    let preflight = match save_workspace_for_restart(cx) {
        Ok(preflight) => preflight,
        Err(error) => {
            drop(handoff);
            broker.fail_update_restart(error);
            return;
        }
    };
    if let Err(error) = handoff.proceed() {
        broker.fail_update_restart(error.to_string());
        return;
    }
    finish_quit_with_skipped(preflight.windows, &preflight.skipped, cx);
}

/// Save every tab in place, synchronously, through the regular save path. On failure the tab is
/// shown and its error returned; nothing is closed.
fn save_workspace_for_restart(cx: &mut App) -> Result<RestartPreflight, String> {
    let windows: Vec<_> = cx.global::<DesktopWorkspace>().tabs.windows().iter().map(|window| window.id()).collect();
    let mut skipped = HashSet::new();
    for &id in &windows {
        for (tab, view) in cx.global::<DesktopWorkspace>().window_views(id) {
            let result = update_host(id, cx, |_, window, cx| {
                view.update(cx, |studio, cx| studio.save_for_restart(window, cx))
            })
            .unwrap_or_else(|| Err(tr("Could not save board. Try again.").into_owned()));
            match result {
                Ok(ref_core::library::RestartSaveOutcome::Saved) => {}
                Ok(ref_core::library::RestartSaveOutcome::Skipped) => {
                    skipped.insert(tab);
                }
                Err(error) => {
                    activate(id, tab, cx);
                    let _ = update_host(id, cx, |_, window, _| window.activate_window());
                    return Err(error);
                }
            }
        }
    }
    Ok(RestartPreflight { windows, skipped })
}

pub(crate) fn request_quit(cx: &mut App) {
    let ws = cx.global::<DesktopWorkspace>();
    if ws.quitting || ws.broker.is_restarting() {
        return;
    }
    tab_move::cancel_for_quit(cx);
    let Some(windows) = preflight_workspace(cx) else {
        return;
    };
    finish_quit(windows, cx);
}

fn finish_quit(windows: Vec<WindowId>, cx: &mut App) {
    finish_quit_with_skipped(windows, &HashSet::new(), cx);
}

fn finish_quit_with_skipped(windows: Vec<WindowId>, skipped: &HashSet<TabId>, cx: &mut App) {
    cx.global_mut::<DesktopWorkspace>().quitting = true;
    crate::open_routing::stage_clean_quit_manifest(cx);
    for id in windows {
        let _ = update_host(id, cx, |host, window, cx| {
            host.finalize_with_skipped(skipped, window, cx)
        });
    }
    cx.quit();
}

fn visible_budget_share(budget: u64, ram: u64, hosts_visible: impl IntoIterator<Item = bool>) -> u64 {
    let visible = hosts_visible.into_iter().filter(|visible| *visible).count().max(1);
    budget.min(ram / 2 / visible as u64).max(256 * 1024 * 1024)
}

pub(crate) fn visible_texture_budget(default: u64, cx: &App) -> u64 {
    let workspace = cx.global::<DesktopWorkspace>();
    visible_budget_share(
        workspace.texture_budget.unwrap_or(default),
        physical_ram_bytes(),
        workspace.hosts.values().map(|host| host.visible),
    )
}

fn rebalance_later(cx: &mut App) {
    cx.defer(|cx| {
        let workspace = cx.global::<DesktopWorkspace>();
        let Some(budget) = workspace.texture_budget else { return; };
        let budget = visible_texture_budget(budget, cx);
        let hosts: Vec<_> = workspace.hosts.values().filter(|host| host.visible).map(|host| host.view.clone()).collect();
        for host in hosts {
            let _ = host.update(cx, |host, _| {
                if let Some(canvas) = &host.canvas {
                    canvas.renderer.set_texture_budget(budget);
                }
            });
        }
    });
}

pub(crate) fn texture_budget_changed(budget: u64, cx: &mut App) {
    let workspace = cx.global_mut::<DesktopWorkspace>();
    if workspace.texture_budget != Some(budget) {
        workspace.texture_budget = Some(budget);
        rebalance_later(cx);
    }
}

/// Add a Home tab to `id` and select it (`+` in the tab strip and `Cmd/Ctrl+T`).
pub(crate) fn new_home_tab(id: WindowId, cx: &mut App) {
    let _ = update_host(id, cx, |host, window, cx| {
        add_home(host.id, None, false, false, window, cx);
        host.refresh(window, cx);
    });
    rebalance_later(cx);
}

/// How a right-button drag past the click slop should be routed on desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RightDragAction {
    /// Start an OS window move (PureRef default when windowed and unlocked).
    MoveWindow,
    /// Pan the canvas (PureRef: Pan while maximized = Right MB).
    PanCanvas,
    /// Do not intercept (either another nav preset owns RMB or the window is locked).
    Ignore,
}

/// Screen point of a right-press made at window-local `start`: the window origin plus the offset, so the grab
/// never mixes the queued event position with a later live cursor sample.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn right_grab_origin(window_xy: [f32; 2], start: [f32; 2]) -> [f32; 2] {
    [window_xy[0] + start[0], window_xy[1] + start[1]]
}

/// Window frame `[x, y, w, h]` that keeps the grabbed point under the cursor at screen position `m`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn right_grab_frame(mouse0: [f32; 2], frame: [f32; 4], m: [f32; 2]) -> [f32; 4] {
    [frame[0] + m[0] - mouse0[0], frame[1] + m[1] - mouse0[1], frame[2], frame[3]]
}

/// Decide how a right-button drag past the slop threshold should behave given the nav preset
/// and current window state (`maximized` / `locked`).
pub(crate) fn route_right_drag(
    drag_moves_window: bool,
    window_maximized: bool,
    window_locked: bool,
) -> RightDragAction {
    if !drag_moves_window {
        RightDragAction::Ignore
    } else if window_maximized {
        RightDragAction::PanCanvas
    } else if window_locked {
        RightDragAction::Ignore
    } else {
        RightDragAction::MoveWindow
    }
}

/// One Left-MB press on the board canvas, as seen by [`should_pan_left_while_locked`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeftPress {
    pub window_locked: bool,
    /// `canvasLocked` (Lock camera): panning is off, so presses go to the board as usual.
    pub canvas_locked: bool,
    pub tool: ref_core::tool::Tool,
    pub crop_mode: bool,
    pub editing_text: bool,
    /// Any of Shift / Alt / Ctrl / Cmd held.
    pub modifiers: bool,
    pub held: Option<char>,
    pub clicks: usize,
    /// No item, handle, rotate zone or connector end under the press ([`ref_core::Core::empty_canvas_at`]).
    pub empty_canvas: bool,
}

/// PureRef "Pan (while locked): Left MB" — while the window is locked, a plain single Left-MB press
/// on EMPTY canvas pans. Items, handles, double-clicks, modifier drags, held-letter tools, crop
/// mode and text editing keep their normal behaviour, and a locked camera never pans.
pub(crate) fn should_pan_left_while_locked(press: LeftPress) -> bool {
    press.window_locked
        && !press.canvas_locked
        && press.tool == ref_core::tool::Tool::Select
        && !press.crop_mode
        && !press.editing_text
        && !press.modifiers
        && press.held.is_none()
        && press.clicks < 2
        && press.empty_canvas
}

/// Target window frame (global top-left logical points) and matching camera for `Action::ResizeToSelection`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResizeToSelectionPlan {
    /// Global top-left logical rectangle `[x, y, width, height]` clamped to the display work area.
    pub frame: [f32; 4],
    /// Camera placing the selection centered in the resized window (preserving zoom when it fits).
    pub camera: ref_core::camera::Camera,
}

/// Compute the target window frame and camera to wrap tightly around world-space `extent`
/// (`[min_x, min_y, max_x, max_y]`), centered on its current screen location and clamped inside `work_area`.
/// `top_inset` is opaque window chrome over the canvas top (the desktop tab strip): the selection
/// is placed in the visible area below it.
pub(crate) fn plan_resize_to_selection(
    win_rect: [f32; 4],
    extent: [f64; 4],
    camera: ref_core::camera::Camera,
    work_area: [f32; 4],
    min_size: [f32; 2],
    pad: f32,
    top_inset: f32,
) -> Option<ResizeToSelectionPlan> {
    if !win_rect.iter().all(|v| v.is_finite())
        || !extent.iter().all(|v| v.is_finite())
        || !work_area.iter().all(|v| v.is_finite())
        || !camera.zoom.is_finite()
        || camera.zoom <= 0.0
        || work_area[2] < 1.0
        || work_area[3] < 1.0
    {
        return None;
    }
    let pad = if pad.is_finite() { pad.max(0.0) } else { 0.0 };
    let top = if top_inset.is_finite() { top_inset.max(0.0) } else { 0.0 };
    let [ax, ay, aw, ah] = work_area;
    let a = camera.to_screen([extent[0], extent[1]]);
    let b = camera.to_screen([extent[2], extent[3]]);
    let sx = a[0].min(b[0]);
    let sy = a[1].min(b[1]);
    let sw = (a[0] - b[0]).abs();
    let sh = (a[1] - b[1]).abs();

    let min_w = min_size[0].max(1.0).min(aw);
    let min_h = min_size[1].max(1.0).min(ah);
    let target_w = (sw as f32 + pad * 2.0).clamp(min_w, aw).round();
    let target_h = (sh as f32 + pad * 2.0 + top).clamp(min_h, ah).round();

    let center_x = win_rect[0] + sx as f32 + sw as f32 * 0.5;
    let center_y = win_rect[1] + sy as f32 + sh as f32 * 0.5;
    let max_x = (ax + aw - target_w).max(ax);
    let max_y = (ay + ah - target_h).max(ay);
    let target_x = (center_x - target_w * 0.5).clamp(ax, max_x).round();
    let target_y = (center_y - top - (target_h - top) * 0.5).clamp(ay, max_y).round();

    let ew = (extent[2] - extent[0]).max(1.0);
    let eh = (extent[3] - extent[1]).max(1.0);
    let inner_w = (f64::from(target_w) - f64::from(pad) * 2.0).max(1.0);
    let inner_h = (f64::from(target_h) - f64::from(pad) * 2.0 - f64::from(top)).max(1.0);
    let zoom = if sw <= inner_w + 0.5 && sh <= inner_h + 0.5 {
        camera.zoom
    } else {
        (inner_w / ew)
            .min(inner_h / eh)
            .min(camera.zoom)
            .clamp(ref_core::camera::ZOOM_MIN, ref_core::camera::ZOOM_MAX)
    };
    let wcx = (extent[0] + extent[2]) * 0.5;
    let wcy = (extent[1] + extent[3]) * 0.5;
    let scale_x = if camera.flip_x { -zoom } else { zoom };
    let next_camera = ref_core::camera::Camera {
        x: f64::from(target_w) * 0.5 - wcx * scale_x,
        y: f64::from(top) + (f64::from(target_h) - f64::from(top)) * 0.5 - wcy * zoom,
        zoom,
        flip_x: camera.flip_x,
    };
    Some(ResizeToSelectionPlan {
        frame: [target_x, target_y, target_w, target_h],
        camera: next_camera,
    })
}

/// Compute initial bounds for a freshly spawned desktop window (`Action::NewWindow`), staggered from
/// `origin` when available and always unmaximized.
pub(crate) fn next_new_window_rect(
    origin: Option<platform::WindowRect>,
    default_size: [f32; 2],
) -> platform::WindowRect {
    const STAGGER: f32 = 28.0;
    match origin {
        Some(mut rect) => {
            rect.x += STAGGER;
            rect.y += STAGGER;
            rect.maximized = false;
            rect
        }
        None => platform::WindowRect {
            x: 0.0,
            y: 0.0,
            width: default_size[0],
            height: default_size[1],
            maximized: false,
            display_uuid: None,
        },
    }
}

/// Open a new desktop window hosting a fresh Home/Library tab (`Action::NewWindow`, `⌥⇧⌘N`).
pub(crate) fn open_new_window(origin: Option<AnyWindowHandle>, cx: &mut App) {
    let _ = open_new_window_with_origin(origin, false, cx);
}

/// Open a new staggered desktop window for file routing (`openFilesIn = "newWindow"`, `#135`).
pub(crate) fn open_new_window_for_routing(
    origin: Option<WindowId>,
    live_stats: bool,
    cx: &mut App,
) -> anyhow::Result<WindowId> {
    let handle = origin.and_then(|id| {
        cx.try_global::<DesktopWorkspace>()?
            .hosts
            .get(&id)
            .map(|h| h.window)
    });
    open_new_window_with_origin(handle, live_stats, cx)
}

fn open_new_window_with_origin(
    origin: Option<AnyWindowHandle>,
    live_stats: bool,
    cx: &mut App,
) -> anyhow::Result<WindowId> {
    let wanted = [theme::WINDOW_DEFAULT_W, theme::WINDOW_DEFAULT_H];
    let origin_rect = origin.and_then(|handle| {
        handle
            .update(cx, |_, window, _| platform::query_window_bounds(window))
            .ok()
            .flatten()
    });
    let (bounds, display) = if origin_rect.is_some() {
        platform::clamp_window_bounds(next_new_window_rect(origin_rect, wanted), wanted, cx)
    } else {
        (
            WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(wanted[0]), px(wanted[1])),
                cx,
            )),
            None,
        )
    };
    open_window(
        Some((Source::Library, None, false)),
        bounds,
        display,
        true,
        live_stats,
        cx,
    )
}

/// Publish the tab strip's explicit "Copy selection to this board" command.
///
/// Wave 4 records the intent on the workspace so the menu row is translated, focus-safe and
/// hit-testable; Wave 5 (`tabs-item-drag`) drains it and runs the cross-board transfer pipeline
/// against the pinned target session.
pub(crate) fn publish_transfer(origin: WindowId, target: TabId, cx: &mut App) {
    let Some(source) = cx
        .global::<DesktopWorkspace>()
        .tabs
        .window(origin)
        .and_then(|window| window.active())
    else {
        return;
    };
    if source == target {
        return;
    }
    cx.global_mut::<DesktopWorkspace>()
        .tab_transfers
        .push(TabTransfer { source, target });
}

pub(crate) fn dispatch_tab_action(tab: TabId, action: Action, cx: &mut App) {
    cx.defer(move |cx| {
        if action == Action::MoveTabToNewWindow {
            tab_move::move_to_new_window(tab, cx);
            return;
        }
        let Some(window) = cx.global::<DesktopWorkspace>().tabs.active_owner(tab) else {
            return;
        };
        match action {
            Action::NewTab => new_home_tab(window, cx),
            Action::CloseTab => close_tab(window, tab, cx),
            Action::NextTab | Action::PrevTab => {
                let next = cx
                    .global::<DesktopWorkspace>()
                    .tabs
                    .adjacent_tab(window, action == Action::NextTab);
                if let Some(next) = next {
                    activate(window, next, cx);
                }
            }
            _ => {}
        }
    });
}

pub(crate) fn is_tab_action(action: Action) -> bool {
    matches!(
        action,
        Action::NewTab
            | Action::CloseTab
            | Action::NextTab
            | Action::PrevTab
            | Action::MoveTabToNewWindow
    )
}

pub(crate) fn shortcut(
    chord: &ref_core::keys::Chord,
    state: &ref_core::action::State,
    platform: ref_core::Platform,
    overrides: &std::collections::BTreeMap<String, Vec<String>>,
    text_focused: bool,
    capturing: bool,
) -> Option<Action> {
    if text_focused || capturing {
        return None;
    }
    ref_core::keys::resolve_for_with(chord, state, platform, overrides)
        .filter(|action| is_tab_action(*action))
}

fn context_has_text_input(context_stack: &[KeyContext]) -> bool {
    context_stack
        .iter()
        .any(|ctx| ctx.contains("Input") || ctx.contains("NumberInput"))
}

fn handle_tab_keystroke(event: &KeystrokeEvent, window: &mut Window, cx: &mut App) {
    let host_view = cx.try_global::<DesktopWorkspace>().and_then(|ws| {
        let handle = window.window_handle();
        ws.hosts
            .values()
            .find(|host| host.window == handle)
            .and_then(|host| host.view.upgrade())
    });
    let Some((tab, view)) = host_view.and_then(|host| host.read(cx).mounted.clone()) else {
        return;
    };
    let (tabs_enabled, capturing, text_focused, state, platform, overrides, caps) = {
        let studio = view.read(cx);
        let text_focused =
            context_has_text_input(&event.context_stack) || studio.text_focused(window, cx);
        (
            studio.tabs_enabled(),
            studio.core.is_capturing_shortcut(),
            text_focused,
            studio.ui_state(),
            studio.core.platform(),
            studio.core.settings().shortcuts().clone(),
            studio.core.capabilities(),
        )
    };
    if !tabs_enabled || capturing {
        return;
    }
    let ch = crate::chord(&event.keystroke);
    let Some(action) = shortcut(&ch, &state, platform, &overrides, text_focused, capturing) else {
        return;
    };
    if !ref_core::action::enabled_for(action, &state, caps) {
        return;
    }
    dispatch_tab_action(tab, action, cx);
    cx.stop_propagation();
}

/// Deliver a core event to the active tab of `window_id`, if one is live.
static INPUT_TX: std::sync::OnceLock<async_channel::Sender<Event>> = std::sync::OnceLock::new();

/// Queue an input-device event (SpaceMouse, global hotkey, pen/touch gesture) for the active tab; safe from any thread.
pub(crate) fn push_input(event: Event) {
    if let Some(tx) = INPUT_TX.get() {
        let _ = tx.try_send(event);
    }
}

/// Start the SpaceMouse reader and the global-hotkey listener (before the first hotkey sync) and
/// forward their events to the focused window's active tab.
pub(crate) fn start_input_devices(cx: &mut App) {
    let (tx, rx) = async_channel::unbounded::<Event>();
    if INPUT_TX.set(tx).is_err() {
        return;
    }
    crate::global_hotkeys::listen(push_input);
    crate::spacemouse::spawn(push_input);
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| {
                let target = input_target(
                    DesktopWorkspace::focused_window(cx),
                    cx.try_global::<DesktopWorkspace>().and_then(|ws| ws.tabs.focused_window()),
                );
                if let Some(id) = target {
                    deliver_to_active_tab(id, event, cx);
                }
            });
        }
    })
    .detach();
}

/// Window for an input-device event: the focused window, else the last active one (MiRef in the background).
fn input_target(focused: Option<WindowId>, last_active: Option<WindowId>) -> Option<WindowId> {
    focused.or(last_active)
}

pub(crate) fn deliver_to_active_tab(window_id: WindowId, event: Event, cx: &mut App) {
    if cx.try_global::<DesktopWorkspace>().is_none_or(|ws| ws.quitting) {
        return;
    }
    let _ = update_host(window_id, cx, |host, window, cx| {
        let view = host
            .mounted
            .as_ref()
            .map(|(_, view)| view.clone())
            .or_else(|| DesktopWorkspace::active_view(window_id, cx));
        if let Some(view) = view {
            view.update(cx, |studio, cx| {
                studio.dispatch_event(event, window, cx);
            });
        }
    });
}

pub(crate) fn deliver_external_urls(urls: Vec<String>, cx: &mut App) {
    if cx.global::<DesktopWorkspace>().quitting {
        return;
    }
    let id = DesktopWorkspace::focused_window(cx)
        .or_else(|| cx.global::<DesktopWorkspace>().tabs.focused_window())
        .or_else(|| {
            let bounds = Bounds::centered(
                None,
                size(px(theme::WINDOW_DEFAULT_W), px(theme::WINDOW_DEFAULT_H)),
                cx,
            );
            open_window(
                Some((Source::Library, None, false)),
                WindowBounds::Windowed(bounds),
                None,
                true,
                false,
                cx,
            )
            .ok()
        });
    if let Some(id) = id {
        let _ = update_host(id, cx, |host, window, cx| {
            if let Some((_, view)) = &host.mounted {
                view.update(cx, |studio, cx| studio.open_external_urls(urls, window, cx));
            }
            window.activate_window();
        });
        cx.activate(true);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn dispatch_focused_menu(id: &str, cx: &mut App) {
    if let Some(window_id) = DesktopWorkspace::focused_window(cx) {
        let _ = update_host(window_id, cx, |host, window, cx| {
            if let Some((_, view)) = &host.mounted {
                view.update(cx, |studio, cx| {
                    studio.dispatch_menu_command(id, window, cx)
                });
            }
        });
    }
}

fn clamp_cursor_window_rect(cursor: [f32; 2], rect: [f32; 2], area: [f32; 4], grab: [f32; 2]) -> [f32; 4] {
    let [ax, ay, aw, ah] = area;
    let ax = if ax.is_finite() { ax } else { 0. };
    let ay = if ay.is_finite() { ay } else { 0. };
    let aw = if aw.is_finite() { aw.max(1.) } else { theme::WINDOW_DEFAULT_W };
    let ah = if ah.is_finite() { ah.max(1.) } else { theme::WINDOW_DEFAULT_H };
    let min_w = theme::WINDOW_MIN_W.min(aw);
    let min_h = theme::WINDOW_MIN_H.min(ah);
    let rw = if rect[0].is_finite() { rect[0] } else { theme::WINDOW_DEFAULT_W };
    let rh = if rect[1].is_finite() { rect[1] } else { theme::WINDOW_DEFAULT_H };
    let w = rw.clamp(min_w, aw);
    let h = rh.clamp(min_h, ah);
    let max_x = (ax + aw - w).max(ax);
    let max_y = (ay + ah - h).max(ay);
    let cx = if cursor[0].is_finite() { cursor[0] } else { ax };
    let cy = if cursor[1].is_finite() { cursor[1] } else { ay };
    let x = (cx - grab[0]).clamp(ax, max_x);
    let y = (cy - grab[1]).clamp(ay, max_y);
    [x, y, w, h]
}

pub(crate) fn cursor_bounds(window: &Window, cx: &App) -> (WindowBounds, Option<DisplayId>) {
    cursor_bounds_with_grab(window, [36., 18.], cx)
}

pub(crate) fn cursor_bounds_with_grab(
    window: &Window, grab: [f32; 2], cx: &App,
) -> (WindowBounds, Option<DisplayId>) {
    let wanted = [theme::WINDOW_DEFAULT_W, theme::WINDOW_DEFAULT_H];
    let mut rect = platform::query_window_bounds(window).unwrap_or(platform::WindowRect {
        x: 0.,
        y: 0.,
        width: wanted[0],
        height: wanted[1],
        maximized: false,
        display_uuid: None,
    });
    rect.maximized = false;
    if let Some((cursor, display, area)) = cursor_work_area(cx) {
        let [x, y, w, h] = clamp_cursor_window_rect(
            cursor,
            [rect.width, rect.height],
            [
                f32::from(area.origin.x),
                f32::from(area.origin.y),
                f32::from(area.size.width),
                f32::from(area.size.height),
            ],
            grab,
        );
        let bounds = Bounds {
            origin: point(px(x), px(y)),
            size: size(px(w), px(h)),
        };
        return (WindowBounds::Windowed(bounds), Some(display));
    }
    platform::clamp_window_bounds(rect, wanted, cx)
}

#[cfg(target_os = "macos")]
fn cursor_work_area(cx: &App) -> Option<([f32; 2], DisplayId, Bounds<gpui_kit::Pixels>)> {
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    use objc2_foundation::{NSArray, NSPoint, NSRect, NSString};

    // AppKit points and frames are global bottom-left. GPUI's macOS window origins are
    // top-left points local to the selected display.
    unsafe {
        let mouse: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let screens: Retained<NSArray<AnyObject>> = msg_send![class!(NSScreen), screens];
        for screen in screens.iter() {
            let frame: NSRect = msg_send![&*screen, frame];
            let x = mouse.x - frame.origin.x;
            let y = mouse.y - frame.origin.y;
            if x < 0. || y < 0. || x >= frame.size.width || y >= frame.size.height {
                continue;
            }
            let description: Retained<AnyObject> = msg_send![&*screen, deviceDescription];
            let key = NSString::from_str("NSScreenNumber");
            let number: Option<Retained<AnyObject>> = msg_send![&*description, objectForKey: &*key];
            let number = number?;
            let id: u32 = msg_send![&*number, unsignedIntValue];
            let display = cx
                .displays()
                .into_iter()
                .find(|d| u64::from(d.id()) == u64::from(id))?;
            return Some((
                [x as f32, (frame.size.height - y) as f32],
                display.id(),
                display.visible_bounds(),
            ));
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn cursor_work_area(cx: &App) -> Option<([f32; 2], DisplayId, Bounds<gpui_kit::Pixels>)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut mouse = POINT::default();
    if unsafe { GetCursorPos(&mut mouse) } == 0 {
        return None;
    }
    let monitor = unsafe { MonitorFromPoint(mouse, MONITOR_DEFAULTTONEAREST) };
    let display = cx
        .displays()
        .into_iter()
        .find(|d| u64::from(d.id()) == monitor as u64)?;
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let physical = info.rcMonitor;
    let logical = display.bounds();
    let x = f32::from(logical.origin.x)
        + (mouse.x - physical.left) as f32 * f32::from(logical.size.width)
            / (physical.right - physical.left).max(1) as f32;
    let y = f32::from(logical.origin.y)
        + (mouse.y - physical.top) as f32 * f32::from(logical.size.height)
            / (physical.bottom - physical.top).max(1) as f32;
    Some(([x, y], display.id(), display.visible_bounds()))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn cursor_work_area(_: &App) -> Option<([f32; 2], DisplayId, Bounds<gpui_kit::Pixels>)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_core::{Core, Platform, Store, action::State, keys::parse_for, library};
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[test]
    fn input_events_route_to_last_active_window_when_app_inactive() {
        let mut ws = Workspace::<()>::new();
        let (a, b) = (ws.create_window(), ws.create_window());
        assert_eq!(input_target(Some(a), Some(b)), Some(a));
        assert_eq!(input_target(None, Some(b)), Some(b));
        assert_eq!(input_target(None, None), None);
    }

    #[test]
    fn right_grab_keeps_the_press_point_under_the_cursor_from_the_first_frame() {
        // Window at (100, 50), pressed at local (30, 20) => grab point (130, 70) on screen.
        let mouse0 = right_grab_origin([100., 50.], [30., 20.]);
        assert_eq!(mouse0, [130., 70.]);
        // Cursor still on the press point: the window has not moved (no lag offset).
        assert_eq!(right_grab_frame(mouse0, [100., 50., 800., 600.], [130., 70.]), [100., 50., 800., 600.]);
        // Cursor moved by (+6, -4): the very first frame already moves the window by the same delta.
        assert_eq!(right_grab_frame(mouse0, [100., 50., 800., 600.], [136., 66.]), [106., 46., 800., 600.]);
    }

    #[test]
    fn visible_windows_share_at_most_half_of_ram_subject_to_the_budget_and_floor() {
        const MIB: u64 = 1024 * 1024;
        let budget = 2048 * MIB;
        let ram = 8192 * MIB;
        for (visibility, expected) in [
            ([true, false, false], budget),
            ([true, true, false], budget),
            ([true, true, true], ram / 2 / 3),
            ([false, false, false], budget),
        ] {
            assert_eq!(visible_budget_share(budget, ram, visibility), expected);
        }
        assert_eq!(visible_budget_share(4096 * MIB, ram, [true, true]), budget);
        assert_eq!(visible_budget_share(1024 * MIB, 3072 * MIB, [true, true]), 768 * MIB);
        assert_eq!(visible_budget_share(budget, ram, [true; 32]), 256 * MIB);
    }

    #[test]
    fn harness_keeps_occluded_hosts_visible() {
        // Harness modes (MIREF_SCREEN / MIREF_CHECK_SIZE / MIREF_GALLERY) stay visible even when
        // another window occludes them.
        assert!(!effective_visible(false, false));
        assert!(effective_visible(true, false));
        assert!(effective_visible(false, true));
    }

    #[test]
    fn occluded_on_screen_host_still_accepts_dock_unless_hidden_or_menu_open() {
        assert!(host_can_dock(true, true, true));
        // On macOS, dragging a same-size single-tab or torn-off window directly over a destination
        // window clears NSWindowOcclusionState::Visible (`host_visible == false`) while the window
        // remains on-screen and unminimized (`on_screen == true`): docking must still succeed.
        assert!(host_can_dock(false, true, true));
        assert!(!host_can_dock(false, false, true));
        assert!(!host_can_dock(true, true, false));
        assert!(!host_can_dock(false, true, false));
    }

    #[test]
    fn tab_shortcuts_cover_all_five_actions_secondary_chords_and_guards() {
        let state = State::default();
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "move-tab-to-new-window".to_owned(),
            vec!["mod+alt+n".to_owned()],
        );

        for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
            let cases = [
                ("shift+mod+n", Action::NewTab),
                ("mod+w", Action::CloseTab),
                ("ctrl+tab", Action::NextTab),
                ("ctrl+pagedown", Action::NextTab),
                ("ctrl+shift+tab", Action::PrevTab),
                ("ctrl+pageup", Action::PrevTab),
                ("mod+alt+n", Action::MoveTabToNewWindow),
            ];
            for (spec, expected) in cases {
                let chord = parse_for(spec, platform).unwrap();
                assert_eq!(
                    shortcut(&chord, &state, platform, &overrides, false, false),
                    Some(expected),
                    "platform={platform:?} spec={spec}"
                );
                assert_eq!(
                    shortcut(&chord, &state, platform, &overrides, true, false),
                    None,
                    "text input must block {spec}"
                );
                assert_eq!(
                    shortcut(&chord, &state, platform, &overrides, false, true),
                    None,
                    "shortcut capture must block {spec}"
                );
            }
        }
        // KeyContext detection protects Input/NumberInput even outside Studio's focus subtree.
        assert!(!context_has_text_input(&[KeyContext::parse("Root").unwrap()]));
        assert!(context_has_text_input(&[KeyContext::parse("Input").unwrap()]));
        assert!(context_has_text_input(&[KeyContext::parse("NumberInput").unwrap()]));
    }

    #[test]
    fn session_changed_rejects_duplicate_board_and_frees_previous_slot() {
        let mut tabs = Workspace::new();
        let mut home = HashMap::new();
        let win1 = tabs.create_window();
        let tab1 = tabs.add_tab(win1, TabSlot::Home).unwrap();
        let sess1 = tabs.new_session();
        home.insert(tab1, "view-1");

        let win2 = tabs.create_window();
        let tab2 = tabs.add_tab(win2, TabSlot::Home).unwrap();
        let sess2 = tabs.new_session();
        home.insert(tab2, "view-2");

        let board_a = BoardKey::new("/library", "board-a");
        let board_b = BoardKey::new("/library", "board-b");

        assert_eq!(
            record_session_change(&mut tabs, &mut home, tab1, sess1, "view-1", Some(board_a.clone())),
            SessionTransition::Updated
        );
        assert_eq!(
            record_session_change(&mut tabs, &mut home, tab2, sess2, "view-2", Some(board_b.clone())),
            SessionTransition::Updated
        );
        assert!(!home.contains_key(&tab1));
        assert!(!home.contains_key(&tab2));

        // Tab 2 tries to open Board A (already live in Tab 1): must report Duplicate(Tab 1),
        // keep Tab 1 as Board A's sole owner, and reset Tab 2 to Home so Board B is not wedged.
        let existing = tabs.locate(tab1).unwrap();
        assert_eq!(
            record_session_change(&mut tabs, &mut home, tab2, sess2, "view-2", Some(board_a.clone())),
            SessionTransition::Duplicate { existing }
        );
        assert_eq!(tabs.board_owner(&board_a).unwrap().location.tab, tab1);
        assert!(tabs.board_owner(&board_b).is_none());
        assert!(tabs.tab(tab2).unwrap().slot().is_home());
        assert_eq!(home.get(&tab2), Some(&"view-2"));
    }

    #[test]
    fn stage_fullscreen_does_not_reenable_after_manual_exit() {
        for is_macos in [true, false] {
            let claim = Cell::new(false);
            // Already fullscreen -> slideshow does not claim or toggle.
            assert!(!should_toggle_stage_fullscreen(&claim, true, true, false, is_macos));
            assert!(!claim.get());

            // Enter slideshow from windowed -> claims and toggles on.
            assert!(should_toggle_stage_fullscreen(&claim, true, false, false, is_macos));
            assert!(claim.get());

            // User exits fullscreen manually before leaving slideshow -> must NOT toggle back on.
            assert!(!should_toggle_stage_fullscreen(&claim, false, false, false, is_macos));
            assert!(!claim.get());

            // Normal exit while still in stage fullscreen -> toggles off.
            assert!(should_toggle_stage_fullscreen(&claim, true, false, false, is_macos));
            let (is_fs, is_simple) = if is_macos { (false, true) } else { (true, false) };
            assert!(should_toggle_stage_fullscreen(&claim, false, is_fs, is_simple, is_macos));
            assert!(!claim.get());
        }
    }

    #[test]
    fn cursor_bounds_clamps_fractional_dpi_and_min_size_without_panicking() {
        // Fractional DPI rounding: in IEEE-754 f32, `ax + aw` rounds to even (`1500.0`), so
        // `(ax + aw) - aw` drops 1 ULP below `ax` and would panic in `f32::clamp` without `.max(ax)`.
        let origin = 1000.0_f32 + 1.0 / 16384.0;
        let span = 500.0_f32;
        assert!(origin + span - span < origin);
        let [x, y, w, h] = clamp_cursor_window_rect(
            [1200., 1200.],
            [span, span],
            [origin, origin, span, span],
            [36., 18.],
        );
        assert_eq!((x, y, w, h), (origin, origin, span, span));

        // Undersized rect clamps up to WINDOW_MIN_W/H when work area fits, and clamps inside work area.
        let [x, y, w, h] = clamp_cursor_window_rect(
            [2000., 1200.],
            [100., 100.],
            [0., 0., 1440., 900.],
            [36., 18.],
        );
        assert_eq!((w, h), (theme::WINDOW_MIN_W, theme::WINDOW_MIN_H));
        assert_eq!((x, y), (1440. - theme::WINDOW_MIN_W, 900. - theme::WINDOW_MIN_H));
    }

    #[test]
    fn tab_titles_trim_and_fall_back_to_untitled() {
        assert_eq!(tab_title(None), "Untitled board");
        assert_eq!(tab_title(Some(String::new())), "Untitled board");
        assert_eq!(tab_title(Some("   ".into())), "Untitled board");
        assert_eq!(tab_title(Some("  Alpha  ".into())), "Alpha");
    }

    #[test]
    fn selection_transfer_requires_a_visible_board_with_a_selection() {
        let mut core = Core::new(Box::new(FailingStore::default()), 1);
        assert!(!strip_has_selection(&core), "Home has no board to copy from");
        library::create_fixture(&mut core, "Alpha", Vec::new());
        assert!(core.board_visible());
        assert!(core.selection().is_empty());
        assert!(!strip_has_selection(&core), "an empty selection has nothing to copy");
        library::close_board(&mut core);
    }

    #[derive(Clone, Default)]
    struct FailingStore {
        files: Rc<RefCell<HashMap<String, Vec<u8>>>>,
        fail_document: Rc<Cell<bool>>,
    }

    impl Store for FailingStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.files.borrow().get(name).cloned()
        }

        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            if self.fail_document.get() && name.ends_with("/doc.loro") {
                return Err(std::io::Error::other("injected disk failure"));
            }
            self.files
                .borrow_mut()
                .insert(name.to_owned(), bytes.to_vec());
            Ok(())
        }

        fn remove(&self, name: &str) -> std::io::Result<()> {
            self.files.borrow_mut().remove(name);
            Ok(())
        }
    }

    struct TestDevice;

    impl ref_core::Device for TestDevice {
        fn now_ms(&self) -> u64 {
            1_000
        }
        fn node_id(&self) -> String {
            String::new()
        }
        fn sign(&self, _: &[u8]) -> String {
            String::new()
        }
        fn machine_name(&self) -> String {
            "Window host test".into()
        }
        fn process_id(&self) -> u32 {
            1
        }
    }

    #[test]
    fn failed_board_save_focuses_failing_tab_keeps_all_tabs_and_retries() {
        let mut workspace = Workspace::<()>::new();
        let window = workspace.create_window();
        let first_tab = workspace.add_tab(window, TabSlot::Home).unwrap();
        let failing_tab = workspace.add_tab(window, TabSlot::Home).unwrap();
        workspace.set_active(window, first_tab).unwrap();

        let store = FailingStore::default();
        let mut first = Core::new(Box::new(FailingStore::default()), 1);
        let mut failing = Core::new(Box::new(store.clone()), 2);
        failing.set_device(Box::new(TestDevice));
        library::set_session_id(&mut failing, workspace.new_session().get());
        library::create_fixture(&mut first, "First", Vec::new());
        library::create_fixture(&mut failing, "Second", Vec::new());
        let id = failing.board_id().unwrap().to_owned();
        store.fail_document.set(true);
        let effects = library::rename(&mut failing, &id, "Retry me");
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, ref_core::Effect::Error(_)))
        );
        let tabs = [
            (first_tab, RefCell::new(first)),
            (failing_tab, RefCell::new(failing)),
        ];
        let save =
            |core: &RefCell<Core>| crate::flush_for_close(&mut core.borrow_mut(), |_| {}).is_ok();
        let outcome = preflight_tabs(&tabs, save);
        assert_eq!(
            activate_failed_preflight(&mut workspace, window, outcome),
            Err(failing_tab)
        );
        // Failing preflight selects the failing tab while leaving every tab and lock intact.
        assert_eq!(workspace.window(window).unwrap().active(), Some(failing_tab));
        assert_eq!(workspace.window(window).unwrap().len(), 2);
        assert_eq!(tabs[1].1.borrow().board().unwrap().title(), "Retry me");
        assert!(store.exists(&format!("boards/{id}/.lock")));

        store.fail_document.set(false);
        let outcome = preflight_tabs(&tabs, save);
        assert_eq!(
            activate_failed_preflight(&mut workspace, window, outcome),
            Ok(())
        );
        workspace.remove_window(window).unwrap();
        for (_, core) in tabs {
            library::close_board(&mut core.into_inner());
        }
        assert!(!store.exists(&format!("boards/{id}/.lock")));
    }

    #[test]
    fn tab_close_is_blocked_while_restart_is_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Arc::new(std::sync::RwLock::new(dir.path().to_path_buf()));
        let broker = services::broker::Broker::new(dir.path(), lib);
        assert!(can_close_tab(broker.is_restarting()));
        assert!(broker.begin_update_restart(ref_core::settings::UpdateStatus::Restarting {
            version: "1.0.1".into(),
            notes: String::new(),
        }));
        assert!(!can_close_tab(broker.is_restarting()));
        broker.fail_update_restart("aborted".into());
        assert!(can_close_tab(broker.is_restarting()));
        broker.shutdown();
    }

    #[test]
    fn restart_save_skips_viewer_boards_and_fails_when_the_library_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = crate::store::FileStore::with_root(dir.path().to_owned());
        let mut owner = Core::new(Box::new(store_a), 1);
        owner.set_device(Box::new(TestDevice));
        library::create_fixture(&mut owner, "Shared", Vec::new());
        let id = owner.board_id().unwrap().to_owned();

        // A second core opening the same board sees the active lock: a viewer is skipped.
        let store_b = crate::store::FileStore::with_root(dir.path().to_owned());
        let mut viewer = Core::new(Box::new(store_b), 2);
        let _ = library::open(&mut viewer, &id);
        assert!(ref_core::sync::read_only(&viewer));
        assert_eq!(
            crate::restart_flush(&mut viewer, Some("Viewer edit"), |_| {}).unwrap(),
            ref_core::library::RestartSaveOutcome::Skipped
        );
        assert_eq!(viewer.board().unwrap().title(), "Shared");

        // A writable board whose library drive is gone fails; the edit stays in memory, unsaved.
        let config = tempfile::tempdir().unwrap();
        let lib_dir = dir.path().join("drive");
        std::fs::create_dir(&lib_dir).unwrap();
        let lib = Arc::new(std::sync::RwLock::new(lib_dir.clone()));
        let mut writer = Core::new(Box::new(crate::store::FileStore::with_roots(config.path().to_owned(), lib)), 3);
        writer.set_device(Box::new(TestDevice));
        library::create_fixture(&mut writer, "On drive", Vec::new());
        std::fs::remove_dir_all(&lib_dir).unwrap();
        assert!(crate::restart_flush(&mut writer, Some("Renamed"), |_| {}).is_err());
        assert_eq!(writer.board().unwrap().title(), "Renamed");
    }

    mod gpui_test_platform {
        use gpui_kit::*;
        use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
        use std::borrow::Cow;
        use std::cell::{Cell, RefCell};
        use std::collections::VecDeque;
        use std::ffi::OsString;
        use std::path::{Path, PathBuf};
        use std::rc::Rc;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        #[derive(Default)]
        pub(super) struct TestDispatcher {
            main: Mutex<VecDeque<RunnableVariant>>,
            parked: Mutex<Vec<RunnableVariant>>,
        }

        impl TestDispatcher {
            pub(super) fn drain_main(&self) {
                loop {
                    let next = self.main.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                    let Some(runnable) = next else { break };
                    runnable.run();
                }
            }
        }

        impl PlatformDispatcher for TestDispatcher {
            fn is_main_thread(&self) -> bool { true }
            fn dispatch(&self, runnable: RunnableVariant, _priority: Priority) {
                self.parked.lock().unwrap_or_else(|e| e.into_inner()).push(runnable);
            }
            fn dispatch_on_main_thread(&self, runnable: RunnableVariant, _priority: Priority) {
                self.main.lock().unwrap_or_else(|e| e.into_inner()).push_back(runnable);
            }
            fn dispatch_after(&self, _duration: Duration, runnable: RunnableVariant) {
                // Keep delayed runnables parked so 1 s background tick timers do not fire immediately.
                self.parked.lock().unwrap_or_else(|e| e.into_inner()).push(runnable);
            }
            fn spawn_realtime(&self, f: Box<dyn FnOnce() + Send>) { f(); }
        }

        struct NoopAtlas;
        impl PlatformAtlas for NoopAtlas {
            fn get_or_insert_with<'a>(
                &self,
                _key: AtlasKey,
                _build: &mut dyn FnMut() -> anyhow::Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
            ) -> anyhow::Result<Option<AtlasTile>> {
                Ok(None)
            }
            fn remove(&self, _key: &AtlasKey) {}
        }

        struct TestKeyboardLayout;
        impl PlatformKeyboardLayout for TestKeyboardLayout {
            fn id(&self) -> &str { "us" }
            fn name(&self) -> &str { "US" }
        }

        pub(super) struct TestWindowState {
            pub(super) request_frame: RefCell<Option<Box<dyn FnMut(RequestFrameOptions)>>>,
            active_status_change: RefCell<Option<Box<dyn FnMut(bool)>>>,
            pub(super) drawn: Cell<usize>,
        }

        pub(super) struct TestPlatformWindow {
            state: Rc<TestWindowState>,
            bounds: Bounds<Pixels>,
            input_handler: RefCell<Option<PlatformInputHandler>>,
        }

        impl HasWindowHandle for TestPlatformWindow {
            fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
                Err(HandleError::NotSupported)
            }
        }

        impl HasDisplayHandle for TestPlatformWindow {
            fn display_handle(&self) -> std::result::Result<DisplayHandle<'_>, HandleError> {
                Err(HandleError::NotSupported)
            }
        }

        impl PlatformWindow for TestPlatformWindow {
            fn bounds(&self) -> Bounds<Pixels> { self.bounds }
            fn is_maximized(&self) -> bool { false }
            fn window_bounds(&self) -> WindowBounds { WindowBounds::Windowed(self.bounds) }
            fn content_size(&self) -> Size<Pixels> { self.bounds.size }
            fn resize(&mut self, size: Size<Pixels>) { self.bounds.size = size; }
            fn scale_factor(&self) -> f32 { 1.0 }
            fn appearance(&self) -> WindowAppearance { WindowAppearance::Dark }
            fn display(&self) -> Option<Rc<dyn PlatformDisplay>> { None }
            fn mouse_position(&self) -> Point<Pixels> { point(px(0.), px(0.)) }
            fn modifiers(&self) -> Modifiers { Modifiers::default() }
            fn capslock(&self) -> Capslock { Capslock::default() }
            fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
                *self.input_handler.borrow_mut() = Some(input_handler);
            }
            fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
                self.input_handler.borrow_mut().take()
            }
            fn prompt(
                &self,
                _level: PromptLevel,
                _msg: &str,
                _detail: Option<&str>,
                _answers: &[PromptButton],
            ) -> Option<futures::channel::oneshot::Receiver<usize>> {
                None
            }
            fn activate(&self) {}
            fn is_active(&self) -> bool { true }
            fn visibility(&self) -> WindowVisibility { WindowVisibility::Visible }
            fn is_hovered(&self) -> bool { false }
            fn background_appearance(&self) -> WindowBackgroundAppearance {
                WindowBackgroundAppearance::Opaque
            }
            fn set_title(&mut self, _title: &str) {}
            fn set_background_appearance(&self, _background_appearance: WindowBackgroundAppearance) {}
            fn minimize(&self) {}
            fn zoom(&self) {}
            fn toggle_fullscreen(&self) {}
            fn is_fullscreen(&self) -> bool { false }
            fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
                *self.state.request_frame.borrow_mut() = Some(callback);
            }
            fn on_input(&self, _callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {}
            fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
                *self.state.active_status_change.borrow_mut() = Some(callback);
            }
            fn on_visibility_change(&self, _callback: Box<dyn FnMut(WindowVisibility)>) {}
            fn on_hover_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}
            fn on_resize(&self, _callback: Box<dyn FnMut(Size<Pixels>, f32)>) {}
            fn on_moved(&self, _callback: Box<dyn FnMut()>) {}
            fn on_display_changed(&self, _callback: Box<dyn FnMut()>) {}
            fn on_should_close(&self, _callback: Box<dyn FnMut() -> bool>) {}
            fn on_hit_test_window_control(&self, _callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {}
            fn on_close(&self, _callback: Box<dyn FnOnce()>) {}
            fn on_appearance_changed(&self, _callback: Box<dyn FnMut()>) {}
            fn draw(&self, _scene: &Scene) {
                self.state.drawn.set(self.state.drawn.get() + 1);
            }
            fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> { Arc::new(NoopAtlas) }
            fn is_subpixel_rendering_supported(&self) -> bool { false }
            #[cfg(target_os = "windows")]
            fn get_raw_handle(&self) -> windows::Win32::Foundation::HWND {
                windows::Win32::Foundation::HWND(std::ptr::null_mut())
            }
            fn gpu_specs(&self) -> Option<GpuSpecs> { None }
            fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}
        }

        pub(super) struct TestPlatform {
            pub(super) dispatcher: Arc<TestDispatcher>,
            pub(super) windows: RefCell<Vec<Rc<TestWindowState>>>,
            pub(super) quit_requests: Cell<usize>,
        }

        impl TestPlatform {
            pub(super) fn new() -> Rc<Self> {
                Rc::new(Self {
                    dispatcher: Arc::new(TestDispatcher::default()),
                    windows: RefCell::new(Vec::new()),
                    quit_requests: Cell::new(0),
                })
            }

            pub(super) fn drawn(&self) -> usize {
                self.windows.borrow().iter().map(|w| w.drawn.get()).sum()
            }

            pub(super) fn request_frame(&self) {
                let windows: Vec<_> = self.windows.borrow().clone();
                for window in windows {
                    let callback = window.request_frame.borrow_mut().take();
                    if let Some(mut callback) = callback {
                        callback(RequestFrameOptions::default());
                        *window.request_frame.borrow_mut() = Some(callback);
                    }
                }
            }

            pub(super) fn change_activation(&self, active: bool) {
                let window = self.windows.borrow()[0].clone();
                let mut callback = window.active_status_change.borrow_mut().take().unwrap();
                callback(active);
                *window.active_status_change.borrow_mut() = Some(callback);
            }

            pub(super) fn drain_foreground(&self) {
                self.dispatcher.drain_main();
            }
        }

        impl Platform for TestPlatform {
            fn platform_info(&self) -> PlatformInfo {
                PlatformInfo {
                    os: if cfg!(target_os = "macos") {
                        OperatingSystem::Mac
                    } else if cfg!(target_os = "windows") {
                        OperatingSystem::Windows
                    } else {
                        OperatingSystem::Linux
                    },
                    target: PlatformTarget::Native,
                }
            }
            fn background_executor(&self) -> BackgroundExecutor {
                BackgroundExecutor::new(self.dispatcher.clone())
            }
            fn foreground_executor(&self) -> ForegroundExecutor {
                ForegroundExecutor::new(self.dispatcher.clone())
            }
            fn text_system(&self) -> Arc<dyn PlatformTextSystem> { Arc::new(NoopTextSystem) }
            fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
                on_finish_launching();
            }
            fn quit(&self) { self.quit_requests.set(self.quit_requests.get() + 1); }
            fn restart(&self, _binary_path: Option<PathBuf>, _arguments: Vec<OsString>) {}
            fn activate(&self, _ignoring_other_apps: bool) {}
            fn hide(&self) {}
            fn hide_other_apps(&self) {}
            fn unhide_other_apps(&self) {}
            fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> { Vec::new() }
            fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> { None }
            fn on_displays_changed(&self, _callback: Box<dyn FnMut()>) {}
            fn active_window(&self) -> Option<AnyWindowHandle> { None }
            fn open_window(
                &self,
                _handle: AnyWindowHandle,
                _options: WindowParams,
            ) -> anyhow::Result<Box<dyn PlatformWindow>> {
                let state = Rc::new(TestWindowState {
                    request_frame: RefCell::new(None),
                    active_status_change: RefCell::new(None),
                    drawn: Cell::new(0),
                });
                self.windows.borrow_mut().push(state.clone());
                Ok(Box::new(TestPlatformWindow {
                    state,
                    bounds: Bounds {
                        origin: point(px(0.), px(0.)),
                        size: size(px(960.), px(640.)),
                    },
                    input_handler: RefCell::new(None),
                }))
            }
            fn window_appearance(&self) -> WindowAppearance { WindowAppearance::Dark }
            fn open_url(&self, _url: &str) {}
            fn on_open_urls(&self, _callback: Box<dyn FnMut(Vec<String>)>) {}
            fn register_url_scheme(&self, _url: &str) -> Task<anyhow::Result<()>> { Task::ready(Ok(())) }
            fn prompt_for_paths(
                &self,
                _options: PathPromptOptions,
            ) -> futures::channel::oneshot::Receiver<anyhow::Result<Option<Vec<PathBuf>>>> {
                let (_tx, rx) = futures::channel::oneshot::channel();
                rx
            }
            fn prompt_for_new_path(
                &self,
                _directory: &Path,
                _suggested_name: Option<&str>,
            ) -> futures::channel::oneshot::Receiver<anyhow::Result<Option<PathBuf>>> {
                let (_tx, rx) = futures::channel::oneshot::channel();
                rx
            }
            fn can_select_mixed_files_and_dirs(&self) -> bool { false }
            fn reveal_path(&self, _path: &Path) {}
            fn open_with_system(&self, _path: &Path) {}
            fn on_quit(&self, _callback: Box<dyn FnMut() -> bool>) {}
            fn on_reopen(&self, _callback: Box<dyn FnMut()>) {}
            fn on_system_sleep(&self, _callback: Box<dyn FnMut()>) {}
            fn on_system_wake(&self, _callback: Box<dyn FnMut()>) {}
            fn set_menus(&self, _menus: Vec<Menu>, _keymap: &Keymap) {}
            fn set_dock_menu(&self, _menu: Vec<MenuItem>, _keymap: &Keymap) {}
            fn on_app_menu_action(&self, _callback: Box<dyn FnMut(&dyn Action)>) {}
            fn on_will_open_app_menu(&self, _callback: Box<dyn FnMut()>) {}
            fn on_validate_app_menu_command(&self, _callback: Box<dyn FnMut(&dyn Action) -> bool>) {}
            fn thermal_state(&self) -> ThermalState { ThermalState::Nominal }
            fn on_thermal_state_change(&self, _callback: Box<dyn FnMut()>) {}
            fn prevent_idle_sleep(&self, _reason: &str) -> Task<anyhow::Result<ActivityGuard>> {
                Task::ready(Ok(ActivityGuard::noop()))
            }
            fn app_path(&self) -> anyhow::Result<PathBuf> { anyhow::bail!("test") }
            fn path_for_auxiliary_executable(&self, _name: &str) -> anyhow::Result<PathBuf> {
                anyhow::bail!("test")
            }
            fn set_cursor_style(&self, _style: CursorStyle) {}
            fn hide_cursor_until_mouse_moves(&self) {}
            fn is_cursor_visible(&self) -> bool { true }
            fn should_auto_hide_scrollbars(&self) -> bool { false }
            fn read_from_clipboard(&self) -> Option<ClipboardItem> { None }
            fn write_to_clipboard(&self, _item: ClipboardItem) {}
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            fn read_from_primary(&self) -> Option<ClipboardItem> { None }
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            fn write_to_primary(&self, _item: ClipboardItem) {}
            #[cfg(target_os = "macos")]
            fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> { None }
            #[cfg(target_os = "macos")]
            fn write_to_find_pasteboard(&self, _item: ClipboardItem) {}
            fn write_credentials(&self, _url: &str, _username: &str, _password: &[u8]) -> Task<anyhow::Result<()>> {
                Task::ready(Ok(()))
            }
            fn read_credentials(&self, _url: &str) -> Task<anyhow::Result<Option<(String, Vec<u8>)>>> {
                Task::ready(Ok(None))
            }
            fn delete_credentials(&self, _url: &str) -> Task<anyhow::Result<()>> {
                Task::ready(Ok(()))
            }
            fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> { Box::new(TestKeyboardLayout) }
            fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> { Rc::new(DummyKeyboardMapper) }
            fn on_keyboard_layout_change(&self, _callback: Box<dyn FnMut()>) {}
        }
    }

    fn init_test_workspace(config_root: PathBuf, lib_root: PathBuf, cx: &mut App) -> Arc<services::broker::Broker> {
        gpui_kit::init(cx);
        let library_root = Arc::new(RwLock::new(lib_root.clone()));
        let library_coord = Arc::new(Mutex::new(
            crate::workspace::library::LibraryCoordinator::new(lib_root),
        ));
        let transfers = Arc::new(services::transfer::TransferCoordinator::new());
        let import_cancels = Arc::new(services::ImportCancels::new());
        let broker = Arc::new(services::broker::Broker::new(&config_root, library_root.clone()));
        cx.set_global(DesktopWorkspace {
            tabs: Workspace::new(),
            home: HashMap::new(),
            hosts: HashMap::new(),
            tab_strips: HashMap::new(),
            tab_transfers: Vec::new(),
            config_root,
            library_root,
            broker: broker.clone(),
            library_coord,
            transfers,
            import_cancels,
            custom_folder: true,
            harness: false,
            auth: None,
            catalog_epoch: ref_core::library::catalog_epoch(),
            texture_budget: None,
            startup_complete: true,
            quitting: false,
        });
        tab_move::init_for_test(cx);
        broker
    }

    fn open_visible_test_window(cx: &mut App) -> (WindowId, TabId, View) {
        let id = cx.global_mut::<DesktopWorkspace>().tabs.create_window();
        let mut first_tab = None;
        cx.open_window(WindowOptions::default(), |window, cx| {
            let view = add_home(id, None, false, false, window, cx);
            let tab = view.read(cx).tab;
            first_tab = Some((tab, view.clone()));
            let host = cx.new(|cx| WindowHost::new(id, window, cx).0);
            cx.global_mut::<DesktopWorkspace>().hosts.insert(
                id,
                NativeHost {
                    window: window.window_handle(),
                    view: host.downgrade(),
                    visible: window.is_visible(),
                    #[cfg(target_os = "windows")]
                    hwnd: None,
                },
            );
            cx.new(|cx| gpui_kit::base::Root::new(host, window, cx))
        })
        .expect("open test window");
        let (tab, view) = first_tab.unwrap();
        (id, tab, view)
    }

    #[test]
    fn click_through_survives_focus_loss_and_gain_and_stays_on_top() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let platform = gpui_test_platform::TestPlatform::new();
        let app = gpui_kit::Application::with_platform(platform.clone());
        let handle = app.run_embedded(move |cx| {
            init_test_workspace(root.clone(), root, cx);
            let (_, _, view) = open_visible_test_window(cx);
            view.update(cx, |studio, cx| {
                studio.core.set_device(Box::new(TestDevice));
                library::create_fixture(&mut studio.core, "Board", Vec::new());
                studio.record_board_identity(cx);
            });
        });
        let id = handle.update(|cx| cx.global::<DesktopWorkspace>().tabs.focused_window().unwrap());
        handle.update(|cx| {
            update_host(id, cx, |host, window, cx| {
                let (_, view) = host.mounted.as_ref().unwrap();
                view.update(cx, |studio, cx| {
                    studio.dispatch_event(Event::Run(Action::TransparentToMouse), window, cx);
                    assert_eq!(studio.core.active_dialog(), Some(ref_core::ui::Panel::Overlay));
                    studio.dispatch_event(Event::Key(ref_core::keys::parse("enter").unwrap()), window, cx);
                    assert!(studio.core.modes().effective_click_through());
                    assert_eq!(studio.core.modes().effective_level(), ref_core::modes::WindowLevel::Top);
                });
            })
            .unwrap();
        });

        platform.change_activation(false);
        handle.update(|cx| {
            let view = DesktopWorkspace::active_view(id, cx).unwrap();
            let modes = view.read(cx).core.modes();
            assert!(modes.effective_click_through());
            assert_eq!(modes.effective_level(), ref_core::modes::WindowLevel::Top);
        });
        let drawn_before = platform.drawn();
        platform.request_frame();
        assert!(platform.drawn() > drawn_before);

        platform.change_activation(true);
        handle.update(|cx| {
            let view = DesktopWorkspace::active_view(id, cx).unwrap();
            let modes = view.read(cx).core.modes();
            assert!(modes.effective_click_through());
            assert_eq!(modes.effective_level(), ref_core::modes::WindowLevel::Top);
        });

        handle.update(|cx| {
            update_host(id, cx, |host, window, cx| {
                let (_, view) = host.mounted.as_ref().unwrap();
                view.update(cx, |studio, cx| {
                    studio.dispatch_event(Event::Run(Action::TransparentToMouse), window, cx);
                    assert!(!studio.core.modes().effective_click_through());
                    assert_eq!(studio.core.modes().effective_level(), ref_core::modes::WindowLevel::Normal);
                });
            })
            .unwrap();
        });
    }

    #[test]
    fn selected_note_click_focuses_the_editor_and_second_press_keeps_a_caret() {
        use gpui_kit::{Focusable, MouseButton, MouseDownEvent, MouseUpEvent};
        use ref_core::tool::{Tool, place};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let platform = gpui_test_platform::TestPlatform::new();
        let app = gpui_kit::Application::with_platform(platform);
        let _handle = app.run_embedded(move |cx| {
            init_test_workspace(root.clone(), root, cx);
            crate::open_routing::init(false, cx);
            let (id, _, view) = open_visible_test_window(cx);
            update_host(id, cx, |_, window, cx| {
                view.update(cx, |studio, cx| {
                    studio.mounted = Some(window.window_handle());
                    let mut note = place(Tool::Note, [200., 200.], 1., 0).unwrap();
                    note.id = "note".into();
                    note.text = "éclair and tea".into();
                    let board = ref_core::doc::Board::from_items("Board", vec![note.clone()], 1).unwrap();
                    studio.dispatch_event(Event::Open(board), window, cx);
                    let camera = studio.core.shown_camera();
                    let [x, y] = camera.to_screen([note.x + 45., note.y + 20.]);
                    let position = point(px(x as f32), px(y as f32));
                    let mut press = MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        click_count: 1,
                        modifiers: Default::default(),
                        first_mouse: false,
                    };
                    let release = MouseUpEvent {
                        button: press.button,
                        position,
                        click_count: 1,
                        modifiers: press.modifiers,
                    };
                    for _ in 0..2 {
                        studio.mouse_down(&press, window, cx);
                        studio.mouse_up(&release, window, cx);
                    }
                    let edit = studio.editing.as_ref().expect("selected note enters edit on release");
                    assert!(edit.opened_on_release);
                    assert!(edit.state.read(cx).focus_handle(cx).is_focused(window));
                    press.click_count = 2;
                    studio.editor_mouse_down(&press, window, cx);
                    let edit = studio.editing.as_ref().unwrap();
                    assert!(!edit.opened_on_release);
                    let state = edit.state.clone();
                    let range = state.read(cx).selected_range();
                    assert!(range.is_empty());
                    assert!(range.start > 1 && note.text.is_char_boundary(range.start));
                    let mut expected = note.text;
                    expected.insert(range.start, 'X');
                    state.update(cx, |state, cx| state.insert("X", window, cx));
                    studio.commit_edit(window, cx);
                    assert_eq!(studio.core.board().unwrap().get("note").unwrap().text, expected);
                });
            })
            .unwrap();
        });
    }

    #[test]
    fn grouped_rotated_text_double_click_edits_directly_and_pointer_moves_caret_and_selection() {
        use gpui_kit::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};
        use ref_core::tool::{Tool, place};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let platform = gpui_test_platform::TestPlatform::new();
        let app = gpui_kit::Application::with_platform(platform);
        let _handle = app.run_embedded(move |cx| {
            init_test_workspace(root.clone(), root, cx);
            crate::open_routing::init(false, cx);
            let (id, _, view) = open_visible_test_window(cx);
            update_host(id, cx, |_, window, cx| {
                view.update(cx, |studio, cx| {
                    studio.mounted = Some(window.window_handle());
                    studio.core.set_platform(ref_core::Platform::Windows);
                    let mut text = place(Tool::Text, [220., 180.], 1., 0).unwrap();
                    text.id = "t1".into();
                    text.text = "alpha beta gamma".into();
                    text.rotation = 28.;
                    text.text_scale = 1.5;
                    text.group = Some("inner".into());
                    ref_core::text::fit(&mut text);
                    let mut peer = place(Tool::Rectangle, [520., 180.], 1., 0).unwrap();
                    peer.id = "r1".into();
                    peer.group = Some("outer".into());
                    let mut board = ref_core::doc::Board::from_items("Board", vec![text.clone(), peer], 1).unwrap();
                    let mut groups = std::collections::BTreeMap::new();
                    groups.insert(
                        "outer".into(),
                        ref_editor::Group { name: "Outer".into(), parent: None, fill: None, locked: false },
                    );
                    groups.insert(
                        "inner".into(),
                        ref_editor::Group { name: "Inner".into(), parent: Some("outer".into()), fill: None, locked: false },
                    );
                    board.commit(ref_editor::Command::PutGroups { groups }).unwrap();
                    studio.dispatch_event(Event::Open(board), window, cx);
                    studio.core.set_camera(ref_core::camera::Camera { x: 40., y: 30., zoom: 1.4, flip_x: false });
                    let cam = studio.core.shown_camera();
                    let char_pt = |studio: &mut Studio, idx: usize| {
                        let saved = studio.core.text_selection();
                        let _ = studio.core.dispatch(Event::TextSelection(idx..idx), &Default::default());
                        let shown = ref_core::text::on_screen(studio.core.board().unwrap().get("t1").unwrap(), cam.zoom);
                        let [([x, y, w, h], true)] = studio.core.text_selection_rects(&shown)[..] else {
                            panic!("expected caret rect for idx {idx}");
                        };
                        if let Some(r) = saved {
                            let _ = studio.core.dispatch(Event::TextSelection(r), &Default::default());
                        }
                        point(px(x + w / 2.), px(y + h / 2.))
                    };
                    let mk_down = |position, click_count| MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        click_count,
                        modifiers: Default::default(),
                        first_mouse: false,
                    };
                    let mk_up = |position, click_count| MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        click_count,
                        modifiers: Default::default(),
                    };

                    // Double-click directly on text inside a nested group opens edit with caret at click.
                    let entry_pos = char_pt(studio, 6);
                    studio.mouse_down(&mk_down(entry_pos, 1), window, cx);
                    studio.mouse_up(&mk_up(entry_pos, 1), window, cx);
                    studio.mouse_down(&mk_down(entry_pos, 2), window, cx);
                    studio.mouse_up(&mk_up(entry_pos, 2), window, cx);
                    assert!(studio.editing.is_some(), "nested grouped text must enter edit on double-click");
                    assert_eq!(studio.core.text_selection(), Some(6..6));
                    assert_eq!(studio.editing.as_ref().unwrap().state.read(cx).selected_range(), 6..6);

                    // Clicking inside editing text moves the caret in both core and textarea.
                    let mid_pos = char_pt(studio, 12);
                    studio.editor_mouse_down(&mk_down(mid_pos, 1), window, cx);
                    studio.mouse_up(&mk_up(mid_pos, 1), window, cx);
                    assert_eq!(studio.core.text_selection(), Some(12..12));
                    assert_eq!(studio.editing.as_ref().unwrap().state.read(cx).selected_range(), 12..12);

                    // Clicking via canvas mouse_down (e.g. rotated corner outside unrotated wrapper) keeps edit alive.
                    let corner_pos = char_pt(studio, 2);
                    studio.mouse_down(&mk_down(corner_pos, 1), window, cx);
                    let drag_end = char_pt(studio, 8);
                    studio.mouse_move(&MouseMoveEvent {
                        position: drag_end,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Default::default(),
                    }, window, cx);
                    studio.mouse_up(&mk_up(drag_end, 1), window, cx);
                    assert!(studio.editing.is_some());
                    assert_eq!(studio.core.text_selection(), Some(2..8));
                    assert_eq!(studio.editing.as_ref().unwrap().state.read(cx).selected_range(), 2..8);

                    // Double-click while editing selects the word ("beta" = 6..10).
                    let word_pos = char_pt(studio, 7);
                    studio.editor_mouse_down(&mk_down(word_pos, 2), window, cx);
                    studio.mouse_up(&mk_up(word_pos, 2), window, cx);
                    assert_eq!(studio.core.text_selection(), Some(6..10));
                    assert_eq!(studio.editing.as_ref().unwrap().state.read(cx).selected_range(), 6..10);

                    // Typing after clicking in the middle inserts at the caret.
                    let insert_pos = char_pt(studio, 5);
                    studio.editor_mouse_down(&mk_down(insert_pos, 1), window, cx);
                    studio.mouse_up(&mk_up(insert_pos, 1), window, cx);
                    let state = studio.editing.as_ref().unwrap().state.clone();
                    state.update(cx, |s, cx| s.insert("!", window, cx));
                    studio.commit_edit(window, cx);
                    assert_eq!(studio.core.board().unwrap().get("t1").unwrap().text, "alpha! beta gamma");
                });
            })
            .unwrap();
        });
    }

    #[test]
    fn typing_keeps_order_and_mid_text_click_inserts_at_caret() {
        use gpui_kit::{EntityInputHandler, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};
        use ref_core::tool::{Tool, place};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let platform = gpui_test_platform::TestPlatform::new();
        let app = gpui_kit::Application::with_platform(platform);
        let _handle = app.run_embedded(move |cx| {
            init_test_workspace(root.clone(), root, cx);
            crate::open_routing::init(false, cx);
            let (id, _, view) = open_visible_test_window(cx);

            let char_pt = |studio: &mut Studio, idx: usize| {
                let cam = studio.core.shown_camera();
                let saved = studio.core.text_selection();
                let _ = studio.core.dispatch(Event::TextSelection(idx..idx), &Default::default());
                let shown = ref_core::text::on_screen(studio.core.board().unwrap().get("t1").unwrap(), cam.zoom);
                let [([x, y, w, h], true)] = studio.core.text_selection_rects(&shown)[..] else {
                    panic!("expected caret rect for idx {idx}");
                };
                if let Some(r) = saved {
                    let _ = studio.core.dispatch(Event::TextSelection(r), &Default::default());
                }
                point(px(x + w / 2.), px(y + h / 2.))
            };
            let mk_down = |position, click_count| MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count,
                modifiers: Default::default(),
                first_mouse: false,
            };
            let mk_up = |position, click_count| MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count,
                modifiers: Default::default(),
            };

            // Open a text item and double-click at the end to start editing.
            update_host(id, cx, |_, window, cx| {
                view.update(cx, |studio, cx| {
                    studio.mounted = Some(window.window_handle());
                    let mut text = place(Tool::Text, [200., 180.], 1., 0).unwrap();
                    text.id = "t1".into();
                    text.text = "hello".into();
                    ref_core::text::fit(&mut text);
                    let board = ref_core::doc::Board::from_items("Board", vec![text], 1).unwrap();
                    studio.dispatch_event(Event::Open(board), window, cx);
                    let end_pos = char_pt(studio, 5);
                    studio.mouse_down(&mk_down(end_pos, 1), window, cx);
                    studio.mouse_up(&mk_up(end_pos, 1), window, cx);
                    studio.mouse_down(&mk_down(end_pos, 2), window, cx);
                    studio.mouse_up(&mk_up(end_pos, 2), window, cx);
                    assert!(studio.editing.is_some());
                    assert_eq!(studio.core.text_selection(), Some(5..5));
                    assert_eq!(studio.editing.as_ref().unwrap().state.read(cx).selected_range(), 5..5);
                });
            })
            .unwrap();

            // Type one character per turn (separate update_host calls so cx.observe flushes between keys,
            // matching real keystrokes through EntityInputHandler -> InputEvent::Change).
            for ch in ["a", "b", "c", "d", "e"] {
                update_host(id, cx, |_, window, cx| {
                    view.update(cx, |studio, cx| {
                        let state = studio.editing.as_ref().unwrap().state.clone();
                        state.update(cx, |s, cx| s.replace_text_in_range(None, ch, window, cx));
                    });
                })
                .unwrap();
            }
            update_host(id, cx, |_, _window, cx| {
                view.update(cx, |studio, cx| {
                    let state = studio.editing.as_ref().unwrap().state.clone();
                    assert_eq!(state.read(cx).value().as_ref(), "helloabcde");
                    assert_eq!(state.read(cx).selected_range(), 10..10);
                    assert_eq!(studio.core.text_selection(), Some(10..10));
                });
            })
            .unwrap();

            // Click mid-text (after "hello") and type multiple characters; they insert in order at the click.
            update_host(id, cx, |_, window, cx| {
                view.update(cx, |studio, cx| {
                    let mid = char_pt(studio, 5);
                    studio.editor_mouse_down(&mk_down(mid, 1), window, cx);
                    studio.mouse_up(&mk_up(mid, 1), window, cx);
                    assert_eq!(studio.core.text_selection(), Some(5..5));
                    assert_eq!(studio.editing.as_ref().unwrap().state.read(cx).selected_range(), 5..5);
                });
            })
            .unwrap();
            for ch in ["X", "Y", "Z"] {
                update_host(id, cx, |_, window, cx| {
                    view.update(cx, |studio, cx| {
                        let state = studio.editing.as_ref().unwrap().state.clone();
                        state.update(cx, |s, cx| s.replace_text_in_range(None, ch, window, cx));
                    });
                })
                .unwrap();
            }
            update_host(id, cx, |_, window, cx| {
                view.update(cx, |studio, cx| {
                    let state = studio.editing.as_ref().unwrap().state.clone();
                    assert_eq!(state.read(cx).value().as_ref(), "helloXYZabcde");
                    assert_eq!(state.read(cx).selected_range(), 8..8);
                    assert_eq!(studio.core.text_selection(), Some(8..8));

                    // IME preedit + non-dragging mouse hover must not pull the caret back.
                    state.update(cx, |s, cx| s.replace_and_mark_text_in_range(None, "ti", None, window, cx));
                    let hover = char_pt(studio, 2);
                    studio.mouse_move(&MouseMoveEvent {
                        position: hover,
                        pressed_button: None,
                        modifiers: Default::default(),
                    }, window, cx);
                    state.update(cx, |s, cx| s.replace_text_in_range(None, "tiếng ", window, cx));
                    assert_eq!(state.read(cx).value().as_ref(), "helloXYZtiếng abcde");
                    let expected_bytes = "helloXYZtiếng ".len();
                    assert_eq!(state.read(cx).selected_range(), expected_bytes..expected_bytes);

                    // Dragging inside the edited text still updates both core and textarea selection.
                    let drag_start = char_pt(studio, 0);
                    let drag_end = char_pt(studio, 5);
                    studio.editor_mouse_down(&mk_down(drag_start, 1), window, cx);
                    studio.mouse_move(&MouseMoveEvent {
                        position: drag_end,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Default::default(),
                    }, window, cx);
                    studio.mouse_up(&mk_up(drag_end, 1), window, cx);
                    assert_eq!(studio.core.text_selection(), Some(0..5));
                    assert_eq!(state.read(cx).selected_range(), 0..5);

                    studio.commit_edit(window, cx);
                    assert_eq!(studio.core.board().unwrap().get("t1").unwrap().text, "helloXYZtiếng abcde");
                });
            })
            .unwrap();
        });
    }

    #[test]
    fn last_board_close_shows_tabless_home_and_home_can_open_a_board_or_close() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let platform = gpui_test_platform::TestPlatform::new();
        let app = gpui_kit::Application::with_platform(platform.clone())
            .with_quit_mode(gpui_kit::QuitMode::Explicit);
        let handle = app.run_embedded(move |cx| {
            init_test_workspace(root.clone(), root, cx);
            DesktopWorkspace::observe_last_window_close(cx);
            crate::open_routing::init(false, cx);
            let (window, board, view) = open_visible_test_window(cx);
            let board_id = view.update(cx, |studio, cx| {
                studio.core.set_device(Box::new(TestDevice));
                library::create_fixture(&mut studio.core, "Board", Vec::new());
                assert!(studio.record_board_identity(cx));
                studio.core.board_id().unwrap().to_owned()
            });
            assert_eq!(cx.global::<DesktopWorkspace>().tab_views(window, cx)[0].id, board);

            close_tab(window, board, cx);
            let ws = cx.global::<DesktopWorkspace>();
            assert_eq!(cx.windows().len(), 1);
            assert!(ws.tabs.locate(board).is_none());
            assert!(ws.tab_views(window, cx).is_empty());
            let home = ws.tabs.reusable_home_tab(window, None).unwrap();
            let home_view = DesktopWorkspace::active_view(window, cx).unwrap();
            assert!(home_view.read(cx).core.board().is_none());

            crate::open_routing::route_open_intents(
                home,
                vec![ref_core::OpenIntent {
                    source: ref_core::OpenSource::Board(board_id),
                    disposition: ref_core::OpenDisposition::Default,
                }],
                cx,
            );
            let tabs = cx.global::<DesktopWorkspace>().tab_views(window, cx);
            assert_eq!(tabs.len(), 1);
            assert_eq!(tabs[0].kind, tab_strip::TabKind::Board);

            close_tab(window, tabs[0].id, cx);
            let home = cx.global::<DesktopWorkspace>().tabs.reusable_home_tab(window, None).unwrap();
            dispatch_tab_action(home, Action::CloseTab, cx);
        });
        platform.drain_foreground();
        handle.update(|cx| assert!(cx.windows().is_empty()));
        assert_eq!(platform.quit_requests.get(), 1);
    }

    #[test]
    fn startup_with_empty_clean_manifest_keeps_tabless_home_open() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let manifest = root.join("workspace.json");
        std::fs::write(&manifest, r#"{"version":1,"clean_quit":true,"focused_window":0,"windows":[]}"#)
            .unwrap();
        let platform = gpui_test_platform::TestPlatform::new();
        let app = gpui_kit::Application::with_platform(platform.clone())
            .with_quit_mode(gpui_kit::QuitMode::Explicit);
        let handle = app.run_embedded(move |cx| {
            init_test_workspace(root.clone(), root, cx);
            cx.global_mut::<DesktopWorkspace>().startup_complete = false;
            DesktopWorkspace::observe_last_window_close(cx);
            crate::open_routing::init(false, cx);
            crate::open_routing::startup_restore_or_open(Vec::new(), Vec::new(), false, false, cx);
            DesktopWorkspace::finish_startup(cx);
        });
        platform.drain_foreground();
        handle.update(|cx| {
            let ws = cx.global::<DesktopWorkspace>();
            assert_eq!(cx.windows().len(), 1);
            let window = ws.tabs.focused_window().unwrap();
            assert!(ws.tab_views(window, cx).is_empty());
            assert!(DesktopWorkspace::active_view(window, cx).unwrap().read(cx).core.board().is_none());
        });
        let saved: crate::workspace::restore::WorkspaceManifest =
            serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
        assert!(!saved.clean_quit);
        assert_eq!(platform.quit_requests.get(), 0);
    }

    #[test]
    fn visible_window_restart_presents_frame_before_saving_and_launches_helper() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("config");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let platform = gpui_test_platform::TestPlatform::new();
        let apply_calls = Arc::new(AtomicUsize::new(0));
        let broker_slot = Rc::new(RefCell::new(None));
        let tab_slot = Rc::new(Cell::new(None));

        let app = gpui_kit::Application::with_platform(platform.clone());
        let handle = app.run_embedded({
            let apply_calls = apply_calls.clone();
            let broker_slot = broker_slot.clone();
            let tab_slot = tab_slot.clone();
            move |cx| {
                let broker = init_test_workspace(config_dir, lib_dir, cx);
                broker.set_apply_update_hook({
                    let apply_calls = apply_calls.clone();
                    move |_| {
                        apply_calls.fetch_add(1, Ordering::SeqCst);
                    }
                });
                let (_win_id, tab, view) = open_visible_test_window(cx);
                view.update(cx, |studio, cx| {
                    studio.core.set_device(Box::new(TestDevice));
                    library::create_fixture(&mut studio.core, "Clean board", Vec::new());
                    let _ = library::save(&mut studio.core);
                    studio.record_board_identity(cx);
                    let state = studio.ui_state();
                    let _ = studio.core.dispatch(
                        Event::UpdateStatus(ref_core::settings::UpdateStatus::Restarting {
                            version: "1.0.1".into(),
                            notes: String::new(),
                        }),
                        &state,
                    );
                });
                *broker_slot.borrow_mut() = Some(broker);
                tab_slot.set(Some(tab));
                apply_update(tab, cx);
                assert_eq!(
                    apply_calls.load(Ordering::SeqCst),
                    0,
                    "visible window must wait for one frame before saving and launching helper"
                );
            }
        });

        let broker = broker_slot.borrow().clone().unwrap();
        assert!(broker.is_restarting(), "restart claim stays active while waiting for frame");
        assert_eq!(platform.drawn(), 0);

        // Deliver the frame: GPUI runs on_next_frame inside window update, then draws and presents.
        platform.request_frame();
        assert!(platform.drawn() >= 1, "the Restarting… frame must be drawn and presented");
        assert_eq!(
            apply_calls.load(Ordering::SeqCst),
            0,
            "save and helper launch must wait until after window update and frame presentation return"
        );

        // Run the foreground task scheduled from on_next_frame.
        platform.drain_foreground();
        assert_eq!(
            apply_calls.load(Ordering::SeqCst),
            1,
            "clean board in a visible window must save and launch the updater helper"
        );
        assert!(broker.is_restarting(), "helper launch succeeded without failing restart");

        broker.shutdown();
        drop(handle);
    }

    #[test]
    fn typing_title_disconnecting_drive_and_switching_tabs_blocks_restart_and_retains_title() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("config");
        let lib_dir = dir.path().join("drive");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let platform = gpui_test_platform::TestPlatform::new();
        let apply_calls = Arc::new(AtomicUsize::new(0));
        let broker_slot = Rc::new(RefCell::new(None));
        let state_slot = Rc::new(RefCell::new(None));

        let app = gpui_kit::Application::with_platform(platform.clone());
        let handle = app.run_embedded({
            let apply_calls = apply_calls.clone();
            let broker_slot = broker_slot.clone();
            let state_slot = state_slot.clone();
            let lib_dir = lib_dir.clone();
            move |cx| {
                let broker = init_test_workspace(config_dir, lib_dir.clone(), cx);
                broker.set_apply_update_hook({
                    let apply_calls = apply_calls.clone();
                    move |_| {
                        apply_calls.fetch_add(1, Ordering::SeqCst);
                    }
                });
                let (win_id, tab1, view1) = open_visible_test_window(cx);
                view1.update(cx, |studio, cx| {
                    studio.core.set_device(Box::new(TestDevice));
                    studio.core.set_capabilities(ref_core::Capabilities::all().with_canvas_first());
                    library::create_fixture(&mut studio.core, "Original Title", Vec::new());
                    let _ = library::save(&mut studio.core);
                    studio.record_board_identity(cx);
                });
                // Add a second tab in the same window, then keep tab1 active to render its title input.
                let (tab2, view2) = update_host(win_id, cx, |_, window, cx| {
                    let view = add_home(win_id, None, false, false, window, cx);
                    (view.read(cx).tab, view)
                })
                .unwrap();
                activate(win_id, tab1, cx);
                *broker_slot.borrow_mut() = Some(broker);
                *state_slot.borrow_mut() = Some((win_id, tab1, view1, tab2, view2));
            }
        });

        // Double-clicking the active tab (or "Rename board…") dispatches `Action::RenameBoard`; the
        // tab strip then shows the inline editor backed by the `topbar:title` input.
        let (win_id, tab1, view1, tab2, view2) = state_slot.borrow().clone().unwrap();
        handle.update(|cx| {
            update_host(win_id, cx, |_, window, cx| {
                view1.update(cx, |studio, cx| {
                    studio.dispatch_event(Event::Run(ref_core::action::Action::RenameBoard), window, cx);
                });
            })
            .unwrap();
        });
        platform.request_frame();
        platform.drain_foreground();
        handle.update(|cx| {
            let views = cx.global::<DesktopWorkspace>().tab_views(win_id, cx);
            let shown = views.iter().find(|t| t.id == tab1).unwrap();
            assert!(shown.rename.is_some(), "tab strip shows the inline title editor");
        });

        let broker = broker_slot.borrow().clone().unwrap();

        // Type a new title in the tab's inline editor, disconnect the library drive, then switch to tab2.
        handle.update(|cx| {
            update_host(win_id, cx, |_, window, cx| {
                view1.update(cx, |studio, cx| {
                    let input = studio
                        .ui_inputs
                        .get("topbar:title")
                        .expect("topbar:title input rendered")
                        .clone();
                    input.update(cx, |state, cx| state.replace_all("Offline Title", window, cx));
                });
            })
            .unwrap();
        });
        platform.drain_foreground();

        std::fs::remove_dir_all(&lib_dir).unwrap();

        handle.update(|cx| {
            activate(win_id, tab2, cx);
        });
        platform.drain_foreground();

        // Tab1 was unmounted and its UI inputs cleared, yet the typed title is retained on the tab.
        handle.update(|cx| {
            let studio1 = view1.read(cx);
            assert!(studio1.ui_inputs.is_empty(), "unmount cleared UI inputs");
            assert_eq!(
                studio1.pending_title_for_open_board(),
                Some("Offline Title"),
                "failed rename on unmount must retain the pending title on the tab"
            );
            // Trigger update restart from tab2.
            view2.update(cx, |studio, _| {
                let state = studio.ui_state();
                let _ = studio.core.dispatch(
                    Event::UpdateStatus(ref_core::settings::UpdateStatus::Restarting {
                        version: "1.0.1".into(),
                        notes: String::new(),
                    }),
                    &state,
                );
            });
            apply_update(tab2, cx);
        });

        platform.request_frame();
        platform.drain_foreground();

        assert_eq!(apply_calls.load(Ordering::SeqCst), 0, "restart must not launch helper when pending title cannot save");
        assert!(!broker.is_restarting(), "restart must fail instead of quitting with lost title");
        handle.update(|cx| {
            assert_eq!(
                cx.global::<DesktopWorkspace>().tabs.window(win_id).unwrap().active(),
                Some(tab1),
                "failing tab must be activated"
            );
            let studio1 = view1.read(cx);
            assert_eq!(studio1.core.board().unwrap().title(), "Offline Title");
            assert!(
                !ref_core::sync::read_only(&studio1.core),
                "disconnected drive must not demote tab to read-only"
            );
        });

        broker.shutdown();
        drop(handle);
    }

    #[test]
    fn menu_and_shortcut_tab_moves_are_blocked_while_restart_is_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("config");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let platform = gpui_test_platform::TestPlatform::new();
        let broker_slot = Rc::new(RefCell::new(None));
        let win_a_slot = Rc::new(Cell::new(None));
        let win_b_slot = Rc::new(Cell::new(None));
        let tab2_slot = Rc::new(Cell::new(None));

        let app = gpui_kit::Application::with_platform(platform);
        let handle = app.run_embedded({
            let broker_slot = broker_slot.clone();
            let win_a_slot = win_a_slot.clone();
            let win_b_slot = win_b_slot.clone();
            let tab2_slot = tab2_slot.clone();
            move |cx| {
                let broker = init_test_workspace(config_dir, lib_dir, cx);
                *broker_slot.borrow_mut() = Some(broker);
                let (id_a, _, _) = open_visible_test_window(cx);
                let (id_b, _, _) = open_visible_test_window(cx);
                let t2 = cx
                    .update_window(cx.global::<DesktopWorkspace>().hosts[&id_a].window, |_, window, cx| {
                        add_home(id_a, None, false, false, window, cx).read(cx).tab
                    })
                    .unwrap();
                win_a_slot.set(Some(id_a));
                win_b_slot.set(Some(id_b));
                tab2_slot.set(Some(t2));
            }
        });

        let broker = broker_slot.borrow().clone().unwrap();
        let win_a = win_a_slot.get().unwrap();
        let win_b = win_b_slot.get().unwrap();
        let tab2 = tab2_slot.get().unwrap();
        assert!(broker.begin_update_restart(ref_core::settings::UpdateStatus::Restarting {
            version: "1.0.1".into(),
            notes: String::new(),
        }));

        handle.update(|cx| {
            assert!(!tab_move::can_start_tab_move(cx));
            tab_move::move_to_new_window(tab2, cx);
            assert_eq!(cx.global::<DesktopWorkspace>().tabs.active_owner(tab2), Some(win_a));
            assert_eq!(cx.global::<DesktopWorkspace>().tabs.window_count(), 2);

            tab_move::move_to_existing_window(tab2, win_b, 0, cx);
            assert_eq!(cx.global::<DesktopWorkspace>().tabs.active_owner(tab2), Some(win_a));
        });

        broker.fail_update_restart("aborted".into());
        handle.update(|cx| {
            assert!(tab_move::can_start_tab_move(cx));
            tab_move::move_to_existing_window(tab2, win_b, 0, cx);
            assert_eq!(cx.global::<DesktopWorkspace>().tabs.active_owner(tab2), Some(win_b));
        });

        broker.shutdown();
        drop(handle);
    }

    #[test]
    fn mouse_routing_while_maximized_and_locked() {
        // Right-drag routing table: PureRef preset moves window when normal, pans when maximized,
        // and refuses to move when locked; non-MoveWindow presets (e.g. MiRef) are never intercepted.
        for (moves_win, max, locked, want) in [
            (true, false, false, RightDragAction::MoveWindow),
            (true, true, false, RightDragAction::PanCanvas),
            (true, true, true, RightDragAction::PanCanvas),
            (true, false, true, RightDragAction::Ignore),
            (false, false, false, RightDragAction::Ignore),
            (false, true, false, RightDragAction::Ignore),
            (false, false, true, RightDragAction::Ignore),
        ] {
            assert_eq!(
                route_right_drag(moves_win, max, locked),
                want,
                "route_right_drag({moves_win}, {max}, {locked})"
            );
        }

        // Left-drag pan while locked only engages for a plain single press on empty canvas.
        use ref_core::tool::Tool;
        let base = LeftPress {
            window_locked: true,
            canvas_locked: false,
            tool: Tool::Select,
            crop_mode: false,
            editing_text: false,
            modifiers: false,
            held: None,
            clicks: 1,
            empty_canvas: true,
        };
        assert!(should_pan_left_while_locked(base));
        let blocked: [(&str, LeftPress); 9] = [
            ("unlocked", LeftPress { window_locked: false, ..base }),
            ("camera locked", LeftPress { canvas_locked: true, ..base }),
            ("other tool", LeftPress { tool: Tool::Draw, ..base }),
            ("crop", LeftPress { crop_mode: true, ..base }),
            ("text edit", LeftPress { editing_text: true, ..base }),
            ("modifier", LeftPress { modifiers: true, ..base }),
            ("held tool", LeftPress { held: Some('c'), ..base }),
            ("double-click", LeftPress { clicks: 2, ..base }),
            ("on item/handle", LeftPress { empty_canvas: false, ..base }),
        ];
        for (name, press) in blocked {
            assert!(!should_pan_left_while_locked(press), "{name}");
        }
    }

    #[test]
    fn resize_to_selection_geometry_and_new_window_stagger() {
        let work = [0.0_f32, 25.0, 1440.0, 875.0];
        let min = [320.0_f32, 240.0];
        let win = [100.0_f32, 100.0, 1200.0, 800.0];

        // Fits at current zoom: preserves zoom, centers selection inside padded window.
        let cam = ref_core::camera::Camera { x: 200.0, y: 150.0, zoom: 1.5, flip_x: false };
        let extent = [100.0, 100.0, 400.0, 300.0]; // 300x200 world -> 450x300 screen
        let plan = plan_resize_to_selection(win, extent, cam, work, min, 16.0, 0.0).unwrap();
        assert_eq!(plan.frame[2], 482.0);
        assert_eq!(plan.frame[3], 332.0);
        assert!((plan.camera.zoom - 1.5).abs() < 1e-9);
        let centered = plan.camera.to_screen([250.0, 200.0]);
        assert!((centered[0] - 241.0).abs() < 1e-6);
        assert!((centered[1] - 166.0).abs() < 1e-6);

        // Tiny selection clamps up to min window size while keeping selection centered.
        let tiny = plan_resize_to_selection(win, [0.0, 0.0, 40.0, 30.0], cam, work, min, 16.0, 0.0).unwrap();
        assert_eq!(tiny.frame[2], 320.0);
        assert_eq!(tiny.frame[3], 240.0);
        assert!((tiny.camera.zoom - 1.5).abs() < 1e-9);

        // Oversized selection clamps to work area and scales zoom down to fit with padding.
        let huge = plan_resize_to_selection(win, [0.0, 0.0, 2000.0, 1500.0], cam, work, min, 16.0, 0.0).unwrap();
        assert_eq!(huge.frame, [0.0, 25.0, 1440.0, 875.0]);
        assert!(huge.camera.zoom < cam.zoom);
        let top_left = huge.camera.to_screen([0.0, 0.0]);
        let bot_right = huge.camera.to_screen([2000.0, 1500.0]);
        assert!(top_left[0] >= 15.5 && bot_right[0] <= 1424.5);
        assert!(top_left[1] >= 15.5 && bot_right[1] <= 859.5);

        // Horizontally flipped camera keeps flip_x and centers the world extent accurately.
        let flipped_cam = ref_core::camera::Camera { x: 800.0, y: 100.0, zoom: 1.0, flip_x: true };
        let flipped = plan_resize_to_selection(win, [100.0, 50.0, 500.0, 350.0], flipped_cam, work, min, 16.0, 0.0).unwrap();
        assert!(flipped.camera.flip_x);
        let fc = flipped.camera.to_screen([300.0, 200.0]);
        assert!((fc[0] - f64::from(flipped.frame[2]) * 0.5).abs() < 1e-6);
        assert!((fc[1] - f64::from(flipped.frame[3]) * 0.5).abs() < 1e-6);

        // A 38 px tab strip on top: the selection sits fully below it, centered in the visible area.
        let strip = plan_resize_to_selection(win, extent, cam, work, min, 16.0, 38.0).unwrap();
        assert_eq!((strip.frame[2], strip.frame[3]), (482.0, 370.0));
        let top_left = strip.camera.to_screen([100.0, 100.0]);
        let bottom = strip.camera.to_screen([400.0, 300.0]);
        assert!((top_left[1] - (38.0 + 16.0)).abs() < 1e-6, "{top_left:?}");
        assert!((bottom[1] - (370.0 - 16.0)).abs() < 1e-6, "{bottom:?}");
        // Same screen spot as without the strip: the visible area's centre maps to the old centre.
        assert_eq!(strip.frame[1] + 38.0 + (370.0 - 38.0) * 0.5, plan.frame[1] + 332.0 * 0.5);

        // New window staggers from origin and clears maximized state.
        let origin = platform::WindowRect {
            x: 100.0,
            y: 80.0,
            width: 1100.0,
            height: 700.0,
            maximized: true,
            display_uuid: Some("d1".into()),
        };
        let next = next_new_window_rect(Some(origin), [1280.0, 800.0]);
        assert_eq!((next.x, next.y, next.width, next.height, next.maximized), (128.0, 108.0, 1100.0, 700.0, false));
    }

    #[test]
    fn default_window_mode_lock_maximized_and_app_opacity_policies() {
        // defaultWindowMode (#125)
        assert_eq!(
            default_window_mode_plan(DefaultWindowMode::from_setting(Some("normal"))),
            DefaultWindowModePlan { action: None, maximize: false },
        );
        assert_eq!(
            default_window_mode_plan(DefaultWindowMode::from_setting(Some("alwaysOnTop"))),
            DefaultWindowModePlan { action: Some(Action::AlwaysOnTop), maximize: false },
        );
        assert_eq!(
            default_window_mode_plan(DefaultWindowMode::from_setting(Some("alwaysOnBottom"))),
            DefaultWindowModePlan { action: Some(Action::AlwaysOnBottom), maximize: false },
        );
        assert_eq!(
            default_window_mode_plan(DefaultWindowMode::from_setting(Some("maximized"))),
            DefaultWindowModePlan { action: None, maximize: true },
        );
        assert_eq!(
            default_window_mode_plan(DefaultWindowMode::from_setting(Some("overlay"))),
            DefaultWindowModePlan { action: Some(Action::OverlayMode), maximize: false },
        );
        assert_eq!(DefaultWindowMode::from_setting(None), DefaultWindowMode::Normal);

        // lockWindowMaximized (#129)
        assert!(!effective_window_locked(false, false, true));
        assert!(effective_window_locked(false, true, true));
        assert!(!effective_window_locked(false, true, false));
        assert!(effective_window_locked(true, false, false));
        assert!(effective_window_locked(true, true, false));

        // appOpacity JSON parsing + clamping (#120)
        assert!((app_opacity_from_json(br#"{"appOpacity": 80}"#) - 0.80).abs() < 1e-9);
        assert!((app_opacity_from_json(br#"{"appOpacity": 2}"#) - 0.10).abs() < 1e-9);
        assert!((app_opacity_from_json(br#"{"appOpacity": 150}"#) - 1.0).abs() < 1e-9);
        assert!((app_opacity_from_json(br#"{}"#) - 1.0).abs() < 1e-9);
    }
}
