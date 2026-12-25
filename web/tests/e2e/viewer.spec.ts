// W12: the web viewer end to end against a real `miref-host` through a local `iroh-relay --dev`. Run with
// scripts/test_web_e2e.sh. Every test runs on chromium; tags add device projects where the device matters (see
// playwright.config.ts): first load and drawing on all of them, the IndexedDB reload on the Safari engines, touch
// zoom on the touch phones.
import type { Page, TestInfo } from '@playwright/test';
import { brotliCompressSync, constants } from 'node:zlib';
import { appendFileSync, existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import {
  Host, configured, expect, expectPainted, expectState, images, localLink, openLive, panelText, settled, stats, test,
  viewerRoot, withCsp, type ImageBox,
} from './harness';

test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

const DENIED_LINK = 'Link unavailable';
const REMOVED = 'You no longer have access to this board';

/** The asset hash of a host item by name. */
async function assetOf(host: Host, name: string): Promise<string> {
  const st = await host.state();
  const item = st.items.find((i: { name: string }) => i.name === name);
  if (!item?.asset) throw new Error(`host has no image item ${name}`);
  return item.asset as string;
}

async function imageBy(page: Page, hash: string): Promise<ImageBox> {
  const box = (await images(page)).find((b) => b.source === hash);
  if (!box) throw new Error(`no image node for ${hash}`);
  return box;
}

/** Waits until every image item of the host is on the canvas and at least one has its texture drawn. */
async function imagesDrawn(page: Page, host: Host): Promise<void> {
  const st = await host.state();
  const want = new Set<string>(st.items.filter((i: { asset: string | null }) => i.asset).map((i: { asset: string }) => i.asset));
  await expect.poll(async () => {
    const have = new Set((await images(page)).map((b) => b.source));
    return [...want].every((h) => have.has(h));
  }, { timeout: 30000, message: 'an image node for every image item' }).toBe(true);
  await expect.poll(async () => { const s = await stats(page); return s.images > 0 && s.textures.decoded > 0; },
    { timeout: 30000, message: 'a picture drawn, not only its blur' }).toBe(true);
}

/** A point on the canvas (page coordinates) at the centre of an image node. */
async function centreOf(page: Page, hash: string): Promise<{ x: number; y: number }> {
  return page.evaluate((h) => {
    const v = window.__miref!.viewer!;
    const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
    for (const n of v.player.scene.nodes.values()) {
      const c = n.content as { op?: number; source?: string; width?: number; height?: number } | null;
      if (c?.op === 4 && c.source === h) {
        const w = n.world;
        const cx = (c.width ?? 0) / 2, cy = (c.height ?? 0) / 2;
        return { x: rect.left + w[0] * cx + w[2] * cy + w[4], y: rect.top + w[1] * cx + w[3] * cy + w[5] };
      }
    }
    throw new Error(`no node for ${h}`);
  }, hash);
}

/** Synthetic touch pointers on the canvas (WebKit has no multi-touch input API in Playwright). */
async function touchPointers(page: Page, steps: { type: string; id: number; x: number; y: number; wait?: number }[]) {
  await page.evaluate(async (list) => {
    const el = window.__miref!.viewer!.root.querySelector('.miref-canvas')!;
    for (const s of list) {
      el.dispatchEvent(new PointerEvent(s.type, {
        pointerId: s.id, pointerType: 'touch', isPrimary: s.id === 1, clientX: s.x, clientY: s.y,
        button: 0, buttons: s.type === 'pointerup' ? 0 : 1, bubbles: true, cancelable: true,
      }));
      // Gesture timing, not a wait for a result: the gap between a tap's down and up (or two taps) is the input.
      if (s.wait) await new Promise((r) => setTimeout(r, s.wait));
    }
  }, steps);
}

async function pinchOut(page: Page, cx: number, cy: number, browserName: string): Promise<void> {
  if (browserName === 'chromium') {
    const cdp = await page.context().newCDPSession(page);
    const pts = (half: number) => [{ x: cx - half, y: cy, id: 1 }, { x: cx + half, y: cy, id: 2 }];
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [pts(40)[0]] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: pts(40) });
    for (let i = 1; i <= 10; i++) {
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: pts(40 + 8 * i) });
    }
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await cdp.detach();
    return;
  }
  const steps: { type: string; id: number; x: number; y: number }[] = [
    { type: 'pointerdown', id: 1, x: cx - 40, y: cy }, { type: 'pointerdown', id: 2, x: cx + 40, y: cy },
  ];
  for (let i = 1; i <= 10; i++) {
    steps.push({ type: 'pointermove', id: 1, x: cx - 40 - 8 * i, y: cy }, { type: 'pointermove', id: 2, x: cx + 40 + 8 * i, y: cy });
  }
  steps.push({ type: 'pointerup', id: 2, x: cx + 120, y: cy }, { type: 'pointerup', id: 1, x: cx - 120, y: cy });
  await touchPointers(page, steps);
}

// ---------------------------------------------------------------- first-load metrics

const DIST = process.env.MIREF_E2E_DIST ?? '';
const brotliCache = new Map<string, number>();
function brotliSize(path: string): number {
  let n = brotliCache.get(path);
  if (n === undefined) {
    // Quality 9, not 11: the debug wasm is ~40 MB and q11 takes minutes. q11 is a few % smaller.
    n = brotliCompressSync(readFileSync(path), { params: { [constants.BROTLI_PARAM_QUALITY]: 9 } }).length;
    brotliCache.set(path, n);
  }
  return n;
}

/** Records the paint time from navigation start (set by an init script watching `data-painted`). */
async function watchPaint(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const w = window as unknown as { __mirefPaintAt?: number };
    new MutationObserver((_, obs) => {
      const el = document.querySelector('.miref-viewer');
      if (el?.getAttribute('data-painted') === 'true') { w.__mirefPaintAt = performance.now(); obs.disconnect(); }
    }).observe(document, { subtree: true, attributes: true, attributeFilter: ['data-painted'] });
  });
}

async function recordFirstLoad(page: Page, info: TestInfo): Promise<void> {
  const m = await page.evaluate(() => {
    const paintAt = (window as unknown as { __mirefPaintAt?: number }).__mirefPaintAt ?? -1;
    const res = performance.getEntriesByType('resource') as PerformanceResourceTiming[];
    const loaded = res.filter((r) => r.startTime <= paintAt && new URL(r.name).origin === location.origin)
      .map((r) => ({ path: new URL(r.name).pathname, bytes: r.encodedBodySize || r.transferSize }));
    const nav = performance.getEntriesByType('navigation')[0] as PerformanceNavigationTiming | undefined;
    return { paintAt, loaded, html: nav?.encodedBodySize ?? 0 };
  });
  const code = m.loaded.filter((r) => /\.(wasm|js|css)$/.test(r.path));
  const raw = code.reduce((a, r) => a + r.bytes, 0);
  let br = 0;
  for (const r of code) {
    const file = join(DIST, r.path);
    if (DIST && existsSync(file)) br += brotliSize(file);
  }
  const wasm = code.filter((r) => r.path.endsWith('.wasm')).reduce((a, r) => a + r.bytes, 0);
  const row = {
    project: info.project.name, paintMs: Math.round(m.paintAt), files: code.length, rawBytes: raw, brotliBytes: br,
    wasmRawBytes: wasm, fontsBeforePaint: m.loaded.filter((r) => /\.(ttf|woff2?|otf)$/.test(r.path)).length,
  };
  info.annotations.push({ type: 'first-load', description: JSON.stringify(row) });
  if (process.env.MIREF_E2E_METRICS) appendFileSync(process.env.MIREF_E2E_METRICS, `${JSON.stringify(row)}\n`);
}

// ---------------------------------------------------------------- cases

// Also the first-load metrics row of each project (report.md), so it runs on every device project.
test('a view link shows the items, text and images, with only same-origin and relay traffic', { tag: '@device' }, async ({ page, host, relay, baseURL }, info) => {
  const origins = new Set<string>();
  page.on('request', (r) => origins.add(new URL(r.url()).origin));
  page.on('websocket', (ws) => origins.add(new URL(ws.url()).origin.replace(/^ws/, 'http')));
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(String(e)));
  const csp: string[] = [];
  page.on('console', (m) => { if (/Content Security Policy|unsafe-eval/i.test(m.text())) csp.push(m.text()); });
  await watchPaint(page);

  await openLive(page, host.link, baseURL!);
  const s = await stats(page);
  expect(s.nodes).toBeGreaterThan(10);
  expect(s.textRuns, 'text runs drawn').toBeGreaterThan(0);
  expect(s.errors).toBe(0);
  await expect(page.locator('[data-panel="topBar"]').first()).toBeVisible();
  await expect(page.locator('[data-node-id="topbar:title"] input, [data-node-id="topbar:title"]').first())
    .toBeVisible();
  await recordFirstLoad(page, info);
  // Image blobs arrive over the relay and are decoded and drawn (the engine's image decode path).
  await imagesDrawn(page, host);
  const t = (await stats(page)).textures;
  expect(t.failed).toBe(0);
  expect(t.decoded).toBeGreaterThan(0);

  const allowed = new Set([new URL(baseURL!).origin, new URL(relay.url).origin]);
  expect([...origins].filter((o) => !allowed.has(o) && o !== 'null'), 'requests outside page and relay').toEqual([]);
  expect(errors).toEqual([]);
  expect(csp).toEqual([]);
});

test('a move on the host is visible within 2 s', async ({ page, host, baseURL }) => {
  await openLive(page, host.link, baseURL!);
  const hash = await assetOf(host, 'gems.png');
  await imagesDrawn(page, host);
  const before = await imageBy(page, hash);
  const t0 = Date.now();
  await host.cmd('move gems.png 300 0');
  await expect.poll(async () => (await imageBy(page, hash)).x - before.x, { timeout: 2000, intervals: [50] })
    .toBeGreaterThan(300 * before.scale * 0.9);
  test.info().annotations.push({ type: 'move-latency-ms', description: String(Date.now() - t0) });
});

test('an approval link waits, then opens after approve', async ({ page, host, baseURL }) => {
  const url = (await host.cmd('link view approval')).url as string;
  const from = host.lines.length;
  await withCsp(page);
  await page.goto(localLink(url, baseURL!));
  await expectState(page, 'waiting');
  await expect(viewerRoot(page)).toHaveAttribute('data-painted', 'false');
  const seen = await host.waitFor((l) => l.type === 'peerSeen', 30000, 'the waiting guest', from);
  // The host has seen the guest and holds it: no access record, nothing sent. Still waiting until the owner acts.
  expect((await host.state()).guests, 'no guest before approve').toEqual([]);
  await expectState(page, 'waiting');
  await expect(viewerRoot(page)).toHaveAttribute('data-painted', 'false');
  await host.cmd(`approve ${seen.node}`);
  await expectPainted(page);
  await expectState(page, 'live');
});

test('a revoked link shows the core message', async ({ page, host, baseURL }) => {
  await host.cmd(`revoke ${host.link}`);
  await withCsp(page);
  await page.goto(localLink(host.link, baseURL!));
  await expectState(page, 'denied');
  await expect.poll(() => panelText(page)).toContain(DENIED_LINK);
  await expect(viewerRoot(page)).toHaveAttribute('data-painted', 'false');
});

test('a wrong secret shows the core message', async ({ page, host, baseURL }) => {
  const wrong = host.link.replace(/([#&]s=)([0-9a-f]+)/, (_, k: string, s: string) => k + '0'.repeat(s.length));
  expect(wrong).not.toBe(host.link);
  await withCsp(page);
  await page.goto(localLink(wrong, baseURL!));
  await expectState(page, 'denied');
  await expect.poll(() => panelText(page)).toContain(DENIED_LINK);
  await expect(viewerRoot(page)).toHaveAttribute('data-painted', 'false');
});

test('remove-guest closes the view', async ({ page, host, baseURL }) => {
  await openLive(page, host.link, baseURL!);
  const st = await host.state();
  expect(st.guests).toHaveLength(1);
  await host.cmd(`remove-guest ${st.guests[0].node}`);
  await expectState(page, 'denied');
  await expect.poll(() => panelText(page)).toContain(REMOVED);
  // The board is closed: its panels are gone and a host move no longer reaches the page.
  await expect(page.locator('[data-panel="camera"]')).toHaveCount(0);
  await expect(page.locator('[data-panel="pages"]')).toHaveCount(0);
});

test('after a relay restart the viewer is live again within 15 s', async ({ page, host, relay, baseURL }) => {
  await openLive(page, host.link, baseURL!);
  const hash = await assetOf(host, 'gems.png');
  await imagesDrawn(page, host);
  const before = (await imageBy(page, hash)).x;
  await relay.restart();
  const t0 = Date.now();
  // Live again = a host edit reaches the viewer. Nudge once a second until one arrives (each try waits up to 1 s for
  // the move on the page).
  await expect(async () => {
    await host.cmd('move gems.png 50 0');
    await expect.poll(async () => (await imageBy(page, hash)).x, { timeout: 1000, intervals: [50] }).not.toBe(before);
  }, 'a host move after the relay restart reaches the viewer').toPass({ timeout: 15000, intervals: [0] });
  const took = Date.now() - t0;
  test.info().annotations.push({ type: 'relay-restart-live-ms', description: String(took) });
  expect(took).toBeLessThan(15000);
  await expectState(page, 'live');
});

// IndexedDB is where the Safari engines differ most (storage, Blob handling), so also on webkit and iPhone 15.
test('reload paints the cached board before the peer answers', { tag: ['@webkit', '@iphone'] }, async ({ page, host, baseURL }) => {
  await openLive(page, host.link, baseURL!);
  await imagesDrawn(page, host);
  const before = (await images(page)).length;
  // Every blob downloaded (imagesDrawn only waits for the first texture), so the store can have them all.
  await expect.poll(async () => (await stats(page)).textures.missing, { timeout: 30000 }).toBe(0);
  // The stores write behind: hand the document to IndexedDB now, and wait until every image blob is committed.
  const assets = new Set((await host.state()).items.filter((i: { asset: string | null }) => i.asset).map((i: { asset: string }) => i.asset));
  await page.evaluate(() => window.__miref!.viewer!.platform.files.flush());
  await expect.poll(() => page.evaluate(() => new Promise<number>((done, fail) => {
    const open = indexedDB.open('miref-web');
    open.onerror = () => fail(open.error);
    open.onsuccess = () => {
      const db = open.result;
      const count = db.transaction('blobs', 'readonly').objectStore('blobs').count();
      count.onsuccess = () => { db.close(); done(count.result); };
      count.onerror = () => { db.close(); fail(count.error); };
    };
  })), { timeout: 15000, message: 'every image blob stored in IndexedDB' }).toBeGreaterThanOrEqual(assets.size);
  await host.stop(); // the peer can no longer answer
  await page.reload();
  await expectPainted(page, 30000);
  expect(await viewerRoot(page).getAttribute('data-state')).not.toBe('live');
  await expect.poll(async () => (await images(page)).length).toBe(before);
  await expect.poll(async () => (await stats(page)).images, { timeout: 15000 }).toBeGreaterThan(0);
  // Originals come from the local store even though the core has not named the board yet (no peer).
  expect((await stats(page)).textures.missing).toBe(0);
});

test('two viewers at once', async ({ page, browser, host, baseURL }, info) => {
  const { viewport, userAgent, deviceScaleFactor, isMobile, hasTouch } = info.project.use;
  const second = await browser.newContext({ viewport, userAgent, deviceScaleFactor, isMobile, hasTouch });
  try {
    const page2 = await second.newPage();
    await openLive(page, host.link, baseURL!);
    await openLive(page2, host.link, baseURL!);
    await expect.poll(async () => (await host.state()).peers.length).toBe(2);
    const hash = await assetOf(host, 'gems.png');
    await imagesDrawn(page, host);
    await imagesDrawn(page2, host);
    const a = (await imageBy(page, hash)).x;
    const b = (await imageBy(page2, hash)).x;
    await host.cmd('move gems.png 200 0');
    await expect.poll(async () => (await imageBy(page, hash)).x, { timeout: 2000, intervals: [50] }).not.toBe(a);
    await expect.poll(async () => (await imageBy(page2, hash)).x, { timeout: 2000, intervals: [50] }).not.toBe(b);
  } finally {
    await second.close();
  }
});

// Touch phones: iPhone 15 drives synthetic touch PointerEvents (WebKit), Pixel 7 real CDP touches (Chromium). The iPad
// takes the same WebKit path as the iPhone.
test('pinch and double tap zoom on touch devices', { tag: ['@no-chromium', '@iphone', '@pixel'] }, async ({ page, host, baseURL, browserName }) => {
  await openLive(page, host.link, baseURL!);
  await imagesDrawn(page, host);
  const hash = await assetOf(host, 'Moonlit ghost galleon keyframe — base game backdrop');
  const rect = (await page.locator('.miref-canvas').boundingBox())!;
  const s0 = (await imageBy(page, hash)).scale;
  await pinchOut(page, rect.x + rect.width / 2, rect.y + rect.height / 2, browserName);
  await expect.poll(async () => (await imageBy(page, hash)).scale / s0, { message: 'pinch zooms in' })
    .toBeGreaterThan(1.3);
  // The pinch zoom has come to rest before the double tap measures from it.
  const s1 = await settled(page, async () => (await imageBy(page, hash)).scale, 'zoom at rest after the pinch');
  const p = await centreOf(page, hash);
  const pt = (type: string, wait?: number) => ({ type, id: 7, x: p.x, y: p.y, wait });
  await touchPointers(page, [pt('pointerdown', 40), pt('pointerup', 80), pt('pointerdown', 40), pt('pointerup')]);
  await expect.poll(async () => {
    const b = await imageBy(page, hash);
    return Math.abs(b.scale / s1 - 1) > 0.05;
  }, { message: 'double tap changes the zoom' }).toBe(true);
});

test('slideshow next and previous', async ({ page, host, baseURL }) => {
  // No touch path yet: the top bar's menu opens mainMenu, which step 1 does not mount. Alt+S is the core's shortcut.
  await openLive(page, host.link, baseURL!);
  await imagesDrawn(page, host);
  await page.locator('.miref-canvas').click({ position: { x: 5, y: 5 } }).catch(() => {});
  await page.keyboard.press('Alt+s');
  const counter = page.locator('[data-node-id="slideshow:counter"]');
  await expect(counter).toBeVisible();
  const first = (await counter.innerText()).trim();
  const total = first.split(/\D+/).filter(Boolean).map(Number);
  expect(total[0]).toBe(1);
  await page.locator('[data-node-id="slideshow:next"]').click();
  await expect(counter).toHaveText(first.replace(/^1/, '2'));
  await page.locator('[data-node-id="slideshow:prev"]').click();
  await expect(counter).toHaveText(first);
  await page.locator('[data-node-id="slideshow:prev"]').click();
  await expect(counter).not.toHaveText(first); // wraps to the last slide
});

// (Folds tests/canvas's copy of this test, which ran the same checks on a harness page on five projects.)
// Two fresh pages load at once (the host serves two viewers): reloading one page with ?debug=canvas took twice as
// long as a first load.
test('canvas debug panel appears only with ?debug=canvas and Copy yields valid JSON', async ({ page, host, baseURL, browser }) => {
  // Without ?debug=canvas: no diagnostic panel exists.
  const plainContext = await browser.newContext();
  const plain = await plainContext.newPage();
  const plainLoaded = openLive(plain, host.link, baseURL!);

  // With ?debug=canvas before the fragment: panel renders above chrome and Copy produces valid JSON.
  await page.addInitScript(() => {
    const w = window as unknown as { __copiedText?: string };
    const fakeClip = {
      writeText: async (text: string) => { w.__copiedText = text; },
    };
    try {
      Object.defineProperty(navigator, 'clipboard', { value: fakeClip, configurable: true });
    } catch {
      try { Object.defineProperty(Navigator.prototype, 'clipboard', { value: fakeClip, configurable: true }); } catch {}
    }
    const origExec = document.execCommand?.bind(document);
    document.execCommand = (cmd: string, showUI?: boolean, value?: string) => {
      if (cmd === 'copy') {
        const active = document.activeElement as HTMLTextAreaElement | null;
        if (active && typeof active.value === 'string') w.__copiedText = active.value;
      }
      return origExec ? origExec(cmd, showUI, value) : true;
    };
  });
  const base = localLink(host.link, baseURL!);
  const hashAt = base.indexOf('#');
  const debugUrl = hashAt >= 0 ? `${base.slice(0, hashAt)}?debug=canvas${base.slice(hashAt)}` : `${base}?debug=canvas`;
  await withCsp(page);
  await page.goto(debugUrl);
  await expectPainted(page);
  await expectState(page, 'live');
  await plainLoaded;
  await expect(plain.locator('[data-miref-canvas-debug="panel"]')).toHaveCount(0);
  await plainContext.close();

  const panel = page.locator('[data-miref-canvas-debug="panel"]');
  await expect(panel).toBeVisible();
  // Over the chrome but never in the way: touches outside its card go through, the card sits at the top.
  expect(await panel.evaluate((el) => getComputedStyle(el).pointerEvents)).toBe('none');
  expect((await panel.locator('[data-debug-card]').boundingBox())!.y).toBeLessThan(80);
  const body = panel.locator('[data-debug-body]');
  await expect(body).toBeVisible();
  await panel.locator('[data-debug-toggle]').click();
  await expect(body).toBeHidden();
  await panel.locator('[data-debug-toggle]').click();
  await expect(body).toBeVisible();

  await panel.locator('[data-debug-copy]').click();
  await expect.poll(() => page.evaluate(() => (window as unknown as { __copiedText?: string }).__copiedText ?? '')).not.toBe('');
  const raw = await page.evaluate(() => (window as unknown as { __copiedText?: string }).__copiedText!);
  const parsed = JSON.parse(raw) as {
    counters: { textMasksMade: number; textRunsDrawn: number; maxTextureSize: number; ua: string; textNullByReason: Record<string, number> };
    missingRuns: unknown[];
    events: { tag: string }[];
  };
  // Distance-field text (SDF) draws glyph quads and makes no per-run masks: either counter proves text was drawn.
  expect(parsed.counters.textMasksMade + parsed.counters.textRunsDrawn).toBeGreaterThan(0);
  expect(parsed.counters.maxTextureSize).toBeGreaterThan(0);
  expect(parsed.counters.ua.length).toBeGreaterThan(0);
  expect(typeof parsed.counters.textNullByReason['empty-cached']).toBe('number');
  expect(Array.isArray(parsed.missingRuns)).toBe(true);
  expect(Array.isArray((parsed as { freshUploadGlErrors?: unknown }).freshUploadGlErrors)).toBe(true);
  // The ring buffer keeps the last events only, so a busy page may have pushed `player:init` out.
  expect(parsed.events.length).toBeGreaterThan(0);
});
