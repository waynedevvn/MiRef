// gfill: a group's background fill on the web editor, end to end against a real `miref-host --role edit`.
// The fill is read from the page's scene (the rounded-rectangle node the core draws below the group); the members'
// positions from the host. Run with scripts/test_web_e2e.sh.
import type { Page } from '@playwright/test';
import { Host, configured, expect, images, frames, openLive, settled, test as base, waitTicks } from './harness';

const test = base.extend<{ editHost: Host }>({
  editHost: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url, role: 'edit' });
    await use(host);
    await host.dispose();
  },
});
test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

type Pt = { x: number; y: number };
interface Item { id: string; kind: string; x: number; y: number; rotation: number; asset: string | null }
const GROUP_FILL_ID = 0x3000_0000;
const node = (page: Page, id: string) => page.locator(`[data-node-id="${id}"]`).first();
const pace = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** The visible fill nodes of the page's scene: colour (rgba u32) and the page-space rectangle. */
async function fills(page: Page): Promise<{ colour: number; x: number; y: number; w: number; h: number }[]> {
  return page.evaluate((base) => {
    const v = window.__miref!.viewer!;
    const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
    const out: { colour: number; x: number; y: number; w: number; h: number }[] = [];
    for (const n of v.player.scene.nodes.values()) {
      if (n.id < base || n.id >= base + 0x1000 || !n.visible) continue;
      const draws = (n.content as { draws?: { fill: number; geometry: { w?: number; h?: number } }[] } | null)?.draws;
      if (!draws?.length) continue;
      const w = n.world;
      const width = draws[0].geometry.w ?? 0, height = draws[0].geometry.h ?? 0;
      out.push({ colour: draws[0].fill >>> 0, x: rect.left + w[4], y: rect.top + w[5], w: width * w[0], h: height * w[3] });
    }
    return out;
  }, GROUP_FILL_ID);
}

async function hostImages(host: Host): Promise<Item[]> {
  return ((await host.state()).items as Item[]).filter((i) => i.kind === 'image' && i.asset && i.rotation === 0);
}

async function centreOf(page: Page, hash: string): Promise<Pt> {
  await expect.poll(async () => (await images(page)).some((b) => b.source === hash), { timeout: 30000 }).toBe(true);
  return page.evaluate((h) => {
    const v = window.__miref!.viewer!;
    const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
    for (const n of v.player.scene.nodes.values()) {
      const c = n.content as { op?: number; source?: string; width?: number; height?: number } | null;
      if (c?.op === 4 && c.source === h) {
        const w = n.world, cx = (c.width ?? 0) / 2, cy = (c.height ?? 0) / 2;
        return { x: rect.left + w[0] * cx + w[2] * cy + w[4], y: rect.top + w[1] * cx + w[3] * cy + w[5] };
      }
    }
    throw new Error(`no node for ${h}`);
  }, hash);
}

async function click(page: Page, at: Pt, shift = false): Promise<void> {
  if (shift) await page.keyboard.down('Shift');
  await page.mouse.move(at.x, at.y);
  await page.mouse.down();
  await pace(40);
  await page.mouse.up();
  if (shift) await page.keyboard.up('Shift');
}

async function drag(page: Page, from: Pt, dx: number, dy: number): Promise<void> {
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  for (let i = 1; i <= 10; i++) await page.mouse.move(from.x + (dx * i) / 10, from.y + (dy * i) / 10);
  await page.mouse.up();
}

const selectionCount = (page: Page) => page.evaluate(() => {
  const raw = window.__miref!.viewer!.app.overlay();
  return raw ? (JSON.parse(raw).selectionBox ? 1 : 0) : 0;
});

test('group fill: set from the bucket, click and drag select and move the whole group, undo/redo repaint, clear', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  const mod = (await page.evaluate(() => /Mac/.test(navigator.userAgent))) ? 'Meta' : 'Control';
  const unique = new Map<string, Item>();
  for (const i of await hostImages(editHost)) if (!unique.has(i.asset!)) unique.set(i.asset!, i);
  // The demo board opens zoomed out to fit: zoom in on the first plates so they are big enough to click.
  const first = [...unique.values()].slice(0, 2);
  const gap = async () => Math.abs((await centreOf(page, first[1].asset!)).x - (await centreOf(page, first[0].asset!)).x);
  const start = await centreOf(page, first[0].asset!);
  await page.mouse.move(10, start.y); // zoom about the left edge so the plates open out to the right, clear of the left rail
  await page.keyboard.down('Control');
  await page.mouse.wheel(0, -600);
  await page.keyboard.up('Control');
  await expect.poll(gap, { message: 'the board zoomed in' }).toBeGreaterThan(200);
  await settled(page, () => centreOf(page, first[0].asset!), 'the zoom comes to rest');
  const view = await page.evaluate(() => { const r = window.__miref!.viewer!.root.querySelector('.miref-canvas')!.getBoundingClientRect(); return { l: r.left, t: r.top, r: r.right, b: r.bottom }; });
  const members: Item[] = [];
  for (const i of unique.values()) {
    const c = await centreOf(page, i.asset!);
    if (c.x < view.l + 120 || c.x > view.r - 40 || c.y < view.t + 80 || c.y > view.b - 40) continue;
    await click(page, c);
    await frames(page, 4);
    // Keep only plates a click selects: one is locked (the click takes the frame behind it), another may be covered.
    const box = await page.evaluate(() => JSON.parse(window.__miref!.viewer!.app.overlay() ?? '{}').selectionBox as number[] | null);
    if (box && Math.hypot(view.l + box[0] + box[2] / 2 - c.x, view.t + box[1] + box[3] / 2 - c.y) < 2) members.push(i);
    await page.keyboard.press('Escape');
    await frames(page, 4);
    if (members.length === 3) break;
  }
  expect(members.length, 'three distinct demo images are on screen').toBe(3);

  // Group the three images, lowest first: the floating selection bar sits under the selection and would cover a lower plate.
  members.sort((a, b) => b.y - a.y);
  await pace(700); // the plate just tried may come first: its next click must not make a double-click, which zooms
  await click(page, await centreOf(page, members[0].asset!));
  for (const [n, m] of members.slice(1).entries()) {
    await click(page, await centreOf(page, m.asset!), true);
    await expect(node(page, 'sel:count'), `${n + 2} images selected`).toContainText(`${n + 2} selected`);
  }
  await page.keyboard.press(`${mod}+g`);
  await expect(node(page, 'sel:ungroup')).toBeVisible();
  // A new group starts with PureRef's default group colour (no colour picked yet on a fresh profile).
  await expect.poll(() => fills(page).then((f) => f.map((x) => x.colour)), { message: 'a new group gets the PureRef default fill' }).toEqual([0x171717ff]);

  // Set a fill from the bucket.
  await node(page, 'sel:color:group:trigger').click();
  await page.evaluate(() => window.__miref!.viewer!.app.ui('selection', 'sel:color:group:hex', '#336699'));
  await expect.poll(() => fills(page).then((f) => f.map((x) => x.colour)), { message: 'the fill is drawn' }).toEqual([0x336699ff]);
  // The fill is laid out from its members' bounds, which settle a frame after the colour lands.
  await expect.poll(() => fills(page).then((f) => f[0]?.w ?? 0), { message: 'the fill has a size' }).toBeGreaterThan(0);
  const [fill] = await fills(page);

  // Click the exposed fill (its top-left padding corner, outside every member) with nothing selected: the whole group.
  await page.keyboard.press('Escape'); // closes the colour picker
  await page.keyboard.press('Escape'); // clears the selection
  await expect(node(page, 'sel:ungroup')).toHaveCount(0);
  const edge: Pt = { x: fill.x + 3, y: fill.y + fill.h / 2 }; // inside the padding strip left of the members
  await click(page, edge);
  await expect(node(page, 'sel:ungroup'), 'the whole group is selected').toBeVisible();
  await expect(node(page, 'sel:count')).toContainText('3');

  // Drag the fill: every member moves.
  const before = new Map((await hostImages(editHost)).map((i) => [i.id, i]));
  await page.keyboard.press('Escape');
  await expect(node(page, 'sel:ungroup')).toHaveCount(0);
  await drag(page, edge, 60, 40);
  await expect.poll(async () => {
    const now = await hostImages(editHost);
    return members.every((m) => {
      const a = before.get(m.id)!, b = now.find((i) => i.id === m.id)!;
      return Math.hypot(b.x - a.x, b.y - a.y) > 5;
    });
  }, { timeout: 15000, message: 'all members moved on the host' }).toBe(true);
  const afterDrag = (await fills(page))[0];
  expect(Math.hypot(afterDrag.x - fill.x, afterDrag.y - fill.y), 'the fill followed').toBeGreaterThan(5);

  // Undo moves it back, redo forward; undo past the pick restores the default fill, redo repaints the pick.
  await page.keyboard.press(`${mod}+z`);
  await expect.poll(async () => { const f = (await fills(page))[0]; return f ? Math.hypot(f.x - fill.x, f.y - fill.y) : 999; }).toBeLessThan(2);
  await page.keyboard.press(`${mod}+z`);
  await expect.poll(() => fills(page).then((f) => f.map((x) => x.colour)), { message: 'undo goes back to the default fill' }).toEqual([0x171717ff]);
  await page.keyboard.press(`${mod}+Shift+z`);
  await expect.poll(() => fills(page).then((f) => f.map((x) => x.colour)), { message: 'redo repaints the fill' }).toEqual([0x336699ff]);

  // Clear the fill.
  await click(page, await centreOf(page, members[0].asset!));
  await expect(node(page, 'sel:ungroup')).toBeVisible();
  await node(page, 'sel:color:group:trigger').click();
  await page.evaluate(() => window.__miref!.viewer!.app.ui('selection', 'sel:color:group:hex', ''));
  await expect.poll(() => fills(page).then((f) => f.length), { message: 'the fill is cleared' }).toBe(0);
  await waitTicks(page, 1);
  void selectionCount;
});
