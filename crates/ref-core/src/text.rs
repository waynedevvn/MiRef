//! Connects board items to the shared Rust text core.
use ref_editor::{Kind, Node as Item, TextFormat, TextPara, TextRun};
use ref_text::{Block, Laid, Line, Para, Span, Style};

/// Built-in font families offered in text controls and font cycling (`⌥⌘.` / `⌥⌘,`).
pub const FONT_FAMILIES: [&str; 3] = ["Open Sans", "Plus Jakarta Sans", "IBM Plex Mono"];
const COPIED_TEXT_FORMAT_KEY: &str = ":text:copied-format";
const INDENT_STEP: f64 = 40.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Affinity {
    #[default]
    Downstream,
    Upstream,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Direction {
    #[default]
    Forward,
    Backward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    Char { anchor: usize },
    Word { anchor_start: usize, anchor_end: usize },
    Paragraph { anchor_start: usize, anchor_end: usize },
}

/// Transient inline text-editing pointer and navigation state owned by [`crate::Core`].
#[derive(Default)]
pub(crate) struct State {
    drag: Option<DragMode>,
    anchor: usize,
    focus: usize,
    direction: Direction,
    affinity: Affinity,
    preferred_x: Option<f64>,
    last_synced_range: Option<std::ops::Range<usize>>,
}

impl State {
    pub(crate) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }
}

/// Return the CSS-like weight used by the text engine.
pub fn weight_of(run: &TextRun) -> u16 {
    let weight = if run.weight > 0 { run.weight } else if run.bold { 700 } else { 400 };
    (((weight as f32 / 100.).round() as u16) * 100).clamp(100, 900)
}
/// Return the font family for a text run.
pub fn family_of(run: &TextRun) -> String { run.font.clone() }
fn style_of(run: &TextRun) -> Style {
    Style { family: run.font.clone(), size: run.size, weight: weight_of(run), italic: run.italic, spacing: run.spacing }
}
/// Ascent, and everything below the baseline including the font's line gap, in pixels.
pub fn metrics(run: &TextRun) -> (f64, f64) {
    let m = ref_text::line_metrics(&style_of(run));
    (m.ascent, m.descent + m.gap)
}

/// Build the default run for an item.
pub fn base_run(i: &Item) -> TextRun {
    let color = i.text_color.clone().unwrap_or_else(|| {
        if matches!(i.kind, Kind::Text) { i.fill.clone() } else { "#202936".into() }
    });
    TextRun {
        len: i.text.chars().count() as u32,
        size: i.font_size,
        color,
        bold: false,
        italic: false,
        underline: false,
        strike: false,
        font: "Open Sans".into(),
        weight: 400,
        spacing: 0.,
        highlight: None,
    }
}
/// Build a plain run for table and canvas labels.
pub fn plain_run(size: f64, weight: u16, color: &str) -> TextRun {
    TextRun {
        len: 0,
        size,
        color: color.into(),
        bold: weight >= 600,
        italic: false,
        underline: false,
        strike: false,
        font: "Open Sans".into(),
        weight,
        spacing: 0.,
        highlight: None,
    }
}
/// PureRef 2.1.3 Comfortable note padding (`items_notes.style = 0`).
pub const NOTE_PAD_COMFORTABLE: [f64; 2] = [16., 16.];
/// PureRef 2.1.3 Compact note padding (`items_notes.style = 1`).
pub const NOTE_PAD_COMPACT: [f64; 2] = [4., 4.];

/// Return PureRef-matching padding for a note/text style (`false` = Comfortable, `true` = Compact).
pub const fn style_padding(compact: bool) -> [f64; 2] {
    if compact { NOTE_PAD_COMPACT } else { NOTE_PAD_COMFORTABLE }
}

/// Return item text padding, using the style default when `text_format` is absent.
pub fn padding(i: &Item) -> [f64; 2] {
    i.text_format.as_ref().map_or_else(
        || if matches!(i.kind, Kind::Note | Kind::Text) { style_padding(i.compact) } else { [12., 12.] },
        |f| f.padding,
    )
}

/// A positioned text fragment produced by layout.
pub struct Fragment {
    /// Fragment text.
    pub text: String,
    /// Horizontal position in item pixels.
    pub x: f64,
    /// Vertical position in item pixels.
    pub y: f64,
    /// Baseline position in item pixels.
    pub baseline: f64,
    /// Fragment width in item pixels.
    pub width: f64,
    /// Index of the source text run.
    pub run: usize,
}
/// Measured text layout in item pixels.
pub struct Layout {
    /// Text runs used for layout.
    pub runs: Vec<TextRun>,
    /// Positioned fragments.
    pub fragments: Vec<Fragment>,
    /// Total measured width.
    pub width: f64,
    /// Total measured height.
    pub height: f64,
}

pub fn single_line_tag(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n', '\u{2028}', '\u{2029}'], " ")
}

/// The text an inline editor is changing. A tag edits its own text; a swatch edits its label or its hex.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InlineField {
    #[default]
    Text,
    SwatchLabel,
    SwatchHex,
}

/// Zero-width mark that keeps a live preview non-blank without showing anything.
pub const BLANK_GUARD: char = '\u{200b}';

/// Footer rows of a swatch as `[x, top, width, height]` plus the font size of each row.
pub struct SwatchRows {
    pub band: f64,
    pub hex: Option<[f64; 4]>,
    pub label: Option<[f64; 4]>,
    pub hex_size: f64,
    pub label_size: f64,
}

/// Row geometry of a swatch, shared by the canvas painter and the inline editor.
pub fn swatch_rows(i: &Item) -> SwatchRows {
    let k = i.font_size / 9.5;
    let pad = 6. * k;
    let blank = i.name.trim().is_empty();
    let band = if blank {
        (i.height - 23.9 * k).clamp(0., i.height)
    } else {
        i.height * crate::theme::CANVAS_SWATCH_BAND
    };
    let max_w = (i.width - 2. * pad).max(1.);
    let code = 9. * k;
    let top = if blank { band + (i.height - band - code * 1.3) / 2. } else { band + 5. * k };
    let hex = (top + code * 1.3 <= i.height).then_some([pad, top, max_w, code * 1.3]);
    let name_top = top + 13. * k;
    let label = (!blank && name_top + i.font_size * 1.3 <= i.height).then_some([pad, name_top, max_w, i.font_size * 1.3]);
    SwatchRows { band, hex, label, hex_size: code, label_size: i.font_size }
}

/// The field a double-click at swatch-local `y` edits (`None` in the colour band or with no row).
pub fn swatch_field_at(i: &Item, y: f64) -> Option<InlineField> {
    let rows = swatch_rows(i);
    if y < rows.band {
        return None;
    }
    match (rows.hex, rows.label) {
        (Some(_), Some(label)) => Some(if y >= label[1] - 2. { InlineField::SwatchLabel } else { InlineField::SwatchHex }),
        (Some(_), None) => Some(InlineField::SwatchHex),
        (None, Some(_)) => Some(InlineField::SwatchLabel),
        (None, None) => None,
    }
}

/// The text shown in an inline field of `item`: what the editor starts with and what it types into.
pub fn field_text(item: &Item, field: InlineField) -> String {
    match field {
        InlineField::Text => item.text.clone(),
        InlineField::SwatchLabel => item.name.replace(BLANK_GUARD, ""),
        // Only a live preview carries the typed hex (it always ends with the guard mark).
        InlineField::SwatchHex if !item.text.contains(BLANK_GUARD) => item.fill.to_lowercase(),
        InlineField::SwatchHex => item.text.replace(BLANK_GUARD, ""),
    }
}

/// A one-line text item laid over the swatch row being edited, so the caret and selection use the text layout.
pub fn swatch_edit_item(i: &Item, field: InlineField) -> Option<Item> {
    let rows = swatch_rows(i);
    let (row, size, font, weight) = match field {
        InlineField::SwatchHex => (rows.hex?, rows.hex_size, "IBM Plex Mono", 400),
        InlineField::SwatchLabel => (rows.label?, rows.label_size, "Plus Jakarta Sans", 400),
        InlineField::Text => return None,
    };
    let buffer = field_text(i, field);
    let mut run = plain_run(size, weight, "#000000");
    run.font = font.into();
    run.len = buffer.chars().count() as u32;
    let mut proxy = i.clone();
    let (sin, cos) = i.rotation.to_radians().sin_cos();
    let (dx, dy) = (row[0] + row[2] / 2. - i.width / 2., row[1] + row[3] / 2. - i.height / 2.);
    let centre = [i.x + i.width / 2. + dx * cos - dy * sin, i.y + i.height / 2. + dx * sin + dy * cos];
    proxy.kind = Kind::Text;
    proxy.text = buffer;
    proxy.x = centre[0] - row[2] / 2.;
    proxy.y = centre[1] - row[3] / 2.;
    proxy.width = row[2];
    proxy.height = row[3];
    proxy.font_size = size;
    proxy.text_scale = 1.;
    proxy.text_box = None;
    proxy.keep_screen_size = false;
    proxy.text_format = Some(TextFormat { runs: vec![run], paras: Vec::new(), padding: [0., 0.] });
    Some(proxy)
}

pub fn tag_run(item: &Item) -> TextRun {
    let mut run = plain_run(item.font_size, 500, "#000000");
    run.font = "Plus Jakarta Sans".into();
    run
}

const TAG_PADDING_SCALE: f64 = 10. / 11.;
const TAG_DOT_SCALE: f64 = 0.65;
const TAG_FLAG_HEIGHT_SCALE: f64 = 0.42;
const TAG_FLAG_WIDTH_SCALE: f64 = 0.4;

pub fn tag_insets(item: &Item) -> [f64; 2] {
    use ref_editor::TagShape;
    let pad = item.font_size * TAG_PADDING_SCALE;
    let left = if item.tag_shape == TagShape::Dot { pad + tag_dot_diameter(item) + pad / 2. } else { pad };
    let right = if item.tag_shape == TagShape::Flag { pad + tag_flag_tip(item) } else { pad };
    [left, right]
}

pub fn tag_dot_diameter(item: &Item) -> f64 {
    (item.font_size * TAG_DOT_SCALE).min(item.height).min(item.width)
}

pub fn tag_flag_tip(item: &Item) -> f64 {
    (item.height * TAG_FLAG_HEIGHT_SCALE).min(item.width * TAG_FLAG_WIDTH_SCALE)
}

pub(crate) fn measure_tag(text: &str, run: &TextRun) -> f64 {
    ref_text::measure(text, &style_of(run))
}

pub(crate) fn fitted_tag_width(item: &Item, shape: ref_editor::TagShape, label: &str) -> f64 {
    use ref_editor::TagShape;
    let pad = item.font_size * TAG_PADDING_SCALE;
    let base = measure_tag(&single_line_tag(label), &tag_run(item)) + 2. * pad + 1.;
    let width = match shape {
        TagShape::Dot => base + (item.font_size * TAG_DOT_SCALE).min(item.height) + pad / 2.,
        // The tip is capped by height or by a fraction of the final width.
        TagShape::Flag => (base + item.height * TAG_FLAG_HEIGHT_SCALE).min(base / (1. - TAG_FLAG_WIDTH_SCALE)),
        _ => base,
    };
    item.width.max(width)
}

fn laid_out(i: &Item) -> (Vec<TextRun>, Laid) {
    if i.kind == Kind::Chip {
        let run = tag_run(i);
        let style = style_of(&run);
        let text = single_line_tag(&i.text);
        let spans = [Span { style: style.clone(), len: text.chars().count() as u32 }];
        let [left, _] = tag_insets(i);
        let mut laid = ref_text::layout(&Block {
            text: &text, spans: &spans, base: &style, paras: &[], padding: [left, 0.], size: None, center_y: false,
        });
        if let Some(line) = laid.lines.first() {
            let (ascent, descent) = metrics(&run);
            let dy = (i.height + ascent - descent) / 2. - line.baseline;
            for piece in &mut laid.pieces {
                piece.y += dy;
                piece.baseline += dy;
            }
            for line in &mut laid.lines {
                line.y += dy;
                line.baseline += dy;
                line.caret_y += dy;
            }
        }
        return (vec![run], laid);
    }
    let base = base_run(i);
    let format = i.text_format.as_ref();
    let runs: Vec<TextRun> = format
        .filter(|f| !f.runs.is_empty())
        .map_or_else(|| vec![base.clone()], |f| f.runs.clone());
    let spans: Vec<Span> = runs
        .iter()
        .map(|r| Span { style: style_of(r), len: r.len })
        .collect();
    let paras: Vec<Para> = format
        .map_or_else(Vec::new, |f| f.paras.iter().map(|p| Para {
            align: p.align as u8,
            top: p.top,
            bottom: p.bottom,
            line_height: p.line_height,
            indent: p.indent,
        }).collect());
    // A note/text item has ONE alignment (the first paragraph's): a mixed paragraph list (left from an
    // older style switch, centred from a typed Enter) must never show lines aligned differently.
    let mut paras = paras;
    if matches!(i.kind, Kind::Text | Kind::Note)
        && let Some(align) = paras.first().map(|p| p.align)
    {
        for para in &mut paras {
            para.align = align;
        }
    }
    let is_shape = matches!(i.kind, Kind::Rectangle | Kind::Ellipse);
    let (box_origin, box_size, box_padding) = if is_shape {
        let scale = safe_scale(i);
        let [bx, by, bw, bh] = crate::markup::shape_text_box(i);
        let w = (bw / scale).max(1.0);
        let h = (bh / scale).max(1.0);
        let [px, py] = padding(i);
        (
            [bx / scale, by / scale],
            Some([w, h]),
            [px.min(w * 0.25), py.min(h * 0.25)],
        )
    } else {
        ([0.0, 0.0], i.text_box, padding(i))
    };
    // A shape's label sits at the top unless the shape is marked compact: a button, its words in the middle.
    let center_y = (if is_shape { i.compact } else { matches!(i.kind, Kind::Text | Kind::Note) && !i.compact })
        && !paras.is_empty()
        && paras.iter().all(|p| p.align == 1);
    let mut laid = ref_text::layout(&Block {
        text: &i.text,
        spans: &spans,
        base: &style_of(&base),
        paras: &paras,
        padding: box_padding,
        size: box_size,
        center_y,
    });
    if is_shape {
        let [ox, oy] = box_origin;
        for piece in &mut laid.pieces {
            piece.x += ox;
            piece.y += oy;
            piece.baseline += oy;
        }
        for line in &mut laid.lines {
            line.x += ox;
            line.y += oy;
            line.baseline += oy;
            line.caret_y += oy;
            for cx in &mut line.char_x {
                *cx += ox;
            }
        }
    }
    (runs, laid)
}

/// Layout in the note's own pixels. Camera zoom and item scale never change wrapping.
/// Measure and lay out an item's text.
pub fn layout(i: &Item) -> Layout {
    let (runs, laid) = laid_out(i);
    let fragments = laid
        .pieces
        .into_iter()
        .map(|p| Fragment {
            text: p.text,
            x: p.x,
            y: p.y,
            baseline: p.baseline,
            width: p.width,
            run: p.span,
        })
        .collect();
    Layout { runs, fragments, width: laid.width, height: laid.height }
}
/// After an edit the box follows its text, as in Studio.
pub fn fit(i: &mut Item) {
    let box_size = layout(i);
    i.width = box_size.width * i.text_scale;
    i.height = box_size.height * i.text_scale;
}
/// When a board opens, Studio measures every text box again and keeps its centre where it was.
pub fn fit_centered(i: &mut Item) {
    let (w, h) = (i.width, i.height);
    fit(i);
    if (i.width - w).abs() <= 0.5 && (i.height - h).abs() <= 0.5 { (i.width, i.height) = (w, h); return; }
    i.x += (w - i.width) / 2.;
    i.y += (h - i.height) / 2.;
}
/// Where an item sits in the world at camera `zoom`. A "keep size on screen" item stores its size in screen
/// pixels: it keeps its top-left corner (the anchor) and scales by `1 / zoom`, so it looks the same at any zoom.
pub fn on_screen(i: &Item, zoom: f64) -> std::borrow::Cow<'_, Item> {
    if !i.keep_screen_size || !(zoom.is_finite() && zoom > 0.) || zoom == 1. { return std::borrow::Cow::Borrowed(i) }
    std::borrow::Cow::Owned(rescale(i.clone(), 1. / zoom))
}
/// Undo [`on_screen`] on an item a gesture moved or resized, giving the size to store.
pub fn from_screen(i: Item, zoom: f64) -> Item {
    if !i.keep_screen_size || !(zoom.is_finite() && zoom > 0.) || zoom == 1. { return i }
    rescale(i, zoom)
}
fn rescale(mut i: Item, k: f64) -> Item {
    i.width *= k; i.height *= k; i.text_scale *= k; i.stroke_width *= k;
    i
}
/// Keeps character styles attached to the characters that survive an edit.
pub fn retext(mut format: TextFormat, old: &str, next: &str) -> TextFormat {
    let (a, b): (Vec<char>, Vec<char>) = (old.chars().collect(), next.chars().collect());
    let limit = a.len().min(b.len());
    let pre = (0..limit).take_while(|&n| a[n] == b[n]).count();
    let suf = (0..limit - pre).take_while(|&n| a[a.len() - 1 - n] == b[b.len() - 1 - n]).count();
    let (removed, added) = (a.len() - pre - suf, b.len() - pre - suf);
    let mut position = 0;
    for run in &mut format.runs {
        let (start, end) = (position, position + run.len as usize);
        position = end;
        let cut = end.min(pre + removed).saturating_sub(start.max(pre));
        run.len -= cut as u32;
    }
    let (mut target, mut consumed) = (0, 0);
    for (index, run) in format.runs.iter().enumerate() {
        target = index;
        if pre <= consumed + run.len as usize { break; }
        consumed += run.len as usize;
    }
    if let Some(run) = format.runs.get_mut(target) { run.len += added as u32; }
    let first = a[..pre].iter().filter(|c| **c == '\n').count();
    let gone = a[pre..pre + removed].iter().filter(|c| **c == '\n').count();
    let new = b[pre..pre + added].iter().filter(|c| **c == '\n').count();
    if let Some(para) = format.paras.get(first).cloned() {
        let end = (first + 1 + gone).min(format.paras.len());
        format.paras.splice((first + 1).min(end)..end, std::iter::repeat_n(para, new));
    }
    if format.runs.iter().any(|r| r.len > 0) { format.runs.retain(|r| r.len > 0); }
    format
}
/// Word wrap for table cells.
/// Wrap text to a width using a run's style.
pub fn wrap(text: &str, run: &TextRun, width: f64) -> Vec<String> { ref_text::wrap(text, &style_of(run), width) }

fn safe_scale(item: &Item) -> f64 {
    if item.text_scale.is_finite() && item.text_scale > 0. { item.text_scale } else { 1. }
}

fn text_to_world(item: &Item, local: [f64; 2]) -> [f64; 2] {
    let scale = safe_scale(item);
    let lx = local[0] * scale;
    let ly = local[1] * scale;
    if item.rotation == 0. {
        [item.x + lx, item.y + ly]
    } else {
        let (sa, ca) = item.rotation.to_radians().sin_cos();
        let dx = lx - item.width / 2.;
        let dy = ly - item.height / 2.;
        [item.x + item.width / 2. + dx * ca - dy * sa, item.y + item.height / 2. + dx * sa + dy * ca]
    }
}

/// On-screen rotation of `item`'s text in radians (clockwise, about the centre of each caret or
/// selection rect from [`crate::Core::text_selection_rects`] / [`crate::Core::edit_caret`]).
/// Zero for unrotated items; a flipped view mirrors the angle.
pub fn screen_angle(item: &Item, camera: &crate::camera::Camera) -> f64 {
    if item.rotation == 0. || !item.rotation.is_finite() {
        return 0.;
    }
    let a = item.rotation.to_radians();
    if camera.flip_x { -a } else { a }
}

/// Axis-aligned bounds `[x, y, w, h]` of `rect` turned by `angle` radians about its centre.
pub fn rotated_bounds(rect: [f64; 4], angle: f64) -> [f64; 4] {
    if angle == 0. {
        return rect;
    }
    let (s, c) = angle.sin_cos();
    let (w, h) = (rect[2] * c.abs() + rect[3] * s.abs(), rect[2] * s.abs() + rect[3] * c.abs());
    let (cx, cy) = (rect[0] + rect[2] / 2., rect[1] + rect[3] / 2.);
    [cx - w / 2., cy - h / 2., w, h]
}

fn world_to_text(item: &Item, world: [f64; 2]) -> [f64; 2] {
    let scale = safe_scale(item);
    let (lx, ly) = if item.rotation == 0. {
        (world[0] - item.x, world[1] - item.y)
    } else {
        let (sa, ca) = (-item.rotation).to_radians().sin_cos();
        let dx = world[0] - item.x - item.width / 2.;
        let dy = world[1] - item.y - item.height / 2.;
        (dx * ca - dy * sa + item.width / 2., dx * sa + dy * ca + item.height / 2.)
    };
    [lx / scale, ly / scale]
}

fn line_for_offset(laid: &Laid, offset: usize, affinity: Affinity) -> usize {
    if laid.lines.is_empty() {
        return 0;
    }
    let off = offset.min(laid.total_chars);
    for (idx, line) in laid.lines.iter().enumerate() {
        if off < line.start || off < line.end {
            return idx;
        }
        if off == line.end {
            if line.hard_break || affinity == Affinity::Upstream || idx + 1 >= laid.lines.len() {
                return idx;
            }
        }
    }
    laid.lines.len() - 1
}

fn line_at_y(laid: &Laid, local_y: f64) -> usize {
    if laid.lines.is_empty() {
        return 0;
    }
    if local_y < laid.lines[0].y {
        return 0;
    }
    for (idx, line) in laid.lines.iter().enumerate() {
        let bottom = line.y + line.height;
        if local_y < bottom {
            return idx;
        }
        if let Some(next) = laid.lines.get(idx + 1)
            && local_y < next.y
        {
            return if local_y - bottom <= next.y - local_y { idx } else { idx + 1 };
        }
    }
    laid.lines.len() - 1
}

fn index_in_line(line: &Line, local_x: f64, for_nav: bool) -> (usize, Affinity) {
    let xs = &line.char_x;
    if xs.len() <= 1 {
        return (line.start, Affinity::Downstream);
    }
    if local_x <= xs[0] {
        return (line.start, Affinity::Downstream);
    }
    let max_k = if for_nav && !line.hard_break && line.trimmed_end < line.end {
        line.trimmed_end - line.start
    } else {
        xs.len() - 1
    };
    for k in 0..max_k {
        let mid = (xs[k] + xs[k + 1]) * 0.5;
        if local_x < mid {
            return (line.start + k, Affinity::Downstream);
        }
    }
    if line.hard_break {
        (line.start + max_k, Affinity::Downstream)
    } else if line.trimmed_end < line.end {
        let end_idx = if for_nav { line.trimmed_end } else { line.end - 1 };
        (end_idx, Affinity::Downstream)
    } else {
        (line.end, Affinity::Upstream)
    }
}

fn index_and_affinity_at(item: &Item, screen: [f64; 2], camera: &crate::camera::Camera) -> (usize, Affinity) {
    let (_, laid) = laid_out(item);
    if laid.lines.is_empty() {
        return (0, Affinity::Downstream);
    }
    let world = camera.to_world(screen);
    let local = world_to_text(item, world);
    let line_idx = line_at_y(&laid, local[1]);
    index_in_line(&laid.lines[line_idx], local[0], false)
}

fn caret_layout_box(laid: &Laid, _runs: &[TextRun], offset: usize, affinity: Affinity) -> (usize, f64, f64, f64) {
    if laid.lines.is_empty() {
        return (0, 0., 0., 16.);
    }
    let line_idx = line_for_offset(laid, offset, affinity);
    let line = &laid.lines[line_idx];
    let local = offset.clamp(line.start, line.end) - line.start;
    let x = line.char_x.get(local).copied().unwrap_or(line.x);
    // The visual line box, exactly like the selection highlight, so the caret spans the line.
    let (y, h) = (line.y, line.height);
    (line_idx, x, y, h)
}

/// Where and how to draw the text caret, in screen pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct CaretShape {
    /// Upright box `[x, y, w, h]` (turn it by [`screen_angle`] about its centre when the item is
    /// rotated): `h` is ascent + descent of the run at the caret, `w` is screen-constant.
    pub rect: [f64; 4],
    /// Distance of the baseline below the top of `rect`.
    pub baseline: f64,
    /// Rightward lean in radians (the run's italic angle; 0 when upright), pivoting on the baseline.
    pub slant: f64,
    /// Text colour of the run at the caret, as the run stores it.
    pub color: String,
}

/// The run a caret at `offset` types into: the one holding the char before it (the first run at 0).
fn run_at_caret(runs: &[TextRun], offset: usize) -> Option<&TextRun> {
    let target = offset.saturating_sub(1);
    let mut end = 0usize;
    for r in runs {
        end += r.len as usize;
        if target < end {
            return Some(r);
        }
    }
    runs.last()
}

fn caret_shape_of(
    item: &Item,
    camera: &crate::camera::Camera,
    laid: &Laid,
    runs: &[TextRun],
    offset: usize,
    affinity: Affinity,
) -> CaretShape {
    let (line_idx, lx, _, _) = caret_layout_box(laid, runs, offset, affinity);
    let base = base_run(item);
    let run = run_at_caret(runs, offset).unwrap_or(&base);
    let style = style_of(run);
    let m = ref_text::line_metrics(&style);
    let (asc, desc) = (m.ascent, m.descent);
    let baseline_y = laid.lines.get(line_idx).map_or(asc, |l| l.baseline);
    let scale = safe_scale(item) * camera.zoom;
    let mid = camera.to_screen(text_to_world(item, [lx, baseline_y + (desc - asc) / 2.]));
    let w = f64::from(crate::theme::TEXT_CARET_W);
    let h = (asc + desc) * scale;
    CaretShape {
        rect: [mid[0] - w / 2., mid[1] - h / 2., w, h],
        baseline: asc * scale,
        slant: ref_text::italic_slant(&style).atan(),
        color: run.color.clone(),
    }
}

fn caret_screen_rect(
    item: &Item,
    camera: &crate::camera::Camera,
    laid: &Laid,
    runs: &[TextRun],
    offset: usize,
    affinity: Affinity,
) -> [f64; 4] {
    caret_shape_of(item, camera, laid, runs, offset, affinity).rect
}

fn char_class(ch: char) -> u8 {
    if ch == '\n' {
        0
    } else if ch.is_whitespace() {
        1
    } else if ch.is_alphanumeric() || ch == '_' {
        2
    } else {
        3
    }
}

fn word_range_at(text: &str, char_idx: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return (0, 0);
    }
    let mut idx = char_idx.min(chars.len());
    if idx == chars.len() {
        idx -= 1;
    } else if idx > 0 && char_class(chars[idx]) != 2 && char_class(chars[idx - 1]) == 2 {
        idx -= 1;
    }
    let cls = char_class(chars[idx]);
    if cls == 0 {
        return (idx, idx);
    }
    let mut lo = idx;
    while lo > 0 && char_class(chars[lo - 1]) == cls {
        lo -= 1;
    }
    let mut hi = idx + 1;
    while hi < chars.len() && char_class(chars[hi]) == cls {
        hi += 1;
    }
    (lo, hi)
}

fn paragraph_range_at(text: &str, char_idx: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let idx = char_idx.min(chars.len());
    let mut lo = idx;
    while lo > 0 && chars[lo - 1] != '\n' {
        lo -= 1;
    }
    let mut hi = idx;
    while hi < chars.len() && chars[hi] != '\n' {
        hi += 1;
    }
    (lo, hi)
}

/// Return the Unicode character index in `item.text` nearest to `screen` pixels,
/// computed from the same `ref-text` layout used by [`crate::Core::text_selection_rects`].
///
/// Contract (spec 6.4, E3): transforms `screen` through `camera` into item-local text space,
/// finds the nearest line and character boundary (`0..=item.text.chars().count()`), and agrees
/// with [`crate::Core::text_selection_rects`] so that `index_at(item, caret_center(i), camera) == i`
/// for every character index `i` (including multi-byte UTF-8 such as Vietnamese, CJK, and emoji).
pub fn index_at(item: &Item, screen: [f64; 2], camera: &crate::camera::Camera) -> usize {
    index_and_affinity_at(item, screen, camera).0
}

impl crate::Core {
    pub fn edited_text_item(&self) -> Option<Item> {
        let [id] = self.selection.as_slice() else { return None };
        let item = self.board.as_ref()?.get(id)?;
        if item.kind == Kind::Swatch && !item.locked {
            return swatch_edit_item(item, self.field_for(id));
        }
        if !matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse | Kind::Chip) || item.locked {
            return None;
        }
        Some(on_screen(item, self.shown_camera().zoom).into_owned())
    }

    /// Whether `screen` falls inside the item currently being edited.
    pub fn is_editing_text_body_at(&self, screen: [f64; 2]) -> bool {
        if self.dialog.is_some() || self.popover.is_some() {
            return false;
        }
        let Some(item) = self.edited_text_item() else { return false };
        let world = self.shown_camera().to_world(screen);
        crate::select::point_in_item(&item, world)
    }

    fn sync_text_state(&mut self, total_chars: usize) {
        if self.text_state.last_synced_range == self.text_range {
            return;
        }
        self.text_state.preferred_x = None;
        self.text_state.affinity = Affinity::Downstream;
        if let Some(range) = &self.text_range {
            let start = range.start.min(total_chars);
            let end = range.end.min(total_chars);
            if start == end {
                self.text_state.anchor = end;
                self.text_state.focus = end;
                self.text_state.direction = Direction::Forward;
            } else if self.text_state.anchor == end {
                self.text_state.focus = start;
                self.text_state.direction = Direction::Backward;
            } else {
                self.text_state.anchor = start;
                self.text_state.focus = end;
                self.text_state.direction = Direction::Forward;
            }
        } else {
            self.text_state.anchor = total_chars;
            self.text_state.focus = total_chars;
            self.text_state.direction = Direction::Forward;
        }
        self.text_state.last_synced_range = self.text_range.clone();
    }

    fn active_caret_offset(&self, total_chars: usize) -> (usize, Affinity) {
        let Some(range) = &self.text_range else {
            return (total_chars, Affinity::Downstream);
        };
        let start = range.start.min(total_chars);
        let end = range.end.min(total_chars);
        let synced = self.text_state.last_synced_range.as_ref() == Some(range);
        let affinity = if synced { self.text_state.affinity } else { Affinity::Downstream };
        if start == end {
            (end, affinity)
        } else if synced && self.text_state.direction == Direction::Backward {
            (start, affinity)
        } else {
            (end, affinity)
        }
    }

    /// Whether the active text selection currently extends backward (active caret at `range.start`).
    pub fn text_selection_backward(&self) -> bool {
        let Some(range) = &self.text_range else { return false };
        !range.is_empty()
            && self.text_state.last_synced_range.as_ref() == Some(range)
            && self.text_state.direction == Direction::Backward
    }

    /// Screen-space caret rectangle `[x, y, width, height]` for the currently edited text or note item,
    /// or `None` when not editing text or no caret is available. For a rotated item this is the
    /// unrotated caret box centred on the caret's screen position; draw it turned by
    /// [`screen_angle`] about its centre.
    ///
    /// Contract (spec 6.4, E3, E5): derived from [`Self::text_selection_rects`] (using the active
    /// caret end of `text_selection()` when a range is selected), used by `ref_scene::overlay` to
    /// draw the caret and position the browser's hidden `<textarea>` IME sink.
    pub fn edit_caret(&self) -> Option<[f64; 4]> {
        self.edit_caret_shape().map(|c| c.rect)
    }

    /// Full caret drawing data (box, baseline, italic slant, run colour) for the active caret end.
    pub fn edit_caret_shape(&self) -> Option<CaretShape> {
        if !self.editing_text {
            return None;
        }
        let item = self.edited_text_item()?;
        let (runs, laid) = laid_out(&item);
        let (offset, affinity) = self.active_caret_offset(laid.total_chars);
        Some(caret_shape_of(&item, &self.camera, &laid, &runs, offset, affinity))
    }

    /// Handle pointer down/move/up inside the actively edited text or note item.
    ///
    /// Contract (spec 6.4, E3): while `self.editing_text` is true, a down inside the edited item
    /// places the caret via [`index_at`] (double click selects the word, triple click selects the
    /// paragraph) and starts a drag that extends `self.text_range` on move. Returns `Some(effects)`
    /// when consumed by text editing, or `None` to fall through to normal canvas pointer handling.
    pub(crate) fn text_pointer(
        &mut self,
        pointer: &crate::gesture::Pointer,
        phase: crate::PointerPhase,
    ) -> Option<Vec<crate::Effect>> {
        let item = self.edited_text_item()?;
        match phase {
            crate::PointerPhase::Down => {
                if pointer.button != crate::gesture::Button::Left || pointer.space {
                    self.text_state.drag = None;
                    return None;
                }
                let cam = self.shown_camera();
                let world = cam.to_world(pointer.at);
                if !crate::select::point_in_item(&item, world) {
                    self.text_state.drag = None;
                    return None;
                }
                if pointer.clicks == 1 && (pointer.cmd || pointer.ctrl) {
                    let wt = world_to_text(&item, world);
                    let scale = safe_scale(&item);
                    let local = [wt[0] * scale, wt[1] * scale];
                    if let Some(target) = link_at(&item, local).or_else(|| {
                        item.url.clone().filter(|u| validate_link_target(u).is_ok())
                    }) {
                        return Some(open_link_target(self, &target));
                    }
                }
                let total = item.text.chars().count();
                self.sync_text_state(total);
                let (idx, affinity) = index_and_affinity_at(&item, pointer.at, &cam);
                self.text_state.preferred_x = None;
                match pointer.clicks {
                    c if c >= 3 => {
                        let (lo, hi) = paragraph_range_at(&item.text, idx);
                        self.text_range = Some(lo..hi);
                        self.text_state.anchor = lo;
                        self.text_state.focus = hi;
                        self.text_state.direction = Direction::Forward;
                        self.text_state.affinity = Affinity::Downstream;
                        self.text_state.drag = Some(DragMode::Paragraph { anchor_start: lo, anchor_end: hi });
                    }
                    2 => {
                        let (lo, hi) = word_range_at(&item.text, idx);
                        self.text_range = Some(lo..hi);
                        self.text_state.anchor = lo;
                        self.text_state.focus = hi;
                        self.text_state.direction = Direction::Forward;
                        self.text_state.affinity = Affinity::Downstream;
                        self.text_state.drag = Some(DragMode::Word { anchor_start: lo, anchor_end: hi });
                    }
                    _ if pointer.shift => {
                        let anchor = self.text_state.anchor.min(total);
                        let (lo, hi, dir) = if idx < anchor {
                            (idx, anchor, Direction::Backward)
                        } else {
                            (anchor, idx, Direction::Forward)
                        };
                        self.text_range = Some(lo..hi);
                        self.text_state.anchor = anchor;
                        self.text_state.focus = idx;
                        self.text_state.direction = dir;
                        self.text_state.affinity = affinity;
                        self.text_state.drag = Some(DragMode::Char { anchor });
                    }
                    _ => {
                        self.text_range = Some(idx..idx);
                        self.text_state.anchor = idx;
                        self.text_state.focus = idx;
                        self.text_state.direction = Direction::Forward;
                        self.text_state.affinity = affinity;
                        self.text_state.drag = Some(DragMode::Char { anchor: idx });
                    }
                }
                self.text_state.last_synced_range = self.text_range.clone();
                let mut effects = self.keep_caret_visible();
                if !effects.contains(&crate::Effect::View) {
                    effects.push(crate::Effect::View);
                }
                Some(effects)
            }
            crate::PointerPhase::Move => {
                let mode = self.text_state.drag?;
                let cam = self.shown_camera();
                let (idx, affinity) = index_and_affinity_at(&item, pointer.at, &cam);
                self.text_state.preferred_x = None;
                match mode {
                    DragMode::Char { anchor } => {
                        let (lo, hi, dir) = if idx < anchor {
                            (idx, anchor, Direction::Backward)
                        } else {
                            (anchor, idx, Direction::Forward)
                        };
                        self.text_range = Some(lo..hi);
                        self.text_state.anchor = anchor;
                        self.text_state.focus = idx;
                        self.text_state.direction = dir;
                        self.text_state.affinity = affinity;
                    }
                    DragMode::Word { anchor_start, anchor_end } => {
                        let (w_lo, w_hi) = word_range_at(&item.text, idx);
                        if idx < anchor_start {
                            self.text_range = Some(w_lo..anchor_end);
                            self.text_state.anchor = anchor_end;
                            self.text_state.focus = w_lo;
                            self.text_state.direction = Direction::Backward;
                        } else if idx > anchor_end {
                            self.text_range = Some(anchor_start..w_hi);
                            self.text_state.anchor = anchor_start;
                            self.text_state.focus = w_hi;
                            self.text_state.direction = Direction::Forward;
                        } else {
                            self.text_range = Some(anchor_start..anchor_end);
                            self.text_state.anchor = anchor_start;
                            self.text_state.focus = anchor_end;
                            self.text_state.direction = Direction::Forward;
                        }
                        self.text_state.affinity = Affinity::Downstream;
                    }
                    DragMode::Paragraph { anchor_start, anchor_end } => {
                        let (p_lo, p_hi) = paragraph_range_at(&item.text, idx);
                        if idx < anchor_start {
                            self.text_range = Some(p_lo..anchor_end);
                            self.text_state.anchor = anchor_end;
                            self.text_state.focus = p_lo;
                            self.text_state.direction = Direction::Backward;
                        } else if idx > anchor_end {
                            self.text_range = Some(anchor_start..p_hi);
                            self.text_state.anchor = anchor_start;
                            self.text_state.focus = p_hi;
                            self.text_state.direction = Direction::Forward;
                        } else {
                            self.text_range = Some(anchor_start..anchor_end);
                            self.text_state.anchor = anchor_start;
                            self.text_state.focus = anchor_end;
                            self.text_state.direction = Direction::Forward;
                        }
                        self.text_state.affinity = Affinity::Downstream;
                    }
                }
                self.text_state.last_synced_range = self.text_range.clone();
                let mut effects = self.keep_caret_visible();
                if !effects.contains(&crate::Effect::View) {
                    effects.push(crate::Effect::View);
                }
                Some(effects)
            }
            crate::PointerPhase::Up => {
                if pointer.button != crate::gesture::Button::Left {
                    return None;
                }
                self.text_state.drag.take()?;
                Some(Vec::new())
            }
            crate::PointerPhase::Hold => None,
        }
    }

    /// Clear any in-progress text pointer drag state (called on cancel, `TextEnd`, and `Open`).
    pub(crate) fn cancel_text_pointer(&mut self) {
        self.text_state.drag = None;
        if !self.editing_text {
            self.text_state = State::default();
        }
    }

    /// Handle line-layout navigation keys (`Up`, `Down`, `Home`, `End`, `PageUp`, `PageDown`,
    /// with `Shift` extending selection) inside [`crate::Event::TextKey`].
    ///
    /// Contract (spec 6.4, E3): updates `self.text_range` using the item's `ref-text` line layout,
    /// pans the camera if needed via [`Self::keep_caret_visible`], and returns `vec![Effect::View]`
    /// when handled or an empty vec when the key stays native to the shell's text control.
    pub(crate) fn text_nav_key(&mut self, chord: &crate::keys::Chord) -> Vec<crate::Effect> {
        if !self.caps.core_text_nav {
            return Vec::new();
        }
        let primary = match self.platform {
            crate::Platform::Mac => chord.cmd && !chord.ctrl,
            _ => chord.ctrl && !chord.cmd,
        };
        let other_mod = match self.platform {
            crate::Platform::Mac => chord.ctrl || chord.alt,
            _ => chord.cmd || chord.alt,
        };
        if other_mod {
            return Vec::new();
        }
        let key = chord.key.to_ascii_lowercase();
        let is_mac = self.platform == crate::Platform::Mac;
        enum Nav {
            Up,
            Down,
            PageUp,
            PageDown,
            LineStart,
            LineEnd,
            DocStart,
            DocEnd,
        }
        let nav = match (key.as_str(), primary) {
            ("arrowup" | "up", false) => Nav::Up,
            ("arrowdown" | "down", false) => Nav::Down,
            ("pageup", false) => Nav::PageUp,
            ("pagedown", false) => Nav::PageDown,
            ("home", false) => Nav::LineStart,
            ("end", false) => Nav::LineEnd,
            ("home", true) => Nav::DocStart,
            ("end", true) => Nav::DocEnd,
            ("arrowup" | "up", true) if is_mac => Nav::DocStart,
            ("arrowdown" | "down", true) if is_mac => Nav::DocEnd,
            _ => return Vec::new(),
        };

        let Some(item) = self.edited_text_item() else { return Vec::new() };
        let (runs, laid) = laid_out(&item);
        if laid.lines.is_empty() {
            return Vec::new();
        }
        self.sync_text_state(laid.total_chars);

        let range = self.text_range.clone().unwrap_or(laid.total_chars..laid.total_chars);
        let r_start = range.start.min(laid.total_chars);
        let r_end = range.end.min(laid.total_chars);
        let has_sel = r_start < r_end;

        // When not extending with Shift, collapse from the matching edge of an active selection.
        let (cur_focus, cur_affinity) = if chord.shift {
            (self.text_state.focus.min(laid.total_chars), self.text_state.affinity)
        } else if has_sel {
            match nav {
                Nav::Up | Nav::PageUp | Nav::LineStart | Nav::DocStart => (r_start, Affinity::Downstream),
                Nav::Down | Nav::PageDown | Nav::LineEnd | Nav::DocEnd => (r_end, Affinity::Downstream),
            }
        } else {
            (r_end, self.text_state.affinity)
        };

        let page_lines = || -> isize {
            let first_y = laid.lines[0].y;
            let last = laid.lines.last().unwrap();
            let avg_h = ((last.y + last.height - first_y) / laid.lines.len() as f64).max(1.);
            let screen_line_h = (avg_h * safe_scale(&item) * self.camera.zoom).max(1.);
            if self.viewport[3] > 0. {
                ((self.viewport[3] * 0.85) / screen_line_h).floor().max(1.) as isize
            } else {
                10
            }
        };

        let (next_focus, next_affinity, next_pref_x) = match nav {
            Nav::LineStart => {
                let line_idx = line_for_offset(&laid, cur_focus, cur_affinity);
                (laid.lines[line_idx].start, Affinity::Downstream, None)
            }
            Nav::LineEnd => {
                let line_idx = line_for_offset(&laid, cur_focus, cur_affinity);
                let line = &laid.lines[line_idx];
                if line.hard_break {
                    (line.end, Affinity::Downstream, None)
                } else if line.trimmed_end < line.end {
                    (line.trimmed_end, Affinity::Downstream, None)
                } else {
                    (line.end, Affinity::Upstream, None)
                }
            }
            Nav::DocStart => (0, Affinity::Downstream, None),
            Nav::DocEnd => (laid.total_chars, Affinity::Downstream, None),
            Nav::Up | Nav::Down | Nav::PageUp | Nav::PageDown => {
                let delta = match nav {
                    Nav::Up => -1,
                    Nav::Down => 1,
                    Nav::PageUp => -page_lines(),
                    Nav::PageDown => page_lines(),
                    _ => 0,
                };
                let (cur_line, cur_x, _, _) = caret_layout_box(&laid, &runs, cur_focus, cur_affinity);
                let target_x = self.text_state.preferred_x.unwrap_or(cur_x);
                let target_line = cur_line as isize + delta;
                if target_line < 0 {
                    (0, Affinity::Downstream, None)
                } else if target_line >= laid.lines.len() as isize {
                    (laid.total_chars, Affinity::Downstream, None)
                } else {
                    let (idx, aff) = index_in_line(&laid.lines[target_line as usize], target_x, true);
                    (idx, aff, Some(target_x))
                }
            }
        };

        if chord.shift {
            let anchor = self.text_state.anchor.min(laid.total_chars);
            let (lo, hi, dir) = if next_focus < anchor {
                (next_focus, anchor, Direction::Backward)
            } else {
                (anchor, next_focus, Direction::Forward)
            };
            self.text_range = Some(lo..hi);
            self.text_state.anchor = anchor;
            self.text_state.focus = next_focus;
            self.text_state.direction = dir;
        } else {
            self.text_range = Some(next_focus..next_focus);
            self.text_state.anchor = next_focus;
            self.text_state.focus = next_focus;
            self.text_state.direction = Direction::Forward;
        }
        self.text_state.affinity = next_affinity;
        self.text_state.preferred_x = next_pref_x;
        self.text_state.last_synced_range = self.text_range.clone();

        let mut effects = self.keep_caret_visible();
        if !effects.contains(&crate::Effect::View) {
            effects.push(crate::Effect::View);
        }
        effects
    }

    /// Pan the camera by the minimum amount needed to keep [`Self::edit_caret`] inside `self.viewport`.
    ///
    /// Contract (spec 6.4, E3): invoked after `Event::Text`, `Event::TextSelection`, and
    /// `Event::Viewport` (e.g. when a mobile keyboard shrinks the visual viewport). Never pans
    /// when not editing text, when the viewport has zero size, or when the canvas camera is locked.
    pub(crate) fn keep_caret_visible(&mut self) -> Vec<crate::Effect> {
        if let Some(item) = self.edited_text_item() {
            self.sync_text_state(item.text.chars().count());
        }
        if !self.caps.core_text_nav || !self.editing_text || crate::modes::camera_locked(self) {
            return Vec::new();
        }
        let [vx, vy, vw, vh] = self.viewport;
        if !(vw > 0. && vh > 0. && vx.is_finite() && vy.is_finite() && vw.is_finite() && vh.is_finite()) {
            return Vec::new();
        }
        let Some(caret) = self.edit_caret() else { return Vec::new() };
        let caret = match self.edited_text_item() {
            Some(item) => rotated_bounds(caret, screen_angle(&item, &self.camera)),
            None => caret,
        };
        let top_pad = 56.0_f64.min((vh - caret[3]).max(0.) * 0.25);
        let bottom_pad = 24.0_f64.min((vh - caret[3] - top_pad).max(0.) * 0.5);
        let side_pad = 24.0_f64.min((vw - caret[2]).max(0.) * 0.25);
        let min_x = vx + side_pad;
        let max_x = vx + vw - side_pad;
        let min_y = vy + top_pad;
        let max_y = vy + vh - bottom_pad;

        let dx = if caret[2] >= max_x - min_x {
            min_x - caret[0]
        } else if caret[0] < min_x {
            min_x - caret[0]
        } else if caret[0] + caret[2] > max_x {
            max_x - (caret[0] + caret[2])
        } else {
            0.
        };
        let dy = if caret[3] >= max_y - min_y {
            max_y - (caret[1] + caret[3])
        } else if caret[1] + caret[3] > max_y {
            max_y - (caret[1] + caret[3])
        } else if caret[1] < min_y {
            min_y - caret[1]
        } else {
            0.
        };
        if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
            return Vec::new();
        }
        crate::sync::stop_following(self);
        self.camera.x += dx;
        self.camera.y += dy;
        vec![crate::Effect::View]
    }
    /// Editing chords that style the selected characters (the whole item when nothing is selected), like the
    /// toolbar buttons:
    ///
    /// - `Cmd`/`Ctrl`+`B`, `I`, `U` toggle bold, italic and underline;
    /// - `Cmd`/`Ctrl`+`\` clears formatting to the base style;
    /// - `Alt`+`Shift`+`S` toggles strikethrough;
    /// - `Alt`+`Shift`+`C` / `V` copy and paste text formatting;
    /// - `Shift`+`Cmd`/`Ctrl`+`L`/`E`/`R`/`J` set left, centre, right and justified paragraph alignment;
    /// - `Shift`+`Cmd`/`Ctrl`+`C` / `B` / `N` toggle checklist, bulleted list and numbered list;
    /// - `Enter` on a numbered list line continues with the next number (or ends the list when empty);
    /// - `Shift`+`Cmd`/`Ctrl`+`A` toggles note auto size;
    /// - `Shift`+`Cmd`/`Ctrl`+`H` toggles text highlight;
    /// - `Shift`+`Cmd`/`Ctrl`+`Y` toggles note style (plain / boxed);
    /// - `Shift`+`Cmd`/`Ctrl`+`.` / `,` increase and decrease font size;
    /// - `Alt`+`Cmd`/`Ctrl`+`.` / `,` cycle next and previous font family;
    /// - `Cmd`/`Ctrl`+`Tab` / `Shift`+`Cmd`/`Ctrl`+`Tab` indent and outdent paragraphs;
    /// - `Shift`+`Cmd`/`Ctrl`+`V` passes through to the shell's plain-text paste;
    /// - `Cmd`/`Ctrl`+`K` inserts a link (`http(s)://`, `file://`, `.pur`/`.mir`, or local path).
    pub(crate) fn style_key(&mut self, chord: &crate::keys::Chord) -> Vec<crate::Effect> {
        use crate::edit::{summarize_range, Edit};
        let primary = match self.platform { crate::Platform::Mac => chord.cmd && !chord.ctrl, _ => chord.ctrl && !chord.cmd };
        if self.selection.len() != 1 { return Vec::new() }
        let Some(item) = self.board.as_ref().and_then(|b| b.get(&self.selection[0])).filter(|i| !i.locked && matches!(i.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse)).cloned() else { return Vec::new() };
        if !chord.cmd && !chord.ctrl && !chord.alt && !chord.shift && chord.key == "enter" {
            return self.numbered_enter_key(&item);
        }
        if primary && !chord.alt && !chord.shift && chord.key == "k" {
            return self.link_key(&item);
        }
        // `⇧⌘V` pastes without formatting via the shell's plain-text input handler.
        if chord.shift && primary && !chord.alt && chord.key == "v" {
            return Vec::new();
        }
        let s = summarize_range(&item, self.text_range.clone());
        let change = if primary && !chord.alt && !chord.shift {
            match chord.key.as_str() {
                "b" => Edit::Bold(!s.bold),
                "i" => Edit::Italic(!s.italic),
                "u" => Edit::Underline(!s.underline),
                "\\" => Edit::ResetStyle,
                "tab" => Edit::Indent { delta: INDENT_STEP, para_range: overlapping_paras(&item.text, self.text_range.as_ref()) },
                _ => return Vec::new(),
            }
        } else if chord.alt && chord.shift && !primary {
            match chord.key.as_str() {
                "s" => Edit::Strike(!s.strike),
                "c" => return note_action(self, crate::action::Action::CopyTextFormatting),
                "v" => return note_action(self, crate::action::Action::PasteTextFormatting),
                _ => return Vec::new(),
            }
        } else if chord.shift && primary && !chord.alt {
            match chord.key.as_str() {
                "l" => Edit::Align(0),
                "e" => Edit::Align(1),
                "r" => Edit::Align(2),
                "j" => Edit::Align(3),
                "c" => return note_action(self, crate::action::Action::ToggleChecklist),
                "b" => Edit::Bullets,
                "n" => return self.toggle_numbered_key(&item),
                "a" => return note_action(self, crate::action::Action::ToggleNoteAutoSize),
                "h" => {
                    let next = if s.highlight.is_some() { None } else { Some(crate::panels::selection::HIGHLIGHTS[0].0.into()) };
                    Edit::Highlight(next)
                }
                "y" => return note_action(self, crate::action::Action::ToggleNoteStyle),
                "." | ">" => {
                    let step = if s.size < 14.0 { 1.0 } else { 2.0 };
                    Edit::FontSize((s.size + step).clamp(1.0, 4096.0))
                }
                "," | "<" => {
                    let step = if s.size <= 14.0 { -1.0 } else { -2.0 };
                    Edit::FontSize((s.size + step).clamp(1.0, 4096.0))
                }
                "tab" => Edit::Indent { delta: -INDENT_STEP, para_range: overlapping_paras(&item.text, self.text_range.as_ref()) },
                _ => return Vec::new(),
            }
        } else if chord.alt && primary && !chord.shift {
            let cur_font = active_font(&item, self.text_range.as_ref());
            match chord.key.as_str() {
                "." | "≥" => Edit::FontFamily(step_font_family(&cur_font, true).into()),
                "," | "≤" => Edit::FontFamily(step_font_family(&cur_font, false).into()),
                _ => return Vec::new(),
            }
        } else {
            return Vec::new()
        };
        let ids = vec![item.id.clone()];
        self.dispatch(crate::Event::Edit(ids, change), &Default::default())
    }

    /// Toggle numbered list prefixes on the selected lines (or all lines when no selection is set)
    /// while editing a note (`⇧⌘N` / `Ctrl+Shift+N`).
    fn toggle_numbered_key(&mut self, item: &Item) -> Vec<crate::Effect> {
        let mut next = item.clone();
        let para_range = overlapping_paras(&next.text, self.text_range.as_ref());
        let next_sel = crate::edit::toggle_numbered_range(&mut next, para_range, self.text_range.clone());
        let next_text = next.text;
        let mut effects = self.commit_text(item.id.clone(), next_text);
        if let Some(range) = next_sel {
            self.text_range = Some(range.clone());
            self.text_state.anchor = range.start;
            self.text_state.focus = range.end;
            self.text_state.direction = Direction::Forward;
            self.text_state.last_synced_range = self.text_range.clone();
        }
        for fx in self.keep_caret_visible() {
            if !effects.contains(&fx) {
                effects.push(fx);
            }
        }
        if effects.is_empty() {
            effects.push(crate::Effect::View);
        }
        effects
    }

    /// Plain `Enter` inside a note: continue a numbered list item with the next number (renumbering
    /// consecutive lines), or strip an empty numbered item's prefix to end the list.
    fn numbered_enter_key(&mut self, item: &Item) -> Vec<crate::Effect> {
        let Some(range) = self.text_range.clone() else { return Vec::new() };
        let Some((next_text, next_caret)) = crate::edit::continue_numbered_on_enter(&item.text, range) else {
            return Vec::new();
        };
        let mut effects = self.commit_text(item.id.clone(), next_text);
        self.text_range = Some(next_caret..next_caret);
        self.text_state.anchor = next_caret;
        self.text_state.focus = next_caret;
        self.text_state.direction = Direction::Forward;
        self.text_state.last_synced_range = self.text_range.clone();
        for fx in self.keep_caret_visible() {
            if !effects.contains(&fx) {
                effects.push(fx);
            }
        }
        if !effects.contains(&crate::Effect::View) {
            effects.push(crate::Effect::View);
        }
        effects
    }

    /// `Cmd`/`Ctrl`+`K` inside a note: the selected text must be a valid link (`http(s)://`, `file://`,
    /// `.pur`/`.mir`, or local path), which becomes the note's source link via [`crate::edit::Edit::Link`].
    fn link_key(&mut self, item: &Item) -> Vec<crate::Effect> {
        let Some(range) = self.text_range.clone().filter(|range| !range.is_empty()) else {
            return vec![crate::Effect::Notice(crate::i18n::tr("Select a link in the note to insert it.").into_owned())];
        };
        let text: String = item.text.chars().skip(range.start).take(range.len()).collect();
        let url = match validate_link_target(text.trim()) {
            Ok(url) => url,
            Err(error) => return vec![crate::Effect::Error(error)],
        };
        self.dispatch(crate::Event::Edit(vec![item.id.clone()], crate::edit::Edit::Link(Some(url))), &Default::default())
    }
    /// Current text selection in Unicode character offsets.
    pub fn text_selection(&self) -> Option<std::ops::Range<usize>> { self.text_range.clone() }
    /// Screen rectangles for the text selection and caret using the same rich layout as the canvas.
    /// For a rotated item each rect is the unrotated box centred on its rotated screen position;
    /// draw it turned by [`screen_angle`] about its own centre.
    pub fn text_selection_rects(&self, item: &Item) -> Vec<([f32; 4], bool)> {
        let Some(range) = self.text_range.clone() else { return Vec::new() };
        let (runs, laid) = laid_out(item);
        let start = range.start.min(laid.total_chars);
        let end = range.end.min(laid.total_chars);
        if start >= end {
            let synced = self.text_state.last_synced_range.as_ref() == Some(&range);
            let affinity = if synced { self.text_state.affinity } else { Affinity::Downstream };
            let r = caret_screen_rect(item, &self.camera, &laid, &runs, end, affinity);
            return vec![([r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32], true)];
        }
        let scale = safe_scale(item) * self.camera.zoom;
        let rotated = item.rotation != 0.;
        // A local text box `[x, y, w, h]` (text units) as a screen rect: rotated items keep the box
        // upright, centred on its rotated centre (the renderer turns it by `screen_angle`).
        let place = |x: f64, y: f64, w: f64, h: f64| -> [f32; 4] {
            let (sw, sh) = (w * scale, h * scale);
            if rotated {
                let c = self.camera.to_screen(text_to_world(item, [x + w / 2., y + h / 2.]));
                [(c[0] - sw / 2.) as f32, (c[1] - sh / 2.) as f32, sw as f32, sh as f32]
            } else {
                let pos = self.camera.to_screen(text_to_world(item, [x, y]));
                let left = if self.camera.flip_x { pos[0] - sw } else { pos[0] };
                [left as f32, pos[1] as f32, sw as f32, sh as f32]
            }
        };
        let mut out = Vec::new();
        for line in &laid.lines {
            let a = start.max(line.start);
            let b = end.min(line.end);
            let selects_newline = line.hard_break && line.end < laid.total_chars && start <= line.end && end > line.end;
            if a < b {
                let mut cur = a - line.start;
                let stop = b - line.start;
                while cur < stop {
                    let span_idx = line.spans[cur];
                    let mut next = cur + 1;
                    while next < stop && line.spans[next] == span_idx {
                        next += 1;
                    }
                    let x0 = line.char_x[cur];
                    let mut x1 = line.char_x[next];
                    if next == line.end - line.start && selects_newline {
                        x1 += runs[span_idx].size * 0.35;
                    }
                    out.push((place(x0, line.y, x1 - x0, line.height), false));
                    cur = next;
                }
            } else if selects_newline {
                let end_x = line.char_x.last().copied().unwrap_or(line.x);
                let end_w = line.spans.last().map_or(line.height, |&s| runs[s].size) * 0.35;
                out.push((place(end_x, line.y, end_w, line.height), false));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Store;
    impl crate::Store for Store {
        fn read(&self, _: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn selection_uses_visual_lines_and_caret_follows_shaped_advance() {
        for (size, width, zoom, scale) in [(36., 600., 1., 1.), (18., 100., 2., 1.5)] {
            let mut item = crate::tool::place(crate::tool::Tool::Note, [100., 80.], 1., 0).unwrap();
            item.text = "Add your thoughts\nmore thoughts".into();
            item.font_size = size;
            item.text_box = Some([width, 300.]);
            item.text_scale = scale;
            let (runs, laid) = laid_out(&item);
            let camera = crate::camera::Camera { x: 0., y: 0., zoom, flip_x: false };
            let mut core = crate::Core::new(Box::new(Store), 1);
            core.set_camera(camera);
            core.text_range = Some(4..item.text.chars().count());
            let rects = core.text_selection_rects(&item);
            assert_eq!(rects.len(), laid.lines.iter().filter(|line| line.end > 4).count());
            for ((rect, _), line) in rects.iter().zip(laid.lines.iter().filter(|line| line.end > 4)) {
                assert!((f64::from(rect[1]) - camera.to_screen([item.x, item.y + line.y * scale])[1]).abs() < 0.001);
                assert!((f64::from(rect[3]) - line.height * scale * zoom).abs() < 0.001);
            }
            let end = "Add your thoughts".chars().count();
            let (_, x, _, _) = caret_layout_box(&laid, &runs, end, Affinity::Upstream);
            let piece = laid.pieces.iter().find(|p| p.line == line_for_offset(&laid, end, Affinity::Upstream) && p.end == end).unwrap();
            assert!((x - (piece.x + ref_text::measure(&piece.text, &style_of(&runs[piece.span])))).abs() < 1e-6);
            let caret = caret_screen_rect(&item, &camera, &laid, &runs, end, Affinity::Upstream);
            let expected_x = camera.to_screen([item.x + x * scale, item.y])[0];
            assert!((caret[0] + caret[2] / 2. - expected_x).abs() < 1e-6);
            let line = &laid.lines[line_for_offset(&laid, end, Affinity::Upstream)];
            let top = camera.to_screen([item.x, item.y + line.y * scale])[1];
            assert!((caret[1] - top).abs() < 0.001, "caret top matches the line box");
            assert!((caret[3] - line.height * scale * zoom).abs() < 0.001, "caret height matches the line box");
        }
    }

    #[test]
    fn newline_only_selection_sits_at_shaped_end_with_visual_line_height_on_mixed_size_line() {
        let zoom = 1.75;
        let scale = 1.5;
        let mut item = crate::tool::place(crate::tool::Tool::Note, [100., 80.], 1., 0).unwrap();
        item.text = "abc\ndef".into();
        item.font_size = 16.;
        item.text_box = Some([400., 200.]);
        item.text_scale = scale;
        let mut small = base_run(&item);
        small.len = 2;
        small.size = 14.;
        let mut big = base_run(&item);
        big.len = 2; // 'c' and '\n'
        big.size = 40.;
        let mut tail = base_run(&item);
        tail.len = 3;
        tail.size = 14.;
        item.text_format = Some(TextFormat { runs: vec![small, big, tail], paras: Vec::new(), padding: [12., 12.] });
        let (_runs, laid) = laid_out(&item);
        let line0 = &laid.lines[0];
        let end_x = *line0.char_x.last().unwrap();
        assert!(end_x > line0.x + 10., "nonempty line end advance must sit past its start");

        let camera = crate::camera::Camera { x: 25., y: -15., zoom, flip_x: false };
        let mut core = crate::Core::new(Box::new(Store), 1);
        core.set_camera(camera);
        // Select only the newline character at offset 3..4.
        core.text_range = Some(3..4);
        let rects = core.text_selection_rects(&item);
        assert_eq!(rects.len(), 1);
        let (rect, is_caret) = rects[0];
        assert!(!is_caret);
        let expected_left = camera.to_screen([item.x + end_x * scale, item.y + line0.y * scale])[0];
        let expected_top = camera.to_screen([item.x + end_x * scale, item.y + line0.y * scale])[1];
        let expected_h = line0.height * scale * zoom;
        assert!((f64::from(rect[0]) - expected_left).abs() < 0.01, "rect.x {} != end {}", rect[0], expected_left);
        assert!((f64::from(rect[1]) - expected_top).abs() < 0.01, "rect.y {} != top {}", rect[1], expected_top);
        assert!((f64::from(rect[3]) - expected_h).abs() < 0.01, "rect.h {} != line.h {}", rect[3], expected_h);
    }
    /// A core with one note in an edit session, on a Mac (Cmd is the primary modifier).
    fn note_session(text: &str) -> (crate::Core, crate::action::State) {
        let mut core = crate::Core::new(Box::new(Store), 1);
        core.set_platform(crate::Platform::Mac);
        let mut note = crate::tool::place(crate::tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = text.into();
        let board = crate::doc::Board::from_items("Board", vec![note], 1).unwrap();
        core.dispatch(crate::Event::Open(board), &Default::default());
        core.selection = vec!["n1".into()];
        let editing = core.ui_state(false, true);
        core.dispatch(crate::Event::TextStart, &editing);
        (core, editing)
    }

    fn chord(key: &str, cmd: bool, alt: bool, shift: bool) -> crate::keys::Chord {
        crate::keys::Chord { key: key.into(), cmd, ctrl: false, alt, shift }
    }

    #[test]
    fn strikethrough_and_alignment_chords_style_the_note() {
        let (mut core, editing) = note_session("Hello\nworld");
        core.dispatch(crate::Event::TextKey(chord("s", false, true, true)), &editing);
        let runs = core.board().unwrap().get("n1").unwrap().text_format.clone().unwrap().runs;
        assert!(runs.iter().all(|run| run.strike), "{runs:?}");
        for (key, align) in [("l", 0), ("e", 1), ("r", 2), ("j", 3)] {
            core.dispatch(crate::Event::TextKey(chord(key, true, false, true)), &editing);
            let paras = core.board().unwrap().get("n1").unwrap().text_format.clone().unwrap().paras;
            assert!(paras.iter().all(|para| para.align == align), "{key} -> {paras:?}");
        }
        // A plain letter or a lone primary chord is not a style chord.
        assert!(core.dispatch(crate::Event::TextKey(chord("s", false, false, false)), &editing).is_empty());
        assert!(core.dispatch(crate::Event::TextKey(chord("l", true, false, false)), &editing).is_empty());
    }

    #[test]
    fn link_chord_attaches_the_selected_link_to_the_note() {
        let (mut core, editing) = note_session("See https://example.com/ref for the source");
        // Nothing selected: no link is attached and the user is told what to select.
        core.text_range = Some(1..1);
        let effects = core.dispatch(crate::Event::TextKey(chord("k", true, false, false)), &editing);
        assert!(
            matches!(effects.as_slice(), [crate::Effect::Notice(m)] if m == "Select a link in the note to insert it."),
            "{effects:?}"
        );
        assert!(core.board().unwrap().get("n1").unwrap().url.is_none());
        // Selected plain words are rejected by the URL check.
        core.text_range = Some(4..7);
        let effects = core.dispatch(crate::Event::TextKey(chord("k", true, false, false)), &editing);
        assert!(
            matches!(effects.as_slice(), [crate::Effect::Error(m)] if m == "Enter a valid http:// or https:// URL."),
            "{effects:?}"
        );
        // A selected link becomes the note's source link.
        let start = "See ".chars().count();
        core.text_range = Some(start..start + "https://example.com/ref".chars().count());
        let effects = core.dispatch(crate::Event::TextKey(chord("k", true, false, false)), &editing);
        assert!(matches!(effects.as_slice(), [crate::Effect::Items { .. }]), "{effects:?}");
        assert_eq!(core.board().unwrap().get("n1").unwrap().url.as_deref(), Some("https://example.com/ref"));
    }

    #[test]
    fn checklist_boxes_hit_testing_and_toggle_preserve_runs() {
        let mut note = crate::tool::place(crate::tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "Header\n☐ First\n☑ Second".into();
        note.text_scale = 2.0;
        let (boxes, ticked): (Vec<[f64; 4]>, Vec<bool>) = checkbox_boxes(&note).into_iter().unzip();
        assert_eq!(ticked, [false, true], "each box carries its own line's state");
        let mut indented = note.clone();
        (indented.text, indented.text_format) = ("  ☑ indented\n☐ unchecked".into(), None);
        assert_eq!(checkbox_boxes(&indented).into_iter().map(|(_, on)| on).collect::<Vec<_>>(), [false]);
        assert_eq!(boxes.len(), 2);
        assert!(boxes[1][1] > boxes[0][1], "second box sits below first: {boxes:?}");
        let c0 = [boxes[0][0] + boxes[0][2] / 2., boxes[0][1] + boxes[0][3] / 2.];
        let c1 = [boxes[1][0] + boxes[1][2] / 2., boxes[1][1] + boxes[1][3] / 2.];
        assert_eq!(checkbox_at(&note, c0), Some(1));
        assert_eq!(checkbox_at(&note, c1), Some(2));
        assert_eq!(checkbox_at(&note, [0., 0.]), None);

        assert!(toggle_checkbox_line(&mut note, 1));
        assert_eq!(note.text, "Header\n☑ First\n☑ Second");
        assert!(toggle_checkbox_line(&mut note, 2));
        assert_eq!(note.text, "Header\n☑ First\n☐ Second");
    }

    #[test]
    fn note_chords_adjust_size_font_indent_and_plain_paste() {
        let (mut core, editing) = note_session("First line\nSecond line");
        let start_size = core.board().unwrap().get("n1").unwrap().font_size;
        core.dispatch(crate::Event::TextKey(chord(".", true, false, true)), &editing);
        assert!(core.board().unwrap().get("n1").unwrap().font_size > start_size);
        core.dispatch(crate::Event::TextKey(chord(",", true, false, true)), &editing);
        assert_eq!(core.board().unwrap().get("n1").unwrap().font_size, start_size);

        core.dispatch(crate::Event::TextKey(chord(".", true, true, false)), &editing);
        let font_after_next = core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().runs[0].font.clone();
        assert_eq!(font_after_next, FONT_FAMILIES[1]);
        core.dispatch(crate::Event::TextKey(chord(",", true, true, false)), &editing);
        let font_after_prev = core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().runs[0].font.clone();
        assert_eq!(font_after_prev, FONT_FAMILIES[0]);

        // Caret on second line indents/outdents only that paragraph.
        let line2_pos = "First line\nSec".chars().count();
        core.text_range = Some(line2_pos..line2_pos);
        core.dispatch(crate::Event::TextKey(chord("tab", true, false, false)), &editing);
        let paras = &core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().paras;
        assert_eq!((paras[0].indent, paras[1].indent), (0., INDENT_STEP));
        core.dispatch(crate::Event::TextKey(chord("tab", true, false, true)), &editing);
        let paras = &core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().paras;
        assert_eq!((paras[0].indent, paras[1].indent), (0., 0.));

        // Shift+Cmd+V returns empty so the native plain-text input pastes without formatting.
        assert!(core.dispatch(crate::Event::TextKey(chord("v", true, false, true)), &editing).is_empty());
    }

    #[test]
    fn note_edit_chords_toggle_lists_autosize_copy_paste_and_clear_format() {
        let (mut core, editing) = note_session("Alpha\nBeta");
        core.text_range = None;

        // Shift+Cmd+C toggles checklist on/off.
        core.dispatch(crate::Event::TextKey(chord("c", true, false, true)), &editing);
        assert_eq!(core.board().unwrap().get("n1").unwrap().text, "☐ Alpha\n☐ Beta");
        core.dispatch(crate::Event::TextKey(chord("c", true, false, true)), &editing);
        assert_eq!(core.board().unwrap().get("n1").unwrap().text, "Alpha\nBeta");

        // Shift+Cmd+B toggles bulleted list on/off.
        core.dispatch(crate::Event::TextKey(chord("b", true, false, true)), &editing);
        assert_eq!(core.board().unwrap().get("n1").unwrap().text, "• Alpha\n• Beta");
        core.dispatch(crate::Event::TextKey(chord("b", true, false, true)), &editing);
        assert_eq!(core.board().unwrap().get("n1").unwrap().text, "Alpha\nBeta");

        // Shift+Cmd+A toggles auto-size on/off.
        let was_auto = core.board().unwrap().get("n1").unwrap().text_box.is_none();
        core.dispatch(crate::Event::TextKey(chord("a", true, false, true)), &editing);
        assert_eq!(core.board().unwrap().get("n1").unwrap().text_box.is_none(), !was_auto);
        core.dispatch(crate::Event::TextKey(chord("a", true, false, true)), &editing);
        assert_eq!(core.board().unwrap().get("n1").unwrap().text_box.is_none(), was_auto);

        // Bold + Alt+Shift+C copies format, Cmd+\ clears it, Alt+Shift+V restores it.
        core.dispatch(crate::Event::TextKey(chord("b", true, false, false)), &editing);
        assert!(core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().runs[0].bold);
        core.dispatch(crate::Event::TextKey(chord("c", false, true, true)), &editing);
        core.dispatch(crate::Event::TextKey(chord("\\", true, false, false)), &editing);
        assert!(!core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().runs[0].bold);
        core.dispatch(crate::Event::TextKey(chord("v", false, true, true)), &editing);
        assert!(core.board().unwrap().get("n1").unwrap().text_format.as_ref().unwrap().runs[0].bold);
    }

    #[test]
    fn copy_paste_formatting_auto_size_and_style_actions_round_trip() {
        let mut core = crate::Core::new(Box::new(Store), 1);
        let mut src = crate::tool::place(crate::tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        src.id = "n1".into();
        src.text = "Source".into();
        crate::edit::apply(&mut src, &crate::edit::Edit::Bold(true));
        crate::edit::apply(&mut src, &crate::edit::Edit::FontSize(28.));
        crate::edit::apply(&mut src, &crate::edit::Edit::LineHeight(1.75));
        let mut dst = crate::tool::place(crate::tool::Tool::Note, [200., 0.], 1., 0).unwrap();
        dst.id = "n2".into();
        dst.text = "Target".into();
        let board = crate::doc::Board::from_items("Board", vec![src, dst], 1).unwrap();
        core.dispatch(crate::Event::Open(board), &Default::default());

        core.selection = vec!["n1".into()];
        let st = core.ui_state(false, false);
        core.dispatch(crate::Event::Run(crate::action::Action::CopyTextFormatting), &st);
        core.selection = vec!["n2".into()];
        let st = core.ui_state(false, false);
        core.dispatch(crate::Event::Run(crate::action::Action::PasteTextFormatting), &st);
        let pasted = core.board().unwrap().get("n2").unwrap();
        assert_eq!(pasted.font_size, 28.);
        let fmt = pasted.text_format.as_ref().unwrap();
        assert!(fmt.runs[0].bold);
        assert_eq!(fmt.paras[0].line_height, 1.75);

        core.dispatch(crate::Event::Run(crate::action::Action::ToggleNoteStyle), &st);
        assert!(core.board().unwrap().get("n2").unwrap().compact);
        let was_auto = core.board().unwrap().get("n2").unwrap().text_box.is_none();
        core.dispatch(crate::Event::Run(crate::action::Action::ToggleNoteAutoSize), &st);
        assert_eq!(core.board().unwrap().get("n2").unwrap().text_box.is_none(), !was_auto);
        core.dispatch(crate::Event::Run(crate::action::Action::ToggleNoteAutoSize), &st);
        assert_eq!(core.board().unwrap().get("n2").unwrap().text_box.is_none(), was_auto);

        // Editing chords: Shift+Mod+H toggles yellow highlight, Shift+Mod+Y toggles note style.
        let prev_compact = core.board().unwrap().get("n2").unwrap().compact;
        let h_chord = crate::keys::parse_for("shift+mod+h", core.platform).unwrap();
        let y_chord = crate::keys::parse_for("shift+mod+y", core.platform).unwrap();
        core.style_key(&h_chord);
        assert_eq!(
            crate::edit::summarize_range(core.board().unwrap().get("n2").unwrap(), None).highlight.as_deref(),
            Some(crate::panels::selection::HIGHLIGHTS[0].0)
        );
        core.style_key(&h_chord);
        assert_eq!(crate::edit::summarize_range(core.board().unwrap().get("n2").unwrap(), None).highlight, None);
        core.style_key(&y_chord);
        assert_eq!(core.board().unwrap().get("n2").unwrap().compact, !prev_compact);
    }

    #[test]
    fn local_and_pur_note_links_validate_hit_test_and_route() {
        #[derive(Default)]
        struct MemStore(std::collections::HashMap<String, Vec<u8>>);
        impl crate::Store for MemStore {
            fn read(&self, name: &str) -> Option<Vec<u8>> { self.0.get(name).cloned() }
            fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> { Ok(()) }
        }
        let mut files = std::collections::HashMap::new();
        files.insert("refs/board.pur".to_owned(), vec![1, 2, 3]);
        let mut core = crate::Core::new(Box::new(MemStore(files)), 1);
        core.caps = crate::Capabilities::all();
        let mut note = crate::tool::place(crate::tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        note.id = "n1".into();
        note.text = "Open refs/board.pur or file:///tmp/notes.txt or https://example.com".into();
        fit(&mut note);
        let board = crate::doc::Board::from_items("Board", vec![note.clone()], 1).unwrap();
        core.dispatch(crate::Event::Open(board), &Default::default());

        assert!(validate_link_target("javascript:alert(1)").is_err());
        assert!(validate_link_target("file://").is_err());
        assert!(validate_link_target("./local/image.png").is_ok());

        let (_, laid) = laid_out(&note);
        let pur_char = note.text.find("refs/board.pur").unwrap() + 2;
        let pur_x = laid.lines[0].char_x[pur_char];
        let pur_y = laid.lines[0].y + laid.lines[0].height / 2.;
        assert_eq!(link_at(&note, [pur_x, pur_y]).as_deref(), Some("refs/board.pur"));

        let fx = open_link_target(&mut core, "refs/board.pur");
        assert!(matches!(fx.as_slice(), [crate::Effect::OpenIntent(intent)]
            if matches!(&intent.source, crate::OpenSource::BoardFile { name, .. } if name == "board.pur")), "{fx:?}");
        assert_eq!(open_link_target(&mut core, "file:///tmp/notes.txt"), vec![crate::Effect::OpenLocalPath("/tmp/notes.txt".into())]);
        assert_eq!(open_link_target(&mut core, "https://example.com"), vec![crate::Effect::OpenUrl("https://example.com".into())]);
    }

    #[test]
    fn every_paragraph_and_wrapped_line_of_a_note_shares_one_alignment() {
        let mut note = crate::tool::place(crate::tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        note.text = "hi\nhello world".into();
        note.text_box = None;
        note.compact = false;
        // Mixed paragraphs, as an old style switch plus a typed Enter used to leave them.
        let mut format = ref_editor::TextFormat { runs: vec![base_run(&note)], paras: Vec::new(), padding: [16., 16.] };
        let para = |align| ref_editor::TextPara { align, top: 0., bottom: 0., indent: 0., line_height: 0. };
        format.paras = vec![para(0), para(1)];
        note.text_format = Some(format.clone());
        let mixed = layout(&note);
        format.paras = vec![para(1), para(1)];
        note.text_format = Some(format);
        let centred = layout(&note);
        let xs = |l: &Layout| l.fragments.iter().map(|f| f.x).collect::<Vec<_>>();
        assert_eq!(xs(&mixed), xs(&layout_with_first_align(&note, 0)), "first paragraph decides");
        assert_ne!(xs(&mixed), xs(&centred));
        let x = xs(&mixed);
        assert!((x[0] - x[1]).abs() < 1e-6, "both paragraphs start at the same x when left aligned: {x:?}");
    }

    fn layout_with_first_align(note: &Item, align: u8) -> Layout {
        let mut note = note.clone();
        if let Some(format) = note.text_format.as_mut() {
            for para in &mut format.paras {
                para.align = align;
            }
        }
        layout(&note)
    }

    #[test]
    fn note_style_padding_and_centering_follow_comfortable_and_compact() {
        let mut comfortable = crate::tool::place(crate::tool::Tool::Note, [0., 0.], 1., 0).unwrap();
        comfortable.text = "hi\nhello world".into();
        comfortable.text_box = None;
        comfortable.compact = false;
        crate::edit::apply(&mut comfortable, &crate::edit::Edit::Align(1));
        assert_eq!(padding(&comfortable), [16., 16.]);
        let layout_c = layout(&comfortable);
        let first_x = layout_c.fragments[0].x;
        let first_right = layout_c.width - (first_x + layout_c.fragments[0].width);
        assert!((first_x - first_right).abs() < 1e-6, "Comfortable centres multi-line text: {first_x} vs {first_right}");

        // Tall fixed Comfortable note vertically centres fragments.
        comfortable.text_box = Some([layout_c.width, 180.]);
        fit(&mut comfortable);
        let tall = layout(&comfortable);
        let top = tall.fragments[0].y;
        let bottom = tall.height - tall.fragments.last().unwrap().y;
        assert!(top > 30., "Comfortable vertically centres in tall box (top={top}, bottom={bottom})");

        // Compact tight padding [4, 4] and no forced vertical centering.
        let mut compact = comfortable.clone();
        compact.compact = true;
        compact.text_box = None;
        compact.text_format = None;
        assert_eq!(padding(&compact), [4., 4.]);
        fit(&mut compact);
        let layout_k = layout(&compact);
        assert!((layout_k.fragments[0].x - 4.).abs() < 1e-6);
        assert!(compact.width < comfortable.width && compact.height < comfortable.height);
    }

}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct CopiedTextFormat {
    size: f64,
    color: String,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    font: String,
    weight: u16,
    spacing: f64,
    highlight: Option<String>,
    align: u8,
    top: f64,
    bottom: f64,
    indent: f64,
    line_height: f64,
}

/// Step to the next (`forward == true`) or previous bundled font family.
pub fn step_font_family(current: &str, forward: bool) -> &'static str {
    let idx = FONT_FAMILIES.iter().position(|f| f.eq_ignore_ascii_case(current.trim()));
    match (idx, forward) {
        (Some(i), true) => FONT_FAMILIES[(i + 1) % FONT_FAMILIES.len()],
        (Some(i), false) => FONT_FAMILIES[(i + FONT_FAMILIES.len() - 1) % FONT_FAMILIES.len()],
        (None, true) => FONT_FAMILIES[0],
        (None, false) => FONT_FAMILIES[FONT_FAMILIES.len() - 1],
    }
}

fn active_font(item: &Item, range: Option<&std::ops::Range<usize>>) -> String {
    let base = base_run(item);
    if let (Some(r), Some(fmt)) = (range.filter(|r| !r.is_empty()), item.text_format.as_ref()) {
        let mut offset = 0usize;
        if let Some(run) = fmt.runs.iter().find(|run| {
            offset += run.len as usize;
            offset > r.start
        }) {
            return if run.font.is_empty() { base.font } else { run.font.clone() };
        }
    }
    item.text_format
        .as_ref()
        .and_then(|f| f.runs.first())
        .map(|r| if r.font.is_empty() { base.font.clone() } else { r.font.clone() })
        .unwrap_or(base.font)
}

fn overlapping_paras(text: &str, range: Option<&std::ops::Range<usize>>) -> Option<(usize, usize)> {
    let range = range?;
    let mut lo = None;
    let mut hi = 0usize;
    let mut pos = 0usize;
    for (idx, line) in text.split('\n').enumerate() {
        let len = line.chars().count();
        let end = pos + len;
        if end >= range.start && pos <= range.end {
            if lo.is_none() {
                lo = Some(idx);
            }
            hi = idx + 1;
        }
        pos = end + 1;
    }
    lo.map(|s| (s, hi.max(s + 1)))
}

fn is_windows_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn decode_file_uri(raw: &str) -> Option<String> {
    let tail = raw.get("file://".len()..)?;
    let path = if let Some(rest) = tail.strip_prefix("localhost/") {
        format!("/{rest}")
    } else if tail.starts_with('/') {
        let bytes = tail.as_bytes();
        if bytes.len() >= 4 && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' && matches!(bytes[3], b'/' | b'\\') {
            tail[1..].to_owned()
        } else {
            tail.to_owned()
        }
    } else {
        return None;
    };
    if path.trim().is_empty() || path == "/" {
        return None;
    }
    Some(path)
}

/// Validate a link target for `LINK_POPOVER_ID` / `Cmd/Ctrl+K`: accepts `http(s)://`, `miref://`,
/// `file://`, `.pur`/`.mir` board paths, and relative/absolute local paths while rejecting unsafe schemes.
pub fn validate_link_target(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(crate::i18n::tr("Enter a valid http:// or https:// URL.").into_owned());
    }
    if crate::sync::parse_board_link(trimmed).is_ok() {
        return Ok(trimmed.to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return crate::media::validate_http_url(trimmed);
    }
    if lower.starts_with("file://") {
        if decode_file_uri(trimmed).is_some() {
            return Ok(trimmed.to_owned());
        }
        return Err(crate::i18n::tr("Enter a valid http:// or https:// URL.").into_owned());
    }
    // Reject explicit non-file URI schemes (`javascript:`, `data:`, `vbscript:`, etc.) while keeping Windows `C:\`.
    if !is_windows_drive_path(trimmed)
        && let Some(colon) = trimmed.find(':')
        && !trimmed[..colon].contains(['/', '\\'])
    {
        return Err(crate::i18n::tr("Enter a valid http:// or https:// URL.").into_owned());
    }
    let looks_like_path = trimmed.starts_with(['/', '.', '~', '\\'])
        || is_windows_drive_path(trimmed)
        || trimmed.contains(['/', '\\'])
        || lower.ends_with(".pur")
        || lower.ends_with(".mir")
        || (!trimmed.contains(char::is_whitespace)
            && trimmed
                .rsplit_once('.')
                .is_some_and(|(stem, ext)| !stem.is_empty() && (1..=10).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric())));
    if looks_like_path {
        Ok(trimmed.to_owned())
    } else {
        Err(crate::i18n::tr("Enter a valid http:// or https:// URL.").into_owned())
    }
}

/// Dispatch an item's link target (`OpenIntent` for `.pur`/`.mir`/board links, `OpenLocalPath` for local
/// files, and `OpenUrl` for `http(s)://`).
pub fn open_link_target(core: &mut crate::Core, raw: &str) -> Vec<crate::Effect> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if crate::sync::parse_board_link(trimmed).is_ok() {
        return core.open_or_intent(crate::OpenSource::Link(trimmed.to_owned()), crate::OpenDisposition::Default);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return match crate::media::validate_http_url(trimmed) {
            Ok(valid) => vec![crate::Effect::OpenUrl(valid)],
            Err(msg) => vec![crate::Effect::Error(msg)],
        };
    }
    let path = if lower.starts_with("file://") {
        let Some(p) = decode_file_uri(trimmed) else {
            return vec![crate::Effect::Error(crate::i18n::tr("Invalid local file link.").into_owned())];
        };
        p
    } else if validate_link_target(trimmed).is_ok() {
        trimmed.to_owned()
    } else {
        return vec![crate::Effect::Error(crate::i18n::tr("Invalid link target.").into_owned())];
    };
    let path_lower = path.to_ascii_lowercase();
    if path_lower.ends_with(".pur") || path_lower.ends_with(".mir") {
        if let Some(bytes) = core.store.read(&path).or_else(|| core.store.read(path.trim_start_matches('/')))
            && !bytes.is_empty()
        {
            let name = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_owned();
            return core.open_or_intent(
                crate::OpenSource::BoardFile { name, bytes },
                crate::OpenDisposition::Default,
            );
        }
    }
    vec![crate::Effect::OpenLocalPath(path)]
}

/// Open an item's attached `Node::url` using [`open_link_target`].
pub fn open_item_link(core: &mut crate::Core, item: &Item) -> Vec<crate::Effect> {
    let Some(url) = item.url.as_deref() else { return Vec::new() };
    open_link_target(core, url)
}

/// Find a clickable link (`http(s)://`, `file://`, `.pur`/`.mir`, or local path) at item-local `[x, y]`.
pub fn link_at(item: &Item, local: [f64; 2]) -> Option<String> {
    if !matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse) || item.text.is_empty() {
        return None;
    }
    let scale = safe_scale(item);
    let [lx, ly] = [local[0] / scale, local[1] / scale];
    let (_, laid) = laid_out(item);
    let line = laid.lines.iter().find(|l| {
        ly >= l.y && ly <= l.y + l.height && lx >= l.x && lx <= l.x + l.width
    })?;
    let (idx, _) = index_in_line(line, lx, false);
    let chars: Vec<char> = item.text.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let pos = idx.min(chars.len().saturating_sub(1));
    let pos = if chars[pos].is_whitespace() && pos > 0 && !chars[pos - 1].is_whitespace() {
        pos - 1
    } else {
        pos
    };
    if chars[pos].is_whitespace() {
        return None;
    }
    let mut lo = pos;
    while lo > 0 && !chars[lo - 1].is_whitespace() {
        lo -= 1;
    }
    let mut hi = pos + 1;
    while hi < chars.len() && !chars[hi].is_whitespace() {
        hi += 1;
    }
    let raw: String = chars[lo..hi].iter().collect();
    let trimmed = raw.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';'));
    validate_link_target(trimmed).ok()
}

/// `ToggleChecklist`, `CopyTextFormatting`, `PasteTextFormatting`, `ToggleNoteAutoSize`, `ToggleNoteStyle` (`v2-notes`).
pub fn note_action(core: &mut crate::Core, action: crate::action::Action) -> Vec<crate::Effect> {
    use crate::action::Action;
    use crate::edit::{self, Edit};
    let Some(board) = &core.board else { return Vec::new() };
    let selected: Vec<Item> = core.selection.iter().filter_map(|id| board.get(id).cloned()).collect();
    if selected.is_empty() {
        return Vec::new();
    }
    match action {
        Action::CopyTextFormatting => {
            let Some(item) = selected.iter().find(|i| matches!(i.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse)) else {
                return Vec::new();
            };
            let range = (core.selection.len() == 1).then(|| core.text_range.clone()).flatten();
            let summary = edit::summarize_range(item, range.clone());
            let base = base_run(item);
            let run = range
                .as_ref()
                .filter(|r| !r.is_empty())
                .and_then(|r| item.text_format.as_ref().and_then(|f| {
                    let mut off = 0usize;
                    f.runs.iter().find(|run| { off += run.len as usize; off > r.start })
                }))
                .or_else(|| item.text_format.as_ref().and_then(|f| f.runs.first()))
                .unwrap_or(&base);
            let para = edit::summarize_para(item);
            let copied = CopiedTextFormat {
                size: summary.size,
                color: summary.color,
                bold: summary.bold,
                italic: summary.italic,
                underline: summary.underline,
                strike: summary.strike,
                font: if run.font.is_empty() { base.font.clone() } else { run.font.clone() },
                weight: weight_of(run),
                spacing: run.spacing,
                highlight: summary.highlight,
                align: para.align,
                top: para.top,
                bottom: para.bottom,
                indent: para.indent,
                line_height: para.line_height,
            };
            if let Ok(json) = serde_json::to_string(&copied) {
                core.setting_drafts.insert(COPIED_TEXT_FORMAT_KEY.into(), json);
                vec![crate::Effect::Notice(crate::i18n::tr("Copied text formatting").into_owned()), crate::Effect::View]
            } else {
                Vec::new()
            }
        }
        Action::PasteTextFormatting => {
            if crate::sync::read_only(core) {
                return vec![crate::Effect::Error(crate::i18n::tr("You can view this board but not edit it.").into_owned())];
            }
            let Some(fmt) = core.setting_drafts.get(COPIED_TEXT_FORMAT_KEY).and_then(|s| serde_json::from_str::<CopiedTextFormat>(s).ok()) else {
                return vec![crate::Effect::Notice(crate::i18n::tr("Copy text formatting from a note first.").into_owned())];
            };
            let range = (core.selection.len() == 1).then(|| core.text_range.clone()).flatten().filter(|r| !r.is_empty());
            let mut items = Vec::new();
            for mut item in selected {
                if item.locked || !matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse) {
                    continue;
                }
                if let Some(r) = range.clone() {
                    for ch in [
                        Edit::FontSize(fmt.size),
                        Edit::FontFamily(fmt.font.clone()),
                        Edit::TextColor(fmt.color.clone()),
                        Edit::Bold(fmt.bold),
                        Edit::Italic(fmt.italic),
                        Edit::Underline(fmt.underline),
                        Edit::Strike(fmt.strike),
                        Edit::Highlight(fmt.highlight.clone()),
                    ] {
                        edit::apply_range(&mut item, r.clone(), &ch);
                    }
                    if let Some((lo, hi)) = overlapping_paras(&item.text, Some(&r)) {
                        let paras = edit::ensure_paras(&mut item);
                        for p in paras.paras.iter_mut().take(hi).skip(lo) {
                            *p = TextPara {
                                align: fmt.align,
                                top: fmt.top,
                                bottom: fmt.bottom,
                                indent: fmt.indent,
                                line_height: fmt.line_height,
                            };
                        }
                    }
                } else {
                    edit::map_runs(&mut item, |run| {
                        run.size = fmt.size;
                        run.color = fmt.color.clone();
                        run.bold = fmt.bold;
                        run.weight = fmt.weight;
                        run.italic = fmt.italic;
                        run.underline = fmt.underline;
                        run.strike = fmt.strike;
                        run.font = fmt.font.clone();
                        run.spacing = fmt.spacing;
                        run.highlight = fmt.highlight.clone();
                    });
                    item.font_size = fmt.size;
                    edit::set_text_color(&mut item, fmt.color.clone());
                    let tf = edit::ensure_paras(&mut item);
                    tf.runs = edit::merge_runs(std::mem::take(&mut tf.runs));
                    for p in &mut tf.paras {
                        *p = TextPara {
                            align: fmt.align,
                            top: fmt.top,
                            bottom: fmt.bottom,
                            indent: fmt.indent,
                            line_height: fmt.line_height,
                        };
                    }
                }
                if matches!(item.kind, Kind::Text | Kind::Note) {
                    fit_centered(&mut item);
                }
                items.push(item);
            }
            if items.is_empty() { Vec::new() } else { core.commit_board(ref_editor::Command::Put { items }) }
        }
        Action::ToggleChecklist => {
            let ids: Vec<String> = selected
                .iter()
                .filter(|i| !i.locked && edit::is_compatible(i, &Edit::Checklist))
                .map(|i| i.id.clone())
                .collect();
            let Some(cmd) = crate::ops::edit(board, &ids, &Edit::Checklist) else { return Vec::new() };
            core.commit_board(cmd)
        }
        Action::ToggleNumberedList => {
            let ids: Vec<String> = selected
                .iter()
                .filter(|i| !i.locked && edit::is_compatible(i, &Edit::Numbered))
                .map(|i| i.id.clone())
                .collect();
            let Some(cmd) = crate::ops::edit(board, &ids, &Edit::Numbered) else { return Vec::new() };
            core.commit_board(cmd)
        }
        Action::ToggleNoteAutoSize => {
            let notes: Vec<&Item> = selected.iter().filter(|i| !i.locked && matches!(i.kind, Kind::Text | Kind::Note)).collect();
            if notes.is_empty() {
                return Vec::new();
            }
            let make_auto = notes.iter().any(|i| i.text_box.is_some());
            let ids: Vec<String> = notes.iter().map(|i| i.id.clone()).collect();
            let Some(cmd) = crate::ops::edit(board, &ids, &Edit::AutoSize(make_auto)) else { return Vec::new() };
            core.commit_board(cmd)
        }
        Action::ToggleNoteStyle => {
            let notes: Vec<&Item> = selected.iter().filter(|i| !i.locked && matches!(i.kind, Kind::Text | Kind::Note)).collect();
            if notes.is_empty() {
                return Vec::new();
            }
            let make_compact = notes.iter().any(|i| !i.compact);
            let ids: Vec<String> = notes.iter().map(|i| i.id.clone()).collect();
            let Some(cmd) = crate::ops::edit(board, &ids, &Edit::Compact(make_compact)) else { return Vec::new() };
            core.commit_board(cmd)
        }
        _ => Vec::new(),
    }
}

fn checklist_line_entries(item: &Item) -> Vec<(usize, [f64; 4])> {
    if !matches!(item.kind, Kind::Text | Kind::Note | Kind::Rectangle | Kind::Ellipse) || item.text.is_empty() {
        return Vec::new();
    }
    let (runs, laid) = laid_out(item);
    let chars: Vec<char> = item.text.chars().collect();
    let scale = safe_scale(item);
    let mut line_starts = Vec::with_capacity(laid.lines.len());
    let mut para_idx = 0usize;
    for line in &laid.lines {
        line_starts.push(para_idx);
        if line.hard_break {
            para_idx += 1;
        }
    }
    let mut out = Vec::new();
    for (line, para) in laid.lines.iter().zip(line_starts) {
        let is_para_start = line.start == 0 || chars.get(line.start.wrapping_sub(1)) == Some(&'\n');
        if !is_para_start
            || !matches!(chars.get(line.start), Some('☐' | '☑'))
            || chars.get(line.start + 1) != Some(&' ')
            || line.char_x.len() < 2
        {
            continue;
        }
        let font_size = line.spans.first().and_then(|&s| runs.get(s)).map_or(item.font_size, |r| r.size);
        let adv = (line.char_x[1] - line.char_x[0]).max(0.0);
        let side = (font_size * 0.78).max(adv * 0.8).max(8.0);
        let lx = (line.char_x[0] + (adv - side) * 0.5).max(0.0);
        let ly = line.y + (line.height - side) * 0.5;
        out.push((para, [lx * scale, ly * scale, side * scale, side * scale]));
    }
    out
}

/// Checkbox rects (item-local) of a checklist note's `"☐ "` / `"☑ "` lines (`v2-notes`).
pub fn checkbox_boxes(item: &ref_editor::Node) -> Vec<([f64; 4], bool)> {
    let paras: Vec<&str> = item.text.split('\n').collect();
    checklist_line_entries(item)
        .into_iter()
        .map(|(para, rect)| (rect, paras.get(para).is_some_and(|line| line.starts_with('☑'))))
        .collect()
}

/// 0-based `'\n'` line index of the checklist line whose box contains the item-local point, if any (`v2-notes`).
pub fn checkbox_at(item: &ref_editor::Node, local: [f64; 2]) -> Option<usize> {
    checklist_line_entries(item).into_iter().find_map(|(line_idx, [x, y, w, h])| {
        (local[0] >= x && local[0] <= x + w && local[1] >= y && local[1] <= y + h).then_some(line_idx)
    })
}

/// Toggle `"☐ "` ↔ `"☑ "` on the 0-based `'\n'` line `line_idx` while preserving formatting spans.
pub fn toggle_checkbox_line(item: &mut Item, line_idx: usize) -> bool {
    let mut lines: Vec<String> = item.text.split('\n').map(str::to_owned).collect();
    let Some(line) = lines.get_mut(line_idx) else { return false };
    if let Some(rest) = line.strip_prefix("☐ ") {
        *line = format!("☑ {rest}");
    } else if let Some(rest) = line.strip_prefix("☑ ") {
        *line = format!("☐ {rest}");
    } else {
        return false;
    }
    let next = lines.join("\n");
    if let Some(format) = item.text_format.take() {
        item.text_format = Some(retext(format, &item.text, &next));
    }
    item.text = next;
    true
}
