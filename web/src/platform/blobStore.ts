// BlobStore: originals as `Blob` in `blobs`, LRU bookkeeping in `meta`, mips in `mips` (never evicted here).
// Spec 6.4: caps, eviction, persist(), estimate().
import { done, getOne, readAll, req } from './db';

const MB = 1024 * 1024;
export interface BlobPolicy {
  phone: boolean;
  /** Override for tests. */
  budgetBytes?: number;
  maxBlobBytes?: number;
}
export interface BlobMeta { size: number; lastUsed: number }

export const maxBlobBytes = (phone: boolean) => (phone ? 64 : 256) * MB;
export const baseBudget = (phone: boolean) => (phone ? 500 : 2048) * MB;
/** Budget never above half of the browser quota. */
export const effectiveBudget = (phone: boolean, quota: number | undefined) => {
  const b = baseBudget(phone);
  return quota && quota > 0 ? Math.min(b, Math.floor(quota / 2)) : b;
};

const blobKey = (board: string, hash: string) => `${board}/${hash}`;
const metaKey = (key: string) => `blob:${key}`;
const splitKey = (key: string): [string, string] => {
  const i = key.lastIndexOf('/');
  return [key.slice(0, i), key.slice(i + 1)];
};
const PINNED_KEY = 'pinned';
const QUOTA_TTL_MS = 60_000;

/** The browser refused the write (quota). Its message is the code `quota`: the core turns it into its own text. */
export class StorageQuotaError extends Error {
  constructor(cause?: unknown) {
    super('quota');
    this.name = 'StorageQuotaError';
    this.cause = cause;
  }
}
export const isQuotaError = (e: unknown): boolean => {
  const x = e as { name?: string; code?: number } | null;
  return e instanceof StorageQuotaError || x?.name === 'QuotaExceededError' || x?.code === 22;
};

/**
 * Writes one original and its meta entry in a single transaction: all or nothing, so a quota error leaves no
 * half entry. Needs only IndexedDB, so a worker can call it with its own connection (`openDb()` works in workers).
 */
export async function putBlobEntry(db: IDBDatabase, board: string, hash: string, data: Blob | Uint8Array, now: () => number = () => Date.now()): Promise<BlobMeta> {
  const blob = data instanceof Blob ? data : new Blob([data as BlobPart]);
  return (await putBlobEntries(db, [{ key: blobKey(board, hash), blob }], now))[0];
}

/** Per connection: can this browser keep a Blob in IndexedDB? Asked once, by a tiny write on its own. */
const blobSupport = new WeakMap<IDBDatabase, Promise<boolean>>();

function canStoreBlobs(db: IDBDatabase): Promise<boolean> {
  let p = blobSupport.get(db);
  if (!p) {
    p = (async () => {
      const tx = db.transaction('meta', 'readwrite');
      tx.objectStore('meta').put(new Blob([new Uint8Array(1)]), 'blob-probe');
      tx.objectStore('meta').delete('blob-probe');
      await done(tx);
    })().then(() => true, () => false);
    blobSupport.set(db, p);
  }
  return p;
}

/**
 * `putBlobEntry` for several originals in one transaction.
 *
 * Some WebKit builds (private mode, automation) cannot store a Blob in IndexedDB: the bytes are stored as an
 * ArrayBuffer instead. A write of several Blobs there fails and then never ends (no abort event), which blocks every
 * later transaction on these stores, so a failed write cannot be retried. A single Blob fails cleanly: the first
 * write on a connection is a probe of that, and Blobs are only written where the probe passed.
 */
async function putBlobEntries(db: IDBDatabase, items: { key: string; blob: Blob }[], now: () => number): Promise<BlobMeta[]> {
  const metas: BlobMeta[] = items.map((i) => ({ size: i.blob.size, lastUsed: now() }));
  const write = async (values: (Blob | ArrayBuffer)[]) => {
    const tx = db.transaction(['blobs', 'meta'], 'readwrite');
    items.forEach((it, n) => {
      tx.objectStore('blobs').put(values[n], it.key);
      tx.objectStore('meta').put(metas[n], metaKey(it.key));
    });
    await done(tx);
  };
  try {
    await write(await canStoreBlobs(db) ? items.map((i) => i.blob) : await Promise.all(items.map((i) => i.blob.arrayBuffer())));
  } catch (e) {
    throw isQuotaError(e) ? new StorageQuotaError(e) : e;
  }
  return metas;
}

interface Sink { key: string; total: number; chunks: Uint8Array[]; got: number }

export class BlobStore {
  private index = new Map<string, BlobMeta>();
  /** Hashes of pending uploads: eviction skips them. Kept in `meta` so a reload keeps them. */
  private pinned = new Set<string>();
  /** New uploads (`adopt`, `put`) kept until the next `setPinned` says whether a peer still needs them. */
  private provisional = new Set<string>();
  /** Called when a fire-and-forget `blobPut` fails (the app reports it through `fileFailed`). */
  onError: ((hash: string, e: unknown) => void) | null = null;
  private sinks = new Map<number, Sink>();
  private nextSink = 1;
  private chain: Promise<void> = Promise.resolve();
  /** Downloads closed while a write was busy: they go to IndexedDB together, in one transaction. */
  private queued: { key: string; blob: Blob }[] = [];
  private flush: Promise<void> | null = null;
  /** The browser quota from `estimate()` and when it was asked (ms of `now`). */
  private quota: { bytes: number | undefined; at: number } | null = null;
  /** Hashes whose size is over the cap: the UI shows "Open in the desktop app". */
  readonly tooLarge = new Set<string>();
  persisted: boolean | null = null;
  /** First storage error (quota, closed db). */
  lastError: unknown = null;
  /** First error while evicting (the blobs it was about stay stored). */
  evictError: unknown = null;

  private constructor(private db: IDBDatabase, private policy: BlobPolicy, private now: () => number) {}

  static async load(db: IDBDatabase, policy: BlobPolicy, now: () => number = () => Date.now()): Promise<BlobStore> {
    const s = new BlobStore(db, policy, now);
    const meta = await readAll<BlobMeta>(db, 'meta');
    const keys = await req(db.transaction('blobs', 'readonly').objectStore('blobs').getAllKeys());
    for (const k of keys) {
      const key = String(k);
      s.index.set(key, (meta.get(metaKey(key)) as BlobMeta | undefined) ?? { size: 0, lastUsed: 0 });
    }
    const pins = meta.get(PINNED_KEY) as unknown;
    if (Array.isArray(pins)) s.pinned = new Set(pins.map(String));
    return s;
  }

  private get cap() {
    return this.policy.maxBlobBytes ?? maxBlobBytes(this.policy.phone);
  }

  /** Ask the browser to keep our data. Safe to call without the API. */
  async requestPersist(): Promise<boolean> {
    try {
      this.persisted = (await navigator.storage?.persist?.()) ?? false;
    } catch {
      this.persisted = false;
    }
    return this.persisted;
  }

  async budget(): Promise<number> {
    if (this.policy.budgetBytes != null) return this.policy.budgetBytes;
    // `estimate()` is a round trip to the browser; asked after every stored image it slowed a board's first
    // download (keeper Q2). The quota hardly moves within a minute.
    const t = this.now();
    if (!this.quota || t - this.quota.at > QUOTA_TTL_MS || t < this.quota.at) {
      let bytes: number | undefined;
      try {
        bytes = (await navigator.storage?.estimate?.())?.quota;
      } catch { /* unknown quota */ }
      this.quota = { bytes, at: t };
    }
    return effectiveBudget(this.policy.phone, this.quota.bytes);
  }

  // ---- Host.blobHas / blobOpen / blobWrite / blobClose (sync, from the in-memory index) ----

  has(board: string, hash: string): boolean {
    return this.index.has(blobKey(board, hash));
  }

  /** `Host.blobSize`: total bytes of a stored blob, or null when it is not here. */
  size(board: string, hash: string): number | null {
    const m = this.index.get(blobKey(board, hash));
    return m ? m.size : null;
  }

  /** Returns a sink id, or -1 when the blob is over the size cap or already here (nothing to write). */
  open(board: string, hash: string, total: number): number {
    const key = blobKey(board, hash);
    if (total > this.cap) {
      this.tooLarge.add(hash);
      return -1;
    }
    if (this.index.has(key)) return -1;
    const id = this.nextSink++;
    this.sinks.set(id, { key, total, chunks: [], got: 0 });
    return id;
  }

  /** `Host.blobWrite`: false when the sink is unknown or the bytes pass the size cap or the announced total. */
  write(sink: number, chunk: Uint8Array): boolean {
    const s = this.sinks.get(sink);
    if (!s) return false;
    const got = s.got + chunk.length;
    if (got > this.cap || (s.total > 0 && got > s.total)) {
      this.sinks.delete(sink); // drop what came so far; the download fails and close() finds no sink
      if (got > this.cap) this.tooLarge.add(s.key.slice(s.key.lastIndexOf('/') + 1));
      return false;
    }
    s.chunks.push(chunk.slice()); // the caller may reuse its buffer
    s.got = got;
    return true;
  }

  /** Stores one Blob. The index changes only once IndexedDB has the bytes, so `blobHas` never lies. */
  close(sink: number, ok: boolean): Promise<void> {
    const s = this.sinks.get(sink);
    this.sinks.delete(sink);
    if (!s || !ok || s.got > this.cap || (s.total > 0 && s.got !== s.total)) return this.chain;
    this.queued.push({ key: s.key, blob: new Blob(s.chunks as BlobPart[]) });
    // One write per image took ~300 ms each while downloads ran (and 3 ms once they stopped), so images showed
    // seconds after their bytes were here: the ones that arrive meanwhile wait for the next write together.
    this.flush ??= this.chain = this.chain.then(async () => {
      const items = this.queued;
      this.queued = [];
      this.flush = null;
      const stored = await this.putAll(items);
      if (!stored.length) return;
      // The blobs are stored now: an evict error leaves the store over budget until the next evict.
      try { await this.evict(stored); } catch (e) { this.evictError ??= e; }
    });
    return this.flush;
  }

  /** Writes several downloads in one transaction; when that fails, one by one so a bad blob drops only itself. */
  private async putAll(items: { key: string; blob: Blob }[]): Promise<string[]> {
    try {
      const metas = await putBlobEntries(this.db, items, this.now);
      items.forEach((it, n) => this.index.set(it.key, metas[n]));
      return items.map((i) => i.key);
    } catch (e) {
      if (items.length === 1) {
        this.lastError ??= e; // quota or closed db: the blob is simply not cached
        return [];
      }
    }
    const stored: string[] = [];
    for (const it of items) stored.push(...(await this.putAll([it])));
    return stored;
  }

  /**
   * `Host.blobPut`: the index only changes when the blob is already stored; otherwise it is stored first.
   * Rejects with `StorageQuotaError` when the browser is full; nothing is left behind then.
   */
  async put(board: string, hash: string, data: Blob | Uint8Array): Promise<void> {
    const key = blobKey(board, hash);
    const size = data instanceof Blob ? data.size : data.length;
    if (size > this.cap) {
      this.tooLarge.add(hash);
      throw new Error('too-large'); // a code: the core shows its own text
    }
    this.provisional.add(hash);
    const run = this.chain.then(async () => {
      if (this.index.has(key)) return; // already stored: nothing to write
      try {
        this.index.set(key, await putBlobEntry(this.db, board, hash, data, this.now));
        await this.evict(key);
      } catch (e) {
        this.lastError ??= e;
        throw e;
      }
    });
    this.chain = run.catch(() => {});
    return run;
  }

  /** Fire-and-forget form for `Host.blobPut`; failures go to `onError`. */
  putAndForget(board: string, hash: string, bytes: Uint8Array): void {
    const key = blobKey(board, hash);
    if (this.index.has(key)) {
      this.provisional.add(hash);
      return;
    }
    this.put(board, hash, bytes.slice()).catch((e) => this.onError?.(hash, e));
  }

  /** A blob written by another connection (the media worker through `putBlobEntry`): learn about it. */
  adopt(board: string, hash: string, size: number): void {
    const key = blobKey(board, hash);
    if (!this.index.has(key)) this.index.set(key, { size, lastUsed: this.now() });
    this.provisional.add(hash);
    this.chain = this.chain.then(async () => {
      try { await this.evict(key); } catch { /* the next close or setPinned evicts again */ }
    });
  }

  /** `Host.blobRead`: `length` bytes from `offset` by `Blob.slice`, `null` when not stored. Short at the end. */
  async readRange(board: string, hash: string, offset: number, length: number): Promise<Uint8Array | null> {
    const blob = await this.readBlob(board, hash, offset === 0);
    if (!blob) return null;
    return new Uint8Array(await blob.slice(offset, offset + length).arrayBuffer());
  }

  /** Replaces the pinned set (hashes of `App.pending().uploads`); persisted. Unpinned blobs may be evicted again. */
  async setPinned(hashes: Iterable<string>): Promise<void> {
    this.pinned = new Set(hashes);
    this.provisional.clear();
    const tx = this.db.transaction('meta', 'readwrite');
    tx.objectStore('meta').put([...this.pinned], PINNED_KEY);
    await done(tx);
    await this.evict();
  }

  isPinned(hash: string): boolean {
    return this.pinned.has(hash) || this.provisional.has(hash);
  }

  /** Resolves when all closes have been stored. */
  settled(): Promise<void> {
    return this.chain;
  }

  // ---- reads and LRU ----

  async read(board: string, hash: string): Promise<Blob | undefined> {
    return this.readBlob(board, hash, true);
  }

  private async readBlob(board: string, hash: string, shouldTouch: boolean): Promise<Blob | undefined> {
    const key = blobKey(board, hash);
    const m = this.index.get(key);
    if (!m) return undefined;
    const v = await getOne<Blob | ArrayBuffer>(this.db, 'blobs', key);
    if (!v) return undefined;
    if (shouldTouch) this.touch(key, m);
    return v instanceof Blob ? v : new Blob([v]);
  }

  /** A stored original by its content hash, from whichever board has it (blobs are content-addressed). */
  async readAny(hash: string): Promise<Blob | undefined> {
    for (const key of this.index.keys()) {
      const slash = key.lastIndexOf('/');
      if (key.slice(slash + 1) === hash) return this.read(key.slice(0, slash), hash);
    }
    return undefined;
  }

  private touch(key: string, m: BlobMeta): void {
    m.lastUsed = this.now();
    this.chain = this.chain.then(async () => {
      try {
        const tx = this.db.transaction('meta', 'readwrite');
        tx.objectStore('meta').put({ ...m }, metaKey(key));
        await done(tx);
      } catch { /* ignore */ }
    });
  }

  totalBytes(): number {
    let n = 0;
    for (const m of this.index.values()) n += m.size;
    return n;
  }

  /** Removes least recently used originals until under budget. `keep` is never evicted. Mips stay. */
  async evict(keep?: string | string[]): Promise<string[]> {
    const budget = await this.budget();
    let total = this.totalBytes();
    if (total <= budget) return [];
    const kept = new Set(keep === undefined ? [] : [keep].flat());
    const order = [...this.index.entries()]
      .filter(([k]) => !kept.has(k) && !this.isPinned(splitKey(k)[1]))
      .sort((a, b) => a[1].lastUsed - b[1].lastUsed);
    const gone: string[] = [];
    for (const [k, m] of order) {
      if (total <= budget) break;
      gone.push(k);
      total -= m.size;
    }
    if (gone.length) {
      const tx = this.db.transaction(['blobs', 'meta'], 'readwrite');
      for (const k of gone) {
        tx.objectStore('blobs').delete(k);
        tx.objectStore('meta').delete(metaKey(k));
      }
      await done(tx);
      for (const k of gone) this.index.delete(k);
    }
    return gone;
  }

  // ---- mips: WebP levels by `hash@side`, kept across evictions ----

  async putMip(hash: string, side: number, data: Blob | Uint8Array): Promise<void> {
    const tx = this.db.transaction('mips', 'readwrite');
    tx.objectStore('mips').put(data, `${hash}@${side}`);
    await done(tx);
  }

  async getMip(hash: string, side: number): Promise<Blob | Uint8Array | undefined> {
    return getOne(this.db, 'mips', `${hash}@${side}`);
  }
}
