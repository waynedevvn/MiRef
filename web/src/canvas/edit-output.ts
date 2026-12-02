// Edited per-image outputs (Save image as…, Copy image, Export each, Cmd/Ctrl+C of one edited image) rendered from
// the ORIGINAL at the crop's source resolution, never from the board render: Adjust Color, crop, shaped mask, flips
// and grayscale. Same math as ref-core `processed_image` + `color::apply_image_adjust_rgba_in_crop`, so desktop and
// web exports agree. Runs in the media worker (the source arrives as a Blob, or as an ImageBitmap the main thread
// rasterized for SVG, which workers cannot decode).
import type { ImageAdjust, ImageEdit } from '../api';

/** Largest source the edit surface decodes (RGBA bytes = 4x): bigger originals stay downloadable as originals. */
export const MAX_EDIT_PIXELS = 64_000_000;

/** No edit: `editedPng(source, IDENTITY_EDIT)` is a plain PNG rendition of the upright source. */
export const IDENTITY_EDIT: ImageEdit = {
  crop: [0, 0, 1, 1], shape: 'rect', mask: null, flipX: false, flipY: false, grayscale: false, adjust: null,
};

/** Straight-alpha RGBA pixels. */
export interface RgbaSurface { width: number; height: number; data: Uint8ClampedArray }

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));
const to8 = (v: number) => Math.round(clamp(v, 0, 1) * 255);

function isIdentity(a: ImageAdjust): boolean {
  return a.exposure === 0 && a.contrast === 0 && a.highlights === 0 && a.shadows === 0 && a.saturation === 0
    && a.temperature === 0 && a.tint === 0 && a.sepia === 0 && a.sharpness === 0
    && (a.levelsBlack ?? 0) === 0 && (a.levelsMid ?? 0.5) === 0.5 && (a.levelsWhite ?? 1) === 1;
}

/** First and last texel whose centers lie inside the crop, with a one-texel fallback (`crop_texel_limits`). */
function texelLimits(start: number, span: number, size: number): [number, number] {
  const last = clamp(Math.floor((start + span) * size - 0.5), 0, Math.max(0, size - 1));
  const first = clamp(Math.ceil(start * size - 0.5), 0, last);
  return [first, last];
}

/** Levels, exposure, shadows/highlights, contrast, temperature/tint, saturation, sepia (`adjust_transfer`). */
function transfer(rgb: [number, number, number], a: ImageAdjust): [number, number, number] {
  const black = a.levelsBlack ?? 0, white = a.levelsWhite ?? 1, mid = a.levelsMid ?? 0.5;
  const span = Math.max(white - black, 0.001);
  const gamma = Math.log(0.5) / Math.log(clamp(mid, 0.05, 0.95));
  for (let c = 0; c < 3; c++) rgb[c] = clamp((rgb[c] - black) / span, 0, 1) ** gamma;
  const exposure = 2 ** (a.exposure * 2);
  for (let c = 0; c < 3; c++) rgb[c] *= exposure;
  let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
  const l = clamp(luma, 0, 1);
  const tone = a.shadows * 0.6 * (1 - l) ** 2 + a.highlights * 0.6 * l ** 2;
  for (let c = 0; c < 3; c++) rgb[c] += rgb[c] * tone;
  const contrast = a.contrast > 0 ? 1 + a.contrast * 0.75 : 1 / Math.max(1 - a.contrast * 0.75, 0.1);
  for (let c = 0; c < 3; c++) rgb[c] = (rgb[c] - 0.5) * contrast + 0.5;
  rgb[0] += a.temperature * 0.15;
  rgb[2] -= a.temperature * 0.15;
  rgb[1] -= a.tint * 0.15;
  rgb[0] += a.tint * 0.075;
  rgb[2] += a.tint * 0.075;
  luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
  for (let c = 0; c < 3; c++) rgb[c] = luma + (rgb[c] - luma) * (1 + a.saturation);
  if (a.sepia !== 0) {
    const s = [
      0.393 * rgb[0] + 0.769 * rgb[1] + 0.189 * rgb[2],
      0.349 * rgb[0] + 0.686 * rgb[1] + 0.168 * rgb[2],
      0.272 * rgb[0] + 0.534 * rgb[1] + 0.131 * rgb[2],
    ];
    for (let c = 0; c < 3; c++) rgb[c] += (s[c] - rgb[c]) * a.sepia;
  }
  return rgb;
}

/** Adjust Color in place; sharpening taps stay inside the crop (`apply_image_adjust_rgba_in_crop`). */
export function adjustRgba(img: RgbaSurface, a: ImageAdjust, crop: [number, number, number, number]): void {
  const { width: w, height: h, data } = img;
  if (isIdentity(a) || w === 0 || h === 0) return;
  const sharpen = Math.abs(a.sharpness) > 1e-4;
  const orig = sharpen ? data.slice() : null;
  const [left, right] = texelLimits(crop[0], crop[2], w);
  const [top, bottom] = texelLimits(crop[1], crop[3], h);
  const tap = (x: number, y: number): [number, number, number] => {
    const i = (clamp(y, top, bottom) * w + clamp(x, left, right)) * 4;
    return orig![i + 3] === 0 ? [0, 0, 0] : [orig![i] / 255, orig![i + 1] / 255, orig![i + 2] / 255];
  };
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const i = (y * w + x) * 4;
      if (data[i + 3] === 0) continue;
      let rgb: [number, number, number] = [data[i] / 255, data[i + 1] / 255, data[i + 2] / 255];
      if (orig) {
        rgb = tap(x, y);
        const n = [tap(x, y - 1), tap(x, y + 1), tap(x - 1, y), tap(x + 1, y)];
        for (let c = 0; c < 3; c++) {
          const avg = 0.25 * (n[0][c] + n[1][c] + n[2][c] + n[3][c]);
          rgb[c] = clamp(rgb[c] + a.sharpness * (rgb[c] - avg), 0, 1);
        }
      }
      const out = transfer(rgb, a);
      data[i] = to8(out[0]);
      data[i + 1] = to8(out[1]);
      data[i + 2] = to8(out[2]);
    }
  }
}

function inPolygon(poly: [number, number][], u: number, v: number): boolean {
  if (poly.length < 3) return false;
  let inside = false;
  for (let i = 0; i < poly.length; i++) {
    const a = poly[i], b = poly[(i + 1) % poly.length];
    if ((a[1] > v) !== (b[1] > v) && u < ((b[0] - a[0]) * (v - a[1])) / (b[1] - a[1]) + a[0]) inside = !inside;
  }
  return inside;
}

function inside(edit: ImageEdit, u: number, v: number): boolean {
  if (edit.shape === 'ellipse') {
    const dx = (u - 0.5) * 2, dy = (v - 0.5) * 2;
    return dx * dx + dy * dy <= 1;
  }
  return edit.shape !== 'lasso' || !edit.mask || inPolygon(edit.mask, u, v);
}

function bilinear(src: RgbaSurface, x: number, y: number, out: number[]): void {
  const { width: sw, height: sh, data } = src;
  const fx = clamp(x, 0, sw - 1), fy = clamp(y, 0, sh - 1);
  const x0 = Math.floor(fx), y0 = Math.floor(fy);
  const x1 = Math.min(x0 + 1, sw - 1), y1 = Math.min(y0 + 1, sh - 1);
  const tx = fx - x0, ty = fy - y0;
  const i00 = (y0 * sw + x0) * 4, i10 = (y0 * sw + x1) * 4, i01 = (y1 * sw + x0) * 4, i11 = (y1 * sw + x1) * 4;
  for (let c = 0; c < 4; c++) {
    const t = data[i00 + c] * (1 - tx) + data[i10 + c] * tx;
    const b = data[i01 + c] * (1 - tx) + data[i11 + c] * tx;
    out[c] = clamp(Math.round(t * (1 - ty) + b * ty), 0, 255);
  }
}

const grayOf = (r: number, g: number, b: number) => Math.floor((r + g + b + 1) / 3);

/**
 * The edited output of an upright source: adjust, then crop at source resolution with mask, flips and grayscale.
 * `src` is changed in place by the adjustment; the returned surface is `src` itself for a full upright frame.
 */
export function editRgba(src: RgbaSurface, edit: ImageEdit): RgbaSurface {
  const crop = edit.crop;
  if (edit.adjust) adjustRgba(src, edit.adjust, Math.abs(edit.adjust.sharpness) > 1e-4 ? crop : [0, 0, 1, 1]);
  const { width: sw, height: sh } = src;
  const full = crop[0] === 0 && crop[1] === 0 && crop[2] === 1 && crop[3] === 1;
  if (full && edit.shape === 'rect' && !edit.flipX && !edit.flipY) {
    if (edit.grayscale) {
      const d = src.data;
      for (let i = 0; i < d.length; i += 4) d[i] = d[i + 1] = d[i + 2] = grayOf(d[i], d[i + 1], d[i + 2]);
    }
    return src;
  }
  const width = clamp(Math.round(crop[2] * sw), 1, Math.max(1, sw));
  const height = clamp(Math.round(crop[3] * sh), 1, Math.max(1, sh));
  const bounds = edit.adjust && Math.abs(edit.adjust.sharpness) > 1e-4
    ? [texelLimits(crop[0], crop[2], sw), texelLimits(crop[1], crop[3], sh)] as const
    : null;
  const out = new Uint8ClampedArray(width * height * 4);
  const px = [0, 0, 0, 0], inner = [0, 0, 0, 0];
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      let u = (x + 0.5) / width, v = (y + 0.5) / height;
      if (edit.flipX) u = 1 - u;
      if (edit.flipY) v = 1 - v;
      if (!inside(edit, u, v)) continue;
      const su = crop[0] + u * crop[2], sv = crop[1] + v * crop[3];
      if (bounds) {
        const fx = su * sw - 0.5, fy = sv * sh - 0.5;
        bilinear(src, fx, fy, px);
        const cx = clamp(fx, bounds[0][0], bounds[0][1]), cy = clamp(fy, bounds[1][0], bounds[1][1]);
        if (cx !== fx || cy !== fy) {
          bilinear(src, cx, cy, inner);
          px[0] = inner[0]; px[1] = inner[1]; px[2] = inner[2];
        }
      } else {
        bilinear(src, su * (sw - 1), sv * (sh - 1), px);
      }
      if (edit.grayscale) px[0] = px[1] = px[2] = grayOf(px[0], px[1], px[2]);
      out.set(px, (y * width + x) * 4);
    }
  }
  return { width, height, data: out };
}

/** Decode the upright original (EXIF applied) into straight RGBA on an OffscreenCanvas. */
async function decodeUpright(source: Blob | ImageBitmap): Promise<RgbaSurface> {
  const bitmap = source instanceof Blob
    ? await createImageBitmap(source, { imageOrientation: 'from-image', premultiplyAlpha: 'none' })
    : source;
  try {
    const { width, height } = bitmap;
    if (width * height > MAX_EDIT_PIXELS) throw new Error('too-large');
    const canvas = new OffscreenCanvas(width, height);
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    if (!ctx) throw new Error('no-canvas');
    ctx.drawImage(bitmap, 0, 0);
    return { width, height, data: ctx.getImageData(0, 0, width, height).data };
  } finally {
    bitmap.close();
  }
}

/** The edited PNG of one output, from its original Blob (or the main thread's SVG raster). */
export async function editedPng(source: Blob | ImageBitmap, edit: ImageEdit): Promise<Blob> {
  const out = editRgba(await decodeUpright(source), edit);
  const canvas = new OffscreenCanvas(out.width, out.height);
  const ctx = canvas.getContext('2d');
  if (!ctx) throw new Error('no-canvas');
  ctx.putImageData(new ImageData(out.data as Uint8ClampedArray<ArrayBuffer>, out.width, out.height), 0, 0);
  return canvas.convertToBlob({ type: 'image/png' });
}
