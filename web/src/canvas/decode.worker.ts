// Image decode off the main thread (S0: main-thread decode drops WebKit phones to 11–16 fps).
// A plain module worker: no wasm threads, no COOP/COEP. Ported from the earlier decode worker and mip implementation. WebKit note: never `OffscreenCanvas.transferToImageBitmap()`
// for a texture (it breaks premultiplied alpha on soft edges); always `createImageBitmap` with premultiply.
import { imageSize } from './image-size';
import { desaturateRgba } from './desaturate';
import { animHandler, type AnimRequest, type AnimResponse } from './webp-anim';
import { drawable } from './kyomi';
import { SVG_HEAD_BYTES, isSvgHead, svgBitmap } from './svg';

export interface DecodeRequest {
  id: number;
  blob: Blob;
  /** Longest side wanted, in pixels. */
  side: number;
  /** Width / height of the image as shown, used when the file size cannot be read from its header. */
  aspect: number;
  nearest: boolean;
  gray: boolean;
  /** Also encode the result as WebP for the `mips` store. */
  encode: boolean;
}

export type DecodePath = 'direct' | 'resize' | 'canvas-fallback' | 'core-fallback';

export interface DecodeResponse {
  id: number;
  bitmap?: ImageBitmap;
  /** Native size from the file header, when known. */
  native?: [number, number];
  /** WebP of the level, when asked and the browser can encode WebP. */
  webp?: Blob;
  /** Which browser decode/resize branch produced `bitmap` (for diagnostics). */
  path?: DecodePath;
  error?: string;
}

const scope = self as unknown as {
  onmessage: ((e: MessageEvent<DecodeRequest | AnimRequest>) => void) | null;
  postMessage(msg: DecodeResponse | AnimResponse, transfer?: Transferable[]): void;
};

export async function decode(req: DecodeRequest): Promise<Omit<DecodeResponse, 'id'>> {
  if (isSvgHead(new Uint8Array(await req.blob.slice(0, SVG_HEAD_BYTES).arrayBuffer()))) {
    // `createImageBitmap` rejects SVG in workers: only the main-thread path (no workers) can draw it here.
    if (typeof document === 'undefined') throw new Error('SVG decodes on the main thread');
    return { ...(await svgBitmap(req.blob, req.side, req.gray, req.nearest)), path: 'direct' };
  }
  const native = await imageSize(req.blob);
  let w: number, h: number;
  if (native) {
    const longest = Math.max(native[0], native[1]);
    const ratio = Math.min(1, req.side / Math.max(1, longest));
    w = Math.max(1, Math.round(native[0] * ratio));
    h = Math.max(1, Math.round(native[1] * ratio));
  } else {
    const a = req.aspect > 0 && Number.isFinite(req.aspect) ? req.aspect : 1;
    w = Math.max(1, Math.round(a >= 1 ? req.side : req.side * a));
    h = Math.max(1, Math.round(a >= 1 ? req.side / a : req.side));
  }
  const quality: ResizeQuality = req.nearest ? 'pixelated' : 'high';
  const source = await drawable(req.blob);
  let bitmap: ImageBitmap;
  const full = native && w === native[0] && h === native[1];
  let path: DecodePath = full ? 'direct' : 'resize';
  try {
    bitmap = full
      ? await createImageBitmap(source, { premultiplyAlpha: 'premultiply' })
      : await createImageBitmap(source, { resizeWidth: w, resizeHeight: h, resizeQuality: quality, premultiplyAlpha: 'premultiply' });
  } catch {
    // Some builds reject the options object for some types: decode, then scale through a canvas.
    path = 'canvas-fallback';
    bitmap = await createImageBitmap(source);
  }
  if (bitmap.width > w + 2 || bitmap.height > h + 2 || req.gray || req.encode) {
    const canvas = new OffscreenCanvas(Math.min(bitmap.width, w), Math.min(bitmap.height, h));
    const ctx = canvas.getContext('2d', { willReadFrequently: req.gray })!;
    ctx.imageSmoothingEnabled = !req.nearest;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    if (req.gray) {
      const data = ctx.getImageData(0, 0, canvas.width, canvas.height);
      desaturateRgba(data.data);
      ctx.putImageData(data, 0, 0);
    }
    let webp: Blob | undefined;
    if (req.encode && !req.gray) {
      try {
        const out = await canvas.convertToBlob({ type: 'image/webp', quality: 0.9 });
        // Safari falls back to PNG: not worth storing.
        if (out.type === 'image/webp') webp = out;
      } catch { /* no encoder: the original stays the source */ }
    }
    if (bitmap.width > w + 2 || bitmap.height > h + 2 || req.gray) {
      path = 'canvas-fallback';
      bitmap.close();
      bitmap = await createImageBitmap(canvas, { premultiplyAlpha: 'premultiply' });
    }
    return { bitmap, native: native ?? undefined, webp, path };
  }
  return { bitmap, native: native ?? undefined, path };
}

if (typeof (globalThis as { WorkerGlobalScope?: unknown }).WorkerGlobalScope !== 'undefined') {
  const anim = animHandler();
  scope.onmessage = async (e) => {
    const { id } = e.data;
    if ('anim' in e.data) {
      // Animated WebP frames for the GIF player where `ImageDecoder` is missing.
      const out = await anim(e.data).catch((err: unknown) => ({ id, error: String(err) }) as AnimResponse);
      scope.postMessage(out, out.bitmap ? [out.bitmap] : []);
      return;
    }
    try {
      const out = await decode(e.data);
      scope.postMessage({ id, ...out }, out.bitmap ? [out.bitmap] : []);
    } catch (err) {
      scope.postMessage({ id, error: String(err) });
    }
  };
}
