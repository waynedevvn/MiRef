use ref_text::atlas::{Atlas, BITMAP_PAGE, Lookup, PageKind, Place};
use ref_text::emoji::{BitmapCell, BitmapFormat, BitmapKey};
use ref_text::field::{Cell, GlyphKey, Made, PAGE};
use ref_text::quads::{RunGlyph, quad};
use ref_text::{add_font, face, Style};
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};

/// `add_font` changes a process-wide epoch that resets every atlas, so these tests run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());
fn serial() -> MutexGuard<'static, ()> { SERIAL.lock().unwrap_or_else(|e| e.into_inner()) }

fn key(glyph: u32) -> GlyphKey { GlyphKey { face: 1, glyph } }

fn cell(w: u32, h: u32) -> Made {
    Made::Cell(Cell { width: w, height: h, rgba: vec![7; (w * h * 4) as usize], em: 40., left: -0.1, top: -0.8, plain: false })
}

fn place(l: Lookup) -> Place {
    match l { Lookup::Ready(p) => p, other => panic!("not ready: {other:?}") }
}

fn overlap(a: &Place, b: &Place) -> bool {
    a.kind == b.kind && a.page == b.page && a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

#[test]
fn placement_never_overlaps_and_uploads_drain_once() {
    let _guard = serial();
    let mut atlas = Atlas::new(4);
    let places: Vec<Place> = (0..300).map(|g| place(atlas.insert(key(g), cell(30 + g % 7, 38 + g % 5)))).collect();
    for (i, a) in places.iter().enumerate() {
        assert!(u32::from(a.x) + u32::from(a.width) <= PAGE && u32::from(a.y) + u32::from(a.height) <= PAGE);
        for b in &places[i + 1..] { assert!(!overlap(a, b)); }
    }
    assert_eq!(atlas.take_uploads().len(), 300);
    assert!(atlas.take_uploads().is_empty());
    assert_eq!(atlas.lookup(key(5)), Lookup::Ready(places[5]));
    assert_eq!(atlas.lookup(key(999)), Lookup::Missing);
}

#[test]
fn empty_glyphs_use_no_space_and_are_remembered() {
    let _guard = serial();
    let mut atlas = Atlas::new(1);
    assert_eq!(atlas.insert(key(1), Made::Empty), Lookup::Empty);
    assert_eq!(atlas.lookup(key(1)), Lookup::Empty);
    assert_eq!((atlas.pages(), atlas.stats().glyphs), (0, 0));
}

#[test]
fn eviction_is_lru_spares_live_and_keeps_the_epoch() {
    let _guard = serial();
    // One page of 640 x 640 cells holds one cell (the page is 1024 wide): 1 cell per page.
    let mut atlas = Atlas::new(2);
    let big = || cell(600, 600);
    let first = place(atlas.insert(key(1), big()));
    let second = place(atlas.insert(key(2), big()));
    assert_ne!(first.page, second.page);
    atlas.take_uploads();
    let epoch = atlas.epoch();
    atlas.lookup(key(1)); // key 2 is now the least recently used
    let third = place(atlas.insert(key(3), big()));
    assert_eq!(atlas.lookup(key(2)), Lookup::Missing);
    assert_eq!(third.page, second.page);
    assert_eq!((atlas.pages(), atlas.stats().evicted, atlas.epoch()), (2, 1, epoch));
    // Live glyphs are never evicted: with both live, a page is added past the cap.
    atlas.set_live(HashSet::from([key(1), key(3)]));
    let fourth = place(atlas.insert(key(4), big()));
    assert_eq!(atlas.pages(), 3);
    assert_eq!(fourth.page, 2);
    assert!(matches!(atlas.lookup(key(1)), Lookup::Ready(_)) && matches!(atlas.lookup(key(3)), Lookup::Ready(_)));
}

#[test]
fn reset_and_font_changes_empty_the_atlas() {
    let _guard = serial();
    let mut atlas = Atlas::new(2);
    atlas.insert(key(1), cell(30, 30));
    let epoch = atlas.epoch();
    atlas.reset();
    assert_ne!(atlas.epoch(), epoch);
    assert_eq!((atlas.lookup(key(1)), atlas.pages(), atlas.take_uploads().len()), (Lookup::Missing, 0, 0));
    atlas.insert(key(1), cell(30, 30));
    let epoch = atlas.epoch();
    add_font(include_bytes!("../fonts/OpenSans-Light.ttf").to_vec());
    assert_eq!(atlas.lookup(key(1)), Lookup::Missing);
    assert_ne!(atlas.epoch(), epoch);
}

#[test]
fn font_change_shows_in_epoch_keeps_live_and_resets_once() {
    let _guard = serial();
    let mut atlas = Atlas::new(2);
    atlas.insert(key(1), cell(30, 30));
    let epoch = atlas.epoch();
    add_font(include_bytes!("../fonts/OpenSans-Light.ttf").to_vec());
    let seen = atlas.epoch();
    assert_ne!(seen, epoch);
    atlas.set_live(HashSet::from([key(2)]));
    assert_eq!(atlas.lookup(key(1)), Lookup::Missing);
    assert_eq!(atlas.epoch(), seen);
    // The live set survived the reset: key 2 is spared when the cap forces eviction.
    atlas.insert(key(2), cell(600, 600));
    atlas.insert(key(3), cell(600, 600));
    atlas.insert(key(4), cell(600, 600));
    assert!(matches!(atlas.lookup(key(2)), Lookup::Ready(_)));
    // add_font then an explicit reset: epoch strictly passes the value seen in between, no second reset.
    add_font(include_bytes!("../fonts/OpenSans-Light.ttf").to_vec());
    let seen = atlas.epoch();
    atlas.reset();
    assert!(atlas.epoch() > seen);
    let after = atlas.epoch();
    atlas.lookup(key(1));
    assert_eq!(atlas.epoch(), after);
}

fn glyph(x: f32, y: f32, bold: bool, slant: f32) -> RunGlyph {
    let style = Style { family: "Open Sans".into(), size: 20., weight: 400, italic: false, spacing: 0. };
    let f = face(&style);
    RunGlyph { key: key(1), face: f, x, y, bold, slant }
}

#[test]
fn quads_shear_around_the_glyph_origin_and_flag_bold() {
    let p = Place { kind: PageKind::Field, page: 0, x: 10, y: 20, width: 40, height: 80, em: 40., left: 0.1, top: -0.9, right: 1.1, bottom: 1.1 };
    let upright = quad(&glyph(3., -2., false, 0.), &p, 10., [100., 50.]);
    // x0 = 1, x1 = 11, y0 = -9, y1 = 11 relative to the glyph origin (103, 48); order TL, TR, BL, BL, TR, BR.
    let corner = |x: f32, y: f32, u: f32, v: f32, em: f32, slant: f32| (103. + x - y * slant, 48. + y, u, v, em);
    let got = |q: &[ref_text::quads::GlyphVertex; 6]| q.map(|v| (v.x, v.y, v.u, v.v, v.em));
    let expect = |slant: f32, em: f32| {
        let (tl, tr) = (corner(1., -9., 10., 20., em, slant), corner(11., -9., 50., 20., em, slant));
        let (bl, br) = (corner(1., 11., 10., 100., em, slant), corner(11., 11., 50., 100., em, slant));
        [tl, tr, bl, bl, tr, br]
    };
    assert_eq!(got(&upright), expect(0., 40.));
    let slanted = quad(&glyph(3., -2., true, 0.25), &p, 10., [100., 50.]);
    assert_eq!(got(&slanted), expect(0.25, -40.));
}

fn bitmap_key(glyph: u32, strike: u32) -> BitmapKey {
    BitmapKey { glyph: key(glyph), format: BitmapFormat::Sbix, strike }
}

fn bitmap_cell(key: BitmapKey) -> Option<BitmapCell> {
    Some(BitmapCell {
        strike: key.strike,
        ppem: 16,
        width: 256,
        height: 256,
        rgba: vec![128; 256 * 256 * 4],
        bounds: [-1., -0.5, 1., 0.5],
    })
}

#[test]
fn bitmap_pages_are_lazy_and_have_independent_indices_and_uploads() {
    let _guard = serial();
    let mut atlas = Atlas::with_bitmap_pages(1, 1);
    let field = place(atlas.insert(key(1), cell(30, 30)));
    let bitmap = bitmap_key(1, 0);
    let failed = bitmap_key(1, 1);
    assert_eq!(atlas.insert_bitmap(failed, None), Lookup::Empty);
    assert_eq!(atlas.lookup_bitmap(failed), Lookup::Empty);
    assert_eq!(atlas.stats().bitmap_pages, 0);
    let color = place(atlas.insert_bitmap(bitmap, bitmap_cell(bitmap)));

    assert_eq!((field.kind, color.kind, field.page, color.page), (PageKind::Field, PageKind::Bitmap, 0, 0));
    assert_eq!(color.kind.size(), BITMAP_PAGE);
    assert_eq!((atlas.pages(), atlas.stats().bitmap_pages, atlas.stats().glyphs), (2, 1, 2));
    assert_eq!(atlas.lookup(key(1)), Lookup::Ready(field));
    let uploads = atlas.take_uploads();
    let [field_upload, color_upload] = uploads.as_slice() else { panic!("expected two uploads") };
    assert_eq!(field_upload.kind, PageKind::Field);
    assert_eq!((color_upload.kind, color_upload.page, color_upload.x, color_upload.y), (color.kind, color.page, color.x, color.y));
    assert_eq!((color_upload.width, color_upload.height), (color.width, color.height));
    assert_eq!(color_upload.rgba, bitmap_cell(bitmap).unwrap().rgba);
    assert!(atlas.take_uploads().is_empty());
}

#[test]
fn bitmap_eviction_uses_non_live_lru() {
    let _guard = serial();
    let mut atlas = Atlas::with_bitmap_pages(1, 1);
    let keys = [1, 2, 3, 4, 5].map(|g| bitmap_key(g, 0));
    let [live, touched, lru, recent, incoming] = keys;
    let placements: Vec<_> = keys[..4].iter().map(|&k| place(atlas.insert_bitmap(k, bitmap_cell(k)))).collect();
    atlas.set_live_bitmaps(HashSet::from([live]));
    assert_eq!(atlas.lookup_bitmap(touched), Lookup::Ready(placements[1]));
    let epoch = atlas.epoch();
    assert_eq!(atlas.insert_bitmap(incoming, bitmap_cell(incoming)), Lookup::Ready(placements[2]));
    assert_eq!(atlas.lookup_bitmap(lru), Lookup::Missing);
    assert_eq!(atlas.lookup_bitmap(live), Lookup::Ready(placements[0]));
    assert_eq!(atlas.lookup_bitmap(recent), Lookup::Ready(placements[3]));
    assert_eq!((atlas.stats().bitmap_pages, atlas.stats().evicted, atlas.epoch()), (1, 1, epoch));
}

#[test]
fn live_bitmaps_overflow_the_budget_without_moving() {
    let _guard = serial();
    let mut atlas = Atlas::with_bitmap_pages(1, 1);
    let keys = [1, 2, 3, 4, 5].map(|g| bitmap_key(g, 0));
    atlas.set_live_bitmaps(HashSet::from(keys));
    let placements = keys.map(|k| place(atlas.insert_bitmap(k, bitmap_cell(k))));
    assert_eq!(placements.map(|p| p.page), [0, 0, 0, 0, 1]);
    assert_eq!((atlas.stats().bitmap_pages, atlas.stats().evicted), (2, 0));
    for (key, place) in keys.into_iter().zip(placements) {
        assert_eq!(atlas.lookup_bitmap(key), Lookup::Ready(place));
    }
}

#[test]
fn superseded_strike_is_released_only_after_retained_draws_switch() {
    let _guard = serial();
    let mut atlas = Atlas::with_bitmap_pages(1, 1);
    let (old, new) = (bitmap_key(1, 0), bitmap_key(1, 1));
    let previous = place(atlas.insert_bitmap(old, bitmap_cell(old)));
    atlas.set_live_bitmaps(HashSet::from([old]));
    atlas.protect_bitmap(new);
    let replacement = place(atlas.insert_bitmap(new, bitmap_cell(new)));
    assert!(!overlap(&previous, &replacement));
    assert_eq!(atlas.lookup_bitmap(old), Lookup::Ready(previous));
    let epoch = atlas.epoch();

    atlas.set_live_bitmaps(HashSet::from([new]));
    assert_eq!(atlas.lookup_bitmap(old), Lookup::Missing);
    assert_eq!(atlas.lookup_bitmap(new), Lookup::Ready(replacement));
    let other = bitmap_key(2, 0);
    assert_eq!(atlas.insert_bitmap(other, bitmap_cell(other)), Lookup::Ready(previous));
    assert_eq!(atlas.epoch(), epoch);
}

#[test]
fn font_reset_discards_bitmap_uploads_and_placements() {
    let _guard = serial();
    let mut atlas = Atlas::new(1);
    let bitmap = bitmap_key(1, 0);
    atlas.insert_bitmap(bitmap, bitmap_cell(bitmap));
    atlas.insert(key(1), cell(30, 30));
    let epoch = atlas.epoch();
    add_font(include_bytes!("../fonts/OpenSans-Light.ttf").to_vec());
    assert!(atlas.take_uploads().is_empty());
    assert_eq!(atlas.lookup_bitmap(bitmap), Lookup::Missing);
    assert_eq!(atlas.lookup(key(1)), Lookup::Missing);
    assert_eq!((atlas.pages(), atlas.epoch()), (0, epoch + 1));
}
