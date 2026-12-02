// Text UX batch (owner feedback 01/12), chromium only: Cmd/Ctrl+N text at the pointer, empty text discarded, the
// font-size dropdown, the selection highlight against its line box, and a free corner drag of an unlocked image.
// Run with scripts/test_web_e2e.sh --project=chromium text-ux.
import type { Page } from '@playwright/test';
import { Host, configured, expect, images, openLive, settled, test as base } from './harness';

const test = base.extend<{ editHost: Host }>({
  editHost: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url, role: 'edit' });
    await use(host);
    await host.dispose();
  },
});
test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

interface Item { id: string; name: string; kind: string; x: number; y: number; width: number; height: number; text: string; asset: string | null }
type Box = { x: number; y: number; w: number; h: number };
const items = async (host: Host) => (await host.state()).items as Item[];
const texts = async (host: Host) => (await items(host)).filter((i) => i.kind !== 'image' && i.text.length > 0);

async function origin(page: Page) {
  const r = await page.locator('.miref-canvas').boundingBox();
  return { x: r!.x, y: r!.y };
}
async function selectionBox(page: Page): Promise<Box | null> {
  const o = await origin(page);
  const b = await page.evaluate(() => {
    const raw = window.__miref!.viewer!.app.overlay();
    return raw ? (JSON.parse(raw).selectionBox as number[] | null) : null;
  });
  return b ? { x: o.x + b[0], y: o.y + b[1], w: b[2], h: b[3] } : null;
}
const mod = async (page: Page) => ((await page.evaluate(() => /Mac/.test(navigator.userAgent))) ? 'Meta' : 'Control');
/** Pointer over the canvas at a fraction of its size, then Mod+N: a text is created there and enters edit. */
async function newTextAt(page: Page, fx: number, fy: number) {
  const o = await origin(page);
  const vp = page.viewportSize()!;
  const at = { x: o.x + vp.width * fx, y: o.y + vp.height * fy };
  await page.mouse.move(at.x, at.y);
  await page.keyboard.press(`${await mod(page)}+n`);
  await expect(page.locator('textarea, [contenteditable="true"]').first(), 'text sink focused').toBeFocused({ timeout: 5000 });
  return at;
}
const stats = (page: Page) => page.evaluate(() => window.__miref!.viewer!.app.overlay());

test('Mod+N creates a text at the pointer and enters edit; typed text survives a click away', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  const at = await newTextAt(page, 0.6, 0.5);
  const box = (await settled(page, () => selectionBox(page), 'the new text has a box'))!;
  expect(at.x, 'pointer inside the new text horizontally').toBeGreaterThanOrEqual(box.x - 2);
  expect(at.x).toBeLessThanOrEqual(box.x + box.w + 2);
  expect(at.y, 'pointer near the new text vertically').toBeGreaterThanOrEqual(box.y - 2);
  expect(at.y).toBeLessThanOrEqual(box.y + box.h + 2);
  await page.keyboard.type('kept text');
  const o = await origin(page);
  await page.mouse.click(o.x + 40, o.y + 120); // empty canvas, away from the note
  await expect.poll(async () => (await texts(editHost)).map((i) => i.text), { timeout: 5000 }).toContain('kept text');
});

test('Mod+N then a click away with nothing typed leaves no item and Undo adds nothing', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  const before = (await items(editHost)).map((i) => i.id);
  const textsBefore = (await texts(editHost)).length;
  await newTextAt(page, 0.6, 0.5);
  const o = await origin(page);
  await page.mouse.click(o.x + 40, o.y + 120);
  await expect.poll(() => page.locator('textarea, [contenteditable="true"]').first().evaluate((e) => e === document.activeElement), { timeout: 5000 }).toBe(false);
  await page.keyboard.press(`${await mod(page)}+z`);
  const state = await page.evaluate(() => window.__miref!.viewer!.app.pending() as { unsent: boolean });
  expect(state.unsent, 'no edit left to send').toBe(false);
  expect((await items(editHost)).map((i) => i.id).sort(), 'host has exactly the old items').toEqual([...before].sort());
  expect(await texts(editHost), 'no new text item').toHaveLength(textsBefore);
});

test('font-size dropdown picks 48: the text grows, the bar keeps its width', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  await newTextAt(page, 0.5, 0.4);
  await page.keyboard.type('Size me');
  await page.keyboard.press('Escape'); // leaves editing, the text stays selected
  const bar = page.locator('[data-panel="selection"]').first();
  const stepper = bar.locator('[data-node-id="sel:font-size"]').first();
  await expect(stepper).toBeVisible();
  const barW = (await bar.boundingBox())!.width;
  const sized = async () => (await texts(editHost)).find((i) => i.text === 'Size me');
  await expect.poll(async () => Boolean(await sized()), { timeout: 5000, message: 'host has the text' }).toBe(true);
  const h0 = (await sized())!.height;
  await stepper.locator('input[role="combobox"]').click();
  const list = stepper.locator('[role="listbox"]');
  await expect(list, 'dropdown opens').toBeVisible();
  await list.locator('[data-option-value="48"]').click();
  await expect(list).toBeHidden();
  await expect.poll(async () => (await sized())!.height, { timeout: 5000, message: 'text grew' }).toBeGreaterThan(h0 + 5);
  await expect(stepper.locator('input')).toHaveValue('48');
  expect(Math.abs((await settled(page, async () => (await bar.boundingBox())!.width, 'bar settles')) - barW), 'bar width unchanged').toBeLessThanOrEqual(1);
});

test('the selection highlight of a word lies within its line box', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  await newTextAt(page, 0.4, 0.5);
  await page.keyboard.type('hello world');
  for (let i = 0; i < 5; i++) await page.keyboard.press('Shift+ArrowLeft'); // selects "world"
  const parts = await settled(page, async () => {
    const o = JSON.parse((await stats(page)) as string);
    const hl = (o.parts as { key: string; rect: number[] }[]).filter((p) => p.key.startsWith('text-sel-') && p.rect);
    const caret = (o.parts as { kind: string; rect: number[] }[]).find((p) => p.kind === 'caret');
    return hl.length && caret ? JSON.stringify({ hl: hl.map((p) => p.rect), caret: caret.rect, box: o.selectionBox }) : '';
  }, 'highlight and caret drawn');
  expect(parts).not.toBe('');
  const { hl, caret, box } = JSON.parse(parts as string) as { hl: number[][]; caret: number[]; box: number[] };
  expect(hl).toHaveLength(1); // one word on one line: one rect
  const [hx, hy, hw, hh] = hl[0];
  const [, cy, , ch] = caret;
  // The highlight is the line box: the caret of the same line lies inside it, and it stays inside the item.
  expect(cy, 'caret starts inside the highlighted line').toBeGreaterThanOrEqual(hy - 1);
  expect(cy + ch, 'caret ends inside the highlighted line').toBeLessThanOrEqual(hy + hh + 1);
  expect(hy, 'highlight top inside the item').toBeGreaterThanOrEqual(box[1] - 1);
  expect(hy + hh, 'highlight bottom inside the item').toBeLessThanOrEqual(box[1] + box[3] + 1);
  expect(hx).toBeGreaterThanOrEqual(box[0] - 1);
  expect(hx + hw).toBeLessThanOrEqual(box[0] + box[2] + 1);
  expect(hw, 'a word is wider than the caret').toBeGreaterThan(8);
});

test('a corner drag on an unlocked image changes width and height independently', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(page.locator('[data-panel="dock"]').first()).toBeVisible();
  const img = (await items(editHost)).find((i) => i.name === 'gems.png')!;
  await expect.poll(async () => (await images(page)).some((b) => b.source === img.asset), { timeout: 30000 }).toBe(true);
  const c = await settled(page, () => page.evaluate((h) => {
    const v = window.__miref!.viewer!;
    const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
    for (const n of v.player.scene.nodes.values()) {
      const k = n.content as { op?: number; source?: string; width?: number; height?: number } | null;
      if (k?.op === 4 && k.source === h) {
        const w = n.world, cx = (k.width ?? 0) / 2, cy = (k.height ?? 0) / 2;
        return `${rect.left + w[0] * cx + w[2] * cy + w[4]},${rect.top + w[1] * cx + w[3] * cy + w[5]}`;
      }
    }
    return '';
  }, img.asset), 'image at rest');
  const [px, py] = (c as string).split(',').map(Number);
  await page.mouse.move(px, py);
  await page.mouse.down();
  await new Promise((r) => setTimeout(r, 40)); // gesture pacing: a press, not a wait for a result
  await page.mouse.up();
  await expect.poll(() => selectionBox(page)).not.toBeNull();
  await page.keyboard.press('0'); // fit the selection
  await settled(page, () => selectionBox(page), 'fit at rest');
  await page.locator('[data-node-id="sel:ratio"]').first().click(); // unlock
  const b = (await settled(page, () => selectionBox(page), 'box at rest'))!;
  const start = { x: b.x + b.w, y: b.y + b.h };
  await page.mouse.move(start.x, start.y);
  await page.mouse.down();
  await page.mouse.move(start.x + 60, start.y + 5, { steps: 8 });
  await page.mouse.move(start.x + 120, start.y + 10, { steps: 8 });
  await page.mouse.up();
  await expect.poll(async () => ((await items(editHost)).find((i) => i.id === img.id)!).width, { timeout: 5000 }).toBeGreaterThan(img.width + 10);
  const after = (await items(editHost)).find((i) => i.id === img.id)!;
  expect(after.height, 'height changed too').not.toBeCloseTo(img.height, 1);
  const wGrow = after.width / img.width, hGrow = after.height / img.height;
  expect(Math.abs(wGrow - hGrow), 'free corner: the two scales differ').toBeGreaterThan(0.05);
});
