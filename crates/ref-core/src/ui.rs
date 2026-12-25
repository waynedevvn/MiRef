//! Platform-neutral description of dialogs, panels, menus and toolbars.
//!
//! The core builds a tree of [`Node`]s; each shell draws it with its own widgets and sends every
//! user change back as [`Event::Ui`](crate::Event::Ui) carrying the node `id` and a [`Value`].
//! Shells never decide labels, options, limits or enabled state: all of it is in the tree.

/// One element of a panel. `id` is stable across rebuilds and is what the shell reports back.
#[derive(Clone, PartialEq, serde::Serialize)]
pub struct Node {
    /// Stable identifier, unique within one panel tree.
    pub id: String,
    /// What to draw.
    pub widget: Widget,
    /// Child nodes for containers (`Stack`, `Row`, `Grid`, `Group`, `Card`, `Popover` content, `Menu`).
    pub children: Vec<Node>,
    /// Character ranges (`start..end`) of the label to draw emphasised (palette fuzzy-match spans).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub highlight: Vec<(usize, usize)>,
    /// Id of the row this node is anchored to (the `ctx:sub:<key>` trigger for a `ctx:submenu`), so a shell
    /// can place it beside that row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    /// `Some(on)` marks a menu row as a checkbox row: the shell draws a square checkbox on the left
    /// (filled with a tick when `on`, an empty outline when off) and no icon or right-hand tick.
    /// The row's `Button::selected` mirrors `on`, so shells that ignore this field render as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
}

/// Text emphasis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    /// Regular text.
    Normal,
    /// Secondary text.
    Muted,
    /// Validation or failure message.
    Error,
}

/// Tooltip shown on dialog/panel close buttons.
pub const CLOSE_TOOLTIP: &str = crate::i18n::tr_key("Close");
/// Tooltip shown on the Windows minimise caption button.
pub const WIN_CAPTION_MINIMIZE: &str = "Minimize";
/// Tooltip shown on the Windows maximise caption button.
pub const WIN_CAPTION_MAXIMIZE: &str = "Maximize";
/// Tooltip shown on the Windows restore caption button.
pub const WIN_CAPTION_RESTORE: &str = "Restore";
/// Tooltip shown on the Windows close caption button.
pub const WIN_CAPTION_CLOSE: &str = "Close";
/// Keyboard shortcut hint shown on dialog/panel close button tooltips.
pub const CLOSE_SHORTCUT: &str = "Esc";
/// Tooltip shown on dismissible toast close buttons.
pub const DISMISS_TOOLTIP: &str = crate::i18n::tr_key("Dismiss");
/// Accessible name of the web colour picker's hue slider (translate with `tr`).
pub const HUE_SLIDER_LABEL: &str = crate::i18n::tr_key("Hue");
/// Accessible name of the web colour picker's saturation/brightness area (translate with `tr`).
pub const SHADE_AREA_LABEL: &str = crate::i18n::tr_key("Saturation and brightness");
/// Placeholder hex string shown in non-clearable colour inputs.
pub const HEX_PLACEHOLDER: &str = "#ffffff";
/// Channel labels for the RGB sliders in the colour picker (`16-selection-text.html`).
pub const RGB_CHANNELS: [&str; 3] = ["R", "G", "B"];

/// Tooltip text for a stepper's decrease button.
pub fn stepper_decrease_tooltip(label: &str) -> String {
    if label.is_empty() {
        crate::i18n::tr("Decrease").into_owned()
    } else {
        crate::i18n::trf("Decrease {label}", &[("label", &label.to_lowercase())])
    }
}

/// Tooltip text for a stepper's increase button.
pub fn stepper_increase_tooltip(label: &str) -> String {
    if label.is_empty() {
        crate::i18n::tr("Increase").into_owned()
    } else {
        crate::i18n::trf("Increase {label}", &[("label", &label.to_lowercase())])
    }
}

/// Tooltip text for the avatar stack overflow badge (`+N`).
pub fn avatar_overflow_tooltip(overflow: usize) -> String {
    crate::i18n::trf("{count} more online", &[("count", &overflow.to_string())])
}

/// Semantic header role of a cell inside an inline board table (`20-table.html`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TableCellRole {
    /// Regular body cell.
    Body,
    /// Cell in the table's header row (`header_row && row == 0`).
    HeaderRow,
    /// Cell in the table's header column (`header_col && col == 0` and not in the header row).
    HeaderCol,
}

/// Semantic status shown by table cells in `20-table.html`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TableStatusTone {
    /// Approved work (`--live`).
    Approved,
    /// Work still being drafted (`--muted`).
    Draft,
    /// Work waiting in the queue (`--muted`).
    Queued,
}

/// Map a table cell's displayed text to its semantic status, ignoring surrounding whitespace and case.
pub fn table_status_tone(text: &str) -> Option<TableStatusTone> {
    match text.trim().to_ascii_lowercase().as_str() {
        "approved" => Some(TableStatusTone::Approved),
        "draft" => Some(TableStatusTone::Draft),
        "queued" => Some(TableStatusTone::Queued),
        _ => None,
    }
}

#[cfg(test)]
mod table_status_tests {
    use super::{table_status_tone, TableStatusTone};

    #[test]
    fn maps_known_statuses_case_insensitively() {
        assert_eq!(table_status_tone("  aPpRoVeD "), Some(TableStatusTone::Approved));
        assert_eq!(table_status_tone("DRAFT"), Some(TableStatusTone::Draft));
        assert_eq!(table_status_tone("queued"), Some(TableStatusTone::Queued));
        assert_eq!(table_status_tone("review"), None);
    }
}

#[cfg(test)]
mod adjust_handle_tests {
    use super::{clamp_adjust_handle, AdjustHistogram};

    fn histogram(black: f32, mid: f32, white: f32) -> AdjustHistogram {
        AdjustHistogram {
            bars: Vec::new(),
            levels_black: black,
            levels_mid: mid,
            levels_white: white,
            labels: ["Black point".into(), "Midpoint".into(), "White point".into()],
        }
    }

    #[test]
    fn keyboard_nudges_stay_inside_the_guarded_handle_ranges() {
        let h = histogram(0.79, 0.795, 0.8);
        // Black may not reach White, White may not reach Black, and Mid keeps a 5% guard on both sides.
        assert_eq!(clamp_adjust_handle(0, 0.8, h.levels_black, h.levels_white), 0.79);
        assert_eq!(clamp_adjust_handle(2, 0.79, h.levels_black, h.levels_white), 0.8);
        assert!((clamp_adjust_handle(1, 0.0, h.levels_black, h.levels_white) - 0.7905).abs() < 1e-6);
        assert!((clamp_adjust_handle(1, 1.0, h.levels_black, h.levels_white) - 0.7995).abs() < 1e-6);
        assert_eq!(h.handle_range(0), (0., 0.79));
    }
}

/// Visual style for [`Widget::ActionButton`], matching the `.btn-*` classes in `tokens.css`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ButtonKind {
    /// Raised graphite button (`.btn-surface`).
    Surface,
    /// Transparent button that fills on hover (`.btn-ghost`).
    Ghost,
    /// Burnished ochre gold primary CTA (`.btn-gold`).
    Gold,
    /// Soft gold tinted active button (`.btn-gold-soft`).
    GoldSoft,
    /// Quiet destructive red text button (`.btn-danger-quiet`).
    DangerQuiet,
}

/// Core-selected text layout styles for values whose presentation must stay stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TextStyle {
    /// Caption that can wrap across the available width (`37-import-pur.html` foot note).
    CaptionWrap,
    /// Tabular numeric value with a fixed minimum width (`37-import-pur.html` elapsed value).
    TabularValue,
    /// A line of a code to copy by hand (recovery code): monospace, centred, wide letter spacing.
    Code,
}

/// Visual tone for [`Widget::Badge`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BadgeTone {
    /// Neutral graphite pill.
    Neutral,
    /// Burnished ochre gold accent pill.
    Gold,
    /// Jade live/online/head pill.
    Live,
    /// Amber warning/guard pill.
    Warn,
    /// Muted coral danger/error pill.
    Danger,
    /// Peer-coloured dot using `theme::PEER_COLORS[index % 5]`.
    Peer(u8),
}

/// Which brand artwork to draw for [`Widget::Brand`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BrandKind {
    /// Square joined-M/R app mark in its own rounded tile (`miref-mark.svg`).
    Mark,
    /// Full horizontal mark and `"MiRef"` block wordmark (`miref-wordmark.svg` / `miref-wordmark-light.svg`).
    Wordmark,
}

/// Visual tone for [`Widget::Toast`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ToastTone {
    /// Positive or informational notice (`--live`).
    Notice,
    /// Neutral in-progress notice (spinner, `--muted`).
    Progress,
    /// Warning or protected-version alert (`--warn`).
    Warn,
    /// Error toast (`--danger`).
    Error,
}

/// Visual layout style for [`Widget::Tabs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TabStyle {
    /// Compact page-bar tabs (`.page-tab`, gold-soft active).
    Page,
    /// Inset two-or-more-column panel tabs (`.lp-tabs`, raised active).
    Panel,
    /// Vertical sidebar navigation list (`.settings-nav`, gold-soft active).
    Sidebar,
}

/// Visual presentation of a [`Widget::SwatchButton`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SwatchStyle {
    /// Filled rounded square with a subtle border (or checker when empty).
    #[default]
    Fill,
    /// An "A" glyph with a colour underline bar (for text colour).
    Text,
}

/// One member inside a [`Widget::AvatarStack`].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvatarItem {
    /// Stable peer identifier reported back as `Value::Text(id)` when clicked, empty if non-interactive.
    pub id: String,
    /// One- or two-letter initials drawn inside the circle.
    pub initials: String,
    /// Index into `theme::PEER_COLORS` (`0..=4`).
    pub peer_index: u8,
    /// Optional tooltip name.
    pub name: String,
    /// Optional online/offline presence dot (`None` hides the dot).
    pub online: Option<bool>,
    /// Highlighted as the collaborator currently being followed.
    pub active: bool,
    /// Optional cached avatar image path or URL (falls back to `initials` when `None`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// State of [`Widget::BoardMark`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BoardMark {
    /// The tiles light up one after another.
    Opening,
    /// A lock: a sign-in or a password comes first.
    Locked,
    /// A clock: someone else has to act.
    Waiting,
    /// An exclamation mark: it did not work now, but may later.
    Problem,
    /// Greyed out: this link or request is over.
    Ended,
}

/// The fixed widget set every shell implements.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Widget {
    /// Children stacked top to bottom.
    Stack {
        /// Space between children in points.
        gap: f32,
    },
    /// Children laid out left to right.
    Row {
        /// Space between children in points.
        gap: f32,
    },
    /// Flexible empty space inside a `Row`: takes the remaining width, pushing later siblings to the right edge.
    Spacer,
    /// Children laid out in a responsive grid.
    Grid {
        /// Minimum width of each column in points.
        min_width: f32,
        /// Render at most this many rows, using the shell's column count.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_rows: Option<u16>,
    },
    /// A titled section of a dialog.
    Group {
        /// Section title.
        title: String,
    },
    /// A modal dialog. Closing it sends `Value::Click` with the dialog id.
    Dialog {
        /// Dialog title.
        title: String,
    },
    /// Static text.
    Text {
        /// The text.
        text: String,
        /// Emphasis.
        tone: Tone,
    },
    /// Text with a semantic layout style selected by the core.
    TextStyled {
        /// Visible string.
        text: String,
        /// Text emphasis.
        tone: Tone,
        /// Layout style for the shell.
        style: TextStyle,
    },
    /// A button with a text label and optional icon.
    Button {
        /// Visible label.
        label: String,
        /// Icon asset filename, for example `duplicate.svg`.
        icon: Option<String>,
        /// Shortcut shown next to the label, already formatted (`⇧⌘]`).
        shortcut: Option<String>,
        /// Drawn as the active choice.
        selected: bool,
        /// Not clickable.
        disabled: bool,
        /// Drawn as a destructive action.
        danger: bool,
        /// Colour shown as a small square in place of the icon (`#rrggbb`), for colour pickers.
        swatch: Option<String>,
    },
    /// A styled Studio button (`.btn-surface`, `.btn-ghost`, `.btn-gold`, `.btn-gold-soft`, `.btn-danger-quiet`).
    ActionButton {
        /// Visible label.
        label: String,
        /// Optional icon asset filename, for example `plus.svg`.
        icon: Option<String>,
        /// Optional shortcut hint.
        shortcut: Option<String>,
        /// Visual style from `tokens.css`.
        kind: ButtonKind,
        /// Not clickable.
        disabled: bool,
    },
    /// A square icon-only button. `tooltip` is also its accessible name.
    IconButton {
        /// Icon asset filename, or `sticker:<key>` for reaction artwork the shell draws from `sticker::pieces`.
        icon: String,
        /// Tooltip and accessible name.
        tooltip: String,
        /// Drawn as the active choice.
        selected: bool,
        /// Not clickable.
        disabled: bool,
    },
    /// The grip on a floating bar's left edge. Pressing it never reaches the canvas. The shell
    /// reports `Value::Point(x, y)` while it is dragged (`x`, `y` = the bar's new top-left in window
    /// pixels, from the bar's position at press time plus the pointer delta) and `Value::DoubleClick`
    /// to reset the bar to its default place.
    DragHandle {
        /// Tooltip and accessible name.
        tooltip: String,
    },
    /// A full-width selectable row that previews a stroke at its real thickness, like the line
    /// menu in macOS Preview. The core expands the stroke geometry; shells only draw it.
    StrokeRow {
        /// Accessible name and tooltip.
        label: String,
        /// Visible label next to the preview (`Solid`, `End`); empty for a width row.
        text: String,
        /// Right-aligned value (`4 pt`) for width rows; empty when the row has no value.
        value: String,
        /// Rendered stroke thickness in row points, already capped to the preview limit.
        width: f32,
        /// Preview length in points, including the stroke's insets.
        length: f32,
        /// Row-local polylines to stroke, already expanded for the stroke style.
        paths: Vec<Vec<[f32; 2]>>,
        /// Filled discs for dot line ends, as `[cx, cy, radius]`.
        dots: Vec<[f32; 3]>,
        /// Row height in points.
        height: f32,
        /// Current stroke colour (`#rrggbb`), empty for the theme ink.
        color: String,
        /// Drawn as the current choice with a check mark.
        selected: bool,
        /// Not clickable.
        disabled: bool,
    },
    /// The line-style trigger: a small live stroke preview, the current width (`4 pt`), and an
    /// arrow glyph when the line has arrow ends. Used as a popover trigger in the toolbar.
    StrokeButton {
        /// Accessible name and tooltip.
        label: String,
        /// Current width, already formatted (`4 pt`).
        text: String,
        /// Rendered stroke thickness, already capped to the preview limit.
        width: f32,
        /// Preview length in points, including the stroke's insets.
        length: f32,
        /// Preview polylines in the trigger's local space.
        paths: Vec<Vec<[f32; 2]>>,
        /// Filled discs for dot line ends, as `[cx, cy, radius]`.
        dots: Vec<[f32; 3]>,
        /// Trigger height in points.
        height: f32,
        /// Current stroke colour (`#rrggbb`), empty for the theme ink.
        color: String,
        /// Arrow-end glyph (`→`, `←`, `↔`); empty when the line has no arrow ends.
        arrow: String,
        /// Drawn as an open/active trigger.
        selected: bool,
        /// Not clickable.
        disabled: bool,
    },
    /// A colour trigger: the swatch only (no hex text). Reports `Value::Click`.
    SwatchButton {
        /// Accessible name and tooltip.
        label: String,
        /// Current colour (`#rrggbb`), empty for the no-fill checker.
        swatch: String,
        /// Visual presentation: filled rounded square (`Fill`) or "A" with colour underline (`Text`).
        style: SwatchStyle,
        /// Drawn as an open/active trigger.
        selected: bool,
        /// Not clickable.
        disabled: bool,
    },
    /// An on/off switch. Reports `Value::Bool`.
    Toggle {
        /// Visible label.
        label: String,
        /// Current state.
        value: bool,
        /// Not changeable.
        disabled: bool,
    },
    /// Single-line text input. Reports `Value::Text` when the user commits (Enter or blur).
    Field {
        /// Visible label, empty for none.
        label: String,
        /// Current text.
        value: String,
        /// Hint shown when empty.
        placeholder: String,
        /// Maximum length in characters.
        max_len: usize,
        /// Error message under the field, empty for none.
        error: String,
        /// Shown but not editable.
        disabled: bool,
    },
    /// Inline editable cell inside a board table (`20-table.html`). Reports `Value::Text`.
    TableCell {
        /// Accessible label (e.g. `"Row 1, column 1"`).
        label: String,
        /// Current text.
        value: String,
        /// Maximum length in characters.
        max_len: usize,
        /// Shown but not editable.
        disabled: bool,
        /// Semantic header role decided by the core.
        role: TableCellRole,
        /// Optional semantic status dot decided by the core (`Approved`, `Draft`, `Queued`).
        status: Option<TableStatusTone>,
    },
    /// Number with minus and plus buttons. Reports `Value::Number`; the core clamps and steps.
    Stepper {
        /// Accessible name.
        label: String,
        /// Current value, as shown.
        value: String,
        /// Minus button enabled.
        can_decrease: bool,
        /// Plus button enabled.
        can_increase: bool,
        /// Preset values for a list under the number (empty: the number is plain text). Choosing one reports
        /// `Value::Text` with the option value; the option equal to `value` is checked.
        options: Vec<Choice>,
    },
    /// Two to five mutually exclusive options. Reports `Value::Text` with the option value.
    Segmented {
        /// Accessible name; also the visible caption when `show_label` is true.
        label: String,
        /// `(value, label, icon)` for each option.
        options: Vec<Choice>,
        /// Value of the chosen option.
        value: String,
        /// Draw the label caption above the control; false keeps it as the accessible name only.
        show_label: bool,
    },
    /// A custom list picker for more options. Reports `Value::Text`. Never a native select.
    Select {
        /// Visible label.
        label: String,
        /// Options.
        options: Vec<Choice>,
        /// Value of the chosen option.
        value: String,
    },
    /// A colour picker with optional HSV spectrum, swatches, RGB channels and hex input.
    /// Reports `Value::Text` (`#rrggbb`, or empty to clear), `Value::Point(s, 1-v)` on `{id}:sv`,
    /// `Value::Number(hue_frac)` on `{id}:hue`, `Value::Number(0..=255)` on `{id}:rgb:{0|1|2}`,
    /// and `Value::Click` on `{id}:commit` when a drag finishes.
    Colors {
        /// Accessible name / popover heading.
        label: String,
        /// Shows a label and colour well, with the picker in a popover.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        compact: bool,
        /// Swatches as `#rrggbb` with their names.
        swatches: Vec<Choice>,
        /// Current colour, empty for none.
        value: String,
        /// Shows a "None" choice that reports an empty string.
        clearable: bool,
        /// Shows a hex input.
        hex_input: bool,
        /// Spectrum and RGB channel state when rendered as a full popover picker (`None` for inline swatch strips).
        spectrum: Option<crate::color::Spectrum>,
        /// Error message under the hex input, empty for none.
        error: String,
    },
    /// A button that opens its children in a floating panel. Reports `Value::Click` when pressed.
    Popover {
        /// The trigger, drawn like an `IconButton` or `Button`.
        trigger: Box<Node>,
        /// Whether the core considers it open.
        open: bool,
        /// Panel width in points; `None` keeps the default menu width (196).
        #[serde(skip_serializing_if = "Option::is_none")]
        width: Option<f32>,
    },
    /// A vertical list of `Button` children inside a popover.
    Menu,
    /// A thin separator.
    Divider,
    /// A clickable card with a title, secondary metadata, and optional action children.
    Card {
        /// Primary card title.
        title: String,
        /// Secondary metadata shown beneath the title.
        subtitle: String,
        /// Drawn as the active card.
        selected: bool,
    },
    /// Floating UI3 island container (`.island` or `.island-solid`) holding toolbar or status children.
    Island {
        /// Use opaque `.island-solid` surface instead of translucent `.island`.
        solid: bool,
        /// Horizontal gap between children in pixels.
        gap: f32,
    },
    /// Floating tool dock container (horizontal bottom dock or vertical rail).
    Dock {
        /// Stack tools vertically when true; lay out horizontally when false.
        vertical: bool,
    },
    /// Circular peer presence avatar (`.avatar` or `.avatar-md`).
    Avatar {
        /// One- or two-letter initials.
        initials: String,
        /// Index into `theme::PEER_COLORS` (`0..=4`).
        peer_index: u8,
        /// Render at 30px (`.avatar-md`) when true, 24px (`.avatar`) when false.
        medium: bool,
        /// Optional online (`Some(true)`) or offline (`Some(false)`) presence dot.
        online: Option<bool>,
        /// Optional cached avatar image path or URL (falls back to `initials` when `None`).
        #[serde(skip_serializing_if = "Option::is_none")]
        image: Option<String>,
    },
    /// Overlapping row of peer avatars (`.avatar-stack`).
    AvatarStack {
        /// Ordered list of members to display.
        members: Vec<AvatarItem>,
    },
    /// Compact status badge, tag, or pill (`.v-tag`, `.live-badge`, `.report-badge`).
    Badge {
        /// Visible badge label.
        label: String,
        /// Semantic colour tone.
        tone: BadgeTone,
        /// Optional leading icon asset filename.
        icon: Option<String>,
        /// Show a small leading status dot when true.
        dot: bool,
    },
    /// Custom range slider. Reports `Value::Number` while changing and `Value::Click` on release.
    Slider {
        /// Optional row label.
        label: String,
        /// Current numeric value in `[min, max]`.
        value: f32,
        /// Minimum value.
        min: f32,
        /// Maximum value.
        max: f32,
        /// Formatted readout string (e.g. `"80%"`, `"12°"`), shown in mono pill when non-empty.
        display: String,
        /// Not interactive when true.
        disabled: bool,
    },
    /// Monospace keyboard shortcut chip (`kbd` / `.kbd-box` / `.kbd`).
    Kbd {
        /// Formatted shortcut text (e.g. `"⌘K"`, `"⇧⌘]"`).
        keys: String,
        /// Draw inside a bordered keycap box (`kbd`) when true, plain mono text (`.kbd`) when false.
        boxed: bool,
    },
    /// A small board whose tiles and badge tell where opening a shared board stands.
    BoardMark {
        /// What it shows.
        state: BoardMark,
    },
    /// A thin bar that fills while something loads.
    Progress {
        /// How much is done (0 to 100); `None` while that cannot be known: the bar moves.
        percent: Option<u32>,
    },
    /// Board library card with thumbnail preview frame (`.studio-card` + `.art-frame`).
    ThumbnailCard {
        /// Board title shown beneath the thumbnail.
        title: String,
        /// Secondary metadata (e.g. `"14 items\t2 min ago"`).
        subtitle: String,
        /// Optional overlay badge chip in the top-left corner of the thumbnail.
        badge: Option<String>,
        /// Whether the overlay badge chip represents a live session and shows a leading live dot.
        badge_live: bool,
        /// Optional hex fill colour for the preview frame (`#rrggbb`).
        preview_color: Option<String>,
        /// Show a pinned indicator badge in the top-right corner of the thumbnail.
        pinned: bool,
        /// Drawn with the gold selection ring when true.
        selected: bool,
    },
    /// Tab switcher (`.page-tab` or `.lp-tabs`). Reports `Value::Text` with the selected option value.
    Tabs {
        /// Tab choices.
        options: Vec<Choice>,
        /// Currently active option value.
        value: String,
        /// Visual tab strip style.
        style: TabStyle,
    },
    /// Visual tooltip surface (for gallery preview or floating hint).
    Tooltip {
        /// Primary tooltip label.
        text: String,
        /// Optional keyboard shortcut chip shown next to the label.
        shortcut: Option<String>,
    },
    /// Notification toast card (`.toast-card`). Dismiss button reports `Value::Click` on the toast id.
    Toast {
        /// Primary toast headline.
        title: String,
        /// Secondary explanatory copy, empty for single-line toasts.
        body: String,
        /// Semantic toast tone (Notice, Warn, Error).
        tone: ToastTone,
        /// Show a close icon button when true.
        dismissible: bool,
    },
    /// Multi-colour MiRef brand mark or wordmark artwork.
    Brand {
        /// Whether to draw the square app mark or the full horizontal wordmark.
        kind: BrandKind,
    },
    /// Something only the shell can draw (version graph, media player). Data is JSON.
    Custom {
        /// Kind name, for example `version-graph`.
        kind: String,
        /// Data for the drawing.
        data: String,
    },
}

/// Data for the Adjust Color histogram. The level values are positions on the histogram track.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct AdjustHistogram {
    /// Normalized luminance bins, from darkest to lightest.
    pub bars: Vec<u8>,
    /// Black point on the track.
    pub levels_black: f32,
    /// Midpoint on the track, mapped into the interval between black and white.
    pub levels_mid: f32,
    /// White point on the track.
    pub levels_white: f32,
    /// Localized accessible names in handle order.
    pub labels: [String; 3],
}

impl AdjustHistogram {
    /// Stable event suffixes in the same order as the levels handles.
    pub const HANDLES: [&'static str; 3] = ["levels_black", "levels_mid", "levels_white"];

    /// Handle positions in black, mid, white order.
    pub fn positions(&self) -> [f32; 3] {
        [self.levels_black, self.levels_mid, self.levels_white]
    }

    /// Clamp an absolute handle position to the range `ImageAdjust` keeps for that handle.
    ///
    /// Used by shells for keyboard nudges; the web range inputs use the same intervals so their DOM
    /// value never runs ahead of the clamped model value.
    pub fn clamp_handle(&self, handle: usize, value: f32) -> f32 {
        clamp_adjust_handle(handle, value, self.levels_black, self.levels_white)
    }

    /// Inclusive `[low, high]` interval a handle may move within, clamped against its neighbors.
    pub fn handle_range(&self, handle: usize) -> (f32, f32) {
        adjust_handle_range(handle, self.levels_black, self.levels_white)
    }
}

fn adjust_handle_range(handle: usize, black: f32, white: f32) -> (f32, f32) {
    let span = (white - black).max(0.001);
    match handle {
        0 => (0., (white - 0.01).max(0.)),
        1 => (black + 0.05 * span, white - 0.05 * span),
        _ => ((black + 0.01).min(1.), 1.),
    }
}

/// Clamp one absolute Adjust Color handle value against its neighbouring levels.
pub fn clamp_adjust_handle(handle: usize, value: f32, black: f32, white: f32) -> f32 {
    let (low, high) = adjust_handle_range(handle, black, white);
    value.clamp(low.min(high), high.max(low))
}

/// One option of a `Segmented`, `Select` or `Colors` widget.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Choice {
    /// Value reported back.
    pub value: String,
    /// Visible or accessible label.
    pub label: String,
    /// Icon asset path, if any.
    pub icon: Option<String>,
}

/// What the user did to a node.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Pressed a button, popover trigger, or closed a dialog.
    Click,
    /// Double-clicked a button or row (e.g. a layer row to focus it).
    DoubleClick,
    /// Changed a toggle.
    Bool(bool),
    /// Committed text or chose an option.
    Text(String),
    /// Stepper: `-1.0` for minus, `1.0` for plus; slider/hue: numeric value.
    Number(f64),
    /// Normalized 2D pointer coordinate (`x`, `y` in `0.0..=1.0`), e.g. colour spectrum square.
    Point(f32, f32),
}

/// Which panel the shell asks the core to describe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Panel {
    /// The app menu under the top-bar menu button.
    MainMenu,
    /// The Settings dialog.
    Settings,
    /// The floating selection toolbar (or Tool Options Bar when a markup/text tool is active with no selection).
    Selection,
    /// The home screen: boards, recents, new board, import. Shown when no board is open.
    Library,
    /// The Version history dialog.
    Versions,
    /// The Share dialog: sign-in, members, roles, requests, link.
    Share,
    /// The Join a board dialog: paste a link.
    Lan,
    /// Debug widget gallery showing every Studio widget in every state (`MIREF_GALLERY=1`).
    Gallery,
    /// The floating top-left and top-right islands over the board (title, menu, peers, mode buttons, Share).
    TopBar,
    /// The bottom tool dock.
    Dock,
    /// The bottom-right undo, redo and zoom island.
    Camera,
    /// The bottom-right board navigator minimap.
    Minimap,
    /// The bottom-left page bar.
    Pages,
    /// The right-click menu for the canvas or the selection.
    ContextMenu,
    /// The Keyboard shortcuts sheet.
    Shortcuts,
    /// The About MiRef dialog with update status.
    About,
    /// Toasts and alerts stacked over the board (notices, errors, version and access alerts).
    Toasts,
    /// The Import media and Add media URL dialogs.
    ImportMedia,
    /// Progress and warnings of a running board import.
    ImportProgress,
    /// The choice shown when a board file is dropped on an open board: new page or new board.
    ImportChoice,
    /// The properties inspector of the selection.
    Properties,
    /// The layers and pages panel.
    Layers,
    /// Comments and highlights on an item, and the board comments list.
    Comments,
    /// The selected item's comment thread, floating beside the item.
    ItemComments,
    /// The inline table editor.
    Table,
    /// Overlay mode controls, or the focus exit hint while focus mode is on.
    Overlay,
    /// Slideshow navigation, exit and status.
    Slideshow,
    /// Floating GIF and video playback bar.
    Player,
    /// Empty board stage and the drop hint while files are dragged over the window.
    Empty,
    /// The command palette and app/window picker dialog.
    Palette,
    /// The Manage images dialog (rename, convert, discard cropped data, relink).
    ManageImages,
    /// The Export images dialog.
    ExportImages,
    /// The Export scene dialog.
    ExportScene,
    /// The help overlay of mouse and key controls.
    HelpOverlay,
    /// The application log viewer.
    LogViewer,
    /// The save / discard / cancel prompt for an unsaved scene.
    UnsavedPrompt,
    /// Dialogs about the account's boards on every device: add this device, recovery code, which copy to delete.
    Devices,
}

impl Panel {
    /// Every panel with its stable string name (camelCase of the variant, same as the JSON form).
    pub const NAMES: &'static [(Panel, &'static str)] = &[
        (Panel::MainMenu, "mainMenu"),
        (Panel::Settings, "settings"),
        (Panel::Selection, "selection"),
        (Panel::Library, "library"),
        (Panel::Versions, "versions"),
        (Panel::Share, "share"),
        (Panel::Lan, "lan"),
        (Panel::Gallery, "gallery"),
        (Panel::TopBar, "topBar"),
        (Panel::Dock, "dock"),
        (Panel::Camera, "camera"),
        (Panel::Minimap, "minimap"),
        (Panel::Pages, "pages"),
        (Panel::ContextMenu, "contextMenu"),
        (Panel::Shortcuts, "shortcuts"),
        (Panel::About, "about"),
        (Panel::Toasts, "toasts"),
        (Panel::ImportMedia, "importMedia"),
        (Panel::ImportProgress, "importProgress"),
        (Panel::ImportChoice, "importChoice"),
        (Panel::Properties, "properties"),
        (Panel::Layers, "layers"),
        (Panel::Comments, "comments"),
        (Panel::ItemComments, "itemComments"),
        (Panel::Table, "table"),
        (Panel::Overlay, "overlay"),
        (Panel::Slideshow, "slideshow"),
        (Panel::Player, "player"),
        (Panel::Empty, "empty"),
        (Panel::Palette, "palette"),
        (Panel::ManageImages, "manageImages"),
        (Panel::ExportImages, "exportImages"),
        (Panel::ExportScene, "exportScene"),
        (Panel::HelpOverlay, "helpOverlay"),
        (Panel::LogViewer, "logViewer"),
        (Panel::UnsavedPrompt, "unsavedPrompt"),
        (Panel::Devices, "devices"),
    ];

    /// Stable string name, for example `TopBar` -> `"topBar"`.
    pub fn name(self) -> &'static str {
        Self::NAMES.iter().find(|(p, _)| *p == self).map(|(_, n)| *n).unwrap_or("")
    }

    /// The panel with this stable name, if any.
    pub fn from_name(name: &str) -> Option<Panel> {
        Self::NAMES.iter().find(|(_, n)| *n == name).map(|(p, _)| *p)
    }
}

/// Whether a [`Widget::Field`] should report `Value::Text` live while the user types,
/// instead of waiting for Enter or blur.
pub fn field_is_live(id: &str) -> bool {
    matches!(
        id,
        "library:search"
            | "shortcuts:filter"
            | "layers:search"
            | "versions:name"
            | "import-media:url-input"
            | "share:invite-email"
            | "share:password:input"
            | "share:domain:input"
            | "share:rlink:view:password"
            | "share:rlink:comment:password"
            | "share:rlink:edit:password"
            | "share:transfer:email"
            | "lan:join-link"
            | "sel:attach-link:url"
            | "palette:query"
    )
}

/// Prints like a derived `Debug`, leaving out `highlight` while empty and `anchor` while unset so the
/// panel-tree baselines only change for nodes that really carry them.
impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Node");
        s.field("id", &self.id).field("widget", &self.widget).field("children", &self.children);
        if !self.highlight.is_empty() {
            s.field("highlight", &self.highlight);
        }
        if let Some(anchor) = &self.anchor {
            s.field("anchor", anchor);
        }
        s.finish()
    }
}

impl Node {
    /// A node without children.
    pub fn leaf(id: impl Into<String>, widget: Widget) -> Self {
        Self { id: id.into(), widget, children: Vec::new(), highlight: Vec::new(), anchor: None, checked: None }
    }

    /// A container node.
    pub fn with(id: impl Into<String>, widget: Widget, children: Vec<Node>) -> Self {
        Self { id: id.into(), widget, children, highlight: Vec::new(), anchor: None, checked: None }
    }

    /// Mark this node as a checkbox row in state `on` (see [`Node::checked`]).
    #[must_use]
    pub fn with_checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }

    /// Depth-first search by id.
    pub fn find(&self, id: &str) -> Option<&Node> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|child| child.find(id)).or_else(|| match &self.widget {
            Widget::Popover { trigger, .. } => trigger.find(id),
            _ => None,
        })
    }
}
