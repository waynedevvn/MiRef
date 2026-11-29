// HEIC / HEIF detection and browser-side JPEG conversion (spec 6.5).
// The web never stores HEIC: where the browser can decode it (Safari), the media worker converts to JPEG 0.92
// at the same pixel size; elsewhere the worker leaves it unstored so the core refuses it with its own message.

export const HEIC_MIME = 'image/heic';
export const HEIC_JPEG_QUALITY = 0.92;

function ascii4(b: Uint8Array, at: number): string {
  return String.fromCharCode(b[at], b[at + 1], b[at + 2], b[at + 3]);
}

function ftypHasAvifCompat(b: Uint8Array): boolean {
  if (b.length < 16 || ascii4(b, 4) !== 'ftyp') return false;
  const rawSize = ((b[0] << 24) | (b[1] << 16) | (b[2] << 8) | b[3]) >>> 0;
  const end = rawSize === 0 ? b.length : rawSize >= 16 ? Math.min(rawSize, b.length) : 0;
  for (let i = 16; i + 4 <= end; i += 4) {
    const compat = ascii4(b, i);
    if (compat === 'avif' || compat === 'avis') return true;
  }
  return false;
}

/**
 * True when `bytes` starts with an ISO BMFF `ftyp` box carrying a HEIC/HEIF brand
 * (`heic`, `heix`, `hevc`, `hevx`, or `mif1`/`msf1` without an AVIF compatible brand).
 * Matches `ref_core::library::sniff_mime_and_dims`.
 */
export function isHeicHeader(bytes: Uint8Array): boolean {
  if (bytes.length < 12 || ascii4(bytes, 4) !== 'ftyp') return false;
  const brand = ascii4(bytes, 8);
  if (brand === 'avif' || brand === 'avis') return false;
  if (brand === 'mif1' || brand === 'msf1') return !ftypHasAvifCompat(bytes);
  return brand === 'heic' || brand === 'heix' || brand === 'hevc' || brand === 'hevx';
}

/** True when a MIME type denotes HEIC or HEIF. */
export function isHeicMime(mime: string): boolean {
  const m = mime.toLowerCase().trim();
  return m === 'image/heic' || m === 'image/heif' || m === 'image/heic-sequence' || m === 'image/heif-sequence';
}

/** Rewrite a `.heic` / `.heif` filename to `.jpg` after conversion. */
export function renameHeicToJpeg(name: string): string {
  if (/\.(heic|heif)$/i.test(name)) return name.replace(/\.(heic|heif)$/i, '.jpg');
  return name ? `${name}.jpg` : 'image.jpg';
}

/**
 * Convert HEIC/HEIF bytes to JPEG (quality 0.92, same pixel dimensions) using `createImageBitmap` and
 * `OffscreenCanvas`. Returns `null` when the browser cannot decode HEIC or cannot encode JPEG.
 * `createImageBitmap` applies EXIF/irot orientation, so the output JPEG pixels are already upright.
 */
export async function convertHeicToJpeg(bytes: Uint8Array, mimeHint = HEIC_MIME): Promise<Uint8Array | null> {
  if (typeof createImageBitmap !== 'function' || typeof OffscreenCanvas === 'undefined') return null;
  let bitmap: ImageBitmap | null = null;
  try {
    const blob = new Blob([bytes as BlobPart], { type: mimeHint || HEIC_MIME });
    bitmap = await createImageBitmap(blob);
    if (bitmap.width <= 0 || bitmap.height <= 0) return null;
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    const ctx = canvas.getContext('2d');
    if (!ctx) return null;
    ctx.drawImage(bitmap, 0, 0);
    const out = await canvas.convertToBlob({ type: 'image/jpeg', quality: HEIC_JPEG_QUALITY });
    if (out.type !== 'image/jpeg') return null;
    const jpeg = new Uint8Array(await out.arrayBuffer());
    // Sanity check JPEG SOI marker (0xFF 0xD8).
    if (jpeg.length < 4 || jpeg[0] !== 0xff || jpeg[1] !== 0xd8) return null;
    return jpeg;
  } catch {
    return null;
  } finally {
    bitmap?.close();
  }
}
