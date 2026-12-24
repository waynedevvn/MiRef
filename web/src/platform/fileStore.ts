// FileStore: the core store (document, access records, settings). Everything is loaded into a Map at start;
// writes are batched behind; `flush` (also on pagehide) hands them to IndexedDB at once and waits for them.
import { done, readAll, type StoreName } from './db';

interface DirtyEntry {
  bytes: Uint8Array | null;
  seq: number;
}

export class FileStore {
  /** Writes not yet confirmed committed by IndexedDB's `oncomplete`, newest value per name (null removes). */
  private dirty = new Map<string, DirtyEntry>();
  /** Per-name sequence number currently handed to an active IndexedDB transaction. */
  private inFlight = new Map<string, number>();
  private nextSeq = 0;
  private scheduled = false;
  /** Every transaction opened so far (IndexedDB runs them in creation order). */
  private chain: Promise<void> = Promise.resolve();
  /** First write error, if any (write-behind cannot throw to the caller). */
  lastError: unknown = null;
  private cache: Map<string, Uint8Array>;

  private constructor(private db: IDBDatabase, initial: Map<string, Uint8Array>, private store: StoreName) {
    this.cache = initial;
  }

  static async load(db: IDBDatabase, store: StoreName = 'files'): Promise<FileStore> {
    const raw = await readAll<Uint8Array>(db, store);
    const m = new Map<string, Uint8Array>();
    for (const [k, v] of raw) m.set(k, v instanceof Uint8Array ? v : new Uint8Array(v as ArrayBuffer));
    return new FileStore(db, m, store);
  }

  /** Snapshot for `StartOptions.files`. */
  snapshot(): Map<string, Uint8Array> {
    return new Map(this.cache);
  }

  get(name: string): Uint8Array | undefined {
    return this.cache.get(name);
  }

  /** `Host.storeWrite`: null removes. The in-memory view changes at once; IndexedDB follows in one batch. */
  write(name: string, bytes: Uint8Array | null): void {
    const copy = bytes ? bytes.slice() : null; // the caller (wasm) may reuse its buffer
    if (copy) this.cache.set(name, copy);
    else this.cache.delete(name);
    this.dirty.set(name, { bytes: copy, seq: ++this.nextSeq });
    if (!this.scheduled) {
      this.scheduled = true;
      queueMicrotask(() => { this.scheduled = false; void this.flush(); });
    }
  }

  /**
   * Hands every pending write not already in flight to IndexedDB in one transaction opened synchronously (so a
   * `pagehide` handler gets them in before the page goes). Entries stay in `dirty` until `oncomplete`; on failure
   * they remain dirty and are retried on the next `flush()`.
   */
  flush(): Promise<void> {
    const batch: [string, DirtyEntry][] = [];
    for (const [name, entry] of this.dirty) {
      if (this.inFlight.get(name) !== entry.seq) batch.push([name, entry]);
    }
    if (batch.length) {
      for (const [name, entry] of batch) this.inFlight.set(name, entry.seq);
      const settle = (ok: boolean, err?: unknown) => {
        if (!ok && err !== undefined) this.lastError ??= err;
        for (const [name, entry] of batch) {
          if (this.inFlight.get(name) === entry.seq) this.inFlight.delete(name);
          if (ok && this.dirty.get(name)?.seq === entry.seq) this.dirty.delete(name);
        }
      };
      let tx: IDBTransaction | null = null;
      let failedSync = false;
      try {
        tx = this.db.transaction(this.store, 'readwrite');
        const os = tx.objectStore(this.store);
        for (const [name, { bytes }] of batch) {
          if (bytes) os.put(bytes, name);
          else os.delete(name);
        }
      } catch (e) {
        failedSync = true;
        settle(false, e);
        try { tx?.abort(); } catch { /* already aborted or inactive */ }
      }
      if (!failedSync && tx) {
        const stored = done(tx).then(
          () => settle(true),
          (e: unknown) => settle(false, e),
        );
        this.chain = Promise.all([this.chain, stored]).then(() => {});
      }
    }
    return this.chain;
  }

  get pendingWrites(): number {
    return this.dirty.size;
  }

  /** Flush on pagehide / hidden. Returns a disposer. */
  flushOnHide(target: Window = window): () => void {
    const on = () => void this.flush(); // opens the transaction now, before unload
    target.addEventListener('pagehide', on);
    const vis = () => {
      if (target.document.visibilityState === 'hidden') on();
    };
    target.document.addEventListener('visibilitychange', vis);
    return () => {
      target.removeEventListener('pagehide', on);
      target.document.removeEventListener('visibilitychange', vis);
    };
  }
}
