// Shared types for web/src/media (drop, paste, file picker, clipboard, fetch, media worker).
import type { App, ImageEdit, PrepareMedia, ShellEffect } from '../api';

/** Metadata returned by wasm `prepareMedia(bytes)` (spec 6.5 & 7). */
export type PreparedMeta = NonNullable<ReturnType<PrepareMedia>>;

/** Synchronous wasm `prepareMedia` or an async injectable/fallback implementation for pre-E9 tests. */
export type PrepareMediaLike = (bytes: Uint8Array) => PreparedMeta | null | Promise<PreparedMeta | null>;

/** Converts HEIC/HEIF bytes into JPEG bytes (quality 0.92, same pixel size), or returns null if unsupported. */
export type HeicConverter = (bytes: Uint8Array, mimeHint?: string) => Promise<Uint8Array | null>;

/** Worker-safe blob writer (E14 `putBlobFromWorker`). Returns stored byte size. */
export type BlobWriter = (board: string, hash: string, data: Blob | Uint8Array) => Promise<number>;

/** Input to a single media worker preparation job. */
export interface PrepareJobRequest {
  board: string | null;
  name: string;
  mimeHint: string;
  bytes: Uint8Array;
}

/** Result of preparing one file in the media worker. */
export interface PreparedFile {
  name: string;
  bytes: Uint8Array;
  meta: PreparedMeta | null;
  /** True when the worker wrote the blob into IndexedDB (`BlobStore.adopt` should be called). */
  stored: boolean;
  /** True when HEIC/HEIF bytes were transcoded to JPEG. */
  convertedFromHeic?: boolean;
}

/** Injectable dependencies for `prepareInWorker` and unit tests. */
export interface MediaWorkerDeps {
  prepareMedia?: PrepareMediaLike;
  convertHeic?: HeicConverter;
  writeBlob?: BlobWriter;
  /** `packPng`, injectable for tests. */
  pack?: (png: Uint8Array) => Promise<Uint8Array | null>;
  /**
   * Tests only: hash with SHA-256 and header sizes when no `prepareMedia` is available. Production never does: the
   * core would not match that hash, so without wasm the file goes to the core unprepared instead.
   */
  fallbackHash?: boolean;
}

/** One kept blob: its web address and what opens it. */
export interface KeptBlobRequest { url: string; key: Uint8Array; blobId: Uint8Array; hash: string; max: number }
export type KeptBlobError = 'expired' | 'large' | 'failed';
/** wasm `openKeptBlob`: the file in a blob's ciphertext; throws when it does not open or its hash is another. */
export type OpenKeptBlob = (key: Uint8Array, id: Uint8Array, hash: string, ciphertext: Uint8Array) => Uint8Array;

/** A picture's blur and, where it helps, a small copy of it with its hash. */
export interface SmallCopy { look: string; file?: Uint8Array; hash?: string }
export type WorkerRequest =
  | { kind: 'init'; wasmModule?: WebAssembly.Module; fallbackHash?: boolean; noWasm?: boolean }
  | { kind: 'prepare'; id: number; board: string | null; name: string; mimeHint: string; bytes: Uint8Array }
  /** Render one edited output (`web/src/canvas/edit-output.ts`) from its original or an SVG raster. */
  | { kind: 'edit'; id: number; source: Blob | ImageBitmap; edit: ImageEdit }
  /** Fetch a kept blob, open and check it. */
  | { kind: 'fetch'; id: number; blob: KeptBlobRequest }
  | { kind: 'small'; id: number; source: Blob };

export type WorkerResponse =
  | { kind: 'ready' }
  | { kind: 'edited'; id: number; out?: Blob; error?: string }
  | { kind: 'fetched'; id: number; bytes?: Uint8Array; error?: KeptBlobError }
  | { kind: 'small'; id: number; copy: SmallCopy | null }
  | {
      kind: 'result';
      id: number;
      name: string;
      bytes: Uint8Array;
      meta: PreparedMeta | null;
      stored: boolean;
      convertedFromHeic?: boolean;
      error?: string;
      quota?: boolean;
    };

export interface MediaWorkerPool {
  readonly size: number;
  init(wasmModule?: WebAssembly.Module): void;
  prepare(req: PrepareJobRequest): Promise<PreparedFile>;
  /** Edited PNG of one image output, rendered off the main thread (sequential per worker). */
  edit(source: Blob | ImageBitmap, edit: ImageEdit): Promise<Blob>;
  /** The file of a kept blob, fetched, opened and checked in a worker; rejects with a `KeptBlobError`. */
  fetchKept(blob: KeptBlobRequest): Promise<Uint8Array>;
  /** Blur and small copy of an original, or null when it cannot be read. */
  makeSmall(source: Blob): Promise<SmallCopy | null>;
  destroy(): void;
}

/** Minimal slice of E14's `BlobStore` needed by `web/src/media`. */
export interface MediaBlobIndex {
  adopt(board: string, hash: string, size: number, pin?: boolean): void;
}

/** Minimal `App` slice required by `attachMediaIn`. */
export type MediaApp = Pick<
  App,
  'dragFiles' | 'drop' | 'file' | 'fileFailed' | 'accepts' | 'primeMedia'
> & Partial<Pick<App, 'filePrepared'>>;

export interface MediaInOptions {
  app: MediaApp;
  /** Canvas surface element, used to turn drop clientX/clientY into surface-local coordinates. */
  surface: HTMLElement;
  /** Current board id (for worker-side IndexedDB writes), or null when not yet known. */
  board?: () => string | null;
  /** BlobStore index to notify via `adopt` when the worker writes a blob. */
  blobs?: MediaBlobIndex;
  /** Wake callback invoked after dispatching media events to the core. */
  onWake?: () => void;
  /** Phone device class: 1 media worker on phones, 2 on desktop (spec 6.5). */
  phone?: boolean;
  /** Touch device: sets `accept="image/*,video/*"` on the hidden file input (spec 6.5). */
  touch?: boolean;
  /** Precompiled wasm module to share with the media worker(s). */
  wasmModule?: WebAssembly.Module;
  /** Optional custom worker pool (injectable for tests). */
  pool?: MediaWorkerPool;
  /** Injectable fetch implementation (defaults to `globalThis.fetch`). */
  fetchFn?: typeof fetch;
  /** Injectable clipboard reader (defaults to `navigator.clipboard`). */
  clipboard?: Pick<Clipboard, 'read' | 'readText'> | null;
  /** Parent element for the hidden `<input type="file">` (defaults to `doc.body`). */
  container?: HTMLElement;
  /** Injectable Window/Document targets for tests. */
  win?: Window;
  doc?: Document;
}

export interface MediaInController {
  /** Synchronously handle one `ShellEffect` (`pickFile`, `readClipboard`, `fetch`). Returns true if claimed. */
  handleEffect(effect: ShellEffect): boolean;
  /** Handle media effects in `effects` and return any unhandled effects for downstream consumers. */
  handleEffects(effects: ShellEffect[]): ShellEffect[];
  /** Provide a compiled `WebAssembly.Module` to the media worker pool after startup. */
  initWasm(wasmModule: WebAssembly.Module): void;
  /** Process a single `File` through `accepts` and the media worker (utility for tests/harnesses). */
  prepareFile(file: File, purpose: string): Promise<PreparedFile | null>;
  /** Hidden `<input type="file">` owned by the controller. */
  readonly fileInput: HTMLInputElement | null;
  /** Underlying media worker pool. */
  readonly pool: MediaWorkerPool;
  /** Remove all listeners, DOM elements, and terminate workers. */
  destroy(): void;
}
