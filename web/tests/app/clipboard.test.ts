// The rich clipboard write path: one ClipboardItem with text and PNG, with a text-only fallback.
import { describe, expect, it } from 'vitest';
import { writeRichClipboard, type ClipboardItemClass } from '../../src/app/clipboard';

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
    expect(Object.keys(c.entries[0])).toEqual(['text/plain', 'image/png']);
    expect(await c.entries[0]['text/plain'].text()).toBe(payload);
    expect(new Uint8Array(await c.entries[0]['image/png'].arrayBuffer())).toEqual(png);
  });

  it('falls back to the text payload when the browser refuses image writes', async () => {
    const c = harness({ writeThrows: true });
    expect(await writeRichClipboard(payload, png, { clipboard: c.clipboard, ClipboardItem: c.Item })).toBe('text');
    expect(c.writes).toEqual([]);
    expect(c.texts).toEqual([payload]);
  });

  it('uses writeText when ClipboardItem or clipboard.write is missing', async () => {
    const noItem = harness();
    expect(await writeRichClipboard(payload, png, { clipboard: noItem.clipboard })).toBe('text');
    const noWrite = harness({ write: false });
    expect(await writeRichClipboard(payload, png, { clipboard: noWrite.clipboard, ClipboardItem: noWrite.Item })).toBe('text');
    expect(noItem.texts).toEqual([payload]);
    expect(noWrite.texts).toEqual([payload]);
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
    expect(Object.keys(c.entries[0])).toEqual(['text/plain', 'image/png']);
    expect(c.entries[0]['image/png']).toBe(rendered);
  });
});
