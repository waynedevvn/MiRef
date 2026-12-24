//! Bottom-left floating page bar island (`10-board.html`, `11-board-working.html`).
use crate::camera::Camera;
use crate::i18n::{tr, trf};
use crate::tool::Tool;
use crate::ui::{ButtonKind, Choice, Node, TabStyle, Tone, Value, Widget};
use crate::{Core, Effect, sync, theme};
use ref_editor::{Command, Kind, Node as BoardNode};

pub(crate) const PAGE_GAP: f64 = 80.;
/// Popover id of the compact page chip's sheet.
const PAGE_SHEET: &str = "pages:sheet";

/// Build the bottom-left page bar island when the open board has at least one page.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    let board = core.board.as_ref()?;
    let pages = ordered_pages(board.items());
    if pages.is_empty() {
        return None;
    }
    let active = active_page(core, &pages);
    let options = pages
        .iter()
        .enumerate()
        .map(|(index, page)| {
            let label = if page.name.trim().is_empty() {
                let n = (index + 1).to_string();
                trf("Page {n}", &[("n", &n)])
            } else {
                page.name.clone()
            };
            Choice { value: page.id.clone(), label, icon: None }
        })
        .collect::<Vec<Choice>>();
    if core.compact {
        return build_compact(core, options, &active);
    }

    let mut children = vec![
        Node::leaf("pages:tabs", Widget::Tabs { options, value: active, style: TabStyle::Page }),
    ];
    if core.caps.edit {
        children.push(Node::leaf("pages:sep", Widget::Divider));
        children.push(Node::leaf(
            "pages:add",
            Widget::IconButton {
                icon: "plus.svg".into(),
                tooltip: tr("Add page").into_owned(),
                selected: false,
                disabled: sync::read_only(core),
            },
        ));
    }

    Some(Node::with("pages", Widget::Island { solid: false, gap: theme::SPACE_3 }, children))
}

/// The phone page chip (spec 2026-11-22): the current page name with a chevron; it opens a sheet with the page list
/// and Add page. No chip when the board has one page and the guest cannot add pages.
fn build_compact(core: &Core, options: Vec<Choice>, active: &str) -> Option<Node> {
    let can_add = core.caps.edit && !sync::read_only(core);
    if options.len() < 2 && !can_add {
        return None;
    }
    let current = options.iter().find(|o| o.value == active).or(options.first()).map(|o| o.label.clone());
    let trigger = Node::leaf(
        "pages:chip",
        Widget::ActionButton {
            label: current.unwrap_or_default(),
            icon: Some("chevron-down.svg".into()),
            shortcut: None,
            kind: ButtonKind::Surface,
            disabled: false,
        },
    );
    let mut rows: Vec<Node> = options
        .into_iter()
        .map(|o| {
            Node::leaf(
                format!("pages:go:{}", o.value),
                Widget::Button {
                    label: o.label,
                    icon: Some("tool-page.svg".into()),
                    shortcut: None,
                    selected: o.value == active,
                    disabled: false,
                    danger: false,
                    swatch: None,
                },
            )
        })
        .collect();
    if can_add {
        rows.push(Node::leaf("pages:sheet:sep", Widget::Divider));
        rows.push(Node::leaf(
            "pages:add",
            Widget::Button {
                label: tr("Add page").into_owned(),
                icon: Some("plus.svg".into()),
                shortcut: None,
                selected: false,
                disabled: false,
                danger: false,
                swatch: None,
            },
        ));
    }
    let open = core.popover.as_deref() == Some(PAGE_SHEET);
    let sheet = Node::with(
        PAGE_SHEET,
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
        vec![
            Node::leaf("pages:sheet:title", Widget::Text { text: tr("Pages").into_owned(), tone: Tone::Muted }),
            Node::with("pages:list", Widget::Menu, rows),
        ],
    );
    Some(Node::with("pages", Widget::Row { gap: 0. }, vec![sheet]))
}

/// Apply a page selection or Add page click.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    if core.compact {
        match (id, &value) {
            ("pages:chip" | "pages:sheet", Value::Click) => {
                core.popover = if core.popover.as_deref() == Some(PAGE_SHEET) { None } else { Some(PAGE_SHEET.into()) };
                return vec![Effect::View];
            }
            (id, Value::Click) if id.starts_with("pages:go:") => {
                core.popover = None;
                let mut effects = handle(core, "pages:tabs", Value::Text(id["pages:go:".len()..].to_owned()));
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                return effects;
            }
            ("pages:add", Value::Click) => {
                core.popover = None;
                let mut effects = add_page(core);
                if !effects.contains(&Effect::View) {
                    effects.push(Effect::View);
                }
                return effects;
            }
            _ => {}
        }
    }
    match (id, value) {
        ("pages:tabs", Value::Text(page_id)) => {
            if crate::modes::camera_locked(core) {
                vec![Effect::Notice(tr("Camera is locked.").into_owned()), Effect::View]
            } else {
                focus_page(core, &page_id)
            }
        }
        ("pages:add", Value::Click) if core.caps.edit => add_page(core),
        (id, Value::Text(name)) if core.caps.edit && id.starts_with("pages:rename:") => {
            page_put(core, &id[13..], |page| { let mut next = page.clone(); next.name = name.clone(); next })
        }
        (id, Value::Click) if core.caps.edit && id.starts_with("pages:delete:") => {
            let page_id = id[13..].to_string();
            let Some(command) = core.board.as_ref().and_then(|b| crate::ops::delete(b, &[page_id])) else {
                return Vec::new();
            };
            core.commit_board(command)
        }
        (id, Value::Number(z)) if core.caps.edit && id.starts_with("pages:order:") => {
            page_put(core, &id[13..], |page| { let mut next = page.clone(); next.z = z; next })
        }
        _ => Vec::new(),
    }
}

pub(crate) fn ordered_pages<'a>(items: Vec<&'a BoardNode>) -> Vec<&'a BoardNode> {
    cut!();
    let mut pages: Vec<_> = items.into_iter().filter(|item| item.kind == Kind::Page).collect();
    pages.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)).then(a.id.cmp(&b.id)));
    pages
}

fn active_page(core: &Core, pages: &[&BoardNode]) -> String {
    if let Some(selected) = core
        .selection
        .iter()
        .find(|id| pages.iter().any(|page| &page.id == *id))
    {
        return selected.clone();
    }
    let center = core.camera.to_world(core.viewport_center());
    pages
        .iter()
        .min_by(|a, b| {
            let da = (a.x + a.width / 2. - center[0]).hypot(a.y + a.height / 2. - center[1]);
            let db = (b.x + b.width / 2. - center[0]).hypot(b.y + b.height / 2. - center[1]);
            da.total_cmp(&db)
        })
        .map(|page| page.id.clone())
        .unwrap_or_default()
}

pub(crate) fn focus_page(core: &mut Core, page_id: &str) -> Vec<Effect> {
    cut!();
    if crate::modes::camera_locked(core) {
        return Vec::new();
    }
    let Some(page) = core.board.as_ref().and_then(|board| board.get(page_id)) else {
        return Vec::new();
    };
    let bounds = [page.x, page.y, page.x + page.width, page.y + page.height];
    if core.viewport[2] > 0. && core.viewport[3] > 0. {
        let next = Camera::fit_flipped(bounds, core.viewport, core.camera.flip_x);
        if next != core.camera {
            sync::stop_following(core);
            core.camera = next;
            return vec![Effect::View];
        }
    }
    Vec::new()
}

/// Add a new canonical-size page next to the last page (or at viewport centre when none exist),
/// unaffected by the current camera zoom.
pub(crate) fn add_page(core: &mut Core) -> Vec<Effect> {
    if !core.caps.edit || sync::read_only(core) {
        return Vec::new();
    }
    let center = core.camera.to_world(core.viewport_center());
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    let items = board.items();
    let pages = ordered_pages(items);
    let mut page = crate::tool::place(Tool::Page, [0., 0.], 1.0, pages.len()).expect("page tool");
    if let Some(last) = pages.last() {
        page.width = last.width;
        page.height = last.height;
        page.x = last.x + last.width + PAGE_GAP;
        page.y = last.y;
    } else {
        page.x = center[0] - page.width / 2.;
        page.y = center[1] - page.height / 2.;
    }
    page.id = board.new_id();
    page.z = board.committed_max_z() + 1.;
    let new_id = page.id.clone();
    let mut effects = core.commit_board(Command::Put { items: vec![page] });
    if effects.iter().any(|e| matches!(e, Effect::Items { .. })) {
        core.selection = vec![new_id.clone()];
        core.tool = Tool::Select;
        if !effects.contains(&Effect::Selection) {
            effects.push(Effect::Selection);
        }
        effects.extend(focus_page(core, &new_id));
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
    }
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::tool;
    use crate::ui::Panel;
    use crate::{Event, Store};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _name: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn pages_bar_lists_pages_and_adds_new_page() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut p1 = tool::place(Tool::Page, [520., 380.], 1., 0).unwrap();
        p1.id = "p1".into();
        p1.name = "Concept BG".into();
        let mut p2 = tool::place(Tool::Page, [1640., 380.], 1., 1).unwrap();
        p2.id = "p2".into();
        p2.name = "Symbols".into();
        let board = Board::from_items("Board", vec![p1, p2], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());

        let tree = core.panel(Panel::Pages).unwrap();
        let Widget::Tabs { options, .. } = &tree.find("pages:tabs").unwrap().widget else {
            panic!("expected page tabs");
        };
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].label, "Concept BG");
        assert_eq!(options[1].label, "Symbols");

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Pages, "pages:add".into(), Value::Click), &state);
        let tree = core.panel(Panel::Pages).unwrap();
        let Widget::Tabs { options, .. } = &tree.find("pages:tabs").unwrap().widget else {
            panic!("expected page tabs");
        };
        assert_eq!(options.len(), 3);

        // Page tabs respect camera lock.
        core.dispatch(Event::Set("canvasLocked".into(), crate::settings::Value::Bool(true)), &state);
        let locked_cam = core.camera;
        let fx = core.dispatch(
            Event::Ui(Panel::Pages, "pages:tabs".into(), Value::Text("p1".into())),
            &state,
        );
        assert_eq!(core.camera, locked_cam);
        assert!(fx.iter().any(|e| matches!(e, Effect::Notice(_))));
    }

    #[test]
    fn add_page_while_zoomed_keeps_canonical_size_and_gap() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut p1 = tool::place(Tool::Page, [520., 380.], 1., 0).unwrap();
        p1.id = "p1".into();
        p1.x = 0.;
        p1.y = 0.;
        p1.width = 1040.;
        p1.height = 760.;
        core.dispatch(Event::Open(Board::from_items("Board", vec![p1], 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        core.camera.zoom = 0.25;

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Pages, "pages:add".into(), Value::Click), &state);
        let new_id = core.selection.first().cloned().expect("new page selected");
        let added = core.board().unwrap().get(&new_id).unwrap();
        assert_eq!(added.x, 1040. + PAGE_GAP);
        assert_eq!(added.y, 0.);
        assert_eq!(added.width, 1040.);
        assert_eq!(added.height, 760.);
    }

    #[test]
    fn viewer_pages_bar_omits_add_and_refuses_page_mutations() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut p1 = tool::place(Tool::Page, [0., 0.], 1., 0).unwrap();
        p1.id = "p1".into();
        p1.name = "Page One".into();
        let mut p2 = tool::place(Tool::Page, [1200., 0.], 1., 1).unwrap();
        p2.id = "p2".into();
        p2.name = "Page Two".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![p1, p2], 1).unwrap()), &Default::default());
        core.dispatch(Event::Viewport([0., 0., 1440., 900.]), &Default::default());
        core.set_capabilities(crate::Capabilities::viewer());

        // Offline viewer has sync::read_only == false, yet Panel::Pages must hide Add page and block mutations.
        assert!(!sync::read_only(&core));
        let tree = core.panel(Panel::Pages).unwrap();
        assert!(tree.find("pages:tabs").is_some());
        assert!(tree.find("pages:sep").is_none());
        assert!(tree.find("pages:add").is_none());

        let state = core.ui_state(false, false);
        assert!(core.dispatch(Event::Ui(Panel::Pages, "pages:add".into(), Value::Click), &state).is_empty());
        assert!(core.dispatch(Event::Ui(Panel::Pages, "pages:rename:p1".into(), Value::Text("Hacked".into())), &state).is_empty());
        assert!(core.dispatch(Event::Ui(Panel::Pages, "pages:delete:p1".into(), Value::Click), &state).is_empty());
        assert!(core.dispatch(Event::Ui(Panel::Pages, "pages:order:p1".into(), Value::Number(99.)), &state).is_empty());
        assert_eq!(core.board().unwrap().items().len(), 2);
        assert_eq!(core.board().unwrap().get("p1").unwrap().name, "Page One");

        // Navigating between pages still works in viewer mode.
        let cam_before = core.camera;
        let fx = core.dispatch(Event::Ui(Panel::Pages, "pages:tabs".into(), Value::Text("p2".into())), &state);
        assert!(fx.contains(&Effect::View));
        assert_ne!(core.camera, cam_before);
    }
}

fn page_put(core: &mut Core, id: &str, f: impl Fn(&BoardNode) -> BoardNode) -> Vec<Effect> {
    if !core.caps.edit { return Vec::new() }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let Some(page) = board.get(id) else { return Vec::new() };
    if page.kind != Kind::Page || page.locked { return Vec::new() }
    core.commit_board(Command::Put { items: vec![f(page)] })
}
