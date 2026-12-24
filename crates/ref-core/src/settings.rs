//! Validated device and user settings with tolerant JSON loading.
use crate::i18n::tr_key;
use crate::theme;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The cursor colour of everyone who never chose one.
pub(crate) const DEFAULT_USER_COLOR: &str = "#2458d3";

/// A setting's serializable value.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    /// A toggle.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// Text, a color, or a choice identifier.
    Text(String),
    /// User shortcut overrides (`action-id -> list of chord specs`, empty list = unbound).
    Shortcuts(BTreeMap<String, Vec<String>>),
    /// User-saved custom alternating table colour styles.
    TableStyles(Vec<crate::table_style::SavedTableStyle>),
}

/// Validation rules for one setting.
pub enum Kind {
    /// Accept a boolean.
    Bool,
    /// Clamp a whole number to the inclusive bounds.
    Int {
        /// Lowest accepted value.
        min: i64,
        /// Highest accepted value.
        max: i64,
    },
    /// Normalize a hexadecimal color.
    Color {
        /// Whether an empty color is valid.
        allow_empty: bool,
    },
    /// Limit text by Unicode character count.
    Text {
        /// Maximum number of characters.
        max_len: usize,
    },
    /// Accept one of the listed value and label pairs.
    Choice(&'static [(&'static str, &'static str)]),
    /// Accept a validated map of action-id to normalized chord spec lists.
    Shortcuts,
    /// Accept a validated list of user-saved custom table colour styles.
    TableStyles,
}

/// Where a setting belongs when synchronization is available.
pub enum Scope {
    /// Local machine only.
    Device,
    /// User preference shared across machines.
    User,
}

/// A static default converted into an owned value by Settings.
pub enum Default {
    /// Boolean default.
    Bool(bool),
    /// Whole number default.
    Int(i64),
    /// Text default.
    Str(&'static str),
    /// Empty shortcut overrides map.
    Shortcuts,
    /// Empty custom table styles list.
    TableStyles,
}

/// Schema and presentation metadata for a setting.
pub struct Spec {
    /// Stable JSON key.
    pub key: &'static str,
    /// Sentence case display label.
    pub label: &'static str,
    /// Settings section name; `Internal` persists values without adding controls absent from the demos.
    pub group: &'static str,
    /// Persistence scope.
    pub scope: Scope,
    /// Value validation rules.
    pub kind: Kind,
    /// Value used when absent or invalid.
    pub default: Default,
}

/// Legacy headings for the settings schema. The dialog's tab and sub-page layout lives in the panel.
pub const PAGES: [&str; 7] = [
    tr_key("Performance"),
    tr_key("Appearance"),
    tr_key("Saving"),
    tr_key("Window"),
    tr_key("Images"),
    tr_key("Shortcuts"),
    tr_key("System"),
];

/// Return the settings schema in its original group order.
pub fn specs() -> &'static [Spec] {
    static SPECS: &[Spec] = &[
        Spec {
            key: "theme",
            label: tr_key("Appearance"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Choice(&[("dark", tr_key("Dark studio")), ("light", tr_key("Light studio"))]),
            default: Default::Str("dark"),
        },
        Spec {
            key: "language",
            label: tr_key("Language"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Choice(&[
                ("system", tr_key("System")),
                ("en", "English"),
                ("vi", "Tiếng Việt"),
                ("ja", "日本語"),
                ("zh-CN", "简体中文"),
                ("zh-TW", "繁體中文"),
                ("ko", "한국어"),
                ("es", "Español"),
                ("de", "Deutsch"),
                ("fr", "Français"),
                ("pt-BR", "Português (Brasil)"),
            ]),
            default: Default::Str("system"),
        },
        Spec {
            key: "accentColor",
            label: tr_key("Accent colour"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Color { allow_empty: false },
            default: Default::Str(theme::ACCENT_DEFAULT_HEX),
        },
        Spec {
            key: "canvasBackground",
            label: tr_key("Background color"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Color { allow_empty: true },
            default: Default::Str(""),
        },
        Spec {
            key: "appOpacity",
            label: tr_key("Window opacity"),
            group: tr_key("Appearance"),
            scope: Scope::User,
            kind: Kind::Int { min: theme::MIN_APP_OPACITY, max: 100 },
            default: Default::Int(100),
        },
        Spec {
            key: "grid",
            label: tr_key("Canvas grid"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Choice(&[("none", tr_key("None")), ("dots", tr_key("Dots")), ("lines", tr_key("Lines"))]),
            default: Default::Str("dots"),
        },
        Spec {
            key: "showComments",
            label: tr_key("Comment highlights"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "wheel",
            label: tr_key("Mouse wheel"),
            group: tr_key("Navigation"),
            scope: Scope::User,
            kind: Kind::Choice(&[("zoom", tr_key("Zoom at cursor")), ("pan", tr_key("Pan canvas"))]),
            default: Default::Str("zoom"),
        },
        Spec {
            key: "navPreset",
            label: tr_key("Mouse navigation"),
            group: tr_key("Navigation"),
            scope: Scope::User,
            kind: Kind::Choice(&[
                ("miref", tr_key("MiRef: MMB or RMB drag pans")),
                ("pureref", tr_key("PureRef: MMB or Alt+LMB drag pans, RMB drag moves the window")),
                ("blender", tr_key("Blender: MMB drag pans, Ctrl+MMB drag zooms")),
                ("maya", tr_key("Maya: Alt+MMB drag pans, Alt+RMB drag zooms")),
                ("photoshop", tr_key("Photoshop-like: MMB drag pans, Alt+MMB or Ctrl+RMB drag zooms")),
            ]),
            default: Default::Str(crate::nav::DEFAULT_PRESET),
        },
        Spec {
            key: "invertZoom",
            label: tr_key("Invert zoom direction"),
            group: tr_key("Navigation"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "penColor",
            label: tr_key("Pen color"),
            group: tr_key("Drawing & text"),
            scope: Scope::User,
            kind: Kind::Color { allow_empty: false },
            default: Default::Str(theme::ACCENT_DEFAULT_HEX),
        },
        Spec {
            key: "penWidth",
            label: tr_key("Pen width"),
            group: tr_key("Drawing & text"),
            scope: Scope::User,
            kind: Kind::Int { min: 1, max: 100 },
            default: Default::Int(3),
        },
        Spec {
            key: "displayName",
            label: tr_key("Display name"),
            group: tr_key("Profile"),
            scope: Scope::User,
            kind: Kind::Text { max_len: 40 },
            default: Default::Str("Me"),
        },
        Spec {
            key: "userColor",
            label: tr_key("Cursor color"),
            group: tr_key("Profile"),
            scope: Scope::User,
            kind: Kind::Color { allow_empty: false },
            default: Default::Str(DEFAULT_USER_COLOR),
        },
        Spec {
            key: "gridSize",
            label: "",
            group: "Internal",
            scope: Scope::User,
            kind: Kind::Int { min: 1, max: 1024 },
            default: Default::Int(24),
        },
        Spec {
            key: "shortcuts",
            label: "",
            group: "Internal",
            scope: Scope::User,
            kind: Kind::Shortcuts,
            default: Default::Shortcuts,
        },
        // Last group background the user picked: "" never picked, "none" for No fill, else `#rrggbb[aa]`.
        Spec {
            key: "groupFill",
            label: "",
            group: "Internal",
            scope: Scope::User,
            kind: Kind::Text { max_len: 16 },
            default: Default::Str(""),
        },
        Spec {
            key: "tableStyles",
            label: "",
            group: "Internal",
            scope: Scope::User,
            kind: Kind::TableStyles,
            default: Default::TableStyles,
        },
        Spec {
            key: "toolStyleDefaults",
            label: "",
            group: "Internal",
            scope: Scope::User,
            kind: Kind::Text { max_len: 65_536 },
            default: Default::Str("{}"),
        },
        Spec {
            key: "attachInkToImage",
            label: "",
            group: "Internal",
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "overlayOpacity",
            label: "",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Int { min: 0, max: 100 },
            default: Default::Int(100),
        },
        Spec {
            key: "overlayClickThrough",
            label: "",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: crate::modes::SKIP_CLICK_THROUGH_CONFIRM,
            label: "",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "overlayAlwaysOnTop",
            label: "",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "slideshowShuffle",
            label: "",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "slideshowTimerMs",
            label: "",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Int { min: 0, max: 3_600_000 },
            default: Default::Int(0),
        },
        Spec {
            key: "snap",
            label: tr_key("Snap to grid"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "smartGuides",
            label: tr_key("Smart guides"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "normalizeFromFirst",
            label: tr_key("Normalize from first"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "canvasFlipX",
            label: tr_key("Flip view horizontally"),
            group: tr_key("View"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "canvasGray",
            label: tr_key("Canvas grayscale"),
            group: tr_key("View"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "viewFilter",
            label: tr_key("View filter"),
            group: tr_key("View"),
            scope: Scope::Device,
            kind: Kind::Choice(&[
                ("normal", tr_key("Normal")),
                ("grayscale", tr_key("Grayscale")),
                ("contrast", tr_key("Contrast")),
                ("line-art", tr_key("Line art")),
                ("red", tr_key("Red channel")),
                ("green", tr_key("Green channel")),
                ("blue", tr_key("Blue channel")),
            ]),
            default: Default::Str("normal"),
        },
        Spec {
            key: "viewContrast",
            label: "",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Int { min: 0, max: 200 },
            default: Default::Int(150),
        },
        Spec {
            key: "viewLineThreshold",
            label: "",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Int { min: 0, max: 255 },
            default: Default::Int(128),
        },
        Spec {
            key: "canvasLocked",
            label: tr_key("Lock canvas camera"),
            group: tr_key("View"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "minimap",
            label: tr_key("Show minimap"),
            group: tr_key("View"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "dragIntoGroups",
            label: tr_key("Add items dropped into a group"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "dragOutOfGroups",
            label: tr_key("Remove items dragged out of a group"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "autoplayMedia",
            label: tr_key("Autoplay media"),
            group: tr_key("Canvas"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "selectAllOnEdit",
            label: tr_key("Select all when editing text"),
            group: tr_key("Drawing & text"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "textureBudget",
            label: tr_key("Image memory"),
            group: tr_key("Advanced"),
            scope: Scope::Device,
            kind: Kind::Int { min: 64, max: 2048 },
            default: Default::Int(256),
        },
        Spec {
            key: "sharpText",
            label: tr_key("Sharp text at any zoom"),
            group: tr_key("Advanced"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "libraryFolder",
            label: tr_key("Library folder"),
            group: "Advanced",
            scope: Scope::Device,
            kind: Kind::Text { max_len: 1024 },
            default: Default::Str(""),
        },
        Spec {
            key: "syncConnection",
            label: tr_key("Local network only"),
            group: tr_key("Network"),
            scope: Scope::Device,
            kind: Kind::Choice(&[("internet", tr_key("Anyone, anywhere")), ("lan", tr_key("Only people on my network"))]),
            default: Default::Str("internet"),
        },
        // "Keep online" on a newly shared board (spec D2).
        Spec {
            key: "keepDefault",
            label: tr_key("Keep shared boards online"),
            group: "Internal",
            scope: Scope::User,
            kind: Kind::Choice(&[("ask", "Ask"), ("always", "Always"), ("never", "Never")]),
            default: Default::Str("ask"),
        },
        Spec {
            key: "onlineSavingMigrated",
            label: "onlineSavingMigrated",
            group: "Internal",
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "syncRelayUrl",
            label: tr_key("Custom relay server (for IT)"),
            group: tr_key("Network"),
            scope: Scope::Device,
            kind: Kind::Text { max_len: 512 },
            default: Default::Str(""),
        },
        // Update and notice notifications (desktop). The shell reads both from `settings.json`; only
        // `notifyNews` also drives the core (a change asks for a fresh notice fetch).
        Spec {
            key: "notifyUpdates",
            label: tr_key("Notify me about new versions"),
            group: tr_key("Notifications"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "notifyNews",
            label: tr_key("Show news from MiRef"),
            group: tr_key("Notifications"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        // v2 PureRef parity pages (docs/plans/2026-12-02-v2.md §2.1); panels/settings.rs lays them out.
        Spec {
            key: "undoHistorySize",
            label: tr_key("Undo history size"),
            group: tr_key("Performance"),
            scope: Scope::User,
            kind: Kind::Int { min: 10, max: 2000 },
            default: Default::Int(200),
        },
        Spec {
            key: "performanceMode",
            label: tr_key("Performance mode"),
            group: tr_key("Performance"),
            scope: Scope::Device,
            kind: Kind::Choice(&[("memory", tr_key("Keep images in memory")), ("disk", tr_key("Load images from disk")), ("noCache", tr_key("No cache")), ("lowZoom", tr_key("Low zoom quality"))]),
            default: Default::Str("memory"),
        },
        Spec {
            key: "cpuAllocationPct",
            label: tr_key("CPU allocation"),
            group: tr_key("Performance"),
            scope: Scope::Device,
            kind: Kind::Int { min: 10, max: 100 },
            default: Default::Int(100),
        },
        Spec {
            key: "generateSceneThumbnails",
            label: tr_key("Generate scene thumbnails"),
            group: tr_key("Performance"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "tempFolder",
            label: tr_key("Temporary folder"),
            group: tr_key("Performance"),
            scope: Scope::Device,
            kind: Kind::Text { max_len: 1024 },
            default: Default::Str(""),
        },
        Spec {
            key: "themePreset",
            label: tr_key("Theme preset"),
            group: tr_key("Appearance"),
            scope: Scope::User,
            kind: Kind::Choice(&[("dark", tr_key("Dark")), ("light", tr_key("Light")), ("glass", tr_key("Glass")), ("custom1", tr_key("Custom 1")), ("custom2", tr_key("Custom 2")), ("custom3", tr_key("Custom 3")), ("custom4", tr_key("Custom 4"))]),
            default: Default::Str("dark"),
        },
        Spec {
            key: "themeOverrides",
            label: "",
            group: tr_key("Appearance"),
            scope: Scope::User,
            kind: Kind::Text { max_len: 65536 },
            default: Default::Str("{}"),
        },
        Spec {
            key: "titleBarVisibility",
            label: tr_key("Title bar"),
            group: tr_key("Appearance"),
            scope: Scope::User,
            kind: Kind::Choice(&[("always", tr_key("Always visible")), ("hover", tr_key("Show on hover")), ("cursorMove", tr_key("Show when the cursor moves")), ("never", tr_key("Hidden"))]),
            // Canvas-first like PureRef: the title bar shows only when the pointer reaches the top edge.
            default: Default::Str("hover"),
        },
        Spec {
            key: "uiPinned",
            label: tr_key("Pin UI"),
            group: tr_key("Appearance"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "windowStyle",
            label: tr_key("Window style"),
            group: tr_key("Appearance"),
            scope: Scope::User,
            kind: Kind::Choice(&[("rounded", tr_key("Rounded")), ("square", tr_key("Square (PureRef)"))]),
            default: Default::Str("rounded"),
        },
        Spec {
            key: "periodicSave",
            label: tr_key("Save periodically"),
            group: tr_key("Saving"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "periodicSaveMinutes",
            label: tr_key("Save every (minutes)"),
            group: tr_key("Saving"),
            scope: Scope::User,
            kind: Kind::Int { min: 1, max: 120 },
            default: Default::Int(10),
        },
        Spec {
            key: "unsavedSceneBehavior",
            label: tr_key("When closing an unsaved scene"),
            group: tr_key("Saving"),
            scope: Scope::User,
            kind: Kind::Choice(&[("ask", tr_key("Ask")), ("save", tr_key("Save")), ("discard", tr_key("Discard"))]),
            default: Default::Str("ask"),
        },
        Spec {
            key: "autoOpenLastScene",
            label: tr_key("Open the last scene on start"),
            group: tr_key("Saving"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "recentFilesCount",
            label: tr_key("Recent files to remember"),
            group: tr_key("Saving"),
            scope: Scope::User,
            kind: Kind::Int { min: 0, max: 30 },
            default: Default::Int(5),
        },
        Spec {
            key: "showRecentOnStart",
            label: tr_key("Show recent files on start"),
            group: tr_key("Saving"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "doubleClickEmptyToOpen",
            label: tr_key("Double-click an empty canvas to open a file"),
            group: tr_key("Saving"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "defaultWindowMode",
            label: tr_key("Default window mode"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Choice(&[("normal", tr_key("Normal")), ("alwaysOnTop", tr_key("Always on top")), ("alwaysOnBottom", tr_key("Always on bottom")), ("maximized", tr_key("Maximized")), ("overlay", tr_key("Overlay"))]),
            default: Default::Str("normal"),
        },
        Spec {
            key: "scaleSceneOnResize",
            label: tr_key("Scale the scene when the window resizes"),
            group: tr_key("Window"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "windowStatePopup",
            label: tr_key("Show window state popups"),
            group: tr_key("Window"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "focusOnDrop",
            label: tr_key("Focus the window on drop"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "lockWindowMaximized",
            label: tr_key("Lock the window while maximized"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Bool,
            // Mac apps let a window be dragged while it is large; PureRef's lock stays the default elsewhere.
            default: Default::Bool(!cfg!(target_os = "macos")),
        },
        Spec {
            key: "maximizeOverTaskbar",
            label: tr_key("Maximize over the taskbar"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "doubleClickTitleMaximize",
            label: tr_key("Double-click the title bar to maximize"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "disableClickThroughOnActivate",
            label: tr_key("Turn off click-through when activated"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "resizeBorderWidth",
            label: tr_key("Resize border width"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Int { min: 2, max: 24 },
            default: Default::Int(10),
        },
        Spec {
            key: "moveWindowThreshold",
            label: tr_key("Window move threshold"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Int { min: 0, max: 32 },
            default: Default::Int(5),
        },
        Spec {
            key: "openFilesIn",
            label: tr_key("Open files in"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Choice(&[("currentWindow", tr_key("Current window")), ("newWindow", tr_key("New window")), ("sceneWindow", tr_key("Scene window"))]),
            default: Default::Str("currentWindow"),
        },
        Spec {
            key: "sceneStatusIcon",
            label: tr_key("Scene status icon"),
            group: tr_key("Window"),
            scope: Scope::User,
            kind: Kind::Choice(&[("bottomRight", tr_key("Bottom right")), ("bottomLeft", tr_key("Bottom left")), ("topRight", tr_key("Top right")), ("topLeft", tr_key("Top left")), ("off", tr_key("Off"))]),
            default: Default::Str("bottomRight"),
        },
        Spec {
            key: "trackpadGestures",
            label: tr_key("Trackpad gestures"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Choice(&[("auto", tr_key("Automatic")), ("trackpad", tr_key("Trackpad")), ("mouse", tr_key("Mouse"))]),
            default: Default::Str("auto"),
        },
        Spec {
            key: "overlayPerImageWindow",
            label: tr_key("One overlay window per image"),
            group: tr_key("Window"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "alignmentPadding",
            label: tr_key("Alignment padding"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Int { min: 0, max: 500 },
            default: Default::Int(10),
        },
        Spec {
            key: "gizmoEnabled",
            label: tr_key("Show the transform gizmo"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "gizmoHandleSize",
            label: tr_key("Gizmo handle size"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Int { min: 4, max: 24 },
            default: Default::Int(10),
        },
        Spec {
            key: "gizmoFadeInactive",
            label: tr_key("Fade inactive gizmo handles"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "clipboardMaxImagePx",
            label: tr_key("Largest pasted image (px)"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Int { min: 0, max: 32768 },
            default: Default::Int(10000),
        },
        Spec {
            key: crate::linked_images::SETTING_KEY,
            label: crate::linked_images::text::SETTING_LABEL,
            group: tr_key("Images"),
            scope: Scope::Device,
            kind: Kind::Choice(&[("embed", crate::linked_images::text::CHOICE_COPY), ("link", crate::linked_images::text::CHOICE_LINK)]),
            default: Default::Str("embed"),
        },
        Spec {
            key: "autoOptimizeImages",
            label: tr_key("Reduce imported image size"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "autoOptimizeMaxSize",
            label: tr_key("Optimize: longest side (px)"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Int { min: 256, max: 16384 },
            default: Default::Int(4096),
        },
        Spec {
            key: "autoOptimizeFormat",
            label: tr_key("Optimize: format"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Choice(&[("keep", tr_key("Keep")), ("jpg", tr_key("JPG")), ("png", tr_key("PNG"))]),
            default: Default::Str("keep"),
        },
        Spec {
            key: "autoOptimizeJpgQuality",
            label: tr_key("Optimize: JPG quality"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Int { min: 50, max: 100 },
            default: Default::Int(90),
        },
        Spec {
            key: "autoOptimizeRules",
            label: tr_key("Optimize: custom rules"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Text { max_len: 8192 },
            default: Default::Str(""),
        },
        Spec {
            key: "imageBorders",
            label: tr_key("Image borders"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Choice(&[("off", tr_key("Off")), ("selected", tr_key("Selected images")), ("all", tr_key("All images"))]),
            default: Default::Str("off"),
        },
        Spec {
            key: "bringSelectedToFront",
            label: tr_key("Bring selected images to the front"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "selectNewImages",
            label: tr_key("Select new images"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "packNewImages",
            label: tr_key("Pack new images"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
        Spec {
            key: "packNewBy",
            label: tr_key("Pack new images by"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Choice(&[("optimal", tr_key("Optimal")), ("name", tr_key("Name")), ("path", tr_key("Path")), ("order", tr_key("Order added"))]),
            default: Default::Str("optimal"),
        },
        Spec {
            key: "autoParentPastedNotes",
            label: tr_key("Parent pasted notes to the selection"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "defaultImageSampling",
            label: tr_key("Default image sampling"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Choice(&[("bilinear", tr_key("Smooth")), ("nearest", tr_key("Nearest neighbour"))]),
            default: Default::Str("bilinear"),
        },
        Spec {
            key: "useScreenColorProfile",
            label: tr_key("Use the screen colour profile"),
            group: tr_key("Images"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "groupsLockedByDefault",
            label: tr_key("Lock new groups"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "slideshowOrder",
            label: tr_key("Slideshow order"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Choice(&[("ordered", tr_key("Ordered")), ("shuffle", tr_key("Shuffle")), ("random", tr_key("Random"))]),
            default: Default::Str("ordered"),
        },
        Spec {
            key: "slideshowFadeMode",
            label: tr_key("Slideshow fade"),
            group: tr_key("Images"),
            scope: Scope::User,
            kind: Kind::Choice(&[("always", tr_key("Always")), ("controls", tr_key("Controls only")), ("all", tr_key("Everything"))]),
            default: Default::Str("controls"),
        },
        Spec {
            key: "mouseBindings",
            label: "",
            group: tr_key("Shortcuts"),
            scope: Scope::User,
            kind: Kind::Text { max_len: 32768 },
            default: Default::Str("{}"),
        },
        Spec {
            key: "globalShortcuts",
            label: "",
            group: tr_key("Shortcuts"),
            scope: Scope::Device,
            kind: Kind::Text { max_len: 8192 },
            default: Default::Str("[]"),
        },
        Spec {
            key: "recentCommands",
            label: "",
            group: "Internal",
            scope: Scope::User,
            kind: Kind::Text { max_len: 4096 },
            default: Default::Str("[]"),
        },
        Spec {
            key: "includeBetaUpdates",
            label: tr_key("Include beta updates"),
            group: tr_key("System"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "associatePurFiles",
            label: tr_key("Open .pur files with MiRef"),
            group: tr_key("System"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(false),
        },
        Spec {
            key: "explorerPurThumbnails",
            label: tr_key("Show .pur thumbnails in Explorer"),
            group: tr_key("System"),
            scope: Scope::Device,
            kind: Kind::Bool,
            default: Default::Bool(true),
        },
    ];
    SPECS
}

/// Software update state shown in the About dialog (`05-about`) and update banner (`27-busy-update`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    /// No pending update has been downloaded.
    #[default]
    UpToDate,
    /// Currently checking for updates.
    Checking,
    /// A newer version is available as a verified manual download.
    Available {
        /// Target version label, for example `"2.4.1"`.
        version: String,
        /// Release notes fetched from the verified release changelog or manifest.
        notes: String,
        /// Verified release download link.
        download_url: String,
        /// Verified release notes link.
        changelog_url: String,
    },
    /// An update package is currently downloading.
    Downloading {
        /// Target version label.
        version: String,
        /// Bytes received so far.
        received: u64,
        /// Total expected bytes (`0` when unknown).
        total: u64,
    },
    /// An update has been downloaded and is ready to install on restart.
    Ready {
        /// Target version label, for example `"0.2.0 Beta 4"`.
        version: String,
        /// Short summary of changes included in the update.
        notes: String,
    },
    /// An install was requested and is queued or preparing to restart.
    Restarting {
        /// Target version label.
        version: String,
        /// Short summary of changes included in the update.
        notes: String,
    },
    /// Checking, downloading or applying an update failed with a user-visible reason.
    Failed(String),
}

/// Why a setting update was rejected.
#[derive(Debug, PartialEq)]
pub enum SettingError {
    /// The schema has no such key.
    UnknownKey,
    /// The value has the wrong primitive type.
    WrongType,
    /// The value fails its schema constraints.
    Invalid,
}

impl std::fmt::Display for SettingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownKey => f.write_str("unknown setting"),
            Self::WrongType => f.write_str("wrong setting type"),
            Self::Invalid => f.write_str("invalid setting value"),
        }
    }
}

impl std::error::Error for SettingError {}

/// Window appearance style (`windowStyle` setting).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowStyle {
    /// Rounded OS window corners, system outline/shadow, and subtle 1 px MiRef border.
    #[default]
    Rounded,
    /// Sharp 90° corners, no system outline, no 1 px MiRef border, and no drop shadow (PureRef-like).
    Square,
}

impl WindowStyle {
    /// Parse a `windowStyle` string setting (`"square"` vs `"rounded"`), defaulting to [`Self::Rounded`].
    pub fn from_setting(raw: Option<&str>) -> Self {
        match raw {
            Some(v) if v.eq_ignore_ascii_case("square") => Self::Square,
            _ => Self::Rounded,
        }
    }

    /// Resolve the window style from a setting lookup, mapping legacy `roundedWindowCorners` and
    /// `windowBorder` booleans when `windowStyle` is absent.
    pub fn from_lookup<'a>(get: impl Fn(&str) -> Option<&'a Value>) -> Self {
        if let Some(Value::Text(raw)) = get("windowStyle") {
            if raw.eq_ignore_ascii_case("square") {
                return Self::Square;
            }
            if raw.eq_ignore_ascii_case("rounded") {
                return Self::Rounded;
            }
        }
        if matches!(get("roundedWindowCorners"), Some(Value::Bool(false)))
            || matches!(get("windowBorder"), Some(Value::Bool(false)))
        {
            Self::Square
        } else {
            Self::Rounded
        }
    }

    /// Whether this style uses square, borderless, shadowless PureRef-like framing.
    pub const fn is_square(self) -> bool {
        matches!(self, Self::Square)
    }
}

/// Hidden marker (not a schema key) saved once the old "miref" navigation default moved to "pureref".
const NAV_MIGRATED: &str = "navPresetMigrated";

/// Current validated settings, including all defaults.
pub struct Settings {
    values: BTreeMap<String, Value>,
    pub(crate) ui_section: Option<String>,
    pub(crate) shortcuts_filter: String,
    pub(crate) update_status: UpdateStatus,
}

impl std::default::Default for Settings {
    fn default() -> Self {
        Self::new()
    }
}

impl Settings {
    /// Initialize every key from the desktop schema defaults.
    pub fn new() -> Self {
        let values = specs().iter().map(|spec| {
            let value = match spec.default {
                Default::Bool(value) => Value::Bool(value),
                Default::Int(value) => Value::Int(value),
                Default::Str(value) => Value::Text(value.into()),
                Default::Shortcuts => Value::Shortcuts(BTreeMap::new()),
                Default::TableStyles => Value::TableStyles(Vec::new()),
            };
            (spec.key.into(), value)
        }).collect::<BTreeMap<String, Value>>();
        let mut values = values;
        values.insert(NAV_MIGRATED.into(), Value::Bool(true));
        Self {
            values,
            ui_section: None,
            shortcuts_filter: String::new(),
            update_status: UpdateStatus::UpToDate,
        }
    }

    /// Update the software update status displayed in the About dialog.
    pub fn set_update_status(&mut self, status: UpdateStatus) {
        self.update_status = status;
    }

    /// Read the software update status displayed in the About dialog.
    pub fn update_status(&self) -> &UpdateStatus {
        &self.update_status
    }

    /// Look up a known setting's current value.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    /// Return the current validated user shortcut overrides map.
    pub fn shortcuts(&self) -> &BTreeMap<String, Vec<String>> {
        static EMPTY: std::sync::OnceLock<BTreeMap<String, Vec<String>>> = std::sync::OnceLock::new();
        match self.values.get("shortcuts") {
            Some(Value::Shortcuts(map)) => map,
            _ => EMPTY.get_or_init(BTreeMap::new),
        }
    }

    /// Return the current user-saved custom table colour styles.
    pub fn table_styles(&self) -> &[crate::table_style::SavedTableStyle] {
        match self.values.get("tableStyles") {
            Some(Value::TableStyles(list)) => list.as_slice(),
            _ => &[],
        }
    }

    /// Validate and normalize a value before replacing the current setting.
    pub fn set(&mut self, key: &str, mut value: Value) -> Result<(), SettingError> {
        let spec = specs().iter().find(|spec| spec.key == key).ok_or(SettingError::UnknownKey)?;
        match (&spec.kind, &mut value) {
            (Kind::Bool, Value::Bool(_)) => {},
            (Kind::Int { min, max }, Value::Int(value)) => *value = (*value).clamp(*min, *max),
            (Kind::Text { max_len }, Value::Text(value)) => {
                if value.chars().count() > *max_len {
                    return Err(SettingError::Invalid);
                }
                if key == "syncRelayUrl" {
                    *value = crate::sync::validate_relay_url(value).map_err(|_| SettingError::Invalid)?;
                }
            },
            (Kind::Choice(choices), Value::Text(value)) => {
                if !choices.iter().any(|(key, _)| *key == value) {
                    return Err(SettingError::Invalid);
                }
            },
            (Kind::Color { allow_empty }, Value::Text(value)) => {
                if !(value.is_empty() && *allow_empty) {
                    *value = color(value).ok_or(SettingError::Invalid)?;
                }
            },
            (Kind::Shortcuts, Value::Shortcuts(map)) => {
                let mut normalized = BTreeMap::new();
                for (action_id, specs) in map.iter() {
                    let Some(action) = crate::action::from_id(action_id) else {
                        return Err(SettingError::Invalid);
                    };
                    let mut clean = Vec::with_capacity(specs.len());
                    for raw in specs {
                        let norm = crate::keys::normalize_spec(raw).ok_or(SettingError::Invalid)?;
                        if crate::keys::is_reserved_spec(&norm) {
                            return Err(SettingError::Invalid);
                        }
                        if !clean.contains(&norm) {
                            clean.push(norm);
                        }
                    }
                    normalized.insert(action.id().into(), clean);
                }
                *map = normalized;
            },
            (Kind::TableStyles, Value::TableStyles(list)) => {
                let mut seen = std::collections::HashSet::new();
                let mut clean = Vec::with_capacity(list.len().min(crate::table_style::MAX_CUSTOM_STYLES));
                for item in std::mem::take(list) {
                    if clean.len() >= crate::table_style::MAX_CUSTOM_STYLES {
                        break;
                    }
                    let Some(norm) = item.normalize() else {
                        return Err(SettingError::Invalid);
                    };
                    if seen.insert(norm.id.clone()) {
                        clean.push(norm);
                    }
                }
                *list = clean;
            },
            _ => return Err(SettingError::WrongType),
        }
        self.values.insert(key.into(), value);
        Ok(())
    }

    /// Serialize the validated values as a JSON object.
    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.values).expect("setting values serialize to JSON")
    }

    /// Load valid entries independently, retaining defaults for damaged or unknown entries.
    pub fn from_json(text: &str) -> Self {
        let mut settings = Self::new();
        let mut has_view_filter = false;
        let mut has_window_style = false;
        let mut legacy_rounded: Option<bool> = None;
        let mut legacy_border: Option<bool> = None;
        let mut nav_migrated = false;
        if let Ok(serde_json::Value::Object(values)) = serde_json::from_str(text) {
            for (key, raw) in values {
                if key == NAV_MIGRATED {
                    nav_migrated = true;
                    continue;
                }
                if key == "roundedWindowCorners" {
                    if let serde_json::Value::Bool(v) = raw {
                        legacy_rounded = Some(v);
                    }
                    continue;
                }
                if key == "windowBorder" {
                    if let serde_json::Value::Bool(v) = raw {
                        legacy_border = Some(v);
                    }
                    continue;
                }
                if key == "shortcuts" {
                    if let Ok(report) = crate::keys::import_json_value(&raw) {
                        let _ = settings.set("shortcuts", Value::Shortcuts(report.overrides));
                    }
                    continue;
                }
                if key == "tableStyles" {
                    if let serde_json::Value::Array(entries) = raw {
                        let mut clean = Vec::new();
                        let mut seen = std::collections::HashSet::new();
                        for entry in entries {
                            if clean.len() >= crate::table_style::MAX_CUSTOM_STYLES {
                                break;
                            }
                            if let Ok(parsed) = serde_json::from_value::<crate::table_style::SavedTableStyle>(entry)
                                && let Some(norm) = parsed.normalize()
                                && seen.insert(norm.id.clone())
                            {
                                clean.push(norm);
                            }
                        }
                        let _ = settings.set("tableStyles", Value::TableStyles(clean));
                    }
                    continue;
                }
                if let Ok(value) = serde_json::from_value(raw) {
                    if settings.set(&key, value).is_ok() {
                        if key == "viewFilter" {
                            has_view_filter = true;
                        } else if key == "windowStyle" {
                            has_window_style = true;
                        }
                    }
                }
            }
        }
        // Map legacy `roundedWindowCorners` / `windowBorder` booleans into `windowStyle` when no
        // explicit `windowStyle` is present: turning off either moves the user to Square (PureRef).
        if !has_window_style && (legacy_rounded == Some(false) || legacy_border == Some(false)) {
            let _ = settings.set("windowStyle", Value::Text("square".into()));
        }
        // One-time move off the old default "miref" preset (no Option-drag pan) to PureRef controls. The marker
        // is written with every save, so a user who picks "miref" again afterwards keeps it.
        if !nav_migrated && settings.get("navPreset") == Some(&Value::Text("miref".into())) {
            let _ = settings.set("navPreset", Value::Text(crate::nav::DEFAULT_PRESET.into()));
        }
        // The dark default canvas moved from warm #171513 to PureRef's #181818: only a stored copy of the old
        // default goes back to "theme default"; any other colour the user chose stays.
        if matches!(settings.get("canvasBackground"), Some(Value::Text(v)) if v.eq_ignore_ascii_case(crate::theme::OLD_VOID_DARK_HEX)) {
            let _ = settings.set("canvasBackground", Value::Text(String::new()));
        }
        // Keep legacy `canvasGray` and `viewFilter` consistent across restarts.
        if !has_view_filter && settings.get("canvasGray") == Some(&Value::Bool(true)) {
            let _ = settings.set("viewFilter", Value::Text("grayscale".into()));
        } else if has_view_filter {
            let is_gray = matches!(settings.get("viewFilter"), Some(Value::Text(v)) if v == "grayscale");
            let _ = settings.set("canvasGray", Value::Bool(is_gray));
        }
        settings
    }

    /// Keys whose validated value differs from `base`, in schema order.
    ///
    /// Used to carry only this session's changes into a settings file other tabs wrote meanwhile.
    pub fn changed_keys(&self, base: &Settings) -> Vec<&'static str> {
        specs()
            .iter()
            .map(|spec| spec.key)
            .filter(|key| self.values.get(*key) != base.values.get(*key))
            .collect()
    }

    /// Copy every value named in `keys` from `source`, keeping all other values.
    fn copy_keys(&mut self, source: &Settings, keys: &[&'static str]) {
        for key in keys {
            if let Some(value) = source.values.get(*key) {
                self.values.insert((*key).into(), value.clone());
            }
        }
    }
}

/// Merge this session's changes into a settings file another tab wrote since `base`.
///
/// Every live tab of a process shares one `settings.json`. A tab that switched the theme must not
/// revert the accent change another tab saved a moment earlier, so the concurrently written
/// `stored` catalog is the base and only the keys this session changed since `base` are applied on
/// top. Both inputs are already validated, so the merged values stay valid.
pub fn merge_stored(stored: Settings, base: &Settings, local: &Settings) -> Settings {
    let mut merged = stored;
    let keys = local.changed_keys(base);
    merged.copy_keys(local, &keys);
    merged
}

/// Validate and persist one setting into the shared `settings.json`, merging concurrent changes.
///
/// `settings` is updated in memory, then the value is written into the file as it is on disk now:
/// other tabs' settings survive, and this session does not resurrect the values it loaded at
/// startup. An invalid value is rejected before it reaches memory.
pub fn save_key(
    store: &dyn crate::Store,
    settings: &mut Settings,
    key: &str,
    value: Value,
) -> anyhow::Result<()> {
    settings.set(key, value)?;
    let Some(value) = settings.values.get(key).cloned() else {
        anyhow::bail!("setting {key} disappeared after validation");
    };
    write_keys(store, [(key, value)])
}

/// Persist one UI change spanning several legacy keys in a single write.
pub(crate) fn save_keys(
    store: &dyn crate::Store,
    settings: &mut Settings,
    values: &[(&str, Value)],
) -> anyhow::Result<()> {
    let mut staged = Settings::new();
    let mut normalized = Vec::with_capacity(values.len());
    for (key, value) in values {
        staged.set(key, value.clone())?;
        let actual = staged.values.get(*key).expect("validated setting");
        normalized.push(((*key).to_owned(), actual.clone()));
    }
    write_keys(store, normalized.iter().map(|(key, value)| (key.as_str(), value.clone())))?;
    settings.values.extend(normalized);
    Ok(())
}

fn write_keys<'a>(store: &dyn crate::Store, values: impl IntoIterator<Item = (&'a str, Value)>) -> anyhow::Result<()> {
    let mut on_disk = store
        .read("settings.json")
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| Settings::from_json(&text))
        .unwrap_or_else(Settings::new);
    on_disk.values.extend(values.into_iter().map(|(key, value)| (key.into(), value)));
    store
        .write("settings.json", on_disk.to_json().as_bytes())
        .map_err(|err| anyhow::anyhow!("Could not save settings: {err}"))?;
    Ok(())
}

/// Validate and persist one setting into the shared `settings.json` without a session snapshot.
///
/// Used where no `Core` exists yet, notably the off-thread library-root move: its verified switch
/// step must make the new folder durable before the old boards are removed. Concurrent tabs' values
/// survive because only `key` is written into the file as it is on disk now.
pub fn save_value(store: &dyn crate::Store, key: &str, value: Value) -> anyhow::Result<Settings> {
    // Validate through the schema before touching the file (unknown keys and bad values never land).
    Settings::new().set(key, value.clone())?;
    let mut on_disk = store
        .read("settings.json")
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| Settings::from_json(&text))
        .unwrap_or_else(Settings::new);
    on_disk.values.insert(key.into(), value);
    store
        .write("settings.json", on_disk.to_json().as_bytes())
        .map_err(|err| anyhow::anyhow!("Could not save settings: {err}"))?;
    Ok(on_disk)
}

/// Persist every value this session changed since `base` into the shared `settings.json`.
///
/// The ordinary settings save must not write this core's whole snapshot: another tab may have
/// changed a different key since `base` was loaded, and replacing the file would revert it. The
/// merged on-disk catalog becomes this session's settings, so the values it shows are the ones the
/// file (and every other tab) now has.
pub fn save_changed(
    store: &dyn crate::Store,
    base: &Settings,
    settings: &mut Settings,
) -> anyhow::Result<()> {
    let stored = store
        .read("settings.json")
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| Settings::from_json(&text))
        .unwrap_or_else(Settings::new);
    let merged = merge_stored(stored, base, settings);
    store
        .write("settings.json", merged.to_json().as_bytes())
        .map_err(|err| anyhow::anyhow!("Could not save settings: {err}"))?;
    let ui_section = settings.ui_section.clone();
    let shortcuts_filter = settings.shortcuts_filter.clone();
    let update_status = settings.update_status.clone();
    *settings = merged;
    settings.ui_section = ui_section;
    settings.shortcuts_filter = shortcuts_filter;
    settings.update_status = update_status;
    Ok(())
}

fn color(value: &str) -> Option<String> {
    let hex = value.strip_prefix('#')?;
    if !matches!(hex.len(), 3 | 6) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let expanded = if hex.len() == 3 {
        hex.chars().flat_map(|character| [character, character]).collect::<String>()
    } else {
        hex.into()
    };
    Some(format!("#{expanded}").to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    #[test]
    fn spec_keys_are_unique_and_every_default_round_trips_through_set() {
        let mut seen = std::collections::HashSet::new();
        let mut settings = Settings::new();
        for spec in specs() {
            assert!(seen.insert(spec.key), "duplicate settings key {}", spec.key);
            let default = settings.get(spec.key).cloned().unwrap_or_else(|| panic!("no default for {}", spec.key));
            settings.set(spec.key, default.clone()).unwrap_or_else(|e| panic!("{}: {e:?}", spec.key));
            assert_eq!(settings.get(spec.key), Some(&default), "{} default changes through set", spec.key);
        }
        let opacity = specs().iter().find(|s| s.key == "appOpacity").expect("appOpacity spec");
        assert!(matches!(opacity.scope, Scope::User));
    }

    #[test]
    fn connection_defaults_to_internet_and_a_stored_lan_choice_stays() {
        assert_eq!(Settings::new().get("syncConnection"), Some(&Value::Text("internet".into())));
        let stored = Settings::from_json(r#"{"syncConnection":"lan"}"#);
        assert_eq!(stored.get("syncConnection"), Some(&Value::Text("lan".into())));
    }

    #[test]
    fn old_default_canvas_background_migrates_but_custom_colours_stay() {
        let old = Settings::from_json(r##"{"canvasBackground":"#171513"}"##);
        assert_eq!(old.get("canvasBackground"), Some(&Value::Text("".into())));
        let custom = Settings::from_json(r##"{"canvasBackground":"#123456"}"##);
        assert_eq!(custom.get("canvasBackground"), Some(&Value::Text("#123456".into())));
        assert_eq!(crate::theme::VOID_DARK, 0x1818_18ff, "PureRef canvas #181818");
        assert_eq!(crate::theme::SHEET_DARK, 0x1d1d_1dff, "PureRef Canvas region #1d1d1d");
    }

    #[test]
    fn defaults_match_studio() {
        let settings = Settings::new();
        assert_eq!(settings.get("canvasBackground"), Some(&Value::Text("".into())));
        assert_eq!(settings.get("grid"), Some(&Value::Text("dots".into())));
        assert_eq!(settings.get("snap"), Some(&Value::Bool(false)));
        assert_eq!(settings.get("canvasGray"), Some(&Value::Bool(false)));
        assert_eq!(settings.get("keepDefault"), Some(&Value::Text("ask".into())));
        assert_eq!(settings.get("wheel"), Some(&Value::Text("zoom".into())));
        assert_eq!(settings.get("selectAllOnEdit"), Some(&Value::Bool(false)));
        assert_eq!(settings.get("showComments"), Some(&Value::Bool(true)));
        assert_eq!(settings.get("autoplayMedia"), Some(&Value::Bool(true)));
        assert_eq!(settings.get("textureBudget"), Some(&Value::Int(256)));
        assert_eq!(settings.get("sharpText"), Some(&Value::Bool(true)));
        assert_eq!(settings.get("displayName"), Some(&Value::Text("Me".into())));
        assert_eq!(settings.get("userColor"), Some(&Value::Text("#2458d3".into())));
        assert_eq!(settings.get("appOpacity"), Some(&Value::Int(100)));
    }

    #[test]
    fn application_opacity_defaults_to_opaque_and_clamps_to_the_safe_range() {
        let mut settings = Settings::new();
        assert_eq!(settings.set("appOpacity", Value::Int(40)), Ok(()));
        assert_eq!(settings.get("appOpacity"), Some(&Value::Int(40)));
        assert_eq!(settings.set("appOpacity", Value::Int(1)), Ok(()));
        assert_eq!(settings.get("appOpacity"), Some(&Value::Int(theme::MIN_APP_OPACITY)));
        assert_eq!(settings.set("appOpacity", Value::Int(250)), Ok(()));
        assert_eq!(settings.get("appOpacity"), Some(&Value::Int(100)));
        assert_eq!(settings.set("appOpacity", Value::Text("80".into())), Err(SettingError::WrongType));
    }

    #[test]
    fn set_clamps_int_and_rejects_bad_values() {
        let mut settings = Settings::new();
        assert_eq!(settings.set("textureBudget", Value::Int(10)), Ok(()));
        assert_eq!(settings.get("textureBudget"), Some(&Value::Int(64)));
        assert_eq!(settings.set("textureBudget", Value::Int(9000)), Ok(()));
        assert_eq!(settings.get("textureBudget"), Some(&Value::Int(2048)));
        assert_eq!(settings.set("grid", Value::Text("hex".into())), Err(SettingError::Invalid));
        assert_eq!(settings.set("snap", Value::Text("true".into())), Err(SettingError::WrongType));
        assert_eq!(settings.set("userColor", Value::Text("red".into())), Err(SettingError::Invalid));
        assert_eq!(settings.set("userColor", Value::Text("".into())), Err(SettingError::Invalid));
        assert_eq!(settings.set("displayName", Value::Text("x".repeat(41))), Err(SettingError::Invalid));
        assert_eq!(settings.set("future", Value::Bool(true)), Err(SettingError::UnknownKey));
        assert_eq!(settings.set("userColor", Value::Text("#AbC".into())), Ok(()));
        assert_eq!(settings.get("userColor"), Some(&Value::Text("#aabbcc".into())));
        assert_eq!(settings.set("userColor", Value::Text("#ABCDEF".into())), Ok(()));
        assert_eq!(settings.get("userColor"), Some(&Value::Text("#abcdef".into())));
    }

    #[test]
    fn from_json_keeps_good_values_and_drops_bad() {
        let settings = Settings::from_json(r#"{"snap":true,"grid":"hex","future":1}"#);
        assert_eq!(settings.get("snap"), Some(&Value::Bool(true)));
        assert_eq!(settings.get("grid"), Some(&Value::Text("dots".into())));
        assert_eq!(settings.get("future"), None);
        assert_eq!(Settings::from_json("not json").to_json(), Settings::new().to_json());
        let damaged = Settings::from_json(r#"{"snap":true,"grid":{},"displayName":null}"#);
        assert_eq!(damaged.get("snap"), Some(&Value::Bool(true)));
        assert_eq!(damaged.get("grid"), Some(&Value::Text("dots".into())));
        assert_eq!(damaged.get("displayName"), Some(&Value::Text("Me".into())));
    }

    #[test]
    fn old_miref_nav_default_moves_to_pureref_once() {
        let nav = |s: &Settings| s.get("navPreset").cloned();
        let text = |v: &str| Some(Value::Text(v.into()));
        // A file from before the migration keeps the old default: it moves to PureRef (Option-drag pans).
        let migrated = Settings::from_json(r#"{"navPreset":"miref","snap":true}"#);
        assert_eq!(nav(&migrated), text("pureref"));
        assert_eq!(nav(&Settings::from_json(r#"{"navPreset":"maya"}"#)), text("maya"));
        // Picking "miref" afterwards (from a migrated file or a fresh install) survives a restart.
        for mut s in [migrated, Settings::new()] {
            s.set("navPreset", Value::Text("miref".into())).unwrap();
            assert_eq!(nav(&Settings::from_json(&s.to_json())), text("miref"));
        }
    }

    #[test]
    fn json_roundtrip() {
        let mut settings = Settings::new();
        settings.set("snap", Value::Bool(true)).unwrap();
        settings.set("displayName", Value::Text("Tiếng Việt".into())).unwrap();
        settings.set("accentColor", Value::Text("#3a9d8f".into())).unwrap();
        assert_eq!(Settings::from_json(&settings.to_json()).to_json(), settings.to_json());
        assert_eq!(
            Settings::from_json(&settings.to_json()).get("accentColor"),
            Some(&Value::Text("#3a9d8f".into())),
        );
    }

    #[test]
    fn accent_color_default_validation_and_roundtrip() {
        let mut settings = Settings::new();
        assert_eq!(
            settings.get("accentColor"),
            Some(&Value::Text(theme::ACCENT_DEFAULT_HEX.into())),
        );
        assert_eq!(settings.set("accentColor", Value::Text("".into())), Err(SettingError::Invalid));
        assert_eq!(settings.set("accentColor", Value::Text("blue".into())), Err(SettingError::Invalid));
        assert_eq!(settings.set("accentColor", Value::Text("#DCA74E".into())), Ok(()));
        assert_eq!(settings.get("accentColor"), Some(&Value::Text("#dca74e".into())));
        let restored = Settings::from_json(&settings.to_json());
        assert_eq!(restored.get("accentColor"), Some(&Value::Text("#dca74e".into())));
    }

    #[test]
    fn tool_style_defaults_json_roundtrip_and_no_shortcuts_collision() {
        let mut settings = Settings::new();
        assert_eq!(settings.get("toolStyleDefaults"), Some(&Value::Text("{}".into())));
        assert_eq!(settings.get("shortcuts"), Some(&Value::Shortcuts(BTreeMap::new())));

        let payload = r##"{"shape:arrow":{"strokeColor":"#ff0000","strokeWidth":6.0,"strokeStyle":"dashed","endHead":"arrow","shadow":true}}"##;
        assert_eq!(settings.set("toolStyleDefaults", Value::Text(payload.into())), Ok(()));
        let restored = Settings::from_json(&settings.to_json());
        assert_eq!(restored.get("toolStyleDefaults"), Some(&Value::Text(payload.into())));
        assert_eq!(restored.get("shortcuts"), Some(&Value::Shortcuts(BTreeMap::new())));
    }

    #[test]
    fn concurrent_sessions_keep_each_others_settings_changes() {
        let base = Settings::new();
        let mut theme_tab = Settings::new();
        theme_tab.set("theme", Value::Text("light".into())).unwrap();
        let mut accent_tab = Settings::new();
        accent_tab.set("accentColor", Value::Text("#ff8800".into())).unwrap();

        // The accent tab saved `settings.json` last: the theme tab's change must survive the merge.
        let merged = merge_stored(accent_tab, &base, &theme_tab);
        assert_eq!(merged.get("theme"), Some(&Value::Text("light".into())));
        assert_eq!(merged.get("accentColor"), Some(&Value::Text("#ff8800".into())));
        // A tab that changed nothing never reverts the file another tab wrote.
        let unchanged = merge_stored(Settings::from_json(&merged.to_json()), &base, &base);
        assert_eq!(unchanged.to_json(), merged.to_json());

        // Writing one key onto the shared file keeps the sibling's unrelated value.
        let store = crate::library::tests::Memory::default();
        let sibling = Settings::from_json(r##"{"accentColor":"#ff8800"}"##);
        store.write("settings.json", sibling.to_json().as_bytes()).unwrap();
        let mut mine = Settings::new();
        save_key(&store, &mut mine, "libraryFolder", Value::Text("/lib".into())).unwrap();
        assert_eq!(mine.get("libraryFolder"), Some(&Value::Text("/lib".into())));
        let on_disk = Settings::from_json(&String::from_utf8(store.read("settings.json").unwrap()).unwrap());
        assert_eq!(on_disk.get("libraryFolder"), Some(&Value::Text("/lib".into())));
        assert_eq!(
            on_disk.get("accentColor"),
            Some(&Value::Text("#ff8800".into())),
            "the sibling tab's accent survives this tab's write"
        );

        // An ordinary full-snapshot save merges only the keys this tab changed instead of rewriting
        // the file, so it cannot revert a newer sibling value or resurrect an older one.
        let mut theme_tab = Settings::from_json(r##"{"accentColor":"#ff8800"}"##);
        theme_tab.set("theme", Value::Text("light".into())).unwrap();
        save_changed(&store, &base, &mut theme_tab).unwrap();
        let on_disk = Settings::from_json(&String::from_utf8(store.read("settings.json").unwrap()).unwrap());
        assert_eq!(on_disk.get("theme"), Some(&Value::Text("light".into())));
        assert_eq!(on_disk.get("accentColor"), Some(&Value::Text("#ff8800".into())));
        assert_eq!(
            on_disk.get("libraryFolder"),
            Some(&Value::Text("/lib".into())),
            "a key this tab never edited survives the save"
        );
        assert_eq!(
            theme_tab.get("libraryFolder"),
            Some(&Value::Text("/lib".into())),
            "the saving tab adopts the merged file as its new base"
        );
    }

    #[test]
    fn window_style_defaults_migrates_legacy_keys_and_roundtrips() {
        assert_eq!(Settings::new().get("windowStyle"), Some(&Value::Text("rounded".into())));
        assert_eq!(Settings::new().get("roundedWindowCorners"), None);
        assert_eq!(Settings::new().get("windowBorder"), None);

        let cases = [
            (r#"{}"#, "rounded", WindowStyle::Rounded),
            (r#"{"roundedWindowCorners":true,"windowBorder":true}"#, "rounded", WindowStyle::Rounded),
            (r#"{"roundedWindowCorners":false,"windowBorder":false}"#, "square", WindowStyle::Square),
            (r#"{"roundedWindowCorners":false}"#, "square", WindowStyle::Square),
            (r#"{"windowBorder":false}"#, "square", WindowStyle::Square),
            (r#"{"windowStyle":"square"}"#, "square", WindowStyle::Square),
            (r#"{"windowStyle":"rounded","roundedWindowCorners":false,"windowBorder":false}"#, "rounded", WindowStyle::Rounded),
            (r#"{"windowStyle":"invalid","roundedWindowCorners":false}"#, "square", WindowStyle::Square),
            (r#"{"windowStyle":"invalid"}"#, "rounded", WindowStyle::Rounded),
        ];
        for (json, expected_str, expected_enum) in cases {
            let parsed = Settings::from_json(json);
            assert_eq!(parsed.get("windowStyle"), Some(&Value::Text(expected_str.into())), "json={json}");
            assert_eq!(WindowStyle::from_lookup(|k| parsed.get(k)), expected_enum, "json={json}");
            let reparsed = Settings::from_json(&parsed.to_json());
            assert_eq!(reparsed.get("windowStyle"), Some(&Value::Text(expected_str.into())), "roundtrip={json}");
        }

        let mut direct = std::collections::HashMap::new();
        assert_eq!(WindowStyle::from_lookup(|k| direct.get(k)), WindowStyle::Rounded);
        direct.insert("roundedWindowCorners", Value::Bool(false));
        assert_eq!(WindowStyle::from_lookup(|k| direct.get(k)), WindowStyle::Square);
        direct.insert("windowStyle", Value::Text("rounded".into()));
        assert_eq!(WindowStyle::from_lookup(|k| direct.get(k)), WindowStyle::Rounded);
    }
}
