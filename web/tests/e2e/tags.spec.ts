import { mkdir } from 'node:fs/promises';
import path from 'node:path';
import type { Page } from '@playwright/test';
import { Host, configured, expect, frames, openLive, test } from './harness';

test.skip(!configured, 'Run with scripts/test_web_e2e.sh');

const node = (page: Page, id: string) => page.locator(`[data-node-id="${id}"]`).first();

async function chooseShape(page: Page, name: string) {
  await node(page, 'sel:tag-shape:trigger').click();
  await node(page, `sel:tag-shape:${name}`).click();
}

function paint(page: Page, label: string) {
  return page.evaluate((text) => {
    const nodes = window.__miref!.viewer!.player.scene.nodes;
    for (const item of nodes.values()) {
      if (item.content?.op !== 5 || !item.content.runs.some((run) => run.text === text)) continue;
      const body = nodes.get(item.parent)?.content;
      if (body?.op === 3) return body.draws.map(({ geometry, fill, stroke }) => [geometry.tag, fill, stroke]);
    }
    return null;
  }, label);
}

test('tag edits, shape and colour commit independently and undo', async ({ page, relay, baseURL }) => {
  const host = await Host.start({ relay: relay.url, role: 'edit' });
  try {
    await page.setViewportSize({ width: 1280, height: 800 });
    await openLive(page, host.link, baseURL!);
    const canvas = (await page.locator('.miref-canvas').boundingBox())!;
    const at = { x: canvas.x + canvas.width * 0.58, y: canvas.y + canvas.height * 0.64 };
    type BoardItem = { id: string; kind: string; text: string };
    const items = async () => (await host.state()).items as BoardItem[];
    const before = new Set((await items()).map((item) => item.id));
    const tag = async () => (await items()).find((item) => item.kind === 'chip' && !before.has(item.id))?.text;
    const sink = page.locator('textarea[data-miref-text-sink]');
    const shape = node(page, 'sel:tag-shape:trigger');
    const shots = process.env.MIREF_TAG_SHOTS;
    const shot = async (name: string) => {
      if (!shots) return;
      await mkdir(shots, { recursive: true });
      await page.mouse.click(canvas.x + canvas.width * 0.94, canvas.y + canvas.height * 0.86);
      await expect(shape).not.toBeVisible();
      await expect.poll(() => page.evaluate(() => {
        const stats = window.__miref!.viewer!.player.stats();
        return stats.textRuns > 0 && !stats.textPending;
      })).toBe(true);
      await frames(page);
      await page.screenshot({ path: path.join(shots, `tag-${name}.png`), clip: { x: at.x - 130, y: at.y - 50, width: 260, height: 100 } });
      await page.mouse.click(at.x, at.y);
      await expect(shape).toBeVisible();
    };

    await node(page, 'dock:chip').click();
    await page.mouse.click(at.x, at.y);
    await expect.poll(tag).toBe('#tag');
    await expect(shape).toBeVisible();
    await expect.poll(() => paint(page, '#tag')).not.toBeNull();
    const pill = await paint(page, '#tag');
    await shot('pill');

    await page.mouse.dblclick(at.x, at.y);
    await expect(sink).toBeFocused();
    await sink.fill('discard this');
    await sink.press('Escape');
    await expect(sink).not.toBeFocused();
    await expect.poll(() => paint(page, '#tag')).toEqual(pill);
    expect(await tag()).toBe('#tag');

    await page.keyboard.press('Enter');
    await expect(sink).toBeFocused();
    await sink.fill('#lighting');
    await sink.press('Enter');
    await expect.poll(tag).toBe('#lighting');

    await page.mouse.click(at.x, at.y, { button: 'right' });
    await expect(node(page, 'ctx:edit')).toHaveText(/Edit text/);
    await node(page, 'ctx:sub:tag-shape').click();
    await node(page, 'ctx:tag-shape:flag').click();
    await expect.poll(async () => (await paint(page, '#lighting'))?.[0]?.[0]).toBe(3);
    const flag = await paint(page, '#lighting');
    await shot('flag');

    await page.mouse.click(at.x, at.y, { button: 'right' });
    await node(page, 'ctx:tag-colour').click();
    await expect(node(page, 'sel:color:tag:sample')).toBeVisible();
    await node(page, 'sel:color:tag').locator('[data-swatch-value="#ffd64f"]').click();
    await expect.poll(async () => (await paint(page, '#lighting'))?.[0]?.[1]).toBe(0xffd64fff);

    const mod = await page.evaluate(() => /Mac|iPhone|iPad|iPod/.test(navigator.userAgent) ? 'Meta' : 'Control');
    await page.keyboard.press(`${mod}+z`);
    await expect.poll(() => paint(page, '#lighting')).toEqual(flag);
    await page.keyboard.press(`${mod}+z`);
    await expect.poll(() => paint(page, '#lighting')).toEqual(pill);
    await page.keyboard.press(`${mod}+z`);
    await expect.poll(tag).toBe('#tag');

    if (shots) {
      for (const name of ['label', 'dot', 'outline']) {
        await chooseShape(page, name);
        await frames(page);
        await shot(name);
      }
    }
  } finally {
    await host.dispose();
  }
});
