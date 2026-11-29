// SDF W3: the web distance-field canvas text against the desktop goldens. The two 640 x 480 frame packets are the
// ones crates/ref-canvas/src/text_golden.rs renders into styles_1x.png and zooms.png (fixtures in
// web/tests/fixtures/text, written by `REF_CANVAS_RECORD=1 cargo test -p ref-canvas --lib web_packet_fixtures`).
// They go straight into the viewer's FramePlayer (no host: the viewer sits idle), in field mode, with the bundled
// fonts loaded; the WebGL canvas is read back and compared with the golden (same limits as the Rust test:
// mean <= 1.5/255, 99.9 % of pixels within 8/255). Run with scripts/test_web_e2e.sh -g 'field text'.
import { test as base, expect, type Page } from '@playwright/test';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '../../..');
const GOLDEN = join(ROOT, 'crates/ref-canvas/tests/golden/text');
const FIXTURES = join(ROOT, 'web/tests/fixtures/text');
const EMOJI_FONTS = join(ROOT, 'crates/ref-text/tests/fixtures/emoji');
const b64 = (path: string) => readFileSync(path).toString('base64');

const FONT_FACES = 6;
const MAX_MEAN = 1.5 / 255;
const MIN_WITHIN_8 = 0.999;

// Goldens are 1x: pin the page to device pixel ratio 1 (the webkit project defaults to 2).
base.use({ deviceScaleFactor: 1 });
const test = base;

async function waitIdleReady(page: Page): Promise<void> {
  await expect(page.locator('.miref-viewer')).toHaveAttribute('data-state', 'idle', { timeout: 60000 });
  await page.waitForFunction(() => Boolean((window as any).__miref?.viewer?.player), undefined, { timeout: 60000 });
  // The viewer loads the fonts after its first paint (or a fallback timer): wait until all six faces are in.
  await page.waitForFunction((n) => {
    let loaded = 0;
    document.fonts.forEach((f) => { if (f.status === 'loaded' && /Plus Jakarta Sans|IBM Plex Mono/.test(f.family)) loaded++; });
    return loaded >= n;
  }, FONT_FACES, { timeout: 60000 });
}

async function openIdle(page: Page, mode?: 'field' | 'raster'): Promise<void> {
  if (mode) {
    await page.addInitScript((m) => localStorage.setItem('miref.text', m), mode);
  }
  await page.goto('/');
  await waitIdleReady(page);
}

/**
 * Feeds `packet` to the player and, once the drawn picture stops changing between renders (glyph uploads span
 * frames), compares it with the golden PNG. The drawing buffer is read right after a render, in the same task
 * (the canvas keeps no buffer between frames).
 */
type ShapeEdge = { t: number[]; w: number; h: number; band: number };

/** Rotated note in `styles_1x` (crates/ref-canvas/src/text_golden.rs): rect 210 x 48 at (360, 212), 12 degrees. */
const ROT = (12 * Math.PI) / 180;
const EDGES: Record<string, ShapeEdge[]> = {
  styles_1x: [{ t: [Math.cos(ROT), Math.sin(ROT), -Math.sin(ROT), Math.cos(ROT), 360, 212], w: 210, h: 48, band: 1.5 }],
  zooms: [],
};

type Point = [x: number, y: number];

async function render(page: Page, packet: string, golden: string | null, edges: ShapeEdge[] = [], points: Point[] = []) {
  return page.evaluate(async ({ packet, golden, edges, points, maxMean, minWithin8 }) => {
    const player = (window as any).__miref.viewer.player;
    const r = player.app.renderer;
    const gl = r.gl as WebGL2RenderingContext;
    type Capture = { width: number; height: number; rgba: Uint8Array };
    const probesOnly = points.length > 0 && !golden;
    const nextFrame = () => new Promise<Capture | null>((resolve) => {
      const orig = r.render;
      r.render = function (this: unknown, ...args: unknown[]) {
        orig.apply(this, args);
        r.render = orig;
        if (probesOnly && player.stats().textPending) {
          resolve(null);
          return;
        }
        const w = gl.drawingBufferWidth, h = gl.drawingBufferHeight;
        const raw = new Uint8Array(w * h * 4);
        gl.readPixels(0, 0, w, h, gl.RGBA, gl.UNSIGNED_BYTE, raw);
        const out = new Uint8Array(raw.length); // flip: GL rows run bottom-up
        for (let y = 0; y < h; y++) out.set(raw.subarray((h - 1 - y) * w * 4, (h - y) * w * 4), y * w * 4);
        resolve({ width: w, height: h, rgba: out });
      };
      player.requestRender();
    });
    const same = (a: Uint8Array, b: Uint8Array) => a.length === b.length && a.every((v, i) => v === b[i]);

    const bytes = Uint8Array.from(atob(packet), (c) => c.charCodeAt(0));
    player.apply([bytes]);
    let frame = await nextFrame();
    let stable = 0;
    if (probesOnly) {
      for (let i = 0; i < 600 && !frame; i++) frame = await nextFrame();
    } else {
      for (let i = 0; i < 600 && stable < 5; i++) {
        const cur = (await nextFrame())!;
        stable = frame && cur.width === frame.width && cur.height === frame.height && same(cur.rgba, frame.rgba)
          ? stable + 1 : 0;
        frame = cur;
      }
    }
    if (!frame) throw new Error('Text work never settled for the emoji probes');
    const { width, height, rgba } = frame;
    const stats = player.stats();
    const bg = [rgba[0], rgba[1], rgba[2]];
    let inked = 0;
    for (let i = 0; i < rgba.length; i += 4) {
      if (Math.abs(rgba[i] - bg[0]) + Math.abs(rgba[i + 1] - bg[1]) + Math.abs(rgba[i + 2] - bg[2]) > 40) inked++;
    }
    const result = { stable, width, height, inked, textMode: stats.textMode as string,
      textRuns: stats.textRuns as number, mean: -1, within8: -1, goldenSize: null as null | [number, number],
      samples: points.map(([x, y]) => Array.from(rgba.subarray((y * width + x) * 4, (y * width + x) * 4 + 3))),
      artifacts: null as null | { capture: string; diff: string } };
    if (golden) {
      const png = Uint8Array.from(atob(golden), (c) => c.charCodeAt(0));
      const bmp = await createImageBitmap(new Blob([png], { type: 'image/png' }), { premultiplyAlpha: 'none', colorSpaceConversion: 'none' });
      const cv = new OffscreenCanvas(bmp.width, bmp.height);
      const ctx = cv.getContext('2d')!;
      ctx.drawImage(bmp, 0, 0);
      const want = ctx.getImageData(0, 0, bmp.width, bmp.height).data;
      result.goldenSize = [bmp.width, bmp.height];

      // Non-text shape outlines are rasterised by different AA (WebGL vs wgpu), which this text test
      // does not judge: pixels within `band` of an excluded shape's border count as matching.
      const onShapeEdge = (px: number, py: number) => edges.some(({ t: [a, b, c, d, e, f], w, h, band }) => {
        const det = a * d - b * c;
        const dx = px - e, dy = py - f;
        const lx = (d * dx - c * dy) / det, ly = (-b * dx + a * dy) / det;
        const qx = Math.abs(lx - w / 2) - w / 2, qy = Math.abs(ly - h / 2) - h / 2;
        const sd = Math.hypot(Math.max(qx, 0), Math.max(qy, 0)) + Math.min(Math.max(qx, qy), 0);
        return Math.abs(sd) <= band;
      });
      const diff = new Uint8Array(width * height);
      let sum = 0, within = 0;
      for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) {
          const pixel = y * width + x;
          if (x >= bmp.width || y >= bmp.height) continue;
          const expected = (y * bmp.width + x) * 4;
          let max = 0;
          for (let c = 0; c < 4; c++) {
            const d = Math.abs(rgba[pixel * 4 + c] - want[expected + c]);
            sum += d;
            max = Math.max(max, d);
          }
          diff[pixel] = max;
          if (max <= 8 || onShapeEdge(x + 0.5, y + 0.5)) within++;
        }
      }
      if (width === bmp.width && height === bmp.height) {
        result.mean = sum / rgba.length / 255;
        result.within8 = within / diff.length;
      }
      if (result.textMode !== 'field' || width !== 640 || height !== 480 ||
          result.mean < 0 || result.mean > maxMean || result.within8 < minWithin8) {
        const capture = new OffscreenCanvas(width, height);
        const context = capture.getContext('2d')!;
        const image = context.createImageData(width, height);
        image.data.set(rgba);
        context.putImageData(image, 0, 0);
        const png64 = async () => {
          const blob = await capture.convertToBlob({ type: 'image/png' });
          const bytes = new Uint8Array(await blob.arrayBuffer());
          return btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(''));
        };
        const webCapture = await png64();

        // Black at zero, grey through 8/255, red above 8/255, magenta outside the golden.
        for (let i = 0; i < diff.length; i++) {
          const d = diff[i];
          const outside = i % width >= bmp.width || Math.floor(i / width) >= bmp.height;
          const grey = d <= 8 ? d * 8 : 0;
          image.data[i * 4] = outside ? 255 : d > 8 ? Math.min(255, 96 + d * 4) : grey;
          image.data[i * 4 + 1] = grey;
          image.data[i * 4 + 2] = outside ? 255 : grey;
          image.data[i * 4 + 3] = 255;
        }
        context.putImageData(image, 0, 0);
        result.artifacts = { capture: webCapture, diff: await png64() };
      }
      bmp.close();
    }
    return result;
  }, { packet, golden, edges, points, maxMean: MAX_MEAN, minWithin8: MIN_WITHIN_8 });
}

async function checkEmoji(page: Page, mode: 'field' | 'raster') {
  const points: Point[] = [];
  const probes = readFileSync(join(GOLDEN, 'emoji-probes.txt'), 'utf8').split('\n').flatMap((line) => {
    const [kind, ...numbers] = line.split(/\s+/);
    if (kind !== mode && kind !== 'both' && kind !== 'baseline') return [];
    const [x, y, ...expected] = numbers.map(Number);
    const index = points.length;
    if (kind === 'baseline') {
      for (let row = y; row < expected[0]; row++) points.push([x, row]);
    } else {
      points.push([x, y]);
    }
    return [{ line, kind, y, index, expected }];
  });
  const black = await render(page, b64(join(FIXTURES, 'emoji.bin')), null, [], points);
  const white = await render(page, b64(join(FIXTURES, 'emoji-white.bin')), null, [], points);
  expect([black.width, black.height, white.width, white.height]).toEqual([256, 128, 256, 128]);
  expect([black.textMode, white.textMode]).toEqual([mode, mode]);
  // The player uses an opaque WebGL backbuffer. Black gives premultiplied RGB and the
  // difference between white and black gives the unpainted fraction of the pixel.
  const alpha = (index: number) => {
    const a = black.samples[index].map((v, c) => 255 + v - white.samples[index][c]);
    return a.sort((first, second) => first - second)[1];
  };
  for (const { line, kind, y, index, expected } of probes) {
    if (kind === 'baseline') {
      const [end, expectedTop] = expected;
      let top = y;
      while (top < end && alpha(index + top - y) < 64) top++;
      expect(top, `${mode} ${line}: first ink row`).toBeLessThan(end);
      expect(Math.abs(top - expectedTop), `${mode} ${line}: top at ${top}`).toBeLessThanOrEqual(1);
    } else {
      const got = [...black.samples[index], alpha(index)];
      expect(Math.max(...got.map((v, c) => Math.abs(v - expected[c]))),
        `${mode} ${line}: got ${got.join(' ')}`).toBeLessThanOrEqual(1);
    }
  }
}

for (const name of ['styles_1x', 'zooms']) {
  test(`field text matches the desktop golden: ${name} @webkit`, async ({ page }, testInfo) => {
    await openIdle(page, 'field');
    const r = await render(page, b64(join(FIXTURES, `${name}.bin`)), b64(join(GOLDEN, `${name}.png`)), EDGES[name]);
    if (r.artifacts) {
      const capture = testInfo.outputPath(`${name}-web.png`);
      const diff = testInfo.outputPath(`${name}-diff.png`);
      mkdirSync(dirname(capture), { recursive: true });
      writeFileSync(capture, Buffer.from(r.artifacts.capture, 'base64'));
      writeFileSync(diff, Buffer.from(r.artifacts.diff, 'base64'));
    }
    expect(r.textMode).toBe('field');
    expect(r.goldenSize, 'golden is 640 x 480').toEqual([640, 480]);
    expect([r.width, r.height], 'canvas is 640 x 480 device pixels').toEqual([640, 480]);
    expect(r.mean, 'mean abs diff (0..1)').toBeGreaterThanOrEqual(0);
    expect(r.mean, 'mean abs diff').toBeLessThanOrEqual(MAX_MEAN);
    expect(r.within8, 'share of pixels within 8/255').toBeGreaterThanOrEqual(MIN_WITHIN_8);
  });
}

test('toggling sharp text switches the player between field and raster text @webkit', async ({ page }) => {
  // Register the same two bitmap faces as the native golden. An installed Noto face would
  // also cover the heart sequence and could win fallback by registration order.
  await page.route('**/fonts/NotoColorEmoji.ttf', (route) => route.abort());
  await openIdle(page);
  const packet = b64(join(FIXTURES, 'styles_1x.bin'));

  expect(await page.evaluate(() => localStorage.getItem('miref.text'))).toBeNull();
  expect(await page.evaluate(() => window.__miref!.viewer!.app.sharpText())).toBe(true);
  const initialField = await render(page, packet, null);
  expect(initialField.textMode).toBe('field');
  expect(initialField.inked, 'field text is drawn by default').toBeGreaterThan(500);

  // Exercise the core setting with a fresh player and no local storage override.
  await page.evaluate(async () => {
    const { files } = window.__miref!.viewer!.platform;
    files.write('settings.json', new TextEncoder().encode(JSON.stringify({ sharpText: false })));
    await files.flush();
  });
  await page.reload();
  await waitIdleReady(page);
  expect(await page.evaluate(() => localStorage.getItem('miref.text'))).toBeNull();
  expect(await page.evaluate(() => window.__miref!.viewer!.app.sharpText())).toBe(false);
  const initialRaster = await render(page, packet, null);
  expect(initialRaster.textMode).toBe('raster');
  expect(initialRaster.inked, 'raster text is drawn when sharpText is off').toBeGreaterThan(500);

  await page.evaluate((fonts) => {
    const { app, player } = window.__miref!.viewer!;
    for (const data of fonts) app.addFont(Uint8Array.from(atob(data), (c) => c.charCodeAt(0)));
    player.fontsChanged();
    localStorage.setItem('miref.text', 'field');
  }, [b64(join(EMOJI_FONTS, 'sbix.ttc')), b64(join(EMOJI_FONTS, 'cbdt.ttc')), b64(join(FIXTURES, 'emoji-colrv1.bin'))]);

  await checkEmoji(page, 'field');
  await page.evaluate(() => localStorage.removeItem('miref.text'));
  await checkEmoji(page, 'raster');
});
