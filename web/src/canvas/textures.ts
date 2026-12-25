// Image textures: blob from the BlobStore -> decode in a worker at the LOD side -> upload to WebGL at once -> close
// the bitmap. Byte budget with least-recently-used eviction (spec section 8), a fair share per visible image,
// in-flight decodes dropped when an image leaves the screen, upgrades held back while a gesture runs.
// Ported from the S0 spike (the earlier frame texture cache) and the earlier texture cache,
// mip-store.ts, gpu-upload.ts. S0 rule kept: one Blob per stored asset, reused (fresh Blob copies fill Chromium's
// blob storage and later decodes fail).
import { ImageSource, Texture, type Renderer } from 'pixi.js';
import type { DecodePath, DecodeRequest, DecodeResponse } from './decode.worker';
import { SVG_HEAD_BYTES, isSvgHead, svgBitmap } from './svg';
import { canvasLog, debugGlError, isCanvasDebug } from './debug';
import { desaturateRgba } from './desaturate';

const MiB = 1024 * 1024;

/** Where image bytes come from. W10's BlobStore with the board id fits this (see `blobStoreSource`). */
export interface AssetSource {
  /** The stored original, or undefined while it is not here yet. */
  blob(hash: string): Promise<Blob | undefined>;
  /** A stored WebP level (`mips` store, `hash@side`). */
  mip?(hash: string, side: number): Promise<Blob | Uint8Array | undefined>;
  putMip?(hash: string, side: number, data: Blob): Promise<void>;
  /** What stands in for an original that is not here: the hash of a small copy, and a blur in a few pixels. */
  smallFile?(hash: string): string | undefined;
  smallLook?(hash: string): { width: number; height: number; data: Uint8Array } | null;
}

/** Levels of the stand-ins: below every real level (1 and up), so the picture's own replace them. */
const LOOK_LEVEL = 0.1, SMALL_SIDE = 512;
const smallLevel = (side: number) => 0.2 + side / 1024;
/** Blurs drawn into textures per frame: a board of thousands stays smooth. */
const LOOKS_PER_FRAME = 48;

/** `ref_canvas::assets::lod_side`, the same formula; `App.lodSide` is used instead when given. */
export function lodSide(width: number, height: number, scale: number, previous: number, dpr: number, native: number): number {
  const needed = Math.max(1, Math.max(width, height) * scale * dpr);
  const wanted = Math.max(1, Math.min(native, 2 ** Math.ceil(Math.log2(needed))));
  if (previous > wanted && needed > previous / 2) return Math.max(1, Math.min(native, previous));
  return wanted;
}

export type LodFn = typeof lodSide;

export interface Budgets {
  /** GPU texture bytes (96–192 MiB phone, 256–1024 MiB desktop; 512 MiB when deviceMemory is unavailable). */
  textureBytes: number;
  /** Decoded pixels waiting for upload (48 MiB phone, 128 MiB desktop). */
  pendingBytes: number;
  /** Longest texture side (min(device max, 4096) phone, 8192 desktop). */
  maxSide: number;
}

const readDeviceMemory = (): number | undefined => {
  if (typeof navigator === 'undefined') return undefined;
  const mem = (navigator as { deviceMemory?: number }).deviceMemory;
  return typeof mem === 'number' && Number.isFinite(mem) && mem > 0 ? mem : undefined;
};

const clamp = (n: number, min: number, max: number) => Math.max(min, Math.min(max, n));

export const budgetsFor = (phone: boolean, deviceMax = 16384, deviceMemoryGiB = readDeviceMemory()): Budgets => {
  const mem = typeof deviceMemoryGiB === 'number' && Number.isFinite(deviceMemoryGiB) && deviceMemoryGiB > 0
    ? deviceMemoryGiB
    : undefined;
  const mib = phone
    // Phones keep 96–192 MiB (96 at <=3 GiB / unknown, 128 at 4 GiB, 192 at >=6 GiB).
    ? (mem ? clamp(Math.round(mem * 32), 96, 192) : 96)
    // Desktop follows 1/4 of deviceMemory clamped to [256 MiB, 1 GiB]; 512 MiB when unavailable (Safari/Firefox).
    : (mem ? clamp(Math.round((mem * 1024) / 4), 256, 1024) : 512);
  return {
    textureBytes: mib * MiB,
    pendingBytes: (phone ? 48 : 128) * MiB,
    maxSide: Math.min(deviceMax, phone ? 4096 : 8192),
  };
};

export interface VisibleImage {
  asset: string;
  nearest: boolean;
  gray: boolean;
  /** Size of the whole (uncropped) image in the node's local units. */
  width: number;
  height: number;
  /** Local -> screen scale (CSS pixels). */
  scale: number;
  /** On-screen area in CSS pixels², for priority and fair share. */
  area: number;
  /** From the frame; 16384 when not known yet. */
  nativeW: number;
  nativeH: number;
}

interface Entry { texture: Texture; bytes: number; touched: number; side: number; prefix: string; path: DecodePath; fromMip: boolean }
interface Ready {
  bitmap: ImageBitmap; prefix: string; side: number; nearest: boolean; bytes: number;
  path: DecodePath; fromMip: boolean; blobBytes: number; webpBytes: number; native?: [number, number];
}
/** `small`: decode this small copy instead of the original. */
interface Job { req: VisibleImage; side: number; small?: { file: string; px: number } }

export interface TextureStats {
  gpuBytes: number;
  peakGpuBytes: number;
  budgetBytes: number;
  pendingBytes: number;
  textures: number;
  decoding: number;
  queued: number;
  evictions: number;
  decoded: number;
  failed: number;
  uploadFailed: number;
  missing: number;
}

const UPLOAD_BUDGET_MS = 6;
/** Visible textures are only evicted past this multiple of `budgets.textureBytes`. */
const HARD_LIMIT_FACTOR = 1.5;
/** Mip levels kept in IndexedDB for a fast second open (Studio: 256..1024). */
const MIP_MIN = 64, MIP_MAX = 1024;
const BLOB_HANDLES = 512;

/** `App.decodeImage`: RGBA8 (straight alpha) no larger than `maxSide`, or null. */
export type FallbackDecode = (bytes: Uint8Array, maxSide: number) => { width: number; height: number; data: Uint8Array } | null;

/** Power-of-two ceiling: LOD levels and `hash@side` mip keys stay the same before and after a file's size is known. */
export const pow2Ceil = (n: number) => 2 ** Math.ceil(Math.log2(Math.max(1, n)));

/** Largest power-of-two side whose texture (with mipmaps) fits `bytes` for this aspect (long / short side). */
export function sideForBytes(bytes: number, longOverShort: number, mipmaps: boolean): number {
  const perPixel = 4 * (mipmaps ? 4 / 3 : 1);
  const side = Math.sqrt((Math.max(0, bytes) / perPixel) * Math.max(1, longOverShort));
  return 2 ** Math.floor(Math.log2(Math.max(1, side)));
}

/** Estimated texture bytes (with mipmaps) for a given long `side` and aspect (inverse of `sideForBytes`). */
export function bytesForSide(side: number, longOverShort: number, mipmaps: boolean): number {
  const perPixel = 4 * (mipmaps ? 4 / 3 : 1);
  const short = side / Math.max(1, longOverShort);
  return side * short * perPixel;
}

type Decoder = (req: Omit<DecodeRequest, 'id'>, signal: AbortSignal) => Promise<Omit<DecodeResponse, 'id'>>;

/** One module decode worker (textures here; animated WebP frames in media.ts through `webp-anim.ts`). */
export function newDecodeWorker(): Worker {
  const w = new Worker(new URL('./decode.worker.ts', import.meta.url), { type: 'module' });
  return w;
}

/** Decode workers (module workers; fall back to the main thread where workers cannot start). */
export function workerDecoder(count: number): { decode: Decoder; destroy(): void } {
  const workers: Worker[] = [];
  const jobs = new Map<number, { resolve: (r: Omit<DecodeResponse, 'id'>) => void; reject: (e: Error) => void }>();
  let next = 0, seq = 0, broken = false;
  const start = () => {
    for (let i = 0; i < count; i++) {
      const w = newDecodeWorker();
      w.onmessage = (e: MessageEvent<DecodeResponse>) => {
        const job = jobs.get(e.data.id);
        if (!job) { e.data.bitmap?.close(); return; }
        jobs.delete(e.data.id);
        if (e.data.error) job.reject(new Error(e.data.error));
        else job.resolve(e.data);
      };
      w.onerror = () => { broken = true; };
      workers.push(w);
    }
  };
  const local: Decoder = async (req) => (await import('./decode.worker')).decode({ ...req, id: 0 });
  return {
    decode(req, signal) {
      if (broken || typeof Worker === 'undefined') return local(req, signal);
      if (!workers.length) {
        try { start(); } catch { broken = true; return local(req, signal); }
      }
      const id = ++seq;
      const w = workers[next++ % workers.length];
      return new Promise((resolve, reject) => {
        jobs.set(id, { resolve, reject });
        signal.addEventListener('abort', () => {
          // The worker still finishes; its bitmap is closed when it arrives.
          if (jobs.delete(id)) reject(new Error('aborted'));
        }, { once: true });
        w.postMessage({ id, ...req });
      });
    },
    destroy() {
      for (const w of workers) w.terminate();
      workers.length = 0;
      for (const j of jobs.values()) j.reject(new Error('closed'));
      jobs.clear();
    },
  };
}

export class TextureCache {
  private entries = new Map<string, Entry>();
  private byPrefix = new Map<string, Map<string, Entry>>();
  private levels = new Map<string, number>();
  private wanted = new Set<string>();
  /** Prefixes inside the margin around the viewport: kept longer than truly off-screen ones, not decoded early. */
  private nearWanted = new Set<string>();
  private weights = new Map<string, number>();
  private totalWeight = 1;
  private deferred = new Set<string>();
  private queued = new Map<string, Job>();
  private active = new Map<string, AbortController>();
  private ready = new Map<string, Ready>();
  private blobs = new Map<string, Blob>();
  /** Assets whose blob is not stored yet: not asked again until `blobReady`. */
  private missing = new Set<string>();
  private looksLeft = LOOKS_PER_FRAME;
  /** How often each original arrived: one that comes while a decode is looking for it must not count as missing. */
  private arrivals = new Map<string, number>();
  /** Native sizes learned from file headers. */
  private natives = new Map<string, [number, number]>();
  private generation = 0;
  private dead = false;
  private decoder: { decode: Decoder; destroy(): void };

  gpuBytes = 0;
  peakGpuBytes = 0;
  pendingBytes = 0;
  evictions = 0;
  decoded = 0;
  failed = 0;
  uploadFailed = 0;

  constructor(
    private renderer: Renderer,
    private source: AssetSource,
    private onChange: () => void,
    public budgets: Budgets,
    private dpr: number,
    private lod: LodFn = lodSide,
    decoder?: { decode: Decoder; destroy(): void },
    /** Formats the browser cannot decode (TIFF, QOI): `App.decodeImage` in the core. */
    private fallback?: FallbackDecode,
  ) {
    const cores = typeof navigator !== 'undefined' ? navigator.hardwareConcurrency || 4 : 4;
    this.decoder = decoder ?? workerDecoder(Math.max(2, Math.min(4, cores - 1)));
  }

  /** Until the original is here: its small copy once that arrived, and a blur before. */
  private standIn(req: VisibleImage, prefix: string, best: Entry | undefined) {
    const file = this.source.smallFile?.(req.asset);
    // No larger than it shows, and within this picture's share, so that all of them fit at once.
    const long = Math.max(req.width, req.height), short = Math.max(1e-6, Math.min(req.width, req.height));
    const px = Math.max(32, Math.min(SMALL_SIDE, this.levels.get(prefix) ?? SMALL_SIDE, sideForBytes(this.fairShare(prefix), long / short, !req.nearest)));
    const level = smallLevel(px);
    if (best && best.side >= level) return;
    const small = TextureCache.key(prefix, level), look = TextureCache.key(prefix, LOOK_LEVEL);
    if (file && !this.missing.has(file) && !this.deferred.has(small) && !this.active.has(small) && !this.ready.has(small)) {
      this.queued.set(small, { req, side: level, small: { file, px } });
    }
    if (best || this.active.has(look) || this.ready.has(look) || this.deferred.has(look)) return;
    if (this.looksLeft <= 0) { this.onChange(); return; }
    const pixels = this.source.smallLook?.(req.asset);
    if (!pixels) return;
    this.looksLeft -= 1;
    const ctrl = new AbortController();
    const gen = this.generation;
    this.active.set(look, ctrl);
    const data = new Uint8ClampedArray(pixels.data);
    if (req.gray) desaturateRgba(data);
    void createImageBitmap(new ImageData(data, pixels.width, pixels.height), { premultiplyAlpha: 'premultiply' }).then((bitmap) => {
      if (this.dead || gen !== this.generation || ctrl.signal.aborted) { bitmap.close(); return; }
      const bytes = bitmap.width * bitmap.height * 4;
      this.ready.set(look, { bitmap, prefix, side: LOOK_LEVEL, nearest: req.nearest, bytes, path: 'direct', fromMip: false, blobBytes: 0, webpBytes: 0 });
      this.pendingBytes += bytes;
    }).catch(() => { this.deferred.add(look); }).finally(() => {
      if (this.active.get(look) === ctrl) this.active.delete(look);
      if (!this.dead && gen === this.generation) this.onChange();
    });
  }

  private get maxDecodes() { return Math.max(2, Math.min(4, (typeof navigator !== 'undefined' && navigator.hardwareConcurrency) || 4) - 1); }

  setDpr(dpr: number) { this.dpr = dpr; }
  setRenderer(renderer: Renderer) { this.renderer = renderer; }

  static prefix(asset: string, nearest: boolean, gray: boolean) { return `${asset}:${nearest ? 1 : 0}${gray ? 1 : 0}`; }
  private static key(prefix: string, side: number) { return `${prefix}:${side}`; }
  private static prefixOfKey(key: string) { return key.slice(0, key.lastIndexOf(':')); }

  /** The original arrived: try it again. */
  blobReady(hash: string) {
    this.arrivals.set(hash, (this.arrivals.get(hash) ?? 0) + 1);
    if (this.missing.delete(hash)) this.onChange();
  }

  isMissing(hash: string) { return this.missing.has(hash); }

  /**
   * Largest side this asset can use, on the power-of-two steps: an 800 px file is asked at 1024 (and decoded at
   * 800) both before and after its size is learned, so its key and stored mip (`hash@1024`) do not change.
   */
  private nativeSide(req: VisibleImage) {
    const n = this.natives.get(req.asset);
    const side = n ? pow2Ceil(Math.max(n[0], n[1])) : Math.max(req.nativeW, req.nativeH);
    return Math.max(1, Math.min(this.budgets.maxSide, side));
  }

  private fairShare(prefix: string): number {
    return (this.budgets.textureBytes * 0.9 * (this.weights.get(prefix) ?? 1)) / this.totalWeight;
  }

  private bestSide(prefix: string): number {
    let best = 0;
    const variants = this.byPrefix.get(prefix);
    if (variants) for (const e of variants.values()) if (e.side > best) best = e.side;
    return best;
  }

  beginFrame(visible: VisibleImage[], interactive: boolean, nearVisible: Iterable<string> = []) {
    const prevLevels = this.levels;
    this.looksLeft = LOOKS_PER_FRAME;
    this.wanted.clear();
    this.nearWanted.clear();
    this.weights.clear();
    this.totalWeight = 0;
    const next = new Map<string, number>();
    const shapes = new Map<string, { ratio: number; mipmaps: boolean }>();
    for (const req of visible) {
      const prefix = TextureCache.prefix(req.asset, req.nearest, req.gray);
      const prev = prevLevels.get(prefix) ?? 0;
      const side = this.lod(req.width, req.height, req.scale, prev, this.dpr, this.nativeSide(req));
      if (side > (next.get(prefix) ?? 0)) next.set(prefix, side);
      this.wanted.add(prefix);
      const weight = Math.max(1, req.area);
      if (weight > (this.weights.get(prefix) ?? 0)) this.weights.set(prefix, weight);
      const long = Math.max(req.width, req.height), short = Math.max(1e-6, Math.min(req.width, req.height));
      shapes.set(prefix, { ratio: long / short, mipmaps: !req.nearest });
    }
    for (const p of nearVisible) if (!this.wanted.has(p)) this.nearWanted.add(p);
    for (const w of this.weights.values()) this.totalWeight += w;
    if (this.totalWeight <= 0) this.totalWeight = 1;
    // Fair share before decoding: a level that upload() would refuse is not decoded (nor stored as a mip) at all.
    // Hysteresis keeps the previous/cached level until the share drops clearly below (< 0.5x of current bytes),
    // so panning or small visible-count changes do not trigger re-decodes.
    for (const [prefix, side] of next) {
      const shape = shapes.get(prefix)!;
      const share = this.fairShare(prefix);
      const capBytes = share * 2.5;
      let cap = Math.max(32, sideForBytes(capBytes, shape.ratio, shape.mipmaps));
      if (side > cap) {
        const baseline = Math.max(prevLevels.get(prefix) ?? 0, this.bestSide(prefix));
        if (baseline > cap && capBytes >= bytesForSide(baseline, shape.ratio, shape.mipmaps) * 0.5) {
          cap = baseline;
        }
      }
      if (side > cap) next.set(prefix, cap);
    }
    this.levels = next;
    if (this.deferred.size > 0 && visible.length < this.deferred.size) this.deferred.clear();

    if (this.ready.size === 0) return;
    const order = [...this.ready.entries()].sort((a, b) => (this.weights.get(b[1].prefix) ?? 0) - (this.weights.get(a[1].prefix) ?? 0));
    const t0 = performance.now();
    for (const [key, job] of order) {
      if (!this.wanted.has(job.prefix)) { this.dropReady(key, job); continue; }
      // During a gesture, first pictures go before sharper levels of pictures already drawn.
      if (interactive && job.side >= 1 && this.bestSide(job.prefix) >= 1) continue;
      this.ready.delete(key);
      this.pendingBytes = Math.max(0, this.pendingBytes - job.bytes);
      this.upload(key, job);
      if (interactive || performance.now() - t0 >= UPLOAD_BUDGET_MS) break;
    }
  }

  /** Best texture for this image now (maybe a lower level), and queues the right level. */
  get(req: VisibleImage): Texture | undefined {
    const prefix = TextureCache.prefix(req.asset, req.nearest, req.gray);
    const side = this.levels.get(prefix) ?? 64;
    const key = TextureCache.key(prefix, side);
    this.wanted.add(prefix);
    this.lastReqs.set(prefix, req);
    const now = performance.now();
    const exact = this.entries.get(key);
    if (exact) { exact.touched = now; return exact.texture; }
    let best: Entry | undefined;
    const variants = this.byPrefix.get(prefix);
    if (variants) for (const e of variants.values()) if (!best || e.side > best.side) best = e;
    if (!(best && best.side >= side) && !this.missing.has(req.asset) && !this.deferred.has(key) &&
        !this.active.has(key) && !this.ready.has(key)) {
      this.queued.set(key, { req, side });
    }
    if ((!best || best.side < 1) && this.missing.has(req.asset)) this.standIn(req, prefix, best);
    if (best) { best.touched = now; return best.texture; }
    return undefined;
  }

  endFrame(interactive: boolean) {
    for (const [key, job] of this.queued) {
      if (!this.wanted.has(TextureCache.prefix(job.req.asset, job.req.nearest, job.req.gray))) this.queued.delete(key);
    }
    for (const [key, ctrl] of this.active) if (!this.wanted.has(TextureCache.prefixOfKey(key))) ctrl.abort();
    if (this.queued.size > 0) {
      const order = [...this.queued.entries()].sort((a, b) =>
        (this.weights.get(TextureCache.prefixOfKey(b[0])) ?? 0) - (this.weights.get(TextureCache.prefixOfKey(a[0])) ?? 0));
      for (const [key, job] of order) {
        if (this.active.size >= this.maxDecodes || this.pendingBytes >= this.budgets.pendingBytes) break;
        const prefix = TextureCache.prefixOfKey(key);
        if (interactive && this.bestSide(prefix) >= 1 && this.ready.size >= 2) continue;
        this.queued.delete(key);
        const ctrl = new AbortController();
        const gen = this.generation;
        this.active.set(key, ctrl);
        void this.decode(key, prefix, job, gen, ctrl.signal).finally(() => {
          if (this.active.get(key) === ctrl) this.active.delete(key);
          if (!this.dead && gen === this.generation) this.onChange();
        });
      }
    }
    if (this.ready.size > 0) this.onChange();
  }

  private async blobFor(hash: string): Promise<Blob | undefined> {
    const held = this.blobs.get(hash);
    if (held) {
      this.blobs.delete(hash);
      this.blobs.set(hash, held);
      return held;
    }
    const blob = await this.source.blob(hash);
    if (!blob) return undefined;
    this.blobs.set(hash, blob);
    if (this.blobs.size > BLOB_HANDLES) this.blobs.delete(this.blobs.keys().next().value!);
    return blob;
  }

  private async mipFor(hash: string, side: number): Promise<Blob | undefined> {
    if (!this.source.mip) return undefined;
    try {
      const m = await this.source.mip(hash, side);
      if (!m) return undefined;
      return m instanceof Blob ? m : new Blob([m as Uint8Array<ArrayBuffer>], { type: 'image/webp' });
    } catch { return undefined; }
  }

  private async decode(key: string, prefix: string, job: Job, gen: number, signal: AbortSignal) {
    const { req, side, small } = job;
    const stale = () => this.dead || gen !== this.generation || signal.aborted || !this.wanted.has(prefix);
    let bitmap: ImageBitmap | undefined;
    const file = small?.file ?? req.asset;
    const arrived = this.arrivals.get(file);
    try {
      const usesMips = !small && !req.nearest && side >= MIP_MIN && side <= MIP_MAX;
      let blob = usesMips ? await this.mipFor(req.asset, side) : undefined;
      const fromMip = !!blob;
      if (!blob) blob = await this.blobFor(file);
      if (!blob && usesMips) {
        // Original not here (evicted, or the peer has not answered): a smaller stored level is better than nothing.
        for (let s = side / 2; s >= MIP_MIN && !blob; s /= 2) blob = await this.mipFor(req.asset, s);
      }
      if (stale()) return;
      if (!blob) {
        if (this.arrivals.get(file) === arrived) this.missing.add(file);
        else this.onChange(); // it came after we looked: ask again in the next frame
        return;
      }
      const aspect = req.width / Math.max(1e-6, req.height);
      let out: Omit<DecodeResponse, 'id'>;
      if (!fromMip && typeof document !== 'undefined' && isSvgHead(new Uint8Array(await blob.slice(0, SVG_HEAD_BYTES).arrayBuffer()))) {
        // Workers cannot decode SVG: an inert <img> on this thread rasterizes it (svg.ts).
        out = { ...(await svgBitmap(blob, side, req.gray, req.nearest)), path: 'direct' };
      } else {
        try {
          out = await this.decoder.decode({
            blob, side: small?.px ?? side, aspect, nearest: req.nearest, gray: req.gray,
            encode: usesMips && !fromMip && !!this.source.putMip,
          }, signal);
        } catch (err) {
          // TIFF, QOI: the browser cannot read them; the core can.
          if (fromMip || !this.fallback || signal.aborted) throw err;
          out = await this.decodeInCore(blob, side, req.gray, err);
        }
      }
      bitmap = out.bitmap;
      if (out.native && !fromMip && !small) this.natives.set(req.asset, out.native);
      if (out.webp && this.source.putMip) void this.source.putMip(req.asset, side, out.webp).catch(() => {});
      if (!bitmap) throw new Error('no bitmap');
      if (stale()) { bitmap.close(); return; }
      this.decoded++;
      const bytes = bitmap.width * bitmap.height * 4;
      const old = this.ready.get(key);
      if (old) this.dropReady(key, old);
      // A level never larger than the file: keyed by what was asked, so it is not asked again.
      this.ready.set(key, {
        bitmap, prefix, side, nearest: req.nearest, bytes,
        path: out.path ?? 'direct', fromMip, blobBytes: blob.size, webpBytes: out.webp?.size ?? 0, native: out.native,
      });
      this.pendingBytes += bytes;
    } catch (err) {
      bitmap?.close();
      if (!stale()) {
        if (isCanvasDebug()) {
          canvasLog('img:decode-fail', { asset: req.asset.slice(0, 8), side, err: String(err) });
        }
        if (this.failed++ < 3) console.warn('[canvas] image decode failed', req.asset, String(err));
        this.deferred.add(key);
      }
    }
  }

  private async decodeInCore(blob: Blob, side: number, gray: boolean, err: unknown): Promise<Omit<DecodeResponse, 'id'>> {
    const rgba = this.fallback!(new Uint8Array(await blob.arrayBuffer()), side);
    if (!rgba || rgba.width <= 0 || rgba.height <= 0) throw err;
    const px = new Uint8ClampedArray(rgba.width * rgba.height * 4);
    px.set(rgba.data.subarray(0, px.length));
    if (gray) desaturateRgba(px);
    const bitmap = await createImageBitmap(new ImageData(px, rgba.width, rgba.height), { premultiplyAlpha: 'premultiply' });
    return { bitmap, path: 'core-fallback' };
  }

  private dropReady(key: string, job: Ready) {
    job.bitmap.close();
    this.ready.delete(key);
    this.pendingBytes = Math.max(0, this.pendingBytes - job.bytes);
  }

  private evictToFit(needed: number, keep: string): boolean {
    const budget = this.budgets.textureBytes;
    if (this.gpuBytes + needed <= budget) return true;
    const hardLimit = Math.floor(budget * HARD_LIMIT_FACTOR);
    const pass = (filter: (prefix: string) => boolean, target: number, clearLevels = false) => {
      const list = [...this.entries].filter(([k]) => filter(TextureCache.prefixOfKey(k))).sort((a, b) => a[1].touched - b[1].touched);
      for (const [k, e] of list) {
        this.removeEntry(k, e);
        this.evictions++;
        if (clearLevels && !this.byPrefix.has(e.prefix)) this.levels.delete(e.prefix);
        if (this.gpuBytes + needed <= target) return true;
      }
      return false;
    };
    // 1. Truly off-screen first, down to budget.
    if (pass((p) => !this.wanted.has(p) && !this.nearWanted.has(p) && p !== keep, budget)) return true;
    // 2. Near-visible (viewport margin) next, down to budget.
    if (pass((p) => !this.wanted.has(p) && this.nearWanted.has(p) && p !== keep, budget)) return true;
    // 3. Keep visible textures up to the hard limit; downgrade oversized levels before evicting.
    if (this.gpuBytes + needed <= hardLimit) return true;
    // 3a. Drop higher levels of visible images above their fair share when a smaller cached level remains.
    while (this.gpuBytes + needed > hardLimit) {
      let best: { key: string; entry: Entry; prefix: string; fallbackSide: number; ratio: number } | undefined;
      for (const p of this.wanted) {
        if (p === keep) continue;
        const variants = this.byPrefix.get(p);
        if (!variants || variants.size < 2) continue;
        const share = this.fairShare(p);
        const sorted = [...variants.entries()].sort((a, b) => b[1].side - a[1].side);
        const [topKey, topEntry] = sorted[0];
        if (topEntry.bytes <= share) continue;
        const ratio = share > 0 ? topEntry.bytes / share : Infinity;
        if (!best || ratio > best.ratio || (ratio === best.ratio && topEntry.touched < best.entry.touched)) {
          best = { key: topKey, entry: topEntry, prefix: p, fallbackSide: sorted[1][1].side, ratio };
        }
      }
      if (!best) break;
      this.removeEntry(best.key, best.entry);
      this.evictions++;
      this.deferred.add(best.key);
      if ((this.levels.get(best.prefix) ?? 0) > best.fallbackSide) {
        this.levels.set(best.prefix, Math.max(1, best.fallbackSide));
      }
    }
    if (this.gpuBytes + needed <= hardLimit) return true;
    // 3b. Evict visible images still above their fair share (most oversized first) before healthy ones.
    while (this.gpuBytes + needed > hardLimit) {
      let best: { key: string; entry: Entry; prefix: string; ratio: number } | undefined;
      for (const p of this.wanted) {
        if (p === keep) continue;
        const variants = this.byPrefix.get(p);
        if (!variants) continue;
        const share = this.fairShare(p);
        for (const [k, e] of variants) {
          if (e.bytes <= share) continue;
          const ratio = share > 0 ? e.bytes / share : Infinity;
          if (!best || ratio > best.ratio || (ratio === best.ratio && e.touched < best.entry.touched)) {
            best = { key: k, entry: e, prefix: p, ratio };
          }
        }
      }
      if (!best) break;
      this.removeEntry(best.key, best.entry);
      this.evictions++;
      if (!this.byPrefix.has(best.prefix)) this.levels.delete(best.prefix);
    }
    if (this.gpuBytes + needed <= hardLimit) return true;
    // 3c. Last resort: evict remaining visible textures by LRU.
    if (pass((p) => p !== keep, hardLimit, true)) return true;
    return this.gpuBytes + needed <= hardLimit;
  }

  private upload(key: string, job: Ready) {
    const { bitmap, prefix, side, nearest, path, fromMip, blobBytes, webpBytes, native } = job;
    // The picture itself, or a better stand-in, came first.
    if (side < 1 && this.bestSide(prefix) > side) { bitmap.close(); return; }
    const bw = bitmap.width, bh = bitmap.height;
    if (bw <= 0 || bh <= 0) {
      bitmap.close();
      this.deferred.add(key);
      if (isCanvasDebug()) canvasLog('img:upload-skip-size', { key, side, bw, bh, maxSide: this.budgets.maxSide, path, fromMip });
      return;
    }
    if ((bw > this.budgets.maxSide || bh > this.budgets.maxSide) && isCanvasDebug()) {
      canvasLog('img:upload-oversize', { key, side, bw, bh, maxSide: this.budgets.maxSide, path, fromMip });
    }
    const mipmaps = !nearest;
    const bytes = Math.ceil(bw * bh * 4 * (mipmaps ? 4 / 3 : 1));
    const replaced = [...(this.byPrefix.get(prefix) ?? [])].filter(([k]) => k !== key);
    const reclaim = replaced.reduce((sum, [, e]) => sum + e.bytes, 0);
    // Fair share, so one image close up cannot starve the rest of the view.
    // Allow up to 2x cap (share * 5) so levels kept by hysteresis in beginFrame are not discarded after decoding.
    const share = this.fairShare(prefix);
    if (bytes > share * 5 && side > 32) {
      bitmap.close();
      this.deferred.add(key);
      const down = Math.max(16, 2 ** Math.floor(Math.log2(Math.max(16, side * Math.sqrt(share / bytes)))));
      const downKey = TextureCache.key(prefix, down);
      const req = this.lastReq(prefix);
      if (req && !this.entries.has(downKey) && !this.deferred.has(downKey)) this.queued.set(downKey, { req, side: down });
      if (isCanvasDebug()) {
        canvasLog('img:fair-share-downscale', { key, side, down, bytes, share: Math.round(share) });
      }
      return;
    }
    if (!this.evictToFit(Math.max(0, bytes - reclaim), prefix)) {
      bitmap.close();
      this.deferred.add(key);
      if (isCanvasDebug()) {
        canvasLog('img:evict-failed', { key, side, bytes, gpuBytes: this.gpuBytes, budget: this.budgets.textureBytes });
      }
      return;
    }
    const source = new ImageSource({
      resource: bitmap,
      // Decoded with premultiplied alpha (gpu-upload.ts: the WebGL renderer must be told so; WebGPU would differ).
      alphaMode: this.renderer.name === 'webgpu' ? 'premultiply-alpha-on-upload' : 'premultiplied-alpha',
      autoGenerateMipmaps: mipmaps,
      scaleMode: nearest ? 'nearest' : 'linear',
      mipmapFilter: nearest ? 'nearest' : 'linear',
    });
    // Uploaded now and the bitmap freed: Pixi must never unload it, it could not upload it again.
    source.autoGarbageCollect = false;
    try {
      this.renderer.texture.initSource(source);
    } catch (err) {
      source.destroy();
      bitmap.close();
      this.deferred.add(key);
      this.uploadFailed++;
      this.failed++;
      if (isCanvasDebug()) {
        canvasLog('img:upload-error', {
          asset: prefix.slice(0, 8), side, bw, bh, path, fromMip, err: String(err),
        });
      }
      return;
    }
    // Replace old levels only after the new upload succeeded, so a failed upload never leaves a blank image.
    for (const [k, e] of replaced) this.removeEntry(k, e);
    const glErr = debugGlError(this.renderer, 'img:upload');
    const texture = new Texture({ source });
    bitmap.close();
    const entry: Entry = { texture, bytes, touched: performance.now(), side, prefix, path, fromMip };
    this.entries.set(key, entry);
    let map = this.byPrefix.get(prefix);
    if (!map) this.byPrefix.set(prefix, (map = new Map()));
    map.set(key, entry);
    this.gpuBytes += bytes;
    if (this.gpuBytes > this.peakGpuBytes) this.peakGpuBytes = this.gpuBytes;
    if (isCanvasDebug()) {
      canvasLog('img:upload', {
        asset: prefix.slice(0, 8), side, bw, bh, native, path, fromMip, blobBytes, webpBytes,
        bytes, gpuBytes: this.gpuBytes, budget: this.budgets.textureBytes, glErr,
      });
    }
  }

  private lastReqs = new Map<string, VisibleImage>();
  private lastReq(prefix: string) { return this.lastReqs.get(prefix); }

  private removeEntry(key: string, e: Entry) {
    e.texture.destroy(true);
    this.entries.delete(key);
    const map = this.byPrefix.get(e.prefix);
    map?.delete(key);
    if (map && map.size === 0) this.byPrefix.delete(e.prefix);
    this.gpuBytes = Math.max(0, this.gpuBytes - e.bytes);
  }

  /** True when this texture was destroyed by eviction (sprites must let go of it). */
  static dead(t: Texture | undefined) { return !t || t.destroyed; }

  idle() { return this.active.size === 0 && this.queued.size === 0 && this.ready.size === 0; }

  stats(): TextureStats {
    return {
      gpuBytes: this.gpuBytes,
      peakGpuBytes: this.peakGpuBytes,
      budgetBytes: this.budgets.textureBytes,
      pendingBytes: this.pendingBytes,
      textures: this.entries.size,
      decoding: this.active.size,
      queued: this.queued.size,
      evictions: this.evictions,
      decoded: this.decoded,
      failed: this.failed,
      uploadFailed: this.uploadFailed,
      missing: this.missing.size,
    };
  }

  resetPeak() { this.peakGpuBytes = this.gpuBytes; }

  /** Snapshot of cached GPU image textures for on-device diagnostics. */
  inspect() {
    return [...this.entries.entries()].map(([key, e]) => ({
      key: `${e.prefix.slice(0, 8)}:${e.side}`,
      fullKey: key,
      side: e.side,
      w: e.texture.source?.width ?? 0,
      h: e.texture.source?.height ?? 0,
      bytes: e.bytes,
      path: e.path,
      fromMip: e.fromMip,
      destroyed: e.texture.destroyed,
    }));
  }

  /** Drops every texture and job (RESET, or a lost WebGL context: the GPU copies are gone). */
  clear() {
    this.generation++;
    for (const c of this.active.values()) c.abort();
    this.active.clear();
    this.queued.clear();
    for (const [k, j] of [...this.ready]) this.dropReady(k, j);
    this.levels.clear();
    this.wanted.clear();
    this.nearWanted.clear();
    this.deferred.clear();
    this.lastReqs.clear();
    for (const [k, e] of [...this.entries]) this.removeEntry(k, e);
    this.gpuBytes = 0;
    this.pendingBytes = 0;
  }

  destroy() {
    this.dead = true;
    this.clear();
    this.blobs.clear();
    this.decoder.destroy();
  }
}

/** `AssetSource` over W10's BlobStore for one board. */
export function blobStoreSource(
  store: {
    read(board: string, hash: string): Promise<Blob | undefined>;
    /** By content hash alone, for before the core has named the board (a cached open with no peer online). */
    readAny?(hash: string): Promise<Blob | undefined>;
    getMip?(hash: string, side: number): Promise<Blob | Uint8Array | undefined>;
    putMip?(hash: string, side: number, data: Blob | Uint8Array): Promise<void>;
  },
  board: () => string | null,
): AssetSource {
  return {
    blob: async (hash) => { const b = board(); return b ? store.read(b, hash) : store.readAny?.(hash); },
    mip: store.getMip ? (hash, side) => store.getMip!(hash, side) : undefined,
    putMip: store.putMip ? (hash, side, data) => store.putMip!(hash, side, data) : undefined,
  };
}
