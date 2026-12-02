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
