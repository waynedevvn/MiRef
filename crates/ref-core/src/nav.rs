//! Mouse/pen navigation presets: which pointer button + modifiers pan or zoom the canvas.
//! Presets are plain data (`PRESETS`); lookup picks the most specific matching binding.
use crate::gesture::Button;

/// Camera action a drag can perform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Drag moves the view.
    Pan,
    /// Drag zooms around the press point (right/up zooms in).
    Zoom,
    /// Drag moves the app window (PureRef right drag); the shell owns it and a click still opens the menu.
    MoveWindow,
}

/// Shift modifier bit.
pub const SHIFT: u8 = 1;
/// Alt/Option modifier bit.
pub const ALT: u8 = 2;
/// Control modifier bit.
pub const CTRL: u8 = 4;
/// Command/Super modifier bit.
pub const CMD: u8 = 8;

/// One drag binding: `button` held with at least the `need` modifiers.
pub struct Bind {
    /// Pointer button (mouse, or pen barrel/eraser buttons reported as buttons).
    pub button: Button,
    /// Modifier bits that must all be down; extra modifiers are allowed.
    pub need: u8,
    /// What the drag does.
    pub act: Act,
}

/// A named set of drag bindings.
pub struct Preset {
    /// Stored setting value.
    pub id: &'static str,
    /// Bindings; the one with the most required modifiers wins.
    pub binds: &'static [Bind],
    /// Holding Space turns a left drag into a pan (PureRef uses Space for Focus image instead).
    pub space_pan: bool,
}

const fn b(button: Button, need: u8, act: Act) -> Bind {
    Bind { button, need, act }
}
use Act::{MoveWindow, Pan, Zoom};
use Button::{Aux, Left, Middle, Right};

/// Id of the default preset (PureRef 2.1 controls; most MiRef users come from PureRef).
pub const DEFAULT_PRESET: &str = "pureref";

/// All presets. Back/forward (`Aux`) buttons pan everywhere so pen barrel buttons work, and Left + Alt/Option
/// pans everywhere (PureRef: "just hold Option and drag"), so the Hand tool is never needed.
/// `Left` binds only apply with the Select tool outside crop mode (other tools keep their modifier gestures).
pub static PRESETS: &[Preset] = &[
    Preset { id: "pureref", binds: &[b(Middle, 0, Pan), b(Left, ALT, Pan), b(Right, 0, MoveWindow), b(Aux, 0, Pan)],
        space_pan: false },
    Preset { id: "miref", binds: &[b(Middle, 0, Pan), b(Left, ALT, Pan), b(Right, 0, Pan), b(Aux, 0, Pan)],
        space_pan: true },
    Preset { id: "blender", binds: &[b(Middle, 0, Pan), b(Middle, CTRL, Zoom), b(Left, ALT, Pan), b(Aux, 0, Pan)],
        space_pan: true },
    Preset { id: "maya", binds: &[b(Middle, ALT, Pan), b(Right, ALT, Zoom), b(Left, ALT, Pan), b(Aux, 0, Pan)],
        space_pan: true },
    Preset { id: "photoshop", binds: &[b(Middle, 0, Pan), b(Middle, ALT, Zoom), b(Right, CTRL, Zoom), b(Left, ALT, Pan),
        b(Aux, 0, Pan)], space_pan: true },
];

/// Resolved navigation configuration used by the gesture recognizer.
#[derive(Clone, Copy)]
pub struct Nav {
    /// Active preset.
    pub preset: &'static Preset,
    /// Flip the zoom direction of the wheel and drag-zoom.
    pub invert: bool,
}

impl Default for Nav {
    fn default() -> Self {
        Nav { preset: preset(DEFAULT_PRESET), invert: false }
    }
}

/// Look a preset up by id, falling back to the default (PureRef) one.
pub fn preset(id: &str) -> &'static Preset {
    PRESETS.iter().find(|p| p.id == id).unwrap_or(&PRESETS[0])
}

/// Modifier bitmask from individual flags.
pub fn mods(shift: bool, alt: bool, ctrl: bool, cmd: bool) -> u8 {
    u8::from(shift) * SHIFT | u8::from(alt) * ALT | u8::from(ctrl) * CTRL | u8::from(cmd) * CMD
}

impl Preset {
    /// Action for a drag started with `button` and `held` modifiers, if any.
    pub fn act(&self, button: Button, held: u8) -> Option<Act> {
        // Presets bind both extra buttons (back/forward) alike.
        let button = if button == Button::Aux2 { Button::Aux } else { button };
        self.binds
            .iter()
            .filter(|bind| bind.button == button && bind.need & held == bind.need)
            .max_by_key(|bind| bind.need.count_ones())
            .map(|bind| bind.act)
    }
}

impl Nav {
    /// Sign applied to zoom deltas (`-1` when inverted).
    pub fn sign(&self) -> f64 {
        if self.invert { -1. } else { 1. }
    }
}

/// Zoom factor for a drag-zoom of `(dx, dy)` screen pixels (right/up zooms in).
pub fn drag_zoom_factor(dx: f64, dy: f64, nav: &Nav) -> f64 {
    ((dx - dy) * 0.005 * nav.sign()).exp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_tables() {
        let a = |id, btn, m| preset(id).act(btn, m);
        assert_eq!(a("miref", Middle, 0), Some(Pan));
        assert_eq!(a("miref", Right, ALT), Some(Pan));
        assert_eq!(a("miref", Left, ALT), Some(Pan));
        assert!(preset("miref").space_pan && !preset("pureref").space_pan);
        // PureRef 2.1: Pan = Middle MB or Left MB + Alt; Right MB moves the window.
        assert_eq!(a("pureref", Middle, 0), Some(Pan));
        assert_eq!(a("pureref", Left, ALT), Some(Pan));
        assert_eq!(a("pureref", Left, ALT | CTRL), Some(Pan));
        assert_eq!(a("pureref", Left, 0), None);
        assert_eq!(a("pureref", Right, 0), Some(MoveWindow));
        assert_eq!(a("pureref", Right, ALT | SHIFT), Some(MoveWindow));
        assert_eq!(a("blender", Middle, 0), Some(Pan));
        assert_eq!(a("blender", Middle, CTRL), Some(Zoom));
        assert_eq!(a("blender", Right, 0), None);
        assert_eq!(a("maya", Middle, 0), None);
        assert_eq!(a("maya", Middle, ALT), Some(Pan));
        assert_eq!(a("maya", Right, ALT), Some(Zoom));
        assert_eq!(a("photoshop", Middle, ALT), Some(Zoom));
        assert_eq!(a("photoshop", Right, CTRL), Some(Zoom));
        for p in PRESETS {
            assert_eq!(p.act(Aux, 0), Some(Pan), "{} pans on aux/pen buttons", p.id);
            assert_eq!(p.act(Left, ALT), Some(Pan), "{}: Option/Alt + left drag pans", p.id);
            assert_eq!(p.act(Left, 0), None, "{}: a plain left drag selects", p.id);
        }
        assert_eq!(preset("nope").id, DEFAULT_PRESET);
        assert_eq!(Nav::default().preset.id, "pureref");
    }

    #[test]
    fn invert_flips_drag_zoom() {
        let n = Nav::default();
        let inv = Nav { invert: true, ..n };
        let (up, down) = (drag_zoom_factor(0., -50., &n), drag_zoom_factor(0., -50., &inv));
        assert!(up > 1. && down < 1.);
        assert!((up * down - 1.).abs() < 1e-12);
    }
}

// ---- v2 entry points (stubs from `v2-contracts`; docs/plans/2026-12-02-v2.md §2.1). The owning Wave 2/3 task fills them in. ----

/// Pointer button of a mouse binding; `None` is a buttonless continuous action (modifiers held while hovering).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MouseButton {
    /// Left button (`lmb`).
    Left,
    /// Middle button (`mmb`).
    Middle,
    /// Right button (`rmb`).
    Right,
    /// Back side button (`mouse4`).
    Mouse4,
    /// Forward side button (`mouse5`).
    Mouse5,
    /// No button: the action runs while the modifiers are held and the pointer moves (`none`).
    None,
}

impl MouseButton {
    /// All buttons in display order.
    pub const ALL: [MouseButton; 6] =
        [MouseButton::Left, MouseButton::Middle, MouseButton::Right, MouseButton::Mouse4, MouseButton::Mouse5, MouseButton::None];

    /// Spec token (`lmb`, `mmb`, `rmb`, `mouse4`, `mouse5`, `none`).
    pub fn token(self) -> &'static str {
        match self {
            MouseButton::Left => "lmb",
            MouseButton::Middle => "mmb",
            MouseButton::Right => "rmb",
            MouseButton::Mouse4 => "mouse4",
            MouseButton::Mouse5 => "mouse5",
            MouseButton::None => "none",
        }
    }

    /// Parse a spec token, accepting a few spellings (`left`, `button4`, `back`, `x1`…).
    pub fn from_token(token: &str) -> Option<MouseButton> {
        Some(match token {
            "lmb" | "left" => MouseButton::Left,
            "mmb" | "middle" => MouseButton::Middle,
            "rmb" | "right" => MouseButton::Right,
            "mouse4" | "mb4" | "button4" | "back" | "x1" => MouseButton::Mouse4,
            "mouse5" | "mb5" | "button5" | "forward" | "x2" => MouseButton::Mouse5,
            "none" | "nobutton" | "hover" => MouseButton::None,
            _ => return None,
        })
    }

    /// Display label (`LMB`, `Mouse 4`, `No button`).
    pub fn label(self) -> &'static str {
        match self {
            MouseButton::Left => "LMB",
            MouseButton::Middle => "MMB",
            MouseButton::Right => "RMB",
            MouseButton::Mouse4 => "Mouse 4",
            MouseButton::Mouse5 => "Mouse 5",
            MouseButton::None => "No button",
        }
    }
}

impl From<Button> for MouseButton {
    /// Gesture buttons: `Aux` (back, pen barrel) reports as Mouse 4, `Aux2` (forward) as Mouse 5.
    fn from(button: Button) -> Self {
        match button {
            Button::Left => MouseButton::Left,
            Button::Middle => MouseButton::Middle,
            Button::Right => MouseButton::Right,
            Button::Aux => MouseButton::Mouse4,
            Button::Aux2 => MouseButton::Mouse5,
        }
    }
}

/// Bindable mouse action of the Mouse controls tab (PureRef 2.1 mouse buttons, `#37,160`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MouseAction {
    /// Drag pans the view.
    Pan,
    /// Drag zooms around the press point.
    Zoom,
    /// Drag moves the app window.
    MoveWindow,
    /// Drag rotates the selection.
    Rotate,
    /// Drag scales the selection.
    Scale,
    /// Adds hovered items / marquee area to the selection.
    ContinuousSelect,
    /// Removes hovered items / marquee area from the selection.
    ContinuousDeselect,
}

/// Every mouse action with its id, label and PureRef default bindings (portable specs; `mod` = ⌘ / Ctrl).
pub const MOUSE_ACTIONS: &[(MouseAction, &str, &str, &[&str])] = &[
    (MouseAction::Pan, "pan", "Pan canvas", &["mmb", "alt+lmb", "mouse4", "mouse5"]),
    (MouseAction::Zoom, "zoom", "Zoom canvas", &[]),
    (MouseAction::MoveWindow, "move-window", "Move window", &["rmb"]),
    (MouseAction::Rotate, "rotate", "Rotate selection", &["mod+lmb"]),
    (MouseAction::Scale, "scale", "Scale selection", &["alt+mod+lmb"]),
    (MouseAction::ContinuousSelect, "continuous-select", "Continuous select", &["shift+lmb"]),
    (MouseAction::ContinuousDeselect, "continuous-deselect", "Continuous deselect", &[]),
];

impl MouseAction {
    /// Stable id used in the `mouseBindings` setting JSON.
    pub fn id(self) -> &'static str {
        MOUSE_ACTIONS.iter().find(|(a, ..)| *a == self).map_or("", |(_, id, ..)| id)
    }

    /// English label (translated by the caller).
    pub fn label(self) -> &'static str {
        MOUSE_ACTIONS.iter().find(|(a, ..)| *a == self).map_or("", |(_, _, label, _)| label)
    }

    /// Default binding specs.
    pub fn defaults(self) -> &'static [&'static str] {
        MOUSE_ACTIONS.iter().find(|(a, ..)| *a == self).map_or(&[], |(.., keys)| keys)
    }

    /// Look an action up by id.
    pub fn from_id(id: &str) -> Option<MouseAction> {
        MOUSE_ACTIONS.iter().find(|(_, i, ..)| *i == id).map(|(a, ..)| *a)
    }

    /// The camera drag this action maps to for the gesture recognizer, if any.
    pub fn act(self) -> Option<Act> {
        match self {
            MouseAction::Pan => Some(Act::Pan),
            MouseAction::Zoom => Some(Act::Zoom),
            MouseAction::MoveWindow => Some(Act::MoveWindow),
            _ => None,
        }
    }
}

/// One parsed mouse binding: modifiers (`mod` kept portable) + button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseBinding {
    /// Pointer button, or `MouseButton::None` for a buttonless continuous action.
    pub button: MouseButton,
    /// Platform primary modifier (`mod`): ⌘ on macOS, Ctrl elsewhere.
    pub primary: bool,
    /// Modifier bits (`SHIFT | ALT | CTRL | CMD`) named explicitly.
    pub mods: u8,
}

impl MouseBinding {
    /// Parse `ctrl+alt+shift+mod+cmd+<button>` (any order, case-insensitive). Buttonless needs a modifier.
    pub fn parse(spec: &str) -> Option<MouseBinding> {
        let mut out = MouseBinding { button: MouseButton::None, primary: false, mods: 0 };
        let mut button = None;
        for part in spec.trim().split('+') {
            match part.trim().to_ascii_lowercase().as_str() {
                "mod" => out.primary = true,
                "cmd" | "command" | "meta" | "super" => out.mods |= CMD,
                "ctrl" | "control" => out.mods |= CTRL,
                "alt" | "option" => out.mods |= ALT,
                "shift" => out.mods |= SHIFT,
                token if button.is_none() => button = Some(MouseButton::from_token(token)?),
                _ => return None,
            }
        }
        out.button = button?;
        (out.button != MouseButton::None || out.primary || out.mods != 0).then_some(out)
    }

    /// Canonical spec (`ctrl+alt+shift+mod+cmd+button`).
    pub fn spec(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for (bit, name) in [(CTRL, "ctrl"), (ALT, "alt"), (SHIFT, "shift")] {
            if self.mods & bit != 0 {
                parts.push(name);
            }
        }
        if self.primary {
            parts.push("mod");
        }
        if self.mods & CMD != 0 {
            parts.push("cmd");
        }
        parts.push(self.button.token());
        parts.join("+")
    }

    /// Modifier bits needed on `platform` (`mod` resolved).
    pub fn need(&self, platform: crate::Platform) -> u8 {
        let primary = match platform {
            crate::Platform::Mac => CMD,
            crate::Platform::Windows | crate::Platform::Linux => CTRL,
        };
        self.mods | if self.primary { primary } else { 0 }
    }

    /// Display label for `platform` (`⌥ + LMB`, `Ctrl + Shift + No button`).
    pub fn display(&self, platform: crate::Platform) -> String {
        let need = self.need(platform);
        let mut parts: Vec<&str> = Vec::new();
        let mac = matches!(platform, crate::Platform::Mac);
        for (bit, mac_name, other) in [(CTRL, "⌃", "Ctrl"), (ALT, "⌥", "Alt"), (SHIFT, "⇧", "Shift"), (CMD, "⌘", "Win")] {
            if need & bit != 0 {
                parts.push(if mac { mac_name } else { other });
            }
        }
        parts.push(self.button.label());
        parts.join(" + ")
    }
}

/// Normalize a spec, or `None` when invalid.
pub fn normalize_mouse_spec(spec: &str) -> Option<String> {
    MouseBinding::parse(spec).map(|b| b.spec())
}

/// User overrides of mouse bindings (`action-id -> [specs]`), stored as the `mouseBindings` setting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MouseBindings {
    /// Normalized overrides; an empty list unbinds the action.
    pub overrides: std::collections::BTreeMap<String, Vec<String>>,
}

impl MouseBindings {
    /// Tolerant load: unknown actions and invalid specs are dropped, bad JSON is empty.
    pub fn from_json(json: &str) -> MouseBindings {
        let value: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        Self::from_value(&value).0
    }

    /// Validate a JSON value; returns the bindings plus ids of unknown actions and invalid entries.
    pub fn from_value(value: &serde_json::Value) -> (MouseBindings, Vec<String>, Vec<String>) {
        let mut out = MouseBindings::default();
        let (mut unknown, mut invalid) = (Vec::new(), Vec::new());
        let Some(map) = value.as_object() else { return (out, unknown, invalid) };
        for (id, raw) in map {
            if MouseAction::from_id(id).is_none() {
                unknown.push(id.clone());
                continue;
            }
            let specs: Option<Vec<String>> =
                raw.as_array().and_then(|items| items.iter().map(|v| v.as_str().and_then(normalize_mouse_spec)).collect());
            match specs {
                Some(mut specs) => {
                    specs.dedup();
                    out.overrides.insert(id.clone(), specs);
                }
                None => invalid.push(id.clone()),
            }
        }
        (out, unknown, invalid)
    }

    /// Serialize the overrides (compact JSON for the setting).
    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.overrides).unwrap_or_else(|_| "{}".into())
    }

    /// Effective specs for `action` (override, else defaults).
    pub fn effective(&self, action: MouseAction) -> Vec<String> {
        match self.overrides.get(action.id()) {
            Some(custom) => custom.clone(),
            None => action.defaults().iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    /// Bind `action` to exactly `specs`, dropping the override when they equal the defaults.
    pub fn set(&mut self, action: MouseAction, specs: Vec<String>) {
        let defaults: Vec<String> = action.defaults().iter().filter_map(|s| normalize_mouse_spec(s)).collect();
        if specs == defaults {
            self.overrides.remove(action.id());
        } else {
            self.overrides.insert(action.id().into(), specs);
        }
    }

    /// Other actions whose effective bindings use the same normalized `spec`.
    pub fn conflicts(&self, target: MouseAction, spec: &str) -> Vec<MouseAction> {
        MOUSE_ACTIONS
            .iter()
            .map(|(a, ..)| *a)
            .filter(|a| *a != target && self.effective(*a).iter().any(|s| s == spec))
            .collect()
    }

    /// Action for `button` pressed with `held` modifier bits: the binding needing the most modifiers wins
    /// (extra held modifiers are allowed, like the presets). Buttonless bindings resolve via [`Self::continuous`].
    pub fn resolve(&self, button: MouseButton, held: u8, platform: crate::Platform) -> Option<MouseAction> {
        if button == MouseButton::None {
            return self.continuous(held, platform);
        }
        let mut best: Option<(u32, MouseAction)> = None;
        for (action, ..) in MOUSE_ACTIONS {
            for spec in self.effective(*action) {
                let Some(bind) = MouseBinding::parse(&spec) else { continue };
                let need = bind.need(platform);
                if bind.button == button && need & held == need && best.is_none_or(|(n, _)| need.count_ones() > n) {
                    best = Some((need.count_ones(), *action));
                }
            }
        }
        best.map(|(_, action)| action)
    }

    /// Camera drag (`Pan`/`Zoom`/`MoveWindow`) for `button` among the actions the user re-bound; presets keep
    /// every action without an override. `None` when no overridden action matches.
    pub fn override_act(&self, button: Button, held: u8, platform: crate::Platform) -> Option<Act> {
        self.override_action(button, held, platform).and_then(MouseAction::act)
    }

    /// Whether the user re-bound `action` (an override, possibly empty = unbound).
    pub fn is_overridden(&self, action: MouseAction) -> bool {
        self.overrides.contains_key(action.id())
    }

    /// Action for `button` pressed with `held` modifiers among the actions the user re-bound (the most
    /// specific binding wins). Actions without an override keep their built-in canvas gestures (preset
    /// camera drags, ⌘-drag rotate, ⌥⌘-drag scale, ⇧-click), which match their defaults.
    pub fn override_action(&self, button: Button, held: u8, platform: crate::Platform) -> Option<MouseAction> {
        let button = MouseButton::from(button);
        let mut best: Option<(u32, MouseAction)> = None;
        for (action, ..) in MOUSE_ACTIONS {
            if !self.is_overridden(*action) {
                continue;
            }
            for spec in self.effective(*action) {
                let Some(bind) = MouseBinding::parse(&spec) else { continue };
                let need = bind.need(platform);
                if bind.button == button && need & held == need && best.is_none_or(|(n, _)| need.count_ones() > n) {
                    best = Some((need.count_ones(), *action));
                }
            }
        }
        best.map(|(_, action)| action)
    }

    /// Buttonless continuous action active while exactly `held` modifiers are down (no button pressed).
    pub fn continuous(&self, held: u8, platform: crate::Platform) -> Option<MouseAction> {
        if held == 0 {
            return None;
        }
        MOUSE_ACTIONS.iter().map(|(a, ..)| *a).find(|action| {
            self.effective(*action).iter().filter_map(|s| MouseBinding::parse(s)).any(|b| {
                b.button == MouseButton::None && b.need(platform) == held
            })
        })
    }
}

/// Camera drag override for `button` (no modifiers) from the `mouseBindings` setting JSON (`v2-input-shortcuts`).
/// Only user overrides count, so an empty setting keeps the navigation preset in charge.
pub fn mouse_binding(bindings_json: &str, button: Button) -> Option<Act> {
    let bindings = MouseBindings::from_json(bindings_json);
    let button = MouseButton::from(button);
    MOUSE_ACTIONS.iter().filter(|(a, ..)| bindings.overrides.contains_key(a.id())).find_map(|(action, ..)| {
        let bound = bindings.effective(*action).iter().filter_map(|s| MouseBinding::parse(s)).any(|b| b.button == button && b.need(crate::Platform::current()) == 0);
        if bound { action.act() } else { None }
    })
}

/// `SetGrid`: store the `grid` setting directly (PureRef's grid submenu).
pub fn set_grid(core: &mut crate::Core, mode: crate::action::GridMode) -> Vec<crate::Effect> {
    let state = core.ui_state(false, false);
    let mut effects = core.dispatch(
        crate::Event::Set("grid".into(), crate::settings::Value::Text(mode.slug().into())),
        &state,
    );
    if !effects.contains(&crate::Effect::View) {
        effects.push(crate::Effect::View);
    }
    effects
}

#[cfg(test)]
mod mouse_tests {
    use super::*;
    use crate::Platform::{Mac, Windows};

    #[test]
    fn mouse_specs_parse_normalize_and_display() {
        for (raw, norm) in [
            ("LMB", "lmb"),
            ("Shift+Alt+mouse4", "alt+shift+mouse4"),
            ("mod+button5", "mod+mouse5"),
            ("ctrl+shift+none", "ctrl+shift+none"),
            ("cmd+rmb", "cmd+rmb"),
        ] {
            assert_eq!(normalize_mouse_spec(raw).as_deref(), Some(norm), "{raw}");
        }
        for bad in ["", "none", "shift", "lmb+rmb", "alt+wheel"] {
            assert_eq!(normalize_mouse_spec(bad), None, "{bad} is invalid (buttonless needs a modifier)");
        }
        let b = MouseBinding::parse("alt+mod+lmb").unwrap();
        assert_eq!(b.display(Mac), "⌥ + ⌘ + LMB");
        assert_eq!(b.display(Windows), "Ctrl + Alt + LMB");
        assert_eq!(MouseButton::from(Button::Aux), MouseButton::Mouse4);
        assert_eq!(MouseButton::from(Button::Aux2), MouseButton::Mouse5);
        assert_eq!(preset("miref").act(Button::Aux2, 0), Some(Act::Pan), "forward pans like back");
    }

    #[test]
    fn resolver_prefers_most_specific_and_handles_side_and_buttonless() {
        let defaults = MouseBindings::default();
        assert_eq!(defaults.resolve(MouseButton::Middle, 0, Mac), Some(MouseAction::Pan));
        assert_eq!(defaults.resolve(MouseButton::Left, ALT, Mac), Some(MouseAction::Pan));
        assert_eq!(defaults.resolve(MouseButton::Left, CMD, Mac), Some(MouseAction::Rotate));
        assert_eq!(defaults.resolve(MouseButton::Left, CTRL, Windows), Some(MouseAction::Rotate));
        assert_eq!(defaults.resolve(MouseButton::Left, ALT | CMD, Mac), Some(MouseAction::Scale), "2 mods beat alt-only pan");
        assert_eq!(defaults.resolve(MouseButton::Left, SHIFT, Mac), Some(MouseAction::ContinuousSelect));
        assert_eq!(defaults.resolve(MouseButton::Left, 0, Mac), None);
        assert_eq!(defaults.resolve(MouseButton::Mouse4, 0, Mac), Some(MouseAction::Pan));
        assert_eq!(defaults.resolve(MouseButton::Mouse5, SHIFT, Mac), Some(MouseAction::Pan));
        assert_eq!(defaults.continuous(SHIFT, Mac), None, "continuous deselect is unbound by default");

        let json = r#"{"continuous-deselect":["ctrl+shift+none","mouse5"],"pan":["mmb"],"bogus":["lmb"],"zoom":["wheel"]}"#;
        let (custom, unknown, invalid) = MouseBindings::from_value(&serde_json::from_str(json).unwrap());
        assert_eq!((unknown, invalid), (vec!["bogus".to_string()], vec!["zoom".to_string()]));
        assert_eq!(custom.continuous(CTRL | SHIFT, Mac), Some(MouseAction::ContinuousDeselect));
        assert_eq!(custom.continuous(CTRL | SHIFT | ALT, Mac), None, "buttonless needs the exact modifiers");
        assert_eq!(custom.resolve(MouseButton::None, CTRL | SHIFT, Mac), Some(MouseAction::ContinuousDeselect));
        assert_eq!(custom.resolve(MouseButton::Mouse5, 0, Mac), Some(MouseAction::ContinuousDeselect));
        assert_eq!(custom.resolve(MouseButton::Left, ALT, Mac), None, "pan override drops alt+lmb");
        assert_eq!(custom.conflicts(MouseAction::MoveWindow, "mmb"), vec![MouseAction::Pan]);
        assert_eq!(MouseBindings::from_json(&custom.to_json()), custom);
        assert_eq!(MouseBindings::from_json("not json"), MouseBindings::default());

        let mut reset = custom.clone();
        reset.set(MouseAction::Pan, vec!["mmb".into(), "alt+lmb".into(), "mouse4".into(), "mouse5".into()]);
        assert!(!reset.overrides.contains_key("pan"), "setting the defaults drops the override");

        assert_eq!(mouse_binding("{}", Button::Middle), None, "presets stay in charge without overrides");
        assert_eq!(mouse_binding(r#"{"zoom":["mmb"]}"#, Button::Middle), Some(Act::Zoom));
        assert_eq!(mouse_binding(r#"{"move-window":["mouse4"]}"#, Button::Aux), Some(Act::MoveWindow));
        assert_eq!(mouse_binding(r#"{"move-window":["mouse5"]}"#, Button::Aux2), Some(Act::MoveWindow));
        assert_eq!(mouse_binding(r#"{"move-window":["mouse5"]}"#, Button::Aux), None, "mouse 4 and 5 are distinct");
        let rotate = MouseBindings::from_json(r#"{"rotate":["rmb"]}"#);
        assert_eq!(rotate.override_action(Button::Right, 0, Mac), Some(MouseAction::Rotate));
        assert_eq!(rotate.override_action(Button::Left, CMD, Mac), None, "the old chord is released");
    }
}
