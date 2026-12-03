// Final QA (feat/markup): (1) board-open flicker: a fresh viewer opens a board with notes and images and a screenshot
// is taken back to back for the first seconds (frames saved to MIREF_QA_FRAMES, analysed by the configured flicker-analysis tool);
// (2) Cmd/Ctrl+C on an image writes image/png plus the private MiRef type in ONE clipboard item, never text/plain (clipboard.write spied, permissions granted).
import fs from 'node:fs';
import path from 'node:path';
import type { Page } from '@playwright/test';
import { makePng } from './files';
import { Host, configured, expect, localLink, openLive, test as base, withCsp } from './harness';

const test = base.extend<{ editHost: Host }>({
  editHost: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url, role: 'edit' });
    await use(host);
    await host.dispose();
  },
});
test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

const FRAMES = process.env.MIREF_QA_FRAMES ?? '';

async function drop(page: Page, name: string, b64: string, at: { x: number; y: number }): Promise<void> {
  await page.evaluate(({ name, b64, at }) => {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    const dt = new DataTransfer();
    dt.items.add(new File([bytes], name, { type: 'image/png' }));
    const canvas = window.__miref!.viewer!.root.querySelector('.miref-canvas')!;
    for (const type of ['dragenter', 'dragover', 'drop']) {
      canvas.dispatchEvent(new DragEvent(type, { dataTransfer: dt, clientX: at.x, clientY: at.y, bubbles: true, cancelable: true }));
    }
  }, { name, b64, at });
}

async function populate(page: Page, host: Host): Promise<void> {
  const vp = page.viewportSize()!;
  const o = (await page.locator('.miref-canvas').boundingBox())!;
  const count = async (kinds: string[]) => ((await host.state()).items as { kind: string }[]).filter((x) => kinds.includes(x.kind)).length;
  const t0 = await count(['text', 'note']);
  const i0 = await count(['image']);
  const note = page.locator('[data-panel="dock"] [data-node-id="dock:note"]').first();
  for (let i = 0; i < 6; i++) {
    await note.click();
    await page.mouse.click(o.x + 120 + (i % 3) * 330, o.y + 560 + Math.floor(i / 3) * 110);
    await expect(page.locator('textarea, [contenteditable="true"]').first()).toBeFocused({ timeout: 5000 });
    await page.keyboard.type(`Note ${i + 1} — the quick brown fox 🦊 jumps over ${i * 7}`);
    await page.keyboard.press('Escape');
  }
  for (let i = 0; i < 3; i++) {
    await drop(page, `pic${i}.png`, makePng(320, 200, true).toString('base64'), { x: o.x + 200 + i * 300, y: o.y + 250 });
  }
  await expect.poll(async () => `${(await count(['text', 'note'])) - t0}/${(await count(['image'])) - i0}`, { timeout: 60000 }).toBe('6/3');
}

test('board open does not blink: frames every ~50 ms for 4 s', async ({ page, browser, editHost, baseURL }) => {
  test.skip(!FRAMES, 'MIREF_QA_FRAMES not set');
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await populate(page, editHost);

  const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 }, deviceScaleFactor: 1 });
  const fresh = await ctx.newPage();
  await withCsp(fresh);
  const sample = async (dir: string, start: () => Promise<unknown>): Promise<void> => {
    fs.mkdirSync(dir, { recursive: true });
    const t0 = Date.now();
    const nav = start().catch(() => {});
    let n = 0;
    while (Date.now() - t0 < 4500) {
      const t = Date.now() - t0;
      try {
        const png = await fresh.screenshot({ type: 'png' });
        fs.writeFileSync(path.join(dir, `f${String(n++).padStart(3, '0')}_${t}.png`), png);
      } catch { /* page navigating */ }
    }
    await nav;
  };
  // 1. first open (no cache); 2. reopen with the board cached.
  await sample(path.join(FRAMES, 'first'), () => fresh.goto(localLink(editHost.link, baseURL!), { waitUntil: 'commit' }));
  await sample(path.join(FRAMES, 'reload'), () => fresh.reload({ waitUntil: 'commit' }));
  await ctx.close();
});

test('copy of an image writes image/png and the private MiRef type, not text/plain', async ({ page, context, browserName, editHost, baseURL }) => {
  test.skip(browserName !== 'chromium', 'real clipboard permissions are Chromium-only');
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await page.addInitScript(() => {
    const w = window as unknown as { __clipWrites: string[][] };
    w.__clipWrites = [];
    const orig = navigator.clipboard.write.bind(navigator.clipboard);
    const ow = navigator.clipboard.writeText.bind(navigator.clipboard);
    navigator.clipboard.writeText = async (t: string) => { w.__clipWrites.push(['writeText:' + t.slice(0, 20)]); return ow(t); };
    navigator.clipboard.write = async (items: ClipboardItem[]) => {
      w.__clipWrites.push(items.flatMap((i) => i.types));
      return orig(items);
    };
  });
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  const o = (await page.locator('.miref-canvas').boundingBox())!;
  const at = { x: o.x + 400, y: o.y + 300 };
  const i0 = ((await editHost.state()).items as { kind: string }[]).filter((x) => x.kind === 'image').length;
  await drop(page, 'a.png', makePng(320, 200, true).toString('base64'), at);
  await expect.poll(async () => ((await editHost.state()).items as { kind: string }[]).filter((x) => x.kind === 'image').length, { timeout: 30000 }).toBe(i0 + 1);
  await page.mouse.click(at.x, at.y);
  await page.keyboard.press('Control+c');
  await expect.poll(() => page.evaluate(() => (window as unknown as { __clipWrites: string[][] }).__clipWrites.length), { timeout: 10000 }).toBeGreaterThan(0);
  const types = await page.evaluate(() => (window as unknown as { __clipWrites: string[][] }).__clipWrites[0]);
  expect(types).toEqual(expect.arrayContaining(['image/png', 'web application/x-miref+json']));
  expect(types).not.toContain('text/plain');
});
