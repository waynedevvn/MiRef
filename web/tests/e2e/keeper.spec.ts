// Board keeper: the owner (`miref-host --keeper`) turns "Keep online"
// on and is stopped; pages that open the board's links (with `keeper=` for the dev-links core, spec 14.1) get the
// board, edit it and sync through the keeper alone. Run with scripts/test_web_e2e.sh. Chromium and WebKit only (mouse
// input; no device matters here), no screenshots.
import type { BrowserContext, Page } from '@playwright/test';
import {
  Host, type Keeper, expect, expectPainted, expectState, keeperConfigured, keeperLink, panelText, stats,
  test as base, viewerRoot, withCsp,
} from './harness';

const KEPT = 60000; // keep on -> every fixture image uploaded and acknowledged
const SYNC = 15000; // an edit reaching another page or the host through the keeper

interface Kept { host: Host; edit: string; view: string; kept?: string }

/**
 * An edit host on the keeper with a view link besides its first (edit) link, keeping turned on and the board kept,
 * then stopped. Both links are made before `keep on`, so keep record 1 holds them (spec 5.4) and they carry no `k=`:
 * the page derives the keep id from the ticket (spec 6.3, rule 3). `images`: also wait until every image is kept.
 * `kLink`: also an edit link made after `keep on`, so it carries `k=` (kept again once record 2 lists it).
 */
async function keptAndStopped(relay: string, keeper: Keeper, images = false, kLink = false): Promise<Kept> {
  const host = await Host.start({ relay, role: 'edit', keeper: keeper.addr });
  const view = (await host.cmd('link view')).url as string;
  await host.cmd('keep on');
  const assets = new Set(((await host.state()).items as { asset: string | null }[]).map((i) => i.asset).filter(Boolean));
  const want = images ? assets.size : 0;
  const keptNow = async (what: string) => {
    let last: unknown;
    await expect.poll(async () => {
      const s = await host.cmd('keep-state');
      last = s;
      return s.status === 'kept' && s.images >= want;
    }, { timeout: KEPT, message: what }).toBe(true)
      .catch((e: unknown) => { throw new Error(`${(e as Error).message}\nlast keep-state: ${JSON.stringify(last)}\nkeeper: ${keeper.stderr}`); });
  };
  await keptNow(`the board is kept with ${want} of its ${assets.size} images`);
  let kept: string | undefined;
  if (kLink) {
    kept = (await host.cmd('link edit')).url as string;
    expect(kept, 'a link made on a kept board carries k=').toContain('&k=');
    await keptNow('kept again with the new link listed');
  }
  await host.stop();
  return { host, edit: host.link, view, kept };
}

/** Opens a link with `keeper=` in a new browser context (its own device); resolves once the board is painted. */
type Open = (url: string) => Promise<Page>;

const test = base.extend<{ kept: Kept; open: Open }>({
  kept: async ({ relay, keeper }, use) => {
    const kept = await keptAndStopped(relay.url, keeper);
    await use(kept);
    await kept.host.dispose();
  },
  open: async ({ browser, keeper, baseURL }, use) => {
    const contexts: BrowserContext[] = [];
    await use(async (url) => {
      const context = await browser.newContext();
      contexts.push(context);
      const page = await context.newPage();
      await withCsp(page);
      await page.goto(keeperLink(url, baseURL!, keeper.addr));
      await expectPainted(page);
      // No member device online: the page is not live, but it is never left waiting (spec 12, guest table).
      await expectState(page, /^(offline|live)$/);
      return page;
    });
    for (const c of contexts) await c.close();
  },
});

test.skip(!keeperConfigured, 'IROH_RELAY / MIREF_HOST_BIN / MIREF_KEEPER_BIN not set (run scripts/test_web_e2e.sh)');

const dock = (page: Page) => page.locator('[data-panel="dock"]');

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

/** Adds a note at a canvas point (fractions of its size) and types `text` into it. */
async function addNote(page: Page, text: string, fx: number, fy: number): Promise<void> {
  await dock(page).locator('[data-node-id="dock:note"]').first().click();
  const r = (await page.locator('.miref-canvas').boundingBox())!;
  await page.mouse.click(r.x + r.width * fx, r.y + r.height * fy);
  await expect(page.locator('textarea, [contenteditable="true"]').first(), 'the text sink has focus').toBeFocused({ timeout: 5000 });
  // A new note starts with the core's placeholder text, all selected: the first keystroke replaces it.
  await page.keyboard.type(text);
  await page.keyboard.press('Escape');
}

/** Closes the page at once, as a user closing the tab: the desktop "leave?" question is answered yes. */
async function closeNow(page: Page): Promise<void> {
  page.on('dialog', (d) => void d.accept());
  await page.close({ runBeforeUnload: true });
  if (!page.isClosed()) await page.waitForEvent('close');
}

function unsent(page: Page): Promise<boolean> {
  return page.evaluate(() => window.__miref!.viewer!.app.pending().unsent);
}

async function hostTexts(host: Host): Promise<string[]> {
  return ((await host.state()).items as { text: string }[]).map((i) => i.text);
}

const GUEST_LINE = 'Owner offline';

// Plan K9 items 1 and 5: an edit link opens the kept board (items and an image drawn, never waiting, edit tools on,
// the guest line of spec 12), and an edit only the keeper confirms clears "Not synced yet" on screen.
test('owner stopped: an edit link opens the kept board with its images, and an edit gets synced', { tag: '@webkit' },
  async ({ relay, keeper, open }) => {
    const kept = await keptAndStopped(relay.url, keeper, true);
    try {
      const page = await open(kept.edit);
      await expect(viewerRoot(page)).not.toHaveAttribute('data-state', 'waiting');
      expect((await stats(page)).drawn, 'items are drawn').toBeGreaterThan(0);
      await expect.poll(async () => (await stats(page)).textures.decoded, { timeout: 30000, message: 'an image from the keeper is drawn' })
        .toBeGreaterThanOrEqual(1);
      await expect(dock(page).first(), 'the edit tools are on').toBeVisible({ timeout: SYNC });
      await expect.poll(() => panelText(page), { timeout: SYNC }).toContain(GUEST_LINE);

      await addNote(page, 'kept edit', 0.5, 0.6);
      await expect.poll(() => unsent(page), { timeout: SYNC, message: 'the keeper confirms the edit' }).toBe(false);
      await expect.poll(() => panelText(page), { timeout: SYNC }).not.toContain('Not synced yet');
    } finally {
      await kept.host.dispose();
    }
  });

test('owner stopped: two pages edit through the keeper, and the owner gets both notes back', { tag: '@webkit' },
  async ({ kept, open }) => {
    const host = kept.host;
    const a = await open(kept.edit);
    const b = await open(kept.edit);
    await expect(dock(a).first()).toBeVisible({ timeout: SYNC });
    await expect(dock(b).first()).toBeVisible({ timeout: SYNC });
    await addNote(a, 'from page A', 0.5, 0.6);
    await expect.poll(() => noteTexts(b), { timeout: SYNC, message: "A's note reaches B" }).toContain('from page A');
    await addNote(b, 'from page B', 0.3, 0.8);
    await expect.poll(() => noteTexts(a), { timeout: SYNC, message: "B's note reaches A" }).toContain('from page B');
    // Both pages go, so only the keeper can hand the notes to the owner.
    await closeNow(a);
    await closeNow(b);

    // Plan item 3: the owner comes back and catches up from the keeper (spec 8.5).
    await host.start();
    await expect.poll(() => hostTexts(host), { timeout: SYNC, message: 'the owner has both notes' })
      .toEqual(expect.arrayContaining(['from page A', 'from page B']));
  });

// keeper-perf3 (Q2 step 2): a link with `k=` opens at the keeper at once, with no member device online.
test('owner stopped: an edit link with k= opens the kept board with the edit tools on', { tag: '@webkit' },
  async ({ relay, keeper, open }) => {
    const kept = await keptAndStopped(relay.url, keeper, false, true);
    try {
      const page = await open(kept.kept!);
      expect((await stats(page)).drawn, 'items are drawn').toBeGreaterThan(0);
      await expect(dock(page).first(), 'the edit tools are on').toBeVisible({ timeout: SYNC });
    } finally {
      await kept.host.dispose();
    }
  });

test('the owner deletes the board: an open page is told, and an old link says so', { tag: '@webkit' },
  async ({ relay, keeper, browser, baseURL }) => {
    test.slow();
    const host = await Host.start({ relay: relay.url, role: 'edit', keeper: keeper.addr });
    try {
      await host.cmd('keep on');
      const link = (await host.cmd('link view')).url as string;
      await expect.poll(async () => (await host.cmd('keep-state')).status, { timeout: KEPT }).toBe('kept');
      const visit = async () => {
        const page = await (await browser.newContext()).newPage();
        await withCsp(page);
        await page.goto(keeperLink(link, baseURL!, keeper.addr));
        return page;
      };
      const open = await visit();
      await expectPainted(open);
      await expect(open.getByText(/deleted this board/)).toHaveCount(0);
      await host.cmd('keep deleted');
      await expect(open.getByText(/deleted this board/)).toBeVisible({ timeout: SYNC });
      await expectPainted(open);
      await host.stop();
      const late = await visit();
      await expect(late.getByText('This board was deleted')).toBeVisible({ timeout: SYNC });
      for (const page of [open, late]) await page.context().close();
    } finally {
      await host.dispose();
    }
  });

test('owner stopped: a view link shows the kept board with the edit tools off', { tag: '@webkit' },
  async ({ kept, open }) => {
    const page = await open(kept.view);
    expect((await stats(page)).drawn, 'items are drawn').toBeGreaterThan(0);
    await expect(dock(page), 'no edit tools').toHaveCount(0);
  });

// The page sends the note and asks "leave?"; this answers yes at once, so the last send races the closing page. A lost
// race is not a regression (the person was asked), a send that never makes it is: hence the retries, here only.
test.describe('a page closed at once', () => {
  test.describe.configure({ retries: 3 });
  test('owner stopped: a note typed right before the page closes reaches the next page', { tag: '@webkit' },
    async ({ kept, open }) => {
      const a = await open(kept.edit);
      await expect(dock(a).first()).toBeVisible({ timeout: SYNC });
      await addNote(a, 'typed then closed', 0.5, 0.6);
      await closeNow(a);
      const b = await open(kept.edit);
      await expect.poll(() => noteTexts(b), { timeout: SYNC, message: 'the note from the closed page' }).toContain('typed then closed');
    });
});
