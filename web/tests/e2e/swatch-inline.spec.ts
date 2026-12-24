import { Host, configured, expect, openLive, test } from './harness';

test.skip(!configured, 'Run with scripts/test_web_e2e.sh');

test('swatch hex and label edit in place and undo one step each', async ({ page, relay, baseURL }) => {
  const host = await Host.start({ relay: relay.url, role: 'edit' });
  try {
    await page.setViewportSize({ width: 1280, height: 800 });
    await openLive(page, host.link, baseURL!);
    const canvas = (await page.locator('.miref-canvas').boundingBox())!;
    const at = { x: canvas.x + canvas.width * 0.58, y: canvas.y + canvas.height * 0.5 };
    type BoardItem = { id: string; kind: string; name: string; fill: string; width: number; height: number; fontSize: number };
    const items = async () => (await host.state()).items as BoardItem[];
    const before = new Set((await items()).map((item) => item.id));
    const swatch = async () => (await items()).find((item) => item.kind === 'swatch' && !before.has(item.id));
    const sink = page.locator('textarea[data-miref-text-sink]');

    await page.locator('[data-node-id="dock:swatch"]').first().click();
    await page.mouse.click(at.x, at.y);
    await expect.poll(swatch).toBeTruthy();
    const start = (await swatch())!;

    // The swatch is centred on the click; its footer rows sit below the colour band (see `text::swatch_rows`).
    const zoom = 240 / start.width;
    const k = start.fontSize / 9.5;
    const band = (start.height * 46) / 82.9;
    const row = (local: number) => at.y + (local - start.height / 2) * zoom;
    const hexY = row(band + 5 * k + 5.85 * k);
    const labelY = row(band + 18 * k + 0.65 * start.fontSize);

    await page.mouse.dblclick(at.x, hexY);
    await expect(sink).toBeFocused();
    await sink.fill('f80');
    await sink.press('Enter');
    await expect.poll(async () => (await swatch())?.fill).toBe('#ff8800');

    await page.mouse.dblclick(at.x, labelY);
    await expect(sink).toBeFocused();
    await sink.fill('Sea');
    await sink.press('Enter');
    await expect.poll(async () => (await swatch())?.name).toBe('Sea');

    // An invalid hex reverts on commit.
    await page.mouse.dblclick(at.x, hexY);
    await sink.fill('#12');
    await sink.press('Enter');
    await expect.poll(async () => (await swatch())?.fill).toBe('#ff8800');

    const mod = await page.evaluate(() => /Mac|iPhone|iPad|iPod/.test(navigator.userAgent) ? 'Meta' : 'Control');
    await page.keyboard.press(`${mod}+z`);
    await expect.poll(async () => (await swatch())?.name).toBe(start.name);
    await page.keyboard.press(`${mod}+z`);
    await expect.poll(async () => (await swatch())?.fill).toBe(start.fill);
  } finally {
    await host.dispose();
  }
});
