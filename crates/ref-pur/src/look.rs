//! A blur of a picture in a few bytes of text (`thumbhash` in base64), drawn until something better is here.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD as B64;

/// Longest side a blur can be made from.
pub const SOURCE_SIDE: u32 = 100;

/// The blur of an RGBA image no longer than [`SOURCE_SIDE`].
pub fn encode(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    let sides = 1..=SOURCE_SIDE;
    (sides.contains(&width) && sides.contains(&height) && rgba.len() == width as usize * height as usize * 4)
        .then(|| B64.encode(thumbhash::rgba_to_thumb_hash(width as usize, height as usize, rgba)))
}

/// Width, height and RGBA pixels of a blur, at most 32 px long. `None` for text that is not one.
pub fn decode(text: &str) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = B64.decode(text).ok().filter(|bytes| (5..=64).contains(&bytes.len()))?;
    let (w, h, rgba) = thumbhash::thumb_hash_to_rgba(&bytes).ok()?;
    (w > 0 && h > 0 && rgba.len() == w * h * 4).then_some((w as u32, h as u32, rgba))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_blur_keeps_the_colours_in_their_places() {
        // Left half red, right half blue.
        let rgba: Vec<u8> = (0..32).flat_map(|_| (0..64).flat_map(|x| if x < 32 { [230, 20, 20, 255] } else { [20, 20, 230, 255] })).collect();
        let text = super::encode(64, 32, &rgba).unwrap();
        let (w, h, out) = super::decode(&text).unwrap();
        assert!(w == 32 && h < w && out.len() == (w * h * 4) as usize);
        let at = |x: u32| { let i = ((h / 2 * w + x) * 4) as usize; [out[i], out[i + 1], out[i + 2]] };
        let (left, right) = (at(6), at(25));
        assert!(left[0] > 150 && left[2] < 100 && right[0] < 100 && right[2] > 150, "{left:?} {right:?}");
    }
}
