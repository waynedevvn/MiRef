// Media ingestion for web editing (spec 6.5, task E15):
// - Window drag events -> App.dragFiles / App.drop
// - Paste event (outside editable DOM fields) -> App.drop { fromPaste: true }
// - ShellEffect.pickFile -> hidden <input type="file"> clicked synchronously inside afterInput
// - ShellEffect.readClipboard -> navigator.clipboard.read() -> App.drop { fromPaste: true }, or App.fileFailed
// - ShellEffect.fetch -> no-credentials, no-referrer fetch -> App.file or App.fileFailed
// Every file is checked with App.accepts(name, size) BEFORE reading, then prepared in the media worker pool.
import type { DropPayload, PreparedDropMeta, ShellEffect } from '../api';
import { isEditableTarget } from '../input/mods';
import type {
  MediaInController,
  MediaInOptions,
  PreparedFile,
} from './types';
import { createMediaWorkerPool } from './workerPool';
import { isQuotaError } from '../platform/worker';
import { MIREF_CLIPBOARD_TYPE } from '../app/clipboard';

export * from './types';
export * from './media.worker';
export * from './workerPool';

/**
 * The fixed code `App.fileFailed` gets for a failure: `quota`, `too-large` or `fallback` (`''` by default,
 * `network` for a URL fetch). The core turns it into its translated text; raw browser messages never reach the user.
 */
export function failureCode(err: unknown, fallback: '' | 'network' = ''): string {
  if (isQuotaError(err)) return 'quota';
  const x = err as { message?: unknown } | null;
  if (x?.message === 'too-large') return 'too-large';
  return fallback;
}

/** Parse `text/uri-list` per RFC 2483 (trim lines, drop blanks and `#` comments). */
export function parseUriList(raw: string | null | undefined): string[] {
  if (!raw) return [];
  const out: string[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith('#')) continue;
    out.push(trimmed);
  }
  return out;
}

/** Extract a best-effort filename from an address string via path splitting. */
export function filenameFromUrl(url: string): string {
  const noQuery = url.split(/[?#]/, 1)[0].replace(/\/+$/, '');
  const seg = noQuery.slice(noQuery.lastIndexOf('/') + 1);
  if (!seg) return 'media';
  try {
    return decodeURIComponent(seg);
  } catch {
    return seg;
  }
}

/** PureRef / MiRef board files are read by the core as archives, never prepared or stored as media. */
export function isBoardFileName(name: string): boolean {
  return /\.(pur|mir)$/i.test(name);
}

/** Build the `<input type="file" accept>` value for `Effect::PickFile`. */
export function formatPickerAccept(extensions: string[], touch: boolean): string {
  // The photo picker only lists media; a board-file pick (.pur/.mir) must name its extensions.
  if (touch && !extensions.some((ext) => isBoardFileName(`x.${ext.trim().replace(/^\./, '')}`))) {
    return 'image/*,video/*';
  }
  if (!extensions.length) return 'image/*,video/*';
  return extensions
    .map((ext) => ext.trim())
    .filter(Boolean)
    .map((ext) => (ext.startsWith('.') || ext.includes('/') ? ext : `.${ext}`))
    .join(',');
}

const EMPTY = new Uint8Array(0);
/** How long a URL import waits for the response headers before it falls back. */
export const FETCH_HEADERS_TIMEOUT_MS = 15_000;

export interface ExtractedTransfer {
  files: File[];
  urls: string[];
  html: string | null;
  text: string | null;
}

/**
 * Synchronously snapshot files, URLs, HTML, and plain text from a `DataTransfer` (drop or paste).
 * Must be called before any `await`, because browsers clear `DataTransfer` when the event handler returns.
 */
export function extractDropData(dt: DataTransfer | null | undefined): ExtractedTransfer {
  if (!dt) return { files: [], urls: [], html: null, text: null };
  const files: File[] = [];
  if (dt.files && dt.files.length > 0) {
    for (let i = 0; i < dt.files.length; i++) {
      const f = dt.files[i];
      if (f) files.push(f);
    }
  } else if (dt.items && dt.items.length > 0) {
    for (let i = 0; i < dt.items.length; i++) {
      const item = dt.items[i];
      if (item.kind === 'file') {
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
  }
  const safeGet = (type: string): string => {
    try {
      return dt.getData(type) ?? '';
    } catch {
      return '';
    }
  };
  const urls = parseUriList(safeGet('text/uri-list'));
  const htmlRaw = safeGet('text/html');
  const textRaw = safeGet(MIREF_CLIPBOARD_TYPE) || safeGet('application/x-miref+json') || safeGet('text/plain');
  return {
    files,
    urls,
    html: htmlRaw.length > 0 ? htmlRaw : null,
    text: textRaw.length > 0 ? textRaw : null,
  };
}

/** MiRef's own rich clipboard text: the items payload wins over its preview image. */
export function isMirefItemsText(text: string | null | undefined): boolean {
  return !!text && text.trimStart().startsWith('miref-items:v2:');
}

function readMirefClipboardText(item: ClipboardItem): Promise<string | null> {
  const type = item.types.find((candidate) =>
    candidate === MIREF_CLIPBOARD_TYPE || candidate === 'application/x-miref+json');
  return type ? item.getType(type).then((blob) => blob.text()).catch(() => null) : Promise.resolve(null);
}

function hasTransferContent(dt: DataTransfer | null | undefined): boolean {
  if (!dt) return false;
  if (dt.files && dt.files.length > 0) return true;
  if (dt.types && dt.types.length > 0) return true;
  return false;
}

function defaultFileNameForMime(mime: string): string {
  const sub = mime.split('/')[1]?.split(';')[0]?.trim().toLowerCase();
  if (!sub) return 'pasted-media';
  return `pasted.${sub === 'jpeg' ? 'jpg' : sub}`;
}

function toSurfacePoint(surface: HTMLElement, clientX: number, clientY: number): { x: number; y: number } {
  const rect = surface.getBoundingClientRect();
  return { x: clientX - rect.left, y: clientY - rect.top };
}

/**
 * Mount drag-and-drop, clipboard paste, hidden file picker, clipboard read, and URL fetch handling
 * backed by the media worker pool.
 */
export function attachMediaIn(options: MediaInOptions): MediaInController {
  const { app, surface } = options;
  const win: Window | undefined = options.win ?? (typeof window !== 'undefined' ? window : undefined);
  const doc: Document | undefined = options.doc ?? (typeof document !== 'undefined' ? document : undefined);
  const fetchFn: typeof fetch | undefined =
    options.fetchFn ?? (typeof fetch === 'function' ? fetch.bind(globalThis) : undefined);
  const touch = options.touch ?? false;
  const getBoard = options.board ?? (() => null);
  const ownsPool = !options.pool;
  const pool =
    options.pool ??
    createMediaWorkerPool({
      phone: options.phone,
      wasmModule: options.wasmModule,
    });

  let destroyed = false;
  let dragDepth = 0;
  let activePickPurpose = 'add-media';

  const wake = () => {
    if (!destroyed) options.onWake?.();
  };

  /**
   * Validate a File with `App.accepts` BEFORE reading its bytes, then prepare in the media worker.
   * Returns `null` if refused or failed (having already reported via `App.fileFailed`).
   */
  const prepareFile = async (file: File, purpose: string): Promise<PreparedFile | null> => {
    const refused = app.accepts?.(file.name, file.size) ?? null;
    if (refused !== null) {
      app.fileFailed?.(purpose, refused);
      wake();
      return null;
    }
    let bytes: Uint8Array;
    try {
      bytes = new Uint8Array(await file.arrayBuffer());
    } catch (err) {
      app.fileFailed?.(purpose, failureCode(err));
      wake();
      return null;
    }
    const board = getBoard();
    try {
      return await pool.prepare({
        board,
        name: file.name,
        mimeHint: file.type || '',
        bytes,
      });
    } catch (err) {
      app.fileFailed?.(purpose, failureCode(err));
      wake();
      return null;
    }
  };

  /** Metadata of a blob the worker stored in IndexedDB, so the core places it without its bytes. */
  const storedMeta = (prepared: PreparedFile): PreparedDropMeta | undefined =>
    prepared.stored && prepared.meta
      ? {
          hash: prepared.meta.hash,
          mime: prepared.meta.mime,
          width: prepared.meta.width,
          height: prepared.meta.height,
          size: prepared.bytes.byteLength,
          dhash: prepared.meta.dhash,
          animated: prepared.meta.animated ?? false,
        }
      : undefined;

  /** Prepare all files of one batch concurrently, then adopt + primeMedia in order before returning ready files. */
  const prepareBatch = async (
    files: File[],
    purpose: string,
  ): Promise<{ ready: DropPayload['files']; board: string | null; switched: boolean }> => {
    const board = getBoard();
    // Ask App.accepts synchronously for every file before reading any bytes.
    const accepted: { index: number; file: File }[] = [];
    for (let i = 0; i < files.length; i++) {
      const f = files[i];
      const refused = app.accepts?.(f.name, f.size) ?? null;
      if (refused !== null) {
        app.fileFailed?.(purpose, refused);
      } else {
        accepted.push({ index: i, file: f });
      }
    }
    if (accepted.length === 0) {
      if (files.length > 0) wake();
      return { ready: [], board, switched: false };
    }

    const settled = await Promise.allSettled(
      accepted.map(async ({ file }) => {
        const bytes = new Uint8Array(await file.arrayBuffer());
        if (isBoardFileName(file.name)) {
          return { name: file.name, bytes, meta: null, stored: false, convertedFromHeic: false };
        }
        return pool.prepare({
          board,
          name: file.name,
          mimeHint: file.type || '',
          bytes,
        });
      }),
    );

    if (destroyed) return { ready: [], board, switched: false };
    // The user left the board while the files were read and stored: nothing is placed anywhere.
    const switched = getBoard() !== board;

    const ready: DropPayload['files'] = [];
    for (const outcome of settled) {
      if (outcome.status === 'rejected') {
        // A failure of a drop on a board the user already left is not news on the new board.
        if (!switched) app.fileFailed?.(purpose, failureCode(outcome.reason));
        continue;
      }
      const prepared = outcome.value;
      if (prepared.stored && prepared.meta && board) {
        options.blobs?.adopt(board, prepared.meta.hash, prepared.bytes.byteLength, !switched);
      }
      if (switched) continue;
      if (prepared.meta) {
        app.primeMedia?.(prepared.meta.hash, prepared.meta.dhash);
      }
      const meta = storedMeta(prepared);
      // A stored original reaches the core as metadata only: drop the bytes so they are never copied.
      ready.push(meta ? { name: prepared.name, bytes: EMPTY, prepared: meta } : { name: prepared.name, bytes: prepared.bytes });
    }
    return { ready, board, switched };
  };

  const deliverDropBatch = async (
    transfer: ExtractedTransfer,
    at: { x: number; y: number } | null,
    fromPaste: boolean,
  ): Promise<void> => {
    const purpose = fromPaste ? 'paste' : 'drop';
    const { ready, switched } = await prepareBatch(transfer.files, purpose);
    if (destroyed) return;
    if (switched) {
      wake();
      return;
    }
    const hasMeta = transfer.urls.length > 0 || transfer.html !== null || transfer.text !== null;
    if (ready.length === 0 && !hasMeta) {
      wake();
      return;
    }
    const payload: DropPayload = {
      files: ready,
      urls: transfer.urls,
      html: transfer.html,
      text: transfer.text,
      at,
      fromPaste,
    };
    app.drop?.(payload);
    wake();
  };

  // ---- Window drag-and-drop listeners ----

  const clearDrag = () => {
    if (dragDepth > 0) {
      dragDepth = 0;
      app.dragFiles?.(false);
      wake();
    }
  };

  const onDragEnter = (e: Event) => {
    const de = e as DragEvent;
    if (destroyed || !hasTransferContent(de.dataTransfer)) return;
    de.preventDefault();
    dragDepth++;
    if (dragDepth === 1) {
      app.dragFiles?.(true);
      wake();
    }
  };

  const onDragOver = (e: Event) => {
    const de = e as DragEvent;
    if (destroyed || !hasTransferContent(de.dataTransfer)) return;
    de.preventDefault();
    try {
      if (de.dataTransfer) de.dataTransfer.dropEffect = 'copy';
    } catch { /* synthetic DataTransfer may have read-only dropEffect */ }
  };

  const onDragLeave = () => {
    if (destroyed || dragDepth === 0) return;
    // Depth counting only: WebKit reports `relatedTarget` as null on every `dragleave`, even between children.
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) {
      app.dragFiles?.(false);
      wake();
    }
  };

  const onDrop = (e: Event) => {
    const de = e as DragEvent;
    if (destroyed) return;
    const hadContent = hasTransferContent(de.dataTransfer);
    if (!hadContent && dragDepth === 0) return;
    de.preventDefault();
    if (dragDepth > 0) {
      dragDepth = 0;
      app.dragFiles?.(false);
    }
    const transfer = extractDropData(de.dataTransfer);
    const at = toSurfacePoint(surface, de.clientX, de.clientY);
    void deliverDropBatch(transfer, at, false);
  };

  // ---- Window paste listener ----

  const onPaste = (e: Event) => {
    const ce = e as ClipboardEvent;
    if (destroyed || ce.defaultPrevented) return;
    const active = doc?.activeElement ?? null;
    if (isEditableTarget(ce.target) || isEditableTarget(active)) return;
    const transfer = extractDropData(ce.clipboardData);
    // A MiRef copy is the items payload plus a preview PNG: never hash or store the preview.
    if (isMirefItemsText(transfer.text)) transfer.files = [];
    if (
      transfer.files.length === 0 &&
      transfer.urls.length === 0 &&
      transfer.html === null &&
      transfer.text === null
    ) {
      return;
    }
    ce.preventDefault();
    void deliverDropBatch(transfer, null, true);
  };

  // ---- Hidden file input for Effect::PickFile ----

  let fileInput: HTMLInputElement | null = null;
  const onFileInputChange = () => {
    if (destroyed || !fileInput) return;
    const files = Array.from(fileInput.files ?? []);
    const purpose = activePickPurpose;
    fileInput.value = '';
    if (files.length === 0) return;
    void (async () => {
      const { ready } = await prepareBatch(files, purpose);
      if (destroyed || ready.length === 0) {
        wake();
        return;
      }
      // Stored originals reach the core as metadata (a drop for add-media, `filePrepared` for replace):
      // a large file is never copied into wasm memory.
      if (purpose === 'add-media') {
        app.drop?.({
          files: ready,
          urls: [],
          html: null,
          text: null,
          at: null,
          fromPaste: false,
        });
      } else {
        for (const f of ready) {
          if (f.prepared) {
            // Stored originals are never copied into wasm; a refused handoff fails the pick.
            if (!app.filePrepared?.(purpose, f.name, f.prepared)) app.fileFailed?.(purpose, '');
            continue;
          }
          app.file?.(purpose, f.name, f.bytes);
        }
      }
      wake();
    })();
  };

  if (doc) {
    fileInput = doc.createElement('input');
    fileInput.type = 'file';
    fileInput.tabIndex = -1;
    fileInput.setAttribute('aria-hidden', 'true');
    fileInput.dataset.mirefFileInput = '';
    fileInput.style.position = 'fixed';
    fileInput.style.left = '-9999px';
    fileInput.style.top = '0';
    fileInput.style.width = '1px';
    fileInput.style.height = '1px';
    fileInput.style.opacity = '0';
    fileInput.style.pointerEvents = 'none';
    fileInput.addEventListener('change', onFileInputChange);
    (options.container ?? doc.body)?.appendChild(fileInput);
  }

  // ---- Async Effect::ReadClipboard ----

  const runReadClipboard = async (): Promise<void> => {
    const clip =
      options.clipboard !== undefined
        ? options.clipboard
        : typeof navigator !== 'undefined'
          ? navigator.clipboard
          : null;
    if (!clip) {
      app.fileFailed?.('paste', '');
      wake();
      return;
    }
    try {
      if (typeof clip.read === 'function') {
        const items = await clip.read();
        const files: File[] = [];
        let html: string | null = null;
        let text: string | null = null;
        let urls: string[] = [];
        for (const item of items) {
          // Read the text flavour first: a MiRef copy is ONE item with the items payload and a preview PNG.
          let itemText: string | null = null;
          const privateText = await readMirefClipboardText(item);
          if (privateText) itemText = privateText;
          if (!itemText && item.types.includes('text/plain')) {
            const blob = await item.getType('text/plain');
            const v = await blob.text();
            if (v.length > 0) itemText = v;
          }
          if (text === null && itemText !== null) text = itemText;
          const mirefItems = isMirefItemsText(itemText);
          const imageType = mirefItems ? undefined : item.types.find((t) => t.startsWith('image/'));
          if (imageType) {
            const blob = await item.getType(imageType);
            files.push(new File([blob], defaultFileNameForMime(imageType), { type: imageType }));
          }
          // No `continue`: "Copy image" re-encodes the picture, and its HTML/URL still names the original
          // the core fetches first.
          if (item.types.includes('text/uri-list')) {
            const blob = await item.getType('text/uri-list');
            urls = urls.concat(parseUriList(await blob.text()));
          }
          if (html === null && item.types.includes('text/html')) {
            const blob = await item.getType('text/html');
            const v = await blob.text();
            if (v.length > 0) html = v;
          }
        }
        await deliverDropBatch({ files, urls, html, text }, null, true);
        return;
      }
      if (typeof clip.readText === 'function') {
        const text = await clip.readText();
        if (text.length > 0) {
          await deliverDropBatch({ files: [], urls: [], html: null, text }, null, true);
          return;
        }
      }
      app.fileFailed?.('paste', '');
      wake();
    } catch {
      // Browser refused clipboard read or API unavailable: let the core show its paste notice.
      app.fileFailed?.('paste', '');
      wake();
    }
  };

  // ---- Async Effect::Fetch ----

  const runFetch = async (url: string, purpose: string): Promise<void> => {
    // Only `https:`: the page is served over https, and a URL import must not reach other schemes.
    let secure = false;
    try { secure = new URL(url).protocol === 'https:'; } catch { /* not a URL */ }
    if (!fetchFn || !secure) {
      app.fileFailed?.(purpose, 'network');
      wake();
      return;
    }
    const name = filenameFromUrl(url);
    const board = getBoard();
    // A silent origin must not hold the fallback placement for minutes: give up when the
    // response headers do not arrive in time (the body itself may be large and slow).
    const abort = typeof AbortController === 'function' ? new AbortController() : null;
    const headersTimer = abort ? setTimeout(() => abort.abort(), FETCH_HEADERS_TIMEOUT_MS) : null;
    try {
      let res: Response;
      try {
        res = await fetchFn(url, {
          credentials: 'omit',
          referrerPolicy: 'no-referrer',
          ...(abort ? { signal: abort.signal } : {}),
        });
      } finally {
        if (headersTimer !== null) clearTimeout(headersTimer);
      }
      if (!res.ok) {
        app.fileFailed?.(purpose, 'network');
        wake();
        return;
      }
      const contentType = (res.headers?.get?.('content-type') ?? '').toLowerCase();
      const isHtml = contentType.startsWith('text/html') || contentType.startsWith('application/xhtml');
      const lenHeader = res.headers?.get?.('content-length');
      if (!isHtml && lenHeader) {
        const expected = Number(lenHeader);
        if (Number.isFinite(expected) && expected > 0) {
          // Check size against core limits before reading body (pass empty name if URL lacks media ext).
          const refused = app.accepts?.('', expected) ?? null;
          if (refused !== null) {
            app.fileFailed?.(purpose, refused);
            wake();
            return;
          }
        }
      }
      const bytes = new Uint8Array(await res.arrayBuffer());
      if (destroyed) return;
      if (getBoard() !== board) {
        // The user left the board during the download: the core drops the fetch, nothing is stored.
        app.fileFailed?.(purpose, 'network');
        wake();
        return;
      }
      if (isHtml) {
        // Webpage HTML goes directly to core so `drop`/`media` can extract `og:image` candidates.
        app.file?.(purpose, name, bytes);
        wake();
        return;
      }
      const refused = app.accepts?.('', bytes.byteLength) ?? null;
      if (refused !== null) {
        app.fileFailed?.(purpose, refused);
        wake();
        return;
      }
      const prepared = await pool.prepare({
        board,
        name,
        mimeHint: contentType.split(';', 1)[0].trim(),
        bytes,
      });
      if (destroyed) return;
      const left = getBoard() !== board;
      if (prepared.stored && prepared.meta && board) {
        options.blobs?.adopt(board, prepared.meta.hash, prepared.bytes.byteLength, !left);
      }
      if (left) {
        // The core drops this stale `media-url:` reply silently; it only clears its pending fetch.
        app.fileFailed?.(purpose, 'network');
        wake();
        return;
      }
      if (prepared.meta) {
        app.primeMedia?.(prepared.meta.hash, prepared.meta.dhash);
      }
      const meta = storedMeta(prepared);
      if (meta) {
        // Stored originals are never copied into wasm memory.
        if (!app.filePrepared?.(purpose, prepared.name, meta)) app.fileFailed?.(purpose, '');
      } else {
        app.file?.(purpose, prepared.name, prepared.bytes);
      }
      wake();
    } catch (err) {
      if (!destroyed) {
        app.fileFailed?.(purpose, failureCode(err, 'network'));
        wake();
      }
    }
  };

  // ---- ShellEffect dispatcher (runs synchronously inside afterInput) ----

  const handleEffect = (effect: ShellEffect): boolean => {
    if (destroyed) return false;
    switch (effect.kind) {
      case 'pickFile':
        if (fileInput) {
          activePickPurpose = effect.purpose;
          fileInput.multiple = effect.multiple;
          fileInput.accept = formatPickerAccept(effect.extensions, touch);
          fileInput.value = '';
          fileInput.click(); // synchronous inside user gesture handler
        }
        return true;
      case 'readClipboard':
        void runReadClipboard();
        return true;
      case 'fetch':
        void runFetch(effect.url, effect.purpose);
        return true;
      default:
        return false;
    }
  };

  const handleEffects = (effects: ShellEffect[]): ShellEffect[] => {
    const rest: ShellEffect[] = [];
    for (const e of effects) {
      if (!handleEffect(e)) rest.push(e);
    }
    return rest;
  };

  if (win) {
    win.addEventListener('dragenter', onDragEnter);
    win.addEventListener('dragover', onDragOver);
    win.addEventListener('dragleave', onDragLeave);
    win.addEventListener('drop', onDrop);
    win.addEventListener('dragend', clearDrag);
    win.addEventListener('blur', clearDrag);
    win.addEventListener('paste', onPaste);
  }

  return {
    handleEffect,
    handleEffects,
    initWasm(wasmModule: WebAssembly.Module) {
      pool.init(wasmModule);
    },
    prepareFile,
    get fileInput() {
      return fileInput;
    },
    pool,
    destroy() {
      if (destroyed) return;
      destroyed = true;
      if (win) {
        win.removeEventListener('dragenter', onDragEnter);
        win.removeEventListener('dragover', onDragOver);
        win.removeEventListener('dragleave', onDragLeave);
        win.removeEventListener('drop', onDrop);
        win.removeEventListener('dragend', clearDrag);
        win.removeEventListener('blur', clearDrag);
        win.removeEventListener('paste', onPaste);
      }
      if (fileInput) {
        fileInput.removeEventListener('change', onFileInputChange);
        fileInput.remove();
        fileInput = null;
      }
      if (ownsPool) pool.destroy();
    },
  };
}
