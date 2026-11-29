// Media worker: runs off the main thread to convert HEIC->JPEG where supported, call wasm `prepareMedia`
// (blake3, sniff_mime_and_dims, dhash), and write the blob straight to IndexedDB via E14's worker entry.
// Plain module worker: no wasm threads, no COOP/COEP. Bytes are transferred, not copied, between threads.
import type { PrepareMedia } from '../api';
import { sizeFromHeader } from '../canvas/image-size';
import { isQuotaError, putBlobFromWorker } from '../platform/worker';
import { convertHeicToJpeg, HEIC_MIME, isHeicHeader, isHeicMime, renameHeicToJpeg } from './heic';
import type {
  MediaWorkerDeps,
  PreparedFile,
  PreparedMeta,
  PrepareJobRequest,
  PrepareMediaLike,
  WorkerRequest,
  WorkerResponse,
} from './types';

interface WasmMediaExports {
  default: (input?: unknown) => Promise<unknown>;
  initSync?: (input: unknown) => unknown;
  prepareMedia?: PrepareMedia;
}

// Same optional glob pattern as web/src/app/wasm.ts so builds and tests work before E9 exports `prepareMedia`.
const wasmModules = import.meta.glob<WasmMediaExports>('../wasm/miref_web.js');

/** Return a Uint8Array backed by its own tight ArrayBuffer so transferring never detaches unrelated slices. */
export function toOwnedBytes(bytes: Uint8Array): Uint8Array {
  if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength && bytes.buffer instanceof ArrayBuffer) {
    return bytes;
  }
  return bytes.slice();
}

function toHex(buf: ArrayBuffer): string {
  const b = new Uint8Array(buf);
  let out = '';
  for (let i = 0; i < b.length; i++) out += b[i].toString(16).padStart(2, '0');
  return out;
}

async function digestHex(bytes: Uint8Array): Promise<string> {
  if (typeof crypto !== 'undefined' && crypto.subtle) {
    const view = toOwnedBytes(bytes);
    return toHex(await crypto.subtle.digest('SHA-256', view.buffer as ArrayBuffer));
  }
  // Deterministic 64-hex fallback for non-secure test contexts without SubtleCrypto.
  let h1 = 0x811c9dc5 >>> 0;
  let h2 = 0x9e3779b9 >>> 0;
  for (let i = 0; i < bytes.length; i++) {
    h1 = Math.imul(h1 ^ bytes[i], 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ (bytes[i] + i), 0x85ebca6b) >>> 0;
  }
  return `${h1.toString(16).padStart(8, '0')}${h2.toString(16).padStart(8, '0')}`.repeat(4);
}

/** 9x8 difference hash computed off-thread when the browser worker has createImageBitmap + OffscreenCanvas. */
async function fallbackDhash(bytes: Uint8Array): Promise<bigint | null> {
  if (typeof createImageBitmap !== 'function' || typeof OffscreenCanvas === 'undefined') return null;
  let bitmap: ImageBitmap | null = null;
  try {
    bitmap = await createImageBitmap(new Blob([bytes as BlobPart]));
    const canvas = new OffscreenCanvas(9, 8);
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    if (!ctx) return null;
    ctx.drawImage(bitmap, 0, 0, 9, 8);
    const { data } = ctx.getImageData(0, 0, 9, 8);
    let bits = 0n;
    for (let y = 0; y < 8; y++) {
      for (let x = 0; x < 8; x++) {
        const i0 = (y * 9 + x) * 4;
        const i1 = i0 + 4;
        const l0 = data[i0] * 299 + data[i0 + 1] * 587 + data[i0 + 2] * 114;
        const l1 = data[i1] * 299 + data[i1 + 1] * 587 + data[i1 + 2] * 114;
        if (l0 > l1) bits |= 1n << BigInt(y * 8 + x);
      }
    }
    return bits;
  } catch {
    return null;
  } finally {
    bitmap?.close();
  }
}

/**
 * SHA-256 stand-in for `prepareMedia`, for tests and mock builds only (`fallbackHash`). Its hash never matches the
 * core's blake3, so production never uses it: without wasm the file goes to the core unprepared.
 */
export async function fallbackPrepareMedia(bytes: Uint8Array): Promise<PreparedMeta> {
  const hash = await digestHex(bytes);
  if (isHeicHeader(bytes)) {
    return { hash, mime: HEIC_MIME, width: 512, height: 512, dhash: null };
  }
  const dims = sizeFromHeader(bytes);
  const dhash = dims ? await fallbackDhash(bytes) : null;
  const [width, height] = dims ?? [512, 512];
  return { hash, mime: dims ? 'image/unknown' : 'application/octet-stream', width, height, dhash };
}

/**
 * Core media-worker pipeline (pure async function so Vitest tests can inject `prepareMedia`, `convertHeic`,
 * and `writeBlob` without needing browser Workers or E9's wasm export).
 */
export async function prepareInWorker(
  req: PrepareJobRequest,
  deps: MediaWorkerDeps = {},
): Promise<PreparedFile> {
  const prepareMedia: PrepareMediaLike | undefined =
    deps.prepareMedia ?? (deps.fallbackHash ? fallbackPrepareMedia : undefined);
  if (!prepareMedia) {
    // No wasm here (failed to start, or low memory): the core hashes and stores the bytes itself.
    return { name: req.name, bytes: req.bytes, meta: null, stored: false, convertedFromHeic: false };
  }
  const convertHeic = deps.convertHeic ?? convertHeicToJpeg;
  const writeBlob = deps.writeBlob ?? ((board, hash, data) => putBlobFromWorker(board, hash, data));

  let name = req.name;
  let bytes = req.bytes;
  let convertedFromHeic = false;
  let meta = await prepareMedia(bytes);

  const isHeic = isHeicMime(meta.mime) || isHeicHeader(bytes) || isHeicMime(req.mimeHint);
  if (isHeic) {
    const jpeg = await convertHeic(bytes, req.mimeHint || HEIC_MIME);
    if (!jpeg) {
      // Spec 6.5: the web never stores HEIC; return bytes unstored so the core refuses with its own message.
      return { name, bytes, meta, stored: false, convertedFromHeic: false };
    }
    bytes = jpeg;
    name = renameHeicToJpeg(name);
    convertedFromHeic = true;
    meta = await prepareMedia(bytes);
  }

  let stored = false;
  if (req.board && meta.hash && !isHeicMime(meta.mime)) {
    await writeBlob(req.board, meta.hash, bytes);
    stored = true;
  }

  return { name, bytes, meta, stored, convertedFromHeic };
}

// ---- Worker global entry point ----

let wasmPreparePromise: Promise<PrepareMediaLike | undefined> | null = null;
let fallbackHash = false;
let releaseInit: () => void = () => {};
/** Resolves on the first `init`: `prepare` jobs wait for it so wasm starts once, with the pool's module. */
const initGate = new Promise<void>((resolve) => { releaseInit = resolve; });

async function initWasmPrepare(wasmModule?: WebAssembly.Module): Promise<PrepareMediaLike | undefined> {
  const load = Object.values(wasmModules)[0];
  if (!load) return undefined;
  try {
    const mod = await load();
    if (wasmModule && mod.initSync) {
      mod.initSync({ module: wasmModule });
    } else if (wasmModule) {
      await mod.default(wasmModule);
    } else {
      await mod.default();
    }
    if (typeof mod.prepareMedia === 'function') {
      return mod.prepareMedia;
    }
  } catch (err) {
    console.warn('media worker: wasm did not start; files go to the core unprepared', err);
  }
  return undefined;
}

if (typeof (globalThis as { WorkerGlobalScope?: unknown }).WorkerGlobalScope !== 'undefined') {
  const scope = globalThis as unknown as {
    onmessage: ((e: MessageEvent<WorkerRequest>) => void) | null;
    postMessage(msg: WorkerResponse, transfer?: Transferable[]): void;
  };
  scope.onmessage = async (e: MessageEvent<WorkerRequest>) => {
    const msg = e.data;
    if (msg.kind === 'init') {
      // Only the first `init` starts wasm: a second one would make another instance (out of memory on phones).
      if (!wasmPreparePromise) {
        fallbackHash = msg.fallbackHash === true;
        wasmPreparePromise = initWasmPrepare(msg.wasmModule);
        releaseInit();
      }
      await wasmPreparePromise;
      scope.postMessage({ kind: 'ready' });
      return;
    }
    try {
      await initGate;
      const prepareMedia = await wasmPreparePromise!;
      const out = await prepareInWorker(
        { board: msg.board, name: msg.name, mimeHint: msg.mimeHint, bytes: msg.bytes },
        { prepareMedia, fallbackHash },
      );
      const owned = toOwnedBytes(out.bytes);
      scope.postMessage(
        {
          kind: 'result',
          id: msg.id,
          name: out.name,
          bytes: owned,
          meta: out.meta,
          stored: out.stored,
          convertedFromHeic: out.convertedFromHeic,
        },
        [owned.buffer as ArrayBuffer],
      );
    } catch (err) {
      scope.postMessage({
        kind: 'result',
        id: msg.id,
        name: msg.name,
        bytes: new Uint8Array(0),
        meta: null,
        stored: false,
        error: err instanceof Error ? err.message : String(err),
        quota: isQuotaError(err),
      });
    }
  };
}
