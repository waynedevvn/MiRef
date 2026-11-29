import 'fake-indexeddb/auto';
import { IDBFactory } from 'fake-indexeddb';
import { beforeEach, describe, expect, it } from 'vitest';
import { BlobStore, FileStore, KeyStore, StorageQuotaError, openDb } from '../../src/platform';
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

  it('flush hands every pending write to IndexedDB at once (pagehide)', async () => {
    let db = await openDb(factory);
    const fs = await FileStore.load(db);
    for (let i = 0; i < 20; i++) fs.write(`f${i}`, new Uint8Array([i]));
    expect(fs.pendingWrites).toBe(20);
    const stored = fs.flush(); // synchronous hand-off: nothing is left waiting on a promise chain
    expect(fs.pendingWrites).toBe(0);
    await stored;
    db.close();
    db = await openDb(factory);
    expect((await FileStore.load(db)).snapshot().size).toBe(20);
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

  it('evicts the least recently used original and keeps its mips', async () => {
    let t = 0;
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false, budgetBytes: 2500 }, () => ++t);
    for (const h of ['a', 'b', 'c']) {
      const s = bs.open('b', h, 1000);
      bs.write(s, bytes(1000));
      await bs.close(s, true);
      await bs.putMip(h, 256, new Uint8Array([7]));
    }
    await bs.read('b', 'b'); // b is now newer than a; a is the oldest
    await bs.settled();
    expect(bs.has('b', 'a')).toBe(false);
    expect(bs.has('b', 'b')).toBe(true);
    expect(bs.has('b', 'c')).toBe(true);
    expect(await bs.read('b', 'a')).toBeUndefined();
    expect(await bs.getMip('a', 256)).toEqual(new Uint8Array([7]));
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

  it('never evicts a pinned blob, and does once it is unpinned', async () => {
    let t = 0;
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false, budgetBytes: 2500 }, () => ++t);
    await bs.setPinned(['a']);
    for (const h of ['a', 'b', 'c']) await bs.put('b', h, bytes(1000));
    // new uploads are pinned provisionally until the next setPinned (S6)
    expect(bs.has('b', 'b')).toBe(true);
    await bs.setPinned(['a']);
    expect(bs.has('b', 'a')).toBe(true); // oldest, but pinned
    expect(bs.has('b', 'b')).toBe(false);
    expect(bs.has('b', 'c')).toBe(true);
    // the pin survives a reload
    const bs2 = await BlobStore.load(await openDb(factory), { phone: false, budgetBytes: 1500 }, () => ++t);
    expect(bs2.isPinned('a')).toBe(true);
    await bs2.setPinned([]);
    expect(bs2.has('b', 'a')).toBe(false);
    expect(bs2.has('b', 'c')).toBe(true);
  });

  it('keeps an adopted upload until setPinned, and adopt evicts others', async () => {
    let t = 0;
    const db = await openDb(factory);
    const bs = await BlobStore.load(db, { phone: false, budgetBytes: 2500 }, () => ++t);
    for (const h of ['x', 'y']) await bs.put('b', h, bytes(1000));
    await bs.setPinned([]);
    const size = await putBlobFromWorker('b', 'u', new Blob([bytes(1000) as BlobPart]), factory);
    bs.adopt('b', 'u', size);
    await bs.settled();
    expect(bs.has('b', 'x')).toBe(false); // adopt evicted the oldest
    await bs.read('b', 'y'); // viewing makes y more recent than the upload
    const sink = bs.open('b', 'z', 1000);
    bs.write(sink, bytes(1000));
    await bs.close(sink, true);
    expect(bs.has('b', 'u')).toBe(true); // a peer download does not evict the unsent upload
    expect(bs.has('b', 'z')).toBe(true);
    await bs.setPinned([]);
    expect(bs.isPinned('u')).toBe(false);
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
    fail = false;
    expect(await bs.read('b', 'q')).toBeUndefined();
    expect((await BlobStore.load(await openDb(factory), { phone: false })).has('b', 'q')).toBe(false);
    await bs.put('b', 'q', bytes(100)); // the store still works afterwards
    expect(bs.has('b', 'q')).toBe(true);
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
