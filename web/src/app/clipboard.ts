// Clipboard and download plumbing for shell effects. Kept free of Svelte/DOM imports so vitest can drive it:
// the browser globals are read lazily and every dependency can be injected.

/** The subset of `navigator.clipboard` the rich copy needs. */
export interface ClipboardLike {
  writeText(text: string): Promise<void>;
  write?(items: ClipboardItem[]): Promise<void>;
}

/** `ClipboardItem` constructor shape (a plain `Record<mime, Blob>` since Safari 13.1 / Chrome 76). */
export interface ClipboardItemClass {
  new (items: Record<string, Blob>): ClipboardItem;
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
 * image item. Browsers that forbid image writes (Safari outside a gesture, Firefox, permissions) fall back to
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
