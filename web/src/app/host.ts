// Host for the core: the platform adapters (W10) plus wake, blob progress and the "blob is stored" signal.
import type { App, Host } from '../api';
import type { KeptBlobRequest } from '../media/types';
import type { Platform } from '../platform';

export interface HostEvents {
  wake(): void;
  /** A blob is in IndexedDB; tell the core and the player. */
  blobStored(board: string, hash: string): void;
  progress(hash: string, fraction: number | null): void;
  /** Fetches, opens and checks a kept blob off this thread; absent where no worker should do it. */
  fetchKept?(blob: KeptBlobRequest): Promise<Uint8Array>;
  /** The core stored a blob of its own (an added image) that was not in the store yet; it is there now. */
  blobAdded?(board: string, hash: string): void;
}

interface Pending { board: string; hash: string; total: number; got: number; shown: number }

export interface AppHost extends Host {
  /** The board the core reads blobs for (seen in its blob calls; TS never parses the link). */
  board(): string | null;
}

/** Name of the shell's own file in the file store; the core never sees it. */
export const NAME_FILE = 'shell/guest-name';

export function coreFiles(platform: Platform): Map<string, Uint8Array> {
  const files = platform.files.snapshot();
  files.delete(NAME_FILE);
  return files;
}

export function createHost(platform: Platform, events: HostEvents): AppHost {
  const p = platform.host;
  const pending = new Map<number, Pending>();
  let board: string | null = null;
  // The open board is learnt from the core's blob calls. A boardless one (`""`: a legacy entry, which ref-sync also
  // checks for every blob) is never the open board: taking it made a drop look boardless, so the media worker did not
  // store the image and it waited behind every other IndexedDB write (mf8).
  const learn = (b: string) => { if (b) board = b; };
  const fetchKept = events.fetchKept;
  const host: AppHost = {
    board: () => board,
    now: () => p.now(),
    storeWrite: (name, bytes) => { if (name !== NAME_FILE) p.storeWrite(name, bytes); },
    blobHas(b, hash) {
      learn(b);
      return p.blobHas(b, hash);
    },
    blobOpen(b, hash, total) {
      learn(b);
      const sink = p.blobOpen(b, hash, total);
      if (sink >= 0) {
        pending.set(sink, { board: b, hash, total, got: 0, shown: 0 });
        events.progress(hash, 0);
      }
      return sink;
    },
    blobWrite(sink, chunk) {
      if (p.blobWrite(sink, chunk) === false) return false;
      const s = pending.get(sink);
      if (!s || s.total <= 0) return true;
      s.got += chunk.length;
      const f = Math.min(1, s.got / s.total);
      if (f - s.shown >= 0.02) { s.shown = f; events.progress(s.hash, f); }
      return true;
    },
    blobClose(sink, ok) {
      // Called from inside the core: the core is busy, so everything that calls back into it waits.
      p.blobClose(sink, ok);
      const s = pending.get(sink);
      pending.delete(sink);
      if (!s) return;
      void platform.blobs.settled().then(() => {
        if (ok && platform.blobs.has(s.board, s.hash)) events.blobStored(s.board, s.hash);
        else events.progress(s.hash, null);
      });
    },
    blobPut(b, hash, bytes) {
      learn(b);
      // The media worker usually stored the bytes already (BlobStore.adopt): then only the index is touched.
      const had = platform.blobs.has(b, hash);
      p.blobPut(b, hash, bytes);
      if (!had) {
        void platform.blobs.settled().then(() => {
          if (platform.blobs.has(b, hash)) events.blobAdded?.(b, hash);
        });
      }
    },
    blobRead(b, hash, offset, length) {
      learn(b);
      return p.blobRead(b, hash, offset, length);
    },
    blobSize: (b, hash) => p.blobSize(b, hash),
    blobNeed: (b, hash) => p.blobNeed!(b, hash),
    wake: () => events.wake(),
  };
  if (fetchKept) {
    host.blobFetch = async (b, hash, url, key, blobId, max) => {
      learn(b);
      events.progress(hash, 0);
      let bytes: Uint8Array;
      try {
        bytes = await fetchKept({ url, key, blobId, hash, max });
      } catch (why) {
        events.progress(hash, null);
        throw why;
      }
      // Already here by another way meanwhile: the store has nothing to write.
      const sink = host.blobOpen(b, hash, bytes.length);
      if (sink >= 0) {
        const taken = host.blobWrite(sink, bytes) !== false;
        host.blobClose(sink, taken);
        if (!taken) throw 'failed';
      } else if (!host.blobHas(b, hash)) throw 'failed';
      return bytes.length;
    };
  }
  return host;
}

/** Tells the core a stored blob is ready, outside of any core call. */
export function readyBlob(app: Pick<App, 'blobReady'>, board: string, hash: string): void {
  try {
    app.blobReady(board, hash);
  } catch (e) {
    console.warn('miref: blobReady failed', e);
  }
}
