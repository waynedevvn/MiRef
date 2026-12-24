//! Empty board stage and file drag-over drop hint overlay (`26-empty-board.html`).
use crate::action::Action;
use crate::i18n::tr;
use crate::panels::import_media;
use crate::ui::{BadgeTone, ButtonKind, Node, Tone, Value, Widget};
use crate::{Core, Effect, Event, sync, theme};

/// Build the empty board stage and/or active file drop hint overlay, or `None` when neither is shown.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    let show_empty = core.board.as_ref().is_some_and(|board| board.items().is_empty());
    let show_drop = core.media.dragging_files && core.caps.import && core.caps.edit;
    if !show_empty && !show_drop {
        return None;
    }
    let mut children = Vec::new();
    if show_empty {
        children.push(build_stage(core));
    }
    if show_drop {
        children.push(build_drop_hint(core));
    }
    Some(Node::with("empty", Widget::Stack { gap: theme::SPACE_24 }, children))
}

fn build_stage(core: &Core) -> Node {
    let ro = sync::read_only(core);
    let fan = Node::with(
        "empty:fan",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "empty:fan:1",
                Widget::Badge {
                    label: String::new(),
                    tone: BadgeTone::Neutral,
                    icon: Some("import-media.svg".into()),
                    dot: false,
                },
            ),
            Node::leaf(
                "empty:fan:2",
                Widget::Badge {
                    label: String::new(),
                    tone: BadgeTone::Neutral,
                    icon: Some("play.svg".into()),
                    dot: false,
                },
            ),
            Node::leaf(
                "empty:fan:3",
                Widget::Badge {
                    label: String::new(),
                    tone: BadgeTone::Neutral,
                    icon: Some("tool-draw.svg".into()),
                    dot: false,
                },
            ),
        ],
    );
    let mut action_buttons = Vec::new();
    if core.caps.allows(Action::ImportMedia) {
        action_buttons.push(Node::leaf(
            "empty:import",
            Widget::ActionButton {
                label: tr("Import media").into_owned(),
                icon: Some("plus.svg".into()),
                shortcut: None,
                kind: ButtonKind::Gold,
                disabled: ro,
            },
        ));
    }
    if core.caps.allows(Action::SampleBoard) {
        action_buttons.push(Node::leaf(
            "empty:sample",
            Widget::ActionButton {
                label: tr("Try a sample board").into_owned(),
                icon: Some("chevron-right.svg".into()),
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: ro,
            },
        ));
    }
    if core.caps.allows(Action::LanSync) {
        action_buttons.push(Node::leaf(
            "empty:join",
            Widget::ActionButton {
                label: tr("Join a board").into_owned(),
                icon: Some("lan-wifi.svg".into()),
                shortcut: None,
                kind: ButtonKind::Surface,
                disabled: false,
            },
        ));
    }
    let foot = Node::with(
        "empty:foot",
        Widget::Row { gap: theme::SPACE_4 },
        vec![
            Node::leaf(
                "empty:foot:pre",
                Widget::Text { text: tr("Your work saves automatically on this device. Press").into_owned(), tone: Tone::Muted },
            ),
            Node::leaf("empty:foot:key", Widget::Kbd { keys: "?".into(), boxed: true }),
            Node::leaf("empty:foot:post", Widget::Text { text: tr("for shortcuts.").into_owned(), tone: Tone::Muted }),
        ],
    );
    if !core.caps.edit {
        return Node::with("empty:stage", Widget::Stack { gap: theme::SPACE_12 }, vec![
            fan,
            Node::leaf("empty:title", Widget::Text { text: tr("This board is empty.").into_owned(), tone: Tone::Normal }),
            Node::leaf("empty:body", Widget::Text {
                text: tr("You can view this board but not edit it.").into_owned(), tone: Tone::Muted,
            }),
        ]);
    }
    let mut children = vec![
        fan,
        Node::leaf("empty:title", Widget::Text { text: tr("Every idea starts somewhere.").into_owned(), tone: Tone::Normal }),
        Node::leaf(
            "empty:body",
            Widget::Text {
                text: tr("Drop images, GIFs or videos onto your board.\n\
Add a link, sketch a thought, or paste from your clipboard.").into_owned(),
                tone: Tone::Muted,
            },
        ),
    ];
    if !action_buttons.is_empty() {
        children.push(Node::with("empty:actions", Widget::Row { gap: theme::SPACE_10 }, action_buttons));
    }
    if core.caps.allows(Action::OpenShortcuts) {
        children.push(foot);
    }
    Node::with("empty:stage", Widget::Stack { gap: theme::SPACE_12 }, children)
}

fn build_drop_hint(core: &Core) -> Node {
    let mut children = vec![
        Node::leaf(
            "empty:drop-hint:icon",
            Widget::Badge {
                label: String::new(),
                tone: BadgeTone::Gold,
                icon: Some("upload.svg".into()),
                dot: false,
            },
        ),
        Node::with(
            "empty:drop-hint:copy",
            Widget::Stack { gap: theme::SPACE_2 },
            vec![
                Node::leaf(
                    "empty:drop-hint:title",
                    Widget::Text { text: tr("Drop your references here").into_owned(), tone: Tone::Normal },
                ),
                Node::leaf(
                    "empty:drop-hint:body",
                    Widget::Text {
                        text: if core.board.is_some() {
                            tr("Images, GIF, video or a media URL")
                        } else {
                            tr("Supports PureRef (.pur), MiRef (.mir), images, GIFs, and video.")
                        }
                        .into_owned(),
                        tone: Tone::Muted,
                    },
                ),
            ],
        ),
    ];
    if let Some((first, extra)) = &core.media.drag_preview {
        let mut preview = vec![
            Node::leaf(
                "empty:drop-hint:file",
                Widget::Badge {
                    label: first.clone(),
                    tone: BadgeTone::Neutral,
                    icon: Some("import-media.svg".into()),
                    dot: false,
                },
            ),
        ];
        if *extra > 0 {
            preview.push(Node::leaf(
                "empty:drop-hint:extra",
                Widget::Badge { label: format!("+{extra}"), tone: BadgeTone::Neutral, icon: None, dot: false },
            ));
        }
        children.push(Node::with("empty:drop-hint:preview", Widget::Row { gap: theme::SPACE_6 }, preview));
    }
    Node::with("empty:drop-hint", Widget::Island { solid: true, gap: theme::SPACE_14 }, children)
}

/// Apply a user click on the empty board buttons.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    match id {
        "empty:import" => {
            if !core.caps.allows(Action::ImportMedia) || sync::read_only(core) {
                return Vec::new();
            }
            import_media::open(core);
            vec![Effect::View]
        }
        "empty:sample" => {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::SampleBoard), &state)
        }
        "empty:join" => {
            let state = core.ui_state(false, false);
            core.dispatch(Event::Run(Action::LanSync), &state)
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library;
    use crate::library::tests::setup;

    #[test]
    fn sample_board_on_empty() {
        let (mut core, _, _) = setup();
        library::create(&mut core, "Untitled board", "");
        let tree = build(&core).unwrap();
        assert!(matches!(
            &tree.find("empty:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Every idea starts somewhere."
        ));
        assert!(matches!(
            &tree.find("empty:import").unwrap().widget,
            Widget::ActionButton { label, kind: ButtonKind::Gold, .. } if label == "Import media"
        ));
        assert!(matches!(
            &tree.find("empty:sample").unwrap().widget,
            Widget::ActionButton { label, kind: ButtonKind::Surface, .. } if label == "Try a sample board"
        ));
        assert!(tree.find("empty:drop-hint").is_none());
        assert!(core.panel(crate::ui::Panel::Empty).unwrap().find("empty:title").is_some());

        core.dispatch(Event::DragFiles(true), &Default::default());
        let drag_tree = build(&core).unwrap();
        assert!(matches!(
            &drag_tree.find("empty:drop-hint:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Drop your references here"
        ));
        core.dispatch(Event::DragFiles(false), &Default::default());

        let effects = handle(&mut core, "empty:sample", Value::Click);
        assert!(effects.iter().any(|e| matches!(e, Effect::Items { changed, .. } if changed.len() == 6)));
        let items = core.board().unwrap().items();
        assert_eq!(items.len(), 6);
        assert!(items.iter().any(|it| it.text == "Make room for an idea."));
        assert!(build(&core).is_none());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(Action::Undo), &state);
        assert!(core.board().unwrap().items().is_empty());
        assert!(build(&core).is_some());
    }
}
