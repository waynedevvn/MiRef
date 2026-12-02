//! Approved assets-only overlay HUD (`13-overlay-mode`) and focus exit hint (`12-focus-mode`).
use crate::action::Action;
use crate::i18n::tr;
use crate::ui::{ButtonKind, Node, Tone, Value, Widget};
use crate::{Core, Effect, modes, theme};

/// Global shortcut displayed in the overlay UI to toggle click-through back off (macOS default).
pub const CLICK_THROUGH_SHORTCUT: &str = "⌃⌥O";
/// Minimum interactive opacity factor in the overlay HUD slider (15%).
const MIN_OVERLAY_OPACITY: f32 = 0.15;

/// Build the overlay HUD at top center, or the focus exit hint at bottom right.
pub fn build(core: &Core) -> Option<Node> {
    core.board.as_ref()?;
    if core.modes.slideshow.is_some() { return None; }
    if core.modes.overlay {
        let ct_shortcut = crate::keys::display_for("ctrl+alt+o", core.platform);
        let exit_shortcut = core.shortcut_display(Action::OverlayMode);
        let opacity = (core.modes.opacity as f32).clamp(MIN_OVERLAY_OPACITY, 1.0);
        let pct = (core.modes.opacity * 100.0).round().clamp(0.0, 100.0) as u32;
        let hud = Node::with(
            if core.modes.click_through { "overlay:hud" } else { "overlay" },
            Widget::Island { solid: true, gap: theme::SPACE_3 },
            vec![
                icon("overlay:drag", "grip-horizontal.svg", &tr("Drag to move"), false),
                Node::leaf("overlay:sep-1", Widget::Divider),
                button("overlay:fit", &tr("Fit assets"), "fit-all.svg", None, ButtonKind::Ghost),
                icon("overlay:top", "pin.svg", &tr("Always on top"), core.modes.overlay_on_top),
                Node::leaf("overlay:sep-2", Widget::Divider),
                Node::leaf(
                    "overlay:opacity",
                    Widget::Slider {
                        label: tr("Opacity").into_owned(),
                        value: opacity,
                        min: MIN_OVERLAY_OPACITY,
                        max: 1.0,
                        display: format!("{pct}%"),
                        disabled: false,
                    },
                ),
                button(
                    "overlay:click-through",
                    &tr("Click-through"),
                    "tool-select.svg",
                    Some(&ct_shortcut),
                    if core.modes.click_through { ButtonKind::GoldSoft } else { ButtonKind::Ghost },
                ),
                Node::leaf("overlay:sep-3", Widget::Divider),
                button("overlay:exit", &tr("Exit overlay"), "close.svg", exit_shortcut.as_deref(), ButtonKind::Surface),
            ],
        );
        if core.modes.click_through {
            let hint = Node::with(
                "overlay:ct-hint",
                Widget::Island { solid: true, gap: theme::SPACE_6 },
                vec![
                    Node::leaf(
                        "overlay:ct-label",
                        Widget::Text { text: tr("Click-through on — press").into_owned(), tone: Tone::Muted },
                    ),
                    Node::leaf(
                        "overlay:ct-key",
                        Widget::Kbd { keys: ct_shortcut, boxed: true },
                    ),
                    Node::leaf(
                        "overlay:ct-tail",
                        Widget::Text { text: tr("to unlock").into_owned(), tone: Tone::Muted },
                    ),
                ],
            );
            return Some(Node::with("overlay", Widget::Stack { gap: theme::SPACE_6 }, vec![hud, hint]));
        }
        return Some(hud);
    }
    core.modes.focus.then(|| {
        let focus_sc = core.shortcut_display(Action::FocusMode);
        button("focus:exit", &tr("Exit focus mode"), "eye.svg", focus_sc.as_deref(), ButtonKind::Ghost)
    })
}

/// Handle overlay HUD controls, opacity slider, and click-through updates.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if let ("overlay:opacity", Value::Number(opacity)) = (id, &value) {
        let factor = if *opacity > 1.0 { *opacity / 100.0 } else { *opacity };
        return modes::configure_overlay(core, factor, core.modes.click_through);
    }
    if let ("overlay:click-through", Value::Bool(on)) = (id, &value) {
        return modes::configure_overlay(core, core.modes.opacity, *on);
    }
    if !matches!(value, Value::Click) { return Vec::new(); }
    match id {
        // Idempotent escape from any click-through (pill, window activation, global hotkey).
        modes::CLICK_THROUGH_OFF => modes::click_through_off(core),
        "overlay:exit" if core.modes.overlay => modes::run(core, Action::OverlayMode),
        "focus:exit" if core.modes.focus => modes::run(core, Action::FocusMode),
        "overlay:fit" if core.modes.overlay => {
            if modes::camera_locked(core) {
                vec![Effect::Notice(tr("Camera is locked.").into_owned()), Effect::View]
            } else {
                modes::fit(core, false)
            }
        }
        "overlay:top" if core.modes.overlay => modes::toggle_overlay_on_top(core),
        "overlay:click-through" if core.modes.overlay => {
            modes::configure_overlay(core, core.modes.opacity, !core.modes.click_through)
        }
        "overlay:opacity" if core.modes.overlay => vec![Effect::View],
        "overlay:drag" if core.modes.overlay => vec![Effect::DragWindow],
        _ => Vec::new(),
    }
}

pub(crate) fn button(id: &str, label: &str, icon: &str, shortcut: Option<&str>, kind: ButtonKind) -> Node {
    Node::leaf(id, Widget::ActionButton {
        label: label.into(), icon: Some(icon.into()), shortcut: shortcut.map(str::to_owned), kind, disabled: false,
    })
}

fn icon(id: &str, asset: &str, tooltip: &str, selected: bool) -> Node {
    Node::leaf(id, Widget::IconButton {
        icon: asset.into(), tooltip: tooltip.into(), selected, disabled: false,
    })
}
