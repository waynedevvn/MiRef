//! The Settings dialog (`03-settings`), with category tabs and Advanced preferences.
use crate::color::PickerAction;
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::panels::selection::PALETTE;
use crate::settings::{self, Kind};
use crate::theme;
use crate::ui::{ButtonKind, Choice, Node, Panel, TabStyle, Tone, Value, Widget};
use crate::{Core, Effect};
use std::borrow::Cow;

/// Visible label for the custom accent colour picker trigger in Settings > Canvas.
pub const ACCENT_CUSTOM_LABEL: &str = tr_key("Custom");

/// Draft key marking the open "Restore all defaults" confirmation.
const RESTORE_KEY: &str = ":restore-confirm";

/// PureRef's seven Settings pages: (id, title, icon), in sidebar order. `settings::PAGES` holds the titles.
const SECTIONS: [(&str, &str, &str); 7] = [
    ("performance", "Performance", "sliders.svg"),
    ("appearance", "Appearance", "tool-select.svg"),
    ("saving", "Saving", "settings.svg"),
    ("window", "Window", "settings.svg"),
    ("images", "Images", "tool-draw.svg"),
    ("shortcuts", "Shortcuts", "settings.svg"),
    ("system", "System", "profile.svg"),
];

/// Page shown when none was chosen yet.
const DEFAULT_PAGE: &str = "appearance";

/// Map a stored or requested page id (including the pre-v2 tab ids) to one of the seven pages.
fn canonical_page(id: &str) -> &'static str {
    match id {
        "canvas" => "appearance",
        "navigation" => "shortcuts",
        "drawing" => "images",
        "profile" | "advanced" => "system",
        other => SECTIONS.iter().find(|(key, _, _)| *key == other).map_or(DEFAULT_PAGE, |(key, _, _)| key),
    }
}

/// Whether a settings row places its control on its own line below the label and description
/// because the control (multiple buttons or a wide select) would squeeze the label column below 240 px.
pub fn control_on_own_line(key: &str) -> bool {
    matches!(key, "libraryFolder" | "navPreset")
}

fn description_for(key: &str) -> Option<Cow<'static, str>> {
    match key {
        "showComments" => Some(tr("Show highlighted feedback around references.")),
        "snap" => Some(tr("Place objects on a consistent rhythm.")),
        "smartGuides" => Some(tr("Align moving items to nearby edges and centres.")),
        "canvasFlipX" => Some(tr("Mirror the whole canvas view without changing your images.")),
        "canvasGray" => Some(tr("Compare values without the distraction of color.")),
        "viewFilter" => Some(tr("Apply a view-only colour or value check to the whole canvas.")),
        "canvasLocked" => Some(tr("Keep this view while reviewing your board.")),
        "uiPinned" => Some(tr("Keep toolbars, title bar, and panels visible instead of auto-hiding.")),
        "dragIntoGroups" => Some(tr("Dropping a loose item onto a group's frame adds it to that group.")),
        "dragOutOfGroups" => Some(tr("Dragging a member so its centre leaves the group's frame removes it from the group.")),
        "autoOptimizeImages" => Some(tr("Imported images are resized or converted when they are added. The original file is not kept in the board.")),
        "minimap" => Some(tr("Show a bird's-eye navigator in the corner of large boards.")),
        "autoplayMedia" => Some(tr("Automatically play GIFs and videos when visible.")),
        "selectAllOnEdit" => Some(tr("Start with the whole note selected.")),
        "textureBudget" => Some(tr("GPU texture budget for large boards.")),
        "syncConnection" => Some(tr("Use your local network only, or connect across networks via a relay.")),
        "keepDefault" => Some(tr("Whether newly shared boards with a guest link are kept online automatically.")),
        "syncRelayUrl" => Some(tr("Custom relay server for Internet mode. Leave blank to use n0 public relays.")),
        _ => None,
    }
}

fn memory_options(current: &str) -> Vec<Choice> {
    let presets: [(&str, Cow<'static, str>); 5] = [
        ("64", tr("Light (64 MiB)")),
        ("96", tr("Balanced (96 MiB)")),
        ("192", tr("Large boards (192 MiB)")),
        ("256", tr("Default (256 MiB)")),
        ("384", tr("Maximum (384 MiB)")),
    ];
    let mut out: Vec<Choice> = presets
        .iter()
        .map(|(value, label)| Choice {
            value: (*value).into(),
            label: label.clone().into_owned(),
            icon: None,
        })
        .collect();
    if !presets.iter().any(|(v, _)| *v == current)
        && let Ok(n) = current.parse::<i64>()
    {
        let n_str = n.to_string();
        out.push(Choice {
            value: current.into(),
            label: trf("Custom ({n} MiB)", &[("n", &n_str)]),
            icon: None,
        });
    }
    out
}

fn setting_node(core: &Core, spec: &settings::Spec) -> Node {
    let value = core
        .setting_drafts
        .get(spec.key)
        .cloned()
        .unwrap_or_else(|| display_value(core, spec.key));
    let error = core
        .setting_errors
        .get(spec.key)
        .cloned()
        .unwrap_or_default();
    let label = if spec.key == "keepDefault" {
        tr("Keep shared boards online").into_owned()
    } else {
        tr_str(spec.label).into_owned()
    };
    let widget = match &spec.kind {
        Kind::Bool => Widget::Toggle {
            label,
            value: matches!(core.settings.get(spec.key), Some(settings::Value::Bool(true))),
            disabled: false,
        },
        Kind::Choice(options) => {
            let choices: Vec<Choice> = if spec.key == "keepDefault" {
                vec![
                    Choice { value: "ask".into(), label: tr("Ask").into_owned(), icon: None },
                    Choice { value: "always".into(), label: tr("Always").into_owned(), icon: None },
                    Choice { value: "never".into(), label: tr("Never").into_owned(), icon: None },
                ]
            } else {
                options
                    .iter()
                    .map(|(option_value, label)| Choice {
                        value: (*option_value).into(),
                        label: tr_str(label).into_owned(),
                        icon: None,
                    })
                    .collect()
            };
            if spec.key == "theme" {
                Widget::Segmented { label, options: choices, value, show_label: true }
            } else {
                Widget::Select { label, options: choices, value }
            }
        }
        Kind::Int { .. } if spec.key == "textureBudget" => {
            let options = memory_options(&value);
            Widget::Select { label, options, value }
        }
        Kind::Int { .. } => Widget::Field {
            label,
            value,
            placeholder: String::new(),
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
                label,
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
                "syncRelayUrl" => tr("n0 public relays, or https://relay…").into_owned(),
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
        "textureBudget" => Node::with(
            "settings:row:textureBudget",
            Widget::Stack { gap: theme::SPACE_6 },
            vec![
                control,
                Node::leaf(
                    "settings:desc:textureBudget",
                    Widget::Text {
                        text: description_for("textureBudget").unwrap_or_default().into_owned(),
                        tone: Tone::Muted,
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
        "viewFilter" => {
            let mut rows = vec![control];
            if let Some(desc) = description_for("viewFilter") {
                rows.push(Node::leaf(
                    "settings:desc:viewFilter",
                    Widget::Text { text: desc.into_owned(), tone: Tone::Muted },
                ));
            }
            match core.view_filter() {
                crate::modes::ViewFilter::Contrast => {
                    let pct = core.view_contrast();
                    rows.push(Node::leaf(
                        "setting:viewContrast",
                        Widget::Slider {
                            label: tr("Contrast").into_owned(),
                            value: pct as f32,
                            min: 0.,
                            max: 200.,
                            display: format!("{pct}%"),
                            disabled: false,
                        },
                    ));
                }
                crate::modes::ViewFilter::LineArt => {
                    let thresh = core.view_line_threshold();
                    rows.push(Node::leaf(
                        "setting:viewLineThreshold",
                        Widget::Slider {
                            label: tr("Threshold").into_owned(),
                            value: thresh as f32,
                            min: 0.,
                            max: 255.,
                            display: format!("{thresh}"),
                            disabled: false,
                        },
                    ));
                }
                _ => {}
            }
            Node::with("settings:row:viewFilter", Widget::Stack { gap: theme::SPACE_6 }, rows)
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
        // Stored by their own editors (Shortcuts dialog, colour roles), never as a plain row.
        "mouseBindings" | "globalShortcuts" | "themeOverrides" => false,
        "showComments" => caps.comments,
        "uiPinned" => core.can_auto_hide_chrome(),
        "libraryFolder" => caps.library,
        "syncConnection" | "syncRelayUrl" => caps.lan,
        "autoOptimizeMaxSize" | "autoOptimizeFormat" | "autoOptimizeJpgQuality" => {
            crate::export::setting_bool(core, "autoOptimizeImages", false)
        }
        "keepDefault" => caps.share_manage && crate::keep::keeper_available(core),
        "notifyUpdates" | "notifyNews" | "includeBetaUpdates" => caps.updates,
        // Desktop file, cache and window-chrome settings.
        "performanceMode" | "cpuAllocationPct" | "tempFolder" | "generateSceneThumbnails" | "useScreenColorProfile"
        | "periodicSave" | "periodicSaveMinutes" | "unsavedSceneBehavior" | "autoOpenLastScene" | "recentFilesCount"
        | "showRecentOnStart" | "doubleClickEmptyToOpen" | "associatePurFiles" | "explorerPurThumbnails" => caps.library,
        "titleBarVisibility" | "windowStyle" | "defaultWindowMode" | "focusOnDrop"
        | "lockWindowMaximized" | "maximizeOverTaskbar" | "doubleClickTitleMaximize" | "disableClickThroughOnActivate"
        | "resizeBorderWidth" | "moveWindowThreshold" | "openFilesIn" | "trackpadGestures" | "overlayPerImageWindow" => {
            caps.windows
        }
        // Canvas editing defaults.
        "alignmentPadding" | "gizmoEnabled" | "gizmoHandleSize" | "gizmoFadeInactive" | "imageBorders"
        | "bringSelectedToFront" | "selectNewImages" | "packNewImages" | "packNewBy" | "autoParentPastedNotes"
        | "dragIntoGroups" | "dragOutOfGroups" | "groupsLockedByDefault" | "penColor" | "penWidth" | "selectAllOnEdit" => {
            caps.edit
        }
        _ => true,
    }
}

fn section_group(core: &Core, id: &str, title: &str, subtitle: Cow<'static, str>, footer_hint: Option<Cow<'static, str>>) -> Option<Node> {
    let mut children = vec![Node::leaf(
        format!("settings:desc:{id}"),
        Widget::Text { text: subtitle.into_owned(), tone: Tone::Muted },
    )];
    let before = children.len();
    for spec in settings::specs() {
        if spec.group == title && setting_visible(core, spec.key) {
            children.push(setting_node(core, spec));
        }
    }
    if children.len() == before {
        return None;
    }
    if let Some(hint) = footer_hint {
        children.push(Node::leaf(
            format!("settings:hint:{id}"),
            Widget::Text { text: hint.into_owned(), tone: Tone::Muted },
        ));
    }
    Some(Node::with(format!("group:{title}"), Widget::Group { title: tr_str(title).into_owned() }, children))
}

fn maintenance_group(core: &Core) -> Node {
    let mut rows = vec![Node::with(
        "settings:row:releaseCache",
        Widget::Stack { gap: theme::SPACE_6 },
        vec![
            Node::leaf(
                "settings:release-cache:label",
                Widget::Text { text: tr("Release image cache").into_owned(), tone: Tone::Normal },
            ),
            Node::leaf(
                "settings:release-cache:desc",
                Widget::Text {
                    text: tr("Free decoded textures from memory without deleting your files.").into_owned(),
                    tone: Tone::Muted,
                },
            ),
            Node::leaf(
                "settings:release-cache",
                Widget::ActionButton {
                    label: tr("Release image cache").into_owned(),
                    icon: None,
                    shortcut: None,
                    kind: ButtonKind::Surface,
                    disabled: false,
                },
            ),
        ],
    )];
    if core.caps.library {
        rows.push(Node::with(
            "settings:row:cleanMedia",
            Widget::Stack { gap: theme::SPACE_6 },
            vec![
                Node::leaf(
                    "settings:clean-media:label",
                    Widget::Text { text: tr("Clean up unused media").into_owned(), tone: Tone::Normal },
                ),
                Node::leaf(
                    "settings:clean-media:desc",
                    Widget::Text {
                        text: tr("Remove orphaned media files that are no longer on any board.").into_owned(),
                        tone: Tone::Muted,
                    },
                ),
                Node::leaf(
                    "settings:clean-media",
                    Widget::ActionButton {
                        label: tr("Clean up unused media").into_owned(),
                        icon: None,
                        shortcut: None,
                        kind: ButtonKind::Surface,
                        disabled: core.board_id.is_none(),
                    },
                ),
            ],
        ));
    }
    Node::with("group:Maintenance", Widget::Group { title: tr("Maintenance").into_owned() }, rows)
}

/// Whether a settings page has anything to show for the current capabilities.
fn page_has_content(core: &Core, page: &str, title: &str) -> bool {
    let has = |group: &str| settings::specs().iter().any(|s| s.group == group && setting_visible(core, s.key));
    match page {
        "appearance" | "shortcuts" | "system" => true,
        "images" => has(title) || has("Drawing & text"),
        _ => has(title),
    }
}

fn button(id: &str, label: &str, kind: ButtonKind, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton { label: label.to_owned(), icon: None, shortcut: None, kind, disabled })
}

fn text_row(id: &str, text: String, tone: Tone) -> Node {
    Node::leaf(id, Widget::Text { text, tone })
}

/// Shortcuts page extras: where the key, mouse and global bindings are edited.
fn shortcuts_group(core: &Core) -> Node {
    let mut rows = vec![text_row(
        "settings:shortcuts:desc",
        tr("Edit keyboard, mouse and global shortcuts in the Keyboard shortcuts dialog.").into_owned(),
        Tone::Muted,
    )];
    if core.caps.help_dialogs {
        rows.push(button("settings:open-shortcuts", &tr("Keyboard shortcuts…"), ButtonKind::Surface, false));
    }
    Node::with("group:Shortcuts", Widget::Group { title: tr("Shortcuts").into_owned() }, rows)
}

/// Application colour roles of the active preset (`#121`, `#122`): one colour picker per role.
fn roles_group(core: &Core) -> Node {
    let preset = theme::current_preset(core);
    let roles = theme::roles_for(core, preset);
    let overridden = theme::role_overrides(core, preset);
    let mut rows = vec![text_row(
        "settings:roles:desc",
        trf("Colours of the {preset} preset.", &[("preset", &tr_str(preset.label()))]),
        Tone::Muted,
    )];
    for (role, hex) in roles.iter() {
        rows.push(Node::leaf(
            format!("settings:role:{role}"),
            Widget::Colors {
                label: tr_str(theme::role_label(role)).into_owned(),
                swatches: palette(),
                value: hex.to_owned(),
                clearable: false,
                hex_input: true,
                spectrum: None,
                error: core.setting_errors.get(&format!("role:{role}")).cloned().unwrap_or_default(),
            },
        ));
    }
    rows.push(button("settings:roles:reset", &tr("Reset preset colours"), ButtonKind::Ghost, overridden.is_empty()));
    Node::with("group:Colours", Widget::Group { title: tr("Colours").into_owned() }, rows)
}

/// Settings export / import / restore, settings location and the language template.
fn tools_group(core: &Core) -> Node {
    let mut rows = vec![
        text_row("settings:file:desc", match core.device.settings_path() {
            path if path.is_empty() => tr("Settings are stored in settings.json in the MiRef data folder.").into_owned(),
            path => path,
        }, Tone::Muted),
    ];
    if core.caps.export {
        rows.push(button("settings:export", &tr("Export settings…"), ButtonKind::Surface, false));
        rows.push(button("settings:language-template", &tr("Export language template…"), ButtonKind::Surface, false));
    }
    if core.caps.import {
        rows.push(button("settings:import", &tr("Import settings…"), ButtonKind::Surface, false));
    }
    rows.push(button("settings:restore-defaults", &tr("Restore all defaults…"), ButtonKind::DangerQuiet, false));
    Node::with("group:Tools", Widget::Group { title: tr("Settings file").into_owned() }, rows)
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

/// A translation template: every interface string mapped to itself, for translators.
fn language_template() -> String {
    let keys: std::collections::BTreeMap<String, serde_json::Value> =
        serde_json::from_str(include_str!("../../locales/vi.json")).unwrap_or_default();
    let template: std::collections::BTreeMap<&str, &str> = keys.keys().map(|k| (k.as_str(), k.as_str())).collect();
    serde_json::to_string_pretty(&template).unwrap_or_default()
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

    let active = canonical_page(core.settings.ui_section.as_deref().unwrap_or(DEFAULT_PAGE));
    let nav_options: Vec<Choice> = SECTIONS
        .into_iter()
        .filter(|(value, label, _)| page_has_content(core, value, label))
        .map(|(value, label, icon)| Choice {
            value: value.into(),
            label: tr_str(label).into_owned(),
            icon: Some(icon.into()),
        })
        .collect();

    let mut children = vec![
        Node::leaf(
            "settings:subtitle",
            Widget::Text { text: tr("Your workspace, your way.").into_owned(), tone: Tone::Muted },
        ),
        Node::leaf(
            "settings:nav",
            Widget::Tabs {
                options: nav_options,
                value: active.into(),
                style: TabStyle::Sidebar,
            },
        ),
    ];

    let canvas = || section_group(core, "canvas", "Canvas", tr("A quiet backdrop for your references."), None);
    let view_group = || {
        section_group(
            core,
            "view",
            "View",
            tr("Adjust how the canvas looks without changing your board."),
            None,
        )
    };
    let advanced = || {
        section_group(
            core,
            "advanced",
            "Advanced",
            tr("Memory, storage and network preferences."),
            None,
        )
    };
    // Both notification toggles live together, right after the network preferences; the whole group
    // is absent in builds without software updates.
    let notifications = || {
        section_group(
            core,
            "notifications",
            "Notifications",
            tr("Choose how MiRef tells you about updates and news."),
            None,
        )
    };
    let navigation = || {
        section_group(
            core,
            "navigation",
            "Navigation",
            tr("Keep your hand on your work."),
            Some(tr(
                "Space + drag or middle/right drag to pan. \
                Scroll wheel zooms at the pointer; Shift + scroll pans.",
            )),
        )
    };
    let drawing = || {
        section_group(
            core,
            "drawing",
            "Drawing & text",
            tr("Annotate, sketch and capture your thoughts."),
            Some(if core.platform.uses_ctrl() {
                tr("Double-click a note to edit it on the board. Press Esc to cancel, or Ctrl+Enter to finish.")
            } else {
                tr("Double-click a note to edit it on the board. Press Esc to cancel, or ⌘/Ctrl Enter to finish.")
            }),
        )
    };
    let profile = || {
        let mut group = section_group(
            core,
            "profile",
            "Profile",
            tr("Your name and cursor color appear with comments and live sync."),
            core.caps.export.then(|| {
                tr(
                    "Boards save automatically on this device. \
                    Use File → Save board file to keep a portable copy with its media.",
                )
            }),
        )
        .unwrap_or_else(|| Node::with("group:Profile", Widget::Group { title: tr("Profile").into_owned() }, Vec::new()));
        if core.caps.share_manage || core.auth.user.is_some() {
            let account_row = if let Some(user) = &core.auth.user {
                let desc = if !user.name.trim().is_empty() && !user.name.eq_ignore_ascii_case(&user.email) {
                    format!("{} ({})", user.name.trim(), user.email)
                } else {
                    user.email.clone()
                };
                Node::with(
                    "settings:row:account",
                    Widget::Stack { gap: theme::SPACE_6 },
                    vec![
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
                    ],
                )
            } else {
                let unconfigured = core.auth.configured == Some(false);
                let desc = if unconfigured {
                    tr(crate::auth::UNCONFIGURED_MSG)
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
            };
            let insert_at = group
                .children
                .iter()
                .position(|c| c.id.starts_with("settings:hint:"))
                .unwrap_or(group.children.len());
            group.children.insert(insert_at, account_row);
        }
        group
    };

    match active {
        "performance" => children.extend(section_group(
            core,
            "performance",
            "Performance",
            tr("Memory, caching and undo history."),
            None,
        )),
        "saving" => children.extend(section_group(core, "saving", "Saving", tr("When and how scenes are saved."), None)),
        "window" => children.extend(section_group(core, "window", "Window", tr("Window modes, chrome and gestures."), None)),
        "images" => {
            children.extend(section_group(core, "images", "Images", tr("How images are placed, selected and shown."), None));
            children.extend(drawing());
        }
        "shortcuts" => {
            children.extend(navigation());
            children.push(shortcuts_group(core));
        }
        "system" => {
            children.push(profile());
            children.extend(advanced());
            if core.caps.updates {
                children.extend(notifications());
            }
            children.extend(section_group(core, "system", "System", tr("Updates and file associations."), None));
            children.push(maintenance_group(core));
            children.push(tools_group(core));
        }
        _ => {
            children.extend(canvas());
            children.extend(view_group());
            children.extend(section_group(core, "appearance", "Appearance", tr("Presets, opacity and window chrome."), None));
            children.push(roles_group(core));
        }
    }

    children.push(Node::leaf("settings:footer:divider", Widget::Divider));
    children.push(Node::with(
        "settings:footer",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "settings:foot-note",
                Widget::Text {
                    text: tr("Changes apply immediately and save on this device.").into_owned(),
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
        Widget::Dialog { title: tr("Settings").into_owned() },
        children,
    ))
}

/// Apply a change to one of the Settings dialog nodes.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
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
            "settings:export" if core.caps.export => {
                return vec![Effect::SaveFile { name: "miref-settings.json".into(), bytes: export_json(core).into_bytes() }];
            }
            "settings:language-template" if core.caps.export => {
                return vec![Effect::SaveFile { name: "miref-language-template.json".into(), bytes: language_template().into_bytes() }];
            }
            "settings:import" if core.caps.import => {
                return vec![Effect::PickFile { purpose: "import-settings".into(), extensions: vec!["json".into()] }];
            }
            "settings:open-shortcuts" if core.caps.help_dialogs => {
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
    if let Some(role) = id.strip_prefix("settings:role:")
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
    if id == "settings:nav"
        && let Value::Text(section) = value
    {
        if SECTIONS.iter().any(|(key, _, _)| *key == section)
            || matches!(section.as_str(), "canvas" | "navigation" | "drawing" | "profile" | "advanced")
        {
            core.settings.ui_section = Some(canonical_page(&section).to_owned());
        }
        return vec![Effect::View];
    }
    if id == "settings:use-theme-color" && matches!(value, Value::Click) {
        return handle(core, "setting:canvasBackground", Value::Text(String::new()));
    }
    if id == "settings:release-cache" && matches!(value, Value::Click) {
        return vec![Effect::ReleaseImageCache, Effect::View];
    }
    if id == "settings:clean-media" && matches!(value, Value::Click) {
        if !core.caps.library {
            return Vec::new();
        }
        return crate::library::clean_unused_media(core);
    }
    if id == "settings:sign-out" && matches!(value, Value::Click) {
        if !core.caps.share_manage && core.auth.user.is_none() {
            return Vec::new();
        }
        return crate::auth::sign_out(core);
    }
    if id == "settings:sign-in" && matches!(value, Value::Click) {
        if !core.caps.share_manage {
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
    if !setting_visible(core, key) {
        return Vec::new();
    }
    let Some(spec) = settings::specs().iter().find(|spec| spec.key == key) else {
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

fn invalid(core: &mut Core, key: &str, draft: String, spec: &settings::Spec) -> Vec<Effect> {
    let message = if key == "syncRelayUrl" {
        crate::sync::validate_relay_url(&draft).err().unwrap_or_else(|| error_text(&spec.kind))
    } else {
        error_text(&spec.kind)
    };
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

    #[test]
    fn settings_tabs_and_actions_work() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        let tree = build(&core).unwrap();
        let Widget::Tabs { options: nav_tabs, .. } = &tree.find("settings:nav").unwrap().widget else {
            panic!("expected settings:nav tabs");
        };
        let tab_ids: Vec<&str> = nav_tabs.iter().map(|t| t.value.as_str()).collect();
        assert_eq!(tab_ids, ["performance", "appearance", "saving", "window", "images", "shortcuts", "system"]);
        // No per-tab collapsible Advanced block on any tab.
        for tab in tab_ids {
            handle(&mut core, "settings:nav", Value::Text(tab.into()));
            let t = build(&core).unwrap();
            assert!(t.find("settings:advanced").is_none(), "tab {tab} should not have per-tab advanced");
            assert!(t.find("settings:advanced:toggle").is_none());
        }
        handle(&mut core, "settings:nav", Value::Text("canvas".into()));
        let canvas_tree = build(&core).unwrap();
        assert!(canvas_tree.find("setting:theme").is_some());
        assert!(canvas_tree.find("setting:snap").is_some());
        assert!(canvas_tree.find("setting:viewFilter").is_some());
        assert!(canvas_tree.find("setting:wheel").is_none());
        assert!(canvas_tree.find("settings:use-theme-color").is_some());
        assert!(canvas_tree.find("settings:done").is_some());

        handle(&mut core, "settings:nav", Value::Text("navigation".into()));
        let nav_tree = build(&core).unwrap();
        assert!(nav_tree.find("setting:wheel").is_some());
        assert!(nav_tree.find("setting:theme").is_none());
        assert!(nav_tree.find("setting:snap").is_none());

        handle(&mut core, "settings:nav", Value::Text("drawing".into()));
        let draw_tree = build(&core).unwrap();
        assert!(draw_tree.find("setting:selectAllOnEdit").is_some());

        handle(&mut core, "settings:nav", Value::Text("advanced".into()));
        let adv_tree = build(&core).unwrap();
        assert!(adv_tree.find("settings:release-cache").is_some());
        // Default textureBudget 256 shows as its preset, not Custom.
        let Widget::Select { options, value, .. } = &adv_tree.find("setting:textureBudget").unwrap().widget else {
            panic!("expected textureBudget select");
        };
        assert_eq!(value, "256");
        assert!(options.iter().any(|o| o.value == "256" && !o.label.contains("Custom")));

        // Esc closing Settings clears drafts/errors/section while keeping internal `:` drafts.
        core.setting_drafts.insert(":comments:mode".into(), "board".into());
        handle(&mut core, "setting:displayName", Value::Text("x".repeat(45)));
        assert!(core.setting_errors.contains_key("displayName"));
        let state = core.ui_state(false, false);
        core.dispatch(crate::Event::Key(crate::keys::parse("escape").unwrap()), &state);
        assert!(core.dialog.is_none());
        assert!(core.setting_errors.is_empty());
        assert!(!core.setting_drafts.contains_key("displayName"));
        assert_eq!(core.setting_drafts.get(":comments:mode").map(String::as_str), Some("board"));
        assert!(core.settings.ui_section.is_none());

        // Esc closing Shortcuts clears its filter.
        core.dialog = Some(Panel::Shortcuts);
        crate::panels::shortcuts::handle(&mut core, "shortcuts:filter", Value::Text("zoom".into()));
        let state = core.ui_state(false, false);
        core.dispatch(crate::Event::Key(crate::keys::parse("escape").unwrap()), &state);
        assert!(core.dialog.is_none());
        assert!(core.settings.shortcuts_filter.is_empty());
    }

    #[test]
    fn keep_default_row_offers_ask_always_never() {
        let (mut core, _, _) = setup();
        core.caps.share_manage = true;
        crate::keep::set_keeper(&mut core, Some(format!("{}@https://relay.test", "ab".repeat(32))));
        core.dialog = Some(Panel::Settings);
        handle(&mut core, "settings:nav", Value::Text("advanced".into()));
        let tree = build(&core).unwrap();
        let Widget::Select { label, options, value } = &tree.find("setting:keepDefault").unwrap().widget else {
            panic!("expected keepDefault select");
        };
        assert_eq!(label, "Keep shared boards online");
        assert_eq!(value, "ask");
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Ask", "Always", "Never"]);
        handle(&mut core, "setting:keepDefault", Value::Text("always".into()));
        assert_eq!(core.settings.get("keepDefault"), Some(&settings::Value::Text("always".into())));
    }

    #[test]
    fn row_layout_rule_and_maintenance_group() {
        assert!(control_on_own_line("navPreset"));
        assert!(control_on_own_line("libraryFolder"));
        assert!(!control_on_own_line("theme"));
        assert!(!control_on_own_line("textureBudget"));

        let (mut core, _, _) = setup();
        core.caps.library = true;
        core.dialog = Some(Panel::Settings);
        handle(&mut core, "settings:nav", Value::Text("advanced".into()));
        let tree = build(&core).unwrap();
        // Image memory row no longer crams buttons next to the select.
        let mem_row = tree.find("settings:row:textureBudget").unwrap();
        assert!(mem_row.find("settings:release-cache").is_none());
        assert!(mem_row.find("settings:clean-media").is_none());
        // Maintenance group holds separate rows with one button and one help line each.
        let maint = tree.find("group:Maintenance").unwrap();
        let rel_row = maint.find("settings:row:releaseCache").unwrap();
        assert!(rel_row.find("settings:release-cache:desc").is_some());
        assert!(rel_row.find("settings:release-cache").is_some());
        let clean_row = maint.find("settings:row:cleanMedia").unwrap();
        assert!(clean_row.find("settings:clean-media:desc").is_some());
        assert!(clean_row.find("settings:clean-media").is_some());
    }

    #[test]
    fn notifications_group_follows_the_update_capability() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        handle(&mut core, "settings:nav", Value::Text("advanced".into()));
        let group = build(&core).unwrap().find("group:Notifications").unwrap().clone();
        assert!(matches!(
            &group.find("setting:notifyUpdates").unwrap().widget,
            Widget::Toggle { value: true, .. }
        ));
        assert!(matches!(
            &group.find("setting:notifyNews").unwrap().widget,
            Widget::Toggle { value: true, .. }
        ));

        // The toggle redraws with the stored value; the CheckNotices effect is covered in notice.rs.
        core.dispatch(
            crate::Event::Set("notifyNews".into(), crate::settings::Value::Bool(false)),
            &Default::default(),
        );
        assert!(matches!(
            &build(&core).unwrap().find("setting:notifyNews").unwrap().widget,
            Widget::Toggle { value: false, .. }
        ));

        // A build without software updates has no notification toggles at all.
        let (mut viewer, _, _) = setup();
        viewer.set_capabilities(crate::Capabilities::viewer());
        viewer.dialog = Some(Panel::Settings);
        handle(&mut viewer, "settings:nav", Value::Text("advanced".into()));
        assert!(build(&viewer).unwrap().find("group:Notifications").is_none());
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
    fn every_page_setting_renders_on_its_page_for_the_desktop_caps() {
        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        core.dialog = Some(Panel::Settings);
        let mut all = Vec::new();
        for (page, title, _) in SECTIONS {
            let page_ids = page_ids(&mut core, page);
            for spec in settings::specs().iter().filter(|s| s.group == title) {
                if spec.key.starts_with("autoOptimize") && spec.key != "autoOptimizeImages" {
                    continue; // only shown while the toggle is on (own test below)
                }
                if matches!(spec.key, "mouseBindings" | "globalShortcuts" | "themeOverrides") {
                    assert!(!page_ids.contains(&format!("setting:{}", spec.key)));
                } else {
                    assert!(page_ids.contains(&format!("setting:{}", spec.key)), "{page}: missing {}", spec.key);
                }
            }
            all.extend(page_ids);
        }
        // The 17 colour roles live on Appearance.
        for role in theme::ROLES {
            assert!(all.contains(&format!("settings:role:{role}")), "missing role {role}");
        }
    }

    #[test]
    fn auto_optimize_sub_settings_show_only_while_the_toggle_is_on() {
        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        core.dialog = Some(Panel::Settings);
        let subs = ["setting:autoOptimizeMaxSize", "setting:autoOptimizeFormat", "setting:autoOptimizeJpgQuality"];
        let off = page_ids(&mut core, "images");
        assert!(off.contains(&"setting:autoOptimizeImages".to_string()));
        assert!(off.contains(&"settings:desc:autoOptimizeImages".to_string()), "warning under the toggle");
        assert!(subs.iter().all(|id| !off.contains(&id.to_string())));
        core.settings.set("autoOptimizeImages", settings::Value::Bool(true)).unwrap();
        let on = page_ids(&mut core, "images");
        assert!(subs.iter().all(|id| on.contains(&id.to_string())));
    }

    #[test]
    fn pages_follow_the_capability_set() {
        let (mut core, _, _) = setup();
        core.set_capabilities(crate::Capabilities::viewer());
        core.dialog = Some(Panel::Settings);
        let tree = build(&core).unwrap();
        let Widget::Tabs { options, .. } = &tree.find("settings:nav").unwrap().widget else { panic!() };
        let pages: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
        assert!(!pages.contains(&"saving"), "desktop-only saving page is hidden: {pages:?}");
        assert!(pages.contains(&"appearance") && pages.contains(&"system"));
        let appearance = page_ids(&mut core, "appearance");
        assert!(!appearance.contains(&"setting:titleBarVisibility".to_owned()), "window chrome is desktop only");
        assert!(appearance.contains(&"setting:themePreset".to_owned()));
        let system = page_ids(&mut core, "system");
        assert!(!system.contains(&"settings:export".to_owned()) && !system.contains(&"settings:import".to_owned()));
        assert!(system.contains(&"settings:restore-defaults".to_owned()));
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
    fn language_template_lists_every_catalog_key() {
        let template: std::collections::BTreeMap<String, String> = serde_json::from_str(&language_template()).unwrap();
        assert!(template.len() > 100);
        assert!(template.iter().all(|(k, v)| k == v));
    }

    #[test]
    fn preset_choice_and_role_colours_apply_through_the_dialog() {
        let (mut core, _, _) = setup();
        core.dialog = Some(Panel::Settings);
        let effects = handle(&mut core, "setting:themePreset", Value::Text("glass".into()));
        assert!(effects.contains(&Effect::View));
        assert_eq!(core.settings.get("appOpacity"), Some(&settings::Value::Int(80)), "Glass applies its opacity");
        handle(&mut core, "settings:role:primary", Value::Text("#102030".into()));
        assert_eq!(core.settings.get("accentColor"), Some(&settings::Value::Text("#102030".into())));
        let tree = build(&core).unwrap();
        let Widget::Colors { value, .. } = &tree.find("settings:role:primary").unwrap().widget else { panic!() };
        assert_eq!(value, "#102030");
        assert!(matches!(&tree.find("settings:roles:reset").unwrap().widget, Widget::ActionButton { disabled: false, .. }));
        handle(&mut core, "settings:role:text", Value::Text("zz".into()));
        assert!(core.setting_errors.contains_key("role:text"));
        handle(&mut core, "settings:roles:reset", Value::Click);
        assert_eq!(core.settings.get("accentColor"), Some(&settings::Value::Text("#8fb8ff".into())));
    }

    #[test]
    fn desktop_settings_emit_their_shell_effects() {
        let (mut core, _, _) = setup();
        core.caps = crate::Capabilities::all();
        core.dialog = Some(Panel::Settings);
        let effects = handle(&mut core, "setting:cpuAllocationPct", Value::Text("40".into()));
        assert!(effects.iter().any(|e| matches!(e, Effect::ConfigurePerf { cpu_pct: 40, .. })), "{effects:?}");
        let effects = handle(&mut core, "setting:associatePurFiles", Value::Bool(true));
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
}
