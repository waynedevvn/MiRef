// Pictures of a kept board, fetched and opened in workers. They run only while a board loads: each holds its own copy
// of the core's memory, so they go once nothing was asked for a while.
import type { KeptBlobRequest, MediaWorkerPool } from './types';
import { createMediaWorkerPool } from './workerPool';

const REST_MS = 20_000;

export interface KeptFetcher {
  fetch(blob: KeptBlobRequest): Promise<Uint8Array>;
  destroy(): void;
}

export function createKeptFetcher(
  wasmModule: WebAssembly.Module,
  makePool: () => MediaWorkerPool = () => createMediaWorkerPool({
    count: Math.max(1, Math.min(4, Math.floor((navigator.hardwareConcurrency || 2) / 2))),
    wasmModule,
  }),
  restMs = REST_MS,
): KeptFetcher {
  let pool: MediaWorkerPool | null = null;
  let running = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let destroyed = false;
  const drop = () => { clearTimeout(timer); pool?.destroy(); pool = null; };
  return {
    async fetch(blob) {
      if (destroyed) throw 'failed';
      clearTimeout(timer);
      pool ??= makePool();
      running += 1;
      try {
        return await pool.fetchKept(blob);
      } finally {
        running -= 1;
        if (running === 0 && !destroyed) timer = setTimeout(drop, restMs);
      }
    },
    destroy() { destroyed = true; drop(); },
  };
}
