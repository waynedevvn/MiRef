// Test page for the frame player: loads recorded frames (web/tests/fixtures/frames), generates JPEGs for the
// 500-image frame, and drives pans and zooms the way the core would (one NODE op moving the camera group per frame).
// `rasterText` here is a Canvas 2D stand-in (the mock App returns null and the wasm is W6's); tests only.
import type { TextMask } from '../../src/api';
import { FramePlayer, type PlayerStats } from '../../src/canvas';
import { decodeFrame, Op } from '../../src/canvas/protocol';
import type { AssetSource } from '../../src/canvas/textures';

const params = new URLSearchParams(location.search);
const phone = params.get('phone') === '1' || /iPhone|Android|Mobile/i.test(navigator.userAgent);
const budgetMiB = Number(params.get('budget') ?? 0);

function rasterText(text: string, family: string, size: number, weight: number, italic: boolean, spacing: number, scale: number): TextMask | null {
  const px = size * scale;
  if (!text || px <= 0) return null;
  const font = `${italic ? 'italic ' : ''}${weight} ${px}px ${family ? `"${family}", ` : ''}sans-serif`;
  const probe = document.createElement('canvas').getContext('2d')!;
  probe.font = font;
  (probe as unknown as { letterSpacing: string }).letterSpacing = `${spacing * scale}px`;
  const m = probe.measureText(text);
  const left = Math.floor(-m.actualBoundingBoxLeft) - 1;
  const top = Math.floor(-m.actualBoundingBoxAscent) - 1;
  const width = Math.max(1, Math.ceil(m.actualBoundingBoxRight) - left + 2);
  const height = Math.max(1, Math.ceil(m.actualBoundingBoxDescent) - top + 2);
  const c = document.createElement('canvas');
  c.width = width; c.height = height;
  const ctx = c.getContext('2d', { willReadFrequently: true })!;
  ctx.font = font;
  (ctx as unknown as { letterSpacing: string }).letterSpacing = `${spacing * scale}px`;
  ctx.fillStyle = '#fff';
  ctx.fillText(text, -left, -top);
  const rgba = ctx.getImageData(0, 0, width, height).data;
  const data = new Uint8Array(width * height);
  for (let i = 0; i < data.length; i++) data[i] = rgba[i * 4 + 3];
  return { width, height, left, top, data };
}

// ---- images: a few generated JPEGs, 2 to 4 MP, one Blob each, shared by the 500 asset ids ----
const jpegs: Blob[] = [];
async function makeJpegs(count: number) {
  for (let i = 0; i < count; i++) {
    const w = 1600 + (i % 4) * 400, h = 1200 + (i % 3) * 300;
    const c = document.createElement('canvas');
    c.width = w; c.height = h;
    const ctx = c.getContext('2d')!;
    const g = ctx.createLinearGradient(0, 0, w, h);
    g.addColorStop(0, `hsl(${(i * 47) % 360} 70% 55%)`);
    g.addColorStop(1, `hsl(${(i * 47 + 120) % 360} 60% 35%)`);
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, w, h);
    for (let k = 0; k < 40; k++) {
      ctx.fillStyle = `hsla(${(k * 31 + i * 13) % 360} 80% 60% / 0.6)`;
      ctx.beginPath();
      ctx.arc((k * 397) % w, (k * 211) % h, 40 + (k % 7) * 30, 0, Math.PI * 2);
      ctx.fill();
    }
    jpegs.push(await new Promise<Blob>((r) => c.toBlob((b) => r(b!), 'image/jpeg', 0.85)));
  }
}

/** A two-frame animated GIF (red, then blue), 64 x 64, encoded by hand: LZW with a clear code every 2 pixels. */
function animatedGif(): Blob {
  const w = 64, h = 64;
  const out: number[] = [];
  const u16 = (v: number) => out.push(v & 255, v >> 8);
  out.push(...[...'GIF89a'].map((c) => c.charCodeAt(0)));
  u16(w); u16(h); out.push(0xf1, 0, 0); // global table, 4 colours
  out.push(255, 0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0);
  out.push(0x21, 0xff, 11, ...[...'NETSCAPE2.0'].map((c) => c.charCodeAt(0)), 3, 1, 0, 0, 0); // loop forever
  for (const color of [0, 1]) {
    out.push(0x21, 0xf9, 4, 0, 30, 0, 0, 0); // 0.3 s per frame
    out.push(0x2c); u16(0); u16(0); u16(w); u16(h); out.push(0);
    out.push(2); // LZW minimum code size
    const bytes: number[] = [];
    let acc = 0, bits = 0;
    const code = (c: number) => { acc |= c << bits; bits += 3; while (bits >= 8) { bytes.push(acc & 255); acc >>= 8; bits -= 8; } };
    for (let i = 0; i < w * h; i += 2) { code(4); code(color); code(color); }
    code(5);
    if (bits) bytes.push(acc & 255);
    for (let i = 0; i < bytes.length; i += 255) { const part = bytes.slice(i, i + 255); out.push(part.length, ...part); }
    out.push(0);
  }
  out.push(0x3b);
  return new Blob([new Uint8Array(out)], { type: 'image/gif' });
}
const gif = animatedGif();

const assets: AssetSource = {
  async blob(hash) {
    if (hash === 'gif0') return gif;
    if (!jpegs.length) return undefined;
    const n = parseInt(hash, 16);
    return Number.isFinite(n) ? jpegs[n % jpegs.length] : undefined;
  },
};

// ---- frames ----
let summary: { file: string; name: string }[] = [];
async function frameBytes(name: string): Promise<Uint8Array> {
  if (!summary.length) summary = await (await fetch('/tests/fixtures/frames/summary.json')).json();
  const s = summary.find((x) => x.name === name);
  if (!s) throw new Error(`no fixture ${name}`);
  const bytes = new Uint8Array(await (await fetch(`/tests/fixtures/frames/${s.file}`)).arrayBuffer());
  // The core builds frames for the viewport it is told: put this page's size into the header.
  const v = new DataView(bytes.buffer);
  v.setFloat32(12, innerWidth, true);
  v.setFloat32(16, innerHeight, true);
  return bytes;
}

/** A frame with one NODE op: what the core sends when only the camera moves. */
function cameraFrame(seq: number, base: Uint8Array, id: number, scale: number, tx: number, ty: number): Uint8Array {
  // Header 32 bytes, NODE op 79, END 1.
  const out = new Uint8Array(32 + 79 + 1);
  out.set(base.subarray(0, 32));
  const v = new DataView(out.buffer);
  v.setUint32(8, seq, true);
  let at = 32;
  const u8 = (x: number) => { v.setUint8(at, x); at += 1; };
  const u32 = (x: number) => { v.setUint32(at, x >>> 0, true); at += 4; };
  const f32 = (x: number) => { v.setFloat32(at, x, true); at += 4; };
  const f64 = (x: number) => { v.setFloat64(at, x, true); at += 8; };
  u8(Op.NODE); u32(id); u32(0); u8(0); u8(1); f64(0); u32(0);
  f64(scale); f64(0); f64(0); f64(scale); f64(tx); f64(ty); f32(1); u32(0xffffffff);
  u8(Op.END);
  return out;
}

/** A frame with one playing GIF item (media 1, flag bit 2) at 20,20, 300 x 300. */
function gifFrame(seq: number, base: Uint8Array): Uint8Array {
  const out = new Uint8Array(512);
  out.set(base.subarray(0, 32));
  const v = new DataView(out.buffer);
  v.setUint32(8, seq, true);
  let at = 32;
  const u8 = (x: number) => { v.setUint8(at, x); at += 1; };
  const u32 = (x: number) => { v.setUint32(at, x >>> 0, true); at += 4; };
  const f32 = (x: number) => { v.setFloat32(at, x, true); at += 4; };
  const f64 = (x: number) => { v.setFloat64(at, x, true); at += 8; };
  const str = (t: string) => { const b = new TextEncoder().encode(t); u32(b.length); out.set(b, at); at += b.length; };
  u8(Op.RESET);
  u8(Op.NODE); u32(1); u32(0); u8(2); u8(1); f64(0); u32(0);
  f64(1); f64(0); f64(0); f64(1); f64(20); f64(20); f32(1); u32(0xffffffff);
  u8(Op.IMAGE); u32(1); u8(0); u8(1); str('gif0'); u32(64); u32(64); f32(300); f32(300);
  f32(0); f32(0); f32(1); f32(1); u8(4); f32(0);
  u8(Op.END);
  return out.slice(0, at);
}

let player: FramePlayer | null = null;
let base: Uint8Array | null = null;
let seq = 100;
/** Camera group of the 500-image frame (node 1 in ref-scene's frames). */
const CAMERA = 1;

const nextFrame = () => new Promise<number>((r) => requestAnimationFrame(r));

async function waitIdle(timeout = 120000) { // ends as soon as it is idle; software GL on a small machine takes long
  const t0 = performance.now();
  // Idle means: nothing decoding, queued or waiting for upload, and the drawn image count unchanged, for 5 frames
  // in a row (the queue only fills while a frame is drawn, so one idle poll is not enough).
  let calm = 0, images = -1;
  while (calm < 5 && performance.now() - t0 < timeout) {
    player!.requestRender();
    await nextFrame();
    const s = player!.stats();
    const idle = s.textures.decoding === 0 && s.textures.queued === 0 && s.textures.pendingBytes === 0;
    calm = idle && s.images === images ? calm + 1 : 0;
    images = s.images;
  }
}

const harness = {
  phone,
  async load(names: string[], opts: { images?: number } = {}) {
    if (opts.images && jpegs.length < opts.images) await makeJpegs(opts.images);
    if (!player) {
      player = await FramePlayer.create({
        host: document.getElementById('host')!,
        app: { rasterText },
        assets,
        phone,
        textureBudgetBytes: budgetMiB > 0 ? budgetMiB * 1024 * 1024 : undefined,
      });
    }
    const frames = await Promise.all(names.map(frameBytes));
    base = frames[0];
    player.apply(frames);
    return player.stats();
  },
  stats(): PlayerStats { return player!.stats(); },
  waitIdle,
  /** Settles text (zoom-step raster) and textures, then two frames. */
  async settle() {
    // The zoom-step text raster waits for the scale to rest (player.ts SETTLE_MS) before it redraws: a debounce under
    // test, so this waits past it.
    await new Promise((r) => setTimeout(r, 250));
    await waitIdle();
    player!.requestRender();
    await nextFrame();
    await nextFrame();
  },
  camera(scale: number, tx: number, ty: number) {
    player!.apply([cameraFrame(++seq, base!, CAMERA, scale, tx, ty)]);
  },
  /** Pans for `ms`, one camera frame per animation frame. Returns fps, p95 frame interval and drawn counts. */
  async pan(ms: number, scale: number, from: [number, number], to: [number, number]) {
    const times: number[] = [];
    const t0 = performance.now();
    let now = t0;
    let work = 0;
    while (now - t0 < ms) {
      const k = (now - t0) / ms;
      const w0 = performance.now();
      harness.camera(scale, from[0] + (to[0] - from[0]) * k, from[1] + (to[1] - from[1]) * k);
      work += performance.now() - w0;
      now = await nextFrame();
      times.push(now);
    }
    const gaps = times.slice(1).map((t, i) => t - times[i]).sort((a, b) => a - b);
    const wall = times[times.length - 1] - times[0];
    return {
      fps: ((times.length - 1) * 1000) / wall,
      p95: gaps[Math.floor(gaps.length * 0.95)] ?? 0,
      frames: times.length,
      /** JS time per frame: decode the frame, apply it, cull, draw. */
      workMs: work / Math.max(1, times.length),
      drawn: player!.stats().drawn,
      images: player!.stats().images,
    };
  },
  /** Shows one playing GIF; returns the centre colours seen over `ms`. */
  async playGif(ms = 1500) {
    player!.apply([gifFrame(++seq, base!)]);
    const seen = new Set<string>();
    const t0 = performance.now();
    while (performance.now() - t0 < ms) {
      await nextFrame();
      const gl = (player!.app.renderer as unknown as { gl: WebGL2RenderingContext }).gl;
      player!.app.render();
      const px = new Uint8Array(4);
      const dpr = player!.stats().dpr;
      gl.readPixels(Math.round(170 * dpr), gl.drawingBufferHeight - Math.round(170 * dpr), 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
      seen.add(`${px[0] > 128 ? 'r' : ''}${px[2] > 128 ? 'b' : ''}`);
    }
    return { colours: [...seen], decoder: 'ImageDecoder' in window, media: player!.stats().media };
  },
  /** Frame rate of an empty rAF loop: headless WebKit caps it at 30. */
  async rafCeiling(ms = 1000) {
    const t0 = await nextFrame();
    let n = 0, t = t0;
    while (t - t0 < ms) { t = await nextFrame(); n++; }
    return (n * 1000) / (t - t0);
  },
  /** Loses the WebGL context and gets it back (WEBGL_lose_context). */
  async loseContext() {
    const gl = (player!.app.renderer as unknown as { gl: WebGL2RenderingContext }).gl;
    const ext = gl.getExtension('WEBGL_lose_context');
    if (!ext) return false;
    ext.loseContext();
    await new Promise((r) => setTimeout(r, 100)); // the context stays lost a moment, as a real GPU reset does
    ext.restoreContext();
    const t0 = performance.now();
    while (player!.stats().restores === 0 && performance.now() - t0 < 5000) await nextFrame();
    return player!.stats().restores > 0;
  },
  decodeCount(name: string) {
    return frameBytes(name).then((b) => decodeFrame(b).ops.length);
  },
};

declare global { interface Window { __canvas?: typeof harness } }
window.__canvas = harness;
// Internals, for debugging in the browser console.
Object.defineProperty(window, '__player', { get: () => player });
