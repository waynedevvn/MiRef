//! Kyomi pictures for the browser's workers (`web/src/canvas/kyomi.ts`): a small module of its own, built for speed,
//! while the core is built for size. Built by `scripts/build_kyomi.sh`.
#![cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

/// A PNG as a Kyomi file; nothing where that would lose something or saves too little.
#[wasm_bindgen]
pub fn pack(png: &[u8], max_pixels: u32) -> Option<Vec<u8>> {
    kyomi::png::pack(png, max_pixels as usize).filter(|file| file.len() * 100 <= png.len() * 92)
}

/// A Kyomi file as a PNG, with its colour profile.
#[wasm_bindgen]
pub fn unpack(file: &[u8]) -> Result<Vec<u8>, JsError> { Ok(kyomi::png::unpack(file, kyomi::MAX_PIXELS)?) }

/// The pixels of a Kyomi file, for `ImageData`. Throws for one with a colour profile too: `unpack` keeps that.
#[wasm_bindgen]
pub fn pixels(file: &[u8]) -> Result<wasm_bindgen::Clamped<Vec<u8>>, JsError> {
    let picture = kyomi::decode(file, kyomi::MAX_PIXELS)?;
    if picture.extras.icc.is_some() { return Err(JsError::new("colour profile")) }
    Ok(wasm_bindgen::Clamped(picture.rgba))
}
