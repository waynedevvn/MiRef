// The frame player: applies canvas frames (docs/native-canvas.md) to a retained PixiJS 8 scene on WebGL2.
// It draws what the frame says and nothing more; every rule (item shapes, labels, z order, camera) is the core's.
// From S0: images decode in a worker (textures.ts), off-screen content is culled, one Blob per asset.
import { Application, Container, Graphics, Matrix, Rectangle, RenderTexture, Sprite, Texture, type TilingSprite } from 'pixi.js';
import { AdjustFilter } from './adjust-filter';
import type { App, PngRender, ShellEffect } from '../api';
import { canvasLog, debugGlError, glErrorStats, isCanvasDebug, recentDebugEvents, type CanvasDiagReport } from './debug';
import { CanvasDebugPanel } from './debugPanel';
import { GlyphLayer, hasGlyphBridge } from './glyphs';
import { drawGrid, dropGridTiles, makeGrid } from './grid';
import { MediaPool, mediaLimits, type MediaCandidate } from './media';
import { Flag, Kind, Op, decodeFrame, filterMode, filterParam, type DrawCmd, type FrameHeader, type ImageOp } from './protocol';
import { Scene, contentBounds, screenBox, worldScale, type Bounds, type Changes, type SceneNode } from './scene';
import { TextCache } from './text';
import { TextureCache, budgetsFor, lodSide as localLod, type AssetSource, type LodFn, type TextureStats, type VisibleImage } from './textures';
import { ViewFilter, grayClear } from './view-filter';
import { windingBands } from './winding';

/** True when an off-screen box sits within the margin (half a viewport each side by default) around `[0, 0, vw, vh]`. */
export function isNearViewport(
  box: { minX: number; minY: number; maxX: number; maxY: number },
  vw: number,
  vh: number,
  marginFraction = 0.5,
): boolean {
  const marginX = vw * marginFraction;
  const marginY = vh * marginFraction;
  return box.maxX > -marginX && box.minX < vw + marginX && box.maxY > -marginY && box.minY < vh + marginY;
}

/** Convert the core's canvas-space player position to one relative to the visible panel host. */
export function playerBarPosition(
  app: Pick<App, 'playerPosition'>,
  size: [number, number],
  viewport: { left: number; top: number; width: number; height: number },
  safeInsets: { left: number; top: number; right: number; bottom: number },
): [number, number] | null {
  if (size[0] <= 0 || size[1] <= 0) return null;
  const position = app.playerPosition?.(
    size[0], size[1],
    viewport.left + safeInsets.left, viewport.top + safeInsets.top,
    Math.max(0, viewport.width - safeInsets.left - safeInsets.right),
    Math.max(0, viewport.height - safeInsets.top - safeInsets.bottom),
  );
  return position ? [position[0] - viewport.left, position[1] - viewport.top] : null;
}

export interface PlayerOptions {
  /** Element the canvas is put into (it fills it). */
  host: HTMLElement;
  /** Text masks, glyph quads and the LOD rule come from the core. */
  app: Pick<App, 'rasterText'> &
    Partial<
      Pick<
        App,
        | 'lodSide'
        | 'decodeImage'
        | 'mediaProgress'
        | 'sharpText'
        | 'glyphFrame'
        | 'glyphRun'
        | 'glyphDropNode'
        | 'glyphClearNodes'
        | 'glyphUploads'
        | 'glyphEpoch'
        | 'glyphReset'
        | 'glyphStats'
      >
    >;
  assets: AssetSource;
  /** Phone limits: DPR 2, 96 MiB textures, 4096 side, 1 video / 6 GIFs. */
  phone: boolean;
  /** Overrides for tests. */
  textureBudgetBytes?: number;
}

export interface PlayerStats {
  renderer: string;
  textMode: 'field' | 'raster';
  nodes: number;
  drawn: number;
  images: number;
  textRuns: number;
  textPending: boolean;
  textBytes: number;
  glyphs: { glyphs: number; pages: number; plain: number; evicted: number; pending: boolean };
  textures: TextureStats;
  /** Image + text texture bytes. */
  gpuBytes: number;
  budgetBytes: number;
  media: { videos: number; gifs: number; posters: number };
  frames: number;
  errors: number;
  lastError: string | null;
  contextLost: boolean;
  restores: number;
  dpr: number;
}

interface View {
  node: SceneNode;
  kind: number;
  obj: Container;
  content?: Container;
  version: number;
  bounds: Bounds | null;
  graphics?: Graphics;
  // image
  placeholder?: Graphics;
  /** Since when the picture is awaited. */
  waitingSince?: number;
  progress?: Graphics;
  sprite?: Sprite;
  mask?: Graphics;
  baseTex?: Texture;
  cropTex?: Texture;
  adjust?: AdjustFilter;
  imageBox?: ImageOp;
  fadeFrom?: number;
  // text
  runs?: Sprite[];
  // grid
  grid?: TilingSprite;
}

const PLACEHOLDER = { dark: 0x343941, light: 0xe0e3e8 };
/** Stand-ins of pictures on their way: a frame this often, and none once nothing came for this long. */
const PULSE_FRAME_MS = 40;
const PULSE_REST_MS = 10_000;
const REDUCED_MOTION = () => typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
const n0 = (v: number) => (Number.isFinite(v) ? v : 0);

const PROGRESS = { dark: 0x6b7280, light: 0xa3aab6 };
const FADE_MS = 120;
/** Text is rastered at the exact zoom step once the zoom has not moved for this long. */
const SETTLE_MS = 150;
/** A frame that moved nodes within this window means a gesture or animation runs. */
const INTERACTIVE_MS = 120;
const MiB = 1024 * 1024;

const rgb = (rgba: number) => (rgba >>> 8) & 0xffffff;
const alphaOf = (rgba: number) => (rgba & 0xff) / 255;
function textRgb(color: number, tint: number): number {
  const channel = (shift: number) => Math.round(((color >>> shift) & 0xff) * ((tint >>> shift) & 0xff) / 255);
  return (channel(24) << 16) | (channel(16) << 8) | channel(8);
}
const tmp = new Matrix();

export class FramePlayer {
  readonly scene = new Scene();
  app!: Application;
  private world = new Container();
  private views = new Map<number, View>();
  private cache!: TextureCache;
  private text!: TextCache;
  private glyphs: GlyphLayer | null = null;
  private fieldMode = false;
  private loggedMissingBridge = false;
  private media!: MediaPool;
  private filter = new ViewFilter();
  private lod: LodFn;
  private dpr = 1;
  private header: FrameHeader | null = null;
  private dark = true;
  private raf = 0;
  private settleTimer: ReturnType<typeof setTimeout> | undefined;
  private lastMoveAt = -Infinity;
  private lastScaleAt = -Infinity;
  private textPending = false;
  private lastCamera = '';
  private progress = new Map<string, number>();
  /** When a piece of any picture last came, and the timer of the next pulse of the stand-ins. */
  private lastPieceAt = 0;
  private pulseTimer?: ReturnType<typeof setTimeout>;
  private lost = false;
  private contextLostCount = 0;
  private restores = 0;
  private frames = 0;
  private errors = 0;
  private lastError: string | null = null;
  private drawn = 0;
  private imagesDrawn = 0;
  private runsDrawn = 0;
  private destroyed = false;
  private maxTextureSize = 4096;
  private textureBudget: number;
  private textBudget: number;
  private diagFn?: () => CanvasDiagReport;
  private debugPanel?: CanvasDebugPanel;

  private constructor(private opts: PlayerOptions) {
    const app = opts.app;
    this.lod = app.lodSide ? (w, h, s, p, d, n) => app.lodSide!(w, h, s, p, d, n) : localLod;
    this.textureBudget = opts.textureBudgetBytes ?? budgetsFor(opts.phone).textureBytes;
    // Text shares the texture budget (spec 8 counts all GPU textures).
    this.textBudget = Math.round(this.textureBudget / 6);
  }

  static async create(opts: PlayerOptions): Promise<FramePlayer> {
    const p = new FramePlayer(opts);
    await p.init();
    return p;
  }

  private maxDpr() { return this.opts.phone ? 2 : 3; }

  private async init() {
    const host = this.opts.host;
    const rect = host.getBoundingClientRect();
    this.dpr = Math.min(globalThis.devicePixelRatio || 1, this.maxDpr());
    this.app = new Application();
    await this.app.init({
      preference: 'webgl',
      antialias: true,
      autoDensity: true,
      resolution: this.dpr,
      width: Math.max(1, Math.round(rect.width)),
      height: Math.max(1, Math.round(rect.height)),
      backgroundAlpha: 1,
      autoStart: false,
      sharedTicker: false,
      powerPreference: 'high-performance',
      preserveDrawingBuffer: false,
    });
    const canvas = this.app.canvas;
    canvas.style.display = 'block';
    host.appendChild(canvas);
    this.app.stage.addChild(this.world);
    const renderer = this.app.renderer;
    const gl = (renderer as unknown as { gl?: WebGL2RenderingContext }).gl;
    const deviceMax = gl ? (gl.getParameter(gl.MAX_TEXTURE_SIZE) as number) : 4096;
    this.maxTextureSize = deviceMax;
    const budgets = budgetsFor(this.opts.phone, deviceMax);
    budgets.textureBytes = this.textureBudget - this.textBudget;
    const decodeImage = this.opts.app.decodeImage;
    this.cache = new TextureCache(renderer, this.opts.assets, () => this.requestRender(), budgets, this.dpr, this.lod,
      undefined, decodeImage ? (bytes, side) => decodeImage.call(this.opts.app, bytes, side) : undefined);
    this.text = new TextCache(renderer, (...a) => this.opts.app.rasterText(...a), this.textBudget);
    const app = this.opts.app;
    this.glyphs = hasGlyphBridge(app) ? new GlyphLayer(renderer, app, this.opts.phone) : null;
    this.syncTextMode();
    this.media = new MediaPool(renderer, this.opts.assets, () => this.requestRender(), mediaLimits(this.opts.phone),
      (id, playing, time, duration) => app.mediaProgress?.(id, playing, time, duration));
    // Registered after Pixi's own listeners, so Pixi has its new context when we rebuild.
    canvas.addEventListener('webglcontextlost', this.onLost, false);
    canvas.addEventListener('webglcontextrestored', this.onRestored, false);
    if (isCanvasDebug()) {
      const limits = (renderer as unknown as { limits?: { maxBatchableTextures?: number; maxTextures?: number } }).limits;
      canvasLog('player:init', {
        renderer: renderer.name,
        dpr: this.dpr,
        phone: this.opts.phone,
        maxTextureSize: deviceMax,
        maxTextureUnits: gl ? (gl.getParameter(gl.MAX_TEXTURE_IMAGE_UNITS) as number) : null,
        maxBatchableTextures: limits?.maxBatchableTextures ?? null,
        textureBudget: this.textureBudget,
        imageBudget: budgets.textureBytes,
        textBudget: this.textBudget,
        maxSide: budgets.maxSide,
      });
      this.diagFn = () => this.diagnostics();
      (globalThis as { __mirefCanvasDiag?: () => unknown }).__mirefCanvasDiag = this.diagFn;
      const doc = host.ownerDocument;
      if (doc?.body) this.debugPanel = new CanvasDebugPanel(doc, this.diagFn);
    }
  }

  private onLost = () => {
    this.lost = true;
    this.contextLostCount++;
    cancelAnimationFrame(this.raf);
    this.raf = 0;
    canvasLog('gl:context-lost', { count: this.contextLostCount });
    this.debugPanel?.notify();
  };

  private onRestored = () => {
    this.lost = false;
    this.restores++;
    canvasLog('gl:context-restored', { restores: this.restores });
    this.rebuild();
    this.debugPanel?.notify();
  };

  /** Applies frames in order and draws. A frame the decoder rejects is skipped and counted. */
  apply(frames: Uint8Array[]) {
    let changed = false;
    for (const bytes of frames) {
      let ch: Changes;
      try {
        ch = this.scene.apply(decodeFrame(bytes));
      } catch (err) {
        this.errors++;
        this.lastError = String(err);
        console.error('[canvas] bad frame', err);
        continue;
      }
      this.frames++;
      this.sync(ch);
      changed = true;
    }
    if (changed && this.scene.header) this.applyHeader(this.scene.header);
    if (changed) this.renderNow();
  }

  /** Font added (`App.addFont`): masks and glyph atlas may change. */
  fontsChanged() {
    this.text.clear();
    this.glyphs?.onFontsChanged();
    for (const v of this.views.values()) if (v.kind === Kind.TEXT) v.version = -1;
    this.requestRender();
  }

  private readTextModeOverride(): 'field' | 'raster' | null {
    try {
      const v = globalThis.localStorage?.getItem('miref.text');
      if (v === 'field' || v === 'raster') return v;
    } catch {
      // Restricted storage environment.
    }
    return null;
  }

  private resolveTextMode(): boolean {
    const override = this.readTextModeOverride();
    const want = override !== null ? override === 'field' : Boolean(this.opts.app.sharpText?.());
    if (!want) return false;
    if (this.glyphs?.available) return true;
    if (!this.glyphs && !this.loggedMissingBridge) {
      this.loggedMissingBridge = true;
      console.warn('[canvas] distance-field text unavailable (glyph bridge missing); falling back to raster mode');
    }
    return false;
  }

  private syncTextMode() {
    const next = this.resolveTextMode();
    if (next === this.fieldMode) return;
    if (next) {
      this.text.clear();
      for (const v of this.views.values()) {
        if (v.runs) {
          for (const s of v.runs) { s.texture = Texture.EMPTY; s.visible = false; }
        }
      }
    } else {
      this.glyphs?.reset();
    }
    this.fieldMode = next;
    if (isCanvasDebug()) canvasLog('text:mode', { mode: next ? 'field' : 'raster' });
  }

  /** The original of `hash` is stored now (after `App.blobReady`). */
  blobReady(hash: string) {
    this.progress.delete(hash);
    this.lastPieceAt = performance.now();
    this.cache.blobReady(hash);
    this.media.blobReady(hash);
    this.requestRender();
  }

  /**
   * Render a world-space selection rectangle to a transparent PNG Blob using the live Pixi renderer,
   * keeping CPU rasterization and PNG encoding out of the wasm bundle.
   */
  renderSelectionPng(req: PngRender): Promise<Blob | null> {
    const canvas = this.renderSelectionCanvas(req);
    if (!canvas) return Promise.resolve(null);
    return new Promise((resolve) => {
      if (typeof canvas.toBlob === 'function') {
        canvas.toBlob((blob) => resolve(blob), 'image/png');
      } else {
        resolve(null);
      }
    });
  }

  private renderSelectionCanvas(req: PngRender): HTMLCanvasElement | null {
    if (this.lost || this.destroyed || !this.app) return null;
    const [rx, ry, rw, rh] = req.rect;
    if (
      !Number.isFinite(rx) || !Number.isFinite(ry) || !Number.isFinite(rw) || !Number.isFinite(rh)
      || rw <= 0 || rh <= 0 || !Number.isFinite(req.scale) || req.scale <= 0
    ) {
      return null;
    }
    // `WORLD` is scene node id 1 (`ref_scene::board::WORLD`).
    const worldView = this.views.get(1);
    if (!worldView) return null;
    const maxSide = Math.min(8192, this.maxTextureSize || 4096);
    const outW = Math.max(1, Math.min(maxSide, Math.round(rw * req.scale)));
    const outH = Math.max(1, Math.min(maxSide, Math.round(rh * req.scale)));
    const effScale = Math.min(outW / rw, outH / rh);

    const want = req.nodeIds.length > 0 ? new Set(req.nodeIds) : null;
    const savedVis: { obj: Container; visible: boolean }[] = [];
    const savedAlpha: { sprite: Sprite; alpha: number }[] = [];
    let antialias = false;
    const markVisible = (obj: Container, visible: boolean) => {
      if (obj.visible !== visible) {
        savedVis.push({ obj, visible: obj.visible });
        obj.visible = visible;
      }
    };
    const prepareSubtree = (id: number, show: boolean) => {
      const v = this.views.get(id);
      if (!v) return;
      if (show && v.version !== v.node.contentVersion) this.drawContent(v);
      const visible = show && v.node.visible;
      markVisible(v.obj, visible);
      if (v.content) markVisible(v.content, visible);
      const content = v.node.content;
      if (visible && content?.op === Op.GRAPHICS) {
        antialias ||= content.draws.some(draw =>
          (draw.geometry.tag === 3 || draw.geometry.tag === 4 || draw.geometry.tag === 5) &&
          (alphaOf(draw.fill) > 0 || alphaOf(draw.stroke) > 0)
        );
      }
      if (visible && v.kind === Kind.TEXT) {
        this.drawRuns(v, effScale, true);
      } else if (visible && v.kind === Kind.IMAGE && v.sprite && v.baseTex && !v.baseTex.destroyed) {
        const targetAlpha = alphaOf(v.node.tint);
        if (v.sprite.alpha !== targetAlpha) {
          savedAlpha.push({ sprite: v.sprite, alpha: v.sprite.alpha });
          v.sprite.alpha = targetAlpha;
        }
      }
      for (const childId of v.node.children) prepareSubtree(childId, visible);
    };

    let rt: RenderTexture | undefined;
    try {
      if (this.fieldMode && this.glyphs) this.glyphs.beginFrame();
      for (const childId of worldView.node.children) {
        prepareSubtree(childId, want === null || want.has(childId));
      }
      if (this.fieldMode && this.glyphs) this.glyphs.endFrame();
      rt = RenderTexture.create({ width: outW, height: outH, resolution: 1, antialias });
      worldView.obj.position.set(0, 0);
      worldView.obj.scale.set(1, 1);
      worldView.obj.rotation = 0;
      worldView.obj.skew.set(0, 0);
      this.app.renderer.render({
        container: worldView.obj,
        target: rt,
        transform: new Matrix(effScale, 0, 0, effScale, -rx * effScale, -ry * effScale),
        clear: true,
        clearColor: [0, 0, 0, 0],
      });
      return this.app.renderer.extract.canvas(rt) as HTMLCanvasElement;
    } catch {
      return null;
    } finally {
      rt?.destroy(true);
      this.place(worldView);
      for (let i = savedVis.length - 1; i >= 0; i--) savedVis[i].obj.visible = savedVis[i].visible;
      for (let i = savedAlpha.length - 1; i >= 0; i--) savedAlpha[i].sprite.alpha = savedAlpha[i].alpha;
    }
  }

  /** `ShellEffect` media from the core: the GIF/video of that item plays, pauses, seeks, … */
  mediaEffect(e: Extract<ShellEffect, { kind: 'media' }>) {
    if (!e.asset) return;
    this.media.control(e.asset, { id: e.id, playing: e.playing, loop: e.loop, muted: e.muted, volume: e.volume, speed: e.speed, seek: e.seek });
  }

  /** Download progress 0..1 of a missing blob, null when unknown. Shown on its placeholder. */
  setProgress(hash: string, fraction: number | null) {
    this.lastPieceAt = performance.now();
    if (fraction == null) this.progress.delete(hash);
    else this.progress.set(hash, Math.max(0, Math.min(1, fraction)));
    this.requestRender();
  }

  requestRender() {
    if (this.raf || this.lost || this.destroyed) return;
    this.raf = requestAnimationFrame(() => {
      this.raf = 0;
      this.render();
    });
  }

  private renderNow() {
    if (this.raf) { cancelAnimationFrame(this.raf); this.raf = 0; }
    this.render();
  }

  // ---- header ----

  private applyHeader(h: FrameHeader) {
    const prev = this.header;
    this.header = h;
    const dark = (h.flags & Flag.DARK) !== 0;
    if (dark !== this.dark) {
      this.dark = dark;
      for (const v of this.views.values()) {
        if (v.kind === Kind.IMAGE) v.imageBox = undefined;
        if (v.kind === Kind.IMAGE || v.kind === Kind.GRID) v.version = -1;
      }
    }
    const dpr = Math.min(h.dpr || 1, this.maxDpr());
    const r = this.app.renderer;
    if (!prev || prev.width !== h.width || prev.height !== h.height || dpr !== this.dpr) {
      this.dpr = dpr;
      r.resolution = dpr;
      r.resize(Math.max(1, Math.round(h.width)), Math.max(1, Math.round(h.height)), dpr);
      this.cache.setDpr(dpr);
    }
    const mode = filterMode(h.flags);
    const transparent = (h.flags & Flag.TRANSPARENT) !== 0;
    let clear = rgb(h.clear);
    if (mode === 1) clear = grayClear(clear);
    r.background.color = clear;
    r.background.alpha = transparent ? 0 : alphaOf(h.clear);
    if (mode > 0) {
      this.filter.set(mode, filterParam(h.flags));
      if (this.world.filters?.[0] !== this.filter) this.world.filters = [this.filter];
      this.world.filterArea = new Rectangle(0, 0, h.width, h.height);
    } else if (this.world.filters) {
      this.world.filters = null;
    }
  }

  // ---- retained scene -> display objects ----

  private sync(ch: Changes) {
    if (ch.reset) this.dropAll();
    for (const id of ch.removed) this.dropView(id);
    for (const id of ch.created) {
      const old = this.views.get(id);
      if (old) this.dropView(id, true);
      const node = this.scene.nodes.get(id);
      if (node) this.makeView(node);
    }
    const reparent = new Set<number>();
    for (const id of ch.moved) {
      const v = this.views.get(id);
      if (!v) continue;
      this.place(v);
      const parent = v.node.parent === 0 ? this.world : this.views.get(v.node.parent)?.obj;
      if (parent && v.obj.parent !== parent) reparent.add(v.node.parent);
    }
    for (const id of ch.created) {
      const v = this.views.get(id);
      if (v) { this.place(v); reparent.add(v.node.parent); }
    }
    for (const p of [...ch.reordered, ...reparent]) this.order(p);
    for (const id of ch.content) {
      const v = this.views.get(id);
      if (v) v.version = -1;
    }
    if (ch.moved.size || ch.created.size || ch.removed.size || ch.reset) this.lastMoveAt = performance.now();
  }

  private makeView(node: SceneNode): View {
    const obj = new Container();
    const v: View = { node, kind: node.kind, obj, version: -1, bounds: null };
    switch (node.kind) {
      case Kind.GRAPHICS:
      case Kind.PARTICLES:
        v.graphics = new Graphics();
        v.content = v.graphics;
        break;
      case Kind.IMAGE: {
        const c = new Container();
        v.placeholder = new Graphics();
        v.sprite = new Sprite(Texture.EMPTY);
        v.sprite.visible = false;
        c.addChild(v.placeholder, v.sprite);
        v.content = c;
        break;
      }
      case Kind.TEXT:
        v.content = new Container();
        v.runs = [];
        break;
      case Kind.GRID:
        v.grid = makeGrid();
        v.content = v.grid;
        break;
    }
    if (v.content) obj.addChild(v.content);
    // Children that already exist (kind change keeps them) come back under the new object.
    for (const id of node.children) {
      const child = this.views.get(id);
      if (child) obj.addChild(child.obj);
    }
    this.views.set(node.id, v);
    return v;
  }

  private place(v: View) {
    const n = v.node;
    const [a, b, c, d, tx, ty] = n.local;
    if (b === 0 && c === 0) {
      v.obj.position.set(tx, ty);
      v.obj.scale.set(a, d);
      v.obj.rotation = 0;
      v.obj.skew.set(0, 0);
    } else {
      tmp.set(a, b, c, d, tx, ty);
      v.obj.setFromMatrix(tmp);
    }
    v.obj.alpha = n.alpha;
    v.obj.visible = n.visible;
    const parent = n.parent === 0 ? this.world : this.views.get(n.parent)?.obj;
    if (parent && v.obj.parent !== parent) parent.addChild(v.obj);
  }

  private order(parentId: number) {
    const parent = parentId === 0 ? this.world : this.views.get(parentId)?.obj;
    if (!parent) return;
    const base = parentId === 0 ? 0 : (this.views.get(parentId)?.content ? 1 : 0);
    let i = base;
    for (const id of this.scene.children(parentId)) {
      const v = this.views.get(id);
      if (!v) continue;
      if (v.obj.parent !== parent) parent.addChild(v.obj);
      if (parent.getChildIndex(v.obj) !== i) parent.setChildIndex(v.obj, i);
      i++;
    }
  }

  private dropView(id: number, keepChildren = false) {
    const v = this.views.get(id);
    if (!v) return;
    // Child nodes have views of their own: detach them (a kind change re-adds them, a REMOVE drops them by id).
    void keepChildren;
    for (const child of [...v.obj.children]) if (child !== v.content) v.obj.removeChild(child);
    v.adjust?.destroy();
    if (v.kind === Kind.TEXT) this.glyphs?.dropNode(id);
    v.cropTex?.destroy(false);
    v.obj.parent?.removeChild(v.obj);
    v.content?.destroy({ children: true, texture: false, textureSource: false });
    v.obj.destroy();
    this.views.delete(id);
  }

  /** When each picture (by file hash) was first drawn. */
  private shownAt = new Map<string, number>();

  private dropAll() {
    for (const id of [...this.views.keys()]) this.dropView(id);
    this.world.removeChildren();
    // Textures stay: they are keyed by file hash, so the rebuilt views take them back at once. Dropping them here
    // blanked every picture on each full frame (items still arriving from the owner), the board flickered until
    // the whole board had loaded. Pictures no longer drawn go first when room is needed.
    this.glyphs?.clearNodes();
    // GIFs and videos play on; those of items that are gone stop with the next updates (`keepMs`).
  }

  /** A lost WebGL context came back: every GPU copy is gone. Rebuild every display object from the retained scene. */
  rebuild() {
    for (const id of [...this.views.keys()]) this.dropView(id);
    this.world.removeChildren();
    this.cache.clear();
    this.text.clear();
    this.media.clear();
    dropGridTiles();
    const r = this.app.renderer;
    const gl = (r as unknown as { gl?: WebGL2RenderingContext }).gl;
    if (gl) this.maxTextureSize = gl.getParameter(gl.MAX_TEXTURE_SIZE) as number;
    this.cache.setRenderer(r);
    this.text.setRenderer(r);
    this.glyphs?.setRenderer(r);
    this.syncTextMode();
    this.media.setRenderer(r);
    for (const n of this.scene.walk()) {
      const v = this.makeView(n);
      this.place(v);
    }
    this.order(0);
    for (const n of this.scene.nodes.values()) if (n.children.length) this.order(n.id);
    if (this.scene.header) { this.header = null; this.applyHeader(this.scene.header); }
    this.renderNow();
  }

  // ---- content ----

  private drawContent(v: View) {
    const c = v.node.content;
    v.version = v.node.contentVersion;
    if (!c) { v.bounds = null; return; }
    v.bounds = contentBounds(c);
    const tint = v.node.tint;
    switch (c.op) {
      case Op.GRAPHICS:
        if (v.graphics) { this.drawGraphics(v.graphics, c.draws); v.graphics.tint = rgb(tint); v.graphics.alpha = alphaOf(tint); }
        break;
      case Op.PARTICLES:
        if (v.graphics) {
          const g = v.graphics.clear();
          for (const p of c.particles) if ((p.color & 0xff) !== 0) g.rect(p.x, p.y, p.w, p.h).fill({ color: rgb(p.color), alpha: alphaOf(p.color) });
          g.tint = rgb(tint);
          g.alpha = alphaOf(tint);
        }
        break;
      case Op.GRID:
        if (v.grid) { drawGrid(v.grid, c, this.dark); v.grid.alpha = alphaOf(tint); }
        break;
      case Op.IMAGE:
        this.drawImageBox(v, c);
        break;
      case Op.TEXT:
        // Runs are drawn in the visibility pass (they depend on the zoom).
        break;
    }
  }

  private drawGraphics(g: Graphics, draws: DrawCmd[]) {
    g.clear();
    for (const cmd of draws) {
      const geo = cmd.geometry;
      const fillA = alphaOf(cmd.fill);
      const strokeA = alphaOf(cmd.stroke);
      const stroke = () => {
        if (strokeA > 0 && cmd.strokeWidth > 0) g.stroke({ color: rgb(cmd.stroke), alpha: strokeA, width: cmd.strokeWidth });
      };
      const fill = () => { if (fillA > 0) g.fill({ color: rgb(cmd.fill), alpha: fillA }); };
      if (geo.tag === 0) { g.rect(geo.x, geo.y, geo.w, geo.h); fill(); stroke(); continue; }
      if (geo.tag === 1) {
        g.roundRect(geo.x, geo.y, geo.w, geo.h, Math.min(geo.r, Math.abs(geo.w) / 2, Math.abs(geo.h) / 2));
        fill(); stroke(); continue;
      }
      if (geo.tag === 2) { g.ellipse(geo.cx, geo.cy, geo.rx, geo.ry); fill(); stroke(); continue; }
      if (geo.tag === 5) {
        if (fillA > 0) {
          // Submit disjoint pieces of the union as one fill. MSAA samples the
          // exterior without adding a second stroke along the band edges.
          const bands = windingBands(geo.paths);
          for (const band of bands) g.poly(band, true);
          if (bands.length > 0) fill();
        }
        continue;
      }
      const trace = (from: number, to: number) => {
        for (let i = from; i < to; i++) {
          const p = geo.paths[i];
          const pts = p.points;
          if (pts.length < 4) continue;
          g.moveTo(pts[0], pts[1]);
          for (let j = 2; j < pts.length; j += 2) g.lineTo(pts[j], pts[j + 1]);
          if (p.closed) g.closePath();
        }
      };
      if (geo.holes && fillA > 0 && geo.paths.length > 1) {
        // Even-odd: the first subpath is the outline, the others are holes cut out of it.
        trace(0, 1);
        fill();
        for (let i = 1; i < geo.paths.length; i++) { trace(i, i + 1); g.cut(); }
        if (strokeA > 0) { trace(0, geo.paths.length); stroke(); }
      } else {
        trace(0, geo.paths.length);
        fill();
        stroke();
      }
    }
  }

  private drawImageBox(v: View, op: ImageOp) {
    const sprite = v.sprite!;
    const tint = rgb(v.node.tint);
    const grayscale = (op.flags & 2) !== 0;
    if (op.adjust || grayscale) {
      if (!v.adjust) {
        v.adjust = new AdjustFilter(sprite);
        sprite.filters = [v.adjust];
      }
      // Use the core's crop even when the Pixi frame is widened to one texel at a low LOD.
      v.adjust.set(op.adjust, tint, grayscale, [op.cropX, op.cropY, op.cropW, op.cropH]);
    } else if (v.adjust) {
      sprite.filters = null;
      v.adjust.destroy();
      v.adjust = undefined;
    }
    sprite.tint = v.adjust ? 0xffffff : tint;

    // Slider previews update uniforms without rebuilding the mask or replacing the cropped texture.
    const previous = v.imageBox;
    v.imageBox = op;
    const maskFlags = 0x30;
    const ph = v.placeholder!;
    const sameLasso = previous?.lasso?.length === op.lasso?.length
      && (op.lasso?.every((point, index) => point === previous?.lasso?.[index]) ?? true);
    if (previous && previous.width === op.width && previous.height === op.height
      && previous.radius === op.radius && (previous.flags & maskFlags) === (op.flags & maskFlags)
      && sameLasso && previous.cropX === op.cropX && previous.cropY === op.cropY
      && previous.cropW === op.cropW && previous.cropH === op.cropH) {
      ph.tint = tint;
      ph.alpha = alphaOf(v.node.tint);
      return;
    }
    const r = Math.min(op.radius, op.width / 2, op.height / 2);
    const ellipse = (op.flags & 0x10) !== 0;
    const lasso = (op.flags & 0x20) !== 0 && op.lasso && op.lasso.length >= 6 ? op.lasso : undefined;
    const polygon = lasso ? Array.from(lasso, (value, index) => index % 2 === 0 ? value * op.width : value * op.height) : undefined;
    ph.clear();
    if (polygon) ph.poly(polygon); else if (ellipse) ph.ellipse(op.width / 2, op.height / 2, op.width / 2, op.height / 2); else if (r > 0) ph.roundRect(0, 0, op.width, op.height, r); else ph.rect(0, 0, op.width, op.height);
    ph.fill({ color: this.dark ? PLACEHOLDER.dark : PLACEHOLDER.light });
    ph.tint = rgb(v.node.tint);
    ph.alpha = alphaOf(v.node.tint);
    if (r > 0 || ellipse || polygon) {
      if (!v.mask) { v.mask = new Graphics(); v.content!.addChild(v.mask); }
      v.mask.clear();
      if (polygon) v.mask.poly(polygon); else if (ellipse) v.mask.ellipse(op.width / 2, op.height / 2, op.width / 2, op.height / 2); else v.mask.roundRect(0, 0, op.width, op.height, r);
      v.mask.fill(0xffffff);
      v.sprite!.mask = v.mask;
    } else if (v.mask) {
      v.sprite!.mask = null;
      v.mask.destroy();
      v.mask = undefined;
    }
    // Crop or size may differ: bind the same picture again (no new fade).
    this.bindTexture(v, op, v.baseTex, true);
  }

  private bindTexture(v: View, op: ImageOp, base: Texture | undefined, force = false, now = performance.now()) {
    const sprite = v.sprite!;
    if (!base || base.destroyed) {
      if (v.baseTex || force) {
        v.cropTex?.destroy(false);
        v.cropTex = undefined;
        v.baseTex = undefined;
        sprite.texture = Texture.EMPTY;
        sprite.visible = false;
      }
      return;
    }
    if (v.baseTex === base && !force) return;
    const first = !v.baseTex;
    v.cropTex?.destroy(false);
    v.cropTex = undefined;
    v.baseTex = base;
    const full = op.cropX === 0 && op.cropY === 0 && op.cropW === 1 && op.cropH === 1;
    if (full) sprite.texture = base;
    else {
      const sw = base.source.width, sh = base.source.height;
      const fx = Math.max(0, Math.min(sw - 1, op.cropX * sw));
      const fy = Math.max(0, Math.min(sh - 1, op.cropY * sh));
      const fw = Math.max(1, Math.min(sw - fx, op.cropW * sw));
      const fh = Math.max(1, Math.min(sh - fy, op.cropH * sh));
      v.cropTex = new Texture({ source: base.source, frame: new Rectangle(fx, fy, fw, fh) });
      sprite.texture = v.cropTex;
    }
    sprite.width = op.width;
    sprite.height = op.height;
    sprite.tint = v.adjust ? 0xffffff : rgb(v.node.tint);
    sprite.visible = true;
    // Still images fade in over 0.12 s the first time (gpu.rs `fade`); level upgrades swap at once.
    if (first && op.media === 0) {
      // By file, not by view: a redrawn board (items added by others) shows what was there without fading it again.
      const since = this.shownAt.get(op.source) ?? now;
      this.shownAt.set(op.source, since);
      v.fadeFrom = now - since < FADE_MS ? since : undefined;
    }
  }

  private drawRuns(v: View, scale: number, settled: boolean) {
    if (this.fieldMode && this.glyphs) {
      const c = v.node.content;
      if (!c || c.op !== Op.TEXT) { this.glyphs.dropNode(v.node.id); return; }
      const res = this.glyphs.syncNode(v.node.id, v.node.contentVersion, c.runs, v.node.tint, v.content!, scale, settled);
      if (res.bounds) v.bounds = res.bounds;
      this.runsDrawn += res.runCount;
      return;
    }
    const c = v.node.content;
    const holder = v.content!;
    const runs = v.runs!;
    if (!c || c.op !== Op.TEXT) {
      for (const s of runs) s.visible = false;
      return;
    }
    const b: Bounds = { minX: Infinity, minY: Infinity, maxX: -Infinity, maxY: -Infinity };
    let count = 0;
    for (let i = 0; i < c.runs.length; i++) {
      const run = c.runs[i];
      const t = this.text.get(run, scale, settled, v.node.id, i, textRgb(run.color, v.node.tint));
      let s = runs[i];
      if (!s) { s = new Sprite(Texture.EMPTY); runs[i] = s; holder.addChild(s); }
      if (!t) { s.visible = false; continue; }
      s.texture = t.texture;
      s.position.set(t.x, t.y);
      s.width = t.width;
      s.height = t.height;
      s.tint = t.tint;
      s.alpha = alphaOf(run.color) * alphaOf(v.node.tint);
      s.visible = true;
      count++;
      if (t.x < b.minX) b.minX = t.x;
      if (t.y < b.minY) b.minY = t.y;
      if (t.x + t.width > b.maxX) b.maxX = t.x + t.width;
      if (t.y + t.height > b.maxY) b.maxY = t.y + t.height;
    }
    for (let i = c.runs.length; i < runs.length; i++) runs[i].visible = false;
    if (count === c.runs.length && b.minX <= b.maxX) v.bounds = b;
    this.runsDrawn += count;
  }

  // ---- drawing ----

  private render() {
    if (this.lost || this.destroyed || !this.app) return;
    const now = performance.now();
    this.scene.updateWorld();
    const camera = this.cameraKey();
    if (camera !== this.lastCamera) { this.lastCamera = camera; this.lastScaleAt = now; }
    const interactive = now - this.lastMoveAt < INTERACTIVE_MS;
    const settled = now - this.lastScaleAt >= SETTLE_MS;
    const vw = this.header?.width ?? this.app.renderer.width;
    const vh = this.header?.height ?? this.app.renderer.height;
    const visible: { v: View; req: VisibleImage; op: ImageOp }[] = [];
    const reqs: VisibleImage[] = [];
    const nearVisible: string[] = [];
    const mediaCands: MediaCandidate[] = [];
    let animating = false;
    let waiting = false;
    this.drawn = 0;
    this.runsDrawn = 0;
    this.syncTextMode();
    if (this.fieldMode && this.glyphs) {
      this.glyphs.beginFrame();
      this.cache.budgets.textureBytes = Math.max(16 * MiB,
        this.textureBudget - this.glyphs.bytes - this.media.bytes());
    } else {
      this.text.beginFrame(this.opts.app.glyphEpoch?.());
      // Text and media (posters, live frames) share the budget: what they hold now is not there for images.
      this.cache.budgets.textureBytes = Math.max(16 * MiB,
        this.textureBudget - Math.max(this.text.bytes, this.textBudget) - this.media.bytes());
    }

    for (const v of this.views.values()) {
      if (v.version !== v.node.contentVersion) this.drawContent(v);
      if (!v.content) continue;
      const n = v.node;
      if (!n.shown || !v.bounds) { v.content.visible = false; continue; }
      const s = screenBox(n.world, v.bounds);
      const x0 = Math.max(0, s.minX), y0 = Math.max(0, s.minY), x1 = Math.min(vw, s.maxX), y1 = Math.min(vh, s.maxY);
      const inView = x1 > x0 && y1 > y0;
      const area = inView ? (x1 - x0) * (y1 - y0) : 0;
      // S0: culling keeps phones at frame rate with 2,000 images.
      v.content.visible = inView;
      if (!inView) {
        if (v.kind === Kind.IMAGE && isNearViewport(s, vw, vh)) {
          const op = n.content as ImageOp;
          if (op.sourceKind === 0 && op.media !== 2) {
            nearVisible.push(TextureCache.prefix(op.source, (op.flags & 1) !== 0, false));
          }
        }
        continue;
      }
      this.drawn++;
      const scale = worldScale(n.world);
      if (v.kind === Kind.TEXT) {
        this.drawRuns(v, scale * this.dpr, settled);
        continue;
      }
      if (v.kind !== Kind.IMAGE) continue;
      const op = n.content as ImageOp;
      if (op.sourceKind !== 0) continue; // URL sources: link cards draw their own poster through the core.
      const req: VisibleImage = {
        asset: op.source,
        nearest: (op.flags & 1) !== 0,
        gray: false, // The sprite's filter handles grayscale and adjustment on the same texture.
        width: op.width / Math.max(1e-4, op.cropW),
        height: op.height / Math.max(1e-4, op.cropH),
        scale,
        area,
        nativeW: op.nativeW,
        nativeH: op.nativeH,
      };
      if (op.media !== 0) {
        const shown = Math.min(op.width, op.height) * scale;
        mediaCands.push({
          asset: op.source, kind: op.media === 1 ? 'gif' : 'video', side: shown,
          want: Math.max(req.width, req.height) * scale * this.dpr, area, playing: (op.flags & 4) !== 0,
        });
      }
      if (op.media !== 2) reqs.push(req);
      visible.push({ v, req, op });
    }

    this.media.update(mediaCands, now);
    this.cache.beginFrame(reqs, interactive, nearVisible);
    this.imagesDrawn = 0;
    for (const { v, req, op } of visible) {
      const live = op.media !== 0 ? this.media.texture(op.source) : undefined;
      const tex = live ?? (op.media !== 2 ? this.cache.get(req) : undefined);
      this.bindTexture(v, op, tex, false, now);
      if (tex) this.imagesDrawn++;
      if (v.fadeFrom !== undefined) {
        const t = (now - v.fadeFrom) / FADE_MS;
        if (t >= 1) { v.fadeFrom = undefined; v.sprite!.alpha = alphaOf(v.node.tint); }
        else { v.sprite!.alpha = Math.max(0, t) * alphaOf(v.node.tint); animating = true; }
      } else if (v.sprite) v.sprite.alpha = alphaOf(v.node.tint);
      // Only stands in for a picture that is not here yet: behind one with see-through parts it would show for good.
      if (v.placeholder) v.placeholder.visible = !v.sprite?.visible || v.fadeFrom !== undefined;
      // On its way: the stand-in breathes, each picture a little after its neighbour. It rests once nothing comes.
      if (v.placeholder) {
        if (tex) v.waitingSince = undefined; else v.waitingSince ??= now;
        const comes = !tex && !REDUCED_MOTION() && now - Math.max(this.lastPieceAt, v.waitingSince ?? 0) < PULSE_REST_MS;
        v.placeholder.alpha = comes ? 0.72 + 0.28 * Math.cos(now / 260 - (n0(v.node.world[4]) + n0(v.node.world[5])) / 180) : 1;
        waiting ||= comes;
      }
      this.drawProgress(v, op, req.scale);
    }
    // Evict first, so nothing destroyed this frame stays bound during render().
    this.cache.endFrame(interactive);
    if (this.fieldMode && this.glyphs) {
      if (!this.glyphs.endFrame()) {
        this.syncTextMode();
        this.requestRender();
      }
    } else {
      this.text.endFrame();
    }
    // Sprites off screen must not hold a texture eviction destroyed.
    for (const v of this.views.values()) {
      if (v.baseTex?.destroyed && v.node.content?.op === Op.IMAGE) this.bindTexture(v, v.node.content, undefined);
      if (v.runs) {
        for (const s of v.runs) {
          if (s.texture.destroyed) { s.texture = Texture.EMPTY; s.visible = false; }
        }
      }
    }

    const waitForSettle = this.fieldMode ? (this.glyphs?.needsSettle ?? false) : !settled;
    const textPending = this.fieldMode ? (this.glyphs?.pending ?? false) : this.text.pending;
    this.textPending = waitForSettle || textPending;
    this.app.render();
    if (isCanvasDebug()) {
      debugGlError(this.app.renderer, 'player:render');
      this.debugPanel?.notify();
    }

    if (animating || this.media.playing()) this.requestRender();
    else if (waiting) {
      clearTimeout(this.pulseTimer);
      this.pulseTimer = setTimeout(() => this.requestRender(), PULSE_FRAME_MS);
    }
    if (this.textPending) {
      clearTimeout(this.settleTimer);
      const settleDelay = SETTLE_MS - (now - this.lastScaleAt) + 1;
      const retryNow = textPending && (this.fieldMode || settled);
      this.settleTimer = setTimeout(() => this.requestRender(), retryNow ? 16 : settleDelay);
    }
  }

  private drawProgress(v: View, op: ImageOp, scale: number) {
    const f = v.baseTex ? undefined : this.progress.get(op.source);
    if (f === undefined) {
      if (v.progress) v.progress.visible = false;
      return;
    }
    if (!v.progress) { v.progress = new Graphics(); v.content!.addChildAt(v.progress, 1); }
    const h = Math.min(op.height * 0.1, 4 / Math.max(1e-6, scale));
    const inset = Math.min(op.width * 0.1, 12 / Math.max(1e-6, scale));
    const w = op.width - inset * 2;
    v.progress.clear()
      .rect(inset, op.height - inset - h, w, h).fill({ color: this.dark ? PROGRESS.dark : PROGRESS.light, alpha: 0.35 })
      .rect(inset, op.height - inset - h, w * f, h).fill({ color: this.dark ? PROGRESS.dark : PROGRESS.light });
    v.progress.visible = true;
  }

  /** Scales of the top-level groups: when these change, the zoom moved. */
  private cameraKey() {
    let key = '';
    for (const id of this.scene.root) {
      const n = this.scene.nodes.get(id);
      if (n && n.children.length) key += `${worldScale(n.world).toPrecision(6)};`;
    }
    return key;
  }

  /** Current camera zoom from the first root group node (1 when empty). */
  private currentZoom(): number {
    for (const id of this.scene.root) {
      const n = this.scene.nodes.get(id);
      if (n && n.children.length) return worldScale(n.world);
    }
    return 1;
  }

  stats(): PlayerStats {
    const textures = this.cache.stats();
    const gs = this.glyphs?.stats();
    const textBytes = this.fieldMode && this.glyphs ? this.glyphs.bytes : this.text.bytes;
    return {
      renderer: this.app?.renderer.name ?? 'none',
      textMode: this.fieldMode ? 'field' : 'raster',
      nodes: this.scene.nodes.size,
      drawn: this.drawn,
      images: this.imagesDrawn,
      textRuns: this.runsDrawn,
      textPending: this.textPending,
      textBytes,
      glyphs: {
        glyphs: gs?.glyphs ?? 0,
        pages: gs?.allocatedPages ?? 0,
        plain: gs?.plain ?? 0,
        evicted: gs?.evicted ?? 0,
        pending: gs?.pending ?? false,
      },
      textures,
      gpuBytes: textures.gpuBytes + textBytes + this.media.bytes(),
      budgetBytes: this.textureBudget,
      media: this.media.counts(),
      frames: this.frames,
      errors: this.errors,
      lastError: this.lastError,
      contextLost: this.lost,
      restores: this.restores,
      dpr: this.dpr,
    };
  }

  /** Peak counters start again (tests). */
  resetPeaks() { this.cache.resetPeak(); }

  /** On-device diagnostic snapshot (`?debug=canvas` exposes this via the panel Copy button and `window.__mirefCanvasDiag()`). */
  diagnostics(): CanvasDiagReport {
    const renderer = this.app?.renderer;
    const gl = (renderer as unknown as { gl?: WebGL2RenderingContext } | undefined)?.gl;
    const limits = (renderer as unknown as { limits?: { maxBatchableTextures?: number; maxTextures?: number } } | undefined)?.limits;
    const textStats = this.text.stats();
    const texStats = this.cache.stats();
    const glErrs = glErrorStats();
    const zoom = this.currentZoom();
    const textNodes = [];
    for (const v of this.views.values()) {
      if (v.kind !== Kind.TEXT || !v.content?.visible || v.node.content?.op !== Op.TEXT) continue;
      const runs = (v.runs ?? []).slice(0, v.node.content.runs.length).map((s, i) => ({
        i,
        text: v.node.content!.op === Op.TEXT ? v.node.content!.runs[i].text.slice(0, 24) : '',
        visible: s.visible,
        w: Math.round(s.width),
        h: Math.round(s.height),
        tw: s.texture.source?.width ?? 0,
        th: s.texture.source?.height ?? 0,
        destroyed: s.texture.destroyed,
      }));
      textNodes.push({
        id: v.node.id,
        scale: Number((worldScale(v.node.world) * this.dpr).toFixed(3)),
        runCount: runs.length,
        hidden: runs.filter((r) => !r.visible).length,
        destroyed: runs.filter((r) => r.destroyed).length,
        zeroDim: runs.filter((r) => r.w <= 0 || r.h <= 0 || r.tw <= 0 || r.th <= 0).length,
        runs,
      });
    }
    const maxTextureUnits = gl ? (gl.getParameter(gl.MAX_TEXTURE_IMAGE_UNITS) as number) : null;
    const maxBatchableTextures = limits?.maxBatchableTextures ?? null;
    const playerStats = this.stats();
    return {
      timestamp: new Date().toISOString(),
      counters: {
        frames: this.frames,
        errors: this.errors,
        lastError: this.lastError,
        textMode: playerStats.textMode,
        glyphCount: playerStats.glyphs.glyphs,
        glyphPages: playerStats.glyphs.pages,
        glyphPlain: playerStats.glyphs.plain,
        glyphEvicted: playerStats.glyphs.evicted,
        glyphBytes: this.glyphs?.bytes ?? 0,
        glyphPending: playerStats.glyphs.pending,
        textMasksMade: textStats.masksMade,
        textCached: textStats.cached,
        textEmptyCached: textStats.emptyCached,
        textRunsRequested: textStats.frameRunsRequested,
        textRunsDrawn: this.runsDrawn,
        textNullRuns: textStats.frameNullTotal,
        textNullByReason: textStats.frameNullByReason,
        textFreshUploadGlErrors: textStats.frameFreshUploadGlErrorCount,
        textBlankMasks: textStats.frameBlankMaskCount,
        textDestroyedRecoveries: textStats.destroyedRecoveries,
        glErrors: glErrs.count,
        lastGlError: glErrs.last,
        textureUploadsFailed: textStats.uploadErrors + texStats.uploadFailed,
        textUploadErrors: textStats.uploadErrors,
        imageUploadErrors: texStats.uploadFailed,
        imageDecodeFailed: texStats.failed,
        evictionsText: textStats.evictions,
        evictionsImage: texStats.evictions,
        contextLost: this.lost,
        contextLostCount: this.contextLostCount,
        contextRestoredCount: this.restores,
        zoom: Number(zoom.toFixed(4)),
        zoomPct: Math.round(zoom * 100),
        renderer: renderer?.name ?? 'none',
        maxTextureSize: this.maxTextureSize,
        maxTextureUnits,
        maxBatchableTextures,
        textBytes: playerStats.textBytes,
        textBudget: this.text.budgetBytes,
        imageBytes: texStats.gpuBytes,
        imageBudget: texStats.budgetBytes,
        gpuBytes: playerStats.gpuBytes,
        totalBudget: this.textureBudget,
        dpr: this.dpr,
        devicePixelRatio: typeof window !== 'undefined' ? window.devicePixelRatio : this.dpr,
        phone: this.opts.phone,
        ua: typeof navigator !== 'undefined' ? navigator.userAgent : '',
      },
      missingRuns: this.text.frameNullRuns(),
      freshUploadGlErrors: this.text.frameFreshUploadGlErrors(),
      blankMasks: this.text.frameBlankMasks(),
      stats: playerStats,
      gl: gl ? {
        maxTextureSize: this.maxTextureSize,
        maxTextureUnits: maxTextureUnits!,
        maxBatchableTextures,
        error: glErrs.last?.code ?? 0,
      } : null,
      images: this.cache?.inspect() ?? [],
      textCached: textStats.cached,
      textNodes,
      events: recentDebugEvents(),
    };
  }

  destroy() {
    this.destroyed = true;
    this.debugPanel?.destroy();
    this.debugPanel = undefined;
    const g = globalThis as { __mirefCanvasDiag?: unknown };
    if (this.diagFn && g.__mirefCanvasDiag === this.diagFn) delete g.__mirefCanvasDiag;
    cancelAnimationFrame(this.raf);
    clearTimeout(this.settleTimer);
    const canvas = this.app?.canvas;
    canvas?.removeEventListener('webglcontextlost', this.onLost);
    canvas?.removeEventListener('webglcontextrestored', this.onRestored);
    for (const id of [...this.views.keys()]) this.dropView(id);
    this.cache?.destroy();
    this.text?.clear();
    this.glyphs?.destroy();
    this.glyphs = null;
    this.media?.destroy();
    dropGridTiles();
    this.app?.destroy(true, { children: true });
  }
}
