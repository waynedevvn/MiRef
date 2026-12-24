//! Item style and content edits shared by the board and its shells.
use crate::text;
use ref_editor::{Cell, ImageAdjust, Kind, LineEnd, Node, ShapeKind, StrokeStyle, TextFormat, TextPara, TextRun};

/// Replace a draft stroke's geometry with the result of Sketch recognition, keeping its style.
pub(crate) fn apply_recognized_shape(item: &mut Node, shape: crate::sketch::RecognizedShape) {
    use crate::sketch::RecognizedShape::*;
    let (kind, shape_kind, bounds) = match shape {
        Line(start, end) | Arrow(start, end) => {
            let bounds = crate::select::contour_bounds(&[start, end]).expect("two endpoints");
            let [x, y, _, _] = bounds;
            item.points = vec![[start[0] - x, start[1] - y], [end[0] - x, end[1] - y]];
            if matches!(shape, Arrow(..)) {
                item.start_head = None;
                item.end_head = Some(LineEnd::Arrow);
            }
            (Kind::Path, None, bounds)
        }
        Rectangle(bounds) => (Kind::Rectangle, Some(ShapeKind::Rectangle), bounds),
        Ellipse(bounds) => (Kind::Ellipse, Some(ShapeKind::Ellipse), bounds),
        Polygon { bounds, sides } => {
            item.shape_points = Some(sides);
            (Kind::Rectangle, Some(ShapeKind::Polygon), bounds)
        }
        Star { bounds, points, ratio } => {
            item.shape_points = Some(points);
            item.shape_ratio = Some(ratio.clamp(0.1, 0.9));
            (Kind::Rectangle, Some(ShapeKind::Star), bounds)
        }
    };
    item.kind = kind;
    item.shape = shape_kind;
    item.name = format!("{kind:?}");
    if kind != Kind::Path {
        item.points.clear();
        item.start_head = None;
        item.end_head = None;
    }
    let [x, y, width, height] = bounds;
    (item.x, item.y) = (x, y);
    (item.width, item.height) = (width.max(1.0), height.max(1.0));
}

/// Arrow-end presets shared by the line popover and tool defaults.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArrowPreset {
    /// No arrowheads at either end.
    None,
    /// Arrowhead at the start endpoint only.
    Start,
    /// Arrowhead at the end endpoint only.
    End,
    /// Arrowheads at both endpoints.
    Both,
}

impl ArrowPreset {
    /// Resolve this preset to `(start_head, end_head)`.
    pub const fn heads(self) -> (LineEnd, LineEnd) {
        match self {
            Self::None => (LineEnd::None, LineEnd::None),
            Self::Start => (LineEnd::Arrow, LineEnd::None),
            Self::End => (LineEnd::None, LineEnd::Arrow),
            Self::Both => (LineEnd::Arrow, LineEnd::Arrow),
        }
    }

    /// Match a `(start_head, end_head)` pair back to one of the four arrow presets.
    pub const fn from_heads(start: LineEnd, end: LineEnd) -> Option<Self> {
        match (start, end) {
            (LineEnd::None, LineEnd::None) => Some(Self::None),
            (LineEnd::Arrow, LineEnd::None) => Some(Self::Start),
            (LineEnd::None, LineEnd::Arrow) => Some(Self::End),
            (LineEnd::Arrow, LineEnd::Arrow) => Some(Self::Both),
            _ => None,
        }
    }

    /// Stable identifier (`"none"`, `"start"`, `"end"`, `"both"`).
    pub const fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Start => "start",
            Self::End => "end",
            Self::Both => "both",
        }
    }

    /// Parse `"none"`, `"start"`, `"end"`, or `"both"`.
    pub fn from_key(raw: &str) -> Option<Self> {
        match raw {
            "none" => Some(Self::None),
            "start" => Some(Self::Start),
            "end" => Some(Self::End),
            "both" => Some(Self::Both),
            _ => None,
        }
    }
}

/// Normalize `"none"` or `"transparent"` (case-insensitive) to `"transparent"`.
pub(crate) fn normalize_clearable_color(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("transparent") {
        "transparent".into()
    } else {
        raw.to_owned()
    }
}

/// The target of a colour edit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorTarget {
    /// Text ink colour.
    TextColor,
    /// Text box fill.
    BoxFill,
    /// Shape fill.
    ShapeFill,
    /// Swatch fill.
    SwatchFill,
    /// Table background fill.
    TableFill,
    /// Shape stroke colour.
    StrokeColor,
}

impl ColorTarget {
    /// Return the toolbar label for this target.
    pub fn label(self) -> &'static str {
        use crate::i18n::tr_key;
        match self {
            Self::TextColor => tr_key("Text colour"),
            Self::BoxFill => tr_key("Box fill"),
            Self::ShapeFill => tr_key("Shape fill"),
            Self::SwatchFill => tr_key("Swatch colour"),
            Self::TableFill => tr_key("Table fill"),
            Self::StrokeColor => tr_key("Stroke colour"),
        }
    }

    /// Return whether this target accepts a transparent value.
    pub fn clearable(self) -> bool {
        matches!(self, Self::TextColor | Self::BoxFill | Self::ShapeFill)
    }
}

/// A single toolbar or item property change.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// Set the primary font size.
    FontSize(f64),
    /// Set text colour.
    TextColor(String),
    /// Set box fill.
    BoxFill(String),
    /// Set paragraph alignment.
    Align(u8),
    /// Toggle bullet prefixes.
    Bullets,
    /// Toggle numbered list prefixes (`"1. "`, `"2. "`, ...).
    Numbered,
    /// Toggle checklist prefixes (`"☐ "` / `"☑ "`).
    Checklist,
    /// Switch between comfortable (`false`) and compact (`true`) note padding.
    Compact(bool),
    /// Switch between auto-sized (`true`) and manual-wrap (`false`) note bounds.
    AutoSize(bool),
    /// Set paragraph line-height factor (`0.0` = natural, otherwise `0.5..=4.0`).
    LineHeight(f64),
    /// Set paragraph top and/or bottom spacing (`0.0..=512.0`).
    ParaSpacing { top: Option<f64>, bottom: Option<f64> },
    /// Adjust paragraph indentation by `delta` (clamped `0.0..=400.0`) over `para_range` (or all paragraphs).
    Indent { delta: f64, para_range: Option<(usize, usize)> },
    /// Set a text run bold state.
    Bold(bool),
    /// Set a text run italic state.
    Italic(bool),
    /// Set a text run underline state.
    Underline(bool),
    /// Set a text run strike state.
    Strike(bool),
    /// Set text run highlight.
    Highlight(Option<String>),
    /// Reset text formatting to the base run.
    ResetStyle,
    /// Set PureRef note style (`false` = Comfortable, `true` = Compact).
    NoteStyle(bool),
    /// Change a selected colour target.
    Color(ColorTarget, String),
    /// Recompute table dimensions.
    SyncTableSize,
    /// Set the item name.
    Name(String),
    /// Set or clear the item's source link (`Node::url`); a note uses it for "insert link".
    Link(Option<String>),
    /// Set whether an item is free ratio.
    FreeRatio(bool),
    /// Set grayscale state.
    Grayscale(bool),
    /// Set table header row state.
    HeaderRow(bool),
    /// Set table header column state.
    HeaderCol(bool),
    /// Set table footer row state.
    FooterRow(bool),
    /// Set or clear the table's alternating colour style.
    TableStyle(Option<ref_editor::TableStyle>),
    /// Append a row to a table and sync its dimensions.
    AddRow,
    /// Remove the last row from a table when more than one row exists.
    RemoveRow,
    /// Append a column to a table and sync its dimensions.
    AddCol,
    /// Remove the last column from a table when more than one column exists.
    RemoveCol,
    /// Set lock state.
    Locked(bool),
    /// Set stroke width in item units (`0.0..=4096.0`; the line menu's presets are multiplied by
    /// `tool::spawn_scale(zoom)` before they get here, so a stroke drawn far out can be wide).
    StrokeWidth(f64),
    /// Set outline stroke pattern (`Solid`, `Dashed`, `Dotted`, `Sketchy`).
    StrokeStyle(StrokeStyle),
    /// Set explicit `(start_head, end_head)` decorations on head-capable paths/connectors.
    LineHeads(LineEnd, LineEnd),
    /// Set arrow-end preset (`None`, `Start`, `End`, `Both`) on head-capable paths/connectors.
    ArrowPreset(ArrowPreset),
    /// Toggle drop shadow on shapes, paths, and other shadow-capable items.
    Shadow(bool),
    /// Set rounded-rectangle corner radius in item units (`0.0..=2048.0`).
    CornerRadius(f64),
    /// Set star or polygon vertex count (`3..=24`).
    ShapePoints(u8),
    /// Set star inner/outer radius ratio (`0.1..=0.9`).
    ShapeRatio(f64),
    /// Set text font family across runs.
    FontFamily(String),
    /// Set or clear the non-destructive colour adjustments of an image (`None` resets every slider).
    ImageAdjust(Option<ImageAdjust>),
}

/// Whether `edit` applies to `item`'s kind and resolved shape (used for multi-selection batch edits).
pub fn is_compatible(item: &Node, edit: &Edit) -> bool {
    match edit {
        Edit::StrokeWidth(_) => matches!(
            item.kind,
            Kind::Rectangle
                | Kind::Ellipse
                | Kind::Path
                | Kind::Connector
                | Kind::Frame
                | Kind::Page
                | Kind::Note
                | Kind::Text
                | Kind::Table
        ),
        Edit::StrokeStyle(_) => matches!(
            item.kind,
            Kind::Rectangle | Kind::Ellipse | Kind::Path | Kind::Connector | Kind::Frame | Kind::Page
        ),
        Edit::LineHeads(_, _) | Edit::ArrowPreset(_) => item.has_heads(),
        Edit::Shadow(_) => matches!(
            item.kind,
            Kind::Rectangle
                | Kind::Ellipse
                | Kind::Path
                | Kind::Connector
                | Kind::Note
                | Kind::Image
                | Kind::Gif
                | Kind::Video
                | Kind::Frame
                | Kind::Page
                | Kind::Swatch
                | Kind::Table
        ),
        Edit::CornerRadius(_) => {
            matches!(item.kind, Kind::Rectangle | Kind::Ellipse)
                && crate::markup::resolved_shape(item) == ShapeKind::RoundedRect
        }
        Edit::ShapePoints(_) => {
            matches!(item.kind, Kind::Rectangle | Kind::Ellipse)
                && matches!(crate::markup::resolved_shape(item), ShapeKind::Star | ShapeKind::Polygon)
        }
        Edit::ShapeRatio(_) => {
            matches!(item.kind, Kind::Rectangle | Kind::Ellipse) && crate::markup::resolved_shape(item) == ShapeKind::Star
        }
        Edit::Color(ColorTarget::ShapeFill, _) => {
            matches!(item.kind, Kind::Rectangle | Kind::Ellipse | Kind::Chip | Kind::Frame | Kind::Page)
        }
        Edit::Color(ColorTarget::StrokeColor, _) => matches!(
            item.kind,
            Kind::Rectangle
                | Kind::Ellipse
                | Kind::Path
                | Kind::Connector
                | Kind::Frame
                | Kind::Page
                | Kind::Note
                | Kind::Text
                | Kind::Table
        ),
        Edit::Color(ColorTarget::BoxFill, _) | Edit::BoxFill(_) => {
            matches!(item.kind, Kind::Text | Kind::Note)
        }
        Edit::Color(ColorTarget::SwatchFill, _) => item.kind == Kind::Swatch,
        Edit::Color(ColorTarget::TableFill, _)
        | Edit::HeaderRow(_)
        | Edit::HeaderCol(_)
        | Edit::FooterRow(_)
        | Edit::TableStyle(_)
        | Edit::AddRow
        | Edit::RemoveRow
        | Edit::AddCol
        | Edit::RemoveCol
        | Edit::SyncTableSize => item.kind == Kind::Table,
        Edit::Color(ColorTarget::TextColor, _)
        | Edit::TextColor(_)
        | Edit::FontSize(_)
        | Edit::FontFamily(_)
        | Edit::Align(_)
        | Edit::Bullets
        | Edit::Numbered
        | Edit::Checklist
        | Edit::Bold(_)
        | Edit::Italic(_)
        | Edit::Underline(_)
        | Edit::Strike(_)
        | Edit::Highlight(_)
        | Edit::ResetStyle => matches!(
            item.kind,
            Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse | Kind::Chip | Kind::Table
        ),
        Edit::Compact(_) | Edit::AutoSize(_) => matches!(item.kind, Kind::Text | Kind::Note),
        Edit::LineHeight(_) | Edit::ParaSpacing { .. } | Edit::Indent { .. } => {
            matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse)
        }
        Edit::Name(_) | Edit::Link(_) | Edit::FreeRatio(_) | Edit::Grayscale(_) | Edit::Locked(_) => true,
        Edit::ImageAdjust(_) => matches!(item.kind, Kind::Image | Kind::Gif | Kind::Video),
        Edit::NoteStyle(_) => matches!(item.kind, Kind::Note | Kind::Text),
    }
}

/// Apply an edit and refit text items after the change.
pub fn apply(item: &mut Node, edit: &Edit) {
    match edit {
        Edit::FontSize(size) => {
            set_font_size(item, *size);
            if item.kind == Kind::Table {
                sync_table_size(item);
            }
        }
        Edit::TextColor(color) => set_text_color(item, color.clone()),
        Edit::BoxFill(fill) => set_box_fill(item, fill.clone()),
        Edit::Align(align) => set_align(item, *align),
        Edit::Bullets => toggle_bullets(item),
        Edit::Numbered => toggle_numbered(item),
        Edit::Checklist => toggle_checklist(item),
        Edit::Compact(compact) => set_compact(item, *compact),
        Edit::AutoSize(auto) => set_auto_size(item, *auto),
        Edit::LineHeight(line_height) => set_line_height(item, *line_height),
        Edit::ParaSpacing { top, bottom } => set_para_spacing(item, *top, *bottom),
        Edit::Indent { delta, para_range } => adjust_indent(item, *delta, *para_range),
        Edit::Bold(value) => map_runs(item, |run| {
            run.bold = *value;
            run.weight = if *value { 700 } else { 400 };
        }),
        Edit::Italic(value) => map_runs(item, |run| run.italic = *value),
        Edit::Underline(value) => map_runs(item, |run| run.underline = *value),
        Edit::Strike(value) => map_runs(item, |run| run.strike = *value),
        Edit::Highlight(value) => map_runs(item, |run| run.highlight = value.clone()),
        Edit::ResetStyle => {
            let pad = if matches!(item.kind, Kind::Note | Kind::Text) {
                text::style_padding(item.compact)
            } else {
                [12., 12.]
            };
            let paras = if matches!(item.kind, Kind::Note | Kind::Text) && !item.compact {
                vec![TextPara { align: 1, top: 0., bottom: 0., indent: 0., line_height: 0. }]
            } else {
                Vec::new()
            };
            item.text_format = Some(TextFormat {
                runs: vec![text::base_run(item)],
                paras,
                padding: pad,
            });
        }
        Edit::NoteStyle(compact) => set_compact(item, *compact),
        Edit::Color(target, color) => apply_color_target(item, *target, color.clone()),
        Edit::SyncTableSize => sync_table_size(item),
        Edit::Name(name) => {
            if item.kind == Kind::Swatch && item.name.trim().is_empty() != name.trim().is_empty() {
                // Preserve the old two-line band's proportions and the user's resized width.
                // The compact foot has just enough room for the centred hex line.
                let foot = 23.9 * item.font_size / 9.5;
                let band_ratio = crate::theme::CANVAS_SWATCH_BAND;
                item.height = if name.trim().is_empty() {
                    item.height * band_ratio + foot
                } else {
                    (item.height - foot).max(0.) / band_ratio
                }.clamp(1., 1e8);
            }
            item.name = name.clone();
            if item.kind == Kind::Table {
                sync_table_size(item);
            }
        }
        Edit::Link(url) => item.url = url.clone(),
        Edit::FreeRatio(value) => item.free_ratio = *value,
        Edit::Grayscale(value) => item.grayscale = *value,
        Edit::HeaderRow(value) => {
            if let Some(table) = &mut item.table {
                table.header_row = *value;
                sync_table_size(item);
            }
        }
        Edit::HeaderCol(value) => {
            if let Some(table) = &mut item.table {
                table.header_col = *value;
                sync_table_size(item);
            }
        }
        Edit::FooterRow(value) => {
            if item.table.is_some() {
                let mut style = crate::table_style::effective_style(item);
                style.footer_row = *value;
                item.table_style = Some(style);
            }
        }
        Edit::TableStyle(style) => {
            if item.table.is_some() {
                match style {
                    Some(st) => crate::table_style::apply_style(item, st.clone()),
                    None => {
                        item.table_style = None;
                        item.fill = crate::table_style::DEFAULT_BAND1.into();
                        item.stroke = crate::table_style::DEFAULT_BORDER.into();
                    }
                }
            }
        }
        Edit::AddRow => {
            if let Some(table) = &mut item.table {
                let height = table.heights.last().copied().unwrap_or(48.);
                table.heights.push(height);
                table.rows.push(vec![Cell { text: String::new(), fill: None }; table.columns.len()]);
                sync_table_size(item);
            }
        }
        Edit::RemoveRow => {
            if let Some(table) = &mut item.table && table.rows.len() > 1 {
                table.rows.pop();
                table.heights.pop();
                sync_table_size(item);
            }
        }
        Edit::AddCol => {
            if let Some(table) = &mut item.table {
                let width = table.columns.last().copied().unwrap_or(180.);
                table.columns.push(width);
                for row in &mut table.rows {
                    row.push(Cell { text: String::new(), fill: None });
                }
                sync_table_size(item);
            }
        }
        Edit::RemoveCol => {
            if let Some(table) = &mut item.table && table.columns.len() > 1 {
                table.columns.pop();
                for row in &mut table.rows {
                    row.pop();
                }
                sync_table_size(item);
            }
        }
        Edit::Locked(value) => item.locked = *value,
        Edit::StrokeWidth(width) => {
            if is_compatible(item, edit) && width.is_finite() {
                item.stroke_width = width.clamp(0.0, 4096.0);
            }
        }
        Edit::StrokeStyle(style) => {
            if is_compatible(item, edit) {
                item.stroke_style = *style;
                if *style != StrokeStyle::Solid && item.ink.take().is_some() {
                    item.pressures = None;
                }
            }
        }
        Edit::LineHeads(start, end) => {
            if item.has_heads() {
                item.start_head = Some(*start);
                item.end_head = Some(*end);
            }
        }
        Edit::ArrowPreset(preset) => {
            if item.has_heads() {
                let (start, end) = preset.heads();
                item.start_head = Some(start);
                item.end_head = Some(end);
            }
        }
        Edit::Shadow(value) => {
            if is_compatible(item, edit) {
                item.shadow = *value;
            }
        }
        Edit::CornerRadius(radius) => {
            if is_compatible(item, edit) && radius.is_finite() {
                item.corner_radius = Some(radius.clamp(0.0, 2048.0));
            }
        }
        Edit::ShapePoints(points) => {
            if is_compatible(item, edit) {
                item.shape_points = Some((*points).clamp(3, 24));
            }
        }
        Edit::ShapeRatio(ratio) => {
            if is_compatible(item, edit) && ratio.is_finite() {
                item.shape_ratio = Some(ratio.clamp(0.1, 0.9));
            }
        }
        Edit::FontFamily(family) => {
            if is_compatible(item, edit) {
                let font = if family.trim().is_empty() {
                    "Open Sans".to_owned()
                } else {
                    family.trim().to_owned()
                };
                map_runs(item, |run| run.font = font.clone());
            }
        }
        Edit::ImageAdjust(adjust) => {
            if is_compatible(item, edit) {
                item.adjust = (*adjust).map(ImageAdjust::clamped).filter(|adj| !adj.is_identity());
            }
        }
    }
    if matches!(item.kind, Kind::Text | Kind::Note) {
        text::fit_centered(item);
    }
}

/// Summarized text properties used by the toolbar.
pub struct TextSummary {
    /// Effective font size.
    pub size: f64,
    /// Effective text colour.
    pub color: String,
    /// Effective box fill.
    pub box_fill: String,
    /// Whether the first run is bold.
    pub bold: bool,
    /// Whether the first run is italic.
    pub italic: bool,
    /// Whether the first run is underlined.
    pub underline: bool,
    /// Whether the first run is struck through.
    pub strike: bool,
    /// Effective highlight colour.
    pub highlight: Option<String>,
    /// Effective paragraph alignment.
    pub align: u8,
}

/// Summarize the effective text properties of an item.
pub fn summarize_text(item: &Node) -> TextSummary {
    let base = text::base_run(item);
    let run = item.text_format.as_ref().and_then(|format| format.runs.first()).unwrap_or(&base);
    let box_fill = if (matches!(item.kind, Kind::Text) && item.text_color.is_none())
        || item.fill == "transparent"
    {
        "transparent".into()
    } else {
        item.fill.clone()
    };
    let align = item
        .text_format
        .as_ref()
        .and_then(|format| format.paras.first())
        .map_or(0, |para| para.align);
    TextSummary {
        size: run.size,
        color: run.color.clone(),
        box_fill,
        bold: run.bold || text::weight_of(run) >= 600,
        italic: run.italic,
        underline: run.underline,
        strike: run.strike,
        highlight: run.highlight.clone(),
        align,
    }
}

/// Parse and normalize a six digit colour, optionally accepting three digits.
pub fn parse_hex_color(raw: &str, clearable: bool, allow_short: bool) -> Option<String> {
    let value = raw.trim().to_ascii_lowercase();
    if clearable && matches!(value.as_str(), "none" | "transparent") {
        return Some("transparent".into());
    }
    let hex = value.strip_prefix('#').unwrap_or(&value);
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(format!("#{hex}")),
        3 if allow_short => {
            let mut output = String::with_capacity(7);
            output.push('#');
            for byte in hex.bytes() {
                let character = (byte as char).to_ascii_lowercase();
                output.push(character);
                output.push(character);
            }
            Some(output)
        }
        _ => None,
    }
}

/// Format a colour for the toolbar input.
pub fn display_hex(value: &str) -> String {
    if value == "transparent" {
        "NONE".into()
    } else if value.len() >= 7 {
        value[..7].to_ascii_uppercase()
    } else {
        "#FFFFFF".into()
    }
}

/// Return the colour currently used by a target.
pub fn color_for_target(item: &Node, target: ColorTarget) -> String {
    match target {
        ColorTarget::TextColor => summarize_text(item).color,
        ColorTarget::BoxFill => summarize_text(item).box_fill,
        ColorTarget::ShapeFill if item.kind == Kind::Frame && item.fill.len() < 7 => item.stroke.clone(),
        ColorTarget::ShapeFill | ColorTarget::SwatchFill | ColorTarget::TableFill => item.fill.clone(),
        ColorTarget::StrokeColor => item.stroke.clone(),
    }
}

/// Apply a colour to the selected target.
pub fn apply_color_target(item: &mut Node, target: ColorTarget, color: String) {
    if !is_compatible(item, &Edit::Color(target, String::new())) {
        return;
    }
    match target {
        ColorTarget::TextColor => set_text_color(item, normalize_clearable_color(&color)),
        ColorTarget::BoxFill => set_box_fill(item, normalize_clearable_color(&color)),
        ColorTarget::ShapeFill if item.kind == Kind::Frame => {
            // One pick colours the section: tint and border together.
            item.fill = normalize_clearable_color(&color);
            item.stroke = if item.fill.len() >= 7 { item.fill.clone() } else { "#a3aebe".into() };
            item.stroke_width = item.stroke_width.max(2.);
        }
        ColorTarget::ShapeFill => item.fill = normalize_clearable_color(&color),
        ColorTarget::SwatchFill => item.fill = color,
        ColorTarget::TableFill => {
            if let Some(hex) = crate::table_style::normalize_hex(&color) {
                let mut style = crate::table_style::effective_style(item);
                style.band1 = hex;
                item.table_style = Some(style);
            }
            item.fill = color;
        }
        ColorTarget::StrokeColor => item.stroke = normalize_clearable_color(&color),
    }
}

/// Set the primary font size while preserving relative run sizes.
pub fn set_font_size(item: &mut Node, next: f64) {
    let next = ((next * 100.).round() / 100.).clamp(1., 4096.);
    let current = item
        .text_format
        .as_ref()
        .and_then(|format| format.runs.first())
        .map_or(item.font_size, |run| run.size);
    if let Some(format) = &mut item.text_format {
        let ratio = if current > 0. { next / current } else { 1. };
        for run in &mut format.runs {
            run.size = (((run.size * ratio) * 100.).round() / 100.).clamp(1., 4096.);
        }
    }
    item.font_size = next;
}

pub(crate) fn ensure_format(item: &mut Node) -> &mut TextFormat {
    let fallback_pad = text::padding(item);
    let base = text::base_run(item);
    let format = item.text_format.get_or_insert_with(|| TextFormat {
        runs: vec![base.clone()],
        paras: Vec::new(),
        padding: fallback_pad,
    });
    if format.runs.is_empty() {
        format.runs.push(base);
    }
    format
}

/// Apply a function to every text run, creating a format when necessary.
pub fn map_runs(item: &mut Node, mut function: impl FnMut(&mut TextRun)) {
    for run in &mut ensure_format(item).runs {
        function(run);
    }
}

/// Set text colour while preserving unboxed text semantics.
pub fn set_text_color(item: &mut Node, color: String) {
    if item.text_format.is_some() {
        map_runs(item, |run| run.color = color.clone());
    }
    if matches!(item.kind, Kind::Text) && item.text_color.is_none() {
        item.fill = color;
    } else {
        item.text_color = Some(color);
    }
}

/// Set the text box fill.
pub fn set_box_fill(item: &mut Node, fill: String) {
    if matches!(item.kind, Kind::Text) && item.text_color.is_none() {
        item.text_color = Some(text::base_run(item).color);
    }
    item.fill = fill;
}

/// Summarize the first paragraph's spacing/indent/alignment properties.
pub fn summarize_para(item: &Node) -> TextPara {
    item.text_format
        .as_ref()
        .and_then(|format| format.paras.first())
        .cloned()
        .unwrap_or(TextPara { align: 0, top: 0., bottom: 0., indent: 0., line_height: 0. })
}

pub(crate) fn ensure_paras(item: &mut Node) -> &mut TextFormat {
    let count = item.text.split('\n').count().max(1);
    let format = ensure_format(item);
    let template = format.paras.first().cloned().unwrap_or(TextPara {
        align: 0,
        top: 0.,
        bottom: 0.,
        indent: 0.,
        line_height: 0.,
    });
    while format.paras.len() < count {
        format.paras.push(template.clone());
    }
    format
}

/// Set paragraph alignment for every text line.
pub fn set_align(item: &mut Node, align: u8) {
    let format = ensure_paras(item);
    for para in &mut format.paras {
        para.align = align;
    }
}

pub(crate) fn replace_text_preserving_runs(item: &mut Node, next: String) {
    if next != item.text {
        if let Some(format) = item.text_format.take() {
            item.text_format = Some(text::retext(format, &item.text, &next));
        }
        item.text = next;
    }
}

/// Split a leading numbered list prefix (`"1. "`, `"12. "`, ...) from `line`.
/// Returns `(number, body)` when `line` starts with one or more ASCII digits followed by `". "`.
pub fn parse_numbered_prefix(line: &str) -> Option<(usize, &str)> {
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let body = line[digits..].strip_prefix(". ")?;
    let num = line[..digits].parse::<usize>().ok()?;
    Some((num, body))
}

fn strip_list_prefix(line: &str) -> &str {
    line.strip_prefix("• ")
        .or_else(|| line.strip_prefix("☐ "))
        .or_else(|| line.strip_prefix("☑ "))
        .or_else(|| parse_numbered_prefix(line).map(|(_, body)| body))
        .unwrap_or(line)
}

fn renumber_lines_tracking_offsets(lines: &[String], offsets: &[usize]) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut mapped = offsets.to_vec();
    let mut next_num = 1usize;
    let mut raw_pos = 0usize;
    let mut out_pos = 0usize;
    let mut updated = vec![false; offsets.len()];
    for (idx, line) in lines.iter().enumerate() {
        let raw_len = line.chars().count();
        let (emitted, old_prefix_len, new_prefix_len) = if let Some((_, body)) = parse_numbered_prefix(line) {
            let prefix = format!("{next_num}. ");
            let p_len = prefix.chars().count();
            let old_p_len = raw_len - body.chars().count();
            next_num += 1;
            (format!("{prefix}{body}"), old_p_len, p_len)
        } else {
            next_num = 1;
            (line.clone(), 0, 0)
        };
        let emitted_len = emitted.chars().count();
        let line_end = raw_pos + raw_len;
        for (i, &off) in offsets.iter().enumerate() {
            if !updated[i] && off <= line_end {
                let in_line = off.saturating_sub(raw_pos);
                mapped[i] = if old_prefix_len > 0 || new_prefix_len > 0 {
                    if in_line <= old_prefix_len {
                        out_pos + in_line.min(new_prefix_len)
                    } else {
                        out_pos + new_prefix_len + (in_line - old_prefix_len)
                    }
                } else {
                    out_pos + in_line
                };
                updated[i] = true;
            }
        }
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&emitted);
        raw_pos = line_end + 1;
        out_pos += emitted_len + 1;
    }
    let final_len = out.chars().count();
    for (i, u) in updated.iter().enumerate() {
        if !u {
            mapped[i] = final_len;
        }
    }
    (out, mapped)
}

/// Toggle bullet prefixes and preserve text formatting spans.
pub fn toggle_bullets(item: &mut Node) {
    let lines: Vec<&str> = item.text.split('\n').collect();
    let all_bulleted = lines.iter().all(|line| line.trim().is_empty() || line.starts_with("• "));
    let next = lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                (*line).to_owned()
            } else if all_bulleted {
                line.strip_prefix("• ").unwrap_or(line).to_owned()
            } else {
                format!("• {}", strip_list_prefix(line))
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    replace_text_preserving_runs(item, next);
}

/// Toggle numbered list prefixes (`"1. "`, `"2. "`, ...) on all lines and preserve text formatting spans.
pub fn toggle_numbered(item: &mut Node) {
    let _ = toggle_numbered_range(item, None, None);
}

/// Toggle numbered list prefixes on `para_range` (0-based line indices `start..end`, or all lines
/// when `None`), renumbering every run of consecutive numbered lines. When `selection` (char
/// offsets) is provided, returns the updated selection shifted for prefix edits and renumbering.
pub fn toggle_numbered_range(
    item: &mut Node,
    para_range: Option<(usize, usize)>,
    selection: Option<std::ops::Range<usize>>,
) -> Option<std::ops::Range<usize>> {
    let orig_lines: Vec<&str> = item.text.split('\n').collect();
    let line_count = orig_lines.len();
    let (lo, hi) = match para_range {
        Some((s, e)) => (s.min(line_count), e.min(line_count)),
        None => (0, line_count),
    };
    if lo >= hi {
        return selection;
    }
    let slice = &orig_lines[lo..hi];
    let has_content = slice.iter().any(|line| !line.trim().is_empty());
    let all_numbered = has_content
        && slice.iter().all(|line| line.trim().is_empty() || parse_numbered_prefix(line).is_some());

    let mut offsets = match selection.clone() {
        Some(r) => vec![r.start, r.end],
        None => Vec::new(),
    };

    let mut next_lines: Vec<String> = Vec::with_capacity(line_count);
    let mut raw_pos = 0usize;
    let mut stage_pos = 0usize;
    let mut stage_offsets = offsets.clone();
    let mut mapped_stage = vec![false; offsets.len()];

    if !has_content && line_count == 1 && lo == 0 {
        next_lines.push("1. ".to_owned());
        for off in &mut stage_offsets {
            *off = 3;
        }
        mapped_stage.fill(true);
    } else {
        for (idx, line) in orig_lines.iter().enumerate() {
            let raw_len = line.chars().count();
            let (next_line, delta_prefix, old_p_len, new_p_len) = if idx >= lo && idx < hi && !line.trim().is_empty() {
                if all_numbered {
                    let body = parse_numbered_prefix(line).map_or(*line, |(_, b)| b);
                    let old_p = raw_len - body.chars().count();
                    (body.to_owned(), true, old_p, 0)
                } else if parse_numbered_prefix(line).is_some() {
                    ((*line).to_owned(), false, 0, 0)
                } else {
                    let body = strip_list_prefix(line);
                    let old_p = raw_len - body.chars().count();
                    (format!("1. {body}"), true, old_p, 3)
                }
            } else {
                ((*line).to_owned(), false, 0, 0)
            };
            let next_len = next_line.chars().count();
            let line_end = raw_pos + raw_len;
            for (i, &off) in offsets.iter().enumerate() {
                if !mapped_stage[i] && off <= line_end {
                    let in_line = off.saturating_sub(raw_pos);
                    stage_offsets[i] = if delta_prefix {
                        if old_p_len == 0 && new_p_len > 0 {
                            stage_pos + new_p_len + in_line
                        } else if in_line <= old_p_len {
                            stage_pos + in_line.min(new_p_len)
                        } else {
                            stage_pos + new_p_len + (in_line - old_p_len)
                        }
                    } else {
                        stage_pos + in_line
                    };
                    mapped_stage[i] = true;
                }
            }
            next_lines.push(next_line);
            raw_pos = line_end + 1;
            stage_pos += next_len + 1;
        }
        let stage_total = next_lines.iter().map(|l| l.chars().count()).sum::<usize>() + line_count.saturating_sub(1);
        for (i, m) in mapped_stage.iter().enumerate() {
            if !m {
                stage_offsets[i] = stage_total;
            }
        }
    }

    offsets = stage_offsets;
    let (renumbered, final_offsets) = renumber_lines_tracking_offsets(&next_lines, &offsets);
    replace_text_preserving_runs(item, renumbered);
    selection.map(|_| final_offsets[0]..final_offsets[1])
}

/// Handle plain `Enter` on a numbered list line (`text` with Unicode char offsets `range`).
/// Returns `Some((next_text, next_caret))` when handled:
/// - On a non-empty numbered item (with caret at or after the prefix), inserts `"\n{n+1}. "` and
///   renumbers consecutive numbered lines.
/// - On an empty numbered item (whitespace-only body), strips the item prefix to end the list.
/// Returns `None` for non-numbered lines so the shell inserts a normal newline.
pub fn continue_numbered_on_enter(text: &str, range: std::ops::Range<usize>) -> Option<(String, usize)> {
    let total_chars = text.chars().count();
    let sel_start = range.start.min(range.end).min(total_chars);
    let sel_end = range.start.max(range.end).min(total_chars);

    let char_to_byte = |pos: usize| text.char_indices().nth(pos).map_or(text.len(), |(i, _)| i);
    let line_start = text[..char_to_byte(sel_start)]
        .rfind('\n')
        .map_or(0, |b| text[..=b].chars().count());
    let line_end = text[char_to_byte(sel_start)..]
        .find('\n')
        .map_or(total_chars, |rel| sel_start + text[char_to_byte(sel_start)..char_to_byte(sel_start) + rel].chars().count());

    let line = &text[char_to_byte(line_start)..char_to_byte(line_end)];
    let (num, body) = parse_numbered_prefix(line)?;
    let prefix_len = line.chars().count() - body.chars().count();

    let (staged, caret) = if body.trim().is_empty() {
        let mut s = String::with_capacity(text.len());
        s.push_str(&text[..char_to_byte(line_start)]);
        s.push_str(&text[char_to_byte(line_end)..]);
        (s, line_start)
    } else if sel_start < line_start + prefix_len && sel_start == sel_end {
        return None;
    } else {
        let insert = format!("\n{}. ", num + 1);
        let insert_len = insert.chars().count();
        let mut s = String::with_capacity(text.len() + insert.len());
        s.push_str(&text[..char_to_byte(sel_start)]);
        s.push_str(&insert);
        s.push_str(&text[char_to_byte(sel_end)..]);
        (s, sel_start + insert_len)
    };

    let lines: Vec<String> = staged.split('\n').map(str::to_owned).collect();
    let (renumbered, mapped) = renumber_lines_tracking_offsets(&lines, &[caret]);
    Some((renumbered, mapped[0]))
}

/// Toggle `"☐ "` / `"☑ "` checklist prefixes and preserve text formatting spans.
pub fn toggle_checklist(item: &mut Node) {
    let lines: Vec<&str> = item.text.split('\n').collect();
    let has_content = lines.iter().any(|line| !line.trim().is_empty());
    let all_checklist = has_content
        && lines.iter().all(|line| {
            line.trim().is_empty() || line.starts_with("☐ ") || line.starts_with("☑ ")
        });
    let next = if !has_content && lines.len() == 1 {
        "☐ ".to_owned()
    } else {
        lines
            .iter()
            .map(|line| {
                if line.trim().is_empty() {
                    (*line).to_owned()
                } else if all_checklist {
                    line.strip_prefix("☐ ")
                        .or_else(|| line.strip_prefix("☑ "))
                        .unwrap_or(line)
                        .to_owned()
                } else if line.starts_with("☐ ") || line.starts_with("☑ ") {
                    (*line).to_owned()
                } else {
                    format!("☐ {}", strip_list_prefix(line))
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    replace_text_preserving_runs(item, next);
}

/// Switch a note between comfortable (`false`, 16px, centred) and compact (`true`, 4px, left) style.
pub fn set_compact(item: &mut Node, compact: bool) {
    if !matches!(item.kind, Kind::Text | Kind::Note) {
        return;
    }
    item.compact = compact;
    let pad = text::style_padding(compact);
    let format = ensure_format(item);
    format.padding = pad;
    let (from_align, to_align) = if compact { (1, 0) } else { (0, 1) };
    if format.paras.is_empty() {
        format.paras.push(TextPara {
            align: to_align,
            top: 0.,
            bottom: 0.,
            indent: 0.,
            line_height: 0.,
        });
    } else if format.paras.iter().all(|para| para.align == from_align) {
        for para in &mut format.paras {
            para.align = to_align;
        }
    }
}

/// Switch a note between auto-size (`text_box = None`) and fixed-width wrap.
pub fn set_auto_size(item: &mut Node, auto: bool) {
    if !matches!(item.kind, Kind::Text | Kind::Note) {
        return;
    }
    if auto {
        item.text_box = None;
    } else if item.text_box.is_none() {
        let scale = if item.text_scale.is_finite() && item.text_scale > 0. { item.text_scale } else { 1. };
        item.text_box = Some([(item.width / scale).max(1.), (item.height / scale).max(1.)]);
    }
}

/// Set paragraph line-height factor (`0.0` = natural, otherwise `0.5..=4.0`).
pub fn set_line_height(item: &mut Node, line_height: f64) {
    if !line_height.is_finite() {
        return;
    }
    let clamped = if line_height <= 0. { 0. } else { ((line_height * 100.).round() / 100.).clamp(0.5, 4.0) };
    for para in &mut ensure_paras(item).paras {
        para.line_height = clamped;
    }
}

/// Set paragraph top and/or bottom spacing (`0.0..=512.0`).
pub fn set_para_spacing(item: &mut Node, top: Option<f64>, bottom: Option<f64>) {
    for para in &mut ensure_paras(item).paras {
        if let Some(t) = top && t.is_finite() {
            para.top = ((t * 100.).round() / 100.).clamp(0., 512.);
        }
        if let Some(b) = bottom && b.is_finite() {
            para.bottom = ((b * 100.).round() / 100.).clamp(0., 512.);
        }
    }
}

/// Adjust paragraph indentation by `delta` (`0.0..=400.0`) over `para_range` (or all paragraphs).
pub fn adjust_indent(item: &mut Node, delta: f64, para_range: Option<(usize, usize)>) {
    if !delta.is_finite() {
        return;
    }
    let fmt = ensure_paras(item);
    let (lo, hi) = para_range.unwrap_or((0, fmt.paras.len()));
    let hi = hi.min(fmt.paras.len());
    for para in fmt.paras.iter_mut().take(hi).skip(lo) {
        para.indent = (para.indent + delta).clamp(0., 400.);
    }
}

/// Copy an item with the toolbar's zoom-aware visible offset.
pub fn duplicate_item(item: &Node, zoom: f64) -> Node {
    let offset = 28. * crate::tool::spawn_scale(zoom);
    let mut copy = item.clone();
    copy.x += offset;
    copy.y += offset;
    copy.group = None;
    copy.start_binding = None;
    copy.end_binding = None;
    copy
}

/// Synchronize a table's outer dimensions with its cells and title.
pub fn sync_table_size(item: &mut Node) {
    let Some(table) = &item.table else { return };
    let rows_height: f64 = table.heights.iter().sum();
    let scale = (item.font_size / 16.).max(0.25);
    let title_height = if item.name.is_empty() { 0. } else { 32. * scale };
    item.width = table.columns.iter().sum::<f64>().max(1.);
    item.height = (rows_height + title_height).max(1.);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(kind: Kind) -> Node {
        serde_json::from_value(serde_json::json!({
            "id": "i1", "kind": kind, "x": 100, "y": 200, "width": 200, "height": 100,
            "rotation": 0, "opacity": 1, "z": 1, "locked": false, "name": "Item",
            "fill": "#fff0b3", "stroke": "#2458d3", "strokeWidth": 0, "text": "Hello\nworld",
            "fontSize": 24, "points": [], "asset": null, "url": null, "comment": ""
        }))
        .unwrap()
    }

    #[test]
    fn swatch_name_and_height_undo_and_sync_together() {
        use crate::doc::Board;
        use ref_editor::Command;

        let mut swatch = sample(Kind::Swatch);
        swatch.name = "Sky".into();
        swatch.width = 275.; // A manually resized swatch keeps this width.
        swatch.height = 240.;
        swatch.font_size = 19.;
        let mut board = Board::from_items("Swatches", vec![swatch.clone()], 1).unwrap();
        let mut remote = Board::from_snapshot(&board.snapshot().unwrap(), 2).unwrap();
        let id = vec![swatch.id.clone()];

        let remove = crate::ops::edit(&board, &id, &Edit::Name(String::new())).unwrap();
        board.commit(remove).unwrap();
        let compact = board.get(&swatch.id).unwrap();
        assert_eq!((compact.name.as_str(), compact.width), ("", 275.));
        assert!((compact.height - (240. * crate::theme::CANVAS_SWATCH_BAND + 47.8)).abs() < 1e-9);
        remote.import(&board.updates_since(&remote.version()).unwrap()).unwrap();
        assert_eq!(remote.get(&swatch.id), Some(compact));

        board.commit(Command::Undo).unwrap();
        assert_eq!(board.get(&swatch.id), Some(&swatch));
        assert!(!board.can_undo(), "the label and its size are one undo step");
        remote.import(&board.updates_since(&remote.version()).unwrap()).unwrap();
        assert_eq!(remote.get(&swatch.id), Some(&swatch));

        board.commit(Command::Redo).unwrap();
        let restore = crate::ops::edit(&board, &id, &Edit::Name("Sky".into())).unwrap();
        board.commit(restore).unwrap();
        let restored = board.get(&swatch.id).unwrap();
        assert_eq!((restored.name.as_str(), restored.width), (swatch.name.as_str(), swatch.width));
        assert!((restored.height - swatch.height).abs() < 1e-9);
    }

    #[test]
    fn range_formatting_splits_only_the_selected_characters() {
        let mut n = sample(Kind::Note);
        n.text = "aé cool ghost teal z".into();
        n.text_format = None;
        apply_range(&mut n, 3..18, &Edit::Highlight(Some("#ffd64f".into())));
        let runs = &n.text_format.as_ref().unwrap().runs;
        assert_eq!(runs.iter().map(|r| r.len).sum::<u32>(), n.text.chars().count() as u32);
        assert_eq!(runs.len(), 3);
        assert_eq!((runs[0].len, runs[1].len, runs[2].len), (3, 15, 2));
        assert!(runs[0].highlight.is_none());
        assert_eq!(runs[1].highlight.as_deref(), Some("#ffd64f"));
        assert!(runs[2].highlight.is_none());
    }

    #[test]
    fn range_colour_splits_then_merges_back() {
        let mut n = sample(Kind::Note);
        n.text = "red and blue".into();
        n.text_format = None;
        let base = text::base_run(&n).color;
        apply_range(&mut n, 0..3, &Edit::TextColor("#ff0000".into()));
        apply_range(&mut n, 8..12, &Edit::Color(ColorTarget::TextColor, "#0000ff".into()));
        let runs = &n.text_format.as_ref().unwrap().runs;
        assert_eq!(runs.iter().map(|r| (r.len, r.color.as_str())).collect::<Vec<_>>(),
            vec![(3, "#ff0000"), (5, base.as_str()), (4, "#0000ff")]);
        assert_eq!(n.text_color, None, "a range colour leaves the item colour alone");
        // Same colour on the neighbour joins the runs; undoing every style leaves a single run.
        apply_range(&mut n, 3..8, &Edit::TextColor("#ff0000".into()));
        assert_eq!(n.text_format.as_ref().unwrap().runs.len(), 2);
        apply_range(&mut n, 0..12, &Edit::TextColor(base.clone()));
        apply_range(&mut n, 2..5, &Edit::Underline(true));
        apply_range(&mut n, 2..5, &Edit::Underline(false));
        assert_eq!(n.text_format.as_ref().unwrap().runs.len(), 1);
        assert_eq!(n.text_format.as_ref().unwrap().runs[0].len, 12);
    }

    #[test]
    fn toolbar_summary_reads_the_selected_characters() {
        let mut n = sample(Kind::Note);
        n.text = "plain bold".into();
        n.text_format = None;
        apply_range(&mut n, 6..10, &Edit::Bold(true));
        assert!(!summarize_range(&n, None).bold);
        assert!(!summarize_range(&n, Some(0..5)).bold);
        assert!(summarize_range(&n, Some(6..8)).bold);
        assert!(!summarize_range(&n, Some(6..6)).bold, "a caret falls back to the item");
    }

    #[test]
    fn keep_size_on_screen_scales_around_the_top_left_and_hits_there() {
        let mut n = sample(Kind::Note);
        n.keep_screen_size = true;
        let shown = text::on_screen(&n, 4.);
        assert_eq!((shown.x, shown.y, shown.width, shown.height, shown.text_scale), (100., 200., 50., 25., 0.25));
        // At zoom 4 the note covers 50 by 25 world units, so 200 by 100 screen pixels, as at zoom 1.
        let hit = |item: &Node, world: [f64; 2]| crate::select::hit_at(&[item], world, 4.).is_some();
        assert!(hit(&shown, [140., 220.]) && !hit(&shown, [160., 220.]) && !hit(&shown, [140., 230.]));
        assert!(hit(&n, [160., 220.]), "the stored box would have hit");
        assert_eq!(text::from_screen(shown.into_owned(), 4.), n);
        let mut plain = sample(Kind::Note);
        assert!(matches!(text::on_screen(&plain, 4.), std::borrow::Cow::Borrowed(_)));
        plain.keep_screen_size = false;
        assert_eq!(text::from_screen(plain.clone(), 4.), plain);
    }

    #[test]
    fn hex_color_parser_normalizes_and_handles_clearable() {
        assert_eq!(parse_hex_color(" #7C9CFF ", false, false), Some("#7c9cff".into()));
        assert_eq!(parse_hex_color("abcdef", false, false), Some("#abcdef".into()));
        assert_eq!(parse_hex_color("#fff", false, false), None);
        assert_eq!(parse_hex_color("#f0a", false, true), Some("#ff00aa".into()));
        assert_eq!(parse_hex_color("NONE", true, false), Some("transparent".into()));
        assert_eq!(parse_hex_color("none", false, true), None);
    }

    #[test]
    fn mixed_text_runs_preserve_per_run_properties() {
        let mut item = sample(Kind::Note);
        item.text_format = Some(TextFormat {
            runs: vec![
                TextRun {
                    len: 6, size: 32., color: "#ff0000".into(), bold: true, italic: false,
                    underline: false, strike: false, font: "Open Sans".into(), weight: 700,
                    spacing: 0., highlight: None,
                },
                TextRun {
                    len: 5, size: 16., color: "#0000ff".into(), bold: false, italic: true,
                    underline: false, strike: false, font: "Open Sans".into(), weight: 400,
                    spacing: 0., highlight: None,
                },
            ],
            paras: vec![TextPara {
                align: 0, top: 4., bottom: 2., indent: 10., line_height: 1.2,
            }],
            padding: [12., 12.],
        });
        set_font_size(&mut item, 16.);
        let runs = &item.text_format.as_ref().unwrap().runs;
        assert_eq!(runs[0].size, 16.);
        assert_eq!(runs[1].size, 8.);
        assert!(runs[0].bold && !runs[1].bold);
        assert!(!runs[0].italic && runs[1].italic);
        map_runs(&mut item, |run| run.underline = true);
        let runs = &item.text_format.as_ref().unwrap().runs;
        assert!(runs[0].underline && runs[1].underline);
        set_align(&mut item, 2);
        let paras = &item.text_format.as_ref().unwrap().paras;
        assert_eq!(paras.len(), 2);
        assert_eq!(paras[0].align, 2);
        assert_eq!(paras[0].indent, 10.);
        assert_eq!(paras[1].align, 2);
    }

    #[test]
    fn text_item_color_vs_box_fill_keeps_unboxed_text_unboxed() {
        let mut item = sample(Kind::Text);
        item.fill = "#ffffff".into();
        set_text_color(&mut item, "#7c9cff".into());
        assert_eq!(item.fill, "#7c9cff");
        assert_eq!(item.text_color, None);
        set_box_fill(&mut item, "#252525".into());
        assert_eq!(item.text_color.as_deref(), Some("#7c9cff"));
        assert_eq!(item.fill, "#252525");
        set_text_color(&mut item, "#ffd64f".into());
        assert_eq!(item.text_color.as_deref(), Some("#ffd64f"));
        assert_eq!(item.fill, "#252525");
    }

    #[test]
    fn range_font_family_splits_only_selected_characters() {
        let mut n = sample(Kind::Rectangle);
        n.text = "Hello world".into();
        n.text_format = None;
        let base_font = text::base_run(&n).font;
        apply_range(&mut n, 0..5, &Edit::FontFamily("Plus Jakarta Sans".into()));
        let runs = &n.text_format.as_ref().unwrap().runs;
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].len, 5);
        assert_eq!(runs[0].font, "Plus Jakarta Sans");
        assert_eq!(runs[1].len, 6);
        assert_eq!(runs[1].font, base_font);
    }

    #[test]
    fn apply_color_target_ignores_incompatible_item_kinds() {
        let mut img = sample(Kind::Image);
        img.fill = "transparent".into();
        img.stroke = "transparent".into();
        apply_color_target(&mut img, ColorTarget::ShapeFill, "#ff0000".into());
        apply_color_target(&mut img, ColorTarget::StrokeColor, "#00ff00".into());
        assert_eq!(img.fill, "transparent");
        assert_eq!(img.stroke, "transparent");
    }

    #[test]
    fn image_adjust_edit_clamps_levels_and_resets_to_none() {
        let mut img = sample(Kind::Image);
        apply(&mut img, &Edit::ImageAdjust(Some(ImageAdjust {
            exposure: 0.5,
            levels_black: 0.9,
            levels_white: 0.5,
            ..Default::default()
        })));
        let adjust = img.adjust.expect("adjustment applied");
        assert_eq!(adjust.exposure, 0.5);
        assert!(adjust.levels_black < adjust.levels_white, "levels are clamped to a valid gap");
        apply(&mut img, &Edit::ImageAdjust(Some(ImageAdjust::default())));
        assert!(img.adjust.is_none(), "identity adjustments are stored as None");
        apply(&mut img, &Edit::ImageAdjust(None));
        assert!(img.adjust.is_none());
        let mut text = sample(Kind::Text);
        apply(&mut text, &Edit::ImageAdjust(Some(ImageAdjust { exposure: 0.5, ..Default::default() })));
        assert!(text.adjust.is_none(), "only media items take colour adjustments");
    }

    #[test]
    fn checklist_compact_autosize_spacing_and_indent_edits_update_note() {
        let mut note = sample(Kind::Note);
        note.text = "Alpha\n\nBeta".into();
        apply(&mut note, &Edit::Checklist);
        assert_eq!(note.text, "☐ Alpha\n\n☐ Beta");
        // Preserves checked lines when adding missing boxes and removes all boxes when toggled off.
        note.text = "☑ Alpha\n\n☐ Beta".into();
        apply(&mut note, &Edit::Checklist);
        assert_eq!(note.text, "Alpha\n\nBeta");

        apply(&mut note, &Edit::Compact(true));
        assert!(note.compact);
        assert_eq!(note.text_format.as_ref().unwrap().padding, [4., 4.]);
        apply(&mut note, &Edit::Compact(false));
        assert!(!note.compact);
        assert_eq!(note.text_format.as_ref().unwrap().padding, [16., 16.]);

        apply(&mut note, &Edit::AutoSize(false));
        assert!(note.text_box.is_some());
        apply(&mut note, &Edit::AutoSize(true));
        assert!(note.text_box.is_none());

        apply(&mut note, &Edit::LineHeight(1.6));
        apply(&mut note, &Edit::ParaSpacing { top: Some(8.), bottom: Some(12.) });
        apply(&mut note, &Edit::Indent { delta: 40., para_range: Some((0, 1)) });
        let paras = &note.text_format.as_ref().unwrap().paras;
        assert_eq!(paras.len(), 3);
        assert_eq!((paras[0].line_height, paras[0].top, paras[0].bottom, paras[0].indent), (1.6, 8., 12., 40.));
        assert_eq!(paras[2].indent, 0.);
        apply(&mut note, &Edit::Indent { delta: -80., para_range: Some((0, 1)) });
        assert_eq!(note.text_format.as_ref().unwrap().paras[0].indent, 0.);
    }
}

/// Apply run formatting only to a character range, splitting runs at its boundaries.
pub fn apply_range(item: &mut Node, range: std::ops::Range<usize>, change: &Edit) {
    if !matches!(
        change,
        Edit::Highlight(_)
            | Edit::Bold(_)
            | Edit::Italic(_)
            | Edit::Underline(_)
            | Edit::Strike(_)
            | Edit::TextColor(_)
            | Edit::Color(ColorTarget::TextColor, _)
            | Edit::FontSize(_)
            | Edit::FontFamily(_)
    ) {
        apply(item, change);
        return;
    }
    let mut format = item.text_format.clone().unwrap_or(TextFormat {
        runs: vec![text::base_run(item)], paras: Vec::new(), padding: text::padding(item),
    });
    let mut offset = 0;
    let mut runs = Vec::new();
    for run in &format.runs {
        let end = offset + run.len as usize;
        let mut boundaries = vec![offset, end];
        for boundary in [range.start, range.end] { if boundary > offset && boundary < end { boundaries.push(boundary); } }
        boundaries.sort_unstable();
        boundaries.dedup();
        for pair in boundaries.windows(2) {
            let mut part = run.clone(); part.len = (pair[1] - pair[0]) as u32;
            if pair[0] >= range.start && pair[1] <= range.end {
                let mut fragment = item.clone();
                fragment.text_format = Some(TextFormat { runs: vec![part], paras: Vec::new(), padding: format.padding });
                apply(&mut fragment, change);
                part = fragment.text_format.unwrap().runs.remove(0);
            }
            runs.push(part);
        }
        offset = end;
    }
    format.runs = merge_runs(runs); item.text_format = Some(format);
    if matches!(item.kind, Kind::Text | Kind::Note) {
        text::fit(item);
    }
}

/// Join neighbouring runs that look the same, so restyling back and forth leaves no leftover splits.
pub fn merge_runs(runs: Vec<TextRun>) -> Vec<TextRun> {
    let mut out: Vec<TextRun> = Vec::with_capacity(runs.len());
    for run in runs {
        if let Some(last) = out.last_mut() && (TextRun { len: run.len, ..last.clone() }) == run {
            last.len += run.len;
        } else {
            out.push(run);
        }
    }
    out
}

/// Text properties of the first character in `range`, so toolbar toggles flip what is selected.
pub fn summarize_range(item: &Node, range: Option<std::ops::Range<usize>>) -> TextSummary {
    let mut summary = summarize_text(item);
    let (Some(range), Some(format)) = (range.filter(|r| !r.is_empty()), item.text_format.as_ref()) else { return summary };
    let mut offset = 0;
    if let Some(run) = format.runs.iter().find(|run| { offset += run.len as usize; offset > range.start }) {
        summary.size = run.size;
        summary.color = run.color.clone();
        summary.bold = run.bold || text::weight_of(run) >= 600;
        summary.italic = run.italic;
        summary.underline = run.underline;
        summary.strike = run.strike;
        summary.highlight = run.highlight.clone();
    }
    summary
}
