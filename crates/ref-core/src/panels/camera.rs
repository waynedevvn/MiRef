//! Bottom-right camera controls floating island (`10-board.html`, `11-board-working.html`).
use crate::action::Action;
use crate::i18n::{tr, tr_key};
use crate::settings;
use crate::ui::{BadgeTone, ButtonKind, Node, Value, Widget};
use crate::{Core, Effect, Event, theme};

/// Tooltip shown on the zoom percentage reset button (`camera:zoom`).
pub const RESET_ZOOM_TOOLTIP: &str = tr_key("Reset to 100%");

/// Popover id of the compact zoom chip's menu.
const ZOOM_MENU: &str = "camera:zoom-menu";

/// Build the bottom-right undo, redo, zoom and fit island, or `None` when no board is open.
pub fn build(core: &Core) -> Option<Node> {
    core.board.as_ref()?;
    let state = core.ui_state(false, false);
    let z = core.camera().zoom * 100.;
    // Below 1% whole percents read "0%": keep one decimal there.
    let pct = if z < 0.95 { format!("{z:.1}%") } else { format!("{z:.0}%") };
    if core.compact {
        return Some(with_pills(core, build_compact(core, &state, pct)));
    }

    let mut controls = Vec::new();
    if core.caps.allows(Action::Undo) {
        controls.push(icon_btn("camera:undo", "undo.svg", &tr("Undo"), !state.can_undo));
        controls.push(icon_btn("camera:redo", "redo.svg", &tr("Redo"), !state.can_redo));
        controls.push(Node::leaf("camera:sep-1", Widget::Divider));
    }
    controls.extend([
        icon_btn("camera:zoom-out", "minus.svg", &tr("Zoom out"), false),
        Node::leaf(
            "camera:zoom",
            Widget::ActionButton {
                label: pct,
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: false,
            },
        ),
        icon_btn("camera:zoom-in", "plus.svg", &tr("Zoom in"), false),
        Node::leaf("camera:sep-2", Widget::Divider),
        Node::leaf(
            "camera:fit",
            Widget::ActionButton {
                label: tr("Fit board").into_owned(),
                icon: None,
                shortcut: None,
                kind: ButtonKind::Ghost,
                disabled: !state.has_items,
            },
        ),
    ]);
    let island = Node::with("camera", Widget::Island { solid: false, gap: theme::SPACE_3 }, controls);
    Some(with_pills(core, island))
}

/// Stack the Flipped and Snap to grid pills over the camera controls.
fn with_pills(core: &Core, island: Node) -> Node {
    let mut pills = Vec::new();
    if core.view_flipped() {
        pills.push(Node::leaf(
            "camera:flipped",
            Widget::Badge {
                label: tr("Flipped").into_owned(),
                tone: BadgeTone::Gold,
                icon: Some("flip-horizontal.svg".into()),
                dot: false,
            },
        ));
    }
    let snap_on = core.settings().get("snap") == Some(&settings::Value::Bool(true));
    if core.working() && snap_on && !core.chrome_receded() {
        pills.push(Node::leaf(
            "camera:snap",
            Widget::Badge {
                label: tr("Snap to grid").into_owned(),
                tone: BadgeTone::Neutral,
                icon: Some("snap-grid.svg".into()),
                dot: false,
            },
        ));
    }
    if let [pill] = pills.as_slice() {
        return Node::with("camera:wrap", Widget::Stack { gap: theme::SPACE_6 }, vec![pill.clone(), island]);
    }
    if !pills.is_empty() {
        let row = Node::with("camera:pills", Widget::Row { gap: theme::SPACE_6 }, pills);
        return Node::with("camera:wrap", Widget::Stack { gap: theme::SPACE_6 }, vec![row, island]);
    }
    island
}

/// The phone control row's right side (spec 2026-11-22): undo, redo and a zoom chip whose menu holds zoom in,
/// zoom out, reset to 100 % and fit board. A row, not an island: the shell draws each chip on its own.
fn build_compact(core: &Core, state: &crate::action::State, pct: String) -> Node {
    let mut controls = Vec::new();
    if core.caps.allows(Action::Undo) {
        controls.push(icon_btn("camera:undo", "undo.svg", &tr("Undo"), !state.can_undo));
        controls.push(icon_btn("camera:redo", "redo.svg", &tr("Redo"), !state.can_redo));
    }
    let open = core.popover.as_deref() == Some(ZOOM_MENU);
    let trigger = Node::leaf(
        "camera:zoom",
        Widget::ActionButton { label: pct, icon: None, shortcut: None, kind: ButtonKind::Surface, disabled: false },
    );
    let item = |id: &str, icon: &str, label: &str, disabled: bool| {
        Node::leaf(
            id,
            Widget::Button {
                label: label.into(),
                icon: Some(icon.into()),
                shortcut: None,
                selected: false,
                disabled,
                danger: false,
                swatch: None,
            },
        )
    };
    let menu = Node::with(
        "camera:zoom-menu:list",
        Widget::Menu,
        vec![
            item("camera:zoom-in", "plus.svg", &tr("Zoom in"), false),
            item("camera:zoom-out", "minus.svg", &tr("Zoom out"), false),
            item("camera:reset", "reset.svg", &tr(RESET_ZOOM_TOOLTIP), false),
            item("camera:fit", "fit-all.svg", &tr("Fit board"), !state.has_items),
        ],
    );
    controls.push(Node::with(ZOOM_MENU, Widget::Popover { trigger: Box::new(trigger), open, width: None }, vec![menu]));
    Node::with("camera", Widget::Row { gap: theme::SPACE_6 }, controls)
}

/// Apply a click on one of the camera island buttons.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    if core.compact {
        return handle_compact(core, id);
    }
    let action = match id {
        "camera:undo" => Action::Undo,
        "camera:redo" => Action::Redo,
        "camera:zoom-out" => Action::ZoomOut,
        "camera:zoom" => Action::ActualSize,
        "camera:zoom-in" => Action::ZoomIn,
        "camera:fit" => Action::FitAll,
        _ => return Vec::new(),
    };
    let state = core.ui_state(false, false);
    core.dispatch(Event::Run(action), &state)
}

fn handle_compact(core: &mut Core, id: &str) -> Vec<Effect> {
    let action = match id {
        "camera:zoom" | "camera:zoom-menu" => {
            core.popover = if core.popover.as_deref() == Some(ZOOM_MENU) { None } else { Some(ZOOM_MENU.into()) };
            return vec![Effect::View];
        }
        "camera:undo" => Action::Undo,
        "camera:redo" => Action::Redo,
        // Zoom in and out keep the menu open so the user can tap again and watch the chip.
        "camera:zoom-out" => Action::ZoomOut,
        "camera:zoom-in" => Action::ZoomIn,
        "camera:reset" => Action::ActualSize,
        "camera:fit" => Action::FitAll,
        _ => return Vec::new(),
    };
    if matches!(action, Action::ActualSize | Action::FitAll) {
        core.popover = None;
    }
    let state = core.ui_state(false, false);
    let mut effects = core.dispatch(Event::Run(action), &state);
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

fn icon_btn(id: &str, icon: &str, tooltip: &str, disabled: bool) -> Node {
    Node::leaf(
        id,
        Widget::IconButton {
            icon: icon.into(),
            tooltip: tooltip.into(),
            selected: false,
            disabled,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::ui::Panel;
    use crate::Store;

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _name: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn camera_controls_reflect_zoom_and_snap_working_pill() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());

        let tree = core.panel(Panel::Camera).unwrap();
        assert!(matches!(
            &tree.find("camera:zoom").unwrap().widget,
            Widget::ActionButton { label, .. } if label == "100%"
        ));
        assert!(matches!(
            &tree.find("camera:fit").unwrap().widget,
            Widget::ActionButton { label, disabled: true, .. } if label == "Fit board"
        ));

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Camera, "camera:zoom-in".into(), Value::Click), &state);
        assert!(core.camera().zoom > 1.0);
        core.dispatch(Event::Ui(Panel::Camera, "camera:zoom".into(), Value::Click), &state);
        assert!((core.camera().zoom - 1.0).abs() < 1e-6);

        core.dispatch(Event::Set("snap".into(), settings::Value::Bool(true)), &state);
        core.working = true;
        let working_tree = core.panel(Panel::Camera).unwrap();
        assert!(matches!(
            &working_tree.find("camera:snap").unwrap().widget,
            Widget::Badge { label, .. } if label == "Snap to grid"
        ));
    }
}
