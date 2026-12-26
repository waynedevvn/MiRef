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
export const MIREF_CLIPBOARD_TYPE = 'web application/x-miref+json';

/** Human-readable text for an ungrouped text-only MiRef selection (never JSON, never groups or images). */
export function clipboardPlainText(payload: string): string | null {
  const prefix = 'miref-items:v2:';
  if (!payload.trimStart().startsWith(prefix)) return null;
  try {
    const value = JSON.parse(payload.trimStart().slice(prefix.length)) as
      { items?: Array<{ kind?: string; text?: string }>; groups?: Record<string, unknown> }
      | Array<{ kind?: string; text?: string }>;
    if (!Array.isArray(value) && value.groups && Object.keys(value.groups).length > 0) return null;
    const items = Array.isArray(value) ? value : value.items;
    if (!items?.length) return null;
    const texts: string[] = [];
    for (const item of items) {
      if (item.kind !== 'note' && item.kind !== 'text') return null;
      const text = item.text?.trim();
      if (!text) return null;
      texts.push(text);
    }
    return texts.join('\n\n');
  } catch {
    return null;
  }
}

function supportsCustomClipboardType(Item: ClipboardItemClass | undefined, type: string): boolean {
  if (!Item) return false;
  if (typeof Item.supports === 'function') {
    try {
      return Item.supports(type);
    } catch {
      return false;
    }
  }
  return true;
}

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
 * Write the private MiRef payload and/or its PNG as ONE clipboard item.
 *
 * The MiRef JSON goes only under `MIREF_CLIPBOARD_TYPE` (never `text/plain`); ungrouped note/text
 * selections may also expose their human-readable text under `text/plain`. Browsers that reject the
 * custom `web ` format retry with just the public flavours (`image/png` / human text).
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
  const plain = hasText ? clipboardPlainText(text) : null;

  if (hasImageClipboard({ clipboard, ClipboardItem: Item })) {
    const entries: Record<string, Blob> = {};
    if (hasText && supportsCustomClipboardType(Item, MIREF_CLIPBOARD_TYPE)) {
      entries[MIREF_CLIPBOARD_TYPE] = blob([text], 'application/x-miref+json');
    }
    if (plain) entries['text/plain'] = blob([plain], 'text/plain');
    if (png) {
      entries['image/png'] = png instanceof Uint8Array ? blob([blobBytes(png)], 'image/png') : png;
    }
    if (Object.keys(entries).length > 0) {
      try {
        await clipboard!.write!([new Item!(entries)]);
        return 'rich';
      } catch {
        // Retry without the custom web format (Safari/Firefox reject unknown `web ` keys) when public flavours exist.
        if (MIREF_CLIPBOARD_TYPE in entries) {
          const fallbackEntries: Record<string, Blob> = {};
          for (const [key, value] of Object.entries(entries)) {
            if (key !== MIREF_CLIPBOARD_TYPE) fallbackEntries[key] = value;
          }
          if (Object.keys(fallbackEntries).length > 0) {
            try {
              await clipboard!.write!([new Item!(fallbackEntries)]);
              return 'rich';
            } catch { /* fall through */ }
          }
        }
      }
    }
  }
  if (plain) {
    try {
      await clipboard?.writeText(plain);
      return 'text';
    } catch {
      return 'none';
    }
  }
  return 'none';
}

export interface DownloadFile { name: string; bytes: Uint8Array }

/** Parse a Save As prompt answer into a download file name and board title stem. */
export function parseSaveAsName(input: string, suggested: string): { fileName: string; stem: string } | null {
  const trimmed = input.trim();
  if (!trimmed) return null;
  const dot = suggested.lastIndexOf('.');
  const ext = dot > 0 ? suggested.slice(dot) : '';
  const hasExt = ext !== '' && trimmed.toLowerCase().endsWith(ext.toLowerCase());
  const rawStem = hasExt ? trimmed.slice(0, -ext.length).trim() : trimmed;
  if (!rawStem) return null;
  const safeStem = rawStem.replace(/[/\\:*?"<>|]/g, '').trim() || 'Board';
  return { fileName: `${safeStem}${ext}`, stem: rawStem };
}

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
  /** That Blob as other programs open it: a packed PNG is a PNG again. */
  portable?(original: Blob): Promise<Blob>;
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
async function outputBlob(item: ImageOutput, src: OutputSources, read = src.read(item.board, item.hash, item.mime)): Promise<Blob> {
  const original = await read, file = await (src.portable?.(original) ?? original);
  return item.edit ? src.edit(file, item) : file;
}

async function clipboardWithOriginal(text: string, hash: string, source: Blob): Promise<string> {
  const prefix = 'miref-items:v2:';
  if (!text.startsWith(prefix)) return text;
  const bundle = JSON.parse(text.slice(prefix.length)) as {
    items?: Array<{ asset?: string; linkedImage?: unknown }>; originals?: Record<string, string>;
  };
  if (!bundle.items?.some((item) => item.asset === hash)) return text;
  const bytes = new Uint8Array(await source.arrayBuffer());
  const chunks: string[] = [];
  for (let offset = 0; offset < bytes.length; offset += 16_384) {
    chunks.push(String.fromCharCode(...bytes.subarray(offset, offset + 16_384)));
  }
  bundle.originals = { ...bundle.originals, [hash]: btoa(chunks.join('')) };
  for (const item of bundle.items) {
    if (item.asset === hash) delete item.linkedImage;
  }
  return prefix + JSON.stringify(bundle);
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

const ORIGINAL_SOON_MS = 5_000;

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
 * With `text`, an original that is not stored locally gets a moment to arrive; after that the item gets the
 * selection render instead (`fallback`). "Copy image" (no `text`) never falls back to a screen render: an original that cannot be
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
  const original = text && local ? src.read(item.board, item.hash, item.mime) : null;
  const entries: Record<string, Blob | Promise<Blob>> = {};
  let converted = false;
  if (text && supportsCustomClipboardType(Item, MIREF_CLIPBOARD_TYPE)) {
    const type = 'application/x-miref+json';
    const payload = original
      ? original.then((source) => clipboardWithOriginal(text, item.hash, source)).then((checked) => blob([checked], type))
      : blob([text], type);
    if (payload instanceof Promise) void payload.catch(() => {});
    entries[MIREF_CLIPBOARD_TYPE] = payload;
  }
  const rendered = () => (fallback && src.render ? src.render(fallback) : Promise.resolve(null))
    .then((png) => png ?? Promise.reject(new Error('no image')));
  if (text && !local && !(fallback && src.render)) { /* nothing to show for it */ } else {
    const read = outputBlob(item, src, original ?? undefined);
    // Only its small copy was here: the original gets a moment to come.
    const bytes = text && !local ? Promise.race([read, new Promise<never>((_, no) => { setTimeout(no, ORIGINAL_SOON_MS); })]) : read;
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
      if (MIREF_CLIPBOARD_TYPE in entries) {
        const fallbackEntries: Record<string, Blob | Promise<Blob>> = {};
        for (const [key, value] of Object.entries(entries)) {
          if (key !== MIREF_CLIPBOARD_TYPE) fallbackEntries[key] = value;
        }
        if (Object.keys(fallbackEntries).length > 0) {
          try {
            await clipboard.write([new Item(fallbackEntries)]);
            if (converted) src.copiedAsPng?.();
            return 'rich';
          } catch { /* fall through */ }
        }
      }
    }
  }
  if (!text) {
    src.failed(1);
    return 'none';
  }
  try {
    const plain = clipboardPlainText(text);
    if (!plain) return 'none';
    await clipboard?.writeText(plain);
    return 'text';
  } catch {
    return 'none';
  }
}
