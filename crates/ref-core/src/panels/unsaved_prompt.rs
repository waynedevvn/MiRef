//! The unsaved scene prompt (`#107`, `unsavedSceneBehavior`). Hosts send `Event::CloseRequested` only for scenes
//! that do not autosave (an external `.pur` or an unkept scene); library boards never prompt.
use crate::action::Action;
use crate::i18n::{tr, trf};
use crate::library;
use crate::theme;
use crate::ui::{ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::{Core, Effect};

fn behavior(core: &Core) -> &str {
    match core.settings.get("unsavedSceneBehavior") {
        Some(crate::settings::Value::Text(choice)) => choice.as_str(),
        _ => "ask",
    }
}

/// Draft key: the scene mark a pending save-and-close wrote; set until `Event::ExternalPurSaved`.
const SAVING_KEY: &str = ":scene:closeSaving";

/// Save, and close only once the shell reports the write on disk (`Event::ExternalPurSaved`): the scene
/// stays unsaved until then, so a failed write (or no file to write) never loses the board.
fn save_and_close(core: &mut Core) -> Vec<Effect> {
    let Some(mark) = library::scene_save_mark(core) else { return Vec::new() };
    core.setting_drafts.insert(SAVING_KEY.into(), mark);
    let mut effects = Vec::new();
    let lossy = library::pur_lossy_items(core);
    if lossy > 0 {
        effects.push(Effect::Notice(trf(
            "{count} items are simplified in the PureRef file (tables, connectors, shapes, stickers, shaped crops, colour adjustments).",
            &[("count", &lossy.to_string())],
        )));
    }
    effects.extend([Effect::SaveExternalPur, Effect::View]);
    effects
}

/// `Event::ExternalPurSaved`: report a failed write (an empty message = the shell already did) and finish a
/// pending save-and-close or periodic save. A failed save keeps the scene open and unsaved, and an older
/// periodic save finishing never clears or closes a newer pending save-and-close.
pub fn on_saved(core: &mut Core, mark: Option<String>, error: Option<String>) -> Vec<Effect> {
    cut!();
    let close_mark = core.setting_drafts.get(SAVING_KEY).cloned();
    let periodic_mark = core.setting_drafts.get(library::PERIODIC_SAVING_KEY).cloned();
    match error {
        None => {
            if let Some(saved_mark) = mark {
                if close_mark.is_none() && periodic_mark.is_none() {
                    return Vec::new();
                }
                library::mark_scene_saved_at(core, saved_mark.clone());
                if periodic_mark.as_deref().is_some_and(|p| library::mark_covers(&saved_mark, p)) {
                    core.setting_drafts.remove(library::PERIODIC_SAVING_KEY);
                }
                if close_mark.as_deref().is_some_and(|c| library::mark_covers(&saved_mark, c)) {
                    core.setting_drafts.remove(SAVING_KEY);
                    return vec![Effect::Perform(Action::CloseTab), Effect::View];
                }
                vec![Effect::View]
            } else {
                let close_mark = core.setting_drafts.remove(SAVING_KEY);
                let periodic_mark = core.setting_drafts.remove(library::PERIODIC_SAVING_KEY);
                match (close_mark, periodic_mark) {
                    (Some(m), _) => {
                        library::mark_scene_saved_at(core, m);
                        vec![Effect::Perform(Action::CloseTab), Effect::View]
                    }
                    (None, Some(m)) => {
                        library::mark_scene_saved_at(core, m);
                        vec![Effect::View]
                    }
                    (None, None) => Vec::new(),
                }
            }
        }
        Some(message) => {
            if let Some(failed_mark) = mark.as_deref() {
                if periodic_mark.as_deref() == Some(failed_mark) {
                    core.setting_drafts.remove(library::PERIODIC_SAVING_KEY);
                }
                if close_mark.as_deref() == Some(failed_mark) {
                    core.setting_drafts.remove(SAVING_KEY);
                }
            } else {
                core.setting_drafts.remove(SAVING_KEY);
                core.setting_drafts.remove(library::PERIODIC_SAVING_KEY);
            }
            if message.is_empty() {
                vec![Effect::View]
            } else {
                vec![
                    Effect::Error(trf("Couldn't save the PureRef file: {error}", &[("error", &message)])),
                    Effect::View,
                ]
            }
        }
    }
}

/// Build the unsaved prompt tree while it is open.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::UnsavedPrompt) {
        return None;
    }
    let title = core.board.as_ref().map(|b| b.title().to_owned()).unwrap_or_default();
    let button = |id: &str, label: String, kind: ButtonKind| {
        Node::leaf(id, Widget::ActionButton { label, icon: None, shortcut: None, kind, disabled: false })
    };
    Some(Node::with(
        "unsavedPrompt",
        Widget::Dialog { title: tr("Save changes to this scene?").into_owned() },
        vec![
            Node::leaf(
                "unsavedPrompt:body",
                Widget::Text {
                    text: trf("Your changes to “{title}” are not saved to its PureRef file yet.", &[("title", &title)]),
                    tone: Tone::Normal,
                },
            ),
            Node::with(
                "unsavedPrompt:footer",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    button("unsavedPrompt:discard", tr("Don't save").into_owned(), ButtonKind::DangerQuiet),
                    button("unsavedPrompt:cancel", tr("Cancel").into_owned(), ButtonKind::Surface),
                    button("unsavedPrompt:save", tr("Save").into_owned(), ButtonKind::Gold),
                ],
            ),
        ],
    ))
}

/// Handle a change made inside the unsaved prompt.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    match id {
        "unsavedPrompt" | "unsavedPrompt:cancel" => {
            core.dialog = None;
            vec![Effect::View]
        }
        "unsavedPrompt:save" => {
            core.dialog = None;
            save_and_close(core)
        }
        "unsavedPrompt:discard" => {
            core.dialog = None;
            library::mark_scene_saved(core);
            vec![Effect::Perform(Action::CloseTab), Effect::View]
        }
        _ => Vec::new(),
    }
}

/// `Event::CloseRequested`: open this prompt when the scene has unsaved changes. No effects = the shell may close.
pub fn on_close_requested(core: &mut Core) -> Vec<Effect> {
    cut!();
    if !library::scene_dirty(core) {
        return Vec::new();
    }
    match behavior(core) {
        "save" => save_and_close(core),
        "discard" => {
            library::mark_scene_saved(core);
            Vec::new()
        }
        _ => {
            core.dialog = Some(Panel::UnsavedPrompt);
            core.popover = None;
            vec![Effect::View]
        }
    }
}

#[cfg(all(test, feature = "cpu-export"))]
mod tests {
    use super::*;
    use crate::library::tests::{setup, successful};

    fn edited() -> Core {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "Scene", ""));
        assert!(on_close_requested(&mut core).is_empty(), "a clean scene closes at once");
        let note = library::item("n", ref_editor::Kind::Note, 0., 0.);
        successful(core.commit_board(ref_editor::Command::Put { items: vec![note] }));
        core
    }

    #[test]
    fn close_follows_unsaved_scene_behavior() {
        let mut core = edited();
        assert_eq!(on_close_requested(&mut core), vec![Effect::View]);
        assert_eq!(core.dialog, Some(Panel::UnsavedPrompt));
        assert!(build(&core).is_some());
        // Cancel dismisses the prompt and keeps the scene dirty and open (no CloseTab).
        assert_eq!(handle(&mut core, "unsavedPrompt:cancel", Value::Click), vec![Effect::View]);
        assert_eq!(core.dialog, None);
        assert!(library::scene_dirty(&core));
        assert_eq!(on_close_requested(&mut core), vec![Effect::View]);
        assert_eq!(handle(&mut core, "unsavedPrompt:save", Value::Click), vec![Effect::SaveExternalPur, Effect::View]);
        assert!(library::scene_dirty(&core), "unsaved until the write is on disk");
        // A failed (or impossible) write keeps the scene open and unsaved.
        assert!(matches!(on_saved(&mut core, None, Some("disk full".into())).as_slice(), [Effect::Error(_), Effect::View]));
        assert!(library::scene_dirty(&core));
        assert!(on_saved(&mut core, None, None).is_empty(), "no pending save: nothing to close");
        handle(&mut core, "unsavedPrompt:save", Value::Click);
        let mark = library::scene_save_mark(&core);
        assert_eq!(on_saved(&mut core, mark, None), vec![Effect::Perform(Action::CloseTab), Effect::View]);
        assert!(on_close_requested(&mut core).is_empty(), "the saved scene then closes");

        // Discard marks clean and requests CloseTab immediately.
        let mut discard_core = edited();
        assert_eq!(on_close_requested(&mut discard_core), vec![Effect::View]);
        assert_eq!(
            handle(&mut discard_core, "unsavedPrompt:discard", Value::Click),
            vec![Effect::Perform(Action::CloseTab), Effect::View]
        );
        assert!(!library::scene_dirty(&discard_core));

        for (choice, want) in [("save", vec![Effect::SaveExternalPur, Effect::View]), ("discard", vec![])] {
            let mut core = edited();
            core.settings.set("unsavedSceneBehavior", crate::settings::Value::Text(choice.into())).unwrap();
            assert_eq!(on_close_requested(&mut core), want, "{choice}");
            assert_eq!(core.dialog, None);
        }
    }

    #[test]
    fn periodic_save_completion_does_not_close_newer_save_and_close() {
        let mut core = edited();
        core.settings.set("periodicSave", crate::settings::Value::Bool(true)).unwrap();
        core.settings.set("periodicSaveMinutes", crate::settings::Value::Int(1)).unwrap();
        // Prime the periodic-save timer, then fire an in-flight periodic save at mark_1.
        assert!(library::tick_periodic_save(&mut core, 1_000).is_empty());
        assert_eq!(library::tick_periodic_save(&mut core, 61_000), vec![Effect::SaveExternalPur]);
        let mark_1 = library::scene_save_mark(&core).unwrap();

        // User makes a second edit (mark_2) while mark_1 is still writing, then clicks Save to close.
        let note2 = library::item("n2", ref_editor::Kind::Note, 40., 40.);
        successful(core.commit_board(ref_editor::Command::Put { items: vec![note2] }));
        let mark_2 = library::scene_save_mark(&core).unwrap();
        assert_ne!(mark_1, mark_2);
        assert_eq!(on_close_requested(&mut core), vec![Effect::View]);
        assert_eq!(handle(&mut core, "unsavedPrompt:save", Value::Click), vec![Effect::SaveExternalPur, Effect::View]);

        // Periodic save mark_1 finishes first: must NOT mark mark_2 clean or emit CloseTab.
        let after_periodic = on_saved(&mut core, Some(mark_1), None);
        assert_eq!(after_periodic, vec![Effect::View]);
        assert!(library::scene_dirty(&core), "mark_2 is not on disk yet");

        // Now mark_2 finishes: closes the tab and marks the scene clean.
        let after_close = on_saved(&mut core, Some(mark_2), None);
        assert_eq!(after_close, vec![Effect::Perform(Action::CloseTab), Effect::View]);
        assert!(!library::scene_dirty(&core));
    }
}
