//! Lays styled text out in lines, using only measurements from the fonts.
use crate::{LineMetrics, Style, line_metrics, measure};
use unicode_linebreak::{BreakOpportunity, linebreaks};

#[derive(Clone, Debug, Default)]
pub struct Para {
    /// 0 left, 1 centre, 2 right, 3 justify.
    pub align: u8,
    pub top: f64,
    pub bottom: f64,
    /// Factor of the font's line height. Zero means natural.
    pub line_height: f64,
    pub indent: f64,
}

#[derive(Clone, Debug)]
pub struct Span {
    pub style: Style,
    /// Characters this style covers.
    pub len: u32,
}

pub struct Block<'a> {
    pub text: &'a str,
    pub spans: &'a [Span],
    pub base: &'a Style,
    pub paras: &'a [Para],
    pub padding: [f64; 2],
    /// Fixed box size. Without it the box follows the text.
    pub size: Option<[f64; 2]>,
    /// Vertically centre text within a fixed box taller than the laid-out content.
    pub center_y: bool,
}

pub struct Piece {
    pub text: String,
    pub span: usize,
    pub x: f64,
    pub y: f64,
    pub baseline: f64,
    pub width: f64,
    /// Starting Unicode char index in `Block::text` (inclusive).
    pub start: usize,
    /// Ending Unicode char index in `Block::text` (exclusive).
    pub end: usize,
    /// Visual line index in `Laid::lines`.
    pub line: usize,
}

/// Geometry and exact per-character x boundaries for one laid-out visual line.
#[derive(Clone, Debug)]
pub struct Line {
    /// Starting Unicode char index in `Block::text` (inclusive).
    pub start: usize,
    /// Ending Unicode char index of the untrimmed row (exclusive; equals `start` on an empty line).
    pub end: usize,
    /// Ending Unicode char index of the visible (trimmed) row (exclusive; `start <= trimmed_end <= end`).
    pub trimmed_end: usize,
    /// True if this line ends at a hard newline or end of text; false if soft-wrapped.
    pub hard_break: bool,
    /// Top y of this line in layout pixels.
    pub y: f64,
    /// Total height of this line in layout pixels.
    pub height: f64,
    /// Baseline y of this line in layout pixels.
    pub baseline: f64,
    /// Starting x of this line in layout pixels (after padding, indent, lead, and alignment).
    pub x: f64,
    /// Visual width of trimmed content on this line.
    pub width: f64,
    /// Default caret top y in layout pixels (using the base run metrics).
    pub caret_y: f64,
    /// Default caret height in layout pixels (using the base run size).
    pub caret_height: f64,
    /// Layout-pixel x-position for every Unicode char boundary `start..=end` (`len == end - start + 1`).
    pub char_x: Vec<f64>,
    /// Span index for each char in `start..end` (`len == end - start`).
    pub spans: Vec<usize>,
}

pub struct Laid {
    pub pieces: Vec<Piece>,
    pub lines: Vec<Line>,
    pub width: f64,
    pub height: f64,
    /// Total Unicode chars laid out (capped at `MAX_CHARS`).
    pub total_chars: usize,
}

type Atom = (char, usize, usize);
const MAX_CHARS: usize = 20_000;
/// Qt lists step by 40 in the file; PureRef draws that step as 30.
const LIST_STEP: f64 = 0.75;

struct Chunk {
    text: String,
    span: usize,
    width: f64,
    start: usize,
    end: usize,
}

fn chunks(line: &[Atom], spans: &[Span]) -> Vec<Chunk> {
    let mut out: Vec<Chunk> = Vec::new();
    for &(ch, span, idx) in line {
        match out.last_mut() {
            Some(last) if last.span == span => {
                last.text.push(ch);
                last.end = idx + 1;
            }
            _ => out.push(Chunk { text: ch.to_string(), span, width: 0., start: idx, end: idx + 1 }),
        }
    }
    for part in &mut out {
        part.width = measure(&part.text, &spans[part.span].style);
    }
    out
}

fn trimmed(line: &[Atom]) -> &[Atom] {
    let end = line.iter().rposition(|a| !a.0.is_whitespace()).map_or(0, |n| n + 1);
    &line[..end]
}

fn width_of(line: &[Atom], spans: &[Span]) -> f64 { chunks(trimmed(line), spans).iter().map(|c| c.width).sum() }

/// The "1. " or bullet that opens a list paragraph.
fn marker(atoms: &[Atom]) -> &[Atom] {
    let digits = atoms.iter().take_while(|a| a.0.is_ascii_digit()).count();
    let end = if digits > 0 && atoms.get(digits).is_some_and(|a| a.0 == '.') {
        digits + 1
    } else if atoms.first().is_some_and(|a| a.0 == '\u{2022}') {
        1
    } else {
        return &[];
    };
    if atoms.get(end).is_some_and(|a| a.0 == ' ') { &atoms[..=end] } else { &[] }
}

/// Places where Unicode allows a line to end, as character counts.
fn breaks(atoms: &[Atom]) -> Vec<usize> {
    let text: String = atoms.iter().map(|a| a.0).collect();
    let mut chars = 0;
    let mut bytes = text.char_indices().map(|(at, _)| at).peekable();
    linebreaks(&text).filter(|b| matches!(b.1, BreakOpportunity::Allowed | BreakOpportunity::Mandatory)).map(|(at, _)| {
        while bytes.peek().is_some_and(|b| *b < at) { bytes.next(); chars += 1; }
        chars
    }).collect()
}

/// Splits a paragraph into lines. The first line may be `extra` wider, for a hanging list marker.
fn lines<'a>(atoms: &'a [Atom], spans: &[Span], room: f64, extra: f64) -> Vec<&'a [Atom]> {
    if !room.is_finite() || atoms.is_empty() { return vec![atoms]; }
    let mut out = Vec::new();
    let (mut start, mut last) = (0, 0);
    let limit = |out: &Vec<&[Atom]>| room + if out.is_empty() { extra } else { 0. };
    for end in breaks(atoms) {
        loop {
            if width_of(&atoms[start..end], spans) <= limit(&out) { last = end; break; }
            if last > start {
                out.push(&atoms[start..last]);
                start = last;
                continue;
            }
            // One word wider than the box is cut between characters.
            let mut cut = start + 1;
            while cut < end && width_of(&atoms[start..=cut], spans) <= limit(&out) { cut += 1; }
            if cut >= end { last = end; break; }
            out.push(&atoms[start..cut]);
            (start, last) = (cut, cut);
        }
    }
    if start < atoms.len() { out.push(&atoms[start..]); }
    out
}

struct Flow<'a> {
    block: &'a Block<'a>,
    pieces: Vec<Piece>,
    lines: Vec<Line>,
    /// Per-line alignment metadata `(align, indent - lead)` used when `block.size` is `None`.
    line_aligns: Vec<(u8, f64)>,
    y: f64,
    previous: f64,
    widest: f64,
    paragraph: usize,
}

impl Flow<'_> {
    fn paragraph(&mut self, atoms: &[Atom], para_start: usize) {
        let block = self.block;
        let para = block.paras.get(self.paragraph).or(block.paras.first());
        self.paragraph += 1;
        let list = !marker(atoms).is_empty();
        let indent = para.map_or(0., |p| p.indent) * if list { LIST_STEP } else { 1. };
        let hang = if indent > 0. { chunks(marker(atoms), block.spans).iter().map(|c| c.width).sum() } else { 0. };
        let room = block.size.map_or(f64::INFINITY, |s| (s[0] - 2. * block.padding[0] - indent).max(1.));
        self.y += self.previous.max(para.map_or(0., |p| p.top));
        self.previous = para.map_or(0., |p| p.bottom);
        let rows = lines(atoms, block.spans, room, hang);
        let count = rows.len();
        for (index, row) in rows.into_iter().enumerate() {
            let hard_break = index + 1 == count;
            self.line(row, para_start, hard_break, para, index, count, [indent, room, if index == 0 { hang } else { 0. }]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn line(&mut self, row: &[Atom], para_start: usize, hard_break: bool, para: Option<&Para>, index: usize, count: usize, [indent, room, lead]: [f64; 3]) {
        let block = self.block;
        let line = trimmed(row);
        let parts = chunks(line, block.spans);
        let mut most = LineMetrics { ascent: 0., descent: 0., gap: 0. };
        if parts.is_empty() { most = line_metrics(block.base); }
        for part in &parts {
            let m = line_metrics(&block.spans[part.span].style);
            most = LineMetrics { ascent: most.ascent.max(m.ascent), descent: most.descent.max(m.descent), gap: most.gap.max(m.gap) };
        }
        let factor = para.map_or(1., |p| if p.line_height > 0. { p.line_height } else { 1. });
        let height = most.height() * factor;
        let line_y = self.y;
        let baseline = line_y + most.ascent + (height - most.height()) / 2.;
        let used: f64 = parts.iter().map(|p| p.width).sum();
        let space = if room.is_finite() { room } else { used };
        let align = para.map_or(0, |p| p.align);
        let spaces = line.iter().filter(|a| a.0 == ' ').count();
        let extra = if align == 3 && index + 1 < count && spaces > 0 { ((space - used) / spaces as f64).max(0.) } else { 0. };
        let shift = match align { 1 => (space - used) / 2., 2 => space - used, _ => 0. };
        let line_x = block.padding[0] + indent - lead + shift;
        let mut x = line_x;
        let line_idx = self.lines.len();
        let start = row.first().map_or(para_start, |a| a.2);
        let end = row.last().map_or(para_start, |a| a.2 + 1);
        let trimmed_end = line.last().map_or(start, |a| a.2 + 1);
        let mut char_x = Vec::with_capacity(end - start + 1);
        char_x.push(line_x);
        for chunk in parts {
            let span = chunk.span;
            let style = &block.spans[span].style;
            let ascent = line_metrics(style).ascent;
            if extra > 0. {
                let mut word_start = chunk.start;
                for word in chunk.text.split_inclusive(' ') {
                    let word_chars = word.chars().count();
                    let word_end = word_start + word_chars;
                    let shaped = crate::shape::shaped(word, style);
                    let w = shaped.width_at(style);
                    let pos = shaped.positions_at(style);
                    let trailing = if word.ends_with(' ') { extra } else { 0. };
                    self.pieces.push(Piece {
                        text: word.into(),
                        span,
                        x,
                        y: baseline - ascent,
                        baseline,
                        width: w,
                        start: word_start,
                        end: word_end,
                        line: line_idx,
                    });
                    for j in 0..word_chars {
                        let pad = if j + 1 == word_chars { trailing } else { 0. };
                        char_x.push(x + pos[j + 1] + pad);
                    }
                    x += w + trailing;
                    word_start = word_end;
                }
            } else {
                let shaped = crate::shape::shaped(&chunk.text, style);
                let pos = shaped.positions_at(style);
                let chunk_chars = chunk.end - chunk.start;
                let width = chunk.width;
                self.pieces.push(Piece {
                    text: chunk.text,
                    span,
                    x,
                    y: baseline - ascent,
                    baseline,
                    width,
                    start: chunk.start,
                    end: chunk.end,
                    line: line_idx,
                });
                for j in 0..chunk_chars {
                    char_x.push(x + pos[j + 1]);
                }
                x += width;
            }
        }
        // Extend char_x across any trimmed trailing whitespace on this row so caret/hit-test
        // positions remain distinct for trailing spaces.
        if line.len() < row.len() {
            for tchunk in chunks(&row[line.len()..], block.spans) {
                let style = &block.spans[tchunk.span].style;
                let shaped = crate::shape::shaped(&tchunk.text, style);
                let pos = shaped.positions_at(style);
                let tc = tchunk.end - tchunk.start;
                for j in 0..tc {
                    char_x.push(x + pos[j + 1]);
                }
                x += tchunk.width;
            }
        }
        let base_ascent = line_metrics(block.base).ascent;
        let line_width = if extra > 0. { space } else { used };
        self.lines.push(Line {
            start,
            end,
            trimmed_end,
            hard_break,
            y: line_y,
            height,
            baseline,
            x: line_x,
            width: line_width,
            caret_y: baseline - base_ascent,
            caret_height: block.base.size,
            char_x,
            spans: row.iter().map(|a| a.1).collect(),
        });
        self.widest = self.widest.max(line_width + indent - lead + 2. * block.padding[0]);
        self.line_aligns.push((align, indent - lead));
        self.y += height;
    }
}

pub fn layout(block: &Block) -> Laid {
    let mut flow = Flow {
        block,
        pieces: Vec::new(),
        lines: Vec::new(),
        line_aligns: Vec::new(),
        y: block.padding[1],
        previous: 0.,
        widest: 0.,
        paragraph: 0,
    };
    let (mut span, mut left, mut atoms) = (0, block.spans.first().map_or(0, |s| i64::from(s.len)), Vec::new());
    let mut para_start = 0;
    let mut total_chars = 0;
    for (idx, ch) in block.text.chars().take(MAX_CHARS).enumerate() {
        total_chars = idx + 1;
        while left <= 0 && span + 1 < block.spans.len() {
            span += 1;
            left = i64::from(block.spans[span].len);
        }
        left -= 1;
        if ch == '\n' {
            flow.paragraph(&atoms, para_start);
            atoms.clear();
            para_start = idx + 1;
        } else {
            atoms.push((ch, span, idx));
        }
    }
    flow.paragraph(&atoms, para_start);
    let bottom = flow.y + flow.previous + block.padding[1];
    let width = block.size.map_or(flow.widest, |s| s[0]).max(1.);
    let height = bottom.max(block.size.map_or(0., |s| s[1])).max(1.);
    if block.size.is_none() {
        let mut piece_dx = vec![0.0; flow.lines.len()];
        let mut any_dx = false;
        for (idx, (line, &(align, indent_lead))) in flow.lines.iter_mut().zip(&flow.line_aligns).enumerate() {
            let avail = (flow.widest - 2. * block.padding[0] - indent_lead).max(line.width);
            let dx = match align {
                1 => (avail - line.width) * 0.5,
                2 => avail - line.width,
                _ => 0.,
            };
            if dx > 0. {
                any_dx = true;
                piece_dx[idx] = dx;
                line.x += dx;
                for cx in &mut line.char_x {
                    *cx += dx;
                }
            }
        }
        if any_dx {
            for piece in &mut flow.pieces {
                piece.x += piece_dx[piece.line];
            }
        }
    }
    if block.center_y && height > bottom {
        let dy = (height - bottom) * 0.5;
        for piece in &mut flow.pieces {
            piece.y += dy;
            piece.baseline += dy;
        }
        for line in &mut flow.lines {
            line.y += dy;
            line.baseline += dy;
            line.caret_y += dy;
        }
    }
    Laid {
        width,
        height,
        pieces: flow.pieces,
        lines: flow.lines,
        total_chars,
    }
}

/// Plain word wrap, for table cells.
pub fn wrap(text: &str, style: &Style, width: f64) -> Vec<String> {
    let spans = [Span { style: style.clone(), len: u32::MAX }];
    text.split('\n').flat_map(|paragraph| {
        let atoms: Vec<Atom> = paragraph.chars().enumerate().map(|(i, c)| (c, 0, i)).collect();
        lines(&atoms, &spans, width, 0.).into_iter().map(|l| trimmed(l).iter().map(|a| a.0).collect()).collect::<Vec<String>>()
    }).collect()
}
