//! The Settings dialog (`03-settings`), with category tabs and topic sub-pages.
use crate::color::PickerAction;
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::panels::selection::PALETTE;
use crate::settings::{self, Kind};
use crate::theme;
use crate::ui::{ButtonKind, Choice, Node, Panel, TabStyle, Tone, Value, Widget};
use crate::{Core, Effect};
use std::borrow::Cow;

/// Visible label for the custom accent colour picker trigger in Settings > Look.
pub const ACCENT_CUSTOM_LABEL: &str = tr_key("Custom");

/// Draft key marking the open "Restore all defaults" confirmation.
const RESTORE_KEY: &str = ":restore-confirm";

const SECTIONS: [(&str, &str, &str); 5] = [
    ("general", tr_key("General"), "settings.svg"),
    ("look", tr_key("Settings: Look"), "sliders.svg"),
    ("canvas", tr_key("Canvas"), "tool-select.svg"),
    ("images", tr_key("Images"), "tool-draw.svg"),
    ("account", tr_key("Account"), "profile.svg"),
];

const DEFAULT_PAGE: &str = "general";
const LINK_PREFIX: &str = "settings:page:";

struct SubPage {
    tab: &'static str,
    id: &'static str,
    title: &'static str,
    rows: &'static [&'static str],
}

const SUB_PAGES: &[SubPage] = &[
    SubPage { tab: "general", id: "updates", title: tr_key("Updates"),
        rows: &["notifyUpdates", "notifyNews", "includeBetaUpdates"] },
    SubPage { tab: "general", id: "windows", title: tr_key("Windows & files"),
        rows: &["defaultWindowMode", "openFilesIn", "purFiles"] },
    SubPage { tab: "general", id: "storage", title: tr_key("Storage"),
        rows: &["undoHistorySize", "tempFolder", "unsavedSceneBehavior"] },
    SubPage { tab: "look", id: "colours", title: tr_key("Colours"),
        rows: &["roles"] },
    SubPage { tab: "canvas", id: "behaviour", title: tr_key("Behaviour"),
        rows: &["invertZoom", "autoplayMedia", "showComments", "normalizeFromFirst"] },
    SubPage { tab: "canvas", id: "view-tools", title: tr_key("View tools"),
        rows: &["canvasFlipX", "canvasGray", "viewFilter", "canvasLocked"] },
    SubPage { tab: "images", id: "groups", title: tr_key("Groups"),
        rows: &["groups", "groupsLockedByDefault", "autoParentPastedNotes"] },
    SubPage { tab: "images", id: "editing", title: tr_key("Editing"),
        rows: &["bringSelectedToFront", "gizmoEnabled", "alignmentPadding", "selectAllOnEdit"] },
    SubPage { tab: "images", id: "display", title: tr_key("Display"),
        rows: &["defaultImageSampling", "useScreenColorProfile", "slideshowOrder"] },
    SubPage { tab: "account", id: "backup", title: tr_key("Backup & storage"),
        rows: &["export", "import", "freeSpace", "restore"] },
];

fn canonical_page(id: &str) -> Option<&'static str> {
    match id {
        "appearance" => Some("look"),
        "navigation" | "shortcuts" => Some("canvas"),
        "drawing" => Some("images"),
        "profile" | "advanced" | "system" => Some("account"),
        "performance" | "saving" | "window" => Some("general"),
        other => SECTIONS.iter().find(|(key, _, _)| *key == other).map(|(key, _, _)| *key),
    }
}

fn active_tab(core: &Core) -> &'static str {
    core.settings.ui_section.as_deref().and_then(canonical_page).unwrap_or(DEFAULT_PAGE)
}

/// Whether a settings row places its control on its own line below the label and description
/// because the control (multiple buttons or a wide select) would squeeze the label column below 240 px.
pub fn control_on_own_line(key: &str) -> bool {
    matches!(key, "libraryFolder" | "navPreset")
}

fn description_for(key: &str) -> Option<Cow<'static, str>> {
    match key {
        "autoOptimizeImages" => Some(tr("The board keeps the smaller copy.")),
        crate::linked_images::SETTING_KEY => Some(tr(crate::linked_images::text::SETTING_HELP)),
        _ => None,
    }
}

fn setting_label(spec: &settings::Spec) -> String {
    tr_str(match spec.key {
        "themePreset" => tr_key("Theme"),
        "canvasBackground" => tr_key("Background"),
        "accentColor" => tr_key("Accent"),
        "grid" => tr_key("Grid"),
        "windowStyle" => tr_key("Window corners"),
        "autoOpenLastScene" => tr_key("Open last board"),
        "notifyUpdates" => tr_key("Tell me about updates"),
        "notifyNews" => tr_key("News from MiRef"),
        "includeBetaUpdates" => tr_key("Early versions"),
        "undoHistorySize" => tr_key("Undo steps"),
        "tempFolder" => tr_key("Scratch folder"),
        "unsavedSceneBehavior" => tr_key("When closing unsaved"),
        "minimap" => tr_key("Minimap"),
        "wheel" => tr_key("Scroll wheel"),
        "navPreset" => tr_key("Mouse buttons"),
        "gizmoEnabled" => tr_key("Resize handles"),
        "canvasFlipX" => tr_key("Flip view"),
        "canvasGray" => tr_key("Grayscale"),
        "canvasLocked" => tr_key("Lock camera"),
        "bringSelectedToFront" => tr_key("Bring selected to front"),
        "autoParentPastedNotes" => tr_key("Parent pasted notes"),
        "useScreenColorProfile" => tr_key("Screen colour profile"),
        "imageBorders" => tr_key("Borders"),
        "autoOptimizeImages" => tr_key("Shrink big imports"),
        "displayName" => tr_key("Name"),
        _ => spec.label,
    }).into_owned()
}

fn choice_label(key: &str, value: &str, fallback: &str) -> String {
    match (key, value) {
        ("windowStyle", "square") => tr("Square").into_owned(),
        ("wheel", "zoom") => tr("Zoom").into_owned(),
        ("wheel", "pan") => tr("Move").into_owned(),
        ("navPreset", "miref") => "MiRef".into(),
        ("navPreset", "pureref") => "PureRef".into(),
        ("navPreset", "blender") => "Blender".into(),
        ("navPreset", "maya") => "Maya".into(),
        ("navPreset", "photoshop") => "Photoshop".into(),
        _ => tr_str(fallback).into_owned(),
    }
}

fn setting_node(core: &Core, spec: &settings::Spec) -> Node {
    let value = core
        .setting_drafts
        .get(spec.key)
        .cloned()
        .unwrap_or_else(|| display_value(core, spec.key));
    let value = if spec.key == "themePreset" && matches!(value.as_str(), "dark" | "light") {
        display_value(core, "theme")
    } else {
        value
    };
    let error = core
        .setting_errors
        .get(spec.key)
        .cloned()
        .unwrap_or_default();
    let label = setting_label(spec);
    let widget = match &spec.kind {
        Kind::Bool => Widget::Toggle {
            label,
            value: matches!(core.settings.get(spec.key), Some(settings::Value::Bool(true))),
            disabled: false,
        },
        Kind::Choice(options) => {
            let choices: Vec<Choice> = options
                .iter()
                .filter(|(option, _)| spec.key != "themePreset" || matches!(*option, "dark" | "light") || *option == value)
                .map(|(option_value, label)| Choice {
                    value: (*option_value).into(),
                    label: choice_label(spec.key, option_value, label),
                    icon: None,
                })
                .collect();
            if matches!(spec.key, "themePreset" | "grid" | "windowStyle" | "wheel" | crate::linked_images::SETTING_KEY) {
                Widget::Segmented { label, options: choices, value, show_label: true }
            } else {
                Widget::Select { label, options: choices, value }
            }
        }
        Kind::Int { min, max } if spec.key == "appOpacity" => Widget::Slider {
            label,
            value: value.parse::<f32>().unwrap_or(*max as f32),
            min: *min as f32,
            max: *max as f32,
            display: format!("{value}%"),
            disabled: false,
        },
        Kind::Int { .. } => Widget::Field {
            label: if spec.key == "penWidth" { String::new() } else { label },
            value,
            placeholder: if spec.key == "penWidth" { tr("Pen width").into_owned() } else { String::new() },
            max_len: 6,
            error,
            disabled: false,
        },
        Kind::Color { allow_empty } => {
            let node_id = format!("setting:{}", spec.key);
            let default_bg = core.theme_void_hex();
            let effective = if value.is_empty() && spec.key == "canvasBackground" {
                default_bg.as_str()
            } else {
                &value
            };
            let swatches = if spec.key == "accentColor" { accent_presets() } else { palette() };
            Widget::Colors {
                label: if spec.key == "penColor" { tr("Pen").into_owned() } else { label },
                compact: spec.key == "penColor",
                swatches,
                value: value.clone(),
                clearable: *allow_empty,
                hex_input: true,
                spectrum: Some(core.color_pickers.spectrum(&node_id, effective)),
                error,
            }
        }
        Kind::Text { max_len } => Widget::Field {
            label,
            value,
            placeholder: match spec.key {
                "displayName" => tr("Your name").into_owned(),
                _ => String::new(),
            },
            max_len: *max_len,
            error,
            disabled: false,
        },
        Kind::Shortcuts | Kind::TableStyles => Widget::Text { text: String::new(), tone: Tone::Muted },
    };
    let control = Node::leaf(format!("setting:{}", spec.key), widget);
    match spec.key {
        "canvasBackground" => Node::with(
            "settings:row:canvasBackground",
            Widget::Stack { gap: theme::SPACE_6 },
            vec![
                control,
                Node::leaf(
                    "settings:use-theme-color",
                    Widget::ActionButton {
                        label: tr("Use theme color").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Ghost,
                        disabled: matches!(
                            core.settings.get("canvasBackground"),
                            Some(settings::Value::Text(v)) if v.is_empty()
                        ),
                    },
                ),
            ],
        ),
        "libraryFolder" => {
            let configured = display_value(core, "libraryFolder");
            let is_default = configured.trim().is_empty();
            let current = if is_default {
                let def = core.device.default_library_dir();
                if def.is_empty() { tr("Default folder").into_owned() } else { def }
            } else {
                configured
            };
            Node::with(
                "settings:row:libraryFolder",
                Widget::Stack { gap: theme::SPACE_6 },
                vec![
                    Node::leaf(
                        "settings:library-folder:label",
                        Widget::Text { text: tr_str(spec.label).into_owned(), tone: Tone::Normal },
                    ),
                    Node::leaf(
                        "setting:libraryFolder",
                        Widget::Text { text: current, tone: Tone::Muted },
                    ),
                    Node::with(
                        "settings:library-folder:actions",
                        Widget::Row { gap: theme::SPACE_8 },
                        vec![
                            Node::leaf(
                                "settings:library-folder:change",
                                Widget::ActionButton {
                                    label: tr("Change…").into_owned(),
                                    icon: None,
                                    shortcut: None,
                                    kind: ButtonKind::Surface,
                                    disabled: core.library.folder_busy,
                                },
                            ),
                            Node::leaf(
                                "settings:library-folder:reset",
                                Widget::ActionButton {
                                    label: tr("Reset to default").into_owned(),
                                    icon: None,
                                    shortcut: None,
                                    kind: ButtonKind::Ghost,
                                    disabled: is_default || core.library.folder_busy,
                                },
                            ),
                        ],
                    ),
                ],
            )
        }
        _ => {
            if let Some(desc) = description_for(spec.key) {
                Node::with(
                    format!("settings:row:{}", spec.key),
                    Widget::Stack { gap: theme::SPACE_2 },
                    vec![
                        control,
                        Node::leaf(
                            format!("settings:desc:{}", spec.key),
                            Widget::Text { text: desc.into_owned(), tone: Tone::Muted },
                        ),
                    ],
                )
            } else {
                control
            }
        }
    }
}

fn setting_visible(core: &Core, key: &str) -> bool {
    let caps = &core.caps;
    match key {
        "showComments" => caps.comments,
        "libraryFolder" => caps.library,
        "autoOptimizeImages" => cfg!(feature = "cpu-export") && caps.library && caps.media_bytes,
        crate::linked_images::SETTING_KEY => crate::linked_images::native_supported(core),
        "notifyUpdates" | "notifyNews" | "includeBetaUpdates" => caps.updates,
        "tempFolder" | "useScreenColorProfile" | "unsavedSceneBehavior" | "autoOpenLastScene" => caps.library,
        "appOpacity" | "windowStyle" | "defaultWindowMode" | "openFilesIn" => caps.windows,
        "alignmentPadding" | "gizmoEnabled" | "imageBorders" | "bringSelectedToFront" | "selectNewImages"
        | "autoParentPastedNotes" | "groupsLockedByDefault" | "penColor" | "penWidth" | "selectAllOnEdit"
        | "snap" | "smartGuides" => caps.edit,
        _ => true,
    }
}

fn button(id: &str, label: &str, kind: ButtonKind, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton { label: label.to_owned(), icon: None, shortcut: None, kind, disabled })
}

fn text_row(id: &str, text: String, tone: Tone) -> Node {
    Node::leaf(id, Widget::Text { text, tone })
}

/// Application colour roles of the active preset (`#121`, `#122`): one colour picker per role.
fn roles_group(core: &Core) -> Node {
    let preset = theme::current_preset(core);
    let roles = theme::roles_for(core, preset);
    let overridden = theme::role_overrides(core, preset);
    let mut rows = Vec::new();
    for (role, hex) in roles.iter() {
        rows.push(Node::leaf(
            format!("settings:role:{role}"),
            Widget::Colors {
                label: tr_str(theme::role_label(role)).into_owned(),
                compact: true,
                swatches: palette(),
                value: hex.to_owned(),
                clearable: false,
                hex_input: true,
                spectrum: None,
                error: core.setting_errors.get(&format!("role:{role}")).cloned().unwrap_or_default(),
            },
        ));
    }
    rows.push(button("settings:roles:reset", &tr("Reset colours"), ButtonKind::Ghost, overridden.is_empty()));
    Node::with("group:Colours", Widget::Group { title: tr("Colours").into_owned() }, rows)
}

fn restore_confirm() -> Node {
    Node::with(
        "settings:restore-confirm",
        Widget::Dialog { title: tr("Restore all defaults").into_owned() },
        vec![
            text_row(
                "settings:restore-confirm:body",
                tr("Every setting returns to its default, except your language, profile and library folder. This cannot be undone.").into_owned(),
                Tone::Normal,
            ),
            Node::with(
                "settings:restore-confirm:footer",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    button("settings:restore-confirm:cancel", &tr("Cancel"), ButtonKind::Surface, false),
                    button("settings:restore-confirm:yes", &tr("Restore defaults"), ButtonKind::Gold, false),
                ],
            ),
        ],
    )
}

/// Keys kept by "Restore all defaults" (identity and environment, not preferences).
const RESTORE_KEEPS: [&str; 5] = ["language", "displayName", "userColor", "libraryFolder", "syncRelayUrl"];

fn pur_assoc_effect(core: &Core) -> Effect {
    let flag = |k: &str| matches!(core.settings.get(k), Some(settings::Value::Bool(true)));
    Effect::SyncPurAssoc {
        file_assoc: flag("associatePurFiles"),
        thumbnails: flag("explorerPurThumbnails"),
    }
}

/// Reset every setting except [`RESTORE_KEEPS`] to its default and persist (`#167`).
pub fn restore_defaults(core: &mut Core) -> Vec<Effect> {
    let defaults = settings::Settings::new();
    let mut effects = Vec::new();
    for spec in settings::specs() {
        if RESTORE_KEEPS.contains(&spec.key) || (spec.group == "Internal" && spec.key != "shortcuts") {
            continue;
        }
        let Some(value) = defaults.get(spec.key).cloned() else { continue };
        if core.settings.get(spec.key) == Some(&value) {
            continue;
        }
        if let Err(error) = settings::save_key(&*core.store, &mut core.settings, spec.key, value) {
            return vec![Effect::Error(error.to_string())];
        }
        effects.extend(core.on_setting_applied(spec.key));
        if !matches!(spec.key, "associatePurFiles" | "explorerPurThumbnails") {
            effects.extend(side_effects(core, spec.key));
        }
    }
    if core.caps.library {
        // Always emit once with the final defaults so Windows syncs the registry whenever its
        // current registration differs (even if in-memory values already matched defaults).
        effects.push(pur_assoc_effect(core));
    }
    core.setting_drafts.retain(|key, _| key.starts_with(':'));
    core.setting_errors.clear();
    effects.extend([Effect::SettingsChanged, Effect::View]);
    effects
}

/// Pretty JSON of every persisted setting (`miref-settings.json`).
pub fn export_json(core: &Core) -> String {
    let value: serde_json::Value = serde_json::from_str(&core.settings.to_json()).unwrap_or_default();
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

/// Import a `miref-settings.json`: valid known keys are applied, unknown or invalid ones are skipped.
/// The shell routes `Event::File { purpose: "import-settings", .. }` here.
pub fn import_file(core: &mut Core, bytes: Vec<u8>) -> Vec<Effect> {
    let Ok(text) = String::from_utf8(bytes) else {
        return vec![Effect::Error(tr("This is not a MiRef settings file.").into_owned())];
    };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&text) else {
        return vec![Effect::Error(tr("This is not a MiRef settings file.").into_owned())];
    };
    let candidate = settings::Settings::from_json(&text);
    let defaults = settings::Settings::new();
    let mut effects = Vec::new();
    let mut applied = 0usize;
    let mut saw_pur_assoc = false;
    for (key, raw) in &map {
        if key == "onlineSavingMigrated" { continue; }
        let Some(spec) = settings::specs().iter().find(|s| s.key == key) else { continue };
        let Some(value) = candidate.get(spec.key).cloned() else { continue };
        // A rejected entry falls back to the default: skip it unless it really is what the file says.
        let accepted = serde_json::to_value(&value).is_ok_and(|v| &v == raw) || defaults.get(spec.key) != Some(&value);
        if !accepted {
            continue;
        }
        if settings::save_key(&*core.store, &mut core.settings, spec.key, value).is_ok() {
            applied += 1;
            effects.extend(core.on_setting_applied(spec.key));
            if matches!(spec.key, "associatePurFiles" | "explorerPurThumbnails") {
                saw_pur_assoc = true;
            } else {
                effects.extend(side_effects(core, spec.key));
            }
        }
    }
    if saw_pur_assoc && core.caps.library {
        // Emit once with both final values even when matching in-memory defaults (e.g. `true`),
        // so Windows syncs the registry whenever its current registration differs.
        effects.push(pur_assoc_effect(core));
    }
    effects.push(Effect::SettingsChanged);
    effects.push(Effect::Notice(trf("Imported {n} settings.", &[("n", &applied.to_string())])));
    effects.push(Effect::View);
    effects
}

/// Shell effects a setting change needs beyond persisting it (`on_setting_applied` covers the rest).
fn side_effects(core: &mut Core, key: &str) -> Vec<Effect> {
    let text = |k: &str| match core.settings.get(k) {
        Some(settings::Value::Text(v)) => v.clone(),
        _ => String::new(),
    };
    let int = |k: &str, d: i64| match core.settings.get(k) {
        Some(settings::Value::Int(v)) => *v,
        _ => d,
    };
    let flag = |k: &str| matches!(core.settings.get(k), Some(settings::Value::Bool(true)));
    match key {
        "performanceMode" | "cpuAllocationPct" | "useScreenColorProfile" if core.caps.library => {
            vec![Effect::ConfigurePerf {
                mode: text("performanceMode"),
                cpu_pct: int("cpuAllocationPct", 100).clamp(10, 100) as u8,
                screen_profile: flag("useScreenColorProfile"),
            }]
        }
        "associatePurFiles" | "explorerPurThumbnails" if core.caps.library => {
            vec![Effect::SyncPurAssoc { file_assoc: flag("associatePurFiles"), thumbnails: flag("explorerPurThumbnails") }]
        }
        "themePreset" => {
            let preset = theme::current_preset(core);
            theme::apply_preset(core, preset)
        }
        _ => Vec::new(),
    }
}

/// Build the Settings dialog tree (`03-settings`) when it is open.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::Settings) {
        return None;
    }
    if core.setting_drafts.contains_key(RESTORE_KEY) {
        return Some(restore_confirm());
    }
    if core.caps.library && let Some(pending) = &core.library.pending_folder {
        let target_display = match &pending.target {
            Some(path) => path.clone(),
            None => {
                let def = core.device.default_library_dir();
                if def.is_empty() { tr("Default library folder").into_owned() } else { def }
            }
        };
        return Some(Node::with(
            "settings:library-confirm",
            Widget::Dialog { title: tr("Change library folder").into_owned() },
            vec![
                Node::leaf(
                    "settings:library-confirm:subtitle",
                    Widget::Text { text: target_display, tone: Tone::Muted },
                ),
                Node::leaf(
                    "settings:library-confirm:body",
                    Widget::Text {
                        text: tr("Move your boards and media to this folder, or use the boards already there.").into_owned(),
                        tone: Tone::Normal,
                    },
                ),
                Node::with(
                    "settings:library-confirm:footer",
                    Widget::Row { gap: theme::SPACE_8 },
                    vec![
                        Node::leaf(
                            "settings:library-confirm:use-existing",
                            Widget::ActionButton {
                                label: tr("Use the boards already there").into_owned(),
                                icon: None,
                                shortcut: None,
                                kind: ButtonKind::Surface,
                                disabled: false,
                            },
                        ),
                        Node::leaf(
                            "settings:library-confirm:move",
                            Widget::ActionButton {
                                label: tr("Move my boards there").into_owned(),
                                icon: None,
                                shortcut: None,
                                kind: ButtonKind::Gold,
                                disabled: false,
                            },
                        ),
                    ],
                ),
            ],
        ));
    }

    let active = active_tab(core);
    let nav_options = SECTIONS.into_iter().map(|(value, _, icon)| Choice {
        value: value.into(),
        label: tab_title(value),
        icon: Some(icon.into()),
    }).collect();
    let mut children = Vec::new();
    let page = core.settings_sub_page.and_then(|id| available_page(core, id));
    if page.is_some() {
        children.push(navigation_button("settings:back", tab_title(active), "chevron-left.svg"));
    }
    children.push(Node::leaf(
        "settings:nav",
        Widget::Tabs { options: nav_options, value: active.into(), style: TabStyle::Sidebar },
    ));
    let pane = if let Some(page) = page {
        render_rows(core, page.rows)
    } else {
        let mut rows = render_rows(core, root_rows(active));
        rows.extend(SUB_PAGES.iter().filter(|page| page.tab == active && page.rows.iter().any(|key| row_visible(core, key)))
            .map(|page| navigation_button(
                &format!("{LINK_PREFIX}{}", page.id),
                tr_str(page.title).into_owned(),
                "chevron-right.svg",
            )));
        rows
    };
    let pane_id = page.map_or(active, |page| page.id);
    children.push(Node::with(format!("settings:content:{pane_id}"), Widget::Stack { gap: theme::SPACE_8 }, pane));

    children.push(Node::leaf("settings:footer:divider", Widget::Divider));
    children.push(Node::with(
        "settings:footer",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "settings:foot-note",
                Widget::Text {
                    text: tr("Changes save automatically.").into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::leaf(
                "settings:done",
                Widget::ActionButton {
                    label: tr("Done").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Gold,
                    disabled: false,
                },
            ),
        ],
    ));

    Some(Node::with(
        "settings",
        Widget::Dialog { title: page.map_or_else(|| tr("Settings").into_owned(), |page| tr_str(page.title).into_owned()) },
        children,
    ))
}

fn tab_title(tab: &str) -> String {
    let title = SECTIONS.iter().find(|(id, _, _)| *id == tab).expect("known tab").1;
    let translated = tr_str(title);
    translated.strip_prefix("Settings: ").unwrap_or(&translated).to_owned()
}

fn root_rows(tab: &str) -> &'static [&'static str] {
    match tab {
        "general" => &["language", "libraryFolder", "autoOpenLastScene", "autosave", "recentBoards"],
        "look" => &["themePreset", "accentColor", "canvasBackground", "grid", "appOpacity", "hideBars", "windowStyle"],
        "canvas" => &["snap", "smartGuides", "minimap", "pen", "wheel", "navPreset", "shortcuts"],
        "images" => &[crate::linked_images::SETTING_KEY, "autoOptimizeImages", "arrangeNewImages", "selectNewImages", "imageBorders"],
        "account" => &["displayName", "userColor", "account", "recovery"],
        _ => &[],
    }
}

fn navigation_button(id: &str, label: String, icon: &str) -> Node {
    Node::leaf(id, Widget::ActionButton {
        label,
        icon: Some(icon.into()),
        shortcut: None,
        kind: ButtonKind::Ghost,
        disabled: false,
    })
}

fn row_visible(core: &Core, key: &str) -> bool {
    match key {
        "export" => core.caps.library && core.caps.export,
        "import" => core.caps.library && core.caps.import,
        "account" => core.caps.share_manage || core.auth.user.is_some() || core.auth.configured == Some(true),
        "recovery" => core.caps.library && (core.auth.account_key.is_some() || core.caps.share_manage),
        "shortcuts" => core.caps.help_dialogs,
        "pen" => core.caps.edit,
        _ => Merge::find(key).map_or_else(|| setting_visible(core, key), |merge| merge.visible(core)),
    }
}

fn available_page(core: &Core, id: &str) -> Option<&'static SubPage> {
    SUB_PAGES.iter().find(|page| page.tab == active_tab(core) && page.id == id
        && page.rows.iter().any(|key| row_visible(core, key)))
}

fn render_rows(core: &Core, keys: &[&str]) -> Vec<Node> {
    keys.iter().filter(|key| row_visible(core, key)).filter_map(|key| {
        Some(match *key {
            "account" => account_row(core),
            "recovery" => recovery_row(core).or_else(|| core.caps.share_manage.then(||
                button("settings:recovery-key", &tr("Use recovery key…"), ButtonKind::Surface, false)))?,
            "shortcuts" => button("settings:open-shortcuts", &tr("Keyboard shortcuts…"), ButtonKind::Surface, false),
            "pen" => Node::with("settings:row:pen", Widget::Row { gap: theme::SPACE_8 }, vec![
                setting_node(core, spec("penColor")?),
                setting_node(core, spec("penWidth")?),
            ]),
            "roles" => roles_group(core),
            "export" => button("settings:export", &tr("Export settings…"), ButtonKind::Surface, false),
            "import" => button("settings:import", &tr("Import settings…"), ButtonKind::Surface, false),
            "freeSpace" => button("settings:free-space", &tr("Free up space"), ButtonKind::Surface, false),
            "restore" => button("settings:restore-defaults", &tr("Restore all defaults…"), ButtonKind::DangerQuiet, false),
            key => {
                if let Some(merge) = Merge::find(key) {
                    merge.node(core, key)
                } else {
                    setting_node(core, spec(key)?)
                }
            }
        })
    }).collect()
}

fn spec(key: &str) -> Option<&'static settings::Spec> {
    settings::specs().iter().find(|spec| spec.key == key)
}

#[derive(Clone, Copy)]
enum Merge {
    Autosave,
    RecentBoards,
    HideBars,
    ArrangeImages,
    Groups,
    PurFiles,
    AlwaysOnTop,
    SharpPixels,
}

impl Merge {
    const CONTROLS: [(&str, Self); 8] = [
        ("autosave", Self::Autosave),
        ("recentBoards", Self::RecentBoards),
        ("hideBars", Self::HideBars),
        ("arrangeNewImages", Self::ArrangeImages),
        ("groups", Self::Groups),
        ("purFiles", Self::PurFiles),
        ("defaultWindowMode", Self::AlwaysOnTop),
        ("defaultImageSampling", Self::SharpPixels),
    ];

    fn find(key: &str) -> Option<Self> {
        Self::CONTROLS.iter().find(|(id, _)| *id == key).map(|(_, control)| *control)
    }

    fn visible(self, core: &Core) -> bool {
        match self {
            Self::Autosave | Self::RecentBoards | Self::PurFiles => core.caps.library,
            Self::HideBars => core.caps.windows && core.can_auto_hide_chrome(),
            Self::AlwaysOnTop => core.caps.windows,
            Self::ArrangeImages | Self::Groups => core.caps.edit,
            Self::SharpPixels => true,
        }
    }

    fn node(self, core: &Core, key: &str) -> Node {
        let read = |key: &str| display_value(core, key);
        let flag = |key: &str| core.settings.get(key) == Some(&settings::Value::Bool(true));
        let (label, value, options) = match self {
            Self::Autosave => {
                let value = if flag("periodicSave") { read("periodicSaveMinutes") } else { "0".into() };
                let mut minutes = vec![1, 5, 10, 30];
                if let Ok(current) = value.parse::<i64>()
                    && current > 0 && !minutes.contains(&current)
                {
                    minutes.push(current);
                    minutes.sort_unstable();
                }
                let mut options = vec![("0".into(), tr("Off").into_owned())];
                options.extend(minutes.into_iter().map(|n| {
                    let value = n.to_string();
                    let label = if n == 1 { tr("Every minute").into_owned() }
                        else { trf("Every {n} min", &[("n", &value)]) };
                    (value, label)
                }));
                (tr("Autosave"), value, options)
            }
            Self::RecentBoards => {
                let value = if flag("showRecentOnStart") { read("recentFilesCount") } else { "0".into() };
                let mut options = choices(&[("0", tr("Off")), ("5", "5".into()), ("10", "10".into()), ("20", "20".into())]);
                if !options.iter().any(|(option, _)| *option == value) {
                    options.push((value.clone(), value.clone()));
                }
                (tr("Recent boards"), value, options)
            }
            Self::ArrangeImages => {
                let value = if flag("packNewImages") { read("packNewBy") } else { "off".into() };
                let mut options = choices(&[
                    ("optimal", tr("Best fit")), ("name", tr("By name")),
                    ("order", tr("By date added")), ("off", tr("Off")),
                ]);
                if value == "path" {
                    options.push(("path".into(), tr("By folder").into_owned()));
                }
                (tr("Arrange new images"), value, options)
            }
            Self::Groups => {
                let value = match (flag("dragIntoGroups"), flag("dragOutOfGroups")) {
                    (false, false) => "manual",
                    (true, false) => "add",
                    (true, true) => "both",
                    (false, true) => "remove",
                };
                let mut options = choices(&[("add", tr("Add on drop")), ("both", tr("Add and remove")), ("manual", tr("Manual"))]);
                if value == "remove" {
                    options.push(("remove".into(), tr("Remove on drag").into_owned()));
                }
                (tr("Groups"), value.into(), options)
            }
            other => {
                let (label, value) = match other {
                    Self::HideBars => (tr("Hide bars when idle"), !flag("uiPinned") || read("titleBarVisibility") == "never"),
                    Self::PurFiles => (tr("Open .pur files"), flag("associatePurFiles")),
                    Self::AlwaysOnTop => (tr("Always on top"), read("defaultWindowMode") == "alwaysOnTop"),
                    Self::SharpPixels => (tr("Sharp pixels"), read("defaultImageSampling") == "nearest"),
                    _ => unreachable!("select controls handled above"),
                };
                let control = Node::leaf(format!("setting:{key}"), Widget::Toggle {
                    label: label.into_owned(), value, disabled: false,
                });
                if !matches!(self, Self::HideBars) {
                    return control;
                }
                return Node::with("settings:row:hideBars", Widget::Stack { gap: theme::SPACE_2 }, vec![
                    control,
                    text_row("settings:desc:hideBars", tr("Toolbars show when you move the mouse.").into_owned(), Tone::Muted),
                ]);
            }
        };
        Node::leaf(format!("setting:{key}"), Widget::Select {
            label: label.into_owned(),
            value,
            options: options.into_iter().map(|(value, label)| Choice { value, label, icon: None }).collect(),
        })
    }

    fn update(self, core: &mut Core, value: Value) -> Vec<Effect> {
        use settings::Value::{Bool, Int, Text};
        if !self.visible(core) {
            return Vec::new();
        }
        let changes = match (self, value) {
            (Self::Autosave, Value::Text(value)) => {
                let Ok(minutes @ 0..=120) = value.parse::<i64>() else { return Vec::new() };
                if minutes == 0 {
                    vec![("periodicSave", Bool(false))]
                } else {
                    vec![("periodicSave", Bool(true)), ("periodicSaveMinutes", Int(minutes))]
                }
            }
            (Self::RecentBoards, Value::Text(value)) => {
                let Ok(count @ 0..=30) = value.parse::<i64>() else { return Vec::new() };
                vec![("showRecentOnStart", Bool(count > 0)), ("recentFilesCount", Int(count))]
            }
            (Self::HideBars, Value::Bool(on)) => vec![
                ("titleBarVisibility", Text(if on { "cursorMove" } else { "hover" }.into())),
                ("uiPinned", Bool(!on)),
            ],
            (Self::ArrangeImages, Value::Text(order)) => match order.as_str() {
                "off" => vec![("packNewImages", Bool(false))],
                "optimal" | "name" | "order" | "path" => vec![("packNewImages", Bool(true)), ("packNewBy", Text(order))],
                _ => return Vec::new(),
            },
            (Self::Groups, Value::Text(value)) => {
                let (add, remove) = match value.as_str() {
                    "manual" => (false, false),
                    "add" => (true, false),
                    "remove" => (false, true),
                    "both" => (true, true),
                    _ => return Vec::new(),
                };
                vec![("dragIntoGroups", Bool(add)), ("dragOutOfGroups", Bool(remove))]
            }
            (Self::PurFiles, Value::Bool(on)) => vec![("associatePurFiles", Bool(on)), ("explorerPurThumbnails", Bool(on))],
            (Self::AlwaysOnTop, Value::Bool(on)) => {
                vec![("defaultWindowMode", Text(if on { "alwaysOnTop" } else { "normal" }.into()))]
            }
            (Self::SharpPixels, Value::Bool(on)) => {
                vec![("defaultImageSampling", Text(if on { "nearest" } else { "bilinear" }.into()))]
            }
            _ => return Vec::new(),
        };
        if let Err(error) = settings::save_keys(&*core.store, &mut core.settings, &changes) {
            return vec![Effect::Error(error.to_string())];
        }
        let mut effects = Vec::new();
        for (key, _) in &changes {
            effects.extend(core.on_setting_applied(key));
        }
        // The shell reads both association flags in one effect.
        effects.extend(side_effects(core, changes[0].0));
        effects.extend([Effect::SettingsChanged, Effect::View]);
        effects
    }
}

fn choices(options: &[(&str, Cow<'_, str>)]) -> Vec<(String, String)> {
    options.iter().map(|(value, label)| ((*value).into(), label.to_string())).collect()
}

fn account_row(core: &Core) -> Node {
    if let Some(user) = &core.auth.user {
        let desc = if !user.name.trim().is_empty() && !user.name.eq_ignore_ascii_case(&user.email) {
            format!("{} ({})", user.name.trim(), user.email)
        } else {
            user.email.clone()
        };
        let account_children = vec![
                Node::with(
                    "settings:account:identity",
                    Widget::Row { gap: theme::SPACE_10 },
                    vec![
                        Node::leaf(
                            "settings:account:avatar",
                            Widget::Avatar {
                                initials: crate::access::initials(&user.name, &user.email),
                                peer_index: 4,
                                medium: true,
                                online: None,
                                image: core.avatar_image(&user.picture),
                            },
                        ),
                        Node::with(
                            "settings:account:copy",
                            Widget::Stack { gap: theme::SPACE_1 },
                            vec![
                                Node::leaf(
                                    "settings:account:label",
                                    Widget::Text { text: tr("Google account").into_owned(), tone: Tone::Normal },
                                ),
                                Node::leaf(
                                    "settings:account:desc",
                                    Widget::Text { text: desc, tone: Tone::Muted },
                                ),
                            ],
                        ),
                    ],
                ),
                Node::leaf(
                    "settings:sign-out",
                    Widget::ActionButton {
                        label: tr("Sign out").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Surface,
                        disabled: core.auth.busy,
                    },
                ),
        ];
        Node::with("settings:row:account", Widget::Stack { gap: theme::SPACE_6 }, account_children)
    } else {
        let unconfigured = core.auth.configured == Some(false);
        let desc = if unconfigured {
            tr("Sign-in unavailable")
        } else {
            tr("Sign in to share or join boards.")
        };
        Node::with(
            "settings:row:account",
            Widget::Stack { gap: theme::SPACE_6 },
            vec![
                Node::leaf(
                    "settings:account:label",
                    Widget::Text { text: tr("Google account").into_owned(), tone: Tone::Normal },
                ),
                Node::leaf(
                    "settings:account:desc",
                    Widget::Text { text: desc.into_owned(), tone: Tone::Muted },
                ),
                Node::leaf(
                    "settings:sign-in",
                    Widget::ActionButton {
                        label: tr("Sign in with Google").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Surface,
                        disabled: core.auth.busy || unconfigured,
                    },
                ),
            ],
        )
    }
}

/// Settings → Account → "Recovery code · Show", only while the account key is on this device.
fn recovery_row(core: &Core) -> Option<Node> {
    crate::akey::recovery_code(core)?;
    Some(Node::with(
        "settings:recovery",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "settings:recovery:label",
                Widget::Text { text: tr("Recovery code").into_owned(), tone: Tone::Normal },
            ),
            Node::leaf(
                "settings:recovery:show",
                Widget::ActionButton {
                    label: tr("Show").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: false,
                },
            ),
        ],
    ))
}

pub(crate) fn escape(core: &mut Core) -> Vec<Effect> {
    if core.setting_drafts.contains_key(RESTORE_KEY) {
        return handle(core, "settings:restore-confirm:cancel", Value::Click);
    }
    if core.library.pending_folder.is_none()
        && let Some(page) = core.settings_sub_page.take()
        && available_page(core, page).is_some()
    {
        return vec![Effect::View];
    }
    handle(core, "settings", Value::Click)
}

pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if id == "settings:recovery:show" && value == Value::Click && core.caps.library {
        return super::devices::show_recovery(core);
    }
    if matches!(id, "settings:restore-confirm" | "settings:restore-confirm:cancel") && matches!(value, Value::Click) {
        core.setting_drafts.remove(RESTORE_KEY);
        return vec![Effect::View];
    }
    if id == "settings:restore-confirm:yes" && matches!(value, Value::Click) {
        core.setting_drafts.remove(RESTORE_KEY);
        return restore_defaults(core);
    }
    if matches!(value, Value::Click) {
        match id {
            "settings:restore-defaults" => {
                core.setting_drafts.insert(RESTORE_KEY.into(), "1".into());
                return vec![Effect::View];
            }
            "settings:export" if row_visible(core, "export") => {
                return vec![Effect::SaveFile { name: "miref-settings.json".into(), bytes: export_json(core).into_bytes() }];
            }
            "settings:import" if row_visible(core, "import") => {
                return vec![Effect::PickFile { purpose: "import-settings".into(), extensions: vec!["json".into()] }];
            }
            "settings:recovery-key" if core.caps.share_manage && core.caps.library => {
                return vec![Effect::PickFile { purpose: "recovery-key".into(), extensions: vec!["txt".into()] }];
            }
            "settings:open-shortcuts" if row_visible(core, "shortcuts") => {
                core.settings_sub_page = None;
                core.dialog = Some(Panel::Shortcuts);
                return vec![Effect::View];
            }
            "settings:roles:reset" => {
                let preset = theme::current_preset(core);
                return theme::reset_roles(core, preset);
            }
            _ => {}
        }
    }
    if let Some(part) = id.strip_prefix("settings:role:")
        && let role = part.strip_suffix(":hex").unwrap_or(part)
        && let Value::Text(hex) = &value
        && theme::ROLES.contains(&role)
    {
        let preset = theme::current_preset(core);
        if theme::normalize_hex6(hex).is_none() {
            core.setting_errors.insert(format!("role:{role}"), tr("Enter a colour like #2458d3").into_owned());
            return vec![Effect::View];
        }
        core.setting_errors.remove(&format!("role:{role}"));
        return theme::set_role(core, preset, role, hex);
    }
    if id == "settings:library-confirm" && matches!(value, Value::Click) {
        core.library.pending_folder = None;
        return vec![Effect::View];
    }
    if id == "settings:library-confirm:move" && matches!(value, Value::Click) {
        if !core.caps.library {
            return Vec::new();
        }
        return crate::library::confirm_folder_switch(core, true);
    }
    if id == "settings:library-confirm:use-existing" && matches!(value, Value::Click) {
        if !core.caps.library {
            return Vec::new();
        }
        return crate::library::confirm_folder_switch(core, false);
    }
    if id == "settings" && matches!(value, Value::Click) && core.library.pending_folder.is_some() {
        core.library.pending_folder = None;
        return vec![Effect::View];
    }
    if matches!(id, "settings" | "settings:done") && matches!(value, Value::Click) {
        core.dialog = None;
        core.library.pending_folder = None;
        core.setting_drafts.retain(|key, _| key.starts_with(':') && key != RESTORE_KEY);
        core.setting_errors.clear();
        core.settings.ui_section = None;
        core.settings_sub_page = None;
        return vec![Effect::View];
    }
    if id == "settings:library-folder:change" && matches!(value, Value::Click) {
        if !core.caps.library || core.library.folder_busy {
            return Vec::new();
        }
        return vec![Effect::PickFolder { purpose: "library-folder".into() }];
    }
    if id == "settings:library-folder:reset" && matches!(value, Value::Click) {
        if !core.caps.library {
            return Vec::new();
        }
        return crate::library::request_folder_reset(core);
    }
    if id == "settings:nav" && let Value::Text(section) = value {
        if let Some(tab) = canonical_page(&section) {
            core.settings.ui_section = Some(tab.into());
            core.settings_sub_page = None;
        }
        return vec![Effect::View];
    }
    if value == Value::Click {
        if id == "settings:back" {
            core.settings_sub_page = None;
            return vec![Effect::View];
        }
        if let Some(id) = id.strip_prefix(LINK_PREFIX)
            && let Some(page) = available_page(core, id)
        {
            core.settings_sub_page = Some(page.id);
            return vec![Effect::View];
        }
        if id == "settings:free-space" {
            let mut effects = vec![Effect::ReleaseImageCache];
            if core.caps.library && core.board_id.is_some() {
                effects.extend(crate::library::clean_unused_media(core));
            } else {
                effects.push(Effect::View);
            }
            return effects;
        }
    }
    if id == "settings:use-theme-color" && value == Value::Click {
        return handle(core, "setting:canvasBackground", Value::Text(String::new()));
    }
    if id == "settings:sign-out" && matches!(value, Value::Click) {
        if !core.caps.share_manage && core.auth.user.is_none() {
            return Vec::new();
        }
        return crate::auth::sign_out(core);
    }
    if id == "settings:sign-in" && matches!(value, Value::Click) {
        if !row_visible(core, "account") {
            return Vec::new();
        }
        return crate::auth::sign_in(core, None);
    }

    let Some(rest) = id.strip_prefix("setting:") else {
        return Vec::new();
    };
    let (key, sub) = match rest.split_once(':') {
        Some((k, s)) => (k, Some(s)),
        None => (rest, None),
    };
    if sub.is_none() && let Some(merge) = Merge::find(key) {
        return merge.update(core, value);
    }
    if !setting_visible(core, key) {
        return Vec::new();
    }
    let Some(spec) = spec(key) else {
        return Vec::new();
    };
    if sub.is_some()
        && let Kind::Color { allow_empty } = spec.kind
    {
        let base_id = format!("setting:{key}");
        let current = display_value(core, key);
        let default_bg = core.theme_void_hex();
        let effective = if current.is_empty() && key == "canvasBackground" {
            default_bg.as_str()
        } else {
            &current
        };
        return match core.color_pickers.handle_event(&base_id, id, &value, effective, allow_empty) {
            Some(PickerAction::Preview(hex)) => {
                if core.settings.set(key, settings::Value::Text(hex)).is_err() {
                    return Vec::new();
                }
                core.setting_drafts.remove(key);
                core.setting_errors.remove(key);
                let mut effects = core.on_setting_applied(key);
                effects.push(Effect::SettingsChanged);
                effects.push(Effect::View);
                effects
            }
            Some(PickerAction::Commit(hex)) => {
                if core.settings.set(key, settings::Value::Text(hex.clone())).is_err() {
                    return Vec::new();
                }
                core.setting_drafts.remove(key);
                core.setting_errors.remove(key);
                match settings::save_key(&*core.store, &mut core.settings, key, settings::Value::Text(hex)) {
                    Ok(()) => {
                        let mut effects = core.on_setting_applied(key);
                        effects.push(Effect::SettingsChanged);
                        effects.push(Effect::View);
                        effects
                    }
                    Err(error) => vec![Effect::Error(error.to_string())],
                }
            }
            Some(PickerAction::EndDrag) => {
                let saved = match core.settings.get(key).cloned() {
                    Some(val) => settings::save_key(&*core.store, &mut core.settings, key, val),
                    None => Ok(()),
                };
                match saved {
                    Ok(()) => {
                        let mut effects = core.on_setting_applied(key);
                        effects.push(Effect::SettingsChanged);
                        effects.push(Effect::View);
                        effects
                    }
                    Err(error) => vec![Effect::Error(error.to_string())],
                }
            }
            Some(PickerAction::InvalidHex(raw)) => invalid(core, key, raw, spec),
            None => Vec::new(),
        };
    }
    if sub.is_some() {
        return Vec::new();
    }
    let raw = display_value_from(&value);
    let next = match (&spec.kind, value) {
        (Kind::Bool, Value::Bool(value)) => settings::Value::Bool(value),
        (Kind::Int { min, max }, Value::Text(value)) => {
            let Ok(parsed) = value.parse::<i64>() else {
                return invalid(core, key, value, spec);
            };
            if parsed < *min || parsed > *max {
                return invalid(core, key, value, spec);
            }
            settings::Value::Int(parsed)
        }
        (Kind::Int { min, max }, Value::Number(value)) => {
            if !value.is_finite() {
                return Vec::new();
            }
            let parsed = (value.round() as i64).clamp(*min, *max);
            settings::Value::Int(parsed)
        }
        (Kind::Choice(_), Value::Text(value)) => settings::Value::Text(value),
        (Kind::Color { .. }, Value::Text(value)) => settings::Value::Text(value),
        (Kind::Text { .. }, Value::Text(value)) => settings::Value::Text(value),
        _ => return Vec::new(),
    };

    if core.settings.set(key, next.clone()).is_err() {
        return invalid(core, key, raw, spec);
    }

    if matches!(spec.kind, Kind::Color { .. }) {
        let saved = display_value(core, key);
        core.color_pickers.sync_external(id, &saved);
    }
    core.setting_drafts.remove(key);
    core.setting_errors.remove(key);
    // Persist the explicitly requested key: a retry after a failed write must write that value
    // again instead of diffing the already updated memory against itself.
    match settings::save_key(&*core.store, &mut core.settings, key, next) {
        Ok(()) => {
            let mut effects = core.on_setting_applied(key);
            effects.extend(side_effects(core, key));
            effects.push(Effect::SettingsChanged);
            effects.push(Effect::View);
            effects
        }
        Err(error) => vec![Effect::Error(error.to_string())],
    }
}

/// Turn "Only people on my network" off, from the Share dialog.
pub(crate) fn allow_internet(core: &mut Core) -> Vec<Effect> {
    cut!();
    match settings::save_key(&*core.store, &mut core.settings, "syncConnection", settings::Value::Text("internet".into())) {
        Ok(()) => {
            let mut effects = core.on_setting_applied("syncConnection");
            effects.extend([Effect::SettingsChanged, Effect::View]);
            effects
        }
        Err(error) => vec![Effect::Error(error.to_string())],
    }
}

fn invalid(core: &mut Core, key: &str, draft: String, spec: &settings::Spec) -> Vec<Effect> {
    let message = error_text(&spec.kind);
    core.setting_drafts.insert(key.into(), draft);
    core.setting_errors.insert(key.into(), message);
    vec![Effect::View]
}

fn error_text(kind: &Kind) -> String {
    match kind {
        Kind::Int { min, max } => trf("Enter a value between {min} and {max}", &[("min", &min.to_string()), ("max", &max.to_string())]),
        Kind::Text { max_len } => trf("Use at most {max_len} characters", &[("max_len", &max_len.to_string())]),
        Kind::Choice(_) => tr("Choose one of the options").into(),
        Kind::Color { .. } => tr("Enter a colour like #2458d3").into(),
        Kind::Bool | Kind::Shortcuts | Kind::TableStyles => String::new(),
    }
}

fn display_value(core: &Core, key: &str) -> String {
    core.settings
        .get(key)
        .map(display_setting)
        .unwrap_or_default()
}

fn display_setting(value: &settings::Value) -> String {
    match value {
        settings::Value::Bool(value) => value.to_string(),
        settings::Value::Int(value) => value.to_string(),
        settings::Value::Text(value) => value.clone(),
        settings::Value::Shortcuts(_) | settings::Value::TableStyles(_) => String::new(),
    }
}

fn display_value_from(value: &Value) -> String {
    match value {
        Value::Text(value) => value.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::Point(x, y) => format!("{x},{y}"),
        Value::Click | Value::DoubleClick => String::new(),
    }
}

fn accent_presets() -> Vec<Choice> {
    theme::ACCENT_PRESETS
        .into_iter()
        .map(|(value, label)| Choice {
            value: value.into(),
            label: tr_str(label).into_owned(),
            icon: None,
        })
        .collect()
}

fn palette() -> Vec<Choice> {
    PALETTE
        .into_iter()
        .map(|value| Choice {
            value: value.into(),
            label: value.into(),
            icon: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::setup;

    fn open_page(core: &mut Core, tab: &str, page: &str) {
        handle(core, "settings:nav", Value::Text(tab.into()));
        let link = format!("{LINK_PREFIX}{page}");
        assert!(build(core).unwrap().find(&link).is_some(), "{tab}/{page}");
        assert_eq!(handle(core, &link, Value::Click), [Effect::View]);
    }

    #[test]
    fn settings_tabs_and_navigation() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        let tree = build(&core).unwrap();
        let Widget::Tabs { options, value, .. } = &tree.find("settings:nav").unwrap().widget else { panic!() };
        assert!(options.iter().map(|t| t.value.as_str()).eq(["general", "look", "canvas", "images", "account"]));
        assert_eq!(value, "general");
        assert!(tree.find("settings:done").is_some());

        open_page(&mut core, "look", "colours");
        let tree = build(&core).unwrap();
        assert!(tree.find("settings:nav").is_some());
        assert!(tree.find("settings:back").is_some());
        assert!(tree.find("settings:content:colours").is_some());
        assert!(tree.find("setting:themePreset").is_none());
        handle(&mut core, "settings:back", Value::Click);
        assert!(build(&core).unwrap().find("settings:content:look").is_some());

        open_page(&mut core, "look", "colours");
        handle(&mut core, "settings:nav", Value::Text("look".into()));
        assert!(build(&core).unwrap().find("settings:content:look").is_some());

        open_page(&mut core, "look", "colours");
        let escape = crate::keys::parse("escape").unwrap();
        core.popover = Some("sel:more:popover".into());
        let state = core.ui_state(false, false);
        core.dispatch(crate::Event::Key(escape.clone()), &state);
        assert!(core.popover.is_none());
        assert!(build(&core).unwrap().find("settings:content:colours").is_some());

        let state = core.ui_state(false, false);
        core.dispatch(crate::Event::Key(escape.clone()), &state);
        assert!(build(&core).unwrap().find("settings:content:look").is_some());

        core.setting_drafts.insert(":comments:mode".into(), "board".into());
        handle(&mut core, "setting:displayName", Value::Text("x".repeat(45)));
        assert!(core.setting_errors.contains_key("displayName"));
        let state = core.ui_state(false, false);
        core.dispatch(crate::Event::Key(escape.clone()), &state);
        assert!(core.dialog.is_none());
        assert!(core.setting_errors.is_empty());
        assert!(!core.setting_drafts.contains_key("displayName"));
        assert_eq!(core.setting_drafts.get(":comments:mode").map(String::as_str), Some("board"));
        assert!(core.settings.ui_section.is_none());

        core.dialog = Some(Panel::Shortcuts);
        crate::panels::shortcuts::handle(&mut core, "shortcuts:filter", Value::Text("zoom".into()));
        let state = core.ui_state(false, false);
        core.dispatch(crate::Event::Key(escape), &state);
        assert!(core.dialog.is_none());
        assert!(core.settings.shortcuts_filter.is_empty());
    }

    #[test]
    fn transport_settings_are_hidden_and_saved_preferences_are_preserved() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        core.settings.set("syncConnection", settings::Value::Text("lan".into())).unwrap();
        for (tab, _, _) in SECTIONS {
            let ids = page_ids(&mut core, tab);
            for id in ["setting:syncConnection", "setting:syncRelayUrl", "setting:keepDefault"] {
                assert!(!ids.contains(&id.to_owned()));
            }
        }
        assert_eq!(core.settings.get("syncConnection"), Some(&settings::Value::Text("lan".into())));
    }

    #[test]
    fn settings_free_space_releases_image_cache() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        open_page(&mut core, "account", "backup");
        let tree = build(&core).unwrap();
        assert!(tree.find("settings:free-space").is_some());
        assert!(handle(&mut core, "settings:free-space", Value::Click).contains(&Effect::ReleaseImageCache));
    }

    #[test]
    fn notifications_follow_the_update_capability() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        open_page(&mut core, "general", "updates");
        assert!(matches!(
            &build(&core).unwrap().find("setting:notifyNews").unwrap().widget,
            Widget::Toggle { value: true, .. }
        ));
        core.dispatch(
            crate::Event::Set("notifyNews".into(), settings::Value::Bool(false)),
            &Default::default(),
        );
        assert!(matches!(
            &build(&core).unwrap().find("setting:notifyNews").unwrap().widget,
            Widget::Toggle { value: false, .. }
        ));
        core.set_capabilities(crate::Capabilities::viewer());
        let tree = build(&core).unwrap();
        assert!(tree.find("settings:page:updates").is_none());
        assert!(tree.find("setting:notifyNews").is_none());
    }

    #[test]
    fn avatar_falls_back_to_initials_then_shows_image_when_cached() {
        let (mut core, _, _) = setup();
        core.caps.share_manage = true;
        let state = core.ui_state(false, false);
        let raw_pic = "https://lh3.googleusercontent.com/a/test-user=s64-c";
        let effects = core.dispatch(
            crate::Event::Auth(crate::auth::In::Status {
                user: Some(crate::auth::User {
                    sub: "sub-1".into(),
                    email: "wayne@example.com".into(),
                    name: "Wayne Tran".into(),
                    picture: raw_pic.into(),
                }),
                client_id: "cid".into(),
            }),
            &state,
        );
        let expected_url = "https://lh3.googleusercontent.com/a/test-user=s96-c";
        assert!(effects.contains(&Effect::FetchAvatar { url: expected_url.into() }));
        assert_eq!(crate::access::avatar_fetch_url("http://lh3.googleusercontent.com/a/x"), None);
        assert_eq!(crate::access::avatar_fetch_url("https://evil.com/a/x"), None);

        core.dialog = Some(Panel::Settings);
        handle(&mut core, "settings:nav", Value::Text("profile".into()));
        let before_settings = build(&core).unwrap();
        let Widget::Avatar { initials, image, .. } = &before_settings.find("settings:account:avatar").unwrap().widget else {
            panic!("expected settings:account:avatar");
        };
        assert_eq!(initials, "WT");
        assert_eq!(image, &None);

        let before_lib = crate::panels::library::build(&core).unwrap();
        let Widget::Avatar { image: lib_img, .. } = &before_lib.find("library:avatar").unwrap().widget else {
            panic!("expected library:avatar");
        };
        assert_eq!(lib_img, &None);

        core.dispatch(
            crate::Event::AvatarCached {
                url: expected_url.into(),
                path: Some("/tmp/avatars/wt.png".into()),
            },
            &state,
        );

        let after_lib = crate::panels::library::build(&core).unwrap();
        let Widget::Avatar { image: after_lib_img, .. } = &after_lib.find("library:avatar").unwrap().widget else {
            panic!("expected library:avatar");
        };
        assert_eq!(after_lib_img.as_deref(), Some("/tmp/avatars/wt.png"));

        core.dialog = Some(Panel::Settings);
        handle(&mut core, "settings:nav", Value::Text("profile".into()));
        let after_settings = build(&core).unwrap();
        let Widget::Avatar { image: after_img, .. } = &after_settings.find("settings:account:avatar").unwrap().widget else {
            panic!("expected settings:account:avatar");
        };
        assert_eq!(after_img.as_deref(), Some("/tmp/avatars/wt.png"));

        // Signing out clears cached avatars and requested set so a subsequent sign-in re-fetches.
        let sign_out_fx = core.dispatch(
            crate::Event::Ui(Panel::Settings, "settings:sign-out".into(), Value::Click),
            &state,
        );
        assert!(sign_out_fx.contains(&Effect::Auth(crate::auth::Out::SignOut)));
        assert!(core.avatars.is_empty());
        assert!(core.avatar_requested.is_empty());

        // Re-seed and verify In::Status { user: None } also clears avatar caches.
        core.avatars.insert(expected_url.into(), "/tmp/avatars/wt.png".into());
        core.avatar_requested.insert(expected_url.into());
        core.dispatch(
            crate::Event::Auth(crate::auth::In::Status { user: None, client_id: "cid".into() }),
            &state,
        );
        assert!(core.avatars.is_empty());
        assert!(core.avatar_requested.is_empty());
    }

    #[test]
    fn avatar_url_validation_rejects_tricky_inputs() {
        for bad in [
            "http://lh3.googleusercontent.com/a/x",
            "https://evil.com/a/x",
            "https://evil=s1.googleusercontent.com",
            "https://evil=s1.googleusercontent.com/a/x",
            "https://lh3.googleusercontent.com",
            "https://lh3.googleusercontent.com/",
            "https://lh3.googleusercontent.com?sz=10",
            "https://lh3.googleusercontent.com#frag",
            "https://user@lh3.googleusercontent.com/a/x",
            "https://user:pass@lh3.googleusercontent.com/a/x",
            "https://lh3.googleusercontent.com:443/a/x",
            "https://googleusercontent.com/a/x",
            "https://.googleusercontent.com/a/x",
            "https://lh3.googleusercontent.com.evil.com/a/x",
            "https://lh3.googleusercontent.com\\@evil.com/a/x",
        ] {
            assert_eq!(crate::access::clean_picture(bad), "", "expected clean_picture to reject {bad}");
            assert_eq!(crate::access::avatar_fetch_url(bad), None, "expected avatar_fetch_url to reject {bad}");
        }
        assert_eq!(
            crate::access::avatar_fetch_url("https://lh3.googleusercontent.com/a/user-1?sz=40&foo=1").as_deref(),
            Some("https://lh3.googleusercontent.com/a/user-1?foo=1&sz=96")
        );
        assert_eq!(
            crate::access::avatar_fetch_url("https://lh3.googleusercontent.com/a/user-1").as_deref(),
            Some("https://lh3.googleusercontent.com/a/user-1=s96-c")
        );
    }

    #[test]
    fn opening_share_queues_avatars_for_members_and_pending_requests() {
        let mut core = crate::access::tests::core(7);
        core.caps.share_manage = true;
        let board = "b1".to_string();
        core.board_id = Some(board.clone());
        let me = core.device.node_id();
        let member_pic = "https://lh3.googleusercontent.com/a/offline-member=s64-c";
        let req_pic = "https://lh3.googleusercontent.com/a/pending-guest=s64-c";
        crate::access::fixture_owner(&mut core, &board, &[("Ana Nguyen", "node-ana".into())]).unwrap();
        let mut body = crate::access::record(&core, &board).unwrap().body;
        body.members[1].picture = member_pic.into();
        let signed = crate::access::sign(&core, body).unwrap();
        core.access.records.insert(board.clone(), signed);
        core.access.requests.entry(board.clone()).or_default().insert(
            "node-req".into(),
            crate::access::Request {
                node: "node-req".into(),
                user: crate::auth::User {
                    sub: "sub-req".into(),
                    email: "req@example.com".into(),
                    name: "Req User".into(),
                    picture: req_pic.into(),
                },
                link: None,
                verified: true,
            },
        );
        let _ = me;
        let state = core.ui_state(false, false);
        let effects = core.dispatch(crate::Event::Run(crate::Action::Share), &state);
        assert!(effects.contains(&Effect::FetchAvatar {
            url: "https://lh3.googleusercontent.com/a/offline-member=s96-c".into(),
        }));
        assert!(effects.contains(&Effect::FetchAvatar {
            url: "https://lh3.googleusercontent.com/a/pending-guest=s96-c".into(),
        }));
    }

    fn ids(node: &Node, out: &mut Vec<String>) {
        out.push(node.id.clone());
        for child in &node.children {
            ids(child, out);
        }
    }

    fn page_ids(core: &mut Core, page: &str) -> Vec<String> {
        handle(core, "settings:nav", Value::Text(page.into()));
        let mut out = Vec::new();
        ids(&build(core).unwrap(), &mut out);
        out
    }

    #[test]
    fn settings_inventory_matches_the_approved_pages() {
        let (mut core, _, _) = setup();
        core.set_capabilities(crate::Capabilities::all());
        core.dialog = Some(Panel::Settings);
        let before = core.settings.to_json();
        // From settings-simplify.md and demo v2. An arrow identifies the node replacing an old key.
        let inventory = [
            ("general", "", 5, "language libraryFolder autoOpenLastScene periodicSave=autosave periodicSaveMinutes=autosave recentFilesCount=recentBoards showRecentOnStart=recentBoards"),
            ("general", "updates", 3, "notifyUpdates notifyNews includeBetaUpdates"),
            ("general", "windows", 3, "defaultWindowMode openFilesIn associatePurFiles=purFiles explorerPurThumbnails=purFiles"),
            ("general", "storage", 3, "undoHistorySize tempFolder unsavedSceneBehavior"),
            ("look", "", 7, "themePreset accentColor canvasBackground grid appOpacity titleBarVisibility=hideBars uiPinned=hideBars windowStyle"),
            ("look", "colours", 1, "role:*=group:Colours roles:reset=settings:roles:reset"),
            ("canvas", "", 7, "snap smartGuides minimap penColor penWidth wheel navPreset shortcuts:open=settings:open-shortcuts"),
            ("canvas", "behaviour", 4, "invertZoom autoplayMedia showComments normalizeFromFirst"),
            ("canvas", "view-tools", 4, "canvasFlipX canvasGray viewFilter canvasLocked"),
            ("images", "", 5, "linkedImages=images.defaultStorage autoOptimizeImages selectNewImages imageBorders packNewImages=arrangeNewImages packNewBy=arrangeNewImages"),
            ("images", "groups", 3, "dragIntoGroups=groups dragOutOfGroups=groups groupsLockedByDefault autoParentPastedNotes"),
            ("images", "editing", 4, "bringSelectedToFront gizmoEnabled alignmentPadding selectAllOnEdit"),
            ("images", "display", 3, "defaultImageSampling useScreenColorProfile slideshowOrder"),
            ("account", "", 4, "displayName userColor account=settings:row:account recovery=settings:recovery-key"),
            ("account", "backup", 4, "releaseCache=settings:free-space cleanMedia=settings:free-space settings:export settings:import settings:restore=settings:restore-defaults"),
        ];
        let removed = "performanceMode cpuAllocationPct generateSceneThumbnails doubleClickEmptyToOpen scaleSceneOnResize windowStatePopup focusOnDrop lockWindowMaximized maximizeOverTaskbar doubleClickTitleMaximize disableClickThroughOnActivate resizeBorderWidth moveWindowThreshold sceneStatusIcon trackpadGestures overlayPerImageWindow gizmoHandleSize gizmoFadeInactive clipboardMaxImagePx slideshowFadeMode textureBudget sharpText settings:path settings:template";
        // The older tree also exposed these controls, which demo v2 folds into Theme or leaves stored only.
        let previous_extras = ["theme", "viewContrast", "viewLineThreshold"];
        let mut covered = std::collections::BTreeSet::new();
        let mut all = Vec::new();
        for (tab, page, max_rows, entries) in inventory {
            if page.is_empty() {
                handle(&mut core, "settings:nav", Value::Text(tab.into()));
            } else {
                open_page(&mut core, tab, page);
            }
            let tree = build(&core).unwrap();
            let content = tree.find(&format!("settings:content:{}", if page.is_empty() { tab } else { page })).unwrap();
            let rows = content.children.iter().filter(|node| !node.id.starts_with(LINK_PREFIX)).count();
            assert!(rows <= max_rows, "{tab}/{page} has {rows} visible controls");
            for entry in entries.split_whitespace() {
                let (legacy, node) = entry.split_once('=').unwrap_or((entry, entry));
                assert!(covered.insert(if legacy == "linkedImages" { node } else { legacy }));
                if legacy == "autoOptimizeImages" && !cfg!(feature = "cpu-export") {
                    continue;
                }
                let id = if node.starts_with("settings:") || node.starts_with("group:") {
                    node.to_owned()
                } else {
                    format!("setting:{node}")
                };
                assert!(content.find(&id).is_some(), "{tab}/{page} missing {legacy} ({id})");
            }
            ids(content, &mut all);
        }
        for key in removed.split_whitespace().chain(previous_extras) {
            assert!(covered.insert(key));
            let id = if key.starts_with("settings:") { key.to_owned() } else { format!("setting:{key}") };
            assert!(!all.contains(&id), "removed control {key} still appears");
        }
        let stored_only = [
            "syncConnection", "syncRelayUrl", "keepDefault", "onlineSavingMigrated",
            "autoOptimizeMaxSize", "autoOptimizeFormat", "autoOptimizeJpgQuality", "autoOptimizeRules",
        ];
        for spec in settings::specs().iter().filter(|spec| spec.group != "Internal" && !spec.label.is_empty()) {
            assert!(covered.contains(spec.key) || stored_only.contains(&spec.key), "unclassified {}", spec.key);
        }
        assert_eq!(core.settings.to_json(), before);
    }

    #[test]
    fn merged_controls_preserve_legacy_values_and_save_existing_keys() {
        use settings::Value::{Bool, Int, Text};
        let text = |s: &str| Text(s.into());
        let cases = [
            ("autosave", "0", vec![("periodicSave", Bool(true)), ("periodicSaveMinutes", Int(13))], "13",
                Value::Text("5".into()), vec![("periodicSave", Bool(true)), ("periodicSaveMinutes", Int(5))], "5"),
            ("recentBoards", "5", vec![("showRecentOnStart", Bool(true)), ("recentFilesCount", Int(7))], "7",
                Value::Text("0".into()), vec![("showRecentOnStart", Bool(false)), ("recentFilesCount", Int(0))], "0"),
            ("hideBars", "false", vec![("titleBarVisibility", text("hover")), ("uiPinned", Bool(false))], "true",
                Value::Bool(false), vec![("titleBarVisibility", text("hover")), ("uiPinned", Bool(true))], "false"),
            ("arrangeNewImages", "optimal", vec![("packNewImages", Bool(true)), ("packNewBy", text("path"))], "path",
                Value::Text("order".into()), vec![("packNewImages", Bool(true)), ("packNewBy", text("order"))], "order"),
            ("groups", "add", vec![("dragIntoGroups", Bool(false)), ("dragOutOfGroups", Bool(true))], "remove",
                Value::Text("both".into()), vec![("dragIntoGroups", Bool(true)), ("dragOutOfGroups", Bool(true))], "both"),
            ("purFiles", "false", vec![("associatePurFiles", Bool(true)), ("explorerPurThumbnails", Bool(false))], "true",
                Value::Bool(false), vec![("associatePurFiles", Bool(false)), ("explorerPurThumbnails", Bool(false))], "false"),
            ("defaultWindowMode", "false", vec![("defaultWindowMode", text("overlay"))], "false",
                Value::Bool(true), vec![("defaultWindowMode", text("alwaysOnTop"))], "true"),
            ("defaultImageSampling", "false", vec![("defaultImageSampling", text("nearest"))], "true",
                Value::Bool(false), vec![("defaultImageSampling", text("bilinear"))], "false"),
        ];
        for (key, default, legacy, shown, input, expected, updated) in cases {
            let (mut core, _, _) = setup();
            core.caps = crate::Capabilities::all();
            let merge = Merge::find(key).unwrap();
            let visible_value = |core: &Core| match merge.node(core, key).widget {
                Widget::Select { value, options, .. } => {
                    assert!(options.iter().any(|option| option.value == value), "{key}: {value}");
                    value
                }
                Widget::Toggle { value, .. } => value.to_string(),
                Widget::Stack { .. } => {
                    let node = merge.node(core, key);
                    let Widget::Toggle { value, .. } = node.children[0].widget else { panic!("{key}") };
                    value.to_string()
                }
                _ => panic!("{key}"),
            };
            assert_eq!(visible_value(&core), default, "{key}");
            settings::save_keys(&*core.store, &mut core.settings, &legacy).unwrap();
            assert_eq!(visible_value(&core), shown, "{key}");
            for (stored, expected) in legacy {
                assert_eq!(core.settings.get(stored), Some(&expected));
            }
            let effects = handle(&mut core, &format!("setting:{key}"), input);
            assert!(effects.contains(&Effect::SettingsChanged), "{key}: {effects:?}");
            let bytes = core.store.read("settings.json").unwrap();
            let stored = settings::Settings::from_json(std::str::from_utf8(&bytes).unwrap());
            for (key, value) in expected {
                assert_eq!(stored.get(key), Some(&value), "{key}");
            }
            core.settings = stored;
            assert_eq!(visible_value(&core), updated, "{key}");
        }
    }

    #[test]
    fn hide_bars_round_trips_to_shipped_defaults() {
        use settings::Value::{Bool, Text};

        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        core.dialog = Some(Panel::Settings);
        handle(&mut core, "settings:nav", Value::Text("look".into()));

        let id = "setting:hideBars";
        let assert_value = |core: &Core, expected| {
            let tree = build(core).unwrap();
            assert!(matches!(tree.find(id).unwrap().widget, Widget::Toggle { value, .. } if value == expected));
        };
        let defaults = core.settings.to_json();
        assert_value(&core, false);

        for (on, title_bar) in [(true, "cursorMove"), (false, "hover")] {
            assert!(handle(&mut core, id, Value::Bool(on)).contains(&Effect::SettingsChanged));
            let bytes = core.store.read("settings.json").unwrap();
            core.settings = settings::Settings::from_json(std::str::from_utf8(&bytes).unwrap());
            handle(&mut core, "settings:nav", Value::Text("look".into()));
            assert_eq!(core.settings.get("titleBarVisibility"), Some(&Text(title_bar.into())));
            assert_eq!(core.settings.get("uiPinned"), Some(&Bool(!on)));
            assert_value(&core, on);
        }
        assert_eq!(core.settings.to_json(), defaults);
    }

    #[test]
    fn merged_setting_retries_without_partial_changes() {
        let (mut core, store, _) = setup();
        core.caps = crate::Capabilities::all();
        let initial = core.store.read("settings.json");
        store.fail.set(true);
        let select = |core: &mut Core| handle(core, "setting:autosave", Value::Text("5".into()));
        assert!(matches!(select(&mut core).as_slice(), [Effect::Error(_)]));
        assert_eq!(core.settings.get("periodicSave"), Some(&settings::Value::Bool(false)));
        assert_eq!(core.settings.get("periodicSaveMinutes"), Some(&settings::Value::Int(10)));
        assert_eq!(core.store.read("settings.json"), initial);

        store.fail.set(false);
        assert!(select(&mut core).contains(&Effect::SettingsChanged));
        let bytes = core.store.read("settings.json").unwrap();
        let stored = settings::Settings::from_json(std::str::from_utf8(&bytes).unwrap());
        assert_eq!(stored.get("periodicSave"), Some(&settings::Value::Bool(true)));
        assert_eq!(stored.get("periodicSaveMinutes"), Some(&settings::Value::Int(5)));
    }

    #[test]
    fn pen_row_uses_the_saved_colour_and_width() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        let read = |core: &mut Core| {
            handle(core, "settings:nav", Value::Text("canvas".into()));
            let tree = build(core).unwrap();
            let row = tree.find("settings:row:pen").unwrap();
            let Widget::Colors { value: colour, compact: true, .. } = &row.find("setting:penColor").unwrap().widget else { panic!() };
            let Widget::Field { value: width, .. } = &row.find("setting:penWidth").unwrap().widget else { panic!() };
            (colour.clone(), width.clone())
        };
        assert_eq!(read(&mut core), (theme::ACCENT_DEFAULT_HEX.into(), "3".into()));
        core.settings = settings::Settings::from_json(r##"{"penColor":"#123456","penWidth":9}"##);
        assert_eq!(read(&mut core), ("#123456".into(), "9".into()));
        handle(&mut core, "setting:penColor:hex", Value::Text("#654321".into()));
        handle(&mut core, "setting:penWidth", Value::Text("4".into()));
        let bytes = core.store.read("settings.json").unwrap();
        core.settings = settings::Settings::from_json(std::str::from_utf8(&bytes).unwrap());
        assert_eq!(read(&mut core), ("#654321".into(), "4".into()));
    }

    #[cfg(feature = "cpu-export")]
    #[test]
    fn optimization_shows_only_the_import_toggle() {
        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        core.dialog = Some(Panel::Settings);
        for enabled in [false, true] {
            core.settings.set("autoOptimizeImages", settings::Value::Bool(enabled)).unwrap();
            let ids = page_ids(&mut core, "images");
            assert!(ids.contains(&"setting:autoOptimizeImages".to_owned()));
            for hidden in ["setting:autoOptimizeMaxSize", "setting:autoOptimizeFormat",
                "setting:autoOptimizeJpgQuality", "setting:autoOptimizeRules", "group:OptimizeRules"] {
                assert!(!ids.contains(&hidden.to_owned()), "unexpected {hidden}");
            }
        }
    }

    #[cfg(not(feature = "cpu-export"))]
    #[test]
    fn auto_optimize_hidden_without_cpu_export() {
        for caps in [crate::Capabilities::web_editor(), crate::Capabilities::all()] {
            let (mut core, _, _) = setup();
            core.caps = caps;
            core.settings.set("autoOptimizeImages", settings::Value::Bool(true)).unwrap();
            core.dialog = Some(Panel::Settings);
            let ids = page_ids(&mut core, "images");
            assert!(build(&core).unwrap().find("group:OptimizeRules").is_none());
            for hidden in [
                "settings:optrule:add",
                "setting:autoOptimizeImages",
                "setting:autoOptimizeMaxSize",
                "setting:autoOptimizeFormat",
                "setting:autoOptimizeJpgQuality",
                "setting:autoOptimizeRules",
            ] {
                assert!(!ids.contains(&hidden.to_string()), "unexpected {hidden}");
            }
            assert!(handle(&mut core, "settings:optrule:add", Value::Click).is_empty());
            assert!(crate::optimize_rules::load(&core).is_empty());
        }
    }

    #[test]
    fn web_keeps_five_tabs_and_hides_desktop_rows_and_empty_pages() {
        let (mut core, _, _) = setup();
        core.set_capabilities(crate::Capabilities::web_editor());
        core.dialog = Some(Panel::Settings);
        let tree = build(&core).unwrap();
        let Widget::Tabs { options, .. } = &tree.find("settings:nav").unwrap().widget else { panic!() };
        assert!(options.iter().map(|o| o.value.as_str()).eq(["general", "look", "canvas", "images", "account"]));
        for id in ["settings:row:libraryFolder", "setting:autoOpenLastScene", "setting:autosave",
            "setting:recentBoards", "settings:page:updates", "settings:page:windows"]
        {
            assert!(tree.find(id).is_none(), "{id}");
        }
        assert!(handle(&mut core, "settings:page:windows", Value::Click).is_empty());

        open_page(&mut core, "general", "storage");
        let tree = build(&core).unwrap();
        assert!(tree.find("setting:undoHistorySize").is_some());
        assert!(tree.find("setting:tempFolder").is_none());
        assert!(tree.find("setting:unsavedSceneBehavior").is_none());

        let look = page_ids(&mut core, "look");
        for id in ["setting:appOpacity", "setting:hideBars", "setting:windowStyle"] {
            assert!(!look.iter().any(|node| node == id), "{id}");
        }
        open_page(&mut core, "images", "display");
        let tree = build(&core).unwrap();
        assert!(tree.find("setting:useScreenColorProfile").is_none());
        assert!(tree.find("setting:slideshowOrder").is_some());

        open_page(&mut core, "account", "backup");
        let tree = build(&core).unwrap();
        assert!(tree.find("settings:export").is_none());
        assert!(tree.find("settings:import").is_none());
        assert!(tree.find("settings:restore-defaults").is_some());

        let state = core.ui_state(false, false);
        core.dispatch(crate::Event::UiKey {
            panel: Panel::Settings, id: "settings".into(), chord: crate::keys::parse("escape").unwrap(), text: String::new(),
        }, &state);
        assert!(build(&core).unwrap().find("settings:content:account").is_some());
    }

    #[test]
    fn settings_json_export_import_and_restore_round_trip() {
        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        core.dialog = Some(Panel::Settings);
        handle(&mut core, "setting:undoHistorySize", Value::Text("500".into()));
        handle(&mut core, "setting:periodicSave", Value::Bool(false));
        handle(&mut core, "setting:displayName", Value::Text("Mia".into()));
        let effects = handle(&mut core, "settings:export", Value::Click);
        let [Effect::SaveFile { name, bytes }] = effects.as_slice() else { panic!("{effects:?}") };
        assert_eq!(name, "miref-settings.json");
        let json = bytes.clone();

        // Restore asks first, then resets everything except the profile.
        assert!(build(&core).unwrap().find("settings:restore-confirm").is_none());
        handle(&mut core, "settings:restore-defaults", Value::Click);
        assert!(build(&core).unwrap().find("settings:restore-confirm").is_some());
        handle(&mut core, "settings:restore-confirm:cancel", Value::Click);
        assert!(build(&core).unwrap().find("settings:restore-confirm").is_none());
        assert_eq!(core.settings.get("undoHistorySize"), Some(&settings::Value::Int(500)), "cancel changes nothing");
        handle(&mut core, "settings:restore-defaults", Value::Click);
        handle(&mut core, "settings:restore-confirm:yes", Value::Click);
        assert_eq!(core.settings.get("undoHistorySize"), Some(&settings::Value::Int(200)));
        assert_eq!(core.settings.get("periodicSave"), settings::Settings::new().get("periodicSave"));
        assert_eq!(core.settings.get("displayName"), Some(&settings::Value::Text("Mia".into())), "profile kept");

        // Importing the export brings the values back; garbage and unknown keys are refused or skipped.
        let effects = import_file(&mut core, json);
        assert!(effects.iter().any(|e| matches!(e, Effect::Notice(_))), "{effects:?}");
        assert_eq!(core.settings.get("undoHistorySize"), Some(&settings::Value::Int(500)));
        assert_eq!(core.settings.get("periodicSave"), Some(&settings::Value::Bool(false)));
        assert!(matches!(import_file(&mut core, b"not json".to_vec()).as_slice(), [Effect::Error(_)]));
        import_file(&mut core, br#"{"nope": 1, "undoHistorySize": "x"}"#.to_vec());
        assert_eq!(core.settings.get("undoHistorySize"), Some(&settings::Value::Int(500)), "invalid value keeps the old one");
        assert!(matches!(
            handle(&mut core, "settings:import", Value::Click).as_slice(),
            [Effect::PickFile { purpose, .. }] if purpose == "import-settings"
        ));
    }

    #[test]
    fn colours_has_one_compact_row_per_role() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        open_page(&mut core, "look", "colours");
        let tree = core.panel(Panel::Settings).unwrap();
        assert!(tree.find("settings:desc:appearance").is_none());
        let colours = tree.find("group:Colours").unwrap();
        assert_eq!(colours.children.len(), theme::ROLES.len() + 1);
        for role in theme::ROLES {
            let row = colours.children.iter().find(|row| row.id == format!("settings:role:{role}")).unwrap();
            assert!(matches!(row.widget, Widget::Colors { compact: true, hex_input: true, .. }));
            assert!(row.children.is_empty());
        }
    }

    #[test]
    fn preset_choice_and_role_colours_apply_through_the_dialog() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        open_page(&mut core, "look", "colours");
        let effects = handle(&mut core, "setting:themePreset", Value::Text("glass".into()));
        assert!(effects.contains(&Effect::View));
        assert_eq!(core.settings.get("appOpacity"), Some(&settings::Value::Int(80)), "Glass applies its opacity");
        handle(&mut core, "settings:role:primary:hex", Value::Text("#102030".into()));
        assert_eq!(core.settings.get("accentColor"), Some(&settings::Value::Text("#102030".into())));
        let tree = build(&core).unwrap();
        let Widget::Colors { value, .. } = &tree.find("settings:role:primary").unwrap().widget else { panic!() };
        assert_eq!(value, "#102030");
        assert!(matches!(&tree.find("settings:roles:reset").unwrap().widget, Widget::ActionButton { disabled: false, .. }));
        handle(&mut core, "settings:role:text:hex", Value::Text("zz".into()));
        let tree = build(&core).unwrap();
        assert!(matches!(&tree.find("settings:role:text").unwrap().widget, Widget::Colors { error, .. } if !error.is_empty()));
        handle(&mut core, "settings:roles:reset", Value::Click);
        assert_eq!(core.settings.get("accentColor"), Some(&settings::Value::Text("#8fb8ff".into())));
        assert!(matches!(&build(&core).unwrap().find("settings:roles:reset").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }));
    }

    #[test]
    fn desktop_settings_emit_their_shell_effects() {
        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        core.dialog = Some(Panel::Settings);
        let effects = handle(&mut core, "setting:cpuAllocationPct", Value::Text("40".into()));
        assert!(effects.iter().any(|e| matches!(e, Effect::ConfigurePerf { cpu_pct: 40, .. })), "{effects:?}");
        let effects = handle(&mut core, "setting:purFiles", Value::Bool(true));
        assert!(effects.contains(&Effect::SyncPurAssoc { file_assoc: true, thumbnails: true }), "{effects:?}");
    }

    #[test]
    fn restore_and_import_emit_sync_pur_assoc_even_when_matching_defaults() {
        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        // Fresh core already has defaults: associatePurFiles = false, explorerPurThumbnails = true.
        // Restoring defaults must still emit one SyncPurAssoc so Windows reconciles the registry.
        let reset = restore_defaults(&mut core);
        let syncs: Vec<_> = reset.iter().filter(|e| matches!(e, Effect::SyncPurAssoc { .. })).collect();
        assert_eq!(syncs, vec![&Effect::SyncPurAssoc { file_assoc: false, thumbnails: true }]);

        // Importing `explorerPurThumbnails: true` (matching in-memory default) must still emit SyncPurAssoc.
        let import_same = import_file(&mut core, br#"{"explorerPurThumbnails": true}"#.to_vec());
        let syncs: Vec<_> = import_same.iter().filter(|e| matches!(e, Effect::SyncPurAssoc { .. })).collect();
        assert_eq!(syncs, vec![&Effect::SyncPurAssoc { file_assoc: false, thumbnails: true }]);

        // Importing both keys emits exactly one SyncPurAssoc with both final values.
        let import_both = import_file(
            &mut core,
            br#"{"associatePurFiles": true, "explorerPurThumbnails": false}"#.to_vec(),
        );
        let syncs: Vec<_> = import_both.iter().filter(|e| matches!(e, Effect::SyncPurAssoc { .. })).collect();
        assert_eq!(syncs, vec![&Effect::SyncPurAssoc { file_assoc: true, thumbnails: false }]);

        // Importing unrelated keys only does not touch .pur associations.
        let import_other = import_file(&mut core, br#"{"undoHistorySize": 300}"#.to_vec());
        assert!(!import_other.iter().any(|e| matches!(e, Effect::SyncPurAssoc { .. })), "{import_other:?}");

        // Web (caps.library == false) never emits SyncPurAssoc on reset or import.
        core.caps.library = false;
        assert!(!restore_defaults(&mut core).iter().any(|e| matches!(e, Effect::SyncPurAssoc { .. })));
        assert!(!import_file(&mut core, br#"{"explorerPurThumbnails": true}"#.to_vec())
            .iter()
            .any(|e| matches!(e, Effect::SyncPurAssoc { .. })));
    }

    #[test]
    fn settings_shows_the_recovery_code_only_while_the_key_is_here() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        core.settings.ui_section = Some("system".into());
        core.auth.user = Some(crate::auth::User { email: "me@example.com".into(), ..Default::default() });
        assert!(build(&core).unwrap().find("settings:recovery:show").is_none(), "no key, nothing to show");

        core.auth.account_key = Some(crate::auth::AccountKey { key: [4; 32], key_gen: 1 });
        assert!(build(&core).unwrap().find("settings:recovery:show").is_some());
        handle(&mut core, "settings:recovery:show", Value::Click);
        assert_eq!(core.panel(Panel::Devices).unwrap().id, "devices:recovery");
    }

    #[test]
    fn default_storage_setting_visible_on_native_and_hidden_on_web() {
        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        core.dialog = Some(Panel::Settings);
        let native_ids = page_ids(&mut core, "images");
        let key = crate::linked_images::SETTING_KEY;
        assert!(native_ids.contains(&format!("setting:{key}")));
        assert!(native_ids.contains(&format!("settings:desc:{key}")));

        core.caps = crate::Capabilities::web_editor();
        let web_ids = page_ids(&mut core, "images");
        assert!(!web_ids.contains(&format!("setting:{key}")));
        assert!(handle(&mut core, &format!("setting:{key}"), Value::Text("link".into())).is_empty());
        assert_eq!(crate::linked_images::default_storage(&core), crate::linked_images::Storage::Embed);
    }
}
