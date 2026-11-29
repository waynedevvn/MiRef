// MediaPool rules that do not need a GPU: players that started before their blob, poster sizes, controls.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { Renderer } from 'pixi.js';
import { MediaPool, mediaLimits, posterSize, type MediaCandidate } from '../../src/canvas/media';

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
});

describe('posterSize', () => {
  it('fits the shown side under the cap and keeps the aspect', () => {
    expect(posterSize(3840, 2160, 600, 1024)).toEqual([600, 338]);
    expect(posterSize(3840, 2160, 5000, 1024)).toEqual([1024, 576]);
    expect(posterSize(320, 240, 600, 1024)).toEqual([320, 240]); // never up-scaled
    expect(posterSize(1920, 1080, 0, 1024)).toEqual([1024, 576]);
  });
});
