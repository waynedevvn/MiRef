// Animated WebP and GIF frames where WebCodecs `ImageDecoder` is missing (Safari): each frame is rewrapped as a
// still file the browser already decodes (`createImageBitmap`), then composed on a canvas with the frame's offset,
// blend and dispose flags (WebP container spec, GIF89a). No decoder library: the bitstreams are copied, never parsed.
// Runs in the decode worker (`decode.worker.ts`, `anim` requests); main thread only where workers cannot start.

export interface AnimFrame {
  x: number; y: number; w: number; h: number;
  /** Microseconds (VideoFrame units); 0–10 ms frames play at 100 ms like browsers do. */
  duration: number;
  /** Alpha-blend onto the canvas (else the frame rectangle is replaced). */
  blend: boolean;
  /** Clear the frame rectangle before the next frame. */
  dispose: boolean;
  /** Put back what the frame covered before the next one (GIF disposal 3). */
  restore?: boolean;
  still: Blob;
}

export interface AnimInfo { width: number; height: number; frames: AnimFrame[] }

const MAX_SIDE = 16384;
/** Largest canvas Safari allocates (16 MP); a bigger animation falls back to its first frame. */
const MAX_PIXELS = 16_777_216;
const MAX_FRAMES = 10000;

const ascii = (b: Uint8Array, p: number) => String.fromCharCode(b[p], b[p + 1], b[p + 2], b[p + 3]);
const u24 = (b: Uint8Array, p: number) => b[p] | (b[p + 1] << 8) | (b[p + 2] << 16);
const u32 = (b: Uint8Array, p: number) => (u24(b, p) | (b[p + 3] << 24)) >>> 0;

function le(n: number, bytes: number): number[] {
  const out: number[] = [];
  for (let i = 0; i < bytes; i++) out.push((n >>> (8 * i)) & 0xff);
  return out;
}
const tag = (s: string) => [...s].map((c) => c.charCodeAt(0));

/** A standalone still WebP for one frame: the image chunk alone, or VP8X + ALPH + VP8 when alpha is separate. */
function still(w: number, h: number, alph: Uint8Array<ArrayBuffer> | null, image: Uint8Array<ArrayBuffer>): Blob {
  const parts: BlobPart[] = [];
  let size = 4 + image.length;
  if (alph) {
    const vp8x = new Uint8Array([...tag('VP8X'), ...le(10, 4), 0x10, 0, 0, 0, ...le(w - 1, 3), ...le(h - 1, 3)]);
    parts.push(vp8x, alph);
    size += vp8x.length + alph.length;
  }
  parts.push(image);
  const head = new Uint8Array([...tag('RIFF'), ...le(size, 4), ...tag('WEBP')]);
  return new Blob([head, ...parts], { type: 'image/webp' });
}

/** Frames of an animated WebP (`VP8X` with the animation flag), or null for a still or a broken header. */
export function parseAnimatedWebP(b: Uint8Array<ArrayBuffer>): AnimInfo | null {
  if (b.length < 30 || ascii(b, 0) !== 'RIFF' || ascii(b, 8) !== 'WEBP' || ascii(b, 12) !== 'VP8X') return null;
  if (!(b[20] & 0x02)) return null;
  const width = u24(b, 24) + 1, height = u24(b, 27) + 1;
  if (width > MAX_SIDE || height > MAX_SIDE || width * height > MAX_PIXELS) return null;
  const end = Math.min(b.length, 8 + u32(b, 4));
  const frames: AnimFrame[] = [];
  for (let p = 12; p + 8 <= end && frames.length < MAX_FRAMES;) {
    const id = ascii(b, p), size = u32(b, p + 4), data = p + 8;
    if (data + size > end) break;
    if (id === 'ANMF' && size >= 16) {
      const f = { x: u24(b, data) * 2, y: u24(b, data + 3) * 2, w: u24(b, data + 6) + 1, h: u24(b, data + 9) + 1 };
      const ms = u24(b, data + 12), flags = b[data + 15];
      let alph: Uint8Array<ArrayBuffer> | null = null, image: Uint8Array<ArrayBuffer> | null = null;
      for (let q = data + 16; q + 8 <= data + size;) {
        const sid = ascii(b, q), ssize = u32(b, q + 4), next = q + 8 + ssize + (ssize & 1);
        if (q + 8 + ssize > data + size) break;
        const raw = b.subarray(q, Math.min(next, data + size));
        if (sid === 'ALPH') alph = raw;
        else if (sid === 'VP8 ' || sid === 'VP8L') { image = raw; break; }
        q = next;
      }
      if (image && f.x + f.w <= width && f.y + f.h <= height) {
        frames.push({
          ...f,
          duration: (ms <= 10 ? 100 : ms) * 1000,
          blend: !(flags & 0x02),
          dispose: !!(flags & 0x01),
          still: still(f.w, f.h, image && ascii(image, 0) === 'VP8 ' ? alph : null, image),
        });
      }
    }
    p = data + size + (size & 1);
  }
  return frames.length ? { width, height, frames } : null;
}

/** Frames of an animated GIF, or null for a still or a broken header. A cut file gives the whole frames it has. */
export function parseAnimatedGif(b: Uint8Array<ArrayBuffer>): AnimInfo | null {
  if (b.length < 13 || ascii(b, 0) !== 'GIF8') return null;
  const u16 = (p: number) => b[p] | (b[p + 1] << 8);
  const table = (flags: number) => (flags & 0x80 ? 3 << ((flags & 7) + 1) : 0);
  const width = u16(6), height = u16(8);
  if (!width || !height || width > MAX_SIDE || height > MAX_SIDE || width * height > MAX_PIXELS) return null;
  const shared = b.subarray(13, 13 + table(b[10]));
  /** End of a run of data blocks starting at `p`, or -1 when the file stops inside it. */
  const blocksEnd = (p: number) => {
    while (p < b.length && b[p]) p += b[p] + 1;
    return p < b.length ? p + 1 : -1;
  };
  const frames: AnimFrame[] = [];
  let control: Uint8Array<ArrayBuffer> | null = null;
  for (let p = 13 + shared.length; p < b.length && frames.length < MAX_FRAMES;) {
    if (b[p] === 0x21) {
      const end = blocksEnd(p + 2);
      if (end < 0) break;
      if (b[p + 1] === 0xf9 && b[p + 2] === 4) control = b.subarray(p, end);
      p = end;
    } else if (b[p] === 0x2c && p + 10 < b.length) {
      const f = { x: u16(p + 1), y: u16(p + 3), w: u16(p + 5), h: u16(p + 7) };
      const flags = b[p + 9], own = table(flags);
      const end = blocksEnd(p + 10 + own + 1);
      if (end < 0) break;
      if (f.w && f.h) {
        // The frame alone, on a screen of its own size; a frame without colours of its own takes the shared ones.
        const screen = new Uint8Array([...tag('GIF89a'), ...le(f.w, 2), ...le(f.h, 2), b[10], 0, 0]);
        const place = new Uint8Array([0x2c, 0, 0, 0, 0, ...le(f.w, 2), ...le(f.h, 2), flags]);
        const cs = control ? control[4] | (control[5] << 8) : 0; // hundredths of a second
        const disposal = control ? (control[3] >> 2) & 7 : 0;
        frames.push({
          ...f,
          duration: (cs <= 1 ? 10 : cs) * 10_000,
          blend: true,
          dispose: disposal === 2,
          restore: disposal === 3,
          still: new Blob([screen, shared, ...(control ? [control] : []), place, b.subarray(p + 10, end), new Uint8Array([0x3b])], { type: 'image/gif' }),
        });
      }
      control = null;
      p = end;
    } else break;
  }
  return frames.length > 1 ? { width, height, frames } : null;
}

type Ctx2D = OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D;

/** Composes frames in order; asking for an earlier frame starts again from frame 0. */
export class WebPComposer {
  private ctx: Ctx2D;
  private canvas: OffscreenCanvas | HTMLCanvasElement;
  private next = 0;
  private prev: AnimFrame | null = null;
  private covered: ImageData | null = null;

  constructor(readonly info: AnimInfo) {
    if (typeof OffscreenCanvas !== 'undefined') this.canvas = new OffscreenCanvas(info.width, info.height);
    else {
      const c = document.createElement('canvas');
      c.width = info.width; c.height = info.height;
      this.canvas = c;
    }
    this.ctx = this.canvas.getContext('2d') as Ctx2D;
  }

  async frame(index: number): Promise<ImageBitmap> {
    const i = Math.max(0, Math.min(this.info.frames.length - 1, index));
    if (i < this.next) {
      this.ctx.clearRect(0, 0, this.info.width, this.info.height);
      this.next = 0; this.prev = null; this.covered = null;
    }
    while (this.next <= i) await this.draw(this.info.frames[this.next++]);
    return createImageBitmap(this.canvas, { premultiplyAlpha: 'premultiply' });
  }

  /** Frees the canvas backing store now (browsers keep it until GC otherwise). */
  close() {
    this.canvas.width = this.canvas.height = 0;
  }

  private async draw(f: AnimFrame) {
    const p = this.prev;
    if (p?.dispose) this.ctx.clearRect(p.x, p.y, p.w, p.h);
    else if (p?.restore && this.covered) this.ctx.putImageData(this.covered, p.x, p.y);
    this.covered = f.restore ? this.ctx.getImageData(f.x, f.y, f.w, f.h) : null;
    const bmp = await createImageBitmap(f.still);
    if (!f.blend) this.ctx.clearRect(f.x, f.y, f.w, f.h);
    this.ctx.drawImage(bmp, f.x, f.y);
    bmp.close();
    this.prev = f;
  }
}

/** Milliseconds each frame of an animated GIF or WebP stays, as written in the file. */
export function animDelays(b: Uint8Array): number[] {
  const out: number[] = [];
  if (b.length < 16) return out;
  if (ascii(b, 0) === 'RIFF') {
    for (let p = 12; p + 8 <= b.length;) {
      const size = u32(b, p + 4);
      if (ascii(b, p) === 'ANMF' && p + 24 <= b.length) out.push(u24(b, p + 20));
      p += 8 + size + (size & 1);
    }
    return out;
  }
  if (ascii(b, 0) !== 'GIF8') return out;
  const table = (flags: number) => (flags & 0x80 ? 3 << ((flags & 7) + 1) : 0);
  let ms = 0;
  for (let p = 13 + table(b[10]); p < b.length;) {
    if (b[p] === 0x21) {
      if (b[p + 1] === 0xf9) ms = (b[p + 4] | (b[p + 5] << 8)) * 10;
      p += 2;
    } else if (b[p] === 0x2c) {
      out.push(ms);
      ms = 0;
      p += 11 + table(b[p + 9]);
    } else break;
    while (p < b.length && b[p]) p += b[p] + 1;
    p++;
  }
  return out;
}

/**
 * GIF counts in hundredths of a second, so a 30 fps file says 30, 30, 40 ms (60 fps: 10, 20, 20). Those are one rate,
 * rounded: every frame gets the average and the loop keeps its length. Null when the file means its delays.
 */
export function steadyDelay(ms: number[]): number | null {
  let min = Infinity, max = 0, sum = 0;
  for (const d of ms) { min = Math.min(min, d); max = Math.max(max, d); sum += d; }
  return ms.length < 2 || min === max || max - min > 10 || max <= 10 ? null : sum / ms.length;
}

/** Requests the decode worker answers for animated WebP (alongside `DecodeRequest`). */
export type AnimRequest =
  | { id: number; anim: 'open'; blob: Blob }
  | { id: number; anim: 'frame'; key: number; index: number }
  | { id: number; anim: 'close'; key: number };

export interface AnimResponse {
  id: number;
  frames?: number; width?: number; height?: number;
  bitmap?: ImageBitmap; duration?: number;
  error?: string;
}

/** Worker side: one composer per open animation, keyed by the id of its `open` request. */
export function animHandler() {
  const open = new Map<number, WebPComposer>();
  return async (req: AnimRequest): Promise<AnimResponse> => {
    if (req.anim === 'open') {
      const bytes = new Uint8Array(await req.blob.arrayBuffer());
      const info = parseAnimatedWebP(bytes) ?? parseAnimatedGif(bytes);
      if (!info) return { id: req.id, error: 'not an animation' };
      open.set(req.id, new WebPComposer(info));
      return { id: req.id, frames: info.frames.length, width: info.width, height: info.height };
    }
    const c = open.get(req.key);
    if (req.anim === 'close' || !c) { c?.close(); open.delete(req.key); return { id: req.id }; }
    const i = Math.max(0, Math.min(c.info.frames.length - 1, req.index));
    return { id: req.id, bitmap: await c.frame(i), duration: c.info.frames[i].duration };
  };
}

/** A decoded frame shaped like the parts of `VideoFrame` the GIF player reads, plus what to draw. */
export interface FrameLike { displayWidth: number; displayHeight: number; duration: number | null; close(): void; source?: CanvasImageSource }

/** The `ImageDecoder` subset the GIF player uses. */
export interface ImageDecoderLike {
  tracks: { ready: Promise<void>; selectedTrack?: { frameCount: number } };
  decode(o: { frameIndex: number }): Promise<{ image: FrameLike }>;
  close(): void;
}

let shared: { worker: Worker; seq: number; jobs: Map<number, (r: AnimResponse) => void> } | null = null;

function animWorker(spawn: () => Worker) {
  if (shared) return shared;
  const worker = spawn();
  const s = { worker, seq: 0, jobs: new Map<number, (r: AnimResponse) => void>() };
  worker.onmessage = (e: MessageEvent<AnimResponse>) => {
    const done = s.jobs.get(e.data.id);
    if (done) { s.jobs.delete(e.data.id); done(e.data); } else e.data.bitmap?.close();
  };
  worker.onerror = () => {
    for (const done of s.jobs.values()) done({ id: -1, error: 'worker failed' });
    s.jobs.clear();
    if (shared === s) shared = null;
  };
  return (shared = s);
}

/** Animated WebP or GIF frames through a shared decode worker from `spawn` (or this thread where workers cannot start). */
export function webpFrames(blob: Blob, spawn: () => Worker): ImageDecoderLike {
  let ask: (r: { anim: 'open'; blob: Blob } | { anim: 'frame'; key: number; index: number } | { anim: 'close'; key: number }) => Promise<AnimResponse>;
  try {
    if (typeof Worker === 'undefined') throw new Error('no workers');
    const s = animWorker(spawn);
    // After the worker failed (or was replaced) its composers are gone: answer at once, never post to it.
    ask = (r) => shared !== s ? Promise.resolve({ id: -1, error: 'worker failed' }) : new Promise((resolve) => {
      const id = ++s.seq;
      s.jobs.set(id, resolve);
      s.worker.postMessage({ ...r, id });
    });
  } catch {
    const local = animHandler();
    let seq = 0;
    ask = (r) => local({ ...r, id: ++seq } as AnimRequest);
  }
  let key = -1, count = 1, closed = false;
  const track = { frameCount: 1 };
  const ready = ask({ anim: 'open', blob }).then((r) => {
    if (r.error || !r.frames) throw new Error(r.error ?? 'no frames');
    key = r.id; count = r.frames; track.frameCount = count;
  });
  return {
    tracks: { ready, selectedTrack: track },
    async decode({ frameIndex }) {
      await ready;
      const r = await ask({ anim: 'frame', key, index: frameIndex % count });
      if (!r.bitmap) throw new Error(r.error ?? 'no frame');
      const bitmap = r.bitmap;
      return {
        image: {
          displayWidth: bitmap.width, displayHeight: bitmap.height, duration: r.duration ?? 100_000,
          close: () => bitmap.close(), source: bitmap,
        },
      };
    },
    close() {
      if (closed) return;
      closed = true;
      void ready.then(() => ask({ anim: 'close', key }), () => {});
    },
  };
}

/** The real MIME of an animation from its first bytes (the stored type may be missing or generic). */
export function animType(head: Uint8Array, fallback: string): string {
  if (head.length >= 4 && ascii(head, 0) === 'GIF8') return 'image/gif';
  if (head.length >= 12 && ascii(head, 0) === 'RIFF' && ascii(head, 8) === 'WEBP') return 'image/webp';
  return fallback.startsWith('image/') ? fallback : 'image/gif';
}
