// Focus toggle final rendered frame delivery (owner 01/12), chromium only: runs against a local editable board fixture
// without starting a host or relay.
// Run with scripts/test_web_e2e.sh --project=chromium image-focus.
import { test, expect, type Page } from '@playwright/test';
import { blake3Hex, makePng } from './files';
import { expectPainted, images, settled } from './harness';

const drawn = (page: Page, hash: string) => page.evaluate((h) => {
  const v = window.__miref!.viewer!;
  const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
  for (const n of v.player.scene.nodes.values()) {
    const c = n.content as { op?: number; source?: string; width?: number; height?: number } | null;
    if (c?.op === 4 && c.source === h) {
      const w = n.world;
      const cw = c.width ?? 0, ch = c.height ?? 0;
      return {
        x: rect.left + w[0] * cw / 2 + w[2] * ch / 2 + w[4],
        y: rect.top + w[1] * cw / 2 + w[3] * ch / 2 + w[5],
        w: Math.hypot(w[0], w[1]) * cw,
        h: Math.hypot(w[2], w[3]) * ch,
        canvas: { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, w: rect.width, h: rect.height },
      };
    }
  }
  throw new Error(`no node for ${h}`);
}, hash);

const round = (b: Awaited<ReturnType<typeof drawn>>) => [b.x, b.y, b.w, b.h].map((v) => Math.round(v * 10) / 10);

test('double-click an image delivers the focused and restored final rendered frames', async ({ page }) => {
  const pngA = makePng(320, 200);
  const pngB = makePng(260, 200);
  const hashA = blake3Hex(pngA);
  const hashB = blake3Hex(pngB);
  const boardId = 'local-image-focus';

  await page.goto('/');
  await page.waitForFunction(() => Boolean(window.__miref?.viewer?.app?.openLocalFixture), undefined, { timeout: 30000 });
  await page.evaluate(async ({ boardId, entries }) => {
    const v = window.__miref!.viewer!;
    for (const { hash, b64 } of entries) {
      const bin = atob(b64);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      v.platform.blobs.putAndForget(boardId, hash, bytes);
    }
    await v.platform.blobs.settled();
    v.app.openLocalFixture!(boardId, entries.map((e) => e.hash));
    v.input.wake();
  }, {
    boardId,
    entries: [
      { hash: hashA, b64: pngA.toString('base64') },
      { hash: hashB, b64: pngB.toString('base64') },
    ],
  });
  await expectPainted(page);
  await expect.poll(async () => (await images(page)).some((x) => x.source === hashA), { timeout: 15000 }).toBe(true);

  const before = await settled(page, () => drawn(page, hashA), 'fixture board at rest');

  await page.mouse.dblclick(before.x, before.y);
  const focused = await settled(page, () => drawn(page, hashA), 'focus animation delivers final frame');
  expect(Math.abs(focused.x - focused.canvas.x)).toBeLessThan(1.5);
  expect(Math.abs(focused.y - focused.canvas.y)).toBeLessThan(1.5);
  expect(focused.w <= focused.canvas.w && focused.h <= focused.canvas.h).toBe(true);
  expect(focused.w > focused.canvas.w * 0.9 || focused.h > focused.canvas.h * 0.9).toBe(true);
  expect(focused.w / focused.h).toBeCloseTo(before.w / before.h, 2);

  await page.mouse.dblclick(focused.x, focused.y);
  const restored = await settled(page, () => drawn(page, hashA), 'restore animation delivers final frame');
  expect(round(restored)).toEqual(round(before));

  // Idle after the animation: no frame is pulled from the core or drawn. (rAF itself keeps ticking by design: Pixi's
  // EventSystem runs Ticker.system every frame, and the harness frame counter loops; neither redraws the canvas.)
  const idle = await page.evaluate(() => new Promise<{ pulled: number; rendered: number; control: number[] }>((resolve) => {
    const v = window.__miref!.viewer!;
    const app = v.app as { takeFrames(): unknown[] };
    const player = v.player as unknown as { render(): void; requestRender(): void };
    const take = app.takeFrames, render = player.render;
    let pulls = 0, pulled = 0, rendered = 0;
    app.takeFrames = function () { pulls++; const f = take.call(this); pulled += f.length; return f; };
    player.render = function () { rendered++; render.call(this); };
    setTimeout(() => {
      const idle = { pulled, rendered };
      // Control: a wake and a render request do reach the wrapped methods, so the zeros above are real.
      v.input.wake();
      player.requestRender();
      requestAnimationFrame(() => requestAnimationFrame(() => {
        app.takeFrames = take;
        player.render = render;
        resolve({ ...idle, control: [Math.min(pulls, 1), Math.min(rendered, 1)] });
      }));
    }, 1000);
  }));
  expect(idle).toEqual({ pulled: 0, rendered: 0, control: [1, 1] });
});
