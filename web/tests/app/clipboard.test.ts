// The rich clipboard write path: one ClipboardItem with text and PNG, with a text-only fallback.
import { describe, expect, it } from 'vitest';
import type { ImageOutput } from '../../src/api';
import {
  copyOutput, downloadOutputs, parseSaveAsName, writeRichClipboard, clipboardPlainText, MIREF_CLIPBOARD_TYPE,
  type ClipboardItemClass, type OutputSources,
} from '../../src/app/clipboard';
import { editRgba, IDENTITY_EDIT } from '../../src/canvas/edit-output';

const payload = 'miref-items:v2:{"items":[]}';
const png = new Uint8Array([137, 80, 78, 71, 1, 2, 3]);

/** Records `write`/`writeText` calls and the entries each ClipboardItem was built from. */
function harness(options: { write?: boolean; writeThrows?: boolean } = {}) {
  const writes: ClipboardItem[][] = [];
  const texts: string[] = [];
  const entries: Record<string, Blob>[] = [];
  class Item {
    constructor(items: Record<string, Blob>) { entries.push(items); }
  }
  const clipboard = {
    writeText: async (text: string) => { texts.push(text); },
    ...(options.write === false ? {} : {
      write: async (items: ClipboardItem[]) => {
        if (options.writeThrows) throw new DOMException('not allowed', 'NotAllowedError');
        writes.push(items);
      },
    }),
  };
  return { writes, texts, entries, clipboard, Item: Item as unknown as ClipboardItemClass };
}

describe('writeRichClipboard', () => {
  it('writes text and PNG as one clipboard item, without a separate text write', async () => {
    const c = harness();
    expect(await writeRichClipboard(payload, png, { clipboard: c.clipboard, ClipboardItem: c.Item })).toBe('rich');
    expect(c.writes).toHaveLength(1);
    expect(c.texts).toEqual([]);
    expect(Object.keys(c.entries[0])).toEqual([MIREF_CLIPBOARD_TYPE, 'image/png']);
    expect(await c.entries[0][MIREF_CLIPBOARD_TYPE].text()).toBe(payload);
    expect(new Uint8Array(await c.entries[0]['image/png'].arrayBuffer())).toEqual(png);
  });

  it('never leaks raw MiRef JSON to writeText when the browser refuses image writes', async () => {
    const c = harness({ writeThrows: true });
    expect(await writeRichClipboard(payload, png, { clipboard: c.clipboard, ClipboardItem: c.Item })).toBe('none');
    expect(c.writes).toEqual([]);
    expect(c.texts).toEqual([]);

    // Text-only note selections fall back to their human-readable text, not JSON.
    const note = 'miref-items:v2:{"items":[{"kind":"note","text":"Buy milk"}]}';
    expect(await writeRichClipboard(note, png, { clipboard: c.clipboard, ClipboardItem: c.Item })).toBe('text');
    expect(c.texts).toEqual(['Buy milk']);
  });

  it('uses writeText only for human-readable text when ClipboardItem or clipboard.write is missing', async () => {
    const noItem = harness();
    expect(await writeRichClipboard(payload, png, { clipboard: noItem.clipboard })).toBe('none');
    const noWrite = harness({ write: false });
    expect(await writeRichClipboard(payload, png, { clipboard: noWrite.clipboard, ClipboardItem: noWrite.Item })).toBe('none');
    expect(noItem.texts).toEqual([]);
    expect(noWrite.texts).toEqual([]);

    const note = 'miref-items:v2:{"items":[{"kind":"note","text":"Buy milk"}]}';
    expect(await writeRichClipboard(note, png, { clipboard: noItem.clipboard })).toBe('text');
    expect(noItem.texts).toEqual(['Buy milk']);
  });

  it('writes private MiRef payload without PNG on cut and skips custom type when unsupported', async () => {
    const c = harness();
    expect(await writeRichClipboard(payload, null, { clipboard: c.clipboard, ClipboardItem: c.Item })).toBe('rich');
    expect(Object.keys(c.entries[0])).toEqual([MIREF_CLIPBOARD_TYPE]);

    const safari = promiseHarness([]);
    expect(await writeRichClipboard(payload, png, safari.deps)).toBe('rich');
    expect(Object.keys(safari.entries[0])).toEqual(['image/png']);
    expect(safari.texts).toEqual([]);
  });

  it('copies an image-only selection as a single PNG flavour', async () => {
    const c = harness();
    expect(await writeRichClipboard('', png, { clipboard: c.clipboard, ClipboardItem: c.Item })).toBe('rich');
    expect(Object.keys(c.entries[0])).toEqual(['image/png']);
    expect(c.entries[0]['image/png'].size).toBe(png.byteLength);
    // Without image support an image-only copy has nothing safe to fall back to.
    const unsupported = harness();
    expect(await writeRichClipboard('', png, { clipboard: unsupported.clipboard })).toBe('none');
    expect(unsupported.texts).toEqual([]);
  });

  it('accepts a Blob directly from the Pixi renderer without re-encoding bytes', async () => {
    const c = harness();
    const rendered = new Blob([png], { type: 'image/png' });
    expect(await writeRichClipboard(payload, rendered, { clipboard: c.clipboard, ClipboardItem: c.Item })).toBe('rich');
    expect(Object.keys(c.entries[0])).toEqual([MIREF_CLIPBOARD_TYPE, 'image/png']);
    expect(c.entries[0]['image/png']).toBe(rendered);
  });

  it('only exposes human-readable text for ungrouped text-only board selections', () => {
    const note = 'miref-items:v2:{"items":[{"kind":"note","text":"Buy milk"}]}';
    const groupedNote = 'miref-items:v2:{"items":[{"kind":"note","text":"Buy milk"}],"groups":{"g1":{"name":"G"}}}';
    expect(clipboardPlainText(note)).toBe('Buy milk');
    expect(clipboardPlainText(groupedNote)).toBeNull();
    expect(clipboardPlainText(payload)).toBeNull();
    expect(clipboardPlainText('miref-items:v2:{"items":[{"kind":"image","text":""}]}')).toBeNull();
  });
});

// ---- Per-image outputs (`imageOutputs`) ----

const webp = new Uint8Array([82, 73, 70, 70, 9, 9]);
const item = (over: Partial<ImageOutput> = {}): ImageOutput =>
  ({ board: 'b1', hash: 'h1', mime: 'image/webp', name: 'cat.webp', edit: null, ...over });

/** Promise-aware ClipboardItem recorder with a `supports` list. */
function promiseHarness(supported: string[] = []) {
  const entries: Record<string, Blob | Promise<Blob>>[] = [];
  class Item {
    static supports(type: string) { return supported.includes(type); }
    constructor(items: Record<string, Blob | Promise<Blob>>) { entries.push(items); }
  }
  const texts: string[] = [];
  // Like a browser: the write settles with its promise entries and fails when one rejects.
  const clipboard = {
    writeText: async (t: string) => { texts.push(t); },
    write: async () => { await Promise.all(Object.values(entries.at(-1) ?? {})); },
  };
  return { entries, texts, deps: { clipboard, ClipboardItem: Item as unknown as ClipboardItemClass } };
}

/** Output sources over an in-memory store; records what was read, edited and downloaded. */
function sources(stored: Record<string, Uint8Array>, local = true) {
  const log: string[] = [];
  const failures: string[] = [];
  const src: OutputSources = {
    has: () => local,
    read: async (_board, hash, mime) => {
      log.push(`read:${hash}`);
      const bytes = stored[hash];
      if (!bytes) throw new Error('timeout');
      return new Blob([bytes as Uint8Array<ArrayBuffer>], { type: mime });
    },
    edit: async (_source, it) => { log.push(`edit:${it.hash}`); return new Blob(['edited'], { type: 'image/png' }); },
    toPng: async () => { log.push('toPng'); return new Blob(['compat'], { type: 'image/png' }); },
    render: async () => { log.push('render'); return new Blob(['render'], { type: 'image/png' }); },
    download: (name) => { log.push(`download:${name}`); },
    failed: (n, total) => { failures.push(total === undefined ? String(n) : `${n}/${total}`); },
    copiedAsPng: () => { log.push('copiedAsPng'); },
  };
  return { src, log, failures };
}

describe('copyOutput', () => {
  it('puts the exact original next to a PNG rendition only when ClipboardItem.supports accepts its type', async () => {
    const yes = promiseHarness([MIREF_CLIPBOARD_TYPE, 'web image/webp']);
    const s = sources({ h1: webp });
    const imagePayload = 'miref-items:v2:' + JSON.stringify({
      items: [{ kind: 'image', asset: 'h1', linkedImage: { forAsset: 'h1' } }],
    });
    expect(await copyOutput(imagePayload, item(), null, s.src, yes.deps)).toBe('rich');
    expect(Object.keys(yes.entries[0])).toEqual([MIREF_CLIPBOARD_TYPE, 'web image/webp', 'image/png']);
    expect(new Uint8Array(await (await yes.entries[0]['web image/webp']).arrayBuffer())).toEqual(webp);
    expect(await (await yes.entries[0]['image/png']).text()).toBe('compat');
    const rich = await (await yes.entries[0][MIREF_CLIPBOARD_TYPE]).text();
    const bundle = JSON.parse(rich.slice('miref-items:v2:'.length));
    expect(bundle.items).toEqual([{ kind: 'image', asset: 'h1' }]);
    expect(Uint8Array.from(atob(bundle.originals.h1), (byte) => byte.charCodeAt(0))).toEqual(webp);

    expect(s.log).toEqual(['read:h1', 'toPng']);

    // Without the original's type, "Copy image" writes the PNG rendition and says so.
    const no = promiseHarness([]);
    const t = sources({ h1: webp });
    await copyOutput('', item(), null, t.src, no.deps);
    expect(Object.keys(no.entries[0])).toEqual(['image/png']);
    expect(t.log.at(-1)).toBe('copiedAsPng');
  });

  it('"Copy image" of an unreadable original fails instead of copying a screen render', async () => {
    const c = promiseHarness();
    const s = sources({});
    const fallback = { rect: [0, 0, 10, 10] as [number, number, number, number], scale: 1, nodeIds: [1] };
    expect(await copyOutput('', item(), fallback, s.src, c.deps)).toBe('none');
    expect(s.log).not.toContain('render');
    expect(s.failures).toEqual(['1']);
  });

  it('writes an edited image as its PNG only', async () => {
    const c = promiseHarness(['image/webp']);
    const s = sources({ h1: webp });
    await copyOutput('', item({ edit: IDENTITY_EDIT, name: 'cat.png' }), null, s.src, c.deps);
    expect(Object.keys(c.entries[0])).toEqual(['image/png']);
    expect(await (await c.entries[0]['image/png']).text()).toBe('edited');
    expect(s.log).toEqual(['read:h1', 'edit:h1']);
  });

  it('Cmd/Ctrl+C of an original that is not stored here writes the private payload now, and the render when it does not come', async () => {
    const c = promiseHarness([MIREF_CLIPBOARD_TYPE]);
    const s = sources({}, false);
    const fallback = { rect: [0, 0, 10, 10] as [number, number, number, number], scale: 1, nodeIds: [1] };
    expect(await copyOutput(payload, item(), fallback, s.src, c.deps)).toBe('rich');
    expect(Object.keys(c.entries[0])).toEqual([MIREF_CLIPBOARD_TYPE, 'image/png']);
    expect(await (await c.entries[0]['image/png']).text()).toBe('render');
    expect(s.log).toEqual(['read:h1', 'render']);
  });
});

describe('downloadOutputs', () => {
  it('downloads in order and reports the outputs whose original could not be read', async () => {
    const s = sources({ a: webp, c: webp });
    const batch = [item({ hash: 'a', name: 'a.webp' }), item({ hash: 'b', name: 'b.webp' }),
      item({ hash: 'c', name: 'c.png', edit: IDENTITY_EDIT })];
    expect(await downloadOutputs(batch, s.src)).toBe(1);
    expect(s.log.filter((l) => l.startsWith('download'))).toEqual(['download:a.webp', 'download:c.png']);
    expect(s.failures).toEqual(['1/3']); // once, after every blob was read
  });
});

describe('editRgba', () => {
  /** 4 x 2: left half red, right half blue. */
  const surface = () => {
    const data = new Uint8ClampedArray(4 * 2 * 4);
    for (let i = 0; i < 8; i++) data.set(i % 4 < 2 ? [220, 40, 40, 255] : [40, 40, 220, 255], i * 4);
    return { width: 4, height: 2, data };
  };

  it('crops at source resolution, flips, masks and grays like the desktop export', () => {
    // Same case as the Rust `save_image_applies_crop_flip_mask_and_adjust`: the flipped right half starts blue.
    const right = editRgba(surface(), { ...IDENTITY_EDIT, crop: [0.5, 0, 0.5, 1], flipX: true });
    expect([right.width, right.height]).toEqual([2, 2]);
    expect([...right.data.slice(0, 3)]).toEqual([40, 40, 220]);
    const square = { width: 4, height: 4, data: new Uint8ClampedArray(64).fill(255) };
    const oval = editRgba(square, { ...IDENTITY_EDIT, shape: 'ellipse' });
    expect([oval.data[3], oval.data[(2 * 4 + 2) * 4 + 3]]).toEqual([0, 255]);
    const gray = editRgba(surface(), { ...IDENTITY_EDIT, grayscale: true });
    expect([...gray.data.slice(0, 3)]).toEqual([100, 100, 100]);
  });

  it('applies Adjust Color with the core transfer (+0.5 exposure doubles a dark value)', () => {
    const data = new Uint8ClampedArray([64, 64, 64, 255]);
    const adjust = { exposure: 0.5, contrast: 0, highlights: 0, shadows: 0, saturation: 0, temperature: 0, tint: 0,
      sepia: 0, sharpness: 0 };
    const out = editRgba({ width: 1, height: 1, data }, { ...IDENTITY_EDIT, adjust });
    expect([...out.data]).toEqual([128, 128, 128, 255]);
  });
});

describe('parseSaveAsName', () => {
  it('normalizes extension, trims whitespace, rejects blanks, and sanitizes filename chars', () => {
    expect(parseSaveAsName('My Board', 'Old.mir')).toEqual({ fileName: 'My Board.mir', stem: 'My Board' });
    expect(parseSaveAsName('  New.MIR  ', 'Old.mir')).toEqual({ fileName: 'New.mir', stem: 'New' });
    expect(parseSaveAsName('Art/Draft:1?', 'Old.mir')).toEqual({ fileName: 'ArtDraft1.mir', stem: 'Art/Draft:1?' });
    expect(parseSaveAsName('   ', 'Old.mir')).toBeNull();
    expect(parseSaveAsName('.mir', 'Old.mir')).toBeNull();
  });
});
