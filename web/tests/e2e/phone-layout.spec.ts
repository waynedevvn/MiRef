// Phone layout , end to end against a real
// `miref-host --role edit`: one top bar row, a control row (page chip, undo/redo, zoom chip) over one 7-slot tool bar,
// the style bar in the tool bar's place while something is selected, and one bottom line on a phone on its side.
// Every state checks: nothing wider than the screen, every chrome button at least 44 x 44, and (portrait, nothing
// selected) the board keeps at least 75 % of the screen. Set MIREF_PHONE_SHOTS=<folder> to save a PNG per state
// (opt-in, for a human to look at).
//
// Three tests:
// - the whole flow (behaviour and geometry of every state) on iPhone 15 and Pixel 7 at their own size;
// - the same flow on chromium with touch emulation at 390 x 844;
// - geometry only, every state at six phone sizes (portrait and on its side; three tests) on chromium, plus three
//   real screenshots compared with approved baselines (portrait, on its side, a sheet open; the board is hidden).
//   Geometry is exact and cheap; the baselines catch what geometry cannot (colours, icons, clipping).
//   Update them with `bash scripts/test_web_e2e.sh -g 'baseline screenshots' --update-snapshots`.
import fs from 'node:fs';
import path from 'node:path';
import type { Page, TestInfo } from '@playwright/test';
import { Host, configured, expect, frames, openLive, test as base, waitTicks } from './harness';

const test = base.extend<{ editHost: Host }>({
  editHost: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url, role: 'edit' });
    await use(host);
    await host.dispose();
  },
});

test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

const SHOTS = process.env.MIREF_PHONE_SHOTS ?? '';
const MIN_TARGET = 44;
const MIN_BOARD_SHARE = 0.75;
const CHROME = '.miref-topbar-phone, .miref-bottom-phone, .miref-popover-surface';

type Geometry = {
  vw: number;
  vh: number;
  scrollWidth: number;
  wide: string[];
  small: string[];
  boardShare: number;
};

/** Measures the phone chrome: elements past the screen edge, buttons under 44 px, and the board's share. */
async function geometry(page: Page): Promise<Geometry> {
  return page.evaluate(({ chrome, min }) => {
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const label = (el: Element) =>
      el.getAttribute('data-node-id') ?? el.getAttribute('aria-label') ?? el.className.toString().slice(0, 40);
    const shown = (el: Element) => {
      const r = el.getBoundingClientRect();
      const cs = getComputedStyle(el);
      return r.width > 0 && r.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none';
    };
    const wide: string[] = [];
    for (const el of document.querySelectorAll(`${chrome}, [data-panel]`)) {
      if (!shown(el)) continue;
      const r = el.getBoundingClientRect();
      if (r.left < -0.5 || r.right > vw + 0.5) wide.push(`${label(el)} [${Math.round(r.left)}, ${Math.round(r.right)}]`);
    }
    const small: string[] = [];
    for (const root of document.querySelectorAll(chrome)) {
      for (const el of root.querySelectorAll('button, input, [role="button"]')) {
        if (!shown(el)) continue;
        // A button scrolled out of a sideways row is not a target now.
        const r = el.getBoundingClientRect();
        if (r.right <= 0 || r.left >= vw) continue;
        if (r.width < min - 0.5 || r.height < min - 0.5) small.push(`${label(el)} ${Math.round(r.width)}x${Math.round(r.height)}`);
      }
    }
    const top = document.querySelector('.miref-topbar-phone')?.getBoundingClientRect();
    const bottom = document.querySelector('.miref-bottom-phone')?.getBoundingClientRect();
    const free = (bottom ? bottom.top : vh) - (top ? top.bottom : 0);
    return {
      vw,
      vh,
      scrollWidth: document.documentElement.scrollWidth,
      wide,
      small,
      boardShare: Math.max(0, free) / vh,
    };
  }, { chrome: CHROME, min: MIN_TARGET });
}

async function check(page: Page, info: TestInfo, state: string, boardShare = false): Promise<Geometry> {
  // Popover placement and the edge fade run in the next animation frame: measure after it.
  await frames(page);
  const g = await geometry(page);
  if (SHOTS) {
    const size = `${g.vw}x${g.vh}`;
    const project = info.project.name.replace(/[^A-Za-z0-9]+/g, '-').toLowerCase();
    fs.mkdirSync(SHOTS, { recursive: true });
    await page.screenshot({ path: path.join(SHOTS, `${project}-${size}-${state}.png`) });
  }
  info.annotations.push({ type: `board-share:${state}`, description: g.boardShare.toFixed(3) });
  expect(g.scrollWidth, `${state}: no sideways page scroll`).toBeLessThanOrEqual(g.vw);
  expect(g.wide, `${state}: nothing wider than the screen`).toEqual([]);
  expect(g.small, `${state}: every button at least ${MIN_TARGET} px`).toEqual([]);
  if (boardShare && g.vh > g.vw) {
    expect(g.boardShare, `${state}: board keeps ${MIN_BOARD_SHARE * 100} % of the screen`).toBeGreaterThanOrEqual(MIN_BOARD_SHARE);
  }
  return g;
}

const node = (page: Page, id: string) => page.locator(`[data-node-id="${id}"]`).first();

/** Synthetic touch tap on the canvas (WebKit has no touch input API in Playwright). */
async function tapCanvas(page: Page, x: number, y: number): Promise<void> {
  await page.evaluate(async ({ x, y }) => {
    const el = window.__miref!.viewer!.root.querySelector('.miref-canvas')!;
    for (const type of ['pointerdown', 'pointerup']) {
      el.dispatchEvent(new PointerEvent(type, {
        pointerId: 1, pointerType: 'touch', isPrimary: true, clientX: x, clientY: y,
        button: 0, buttons: type === 'pointerup' ? 0 : 1, bubbles: true, cancelable: true,
      }));
      await new Promise((r) => setTimeout(r, 40)); // gesture timing: a 40 ms tap
    }
  }, { x, y });
}

/** Page point at the centre of the largest image drawn inside the free board area. */
async function visibleImage(page: Page): Promise<{ x: number; y: number }> {
  let at: { x: number; y: number } | null = null;
  await expect.poll(async () => {
    at = await page.evaluate(() => {
      const v = window.__miref!.viewer!;
      const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
      const top = document.querySelector('.miref-topbar-phone')?.getBoundingClientRect().bottom ?? 0;
      const bottom = document.querySelector('.miref-bottom-phone')?.getBoundingClientRect().top ?? innerHeight;
      let best: { x: number; y: number; size: number } | null = null;
      for (const n of v.player.scene.nodes.values()) {
        const c = n.content as { op?: number; source?: string; width?: number; height?: number } | null;
        if (c?.op !== 4 || !n.shown) continue;
        const w = n.world;
        const cx = (c.width ?? 0) / 2, cy = (c.height ?? 0) / 2;
        const x = rect.left + w[0] * cx + w[2] * cy + w[4];
        const y = rect.top + w[1] * cx + w[3] * cy + w[5];
        const size = Math.hypot(w[0], w[1]) * (c.width ?? 0);
        if (x > 8 && x < innerWidth - 8 && y > top + 8 && y < bottom - 8 && (!best || size > best.size)) {
          best = { x, y, size };
        }
      }
      return best ? { x: best.x, y: best.y } : null;
    });
    return at !== null;
  }, { timeout: 30000, message: 'an image inside the free board area' }).toBe(true);
  return at!;
}

async function phoneFlow(page: Page, editHost: Host, baseURL: string, info: TestInfo): Promise<void> {
  await openLive(page, editHost.link, baseURL);
  const panels = page.locator('.miref-panels');
  await expect(panels).toHaveAttribute('data-phone', 'true');

  // Nothing selected: one top bar row, control row and the 7-slot tool bar.
  const dock = page.locator('[data-panel="dock"] [data-node-id="dock"]');
  await expect(dock).toBeVisible();
  const slots = await dock.evaluate((el) => [...el.children].map((c) =>
    c.getAttribute('data-node-id') ?? c.querySelector('[data-node-id]')?.getAttribute('data-node-id')));
  expect(slots).toEqual(['dock:select', 'dock:text', 'dock:note', 'dock:shapes', 'dock:draw', 'dock:import', 'dock:more']);
  await expect(page.locator('[data-node-id="dock:hand"]')).toHaveCount(0);
  await expect(page.locator('[data-node-id="topbar:layers"]')).toHaveCount(0);
  await expect(node(page, 'topbar:menu')).toBeVisible();
  // A settled save shows no label (56f0fd2f, owner feedback 29/11): saving is automatic.
  await expect(page.locator('[data-node-id="topbar:save"]')).toHaveCount(0);
  await expect(node(page, 'pages:chip')).toBeVisible();
  await expect(node(page, 'camera:zoom')).toBeVisible();
  // The title is one line: same height as the bar's buttons, cut with an ellipsis when long.
  const title = page.locator('[data-node-id="topbar:title"] input');
  expect(await title.evaluate((el) => getComputedStyle(el).textOverflow)).toBe('ellipsis');
  const top = await page.locator('.miref-topbar-phone').boundingBox();
  expect(top!.height, "the top bar is one row").toBeLessThanOrEqual(52);
  const empty = await check(page, info, 'empty', true);
  if (empty.vh < empty.vw) {
    // On its side the control row joins the tool bar line: one bottom line.
    const pagesBox = (await node(page, 'pages:chip').boundingBox())!;
    const dockBox = (await dock.boundingBox())!;
    const zoomBox = (await node(page, 'camera:zoom').boundingBox())!;
    expect(Math.abs(pagesBox.y + pagesBox.height / 2 - (dockBox.y + dockBox.height / 2))).toBeLessThan(8);
    expect(Math.abs(zoomBox.y + zoomBox.height / 2 - (dockBox.y + dockBox.height / 2))).toBeLessThan(8);
    expect(pagesBox.x + pagesBox.width).toBeLessThanOrEqual(dockBox.x);
    expect(zoomBox.x).toBeGreaterThanOrEqual(dockBox.x + dockBox.width);
  } else {
    const pagesBox = (await node(page, 'pages:chip').boundingBox())!;
    const dockBox = (await dock.boundingBox())!;
    expect(pagesBox.y + pagesBox.height, 'the control row sits over the tool bar').toBeLessThanOrEqual(dockBox.y);
  }

  // Top More menu: the right side actions that do not fit.
  await node(page, 'topbar:more:trigger').click();
  await expect(node(page, 'topbar:focus')).toBeVisible();
  // A web-editor guest's other right side actions: board comments (sharing v2 enables comments on the web) and focus
  // mode; still no share or history on the web.
  await expect(node(page, 'topbar:comments')).toBeVisible();
  await expect(page.locator('[data-node-id="topbar:more:list"] button')).toHaveCount(2);
  await check(page, info, 'top-more');
  await node(page, 'topbar:more:trigger').click();
  await expect(node(page, 'topbar:focus')).toHaveCount(0);

  // Zoom chip menu: zoom in, zoom out, reset, fit. Reset and fit close it; zoom in keeps it open.
  await node(page, 'camera:zoom').click();
  await expect(node(page, 'camera:zoom-in')).toBeVisible();
  await expect(node(page, 'camera:fit')).toBeVisible();
  await check(page, info, 'zoom-menu');
  await node(page, 'camera:reset').click();
  await expect(node(page, 'camera:zoom')).toHaveText('100%');
  await expect(node(page, 'camera:zoom-in')).toHaveCount(0);
  await node(page, 'camera:zoom').click();
  await node(page, 'camera:zoom-in').click();
  await expect(node(page, 'camera:zoom')).not.toHaveText('100%');
  await expect(node(page, 'camera:zoom-in')).toBeVisible();
  await node(page, 'camera:fit').click();
  await expect(node(page, 'camera:zoom-in')).toHaveCount(0);

  // Page sheet: the page list with 44 px rows and Add page.
  await node(page, 'pages:chip').click();
  await expect(node(page, 'pages:add')).toBeVisible();
  const rows = page.locator('[data-node-id^="pages:go:"]');
  await expect(rows).toHaveCount(3);
  await check(page, info, 'page-sheet');
  await rows.nth(1).click();
  await expect(node(page, 'pages:add')).toHaveCount(0);
  await expect(node(page, 'pages:chip')).toContainText('Symbols');
  await node(page, 'camera:zoom').click();
  await node(page, 'camera:fit').click();

  // More tools sheet: a labelled grid; the slot then shows the picked tool as selected.
  await node(page, 'dock:more:trigger').click();
  await expect(node(page, 'dock:frame')).toBeVisible();
  await expect(node(page, 'dock:frame')).toContainText('Frame');
  await check(page, info, 'more-sheet');
  await node(page, 'dock:frame').click();
  await expect(node(page, 'dock:frame')).toHaveCount(0);
  await expect(node(page, 'dock:more:trigger')).toHaveAttribute('aria-pressed', 'true');
  await node(page, 'dock:select').click();

  // Shapes slot (markup Wave A): one tap opens the shapes palette, a tile picks the shape and closes it.
  await node(page, 'dock:shapes:trigger').click();
  await expect(node(page, 'dock:shape:star')).toBeVisible();
  await node(page, 'dock:shape:star').click();
  await expect(node(page, 'dock:shape:star')).toHaveCount(0);
  // A tap on the inactive Select slot arms Select and opens its marquee palette (ab95acf6); the phone's first board
  // press only closes an open sheet, so pick the Rectangle tile (closes it, keeps Select) before tapping the photo.
  await node(page, 'dock:select').click();
  await node(page, 'dock:select:rect').click();
  await expect(node(page, 'dock:select:rect')).toHaveCount(0);

  // A photo selected: the style bar replaces the tool bar and starts with Done; the control row stays.
  const photo = await visibleImage(page);
  await tapCanvas(page, photo.x, photo.y);
  const bar = page.locator('.miref-phone-bar [data-panel="selection"]');
  await expect(bar).toBeVisible();
  await expect(dock).toHaveCount(0);
  await expect(node(page, 'camera:zoom')).toBeVisible();
  const first = await bar.evaluate((el) => el.querySelectorAll('[data-node-id]')[1]?.getAttribute('data-node-id'));
  expect(first).toBe('sel:done');
  // A style bar wider than the screen scrolls with a fade on the edge that has more.
  const scroll = await bar.evaluate((el) => ({ over: el.scrollWidth > el.clientWidth + 1, fade: el.dataset.fadeEnd }));
  if (scroll.over) expect(scroll.fade).toBe('true');
  await check(page, info, 'photo-selected');
  await node(page, 'sel:done').click();
  await expect(bar).toHaveCount(0);
  await expect(dock).toBeVisible();

  // A note selected (placed with the Note tool, edited, then the keyboard closed).
  await node(page, 'dock:note').click();
  const free = await page.evaluate(() => {
    const top = document.querySelector('.miref-topbar-phone')!.getBoundingClientRect().bottom;
    const bottom = document.querySelector('.miref-bottom-phone')!.getBoundingClientRect().top;
    return { x: innerWidth / 2, y: (top + bottom) / 2 };
  });
  await tapCanvas(page, free.x, free.y);
  const sink = page.locator('textarea[data-miref-text-sink]').first();
  await expect(sink).toBeFocused({ timeout: 5000 });
  await expect(page.locator('[data-panel="topBar"]'), 'chrome hides while typing (mf1)').toHaveCount(0);
  await page.keyboard.type('Rim light from the left');
  await page.evaluate(() => (document.querySelector('textarea[data-miref-text-sink]') as HTMLTextAreaElement | null)?.blur());
  await expect(bar).toBeVisible();
  await expect(node(page, 'sel:done')).toBeVisible();
  await check(page, info, 'note-selected');

  // Its colour sheet is drawn and takes taps (a mask on the scrolling style bar once clipped it away).
  await node(page, 'sel:highlight:trigger').click();
  const sheet = page.locator('[data-node-id="sel:highlight:popover"] .miref-popover-surface');
  await expect(sheet).toBeVisible();
  await expect(sheet).toHaveClass(/is-phone-sheet/);
  const shown = await sheet.evaluate((el) => {
    const r = el.getBoundingClientRect();
    let masked = '';
    for (let a: Element | null = el; a; a = a.parentElement) {
      const cs = getComputedStyle(a);
      const mask = cs.maskImage || (cs as unknown as Record<string, string>).webkitMaskImage || 'none';
      if (mask !== 'none') masked = a.className.toString();
    }
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + Math.min(24, r.height / 2));
    return { masked, hit: hit !== null && el.contains(hit), inside: r.top >= 0 && r.bottom <= innerHeight && r.height > 40 };
  });
  expect(shown, 'the colour sheet is on screen, unmasked and hit-testable').toEqual({ masked: '', hit: true, inside: true });
  await check(page, info, 'note-color-popover');
  // A tap on the board closes the sheet and does nothing else: the note stays selected.
  await tapCanvas(page, free.x, free.y - 60);
  await expect(sheet).toHaveCount(0);
  await expect(bar).toBeVisible();
  await expect(node(page, 'sel:done')).toBeVisible();
  await node(page, 'sel:done').click();
  await expect(dock).toBeVisible();

  // With a creation tool on, the tap that closes a sheet stamps nothing (no new note, no text editing).
  // Every earlier edit is confirmed first, so the host's doc-hash is the baseline a stamped note would change.
  const unsent = () => page.evaluate(() => window.__miref!.viewer!.app.pending().unsent);
  await expect.poll(unsent, { message: 'earlier edits confirmed' }).toBe(false);
  const h0 = (await editHost.cmd('doc-hash')).hash;
  await node(page, 'dock:note').click();
  await node(page, 'dock:more:trigger').click();
  await expect(node(page, 'dock:frame')).toBeVisible();
  await tapCanvas(page, free.x, free.y + 40);
  await expect(node(page, 'dock:frame')).toHaveCount(0);
  // Input reaches the core synchronously and the panels follow in the next frame. A stamped note is sent by the next
  // core tick at the latest; after it, the note is either still unsent (no peer confirmed it) or the host has it.
  await frames(page);
  await expect(page.locator('[data-panel="topBar"]'), 'no note is being typed').toHaveCount(1);
  await waitTicks(page, 1);
  expect(await unsent(), 'no stamped note waits to be sent').toBe(false);
  expect((await editHost.cmd('doc-hash')).hash, 'no stamped note reached the host').toBe(h0);
  await expect(page.locator('.miref-phone-bar [data-panel="selection"]')).toHaveCount(0);
  await node(page, 'dock:select').click();

  // Escape closes a phone menu, and so does the browser back button (Android back), without leaving the board.
  await node(page, 'camera:zoom').click();
  await expect(node(page, 'camera:zoom-in')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(node(page, 'camera:zoom-in')).toHaveCount(0);
  // The More sheet too (it sits outside the dock's popover box; WebKit missed it in QA 22/11).
  await node(page, 'dock:more:trigger').click();
  await expect(node(page, 'dock:frame')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(node(page, 'dock:frame')).toHaveCount(0);
  const at = page.url();
  await node(page, 'dock:more:trigger').click();
  await expect(node(page, 'dock:frame')).toBeVisible();
  await page.goBack();
  await expect(node(page, 'dock:frame')).toHaveCount(0);
  expect(page.url()).toBe(at);
  await expect(dock).toBeVisible();
  // Closed by a tap, the extra history entry is dropped again: back then still closes the next sheet only.
  await node(page, 'pages:chip').click();
  await expect(node(page, 'pages:add')).toBeVisible();
  await node(page, 'pages:chip').click();
  await expect(node(page, 'pages:add')).toHaveCount(0);
  await node(page, 'camera:zoom').click();
  await expect(node(page, 'camera:zoom-in')).toBeVisible();
  await page.goBack();
  await expect(node(page, 'camera:zoom-in')).toHaveCount(0);
  expect(page.url()).toBe(at);
  await expect(dock).toBeVisible();

  // The app menu: a submenu has a way back to its category; layers is not offered on a phone.
  await node(page, 'topbar:menu').click();
  await node(page, 'menu:top:view').click();
  await expect(node(page, 'menu:view:layers')).toHaveCount(0);
  const sub = node(page, 'menu:sub:view:filter');
  await sub.click();
  await expect(node(page, 'menu:back')).toBeVisible();
  await expect(sub, 'the submenu replaces its category in the sheet').toHaveCount(0);
  await node(page, 'menu:back').click();
  await expect(node(page, 'menu:back')).toHaveCount(0);
  await expect(sub).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.locator('[data-panel="mainMenu"]')).toHaveCount(0);
}

// Real phone projects at their own size: WebKit on iPhone 15, Chromium with an Android user agent on Pixel 7.
test('phone chrome states', { tag: ['@no-chromium', '@iphone', '@pixel'] }, async ({ page, editHost, baseURL }, info) => {
  await phoneFlow(page, editHost, baseURL!, info);
});

/** Free board area between the phone top bar and the bottom chrome, centre point. */
function freeCentre(page: Page): Promise<{ x: number; y: number }> {
  return page.evaluate(() => {
    const top = document.querySelector('.miref-topbar-phone')!.getBoundingClientRect().bottom;
    const bottom = document.querySelector('.miref-bottom-phone')!.getBoundingClientRect().top;
    return { x: innerWidth / 2, y: (top + bottom) / 2 };
  });
}

/** Every chrome state once, geometry only (the flow above checks the behaviour). */
async function geometryTour(page: Page, info: TestInfo, size: string): Promise<void> {
  const dock = page.locator('[data-panel="dock"] [data-node-id="dock"]');
  const bar = page.locator('.miref-phone-bar [data-panel="selection"]');
  await expect(dock).toBeVisible();
  await check(page, info, `${size}-empty`, true);

  await node(page, 'topbar:more:trigger').click();
  await expect(node(page, 'topbar:focus')).toBeVisible();
  await check(page, info, `${size}-top-more`);
  await page.keyboard.press('Escape');
  await expect(node(page, 'topbar:focus')).toHaveCount(0);

  await node(page, 'camera:zoom').click();
  await expect(node(page, 'camera:fit')).toBeVisible();
  await check(page, info, `${size}-zoom-menu`);
  await node(page, 'camera:fit').click();
  await expect(node(page, 'camera:fit')).toHaveCount(0);

  await node(page, 'pages:chip').click();
  await expect(node(page, 'pages:add')).toBeVisible();
  await check(page, info, `${size}-page-sheet`);
  await page.keyboard.press('Escape');
  await expect(node(page, 'pages:add')).toHaveCount(0);

  await node(page, 'dock:more:trigger').click();
  await expect(node(page, 'dock:frame')).toBeVisible();
  await check(page, info, `${size}-more-sheet`);
  await page.keyboard.press('Escape');
  await expect(node(page, 'dock:frame')).toHaveCount(0);

  const photo = await visibleImage(page);
  await tapCanvas(page, photo.x, photo.y);
  await expect(bar).toBeVisible();
  await check(page, info, `${size}-photo-selected`);
  await node(page, 'sel:done').click();
  await expect(dock).toBeVisible();

  await node(page, 'dock:note').click();
  const free = await freeCentre(page);
  await tapCanvas(page, free.x, free.y);
  const sink = page.locator('textarea[data-miref-text-sink]').first();
  await expect(sink).toBeFocused({ timeout: 5000 });
  await page.keyboard.type('Rim light');
  await page.evaluate(() => (document.querySelector('textarea[data-miref-text-sink]') as HTMLTextAreaElement | null)?.blur());
  await expect(node(page, 'sel:done')).toBeVisible();
  await check(page, info, `${size}-note-selected`);
  await node(page, 'sel:highlight:trigger').click();
  const sheet = page.locator('[data-node-id="sel:highlight:popover"] .miref-popover-surface');
  await expect(sheet).toBeVisible();
  await check(page, info, `${size}-note-color-popover`);
  await tapCanvas(page, free.x, free.y - 40); // a tap on the board closes the sheet; the note stays selected
  await expect(sheet).toHaveCount(0);
  await node(page, 'sel:done').click();
  await expect(dock).toBeVisible();
}

test.describe('touch-emulated phone on chromium', () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true, deviceScaleFactor: 2 });

  test('phone chrome states at 390x844', async ({ page, editHost, baseURL }, info) => {
    await phoneFlow(page, editHost, baseURL!, info);
  });

  // Small (SE-class) to large phones, portrait and on their side, in three tests that run in parallel. Each is one
  // page: a phone turning is a resize too.
  const resize = async (page: Page, width: number, height: number) => {
    await page.setViewportSize({ width, height });
    await expect(page.locator('.miref-panels')).toHaveAttribute('data-phone', 'true');
    await expect.poll(() => page.evaluate(() => [innerWidth, innerHeight]), { message: `resized to ${width}x${height}` })
      .toEqual([width, height]);
    await node(page, 'camera:zoom').click();
    await node(page, 'camera:fit').click();
    await expect(node(page, 'camera:fit')).toHaveCount(0);
    await frames(page);
  };
  const tours = async (page: Page, info: TestInfo, sizes: readonly (readonly [number, number])[]) => {
    for (const [width, height] of sizes) {
      await resize(page, width, height);
      await geometryTour(page, info, `${width}x${height}`);
    }
  };

  // 390x844 has no tour: the flow above checks the geometry of every one of its states at that size.
  test('three baseline screenshots, then chrome geometry at 360x780', async ({ page, editHost, baseURL }, info) => {
    await openLive(page, editHost.link, baseURL!);
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    // Baselines first, before the tour adds notes. The board (WebGL, textures still arriving) is hidden; the chrome
    // over it is what they hold. (toHaveScreenshot's `style` option does not hide the WebGL canvas, so a style tag
    // is added for the shot.)
    const shot = async (name: string) => {
      const tag = await page.addStyleTag({ content: '.miref-canvas { visibility: hidden !important; }' });
      await frames(page);
      await expect(page).toHaveScreenshot(name);
      await tag.evaluate((el) => (el as Element).remove());
    };
    await resize(page, 390, 844);
    await shot('phone-portrait.png');
    await node(page, 'pages:chip').click();
    await expect(node(page, 'pages:add')).toBeVisible();
    await frames(page);
    await shot('phone-portrait-page-sheet.png');
    await page.keyboard.press('Escape');
    await expect(node(page, 'pages:add')).toHaveCount(0);
    await resize(page, 844, 390);
    await shot('phone-landscape.png');
    await tours(page, info, [[360, 780]]);
  });

  test('chrome geometry at 375x667 and 430x932', async ({ page, editHost, baseURL }, info) => {
    await openLive(page, editHost.link, baseURL!);
    await tours(page, info, [[375, 667], [430, 932]]);
  });

  test('chrome geometry on its side at 844x390 and 932x430', async ({ page, editHost, baseURL }, info) => {
    await openLive(page, editHost.link, baseURL!);
    await tours(page, info, [[844, 390], [932, 430]]);
  });
});
