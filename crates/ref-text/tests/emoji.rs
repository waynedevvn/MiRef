use ref_text::{
    Face, Style, add_font, char_positions, covering,
    emoji::{BitmapCell, cbdt, sbix},
    face, measure,
    quads::run_glyphs,
};
use std::sync::Once;

fn fixture() -> std::sync::Arc<Face> {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| add_font(include_bytes!("fixtures/emoji/sbix.ttc").to_vec()));
    face(&style("MiRef Sbix Fixture"))
}

fn style(family: &str) -> Style {
    Style {
        family: family.into(),
        size: 16.0,
        weight: 400,
        italic: false,
        spacing: 0.0,
    }
}

fn pixels(cell: &BitmapCell) -> Vec<[u8; 4]> {
    cell.rgba
        .chunks_exact(4)
        .map(|p| p.try_into().unwrap())
        .collect()
}

const CLEAR: [u8; 4] = [0; 4];
const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 100, 5, 128];
const BLUE: [u8; 4] = [5, 15, 255, 255];
const SMALL: [[u8; 4]; 16] = [
    CLEAR, CLEAR, CLEAR, CLEAR, CLEAR, RED, GREEN, CLEAR, CLEAR, CLEAR, BLUE, CLEAR, CLEAR, CLEAR,
    CLEAR, CLEAR,
];

#[test]
fn shapes_and_decodes_the_second_face_with_exact_pixels_and_baseline_bounds() {
    let fixture = fixture();
    let fixture_style = style("MiRef Sbix Fixture");
    let text = "\u{e000}";
    let glyphs = run_glyphs(text, &fixture_style);
    assert_eq!(glyphs.len(), 1);
    let glyph = &glyphs[0];
    assert_eq!(
        (glyph.face.id, glyph.key.glyph, glyph.x, glyph.y),
        (fixture.id, 1, 0.0, 0.0)
    );
    assert_eq!(measure(text, &fixture_style), 12.0);
    assert!(sbix(&face(&style("MiRef Sbix Dummy")), 1, 16.0).is_none());

    let cell = sbix(&glyph.face, glyph.key.glyph, 16.0).unwrap();
    assert_eq!((cell.width, cell.height), (4, 4));
    assert_eq!(pixels(&cell), SMALL);
    assert_eq!(cell.bounds, [-2.0 / 16.0, 1.0 / 16.0, 0.0, 3.0 / 16.0]);
}

#[test]
fn picks_nearest_decodable_strike_with_larger_tie() {
    let fixture = fixture();
    let small = sbix(&fixture, 1, 23.75).unwrap();
    assert_eq!((small.strike, small.ppem), (0, 16));
    let large = sbix(&fixture, 1, 24.0).unwrap();
    assert_eq!((large.strike, large.ppem), (1, 32));
    assert_eq!(&pixels(&large)[6..9], &[[10, 20, 30, 255]; 3]);
    assert_eq!(sbix(&fixture, 1, 512.0).unwrap().strike, 1);
    assert_eq!(
        sbix(&fixture, 9, 16.0).unwrap().strike,
        1,
        "nearest PNG is truncated"
    );
}

#[test]
fn duplicate_reuses_pixels_with_its_own_bearings() {
    let cell = sbix(&fixture(), 2, 32.0).unwrap();
    assert_eq!(
        (cell.strike, cell.ppem),
        (0, 16),
        "nearest strike lacks this glyph"
    );
    assert_eq!(
        cell.bounds,
        [1.0 / 16.0, -4.0 / 16.0, 3.0 / 16.0, -2.0 / 16.0]
    );
    assert_eq!(pixels(&cell), SMALL);
}

#[test]
fn flip_mirrors_rows_and_a_second_flip_restores_them() {
    let fixture = fixture();
    let cell = sbix(&fixture, 3, 16.0).unwrap();
    assert_eq!(cell.bounds, [-1.0 / 16.0, -2.0 / 16.0, 1.0 / 16.0, 0.0]);
    assert_eq!(
        pixels(&cell),
        [
            CLEAR, CLEAR, CLEAR, CLEAR, CLEAR, GREEN, RED, CLEAR, CLEAR, BLUE, CLEAR, CLEAR, CLEAR,
            CLEAR, CLEAR, CLEAR,
        ]
    );
    assert_eq!(pixels(&sbix(&fixture, 10, 16.0).unwrap()), SMALL);
}

#[test]
fn rejects_reference_cycles() {
    assert!(sbix(&fixture(), 4, 16.0).is_none());
}

#[test]
fn rejects_truncated_png() {
    assert!(sbix(&fixture(), 6, 16.0).is_none());
}

#[test]
fn rejects_oversized_png() {
    assert!(sbix(&fixture(), 7, 16.0).is_none());
}

#[test]
fn downsamples_proportionally_and_preserves_layout_bounds() {
    let cell = sbix(&fixture(), 8, 16.0).unwrap();
    assert_eq!((cell.width, cell.height), (256, 129));
    assert_eq!(
        cell.bounds,
        [2.0 / 16.0, -249.0 / 16.0, 510.0 / 16.0, 5.0 / 16.0]
    );
    assert_eq!(&cell.rgba[4 * 257..4 * 258], &[50, 100, 0, 128]);
}

fn cbdt_fixture() -> std::sync::Arc<Face> {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| add_font(include_bytes!("fixtures/emoji/cbdt.ttc").to_vec()));
    face(&style("MiRef CBDT Fixture"))
}

#[test]
fn cbdt_small_png_uses_horizontal_bearings() {
    let cell = cbdt(&cbdt_fixture(), 1, 16.0).unwrap();
    assert_eq!((cell.width, cell.height), (4, 4));
    assert_eq!(pixels(&cell), SMALL);
    assert_eq!(cell.bounds, [-2.0 / 16.0, -3.0 / 16.0, 0.0, -1.0 / 16.0]);
}

#[test]
fn cbdt_big_png_uses_horizontal_metrics_from_the_record() {
    let cell = cbdt(&cbdt_fixture(), 2, 16.0).unwrap();
    assert_eq!(pixels(&cell), SMALL);
    assert_eq!(
        cell.bounds,
        [1.0 / 16.0, 2.0 / 16.0, 3.0 / 16.0, 4.0 / 16.0]
    );
}

#[test]
fn cbdt_format_19_uses_metrics_from_the_locator() {
    let cell = cbdt(&cbdt_fixture(), 3, 32.0).unwrap();
    assert_eq!(pixels(&cell), SMALL);
    assert_eq!(
        cell.bounds,
        [2.0 / 16.0, -5.0 / 16.0, 4.0 / 16.0, -3.0 / 16.0]
    );
}

#[test]
fn cbdt_picks_the_nearest_valid_strike_using_its_axis_scales() {
    let fixture = cbdt_fixture();
    assert_eq!(cbdt(&fixture, 1, 23.75).unwrap().strike, 0);
    let cell = cbdt(&fixture, 1, 24.0).unwrap();
    assert_eq!(
        (cell.strike, cell.ppem, cell.width, cell.height),
        (1, 32, 5, 3)
    );
    assert_eq!(
        cell.bounds,
        [4.0 / 64.0, -6.0 / 32.0, 7.0 / 64.0, -5.0 / 32.0]
    );
    assert_eq!(
        cbdt(&fixture, 2, 32.0).unwrap().strike,
        0,
        "nearest PNG is truncated"
    );
}

#[test]
fn shapes_ordinary_letters_and_default_text_symbols_in_the_requested_face() {
    cbdt_fixture();
    let text_style = style("MiRef CBDT Text");
    let text_face = face(&text_style).id;
    let glyphs = run_glyphs("A❤A", &text_style);
    assert_eq!(glyphs.len(), 3);
    assert!(glyphs.iter().all(|glyph| glyph.face.id == text_face));
}

#[test]
fn vs15_keeps_text_presentation_even_when_the_scalar_defaults_to_emoji() {
    let colour = cbdt_fixture();
    let text_style = style("MiRef CBDT Text");
    assert_eq!(run_glyphs("⌚", &text_style)[0].face.id, colour.id);
    let glyphs = run_glyphs("⌚\u{fe0e}", &text_style);
    assert_eq!(glyphs[0].face.id, face(&text_style).id);
    assert_eq!(measure("⌚\u{fe0e}", &text_style), 12.0);
    assert!(ref_text::raster("⌚\u{fe0e}", &text_style, 1.0, [-64.0, -64.0, 64.0, 64.0]).is_some());
}

#[test]
fn vs16_prefers_bitmap_art_over_a_covered_text_symbol() {
    let colour = cbdt_fixture();
    let text_style = Style {
        weight: 700,
        italic: true,
        ..style("MiRef CBDT Text")
    };
    let glyphs = run_glyphs("❤\u{fe0f}", &text_style);
    assert_eq!(glyphs.len(), 1);
    assert_eq!((glyphs[0].face.id, glyphs[0].key.glyph), (colour.id, 1));
    assert!(!glyphs[0].bold);
    assert_eq!(glyphs[0].slant, 0.0);
}

#[test]
fn supported_zwj_shapes_in_one_face_with_the_ligature_advance_and_cluster() {
    let colour = cbdt_fixture();
    let text_style = style("MiRef CBDT Text");
    let text = "A👩\u{200d}💻A";
    let glyphs = run_glyphs(text, &text_style);
    assert_eq!(glyphs.len(), 3);
    assert_eq!(
        (
            glyphs[1].face.id,
            glyphs[1].key.glyph,
            glyphs[1].x,
            glyphs[1].y
        ),
        (colour.id, 6, 12.0, 0.0)
    );
    assert_eq!(glyphs[2].x, 28.0);
    assert_eq!(measure(text, &text_style), 40.0);
    let positions = char_positions(text, &text_style);
    assert_eq!(positions.len(), 6);
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(positions[4], 28.0);
}

#[test]
fn scalar_uncovered_by_emoji_uses_the_existing_text_fallback() {
    cbdt_fixture();
    let text_style = style("MiRef CBDT Text");
    let ch = '\u{10ffff}';
    let text = ch.to_string();
    let glyphs = run_glyphs(&text, &text_style);
    assert_eq!(glyphs.len(), 1);
    let glyph = &glyphs[0];
    assert!(cbdt(&glyph.face, glyph.key.glyph, 16.0).is_none());
    assert!(sbix(&glyph.face, glyph.key.glyph, 16.0).is_none());
    if let Some(fallback) = covering(ch, &text_style) {
        // Some systems install a Last Resort font for otherwise uncovered scalars.
        assert_eq!(glyph.face.id, fallback.id);
    } else {
        assert_eq!((glyph.face.id, glyph.key.glyph), (face(&text_style).id, 0));
        assert_eq!(measure(&text, &text_style), 12.0);
    }
}

#[test]
fn registered_noto_supplies_a_bitmap_glyph_after_late_load() {
    cbdt_fixture();
    let style = style("Open Sans");
    let bytes = include_bytes!("../../../spikes/gpui-native/assets/fonts/NotoColorEmoji.ttf");
    // This may use an installed face before the web font is registered.
    let before = run_glyphs("😀", &style)[0].face.id;
    add_font(bytes.to_vec());
    let glyph = run_glyphs("😀", &style).remove(0);
    assert_ne!(before, glyph.face.id);
    let harfrust::font::Source::Blob(harfrust::font::Blob::Shared(data)) = glyph.face.font.source()
    else {
        panic!("a registered font should share its source buffer");
    };
    assert_eq!(data.as_ref().as_ref().len(), bytes.len());
    let cell = cbdt(&glyph.face, glyph.key.glyph, 48.0).expect("pinned Noto strike");
    assert_eq!(cell.ppem, 109);
    assert!(cell.rgba.chunks_exact(4).any(|pixel| pixel[3] != 0));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "local Apple Color Emoji smoke test"]
fn smoke_test_installed_apple_color_emoji() {
    let glyphs = run_glyphs("😀", &style("Apple Color Emoji"));
    assert_eq!(glyphs.len(), 1);
    let glyph = &glyphs[0];
    let cell = sbix(&glyph.face, glyph.key.glyph, 64.0).expect("Apple Color Emoji sbix glyph");
    assert!(cell.rgba.chunks_exact(4).any(|pixel| pixel[3] != 0));
}

fn rgba_run(text: &str, style: &Style, scale: f64, clip: [f64; 4], rgb: [u8; 3]) -> ref_text::RgbaRun {
    match ref_text::raster_run(text, style, scale, clip, rgb) {
        Some(ref_text::RasterRun::Rgba(run)) => run,
        _ => panic!("expected RGBA"),
    }
}

fn pixel(run: &ref_text::RgbaRun, x: i32, y: i32) -> [u8; 4] {
    let x = u32::try_from(x - run.left).unwrap();
    let y = u32::try_from(y - run.top).unwrap();
    assert!(x < run.width && y < run.height);
    let offset = ((y * run.width + x) * 4) as usize;
    run.rgba[offset..offset + 4].try_into().unwrap()
}

#[test]
fn bitmap_only_raster_preserves_pixel_colours_and_baseline() {
    fixture();
    let style = style("MiRef Sbix Fixture");
    let clip = [-20., -20., 20., 20.];
    let run = rgba_run("\u{e000}", &style, 1., clip, [10, 20, 30]);
    assert!(run.complete);
    assert_eq!((run.left, run.top, run.width, run.height), (-3, 0, 4, 4));
    let pixels: Vec<[u8; 4]> = run.rgba.chunks_exact(4).map(|p| p.try_into().unwrap()).collect();
    assert_eq!(pixels, SMALL);
}

#[test]
fn mixed_raster_layers_follow_glyph_paint_order() {
    cbdt_fixture();
    let mut style = style("MiRef CBDT Text");
    style.spacing = -7.;
    let clip = [-20., -20., 20., 20.];
    let rgb = [40, 60, 80];
    let bitmap_over_text = rgba_run("A❤\u{fe0f}", &style, 1., clip, rgb);
    assert!(bitmap_over_text.complete);
    assert_eq!(pixel(&bitmap_over_text, 2, -3), [40, 60, 80, 255]);
    assert_eq!(pixel(&bitmap_over_text, 3, -3), RED);
    assert_eq!(pixel(&bitmap_over_text, 4, -3), [20, 130, 45, 255]);
    assert_eq!(pixel(&bitmap_over_text, 4, -2), BLUE);

    let text_over_bitmap = rgba_run("❤\u{fe0f}A", &style, 1., clip, rgb);
    assert_eq!(pixel(&text_over_bitmap, -2, -3), [40, 60, 80, 255]);
    assert_eq!(pixel(&text_over_bitmap, -1, -3), [40, 60, 80, 255]);
}

#[test]
fn clipped_raster_keeps_the_bitmap_sampling_origin() {
    fixture();
    let style = style("MiRef Sbix Fixture");
    let run = rgba_run("\u{e000}", &style, 1.25, [-1., 1., 0., 3.], [0; 3]);
    assert!(!run.complete);
    assert_eq!((run.left, run.top, run.width, run.height), (-2, 1, 2, 3));
    // Bilinear sampling at the right edge mixes the green texel with the transparent gutter.
    assert_eq!(pixel(&run, -1, 1), [0, 63, 3, 81]);
    assert_eq!(pixel(&run, -1, 3), [3, 9, 161, 161]);
}

#[test]
fn outline_only_run_matches_the_existing_coverage_mask() {
    cbdt_fixture();
    let mut style = style("MiRef CBDT Text");
    style.italic = true;
    style.weight = 700;
    let clip = [-2., -12., 6., 1.];
    let old = ref_text::raster("A", &style, 1.25, clip).unwrap();
    let Some(ref_text::RasterRun::Mask(new)) = ref_text::raster_run("A", &style, 1.25, clip, [7, 14, 21]) else {
        panic!("expected a coverage mask");
    };
    assert_eq!((new.left, new.top, new.width, new.height, new.complete), (old.left, old.top, old.width, old.height, old.complete));
    assert_eq!(new.alpha, old.alpha);
}

#[test]
fn raster_resolution_does_not_select_the_emoji_strike() {
    fixture();
    let style = style("MiRef Sbix Fixture");
    let raster = |ppem| {
        let (run, range) = ref_text::raster_run_with_ppem(
            "\u{e000}", &style, 2_f64.powf(0.75), [-20., -20., 20., 20.], [0; 3], ppem,
        ).unwrap();
        let ref_text::RasterRun::Rgba(run) = run else { panic!("expected colour artwork"); };
        (run, range)
    };
    let (small, small_range) = raster(23.);
    let (large, large_range) = raster(24.);
    assert_eq!(small_range, [0., 24.]);
    assert_eq!(large_range, [24., f32::INFINITY]);
    assert!(small.left < large.left);
    assert!(small.rgba.chunks_exact(4).any(|pixel| pixel[0] > 128));
    assert!(large.rgba.chunks_exact(4).all(|pixel| pixel[0] <= 10));
}

#[test]
fn bitmap_quad_uses_anisotropic_bearings_and_ignores_fake_styles() {
    use ref_text::atlas::{Atlas, Lookup, PageKind};
    use ref_text::emoji::bitmap_candidates;
    use ref_text::quads::quad;

    cbdt_fixture();
    let mut glyph = run_glyphs("❤", &style("MiRef CBDT Fixture")).remove(0);
    glyph.x = 3.;
    glyph.y = -2.;
    glyph.bold = true;
    glyph.slant = 0.25;

    let candidate = bitmap_candidates(&glyph.face, glyph.key.glyph, 32.).next().unwrap();
    let mut atlas = Atlas::new(1);
    let Lookup::Ready(place) = atlas.insert_bitmap(candidate.key, candidate.decode()) else {
        panic!("expected a bitmap placement");
    };
    assert_eq!(place.kind, PageKind::Bitmap);
    let vertices = quad(&glyph, &place, 32., [100., 50.]);
    // Cell is 5×3, with 64 ppem in x and 32 ppem in y. One gutter texel surrounds the artwork.
    assert_eq!((vertices[0].x, vertices[0].y, vertices[0].em), (104.5, 41., 32.));
    assert_eq!((vertices[5].x, vertices[5].y), (107., 44.));
    assert_eq!((vertices[5].u - vertices[0].u, vertices[5].v - vertices[0].v), (5., 3.));
}
