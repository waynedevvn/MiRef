// Media worker pool: 1 worker on phones, 2 on desktop (spec 6.5).
// Transfers ArrayBuffers zero-copy between main thread and worker; falls back locally in non-Worker environments.
import type { ImageEdit } from '../api';
import { editedPng } from '../canvas/edit-output';
import { StorageQuotaError } from '../platform/worker';
import { prepareInWorker, toOwnedBytes } from './media.worker';
import type {
  KeptBlobRequest,
  MediaWorkerDeps,
  MediaWorkerPool,
  PreparedFile,
  PrepareJobRequest,
  SmallCopy,
  WorkerResponse,
} from './types';

export interface MediaWorkerPoolOptions {
  /** Phone device class: 1 worker on phones, 2 on desktop (spec 6.5). */
  phone?: boolean;
  /** Explicit worker count override. */
  count?: number;
  /** Precompiled WebAssembly.Module to share with every worker in the pool. */
  wasmModule?: WebAssembly.Module;
  /**
   * When set, executes `prepareInWorker` locally with these injectable deps instead of spawning DOM Workers
   * (used by Vitest unit tests before E9 exports real wasm `prepareMedia`).
   */
  localDeps?: MediaWorkerDeps;
  /** Tests and mock builds only: SHA-256 stand-in hash when wasm has no `prepareMedia` (see `MediaWorkerDeps`). */
  fallbackHash?: boolean;
  /** Edit-only pool (per-image outputs): workers never start wasm. */
  noWasm?: boolean;
}

interface PendingJob {
  resolve: (res: PreparedFile) => void;
  reject: (err: Error) => void;
}

interface PendingEdit {
  resolve: (png: Blob) => void;
  reject: (err: Error) => void;
}

interface PendingFetch {
  resolve: (bytes: Uint8Array) => void;
  /** A `KeptBlobError`, not an Error: the core reads it. */
  reject: (why: unknown) => void;
}

interface WorkerSlot {
  worker: Worker;
  inFlight: Set<number>;
}

/** Most workers a pool starts, whatever the CPU share (decode + wasm memory per worker). */
export const MAX_WORKERS = 8;

/**
 * Worker count for `cpuAllocationPct` (`#154`): that share of the logical cores, at least 1, at most
 * `MAX_WORKERS`, and a single worker on phones. Without a percentage the old defaults hold (1 phone, 2 desktop).
 */
export function workerCountFor(cpuPct: number | undefined, cores: number, phone = false): number {
  if (phone) return 1;
  if (cpuPct === undefined || !Number.isFinite(cpuPct)) return 2;
  const share = Math.round((Math.max(0, Math.min(100, cpuPct)) / 100) * (Number.isFinite(cores) && cores > 0 ? cores : 2));
  return Math.max(1, Math.min(MAX_WORKERS, share));
}

/** The `cpuAllocationPct` setting, as last sent by the core; new pools start with it. */
let sharedCpuPct: number | undefined;
const livePools = new Set<{ setCpuPct(pct: number): void }>();

/** The core changed `cpuAllocationPct`: every open pool resizes, and later pools start with it. */
export function setMediaCpuPct(pct: number): void {
  sharedCpuPct = pct;
  for (const pool of livePools) pool.setCpuPct(pct);
}

export type CpuSizedPool = MediaWorkerPool & { setCpuPct(pct: number): void };

export function createMediaWorkerPool(options: MediaWorkerPoolOptions = {}): CpuSizedPool {
  const cores = () => (typeof navigator !== 'undefined' ? navigator.hardwareConcurrency : 2) || 2;
  let size = Math.max(
    1,
    options.count ?? (options.phone ? 1 : sharedCpuPct === undefined ? 2 : workerCountFor(sharedCpuPct, cores())),
  );
  const slots: WorkerSlot[] = [];
  const jobs = new Map<number, PendingJob>();
  const edits = new Map<number, PendingEdit>();
  const fetches = new Map<number, PendingFetch>();
  const smalls = new Map<number, (copy: SmallCopy | null) => void>();
  let wasmModule: WebAssembly.Module | undefined = options.wasmModule;
  let seq = 0;
  let broken = false;
  let destroyed = false;

  const spawn = (n = size) => {
    for (let i = 0; i < n; i++) {
      const w = new Worker(new URL('./media.worker.ts', import.meta.url), { type: 'module' });
      const slot: WorkerSlot = { worker: w, inFlight: new Set() };
      w.onmessage = (e: MessageEvent<WorkerResponse>) => {
        const msg = e.data;
        if (msg.kind === 'edited') {
          slot.inFlight.delete(msg.id);
          const job = edits.get(msg.id);
          edits.delete(msg.id);
          if (msg.out) job?.resolve(msg.out);
          else job?.reject(new Error(msg.error || 'Edit failed'));
          return;
        }
        if (msg.kind === 'fetched') {
          slot.inFlight.delete(msg.id);
          const job = fetches.get(msg.id);
          fetches.delete(msg.id);
          if (msg.bytes) job?.resolve(msg.bytes);
          else job?.reject(msg.error ?? 'failed');
          return;
        }
        if (msg.kind === 'small') {
          slot.inFlight.delete(msg.id);
          smalls.get(msg.id)?.(msg.copy);
          smalls.delete(msg.id);
          return;
        }
        if (msg.kind !== 'result') return;
        slot.inFlight.delete(msg.id);
        const job = jobs.get(msg.id);
        if (!job) return;
        jobs.delete(msg.id);
        if (msg.error) {
          job.reject(msg.quota ? new StorageQuotaError(msg.error) : new Error(msg.error));
        } else {
          job.resolve({
            name: msg.name,
            bytes: msg.bytes,
            meta: msg.meta,
            stored: msg.stored,
            convertedFromHeic: msg.convertedFromHeic,
          });
        }
      };
      w.onerror = (ev) => {
        broken = true;
        const err = new Error(ev.message || 'Media worker error');
        for (const id of slot.inFlight) {
          fetches.get(id)?.reject('failed');
          fetches.delete(id);
          smalls.get(id)?.(null);
          smalls.delete(id);
          const job = jobs.get(id) ?? edits.get(id);
          if (job) {
            jobs.delete(id);
            edits.delete(id);
            job.reject(err);
          }
        }
        slot.inFlight.clear();
      };
      // Every worker gets `init` before any job (it queues jobs until then). Call `pool.init(module)` before the
      // first `prepare`: workers ignore a later `init`, so they would compile wasm themselves.
      w.postMessage({ kind: 'init', wasmModule, fallbackHash: options.fallbackHash === true, noWasm: options.noWasm });
      slots.push(slot);
    }
  };

  /** Deps for jobs run on this thread (tests, or no Worker): no SHA-256 stand-in unless asked for. */
  const local = (): MediaWorkerDeps => ({ fallbackHash: options.fallbackHash, ...options.localDeps });

  const pickSlot = (): WorkerSlot => {
    let best = slots[0];
    // Only the first `size` workers take jobs: a lowered share leaves the rest idle.
    for (let i = 1; i < Math.min(size, slots.length); i++) {
      if (slots[i].inFlight.size < best.inFlight.size) best = slots[i];
    }
    return best;
  };

  const pool: CpuSizedPool = {
    get size() { return size; },
    setCpuPct(pct: number) {
      if (destroyed || options.count !== undefined || options.phone) return;
      size = workerCountFor(pct, cores());
      // Grow a running pool; shrinking just stops giving the extra workers jobs.
      if (slots.length > 0 && slots.length < size) {
        const have = slots.length;
        try { spawn(size - have); } catch { /* keep the workers that run */ }
      }
    },
    init(mod?: WebAssembly.Module) {
      if (destroyed) return;
      if (slots.length > 0) {
        console.warn('media pool: init after the first prepare is ignored; workers already started wasm');
        return;
      }
      wasmModule = mod;
    },
    prepare(req: PrepareJobRequest): Promise<PreparedFile> {
      if (destroyed) return Promise.reject(new Error('Media worker pool closed'));
      if (options.localDeps || broken || typeof Worker === 'undefined') {
        return prepareInWorker(req, local());
      }
      if (slots.length === 0) {
        try {
          spawn();
        } catch {
          broken = true;
          return prepareInWorker(req, local());
        }
      }
      const id = ++seq;
      const slot = pickSlot();
      const owned = toOwnedBytes(req.bytes);
      return new Promise<PreparedFile>((resolve, reject) => {
        jobs.set(id, { resolve, reject });
        slot.inFlight.add(id);
        slot.worker.postMessage(
          {
            kind: 'prepare',
            id,
            board: req.board,
            name: req.name,
            mimeHint: req.mimeHint,
            bytes: owned,
          },
          [owned.buffer as ArrayBuffer],
        );
      });
    },
    edit(source: Blob | ImageBitmap, edit: ImageEdit): Promise<Blob> {
      if (destroyed) return Promise.reject(new Error('Media worker pool closed'));
      if (options.localDeps || broken || typeof Worker === 'undefined') return editedPng(source, edit);
      if (slots.length === 0) {
        try {
          spawn();
        } catch {
          broken = true;
          return editedPng(source, edit);
        }
      }
      const id = ++seq;
      const slot = pickSlot();
      return new Promise<Blob>((resolve, reject) => {
        edits.set(id, { resolve, reject });
        slot.inFlight.add(id);
        const transfer: Transferable[] = source instanceof Blob ? [] : [source];
        slot.worker.postMessage({ kind: 'edit', id, source, edit }, transfer);
      });
    },
    fetchKept(blob: KeptBlobRequest): Promise<Uint8Array> {
      if (destroyed || options.localDeps || broken || typeof Worker === 'undefined') return Promise.reject('failed');
      if (slots.length === 0) {
        try {
          spawn();
        } catch {
          broken = true;
          return Promise.reject('failed');
        }
      }
      const id = ++seq;
      const slot = pickSlot();
      return new Promise<Uint8Array>((resolve, reject) => {
        fetches.set(id, { resolve, reject });
        slot.inFlight.add(id);
        slot.worker.postMessage({ kind: 'fetch', id, blob });
      });
    },
    makeSmall(source: Blob): Promise<SmallCopy | null> {
      if (destroyed || options.localDeps || broken || typeof Worker === 'undefined') return Promise.resolve(null);
      if (slots.length === 0) {
        try {
          spawn();
        } catch {
          broken = true;
          return Promise.resolve(null);
        }
      }
      const id = ++seq;
      const slot = pickSlot();
      return new Promise((resolve) => {
        smalls.set(id, resolve);
        slot.inFlight.add(id);
        slot.worker.postMessage({ kind: 'small', id, source });
      });
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      for (const done of smalls.values()) done(null);
      smalls.clear();
      livePools.delete(pool);
      for (const s of slots) s.worker.terminate();
      slots.length = 0;
      for (const j of [...jobs.values(), ...edits.values()]) j.reject(new Error('Media worker pool closed'));
      for (const j of fetches.values()) j.reject('failed');
      jobs.clear();
      edits.clear();
      fetches.clear();
    },
  };
  livePools.add(pool);
  return pool;
}
