// Group scaling toolbar wiring & final rendered frame delivery (owner 01/12), chromium only: runs against a local
// editable board fixture without starting a host or relay.
// Run with scripts/test_web_e2e.sh --project=chromium group-scale.
import { test, expect, type Page } from '@playwright/test';
import { blake3Hex, makePng } from './files';
import { expectPainted, images, settled } from './harness';

interface DrawnBox { x: number; y: number; w: number; h: number }

const selectionBox = async (page: Page): Promise<DrawnBox | null> => {
  const r = await page.locator('.miref-canvas').boundingBox();
  const b = await page.evaluate(() => {
    const raw = window.__miref!.viewer!.app.overlay();
    return raw ? (JSON.parse(raw).selectionBox as number[] | null) : null;
  });
  return b ? { x: r!.x + b[0], y: r!.y + b[1], w: b[2], h: b[3] } : null;
};

const drawnImage = (page: Page, hash: string): Promise<DrawnBox> =>
  page.evaluate((h) => {
    const v = window.__miref!.viewer!;
    const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
    for (const n of v.player.scene.nodes.values()) {
      const c = n.content as { op?: number; source?: string; width?: number; height?: number } | null;
      if (c?.op === 4 && c.source === h) {
        const w = n.world;
        const cw = c.width ?? 0, ch = c.height ?? 0;
        const sx = Math.hypot(w[0], w[1]), sy = Math.hypot(w[2], w[3]);
        return {
          x: rect.left + w[0] * cw / 2 + w[2] * ch / 2 + w[4],
          y: rect.top + w[1] * cw / 2 + w[3] * ch / 2 + w[5],
          w: sx * cw,
          h: sy * ch,
        };
      }
    }
    throw new Error(`no node for ${h}`);
  }, hash);

async function openLocalBoard(page: Page, boardId: string): Promise<[string, string]> {
  const pngA = makePng(320, 200);
  const pngB = makePng(260, 200);
  const hashA = blake3Hex(pngA);
  const hashB = blake3Hex(pngB);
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
  await expect.poll(async () => {
    const have = new Set((await images(page)).map((x) => x.source));
    return have.has(hashA) && have.has(hashB);
  }, { timeout: 15000, message: 'both fixture images rendered' }).toBe(true);
  return [hashA, hashB];
}

test('selection toolbar groups two images and dragging a group side handle delivers the scaled frame', async ({ page }) => {
  const [hashA, hashB] = await openLocalBoard(page, 'local-group-scale');
  await expect(page.locator('[data-panel="dock"]').first()).toBeVisible();

  const a0 = await settled(page, () => drawnImage(page, hashA), 'first image at rest');
  const b0 = await settled(page, () => drawnImage(page, hashB), 'second image at rest');

  await page.mouse.click(a0.x, a0.y, { delay: 40 });
  const single = (await settled(page, () => selectionBox(page), 'first image selected'))!;
  await page.keyboard.down('Shift');
  await page.mouse.click(b0.x, b0.y, { delay: 40 });
  await page.keyboard.up('Shift');
  await expect.poll(async () => (await selectionBox(page))?.w ?? 0, { message: 'both images selected' })
    .toBeGreaterThan(single.w * 1.2);

  // Toolbar wiring: Action::Group replaces sel:group with sel:ungroup.
  const bar = (id: string) => page.locator(`[data-panel="selection"] [data-node-id="${id}"]`).first();
  await bar('sel:group').click();
  await expect(bar('sel:ungroup'), 'the two images form one group').toBeVisible();
  await expect(bar('sel:group')).toHaveCount(0);

  // The group frame is its PAD-padded background (a world constant), so its side handles can sit
  // outside the fitted view when the fixture's members are fit almost edge to edge. Zoom out until
  // the whole drawn box is reachable; then its right edge really is the group's side handle.
  const view = page.viewportSize()!;
  for (let step = 0; step < 12; step++) {
    const b = (await settled(page, () => selectionBox(page), 'group box in view'))!;
    if (b.x >= 0 && b.y >= 0 && b.x + b.w <= view.width && b.y + b.h <= view.height) break;
    await page.getByRole('button', { name: 'Zoom out' }).click();
  }
  // Resting frames at the zoomed camera: the delivered scale is measured against these.
  const rested = await settled(
    page,
    async () => ({ a: await drawnImage(page, hashA), b: await drawnImage(page, hashB) }),
    'both images at rest at the zoomed camera',
  );
  const box = (await settled(page, () => selectionBox(page), 'group box at rest'))!;
  const from = { x: box.x + box.w, y: box.y + box.h / 2 };
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 8; i++) await page.mouse.move(from.x + (box.w * 0.25 * i) / 8, from.y);
  await page.mouse.up();

  // Final rendered frame delivered: both drawn image nodes grew by the same uniform factor.
  const after = await settled(
    page,
    async () => ({ a: await drawnImage(page, hashA), b: await drawnImage(page, hashB) }),
    'scaled group rendered frame settles',
  );
  const scaleA = after.a.w / rested.a.w;
  const scaleB = after.b.w / rested.b.w;
  expect(scaleA).toBeGreaterThan(1.1);
  expect(Math.abs(scaleA - scaleB)).toBeLessThan(0.02);
  expect(after.a.w / after.a.h).toBeCloseTo(rested.a.w / rested.a.h, 2);
  expect(after.b.w / after.b.h).toBeCloseTo(rested.b.w / rested.b.h, 2);
});
