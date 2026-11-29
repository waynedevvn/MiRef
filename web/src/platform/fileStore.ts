// FileStore: the core store (document, access records, settings). Everything is loaded into a Map at start;
// writes are batched behind; `flush` (also on pagehide) hands them to IndexedDB at once and waits for them.
import { done, readAll, type StoreName } from './db';

export class FileStore {
  /** Writes not yet handed to IndexedDB, newest value per name (null removes). */
  private dirty = new Map<string, Uint8Array | null>();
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
    this.dirty.set(name, copy);
    if (!this.scheduled) {
      this.scheduled = true;
      queueMicrotask(() => { this.scheduled = false; void this.flush(); });
    }
  }

  /**
   * Hands every pending write to IndexedDB in one transaction opened synchronously (so a `pagehide` handler gets
   * them in before the page goes), and resolves when all transactions so far are done.
   */
  flush(): Promise<void> {
    if (this.dirty.size) {
      const batch = this.dirty;
      this.dirty = new Map();
      let tx: IDBTransaction | null = null;
      try {
        tx = this.db.transaction(this.store, 'readwrite');
        const os = tx.objectStore(this.store);
        for (const [name, bytes] of batch) {
          if (bytes) os.put(bytes, name);
          else os.delete(name);
        }
      } catch (e) {
        this.lastError ??= e;
      }
      const t = tx;
      const stored = t ? done(t).catch((e: unknown) => { this.lastError ??= e; }) : Promise.resolve();
      this.chain = Promise.all([this.chain, stored]).then(() => {});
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
