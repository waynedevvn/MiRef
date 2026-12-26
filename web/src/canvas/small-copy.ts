// The small copy of a picture, as `ref_core::small` makes it in the app: decoded, shrunk and encoded by the browser.
import type { SmallCopy } from '../media/types';
import { drawable } from './kyomi';

/** wasm `pictureLook`: the blur of RGBA pixels no longer than `LOOK_SIDE`. */
export type PictureLook = (width: number, height: number, rgba: Uint8Array) => string | undefined;

/** Longest side; from what weight on a copy is worth it; and at most this part of the original. */
const SIDE = 512, LOOK_SIDE = 100, WORTH_BYTES = 96 * 1024, WORTH_FACTOR = 3;

/** The copy is left out where it saves little. Null, or a throw, where this browser cannot read the picture. */
export async function smallCopy(source: Blob, lookOf: PictureLook, hashOf: (file: Uint8Array) => Promise<string | undefined>): Promise<SmallCopy | null> {
  if (typeof OffscreenCanvas === 'undefined') return null;
  const picture = await createImageBitmap(await drawable(source));
  const draw = (side: number) => {
    const scale = Math.min(1, side / Math.max(picture.width, picture.height));
    const canvas = new OffscreenCanvas(Math.max(1, Math.round(picture.width * scale)), Math.max(1, Math.round(picture.height * scale)));
    const ctx = canvas.getContext('2d')!;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(picture, 0, 0, canvas.width, canvas.height);
    return ctx;
  };
  try {
    const tiny = draw(LOOK_SIDE);
    const { width, height, data } = tiny.getImageData(0, 0, tiny.canvas.width, tiny.canvas.height);
    const look = lookOf(width, height, new Uint8Array(data.buffer));
    if (!look) return null;
    if (source.size < WORTH_BYTES) return { look };
    const opaque = data.every((v, i) => i % 4 !== 3 || v === 255);
    const blob = await draw(SIDE).canvas.convertToBlob({ type: opaque ? 'image/jpeg' : 'image/png', quality: 0.75 });
    if (blob.size * WORTH_FACTOR > source.size) return { look };
    const file = new Uint8Array(await blob.arrayBuffer());
    const hash = await hashOf(file);
    return hash ? { look, file, hash } : { look };
  } finally {
    picture.close();
  }
}
