//! Inline table editor, title bar, edit hint bar, and row/column action menus (`20-table.html`).
use crate::i18n::{tr, trf};
use crate::ui::{Node, TableCellRole, Tone, Value, Widget, table_status_tone};
use crate::{Core, Effect, sync, theme};
use ref_editor::{Cell, Command, Kind, Table};

const MIN_COL_W: f64 = 48.;
const MIN_ROW_H: f64 = 28.;
const MAX_TRACK_SIZE: f64 = 4000.;

/// Canonical widget ID for cell `(r, c)` of `table_id`.
pub fn cell_id(table_id: &str, r: usize, c: usize) -> String {
    format!("table:cell:{table_id}:{r}:{c}")
}

/// Canonical widget ID for the title field of `table_id`.
pub fn title_id(table_id: &str) -> String {
    format!("table:title:{table_id}")
}

/// Parse `"table:cell:{table_id}:{r}:{c}"` (or legacy `"table:cell:{r}:{c}"`) into `(owner, r, c)`.
pub fn parse_cell_id(id: &str) -> Option<(Option<&str>, usize, usize)> {
    let rest = id.strip_prefix("table:cell:")?;
    let (before_c, c_str) = rest.rsplit_once(':')?;
    let c = c_str.parse::<usize>().ok()?;
    if let Some((table_id, r_str)) = before_c.rsplit_once(':') {
        if table_id.is_empty() {
            return None;
        }
        let r = r_str.parse::<usize>().ok()?;
        Some((Some(table_id), r, c))
    } else {
        let r = before_c.parse::<usize>().ok()?;
        Some((None, r, c))
    }
}

fn parse_title_owner(id: &str) -> Option<Option<&str>> {
    if id == "table:title" {
        return Some(None);
    }
    let owner = id.strip_prefix("table:title:")?;
    (!owner.is_empty()).then_some(Some(owner))
}

/// Return the open row (`true`) or column (`false`) menu index for the currently selected table.
pub fn active_menu(core: &Core) -> Option<(bool, usize)> {
    let [item_id] = core.selection.as_slice() else { return None };
    let pop = core.popover.as_deref()?;
    let (is_row, rest) = if let Some(rest) = pop.strip_prefix("table:row:") {
        (true, rest)
    } else if let Some(rest) = pop.strip_prefix("table:col:") {
        (false, rest)
    } else {
        return None;
    };
    let (owner, idx_raw) = rest.rsplit_once(':')?;
    if owner != item_id {
        return None;
    }
    Some((is_row, idx_raw.parse::<usize>().ok()?))
}

fn menu_btn(id: String, label: &str, icon: Option<&str>, danger: bool, disabled: bool) -> Node {
    Node::leaf(
        id,
        Widget::Button {
            label: label.into(),
            icon: icon.map(str::to_owned),
            shortcut: None,
            selected: false,
            disabled,
            danger,
            swatch: None,
        },
    )
}

/// The number people see for row `idx`: body rows count from 1 under a header row.
fn row_number(table: &Table, idx: usize) -> usize {
    if table.header_row { idx } else { idx + 1 }
}

fn build_action_menu(table: &Table, is_row: bool, idx: usize, locked: bool) -> Node {
    let hdr_row_lbl = if table.header_row { tr("Remove header row") } else { tr("Add header row") };
    let hdr_col_lbl = if table.header_col { tr("Remove header column") } else { tr("Add header column") };
    let (head, rows) = if is_row {
        let no_del = locked || table.rows.len() <= 1;
        let n = row_number(table, idx).to_string();
        (
            trf("Row {n} actions", &[("n", &n)]),
            vec![
                menu_btn(format!("table:menu:insert-row-before:{idx}"), &tr("Insert row above"), None, false, locked),
                menu_btn(format!("table:menu:insert-row-after:{idx}"), &tr("Insert row below"), None, false, locked),
                menu_btn(format!("table:menu:duplicate-row:{idx}"), &tr("Duplicate row"), None, false, locked),
                menu_btn(format!("table:menu:clear-row:{idx}"), &tr("Clear row"), None, false, locked),
                Node::leaf("table:menu:sep-1", Widget::Divider),
                menu_btn("table:menu:header-row".into(), &hdr_row_lbl, None, false, locked),
                menu_btn("table:menu:header-col".into(), &hdr_col_lbl, None, false, locked),
                Node::leaf("table:menu:sep-2", Widget::Divider),
                menu_btn(format!("table:menu:delete-row:{idx}"), &tr("Delete row"), Some("trash.svg"), true, no_del),
            ],
        )
    } else {
        let no_del = locked || table.columns.len() <= 1;
        let n = (idx + 1).to_string();
        (
            trf("Column {n} actions", &[("n", &n)]),
            vec![
                menu_btn(format!("table:menu:insert-col-before:{idx}"), &tr("Insert column left"), None, false, locked),
                menu_btn(format!("table:menu:insert-col-after:{idx}"), &tr("Insert column right"), None, false, locked),
                menu_btn(format!("table:menu:duplicate-col:{idx}"), &tr("Duplicate column"), None, false, locked),
                menu_btn(format!("table:menu:clear-col:{idx}"), &tr("Clear column"), None, false, locked),
                Node::leaf("table:menu:sep-1", Widget::Divider),
                menu_btn("table:menu:header-row".into(), &hdr_row_lbl, None, false, locked),
                menu_btn("table:menu:header-col".into(), &hdr_col_lbl, None, false, locked),
                Node::leaf("table:menu:sep-2", Widget::Divider),
                menu_btn(format!("table:menu:delete-col:{idx}"), &tr("Delete column"), Some("trash.svg"), true, no_del),
            ],
        )
    };
    let mut items = Vec::with_capacity(rows.len() + 1);
    items.push(Node::leaf("table:menu:head", Widget::Text { text: head, tone: Tone::Muted }));
    items.extend(rows);
    Node::with("table:action-menu", Widget::Menu, items)
}

fn hint_pair(id: &str, key: &str, label: &str) -> Node {
    Node::with(
        format!("table:hint:{id}"),
        Widget::Row { gap: theme::SPACE_4 },
        vec![
            Node::leaf(format!("table:hint:{id}:kbd"), Widget::Kbd { keys: key.into(), boxed: true }),
            Node::leaf(format!("table:hint:{id}:lbl"), Widget::Text { text: label.into(), tone: Tone::Muted }),
        ],
    )
}

/// Build the inline table editor, handles, optional title bar, edit hint bar, and optional row/column menu.
/// Only shown while actively editing the selected table in place (entered by double-clicking it).
pub fn build(core: &Core) -> Option<Node> {
    if !core.caps.tables || core.working() || core.gesture.active() {
        return None;
    }
    let board = core.board.as_ref()?;
    let [id] = core.selection.as_slice() else { return None };
    if core.editing_table.as_deref() != Some(id.as_str()) {
        return None;
    }
    let item = board.get(id)?;
    let table = item.table.as_ref()?;
    let locked = item.locked || sync::read_only(core);
    let open = active_menu(core).filter(|&(is_row, idx)| {
        if is_row { idx < table.rows.len() } else { idx < table.columns.len() }
    });

    let titlebar = (!item.name.is_empty()).then(|| {
        Node::with(
            "table:titlebar",
            Widget::Row { gap: theme::SPACE_8 },
            vec![Node::leaf(
                title_id(id),
                Widget::Field {
                    label: String::new(),
                    value: item.name.clone(),
                    placeholder: tr("Table").into_owned(),
                    max_len: 120,
                    error: String::new(),
                    disabled: locked,
                },
            )],
        )
    });

    let row_handles = Node::with(
        "table:row-handles",
        Widget::Stack { gap: 0. },
        // A header row has no handle; body rows are numbered from 1 below it (20-table.html).
        (usize::from(table.header_row)..table.rows.len())
            .map(|r| {
                let n = row_number(table, r).to_string();
                Node::leaf(
                    format!("table:row-handle:{r}"),
                    Widget::IconButton {
                        icon: "grip-vertical.svg".into(),
                        tooltip: trf("Row {n} actions", &[("n", &n)]),
                        selected: open == Some((true, r)),
                        disabled: false,
                    },
                )
            })
            .collect(),
    );

    let mut grid_rows = Vec::with_capacity(table.rows.len());
    for (r, row) in table.rows.iter().enumerate() {
        let mut cells = Vec::with_capacity(row.len());
        let r_s = (r + 1).to_string();
        for (c, cell) in row.iter().enumerate() {
            let c_s = (c + 1).to_string();
            let role = if table.header_row && r == 0 {
                TableCellRole::HeaderRow
            } else if table.header_col && c == 0 {
                TableCellRole::HeaderCol
            } else {
                TableCellRole::Body
            };
            cells.push(Node::leaf(
                cell_id(id, r, c),
                Widget::TableCell {
                    label: trf("Row {row}, column {col}", &[("row", &r_s), ("col", &c_s)]),
                    value: cell.text.clone(),
                    max_len: 4000,
                    disabled: locked,
                    role,
                    status: table_status_tone(&cell.text),
                },
            ));
        }
        grid_rows.push(Node::with(format!("table:row:{r}"), Widget::Row { gap: 0. }, cells));
    }

    let hint = Node::with(
        "table:hint",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            hint_pair("tab", "Tab", &tr("Next cell")),
            hint_pair("enter", &crate::keys::display_for("enter", core.platform), &tr("Finish editing")),
            hint_pair("esc", "Esc", &tr("Cancel")),
        ],
    );

    let mut children = Vec::with_capacity(5);
    if let Some(titlebar) = titlebar {
        children.push(titlebar);
    }
    children.extend([
        row_handles,
        Node::with("table:grid", Widget::Stack { gap: 0. }, grid_rows),
        hint,
    ]);
    if let Some((is_row, idx)) = open {
        children.push(build_action_menu(table, is_row, idx, locked));
    }
    Some(Node::with("table", Widget::Stack { gap: theme::SPACE_8 }, children))
}

/// Handle a key press inside a table cell input (`Escape` exits table edit without committing;
/// `Enter` / `Cmd+Enter` / `Ctrl+Enter` commits and exits table edit; `Tab` / `Shift+Tab` commits and advances).
pub fn handle_key(core: &mut Core, id: &str, chord: &crate::keys::Chord, text: String) -> Vec<Effect> {
    let Some((owner, r, c)) = parse_cell_id(id) else { return Vec::new() };
    if crate::keys::is_cancel_chord(chord) {
        let mut effects = vec![Effect::FocusUi(None)];
        if core.editing_table.take().is_some() {
            effects.push(Effect::View);
        }
        return effects;
    }
    if chord.key == "enter" && !chord.alt && !chord.shift {
        let mut effects = handle(core, id, Value::Text(text));
        effects.push(Effect::FocusUi(None));
        if core.editing_table.take().is_some() && !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    let Some(reverse) = crate::keys::is_tab_chord(chord) else { return Vec::new() };
    let mut effects = handle(core, id, Value::Text(text));
    let tid = owner
        .map(str::to_owned)
        .or_else(|| core.editing_table.clone())
        .or_else(|| match core.selection.as_slice() {
            [single] => Some(single.clone()),
            _ => None,
        });
    if let Some(tid) = tid
        && let Some((rows_n, cols_n)) = core
            .board
            .as_ref()
            .and_then(|b| b.get(&tid)?.table.as_ref())
            .map(|t| (t.rows.len(), t.columns.len()))
        && rows_n > 0
        && cols_n > 0
    {
        let total = rows_n * cols_n;
        let idx = (r * cols_n + c).min(total - 1);
        let next = if reverse { (idx + total - 1) % total } else { (idx + 1) % total };
        let next_id = cell_id(&tid, next / cols_n, next % cols_n);
        effects.push(Effect::FocusUi(Some(next_id)));
    }
    effects
}

/// Apply a title edit, cell edit, handle toggle, resize drag, or row/column menu command.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if let Some((owner, r, c)) = parse_cell_id(id) {
        let Value::Text(text) = value else { return Vec::new() };
        let table_id = match owner {
            Some(tid) => tid.to_owned(),
            None => match core.selection.as_slice() {
                [tid] => tid.clone(),
                _ => return Vec::new(),
            },
        };
        let Some(current) = core
            .board
            .as_ref()
            .and_then(|b| b.get(&table_id))
            .and_then(|item| item.table.as_ref())
            .and_then(|t| t.rows.get(r))
            .and_then(|row| row.get(c))
            .map(|cell| cell.text.as_str())
        else {
            return Vec::new();
        };
        if current == text {
            return Vec::new();
        }
        return table_put(core, &table_id, |t| {
            if let Some(cell) = t.rows.get_mut(r).and_then(|row| row.get_mut(c)) {
                cell.text = text.clone();
            }
        });
    }
    if let Some(owner) = parse_title_owner(id)
        && let Value::Text(ref name) = value
    {
        if sync::read_only(core) {
            return Vec::new();
        }
        let table_id = match owner {
            Some(tid) => tid.to_owned(),
            None => match core.selection.as_slice() {
                [tid] => tid.clone(),
                _ => return Vec::new(),
            },
        };
        let Some(board) = core.board.as_ref() else { return Vec::new() };
        let Some(item) = board.get(&table_id) else { return Vec::new() };
        if item.kind != Kind::Table || item.locked || item.name == *name {
            return Vec::new();
        }
        let mut next = item.clone();
        next.name = name.clone();
        crate::edit::sync_table_size(&mut next);
        let mut items = vec![next];
        crate::follow_connectors_at(board, &mut items, core.camera.zoom);
        return core.commit_board(Command::Put { items });
    }
    let [table_id] = core.selection.as_slice() else { return Vec::new() };
    let table_id = table_id.clone();
    if let Some(raw) = id.strip_prefix("table:col-resize:")
        && let Value::Number(delta_screen) = value
        && let Ok(c) = raw.parse::<usize>()
    {
        return resize_track(core, &table_id, false, c, delta_screen);
    }
    if let Some(raw) = id.strip_prefix("table:row-resize:")
        && let Value::Number(delta_screen) = value
        && let Ok(r) = raw.parse::<usize>()
    {
        return resize_track(core, &table_id, true, r, delta_screen);
    }
    if id == "table:resize-commit" && matches!(value, Value::Click) {
        return commit_resize(core, &table_id);
    }
    if let Some(raw) = id.strip_prefix("table:row-handle:")
        && matches!(value, Value::Click)
        && let Ok(r) = raw.parse::<usize>()
    {
        let key = format!("table:row:{table_id}:{r}");
        core.popover = if core.popover.as_deref() == Some(key.as_str()) { None } else { Some(key) };
        return vec![Effect::View];
    }
    if let Some(raw) = id.strip_prefix("table:col-handle:")
        && matches!(value, Value::Click)
        && let Ok(c) = raw.parse::<usize>()
    {
        let key = format!("table:col:{table_id}:{c}");
        core.popover = if core.popover.as_deref() == Some(key.as_str()) { None } else { Some(key) };
        return vec![Effect::View];
    }
    if let Some(cmd) = id.strip_prefix("table:menu:")
        && matches!(value, Value::Click)
    {
        core.popover = None;
        let mut effects = match cmd {
            "header-row" => table_put(core, &table_id, |t| t.header_row = !t.header_row),
            "header-col" => table_put(core, &table_id, |t| t.header_col = !t.header_col),
            _ => menu(core, &table_id, cmd),
        };
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    Vec::new()
}

fn menu(core: &mut Core, id: &str, cmd: &str) -> Vec<Effect> {
    let Some((op, index)) = cmd.split_once(':') else { return Vec::new() };
    let Ok(index) = index.parse::<usize>() else { return Vec::new() };
    table_put(core, id, |t| match op {
        "insert-row-before" | "insert-row-after" => {
            let at = if op.ends_with("after") { index + 1 } else { index };
            let row = vec![Cell { text: String::new(), fill: None }; t.columns.len()];
            t.rows.insert(at.min(t.rows.len()), row);
            let h = t.heights.get(index).copied().unwrap_or(48.);
            t.heights.insert(at.min(t.heights.len()), h);
        }
        "duplicate-row" => {
            let at = (index + 1).min(t.rows.len());
            let row = t.rows.get(index).cloned().unwrap_or_else(|| {
                vec![Cell { text: String::new(), fill: None }; t.columns.len()]
            });
            t.rows.insert(at, row);
            let h = t.heights.get(index).copied().unwrap_or(48.);
            t.heights.insert(at.min(t.heights.len()), h);
        }
        "delete-row" => {
            if t.rows.len() > 1 && index < t.rows.len() {
                t.rows.remove(index);
                t.heights.remove(index);
            }
        }
        "clear-row" => {
            if let Some(row) = t.rows.get_mut(index) {
                for cell in row {
                    cell.text.clear();
                    cell.fill = None;
                }
            }
        }
        "insert-col-before" | "insert-col-after" => {
            let at = if op.ends_with("after") { index + 1 } else { index };
            let w = t.columns.get(index).copied().unwrap_or(180.);
            t.columns.insert(at.min(t.columns.len()), w);
            for row in &mut t.rows {
                row.insert(at.min(row.len()), Cell { text: String::new(), fill: None });
            }
        }
        "duplicate-col" => {
            let at = (index + 1).min(t.columns.len());
            let w = t.columns.get(index).copied().unwrap_or(180.);
            t.columns.insert(at, w);
            for row in &mut t.rows {
                let cell = row.get(index).cloned().unwrap_or(Cell { text: String::new(), fill: None });
                row.insert(at.min(row.len()), cell);
            }
        }
        "delete-col" => {
            if t.columns.len() > 1 && index < t.columns.len() {
                t.columns.remove(index);
                for row in &mut t.rows {
                    row.remove(index);
                }
            }
        }
        "clear-col" => {
            for row in &mut t.rows {
                if let Some(cell) = row.get_mut(index) {
                    cell.text.clear();
                    cell.fill = None;
                }
            }
        }
        _ => {}
    })
}

fn resize_track(core: &mut Core, id: &str, is_row: bool, idx: usize, delta_screen: f64) -> Vec<Effect> {
    if sync::read_only(core) || !delta_screen.is_finite() {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let Some(base) = board.committed(id) else { return Vec::new() };
    if base.kind != Kind::Table || base.locked {
        return Vec::new();
    }
    let mut next = base.clone();
    let scale = (next.font_size / 16.).max(0.25);
    let signed_delta = if !is_row && (core.camera.flip_x ^ base.flip_x) {
        -delta_screen
    } else {
        delta_screen
    };
    let delta_world = signed_delta / core.camera.zoom.max(1e-6);
    {
        let Some(table) = next.table.as_mut() else { return Vec::new() };
        if is_row {
            let Some(h) = table.heights.get_mut(idx) else { return Vec::new() };
            let min_h = (MIN_ROW_H * scale).max(16.);
            *h = (*h + delta_world).clamp(min_h, MAX_TRACK_SIZE);
        } else {
            let Some(w) = table.columns.get_mut(idx) else { return Vec::new() };
            let min_w = (MIN_COL_W * scale).max(16.);
            *w = (*w + delta_world).clamp(min_w, MAX_TRACK_SIZE);
        }
    }
    crate::edit::sync_table_size(&mut next);
    let mut nodes = vec![next];
    crate::follow_connectors_at(board, &mut nodes, core.camera.zoom);
    let changed = nodes.iter().map(|n| n.id.clone()).collect();
    if let Some(board) = core.board.as_mut() {
        board.preview(nodes);
    }
    vec![Effect::Items { changed, deleted: Vec::new() }, Effect::View]
}

fn commit_resize(core: &mut Core, id: &str) -> Vec<Effect> {
    let Some(board) = core.board.as_mut() else { return Vec::new() };
    let Some(previewed) = board.get(id).cloned() else {
        board.clear_preview();
        return Vec::new();
    };
    let changed = board.committed(id) != Some(&previewed);
    board.clear_preview();
    if !changed {
        return vec![Effect::View];
    }
    let mut items = vec![previewed];
    if let Some(board) = core.board.as_ref() {
        crate::follow_connectors_at(board, &mut items, core.camera.zoom);
    }
    core.commit_board(Command::Put { items })
}

fn table_put<F: FnOnce(&mut Table)>(core: &mut Core, id: &str, f: F) -> Vec<Effect> {
    if sync::read_only(core) {
        return Vec::new();
    }
    let Some(board) = core.board.as_ref() else { return Vec::new() };
    let Some(item) = board.get(id) else { return Vec::new() };
    if item.kind != Kind::Table || item.locked {
        return Vec::new();
    }
    let mut next = item.clone();
    let Some(table) = next.table.as_mut() else { return Vec::new() };
    f(table);
    crate::edit::sync_table_size(&mut next);
    let mut items = vec![next];
    crate::follow_connectors_at(board, &mut items, core.camera.zoom);
    core.commit_board(Command::Put { items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Board;
    use crate::tool::Tool;
    use crate::ui::Panel;
    use crate::{Event, Store};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    fn core_with_table() -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut item = crate::tool::place(Tool::Table, [0., 0.], 1., 0).unwrap();
        item.id = "table".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        core.selection = vec!["table".into()];
        core.editing_table = Some("table".into());
        core
    }

    #[test]
    fn table_insert_delete_row_col_undo() {
        let mut core = core_with_table();
        core.dispatch(
            Event::Ui(Panel::Table, "table:row-handle:0".into(), Value::Click),
            &Default::default(),
        );
        let tree = core.panel(Panel::Table).unwrap();
        assert!(tree.find("table:titlebar").is_none());
        assert!(tree.find("table:hint").is_some());
        let menu_node = tree.find("table:action-menu").unwrap();
        assert!(menu_node.find("table:menu:insert-row-before:0").is_some());
        assert!(menu_node.find("table:menu:insert-row-after:0").is_some());
        assert!(menu_node.find("table:menu:duplicate-row:0").is_some());
        assert!(menu_node.find("table:menu:clear-row:0").is_some());
        assert!(menu_node.find("table:menu:header-row").is_some());
        assert!(menu_node.find("table:menu:header-col").is_some());
        assert!(menu_node.find("table:menu:delete-row:0").is_some());

        core.dispatch(
            Event::Ui(Panel::Table, "table:menu:insert-row-after:0".into(), Value::Click),
            &Default::default(),
        );
        assert!(core.popover.is_none());
        assert!(core.board.as_ref().unwrap().can_undo());
        core.dispatch(Event::Run(crate::action::Action::Undo), &Default::default());
        assert!(core.popover.is_none());

        // Clicking outside on canvas closes an open table row menu.
        core.dispatch(
            Event::Ui(Panel::Table, "table:row-handle:0".into(), Value::Click),
            &Default::default(),
        );
        assert!(active_menu(&core).is_some());
        core.dispatch(
            Event::PointerDown(crate::gesture::Pointer {
                at: [10., 10.],
                button: crate::gesture::Button::Left,
                shift: false,
                alt: false,
                cmd: false,
                ctrl: false,
                clicks: 1,
                space: false, held: None,
                pressure: None,
            }),
            &Default::default(),
        );
        assert!(active_menu(&core).is_none());
    }

    #[test]
    fn table_cell_edit_one_undo() {
        let mut core = core_with_table();
        core.dispatch(
            Event::Ui(Panel::Table, "table:cell:0:0".into(), Value::Text("Cell".into())),
            &Default::default(),
        );
        assert_eq!(
            core.board.as_ref().unwrap().get("table").unwrap().table.as_ref().unwrap().rows[0][0].text,
            "Cell",
        );
        core.dispatch(Event::Run(crate::action::Action::Undo), &Default::default());
    }

    #[test]
    fn titled_table_keeps_full_height_on_edits_and_hides_on_multi_select() {
        let mut core = core_with_table();
        let rows_h: f64 = core.board().unwrap().get("table").unwrap().table.as_ref().unwrap().heights.iter().sum();
        core.dispatch(
            Event::Ui(Panel::Table, "table:title".into(), Value::Text("Schedule".into())),
            &Default::default(),
        );
        let titled_h = core.board().unwrap().get("table").unwrap().height;
        assert!(titled_h > rows_h + 20., "title should add header height: {titled_h} vs {rows_h}");

        core.dispatch(
            Event::Ui(Panel::Table, "table:cell:0:0".into(), Value::Text("Shot 01".into())),
            &Default::default(),
        );
        assert_eq!(core.board().unwrap().get("table").unwrap().height, titled_h);

        core.dispatch(
            Event::Ui(Panel::Table, "table:menu:insert-row-after:0".into(), Value::Click),
            &Default::default(),
        );
        let after_add = core.board().unwrap().get("table").unwrap();
        let added_rows_h: f64 = after_add.table.as_ref().unwrap().heights.iter().sum();
        assert!(after_add.height > added_rows_h + 20.);

        // Inline table editor only appears when exactly one table is selected.
        let mut other = crate::tool::place(Tool::Rectangle, [400., 0.], 1., 0).unwrap();
        other.id = "other".into();
        core.commit_board(Command::Put { items: vec![other] });
        core.selection = vec!["table".into(), "other".into()];
        assert!(core.panel(Panel::Table).is_none());
    }

    #[test]
    fn table_col_row_resize_clamps_and_commits_one_undo() {
        let mut core = core_with_table();
        core.dispatch(
            Event::Ui(Panel::Table, "table:title".into(), Value::Text("Cast".into())),
            &Default::default(),
        );
        let before = core.board().unwrap().get("table").unwrap().clone();
        let orig_col0 = before.table.as_ref().unwrap().columns[0];
        let orig_row0 = before.table.as_ref().unwrap().heights[0];
        let title_h = before.height - before.table.as_ref().unwrap().heights.iter().sum::<f64>();

        // Clamp column to minimum during drag preview (no undo pushed yet).
        core.dispatch(Event::Ui(Panel::Table, "table:col-resize:0".into(), Value::Number(-500.)), &Default::default());
        assert_eq!(core.board().unwrap().get("table").unwrap().table.as_ref().unwrap().columns[0], MIN_COL_W);
        core.dispatch(Event::Ui(Panel::Table, "table:col-resize:0".into(), Value::Number(60.)), &Default::default());
        assert_eq!(core.board().unwrap().get("table").unwrap().table.as_ref().unwrap().columns[0], orig_col0 + 60.);
        core.dispatch(Event::Ui(Panel::Table, "table:resize-commit".into(), Value::Click), &Default::default());
        assert_eq!(core.board().unwrap().get("table").unwrap().table.as_ref().unwrap().columns[0], orig_col0 + 60.);

        // One undo restores pre-drag column width.
        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(crate::action::Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("table").unwrap().table.as_ref().unwrap().columns[0], orig_col0);

        // Row resize respects zoom and preserves titled table height.
        core.camera.zoom = 2.0;
        core.dispatch(Event::Ui(Panel::Table, "table:row-resize:0".into(), Value::Number(40.)), &Default::default());
        core.dispatch(Event::Ui(Panel::Table, "table:resize-commit".into(), Value::Click), &Default::default());
        let after = core.board().unwrap().get("table").unwrap();
        assert_eq!(after.table.as_ref().unwrap().heights[0], orig_row0 + 20.);
        let rows_sum: f64 = after.table.as_ref().unwrap().heights.iter().sum();
        assert!((after.height - (rows_sum + title_h)).abs() < 1e-6);
    }

    fn ptr(at: [f64; 2], clicks: u32) -> crate::gesture::Pointer {
        crate::gesture::Pointer {
            at,
            button: crate::gesture::Button::Left,
            shift: false,
            alt: false,
            cmd: false,
            ctrl: false,
            clicks,
            space: false, held: None,
            pressure: None,
        }
    }

    #[derive(Clone, Default)]
    struct SharedMemStore(std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>);
    impl Store for SharedMemStore {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.lock().unwrap().get(name).cloned()
        }
        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(name.into(), bytes.to_vec());
            Ok(())
        }
    }

    fn fresh_table_core() -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut item = crate::tool::place(Tool::Table, [300., 200.], 1., 0).unwrap();
        item.id = "tbl".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        core
    }

    #[test]
    fn table_click_drag_release_ends_move_and_does_not_stick() {
        let mut core = fresh_table_core();
        let initial = core.board().unwrap().get("tbl").unwrap().clone();
        let center = [initial.x + initial.width / 2., initial.y + initial.height / 2.];

        // Single click selects the table without mounting the blocking inline editor overlay.
        core.dispatch(Event::PointerDown(ptr(center, 1)), &Default::default());
        assert_eq!(core.selection(), &["tbl".to_string()]);
        assert!(core.editing_table().is_none());
        assert!(core.panel(Panel::Table).is_none(), "table editor must not cover canvas on single click");

        core.dispatch(Event::PointerUp(ptr(center, 1)), &Default::default());
        assert!(!core.gesture_active(), "release must end move gesture");

        // Moving the pointer after release must NOT drag the table.
        core.dispatch(Event::PointerMove(ptr([center[0] + 120., center[1] + 80.], 0)), &Default::default());
        let after_hover = core.board().unwrap().get("tbl").unwrap();
        assert_eq!((after_hover.x, after_hover.y), (initial.x, initial.y));

        // Dragging moves the table and releasing commits the move and stops following.
        core.dispatch(Event::PointerDown(ptr(center, 1)), &Default::default());
        core.dispatch(Event::PointerMove(ptr([center[0] + 50., center[1] + 30.], 0)), &Default::default());
        core.dispatch(Event::PointerUp(ptr([center[0] + 50., center[1] + 30.], 1)), &Default::default());
        assert!(!core.gesture_active());
        let moved = core.board().unwrap().get("tbl").unwrap().clone();
        assert_eq!((moved.x, moved.y), (initial.x + 50., initial.y + 30.));

        core.dispatch(Event::PointerMove(ptr([center[0] + 200., center[1] + 200.], 0)), &Default::default());
        let settled = core.board().unwrap().get("tbl").unwrap();
        assert_eq!((settled.x, settled.y), (moved.x, moved.y));
    }

    #[test]
    fn table_cell_hit_includes_corners_padding_and_empty_space() {
        let core = fresh_table_core();
        let item = core.board().unwrap().get("tbl").unwrap();
        let table = item.table.as_ref().unwrap();
        assert!(table.rows[1][1].text.is_empty());
        let [left, top] = [item.x + table.columns[0], item.y + table.heights[0]];
        let [width, height] = [table.columns[1], table.heights[1]];
        for [x, y] in [
            [1., 1.],
            [width - 1., 1.],
            [1., height - 1.],
            [width - 1., height - 1.],
            [4., height / 2.],
            [width / 2., 4.],
            [width / 2., height - 4.],
        ] {
            assert_eq!(
                crate::table_style::hit_cell(item, [left + x, top + y]),
                Some((1, 1)),
                "cell offset ({x}, {y})",
            );
        }
    }

    #[test]
    fn table_double_click_enters_in_place_edit_with_same_geometry() {
        let mut core = fresh_table_core();
        core.set_capabilities(crate::Capabilities::all().with_canvas_first());
        core.camera.zoom = 1.5;
        let item = core.board().unwrap().get("tbl").unwrap().clone();
        let box_before = crate::panels::selection::screen_box(&item, core.camera());
        // Target cell (row 1, col 2).
        let world_pt = [item.x + 180. * 2. + 40., item.y + 48. * 1. + 20.];
        let screen_pt = core.camera().to_screen(world_pt);

        let mut transitions = 0;
        for clicks in [1, 2, 1, 2] {
            // Include another click pair delivered to the canvas while the editor is open.
            // The native editor normally owns these presses once mounted.
            for event in [Event::PointerDown(ptr(screen_pt, clicks)), Event::PointerUp(ptr(screen_pt, clicks))] {
                let was_editing = core.editing_table().is_some();
                let effects = core.dispatch(event, &Default::default());
                let is_editing = core.editing_table().is_some();
                if !was_editing && is_editing {
                    assert!(effects.contains(&Effect::FocusUi(Some("table:cell:tbl:1:2".into()))));
                }
                transitions += usize::from(was_editing != is_editing);
            }
        }

        assert_eq!(transitions, 1, "cell presses must keep the inline editor mounted");
        assert_eq!(core.editing_table(), Some("tbl"));
        assert!(!core.gesture_active(), "double-click edit must not arm a move drag");
        let tree = core.panel(Panel::Table).expect("in-place table panel opens on double click");
        assert!(tree.find("table:titlebar").is_none(), "untitled table must not add separate header bar");
        assert!(tree.find("table:dims").is_none(), "separate 'Table 3x3' header must be removed");
        assert!(tree.find("table:cell:tbl:1:2").is_some());

        let item_during = core.board().unwrap().get("tbl").unwrap();
        let box_during = crate::panels::selection::screen_box(item_during, core.camera());
        assert_eq!(box_before, box_during);

        // Escape exits in-place edit while keeping selection intact.
        let esc = core.dispatch(
            Event::UiKey {
                panel: Panel::Table,
                id: "table:cell:tbl:1:2".into(),
                chord: crate::keys::Chord { key: "escape".into(), cmd: false, ctrl: false, alt: false, shift: false },
                text: String::new(),
            },
            &Default::default(),
        );
        assert!(esc.contains(&Effect::FocusUi(None)));
        assert!(core.editing_table().is_none());
        assert!(core.panel(Panel::Table).is_none());
        assert_eq!(core.selection(), &["tbl".to_string()]);
    }

    #[test]
    fn table_click_outside_and_switch_table_commits_to_edited_table() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut tbl_a = crate::tool::place(Tool::Table, [0., 0.], 1., 0).unwrap();
        tbl_a.id = "tbl-a".into();
        let mut tbl_b = crate::tool::place(Tool::Table, [800., 0.], 1., 0).unwrap();
        tbl_b.id = "tbl-b".into();
        let a_box = [tbl_a.x, tbl_a.y, tbl_a.width, tbl_a.height];
        let b_center = [tbl_b.x + tbl_b.width / 2., tbl_b.y + tbl_b.height / 2.];
        core.dispatch(Event::Open(Board::from_items("Board", vec![tbl_a, tbl_b], 1).unwrap()), &Default::default());

        // Double-click cell (0, 0) of Table A.
        let cell00 = [a_box[0] + 40., a_box[1] + 20.];
        let fx = core.dispatch(Event::PointerDown(ptr(cell00, 2)), &Default::default());
        core.dispatch(Event::PointerUp(ptr(cell00, 2)), &Default::default());
        assert_eq!(core.editing_table(), Some("tbl-a"));
        assert!(fx.contains(&Effect::FocusUi(Some("table:cell:tbl-a:0:0".into()))));

        // Click empty canvas first (clearing selection & editing_table), then blur commit arrives.
        core.dispatch(Event::PointerDown(ptr([40., 600.], 1)), &Default::default());
        core.dispatch(Event::PointerUp(ptr([40., 600.], 1)), &Default::default());
        assert!(core.selection().is_empty());
        assert!(core.editing_table().is_none());
        core.dispatch(
            Event::Ui(Panel::Table, "table:cell:tbl-a:0:0".into(), Value::Text("Revenue".into())),
            &Default::default(),
        );
        assert_eq!(
            core.board().unwrap().get("tbl-a").unwrap().table.as_ref().unwrap().rows[0][0].text,
            "Revenue",
        );

        // Double-click cell (0, 1) of Table A, then click Table B; late blur must write into Table A, never Table B.
        let cell01 = [a_box[0] + 180. + 40., a_box[1] + 20.];
        let fx = core.dispatch(Event::PointerDown(ptr(cell01, 2)), &Default::default());
        core.dispatch(Event::PointerUp(ptr(cell01, 2)), &Default::default());
        assert!(fx.contains(&Effect::FocusUi(Some("table:cell:tbl-a:0:1".into()))));

        core.dispatch(Event::PointerDown(ptr(b_center, 1)), &Default::default());
        core.dispatch(Event::PointerUp(ptr(b_center, 1)), &Default::default());
        assert_eq!(core.selection(), &["tbl-b".to_string()]);
        assert!(core.editing_table().is_none());
        core.dispatch(
            Event::Ui(Panel::Table, "table:cell:tbl-a:0:1".into(), Value::Text("Q4".into())),
            &Default::default(),
        );
        assert_eq!(
            core.board().unwrap().get("tbl-a").unwrap().table.as_ref().unwrap().rows[0][1].text,
            "Q4",
        );
        assert_eq!(
            core.board().unwrap().get("tbl-b").unwrap().table.as_ref().unwrap().rows[0][1].text,
            "",
        );
    }

    #[test]
    fn table_cell_esc_cancels_without_commit() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let mut item = crate::tool::place(Tool::Table, [0., 0.], 1., 0).unwrap();
        item.id = "tbl".into();
        item.table.as_mut().unwrap().rows[0][0].text = "Orig".into();
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        core.selection = vec!["tbl".into()];
        core.editing_table = Some("tbl".into());

        let esc = core.dispatch(
            Event::UiKey {
                panel: Panel::Table,
                id: "table:cell:tbl:0:0".into(),
                chord: crate::keys::Chord { key: "escape".into(), cmd: false, ctrl: false, alt: false, shift: false },
                text: "Unsaved".into(),
            },
            &Default::default(),
        );
        assert!(esc.contains(&Effect::FocusUi(None)));
        assert!(core.editing_table().is_none());
        assert!(core.panel(Panel::Table).is_none());
        assert_eq!(core.board().unwrap().get("tbl").unwrap().table.as_ref().unwrap().rows[0][0].text, "Orig");
        assert!(!core.board().unwrap().can_undo(), "Esc must not push an undo step");
    }

    #[test]
    fn table_cell_tab_commits_once_and_advances() {
        let mut core = fresh_table_core();
        core.selection = vec!["tbl".into()];
        core.editing_table = Some("tbl".into());

        let fx = core.dispatch(
            Event::UiKey {
                panel: Panel::Table,
                id: "table:cell:tbl:0:0".into(),
                chord: crate::keys::Chord { key: "tab".into(), cmd: false, ctrl: false, alt: false, shift: false },
                text: "First".into(),
            },
            &Default::default(),
        );
        assert!(fx.contains(&Effect::FocusUi(Some("table:cell:tbl:0:1".into()))));
        assert_eq!(core.editing_table(), Some("tbl"));
        assert_eq!(core.board().unwrap().get("tbl").unwrap().table.as_ref().unwrap().rows[0][0].text, "First");

        // Re-sending the same text (as a stray blur would) must be a no-op with no extra undo step.
        let dup = core.dispatch(
            Event::Ui(Panel::Table, "table:cell:tbl:0:0".into(), Value::Text("First".into())),
            &Default::default(),
        );
        assert!(dup.is_empty());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(crate::action::Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("tbl").unwrap().table.as_ref().unwrap().rows[0][0].text, "");
    }

    #[test]
    fn table_cell_enter_commits_and_ends_editing() {
        let mut core = fresh_table_core();
        core.selection = vec!["tbl".into()];
        core.editing_table = Some("tbl".into());

        let fx = core.dispatch(
            Event::UiKey {
                panel: Panel::Table,
                id: "table:cell:tbl:0:0".into(),
                chord: crate::keys::Chord { key: "enter".into(), cmd: false, ctrl: false, alt: false, shift: false },
                text: "Done".into(),
            },
            &Default::default(),
        );
        assert!(fx.contains(&Effect::FocusUi(None)));
        assert!(core.editing_table().is_none(), "Enter must clear editing_table");
        assert!(core.panel(Panel::Table).is_none());
        assert_eq!(core.board().unwrap().get("tbl").unwrap().table.as_ref().unwrap().rows[0][0].text, "Done");

        let state = core.ui_state(false, false);
        core.dispatch(Event::Run(crate::action::Action::Undo), &state);
        assert_eq!(core.board().unwrap().get("tbl").unwrap().table.as_ref().unwrap().rows[0][0].text, "");
    }

    #[test]
    fn table_drag_ignores_non_matching_button_release() {
        let mut core = fresh_table_core();
        let initial = core.board().unwrap().get("tbl").unwrap().clone();
        let center = [initial.x + initial.width / 2., initial.y + initial.height / 2.];

        core.dispatch(Event::PointerDown(ptr(center, 1)), &Default::default());
        core.dispatch(Event::PointerMove(ptr([center[0] + 40., center[1] + 20.], 0)), &Default::default());
        assert!(core.gesture_active());
        assert_eq!(core.active_gesture_button(), Some(crate::gesture::Button::Left));

        // Releasing the right mouse button must not prematurely end the primary left drag.
        let mut right_up = ptr([center[0] + 40., center[1] + 20.], 1);
        right_up.button = crate::gesture::Button::Right;
        core.dispatch(Event::PointerUp(right_up), &Default::default());
        assert!(core.gesture_active(), "right-button release must not cancel left drag");

        // Releasing the left mouse button finishes the drag cleanly.
        core.dispatch(Event::PointerUp(ptr([center[0] + 40., center[1] + 20.], 1)), &Default::default());
        assert!(!core.gesture_active());
        let moved = core.board().unwrap().get("tbl").unwrap();
        assert_eq!((moved.x, moved.y), (initial.x + 40., initial.y + 20.));
    }

    #[test]
    fn table_style_applies_header_bands_and_footer_to_item() {
        let mut core = fresh_table_core();
        core.selection = vec!["tbl".into()];
        let state = core.ui_state(false, false);

        // Open alternating colour style popover from the selection toolbar.
        core.dispatch(Event::Ui(Panel::Selection, "sel:table-style:trigger".into(), Value::Click), &state);
        let sel_tree = core.panel(Panel::Selection).unwrap();
        assert!(sel_tree.find("sel:table-style:preset:blue").is_some());
        assert!(sel_tree.find("sel:table-style:header-row").is_some());
        assert!(sel_tree.find("sel:table-style:footer-row").is_some());

        // Apply the Blue preset: writes colours into the board item so peers see it.
        core.dispatch(Event::Ui(Panel::Selection, "sel:table-style:preset:blue".into(), Value::Click), &state);
        let item = core.board().unwrap().get("tbl").unwrap();
        let st = item.table_style.as_ref().expect("table_style written to item");
        assert_eq!(st.header, "#4a86e8");
        assert_eq!(st.band1, "#ffffff");
        assert_eq!(st.band2, "#e8f0fe");
        assert_eq!(st.border, "#b8cef4");
        assert!(item.table.as_ref().unwrap().header_row);
        assert_eq!(crate::table_style::resolve_cell_style(item, 0, 0).fill, "#4a86e8");
        assert_eq!(crate::table_style::resolve_cell_style(item, 1, 0).fill, "#ffffff");
        assert_eq!(crate::table_style::resolve_cell_style(item, 2, 0).fill, "#e8f0fe");

        // Toggle footer row on -> last row uses footer colour and bold weight.
        core.dispatch(Event::Ui(Panel::Selection, "sel:table-style:footer-row".into(), Value::Bool(true)), &state);
        let item = core.board().unwrap().get("tbl").unwrap();
        assert!(item.table_style.as_ref().unwrap().footer_row);
        let foot = crate::table_style::resolve_cell_style(item, 2, 0);
        assert_eq!(foot.fill, "#c9daf8");
        assert!(foot.bold);

        // Toggle header row off -> row 0 falls back to alternating band1.
        core.dispatch(Event::Ui(Panel::Selection, "sel:table-style:header-row".into(), Value::Bool(false)), &state);
        let item = core.board().unwrap().get("tbl").unwrap();
        assert!(!item.table.as_ref().unwrap().header_row);
        assert_eq!(crate::table_style::resolve_cell_style(item, 0, 0).fill, "#ffffff");
        assert_eq!(crate::table_style::resolve_cell_style(item, 1, 0).fill, "#e8f0fe");
    }

    #[test]
    fn custom_table_style_persists_in_per_user_store_across_boards_and_deletes() {
        let store = SharedMemStore::default();
        let mut core1 = Core::new(Box::new(store.clone()), 1);
        let mut t1 = crate::tool::place(Tool::Table, [0., 0.], 1., 0).unwrap();
        t1.id = "t1".into();
        core1.dispatch(Event::Open(Board::from_items("Board A", vec![t1], 1).unwrap()), &Default::default());
        core1.selection = vec!["t1".into()];
        let s1 = core1.ui_state(false, false);

        // Customise colours on Board A and save as a custom style.
        core1.dispatch(Event::Ui(Panel::Selection, "sel:table-style:color:header".into(), Value::Text("#123456".into())), &s1);
        core1.dispatch(Event::Ui(Panel::Selection, "sel:table-style:color:band2".into(), Value::Text("#eef6ff".into())), &s1);
        core1.dispatch(Event::Ui(Panel::Selection, "sel:table-style:save".into(), Value::Click), &s1);
        assert_eq!(core1.settings().table_styles().len(), 1);
        let saved_id = core1.settings().table_styles()[0].id.clone();

        // New Core instance on a different board sees the saved custom style from settings.json.
        let mut core2 = Core::new(Box::new(store.clone()), 2);
        let mut t2 = crate::tool::place(Tool::Table, [0., 0.], 1., 0).unwrap();
        t2.id = "t2".into();
        core2.dispatch(Event::Open(Board::from_items("Board B", vec![t2], 2).unwrap()), &Default::default());
        core2.selection = vec!["t2".into()];
        let s2 = core2.ui_state(false, false);
        assert_eq!(core2.settings().table_styles().len(), 1);
        core2.dispatch(Event::Ui(Panel::Selection, format!("sel:table-style:custom:{saved_id}"), Value::Click), &s2);
        let applied = core2.board().unwrap().get("t2").unwrap();
        assert_eq!(applied.table_style.as_ref().unwrap().header, "#123456");
        assert_eq!(applied.table_style.as_ref().unwrap().band2, "#eef6ff");

        // Deleting removes it from the per-user store for future sessions.
        core2.dispatch(Event::Ui(Panel::Selection, format!("sel:table-style:delete:{saved_id}"), Value::Click), &s2);
        assert!(core2.settings().table_styles().is_empty());
        let core3 = Core::new(Box::new(store), 3);
        assert!(core3.settings().table_styles().is_empty());
    }

    #[test]
    fn old_table_without_style_fields_loads_cleanly() {
        let old_node: ref_editor::Node = serde_json::from_value(serde_json::json!({
            "id": "legacy-tbl",
            "kind": "table",
            "x": 10, "y": 20, "width": 360, "height": 96,
            "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "",
            "fill": "#ffffff", "stroke": "#cfd6e2", "strokeWidth": 1, "text": "",
            "fontSize": 16, "points": [], "asset": null, "url": null, "comment": "",
            "table": {
                "columns": [180, 180],
                "heights": [48, 48],
                "rows": [
                    [{"text": "A", "fill": null}, {"text": "B", "fill": null}],
                    [{"text": "1", "fill": null}, {"text": "2", "fill": null}]
                ],
                "headerRow": true
            }
        }))
        .expect("legacy table JSON without tableStyle must deserialize");
        assert!(old_node.table_style.is_none());
        let board = Board::from_items("Old", vec![old_node], 1).unwrap();
        let item = board.get("legacy-tbl").unwrap();
        assert!(item.table_style.is_none());
        assert_eq!(crate::table_style::resolve_cell_style(item, 0, 0).fill, "#eef2f7");
        assert_eq!(crate::table_style::resolve_cell_style(item, 1, 0).fill, "#ffffff");
        assert_eq!(crate::table_style::resolve_cell_style(item, 1, 0).border, "#cfd6e2");
    }
}
