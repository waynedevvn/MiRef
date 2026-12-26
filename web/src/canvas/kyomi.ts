// Added PNGs are kept as Kyomi files (`ref_core::pack` in the app): the same pixels in about 40 % less. No browser
// opens them, so a small wasm module of its own does (`crates/miref-kyomi`), loaded with the first such picture.

interface Kyomi {
  default(): Promise<unknown>;
  pack(png: Uint8Array, maxPixels: number): Uint8Array | undefined;
  unpack(file: Uint8Array): Uint8Array;
  pixels(file: Uint8Array): Uint8ClampedArray;
}

const WORTH_BYTES = 48 * 1024, MAX_PIXELS = 16_000_000;
// A glob, so the build works without the generated module.
const modules = import.meta.glob<Kyomi>('../wasm/kyomi/kyomi.js');
let loading: Promise<Kyomi> | undefined;

function kyomi(): Promise<Kyomi> {
  return loading ??= (async () => {
    const module = await Object.values(modules)[0]?.();
    if (!module) throw new Error('no Kyomi module in this build');
    await module.default();
    return module;
  })();
}

export const isKyomi = (b: Uint8Array): boolean => b[0] === 0x8a && b[1] === 0x4b && b[2] === 0x59 && b[3] === 0x4f;
const bytesOf = async (blob: Blob) => new Uint8Array(await blob.arrayBuffer());

/** The PNG as a Kyomi file. Null where it would lose something or saves too little, and where wasm cannot start. */
export async function packPng(png: Uint8Array): Promise<Uint8Array | null> {
  if (png.length < WORTH_BYTES || png[0] !== 0x89 || png[1] !== 0x50) return null;
  try {
    return (await kyomi()).pack(png, MAX_PIXELS) ?? null;
  } catch {
    return null;
  }
}

/** The picture as a file other programs open: a Kyomi file as a PNG, anything else as it is. */
export async function portable(blob: Blob): Promise<Blob> {
  if (!isKyomi(await bytesOf(blob.slice(0, 4)))) return blob;
  return new Blob([(await kyomi()).unpack(await bytesOf(blob)) as BlobPart], { type: 'image/png' });
}

/** What `createImageBitmap` takes for this picture: the pixels of a Kyomi file, or the blob itself. */
export async function drawable(blob: Blob): Promise<Blob | ImageData> {
  if (!isKyomi(await bytesOf(blob.slice(0, 4)))) return blob;
  const file = await bytesOf(blob);
  const module = await kyomi();
  try {
    return new ImageData(module.pixels(file) as ImageDataArray, new DataView(file.buffer).getUint32(12, true));
  } catch {
    return portable(blob); // with a colour profile: only a PNG tells the browser about it
  }
}
