//! Portable editor document. No UI, IO, media bytes or playback clocks in the CRDT.
//! A new namespace/version prevents legacy apps from silently dropping media nodes.
use anyhow::{Result, ensure};
use loro::{ExportMode, LoroDoc, LoroMap, LoroValue, ToJson, ValueOrContainer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

mod undo;

pub const VERSION: u32 = 2;
/// Minimum reader version of a board that has ever held a `linkedImage` descriptor.
pub const LINKED_VERSION: u32 = 3;
/// A write this large is packed right away instead of staying in working memory.
const BULK_ITEMS: usize = 1000;
const GROUPS: &str = "studio:groups";
const GROUP_FILLS: &str = "studio:groupFills";
/// Side map `group_id -> "true"` for locked groups; `GroupRecord` stays frozen for released readers.
const GROUP_LOCKS: &str = "studio:groupLocks";
/// Side map `child_id -> parent_id` for item parenting; `parentId` never enters `studio:item:<id>`.
const PARENTS: &str = "studio:parents";
/// Keep tag shapes out of the strict item records that older readers deserialize.
const TAG_SHAPES: &str = "studio:tagShapes";
const TAG_SHAPE_KEY: &str = "tagShape";
/// Side map used only for empty-semantics endorsing commits (signing over current DAG frontiers).
const ENDORSE: &str = "studio:endorse";
/// Side map `asset hash -> "<blur>"` or `"<blur> <hash of a small copy>"`; older readers skip it, and this one skips
/// further words.
const SMALL: &str = "studio:small";
/// Undo depth used until `Editor::set_undo_limit` is called.
pub const DEFAULT_UNDO_LIMIT: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextRun {
    pub len: u32,
    pub size: f64,
    pub color: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub font: String,
    pub weight: u16,
    pub spacing: f64,
    pub highlight: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextPara {
    pub align: u8,
    pub top: f64,
    pub bottom: f64,
    pub indent: f64,
    pub line_height: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TextFormat {
    pub runs: Vec<TextRun>,
    pub paras: Vec<TextPara>,
    pub padding: [f64; 2],
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Cell { pub text: String, pub fill: Option<String> }
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Table {
    pub columns: Vec<f64>,
    pub heights: Vec<f64>,
    pub rows: Vec<Vec<Cell>>,
    #[serde(default)]
    pub header_row: bool,
    #[serde(default)]
    pub header_col: bool,
}
/// Alternating-colour style for a table, stored as an optional top-level `Node` field
/// so Beta 10/11 peers (whose `Table` rejects unknown keys) strip it cleanly on read.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TableStyle {
    /// Header row background colour (`#rrggbb`).
    pub header: String,
    /// First alternating body row colour (`#rrggbb`).
    pub band1: String,
    /// Second alternating body row colour (`#rrggbb`).
    pub band2: String,
    /// Optional footer row background colour (`#rrggbb`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    /// Cell grid border colour (`#rrggbb`).
    pub border: String,
    /// Whether the last row uses footer styling.
    #[serde(default, skip_serializing_if = "is_false")]
    pub footer_row: bool,
}
fn one() -> f64 { 1. }
/// How a path or shape outline is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum StrokeStyle {
    #[default]
    Solid,
    Dashed,
    Dotted,
    Sketchy,
}
fn is_default_stroke_style(s: &StrokeStyle) -> bool { *s == StrokeStyle::Solid }
/// Parametric shape of a bounded item. The node keeps `kind` `Rectangle` or `Ellipse` so older peers still load it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShapeKind {
    Rectangle,
    RoundedRect,
    Ellipse,
    SpeechBubble,
    Star,
    Polygon,
}
/// Outline of a non-destructive image crop. `Ellipse` is inscribed in `Node::crop`; `Lasso` adds
/// `Node::crop_mask` in normalized crop coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CropShape {
    #[default]
    Rect,
    Ellipse,
    Lasso,
}
fn is_default_crop_shape(s: &CropShape) -> bool { *s == CropShape::Rect }
/// Non-destructive colour adjustment of an image. Every field defaults to the identity transfer
/// function, and the whole struct is optional on [`Node`], so boards that never use it stay unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAdjust {
    /// Exposure in stops (`-1.0..=1.0` maps to `-2..=+2` stops).
    #[serde(default)]
    pub exposure: f32,
    /// Contrast (`-1.0..=1.0`).
    #[serde(default)]
    pub contrast: f32,
    /// Highlight lift/crush (`-1.0..=1.0`).
    #[serde(default)]
    pub highlights: f32,
    /// Shadow lift/crush (`-1.0..=1.0`).
    #[serde(default)]
    pub shadows: f32,
    /// Saturation (`-1.0..=1.0`).
    #[serde(default)]
    pub saturation: f32,
    /// Colour temperature (`-1.0..=1.0`, cool to warm).
    #[serde(default)]
    pub temperature: f32,
    /// Green to magenta tint (`-1.0..=1.0`).
    #[serde(default)]
    pub tint: f32,
    /// Sepia strength (`0.0..=1.0`).
    #[serde(default)]
    pub sepia: f32,
    /// Unsharp-mask strength (`-1.0..=1.0`).
    #[serde(default)]
    pub sharpness: f32,
    /// Black level (`0.0..=1.0`, default `0.0`).
    #[serde(default)]
    pub levels_black: f32,
    /// Mid-tone gamma position (`0.05..=0.95`, default `0.5`).
    #[serde(default = "default_levels_mid")]
    pub levels_mid: f32,
    /// White level (`0.0..=1.0`, default `1.0`).
    #[serde(default = "default_levels_white")]
    pub levels_white: f32,
}
fn default_levels_mid() -> f32 { 0.5 }
fn default_levels_white() -> f32 { 1.0 }
impl Default for ImageAdjust {
    fn default() -> Self {
        Self {
            exposure: 0.0, contrast: 0.0, highlights: 0.0, shadows: 0.0, saturation: 0.0,
            temperature: 0.0, tint: 0.0, sepia: 0.0, sharpness: 0.0,
            levels_black: 0.0, levels_mid: 0.5, levels_white: 1.0,
        }
    }
}
impl ImageAdjust {
    /// Whether this adjustment leaves every pixel unchanged.
    pub fn is_identity(&self) -> bool {
        self.exposure == 0.0
            && self.contrast == 0.0
            && self.highlights == 0.0
            && self.shadows == 0.0
            && self.saturation == 0.0
            && self.temperature == 0.0
            && self.tint == 0.0
            && self.sepia == 0.0
            && self.sharpness == 0.0
            && self.levels_black == 0.0
            && self.levels_mid == 0.5
            && self.levels_white == 1.0
    }
    /// Clamp every field to its documented range and keep `levels_black < levels_white` by at least
    /// `0.01`, mapping non-finite values to the identity value. The UI applies this on every drag.
    pub fn clamped(self) -> Self {
        let finite = |v: f32, min: f32, max: f32, default: f32| {
            if v.is_finite() { v.clamp(min, max) } else { default }
        };
        let levels_black = finite(self.levels_black, 0.0, 0.99, 0.0);
        Self {
            exposure: finite(self.exposure, -1.0, 1.0, 0.0),
            contrast: finite(self.contrast, -1.0, 1.0, 0.0),
            highlights: finite(self.highlights, -1.0, 1.0, 0.0),
            shadows: finite(self.shadows, -1.0, 1.0, 0.0),
            saturation: finite(self.saturation, -1.0, 1.0, 0.0),
            temperature: finite(self.temperature, -1.0, 1.0, 0.0),
            tint: finite(self.tint, -1.0, 1.0, 0.0),
            sepia: finite(self.sepia, 0.0, 1.0, 0.0),
            sharpness: finite(self.sharpness, -1.0, 1.0, 0.0),
            levels_black,
            levels_mid: finite(self.levels_mid, 0.05, 0.95, 0.5),
            levels_white: finite(self.levels_white, levels_black + 0.01, 1.0, 1.0),
        }
    }
    /// Stable content key (`""` is never returned here; callers omit identity adjustments).
    pub fn key(&self) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(96);
        for v in self.parameters() {
            let _ = write!(out, "{:08x}", v.to_bits());
        }
        out
    }
    /// Image adjustment parameters in canvas frame order.
    pub fn parameters(&self) -> [f32; 12] {
        [
            self.exposure, self.contrast, self.highlights, self.shadows, self.saturation,
            self.temperature, self.tint, self.sepia, self.sharpness,
            self.levels_black, self.levels_mid, self.levels_white,
        ]
    }
}
fn is_none_or_identity_adjust(adj: &Option<ImageAdjust>) -> bool {
    adj.as_ref().is_none_or(ImageAdjust::is_identity)
}
/// Resolved outline parameters for a variable-width ink stroke.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Ink {
    pub thinning: f32,
    pub smoothing: f32,
    pub taper_start: f32,
    pub taper_end: f32,
}

/// Link-mode descriptor of an image item: the item's `asset` is the original's hash, this holds the
/// bounded preview and the random binding that selects the board-local `links.json` entry. Never a path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkedImage {
    /// Hash of the original bytes; must equal the item's `asset` or the descriptor is stale.
    pub for_asset: String,
    /// Hash of the encoded preview.
    pub preview: String,
    /// Fresh random identifier of this link's local entry.
    pub binding: String,
}
/// Lowercase 64-digit hex content hash.
pub fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// What stands in for a picture until its original is here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SmallPicture<'a> {
    /// Blur of the picture: `thumbhash` bytes in base64.
    pub look: &'a str,
    /// Hash of a small copy, where the original is heavy enough to need one.
    pub file: Option<&'a str>,
}

impl<'a> SmallPicture<'a> {
    /// Read what the document holds: `"<blur>"` or `"<blur> <hash>"`.
    pub fn parse(text: &'a str) -> Self {
        let mut words = text.split(' ');
        Self { look: words.next().unwrap_or_default(), file: words.next().filter(|file| valid_hash(file)) }
    }
}

/// Binding syntax emitted by the board's ID generator.
pub fn valid_binding(id: &str) -> bool {
    id.split_once('-').is_some_and(|(seed, counter)| {
        seed.len() == 16
            && seed.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && (counter == "0" || !counter.starts_with('0'))
            && counter.bytes().all(|b| b.is_ascii_digit())
            && counter.parse::<u64>().is_ok()
    })
}

impl LinkedImage {
    /// Validate the descriptor independently of the item's winning asset field.
    pub fn validate(&self, kind: Kind) -> Result<()> {
        ensure!(matches!(kind, Kind::Image | Kind::Gif), "Invalid linked image");
        self.validate_fields()
    }

    fn validate_fields(&self) -> Result<()> {
        ensure!(
            valid_hash(&self.for_asset)
                && valid_hash(&self.preview)
                && valid_binding(&self.binding),
            "Invalid linked image"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub kind: Kind,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation: f64,
    pub opacity: f64,
    pub z: f64,
    pub locked: bool,
    pub name: String,
    pub fill: String,
    pub stroke: String,
    pub stroke_width: f64,
    pub text: String,
    pub font_size: f64,
    pub points: Vec<[f64; 2]>,
    pub asset: Option<String>,
    pub url: Option<String>,
    pub comment: String,
    #[serde(default)]
    pub crop: Option<[f64; 4]>,
    #[serde(default)]
    pub flip_x: bool,
    #[serde(default)]
    pub flip_y: bool,
    #[serde(default)]
    pub grayscale: bool,
    #[serde(default)]
    pub text_color: Option<String>,
    #[serde(default)]
    pub text_format: Option<TextFormat>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub start_binding: Option<String>,
    #[serde(default)]
    pub end_binding: Option<String>,
    #[serde(default = "one")]
    pub text_scale: f64,
    #[serde(default)]
    pub text_box: Option<[f64; 2]>,
    #[serde(default)]
    pub compact: bool,
    #[serde(default)]
    pub free_ratio: bool,
    #[serde(default)]
    pub nearest: bool,
    #[serde(default)]
    pub show_label: bool,
    #[serde(default)]
    pub rounded: bool,
    #[serde(default)]
    pub shadow: bool,
    #[serde(default)]
    pub table: Option<Table>,
    #[serde(default)]
    pub sticker: Option<String>,
    #[serde(default)]
    pub hidden: bool,
    /// Line ends of a connector or straight line; `None` = the kind's default (see [`Node::heads`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_head: Option<LineEnd>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_head: Option<LineEnd>,
    /// Text or note drawn at a constant size on screen whatever the zoom (a label); absent in older boards.
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_screen_size: bool,
    /// Alternating-colour style for a table; absent in older boards and stripped by Beta 10/11 peers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_style: Option<TableStyle>,
    /// Outline style; `Solid` is omitted.
    #[serde(default, skip_serializing_if = "is_default_stroke_style")]
    pub stroke_style: StrokeStyle,
    /// Parametric shape (on a `Rectangle` or `Ellipse` item); `None` = the kind's own shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<ShapeKind>,
    /// Shape of a tag. Older documents omit this and render a pill.
    #[serde(default, skip_serializing_if = "TagShape::is_pill")]
    pub tag_shape: TagShape,
    /// Corner radius in item units; `None` = 16 when rounded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corner_radius: Option<f64>,
    /// Star or polygon point count; `None` = 5 for a star, 6 for a polygon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape_points: Option<u8>,
    /// Star inner/outer radius ratio; `None` = 0.45.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape_ratio: Option<f64>,
    /// Speech-bubble tail tip in item-local normalized coordinates; `None` = `[0.25, 1.25]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<[f64; 2]>,
    /// Translucent highlighter stroke on a path; `false` is omitted.
    #[serde(default, skip_serializing_if = "is_false")]
    pub highlighter: bool,
    /// Per-point pressure samples (`0..=255`) of a pen stroke; `None` = uniform width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressures: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ink: Option<Ink>,
    /// Outline of the image crop; `Rect` is omitted.
    #[serde(default, skip_serializing_if = "is_default_crop_shape")]
    pub crop_shape: CropShape,
    /// Freehand lasso outline normalized inside `crop`; only used when `crop_shape` is `Lasso`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_mask: Option<Vec<[f64; 2]>>,
    /// Non-destructive colour adjustments of an image; `None`/identity is omitted from the document.
    #[serde(default, skip_serializing_if = "is_none_or_identity_adjust")]
    pub adjust: Option<ImageAdjust>,
    /// Link mode of an image; `None` = embedded. Left out of the document while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_image: Option<LinkedImage>,
    /// Parent item (PureRef item parenting). Kept in clipboard/transfer/`.mir` JSON, but stored in the
    /// `studio:parents` side map, never in the item's own Loro map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}
fn is_false(b: &bool) -> bool { !*b }
/// Fields newer than Beta 7 that are left out of the doc while unset, so items that don't use them
/// stay readable by Beta 7 (its `Node` rejects unknown keys). Unsetting one deletes its key.
const OPTIONAL_KEYS: [&str; 18] = [
    "startHead", "endHead", "keepScreenSize", "tableStyle",
    "strokeStyle", "shape", "cornerRadius", "shapePoints", "shapeRatio", "tail",
    "highlighter", "pressures", "ink", "cropShape", "cropMask", "adjust",
    "linkedImage", TAG_SHAPE_KEY,
];
/// Every key this build's `Node` reads.
fn node_keys() -> &'static HashSet<String> {
    static KEYS: std::sync::OnceLock<HashSet<String>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let mut node: Node = serde_json::from_value(serde_json::json!({"id":"k","kind":"rectangle","x":0,"y":0,
            "width":1,"height":1,"rotation":0,"opacity":1,"z":0,"locked":false,"name":"","fill":"","stroke":"",
            "strokeWidth":0,"text":"","fontSize":1,"points":[],"asset":null,"url":null,"comment":""}))
        .expect("node template");
        (node.start_head, node.end_head, node.keep_screen_size) = (Some(LineEnd::None), Some(LineEnd::None), true);
        (node.stroke_style, node.shape, node.corner_radius) = (StrokeStyle::Dashed, Some(ShapeKind::Star), Some(0.));
        node.tag_shape = TagShape::Label;
        (node.shape_points, node.shape_ratio, node.tail) = (Some(5), Some(0.45), Some([0., 0.]));
        (node.highlighter, node.pressures, node.crop_shape) = (true, Some(vec![128]), CropShape::Ellipse);
        node.crop_mask = Some(vec![[0., 0.], [1., 0.], [1., 1.]]);
        node.ink = Some(Ink::default());
        node.adjust = Some(ImageAdjust { exposure: 0.5, ..Default::default() });
        node.linked_image = Some(LinkedImage { for_asset: "a".into(), preview: "b".into(), binding: "c".into() });
        node.parent_id = Some("p".into());
        node.table_style = Some(TableStyle {
            header: "#ffffff".into(),
            band1: "#ffffff".into(),
            band2: "#ffffff".into(),
            footer: None,
            border: "#cfd6e2".into(),
            footer_row: false,
        });
        serde_json::to_value(node).expect("node keys").as_object().expect("object").keys().cloned().collect()
    })
}

/// Decoration drawn at one end of a connector or line.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum LineEnd {
    #[default]
    None,
    Arrow,
    Dot,
    Bar,
}
impl LineEnd {
    pub const ALL: [LineEnd; 4] = [LineEnd::None, LineEnd::Arrow, LineEnd::Dot, LineEnd::Bar];
    pub fn key(self) -> &'static str {
        match self { Self::None => "none", Self::Arrow => "arrow", Self::Dot => "dot", Self::Bar => "bar" }
    }
    pub fn from_key(key: &str) -> Option<Self> { Self::ALL.into_iter().find(|e| e.key() == key) }
}
impl Node {
    /// Resolved `[start, end]` heads. Boards saved before heads existed had connectors with an
    /// end arrow, so an unset connector end still reads as `Arrow`.
    pub fn heads(&self) -> [LineEnd; 2] {
        let default_end = if self.kind == Kind::Connector { LineEnd::Arrow } else { LineEnd::None };
        [self.start_head.unwrap_or_default(), self.end_head.unwrap_or(default_end)]
    }
    /// Whether this path is closed: three or more points whose last lies within 1 unit of the first.
    pub fn is_closed_path(&self) -> bool {
        if self.kind != Kind::Path || self.ink.is_some() || self.points.len() < 3 {
            return false;
        }
        let (first, last) = (self.points[0], self.points[self.points.len() - 1]);
        (first[0] - last[0]).hypot(first[1] - last[1]) <= 1.0
    }
    /// Whether this item can carry line ends: a connector or an open path of two or more points,
    /// excluding highlighter strokes and variable-width pressure ribbons.
    pub fn has_heads(&self) -> bool {
        self.kind == Kind::Connector
            || (self.kind == Kind::Path
                && self.points.len() >= 2
                && !self.is_closed_path()
                && !self.highlighter
                && self.pressures.is_none()
                && self.ink.is_none())
    }
    /// Stable cache key of the active colour adjustments (`""` when none or identity), used to key
    /// exported image data URLs without hashing floats.
    pub fn adjust_key(&self) -> String {
        match self.adjust {
            Some(adjust) if !adjust.is_identity() => adjust.key(),
            _ => String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TagShape {
    #[default]
    Pill,
    Label,
    Flag,
    Dot,
    Outline,
}

impl TagShape {
    fn is_pill(&self) -> bool {
        *self == Self::Pill
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Rectangle,
    Ellipse,
    Path,
    Connector,
    Text,
    Note,
    Image,
    Gif,
    Video,
    Embed,
    Frame,
    Page,
    Swatch,
    Chip,
    Sticker,
    Table,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Group {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<String>,
    /// Stored in the `studio:groupLocks` side map.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
}

/// The record read by released builds. Keep its serialized keys frozen.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupRecord {
    #[serde(default)]
    name: String,
    #[serde(default)]
    parent: Option<String>,
}

impl GroupRecord {
    fn with_fill(self, fill: Option<String>) -> Group {
        Group {
            name: self.name,
            parent: self.parent,
            fill,
            locked: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Source {
    pub asset: String,
    pub name: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    pub version: u32,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub comment: String,
    pub items: Vec<Node>,
    #[serde(default)]
    pub groups: BTreeMap<String, Group>,
    pub sources: Vec<Source>,
    pub undo: bool,
    pub redo: bool,
}

/// Small edit response. Undo/redo can affect arbitrary fields, so they return a full view.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delta {
    pub items: Vec<Node>,
    pub deleted: Vec<String>,
    #[serde(default)]
    pub groups: BTreeMap<String, Group>,
    #[serde(default)]
    pub deleted_groups: Vec<String>,
    pub title: String,
    #[serde(default)]
    pub comment: String,
    pub sources: Vec<Source>,
    pub undo: bool,
    pub redo: bool,
    /// Items or board fields undo/redo left alone because someone else changed them.
    #[serde(default)]
    pub kept: usize,
    pub board: Option<View>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Command {
    Put {
        items: Vec<Node>,
    },
    /// Insert items and the group records they belong to as one checked unit: limits, group cycles
    /// and every item are validated before the first write, then the whole bundle is one undo step
    /// and one delta. Used to copy a selection between boards.
    PutBundle {
        #[serde(default)]
        groups: BTreeMap<String, Group>,
        items: Vec<Node>,
    },
    Patch {
        ids: Vec<String>,
        fields: serde_json::Map<String, Value>,
    },
    Delete {
        ids: Vec<String>,
    },
    PutGroups {
        groups: BTreeMap<String, Group>,
    },
    DeleteGroups {
        ids: Vec<String>,
    },
    Rename {
        title: String,
    },
    Comment {
        comment: String,
    },
    AttachSource {
        source: Source,
    },
    Undo,
    Redo,
}

fn read<T: serde::de::DeserializeOwned>(map: &LoroMap, key: &str) -> Result<T> {
    let v = map
        .get(key)
        .ok_or_else(|| anyhow::anyhow!("Missing {key}"))?
        .get_deep_value()
        .to_json_value();
    Ok(serde_json::from_str(
        v.as_str().ok_or_else(|| anyhow::anyhow!("Invalid {key}"))?,
    )?)
}
fn write<T: Serialize>(map: &LoroMap, key: &str, value: &T) -> Result<()> {
    let text = serde_json::to_string(value)?;
    if map.get(key).map(|v| v.get_deep_value().to_json_value()) != Some(Value::String(text.clone()))
    {
        map.insert(key, text)?;
    }
    Ok(())
}
/// Whether `id` is a well-formed item or group id.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn validate(n: &Node) -> Result<()> {
    ensure!(valid_id(&n.id), "Invalid item ID");
    ensure!(n.tag_shape.is_pill() || n.kind == Kind::Chip, "Tag shape requires a tag");
    if let Some(parent) = &n.parent_id {
        ensure!(valid_id(parent) && *parent != n.id, "Invalid parent item");
    }
    ensure!(
        [
            n.x,
            n.y,
            n.width,
            n.height,
            n.rotation,
            n.opacity,
            n.stroke_width,
            n.font_size
        ]
        .iter()
        .all(|v| v.is_finite() && v.abs() <= 1e8),
        "Invalid geometry"
    );
    ensure!(
        n.z.is_finite() && n.z.abs() <= 9_007_199_254_740_991.,
        "Invalid stacking order"
    );
    ensure!(
        n.width > 0.
            && n.height > 0.
            && (0. ..=1.).contains(&n.opacity)
            && n.font_size > 0.
            && n.font_size <= 4096.
            && (0. ..=4096.).contains(&n.stroke_width),
        "Invalid dimensions or style"
    );
    ensure!(
        n.points.len() <= 100_000
            && n.points
                .iter()
                .flatten()
                .all(|v| v.is_finite() && v.abs() <= 1e8),
        "Invalid path"
    );
    ensure!(
        n.text.len() <= 1_000_000 && n.name.len() <= 4096 && n.comment.len() <= 100_000,
        "Item text too large"
    );
    ensure!(n.text_scale.is_finite() && n.text_scale > 0. && n.text_scale <= 1e6, "Invalid text scale");
    if let Some(b) = n.text_box {
        // A zero height is the explicit "wrap to width" mode. The width
        // still has to be positive, while the layout engine resolves the
        // actual height from the text and font metrics.
        ensure!(b[0].is_finite() && b[0] > 0. && b[0] <= 1e8, "Invalid text box");
        ensure!(b[1].is_finite() && b[1] >= 0. && b[1] <= 1e8, "Invalid text box");
    }
    if let Some(t) = &n.table {
        ensure!(!t.columns.is_empty() && t.columns.len() <= 100 && !t.heights.is_empty() && t.heights.len() <= 1000 && t.rows.len() == t.heights.len(), "Invalid table dimensions");
        ensure!(t.columns.iter().chain(&t.heights).all(|x| x.is_finite() && *x >= 1. && *x <= 1e6), "Invalid cell size");
        ensure!(t.rows.iter().all(|r| r.len() == t.columns.len() && r.iter().all(|c| c.text.len() <= 10000 && c.fill.as_ref().is_none_or(|s| s.len()==7 && s.starts_with('#') && s[1..].bytes().all(|b|b.is_ascii_hexdigit())))), "Invalid table cell");
    }
    if let Some(st) = &n.table_style {
        for c in [&st.header, &st.band1, &st.band2, &st.border].into_iter().chain(st.footer.iter()) {
            ensure!(
                c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid table style color"
            );
        }
    }
    if let Some(c) = n.crop {
        ensure!(
            c.iter().all(|v| v.is_finite())
                && c[0] >= 0.
                && c[1] >= 0.
                && c[2] > 0.
                && c[3] > 0.
                && c[0] + c[2] <= 1.000001
                && c[1] + c[3] <= 1.000001,
            "Invalid image crop"
        );
    }
    if let Some(fmt) = &n.text_format {
        ensure!(
            fmt.runs.len() <= 10000
                && fmt.paras.len() <= 10000
                && fmt
                    .padding
                    .iter()
                    .all(|x| x.is_finite() && *x >= 0. && *x <= 1e6),
            "Invalid text formatting"
        );
        for r in &fmt.runs {
            ensure!(
                r.size.is_finite()
                    && r.size > 0.
                    && r.size <= 4096.
                    && r.font.len() <= 256
                    && r.spacing.is_finite()
                    && r.spacing.abs() <= 4096.
                    && r.weight <= 1000,
                "Invalid text run"
            );
        }
        for p in &fmt.paras {
            ensure!(
                p.align <= 3
                    && [p.top, p.bottom, p.indent, p.line_height]
                        .iter()
                        .all(|x| x.is_finite() && x.abs() <= 1e6),
                "Invalid paragraph"
            );
        }
    }
    for c in [&n.fill, &n.stroke]
        .into_iter()
        .chain(n.text_color.iter())
        .chain(
            n.text_format
                .iter()
                .flat_map(|f| f.runs.iter())
                .flat_map(|r| std::iter::once(&r.color).chain(r.highlight.iter())),
        )
    {
        ensure!(
            c == "transparent"
                || ([7, 9].contains(&c.len())
                    && c.starts_with('#')
                    && c[1..].bytes().all(|b| b.is_ascii_hexdigit())),
            "Invalid color"
        );
    }
    for id in [&n.group, &n.start_binding, &n.end_binding]
        .into_iter()
        .flatten()
    {
        ensure!(
            valid_id(id) && id != &n.id,
            "Invalid group or connector binding"
        );
    }
    if let Some(r) = n.corner_radius {
        ensure!(r.is_finite() && (0.0..=2048.0).contains(&r), "Invalid corner radius");
    }
    if let Some(p) = n.shape_points {
        ensure!((3..=24).contains(&p), "Invalid shape point count");
    }
    if let Some(r) = n.shape_ratio {
        ensure!(r.is_finite() && (0.1..=0.9).contains(&r), "Invalid shape ratio");
    }
    if let Some(t) = n.tail {
        ensure!(t.iter().all(|v| v.is_finite() && (-3.0..=4.0).contains(v)), "Invalid speech-bubble tail");
    }
    if n.shape.is_some() {
        ensure!(matches!(n.kind, Kind::Rectangle | Kind::Ellipse), "A shape needs a rectangle or ellipse item");
    }
    if n.highlighter {
        ensure!(n.kind == Kind::Path, "A highlighter needs a path item");
    }
    if let Some(pressures) = &n.pressures {
        ensure!(
            pressures.len() == n.points.len() && pressures.len() <= 16_384,
            "Invalid pressure samples"
        );
    }
    if let Some(ink) = n.ink {
        ensure!(
            n.kind == Kind::Path
                && !n.highlighter
                && n.stroke_style == StrokeStyle::Solid
                && n.heads() == [LineEnd::None; 2],
            "Ink needs a solid path without line heads"
        );
        ensure!(
            (0.0..=1.0).contains(&ink.thinning)
                && (0.0..=1.0).contains(&ink.smoothing)
                && (0.0..=64.0).contains(&ink.taper_start)
                && (0.0..=64.0).contains(&ink.taper_end),
            "Invalid ink parameters"
        );
    }
    if let Some(mask) = &n.crop_mask {
        ensure!(
            (3..=4096).contains(&mask.len())
                && mask
                    .iter()
                    .all(|p| p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))),
            "Invalid crop mask"
        );
    }
    if let Some(adj) = &n.adjust {
        let in_range = |v: f32, lo: f32, hi: f32| v.is_finite() && (lo..=hi).contains(&v);
        ensure!(
            in_range(adj.exposure, -1.0, 1.0)
                && in_range(adj.contrast, -1.0, 1.0)
                && in_range(adj.highlights, -1.0, 1.0)
                && in_range(adj.shadows, -1.0, 1.0)
                && in_range(adj.saturation, -1.0, 1.0)
                && in_range(adj.temperature, -1.0, 1.0)
                && in_range(adj.tint, -1.0, 1.0)
                && in_range(adj.sepia, 0.0, 1.0)
                && in_range(adj.sharpness, -1.0, 1.0)
                && in_range(adj.levels_black, 0.0, 1.0)
                && in_range(adj.levels_mid, 0.05, 0.95)
                && in_range(adj.levels_white, 0.0, 1.0),
            "Invalid image adjustment"
        );
        ensure!(adj.levels_black < adj.levels_white, "Invalid image levels");
    }
    if let Some(link) = &n.linked_image {
        link.validate(n.kind)?;
        ensure!(
            n.asset.as_deref() == Some(link.for_asset.as_str()),
            "Invalid linked image"
        );
    }
    if n.kind == Kind::Connector {
        ensure!(n.points.len() == 2, "A connector needs two endpoints");
    }
    if let Some(a) = &n.asset {
        ensure!(valid_id(a), "Invalid asset ID");
    }
    if let Some(url) = &n.url {
        let web = url.starts_with("https://") || url.starts_with("http://");
        // A note link may also open a `.pur`/`.mir` file: `file://` or a local path. Media stays HTTP(S)-only.
        let note_link = n.kind == Kind::Note && valid_note_file_link(url);
        ensure!(url.len() < 8192 && (web || note_link), "Only HTTP(S) media URLs are allowed");
    }
    Ok(())
}

/// `file://` URLs, `.pur`/`.mir` paths and local absolute paths are valid note links.
fn valid_note_file_link(url: &str) -> bool {
    if url.chars().any(char::is_control) {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    let path = lower.strip_prefix("file://").unwrap_or(&lower);
    let local = url.starts_with("file://")
        || url.starts_with('/')
        || url.starts_with("~/")
        || url.starts_with("./")
        || url.starts_with("../")
        || url.as_bytes().get(1..3) == Some(b":\\".as_slice())
        || url.as_bytes().get(1..3) == Some(b":/".as_slice());
    local || path.ends_with(".pur") || path.ends_with(".mir")
}

fn validate_group(id: &str, group: &Group) -> Result<()> {
    ensure!(valid_id(id), "Invalid group ID");
    ensure!(group.name.len() <= 4096, "Group name too large");
    if let Some(parent) = &group.parent {
        ensure!(valid_id(parent) && parent != id, "Invalid parent group");
    }
    if let Some(fill) = &group.fill {
        ensure!(valid_group_fill(fill), "Invalid group fill");
    }
    Ok(())
}

fn valid_group_fill(fill: &str) -> bool {
    [7, 9].contains(&fill.len())
        && fill.starts_with('#')
        && fill[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn visible_group_fill(fill: &str) -> bool {
    fill.len() != 9 || !fill.ends_with("00")
}

fn read_group_fill(map: &LoroMap, id: &str) -> Option<String> {
    let ValueOrContainer::Value(LoroValue::String(raw)) = map.get(id)? else {
        return None;
    };
    serde_json::from_str::<String>(&raw)
        .ok()
        .filter(|fill| valid_group_fill(fill) && visible_group_fill(fill))
}

/// A lock entry counts only when it is the string `"true"`; anything else reads as unlocked.
fn read_group_lock(map: &LoroMap, id: &str) -> bool {
    matches!(map.get(id), Some(ValueOrContainer::Value(LoroValue::String(raw))) if raw.as_str() == "true")
}

fn validate_source(source: &Source) -> Result<()> {
    ensure!(
        source.asset.len() == 64
            && source.asset.bytes().all(|b| b.is_ascii_hexdigit())
            && source.name.len() <= 4096
            && source.warnings.len() <= 100_000
            && source.warnings.iter().all(|w| w.len() <= 100_000),
        "Invalid source attachment"
    );
    Ok(())
}

pub struct Editor {
    doc: LoroDoc,
    history: undo::History,
    kept: usize,
    commit_sub: Option<loro::Subscription>,
}
impl Editor {
    pub fn new(id: &str, title: &str) -> Result<Self> {
        ensure!(valid_id(id), "Invalid board ID");
        let doc = LoroDoc::new();
        doc.set_change_merge_interval(-1);
        let meta = doc.get_map("studio");
        write(&meta, "version", &VERSION)?;
        write(&meta, "id", &id)?;
        write(&meta, "title", &title)?;
        doc.commit();
        Ok(Self::wrap(doc))
    }
    fn wrap(doc: LoroDoc) -> Self {
        doc.set_change_merge_interval(-1);
        Self {
            doc,
            history: undo::History::default(),
            kept: 0,
            commit_sub: None,
        }
    }
    pub fn from_snapshot(bytes: &[u8]) -> Result<Self> {
        Self::from_snapshot_verified(bytes, |_| Ok(()))
    }

    /// Verify the imported document before returning an editor for a remote first snapshot.
    pub fn from_snapshot_verified(bytes: &[u8], verify: impl FnOnce(&LoroDoc) -> Result<()>) -> Result<Self> {
        let doc = LoroDoc::new();
        doc.set_change_merge_interval(-1);
        let status = doc.import(bytes)?;
        if status.pending.as_ref().is_some_and(|p| !p.is_empty()) {
            return Err(MissingHistory.into());
        }
        if doc.get_map("studio").get("id").is_none() && !doc.oplog_vv().is_empty() {
            return Err(MissingHistory.into());
        }
        let editor = Self::wrap(doc);
        editor.view()?;
        verify(&editor.doc)?;
        Ok(editor)
    }
    /// Wrap an existing (possibly shared) document. Call `view()` to validate it.
    pub fn from_doc(doc: LoroDoc) -> Self {
        Self::wrap(doc)
    }
    /// Install a pre-commit hook that returns an optional commit message for each local commit.
    pub fn set_commit_hook(
        &mut self,
        hook: impl Fn(&LoroDoc, &loro::PreCommitCallbackPayload) -> Option<String> + Send + Sync + 'static,
    ) {
        let doc = self.doc.clone();
        self.commit_sub = Some(self.doc.subscribe_pre_commit(Box::new(move |payload| {
            if let Some(msg) = hook(&doc, payload) {
                payload.modifier.set_message(&msg);
            }
            true
        })));
    }
    /// Remove any active pre-commit hook.
    pub fn clear_commit_hook(&mut self) {
        self.commit_sub = None;
    }
    /// Return the board id stored in `studio.id`.
    pub fn doc_id(&self) -> Result<String> {
        read::<String>(&self.doc.get_map("studio"), "id")
    }
    /// Return the committed oplog version vector.
    pub fn oplog_vv(&self) -> loro::VersionVector {
        self.doc.oplog_vv()
    }
    /// Append a no-op endorsing commit referencing all current DAG frontiers without touching undo history.
    pub fn endorse(&mut self, tag: &str) -> Result<()> {
        self.doc.get_map(ENDORSE).insert("at", tag)?;
        self.doc.commit();
        Ok(())
    }
    /// Small copies ([`SmallPicture::parse`]) by the hash of their original.
    pub fn small(&self) -> std::collections::BTreeMap<String, String> {
        let mut out = std::collections::BTreeMap::new();
        self.doc.get_map(SMALL).for_each(|asset, value| {
            let ValueOrContainer::Value(LoroValue::String(raw)) = value else { return };
            if valid_hash(asset) && raw.len() <= 256 { out.insert(asset.to_owned(), raw.to_string()); }
        });
        out
    }
    /// Record small copies without touching undo history.
    pub fn set_small(&mut self, entries: &[(String, String)]) -> Result<()> {
        let map = self.doc.get_map(SMALL);
        for (asset, small) in entries { map.insert(asset, small.as_str())?; }
        self.doc.commit();
        Ok(())
    }
    fn item(&self, id: &str) -> Result<Node> {
        let map = self.doc.get_map(format!("studio:item:{id}"));
        if map.get("linkedImage").is_some() {
            ensure!(self.reader_version()? == LINKED_VERSION, "Linked images require board version 3");
        }
        let mut item = Self::parse_item(map.get_deep_value().to_json_value())?;
        ensure!(item.id == id, "Stored item ID does not match its key");
        item.parent_id = self.parent_of(id);
        if item.kind == Kind::Chip {
            item.tag_shape = read(&self.doc.get_map(TAG_SHAPES), id).unwrap_or_default();
        }
        Ok(item)
    }
    /// Listed items whose stored parent is one of `parents`.
    fn children_of(&self, parents: &[String]) -> Vec<String> {
        let map = self.doc.get_map(PARENTS).get_deep_value().to_json_value();
        let Some(map) = map.as_object() else { return vec![] };
        let mut out: Vec<String> = map
            .iter()
            .filter(|(id, value)| {
                value.as_str().is_some_and(|p| parents.iter().any(|d| d == p))
                    && !parents.iter().any(|d| d == *id)
                    && self.item_listed(id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        out.sort();
        out
    }
    /// The stored parent of `id` before cycle breaking: invalid, self or orphan entries are `None`.
    fn raw_parent_of(&self, id: &str) -> Option<String> {
        let ValueOrContainer::Value(LoroValue::String(raw)) = self.doc.get_map(PARENTS).get(id)? else {
            return None;
        };
        let parent = raw.to_string();
        (valid_id(&parent) && parent != id && self.item_listed(&parent)).then_some(parent)
    }
    /// The parent of `id` as the view reads it. Peer-merged cycles are broken deterministically
    /// (the smallest id of the cycle loses its parent) so the hierarchy is always a forest.
    fn parent_of(&self, id: &str) -> Option<String> {
        let parent = self.raw_parent_of(id)?;
        let mut path = vec![id.to_owned()];
        let mut cur = parent.clone();
        while let Some(next) = self.raw_parent_of(&cur) {
            if let Some(at) = path.iter().position(|p| *p == cur) {
                // `cur` is on a cycle; `id` is only a member when the cycle starts at `id`.
                let cycle = &path[at..];
                let root = cycle.iter().min()?;
                return if at == 0 && root == id { None } else { Some(parent) };
            }
            path.push(cur);
            cur = next;
            if path.len() > 100_001 {
                return None;
            }
        }
        Some(parent)
    }
    /// Whether giving `id` the parent `parent` would close a loop in the stored hierarchy.
    pub(crate) fn parent_would_cycle(&self, id: &str, parent: &str) -> bool {
        let mut cur = parent.to_owned();
        for _ in 0..=100_001 {
            if cur == id {
                return true;
            }
            match self.raw_parent_of(&cur) {
                Some(next) => cur = next,
                None => return false,
            }
        }
        true
    }
    /// Rejects incoming items whose parent chain (incoming parents override stored ones) loops.
    fn check_parent_cycles(&self, items: &[Node]) -> Result<()> {
        let incoming: std::collections::HashMap<&str, Option<&str>> =
            items.iter().map(|n| (n.id.as_str(), n.parent_id.as_deref())).collect();
        for item in items {
            let mut seen = HashSet::from([item.id.clone()]);
            let mut cur = item.parent_id.clone();
            while let Some(parent) = cur {
                ensure!(seen.insert(parent.clone()), "Cycle in item hierarchy");
                ensure!(seen.len() <= 100_001, "Item hierarchy too deep");
                cur = match incoming.get(parent.as_str()) {
                    Some(next) => next.map(str::to_owned),
                    None => self.parent_of(&parent),
                };
            }
        }
        Ok(())
    }
    fn parse_item(value: Value) -> Result<Node> {
        let fields: serde_json::Map<String, Value> = value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("Invalid item"))?
            .iter()
            .map(|(k, v)| {
                Ok((
                    k.clone(),
                    serde_json::from_str(
                        v.as_str().ok_or_else(|| anyhow::anyhow!("Invalid field"))?,
                    )?,
                ))
            })
            .collect::<Result<_>>()?;
        let item: Node = match serde_json::from_value(Value::Object(fields.clone())) {
            Ok(item) => item,
            // A newer build may add fields: read what this build knows and leave the rest in the doc.
            Err(_) => serde_json::from_value(Value::Object(
                fields.into_iter().filter(|(k, _)| node_keys().contains(k.as_str())).collect(),
            ))?,
        };
        let mut item = item;
        // A concurrent replacement won H: the descriptor no longer describes this item.
        if let Some(link) = &item.linked_image {
            link.validate(item.kind)?;
            if item.asset.as_deref() != Some(link.for_asset.as_str()) {
                item.linked_image = None;
            }
        }
        validate(&item)?;
        Ok(item)
    }
    fn group(&self, id: &str) -> Result<Group> {
        let record: GroupRecord = read(&self.doc.get_map(GROUPS), id)?;
        let mut group = record.with_fill(read_group_fill(&self.doc.get_map(GROUP_FILLS), id));
        group.locked = read_group_lock(&self.doc.get_map(GROUP_LOCKS), id);
        validate_group(id, &group)?;
        Ok(group)
    }
    fn groups(&self) -> Result<BTreeMap<String, Group>> {
        let mut entries = Vec::new();
        self.doc.get_map(GROUPS).for_each(|id, v| {
            entries.push((id.to_string(), v.get_deep_value().to_json_value()));
        });
        ensure!(entries.len() <= 100_000, "Board contains too many groups");
        let fills = self.doc.get_map(GROUP_FILLS);
        let locks = self.doc.get_map(GROUP_LOCKS);
        let mut groups = BTreeMap::new();
        for (id, v) in entries {
            let text = v.as_str().ok_or_else(|| anyhow::anyhow!("Invalid group"))?;
            let record: GroupRecord = serde_json::from_str(text)?;
            let mut group = record.with_fill(read_group_fill(&fills, &id));
            group.locked = read_group_lock(&locks, &id);
            validate_group(&id, &group)?;
            groups.insert(id, group);
        }
        Ok(groups)
    }
    /// Number of items the document lists as present, without reading their fields.
    fn item_count(&self) -> usize {
        let mut count = 0;
        self.doc.get_map("studio:items").for_each(|_, value| {
            if value.get_deep_value().to_json_value() == Value::Bool(true) {
                count += 1;
            }
        });
        count
    }
    fn item_listed(&self, id: &str) -> bool {
        self.doc
            .get_map("studio:items")
            .get(id)
            .is_some_and(|value| value.get_deep_value().to_json_value() == Value::Bool(true))
    }
    /// Existing groups plus `incoming`, checked for the group limit and hierarchy cycles.
    fn merged_groups(&self, incoming: &BTreeMap<String, Group>) -> Result<BTreeMap<String, Group>> {
        let mut combined = self.groups()?;
        for (id, group) in incoming {
            combined.insert(id.clone(), group.clone());
        }
        ensure!(combined.len() <= 100_000, "Board contains too many groups");
        for id in incoming.keys() {
            let mut cur = id.as_str();
            let mut seen = HashSet::from([cur]);
            while let Some(parent) = combined.get(cur).and_then(|g| g.parent.as_deref()) {
                ensure!(seen.insert(parent), "Cycle in group hierarchy");
                cur = parent;
            }
        }
        Ok(combined)
    }
    /// Write validated items, creating genuinely new ones as a single stamped history entry.
    fn put_items(&mut self, items: Vec<Node>, adding: bool, patches_tag_shape: bool) -> Result<()> {
        for item in items {
            let mut fields = serde_json::to_value(&item)?;
            // Released readers reject unknown item keys: the parent lives in `studio:parents`.
            fields.as_object_mut().unwrap().remove("parentId");
            self.set_parent(&item.id, item.parent_id.as_deref())?;
            if adding && self.add_new_item(&item.id, fields.as_object().unwrap())? {
                continue;
            }
            for (key, value) in fields.as_object().unwrap() {
                self.set_field(&item.id, key, value)?;
            }
            for key in OPTIONAL_KEYS.iter().filter(|k| !fields.as_object().unwrap().contains_key(**k)) {
                // The pill fallback omits the shape field. Preserve unreadable shapes unless the
                // command explicitly picked a shape, including an explicit reset to pill.
                if *key == TAG_SHAPE_KEY && item.kind == Kind::Chip && !patches_tag_shape
                    && read::<TagShape>(&self.doc.get_map(TAG_SHAPES), &item.id).is_err()
                {
                    continue;
                }
                self.clear_field(&item.id, key)?;
            }
            self.set_exists(&item.id, true)?;
        }
        Ok(())
    }
    fn reader_version(&self) -> Result<u32> {
        read(&self.doc.get_map("studio"), "version")
    }

    pub fn view(&self) -> Result<View> {
        let meta = self.doc.get_map("studio");
        let version = read::<u32>(&meta, "version")?;
        ensure!(version == VERSION || version == LINKED_VERSION, "Unsupported board version {version}");
        if version == VERSION && let LoroValue::Map(roots) = self.doc.get_value() {
            for name in roots.keys().filter(|name| name.starts_with("studio:item:")) {
                ensure!(
                    self.doc.get_map(name.as_str()).get("linkedImage").is_none(),
                    "Linked images require board version 3"
                );
            }
        }
        let id = read::<String>(&meta, "id")?;
        ensure!(valid_id(&id), "Invalid board ID");
        let mut items = Vec::new();
        let mut ids = Vec::new();
        self.doc.get_map("studio:items").for_each(|id, v| {
            if v.get_deep_value().to_json_value() == Value::Bool(true) {
                ids.push(id.to_string());
            }
        });
        ensure!(ids.len() <= 100_000, "Board contains too many items");
        for id in ids {
            items.push(self.item(&id)?);
        }
        items.sort_by(|a, b| a.z.total_cmp(&b.z).then(a.id.cmp(&b.id)));
        let groups = self.groups()?;
        let sources: Vec<Source> = if meta.get("sources").is_some() {
            read(&meta, "sources")?
        } else {
            vec![]
        };
        for source in &sources {
            validate_source(source)?;
        }
        let comment = if meta.get("comment").is_some() {
            read(&meta, "comment")?
        } else {
            String::new()
        };
        Ok(View {
            version,
            id,
            title: read(&meta, "title")?,
            comment,
            items,
            groups,
            sources,
            undo: self.history.can_undo(),
            redo: self.history.can_redo(),
        })
    }
    pub fn execute(&mut self, command: Command) -> Result<View> {
        self.apply_command(command)?;
        self.view()
    }
    pub fn begin_undo_group(&mut self) -> Result<()> {
        self.history.begin();
        Ok(())
    }
    pub fn end_undo_group(&mut self) {
        self.history.close();
    }
    /// Sets how many undo steps are kept (clamped to `10..=2000`), dropping the oldest at once.
    pub fn set_undo_limit(&mut self, max_steps: usize) {
        self.history.set_limit(max_steps.clamp(10, 2000));
    }
    pub fn execute_delta(&mut self, command: Command) -> Result<Delta> {
        let full = matches!(&command, Command::Undo | Command::Redo);
        let mut ids = match &command {
            Command::Put { items } | Command::PutBundle { items, .. } => {
                items.iter().map(|n| n.id.clone()).collect()
            }
            Command::Patch { ids, .. } => ids.clone(),
            // Surviving children of a deleted parent read as unparented afterwards.
            Command::Delete { ids } => self.children_of(ids),
            _ => vec![],
        };
        let deleted = match &command {
            Command::Delete { ids } => ids.clone(),
            _ => vec![],
        };
        let group_ids: Vec<String> = match &command {
            Command::PutGroups { groups } | Command::PutBundle { groups, .. } => {
                groups.keys().cloned().collect()
            }
            _ => vec![],
        };
        let deleted_groups = match &command {
            Command::DeleteGroups { ids } => ids.clone(),
            _ => vec![],
        };
        self.apply_command(command)?;
        let meta = self.doc.get_map("studio");
        let groups = group_ids
            .iter()
            .map(|id| Ok((id.clone(), self.group(id)?)))
            .collect::<Result<_>>()?;
        Ok(Delta {
            items: ids.iter().map(|id| self.item(id)).collect::<Result<_>>()?,
            deleted,
            groups,
            deleted_groups,
            title: read(&meta, "title")?,
            comment: if meta.get("comment").is_some() {
                read(&meta, "comment")?
            } else {
                String::new()
            },
            sources: if meta.get("sources").is_some() {
                read(&meta, "sources")?
            } else {
                vec![]
            },
            undo: self.history.can_undo(),
            redo: self.history.can_redo(),
            kept: self.kept,
            board: if full { Some(self.view()?) } else { None },
        })
    }
    fn apply_command(&mut self, command: Command) -> Result<()> {
        self.kept = 0;
        // Validate the entire command before writing, so multi-item edits are atomic.
        let mut put = Vec::new();
        let mut put_groups = BTreeMap::new();
        match &command {
            Command::Put { items } => {
                for item in items {
                    validate(item)?;
                }
                self.check_parent_cycles(items)?;
                put = items.clone();
            }
            Command::PutBundle { items, groups } => {
                for item in items {
                    validate(item)?;
                }
                for (id, group) in groups {
                    validate_group(id, group)?;
                }
                let mut ids = HashSet::new();
                for item in items {
                    ensure!(ids.insert(item.id.as_str()), "Duplicate item ID");
                }
                let combined = self.merged_groups(groups)?;
                for item in items {
                    if let Some(group) = &item.group {
                        ensure!(
                            combined.contains_key(group),
                            "Item group is not in the bundle"
                        );
                    }
                }
                self.check_parent_cycles(items)?;
                let added = items.iter().filter(|item| !self.item_listed(&item.id)).count();
                ensure!(
                    self.item_count() + added <= 100_000,
                    "Board contains too many items"
                );
                put = items.clone();
                put_groups = groups.clone();
            }
            Command::Patch { ids, fields } => {
                ensure!(
                    !fields.contains_key("id") && !fields.contains_key("kind"),
                    "Identity cannot be patched"
                );
                for id in ids {
                    let mut value = serde_json::to_value(self.item(id)?)?;
                    value.as_object_mut().unwrap().extend(fields.clone());
                    // A local Replace swaps H: the old descriptor no longer applies.
                    if fields.contains_key("asset") && !fields.contains_key("linkedImage") {
                        value.as_object_mut().unwrap().remove("linkedImage");
                    }
                    let node: Node = serde_json::from_value(value)?;
                    validate(&node)?;
                    put.push(node);
                }
                self.check_parent_cycles(&put)?;
            }
            Command::Delete { ids } => {
                ensure!(ids.iter().all(|id| valid_id(id)), "Invalid item ID");
            }
            Command::PutGroups { groups } => {
                for (id, group) in groups {
                    validate_group(id, group)?;
                }
                self.merged_groups(groups)?;
            }
            Command::DeleteGroups { ids } => {
                ensure!(ids.iter().all(|id| valid_id(id)), "Invalid group ID");
            }
            Command::AttachSource { source } => {
                validate_source(source)?;
            }
            Command::Rename { title } => {
                ensure!(
                    !title.trim().is_empty() && title.len() <= 4096,
                    "Invalid title"
                );
            }
            Command::Comment { comment } => {
                ensure!(comment.len() <= 100_000, "Board comment too large");
            }
            _ => {}
        }
        let adding = matches!(command, Command::Put { .. } | Command::PutBundle { .. });
        let bulk = put.len() >= BULK_ITEMS;
        // The first validated link write raises the minimum reader in the same commit. It is written
        // outside the undo history, so undo/delete never lowers it (history may still hold links).
        if put.iter().any(|n| n.linked_image.is_some()) {
            let meta = self.doc.get_map("studio");
            if read::<u32>(&meta, "version").is_ok_and(|v| v < LINKED_VERSION) {
                write(&meta, "version", &LINKED_VERSION)?;
            }
        }
        match command {
            Command::Put { .. } => self.put_items(put, adding, false)?,
            Command::Patch { fields, .. } => self.put_items(put, adding, fields.contains_key(TAG_SHAPE_KEY))?,
            Command::PutBundle { .. } => {
                for (id, group) in put_groups {
                    self.set_group(&id, Some(&group))?;
                }
                self.put_items(put, adding, false)?;
            }
            Command::Delete { ids } => {
                for id in ids {
                    self.set_exists(&id, false)?;
                }
            }
            Command::PutGroups { groups } => {
                for (id, group) in groups {
                    self.set_group(&id, Some(&group))?;
                }
            }
            Command::DeleteGroups { ids } => {
                for id in ids {
                    self.set_group(&id, None)?;
                }
            }
            Command::AttachSource { source } => {
                let meta = self.doc.get_map("studio");
                let mut sources: Vec<Source> = if meta.get("sources").is_some() {
                    read(&meta, "sources")?
                } else {
                    vec![]
                };
                if !sources.iter().any(|s| s.asset == source.asset) {
                    sources.push(source);
                }
                self.set_meta("sources", &sources)?;
            }
            Command::Rename { title } => self.set_meta("title", &title)?,
            Command::Comment { comment } => self.set_meta("comment", &comment)?,
            Command::Undo => self.kept = self.step_history(false)?,
            Command::Redo => self.kept = self.step_history(true)?,
        }
        self.history.finish_command();
        self.doc.commit();
        if bulk {
            self.doc.compact_change_store();
        }
        Ok(())
    }
    /// Encode the committed document's version vector for sync hellos.
    pub fn version(&self) -> Vec<u8> {
        self.doc.oplog_vv().encode()
    }

    /// Export operations newer than the peer's version; an empty vector requests a snapshot.
    pub fn updates_since(&self, version: &[u8]) -> Result<Vec<u8>> {
        if version.is_empty() {
            return self.snapshot();
        }
        let version = loro::VersionVector::decode(version)?;
        Ok(self.doc.export(ExportMode::updates(&version))?)
    }

    /// Validate incremental updates on a fork before importing them into the live document.
    pub fn import_updates(&mut self, bytes: &[u8]) -> Result<View> {
        self.import_updates_batch(std::slice::from_ref(&bytes.to_vec()))
    }

    /// Validate incremental updates on a fork with a custom verifier before mutating the live document.
    pub fn import_updates_verified(
        &mut self,
        bytes: &[u8],
        verify: impl FnOnce(&LoroDoc, &loro::VersionVector, &loro::VersionVector) -> Result<()>,
    ) -> Result<View> {
        self.import_updates_batch_verified(std::slice::from_ref(&bytes.to_vec()), verify)
    }

    /// [`Self::import_updates`] for several updates (or snapshots) at once: one check on the fork and one view for
    /// all of them, instead of one per update (each view reads every item).
    pub fn import_updates_batch(&mut self, updates: &[Vec<u8>]) -> Result<View> {
        self.import_updates_batch_verified(updates, |_, _, _| Ok(()))
    }

    /// [`Self::import_updates_batch`] running `verify` on the forked `probe` document over the newly
    /// introduced `(before_vv, after_vv)` spans before mutating `self.doc`.
    pub fn import_updates_batch_verified(
        &mut self,
        updates: &[Vec<u8>],
        verify: impl FnOnce(&LoroDoc, &loro::VersionVector, &loro::VersionVector) -> Result<()>,
    ) -> Result<View> {
        let id = read::<String>(&self.doc.get_map("studio"), "id")?;
        let mut min_version = self.reader_version()?;
        // A board id written by the updates themselves must be ours. Checking only the merged view is not
        // enough: two concurrent `id` writes resolve by peer id, so another board could win or lose at random.
        for update in updates {
            let alone = LoroDoc::new();
            alone.set_change_merge_interval(-1);
            if alone.import(update).is_ok()
                && let Ok(other) = read::<String>(&alone.get_map("studio"), "id")
            {
                ensure!(other == id, "Cannot merge different boards");
                if let Ok(version) = Self::wrap(alone).reader_version() {
                    min_version = min_version.max(version);
                }
            }
        }
        let probe = LoroDoc::new();
        probe.set_change_merge_interval(-1);
        probe.import(&self.snapshot()?)?;
        let before_vv = probe.oplog_vv();
        let status = probe.import_batch(updates)?;
        if status.pending.as_ref().is_some_and(|p| !p.is_empty()) {
            return Err(MissingHistory.into());
        }
        let after_vv = probe.oplog_vv();
        let view = Self::wrap(probe.clone()).view()?;
        ensure!(view.id == id, "Cannot merge different boards");
        ensure!(view.version >= min_version, "Cannot lower the minimum board reader version");
        verify(&probe, &before_vv, &after_vv)?;
        self.doc.import_batch(updates)?;
        self.view()
    }

    pub fn snapshot(&self) -> Result<Vec<u8>> {
        Ok(self.doc.export(ExportMode::Snapshot)?)
    }
    /// Read attached import source records from board metadata.
    pub fn sources(&self) -> Result<Vec<Source>> {
        let meta = self.doc.get_map("studio");
        if meta.get("sources").is_some() {
            read(&meta, "sources")
        } else {
            Ok(vec![])
        }
    }
    pub fn merge(&mut self, bytes: &[u8]) -> Result<View> {
        self.merge_verified(bytes, |_, _, _| Ok(()))
    }

    /// Validate a remote snapshot on a fork with a custom verifier before mutating `self.doc`.
    pub fn merge_verified(
        &mut self,
        bytes: &[u8],
        verify: impl FnOnce(&LoroDoc, &loro::VersionVector, &loro::VersionVector) -> Result<()>,
    ) -> Result<View> {
        let remote = Self::from_snapshot(bytes)?;
        let remote_view = remote.view()?;
        let local = self.view()?;
        ensure!(
            remote_view.id == local.id,
            "Cannot merge different boards"
        );
        // Validate the merged result on a fork before changing the live document.
        let probe = LoroDoc::new();
        probe.set_change_merge_interval(-1);
        probe.import(&self.snapshot()?)?;
        let before_vv = probe.oplog_vv();
        let status = probe.import(bytes)?;
        ensure!(
            status.pending.as_ref().is_none_or(|p| p.is_empty()),
            "Cannot merge board snapshot with pending missing dependencies"
        );
        let after_vv = probe.oplog_vv();
        let merged = Self::wrap(probe.clone()).view()?;
        ensure!(
            merged.version >= local.version.max(remote_view.version),
            "Cannot lower the minimum board reader version"
        );
        verify(&probe, &before_vv, &after_vv)?;
        self.doc.import(bytes)?;
        self.view()
    }
}

/// Whether `bytes` is a valid encoded Loro version vector (empty means the empty version).
pub fn is_valid_version(bytes: &[u8]) -> bool {
    bytes.is_empty() || loro::VersionVector::decode(bytes).is_ok()
}

/// Compare two encoded Loro version vectors independent of map serialization order.
/// Returns `None` if either slice fails to decode.
/// An update (or batch) that builds on history this document does not hold yet. It is refused whole, but it is not
/// bad: the caller keeps the bytes and imports them again once the missing history has arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingHistory;

impl std::fmt::Display for MissingHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Update arrived before the history it builds on")
    }
}

impl std::error::Error for MissingHistory {}

/// True when `error` is (or wraps) [`MissingHistory`].
pub fn is_missing_history(error: &anyhow::Error) -> bool {
    error.chain().any(|e| e.is::<MissingHistory>())
}

pub fn versions_equal(a: &[u8], b: &[u8]) -> Option<bool> {
    let va = if a.is_empty() {
        loro::VersionVector::new()
    } else {
        loro::VersionVector::decode(a).ok()?
    };
    let vb = if b.is_empty() {
        loro::VersionVector::new()
    } else {
        loro::VersionVector::decode(b).ok()?
    };
    Some(va == vb)
}

#[cfg(all(target_arch = "wasm32", not(feature = "embed")))]
mod wasm {
    use super::*;
    use wasm_bindgen::prelude::*;
    fn js(e: impl std::fmt::Display) -> JsValue {
        JsValue::from_str(&e.to_string())
    }
    #[wasm_bindgen]
    pub struct EditorCore(Editor);
    #[wasm_bindgen]
    impl EditorCore {
        #[wasm_bindgen(constructor)]
        pub fn new(id: &str, title: &str) -> std::result::Result<Self, JsValue> {
            Ok(Self(Editor::new(id, title).map_err(js)?))
        }
        pub fn load(bytes: &[u8]) -> std::result::Result<Self, JsValue> {
            Ok(Self(Editor::from_snapshot(bytes).map_err(js)?))
        }
        pub fn view(&self) -> std::result::Result<String, JsValue> {
            serde_json::to_string(&self.0.view().map_err(js)?).map_err(js)
        }
        pub fn execute(&mut self, json: &str) -> std::result::Result<String, JsValue> {
            let cmd = serde_json::from_str(json).map_err(js)?;
            serde_json::to_string(&self.0.execute_delta(cmd).map_err(js)?).map_err(js)
        }
        pub fn begin_undo_group(&mut self) -> std::result::Result<(), JsValue> {
            self.0.begin_undo_group().map_err(js)
        }
        pub fn end_undo_group(&mut self) {
            self.0.end_undo_group();
        }
        pub fn snapshot(&self) -> std::result::Result<Vec<u8>, JsValue> {
            self.0.snapshot().map_err(js)
        }
        pub fn merge(&mut self, bytes: &[u8]) -> std::result::Result<String, JsValue> {
            serde_json::to_string(&self.0.merge(bytes).map_err(js)?).map_err(js)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn with_parent(id: &str, parent: Option<&str>) -> Node {
        let mut n = node(id);
        n.parent_id = parent.map(str::to_owned);
        n
    }
    fn parent_in_view(editor: &Editor, id: &str) -> Option<String> {
        editor.view().unwrap().items.into_iter().find(|n| n.id == id).unwrap().parent_id
    }

    #[test]
    fn deleting_a_parent_refreshes_its_children_and_peer_cycles_are_broken() {
        let mut editor = Editor::new("b1", "Board").unwrap();
        editor
            .execute(Command::Put { items: vec![node("p"), with_parent("c", Some("p"))] })
            .unwrap();
        let delta = editor.execute_delta(Command::Delete { ids: vec!["p".into()] }).unwrap();
        let child = delta.items.iter().find(|n| n.id == "c").expect("child in delta");
        assert_eq!(child.parent_id, None);

        // Two peers reparent A -> B and B -> A concurrently: the view is still a forest.
        editor.execute(Command::Put { items: vec![node("a"), node("b")] }).unwrap();
        editor.doc.get_map(PARENTS).insert("a", "b").unwrap();
        editor.doc.get_map(PARENTS).insert("b", "a").unwrap();
        assert_eq!(parent_in_view(&editor, "a"), None, "smallest id of the cycle is the root");
        assert_eq!(parent_in_view(&editor, "b").as_deref(), Some("a"));
        editor.execute(patch("a", "x", serde_json::json!(5.0))).unwrap();
    }

    #[test]
    fn undo_never_writes_a_parent_cycle_or_unparents_a_kept_item() {
        let mut editor = Editor::new("b1", "Board").unwrap();
        editor.execute(Command::Put { items: vec![node("a"), node("b")] }).unwrap();
        editor.execute(Command::Put { items: vec![with_parent("a", Some("b"))] }).unwrap();
        editor.execute(Command::Put { items: vec![with_parent("a", None)] }).unwrap();
        // A peer parents b under a; undoing "unparent a" would now close a loop.
        editor.doc.get_map(PARENTS).insert("b", "a").unwrap();
        editor.execute(Command::Undo).unwrap();
        assert!(editor.doc.get_map(PARENTS).get("a").is_none());
        assert_eq!(parent_in_view(&editor, "a"), None);
    }
    fn node(id: &str) -> Node {
        serde_json::from_value(serde_json::json!({"id":id,"kind":"rectangle","x":0,"y":0,"width":100,"height":80,"rotation":0,"opacity":1,"z":0,"locked":false,"name":"Shape","fill":"#ffffff","stroke":"#000000","strokeWidth":2,"text":"","fontSize":24,"points":[],"asset":null,"url":null,"comment":""})).unwrap()
    }
    fn patch(id: &str, field: &str, value: Value) -> Command {
        Command::Patch {
            ids: vec![id.into()],
            fields: serde_json::Map::from_iter([(field.into(), value)]),
        }
    }
    /// `Node` as Beta 7 shipped it: strict, without the newer fields.
    #[derive(Deserialize)]
    #[allow(dead_code)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Beta7Node {
    id: String,
    kind: Kind,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    rotation: f64,
    opacity: f64,
    z: f64,
    locked: bool,
    name: String,
    fill: String,
    stroke: String,
    stroke_width: f64,
    text: String,
    font_size: f64,
    points: Vec<[f64; 2]>,
    asset: Option<String>,
    url: Option<String>,
    comment: String,
    #[serde(default)]
    crop: Option<[f64; 4]>,
    #[serde(default)]
    flip_x: bool,
    #[serde(default)]
    flip_y: bool,
    #[serde(default)]
    grayscale: bool,
    #[serde(default)]
    text_color: Option<String>,
    #[serde(default)]
    text_format: Option<TextFormat>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    start_binding: Option<String>,
    #[serde(default)]
    end_binding: Option<String>,
    #[serde(default = "one")]
    text_scale: f64,
    #[serde(default)]
    text_box: Option<[f64; 2]>,
    #[serde(default)]
    compact: bool,
    #[serde(default)]
    free_ratio: bool,
    #[serde(default)]
    nearest: bool,
    #[serde(default)]
    show_label: bool,
    #[serde(default)]
    rounded: bool,
    #[serde(default)]
    shadow: bool,
    #[serde(default)]
    table: Option<Table>,
    #[serde(default)]
    sticker: Option<String>,
    #[serde(default)]
    hidden: bool,
    }
    fn doc_fields(e: &Editor, id: &str) -> serde_json::Map<String, Value> {
        e.doc.get_map(format!("studio:item:{id}")).get_deep_value().to_json_value().as_object().unwrap().iter()
            .map(|(k, v)| (k.clone(), serde_json::from_str(v.as_str().unwrap()).unwrap())).collect()
    }

    #[test]
    fn tag_shapes_default_to_pill_and_sync_without_changing_legacy_item_records() {
        let mut editor = Editor::new("tags", "Tags").unwrap();
        let mut tag = node("tag");
        tag.kind = Kind::Chip;
        let json = serde_json::to_value(&tag).unwrap();
        assert!(json.get(TAG_SHAPE_KEY).is_none());
        assert_eq!(serde_json::from_value::<Node>(json).unwrap().tag_shape, TagShape::Pill);
        editor.execute(Command::Put { items: vec![tag] }).unwrap();
        let mut peer = Editor::from_snapshot(&editor.snapshot().unwrap()).unwrap();
        assert_eq!(peer.item("tag").unwrap().tag_shape, TagShape::Pill);
        let legacy_fields = doc_fields(&peer, "tag");

        for (wire, shape) in [
            ("label", TagShape::Label),
            ("flag", TagShape::Flag),
            ("dot", TagShape::Dot),
            ("outline", TagShape::Outline),
            ("pill", TagShape::Pill),
        ] {
            editor.execute(patch("tag", TAG_SHAPE_KEY, Value::from(wire))).unwrap();
            let view = peer.import_updates(&editor.updates_since(&peer.version()).unwrap()).unwrap();
            assert_eq!(view.items[0].tag_shape, shape);
            assert_eq!(peer.reader_version().unwrap(), VERSION);
            let fields = doc_fields(&peer, "tag");
            assert_eq!(fields, legacy_fields);
            serde_json::from_value::<Beta7Node>(Value::Object(fields)).unwrap();
        }
        assert!(peer.doc.get_map(TAG_SHAPES).get("tag").is_none());
    }

    #[test]
    fn saving_a_tag_preserves_an_unknown_shape_until_explicitly_replaced() {
        let mut editor = Editor::new("tags", "Tags").unwrap();
        let mut tag = node("tag");
        tag.kind = Kind::Chip;
        editor.execute(Command::Put { items: vec![tag] }).unwrap();
        let shapes = editor.doc.get_map(TAG_SHAPES);

        for raw in [r#""ribbon""#, r#"{"kind":"ribbon","fold":2}"#] {
            shapes.insert("tag", raw).unwrap();
            let mut tag = editor.item("tag").unwrap();
            assert_eq!(tag.tag_shape, TagShape::Pill);
            tag.x += 10.;
            let view = editor.execute(Command::Put { items: vec![tag.clone()] }).unwrap();
            assert_eq!(view.items[0], tag);
            editor.execute(patch("tag", "text", Value::from("Updated tag"))).unwrap();
            assert_eq!(read::<Value>(&shapes, "tag").unwrap(), serde_json::from_str::<Value>(raw).unwrap());

            editor.execute(patch("tag", TAG_SHAPE_KEY, Value::from("pill"))).unwrap();
            assert!(shapes.get("tag").is_none());
            editor.execute(Command::Undo).unwrap();
            assert_eq!(read::<Value>(&shapes, "tag").unwrap(), serde_json::from_str::<Value>(raw).unwrap());
        }
    }

    #[test]
    fn tag_shape_undo_restores_the_previous_shape_in_one_step() {
        let mut editor = Editor::new("tags", "Tags").unwrap();
        let mut tag = node("tag");
        tag.kind = Kind::Chip;
        tag.tag_shape = TagShape::Label;
        editor.execute(Command::Put { items: vec![tag] }).unwrap();
        editor.execute(patch("tag", TAG_SHAPE_KEY, Value::from("flag"))).unwrap();
        editor.execute(Command::Undo).unwrap();
        assert_eq!(editor.item("tag").unwrap().tag_shape, TagShape::Label);
        editor.execute(Command::Undo).unwrap();
        assert!(editor.view().unwrap().items.is_empty());
        editor.execute(Command::Redo).unwrap();
        editor.execute(Command::Redo).unwrap();
        assert_eq!(editor.item("tag").unwrap().tag_shape, TagShape::Flag);
    }

    #[test]
    fn items_without_new_features_stay_readable_by_beta7() {
        let n = node("plain");
        let json = serde_json::to_value(&n).unwrap();
        for key in OPTIONAL_KEYS { assert!(json.get(key).is_none(), "{key} must not be written while unset"); }
        serde_json::from_value::<Beta7Node>(json).unwrap();
        let mut e = Editor::new("beta7", "Board").unwrap();
        e.execute(Command::Put { items: vec![n] }).unwrap();
        serde_json::from_value::<Beta7Node>(Value::Object(doc_fields(&e, "plain"))).unwrap();
        // Turning a feature on and off again leaves the item as Beta 7 wrote it.
        e.execute(patch("plain", "keepScreenSize", Value::from(true))).unwrap();
        e.execute(patch("plain", "startHead", serde_json::json!("dot"))).unwrap();
        assert!(serde_json::from_value::<Beta7Node>(Value::Object(doc_fields(&e, "plain"))).is_err());
        e.execute(patch("plain", "keepScreenSize", Value::from(false))).unwrap();
        e.execute(patch("plain", "startHead", Value::Null)).unwrap();
        assert!(!e.item("plain").unwrap().keep_screen_size);
        serde_json::from_value::<Beta7Node>(Value::Object(doc_fields(&e, "plain"))).unwrap();
        // Undo brings the key back.
        e.execute(Command::Undo).unwrap();
        assert_eq!(e.item("plain").unwrap().start_head, Some(LineEnd::Dot));
    }
    #[test]
    fn fields_from_a_newer_build_are_ignored_and_kept() {
        let mut e = Editor::new("newer", "Board").unwrap();
        e.execute(Command::Put { items: vec![node("one")] }).unwrap();
        let map = e.doc.get_map("studio:item:one");
        map.insert("fromTheFuture", "42").unwrap();
        e.doc.commit();
        assert_eq!(e.view().unwrap().items[0].id, "one");
        e.execute(patch("one", "x", Value::from(5))).unwrap();
        assert_eq!(e.item("one").unwrap().x, 5.);
        assert_eq!(doc_fields(&e, "one")["fromTheFuture"], Value::from(42));
        // Patch keys stay strict, so a typo is still an error.
        assert!(e.execute(patch("one", "fromTheFuture", Value::from(1))).is_err());
    }
    fn path(id: &str, pts: &[[f64; 2]]) -> Node {
        let mut n = node(id);
        n.kind = Kind::Path;
        n.points = pts.to_vec();
        n
    }
    #[test]
    fn markup_wave_a_fields_round_trip_through_a_snapshot() {
        let mut n = node("shape");
        n.stroke_style = StrokeStyle::Sketchy;
        n.shape = Some(ShapeKind::SpeechBubble);
        n.corner_radius = Some(24.);
        n.shape_points = Some(7);
        n.shape_ratio = Some(0.6);
        n.tail = Some([0.1, 1.4]);
        let mut e = Editor::new("markup", "Board").unwrap();
        e.execute(Command::Put { items: vec![n.clone()] }).unwrap();
        let back = Editor::from_snapshot(&e.snapshot().unwrap()).unwrap();
        assert_eq!(back.item("shape").unwrap(), n);
        let json = serde_json::to_value(&n).unwrap();
        assert_eq!(json["strokeStyle"], "sketchy");
        assert_eq!(json["shape"], "speech-bubble");
        assert_eq!(json["tail"], serde_json::json!([0.1, 1.4]));
    }
    #[test]
    fn markup_wave_a_defaults_are_omitted_and_old_boards_load() {
        let json = serde_json::to_value(node("plain")).unwrap();
        for key in ["strokeStyle", "shape", "cornerRadius", "shapePoints", "shapeRatio", "tail"] {
            assert!(json.get(key).is_none(), "{key} must be omitted at its default");
            assert!(OPTIONAL_KEYS.contains(&key) && node_keys().contains(key));
        }
        let old = node("old");
        assert_eq!(old.stroke_style, StrokeStyle::Solid);
        assert!(old.shape.is_none() && old.tail.is_none());
        // Clearing a field removes its key again (Beta 7 stays able to read the item).
        let mut e = Editor::new("clear", "Board").unwrap();
        e.execute(Command::Put { items: vec![node("n")] }).unwrap();
        e.execute(patch("n", "strokeStyle", serde_json::json!("dashed"))).unwrap();
        assert!(serde_json::from_value::<Beta7Node>(Value::Object(doc_fields(&e, "n"))).is_err());
        e.execute(patch("n", "strokeStyle", serde_json::json!("solid"))).unwrap();
        assert_eq!(e.item("n").unwrap().stroke_style, StrokeStyle::Solid);
    }
    #[test]
    fn closed_paths_have_no_heads_and_open_multi_point_paths_do() {
        let tri = [[0., 0.], [10., 0.], [10., 10.]];
        assert!(path("two", &tri[..2]).has_heads());
        assert!(path("open", &tri).has_heads());
        let closed = path("closed", &[[0., 0.], [10., 0.], [10., 10.], [0.5, 0.5]]);
        assert!(closed.is_closed_path() && !closed.has_heads());
        assert!(!path("far", &[[0., 0.], [10., 0.], [10., 10.], [2., 0.]]).is_closed_path());
        assert!(!path("two-same", &[[0., 0.], [0., 0.]]).is_closed_path());
        assert!(!node("rect").has_heads());
        let mut c = node("c");
        c.kind = Kind::Connector;
        assert!(c.has_heads());
    }
    #[test]
    fn markup_wave_a_validation_rejects_out_of_range_values() {
        let ok = |f: &dyn Fn(&mut Node)| { let mut n = node("v"); f(&mut n); validate(&n).is_ok() };
        assert!(ok(&|n| { n.corner_radius = Some(2048.); n.shape_points = Some(24); n.shape_ratio = Some(0.9); n.tail = Some([-3., 4.]); }));
        assert!(!ok(&|n| n.corner_radius = Some(-1.)));
        assert!(!ok(&|n| n.corner_radius = Some(2049.)));
        assert!(!ok(&|n| n.corner_radius = Some(f64::NAN)));
        assert!(!ok(&|n| n.shape_points = Some(2)));
        assert!(!ok(&|n| n.shape_points = Some(25)));
        assert!(!ok(&|n| n.shape_ratio = Some(0.05)));
        assert!(!ok(&|n| n.shape_ratio = Some(0.95)));
        assert!(!ok(&|n| n.tail = Some([4.1, 0.])));
        assert!(!ok(&|n| n.tail = Some([0., f64::INFINITY])));
        assert!(!ok(&|n| { n.kind = Kind::Path; n.shape = Some(ShapeKind::Star); }));
    }
    #[test]
    fn ink_round_trips_and_ignores_nested_unknown_keys() {
        let mut stroke = path("stroke", &[[0., 0.], [10., 5.]]);
        let mut editor = Editor::new("ink", "Board").unwrap();
        editor.execute(Command::Put { items: vec![stroke.clone()] }).unwrap();
        assert!(!doc_fields(&editor, "stroke").contains_key("ink"));
        assert!(OPTIONAL_KEYS.contains(&"ink") && node_keys().contains("ink"));

        let ink = Ink { thinning: 0.6, smoothing: 0.5, taper_start: 4.0, taper_end: 8.0 };
        stroke.ink = Some(ink);
        editor.execute(Command::Put { items: vec![stroke.clone()] }).unwrap();
        let saved = Editor::from_snapshot(&editor.snapshot().unwrap()).unwrap();
        assert_eq!(saved.item("stroke").unwrap(), stroke);

        let mut value = serde_json::to_value(ink).unwrap();
        assert_eq!(value["taperStart"], 4.0);
        assert_eq!(value["taperEnd"], 8.0);
        value["futureParameter"] = Value::from(12);
        editor.doc.get_map("studio:item:stroke").insert("ink", value.to_string()).unwrap();
        let mut restored = Editor::from_snapshot(&editor.snapshot().unwrap()).unwrap();
        assert_eq!(restored.item("stroke").unwrap(), stroke);
        stroke.ink = None;
        restored.execute(Command::Put { items: vec![stroke] }).unwrap();
        assert!(!doc_fields(&restored, "stroke").contains_key("ink"));
    }

    #[test]
    fn ink_validation_rejects_invalid_shapes_and_parameters() {
        let stroke = path("stroke", &[[0., 0.], [10., 5.]]);
        let ink = Ink { thinning: 1.0, smoothing: 0.0, taper_start: 64.0, taper_end: 0.0 };
        let good = Node { ink: Some(ink), ..stroke };
        assert!(validate(&good).is_ok());
        for params in [
            Ink { thinning: -0.1, ..ink },
            Ink { thinning: 1.1, ..ink },
            Ink { smoothing: -0.1, ..ink },
            Ink { smoothing: 1.1, ..ink },
            Ink { taper_start: 64.1, ..ink },
            Ink { taper_end: -0.1, ..ink },
            Ink { taper_end: f32::INFINITY, ..ink },
            Ink { taper_start: f32::NAN, ..ink },
        ] {
            assert!(validate(&Node { ink: Some(params), ..good.clone() }).is_err());
        }
        for item in [
            Node { kind: Kind::Rectangle, ..good.clone() },
            Node { highlighter: true, ..good.clone() },
            Node { stroke_style: StrokeStyle::Dashed, ..good.clone() },
            Node { start_head: Some(LineEnd::Arrow), ..good.clone() },
            Node { end_head: Some(LineEnd::Dot), ..good.clone() },
        ] {
            assert!(validate(&item).is_err());
        }
    }

    #[test]
    fn markup_wave_b_fields_round_trip_through_a_snapshot() {
        let mut n = path("stroke", &[[0., 0.], [10., 5.]]);
        n.highlighter = true;
        n.pressures = Some(vec![32, 200]);
        n.crop_shape = CropShape::Lasso;
        n.crop_mask = Some(vec![[0., 0.], [1., 0.], [1., 1.]]);
        let mut e = Editor::new("markup-b", "Board").unwrap();
        e.execute(Command::Put { items: vec![n.clone()] }).unwrap();
        let back = Editor::from_snapshot(&e.snapshot().unwrap()).unwrap();
        assert_eq!(back.item("stroke").unwrap(), n);
        let json = serde_json::to_value(&n).unwrap();
        assert_eq!(json["highlighter"], serde_json::json!(true));
        assert_eq!(json["pressures"], serde_json::json!([32, 200]));
        assert_eq!(json["cropShape"], "lasso");
        assert_eq!(json["cropMask"], serde_json::json!([[0., 0.], [1., 0.], [1., 1.]]));
    }
    #[test]
    fn markup_wave_b_defaults_are_omitted_and_cleared_from_the_doc() {
        let plain = node("plain");
        let json = serde_json::to_value(&plain).unwrap();
        for key in ["highlighter", "pressures", "cropShape", "cropMask"] {
            assert!(json.get(key).is_none(), "{key} must be omitted at its default");
            assert!(OPTIONAL_KEYS.contains(&key) && node_keys().contains(key));
        }
        assert!(!plain.highlighter && plain.pressures.is_none());
        assert_eq!(plain.crop_shape, CropShape::Rect);
        assert!(plain.crop_mask.is_none());
        // Every field is stripped again when set back to its default (older peers reject unknown keys).
        let mut e = Editor::new("clear-b", "Board").unwrap();
        e.execute(Command::Put { items: vec![path("n", &[[0., 0.], [10., 0.]])] }).unwrap();
        e.execute(patch("n", "highlighter", Value::from(true))).unwrap();
        e.execute(patch("n", "pressures", serde_json::json!([64, 192]))).unwrap();
        e.execute(patch("n", "cropShape", serde_json::json!("ellipse"))).unwrap();
        e.execute(patch("n", "cropMask", serde_json::json!([[0., 0.], [1., 0.], [1., 1.]]))).unwrap();
        assert_eq!(e.item("n").unwrap().crop_shape, CropShape::Ellipse);
        e.execute(patch("n", "highlighter", Value::from(false))).unwrap();
        e.execute(patch("n", "pressures", Value::Null)).unwrap();
        e.execute(patch("n", "cropShape", serde_json::json!("rect"))).unwrap();
        e.execute(patch("n", "cropMask", Value::Null)).unwrap();
        let fields = doc_fields(&e, "n");
        for key in ["highlighter", "pressures", "cropShape", "cropMask"] {
            assert!(!fields.contains_key(key), "{key} must be deleted at its default");
        }
        serde_json::from_value::<Beta7Node>(Value::Object(fields)).unwrap();
    }
    #[test]
    fn highlighter_and_pressure_paths_have_no_heads() {
        let open = [[0., 0.], [10., 0.], [10., 10.]];
        assert!(path("open", &open).has_heads());
        let mut highlighter = path("highlighter", &open);
        highlighter.highlighter = true;
        assert!(!highlighter.has_heads());
        let mut pressure = path("pressure", &open);
        pressure.pressures = Some(vec![128, 200, 64]);
        assert!(!pressure.has_heads());
    }
    #[test]
    fn markup_wave_b_validation_rejects_bad_strokes_and_crops() {
        let ok = |f: &dyn Fn(&mut Node)| {
            let mut n = path("v", &[[0., 0.], [10., 0.]]);
            f(&mut n);
            validate(&n).is_ok()
        };
        assert!(ok(&|n| { n.highlighter = true; n.pressures = Some(vec![64, 192]); }));
        assert!(ok(&|n| n.crop_shape = CropShape::Lasso));
        assert!(ok(&|n| n.crop_mask = Some(vec![[0., 0.], [1., 0.], [1., 1.]])));
        assert!(ok(&|n| n.crop_mask = Some(vec![[0., 0.]; 4096])));
        let mut rect = node("rect");
        rect.highlighter = true;
        assert!(validate(&rect).is_err(), "a highlighter stroke needs a path item");
        assert!(!ok(&|n| n.pressures = Some(vec![128])));
        assert!(!ok(&|n| n.pressures = Some(vec![128, 128, 128])));
        assert!(!ok(&|n| n.crop_mask = Some(vec![[0., 0.], [1., 1.]])));
        assert!(!ok(&|n| n.crop_mask = Some(vec![[0., 0.]; 4097])));
        assert!(!ok(&|n| n.crop_mask = Some(vec![[0., 0.], [1.1, 0.], [1., 1.]])));
        assert!(!ok(&|n| n.crop_mask = Some(vec![[0., -0.1], [1., 0.], [1., 1.]])));
        assert!(!ok(&|n| n.crop_mask = Some(vec![[0., f64::NAN], [1., 0.], [1., 1.]])));
        let mut long = path("long", &vec![[0., 0.]; 16_385]);
        long.pressures = Some(vec![128; 16_385]);
        assert!(validate(&long).is_err(), "pressure samples are capped at 16384");
        long.points.pop();
        long.pressures = Some(vec![128; 16_384]);
        assert!(validate(&long).is_ok());
    }
    #[test]
    fn crop_shape_is_kebab_case_and_rejects_unknown_values() {
        assert_eq!(serde_json::to_value(CropShape::Rect).unwrap(), serde_json::json!("rect"));
        assert_eq!(serde_json::to_value(CropShape::Ellipse).unwrap(), serde_json::json!("ellipse"));
        assert_eq!(serde_json::to_value(CropShape::Lasso).unwrap(), serde_json::json!("lasso"));
        assert!(serde_json::from_value::<CropShape>(serde_json::json!("freehand")).is_err());
        let mut n = node("crop");
        n.crop_shape = CropShape::Ellipse;
        let json = serde_json::to_value(&n).unwrap();
        assert_eq!(json["cropShape"], "ellipse");
        assert_eq!(serde_json::from_value::<Node>(json).unwrap().crop_shape, CropShape::Ellipse);
    }
    #[test]
    fn image_adjust_round_trips_and_omits_identity() {
        let mut n = node("photo");
        n.kind = Kind::Image;
        n.adjust = Some(ImageAdjust {
            exposure: 0.4, contrast: -0.2, highlights: 0.3, shadows: -0.1, saturation: 0.6,
            temperature: -0.5, tint: 0.25, sepia: 0.75, sharpness: 0.5,
            levels_black: 0.1, levels_mid: 0.4, levels_white: 0.9,
        });
        let json = serde_json::to_value(&n).unwrap();
        let adjust = json.get("adjust").expect("non-identity adjustment is written");
        assert!((adjust["levelsBlack"].as_f64().unwrap() - 0.1).abs() < 1e-6);
        assert!((adjust["levelsMid"].as_f64().unwrap() - 0.4).abs() < 1e-6);
        assert_eq!(serde_json::from_value::<Node>(json).unwrap().adjust, n.adjust);
        assert_eq!(n.adjust_key(), n.adjust.unwrap().key());
        assert!(!n.adjust_key().is_empty());

        // An identity adjustment is not a reason to write the key at all.
        let mut plain = node("plain");
        plain.adjust = Some(ImageAdjust::default());
        assert!(serde_json::to_value(&plain).unwrap().get("adjust").is_none());
        assert!(plain.adjust_key().is_empty());
        assert!(ImageAdjust::default().is_identity());
        // Changing any one field breaks identity (and the cache key).
        let changed = ImageAdjust { sharpness: 0.01, ..Default::default() };
        assert!(!changed.is_identity());
        assert_ne!(changed.key(), ImageAdjust::default().key());
    }
    #[test]
    fn image_adjust_is_an_optional_key_cleared_back_to_default() {
        assert!(OPTIONAL_KEYS.contains(&"adjust") && node_keys().contains("adjust"));
        let mut e = Editor::new("adjust", "Board").unwrap();
        e.execute(Command::Put { items: vec![node("n")] }).unwrap();
        e.execute(patch("n", "adjust", serde_json::json!({"exposure": 0.5})))
            .unwrap();
        let item = e.item("n").unwrap();
        assert_eq!(item.adjust.unwrap().exposure, 0.5);
        assert_eq!(item.adjust.unwrap().levels_mid, 0.5, "missing fields use their defaults");
        assert!(serde_json::from_value::<Beta7Node>(Value::Object(doc_fields(&e, "n"))).is_err());
        e.execute(patch("n", "adjust", Value::Null)).unwrap();
        assert!(e.item("n").unwrap().adjust.is_none());
        assert!(!doc_fields(&e, "n").contains_key("adjust"));
        serde_json::from_value::<Beta7Node>(Value::Object(doc_fields(&e, "n"))).unwrap();
    }
    #[test]
    fn image_adjust_validation_rejects_bad_levels_and_ranges() {
        let ok = |f: &dyn Fn(&mut Node)| { let mut n = node("v"); f(&mut n); validate(&n).is_ok() };
        let adjust = |change: &dyn Fn(&mut ImageAdjust)| {
            let mut n = node("v");
            let mut adj = ImageAdjust::default();
            change(&mut adj);
            n.adjust = Some(adj);
            validate(&n).is_ok()
        };
        assert!(ok(&|n| n.adjust = Some(ImageAdjust::default())));
        assert!(adjust(&|a| a.levels_black = 0.2));
        assert!(!adjust(&|a| { a.levels_black = 0.5; a.levels_white = 0.5; }), "black must stay below white");
        assert!(!adjust(&|a| a.levels_white = 0.0));
        assert!(adjust(&|a| { a.levels_black = 0.4; a.levels_white = 0.5; }));
        for change in [
            &(|a: &mut ImageAdjust| a.exposure = 1.1) as &dyn Fn(&mut ImageAdjust),
            &|a: &mut ImageAdjust| a.contrast = f32::NAN,
            &|a: &mut ImageAdjust| a.sepia = -0.1,
            &|a: &mut ImageAdjust| a.sharpness = 1.01,
            &|a: &mut ImageAdjust| a.levels_mid = 0.04,
        ] {
            assert!(!adjust(change), "out-of-range adjustment must be rejected");
        }
    }
    #[test]
    fn image_adjust_clamps_handles_and_enforces_level_gap() {
        let clamped = ImageAdjust {
            exposure: 3.0, contrast: f32::NAN, sepia: 2.0, sharpness: -9.0,
            levels_black: 0.9, levels_mid: 0.99, levels_white: 0.5, ..Default::default()
        }
        .clamped();
        assert_eq!(clamped.exposure, 1.0);
        assert_eq!(clamped.contrast, 0.0);
        assert_eq!(clamped.sepia, 1.0);
        assert_eq!(clamped.sharpness, -1.0);
        assert_eq!(clamped.levels_mid, 0.95);
        assert!((clamped.levels_black - 0.9).abs() < 1e-6);
        assert!((clamped.levels_white - 0.91).abs() < 1e-6);
        assert!(clamped.levels_black < clamped.levels_white);
    }
    #[test]
    fn keep_screen_size_defaults_off_and_survives_the_doc() {
        assert!(!node("old").keep_screen_size, "boards from before the field load unchanged");
        let mut e = Editor::new("screen", "Board").unwrap();
        let mut label = node("label");
        label.keep_screen_size = true;
        e.execute_delta(Command::Put { items: vec![label.clone()] }).unwrap();
        assert_eq!(e.item("label").unwrap(), label);
        let off = e.execute_delta(patch("label", "keepScreenSize", Value::from(false))).unwrap();
        assert!(!off.items[0].keep_screen_size);
    }
    #[test]
    fn edit_delta_contains_only_changed_nodes_and_full_undo_is_consistent() {
        let mut e = Editor::new("delta", "Large board").unwrap();
        e.execute_delta(Command::Put {
            items: (0..10000).map(|i| node(&format!("n-{i}"))).collect(),
        })
        .unwrap();
        let delta = e
            .execute_delta(patch("n-9000", "x", Value::from(42)))
            .unwrap();
        assert_eq!(delta.items.len(), 1);
        assert!(delta.board.is_none());
        assert!(serde_json::to_vec(&delta).unwrap().len() < 2048);
        assert_eq!(delta.items[0].x, 42.);
        let undo = e.execute_delta(Command::Undo).unwrap().board.unwrap();
        assert_eq!(undo.items.len(), 10000);
        assert_eq!(undo.items.iter().find(|n| n.id == "n-9000").unwrap().x, 0.);
        let delta = e
            .execute_delta(Command::Delete {
                ids: vec!["n-2".into()],
            })
            .unwrap();
        assert_eq!(delta.deleted, vec!["n-2"]);
        assert!(delta.items.is_empty());
        assert_eq!(
            Editor::from_snapshot(&e.snapshot().unwrap())
                .unwrap()
                .view()
                .unwrap()
                .items
                .len(),
            9999
        );
    }
    #[test]
    fn timestamp_layer_order_is_valid_but_coordinates_are_bounded() {
        let mut e = Editor::new("test", "Board").unwrap();
        let mut n = node("timestamp");
        n.z = 1_794_873_600_000.;
        assert!(
            e.execute(Command::Put {
                items: vec![n.clone()]
            })
            .is_ok()
        );
        n.x = 1e9;
        assert!(e.execute(Command::Put { items: vec![n] }).is_err());
    }
    #[test]
    fn note_links_accept_files_but_media_stays_http() {
        let mut e = Editor::new("test", "Board").unwrap();
        for (kind, url, ok) in [
            (Kind::Note, "file:///Users/a/board.pur", true),
            (Kind::Note, "/Users/a/board.mir", true),
            (Kind::Note, "https://example.com", true),
            (Kind::Note, "javascript:alert(1)", false),
            (Kind::Video, "file:///Users/a/clip.mp4", false),
            (Kind::Video, "/Users/a/board.pur", false),
        ] {
            let mut n = node("n");
            n.kind = kind;
            n.url = Some(url.into());
            assert_eq!(e.execute(Command::Put { items: vec![n] }).is_ok(), ok, "{url}");
        }
    }
    #[test]
    fn snapshot_undo_and_media() {
        let mut e = Editor::new("test", "Board").unwrap();
        let mut n = node("video");
        n.kind = Kind::Video;
        n.url = Some("https://example.com/a.mp4".into());
        e.execute(Command::Put {
            items: vec![n.clone()],
        })
        .unwrap();
        assert_eq!(e.execute(Command::Undo).unwrap().items.len(), 0);
        assert_eq!(e.execute(Command::Redo).unwrap().items, vec![n]);
        assert_eq!(
            Editor::from_snapshot(&e.snapshot().unwrap())
                .unwrap()
                .view()
                .unwrap()
                .items
                .len(),
            1
        );
    }

    #[test]
    fn grouped_text_saves_undo_as_one_edit() {
        let mut e = Editor::new("grouped", "Board").unwrap();
        e.execute(Command::Put { items: vec![node("text")] }).unwrap();
        e.begin_undo_group().unwrap();
        let mut first = node("text");
        first.text = "a".into();
        e.execute(Command::Put { items: vec![first] }).unwrap();
        let mut second = node("text");
        second.text = "ab".into();
        e.execute(Command::Put { items: vec![second] }).unwrap();
        e.end_undo_group();
        let undone = e.execute(Command::Undo).unwrap();
        assert_eq!(undone.items[0].text, "");
        assert!(!e.execute(Command::Undo).unwrap().undo);
    }
    #[test]
    fn line_ends_default_roundtrip_and_old_boards() {
        let mut c = node("conn");
        c.kind = Kind::Connector;
        c.points = vec![[0., 0.], [100., 80.]];
        assert_eq!(c.heads(), [LineEnd::None, LineEnd::Arrow]);
        let mut e = Editor::new("heads", "Board").unwrap();
        e.execute(Command::Put { items: vec![c.clone()] }).unwrap();
        // A board saved before line ends existed has no `startHead`/`endHead` keys.
        let map = e.doc.get_map("studio:item:conn");
        map.delete("startHead").unwrap();
        map.delete("endHead").unwrap();
        e.doc.commit();
        let old = Editor::from_snapshot(&e.snapshot().unwrap()).unwrap().view().unwrap();
        assert_eq!(old.items, vec![c.clone()]);
        assert_eq!(old.items[0].heads(), [LineEnd::None, LineEnd::Arrow]);
        // Explicit values survive a snapshot round trip, including an explicit `none`.
        e.execute(patch("conn", "startHead", serde_json::json!("dot"))).unwrap();
        e.execute(patch("conn", "endHead", serde_json::json!("none"))).unwrap();
        let back = Editor::from_snapshot(&e.snapshot().unwrap()).unwrap().view().unwrap();
        assert_eq!(back.items[0].heads(), [LineEnd::Dot, LineEnd::None]);
        assert_eq!(back.items[0].end_head, Some(LineEnd::None));
        let mut line = node("line");
        line.kind = Kind::Path;
        line.points = vec![[0., 0.], [10., 10.]];
        assert!(line.has_heads() && line.heads() == [LineEnd::None; 2]);
        line.points.push([20., 0.]);
        assert!(line.has_heads(), "an open multi-point path takes line ends");
        line.points.push([0., 0.]);
        assert!(!line.has_heads(), "a closed path does not");
        assert_eq!(LineEnd::from_key("bar"), Some(LineEnd::Bar));
    }
    #[test]
    fn invalid_batch_does_not_mutate() {
        let mut e = Editor::new("test", "Board").unwrap();
        let mut bad = node("bad");
        bad.width = -1.;
        assert!(
            e.execute(Command::Put {
                items: vec![node("ok"), bad]
            })
            .is_err()
        );
        assert!(e.view().unwrap().items.is_empty());
    }
    #[test]
    fn concurrent_fields_merge_and_remote_undo_is_local() {
        let mut a = Editor::new("test", "Board").unwrap();
        a.execute(Command::Put {
            items: vec![node("one")],
        })
        .unwrap();
        let mut b = Editor::from_snapshot(&a.snapshot().unwrap()).unwrap();
        a.execute(patch("one", "x", Value::from(50))).unwrap();
        b.execute(patch("one", "text", Value::from("Xin chào")))
            .unwrap();
        a.merge(&b.snapshot().unwrap()).unwrap();
        b.merge(&a.snapshot().unwrap()).unwrap();
        assert_eq!(a.view().unwrap().items, b.view().unwrap().items);
        let undone = a.execute(Command::Undo).unwrap();
        assert_eq!(undone.items[0].x, 0.);
        assert_eq!(undone.items[0].text, "Xin chào");
    }
    #[test]
    fn wrong_board_and_unknown_fields_are_rejected() {
        let mut a = Editor::new("a", "Board").unwrap();
        let b = Editor::new("b", "Other").unwrap();
        assert!(a.merge(&b.snapshot().unwrap()).is_err());
        a.execute(Command::Put {
            items: vec![node("one")],
        })
        .unwrap();
        assert!(a.execute(patch("one", "unknown", Value::from(1))).is_err());
    }
    #[test]
    fn board_comment_persists_and_undoes() {
        let mut e = Editor::new("board-c", "Board").unwrap();
        assert_eq!(e.view().unwrap().comment, "");
        let d = e
            .execute_delta(Command::Comment {
                comment: "miref-comments:v1:{\"entries\":[{\"id\":\"1\",\"text\":\"hi\"}]}".into(),
            })
            .unwrap();
        assert!(d.comment.contains("miref-comments:v1:"));
        assert_eq!(
            Editor::from_snapshot(&e.snapshot().unwrap())
                .unwrap()
                .view()
                .unwrap()
                .comment,
            d.comment
        );
        assert_eq!(e.execute(Command::Undo).unwrap().comment, "");
        assert_eq!(e.execute(Command::Redo).unwrap().comment, d.comment);
    }
    #[test]
    fn groups_persist_sync_undo_and_reject_cycles() {
        let mut a = Editor::new("groups", "Board").unwrap();
        let mut groups = BTreeMap::new();
        groups.insert("g-root".into(), Group { name: "Overview".into(), ..Group::default() });
        groups.insert("g-child".into(), Group {
            name: "Header".into(),
            parent: Some("g-root".into()),
            fill: Some("#abc12380".into()),
            ..Default::default()
        });
        let delta = a.execute_delta(Command::PutGroups { groups: groups.clone() }).unwrap();
        assert_eq!(delta.groups, groups);
        assert!(delta.board.is_none());

        // Reject cycles atomically.
        let mut cyc = BTreeMap::new();
        cyc.insert(
            "g-root".into(),
            Group {
                name: "Overview".into(),
                parent: Some("g-child".into()),
                ..Group::default()
            },
        );
        assert!(a.execute(Command::PutGroups { groups: cyc }).is_err());
        assert_eq!(a.view().unwrap().groups, groups);

        // Snapshot + sync merge with a peer editing a different group.
        let mut b = Editor::from_snapshot(&a.snapshot().unwrap()).unwrap();
        assert_eq!(b.view().unwrap().groups, groups);
        let mut peer_g = BTreeMap::new();
        peer_g.insert(
            "g-peer".into(),
            Group {
                name: "Peer".into(),
                ..Group::default()
            },
        );
        b.execute(Command::PutGroups { groups: peer_g }).unwrap();
        a.execute(Command::DeleteGroups { ids: vec!["g-child".into()] }).unwrap();
        assert!(a.doc.get_map(GROUP_FILLS).get("g-child").is_none());
        a.merge(&b.snapshot().unwrap()).unwrap();
        let merged = a.view().unwrap().groups;
        assert_eq!(merged.len(), 2);
        assert!(merged.contains_key("g-root") && merged.contains_key("g-peer"));

        // Local undo restores g-child while keeping peer's g-peer.
        let undone = a.execute(Command::Undo).unwrap().groups;
        assert_eq!(undone.len(), 3);
        assert_eq!(undone["g-child"], groups["g-child"]);
        assert_eq!(undone["g-peer"].name, "Peer");
        let redone = a.execute(Command::Redo).unwrap().groups;
        assert!(!redone.contains_key("g-child"));
        assert!(a.doc.get_map(GROUP_FILLS).get("g-child").is_none());
    }

    #[test]
    fn group_fill_creation_undo_protects_the_peer_fill_and_its_record() {
        let mut old = Editor::new("groups", "Board").unwrap();
        let mut member = node("member");
        member.group = Some("implicit".into());
        old.execute(Command::Put {
            items: vec![member],
        })
        .unwrap();
        let old = old.snapshot().unwrap();
        for peer_fill in [None, Some("#0000ff")] {
            let mut alice = Editor::from_snapshot(&old).unwrap();
            let put = |fill: &str| Command::PutGroups {
                groups: BTreeMap::from([(
                    "implicit".into(),
                    Group {
                        fill: Some(fill.into()),
                        ..Group::default()
                    },
                )]),
            };
            alice.execute(put("#ff0000")).unwrap();
            if let Some(fill) = peer_fill {
                let mut bob = Editor::from_snapshot(&alice.snapshot().unwrap()).unwrap();
                bob.execute(put(fill)).unwrap();
                alice.merge(&bob.snapshot().unwrap()).unwrap();
            }

            let undo = alice.execute_delta(Command::Undo).unwrap();
            let view = undo.board.unwrap();
            assert_eq!(view.items[0].group.as_deref(), Some("implicit"));
            let fills = alice.doc.get_map(GROUP_FILLS);
            let records = alice.doc.get_map(GROUPS);
            if let Some(fill) = peer_fill {
                assert_eq!(undo.kept, 2);
                assert!(records.get("implicit").is_some());
                assert_eq!(view.groups["implicit"].fill.as_deref(), Some(fill));
                assert!(!view.redo);
            } else {
                assert_eq!(undo.kept, 0);
                assert!(records.get("implicit").is_none());
                assert!(fills.get("implicit").is_none());
                assert!(view.groups.is_empty());
                let redo = alice.execute_delta(Command::Redo).unwrap();
                assert_eq!(redo.kept, 0);
                assert_eq!(
                    redo.board.unwrap().groups["implicit"].fill.as_deref(),
                    Some("#ff0000")
                );
            }
        }
    }

    #[test]
    fn group_fill_edits_undo_and_redo_with_the_name() {
        let mut editor = Editor::new("groups", "Board").unwrap();
        let mut group = Group::default();
        editor
            .execute(Command::PutGroups {
                groups: BTreeMap::from([("g".into(), group.clone())]),
            })
            .unwrap();
        for (name, fill, expected_fill) in [
            ("Red", Some("#ff0000"), Some("#ff0000")),
            ("Blue", Some("#0000ff80"), Some("#0000ff80")),
            ("Clear", None, None),
            ("Red again", Some("#ff0000"), Some("#ff0000")),
            ("Transparent", Some("#ff000000"), None),
        ] {
            let next = Group {
                name: name.into(),
                fill: fill.map(str::to_owned),
                ..Group::default()
            };
            let current = editor
                .execute_delta(Command::PutGroups {
                    groups: BTreeMap::from([("g".into(), next.clone())]),
                })
                .unwrap();
            let expected = Group {
                fill: expected_fill.map(str::to_owned),
                ..next
            };
            assert_eq!(current.groups["g"], expected);
            assert_eq!(
                editor.doc.get_map(GROUP_FILLS).get("g").is_some(),
                expected_fill.is_some()
            );
            let undo = editor.execute_delta(Command::Undo).unwrap();
            assert_eq!(undo.kept, 0);
            assert_eq!(undo.board.unwrap().groups["g"], group);
            let redo = editor.execute_delta(Command::Redo).unwrap();
            assert_eq!(redo.kept, 0);
            assert_eq!(redo.board.unwrap().groups["g"], expected);
            group = expected;
        }
    }

    #[test]
    fn malformed_group_fill_commands_are_atomic_and_stored_values_are_ignored() {
        let mut editor = Editor::new("groups", "Board").unwrap();
        editor
            .execute(Command::PutGroups {
                groups: BTreeMap::from([("g".into(), Group::default())]),
            })
            .unwrap();
        let version = editor.version();
        for invalid in ["#FFFFFF", "transparent", "#abc", "#zz2233", "#123456é"] {
            let groups = BTreeMap::from([
                (
                    "a".into(),
                    Group {
                        fill: Some("#ff0000".into()),
                        ..Group::default()
                    },
                ),
                (
                    "g".into(),
                    Group {
                        fill: Some(invalid.into()),
                        ..Group::default()
                    },
                ),
            ]);
            assert!(
                editor.execute(Command::PutGroups { groups }).is_err(),
                "{invalid}"
            );
            assert_eq!(editor.version(), version);
        }
        let groups = BTreeMap::from([(
            "g".into(),
            Group {
                fill: Some("#invalid".into()),
                ..Group::default()
            },
        )]);
        assert!(
            editor
                .execute(Command::PutBundle {
                    groups,
                    items: vec![node("new")]
                })
                .is_err()
        );
        assert_eq!(editor.version(), version);

        let fills = editor.doc.get_map(GROUP_FILLS);
        fills.insert("orphan", r##""#ff0000""##).unwrap();
        for invalid in ["bad JSON", "null", r#""future-style""#, r##""#ff000000""##] {
            fills.insert("g", invalid).unwrap();
            assert_eq!(
                editor.view().unwrap().groups,
                BTreeMap::from([("g".into(), Group::default())])
            );
        }
        fills.insert("g", true).unwrap();
        assert_eq!(editor.group("g").unwrap(), Group::default());
        editor
            .execute(Command::DeleteGroups {
                ids: vec!["g".into()],
            })
            .unwrap();
        assert!(fills.get("g").is_none());
    }

    #[test]
    fn a_batch_of_updates_imports_at_once_and_refuses_another_board() {
        let mut a = Editor::new("b1", "t").unwrap();
        let mut b = Editor::from_snapshot(&a.snapshot().unwrap()).unwrap();
        let mut ups = Vec::new();
        for id in ["n1", "n2"] {
            let v = a.version();
            a.execute(Command::Put { items: vec![node(id)] }).unwrap();
            ups.push(a.updates_since(&v).unwrap());
        }
        let ids: Vec<_> = b.import_updates_batch(&ups).unwrap().items.into_iter().map(|i| i.id).collect();
        assert_eq!(ids, ["n1", "n2"]);
        let other = Editor::new("b2", "t").unwrap().snapshot().unwrap();
        assert!(b.import_updates_batch(&[other]).is_err());
        assert_eq!(b.view().unwrap().id, "b1");
    }

    #[test]
    fn table_style_roundtrips_and_old_tables_without_style_load() {
        let mut tbl = node("t1");
        tbl.kind = Kind::Table;
        tbl.table = Some(Table {
            columns: vec![180., 180.],
            heights: vec![48., 48.],
            rows: vec![vec![Cell { text: "A".into(), fill: None }; 2]; 2],
            header_row: true,
            header_col: false,
        });
        let mut e = Editor::new("tbl-style", "Board").unwrap();
        e.execute(Command::Put { items: vec![tbl.clone()] }).unwrap();
        assert!(e.doc.get_map("studio:item:t1").get("tableStyle").is_none());

        let old = Editor::from_snapshot(&e.snapshot().unwrap()).unwrap().view().unwrap();
        assert_eq!(old.items[0].table_style, None);

        let mut styled = tbl.clone();
        styled.table_style = Some(TableStyle {
            header: "#4a86e8".into(),
            band1: "#ffffff".into(),
            band2: "#e8f0fe".into(),
            footer: Some("#c9daf8".into()),
            border: "#b8cef4".into(),
            footer_row: true,
        });
        e.execute(Command::Put { items: vec![styled.clone()] }).unwrap();
        let back = Editor::from_snapshot(&e.snapshot().unwrap()).unwrap().view().unwrap();
        assert_eq!(back.items[0].table_style, styled.table_style);

        // Unsetting table_style removes the optional key again.
        e.execute(Command::Put { items: vec![tbl] }).unwrap();
        assert!(e.doc.get_map("studio:item:t1").get("tableStyle").is_none());
    }

    fn undo_step(e: &mut Editor) -> usize {
        e.execute_delta(Command::Undo).unwrap().kept
    }
    fn redo_step(e: &mut Editor) -> usize {
        e.execute_delta(Command::Redo).unwrap().kept
    }
    fn bundle_groups() -> BTreeMap<String, Group> {
        BTreeMap::from([
            ("g1".to_string(), Group::default()),
            (
                "g2".to_string(),
                Group {
                    name: "Nested".to_string(),
                    parent: Some("g1".to_string()),
                    fill: Some("#123456".into()),
                    ..Default::default()
                },
            ),
        ])
    }

    #[test]
    fn put_bundle_adds_nested_groups_and_items_as_one_step() {
        let mut e = Editor::new("solo", "Board").unwrap();
        let mut inner = node("inner");
        inner.group = Some("g2".into());
        let mut outer = node("outer");
        outer.group = Some("g1".into());
        let groups = bundle_groups();
        let delta = e
            .execute_delta(Command::PutBundle {
                groups: groups.clone(),
                items: vec![inner, outer],
            })
            .unwrap();
        assert_eq!(delta.items.len(), 2);
        assert_eq!(delta.groups, groups);
        let view = e.view().unwrap();
        assert_eq!(view.items.len(), 2);
        assert_eq!(view.groups, groups);
        let group_of = |id: &str| view.items.iter().find(|n| n.id == id).unwrap().group.clone();
        assert_eq!(group_of("inner").as_deref(), Some("g2"));
        assert_eq!(group_of("outer").as_deref(), Some("g1"));
        // One undo removes the items and their groups; one redo brings both back.
        assert_eq!(undo_step(&mut e), 0);
        assert!(e.view().unwrap().items.is_empty());
        assert!(e.view().unwrap().groups.is_empty());
        assert!(e.doc.get_map(GROUP_FILLS).get("g2").is_none());
        assert_eq!(redo_step(&mut e), 0);
        let view = e.view().unwrap();
        assert_eq!(view.items.len(), 2);
        assert_eq!(view.groups, groups);
    }

    #[test]
    fn put_bundle_rejects_a_group_cycle_without_writing() {
        let mut e = Editor::new("solo", "Board").unwrap();
        let mut item = node("new");
        item.group = Some("a".into());
        let cyclic = BTreeMap::from([
            (
                "a".to_string(),
                Group {
                    name: String::new(),
                    parent: Some("b".to_string()),
                    ..Group::default()
                },
            ),
            (
                "b".to_string(),
                Group {
                    name: String::new(),
                    parent: Some("a".to_string()),
                    ..Group::default()
                },
            ),
        ]);
        let error = e
            .execute_delta(Command::PutBundle {
                groups: cyclic,
                items: vec![item],
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "Cycle in group hierarchy");
        assert!(e.view().unwrap().items.is_empty());
        assert!(e.view().unwrap().groups.is_empty());
        assert!(!e.view().unwrap().undo);

        // A cycle that closes through a group already on the board is caught too.
        e.execute(Command::PutGroups {
            groups: BTreeMap::from([("root".to_string(), Group::default())]),
        })
        .unwrap();
        let mut item = node("other");
        item.group = Some("root".into());
        let through_existing = BTreeMap::from([
            (
                "root".to_string(),
                Group {
                    name: String::new(),
                    parent: Some("child".to_string()),
                    ..Group::default()
                },
            ),
            (
                "child".to_string(),
                Group {
                    name: String::new(),
                    parent: Some("root".to_string()),
                    ..Group::default()
                },
            ),
        ]);
        assert!(
            e.execute(Command::PutBundle {
                groups: through_existing,
                items: vec![item],
            })
            .is_err()
        );
        assert!(!e.view().unwrap().items.iter().any(|n| n.id == "other"));
        assert_eq!(e.view().unwrap().groups["root"], Group::default());
    }

    #[test]
    fn put_bundle_writes_nothing_when_an_item_is_invalid() {
        let mut e = Editor::new("solo", "Board").unwrap();
        let mut bad = node("bad");
        bad.width = -5.0;
        let result = e.execute(Command::PutBundle {
            groups: bundle_groups(),
            items: vec![node("good"), bad],
        });
        assert_eq!(result.unwrap_err().to_string(), "Invalid dimensions or style");
        assert!(e.view().unwrap().items.is_empty());
        assert!(e.view().unwrap().groups.is_empty());
        assert!(!e.view().unwrap().undo);
    }

    #[test]
    fn commit_hook_and_verified_imports_inspect_spans_without_merging_or_mutating() {
        let mut a = Editor::new("b-hook", "Board").unwrap();
        let seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let seq_clone = seq.clone();
        a.set_commit_hook(move |doc, payload| {
            let id = payload.change_meta.id;
            let changes = doc.export_json_in_id_span(loro::IdSpan::new(
                id.peer,
                id.counter,
                id.counter + payload.change_meta.len as i32,
            ));
            assert_eq!(changes.len(), 1);
            let n = seq_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            Some(format!("sig:{n}"))
        });
        let base_snap = a.snapshot().unwrap();
        let base_ver = a.version();
        a.execute(Command::Put { items: vec![node("n1")] }).unwrap();
        a.execute(Command::Put { items: vec![node("n2")] }).unwrap();
        let updates = a.updates_since(&base_ver).unwrap();

        let mut b = Editor::from_snapshot(&base_snap).unwrap();
        // Rejection leaves `b` completely untouched.
        let err = b
            .import_updates_batch_verified(&[updates.clone()], |probe, before, after| {
                let mut msgs = Vec::new();
                for (peer, &end) in after.iter() {
                    let start = before.get(peer).copied().unwrap_or(0);
                    if end > start {
                        for ch in probe.export_json_in_id_span(loro::IdSpan::new(*peer, start, end)) {
                            msgs.push(ch.msg.unwrap_or_default());
                        }
                    }
                }
                assert_eq!(msgs, vec!["sig:1".to_string(), "sig:2".to_string()]);
                anyhow::bail!("rejected by verifier");
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "rejected by verifier");
        assert!(b.view().unwrap().items.is_empty());

        // Acceptance imports both commits and preserves distinct messages.
        let view = b
            .import_updates_batch_verified(&[updates], |_, _, _| Ok(()))
            .unwrap();
        assert_eq!(view.items.len(), 2);

        // `endorse` creates a signed commit referencing current frontiers without adding an undo step.
        let before_endorse = a.oplog_vv();
        a.endorse("rev-2").unwrap();
        let after_endorse = a.oplog_vv();
        assert_ne!(before_endorse, after_endorse);
        let snap = a.snapshot().unwrap();
        let mut c = Editor::from_snapshot(&base_snap).unwrap();
        assert!(c.merge_verified(&snap, |_, _, _| anyhow::bail!("deny merge")).is_err());
        assert!(c.view().unwrap().items.is_empty());
        assert_eq!(c.merge_verified(&snap, |_, _, _| Ok(())).unwrap().items.len(), 2);
    }

    #[test]
    fn pending_updates_stay_outside_live_doc_until_complete_batch_passes_verification() {
        let mut a = Editor::new("b-pend", "Board").unwrap();
        let base_snap = a.snapshot().unwrap();
        let v0 = a.version();
        a.execute(Command::Put { items: vec![node("n1")] }).unwrap();
        let u1 = a.updates_since(&v0).unwrap();
        let v1 = a.version();
        a.execute(Command::Put { items: vec![node("n2")] }).unwrap();
        let u2 = a.updates_since(&v1).unwrap();

        // Receiving `u2` without its dependency `u1` must fail and leave `b` free of pending bytes,
        // so subsequently importing `u1` alone does not surface unverified `u2`.
        let mut b = Editor::from_snapshot(&base_snap).unwrap();
        let refused = b.import_updates_verified(&u2, |_, _, _| Ok(())).unwrap_err();
        assert!(is_missing_history(&refused), "{refused:#}");
        let view_after_u1 = b.import_updates_verified(&u1, |_, _, _| Ok(())).unwrap();
        assert_eq!(
            view_after_u1.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["n1"]
        );

        // Sending the complete out-of-order batch `[u2, u1]` resolves dependencies and passes verification.
        let mut c = Editor::from_snapshot(&base_snap).unwrap();
        let view_batch = c
            .import_updates_batch_verified(&[u2, u1], |_probe, before, after| {
                let mut seen = 0usize;
                for (peer, &end) in after.iter() {
                    let start = before.get(peer).copied().unwrap_or(0);
                    if end > start {
                        seen += 1;
                    }
                }
                anyhow::ensure!(seen > 0, "expected verified changes");
                Ok(())
            })
            .unwrap();
        assert_eq!(view_batch.items.len(), 2);
    }

    #[test]
    fn from_snapshot_returns_missing_history_for_incremental_updates() {
        let mut a = Editor::new("b-first", "Board").unwrap();
        let v0 = a.version();
        a.execute(Command::Put { items: vec![node("n1")] }).unwrap();
        let delta = a.updates_since(&v0).unwrap();
        let err = Editor::from_snapshot(&delta).err().expect("expected MissingHistory");
        assert!(is_missing_history(&err), "incremental delta must return MissingHistory: {err:#}");

        // A concurrent update with no pending deps that still lacks `studio.id` also returns MissingHistory.
        let bare = LoroDoc::new();
        bare.get_map("studio:item:x").insert("id", "x").unwrap();
        bare.commit();
        let bare_bytes = bare.export(ExportMode::Snapshot).unwrap();
        let err = Editor::from_snapshot(&bare_bytes).err().expect("expected MissingHistory");
        assert!(is_missing_history(&err), "update without studio.id must return MissingHistory: {err:#}");
    }

    const H1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const P1: &str = "3333333333333333333333333333333333333333333333333333333333333333";
    const B1: &str = "0123456789abcdef-1";
    const B2: &str = "0123456789abcdef-2";
    fn link_json(h: &str, p: &str, b: &str) -> Value {
        serde_json::json!({"forAsset": h, "preview": p, "binding": b})
    }
    fn image(id: &str, h: &str) -> Node {
        let mut n = node(id);
        n.kind = Kind::Image;
        n.asset = Some(h.into());
        n
    }
    fn stored_version(e: &Editor) -> u32 { read::<u32>(&e.doc.get_map("studio"), "version").unwrap() }

    #[test]
    fn legacy_snapshot_loads_without_rewriting_document() {
        // Build the legacy wire shape directly, independently of the current writer.
        let doc = LoroDoc::new();
        let meta = doc.get_map("studio");
        write(&meta, "version", &2u32).unwrap();
        write(&meta, "id", &"legacy").unwrap();
        write(&meta, "title", &"Board").unwrap();
        let fields = serde_json::to_value(image("a", H1)).unwrap();
        for (key, value) in fields.as_object().unwrap() {
            write(&doc.get_map("studio:item:a"), key, value).unwrap();
        }
        doc.get_map("studio:items").insert("a", true).unwrap();
        doc.commit();
        let snapshot = doc.export(ExportMode::Snapshot).unwrap();
        let before = doc.oplog_vv();
        let e = Editor::from_snapshot(&snapshot).unwrap();
        assert!(!doc_fields(&e, "a").contains_key("linkedImage"));
        assert!(OPTIONAL_KEYS.contains(&"linkedImage") && node_keys().contains("linkedImage"));
        assert_eq!(e.view().unwrap().version, 2);
        assert_eq!(e.oplog_vv(), before);
    }

    #[test]
    fn first_link_write_raises_to_v3_and_it_is_sticky() {
        let mut e = Editor::new("sticky", "Board").unwrap();
        e.execute(Command::Put { items: vec![image("a", H1)] }).unwrap();
        // A refused write leaves the version alone.
        assert!(e.execute(patch("a", "linkedImage", link_json(H2, P1, B1))).is_err());
        assert_eq!(stored_version(&e), VERSION);
        e.execute(patch("a", "linkedImage", link_json(H1, P1, B1))).unwrap();
        assert_eq!(stored_version(&e), LINKED_VERSION);
        assert_eq!(e.item("a").unwrap().linked_image.unwrap().binding, B1);
        // Undo, redo and delete never lower it; history may still hold the link.
        e.execute(Command::Undo).unwrap();
        assert!(e.item("a").unwrap().linked_image.is_none());
        assert_eq!(stored_version(&e), LINKED_VERSION);
        e.execute(Command::Redo).unwrap();
        assert!(e.item("a").unwrap().linked_image.is_some());
        e.execute(Command::Delete { ids: vec!["a".into()] }).unwrap();
        assert_eq!(stored_version(&e), LINKED_VERSION);
        let bytes = e.snapshot().unwrap();
        let again = Editor::from_snapshot(&bytes).unwrap();
        assert_eq!(again.view().unwrap().version, LINKED_VERSION);
        // Use the pre-feature reader's exact version check on the stored document.
        let legacy = LoroDoc::new();
        legacy.import(&bytes).unwrap();
        let legacy_check = || -> Result<()> {
            let version: u32 = read(&legacy.get_map("studio"), "version")?;
            ensure!(version == 2, "Unsupported board version {version}");
            Ok(())
        };
        assert_eq!(legacy_check().unwrap_err().to_string(), "Unsupported board version 3");
    }

    #[test]
    fn rejects_v2_descriptors_and_sticky_reader_downgrades() {
        let mut local = Editor::new("sticky", "Board").unwrap();
        local.execute(Command::Put { items: vec![image("a", H1)] }).unwrap();
        let invalid = Editor::from_snapshot(&local.snapshot().unwrap()).unwrap();
        invalid.doc.get_map("studio:item:a")
            .insert("linkedImage", link_json(H2, P1, B1).to_string()).unwrap();
        invalid.doc.commit();
        assert!(Editor::from_snapshot(&invalid.snapshot().unwrap()).is_err());
        invalid.doc.get_map("studio:items").delete("a").unwrap();
        invalid.doc.commit();
        assert!(Editor::from_snapshot(&invalid.snapshot().unwrap()).is_err());

        local.execute(patch("a", "linkedImage", link_json(H1, P1, B1))).unwrap();
        local.execute(Command::Undo).unwrap();
        let remote = Editor::from_snapshot(&local.snapshot().unwrap()).unwrap();
        let before = local.oplog_vv();
        write(&remote.doc.get_map("studio"), "version", &2u32).unwrap();
        remote.doc.commit();
        assert_eq!(remote.view().unwrap().version, 2);
        assert!(local.merge(&remote.snapshot().unwrap()).is_err());
        assert!(local.import_updates(&remote.updates_since(&before.encode()).unwrap()).is_err());
        assert_eq!(local.oplog_vv(), before);
        assert_eq!(local.view().unwrap().version, 3);
    }

    #[test]
    fn future_and_unknown_versions_are_refused() {
        for bad in [1u32, 4, 99] {
            let e = Editor::new("future", "Board").unwrap();
            write(&e.doc.get_map("studio"), "version", &bad).unwrap();
            e.doc.commit();
            let err = Editor::from_snapshot(&e.snapshot().unwrap()).err().expect("refused");
            assert!(err.to_string().contains(&format!("Unsupported board version {bad}")), "{err}");
        }
    }

    #[test]
    fn malformed_descriptors_fail_before_stale_normalization() {
        let mut e = Editor::new("bad", "Board").unwrap();
        e.execute(Command::Put { items: vec![image("a", H1), node("r")] }).unwrap();
        let upper = "A".repeat(64);
        let cases = [
            link_json(&upper, P1, B1),
            link_json(H2, "short", B1),
            link_json(H1, P1, ""),
            link_json(H1, P1, "has space"),
            link_json(H2, P1, "general-purpose-id"),
            link_json(H2, P1, "0123456789abcdef-01"),
            serde_json::json!({"forAsset": H1, "preview": P1, "binding": B1, "path": "/tmp/x"}),
            serde_json::json!({"forAsset": H1, "preview": P1}),
            Value::from("not an object"),
        ];
        for bad in &cases {
            assert!(e.execute(patch("a", "linkedImage", bad.clone())).is_err(), "{bad}");
        }
        // Only images may carry one.
        assert!(e.execute(patch("r", "linkedImage", link_json(H1, P1, B1))).is_err());
        assert_eq!(stored_version(&e), VERSION);
        assert!(!doc_fields(&e, "a").contains_key("linkedImage"));
        write(&e.doc.get_map("studio"), "version", &LINKED_VERSION).unwrap();
        let item = e.doc.get_map("studio:item:a");
        for bad in &cases {
            item.insert("linkedImage", bad.to_string()).unwrap();
            assert!(e.view().is_err(), "{bad}");
        }
        item.insert("linkedImage", link_json(H2, P1, B1).to_string()).unwrap();
        assert!(e.item("a").unwrap().linked_image.is_none());
        e.doc.get_map("studio:item:r").insert("linkedImage", link_json(H2, P1, B1).to_string()).unwrap();
        assert!(e.view().is_err());
    }

    #[test]
    fn descriptor_round_trips_through_put_patch_deltas_and_clears() {
        let mut e = Editor::new("rt", "Board").unwrap();
        let mut n = image("a", H1);
        n.linked_image = Some(LinkedImage { for_asset: H1.into(), preview: P1.into(), binding: B1.into() });
        let delta = e.execute_delta(Command::Put { items: vec![n.clone()] }).unwrap();
        assert_eq!(delta.items[0].linked_image, n.linked_image);
        assert_eq!(stored_version(&e), LINKED_VERSION);
        assert_eq!(doc_fields(&e, "a")["linkedImage"], link_json(H1, P1, B1));
        // Patch to null clears the key entirely.
        let delta = e.execute_delta(patch("a", "linkedImage", Value::Null)).unwrap();
        assert!(delta.items[0].linked_image.is_none());
        assert!(!doc_fields(&e, "a").contains_key("linkedImage"));
        // Put without the field clears too, and undo/redo restore it.
        e.execute(patch("a", "linkedImage", link_json(H1, P1, B2))).unwrap();
        e.execute(Command::Put { items: vec![image("a", H1)] }).unwrap();
        assert!(e.item("a").unwrap().linked_image.is_none());
        e.execute(Command::Undo).unwrap();
        assert_eq!(e.item("a").unwrap().linked_image.unwrap().binding, B2);
        e.execute(Command::Redo).unwrap();
        assert!(e.item("a").unwrap().linked_image.is_none());
    }

    #[test]
    fn replace_clears_the_descriptor() {
        let mut e = Editor::new("replace", "Board").unwrap();
        e.execute(Command::Put { items: vec![image("a", H1)] }).unwrap();
        e.execute(patch("a", "linkedImage", link_json(H1, P1, B1))).unwrap();
        e.execute(patch("a", "asset", Value::from(H2))).unwrap();
        let item = e.item("a").unwrap();
        assert_eq!(item.asset.as_deref(), Some(H2));
        assert!(item.linked_image.is_none());
        assert!(!doc_fields(&e, "a").contains_key("linkedImage"));
    }

    #[test]
    fn concurrent_replace_makes_the_remote_descriptor_stale() {
        let mut a = Editor::new("stale", "Board").unwrap();
        a.execute(Command::Put { items: vec![image("n", H1)] }).unwrap();
        let mut b = Editor::from_snapshot(&a.snapshot().unwrap()).unwrap();
        a.execute(patch("n", "linkedImage", link_json(H1, P1, B1))).unwrap();
        b.execute(patch("n", "asset", Value::from(H2))).unwrap();
        let view = a.merge(&b.snapshot().unwrap()).unwrap();
        let n = view.items.iter().find(|i| i.id == "n").unwrap();
        assert_eq!(n.asset.as_deref(), Some(H2));
        assert!(n.linked_image.is_none(), "descriptor for H1 must be ignored once H2 won");
        // The other direction converges to the same view.
        let view_b = b.merge(&a.snapshot().unwrap()).unwrap();
        assert_eq!(view_b.items, view.items);
        assert_eq!(view_b.version, LINKED_VERSION);
    }

    #[test]
    fn history_assets_and_links_cover_previews() {
        let mut e = Editor::new("hist", "Board").unwrap();
        e.execute(Command::Put { items: vec![image("a", H1)] }).unwrap();
        e.execute(patch("a", "linkedImage", link_json(H1, P1, B1))).unwrap();
        e.execute(patch("a", "linkedImage", Value::Null)).unwrap();
        let assets = e.history_assets();
        assert!(assets.contains(P1) && assets.contains(H1));
        assert!(e.history_links().iter().any(|l| l.binding == B1));
    }

    #[test]
    fn history_embedded_assets_skip_only_pure_links() {
        // Created linked, never transitioned: H is not needed locally, P is.
        let mut e = Editor::new("hist2", "Board").unwrap();
        let mut linked = image("a", H1);
        linked.linked_image = Some(LinkedImage { for_asset: H1.into(), preview: P1.into(), binding: B1.into() });
        e.execute(Command::Put { items: vec![linked] }).unwrap();
        assert!(!e.history_embedded_assets().contains(H1));
        assert!(e.history_assets().contains(P1));
        // An embedded twin or a transition keeps H required.
        e.execute(Command::Put { items: vec![image("t", H1)] }).unwrap();
        assert!(e.history_embedded_assets().contains(H1));
        let mut e = Editor::new("hist3", "Board").unwrap();
        e.execute(Command::Put { items: vec![image("a", H1)] }).unwrap();
        e.execute(patch("a", "linkedImage", link_json(H1, P1, B1))).unwrap();
        assert!(e.history_embedded_assets().contains(H1), "undo of Embed to Link needs H");
    }
}
