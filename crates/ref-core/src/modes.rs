//! Focus, assets-only overlay and slideshow state independent of the window system.
use crate::theme;
use crate::action::Action;
use crate::camera::{self, Camera};
use crate::keys::Chord;
use crate::settings::Value;
use crate::{Core, Effect, Event};
use ref_editor::{Kind, Node};

/// Whole-view GPU shader filter mode (view-only; never alters files, board data, or peer sync).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewFilter {
    /// Unfiltered display.
    #[default]
    Normal,
    /// Whole-canvas luminance grayscale.
    Grayscale,
    /// Whole-canvas contrast adjustment (`0..=200%`).
    Contrast,
    /// Whole-canvas luminance threshold line-art view (`0..=255`).
    LineArt,
    /// Isolate red channel.
    Red,
    /// Isolate green channel.
    Green,
    /// Isolate blue channel.
    Blue,
}

impl ViewFilter {
    /// Stable settings key string for this filter mode.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Grayscale => "grayscale",
            Self::Contrast => "contrast",
            Self::LineArt => "line-art",
            Self::Red => "red",
            Self::Green => "green",
            Self::Blue => "blue",
        }
    }

    /// Parse a persisted settings string into a filter mode, defaulting to [`Self::Normal`].
    pub fn from_setting(raw: &str) -> Self {
        match raw {
            "grayscale" => Self::Grayscale,
            "contrast" => Self::Contrast,
            "line-art" => Self::LineArt,
            "red" => Self::Red,
            "green" => Self::Green,
            "blue" => Self::Blue,
            _ => Self::Normal,
        }
    }

    /// Numeric shader mode ID packed into `ref-canvas` frame header flags (`0..=6`).
    pub const fn shader_mode(self) -> u8 {
        match self {
            Self::Normal => 0,
            Self::Grayscale => 1,
            Self::Contrast => 2,
            Self::LineArt => 3,
            Self::Red => 4,
            Self::Green => 5,
            Self::Blue => 6,
        }
    }
}

/// Shared painter's view-check state exposed by [`Core`] to shells and renderers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewCheck {
    /// Active whole-view shader filter.
    pub filter: ViewFilter,
    /// Contrast percentage in `0..=200` (`100` = neutral).
    pub contrast: i64,
    /// Global luminance threshold for line-art mode in `0..=255`.
    pub line_threshold: i64,
    /// Whether the whole canvas view is mirrored horizontally.
    pub flip_x: bool,
}

impl ViewCheck {
    /// Numeric parameter byte packed into `ref-canvas` frame header flags (`0..=255`).
    pub fn shader_param(self) -> u8 {
        match self.filter {
            ViewFilter::Contrast => self.contrast.clamp(0, 200) as u8,
            ViewFilter::LineArt => self.line_threshold.clamp(0, 255) as u8,
            _ => 0,
        }
    }
}

/// Ordered slideshow cursor and optional timed playback.
#[derive(Debug)]
pub struct Slideshow {
    /// Slide identifiers, frozen at entry in Studio order.
    pub ids: Vec<String>,
    /// Current zero-based slide index.
    pub index: usize,
    /// Whether timed playback is running.
    pub playing: bool,
    /// Delay between slides, in milliseconds.
    pub interval_ms: u64,
    /// Timer is set but halted (Space); `playing` is false meanwhile.
    pub paused: bool,
    /// Random order: every slide shows once per round before any repeats.
    pub shuffle: bool,
    /// Random order (`slideshowOrder = random`): any slide but the one just shown, repeats allowed later.
    pub random: bool,
    /// Timer choice is a custom length rather than a preset.
    pub custom: bool,
    /// Last custom timer length, in milliseconds.
    pub custom_ms: u64,
    last_ms: u64,
    /// Time already spent on the slide when paused.
    elapsed_ms: u64,
    /// Shuffle: indices not yet shown this round.
    bag: Vec<usize>,
    /// Shuffle: slides shown before the current one, for going back.
    history: Vec<usize>,
    rng: u64,
    /// Camera before entering slideshow, restored on exit in read-only viewer mode.
    prev_camera: Camera,
}

/// Timer presets in milliseconds (Off and Custom sit around them).
pub const TIMER_PRESETS: [u64; 4] = [30_000, 60_000, 120_000, 300_000];
const CUSTOM_DEFAULT_MS: u64 = 45_000;
const CUSTOM_STEP_MS: u64 = 15_000;

impl Slideshow {
    fn next_rand(&mut self, below: usize) -> usize {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % below.max(1) as u64) as usize
    }
    /// Refill the bag with every slide but the current one, in random order.
    fn refill(&mut self) {
        self.bag = (0..self.ids.len()).filter(|&i| i != self.index).collect();
        for i in (1..self.bag.len()).rev() {
            let j = self.next_rand(i + 1);
            self.bag.swap(i, j);
        }
    }
    /// Move to `index`, tracking shuffle history and the unseen bag.
    fn go(&mut self, index: usize) {
        if index != self.index { self.history.push(self.index); }
        self.index = index;
        self.bag.retain(|&i| i != index);
        if self.history.len() > 1000 { self.history.remove(0); }
    }
    /// Next index: linear wrap, or the next unseen slide of the shuffled round.
    fn advance(&mut self) {
        if self.random {
            if self.ids.len() < 2 { return; }
            let mut next = self.next_rand(self.ids.len() - 1);
            if next >= self.index { next += 1; }
            self.go(next);
            return;
        }
        if !self.shuffle {
            self.index = (self.index + 1) % self.ids.len();
            return;
        }
        if self.ids.len() < 2 { return; }
        if self.bag.is_empty() { self.refill(); }
        if let Some(next) = self.bag.pop() { self.go(next); }
    }
    fn retreat(&mut self) {
        if !self.shuffle && !self.random {
            self.index = (self.index + self.ids.len() - 1) % self.ids.len();
        } else if let Some(prev) = self.history.pop() {
            self.index = prev;
        }
    }
    /// Whether the timer is chosen (running or paused).
    pub fn timer_on(&self) -> bool { self.playing || self.paused }
    /// Fraction of the current slide's time still left, `1.` at the start, for the countdown bar.
    pub fn remaining(&self, now_ms: u64) -> f64 {
        let spent = if self.playing { now_ms.saturating_sub(self.last_ms) } else { self.elapsed_ms };
        (1. - spent as f64 / self.interval_ms.max(1) as f64).clamp(0., 1.)
    }
}

/// Desktop window stacking level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WindowLevel {
    /// Ordinary window stacking level.
    #[default]
    Normal,
    /// Float above all other applications.
    Top,
    /// Stay behind ordinary windows on the desktop.
    Bottom,
    /// Float above one target application (macOS pid) or top-level window (Windows HWND).
    AboveApp(u64),
}

/// One running application or top-level window returned by the OS for "Always on top of…".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppWindow {
    /// Platform-specific target identifier (macOS pid or Windows HWND).
    pub id: u64,
    /// Display name shown in the picker.
    pub label: String,
}

/// Transient view modes; canvas and overlay preferences persist through `settings`.
#[derive(Debug)]
pub struct State {
    /// Whether only the focus exit hint is visible.
    pub focus: bool,
    /// Whether the assets-only transparent window is active.
    pub overlay: bool,
    /// Normal window's stacking level, restored on overlay exit.
    pub level: WindowLevel,
    /// Overlay window's always-on-top pin preference (default true), persisted across restarts.
    pub overlay_on_top: bool,
    /// Whether the overlay ignores pointer input (shell binds global hotkey `⌃⌥O` to exit).
    pub click_through: bool,
    /// Standalone click-through transparency to mouse input (`⌘T` / `Ctrl+T`), independent of overlay mode.
    pub transparent_to_mouse: bool,
    /// Whether desktop window geometry is locked (cannot move or resize; plain Left MB pans).
    pub window_locked: bool,
    /// Overlay window opacity, a finite factor in 0..=1, persisted across restarts.
    pub opacity: f64,
    /// Active slideshow; the shell renders only its current slide on a full-screen stage.
    pub slideshow: Option<Slideshow>,
}

impl Default for State {
    fn default() -> Self {
        Self { focus: false, overlay: false, level: WindowLevel::Normal, overlay_on_top: true,
            click_through: false, transparent_to_mouse: false, window_locked: false, opacity: 1., slideshow: None }
    }
}

impl State {
    /// Effective window stacking level: overlay mode honours its own pin preference; standalone
    /// click-through keeps the window on top and restores `level` once turned off.
    pub fn effective_level(&self) -> WindowLevel {
        if self.overlay {
            if self.overlay_on_top { WindowLevel::Top } else { WindowLevel::Normal }
        } else if self.transparent_to_mouse {
            WindowLevel::Top
        } else {
            self.level
        }
    }

    /// Whether pointer input currently passes through the window (standalone `TransparentToMouse`
    /// or click-through overlay mode).
    pub fn effective_click_through(&self) -> bool {
        self.transparent_to_mouse || (self.overlay && self.click_through)
    }

    /// Initialize persisted overlay preferences from validated settings.
    pub(crate) fn from_settings(settings: &crate::settings::Settings) -> Self {
        let opacity = match settings.get("overlayOpacity") {
            Some(Value::Int(pct)) => (*pct as f64 / 100.).clamp(0., 1.),
            _ => 1.,
        };
        let click_through = settings.get("overlayClickThrough") == Some(&Value::Bool(true));
        let overlay_on_top = settings.get("overlayAlwaysOnTop") != Some(&Value::Bool(false));
        Self { overlay_on_top, click_through, opacity, ..Self::default() }
    }
    /// Whether ordinary board chrome and dialogs are hidden.
    pub fn hides_chrome(&self) -> bool { self.focus || self.overlay || self.slideshow.is_some() }

    /// Whether a canvas item is visible in the current mode.
    pub fn shows(&self, node: &Node) -> bool {
        if node.hidden {
            return false;
        }
        if let Some(slide) = &self.slideshow {
            return slide.ids.get(slide.index) == Some(&node.id);
        }
        !self.overlay || overlay_asset(node)
    }
}

/// Overlay assets: media, reaction stickers, colour swatches and notes (`13-overlay-mode.html`).
pub fn overlay_asset(node: &Node) -> bool {
    matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video | Kind::Sticker | Kind::Swatch | Kind::Note)
}

/// Studio order: multiple selected images/GIFs retain selection order; otherwise spatial y/x/z order.
/// Pages and frames are containers, not slides, matching the editor slideshow order.
pub fn slideshow_order(items: &[&Node], selection: &[String]) -> (Vec<String>, usize) {
    let is_slide = |node: &&Node| !node.hidden && matches!(node.kind, Kind::Image | Kind::Gif);
    let selected: Vec<_> = selection.iter()
        .filter_map(|id| items.iter().copied().find(|node| &node.id == id)).filter(is_slide).collect();
    if selected.len() >= 2 {
        return (selected.iter().map(|node| node.id.clone()).collect(), 0);
    }
    let mut all: Vec<_> = items.iter().copied().filter(is_slide).collect();
    all.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)).then(a.z.total_cmp(&b.z)));
    let index = selected.first().and_then(|node| all.iter().position(|item| item.id == node.id)).unwrap_or(0);
    (all.iter().map(|node| node.id.clone()).collect(), index)
}

pub(crate) fn setting(core: &Core, key: &str) -> bool {
    core.settings.get(key) == Some(&Value::Bool(true))
}

/// PureRef `titleBarVisibility` modes (`#117`) for when the top tab strip and traffic lights reveal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TitleBarVisibility {
    /// Always visible while UI is pinned or non-canvas-first; auto-hides when UI is unpinned.
    Always,
    /// Hidden until the pointer hovers the top window edge, UI is pinned, or held by a menu/drag.
    #[default]
    Hover,
    /// Hidden while idle; reveals whenever the cursor moves in the window (or hovered/pinned/held).
    CursorMove,
    /// Always hidden.
    Never,
}

impl TitleBarVisibility {
    /// Parse the `titleBarVisibility` setting value, defaulting to [`Self::Hover`].
    pub fn from_setting(raw: Option<&str>) -> Self {
        match raw {
            Some("hover") => Self::Hover,
            Some("cursorMove") => Self::CursorMove,
            Some("always") => Self::Always,
            Some("never") => Self::Never,
            _ => Self::Hover,
        }
    }
}

/// Pure inputs to [`titlebar_shown`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TitleBarInputs {
    pub hides_chrome: bool,
    pub canvas_first: bool,
    pub pinned: bool,
    pub edge_hovered: bool,
    pub cursor_active: bool,
    pub held: bool,
}

/// Whether the title bar (tab strip, top actions, native window buttons) should be revealed.
pub const fn titlebar_shown(mode: TitleBarVisibility, i: TitleBarInputs) -> bool {
    if i.hides_chrome {
        return false;
    }
    match mode {
        TitleBarVisibility::Always | TitleBarVisibility::Hover => {
            !i.canvas_first || i.pinned || i.edge_hovered || i.held
        }
        TitleBarVisibility::CursorMove => {
            !i.canvas_first || i.pinned || i.edge_hovered || i.cursor_active || i.held
        }
        TitleBarVisibility::Never => false,
    }
}

/// Inputs of the edge-reveal rule for one window edge (bars and docked side panels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EdgeChrome {
    pub hides_chrome: bool,
    pub canvas_first: bool,
    pub pinned: bool,
    /// The pointer is at (or inside) this edge.
    pub edge: bool,
}

/// Chrome of one edge is shown unless a hiding mode is on; without `canvas_first` it is always shown,
/// otherwise when pinned, hovered, or held open by a drag, menu, popover, or focused panel input.
pub const fn edge_chrome_shown(c: &EdgeChrome, held: bool) -> bool {
    !c.hides_chrome && (!c.canvas_first || c.pinned || c.edge || held)
}

pub(crate) fn camera_locked(core: &Core) -> bool { setting(core, "canvasLocked") }

/// Whether interactive image crop mode is currently active on `core`.
pub fn is_crop_mode(core: &Core) -> bool { core.crop_mode }

pub(crate) fn window(core: &Core) -> Effect {
    Effect::Window {
        level: core.modes.effective_level(),
        transparent: core.modes.overlay,
        click_through: core.modes.effective_click_through(),
        opacity: if core.modes.overlay { core.modes.opacity } else { theme::app_opacity(core) as f64 / 100. },
    }
}

/// `Panel::Overlay` UI id whose `Value::Click` runs [`click_through_off`] from the desktop shell.
pub const CLICK_THROUGH_OFF: &str = "window:click-through-off";

pub(crate) const SKIP_CLICK_THROUGH_CONFIRM: &str = "skipClickThroughConfirm";

/// Idempotently turn every click-through off (standalone `TransparentToMouse` and overlay
/// click-through). Exit paths — the unlock pill and the global hotkey — use
/// this instead of the toggling action so two exits in one turn can never re-enable it.
pub fn click_through_off(core: &mut Core) -> Vec<Effect> {
    let mut effects = Vec::new();
    if core.modes.transparent_to_mouse {
        core.modes.transparent_to_mouse = false;
        effects.extend([window(core), Effect::View]);
    }
    if core.modes.overlay && core.modes.click_through {
        effects.extend(configure_overlay(core, core.modes.opacity, false));
    }
    effects
}

pub(crate) fn enable_click_through(core: &mut Core) -> Vec<Effect> {
    if core.board.is_none() || core.modes.effective_click_through() {
        return Vec::new();
    }
    if core.modes.overlay {
        return configure_overlay(core, core.modes.opacity, true);
    }
    let mut effects = core.cancel_gesture();
    core.modes.transparent_to_mouse = true;
    let key = core.shortcut_display(Action::TransparentToMouse)
        .unwrap_or_else(|| crate::keys::display_for("ctrl+alt+o", core.platform));
    effects.extend([
        window(core),
        Effect::Notice(format!(
            "{} {key} {}",
            crate::i18n::tr("Click-through on — press"),
            crate::i18n::tr("to unlock"),
        )),
        Effect::View,
    ]);
    effects
}

/// Set the normal window stacking level and emit the matching window effect.
pub fn set_level(core: &mut Core, level: WindowLevel) -> Vec<Effect> {
    core.modes.level = level;
    vec![window(core), Effect::View]
}

fn persist_overlay(core: &mut Core) {
    let pct = (core.modes.opacity * 100.).round().clamp(0., 100.) as i64;
    let _ = crate::settings::save_keys(&*core.store, &mut core.settings, &[
        ("overlayOpacity", Value::Int(pct)),
        ("overlayClickThrough", Value::Bool(core.modes.click_through)),
        ("overlayAlwaysOnTop", Value::Bool(core.modes.overlay_on_top)),
    ]);
}

/// Set overlay input and opacity, persisting both across restarts.
pub fn configure_overlay(core: &mut Core, opacity: f64, click_through: bool) -> Vec<Effect> {
    if !opacity.is_finite() { return Vec::new(); }
    core.modes.opacity = opacity.clamp(0., 1.);
    core.modes.click_through = click_through;
    persist_overlay(core);
    vec![window(core), Effect::View]
}

/// Toggle whether the overlay window floats above other applications, persisted across restarts.
pub(crate) fn toggle_overlay_on_top(core: &mut Core) -> Vec<Effect> {
    core.modes.overlay_on_top = !core.modes.overlay_on_top;
    persist_overlay(core);
    vec![window(core), Effect::View]
}

/// Configure automatic slideshow playback and remember the timer choice.
pub fn configure_slideshow(core: &mut Core, playing: bool, interval_ms: u64) -> Vec<Effect> {
    let Some(slide) = core.modes.slideshow.as_mut() else { return Vec::new() };
    slide.playing = playing;
    slide.paused = false;
    slide.elapsed_ms = 0;
    slide.interval_ms = interval_ms.clamp(250, 3_600_000);
    slide.last_ms = core.device.now_ms();
    persist_slideshow(core);
    vec![Effect::View]
}

fn persist_slideshow(core: &mut Core) {
    let Some(slide) = core.modes.slideshow.as_ref() else { return };
    let (shuffle, ms) = (slide.shuffle, if slide.timer_on() { slide.interval_ms as i64 } else { 0 });
    let _ = crate::settings::save_keys(&*core.store, &mut core.settings, &[
        ("slideshowShuffle", Value::Bool(shuffle)),
        ("slideshowTimerMs", Value::Int(ms)),
    ]);
}

/// Pause a running timer, resume a paused one, or start the remembered one when off.
/// How much slideshow chrome fades while idle: `always`, `controls` (default) or `all` (`slideshowFadeMode`, `#97`).
pub fn slideshow_fade_mode(core: &Core) -> &'static str {
    match core.settings.get("slideshowFadeMode") {
        Some(Value::Text(t)) if t == "always" => "always",
        Some(Value::Text(t)) if t == "all" => "all",
        _ => "controls",
    }
}

/// A manual camera move (zoom/pan) during a slideshow pauses timed playback (`#98`).
pub fn pause_on_manual_nav(core: &mut Core) {
    let now = core.device.now_ms();
    if let Some(slide) = core.modes.slideshow.as_mut().filter(|s| s.playing) {
        slide.elapsed_ms = now.saturating_sub(slide.last_ms);
        slide.playing = false;
        slide.paused = true;
    }
}

pub(crate) fn toggle_timer(core: &mut Core) -> Vec<Effect> {
    let now = core.device.now_ms();
    let Some(slide) = core.modes.slideshow.as_mut() else { return Vec::new() };
    if slide.playing {
        slide.elapsed_ms = now.saturating_sub(slide.last_ms);
        slide.playing = false;
        slide.paused = true;
    } else if slide.paused {
        slide.last_ms = now.saturating_sub(slide.elapsed_ms);
        slide.playing = true;
        slide.paused = false;
    } else {
        let ms = slide.interval_ms;
        return configure_slideshow(core, true, ms);
    }
    vec![Effect::View]
}

/// Toggle shuffle: a fresh round starts from the current slide.
pub(crate) fn toggle_shuffle(core: &mut Core) -> Vec<Effect> {
    let Some(slide) = core.modes.slideshow.as_mut() else { return Vec::new() };
    if slide.random { slide.random = false; slide.shuffle = true; } else { slide.shuffle = !slide.shuffle; }
    slide.history.clear();
    slide.refill();
    persist_slideshow(core);
    vec![Effect::View]
}

/// Cycle the slide order: ordered, shuffle, random (`slideshowOrder`, `#97`).
pub(crate) fn cycle_order(core: &mut Core) -> Vec<Effect> {
    let Some(slide) = core.modes.slideshow.as_mut() else { return Vec::new() };
    let next = if slide.random { "ordered" } else if slide.shuffle { "random" } else { "shuffle" };
    slide.shuffle = next == "shuffle";
    slide.random = next == "random";
    slide.history.clear();
    slide.refill();
    let _ = crate::settings::save_key(
        &*core.store, &mut core.settings, "slideshowOrder", Value::Text(next.into()),
    );
    vec![Effect::View]
}

/// Cycle the idle fade: controls only, everything, always (`slideshowFadeMode`, `#97`).
pub(crate) fn cycle_fade(core: &mut Core) -> Vec<Effect> {
    let next = match slideshow_fade_mode(core) { "controls" => "all", "all" => "always", _ => "controls" };
    let _ = crate::settings::save_key(
        &*core.store, &mut core.settings, "slideshowFadeMode", Value::Text(next.into()),
    );
    vec![Effect::View]
}

/// Cycle the timer Off, 30 s, 1 min, 2 min, 5 min, custom, Off.
pub(crate) fn cycle_timer(core: &mut Core) -> Vec<Effect> {
    let Some(slide) = core.modes.slideshow.as_mut() else { return Vec::new() };
    let (playing, paused, custom) = (slide.playing, slide.paused, slide.custom);
    let current = slide.interval_ms;
    let (on, ms) = if !playing && !paused { slide.custom = false; (true, TIMER_PRESETS[0]) }
        else if custom { (false, current) }
        else {
            match TIMER_PRESETS.iter().position(|&p| p == current) {
                Some(i) if i + 1 < TIMER_PRESETS.len() => (true, TIMER_PRESETS[i + 1]),
                _ => { slide.custom = true; (true, slide.custom_ms) }
            }
        };
    configure_slideshow(core, on, ms)
}

/// Grow or shrink the custom timer by `steps` of 15 s.
pub(crate) fn step_custom(core: &mut Core, steps: f64) -> Vec<Effect> {
    let Some(slide) = core.modes.slideshow.as_mut() else { return Vec::new() };
    if !steps.is_finite() || steps == 0. { return Vec::new(); }
    let ms = (slide.custom_ms as i64 + steps.signum() as i64 * CUSTOM_STEP_MS as i64).clamp(5_000, 3_600_000) as u64;
    slide.custom_ms = ms;
    slide.custom = true;
    let was_paused = slide.paused;
    let effects = configure_slideshow(core, true, ms);
    if was_paused && let Some(slide) = core.modes.slideshow.as_mut() { slide.playing = false; slide.paused = true; }
    effects
}

pub(crate) fn run(core: &mut Core, action: Action) -> Vec<Effect> {
    match action {
        Action::FocusMode => {
            if core.modes.overlay || core.modes.slideshow.is_some() {
                return Vec::new();
            }
            let mut effects = core.cancel_gesture();
            core.modes.focus = !core.modes.focus;
            core.popover = None;
            effects.push(Effect::View);
            effects
        }
        Action::OverlayMode => {
            let mut effects = core.cancel_gesture();
            core.modes.overlay = !core.modes.overlay;
            // Overlay owns click-through (with its own HUD + hotkey); a leftover standalone
            // `TransparentToMouse` would keep the window click-through with no visible way out.
            core.modes.transparent_to_mouse = false;
            core.popover = None;
            core.dialog = None;
            if core.modes.overlay {
                core.selection.clear();
                core.crop_mode = false;
                core.modes.slideshow = None;
                effects.push(Effect::Selection);
            }
            effects.extend([window(core), Effect::View]);
            effects
        }
        Action::AlwaysOnTop => {
            let next = if core.modes.level == WindowLevel::Top {
                WindowLevel::Normal
            } else {
                WindowLevel::Top
            };
            set_level(core, next)
        }
        Action::AlwaysOnBottom => {
            let next = if core.modes.level == WindowLevel::Bottom {
                WindowLevel::Normal
            } else {
                WindowLevel::Bottom
            };
            set_level(core, next)
        }
        Action::AlwaysOnTopOf => {
            if matches!(core.modes.level, WindowLevel::AboveApp(_)) {
                set_level(core, WindowLevel::Normal)
            } else {
                vec![Effect::ListAppWindows]
            }
        }
        Action::TransparentToMouse => {
            if core.modes.effective_click_through() {
                return click_through_off(core);
            }
            if core.board.is_none() || core.dialog == Some(crate::ui::Panel::Overlay) {
                return Vec::new();
            }
            core.reload_shared_settings(&[SKIP_CLICK_THROUGH_CONFIRM]);
            if setting(core, SKIP_CLICK_THROUGH_CONFIRM) {
                return enable_click_through(core);
            }
            core.setting_drafts.remove(crate::panels::overlay::CONFIRM_SKIP);
            let mut effects = core.cancel_gesture();
            effects.extend(core.open_dialog(crate::ui::Panel::Overlay, Vec::new()));
            effects
        }
        Action::LockWindow => {
            let mut effects = core.cancel_gesture();
            core.modes.window_locked = !core.modes.window_locked;
            effects.extend([Effect::Perform(Action::LockWindow), Effect::View]);
            effects
        }
        Action::CanvasGrayscale | Action::FlipView | Action::LockCamera | Action::SnapToGrid | Action::ToggleMinimap | Action::PinToolbars => {
            if action == Action::PinToolbars && !core.can_auto_hide_chrome() {
                return Vec::new();
            }
            let key = match action {
                Action::CanvasGrayscale => "canvasGray",
                Action::FlipView => "canvasFlipX",
                Action::LockCamera => "canvasLocked",
                Action::ToggleMinimap => "minimap",
                Action::PinToolbars => "uiPinned",
                _ => "snap",
            };
            let value = !setting(core, key);
            let state = core.ui_state(false, false);
            core.dispatch(Event::Set(key.into(), Value::Bool(value)), &state)
        }
        Action::ReleaseImageCache => vec![Effect::ReleaseImageCache],
        Action::PixelArtSharp => {
            let Some(board) = &core.board else { return Vec::new() };
            let mut items: Vec<_> = core.selection.iter().filter_map(|id| board.get(id).cloned())
                .filter(|node| !node.locked && matches!(node.kind, Kind::Image | Kind::Gif | Kind::Video))
                .collect();
            if items.is_empty() { return Vec::new(); }
            let next = !items.iter().all(|node| node.nearest);
            for node in &mut items { node.nearest = next; }
            core.commit_board(ref_editor::Command::Put { items })
        }
        Action::FitSelection => fit(core, true),
        Action::Slideshow => {
            if let Some(slide) = core.modes.slideshow.take() {
                if !core.caps.edit {
                    core.selection.clear();
                    core.camera = slide.prev_camera;
                    return vec![Effect::Selection, Effect::View];
                }
                core.selection = slide.ids.get(slide.index).cloned().into_iter().collect();
                let mut effects = fit(core, true);
                effects.extend([Effect::Selection, Effect::View]);
                return effects;
            }
            let Some(board) = &core.board else { return Vec::new() };
            let items = board.items();
            let selection = crate::arrange::expand_groups(&items, &core.selection);
            let (ids, index) = slideshow_order(&items, &selection);
            if ids.is_empty() {
                return vec![
                    Effect::Notice(crate::i18n::tr("Add an image or GIF to start a slideshow.").into_owned()),
                    Effect::View,
                ];
            }
            let mut effects = core.cancel_gesture();
            core.popover = None;
            core.dialog = None;
            let now = core.device.now_ms();
            let order = core.settings.get("slideshowOrder").and_then(|v| if let Value::Text(t) = v { Some(t.clone()) } else { None })
                .unwrap_or_default();
            let random = order == "random";
            let shuffle = !random && (order == "shuffle" || setting(core, "slideshowShuffle"));
            let saved = match core.settings.get("slideshowTimerMs") { Some(Value::Int(ms)) => (*ms).max(0) as u64, _ => 0 };
            let custom = saved > 0 && !TIMER_PRESETS.contains(&saved);
            let mut slide = Slideshow {
                ids, index, playing: saved > 0, interval_ms: if saved > 0 { saved } else { TIMER_PRESETS[0] },
                paused: false, shuffle, random, custom, custom_ms: if custom { saved } else { CUSTOM_DEFAULT_MS },
                last_ms: now, elapsed_ms: 0, bag: Vec::new(), history: Vec::new(),
                rng: now.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
                prev_camera: core.camera,
            };
            slide.refill();
            core.modes.slideshow = Some(slide);
            effects.extend(fit_slide(core));
            effects
        }
        Action::NextSlide => step(core, 1),
        Action::PreviousSlide => step(core, -1),
        Action::SlideshowPlay => toggle_timer(core),
        _ => Vec::new(),
    }
}

/// Show one image full-screen: the slideshow, opened paused on that image, so swipes step through the others.
pub(crate) fn open_image(core: &mut Core, id: &str) -> Vec<Effect> {
    if core.modes.slideshow.is_some() || core.board.as_ref().and_then(|b| b.get(id)).is_none() { return Vec::new(); }
    let before = core.selection.clone();
    core.selection = vec![id.to_owned()];
    let mut effects = run(core, Action::Slideshow);
    match core.modes.slideshow.as_mut() {
        Some(slide) => {
            if slide.playing { slide.playing = false; slide.paused = true; }
            if !core.caps.edit {
                core.selection.clear();
            }
            if core.selection != before { effects.push(Effect::Selection); }
        }
        None => core.selection = before,
    }
    effects
}

pub(crate) fn fit(core: &mut Core, selection: bool) -> Vec<Effect> {
    if camera_locked(core) { return Vec::new(); }
    let Some(board) = &core.board else { return Vec::new() };
    let items: Vec<_> = board.items().into_iter()
        .filter(|node| !node.hidden)
        .filter(|node| !selection || core.selection.is_empty() || core.selection.contains(&node.id))
        .filter(|node| !core.modes.overlay || overlay_asset(node)).collect();
    let Some(extent) = camera::extent(&items) else { return Vec::new() };
    if core.viewport[2] <= 0. || core.viewport[3] <= 0. { return Vec::new(); }
    core.camera = Camera::fit_flipped(extent, core.viewport, core.camera.flip_x);
    vec![Effect::View]
}

/// Viewport changed from `old` to the area now in `core.viewport`: with `scaleSceneOnResize` the
/// camera zooms proportionally (`#126`). Call before `fit_slide`-style refits; no-op otherwise.
pub fn scale_scene_on_resize(core: &mut Core, old: [f64; 4]) -> Vec<Effect> {
    if !setting(core, "scaleSceneOnResize") || core.modes.slideshow.is_some() || camera_locked(core) {
        return Vec::new();
    }
    let next = core.camera.scaled_for_resize(old, core.viewport);
    if next == core.camera { return Vec::new(); }
    core.camera = next;
    vec![Effect::View]
}

pub(crate) fn fit_slide(core: &mut Core) -> Vec<Effect> {
    if let Some(node) = core.modes.slideshow.as_ref()
        .and_then(|slide| slide.ids.get(slide.index))
        .and_then(|id| core.board.as_ref()?.get(id)) {
        if core.viewport[2] > 0. && core.viewport[3] > 0. {
            // The slide sits in a fixed stage centred in the whole window, not in the board's working area.
            let [vx, vy, vw, vh] = core.viewport;
            // Canvas-first: the viewport already is the whole window.
            let window = if core.canvas_first() {
                [vx, vy, vw, vh]
            } else {
                let (ix, top) = (f64::from(theme::VIEW_INSET_X), f64::from(theme::TITLEBAR_H + theme::VIEW_INSET_TOP));
                [vx - ix, vy - top, vw + ix * 2., vh + top + f64::from(theme::VIEW_INSET_BOTTOM)]
            };
            let (sx, sy) = (f64::from(theme::SLIDE_INSET_X), f64::from(theme::SLIDE_INSET_Y));
            let stage = [window[0] + sx, window[1] + sy, (window[2] - sx * 2.).max(1.), (window[3] - sy * 2.).max(1.)];
            core.camera = Camera::fit_flipped([node.x, node.y, node.x + node.width, node.y + node.height], stage, core.camera.flip_x);
        }
    }
    vec![Effect::View]
}

fn step(core: &mut Core, delta: i64) -> Vec<Effect> {
    let Some(slide) = core.modes.slideshow.as_mut() else { return Vec::new() };
    if slide.ids.is_empty() { return Vec::new(); }
    if delta >= 0 { slide.advance() } else { slide.retreat() }
    slide.last_ms = core.device.now_ms();
    slide.elapsed_ms = 0;
    fit_slide(core)
}

pub(crate) fn jump_to(core: &mut Core, index: usize) -> Vec<Effect> {
    let Some(slide) = core.modes.slideshow.as_mut() else { return Vec::new() };
    if index >= slide.ids.len() { return Vec::new(); }
    slide.go(index);
    slide.last_ms = core.device.now_ms();
    slide.elapsed_ms = 0;
    fit_slide(core)
}

pub(crate) fn tick(core: &mut Core) -> Vec<Effect> {
    let now = core.device.now_ms();
    let Some(slide) = core.modes.slideshow.as_ref().filter(|slide| slide.playing) else { return Vec::new() };
    if now.saturating_sub(slide.last_ms) >= slide.interval_ms { return step(core, 1); }
    // Only a running timer redraws, so the countdown bar moves; closed or paused costs nothing.
    vec![Effect::View]
}

pub(crate) fn key(core: &mut Core, chord: &Chord, editing: bool) -> Option<Vec<Effect>> {
    if core.modes.slideshow.is_some() {
        if crate::keys::matches_action(Action::Slideshow, chord, core.platform, core.settings.shortcuts()) {
            return Some(run(core, Action::Slideshow));
        }
        return Some(match chord.key.as_str() {
            "escape" => run(core, Action::Slideshow),
            " " | "space" if core.modes.slideshow.as_ref().is_some_and(|s| s.timer_on()) => toggle_timer(core),
            "arrowright" | "right" | " " | "space" | "pagedown" | "arrowdown" => step(core, 1),
            "arrowleft" | "left" | "pageup" | "arrowup" | "backspace" => step(core, -1),
            "p" if !chord.cmd && !chord.ctrl && !chord.alt && !chord.shift => run(core, Action::SlideshowPlay),
            "+" | "=" | "-" | "_" if !chord.cmd && !chord.ctrl && !chord.alt => {
                pause_on_manual_nav(core);
                let [vx, vy, vw, vh] = core.viewport;
                let factor = if matches!(chord.key.as_str(), "-" | "_") { 1. / crate::camera::ZOOM_STEP } else { crate::camera::ZOOM_STEP };
                core.camera = core.camera.zoom_at([vx + vw / 2., vy + vh / 2.], core.camera.zoom * factor);
                vec![Effect::View]
            }
            "home" | "end" => {
                let last = core.modes.slideshow.as_ref().expect("active slideshow").ids.len().saturating_sub(1);
                jump_to(core, if chord.key == "home" { 0 } else { last })
            }
            _ => Vec::new(),
        });
    }
    if editing { return None; }
    if core.modes.overlay {
        if chord.ctrl && chord.alt && !chord.cmd && !chord.shift && chord.key == "o" {
            core.modes.transparent_to_mouse = false;
            return Some(configure_overlay(core, core.modes.opacity, !core.modes.click_through));
        }
        if !chord.cmd && !chord.ctrl && !chord.alt && chord.key == "tab" {
            return Some(Vec::new());
        }
    } else if core.modes.transparent_to_mouse
        && chord.ctrl
        && chord.alt
        && !chord.cmd
        && !chord.shift
        && chord.key == "o"
    {
        core.modes.transparent_to_mouse = false;
        return Some(vec![window(core), Effect::View]);
    }
    if chord.key == "escape" {
        core.close_properties_if_unselected();
        if core.modes.overlay { return Some(run(core, Action::OverlayMode)); }
        if core.crop_mode {
            core.crop_mode = false;
            return Some(vec![Effect::View]);
        }
        if core.popover.is_some() || core.dialog.is_some() { return Some(core.run_action(Action::ClosePopover)); }
        if core.modes.focus { return Some(run(core, Action::FocusMode)); }
        if core.modes.transparent_to_mouse {
            core.modes.transparent_to_mouse = false;
            return Some(vec![window(core), Effect::View]);
        }
    }
    None
}

/// Snap previewed nodes to the grid. `rewrap` is true when a single-item resize re-wraps a note
/// or text at the same font size; a Shift-scaled text or group resize scales its type instead.
pub(crate) fn snap_nodes(core: &Core, nodes: &mut [Node], resizing: bool, rewrap: bool) {
    if !setting(core, "snap") { return; }
    let size = match core.settings.get("gridSize") { Some(Value::Int(n)) => *n as f64, _ => 24. };
    for node in nodes {
        node.x = (node.x / size).round() * size;
        node.y = (node.y / size).round() * size;
        if resizing {
            node.width = ((node.width / size).round() * size).max(size);
            node.height = ((node.height / size).round() * size).max(size);
            // A note or text is measured again after the snap, so what it is measured from follows
            // the snapped size, or the measured box would undo the snap while x and y stay snapped:
            // a rewrap drag moves its wrap box (keeping the two-glyph minimum), while a Shift or
            // group drag scales its type (the wrap box keeps its lines).
            if matches!(node.kind, Kind::Text | Kind::Note)
                && let Some([bw, bh]) = node.text_box
            {
                let scale = if node.text_scale > 0. { node.text_scale } else { 1. };
                if rewrap {
                    let min = crate::resize::min_text_width(node);
                    let min_world = min * scale;
                    let bw = if bw > 0. {
                        if node.width < min_world {
                            node.width = (min_world / size).ceil() * size;
                        }
                        (node.width / scale).max(min)
                    } else {
                        bw
                    };
                    let bh = if bh > 0. { node.height / scale } else { 0. };
                    node.text_box = Some([bw, bh]);
                } else if bw > 0. {
                    node.text_scale = node.width / bw;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gesture::{Button, Pointer, Wheel};
    use crate::{Store, doc::Board, keys, tool::Tool, ui};
    use std::cell::Cell;
    use std::rc::Rc;

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    #[derive(Clone, Default)]
    struct MemStore(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);
    impl Store for MemStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.lock().unwrap().get(name).cloned() }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(name.into(), bytes.to_vec());
            Ok(())
        }
    }

    fn node(id: &str, x: f64, y: f64) -> Node {
        let mut node = crate::tool::place(Tool::Rectangle, [x, y], 1., 0).unwrap();
        node.id = id.into();
        node.x = x;
        node.y = y;
        node.width = 100.;
        node.height = 100.;
        node
    }

    fn core(items: Vec<Node>) -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", items, 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        core
    }

    fn pointer(at: [f64; 2], button: Button) -> Pointer {
        Pointer { at, button, shift: false, alt: false, cmd: false, ctrl: false, clicks: 1, space: false, held: None, pressure: None }
    }

    fn key(core: &mut Core, key: &str) -> Vec<Effect> {
        let state = core.ui_state(false, false);
        core.dispatch(Event::Key(keys::parse(key).unwrap()), &state)
    }

    #[test]
    fn focus_mode_hides_chrome_and_esc_exits() {
        let mut core = core(vec![node("a", 0., 0.)]);
        core.selection = vec!["a".into()];
        key(&mut core, "tab");
        for panel in [ui::Panel::TopBar, ui::Panel::Dock, ui::Panel::Pages, ui::Panel::Camera,
            ui::Panel::Selection, ui::Panel::MainMenu, ui::Panel::ContextMenu, ui::Panel::Toasts] {
            assert!(core.panel(panel).is_none());
        }
        let hint = core.panel(crate::ui::Panel::Overlay).unwrap();
        assert!(hint.find("focus:exit").is_some());
        core.popover = Some("menu:view".into());
        key(&mut core, "escape");
        assert!(core.modes.focus);
        assert!(core.popover.is_none());
        key(&mut core, "escape");
        assert!(!core.modes.focus);
        assert_eq!(core.selection, ["a"]);
        assert!(core.panel(ui::Panel::TopBar).is_some());
        key(&mut core, "tab");
        key(&mut core, "tab");
        assert!(!core.modes.focus);
    }

    #[test]
    fn lock_camera_blocks_pan_zoom() {
        let mut core = core(vec![node("a", 0., 0.)]);
        let state = core.ui_state(false, false);
        core.dispatch(Event::PointerDown(pointer([10., 10.], Button::Middle)), &state);
        core.dispatch(Event::Set("canvasLocked".into(), Value::Bool(true)), &state);
        let camera = core.camera;
        core.dispatch(Event::PointerMove(pointer([90., 90.], Button::Middle)), &state);
        for ctrl in [false, true] {
            core.dispatch(Event::Wheel(Wheel {
                at: [40., 40.], dx: 2., dy: 80., ctrl, shift: false, alt: false, lines: false, precise: false,
            }), &state);
        }
        core.dispatch(Event::PointerUp(pointer([90., 90.], Button::Middle)), &state);
        core.dispatch(Event::PointerDown(pointer([10., 10.], Button::Middle)), &state);
        core.dispatch(Event::PointerMove(pointer([90., 90.], Button::Middle)), &state);
        core.dispatch(Event::Run(Action::ZoomIn), &state);
        core.dispatch(Event::Run(Action::FitAll), &state);
        assert_eq!(core.camera, camera);
        core.dispatch(Event::Set("canvasLocked".into(), Value::Bool(false)), &state);
        core.dispatch(Event::Run(Action::ZoomIn), &state);
        assert_ne!(core.camera, camera);
    }

    #[test]
    fn snap_to_grid_moves() {
        let mut core = core(vec![node("a", 3., 5.)]);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Set("snap".into(), Value::Bool(true)), &state);
        core.dispatch(Event::Set("gridSize".into(), Value::Int(20)), &state);
        core.dispatch(Event::PointerDown(pointer([45., 45.], Button::Left)), &state);
        core.dispatch(Event::PointerMove(pointer([62., 72.], Button::Left)), &state);
        let preview = core.board().unwrap().get("a").unwrap();
        assert_eq!((preview.x, preview.y), (20., 40.));
        core.dispatch(Event::PointerUp(pointer([62., 72.], Button::Left)), &state);
        let committed = core.board().unwrap().get("a").unwrap();
        assert_eq!((committed.x, committed.y), (20., 40.));
        assert!(core.board().unwrap().can_undo());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        let original = core.board().unwrap().get("a").unwrap();
        assert_eq!((original.x, original.y), (3., 5.));
    }

    struct Clock(Rc<Cell<u64>>);
    impl crate::Device for Clock {
        fn now_ms(&self) -> u64 { self.0.get() }
        fn node_id(&self) -> String { "test".into() }
        fn sign(&self, _: &[u8]) -> String { String::new() }
    }

    #[test]
    fn slideshow_order_and_wrap() {
        let mut a = node("a", 30., 10.);
        a.kind = Kind::Image;
        let mut b = node("b", 10., 10.);
        b.kind = Kind::Gif;
        let mut c = node("c", 0., 50.);
        c.kind = Kind::Image;
        let mut frame = node("frame", 0., 0.);
        frame.kind = Kind::Frame;
        let items = [&a, &b, &c, &frame];
        assert_eq!(slideshow_order(&items, &[]), (vec!["b".into(), "a".into(), "c".into()], 0));
        assert_eq!(slideshow_order(&items, &["a".into()]).1, 1);
        let selection = vec!["c".into(), "a".into()];
        assert_eq!(slideshow_order(&items, &selection), (selection, 0));
        let mut core = core(vec![a, b, c, frame]);
        let now = Rc::new(Cell::new(100));
        core.set_device(Box::new(Clock(now.clone())));
        key(&mut core, "alt+s");
        let first_camera = core.camera;
        key(&mut core, "arrowleft");
        assert_eq!(core.modes.slideshow.as_ref().unwrap().index, 2);
        assert_ne!(core.camera, first_camera);
        key(&mut core, "arrowright");
        assert_eq!(core.modes.slideshow.as_ref().unwrap().index, 0);
        configure_slideshow(&mut core, true, 1000);
        now.set(1100);
        tick(&mut core);
        assert_eq!(core.modes.slideshow.as_ref().unwrap().index, 1);
        assert!(core.panel(crate::ui::Panel::Slideshow).unwrap().find("slideshow:counter").is_some());
        key(&mut core, "escape");
        assert!(core.modes.slideshow.is_none());
        assert_eq!(core.selection, ["a"]);
    }

    #[test]
    fn overlay_emits_window_effect() {
        let mut core = core(vec![node("a", 0., 0.)]);
        core.selection = vec!["a".into()];
        let expected = Effect::Window {
            level: WindowLevel::Top, transparent: true, click_through: false, opacity: 1.,
        };
        assert!(key(&mut core, "mod+y").contains(&expected));
        assert!(core.selection.is_empty());
        assert!(!core.modes.shows(core.board().unwrap().get("a").unwrap()));
        assert!(core.panel(crate::ui::Panel::Overlay).unwrap().find("overlay:fit").is_some());
        assert!(configure_overlay(&mut core, 0.6, true).contains(&Effect::Window {
            level: WindowLevel::Top, transparent: true, click_through: true, opacity: 0.6,
        }));
        assert!(configure_overlay(&mut core, f64::NAN, false).is_empty());
        assert!(key(&mut core, "escape").contains(&Effect::Window {
            level: WindowLevel::Normal, transparent: false, click_through: false, opacity: 1.,
        }));
        run(&mut core, Action::AlwaysOnTop);
        key(&mut core, "mod+y");
        assert!(key(&mut core, "escape").contains(&Effect::Window {
            level: WindowLevel::Top, transparent: false, click_through: false, opacity: 1.,
        }));
    }

    #[test]
    fn global_shortcut_runs_action_without_focus() {
        let mut c = core(vec![node("a", 0., 0.)]);
        let fx = c.dispatch(Event::GlobalShortcut(Action::AlwaysOnTop), &Default::default());
        assert_eq!(c.modes.level, WindowLevel::Top);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Top, transparent: false, click_through: false, opacity: 1.,
        }));
    }

    #[test]
    fn window_level_toggling_and_app_windows() {
        let mut c = core(vec![node("a", 0., 0.)]);
        assert_eq!(c.modes.level, WindowLevel::Normal);

        // Top <-> Normal.
        let fx = run(&mut c, Action::AlwaysOnTop);
        assert_eq!(c.modes.level, WindowLevel::Top);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Top, transparent: false, click_through: false, opacity: 1.,
        }));
        let fx = run(&mut c, Action::AlwaysOnTop);
        assert_eq!(c.modes.level, WindowLevel::Normal);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal, transparent: false, click_through: false, opacity: 1.,
        }));

        // Bottom <-> Normal, and mutually exclusive with Top.
        let fx = run(&mut c, Action::AlwaysOnBottom);
        assert_eq!(c.modes.level, WindowLevel::Bottom);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Bottom, transparent: false, click_through: false, opacity: 1.,
        }));
        let fx = run(&mut c, Action::AlwaysOnTop);
        assert_eq!(c.modes.level, WindowLevel::Top);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Top, transparent: false, click_through: false, opacity: 1.,
        }));
        let fx = run(&mut c, Action::AlwaysOnBottom);
        assert_eq!(c.modes.level, WindowLevel::Bottom);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Bottom, transparent: false, click_through: false, opacity: 1.,
        }));
        let fx = run(&mut c, Action::AlwaysOnBottom);
        assert_eq!(c.modes.level, WindowLevel::Normal);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal, transparent: false, click_through: false, opacity: 1.,
        }));

        // AlwaysOnTopOf requests app windows when inactive, and toggles back to Normal when AboveApp.
        assert_eq!(run(&mut c, Action::AlwaysOnTopOf), vec![Effect::ListAppWindows]);
        let state = c.ui_state(false, false);
        let fx = c.dispatch(Event::AppWindows(Vec::new()), &state);
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))));
        assert_ne!(c.dialog, Some(ui::Panel::Palette));

        let fx = c.dispatch(
            Event::AppWindows(vec![AppWindow { id: 42, label: "Blender".into() }]),
            &state,
        );
        assert_eq!(c.dialog, Some(ui::Panel::Palette));
        assert!(fx.contains(&Effect::FocusUi(Some("palette:query".into()))));
        assert_eq!(
            c.palette.mode,
            crate::panels::palette::Mode::AppWindows(vec![AppWindow { id: 42, label: "Blender".into() }])
        );

        let fx = set_level(&mut c, WindowLevel::AboveApp(42));
        assert_eq!(c.modes.level, WindowLevel::AboveApp(42));
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::AboveApp(42), transparent: false, click_through: false, opacity: 1.,
        }));
        let fx = run(&mut c, Action::AlwaysOnTopOf);
        assert_eq!(c.modes.level, WindowLevel::Normal);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal, transparent: false, click_through: false, opacity: 1.,
        }));
    }

    #[test]
    fn overlay_pin_persistence_camera_lock_and_tab() {
        let store = MemStore::default();
        let mut c = Core::new(Box::new(store.clone()), 1);
        let mut img = node("img", 0., 0.);
        img.kind = Kind::Image;
        c.dispatch(Event::Open(Board::from_items("Board", vec![img], 1).unwrap()), &Default::default());
        c.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        key(&mut c, "mod+y");

        // Tab in overlay must not toggle hidden focus state.
        key(&mut c, "tab");
        assert!(!c.modes.focus);

        // Pin toggles overlay_on_top and persists.
        let state = c.ui_state(false, false);
        let fx = c.dispatch(Event::Ui(ui::Panel::Overlay, "overlay:top".into(), ui::Value::Click), &state);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal, transparent: true, click_through: false, opacity: 1.,
        }));

        // Opacity and click-through update window flags and persist across restart.
        let fx = c.dispatch(Event::Ui(ui::Panel::Overlay, "overlay:opacity".into(), ui::Value::Number(0.55)), &state);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal, transparent: true, click_through: false, opacity: 0.55,
        }));
        let fx = c.dispatch(Event::Ui(ui::Panel::Overlay, "overlay:click-through".into(), ui::Value::Click), &state);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal, transparent: true, click_through: true, opacity: 0.55,
        }));
        assert!(c.panel(ui::Panel::Overlay).unwrap().find("overlay:ct-key").is_some());

        // Reloading from the same store restores persisted overlay state.
        let reloaded = Core::new(Box::new(store), 1);
        assert!(!reloaded.modes.overlay_on_top);
        assert!(reloaded.modes.click_through);
        assert!((reloaded.modes.opacity - 0.55).abs() < 1e-6);

        // Global hotkey chord Ctrl+Alt+O turns click-through off.
        let fx = key(&mut c, "ctrl+alt+o");
        assert!(!c.modes.click_through);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal, transparent: true, click_through: false, opacity: 0.55,
        }));

        // Overlay fit respects camera lock.
        c.dispatch(Event::Set("canvasLocked".into(), Value::Bool(true)), &state);
        let cam = c.camera;
        let fx = c.dispatch(Event::Ui(ui::Panel::Overlay, "overlay:fit".into(), ui::Value::Click), &state);
        assert_eq!(c.camera, cam);
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))));
    }

    #[test]
    fn slideshow_dots_autoplay_empty_notice_and_alt_s() {
        // Board with no images/GIFs gives a notice instead of doing nothing silently.
        let mut empty_slides = core(vec![node("rect", 0., 0.)]);
        let fx = key(&mut empty_slides, "alt+s");
        assert!(empty_slides.modes.slideshow.is_none());
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))));

        // Clickable dots, UI autoplay toggle, interval cycle, and Option+S exit.
        let mut a = node("a", 0., 0.);
        a.kind = Kind::Image;
        let mut b = node("b", 200., 0.);
        b.kind = Kind::Gif;
        let mut c = core(vec![a, b]);
        key(&mut c, "alt+s");
        assert_eq!(c.modes.slideshow.as_ref().unwrap().index, 0);

        let state = c.ui_state(false, false);
        c.dispatch(Event::Ui(ui::Panel::Slideshow, "slideshow:dot:1".into(), ui::Value::Click), &state);
        assert_eq!(c.modes.slideshow.as_ref().unwrap().index, 1);

        assert!(c.panel(ui::Panel::Slideshow).unwrap().find("slideshow:play").is_some());
        c.dispatch(Event::Ui(ui::Panel::Slideshow, "slideshow:play".into(), ui::Value::Click), &state);
        assert!(c.modes.slideshow.as_ref().unwrap().playing);
        assert!(c.panel(ui::Panel::Slideshow).unwrap().find("slideshow:interval-cycle").is_some());
        c.dispatch(Event::Ui(ui::Panel::Slideshow, "slideshow:interval-cycle".into(), ui::Value::Click), &state);
        assert_eq!(c.modes.slideshow.as_ref().unwrap().interval_ms, 60_000);

        key(&mut c, "alt+s");
        assert!(c.modes.slideshow.is_none());
    }

    fn images(n: usize) -> Core {
        let items = (0..n).map(|i| { let mut x = node(&format!("n{i}"), i as f64 * 100., 0.); x.kind = Kind::Image; x }).collect();
        core(items)
    }
    fn set(c: &mut Core, key: &str, value: Value) {
        let state = c.ui_state(false, false);
        c.dispatch(Event::Set(key.into(), value), &state);
    }

    #[test]
    fn random_order_never_repeats_immediately() {
        let mut c = images(4);
        set(&mut c, "slideshowOrder", Value::Text("random".into()));
        key(&mut c, "alt+s");
        assert!(c.modes.slideshow.as_ref().unwrap().random);
        let mut at = shown(&c);
        for _ in 0..60 { step(&mut c, 1); assert_ne!(shown(&c), at); at = shown(&c); }
        let (now, next) = (shown(&c), { step(&mut c, 1); shown(&c) });
        step(&mut c, -1);
        assert_eq!(shown(&c), now, "going back replays history");
        assert_ne!(now, next);
    }

    #[test]
    fn slideshow_expands_selected_group_and_shuffle_order_setting() {
        let mut c = images(4);
        for id in ["n1", "n2"] {
            let mut item = c.board.as_ref().unwrap().get(id).unwrap().clone();
            item.parent_id = Some("n0".into());
            c.commit_board(ref_editor::Command::Put { items: vec![item] });
        }
        set(&mut c, "slideshowOrder", Value::Text("shuffle".into()));
        c.selection = vec!["n0".into()];
        key(&mut c, "alt+s");
        let slide = c.modes.slideshow.as_ref().unwrap();
        assert_eq!(slide.ids, ["n0", "n1", "n2"], "the parent image and its children");
        assert!(slide.shuffle && !slide.random);
    }

    #[test]
    fn wheel_pauses_slideshow_and_order_and_fade_buttons_cycle() {
        let mut c = images(4);
        key(&mut c, "alt+s");
        configure_slideshow(&mut c, true, 30_000);
        let st = c.ui_state(false, false);
        let zoom = c.camera.zoom;
        let wheel = Wheel { at: [400., 300.], dx: 0., dy: -100., ctrl: false, shift: false, alt: false, lines: false, precise: false };
        c.dispatch(Event::Wheel(wheel), &st);
        assert!(c.modes.slideshow.as_ref().unwrap().paused, "wheel pauses timed playback");
        assert!(c.camera.zoom != zoom);
        // Order: ordered -> shuffle -> random -> ordered; the shuffle button stays selected for random.
        for (order, shuffle, random) in [("shuffle", true, false), ("random", false, true), ("ordered", false, false)] {
            crate::panels::slideshow::handle(&mut c, "slideshow:order", crate::ui::Value::Click);
            let slide = c.modes.slideshow.as_ref().unwrap();
            assert_eq!((slide.shuffle, slide.random), (shuffle, random), "{order}");
            let tree = crate::panels::slideshow::build(&c).unwrap();
            let crate::ui::Widget::IconButton { selected, .. } = tree.find("slideshow:shuffle").unwrap().widget else { panic!() };
            assert_eq!(selected, shuffle || random);
        }
        crate::panels::slideshow::handle(&mut c, "slideshow:fade", crate::ui::Value::Click);
        assert_eq!(slideshow_fade_mode(&c), "all");
    }

    #[test]
    fn manual_zoom_pauses_playback_and_fade_mode_reads_setting() {
        let mut c = images(3);
        key(&mut c, "alt+s");
        configure_slideshow(&mut c, true, 30_000);
        let zoom = c.camera.zoom;
        key(&mut c, "+");
        assert!(c.modes.slideshow.as_ref().unwrap().paused && !c.modes.slideshow.as_ref().unwrap().playing);
        assert!(c.camera.zoom > zoom);
        assert_eq!(slideshow_fade_mode(&c), "controls");
        set(&mut c, "slideshowFadeMode", Value::Text("all".into()));
        assert_eq!(slideshow_fade_mode(&c), "all");
    }

    #[test]
    fn set_grid_none_still_snaps_and_resize_scales_scene() {
        let mut c = core(vec![node("a", 13., 29.)]);
        let state = c.ui_state(false, false);
        c.dispatch(Event::Run(Action::SetGrid(crate::action::GridMode::None)), &state);
        assert_eq!(c.settings.get("grid"), Some(&Value::Text("none".into())));
        set(&mut c, "snap", Value::Bool(true));
        let mut nodes = vec![node("a", 13., 29.)];
        snap_nodes(&c, &mut nodes, false, false);
        assert_eq!((nodes[0].x, nodes[0].y), (24., 24.), "snap ignores grid=none");
        // scaleSceneOnResize: half the width halves the zoom, centre stays put.
        let old = c.viewport;
        let centre = c.camera.to_world([old[0] + old[2] / 2., old[1] + old[3] / 2.]);
        set(&mut c, "scaleSceneOnResize", Value::Bool(true));
        c.viewport = [0., 0., old[2] / 2., old[3]];
        let z = c.camera.zoom;
        assert!(!scale_scene_on_resize(&mut c, old).is_empty());
        assert!((c.camera.zoom - z / 2.).abs() < 1e-9);
        let after = c.camera.to_world([c.viewport[2] / 2., c.viewport[3] / 2.]);
        assert!((after[0] - centre[0]).abs() < 1e-6 && (after[1] - centre[1]).abs() < 1e-6);
    }

    fn shown(c: &Core) -> usize { c.modes.slideshow.as_ref().unwrap().index }

    #[test]
    fn shuffle_shows_every_image_once_per_round() {
        let mut c = images(7);
        key(&mut c, "alt+s");
        toggle_shuffle(&mut c);
        // Each round is the slide on screen plus six more; the next round starts from the last one shown.
        for _round in 0..4 {
            let mut seen = vec![shown(&c)];
            for _ in 0..6 { step(&mut c, 1); seen.push(shown(&c)); }
            let mut sorted = seen.clone();
            sorted.sort_unstable();
            sorted.dedup();
            assert_eq!(sorted.len(), 7, "round {seen:?} repeats before covering all");
        }
        // Going back replays the history instead of picking something new.
        let at = shown(&c);
        step(&mut c, 1);
        step(&mut c, -1);
        assert_eq!(shown(&c), at);
    }

    #[test]
    fn timer_pause_resume_advance_and_close() {
        let mut c = images(3);
        let now = Rc::new(Cell::new(1_000));
        c.set_device(Box::new(Clock(now.clone())));
        key(&mut c, "alt+s");
        // Timer off: Space steps, and ticks do nothing.
        key(&mut c, "space");
        assert_eq!(shown(&c), 1);
        now.set(500_000);
        assert!(tick(&mut c).is_empty());
        // Start 30 s, advance after the interval.
        configure_slideshow(&mut c, true, 30_000);
        now.set(500_000 + 29_000);
        assert!(!tick(&mut c).is_empty());
        assert_eq!(shown(&c), 1);
        now.set(500_000 + 30_000);
        tick(&mut c);
        assert_eq!(shown(&c), 2);
        // Space pauses (no redraws, no advance), arrows still step, Space resumes with the time left.
        now.set(530_000 + 10_000);
        key(&mut c, "space");
        assert!(c.modes.slideshow.as_ref().unwrap().paused);
        now.set(900_000);
        assert!(tick(&mut c).is_empty());
        assert_eq!(shown(&c), 2);
        key(&mut c, "arrowright");
        assert_eq!(shown(&c), 0);
        assert!(c.modes.slideshow.as_ref().unwrap().paused);
        key(&mut c, "space");
        let slide = c.modes.slideshow.as_ref().unwrap();
        assert!(slide.playing && !slide.paused);
        assert_eq!(slide.remaining(900_000), 1.);
        now.set(900_000 + 15_000);
        let slide = c.modes.slideshow.as_ref().unwrap();
        assert!((slide.remaining(915_000) - 0.5).abs() < 1e-9);
        // Countdown node is built while the timer is on.
        assert!(c.panel(ui::Panel::Slideshow).unwrap().find("slideshow:countdown").is_some());
        // Close: nothing left to tick.
        key(&mut c, "escape");
        assert!(c.modes.slideshow.is_none());
        now.set(9_000_000);
        assert!(tick(&mut c).is_empty());
    }

    #[test]
    fn timer_cycle_custom_and_remembered_choice() {
        let mut c = images(3);
        key(&mut c, "alt+s");
        let ms = |c: &Core| { let s = c.modes.slideshow.as_ref().unwrap(); (s.timer_on(), s.interval_ms) };
        for want in [30_000, 60_000, 120_000, 300_000, 45_000] {
            cycle_timer(&mut c);
            assert_eq!(ms(&c), (true, want));
        }
        assert!(c.panel(ui::Panel::Slideshow).unwrap().find("slideshow:custom").is_some());
        step_custom(&mut c, 1.);
        assert_eq!(ms(&c), (true, 60_000));
        step_custom(&mut c, -1.);
        step_custom(&mut c, -1.);
        assert_eq!(ms(&c), (true, 30_000));
        toggle_shuffle(&mut c);
        // Reopening applies the saved shuffle and (custom) timer without starting from defaults.
        key(&mut c, "alt+s");
        key(&mut c, "alt+s");
        let s = c.modes.slideshow.as_ref().unwrap();
        assert!(s.shuffle && s.playing && s.interval_ms == 30_000);
        cycle_timer(&mut c);
        cycle_timer(&mut c);
        cycle_timer(&mut c);
        cycle_timer(&mut c);
        cycle_timer(&mut c);
        assert_eq!(ms(&c), (false, 45_000));
        key(&mut c, "alt+s");
        key(&mut c, "alt+s");
        assert!(!c.modes.slideshow.as_ref().unwrap().timer_on());
    }

    #[test]
    fn custom_timer_of_30s_still_cycles_to_off() {
        let mut c = images(3);
        key(&mut c, "alt+s");
        let st = |c: &Core| { let s = c.modes.slideshow.as_ref().unwrap(); (s.timer_on(), s.interval_ms, s.custom) };
        for _ in 0..5 { cycle_timer(&mut c); }
        step_custom(&mut c, -1.);
        assert_eq!(st(&c), (true, 30_000, true));
        cycle_timer(&mut c);
        assert_eq!(st(&c).0, false, "custom → Off");
        for want in [30_000, 60_000, 120_000, 300_000] {
            cycle_timer(&mut c);
            assert_eq!(st(&c), (true, want, false));
        }
        cycle_timer(&mut c);
        assert_eq!(st(&c), (true, 30_000, true), "the custom slot keeps its 30 s and its stepper");
        cycle_timer(&mut c);
        assert_eq!(st(&c).0, false);
    }

    #[test]
    fn view_flip_and_filters_toggle_persist_and_keep_input_accurate() {
        use std::collections::BTreeMap;
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct MemStore(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);
        impl Store for MemStore {
            fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.lock().unwrap().get(name).cloned() }
            fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
                self.0.lock().unwrap().insert(name.into(), bytes.to_vec());
                Ok(())
            }
        }
        let store = MemStore::default();
        let mut c = Core::new(Box::new(store.clone()), 1);
        let item = node("a", 200., 100.);
        c.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        c.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        c.set_camera(Camera { x: 100., y: 50., zoom: 1.5, flip_x: false });

        // Shortcut Alt+H toggles flip view horizontally without mutating board data or undo stack.
        assert!(!c.view_flipped());
        assert!(c.panel(ui::Panel::Camera).unwrap().find("camera:flipped").is_none());
        key(&mut c, "alt+h");
        assert!(c.view_flipped());
        assert!(c.camera.flip_x);
        assert!(!c.board().unwrap().can_undo());
        assert!(c.panel(ui::Panel::Camera).unwrap().find("camera:flipped").is_some());

        // Clicking the mirrored screen center of item "a" hits item "a".
        let center_screen = c.camera.to_screen([250., 150.]);
        let state = c.ui_state(false, false);
        c.dispatch(Event::PointerDown(pointer(center_screen, Button::Left)), &state);
        assert_eq!(c.selection, ["a"]);

        // Dragging +60px to the right on screen moves item "a" +60px to the right visually on screen!
        let before_screen = c.camera.to_screen([200., 100.]);
        let dragged = [center_screen[0] + 60., center_screen[1] + 30.];
        c.dispatch(Event::PointerMove(pointer(dragged, Button::Left)), &state);
        c.dispatch(Event::PointerUp(pointer(dragged, Button::Left)), &state);
        let moved = c.board().unwrap().get("a").unwrap();
        let after_screen = c.camera.to_screen([moved.x, moved.y]);
        assert!((after_screen[0] - (before_screen[0] + 60.)).abs() < 1e-6);
        assert!((after_screen[1] - (before_screen[1] + 30.)).abs() < 1e-6);

        // View filter menu & shader state: Grayscale syncs with canvasGray; Contrast & LineArt keep sliders open.
        c.dispatch(Event::Run(Action::CanvasGrayscale), &state);
        assert_eq!(c.view_filter(), ViewFilter::Grayscale);
        assert_eq!(c.settings().get("canvasGray"), Some(&Value::Bool(true)));
        assert_eq!(c.view_check().filter.shader_mode(), 1);

        c.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:top:view".into(), ui::Value::Click), &state);
        c.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:sub:view:filter".into(), ui::Value::Click), &state);
        c.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:filter:contrast".into(), ui::Value::Click), &state);
        assert_eq!(c.view_filter(), ViewFilter::Contrast);
        assert_eq!(c.settings().get("canvasGray"), Some(&Value::Bool(false)));
        assert_eq!(c.popover.as_deref(), Some("menu:view:filter"));
        let menu = c.panel(ui::Panel::MainMenu).unwrap();
        assert!(menu.find("menu:filter:contrast-slider").is_some());
        c.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:filter:contrast-slider".into(), ui::Value::Number(175.)), &state);
        assert_eq!(c.view_contrast(), 175);
        assert_eq!(c.view_check().shader_param(), 175);

        c.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:filter:line-art".into(), ui::Value::Click), &state);
        assert_eq!(c.view_filter(), ViewFilter::LineArt);
        assert_eq!(c.popover.as_deref(), Some("menu:view:filter"));
        c.dispatch(Event::Ui(ui::Panel::MainMenu, "menu:filter:line-art-slider".into(), ui::Value::Number(96.)), &state);
        assert_eq!(c.view_line_threshold(), 96);
        assert_eq!(c.view_check().shader_param(), 96);

        // RGB channels and persistence across reload.
        for (id, expected, mode) in [
            ("menu:filter:red", ViewFilter::Red, 4),
            ("menu:filter:green", ViewFilter::Green, 5),
            ("menu:filter:blue", ViewFilter::Blue, 6),
        ] {
            c.dispatch(Event::Ui(ui::Panel::MainMenu, id.into(), ui::Value::Click), &state);
            assert_eq!(c.view_filter(), expected);
            assert_eq!(c.view_check().filter.shader_mode(), mode);
        }

        let reloaded = Core::new(Box::new(store), 1);
        assert!(reloaded.view_flipped());
        assert!(reloaded.camera.flip_x);
        assert_eq!(reloaded.view_filter(), ViewFilter::Blue);
        assert_eq!(reloaded.view_contrast(), 175);
        assert_eq!(reloaded.view_line_threshold(), 96);
    }

    #[test]
    fn window_lock_and_transparent_to_mouse_transitions() {
        let mut c = core(vec![node("a", 0., 0.)]);
        assert!(!c.modes.window_locked);
        assert!(!c.modes.transparent_to_mouse);
        assert!(!c.modes.effective_click_through());

        // LockWindow toggles window_locked and asks the desktop shell to apply native lock.
        let state = c.ui_state(false, false);
        let fx = c.dispatch(Event::Run(Action::LockWindow), &state);
        assert!(c.modes.window_locked);
        assert!(fx.contains(&Effect::Perform(Action::LockWindow)));
        assert!(fx.contains(&Effect::View));
        let fx = c.dispatch(Event::Run(Action::LockWindow), &state);
        assert!(!c.modes.window_locked);
        assert!(fx.contains(&Effect::Perform(Action::LockWindow)));

        c.settings.set(SKIP_CLICK_THROUGH_CONFIRM, Value::Bool(true)).unwrap();
        // TransparentToMouse (mod+t) outside overlay toggles standalone click-through without
        // mutating overlay persistence or window transparency, keeping the window on top while on
        // and restoring the previous level when turned off.
        let fx = key(&mut c, "mod+t");
        assert!(c.modes.transparent_to_mouse);
        assert!(c.modes.effective_click_through());
        assert!(!c.modes.click_through);
        assert_eq!(c.modes.effective_level(), WindowLevel::Top);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Top,
            transparent: false,
            click_through: true,
            opacity: 1.,
        }));
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))));

        // Pressing Ctrl+Alt+O turns standalone click-through off and restores Normal level.
        let fx = key(&mut c, "ctrl+alt+o");
        assert!(!c.modes.transparent_to_mouse);
        assert!(!c.modes.effective_click_through());
        assert_eq!(c.modes.effective_level(), WindowLevel::Normal);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal,
            transparent: false,
            click_through: false,
            opacity: 1.,
        }));

        // Escape turns standalone click-through off when no higher-priority mode/popover is open.
        key(&mut c, "mod+t");
        assert!(c.modes.transparent_to_mouse);
        let fx = key(&mut c, "escape");
        assert!(!c.modes.transparent_to_mouse);
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal,
            transparent: false,
            click_through: false,
            opacity: 1.,
        }));

        // Always-on-top stays Top after turning click-through off; Always-on-bottom restores Bottom.
        set_level(&mut c, WindowLevel::Top);
        let fx = key(&mut c, "mod+t");
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Top,
            transparent: false,
            click_through: true,
            opacity: 1.,
        }));
        let fx = key(&mut c, "mod+t");
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Top,
            transparent: false,
            click_through: false,
            opacity: 1.,
        }));
        set_level(&mut c, WindowLevel::Bottom);
        let fx = key(&mut c, "mod+t");
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Top,
            transparent: false,
            click_through: true,
            opacity: 1.,
        }));
        let fx = key(&mut c, "mod+t");
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Bottom,
            transparent: false,
            click_through: false,
            opacity: 1.,
        }));
        set_level(&mut c, WindowLevel::Normal);

        // Inside overlay mode, TransparentToMouse toggles overlay click-through cleanly.
        key(&mut c, "mod+y");
        assert!(c.modes.overlay && !c.modes.click_through);
        let fx = key(&mut c, "mod+t");
        assert!(c.modes.click_through && !c.modes.transparent_to_mouse);
        assert!(c.modes.effective_click_through());
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Top,
            transparent: true,
            click_through: true,
            opacity: 1.,
        }));
        // Exiting overlay mode clears effective_click_through while remembering overlay preference.
        let fx = key(&mut c, "escape");
        assert!(!c.modes.overlay && !c.modes.effective_click_through());
        assert!(fx.contains(&Effect::Window {
            level: WindowLevel::Normal,
            transparent: false,
            click_through: false,
            opacity: 1.,
        }));

        // Window geometry actions emit Effect::Perform for the desktop shell.
        c.selection = vec!["a".into()];
        let state = c.ui_state(false, false);
        for action in [Action::Maximize, Action::Minimize, Action::ResizeToSelection, Action::NewWindow] {
            assert_eq!(c.dispatch(Event::Run(action), &state), vec![Effect::Perform(action)]);
        }
    }

    #[test]
    fn click_through_shortcut_waits_for_enter() {
        let mut c = core(vec![node("a", 0., 0.)]);
        let effects = key(&mut c, "mod+t");
        assert!(!effects.iter().any(|effect| matches!(effect, Effect::Window { .. })));
        assert_eq!(c.active_dialog(), Some(ui::Panel::Overlay));
        let dialog = c.panel(ui::Panel::Overlay).unwrap();
        assert!(matches!(dialog.widget, ui::Widget::Dialog { .. }));
        assert!(matches!(dialog.find(crate::panels::overlay::CONFIRM_SKIP).unwrap().widget, crate::ui::Widget::Toggle { value: false, .. }));
        let prev_platform = c.platform;
        for (platform, expected) in [
            (crate::Platform::Mac, format!("Press {} to turn this off.", crate::panels::overlay::CLICK_THROUGH_SHORTCUT)),
            (crate::Platform::Windows, "Press Ctrl+Alt+O to turn this off.".to_owned()),
        ] {
            c.platform = platform;
            let d = c.panel(ui::Panel::Overlay).unwrap();
            match &d.find("transparent-to-mouse:help").unwrap().widget {
                ui::Widget::Text { text, .. } => assert_eq!(text, &expected),
                other => panic!("expected Text widget, got {other:?}"),
            }
        }
        c.platform = prev_platform;
        key(&mut c, "mod+t");
        assert!(!c.modes.effective_click_through());

        let effects = key(&mut c, "enter");
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Window { click_through: true, .. })));
        assert!(c.modes.effective_click_through());
        assert_eq!(c.active_dialog(), None);
        assert!(!setting(&c, SKIP_CLICK_THROUGH_CONFIRM));
        key(&mut c, "mod+t");
        assert!(!c.modes.effective_click_through());
        assert_eq!(c.active_dialog(), None);
    }

    #[test]
    fn click_through_cancel_discards_the_checkbox() {
        use crate::panels::overlay::{CONFIRM_CANCEL, CONFIRM_SKIP};
        let mut c = core(vec![node("a", 0., 0.)]);
        let click = |id: &str| Event::Ui(ui::Panel::Overlay, id.into(), ui::Value::Click);
        let menu = || Event::Ui(ui::Panel::MainMenu, "menu:mode:transparent".into(), ui::Value::Click);
        let escape = || Event::Key(keys::parse("escape").unwrap());
        for event in [click(CONFIRM_CANCEL), click("transparent-to-mouse"), escape()] {
            c.dispatch(menu(), &c.ui_state(false, false));
            let dialog = c.panel(ui::Panel::Overlay).unwrap();
            assert!(matches!(dialog.find(CONFIRM_SKIP).unwrap().widget, crate::ui::Widget::Toggle { value: false, .. }));
            c.dispatch(click(CONFIRM_SKIP), &c.ui_state(false, false));
            let effects = c.dispatch(event, &c.ui_state(false, false));
            assert!(!effects.iter().any(|effect| matches!(effect, Effect::Window { .. })));
            assert!(!c.modes.effective_click_through());
            assert_eq!(c.active_dialog(), None);
            assert!(!setting(&c, SKIP_CLICK_THROUGH_CONFIRM));
        }
    }

    #[test]
    fn click_through_ok_saves_skip_for_other_tabs_and_restarts() {
        use crate::panels::overlay::{CONFIRM_OK, CONFIRM_SKIP};
        let store = MemStore::default();
        let mut c = core(vec![node("a", 0., 0.)]);
        let mut other_tab = core(vec![node("b", 0., 0.)]);
        c.store = Box::new(store.clone());
        other_tab.store = Box::new(store.clone());
        key(&mut c, "mod+t");
        for id in [CONFIRM_SKIP, CONFIRM_OK] {
            c.dispatch(Event::Ui(ui::Panel::Overlay, id.into(), ui::Value::Click), &c.ui_state(false, false));
        }
        assert!(c.modes.effective_click_through());
        configure_overlay(&mut other_tab, 0.8, false);
        assert!(setting(&Core::new(Box::new(store), 1), SKIP_CLICK_THROUGH_CONFIRM));

        key(&mut other_tab, "mod+t");
        assert_eq!(other_tab.active_dialog(), None);
        assert!(other_tab.modes.effective_click_through());
    }

    #[test]
    fn click_through_always_has_a_way_out() {
        let mut c = core(vec![node("a", 0., 0.)]);
        c.settings.set(SKIP_CLICK_THROUGH_CONFIRM, Value::Bool(true)).unwrap();
        // Overlay mode drops a leftover standalone click-through (its pill hides in overlay).
        key(&mut c, "mod+t");
        assert!(c.modes.transparent_to_mouse);
        key(&mut c, "mod+y");
        assert!(c.modes.overlay && !c.modes.transparent_to_mouse && !c.modes.effective_click_through());
        key(&mut c, "mod+y");

        // The exit event is idempotent: pill + activation + hotkey in one turn stay off.
        key(&mut c, "mod+t");
        let state = c.ui_state(false, false);
        let off = || Event::Ui(crate::ui::Panel::Overlay, CLICK_THROUGH_OFF.into(), crate::ui::Value::Click);
        let fx = c.dispatch(off(), &state);
        assert!(!c.modes.effective_click_through());
        assert!(fx.iter().any(|e| matches!(e, Effect::Window { click_through: false, .. })), "{fx:?}");
        assert!(c.dispatch(off(), &state).is_empty());
        assert!(!c.modes.transparent_to_mouse);

        // It also ends overlay click-through without leaving overlay mode.
        key(&mut c, "mod+y");
        key(&mut c, "mod+t");
        assert!(c.modes.overlay && c.modes.click_through);
        c.dispatch(off(), &state);
        assert!(c.modes.overlay && !c.modes.click_through);
        key(&mut c, "mod+y");

        // Home/Library has no board shell (so no pill): Transparent to mouse does nothing there.
        c.board = None;
        assert!(key(&mut c, "mod+t").is_empty());
        assert!(!c.modes.transparent_to_mouse);
    }

    #[test]
    fn locked_window_ignores_maximize_and_resize_to_selection() {
        let mut c = core(vec![node("a", 0., 0.)]);
        c.selection = vec!["a".into()];
        let state = c.ui_state(false, false);
        c.dispatch(Event::Run(Action::LockWindow), &state);
        for action in [Action::Maximize, Action::ResizeToSelection] {
            assert!(c.dispatch(Event::Run(action), &state).is_empty(), "{action:?}");
        }
        // Minimize and New window never change this window's geometry.
        for action in [Action::Minimize, Action::NewWindow] {
            assert_eq!(c.dispatch(Event::Run(action), &state), vec![Effect::Perform(action)]);
        }
    }

    #[test]
    fn empty_canvas_excludes_items_and_selection_handles() {
        let mut c = core(vec![node("a", 0., 0.)]);
        let at = |c: &Core, world: [f64; 2]| c.shown_camera().to_screen(world);
        assert!(!c.empty_canvas_at(at(&c, [50., 50.])), "item body");
        assert!(c.empty_canvas_at(at(&c, [400., 400.])), "empty canvas");
        c.selection = vec!["a".into()];
        // The bottom-right resize handle sits on the corner, partly outside the item.
        let corner = at(&c, [100., 100.]);
        assert!(!c.empty_canvas_at([corner[0] + 3., corner[1] + 3.]), "resize handle");
    }

    #[test]
    fn slide_stage_is_the_whole_window_only_under_canvas_first() {
        let slide_centre = |canvas_first: bool| {
            let mut image = node("a", 0., 0.);
            image.kind = ref_editor::Kind::Image;
            let mut core = core(vec![image]);
            if canvas_first {
                core.set_capabilities(crate::Capabilities::all().with_canvas_first());
            }
            run(&mut core, Action::Slideshow);
            let c = core.camera.to_screen([50., 50.]);
            (c[0].round(), c[1].round())
        };
        assert_eq!(slide_centre(true), (720., 450.), "desktop: centred in the full 1440x900 window");
        assert_ne!(slide_centre(false), (720., 450.), "web keeps the inset stage");
    }

    #[test]
    fn ui_pin_setting_defaults_shown_persists_and_drives_visibility_rules() {
        use std::collections::BTreeMap;
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct MemStore(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);
        impl Store for MemStore {
            fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.lock().unwrap().get(name).cloned() }
            fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
                self.0.lock().unwrap().insert(name.into(), bytes.to_vec());
                Ok(())
            }
        }
        let store = MemStore::default();
        let core = Core::new(Box::new(store.clone()), 1);
        assert!(core.chrome_pinned(), "first run defaults to pinned");
        assert_eq!(core.settings().get("uiPinned"), Some(&Value::Bool(true)));

        // Existing users with old `pinToolbars: false` and no `uiPinned` also start pinned.
        store.write("settings.json", br#"{"pinToolbars":false}"#).unwrap();
        let mut existing = Core::new(Box::new(store.clone()), 1);
        assert!(existing.chrome_pinned(), "existing users without uiPinned default to pinned");
        assert_eq!(existing.settings().get("uiPinned"), Some(&Value::Bool(true)));

        // Unpin via action, verify persistence across reload, and compact phones stay pinned.
        let state = existing.ui_state(false, false);
        existing.dispatch(crate::Event::Run(Action::PinToolbars), &state);
        assert!(!existing.chrome_pinned());
        assert_eq!(existing.settings().get("uiPinned"), Some(&Value::Bool(false)));

        let mut reloaded = Core::new(Box::new(store), 1);
        assert!(!reloaded.chrome_pinned());
        reloaded.set_compact_layout(true);
        assert!(reloaded.chrome_pinned(), "phone layout stays pinned");
        reloaded.set_compact_layout(false);
        reloaded.set_hover_capable(false);
        assert!(reloaded.chrome_pinned(), "hoverless touch layout stays pinned");
        // Hoverless or compact layouts refuse to unpin `"uiPinned"`.
        let st = reloaded.ui_state(false, false);
        reloaded.dispatch(crate::Event::Run(Action::PinToolbars), &st);
        assert!(reloaded.chrome_pinned());
        assert_eq!(reloaded.settings().get("uiPinned"), Some(&Value::Bool(false)));

        // Visibility rules: pinned keeps title bar and edge bars/panels shown; unpinned auto-hides even under Always.
        let base_tb = TitleBarInputs { hides_chrome: false, canvas_first: true, pinned: false, edge_hovered: false, cursor_active: false, held: false };
        assert_eq!(TitleBarVisibility::default(), TitleBarVisibility::Hover);
        assert!(titlebar_shown(TitleBarVisibility::Always, TitleBarInputs { pinned: true, ..base_tb }));
        assert!(!titlebar_shown(TitleBarVisibility::Always, base_tb));
        assert!(titlebar_shown(TitleBarVisibility::Always, TitleBarInputs { edge_hovered: true, ..base_tb }));
        assert!(titlebar_shown(TitleBarVisibility::Hover, TitleBarInputs { pinned: true, ..base_tb }));
        assert!(!titlebar_shown(TitleBarVisibility::Hover, base_tb));
        assert!(titlebar_shown(TitleBarVisibility::Hover, TitleBarInputs { edge_hovered: true, ..base_tb }));
        assert!(titlebar_shown(TitleBarVisibility::CursorMove, TitleBarInputs { pinned: true, ..base_tb }));
        assert!(!titlebar_shown(TitleBarVisibility::Never, TitleBarInputs { pinned: true, ..base_tb }));
        assert!(!titlebar_shown(TitleBarVisibility::Hover, TitleBarInputs { hides_chrome: true, pinned: true, ..base_tb }));

        let unpinned_edge = EdgeChrome { hides_chrome: false, canvas_first: true, pinned: false, edge: false };
        assert!(edge_chrome_shown(&EdgeChrome { pinned: true, ..unpinned_edge }, false));
        assert!(!edge_chrome_shown(&unpinned_edge, false));
        assert!(edge_chrome_shown(&EdgeChrome { edge: true, ..unpinned_edge }, false));
        assert!(edge_chrome_shown(&unpinned_edge, true));
        assert!(!edge_chrome_shown(&EdgeChrome { hides_chrome: true, pinned: true, edge: true, ..unpinned_edge }, true));
    }
}

// ---- v2 entry points (stubs from `v2-contracts`; docs/plans/2026-12-02-v2.md §2.1). The owning Wave 2/3 task fills them in. ----

/// One borderless per-image overlay window (`#101`): the item and its screen rect in logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayItemWindow {
    /// Item id on the board.
    pub id: String,
    /// `[x, y, width, height]` on screen, logical pixels.
    pub rect: [f64; 4],
    /// Content hash of the item's media blob.
    pub asset: Option<String>,
}

/// `Event::GlobalShortcut`: a system-wide hotkey fired while MiRef may be in the background (`v2-platform-input-hid`).
/// It runs the action like a local `Event::Run`, so the window-level effects apply without MiRef being active.
pub fn on_global_shortcut(core: &mut Core, action: Action, state: &crate::action::State) -> Vec<Effect> {
    if crate::action::enabled_for(action, state, core.caps) {
        core.run_action(action)
    } else {
        Vec::new()
    }
}
