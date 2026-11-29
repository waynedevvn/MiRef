// Unit tests for canvas diagnostics: cached debug flag, zero-cost normal mode, per-frame null text run reasons,
// fresh upload GL error sampling, blank-mask detection, and eviction/upload failure counters. No GPU required.
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Renderer } from 'pixi.js';
import {
  clearDebugEvents,
  debugGlError,
  glErrorName,
  glErrorStats,
  isCanvasDebug,
  resetCanvasDebugCache,
} from '../../src/canvas/debug';
import type { TextRun } from '../../src/canvas/protocol';
import { TextCache, runKey, zoomStep } from '../../src/canvas/text';
import { TextureCache, budgetsFor, type VisibleImage } from '../../src/canvas/textures';

const run = (text: string, over: Partial<TextRun> = {}): TextRun => ({
  text,
  family: 'Open Sans',
  size: 13,
  weight: 400,
  italic: false,
  color: 0x202936ff,
  spacing: 0,
  x: 0,
  baseline: 10,
  ...over,
});

const solidMask = (w = 8, h = 4, alpha = 200) => {
  const data = new Uint8Array(w * h);
  data.fill(alpha);
  return { width: w, height: h, left: 0, top: -h, data };
};

const flush = () => new Promise((r) => setTimeout(r, 0));

describe('canvas diagnostics flag caching & zero-cost normal mode', () => {
  afterEach(() => {
    delete (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas;
    resetCanvasDebugCache();
    clearDebugEvents();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('caches location.search check once so normal runs do not re-read location or run regex', () => {
    let reads = 0;
    const loc = {
      get search() {
        reads++;
        return '?foo=1';
      },
    };
    vi.stubGlobal('location', loc);
    resetCanvasDebugCache();

    expect(isCanvasDebug()).toBe(false);
    expect(isCanvasDebug()).toBe(false);
    expect(isCanvasDebug()).toBe(false);
    expect(reads).toBe(1);

    resetCanvasDebugCache();
    expect(isCanvasDebug()).toBe(false);
    expect(reads).toBe(2);
  });

  it('never calls gl.getError() or records per-frame arrays when debug is off', () => {
    let glCalls = 0;
    const renderer = {
      name: 'webgl',
      gl: { getError: () => { glCalls++; return 0x0505; } },
      texture: { initSource() {} },
    } as unknown as Renderer;

    resetCanvasDebugCache();
    expect(isCanvasDebug()).toBe(false);
    expect(debugGlError(renderer, 'test')).toBeNull();
    expect(glCalls).toBe(0);

    const tc = new TextCache(renderer, (t) => (t === 'ok' ? solidMask() : null), 1024 * 1024);
    tc.beginFrame();
    expect(tc.get(run('ok'), 1, true)).not.toBeNull();
    expect(tc.get(run('missing'), 1, true)).toBeNull();
    expect(glCalls).toBe(0);
    expect(tc.stats().masksMade).toBe(1);
    expect(tc.frameNullRuns()).toEqual([]);
    expect(tc.frameFreshUploadGlErrors()).toEqual([]);
  });
});

describe('TextCache per-frame null reasons, fresh GL error sampling & counters', () => {
  afterEach(() => {
    delete (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas;
    resetCanvasDebugCache();
    clearDebugEvents();
    vi.restoreAllMocks();
  });

  it('keeps the nearest level when the new source is destroyed during upload', () => {
    let destroyNext = false;
    const renderer = {
      name: 'webgl',
      texture: { initSource(src: { destroy(): void }) { if (destroyNext) src.destroy(); } },
    } as unknown as Renderer;
    const tc = new TextCache(renderer, () => solidMask(), 1024 * 1024);
    const r = run('Keep me');
    tc.beginFrame();
    const first = tc.get(r, 1, true);
    expect(first).not.toBeNull();
    tc.endFrame();
    expect(zoomStep(4)).not.toBe(zoomStep(1));
    destroyNext = true;
    tc.beginFrame();
    const second = tc.get(r, 4, true);
    expect(second).not.toBeNull();
    expect(second!.texture).toBe(first!.texture);
  });

  it('classifies no-raster-yet on first null mask and empty-cached on subsequent frames at same step', () => {
    vi.spyOn(console, 'info').mockImplementation(() => {});
    (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas = true;
    const renderer = { name: 'webgl', texture: { initSource() {} } } as unknown as Renderer;
    let calls = 0;
    const tc = new TextCache(renderer, () => { calls++; return null; }, 1024 * 1024);
    const r = run('Linh Vo');
    const expectedStep = zoomStep(1.5);

    // Frame 1: raster attempted, returns null -> no-raster-yet (and caches empty at step).
    tc.beginFrame();
    expect(tc.get(r, 1.5, true, 42, 3)).toBeNull();
    expect(calls).toBe(1);
    expect(tc.stats().frameNullTotal).toBe(1);
    expect(tc.stats().frameNullByReason).toEqual({
      'empty-cached': 0,
      'no-raster-yet': 1,
      'texture-destroyed': 0,
      'upload-error': 0,
    });
    expect(tc.frameNullRuns()).toEqual([
      {
        key: runKey(r),
        text: 'Linh Vo',
        step: Number(expectedStep.toFixed(4)),
        reason: 'no-raster-yet',
        nodeId: 42,
        runIndex: 3,
      },
    ]);

    // Frame 2: same step -> skipped because empty-cached at step.
    tc.beginFrame();
    expect(tc.get(r, 1.5, true, 42, 3)).toBeNull();
    expect(calls).toBe(1);
    expect(tc.stats().frameNullTotal).toBe(1);
    expect(tc.stats().frameNullByReason['empty-cached']).toBe(1);
    expect(tc.frameNullRuns()[0]).toMatchObject({ text: 'Linh Vo', reason: 'empty-cached', nodeId: 42, runIndex: 3 });
  });

  it('classifies upload-error when initSource throws without poisoning empty cache', () => {
    vi.spyOn(console, 'info').mockImplementation(() => {});
    (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas = true;
    let failUpload = true;
    const renderer = {
      name: 'webgl',
      texture: {
        initSource() {
          if (failUpload) throw new Error('texImage2D failed');
        },
      },
    } as unknown as Renderer;
    const tc = new TextCache(renderer, () => solidMask(), 1024 * 1024);
    const r = run('Status');

    tc.beginFrame();
    expect(tc.get(r, 2, true, 7, 1)).toBeNull();
    expect(tc.stats().uploadErrors).toBe(1);
    expect(tc.stats().emptyCached).toBe(0);
    expect(tc.stats().frameNullByReason['upload-error']).toBe(1);
    expect(tc.frameNullRuns()[0]).toMatchObject({ text: 'Status', reason: 'upload-error', nodeId: 7, runIndex: 1 });

    // Next frame succeeds because upload error did not add to empty cache.
    failUpload = false;
    tc.beginFrame();
    expect(tc.get(r, 2, true, 7, 1)).not.toBeNull();
    expect(tc.stats().masksMade).toBe(1);
    expect(tc.stats().frameNullTotal).toBe(0);
  });

  it('classifies texture-destroyed when newly uploaded texture is already destroyed or cannot recover', () => {
    vi.spyOn(console, 'info').mockImplementation(() => {});
    (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas = true;

    // Case A: source becomes destroyed during initSource.
    const destroyingRenderer = {
      name: 'webgl',
      texture: {
        initSource(src: { destroy(): void }) {
          src.destroy();
        },
      },
    } as unknown as Renderer;
    const tcA = new TextCache(destroyingRenderer, () => solidMask(), 1024 * 1024);
    tcA.beginFrame();
    expect(tcA.get(run('Cell A'), 1, true)).toBeNull();
    expect(tcA.stats().frameNullByReason['upload-error']).toBe(1);

    // Case B: cached texture is destroyed and re-raster returns null.
    const normalRenderer = { name: 'webgl', texture: { initSource() {} } } as unknown as Renderer;
    let allowRaster = true;
    const tcB = new TextCache(normalRenderer, () => (allowRaster ? solidMask() : null), 1024 * 1024);
    const r = run('Cell B');
    tcB.beginFrame();
    const first = tcB.get(r, 1, true);
    expect(first).not.toBeNull();
    first!.texture.destroy(true);

    allowRaster = false;
    tcB.beginFrame();
    expect(tcB.get(r, 1, true)).toBeNull();
    expect(tcB.stats().destroyedRecoveries).toBe(1);
    expect(tcB.stats().frameNullByReason['texture-destroyed']).toBe(1);
  });

  it('samples fresh uploads that report a GL error and detects all-zero blank masks', () => {
    vi.spyOn(console, 'info').mockImplementation(() => {});
    (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas = true;
    let nextErr = 0x0505; // OUT_OF_MEMORY
    const renderer = {
      name: 'webgl',
      gl: {
        getError() {
          const e = nextErr;
          nextErr = 0;
          return e;
        },
      },
      texture: { initSource() {} },
    } as unknown as Renderer;

    const tc = new TextCache(renderer, (text) => (text === 'Blank' ? solidMask(6, 4, 0) : solidMask(8, 4, 255)), 1024 * 1024);
    const r1 = run('Owner');
    const r2 = run('Blank');

    tc.beginFrame();
    expect(tc.get(r1, 2, true, 10, 0)).not.toBeNull();
    expect(tc.get(r2, 2, true, 10, 1)).not.toBeNull();

    expect(glErrorName(0x0505)).toBe('OUT_OF_MEMORY');
    expect(glErrorStats().count).toBe(1);
    expect(glErrorStats().last).toMatchObject({ code: 0x0505, name: 'OUT_OF_MEMORY', tag: 'text:make' });
    expect(tc.stats().frameFreshUploadGlErrorCount).toBe(1);
    expect(tc.frameFreshUploadGlErrors()).toEqual([
      expect.objectContaining({
        key: runKey(r1),
        text: 'Owner',
        glErr: 0x0505,
        glErrName: 'OUT_OF_MEMORY',
        w: 8,
        h: 4,
        nonZero: 32,
        nodeId: 10,
        runIndex: 0,
      }),
    ]);
    expect(tc.stats().frameBlankMaskCount).toBe(1);
    expect(tc.frameBlankMasks()[0]).toMatchObject({ text: 'Blank', w: 6, h: 4, nodeId: 10, runIndex: 1 });

    // Next frame: cached hit is no longer a fresh upload.
    tc.beginFrame();
    expect(tc.get(r1, 2, true, 10, 0)).not.toBeNull();
    expect(tc.frameFreshUploadGlErrors()).toEqual([]);
  });

  it('tracks text evictions and image upload failures', async () => {
    vi.spyOn(console, 'info').mockImplementation(() => {});
    (globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas = true;
    const renderer = { name: 'webgl', texture: { initSource() {} } } as unknown as Renderer;
    // Budget fits 1 mask (10*10*4 = 400 bytes), not 2.
    const tc = new TextCache(renderer, () => solidMask(10, 10), 400);
    tc.beginFrame();
    tc.get(run('First'), 1, true);
    tc.endFrame();
    tc.beginFrame();
    tc.get(run('Second'), 1, true);
    tc.endFrame();
    expect(tc.stats().masksMade).toBe(2);
    expect(tc.stats().evictions).toBe(1);

    // Image upload failure catches initSource errors, closes bitmap, and counts uploadFailed.
    let closed = false;
    const failingRenderer = {
      name: 'webgl',
      texture: { initSource() { throw new Error('gl upload failed'); } },
    } as unknown as Renderer;
    const cache = new TextureCache(
      failingRenderer,
      { blob: async () => new Blob([new Uint8Array([1, 2, 3])]) },
      () => {},
      budgetsFor(true, 4096),
      1,
      undefined,
      {
        decode: async () => ({ bitmap: { width: 128, height: 128, close() { closed = true; } } as ImageBitmap, path: 'direct' }),
        destroy() {},
      },
    );
    const r: VisibleImage = {
      asset: 'img1', nearest: false, gray: false, width: 128, height: 128, scale: 1, area: 16384, nativeW: 128, nativeH: 128,
    };
    cache.beginFrame([r], false);
    cache.get(r);
    cache.endFrame(false);
    await flush();
    cache.beginFrame([r], false);
    cache.get(r);
    cache.endFrame(false);
    expect(closed).toBe(true);
    expect(cache.stats().uploadFailed).toBe(1);
    expect(cache.stats().textures).toBe(0);
  });
});
