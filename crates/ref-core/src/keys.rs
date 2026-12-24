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

/// Lowercase a key name; letters of any script (`Ж`, `Ä`, `Đ`) fold with Unicode rules (`#162`).
fn canonical_key(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "del" => "delete".into(),
        "esc" => "escape".into(),
        "return" => "enter".into(),
        " " => "space".into(),
        other => other.into(),
    }
}

/// Whether `key` is a single letter of any script (`a`, `ж`, `ö`, `ư`), so it can bind a shortcut.
pub fn is_letter_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(char::is_alphabetic) && chars.next().is_none()
}

/// Normalize a live chord from a shell: Unicode-lowercase the key and fold aliases (`Esc`, `Return`, `Ж`).
pub fn normalize_chord(chord: &Chord) -> Chord {
    Chord { key: canonical_key(&chord.key), ..chord.clone() }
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

/// `?` and `+` need Shift on most layouts, so their Shift state is ignored without modifiers.
fn shifted_symbol(expected: &Chord) -> bool {
    !expected.shift
        && (expected.key == "?"
            || (expected.key == "+" && !(expected.cmd || expected.ctrl || expected.alt)))
}

fn matches(action: Action, expected: &Chord, chord: &Chord) -> bool {
    // Plain tool letters also fire with Shift held; a tool spec that names Shift (`shift+v`) needs it.
    let tool_any_shift = matches!(action, Action::Tool(_)) && !expected.shift;
    expected.key == chord.key
        && expected.cmd == chord.cmd
        && expected.ctrl == chord.ctrl
        && expected.alt == chord.alt
        && (tool_any_shift || shifted_symbol(expected) || expected.shift == chord.shift)
}

/// Chords an open text/note editor keeps for itself (PureRef formatting, link, align, lists,
/// auto-size, format copy/paste, clear formatting, macOS Ctrl+H, font size `⇧⌘.`/`⇧⌘,`,
/// next/previous font `⌥⌘.`/`⌥⌘,`, indent `⌘⇥`/`⇧⌘⇥`, paste plain `⇧⌘V`; `#75,77,79`).
pub fn text_editor_owns(chord: &Chord) -> bool {
    let primary = chord.cmd || chord.ctrl;
    let key = chord.key.as_str();
    let plain_fmt = !chord.alt && !chord.shift && primary && matches!(key, "b" | "i" | "u" | "h" | "k" | "\\");
    let alt_shift = chord.alt && chord.shift && !chord.cmd && !chord.ctrl && matches!(key, "s" | "c" | "v");
    let shift_primary = !chord.alt && chord.shift && primary && matches!(key, "l" | "e" | "r" | "j" | "c" | "b" | "n" | "a" | "h" | "y");
    // Shift turns `.`/`,` into `>`/`<` on most layouts and macOS Option into `≥`/`≤`, so every spelling counts.
    let size_or_font = primary && (chord.shift != chord.alt) && matches!(key, "." | "," | ">" | "<" | "≥" | "≤");
    let indent = primary && !chord.alt && key == "tab";
    let paste_plain = primary && chord.shift && !chord.alt && key == "v";
    plain_fmt || alt_shift || shift_primary || size_or_font || indent || paste_plain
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
    let chord = &normalize_chord(chord);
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
///
/// When `state.draw_active` is true, [`action::KeyScope::Draw`] bindings are checked before
/// [`action::KeyScope::Canvas`]; otherwise Draw-scope bindings never match.
pub fn resolve_for_with(
    chord: &Chord,
    state: &State,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Option<Action> {
    let chord = &normalize_chord(chord);
    if state.editing_text && (!(chord.cmd || chord.ctrl || chord.alt || chord.key == "escape") || text_editor_owns(chord)) {
        return None;
    }
    let specs = action::specs();
    let resolve_scope = |scope: action::KeyScope| -> Option<Action> {
        // Pass 1: user overrides take precedence over default bindings.
        if !overrides.is_empty() {
            for spec in &specs {
                if action::key_scope(spec.action) != scope {
                    continue;
                }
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
            if action::key_scope(spec.action) != scope
                || overrides.contains_key(spec.action.id())
                || !action::enabled(spec.action, state)
            {
                continue;
            }
            for key in spec.keys {
                if parse_for(key, platform).is_some_and(|expected| matches(spec.action, &expected, chord)) {
                    return Some(spec.action);
                }
            }
        }
        None
    };
    if state.draw_active
        && let Some(found) = resolve_scope(action::KeyScope::Draw)
    {
        return Some(found);
    }
    resolve_scope(action::KeyScope::Canvas)
}

/// Return all other actions in the same [`action::KeyScope`] whose effective bindings conflict
/// with binding `spec` to `target`.
pub fn find_conflicts(
    target: Action,
    spec: &str,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Vec<Action> {
    let Some(candidate) = parse_for(spec, platform) else {
        return Vec::new();
    };
    let target_scope = action::key_scope(target);
    let mut conflicts = Vec::new();
    for other in action::specs() {
        if other.action == target || action::key_scope(other.action) != target_scope {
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

/// Return the actions in the *other* [`action::KeyScope`] that share `spec` with `target`.
///
/// They are not conflicts (each scope resolves on its own), but while a draw session is active the
/// Draw-scope binding wins, so the Canvas action is hidden there; the shortcuts sheet warns about it.
pub fn find_shadowed(
    target: Action,
    spec: &str,
    platform: Platform,
    overrides: &BTreeMap<String, Vec<String>>,
) -> Vec<Action> {
    let Some(candidate) = parse_for(spec, platform) else {
        return Vec::new();
    };
    let target_scope = action::key_scope(target);
    action::specs()
        .into_iter()
        .filter(|other| action::key_scope(other.action) != target_scope)
        .filter(|other| {
            effective_specs(other.action, overrides).iter().any(|other_key| {
                parse_for(other_key, platform).is_some_and(|expected| {
                    matches(other.action, &expected, &candidate) || matches(target, &candidate, &expected)
                })
            })
        })
        .map(|other| other.action)
        .collect()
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
        // Unicode uppercase for letters of any script, unless it grows (`ß` → `SS`).
        _ if is_letter_key(key) => {
            let upper = key.to_uppercase();
            if upper.chars().count() == 1 { upper } else { key.into() }
        }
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
                ShortcutEntry { label: "Move window", keys: &[K("Right drag")] },
                ShortcutEntry { label: "Open context menu", keys: &[K("Right click")] },
                ShortcutEntry { label: "Select / marquee", keys: &[K("Left click / drag")] },
                ShortcutEntry { label: tr_key("Zoom at cursor"), keys: &[K("Wheel"), S("/"), K("Pinch"), S("/"), K("LMB+Z")] },
                ShortcutEntry { label: tr_key("Pan canvas"), keys: &[K("Middle drag"), S("/"), K("⌥"), S("+"), K("Drag")] },
                ShortcutEntry { label: tr_key("Pan with wheel"), keys: &[K("⇧"), S("+"), K("Wheel")] },
                ShortcutEntry { label: "Focus image", keys: &[K("Space"), S("/"), K("Double-click")] },
                ShortcutEntry { label: "Focus prev / next image", keys: &[K("←"), S("/"), K("→")] },
                ShortcutEntry { label: "Focus canvas", keys: &[K("⌘Space"), S("/"), K("Home")] },
                ShortcutEntry { label: tr_key("Fit selection / board"), keys: &[K("0")] },
                ShortcutEntry { label: "Reset camera zoom (100%)", keys: &[K("⌘0")] },
                ShortcutEntry { label: tr_key("Reset camera"), keys: &[K("⇧⌘0")] },
                ShortcutEntry { label: tr_key("Zoom in / out"), keys: &[K("⌘+"), S("/"), K("⌘−")] },
                ShortcutEntry { label: tr_key("Move 1 / 10 pixels"), keys: &[K("⌥Arrow"), S("/"), K("⌥⇧Arrow")] },
                ShortcutEntry { label: "Rotate / snapped 15°", keys: &[K("LMB+⌘"), S("/"), K("LMB+⇧⌘")] },
                ShortcutEntry { label: "Scale / opacity drag", keys: &[K("LMB+⌥⌘"), S("/"), K("LMB+⌥⇧⌘")] },
                ShortcutEntry { label: "Flip drag", keys: &[K("LMB+⌥⇧")] },
                ShortcutEntry { label: "Crop / pan crop / zoom crop", keys: &[K("LMB+C"), S("/"), K("LMB+V"), S("/"), K("LMB+⇧V")] },
                ShortcutEntry { label: "Color code / coordinates", keys: &[K("LMB+S"), S("/"), K("LMB+D")] },
                ShortcutEntry { label: tr_key("Straight line (Draw tool)"), keys: &[K("⇧"), S("+"), K("Drag")] },
            ],
        },
        ShortcutSection {
            id: "modes",
            column: 0,
            title: tr_key("Modes & panels"),
            entries: &[
                ShortcutEntry { label: tr_key("Command palette"), keys: &[K("⇧⌘P"), S("/"), K("F3")] },
                ShortcutEntry { label: tr_key("Pin UI"), keys: &[K("⌘\\")] },
                ShortcutEntry { label: "Focus mode", keys: &[K("Tab")] },
                ShortcutEntry { label: "Overlay mode (assets only)", keys: &[K("⌘Y")] },
                ShortcutEntry { label: "Slideshow", keys: &[K("⌥S")] },
                ShortcutEntry { label: "Slideshow next / prev / play", keys: &[K("→"), S("/"), K("←"), S("/"), K("Space")] },
                ShortcutEntry { label: "Toggle grid", keys: &[K("G")] },
                ShortcutEntry { label: tr_key("Snap to grid"), keys: &[K("⇧G")] },
                ShortcutEntry { label: "Grid: none / dots / lines", keys: &[K("⌘1"), S("/"), K("⌘2"), S("/"), K("⌘3")] },
                ShortcutEntry { label: "Layers & pages", keys: &[K("⌘J")] },
                ShortcutEntry { label: tr_key("Properties"), keys: &[K("⌥I")] },
                ShortcutEntry { label: tr_key("Board comments"), keys: &[K("⌥⇧B")] },
                ShortcutEntry { label: crate::i18n::tr_key("Show minimap"), keys: &[K("M")] },
                ShortcutEntry { label: "Canvas grayscale", keys: &[K("⌥⌘G")] },
                ShortcutEntry { label: tr_key("Flip view horizontally"), keys: &[K("⌥H")] },
                ShortcutEntry { label: "Lock canvas", keys: &[K("⌘R")] },
                ShortcutEntry { label: "Transparent to mouse", keys: &[K("⌘T")] },
                ShortcutEntry { label: "Always on top / bottom", keys: &[K("⇧⌘A"), S("/"), K("⇧⌘B")] },
                ShortcutEntry { label: tr_key("Always on top of…"), keys: &[K("⌥⇧⌘A")] },
                ShortcutEntry { label: "Maximize / minimize", keys: &[K("⌘F"), S("/"), K("⌘M")] },
                ShortcutEntry { label: "Resize to selection", keys: &[K("⇧⌘R")] },
                ShortcutEntry { label: "Theme presets (1–7)", keys: &[K("⌥1"), S("–"), K("⌥7")] },
                ShortcutEntry { label: "App opacity − / +", keys: &[K("⇧⌘−"), S("/"), K("⇧⌘+")] },
                ShortcutEntry { label: "Help overlay", keys: &[K("⌃H")] },
                ShortcutEntry { label: "Shortcuts sheet", keys: &[K("?"), S("/"), K("F1")] },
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
                ShortcutEntry { label: tr_key("New text"), keys: &[K("⌘N")] },
                ShortcutEntry { label: tr_key("New board"), keys: &[K("⌘K")] },
                ShortcutEntry { label: tr_key("Rename board…"), keys: &[K("⇧F2")] },
                ShortcutEntry { label: "New tab / window", keys: &[K("⇧⌘N"), S("/"), K("⌥⇧⌘N")] },
                ShortcutEntry { label: tr_key("Move tab to new window"), keys: &[K("⌥⇧⌘T")] },
                ShortcutEntry { label: "Close tab / quit", keys: &[K("⌘W"), S("/"), K("⌘Q")] },
                ShortcutEntry { label: "Open board / images", keys: &[K("⌘L"), S("/"), K("⌘I")] },
                ShortcutEntry { label: tr_key("Add media URL…"), keys: &[K("⇧⌘U")] },
                ShortcutEntry { label: tr_key("Replace media…"), keys: &[K("⌥⇧⌘I")] },
                ShortcutEntry { label: "Open recent / location", keys: &[K("⇧⌘L"), S("/"), K("⌥⌘L")] },
                ShortcutEntry { label: tr_key("Open source URL"), keys: &[K("⇧⌘O")] },
                ShortcutEntry { label: tr_key("Your boards"), keys: &[K("⌥⌘B")] },
                ShortcutEntry { label: "Save / save a copy", keys: &[K("⌘S"), S("/"), K("⇧⌘S")] },
                ShortcutEntry { label: tr_key("Save image as…"), keys: &[K("⌥⇧⌘Z")] },
                ShortcutEntry { label: tr_key("Save original…"), keys: &[K("⌥⇧⌘O")] },
                ShortcutEntry { label: "Export scene / selection", keys: &[K("⌘E"), S("/"), K("⇧⌘E")] },
                ShortcutEntry { label: tr_key("Export SVG…"), keys: &[K("⌥⇧⌘E")] },
                ShortcutEntry { label: tr_key("Export PureRef (.pur)…"), keys: &[K("⌥⇧⌘P")] },
                ShortcutEntry { label: "Export PureRef 1.x scene…", keys: &[K("⌥⇧⌘L")] },
                ShortcutEntry { label: tr_key("Export board folder…"), keys: &[K("⌥⇧⌘F")] },
                ShortcutEntry { label: "Export scene / images dialog", keys: &[K("⌥⇧⌘W"), S("/"), K("⌥⇧⌘G")] },
                ShortcutEntry { label: "Export all / selected images", keys: &[K("⌥⌘I"), S("/"), K("⇧⌘I")] },
                ShortcutEntry { label: "Optimize canvas / pack all", keys: &[K("⌘O"), S("/"), K("⌥⌘P")] },
                ShortcutEntry { label: tr_key("Release image cache"), keys: &[K("⇧⌘K")] },
                ShortcutEntry { label: tr_key("Clean up unused media"), keys: &[K("⌥⇧⌘U")] },
                ShortcutEntry { label: "Manage / relink images", keys: &[K("⇧⌘J"), S("/"), K("⌥⇧⌘R")] },
                ShortcutEntry { label: tr_key("Share…"), keys: &[K("⌥⇧⌘S")] },
                ShortcutEntry { label: tr_key("Join a board…"), keys: &[K("⌥⇧⌘J")] },
                ShortcutEntry { label: tr_key("Capture screen region"), keys: &[K("⇧⌘X")] },
                ShortcutEntry { label: tr_key("Settings"), keys: &[K("⌘U"), S("/"), K("⌘,")] },
            ],
        },
        ShortcutSection {
            id: "edit",
            column: 1,
            title: tr_key("Edit & transform"),
            entries: &[
                ShortcutEntry { label: tr_key("Undo / redo"), keys: &[K("⌘Z"), S("/"), K("⇧⌘Z")] },
                ShortcutEntry { label: tr_key("Cut / copy / paste"), keys: &[K("⌘X"), K("⌘C"), K("⌘V")] },
                ShortcutEntry { label: tr_key("Copy as image"), keys: &[K("⌥⇧⌘M")] },
                ShortcutEntry { label: tr_key("Copy image"), keys: &[K("⌥⇧⌘K")] },
                ShortcutEntry { label: "Copy as file", keys: &[K("⌥⇧⌘X")] },
                ShortcutEntry { label: tr_key("Duplicate / select all"), keys: &[K("⌘D"), S("/"), K("⌘A")] },
                ShortcutEntry { label: tr_key("Select duplicates"), keys: &[K("⌥⇧⌘D")] },
                ShortcutEntry { label: "Select rect / ellipse / lasso", keys: &[K("⇧1"), S("/"), K("⇧2"), S("/"), K("⇧3")] },
                ShortcutEntry { label: "Rename…", keys: &[K("F2")] },
                ShortcutEntry { label: tr_key("Group / ungroup"), keys: &[K("⌘G"), S("/"), K("⇧⌘G")] },
                ShortcutEntry { label: "Parent items", keys: &[K("P")] },
                ShortcutEntry { label: "Attach / detach ink", keys: &[K("⌥⇧P"), S("/"), K("⌥⇧D")] },
                ShortcutEntry { label: "Attach note", keys: &[K("⌥⇧J")] },
                ShortcutEntry { label: "Send to front / back", keys: &[K("↑"), S("/"), K("↓")] },
                ShortcutEntry { label: tr_key("Bring forward / back"), keys: &[K("⌘]"), S("/"), K("⌘[")] },
                ShortcutEntry { label: tr_key("Comments & highlights"), keys: &[K("⌥C")] },
                ShortcutEntry { label: tr_key("Lock / unlock"), keys: &[K("⌥L")] },
                ShortcutEntry { label: "Lock group", keys: &[K("⌥⇧L")] },
                ShortcutEntry { label: tr_key("Grayscale / pixel-art sharp"), keys: &[K("⌥G"), S("/"), K("⌥T")] },
                ShortcutEntry { label: tr_key("Auto Levels"), keys: &[K("⌥⇧A")] },
                ShortcutEntry { label: tr_key("Reset adjustments"), keys: &[K("⌥⇧R")] },
                ShortcutEntry { label: tr_key("White balance eyedropper"), keys: &[K("⌥⇧W")] },
                ShortcutEntry { label: tr_key("Flip horizontal / vertical"), keys: &[K("⌥⇧H"), S("/"), K("⌥⇧V")] },
                ShortcutEntry { label: tr_key("Rotate 90° left / right"), keys: &[K("⌥["), S("/"), K("⌥]")] },
                ShortcutEntry { label: tr_key("Reset rotation"), keys: &[K("⌥R")] },
                ShortcutEntry { label: tr_key("Reset to raw size"), keys: &[K("⌥0")] },
                ShortcutEntry { label: tr_key("Keep aspect ratio"), keys: &[K("⌥A")] },
                ShortcutEntry { label: "Match width / height / area", keys: &[K("⌥⇧⌘→"), S("/"), K("⌥⇧⌘←"), S("/"), K("⌥⇧⌘H")] },
                ShortcutEntry { label: tr_key("Crop image / reset crop"), keys: &[K("⌥⇧⌘C"), S("/"), K("⇧⌘C")] },
                ShortcutEntry { label: "Crop rect / ellipse / lasso", keys: &[K("⌥⇧⌘1"), S("/"), K("⌥⇧⌘2"), S("/"), K("⌥⇧⌘3")] },
                ShortcutEntry { label: tr_key("Reset transform"), keys: &[K("⇧⌘T")] },
            ],
        },
        ShortcutSection {
            id: "organize",
            column: 2,
            title: tr_key("Arrange"),
            entries: &[
                ShortcutEntry { label: tr_key("Smart fit"), keys: &[K("⌘P")] },
                ShortcutEntry { label: tr_key("Justified rows"), keys: &[K("⌥⌘J")] },
                ShortcutEntry { label: tr_key("Pack selection"), keys: &[K("⌥⌘K")] },
                ShortcutEntry { label: tr_key("Stack"), keys: &[K("⌥⌘S")] },
                ShortcutEntry { label: tr_key("Grid"), keys: &[K("⌥⌘M")] },
                ShortcutEntry { label: tr_key("Row"), keys: &[K("⌥⌘X")] },
                ShortcutEntry { label: tr_key("Column"), keys: &[K("⌥⌘Y")] },
                ShortcutEntry { label: tr_key("Inside frame"), keys: &[K("⌥⌘F")] },
                ShortcutEntry { label: tr_key("Sort by colour"), keys: &[K("⌥⌘C")] },
                ShortcutEntry { label: tr_key("Sort by name"), keys: &[K("⌥⌘N")] },
                ShortcutEntry { label: tr_key("Sort by path"), keys: &[K("⌥⌘D")] },
                ShortcutEntry { label: tr_key("Sort by order"), keys: &[K("⌥⌘O")] },
                ShortcutEntry { label: tr_key("Sort by date added"), keys: &[K("⌥⌘A")] },
                ShortcutEntry { label: tr_key("Shuffle"), keys: &[K("⌥⌘R")] },
                ShortcutEntry { label: tr_key("Reverse order"), keys: &[K("⌥⌘V")] },
                ShortcutEntry { label: tr_key("Align left"), keys: &[K("⌘←")] },
                ShortcutEntry { label: tr_key("Align right"), keys: &[K("⌘→")] },
                ShortcutEntry { label: tr_key("Align top"), keys: &[K("⌘↑")] },
                ShortcutEntry { label: tr_key("Align bottom"), keys: &[K("⌘↓")] },
                ShortcutEntry { label: tr_key("Centre horizontally"), keys: &[K("⇧⌘H")] },
                ShortcutEntry { label: tr_key("Centre vertically"), keys: &[K("⇧⌘V")] },
                ShortcutEntry { label: tr_key("Distribute horizontally"), keys: &[K("⌥⇧⌘↑")] },
                ShortcutEntry { label: tr_key("Distribute vertically"), keys: &[K("⌥⇧⌘↓")] },
                ShortcutEntry { label: tr_key("Equal height"), keys: &[K("⌥⌘←")] },
                ShortcutEntry { label: tr_key("Equal width"), keys: &[K("⌥⌘→")] },
                ShortcutEntry { label: tr_key("Equal size"), keys: &[K("⌥⌘↑")] },
                ShortcutEntry { label: tr_key("Equal area"), keys: &[K("⌥⌘E")] },
                ShortcutEntry { label: tr_key("Equal scale"), keys: &[K("⌥⌘↓")] },
                ShortcutEntry { label: tr_key("Normalize from first"), keys: &[K("⌥⌘T")] },
            ],
        },
        ShortcutSection {
            id: "tools",
            column: 2,
            title: tr_key("Tools"),
            entries: &[
                ShortcutEntry { label: tr_key("Select"), keys: &[K("⇧V")] },
                ShortcutEntry { label: tr_key("Hand (pan)"), keys: &[K("H")] },
                ShortcutEntry { label: tr_key("Text"), keys: &[K("T")] },
                ShortcutEntry { label: tr_key("Sticky note"), keys: &[K("N")] },
                ShortcutEntry { label: tr_key("Colour swatch"), keys: &[K("⇧S")] },
                ShortcutEntry { label: tr_key("Tag chip"), keys: &[K("K")] },
                ShortcutEntry { label: tr_key("Table"), keys: &[K("B")] },
                ShortcutEntry { label: tr_key("Reaction sticker"), keys: &[K("E")] },
                ShortcutEntry { label: tr_key("Rectangle"), keys: &[K("R")] },
                ShortcutEntry { label: tr_key("Ellipse"), keys: &[K("O")] },
                ShortcutEntry { label: tr_key("Draw"), keys: &[K("⇧⌘D")] },
                ShortcutEntry { label: tr_key("Connector"), keys: &[K("⇧C")] },
                ShortcutEntry { label: tr_key("Frame"), keys: &[K("F")] },
                ShortcutEntry { label: tr_key("Page"), keys: &[K("A")] },
                ShortcutEntry { label: tr_key("Eyedropper"), keys: &[K("I")] },
            ],
        },
        ShortcutSection {
            id: "draw",
            column: 2,
            title: tr_key("Draw mode"),
            entries: &[
                ShortcutEntry { label: "Draw / cancel", keys: &[K("⇧⌘D"), S("/"), K("Esc")] },
                ShortcutEntry { label: tr_key("Pen color"), keys: &[K("⌘T")] },
                ShortcutEntry { label: tr_key("Pen"), keys: &[K("D")] },
                ShortcutEntry { label: tr_key("Sketch"), keys: &[K("S")] },
                ShortcutEntry { label: tr_key("Highlighter"), keys: &[K("Y")] },
                ShortcutEntry { label: tr_key("Eraser"), keys: &[K("E")] },
                ShortcutEntry { label: tr_key("Line"), keys: &[K("L")] },
                ShortcutEntry { label: tr_key("Arrow"), keys: &[K("A")] },
                ShortcutEntry { label: tr_key("Rectangle"), keys: &[K("R")] },
                ShortcutEntry { label: tr_key("Rounded rectangle"), keys: &[K("U")] },
                ShortcutEntry { label: tr_key("Ellipse"), keys: &[K("C")] },
                ShortcutEntry { label: tr_key("Speech bubble"), keys: &[K("B")] },
                ShortcutEntry { label: tr_key("Star"), keys: &[K("T")] },
                ShortcutEntry { label: tr_key("Polygon"), keys: &[K("P")] },
                ShortcutEntry { label: tr_key("Solid pen"), keys: &[K("1")] },
                ShortcutEntry { label: tr_key("Dotted pen"), keys: &[K("2")] },
                ShortcutEntry { label: tr_key("Arrow pen"), keys: &[K("3")] },
                ShortcutEntry { label: "Fine liner / brush / marker", keys: &[K("4"), S("/"), K("5"), S("/"), K("6")] },
                ShortcutEntry { label: "Small / medium / large pen", keys: &[K("7"), S("/"), K("8"), S("/"), K("9")] },
            ],
        },
        ShortcutSection {
            id: "components",
            column: 2,
            title: "Note editing & items",
            entries: &[
                ShortcutEntry { label: "Edit item / finish", keys: &[K("↵"), S("/"), K("Esc")] },
                ShortcutEntry { label: "Bold / italic / underline", keys: &[K("⌘B"), K("⌘I"), K("⌘U")] },
                ShortcutEntry { label: "Strikethrough / insert link", keys: &[K("⌥⇧S"), S("/"), K("⌘K")] },
                ShortcutEntry { label: "Align left / centre / right / justify", keys: &[K("⇧⌘L"), K("E"), K("R"), K("J")] },
                ShortcutEntry { label: "Font size up / down", keys: &[K("⇧⌘."), S("/"), K("⇧⌘,")] },
                ShortcutEntry { label: "Next / previous font", keys: &[K("⌥⌘."), S("/"), K("⌥⌘,")] },
                ShortcutEntry { label: "Indent / outdent", keys: &[K("⌘⇥"), S("/"), K("⇧⌘⇥")] },
                ShortcutEntry { label: "Checklist / bulleted / numbered list", keys: &[K("⇧⌘C"), S("/"), K("⇧⌘B"), S("/"), K("⇧⌘N")] },
                ShortcutEntry { label: "Highlight / note style", keys: &[K("⇧⌘H"), S("/"), K("⇧⌘Y")] },
                ShortcutEntry { label: "Auto-size note", keys: &[K("⇧⌘A")] },
                ShortcutEntry { label: "Copy / paste formatting", keys: &[K("⌥⇧C"), S("/"), K("⌥⇧V")] },
                ShortcutEntry { label: "Clear formatting", keys: &[K("⌘\\")] },
                ShortcutEntry { label: "Paste without formatting", keys: &[K("⇧⌘V")] },
                ShortcutEntry { label: tr_key("Open media player"), keys: &[K("⇧P"), S("/"), K("Double-click")] },
                ShortcutEntry { label: "Media play / pause", keys: &[K("⇧Space")] },
                ShortcutEntry { label: "Prev / next frame", keys: &[K("⇧←"), S("/"), K("⇧→")] },
                ShortcutEntry { label: "Copy frame", keys: &[K("⌥⇧⌘Y")] },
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
                ShortcutEntry { label: "Move window", keys: &[K("Right drag")] },
                ShortcutEntry { label: "Open context menu", keys: &[K("Right click")] },
                ShortcutEntry { label: "Select / marquee", keys: &[K("Left click / drag")] },
                ShortcutEntry { label: tr_key("Zoom at cursor"), keys: &[K("Wheel"), S("/"), K("Pinch"), S("/"), K("LMB+Z")] },
                ShortcutEntry { label: tr_key("Pan canvas"), keys: &[K("Middle drag"), S("/"), K("Alt"), S("+"), K("Drag")] },
                ShortcutEntry { label: tr_key("Pan with wheel"), keys: &[K("Shift"), S("+"), K("Wheel")] },
                ShortcutEntry { label: "Focus image", keys: &[K("Space"), S("/"), K("Double-click")] },
                ShortcutEntry { label: "Focus prev / next image", keys: &[K("←"), S("/"), K("→")] },
                ShortcutEntry { label: "Focus canvas", keys: &[K("Ctrl+Space"), S("/"), K("Home")] },
                ShortcutEntry { label: tr_key("Fit selection / board"), keys: &[K("0")] },
                ShortcutEntry { label: "Reset camera zoom (100%)", keys: &[K("Ctrl+0")] },
                ShortcutEntry { label: tr_key("Reset camera"), keys: &[K("Ctrl+Shift+0")] },
                ShortcutEntry { label: tr_key("Zoom in / out"), keys: &[K("Ctrl++"), S("/"), K("Ctrl+-")] },
                ShortcutEntry { label: tr_key("Move 1 / 10 pixels"), keys: &[K("Alt+Arrow"), S("/"), K("Alt+Shift+Arrow")] },
                ShortcutEntry { label: "Rotate / snapped 15°", keys: &[K("LMB+Ctrl"), S("/"), K("LMB+Ctrl+Shift")] },
                ShortcutEntry { label: "Scale / opacity drag", keys: &[K("LMB+Ctrl+Alt"), S("/"), K("LMB+Ctrl+Alt+Shift")] },
                ShortcutEntry { label: "Flip drag", keys: &[K("LMB+Alt+Shift")] },
                ShortcutEntry { label: "Crop / pan crop / zoom crop", keys: &[K("LMB+C"), S("/"), K("LMB+V"), S("/"), K("LMB+Shift+V")] },
                ShortcutEntry { label: "Color code / coordinates", keys: &[K("LMB+S"), S("/"), K("LMB+D")] },
                ShortcutEntry { label: tr_key("Straight line (Draw tool)"), keys: &[K("Shift"), S("+"), K("Drag")] },
            ],
        },
        ShortcutSection {
            id: "modes",
            column: 0,
            title: tr_key("Modes & panels"),
            entries: &[
                ShortcutEntry { label: tr_key("Command palette"), keys: &[K("Ctrl+Shift+P"), S("/"), K("F3")] },
                ShortcutEntry { label: tr_key("Pin UI"), keys: &[K("Ctrl+\\")] },
                ShortcutEntry { label: "Focus mode", keys: &[K("Tab")] },
                ShortcutEntry { label: tr_key("Next tab"), keys: &[K("Ctrl+Tab"), S("/"), K("Ctrl+PgDn")] },
                ShortcutEntry { label: tr_key("Previous tab"), keys: &[K("Ctrl+Shift+Tab"), S("/"), K("Ctrl+PgUp")] },
                ShortcutEntry { label: "Overlay mode (assets only)", keys: &[K("Ctrl+Y")] },
                ShortcutEntry { label: "Slideshow", keys: &[K("Alt+S")] },
                ShortcutEntry { label: "Slideshow next / prev / play", keys: &[K("→"), S("/"), K("←"), S("/"), K("Space")] },
                ShortcutEntry { label: "Toggle grid", keys: &[K("G")] },
                ShortcutEntry { label: tr_key("Snap to grid"), keys: &[K("Shift+G")] },
                ShortcutEntry { label: "Grid: none / dots / lines", keys: &[K("Ctrl+1"), S("/"), K("Ctrl+2"), S("/"), K("Ctrl+3")] },
                ShortcutEntry { label: "Layers & pages", keys: &[K("Ctrl+J")] },
                ShortcutEntry { label: tr_key("Properties"), keys: &[K("Alt+I")] },
                ShortcutEntry { label: tr_key("Board comments"), keys: &[K("Alt+Shift+B")] },
                ShortcutEntry { label: crate::i18n::tr_key("Show minimap"), keys: &[K("M")] },
                ShortcutEntry { label: "Canvas grayscale", keys: &[K("Ctrl+Alt+G")] },
                ShortcutEntry { label: tr_key("Flip view horizontally"), keys: &[K("Alt+H")] },
                ShortcutEntry { label: "Lock canvas", keys: &[K("Ctrl+R")] },
                ShortcutEntry { label: "Transparent to mouse", keys: &[K("Ctrl+T")] },
                ShortcutEntry { label: "Always on top / bottom", keys: &[K("Ctrl+Shift+A"), S("/"), K("Ctrl+Shift+B")] },
                ShortcutEntry { label: tr_key("Always on top of…"), keys: &[K("Ctrl+Alt+Shift+A")] },
                ShortcutEntry { label: "Maximize / minimize", keys: &[K("Ctrl+F"), S("/"), K("Ctrl+M")] },
                ShortcutEntry { label: "Resize to selection", keys: &[K("Ctrl+Shift+R")] },
                ShortcutEntry { label: "Theme presets (1–7)", keys: &[K("Alt+1"), S("–"), K("Alt+7")] },
                ShortcutEntry { label: "App opacity - / +", keys: &[K("Ctrl+Shift+-"), S("/"), K("Ctrl+Shift++")] },
                ShortcutEntry { label: "Help overlay", keys: &[K("Ctrl+H")] },
                ShortcutEntry { label: "Shortcuts sheet", keys: &[K("?"), S("/"), K("F1")] },
                ShortcutEntry { label: crate::i18n::tr_key("Close top layer / deselect"), keys: &[K("Esc")] },
            ],
        },
        ShortcutSection {
            id: "files",
            column: 1,
            title: tr_key("Files & boards"),
            entries: &[
                ShortcutEntry { label: tr_key("New text"), keys: &[K("Ctrl+N")] },
                ShortcutEntry { label: tr_key("New board"), keys: &[K("Ctrl+K")] },
                ShortcutEntry { label: tr_key("Rename board…"), keys: &[K("Shift+F2")] },
                ShortcutEntry { label: "New tab / window", keys: &[K("Ctrl+Shift+N"), S("/"), K("Ctrl+Alt+Shift+N")] },
                ShortcutEntry { label: tr_key("Move tab to new window"), keys: &[K("Ctrl+Alt+Shift+T")] },
                ShortcutEntry { label: "Close tab / quit", keys: &[K("Ctrl+W"), S("/"), K("Ctrl+Q")] },
                ShortcutEntry { label: "Open board / images", keys: &[K("Ctrl+L"), S("/"), K("Ctrl+I")] },
                ShortcutEntry { label: tr_key("Add media URL…"), keys: &[K("Ctrl+Shift+U")] },
                ShortcutEntry { label: tr_key("Replace media…"), keys: &[K("Ctrl+Alt+Shift+I")] },
                ShortcutEntry { label: "Open recent / location", keys: &[K("Ctrl+Shift+L"), S("/"), K("Ctrl+Alt+L")] },
                ShortcutEntry { label: tr_key("Open source URL"), keys: &[K("Ctrl+Shift+O")] },
                ShortcutEntry { label: tr_key("Your boards"), keys: &[K("Ctrl+Alt+B")] },
                ShortcutEntry { label: "Save / save a copy", keys: &[K("Ctrl+S"), S("/"), K("Ctrl+Shift+S")] },
                ShortcutEntry { label: tr_key("Save image as…"), keys: &[K("Ctrl+Alt+Shift+Z")] },
                ShortcutEntry { label: tr_key("Save original…"), keys: &[K("Ctrl+Alt+Shift+O")] },
                ShortcutEntry { label: "Export scene / selection", keys: &[K("Ctrl+E"), S("/"), K("Ctrl+Shift+E")] },
                ShortcutEntry { label: tr_key("Export SVG…"), keys: &[K("Ctrl+Alt+Shift+E")] },
                ShortcutEntry { label: tr_key("Export PureRef (.pur)…"), keys: &[K("Ctrl+Alt+Shift+P")] },
                ShortcutEntry { label: "Export PureRef 1.x scene…", keys: &[K("Ctrl+Alt+Shift+L")] },
                ShortcutEntry { label: tr_key("Export board folder…"), keys: &[K("Ctrl+Alt+Shift+F")] },
                ShortcutEntry { label: "Export scene / images dialog", keys: &[K("Ctrl+Alt+Shift+W"), S("/"), K("Ctrl+Alt+Shift+G")] },
                ShortcutEntry { label: "Export all / selected images", keys: &[K("Ctrl+Alt+I"), S("/"), K("Ctrl+Shift+I")] },
                ShortcutEntry { label: "Optimize canvas / pack all", keys: &[K("Ctrl+O"), S("/"), K("Ctrl+Alt+P")] },
                ShortcutEntry { label: tr_key("Release image cache"), keys: &[K("Ctrl+Shift+K")] },
                ShortcutEntry { label: tr_key("Clean up unused media"), keys: &[K("Ctrl+Alt+Shift+U")] },
                ShortcutEntry { label: "Manage / relink images", keys: &[K("Ctrl+Shift+J"), S("/"), K("Ctrl+Alt+Shift+R")] },
                ShortcutEntry { label: tr_key("Share…"), keys: &[K("Ctrl+Alt+Shift+S")] },
                ShortcutEntry { label: tr_key("Join a board…"), keys: &[K("Ctrl+Alt+Shift+J")] },
                ShortcutEntry { label: tr_key("Capture screen region"), keys: &[K("Ctrl+Shift+X")] },
                ShortcutEntry { label: tr_key("Settings"), keys: &[K("Ctrl+U"), S("/"), K("Ctrl+,")] },
            ],
        },
        ShortcutSection {
            id: "edit",
            column: 1,
            title: tr_key("Edit & transform"),
            entries: &[
                ShortcutEntry { label: tr_key("Undo / redo"), keys: &[K("Ctrl+Z"), S("/"), K("Ctrl+Shift+Z")] },
                ShortcutEntry { label: tr_key("Cut / copy / paste"), keys: &[K("Ctrl+X"), K("Ctrl+C"), K("Ctrl+V")] },
                ShortcutEntry { label: tr_key("Copy as image"), keys: &[K("Ctrl+Alt+Shift+M")] },
                ShortcutEntry { label: tr_key("Copy image"), keys: &[K("Ctrl+Alt+Shift+K")] },
                ShortcutEntry { label: "Copy as file", keys: &[K("Ctrl+Alt+Shift+X")] },
                ShortcutEntry { label: tr_key("Duplicate / select all"), keys: &[K("Ctrl+D"), S("/"), K("Ctrl+A")] },
                ShortcutEntry { label: tr_key("Select duplicates"), keys: &[K("Ctrl+Alt+Shift+D")] },
                ShortcutEntry { label: "Select rect / ellipse / lasso", keys: &[K("Shift+1"), S("/"), K("Shift+2"), S("/"), K("Shift+3")] },
                ShortcutEntry { label: "Rename…", keys: &[K("F2")] },
                ShortcutEntry { label: tr_key("Group / ungroup"), keys: &[K("Ctrl+G"), S("/"), K("Ctrl+Shift+G")] },
                ShortcutEntry { label: "Parent items", keys: &[K("P")] },
                ShortcutEntry { label: "Attach / detach ink", keys: &[K("Alt+Shift+P"), S("/"), K("Alt+Shift+D")] },
                ShortcutEntry { label: "Attach note", keys: &[K("Alt+Shift+J")] },
                ShortcutEntry { label: "Send to front / back", keys: &[K("↑"), S("/"), K("↓")] },
                ShortcutEntry { label: tr_key("Bring forward / back"), keys: &[K("Ctrl+]"), S("/"), K("Ctrl+[")] },
                ShortcutEntry { label: tr_key("Comments & highlights"), keys: &[K("Alt+C")] },
                ShortcutEntry { label: tr_key("Lock / unlock"), keys: &[K("Alt+L")] },
                ShortcutEntry { label: "Lock group", keys: &[K("Alt+Shift+L")] },
                ShortcutEntry { label: tr_key("Grayscale / pixel-art sharp"), keys: &[K("Alt+G"), S("/"), K("Alt+T")] },
                ShortcutEntry { label: tr_key("Auto Levels"), keys: &[K("Alt+Shift+A")] },
                ShortcutEntry { label: tr_key("Reset adjustments"), keys: &[K("Alt+Shift+R")] },
                ShortcutEntry { label: tr_key("White balance eyedropper"), keys: &[K("Alt+Shift+W")] },
                ShortcutEntry { label: tr_key("Flip horizontal / vertical"), keys: &[K("Alt+Shift+H"), S("/"), K("Alt+Shift+V")] },
                ShortcutEntry { label: tr_key("Rotate 90° left / right"), keys: &[K("Alt+["), S("/"), K("Alt+]")] },
                ShortcutEntry { label: tr_key("Reset rotation"), keys: &[K("Alt+R")] },
                ShortcutEntry { label: tr_key("Reset to raw size"), keys: &[K("Alt+0")] },
                ShortcutEntry { label: tr_key("Keep aspect ratio"), keys: &[K("Alt+A")] },
                ShortcutEntry { label: "Match width / height / area", keys: &[K("Ctrl+Alt+Shift+→"), S("/"), K("Ctrl+Alt+Shift+←"), S("/"), K("Ctrl+Alt+Shift+H")] },
                ShortcutEntry { label: tr_key("Crop image / reset crop"), keys: &[K("Ctrl+Alt+Shift+C"), S("/"), K("Ctrl+Shift+C")] },
                ShortcutEntry { label: "Crop rect / ellipse / lasso", keys: &[K("Ctrl+Alt+Shift+1"), S("/"), K("Ctrl+Alt+Shift+2"), S("/"), K("Ctrl+Alt+Shift+3")] },
                ShortcutEntry { label: tr_key("Reset transform"), keys: &[K("Ctrl+Shift+T")] },
            ],
        },
        ShortcutSection {
            id: "organize",
            column: 2,
            title: tr_key("Arrange"),
            entries: &[
                ShortcutEntry { label: tr_key("Smart fit"), keys: &[K("Ctrl+P")] },
                ShortcutEntry { label: tr_key("Justified rows"), keys: &[K("Ctrl+Alt+J")] },
                ShortcutEntry { label: tr_key("Pack selection"), keys: &[K("Ctrl+Alt+K")] },
                ShortcutEntry { label: tr_key("Stack"), keys: &[K("Ctrl+Alt+S")] },
                ShortcutEntry { label: tr_key("Grid"), keys: &[K("Ctrl+Alt+M")] },
                ShortcutEntry { label: tr_key("Row"), keys: &[K("Ctrl+Alt+X")] },
                ShortcutEntry { label: tr_key("Column"), keys: &[K("Ctrl+Alt+Y")] },
                ShortcutEntry { label: tr_key("Inside frame"), keys: &[K("Ctrl+Alt+F")] },
                ShortcutEntry { label: tr_key("Sort by colour"), keys: &[K("Ctrl+Alt+C")] },
                ShortcutEntry { label: tr_key("Sort by name"), keys: &[K("Ctrl+Alt+N")] },
                ShortcutEntry { label: tr_key("Sort by path"), keys: &[K("Ctrl+Alt+D")] },
                ShortcutEntry { label: tr_key("Sort by order"), keys: &[K("Ctrl+Alt+O")] },
                ShortcutEntry { label: tr_key("Sort by date added"), keys: &[K("Ctrl+Alt+A")] },
                ShortcutEntry { label: tr_key("Shuffle"), keys: &[K("Ctrl+Alt+R")] },
                ShortcutEntry { label: tr_key("Reverse order"), keys: &[K("Ctrl+Alt+V")] },
                ShortcutEntry { label: tr_key("Align left"), keys: &[K("Ctrl+←")] },
                ShortcutEntry { label: tr_key("Align right"), keys: &[K("Ctrl+→")] },
                ShortcutEntry { label: tr_key("Align top"), keys: &[K("Ctrl+↑")] },
                ShortcutEntry { label: tr_key("Align bottom"), keys: &[K("Ctrl+↓")] },
                ShortcutEntry { label: tr_key("Centre horizontally"), keys: &[K("Ctrl+Shift+H")] },
                ShortcutEntry { label: tr_key("Centre vertically"), keys: &[K("Ctrl+Shift+V")] },
                ShortcutEntry { label: tr_key("Distribute horizontally"), keys: &[K("Ctrl+Alt+Shift+↑")] },
                ShortcutEntry { label: tr_key("Distribute vertically"), keys: &[K("Ctrl+Alt+Shift+↓")] },
                ShortcutEntry { label: tr_key("Equal height"), keys: &[K("Ctrl+Alt+←")] },
                ShortcutEntry { label: tr_key("Equal width"), keys: &[K("Ctrl+Alt+→")] },
                ShortcutEntry { label: tr_key("Equal size"), keys: &[K("Ctrl+Alt+↑")] },
                ShortcutEntry { label: tr_key("Equal area"), keys: &[K("Ctrl+Alt+E")] },
                ShortcutEntry { label: tr_key("Equal scale"), keys: &[K("Ctrl+Alt+↓")] },
                ShortcutEntry { label: tr_key("Normalize from first"), keys: &[K("Ctrl+Alt+T")] },
            ],
        },
        ShortcutSection {
            id: "tools",
            column: 2,
            title: tr_key("Tools"),
            entries: &[
                ShortcutEntry { label: tr_key("Select"), keys: &[K("Shift+V")] },
                ShortcutEntry { label: tr_key("Hand (pan)"), keys: &[K("H")] },
                ShortcutEntry { label: tr_key("Text"), keys: &[K("T")] },
                ShortcutEntry { label: tr_key("Sticky note"), keys: &[K("N")] },
                ShortcutEntry { label: tr_key("Colour swatch"), keys: &[K("Shift+S")] },
                ShortcutEntry { label: tr_key("Tag chip"), keys: &[K("K")] },
                ShortcutEntry { label: tr_key("Table"), keys: &[K("B")] },
                ShortcutEntry { label: tr_key("Reaction sticker"), keys: &[K("E")] },
                ShortcutEntry { label: tr_key("Rectangle"), keys: &[K("R")] },
                ShortcutEntry { label: tr_key("Ellipse"), keys: &[K("O")] },
                ShortcutEntry { label: tr_key("Draw"), keys: &[K("Ctrl+Shift+D")] },
                ShortcutEntry { label: tr_key("Connector"), keys: &[K("Shift+C")] },
                ShortcutEntry { label: tr_key("Frame"), keys: &[K("F")] },
                ShortcutEntry { label: tr_key("Page"), keys: &[K("A")] },
                ShortcutEntry { label: tr_key("Eyedropper"), keys: &[K("I")] },
            ],
        },
        ShortcutSection {
            id: "draw",
            column: 2,
            title: tr_key("Draw mode"),
            entries: &[
                ShortcutEntry { label: "Draw / cancel", keys: &[K("Ctrl+Shift+D"), S("/"), K("Esc")] },
                ShortcutEntry { label: tr_key("Pen color"), keys: &[K("Ctrl+T")] },
                ShortcutEntry { label: tr_key("Pen"), keys: &[K("D")] },
                ShortcutEntry { label: tr_key("Sketch"), keys: &[K("S")] },
                ShortcutEntry { label: tr_key("Highlighter"), keys: &[K("Y")] },
                ShortcutEntry { label: tr_key("Eraser"), keys: &[K("E")] },
                ShortcutEntry { label: tr_key("Line"), keys: &[K("L")] },
                ShortcutEntry { label: tr_key("Arrow"), keys: &[K("A")] },
                ShortcutEntry { label: tr_key("Rectangle"), keys: &[K("R")] },
                ShortcutEntry { label: tr_key("Rounded rectangle"), keys: &[K("U")] },
                ShortcutEntry { label: tr_key("Ellipse"), keys: &[K("C")] },
                ShortcutEntry { label: tr_key("Speech bubble"), keys: &[K("B")] },
                ShortcutEntry { label: tr_key("Star"), keys: &[K("T")] },
                ShortcutEntry { label: tr_key("Polygon"), keys: &[K("P")] },
                ShortcutEntry { label: tr_key("Solid pen"), keys: &[K("1")] },
                ShortcutEntry { label: tr_key("Dotted pen"), keys: &[K("2")] },
                ShortcutEntry { label: tr_key("Arrow pen"), keys: &[K("3")] },
                ShortcutEntry { label: "Fine liner / brush / marker", keys: &[K("4"), S("/"), K("5"), S("/"), K("6")] },
                ShortcutEntry { label: "Small / medium / large pen", keys: &[K("7"), S("/"), K("8"), S("/"), K("9")] },
            ],
        },
        ShortcutSection {
            id: "components",
            column: 2,
            title: "Note editing & items",
            entries: &[
                ShortcutEntry { label: "Edit item / finish", keys: &[K("Return"), S("/"), K("Esc")] },
                ShortcutEntry { label: "Bold / italic / underline", keys: &[K("Ctrl+B"), K("Ctrl+I"), K("Ctrl+U")] },
                ShortcutEntry { label: "Strikethrough / insert link", keys: &[K("Alt+Shift+S"), S("/"), K("Ctrl+K")] },
                ShortcutEntry { label: "Align left / centre / right / justify", keys: &[K("Ctrl+Shift+L"), K("E"), K("R"), K("J")] },
                ShortcutEntry { label: "Font size up / down", keys: &[K("Ctrl+Shift+."), S("/"), K("Ctrl+Shift+,")] },
                ShortcutEntry { label: "Next / previous font", keys: &[K("Ctrl+Alt+."), S("/"), K("Ctrl+Alt+,")] },
                ShortcutEntry { label: "Indent / outdent", keys: &[K("Ctrl+Tab"), S("/"), K("Ctrl+Shift+Tab")] },
                ShortcutEntry { label: "Checklist / bulleted / numbered list", keys: &[K("Ctrl+Shift+C"), S("/"), K("Ctrl+Shift+B"), S("/"), K("Ctrl+Shift+N")] },
                ShortcutEntry { label: "Highlight / note style", keys: &[K("Ctrl+Shift+H"), S("/"), K("Ctrl+Shift+Y")] },
                ShortcutEntry { label: "Auto-size note", keys: &[K("Ctrl+Shift+A")] },
                ShortcutEntry { label: "Copy / paste formatting", keys: &[K("Alt+Shift+C"), S("/"), K("Alt+Shift+V")] },
                ShortcutEntry { label: "Clear formatting", keys: &[K("Ctrl+\\")] },
                ShortcutEntry { label: "Paste without formatting", keys: &[K("Ctrl+Shift+V")] },
                ShortcutEntry { label: tr_key("Open media player"), keys: &[K("Shift+P"), S("/"), K("Double-click")] },
                ShortcutEntry { label: "Media play / pause", keys: &[K("Shift+Space")] },
                ShortcutEntry { label: "Prev / next frame", keys: &[K("Shift+←"), S("/"), K("Shift+→")] },
                ShortcutEntry { label: "Copy frame", keys: &[K("Ctrl+Alt+Shift+Y")] },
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
        assert_eq!(resolve_key("shift+V", &selection), Some(Action::Tool(Tool::Select)));
        assert_eq!(resolve_key("shift+n", &selection), Some(Action::Tool(Tool::Note)));
        for tool in tool::ALL {
            if tool == Tool::Draw {
                assert_eq!(resolve_key("shift+mod+d", &selection), Some(Action::Tool(Tool::Draw)));
                continue;
            }
            // PureRef's held letters (V/C/S) need Shift; every other tool letter works with or without it.
            let needs_shift = matches!(tool, Tool::Select | Tool::Connector | Tool::Swatch);
            let plain = resolve_key(tool.key(), &selection);
            assert_eq!(plain, (!needs_shift).then_some(Action::Tool(tool)), "{tool:?}");
            assert_eq!(resolve_key(&format!("shift+{}", tool.key()), &selection), Some(Action::Tool(tool)));
        }
        assert_eq!(resolve_key("mod+0", &selection), Some(Action::ActualSize));
        assert_eq!(resolve_key("1", &selection), None);
        assert_eq!(resolve_key("0", &selection), Some(Action::FitSelection));
        assert_eq!(resolve_key("space", &selection), Some(Action::FocusImage));
        assert_eq!(resolve_key("tab", &selection), Some(Action::FocusMode));
        assert_eq!(resolve_key("mod+y", &selection), Some(Action::OverlayMode));
        assert_eq!(resolve_key("alt+o", &selection), None);
        assert_eq!(resolve_key("alt+s", &selection), Some(Action::Slideshow));
        assert_eq!(resolve_key("mod+space", &selection), Some(Action::FitAll));
        assert_eq!(resolve_key("home", &selection), Some(Action::FitAll));
        assert_eq!(resolve_key("shift+mod+s", &selection), Some(Action::SaveBoardAs));
        assert_eq!(resolve_key("shift+alt+mod+b", &selection), Some(Action::SaveBoardCopy));
        for key in ["+", "=", "shift+=", "mod++", "mod+="] {
            assert_eq!(resolve_key(key, &selection), Some(Action::ZoomIn), "{key}");
        }
        for key in ["shift+mod++", "shift+mod+="] {
            assert_eq!(resolve_key(key, &selection), Some(Action::IncreaseAppOpacity), "{key}");
        }
        assert_eq!(resolve_key("shift+mod+-", &selection), Some(Action::DecreaseAppOpacity));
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
        assert_eq!(resolve_key("shift+mod+z", &selection), Some(Action::Redo));
        assert_eq!(resolve_key("shift+mod+z", &State::default()), None);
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
                draw_active: false,
            };
            for (rank, first) in specs.iter().enumerate() {
                if !action::enabled(first.action, &state) {
                    continue;
                }
                let scope = action::key_scope(first.action);
                for second in &specs[rank + 1..] {
                    if action::key_scope(second.action) != scope || !action::enabled(second.action, &state) {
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

        // PureRef Focus canvas is Ctrl+Space / Cmd+Space (with Home as fallback).
        let ctrl_space = Chord { key: "space".into(), cmd: false, ctrl: true, alt: false, shift: false };
        let cmd_space = Chord { key: "space".into(), cmd: true, ctrl: false, alt: false, shift: false };
        assert_eq!(resolve_for(&ctrl_space, &state, Platform::Windows), Some(Action::FitAll));
        assert_eq!(resolve_for(&cmd_space, &state, Platform::Windows), None);
        assert_eq!(resolve_for(&cmd_space, &state, Platform::Mac), Some(Action::FitAll));
        assert_eq!(resolve_for(&ctrl_space, &state, Platform::Mac), None);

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
        // Original default for NewBoard no longer triggers NewBoard.
        let mod_k = parse_for("mod+k", Platform::Mac).unwrap();
        assert_eq!(resolve_for_with(&mod_k, &state, Platform::Mac, &overrides), None);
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
        overrides.insert(Action::Share.id().into(), vec!["alt+mod+z".into()]);
        assert_eq!(
            find_conflict(Action::NewBoard, "alt+mod+z", Platform::Windows, &overrides),
            Some(Action::Share),
        );
    }

    /// Cross-scope sharing is not a conflict, but a Draw-scope key hiding a Canvas one is reported.
    #[test]
    fn draw_scope_binding_reports_hidden_canvas_action() {
        use crate::tool::{DrawMode, PenStyle};
        let overrides = BTreeMap::new();
        let eraser = Action::DrawMode(DrawMode::Eraser);
        assert_eq!(find_conflict(eraser, "f", Platform::Mac, &overrides), None);
        assert_eq!(find_shadowed(eraser, "f", Platform::Mac, &overrides), vec![Action::Tool(Tool::Frame)]);
        // Same in reverse: a Canvas binding on a draw key is hidden while drawing.
        assert_eq!(find_shadowed(Action::NewBoard, "2", Platform::Windows, &overrides), vec![Action::PenStyle(PenStyle::Dotted)]);
        assert!(find_shadowed(eraser, "shift+mod+9", Platform::Mac, &overrides).is_empty());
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

    /// Every PureRef 2.1 row MiRef can serve, checked on both platforms (`mod` = Cmd on macOS, Ctrl elsewhere).
    /// Source: the diff table in docs/plans/2026-12-01-hotkeys.md.
    #[test]
    fn pureref_defaults_resolve_on_mac_and_windows() {
        use crate::arrange::Layout;
        let state = State {
            has_selection: true,
            is_media: true,
            is_text: true,
            can_undo: true,
            can_redo: true,
            has_items: true,
            image_count: 2,
            ..State::default()
        };
        // (PureRef function, portable chord, MiRef action)
        let rows: &[(&str, &str, Action)] = &[
            // Actions (PureRef 2.1 handbook order)
            ("Align bottom", "mod+down", Action::Arrange(Layout::Bottom)),
            ("Align left", "mod+left", Action::Arrange(Layout::Left)),
            ("Align right", "mod+arrowright", Action::Arrange(Layout::Right)),
            ("Align top", "mod+up", Action::Arrange(Layout::Top)),
            ("Always on bottom", "shift+mod+b", Action::AlwaysOnBottom),
            ("Always on top", "shift+mod+a", Action::AlwaysOnTop),
            ("Always on top of…", "shift+alt+mod+a", Action::AlwaysOnTopOf),
            ("Arrange by addition", "alt+mod+a", Action::Arrange(Layout::Addition)),
            ("Arrange by name", "alt+mod+n", Action::Arrange(Layout::Name)),
            ("Arrange by order", "alt+mod+o", Action::Arrange(Layout::Order)),
            ("Arrange by path", "alt+mod+d", Action::Arrange(Layout::Path)),
            ("Arrange optimal", "mod+p", Action::Arrange(Layout::Fit)),
            ("Arrange randomly", "alt+mod+r", Action::Arrange(Layout::Random)),
            ("Cancel progress / clear selection", "escape", Action::ClearSelection),
            ("Command palette", "shift+mod+p", Action::CommandPalette),
            ("Command palette (F3)", "f3", Action::CommandPalette),
            ("Comment", "alt+c", Action::OpenComments),
            ("Copy", "mod+c", Action::Copy),
            ("Cut", "mod+x", Action::Cut),
            ("Paste", "mod+v", Action::Paste),
            ("Duplicate", "mod+d", Action::Duplicate),
            ("Select all", "mod+a", Action::SelectAll),
            ("Crop image", "shift+alt+mod+c", Action::Crop),
            ("Reset cropping", "shift+mod+c", Action::ResetCrop),
            ("Reset transform", "shift+mod+t", Action::ResetTransform),
            ("Resize to selection", "shift+mod+r", Action::ResizeToSelection),
            ("Decrease application opacity", "shift+mod+-", Action::DecreaseAppOpacity),
            ("Increase application opacity (+)", "shift+mod++", Action::IncreaseAppOpacity),
            ("Increase application opacity (=)", "shift+mod+=", Action::IncreaseAppOpacity),
            ("Distribute horizontal", "shift+alt+mod+up", Action::Arrange(Layout::DistributeH)),
            ("Distribute vertical", "shift+alt+mod+down", Action::Arrange(Layout::DistributeV)),
            ("Draw", "shift+mod+d", Action::Tool(Tool::Draw)),
            ("Overlay selection", "mod+y", Action::OverlayMode),
            ("Export all images", "alt+mod+i", Action::ExportMedia),
            ("Export scene", "mod+e", Action::ExportPng),
            ("Export selected as scene", "shift+mod+e", Action::ExportSelection),
            ("Export selected images", "shift+mod+i", Action::ExportEachImage),
            ("Group", "mod+g", Action::Group),
            ("Ungroup", "shift+mod+g", Action::Ungroup),
            ("Hierarchy", "mod+j", Action::ToggleLayers),
            ("Parent items", "p", Action::ParentItems),
            ("Settings", "mod+u", Action::OpenSettings),
            ("Lock canvas", "mod+r", Action::LockCamera),
            ("Toggle locked", "alt+l", Action::ToggleLock),
            ("Transparent to mouse", "mod+t", Action::TransparentToMouse),
            ("Maximize", "mod+f", Action::Maximize),
            ("Minimize", "mod+m", Action::Minimize),
            ("New window", "shift+alt+mod+n", Action::NewWindow),
            ("New scene", "mod+k", Action::NewBoard),
            ("Note", "mod+n", Action::NewText),
            ("Normalize height", "alt+mod+left", Action::Arrange(Layout::Height)),
            ("Normalize width", "alt+mod+right", Action::Arrange(Layout::Width)),
            ("Normalize size", "alt+mod+up", Action::Arrange(Layout::Size)),
            ("Normalize scale", "alt+mod+down", Action::Arrange(Layout::Scale)),
            ("Open", "mod+l", Action::ImportFile),
            ("Open images", "mod+i", Action::ImportMedia),
            ("Open most recent", "shift+mod+l", Action::OpenMostRecent),
            ("Open scene location", "alt+mod+l", Action::OpenSceneLocation),
            ("Open source", "shift+mod+o", Action::OpenSourceUrl),
            ("Optimize canvas", "mod+o", Action::OptimizeCanvas),
            ("Pack all and optimize", "alt+mod+p", Action::PackAllAndOptimize),
            ("Preset Dark", "alt+1", Action::ThemePreset(crate::action::ThemePreset::Dark)),
            ("Preset Light", "alt+2", Action::ThemePreset(crate::action::ThemePreset::Light)),
            ("Preset Glass", "alt+3", Action::ThemePreset(crate::action::ThemePreset::Glass)),
            ("Preset Custom1", "alt+4", Action::ThemePreset(crate::action::ThemePreset::Custom1)),
            ("Preset Custom2", "alt+5", Action::ThemePreset(crate::action::ThemePreset::Custom2)),
            ("Preset Custom3", "alt+6", Action::ThemePreset(crate::action::ThemePreset::Custom3)),
            ("Preset Custom4", "alt+7", Action::ThemePreset(crate::action::ThemePreset::Custom4)),
            ("Undo", "mod+z", Action::Undo),
            ("Redo", "shift+mod+z", Action::Redo),
            ("Save", "mod+s", Action::SaveBoardFile),
            ("Save As", "shift+mod+s", Action::SaveBoardAs),
            ("Save a copy", "shift+alt+mod+b", Action::SaveBoardCopy),
            ("Relink missing images", "shift+alt+mod+r", Action::RelinkMissingImages),
            ("Manage images", "shift+mod+j", Action::ManageImages),
            ("Stack", "alt+mod+s", Action::Arrange(Layout::Stack)),
            ("Toggle bilinear sampling", "alt+t", Action::PixelArtSharp),
            ("Toggle grayscale", "alt+g", Action::ToggleGrayscale),
            // Controls (PureRef 2.1 handbook order)
            ("Delete", "delete", Action::Delete),
            ("Edit item", "enter", Action::EditText),
            ("Flip image horizontally", "alt+shift+h", Action::FlipHorizontal),
            ("Flip image vertically", "alt+shift+v", Action::FlipVertical),
            ("Focus canvas", "mod+space", Action::FitAll),
            ("Focus canvas (fallback)", "home", Action::FitAll),
            ("Focus image", "space", Action::FocusImage),
            ("Focus next image", "right", Action::FocusNextImage),
            ("Focus previous image", "left", Action::FocusPreviousImage),
            ("Reset camera zoom", "mod+0", Action::ActualSize),
            ("Zoom in", "mod++", Action::ZoomIn),
            ("Zoom out", "mod+-", Action::ZoomOut),
            ("Send to back", "down", Action::SendToBack),
            ("Send to front", "arrowup", Action::BringToFront),
            ("Slideshow selection", "alt+s", Action::Slideshow),
            ("Toggle grid", "g", Action::ToggleGrid),
            ("Grayscale canvas", "alt+mod+g", Action::CanvasGrayscale),
            // Moved MiRef behaviour (PureRef won the plain key).
            ("Nudge left (was Left)", "alt+left", Action::Nudge(-1, 0)),
            ("Nudge down 10 (was Shift+Down)", "shift+alt+arrowdown", Action::Nudge(0, 10)),
            ("Select tool (was V)", "shift+v", Action::Tool(Tool::Select)),
            ("Connector tool (was C)", "shift+c", Action::Tool(Tool::Connector)),
            ("Swatch tool (was S)", "shift+s", Action::Tool(Tool::Swatch)),
            ("Capture region (was Shift+mod+A)", "shift+mod+x", Action::CaptureRegion),
            ("Share (was Shift+mod+S)", "shift+alt+mod+s", Action::Share),
            // Owner bindings.
            ("Your boards (owner)", "alt+mod+b", Action::OpenLibrary),
            ("Close tab (owner)", "mod+w", Action::CloseTab),
            ("New tab (owner)", "shift+mod+n", Action::NewTab),
            ("Fit selection (free key)", "0", Action::FitSelection),
            // MiRef cluster-pattern bindings for Organize modes without PureRef keys.
            ("Justified rows", "alt+mod+j", Action::Arrange(Layout::Justify)),
            ("Pack selection", "alt+mod+k", Action::Arrange(Layout::Pack)),
            ("Grid", "alt+mod+m", Action::Arrange(Layout::Grid)),
            ("Row", "alt+mod+x", Action::Arrange(Layout::Row)),
            ("Column", "alt+mod+y", Action::Arrange(Layout::Column)),
            ("Inside frame", "alt+mod+f", Action::Arrange(Layout::Inside)),
            ("Sort by colour", "alt+mod+c", Action::Arrange(Layout::Color)),
            ("Reverse order", "alt+mod+v", Action::Arrange(Layout::Reverse)),
            ("Centre horizontally", "shift+mod+h", Action::Arrange(Layout::CenterH)),
            ("Centre vertically", "shift+mod+v", Action::Arrange(Layout::CenterV)),
            ("Equal area", "alt+mod+e", Action::Arrange(Layout::Area)),
            // MiRef cluster-pattern bindings for remaining features.
            ("Reset camera", "shift+mod+0", Action::ResetCamera),
            ("Snap to grid", "shift+g", Action::SnapToGrid),
            ("Grid none", "mod+1", Action::SetGrid(crate::action::GridMode::None)),
            ("Grid dots", "mod+2", Action::SetGrid(crate::action::GridMode::Dots)),
            ("Grid lines", "mod+3", Action::SetGrid(crate::action::GridMode::Lines)),
            ("Reset rotation", "alt+r", Action::ResetRotation),
            ("Raw size", "alt+0", Action::RawSize),
            ("Keep aspect ratio", "alt+a", Action::ToggleRatio),
            ("Auto Levels", "alt+shift+a", Action::AutoLevels),
            ("Reset adjustments", "alt+shift+r", Action::ResetAdjust),
            ("White balance eyedropper", "alt+shift+w", Action::AdjustEyedropper),
            ("Match width", "shift+alt+mod+right", Action::MatchWidth),
            ("Match height", "shift+alt+mod+left", Action::MatchHeight),
            ("Match area", "shift+alt+mod+h", Action::MatchArea),
            ("Crop rect", "shift+alt+mod+1", Action::CropShape(ref_editor::CropShape::Rect)),
            ("Crop ellipse", "shift+alt+mod+2", Action::CropShape(ref_editor::CropShape::Ellipse)),
            ("Crop lasso", "shift+alt+mod+3", Action::CropShape(ref_editor::CropShape::Lasso)),
            ("Replace media", "shift+alt+mod+i", Action::ReplaceMedia),
            ("Add media URL", "shift+mod+u", Action::AddMediaUrl),
            ("Export SVG", "shift+alt+mod+e", Action::ExportSvg),
            ("Export PureRef", "shift+alt+mod+p", Action::ExportPur),
            ("Export PureRef 1.x", "shift+alt+mod+l", Action::ExportPurLegacy),
            ("Export board folder", "shift+alt+mod+f", Action::ExportBoardFolder),
            ("Export images dialog", "shift+alt+mod+g", Action::ExportImagesDialog),
            ("Export scene dialog", "shift+alt+mod+w", Action::ExportSceneDialog),
            ("Save image as", "shift+alt+mod+z", Action::SaveImageAs),
            ("Save original", "shift+alt+mod+o", Action::SaveOriginal),
            ("Copy as image", "shift+alt+mod+m", Action::CopyAsImage),
            ("Copy image", "shift+alt+mod+k", Action::CopyImage),
            ("Copy as file", "shift+alt+mod+x", Action::CopyAsFile),
            ("Copy frame", "shift+alt+mod+y", Action::CopyFrame),
            ("Play / pause media", "shift+space", Action::ToggleMediaPlay),
            ("Open player", "shift+p", Action::OpenPlayer),
            ("Previous frame", "shift+left", Action::PrevFrame),
            ("Next frame", "shift+right", Action::NextFrame),
            ("Move tab to new window", "shift+alt+mod+t", Action::MoveTabToNewWindow),
            ("Properties", "alt+i", Action::OpenProperties),
            ("Board comments", "alt+shift+b", Action::BoardComments),
            ("Join a board", "shift+alt+mod+j", Action::LanSync),
            ("Select duplicates", "shift+alt+mod+d", Action::SelectDuplicates),
            ("Lock group", "alt+shift+l", Action::ToggleGroupLock),
            ("Select rect", "shift+1", Action::SelectMode(crate::tool::SelectMode::Rect)),
            ("Select ellipse", "shift+2", Action::SelectMode(crate::tool::SelectMode::Ellipse)),
            ("Select lasso", "shift+3", Action::SelectMode(crate::tool::SelectMode::Lasso)),
            ("Attach ink", "alt+shift+p", Action::ToggleAttachInk),
            ("Detach ink", "alt+shift+d", Action::DetachInk),
            ("Attach note", "alt+shift+j", Action::ToggleAttachNote),
            ("Rename board", "shift+f2", Action::RenameBoard),
            ("Release image cache", "shift+mod+k", Action::ReleaseImageCache),
            ("Clean unused media", "shift+alt+mod+u", Action::CleanUnusedMedia),
            ("Normalize from first", "alt+mod+t", Action::NormalizeFromFirst),
        ];
        let draw_state = State { draw_active: true, ..state };
        for platform in [Platform::Mac, Platform::Windows] {
            for (name, spec, action) in rows {
                let chord = parse_for(spec, platform).unwrap();
                let target_state = if *action == Action::ToggleGroupLock {
                    State { group_locked: Some(false), ..state }
                } else {
                    state
                };
                assert_eq!(resolve_for(&chord, &target_state, platform), Some(*action), "{name} ({spec}) on {platform:?}");
            }
            // PureRef Help is Control+H on both platforms, not Cmd+H on macOS.
            let ctrl_h = Chord { key: "h".into(), cmd: false, ctrl: true, alt: false, shift: false };
            assert_eq!(resolve_for(&ctrl_h, &state, platform), Some(Action::OpenHelpOverlay), "{platform:?}");
            let question = parse_for("?", platform).unwrap();
            assert_eq!(resolve_for(&question, &state, platform), Some(Action::OpenShortcuts), "{platform:?}");
            // Draw mode shortcuts (including Ctrl+T / Cmd+T Pen color).
            let pen_color = parse_for("mod+t", platform).unwrap();
            assert_eq!(resolve_for(&pen_color, &draw_state, platform), Some(Action::PenColor), "{platform:?}");
        }
        assert_eq!(display_for("ctrl+h", Platform::Mac), "⌃H");
        assert_eq!(display_for("mod++", Platform::Mac), "⌘+");
        assert_eq!(display_for("shift+mod++", Platform::Mac), "⇧⌘+");
    }

    /// Plain keys MiRef gave up to PureRef and PureRef "None by default" rows stay unbound.
    #[test]
    fn pureref_displaced_and_missing_rows_stay_unbound() {
        let state = State { has_selection: true, is_media: true, has_items: true, can_redo: true, ..State::default() };
        for platform in [Platform::Mac, Platform::Windows] {
            for spec in [
                // Displaced MiRef keys: held letters and old non-PureRef aliases.
                "v", "c", "s", "1", "alt+o",
                // PureRef "None by default" controls stay unbound, and Cmd/Ctrl+Q is shell Close/Quit.
                "z", "d", "mod+q",
            ] {
                let chord = parse_for(spec, platform).unwrap();
                let got = resolve_for(&chord, &state, platform);
                assert!(got.is_none(), "{spec} on {platform:?} resolved to {got:?}");
            }
            // Lock window yields mod+w to CloseTab (owner exception).
            let mod_w = parse_for("mod+w", platform).unwrap();
            assert_eq!(resolve_for(&mod_w, &state, platform), Some(Action::CloseTab));
            assert!(default_specs(Action::LockWindow).is_empty());
        }
    }

    /// Note-edit chords override overlapping canvas chords only while editing a note.
    #[test]
    fn note_edit_chords_stay_scoped_to_editing() {
        let canvas = State { has_selection: true, is_media: true, is_text: true, has_items: true, ..State::default() };
        let editing = State { editing_text: true, ..canvas };
        let pairs = [
            ("shift+mod+c", Action::ResetCrop),
            ("shift+mod+b", Action::AlwaysOnBottom),
            ("shift+mod+a", Action::AlwaysOnTop),
            ("mod+\\", Action::PinToolbars),
        ];
        for platform in [Platform::Mac, Platform::Windows] {
            for (spec, canvas_action) in pairs {
                let chord = parse_for(spec, platform).unwrap();
                assert_eq!(resolve_for(&chord, &canvas, platform), Some(canvas_action), "{spec} on {platform:?}");
                assert_eq!(resolve_for(&chord, &editing, platform), None, "{spec} while editing on {platform:?}");
                assert!(text_editor_owns(&chord), "text_editor_owns({spec}) on {platform:?}");
            }
            for spec in ["alt+shift+c", "alt+shift+v", "shift+mod+v", "shift+mod+.", "shift+mod+,", "shift+mod+h", "shift+mod+y", "shift+mod+n"] {
                let chord = parse_for(spec, platform).unwrap();
                assert!(text_editor_owns(&chord), "text_editor_owns({spec}) on {platform:?}");
            }
        }
    }

    /// No two actions in the same [`action::KeyScope`] share a default chord on any platform,
    /// except deliberate context pairs.
    #[test]
    fn default_chords_are_unique_per_platform() {
        let specs = action::specs();
        // Escape: Close menu / Clear selection are ordered by `enabled`, not by key.
        let allowed = |a: Action, b: Action| matches!((a, b), (Action::ClosePopover, Action::ClearSelection));
        for platform in [Platform::Mac, Platform::Windows, Platform::Linux] {
            for scope in [action::KeyScope::Canvas, action::KeyScope::Draw] {
                let mut seen: Vec<(Chord, Action)> = Vec::new();
                for spec in &specs {
                    if action::key_scope(spec.action) != scope {
                        continue;
                    }
                    for key in spec.keys {
                        let chord = parse_for(key, platform).unwrap();
                        for (other, owner) in &seen {
                            if *owner != spec.action && (matches(*owner, other, &chord) || matches(spec.action, &chord, other)) {
                                assert!(
                                    allowed(*owner, spec.action),
                                    "{key} on {platform:?} ({scope:?}): {owner:?} vs {:?}",
                                    spec.action
                                );
                            }
                        }
                        seen.push((chord, spec.action));
                    }
                }
            }
        }
    }

    #[test]
    fn draw_scope_keys_resolve_only_when_draw_active() {
        use crate::tool::{DrawMode, PenStyle, ShapeTool};
        let canvas = State { has_selection: true, has_items: true, can_undo: true, draw_active: false, ..State::default() };
        let draw = State { draw_active: true, ..canvas };

        // Outside draw mode: r / e / mod+t keep their canvas meaning, and draw-only letters stay unbound.
        assert_eq!(resolve_key("r", &canvas), Some(Action::Tool(Tool::Rectangle)));
        assert_eq!(resolve_key("e", &canvas), Some(Action::Tool(Tool::Sticker)));
        assert_eq!(resolve_key("mod+t", &canvas), Some(Action::TransparentToMouse));
        for key in ["d", "l", "c", "1", "2", "3"] {
            assert_eq!(resolve_key(key, &canvas), None, "canvas key `{key}` should be unbound");
        }

        // Inside draw mode: Draw-scope bindings win; Canvas bindings still fall through.
        for (key, expected) in [
            ("d", Action::DrawMode(DrawMode::Pen)),
            ("s", Action::DrawMode(DrawMode::Sketch)),
            ("y", Action::DrawMode(DrawMode::Highlighter)),
            ("e", Action::DrawMode(DrawMode::Eraser)),
            ("l", Action::ShapeTool(ShapeTool::Line)),
            ("a", Action::ShapeTool(ShapeTool::Arrow)),
            ("r", Action::ShapeTool(ShapeTool::Rectangle)),
            ("u", Action::ShapeTool(ShapeTool::RoundedRect)),
            ("c", Action::ShapeTool(ShapeTool::Ellipse)),
            ("b", Action::ShapeTool(ShapeTool::SpeechBubble)),
            ("t", Action::ShapeTool(ShapeTool::Star)),
            ("p", Action::ShapeTool(ShapeTool::Polygon)),
            ("1", Action::PenStyle(PenStyle::Solid)),
            ("2", Action::PenStyle(PenStyle::Dotted)),
            ("3", Action::PenStyle(PenStyle::Arrow)),
            ("4", Action::PenPreset(crate::ink::PenPreset::FineLiner)),
            ("5", Action::PenPreset(crate::ink::PenPreset::Brush)),
            ("6", Action::PenPreset(crate::ink::PenPreset::Marker)),
            ("7", Action::PenWidth(crate::tool::PenWidth::Small)),
            ("8", Action::PenWidth(crate::tool::PenWidth::Medium)),
            ("9", Action::PenWidth(crate::tool::PenWidth::Large)),
            ("mod+t", Action::PenColor),
            ("mod+z", Action::Undo),
            ("escape", Action::ClearSelection),
            ("shift+v", Action::Tool(Tool::Select)),
            ("shift+c", Action::Tool(Tool::Connector)),
        ] {
            assert_eq!(resolve_key(key, &draw), Some(expected), "draw key `{key}`");
        }

        // Conflict checks stay inside one scope.
        let empty = BTreeMap::new();
        assert_eq!(find_conflict(Action::NewBoard, "d", Platform::Mac, &empty), None);
        assert_eq!(
            find_conflict(Action::DrawMode(DrawMode::Eraser), "d", Platform::Mac, &empty),
            Some(Action::DrawMode(DrawMode::Pen)),
        );
    }

    /// Note editing keeps formatting, link, and alignment chords away from canvas actions.
    #[test]
    fn note_editing_keeps_text_chords() {
        let editing = State { editing_text: true, has_selection: true, has_items: true, ..State::default() };
        for platform in [Platform::Mac, Platform::Windows] {
            for spec in [
                "shift+mod+.",
                "shift+mod+,",
                "shift+mod+>",
                "alt+mod+.",
                "alt+mod+,",
                "alt+mod+≥",
                "alt+mod+≤",
                "mod+tab",
                "shift+mod+tab",
                "shift+mod+v",
                "mod+b",
                "mod+i",
                "mod+u",
                "alt+shift+s",
                "mod+k",
                "shift+mod+l",
                "shift+mod+e",
                "shift+mod+r",
                "shift+mod+j",
                "shift+mod+n",
                "mod+n",
            ] {
                let chord = parse_for(spec, platform).unwrap();
                assert_eq!(resolve_for(&chord, &editing, platform), None, "{spec} on {platform:?}");
            }
            let ctrl_h = Chord { key: "h".into(), cmd: false, ctrl: true, alt: false, shift: false };
            assert_eq!(resolve_for(&ctrl_h, &editing, platform), None);
            // Outside note editing, those chords return to canvas bindings.
            let canvas = State { editing_text: false, ..editing };
            for (spec, expected) in [
                ("shift+mod+n", Action::NewTab),
                ("mod+k", Action::NewBoard),
                ("shift+mod+l", Action::OpenMostRecent),
                ("shift+mod+e", Action::ExportSelection),
                ("shift+mod+r", Action::ResizeToSelection),
                ("shift+mod+j", Action::ManageImages),
            ] {
                let chord = parse_for(spec, platform).unwrap();
                assert_eq!(resolve_for(&chord, &canvas, platform), Some(expected), "{spec} on {platform:?}");
            }
        }
    }

    #[test]
    fn unicode_letter_keys_bind_and_resolve() {
        let state = State { has_selection: true, has_items: true, ..State::default() };
        // Cyrillic, German, Vietnamese letters: specs normalize to lowercase, live chords fold case.
        for (spec, live, mac_label) in [("mod+Ж", "Ж", "⌘Ж"), ("alt+ö", "Ö", "⌥Ö"), ("shift+mod+đ", "Đ", "⇧⌘Đ"), ("ư", "ư", "Ư")] {
            let norm = normalize_spec(spec).unwrap();
            assert_eq!(norm, spec.to_lowercase(), "{spec}");
            assert_eq!(display_for(&norm, Platform::Mac), mac_label);
            let overrides: BTreeMap<String, Vec<String>> = [("new-board".to_string(), vec![norm.clone()])].into();
            let mut chord = parse_for(&norm, Platform::Mac).unwrap();
            chord.key = live.into();
            assert_eq!(resolve_for_with(&chord, &state, Platform::Mac, &overrides), Some(Action::NewBoard), "{spec}");
            assert_eq!(chord_to_spec(&chord, Platform::Mac).as_deref(), Some(norm.as_str()));
            assert!(matches_action(Action::NewBoard, &chord, Platform::Mac, &overrides));
        }
        assert!(is_letter_key("ж") && is_letter_key("ß") && !is_letter_key("1") && !is_letter_key("ab"));
        assert_eq!(display_for("ß", Platform::Mac), "ß", "no multi-letter uppercase");
        assert_eq!(import_json(r#"{"new-board":["mod+Я"]}"#).unwrap().overrides["new-board"], vec!["mod+я".to_string()]);
    }
}
