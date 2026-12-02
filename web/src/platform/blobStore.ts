// BlobStore: originals as `Blob` in `blobs`, LRU bookkeeping in `meta`, mips in `mips`.
// Spec 6.4: caps, eviction, persist(), estimate(). Fidelity plan (2026-12-01): only unreplicated originals are pinned
// (per board: `pending().uploads` plus fresh imports); under pressure derived mips go first, then replicated originals
// by LRU. An original is never replaced by a mip: `readOriginal` reads it here or asks the core for it.
import { done, getOne, readAll, req } from './db';

const MB = 1024 * 1024;
export interface BlobPolicy {
  phone: boolean;
  /** Override for tests. */
  budgetBytes?: number;
  maxBlobBytes?: number;
}
export interface BlobMeta { size: number; lastUsed: number }

/** Keeper's wire cap (`crates/miref-keeper/src/limits.rs` `max_blob_bytes`): a bigger upload could never be sent. */
export const KEEPER_MAX_BLOB_BYTES = 256 * MB;
export const maxBlobBytes = (phone: boolean) => (phone ? 64 * MB : KEEPER_MAX_BLOB_BYTES);
export const baseBudget = (phone: boolean) => (phone ? 500 : 2048) * MB;
/** Budget never above half of the browser quota. */
export const effectiveBudget = (phone: boolean, quota: number | undefined) => {
  const b = baseBudget(phone);
  return quota && quota > 0 ? Math.min(b, Math.floor(quota / 2)) : b;
};

const blobKey = (board: string, hash: string) => `${board}/${hash}`;
const metaKey = (key: string) => `blob:${key}`;
const mipMetaKey = (key: string) => `mip:${key}`;
const splitKey = (key: string): [string, string] => {
  const i = key.lastIndexOf('/');
  return [key.slice(0, i), key.slice(i + 1)];
};
const PINNED_KEY = 'pinned';
const QUOTA_TTL_MS = 60_000;
/** A new import stays pinned this long even when `pending().uploads` does not list it yet (the core primes later). */
const FRESH_PIN_MS = 60_000;
/** Default bound of `readOriginal` while the core fetches a missing original. */
const ORIGINAL_WAIT_MS = 30_000;

/** Why `readOriginal` gave no original: never answered with a mip or another board's copy. */
export type OriginalReadCode = 'timeout' | 'failed' | 'corrupt' | 'too-large' | 'closed' | 'unavailable';
export class OriginalReadError extends Error {
  constructor(readonly code: OriginalReadCode) {
    super(code);
    this.name = 'OriginalReadError';
  }
}

interface Waiter { promise: Promise<Blob>; resolve(b: Blob): void; reject(e: OriginalReadError): void; timer: ReturnType<typeof setTimeout> }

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
  /** Mip levels (`hash@side`) with their sizes: counted in the budget and reclaimed before any original. */
  private mipIndex = new Map<string, BlobMeta>();
  /** Per board, hashes no peer has yet (`pending().uploads` and new imports): eviction skips them. Kept in `meta`. */
  private pins = new Map<string, Set<string>>();
  /** New imports (`put`, `adopt`) by key and when: pinned for `FRESH_PIN_MS` whatever `setPinned` says meanwhile. */
  private fresh = new Map<string, number>();
  /** `readOriginal` calls waiting for the core to bring an original, one per `board/hash`. */
  private waiters = new Map<string, Waiter>();
  /** Asks the core for a missing original of a board (`App.requestBlob`); wired by the app. */
  requestBlob: ((board: string, hash: string) => void) | null = null;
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
    const mipKeys = await req(db.transaction('mips', 'readonly').objectStore('mips').getAllKeys());
    for (const k of mipKeys) {
      const key = String(k);
      let m = meta.get(mipMetaKey(key)) as BlobMeta | undefined;
      if (!m) { // mips stored before they were counted: learn their size once
        const v = await getOne<Blob | Uint8Array | ArrayBuffer>(db, 'mips', key);
        m = { size: v instanceof Blob ? v.size : v?.byteLength ?? 0, lastUsed: 0 };
      }
      s.mipIndex.set(key, m);
    }
    const pins = meta.get(PINNED_KEY) as unknown;
    if (Array.isArray(pins)) {
      // Before pins were per board: keep each hash pinned on every board that has it, until that board's setPinned.
      const legacy = new Set(pins.map(String));
      for (const key of s.index.keys()) {
        const [board, hash] = splitKey(key);
        if (legacy.has(hash)) s.pinSet(board).add(hash);
      }
    } else if (pins && typeof pins === 'object') {
      for (const [board, hashes] of Object.entries(pins as Record<string, unknown>)) {
        if (Array.isArray(hashes) && hashes.length) s.pins.set(board, new Set(hashes.map(String)));
      }
    }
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
      this.failWaiter(key, 'too-large');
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
      if (got > this.cap) this.tooLarge.add(splitKey(s.key)[1]);
      this.failWaiter(s.key, got > this.cap ? 'too-large' : 'failed');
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
    if (!s || !ok || s.got > this.cap || (s.total > 0 && s.got !== s.total)) {
      if (s) this.failWaiter(s.key, 'failed'); // a bad hash or a broken transfer: no original came
      return this.chain;
    }
    this.queued.push({ key: s.key, blob: new Blob(s.chunks as BlobPart[]) });
    // One write per image took ~300 ms each while downloads ran (and 3 ms once they stopped), so images showed
    // seconds after their bytes were here: the ones that arrive meanwhile wait for the next write together.
    this.flush ??= this.chain = this.chain.then(async () => {
      const items = this.queued;
      this.queued = [];
      this.flush = null;
      const stored = await this.putAll(items);
      for (const it of items) if (!stored.includes(it.key)) this.failWaiter(it.key, 'failed');
      this.settleWaiters(stored);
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
    const run = this.chain.then(async () => {
      if (this.index.has(key)) {
        await this.pinFresh(board, hash); // already stored: nothing to write
        return;
      }
      // IndexedDB's commit is the authority: on a quota error nothing is indexed, pinned or evicted.
      try {
        this.index.set(key, await putBlobEntry(this.db, board, hash, data, this.now));
      } catch (e) {
        this.lastError ??= e;
        throw e;
      }
      await this.pinFresh(board, hash);
      this.settleWaiters([key]);
      try { await this.evict(key); } catch (e) { this.evictError ??= e; }
    });
    this.chain = run.catch(() => {});
    return run;
  }

  /** Fire-and-forget form for `Host.blobPut`; failures go to `onError`. */
  putAndForget(board: string, hash: string, bytes: Uint8Array): void {
    const key = blobKey(board, hash);
    if (this.index.has(key)) {
      this.chain = this.chain.then(() => this.pinFresh(board, hash)).catch(() => {});
      return;
    }
    this.put(board, hash, bytes.slice()).catch((e) => this.onError?.(hash, e));
  }

  /**
   * A blob written by another connection (the media worker through `putBlobEntry`): learn about it.
   * `pin: false` when it will never be placed (the user left its board meanwhile): only indexed, so it can go.
   */
  adopt(board: string, hash: string, size: number, pin = true): void {
    const key = blobKey(board, hash);
    this.index.set(key, { size, lastUsed: this.now() });
    if (pin) {
      this.fresh.set(key, this.now());
      this.pinSet(board).add(hash);
    }
    this.settleWaiters([key]);
    this.chain = this.chain.then(async () => {
      try {
        await this.savePins();
        await this.evict(pin ? key : undefined);
      } catch { /* the next close or setPinned evicts again */ }
    });
  }

  /** `Host.blobRead`: `length` bytes from `offset` by `Blob.slice`, `null` when not stored. Short at the end. */
  async readRange(board: string, hash: string, offset: number, length: number): Promise<Uint8Array | null> {
    const blob = await this.readBlob(board, hash, offset === 0);
    if (!blob) return null;
    return new Uint8Array(await blob.slice(offset, offset + length).arrayBuffer());
  }

  /**
   * Replaces one board's pins (its `App.pending().uploads`); persisted. Other boards keep theirs, so switching boards
   * never unpins an unsent upload. Imports newer than `FRESH_PIN_MS` stay pinned. Unpinned blobs may be evicted again.
   */
  async setPinned(board: string, hashes: Iterable<string>): Promise<void> {
    const next = new Set(hashes);
    const t = this.now();
    for (const [key, at] of this.fresh) {
      const [b, h] = splitKey(key);
      if (b !== board) continue;
      if (t - at < FRESH_PIN_MS && t >= at) next.add(h);
      else this.fresh.delete(key);
    }
    if (next.size) this.pins.set(board, next);
    else this.pins.delete(board);
    await this.savePins();
    await this.evict();
  }

  isPinned(board: string, hash: string): boolean {
    return this.pins.get(board)?.has(hash) ?? false;
  }

  private pinSet(board: string): Set<string> {
    let set = this.pins.get(board);
    if (!set) this.pins.set(board, (set = new Set()));
    return set;
  }

  private async pinFresh(board: string, hash: string): Promise<void> {
    this.fresh.set(blobKey(board, hash), this.now());
    const set = this.pinSet(board);
    if (set.has(hash)) return;
    set.add(hash);
    await this.savePins();
  }

  private async savePins(): Promise<void> {
    const all: Record<string, string[]> = {};
    for (const [board, set] of this.pins) if (set.size) all[board] = [...set];
    const tx = this.db.transaction('meta', 'readwrite');
    tx.objectStore('meta').put(all, PINNED_KEY);
    await done(tx);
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

  /**
   * The original of `hash` on `board`, never a mip and never another board's copy. When it is not here (evicted, not
   * downloaded yet) `requestBlob` asks the core for it and the call waits, at most `timeoutMs`, until it is stored and
   * its size checks out. Concurrent calls for one blob share one request. `type` (the sniffed MIME) labels the Blob.
   * Rejects with `OriginalReadError`.
   */
  async readOriginal(board: string, hash: string, opts: { timeoutMs?: number; type?: string } = {}): Promise<Blob> {
    // Concurrent callers share one read: each labels the Blob with its own type.
    const blob = await this.readShared(board, hash, opts);
    return opts.type && blob.type !== opts.type ? new Blob([blob], { type: opts.type }) : blob;
  }

  private async readShared(board: string, hash: string, opts: { timeoutMs?: number }): Promise<Blob> {
    const key = blobKey(board, hash);
    const pending = this.waiters.get(key);
    if (pending) return pending.promise;
    // A legacy boardless copy (`/<hash>`) counts as this board's: the core's `has` says so too, so it never fetches it.
    for (const k of board ? [key, blobKey('', hash)] : [key]) {
      if (!this.index.has(k)) continue;
      const got = await this.verified(k);
      if (got) return got;
      await this.drop(k); // unreadable or wrong size: fetch it again
    }
    if (this.tooLarge.has(hash)) throw new OriginalReadError('too-large');
    const again = this.waiters.get(key); // another call started waiting meanwhile
    if (again) return again.promise;
    const ask = this.requestBlob;
    if (!ask) throw new OriginalReadError('unavailable');
    let resolve!: (b: Blob) => void, reject!: (e: OriginalReadError) => void;
    const promise = new Promise<Blob>((res, rej) => { resolve = res; reject = rej; });
    const timer = setTimeout(() => this.failWaiter(key, 'timeout'), opts.timeoutMs ?? ORIGINAL_WAIT_MS);
    this.waiters.set(key, { promise, resolve, reject, timer });
    try {
      ask(board, hash);
    } catch {
      this.failWaiter(key, 'unavailable');
    }
    return promise;
  }

  /** Rejects every waiting `readOriginal` (the page or board closes). */
  dispose(): void {
    for (const key of [...this.waiters.keys()]) this.failWaiter(key, 'closed');
  }

  private failWaiter(key: string, code: OriginalReadCode): void {
    const w = this.waiters.get(key);
    if (!w) return;
    this.waiters.delete(key);
    clearTimeout(w.timer);
    w.reject(new OriginalReadError(code));
  }

  private settleWaiters(keys: string[]): void {
    for (const key of keys) {
      const w = this.waiters.get(key);
      if (!w) continue;
      this.waiters.delete(key);
      clearTimeout(w.timer);
      void this.verified(key).then(
        (b) => (b ? w.resolve(b) : w.reject(new OriginalReadError('corrupt'))),
        () => w.reject(new OriginalReadError('failed')),
      );
    }
  }

  /** The stored Blob when it is there and has the size its entry says; undefined otherwise. */
  private async verified(key: string): Promise<Blob | undefined> {
    const m = this.index.get(key);
    if (!m) return undefined;
    const v = await getOne<Blob | ArrayBuffer>(this.db, 'blobs', key);
    if (!v) return undefined;
    const blob = v instanceof Blob ? v : new Blob([v]);
    if (m.size > 0 && blob.size !== m.size) return undefined;
    this.touch(key, m);
    return blob;
  }

  private async drop(key: string): Promise<void> {
    this.index.delete(key);
    const tx = this.db.transaction(['blobs', 'meta'], 'readwrite');
    tx.objectStore('blobs').delete(key);
    tx.objectStore('meta').delete(metaKey(key));
    await done(tx);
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

  /** Bytes of originals and mips: what the budget counts. */
  totalBytes(): number {
    let n = 0;
    for (const m of this.index.values()) n += m.size;
    for (const m of this.mipIndex.values()) n += m.size;
    return n;
  }

  /**
   * Back under budget: least recently used mips first (they can be made again), then least recently used originals a
   * peer or Keeper has. Pinned originals (unsent uploads, fresh imports) and `keep` are never evicted. Returns the
   * original keys removed.
   */
  async evict(keep?: string | string[]): Promise<string[]> {
    const budget = await this.budget();
    let total = this.totalBytes();
    if (total <= budget) return [];
    const lru = (m: Map<string, BlobMeta>) => [...m.entries()].sort((a, b) => a[1].lastUsed - b[1].lastUsed);
    const mips: string[] = [];
    for (const [k, m] of lru(this.mipIndex)) {
      if (total <= budget) break;
      mips.push(k);
      total -= m.size;
    }
    const kept = new Set(keep === undefined ? [] : [keep].flat());
    const gone: string[] = [];
    for (const [k, m] of lru(this.index)) {
      if (total <= budget) break;
      if (kept.has(k) || this.isPinned(...splitKey(k))) continue;
      gone.push(k);
      total -= m.size;
    }
    if (mips.length || gone.length) {
      const tx = this.db.transaction(['blobs', 'meta', 'mips'], 'readwrite');
      for (const k of mips) {
        tx.objectStore('mips').delete(k);
        tx.objectStore('meta').delete(mipMetaKey(k));
      }
      for (const k of gone) {
        tx.objectStore('blobs').delete(k);
        tx.objectStore('meta').delete(metaKey(k));
      }
      await done(tx);
      for (const k of mips) this.mipIndex.delete(k);
      for (const k of gone) this.index.delete(k);
    }
    return gone;
  }

  // ---- mips: WebP levels by `hash@side`, derived, the first to go under pressure ----

  async putMip(hash: string, side: number, data: Blob | Uint8Array): Promise<void> {
    const key = `${hash}@${side}`;
    const m: BlobMeta = { size: data instanceof Blob ? data.size : data.byteLength, lastUsed: this.now() };
    const tx = this.db.transaction(['mips', 'meta'], 'readwrite');
    tx.objectStore('mips').put(data, key);
    tx.objectStore('meta').put(m, mipMetaKey(key));
    await done(tx);
    this.mipIndex.set(key, m);
    this.chain = this.chain.then(async () => {
      try { await this.evict(); } catch (e) { this.evictError ??= e; }
    });
  }

  async getMip(hash: string, side: number): Promise<Blob | Uint8Array | undefined> {
    const key = `${hash}@${side}`;
    const m = this.mipIndex.get(key);
    if (m) m.lastUsed = this.now(); // in memory only: a write per texture load is not worth it
    return getOne(this.db, 'mips', key);
  }
}
