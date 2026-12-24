// MediaPool rules that do not need a GPU: players that started before their blob, poster sizes, controls.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Renderer } from 'pixi.js';
import { Refresh } from '../../src/canvas/beat';
import { MediaPool, frameDelay, mediaLimits, nextDue, posterSize, type MediaCandidate } from '../../src/canvas/media';
import { animDelays, steadyDelay, animType, parseAnimatedGif, parseAnimatedWebP } from '../../src/canvas/webp-anim';
import { isSvgHead, svgSize, withSize } from '../../src/canvas/svg';

class FakeVideo {
  muted = false; loop = false; playsInline = false; preload = ''; src = ''; paused = true;
  currentTime = 0; duration = 10; volume = 1; playbackRate = 1;
  setAttribute() {} removeAttribute() { this.src = ''; } load() {} addEventListener() {}
  play() { this.paused = false; return Promise.reject(new Error('no media in node')); }
  pause() { this.paused = true; }
}

const flush = () => new Promise((r) => setTimeout(r, 0));
const cand = (asset: string): MediaCandidate => ({ asset, kind: 'video', side: 300, want: 600, area: 90000, playing: true });

describe('MediaPool', () => {
  const g = globalThis as { document?: unknown };
  let saved: unknown;
  beforeEach(() => { saved = g.document; g.document = { createElement: () => new FakeVideo() }; });
  afterEach(() => { g.document = saved; });

  it('a video asked for before its blob is here is retried once the blob comes', async () => {
    let have = false;
    let asked = 0;
    const source = { blob: async () => { asked++; return have ? new Blob([new Uint8Array(4)]) : undefined; } };
    const pool = new MediaPool({} as Renderer, source, () => {}, { ...mediaLimits(true), posters: 0 });
    pool.update([cand('v')], 1);
    await flush();
    expect(asked).toBe(1);
    expect(pool.counts().videos).toBe(0); // dropped: no dead entry kept fresh by every frame
    pool.update([cand('v')], 2);
    await flush();
    expect(asked).toBe(2); // tries again
    have = true;
    pool.blobReady('v');
    pool.update([cand('v')], 3);
    await flush();
    expect(asked).toBe(3);
  });

  it('nothing asks for frames when no video advances on screen', async () => {
    const pool = new MediaPool({} as Renderer, { blob: async () => undefined }, () => {}, mediaLimits(false));
    pool.update([cand('v')], 1);
    expect(pool.playing()).toBe(false); // no texture yet
    await flush();
    expect(pool.playing()).toBe(false);
  });

  it('keeps the core control for a player made later', () => {
    let changes = 0;
    const pool = new MediaPool({} as Renderer, { blob: async () => undefined }, () => { changes++; }, mediaLimits(false));
    pool.control('v', { id: 'item1', playing: false, loop: true, muted: true, volume: 1, speed: 1, seek: 2 });
    expect(changes).toBe(1);
    pool.update([cand('v')], 1); // the new player gets the control (no throw without a src)
    expect(pool.counts().videos).toBe(1);
  });

  it('extractFrame seeks a video to the control seek position and does not stall at 0', async () => {
    const videos: FakeVideo[] = [];
    const savedDoc = g.document;
    const savedUrl = globalThis.URL;
    const fakeCanvas = {
      width: 0,
      height: 0,
      getContext: () => ({ drawImage: () => {} }),
      toBlob: (cb: (b: Blob | null) => void) => cb(new Blob([new Uint8Array([1, 2, 3])], { type: 'image/png' })),
    };
    g.document = {
      createElement: (tag: string) => {
        if (tag === 'canvas') return fakeCanvas;
        const v = new FakeVideo() as FakeVideo & {
          videoWidth: number;
          videoHeight: number;
          onloadeddata: (() => void) | null;
          onseeked: (() => void) | null;
        };
        v.videoWidth = 16;
        v.videoHeight = 9;
        v.onloadeddata = null;
        v.onseeked = null;
        let cur = 0;
        Object.defineProperty(v, 'currentTime', {
          get: () => cur,
          set: (val: number) => { cur = val; queueMicrotask(() => v.onseeked?.()); },
        });
        Object.defineProperty(v, 'src', {
          get: () => '',
          set: () => { queueMicrotask(() => v.onloadeddata?.()); },
        });
        videos.push(v);
        return v;
      },
    };
    globalThis.URL = { createObjectURL: () => 'blob:test', revokeObjectURL: () => {} } as unknown as typeof URL;
    try {
      const pool = new MediaPool(
        {} as Renderer,
        { blob: async () => new Blob([new Uint8Array(4)], { type: 'video/mp4' }) },
        () => {},
        mediaLimits(false),
      );
      // At 0 without seeking, extractFrame resolves immediately without needing onseeked.
      const atZero = await pool.extractFrame('item1', 'v');
      expect(atZero).not.toBeNull();
      expect(videos[0].currentTime).toBe(0);

      // Stepping / seeking while paused records the position for extractFrame.
      pool.control('v', { id: 'item1', playing: false, loop: true, muted: true, volume: 1, speed: 1, seek: 2.5 });
      const atSeek = await pool.extractFrame('item1', 'v');
      expect(atSeek).not.toBeNull();
      expect(videos[1].currentTime).toBe(2.5);
    } finally {
      g.document = savedDoc;
      globalThis.URL = savedUrl;
    }
  });
});

describe('posterSize', () => {
  it('fits the shown side under the cap and keeps the aspect', () => {
    expect(posterSize(3840, 2160, 600, 1024)).toEqual([600, 338]);
    expect(posterSize(3840, 2160, 5000, 1024)).toEqual([1024, 576]);
    expect(posterSize(320, 240, 600, 1024)).toEqual([320, 240]); // never up-scaled
    expect(posterSize(1920, 1080, 0, 1024)).toEqual([1024, 576]);
  });
});

// RIFF chunk helpers for a hand-built animated WebP (bitstreams are opaque bytes to the parser).
const le = (n: number, k: number) => Array.from({ length: k }, (_, i) => (n >>> (8 * i)) & 0xff);
const chunk = (id: string, body: number[]) => [...id].map((c) => c.charCodeAt(0)).concat(le(body.length, 4), body, body.length & 1 ? [0] : []);
const anmf = (x: number, y: number, w: number, h: number, ms: number, flags: number, sub: number[]) =>
  chunk('ANMF', [...le(x / 2, 3), ...le(y / 2, 3), ...le(w - 1, 3), ...le(h - 1, 3), ...le(ms, 3), flags, ...sub]);
const riff = (body: number[]) => new Uint8Array([...'RIFF'].map((c) => c.charCodeAt(0)).concat(le(body.length + 4, 4), [...'WEBP'].map((c) => c.charCodeAt(0)), body));

describe('animated WebP', () => {
  it('splits ANMF frames into stills with offset, timing, blend and dispose', async () => {
    const vp8x = chunk('VP8X', [0x12, 0, 0, 0, ...le(9, 3), ...le(5, 3)]); // anim + alpha, 10 × 6
    const file = riff([
      ...vp8x, ...chunk('ANIM', [0, 0, 0, 0, 0, 0]),
      ...anmf(0, 0, 10, 6, 80, 0x00, chunk('VP8L', [0x2f, 1, 2])),
      ...anmf(4, 2, 3, 2, 5, 0x03, [...chunk('ALPH', [7]), ...chunk('VP8 ', [9, 9])]),
    ]);
    const info = parseAnimatedWebP(file)!;
    expect([info.width, info.height, info.frames.length]).toEqual([10, 6, 2]);
    const [a, b] = info.frames;
    expect([a.x, a.y, a.w, a.h, a.duration, a.blend, a.dispose]).toEqual([0, 0, 10, 6, 80_000, true, false]);
    // 5 ms plays at 100 ms; flags 0x03 = no blend + dispose to background.
    expect([b.x, b.y, b.w, b.h, b.duration, b.blend, b.dispose]).toEqual([4, 2, 3, 2, 100_000, false, true]);
    const still = new Uint8Array(await b.still.arrayBuffer());
    const ids = [12, 30, 30 + 10].map((p) => String.fromCharCode(...still.subarray(p, p + 4)));
    expect(ids).toEqual(['VP8X', 'ALPH', 'VP8 ']); // lossy + separate alpha keeps its VP8X header
    expect(String.fromCharCode(...new Uint8Array(await a.still.arrayBuffer()).subarray(12, 16))).toBe('VP8L');
    // A still WebP (no ANIM flag) is not an animation.
    expect(parseAnimatedWebP(riff([...chunk('VP8X', [0x10, 0, 0, 0, ...le(9, 3), ...le(5, 3)]), ...chunk('VP8L', [0x2f])]))).toBeNull();
    // A canvas over Safari's 16 MP limit is refused (each side alone is allowed).
    const huge = chunk('VP8X', [0x12, 0, 0, 0, ...le(16383, 3), ...le(16383, 3)]);
    expect(parseAnimatedWebP(riff([...huge, ...anmf(0, 0, 10, 6, 80, 0, chunk('VP8L', [0x2f]))]))).toBeNull();
  });

  it('splits an animated GIF into frames a browser can decode one by one', async () => {
    const table = [255, 0, 0, 0, 0, 255]; // two colours
    const control = (disposal: number, cs: number) => [0x21, 0xf9, 4, disposal << 2, ...le(cs, 2), 0, 0];
    const image = (x: number, y: number, w: number, h: number, own: number[] = []) =>
      [0x2c, ...le(x, 2), ...le(y, 2), ...le(w, 2), ...le(h, 2), own.length ? 0x80 : 0, ...own, 2, 2, 0x4c, 1, 0];
    const head = [...new TextEncoder().encode('GIF89a'), ...le(10, 2), ...le(6, 2), 0x80, 0, 0, ...table];
    const loop = [0x21, 0xff, 11, ...new TextEncoder().encode('NETSCAPE2.0'), 3, 1, 0, 0, 0];
    const file = new Uint8Array([...head, ...loop, ...control(1, 3), ...image(0, 0, 10, 6), ...control(3, 1), ...image(4, 2, 3, 2, table), 0x3b]);
    const info = parseAnimatedGif(file)!;
    expect([info.width, info.height, info.frames.length]).toEqual([10, 6, 2]);
    const [a, b] = info.frames;
    expect([a.w, a.h, a.duration, a.dispose, a.restore]).toEqual([10, 6, 30_000, false, false]);
    expect([b.x, b.y, b.w, b.h, b.duration, b.dispose, b.restore]).toEqual([4, 2, 3, 2, 100_000, false, true]);
    // Each still is a whole one-frame GIF at the frame's own size.
    const still = new Uint8Array(await b.still.arrayBuffer());
    expect([still[6], still[8], still[still.length - 1]]).toEqual([3, 2, 0x3b]);
    expect(parseAnimatedGif(still as Uint8Array<ArrayBuffer>)).toBeNull();
    expect(animDelays(file)).toEqual([30, 10]);
    expect(animDelays(file.slice(0, 40))).toEqual([]);
    // Cut inside the second frame: nothing left to animate.
    expect(parseAnimatedGif(file.slice(0, file.length - 4))).toBeNull();
  });

  it('keeps the speed of the file when timers are late', () => {
    expect([frameDelay(0), frameDelay(10_000), frameDelay(20_000), frameDelay(null)]).toEqual([100, 100, 20, 100]);
    let due = 0, shown = 0;
    while (due < 1000) { due = nextDue(due, 20, due + 5); shown++; }
    expect(shown).toBe(50);
    expect(nextDue(0, 20, 3000), 'a stall is not raced through').toBe(3020);
  });

  it('plays a rate rounded to hundredths evenly', () => {
    expect(steadyDelay([30, 30, 40])).toBeCloseTo(100 / 3);
    expect(steadyDelay([10, 20, 20])).toBeCloseTo(50 / 3);
    for (const meant of [[30, 30, 30], [30, 30, 500], [0, 10, 10], [100, 150], [40]]) expect(steadyDelay(meant)).toBeNull();
    const webp = riff([...chunk('VP8X', [0x12, 0, 0, 0, ...le(9, 3), ...le(5, 3)]), ...anmf(0, 0, 10, 6, 33, 0, chunk('VP8L', [0x2f])), ...anmf(0, 0, 10, 6, 34, 0, chunk('VP8L', [0x2f]))]);
    expect(animDelays(webp)).toEqual([33, 34]);
  });

  it.each([60, 120])('shows a 30 fps file on evenly spaced refreshes at %i Hz', async (hz) => {
    vi.useFakeTimers();
    const period = 1000 / hz;
    let now = 1000;
    vi.spyOn(performance, 'now').mockImplementation(() => now);
    // Refreshes arrive on the display's grid, wherever the file started.
    vi.stubGlobal('requestAnimationFrame', (cb: (at: number) => void) => {
      now = (Math.floor(now / period + 1e-6) + 1) * period;
      queueMicrotask(() => cb(now));
      return 1;
    });
    vi.stubGlobal('cancelAnimationFrame', () => {});
    try {
      const refresh = new Refresh();
      const step = 100 / 3;
      let due = now + 3.1, at = 0;
      const shown: number[] = [];
      for (let i = 0; i < 90; i++) {
        due = nextDue(at && refresh.whole(step) ? at : due, step, now);
        now += 5; // drawing
        const waiting = refresh.near(due);
        now = Math.max(now, due - 40);
        await vi.advanceTimersByTimeAsync(40);
        at = await waiting;
        shown.push(Math.round(at / period));
      }
      const gaps = new Set(shown.slice(1).map((v, i) => v - shown[i]).slice(30));
      expect([...gaps]).toEqual([hz / 30]);
    } finally {
      vi.unstubAllGlobals();
      vi.restoreAllMocks();
      vi.useRealTimers();
    }
  });

  it('routes by the header, not the stored type', () => {
    const webp = riff(chunk('VP8L', [0x2f]));
    expect(animType(webp, 'application/octet-stream')).toBe('image/webp');
    expect(animType(webp, 'image/gif')).toBe('image/webp');
    expect(animType(new TextEncoder().encode('GIF89a'), '')).toBe('image/gif');
    expect(animType(new Uint8Array(4), '')).toBe('image/gif');
  });
});

describe('SVG previews', () => {
  const enc = (s: string) => new TextEncoder().encode(s);
  it('recognizes SVG text after a prolog, comments and doctype', () => {
    expect(isSvgHead(enc('﻿<?xml version="1.0"?>\n<!-- a -->\n<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "x">\n<svg xmlns="http://www.w3.org/2000/svg"/>'))).toBe(true);
    expect(isSvgHead(enc('<html><svg></svg></html>'))).toBe(false);
    // A long licence comment before the root is still SVG (64 KiB head, as the core probes).
    expect(isSvgHead(enc(`<!--${'x'.repeat(20_000)}--><svg/>`))).toBe(true);
    expect(isSvgHead(new Uint8Array([0x89, 0x50, 0x4e, 0x47]))).toBe(false);
  });

  it('sizes from width/height, then the viewBox aspect, then 300 × 150, and pins it on the root', () => {
    expect(svgSize('<svg width="12px" height="6" viewBox="0 0 2 1">')).toEqual({ size: [12, 6], intrinsic: true });
    expect(svgSize("<svg width='40' viewBox='0 0 4 1'>")).toEqual({ size: [40, 10], intrinsic: false });
    expect(svgSize('<svg viewBox="0,0,30,20">')).toEqual({ size: [30, 20], intrinsic: false });
    expect(svgSize('<svg width="50%">')).toEqual({ size: [300, 150], intrinsic: false });
    // Absolute CSS units resolve like the core's probe; a comment mentioning <svg> is not the root.
    expect(svgSize('<svg width="2in" height="72pt">')).toEqual({ size: [192, 96], intrinsic: true });
    expect(svgSize('<svg width="25.4mm" viewBox="0 0 2 1">')).toEqual({ size: [96, 48], intrinsic: false });
    expect(svgSize('<svg width="2em" height="1em">')).toEqual({ size: [300, 150], intrinsic: false });
    expect(svgSize('<!-- <svg width="1" height="1"> --><svg width="8" height="4">').size).toEqual([8, 4]);
    expect(withSize('<?xml?><svg width="50%" viewBox="0 0 3 1"><g/></svg>', [30, 10]))
      .toBe('<?xml?><svg width="30" height="10" viewBox="0 0 3 1"><g/></svg>');
  });
});
