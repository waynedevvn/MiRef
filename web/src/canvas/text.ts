// Text runs rastered in wasm by `ref-text` (`App.rasterText`). The core places each run on a baseline
// and returns its pixel bounds as an outline mask or a premultiplied RGBA texture.
// Cached per run and zoom step (quarter octaves, rounded up so text is never blurred by upscaling); while the zoom
// moves, the nearest cached step is stretched, and the exact step is rastered once the zoom settles.
import { BufferImageSource, Texture, type Renderer } from 'pixi.js';
import type { App } from '../api';
import {
  canvasLog,
  debugGlError,
  glErrorName,
  isCanvasDebug,
  type BlankTextMaskRun,
  type FreshUploadGlErrorRun,
  type NullTextRun,
  type TextNullReason,
} from './debug';
import type { TextRun } from './protocol';

export type RasterText = App['rasterText'];

export interface TextSprite {
  texture: Texture;
  tint: number;
  /** Box in the run's local units, relative to the node (run.x and baseline already added). */
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface TextCacheStats {
  masksMade: number;
  cached: number;
  emptyCached: number;
  bytes: number;
  budgetBytes: number;
  evictions: number;
  uploadErrors: number;
  destroyedRecoveries: number;
  frameRunsRequested: number;
  frameNullTotal: number;
  frameNullByReason: Record<TextNullReason, number>;
  frameFreshUploadGlErrorCount: number;
  frameBlankMaskCount: number;
}

interface Entry {
  texture: Texture;
  rgba: boolean;
  left: number;
  top: number;
  w: number;
  h: number;
  scale: number;
  minPpem: number;
  maxPpem: number;
  bytes: number;
  touched: number;
  frame: number;
  madeFrame: number;
  uploadGlErr: number;
  nonZero: number;
}

/** Rastered glyph pixels are capped at this height per em; larger zoom stretches the cap level. */
const MAX_EM_PX = 1024;
/** Raster work per frame before the rest waits for the next frame. */
const FRAME_BUDGET_MS = 8;
const MAX_FRAME_DIAG_RUNS = 200;

export const runKey = (r: TextRun) => `${r.family}\u0000${r.size}\u0000${r.weight}\u0000${r.italic ? 1 : 0}\u0000${r.spacing}\u0000${r.text}`;

/** Quarter-octave step at or above `scale`. */
export function zoomStep(scale: number): number {
  const s = Math.max(1 / 64, scale);
  return 2 ** (Math.ceil(Math.log2(s) * 4 - 1e-9) / 4);
}

export class TextCache {
  private runs = new Map<string, Set<Entry>>();
  /** Runs whose mask was null (no glyphs, or no raster yet): not asked again at that step. */
  private empty = new Set<string>();
  bytes = 0;
  masksMade = 0;
  evictions = 0;
  uploadErrors = 0;
  destroyedRecoveries = 0;
  private fontEpoch: number | undefined;
  private frame = 0;
  private frameStart = 0;
  private debug = false;
  private lastMakeFail: 'empty' | 'upload-error' | null = null;
  private frameRunsRequested = 0;
  private nullRuns: NullTextRun[] = [];
  private nullByReason: Record<TextNullReason, number> = {
    'empty-cached': 0,
    'no-raster-yet': 0,
    'texture-destroyed': 0,
    'upload-error': 0,
  };
  private freshUploadGlErrors: FreshUploadGlErrorRun[] = [];
  private blankMasks: BlankTextMaskRun[] = [];
  /** True when some run waits for a raster (budget used up, or zoom not settled). */
  pending = false;

  constructor(private renderer: Renderer, private raster: RasterText, public budgetBytes: number) {
    this.debug = isCanvasDebug();
  }

  setRenderer(renderer: Renderer) { this.renderer = renderer; }

  beginFrame(fontEpoch?: number) {
    if (this.fontEpoch !== fontEpoch) {
      this.clear();
      this.fontEpoch = fontEpoch;
    }
    this.frame++;
    this.frameStart = performance.now();
    this.pending = false;
    this.debug = isCanvasDebug();
    if (this.debug) {
      this.frameRunsRequested = 0;
      this.nullRuns.length = 0;
      this.nullByReason['empty-cached'] = 0;
      this.nullByReason['no-raster-yet'] = 0;
      this.nullByReason['texture-destroyed'] = 0;
      this.nullByReason['upload-error'] = 0;
      this.freshUploadGlErrors.length = 0;
      this.blankMasks.length = 0;
    }
  }

  /**
   * Sprite for a run at `scale` (device pixels per local unit). `settled`: the zoom stopped moving, so the exact step
   * may be rastered even when an older one could be stretched.
   */
  get(
    run: TextRun, scale: number, settled: boolean, nodeId?: number, runIndex?: number, rgb = run.color >>> 8,
  ): TextSprite | null {
    if (!run.text || (run.color & 0xff) === 0) return null;
    if (this.debug) this.frameRunsRequested++;
    const maskKey = runKey(run);
    const rgbaKey = `${maskKey}\u0000rgba:${rgb}`;
    const step = Math.min(zoomStep(scale), MAX_EM_PX / Math.max(1e-3, run.size));
    const ppem = Math.fround(Math.min(run.size * scale, 65535));
    const masks = this.runs.get(maskKey);
    const colors = this.runs.get(rgbaKey);
    const match = (e: Entry) => e.scale === step && ppem >= e.minPpem && ppem < e.maxPpem;
    const mask = masks && Array.from(masks).find(match);
    let key = mask ? maskKey : rgbaKey;
    let entry = mask ?? (colors && Array.from(colors).find(match));
    let wasDestroyed = false;
    if (entry?.texture.destroyed) {
      wasDestroyed = true;
      this.destroyedRecoveries++;
      if (this.debug) canvasLog('text:destroyed', { text: run.text.slice(0, 24), step: Number(step.toFixed(3)) });
      this.drop(key, entry);
      entry = undefined;
    }
    let emptyKey = '';
    let alreadyEmpty = false;
    if (!entry) {
      emptyKey = `${maskKey}@${step}`;
      alreadyEmpty = this.empty.has(emptyKey);
      this.lastMakeFail = null;
    }
    if (!entry && !alreadyEmpty) {
      const nearest = closest(masks, colors, step, ppem);
      const canRaster = performance.now() - this.frameStart < FRAME_BUDGET_MS || !nearest;
      if ((settled || !nearest) && canRaster) {
        entry = this.make(run, step, rgb, ppem) ?? undefined;
        if (entry && !entry.texture.destroyed) {
          key = entry.rgba ? rgbaKey : maskKey;
          let levels = this.runs.get(key);
          if (!levels) this.runs.set(key, (levels = new Set()));
          levels.add(entry);
        } else if (!entry && this.lastMakeFail === 'empty') {
          this.empty.add(emptyKey);
          if (this.debug) {
            canvasLog('text:empty', {
              text: run.text.slice(0, 24), size: run.size, weight: run.weight, step: Number(step.toFixed(3)),
            });
          }
        }
      } else {
        this.pending = true;
      }
      entry ??= nearest;
    }
    if (!entry || entry.texture.destroyed) {
      let reason: TextNullReason;
      if (entry?.texture.destroyed) {
        this.drop(key, entry);
        reason = 'texture-destroyed';
      } else if (this.lastMakeFail === 'upload-error') {
        reason = 'upload-error';
      } else if (alreadyEmpty) {
        reason = 'empty-cached';
      } else if (wasDestroyed) {
        reason = 'texture-destroyed';
      } else {
        reason = 'no-raster-yet';
      }
      this.recordNull(maskKey, run.text, step, reason, nodeId, runIndex);
      return null;
    }
    entry.touched = performance.now();
    entry.frame = this.frame;
    if (this.debug && entry.madeFrame === this.frame) {
      if (entry.uploadGlErr !== 0 && this.freshUploadGlErrors.length < MAX_FRAME_DIAG_RUNS) {
        this.freshUploadGlErrors.push({
          key,
          text: run.text.slice(0, 32),
          step: Number(step.toFixed(4)),
          glErr: entry.uploadGlErr,
          glErrName: glErrorName(entry.uploadGlErr),
          w: entry.w,
          h: entry.h,
          nonZero: entry.nonZero,
          ...(nodeId !== undefined ? { nodeId } : {}),
          ...(runIndex !== undefined ? { runIndex } : {}),
        });
      }
      if (entry.nonZero === 0 && this.blankMasks.length < MAX_FRAME_DIAG_RUNS) {
        this.blankMasks.push({
          key,
          text: run.text.slice(0, 32),
          step: Number(step.toFixed(4)),
          w: entry.w,
          h: entry.h,
          ...(nodeId !== undefined ? { nodeId } : {}),
          ...(runIndex !== undefined ? { runIndex } : {}),
        });
      }
    }
    return {
      texture: entry.texture,
      tint: entry.rgba ? 0xffffff : rgb,
      x: run.x + entry.left / entry.scale,
      y: run.baseline + entry.top / entry.scale,
      width: entry.w / entry.scale,
      height: entry.h / entry.scale,
    };
  }

  private recordNull(
    key: string,
    text: string,
    step: number,
    reason: TextNullReason,
    nodeId?: number,
    runIndex?: number,
  ) {
    if (!this.debug) return;
    this.nullByReason[reason]++;
    if (this.nullRuns.length < MAX_FRAME_DIAG_RUNS) {
      this.nullRuns.push({
        key,
        text: text.slice(0, 32),
        step: Number(step.toFixed(4)),
        reason,
        ...(nodeId !== undefined ? { nodeId } : {}),
        ...(runIndex !== undefined ? { runIndex } : {}),
      });
    }
  }

  private make(run: TextRun, scale: number, rgb: number, ppem: number): Entry | null {
    const raster = this.raster(run.text, run.family, run.size, run.weight, run.italic, run.spacing, scale, rgb * 256, ppem);
    if (!raster || raster.width <= 0 || raster.height <= 0) {
      this.lastMakeFail = 'empty';
      return null;
    }
    const n = raster.width * raster.height;
    const stride = raster.rgba ? 4 : 1;
    if (raster.data.length < n * stride) {
      this.lastMakeFail = 'empty';
      return null;
    }
    const rgba = raster.rgba ? raster.data : new Uint8Array(n * 4);
    const debug = this.debug;
    let nonZero = debug ? 0 : -1;
    if (!raster.rgba) {
      // Expand coverage into premultiplied white for the sprite tint.
      for (let i = 0, j = 0; i < n; i++, j += 4) {
        const a = raster.data[i];
        rgba[j] = a; rgba[j + 1] = a; rgba[j + 2] = a; rgba[j + 3] = a;
      }
    }
    if (debug) for (let i = 3; i < n * 4; i += 4) if (rgba[i] > 0) nonZero++;
    const source = new BufferImageSource({
      resource: rgba,
      width: raster.width,
      height: raster.height,
      format: 'rgba8unorm',
      alphaMode: 'premultiplied-alpha',
      scaleMode: 'linear',
      autoGenerateMipmaps: false,
    });
    source.autoGarbageCollect = false;
    try {
      this.renderer.texture.initSource(source);
    } catch (err) {
      source.destroy();
      this.lastMakeFail = 'upload-error';
      this.uploadErrors++;
      if (debug) {
        canvasLog('text:upload-error', {
          text: run.text.slice(0, 24), size: run.size, weight: run.weight, step: Number(scale.toFixed(3)),
          w: raster.width, h: raster.height, err: String(err),
        });
      }
      return null;
    }
    const glErr = debug ? (debugGlError(this.renderer, 'text:make') ?? 0) : 0;
    const texture = new Texture({ source });
    if (texture.destroyed || source.destroyed) {
      if (!texture.destroyed) texture.destroy(true);
      this.lastMakeFail = 'upload-error';
      this.uploadErrors++;
      return null;
    }
    const bytes = n * 4;
    this.bytes += bytes;
    this.masksMade++;
    if (debug) {
      canvasLog('text:make', {
        text: run.text.slice(0, 24), size: run.size, weight: run.weight, step: Number(scale.toFixed(3)),
        w: raster.width, h: raster.height, nonZero, bytes, textBytes: this.bytes, budget: this.budgetBytes,
        cached: this.count() + 1, glErr,
      });
    }
    return {
      texture,
      rgba: Boolean(raster.rgba),
      left: raster.left, top: raster.top, w: raster.width, h: raster.height, scale, bytes,
      minPpem: raster.minPpem ?? 0, maxPpem: raster.maxPpem ?? Infinity,
      touched: performance.now(), frame: this.frame, madeFrame: this.frame, uploadGlErr: glErr, nonZero,
    };
  }

  /** Over budget: drop levels not drawn this frame, least recently used first. */
  endFrame() {
    if (this.bytes <= this.budgetBytes) return;
    const list: [string, Entry][] = [];
    for (const [k, levels] of this.runs) for (const e of levels) if (e.frame !== this.frame) list.push([k, e]);
    list.sort((a, b) => a[1].touched - b[1].touched);
    let dropped = 0;
    for (const [k, e] of list) {
      this.drop(k, e);
      dropped++;
      if (this.bytes <= this.budgetBytes) break;
    }
    if (dropped > 0) {
      this.evictions += dropped;
      if (this.debug) {
        canvasLog('text:evict', { dropped, textBytes: this.bytes, budget: this.budgetBytes, cached: this.count() });
      }
    }
  }

  private drop(key: string, e: Entry) {
    if (!e.texture.destroyed) e.texture.destroy(true);
    this.bytes = Math.max(0, this.bytes - e.bytes);
    const levels = this.runs.get(key);
    levels?.delete(e);
    if (levels && levels.size === 0) this.runs.delete(key);
  }

  /** Font added or context lost: every mask goes. */
  clear() {
    const prev = this.count();
    for (const [k, levels] of [...this.runs]) for (const e of levels) this.drop(k, e);
    this.empty.clear();
    this.bytes = 0;
    if (prev > 0 && this.debug) canvasLog('text:clear', { prev });
  }

  count() { let n = 0; for (const l of this.runs.values()) n += l.size; return n; }

  stats(): TextCacheStats {
    const frameNullTotal =
      this.nullByReason['empty-cached'] +
      this.nullByReason['no-raster-yet'] +
      this.nullByReason['texture-destroyed'] +
      this.nullByReason['upload-error'];
    return {
      masksMade: this.masksMade,
      cached: this.count(),
      emptyCached: this.empty.size,
      bytes: this.bytes,
      budgetBytes: this.budgetBytes,
      evictions: this.evictions,
      uploadErrors: this.uploadErrors,
      destroyedRecoveries: this.destroyedRecoveries,
      frameRunsRequested: this.frameRunsRequested,
      frameNullTotal,
      frameNullByReason: { ...this.nullByReason },
      frameFreshUploadGlErrorCount: this.freshUploadGlErrors.length,
      frameBlankMaskCount: this.blankMasks.length,
    };
  }

  frameNullRuns(): NullTextRun[] { return this.nullRuns.slice(); }
  frameFreshUploadGlErrors(): FreshUploadGlErrorRun[] { return this.freshUploadGlErrors.slice(); }
  frameBlankMasks(): BlankTextMaskRun[] { return this.blankMasks.slice(); }
}

function closest(masks: Set<Entry> | undefined, colors: Set<Entry> | undefined, step: number, ppem: number): Entry | undefined {
  let best: Entry | undefined;
  let bestD = Infinity, bestStrike = Infinity;
  for (const levels of [masks, colors]) {
    if (!levels) continue;
    for (const e of levels) {
      if (e.texture.destroyed) continue;
      // Prefer sharper (larger) levels a little, then the closest strike.
      const d = Math.abs(Math.log2(e.scale / step)) - (e.scale > step ? 0.1 : 0);
      const strike = Math.max(e.minPpem - ppem, ppem - e.maxPpem, 0);
      if (d < bestD || (d === bestD && strike < bestStrike)) {
        bestD = d;
        bestStrike = strike;
        best = e;
      }
    }
  }
  return best;
}
