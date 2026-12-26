// Native pixel size from an image file header, so a decode never asks for more pixels than the file has when the
// frame says the size is not known yet (nativeW/H = 16384). PNG, JPEG, GIF, WebP, BMP, Kyomi. Anything else: null.
import { isKyomi } from './kyomi';

/** Reads up to `limit` bytes from the start of the blob, growing in steps (JPEG EXIF can push SOF far in). */
export async function imageSize(blob: Blob, limit = 1 << 20): Promise<[number, number] | null> {
  for (let n = 64 * 1024; ; n *= 4) {
    const head = new Uint8Array(await blob.slice(0, Math.min(n, blob.size)).arrayBuffer());
    const size = sizeFromHeader(head);
    if (size !== undefined) return size;
    if (head.length >= blob.size || n >= limit) return null;
  }
}

/** `undefined`: need more bytes. `null`: not a type this knows or a broken header. */
export function sizeFromHeader(b: Uint8Array): [number, number] | null | undefined {
  const v = new DataView(b.buffer, b.byteOffset, b.byteLength);
  const ok = (w: number, h: number): [number, number] | null => (w > 0 && h > 0 ? [w, h] : null);
  if (b.length < 26) return b.length === 0 ? null : undefined;
  // PNG: IHDR right after the signature.
  if (b[0] === 0x89 && b[1] === 0x50 && b[2] === 0x4e && b[3] === 0x47) return ok(v.getUint32(16), v.getUint32(20));
  if (isKyomi(b)) return ok(v.getUint32(12, true), v.getUint32(16, true));
  // GIF: logical screen size.
  if (b[0] === 0x47 && b[1] === 0x49 && b[2] === 0x46) return ok(v.getUint16(6, true), v.getUint16(8, true));
  // BMP: BITMAPINFOHEADER (height may be negative for top-down rows).
  if (b[0] === 0x42 && b[1] === 0x4d) return ok(Math.abs(v.getInt32(18, true)), Math.abs(v.getInt32(22, true)));
  // WebP: RIFF....WEBP then VP8 / VP8L / VP8X.
  if (b[0] === 0x52 && b[1] === 0x49 && b[8] === 0x57 && b[9] === 0x45 && b[10] === 0x42 && b[11] === 0x50) {
    if (b.length < 30) return undefined;
    const chunk = String.fromCharCode(b[12], b[13], b[14], b[15]);
    if (chunk === 'VP8 ') return ok(v.getUint16(26, true) & 0x3fff, v.getUint16(28, true) & 0x3fff);
    if (chunk === 'VP8L') {
      const bits = v.getUint32(21, true);
      return ok((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1);
    }
    if (chunk === 'VP8X') {
      const w = 1 + (b[24] | (b[25] << 8) | (b[26] << 16));
      const h = 1 + (b[27] | (b[28] << 8) | (b[29] << 16));
      return ok(w, h);
    }
    return null;
  }
  // JPEG: walk markers to the first SOFn. EXIF orientation 5..8 swaps the shown size.
  if (b[0] === 0xff && b[1] === 0xd8) {
    let at = 2;
    let swap = false;
    while (at + 9 < b.length) {
      if (b[at] !== 0xff) return null;
      const marker = b[at + 1];
      if (marker === 0xff) { at++; continue; }
      if (marker === 0xd8 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) { at += 2; continue; }
      const len = v.getUint16(at + 2);
      if (marker === 0xe1 && at + 4 + len <= b.length) swap = exifSwaps(b, at + 4, len - 2) || swap;
      const sof = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc;
      if (sof) {
        const h = v.getUint16(at + 5);
        const w = v.getUint16(at + 7);
        return swap ? ok(h, w) : ok(w, h);
      }
      if (marker === 0xda || marker === 0xd9) return null;
      at += 2 + len;
    }
    return undefined;
  }
  return null;
}

/** True when an APP1 EXIF block sets orientation 5..8 (rotated a quarter turn). */
function exifSwaps(b: Uint8Array, start: number, len: number): boolean {
  if (len < 14 || b[start] !== 0x45 || b[start + 1] !== 0x78 || b[start + 2] !== 0x69 || b[start + 3] !== 0x66) return false;
  const t = start + 6;
  const v = new DataView(b.buffer, b.byteOffset, b.byteLength);
  const le = b[t] === 0x49;
  const ifd = t + v.getUint32(t + 4, le);
  if (ifd + 2 > start + len) return false;
  const count = v.getUint16(ifd, le);
  for (let i = 0; i < count; i++) {
    const e = ifd + 2 + i * 12;
    if (e + 12 > start + len) return false;
    if (v.getUint16(e, le) === 0x0112) {
      const o = v.getUint16(e + 8, le);
      return o >= 5 && o <= 8;
    }
  }
  return false;
}
