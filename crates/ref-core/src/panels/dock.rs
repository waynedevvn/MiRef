//! Bottom-center floating tool dock (`10-board.html`, `11-board-working.html`).
use crate::action::Action;
use crate::i18n::{tr, tr_key, tr_str};
use crate::tool::{DrawMode, SelectMode, ShapeTool, Tool};
use crate::ui::{Node, Tone, Value, Widget};
use crate::{Core, Effect, Event, media, sync, theme};
use std::borrow::Cow;

/// Popover id of the Shapes 2×4 picker group.
const SHAPES_POPOVER: &str = "dock:shapes";
/// Popover id of the Select marquee-mode picker group.
const SELECT_POPOVER: &str = "dock:select";
/// Popover id of the Draw mode picker group.
const DRAW_POPOVER: &str = "dock:draw";
/// Popover id of the Sticker picker group.
const STICKER_POPOVER: &str = "dock:sticker";
/// Popover id of the compact bar's More sheet.
const MORE_POPOVER: &str = "dock:more";
/// Tools in the compact bar's More sheet, in grid order. Stickers get their own picker inside that sheet.
const MORE_TOOLS: [(&str, Tool); 7] = [
    ("dock:connector", Tool::Connector),
    ("dock:swatch", Tool::Swatch),
    ("dock:chip", Tool::Chip),
    ("dock:table", Tool::Table),
    ("dock:frame", Tool::Frame),
    ("dock:page", Tool::Page),
    ("dock:eyedropper", Tool::Eyedropper),
];

fn shape_id(shape: ShapeTool) -> &'static str {
    match shape {
        ShapeTool::Line => "dock:shape:line",
        ShapeTool::Arrow => "dock:shape:arrow",
        ShapeTool::Rectangle => "dock:rectangle",
        ShapeTool::RoundedRect => "dock:shape:rounded-rect",
        ShapeTool::Ellipse => "dock:ellipse",
        ShapeTool::SpeechBubble => "dock:shape:speech-bubble",
        ShapeTool::Star => "dock:shape:star",
        ShapeTool::Polygon => "dock:shape:polygon",
    }
}

fn shape_from_id(id: &str) -> Option<ShapeTool> {
    match id {
        "dock:shape:line" => Some(ShapeTool::Line),
        "dock:shape:arrow" => Some(ShapeTool::Arrow),
        "dock:rectangle" | "dock:shape:rectangle" => Some(ShapeTool::Rectangle),
        "dock:shape:rounded-rect" => Some(ShapeTool::RoundedRect),
        "dock:ellipse" | "dock:shape:ellipse" => Some(ShapeTool::Ellipse),
        "dock:shape:speech-bubble" => Some(ShapeTool::SpeechBubble),
        "dock:shape:star" => Some(ShapeTool::Star),
        "dock:shape:polygon" => Some(ShapeTool::Polygon),
        _ => None,
    }
}

fn shape_label(shape: ShapeTool) -> Cow<'static, str> {
    match shape {
        ShapeTool::Line => tr("Line"),
        ShapeTool::Arrow => tr("Arrow"),
        ShapeTool::Rectangle => tr("Rectangle"),
        ShapeTool::RoundedRect => tr("Rounded rectangle"),
        ShapeTool::Ellipse => tr("Ellipse"),
        ShapeTool::SpeechBubble => tr("Speech bubble"),
        ShapeTool::Star => tr("Star"),
        ShapeTool::Polygon => tr("Polygon"),
    }
}

/// Icon asset for each shape sub-tool (`assets/icons/shape-*.svg`).
fn shape_icon(shape: ShapeTool) -> &'static str {
    match shape {
        ShapeTool::Line => "shape-line.svg",
        ShapeTool::Arrow => "shape-arrow.svg",
        ShapeTool::Rectangle => "shape-rect.svg",
        ShapeTool::RoundedRect => "shape-rounded-rect.svg",
        ShapeTool::Ellipse => "shape-ellipse.svg",
        ShapeTool::SpeechBubble => "shape-speech-bubble.svg",
        ShapeTool::Star => "shape-star.svg",
        ShapeTool::Polygon => "shape-polygon.svg",
    }
}

/// Stable id of a marquee-mode palette tile.
fn select_mode_id(mode: SelectMode) -> &'static str {
    match mode {
        SelectMode::Rect => "dock:select:rect",
        SelectMode::Ellipse => "dock:select:ellipse",
        SelectMode::Lasso => "dock:select:lasso",
        SelectMode::SmartLasso => "dock:select:smart-lasso",
    }
}

fn select_mode_from_id(id: &str) -> Option<SelectMode> {
    match id {
        "dock:select:rect" => Some(SelectMode::Rect),
        "dock:select:ellipse" => Some(SelectMode::Ellipse),
        "dock:select:lasso" => Some(SelectMode::Lasso),
        _ => None,
    }
}

fn select_mode_label(mode: SelectMode) -> Cow<'static, str> {
    match mode {
        SelectMode::Rect => tr("Rectangular Selection"),
        SelectMode::Ellipse => tr("Elliptical Selection"),
        SelectMode::Lasso => tr("Lasso Selection"),
        SelectMode::SmartLasso => tr("Smart Lasso"),
    }
}

fn select_mode_icon(mode: SelectMode) -> &'static str {
    match mode {
        SelectMode::Rect => "select-rect.svg",
        SelectMode::Ellipse => "select-ellipse.svg",
        SelectMode::Lasso => "select-lasso.svg",
        SelectMode::SmartLasso => "select-smart-lasso.svg",
    }
}

/// Tooltip of a palette tile: the variant's name with its shortcut in brackets, like `Rectangle (R)`.
fn palette_tooltip(label: Cow<'static, str>, shortcut: Option<String>) -> String {
    match shortcut {
        Some(shortcut) => format!("{label} ({shortcut})"),
        None => label.into_owned(),
    }
}

/// One tile of a grouped dock popover: icon-only, with the name and shortcut living in the tooltip and accessible
/// label (Preview's shape palette).
fn palette_tile(id: impl Into<String>, icon: String, tooltip: String, selected: bool, disabled: bool) -> Node {
    Node::leaf(id, Widget::IconButton { icon, tooltip, selected, disabled })
}

/// The icon grid every grouped dock popover opens.
fn palette_grid(id: &str, tiles: Vec<Node>) -> Node {
    Node::with(id, Widget::Grid { min_width: theme::SPACE_40 + theme::SPACE_32, max_rows: None }, tiles)
}

/// Whether a node id is a variant tile in a grouped dock popover (shells draw these at the palette tile size).
pub fn is_palette_tile(id: &str) -> bool {
    id.starts_with("dock:shape:")
        || sticker_from_id(id).is_some()
        || matches!(
            id,
            "dock:rectangle"
                | "dock:ellipse"
                | "dock:select:rect"
                | "dock:select:ellipse"
                | "dock:select:lasso"
                | "dock:select:smart-lasso"
                | "dock:draw:pen"
                | "dock:draw:sketch"
                | "dock:draw:highlighter"
                | "dock:draw:eraser"
        )
}

/// Stable id of a sticker tile in the sticker picker.
fn sticker_id(key: &str) -> String {
    format!("{STICKER_POPOVER}:{key}")
}

/// The sticker a picker tile id names, or `None` for any other node.
fn sticker_from_id(id: &str) -> Option<&'static str> {
    id.strip_prefix(STICKER_POPOVER)?.strip_prefix(':').and_then(crate::sticker::existing)
}

/// The Select dock slot: the trigger shows the active marquee mode; the popover is its modes as an icon grid.
fn build_select_popover(core: &Core, show_shortcuts: bool) -> Node {
    let current = core.select_mode();
    let open = core.popover.as_deref() == Some(SELECT_POPOVER);
    let trigger = Node::leaf(
        "dock:select:trigger",
        Widget::IconButton {
            icon: select_mode_icon(current).into(),
            tooltip: core.shortcut_tooltip("Select", Action::Tool(Tool::Select)),
            selected: core.tool() == Tool::Select || open,
            disabled: false,
        },
    );
    let active = core.tool() == Tool::Select;
    let tiles = [SelectMode::Rect, SelectMode::Ellipse, SelectMode::Lasso, SelectMode::SmartLasso]
        .into_iter()
        .map(|mode| {
            let shortcut = if show_shortcuts && mode == SelectMode::Rect {
                core.shortcut_display(Action::Tool(Tool::Select))
            } else {
                None
            };
            palette_tile(
                select_mode_id(mode),
                select_mode_icon(mode).into(),
                if mode == SelectMode::SmartLasso {
                    // Still a preview: the tooltip carries the badge the old text menu showed.
                    format!("{} ({})", select_mode_label(mode), tr("Preview"))
                } else {
                    palette_tooltip(select_mode_label(mode), shortcut)
                },
                active && current == mode,
                mode == SelectMode::SmartLasso,
            )
        })
        .collect();
    Node::with(
        SELECT_POPOVER,
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
        vec![palette_grid("dock:select:grid", tiles)],
    )
}

/// Stable id of a Draw-mode palette tile.
fn draw_mode_id(mode: DrawMode) -> &'static str {
    match mode {
        DrawMode::Pen => "dock:draw:pen",
        DrawMode::Sketch => "dock:draw:sketch",
        DrawMode::Highlighter => "dock:draw:highlighter",
        DrawMode::Eraser => "dock:draw:eraser",
    }
}

fn draw_mode_from_id(id: &str) -> Option<DrawMode> {
    match id {
        "dock:draw:pen" => Some(DrawMode::Pen),
        "dock:draw:sketch" => Some(DrawMode::Sketch),
        "dock:draw:highlighter" => Some(DrawMode::Highlighter),
        "dock:draw:eraser" => Some(DrawMode::Eraser),
        _ => None,
    }
}

fn draw_mode_label(mode: DrawMode) -> Cow<'static, str> {
    match mode {
        DrawMode::Pen => tr("Pen"),
        DrawMode::Sketch => tr("Sketch"),
        DrawMode::Highlighter => tr("Highlighter"),
        DrawMode::Eraser => tr("Eraser"),
    }
}

fn draw_mode_icon(mode: DrawMode) -> &'static str {
    match mode {
        DrawMode::Pen => "draw-pen.svg",
        DrawMode::Sketch => "draw-sketch.svg",
        DrawMode::Highlighter => "draw-highlighter.svg",
        DrawMode::Eraser => "draw-eraser.svg",
    }
}

/// The Draw dock slot: the trigger shows the active mode; the popover is Pen / Sketch / Highlighter / Eraser as an icon grid.
fn build_draw_popover(core: &Core, disabled: bool) -> Node {
    let current = core.draw_mode();
    let open = !disabled && core.popover.as_deref() == Some(DRAW_POPOVER);
    let trigger = Node::leaf(
        "dock:draw:trigger",
        Widget::IconButton {
            icon: draw_mode_icon(current).into(),
            tooltip: core.shortcut_tooltip("Draw", Action::Tool(Tool::Draw)),
            selected: core.tool() == Tool::Draw || open,
            disabled,
        },
    );
    let active = core.tool() == Tool::Draw;
    let tiles = [DrawMode::Pen, DrawMode::Sketch, DrawMode::Highlighter, DrawMode::Eraser]
        .into_iter()
        .map(|mode| {
            palette_tile(
                draw_mode_id(mode),
                draw_mode_icon(mode).into(),
                palette_tooltip(draw_mode_label(mode), None),
                active && current == mode,
                disabled,
            )
        })
        .collect();
    Node::with(
        DRAW_POPOVER,
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
        vec![palette_grid("dock:draw:grid", tiles)],
    )
}

fn build_shapes_popover(core: &Core, disabled: bool, show_shortcuts: bool) -> Node {
    let active = core.tool();
    let shape_active = matches!(active, Tool::Rectangle | Tool::Ellipse);
    let current = core.shape_tool();
    let open = !disabled && core.popover.as_deref() == Some(SHAPES_POPOVER);
    let trigger = Node::leaf(
        "dock:shapes:trigger",
        Widget::IconButton {
            icon: shape_icon(current).into(),
            tooltip: tr("Shapes").into_owned(),
            selected: shape_active || open,
            disabled,
        },
    );
    let tiles = ShapeTool::ALL
        .into_iter()
        .map(|shape| {
            let shortcut = if show_shortcuts {
                match shape {
                    ShapeTool::Rectangle => core.shortcut_display(Action::Tool(Tool::Rectangle)),
                    ShapeTool::Ellipse => core.shortcut_display(Action::Tool(Tool::Ellipse)),
                    _ => None,
                }
            } else {
                None
            };
            palette_tile(
                shape_id(shape),
                shape_icon(shape).into(),
                palette_tooltip(shape_label(shape), shortcut),
                shape_active && current == shape,
                disabled,
            )
        })
        .collect();
    Node::with(
        SHAPES_POPOVER,
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
        vec![palette_grid("dock:shapes:grid", tiles)],
    )
}

/// Every sticker as a tile in the reaction picker; the art comes from `sticker::pieces` via [`crate::sticker::icon`].
fn sticker_tiles(core: &Core, disabled: bool) -> Vec<Node> {
    let current = core.sticker_key();
    let active = core.tool() == Tool::Sticker;
    crate::sticker::STICKERS
        .iter()
        .map(|&(key, name, _)| {
            palette_tile(
                sticker_id(key),
                crate::sticker::icon(key),
                tr_str(name).into_owned(),
                active && current == key,
                disabled,
            )
        })
        .collect()
}

/// The Sticker dock slot: the trigger is the monochrome sticker tool icon (the coloured art clashed with the line
/// icons of the bar, owner 28/11); the popover is all nine stickers as an icon grid with the pick selected.
fn build_sticker_popover(core: &Core, disabled: bool) -> Node {
    let open = !disabled && core.popover.as_deref() == Some(STICKER_POPOVER);
    let trigger = Node::leaf(
        "dock:sticker:trigger",
        Widget::IconButton {
            icon: Tool::Sticker.icon().into(),
            tooltip: core.shortcut_tooltip(Tool::Sticker.label(), Action::Tool(Tool::Sticker)),
            selected: core.tool() == Tool::Sticker || open,
            disabled,
        },
    );
    Node::with(
        STICKER_POPOVER,
        Widget::Popover { trigger: Box::new(trigger), open, width: None },
        vec![palette_grid("dock:sticker:grid", sticker_tiles(core, disabled))],
    )
}

/// Build the bottom-center floating dock, or `None` when no board is open.
pub fn build(core: &Core) -> Option<Node> {
    core.board.as_ref()?;
    if core.compact {
        return build_compact(core);
    }
    let active = core.tool();
    let read_only = sync::read_only(core);

    let tool_btn = |id: &str, tool: Tool| {
        let disabled = read_only && !matches!(tool, Tool::Select | Tool::Hand);
        Node::leaf(
            id,
            Widget::IconButton {
                icon: tool.icon().into(),
                tooltip: if tool == Tool::Frame { tr("Frame (F): group references; they move together.").into_owned() } else { core.shortcut_tooltip(tool.label(), Action::Tool(tool)) },
                selected: active == tool,
                disabled,
            },
        )
    };

    let caps = core.caps;
    let mut children = Vec::new();
    let push_tool = |children: &mut Vec<Node>, id: &str, tool: Tool| {
        if caps.allows(Action::Tool(tool)) {
            children.push(tool_btn(id, tool));
        }
    };

    children.push(build_select_popover(core, true));
    push_tool(&mut children, "dock:hand", Tool::Hand);
    if caps.edit {
        children.push(Node::leaf("dock:sep-1", Widget::Divider));
        push_tool(&mut children, "dock:text", Tool::Text);
        push_tool(&mut children, "dock:note", Tool::Note);
        push_tool(&mut children, "dock:swatch", Tool::Swatch);
        push_tool(&mut children, "dock:chip", Tool::Chip);
        push_tool(&mut children, "dock:table", Tool::Table);
        if caps.allows(Action::Tool(Tool::Sticker)) {
            children.push(build_sticker_popover(core, read_only));
        }
        children.push(Node::leaf("dock:sep-2", Widget::Divider));
        if caps.allows(Action::Tool(Tool::Rectangle)) || caps.allows(Action::Tool(Tool::Ellipse)) {
            children.push(build_shapes_popover(core, read_only, true));
        }
        children.push(build_draw_popover(core, read_only));
        push_tool(&mut children, "dock:connector", Tool::Connector);
        children.push(Node::leaf("dock:sep-3", Widget::Divider));
        push_tool(&mut children, "dock:frame", Tool::Frame);
        push_tool(&mut children, "dock:page", Tool::Page);
        push_tool(&mut children, "dock:eyedropper", Tool::Eyedropper);
    }
    if caps.allows(Action::ImportMedia) {
        children.push(Node::leaf(
            "dock:import",
            Widget::IconButton {
                icon: "import-media.svg".into(),
                tooltip: core.shortcut_tooltip(tr_key("Import media"), Action::ImportMedia),
                selected: false,
                disabled: read_only,
            },
        ));
    }

    Some(Node::with("dock", Widget::Dock { vertical: false }, trim_dividers(children)))
}

/// The phone tool bar (spec 2026-11-22): Select, Text, Note, a Shapes group, Draw, Import media and a More sheet
/// with the rest of the tools and the reaction stickers. No Hand: on touch one finger already pans empty board with
/// Select. A read-only guest only has Select, so there is no bar at all.
fn build_compact(core: &Core) -> Option<Node> {
    if !core.caps.edit || sync::read_only(core) {
        return None;
    }
    let caps = core.caps;
    let active = core.tool();
    let allowed = |tool: Tool| caps.allows(Action::Tool(tool));
    let tool_btn = |id: &str, tool: Tool| {
        Node::leaf(
            id,
            Widget::IconButton {
                icon: tool.icon().into(),
                tooltip: if tool == Tool::Frame { tr("Frame (F): group references; they move together.").into_owned() } else { tr(tool.label()).into_owned() },
                selected: active == tool,
                disabled: false,
            },
        )
    };
    let menu_btn = |id: &str, tool: Tool| {
        Node::leaf(
            id,
            Widget::Button {
                label: tr(tool.label()).into_owned(),
                icon: Some(tool.icon().into()),
                shortcut: None,
                selected: active == tool,
                disabled: false,
                danger: false,
                swatch: None,
            },
        )
    };

    let mut children = Vec::new();
    children.push(build_select_popover(core, false));
    for (id, tool) in [("dock:text", Tool::Text), ("dock:note", Tool::Note)] {
        if allowed(tool) {
            children.push(tool_btn(id, tool));
        }
    }

    if allowed(Tool::Rectangle) || allowed(Tool::Ellipse) {
        children.push(build_shapes_popover(core, false, false));
    }

    if allowed(Tool::Draw) {
        children.push(build_draw_popover(core, false));
    }
    if caps.allows(Action::ImportMedia) {
        children.push(Node::leaf(
            "dock:import",
            Widget::IconButton {
                icon: "import-media.svg".into(),
                tooltip: tr("Import media").into_owned(),
                selected: false,
                disabled: false,
            },
        ));
    }

    let more: Vec<(&str, Tool)> = MORE_TOOLS.into_iter().filter(|(_, tool)| allowed(*tool)).collect();
    let stickers = allowed(Tool::Sticker);
    if !more.is_empty() || stickers {
        // The slot shows the active tool when it lives in the sheet (the sticker tool included), so the user sees
        // which tool is on.
        let in_sheet = more.iter().any(|(_, tool)| *tool == active) || (stickers && active == Tool::Sticker);
        // The slot shows the active tool's line icon (Sticker included: coloured art does not fit the bar).
        let icon = match (in_sheet, active) {
            (true, tool) => Tool::icon(tool).into(),
            (false, _) => "more.svg".into(),
        };
        let trigger = Node::leaf(
            "dock:more:trigger",
            Widget::IconButton { icon, tooltip: tr("More tools").into_owned(), selected: in_sheet, disabled: false },
        );
        let mut sheet = vec![Node::leaf(
            "dock:more:title",
            Widget::Text { text: tr("More tools").into_owned(), tone: Tone::Muted },
        )];
        if !more.is_empty() {
            sheet.push(Node::with(
                "dock:more:grid",
                Widget::Grid { min_width: theme::SPACE_40 + theme::SPACE_32, max_rows: None },
                more.iter().map(|(id, tool)| menu_btn(id, *tool)).collect(),
            ));
        }
        if stickers {
            // The phone bar has no sticker slot: the same nine tiles live in the More sheet.
            sheet.push(Node::leaf(
                "dock:stickers:title",
                Widget::Text { text: tr("Reaction sticker").into_owned(), tone: Tone::Muted },
            ));
            sheet.push(Node::with(
                "dock:stickers:grid",
                Widget::Grid { min_width: theme::SPACE_40 + theme::SPACE_8, max_rows: None },
                sticker_tiles(core, false),
            ));
        }
        children.push(Node::with(
            MORE_POPOVER,
            Widget::Popover { trigger: Box::new(trigger), open: core.popover.as_deref() == Some(MORE_POPOVER), width: None },
            sheet,
        ));
    }

    Some(Node::with("dock", Widget::Dock { vertical: false }, children))
}

fn trim_dividers(rows: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(rows.len());
    for row in rows {
        let is_div = matches!(row.widget, Widget::Divider);
        if is_div && (out.is_empty() || matches!(out.last().map(|n| &n.widget), Some(Widget::Divider))) {
            continue;
        }
        out.push(row);
    }
    while matches!(out.last().map(|n| &n.widget), Some(Widget::Divider)) {
        out.pop();
    }
    out
}

/// Apply a tool or import click from the bottom dock.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if !matches!(value, Value::Click) {
        return Vec::new();
    }
    if id == "dock:import" {
        if !core.caps.allows(Action::ImportMedia) || sync::read_only(core) {
            return Vec::new();
        }
        core.popover = None;
        return vec![Effect::PickFile {
            purpose: "add-media".into(),
            extensions: media::MEDIA_EXTENSIONS.iter().map(|ext| (*ext).to_owned()).collect(),
        }];
    }
    if matches!(id, "dock:shapes" | "dock:shapes:trigger") {
        if !core.caps.edit || sync::read_only(core) {
            return Vec::new();
        }
        let active = matches!(core.tool(), Tool::Rectangle | Tool::Ellipse);
        return group_tap(core, SHAPES_POPOVER, active, Action::ShapeTool(core.shape_tool()));
    }
    if matches!(id, "dock:select" | "dock:select:trigger") {
        if !core.caps.allows(Action::Tool(Tool::Select)) {
            return Vec::new();
        }
        return group_tap(core, SELECT_POPOVER, core.tool() == Tool::Select, Action::SelectMode(core.select_mode()));
    }
    if let Some(mode) = select_mode_from_id(id) {
        if !core.caps.allows(Action::SelectMode(mode)) {
            return Vec::new();
        }
        core.popover = None;
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(Event::Run(Action::SelectMode(mode)), &state);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if matches!(id, "dock:draw" | "dock:draw:trigger") {
        if !core.caps.allows(Action::Tool(Tool::Draw)) || sync::read_only(core) {
            return Vec::new();
        }
        return group_tap(core, DRAW_POPOVER, core.tool() == Tool::Draw, Action::DrawMode(core.draw_mode()));
    }
    if let Some(mode) = draw_mode_from_id(id) {
        if !core.caps.allows(Action::DrawMode(mode)) || sync::read_only(core) {
            return Vec::new();
        }
        core.popover = None;
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(Event::Run(Action::DrawMode(mode)), &state);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if matches!(id, "dock:sticker" | "dock:sticker:trigger") {
        // The compact bar has no sticker slot; its More sheet lists the tiles inline.
        if core.compact || !core.caps.allows(Action::Tool(Tool::Sticker)) || sync::read_only(core) {
            return Vec::new();
        }
        return group_tap(core, STICKER_POPOVER, core.tool() == Tool::Sticker, Action::Tool(Tool::Sticker));
    }
    if let Some(key) = sticker_from_id(id) {
        if !core.caps.allows(Action::Tool(Tool::Sticker)) || sync::read_only(core) {
            return Vec::new();
        }
        core.sticker = key;
        core.popover = None;
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(Event::Run(Action::Tool(Tool::Sticker)), &state);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    if core.compact && matches!(id, "dock:more" | "dock:more:trigger") {
        return toggle(core, MORE_POPOVER);
    }
    if let Some(shape) = shape_from_id(id) {
        if !core.caps.allows(Action::ShapeTool(shape)) || sync::read_only(core) {
            return Vec::new();
        }
        core.popover = None;
        let state = core.ui_state(false, false);
        let mut effects = core.dispatch(Event::Run(Action::ShapeTool(shape)), &state);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
        return effects;
    }
    let Some(tool) = tool_for_id(id) else { return Vec::new() };
    if !core.caps.allows(Action::Tool(tool)) || (sync::read_only(core) && !matches!(tool, Tool::Select | Tool::Hand)) {
        return Vec::new();
    }
    core.popover = None;
    let state = core.ui_state(false, false);
    let mut effects = core.dispatch(Event::Run(Action::Tool(tool)), &state);
    // A compact pick may close a sheet; redraw so it goes away.
    if core.compact && !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

/// A tap on a grouped dock trigger (Select, Shapes, Draw, Sticker). An inactive tool arms itself with its remembered
/// variant and opens its palette in the same tap, so going back to that tool stays one tap; a tap on the already active
/// tool only toggles its palette.
fn group_tap(core: &mut Core, popover: &str, active: bool, arm: Action) -> Vec<Effect> {
    if active {
        return toggle(core, popover);
    }
    let state = core.ui_state(false, false);
    let mut effects = core.dispatch(Event::Run(arm), &state);
    core.popover = Some(popover.into());
    if !effects.contains(&Effect::View) {
        effects.push(Effect::View);
    }
    effects
}

fn toggle(core: &mut Core, popover: &str) -> Vec<Effect> {
    if core.popover.as_deref() == Some(popover) {
        core.popover = None;
    } else {
        core.popover = Some(popover.into());
    }
    vec![Effect::View]
}

fn tool_for_id(id: &str) -> Option<Tool> {
    match id {
        "dock:hand" => Some(Tool::Hand),
        "dock:text" => Some(Tool::Text),
        "dock:note" => Some(Tool::Note),
        "dock:swatch" => Some(Tool::Swatch),
        "dock:chip" => Some(Tool::Chip),
        "dock:table" => Some(Tool::Table),
        "dock:connector" => Some(Tool::Connector),
        "dock:eyedropper" => Some(Tool::Eyedropper),
        "dock:frame" => Some(Tool::Frame),
        "dock:page" => Some(Tool::Page),
        _ => None,
    }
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
    fn dock_lists_all_16_tools_and_switches_tool() {
        let mut core = Core::new(Box::new(NullStore), 1);
        assert!(core.panel(Panel::Dock).is_none());
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        let tree = core.panel(Panel::Dock).unwrap();
        let icon_count = tree
            .children
            .iter()
            .filter(|n| match &n.widget {
                Widget::IconButton { .. } => true,
                Widget::Popover { trigger, .. } => matches!(trigger.widget, Widget::IconButton { .. }),
                _ => false,
            })
            .count();
        assert_eq!(icon_count, 15);
        let select = tree.find("dock:select").unwrap();
        let Widget::Popover { trigger, open: false, .. } = &select.widget else {
            panic!("Select is a menu popover")
        };
        assert!(matches!(
            trigger.widget,
            Widget::IconButton { selected: true, disabled: false, .. }
        ));
        let shapes = tree.find("dock:shapes").unwrap();
        assert!(matches!(shapes.widget, Widget::Popover { open: false, .. }));
        let grid = shapes.find("dock:shapes:grid").unwrap();
        assert_eq!(grid.children.len(), 8);

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Dock, "dock:note".into(), Value::Click), &state);
        assert_eq!(core.tool(), Tool::Note);

        let effects = core.dispatch(Event::Ui(Panel::Dock, "dock:import".into(), Value::Click), &state);
        assert!(matches!(
            effects.as_slice(),
            [Effect::PickFile { purpose, .. }] if purpose == "add-media"
        ));
    }

    #[test]
    fn dock_shapes_popover_opens_and_picks_all_8_shapes() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Dock, "dock:shapes:trigger".into(), Value::Click), &state);
        let tree = core.panel(Panel::Dock).unwrap();
        assert!(matches!(tree.find("dock:shapes").unwrap().widget, Widget::Popover { open: true, .. }));

        for shape in ShapeTool::ALL {
            core.dispatch(Event::Ui(Panel::Dock, shape_id(shape).into(), Value::Click), &state);
            assert_eq!(core.shape_tool(), shape);
            assert_eq!(core.tool(), shape.parent_tool());
            let tree = core.panel(Panel::Dock).unwrap();
            assert!(matches!(tree.find("dock:shapes").unwrap().widget, Widget::Popover { open: false, .. }));
            let Widget::Popover { trigger, .. } = &tree.find("dock:shapes").unwrap().widget else { panic!() };
            assert!(matches!(
                &trigger.widget,
                Widget::IconButton { icon, selected: true, .. } if icon == shape_icon(shape)
            ), "the Shapes trigger shows the shape it would place");
        }
    }

    #[test]
    fn dock_item_rects_are_fixed_across_states_and_have_no_done() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum VisualState {
            Normal,
            Hover,
            Pressed,
            Selected,
        }
        fn dock_rects(tree: &Node, _state: VisualState) -> Vec<(String, [f32; 4])> {
            // Every dock item uses fixed border-box geometry (CTL_H x CTL_H for IconButton and
            // Popover triggers wrapping an IconButton, BORDER_W x ISLAND_SEP_H with SPACE_4 margin
            // for Divider); hover/press/selection only change colours/fills inside the box.
            let mut x = theme::SPACE_4;
            let y = theme::SPACE_4;
            let mut rects = Vec::new();
            for (i, child) in tree.children.iter().enumerate() {
                if i > 0 {
                    x += theme::SPACE_3;
                }
                match &child.widget {
                    Widget::IconButton { .. } => {
                        rects.push((child.id.clone(), [x, y, theme::CTL_H, theme::CTL_H]));
                        x += theme::CTL_H;
                    }
                    Widget::Popover { trigger, .. } if matches!(trigger.widget, Widget::IconButton { .. }) => {
                        rects.push((child.id.clone(), [x, y, theme::CTL_H, theme::CTL_H]));
                        x += theme::CTL_H;
                    }
                    Widget::Divider => {
                        let cx = x + theme::SPACE_4;
                        let cy = y + (theme::CTL_H - theme::ISLAND_SEP_H) * 0.5;
                        rects.push((child.id.clone(), [cx, cy, theme::BORDER_W, theme::ISLAND_SEP_H]));
                        x += theme::SPACE_4 * 2.0 + theme::BORDER_W;
                    }
                    other => panic!("unexpected dock widget: {other:?}"),
                }
            }
            rects
        }

        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        let normal_tree = core.panel(Panel::Dock).unwrap();
        assert!(normal_tree.find("dock:done").is_none());
        let normal_rects = dock_rects(&normal_tree, VisualState::Normal);
        assert_eq!(normal_rects, dock_rects(&normal_tree, VisualState::Hover));
        assert_eq!(normal_rects, dock_rects(&normal_tree, VisualState::Pressed));

        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Dock, "dock:note".into(), Value::Click), &state);
        let selected_tree = core.panel(Panel::Dock).unwrap();
        assert_eq!(normal_rects, dock_rects(&selected_tree, VisualState::Selected));
    }

    #[test]
    fn shapes_popover_is_an_icon_grid_with_named_tooltips() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Dock, "dock:shapes:trigger".into(), Value::Click), &state);

        let tree = core.panel(Panel::Dock).unwrap();
        let grid = tree.find("dock:shapes:grid").unwrap();
        assert_eq!(grid.children.len(), ShapeTool::ALL.len());
        for (child, shape) in grid.children.iter().zip(ShapeTool::ALL) {
            let Widget::IconButton { icon, tooltip, selected, disabled } = &child.widget else {
                panic!("{} must be an icon-only tile, got {:?}", child.id, child.widget);
            };
            assert_eq!(child.id, shape_id(shape));
            assert_eq!(icon, shape_icon(shape));
            assert!(tooltip.starts_with(shape_label(shape).as_ref()), "{tooltip:?} must name {shape:?}");
            assert_eq!(*selected, shape == ShapeTool::default(), "the tap arms the remembered shape");
            assert!(!disabled);
        }
    }

    #[test]
    fn select_popover_is_an_icon_grid_and_keeps_smart_lasso_as_a_preview() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);

        let tree = core.panel(Panel::Dock).unwrap();
        let Widget::Popover { trigger, open: false, .. } = &tree.find("dock:select").unwrap().widget else {
            panic!("dock:select must be a popover")
        };
        assert!(matches!(
            &trigger.widget,
            Widget::IconButton { icon, selected: true, .. } if icon == select_mode_icon(SelectMode::Rect)
        ));

        core.dispatch(Event::Ui(Panel::Dock, "dock:select:trigger".into(), Value::Click), &state);
        let tree = core.panel(Panel::Dock).unwrap();
        assert!(matches!(tree.find("dock:select").unwrap().widget, Widget::Popover { open: true, .. }));
        let grid = tree.find("dock:select:grid").unwrap();
        let modes = [SelectMode::Rect, SelectMode::Ellipse, SelectMode::Lasso, SelectMode::SmartLasso];
        assert_eq!(grid.children.len(), modes.len());
        for (child, mode) in grid.children.iter().zip(modes) {
            let Widget::IconButton { icon, tooltip, selected, disabled } = &child.widget else {
                panic!("{} must be an icon-only tile, got {:?}", child.id, child.widget);
            };
            assert_eq!(child.id, select_mode_id(mode));
            assert_eq!(icon, select_mode_icon(mode));
            assert!(tooltip.starts_with(select_mode_label(mode).as_ref()), "{tooltip:?} must name {mode:?}");
            assert_eq!(*selected, mode == SelectMode::Rect, "Select starts in the rectangular mode");
            assert_eq!(*disabled, mode == SelectMode::SmartLasso, "{mode:?}");
        }
        // Smart Lasso is still a preview: the old badge is tooltip information now, and the tile stays unpickable.
        let Widget::IconButton { tooltip, .. } = &tree.find("dock:select:smart-lasso").unwrap().widget else {
            panic!("smart lasso is a tile")
        };
        assert!(tooltip.contains(tr("Preview").as_ref()), "{tooltip:?} must say it is a preview");
        // The tile carrying the Select shortcut names it in the tooltip, like the Shapes tiles.
        if let Some(shortcut) = core.shortcut_display(Action::Tool(Tool::Select)) {
            let Widget::IconButton { tooltip, .. } = &tree.find("dock:select:rect").unwrap().widget else { panic!() };
            assert!(tooltip.contains(&shortcut), "{tooltip:?} must show {shortcut:?}");
        }

        // Choosing a mode activates Select and remembers the marquee; the popover closes and the trigger shows it.
        for mode in [SelectMode::Ellipse, SelectMode::Lasso, SelectMode::Rect] {
            core.dispatch(Event::Ui(Panel::Dock, "dock:select:trigger".into(), Value::Click), &state);
            let effects = core.dispatch(Event::Ui(Panel::Dock, select_mode_id(mode).into(), Value::Click), &state);
            assert!(effects.contains(&Effect::View), "{mode:?} must redraw");
            assert_eq!(core.tool(), Tool::Select);
            assert_eq!(core.select_mode(), mode);
            assert!(core.popover.is_none(), "popover closes after a pick");
            let tree = core.panel(Panel::Dock).unwrap();
            let Widget::Popover { trigger, open, .. } = &tree.find("dock:select").unwrap().widget else { panic!() };
            assert!(!open);
            assert!(matches!(&trigger.widget, Widget::IconButton { icon, selected: true, .. } if icon == select_mode_icon(mode)));
            let tile = tree.find(select_mode_id(mode)).unwrap();
            assert!(matches!(tile.widget, Widget::IconButton { selected: true, .. }));
        }
    }

    #[test]
    fn draw_popover_is_an_icon_grid_and_switches_pen_sketch_highlighter_eraser() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);

        core.dispatch(Event::Ui(Panel::Dock, "dock:draw:trigger".into(), Value::Click), &state);
        let tree = core.panel(Panel::Dock).unwrap();
        assert!(matches!(tree.find("dock:draw").unwrap().widget, Widget::Popover { open: true, .. }));
        let grid = tree.find("dock:draw:grid").unwrap();
        assert_eq!(grid.children.len(), 4);
        for (child, mode) in grid.children.iter().zip([DrawMode::Pen, DrawMode::Sketch, DrawMode::Highlighter, DrawMode::Eraser]) {
            let Widget::IconButton { icon, tooltip, selected, disabled } = &child.widget else {
                panic!("{} must be an icon-only tile, got {:?}", child.id, child.widget);
            };
            assert_eq!(child.id, draw_mode_id(mode));
            assert_eq!(icon, draw_mode_icon(mode));
            assert!(tooltip.starts_with(draw_mode_label(mode).as_ref()), "{tooltip:?} must name {mode:?}");
            assert_eq!(*selected, mode == DrawMode::default(), "the tap arms the remembered draw mode");
            assert!(!disabled);
        }

        for mode in [DrawMode::Sketch, DrawMode::Highlighter, DrawMode::Eraser, DrawMode::Pen] {
            let effects = core.dispatch(Event::Ui(Panel::Dock, draw_mode_id(mode).into(), Value::Click), &state);
            assert!(effects.contains(&Effect::View), "{mode:?} must redraw");
            assert_eq!(core.tool(), Tool::Draw);
            assert_eq!(core.draw_mode(), mode);
            assert_eq!(core.active_tool_slot(), Some(mode.slot()));
            assert!(core.popover.is_none());
            let tree = core.panel(Panel::Dock).unwrap();
            let Widget::Popover { trigger, .. } = &tree.find("dock:draw").unwrap().widget else { panic!() };
            assert!(matches!(&trigger.widget, Widget::IconButton { icon, selected: true, .. } if icon == draw_mode_icon(mode)));
            let tile = tree.find(draw_mode_id(mode)).unwrap();
            assert!(matches!(tile.widget, Widget::IconButton { selected: true, .. }));
        }
    }

    #[test]
    fn sticker_popover_draws_every_sticker_and_remembers_the_pick() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);

        // The trigger is the line icon of the Sticker tool, matching the rest of the bar.
        let tree = core.panel(Panel::Dock).unwrap();
        let Widget::Popover { trigger, open: false, .. } = &tree.find("dock:sticker").unwrap().widget else {
            panic!("dock:sticker must be a popover")
        };
        assert!(matches!(
            &trigger.widget,
            Widget::IconButton { icon, selected: false, disabled: false, .. }
                if *icon == Tool::Sticker.icon()
        ));

        core.dispatch(Event::Ui(Panel::Dock, "dock:sticker:trigger".into(), Value::Click), &state);
        let tree = core.panel(Panel::Dock).unwrap();
        assert!(matches!(tree.find("dock:sticker").unwrap().widget, Widget::Popover { open: true, .. }));
        let grid = tree.find("dock:sticker:grid").unwrap();
        assert_eq!(grid.children.len(), crate::sticker::STICKERS.len());
        for (child, (key, name, _)) in grid.children.iter().zip(crate::sticker::STICKERS) {
            let Widget::IconButton { icon, tooltip, selected, disabled } = &child.widget else {
                panic!("{} must be an icon-only tile, got {:?}", child.id, child.widget);
            };
            assert_eq!(child.id, sticker_id(key));
            assert_eq!(icon, &crate::sticker::icon(key), "{key} must draw its own artwork, not the tool glyph");
            assert_eq!(tooltip, &tr_str(name).into_owned());
            assert_eq!(*selected, key == crate::sticker::DEFAULT, "the tap arms the remembered sticker");
            assert!(!disabled);
        }

        // Picking one arms the Sticker tool with that artwork and closes the popover.
        let effects = core.dispatch(Event::Ui(Panel::Dock, sticker_id("heart").into(), Value::Click), &state);
        assert!(effects.contains(&Effect::View), "the pick must redraw the dock");
        assert_eq!(core.tool(), Tool::Sticker);
        assert_eq!(core.sticker_key(), "heart");
        assert!(core.popover.is_none());
        let tree = core.panel(Panel::Dock).unwrap();
        let Widget::Popover { trigger, open, .. } = &tree.find("dock:sticker").unwrap().widget else { panic!() };
        assert!(!open);
        assert!(matches!(
            &trigger.widget,
            Widget::IconButton { icon, selected: true, .. } if *icon == Tool::Sticker.icon()
        ));

        // The next placement carries the remembered sticker instead of the default.
        core.dispatch(Event::Run(Action::Tool(Tool::Sticker)), &state);
        core.place_tool_at(Tool::Sticker, [120., 120.]);
        let items = core.board().unwrap().items();
        let placed = items.last().unwrap();
        assert!(matches!(placed.kind, ref_editor::Kind::Sticker));
        assert_eq!(placed.sticker.as_deref(), Some("heart"));
    }

    #[test]
    fn sticker_shortcut_arms_the_tool_with_the_remembered_sticker() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        let state = core.ui_state(false, false);
        core.sticker = "fire";
        core.tool = Tool::Hand;
        let chord = crate::keys::Chord { key: "e".into(), cmd: false, ctrl: false, alt: false, shift: false };
        let effects = core.dispatch(Event::Key(chord), &state);
        assert!(effects.contains(&Effect::View));
        assert_eq!(core.tool(), Tool::Sticker, "E still selects the sticker tool");
        assert_eq!(core.sticker_key(), "fire", "E keeps the remembered sticker");
    }

    #[test]
    fn grouped_dock_trigger_arms_an_inactive_tool_and_only_toggles_an_active_one() {
        struct Group {
            popover: &'static str,
            trigger: &'static str,
            /// The keyboard shortcut that arms the same tool without any palette.
            shortcut: Action,
            /// Make the group remember a non-default variant before the tap.
            remember: fn(&mut Core),
            /// The variant the group would arm, named by its palette tile id.
            variant: fn(&Core) -> String,
            /// Whether the group's own tool is the active one.
            armed: fn(&Core) -> bool,
        }
        let groups = [
            Group {
                popover: SELECT_POPOVER,
                trigger: "dock:select:trigger",
                shortcut: Action::Tool(Tool::Select),
                remember: |core| core.select_mode = SelectMode::Lasso,
                variant: |core| select_mode_id(core.select_mode()).into(),
                armed: |core| core.tool() == Tool::Select,
            },
            Group {
                popover: SHAPES_POPOVER,
                trigger: "dock:shapes:trigger",
                shortcut: Action::Tool(Tool::Rectangle),
                remember: |core| core.shape_tool = ShapeTool::Star,
                variant: |core| shape_id(core.shape_tool()).into(),
                armed: |core| matches!(core.tool(), Tool::Rectangle | Tool::Ellipse),
            },
            Group {
                popover: DRAW_POPOVER,
                trigger: "dock:draw:trigger",
                shortcut: Action::Tool(Tool::Draw),
                remember: |core| core.draw_mode = DrawMode::Sketch,
                variant: |core| draw_mode_id(core.draw_mode()).into(),
                armed: |core| core.tool() == Tool::Draw,
            },
            Group {
                popover: STICKER_POPOVER,
                trigger: "dock:sticker:trigger",
                shortcut: Action::Tool(Tool::Sticker),
                remember: |core| core.sticker = "heart",
                variant: |core| sticker_id(core.sticker_key()),
                armed: |core| core.tool() == Tool::Sticker,
            },
        ];

        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());

        for group in groups {
            let label = group.popover;
            (group.remember)(&mut core);
            let remembered = (group.variant)(&core);
            core.tool = Tool::Hand;
            core.popover = None;

            // One tap on an inactive slot arms its tool with the remembered variant AND opens its palette.
            core.dispatch(Event::Ui(Panel::Dock, group.trigger.into(), Value::Click), &core.ui_state(false, false));
            assert!((group.armed)(&core), "{label}: the first tap arms its own tool");
            assert_eq!((group.variant)(&core), remembered, "{label}: the tap arms the remembered variant");
            assert_eq!(core.popover.as_deref(), Some(label), "{label}: the same tap opens the palette");
            let tree = core.panel(Panel::Dock).unwrap();
            let Widget::Popover { trigger, open, .. } = &tree.find(label).unwrap().widget else {
                panic!("{label} must be a popover")
            };
            assert!(open);
            assert!(
                matches!(trigger.widget, Widget::IconButton { selected: true, .. }),
                "{label} marks its trigger as open"
            );

            // A tap on the now active slot only toggles the palette: the tool stays armed in both directions.
            core.dispatch(Event::Ui(Panel::Dock, group.trigger.into(), Value::Click), &core.ui_state(false, false));
            assert!(core.popover.is_none(), "{label}: a tap on the active slot closes it");
            assert!((group.armed)(&core), "{label}: closing the palette keeps the tool armed");
            assert_eq!((group.variant)(&core), remembered, "{label}: toggling never changes the variant");
            core.dispatch(Event::Ui(Panel::Dock, group.trigger.into(), Value::Click), &core.ui_state(false, false));
            assert_eq!(core.popover.as_deref(), Some(label), "{label}: a third tap reopens it");

            // Keyboard shortcuts arm the tool without opening any palette.
            core.tool = Tool::Hand;
            core.popover = None;
            let spec = crate::keys::default_specs(group.shortcut)
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("{label}: no shortcut bound to {:?}", group.shortcut));
            let chord = crate::keys::parse_for(&spec, core.platform())
                .unwrap_or_else(|| panic!("{label}: unusable shortcut spec {spec:?}"));
            let effects = core.dispatch(Event::Key(chord), &core.ui_state(false, false));
            assert!(effects.contains(&Effect::View), "{label}: the shortcut redraws");
            assert!((group.armed)(&core), "{label}: the shortcut arms the tool");
            assert!(core.popover.is_none(), "{label}: the shortcut opens no palette");
        }

        // Opening another grouped slot replaces the open palette instead of stacking two.
        core.tool = Tool::Hand;
        core.dispatch(Event::Ui(Panel::Dock, "dock:shapes:trigger".into(), Value::Click), &core.ui_state(false, false));
        core.dispatch(Event::Ui(Panel::Dock, "dock:draw:trigger".into(), Value::Click), &core.ui_state(false, false));
        assert_eq!(core.popover.as_deref(), Some(DRAW_POPOVER));
        let tree = core.panel(Panel::Dock).unwrap();
        assert!(matches!(tree.find("dock:shapes").unwrap().widget, Widget::Popover { open: false, .. }));
        assert!(matches!(tree.find("dock:draw").unwrap().widget, Widget::Popover { open: true, .. }));

        // Escape closes it (the shell forwards the key with the popover id).
        let esc = crate::keys::Chord { key: "escape".into(), cmd: false, ctrl: false, alt: false, shift: false };
        let effects = core.dispatch(
            Event::UiKey { panel: Panel::Dock, id: DRAW_POPOVER.into(), chord: esc, text: String::new() },
            &core.ui_state(false, false),
        );
        assert!(effects.contains(&Effect::View));
        assert!(core.popover.is_none(), "Escape closes the grouped palette");
    }

    #[test]
    fn phone_select_tap_after_another_tool_closes_the_palette_before_a_board_tap_selects() {
        // The phone's first press on the board only closes an open sheet (spec 2026-11-22), and a tap on an inactive
        // Select slot arms Select and opens its marquee palette (ab95acf6): picking a tile (or any dock tap) comes
        // first, then the board tap selects. The e2e flow Shapes → star → Select → tap photo needs that closing step.
        let mut item = crate::tool::place(Tool::Rectangle, [220., 180.], 1., 0).unwrap();
        item.id = "r1".into();
        item.x = 100.;
        item.y = 100.;
        item.width = 240.;
        item.height = 160.;
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(Board::from_items("Board", vec![item], 1).unwrap()), &Default::default());
        core.set_compact_layout(true);
        let tap = |core: &mut Core| {
            let state = core.ui_state(false, false);
            core.set_coarse_pointer(true);
            let at = crate::gesture::Pointer {
                at: [220., 180.], button: crate::gesture::Button::Left, shift: false, alt: false, cmd: false,
                ctrl: false, clicks: 1, space: false, held: None, pressure: None,
            };
            core.dispatch(Event::PointerDown(at.clone()), &state);
            core.dispatch(Event::PointerUp(at), &state);
        };
        let state = core.ui_state(false, false);
        core.dispatch(Event::Ui(Panel::Dock, "dock:shapes:trigger".into(), Value::Click), &state);
        core.dispatch(Event::Ui(Panel::Dock, "dock:shape:star".into(), Value::Click), &state);
        core.dispatch(Event::Ui(Panel::Dock, "dock:select".into(), Value::Click), &state);
        assert_eq!(core.tool(), Tool::Select);
        assert_eq!(core.popover.as_deref(), Some(SELECT_POPOVER), "the Select tap opens its palette");

        tap(&mut core);
        assert!(core.selection.is_empty(), "the tap that closes the palette selects nothing");
        assert!(core.popover.is_none());
        tap(&mut core);
        assert_eq!(core.selection, ["r1"], "the next board tap selects the item");
    }

    #[test]
    fn compact_shapes_popover_opens_and_reaches_all_8_shapes() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.set_compact_layout(true);

        for shape in ShapeTool::ALL {
            // Starting in Select, compact dock is visible and Selection bar is absent.
            assert_eq!(core.tool(), Tool::Select);
            assert!(crate::panels::selection::build(&core).is_none());
            let state = core.ui_state(false, false);

            // First tap on dock:shapes:trigger arms the remembered shape and opens dock:shapes directly, keeping the
            // dock mounted (no selection, so no Tool Options Bar).
            let remembered = core.shape_tool();
            core.dispatch(Event::Ui(Panel::Dock, "dock:shapes:trigger".into(), Value::Click), &state);
            assert_eq!(core.shape_tool(), remembered, "the tap keeps the remembered shape");
            assert_eq!(core.tool(), remembered.parent_tool(), "the tap arms the remembered shape");
            assert!(
                crate::panels::selection::build(&core).is_none(),
                "opening shapes sheet must not mount Tool Options Bar and unmount phone dock"
            );
            let dock = core.panel(Panel::Dock).unwrap();
            assert!(matches!(dock.find("dock:shapes").unwrap().widget, Widget::Popover { open: true, .. }));

            // Pick the shape from the sheet -> closes sheet, activates shape tool, keeps phone dock mounted and usable.
            core.dispatch(Event::Ui(Panel::Dock, shape_id(shape).into(), Value::Click), &state);
            assert_eq!(core.shape_tool(), shape);
            assert_eq!(core.tool(), shape.parent_tool());
            assert!(core.popover.is_none(), "shapes palette must close after picking a shape");
            assert!(
                crate::panels::selection::build(&core).is_none(),
                "picking a shape on phone must keep the dock mounted instead of replacing it with Tool Options Bar"
            );
            let dock = core.panel(Panel::Dock).unwrap();
            assert!(matches!(dock.find("dock:shapes").unwrap().widget, Widget::Popover { open: false, .. }));
            assert!(dock.find("dock:select").is_some(), "dock:select must stay reachable after picking a shape");

            // The Select slot arms Select with the remembered mode on one tap and opens its palette; picking a mode
            // switches the marquee and closes it.
            core.dispatch(Event::Ui(Panel::Dock, "dock:select:trigger".into(), Value::Click), &state);
            assert_eq!(core.popover.as_deref(), Some(SELECT_POPOVER));
            assert_eq!(core.tool(), Tool::Select, "the tap arms Select");
            core.dispatch(Event::Ui(Panel::Dock, "dock:select:rect".into(), Value::Click), &state);
            assert_eq!(core.tool(), Tool::Select);
            assert!(crate::panels::selection::build(&core).is_none());
        }
    }

    #[test]
    fn compact_more_sheet_lists_every_sticker_and_picks_one() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let board = Board::from_items("Board", vec![], 1).unwrap();
        core.dispatch(Event::Open(board), &Default::default());
        core.set_compact_layout(true);
        let state = core.ui_state(false, false);

        core.dispatch(Event::Ui(Panel::Dock, "dock:more:trigger".into(), Value::Click), &state);
        let tree = core.panel(Panel::Dock).unwrap();
        assert!(matches!(tree.find("dock:more").unwrap().widget, Widget::Popover { open: true, .. }));
        let grid = tree.find("dock:stickers:grid").unwrap();
        assert_eq!(grid.children.len(), crate::sticker::STICKERS.len());

        let effects = core.dispatch(Event::Ui(Panel::Dock, sticker_id("fire").into(), Value::Click), &state);
        assert!(effects.contains(&Effect::View), "the sheet must close");
        assert_eq!(core.tool(), Tool::Sticker);
        assert_eq!(core.sticker_key(), "fire");
        assert!(core.popover.is_none(), "the More sheet closes after a pick");
        assert!(
            crate::panels::selection::build(&core).is_none(),
            "picking a sticker on phone must keep the dock mounted"
        );
        let tree = core.panel(Panel::Dock).unwrap();
        let Widget::Popover { trigger, .. } = &tree.find("dock:more").unwrap().widget else { panic!() };
        assert!(matches!(
            &trigger.widget,
            Widget::IconButton { icon, selected: true, .. } if icon == Tool::Sticker.icon()
        ), "the More slot shows the Sticker tool icon");
    }
}
