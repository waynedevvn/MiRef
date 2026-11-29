//! Turns text into positioned glyphs with the font's own shaping rules.
use crate::fonts::{self, Face};
use crate::Style;
use harfrust::{Buffer, BufferFlags, GlyphId, ShapeOptions, ShaperFont, shape};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// One glyph. Positions are in ems, so one shaped line serves every size.
pub struct Glyph {
    pub face: Arc<Face>,
    pub id: GlyphId,
    pub x: f64,
    pub y: f64,
    /// Characters before this glyph, for letter spacing.
    pub before: u32,
}

pub struct Shaped {
    pub glyphs: Vec<Glyph>,
    pub width: f64,
    pub clusters: u32,
    /// Cumulative x-position in ems at each Unicode char boundary (`0..=clusters`).
    pub char_x: Vec<f64>,
}

impl Shaped {
    pub fn width_at(&self, style: &Style) -> f64 {
        self.width * style.size + f64::from(self.clusters.saturating_sub(1)) * style.spacing
    }

    /// Layout-pixel x-position for every Unicode char boundary `0..=clusters` in this run.
    pub fn positions_at(&self, style: &Style) -> Vec<f64> {
        let n = self.clusters as usize;
        if n == 0 {
            return vec![0.];
        }
        let mut out = Vec::with_capacity(n + 1);
        for (k, &em_x) in self.char_x.iter().enumerate() {
            let spacing = if k == n {
                f64::from(self.clusters.saturating_sub(1)) * style.spacing
            } else {
                (k as f64) * style.spacing
            };
            let mut x = em_x * style.size + spacing;
            if let Some(&prev) = out.last()
                && x < prev
            {
                x = prev;
            }
            out.push(x);
        }
        out
    }
}

type Key = (String, String, u16, bool, u64);
const CACHE_LIMIT: usize = 16_384;

fn cache() -> &'static Mutex<HashMap<Key, Arc<Shaped>>> {
    static CACHE: OnceLock<Mutex<HashMap<Key, Arc<Shaped>>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub(crate) fn clear_cache() {
    cache().lock().expect("the shaping cache is usable").clear();
}

/// Marks, joiners and spaces stay with the text around them instead of forcing a font change.
fn follows(ch: char) -> bool {
    ch.is_whitespace() || ch.is_control() || matches!(ch as u32,
        0x300..=0x36f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x200b..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f | 0xe0020..=0xe007f)
}

fn has(face: &Face, ch: char) -> bool { face.font.charmap().map_unicode(ch).is_some() }

const TEXT_SELECTOR: char = '\u{fe0e}';
const EMOJI_SELECTOR: char = '\u{fe0f}';
const JOINER: char = '\u{200d}';
const KEYCAP: char = '\u{20e3}';

// Unicode 16.0 Emoji_Presentation from UTS #51. The ranges distinguish default-text
// symbols (such as a bare heart) from default-emoji scalars (such as a watch).
fn emoji_presentation(ch: char) -> bool {
    matches!(ch as u32,
        0x231a..=0x231b | 0x23e9..=0x23ec | 0x23f0 | 0x23f3 | 0x25fd..=0x25fe
        | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267f | 0x2693 | 0x26a1 | 0x26aa..=0x26ab
        | 0x26bd..=0x26be | 0x26c4..=0x26c5 | 0x26ce | 0x26d4 | 0x26ea | 0x26f2..=0x26f3
        | 0x26f5 | 0x26fa | 0x26fd | 0x2705 | 0x270a..=0x270b | 0x2728 | 0x274c | 0x274e
        | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27b0 | 0x27bf | 0x2b1b..=0x2b1c
        | 0x2b50 | 0x2b55 | 0x1f004 | 0x1f0cf | 0x1f18e | 0x1f191..=0x1f19a
        | 0x1f1e6..=0x1f1ff | 0x1f201 | 0x1f21a | 0x1f22f | 0x1f232..=0x1f236
        | 0x1f238..=0x1f23a | 0x1f250..=0x1f251 | 0x1f300..=0x1f320 | 0x1f32d..=0x1f335
        | 0x1f337..=0x1f37c | 0x1f37e..=0x1f393 | 0x1f3a0..=0x1f3ca | 0x1f3cf..=0x1f3d3
        | 0x1f3e0..=0x1f3f0 | 0x1f3f4 | 0x1f3f8..=0x1f43e | 0x1f440 | 0x1f442..=0x1f4fc
        | 0x1f4ff..=0x1f53d | 0x1f54b..=0x1f54e | 0x1f550..=0x1f567 | 0x1f57a
        | 0x1f595..=0x1f596 | 0x1f5a4 | 0x1f5fb..=0x1f64f | 0x1f680..=0x1f6c5 | 0x1f6cc
        | 0x1f6d0..=0x1f6d2 | 0x1f6d5..=0x1f6d7 | 0x1f6dc..=0x1f6df | 0x1f6eb..=0x1f6ec
        | 0x1f6f4..=0x1f6fc | 0x1f7e0..=0x1f7eb | 0x1f7f0 | 0x1f90c..=0x1f93a
        | 0x1f93c..=0x1f945 | 0x1f947..=0x1f9ff | 0x1fa70..=0x1fa7c | 0x1fa80..=0x1fa89
        | 0x1fa8f..=0x1fac6 | 0x1face..=0x1fadc | 0x1fadf..=0x1fae9 | 0x1faf0..=0x1faf8)
}

fn regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1f1e6..=0x1f1ff)
}

fn component_end(text: &str, base: char) -> usize {
    let mut end = base.len_utf8();
    if text[end..].starts_with(EMOJI_SELECTOR) {
        end += EMOJI_SELECTOR.len_utf8();
    }
    end + text[end..]
        .chars()
        .take_while(|&ch| matches!(ch as u32, 0x1f3fb..=0x1f3ff | 0xe0020..=0xe007f))
        .take(16)
        .map(char::len_utf8)
        .sum::<usize>()
}

fn colour_face(text: &str, ch: char) -> Option<(Arc<Face>, usize)> {
    let rest = &text[ch.len_utf8()..];
    let default_emoji = emoji_presentation(ch);
    let next = rest.chars().next();
    let explicit = next == Some(EMOJI_SELECTOR);
    if !default_emoji
        && !matches!(next, Some(EMOJI_SELECTOR | JOINER | KEYCAP | '\u{1f3fb}'..='\u{1f3ff}'))
    {
        return None;
    }
    let mut first_end = component_end(text, ch);
    if let Some(next) = text[first_end..].chars().next()
        && (next == KEYCAP && matches!(ch, '#' | '*' | '0'..='9')
            || regional_indicator(ch) && regional_indicator(next))
    {
        first_end += next.len_utf8();
    }
    let mut end = first_end;
    // Bound lookahead on malformed runs of joiners. Standard emoji use fewer components.
    for _ in 0..16 {
        let Some(joined) = text[end..].strip_prefix(JOINER) else { break };
        let Some(next) = joined.chars().next() else { break };
        if follows(next) || joined[next.len_utf8()..].starts_with(TEXT_SELECTOR) {
            break;
        }
        end += JOINER.len_utf8() + component_end(joined, next);
    }
    let choose = |end| {
        fonts::emoji_face(ch, |face| {
            let mut buffer = Buffer::new();
            buffer.push_str(&text[..end]);
            buffer.set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES);
            buffer.guess_segment_properties();
            let shaper = ShaperFont::new(&face.font);
            if shape(&shaper, &mut buffer, ShapeOptions::new()).is_err() {
                return false;
            }
            let [glyph] = buffer.glyph_infos() else { return false };
            crate::emoji::has_bitmap(face, GlyphId::new(glyph.glyph_id))
        }).map(|face| (face, end))
    };
    if end > first_end && let Some(joined) = choose(end) {
        return Some(joined);
    }
    if explicit || first_end > ch.len_utf8() || default_emoji {
        choose(first_end)
    } else {
        None
    }
}

fn text_presentation_face(ch: char, style: &Style, main: &Arc<Face>) -> Arc<Face> {
    let main_is_bitmap = fonts::bitmap_face(main);
    if !main_is_bitmap && has(main, ch) {
        return main.clone();
    }
    fonts::covering_text(ch, style).unwrap_or_else(|| {
        if main_is_bitmap {
            fonts::face(&Style { family: String::new(), ..style.clone() })
        } else {
            main.clone()
        }
    })
}

/// Chooses a face for an emoji sequence before considering scalar fallback.
fn segments<'a>(text: &'a str, style: &Style, main: &Arc<Face>) -> Vec<(Arc<Face>, &'a str)> {
    let mut out: Vec<(Arc<Face>, &str)> = Vec::new();
    let mut start = 0;
    let mut current = main.clone();
    let mut consumed = 0;
    for (at, ch) in text.char_indices() {
        if at < consumed || follows(ch) {
            continue;
        }
        let rest = &text[at + ch.len_utf8()..];
        let next = if rest.starts_with(TEXT_SELECTOR) {
            text_presentation_face(ch, style, main)
        } else if let Some((face, bytes)) = colour_face(&text[at..], ch) {
            consumed = at + bytes;
            face
        } else if has(&current, ch) && (Arc::ptr_eq(&current, main) || !has(main, ch)) {
            continue;
        } else if has(main, ch) {
            main.clone()
        } else {
            fonts::covering(ch, style).unwrap_or_else(|| main.clone())
        };
        if Arc::ptr_eq(&next, &current) { continue; }
        if at > start { out.push((current, &text[start..at])); }
        (start, current) = (at, next);
    }
    if start < text.len() { out.push((current, &text[start..])); }
    out
}

pub fn shaped(text: &str, style: &Style) -> Arc<Shaped> {
    let epoch = fonts::font_epoch();
    let key = (text.to_owned(), style.family.clone(), style.weight, style.italic, epoch);
    if let Some(found) = cache().lock().expect("the shaping cache is usable").get(&key) { return found.clone(); }
    let main = fonts::face(style);
    let total_chars = text.chars().count();
    let mut char_x = vec![0.; total_chars + 1];
    let (mut glyphs, mut pen, mut offset) = (Vec::new(), 0., 0u32);
    for (face, part) in segments(text, style, &main) {
        let seg_len = part.chars().count();
        let seg_start = pen;
        let mut cluster_adv = vec![0.; seg_len];
        let mut cluster_hit = vec![false; seg_len];
        let mut buffer = Buffer::new();
        buffer.push_str(part);
        // Selectors/joiners that survive shaping must not emit a drawable fallback glyph.
        if fonts::bitmap_face(&face) { buffer.set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES); }
        buffer.guess_segment_properties();
        let shaper = ShaperFont::new(&face.font);
        if shape(&shaper, &mut buffer, ShapeOptions::new()).is_ok() {
            let em = 1. / f64::from(face.font.metrics().units_per_em);
            for (info, place) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
                let local = part.get(..info.cluster as usize).map_or(0, |s| s.chars().count());
                let before = offset + local as u32;
                let adv = f64::from(place.x_advance) * em;
                if local < seg_len {
                    cluster_hit[local] = true;
                    cluster_adv[local] += adv;
                }
                glyphs.push(Glyph {
                    face: face.clone(),
                    id: GlyphId::new(info.glyph_id),
                    x: pen + f64::from(place.x_offset) * em,
                    y: f64::from(place.y_offset) * em,
                    before,
                });
                pen += adv;
            }
        }
        let mut cursor = seg_start;
        let mut i = 0;
        while i < seg_len {
            let mut j = i + 1;
            while j < seg_len && !cluster_hit[j] {
                j += 1;
            }
            let adv: f64 = cluster_adv[i..j].iter().sum();
            let count = (j - i) as f64;
            for k in 0..(j - i) {
                char_x[offset as usize + i + k] = cursor + adv * (k as f64) / count;
            }
            cursor += adv;
            i = j;
        }
        offset += seg_len as u32;
    }
    char_x[offset as usize] = pen;
    let line = Arc::new(Shaped { glyphs, width: pen, clusters: offset, char_x });
    let mut shapes = cache().lock().expect("the shaping cache is usable");
    if fonts::font_epoch() == epoch {
        if shapes.len() >= CACHE_LIMIT { shapes.clear(); }
        shapes.insert(key, line.clone());
    }
    line
}

/// Width of a single run of text in layout pixels.
pub fn measure(text: &str, style: &Style) -> f64 { shaped(text, style).width_at(style) }

/// Layout-pixel x-position for every Unicode char boundary `0..=text.chars().count()`.
pub fn char_positions(text: &str, style: &Style) -> Vec<f64> { shaped(text, style).positions_at(style) }
