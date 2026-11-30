//! Platform shortcut parsing, resolution, overrides, and display.
use crate::Platform;
use crate::action::{self, Action, State};
use std::collections::BTreeMap;

/// A normalized key and its held modifiers.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Chord {
    /// Lowercase key name or printable character.
    pub key: String,
    /// Command is held.
    pub cmd: bool,
    /// Control is held.
    pub ctrl: bool,
    /// Option or Alt is held.
    pub alt: bool,
    /// Shift is held.
    pub shift: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct SpecParts {
    key: String,
    has_mod: bool,
    cmd: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
}

/// Whether `key` is a standalone modifier key that cannot complete a shortcut chord on its own.
pub fn is_modifier_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "" | "shift"
            | "control"
            | "ctrl"
            | "alt"
            | "option"
            | "meta"
            | "cmd"
            | "command"
            | "super"
            | "os"
            | "win"
            | "capslock"
            | "fn"
    )
}

fn canonical_key(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "del" => "delete".into(),
        "esc" => "escape".into(),
        "return" => "enter".into(),
        " " => "space".into(),
        other => other.into(),
    }
}

fn parse_parts(spec: &str) -> Option<SpecParts> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    let mut parts = SpecParts {
        key: String::new(),
        has_mod: false,
        cmd: false,
        ctrl: false,
        alt: false,
        shift: false,
    };
    // A lone plus is the key itself, rather than two empty tokens.
    if spec == "+" {
        parts.key = "+".into();
        return Some(parts);
    }
    let (prefix, trailing_plus) = match spec.strip_suffix("++") {
        Some(head) => (head, true),
        None => (spec, false),
    };
    for part in prefix.split('+') {
        match part.trim().to_ascii_lowercase().as_str() {
            "mod" => parts.has_mod = true,
            "cmd" | "command" | "meta" | "super" => parts.cmd = true,
            "ctrl" | "control" => parts.ctrl = true,
            "alt" | "option" => parts.alt = true,
            "shift" => parts.shift = true,
            key if !trailing_plus && !key.is_empty() && parts.key.is_empty() => {
                let canon = canonical_key(key);
                if is_modifier_key(&canon) {
                    return None;
                }
                parts.key = canon;
            }
            _ => return None,
        }
    }
    if trailing_plus {
        parts.key = "+".into();
    }
    (!parts.key.is_empty()).then_some(parts)
}

fn format_parts(parts: &SpecParts) -> String {
    let mut out: Vec<&str> = Vec::with_capacity(6);
    if parts.ctrl {
        out.push("ctrl");
    }
    if parts.alt {
        out.push("alt");
    }
    if parts.shift {
        out.push("shift");
    }
    if parts.has_mod {
        out.push("mod");
    }
    if parts.cmd {
        out.push("cmd");
    }
    out.push(&parts.key);
    out.join("+")
}

/// Validate and normalize a chord specification, preserving `mod` across platforms.
pub fn normalize_spec(spec: &str) -> Option<String> {
    parse_parts(spec).map(|parts| format_parts(&parts))
}

/// Convert a live key chord captured on `platform` into a portable spec string (`mod` for the primary modifier).
pub fn chord_to_spec(chord: &Chord, platform: Platform) -> Option<String> {
    let key = canonical_key(&chord.key);
    if is_modifier_key(&key) {
        return None;
    }
    let (has_mod, cmd, ctrl) = match platform {
        Platform::Mac => (chord.cmd, false, chord.ctrl),
        Platform::Windows | Platform::Linux => (chord.ctrl, chord.cmd, false),
    };
    Some(format_parts(&SpecParts { key, has_mod, cmd, ctrl, alt: chord.alt, shift: chord.shift }))
}

/// Whether `chord` is a reserved OS shortcut (`Cmd+Q`, `Cmd+Tab`, `Alt+F4`, `Ctrl+Alt+Del`) that cannot be recorded.
pub fn is_reserved_chord(chord: &Chord) -> bool {
    let key = canonical_key(&chord.key);
    let cmd_q = key == "q" && chord.cmd && !chord.ctrl && !chord.alt && !chord.shift;
    let cmd_tab = key == "tab" && chord.cmd && !chord.ctrl && !chord.alt;
    let alt_f4 = key == "f4" && chord.alt && !chord.cmd && !chord.ctrl && !chord.shift;
    let ctrl_alt_del = key == "delete" && chord.ctrl && chord.alt && !chord.cmd && !chord.shift;
    cmd_q || cmd_tab || alt_f4 || ctrl_alt_del
}

/// Whether a chord specification resolves to a reserved OS shortcut on macOS or Windows.
pub fn is_reserved_spec(spec: &str) -> bool {
    [Platform::Mac, Platform::Windows]
        .into_iter()
        .any(|p| parse_for(spec, p).is_some_and(|c| is_reserved_chord(&c)))
}

/// Parse a shortcut, expanding `mod` to the current target's primary modifier.
pub fn parse(spec: &str) -> Option<Chord> {
    parse_for(spec, Platform::current())
}

/// Parse a shortcut, expanding `mod` to `platform`'s primary modifier (`Cmd` on macOS, `Ctrl` on Windows).
pub fn parse_for(spec: &str, platform: Platform) -> Option<Chord> {
    let parts = parse_parts(spec)?;
    let (cmd, ctrl) = match (parts.has_mod, platform) {
        (true, Platform::Mac) => (true, parts.ctrl),
        (true, Platform::Windows | Platform::Linux) => (parts.cmd, true),
        (false, _) => (parts.cmd, parts.ctrl),
    };
    Some(Chord { key: parts.key, cmd, ctrl, alt: parts.alt, shift: parts.shift })
}

fn shifted_symbol(expected: &Chord) -> bool {
    !expected.cmd && !expected.ctrl && !expected.alt && matches!(expected.key.as_str(), "?" | "+")
}

fn matches(action: Action, expected: &Chord, chord: &Chord) -> bool {
    expected.key == chord.key
        && expected.cmd == chord.cmd
        && expected.ctrl == chord.ctrl
        && expected.alt == chord.alt
        && (matches!(action, Action::Tool(_)) || shifted_symbol(expected) || expected.shift == chord.shift)
}

/// Whether `chord` is the primary submit chord (`⌘Enter` / `Ctrl+Enter`) for text and comment composers.
pub fn is_submit_chord(chord: &Chord) -> bool {
    chord.key == "enter" && (chord.cmd || chord.ctrl) && !chord.alt && !chord.shift
}

/// Whether `chord` is a plain `Escape` key press.
pub fn is_cancel_chord(chord: &Chord) -> bool {
    chord.key == "escape" && !chord.cmd && !chord.ctrl && !chord.alt && !chord.shift
}

/// Return `Some(reverse)` when `chord` is `Tab` (`false`) or `Shift+Tab` (`true`) without other modifiers.
pub fn is_tab_chord(chord: &Chord) -> Option<bool> {
    (chord.key == "tab" && !chord.cmd && !chord.ctrl && !chord.alt).then_some(chord.shift)
}

/// Return the default chord specifications declared for `action`.
pub fn default_specs(action: Action) -> Vec<String> {
    action::specs()
        .into_iter()
        .find(|spec| spec.action == action)
        .map(|spec| spec.keys.iter().map(|k| (*k).to_owned()).collect())
        .unwrap_or_default()
}

/// Return the effective chord specifications for `action` (user override if present, defaults otherwise).
pub fn effective_specs(action: Action, overrides: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    if let Some(custom) = overrides.get(action.id()) {
        custom.clone()
    } else {
        default_specs(action)
    }
}

/// Whether `action` currently has a user override entry.
pub fn is_overridden(action: Action, overrides: &BTreeMap<String, Vec<String>>) -> bool {
    overrides.contains_key(action.id())
}

/// Whether `specs` matches `action`'s normalized default bindings.
pub fn matches_default(action: Action, specs: &[String]) -> bool {
    let defaults: Vec<String> = default_specs(action)
        .into_iter()
        .filter_map(|s| normalize_spec(&s))
        .collect();
    let candidate: Vec<String> = specs.iter().filter_map(|s| normalize_spec(s)).collect();
    defaults == candidate
}

/// Whether `chord` triggers `action` under `overrides` on `platform`.
pub fn matches_action(
    action: Action,
    chord: &Chord,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> bool {
    effective_specs(action, overrides).iter().any(|spec| {
        parse_for(spec, platform).is_some_and(|expected| matches(action, &expected, chord))
    })
}

/// Resolve the first enabled shortcut for the current target, protecting ordinary text input.
pub fn resolve(chord: &Chord, state: &State) -> Option<Action> {
    resolve_for(chord, state, Platform::current())
}

/// Resolve the first enabled shortcut for `platform`, protecting ordinary text input.
pub fn resolve_for(chord: &Chord, state: &State, platform: Platform) -> Option<Action> {
    resolve_for_with(chord, state, platform, &BTreeMap::new())
}

/// Resolve the first enabled shortcut for `platform`, checking user `overrides` before defaults.
pub fn resolve_for_with(
    chord: &Chord,
    state: &State,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Option<Action> {
    if state.editing_text && !(chord.cmd || chord.ctrl || chord.alt || chord.key == "escape") {
        return None;
    }
    let specs = action::specs();
    // Pass 1: user overrides take precedence over default bindings.
    if !overrides.is_empty() {
        for spec in &specs {
            let Some(custom) = overrides.get(spec.action.id()) else {
                continue;
            };
            if !action::enabled(spec.action, state) {
                continue;
            }
            for key in custom {
                if parse_for(key, platform).is_some_and(|expected| matches(spec.action, &expected, chord)) {
                    return Some(spec.action);
                }
            }
        }
    }
    // Pass 2: actions without an override use their declared defaults.
    for spec in &specs {
        if overrides.contains_key(spec.action.id()) || !action::enabled(spec.action, state) {
            continue;
        }
        for key in spec.keys {
            if parse_for(key, platform).is_some_and(|expected| matches(spec.action, &expected, chord)) {
                return Some(spec.action);
            }
        }
    }
    None
}

/// Return all other actions whose effective bindings conflict with binding `spec` to `target`.
pub fn find_conflicts(
    target: Action,
    spec: &str,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Vec<Action> {
    let Some(candidate) = parse_for(spec, platform) else {
        return Vec::new();
    };
    let mut conflicts = Vec::new();
    for other in action::specs() {
        if other.action == target {
            continue;
        }
        let collides = effective_specs(other.action, overrides).iter().any(|other_key| {
            parse_for(other_key, platform).is_some_and(|expected| {
                matches(other.action, &expected, &candidate) || matches(target, &candidate, &expected)
            })
        });
        if collides {
            conflicts.push(other.action);
        }
    }
    conflicts
}

/// Return the first other action whose effective bindings conflict with binding `spec` to `target`.
pub fn find_conflict(
    target: Action,
    spec: &str,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Option<Action> {
    find_conflicts(target, spec, platform, overrides).into_iter().next()
}

/// Result of validating and importing a shortcut overrides JSON map.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Validated and normalized `action-id -> list of chord specs` overrides.
    pub overrides: BTreeMap<String, Vec<String>>,
    /// Action IDs in the JSON that do not match any known action.
    pub unknown_actions: Vec<String>,
    /// Known action IDs skipped because their chord list was malformed or contained reserved keys.
    pub invalid_entries: Vec<String>,
}

/// Validate a parsed JSON value as a shortcuts override map (`action-id -> [chord specs]`).
pub fn import_json_value(value: &serde_json::Value) -> Result<ImportReport, String> {
    let Some(map) = value.as_object() else {
        return Err("Shortcuts file must be a JSON object mapping action IDs to key lists.".into());
    };
    let mut report = ImportReport::default();
    for (action_id, raw) in map {
        let Some(action) = action::from_id(action_id) else {
            report.unknown_actions.push(action_id.clone());
            continue;
        };
        let Some(items) = raw.as_array() else {
            report.invalid_entries.push(action_id.clone());
            continue;
        };
        let mut clean = Vec::with_capacity(items.len());
        let mut ok = true;
        for entry in items {
            let Some(spec) = entry.as_str() else {
                ok = false;
                break;
            };
            let Some(norm) = normalize_spec(spec) else {
                ok = false;
                break;
            };
            if is_reserved_spec(&norm) {
                ok = false;
                break;
            }
            if !clean.contains(&norm) {
                clean.push(norm);
            }
        }
        if ok {
            report.overrides.insert(action.id().into(), clean);
        } else {
            report.invalid_entries.push(action_id.clone());
        }
    }
    Ok(report)
}

/// Parse and validate a shortcuts JSON string.
pub fn import_json(text: &str) -> Result<ImportReport, String> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| "Could not read shortcuts file: invalid JSON.".to_owned())?;
    import_json_value(&value)
}

/// Serialize user shortcut overrides as pretty-printed JSON.
pub fn export_json(overrides: &BTreeMap<String, Vec<String>>) -> String {
    serde_json::to_string_pretty(overrides).expect("shortcut overrides serialize to JSON")
}

/// Display the primary effective shortcut for `action` on `platform`, or `None` if unbound.
pub fn display_action_for(
    action: Action,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    effective_specs(action, overrides)
        .first()
        .map(|spec| display_for(spec, platform))
}

/// Display all distinct effective shortcut labels for `action` on `platform`.
pub fn display_all_for(
    action: Action,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let mut out = Vec::new();
    for spec in effective_specs(action, overrides) {
        let label = display_for(&spec, platform);
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

fn format_key_name(key: &str, has_mods: bool, platform: Platform) -> String {
    match key {
        "backspace" | "delete" => match platform {
            Platform::Mac => "⌫".into(),
            Platform::Windows | Platform::Linux => "Del".into(),
        },
        "enter" => match (platform, has_mods) {
            (Platform::Mac, false) => "↵".into(),
            _ => "Enter".into(),
        },
        "escape" => "Esc".into(),
        "tab" => "Tab".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "pageup" => "PgUp".into(),
        "pagedown" => "PgDn".into(),
        "space" => "Space".into(),
        "arrowleft" | "left" => "←".into(),
        "arrowright" | "right" => "→".into(),
        "arrowup" | "up" => "↑".into(),
        "arrowdown" | "down" => "↓".into(),
        _ => key.to_ascii_uppercase(),
    }
}

/// Display modifiers in the current target's format followed by the key label.
pub fn display(spec: &str) -> String {
    display_for(spec, Platform::current())
}

/// Display modifiers for `platform` (Apple order ⌃⌥⇧⌘ vs Windows `Ctrl+Alt+Shift+Key` form).
pub fn display_for(spec: &str, platform: Platform) -> String {
    let Some(chord) = parse_for(spec, platform) else {
        return spec.into();
    };
    let has_mods = chord.shift || chord.alt || chord.ctrl || chord.cmd;
    let key = format_key_name(&chord.key, has_mods, platform);
    match platform {
        Platform::Mac => {
            let mut text = String::new();
            if chord.ctrl {
                text.push('⌃');
            }
            if chord.alt {
                text.push('⌥');
            }
            if chord.shift {
                text.push('⇧');
            }
            if chord.cmd {
                text.push('⌘');
            }
            text.push_str(&key);
            text
        }
        Platform::Windows | Platform::Linux => {
            let mut parts: Vec<&str> = Vec::with_capacity(5);
            if chord.ctrl {
                parts.push("Ctrl");
            }
            if chord.alt {
                parts.push("Alt");
            }
            if chord.shift {
                parts.push("Shift");
            }
            if chord.cmd {
                parts.push(if matches!(platform, Platform::Linux) { "Super" } else { "Win" });
            }
            parts.push(&key);
            parts.join("+")
        }
    }
}

/// One token in a shortcut key combination shown in the shortcuts sheet (`04-shortcuts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyToken {
    /// A boxed keycap (`<kbd>`).
    Key(&'static str),
    /// A separator between keys (`/` or `+`).
    Sep(&'static str),
}

/// One shortcut row in the Keyboard shortcuts dialog (`04-shortcuts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutEntry {
    /// Visible action description.
    pub label: &'static str,
    /// Sequence of keycaps and separators.
    pub keys: &'static [KeyToken],
}

/// One titled shortcut group in the three-column shortcuts sheet (`04-shortcuts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutSection {
    /// Stable section slug for node IDs.
    pub id: &'static str,
    /// Zero-based column index (`0..3`).
    pub column: usize,
    /// Visible group title.
    pub title: &'static str,
    /// Ordered shortcut rows in this group.
    pub entries: &'static [ShortcutEntry],
}

/// Return the full Keyboard shortcuts catalog for the current target.
pub fn catalog() -> &'static [ShortcutSection] {
    catalog_for(Platform::current())
}

/// Return the full Keyboard shortcuts catalog for `platform` (macOS glyphs or Windows labels).
pub fn catalog_for(platform: Platform) -> &'static [ShortcutSection] {
    use crate::i18n::tr_key;
    use KeyToken::{Key as K, Sep as S};
    static MAC_SECTIONS: &[ShortcutSection] = &[
        ShortcutSection {
            id: "canvas",
            column: 0,
            title: tr_key("Canvas & navigation"),
            entries: &[
                ShortcutEntry { label: tr_key("Zoom at cursor"), keys: &[K("Wheel"), S("/"), K("Pinch")] },
                ShortcutEntry { label: tr_key("Pan canvas"), keys: &[K("Space"), S("+"), K("Drag")] },
                ShortcutEntry { label: tr_key("Pan with wheel"), keys: &[K("⇧"), S("+"), K("Wheel")] },
                ShortcutEntry { label: tr_key("Fit selection or board"), keys: &[K("0")] },
                ShortcutEntry { label: tr_key("Fit all"), keys: &[K("Home")] },
                ShortcutEntry { label: tr_key("Actual size (100%)"), keys: &[K("1")] },
                ShortcutEntry { label: tr_key("Zoom in / out"), keys: &[K("+"), S("/"), K("−")] },
                ShortcutEntry { label: tr_key("Move 1 / 10 pixels"), keys: &[K("Arrow"), S("/"), K("⇧Arrow")] },
                ShortcutEntry { label: tr_key("Snap rotate to 15°"), keys: &[K("⇧"), S("+"), K("Rotate")] },
                ShortcutEntry { label: tr_key("Straight line (Draw tool)"), keys: &[K("⇧"), S("+"), K("Drag")] },
            ],
        },
        ShortcutSection {
            id: "modes",
            column: 0,
            title: tr_key("Modes & panels"),
            entries: &[
                ShortcutEntry { label: "Focus mode", keys: &[K("Tab")] },
                ShortcutEntry { label: "Overlay mode (assets only)", keys: &[K("⌥O")] },
                ShortcutEntry { label: "Slideshow", keys: &[K("⌥S")] },
                ShortcutEntry { label: "Layers & pages", keys: &[K("⌘J")] },
                ShortcutEntry { label: crate::i18n::tr_key("Show minimap"), keys: &[K("M")] },
                ShortcutEntry { label: "Canvas grayscale", keys: &[K("⌥⌘G")] },
                ShortcutEntry { label: tr_key("Flip view horizontally"), keys: &[K("⌥H")] },
                ShortcutEntry { label: crate::i18n::tr_key("Close top layer / deselect"), keys: &[K("Esc")] },
                ShortcutEntry { label: tr_key("Next tab"), keys: &[K("⌃Tab"), S("/"), K("⌃PgDn")] },
                ShortcutEntry { label: tr_key("Previous tab"), keys: &[K("⌃⇧Tab"), S("/"), K("⌃PgUp")] },
            ],
        },
        ShortcutSection {
            id: "files",
            column: 1,
            title: tr_key("Files & boards"),
            entries: &[
                ShortcutEntry { label: tr_key("New board"), keys: &[K("⌘N")] },
                ShortcutEntry { label: tr_key("New tab"), keys: &[K("⌘T")] },
                ShortcutEntry { label: tr_key("Close tab"), keys: &[K("⌘W")] },
                ShortcutEntry { label: tr_key("Open board"), keys: &[K("⌘O"), S("/"), K("⌘L")] },
                ShortcutEntry { label: tr_key("Your boards"), keys: &[K("⇧⌘B")] },
                ShortcutEntry { label: tr_key("Save board file"), keys: &[K("⌘S")] },
                ShortcutEntry { label: tr_key("Export selection (.mir)"), keys: &[K("⇧⌘E")] },
                ShortcutEntry { label: tr_key("Capture screen region"), keys: &[K("⇧⌘A")] },
                ShortcutEntry { label: tr_key("Settings"), keys: &[K("⌘,")] },
            ],
        },
        ShortcutSection {
            id: "edit",
            column: 1,
            title: tr_key("Edit & transform"),
            entries: &[
                ShortcutEntry { label: tr_key("Undo / redo"), keys: &[K("⌘Z"), S("/"), K("⇧⌘Z")] },
                ShortcutEntry { label: tr_key("Cut / copy / paste"), keys: &[K("⌘X"), K("⌘C"), K("⌘V")] },
                ShortcutEntry { label: tr_key("Duplicate / select all"), keys: &[K("⌘D"), S("/"), K("⌘A")] },
                ShortcutEntry { label: tr_key("Group / ungroup"), keys: &[K("⌘G"), S("/"), K("⇧⌘G")] },
                ShortcutEntry { label: tr_key("Bring forward / back"), keys: &[K("⌘]"), S("/"), K("⌘[")] },
                ShortcutEntry { label: tr_key("Comments & highlights"), keys: &[K("⌥C")] },
                ShortcutEntry { label: tr_key("Lock / unlock"), keys: &[K("⌥L")] },
                ShortcutEntry { label: tr_key("Grayscale / pixel-art sharp"), keys: &[K("⌥G"), S("/"), K("⌥T")] },
                ShortcutEntry { label: tr_key("Flip horizontal / vertical"), keys: &[K("⌥⇧H"), S("/"), K("⌥⇧V")] },
                ShortcutEntry { label: tr_key("Rotate 90° left / right"), keys: &[K("⌥["), S("/"), K("⌥]")] },
                ShortcutEntry { label: tr_key("Crop image / reset crop"), keys: &[K("⇧⌥⌘C"), S("/"), K("⇧⌘C")] },
                ShortcutEntry { label: tr_key("Reset transform"), keys: &[K("⇧⌘T")] },
            ],
        },
        ShortcutSection {
            id: "tools",
            column: 2,
            title: tr_key("Tools"),
            entries: &[
                ShortcutEntry { label: tr_key("Select"), keys: &[K("V")] },
                ShortcutEntry { label: tr_key("Hand (pan)"), keys: &[K("H")] },
                ShortcutEntry { label: tr_key("Text"), keys: &[K("T")] },
                ShortcutEntry { label: tr_key("Sticky note"), keys: &[K("N")] },
                ShortcutEntry { label: tr_key("Colour swatch"), keys: &[K("S")] },
                ShortcutEntry { label: tr_key("Tag chip"), keys: &[K("K")] },
                ShortcutEntry { label: tr_key("Table"), keys: &[K("B")] },
                ShortcutEntry { label: tr_key("Reaction sticker"), keys: &[K("E")] },
                ShortcutEntry { label: tr_key("Rectangle"), keys: &[K("R")] },
                ShortcutEntry { label: tr_key("Ellipse"), keys: &[K("O")] },
                ShortcutEntry { label: tr_key("Draw"), keys: &[K("P")] },
                ShortcutEntry { label: tr_key("Connector"), keys: &[K("C")] },
                ShortcutEntry { label: tr_key("Frame"), keys: &[K("F")] },
                ShortcutEntry { label: tr_key("Page"), keys: &[K("A")] },
                ShortcutEntry { label: tr_key("Eyedropper"), keys: &[K("I")] },
            ],
        },
        ShortcutSection {
            id: "components",
            column: 2,
            title: tr_key("Components"),
            entries: &[
                ShortcutEntry { label: tr_key("Edit component"), keys: &[K("Enter")] },
                ShortcutEntry { label: tr_key("Open media player"), keys: &[K("Double-click")] },
                ShortcutEntry { label: tr_key("Delete selected"), keys: &[K("⌫")] },
            ],
        },
    ];
    static WIN_SECTIONS: &[ShortcutSection] = &[
        ShortcutSection {
            id: "canvas",
            column: 0,
            title: tr_key("Canvas & navigation"),
            entries: &[
                ShortcutEntry { label: tr_key("Zoom at cursor"), keys: &[K("Wheel"), S("/"), K("Pinch")] },
                ShortcutEntry { label: tr_key("Pan canvas"), keys: &[K("Space"), S("+"), K("Drag")] },
                ShortcutEntry { label: tr_key("Pan with wheel"), keys: &[K("Shift"), S("+"), K("Wheel")] },
                ShortcutEntry { label: tr_key("Fit selection or board"), keys: &[K("0")] },
                ShortcutEntry { label: tr_key("Fit all"), keys: &[K("Home")] },
                ShortcutEntry { label: tr_key("Actual size (100%)"), keys: &[K("1")] },
                ShortcutEntry { label: tr_key("Zoom in / out"), keys: &[K("+"), S("/"), K("−")] },
                ShortcutEntry { label: tr_key("Move 1 / 10 pixels"), keys: &[K("Arrow"), S("/"), K("Shift+Arrow")] },
                ShortcutEntry { label: tr_key("Snap rotate to 15°"), keys: &[K("Shift"), S("+"), K("Rotate")] },
                ShortcutEntry { label: tr_key("Straight line (Draw tool)"), keys: &[K("Shift"), S("+"), K("Drag")] },
            ],
        },
        ShortcutSection {
            id: "modes",
            column: 0,
            title: tr_key("Modes & panels"),
            entries: &[
                ShortcutEntry { label: "Focus mode", keys: &[K("Tab")] },
                ShortcutEntry { label: tr_key("Next tab"), keys: &[K("Ctrl+Tab"), S("/"), K("Ctrl+PgDn")] },
                ShortcutEntry { label: tr_key("Previous tab"), keys: &[K("Ctrl+Shift+Tab"), S("/"), K("Ctrl+PgUp")] },
                ShortcutEntry { label: "Overlay mode (assets only)", keys: &[K("Alt+O")] },
                ShortcutEntry { label: "Slideshow", keys: &[K("Alt+S")] },
                ShortcutEntry { label: "Layers & pages", keys: &[K("Ctrl+J")] },
                ShortcutEntry { label: crate::i18n::tr_key("Show minimap"), keys: &[K("M")] },
                ShortcutEntry { label: "Canvas grayscale", keys: &[K("Ctrl+Alt+G")] },
                ShortcutEntry { label: tr_key("Flip view horizontally"), keys: &[K("Alt+H")] },
                ShortcutEntry { label: crate::i18n::tr_key("Close top layer / deselect"), keys: &[K("Esc")] },
            ],
        },
        ShortcutSection {
            id: "files",
            column: 1,
            title: tr_key("Files & boards"),
            entries: &[
                ShortcutEntry { label: tr_key("New board"), keys: &[K("Ctrl+N")] },
                ShortcutEntry { label: tr_key("New tab"), keys: &[K("Ctrl+T")] },
                ShortcutEntry { label: tr_key("Close tab"), keys: &[K("Ctrl+W")] },
                ShortcutEntry { label: tr_key("Open board"), keys: &[K("Ctrl+O"), S("/"), K("Ctrl+L")] },
                ShortcutEntry { label: tr_key("Your boards"), keys: &[K("Ctrl+Shift+B")] },
                ShortcutEntry { label: tr_key("Save board file"), keys: &[K("Ctrl+S")] },
                ShortcutEntry { label: tr_key("Export selection (.mir)"), keys: &[K("Ctrl+Shift+E")] },
                ShortcutEntry { label: tr_key("Capture screen region"), keys: &[K("Ctrl+Shift+A")] },
                ShortcutEntry { label: tr_key("Settings"), keys: &[K("Ctrl+,")] },
            ],
        },
        ShortcutSection {
            id: "edit",
            column: 1,
            title: tr_key("Edit & transform"),
            entries: &[
                ShortcutEntry { label: tr_key("Undo / redo"), keys: &[K("Ctrl+Z"), S("/"), K("Ctrl+Shift+Z")] },
                ShortcutEntry { label: tr_key("Cut / copy / paste"), keys: &[K("Ctrl+X"), K("Ctrl+C"), K("Ctrl+V")] },
                ShortcutEntry { label: tr_key("Duplicate / select all"), keys: &[K("Ctrl+D"), S("/"), K("Ctrl+A")] },
                ShortcutEntry { label: tr_key("Group / ungroup"), keys: &[K("Ctrl+G"), S("/"), K("Ctrl+Shift+G")] },
                ShortcutEntry { label: tr_key("Bring forward / back"), keys: &[K("Ctrl+]"), S("/"), K("Ctrl+[")] },
                ShortcutEntry { label: tr_key("Comments & highlights"), keys: &[K("Alt+C")] },
                ShortcutEntry { label: tr_key("Lock / unlock"), keys: &[K("Alt+L")] },
                ShortcutEntry { label: tr_key("Grayscale / pixel-art sharp"), keys: &[K("Alt+G"), S("/"), K("Alt+T")] },
                ShortcutEntry { label: tr_key("Flip horizontal / vertical"), keys: &[K("Alt+Shift+H"), S("/"), K("Alt+Shift+V")] },
                ShortcutEntry { label: tr_key("Rotate 90° left / right"), keys: &[K("Alt+["), S("/"), K("Alt+]")] },
                ShortcutEntry { label: tr_key("Crop image / reset crop"), keys: &[K("Ctrl+Alt+Shift+C"), S("/"), K("Ctrl+Shift+C")] },
                ShortcutEntry { label: tr_key("Reset transform"), keys: &[K("Ctrl+Shift+T")] },
            ],
        },
        ShortcutSection {
            id: "tools",
            column: 2,
            title: tr_key("Tools"),
            entries: &[
                ShortcutEntry { label: tr_key("Select"), keys: &[K("V")] },
                ShortcutEntry { label: tr_key("Hand (pan)"), keys: &[K("H")] },
                ShortcutEntry { label: tr_key("Text"), keys: &[K("T")] },
                ShortcutEntry { label: tr_key("Sticky note"), keys: &[K("N")] },
                ShortcutEntry { label: tr_key("Colour swatch"), keys: &[K("S")] },
                ShortcutEntry { label: tr_key("Tag chip"), keys: &[K("K")] },
                ShortcutEntry { label: tr_key("Table"), keys: &[K("B")] },
                ShortcutEntry { label: tr_key("Reaction sticker"), keys: &[K("E")] },
                ShortcutEntry { label: tr_key("Rectangle"), keys: &[K("R")] },
                ShortcutEntry { label: tr_key("Ellipse"), keys: &[K("O")] },
                ShortcutEntry { label: tr_key("Draw"), keys: &[K("P")] },
                ShortcutEntry { label: tr_key("Connector"), keys: &[K("C")] },
                ShortcutEntry { label: tr_key("Frame"), keys: &[K("F")] },
                ShortcutEntry { label: tr_key("Page"), keys: &[K("A")] },
                ShortcutEntry { label: tr_key("Eyedropper"), keys: &[K("I")] },
            ],
        },
        ShortcutSection {
            id: "components",
            column: 2,
            title: tr_key("Components"),
            entries: &[
                ShortcutEntry { label: tr_key("Edit component"), keys: &[K("Enter")] },
                ShortcutEntry { label: tr_key("Open media player"), keys: &[K("Double-click")] },
                ShortcutEntry { label: tr_key("Delete selected"), keys: &[K("Del")] },
            ],
        },
    ];
    match platform {
        Platform::Mac => MAC_SECTIONS,
        Platform::Windows | Platform::Linux => WIN_SECTIONS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{self, Tool};

    fn resolve_key(key: &str, state: &State) -> Option<Action> {
        resolve(&parse(key).unwrap(), state)
    }

    #[test]
    fn resolve_matches_current_shortcuts() {
        let selection = State {
            has_selection: true,
            is_media: true,
            is_text: true,
            can_undo: true,
            can_redo: true,
            has_items: true,
            ..State::default()
        };
        assert_eq!(resolve_key("V", &selection), Some(Action::Tool(Tool::Select)));
        assert_eq!(resolve_key("shift+n", &selection), Some(Action::Tool(Tool::Note)));
        for tool in tool::ALL {
            assert_eq!(resolve_key(tool.key(), &selection), Some(Action::Tool(tool)));
            assert_eq!(resolve_key(&format!("shift+{}", tool.key()), &selection), Some(Action::Tool(tool)));
        }
        for key in ["1", "mod+0"] {
            assert_eq!(resolve_key(key, &selection), Some(Action::ActualSize));
        }
        assert_eq!(resolve_key("0", &selection), Some(Action::FitSelection));
        assert_eq!(resolve_key("tab", &selection), Some(Action::FocusMode));
        assert_eq!(resolve_key("alt+o", &selection), Some(Action::OverlayMode));
        assert_eq!(resolve_key("alt+s", &selection), Some(Action::Slideshow));
        assert_eq!(resolve_key("home", &selection), Some(Action::FitAll));
        for key in ["+", "=", "shift+="] {
            assert_eq!(resolve_key(key, &selection), Some(Action::ZoomIn));
        }
        assert_eq!(resolve_key("-", &selection), Some(Action::ZoomOut));
        assert_eq!(resolve_key("mod+d", &selection), Some(Action::Duplicate));
        assert_eq!(resolve_key("shift+mod+]", &selection), Some(Action::BringToFront));
        assert_eq!(resolve_key("shift+mod+[", &selection), Some(Action::SendToBack));
        for key in ["backspace", "delete"] {
            assert_eq!(resolve_key(key, &selection), Some(Action::Delete));
        }
        assert_eq!(resolve_key("alt+l", &selection), Some(Action::ToggleLock));
        assert_eq!(resolve_key("alt+g", &selection), Some(Action::ToggleGrayscale));
        assert_eq!(resolve_key("enter", &selection), Some(Action::EditText));
        assert_eq!(resolve_key("mod+z", &selection), Some(Action::Undo));
        assert_eq!(resolve_key("mod+z", &State::default()), None);
        for key in ["shift+mod+z", "mod+y"] {
            assert_eq!(resolve_key(key, &selection), Some(Action::Redo));
            assert_eq!(resolve_key(key, &State::default()), None);
        }
        assert_eq!(resolve_key("mod+a", &selection), Some(Action::SelectAll));
        assert_eq!(resolve_key("mod+a", &State::default()), None);
        let menu = State { popover_open: true, ..selection };
        assert_eq!(resolve_key("escape", &menu), Some(Action::ClosePopover));
        assert_eq!(resolve_key("escape", &selection), Some(Action::ClearSelection));
    }

    #[test]
    fn escape_closes_popover_before_clearing_selection() {
        let mut state = State { has_selection: true, popover_open: true, ..State::default() };
        assert_eq!(resolve_key("escape", &state), Some(Action::ClosePopover));
        state.popover_open = false;
        assert_eq!(resolve_key("escape", &state), Some(Action::ClearSelection));
        assert_eq!(resolve_key("escape", &State::default()), None);
    }

    #[test]
    fn delete_disabled_when_locked() {
        for key in ["backspace", "delete"] {
            let mut state = State { has_selection: true, ..State::default() };
            assert_eq!(resolve_key(key, &state), Some(Action::Delete));
            state.locked = true;
            assert_eq!(resolve_key(key, &state), None);
            assert_eq!(resolve_key(key, &State::default()), None);
        }
    }

    #[test]
    fn grayscale_only_for_unlocked_media() {
        for has_selection in [false, true] {
            for is_media in [false, true] {
                for locked in [false, true] {
                    let state = State { has_selection, is_media, locked, ..State::default() };
                    let expected = (has_selection && is_media && !locked).then_some(Action::ToggleGrayscale);
                    assert_eq!(resolve_key("alt+g", &state), expected);
                }
            }
        }
    }

    #[test]
    fn typing_while_editing_resolves_nothing() {
        let state = State {
            editing_text: true,
            has_selection: true,
            is_text: true,
            ..State::default()
        };
        for key in ('a'..='z').chain('0'..='9') {
            assert_eq!(resolve_key(&key.to_string(), &state), None, "{key}");
        }
        for key in ["backspace", "enter", "+", "-"] {
            assert_eq!(resolve_key(key, &state), None, "{key}");
        }
        assert_eq!(resolve_key("mod+d", &state), Some(Action::Duplicate));
    }

    #[test]
    fn no_chord_conflicts() {
        let specs = action::specs();
        for bits in 0..512 {
            let state = State {
                has_selection: bits & 1 != 0,
                locked: bits & 2 != 0,
                group_locked: None,
                is_media: bits & 4 != 0,
                is_text: bits & 8 != 0,
                popover_open: bits & 16 != 0,
                editing_text: bits & 32 != 0,
                can_undo: bits & 64 != 0,
                can_redo: bits & 128 != 0,
                has_items: bits & 256 != 0,
                tool_active: false,
                image_count: 0,
            };
            for (rank, first) in specs.iter().enumerate() {
                if !action::enabled(first.action, &state) {
                    continue;
                }
                for second in &specs[rank + 1..] {
                    if !action::enabled(second.action, &state) {
                        continue;
                    }
                    for key in first.keys {
                        let chord = parse(key).unwrap();
                        for shift in [chord.shift, true] {
                            let candidate = Chord { shift, ..chord.clone() };
                            if !matches(first.action, &chord, &candidate) {
                                continue;
                            }
                            for other in second.keys {
                                if matches(second.action, &parse(other).unwrap(), &candidate) {
                                    assert_eq!(first.action, Action::ClosePopover);
                                    assert_eq!(second.action, Action::ClearSelection);
                                    assert_eq!(resolve(&candidate, &state), Some(Action::ClosePopover));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_spec_key_parses() {
        for spec in action::specs() {
            for key in spec.keys {
                assert!(parse(key).is_some(), "{key}: {:?}", spec.action);
            }
        }
        assert_eq!(parse("+").unwrap().key, "+");
        assert_eq!(parse("mod+=").unwrap().key, "=");
    }

    #[test]
    fn display_uses_mac_glyph_order() {
        assert_eq!(display_for("shift+mod+]", Platform::Mac), "⇧⌘]");
        assert_eq!(display_for("alt+l", Platform::Mac), "⌥L");
        assert_eq!(display_for("cmd+ctrl+alt+shift+x", Platform::Mac), "⌃⌥⇧⌘X");
        assert_eq!(display_for("+", Platform::Mac), "+");
    }

    #[test]
    fn windows_keymap_uses_ctrl_primary_and_text_labels() {
        let state = State { has_selection: true, can_undo: true, can_redo: true, has_items: true, ..State::default() };
        let ctrl_v = Chord { key: "v".into(), cmd: false, ctrl: true, alt: false, shift: false };
        let cmd_v = Chord { key: "v".into(), cmd: true, ctrl: false, alt: false, shift: false };
        assert_eq!(resolve_for(&ctrl_v, &state, Platform::Windows), Some(Action::Paste));
        assert_eq!(resolve_for(&cmd_v, &state, Platform::Windows), None);
        assert_eq!(resolve_for(&cmd_v, &state, Platform::Mac), Some(Action::Paste));
        assert_eq!(resolve_for(&ctrl_v, &state, Platform::Mac), None);

        // Ctrl+Space must never be bound (reserved for Windows IME switching).
        let ctrl_space = Chord { key: "space".into(), cmd: false, ctrl: true, alt: false, shift: false };
        assert_eq!(resolve_for(&ctrl_space, &state, Platform::Windows), None);

        assert_eq!(display_for("mod+v", Platform::Windows), "Ctrl+V");
        assert_eq!(display_for("shift+mod+z", Platform::Windows), "Ctrl+Shift+Z");
        assert_eq!(display_for("alt+mod+g", Platform::Windows), "Ctrl+Alt+G");
        assert_eq!(display_for("ctrl+alt+o", Platform::Windows), "Ctrl+Alt+O");
        assert_eq!(display_for("mod+enter", Platform::Windows), "Ctrl+Enter");
        assert_eq!(display_for("delete", Platform::Windows), "Del");
        assert_eq!(display_for("enter", Platform::Windows), "Enter");
        assert_eq!(display_for("+", Platform::Windows), "+");

        for section in catalog_for(Platform::Windows) {
            for entry in section.entries {
                for token in entry.keys {
                    if let KeyToken::Key(k) = token {
                        assert!(
                            !k.chars().any(|c| matches!(c, '⌘' | '⌥' | '⇧' | '⌃' | '⌫' | '↵')),
                            "unexpected macOS glyph in Windows catalog: {k}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn override_beats_default_and_unbinding_works() {
        let state = State { has_selection: true, has_items: true, ..State::default() };
        let mut overrides = BTreeMap::new();
        // Rebind NewBoard onto Copy's default chord (`mod+c`), and unbind Delete.
        overrides.insert(Action::NewBoard.id().into(), vec!["mod+c".into()]);
        overrides.insert(Action::Delete.id().into(), Vec::new());

        let mod_c = parse_for("mod+c", Platform::Mac).unwrap();
        assert_eq!(resolve_for_with(&mod_c, &state, Platform::Mac, &overrides), Some(Action::NewBoard));
        // Original default for NewBoard (`mod+n`) no longer triggers NewBoard.
        let mod_n = parse_for("mod+n", Platform::Mac).unwrap();
        assert_eq!(resolve_for_with(&mod_n, &state, Platform::Mac, &overrides), None);
        // Unbound Delete resolves to nothing on either default key.
        for key in ["backspace", "delete"] {
            let chord = parse_for(key, Platform::Mac).unwrap();
            assert_eq!(resolve_for_with(&chord, &state, Platform::Mac, &overrides), None);
        }
        assert_eq!(display_action_for(Action::Delete, Platform::Mac, &overrides), None);
        assert_eq!(display_action_for(Action::NewBoard, Platform::Mac, &overrides), Some("⌘C".into()));
    }

    #[test]
    fn conflict_detection_finds_other_action() {
        let mut overrides = BTreeMap::new();
        assert_eq!(
            find_conflict(Action::NewBoard, "mod+c", Platform::Mac, &overrides),
            Some(Action::Copy),
        );
        // Binding to its own current key is not a conflict.
        assert_eq!(find_conflict(Action::Copy, "mod+c", Platform::Mac, &overrides), None);
        // Unbinding Copy clears the conflict.
        overrides.insert(Action::Copy.id().into(), Vec::new());
        assert_eq!(find_conflict(Action::NewBoard, "mod+c", Platform::Mac, &overrides), None);
        // Custom override on another action is also detected.
        overrides.insert(Action::Share.id().into(), vec!["alt+mod+k".into()]);
        assert_eq!(
            find_conflict(Action::NewBoard, "alt+mod+k", Platform::Windows, &overrides),
            Some(Action::Share),
        );
    }

    #[test]
    fn import_rejects_malformed_json_and_keeps_valid_entries() {
        assert!(import_json("{not valid").is_err());
        assert!(import_json("[]").is_err());

        let report = import_json(
            r#"{"new-board":["MOD+Shift+K"],"copy":[],"unknown-cmd":["mod+9"],"paste":["cmd+q"],"cut":"bad"}"#,
        )
        .unwrap();
        assert_eq!(report.overrides.get("new-board"), Some(&vec!["shift+mod+k".to_owned()]));
        assert_eq!(report.overrides.get("copy"), Some(&Vec::new()));
        assert!(!report.overrides.contains_key("paste"));
        assert!(!report.overrides.contains_key("cut"));
        assert_eq!(report.unknown_actions, vec!["unknown-cmd".to_owned()]);
        assert_eq!(report.invalid_entries, vec!["cut".to_owned(), "paste".to_owned()]);
    }

    #[test]
    fn mod_specs_roundtrip_on_both_platforms() {
        for platform in [Platform::Mac, Platform::Windows] {
            for spec in ["mod+k", "shift+mod+z", "alt+mod+g", "alt+shift+mod+c"] {
                let norm = normalize_spec(spec).unwrap();
                let chord = parse_for(&norm, platform).unwrap();
                assert_eq!(chord_to_spec(&chord, platform), Some(norm.clone()), "{platform:?}: {spec}");
            }
        }
        assert_eq!(display_for("shift+mod+k", Platform::Mac), "⇧⌘K");
        assert_eq!(display_for("shift+mod+k", Platform::Windows), "Ctrl+Shift+K");
    }
}
