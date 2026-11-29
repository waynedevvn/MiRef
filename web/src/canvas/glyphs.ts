// Field and colour bitmap glyphs for WebGL2. The wasm atlas supplies dirty rectangles and ordered quads.
// Pages are allocated on demand without a CPU copy. Each consecutive span on the same page is one Pixi mesh.
import {
  Buffer,
  BufferUsage,
  Geometry,
  Mesh,
  TextureSource,
  type Container,
  type GlProgram,
  type Renderer,
  type Shader,
  type UniformGroup,
} from 'pixi.js';
import type { App, GlyphRun, GlyphStats, GlyphUpload } from '../api';
import { canvasLog, debugGlError, glErrorName, isCanvasDebug } from './debug';
import {
  checkGlyphProgram,
  createGlyphProgram,
  createGlyphShader,
  getWebGL2Context,
  type GlyphShaderConstants,
} from './glyph-shader';
import type { TextRun } from './protocol';
import type { Bounds } from './scene';

export type GlyphBridge = Pick<
  App,
  | 'glyphFrame'
  | 'glyphRun'
  | 'glyphDropNode'
  | 'glyphClearNodes'
  | 'glyphUploads'
  | 'glyphEpoch'
  | 'glyphReset'
  | 'glyphStats'
>;

/** Generation budget per web frame (spec section 12: `WEB_GLYPH_MS = 6`). */
export const WEB_GLYPH_MS = 6;
export const FLOATS_PER_VERTEX = 9;
export const VERTS_PER_GLYPH = 6;
export const FLOATS_PER_GLYPH = FLOATS_PER_VERTEX * VERTS_PER_GLYPH;
export const VERTEX_STRIDE_BYTES = FLOATS_PER_VERTEX * 4;
const GL_OUT_OF_MEMORY = 0x0505;
const BITMAP_PAGE_SIZE = 512;
const BITMAP_KIND = 1;

interface GlyphSpan {
  page: number;
  kind: number;
  verts: Float32Array;
}

// Page indices are local to each kind and use 16 bits in the bridge.
const pageKey = (page: number, kind: number) => page + kind * 65536;

interface PageEntry {
  source: TextureSource;
}

interface NodeMeshEntry {
  key: number;
  verts: Float32Array;
  mesh: Mesh<Geometry, Shader>;
  tint: Float32Array;
  tintGroup: UniformGroup;
}

interface NodeEntry {
  version: number;
  epoch: number;
  pending: boolean;
  scale: number;
  hasBitmaps: boolean;
  tint: number;
  meshes: NodeMeshEntry[];
  bounds: Bounds | null;
  runCount: number;
}

export interface GlyphLayerStats {
  glyphs: number;
  pages: number;
  plain: number;
  evicted: number;
  allocatedPages: number;
  bytes: number;
  pending: boolean;
  available: boolean;
  uploadsApplied: number;
}

export interface SyncNodeResult {
  runCount: number;
  bounds: Bounds | null;
}

/** Converts packed `0xRRGGBBAA` node tint into premultiplied `[r*a, g*a, b*a, a]` floats. */
export function writePremultipliedTint(rgba: number, out: Float32Array): Float32Array {
  const a = (rgba & 0xff) / 255;
  out[0] = (((rgba >>> 24) & 0xff) / 255) * a;
  out[1] = (((rgba >>> 16) & 0xff) / 255) * a;
  out[2] = (((rgba >>> 8) & 0xff) / 255) * a;
  out[3] = a;
  return out;
}

/** Merge adjacent quads on the same page, including across run boundaries, in paint order. */
export function glyphSpans(runs: readonly GlyphRun[]): GlyphSpan[] {
  const spans: { page: number; kind: number; parts: Float32Array[]; length: number }[] = [];
  for (const run of runs) {
    const n = run.pages.length;
    if (!n || run.verts.length < n * FLOATS_PER_GLYPH) continue;
    for (let first = 0; first < n;) {
      const page = run.pages[first];
      const kind = run.kinds?.[first] ?? 0;
      let end = first + 1;
      while (end < n && run.pages[end] === page && (run.kinds?.[end] ?? 0) === kind) end++;
      const verts = run.verts.subarray(first * FLOATS_PER_GLYPH, end * FLOATS_PER_GLYPH);
      const last = spans.at(-1);
      if (last && last.page === page && last.kind === kind) {
        last.parts.push(verts);
        last.length += verts.length;
      } else {
        spans.push({ page, kind, parts: [verts], length: verts.length });
      }
      first = end;
    }
  }
  return spans.map(({ page, kind, parts, length }) => {
    if (parts.length === 1) return { page, kind, verts: parts[0] };
    const verts = new Float32Array(length);
    let offset = 0;
    for (const part of parts) {
      verts.set(part, offset);
      offset += part.length;
    }
    return { page, kind, verts };
  });
}

function computeBounds(spans: readonly GlyphSpan[]): Bounds | null {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const { verts } of spans) {
    for (let i = 0; i < verts.length; i += FLOATS_PER_VERTEX) {
      const x = verts[i];
      const y = verts[i + 1];
      if (x < minX) minX = x;
      if (y < minY) minY = y;
      if (x > maxX) maxX = x;
      if (y > maxY) maxY = y;
    }
  }
  return minX <= maxX ? { minX, minY, maxX, maxY } : null;
}

/** True when `app` implements the W1 wasm glyph bridge. */
export function hasGlyphBridge(app: Partial<App>): app is App & GlyphBridge {
  return (
    typeof app.glyphFrame === 'function' &&
    typeof app.glyphRun === 'function' &&
    typeof app.glyphDropNode === 'function' &&
    typeof app.glyphClearNodes === 'function' &&
    typeof app.glyphUploads === 'function' &&
    typeof app.glyphEpoch === 'function' &&
    typeof app.glyphReset === 'function' &&
    typeof app.glyphStats === 'function'
  );
}

export class GlyphLayer {
  private pages = new Map<number, PageEntry>();
  private nodes = new Map<number, NodeEntry>();
  private program: GlProgram | null = null;
  private constants: GlyphShaderConstants;
  private lastEpoch: number;
  private loggedFallback = false;
  available = false;
  pending = false;
  needsSettle = false;
  uploadsApplied = 0;

  constructor(
    private renderer: Renderer,
    private bridge: GlyphBridge,
    private phone: boolean,
  ) {
    const s = bridge.glyphStats();
    this.constants = {
      pageSize: s.pageSize || 1024,
      range: s.range || 8,
      guard: s.guard ?? 0.125,
      weightBias: s.weightBias ?? 0.016,
    };
    this.lastEpoch = bridge.glyphEpoch();
    this.initRenderer(renderer);
  }

  private initRenderer(renderer: Renderer) {
    this.renderer = renderer;
    this.program?.destroy();
    this.program = null;
    const gl = getWebGL2Context(renderer);
    if (!gl) {
      this.available = false;
      const name = (renderer as unknown as { name?: string }).name ?? 'unknown';
      this.logFallbackOnce(name !== 'webgl' ? `unsupported renderer: ${name}` : 'WebGL2 context unavailable');
      return;
    }
    this.program = createGlyphProgram(this.constants);
    const check = checkGlyphProgram(renderer, this.program);
    this.available = check.ok;
    if (!check.ok) {
      this.program.destroy();
      this.program = null;
      this.logFallbackOnce(check.reason ?? 'glyph field shader unavailable');
    }
  }

  private logFallbackOnce(reason: string) {
    if (this.loggedFallback) return;
    this.loggedFallback = true;
    console.warn(`[canvas] distance-field text unavailable (${reason}); falling back to raster mode`);
    canvasLog('glyphs:fallback', { reason });
  }

  /** Total GPU memory held by allocated field and bitmap pages. */
  get bytes(): number {
    let bytes = 0;
    for (const { source } of this.pages.values()) bytes += source.width * source.height * 4;
    return bytes;
  }

  get pageCount(): number {
    return this.pages.size;
  }

  get nodeCount(): number {
    return this.nodes.size;
  }

  /** Called after WebGL context restoration: drops old GPU textures, resets wasm atlas, re-validates program. */
  setRenderer(renderer: Renderer) {
    this.destroyAllNodes();
    this.destroyAllPages();
    this.bridge.glyphReset();
    this.lastEpoch = this.bridge.glyphEpoch();
    this.pending = false;
    this.initRenderer(renderer);
  }

  /** Starts a frame: sets wasm glyph budget & soft page cap, and handles epoch changes (reset / addFont). */
  beginFrame() {
    this.pending = false;
    this.needsSettle = false;
    if (!this.available) return;
    this.bridge.glyphFrame(WEB_GLYPH_MS, this.phone ? 2 : 4);
    const epoch = this.bridge.glyphEpoch();
    if (epoch !== this.lastEpoch) {
      this.destroyAllNodes();
      this.destroyAllPages();
      this.lastEpoch = epoch;
    }
  }

  /** Syncs one visible text node's meshes under `holder`. Reuses meshes unless content, epoch, or pending changed. */
  syncNode(
    nodeId: number,
    version: number,
    runs: readonly TextRun[],
    tint: number,
    holder: Container,
    deviceScale = 1,
    settled = true,
  ): SyncNodeResult {
    if (!this.available || !this.program) return { runCount: 0, bounds: null };

    const epoch = this.bridge.glyphEpoch();
    if (epoch !== this.lastEpoch) {
      this.destroyAllNodes();
      this.destroyAllPages();
      this.lastEpoch = epoch;
    }

    const cached = this.nodes.get(nodeId);
    const existing = cached?.version === version && cached.epoch === epoch ? cached : undefined;
    const pageDestroyed = existing?.meshes.some((m) => this.pages.get(m.key)?.source.destroyed ?? true) ?? false;
    const scale = !settled && existing ? existing.scale : deviceScale;
    if (!settled && existing?.hasBitmaps && scale !== deviceScale) this.needsSettle = true;
    if (existing && !existing.pending && !pageDestroyed && (!existing.hasBitmaps || existing.scale === scale)) {
      this.showMeshes(existing, tint, holder);
      return { runCount: existing.runCount, bounds: existing.bounds };
    }

    // Rebuild meshes for this node from wasm.
    if (runs.length === 0) {
      this.destroyNodeEntry(nodeId);
      this.bridge.glyphDropNode(nodeId);
      return { runCount: 0, bounds: null };
    }

    const runResults: GlyphRun[] = [];
    let nodePending = false;
    let runCount = 0;

    for (let i = 0; i < runs.length; i++) {
      const r = runs[i];
      const invisible = !r.text || (r.color & 0xff) === 0;
      if (invisible && i > 0) continue;
      // Always invoke runIndex 0 (even with empty text) so wasm replaces any previous live keys for nodeId.
      const res = this.bridge.glyphRun(
        nodeId,
        i,
        invisible ? '' : r.text,
        r.family,
        r.size,
        r.weight,
        r.italic,
        r.spacing,
        r.x,
        r.baseline,
        r.color,
        r.size * scale,
      );
      if (!res) continue;
      if (res.pending) nodePending = true;
      if (res.pages.length > 0) {
        runResults.push(res);
        runCount++;
      }
    }

    // `glyphRun` can observe a new `font_epoch()` and reset the atlas mid-frame.
    const postEpoch = this.bridge.glyphEpoch();
    if (postEpoch !== this.lastEpoch) {
      for (const id of [...this.nodes.keys()]) {
        if (id !== nodeId) this.destroyNodeEntry(id);
      }
      this.destroyAllPages();
      this.lastEpoch = postEpoch;
      // Earlier nodes built before the mid-frame epoch bump must rebuild on the next frame.
      this.pending = true;
    }

    const spans = glyphSpans(runResults);
    const hasBitmaps = spans.some((span) => span.kind === BITMAP_KIND);
    if (!settled && hasBitmaps && scale !== deviceScale) this.needsSettle = true;
    if (nodePending) this.pending = true;

    const bounds = nodePending ? null : computeBounds(spans);
    const sameGeometry = existing && !pageDestroyed && postEpoch === epoch &&
      spans.length === existing.meshes.length && spans.every(({ page, kind, verts }, index) => {
        const mesh = existing.meshes[index];
        return mesh.key === pageKey(page, kind) && mesh.verts.length === verts.length &&
          verts.every((value, offset) => mesh.verts[offset] === value);
      });
    if (sameGeometry) {
      Object.assign(existing, { scale, hasBitmaps, pending: nodePending, bounds, runCount });
      this.showMeshes(existing, tint, holder);
      return { runCount, bounds };
    }

    this.destroyNodeEntry(nodeId);
    const meshes: NodeMeshEntry[] = [];
    for (const span of spans) {
      const page = this.ensurePage(span.page, span.kind);
      if (!page) {
        this.destroyMeshes(meshes);
        return { runCount: 0, bounds: null };
      }
      const meshEntry = this.makeMesh(span, page.source, tint);
      holder.addChild(meshEntry.mesh);
      meshes.push(meshEntry);
    }

    this.nodes.set(nodeId, { version, epoch: postEpoch, pending: nodePending, scale, hasBitmaps, tint, meshes, bounds, runCount });

    return { runCount, bounds };
  }

  /** Drains pending cell uploads from wasm and writes each sub-rect via `gl.texSubImage2D`. */
  applyUploads(): boolean {
    if (!this.available) return false;
    const uploads = this.bridge.glyphUploads();
    if (uploads.length === 0) return true;
    return this.uploadRects(uploads);
  }

  /** Finishes the frame before `app.render()` by applying all queued sub-rect cell uploads. */
  endFrame(): boolean {
    return this.applyUploads();
  }

  /** Drops one text node's meshes and removes its live keys from the wasm atlas. */
  dropNode(nodeId: number) {
    this.destroyNodeEntry(nodeId);
    this.bridge.glyphDropNode(nodeId);
  }

  /** Drops all cached node meshes and clears wasm live keys, keeping GPU pages for reuse on the next board. */
  clearNodes() {
    this.destroyAllNodes();
    this.bridge.glyphClearNodes();
    this.pending = false;
  }

  /** Called when a font is added (`App.addFont`): invalidates node caches so they rebuild on the new font epoch. */
  onFontsChanged() {
    this.destroyAllNodes();
    this.pending = false;
  }

  /** Frees all node meshes and GPU atlas pages and resets the wasm atlas (mode switch to raster / teardown). */
  reset() {
    this.destroyAllNodes();
    this.destroyAllPages();
    this.bridge.glyphReset();
    this.lastEpoch = this.bridge.glyphEpoch();
    this.pending = false;
  }

  stats(): GlyphLayerStats {
    const s: GlyphStats = this.bridge.glyphStats();
    return {
      glyphs: s.glyphs,
      pages: s.pages,
      plain: s.plain,
      evicted: s.evicted,
      allocatedPages: this.pages.size,
      bytes: this.bytes,
      pending: this.pending,
      available: this.available,
      uploadsApplied: this.uploadsApplied,
    };
  }

  destroy() {
    this.reset();
    this.program?.destroy();
    this.program = null;
  }

  // ---- internals ----

  private showMeshes(node: NodeEntry, tint: number, holder: Container) {
    const tintChanged = node.tint !== tint;
    node.tint = tint;
    for (const m of node.meshes) {
      if (tintChanged) {
        writePremultipliedTint(tint, m.tint);
        m.tintGroup.update();
      }
      if (m.mesh.parent !== holder) holder.addChild(m.mesh);
      m.mesh.visible = true;
    }
  }

  private makeMesh({ page, kind, verts }: GlyphSpan, pageSource: TextureSource, tint: number): NodeMeshEntry {
    const buffer = new Buffer({
      data: verts,
      usage: BufferUsage.VERTEX | BufferUsage.COPY_DST,
    });
    const geometry = new Geometry({
      attributes: {
        aPosition: { buffer, format: 'float32x2', stride: VERTEX_STRIDE_BYTES, offset: 0 },
        aUvEm: { buffer, format: 'float32x3', stride: VERTEX_STRIDE_BYTES, offset: 8 },
        aColor: { buffer, format: 'float32x4', stride: VERTEX_STRIDE_BYTES, offset: 20 },
      },
      topology: 'triangle-list',
    });
    const tintVec = writePremultipliedTint(tint, new Float32Array(4));
    const { shader, tintGroup } = createGlyphShader(this.program!, pageSource, tintVec, kind === BITMAP_KIND);
    const mesh = new Mesh({ geometry, shader });
    return {
      key: pageKey(page, kind),
      verts,
      mesh,
      tint: tintVec,
      tintGroup,
    };
  }

  private ensurePage(pageIndex: number, kind: number): PageEntry | null {
    const key = pageKey(pageIndex, kind);
    const existing = this.pages.get(key);
    if (existing && !existing.source.destroyed) return existing;

    const side = kind === BITMAP_KIND ? BITMAP_PAGE_SIZE : this.constants.pageSize;
    const source = new TextureSource({
      width: side,
      height: side,
      format: 'rgba8unorm',
      alphaMode: kind === BITMAP_KIND ? 'premultiplied-alpha' : 'no-premultiply-alpha',
      scaleMode: 'linear',
      addressMode: 'clamp-to-edge',
      autoGenerateMipmaps: false,
      autoGarbageCollect: false,
      maxAnisotropy: 1,
    });
    try {
      const gl = getWebGL2Context(this.renderer);
      if (gl) {
        // Drain unrelated prior GL errors so only OOM from this page allocation triggers fallback.
        for (let i = 0; i < 16 && gl.getError() !== 0; i++) {
          // drain
        }
      }
      const texSys = this.renderer.texture as unknown as {
        getGlSource?: (s: TextureSource) => { texture: WebGLTexture };
        initSource?: (s: TextureSource) => void;
        resetState?: () => void;
      };
      if (typeof texSys.initSource === 'function') {
        texSys.initSource(source);
      } else if (typeof texSys.getGlSource === 'function') {
        texSys.getGlSource(source);
        texSys.resetState?.();
      }
      if (gl) {
        let oom = false;
        for (let i = 0; i < 16; i++) {
          const err = gl.getError();
          if (err === 0) break;
          if (isCanvasDebug()) {
            canvasLog('gl:error', { tag: `glyphs:page:${pageIndex}`, code: err, name: glErrorName(err) });
          }
          if (err === GL_OUT_OF_MEMORY) oom = true;
        }
        if (oom) {
          throw new Error('GL_OUT_OF_MEMORY allocating glyph atlas page');
        }
      }
    } catch (err) {
      source.destroy();
      this.available = false;
      this.logFallbackOnce(`page allocation failed: ${String(err)}`);
      return null;
    }

    const entry: PageEntry = { source };
    this.pages.set(key, entry);
    if (isCanvasDebug()) {
      canvasLog('glyphs:page', { page: pageIndex, kind, side, pages: this.pages.size, bytes: this.bytes });
    }
    return entry;
  }

  private uploadRects(uploads: readonly GlyphUpload[]): boolean {
    const gl = getWebGL2Context(this.renderer);
    const texSys = this.renderer.texture as unknown as {
      getGlSource?: (s: TextureSource) => { texture: WebGLTexture };
      resetState?: () => void;
    };
    let boundPage = -1;
    let unpackConfigured = false;

    try {
      for (const u of uploads) {
        if (u.width <= 0 || u.height <= 0) continue;
        const kind = u.kind ?? 0;
        const key = pageKey(u.page, kind);
        const page = this.ensurePage(u.page, kind);
        if (!page) return false;
        if (gl) {
          if (boundPage !== key) {
            const glTex = texSys.getGlSource?.(page.source);
            if (!glTex?.texture) continue;
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(gl.TEXTURE_2D, glTex.texture);
            boundPage = key;
            // `ensurePage` may have initialized a fresh texture; keep unpack flags explicit.
            unpackConfigured = false;
          }
          if (!unpackConfigured) {
            gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, 0);
            gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, 0);
            unpackConfigured = true;
          }
          gl.texSubImage2D(
            gl.TEXTURE_2D,
            0,
            u.x,
            u.y,
            u.width,
            u.height,
            gl.RGBA,
            gl.UNSIGNED_BYTE,
            u.data,
          );
        }
        this.uploadsApplied++;
      }
      if (gl && boundPage >= 0 && isCanvasDebug()) {
        const err = debugGlError(this.renderer, 'glyphs:upload');
        if (err === GL_OUT_OF_MEMORY) {
          throw new Error('GL_OUT_OF_MEMORY uploading glyph cells');
        }
      }
      return true;
    } catch (err) {
      this.available = false;
      this.logFallbackOnce(`glyph upload failed: ${String(err)}`);
      return false;
    } finally {
      if (gl && boundPage >= 0) {
        texSys.resetState?.();
      }
    }
  }

  private destroyMeshes(meshes: readonly NodeMeshEntry[]) {
    for (const m of meshes) {
      m.mesh.parent?.removeChild(m.mesh);
      const geom = m.mesh.geometry;
      const shader = m.mesh.shader;
      m.mesh.destroy({ texture: false, textureSource: false });
      geom?.destroy(true);
      shader?.destroy(false);
    }
  }

  private destroyNodeEntry(nodeId: number) {
    const entry = this.nodes.get(nodeId);
    if (!entry) return;
    this.destroyMeshes(entry.meshes);
    this.nodes.delete(nodeId);
  }

  private destroyAllNodes() {
    for (const entry of this.nodes.values()) this.destroyMeshes(entry.meshes);
    this.nodes.clear();
  }

  private destroyAllPages() {
    for (const page of this.pages.values()) {
      if (!page.source.destroyed) page.source.destroy();
    }
    this.pages.clear();
  }
}
