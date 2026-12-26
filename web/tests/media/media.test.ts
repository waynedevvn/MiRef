import 'fake-indexeddb/auto';
import { IDBFactory } from 'fake-indexeddb';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it, vi } from 'vitest';
import type { DropPayload } from '../../src/api';
import { sizeFromHeader } from '../../src/canvas/image-size';
import { createMockApp } from '../../src/mock';
import { BlobStore, openDb } from '../../src/platform';
import { putBlobFromWorker, StorageQuotaError } from '../../src/platform/worker';
import { createKeptFetcher } from '../../src/media/keptFetcher';
import { fetchKeptBlob, MAX_KEPT_FETCH } from '../../src/media/media.worker';
import {
  attachMediaIn,
  createMediaWorkerPool,
  workerCountFor,
  filenameFromUrl,
  formatPickerAccept,
  parseUriList,
  prepareInWorker,
  toOwnedBytes,
  type PreparedMeta,
} from '../../src/media';

const fixtureDir = join(dirname(fileURLToPath(import.meta.url)), '../fixtures/media');

const tinyPng = new Uint8Array([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
  0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
  0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x02,
  0x08, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
]);

function makeFtyp(brand: string, compat: string[] = []): Uint8Array {
  const size = 16 + compat.length * 4;
  const out = new Uint8Array(size);
  const view = new DataView(out.buffer);
  view.setUint32(0, size, false);
  const write4 = (off: number, s: string) => {
    for (let i = 0; i < 4; i++) out[off + i] = s.charCodeAt(i);
  };
  write4(4, 'ftyp');
  write4(8, brand);
  for (let i = 0; i < compat.length; i++) write4(16 + i * 4, compat[i]);
  return out;
}

function makeFakeFile(name: string, bytes: Uint8Array, type = 'image/png', sizeOverride?: number): File & { reads: number } {
  let reads = 0;
  const f = {
    name,
    type,
    size: sizeOverride ?? bytes.byteLength,
    lastModified: 0,
    get reads() {
      return reads;
    },
    async arrayBuffer() {
      reads++;
      return bytes.slice().buffer;
    },
  };
  return f as unknown as File & { reads: number };
}

class FakeEventTarget {
  private listeners = new Map<string, Set<(e: Event) => void>>();
  addEventListener(type: string, fn: (e: Event) => void) {
    let set = this.listeners.get(type);
    if (!set) this.listeners.set(type, (set = new Set()));
    set.add(fn);
  }
  removeEventListener(type: string, fn: (e: Event) => void) {
    this.listeners.get(type)?.delete(fn);
  }
  dispatch(type: string, event: Record<string, unknown>) {
    const obj: Record<string, unknown> = {
      type,
      defaultPrevented: false,
      ...event,
    };
    obj.preventDefault = () => {
      obj.defaultPrevented = true;
    };
    const e = obj as unknown as Event;
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(e);
    return e;
  }
}

function makeFakeSurface(): HTMLElement {
  return {
    getBoundingClientRect: () => ({ left: 100, top: 50, width: 800, height: 600 }),
  } as unknown as HTMLElement;
}

function makeFakeDoc() {
  const inputs: Array<{
    type: string;
    multiple: boolean;
    accept: string;
    value: string;
    files: File[] | null;
    tabIndex: number;
    dataset: Record<string, string>;
    style: Record<string, string>;
    clicks: number;
    removed: boolean;
    listeners: Map<string, Set<() => void>>;
    setAttribute(k: string, v: string): void;
    addEventListener(type: string, fn: () => void): void;
    removeEventListener(type: string, fn: () => void): void;
    click(): void;
    remove(): void;
    triggerChange(files: File[]): void;
  }> = [];

  const body = {
    children: [] as unknown[],
    appendChild(el: unknown) {
      this.children.push(el);
      return el;
    },
  };

  const doc = {
    activeElement: null as unknown,
    body,
    createElement(tag: string) {
      if (tag !== 'input') throw new Error(`unexpected tag ${tag}`);
      const listeners = new Map<string, Set<() => void>>();
      const el = {
        type: '',
        multiple: false,
        accept: '',
        value: '',
        files: null as File[] | null,
        tabIndex: 0,
        dataset: {} as Record<string, string>,
        style: {} as Record<string, string>,
        clicks: 0,
        removed: false,
        listeners,
        setAttribute() {},
        addEventListener(type: string, fn: () => void) {
          let set = listeners.get(type);
          if (!set) listeners.set(type, (set = new Set()));
          set.add(fn);
        },
        removeEventListener(type: string, fn: () => void) {
          listeners.get(type)?.delete(fn);
        },
        click() {
          el.clicks++;
        },
        remove() {
          el.removed = true;
        },
        triggerChange(files: File[]) {
          el.files = files;
          for (const fn of [...(listeners.get('change') ?? [])]) fn();
        },
      };
      inputs.push(el);
      return el;
    },
  };

  return { doc: doc as unknown as Document, inputs };
}

const flush = () => new Promise<void>((r) => setTimeout(r, 20));

describe('EXIF orientation fixture (spec 6.5)', () => {
  it('swaps raw 120x80 landscape JPEG with EXIF Orientation=6 to 80x120 portrait', () => {
    const bytes = new Uint8Array(readFileSync(join(fixtureDir, 'exif-rotate-90.jpg')));
    expect(bytes[0]).toBe(0xff);
    expect(bytes[1]).toBe(0xd8);
    // Step-1 player header reader swaps dimensions for EXIF orientations 5..8, matching core sniff_mime_and_dims.
    expect(sizeFromHeader(bytes)).toEqual([80, 120]);
  });
});

describe('cpuAllocationPct pool sizing (#154)', () => {
  it('takes that share of the cores, at least 1, capped, and 1 on phones', () => {
    expect(workerCountFor(50, 8)).toBe(4);
    expect(workerCountFor(1, 8)).toBe(1);
    expect(workerCountFor(100, 32)).toBe(8);
    expect(workerCountFor(100, 8, true)).toBe(1);
    expect(workerCountFor(undefined, 8)).toBe(2);
  });

  it('resizes an open pool when the share changes', () => {
    const pool = createMediaWorkerPool({ localDeps: {} });
    pool.setCpuPct(25);
    expect(pool.size).toBe(workerCountFor(25, navigator.hardwareConcurrency || 2));
    pool.destroy();
  });
});

describe('media helpers', () => {
  it('parses uri-list, url filenames, picker accept, and owned byte buffers', () => {
    expect(parseUriList('# comment\r\nhttps://example.com/a.png\n\nhttps://example.com/b.jpg\n')).toEqual([
      'https://example.com/a.png',
      'https://example.com/b.jpg',
    ]);
    expect(filenameFromUrl('https://example.com/path/my%20art.png?w=100#top')).toBe('my art.png');
    expect(formatPickerAccept(['png', 'jpg'], true)).toBe('image/*,video/*');
    expect(formatPickerAccept(['pur'], true)).toBe('.pur');
    expect(formatPickerAccept(['png', '.jpg'], false)).toBe('.png,.jpg');
    expect(toOwnedBytes(tinyPng)).toBe(tinyPng);
    const sub = tinyPng.subarray(2, 10);
    const owned = toOwnedBytes(sub);
    expect(owned).not.toBe(sub);
    expect(owned.byteOffset).toBe(0);
    expect(owned.buffer.byteLength).toBe(8);
  });
});

describe('media worker pipeline (originals, IndexedDB write, pool sizing)', () => {
  it('sizes worker pool to 1 on phones and 2 on desktop', () => {
    const phonePool = createMediaWorkerPool({ phone: true, localDeps: {} });
    const deskPool = createMediaWorkerPool({ phone: false, localDeps: {} });
    expect(phonePool.size).toBe(1);
    expect(deskPool.size).toBe(2);
    phonePool.destroy();
    deskPool.destroy();
  });

  it('stores HEIC as its original bytes, never converted', async () => {
    const factory = new IDBFactory();
    const heicBytes = makeFtyp('heic');
    const out = await prepareInWorker(
      { board: 'board-1', name: 'IMG_0001.HEIC', mimeHint: 'image/heic', bytes: heicBytes },
      {
        prepareMedia: () => ({ hash: 'heic-hash', mime: 'image/heic', width: 80, height: 120, dhash: null }),
        writeBlob: (b, h, d) => putBlobFromWorker(b, h, d, factory),
      },
    );

    expect(out.name).toBe('IMG_0001.HEIC');
    expect(out.stored).toBe(true);
    expect(out.meta?.mime).toBe('image/heic');
    const bs = await BlobStore.load(await openDb(factory), { phone: false });
    const stored = new Uint8Array(await (await bs.read('board-1', 'heic-hash'))!.arrayBuffer());
    expect(stored).toEqual(heicBytes);
  });

  it('stores a PNG as the lighter picture where the browser can make one, under its own name', async () => {
    const [png, webp] = [new Uint8Array([1, 2, 3]), new Uint8Array([4, 5])];
    const seen: Uint8Array[] = [], stored: unknown[] = [];
    const deps = {
      prepareMedia: (b: Uint8Array) => { seen.push(b); return { hash: 'h', mime: 'image/webp', width: 8, height: 8, dhash: null }; },
      writeBlob: async (_b: string, _h: string, d: unknown) => { stored.push(d); return 0; },
      pack: async (b: Uint8Array) => (b === png ? webp : null),
    };
    const out = await prepareInWorker({ board: 'b', name: 'a.png', mimeHint: 'image/png', bytes: png }, deps);
    expect([out.name, out.bytes, seen, stored]).toEqual(['a.png', webp, [webp], [webp]]);
    const embed = await prepareInWorker({ board: '', name: 'a.png', mimeHint: 'image/png', bytes: png }, deps);
    expect(embed.bytes).toBe(png); // a page that embeds the board gets its own file back
  });

  it('hands .pur/.mir archives to the core without preparing or storing them', async () => {
    const writeBlob = vi.fn(async () => 0);
    const prepareMedia = vi.fn(() => ({ hash: 'h', mime: '', width: 0, height: 0, dhash: null }));
    const bytes = new Uint8Array([1, 2, 3]);
    const out = await prepareInWorker({ board: 'board-1', name: 'Study.PUR', mimeHint: '', bytes }, { prepareMedia, writeBlob });
    expect(out).toMatchObject({ name: 'Study.PUR', meta: null, stored: false });
    expect(writeBlob).not.toHaveBeenCalled();
    expect(prepareMedia).not.toHaveBeenCalled();
  });

  it('stores nothing for an unreadable header: the core gets the bytes and refuses them', async () => {
    const writes: string[] = [];
    const out = await prepareInWorker(
      { board: 'board-1', name: 'cut.heic', mimeHint: 'image/heic', bytes: makeFtyp('heic') },
      { prepareMedia: () => null, writeBlob: async (_b, h) => { writes.push(h); return 0; } },
    );
    expect([out.stored, out.meta, writes]).toEqual([false, null, []]);
  });
});

describe('attachMediaIn (batching, refusal before reading, worker errors, picker, clipboard, fetch)', () => {
  it('refuses oversized/unsupported files via App.accepts BEFORE reading bytes', async () => {
    const app = createMockApp();
    app.accepts = (name, size) => {
      app.records.push({ method: 'accepts', args: [name, size] });
      if (size > 32 * 1024 * 1024) return 'This file is too large for the browser (max 32 MB). Add it in the desktop app.';
      if (name.endsWith('.pur')) return 'Board files can only be imported in the desktop app.';
      return null;
    };

    const win = new FakeEventTarget();
    const { doc } = makeFakeDoc();
    const pool = createMediaWorkerPool({
      localDeps: {
        prepareMedia: () => ({ hash: 'h-ok', mime: 'image/png', width: 4, height: 2, dhash: 99n }),
        writeBlob: async () => tinyPng.byteLength,
      },
    });
    const media = attachMediaIn({
      app,
      surface: makeFakeSurface(),
      board: () => 'b1',
      pool,
      win: win as unknown as Window,
      doc,
    });

    const tooBig = makeFakeFile('huge.png', tinyPng, 'image/png', 40 * 1024 * 1024);
    const boardFile = makeFakeFile('ref.pur', tinyPng, 'application/octet-stream', 1024);
    const okFile = makeFakeFile('ok.png', tinyPng, 'image/png');

    win.dispatch('drop', {
      clientX: 150,
      clientY: 90,
      dataTransfer: { files: [tooBig, boardFile, okFile], types: ['Files'], getData: () => '' },
    });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'drop').length).toBe(1));

    // Refused files were NEVER read!
    expect(tooBig.reads).toBe(0);
    expect(boardFile.reads).toBe(0);
    expect(okFile.reads).toBe(1);

    const failed = app.records.filter((r) => r.method === 'fileFailed');
    expect(failed).toEqual([
      { method: 'fileFailed', args: ['drop', 'This file is too large for the browser (max 32 MB). Add it in the desktop app.'] },
      { method: 'fileFailed', args: ['drop', 'Board files can only be imported in the desktop app.'] },
    ]);

    const drops = app.records.filter((r) => r.method === 'drop');
    expect(drops).toHaveLength(1);
    const payload = drops[0].args[0] as DropPayload;
    expect(payload.files.map((f) => f.name)).toEqual(['ok.png']);
    expect(payload.at).toEqual({ x: 50, y: 40 });
    expect(payload.fromPaste).toBe(false);

    media.destroy();
  });

  it('batches multiple dropped files, adopts blobs, calls primeMedia before one drop call', async () => {
    const app = createMockApp();
    const factory = new IDBFactory();
    const bs = await BlobStore.load(await openDb(factory), { phone: false });
    const win = new FakeEventTarget();
    const { doc } = makeFakeDoc();
    let seq = 0;
    let board = 'board-a';
    let wakes = 0;

    const pool = createMediaWorkerPool({
      localDeps: {
        prepareMedia: () => {
          seq++;
          return { hash: `hash-${seq}`, mime: 'image/png', width: 4, height: 2, dhash: BigInt(seq * 10) };
        },
        writeBlob: (b, h, d) => putBlobFromWorker(b, h, d, factory),
      },
    });
    const media = attachMediaIn({
      app,
      surface: makeFakeSurface(),
      board: () => board,
      onWake: () => { wakes++; },
      blobs: bs,
      pool,
      win: win as unknown as Window,
      doc,
    });

    win.dispatch('dragenter', { dataTransfer: { files: [], types: ['Files'] } });
    win.dispatch('dragenter', { dataTransfer: { files: [], types: ['Files'] } }); // nested child enter
    win.dispatch('dragleave', { relatedTarget: {} });
    expect(app.records.filter((r) => r.method === 'dragFiles')).toEqual([{ method: 'dragFiles', args: [true] }]);

    const f1 = makeFakeFile('one.png', tinyPng);
    const f2 = makeFakeFile('two.png', tinyPng);
    const f3 = makeFakeFile('three.png', tinyPng);

    win.dispatch('drop', {
      clientX: 220,
      clientY: 120,
      dataTransfer: { files: [f1, f2, f3], types: ['Files'], getData: () => '' },
    });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'drop').length).toBe(1));

    const methods = app.records.map((r) => r.method);
    const firstDropIdx = methods.indexOf('drop');
    const primeIndices = methods.map((m, i) => (m === 'primeMedia' ? i : -1)).filter((i) => i >= 0);
    expect(primeIndices).toHaveLength(3);
    expect(primeIndices.every((i) => i < firstDropIdx)).toBe(true);
    expect(app.records.filter((r) => r.method === 'drop')).toHaveLength(1);
    expect((app.records[firstDropIdx].args[0] as DropPayload).files.map((f) => f.name)).toEqual([
      'one.png',
      'two.png',
      'three.png',
    ]);
    // Blobs written by worker and adopted into BlobStore.
    expect(bs.has('board-a', 'hash-1')).toBe(true);
    expect(bs.has('board-a', 'hash-2')).toBe(true);
    expect(bs.has('board-a', 'hash-3')).toBe(true);
    // Stored originals travel as metadata only: no bytes for wasm to copy.
    expect((app.records[firstDropIdx].args[0] as DropPayload).files.every((f) => f.bytes.byteLength === 0)).toBe(true);

    // The user opens board B while a drop on A is stored: it lands nowhere (kept under A, unpinned for eviction).
    const wakesBefore = wakes;
    win.dispatch('drop', {
      clientX: 10,
      clientY: 10,
      dataTransfer: { files: [makeFakeFile('late.png', tinyPng)], types: ['Files'], getData: () => '' },
    });
    board = 'board-b';
    await vi.waitFor(() => expect(bs.has('board-a', 'hash-4')).toBe(true));
    await vi.waitFor(() => expect(wakes).toBeGreaterThan(wakesBefore));
    expect(app.records.filter((r) => r.method === 'drop')).toHaveLength(1);
    expect(bs.isPinned('board-a', 'hash-4')).toBe(false);
    expect(bs.isPinned('board-a', 'hash-3')).toBe(true);

    media.destroy();
  });

  it('routes worker errors and StorageQuotaError to App.fileFailed', async () => {
    const app = createMockApp();
    const win = new FakeEventTarget();
    const { doc } = makeFakeDoc();
    let mode: 'boom' | 'quota' = 'boom';
    const pool = createMediaWorkerPool({
      localDeps: {
        prepareMedia: () => {
          if (mode === 'boom') throw new Error('corrupt image');
          return { hash: 'h-q', mime: 'image/png', width: 4, height: 2, dhash: 1n };
        },
        writeBlob: async () => {
          throw new StorageQuotaError();
        },
      },
    });
    const media = attachMediaIn({
      app,
      surface: makeFakeSurface(),
      board: () => 'b1',
      pool,
      win: win as unknown as Window,
      doc,
    });

    win.dispatch('drop', {
      clientX: 100,
      clientY: 50,
      dataTransfer: { files: [makeFakeFile('bad.png', tinyPng)], types: ['Files'], getData: () => '' },
    });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'fileFailed').length).toBe(1));

    mode = 'quota';
    win.dispatch('drop', {
      clientX: 100,
      clientY: 50,
      dataTransfer: { files: [makeFakeFile('full.png', tinyPng)], types: ['Files'], getData: () => '' },
    });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'fileFailed').length).toBe(2));

    expect(app.records.filter((r) => r.method === 'fileFailed')).toEqual([
      // Codes only (S1): the core picks its own translated text.
      { method: 'fileFailed', args: ['drop', ''] },
      { method: 'fileFailed', args: ['drop', 'quota'] },
    ]);
    expect(app.records.filter((r) => r.method === 'drop')).toHaveLength(0);
    media.destroy();
  });

  it('handles paste (ignoring editable targets) and pickFile (touch accept + sync click + batch)', async () => {
    const app = createMockApp();
    const win = new FakeEventTarget();
    const { doc, inputs } = makeFakeDoc();
    const pool = createMediaWorkerPool({
      localDeps: {
        prepareMedia: () => ({ hash: 'p-hash', mime: 'image/png', width: 4, height: 2, dhash: 7n }),
        writeBlob: async () => tinyPng.byteLength,
      },
    });
    const media = attachMediaIn({
      app,
      surface: makeFakeSurface(),
      board: () => 'b1',
      touch: true,
      pool,
      win: win as unknown as Window,
      doc,
    });

    // Paste inside a TEXTAREA must NOT be intercepted.
    const textareaTarget = { tagName: 'TEXTAREA' };
    const ignored = win.dispatch('paste', {
      target: textareaTarget,
      clipboardData: { files: [makeFakeFile('p.png', tinyPng)], types: ['Files'], getData: () => '' },
    });
    expect(ignored.defaultPrevented).toBe(false);
    await flush();
    expect(app.records.filter((r) => r.method === 'drop')).toHaveLength(0);

    // Paste outside editable target sends fromPaste: true.
    const handled = win.dispatch('paste', {
      target: { tagName: 'CANVAS' },
      clipboardData: { files: [makeFakeFile('clip.png', tinyPng)], types: ['Files'], getData: () => '' },
    });
    expect(handled.defaultPrevented).toBe(true);
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'drop').length).toBe(1));
    const pasteDrop = app.records.find((r) => r.method === 'drop')!.args[0] as DropPayload;
    expect(pasteDrop.fromPaste).toBe(true);
    expect(pasteDrop.files.map((f) => f.name)).toEqual(['clip.png']);

    // pickFile clicks synchronously and uses image/*,video/* on touch.
    const remaining = media.handleEffects([
      { kind: 'pickFile', purpose: 'add-media', extensions: ['png', 'jpg'], multiple: true },
      { kind: 'title', text: 'Board' },
    ]);
    expect(remaining).toEqual([{ kind: 'title', text: 'Board' }]);
    expect(inputs[0].clicks).toBe(1);
    expect(inputs[0].multiple).toBe(true);
    expect(inputs[0].accept).toBe('image/*,video/*');

    // Picking a single file sends its stored metadata as a drop: no bytes are copied into wasm.
    const drops = () => app.records.filter((r) => r.method === 'drop');
    const dropsBefore = drops().length;
    inputs[0].triggerChange([makeFakeFile('picked.png', tinyPng)]);
    await vi.waitFor(() => expect(drops().length).toBe(dropsBefore + 1));
    const picked = drops().at(-1)!.args[0] as DropPayload;
    expect(picked.files.map((f) => [f.name, f.prepared?.hash])).toEqual([['picked.png', 'p-hash']]);
    expect(app.records.filter((r) => r.method === 'file')).toHaveLength(0);

    // A replace pick goes by metadata too (`filePrepared`), never `file`.
    app.filePrepared = (...args) => { app.records.push({ method: 'filePrepared', args }); return true; };
    media.handleEffect({ kind: 'pickFile', purpose: 'replace', extensions: ['png'], multiple: false });
    inputs[0].triggerChange([makeFakeFile('new.png', tinyPng)]);
    await vi.waitFor(() => expect(app.records.some((r) => r.method === 'filePrepared')).toBe(true));
    expect(app.records.find((r) => r.method === 'filePrepared')!.args.slice(0, 2)).toEqual(['replace', 'new.png']);
    expect(app.records.filter((r) => r.method === 'file')).toHaveLength(0);

    media.destroy();
    expect(inputs[0].removed).toBe(true);
  });

  it('handles readClipboard (success + denied fallback) and no-credentials, no-referrer fetch', async () => {
    const app = createMockApp();
    const win = new FakeEventTarget();
    const { doc } = makeFakeDoc();
    const fetchCalls: Array<{ url: string; init: RequestInit | undefined }> = [];
    let currentBoard = 'b1';
    const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      fetchCalls.push({ url, init });
      if (url.includes('switch')) {
        // The user opens another board while the body downloads.
        return {
          ok: true,
          status: 200,
          headers: new Headers({ 'content-type': 'image/png' }),
          arrayBuffer: async () => { currentBoard = 'b2'; return tinyPng.slice().buffer; },
        } as Response;
      }
      if (url.includes('fail')) {
        return { ok: false, status: 404, headers: new Headers() } as Response;
      }
      if (url.includes('page')) {
        return {
          ok: true,
          status: 200,
          headers: new Headers({ 'content-type': 'text/html; charset=utf-8' }),
          arrayBuffer: async () => new TextEncoder().encode('<html></html>').buffer,
        } as Response;
      }
      return {
        ok: true,
        status: 200,
        headers: new Headers({ 'content-type': 'image/png', 'content-length': String(tinyPng.byteLength) }),
        arrayBuffer: async () => tinyPng.slice().buffer,
      } as Response;
    }) as typeof fetch;

    let clipAllowed = true;
    const fakeClipboard = {
      read: async () => {
        if (!clipAllowed) throw new DOMException('denied', 'NotAllowedError');
        // "Copy image": a re-encoded PNG plus the HTML naming the original, in ONE item.
        const html = '<img src="https://cdn.example.com/original.jpg">';
        return [
          {
            types: ['image/png', 'text/html'],
            getType: async (type: string) =>
              type === 'text/html' ? new Blob([html], { type }) : new Blob([tinyPng], { type: 'image/png' }),
          } as unknown as ClipboardItem,
        ];
      },
      readText: async () => '',
    };

    const pool = createMediaWorkerPool({
      localDeps: {
        prepareMedia: () => ({ hash: 'f-hash', mime: 'image/png', width: 4, height: 2, dhash: 42n }),
        writeBlob: async () => tinyPng.byteLength,
      },
    });
    const media = attachMediaIn({
      app,
      surface: makeFakeSurface(),
      board: () => currentBoard,
      pool,
      fetchFn: fakeFetch,
      clipboard: fakeClipboard,
      win: win as unknown as Window,
      doc,
    });

    media.handleEffect({ kind: 'readClipboard' });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'drop').length).toBe(1));
    expect(app.records.filter((r) => r.method === 'drop')).toHaveLength(1);
    const clip = app.records.find((r) => r.method === 'drop')!.args[0] as DropPayload;
    expect(clip.fromPaste).toBe(true);
    expect(clip.files).toHaveLength(1);
    expect(clip.html).toContain('original.jpg');

    clipAllowed = false;
    media.handleEffect({ kind: 'readClipboard' });
    await vi.waitFor(() => expect(app.records.some((r) => r.method === 'fileFailed' && r.args[0] === 'paste')).toBe(true));
    expect(app.records.find((r) => r.method === 'fileFailed' && r.args[0] === 'paste')).toBeDefined();

    // Fetch image: no credentials, no referrer -> worker -> primeMedia -> app.filePrepared.
    let takesPrepared = true;
    app.filePrepared = (...args) => { app.records.push({ method: 'filePrepared', args }); return takesPrepared; };
    media.handleEffect({ kind: 'fetch', url: 'https://cdn.example.com/art.png', purpose: 'media-url:1' });
    // Fetch HTML page: bypasses worker -> app.file directly.
    media.handleEffect({ kind: 'fetch', url: 'https://example.com/page', purpose: 'media-url:2' });
    // Fetch 404: app.fileFailed.
    media.handleEffect({ kind: 'fetch', url: 'https://example.com/fail.png', purpose: 'media-url:3' });
    await vi.waitFor(() => expect(app.records.filter((r) => r.args[0] === 'media-url:1' || r.args[0] === 'media-url:2' || r.args[0] === 'media-url:3').length).toBe(3));

    for (const c of fetchCalls) {
      expect(c.init?.signal).toBeInstanceOf(AbortSignal);
      expect(c.init?.credentials).toBe('omit');
      expect(c.init?.referrerPolicy).toBe('no-referrer');
    }
    expect(app.records.find((r) => r.method === 'filePrepared' && r.args[0] === 'media-url:1')?.args[1]).toBe('art.png');
    expect(app.records.find((r) => r.method === 'file' && r.args[0] === 'media-url:2')?.args[1]).toBe('page');
    expect(app.records.find((r) => r.method === 'fileFailed' && r.args[0] === 'media-url:3')?.args[1]).toBe('network');

    // Only https: is fetched; anything else fails with the `network` code and never leaves the page.
    const callsBefore = fetchCalls.length;
    media.handleEffect({ kind: 'fetch', url: 'http://example.com/plain.png', purpose: 'media-url:4' });
    await vi.waitFor(() =>
      expect(app.records.find((r) => r.method === 'fileFailed' && r.args[0] === 'media-url:4')?.args[1]).toBe('network'),
    );
    expect(fetchCalls.length).toBe(callsBefore);

    // A stored download reaches the core as metadata; never `file` (no wasm copy), even when refused.
    media.handleEffect({ kind: 'fetch', url: 'https://cdn.example.com/big.png', purpose: 'media-url:5' });
    await vi.waitFor(() => expect(app.records.some((r) => r.method === 'filePrepared' && r.args[0] === 'media-url:5')).toBe(true));
    expect(app.records.some((r) => r.method === 'file' && r.args[0] === 'media-url:5')).toBe(false);
    takesPrepared = false;
    media.handleEffect({ kind: 'fetch', url: 'https://cdn.example.com/big.png', purpose: 'media-url:6' });
    await vi.waitFor(() => expect(app.records.some((r) => r.method === 'fileFailed' && r.args[0] === 'media-url:6')).toBe(true));
    expect(app.records.some((r) => r.method === 'file' && r.args[0] === 'media-url:6')).toBe(false);

    // A board switch during the download fails the fetch: nothing stored or placed on the new board.
    takesPrepared = true;
    media.handleEffect({ kind: 'fetch', url: 'https://cdn.example.com/switch.png', purpose: 'media-url:7' });
    await vi.waitFor(() => expect(app.records.some((r) => r.method === 'fileFailed' && r.args[0] === 'media-url:7')).toBe(true));
    expect(app.records.some((r) => (r.method === 'file' || r.method === 'filePrepared') && r.args[0] === 'media-url:7')).toBe(false);

    media.destroy();
  });

  it('pasting a MiRef rich clipboard prefers the items text over its preview PNG', async () => {
    const app = createMockApp();
    const win = new FakeEventTarget();
    const { doc } = makeFakeDoc();
    const payload = 'miref-items:v2:{"items":[]}';
    const fakeClipboard = {
      read: async () => [
        {
          types: ['text/plain', 'image/png'],
          getType: async (type: string) =>
            type === 'text/plain' ? new Blob([payload], { type }) : new Blob([tinyPng], { type }),
        } as unknown as ClipboardItem,
      ],
      readText: async () => '',
    };
    const pool = createMediaWorkerPool({
      localDeps: {
        prepareMedia: () => ({ hash: 'f-hash', mime: 'image/png', width: 4, height: 2, dhash: 42n }),
        writeBlob: async () => tinyPng.byteLength,
      },
    });
    const media = attachMediaIn({
      app,
      surface: makeFakeSurface(),
      board: () => 'b1',
      pool,
      fetchFn: (async () => { throw new Error('no fetch expected'); }) as unknown as typeof fetch,
      clipboard: fakeClipboard,
      win: win as unknown as Window,
      doc,
    });

    media.handleEffect({ kind: 'readClipboard' });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'drop').length).toBe(1));
    const drop = app.records.find((r) => r.method === 'drop')!.args[0] as DropPayload;
    expect(drop.fromPaste).toBe(true);
    expect(drop.text).toBe(payload);
    expect(drop.files).toEqual([]);

    // The DOM paste event (Edit > Paste, mobile callout) drops the preview the same way.
    win.dispatch('paste', {
      target: { tagName: 'CANVAS' },
      clipboardData: {
        files: [makeFakeFile('image.png', tinyPng)],
        types: ['Files', 'text/plain'],
        getData: (t: string) => (t === 'text/plain' ? payload : ''),
      },
    });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'drop').length).toBe(2));
    const pasted = app.records.filter((r) => r.method === 'drop')[1].args[0] as DropPayload;
    expect(pasted.text).toBe(payload);
    expect(pasted.files).toEqual([]);
    media.destroy();
  });

  it('pasting from the private MiRef clipboard type wins over human text and preview PNG', async () => {
    const app = createMockApp();
    const win = new FakeEventTarget();
    const { doc } = makeFakeDoc();
    const payload = 'miref-items:v2:{"items":[{"kind":"note","text":"Buy milk"}]}';
    const privateType = 'web application/x-miref+json';
    const fakeClipboard = {
      read: async () => [
        {
          types: [privateType, 'text/plain', 'image/png'],
          getType: async (type: string) => {
            if (type === privateType) return new Blob([payload], { type: 'application/x-miref+json' });
            if (type === 'text/plain') return new Blob(['Buy milk'], { type });
            return new Blob([tinyPng], { type });
          },
        } as unknown as ClipboardItem,
      ],
      readText: async () => '',
    };
    const pool = createMediaWorkerPool({
      localDeps: {
        prepareMedia: () => ({ hash: 'f-hash', mime: 'image/png', width: 4, height: 2, dhash: 42n }),
        writeBlob: async () => tinyPng.byteLength,
      },
    });
    const media = attachMediaIn({
      app,
      surface: makeFakeSurface(),
      board: () => 'b1',
      pool,
      fetchFn: (async () => { throw new Error('no fetch expected'); }) as unknown as typeof fetch,
      clipboard: fakeClipboard,
      win: win as unknown as Window,
      doc,
    });

    media.handleEffect({ kind: 'readClipboard' });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'drop').length).toBe(1));
    const drop = app.records.find((r) => r.method === 'drop')!.args[0] as DropPayload;
    expect(drop.fromPaste).toBe(true);
    expect(drop.text).toBe(payload);
    expect(drop.files).toEqual([]);
    media.destroy();
  });
});

describe('kept blobs opened in a worker', () => {
  const blob = { url: 'https://x/pic/p/1', key: new Uint8Array(32), blobId: new Uint8Array(16), hash: 'h', max: 1e9 };
  const answer = (status: number, body: Uint8Array | null, length = body?.length ?? 0) => (async () =>
    new Response(body as BodyInit | null, { status, headers: { 'content-length': String(length) } })) as unknown as typeof fetch;

  it('opens what came, and says why when nothing did', async () => {
    const open = vi.fn((_k: Uint8Array, _i: Uint8Array, _h: string, ct: Uint8Array) => ct.map((b) => b + 1));
    expect([...await fetchKeptBlob(blob, open, answer(200, new Uint8Array([1, 2])))]).toEqual([2, 3]);
    await expect(fetchKeptBlob(blob, open, answer(403, null))).rejects.toBe('expired');
    await expect(fetchKeptBlob(blob, open, answer(503, null))).rejects.toBe('failed');
    await expect(fetchKeptBlob(blob, open, answer(200, new Uint8Array(1), MAX_KEPT_FETCH + 1))).rejects.toBe('large');
    await expect(fetchKeptBlob({ ...blob, max: 1 }, open, answer(200, new Uint8Array(2)))).rejects.toBe('large');
    await expect(fetchKeptBlob(blob, () => { throw new Error('bad'); }, answer(200, new Uint8Array(2)))).rejects.toThrow('bad');
    expect(open).toHaveBeenCalledTimes(1);
  });

  it('lets the workers go once nothing is asked, and starts new ones later', async () => {
    vi.useFakeTimers();
    try {
      let made = 0, gone = 0;
      const pool = () => { made += 1; return { fetchKept: async () => new Uint8Array(1), destroy: () => { gone += 1; } } as never; };
      const kept = createKeptFetcher({} as WebAssembly.Module, pool, 1000);
      await Promise.all([kept.fetch(blob), kept.fetch(blob)]);
      expect([made, gone]).toEqual([1, 0]);
      await vi.advanceTimersByTimeAsync(1000);
      expect([made, gone]).toEqual([1, 1]);
      await kept.fetch(blob);
      kept.destroy();
      expect([made, gone]).toEqual([2, 2]);
      await expect(kept.fetch(blob)).rejects.toBe('failed');
    } finally { vi.useRealTimers(); }
  });
});
