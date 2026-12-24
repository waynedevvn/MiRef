//! Design tokens ported from `docs/design/final/tokens.css` (Direction C: "Studio").
//!
//! Colours are `0xRRGGBBAA` (`u32`), sizes and radii are `f32` pixels, and shadows are [`Shadow`]
//! descriptors. Every `:root` CSS variable in `tokens.css` has a matching named constant here.

use crate::action::ThemePreset;
use crate::settings::{self, Value};
use crate::{Core, Effect};

/// One CSS box-shadow layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    /// Whether this is an `inset` shadow.
    pub inset: bool,
    /// Horizontal offset in pixels.
    pub x: f32,
    /// Vertical offset in pixels.
    pub y: f32,
    /// Blur radius in pixels.
    pub blur: f32,
    /// Spread radius in pixels.
    pub spread: f32,
    /// Colour as `0xRRGGBBAA`.
    pub color: u32,
}

/// One typography style from the approved Studio demos.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    /// Font size in pixels.
    pub size: f32,
    /// CSS numeric font weight (`400`, `500`, `600`, `700`).
    pub weight: u16,
    /// Unitless line-height multiplier (e.g. `1.4`).
    pub line_height: f32,
    /// Letter spacing in em units (e.g. `-0.01`).
    pub letter_spacing_em: f32,
    /// Whether this style uses [`FONT_MONO`] instead of [`FONT_SANS`].
    pub mono: bool,
}

impl TextStyle {
    /// Line height in pixels (`size * line_height`).
    pub const fn line_height_px(&self) -> f32 {
        self.size * self.line_height
    }

    /// Letter spacing in pixels (`size * letter_spacing_em`).
    pub const fn letter_spacing_px(&self) -> f32 {
        self.size * self.letter_spacing_em
    }
}

// ============================================================================
// Deep warm graphite & stone surfaces (tokens.css)
// ============================================================================

/// CSS `--graphite-void` (`#171513`): deep warm graphite canvas backdrop.
pub const GRAPHITE_VOID: u32 = 0x1715_13ff;
/// Canvas backdrop in dark mode: PureRef's neutral `#181818` (measured on PureRef's default canvas colour).
pub const VOID_DARK: u32 = 0x1818_18ff;
/// PureRef's "Canvas" (the area behind the scene content) on a dark theme: neutral `#1d1d1d`, measured on PureRef.
pub const SHEET_DARK: u32 = 0x1d1d_1dff;
/// The old dark canvas default (`#171513`); a stored `canvasBackground` equal to it is migrated to "theme default".
pub const OLD_VOID_DARK_HEX: &str = "#171513";
/// CSS `--graphite-grid` (`rgba(244, 232, 214, 0.036)`): subtle dot grid colour.
pub const GRAPHITE_GRID: u32 = 0xf4e8_d609;
/// CSS `--island-bg` (`rgba(35, 32, 29, 0.94)`): translucent floating island fill.
pub const ISLAND_BG: u32 = 0x2320_1df0;
/// CSS `--island-solid` (`#23201d`): opaque dialog and card surface.
pub const ISLAND_SOLID: u32 = 0x2320_1dff;
/// CSS `--island-raised` (`#2d2925`): raised control surface.
pub const ISLAND_RAISED: u32 = 0x2d29_25ff;
/// CSS `--island-hover` (`#35302b`): hovered control surface.
pub const ISLAND_HOVER: u32 = 0x3530_2bff;
/// CSS `--well-bg` (`#1b1917`): inset input and tab-track well.
pub const WELL_BG: u32 = 0x1b19_17ff;
/// CSS `--scrim` (`rgba(14, 12, 10, 0.66)`): modal dialog backdrop scrim.
pub const SCRIM: u32 = 0x0e0c_0aa8;
/// The dialog backdrop as the demos paint it: `.board-backdrop { opacity: 0.3 }` over `--graphite-void`,
/// then `--scrim`, folded into one layer (board shows through at 0.3 x 0.34 = 10%).
pub const MODAL_SCRIM: u32 = 0x100e_0ce5;

// ============================================================================
// Warm ivory hairlines & soft layered shadows (tokens.css)
// ============================================================================

/// CSS `--line` (`rgba(246, 235, 218, 0.095)`): default warm hairline border.
pub const LINE: u32 = 0xf6eb_da18;
/// CSS `--line-strong` (`rgba(246, 235, 218, 0.17)`): emphasized hairline border.
pub const LINE_STRONG: u32 = 0xf6eb_da2b;
/// CSS `--line-soft` (`rgba(246, 235, 218, 0.06)`): subtle interior divider.
pub const LINE_SOFT: u32 = 0xf6eb_da0f;

/// CSS `--spec-top` (`inset 0 1px 0 rgba(255, 245, 230, 0.06)`): top specular rim.
pub const SPEC_TOP: Shadow = Shadow {
    inset: true,
    x: 0.0,
    y: 1.0,
    blur: 0.0,
    spread: 0.0,
    color: 0xfff5_e60f,
};

/// CSS `--shadow-island` (`0 10px 30px rgba(8, 6, 4, 0.46), 0 1px 2px rgba(8, 6, 4, 0.4)`).
pub const SHADOW_ISLAND: [Shadow; 2] = [
    Shadow { inset: false, x: 0.0, y: 10.0, blur: 30.0, spread: 0.0, color: 0x0806_0475 },
    Shadow { inset: false, x: 0.0, y: 1.0, blur: 2.0, spread: 0.0, color: 0x0806_0466 },
];

/// CSS `--shadow-dialog` (`0 32px 84px rgba(6, 5, 4, 0.72), 0 2px 12px rgba(6, 5, 4, 0.48)`).
pub const SHADOW_DIALOG: [Shadow; 2] = [
    Shadow { inset: false, x: 0.0, y: 32.0, blur: 84.0, spread: 0.0, color: 0x0605_04b8 },
    Shadow { inset: false, x: 0.0, y: 2.0, blur: 12.0, spread: 0.0, color: 0x0605_047a },
];

/// CSS `--shadow-popover` (`0 16px 38px rgba(6, 5, 4, 0.62)`).
pub const SHADOW_POPOVER: [Shadow; 1] = [
    Shadow { inset: false, x: 0.0, y: 16.0, blur: 38.0, spread: 0.0, color: 0x0605_049e },
];

// ============================================================================
// Warm alabaster & stone inks (tokens.css)
// ============================================================================

/// CSS `--ink-strong` (`#f6f1e9`): primary headline and active control text.
pub const INK_STRONG: u32 = 0xf6f1_e9ff;
/// CSS `--ink` (`#dfd7cb`): default body and control text.
pub const INK: u32 = 0xdfd7_cbff;
/// CSS `--muted` (`#a1978b`): secondary labels and idle icons.
pub const MUTED: u32 = 0xa197_8bff;
/// CSS `--subtle` (`#736b61`): placeholders, shortcuts, and metadata.
pub const SUBTLE: u32 = 0x736b_61ff;

// ============================================================================
// Peer cursors (tokens.css `.peer-cursor`, `.peer-tag`)
// ============================================================================

/// Live-session dot on the solid accent Share button (`10-board.html`: `.dot` `#1b4d34`).
pub const LIVE_ON_ACCENT: u32 = 0x1b4d_34ff;
/// `.highlight-chip` background (`rgba(25, 22, 19, 0.88)`).
pub const HIGHLIGHT_CHIP_BG: u32 = 0x1916_13e0;
/// `.item-highlight-ring` outer glow alpha (`0 0 0 7px rgba(220, 167, 78, 0.16)`), applied to the priority colour.
pub const HIGHLIGHT_HALO_ALPHA: u32 = 0x29;
/// `.comment-pin` shadow (`0 4px 12px rgba(0, 0, 0, 0.5)`).
pub const HIGHLIGHT_PIN_SHADOW: u32 = 0x0000_0080;
/// Outline of a peer's arrow (`stroke="#171513"`).
pub const PEER_CURSOR_EDGE: u32 = 0x1715_13ff;
/// `.peer-tag` text (`#181512`).
pub const PEER_TAG_INK: u32 = 0x1815_12ff;
/// `.peer-cursor svg` size.
pub const PEER_CURSOR_SIZE: f32 = 15.;
/// `.peer-tag` shadow colour (`0 3px 10px rgba(0, 0, 0, 0.42)`).
pub const PEER_TAG_SHADOW: u32 = 0x0000_006b;
/// `.peer-tag` font size.
pub const PEER_TAG_TEXT: f32 = 10.5;
/// `tokens.css` `.peer-tag`: `border-radius: 5px`.
pub const PEER_TAG_RADIUS: f32 = 5.;
/// `tokens.css` `.peer-tag`: `padding: 2px 7px` (horizontal).
pub const PEER_TAG_PAD_X: f32 = 7.;
/// `tokens.css` `.peer-tag`: `padding: 2px 7px` (vertical).
pub const PEER_TAG_PAD_Y: f32 = 2.;
/// `tokens.css` `.peer-tag`: `margin-top: 12px`.
pub const PEER_TAG_OFFSET_Y: f32 = 12.;
/// `tokens.css` `.peer-tag`: `margin-left: -2px` (magnitude).
pub const PEER_TAG_OFFSET_X: f32 = 2.;
/// `11-board-working.html` `.peer-cursor`: `opacity: 0.45` while local chrome recedes.
pub const PEER_CURSOR_RECEDED_OPACITY: f32 = 0.45;
/// `10-board.html` `.gold-selected`: `1.5px` outline width reused for a collaborator's live selection frame.
pub const PEER_SEL_BORDER_W: f32 = 1.5;
/// `10-board.html` `.gold-selected`: `border-radius: 4px` reused for a collaborator's live selection frame.
pub const PEER_SEL_RADIUS: f32 = 4.;
/// Vertical offset placing `.peer-tag` above a collaborator's selection frame.
pub const PEER_SEL_TAG_TOP: f32 = 22.;
/// Alpha byte (`~12%`) for a collaborator's live marquee fill (`PEER_COLORS` tinted box).
pub const PEER_MARQUEE_ALPHA: u32 = 0x1e;
/// Top inset placing the floating follow-mode pill below `.ui3-tr` (`top: 12px` + `38px` island + `4px` gap).
pub const FOLLOW_PILL_TOP: f32 = 54.;
/// Max width for the `"Following <name>"` badge label before ellipsis so long names never crowd `.ui3-tl`.
pub const FOLLOW_LABEL_MAX_W: f32 = 180.;

// ============================================================================
// Canvas item labels (10-board.html canvas artwork)
// ============================================================================

/// `.art-heading` colour (`rgba(246, 235, 218, 0.44)`): frame and page names on the canvas.
pub const CANVAS_HEADING: u32 = 0xf6eb_da70;
/// `.swatch-tile` background (`#211e1b`): the label foot under a swatch's colour band.
pub const CANVAS_SWATCH_FOOT: u32 = 0x211e_1bff;
/// `.swatch-band` height over the whole `.swatch-tile` (46px of 82.9px).
pub const CANVAS_SWATCH_BAND: f64 = 46. / 82.9;

// ============================================================================
// Studio accent family (website/styles.css `:root --accent*`, runtime overridable)
// ============================================================================

/// Default dark accent hex (`website/styles.css` `:root --accent`: `#7c9cff`).
pub const ACCENT_DEFAULT_HEX: &str = "#7c9cff";
/// Legacy ochre gold accent preset hex (`docs/design/final/tokens.css` `--gold`: `#dca74e`).
pub const ACCENT_GOLD_HEX: &str = "#dca74e";

/// CSS `--accent` (`#7c9cff`): default dark primary accent fill and active ink.
pub const ACCENT: u32 = 0x7c9c_ffff;
/// CSS `--accent-hover` (`#9bb4ff`): default dark hovered accent button fill.
pub const ACCENT_HOVER: u32 = 0x9bb4_ffff;
/// Tinted dark active control surface (`rgba(124, 156, 255, 0.16)`, same alpha as `--gold-soft`).
pub const ACCENT_SOFT: u32 = 0x7c9c_ff29;
/// Dark active control border (`rgba(124, 156, 255, 0.34)`, same alpha as `--gold-border`).
pub const ACCENT_BORDER: u32 = 0x7c9c_ff57;
/// CSS `--accent-ink` (`#19283e`): default dark ink on solid accent buttons.
pub const ACCENT_INK: u32 = 0x1928_3eff;

/// Preset accent swatches shown in Settings > Canvas > Accent colour (`(hex, label)`).
pub const ACCENT_PRESETS: [(&str, &str); 6] = [
    ("#7c9cff", crate::i18n::tr_key("Blue")),
    ("#dca74e", crate::i18n::tr_key("Gold")),
    ("#5ec48e", crate::i18n::tr_key("Green")),
    ("#b094f5", crate::i18n::tr_key("Violet")),
    ("#e87d9f", crate::i18n::tr_key("Rose")),
    ("#4dc4cc", crate::i18n::tr_key("Teal")),
];

// ============================================================================
// Semantic studio pigments (tokens.css)
// ============================================================================

/// CSS `--live` (`#69be93`): online presence, live sync, and notice indicator.
pub const LIVE: u32 = 0x69be_93ff;
/// CSS `--warn` (`#e0a952`): warning and protected-version highlight.
pub const WARN: u32 = 0xe0a9_52ff;
/// CSS `--danger` (`#d96b68`): destructive action and error ink.
pub const DANGER: u32 = 0xd96b_68ff;
/// CSS `--danger-bg` (`rgba(217, 107, 104, 0.13)`): destructive hover and error badge fill.
pub const DANGER_BG: u32 = 0xd96b_6821;
/// Comment priority "Note" dot colour (`21-comments.html`: `style="background:#74a8e8;"`).
pub const COMMENT_PRIO_NOTE: u32 = 0x74a8_e8ff;

// ============================================================================
// Peer presence (tokens.css)
// ============================================================================

/// CSS `--peer-0` (`#c8b698`): peer slot 0 colour (warm sandstone).
pub const PEER_0: u32 = 0xc8b6_98ff;
/// CSS `--peer-1` (`#67be94`): peer slot 1 colour (studio jade).
pub const PEER_1: u32 = 0x67be_94ff;
/// CSS `--peer-2` (`#df84a4`): peer slot 2 colour (muted rose).
pub const PEER_2: u32 = 0xdf84_a4ff;
/// CSS `--peer-3` (`#b098dc`): peer slot 3 colour (soft lavender).
pub const PEER_3: u32 = 0xb098_dcff;
/// CSS `--peer-4` (`#dca74e`): peer slot 4 colour (ochre gold).
pub const PEER_4: u32 = 0xdca7_4eff;
/// Ordered peer presence palette (`--peer-0` through `--peer-4`).
pub const PEER_COLORS: [u32; 5] = [PEER_0, PEER_1, PEER_2, PEER_3, PEER_4];

// ============================================================================
// Font families (tokens.css)
// ============================================================================

/// Primary UI font family name from CSS `--font-sans`.
pub const FONT_SANS: &str = "Plus Jakarta Sans";
/// CSS `--font-sans` full font stack.
pub const FONT_SANS_STACK: &str =
    "\"Plus Jakarta Sans\", \"Avenir Next\", \"Century Gothic\", system-ui, sans-serif";
/// Primary monospace font family name from CSS `--font-mono`.
pub const FONT_MONO: &str = "IBM Plex Mono";
/// CSS `--font-mono` full font stack.
pub const FONT_MONO_STACK: &str =
    "\"IBM Plex Mono\", ui-monospace, SFMono-Regular, Menlo, monospace";

// ============================================================================
// Text size tokens (tokens.css)
// ============================================================================

/// CSS `--text-xs` (`11px`): captions, tabs, badges, secondary metadata.
pub const TEXT_XS: f32 = 11.0;
/// CSS `--text-sm` (`12px`): buttons, inputs, menu rows, select triggers.
pub const TEXT_SM: f32 = 12.0;
/// CSS `--text-base` (`13px`): default UI body text and card titles.
pub const TEXT_BASE: f32 = 13.0;
/// CSS `--text-md` (`15px`): medium headings and callout metrics.
pub const TEXT_MD: f32 = 15.0;
/// CSS `--text-lg` (`22px`): page display titles.
pub const TEXT_LG: f32 = 22.0;

// ============================================================================
// Control heights & border radii (tokens.css)
// ============================================================================

/// CSS `--ctl-h` (`30px`): standard UI3 control height.
pub const CTL_H: f32 = 30.0;
/// Tool Options Bar / Selection Bar control height (`28px`): compact PureRef-style row.
pub const TOOLBAR_CTL_H: f32 = 28.0;
/// Web Tool Options / Selection Bar control and popover-row height (`32px`); the compact 28 px is desktop only.
pub const WEB_TOOLBAR_CTL_H: f32 = 32.0;
/// macOS traffic-light clearance (`69px`: from the top-left island content start at x=19 to a first control 10px right of the lights) at the start of the top bar and Home brand row.
pub const TRAFFIC_LIGHT_CLEAR_W_MAC: f32 = 69.0;
/// Right edge of the native macOS traffic lights from the window edge (`traffic_light_position.x` 24 + 2 x 20 pitch + 14 button).
pub const TRAFFIC_LIGHT_RIGHT_X: f32 = 78.0;
/// Windows has no macOS traffic lights at the top-left (`0px`).
pub const TRAFFIC_LIGHT_CLEAR_W_WIN: f32 = 0.0;
/// Distance from the start of the top bar (and Home brand row) content to its first control, keeping the native macOS
/// window buttons (larger than the demo's `.traffic` dots) clear with a 12px gap (`0px` on Windows).
pub const TRAFFIC_LIGHT_CLEAR_W: f32 = if cfg!(target_os = "macos") {
    TRAFFIC_LIGHT_CLEAR_W_MAC
} else {
    TRAFFIC_LIGHT_CLEAR_W_WIN
};
/// Per-platform top-left traffic-light clearance (`76px` on macOS, `0px` on Windows and Linux).
pub const fn traffic_light_clear_w(platform: crate::Platform) -> f32 {
    match platform {
        crate::Platform::Mac => TRAFFIC_LIGHT_CLEAR_W_MAC,
        crate::Platform::Windows | crate::Platform::Linux => TRAFFIC_LIGHT_CLEAR_W_WIN,
    }
}
/// Windows caption button hit column width (MiRef's own buttons, not the system's).
pub const WIN_CAPTION_BTN_W: f32 = 40.0;
/// Windows caption button height: the whole titlebar row, so the top edge is still a hit.
pub const WIN_CAPTION_BTN_H: f32 = TITLEBAR_H;
/// The rounded hover pill inside a caption button.
pub const WIN_CAPTION_PILL_W: f32 = 32.0;
/// Height of the caption hover pill (same as the strip's other buttons).
pub const WIN_CAPTION_PILL_H: f32 = 28.0;
/// Gap between the last caption button and the window's right edge.
pub const WIN_CAPTION_EDGE_PAD: f32 = 4.0;
/// Room the three caption buttons take at the strip's right edge.
pub const WIN_CAPTION_BAR_W: f32 = WIN_CAPTION_BTN_W * 3.0 + WIN_CAPTION_EDGE_PAD;
/// Windows 11 caption glyph size (`10px`, crisp 1px stroke).
pub const WIN_CAPTION_ICON_SIZE: f32 = 10.0;
/// Per-platform top-right caption-button clearance (`138px` on Windows, `0px` on macOS and Linux).
pub const fn win_caption_clear_w(platform: crate::Platform) -> f32 {
    match platform {
        crate::Platform::Mac | crate::Platform::Linux => 0.0,
        crate::Platform::Windows => WIN_CAPTION_BAR_W,
    }
}
/// Windows 11 dark-mode caption button hover fill (`rgba(255, 255, 255, 0.08)`).
pub const WIN_CAPTION_HOVER_BG: u32 = 0xffff_ff14;
/// Windows 11 light-mode caption button hover fill (`rgba(0, 0, 0, 0.06)`).
pub const LIGHT_WIN_CAPTION_HOVER_BG: u32 = 0x0000_000f;
/// Windows 11 dark-mode caption button pressed fill (`rgba(255, 255, 255, 0.05)`).
pub const WIN_CAPTION_ACTIVE_BG: u32 = 0xffff_ff0d;
/// Windows 11 light-mode caption button pressed fill (`rgba(0, 0, 0, 0.09)`).
pub const LIGHT_WIN_CAPTION_ACTIVE_BG: u32 = 0x0000_0017;
/// Windows 11 close caption button hover red (`#c42b1c`).
pub const WIN_CAPTION_CLOSE_HOVER_BG: u32 = 0xc42b_1cff;
/// Windows 11 close caption button pressed red (`rgba(196, 43, 28, 0.90)`).
pub const WIN_CAPTION_CLOSE_ACTIVE_BG: u32 = 0xc42b_1ce6;
/// Windows 11 close caption button glyph colour when hovered over red (`#ffffff`).
pub const WIN_CAPTION_CLOSE_HOVER_INK: u32 = 0xffff_ffff;
/// Space the bottom tool dock keeps clear of the bottom-right camera island (island width plus gap),
/// so on narrow windows the dock slides left instead of overlapping it.
pub const DOCK_CAMERA_CLEAR_W: f32 = 324.0;
/// Below this window width the dock and the camera island cannot share the bottom row (dock about
/// 565px plus the clearance), so the camera island moves up above the dock.
pub const DOCK_SHARED_ROW_MIN_W: f32 = 910.0;
/// Height of the bottom tool dock island, used to stack the camera island above it.
pub const DOCK_ISLAND_H: f32 = 44.0;
/// Minimum desktop window width (`720px`, matching macOS `window_min_size`).
pub const WINDOW_MIN_W: f32 = 720.0;
/// Minimum desktop window height (`480px`, matching macOS `window_min_size`).
pub const WINDOW_MIN_H: f32 = 480.0;
/// Default desktop window width (`1440px`).
pub const WINDOW_DEFAULT_W: f32 = 1440.0;
/// Default desktop window height (`900px`).
pub const WINDOW_DEFAULT_H: f32 = 900.0;
/// CSS `--ctl-sm` (`26px`): compact control, menu row, and pill height.
pub const CTL_SM: f32 = 26.0;
/// CSS `--r-xs` (`6px`): menu rows, compact inputs, small tags.
pub const R_XS: f32 = 6.0;
/// CSS `--r-sm` (`8px`): buttons, icon buttons, inputs, tabs.
pub const R_SM: f32 = 8.0;
/// CSS `--r-md` (`12px`): floating islands, popovers, menus, toasts.
pub const R_MD: f32 = 12.0;
/// CSS `--r-lg` (`16px`): modal dialogs.
pub const R_LG: f32 = 16.0;
/// CSS `--r-pill` (`999px`): full pill corners (switches, chips, badges).
pub const R_PILL: f32 = 999.0;

// ============================================================================
// Component surfaces & accents from tokens.css / demo CSS rules
// ============================================================================

/// Hovered soft accent fill (`rgba(124, 156, 255, 0.24)`, same alpha as `.btn-gold-soft:hover`).
pub const ACCENT_SOFT_HOVER: u32 = 0x7c9c_ff3d;
/// `.input:focus` focus ring colour (`rgba(124, 156, 255, 0.22)`, same alpha as focus ring).
pub const ACCENT_FOCUS_RING: u32 = 0x7c9c_ff38;
/// `.listbox` dropdown surface (`#282420`).
pub const LISTBOX_BG: u32 = 0x2824_20ff;
/// Board `.island` quiet translucent fill (`rgba(31, 28, 25, 0.86)`).
pub const ISLAND_QUIET_BG: u32 = 0x1f1c_19db;
/// Board `.island` quiet border (`rgba(246, 235, 218, 0.085)`).
pub const ISLAND_QUIET_LINE: u32 = 0xf6eb_da16;
/// Board `.island-solid` surface (`rgba(35, 32, 29, 0.96)`).
pub const ISLAND_SOLID_FLOAT: u32 = 0x2320_1df5;
/// `.studio-menu` dropdown fill (`rgba(35, 32, 29, 0.97)`).
pub const MENU_BG: u32 = 0x2320_1df7;
/// Solid dark floating toolbar surface (`#222222`, PureRef-style).
pub const TOOLBAR_BG: u32 = 0x2222_22ff;
/// Solid dark menu/popover surface for floating toolbars (`#242424`).
pub const TOOLBAR_MENU_BG: u32 = 0x2424_24ff;
/// Crisp 1 px hairline border on floating toolbars (`rgba(255, 255, 255, 0.12)`).
pub const TOOLBAR_LINE: u32 = 0xffff_ff1f;
/// Subtle dark fill on compact toolbar controls (`#2f2f2f`, e.g. font/size dropdowns, segmented tracks).
pub const TOOLBAR_CTL_BG: u32 = 0x2f2f_2fff;
/// Hovered fill on floating toolbar controls (`#3a3a3a`).
pub const TOOLBAR_CTL_HOVER_BG: u32 = 0x3a3a_3aff;
/// Subtle border on raised controls inside floating toolbars (`rgba(255, 255, 255, 0.10)`).
pub const TOOLBAR_CTL_LINE: u32 = 0xffff_ff1a;
/// Thin 1 px vertical divider inside floating toolbars (`rgba(255, 255, 255, 0.14)`).
pub const TOOLBAR_DIVIDER: u32 = 0xffff_ff24;
/// High-contrast near-white icon and label ink inside floating toolbars (`#f2f2f2`).
pub const TOOLBAR_INK: u32 = 0xf2f2_f2ff;
/// Crisp secondary ink inside floating toolbars (`#b8b8b8`, e.g. drag grip, subtle arrows).
pub const TOOLBAR_INK_SUBTLE: u32 = 0xb8b8_b8ff;
/// Corner radius for menus and toolbar popovers (`8px`).
pub const MENU_R: f32 = R_SM;
/// Corner radius for floating toolbars, consistent with menus (`8px`).
pub const TOOLBAR_R: f32 = MENU_R;
/// Corner radius for buttons and compact dropdowns inside floating toolbars (`6px`).
pub const TOOLBAR_CTL_R: f32 = R_XS;
/// Outer padding inside floating toolbars (`4px`).
pub const TOOLBAR_PAD: f32 = SPACE_4;
/// Tighter horizontal gap between controls inside floating toolbars (`2px`).
pub const TOOLBAR_GAP: f32 = SPACE_2;
/// Horizontal margin around 1 px dividers inside floating toolbars (`3px`).
pub const TOOLBAR_DIVIDER_MX: f32 = SPACE_3;
/// Height of 1 px dividers inside floating toolbars (`16px`).
pub const TOOLBAR_DIVIDER_H: f32 = ISLAND_SEP_H;
/// Width of the floating bar's drag grip (`14px`).
pub const TOOLBAR_GRIP_W: f32 = 14.0;
/// Compact font-size dropdown minimum width inside floating toolbars (`48px` for `"16 ⌄"`).
pub const TOOLBAR_FONT_SIZE_W: f32 = 48.0;
/// Compact font-family dropdown minimum width inside floating toolbars (`104px` for `"Open Sans ⌄"`).
pub const TOOLBAR_FONT_FAMILY_W: f32 = 104.0;
/// Compact fallback dropdown minimum width inside floating toolbars (`64px`).
pub const TOOLBAR_SELECT_MIN_W: f32 = 64.0;
/// Compact font-size dropdown listbox minimum width (`76px`).
pub const TOOLBAR_FONT_SIZE_LIST_MIN_W: f32 = 76.0;
/// `.toast-ico.is-notice` and `.v-tag.is-head` soft fill (`rgba(105, 190, 147, 0.14)`).
pub const LIVE_SOFT: u32 = 0x69be_9324;
/// `.v-tag.is-head` border (`rgba(105, 190, 147, 0.30)`).
pub const LIVE_BORDER: u32 = 0x69be_934d;
/// `.v-tag.is-guard` and `.alert-ico` soft fill (`rgba(224, 169, 82, 0.14)`).
pub const WARN_SOFT: u32 = 0xe0a9_5224;
/// `.v-tag.is-guard` border (`rgba(224, 169, 82, 0.34)`).
pub const WARN_BORDER: u32 = 0xe0a9_5257;
/// `.startup-error-card` border (`rgba(217, 107, 104, 0.36)`).
pub const DANGER_BORDER: u32 = 0xd96b_685c;
/// `.avatar` and `.peer-tag` dark initial ink (`#181512`).
pub const AVATAR_INK: u32 = 0x1815_12ff;
/// `.presence-dot` offline indicator (`#5b544c`).
pub const PRESENCE_OFFLINE: u32 = 0x5b54_4cff;
/// `.presence-dot` outer ring (`#1c1917`).
pub const PRESENCE_RING: u32 = 0x1c19_17ff;
/// `.slider-track` background (`rgba(246, 235, 218, 0.12)`).
pub const SLIDER_TRACK_BG: u32 = 0xf6eb_da1f;
/// `.kbd-box` fill (`rgba(246, 235, 218, 0.04)`).
pub const KBD_BOX_BG: u32 = 0xf6eb_da0a;
/// `.tag-chip` fill (`rgba(246, 235, 218, 0.065)`).
pub const TAG_CHIP_BG: u32 = 0xf6eb_da11;
/// `.art-frame` thumbnail card backdrop (`#1e1b18`).
pub const CARD_FRAME_BG: u32 = 0x1e1b_18ff;
/// `.frame-chip` and `.pin-badge` translucent overlay (`rgba(24, 21, 18, 0.84)`).
pub const BADGE_OVERLAY_BG: u32 = 0x1815_12d6;
/// `.frame-chip` border (`rgba(246, 235, 218, 0.14)`).
pub const BADGE_OVERLAY_LINE: u32 = 0xf6eb_da24;
/// `.pop-swatch` subtle border (`rgba(255, 255, 255, 0.16)`).
pub const SWATCH_BORDER: u32 = 0xffff_ff29;
/// `.win-dots span` subtle dot (`rgba(246, 235, 218, 0.18)`).
pub const WIN_DOT: u32 = 0xf6eb_da2e;
/// `.input:focus` 2px accent focus ring shadow (`0 0 0 2px rgba(124, 156, 255, 0.22)`).
pub const SHADOW_FOCUS_RING: [Shadow; 1] = [
    Shadow { inset: false, x: 0.0, y: 0.0, blur: 0.0, spread: RING_W, color: ACCENT_FOCUS_RING },
];
/// `.btn-gold` primary accent button drop shadow (`0 1px 2px rgba(0, 0, 0, 0.3)`).
pub const SHADOW_BTN_ACCENT: [Shadow; 1] = [
    Shadow { inset: false, x: 0.0, y: 1.0, blur: 2.0, spread: 0.0, color: 0x0000_004d },
];
/// `.slider-thumb` drop shadow (`0 1px 4px rgba(0, 0, 0, 0.5)`).
pub const SHADOW_SLIDER_THUMB: [Shadow; 1] = [
    Shadow { inset: false, x: 0.0, y: 1.0, blur: 4.0, spread: 0.0, color: 0x0000_0080 },
];
/// `.art-frame` card drop shadow (`0 10px 26px rgba(6, 5, 4, 0.42)`).
pub const SHADOW_CARD: [Shadow; 1] = [
    Shadow { inset: false, x: 0.0, y: 10.0, blur: 26.0, spread: 0.0, color: 0x0605_046b },
];
/// `.studio-card.is-selected .art-frame` drop shadow (`0 14px 36px rgba(6, 5, 4, 0.56)`).
pub const SHADOW_CARD_SELECTED: [Shadow; 1] = [
    Shadow { inset: false, x: 0.0, y: 14.0, blur: 36.0, spread: 0.0, color: 0x0605_048f },
];

// ============================================================================
// Type scale for every text style in the demos
// ============================================================================

/// Page display heading (`--text-lg` 22px, 700, 1.2, -0.02em).
pub const TYPE_DISPLAY: TextStyle =
    TextStyle { size: TEXT_LG, weight: 700, line_height: 1.2, letter_spacing_em: -0.02, mono: false };
/// Modal dialog title (`.dialog-title`: 16px, 700, 1.3, -0.02em).
pub const TYPE_DIALOG_TITLE: TextStyle =
    TextStyle { size: 16.0, weight: 700, line_height: 1.3, letter_spacing_em: -0.02, mono: false };
/// Medium callout or sub-heading (`--text-md` 15px, 600, 1.35, -0.015em).
pub const TYPE_MD: TextStyle =
    TextStyle { size: TEXT_MD, weight: 600, line_height: 1.35, letter_spacing_em: -0.015, mono: false };
/// Settings pane / section heading (`.pane-head h2`: 14px, 600, 1.35, -0.01em).
pub const TYPE_SECTION_HEAD: TextStyle =
    TextStyle { size: 14.0, weight: 600, line_height: 1.35, letter_spacing_em: -0.01, mono: false };
/// Studio brand wordmark (`.studio-wordmark`: 14px, 700, 1.2, -0.02em).
pub const TYPE_WORDMARK: TextStyle =
    TextStyle { size: 14.0, weight: 700, line_height: 1.2, letter_spacing_em: -0.02, mono: false };
/// Default UI body copy (`--text-base` 13px, 400, 1.4, 0).
pub const TYPE_BODY: TextStyle =
    TextStyle { size: TEXT_BASE, weight: 400, line_height: 1.4, letter_spacing_em: 0.0, mono: false };
/// Strong body / board name / card title (13px, 600, 1.3, -0.015em).
pub const TYPE_BODY_STRONG: TextStyle =
    TextStyle { size: TEXT_BASE, weight: 600, line_height: 1.3, letter_spacing_em: -0.015, mono: false };
/// Floating panel / inspector header (`.panel-head h1`: 12.5px, 600, 1.35, -0.01em).
pub const TYPE_PANEL_HEAD: TextStyle =
    TextStyle { size: 12.5, weight: 600, line_height: 1.35, letter_spacing_em: -0.01, mono: false };
/// Standard control label (`.btn`, `.select-trigger`, `.menu-row`: 12px, 500, 1.35, -0.01em).
pub const TYPE_CONTROL: TextStyle =
    TextStyle { size: TEXT_SM, weight: 500, line_height: 1.35, letter_spacing_em: -0.01, mono: false };
/// Strong control label (`.btn-gold`, `.btn-gold-soft`, `.toast-copy strong`: 12px, 600, 1.35, -0.01em).
pub const TYPE_CONTROL_STRONG: TextStyle =
    TextStyle { size: TEXT_SM, weight: 600, line_height: 1.35, letter_spacing_em: -0.01, mono: false };
/// Input value & compact body copy (`.input`, `.prop-row`: 12px, 400, 1.4, 0).
pub const TYPE_CONTROL_BODY: TextStyle =
    TextStyle { size: TEXT_SM, weight: 400, line_height: 1.4, letter_spacing_em: 0.0, mono: false };
/// Stepper value readout (`.size-stepper span`: 11.5px, 600, 1.3, 0).
pub const TYPE_STEPPER: TextStyle =
    TextStyle { size: 11.5, weight: 600, line_height: 1.3, letter_spacing_em: 0.0, mono: false };
/// Caption & secondary metadata (`--text-xs` 11px, 400, 1.4, 0).
pub const TYPE_CAPTION: TextStyle =
    TextStyle { size: TEXT_XS, weight: 400, line_height: 1.4, letter_spacing_em: 0.0, mono: false };
/// Medium caption / tab / pill (`.strip-heading`, `.page-tab`, `.tag-chip`: 11px, 500, 1.4, 0).
pub const TYPE_CAPTION_MEDIUM: TextStyle =
    TextStyle { size: TEXT_XS, weight: 500, line_height: 1.4, letter_spacing_em: 0.0, mono: false };
/// Strong caption / menu heading (`.menu-head`, `.zoom-btn`: 11px, 600, 1.35, 0).
pub const TYPE_CAPTION_STRONG: TextStyle =
    TextStyle { size: TEXT_XS, weight: 600, line_height: 1.35, letter_spacing_em: 0.0, mono: false };
/// Compact badge & peer tag (`.v-tag`, `.peer-tag`: 10.5px, 600, 1.2, 0).
pub const TYPE_BADGE: TextStyle =
    TextStyle { size: 10.5, weight: 600, line_height: 1.2, letter_spacing_em: 0.0, mono: false };
/// Compact overlay chip (`.frame-chip`, `.report-badge`: 10.5px, 500, 1.2, 0).
pub const TYPE_CHIP: TextStyle =
    TextStyle { size: 10.5, weight: 500, line_height: 1.2, letter_spacing_em: 0.0, mono: false };
/// Small avatar initials (`.avatar`: 10px, 700, 1.0, 0).
pub const TYPE_AVATAR: TextStyle =
    TextStyle { size: 10.0, weight: 700, line_height: 1.0, letter_spacing_em: 0.0, mono: false };
/// Medium avatar initials (`.avatar-md`: 11px, 700, 1.0, 0).
pub const TYPE_AVATAR_MD: TextStyle =
    TextStyle { size: TEXT_XS, weight: 700, line_height: 1.0, letter_spacing_em: 0.0, mono: false };
/// Monospace hex & numeric readout (`.color-hex-txt`, `.slider-num`: 11px, 400, 1.4, 0, mono).
pub const TYPE_MONO: TextStyle =
    TextStyle { size: TEXT_XS, weight: 400, line_height: 1.4, letter_spacing_em: 0.0, mono: true };
/// Monospace emphasized value (`.num-cell strong`: 11px, 500, 1.4, 0, mono).
pub const TYPE_MONO_MEDIUM: TextStyle =
    TextStyle { size: TEXT_XS, weight: 500, line_height: 1.4, letter_spacing_em: 0.0, mono: true };
/// Keyboard shortcut keycap (`kbd`, `.kbd`, `.kbd-box`: 10.5px, 500, 1.0, 0, mono).
pub const TYPE_KBD: TextStyle =
    TextStyle { size: 10.5, weight: 500, line_height: 1.0, letter_spacing_em: 0.0, mono: true };
/// Hotkey text on the right of a menu row (13px, 500, mono; each key uses its own glyph advance).
pub const TYPE_KBD_MENU: TextStyle =
    TextStyle { size: TEXT_SM, weight: 500, line_height: 1.0, letter_spacing_em: 0.0, mono: true };
/// Gap between adjacent menu hotkey cells.
pub const MENU_KBD_CELL_GAP: f32 = 1.0;
/// Smallest gap between a menu label and its hotkey text.
pub const MENU_KBD_GAP: f32 = SPACE_24;

// ============================================================================
// Icon sizes, spacing, radii & widget geometry from tokens.css / demo CSS
// ============================================================================

/// Default `.ico` icon dimension (`15px`).
pub const ICO: f32 = 15.0;
/// Compact `.ico-sm` icon dimension (`13px`).
pub const ICO_SM: f32 = 13.0;
/// Extra-small `.ico-xs` icon dimension (`11px`).
pub const ICO_XS: f32 = 11.0;

/// Extra-small radius for colour swatches (`3px`).
pub const R_SWATCH: f32 = 3.0;
/// Keycap / small tag radius (`5px`).
pub const R_CHIP: f32 = 5.0;
/// Studio thumbnail card frame radius (`10px`).
pub const R_CARD: f32 = 10.0;

/// Standard hairline width (`1px`).
pub const BORDER_W: f32 = 1.0;
/// Focus ring / emphasis border width (`2px`).
pub const RING_W: f32 = 2.0;

/// 1px spacing unit.
pub const SPACE_1: f32 = 1.0;
/// 2px spacing unit.
pub const SPACE_2: f32 = 2.0;
/// 3px spacing unit (`.island` gap).
pub const SPACE_3: f32 = 3.0;
/// 4px spacing unit (`.island` padding).
pub const SPACE_4: f32 = 4.0;
/// 5px spacing unit (`.studio-menu` padding).
pub const SPACE_5: f32 = 5.0;
/// 6px spacing unit (`.btn` gap, `.kbd` padding).
pub const SPACE_6: f32 = 6.0;
/// 8px spacing unit (standard row gap).
pub const SPACE_8: f32 = 8.0;
/// 9px spacing unit (`.menu-row`, `.ctl-pill` horizontal padding).
pub const SPACE_9: f32 = 9.0;
/// 10px spacing unit.
pub const SPACE_10: f32 = 10.0;
/// 11px spacing unit (`.input`, `.page-tab`, `.toast-card` padding).
pub const SPACE_11: f32 = 11.0;
/// 12px spacing unit (`.btn` horizontal padding, grid gap).
pub const SPACE_12: f32 = 12.0;
/// 14px spacing unit (dialog vertical padding, corner island inset).
pub const SPACE_14: f32 = 14.0;
/// 16px spacing unit (dialog header top padding, body gap).
pub const SPACE_16: f32 = 16.0;
/// 18px spacing unit.
pub const SPACE_18: f32 = 18.0;
/// 20px spacing unit (dialog horizontal padding).
pub const SPACE_20: f32 = 20.0;
/// 22px spacing unit (wide dialog horizontal padding).
pub const SPACE_22: f32 = 22.0;
/// 24px spacing unit (page section gap).
pub const SPACE_24: f32 = 24.0;
/// 32px spacing unit (page horizontal padding).
pub const SPACE_32: f32 = 32.0;
/// `.video-badge` background rgba(16, 14, 12, 0.84).
pub const MEDIA_BADGE_BG: u32 = 0x100e_0cd6;
/// `.video-badge` height 24px, padding 0 9px, radius 6px, inset 12px from the item's bottom-left.
pub const VIDEO_BADGE: [f32; 4] = [24., 9., 6., 12.];
/// `.miref-overlay-win` border 1px dashed rgba(246, 235, 218, 0.18).
pub const OVERLAY_FRAME_LINE: u32 = 0xf6eb_da2e;
/// `.miref-overlay-win` background rgba(23, 21, 19, 0.10).
pub const OVERLAY_FRAME_BG: u32 = 0x1715_131a;
/// `.miref-overlay-win` border radius 14px.
pub const OVERLAY_FRAME_R: f32 = 14.;
/// `.inline-edit-hint`: top 528px under a table card ending at 484px.
pub const TABLE_HINT_GAP: f32 = 44.0;
/// `20-table.html` `.status-chip .dot` diameter (`6.5px`) scaled with the table text.
pub const TABLE_STATUS_DOT_SIZE: f32 = DOT_SIZE;
/// `20-table.html` `.status-chip`: dot diameter plus its 6px label gap.
pub const TABLE_STATUS_GAP: f32 = DOT_SIZE + SPACE_6;
/// `20-table.html` `.status-chip { align-items: center }`: dot centre halfway down the line box.
pub const TABLE_STATUS_DOT_OFFSET: f32 = 0.5;
/// Interactive column/row divider hit strip size (`6px`) on `.studio-table` borders for drag-resize.
pub const TABLE_RESIZE_HIT: f32 = 6.0;
/// Fixed width (`280px`) for the selection toolbar's `Attach link` URL popover.
pub const LINK_POPOVER_W: f32 = 280.0;
/// 40px spacing unit (page bottom padding).
pub const SPACE_40: f32 = 40.0;

/// Window titlebar clearance height (`44px`).
pub const TITLEBAR_H: f32 = 40.0;
/// Side margin of the board's working area, clear of the floating islands.
pub const VIEW_INSET_X: f32 = 68.;
/// Gap between the title bar and the board's working area.
pub const VIEW_INSET_TOP: f32 = 32.;
/// Bottom margin of the board's working area, clear of the dock.
pub const VIEW_INSET_BOTTOM: f32 = 64.;
/// `14-slideshow.html` `.slide-stage { width: 1096px }` centred in a 1440 wide window: side margin of a slide.
/// `14-slideshow.html` slideshow backdrop (`background: #0f0e0d`).
pub const SLIDESHOW_BG: u32 = 0x0f0e_0dff;
pub const SLIDE_INSET_X: f32 = 172.;
/// `.slide-stage { height: 642px }` centred in a 900 tall window: top and bottom margin of a slide.
pub const SLIDE_INSET_Y: f32 = 129.;
/// Vertical island separator height (`16px`).
pub const ISLAND_SEP_H: f32 = 16.0;
/// Horizontal dock separator width (`18px`).
pub const ISLAND_SEP_W: f32 = 18.0;
/// Toggle switch track width (`34px`, `.switch` in `03-settings.html`).
pub const SWITCH_W: f32 = 34.0;
/// Toggle switch track height (`20px`).
pub const SWITCH_H: f32 = 20.0;
/// Toggle switch thumb diameter (`14px`).
pub const SWITCH_KNOB: f32 = 14.0;
/// Small avatar diameter (`24px`, `.avatar`).
pub const AVATAR_SM: f32 = 24.0;
/// Medium avatar diameter (`30px`, `.avatar-md`).
pub const AVATAR_MD: f32 = 30.0;
/// Negative overlap margin inside `.avatar-stack` (`-6px`).
pub const AVATAR_OVERLAP: f32 = 6.0;
/// Status dot diameter (`6.5px`, `.dot`).
pub const DOT_SIZE: f32 = 6.5;
/// Presence dot diameter (`7.5px`, `.presence-dot`).
pub const PRESENCE_DOT_SIZE: f32 = 7.5;
/// Slider track height (`4px`, `.slider-track`).
pub const SLIDER_TRACK_H: f32 = 4.0;
/// Slider thumb diameter (`12px`, `.slider-thumb`).
pub const SLIDER_THUMB_SIZE: f32 = 12.0;
/// Slider numeric readout box width (`50px`, `.slider-row`).
pub const SLIDER_VALUE_W: f32 = 50.0;
/// Keycap chip height (`21px`, `kbd`).
pub const KBD_H: f32 = 21.0;
/// Keycap chip minimum width (`22px`, `kbd`).
pub const KBD_MIN_W: f32 = 22.0;
/// Badge height (`20px`).
pub const BADGE_H: f32 = 20.0;
/// Compact version tag height (`18px`, `.v-tag`).
pub const TAG_H: f32 = 18.0;
/// Toast icon container size (`24px`, `.toast-ico`).
pub const TOAST_ICO_SIZE: f32 = 24.0;
/// Toast card width (`376px`, `.toast-stack`).
pub const TOAST_W: f32 = 376.0;
/// Colour swatch button size (`24px`, `.pop-swatch`).
pub const SWATCH_SIZE: f32 = 24.0;
/// Inline colour chip square inside triggers (`14px`).
pub const SWATCH_INLINE: f32 = 14.0;
/// Colour picker grid width (`227px`, 8 columns of 24px + 5px gaps).
pub const SWATCH_GRID_W: f32 = 227.0;
/// Colour picker hex input minimum width (`90px`).
pub const HEX_INPUT_MIN_W: f32 = 90.0;
/// Inline field width inside a toolbar row (`110px`).
pub const FIELD_ROW_W: f32 = 110.0;
/// Inline text max width inside a toolbar row (`140px`).
pub const TEXT_ROW_MAX_W: f32 = 140.0;
/// Stepper value cell minimum width (`34px`).
pub const STEPPER_VALUE_W: f32 = 34.0;
/// Fixed slot for the line trigger's width text (`256 pt` fits), so changing the width never resizes the bar.
pub const STROKE_VALUE_W: f32 = 44.0;
/// Fixed slot for the line trigger's arrow glyph, reserved even while the line has no arrow ends.
pub const STROKE_ARROW_W: f32 = 14.0;
/// Width of the floating bar's drag grip.
pub const BAR_GRIP_W: f32 = 16.0;
/// Select trigger minimum width (`92px`, `.select-trigger`).
pub const SELECT_TRIGGER_MIN_W: f32 = 92.0;
/// Select listbox minimum width (`132px`, `.listbox`).
pub const SELECT_LIST_MIN_W: f32 = 132.0;
/// Select listbox maximum height (`240px`).
pub const SELECT_LIST_MAX_H: f32 = 240.0;
/// Popover menu width (`196px`).
pub const POPOVER_MENU_W: f32 = 196.0;
pub const SELECT_POPOVER_W: f32 = 248.0;
/// Line popover width: 8px padding, a 56px stroke column, the label and a 16px check column (`220px`).
pub const LINE_POPOVER_W: f32 = 220.0;
/// Line popover row height (`28px`), the same on desktop and web.
pub const LINE_ROW_H: f32 = 28.0;
/// Length of the stroke preview in each line-popover row (`56px`).
pub const LINE_PREVIEW_LEN: f32 = 56.0;
/// Inset of the stroke preview inside its box: none, so the line starts at the row's content edge.
pub const LINE_PREVIEW_INSET: f32 = 0.0;
/// Tallest a width-row stroke preview may draw (`12px`); the value still names the real width.
pub const LINE_PREVIEW_MAX_W: f32 = 12.0;
/// Length of the live stroke preview inside the toolbar line trigger (`28px`).
pub const LINE_TRIGGER_LEN: f32 = 28.0;
/// Default modal dialog width (`460px`).
pub const DIALOG_W: f32 = 460.0;
/// Compact one-step confirm alert width (`420px`).
pub const DIALOG_CONFIRM_W: f32 = 420.0;
/// Default modal dialog inner content width (`420px`).
pub const DIALOG_INNER_W: f32 = 420.0;
/// Default modal dialog maximum height (`620px`).
pub const DIALOG_MAX_H: f32 = 620.0;
/// Full-page library / gallery max content width (`960px`).
pub const PAGE_MAX_W: f32 = 960.0;
/// Thumbnail card preview frame height (`136px`, `.all-grid .art-frame`).
/// `35-lan.html` `.well-band { padding: 11px 13px }`: side padding of a LAN dialog band.
pub const BAND_PAD_X: f32 = 13.;
/// `.peer-row { padding: 7px 9px }`: top and bottom padding of a LAN teammate row.
pub const PEER_ROW_PAD_Y: f32 = 7.;
/// `.progress-track { height: 6px }` in the LAN transfer band (`35-lan.html`).
pub const LAN_PROGRESS_H: f32 = 6.;
/// `.progress-track { height: 7px }` in the PureRef import dialog (`37-import-pur.html`).
pub const IMPORT_PROGRESS_H: f32 = 7.;
pub const THUMB_H: f32 = 136.0;
/// `.art-frame svg { viewBox: 0 0 440 240 }`: the home card's small-board drawing space, cropped to the frame (slice).
pub const MINI_W: f32 = 440.;
/// Height of the small-board drawing space (`viewBox` 240).
pub const MINI_H: f32 = 240.;
/// Margin around the board's items inside that space (`rect x="18" y="16"`).
pub const MINI_PAD: f32 = 16.;
/// Corner radius of each small-board tile (`rx="3"`).
pub const MINI_R: f32 = 3.;
/// Card minimum height (`86px`).
pub const CARD_MIN_H: f32 = 86.0;
/// Version graph maximum list height (`300px`).
pub const VERSION_LIST_MAX_H: f32 = 300.0;
/// Width of the edge hover reveal strip in pixels (`14px`).
pub const CHROME_EDGE_TRIGGER: f32 = 14.0;
/// Delay before an unhovered chrome edge hides (`180ms`).
pub const CHROME_EDGE_LEAVE_MS: u64 = 180;
/// Opacity fade duration for auto-hiding chrome (`150ms`).
pub const CHROME_EDGE_FADE_MS: u128 = 150;
/// Version graph row minimum height (`48px`).
pub const VERSION_ROW_MIN_H: f32 = 48.0;
/// Version graph rail width (`24px`).
pub const VERSION_RAIL_W: f32 = 24.0;
/// Version graph dot diameters.
pub const VERSION_DOT_LG: f32 = 11.0;
/// Medium version graph dot diameter.
pub const VERSION_DOT_MD: f32 = 10.0;
/// Small version graph dot diameter.
pub const VERSION_DOT_SM: f32 = 8.0;

/// `website/styles.css` `.brand img` wordmark aspect ratio (`miref-wordmark.svg` `viewBox="0 0 326 96"`).
pub const BRAND_WORDMARK_RATIO: f32 = 326.0 / 96.0;
/// Home brand row wordmark height (`tokens.css` `--ctl-h`: `30px`, scaled from `website/styles.css` `.brand img`).
pub const BRAND_WORDMARK_H: f32 = CTL_H;
/// Home brand row wordmark width keeping `miref-wordmark.svg` `326:96` ratio.
pub const BRAND_WORDMARK_W: f32 = BRAND_WORDMARK_H * BRAND_WORDMARK_RATIO;
/// About dialog hero wordmark height (`website/styles.css` `.brand img { height: 36px }`, `122x36`).
pub const BRAND_HERO_WORDMARK_H: f32 = 36.0;
/// About dialog hero wordmark width keeping `miref-wordmark.svg` `326:96` ratio.
pub const BRAND_HERO_WORDMARK_W: f32 = BRAND_HERO_WORDMARK_H * BRAND_WORDMARK_RATIO;
/// Top-bar and gallery square app mark size (`tokens.css` `.studio-mark`: `24px`, matching `AVATAR_SM`).
pub const BRAND_MARK_SIZE: f32 = AVATAR_SM;
/// Settings accent preset swatch outer button size (`26px`, matching `--ctl-sm`).
pub const ACCENT_SWATCH_SIZE: f32 = CTL_SM;
/// Settings accent preset swatch inner ring gap (`2px`).
pub const ACCENT_SWATCH_PAD: f32 = SPACE_2;
/// Settings accent swatch row gap (`6px`).
pub const ACCENT_SWATCH_GAP: f32 = SPACE_6;

/// Disabled control opacity (`.menu-row.is-disabled`).
pub const OPACITY_DISABLED: f32 = 0.42;
/// Pressed control opacity.
pub const OPACITY_PRESSED: f32 = 0.85;

#[cfg(test)]
mod tests {
    #[test]
    fn traffic_light_clearance_matches_native_lights() {
        // top-left island content starts at 14 (left) + 1 (border) + 4 (padding)
        assert!(19.0 + traffic_light_clear_w(crate::Platform::Mac) >= TRAFFIC_LIGHT_RIGHT_X + 8.0);
        assert!(19.0 + traffic_light_clear_w(crate::Platform::Mac) <= TRAFFIC_LIGHT_RIGHT_X + 14.0);
        assert_eq!(traffic_light_clear_w(crate::Platform::Windows), 0.0);
    }

    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[derive(Debug, PartialEq)]
    enum TokenVal {
        Color(u32),
        Px(f32),
        Shadows(Vec<Shadow>),
        Font(&'static str),
    }

    fn parse_hex_color(s: &str) -> u32 {
        let hex = s.trim().strip_prefix('#').expect("hex colour starts with #");
        let (r, g, b, a) = match hex.len() {
            6 => (
                u8::from_str_radix(&hex[0..2], 16).unwrap(),
                u8::from_str_radix(&hex[2..4], 16).unwrap(),
                u8::from_str_radix(&hex[4..6], 16).unwrap(),
                255u8,
            ),
            8 => (
                u8::from_str_radix(&hex[0..2], 16).unwrap(),
                u8::from_str_radix(&hex[2..4], 16).unwrap(),
                u8::from_str_radix(&hex[4..6], 16).unwrap(),
                u8::from_str_radix(&hex[6..8], 16).unwrap(),
            ),
            _ => panic!("unexpected hex colour: {s}"),
        };
        u32::from_be_bytes([r, g, b, a])
    }

    fn parse_rgba_color(s: &str) -> u32 {
        let inner = s
            .trim()
            .strip_prefix("rgba(")
            .and_then(|v| v.strip_suffix(')'))
            .expect("rgba(...) syntax");
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        assert_eq!(parts.len(), 4, "rgba needs 4 components: {s}");
        let r: u8 = parts[0].parse().unwrap();
        let g: u8 = parts[1].parse().unwrap();
        let b: u8 = parts[2].parse().unwrap();
        let a_f: f64 = parts[3].parse().unwrap();
        let a = (a_f * 255.0).round().clamp(0.0, 255.0) as u8;
        u32::from_be_bytes([r, g, b, a])
    }

    fn parse_color(s: &str) -> u32 {
        let t = s.trim();
        if t.starts_with('#') {
            parse_hex_color(t)
        } else {
            parse_rgba_color(t)
        }
    }

    fn parse_px(s: &str) -> f32 {
        s.trim()
            .strip_suffix("px")
            .unwrap_or(s.trim())
            .parse::<f32>()
            .unwrap_or_else(|e| panic!("bad px value {s:?}: {e}"))
    }

    fn split_top_level_commas(s: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut depth = 0usize;
        let mut start = 0usize;
        for (idx, ch) in s.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    out.push(s[start..idx].trim());
                    start = idx + 1;
                }
                _ => {}
            }
        }
        out.push(s[start..].trim());
        out
    }

    fn parse_shadows(s: &str) -> Vec<Shadow> {
        split_top_level_commas(s)
            .into_iter()
            .map(|layer| {
                let (color_start, rest) = if let Some(pos) = layer.find("rgba(") {
                    (pos, layer)
                } else if let Some(pos) = layer.find('#') {
                    (pos, layer)
                } else {
                    panic!("shadow missing colour: {layer}");
                };
                let color = parse_color(&rest[color_start..]);
                let mut tokens: Vec<&str> = rest[..color_start].split_whitespace().collect();
                let inset = tokens.first().copied() == Some("inset");
                if inset {
                    tokens.remove(0);
                }
                let x = parse_px(tokens[0]);
                let y = parse_px(tokens[1]);
                let blur = tokens.get(2).map_or(0.0, |v| parse_px(v));
                let spread = tokens.get(3).map_or(0.0, |v| parse_px(v));
                Shadow { inset, x, y, blur, spread, color }
            })
            .collect()
    }

    fn parse_root_vars(css: &str) -> BTreeMap<String, String> {
        let start = css.find(":root").expect(":root block exists");
        let brace = css[start..].find('{').unwrap() + start + 1;
        let end = css[brace..].find('}').unwrap() + brace;
        let mut vars = BTreeMap::new();
        for line in css[brace..end].lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("--")
                && let Some((name, val)) = rest.split_once(':')
            {
                let value = val.trim().trim_end_matches(';').trim().to_owned();
                vars.insert(format!("--{}", name.trim()), value);
            }
        }
        vars
    }

    #[test]
    fn theme_matches_tokens_css() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/design/final/tokens.css");
        if !path.exists() { eprintln!("skipped: the private design tokens are not in this checkout"); return; }
        let css = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let css_vars = parse_root_vars(&css);

        let expected: BTreeMap<&str, TokenVal> = BTreeMap::from([
            ("--graphite-void", TokenVal::Color(GRAPHITE_VOID)),
            ("--graphite-grid", TokenVal::Color(GRAPHITE_GRID)),
            ("--island-bg", TokenVal::Color(ISLAND_BG)),
            ("--island-solid", TokenVal::Color(ISLAND_SOLID)),
            ("--island-raised", TokenVal::Color(ISLAND_RAISED)),
            ("--island-hover", TokenVal::Color(ISLAND_HOVER)),
            ("--well-bg", TokenVal::Color(WELL_BG)),
            ("--scrim", TokenVal::Color(SCRIM)),
            ("--line", TokenVal::Color(LINE)),
            ("--line-strong", TokenVal::Color(LINE_STRONG)),
            ("--line-soft", TokenVal::Color(LINE_SOFT)),
            ("--spec-top", TokenVal::Shadows(vec![SPEC_TOP])),
            ("--shadow-island", TokenVal::Shadows(SHADOW_ISLAND.to_vec())),
            ("--shadow-dialog", TokenVal::Shadows(SHADOW_DIALOG.to_vec())),
            ("--shadow-popover", TokenVal::Shadows(SHADOW_POPOVER.to_vec())),
            ("--ink-strong", TokenVal::Color(INK_STRONG)),
            ("--ink", TokenVal::Color(INK)),
            ("--muted", TokenVal::Color(MUTED)),
            ("--subtle", TokenVal::Color(SUBTLE)),
            ("--live", TokenVal::Color(LIVE)),
            ("--warn", TokenVal::Color(WARN)),
            ("--danger", TokenVal::Color(DANGER)),
            ("--danger-bg", TokenVal::Color(DANGER_BG)),
            ("--peer-0", TokenVal::Color(PEER_0)),
            ("--peer-1", TokenVal::Color(PEER_1)),
            ("--peer-2", TokenVal::Color(PEER_2)),
            ("--peer-3", TokenVal::Color(PEER_3)),
            ("--peer-4", TokenVal::Color(PEER_4)),
            ("--font-sans", TokenVal::Font(FONT_SANS_STACK)),
            ("--font-mono", TokenVal::Font(FONT_MONO_STACK)),
            ("--text-xs", TokenVal::Px(TEXT_XS)),
            ("--text-sm", TokenVal::Px(TEXT_SM)),
            ("--text-base", TokenVal::Px(TEXT_BASE)),
            ("--text-md", TokenVal::Px(TEXT_MD)),
            ("--text-lg", TokenVal::Px(TEXT_LG)),
            ("--ctl-h", TokenVal::Px(CTL_H)),
            ("--ctl-sm", TokenVal::Px(CTL_SM)),
            ("--r-xs", TokenVal::Px(R_XS)),
            ("--r-sm", TokenVal::Px(R_SM)),
            ("--r-md", TokenVal::Px(R_MD)),
            ("--r-lg", TokenVal::Px(R_LG)),
            ("--r-pill", TokenVal::Px(R_PILL)),
        ]);

        let css_vars: BTreeMap<String, String> = css_vars
            .into_iter()
            .filter(|(name, _)| !name.starts_with("--gold"))
            .collect();
        assert_eq!(
            css_vars.len(),
            expected.len(),
            "tokens.css variable count differs from theme.rs constants"
        );
        for (name, raw) in &css_vars {
            let rust_val = expected
                .get(name.as_str())
                .unwrap_or_else(|| panic!("missing Rust constant for CSS variable {name}"));
            match rust_val {
                TokenVal::Color(actual) => {
                    assert_eq!(*actual, parse_color(raw), "colour mismatch for {name} ({raw})");
                }
                TokenVal::Px(actual) => {
                    assert_eq!(*actual, parse_px(raw), "px mismatch for {name} ({raw})");
                }
                TokenVal::Shadows(actual) => {
                    assert_eq!(*actual, parse_shadows(raw), "shadow mismatch for {name} ({raw})");
                }
                TokenVal::Font(actual) => {
                    assert_eq!(*actual, raw.as_str(), "font stack mismatch for {name}");
                }
            }
        }
        assert_eq!(VOID_DARK, 0x1818_18ff);
    }

    #[test]
    fn default_accent_matches_homepage_exact() {
        let p = accent_palette(ACCENT_DEFAULT_HEX);
        assert_eq!(p, AccentPalette::DEFAULT);
        assert_eq!(p.dark.base, 0x7c9c_ffff);
        assert_eq!(p.dark.hover, 0x9bb4_ffff);
        assert_eq!(p.dark.ink, 0x1928_3eff);
        assert_eq!(p.dark.soft, 0x7c9c_ff29);
        assert_eq!(p.dark.soft_hover, 0x7c9c_ff3d);
        assert_eq!(p.dark.border, 0x7c9c_ff57);
        assert_eq!(p.dark.focus_ring, 0x7c9c_ff38);
        assert_eq!(p.light.base, 0x3b5b_dbff);
        assert_eq!(p.light.hover, 0x2f4b_c0ff);
        assert_eq!(p.light.ink, 0xffff_ffff);
        assert_eq!(p.light.soft, 0x3b5b_db24);
        assert_eq!(p.light.soft_hover, 0x3b5b_db38);
        assert_eq!(p.light.border, 0x3b5b_db61);
        assert_eq!(p.light.focus_ring, 0x3b5b_db3d);
        // Case-insensitive and invalid inputs both resolve safely.
        assert_eq!(accent_palette("#7C9CFF"), AccentPalette::DEFAULT);
        assert_eq!(accent_palette("not-a-color"), AccentPalette::DEFAULT);
    }

    #[test]
    fn derived_accent_meets_contrast_and_hover_rules() {
        let samples = [
            "#dca74e", "#5ec48e", "#b094f5", "#e87d9f", "#4dc4cc",
            "#fff59d", "#708090", "#101018", "#ffffff", "#000000", "#00ffff", "#ff4040",
        ];
        for hex in samples {
            let p = accent_palette(hex);
            assert!(
                contrast_ratio(p.dark.base, p.dark.ink) >= 4.5,
                "dark ink contrast < 4.5 for {hex}: {:.2}",
                contrast_ratio(p.dark.base, p.dark.ink),
            );
            assert!(
                contrast_ratio(p.light.base, p.light.ink) >= 4.5,
                "light ink contrast < 4.5 for {hex}: {:.2}",
                contrast_ratio(p.light.base, p.light.ink),
            );
            assert!(
                contrast_ratio(p.light.base, LIGHT_ISLAND_SOLID) >= 3.0,
                "light base contrast on light island < 3.0 for {hex}: {:.2}",
                contrast_ratio(p.light.base, LIGHT_ISLAND_SOLID),
            );
            assert!(
                relative_luminance(p.dark.hover) >= relative_luminance(p.dark.base),
                "dark hover should be lighter for {hex}",
            );
            assert!(
                relative_luminance(p.light.hover) <= relative_luminance(p.light.base),
                "light hover should be darker for {hex}",
            );
            // Soft/border/focus alphas stay identical to the token family.
            assert_eq!(p.dark.soft & 0xff, 0x29);
            assert_eq!(p.dark.soft_hover & 0xff, 0x3d);
            assert_eq!(p.dark.border & 0xff, 0x57);
            assert_eq!(p.dark.focus_ring & 0xff, 0x38);
            assert_eq!(p.light.soft & 0xff, 0x24);
            assert_eq!(p.light.soft_hover & 0xff, 0x38);
            assert_eq!(p.light.border & 0xff, 0x61);
            assert_eq!(p.light.focus_ring & 0xff, 0x3d);
        }
    }

    #[test]
    fn selection_halo_is_a_soft_light_hairline() {
        assert_eq!(selection_halo(ACCENT), SELECTION_HALO);
        assert_eq!(SELECTION_HALO >> 8, 0xff_ffff);
        assert!((SELECTION_HALO & 0xff) < 0xff);
    }
}

/// `11-board-working.html .receded` opacity.
pub const RECEDED_OPACITY: f32 = 0.22;
/// `.receded` background rgba(24, 22, 20, 0.72).
pub const RECEDED_BG: u32 = 0x1816_14b8;
/// `.receded` border rgba(246, 235, 218, 0.05).
pub const RECEDED_LINE: u32 = 0xf6eb_da0d;
/// `.receded` shadow 0 4px 12px rgba(8, 6, 4, 0.24).
pub const SHADOW_RECEDED: [Shadow; 1] = [
    Shadow { inset: false, x: 0., y: 4., blur: 12., spread: 0., color: 0x0806_043d },
];
/// `.drag-ghost` border rgba(246, 235, 218, 0.2).
pub const DRAG_GHOST_LINE: u32 = 0xf6eb_da33;
/// `.drag-ghost` background rgba(246, 235, 218, 0.02).
pub const DRAG_GHOST_BG: u32 = 0xf6eb_da05;
/// `.drag-ghost` border radius 4px.
pub const DRAG_GHOST_RADIUS: f32 = 4.;
/// `.snap-guide-v`, `.snap-guide-h` accent snap guide (`rgba(124, 156, 255, 0.56)`).
pub const DRAG_GUIDE: u32 = 0x7c9c_ff8f;
/// `.snap-guide-v` top and bottom 72px.
pub const DRAG_GUIDE_INSET_Y: f32 = 72.;
/// `.snap-guide-h` left and right 48px.
pub const DRAG_GUIDE_INSET_X: f32 = 48.;
/// `.snap-guide-v`, `.snap-guide-h` line thickness 1px.
pub const DRAG_GUIDE_WIDTH: f32 = 1.;
/// `.drag-hud` top 510px under artwork ending at 500px.
pub const DRAG_HUD_OFFSET: f32 = 10.;
/// `.angle-hud { top: -54px }`: the rotate angle HUD's lift above the item's top edge.
pub const ROTATE_HUD_LIFT: f32 = 54.;
/// `.angle-hud`: conservative width in screen pixels (`-180°` + gap + `Shift snap 15°` + padding) for clearance checks.
pub const ROTATE_HUD_W: f32 = 168.;
/// `.angle-hud strong`: fixed minimum width for `-180°` in 11px mono so changing angles never shift the hint.
pub const ROTATE_HUD_ANGLE_W: f32 = 36.;
/// Pointer clearance radius around the cursor when placing `.angle-hud` during rotation.
pub const ROTATE_HUD_POINTER_PAD: f32 = 20.;
/// Extra padding around the dragged rotate zone when placing `.angle-hud`.
pub const ROTATE_HUD_ZONE_PAD: f32 = 8.;
/// `.drag-active` ring: box-shadow 0 0 0 1.5px var(--gold).
pub const DRAG_ACTIVE_RING: f32 = 1.5;
/// `.drag-hud` background rgba(28, 25, 22, 0.94).
pub const DRAG_HUD_BG: u32 = 0x1c19_16f0;
/// `.mode-pill-quiet` background rgba(31, 28, 25, 0.72).
pub const DRAG_PILL_BG: u32 = 0x1f1c_19b8;
/// `.mode-pill-quiet` bottom 54px.
pub const DRAG_PILL_BOTTOM: f32 = 54.;
/// `.mode-pill-quiet` opacity 0.55.
pub const QUIET_PILL_OPACITY: f32 = 0.55;

/// `25-arrange.html` `.multi-grid` gap, overridden to the approved task's 28 px spacing.
pub const ARRANGE_GAP: f32 = 28.;
/// `24-crop-rotate.html` `.crop-source-dim`: opacity .35 against the canvas.
pub const CROP_DIM: u32 = 0x1715_13a6;
/// `24-crop-rotate.html` `.crop-thirds`: rgba(255,255,255,.24).
pub const CROP_THIRDS: u32 = 0xffff_ff3d;
/// `24-crop-rotate.html` `.crop-corner`: 14 px arms.
pub const CROP_CORNER: f32 = 14.;
/// `24-crop-rotate.html` `.crop-corner`: 3 px border.
pub const CROP_LINE: f32 = 3.;
/// `24-crop-rotate.html` `.crop-edge-bar`: 32 px length.
pub const CROP_EDGE: f32 = 32.;
/// `25-arrange.html` `.multi-bbox`: 16 px inset around content.
pub const MULTI_INSET: f32 = 16.;
/// Unified vertical gap above a selection's top edge (or its top label) for every floating selection toolbar.
pub const SELECTION_TOOL_GAP: f32 = 40.;
/// Screen-space height of a frame or page heading above its top edge (`10-board.html` `.art-heading`: 16px + 9px margin).
pub const CANVAS_HEADING_LIFT: f32 = 25.;

/// `16-selection-text.html` `.text-caret`: #1a140c.
pub const TEXT_CARET: u32 = 0x1a14_0cff;
/// `16-selection-text.html` `.text-caret`: width 1.5px.
pub const TEXT_CARET_W: f32 = 1.5;

/// `25-arrange.html` `.gap-marker`: 22px height.
pub const GAP_BADGE_H: f32 = 22.;

/// `25-arrange.html` `.multi-bbox`: accent multi-selection wash (`rgba(124, 156, 255, 0.025)`).
pub const MULTI_FILL: u32 = 0x7c9c_ff06;

/// `16-selection-text.html` `.note-inspector`: width 286px.
pub const TEXT_INSPECTOR_W: f32 = 286.;
/// `16-selection-text.html` `.color-popover`: width 264px.
pub const TEXT_COLOR_W: f32 = 264.;
/// Shapes popover (Preview-style 2×4 palette): 2×36 px tiles + 4 px gap + 2×8 px padding.
pub const SHAPES_POPOVER_W: f32 = 92.;
/// Side of one shape tile in the Shapes popover.
pub const SHAPE_TILE: f32 = 36.;
/// Icon size inside a shape tile.
pub const SHAPE_ICON: f32 = 20.;
/// `25-arrange.html` `.arrange-dropdown`: width 218px.
pub const ARRANGE_MENU_W: f32 = 218.;
/// `16-selection-text.html` paper swatches, in their approved order.
pub const NOTE_PAPERS: [(&str, &str); 5] = [("#ebd89c", crate::i18n::tr_key("Warm sand")), ("#d6e4dc", crate::i18n::tr_key("Sage mist")),
    ("#d6dfec", crate::i18n::tr_key("Slate paper")), ("#ebd0d4", crate::i18n::tr_key("Blush clay")), ("#2b2724", crate::i18n::tr_key("Charcoal note"))];
/// `16-selection-text.html` `.note-editing`: text colour #241e12.
pub const NOTE_INK_HEX: &str = "#241e12";

/// `16-selection-text.html` `.ch-row`: 28px channel readout column.
pub const COLOR_READOUT_W: f32 = 28.;

/// `25-arrange.html` `.multi-bbox`: 1.5px gold border.
pub const MULTI_STROKE: f32 = 1.5;
/// Stroke width for selection outlines and handles (logical px).
pub const SELECTION_STROKE: f32 = 1.5;
/// Extra stroke width added to a selection halo behind the accent stroke (1 px on each side).
pub const SELECTION_HALO_EXTRA: f32 = 2.0;
/// `25-arrange.html` `.g-handle`: 8px square.
pub const MULTI_HANDLE: f32 = 8.;

/// `24-crop-rotate.html` `.sel-file`: maximum width 164px.
pub const CROP_FILE_W: f32 = 164.;

/// `16-selection-text.html` font and alignment controls: width 168px.
pub const TEXT_FONT_W: f32 = 168.;
/// `16-selection-text.html` note style and text box controls: width 154px.
pub const TEXT_SELECT_W: f32 = 154.;

/// `35-lan.html` `.peer-meta strong`: 12.5px, 600 teammate name.
pub const LAN_PEER_NAME: TextStyle =
    TextStyle { size: 12.5, weight: 600, line_height: 1.3, letter_spacing_em: -0.01, mono: false };

/// `16-selection-text.html` `.note-editing p`: font-size 12px.
pub const NOTE_BODY_SIZE: f64 = 12.;
/// `16-selection-text.html` note outline: 1px when enabled.
pub const NOTE_OUTLINE_W: f64 = 1.;
/// `.signin-card .btn-gold` compact width from `31-share-signed-out.html`.
pub const SIGNIN_BUTTON_W: f32 = 190.;
/// `.live-badge` transparent background from `32-share-owner.html`.
pub const LIVE_LABEL_BG: u32 = 0x0000_0000;
/// `.live-badge` has no visible border in `32-share-owner.html`.
pub const LIVE_LABEL_LINE: u32 = 0x0000_0000;

// ============================================================================
// Stable readout widths & truncation bounds (tokens.css `.tnum` + demo CSS)
// ============================================================================

/// `23-media-player.html` `.video-badge`: min width for `"Playing"` / `"Paused"`.
pub const MEDIA_STATE_W: f32 = 44.0;
/// `23-media-player.html` `.video-badge`: min width for `"0:08 / 0:18"` up to `"59:59 / 59:59"`.
pub const MEDIA_TIME_SPAN_W: f32 = 82.0;
/// `23-media-player.html` `.media-time`: min width for `"0:08"` up to `"59:59"`.
pub const PLAYER_TIME_W: f32 = 38.0;
/// `23-media-player.html` `.media-time`: min width for `"Frame 14/24"` up to `"Frame 999/999"`.
pub const PLAYER_FRAMES_W: f32 = 88.0;
/// `23-media-player.html` `.speed-btn`: min width sized for `"0.25×"`.
pub const PLAYER_SPEED_W: f32 = 52.0;
/// `10-board.html` `.zoom-btn`: min width sized for `"1600%"`.
pub const ZOOM_BTN_W: f32 = 52.0;
/// `14-slideshow.html` `.slide-counter`: min width sized for `"999 of 999"`.
pub const SLIDESHOW_COUNTER_W: f32 = 56.0;
/// `14-slideshow.html` `.slide-hud`: min width for autoplay interval pill (`"10s"`).
pub const SLIDESHOW_INTERVAL_W: f32 = 34.0;
/// `13-overlay-mode.html` `.overlay-hud`: inline opacity slider track width (`72px`).
pub const OVERLAY_SLIDER_W: f32 = 72.0;
/// `13-overlay-mode.html` `.overlay-hud`: min width for opacity percentage readout (`"100%"`).
pub const OVERLAY_OPACITY_W: f32 = 36.0;
/// `21-comments.html` inline reply/edit composer minimum height (`42px`).
pub const COMMENT_INLINE_FIELD_H: f32 = 42.0;
/// `21-comments.html` `.item-comments-panel`: minimum height when clamped to viewport (`240px`).
pub const ITEM_COMMENTS_MIN_H: f32 = 240.0;
/// `15-selection-image.html` `.sel-dims`: min width sized for `"9999 × 9999"`.
pub const SEL_DIMS_MIN_W: f32 = 86.0;
/// `24-crop-rotate.html` `.crop-dim-pill`: min width sized for `"9999 × 9999 px"`.
pub const CROP_BADGE_MIN_W: f32 = 104.0;
/// `24-crop-rotate.html` `.crop-toolbar .mono`: min width sized for `"9999 × 9999"`.
pub const CROP_DIMS_W: f32 = 84.0;
/// `25-arrange.html` `.multi-toolbar`: min width sized for `"999 selected"`.
pub const SEL_COUNT_W: f32 = 80.0;
/// `25-arrange.html` `.gap-marker`: min width sized for `"999 px"`.
pub const GAP_BADGE_MIN_W: f32 = 44.0;
/// `11-board-working.html` `.drag-hud`: min width sized for `"-9999"` X/Y coordinates.
pub const DRAG_COORD_W: f32 = 44.0;
/// `27-busy-update.html` `.busy-pill`: minimum width so changing counts never jiggle the pill.
pub const BUSY_PILL_MIN_W: f32 = 280.0;
/// `27-busy-update.html` `.busy-pill`: maximum width before truncating long filenames.
pub const BUSY_PILL_MAX_W: f32 = 380.0;
/// `37-import-pur.html` `.progress-pct`: min width sized for `"100%"`.
pub const PROGRESS_PCT_W: f32 = 44.0;
/// `37-import-pur.html` `.file-size-pill`: min width sized for `"999.9 MiB"`.
pub const BYTES_BADGE_MIN_W: f32 = 64.0;
/// `35-lan.html` `.transfer-stats`: min width sized for `"999.9 / 999.9 MiB"`.
pub const LAN_BYTES_W: f32 = 110.0;
/// `35-lan.html` `.transfer-stats`: min width sized for `"100%"`.
pub const LAN_PCT_W: f32 = 34.0;
/// `30-versions.html` `.v-delta`: min width sized for `"+999"` / `"−999"`.
pub const VERSION_DELTA_W: f32 = 40.0;
/// `30-versions.html` `.v-hash`: min width sized for 7-character mono hash.
pub const VERSION_HASH_W: f32 = 54.0;
/// `32-share-owner.html` / `35-lan.html` `.band-head span`: min width for `"999 online"` / `"99 waiting"`.
pub const COUNT_META_MIN_W: f32 = 76.0;
/// `35-lan.html` `.peer-pill`: min width for `"99 selected"` / `"Viewing"`.
pub const PEER_ACTIVITY_W: f32 = 76.0;
/// `01-home.html` `.section-note`: min width for `"Showing 4 of 999"`.
pub const SHOWING_COUNT_W: f32 = 96.0;
/// `22-layers.html` `.lp-tab span`: min width for layer/page count.
pub const TAB_COUNT_W: f32 = 18.0;
/// `10-board.html` `.save-pill`: min width sized for `"Saving…"` / `"Saved"`.
pub const SAVE_STATUS_W: f32 = 52.0;
/// `10-board.html` `.board-name-edit`: max width while editing so long names stay clear of top-right island.
pub const TITLE_EDIT_MAX_W: f32 = 320.0;
/// `10-board.html` `.peer-tag`: max width for peer cursor name before ellipsis.
pub const PEER_TAG_MAX_W: f32 = 160.0;
/// `01-home.html` `.account-chip`: max width for user display name before ellipsis.
pub const USER_NAME_MAX_W: f32 = 160.0;
/// `10-board.html` `.page-tab`: max width for one page tab label before ellipsis.
pub const PAGE_TAB_MAX_W: f32 = 128.0;
/// `10-board.html` `.ui3-bl`: max width for the bottom-left page bar before scrolling.
pub const PAGES_BAR_MAX_W: f32 = 420.0;
/// `26-empty-board.html` `.drag-file-chip`: max width for a dragged file name before ellipsis.
pub const DROP_FILE_MAX_W: f32 = 260.0;
/// `tokens.css` `.listbox`: max width for select dropdown list before ellipsis.
pub const SELECT_LIST_MAX_W: f32 = 280.0;
/// Width of the font family list rows (each family drawn in its own typeface).
pub const FONT_LIST_W: f32 = 232.0;
/// `30-versions.html` `.legend-item`: max width for a lane author label before ellipsis.
pub const LANE_TAG_MAX_W: f32 = 112.0;
/// `10-board.html` `.avatar-stack`: max visible peer avatars before `+N` overflow badge.
pub const AVATAR_STACK_MAX: usize = 5;
/// `04-shortcuts.html` `.dialog`: minimum height so filtering shortcuts never collapses the sheet.
pub const SHORTCUTS_MIN_H: f32 = 560.0;
/// Boards modal dialog fixed height so searching never jumps height.
pub const LIBRARY_DIALOG_FIXED_H: f32 = 680.0;

// ============================================================================
// Colour picker spectrum & hue bar (extends `.color-popover` in 16-selection-text.html)
// ============================================================================

/// Colour picker saturation/brightness spectrum height (`112px`, above `.pop-palette` in `16-selection-text.html`).
pub const COLOR_SPECTRUM_H: f32 = 112.0;
/// Colour picker saturation/brightness spectrum corner radius (`6px`, `--r-xs`).
pub const COLOR_SPECTRUM_R: f32 = R_XS;
/// Colour picker horizontal hue bar height (`12px`, beneath the SV spectrum).
pub const COLOR_HUE_H: f32 = 12.0;
/// Colour picker SV and hue thumb diameter (`14px`).
pub const COLOR_MARKER_SIZE: f32 = 14.0;
/// Colour picker RGB channel row height (`20px`, `.ch-row` in `16-selection-text.html`).
pub const COLOR_CHANNEL_H: f32 = 20.0;
/// Colour picker editable RGB channel readout width (`34px`, `.ch-val` in `16-selection-text.html`).
pub const COLOR_CHANNEL_W: f32 = 34.0;
/// Colour picker minimum vertical clearance below a toolbar before flipping the popover above (`390px`).
pub const COLOR_POPOVER_CLEARANCE: f32 = 390.0;
/// Colour picker SV gradient left white stop (`#ffffff`).
pub const COLOR_SPECTRUM_WHITE: u32 = 0xffff_ffff;
/// Colour picker SV gradient bottom black stop (`#000000`).
pub const COLOR_SPECTRUM_BLACK: u32 = 0x0000_00ff;
/// Colour picker SV gradient top transparent stop (`rgba(0, 0, 0, 0)`).
pub const COLOR_SPECTRUM_CLEAR: u32 = 0x0000_0000;
/// Colour picker marker crisp white ring (`#ffffff`).
pub const COLOR_MARKER_RING: u32 = 0xffff_ffff;
/// Colour picker marker outer dark outline for visibility on light colours (`rgba(0, 0, 0, 0.55)`).
pub const COLOR_MARKER_OUTLINE: u32 = 0x0000_008c;
/// Colour picker marker drop shadow (`0 1px 4px rgba(0, 0, 0, 0.55)`).
pub const SHADOW_COLOR_MARKER: [Shadow; 1] = [
    Shadow { inset: false, x: 0.0, y: 1.0, blur: 4.0, spread: 0.0, color: 0x0000_008c },
];

/// `32-share-owner.html` `.band-head` margin-bottom and `.status-strip` gap (`7px`).
pub const SPACE_7: f32 = 7.0;
/// `32-share-owner.html` `.dialog-body` gap (`15px`).
pub const SPACE_15: f32 = 15.0;
/// `32-share-owner.html` `.link-row .input` and `.invite-form .input` background (`#151311`).
pub const INPUT_DEEP_BG: u32 = 0x1513_11ff;
/// Desktop tab strip background (`#272421`): lighter than the board (`WELL_BG`) so the active tab,
/// which takes the board colour, stands out and reads as joined to the board (Chrome-style).
pub const TAB_STRIP_BG: u32 = 0x2724_21ff;
/// `32-share-owner.html` `.link-row .input`: 11.5px monospace board link text.
pub const TYPE_MONO_LINK: TextStyle =
    TextStyle { size: 11.5, weight: 400, line_height: 1.4, letter_spacing_em: 0.0, mono: true };
/// `32-share-owner.html` `.person-row:hover` fill (`rgba(246, 235, 218, 0.035)`).
pub const ROW_HOVER_BG: u32 = 0xf6eb_da09;
/// `32-share-owner.html` `.select-trigger`: minimum width (`98px`).
pub const SHARE_SELECT_MIN_W: f32 = 98.0;
/// `03-settings.html` `.pref-row`: 40px minimum including 6px vertical padding.
pub const SETTINGS_ROW_CONTENT_MIN_H: f32 = 28.;
/// `16-selection-text.html` Highlight `.color-well-mini` and Clear: 28px height.
pub const HIGHLIGHT_CONTROL_H: f32 = 28.;
/// `31-share-signed-out.html` `.studio-dialog`: width 560px.
pub const SHARE_SIGNED_OUT_DIALOG_W: f32 = 560.;
/// `33-share-guest-waiting.html` `.studio-dialog`: width 544px.
pub const SHARE_WAIT_DIALOG_W: f32 = 544.;
/// `33-share-guest-waiting.html` `.wait-icon`: 36x36px square icon tile.
pub const WAIT_ICON_SIZE: f32 = 36.;
/// `22-layers.html` `.lp-row.is-indent`: 22px left padding for items grouped under a page.
pub const LAYERS_INDENT_PL: f32 = 22.;

// ============================================================================
// Derived Light Studio tokens (no light palette in docs/design/final/tokens.css;
// derived as warm alabaster/linen counterparts to the dark Studio tokens)
// ============================================================================

/// Derived light equivalent of `--graphite-void`: warm alabaster canvas backdrop (`#f3efe8`).
pub const LIGHT_GRAPHITE_VOID: u32 = 0xf3ef_e8ff;
/// Canvas backdrop in light mode, aliased to [`LIGHT_GRAPHITE_VOID`].
pub const VOID_LIGHT: u32 = LIGHT_GRAPHITE_VOID;
/// Derived light equivalent of `--graphite-grid`: warm umber dot grid (`rgba(36, 30, 22, 0.09)`).
pub const LIGHT_GRAPHITE_GRID: u32 = 0x241e_1617;
/// Derived light equivalent of `--island-bg`: translucent warm ivory island (`rgba(252, 250, 246, 0.94)`).
pub const LIGHT_ISLAND_BG: u32 = 0xfcfa_f6f0;
/// Derived light equivalent of `--island-solid`: opaque warm ivory dialog/card surface (`#fcfaf6`).
pub const LIGHT_ISLAND_SOLID: u32 = 0xfcfa_f6ff;
/// Derived light equivalent of `--island-raised`: raised warm stone control surface (`#efeae0`).
pub const LIGHT_ISLAND_RAISED: u32 = 0xefea_e0ff;
/// Derived light equivalent of `--island-hover`: hovered warm stone control surface (`#e5dfd3`).
pub const LIGHT_ISLAND_HOVER: u32 = 0xe5df_d3ff;
/// Derived light equivalent of `--well-bg`: inset warm linen well & empty board sheet (`#e8e3d9`).
pub const LIGHT_WELL_BG: u32 = 0xe8e3_d9ff;
/// Derived light equivalent of `--scrim`: soft warm charcoal scrim (`rgba(26, 22, 18, 0.36)`).
pub const LIGHT_SCRIM: u32 = 0x1a16_125c;
/// Derived light equivalent of [`MODAL_SCRIM`]: modal dialog backdrop scrim (`rgba(26, 22, 18, 0.42)`).
pub const LIGHT_MODAL_SCRIM: u32 = 0x1a16_126b;
/// Derived light equivalent of `--line`: default warm umber hairline (`rgba(36, 30, 22, 0.12)`).
pub const LIGHT_LINE: u32 = 0x241e_161f;
/// Derived light equivalent of `--line-strong`: emphasized hairline (`rgba(36, 30, 22, 0.22)`).
pub const LIGHT_LINE_STRONG: u32 = 0x241e_1638;
/// Derived light equivalent of `--line-soft`: subtle interior divider (`rgba(36, 30, 22, 0.075)`).
pub const LIGHT_LINE_SOFT: u32 = 0x241e_1613;
/// Derived light equivalent of `--ink-strong`: primary espresso ink (`#1d1915`).
pub const LIGHT_INK_STRONG: u32 = 0x1d19_15ff;
/// Derived light equivalent of `--ink`: default body & control ink (`#342e27`).
pub const LIGHT_INK: u32 = 0x342e_27ff;
/// Derived light equivalent of `--muted`: secondary label & icon ink (`#6a6156`).
pub const LIGHT_MUTED: u32 = 0x6a61_56ff;
/// Derived light equivalent of `--subtle`: placeholder & metadata ink (`#8d8376`).
pub const LIGHT_SUBTLE: u32 = 0x8d83_76ff;
/// CSS `[data-theme="light"] --accent` (`#3b5bdb`): default light accent fill and active ink.
pub const LIGHT_ACCENT: u32 = 0x3b5b_dbff;
/// CSS `[data-theme="light"] --accent-hover` (`#2f4bc0`): default light hovered accent fill.
pub const LIGHT_ACCENT_HOVER: u32 = 0x2f4b_c0ff;
/// Tinted light active control fill (`rgba(59, 91, 219, 0.14)`, same alpha as light soft).
pub const LIGHT_ACCENT_SOFT: u32 = 0x3b5b_db24;
/// Hovered light soft accent fill (`rgba(59, 91, 219, 0.22)`, same alpha as light soft hover).
pub const LIGHT_ACCENT_SOFT_HOVER: u32 = 0x3b5b_db38;
/// Light active control border (`rgba(59, 91, 219, 0.38)`, same alpha as light border).
pub const LIGHT_ACCENT_BORDER: u32 = 0x3b5b_db61;
/// Light focus ring (`rgba(59, 91, 219, 0.24)`, same alpha as light focus ring).
pub const LIGHT_ACCENT_FOCUS_RING: u32 = 0x3b5b_db3d;
/// CSS `[data-theme="light"] --accent-ink` (`#ffffff`): default light ink on solid accent buttons.
pub const LIGHT_ACCENT_INK: u32 = 0xffff_ffff;
/// Derived light equivalent of `--live`: readable jade on light (`#2c8c5e`).
pub const LIGHT_LIVE: u32 = 0x2c8c_5eff;
/// Derived light equivalent of `--warn`: readable ochre warning on light (`#b87c1e`).
pub const LIGHT_WARN: u32 = 0xb87c_1eff;
/// Derived light equivalent of `--danger`: readable coral danger on light (`#c24946`).
pub const LIGHT_DANGER: u32 = 0xc249_46ff;
/// Derived light equivalent of [`LISTBOX_BG`]: dropdown listbox surface (`#fcfaf6`).
pub const LIGHT_LISTBOX_BG: u32 = 0xfcfa_f6ff;
/// Derived light equivalent of [`ISLAND_QUIET_BG`]: quiet translucent island (`rgba(250, 247, 242, 0.90)`).
pub const LIGHT_ISLAND_QUIET_BG: u32 = 0xfaf7_f2e6;
/// Derived light equivalent of [`ISLAND_QUIET_LINE`]: quiet island border (`rgba(36, 30, 22, 0.11)`).
pub const LIGHT_ISLAND_QUIET_LINE: u32 = 0x241e_161c;
/// Derived light equivalent of [`ISLAND_SOLID_FLOAT`]: opaque floating island (`rgba(252, 250, 246, 0.96)`).
pub const LIGHT_ISLAND_SOLID_FLOAT: u32 = 0xfcfa_f6f5;
/// Derived light equivalent of [`MENU_BG`]: dropdown menu fill (`rgba(252, 250, 246, 0.97)`).
pub const LIGHT_MENU_BG: u32 = 0xfcfa_f6f7;
/// Light equivalent of [`TOOLBAR_BG`]: solid light toolbar surface (`#fcfaf6`).
pub const LIGHT_TOOLBAR_BG: u32 = LIGHT_ISLAND_SOLID;
/// Light equivalent of [`TOOLBAR_MENU_BG`]: solid light toolbar menu surface (`#fcfaf6`).
pub const LIGHT_TOOLBAR_MENU_BG: u32 = LIGHT_ISLAND_SOLID;
/// Light equivalent of [`TOOLBAR_LINE`].
pub const LIGHT_TOOLBAR_LINE: u32 = LIGHT_LINE_STRONG;
/// Light equivalent of [`TOOLBAR_CTL_BG`].
pub const LIGHT_TOOLBAR_CTL_BG: u32 = LIGHT_ISLAND_RAISED;
/// Light equivalent of [`TOOLBAR_CTL_HOVER_BG`].
pub const LIGHT_TOOLBAR_CTL_HOVER_BG: u32 = LIGHT_ISLAND_HOVER;
/// Light equivalent of [`TOOLBAR_CTL_LINE`].
pub const LIGHT_TOOLBAR_CTL_LINE: u32 = LIGHT_LINE;
/// Light equivalent of [`TOOLBAR_DIVIDER`].
pub const LIGHT_TOOLBAR_DIVIDER: u32 = LIGHT_LINE;
/// Light equivalent of [`TOOLBAR_INK`].
pub const LIGHT_TOOLBAR_INK: u32 = LIGHT_INK_STRONG;
/// Light equivalent of [`TOOLBAR_INK_SUBTLE`].
pub const LIGHT_TOOLBAR_INK_SUBTLE: u32 = LIGHT_MUTED;
/// Derived light equivalent of [`PRESENCE_OFFLINE`]: offline dot (`#a69d92`).
pub const LIGHT_PRESENCE_OFFLINE: u32 = 0xa69d_92ff;
/// Derived light equivalent of [`PRESENCE_RING`]: presence ring (`#fcfaf6`).
pub const LIGHT_PRESENCE_RING: u32 = 0xfcfa_f6ff;
/// Derived light equivalent of [`SLIDER_TRACK_BG`]: slider track (`rgba(36, 30, 22, 0.14)`).
pub const LIGHT_SLIDER_TRACK_BG: u32 = 0x241e_1624;
/// Derived light equivalent of [`KBD_BOX_BG`]: keycap fill (`rgba(36, 30, 22, 0.06)`).
pub const LIGHT_KBD_BOX_BG: u32 = 0x241e_160f;
/// Derived light equivalent of [`TAG_CHIP_BG`]: tag chip fill (`rgba(36, 30, 22, 0.07)`).
pub const LIGHT_TAG_CHIP_BG: u32 = 0x241e_1612;
/// Derived light equivalent of [`CARD_FRAME_BG`]: thumbnail card frame (`#ebe6dc`).
pub const LIGHT_CARD_FRAME_BG: u32 = 0xebe6_dcff;
/// Derived light equivalent of [`BADGE_OVERLAY_BG`]: overlay chip (`rgba(252, 250, 246, 0.90)`).
pub const LIGHT_BADGE_OVERLAY_BG: u32 = 0xfcfa_f6e6;
/// Derived light equivalent of [`BADGE_OVERLAY_LINE`]: overlay chip border (`rgba(36, 30, 22, 0.16)`).
pub const LIGHT_BADGE_OVERLAY_LINE: u32 = 0x241e_1629;
/// Derived light equivalent of [`SWATCH_BORDER`]: swatch border (`rgba(36, 30, 22, 0.18)`).
pub const LIGHT_SWATCH_BORDER: u32 = 0x241e_162e;
/// Derived light equivalent of [`WIN_DOT`] and [`OVERLAY_FRAME_LINE`]: window dot & overlay edge (`rgba(36, 30, 22, 0.20)`).
pub const LIGHT_WIN_DOT: u32 = 0x241e_1633;
/// Derived light equivalent of [`MEDIA_BADGE_BG`]: media readout badge (`rgba(252, 250, 246, 0.88)`).
pub const LIGHT_MEDIA_BADGE_BG: u32 = 0xfcfa_f6e0;
/// Derived light equivalent of [`OVERLAY_FRAME_BG`]: overlay wash (`rgba(243, 239, 232, 0.14)`).
pub const LIGHT_OVERLAY_FRAME_BG: u32 = 0xf3ef_e824;
/// Derived light equivalent of [`DANGER_BG`]: subtle danger tint (`rgba(194, 73, 70, 0.12)`).
pub const LIGHT_DANGER_BG: u32 = 0xc249_461f;
/// Derived light equivalent of [`DANGER_BORDER`]: danger outline (`rgba(194, 73, 70, 0.32)`).
pub const LIGHT_DANGER_BORDER: u32 = 0xc249_4652;
/// Derived light equivalent of [`MULTI_FILL`]: multi-selection bounding wash (`rgba(59, 91, 219, 0.08)`).
pub const LIGHT_MULTI_FILL: u32 = 0x3b5b_db14;
/// Derived light equivalent of [`DRAG_GUIDE`]: alignment snap guide (`rgba(59, 91, 219, 0.52)`).
pub const LIGHT_DRAG_GUIDE: u32 = 0x3b5b_db85;
/// Derived light equivalent of [`RECEDED_BG`]: receded island (`rgba(248, 244, 238, 0.78)`).
pub const LIGHT_RECEDED_BG: u32 = 0xf8f4_eec7;
/// Derived light equivalent of [`RECEDED_LINE`]: receded border (`rgba(36, 30, 22, 0.07)`).
pub const LIGHT_RECEDED_LINE: u32 = 0x241e_1612;
/// Derived light equivalent of [`DRAG_GHOST_LINE`]: drag ghost border (`rgba(36, 30, 22, 0.24)`).
pub const LIGHT_DRAG_GHOST_LINE: u32 = 0x241e_163d;
/// Derived light equivalent of [`DRAG_GHOST_BG`]: drag ghost wash (`rgba(36, 30, 22, 0.03)`).
pub const LIGHT_DRAG_GHOST_BG: u32 = 0x241e_1608;
/// Derived light equivalent of [`DRAG_HUD_BG`]: drag HUD fill (`rgba(252, 250, 246, 0.96)`).
pub const LIGHT_DRAG_HUD_BG: u32 = 0xfcfa_f6f5;
/// Derived light equivalent of [`DRAG_PILL_BG`]: quiet snap pill (`rgba(248, 244, 238, 0.85)`).
pub const LIGHT_DRAG_PILL_BG: u32 = 0xf8f4_eed9;
/// Derived light equivalent of [`HIGHLIGHT_CHIP_BG`]: comment highlight chip (`rgba(252, 250, 246, 0.92)`).
pub const LIGHT_HIGHLIGHT_CHIP_BG: u32 = 0xfcfa_f6eb;
/// Derived light equivalent of [`PEER_CURSOR_EDGE`]: peer arrow stroke (`#fcfaf6`).
pub const LIGHT_PEER_CURSOR_EDGE: u32 = 0xfcfa_f6ff;
/// Derived light equivalent of [`CANVAS_HEADING`]: frame/page label ink (`rgba(36, 30, 22, 0.56)`).
pub const LIGHT_CANVAS_HEADING: u32 = 0x241e_168f;
/// Derived light equivalent of [`CANVAS_SWATCH_FOOT`]: swatch label foot (`#faf7f2`).
pub const LIGHT_CANVAS_SWATCH_FOOT: u32 = 0xfaf7_f2ff;
/// Derived light equivalent of [`CROP_DIM`]: crop outer scrim (`rgba(26, 22, 18, 0.45)`).
pub const LIGHT_CROP_DIM: u32 = 0x1a16_1273;
/// Derived light equivalent of [`INPUT_DEEP_BG`]: deep input well (`#e2dcd0`).
pub const LIGHT_INPUT_DEEP_BG: u32 = 0xe2dc_d0ff;
/// Light equivalent of [`TAB_STRIP_BG`] (`#d8d1c4`): darker than `LIGHT_WELL_BG`.
pub const LIGHT_TAB_STRIP_BG: u32 = 0xd8d1_c4ff;
/// Derived light equivalent of [`ROW_HOVER_BG`]: table/person row hover (`rgba(36, 30, 22, 0.045)`).
pub const LIGHT_ROW_HOVER_BG: u32 = 0x241e_160b;
/// Derived light equivalent of [`SPEC_TOP`] colour: subtle white top rim (`rgba(255, 255, 255, 0.72)`).
pub const LIGHT_SPEC_TOP_COLOR: u32 = 0xffff_ffb8;

/// One theme mode's resolved accent tokens (`0xRRGGBBAA`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccentMode {
    /// Primary accent fill and active ink (`--accent`).
    pub base: u32,
    /// Hovered primary accent button fill (`--accent-hover`).
    pub hover: u32,
    /// Tinted active control fill (`--accent-soft`).
    pub soft: u32,
    /// Hovered soft accent fill (`--accent-soft-hover`).
    pub soft_hover: u32,
    /// Active control border (`--accent-border`).
    pub border: u32,
    /// Focus ring shadow colour (`--accent-focus-ring`).
    pub focus_ring: u32,
    /// Contrasting ink on solid accent buttons (`--accent-ink`).
    pub ink: u32,
    /// Alignment snap guide colour.
    pub drag_guide: u32,
    /// Multi-selection bounding box translucent fill.
    pub multi_fill: u32,
}

/// Complete dark and light Studio accent palette resolved at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccentPalette {
    /// Dark Studio accent tokens.
    pub dark: AccentMode,
    /// Light Studio accent tokens.
    pub light: AccentMode,
}

impl AccentPalette {
    /// Exact default homepage accent palette (`website/styles.css` dark + light `--accent*`).
    pub const DEFAULT: Self = Self {
        dark: AccentMode {
            base: ACCENT,
            hover: ACCENT_HOVER,
            soft: ACCENT_SOFT,
            soft_hover: ACCENT_SOFT_HOVER,
            border: ACCENT_BORDER,
            focus_ring: ACCENT_FOCUS_RING,
            ink: ACCENT_INK,
            drag_guide: DRAG_GUIDE,
            multi_fill: MULTI_FILL,
        },
        light: AccentMode {
            base: LIGHT_ACCENT,
            hover: LIGHT_ACCENT_HOVER,
            soft: LIGHT_ACCENT_SOFT,
            soft_hover: LIGHT_ACCENT_SOFT_HOVER,
            border: LIGHT_ACCENT_BORDER,
            focus_ring: LIGHT_ACCENT_FOCUS_RING,
            ink: LIGHT_ACCENT_INK,
            drag_guide: LIGHT_DRAG_GUIDE,
            multi_fill: LIGHT_MULTI_FILL,
        },
    };
}

const DARK_ACCENT_INK_PREFERRED: u32 = 0x1412_10ff;
const PURE_BLACK: u32 = 0x0000_00ff;
const PURE_WHITE: u32 = 0xffff_ffff;

fn channel_linear(c: u8) -> f64 {
    let s = c as f64 / 255.0;
    if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
}

/// WCAG 2.1 relative luminance (`0.0..=1.0`) of an `0xRRGGBBAA` colour.
pub fn relative_luminance(rgba: u32) -> f64 {
    let r = channel_linear(((rgba >> 24) & 0xff) as u8);
    let g = channel_linear(((rgba >> 16) & 0xff) as u8);
    let b = channel_linear(((rgba >> 8) & 0xff) as u8);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2.1 contrast ratio (`1.0..=21.0`) between two `0xRRGGBBAA` colours.
pub fn contrast_ratio(a: u32, b: u32) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Soft light hairline behind a selection accent stroke: it keeps outlines and handles readable
/// on fills that match the accent (blue, mid-grey) without the heavy black rim a solid halo gives.
pub fn selection_halo(_accent: u32) -> u32 {
    SELECTION_HALO
}

/// Translucent white (~60 %) for [`selection_halo`].
pub const SELECTION_HALO: u32 = 0xffff_ff99;
/// Selection handle fill: white squares with an accent rim, readable on any background.
pub const SELECTION_HANDLE_FILL: u32 = 0xffff_ffff;

fn with_alpha(rgb_rgba: u32, alpha: u32) -> u32 {
    (rgb_rgba & 0xffff_ff00) | (alpha & 0xff)
}

fn mix_rgb(base: u32, target: [u8; 3], amount: f64) -> u32 {
    let t = amount.clamp(0.0, 1.0);
    let r = ((base >> 24) & 0xff) as f64;
    let g = ((base >> 16) & 0xff) as f64;
    let b = ((base >> 8) & 0xff) as f64;
    let blend = |a: f64, b: u8| (a + (b as f64 - a) * t).round().clamp(0.0, 255.0) as u8;
    u32::from_be_bytes([blend(r, target[0]), blend(g, target[1]), blend(b, target[2]), 0xff])
}

fn pick_contrast_ink(bg: u32) -> u32 {
    let c_dark = contrast_ratio(bg, DARK_ACCENT_INK_PREFERRED);
    let c_white = contrast_ratio(bg, PURE_WHITE);
    if c_white >= c_dark && c_white >= 4.5 {
        PURE_WHITE
    } else if c_dark >= 4.5 {
        DARK_ACCENT_INK_PREFERRED
    } else if c_white >= 4.5 {
        PURE_WHITE
    } else {
        // Pure black always achieves >= 4.58:1 whenever pure white is < 4.5:1.
        PURE_BLACK
    }
}

fn darken_for_light_island(base: u32) -> u32 {
    if contrast_ratio(base, LIGHT_ISLAND_SOLID) >= 3.0 {
        return base;
    }
    let rgb = [((base >> 24) & 0xff) as u8, ((base >> 16) & 0xff) as u8, ((base >> 8) & 0xff) as u8];
    let hsv = crate::color::rgb_to_hsv(rgb, 0.0);
    let target_s = if hsv.s > 0.05 { (hsv.s * 1.12).min(1.0) } else { hsv.s };
    let candidate_at = |v: f32| {
        let s = if hsv.s > 0.05 {
            let progress = if hsv.v > 1e-4 { (1.0 - v / hsv.v).clamp(0.0, 1.0) } else { 1.0 };
            hsv.s + (target_s - hsv.s) * progress
        } else {
            hsv.s
        };
        crate::color::rgb_u32(crate::color::hsv_to_rgb(crate::color::Hsv { h: hsv.h, s, v }))
    };
    let mut lo = 0.0_f32;
    let mut hi = hsv.v;
    let mut best = PURE_BLACK;
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        let c = candidate_at(mid);
        if contrast_ratio(c, LIGHT_ISLAND_SOLID) >= 3.0 {
            best = c;
            lo = mid;
        } else {
            hi = mid;
        }
    }
    best
}

/// Derive a complete dark + light [`AccentPalette`] from one chosen accent hex (`#rrggbb` or `#rgb`).
///
/// The default homepage accent (`#7c9cff`) returns the exact homepage palette verbatim.
pub fn accent_palette(hex: &str) -> AccentPalette {
    let Some(parsed) = parse_hex_rgba(hex) else {
        return AccentPalette::DEFAULT;
    };
    accent_palette_for_rgba(parsed)
}

/// Derive a complete dark + light [`AccentPalette`] from an `0xRRGGBBAA` base colour.
pub fn accent_palette_for_rgba(rgba: u32) -> AccentPalette {
    let dark_base = with_alpha(rgba, 0xff);
    if dark_base == ACCENT {
        return AccentPalette::DEFAULT;
    }
    let dark_hover = mix_rgb(dark_base, [255, 255, 255], 0.16);
    let dark_ink = pick_contrast_ink(dark_base);

    let light_base = darken_for_light_island(dark_base);
    let light_hover = mix_rgb(light_base, [0, 0, 0], 0.14);
    let light_ink = pick_contrast_ink(light_base);

    AccentPalette {
        dark: AccentMode {
            base: dark_base,
            hover: dark_hover,
            soft: with_alpha(dark_base, ACCENT_SOFT & 0xff),
            soft_hover: with_alpha(dark_base, ACCENT_SOFT_HOVER & 0xff),
            border: with_alpha(dark_base, ACCENT_BORDER & 0xff),
            focus_ring: with_alpha(dark_base, ACCENT_FOCUS_RING & 0xff),
            ink: dark_ink,
            drag_guide: with_alpha(dark_base, DRAG_GUIDE & 0xff),
            multi_fill: with_alpha(dark_base, MULTI_FILL & 0xff),
        },
        light: AccentMode {
            base: light_base,
            hover: light_hover,
            soft: with_alpha(light_base, LIGHT_ACCENT_SOFT & 0xff),
            soft_hover: with_alpha(light_base, LIGHT_ACCENT_SOFT_HOVER & 0xff),
            border: with_alpha(light_base, LIGHT_ACCENT_BORDER & 0xff),
            focus_ring: with_alpha(light_base, LIGHT_ACCENT_FOCUS_RING & 0xff),
            ink: light_ink,
            drag_guide: with_alpha(light_base, LIGHT_DRAG_GUIDE & 0xff),
            multi_fill: with_alpha(light_base, LIGHT_MULTI_FILL & 0xff),
        },
    }
}

/// Resolve a dark Studio UI token (`0xRRGGBBAA`) into its active theme colour with the default accent.
pub fn resolve_color(dark_token: u32, light: bool) -> u32 {
    resolve_color_with(dark_token, light, &AccentPalette::DEFAULT)
}

/// Resolve a dark Studio UI token (`0xRRGGBBAA`) into its active theme colour for `light` and `accent`.
pub fn resolve_color_with(dark_token: u32, light: bool, accent: &AccentPalette) -> u32 {
    let mode = if light { accent.light } else { accent.dark };
    match dark_token {
        ACCENT => return mode.base,
        ACCENT_HOVER => return mode.hover,
        ACCENT_SOFT => return mode.soft,
        ACCENT_SOFT_HOVER => return mode.soft_hover,
        ACCENT_BORDER => return mode.border,
        ACCENT_FOCUS_RING => return mode.focus_ring,
        ACCENT_INK => return mode.ink,
        DRAG_GUIDE => return mode.drag_guide,
        MULTI_FILL => return mode.multi_fill,
        LIVE_ON_ACCENT => return if is_dark_color(mode.ink) { LIVE_ON_ACCENT } else { LIVE },
        _ => {}
    }
    if !light {
        return dark_token;
    }
    match dark_token {
        GRAPHITE_VOID => LIGHT_GRAPHITE_VOID,
        GRAPHITE_GRID => LIGHT_GRAPHITE_GRID,
        ISLAND_BG => LIGHT_ISLAND_BG,
        ISLAND_SOLID => LIGHT_ISLAND_SOLID,
        ISLAND_RAISED => LIGHT_ISLAND_RAISED,
        ISLAND_HOVER => LIGHT_ISLAND_HOVER,
        WELL_BG => LIGHT_WELL_BG,
        SCRIM => LIGHT_SCRIM,
        MODAL_SCRIM => LIGHT_MODAL_SCRIM,
        LINE => LIGHT_LINE,
        LINE_STRONG => LIGHT_LINE_STRONG,
        LINE_SOFT => LIGHT_LINE_SOFT,
        INK_STRONG => LIGHT_INK_STRONG,
        INK => LIGHT_INK,
        MUTED => LIGHT_MUTED,
        SUBTLE => LIGHT_SUBTLE,
        LIVE => LIGHT_LIVE,
        WARN => LIGHT_WARN,
        DANGER => LIGHT_DANGER,
        DANGER_BG => LIGHT_DANGER_BG,
        DANGER_BORDER => LIGHT_DANGER_BORDER,
        LISTBOX_BG => LIGHT_LISTBOX_BG,
        ISLAND_QUIET_BG => LIGHT_ISLAND_QUIET_BG,
        ISLAND_QUIET_LINE => LIGHT_ISLAND_QUIET_LINE,
        ISLAND_SOLID_FLOAT => LIGHT_ISLAND_SOLID_FLOAT,
        MENU_BG => LIGHT_MENU_BG,
        TOOLBAR_BG => LIGHT_TOOLBAR_BG,
        TOOLBAR_MENU_BG => LIGHT_TOOLBAR_MENU_BG,
        TOOLBAR_LINE => LIGHT_TOOLBAR_LINE,
        TOOLBAR_CTL_BG => LIGHT_TOOLBAR_CTL_BG,
        TOOLBAR_CTL_HOVER_BG => LIGHT_TOOLBAR_CTL_HOVER_BG,
        TOOLBAR_CTL_LINE => LIGHT_TOOLBAR_CTL_LINE,
        TOOLBAR_DIVIDER => LIGHT_TOOLBAR_DIVIDER,
        TOOLBAR_INK => LIGHT_TOOLBAR_INK,
        TOOLBAR_INK_SUBTLE => LIGHT_TOOLBAR_INK_SUBTLE,
        PRESENCE_OFFLINE => LIGHT_PRESENCE_OFFLINE,
        PRESENCE_RING => LIGHT_PRESENCE_RING,
        SLIDER_TRACK_BG => LIGHT_SLIDER_TRACK_BG,
        KBD_BOX_BG => LIGHT_KBD_BOX_BG,
        TAG_CHIP_BG => LIGHT_TAG_CHIP_BG,
        CARD_FRAME_BG => LIGHT_CARD_FRAME_BG,
        BADGE_OVERLAY_BG => LIGHT_BADGE_OVERLAY_BG,
        BADGE_OVERLAY_LINE => LIGHT_BADGE_OVERLAY_LINE,
        SWATCH_BORDER => LIGHT_SWATCH_BORDER,
        WIN_DOT => LIGHT_WIN_DOT,
        MEDIA_BADGE_BG => LIGHT_MEDIA_BADGE_BG,
        OVERLAY_FRAME_BG => LIGHT_OVERLAY_FRAME_BG,
        RECEDED_BG => LIGHT_RECEDED_BG,
        RECEDED_LINE => LIGHT_RECEDED_LINE,
        DRAG_GHOST_LINE => LIGHT_DRAG_GHOST_LINE,
        DRAG_GHOST_BG => LIGHT_DRAG_GHOST_BG,
        DRAG_HUD_BG => LIGHT_DRAG_HUD_BG,
        DRAG_PILL_BG => LIGHT_DRAG_PILL_BG,
        HIGHLIGHT_CHIP_BG => LIGHT_HIGHLIGHT_CHIP_BG,
        CANVAS_HEADING => LIGHT_CANVAS_HEADING,
        CANVAS_SWATCH_FOOT => LIGHT_CANVAS_SWATCH_FOOT,
        CROP_DIM => LIGHT_CROP_DIM,
        INPUT_DEEP_BG => LIGHT_INPUT_DEEP_BG,
        TAB_STRIP_BG => LIGHT_TAB_STRIP_BG,
        ROW_HOVER_BG => LIGHT_ROW_HOVER_BG,
        WIN_CAPTION_HOVER_BG => LIGHT_WIN_CAPTION_HOVER_BG,
        WIN_CAPTION_ACTIVE_BG => LIGHT_WIN_CAPTION_ACTIVE_BG,
        _ => dark_token,
    }
}

/// Resolve a [`Shadow`] layer for light or dark Studio appearance using the default accent.
pub fn resolve_shadow(shadow: Shadow, light: bool) -> Shadow {
    resolve_shadow_with(shadow, light, &AccentPalette::DEFAULT)
}

/// Resolve a [`Shadow`] layer for light or dark Studio appearance and the active runtime accent.
pub fn resolve_shadow_with(shadow: Shadow, light: bool, accent: &AccentPalette) -> Shadow {
    if shadow.color == ACCENT_FOCUS_RING {
        let mode = if light { accent.light } else { accent.dark };
        return Shadow { color: mode.focus_ring, ..shadow };
    }
    if !light {
        return shadow;
    }
    if shadow.inset && shadow.color == SPEC_TOP.color {
        return Shadow { color: LIGHT_SPEC_TOP_COLOR, ..shadow };
    }
    let a = ((shadow.color & 0xff) as f32 * 0.28).round().clamp(0.0, 255.0) as u32;
    Shadow { color: 0x241e_1600 | a, ..shadow }
}

/// Parse `#rgb`, `#rrggbb`, or `#rrggbbaa` into `0xRRGGBBAA`.
pub fn parse_hex_rgba(value: &str) -> Option<u32> {
    let hex = value.trim().strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        3 => {
            let (r, g, b) = ((n >> 8) & 15, (n >> 4) & 15, n & 15);
            Some((r * 17) << 24 | (g * 17) << 16 | (b * 17) << 8 | 255)
        }
        6 => Some((n << 8) | 255),
        8 => Some(n),
        _ => None,
    }
}

/// Format an opaque `0xRRGGBBAA` colour as `#rrggbb`.
pub fn format_hex_rgb(rgba: u32) -> String {
    format!("#{:06x}", rgba >> 8)
}

/// Return whether a `0xRRGGBBAA` colour has dark perceived luminance (for grid/contrast selection).
pub fn is_dark_color(rgba: u32) -> bool {
    let r = ((rgba >> 24) & 255) as f64;
    let g = ((rgba >> 16) & 255) as f64;
    let b = ((rgba >> 8) & 255) as f64;
    0.299 * r + 0.587 * g + 0.114 * b < 128.0
}

// ============================================================================
// PureRef appearance presets (`Alt+1`–`Alt+7`) and application opacity
// ============================================================================

/// Lowest application opacity in percent: a fully clear window could not be found again.
pub const MIN_APP_OPACITY: i64 = 10;
/// Step applied by Decrease/Increase application opacity (`⇧⌘-` / `⇧⌘+`), in percent.
pub const APP_OPACITY_STEP: i64 = 10;

/// The concrete appearance one PureRef preset applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppearancePreset {
    /// `theme` setting value (`"dark"` or `"light"`).
    pub theme: &'static str,
    /// Accent colour hex written to `accentColor`.
    pub accent: &'static str,
    /// Canvas background hex written to `canvasBackground`; empty keeps the theme default.
    pub background: &'static str,
    /// Application opacity percentage written to `appOpacity`.
    pub opacity: i64,
}

/// Appearance values for a PureRef preset (`⌥1` Dark, `⌥2` Light, `⌥3` Glass, `⌥4`–`⌥7` Custom 1–4).
///
/// The custom presets ship with factory colour schemes: MiRef has no preset editor yet, so they
/// select a complete look instead of saving one.
pub const fn appearance_preset(preset: ThemePreset) -> AppearancePreset {
    match preset {
        ThemePreset::Dark => AppearancePreset { theme: "dark", accent: ACCENT_DEFAULT_HEX, background: "", opacity: 100 },
        ThemePreset::Light => AppearancePreset { theme: "light", accent: ACCENT_DEFAULT_HEX, background: "", opacity: 100 },
        // PureRef's Glass preset makes the application see-through; desktop window alpha does that.
        ThemePreset::Glass => AppearancePreset { theme: "dark", accent: "#8fb8ff", background: "#0b0e12", opacity: 80 },
        ThemePreset::Custom1 => AppearancePreset { theme: "dark", accent: "#dca74e", background: "#1a1510", opacity: 100 },
        ThemePreset::Custom2 => AppearancePreset { theme: "light", accent: "#4dc4cc", background: "", opacity: 100 },
        ThemePreset::Custom3 => AppearancePreset { theme: "dark", accent: "#5ec48e", background: "#0e1512", opacity: 100 },
        ThemePreset::Custom4 => AppearancePreset { theme: "dark", accent: "#b094f5", background: "#14111a", opacity: 100 },
    }
}

/// Apply a PureRef appearance preset, persist it, and reapply the window alpha.
pub fn apply_preset(core: &mut Core, preset: ThemePreset) -> Vec<Effect> {
    let values = appearance_preset(preset);
    // A saved `primary` / `canvasBackground` role override of this preset wins over the factory look.
    let overrides = role_overrides(core, preset);
    let accent = overrides.get("primary").cloned().unwrap_or_else(|| values.accent.to_owned());
    let background = overrides.get("canvasBackground").cloned().unwrap_or_else(|| values.background.to_owned());
    let writes: [(&str, Value); 5] = [
        ("themePreset", Value::Text(preset.slug().into())),
        ("theme", Value::Text(values.theme.into())),
        ("accentColor", Value::Text(accent)),
        ("canvasBackground", Value::Text(background)),
        ("appOpacity", Value::Int(values.opacity)),
    ];
    for (key, value) in writes {
        if let Err(error) = settings::save_key(&*core.store, &mut core.settings, key, value) {
            return vec![Effect::Error(error.to_string())];
        }
    }
    vec![Effect::SettingsChanged, window_effect(core, values.opacity), Effect::View]
}

/// Application opacity percentage (`10..=100`) currently configured; `100` when unset.
pub fn app_opacity(core: &Core) -> i64 {
    match core.settings.get("appOpacity") {
        Some(Value::Int(pct)) => (*pct).clamp(MIN_APP_OPACITY, 100),
        _ => 100,
    }
}

/// Persist an application opacity percentage (clamped) and reapply it to the window.
pub fn set_app_opacity(core: &mut Core, pct: i64) -> Vec<Effect> {
    let next = pct.clamp(MIN_APP_OPACITY, 100);
    if next == app_opacity(core) {
        return Vec::new();
    }
    if let Err(error) =
        settings::save_key(&*core.store, &mut core.settings, "appOpacity", Value::Int(next))
    {
        return vec![Effect::Error(error.to_string())];
    }
    vec![Effect::SettingsChanged, window_effect(core, next), Effect::View]
}

/// Step application opacity up or down by [`APP_OPACITY_STEP`], clamped to `10..=100`.
pub fn step_app_opacity(core: &mut Core, increase: bool) -> Vec<Effect> {
    let current = app_opacity(core);
    let next = if increase {
        current.saturating_add(APP_OPACITY_STEP)
    } else {
        current.saturating_sub(APP_OPACITY_STEP)
    };
    if next == current {
        return Vec::new();
    }
    set_app_opacity(core, next)
}

/// The current window policy with the application opacity applied (`percent` / 100).
///
/// Overlay mode keeps its own opacity control, so an app-opacity change never disturbs it.
fn window_effect(core: &Core, percent: i64) -> Effect {
    let opacity = percent.clamp(0, 100) as f64 / 100.;
    let current = crate::modes::window(core);
    if core.modes.overlay {
        return current;
    }
    match current {
        Effect::Window { level, transparent, click_through, .. } => {
            Effect::Window { level, transparent, click_through, opacity }
        }
        other => other,
    }
}

/// Open the pen colour control for draw mode (`⌘T`): Settings > Canvas.
///
/// The colour row writes `penColor`, which already updates the `draw:pen` tool defaults.
pub fn open_pen_color(core: &mut Core) -> Vec<Effect> {
    core.settings.ui_section = Some("canvas".into());
    core.settings_sub_page = None;
    core.dialog = Some(crate::ui::Panel::Settings);
    core.popover = None;
    vec![Effect::View]
}

// ============================================================================
// 17-role application colours (`#122`) and the Custom 1-4 preset editor (`#121`)
// ============================================================================

/// PureRef's 17 application colour roles, in editor order.
pub const ROLES: [&str; 17] = [
    "canvas", "canvasBackground", "grid", "border", "selection", "text", "textHover", "disabled",
    "menuBackground", "menuBorder", "primary", "secondary", "success", "warning", "error", "scrollbar", "tooltip",
];

/// Normalize `#rgb` / `#rrggbb` to lowercase `#rrggbb`.
pub fn normalize_hex6(value: &str) -> Option<String> {
    let hex = value.trim().strip_prefix('#')?;
    if !matches!(hex.len(), 3 | 6) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let expanded: String = if hex.len() == 3 { hex.chars().flat_map(|c| [c, c]).collect() } else { hex.into() };
    Some(format!("#{expanded}").to_ascii_lowercase())
}

/// Display label of a colour role.
pub fn role_label(role: &str) -> &'static str {
    match role {
        "canvas" => crate::i18n::tr_key("Canvas"),
        "canvasBackground" => crate::i18n::tr_key("Canvas background"),
        "grid" => crate::i18n::tr_key("Grid"),
        "border" => crate::i18n::tr_key("Border"),
        "selection" => crate::i18n::tr_key("Selection"),
        "text" => crate::i18n::tr_key("Text"),
        "textHover" => crate::i18n::tr_key("Text hover"),
        "disabled" => crate::i18n::tr_key("Disabled"),
        "menuBackground" => crate::i18n::tr_key("Menu background"),
        "menuBorder" => crate::i18n::tr_key("Menu border"),
        "primary" => crate::i18n::tr_key("Primary"),
        "secondary" => crate::i18n::tr_key("Secondary"),
        "success" => crate::i18n::tr_key("Success"),
        "warning" => crate::i18n::tr_key("Warning"),
        "error" => crate::i18n::tr_key("Error"),
        "scrollbar" => crate::i18n::tr_key("Scrollbar"),
        "tooltip" => crate::i18n::tr_key("Tooltip"),
        _ => "",
    }
}

/// The 17 resolved role colours of one preset as `#rrggbb`, indexed like [`ROLES`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleColors(pub [String; 17]);

impl RoleColors {
    /// Colour of `role`, if it is one of [`ROLES`].
    pub fn get(&self, role: &str) -> Option<&str> {
        ROLES.iter().position(|r| *r == role).map(|i| self.0[i].as_str())
    }

    /// Iterate `(role, hex)` in editor order.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &str)> {
        ROLES.iter().copied().zip(self.0.iter().map(String::as_str))
    }
}

/// Factory role colours of a preset: the dark/light base with the preset's accent and canvas background.
pub fn builtin_roles(preset: ThemePreset) -> RoleColors {
    let look = appearance_preset(preset);
    let light = look.theme == "light";
    let (canvas, grid, border, text, hover, disabled, menu, menu_border, secondary, scroll, tip) = if light {
        ("#f3f1ed", "#dcd8d0", "#cfcac1", "#24211d", "#000000", "#a39d92", "#fbfaf8", "#d6d1c8", "#6e685e", "#bdb7ac", "#ece9e3")
    } else {
        ("#171513", "#2a2724", "#3a3632", "#e8e4dc", "#ffffff", "#6f6a62", "#1f1c19", "#3a3632", "#8a857b", "#4a4640", "#2b2825")
    };
    let background = if look.background.is_empty() { canvas } else { look.background };
    let values = [
        canvas, background, grid, border, look.accent, text, hover, disabled, menu, menu_border,
        look.accent, secondary, "#5ec48e", "#e0a94a", "#e5584f", scroll, tip,
    ];
    RoleColors(values.map(str::to_owned))
}

fn overrides_map(core: &Core) -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
    match core.settings.get("themeOverrides") {
        Some(Value::Text(raw)) => serde_json::from_str(raw).unwrap_or_default(),
        _ => Default::default(),
    }
}

/// Sparse role overrides saved for `preset` in `themeOverrides`.
pub fn role_overrides(core: &Core, preset: ThemePreset) -> std::collections::BTreeMap<String, String> {
    overrides_map(core).remove(preset.slug()).unwrap_or_default()
}

/// Role colours of `preset`: the factory look with its saved overrides layered on top.
pub fn roles_for(core: &Core, preset: ThemePreset) -> RoleColors {
    let mut roles = builtin_roles(preset);
    for (role, hex) in role_overrides(core, preset) {
        if let Some(i) = ROLES.iter().position(|r| *r == role) {
            roles.0[i] = hex;
        }
    }
    roles
}

/// The preset selected by the `themePreset` setting (`Dark` when unset or unknown).
pub fn current_preset(core: &Core) -> ThemePreset {
    match core.settings.get("themePreset") {
        Some(Value::Text(id)) => ThemePreset::ALL.into_iter().find(|p| p.slug() == id).unwrap_or(ThemePreset::Dark),
        _ => ThemePreset::Dark,
    }
}

fn save_overrides(
    core: &mut Core,
    map: &std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
) -> Result<(), String> {
    let json = serde_json::to_string(map).map_err(|e| e.to_string())?;
    settings::save_key(&*core.store, &mut core.settings, "themeOverrides", Value::Text(json)).map_err(|e| e.to_string())
}

/// Override one role colour of `preset` (`hex` is normalized; an equal-to-factory colour drops the override),
/// then re-apply the preset when it is the active one so the canvas follows.
pub fn set_role(core: &mut Core, preset: ThemePreset, role: &str, hex: &str) -> Vec<Effect> {
    if !ROLES.contains(&role) {
        return Vec::new();
    }
    let Some(norm) = normalize_hex6(hex) else {
        return vec![Effect::Error(crate::i18n::tr("Enter a colour like #1a2b3c.").into_owned())];
    };
    let mut map = overrides_map(core);
    let entry = map.entry(preset.slug().to_owned()).or_default();
    if builtin_roles(preset).get(role) == Some(norm.as_str()) {
        entry.remove(role);
    } else {
        entry.insert(role.to_owned(), norm);
    }
    if entry.is_empty() {
        map.remove(preset.slug());
    }
    if let Err(error) = save_overrides(core, &map) {
        return vec![Effect::Error(error)];
    }
    let mut effects = if current_preset(core) == preset { apply_preset(core, preset) } else { Vec::new() };
    effects.push(Effect::SettingsChanged);
    effects.push(Effect::View);
    effects
}

/// Drop every override of `preset` (back to the factory look).
pub fn reset_roles(core: &mut Core, preset: ThemePreset) -> Vec<Effect> {
    let mut map = overrides_map(core);
    map.remove(preset.slug());
    if let Err(error) = save_overrides(core, &map) {
        return vec![Effect::Error(error)];
    }
    let mut effects = if current_preset(core) == preset { apply_preset(core, preset) } else { Vec::new() };
    effects.push(Effect::SettingsChanged);
    effects.push(Effect::View);
    effects
}

#[cfg(test)]
mod role_tests {
    use super::*;
    use crate::library::tests::Memory;

    fn core() -> Core {
        Core::new(Box::new(Memory::default()), 1)
    }

    #[test]
    fn every_preset_has_17_valid_distinct_role_colours() {
        for preset in ThemePreset::ALL {
            let roles = builtin_roles(preset);
            assert_eq!(roles.iter().count(), 17);
            for (role, hex) in roles.iter() {
                assert_eq!(normalize_hex6(hex).as_deref(), Some(hex), "{preset:?} {role}");
            }
        }
        assert_eq!(builtin_roles(ThemePreset::Glass).get("primary"), Some("#8fb8ff"));
        assert_ne!(builtin_roles(ThemePreset::Dark).get("text"), builtin_roles(ThemePreset::Light).get("text"));
    }

    #[test]
    fn role_override_layers_on_the_preset_and_resets() {
        let mut core = core();
        apply_preset(&mut core, ThemePreset::Custom2);
        assert_eq!(core.settings.get("themePreset"), Some(&Value::Text("custom2".into())));
        let effects = set_role(&mut core, ThemePreset::Custom2, "primary", "#112233");
        assert!(effects.contains(&Effect::View));
        assert_eq!(roles_for(&core, ThemePreset::Custom2).get("primary"), Some("#112233"));
        assert_eq!(core.settings.get("accentColor"), Some(&Value::Text("#112233".into())), "active preset follows");
        assert_eq!(roles_for(&core, ThemePreset::Custom1).get("primary"), builtin_roles(ThemePreset::Custom1).get("primary"));
        reset_roles(&mut core, ThemePreset::Custom2);
        assert_eq!(roles_for(&core, ThemePreset::Custom2), builtin_roles(ThemePreset::Custom2));
        assert_eq!(core.settings.get("themeOverrides"), Some(&Value::Text("{}".into())));
    }

    #[test]
    fn invalid_role_or_colour_is_rejected() {
        let mut core = core();
        assert!(set_role(&mut core, ThemePreset::Custom1, "nope", "#112233").is_empty());
        assert!(matches!(set_role(&mut core, ThemePreset::Custom1, "text", "zz").as_slice(), [Effect::Error(_)]));
        assert!(role_overrides(&core, ThemePreset::Custom1).is_empty());
    }
}

#[cfg(test)]
mod appearance_tests {
    use super::*;
    use crate::Event;
    use crate::Store;
    use crate::library::tests::Memory;

    fn core() -> (Core, Memory) {
        let store = Memory::default();
        let core = Core::new(Box::new(store.clone()), 1);
        (core, store)
    }

    fn saved(store: &Memory) -> settings::Settings {
        let bytes = store.read("settings.json").unwrap_or_default();
        settings::Settings::from_json(std::str::from_utf8(&bytes).unwrap_or_default())
    }

    #[test]
    fn every_preset_writes_its_appearance_and_persists_it() {
        for preset in ThemePreset::ALL {
            let (mut core, store) = core();
            let want = appearance_preset(preset);
            let effects = apply_preset(&mut core, preset);
            assert!(effects.contains(&Effect::SettingsChanged), "{preset:?}: {effects:?}");
            assert!(effects.contains(&Effect::View), "{preset:?}: {effects:?}");
            assert_eq!(core.settings.get("theme"), Some(&Value::Text(want.theme.into())), "{preset:?}");
            assert_eq!(core.settings.get("accentColor"), Some(&Value::Text(want.accent.into())), "{preset:?}");
            assert_eq!(core.settings.get("canvasBackground"), Some(&Value::Text(want.background.into())), "{preset:?}");
            assert_eq!(core.settings.get("appOpacity"), Some(&Value::Int(want.opacity)), "{preset:?}");
            let on_disk = saved(&store);
            assert_eq!(on_disk.get("theme"), Some(&Value::Text(want.theme.into())), "{preset:?} not persisted");
            assert_eq!(on_disk.get("accentColor"), Some(&Value::Text(want.accent.into())), "{preset:?} not persisted");
            assert_eq!(on_disk.get("canvasBackground"), Some(&Value::Text(want.background.into())), "{preset:?} not persisted");
            assert_eq!(on_disk.get("appOpacity"), Some(&Value::Int(want.opacity)), "{preset:?} not persisted");
        }
    }

    #[test]
    fn glass_preset_emits_a_see_through_window() {
        let (mut core, _) = core();
        let effects = apply_preset(&mut core, ThemePreset::Glass);
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Window { opacity, .. } if (opacity - 0.8).abs() < 1e-9
            )),
            "{effects:?}",
        );
        let effects = apply_preset(&mut core, ThemePreset::Dark);
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Window { opacity, .. } if (*opacity - 1.).abs() < 1e-9
            )),
            "Dark restores an opaque window: {effects:?}",
        );
        assert_eq!(app_opacity(&core), 100);
    }

    #[test]
    fn application_opacity_steps_by_ten_and_clamps_at_both_ends() {
        let (mut core, store) = core();
        assert_eq!(app_opacity(&core), 100);
        assert!(step_app_opacity(&mut core, true).is_empty(), "already fully opaque");
        for expected in [90, 80, 70, 60, 50, 40, 30, 20, 10] {
            let effects = step_app_opacity(&mut core, false);
            assert_eq!(app_opacity(&core), expected);
            assert!(
                effects.iter().any(|effect| matches!(
                    effect,
                    Effect::Window { opacity, .. } if (*opacity - expected as f64 / 100.).abs() < 1e-9
                )),
                "{expected}%: {effects:?}",
            );
        }
        assert!(step_app_opacity(&mut core, false).is_empty(), "clamped at {MIN_APP_OPACITY}%");
        assert_eq!(app_opacity(&core), MIN_APP_OPACITY);
        assert_eq!(saved(&store).get("appOpacity"), Some(&Value::Int(MIN_APP_OPACITY)));
        step_app_opacity(&mut core, true);
        assert_eq!(app_opacity(&core), 20);
    }

    #[test]
    fn platform_window_settings_reload_from_the_shared_store_across_tabs() {
        let (mut tab_a, store) = core();
        let mut tab_b = Core::new(Box::new(store.clone()), 1);
        let state = tab_a.ui_state(false, false);
        tab_a.dispatch(Event::Set("windowStyle".into(), Value::Text("square".into())), &state);
        assert_eq!(tab_b.settings().get("windowStyle"), Some(&Value::Text("rounded".into())), "tab B still holds the stale style");
        assert!(tab_b.reload_platform_window_settings(), "tab B picks up tab A's style");
        assert_eq!(tab_b.settings().get("windowStyle"), Some(&Value::Text("square".into())));
        assert!(!tab_b.reload_platform_window_settings(), "unchanged values are a no-op");
    }

    #[test]
    fn application_opacity_is_window_wide_across_tabs_and_setting_edits() {
        // Two tabs share one settings store; each keeps its own in-memory settings.
        let (mut tab_a, store) = core();
        let mut tab_b = Core::new(Box::new(store.clone()), 1);
        let effects = set_app_opacity(&mut tab_a, 70);
        assert!(effects.contains(&Effect::SettingsChanged), "{effects:?}");
        assert_eq!(app_opacity(&tab_b), 100, "tab B still holds the stale value");
        assert!(tab_b.reload_app_opacity(), "mounting tab B picks up tab A's change");
        assert_eq!(app_opacity(&tab_b), 70);
        assert!(!tab_b.reload_app_opacity(), "unchanged value is a no-op");

        // A settings edit (`Event::Set`) reapplies the window alpha at once.
        let state = tab_b.ui_state(false, false);
        let effects = tab_b.dispatch(Event::Set("appOpacity".into(), Value::Int(40)), &state);
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Window { opacity, .. } if (*opacity - 0.4).abs() < 1e-9
            )),
            "{effects:?}",
        );
    }

    #[test]
    fn setting_application_opacity_clamps_out_of_range_values() {
        let (mut core, _) = core();
        let effects = set_app_opacity(&mut core, 250);
        assert_eq!(app_opacity(&core), 100);
        assert!(effects.is_empty(), "clamping to the current value writes nothing");
        set_app_opacity(&mut core, 0);
        assert_eq!(app_opacity(&core), MIN_APP_OPACITY);
        assert_eq!(core.settings.get("appOpacity"), Some(&Value::Int(MIN_APP_OPACITY)));
    }

    #[test]
    fn overlay_mode_keeps_its_own_opacity_when_app_opacity_changes() {
        let (mut core, _) = core();
        core.modes.overlay = true;
        core.modes.opacity = 0.55;
        let effects = set_app_opacity(&mut core, 60);
        assert_eq!(app_opacity(&core), 60, "the setting is still recorded");
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Window { opacity, transparent: true, .. } if (*opacity - 0.55).abs() < 1e-9
            )),
            "{effects:?}",
        );
    }

    #[test]
    fn pen_color_action_opens_canvas_settings() {
        let (mut core, _) = core();
        let state = core.ui_state(false, false);
        let effects = core.dispatch(Event::Run(crate::action::Action::PenColor), &state);
        assert!(effects.contains(&Effect::View), "{effects:?}");
        assert_eq!(core.dialog, Some(crate::ui::Panel::Settings));
        assert_eq!(core.settings.ui_section.as_deref(), Some("canvas"));
        assert!(core.panel(crate::ui::Panel::Settings).unwrap().find("setting:penColor").is_some());
        assert_eq!(core.popover, None);
    }

    #[test]
    fn theme_preset_actions_apply_through_the_action_dispatch() {
        let (mut core, _) = core();
        let state = core.ui_state(false, false);
        for preset in ThemePreset::ALL {
            let effects = core.dispatch(
                Event::Run(crate::action::Action::ThemePreset(preset)),
                &state,
            );
            let want = appearance_preset(preset);
            assert!(effects.contains(&Effect::SettingsChanged), "{preset:?}: {effects:?}");
            assert_eq!(core.settings.get("theme"), Some(&Value::Text(want.theme.into())), "{preset:?}");
            assert_eq!(core.settings.get("appOpacity"), Some(&Value::Int(want.opacity)), "{preset:?}");
        }
    }
}
