// Unit tests for the web distance-field glyph layer: shader source/validation, sub-rect WebGL2 uploads,
// ordered page spans, strike swaps, live-node tracking, context restore and raster caching.
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { Container, Mesh, type Renderer, type TextureSource } from 'pixi.js';
import type { GlyphRun, GlyphStats, GlyphUpload } from '../api';
import { scheduleCanvasFonts } from '../app/fonts';
import {
  buildGlyphFragmentSource,
  buildGlyphVertexSource,
  checkGlyphProgram,
  createGlyphProgram,
} from './glyph-shader';
import {
  FLOATS_PER_GLYPH,
  FLOATS_PER_VERTEX,
  GlyphLayer,
  VERTEX_STRIDE_BYTES,
  WEB_GLYPH_MS,
  glyphSpans,
  writePremultipliedTint,
  type GlyphBridge,
} from './glyphs';
import type { TextRun } from './protocol';
import { TextCache, type RasterText } from './text';

const makeTextRun = (text: string, over: Partial<TextRun> = {}): TextRun => ({
  text,
  family: 'Open Sans',
  size: 20,
  weight: 400,
  italic: false,
  color: 0xff8040ff,
  spacing: 0,
  x: 10,
  baseline: 30,
  ...over,
});

/** Makes 6 vertices (54 floats) for one glyph quad with distinct coordinates, uvs, em, and premultiplied colour. */
function makeGlyphVerts(
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  u0: number,
  v0: number,
  em: number,
  rgba: [number, number, number, number],
): number[] {
  const [r, g, b, a] = rgba;
  const u1 = u0 + 24;
  const v1 = v0 + 32;
  return [
    x0, y0, u0, v0, em, r, g, b, a,
    x1, y0, u1, v0, em, r, g, b, a,
    x0, y1, u0, v1, em, r, g, b, a,
    x0, y1, u0, v1, em, r, g, b, a,
    x1, y0, u1, v0, em, r, g, b, a,
    x1, y1, u1, v1, em, r, g, b, a,
  ];
}

interface SubImageCall {
  target: number;
  level: number;
  x: number;
  y: number;
  w: number;
  h: number;
  format: number;
  type: number;
  data: Uint8Array;
  boundTex: object | null;
}

function createMockWebGL2Renderer(opts: {
  webGLVersion?: number;
  name?: string;
  linkOk?: boolean;
  withInitSource?: boolean;
  getError?: () => number;
} = {}) {
  const { webGLVersion = 2, name = 'webgl', linkOk = true, withInitSource = false } = opts;
  let boundTex: object | null = null;
  const subImageCalls: SubImageCall[] = [];
  const pixelStoreCalls: [number, number][] = [];
  const createdSources: TextureSource[] = [];
  const initSourceCalls: TextureSource[] = [];
  let resetStateCalls = 0;
  let nextTexId = 1;
  const glTexMap = new WeakMap<TextureSource, { texture: { id: number } }>();

  const gl = {
    TEXTURE_2D: 0x0de1,
    TEXTURE0: 0x84c0,
    RGBA: 0x1908,
    UNSIGNED_BYTE: 0x1401,
    UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241,
    UNPACK_FLIP_Y_WEBGL: 0x9240,
    LINK_STATUS: 0x8b82,
    activeTexture: vi.fn(),
    bindTexture: vi.fn((_target: number, tex: object | null) => {
      boundTex = tex;
    }),
    pixelStorei: vi.fn((pname: number, param: number) => {
      pixelStoreCalls.push([pname, param]);
    }),
    texSubImage2D: vi.fn(
      (target: number, level: number, x: number, y: number, w: number, h: number, format: number, type: number, data: Uint8Array) => {
        subImageCalls.push({ target, level, x, y, w, h, format, type, data, boundTex });
      },
    ),
    getProgramParameter: vi.fn(() => linkOk),
    getProgramInfoLog: vi.fn(() => (linkOk ? '' : 'mock link failure')),
    getError: vi.fn(opts.getError ?? (() => 0)),
  };

  const ensureGlSource = (source: TextureSource) => {
    let entry = glTexMap.get(source);
    if (!entry) {
      createdSources.push(source);
      entry = { texture: { id: nextTexId++ } };
      glTexMap.set(source, entry);
    }
    return entry;
  };

  const texture: Record<string, unknown> = {
    getGlSource: vi.fn(ensureGlSource),
    resetState: vi.fn(() => {
      resetStateCalls++;
    }),
  };
  if (withInitSource) {
    texture.initSource = vi.fn((source: TextureSource) => {
      initSourceCalls.push(source);
      ensureGlSource(source);
    });
  }

  const renderer = {
    name,
    context: { webGLVersion },
    gl,
    shader: {
      _getProgramData: vi.fn(() => ({ program: {} })),
    },
    texture,
  } as unknown as Renderer;

  return {
    renderer,
    gl,
    subImageCalls,
    pixelStoreCalls,
    createdSources,
    initSourceCalls,
    get resetStateCalls() {
      return resetStateCalls;
    },
  };
}

function createMockBridge(over: Partial<GlyphStats> = {}) {
  let epoch = 1;
  let pendingUploads: GlyphUpload[] = [];
  const droppedNodes: number[] = [];
  let clearNodesCalls = 0;
  let resetCalls = 0;
  const frameCalls: [number, number | undefined][] = [];
  const runCalls: { nodeId: number; runIndex: number; text: string; color: number; ppem: number | undefined }[] = [];
  let runHandler: (nodeId: number, runIndex: number, text: string, color: number, ppem: number | undefined) => GlyphRun | null = () => null;
  const stats: GlyphStats = {
    glyphs: 0,
    pages: 0,
    plain: 0,
    evicted: 0,
    pageSize: 1024,
    range: 8,
    guard: 0.125,
    weightBias: 0.016,
    ...over,
  };

  const bridge: GlyphBridge = {
    glyphFrame: vi.fn((budgetMs: number, softPages?: number) => {
      frameCalls.push([budgetMs, softPages]);
    }),
    glyphRun: vi.fn((nodeId, runIndex, text, _fam, _sz, _w, _it, _sp, _x, _bl, color, ppem) => {
      runCalls.push({ nodeId, runIndex, text, color, ppem });
      return runHandler(nodeId, runIndex, text, color, ppem);
    }),
    glyphDropNode: vi.fn((nodeId: number) => {
      droppedNodes.push(nodeId);
    }),
    glyphClearNodes: vi.fn(() => {
      clearNodesCalls++;
    }),
    glyphUploads: vi.fn(() => {
      const out = pendingUploads;
      pendingUploads = [];
      return out;
    }),
    glyphEpoch: vi.fn(() => epoch),
    glyphReset: vi.fn(() => {
      resetCalls++;
      epoch++;
    }),
    glyphStats: vi.fn(() => ({ ...stats })),
  };

  return {
    bridge,
    stats,
    frameCalls,
    runCalls,
    droppedNodes,
    get clearNodesCalls() {
      return clearNodesCalls;
    },
    get resetCalls() {
      return resetCalls;
    },
    setEpoch(v: number) {
      epoch = v;
    },
    pushUploads(...ups: GlyphUpload[]) {
      pendingUploads.push(...ups);
    },
    setRunHandler(fn: typeof runHandler) {
      runHandler = fn;
    },
  };
}

beforeAll(() => {
  if (typeof globalThis.document === 'undefined') {
    vi.stubGlobal('document', {
      createElement: () => ({
        getContext: () => ({
          FRAGMENT_SHADER: 0x8b30,
          HIGH_FLOAT: 0x8df2,
          isContextLost: () => false,
          getShaderPrecisionFormat: () => ({ precision: 23 }),
        }),
      }),
    });
  }
});

describe('glyph shader source and WebGL2 validation', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('embeds constants from glyphStats and implements spec 7.2 coverage & PixiJS 8 uniforms', () => {
    const vs = buildGlyphVertexSource();
    expect(vs).toContain('#version 300 es');
    for (const sym of [
      'aPosition',
      'aUvEm',
      'aColor',
      'uProjectionMatrix',
      'uWorldTransformMatrix',
      'uTransformMatrix',
      'uColor',
      'uWorldColorAlpha',
      'uNodeTint',
    ]) {
      expect(vs).toContain(sym);
    }

    const fs = buildGlyphFragmentSource({ pageSize: 1024, range: 8, guard: 0.125, weightBias: 0.016 });
    expect(fs).toContain('#version 300 es');
    expect(fs).toContain('PAGE_SIZE = 1024.0');
    expect(fs).toContain('RANGE = 8.0');
    expect(fs).toContain('GUARD = 0.125');
    expect(fs).toContain('clamp(m, t - GUARD, t + GUARD)');
    expect(fs).toContain('WEIGHT_BIAS = 0.016');
    expect(fs).toContain('textureLod(uPage, p / PAGE_SIZE, 0.0)');
    expect(fs).toContain('dFdx(vUv)');
    expect(fs).toContain('vec2 duvdy = -dFdy(vUv);');
    expect(fs).toContain('ink(h) + WEIGHT_BIAS');
    expect(fs).toContain('finalColor = textureLod(uPage, uv, 0.0) * vColor.a;');
  });

  it('falls back to raster on WebGPU, WebGL1, or shader link failure and logs once', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const prog = createGlyphProgram({ pageSize: 1024, range: 8, guard: 0.125, weightBias: 0.016 });

    expect(checkGlyphProgram(createMockWebGL2Renderer({ name: 'webgpu' }).renderer, prog).ok).toBe(false);
    expect(checkGlyphProgram(createMockWebGL2Renderer({ webGLVersion: 1 }).renderer, prog).ok).toBe(false);
    expect(checkGlyphProgram(createMockWebGL2Renderer({ linkOk: false }).renderer, prog).ok).toBe(false);
    expect(checkGlyphProgram(createMockWebGL2Renderer({ linkOk: true }).renderer, prog).ok).toBe(true);

    const mockBridge = createMockBridge();
    const layer = new GlyphLayer(createMockWebGL2Renderer({ linkOk: false }).renderer, mockBridge.bridge, false);
    expect(layer.available).toBe(false);
    expect(warn).toHaveBeenCalledTimes(1);
    prog.destroy();
    layer.destroy();
  });
});

describe('GlyphLayer uploads, draw order, live tracking, and epoch rebuilds', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('uploads field and bitmap subrectangles to distinct pages with the same index', () => {
    const env = createMockWebGL2Renderer();
    const b = createMockBridge({ pageSize: 1024 });
    const layer = new GlyphLayer(env.renderer, b.bridge, true);
    expect(layer.available).toBe(true);

    const cellA = new Uint8Array(12 * 16 * 4).fill(128);
    const cellB = new Uint8Array(8 * 10 * 4).fill(200);
    b.pushUploads(
      { page: 0, x: 4, y: 8, width: 12, height: 16, data: cellA },
      { page: 0, kind: 1, x: 32, y: 64, width: 8, height: 10, data: cellB },
    );

    layer.beginFrame();
    expect(b.frameCalls).toEqual([[WEB_GLYPH_MS, 2]]);
    expect(layer.applyUploads()).toBe(true);

    // One field page plus one bitmap page, neither retaining a JS resource buffer.
    expect(layer.pageCount).toBe(2);
    expect(layer.bytes).toBe(5 * 1024 * 1024);
    expect(env.createdSources).toHaveLength(2);
    for (const src of env.createdSources) {
      expect(src.resource).toBeUndefined();
      expect(src.format).toBe('rgba8unorm');
      expect(src.scaleMode).toBe('linear');
      expect(src.addressMode).toBe('clamp-to-edge');
      expect(src.autoGenerateMipmaps).toBe(false);
    }

    expect(env.createdSources.map((src) => [src.width, src.alphaMode])).toEqual([
      [1024, 'no-premultiply-alpha'], [512, 'premultiplied-alpha'],
    ]);
    expect(env.subImageCalls).toHaveLength(2);
    expect(env.subImageCalls[0]).toMatchObject({ x: 4, y: 8, w: 12, h: 16, data: cellA });
    expect(env.subImageCalls[1]).toMatchObject({ x: 32, y: 64, w: 8, h: 10, data: cellB });
    expect(env.subImageCalls[0].boundTex).not.toBe(env.subImageCalls[1].boundTex);
    expect(env.pixelStoreCalls).toContainEqual([env.gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, 0]);
    expect(env.pixelStoreCalls).toContainEqual([env.gl.UNPACK_FLIP_Y_WEBGL, 0]);
    expect(env.resetStateCalls).toBe(3);

    // Second applyUploads with empty queue performs no GL calls.
    expect(layer.applyUploads()).toBe(true);
    expect(env.subImageCalls).toHaveLength(2);

    layer.setRenderer(createMockWebGL2Renderer().renderer);
    expect(b.resetCalls).toBe(1);
    expect(layer.bytes).toBe(0);
    expect(env.createdSources.every((src) => src.destroyed)).toBe(true);
    layer.destroy();
  });

  it('keeps overlapping field and colour glyphs in paint order and reuses meshes across frames', () => {
    const red = makeGlyphVerts(0, 0, 10, 20, 4, 8, 40, [1, 0, 0, 1]);
    const bitmap = makeGlyphVerts(8, 0, 22, 20, 32, 8, 16, [0.5, 0.5, 0.5, 0.5]);
    const blue = makeGlyphVerts(20, 0, 34, 20, 4, 48, -40, [0, 0, 1, 1]);
    const runsData = [
      { verts: new Float32Array([...red, ...bitmap]), pages: new Uint16Array([0, 0]), kinds: new Uint8Array([0, 1]), pending: false },
      { verts: new Float32Array([...blue, ...blue]), pages: new Uint16Array([0, 0]), pending: false },
    ];
    const spans = glyphSpans(runsData);
    expect(spans.map(({ page, kind, verts }) => [page, kind, verts.length / FLOATS_PER_GLYPH])).toEqual([
      [0, 0, 1], [0, 1, 1], [0, 0, 2],
    ]);
    expect([...spans[0].verts.subarray(5, 9)]).toEqual([1, 0, 0, 1]);
    expect([...spans[1].verts.subarray(5, 9)]).toEqual([0.5, 0.5, 0.5, 0.5]);
    expect([...spans[2].verts.subarray(4, 9)]).toEqual([-40, 0, 0, 1, 1]);

    const env = createMockWebGL2Renderer();
    const b = createMockBridge();
    b.setRunHandler((_id, idx) => runsData[idx]);

    const layer = new GlyphLayer(env.renderer, b.bridge, false);
    const holder = new Container();
    const runs = [makeTextRun('Ab', { color: 0xff0000ff }), makeTextRun('C', { color: 0x0000ffff })];

    layer.beginFrame();
    const res1 = layer.syncNode(42, 1, runs, 0xffffffff, holder);
    expect(res1.runCount).toBe(2);
    expect(res1.bounds).toEqual({ minX: 0, minY: 0, maxX: 34, maxY: 20 });
    expect(holder.children).toHaveLength(3);
    for (const child of holder.children) {
      expect(child).toBeInstanceOf(Mesh);
      const geom = (child as Mesh).geometry;
      expect(geom.getAttribute('aPosition')).toMatchObject({ format: 'float32x2', stride: VERTEX_STRIDE_BYTES, offset: 0 });
      expect(geom.getAttribute('aUvEm')).toMatchObject({ format: 'float32x3', stride: VERTEX_STRIDE_BYTES, offset: 8 });
      expect(geom.getAttribute('aColor')).toMatchObject({ format: 'float32x4', stride: VERTEX_STRIDE_BYTES, offset: 20 });
      expect(geom.vertexCount % 6).toBe(0);
    }
    expect(holder.children.map((child) => (child as Mesh).shader!.resources.nodeUniforms.uniforms.uBitmap)).toEqual([0, 1, 0]);
    expect(b.runCalls).toHaveLength(2);

    // Same version & epoch -> cached: zero wasm calls, tint updates in-place.
    layer.beginFrame();
    const res2 = layer.syncNode(42, 1, runs, 0x80ff0080, holder);
    expect(res2.runCount).toBe(2);
    expect(b.runCalls).toHaveLength(2);
    const tint = writePremultipliedTint(0x80ff0080, new Float32Array(4));
    const mesh0 = holder.children[0] as Mesh;
    const uNodeTint = (mesh0.shader!.resources.nodeUniforms.uniforms as { uNodeTint: Float32Array }).uNodeTint;
    expect(Array.from(uNodeTint)).toEqual(Array.from(tint));

    layer.destroy();
  });

  it('holds the active strike in motion and swaps meshes only when settled geometry changes', () => {
    const env = createMockWebGL2Renderer();
    const b = createMockBridge();
    b.setRunHandler((_id, _idx, _text, _color, ppem) => {
      const em = (ppem ?? 0) < 24 ? 16 : 32;
      return {
        verts: new Float32Array(makeGlyphVerts(0, 0, em, em, 0, 0, em, [1, 1, 1, 1])),
        pages: new Uint16Array([0]),
        kinds: new Uint8Array([1]),
        pending: false,
      };
    });
    const layer = new GlyphLayer(env.renderer, b.bridge, false);
    const holder = new Container();
    const runs = [makeTextRun('⌚', { size: 16 })];
    const sync = (scale: number, settled: boolean) => {
      layer.beginFrame();
      layer.syncNode(1, 1, runs, 0xffffffff, holder, scale, settled);
    };

    sync(1, true);
    const initial = holder.children[0];
    sync(2, false);
    expect(layer.needsSettle).toBe(true);
    expect(holder.children[0]).toBe(initial);
    expect(b.runCalls.map((call) => call.ppem)).toEqual([16]);
    sync(1.25, true);
    expect(holder.children[0]).toBe(initial);
    sync(2, true);
    expect(holder.children[0]).not.toBe(initial);
    expect(b.runCalls.map((call) => call.ppem)).toEqual([16, 20, 32]);
    layer.destroy();
  });

  it('tracks dropNode / clearNodes / reset and clears live keys on empty run 0', () => {
    const env = createMockWebGL2Renderer();
    const b = createMockBridge();
    const glyph = new Float32Array(makeGlyphVerts(0, 0, 8, 12, 0, 0, 40, [1, 1, 1, 1]));
    b.setRunHandler((_id, _idx, text) =>
      text ? { verts: glyph, pages: new Uint16Array([0]), pending: false } : null,
    );

    const layer = new GlyphLayer(env.renderer, b.bridge, false);
    const holder = new Container();

    layer.beginFrame();
    layer.syncNode(7, 1, [makeTextRun('Hi')], 0xffffffff, holder);
    expect(layer.nodeCount).toBe(1);
    expect(layer.pageCount).toBe(1);

    // Invisible run at index 0 still calls glyphRun(..., 0, '') so wasm clears node 7's old live keys.
    layer.beginFrame();
    layer.syncNode(7, 2, [makeTextRun('Hi', { color: 0xffffff00 })], 0xffffffff, holder);
    expect(b.runCalls.at(-1)).toMatchObject({ nodeId: 7, runIndex: 0, text: '' });
    expect(holder.children).toHaveLength(0);

    // dropNode calls glyphDropNode and removes the entry.
    layer.dropNode(7);
    expect(b.droppedNodes).toContain(7);
    expect(layer.nodeCount).toBe(0);

    // clearNodes keeps pages for reuse while calling glyphClearNodes.
    layer.beginFrame();
    layer.syncNode(8, 1, [makeTextRun('Ok')], 0xffffffff, holder);
    layer.clearNodes();
    expect(b.clearNodesCalls).toBe(1);
    expect(layer.nodeCount).toBe(0);
    expect(layer.pageCount).toBe(1);

    // reset frees pages and calls glyphReset.
    layer.reset();
    expect(b.resetCalls).toBe(1);
    expect(layer.pageCount).toBe(0);
    expect(layer.bytes).toBe(0);

    layer.destroy();
  });

  it('rebuilds nodes on epoch change, while pending, and after context restoration', () => {
    const env = createMockWebGL2Renderer();
    const b = createMockBridge();
    const glyph = new Float32Array(makeGlyphVerts(0, 0, 8, 12, 0, 0, 40, [1, 1, 1, 1]));
    let isPending = true;
    b.setRunHandler(() => ({ verts: glyph, pages: new Uint16Array([0]), pending: isPending }));

    const layer = new GlyphLayer(env.renderer, b.bridge, false);
    const holder = new Container();

    // Frame 1: pending -> marks layer.pending and does not tighten bounds.
    layer.beginFrame();
    const r1 = layer.syncNode(10, 1, [makeTextRun('A')], 0xffffffff, holder);
    expect(layer.pending).toBe(true);
    expect(r1.bounds).toBeNull();
    expect(b.runCalls).toHaveLength(1);

    // Frame 2: pending resolved -> rebuilds once more and caches tight bounds.
    isPending = false;
    layer.beginFrame();
    const r2 = layer.syncNode(10, 1, [makeTextRun('A')], 0xffffffff, holder);
    expect(layer.pending).toBe(false);
    expect(r2.bounds).toEqual({ minX: 0, minY: 0, maxX: 8, maxY: 12 });
    expect(b.runCalls).toHaveLength(2);

    // Frame 3: same epoch -> cached hit.
    layer.beginFrame();
    layer.syncNode(10, 1, [makeTextRun('A')], 0xffffffff, holder);
    expect(b.runCalls).toHaveLength(2);

    // Frame 4: epoch bumps (e.g. addFont) -> drops old pages and rebuilds node.
    b.setEpoch(99);
    layer.beginFrame();
    expect(layer.pageCount).toBe(0);
    layer.syncNode(10, 1, [makeTextRun('A')], 0xffffffff, holder);
    expect(b.runCalls).toHaveLength(3);
    expect(layer.pageCount).toBe(1);

    // Context restore: calls glyphReset, drops pages, re-validates on new renderer.
    const env2 = createMockWebGL2Renderer();
    layer.setRenderer(env2.renderer);
    expect(b.resetCalls).toBe(1);
    expect(layer.pageCount).toBe(0);
    expect(layer.available).toBe(true);
    expect(FLOATS_PER_VERTEX).toBe(9);

    layer.destroy();
  });

  it('falls back to raster on GL_OUT_OF_MEMORY during page allocation outside debug mode', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const glyph = new Float32Array(makeGlyphVerts(0, 0, 8, 12, 0, 0, 40, [1, 1, 1, 1]));

    // A stale prior GL_OUT_OF_MEMORY before allocation is drained and does not fail the page.
    const priorErrors = [0x0505, 0, 0];
    const envOk = createMockWebGL2Renderer({ getError: () => priorErrors.shift() ?? 0 });
    const bOk = createMockBridge();
    bOk.setRunHandler(() => ({ verts: glyph, pages: new Uint16Array([0]), pending: false }));
    const layerOk = new GlyphLayer(envOk.renderer, bOk.bridge, false);
    const holderOk = new Container();
    layerOk.beginFrame();
    layerOk.syncNode(1, 1, [makeTextRun('A')], 0xffffffff, holderOk);
    expect(layerOk.available).toBe(true);
    expect(layerOk.pageCount).toBe(1);
    expect(warn).not.toHaveBeenCalled();
    layerOk.destroy();

    // GL_OUT_OF_MEMORY raised by page allocation switches field mode off and logs once in production.
    const allocErrors = [0, 0x0505, 0];
    const envOom = createMockWebGL2Renderer({ getError: () => allocErrors.shift() ?? 0 });
    const bOom = createMockBridge();
    bOom.setRunHandler(() => ({ verts: glyph, pages: new Uint16Array([0]), pending: false }));
    const layerOom = new GlyphLayer(envOom.renderer, bOom.bridge, false);
    const holderOom = new Container();
    layerOom.beginFrame();
    const res = layerOom.syncNode(2, 1, [makeTextRun('B')], 0xffffffff, holderOom);
    expect(res).toEqual({ runCount: 0, bounds: null });
    expect(layerOom.available).toBe(false);
    expect(layerOom.pageCount).toBe(0);
    expect(layerOom.endFrame()).toBe(false);
    expect(warn).toHaveBeenCalledTimes(1);
    layerOom.destroy();
  });

  it('keeps Pixi texture binding state synced when ensurePage allocates without uploads', () => {
    const glyph = new Float32Array(makeGlyphVerts(0, 0, 8, 12, 0, 0, 40, [1, 1, 1, 1]));

    // With PixiJS 8 initSource available, ensurePage initializes via initSource (binds unit 0 cleanly).
    const envInit = createMockWebGL2Renderer({ withInitSource: true });
    const b1 = createMockBridge();
    b1.setRunHandler(() => ({ verts: glyph, pages: new Uint16Array([0]), pending: false }));
    const layer1 = new GlyphLayer(envInit.renderer, b1.bridge, false);
    const holder1 = new Container();
    layer1.beginFrame();
    layer1.syncNode(1, 1, [makeTextRun('A')], 0xffffffff, holder1);
    expect(envInit.initSourceCalls).toHaveLength(1);
    expect(envInit.resetStateCalls).toBe(0);
    layer1.destroy();

    // Without initSource, ensurePage falls back to getGlSource and calls resetState so unit cache stays valid.
    const envFallback = createMockWebGL2Renderer({ withInitSource: false });
    const b2 = createMockBridge();
    b2.setRunHandler(() => ({ verts: glyph, pages: new Uint16Array([0]), pending: false }));
    const layer2 = new GlyphLayer(envFallback.renderer, b2.bridge, false);
    const holder2 = new Container();
    layer2.beginFrame();
    layer2.syncNode(2, 1, [makeTextRun('B')], 0xffffffff, holder2);
    expect(envFallback.createdSources).toHaveLength(1);
    expect(envFallback.resetStateCalls).toBe(1);
    layer2.destroy();
  });
});

describe('TextCache colour raster fallback', () => {
  it('uploads premultiplied RGBA unchanged and reuses it by baked RGB and font epoch', () => {
    const env = createMockWebGL2Renderer({ withInitSource: true });
    const data = new Uint8Array([48, 16, 4, 64]);
    const raster = vi.fn(() => ({ width: 1, height: 1, left: 0, top: 0, data, rgba: true as const }));
    const cache = new TextCache(env.renderer, raster, 1024);
    const run = makeTextRun('A⌚', { color: 0xff804080 });

    cache.beginFrame(5);
    const first = cache.get(run, 1, true, 1, 0, 0x123456)!;
    expect(first.tint).toBe(0xffffff);
    expect(first.texture.source.resource).toBe(data);
    expect(first.texture.source.alphaMode).toBe('premultiplied-alpha');
    expect(raster).toHaveBeenLastCalledWith(run.text, run.family, run.size, run.weight, run.italic, run.spacing, 1, 0x12345600, 20);

    const changedAlpha = { ...run, color: 0xff804040 };
    expect(cache.get(changedAlpha, 1, true, 1, 0, 0x123456)!.texture).toBe(first.texture);
    expect(raster).toHaveBeenCalledTimes(1);
    expect(cache.get(run, 1, true, 1, 0, 0x654321)!.texture).not.toBe(first.texture);
    expect(raster).toHaveBeenCalledTimes(2);

    cache.beginFrame(6);
    expect(first.texture.destroyed).toBe(true);
    expect(cache.get(run, 1, true, 1, 0, 0x123456)!.texture).not.toBe(first.texture);
    expect(raster).toHaveBeenCalledTimes(3);
    cache.clear();
  });

  it('reuses outline masks across RGB changes and applies the RGB through sprite tint', () => {
    const env = createMockWebGL2Renderer({ withInitSource: true });
    const raster = vi.fn(() => ({ width: 1, height: 1, left: 0, top: 0, data: new Uint8Array([64]) }));
    const cache = new TextCache(env.renderer, raster, 1024);
    const run = makeTextRun('A');
    cache.beginFrame(1);
    const first = cache.get(run, 1, true, 1, 0, 0x123456)!;
    const second = cache.get(run, 1, true, 1, 0, 0x654321)!;
    expect(second.texture).toBe(first.texture);
    expect([first.tint, second.tint]).toEqual([0x123456, 0x654321]);
    expect(raster).toHaveBeenCalledTimes(1);
    cache.clear();
  });

  it('chooses the 23 ppem artwork at a 26.9 ppem cache resolution and retargets at rest', () => {
    const env = createMockWebGL2Renderer({ withInitSource: true });
    const raster = vi.fn((...args: Parameters<RasterText>) => {
      const large = args[8]! >= 24;
      return {
        width: 1, height: 1, left: large ? 4 : -2, top: 0,
        data: new Uint8Array([large ? 64 : 128, 0, 0, 255]), rgba: true as const,
        minPpem: large ? 24 : 0, maxPpem: large ? Infinity : 24,
      };
    });
    const cache = new TextCache(env.renderer, raster, 1024);
    const run = makeTextRun('❤', { size: 16 });
    cache.beginFrame(1);
    const small = cache.get(run, 23 / 16, true)!;
    expect(raster.mock.calls[0].slice(6)).toEqual([2 ** 0.75, 0xff804000, 23]);
    expect(cache.get(run, 23.5 / 16, true)!.texture).toBe(small.texture);
    expect(cache.get(run, 24 / 16, false)!.texture).toBe(small.texture);

    cache.beginFrame(1);
    const large = cache.get(run, 24 / 16, true)!;
    expect(large.texture).not.toBe(small.texture);
    expect(small.x).toBeLessThan(large.x);
    expect(cache.get(run, 23 / 16, true)!.texture).toBe(small.texture);
    expect(raster).toHaveBeenCalledTimes(2);
    cache.clear();
  });
});

it('waits for a board paint before fetching Noto and requests one repaint after registration', async () => {
  vi.useFakeTimers();
  const frames: FrameRequestCallback[] = [];
  const fetchFont = vi.fn(async () => new Response(new Uint8Array([1, 2, 3])));
  const addFont = vi.fn();
  const repaint = vi.fn();
  vi.stubGlobal('fetch', fetchFont);
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => frames.push(cb));
  try {
    const boardPainted = scheduleCanvasFonts('/', { addFont }, repaint);
    await vi.advanceTimersByTimeAsync(5000);
    expect(fetchFont).toHaveBeenCalledTimes(6);
    expect(addFont).toHaveBeenCalledTimes(6);
    expect(repaint).toHaveBeenCalledTimes(1);

    boardPainted();
    boardPainted();
    expect(fetchFont).toHaveBeenCalledTimes(6);
    expect(frames).toHaveLength(1);
    frames[0](0);
    await vi.advanceTimersByTimeAsync(1);
    expect(fetchFont).toHaveBeenLastCalledWith('/fonts/NotoColorEmoji.ttf');
    expect(fetchFont).toHaveBeenCalledTimes(7);
    expect(addFont).toHaveBeenCalledTimes(7);
    expect(repaint).toHaveBeenCalledTimes(2);
  } finally {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});
