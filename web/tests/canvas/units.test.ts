// Pure helpers of the canvas: LOD rule, zoom steps, media choice, file-header sizes, grayscale.
import { describe, expect, it } from 'vitest';
import { desaturateRgba } from '../../src/canvas/desaturate';
import { sizeFromHeader } from '../../src/canvas/image-size';
import { choosePlaying, gifSide, mediaLimits } from '../../src/canvas/media';
import { zoomStep } from '../../src/canvas/text';
import { budgetsFor, lodSide } from '../../src/canvas/textures';

describe('lodSide (same as ref_canvas::assets::lod_side)', () => {
  it('rounds up to a power of two, capped by the native side', () => {
    expect(lodSide(200, 140, 0.5, 0, 2, 16384)).toBe(256);
    expect(lodSide(200, 140, 0.5, 0, 2, 150)).toBe(150);
    expect(lodSide(200, 140, 0.01, 0, 1, 16384)).toBe(2);
  });
  it('keeps a larger previous level until it is twice too big', () => {
    expect(lodSide(200, 140, 0.7, 512, 2, 16384)).toBe(512);
    expect(lodSide(200, 140, 0.2, 512, 2, 16384)).toBe(128);
  });
});

describe('budgets (spec section 8)', () => {
  it('phone and desktop', () => {
    expect(budgetsFor(true, 16384)).toEqual({ textureBytes: 96 << 20, pendingBytes: 48 << 20, maxSide: 4096 });
    expect(budgetsFor(false, 16384)).toEqual({ textureBytes: 256 << 20, pendingBytes: 128 << 20, maxSide: 8192 });
    expect(budgetsFor(false, 4096).maxSide).toBe(4096);
  });
});

describe('zoomStep', () => {
  it('is a quarter octave at or above the scale', () => {
    expect(zoomStep(1)).toBe(1);
    expect(zoomStep(2)).toBe(2);
    expect(zoomStep(1.01)).toBeCloseTo(2 ** 0.25);
    expect(zoomStep(1.3)).toBeCloseTo(2 ** 0.5);
    for (const s of [0.1, 0.33, 0.9, 3.7]) {
      expect(zoomStep(s)).toBeGreaterThanOrEqual(s - 1e-9);
      expect(zoomStep(s) / s).toBeLessThan(2 ** 0.25 + 1e-9);
    }
  });
});

describe('media limits', () => {
  const c = (asset: string, kind: 'gif' | 'video', area: number, playing = true, side = 100) =>
    ({ asset, kind, side, want: 256, area, playing });
  it('plays the largest, within 1 video / 6 GIFs on a phone and 2 / 12 on desktop', () => {
    const cands = [c('a', 'video', 10), c('b', 'video', 30), c('c', 'video', 20), ...Array.from({ length: 14 }, (_, i) => c(`g${i}`, 'gif', i))];
    const phone = choosePlaying(cands, mediaLimits(true));
    expect([...phone].filter((a) => !a.startsWith('g'))).toEqual(['b']);
    expect([...phone].filter((a) => a.startsWith('g')).length).toBe(6);
    const desk = choosePlaying(cands, mediaLimits(false));
    expect([...desk].filter((a) => !a.startsWith('g')).sort()).toEqual(['b', 'c']);
    expect([...desk].filter((a) => a.startsWith('g')).length).toBe(12);
  });
  it('skips items not asked to play or too small', () => {
    expect(choosePlaying([c('a', 'gif', 5, false), c('b', 'gif', 5, true, 10)], mediaLimits(false)).size).toBe(0);
  });
  it('gif frame side follows the shown size with hysteresis', () => {
    const l = mediaLimits(false);
    expect(gifSide(40, 0, l)).toBe(128);
    expect(gifSide(300, 0, l)).toBe(512);
    expect(gifSide(300, 1024, l)).toBe(1024);
    expect(gifSide(200, 1024, l)).toBe(256);
  });
});

describe('image header sizes', () => {
  const bytes = (n: number, set: [number, number[]][]) => {
    const b = new Uint8Array(n);
    for (const [at, v] of set) b.set(v, at);
    return b;
  };
  it('PNG', () => {
    const b = bytes(40, [[0, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]], [16, [0, 0, 7, 0x80]], [20, [0, 0, 4, 0x38]]]);
    expect(sizeFromHeader(b)).toEqual([1920, 1080]);
  });
  it('GIF', () => {
    expect(sizeFromHeader(bytes(40, [[0, [0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x40, 0x01, 0xf0, 0x00]]]))).toEqual([320, 240]);
  });
  it('JPEG SOF0 after an APP0, and EXIF orientation 6 swaps', () => {
    const sof = [0xff, 0xc0, 0, 17, 8, 0x04, 0x38, 0x07, 0x80];
    const app0 = [0xff, 0xe0, 0, 16, ...new Array(14).fill(0)];
    const plain = bytes(64, [[0, [0xff, 0xd8, ...app0, ...sof]]]);
    expect(sizeFromHeader(plain)).toEqual([1920, 1080]);
    // APP1 Exif, big endian TIFF, one IFD entry: orientation = 6.
    const tiff = [0x4d, 0x4d, 0, 42, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0];
    const exif = [0x45, 0x78, 0x69, 0x66, 0, 0, ...tiff];
    const app1 = [0xff, 0xe1, 0, exif.length + 2, ...exif];
    const rotated = bytes(96, [[0, [0xff, 0xd8, ...app1, ...sof]]]);
    expect(sizeFromHeader(rotated)).toEqual([1080, 1920]);
    expect(sizeFromHeader(plain.subarray(0, 28))).toBeUndefined();
  });
  it('WebP VP8X and unknown types', () => {
    const riff = [0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x45, 0x42, 0x50];
    const vp8x = bytes(40, [[0, [...riff, 0x56, 0x50, 0x38, 0x58]], [24, [0x7f, 0x07, 0x00, 0x37, 0x04, 0x00]]]);
    expect(sizeFromHeader(vp8x)).toEqual([1920, 1080]);
    expect(sizeFromHeader(bytes(40, [[0, [1, 2, 3]]]))).toBeNull();
  });
});

describe('per-image grayscale', () => {
  it('gives equal channels, keeps alpha, white stays white', () => {
    const px = new Uint8Array([255, 255, 255, 255, 255, 0, 0, 128, 0, 0, 0, 7]);
    desaturateRgba(px);
    expect([px[0], px[1], px[2], px[3]]).toEqual([255, 255, 255, 255]);
    expect(px[4]).toBe(px[5]);
    expect(px[5]).toBe(px[6]);
    expect(px[7]).toBe(128);
    expect([px[8], px[11]]).toEqual([0, 7]);
  });
});
