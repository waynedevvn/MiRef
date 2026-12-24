import 'fake-indexeddb/auto';
import { IDBFactory } from 'fake-indexeddb';
import { beforeEach, describe, expect, it } from 'vitest';
import { mediaLimits } from '../../src/app/edit';
import { BlobStore, FileStore, KeyStore, KEEPER_MAX_BLOB_BYTES, OriginalReadError, StorageQuotaError, openDb } from '../../src/platform';
import { putBlobFromWorker } from '../../src/platform/worker';

let factory: IDBFactory;
beforeEach(() => { factory = new IDBFactory(); });

const bytes = (n: number, seed = 1) => Uint8Array.from({ length: n }, (_, i) => (i * 31 + seed) & 255);

describe('FileStore', () => {
  it('round-trips and survives a reload, with removal', async () => {
    let db = await openDb(factory);
    const fs = await FileStore.load(db);
    fs.write('doc', new Uint8Array([1, 2, 3]));
    fs.write('settings', new Uint8Array([9]));
    fs.write('settings', null);
    expect(fs.get('doc')).toEqual(new Uint8Array([1, 2, 3]));
    await fs.flush();
    db.close();
    db = await openDb(factory);
    const again = await FileStore.load(db);
    expect([...again.snapshot().keys()]).toEqual(['doc']);
    expect(again.get('doc')).toEqual(new Uint8Array([1, 2, 3]));
  });

  it('flush hands every pending write to IndexedDB at once (pagehide) and keeps dirty until oncomplete', async () => {
    let db = await openDb(factory);
    let txs = 0;
    const realTx = db.transaction.bind(db);
    db.transaction = ((names: string | string[], mode?: IDBTransactionMode) => {
      if (mode === 'readwrite') txs++;
      return realTx(names, mode);
    }) as typeof db.transaction;
    const fs = await FileStore.load(db);
    for (let i = 0; i < 20; i++) fs.write(`f${i}`, new Uint8Array([i]));
    expect(fs.pendingWrites).toBe(20);
    const stored = fs.flush(); // synchronous hand-off, but dirty stays until oncomplete
    expect(txs).toBe(1);
    expect(fs.pendingWrites).toBe(20);
    await stored;
    expect(fs.pendingWrites).toBe(0);
    db.close();
    db = await openDb(factory);
    expect((await FileStore.load(db)).snapshot().size).toBe(20);
  });

  it('keeps dirty entries on transaction abort and retries them on the next flush', async () => {
    let db = await openDb(factory);
    const realTx = db.transaction.bind(db);
    let failNext = true;
    db.transaction = ((names: string | string[], mode?: IDBTransactionMode) => {
      const tx = realTx(names, mode);
      if (mode === 'readwrite' && failNext) {
        failNext = false;
        const os = tx.objectStore.bind(tx);
        tx.objectStore = ((n: string) => {
          const o = os(n);
          const put = o.put.bind(o);
          o.put = (v: unknown, k?: IDBValidKey) => {
            const req = put(v, k);
            tx.abort();
            return req;
          };
          return o;
        }) as typeof tx.objectStore;
      }
      return tx;
    }) as typeof db.transaction;
    const fs = await FileStore.load(db);
    fs.write('keep', new Uint8Array([42]));
    fs.write('gone', new Uint8Array([7]));
    fs.write('gone', null);
    await fs.flush();
    expect(fs.lastError).toBeTruthy();
    expect(fs.pendingWrites).toBe(2);

    // Retry on the next flush commits both the put and the delete.
    await fs.flush();
    expect(fs.pendingWrites).toBe(0);
    db.close();
    db = await openDb(factory);
    const again = await FileStore.load(db);
    expect(again.get('keep')).toEqual(new Uint8Array([42]));
    expect(again.get('gone')).toBeUndefined();
  });

  it('keeps dirty entries on synchronous throw and preserves newer writes during an abort', async () => {
    let db = await openDb(factory);
    const realTx = db.transaction.bind(db);
    let modeFail: 'throw' | 'abort' | 'ok' = 'throw';
    db.transaction = ((names: string | string[], mode?: IDBTransactionMode) => {
      if (mode === 'readwrite' && modeFail === 'throw') {
        throw new DOMException('closed', 'InvalidStateError');
      }
      const tx = realTx(names, mode);
      if (mode === 'readwrite' && modeFail === 'abort') {
        modeFail = 'ok';
        queueMicrotask(() => { try { tx.abort(); } catch { /* already done */ } });
      }
      return tx;
    }) as typeof db.transaction;
    const fs = await FileStore.load(db);
    fs.write('doc', new Uint8Array([1]));
    await fs.flush(); // also lets the scheduled microtask from write() hit 'throw'
    expect(fs.pendingWrites).toBe(1);

    // Start an aborting flush for v1, then overwrite with v2 before it settles.
    modeFail = 'abort';
    const first = fs.flush();
    fs.write('doc', new Uint8Array([2]));
    await first;
    expect(fs.pendingWrites).toBe(1);
    await fs.flush();
    expect(fs.pendingWrites).toBe(0);
    db.close();
    db = await openDb(factory);
    expect((await FileStore.load(db)).get('doc')).toEqual(new Uint8Array([2]));
  });

  it('writes behind on its own, latest value wins', async () => {
    let db = await openDb(factory);
    const fs = await FileStore.load(db);
    fs.write('a', new Uint8Array([1]));
    fs.write('a', new Uint8Array([2]));
    await Promise.resolve();
    await fs.flush();
    db.close();
    db = await openDb(factory);
    expect((await FileStore.load(db)).get('a')).toEqual(new Uint8Array([2]));
  });
});

describe('BlobStore', () => {
  it('stores a 5 MB blob written in chunks and reads it back', { timeout: 30000 }, async () => {
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false });
    const data = bytes(5 * 1024 * 1024);
    const sink = bs.open('b', 'h1', data.length);
    expect(bs.has('b', 'h1')).toBe(false);
    for (let i = 0; i < data.length; i += 65536) bs.write(sink, data.subarray(i, i + 65536));
    await bs.close(sink, true);
    expect(bs.has('b', 'h1')).toBe(true);
    const blob = await bs.read('b', 'h1');
    expect(Buffer.from(await blob!.arrayBuffer()).equals(Buffer.from(data))).toBe(true);
    // survives reload
    db.close();
    const bs2 = await BlobStore.load(await openDb(factory), { phone: false });
    expect(bs2.has('b', 'h1')).toBe(true);
  });

  it('stores downloads that end together in one write and asks the quota once', async () => {
    const db = await openDb(factory);
    const writes = { n: 0 }, tx = db.transaction.bind(db);
    db.transaction = ((names: string | string[], mode?: IDBTransactionMode) => {
      if (mode === 'readwrite' && [names].flat().includes('blobs')) writes.n++;
      return tx(names, mode);
    }) as typeof db.transaction;
    const asked = { n: 0 };
    Object.defineProperty(navigator, 'storage', { configurable: true, value: { estimate: async () => { asked.n++; return { quota: 1e12 }; } } });
    try {
      const bs = await BlobStore.load(db, { phone: false });
      const closes = ['x', 'y', 'z'].map((h) => {
        const s = bs.open('b', h, 10);
        bs.write(s, bytes(10));
        return bs.close(s, true);
      });
      await Promise.all(closes);
      expect(['x', 'y', 'z'].every((h) => bs.has('b', h))).toBe(true);
      expect(writes.n).toBe(1);
      const s = bs.open('b', 'w', 10);
      bs.write(s, bytes(10));
      await bs.close(s, true);
      expect(writes.n).toBe(2);
      expect(asked.n).toBe(1);
    } finally {
      delete (navigator as { storage?: unknown }).storage;
    }
  });

  it('a bad blob in a batch drops only itself; an evict error is not a storage error', async () => {
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false });
    const real = db.transaction.bind(db);
    db.transaction = ((names: string | string[], mode?: IDBTransactionMode) => {
      const tx = real(names as string[], mode);
      if (mode === 'readwrite') {
        const os = tx.objectStore.bind(tx);
        tx.objectStore = ((n: string) => {
          const o = os(n);
          const put = o.put.bind(o);
          if (n === 'blobs') o.put = (v: unknown, k?: IDBValidKey) => { if (k === 'b/bad') { tx.abort(); throw new DOMException('bad', 'DataError'); } return put(v, k); };
          return o;
        }) as typeof tx.objectStore;
      }
      return tx;
    }) as typeof db.transaction;
    bs.evict = async () => { throw new Error('evict'); };
    await Promise.all(['a', 'bad', 'c'].map((h) => {
      const s = bs.open('b', h, 10);
      bs.write(s, bytes(10));
      return bs.close(s, true);
    }));
    expect(['a', 'bad', 'c'].map((h) => bs.has('b', h))).toEqual([true, false, true]);
    expect((bs.lastError as DOMException).name).toBe('DataError');
    expect((bs.evictError as Error).message).toBe('evict');
  });

  it('refuses blobs over the cap', async () => {
    const bs = await BlobStore.load(await openDb(factory), { phone: true });
    expect(bs.open('b', 'big', 65 * 1024 * 1024)).toBe(-1);
    expect(bs.tooLarge.has('big')).toBe(true);
    expect(bs.open('b', 'ok', 64 * 1024 * 1024)).toBeGreaterThan(0);
  });

  it('blobWrite fails on an unknown sink, past the cap or past the total; a short blob is not stored', async () => {
    const bs = await BlobStore.load(await openDb(factory), { phone: false, maxBlobBytes: 1000 });
    expect(bs.write(999, bytes(10))).toBe(false);
    const s = bs.open('b', 'over', 900);
    expect(bs.write(s, bytes(900))).toBe(true);
    expect(bs.write(s, bytes(200))).toBe(false); // over the cap and the total
    expect(bs.tooLarge.has('over')).toBe(true);
    await bs.close(s, true);
    expect(bs.has('b', 'over')).toBe(false);
    const short = bs.open('b', 'short', 500);
    expect(bs.write(short, bytes(400))).toBe(true);
    await bs.close(short, true);
    expect(bs.has('b', 'short')).toBe(false);
    const full = bs.open('b', 'full', 500);
    expect(bs.write(full, bytes(500))).toBe(true);
    await bs.close(full, true);
    expect(bs.has('b', 'full')).toBe(true);
  });

  it('under pressure drops mips first, then the least recently used replicated original', async () => {
    let t = 0;
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false, budgetBytes: 3200 }, () => ++t);
    for (const h of ['a', 'b', 'c']) {
      const s = bs.open('b', h, 1000);
      bs.write(s, bytes(1000));
      await bs.close(s, true);
    }
    await bs.putMip('a', 256, bytes(100));
    await bs.putMip('b', 256, bytes(100));
    await bs.getMip('a', 256); // b's mip is now the oldest
    await bs.settled();
    // 3000 + 200 fits; one more mip passes the budget: only the oldest mip goes, every original stays
    await bs.putMip('c', 256, bytes(100));
    await bs.settled();
    expect(await bs.getMip('b', 256)).toBeUndefined();
    expect(await bs.getMip('a', 256)).toBeDefined();
    expect(['a', 'b', 'c'].every((h) => bs.has('b', h))).toBe(true);
    // a fourth original: all mips go before the oldest original does
    await bs.read('b', 'a'); // a is newer than b now
    const s = bs.open('b', 'd', 1000);
    bs.write(s, bytes(1000));
    await bs.close(s, true);
    expect(await bs.getMip('a', 256)).toBeUndefined();
    expect(await bs.getMip('c', 256)).toBeUndefined();
    expect(['a', 'b', 'c', 'd'].map((h) => bs.has('b', h))).toEqual([true, false, true, true]);
    // mip sizes are counted after a reload too
    await bs.putMip('d', 256, bytes(100));
    const again = await BlobStore.load(await openDb(factory), { phone: false, budgetBytes: 3200 });
    expect(again.totalBytes()).toBe(3100);
  });

  it('caps blobs and desktop imports at Keeper\'s 256 MiB', async () => {
    expect(KEEPER_MAX_BLOB_BYTES).toBe(256 * 1024 * 1024);
    expect(mediaLimits(false)!.maxFileBytes).toBe(KEEPER_MAX_BLOB_BYTES);
    const bs = await BlobStore.load(await openDb(factory), { phone: false });
    expect(bs.open('b', 'edge', KEEPER_MAX_BLOB_BYTES)).toBeGreaterThan(0);
    expect(bs.open('b', 'over', KEEPER_MAX_BLOB_BYTES + 1)).toBe(-1);
    expect(bs.tooLarge.has('over')).toBe(true);
    // phones import no more than their store keeps
    expect(mediaLimits(true)!.maxFileBytes).toBe(64 * 1024 * 1024);
  });
});

describe('BlobStore editing', () => {
  it('puts a 5 MB blob (worker-style) and reads it back in 256 KB slices', { timeout: 30000 }, async () => {
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false });
    const data = bytes(5 * 1024 * 1024, 3);
    const size = await putBlobFromWorker('b', 'w', new Blob([data as BlobPart]), factory);
    expect(bs.has('b', 'w')).toBe(false);
    bs.adopt('b', 'w', size);
    const out = new Uint8Array(data.length);
    for (let o = 0; o < data.length; o += 256 * 1024) {
      const part = await bs.readRange('b', 'w', o, 256 * 1024);
      expect(part!.length).toBe(256 * 1024);
      out.set(part!, o);
    }
    expect(Buffer.from(out).equals(Buffer.from(data))).toBe(true);
    expect((await bs.readRange('b', 'w', data.length - 10, 100))!.length).toBe(10);
    expect(await bs.readRange('b', 'nope', 0, 1)).toBeNull();
    // a put of a blob already stored writes nothing and keeps the index
    await bs.put('b', 'w', new Uint8Array([1]));
    expect((await bs.read('b', 'w'))!.size).toBe(data.length);
  });

  it('pins unsent uploads per board: a board switch or a reload never unpins another board', async () => {
    let t = 0;
    const now = () => ++t;
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false, budgetBytes: 2500 }, now);
    await bs.setPinned('A', ['a']);
    for (const h of ['a', 'b', 'c']) await bs.put('A', h, bytes(1000));
    expect(bs.has('A', 'b')).toBe(true); // fresh imports stay pinned, even over budget
    t += 61_000;
    await bs.setPinned('A', ['a']);
    expect(['a', 'b', 'c'].map((h) => bs.has('A', h))).toEqual([true, false, true]); // a is oldest, but unsent
    await bs.setPinned('B', []); // the user opens board B
    await bs.put('B', 'x', bytes(1000));
    t += 61_000;
    await bs.setPinned('B', []);
    expect(bs.has('A', 'a')).toBe(true);
    expect(bs.has('A', 'c')).toBe(false); // replicated: the oldest that may go
    const bs2 = await BlobStore.load(await openDb(factory), { phone: false, budgetBytes: 1500 }, now);
    expect(bs2.isPinned('A', 'a')).toBe(true);
    expect(bs2.isPinned('B', 'a')).toBe(false);
    await bs2.setPinned('B', []);
    expect(bs2.has('B', 'x')).toBe(false);
    expect(bs2.has('A', 'a')).toBe(true);
    await bs2.setPinned('A', []);
    expect(bs2.isPinned('A', 'a')).toBe(false);
  });

  it('a fresh adopted import stays pinned before the core lists it, then may go', async () => {
    let t = 0;
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false, budgetBytes: 2500 }, () => ++t);
    for (const h of ['x', 'y']) await bs.put('b', h, bytes(1000));
    t += 61_000;
    await bs.setPinned('b', []);
    const size = await putBlobFromWorker('b', 'u', new Blob([bytes(1000) as BlobPart]), factory);
    bs.adopt('b', 'u', size);
    await bs.settled();
    expect(bs.has('b', 'x')).toBe(false); // adopt evicted the oldest
    await bs.setPinned('b', []); // pending().uploads does not list u yet
    expect(bs.isPinned('b', 'u')).toBe(true);
    await bs.read('b', 'y'); // viewing makes y more recent than the upload
    const sink = bs.open('b', 'z', 1000);
    bs.write(sink, bytes(1000));
    await bs.close(sink, true);
    expect(bs.has('b', 'u')).toBe(true); // a peer download does not evict the unsent upload
    expect(bs.has('b', 'z')).toBe(true);
    t += 61_000;
    await bs.setPinned('b', []);
    expect(bs.isPinned('b', 'u')).toBe(false);
  });

  it('reads a pin list from before pins were per board as pins on every board holding the hash', async () => {
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false });
    for (const [b, h] of [['A', 'h'], ['B', 'h'], ['A', 'k']]) await bs.put(b, h, bytes(10));
    const tx = db.transaction('meta', 'readwrite');
    tx.objectStore('meta').put(['h'], 'pinned');
    await new Promise((r) => { tx.oncomplete = r; });
    const again = await BlobStore.load(await openDb(factory), { phone: false });
    expect([again.isPinned('A', 'h'), again.isPinned('B', 'h'), again.isPinned('A', 'k')]).toEqual([true, true, false]);
  });

  it('a quota error rejects and leaves no half entry', async () => {
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false });
    const real = db.transaction.bind(db);
    let fail = true;
    db.transaction = ((names: string | string[], mode?: IDBTransactionMode) => {
      const tx = real(names as string[], mode);
      if (fail && mode === 'readwrite') {
        const os = tx.objectStore.bind(tx);
        tx.objectStore = ((n: string) => {
          const o = os(n);
          if (n === 'blobs') o.put = () => { tx.abort(); throw new DOMException('full', 'QuotaExceededError'); };
          return o;
        }) as typeof tx.objectStore;
      }
      return tx;
    }) as typeof db.transaction;
    await expect(bs.put('b', 'q', bytes(100))).rejects.toBeInstanceOf(StorageQuotaError);
    expect(bs.has('b', 'q')).toBe(false);
    expect(bs.isPinned('b', 'q')).toBe(false); // nothing pending is left for a write that never committed
    fail = false;
    expect(await bs.read('b', 'q')).toBeUndefined();
    expect((await BlobStore.load(await openDb(factory), { phone: false })).has('b', 'q')).toBe(false);
    await bs.put('b', 'q', bytes(100)); // the store still works afterwards
    expect(bs.has('b', 'q')).toBe(true);
  });
});

describe('BlobStore.readOriginal', () => {
  const download = async (bs: BlobStore, board: string, hash: string, data: Uint8Array, ok = true) => {
    const s = bs.open(board, hash, data.length);
    bs.write(s, data);
    await bs.close(s, ok);
  };

  it('reads a stored original with its MIME, or asks the core once for concurrent readers of a missing one', async () => {
    const bs = await BlobStore.load(await openDb(factory), { phone: false });
    await bs.put('A', 'here', bytes(50));
    const local = await bs.readOriginal('A', 'here', { type: 'image/webp' });
    expect([local.size, local.type]).toEqual([50, 'image/webp']);
    const asked: string[] = [];
    bs.requestBlob = (b, h) => asked.push(`${b}/${h}`);
    const one = bs.readOriginal('A', 'gone');
    const two = bs.readOriginal('A', 'gone', { type: 'image/heic' });
    await Promise.resolve();
    await download(bs, 'B', 'gone', bytes(40)); // another board's copy never answers board A
    await download(bs, 'A', 'gone', bytes(40, 5));
    const [x, y] = await Promise.all([one, two]);
    expect(asked).toEqual(['A/gone']);
    expect(Buffer.from(await x.arrayBuffer()).equals(Buffer.from(bytes(40, 5)))).toBe(true);
    expect([y.size, y.type]).toEqual([40, 'image/heic']); // each waiter keeps its own type
    // A legacy boardless entry (`/<hash>`) is this board's original: no request, no wait.
    await bs.put('', 'legacy', bytes(30));
    expect((await bs.readOriginal('A', 'legacy')).size).toBe(30);
    expect(asked).toEqual(['A/gone']);
  });

  it('refetches a wrong-size entry and rejects failed, corrupt, too large, timed out, closed and unwired reads', async () => {
    const bs = await BlobStore.load(await openDb(factory), { phone: false, maxBlobBytes: 100 });
    const code = (p: Promise<unknown>) => p.then(() => 'ok', (e: OriginalReadError) => e.code);
    await expect(code(bs.readOriginal('A', 'h'))).resolves.toBe('unavailable');
    const asked: string[] = [];
    bs.requestBlob = (_b, h) => asked.push(h);
    // an entry whose bytes do not match its size is dropped and asked for again
    const size = await putBlobFromWorker('A', 'bad', new Blob([bytes(30) as BlobPart]), factory);
    bs.adopt('A', 'bad', size + 1);
    const refetch = bs.readOriginal('A', 'bad');
    await bs.settled();
    await expect.poll(() => asked.includes('bad')).toBe(true);
    expect(bs.has('A', 'bad')).toBe(false);
    await download(bs, 'A', 'bad', bytes(30));
    expect((await refetch).size).toBe(30);
    // the core closes the download as bad (hash mismatch)
    const failed = code(bs.readOriginal('A', 'f'));
    await Promise.resolve();
    await download(bs, 'A', 'f', bytes(20), false);
    await expect(failed).resolves.toBe('failed');
    // stored with the wrong size while waiting
    const corrupt = code(bs.readOriginal('A', 'c'));
    await Promise.resolve();
    const csize = await putBlobFromWorker('A', 'c', new Blob([bytes(10) as BlobPart]), factory);
    bs.adopt('A', 'c', csize + 3);
    await expect(corrupt).resolves.toBe('corrupt');
    // over the cap
    const big = code(bs.readOriginal('A', 'big'));
    await Promise.resolve();
    expect(bs.open('A', 'big', 101)).toBe(-1);
    await expect(big).resolves.toBe('too-large');
    await expect(code(bs.readOriginal('A', 'big'))).resolves.toBe('too-large');
    // offline: bounded, never a success
    await expect(code(bs.readOriginal('A', 'slow', { timeoutMs: 5 }))).resolves.toBe('timeout');
    expect(bs.has('A', 'slow')).toBe(false);
    const closed = code(bs.readOriginal('A', 'later'));
    await Promise.resolve();
    bs.dispose();
    await expect(closed).resolves.toBe('closed');
  });
});

describe('KeyStore', () => {
  it('returns the same key after reload and never stores the raw bytes', async () => {
    let db = await openDb(factory);
    const key = await new KeyStore(db).loadOrCreate();
    expect(key.length).toBe(32);
    db.close();
    db = await openDb(factory);
    const key2 = await new KeyStore(db).loadOrCreate();
    expect(key2).toEqual(key);

    const tx = db.transaction('keys', 'readonly');
    const all = await new Promise<unknown[]>((res) => {
      const r = tx.objectStore('keys').getAll();
      r.onsuccess = () => res(r.result);
    });
    const hex = (u: Uint8Array) => [...u].join(',');
    for (const v of all) {
      if (v instanceof CryptoKey) { expect(v.extractable).toBe(false); continue; }
      const w = v as { iv: Uint8Array; ct: ArrayBuffer };
      expect(hex(new Uint8Array(w.ct))).not.toContain(hex(key));
      expect(hex(w.iv)).not.toContain(hex(key));
    }
  });
});
