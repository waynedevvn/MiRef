// W7 acceptance in Playwright: the fixture frame matches its approved screenshot per project; pan on the
// 500-image frame keeps ≥ 30 fps on the iPhone 15 WebKit project (`@perf`, only there); a lost WebGL context comes back with the same
// picture; texture bytes stay under the hard limit while zooming in and out ten times.
import { expect, test, type Page } from '@playwright/test';

const URL = '/tests/canvas/harness.html';

async function open(page: Page, query = '') {
  page.on('console', (m) => { if (m.type() === 'error') console.log(`[page] ${m.text()}`); });
  await page.goto(URL + query);
  await page.waitForFunction(() => Boolean(window.__canvas));
}

/** Board centre and size of the 500-image frame (ref-scene's dump_frames: 25 x 20 images, 220 x 160 apart). */
const BOARD = { w: 25 * 220, h: 20 * 160 };

// One page: the fixture frame matches its approved screenshot, then the same picture comes back after a context loss.
test('the fixture frame renders like the approved screenshot, and again after a lost WebGL context', async ({ page }) => {
  test.slow();
  await open(page);
  const loaded = await page.evaluate(() => window.__canvas!.load(['board-dark-demo-all']));
  expect(loaded.errors).toBe(0);
  expect(loaded.nodes).toBe(50);
  await page.evaluate(() => window.__canvas!.settle());
  expect((await page.evaluate(() => window.__canvas!.stats())).textRuns).toBeGreaterThan(0);
  await expect(page).toHaveScreenshot('board-dark.png');
  const restored = await page.evaluate(() => window.__canvas!.loseContext());
  expect(restored).toBe(true);
  await page.evaluate(() => window.__canvas!.settle());
  const s = await page.evaluate(() => window.__canvas!.stats());
  expect(s.contextLost).toBe(false);
  expect(s.restores).toBe(1);
  await expect(page).toHaveScreenshot('board-dark.png');

  // Images come back too.
  await page.evaluate(() => window.__canvas!.load(['images-500-all'], { images: 4 }));
  await page.evaluate(() => window.__canvas!.settle());
  const before = await page.evaluate(() => window.__canvas!.stats());
  expect(before.images).toBeGreaterThan(100);
  expect(await page.evaluate(() => window.__canvas!.loseContext())).toBe(true);
  await page.evaluate(() => window.__canvas!.settle());
  const back = await page.evaluate(() => window.__canvas!.stats());
  expect(back.images).toBeGreaterThanOrEqual(Math.floor(before.images * 0.9));
  expect(back.textures.textures).toBeGreaterThan(0);
});

test('a board redrawn while it loads leaves the pictures that are there alone', async ({ page }) => {
  test.slow();
  await open(page);
  await page.evaluate(() => window.__canvas!.load(['images-500-all'], { images: 4 }));
  await page.evaluate(() => window.__canvas!.settle());
  const seen = await page.evaluate(async () => {
    type View = { node: { id: number }; baseTex?: unknown; sprite?: { alpha: number; visible: boolean }; placeholder?: { visible: boolean } };
    const player = (window as unknown as { __player: { views: Map<number, View>; app: { render(): void } } }).__player;
    // Those that finished: a picture that came just now may still fade in, once.
    const there = new Set([...player.views.values()].filter((v) => v.baseTex && v.sprite!.alpha === 1).map((v) => v.node.id));
    const worst = { pictures: there.size, faded: 0, grey: 0 };
    for (let i = 0; i < 5; i++) {
      await window.__canvas!.load(['images-500-all']); // a full frame, as when someone adds an item
      const views = [...player.views.values()].filter((v) => there.has(v.node.id) && v.sprite!.visible);
      worst.faded = Math.max(worst.faded, views.filter((v) => v.sprite!.alpha < 1).length);
      worst.grey = Math.max(worst.grey, views.filter((v) => v.placeholder!.visible).length);
    }
    return worst;
  });
  expect(seen.pictures).toBeGreaterThan(100);
  expect(seen).toMatchObject({ faded: 0, grey: 0 });
});

test('pan on the 500-image frame keeps 30 fps', { tag: '@perf' }, async ({ page }, info) => {
  test.slow();
  await open(page);
  await page.evaluate(() => window.__canvas!.load(['images-500-all'], { images: 8 }));
  const size = page.viewportSize()!;
  const scale = 0.5;
  const from: [number, number] = [0, 0];
  const to: [number, number] = [-(BOARD.w * scale - size.width), -(BOARD.h * scale * 0.5)];
  await page.evaluate(({ scale }) => { window.__canvas!.camera(scale, 0, 0); }, { scale });
  await page.evaluate(() => window.__canvas!.settle());
  const ceiling = await page.evaluate(() => window.__canvas!.rafCeiling());
  const first = await page.evaluate(({ scale, from, to }) => window.__canvas!.pan(2500, scale, from, to), { scale, from, to });
  const second = await page.evaluate(({ scale, from, to }) => window.__canvas!.pan(2500, scale, to, from), { scale, from, to });
  const s = await page.evaluate(() => window.__canvas!.stats());
  const line = `${info.project.name}: rAF ceiling ${ceiling.toFixed(1)} fps; pan ${first.fps.toFixed(1)} fps ` +
    `(p95 ${first.p95.toFixed(1)} ms, work ${first.workMs.toFixed(1)} ms), 2nd pass ${second.fps.toFixed(1)} fps (p95 ${second.p95.toFixed(1)} ms); ` +
    `drawn ${second.drawn}, images ${second.images}, textures ${(s.gpuBytes / 1048576).toFixed(1)} MiB`;
  console.log(line);
  info.annotations.push({ type: 'pan', description: line });
  expect(second.drawn).toBeGreaterThan(5);
  // Headless WebKit caps requestAnimationFrame at 30 fps (S0): "at the cap" counts as 30.
  const need = Math.min(30, ceiling) * 0.95;
  expect(first.fps).toBeGreaterThanOrEqual(need);
  expect(second.fps).toBeGreaterThanOrEqual(need);
});

test('texture bytes stay under the hard limit while zooming in and out ten times', async ({ page }) => {
  test.slow();
  const budgetMiB = 24;
  await open(page, `?budget=${budgetMiB}`);
  await page.evaluate(() => window.__canvas!.load(['images-500-all'], { images: 8 }));
  const size = page.viewportSize()!;
  const result = await page.evaluate(async ({ w, h, bw, bh }) => {
    const c = window.__canvas!;
    let peak = 0;
    const sample = () => { const s = c.stats(); peak = Math.max(peak, s.gpuBytes); };
    const at = (scale: number) => c.camera(scale, w / 2 - (bw / 2) * scale, h / 2 - (bh / 2) * scale);
    const frame = () => new Promise((r) => requestAnimationFrame(r));
    for (let cycle = 0; cycle < 10; cycle++) {
      for (let i = 0; i <= 20; i++) { at(0.15 * (4 / 0.15) ** (i / 20)); await frame(); sample(); }
      await c.waitIdle(2500); sample();
      for (let i = 20; i >= 0; i--) { at(0.15 * (4 / 0.15) ** (i / 20)); await frame(); sample(); }
      await c.waitIdle(2500); sample();
    }
    return { peak, stats: c.stats() };
  }, { w: size.width, h: size.height, bw: BOARD.w, bh: BOARD.h });
  console.log(`peak ${(result.peak / 1048576).toFixed(1)} MiB of ${budgetMiB}, evictions ${result.stats.textures.evictions}, decoded ${result.stats.textures.decoded}`);
  // Pictures on screen may take half as much again before one of them is dropped (textures.ts HARD_LIMIT_FACTOR).
  expect(result.peak).toBeLessThanOrEqual(budgetMiB * 1.5 * 1048576);
  expect(result.stats.textures.decoded).toBeGreaterThan(50);
  expect(result.stats.textures.evictions).toBeGreaterThan(0);
  expect(result.stats.errors).toBe(0);
});

test('a playing GIF animates (ImageDecoder) or shows its first frame', async ({ page }) => {
  await open(page);
  await page.evaluate(() => window.__canvas!.load(['empty']));
  const r = await page.evaluate(() => window.__canvas!.playGif());
  console.log(`gif: decoder ${r.decoder}, colours ${r.colours.join('/')}, media ${JSON.stringify(r.media)}`);
  if (r.decoder) {
    expect(r.media.gifs).toBe(1);
    expect(r.colours).toEqual(expect.arrayContaining(['r', 'b']));
  } else {
    expect(r.colours).toContain('r');
  }
});

// The ?debug=canvas panel is tested once, in the real app: e2e/viewer.spec.ts ("canvas debug panel appears only with
// ?debug=canvas …"); its counters are unit-tested in diagnostics.test.ts.
