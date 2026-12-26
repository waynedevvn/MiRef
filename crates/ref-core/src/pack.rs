//! Added PNG pictures are kept as kyomi files: about 40 % less to store and send, pixel for pixel the same, and
//! quicker to open.
//!
//! No other program opens kyomi, so whatever leaves the board (save, copy, drag, export) is a PNG again: [`portable`].
//! A PNG that says more than kyomi keeps (16 bits, animation, unusual colour descriptions) stays the file it is.

/// Lighter files save too little to matter.
const WORTH_BYTES: usize = 48 * 1024;
/// Larger pictures take a lot of memory and seconds to encode.
const MAX_PIXELS: usize = 50_000_000;
/// The packed file must weigh at most this many percent of the PNG.
const WORTH_PERCENT: usize = 92;

/// `bytes` as a kyomi file, when it is a PNG that gets clearly smaller and loses nothing. Read back and compared.
pub fn pack(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < WORTH_BYTES || ref_pur::probe::probe(bytes)?.orientation != 1 { return None; }
    kyomi::png::pack(bytes, MAX_PIXELS).filter(|file| file.len() * 100 <= bytes.len() * WORTH_PERCENT)
}

/// A stored picture as a file other programs open: a packed PNG is a PNG again, anything else stays as it is.
pub fn portable(bytes: Vec<u8>) -> Vec<u8> {
    if !bytes.starts_with(&kyomi::MAGIC) { return bytes; }
    kyomi::png::unpack(&bytes, kyomi::MAX_PIXELS).unwrap_or(bytes)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::ImageEncoder as _;

    /// A picture with soft colours, and clear pixels that still have a colour, as a poorly compressed PNG.
    pub(crate) fn photo(alpha: bool, icc: Option<Vec<u8>>) -> (image::RgbaImage, Vec<u8>) {
        let mut seed = 7u32;
        let image = image::RgbaImage::from_fn(400, 300, |x, y| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = (seed >> 29) as u8;
            image::Rgba([(x / 2) as u8 + n, (y / 2) as u8 + n, 90 + n, if alpha { (x % 256) as u8 } else { 255 }])
        });
        let mut png = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new_with_quality(
            &mut png, image::codecs::png::CompressionType::Fast, image::codecs::png::FilterType::NoFilter);
        if let Some(icc) = icc { encoder.set_icc_profile(icc).unwrap(); }
        encoder.write_image(&image, 400, 300, image::ExtendedColorType::Rgba8).unwrap();
        (image, png)
    }

    #[test]
    fn a_png_is_kept_smaller_and_leaves_as_a_png() {
        for alpha in [false, true] {
            let (image, png) = photo(alpha, Some(vec![7; 301]));
            let kept = pack(&png).expect("worth it");
            assert!(kept.len() * 100 <= png.len() * WORTH_PERCENT);
            assert_eq!(pack(&png).unwrap(), kept, "the same picture is one file");
            assert_eq!(crate::library::sniff_mime_and_dims(&kept), (ref_pur::probe::KYOMI.into(), 400., 300.));
            assert_eq!(ref_pur::probe::load(&kept).unwrap().into_rgba8(), image);
            let back = portable(kept);
            assert_eq!(crate::library::sniff_mime_and_dims(&back).0, "image/png");
            assert_eq!(image::load_from_memory(&back).unwrap().into_rgba8(), image);
        }
    }

    #[test]
    fn other_files_stay_as_they_are() {
        let (_, png) = photo(false, None);
        assert!(pack(&png[..png.len() - 20]).is_none(), "cut off");
        assert!(pack(b"\x89PNG\r\n\x1a\n").is_none());
        assert_eq!(portable(png.clone()), png);
        assert_eq!(portable(kyomi::MAGIC.to_vec()), kyomi::MAGIC, "a damaged file is not lost");
    }
}
