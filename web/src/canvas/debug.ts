// Opt-in canvas diagnostics (`?debug=canvas` or `window.__mirefDebugCanvas = true`).
// Caches the `location.search` check once so normal runs stay zero-cost (no regex, no GPU stalls, no console output).
import type { Renderer } from 'pixi.js';

export interface DebugEvent {
  t: number;
  tag: string;
  data: Record<string, unknown>;
}

export type TextNullReason =
  | 'empty-cached'
  | 'no-raster-yet'
  | 'texture-destroyed'
  | 'upload-error';

export interface NullTextRun {
  key: string;
  text: string;
  step: number;
  reason: TextNullReason;
  nodeId?: number;
  runIndex?: number;
}

export interface FreshUploadGlErrorRun {
  key: string;
  text: string;
  step: number;
  glErr: number;
  glErrName: string;
  w: number;
  h: number;
  nonZero: number;
  nodeId?: number;
  runIndex?: number;
}

export interface BlankTextMaskRun {
  key: string;
  text: string;
  step: number;
  w: number;
  h: number;
  nodeId?: number;
  runIndex?: number;
}

export interface GlErrorSample {
  code: number;
  name: string;
  tag: string;
  t: number;
}

export interface CanvasDiagCounters {
  frames: number;
  errors: number;
  lastError: string | null;
  textMode: 'field' | 'raster';
  glyphCount: number;
  glyphPages: number;
  glyphPlain: number;
  glyphEvicted: number;
  glyphBytes: number;
  glyphPending: boolean;
  textMasksMade: number;
  textCached: number;
  textEmptyCached: number;
  textRunsRequested: number;
  textRunsDrawn: number;
  textNullRuns: number;
  textNullByReason: Record<TextNullReason, number>;
  textFreshUploadGlErrors: number;
  textBlankMasks: number;
  textDestroyedRecoveries: number;
  glErrors: number;
  lastGlError: GlErrorSample | null;
  textureUploadsFailed: number;
  textUploadErrors: number;
  imageUploadErrors: number;
  imageDecodeFailed: number;
  evictionsText: number;
  evictionsImage: number;
  contextLost: boolean;
  contextLostCount: number;
  contextRestoredCount: number;
  zoom: number;
  zoomPct: number;
  renderer: string;
  maxTextureSize: number;
  maxTextureUnits: number | null;
  maxBatchableTextures: number | null;
  textBytes: number;
  textBudget: number;
  imageBytes: number;
  imageBudget: number;
  gpuBytes: number;
  totalBudget: number;
  dpr: number;
  devicePixelRatio: number;
  phone: boolean;
  ua: string;
}

export interface CanvasDiagReport {
  timestamp: string;
  counters: CanvasDiagCounters;
  missingRuns: NullTextRun[];
  freshUploadGlErrors: FreshUploadGlErrorRun[];
  blankMasks: BlankTextMaskRun[];
  textNodes: unknown[];
  images: unknown[];
  stats: unknown;
  gl: {
    maxTextureSize: number;
    maxTextureUnits: number;
    maxBatchableTextures: number | null;
    error: number | null;
  } | null;
  textCached: number;
  events: DebugEvent[];
}

const QUERY_RE = /(?:^|[?&])debug=canvas(?:&|$)/;
const MAX_EVENTS = 120;
const events: DebugEvent[] = [];

let cachedQueryFlag: boolean | null = null;
let glErrorCount = 0;
let lastGlError: GlErrorSample | null = null;

/** Checks `?debug=canvas` once and caches the result; `window.__mirefDebugCanvas = true` overrides for tests. */
export function isCanvasDebug(search?: string): boolean {
  if ((globalThis as { __mirefDebugCanvas?: unknown }).__mirefDebugCanvas === true) return true;
  if (search !== undefined) return QUERY_RE.test(search);
  if (cachedQueryFlag === null) {
    cachedQueryFlag = typeof location !== 'undefined' ? QUERY_RE.test(location.search) : false;
  }
  return cachedQueryFlag;
}

/** Resets the cached `location.search` check (for tests). */
export function resetCanvasDebugCache(): void {
  cachedQueryFlag = null;
}

export function glErrorName(code: number): string {
  switch (code) {
    case 0: return 'NO_ERROR';
    case 0x0500: return 'INVALID_ENUM';
    case 0x0501: return 'INVALID_VALUE';
    case 0x0502: return 'INVALID_OPERATION';
    case 0x0505: return 'OUT_OF_MEMORY';
    case 0x0506: return 'INVALID_FRAMEBUFFER_OPERATION';
    case 0x9242: return 'CONTEXT_LOST_WEBGL';
    default: return `0x${code.toString(16)}`;
  }
}

export function canvasLog(tag: string, data: Record<string, unknown>): void {
  if (!isCanvasDebug()) return;
  const ev: DebugEvent = { t: Math.round(performance.now()), tag, data };
  events.push(ev);
  if (events.length > MAX_EVENTS) events.shift();
  console.info('[canvas:debug]', tag, data);
}

export function recentDebugEvents(): DebugEvent[] {
  return events.slice();
}

export function glErrorStats(): { count: number; last: GlErrorSample | null } {
  return { count: glErrorCount, last: lastGlError ? { ...lastGlError } : null };
}

export function clearDebugEvents(): void {
  events.length = 0;
  glErrorCount = 0;
  lastGlError = null;
}

/** Reads `gl.getError()` only when diagnostics are active (never stalls the GPU in normal runs). */
export function debugGlError(renderer: Renderer, tag = 'gl'): number | null {
  if (!isCanvasDebug()) return null;
  const gl = (renderer as unknown as { gl?: WebGL2RenderingContext }).gl;
  if (!gl) return null;
  const err = gl.getError();
  if (err !== 0) {
    glErrorCount++;
    lastGlError = { code: err, name: glErrorName(err), tag, t: Math.round(performance.now()) };
    canvasLog('gl:error', { tag, code: err, name: lastGlError.name });
  }
  return err;
}
