//! Command palette and app/window picker dialog (stubbed in `parity1-contracts`).
use crate::action::{self, Action};
use crate::i18n::{tr, tr_str};
use crate::keys::Chord;
use crate::modes::{AppWindow, WindowLevel};
use crate::ui::{Node, Panel, Value, Widget};
use crate::{Core, Effect};

/// What the command palette is currently listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Searchable list of available actions.
    #[default]
    Commands,
    /// Picker for the target application or window of "Always on top of…".
    AppWindows(Vec<AppWindow>),
}

/// Transient state for the command palette dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Current search query typed into `"palette:query"`.
    pub query: String,
    /// Currently highlighted result row index.
    pub selected: usize,
    /// Active palette mode (commands or OS app/windows).
    pub mode: Mode,
}

/// Open the palette in `mode`, resetting query/selection and focusing the search input.
pub fn open(core: &mut Core, mode: Mode) -> Vec<Effect> {
    core.palette = State { query: String::new(), selected: 0, mode };
    core.dialog = Some(Panel::Palette);
    core.popover = None;
    vec![Effect::FocusUi(Some("palette:query".into())), Effect::View]
}

/// Close the palette dialog if open, returning focus to the canvas.
pub fn close(core: &mut Core) -> Vec<Effect> {
    if core.dialog == Some(Panel::Palette) {
        core.dialog = None;
        return vec![Effect::FocusUi(None), Effect::View];
    }
    Vec::new()
}

/// What a palette row runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Action(Action),
    Window(u64),
}

/// One visible palette row.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub target: Target,
    pub label: String,
    pub shortcut: Option<String>,
    pub enabled: bool,
    /// Matched character ranges of `label` (`start..end` in chars) to highlight.
    pub highlight: Vec<(usize, usize)>,
}

/// Most recent palette commands kept in the `recentCommands` setting.
const RECENT_MAX: usize = 8;

/// Action ids from the `recentCommands` setting, most recent first (unknown ids dropped).
pub(crate) fn recent(core: &Core) -> Vec<Action> {
    let Some(crate::settings::Value::Text(json)) = core.settings.get("recentCommands") else { return Vec::new() };
    serde_json::from_str::<Vec<String>>(json)
        .unwrap_or_default()
        .iter()
        .filter_map(|id| action::from_id(id))
        .collect()
}

/// Move `action` to the front of `recentCommands` and persist it.
fn remember(core: &mut Core, action: Action) -> Vec<Effect> {
    let mut ids: Vec<String> = recent(core).into_iter().filter(|a| *a != action).map(|a| a.id().to_owned()).collect();
    ids.insert(0, action.id().to_owned());
    ids.truncate(RECENT_MAX);
    let json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
    match crate::settings::save_key(&*core.store, &mut core.settings, "recentCommands", crate::settings::Value::Text(json)) {
        Ok(()) => Vec::new(),
        Err(error) => vec![Effect::Error(error.to_string())],
    }
}

/// Typing a printable character while the context menu is open closes it and opens the palette
/// seeded with that text (`#55`). `None` when the key is not such a character.
pub(crate) fn type_from_context_menu(core: &mut Core, chord: &Chord) -> Option<Vec<Effect>> {
    if !core.popover.as_deref().is_some_and(|p| p.starts_with("ctx:")) || chord.cmd || chord.ctrl || chord.alt {
        return None;
    }
    let mut chars = chord.key.chars();
    let ch = chars.next().filter(|c| !c.is_control() && !c.is_whitespace())?;
    if chars.next().is_some() || !core.caps.allows(Action::CommandPalette) {
        return None;
    }
    let text: String = if chord.shift { ch.to_uppercase().collect() } else { ch.to_string() };
    let effects = open(core, Mode::Commands);
    core.palette.query = text;
    Some(effects)
}

/// PureRef words that find an action whose MiRef label is different ("Equal width").
fn keywords(action: Action) -> &'static str {
    match action.id() {
        "arrange.size" | "arrange.width" | "arrange.height" | "arrange.area" | "arrange.scale"
        | "match-width" | "match-height" | "match-area" | "normalize-from-first" => "normalize equalize equal same size",
        "arrange.pack" => "optimal optimize pack",
        "arrange.fit" | "arrange.inside" => "optimal fit",
        "tool.note" => "note sticky",
        "tool.page" | "arrange.name" => "scene page",
        "toggle-layers" => "hierarchy layers scenes",
        "always-on-top" | "always-on-bottom" | "always-on-top-of" => "always on top pin float window level",
        "toggle-grayscale" | "canvas-grayscale" => "greyscale gray grey black white",
        "actual-size" | "raw-size" => "100% original",
        "fit-all" => "zoom all",
        "pin-toolbars" => "pin ui toolbars hide show titlebar panels chrome canvas only",
        "draw-mode.pen" | "draw-mode.sketch" => "draw ink paint",
        _ => "",
    }
}

fn haystack(spec: &action::Spec) -> String {
    format!("{} {} {} {}", tr_str(spec.label), spec.label, spec.action.id(), keywords(spec.action))
}

/// Visible rows for the current mode, filtered and ordered by the query.
pub(crate) fn rows(core: &Core) -> Vec<Row> {
    let query = core.palette.query.as_str();
    let mut scored: Vec<(i32, usize, Row)> = Vec::new();
    match &core.palette.mode {
        Mode::Commands => {
            let mut state = core.ui_state(false, false);
            state.popover_open = false;
            state.editing_text = false;
            for (order, spec) in action::specs_for(core.caps).into_iter().enumerate() {
                if matches!(spec.action, Action::ClosePopover | Action::CommandPalette)
                    || (spec.action == Action::PinToolbars && !core.can_auto_hide_chrome())
                {
                    continue;
                }
                let Some(score) = crate::fuzzy::score(query, &haystack(&spec)) else { continue };
                let label = tr_str(spec.label).into_owned();
                scored.push((score, order, Row {
                    target: Target::Action(spec.action),
                    highlight: highlight(query, &label),
                    label,
                    shortcut: core.shortcut_display(spec.action),
                    enabled: action::enabled_for(spec.action, &state, core.caps),
                }));
            }
        }
        Mode::AppWindows(list) => {
            for (order, w) in list.iter().enumerate() {
                let Some(score) = crate::fuzzy::score(query, &w.label) else { continue };
                scored.push((score, order, Row {
                    target: Target::Window(w.id),
                    highlight: highlight(query, &w.label),
                    label: w.label.clone(),
                    shortcut: None,
                    enabled: true,
                }));
            }
        }
    }
    if query.trim().is_empty() {
        // Recently run commands first (most recent on top), then enabled rows in catalogue order.
        let recent = recent(core);
        let rank = |row: &Row| match row.target {
            Target::Action(a) => recent.iter().position(|r| *r == a).unwrap_or(usize::MAX),
            Target::Window(_) => usize::MAX,
        };
        scored.sort_by_key(|(_, order, row)| (rank(row), !row.enabled, *order));
    } else {
        scored.sort_by_key(|(score, order, _)| (-score, *order));
    }
    scored.into_iter().map(|(_, _, row)| row).collect()
}

/// Highlight spans of the visible label; empty when only the keywords or the English name matched.
fn highlight(query: &str, label: &str) -> Vec<(usize, usize)> {
    crate::fuzzy::matches(query, label).map(|(_, spans)| spans).unwrap_or_default()
}

/// Highlight spans (`start..end` chars of the label) for each visible palette row, in row order;
/// shells draw `palette:row:<i>` labels with these ranges emphasised.
pub fn highlights(core: &Core) -> Vec<Vec<(usize, usize)>> {
    rows(core).into_iter().map(|row| row.highlight).collect()
}

fn row_id(i: usize) -> String {
    format!("palette:row:{i}")
}

/// Build the palette dialog tree.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::Palette) {
        return None;
    }
    let title = match core.palette.mode {
        Mode::Commands => tr("Command palette"),
        Mode::AppWindows(_) => tr("Always on top of…"),
    };
    let placeholder = match core.palette.mode {
        Mode::Commands => tr("Type a command"),
        Mode::AppWindows(_) => tr("Search apps and windows"),
    };
    let field = Node::leaf(
        "palette:query",
        Widget::Field {
            label: String::new(),
            value: core.palette.query.clone(),
            placeholder: placeholder.into_owned(),
            max_len: 80,
            error: String::new(),
            disabled: false,
        },
    );
    let list = rows(core);
    let selected = core.palette.selected.min(list.len().saturating_sub(1));
    let items: Vec<Node> = list
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let mut node = Node::leaf(
                row_id(i),
                Widget::Button {
                    label: row.label.clone(),
                    icon: None,
                    shortcut: row.shortcut.clone(),
                    selected: i == selected,
                    disabled: !row.enabled,
                    danger: false,
                    swatch: None,
                },
            );
            node.highlight = row.highlight.clone();
            node
        })
        .collect();
    let body = if items.is_empty() {
        Node::leaf("palette:empty", Widget::Text { text: tr("No matching commands").into_owned(), tone: crate::ui::Tone::Muted })
    } else {
        Node::with("palette:list", Widget::Menu, items)
    };
    Some(Node::with("palette", Widget::Dialog { title: title.into_owned() }, vec![field, body]))
}

/// Close the palette, then run the row (the same path as a menu click). Disabled rows do nothing.
fn run_row(core: &mut Core, index: usize) -> Vec<Effect> {
    let Some(row) = rows(core).into_iter().nth(index) else { return Vec::new() };
    if !row.enabled {
        return Vec::new();
    }
    let mut effects = close(core);
    match row.target {
        Target::Action(action) => {
            effects.extend(remember(core, action));
            effects.extend(core.run_action(action));
        }
        Target::Window(id) => effects.extend(crate::modes::set_level(core, WindowLevel::AboveApp(id))),
    }
    effects
}

/// Handle UI events inside the palette dialog: query typing and row clicks.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    match (id, value) {
        ("palette", Value::Click) => close(core),
        ("palette:query", Value::Text(text)) => {
            core.palette.query = text;
            core.palette.selected = 0;
            vec![Effect::View]
        }
        (id, Value::Click) => match id.strip_prefix("palette:row:").and_then(|n| n.parse().ok()) {
            Some(index) => run_row(core, index),
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Handle key presses inside the palette dialog: ↑/↓ wrap, Enter runs, Esc / ⇧⌘P / F3 close.
pub fn handle_key(core: &mut Core, _id: &str, chord: &Chord, _text: String) -> Vec<Effect> {
    let plain = !chord.cmd && !chord.ctrl && !chord.alt && !chord.shift;
    if crate::keys::is_cancel_chord(chord) {
        return close(core);
    }
    let state = core.ui_state(false, false);
    if crate::keys::resolve_for_with(chord, &state, core.platform, core.settings.shortcuts()) == Some(Action::CommandPalette) {
        return close(core);
    }
    let count = rows(core).len();
    match chord.key.as_str() {
        "arrowdown" | "down" if plain && count > 0 => {
            core.palette.selected = (core.palette.selected.min(count - 1) + 1) % count;
            vec![Effect::View]
        }
        "arrowup" | "up" if plain && count > 0 => {
            core.palette.selected = (core.palette.selected.min(count - 1) + count - 1) % count;
            vec![Effect::View]
        }
        "enter" if !chord.alt && !chord.shift && count > 0 => run_row(core, core.palette.selected.min(count - 1)),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::setup;
    use crate::{keys, Event};
    use ref_editor::Kind;

    fn open_cmds() -> Core {
        let (mut core, _, _) = setup();
        let board = crate::doc::Board::from_items(
            "B",
            vec![crate::library::item("a", Kind::Rectangle, 10., 20.)],
            1,
        )
        .unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        open(&mut core, Mode::Commands);
        core
    }

    fn typed(core: &mut Core, q: &str) {
        handle(core, "palette:query", Value::Text(q.into()));
    }

    fn key(core: &mut Core, spec: &str) -> Vec<Effect> {
        handle_key(core, "palette:query", &keys::parse(spec).unwrap(), String::new())
    }

    fn find(core: &Core, id: &str) -> Row {
        rows(core).into_iter().find(|r| r.target == Target::Action(id_action(id))).unwrap()
    }

    fn id_action(id: &str) -> Action {
        action::specs().into_iter().map(|s| s.action).find(|a| a.id() == id).unwrap()
    }

    #[test]
    fn row_nodes_carry_the_highlight_spans() {
        let mut core = open_cmds();
        typed(&mut core, "norm");
        let tree = build(&core).unwrap();
        let spans = highlights(&core);
        assert!(!spans.is_empty() && spans.iter().any(|s| !s.is_empty()));
        for (i, span) in spans.iter().enumerate() {
            assert_eq!(&tree.find(&row_id(i)).unwrap().highlight, span);
        }
    }

    #[test]
    fn keywords_find_labelled_rows_and_sorting() {
        let mut core = open_cmds();
        typed(&mut core, "norm");
        let labels: Vec<_> = rows(&core).into_iter().map(|r| r.label).collect();
        assert!(labels.iter().any(|l| l == "Equal width") && labels.iter().any(|l| l == "Equal height"), "{labels:?}");
        typed(&mut core, "zzzzqqq");
        assert!(rows(&core).is_empty() && build(&core).unwrap().find("palette:empty").is_some());
        typed(&mut core, "");
        let all = rows(&core);
        let first_disabled = all.iter().position(|r| !r.enabled).unwrap();
        assert!(all[first_disabled..].iter().all(|r| !r.enabled), "enabled rows first");
        assert!(!all.iter().any(|r| r.target == Target::Action(Action::CommandPalette)));
    }

    #[test]
    fn rows_show_effective_shortcut_with_override() {
        let mut core = open_cmds();
        assert_eq!(find(&core, "select-all").shortcut, core.shortcut_display(Action::SelectAll));
        core.settings.set("shortcuts", crate::settings::Value::Shortcuts([("select-all".to_string(), vec!["mod+alt+j".to_string()])].into())).unwrap();
        assert_eq!(find(&core, "select-all").shortcut, core.shortcut_display(Action::SelectAll));
        assert!(core.shortcut_display(Action::SelectAll).unwrap().contains('J'));
    }

    #[test]
    fn enter_closes_then_runs_and_disabled_is_inert() {
        let mut core = open_cmds();
        assert!(!find(&core, "undo").enabled, "undo disabled on a fresh board");
        typed(&mut core, "select all");
        assert_eq!(rows(&core)[0].target, Target::Action(Action::SelectAll));
        key(&mut core, "enter");
        assert_eq!(core.dialog, None);
        assert_eq!(core.selection(), &["a".to_string()]);

        open(&mut core, Mode::Commands);
        typed(&mut core, "undo");
        assert_eq!(rows(&core)[0].target, Target::Action(Action::Undo));
        let fx = key(&mut core, "enter");
        assert!(fx.is_empty() && core.dialog == Some(Panel::Palette), "disabled row stays open: {fx:?}");
    }

    #[test]
    fn arrows_wrap_and_toggle_keys_close() {
        let mut core = open_cmds();
        let n = rows(&core).len();
        key(&mut core, "arrowup");
        assert_eq!(core.palette.selected, n - 1);
        key(&mut core, "arrowdown");
        assert_eq!(core.palette.selected, 0);
        for spec in ["shift+mod+p", "f3", "escape"] {
            open(&mut core, Mode::Commands);
            key(&mut core, spec);
            assert_eq!(core.dialog, None, "{spec}");
        }
    }

    #[test]
    fn app_windows_mode_sets_level() {
        let mut core = open_cmds();
        let list = vec![AppWindow { id: 7, label: "Blender".into() }, AppWindow { id: 9, label: "Krita".into() }];
        open(&mut core, Mode::AppWindows(list));
        typed(&mut core, "kri");
        handle(&mut core, "palette:row:0", Value::Click);
        assert_eq!(core.modes.level, WindowLevel::AboveApp(9));
        assert_eq!(core.dialog, None);
    }

    #[test]
    fn rows_carry_label_highlight_spans() {
        let mut core = open_cmds();
        typed(&mut core, "sel all");
        let row = rows(&core).into_iter().next().unwrap();
        assert_eq!(row.label, "Select all");
        assert_eq!(row.highlight, vec![(0, 3), (7, 10)]);
        assert_eq!(highlights(&core)[0], row.highlight);
        typed(&mut core, "norm");
        let eq = rows(&core).into_iter().find(|r| r.label == "Equal width").unwrap();
        assert!(eq.highlight.is_empty(), "keyword-only match highlights nothing");
    }

    #[test]
    fn recent_commands_lead_the_empty_query() {
        let mut core = open_cmds();
        for q in ["select all", "fit all"] {
            open(&mut core, Mode::Commands);
            typed(&mut core, q);
            key(&mut core, "enter");
        }
        assert_eq!(recent(&core)[..2], [Action::FitAll, Action::SelectAll]);
        open(&mut core, Mode::Commands);
        let top: Vec<_> = rows(&core).into_iter().take(2).map(|r| r.target).collect();
        assert_eq!(top, vec![Target::Action(Action::FitAll), Target::Action(Action::SelectAll)]);
        typed(&mut core, "select all");
        assert_eq!(rows(&core)[0].target, Target::Action(Action::SelectAll), "a query ranks by score");
    }

    #[test]
    fn typing_in_context_menu_opens_seeded_palette() {
        let mut core = open_cmds();
        close(&mut core);
        let state = core.ui_state(false, false);
        core.popover = Some("ctx:canvas:10,10".into());
        core.dispatch(Event::Key(keys::parse("shift+f").unwrap()), &state);
        assert_eq!(core.dialog, Some(Panel::Palette));
        assert_eq!((core.palette.query.as_str(), core.popover.as_ref()), ("F", None));
        // Modifier chords and named keys keep their normal meaning.
        close(&mut core);
        core.popover = Some("ctx:canvas:10,10".into());
        core.dispatch(Event::Key(keys::parse("escape").unwrap()), &state);
        assert_ne!(core.dialog, Some(Panel::Palette));
        // Non-Latin letters seed it too; without a context menu letters stay canvas keys.
        core.popover = Some("ctx:item:1,1".into());
        let mut ch = keys::parse("a").unwrap();
        ch.key = "ж".into();
        core.dispatch(Event::Key(ch.clone()), &state);
        assert_eq!(core.palette.query, "ж");
        close(&mut core);
        core.dispatch(Event::Key(ch), &state);
        assert_ne!(core.dialog, Some(Panel::Palette));
    }
}

