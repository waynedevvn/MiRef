//! Run geometry for the glyph path: which glyphs a run has, where they sit, and the quad of each.
use crate::atlas::{PageKind, Place};
use crate::field::{FAKE_SLANT, GlyphKey};
use crate::fonts::Face;
use crate::shape::shaped;
use crate::Style;
use std::sync::Arc;

/// One shaped glyph. `x` and `y` are layout pixels from the run origin to the glyph origin, y down.
#[derive(Clone)]
pub struct RunGlyph {
    pub key: GlyphKey,
    pub face: Arc<Face>,
    pub x: f32,
    pub y: f32,
    pub bold: bool,
    pub slant: f32,
}

/// `u`, `v` are page texels. For fields, `em` is texels per em and negative for fake bold.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphVertex {
    pub x: f32,
    pub y: f32,
    pub u: f32,
    pub v: f32,
    pub em: f32,
}

pub fn run_glyphs(text: &str, style: &Style) -> Vec<RunGlyph> {
    let line = shaped(text, style);
    line.glyphs
        .iter()
        .map(|g| RunGlyph {
            key: GlyphKey { face: g.face.id, glyph: g.id.to_u32() },
            face: g.face.clone(),
            x: (g.x * style.size + f64::from(g.before) * style.spacing) as f32,
            y: (-g.y * style.size) as f32,
            bold: g.face.fake_bold,
            slant: if g.face.fake_italic { FAKE_SLANT } else { 0. },
        })
        .collect()
}

/// Two triangles, order TL, TR, BL, BL, TR, BR, in the text node's local units.
pub fn quad(glyph: &RunGlyph, place: &Place, size: f32, origin: [f32; 2]) -> [GlyphVertex; 6] {
    let (x0, x1) = (place.left * size, place.right * size);
    let (y0, y1) = (place.top * size, place.bottom * size);
    let (u0, v0) = (f32::from(place.x), f32::from(place.y));
    let (u1, v1) = (u0 + f32::from(place.width), v0 + f32::from(place.height));
    let field = place.kind == PageKind::Field;
    let em = if field && glyph.bold { -place.em } else { place.em };
    let slant = if field { glyph.slant } else { 0. };
    let (ox, oy) = (origin[0] + glyph.x, origin[1] + glyph.y);
    let v = |x: f32, y: f32, u: f32, vv: f32| GlyphVertex { x: ox + x - y * slant, y: oy + y, u, v: vv, em };
    let (tl, tr) = (v(x0, y0, u0, v0), v(x1, y0, u1, v0));
    let (bl, br) = (v(x0, y1, u0, v1), v(x1, y1, u1, v1));
    [tl, tr, bl, bl, tr, br]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(spacing: f64, weight: u16, italic: bool) -> Style {
        Style { family: "Open Sans".into(), size: 24., weight, italic, spacing }
    }

    /// The run position `raster.rs` computes for a shaped glyph, with the shear it applies in its sink.
    fn raster_position(g: &crate::shape::Glyph, style: &Style) -> (f32, f32, f32) {
        let x = g.x * style.size + f64::from(g.before) * style.spacing;
        (x as f32, (-g.y * style.size) as f32, if g.face.fake_italic { FAKE_SLANT } else { 0. })
    }

    #[test]
    fn positions_match_the_raster_formula_with_spacing_bold_and_slant() {
        let text = "Tie\u{302}\u{301}ng Vie\u{323}\u{302}t \u{1ea5}A\u{301}";
        for (weight, italic) in [(400, false), (400, true), (700, false), (700, true)] {
            let (plain, spaced) = (style(0., weight, italic), style(1.5, weight, italic));
            let line = shaped(text, &spaced);
            let run = run_glyphs(text, &spaced);
            let flat = run_glyphs(text, &plain);
            assert_eq!(run.len(), line.glyphs.len());
            for ((r, g), f) in run.iter().zip(&line.glyphs).zip(&flat) {
                let (x, y, slant) = raster_position(g, &spaced);
                assert_eq!((r.x, r.y, r.slant, r.bold), (x, y, slant, g.face.fake_bold));
                assert_eq!(r.key.glyph, g.id.to_u32());
                assert_eq!(r.x - f.x, f64::from(g.before) as f32 * 1.5);
            }
            assert!(run.iter().any(|r| r.x != flat[0].x) && run.iter().any(|r| r.slant != 0.) == italic);
        }
    }

    #[test]
    fn marks_with_a_vertical_offset_shear_with_the_raster_rule() {
        // A mark lifted by glyph.y: the quad corner moves with the raster's own `x - y * slant` shear.
        let st = style(0., 400, true);
        let base = run_glyphs("a", &st).remove(0);
        let g = RunGlyph { x: 7.5, y: -4.25, slant: FAKE_SLANT, ..base };
        let p = Place { kind: PageKind::Field, page: 0, x: 3, y: 4, width: 20, height: 30, em: 20., left: 0.05, top: -0.7, right: 1.05, bottom: 0.8 };
        let q = quad(&g, &p, 24., [10., 100.]);
        let (y0, y1) = (p.top * 24., (p.top + 30. / 20.) * 24.);
        let (x0, x1) = (p.left * 24., (p.left + 20. / 20.) * 24.);
        let at = |x: f32, y: f32| (10. + g.x + x - y * FAKE_SLANT, 100. + g.y + y);
        for (v, (x, y)) in q.iter().zip([(x0, y0), (x1, y0), (x0, y1), (x0, y1), (x1, y0), (x1, y1)]) {
            let (ex, ey) = at(x, y);
            assert!((v.x - ex).abs() < 1e-4 && (v.y - ey).abs() < 1e-4, "{v:?} vs {ex},{ey}");
        }
    }
}
