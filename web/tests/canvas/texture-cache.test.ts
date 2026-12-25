// TextureCache rules without a GPU: stable LOD keys once a file's size is known, fair share before decoding,
// and the core fallback for formats the browser cannot decode.
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Renderer } from 'pixi.js';
import { clearDebugEvents, isCanvasDebug, recentDebugEvents, resetCanvasDebugCache } from '../../src/canvas/debug';
import type { TextRun } from '../../src/canvas/protocol';
import { TextCache } from '../../src/canvas/text';
import { TextureCache, budgetsFor, bytesForSide, pow2Ceil, sideForBytes, type VisibleImage } from '../../src/canvas/textures';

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

describe('TextureCache and pictures still on their way', () => {
  it('asks again for a picture that arrives while it is being looked for', async () => {
    let stored: Blob | undefined;
    let answer: (() => void) | undefined;
    let looked = 0, changes = 0;
    const renderer = { name: 'webgl', texture: { initSource() {} } } as unknown as Renderer;
    const asked: number[] = [];
    const c = new TextureCache(renderer, {
      // The store looks, finds nothing, and its answer takes a while.
      blob: () => { looked += 1; const now = stored; return new Promise((r) => { answer = () => r(now); }); },
    }, () => { changes += 1; }, budgetsFor(false), 1, undefined,
    { decode: (async (r: Asked) => { asked.push(r.side); throw new Error('stop'); }) as never, destroy() {} });
    frame(c, req());
    await flush();
    stored = new Blob([new Uint8Array([1])]);
    c.blobReady('a');
    answer!();
    await flush();
    expect(c.isMissing('a')).toBe(false);
    expect(changes).toBeGreaterThan(0);
    frame(c, req());
    await flush();
    answer!();
    await flush();
    await flush();
    expect([looked, asked.length]).toEqual([2, 1]);
  });
});

describe('TextureCache and what stands in for a picture', () => {
  const setup = () => {
    const files = new Map<string, Blob>();
    const asked: number[] = [];
    const renderer = { name: 'webgl', texture: { initSource() {} } } as unknown as Renderer;
    vi.stubGlobal('ImageData', class { constructor(public data: Uint8ClampedArray, public width: number, public height: number) {} });
    vi.stubGlobal('createImageBitmap', async (d: { width: number; height: number }) => ({ width: d.width, height: d.height, close() {} }));
    const c = new TextureCache(renderer, {
      blob: async (hash) => files.get(hash),
      smallFile: (hash) => (hash === 'a' ? 's' : undefined),
      smallLook: (hash) => (hash === 'a' ? { width: 4, height: 3, data: new Uint8Array(48) } : null),
    }, () => {}, budgetsFor(false), 1, undefined, {
      decode: (async (r: Asked) => {
        asked.push(r.side);
        return { bitmap: { width: r.side, height: r.side, close() {} }, native: [800, 600] };
      }) as never,
      destroy() {},
    });
    // The width of what is drawn after a few frames; undefined for nothing.
    const shown = async (asset = 'a') => {
      let width: number | undefined;
      for (let i = 0; i < 6; i++) {
        c.beginFrame([req({ asset })], false);
        width = c.get(req({ asset }))?.source.width;
        c.endFrame(false);
        await flush();
      }
      return width;
    };
    const arrive = (hash: string) => { files.set(hash, new Blob([new Uint8Array([1])])); c.blobReady(hash); };
    return { c, asked, shown, arrive };
  };
  afterEach(() => { vi.unstubAllGlobals(); });

  it('draws the blur, then the small copy, then the picture, and nothing twice', async () => {
    const { c, asked, shown, arrive } = setup();
    expect(await shown()).toBe(4);
    arrive('s');
    expect(await shown()).toBe(512);
    expect(c.isMissing('a')).toBe(true);
    arrive('a');
    expect(await shown()).toBe(1024);
    expect(asked).toEqual([512, 1024]);
    expect(c.stats().textures).toBe(1);
  });

  it('fits small copies of a crowded board into the budget, each decoded once', async () => {
    const { c, asked } = setup();
    const files = 200;
    const source = (c as unknown as { source: { blob: unknown; smallFile: unknown; smallLook: unknown } }).source;
    source.blob = async (h: string) => (h.startsWith('s') ? new Blob([new Uint8Array([1])]) : undefined);
    source.smallFile = (h: string) => `s${h}`;
    source.smallLook = () => null;
    c.budgets.textureBytes = 96 * MiB;
    const all = Array.from({ length: files }, (_, i) => req({ asset: `p${i}`, width: 600, height: 600 }));
    for (let i = 0; i < 150; i++) {
      c.beginFrame(all, false);
      for (const r of all) c.get(r);
      c.endFrame(false);
      await flush();
    }
    expect(asked.length).toBe(files);
    expect(new Set(asked)).toEqual(new Set([256]));
    expect(c.evictions).toBe(0);
    expect(c.stats().textures).toBe(files);
  });

  it('never goes back to a stand-in, and shows none where the board has none', async () => {
    const { asked, shown, arrive } = setup();
    arrive('a');
    expect(await shown()).toBe(1024);
    arrive('s');
    expect(await shown()).toBe(1024);
    expect(asked).toEqual([1024]);
    expect(await shown('plain')).toBeUndefined();
  });
});

describe('level helpers', () => {
  it('pow2Ceil, sideForBytes, and bytesForSide', () => {
    expect(pow2Ceil(800)).toBe(1024);
    expect(pow2Ceil(1024)).toBe(1024);
    expect(sideForBytes(4 * MiB, 1, false)).toBe(1024);
    expect(sideForBytes(4 * MiB, 1, true)).toBe(512);
    expect(sideForBytes(4 * MiB, 4, false)).toBe(2048);
    expect(bytesForSide(1024, 1, false)).toBe(4 * MiB);
    expect(bytesForSide(2048, 4, false)).toBe(4 * MiB);
  });

  it('budgetsFor scales desktop from deviceMemory (256 MiB..1 GiB, 512 MiB fallback) and keeps phones in 96..192 MiB', () => {
    expect(budgetsFor(false, 16384, undefined).textureBytes).toBe(512 * MiB);
    expect(budgetsFor(false, 16384, 0.5).textureBytes).toBe(256 * MiB);
    expect(budgetsFor(false, 16384, 2).textureBytes).toBe(512 * MiB);
    expect(budgetsFor(false, 16384, 4).textureBytes).toBe(1024 * MiB);
    expect(budgetsFor(false, 16384, 8).textureBytes).toBe(1024 * MiB);
    expect(budgetsFor(true, 16384, undefined).textureBytes).toBe(96 * MiB);
    expect(budgetsFor(true, 16384, 2).textureBytes).toBe(96 * MiB);
    expect(budgetsFor(true, 16384, 4).textureBytes).toBe(128 * MiB);
    expect(budgetsFor(true, 16384, 8).textureBytes).toBe(192 * MiB);
  });
});

describe('TextureCache eviction and stability', () => {
  const texBytes = (side: number) => Math.ceil(side * side * 4 * (4 / 3));
  const uploadAll = async (c: TextureCache, list: VisibleImage[], near: string[] = []) => {
    c.beginFrame(list, false, near);
    for (const r of list) c.get(r);
    c.endFrame(false);
    await flush();
    c.beginFrame(list, false, near);
    for (const r of list) c.get(r);
    c.endFrame(false);
  };

  it('evicts off-screen before near-visible and keeps visible textures up to 1.5x budget', async () => {
    const side = 256;
    const one = texBytes(side); // ~349 KiB
    const budget = Math.ceil(one * 2.1); // fits 2 at budget, 3 at 1.5x hard limit
    const c = cache(async (r) => ({ bitmap: { width: r.side, height: r.side, close() {} }, native: [r.side, r.side] }), { bytes: budget });
    const mk = (asset: string) => req({ asset, width: side, height: side, nativeW: side, nativeH: side, scale: 1, area: side * side });
    const near = mk('near');
    const off = mk('off');
    const v1 = mk('v1');
    const v2 = mk('v2');
    const v3 = mk('v3');
    const nearPfx = TextureCache.prefix('near', false, false);

    // Upload near first (older touched), then off (newer touched).
    await uploadAll(c, [near]);
    await uploadAll(c, [off], [nearPfx]);
    // Adding v1 forces eviction: off must be evicted before near even though near is older.
    await uploadAll(c, [v1], [nearPfx]);
    expect(c.inspect().map((e) => e.fullKey.split(':')[0]).sort()).toEqual(['near', 'v1']);

    // Adding v2 evicts near (no off-screen left), keeping v1.
    await uploadAll(c, [v1, v2]);
    expect(c.inspect().map((e) => e.fullKey.split(':')[0]).sort()).toEqual(['v1', 'v2']);

    // Adding v3 goes over budget (3*one > 2.1*one) but under 1.5x hard limit (3*one <= 3.15*one): no visible eviction.
    await uploadAll(c, [v1, v2, v3]);
    expect(c.inspect().map((e) => e.fullKey.split(':')[0]).sort()).toEqual(['v1', 'v2', 'v3']);

    // Adding v4 crosses 1.5x hard limit: oldest visible (v1) is evicted as a last resort.
    const v4 = mk('v4');
    await uploadAll(c, [v1, v2, v3, v4]);
    const left = c.inspect().map((e) => e.fullKey.split(':')[0]).sort();
    expect(left).not.toContain('v1');
    expect(left).toContain('v4');
    expect(left.length).toBeLessThanOrEqual(3);
  });

  it('downgrades oversized visible images to a smaller cached level before evicting healthy ones', async () => {
    const bigBytes = texBytes(512);
    const smallBytes = texBytes(256);
    const budget = Math.ceil((smallBytes * 3) / 1.5); // hard limit fits ~3x smallBytes
    const c = cache(async (r) => ({ bitmap: { width: r.side, height: r.side, close() {} }, native: [r.side, r.side] }), { bytes: budget });
    const big = req({ asset: 'big', width: 512, height: 512, nativeW: 512, nativeH: 512, scale: 1, area: 1000 });
    const ok = req({ asset: 'ok', width: 256, height: 256, nativeW: 256, nativeH: 256, scale: 1, area: 1000 });
    c.beginFrame([big, ok], false);
    c.get(big);
    c.get(ok);
    // Inject both a higher and smaller cached level for `big` (oversized vs fair share) and an older `ok` entry.
    const internal = c as unknown as {
      entries: Map<string, { texture: { destroy(): void; destroyed: boolean }; bytes: number; touched: number; side: number; prefix: string; path: string; fromMip: boolean }>;
      byPrefix: Map<string, Map<string, unknown>>;
      levels: Map<string, number>;
      deferred: Set<string>;
      gpuBytes: number;
      evictToFit(needed: number, keep: string): boolean;
    };
    const mkEntry = (prefix: string, side: number, bytes: number, touched: number) => ({
      texture: { destroy() { this.destroyed = true; }, destroyed: false },
      bytes, touched, side, prefix, path: 'direct', fromMip: false,
    });
    const bigPfx = TextureCache.prefix('big', false, false);
    const okPfx = TextureCache.prefix('ok', false, false);
    const bigHigh = mkEntry(bigPfx, 512, bigBytes, 200);
    const bigLow = mkEntry(bigPfx, 256, smallBytes, 150);
    const okEntry = mkEntry(okPfx, 256, smallBytes, 10);
    internal.entries.set(`${bigPfx}:512`, bigHigh);
    internal.entries.set(`${bigPfx}:256`, bigLow);
    internal.entries.set(`${okPfx}:256`, okEntry);
    internal.byPrefix.set(bigPfx, new Map([[`${bigPfx}:512`, bigHigh], [`${bigPfx}:256`, bigLow]]));
    internal.byPrefix.set(okPfx, new Map([[`${okPfx}:256`, okEntry]]));
    internal.levels.set(bigPfx, 512);
    internal.gpuBytes = bigBytes + smallBytes + smallBytes;

    // Requesting space for another image must drop big:512 (keeping big:256 and older ok:256) and defer big:512.
    expect(internal.evictToFit(smallBytes, TextureCache.prefix('new', false, false))).toBe(true);
    expect(bigHigh.texture.destroyed).toBe(true);
    expect(bigLow.texture.destroyed).toBe(false);
    expect(okEntry.texture.destroyed).toBe(false);
    expect(internal.levels.get(bigPfx)).toBe(256);
    expect(internal.deferred.has(`${bigPfx}:512`)).toBe(true);
  });

  it('evicts oversized single-level visible images before older healthy ones and resets their hysteresis level', () => {
    const bigBytes = texBytes(512);
    const smallBytes = texBytes(256);
    const budget = Math.ceil((smallBytes * 3) / 1.5);
    const c = cache(async (r) => ({ bitmap: { width: r.side, height: r.side, close() {} }, native: [r.side, r.side] }), { bytes: budget });
    const big = req({ asset: 'big', width: 512, height: 512, nativeW: 512, nativeH: 512, scale: 1, area: 1000 });
    const ok = req({ asset: 'ok', width: 256, height: 256, nativeW: 256, nativeH: 256, scale: 1, area: 1000 });
    c.beginFrame([big, ok], false);
    const internal = c as unknown as {
      entries: Map<string, { texture: { destroy(): void; destroyed: boolean }; bytes: number; touched: number; side: number; prefix: string; path: string; fromMip: boolean }>;
      byPrefix: Map<string, Map<string, unknown>>;
      levels: Map<string, number>;
      gpuBytes: number;
      evictToFit(needed: number, keep: string): boolean;
    };
    const mkEntry = (prefix: string, side: number, bytes: number, touched: number) => ({
      texture: { destroy() { this.destroyed = true; }, destroyed: false },
      bytes, touched, side, prefix, path: 'direct', fromMip: false,
    });
    const bigPfx = TextureCache.prefix('big', false, false);
    const okPfx = TextureCache.prefix('ok', false, false);
    const bigHigh = mkEntry(bigPfx, 512, bigBytes, 200);
    const okEntry = mkEntry(okPfx, 256, smallBytes, 10);
    internal.entries.set(`${bigPfx}:512`, bigHigh);
    internal.entries.set(`${okPfx}:256`, okEntry);
    internal.byPrefix.set(bigPfx, new Map([[`${bigPfx}:512`, bigHigh]]));
    internal.byPrefix.set(okPfx, new Map([[`${okPfx}:256`, okEntry]]));
    internal.levels.set(bigPfx, 512);
    internal.gpuBytes = bigBytes + smallBytes;

    expect(internal.evictToFit(smallBytes, TextureCache.prefix('new', false, false))).toBe(true);
    expect(bigHigh.texture.destroyed).toBe(true);
    expect(okEntry.texture.destroyed).toBe(false);
    expect(internal.levels.has(bigPfx)).toBe(false);
  });

  it('keeps the fair-share level with hysteresis until share drops below 0.5x', async () => {
    const budget = Math.ceil((bytesForSide(1024, 1, true) * 1.1) / (0.9 * 2.5));
    const c = cache(async (r) => ({ bitmap: { width: r.side, height: r.side, close() {} }, native: [r.side, r.side] }), { bytes: budget });
    const a = req({ asset: 'a', width: 1024, height: 1024, nativeW: 1024, nativeH: 1024, scale: 1, area: 1000 });
    // Single image: capBytes = 1.1 * bytes(1024) -> level 1024.
    frame(c, a);
    expect(level(c)).toBe(1024);

    // Competitor cuts A's share to ~0.77x of bytes(1024) (below 1.0x, above 0.5x): keeps 1024.
    const b1 = req({ asset: 'b', width: 1024, height: 1024, nativeW: 1024, nativeH: 1024, scale: 1, area: 430 });
    c.beginFrame([a, b1], false);
    expect(level(c)).toBe(1024);

    // Bigger competitor cuts A's share to ~0.37x of bytes(1024) (< 0.5x): drops to 512.
    const b2 = req({ asset: 'b', width: 1024, height: 1024, nativeW: 1024, nativeH: 1024, scale: 1, area: 2000 });
    c.beginFrame([a, b2], false);
    expect(level(c)).toBe(512);
  });

  it('keeps the previous texture when a higher-level GPU upload throws', async () => {
    let calls = 0;
    const renderer = {
      name: 'webgl',
      texture: { initSource() { if (++calls === 2) throw new Error('gl oom'); } },
    } as unknown as Renderer;
    const c = new TextureCache(renderer, { blob: async () => new Blob([new Uint8Array([1, 2, 3])]) }, () => {}, budgetsFor(false), 1,
      undefined, {
        decode: async (r) => ({ bitmap: { width: r.side, height: r.side, close() {} } as ImageBitmap, path: 'direct' }),
        destroy() {},
      });
    const small = req({ width: 256, height: 256, nativeW: 1024, nativeH: 1024, scale: 1, area: 256 * 256 });
    frame(c, small);
    await flush();
    frame(c, small);
    const oldTex = c.get(small);
    expect(oldTex).toBeDefined();

    // Zoom in so a larger level is decoded and its initSource fails.
    const big = req({ width: 1024, height: 1024, nativeW: 1024, nativeH: 1024, scale: 1, area: 1024 * 1024 });
    frame(c, big);
    await flush();
    frame(c, big);
    const after = c.get(big);
    expect(after).toBe(oldTex);
    expect(after?.destroyed).toBe(false);
    expect(c.stats().uploadFailed).toBe(1);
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
