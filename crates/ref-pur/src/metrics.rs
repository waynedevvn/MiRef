//! Approximate text measurement for PureRef notes (Open Sans, Qt rich text),
//! calibrated against PureRef 2.1 renders at 100px: lowercase 0.52em,
//! uppercase 0.62em, bold adds ~7%, digits 0.55em, space 0.26em,
//! line height 1.36em. Vietnamese and other Latin-ext fall in the catch-all.
//!
//! Note padding comes from `items_notes.style`: 0 = comfortable, 1 = compact.
//! The reference implementation estimates (18,16) / (6,4). Controlled PureRef 2.1.3 wrapping
//! thresholds instead establish (16,16) / (4,4). Character widths remain
//! estimates: the app uses actual
//! font layout to anchor the note at its stored center on import.
//! Notes whose `background_color` column is empty render with
//! PureRef's default dark note background (measured off renders).

/// Qt's default line height for Open Sans (ascent 1.068em + descent 0.293em).
pub const LINE_HEIGHT: f64 = 1.36;
/// (x, y) padding per side, in note-local units.
pub const PAD_COMFORTABLE: (f64, f64) = (16.0, 16.0);
pub const PAD_COMPACT: (f64, f64) = (4.0, 4.0);
/// PureRef's default note background when `background_color` is empty.
pub const DEFAULT_BG: [u8; 4] = [18, 18, 18, 255];
/// Text colour of a note whose file names none, measured from PureRef's own rendering.
pub const DEFAULT_TEXT: [u8; 4] = [224, 224, 224, 255];

const NARROW: &str = "ijlI.,:;'|!`";
const SEMI: &str = "frt()[]{}-/\\\"";
const WIDE: &str = "mwMW@%";

fn char_em(ch: char, bold: bool) -> f64 {
    let w = if ch == ' ' {
        0.26
    } else if NARROW.contains(ch) {
        0.25
    } else if SEMI.contains(ch) {
        0.34
    } else if WIDE.contains(ch) {
        if ch.is_lowercase() { 0.82 } else { 0.88 }
    } else if ch.is_ascii_digit() {
        0.55
    } else if ch.is_uppercase() {
        0.62
    } else if ch.is_lowercase() {
        0.52
    } else if (ch as u32) > 0x2E80 {
        // CJK and similar full-width glyphs
        1.0
    } else {
        0.55
    };
    w * if bold { 1.07 } else { 1.0 }
}

/// Width of one line at `size` px (no wrapping).
pub fn text_width(text: &str, size: f64, bold: bool) -> f64 {
    text.chars().map(|c| char_em(c, bold)).sum::<f64>() * size
}

/// Natural (auto-size) note box: widest explicit line + padding each side,
/// line count x 1.36em + padding. Matches PureRef's auto-sized notes.
pub fn estimate_box(text: &str, size: f64, bold: bool, pad_x: f64, pad_y: f64) -> (f64, f64) {
    let mut w = 0.0f64;
    let mut lines = 0usize;
    for line in text.split('\n') {
        lines += 1;
        w = w.max(text_width(line, size, bold));
    }
    (
        w + 2.0 * pad_x,
        (lines.max(1) as f64) * size * LINE_HEIGHT + 2.0 * pad_y,
    )
}
