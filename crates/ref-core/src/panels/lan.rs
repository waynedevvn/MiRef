//! "Join a board": paste the link you were sent (`Action::LanSync`, id kept for saved shortcuts).
//! Sharing itself (status, progress, retry, firewall hint) lives in the Share dialog.
use crate::i18n::tr;
use crate::panels::share::muted;
use crate::theme;
use crate::ui::{ButtonKind, Node, Panel, Value, Widget};
use crate::{sync, Core, Effect};

fn action_btn(id: &str, label: &str, kind: ButtonKind, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton { label: label.into(), icon: None, shortcut: None, kind, disabled })
}

/// Build the Join dialog only while it is open.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::Lan) {
        return None;
    }
    let link = core.sync.join_link.trim();
    let mut children = vec![Node::with(
        "lan:join-row",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "lan:join-link",
                Widget::Field {
                    label: String::new(),
                    value: core.sync.join_link.clone(),
                    placeholder: tr("Paste the link you were sent").into_owned(),
                    max_len: 1024,
                    error: String::new(),
                    disabled: false,
                },
            ),
            action_btn("lan:join", &tr("Join"), ButtonKind::Gold, link.is_empty()),
        ],
    )];
    // A relay saved per board by older builds still applies; offer only a way back to the default.
    if let Some(board) = core.board_id.as_deref()
        && !sync::config(core, board).relay_url.trim().is_empty()
    {
        children.push(Node::with(
            "lan:relay-reset-row",
            Widget::Row { gap: theme::SPACE_8 },
            vec![
                muted("lan:relay-note", tr("This board uses its own connection server.")),
                action_btn("lan:relay-reset", &tr("Reset"), ButtonKind::Ghost, false),
            ],
        ));
    }
    Some(Node::with("lan", Widget::Dialog { title: tr("Join a board").into_owned() }, children))
}

/// Join a pasted link, reset an old per-board relay, or close.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if core.dialog != Some(Panel::Lan) {
        return vec![];
    }
    match (id, value) {
        ("lan" | "lan:done", Value::Click) => {
            core.sync.relay_draft = None;
            core.sync.relay_error.clear();
            core.dialog = None;
            vec![Effect::View]
        }
        ("lan:join-link", Value::Text(link)) => {
            core.sync.join_link = link.chars().take(1024).collect();
            vec![Effect::View]
        }
        ("lan:join", Value::Click) => {
            let raw = core.sync.join_link.trim().to_owned();
            if raw.is_empty() {
                return vec![];
            }
            // Route the pasted link through the tab destination chooser; a single-board core joins directly.
            let effects = core.open_or_intent(crate::OpenSource::Link(raw), crate::OpenDisposition::Default);
            if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
                core.sync.join_link.clear();
                core.dialog = None;
            }
            effects
        }
        ("lan:relay-reset", Value::Click) => match core.board_id.clone() {
            Some(board) => sync::set_relay_url(core, &board, ""),
            None => vec![],
        },
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::tests::core as access_core;
    use crate::sync::BoardSyncConfig;

    #[test]
    fn join_dialog_is_one_field_and_one_button() {
        let mut core = access_core(7);
        core.board_id = Some("board-1".into());
        core.dialog = Some(Panel::Lan);
        let tree = build(&core).unwrap();
        assert!(matches!(&tree.widget, Widget::Dialog { title } if title == "Join a board"));
        assert!(matches!(
            &tree.find("lan:join-link").unwrap().widget,
            Widget::Field { placeholder, .. } if placeholder == "Paste the link you were sent"
        ));
        for gone in ["lan:enabled", "lan:state", "lan:peers", "lan:relay-url", "lan:foot-status", "lan:relay-reset"] {
            assert!(tree.find(gone).is_none(), "{gone}");
        }

        // A relay saved per board by an older build is honoured and can be reset.
        sync::set_config(&core, "board-1", &BoardSyncConfig { lan: true, relay_url: "https://old.relay/".into(), ..Default::default() }).unwrap();
        assert!(build(&core).unwrap().find("lan:relay-reset").is_some());
        handle(&mut core, "lan:relay-reset", Value::Click);
        assert_eq!(sync::config(&core, "board-1").relay_url, "");
        assert!(build(&core).unwrap().find("lan:relay-reset").is_none());
    }

    #[test]
    fn lan_join_link_is_live_and_enables_join_while_typing() {
        assert!(crate::ui::field_is_live("lan:join-link"));
        let mut core = access_core(7);
        core.dialog = Some(Panel::Lan);
        let before = build(&core).unwrap();
        assert!(matches!(before.find("lan:join").unwrap().widget, Widget::ActionButton { disabled: true, .. }));
        handle(&mut core, "lan:join-link", Value::Text("miref://board/b1?peer=abc".into()));
        let after = build(&core).unwrap();
        assert!(matches!(after.find("lan:join").unwrap().widget, Widget::ActionButton { disabled: false, .. }));
    }
}
