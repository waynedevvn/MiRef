//! The application log viewer (`#168`): shows the tail of the log text the shell reads for
//! `Effect::ReadLog`, with refresh and copy.
use crate::i18n::{tr, trf};
use crate::theme;
use crate::ui::{ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect};

/// Draft key (colon-prefixed drafts survive Settings clean-up) holding the log text shown.
const LOG_KEY: &str = ":log";
/// Most log lines kept and shown (the newest).
const MAX_LINES: usize = 400;

fn log_text(core: &Core) -> Option<&str> {
    core.setting_drafts.get(LOG_KEY).map(String::as_str)
}

/// Build the log viewer tree while it is open.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::LogViewer) {
        return None;
    }
    let body = match log_text(core) {
        None => tr("Reading the log…").into_owned(),
        Some(text) if text.trim().is_empty() => tr("The log is empty.").into_owned(),
        Some(text) => text.to_owned(),
    };
    let lines = log_text(core).map_or(0, |text| text.lines().count());
    Some(Node::with(
        "logViewer",
        Widget::Dialog { title: tr("Application log").into_owned() },
        vec![
            Node::leaf(
                "logViewer:count",
                Widget::Text {
                    text: trf("Showing the last {n} lines", &[("n", &lines.to_string())]),
                    tone: Tone::Muted,
                },
            ),
            Node::leaf("logViewer:text", Widget::Text { text: body, tone: Tone::Normal }),
            Node::with(
                "logViewer:footer",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf(
                        "logViewer:refresh",
                        Widget::ActionButton { label: tr("Refresh").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Surface, disabled: false },
                    ),
                    Node::leaf(
                        "logViewer:copy",
                        Widget::ActionButton {
                            label: tr("Copy log").into_owned(),
                            icon: None,
                            shortcut: None,
                            kind: ButtonKind::Surface,
                            disabled: log_text(core).is_none_or(|t| t.is_empty()),
                        },
                    ),
                    Node::leaf(
                        "logViewer:done",
                        Widget::ActionButton { label: tr("Close").into_owned(), icon: None, shortcut: None, kind: ButtonKind::Gold, disabled: false },
                    ),
                ],
            ),
        ],
    ))
}

/// Handle a change made inside the log viewer.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    match id {
        "logViewer" | "logViewer:done" => {
            core.dialog = None;
            core.setting_drafts.remove(LOG_KEY);
            vec![Effect::View]
        }
        "logViewer:refresh" => vec![Effect::ReadLog],
        "logViewer:copy" => match log_text(core) {
            Some(text) if !text.is_empty() => vec![Effect::Copy(text.to_owned())],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// `Event::LogContent`: show the log text read by the shell (the newest [`MAX_LINES`] lines).
pub fn on_log_content(core: &mut Core, text: String) -> Vec<Effect> {
    cut!();
    if core.dialog != Some(Panel::LogViewer) {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(MAX_LINES)..].join("\n");
    core.setting_drafts.insert(LOG_KEY.into(), tail);
    vec![Effect::View]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;
    use crate::action::Action;
    use crate::library::tests::Memory;

    #[test]
    fn opens_with_a_read_request_shows_the_newest_lines_and_closes() {
        let mut core = Core::new(Box::new(Memory::default()), 1);
        core.set_capabilities(crate::Capabilities { help_dialogs: true, library: true, ..crate::Capabilities::viewer() });
        let state = core.ui_state(false, false);
        let effects = core.dispatch(Event::Run(Action::OpenLogViewer), &state);
        assert!(effects.contains(&Effect::ReadLog), "{effects:?}");
        assert!(matches!(&core.panel(Panel::LogViewer).unwrap().find("logViewer:text").unwrap().widget, Widget::Text { text, .. } if text.contains("Reading")));
        let log: String = (0..500).map(|i| format!("line {i}\n")).collect();
        core.dispatch(Event::LogContent(log), &state);
        let tree = core.panel(Panel::LogViewer).unwrap();
        let Widget::Text { text, .. } = &tree.find("logViewer:text").unwrap().widget else { panic!() };
        assert!(text.starts_with("line 100") && text.ends_with("line 499"), "{}", &text[..20]);
        let copy = core.dispatch(Event::Ui(Panel::LogViewer, "logViewer:copy".into(), Value::Click), &state);
        assert!(matches!(copy.as_slice(), [Effect::Copy(t)] if t.ends_with("line 499")));
        core.dispatch(Event::Ui(Panel::LogViewer, "logViewer:done".into(), Value::Click), &state);
        assert!(core.dialog.is_none() && log_text(&core).is_none());
    }

    #[test]
    fn log_content_is_ignored_while_closed() {
        let mut core = Core::new(Box::new(Memory::default()), 1);
        assert!(on_log_content(&mut core, "x".into()).is_empty());
        assert!(log_text(&core).is_none());
    }
}
