//! Perceptual duplicate image detection (64-bit dHash), drop warnings, and duplicate selection.
use crate::i18n::tr;
use crate::{Core, Effect};
use ref_editor::Kind;

/// Maximum Hamming distance between two 64-bit dHashes considered visual duplicates.
pub const MAX_HAMMING_DISTANCE: u32 = 4;

/// Compute a 64-bit horizontal difference hash (dHash) from a 9×8 greyscale thumbnail.
///
/// Returns `None` for completely uniform/flat images (no luminance contrast), so distinct
/// solid-colour images never collide while exact copies still match by content blob hash.
pub fn dhash_image(img: &image::DynamicImage) -> Option<u64> {
    let gray = img
        .resize_exact(9, 8, image::imageops::FilterType::Triangle)
        .to_luma8();
    let mut min_luma = u8::MAX;
    let mut max_luma = u8::MIN;
    for p in gray.pixels() {
        let v = p.0[0];
        min_luma = min_luma.min(v);
        max_luma = max_luma.max(v);
    }
    if min_luma == max_luma {
        return None;
    }
    let mut hash = 0u64;
    for y in 0..8u32 {
        for x in 0..8u32 {
            let left = gray.get_pixel(x, y).0[0];
            let right = gray.get_pixel(x + 1, y).0[0];
            if left > right {
                hash |= 1u64 << (y * 8 + x);
            }
        }
    }
    Some(hash)
}

thread_local! {
    static DHASH_DECODE_COUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Number of times [`dhash_from_bytes`] decoded an image on the current thread.
///
/// Used by tests to verify that priming the dHash cache via [`crate::Core::prime_dhash`]
/// skips full-image decoding on the main thread.
pub fn dhash_decode_count() -> u64 {
    DHASH_DECODE_COUNT.with(std::cell::Cell::get)
}

/// Decode encoded image bytes and compute their 64-bit perceptual dHash.
pub fn dhash_from_bytes(bytes: &[u8]) -> Option<u64> {
    DHASH_DECODE_COUNT.with(|c| c.set(c.get().wrapping_add(1)));
    let img = image::load_from_memory(bytes).ok()?;
    dhash_image(&img)
}

/// Hamming distance between two 64-bit perceptual hashes (`0..=64`).
pub const fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Whether two 64-bit dHashes are visually near-duplicates (`hamming_distance <= MAX_HAMMING_DISTANCE`).
pub const fn is_near_duplicate(a: u64, b: u64) -> bool {
    hamming_distance(a, b) <= MAX_HAMMING_DISTANCE
}

/// Look up or lazily compute and cache the perceptual dHash for a stored media blob.
pub(crate) fn media_dhash(core: &mut Core, blob_hash: &str) -> Option<u64> {
    if let Some(&cached) = core.arrange.dhashes.get(blob_hash) {
        return cached;
    }
    if let Some(stored) = core.library.assets.get(blob_hash).and_then(|a| a.dhash) {
        core.arrange.dhashes.insert(blob_hash.to_owned(), Some(stored));
        return Some(stored);
    }
    if !core.caps.media_bytes {
        return None;
    }
    let computed = crate::library::blob(core, blob_hash).and_then(|bytes| dhash_from_bytes(&bytes));
    core.arrange.dhashes.insert(blob_hash.to_owned(), computed);
    computed
}

/// Find the earliest visible media item on the open board matching `blob_hash` or `dhash`.
pub(crate) fn find_existing_match(
    core: &mut Core,
    blob_hash: &str,
    dhash: Option<u64>,
    is_image: bool,
) -> Option<String> {
    let mut candidates: Vec<(f64, String, String, bool)> = core
        .board
        .as_ref()?
        .items()
        .into_iter()
        .filter(|n| core.modes.shows(n))
        .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video))
        .filter_map(|n| {
            let asset = n.asset.as_deref()?;
            Some((n.z, n.id.clone(), asset.to_owned(), matches!(n.kind, Kind::Image | Kind::Gif)))
        })
        .collect();
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (_, id, asset, cand_is_image) in candidates {
        if asset == blob_hash {
            return Some(id);
        }
        if is_image && cand_is_image && let Some(target_hash) = dhash {
            if let Some(existing_hash) = media_dhash(core, &asset)
                && is_near_duplicate(existing_hash, target_hash)
            {
                return Some(id);
            }
        }
    }
    None
}

/// Push the "Already on this board" warning toast with a "Show" action when `existing_id` is `Some`.
pub(crate) fn warn_if_duplicate(core: &mut Core, existing_id: Option<String>, effects: &mut Vec<Effect>) {
    if let Some(id) = existing_id {
        crate::panels::toasts::push_duplicate_warning(core, id);
        if !effects.contains(&Effect::View) {
            effects.push(Effect::View);
        }
    }
}

/// Select all but the first (oldest by addition order) item in every duplicate media group on the board.
pub fn select_duplicates(core: &mut Core) -> Vec<Effect> {
    if !core.caps.media_bytes {
        return Vec::new();
    }
    let mut entries: Vec<(f64, String, String, bool)> = match core.board.as_ref() {
        Some(board) => board
            .items()
            .into_iter()
            .filter(|n| core.modes.shows(n))
            .filter(|n| matches!(n.kind, Kind::Image | Kind::Gif | Kind::Video))
            .filter_map(|n| {
                let asset = n.asset.as_deref()?;
                Some((n.z, n.id.clone(), asset.to_owned(), matches!(n.kind, Kind::Image | Kind::Gif)))
            })
            .collect(),
        None => return Vec::new(),
    };
    if entries.len() < 2 {
        return vec![Effect::Notice(tr("No duplicate images found.").into_owned()), Effect::View];
    }
    entries.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let hashes: Vec<Option<u64>> = entries
        .iter()
        .map(|(_, _, asset, is_img)| if *is_img { media_dhash(core, asset) } else { None })
        .collect();

    let n = entries.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    fn union(parent: &mut [usize], a: usize, b: usize) {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra < rb {
            parent[rb] = ra;
        } else if rb < ra {
            parent[ra] = rb;
        }
    }

    for i in 0..n {
        for j in (i + 1)..n {
            let same_blob = entries[i].2 == entries[j].2;
            let near_dhash = entries[i].3
                && entries[j].3
                && matches!((hashes[i], hashes[j]), (Some(a), Some(b)) if is_near_duplicate(a, b));
            if same_blob || near_dhash {
                union(&mut parent, i, j);
            }
        }
    }

    // Because `union` always attaches the larger index under the smaller index, the root of
    // every group is its earliest item in addition order (`z` asc, `id` asc). Select all others.
    let duplicates: Vec<String> = (0..n)
        .filter(|&i| find(&mut parent, i) != i)
        .map(|i| entries[i].1.clone())
        .collect();

    if duplicates.is_empty() {
        return vec![Effect::Notice(tr("No duplicate images found.").into_owned()), Effect::View];
    }

    core.crop_mode = false;
    core.selection = duplicates;
    vec![Effect::Selection, Effect::View]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::drop::{DropFile, DropItem, DropPayload};
    use crate::library::tests::{dispatch_open, setup};
    use crate::ui::{Panel, ToastTone, Value, Widget};
    use crate::Event;

    /// Build a patterned RGBA image (diagonal/quadrant luminance pattern) encoded as PNG.
    fn patterned_png(w: u32, h: u32, variant: u8) -> Vec<u8> {
        let mut img = image::RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w.max(1) as f32;
                let fy = y as f32 / h.max(1) as f32;
                let luma = match variant {
                    // Bright left-top to dark right-bottom with distinct horizontal band waves.
                    0 => {
                        let base = (1.0 - fx) * 180.0 + (1.0 - fy) * 50.0;
                        let wave = ((fx * 6.0).sin() * 25.0).max(-20.0);
                        (base + wave).clamp(0.0, 255.0) as u8
                    }
                    // Inverted horizontal gradient with vertical stripes (very different dHash).
                    1 => {
                        let base = fx * 200.0 + fy * 30.0;
                        let stripe = if ((fx * 8.0) as u32) % 2 == 0 { 35.0 } else { -35.0 };
                        (base + stripe).clamp(0.0, 255.0) as u8
                    }
                    // Centered bright diamond on dark ground.
                    _ => {
                        let dx = (fx - 0.5).abs();
                        let dy = (fy - 0.5).abs();
                        if dx + dy < 0.35 { 240 } else { 20 }
                    }
                };
                img.put_pixel(x, y, image::Rgba([luma, luma, luma, 255]));
            }
        }
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn dhash_stable_near_equal_for_resize_and_different_for_distinct_images() {
        let img_a_large = patterned_png(160, 120, 0);
        let img_a_small = patterned_png(64, 48, 0);
        let img_b = patterned_png(160, 120, 1);
        let img_c = patterned_png(160, 120, 2);

        let h_a1 = dhash_from_bytes(&img_a_large).expect("hash for A");
        let h_a2 = dhash_from_bytes(&img_a_large).expect("hash for A repeat");
        assert_eq!(h_a1, h_a2, "dHash must be deterministic for the same image");

        let h_a_resized = dhash_from_bytes(&img_a_small).expect("hash for resized A");
        let dist_resized = hamming_distance(h_a1, h_a_resized);
        assert!(
            dist_resized <= MAX_HAMMING_DISTANCE,
            "resized copy should be near-equal (got Hamming distance {dist_resized})"
        );

        let h_b = dhash_from_bytes(&img_b).expect("hash for B");
        let h_c = dhash_from_bytes(&img_c).expect("hash for C");
        assert!(
            hamming_distance(h_a1, h_b) > MAX_HAMMING_DISTANCE,
            "different images A and B should differ (dist={})",
            hamming_distance(h_a1, h_b)
        );
        assert!(
            hamming_distance(h_a1, h_c) > MAX_HAMMING_DISTANCE,
            "different images A and C should differ (dist={})",
            hamming_distance(h_a1, h_c)
        );
        assert!(
            hamming_distance(h_b, h_c) > MAX_HAMMING_DISTANCE,
            "different images B and C should differ (dist={})",
            hamming_distance(h_b, h_c)
        );
    }

    #[test]
    fn select_duplicates_picks_all_but_first_and_toasts_when_none() {
        let (mut core, _, _) = setup();
        dispatch_open(&mut core, Event::Run(Action::NewBoard));

        let img_a = patterned_png(160, 120, 0);
        let img_a_resized = patterned_png(72, 54, 0);
        let img_b = patterned_png(160, 120, 1);
        let img_c = patterned_png(160, 120, 2);

        // Add 3 unique images first.
        for (name, bytes) in [("a1.png", &img_a), ("b1.png", &img_b), ("c1.png", &img_c)] {
            core.dispatch(
                Event::File { purpose: "add-media".into(), name: name.into(), bytes: bytes.clone() },
                &core.ui_state(false, false),
            );
        }
        let ids_unique: Vec<String> = {
            let mut items = core.board().unwrap().items();
            items.sort_by(|a, b| a.z.total_cmp(&b.z));
            items.into_iter().map(|n| n.id.clone()).collect()
        };
        assert_eq!(ids_unique.len(), 3);

        // No duplicates yet -> notice toast, selection not turned into duplicates.
        let fx_none = core.dispatch(Event::Run(Action::SelectDuplicates), &core.ui_state(false, false));
        assert!(
            fx_none.iter().any(|e| matches!(e, Effect::Notice(m) if m == "No duplicate images found.")),
            "expected toast when no duplicates exist: {fx_none:?}"
        );

        // Now add an exact copy of A, a resized copy of A, and an exact copy of B.
        for (name, bytes) in [
            ("a_exact.png", &img_a),
            ("a_small.png", &img_a_resized),
            ("b_exact.png", &img_b),
        ] {
            core.dispatch(
                Event::File { purpose: "add-media".into(), name: name.into(), bytes: bytes.clone() },
                &core.ui_state(false, false),
            );
        }
        let all_by_z: Vec<(String, String)> = {
            let mut items = core.board().unwrap().items();
            items.sort_by(|a, b| a.z.total_cmp(&b.z));
            items.into_iter().map(|n| (n.id.clone(), n.name.clone())).collect()
        };
        assert_eq!(all_by_z.len(), 6);
        let expected_dups = vec![
            all_by_z[3].0.clone(), // a_exact.png
            all_by_z[4].0.clone(), // a_small.png
            all_by_z[5].0.clone(), // b_exact.png
        ];

        let fx = core.dispatch(Event::Run(Action::SelectDuplicates), &core.ui_state(false, false));
        assert!(fx.contains(&Effect::Selection));
        assert_eq!(core.selection(), expected_dups.as_slice());

        // Deleting the selection removes all duplicates and leaves one of each original image.
        core.dispatch(Event::Run(Action::Delete), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().items().len(), 3);
        let fx_after = core.dispatch(Event::Run(Action::SelectDuplicates), &core.ui_state(false, false));
        assert!(fx_after.iter().any(|e| matches!(e, Effect::Notice(m) if m == "No duplicate images found.")));
    }

    #[test]
    fn drop_duplicate_adds_item_and_shows_toast_with_show_action() {
        let (mut core, _, _) = setup();
        core.dispatch(Event::Viewport([0., 0., 1200., 800.]), &Default::default());
        dispatch_open(&mut core, Event::Run(Action::NewBoard));

        let img_a = patterned_png(160, 120, 0);
        let img_a_resized = patterned_png(80, 60, 0);

        // First drop at (100, 100): no duplicate toast.
        let first_payload = DropPayload {
            items: vec![DropItem {
                local_files: vec![DropFile { name: "hero.png".into(), bytes: img_a.clone() }],
                ..Default::default()
            }],
            at: Some([100., 100.]),
            ..Default::default()
        };
        core.dispatch(Event::Drop(first_payload), &core.ui_state(false, false));
        assert_eq!(core.board().unwrap().items().len(), 1);
        assert!(core.sync.toasts.items.is_empty());
        let first_id = core.board().unwrap().items()[0].id.clone();
        let first_asset = core.board().unwrap().items()[0].asset.clone().unwrap();

        // Confirm dHash was computed on import and cached in both Asset metadata and arrange state.
        assert!(core.library.assets.get(&first_asset).and_then(|a| a.dhash).is_some());
        assert!(core.arrange.dhashes.get(&first_asset).copied().flatten().is_some());

        // Move camera far away before dropping a resized duplicate.
        core.camera.x = -5000.0;
        core.camera.y = -4000.0;
        let cam_before = core.camera;

        let dup_payload = DropPayload {
            items: vec![DropItem {
                local_files: vec![DropFile { name: "hero_small.png".into(), bytes: img_a_resized }],
                ..Default::default()
            }],
            at: Some([600., 400.]),
            ..Default::default()
        };
        let fx = core.dispatch(Event::Drop(dup_payload), &core.ui_state(false, false));
        assert!(fx.contains(&Effect::View));

        // Drop is never blocked: board now has 2 items.
        assert_eq!(core.board().unwrap().items().len(), 2);

        // Warning toast "Already on this board" with a "Show" action button is present.
        let toast_tree = core.panel(Panel::Toasts).expect("toasts tree");
        let toast_item = core
            .sync
            .toasts
            .items
            .iter()
            .find(|t| t.title == "Already on this board")
            .expect("duplicate warning toast");
        assert_eq!(toast_item.tone, ToastTone::Warn);
        let toast_id = toast_item.id;
        let show_node_id = format!("toasts:item:{toast_id}:action");
        assert!(matches!(
            &toast_tree.find(&show_node_id).expect("Show button").widget,
            Widget::ActionButton { label, .. } if label == "Show"
        ));

        // Clicking "Show" selects the existing item, zooms the camera to it, and dismisses the toast.
        let show_fx = core.dispatch(
            Event::Ui(Panel::Toasts, show_node_id, Value::Click),
            &core.ui_state(false, false),
        );
        assert!(show_fx.contains(&Effect::Selection));
        assert!(show_fx.contains(&Effect::View));
        assert_eq!(core.selection(), [first_id.as_str()]);
        assert_ne!(core.camera, cam_before, "camera should zoom to the existing item");
        assert!(core.sync.toasts.items.is_empty(), "clicking Show should dismiss the toast");
    }

    #[test]
    fn exact_blob_duplicate_via_drop_warns_even_for_solid_image() {
        let (mut core, _, _) = setup();
        dispatch_open(&mut core, Event::Run(Action::NewBoard));

        // Solid PNG has no spatial gradient (dhash == None), but exact blob hash still matches.
        let img = image::RgbaImage::from_pixel(16, 16, image::Rgba([200, 40, 40, 255]));
        let mut solid_red = std::io::Cursor::new(Vec::new());
        img.write_to(&mut solid_red, image::ImageFormat::Png).unwrap();
        let solid_red = solid_red.into_inner();

        let img2 = image::RgbaImage::from_pixel(16, 16, image::Rgba([40, 40, 200, 255]));
        let mut solid_blue = std::io::Cursor::new(Vec::new());
        img2.write_to(&mut solid_blue, image::ImageFormat::Png).unwrap();
        let solid_blue = solid_blue.into_inner();

        let drop_bytes = |core: &mut Core, name: &str, bytes: Vec<u8>| {
            core.dispatch(
                Event::Drop(DropPayload {
                    items: vec![DropItem {
                        local_files: vec![DropFile { name: name.into(), bytes }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                &core.ui_state(false, false),
            )
        };

        drop_bytes(&mut core, "red.png", solid_red.clone());
        assert!(core.sync.toasts.items.is_empty());

        // Different solid color must NOT trigger a false duplicate warning.
        drop_bytes(&mut core, "blue.png", solid_blue);
        assert!(core.sync.toasts.items.is_empty());

        // Dropping the exact same solid red PNG again triggers the duplicate warning via same blob.
        drop_bytes(&mut core, "red2.png", solid_red);
        assert_eq!(core.board().unwrap().items().len(), 3);
        assert!(core.sync.toasts.items.iter().any(|t| t.title == "Already on this board"));
    }
}
