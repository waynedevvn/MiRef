//! Tool metadata and Studio-compatible placement defaults.
use crate::i18n::{tr, tr_key, trf};
use ref_editor::{Kind, LineEnd, Node, ShapeKind, StrokeStyle, TextFormat, TextPara, TextRun};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Screen pixels a press must travel before a drag-to-create tool makes anything. A shorter press and
/// release (an accidental click) creates nothing. Measured on screen, so it ignores the zoom.
pub const CREATE_DRAG_MIN_PX: f64 = 4.0;

/// Whether a press at screen point `a` released at `b` is a real drag-to-create (not an accidental click).
pub fn is_create_drag(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).hypot(a[1] - b[1]) >= CREATE_DRAG_MIN_PX
}

/// macOS Preview-style stroke width presets in points.
pub const LINE_WIDTH_PRESETS: [f64; 7] = [1.0, 2.0, 4.0, 6.0, 9.0, 14.0, 22.0];

/// Shape sub-tool chosen from the Shapes menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ShapeTool {
    /// Straight 2-point open path without arrowheads by default.
    Line,
    /// Straight 2-point open path with an end arrowhead by default.
    Arrow,
    /// Axis-aligned sharp rectangle.
    #[default]
    Rectangle,
    /// Rounded rectangle with draggable corner radius.
    RoundedRect,
    /// Ellipse or circle.
    Ellipse,
    /// Rounded speech bubble with draggable tail tip.
    SpeechBubble,
    /// Star with configurable points and draggable inner radius ratio.
    Star,
    /// Regular polygon with configurable vertex count.
    Polygon,
}

impl ShapeTool {
    /// All 8 shape sub-tools in Shapes popover order (2×4 grid).
    pub const ALL: [ShapeTool; 8] = [
        Self::Line,
        Self::Arrow,
        Self::Rectangle,
        Self::RoundedRect,
        Self::Ellipse,
        Self::SpeechBubble,
        Self::Star,
        Self::Polygon,
    ];

    /// Parent top-level [`Tool`] kept active so `dock:shapes` stays highlighted and `Tool::Connector`
    /// endpoint binding is never triggered for `Line` / `Arrow`.
    pub const fn parent_tool(self) -> Tool {
        match self {
            Self::Ellipse => Tool::Ellipse,
            _ => Tool::Rectangle,
        }
    }

    /// Corresponding document [`ShapeKind`] for bounded shapes, or `None` for `Line` / `Arrow`.
    pub const fn shape_kind(self) -> Option<ShapeKind> {
        match self {
            Self::Line | Self::Arrow => None,
            Self::Rectangle => Some(ShapeKind::Rectangle),
            Self::RoundedRect => Some(ShapeKind::RoundedRect),
            Self::Ellipse => Some(ShapeKind::Ellipse),
            Self::SpeechBubble => Some(ShapeKind::SpeechBubble),
            Self::Star => Some(ShapeKind::Star),
            Self::Polygon => Some(ShapeKind::Polygon),
        }
    }

    /// Whether this sub-tool creates a 2-point line/arrow `Kind::Path` rather than a bounded shape.
    pub const fn is_line(self) -> bool {
        matches!(self, Self::Line | Self::Arrow)
    }

    /// Stable kebab-case identifier used in action IDs and panel widget IDs.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Arrow => "arrow",
            Self::Rectangle => "rectangle",
            Self::RoundedRect => "rounded-rect",
            Self::Ellipse => "ellipse",
            Self::SpeechBubble => "speech-bubble",
            Self::Star => "star",
            Self::Polygon => "polygon",
        }
    }

    /// Parse a kebab-case shape sub-tool identifier.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    /// Per-tool style defaults slot key in `Core::tool_defaults`.
    pub const fn slot(self) -> &'static str {
        match self {
            Self::Line => "shape:line",
            Self::Arrow => "shape:arrow",
            Self::Rectangle => "shape:rectangle",
            Self::RoundedRect => "shape:rounded-rect",
            Self::Ellipse => "shape:ellipse",
            Self::SpeechBubble => "shape:speech-bubble",
            Self::Star => "shape:star",
            Self::Polygon => "shape:polygon",
        }
    }

    /// Sentence-case label for this shape sub-tool.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Line => "Line",
            Self::Arrow => "Arrow",
            Self::Rectangle => "Rectangle",
            Self::RoundedRect => "Rounded rectangle",
            Self::Ellipse => "Ellipse",
            Self::SpeechBubble => "Speech bubble",
            Self::Star => "Star",
            Self::Polygon => "Polygon",
        }
    }
}

/// Drawing behavior while the Draw tool is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DrawMode {
    /// Smooth a freehand stroke and retain varying pen pressure.
    #[default]
    Pen,
    /// Recognize geometric shapes on release.
    Sketch,
    /// Draw a wide translucent stroke.
    Highlighter,
    /// Remove whole ink strokes.
    Eraser,
}

impl DrawMode {
    /// Per-mode style defaults slot.
    pub const fn slot(self) -> &'static str {
        match self {
            Self::Pen => "draw:pen",
            Self::Sketch => "draw:sketch",
            Self::Highlighter => "draw:highlighter",
            Self::Eraser => "draw:eraser",
        }
    }
}

/// Pen stroke style shortcut presets for draw mode (`1` / `2` / `3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PenStyle {
    /// Solid variable-width ink stroke.
    #[default]
    Solid,
    /// Dotted smoothed path stroke.
    Dotted,
    /// Smoothed path stroke ending with an arrowhead.
    Arrow,
}

impl PenStyle {
    /// All pen style presets in shortcut order (`1`, `2`, `3`).
    pub const ALL: [PenStyle; 3] = [Self::Solid, Self::Dotted, Self::Arrow];

    /// Stable kebab-case identifier used in action IDs.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Solid => "solid",
            Self::Dotted => "dotted",
            Self::Arrow => "arrow",
        }
    }

    /// Sentence-case UI label for this pen style.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Solid => tr_key("Solid pen"),
            Self::Dotted => tr_key("Dotted pen"),
            Self::Arrow => tr_key("Arrow pen"),
        }
    }
}

/// Pen stroke width presets for draw mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PenWidth {
    /// Small stroke width preset.
    Small,
    /// Medium stroke width preset.
    #[default]
    Medium,
    /// Large stroke width preset.
    Large,
}

impl PenWidth {
    /// All pen width presets in ascending size order.
    pub const ALL: [PenWidth; 3] = [Self::Small, Self::Medium, Self::Large];

    /// Stable kebab-case identifier used in action IDs.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    /// Sentence-case UI label for this pen width preset.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Small => tr_key("Small pen"),
            Self::Medium => tr_key("Medium pen"),
            Self::Large => tr_key("Large pen"),
        }
    }
}

/// Slots the pen style and width presets write to.
const PEN_SLOTS: [&str; 3] = ["draw:pen", "draw:sketch", "shape:line"];

impl PenWidth {
    /// Stroke width in item units: three steps taken from [`LINE_WIDTH_PRESETS`] (closest to 2 / 6 / 12).
    pub const fn stroke_width(self) -> f64 {
        match self {
            Self::Small => 2.0,
            Self::Medium => 6.0,
            Self::Large => 14.0,
        }
    }

    /// Preset whose width equals `width`, if any.
    pub fn from_stroke_width(width: f64) -> Option<Self> {
        Self::ALL.into_iter().find(|w| (w.stroke_width() - width).abs() < 1e-6)
    }
}

impl PenStyle {
    /// Preset matching a slot's remembered stroke style and end head.
    pub fn from_defaults(d: &ToolStyleDefaults) -> Self {
        if d.end_head == LineEnd::Arrow {
            Self::Arrow
        } else if d.stroke_style == StrokeStyle::Dotted {
            Self::Dotted
        } else {
            Self::Solid
        }
    }
}

/// Set the pen stroke style (`stroke_style` + `end_head`) of the pen, sketch and line slots.
pub fn set_pen_style(core: &mut crate::Core, style: PenStyle) -> Vec<crate::Effect> {
    let (stroke_style, end_head) = match style {
        PenStyle::Solid => (StrokeStyle::Solid, LineEnd::None),
        PenStyle::Dotted => (StrokeStyle::Dotted, LineEnd::None),
        PenStyle::Arrow => (StrokeStyle::Solid, LineEnd::Arrow),
    };
    for slot in PEN_SLOTS {
        let d = core.tool_defaults.entry(slot.into()).or_insert_with(|| ToolStyleDefaults::for_slot(slot));
        d.stroke_style = stroke_style;
        d.end_head = end_head;
    }
    let _ = core.persist_tool_defaults();
    vec![crate::Effect::View]
}

/// Set the pen stroke width of the pen, sketch and line slots and the `penWidth` setting.
pub fn set_pen_width(core: &mut crate::Core, width: PenWidth) -> Vec<crate::Effect> {
    let w = width.stroke_width();
    for slot in PEN_SLOTS {
        core.tool_defaults.entry(slot.into()).or_insert_with(|| ToolStyleDefaults::for_slot(slot)).stroke_width = w;
    }
    let _ = core.persist_tool_defaults();
    let state = core.ui_state(false, false);
    let mut effects = core.dispatch(
        crate::Event::Set("penWidth".into(), crate::settings::Value::Int(w as i64)),
        &state,
    );
    if !effects.contains(&crate::Effect::View) {
        effects.push(crate::Effect::View);
    }
    effects
}

/// Marquee behavior while the Select tool is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SelectMode {
    /// Rectangular marquee.
    #[default]
    Rect,
    /// Elliptical marquee.
    Ellipse,
    /// Freehand marquee.
    Lasso,
    /// Reserved for edge-snapping selection.
    SmartLasso,
}

fn default_stroke_width() -> f64 { 2.0 }
fn default_corner_radius() -> f64 { crate::markup::DEFAULT_CORNER_RADIUS }
fn default_shape_points() -> u8 { crate::markup::DEFAULT_STAR_POINTS }
fn default_font_size() -> f64 { 16.0 }

/// Remembered per-tool style defaults persisted under `settings["toolStyleDefaults"]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolStyleDefaults {
    /// Stroke colour hex (`#rrggbb`) or `"transparent"`.
    #[serde(default)]
    pub stroke_color: Option<String>,
    /// Fill colour hex (`#rrggbb`); `None` or `Some("transparent")` means transparent.
    #[serde(default)]
    pub fill_color: Option<String>,
    /// The user last chose "no background": `fill_color` is `None` on purpose, not unset.
    #[serde(default)]
    pub fill_cleared: bool,
    /// Stroke width in item units (`2.0` default; `22.0` for highlighter).
    #[serde(default = "default_stroke_width")]
    pub stroke_width: f64,
    /// Outline preset used for new Pen ink strokes.
    #[serde(default)]
    pub pen_preset: crate::ink::PenPreset,
    /// Stroke pattern (`Solid`, `Dashed`, `Dotted`, `Sketchy`).
    #[serde(default)]
    pub stroke_style: StrokeStyle,
    /// Line start decoration.
    #[serde(default)]
    pub start_head: LineEnd,
    /// Line end decoration (`Arrow` by default for `shape:arrow` and `connector`).
    #[serde(default)]
    pub end_head: LineEnd,
    /// Drop shadow toggle.
    #[serde(default)]
    pub shadow: bool,
    /// Rounded-rectangle corner radius in item units.
    #[serde(default = "default_corner_radius")]
    pub corner_radius: f64,
    /// Star / polygon vertex count (`5` for star, `6` for polygon).
    #[serde(default = "default_shape_points")]
    pub shape_points: u8,
    /// Optional remembered font family name.
    #[serde(default)]
    pub font_family: Option<String>,
    /// Font size in layout pixels (`16.0` default; `22.0` for `text`).
    #[serde(default = "default_font_size")]
    pub font_size: f64,
    /// Optional remembered text ink colour hex.
    #[serde(default)]
    pub text_color: Option<String>,
    /// Optional serialized `TextFormat` JSON carrying remembered `Aa` formatting flags/alignment.
    #[serde(default)]
    pub text_format: Option<String>,
}

impl Default for ToolStyleDefaults {
    fn default() -> Self {
        Self {
            stroke_color: None,
            fill_color: None,
            fill_cleared: false,
            stroke_width: default_stroke_width(),
            pen_preset: crate::ink::PenPreset::default(),
            stroke_style: StrokeStyle::Solid,
            start_head: LineEnd::None,
            end_head: LineEnd::None,
            shadow: false,
            corner_radius: default_corner_radius(),
            shape_points: default_shape_points(),
            font_family: None,
            font_size: default_font_size(),
            text_color: None,
            text_format: None,
        }
    }
}

impl ToolStyleDefaults {
    /// Built-in default style for a given tool slot key.
    pub fn for_slot(slot: &str) -> Self {
        match slot {
            "shape:line" => Self {
                stroke_color: Some("#2458d3".into()),
                fill_color: None,
                stroke_width: 2.0,
                ..Self::default()
            },
            "shape:arrow" => Self {
                stroke_color: Some("#2458d3".into()),
                fill_color: None,
                stroke_width: 2.0,
                end_head: LineEnd::Arrow,
                ..Self::default()
            },
            "shape:polygon" => Self {
                stroke_color: Some("#2458d3".into()),
                fill_color: Some("#e2eaff".into()),
                stroke_width: 2.0,
                shape_points: crate::markup::DEFAULT_POLYGON_POINTS,
                ..Self::default()
            },
            "shape:rectangle"
            | "shape:rounded-rect"
            | "shape:ellipse"
            | "shape:speech-bubble"
            | "shape:star" => Self {
                stroke_color: Some("#2458d3".into()),
                fill_color: Some("#e2eaff".into()),
                stroke_width: 2.0,
                ..Self::default()
            },
            "draw:highlighter" => Self {
                stroke_width: 22.0,
                ..Self::default()
            },
            // A width from LINE_WIDTH_PRESETS, so the line menu always checks the real width (25/11).
            "draw:pen" | "draw:sketch" => Self {
                stroke_width: 4.0,
                ..Self::default()
            },
            "connector" => Self {
                stroke_color: Some("#2458d3".into()),
                stroke_width: 2.0,
                end_head: LineEnd::Arrow,
                ..Self::default()
            },
            "text" => Self {
                stroke_width: 0.0,
                font_size: 22.0,
                ..Self::default()
            },
            _ => Self::default(),
        }
    }

    /// Clamp numeric fields and normalize colour fields to valid document bounds after JSON deserialization.
    pub fn sanitize(&mut self, slot: &str) {
        let fallback = Self::for_slot(slot);
        if !self.stroke_width.is_finite() {
            self.stroke_width = fallback.stroke_width;
        }
        self.stroke_width = self.stroke_width.clamp(0.0, 256.0);
        if !self.corner_radius.is_finite() {
            self.corner_radius = fallback.corner_radius;
        }
        self.corner_radius = self.corner_radius.clamp(0.0, 2048.0);
        self.shape_points = self.shape_points.clamp(3, 24);
        if !self.font_size.is_finite() {
            self.font_size = fallback.font_size;
        }
        self.font_size = self.font_size.clamp(1.0, 4096.0);
        if let Some(raw) = &self.stroke_color {
            self.stroke_color = crate::edit::parse_hex_color(raw, true, true)
                .or_else(|| fallback.stroke_color.clone());
        }
        if let Some(raw) = &self.fill_color {
            self.fill_color = match crate::edit::parse_hex_color(raw, true, true) {
                Some(norm) if norm == "transparent" => None,
                Some(norm) => Some(norm),
                None => fallback.fill_color.clone(),
            };
        }
        if let Some(raw) = &self.text_color {
            self.text_color = crate::edit::parse_hex_color(raw, true, true)
                .or_else(|| fallback.text_color.clone());
        }
    }

    /// Update this defaults entry from an [`crate::edit::Edit`], returning `true` when applicable.
    pub fn apply_edit(&mut self, edit: &crate::edit::Edit) -> bool {
        use crate::edit::{ColorTarget, Edit, normalize_clearable_color};
        match edit {
            Edit::StrokeWidth(width) => {
                if !width.is_finite() {
                    return false;
                }
                self.stroke_width = width.clamp(0.0, 256.0);
                true
            }
            Edit::StrokeStyle(style) => {
                self.stroke_style = *style;
                true
            }
            Edit::LineHeads(start, end) => {
                self.start_head = *start;
                self.end_head = *end;
                true
            }
            Edit::ArrowPreset(preset) => {
                let (start, end) = preset.heads();
                self.start_head = start;
                self.end_head = end;
                true
            }
            Edit::Shadow(value) => {
                self.shadow = *value;
                true
            }
            Edit::CornerRadius(radius) => {
                if !radius.is_finite() {
                    return false;
                }
                self.corner_radius = radius.clamp(0.0, 2048.0);
                true
            }
            Edit::ShapePoints(points) => {
                self.shape_points = (*points).clamp(3, 24);
                true
            }
            Edit::Color(ColorTarget::StrokeColor, color) => {
                self.stroke_color = Some(normalize_clearable_color(color));
                true
            }
            Edit::Color(ColorTarget::ShapeFill, color)
            | Edit::Color(ColorTarget::BoxFill, color)
            | Edit::BoxFill(color) => {
                let norm = normalize_clearable_color(color);
                self.fill_cleared = norm == "transparent";
                self.fill_color = if self.fill_cleared { None } else { Some(norm) };
                true
            }
            Edit::Color(ColorTarget::TextColor, color) | Edit::TextColor(color) => {
                let norm = normalize_clearable_color(color);
                self.text_color = Some(norm.clone());
                if let Some(mut fmt) = self.parsed_text_format() {
                    for run in &mut fmt.runs {
                        run.color = norm.clone();
                    }
                    self.text_format = serde_json::to_string(&fmt).ok();
                }
                true
            }
            Edit::FontSize(size) => {
                if !size.is_finite() {
                    return false;
                }
                let clamped = ((size * 100.0).round() / 100.0).clamp(1.0, 4096.0);
                self.font_size = clamped;
                if let Some(mut fmt) = self.parsed_text_format() {
                    for run in &mut fmt.runs {
                        run.size = clamped;
                    }
                    self.text_format = serde_json::to_string(&fmt).ok();
                }
                true
            }
            Edit::FontFamily(family) => {
                let trimmed = family.trim();
                self.font_family = if trimmed.is_empty() { None } else { Some(trimmed.to_owned()) };
                let mut fmt = self.ensure_text_format();
                let font_name = self.font_family.clone().unwrap_or_else(|| "Open Sans".into());
                for run in &mut fmt.runs {
                    run.font = font_name.clone();
                }
                self.text_format = serde_json::to_string(&fmt).ok();
                true
            }
            Edit::Bold(v) => {
                let mut fmt = self.ensure_text_format();
                for run in &mut fmt.runs {
                    run.bold = *v;
                    run.weight = if *v { 700 } else { 400 };
                }
                self.text_format = serde_json::to_string(&fmt).ok();
                true
            }
            Edit::Italic(v) => {
                let mut fmt = self.ensure_text_format();
                for run in &mut fmt.runs {
                    run.italic = *v;
                }
                self.text_format = serde_json::to_string(&fmt).ok();
                true
            }
            Edit::Underline(v) => {
                let mut fmt = self.ensure_text_format();
                for run in &mut fmt.runs {
                    run.underline = *v;
                }
                self.text_format = serde_json::to_string(&fmt).ok();
                true
            }
            Edit::Strike(v) => {
                let mut fmt = self.ensure_text_format();
                for run in &mut fmt.runs {
                    run.strike = *v;
                }
                self.text_format = serde_json::to_string(&fmt).ok();
                true
            }
            Edit::Highlight(v) => {
                let mut fmt = self.ensure_text_format();
                for run in &mut fmt.runs {
                    run.highlight = v.clone();
                }
                self.text_format = serde_json::to_string(&fmt).ok();
                true
            }
            Edit::Align(align) => {
                let mut fmt = self.ensure_text_format();
                if fmt.paras.is_empty() {
                    fmt.paras.push(TextPara {
                        align: *align,
                        top: 0.0,
                        bottom: 0.0,
                        indent: 0.0,
                        line_height: 0.0,
                    });
                } else {
                    for para in &mut fmt.paras {
                        para.align = *align;
                    }
                }
                self.text_format = serde_json::to_string(&fmt).ok();
                true
            }
            Edit::ResetStyle => {
                self.text_format = None;
                self.font_family = None;
                true
            }
            Edit::NoteStyle(compact) => {
                let mut fmt = self.ensure_text_format();
                fmt.padding = crate::text::style_padding(*compact);
                self.text_format = serde_json::to_string(&fmt).ok();
                true
            }
            _ => false,
        }
    }

    /// Parse remembered [`TextFormat`] from `self.text_format` when present and valid JSON.
    pub fn parsed_text_format(&self) -> Option<TextFormat> {
        self.text_format
            .as_deref()
            .and_then(|raw| serde_json::from_str::<TextFormat>(raw).ok())
            .filter(|fmt| !fmt.runs.is_empty())
    }

    fn ensure_text_format(&self) -> TextFormat {
        self.parsed_text_format().unwrap_or_else(|| TextFormat {
            runs: vec![TextRun {
                len: 0,
                size: self.font_size.clamp(1.0, 4096.0),
                color: self.text_color.clone().unwrap_or_else(|| "#202936".into()),
                bold: false,
                italic: false,
                underline: false,
                strike: false,
                font: self.font_family.clone().unwrap_or_else(|| "Open Sans".into()),
                weight: 400,
                spacing: 0.0,
                highlight: None,
            }],
            paras: Vec::new(),
            padding: crate::text::NOTE_PAD_COMFORTABLE,
        })
    }
}

/// Return the style-defaults slot key for the currently active tool and shape sub-tool.
pub const fn slot_for_tool(tool: Tool, shape_tool: ShapeTool, draw_mode: DrawMode) -> Option<&'static str> {
    match tool {
        Tool::Rectangle | Tool::Ellipse => Some(shape_tool.slot()),
        Tool::Draw => Some(draw_mode.slot()),
        Tool::Connector => Some("connector"),
        Tool::Text => Some("text"),
        _ => None,
    }
}

/// Return the style-defaults slot key corresponding to an existing board item.
pub fn slot_for_item(item: &Node) -> Option<&'static str> {
    match item.kind {
        Kind::Rectangle | Kind::Ellipse => Some(match crate::markup::resolved_shape(item) {
            ShapeKind::Rectangle => "shape:rectangle",
            ShapeKind::RoundedRect => "shape:rounded-rect",
            ShapeKind::Ellipse => "shape:ellipse",
            ShapeKind::SpeechBubble => "shape:speech-bubble",
            ShapeKind::Star => "shape:star",
            ShapeKind::Polygon => "shape:polygon",
        }),
        Kind::Path if item.highlighter => Some(DrawMode::Highlighter.slot()),
        Kind::Path if item.ink.is_some() || item.pressures.is_some() => Some(DrawMode::Pen.slot()),
        Kind::Path => {
            if item.points.len() == 2 && !item.is_closed_path() {
                let [s, e] = item.heads();
                if s != LineEnd::None || e != LineEnd::None {
                    Some("shape:arrow")
                } else {
                    Some("shape:line")
                }
            } else {
                Some("draw:pen")
            }
        }
        Kind::Connector => Some("connector"),
        Kind::Text => Some("text"),
        _ => None,
    }
}

/// Resolve the effective [`ToolStyleDefaults`] for `slot` from `map`, falling back to built-in defaults.
pub fn defaults_for_slot(map: &BTreeMap<String, ToolStyleDefaults>, slot: &str) -> ToolStyleDefaults {
    map.get(slot).cloned().unwrap_or_else(|| ToolStyleDefaults::for_slot(slot))
}

/// Parse persisted `"toolStyleDefaults"` JSON string into a sanitized per-slot map.
///
/// Entries are parsed independently so a single unrecognized enum or malformed slot never
/// discards valid remembered defaults for other tools.
pub fn parse_tool_defaults_json(raw: &str) -> BTreeMap<String, ToolStyleDefaults> {
    let Ok(serde_json::Value::Object(entries)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for (slot, val) in entries {
        if let Ok(mut defaults) = serde_json::from_value::<ToolStyleDefaults>(val) {
            defaults.sanitize(&slot);
            map.insert(slot, defaults);
        }
    }
    map
}

fn apply_text_defaults(item: &mut Node, defaults: &ToolStyleDefaults) {
    let char_len = item.text.chars().count() as u32;
    if let Some(mut fmt) = defaults.parsed_text_format() {
        let mut run = fmt.runs.remove(0);
        run.len = char_len;
        run.size = defaults.font_size.clamp(1.0, 4096.0);
        if let Some(font) = &defaults.font_family {
            run.font = font.clone();
        }
        if let Some(color) = &defaults.text_color {
            run.color = color.clone();
        }
        fmt.runs = vec![run];
        item.text_format = Some(fmt);
    } else if let Some(font) = &defaults.font_family {
        let mut base = crate::text::base_run(item);
        base.font = font.clone();
        base.len = char_len;
        item.text_format = Some(TextFormat {
            runs: vec![base],
            paras: Vec::new(),
            padding: crate::text::padding(item),
        });
    }
}

/// Stamp the active tool's remembered [`ToolStyleDefaults`] and shape sub-tool onto a newly created item.
pub fn stamp_defaults(
    item: &mut Node,
    tool: Tool,
    shape_tool: ShapeTool,
    draw_mode: DrawMode,
    zoom: f64,
    defaults_map: &BTreeMap<String, ToolStyleDefaults>,
) {
    let scale = spawn_scale(zoom);
    match tool {
        Tool::Rectangle | Tool::Ellipse if shape_tool.is_line() => {
            let d = defaults_for_slot(defaults_map, shape_tool.slot());
            item.kind = Kind::Path;
            item.name = format!("{:?}", Kind::Path);
            item.shape = None;
            item.rounded = false;
            item.fill = "transparent".into();
            item.stroke = d.stroke_color.clone().unwrap_or_else(|| "#2458d3".into());
            item.stroke_width = (d.stroke_width * scale).clamp(0.5, 4096.0);
            item.stroke_style = d.stroke_style;
            item.start_head = (d.start_head != LineEnd::None).then_some(d.start_head);
            item.end_head = (d.end_head != LineEnd::None).then_some(d.end_head);
            item.shadow = d.shadow;
        }
        Tool::Rectangle | Tool::Ellipse => {
            let d = defaults_for_slot(defaults_map, shape_tool.slot());
            item.kind = if shape_tool == ShapeTool::Ellipse { Kind::Ellipse } else { Kind::Rectangle };
            item.shape = shape_tool.shape_kind();
            item.stroke_style = d.stroke_style;
            item.shadow = d.shadow;
            item.stroke_width = (d.stroke_width * scale).clamp(0.0, 4096.0);
            if let Some(stroke) = &d.stroke_color {
                item.stroke = stroke.clone();
            }
            item.fill = d.fill_color.clone().unwrap_or_else(|| "transparent".into());
            match shape_tool {
                ShapeTool::RoundedRect => {
                    item.rounded = true;
                    item.corner_radius = Some(d.corner_radius.clamp(0.0, 2048.0));
                }
                ShapeTool::Star => {
                    item.rounded = false;
                    item.shape_points = Some(d.shape_points.clamp(3, 24));
                    item.shape_ratio = Some(crate::markup::DEFAULT_STAR_RATIO);
                }
                ShapeTool::Polygon => {
                    item.rounded = false;
                    item.shape_points = Some(d.shape_points.clamp(3, 24));
                }
                ShapeTool::SpeechBubble => {
                    item.rounded = false;
                    item.tail = Some(crate::markup::DEFAULT_TAIL);
                }
                ShapeTool::Rectangle | ShapeTool::Ellipse | ShapeTool::Line | ShapeTool::Arrow => {
                    item.rounded = false;
                }
            }
            item.font_size = d.font_size.clamp(1.0, 4096.0);
            if let Some(tc) = &d.text_color {
                item.text_color = Some(tc.clone());
            }
            apply_text_defaults(item, &d);
        }
        Tool::Draw => {
            item.highlighter = draw_mode == DrawMode::Highlighter;
            let slot = draw_mode.slot();
            if let Some(d) = defaults_map.get(slot) {
                if let Some(stroke) = &d.stroke_color {
                    item.stroke = stroke.clone();
                }
                item.stroke_width = (d.stroke_width * scale).clamp(0.5, 4096.0);
                item.stroke_style = d.stroke_style;
                item.shadow = d.shadow;
                item.start_head = (d.start_head != LineEnd::None).then_some(d.start_head);
                item.end_head = (d.end_head != LineEnd::None).then_some(d.end_head);
            } else if draw_mode != DrawMode::Pen {
                item.stroke_width = (ToolStyleDefaults::for_slot(slot).stroke_width * scale).clamp(0.5, 4096.0);
            }
            if item.highlighter {
                item.start_head = None;
                item.end_head = None;
            }
        }
        Tool::Connector => {
            if let Some(d) = defaults_map.get("connector") {
                if let Some(stroke) = &d.stroke_color {
                    item.stroke = stroke.clone();
                }
                item.stroke_width = (d.stroke_width * scale).clamp(0.5, 4096.0);
                item.stroke_style = d.stroke_style;
                item.shadow = d.shadow;
                item.start_head = Some(d.start_head);
                item.end_head = Some(d.end_head);
            }
        }
        Tool::Text => {
            if let Some(d) = defaults_map.get("text") {
                item.font_size = d.font_size.clamp(1.0, 4096.0);
                if let Some(tc) = &d.text_color {
                    crate::edit::set_text_color(item, tc.clone());
                }
                apply_text_defaults(item, d);
                crate::text::fit_centered(item);
            }
        }
        _ => {}
    }
}

/// Apply the board's remembered text background fill (per-board default) to a newly created text item.
pub fn apply_text_fill(item: &mut Node, fill: Option<&str>) {
    if item.kind == Kind::Text
        && let Some(fill) = fill
    {
        crate::edit::set_box_fill(item, fill.into());
    }
}

/// A navigation or item placement tool.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Tool {
    /// Select and move board items.
    Select,
    /// Pan the camera.
    Hand,
    /// Place a rectangle.
    Rectangle,
    /// Place an ellipse.
    Ellipse,
    /// Place a sticky note.
    Note,
    /// Place a text box.
    Text,
    /// Place a transparent frame.
    Frame,
    /// Place a numbered page.
    Page,
    /// Place a color swatch.
    Swatch,
    /// Place a tag.
    Chip,
    /// Place a table.
    Table,
    /// Draw a freehand path.
    Draw,
    /// Draw a connector between items.
    Connector,
    /// Place a reaction sticker.
    Sticker,
    /// Pick a colour from an image pixel.
    Eyedropper,
}

/// All supported tools in Studio order.
pub const ALL: [Tool; 15] = [
    Tool::Select, Tool::Hand, Tool::Rectangle, Tool::Ellipse, Tool::Note, Tool::Text,
    Tool::Frame, Tool::Page, Tool::Swatch, Tool::Chip, Tool::Table, Tool::Draw,
    Tool::Connector, Tool::Sticker, Tool::Eyedropper,
];

/// Tools shown directly in the main rail.
pub const PRIMARY: [Tool; 7] = [
    Tool::Select, Tool::Hand, Tool::Rectangle, Tool::Note, Tool::Text, Tool::Frame, Tool::Swatch,
];

impl Tool {
    /// Return default shortcut strings for action metadata.
    pub fn keys(self) -> &'static [&'static str] {
        match self {
            // PureRef holds V/C/S during a left drag (pan crop / crop / colour code), so these tools need Shift.
            Self::Select => &["shift+v"],
            Self::Hand => &["h"],
            Self::Rectangle => &["r"],
            Self::Ellipse => &["o"],
            Self::Note => &["n"],
            Self::Text => &["t"],
            Self::Frame => &["f"],
            Self::Page => &["a"],
            Self::Swatch => &["shift+s"],
            Self::Chip => &["k"],
            Self::Table => &["b"],
            Self::Draw => &["shift+mod+d"],
            Self::Connector => &["shift+c"],
            Self::Sticker => &["e"],
            Self::Eyedropper => &["i"],
        }
    }

    /// Return the uppercase tool shortcut for display identifiers.
    pub fn key(self) -> &'static str {
        match self {
            Self::Select => "V",
            Self::Hand => "H",
            Self::Rectangle => "R",
            Self::Ellipse => "O",
            Self::Note => "N",
            Self::Text => "T",
            Self::Frame => "F",
            Self::Page => "A",
            Self::Swatch => "S",
            Self::Chip => "K",
            Self::Table => "B",
            Self::Draw => "⇧⌘D",
            Self::Connector => "C",
            Self::Sticker => "E",
            Self::Eyedropper => "I",
        }
    }

    /// Return the sentence case tool label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Select => tr_key("Select"),
            Self::Hand => tr_key("Hand"),
            Self::Rectangle => tr_key("Rectangle"),
            Self::Ellipse => tr_key("Ellipse"),
            Self::Note => tr_key("Sticky note"),
            Self::Text => tr_key("Text"),
            Self::Frame => tr_key("Frame"),
            Self::Page => tr_key("Page"),
            Self::Swatch => tr_key("Colour swatch"),
            Self::Chip => tr_key("Tag chip"),
            Self::Table => tr_key("Table"),
            Self::Draw => tr_key("Draw"),
            Self::Connector => tr_key("Connector"),
            Self::Sticker => tr_key("Reaction sticker"),
            Self::Eyedropper => tr_key("Eyedropper"),
        }
    }

    /// Return the shell asset filename for the tool icon.
    pub fn icon(self) -> &'static str {
        match self {
            Self::Select => "tool-select.svg",
            Self::Hand => "tool-hand.svg",
            Self::Rectangle => "tool-rectangle.svg",
            Self::Ellipse => "tool-ellipse.svg",
            Self::Note => "tool-note.svg",
            Self::Text => "tool-text.svg",
            Self::Frame => "tool-frame.svg",
            Self::Page => "tool-page.svg",
            Self::Swatch => "tool-swatch.svg",
            Self::Chip => "tool-chip.svg",
            Self::Table => "tool-table.svg",
            Self::Draw => "tool-draw.svg",
            Self::Connector => "tool-connector.svg",
            Self::Sticker => "tool-sticker.svg",
            Self::Eyedropper => "tool-eyedropper.svg",
        }
    }
}

/// Create a centered item with Studio defaults, or nothing for navigation tools.
/// New pages start dark (owner 02/12): lighter than the PureRef group fill #171717 so groups still show.
pub const PAGE_FILL: &str = "#222222";

pub fn place(tool: Tool, at: [f64; 2], zoom: f64, pages: usize) -> Option<Node> {
    let scale = spawn_scale(zoom);
    let (kind, width, height) = match tool {
        Tool::Select | Tool::Hand => return None,
        Tool::Rectangle => (Kind::Rectangle, 240., 160.),
        Tool::Ellipse => (Kind::Ellipse, 240., 160.),
        Tool::Note => (Kind::Note, 260., 180.),
        Tool::Text => (Kind::Text, 280., 80.),
        Tool::Frame => (Kind::Frame, 1040., 760.),
        Tool::Page => (Kind::Page, 1040., 760.),
        Tool::Swatch => (Kind::Swatch, 240., 330.),
        Tool::Chip => (Kind::Chip, 200., 56.),
        Tool::Table => (Kind::Table, 540., 144.),
        Tool::Draw => (Kind::Path, 1., 1.),
        Tool::Connector => (Kind::Connector, 1., 1.),
        Tool::Sticker => (Kind::Sticker, 160., 160.),
        Tool::Eyedropper => (Kind::Swatch, 1., 1.),
    };
    let mut item: Node = serde_json::from_value(serde_json::json!({
        "id": "", "kind": "note", "x": 0, "y": 0, "width": 260, "height": 160,
        "rotation": 0, "opacity": 1, "z": 0, "locked": false, "name": "",
        "fill": "#fff0b3", "stroke": "transparent", "strokeWidth": 0, "text": "",
        "fontSize": 24, "points": [], "asset": null, "url": null, "comment": ""
    })).expect("the note template is valid");
    item.kind = kind;
    item.x = at[0] - width * scale / 2.;
    item.y = at[1] - height * scale / 2.;
    item.width = width * scale;
    item.height = height * scale;
    item.name = format!("{kind:?}");
    item.fill = "#e2eaff".into();
    item.stroke = "#2458d3".into();
    item.stroke_width = 2. * scale;
    item.font_size = 22.;
    match kind {
        Kind::Text | Kind::Note => {
            item.text = if kind == Kind::Text { tr("Add your thoughts") } else { tr("Your next idea") }.into_owned();
            item.fill = if kind == Kind::Text { "#e0e1e2" } else { "#fff0b3" }.into();
            item.stroke_width = 0.;
            item.text_scale = scale;
            item.text_box = Some([width, height]);
        }
        Kind::Frame | Kind::Page => {
            item.name = if kind == Kind::Page {
                trf("Page {n}", &[("n", &(pages + 1).to_string())])
            } else {
                tr("Frame").into_owned()
            };
            item.fill = if kind == Kind::Page { PAGE_FILL } else { "transparent" }.into();
            item.stroke = "#a3aebe".into();
        }
        Kind::Swatch => {
            item.fill = "#9fceff".into();
            item.name = tr("Colour swatch").into_owned();
            item.font_size = 9.5 * width / 62. * scale;
        }
        Kind::Chip => {
            item.text = "#tag".into();
            item.stroke_width = 0.;
            item.font_size = (22. * scale).min(4096.);
        }
        Kind::Table => {
            item.name.clear();
            item.fill = "#ffffff".into();
            item.stroke = "#cfd6e2".into();
            item.stroke_width = scale.max(1.);
            item.font_size = (16. * scale).min(4096.);
            item.table = Some(ref_editor::Table {
                columns: vec![180. * scale; 3],
                heights: vec![48. * scale; 3],
                rows: vec![vec![ref_editor::Cell { text: String::new(), fill: None }; 3]; 3],
                header_row: false,
                header_col: false,
            });
        }
        _ => {}
    }
    Some(item)
}

/// Keep placed items visible across the supported zoom range.
pub fn spawn_scale(zoom: f64) -> f64 {
    if !zoom.is_finite() || zoom <= 0. {
        1.
    } else if zoom < 0.75 {
        (0.75 / zoom).min(50.)
    } else if zoom > 2.5 {
        (2. / zoom).max(0.05)
    } else {
        1.
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, ALL, Tool, spawn_scale, place};

    #[test]
    fn placement_defaults_have_visible_content() {
        for tool in ALL.into_iter().filter(|t| !matches!(t, Tool::Select | Tool::Hand)) {
            for zoom in [0.02, 1., 8.] {
                let item = place(tool, [400., 300.], zoom, 2).unwrap();
                let scale = spawn_scale(zoom);
                assert!(item.width > 0. && item.height > 0.);
                assert!((item.x + item.width / 2. - 400.).abs() < 0.001);
                assert!((item.y + item.height / 2. - 300.).abs() < 0.001);
                match item.kind {
                    Kind::Text | Kind::Note => {
                        assert!(!item.text.is_empty());
                        assert_eq!(item.font_size, 22.);
                        assert_eq!(item.text_scale, scale);
                        assert_eq!(item.text_box.unwrap()[0] * scale, item.width);
                    }
                    Kind::Chip => {
                        assert_eq!(item.text, "#tag");
                        assert_eq!(item.font_size, 22. * scale);
                    }
                    Kind::Swatch => assert!(!item.name.is_empty()),
                    Kind::Page => assert_eq!(item.name, "Page 3"),
                    Kind::Table => {
                        let table = item.table.unwrap();
                        assert_eq!(table.columns.iter().sum::<f64>(), item.width);
                        assert_eq!(table.heights.iter().sum::<f64>(), item.height);
                        assert_eq!(table.rows.len(), table.heights.len());
                        assert!(table.rows.iter().all(|r| r.len() == table.columns.len()));
                    }
                    _ => assert!(item.stroke_width > 0.),
                }
            }
        }
        assert!(place(Tool::Select, [0., 0.], 1., 0).is_none());
        assert!(place(Tool::Hand, [0., 0.], 1., 0).is_none());
    }

    #[test]
    fn spawn_scale_matches_studio_limits() {
        assert_eq!(spawn_scale(f64::NAN), 1.);
        assert_eq!(spawn_scale(0.), 1.);
        assert_eq!(spawn_scale(0.001), 50.);
        assert_eq!(spawn_scale(0.5), 1.5);
        assert_eq!(spawn_scale(0.75), 1.);
        assert_eq!(spawn_scale(2.5), 1.);
        assert_eq!(spawn_scale(4.), 0.5);
        assert_eq!(spawn_scale(100.), 0.05);
    }

    #[test]
    fn parse_tool_defaults_json_isolates_invalid_slots_and_normalizes_colors() {
        let raw = r##"{
            "shape:rectangle": {
                "strokeColor": " #ABC ",
                "fillColor": "NONE",
                "textColor": "not-a-color",
                "strokeWidth": 999.0,
                "strokeStyle": "dashed"
            },
            "shape:broken": {
                "strokeStyle": "unknown-future-style",
                "strokeWidth": 4.0
            },
            "shape:star": {
                "strokeColor": "invalid",
                "fillColor": "#0f0",
                "shapePoints": 99
            }
        }"##;
        let parsed = super::parse_tool_defaults_json(raw);
        assert!(!parsed.contains_key("shape:broken"), "malformed slot is skipped without dropping siblings");
        let rect = parsed.get("shape:rectangle").expect("valid rectangle slot survives");
        assert_eq!(rect.stroke_color.as_deref(), Some("#aabbcc"));
        assert_eq!(rect.fill_color, None);
        assert_eq!(rect.text_color, None);
        assert_eq!(rect.stroke_width, 256.0);
        assert_eq!(rect.stroke_style, ref_editor::StrokeStyle::Dashed);

        let star = parsed.get("shape:star").expect("valid star slot survives");
        assert_eq!(star.stroke_color.as_deref(), Some("#2458d3"), "invalid stroke color falls back to slot default");
        assert_eq!(star.fill_color.as_deref(), Some("#00ff00"));
        assert_eq!(star.shape_points, 24);
    }

    #[test]
    fn pen_style_and_width_write_all_three_slots_and_the_pen_width_setting() {
        use super::{LINE_WIDTH_PRESETS, PEN_SLOTS, PenStyle, PenWidth};
        use crate::{Action, Core, Event};
        use ref_editor::{LineEnd, StrokeStyle};
        #[derive(Clone)]
        struct NullStore;
        impl crate::Store for NullStore {
            fn read(&self, _: &str) -> Option<Vec<u8>> { None }
            fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
        }
        let mut core = Core::new(Box::new(NullStore), 1);
        core.dispatch(Event::Open(crate::doc::Board::from_items("B", vec![], 1).unwrap()), &Default::default());
        let state = core.ui_state(false, false);
        for (style, st, head) in [
            (PenStyle::Dotted, StrokeStyle::Dotted, LineEnd::None),
            (PenStyle::Arrow, StrokeStyle::Solid, LineEnd::Arrow),
            (PenStyle::Solid, StrokeStyle::Solid, LineEnd::None),
        ] {
            core.dispatch(Event::Run(Action::PenStyle(style)), &state);
            for slot in PEN_SLOTS {
                let d = core.defaults_for_slot(slot);
                assert_eq!((d.stroke_style, d.end_head), (st, head), "{slot} {style:?}");
            }
        }
        for width in PenWidth::ALL {
            core.dispatch(Event::Run(Action::PenWidth(width)), &state);
            assert_eq!(core.pen_width(), width.stroke_width());
            for slot in PEN_SLOTS {
                assert_eq!(core.defaults_for_slot(slot).stroke_width, width.stroke_width(), "{slot}");
            }
            assert!(LINE_WIDTH_PRESETS.contains(&width.stroke_width()));
        }
    }
}
