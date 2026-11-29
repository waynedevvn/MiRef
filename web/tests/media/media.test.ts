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
import {
  attachMediaIn,
  createMediaWorkerPool,
  filenameFromUrl,
  formatPickerAccept,
  isHeicHeader,
  parseUriList,
  prepareInWorker,
  renameHeicToJpeg,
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

const tinyJpeg = new Uint8Array([
  0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
  0x00, 0x01, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x10, 0x00, 0x20, 0x01, 0x01, 0x11,
  0x00, 0xff, 0xd9,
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

describe('HEIC detection & helpers', () => {
  it('detects HEIC/HEIF ftyp brands without flagging AVIF or MP4', () => {
    expect(isHeicHeader(makeFtyp('heic'))).toBe(true);
    expect(isHeicHeader(makeFtyp('heix'))).toBe(true);
    expect(isHeicHeader(makeFtyp('hevc'))).toBe(true);
    expect(isHeicHeader(makeFtyp('hevx'))).toBe(true);
    expect(isHeicHeader(makeFtyp('mif1', ['heic']))).toBe(true);
    expect(isHeicHeader(makeFtyp('msf1'))).toBe(true);
    // AVIF and MP4 must never be classified as HEIC.
    expect(isHeicHeader(makeFtyp('avif'))).toBe(false);
    expect(isHeicHeader(makeFtyp('avis'))).toBe(false);
    expect(isHeicHeader(makeFtyp('mif1', ['avif', 'miaf']))).toBe(false);
    expect(isHeicHeader(makeFtyp('isom', ['mp42']))).toBe(false);
    expect(isHeicHeader(tinyPng)).toBe(false);
  });

  it('renames .heic/.heif extensions to .jpg', () => {
    expect(renameHeicToJpeg('IMG_1234.HEIC')).toBe('IMG_1234.jpg');
    expect(renameHeicToJpeg('photo.heif')).toBe('photo.jpg');
    expect(renameHeicToJpeg('photo')).toBe('photo.jpg');
  });

  it('parses uri-list, url filenames, picker accept, and owned byte buffers', () => {
    expect(parseUriList('# comment\r\nhttps://example.com/a.png\n\nhttps://example.com/b.jpg\n')).toEqual([
      'https://example.com/a.png',
      'https://example.com/b.jpg',
    ]);
    expect(filenameFromUrl('https://example.com/path/my%20art.png?w=100#top')).toBe('my art.png');
    expect(formatPickerAccept(['png', 'jpg'], true)).toBe('image/*,video/*');
    expect(formatPickerAccept(['png', '.jpg'], false)).toBe('.png,.jpg');
    expect(toOwnedBytes(tinyPng)).toBe(tinyPng);
    const sub = tinyPng.subarray(2, 10);
    const owned = toOwnedBytes(sub);
    expect(owned).not.toBe(sub);
    expect(owned.byteOffset).toBe(0);
    expect(owned.buffer.byteLength).toBe(8);
  });
});

describe('media worker pipeline (HEIC, IndexedDB write, pool sizing)', () => {
  it('sizes worker pool to 1 on phones and 2 on desktop', () => {
    const phonePool = createMediaWorkerPool({ phone: true, localDeps: {} });
    const deskPool = createMediaWorkerPool({ phone: false, localDeps: {} });
    expect(phonePool.size).toBe(1);
    expect(deskPool.size).toBe(2);
    phonePool.destroy();
    deskPool.destroy();
  });

  it('converts HEIC to JPEG with a stubbed decoder, hashes the JPEG, and stores it via E14 worker entry', async () => {
    const factory = new IDBFactory();
    const heicBytes = makeFtyp('heic');
    const seenMimes: string[] = [];
    const prepareMedia = (bytes: Uint8Array): PreparedMeta => {
      if (isHeicHeader(bytes)) {
        seenMimes.push('image/heic');
        return { hash: 'heic-hash', mime: 'image/heic', width: 512, height: 512, dhash: null };
      }
      seenMimes.push('image/jpeg');
      return { hash: 'jpeg-hash-01', mime: 'image/jpeg', width: 32, height: 16, dhash: 0x1234n };
    };

    const out = await prepareInWorker(
      { board: 'board-1', name: 'IMG_0001.HEIC', mimeHint: 'image/heic', bytes: heicBytes },
      {
        prepareMedia,
        convertHeic: async () => tinyJpeg.slice(),
        writeBlob: (b, h, d) => putBlobFromWorker(b, h, d, factory),
      },
    );

    expect(out.convertedFromHeic).toBe(true);
    expect(out.name).toBe('IMG_0001.jpg');
    expect(out.stored).toBe(true);
    expect(out.meta).toEqual({ hash: 'jpeg-hash-01', mime: 'image/jpeg', width: 32, height: 16, dhash: 0x1234n });
    expect(seenMimes).toEqual(['image/heic', 'image/jpeg']);

    // Verify E14's BlobStore reads back the converted JPEG bytes from IndexedDB.
    const bs = await BlobStore.load(await openDb(factory), { phone: false });
    expect(bs.has('board-1', 'jpeg-hash-01')).toBe(true);
    expect(bs.has('board-1', 'heic-hash')).toBe(false);
    const stored = new Uint8Array(await (await bs.read('board-1', 'jpeg-hash-01'))!.arrayBuffer());
    expect(stored).toEqual(tinyJpeg);
  });

  it('never stores HEIC when the browser cannot decode it', async () => {
    const writeBlob = vi.fn(async () => 0);
    const heicBytes = makeFtyp('heic');
    const out = await prepareInWorker(
      { board: 'board-1', name: 'shot.heic', mimeHint: 'image/heic', bytes: heicBytes },
      {
        prepareMedia: () => ({ hash: 'heic-hash', mime: 'image/heic', width: 512, height: 512, dhash: null }),
        convertHeic: async () => null,
        writeBlob,
      },
    );

    expect(out.stored).toBe(false);
    expect(out.convertedFromHeic).toBe(false);
    expect(out.name).toBe('shot.heic');
    expect(writeBlob).not.toHaveBeenCalled();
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
      board: () => 'board-a',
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

    // Picking a single file sends app.file('add-media', ...).
    inputs[0].triggerChange([makeFakeFile('picked.png', tinyPng)]);
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'file').length).toBe(1));
    expect(app.records.filter((r) => r.method === 'file')).toHaveLength(1);
    expect(app.records.find((r) => r.method === 'file')!.args.slice(0, 2)).toEqual(['add-media', 'picked.png']);

    media.destroy();
    expect(inputs[0].removed).toBe(true);
  });

  it('handles readClipboard (success + denied fallback) and no-credentials, no-referrer fetch', async () => {
    const app = createMockApp();
    const win = new FakeEventTarget();
    const { doc } = makeFakeDoc();
    const fetchCalls: Array<{ url: string; init: RequestInit | undefined }> = [];
    const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      fetchCalls.push({ url, init });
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
        return [
          {
            types: ['image/png'],
            getType: async () => new Blob([tinyPng], { type: 'image/png' }),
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
      board: () => 'b1',
      pool,
      fetchFn: fakeFetch,
      clipboard: fakeClipboard,
      win: win as unknown as Window,
      doc,
    });

    media.handleEffect({ kind: 'readClipboard' });
    await vi.waitFor(() => expect(app.records.filter((r) => r.method === 'drop').length).toBe(1));
    expect(app.records.filter((r) => r.method === 'drop')).toHaveLength(1);
    expect((app.records.find((r) => r.method === 'drop')!.args[0] as DropPayload).fromPaste).toBe(true);

    clipAllowed = false;
    media.handleEffect({ kind: 'readClipboard' });
    await vi.waitFor(() => expect(app.records.some((r) => r.method === 'fileFailed' && r.args[0] === 'paste')).toBe(true));
    expect(app.records.find((r) => r.method === 'fileFailed' && r.args[0] === 'paste')).toBeDefined();

    // Fetch image: no credentials, no referrer -> worker -> primeMedia -> app.file.
    media.handleEffect({ kind: 'fetch', url: 'https://cdn.example.com/art.png', purpose: 'media-url:1' });
    // Fetch HTML page: bypasses worker -> app.file directly.
    media.handleEffect({ kind: 'fetch', url: 'https://example.com/page', purpose: 'media-url:2' });
    // Fetch 404: app.fileFailed.
    media.handleEffect({ kind: 'fetch', url: 'https://example.com/fail.png', purpose: 'media-url:3' });
    await vi.waitFor(() => expect(app.records.filter((r) => r.args[0] === 'media-url:1' || r.args[0] === 'media-url:2' || r.args[0] === 'media-url:3').length).toBe(3));

    for (const c of fetchCalls) {
      expect(c.init?.credentials).toBe('omit');
      expect(c.init?.referrerPolicy).toBe('no-referrer');
    }
    expect(app.records.find((r) => r.method === 'file' && r.args[0] === 'media-url:1')?.args[1]).toBe('art.png');
    expect(app.records.find((r) => r.method === 'file' && r.args[0] === 'media-url:2')?.args[1]).toBe('page');
    expect(app.records.find((r) => r.method === 'fileFailed' && r.args[0] === 'media-url:3')?.args[1]).toBe('network');

    // Only https: is fetched; anything else fails with the `network` code and never leaves the page.
    const callsBefore = fetchCalls.length;
    media.handleEffect({ kind: 'fetch', url: 'http://example.com/plain.png', purpose: 'media-url:4' });
    await vi.waitFor(() =>
      expect(app.records.find((r) => r.method === 'fileFailed' && r.args[0] === 'media-url:4')?.args[1]).toBe('network'),
    );
    expect(fetchCalls.length).toBe(callsBefore);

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
    media.destroy();
  });
});
