// Clipboard and download plumbing for shell effects. Kept free of Svelte/DOM imports so vitest can drive it:
// the browser globals are read lazily and every dependency can be injected.
import type { ImageOutput, PngRender } from '../api';

/** The subset of `navigator.clipboard` the rich copy needs. */
export interface ClipboardLike {
  writeText(text: string): Promise<void>;
  write?(items: ClipboardItem[]): Promise<void>;
}

/**
 * `ClipboardItem` constructor shape (a plain `Record<mime, Blob>` since Safari 13.1 / Chrome 76; promise values let
 * the write start inside the gesture while the bytes are still being read). `supports` is the static
 * `ClipboardItem.supports(type)` where the browser has it.
 */
export interface ClipboardItemClass {
  new (items: Record<string, Blob | Promise<Blob>>): ClipboardItem;
  supports?(type: string): boolean;
}

export interface ClipboardDeps {
  clipboard?: ClipboardLike | null;
  /** `globalThis.ClipboardItem`; undefined in browsers without the async image clipboard API. */
  ClipboardItem?: ClipboardItemClass;
  /** Blob factory, injectable because jsdom has none. */
  blob?: (parts: BlobPart[], type: string) => Blob;
}

export type RichWriteResult = 'rich' | 'text' | 'none';

/** BlobPart-safe copy: `Uint8Array<ArrayBufferLike>` may sit on a SharedArrayBuffer, which Blob rejects. */
function blobBytes(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  return copy;
}

function hasImageClipboard(deps: ClipboardDeps): boolean {
  const clipboard = deps.clipboard;
  return Boolean(clipboard && typeof clipboard.write === 'function' && deps.ClipboardItem);
}

/**
 * Write the MiRef payload and/or its PNG as ONE clipboard item, like a screenshot tool.
 *
 * `text/plain` comes first so pasting inside MiRef always prefers the items payload and never adds a second
 * image item. Browsers that forbid image writes (Safari outside a gesture, Firefox, a denied clipboard) fall back to
 * the text payload instead of failing the copy.
 */
export async function writeRichClipboard(
  text: string,
  png: Uint8Array | Blob | null,
  deps: ClipboardDeps = {},
): Promise<RichWriteResult> {
  const clipboard = deps.clipboard ?? (typeof navigator === 'undefined' ? null : navigator.clipboard) ?? null;
  const Item = deps.ClipboardItem ?? (typeof globalThis === 'undefined' ? undefined : globalThis.ClipboardItem);
  const blob = deps.blob ?? ((parts, type) => new Blob(parts, { type }));
  const hasText = text.length > 0;

  if (png && hasImageClipboard({ clipboard, ClipboardItem: Item })) {
    try {
      const entries: Record<string, Blob> = {};
      if (hasText) entries['text/plain'] = blob([text], 'text/plain');
      entries['image/png'] = png instanceof Uint8Array ? blob([blobBytes(png)], 'image/png') : png;
      await clipboard!.write!([new Item!(entries)]);
      return 'rich';
    } catch {
      // Image writes are not allowed here: keep the MiRef payload rather than losing the copy.
    }
  }
  if (hasText) {
    try {
      await clipboard?.writeText(text);
      return 'text';
    } catch {
      return 'none';
    }
  }
  return 'none';
}

export interface DownloadFile { name: string; bytes: Uint8Array }

/** Start one browser download for a Blob; the object URL is revoked once the click has been handled. */
export function downloadBlob(name: string, data: Blob, revoke: (url: string) => void = defaultRevoke): void {
  if (typeof document === 'undefined' || typeof URL === 'undefined' || !URL.createObjectURL) return;
  const url = URL.createObjectURL(data);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = name;
  anchor.rel = 'noopener';
  anchor.style.display = 'none';
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  revoke(url);
}

/** Start one browser download for `name`; the object URL is revoked once the click has been handled. */
export function downloadFile(name: string, bytes: Uint8Array, revoke: (url: string) => void = defaultRevoke): void {
  if (typeof document === 'undefined' || typeof URL === 'undefined' || !URL.createObjectURL) return;
  downloadBlob(name, new Blob([blobBytes(bytes)], { type: 'image/png' }), revoke);
}

/** Sequential downloads for `Effect::SaveFiles` (no zip dependency, so no single archive above five files). */
export function downloadFiles(files: DownloadFile[], revoke?: (url: string) => void): void {
  for (const file of files) downloadFile(file.name, file.bytes, revoke);
}

function defaultRevoke(url: string): void {
  if (typeof setTimeout === 'function') setTimeout(() => URL.revokeObjectURL(url), 10_000);
  else URL.revokeObjectURL(url);
}

// ---- Per-image outputs (`imageOutputs`): originals from the browser blob store, edits rendered in a worker ----


/** Where per-image outputs get their bytes; every member is injectable for tests. */
export interface OutputSources {
  /** Synchronous: is the original of `board/hash` in the local blob store right now? */
  has(board: string, hash: string): boolean;
  /** The original Blob (asks the core for a missing one and waits, bounded: `BlobStore.readOriginal`). */
  read(board: string, hash: string, mime: string): Promise<Blob>;
  /** The edited PNG of `item` from its source Blob. */
  edit(source: Blob, item: ImageOutput): Promise<Blob>;
  /** A PNG rendition of a non-PNG original, for apps that only paste PNG. */
  toPng(source: Blob, mime: string): Promise<Blob>;
  /** Live Pixi render of the selection (the clipboard fallback when the original is not here). */
  render?(req: PngRender): Promise<Blob | null>;
  download(name: string, blob: Blob): void;
  /**
   * `count` outputs could not be delivered (`App.fileFailed('image-output', count)`). A finished download batch
   * passes its `total` too, so the core says how many were saved only once they are.
   */
  failed(count: number, total?: number): void;
  /** "Copy image" wrote a PNG rendition of a non-PNG original: the core tells the user (`'image-output', 'png'`). */
  copiedAsPng?(): void;
}

/** The bytes one output writes: the original as it is, or its edited PNG. */
async function outputBlob(item: ImageOutput, src: OutputSources): Promise<Blob> {
  const original = await src.read(item.board, item.hash, item.mime);
  return item.edit ? src.edit(original, item) : original;
}

/**
 * Download each output in order, one at a time (one decoded edit surface alive at once). Failures are counted and
 * reported once with the batch size, after every blob was read; the rest still download.
 */
export async function downloadOutputs(items: ImageOutput[], src: OutputSources): Promise<number> {
  let failed = 0;
  for (const item of items) {
    try {
      src.download(item.name, await outputBlob(item, src));
    } catch {
      failed++;
    }
  }
  src.failed(failed, items.length);
  return failed;
}

/** Clipboard keys for a non-PNG original: the plain or `web ` type the browser says it can write, if any. */
export function exactClipboardType(mime: string, Item: ClipboardItemClass | undefined): string | null {
  if (mime === 'image/png' || !Item?.supports) return null;
  for (const type of [mime, `web ${mime}`]) {
    try {
      if (Item.supports(type)) return type;
    } catch { /* unknown type */ }
  }
  return null;
}

/**
 * Copy ONE image output as ONE clipboard item, started synchronously inside the gesture (Safari keeps user
 * activation only for a write begun there, so every slow part is a promise inside the item):
 * - `text` (the Cmd/Ctrl+C payload) first, so pasting inside MiRef still reads the items;
 * - `image/png`: the PNG original, the edited PNG, or a PNG rendition of a non-PNG original;
 * - the exact original type too, only when `ClipboardItem.supports` accepts it.
 * With `text`, an original that is not stored locally is not fetched here: the item gets the selection render
 * instead (`fallback`). "Copy image" (no `text`) never falls back to a screen render: an original that cannot be
 * read fails the copy, and a PNG rendition of a non-PNG original is announced (`copiedAsPng`). Returns what was
 * written.
 */
export async function copyOutput(
  text: string,
  item: ImageOutput,
  fallback: PngRender | null,
  src: OutputSources,
  deps: ClipboardDeps = {},
): Promise<RichWriteResult> {
  const clipboard = deps.clipboard ?? (typeof navigator === 'undefined' ? null : navigator.clipboard) ?? null;
  const Item = deps.ClipboardItem ?? (typeof globalThis === 'undefined' ? undefined : globalThis.ClipboardItem);
  const blob = deps.blob ?? ((parts, type) => new Blob(parts, { type }));
  const local = src.has(item.board, item.hash);
  const entries: Record<string, Blob | Promise<Blob>> = {};
  let converted = false;
  if (text) entries['text/plain'] = blob([text], 'text/plain');
  const rendered = () => (fallback && src.render ? src.render(fallback) : Promise.resolve(null))
    .then((png) => png ?? Promise.reject(new Error('no image')));
  if (text && !local) {
    if (fallback && src.render) entries['image/png'] = rendered();
  } else {
    const bytes = outputBlob(item, src);
    bytes.catch(() => {});
    const exact = item.edit ? null : exactClipboardType(item.mime, Item);
    if (exact) entries[exact] = bytes.then((b) => (b.type === item.mime ? b : b.slice(0, b.size, item.mime)));
    const png = item.edit || item.mime === 'image/png'
      ? bytes.then((b) => (b.type === 'image/png' ? b : b.slice(0, b.size, 'image/png')))
      : bytes.then((b) => src.toPng(b, item.mime));
    // Cmd/Ctrl+C keeps the items payload and may show the selection render; "Copy image" must be the image itself.
    entries['image/png'] = text ? png.catch(() => rendered()) : png;
    converted = !text && !item.edit && item.mime !== 'image/png' && !exact;
  }
  if (clipboard && typeof clipboard.write === 'function' && Item && Object.keys(entries).some((k) => k !== 'text/plain')) {
    try {
      await clipboard.write([new Item(entries)]);
      if (converted) src.copiedAsPng?.();
      return 'rich';
    } catch {
      // Image writes refused (Firefox without promise items, a denied clipboard): keep the payload.
    }
  }
  if (!text) {
    src.failed(1);
    return 'none';
  }
  try {
    await clipboard?.writeText(text);
    return 'text';
  } catch {
    return 'none';
  }
}
