//! MiRef's text core: fonts, shaping, line layout and glyph coverage, in Rust on every platform.
//!
//! Every number comes from the font file. Ascent, descent and line gap are the font's own line
//! metrics, advances and kerning come from shaping, and glyphs are its unhinted outlines.
pub mod atlas;
pub mod emoji;
pub mod field;
mod fonts;
mod layout;
pub mod quads;
mod raster;
mod shape;

pub use fonts::{Face, add_font, covering, face, font_epoch, installed_families};
pub use layout::{Block, Laid, Line, Para, Piece, Span, layout, wrap};
pub use raster::{Mask, RasterRun, RgbaRun, darken, raster, raster_run, raster_run_with_ppem};
pub use shape::{char_positions, measure};

/// How a piece of text is set. `size` and `spacing` are in layout pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub family: String,
    pub size: f64,
    pub weight: u16,
    pub italic: bool,
    pub spacing: f64,
}

/// A font's line measurements at one size, in layout pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineMetrics {
    pub ascent: f64,
    pub descent: f64,
    pub gap: f64,
}

impl LineMetrics {
    pub fn height(self) -> f64 { self.ascent + self.descent + self.gap }
}

pub fn line_metrics(style: &Style) -> LineMetrics {
    let face = fonts::face(style);
    let em = style.size / f64::from(face.font.metrics().units_per_em);
    let Some(line) = face.font.metrics().h_line() else {
        return LineMetrics { ascent: style.size, descent: 0., gap: 0. };
    };
    LineMetrics {
        ascent: f64::from(line.ascender.to_f32()) * em,
        descent: -f64::from(line.descender.to_f32()) * em,
        gap: f64::from(line.line_gap.to_f32()) * em,
    }
}

/// Horizontal lean of upright strokes per unit of height (`tan` of the italic angle, leaning right) for
/// the face `style` selects: 0 when upright; the font's own `post` italic angle for a real italic face;
/// [`field::FAKE_SLANT`] (12 degrees) for a synthesised oblique or a face that records no angle.
pub fn italic_slant(style: &Style) -> f64 {
    if !style.italic {
        return 0.;
    }
    let fake = f64::from(field::FAKE_SLANT);
    let face = fonts::face(style);
    if face.fake_italic {
        return fake;
    }
    face.font
        .style_metrics()
        .italic_angle
        .map(|a| -a.to_f64())
        .filter(|deg| *deg > 0.5)
        .map_or(fake, |deg| deg.to_radians().tan())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_sans(size: f64) -> Style {
        Style { family: "Open Sans".into(), size, weight: 400, italic: false, spacing: 0. }
    }

    #[test]
    fn italic_slant_is_zero_upright_and_twelve_degrees_for_synthetic_oblique() {
        let mut s = open_sans(20.);
        assert_eq!(italic_slant(&s), 0.);
        s.italic = true;
        assert!((italic_slant(&s).atan().to_degrees() - 12.).abs() < 0.1);
    }

    #[test]
    fn line_metrics_are_the_font_values() {
        // Open Sans: 2048 units per em, hhea 2189 / -600 / 0.
        let m = line_metrics(&open_sans(2048.));
        assert_eq!((m.ascent, m.descent, m.gap), (2189., 600., 0.));
    }

    #[test]
    fn lines_may_end_after_a_slash() {
        let s = open_sans(20.);
        let width = measure("aaaa/", &s) + 1.;
        assert_eq!(wrap("aaaa/bbbb", &s, width), ["aaaa/", "bbbb"]);
    }

    #[test]
    fn glyphs_become_coverage() {
        let mask = raster("H", &open_sans(40.), 1., [-100., -100., 100., 100.]).expect("a mask");
        assert!(mask.alpha.iter().any(|v| *v == 255));
        assert_eq!(mask.alpha.len(), (mask.width * mask.height) as usize);
    }

    #[test]
    fn a_run_outside_the_clip_vertically_has_no_mask() {
        let s = open_sans(40.);
        for clip in [[-100., 500., 100., 700.], [-100., -700., 100., -500.]] {
            assert!(raster("H", &s, 1., clip).is_none());
            assert!(raster_run("H", &s, 1., clip, [0; 3]).is_none());
        }
    }

    #[test]
    fn darkening_grows_with_size_then_stops() {
        assert!(darken(10.) < darken(20.));
        assert_eq!(darken(25.), darken(200.));
        assert!(darken(200.) <= 0.35);
    }

    #[test]
    fn layout_lines_track_char_boundaries_across_wraps_and_blank_lines() {
        let base = open_sans(18.);
        let text = "Hello world\n\nTiếng Việt 日本語 🎨\n";
        let spans = [Span { style: base.clone(), len: text.chars().count() as u32 }];
        let laid = layout(&Block {
            text,
            spans: &spans,
            base: &base,
            paras: &[],
            padding: [12., 12.],
            size: Some([140., 10.]),
            center_y: false,
        });
        assert_eq!(laid.total_chars, text.chars().count());
        assert!(laid.lines.len() >= 4, "expected wrapped + blank + trailing lines, got {}", laid.lines.len());
        for line in &laid.lines {
            assert_eq!(line.char_x.len(), line.end - line.start + 1);
            assert_eq!(line.spans.len(), line.end - line.start);
            for w in line.char_x.windows(2) {
                assert!(w[1] >= w[0], "char_x must be monotonic: {:?}", line.char_x);
            }
        }
        // Trailing newline creates an empty final line at total_chars.
        let last = laid.lines.last().unwrap();
        assert_eq!((last.start, last.end, last.hard_break), (laid.total_chars, laid.total_chars, true));
    }

    #[test]
    fn char_positions_match_measure_at_end() {
        let s = open_sans(20.);
        for sample in ["", "Hello", "Tiếng Việt", "日本語", "Art 🎨 board"] {
            let pos = char_positions(sample, &s);
            assert_eq!(pos.len(), sample.chars().count() + 1);
            assert_eq!(pos[0], 0.);
            assert!((pos[sample.chars().count()] - measure(sample, &s)).abs() < 1e-6);
            for w in pos.windows(2) {
                assert!(w[1] >= w[0]);
            }
        }
    }

    #[test]
    fn center_y_and_auto_size_horizontal_alignment_center_lines() {
        let base = open_sans(18.);
        let text = "hi\nhello world";
        let spans = [Span { style: base.clone(), len: text.chars().count() as u32 }];
        let paras = [Para { align: 1, ..Default::default() }];
        let auto = layout(&Block {
            text,
            spans: &spans,
            base: &base,
            paras: &paras,
            padding: [16., 16.],
            size: None,
            center_y: true,
        });
        assert_eq!(auto.lines.len(), 2);
        let left_margin_0 = auto.lines[0].x;
        let right_margin_0 = auto.width - (auto.lines[0].x + auto.lines[0].width);
        assert!((left_margin_0 - right_margin_0).abs() < 1e-6, "short line horizontally centred: {left_margin_0} vs {right_margin_0}");
        assert!((auto.lines[1].x - 16.).abs() < 1e-6, "widest line hugs padding");

        let fixed = layout(&Block {
            text: "hi",
            spans: &spans[..1],
            base: &base,
            paras: &paras,
            padding: [16., 16.],
            size: Some([200., 160.]),
            center_y: true,
        });
        assert_eq!(fixed.height, 160.);
        let top = fixed.lines[0].y;
        let bottom = fixed.height - (fixed.lines[0].y + fixed.lines[0].height);
        assert!((top - bottom).abs() < 1e-6, "fixed box centres line vertically: {top} vs {bottom}");
    }
}

