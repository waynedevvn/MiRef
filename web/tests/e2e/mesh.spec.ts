// Guest mesh: two browsers on one edit link connect to each other through the
// relay, so each sees the other in the people row, the other's cursor and the other's edits; removing a guest from
// the board drops it from the other guest too. Run with scripts/test_web_e2e.sh. Chromium only (mouse input).
import type { BrowserContext, Page } from '@playwright/test';
import { Host, configured, expect, openLive, test as base } from './harness';

const test = base.extend<{ editHost: Host }>({
  editHost: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url, role: 'edit' });
    await use(host);
    await host.dispose();
  },
});

test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

// The page names itself from the boot card (the website's /b page); the preview server has none, so every page would
// be "Guest".
async function named(context: BrowserContext, name: string): Promise<Page> {
  await context.addInitScript((n) => {
    (window as any).mirefBoot = { base: '/', build: 'e2e', askName: async () => n, hide() {}, fail() {} };
  }, name);
  return context.newPage();
}

const MESH = 15000; // the mesh forms 2-5 s after the second page joins
const jump = (page: Page, name: string) => page.locator(`[data-panel="topBar"] [aria-label="Jump to ${name}"]`);

/** Text of every text node the page draws, runs joined (a note is one node). */
function noteTexts(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    for (const n of window.__miref!.viewer!.player.scene.nodes.values()) {
      const c = n.content as { op?: number; runs?: { text: string }[] } | null;
      if (c?.op === 5 && c.runs) out.push(c.runs.map((r) => r.text).join(''));
    }
    return out;
  });
}

async function mid(page: Page, fx: number, fy: number): Promise<{ x: number; y: number }> {
  const r = (await page.locator('.miref-canvas').boundingBox())!;
  return { x: r.x + r.width * fx, y: r.y + r.height * fy };
}

/** Two guests, Ann and Bo, on the host's edit link, each showing the other in the people row. */
async function meshed(browser: import('@playwright/test').Browser, host: Host, baseURL: string) {
  const ctxA = await browser.newContext();
  const ctxB = await browser.newContext();
  const a = await named(ctxA, 'Ann');
  const b = await named(ctxB, 'Bo');
  await openLive(a, host.link, baseURL);
  await openLive(b, host.link, baseURL);
  await expect(jump(a, 'Bo')).toBeVisible({ timeout: MESH });
  await expect(jump(b, 'Ann')).toBeVisible({ timeout: MESH });
  return { a, b, close: async () => { await ctxA.close(); await ctxB.close(); } };
}

test('two guests on one edit link see each other and each other\'s edits', async ({ browser, editHost, baseURL }) => {
  const { a, b, close } = await meshed(browser, editHost, baseURL!);
  try {
    // A's pointer over the canvas draws A's cursor label on B (the owner never forwarded presence).
    const p = await mid(a, 0.5, 0.5);
    await expect(async () => {
      await a.mouse.move(p.x, p.y);
      await a.mouse.move(p.x + 20, p.y + 10);
      await expect(b.locator('.miref-ov-cursor-tag', { hasText: 'Ann' })).toBeVisible({ timeout: 500 });
    }, "Ann's cursor label on Bo's page").toPass({ timeout: 15000, intervals: [0] });

    // From here on only the direct connection can carry the edits: the owner (which would forward them) is stopped.
    await editHost.stop();

    // A adds a note and types: B shows the text.
    await a.locator('[data-panel="dock"] [data-node-id="dock:note"]').first().click();
    const at = await mid(a, 0.5, 0.6);
    await a.mouse.click(at.x, at.y);
    const sink = a.locator('textarea, [contenteditable="true"]').first();
    await expect(sink, 'the text sink has focus').toBeFocused({ timeout: 5000 });
    await a.keyboard.type('from Ann');
    await a.keyboard.press('Escape');
    await expect.poll(() => noteTexts(b), { timeout: 5000, message: "Ann's note reaches Bo" })
      .toContain('from Ann');

    // B edits the same note: A shows the change.
    const bAt = await mid(b, 0.5, 0.6);
    await b.mouse.dblclick(bAt.x, bAt.y);
    await expect(b.locator('textarea, [contenteditable="true"]').first()).toBeFocused({ timeout: 5000 });
    await b.keyboard.press('ControlOrMeta+a');
    await b.keyboard.type('from Bo');
    await b.keyboard.press('Escape');
    await expect.poll(() => noteTexts(a), { timeout: 5000, message: "Bo's edit reaches Ann" })
      .toContain('from Bo');
  } finally {
    await close();
  }
});

test('a removed guest disappears from the other guest', async ({ browser, editHost, baseURL }) => {
  const { a, b, close } = await meshed(browser, editHost, baseURL!);
  try {
    const guests = (await editHost.state()).guests as { node: string; name?: string }[];
    expect(guests, 'the record has both guests').toHaveLength(2);
    const bo = guests.find((g) => g.name === 'Bo');
    expect(bo, "Bo's guest entry").toBeTruthy();
    await editHost.cmd(`remove-guest ${bo!.node}`);
    await expect(jump(a, 'Bo'), "Ann's people row drops Bo").toHaveCount(0, { timeout: 10000 });
    await expect(b.locator('.miref-viewer')).toHaveAttribute('data-state', 'denied', { timeout: 30000 });
  } finally {
    await close();
  }
});
