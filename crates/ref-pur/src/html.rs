//! Qt rich-text (the HTML PureRef 2 stores for notes) → plain text, character
//! runs (size, colour, weight, italic, underline, family, highlight, letter
//! spacing) and paragraph styles (alignment, margins, line height, indent).
//!
//! Qt writes `white-space: pre-wrap` blocks: whitespace inside a `<p>`/`<li>`
//! is text, whitespace between blocks is markup only.

use crate::{PurPara, PurRun};

#[derive(Clone, PartialEq)]
struct Style {
    size: Option<f32>,
    color: Option<[u8; 4]>,
    weight: u16,
    italic: bool,
    underline: bool,
    strike: bool,
    font: Option<String>,
    highlight: Option<[u8; 4]>,
    spacing: f32,
}

pub struct Note {
    pub text: String,
    pub runs: Vec<PurRun>,
    pub paras: Vec<PurPara>,
    /// dominant run (most characters): size/colour unset when not styled
    pub size: Option<f32>,
    pub color: Option<[u8; 4]>,
    pub bold: bool,
}

/// Qt's indent step for `-qt-block-indent` / `-qt-list-indent` (px).
const INDENT: f32 = 40.0;
/// Qt's default size when nothing sets one (px)
pub const DEFAULT_SIZE: f32 = 13.0;

pub fn parse_color(s: &str) -> Option<[u8; 4]> {
    let h = s.trim().strip_prefix('#')?;
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        // Qt's #AARRGGBB
        8 => Some([byte(2)?, byte(4)?, byte(6)?, byte(0)?]),
        _ => None,
    }
}

fn num(v: &str) -> Option<f32> {
    let n: String = v
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    n.parse().ok()
}

fn length(v: &str) -> Option<f32> {
    let n = num(v)?;
    Some(if v.trim().ends_with("pt") {
        n * 4.0 / 3.0
    } else {
        n
    })
}

fn decls(css: &str) -> impl Iterator<Item = (String, &str)> {
    css.split(';')
        .filter_map(|d| d.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim()))
}

fn apply_css(mut st: Style, css: &str) -> Style {
    for (k, v) in decls(css) {
        match k.as_str() {
            "font-size" => {
                let base = st.size.unwrap_or(DEFAULT_SIZE);
                let keyword = match v {
                    "xx-small" => Some(0.6),
                    "x-small" => Some(0.75),
                    "small" => Some(0.89),
                    "medium" => Some(1.0),
                    "large" => Some(1.2),
                    "x-large" => Some(1.5),
                    "xx-large" => Some(2.0),
                    _ => None,
                };
                if let Some(f) = keyword {
                    st.size = Some(base * f);
                } else if let Some(n) = length(v) {
                    st.size = Some(if v.ends_with('%') {
                        base * n / 100.0
                    } else if v.ends_with("em") {
                        base * n
                    } else {
                        n
                    });
                }
            }
            "color" => st.color = parse_color(v).or(st.color),
            "font-weight" => {
                st.weight = match v {
                    "bold" | "bolder" => 700,
                    "normal" | "lighter" => 400,
                    n => n.parse().unwrap_or(st.weight),
                }
            }
            "font-style" => st.italic = v == "italic" || v == "oblique",
            "text-decoration" => {
                st.underline = v.contains("underline");
                st.strike = v.contains("line-through");
            }
            "background-color" => st.highlight = parse_color(v).filter(|c| c[3] != 0),
            "letter-spacing" => st.spacing = length(v).unwrap_or(0.0),
            "font-family" => {
                let first = v
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches(['\'', '"'])
                    .trim();
                if !first.is_empty() && first != "inherit" {
                    st.font = Some(first.to_string());
                }
            }
            _ => {}
        }
    }
    st
}

/// Every value of attribute `name` (Qt sometimes writes `style` twice).
fn attrs<'a>(tag: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = vec![];
    let pat = format!("{name}=\"");
    let mut rest = tag;
    while let Some(i) = rest.find(&pat) {
        let before = rest[..i].chars().last();
        let tail = &rest[i + pat.len()..];
        let Some(end) = tail.find('"') else { break };
        if before.is_none_or(|c| c.is_whitespace()) {
            out.push(&tail[..end]);
        }
        rest = &tail[end + 1..];
    }
    out
}

fn decode_entity(e: &str) -> Option<char> {
    match e {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        _ => {
            let n = e.strip_prefix('#')?;
            let v = match n.strip_prefix('x').or_else(|| n.strip_prefix('X')) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => n.parse().ok()?,
            };
            char::from_u32(v)
        }
    }
}

struct Out {
    text: String,
    runs: Vec<PurRun>,
    paras: Vec<PurPara>,
}

impl Out {
    fn push(&mut self, c: char, st: &Style) {
        self.text.push(c);
        let run = PurRun {
            len: 1,
            size: st.size.unwrap_or(DEFAULT_SIZE),
            color: st.color.unwrap_or([0; 4]),
            bold: st.weight >= 600,
            weight: st.weight,
            italic: st.italic,
            underline: st.underline,
            strike: st.strike,
            font: st.font.clone().unwrap_or_default(),
            highlight: st.highlight,
            spacing: st.spacing,
        };
        match self.runs.last_mut() {
            Some(l)
                if PurRun {
                    len: 1,
                    ..l.clone()
                } == run =>
            {
                l.len += 1
            }
            _ => self.runs.push(run),
        }
    }
}

struct List {
    ordered: bool,
    n: u32,
    indent: f32,
    check: Option<bool>,
    suppress_marker: bool,
}

fn has_html_attr(tag: &str, name: &str) -> bool {
    tag.split(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
        .filter(|tok| !tok.is_empty())
        .any(|tok| {
            let key = tok.split_once('=').map_or(tok, |(k, _)| k);
            key.eq_ignore_ascii_case(name)
        })
}

fn parse_check_state(tag: &str, css: &str) -> Option<bool> {
    for (k, v) in decls(css) {
        if matches!(k.as_str(), "-qt-list-style" | "list-style-type" | "list-style") {
            let lower = v.trim().to_ascii_lowercase();
            match lower.as_str() {
                "check-checked" | "checked" | "checkbox-checked" => return Some(true),
                "check-unchecked" | "unchecked" | "checkbox" | "check" => return Some(false),
                _ => {}
            }
        }
    }
    if let Some(val) = attrs(tag, "aria-checked").first() {
        if val.eq_ignore_ascii_case("true") {
            return Some(true);
        }
        if val.eq_ignore_ascii_case("false") {
            return Some(false);
        }
    }
    if let Some(val) = attrs(tag, "data-qt-marker").first() {
        let lower = val.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "checked" | "check-checked" | "\u{2611}") {
            return Some(true);
        }
        if matches!(lower.as_str(), "unchecked" | "check-unchecked" | "\u{2610}") {
            return Some(false);
        }
    }
    if attrs(tag, "type").iter().any(|v| v.eq_ignore_ascii_case("checkbox")) {
        return Some(has_html_attr(tag, "checked"));
    }
    None
}

fn has_list_style_none(css: &str) -> bool {
    decls(css).any(|(k, v)| {
        matches!(k.as_str(), "list-style-type" | "list-style")
            && v.trim().eq_ignore_ascii_case("none")
    })
}

#[allow(dead_code)]
fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

#[allow(dead_code)]
fn hex_rgba(c: [u8; 4]) -> String {
    if c[3] == 255 {
        format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", c[3], c[0], c[1], c[2])
    }
}

/// Serialize a `PurText` note (runs, paragraphs, and `☐ `/`☑ ` checklist lines) as Qt rich HTML.
pub fn to_html(note: &crate::PurText, k: f64) -> String {
    let k = if k.is_finite() && k > 0.0 { k } else { 1.0 };
    let chars: Vec<char> = note.text.chars().collect();
    let lines: Vec<&str> = note.text.split('\n').collect();
    let mut char_runs: Vec<&PurRun> = Vec::with_capacity(chars.len());
    for r in &note.runs {
        for _ in 0..r.len {
            char_runs.push(r);
        }
    }
    let fallback_run = PurRun {
        len: 0,
        size: note.size,
        color: note.color,
        bold: note.bold,
        weight: if note.bold { 700 } else { 400 },
        ..Default::default()
    };

    let mut body = String::from("<html><head><style>p, li { white-space: pre-wrap; }</style></head><body>");
    let mut offset = 0usize;
    let mut in_checklist = false;

    for (line_idx, line) in lines.iter().enumerate() {
        let line_chars: Vec<char> = line.chars().collect();
        let para = note.paras.get(line_idx).cloned().unwrap_or_default();
        let check = if line.starts_with("\u{2610} ") {
            Some(false)
        } else if line.starts_with("\u{2611} ") {
            Some(true)
        } else {
            None
        };

        if check.is_some() && !in_checklist {
            body.push_str("<ul style=\"-qt-list-indent: 0; list-style-type: none;\">");
            in_checklist = true;
        } else if check.is_none() && in_checklist {
            body.push_str("</ul>");
            in_checklist = false;
        }

        let skip_chars = usize::from(check.is_some()) * 2;
        let align_attr = match para.align {
            1 => " align=\"center\"",
            2 => " align=\"right\"",
            3 => " align=\"justify\"",
            _ => "",
        };
        let mut p_css = String::new();
        if let Some(checked) = check {
            p_css.push_str(if checked {
                "-qt-list-style: check-checked;"
            } else {
                "-qt-list-style: check-unchecked;"
            });
        }
        let top_px = f64::from(para.top) * k;
        let bottom_px = f64::from(para.bottom) * k;
        if top_px.abs() > 0.01 {
            p_css.push_str(&format!(" margin-top:{top_px:.2}px;"));
        }
        if bottom_px.abs() > 0.01 {
            p_css.push_str(&format!(" margin-bottom:{bottom_px:.2}px;"));
        }
        if para.line_height > 0.0 {
            p_css.push_str(&format!(" line-height:{:.0}%;", f64::from(para.line_height) * 100.0));
        }
        let indent_units = if para.indent > 0.0 {
            ((f64::from(para.indent) * k) / f64::from(INDENT)).round() as i32
        } else {
            0
        };
        if indent_units > 0 {
            p_css.push_str(&format!(" -qt-block-indent:{indent_units};"));
        }

        let tag = if check.is_some() { "li" } else { "p" };
        if p_css.is_empty() {
            body.push_str(&format!("<{tag}{align_attr}>"));
        } else {
            body.push_str(&format!("<{tag}{align_attr} style=\"{p_css}\">"));
        }

        let content_end = line_chars.len();
        if skip_chars >= content_end {
            if check.is_none() {
                body.push_str("<br />");
            }
        } else {
            let mut pos = skip_chars;
            while pos < content_end {
                let run = char_runs.get(offset + pos).copied().unwrap_or(&fallback_run);
                let mut end = pos + 1;
                while end < content_end {
                    let next_run = char_runs.get(offset + end).copied().unwrap_or(&fallback_run);
                    if next_run.size == run.size
                        && next_run.color == run.color
                        && next_run.bold == run.bold
                        && next_run.italic == run.italic
                        && next_run.underline == run.underline
                        && next_run.strike == run.strike
                        && next_run.weight == run.weight
                        && next_run.font == run.font
                        && next_run.highlight == run.highlight
                        && next_run.spacing == run.spacing
                    {
                        end += 1;
                    } else {
                        break;
                    }
                }
                let segment: String = line_chars[pos..end].iter().collect();
                let mut r_css = format!(
                    "font-size:{:.2}px; color:{};",
                    (f64::from(run.size.max(1.0)) * k),
                    hex_rgba(run.color),
                );
                if !run.font.is_empty() {
                    r_css.push_str(&format!(" font-family:'{}';", html_escape(&run.font)));
                }
                if run.bold || run.weight >= 600 {
                    r_css.push_str(&format!(" font-weight:{};", run.weight.max(700)));
                }
                if run.italic {
                    r_css.push_str(" font-style:italic;");
                }
                if run.underline || run.strike {
                    let dec = match (run.underline, run.strike) {
                        (true, true) => "underline line-through",
                        (true, false) => "underline",
                        (false, true) => "line-through",
                        _ => unreachable!(),
                    };
                    r_css.push_str(&format!(" text-decoration:{dec};"));
                }
                if let Some(hi) = run.highlight {
                    r_css.push_str(&format!(" background-color:{};", hex_rgba(hi)));
                }
                if run.spacing.abs() > 0.01 {
                    r_css.push_str(&format!(" letter-spacing:{:.2}px;", f64::from(run.spacing) * k));
                }
                body.push_str(&format!("<span style=\"{r_css}\">{}</span>", html_escape(&segment)));
                pos = end;
            }
        }
        body.push_str(&format!("</{tag}>"));
        offset += line_chars.len() + 1;
    }

    if in_checklist {
        body.push_str("</ul>");
    }
    body.push_str("</body></html>");
    body
}

pub fn parse(html: &str) -> Note {
    let root = Style {
        size: None,
        color: None,
        weight: 400,
        italic: false,
        underline: false,
        strike: false,
        font: None,
        highlight: None,
        spacing: 0.0,
    };
    if !html.contains('<') {
        let mut o = Out {
            text: String::new(),
            runs: vec![],
            paras: vec![],
        };
        for c in html.chars() {
            o.push(c, &root);
        }
        let lines = o.text.split('\n').count();
        let mut n = finish(o, lines);
        n.size = None;
        n.color = None;
        return n;
    }
    let body = html.find("<body").map_or(html, |i| &html[i..]);
    // (tag name, style) for every open element
    let mut stack: Vec<(String, Style)> = vec![(String::new(), root)];
    let mut o = Out {
        text: String::new(),
        runs: vec![],
        paras: vec![],
    };
    let mut lists: Vec<List> = vec![];
    let mut in_block = 0usize;
    let mut started = false;
    let mut empty_para = false;
    let mut rest = body;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('<') {
            let end = r.find('>').unwrap_or(r.len());
            let tag = &r[..end];
            rest = r.get(end + 1..).unwrap_or("");
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            let block = matches!(
                name.as_str(),
                "p" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "div" | "pre"
            );
            if tag.starts_with('/') {
                // pop to the matching element (tolerates unclosed inline tags)
                if let Some(i) = stack.iter().rposition(|(n, _)| *n == name)
                    && i > 0
                {
                    stack.truncate(i);
                }
                if block {
                    in_block = in_block.saturating_sub(1);
                }
                if name == "ul" || name == "ol" {
                    lists.pop();
                }
                continue;
            }
            if name == "br" {
                if in_block > 0 && !empty_para {
                    let st = stack.last().map(|s| s.1.clone()).expect("root");
                    o.push('\n', &st);
                    // a line break continues the paragraph: no margins in between
                    let mut next = o.paras.last().cloned().unwrap_or_default();
                    if let Some(prev) = o.paras.last_mut() {
                        prev.bottom = 0.0;
                    }
                    next.top = 0.0;
                    o.paras.push(next);
                }
                continue;
            }
            if name == "input"
                && attrs(tag, "type")
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case("checkbox"))
            {
                if in_block > 0 {
                    let cur_line = o.text.rsplit('\n').next().unwrap_or("");
                    if !cur_line.starts_with("\u{2610} ") && !cur_line.starts_with("\u{2611} ") {
                        let st = stack.last().map(|s| s.1.clone()).expect("root");
                        let marker = if has_html_attr(tag, "checked") {
                            "\u{2611} "
                        } else {
                            "\u{2610} "
                        };
                        for c in marker.chars() {
                            o.push(c, &st);
                        }
                    }
                }
                continue;
            }
            if tag.ends_with('/') || matches!(name.as_str(), "img" | "meta" | "hr" | "link") {
                continue;
            }
            if name == "head" || name == "style" || name == "title" {
                // skip to the close tag
                let close = format!("</{name}>");
                rest = rest.find(&close).map_or("", |i| &rest[i + close.len()..]);
                continue;
            }
            let cur = stack.last().map(|s| s.1.clone()).expect("root");
            let mut st = cur;
            match name.as_str() {
                "b" | "strong" => st.weight = 700,
                "i" | "em" => st.italic = true,
                "u" => st.underline = true,
                "s" | "strike" | "del" => st.strike = true,
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    st.weight = 700;
                    let f = [2.0, 1.5, 1.2, 1.0, 0.89, 0.75]
                        [name.as_bytes()[1] as usize - b'1' as usize];
                    st.size = Some(st.size.unwrap_or(DEFAULT_SIZE) * f);
                }
                _ => {}
            }
            if name == "font"
                && let Some(c) = attrs(tag, "color").first().and_then(|c| parse_color(c))
            {
                st.color = Some(c);
            }
            let css: String = attrs(tag, "style").join(";");
            st = apply_css(st, &css);
            if name == "ul" || name == "ol" {
                let level = decls(&css)
                    .find(|(k, _)| k == "-qt-list-indent")
                    .and_then(|(_, v)| num(v))
                    .unwrap_or(lists.len() as f32 + 1.0);
                lists.push(List {
                    ordered: name == "ol",
                    n: 0,
                    indent: level * INDENT,
                    check: parse_check_state(tag, &css),
                    suppress_marker: has_list_style_none(&css),
                });
            }
            if block {
                if started {
                    o.push('\n', &st);
                }
                started = true;
                in_block += 1;
                let mut para = PurPara::default();
                let mut indent = 0.0;
                for (k, v) in decls(&css) {
                    match k.as_str() {
                        "margin-top" => para.top = length(v).unwrap_or(0.0),
                        "margin-bottom" => para.bottom = length(v).unwrap_or(0.0),
                        "margin-left" => indent += length(v).unwrap_or(0.0),
                        "-qt-block-indent" => indent += num(v).unwrap_or(0.0) * INDENT,
                        "line-height" if v.ends_with('%') => {
                            para.line_height = num(v).unwrap_or(100.0) / 100.0
                        }
                        "text-align" => para.align = align_of(v),
                        _ => {}
                    }
                }
                if let Some(a) = attrs(tag, "align").first() {
                    para.align = align_of(a);
                }
                empty_para = css.contains("-qt-paragraph-type:empty");
                if name == "li"
                    && let Some(l) = lists.last_mut()
                {
                    l.n += 1;
                    indent += l.indent;
                    if let Some(checked) = parse_check_state(tag, &css).or(l.check) {
                        let marker = if checked { "\u{2611} " } else { "\u{2610} " };
                        for c in marker.chars() {
                            o.push(c, &st);
                        }
                    } else if !l.suppress_marker && !has_list_style_none(&css) {
                        let marker = if l.ordered {
                            format!("{}. ", l.n)
                        } else {
                            "\u{2022} ".to_string()
                        };
                        for c in marker.chars() {
                            o.push(c, &st);
                        }
                    }
                } else if let Some(checked) = parse_check_state(tag, &css) {
                    let marker = if checked { "\u{2611} " } else { "\u{2610} " };
                    for c in marker.chars() {
                        o.push(c, &st);
                    }
                }
                para.indent = indent;
                o.paras.push(para);
            }
            stack.push((name, st));
            continue;
        }
        let end = rest.find('<').unwrap_or(rest.len());
        let run = &rest[..end];
        rest = &rest[end..];
        if in_block == 0 && run.trim().is_empty() {
            continue;
        }
        if in_block == 0 && !started {
            started = true;
            o.paras.push(PurPara::default());
        }
        let st = stack.last().map(|s| s.1.clone()).expect("root");
        let mut chars = run.char_indices();
        while let Some((i, ch)) = chars.next() {
            let ch = if ch == '&' {
                let tail = &run[i + 1..];
                match tail
                    .find(';')
                    .filter(|&j| j <= 8)
                    .and_then(|j| decode_entity(&tail[..j]).map(|c| (c, j)))
                {
                    Some((c, j)) => {
                        for _ in 0..=j {
                            chars.next();
                        }
                        c
                    }
                    None => '&',
                }
            } else {
                ch
            };
            match ch {
                '\u{a0}' => o.push(' ', &st),
                '\u{2028}' => o.push('\n', &st),
                '\r' => {}
                c => o.push(c, &st),
            }
        }
    }
    let lines = o.text.split('\n').count();
    finish(o, lines)
}

fn align_of(v: &str) -> u8 {
    match v.trim().to_ascii_lowercase().as_str() {
        "center" => 1,
        "right" => 2,
        "justify" => 3,
        _ => 0,
    }
}

/// Keep user whitespace and empty final paragraphs; markup-only whitespace
/// outside blocks was already discarded by the parser. Pick dominant style.
fn finish(mut o: Out, lines: usize) -> Note {
    o.paras
        .resize(lines.max(1), o.paras.last().cloned().unwrap_or_default());
    // dominant style: most non-space characters
    let mut best: Option<(usize, &PurRun)> = None;
    let mut pos = 0usize;
    let chars: Vec<char> = o.text.chars().collect();
    let mut weights: Vec<(usize, &PurRun)> = vec![];
    for r in &o.runs {
        let n = chars[pos..pos + r.len as usize]
            .iter()
            .filter(|c| !c.is_whitespace())
            .count();
        pos += r.len as usize;
        match weights.iter_mut().find(|(_, s)| {
            PurRun {
                len: 0,
                ..(*s).clone()
            } == PurRun {
                len: 0,
                ..r.clone()
            }
        }) {
            Some(w) => w.0 += n,
            None => weights.push((n, r)),
        }
    }
    for w in weights {
        if best.is_none_or(|b| w.0 > b.0) {
            best = Some(w);
        }
    }
    let (size, color, bold) = best.map_or((None, None, false), |(_, r)| {
        (Some(r.size), (r.color[3] != 0).then_some(r.color), r.bold)
    });
    Note {
        text: o.text,
        runs: o.runs,
        paras: o.paras,
        size,
        color,
        bold,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dominant_style_and_text() {
        let h = r#"<html><head><style>p { x }</style></head><body style=" font-size:44px;"><p style="margin:0"><span style="font-size:150px; color:#FFFFFF; letter-spacing:12px;">CURSE &amp; MAIDEN</span></p><p>a<br />b</p></body></html>"#;
        let n = parse(h);
        assert_eq!(n.text, "CURSE & MAIDEN\na\nb");
        assert_eq!(n.size, Some(150.0));
        assert_eq!(n.color, Some([255, 255, 255, 255]));
        assert_eq!(n.runs[0].spacing, 12.0);
        assert_eq!(n.paras.len(), 3);
        assert_eq!(parse_color("#d8232323"), Some([0x23, 0x23, 0x23, 0xd8]));
    }

    #[test]
    fn line_through_is_strikethrough() {
        let n = parse(
            "<html><body><p><span style=\" text-decoration: underline line-through;\">ab</span>cd</p></body></html>",
        );
        assert!(n.runs[0].strike && n.runs[0].underline && n.runs[0].len == 2);
        assert!(!n.runs[1].strike);
    }

    #[test]
    fn qt_blocks_runs_and_lists() {
        // PureRef 2 output: newlines between blocks are markup, li has two style attrs
        let h = "<html><head><style>p, li { white-space: pre-wrap; }</style></head><body style=\" font-family:'Open Sans'; font-size:22px; font-weight:400; font-style:normal;\">\n\
<p align=\"center\" style=\" margin-top:12px; margin-bottom:6px;\"><span style=\" font-weight:700; text-decoration: underline; color:#9873ff;\">Ti\u{ea}u \u{111}\u{1ec1}</span> plain <span style=\" font-style:italic; background-color:#ffff00;\">it</span></p>\n\
<p style=\"-qt-paragraph-type:empty; margin-top:0px;\"><br /></p>\n\
<ul style=\"-qt-list-indent: 1;\">\n<li style=\" font-size:21px;\" style=\" margin-top:12px; line-height:180%;\"><span style=\" font-family:'Montserrat','sans-serif';\">One</span></li></ul></body></html>";
        let n = parse(h);
        assert_eq!(n.text, "Ti\u{ea}u \u{111}\u{1ec1} plain it\n\n\u{2022} One");
        assert_eq!(n.paras.len(), 3);
        assert_eq!(
            (n.paras[0].align, n.paras[0].top, n.paras[0].bottom),
            (1, 12.0, 6.0)
        );
        assert_eq!(
            (n.paras[2].indent, n.paras[2].top, n.paras[2].line_height),
            (40.0, 12.0, 1.8)
        );
        let r0 = &n.runs[0];
        assert!(
            r0.bold
                && r0.underline
                && r0.len == 7
                && r0.color == [0x98, 0x73, 0xff, 255]
                && r0.size == 22.0
        );
        let it = n.runs.iter().find(|r| r.italic).unwrap();
        assert_eq!((it.len, it.highlight), (2, Some([255, 255, 0, 255])));
        let last = n.runs.last().unwrap();
        assert_eq!((last.font.as_str(), last.size), ("Montserrat", 21.0));
        assert_eq!(
            n.runs.iter().map(|r| r.len).sum::<u32>() as usize,
            n.text.chars().count()
        );
    }

    #[test]
    fn qt_checklists_and_roundtrip() {
        let h = "<html><body><ul style=\"-qt-list-indent: 1;\">\
<li style=\"-qt-list-style: check-unchecked;\">Unchecked</li>\
<li style=\"-qt-list-style: check-checked;\">Checked</li>\
</ul></body></html>";
        let parsed = parse(h);
        assert_eq!(parsed.text, "\u{2610} Unchecked\n\u{2611} Checked");

        let checkbox_html = "<html><body><ul style=\"list-style-type: none;\">\
<li><input type=\"checkbox\" />Todo</li>\
<li><input type=\"checkbox\" checked />Done</li>\
</ul></body></html>";
        let cb = parse(checkbox_html);
        assert_eq!(cb.text, "\u{2610} Todo\n\u{2611} Done");

        let note = crate::PurText {
            text: "\u{2610} First\n\u{2611} Second\nNormal".into(),
            size: 16.,
            color: [32, 41, 54, 255],
            runs: vec![PurRun {
                len: "\u{2610} First\n\u{2611} Second\nNormal".chars().count() as u32,
                size: 16.,
                color: [32, 41, 54, 255],
                font: "Open Sans".into(),
                weight: 400,
                ..Default::default()
            }],
            paras: vec![
                PurPara { align: 0, top: 4., bottom: 6., indent: 0., line_height: 1.5 },
                PurPara { align: 0, top: 4., bottom: 6., indent: 40., line_height: 1.5 },
                PurPara { align: 1, top: 0., bottom: 8., indent: 0., line_height: 1.2 },
            ],
            ..Default::default()
        };
        let encoded = to_html(&note, 1.0);
        let decoded = parse(&encoded);
        assert_eq!(decoded.text, note.text);
        assert_eq!(decoded.paras[0].line_height, 1.5);
        assert_eq!(decoded.paras[1].indent, 40.0);
        assert_eq!(decoded.paras[2].align, 1);
    }
}
