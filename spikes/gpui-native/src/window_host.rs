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
use ref_core::{Event, action::Action, i18n::tr, theme};
use std::cell::Cell;
use std::collections::HashMap;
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
                                    if modes.overlay && modes.click_through {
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
        cx.on_window_closed(|cx, _| {
            let ws = cx.global::<Self>();
            // Restore can discard its last candidate before opening the Home fallback.
            if ws.startup_complete && ws.tabs.is_empty() && cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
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

    fn views(&self) -> Vec<View> {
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
                tab_strip::TabView {
                    id: tab.id(),
                    title: tab_title(title),
                    kind,
                    active: Some(tab.id()) == active,
                    can_accept_transfer,
                    favicon,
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
                    view.update(cx, |studio, cx| studio.refresh_native_menus(window, cx));
                }
            } else {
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
            view.update(cx, |studio, cx| {
                studio.mount(
                    canvas,
                    self.drop_enabled.clone(),
                    self.stage_claim.clone(),
                    self.visible,
                    window,
                    cx,
                );
            });
            self._view_changed = Some(cx.observe(&view, |_, _, cx| cx.notify()));
            self.mounted = Some((tab, view));
        } else {
            platform::set_window_flags(window, false, false, false, 1.);
            platform::set_click_through_hotkey_for_window(window, false);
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
        if tab_move::cancel_before_close(self.id, cx) {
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
        self.detach(window, cx);
        let ws = cx.global_mut::<DesktopWorkspace>();
        ws.tabs.remove_window(self.id);
        ws.hosts.remove(&self.id);
        ws.tab_strips.remove(&self.id);
        for (tab, _) in &views {
            ws.home.remove(tab);
        }
        for (_, view) in views {
            view.update(cx, |studio, _| studio.flush_before_quit());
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
        if let Some(view) = &view {
            let studio = view.read(cx);
            strip_visible = tab_strip::visible(studio);
            if strip_visible {
                insets = tab_strip::insets(
                    studio.core.traffic_light_clear_w(),
                    studio.core.win_caption_clear_w(),
                );
                windows = studio.core.platform().is_windows();
                has_selection = strip_has_selection(&studio.core);
            }
        }
        let content: AnyElement = match view {
            Some(view) => div().absolute().inset_0().child(view).into_any_element(),
            None => div().absolute().inset_0().into_any_element(),
        };
        let mut layer = Vec::new();
        if strip_visible {
            let tabs = cx.global::<DesktopWorkspace>().tab_views(self.id, cx);
            layer = tab_strip::render(
                self.id,
                &tabs,
                insets.0,
                insets.1,
                windows,
                has_selection,
                &mut self.strip,
                window,
                cx,
            );
            // The strip is an opaque titlebar row: the platform caption controls must be painted
            // above it (and above the studio's own copy, which the strip covers) so Minimise,
            // Maximise/Snap and Close stay visible and hit-testable on every tab kind.
            layer.extend(platform::render_window_controls(window, false));
        }
        if !strip_visible {
            cx.global_mut::<DesktopWorkspace>().tab_strips.remove(&self.id);
        }
        let root = div().relative().size_full();
        // The strip and its buttons occlude mouse hitboxes behind them. Observe the capture
        // phase without adding a hitbox so caption buttons, close, + and menus still own presses.
        let root = root.when(strip_visible, |root| root.child(tab_move::pointer_listener(self.id)));
        root.child(content).children(layer)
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
        }
    }
}

fn click_through_off() -> Event {
    Event::Ui(
        ref_core::ui::Panel::Overlay,
        "overlay:click-through".into(),
        ref_core::ui::Value::Bool(false),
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
            traffic_light_position: cfg!(target_os = "macos").then(|| point(px(crate::shell::tab_strip::LIGHTS_X), px(13.5))),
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

pub(crate) fn close_tab(id: WindowId, tab: TabId, cx: &mut App) {
    if cx
        .global::<DesktopWorkspace>()
        .tabs
        .locate(tab)
        .is_none_or(|loc| loc.window != id)
    {
        return;
    }
    if update_host(id, cx, |host, window, cx| {
        if cx
            .global::<DesktopWorkspace>()
            .tabs
            .window(id)
            .is_some_and(|win| win.len() == 1)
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
        ws.tabs.close_tab(tab);
        ws.home.remove(&tab);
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

pub(crate) fn apply_update(tab: TabId, cx: &mut App) {
    if preflight_workspace(cx).is_some()
        && let Some(view) = cx.global::<DesktopWorkspace>().view(tab)
    {
        view.read(cx).services.apply_update();
    }
}

pub(crate) fn request_quit(cx: &mut App) {
    if cx.global::<DesktopWorkspace>().quitting {
        return;
    }
    tab_move::cancel_for_quit(cx);
    let Some(windows) = preflight_workspace(cx) else {
        return;
    };
    cx.global_mut::<DesktopWorkspace>().quitting = true;
    crate::open_routing::stage_clean_quit_manifest(cx);
    for id in windows {
        let _ = update_host(id, cx, |host, window, cx| host.finalize(window, cx));
    }
    cx.quit();
}

fn texture_share(total: u64, visible_windows: usize) -> u64 {
    total / visible_windows.max(1) as u64
}

fn visible_budget_share(total: u64, hosts_visible: impl IntoIterator<Item = bool>) -> u64 {
    let visible = hosts_visible.into_iter().filter(|visible| *visible).count();
    texture_share(total, visible)
}

fn rebalance_later(cx: &mut App) {
    cx.defer(|cx| {
        let hosts: Vec<_> = cx
            .global::<DesktopWorkspace>()
            .hosts
            .values()
            .cloned()
            .collect();
        let visible = hosts.iter().filter(|host| host.visible).count();
        let budget = cx.global::<DesktopWorkspace>().texture_budget;
        for host in hosts.into_iter().filter(|host| host.visible) {
            let _ = host.view.update(cx, |host, cx| {
                if let Some((_, view)) = &host.mounted {
                    let total = budget.unwrap_or_else(|| view.read(cx).core.texture_budget_bytes());
                    if let Some(canvas) = &host.canvas {
                        canvas
                            .renderer
                            .set_texture_budget(texture_share(total, visible));
                    }
                }
            });
        }
    });
}

pub(crate) fn visible_texture_budget(total: u64, cx: &App) -> u64 {
    let ws = cx.global::<DesktopWorkspace>();
    visible_budget_share(
        ws.texture_budget.unwrap_or(total),
        ws.hosts.values().map(|host| host.visible),
    )
}

pub(crate) fn texture_budget_changed(total: u64, cx: &mut App) {
    cx.global_mut::<DesktopWorkspace>().texture_budget = Some(total);
    rebalance_later(cx);
}

/// Add a Home tab to `id` and select it (`+` in the tab strip and `Cmd/Ctrl+T`).
pub(crate) fn new_home_tab(id: WindowId, cx: &mut App) {
    let _ = update_host(id, cx, |host, window, cx| {
        add_home(host.id, None, false, false, window, cx);
        host.refresh(window, cx);
    });
    rebalance_later(cx);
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
    fn visible_hosts_and_harness_drive_budget_division() {
        let budget = 256 * 1024 * 1024;
        // Hidden/occluded hosts do not dilute visible windows' texture budget.
        assert_eq!(visible_budget_share(budget, [true, false]), budget);
        assert_eq!(visible_budget_share(budget, [true, true, false]), 128 * 1024 * 1024);
        assert_eq!(visible_budget_share(budget, [false, false]), budget);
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
                ("mod+t", Action::NewTab),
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
}
