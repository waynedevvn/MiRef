// Per-image grayscale (IMAGE flag bit 1), the same maths as `desaturate` in crates/ref-canvas/src/canvas.wgsl:
// sRGB -> linear, the desktop's display matrix, encode, then the mean of the three channels. Baked into the decoded
// pixels in the worker, so the sprite batches like any other (a filter per sprite would not).

let toLinear: Float32Array | undefined;
let encode: Uint8Array | undefined;
const STEPS = 4096;

function tables() {
  if (toLinear && encode) return;
  toLinear = new Float32Array(256);
  for (let i = 0; i < 256; i++) {
    const c = i / 255;
    toLinear[i] = c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  }
  encode = new Uint8Array(STEPS + 1);
  for (let i = 0; i <= STEPS; i++) {
    const l = i / STEPS;
    const e = l <= 0.0031308 ? l * 12.92 : 1.055 * l ** (1 / 2.4) - 0.055;
    encode[i] = Math.round(Math.min(1, Math.max(0, e)) * 255);
  }
}

const enc = (l: number) => encode![Math.round(Math.min(1, Math.max(0, l)) * STEPS)];

/** In place, straight (not premultiplied) RGBA as `getImageData` gives it. */
export function desaturateRgba(px: Uint8ClampedArray | Uint8Array) {
  tables();
  const lin = toLinear!;
  for (let i = 0; i < px.length; i += 4) {
    const r = lin[px[i]], g = lin[px[i + 1]], b = lin[px[i + 2]];
    // Columns of the wgsl mat3x3f.
    const R = Math.max(0, 1.2249401 * r - 0.2249404 * g);
    const G = Math.max(0, -0.0420569 * r + 1.0420571 * g);
    const B = Math.max(0, -0.0196376 * r - 0.0786361 * g + 1.0982735 * b);
    const y = Math.round((enc(R) + enc(G) + enc(B)) / 3);
    px[i] = y; px[i + 1] = y; px[i + 2] = y;
  }
}
