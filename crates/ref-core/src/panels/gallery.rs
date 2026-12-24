//! Debug widget gallery (`Panel::Gallery`) showing every Studio widget in every state.
use crate::theme;
use crate::ui::{
    AvatarItem, BadgeTone, ButtonKind, Choice, Node, TabStyle, ToastTone, Tone, Value, Widget,
};
use crate::{Core, Effect};

/// Typography scale specimen rows displayed in the widget gallery (`type-scale`).
pub const TYPE_SCALE_SAMPLES: [(&str, theme::TextStyle, &str); 9] = [
    ("Display 22 / 700", theme::TYPE_DISPLAY, "9682 Art direction"),
    ("Dialog title 16 / 700", theme::TYPE_DIALOG_TITLE, "Version history"),
    ("Section head 14 / 600", theme::TYPE_SECTION_HEAD, "Drawing & text"),
    ("Body strong 13 / 600", theme::TYPE_BODY_STRONG, "Pirate Ghost Ship"),
    ("Body 13 / 400", theme::TYPE_BODY, "Deep warm graphite canvas with Studio accent."),
    ("Control 12 / 500", theme::TYPE_CONTROL, "Keep aspect ratio"),
    ("Caption 11 / 400", theme::TYPE_CAPTION, "14 items, updated 2 min ago"),
    ("Mono 11 / 400", theme::TYPE_MONO, "#7c9cff  1440×900  e81b3d0"),
    ("Mono 11 / 500", theme::TYPE_MONO_MEDIUM, "100%  82%  ⇧⌘]"),
];

/// Return typography scale specimen rows formatted for `platform`.
pub fn type_scale_samples(platform: crate::Platform) -> [(&'static str, theme::TextStyle, &'static str); 9] {
    let mut rows = TYPE_SCALE_SAMPLES;
    if platform.uses_ctrl() {
        rows[8].2 = "100%  82%  Ctrl+Shift+]";
    }
    rows
}

/// Interactive preview state for the widget gallery.
#[derive(Clone, Debug)]
pub struct State {
    /// Active tool id inside the dock preview.
    pub tool: String,
    /// Toggle switch state.
    pub toggle_on: bool,
    /// Secondary toggle switch state.
    pub toggle_off: bool,
    /// Editable text field value.
    pub field_value: String,
    /// Stepper integer value.
    pub stepper_value: i32,
    /// Active segmented text choice.
    pub seg_mode: String,
    /// Active segmented icon alignment choice.
    pub seg_align: String,
    /// Active select choice.
    pub select_role: String,
    /// Active colour hex value.
    pub color_value: String,
    /// Active opacity slider value (`0..=100`).
    pub opacity: f32,
    /// Active rotation slider value (`-180..=180`).
    pub angle: f32,
    /// Active page tab value.
    pub page_tab: String,
    /// Active panel tab value.
    pub panel_tab: String,
    /// Active thumbnail card id.
    pub selected_card: String,
    /// Active plain card id.
    pub selected_plain: String,
    /// Whether the demo popover is open.
    pub popover_open: bool,
    /// Whether the dismissible notice toast is visible.
    pub notice_visible: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            tool: "select".into(),
            toggle_on: true,
            toggle_off: false,
            field_value: "9682 Art direction".into(),
            stepper_value: 14,
            seg_mode: "canvas".into(),
            seg_align: "left".into(),
            select_role: "editor".into(),
            color_value: theme::ACCENT_DEFAULT_HEX.into(),
            opacity: 82.0,
            angle: 15.0,
            page_tab: "concept".into(),
            panel_tab: "layers".into(),
            selected_card: "gal:thumb:selected".into(),
            selected_plain: "gal:card:selected".into(),
            popover_open: false,
            notice_visible: true,
        }
    }
}

/// Build the full widget gallery tree for `Panel::Gallery`.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    let g = &core.gallery;
    let header = Node::with(
        "gal:header",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf("gal:brand", Widget::Brand { kind: crate::ui::BrandKind::Mark }),
            Node::leaf(
                "gal:title",
                Widget::Text { text: "Studio widget gallery".into(), tone: Tone::Normal },
            ),
            Node::leaf(
                "gal:version",
                Widget::Badge {
                    label: "Direction C — Studio".into(),
                    tone: BadgeTone::Gold,
                    icon: None,
                    dot: false,
                },
            ),
        ],
    );

    let p = core.platform;
    let children = vec![
        header,
        typography_group(),
        islands_and_dock_group(g),
        buttons_group(p),
        icon_buttons_group(g),
        tabs_and_segmented_group(g),
        inputs_and_controls_group(g),
        colors_group(core, g),
        avatars_badges_kbd_group(p),
        popover_and_menu_group(p, g),
        tooltips_and_toasts_group(p, g),
        cards_group(g),
    ];
    Some(Node::with("gal:root", Widget::Stack { gap: theme::SPACE_24 }, children))
}

/// Apply interactive gallery changes to `core.gallery`.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    let g = &mut core.gallery;
    match (id, value) {
        (id, Value::Click) if id.starts_with("gal:dock:") => {
            g.tool = id.trim_start_matches("gal:dock:").to_owned();
        }
        ("gal:toggle:on", Value::Bool(v)) => g.toggle_on = v,
        ("gal:toggle:off", Value::Bool(v)) => g.toggle_off = v,
        ("gal:field:normal", Value::Text(t)) => g.field_value = t,
        ("gal:stepper:mid", Value::Number(d)) => {
            g.stepper_value = (g.stepper_value + d.round() as i32).clamp(8, 32);
        }
        ("gal:seg:mode", Value::Text(v)) => g.seg_mode = v,
        ("gal:seg:align", Value::Text(v)) => g.seg_align = v,
        ("gal:select:role", Value::Text(v)) => g.select_role = v,
        ("gal:colors", Value::Text(v)) => {
            core.color_pickers.sync_external("gal:colors", &v);
            g.color_value = v;
        }
        (other, val) if other.starts_with("gal:colors:") => {
            if let Some(action) = core.color_pickers.handle_event("gal:colors", other, &val, &g.color_value, true) {
                match action {
                    crate::color::PickerAction::Preview(hex) | crate::color::PickerAction::Commit(hex) => {
                        g.color_value = hex;
                    }
                    crate::color::PickerAction::EndDrag | crate::color::PickerAction::InvalidHex(_) => {}
                }
            }
        }
        ("gal:slider:opacity", Value::Number(v)) => g.opacity = (v as f32).clamp(0.0, 100.0),
        ("gal:slider:angle", Value::Number(v)) => g.angle = (v as f32).clamp(-180.0, 180.0),
        ("gal:tabs:page", Value::Text(v)) => g.page_tab = v,
        ("gal:tabs:panel", Value::Text(v)) => g.panel_tab = v,
        ("gal:pop:trigger", Value::Click) => g.popover_open = !g.popover_open,
        (id, Value::Click) if id.starts_with("gal:menu:") => g.popover_open = false,
        ("gal:toast:notice", Value::Click) => g.notice_visible = false,
        ("gal:toast:restore", Value::Click) => g.notice_visible = true,
        ("gal:thumb:default" | "gal:thumb:pinned" | "gal:thumb:selected", Value::Click) => {
            g.selected_card = id.to_owned();
        }
        ("gal:card:default" | "gal:card:selected", Value::Click) => {
            g.selected_plain = id.to_owned();
        }
        _ => {}
    }
    vec![Effect::View]
}

fn typography_group() -> Node {
    Node::with(
        "gal:group:type",
        Widget::Group { title: "Typography and font weights (Plus Jakarta Sans 400–700, IBM Plex Mono)".into() },
        vec![
            Node::leaf("gal:type:specimen", Widget::Custom { kind: "type-scale".into(), data: String::new() }),
            Node::with(
                "gal:text:tones",
                Widget::Row { gap: theme::SPACE_16 },
                vec![
                    Node::leaf("gal:text:normal", Widget::Text { text: "Normal tone".into(), tone: Tone::Normal }),
                    Node::leaf("gal:text:muted", Widget::Text { text: "Muted tone".into(), tone: Tone::Muted }),
                    Node::leaf("gal:text:error", Widget::Text { text: "Error tone".into(), tone: Tone::Error }),
                ],
            ),
        ],
    )
}

fn islands_and_dock_group(g: &State) -> Node {
    let tools = [
        ("select", "tool-select.svg", "Select (V)"),
        ("hand", "tool-hand.svg", "Hand (H)"),
        ("draw", "tool-draw.svg", "Draw (P)"),
        ("rect", "tool-rectangle.svg", "Rectangle (R)"),
        ("note", "tool-note.svg", "Sticky note (N)"),
        ("text", "tool-text.svg", "Text (T)"),
        ("frame", "tool-frame.svg", "Frame (F)"),
    ];
    let mut dock_items: Vec<Node> = tools
        .into_iter()
        .map(|(key, icon, tip)| {
            Node::leaf(
                format!("gal:dock:{key}"),
                Widget::IconButton {
                    icon: icon.into(),
                    tooltip: tip.into(),
                    selected: g.tool == key,
                    disabled: false,
                },
            )
        })
        .collect();
    dock_items.push(Node::leaf("gal:dock:sep", Widget::Divider));
    dock_items.push(Node::leaf(
        "gal:dock:disabled",
        Widget::IconButton {
            icon: "import-media.svg".into(),
            tooltip: "Disabled tool".into(),
            selected: false,
            disabled: true,
        },
    ));

    let translucent = Node::with(
        "gal:island:quiet",
        Widget::Island { solid: false, gap: theme::SPACE_4 },
        vec![
            Node::leaf(
                "gal:island:menu",
                Widget::IconButton {
                    icon: "menu.svg".into(),
                    tooltip: "App menu".into(),
                    selected: false,
                    disabled: false,
                },
            ),
            Node::leaf("gal:island:sep", Widget::Divider),
            Node::leaf(
                "gal:island:name",
                Widget::Text { text: "9682 Art direction".into(), tone: Tone::Normal },
            ),
            Node::leaf(
                "gal:island:saved",
                Widget::Badge {
                    label: "Saved".into(),
                    tone: BadgeTone::Live,
                    icon: None,
                    dot: true,
                },
            ),
        ],
    );
    let solid = Node::with(
        "gal:island:solid",
        Widget::Island { solid: true, gap: theme::SPACE_4 },
        vec![
            Node::leaf(
                "gal:island:undo",
                Widget::IconButton {
                    icon: "undo.svg".into(),
                    tooltip: "Undo".into(),
                    selected: false,
                    disabled: false,
                },
            ),
            Node::leaf(
                "gal:island:redo",
                Widget::IconButton {
                    icon: "redo.svg".into(),
                    tooltip: "Redo".into(),
                    selected: false,
                    disabled: true,
                },
            ),
            Node::leaf("gal:island:sep2", Widget::Divider),
            Node::leaf(
                "gal:island:share",
                Widget::ActionButton {
                    label: "Share".into(),
                    icon: Some("user-plus.svg".into()),
                    shortcut: None,
                    kind: ButtonKind::Gold,
                    disabled: false,
                },
            ),
        ],
    );
    let dock = Node::with("gal:dock", Widget::Dock { vertical: false }, dock_items);

    Node::with(
        "gal:group:islands",
        Widget::Group { title: "Islands and dock".into() },
        vec![
            Node::with("gal:islands:row", Widget::Row { gap: theme::SPACE_12 }, vec![translucent, solid]),
            dock,
        ],
    )
}

fn buttons_group(p: crate::Platform) -> Node {
    let sc = |spec: &str| crate::keys::display_for(spec, p);
    let action_row = Node::with(
        "gal:btns:active",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            action_btn("gal:btn:gold", "New board", Some("plus.svg"), None, ButtonKind::Gold, false),
            action_btn("gal:btn:gold-soft", "Selected", Some("check.svg"), None, ButtonKind::GoldSoft, false),
            action_btn("gal:btn:surface", "Open board file", Some("folder-open.svg"), None, ButtonKind::Surface, false),
            action_btn("gal:btn:ghost", "Fit assets", Some("fit-all.svg"), Some(&sc("mod+0")), ButtonKind::Ghost, false),
            action_btn("gal:btn:danger", "Remove access", Some("trash.svg"), None, ButtonKind::DangerQuiet, false),
        ],
    );
    let disabled_row = Node::with(
        "gal:btns:disabled",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            action_btn("gal:btn:gold:dis", "Gold disabled", Some("plus.svg"), None, ButtonKind::Gold, true),
            action_btn("gal:btn:surf:dis", "Surface disabled", None, None, ButtonKind::Surface, true),
            action_btn("gal:btn:ghost:dis", "Ghost disabled", None, None, ButtonKind::Ghost, true),
            action_btn("gal:btn:dang:dis", "Danger disabled", None, None, ButtonKind::DangerQuiet, true),
        ],
    );
    let core_row = Node::with(
        "gal:btns:core",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "gal:corebtn:def",
                Widget::Button {
                    label: "Standard".into(),
                    icon: Some("duplicate.svg".into()),
                    shortcut: Some(sc("mod+d")),
                    selected: false,
                    disabled: false,
                    danger: false,
                    swatch: None,
                },
            ),
            Node::leaf(
                "gal:corebtn:sel",
                Widget::Button {
                    label: "Active".into(),
                    icon: Some("lock.svg".into()),
                    shortcut: None,
                    selected: true,
                    disabled: false,
                    danger: false,
                    swatch: None,
                },
            ),
            Node::leaf(
                "gal:corebtn:swatch",
                Widget::Button {
                    label: "Fill".into(),
                    icon: None,
                    shortcut: None,
                    selected: false,
                    disabled: false,
                    danger: false,
                    swatch: Some("#dca74e".into()),
                },
            ),
            Node::leaf(
                "gal:corebtn:danger",
                Widget::Button {
                    label: "Delete".into(),
                    icon: Some("trash.svg".into()),
                    shortcut: None,
                    selected: false,
                    disabled: false,
                    danger: true,
                    swatch: None,
                },
            ),
        ],
    );
    Node::with(
        "gal:group:buttons",
        Widget::Group { title: "Buttons (all styles & states)".into() },
        vec![action_row, disabled_row, core_row],
    )
}

fn icon_buttons_group(g: &State) -> Node {
    let row = Node::with(
        "gal:iconbtns:row",
        Widget::Row { gap: theme::SPACE_6 },
        vec![
            Node::leaf(
                "gal:ib:idle",
                Widget::IconButton {
                    icon: "crop.svg".into(),
                    tooltip: "Idle icon button".into(),
                    selected: false,
                    disabled: false,
                },
            ),
            Node::leaf(
                "gal:ib:active",
                Widget::IconButton {
                    icon: "aspect-ratio.svg".into(),
                    tooltip: "Selected icon button".into(),
                    selected: true,
                    disabled: false,
                },
            ),
            Node::leaf(
                "gal:ib:disabled",
                Widget::IconButton {
                    icon: "grayscale.svg".into(),
                    tooltip: "Disabled icon button".into(),
                    selected: false,
                    disabled: true,
                },
            ),
            Node::leaf("gal:ib:div", Widget::Divider),
            Node::leaf(
                "gal:ib:state",
                Widget::Text { text: format!("Active dock tool: {}", g.tool), tone: Tone::Muted },
            ),
        ],
    );
    Node::with("gal:group:iconbtns", Widget::Group { title: "Icon buttons".into() }, vec![row])
}

fn tabs_and_segmented_group(g: &State) -> Node {
    let page_tabs = Node::leaf(
        "gal:tabs:page",
        Widget::Tabs {
            options: vec![
                Choice { value: "concept".into(), label: "Concept BG".into(), icon: None },
                Choice { value: "symbols".into(), label: "Symbols".into(), icon: None },
                Choice { value: "hud".into(), label: "UI & HUD".into(), icon: None },
            ],
            value: g.page_tab.clone(),
            style: TabStyle::Page,
        },
    );
    let panel_tabs = Node::leaf(
        "gal:tabs:panel",
        Widget::Tabs {
            options: vec![
                Choice { value: "layers".into(), label: "Layers".into(), icon: Some("layers.svg".into()) },
                Choice { value: "pages".into(), label: "Pages".into(), icon: Some("tool-page.svg".into()) },
            ],
            value: g.panel_tab.clone(),
            style: TabStyle::Panel,
        },
    );
    let seg_mode = Node::leaf(
        "gal:seg:mode",
        Widget::Segmented {
            label: "Segmented (text)".into(),
            options: vec![
                Choice { value: "canvas".into(), label: "Canvas".into(), icon: None },
                Choice { value: "focus".into(), label: "Focus".into(), icon: None },
                Choice { value: "overlay".into(), label: "Overlay".into(), icon: None },
            ],
            value: g.seg_mode.clone(),
            show_label: true,
        },
    );
    let seg_align = Node::leaf(
        "gal:seg:align",
        Widget::Segmented {
            label: "Segmented (icons)".into(),
            options: vec![
                Choice { value: "left".into(), label: "Align left".into(), icon: Some("text-align-left.svg".into()) },
                Choice {
                    value: "center".into(),
                    label: "Align centre".into(),
                    icon: Some("text-align-center.svg".into()),
                },
                Choice {
                    value: "right".into(),
                    label: "Align right".into(),
                    icon: Some("text-align-right.svg".into()),
                },
                Choice {
                    value: "justify".into(),
                    label: "Justify".into(),
                    icon: Some("text-align-justify.svg".into()),
                },
            ],
            value: g.seg_align.clone(),
            show_label: true,
        },
    );
    Node::with(
        "gal:group:tabs",
        Widget::Group { title: "Tabs and segmented controls".into() },
        vec![page_tabs, panel_tabs, seg_mode, seg_align],
    )
}

fn inputs_and_controls_group(g: &State) -> Node {
    let fields = Node::with(
        "gal:fields:grid",
        Widget::Grid { min_width: 260.0, max_rows: None },
        vec![
            Node::leaf(
                "gal:field:normal",
                Widget::Field {
                    label: "Board title (focus for accent ring)".into(),
                    value: g.field_value.clone(),
                    placeholder: "Enter title…".into(),
                    max_len: 80,
                    error: String::new(),
                    disabled: false,
                },
            ),
            Node::leaf(
                "gal:field:error",
                Widget::Field {
                    label: "Validation error state".into(),
                    value: "bad#hex".into(),
                    placeholder: theme::ACCENT_DEFAULT_HEX.into(),
                    max_len: 16,
                    error: "Enter a 6-digit hex colour such as #7c9cff.".into(),
                    disabled: false,
                },
            ),
            Node::leaf(
                "gal:field:disabled",
                Widget::Field {
                    label: "Disabled input".into(),
                    value: "Read-only value".into(),
                    placeholder: String::new(),
                    max_len: 80,
                    error: String::new(),
                    disabled: true,
                },
            ),
        ],
    );
    let select = Node::leaf(
        "gal:select:role",
        Widget::Select {
            label: "Member role (custom listbox)".into(),
            options: vec![
                Choice { value: "owner".into(), label: "Owner".into(), icon: Some("shield-check.svg".into()) },
                Choice { value: "editor".into(), label: "Can edit".into(), icon: Some("tool-draw.svg".into()) },
                Choice { value: "viewer".into(), label: "Can view".into(), icon: Some("eye.svg".into()) },
            ],
            value: g.select_role.clone(),
        },
    );
    let steppers = Node::with(
        "gal:steppers:row",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "gal:stepper:mid",
                Widget::Stepper {
                    label: "Font size".into(),
                    value: format!("{} px", g.stepper_value),
                    can_decrease: g.stepper_value > 8,
                    can_increase: g.stepper_value < 32,
                    options: Vec::new(),
                },
            ),
            Node::leaf(
                "gal:stepper:min",
                Widget::Stepper {
                    label: "At minimum".into(),
                    value: "8 px".into(),
                    can_decrease: false,
                    can_increase: true,
                    options: Vec::new(),
                },
            ),
            Node::leaf(
                "gal:stepper:max",
                Widget::Stepper {
                    label: "At maximum".into(),
                    value: "32 px".into(),
                    can_decrease: true,
                    can_increase: false,
                    options: Vec::new(),
                },
            ),
        ],
    );
    let toggles = Node::with(
        "gal:toggles:stack",
        Widget::Stack { gap: theme::SPACE_4 },
        vec![
            Node::leaf(
                "gal:toggle:on",
                Widget::Toggle { label: "Snap to grid (on)".into(), value: g.toggle_on, disabled: false },
            ),
            Node::leaf(
                "gal:toggle:off",
                Widget::Toggle { label: "Show pixel grid (off)".into(), value: g.toggle_off, disabled: false },
            ),
            Node::leaf(
                "gal:toggle:dis-on",
                Widget::Toggle { label: "Hardware acceleration (disabled on)".into(), value: true, disabled: true },
            ),
            Node::leaf(
                "gal:toggle:dis-off",
                Widget::Toggle { label: "LAN discovery (disabled off)".into(), value: false, disabled: true },
            ),
        ],
    );
    let sliders = Node::with(
        "gal:sliders:stack",
        Widget::Stack { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "gal:slider:opacity",
                Widget::Slider {
                    label: "Opacity".into(),
                    value: g.opacity,
                    min: 0.0,
                    max: 100.0,
                    display: format!("{}%", g.opacity.round() as i32),
                    disabled: false,
                },
            ),
            Node::leaf(
                "gal:slider:angle",
                Widget::Slider {
                    label: "Angle".into(),
                    value: g.angle,
                    min: -180.0,
                    max: 180.0,
                    display: format!("{}°", g.angle.round() as i32),
                    disabled: false,
                },
            ),
            Node::leaf(
                "gal:slider:disabled",
                Widget::Slider {
                    label: "Locked".into(),
                    value: 50.0,
                    min: 0.0,
                    max: 100.0,
                    display: "50%".into(),
                    disabled: true,
                },
            ),
        ],
    );
    Node::with(
        "gal:group:inputs",
        Widget::Group { title: "Inputs, selects, steppers, toggles and sliders".into() },
        vec![fields, select, steppers, toggles, sliders],
    )
}

fn colors_group(core: &Core, g: &State) -> Node {
    let swatches = [
        ("#f6f1e9", "Alabaster"),
        ("#dca74e", "Burnished gold"),
        ("#69be93", "Studio jade"),
        ("#df84a4", "Muted rose"),
        ("#b098dc", "Soft lavender"),
        ("#d96b68", "Studio coral"),
        ("#18364a", "Deep sea"),
        ("#23201d", "Warm graphite"),
    ]
    .into_iter()
    .map(|(hex, name)| Choice { value: hex.into(), label: name.into(), icon: None })
    .collect();
    Node::with(
        "gal:group:colors",
        Widget::Group { title: "Colour picker".into() },
        vec![Node::leaf(
            "gal:colors",
            Widget::Colors {
                compact: false,
                label: "Studio swatches".into(),
                swatches,
                value: g.color_value.clone(),
                clearable: true,
                hex_input: true,
                spectrum: Some(core.color_pickers.spectrum("gal:colors", &g.color_value)),
                error: String::new(),
            },
        )],
    )
}

fn avatars_badges_kbd_group(p: crate::Platform) -> Node {
    let avatars = Node::with(
        "gal:avatars:row",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "gal:av:0",
                Widget::Avatar { initials: "WA".into(), peer_index: 0, medium: false, online: Some(true), image: None },
            ),
            Node::leaf(
                "gal:av:1",
                Widget::Avatar { initials: "AN".into(), peer_index: 1, medium: false, online: Some(true), image: None },
            ),
            Node::leaf(
                "gal:av:2",
                Widget::Avatar { initials: "ML".into(), peer_index: 2, medium: true, online: Some(true), image: None },
            ),
            Node::leaf(
                "gal:av:3",
                Widget::Avatar { initials: "LV".into(), peer_index: 3, medium: true, online: Some(false), image: None },
            ),
            Node::leaf("gal:av:div", Widget::Divider),
            Node::leaf(
                "gal:av:stack",
                Widget::AvatarStack {
                    members: vec![
                        AvatarItem { id: String::new(), initials: "WA".into(), peer_index: 0, name: "Wayne".into(), online: None, active: false, image: None },
                        AvatarItem { id: String::new(), initials: "AN".into(), peer_index: 1, name: "Ana Nguyen".into(), online: None, active: false, image: None },
                        AvatarItem { id: String::new(), initials: "ML".into(), peer_index: 2, name: "Minh Le".into(), online: None, active: false, image: None },
                        AvatarItem { id: String::new(), initials: "LV".into(), peer_index: 3, name: "Linh Vo".into(), online: None, active: false, image: None },
                    ],
                },
            ),
        ],
    );
    let badges = Node::with(
        "gal:badges:row",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "gal:badge:neutral",
                Widget::Badge { label: "3 warnings".into(), tone: BadgeTone::Neutral, icon: None, dot: false },
            ),
            Node::leaf(
                "gal:badge:gold",
                Widget::Badge {
                    label: "Named".into(),
                    tone: BadgeTone::Gold,
                    icon: Some("tool-chip.svg".into()),
                    dot: false,
                },
            ),
            Node::leaf(
                "gal:badge:live",
                Widget::Badge { label: "Head".into(), tone: BadgeTone::Live, icon: None, dot: true },
            ),
            Node::leaf(
                "gal:badge:warn",
                Widget::Badge {
                    label: "Protected".into(),
                    tone: BadgeTone::Warn,
                    icon: Some("shield-alert.svg".into()),
                    dot: false,
                },
            ),
            Node::leaf(
                "gal:badge:danger",
                Widget::Badge {
                    label: "Offline".into(),
                    tone: BadgeTone::Danger,
                    icon: Some("error-circle.svg".into()),
                    dot: false,
                },
            ),
        ],
    );
    let sc = |spec: &str| crate::keys::display_for(spec, p);
    let kbds = Node::with(
        "gal:kbds:row",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf("gal:kbd:1", Widget::Kbd { keys: sc("mod+k"), boxed: true }),
            Node::leaf("gal:kbd:2", Widget::Kbd { keys: sc("shift+mod+]"), boxed: true }),
            Node::leaf("gal:kbd:3", Widget::Kbd { keys: sc("alt+g"), boxed: true }),
            Node::leaf("gal:kbd:4", Widget::Kbd { keys: "Esc".into(), boxed: true }),
            Node::leaf("gal:kbd:div", Widget::Divider),
            Node::leaf("gal:kbd:plain", Widget::Kbd { keys: sc("shift+mod+s"), boxed: false }),
        ],
    );
    Node::with(
        "gal:group:meta",
        Widget::Group { title: "Avatars, avatar stack, badges and shortcut chips".into() },
        vec![avatars, badges, kbds],
    )
}

fn popover_and_menu_group(p: crate::Platform, g: &State) -> Node {
    let sc = |spec: &str| crate::keys::display_for(spec, p);
    let menu = Node::with(
        "gal:menu",
        Widget::Menu,
        vec![
            Node::leaf(
                "gal:menu:dup",
                Widget::Button {
                    label: "Duplicate".into(),
                    icon: Some("duplicate.svg".into()),
                    shortcut: Some(sc("mod+d")),
                    selected: false,
                    disabled: false,
                    danger: false,
                    swatch: None,
                },
            ),
            Node::leaf(
                "gal:menu:sel",
                Widget::Button {
                    label: "Keep aspect ratio".into(),
                    icon: Some("aspect-ratio.svg".into()),
                    shortcut: None,
                    selected: true,
                    disabled: false,
                    danger: false,
                    swatch: None,
                },
            ),
            Node::leaf(
                "gal:menu:dis",
                Widget::Button {
                    label: "Paste".into(),
                    icon: Some("duplicate.svg".into()),
                    shortcut: Some(sc("mod+v")),
                    selected: false,
                    disabled: true,
                    danger: false,
                    swatch: None,
                },
            ),
            Node::leaf("gal:menu:sep", Widget::Divider),
            Node::leaf(
                "gal:menu:del",
                Widget::Button {
                    label: "Delete".into(),
                    icon: Some("trash.svg".into()),
                    shortcut: Some(sc("delete")),
                    selected: false,
                    disabled: false,
                    danger: true,
                    swatch: None,
                },
            ),
        ],
    );
    let trigger = Node::leaf(
        "gal:pop:trigger",
        Widget::Button {
            label: "Open menu popover".into(),
            icon: Some("more.svg".into()),
            shortcut: None,
            selected: g.popover_open,
            disabled: false,
            danger: false,
            swatch: None,
        },
    );
    let popover = Node::with(
        "gal:pop",
        Widget::Popover { trigger: Box::new(trigger), open: g.popover_open, width: None },
        vec![menu],
    );
    Node::with("gal:group:popover", Widget::Group { title: "Popover and menu".into() }, vec![popover])
}

fn tooltips_and_toasts_group(p: crate::Platform, g: &State) -> Node {
    let tooltips = Node::with(
        "gal:tooltips:row",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "gal:tip:plain",
                Widget::Tooltip { text: "Layers and pages".into(), shortcut: None },
            ),
            Node::leaf(
                "gal:tip:kbd",
                Widget::Tooltip { text: "Eyedropper".into(), shortcut: Some("I".into()) },
            ),
            Node::leaf(
                "gal:tip:combo",
                Widget::Tooltip { text: "Bring to front".into(), shortcut: Some(crate::keys::display_for("shift+mod+]", p)) },
            ),
        ],
    );
    let mut toasts = Vec::new();
    if g.notice_visible {
        toasts.push(Node::leaf(
            "gal:toast:notice",
            Widget::Toast {
                title: "Version saved".into(),
                body: "Pinned checkpoint “Lighting pass v4” to board history.".into(),
                tone: ToastTone::Notice,
                dismissible: true,
            },
        ));
    } else {
        toasts.push(action_btn(
            "gal:toast:restore",
            "Show notice toast again",
            Some("refresh.svg"),
            None,
            ButtonKind::Surface,
            false,
        ));
    }
    toasts.push(Node::with(
        "gal:toast:warn",
        Widget::Toast {
            title: "Remote peer removed 14 items".into(),
            body: "A protected safety snapshot was saved before applying the sync.".into(),
            tone: ToastTone::Warn,
            dismissible: false,
        },
        vec![action_btn(
            "gal:toast:warn:open",
            "Review",
            None,
            None,
            ButtonKind::GoldSoft,
            false,
        )],
    ));
    toasts.push(Node::leaf(
        "gal:toast:error",
        Widget::Toast {
            title: "Could not reach LAN peer".into(),
            body: "Check that both devices are on the same studio network.".into(),
            tone: ToastTone::Error,
            dismissible: true,
        },
    ));
    Node::with(
        "gal:group:feedback",
        Widget::Group { title: "Tooltips and toasts".into() },
        vec![tooltips, Node::with("gal:toasts:stack", Widget::Stack { gap: theme::SPACE_10 }, toasts)],
    )
}

fn cards_group(g: &State) -> Node {
    let thumbs = Node::with(
        "gal:thumbs:grid",
        Widget::Grid { min_width: 240.0, max_rows: None },
        vec![
            Node::leaf(
                "gal:thumb:selected",
                Widget::ThumbnailCard {
                    title: "9682 Art direction".into(),
                    subtitle: "42 items\t2 min ago".into(),
                    badge: Some("3 peers".into()),
                    badge_live: false,
                    preview_color: Some("#18364a".into()),
                    pinned: true,
                    selected: g.selected_card == "gal:thumb:selected",
                },
            ),
            Node::leaf(
                "gal:thumb:pinned",
                Widget::ThumbnailCard {
                    title: "Pirate Ghost Ship".into(),
                    subtitle: "19 items\tYesterday".into(),
                    badge: Some("Demo".into()),
                    badge_live: false,
                    preview_color: Some("#2c161c".into()),
                    pinned: true,
                    selected: g.selected_card == "gal:thumb:pinned",
                },
            ),
            Node::leaf(
                "gal:thumb:default",
                Widget::ThumbnailCard {
                    title: "Mythic Olympus".into(),
                    subtitle: "8 items\t4 days ago".into(),
                    badge: None,
                    badge_live: false,
                    preview_color: Some("#243025".into()),
                    pinned: false,
                    selected: g.selected_card == "gal:thumb:default",
                },
            ),
        ],
    );
    let plain_cards = Node::with(
        "gal:cards:grid",
        Widget::Grid { min_width: 280.0, max_rows: None },
        vec![
            Node::with(
                "gal:card:default",
                Widget::Card {
                    title: "Standard board card".into(),
                    subtitle: "12 items, updated 1 hr ago".into(),
                    selected: g.selected_plain == "gal:card:default",
                },
                vec![Node::leaf(
                    "gal:card:default:more",
                    Widget::IconButton {
                        icon: "more.svg".into(),
                        tooltip: "More actions".into(),
                        selected: false,
                        disabled: false,
                    },
                )],
            ),
            Node::leaf(
                "gal:card:selected",
                Widget::Card {
                    title: "Selected board card".into(),
                    subtitle: "Current open board, gold selection border".into(),
                    selected: g.selected_plain == "gal:card:selected",
                },
            ),
        ],
    );
    Node::with(
        "gal:group:cards",
        Widget::Group { title: "Thumbnail cards and standard cards".into() },
        vec![thumbs, plain_cards],
    )
}

fn action_btn(
    id: &str,
    label: &str,
    icon: Option<&str>,
    shortcut: Option<&str>,
    kind: ButtonKind,
    disabled: bool,
) -> Node {
    Node::leaf(
        id,
        Widget::ActionButton {
            label: label.into(),
            icon: icon.map(str::to_owned),
            shortcut: shortcut.map(str::to_owned),
            kind,
            disabled,
        },
    )
}
