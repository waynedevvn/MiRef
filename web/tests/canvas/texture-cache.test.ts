// TextureCache rules without a GPU: stable LOD keys once a file's size is known, fair share before decoding,
// and the core fallback for formats the browser cannot decode.
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Renderer } from 'pixi.js';
import { clearDebugEvents, isCanvasDebug, recentDebugEvents, resetCanvasDebugCache } from '../../src/canvas/debug';
import type { TextRun } from '../../src/canvas/protocol';
import { TextCache } from '../../src/canvas/text';
import { TextureCache, budgetsFor, pow2Ceil, sideForBytes, type VisibleImage } from '../../src/canvas/textures';

const MiB = 1024 * 1024;
const req = (over: Partial<VisibleImage> = {}): VisibleImage => ({
  asset: 'a', nearest: false, gray: false, width: 800, height: 600, scale: 1, area: 480000,
  nativeW: 16384, nativeH: 16384, ...over,
});
const flush = () => new Promise((r) => setTimeout(r, 0));
type Asked = { side: number };

function cache(decode: (r: Asked) => Promise<unknown>, opts: { fallback?: (b: Uint8Array, s: number) => null; bytes?: number } = {}) {
  const budgets = budgetsFor(false);
  if (opts.bytes) budgets.textureBytes = opts.bytes;
  const renderer = { name: 'webgl', texture: { initSource() {} } } as unknown as Renderer;
  return new TextureCache(renderer, { blob: async () => new Blob([new Uint8Array([1, 2, 3])]) }, () => {}, budgets, 1,
    undefined, { decode: decode as never, destroy() {} }, opts.fallback);
}
const frame = (c: TextureCache, r: VisibleImage) => { c.beginFrame([r], false); c.get(r); c.endFrame(false); };
const level = (c: TextureCache) => (c as unknown as { levels: Map<string, number> }).levels.get(TextureCache.prefix('a', false, false));

describe('TextureCache levels', () => {
  it('keeps a power-of-two level after the native size is learned (same mip key)', async () => {
    const asked: number[] = [];
    const c = cache(async (r) => {
      asked.push(r.side);
      return { bitmap: { width: 800, height: 600, close() {} }, native: [800, 600] };
    });
    const r = req({ scale: 1.2 }); // 960 px wanted: level 1024, more than the 800 px file has
    frame(c, r);
    const first = level(c);
    await flush();
    frame(c, r);
    expect(level(c)).toBe(first);
    expect(first).toBe(1024);
    expect(asked).toEqual([1024]);
  });

  it('caps the level by the fair share before decoding', async () => {
    const asked: number[] = [];
    const c = cache(async (r) => { asked.push(r.side); throw new Error('stop'); }, { bytes: 4 * MiB });
    frame(c, req({ width: 4000, height: 4000, scale: 1, nativeW: 4000, nativeH: 4000, area: 1e6 }));
    await flush();
    expect(asked.length).toBe(1);
    expect(asked[0] * asked[0] * 4 * (4 / 3)).toBeLessThanOrEqual(4 * MiB * 0.9 * 2.5);
  });

  it('asks the core to decode what the browser cannot', async () => {
    const calls: [number, number][] = [];
    const c = cache(async () => { throw new Error('createImageBitmap: unsupported'); }, {
      fallback: (b, s) => { calls.push([b.length, s]); return null; },
    });
    frame(c, req({ scale: 0.25 }));
    await flush();
    await flush();
    expect(calls).toEqual([[3, 256]]);
  });
});

describe('level helpers', () => {
  it('pow2Ceil and sideForBytes', () => {
    expect(pow2Ceil(800)).toBe(1024);
    expect(pow2Ceil(1024)).toBe(1024);
    expect(sideForBytes(4 * MiB, 1, false)).toBe(1024);
    expect(sideForBytes(4 * MiB, 1, true)).toBe(512);
    expect(sideForBytes(4 * MiB, 4, false)).toBe(2048);
  });
});

describe('safe guards and canvas diagnostics', () => {
  afterEach(() => {
    delete (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas;
    resetCanvasDebugCache();
    clearDebugEvents();
    vi.restoreAllMocks();
  });

  it('matches only explicit debug=canvas query flag or global toggle', () => {
    expect(isCanvasDebug('')).toBe(false);
    expect(isCanvasDebug('?debug=1')).toBe(false);
    expect(isCanvasDebug('?debug=canvas')).toBe(true);
    expect(isCanvasDebug('?foo=1&debug=canvas&bar=2')).toBe(true);
    expect(isCanvasDebug('?debug=canvas2')).toBe(false);
    (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas = true;
    expect(isCanvasDebug('')).toBe(true);
  });

  it('skips GPU upload and closes bitmap when decoded dimensions are empty', async () => {
    let closed = false;
    let initCalls = 0;
    const budgets = budgetsFor(true, 4096);
    const renderer = { name: 'webgl', texture: { initSource() { initCalls++; } } } as unknown as Renderer;
    const c = new TextureCache(renderer, { blob: async () => new Blob([new Uint8Array([1, 2, 3])]) }, () => {}, budgets, 1,
      undefined, {
        decode: async () => ({ bitmap: { width: 0, height: 2000, close() { closed = true; } } as ImageBitmap, path: 'direct' }),
        destroy() {},
      });
    const r = req({ width: 4000, height: 2000, nativeW: 4000, nativeH: 2000 });
    frame(c, r);
    await flush();
    frame(c, r);
    expect(closed).toBe(true);
    expect(initCalls).toBe(0);
    expect(c.stats().textures).toBe(0);
  });

  it('logs image decode path, sides, and byte sizes when diagnostics are enabled', async () => {
    const info = vi.spyOn(console, 'info').mockImplementation(() => {});
    (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas = true;
    const c = cache(async () => ({
      bitmap: { width: 1024, height: 576, close() {} },
      native: [3840, 2160] as [number, number],
      path: 'resize' as const,
    }));
    const r = req({ width: 1000, height: 562, scale: 1 });
    frame(c, r);
    await flush();
    frame(c, r);
    expect(info).toHaveBeenCalled();
    const upload = recentDebugEvents().find((e) => e.tag === 'img:upload');
    expect(upload?.data).toMatchObject({ side: 1024, bw: 1024, bh: 576, path: 'resize', fromMip: false });
    expect(c.inspect()).toEqual([expect.objectContaining({ side: 1024, path: 'resize', fromMip: false })]);
  });

  it('TextCache recovers from destroyed textures, rejects short masks, and logs diagnostics', () => {
    const info = vi.spyOn(console, 'info').mockImplementation(() => {});
    (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas = true;
    const renderer = { name: 'webgl', texture: { initSource() {} } } as unknown as Renderer;
    let calls = 0;
    const tc = new TextCache(renderer, (text) => {
      calls++;
      if (text === 'short') return { width: 4, height: 4, left: 0, top: 0, data: new Uint8Array(2) };
      const data = new Uint8Array(8 * 4);
      data.fill(200);
      return { width: 8, height: 4, left: 0, top: -4, data };
    }, 1024 * 1024);
    const run = (text: string): TextRun => ({
      text, family: 'Open Sans', size: 13, weight: 400, italic: false, color: 0x202936ff, spacing: 0, x: 0, baseline: 10,
    });
    tc.beginFrame();
    expect(tc.get(run('short'), 2, true)).toBeNull();
    const first = tc.get(run('Linh Vo'), 2, true);
    expect(first).not.toBeNull();
    expect(calls).toBe(2);
    // Simulate a destroyed texture in cache: TextCache must re-raster instead of handing back a destroyed texture.
    first!.texture.destroy(true);
    tc.beginFrame();
    const recovered = tc.get(run('Linh Vo'), 2, true);
    expect(recovered).not.toBeNull();
    expect(recovered!.texture.destroyed).toBe(false);
    expect(calls).toBe(3);
    const makeEv = recentDebugEvents().find((e) => e.tag === 'text:make' && e.data.text === 'Linh Vo');
    expect(makeEv?.data).toMatchObject({ text: 'Linh Vo', w: 8, h: 4, nonZero: 32 });
    expect(info).toHaveBeenCalled();
  });
});
