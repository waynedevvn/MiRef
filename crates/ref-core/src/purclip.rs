//! Rebuild one PureRef item's image from the clipboard composite.
//!
//! Owner rule: when the original bytes exist they are stored unchanged. This path is only for
//! items whose original is not on the clipboard (PureRef recorded no URL, e.g. an image pasted into
//! PureRef from local data, or its URL failed): the composite is the only copy of their pixels.

use image::RgbaImage;
use image::imageops::{self, FilterType};

/// A composite region within this fraction of the item's source size counts as holding the full
/// source resolution (PureRef rounds the composite scale), so it is resampled to the exact size.
const FULL_RES_TOLERANCE: f64 = 0.97;

/// One item's pixels cut from the composite.
pub(crate) struct SplitImage {
    pub image: RgbaImage,
    /// `true` when the item's PureRef opacity was removed from the pixels (the node applies it);
    /// `false` when it stays baked in (opaque composite background), so the node shows it at 1.0.
    pub opacity_restored: bool,
}

/// Cut `rect` (`[x, y, w, h]` in composite pixels) from `comp` and turn it back into the item's
/// own image: resampled (Lanczos3 on premultiplied pixels, so transparent edges get no halo) to
/// exactly `target` when the region holds at least that resolution, else kept at region size;
/// straight alpha; flips undone (the node applies them); PureRef opacity undone when the alpha
/// carries it.
pub(crate) fn split_item(
    comp: &RgbaImage,
    premultiplied: bool,
    rect: [u32; 4],
    target: Option<(u32, u32)>,
    flip_x: bool,
    flip_y: bool,
    opacity: f64,
) -> SplitImage {
    let [x, y, w, h] = rect;
    let mut img = imageops::crop_imm(comp, x, y, w, h).to_image();
    let resample = target.filter(|&(tw, th)| {
        tw > 0
            && th > 0
            && (tw, th) != (w, h)
            && f64::from(w) >= f64::from(tw) * FULL_RES_TOLERANCE
            && f64::from(h) >= f64::from(th) * FULL_RES_TOLERANCE
    });
    if let Some((tw, th)) = resample {
        if !premultiplied {
            premultiply(&mut img);
        }
        img = imageops::resize(&img, tw, th, FilterType::Lanczos3);
        // Lanczos rings: keep every colour within its alpha so the pixels stay premultiplied.
        for px in img.as_mut().chunks_exact_mut(4) {
            let a = px[3];
            for c in &mut px[..3] {
                *c = (*c).min(a);
            }
        }
    }
    if premultiplied || resample.is_some() {
        ref_import::unpremultiply(&mut img);
    }
    if flip_x {
        imageops::flip_horizontal_in_place(&mut img);
    }
    if flip_y {
        imageops::flip_vertical_in_place(&mut img);
    }
    let opacity = opacity.clamp(0.0, 1.0);
    let max_alpha = img.pixels().map(|p| p.0[3]).max().unwrap_or(0);
    // On a transparent background the composite alpha is the item alpha times its opacity: no pixel
    // can exceed `opacity * 255`. An opaque background breaks that, and the opacity stays baked in.
    let opacity_restored = opacity >= 1.0 || (opacity > 0.0 && f64::from(max_alpha) <= opacity * 255.0 + 1.5);
    if opacity_restored && opacity < 1.0 {
        for px in img.pixels_mut() {
            px.0[3] = (f64::from(px.0[3]) / opacity).round().min(255.0) as u8;
        }
    }
    SplitImage { image: img, opacity_restored }
}

fn premultiply(img: &mut RgbaImage) {
    for px in img.as_mut().chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        for c in &mut px[..3] {
            *c = ((u32::from(*c) * a + 127) / 255) as u8;
        }
    }
}

/// Lossless PNG bytes of `img`.
pub(crate) fn png(img: &RgbaImage) -> Option<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_with_encoder(image::codecs::png::PngEncoder::new(&mut out)).ok()?;
    Some(out.into_inner())
}

/// Whether two world boxes `[min_x, min_y, max_x, max_y]` overlap by more than PureRef's half-unit
/// rounding (boxes that only share an edge do not touch).
pub(crate) fn boxes_touch(a: &[f64; 4], b: &[f64; 4]) -> bool {
    const EPS: f64 = 0.5;
    a[2] > b[0] + EPS && b[2] > a[0] + EPS && a[3] > b[1] + EPS && b[3] > a[1] + EPS
}

/// Group boxes `[min_x, min_y, max_x, max_y]` whose union boxes touch, transitively. Returns each
/// cluster's member indices and union box; the union boxes of the result touch no other.
pub(crate) fn overlap_clusters(boxes: &[[f64; 4]]) -> Vec<(Vec<usize>, [f64; 4])> {
    let hits = boxes_touch;
    let mut clusters: Vec<(Vec<usize>, [f64; 4])> = boxes.iter().enumerate().map(|(i, b)| (vec![i], *b)).collect();
    loop {
        let mut merged = false;
        'scan: for i in 0..clusters.len() {
            for j in i + 1..clusters.len() {
                if hits(&clusters[i].1, &clusters[j].1) {
                    let (members, b) = clusters.swap_remove(j);
                    let c = &mut clusters[i];
                    c.0.extend(members);
                    c.1 = [c.1[0].min(b[0]), c.1[1].min(b[1]), c.1[2].max(b[2]), c.1[3].max(b[3])];
                    merged = true;
                    break 'scan;
                }
            }
        }
        if !merged {
            break;
        }
    }
    for c in &mut clusters {
        c.0.sort_unstable();
    }
    clusters.sort_by_key(|c| c.0[0]);
    clusters
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn split_resamples_to_source_size_unpremultiplies_and_unflips() {
        // 8x4 premultiplied composite: left half half-transparent red, right half opaque blue.
        let comp = RgbaImage::from_fn(8, 4, |x, _| if x < 4 { Rgba([64, 0, 0, 128]) } else { Rgba([0, 0, 255, 255]) });
        // At source size: no resampling, straight alpha, the flip undone.
        let out = split_item(&comp, true, [0, 0, 8, 4], Some((8, 4)), true, false, 1.0);
        assert!(out.opacity_restored);
        assert_eq!(out.image.get_pixel(0, 0).0, [0, 0, 255, 255], "was the right side before the flip");
        assert_eq!(out.image.get_pixel(7, 3).0, [128, 0, 0, 128], "straight-alpha red");
        // A 4x4 region holding a 2x2 source is downsampled to exactly 2x2.
        let out = split_item(&comp, true, [0, 0, 4, 4], Some((2, 2)), false, false, 1.0);
        assert_eq!(out.image.dimensions(), (2, 2));
        assert_eq!(out.image.get_pixel(1, 1).0, [128, 0, 0, 128]);
        // A region below the source size keeps its own size (never upscaled).
        let small = split_item(&comp, true, [0, 0, 8, 4], Some((40, 20)), false, false, 1.0);
        assert_eq!(small.image.dimensions(), (8, 4));
    }

    #[test]
    fn split_restores_opacity_only_when_alpha_carries_it() {
        let faded = RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 64]));
        let out = split_item(&faded, false, [0, 0, 4, 4], None, false, false, 0.25);
        assert!(out.opacity_restored);
        assert_eq!(out.image.get_pixel(1, 1).0, [10, 20, 30, 255]);
        // Opaque background: the opacity is baked in and the pixels stay as they are.
        let opaque = RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]));
        let out = split_item(&opaque, false, [0, 0, 4, 4], None, false, false, 0.5);
        assert!(!out.opacity_restored);
        assert_eq!(out.image.get_pixel(1, 1).0, [10, 20, 30, 255]);
    }

    #[test]
    fn clusters_join_touching_boxes_transitively() {
        let boxes = [[0.0, 0.0, 10.0, 10.0], [50.0, 0.0, 60.0, 10.0], [5.0, 5.0, 20.0, 20.0], [18.0, 18.0, 30.0, 30.0]];
        let c = overlap_clusters(&boxes);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], (vec![0, 2, 3], [0.0, 0.0, 30.0, 30.0]));
        assert_eq!(c[1].0, vec![1]);
    }
}
