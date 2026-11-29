//! Rich formatting of text notes (PureRef-style): character spans and
//! paragraph styles on top of the plain `ItemKind::Text` fields.
//!
//! Lengths and ranges count `char`s of the note text. Paragraphs are the
//! `'\n'`-separated lines of that text.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

/// Style of a run of characters. Sizes are world units, like `Text.size`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Span {
    pub len: u32,
    pub size: f32,
    pub color: [u8; 4],
    pub bold: bool,
    /// CSS weight (100–900); 0 = from `bold` (700 / 400)
    pub weight: u16,
    pub italic: bool,
    pub underline: bool,
    /// strikethrough (line through the glyphs); absent in older docs
    pub strike: bool,
    /// font family; empty = the default (Open Sans / Noto Sans)
    pub font: String,
    /// text highlight (background behind the glyphs)
    pub highlight: Option<[u8; 4]>,
    /// extra letter spacing, world units
    pub spacing: f32,
}
impl Default for Span {
    fn default() -> Self {
        Self {
            len: 0,
            size: 32.0,
            color: [255; 4],
            bold: false,
            weight: 0,
            italic: false,
            underline: false,
            strike: false,
            font: String::new(),
            highlight: None,
            spacing: 0.0,
        }
    }
}
impl Span {
    /// Same look (ignores `len`).
    pub fn same_style(&self, o: &Span) -> bool {
        Span {
            len: 0,
            ..self.clone()
        } == Span {
            len: 0,
            ..o.clone()
        }
    }
}

/// Paragraph layout. Spacing is world units, `line_height` a factor of the
/// font's natural line height (0 = natural).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Para {
    pub align: Align,
    pub top: f32,
    pub bottom: f32,
    pub line_height: f32,
    pub indent: f32,
}

/// Extra formatting of a text note. All-default = a plain MiRef text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextFmt {
    /// whole-note styles used when `spans` is empty
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub font: String,
    pub highlight: Option<[u8; 4]>,
    pub align: Align,
    /// inner margin between the box and the text, world units
    pub padding: f32,
    /// inner top/bottom margin; 0 = same as `padding`
    pub pad_y: f32,
    /// PureRef note box style, independent of paragraph line spacing.
    pub compact: bool,
    /// character runs covering the whole text; empty = one run from the item fields
    pub spans: Vec<Span>,
    /// one per paragraph; missing entries use `Para { align, .. }`
    pub paras: Vec<Para>,
}

impl TextFmt {
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }

    /// Runs covering exactly `text` (fills from the item-level style when
    /// `spans` is empty or does not add up).
    pub fn spans_for(&self, text: &str, size: f32, color: [u8; 4], bold: bool) -> Vec<Span> {
        let n = text.chars().count() as u32;
        let base = Span {
            len: n,
            size,
            color,
            bold,
            weight: 0,
            italic: self.italic,
            underline: self.underline,
            strike: self.strike,
            font: self.font.clone(),
            highlight: self.highlight,
            spacing: 0.0,
        };
        if self.spans.is_empty() {
            return vec![base];
        }
        let mut out: Vec<Span> = self.spans.iter().filter(|s| s.len > 0).cloned().collect();
        let total: u32 = out.iter().map(|s| s.len).sum();
        if total < n {
            let mut tail = out.last().cloned().unwrap_or(base);
            tail.len = n - total;
            out.push(tail);
        } else if total > n {
            let mut extra = total - n;
            while extra > 0 {
                let Some(last) = out.last_mut() else { break };
                let cut = last.len.min(extra);
                last.len -= cut;
                extra -= cut;
                if last.len == 0 {
                    out.pop();
                }
            }
        }
        out
    }

    pub fn para(&self, i: usize) -> Para {
        self.paras.get(i).cloned().unwrap_or(Para {
            align: self.align,
            ..Default::default()
        })
    }

    /// Keep spans/paragraphs in step with a plain-text edit `old` → `new`:
    /// inserted characters take the style of the character before them.
    pub fn retext(&mut self, old: &str, new: &str) {
        let (a, b): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
        let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let max_suf = a.len().min(b.len()) - pre;
        let suf = a
            .iter()
            .rev()
            .zip(b.iter().rev())
            .take(max_suf)
            .take_while(|(x, y)| x == y)
            .count();
        let (del, ins) = (a.len() - pre - suf, b.len() - pre - suf);
        if !self.spans.is_empty() {
            let mut spans = std::mem::take(&mut self.spans);
            // delete [pre, pre+del)
            let mut pos = 0u32;
            for s in &mut spans {
                let (s0, s1) = (pos, pos + s.len);
                pos = s1;
                let (d0, d1) = (pre as u32, (pre + del) as u32);
                let overlap = s1.min(d1).saturating_sub(s0.max(d0));
                s.len -= overlap;
            }
            // insert at pre: grow the span holding the char before it (or the first)
            if ins > 0 {
                let at = pre as u32;
                let mut pos = 0u32;
                let mut target = None;
                for (i, s) in spans.iter().enumerate() {
                    if s.len > 0 && (at == 0 || (pos < at && at <= pos + s.len)) {
                        target = Some(i);
                        break;
                    }
                    pos += s.len;
                }
                match target
                    .or_else(|| spans.iter().rposition(|s| s.len > 0))
                    .or((!spans.is_empty()).then_some(0))
                {
                    Some(i) => spans[i].len += ins as u32,
                    None => spans.push(Span {
                        len: ins as u32,
                        ..Default::default()
                    }),
                }
            }
            spans.retain(|s| s.len > 0);
            self.spans = merge(spans);
        }
        if !self.paras.is_empty() {
            // paragraphs follow the line breaks: drop removed ones, copy for new ones
            let line =
                |chars: &[char], upto: usize| chars[..upto].iter().filter(|&&c| c == '\n').count();
            let first = line(&a, pre);
            let removed = a[pre..pre + del].iter().filter(|&&c| c == '\n').count();
            let added = b[pre..pre + ins].iter().filter(|&&c| c == '\n').count();
            if first < self.paras.len() {
                let end = (first + 1 + removed).min(self.paras.len());
                self.paras.drain(first + 1..end);
                let copy = self.paras[first].clone();
                for _ in 0..added {
                    self.paras.insert(first + 1, copy.clone());
                }
            }
        }
    }

    /// Restyle chars `[start, end)` (whole text when `start == end`), with the
    /// item-level fallback used to materialise spans.
    pub fn restyle(
        &mut self,
        text: &str,
        size: f32,
        color: [u8; 4],
        bold: bool,
        range: (usize, usize),
        f: impl Fn(&mut Span),
    ) {
        let n = text.chars().count();
        let (start, end) = if range.0 < range.1 {
            (range.0.min(n), range.1.min(n))
        } else {
            (0, n)
        };
        let mut out = vec![];
        let mut pos = 0usize;
        for s in self.spans_for(text, size, color, bold) {
            let (s0, s1) = (pos, pos + s.len as usize);
            pos = s1;
            for (a, b, hit) in [
                (s0, start.clamp(s0, s1), false),
                (start.clamp(s0, s1), end.clamp(s0, s1), true),
                (end.clamp(s0, s1), s1, false),
            ] {
                if b > a {
                    let mut piece = Span {
                        len: (b - a) as u32,
                        ..s.clone()
                    };
                    if hit {
                        f(&mut piece);
                    }
                    out.push(piece);
                }
            }
        }
        self.spans = merge(out);
    }

    /// Style at char `i` (for toolbar state).
    pub fn span_at(&self, text: &str, size: f32, color: [u8; 4], bold: bool, i: usize) -> Span {
        let spans = self.spans_for(text, size, color, bold);
        let mut pos = 0usize;
        for s in &spans {
            pos += s.len as usize;
            if i < pos {
                return s.clone();
            }
        }
        spans.last().cloned().unwrap_or_default()
    }
}

fn merge(spans: Vec<Span>) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for s in spans {
        match out.last_mut() {
            Some(l) if l.same_style(&s) => l.len += s.len,
            _ => out.push(s),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sp(len: u32, bold: bool) -> Span {
        Span {
            len,
            bold,
            ..Default::default()
        }
    }

    #[test]
    fn retext_keeps_runs_aligned() {
        // "ab" bold + "cd" plain
        let mut f = TextFmt {
            spans: vec![sp(2, true), sp(2, false)],
            ..Default::default()
        };
        f.retext("abcd", "abXYcd"); // insert after the bold run: takes its style
        assert_eq!(f.spans, vec![sp(4, true), sp(2, false)]);
        f.retext("abXYcd", "aYcd"); // delete "bX"
        assert_eq!(f.spans, vec![sp(2, true), sp(2, false)]);
        f.retext("aYcd", "Qd"); // replace across both runs
        assert_eq!(f.spans.iter().map(|s| s.len).sum::<u32>(), 2);
        f.retext("Qd", ""); // empty text
        assert!(f.spans.is_empty());
    }

    #[test]
    fn retext_tracks_paragraphs() {
        let p = |top: f32| Para {
            top,
            ..Default::default()
        };
        let mut f = TextFmt {
            paras: vec![p(1.0), p(2.0), p(3.0)],
            ..Default::default()
        };
        f.retext("a\nb\nc", "a\nbx\nyy\nc"); // a break typed in para 1 copies it
        assert_eq!(f.paras, vec![p(1.0), p(2.0), p(2.0), p(3.0)]);
        f.retext("a\nbx\nyy\nc", "a\nc"); // remove two line breaks
        assert_eq!(f.paras.len(), 2);
    }

    #[test]
    fn old_docs_without_strike_still_load() {
        let old = r#"{"italic":true,"spans":[{"len":3,"size":20.0,"color":[1,2,3,255],"bold":false,"weight":0,"italic":false,"underline":true,"font":"","highlight":null,"spacing":0.0}]}"#;
        let f: TextFmt = serde_json::from_str(old).unwrap();
        assert!(f.italic && !f.strike && f.spans[0].underline && !f.spans[0].strike);
    }

    #[test]
    fn restyle_splits_and_merges() {
        let mut f = TextFmt::default();
        f.restyle("hello world", 20.0, [255; 4], false, (6, 11), |s| {
            s.italic = true
        });
        assert_eq!(f.spans.len(), 2);
        assert_eq!(
            (
                f.spans[0].len,
                f.spans[0].italic,
                f.spans[1].len,
                f.spans[1].italic
            ),
            (6, false, 5, true)
        );
        // whole text (empty range) → one merged run again
        f.restyle("hello world", 20.0, [255; 4], false, (3, 3), |s| {
            s.italic = false
        });
        assert_eq!(f.spans.len(), 1);
        assert_eq!(f.spans_for("hello world", 1.0, [0; 4], true)[0].size, 20.0);
    }
}
