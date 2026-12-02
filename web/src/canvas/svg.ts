// SVG previews on the main thread: `createImageBitmap` rejects `image/svg+xml` inside workers in every browser.
// The file loads into an inert `<img>` from a blob URL (browsers run no scripts and fetch nothing external for
// SVG-as-image), is drawn to a bounded canvas at the size asked for, and leaves as a premultiplied ImageBitmap.
// The stored original never changes: only this preview is a raster.
import { desaturateRgba } from './desaturate';

const SVG_MAX_SIDE = 8192;
/** CSS default replaced-element size, used when the root has neither size nor viewBox. */
const DEFAULT: [number, number] = [300, 150];

/** Bytes of the head searched for the root `<svg>` (same bound as the core's header probe). */
export const SVG_HEAD_BYTES = 64 * 1024;
/** XML prolog before the root element: BOM, declaration, comments, doctype (with an internal subset). */
const PROLOG = /^﻿?(\s|<\?[\s\S]*?\?>|<!--[\s\S]*?-->|<!DOCTYPE[^>[]*(\[[\s\S]*?\])?\s*>)*/i;

/** True when the first bytes look like SVG text (optional BOM / XML prolog / comments, then `<svg`). */
export function isSvgHead(head: Uint8Array): boolean {
  return rootTag(new TextDecoder().decode(head.subarray(0, SVG_HEAD_BYTES))) !== null;
}

/** The root `<svg …>` start tag after the prolog (never an `<svg` inside a comment) and its index. */
function rootTag(text: string): { tag: string; index: number } | null {
  const index = PROLOG.exec(text)?.[0].length ?? 0;
  const m = /^<svg(?:[\s/][^>]*)?>/i.exec(text.slice(index));
  return m ? { tag: m[0], index } : null;
}
const attr = (tag: string, name: string) => new RegExp(`\\s${name}\\s*=\\s*(["'])([^"']*)\\1`, 'i').exec(tag)?.[2];
/** CSS px per absolute unit, as the core's probe resolves them; `%` and font-relative units have no size. */
const UNIT: Record<string, number> = { '': 1, px: 1, pt: 96 / 72, pc: 16, in: 96, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6 };
const length = (v: string | undefined) => {
  const m = v && /^\s*([+]?[0-9]*\.?[0-9]+(?:e[+-]?[0-9]+)?)\s*([a-z]*)\s*$/i.exec(v);
  const k = m ? UNIT[m[2].toLowerCase()] : undefined;
  const px = m && k ? Number(m[1]) * k : NaN;
  return Number.isFinite(px) && px > 0 ? px : undefined;
};

/** Intrinsic size of an SVG root (width/height in px, else from the viewBox aspect, else 300 × 150). */
export function svgSize(text: string): { size: [number, number]; intrinsic: boolean } {
  const tag = rootTag(text)?.tag ?? '';
  const w = length(attr(tag, 'width')), h = length(attr(tag, 'height'));
  const vb = attr(tag, 'viewBox')?.trim().split(/[\s,]+/).map(Number);
  const box = vb && vb.length === 4 && vb[2] > 0 && vb[3] > 0 ? [vb[2], vb[3]] : undefined;
  if (w && h) return { size: [w, h], intrinsic: true };
  if (box) {
    if (w) return { size: [w, (w * box[1]) / box[0]], intrinsic: false };
    if (h) return { size: [(h * box[0]) / box[1], h], intrinsic: false };
    return { size: [box[0], box[1]], intrinsic: false };
  }
  return { size: w ? [w, DEFAULT[1]] : h ? [DEFAULT[0], h] : DEFAULT, intrinsic: false };
}

/** The same SVG with explicit `width`/`height` on its root (Firefox cannot draw an SVG image without them). */
export function withSize(text: string, [w, h]: [number, number]): string {
  const m = rootTag(text);
  if (!m) return text;
  const tag = m.tag.replace(/\s(width|height)\s*=\s*(["'])[^"']*\2/gi, '');
  const sized = tag.replace(/^<svg\b/i, `<svg width="${w}" height="${h}"`);
  return text.slice(0, m.index) + sized + text.slice(m.index + m.tag.length);
}

/**
 * Rasterize an SVG blob so its longest side is `side` (vector: sharp at any zoom, capped at 8192 px).
 * `native` is the intrinsic (CSS px) size. Must run where `document` exists (the main thread).
 */
export async function svgBitmap(blob: Blob, side: number, gray = false, nearest = false):
  Promise<{ bitmap: ImageBitmap; native: [number, number] }> {
  let text = await blob.text();
  const { size, intrinsic } = svgSize(text);
  if (!intrinsic) text = withSize(text, size);
  const url = URL.createObjectURL(new Blob([text], { type: 'image/svg+xml' }));
  try {
    const img = new Image();
    img.decoding = 'async';
    img.src = url;
    await img.decode();
    const long = Math.max(size[0], size[1]);
    const scale = Math.min(SVG_MAX_SIDE, Math.max(1, side)) / long;
    const w = Math.max(1, Math.round(size[0] * scale)), h = Math.max(1, Math.round(size[1] * scale));
    const canvas = document.createElement('canvas');
    canvas.width = w; canvas.height = h;
    const ctx = canvas.getContext('2d', { willReadFrequently: gray })!;
    ctx.imageSmoothingEnabled = !nearest;
    ctx.drawImage(img, 0, 0, w, h);
    if (gray) {
      const data = ctx.getImageData(0, 0, w, h);
      desaturateRgba(data.data);
      ctx.putImageData(data, 0, 0);
    }
    const bitmap = await createImageBitmap(canvas, { premultiplyAlpha: 'premultiply' });
    canvas.width = canvas.height = 0;
    return { bitmap, native: [Math.round(size[0]), Math.round(size[1])] };
  } finally {
    URL.revokeObjectURL(url);
  }
}

/**
 * A source an edit-only worker can decode: workers have no SVG decoder, so an SVG is rasterized here on the main
 * thread at its own size and handed over as an `ImageBitmap`; anything else goes as it is.
 */
export async function workerEditSource(source: Blob, mime: string): Promise<Blob | ImageBitmap> {
  if (mime !== 'image/svg+xml') return source;
  const { size } = svgSize(await source.text());
  return (await svgBitmap(source, Math.max(size[0], size[1]))).bitmap;
}
