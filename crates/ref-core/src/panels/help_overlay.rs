//! The help overlay of mouse and key controls (`⌃H`, `#93`): a read-only quick-reference card
//! built from the shortcuts catalog.
use crate::i18n::{tr, tr_str};
use crate::keys::{self, KeyToken};
use crate::theme;
use crate::ui::{ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect};

/// Catalog sections shown on the card, in order (the most used controls).
const SECTIONS: [&str; 3] = ["canvas", "modes", "edit"];
/// Rows shown per section.
const ROWS: usize = 8;

fn chord_text(tokens: &[KeyToken]) -> String {
    tokens
        .iter()
        .map(|token| match token {
            KeyToken::Key(key) => (*key).to_owned(),
            KeyToken::Sep(sep) => format!(" {sep} "),
        })
        .collect()
}

/// Build the help overlay tree while it is open.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::HelpOverlay) {
        return None;
    }
    let catalog = keys::catalog_for(core.platform);
    let mut children = vec![Node::leaf(
        "helpOverlay:hint",
        Widget::Text { text: tr("Quick reference. Full list: Help → Keyboard shortcuts.").into_owned(), tone: Tone::Muted },
    )];
    // Named sections first, then fill with the first catalog sections when a name is absent.
    let mut picked: Vec<_> = SECTIONS.iter().filter_map(|id| catalog.iter().find(|s| s.id == *id)).collect();
    if picked.is_empty() {
        picked = catalog.iter().take(3).collect();
    }
    for section in picked {
        let rows = section
            .entries
            .iter()
            .take(ROWS)
            .enumerate()
            .map(|(i, entry)| {
                Node::with(
                    format!("helpOverlay:{}:{i}", section.id),
                    Widget::Row { gap: theme::SPACE_8 },
                    vec![
                        Node::leaf(
                            format!("helpOverlay:{}:{i}:label", section.id),
                            Widget::Text { text: tr_str(entry.label).into_owned(), tone: Tone::Normal },
                        ),
                        Node::leaf(
                            format!("helpOverlay:{}:{i}:keys", section.id),
                            Widget::Kbd { keys: chord_text(entry.keys), boxed: true },
                        ),
                    ],
                )
            })
            .collect();
        children.push(Node::with(
            format!("helpOverlay:group:{}", section.id),
            Widget::Group { title: tr_str(section.title).into_owned() },
            rows,
        ));
    }
    children.push(Node::leaf(
        "helpOverlay:done",
        Widget::ActionButton { label: tr("Close").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Gold, disabled: false },
    ));
    Some(Node::with("helpOverlay", Widget::Dialog { title: tr("Quick reference").into_owned() }, children))
}

/// Handle a change made inside the help overlay.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if matches!(id, "helpOverlay" | "helpOverlay:done") && matches!(value, Value::Click) {
        core.dialog = None;
        return vec![Effect::View];
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;
    use crate::action::Action;
    use crate::library::tests::Memory;

    #[test]
    fn opens_from_the_action_lists_controls_and_closes() {
        let mut core = Core::new(Box::new(Memory::default()), 1);
        assert!(build(&core).is_none());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::OpenHelpOverlay), &state);
        let tree = core.panel(Panel::HelpOverlay).expect("overlay open");
        assert!(tree.find("helpOverlay:done").is_some());
        let chip = tree.find("helpOverlay:canvas:0:keys").expect("first canvas control listed");
        assert!(matches!(&chip.widget, Widget::Kbd { keys, .. } if !keys.is_empty()));
        assert!(tree.find("helpOverlay:group:edit").is_some());
        core.dispatch(Event::Ui(Panel::HelpOverlay, "helpOverlay:done".into(), Value::Click), &state);
        assert!(core.dialog.is_none());
    }

    #[test]
    fn the_action_toggles_the_overlay() {
        let mut core = Core::new(Box::new(Memory::default()), 1);
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::OpenHelpOverlay), &state);
        assert_eq!(core.dialog, Some(Panel::HelpOverlay));
        core.dispatch(Event::Run(Action::OpenHelpOverlay), &state);
        assert!(core.dialog.is_none());
    }

    #[test]
    fn a_dialog_that_builds_nothing_is_not_left_open() {
        let mut core = Core::new(Box::new(Memory::default()), 1);
        core.modes.focus = true;
        let state = core.ui_state(false, false);
        let fx = core.dispatch(Event::Run(Action::OpenHelpOverlay), &state);
        assert!(core.dialog.is_none());
        assert!(fx.is_empty());
    }
}
