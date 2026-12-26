// E19 (folds E17's edit-smoke): editing in the browser end to end against a real `miref-host --role edit` through a
// local `iroh-relay --dev`. Run with scripts/test_web_e2e.sh. Every test runs on chromium; tags add the device projects
// where the device matters (playwright.config.ts): pointer and text input on all of them, files and the Mac shortcut
// on the Safari engines, touch gestures and the phone keyboard on the touch phones, the phone file limit on phones.
// Mouse projects drive the canvas with Playwright's mouse; touch projects with synthetic touch PointerEvents (WebKit
// has no touch input API in Playwright, and the same path keeps the projects alike).
import type { Page, TestInfo } from '@playwright/test';
import {
  Host, configured, expect, expectState, images, openLive, panelText, settled, test as base, waitTicks,
} from './harness';
import { blake3Hex, makeHeic, makePng } from './files';

const test = base.extend<{ editHost: Host }>({
  editHost: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url, role: 'edit' });
    await use(host);
    await host.dispose();
  },
});

test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

const NAME = 'gems.png';
const OFFLINE_DISCARD = 'Your changes made offline were not saved because your access changed.';
// Gesture pacing only (a hold, the gap inside a tap): the timing is the input under test, never a wait for a result.
const pace = (ms: number) => new Promise((r) => setTimeout(r, ms));
const isTouch = (info: TestInfo) => Boolean(info.project.use.hasTouch);
type Pt = { x: number; y: number };
interface Item { id: string; name: string; kind: string; x: number; y: number; width: number; height: number; rotation: number; text: string; asset: string | null }

// ---------------------------------------------------------------- host and page reads

async function hostItems(host: Host): Promise<Item[]> {
  return (await host.state()).items as Item[];
}

async function hostItem(host: Host, name: string): Promise<Item> {
  const item = (await hostItems(host)).find((i) => i.name === name);
  if (!item) throw new Error(`host has no item ${name}`);
  return item;
}

/** The guest node of this page as the host's access record has it (the only guest of a fresh host). */
async function guestNode(host: Host): Promise<string> {
  let node = '';
  await expect.poll(async () => {
    node = ((await host.state()).guests as { node: string }[])[0]?.node ?? '';
    return node;
  }, { timeout: 15000, message: 'the page joined as a guest' }).not.toBe('');
  return node;
}

async function canvasOrigin(page: Page): Promise<Pt> {
  const r = await page.locator('.miref-canvas').boundingBox();
  return { x: r!.x, y: r!.y };
}

/** Page point at the centre of the image node drawing `hash`, once it is on the canvas. */
async function centreOf(page: Page, hash: string): Promise<Pt> {
  await expect.poll(async () => (await images(page)).some((b) => b.source === hash), { timeout: 30000 }).toBe(true);
  return page.evaluate((h) => {
    const v = window.__miref!.viewer!;
    const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
    for (const n of v.player.scene.nodes.values()) {
      const c = n.content as { op?: number; source?: string; width?: number; height?: number } | null;
      if (c?.op === 4 && c.source === h) {
        const w = n.world;
        const cx = (c.width ?? 0) / 2, cy = (c.height ?? 0) / 2;
        return { x: rect.left + w[0] * cx + w[2] * cy + w[4], y: rect.top + w[1] * cx + w[3] * cy + w[5] };
      }
    }
    throw new Error(`no node for ${h}`);
  }, hash);
}

/**
 * Board position of every image drawn on the page, relative to the image `ref` (so the camera does not matter):
 * hash -> [x, y] in board units. Used to compare the page with the host where the wasm has no doc-hash.
 */
async function pageLayout(page: Page, ref: string): Promise<Record<string, [number, number]>> {
  return page.evaluate((r) => {
    const out: Record<string, [number, number]> = {};
    const all: { h: string; x: number; y: number; s: number }[] = [];
    for (const n of window.__miref!.viewer!.player.scene.nodes.values()) {
      const c = n.content as { op?: number; source?: string } | null;
      if (c?.op === 4 && c.source) all.push({ h: c.source, x: n.world[4], y: n.world[5], s: Math.hypot(n.world[0], n.world[1]) });
    }
    const base = all.find((a) => a.h === r);
    if (!base) return out;
    for (const a of all) out[a.h] = [(a.x - base.x) / base.s, (a.y - base.y) / base.s];
    return out;
  }, ref);
}

/** The host's layout in the same form as `pageLayout` (unrotated image items with a unique asset). */
async function hostLayout(host: Host, ref: string): Promise<Record<string, [number, number]>> {
  const items = (await hostItems(host)).filter((i) => i.asset && i.kind === 'image');
  const base = items.find((i) => i.asset === ref)!;
  const out: Record<string, [number, number]> = {};
  for (const i of items) if (i.rotation === 0) out[i.asset!] = [i.x - base.x, i.y - base.y];
  return out;
}

async function expectPageEqualsHost(page: Page, host: Host, ref: string, timeout = 15000): Promise<void> {
  await expect.poll(async () => {
    const want = await hostLayout(host, ref);
    const have = await pageLayout(page, ref);
    return Object.entries(want).filter(([h, [x, y]]) => !have[h] || Math.hypot(have[h][0] - x, have[h][1] - y) > 1)
      .map(([h]) => h.slice(0, 8));
  }, { timeout, message: 'every image on the page sits where the host has it' }).toEqual([]);
}

/** The core's selection box in page coordinates (from the overlay the core gives the page). */
async function selectionBox(page: Page): Promise<{ x: number; y: number; w: number; h: number } | null> {
  const o = await canvasOrigin(page);
  const box = await page.evaluate(() => {
    const raw = window.__miref!.viewer!.app.overlay();
    return raw ? (JSON.parse(raw).selectionBox as number[] | null) : null;
  });
  return box ? { x: o.x + box[0], y: o.y + box[1], w: box[2], h: box[3] } : null;
}

const dockShown = (page: Page) => page.locator('[data-panel="dock"]').first();

/** Records every text the panels showed (a MutationObserver), so short-lived texts like "Sending…" are seen. */
async function watchPanelTexts(page: Page): Promise<void> {
  await page.evaluate(() => {
    const w = window as unknown as { __mirefTexts: string[] };
    w.__mirefTexts = [];
    const root = document.querySelector('.miref-panels-root') ?? document.body;
    const grab = () => { const t = (root as HTMLElement).innerText; if (t) w.__mirefTexts.push(t); };
    new MutationObserver(grab).observe(root, { subtree: true, childList: true, characterData: true });
    grab();
  });
}

async function panelTextsSeen(page: Page): Promise<string> {
  return page.evaluate(() => (window as unknown as { __mirefTexts: string[] }).__mirefTexts.join('\n'));
}

/** The page's own record of edits and uploads not yet confirmed by a peer. */
function pending(page: Page): Promise<{ unsent: boolean; uploads: unknown[]; pins?: unknown[] }> {
  return page.evaluate(() => window.__miref!.viewer!.app.pending() as { unsent: boolean; uploads: unknown[]; pins?: unknown[] });
}

/**
 * The page made no edit: after one core tick (when an edit would be sent or retried) nothing is unsent and nothing is
 * uploading. An edit the core refused never leaves the page, so this replaces "wait a while, then look at the host".
 */
async function expectNoEdit(page: Page): Promise<void> {
  await waitTicks(page, 1);
  expect(await pending(page), 'no edit or upload on the page').toEqual({ unsent: false, uploads: [], pins: [] });
}

// ---------------------------------------------------------------- input

type Step = { kind: 'down' | 'move' | 'up'; x: number; y: number; id?: number; wait?: number };

/** Mouse on desktop projects, synthetic touch PointerEvents on touch projects. */
async function pointer(page: Page, info: TestInfo, steps: Step[]): Promise<void> {
  if (!isTouch(info)) {
    for (const s of steps) {
      if (s.kind === 'move') await page.mouse.move(s.x, s.y);
      else { await page.mouse.move(s.x, s.y); await (s.kind === 'down' ? page.mouse.down() : page.mouse.up()); }
      if (s.wait) await pace(s.wait);
    }
    return;
  }
  await page.evaluate(async (list) => {
    const el = window.__miref!.viewer!.root.querySelector('.miref-canvas')!;
    const type = { down: 'pointerdown', move: 'pointermove', up: 'pointerup' } as const;
    for (const s of list) {
      const id = s.id ?? 1;
      el.dispatchEvent(new PointerEvent(type[s.kind], {
        pointerId: id, pointerType: 'touch', isPrimary: id === 1, clientX: s.x, clientY: s.y,
        button: 0, buttons: s.kind === 'up' ? 0 : 1, bubbles: true, cancelable: true,
      }));
      await new Promise((r) => setTimeout(r, s.wait ?? 16)); // gesture pacing: about one event per frame
    }
  }, steps);
}

function dragSteps(from: Pt, dx: number, dy: number, holdMs = 0): Step[] {
  const steps: Step[] = [{ kind: 'down', ...from, wait: holdMs || undefined }];
  for (let i = 1; i <= 10; i++) steps.push({ kind: 'move', x: from.x + (dx * i) / 10, y: from.y + (dy * i) / 10 });
  steps.push({ kind: 'up', x: from.x + dx, y: from.y + dy });
  return steps;
}

async function tap(page: Page, info: TestInfo, at: Pt): Promise<void> {
  await pointer(page, info, [{ kind: 'down', ...at, wait: 40 }, { kind: 'up', ...at }]);
}

/** Selects the image `hash` with a click or tap and waits for the core's selection box. */
async function select(page: Page, info: TestInfo, hash: string): Promise<void> {
  await tap(page, info, await centreOf(page, hash));
  await expect.poll(() => selectionBox(page), { message: 'the item is selected' }).not.toBeNull();
}

/** Moves a selected item: mouse drag on desktop; on touch a drag of the selected item. Resolves at pointer up. */
async function dragItem(page: Page, info: TestInfo, hash: string, dx: number, dy: number): Promise<void> {
  await pointer(page, info, dragSteps(await centreOf(page, hash), dx, dy));
}

async function modKey(page: Page): Promise<'Meta' | 'Control'> {
  return (await page.evaluate(() => /Mac|iPhone|iPad|iPod/.test(navigator.userAgent))) ? 'Meta' : 'Control';
}

/** Polls the host until the item moved by more than `min` board units; returns ms from `since`. */
async function hostMoved(host: Host, name: string, before: Item, since: number, timeout: number, min = 5): Promise<number> {
  await expect.poll(async () => {
    const now = await hostItem(host, name);
    return Math.hypot(now.x - before.x, now.y - before.y);
  }, { timeout, intervals: [50], message: `host moved ${name}` }).toBeGreaterThan(min);
  return Date.now() - since;
}

function note(info: TestInfo, type: string, ms: number): void {
  info.annotations.push({ type, description: String(Math.round(ms)) });
}

// ---------------------------------------------------------------- files into the page

/** `bytes` as a number is that many zero bytes after `head` (a real header, so the size limit is what refuses it). */
type FileSpec = { name: string; type: string; bytes: Buffer | number; head?: Buffer };

/** Builds `File`s in the page (a number is a zero-filled file of that size) and hands them over by drop or paste. */
async function giveFiles(page: Page, how: 'drop' | 'paste', files: FileSpec[], at?: Pt): Promise<void> {
  const list = files.map((f) => ({ name: f.name, type: f.type,
    b64: typeof f.bytes === 'number' ? null : f.bytes.toString('base64'), size: typeof f.bytes === 'number' ? f.bytes : 0,
    head: f.head ? f.head.toString('base64') : null }));
  await page.evaluate(({ list, how, at }) => {
    const fromB64 = (Uint8Array as unknown as { fromBase64?: (s: string) => Uint8Array }).fromBase64;
    const decode = (b64: string): Uint8Array => {
      if (typeof fromB64 === 'function') return fromB64(b64);
      const bin = atob(b64);
      const out = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
      return out;
    };
    const dt = new DataTransfer();
    for (const f of list) {
      const bytes = f.b64 ? decode(f.b64) : new Uint8Array(f.size);
      if (f.head) bytes.set(decode(f.head));
      dt.items.add(new File([bytes as BlobPart], f.name, { type: f.type }));
    }
    const canvas = window.__miref!.viewer!.root.querySelector('.miref-canvas')!;
    if (how === 'paste') {
      const ev = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
      if (!ev.clipboardData) Object.defineProperty(ev, 'clipboardData', { value: dt });
      document.body.dispatchEvent(ev);
      return;
    }
    const r = canvas.getBoundingClientRect();
    const p = at ?? { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    for (const type of ['dragenter', 'dragover', 'drop']) {
      canvas.dispatchEvent(new DragEvent(type, { dataTransfer: dt, clientX: p.x, clientY: p.y, bubbles: true, cancelable: true }));
    }
  }, { list, how, at });
}

/** Waits for the host to have a new image item with `hash` and to hold its blob with that blake3. */
// Generous: the debug wasm hashes and sends the bytes, slow on a loaded machine; no budget is measured here.
async function expectHostBlob(host: Host, hash: string, page?: Page, timeout = 30000): Promise<void> {
  await expect.poll(async () => (await hostItems(host)).some((i) => i.asset === hash),
    { timeout, message: `host has an item with asset ${hash.slice(0, 8)}` }).toBe(true);
  try {
    await expect.poll(async () => (await host.cmd(`blob ${hash}`)).have, { timeout, message: 'host holds the blob' }).toBe(true);
  } catch (e) {
    // Say where the bytes are stuck: still queued in the page, or sent and lost.
    const pending = page && await page.evaluate(() => window.__miref?.viewer?.app.pending()).catch(() => null);
    throw new Error(`${(e as Error).message}\npage pending: ${JSON.stringify(pending)}\nhost stderr: ${host.stderr.slice(-1500)}`);
  }
  expect((await host.cmd(`blob ${hash}`)).blake3, 'stored bytes are the file').toBe(hash);
}

// ---------------------------------------------------------------- cases

// The core edit path on every engine and pointer kind (mouse, WebKit touch, Chromium touch).
test('a dragged item reaches the host within 2 s, with only same-origin and relay traffic', { tag: '@device' }, async ({ page, editHost, relay, baseURL }, info) => {
  // (Folded from E17's smoke.) Every request and socket goes to the page's origin or the relay; no page errors.
  const origins = new Set<string>();
  page.on('request', (r) => origins.add(new URL(r.url()).origin));
  page.on('websocket', (ws) => origins.add(new URL(ws.url()).origin.replace(/^ws/, 'http')));
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(String(e)));
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const before = await hostItem(editHost, NAME);
  await select(page, info, before.asset!);
  await dragItem(page, info, before.asset!, 120, 60);
  const ms = await hostMoved(editHost, NAME, before, Date.now(), 2000);
  note(info, 'pointer-up-to-host-ms', ms);
  const after = await hostItem(editHost, NAME);
  expect([after.width, after.height], 'a move keeps the size').toEqual([before.width, before.height]);
  const allowed = new Set([new URL(baseURL!).origin, new URL(relay.url).origin]);
  expect([...origins].filter((o) => !allowed.has(o) && o !== 'null'), 'requests outside page and relay').toEqual([]);
  expect(errors).toEqual([]);
});

// Mouse (chromium) and coarse pointer (iPhone 15: bigger handles, the explicit rotate handle).
test('resize and rotate by handle', { tag: '@iphone' }, async ({ page, editHost, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const before = await hostItem(editHost, NAME);
  await select(page, info, before.asset!);
  await page.keyboard.press('0'); // Fit selection: big handles to aim at
  await expect.poll(async () => (await selectionBox(page))?.w ?? 0, { message: 'zoomed to the selection' }).toBeGreaterThan(200);
  let box = (await settled(page, () => selectionBox(page), 'the fit-selection zoom at rest'))!;
  await pointer(page, info, dragSteps({ x: box.x + box.w, y: box.y + box.h }, -box.w / 4, -box.h / 4));
  await expect.poll(async () => (await hostItem(editHost, NAME)).width, { timeout: 2000, message: 'host width after resize' })
    .toBeLessThan(before.width - 10);

  box = (await selectionBox(page))!;
  const c = { x: box.x + box.w / 2, y: box.y + box.h / 2 };
  // Mouse: the rotate zone just outside the right edge. Touch: the explicit rotate handle 28 px above the top edge
  // (select.rs ROTATE_HANDLE_OFFSET; on a coarse pointer the edge zone is inside the bigger resize handle).
  const from = isTouch(info) ? { x: c.x, y: box.y - 28 } : { x: box.x + box.w + 14, y: c.y };
  const r = Math.hypot(from.x - c.x, from.y - c.y);
  const a0 = Math.atan2(from.y - c.y, from.x - c.x);
  const at = (a: number) => ({ x: c.x + r * Math.cos(a0 + a), y: c.y + r * Math.sin(a0 + a) });
  const steps: Step[] = [{ kind: 'down', ...from }];
  for (let i = 1; i <= 12; i++) steps.push({ kind: 'move', ...at((Math.PI / 4) * (i / 12)) }); // 45° clockwise
  steps.push({ kind: 'up', ...at(Math.PI / 4) });
  await pointer(page, info, steps);
  await expect.poll(async () => Math.abs((await hostItem(editHost, NAME)).rotation), { timeout: 2000, message: 'host rotation' })
    .toBeGreaterThan(20);
});

/** Fits the selection, then drags the middle of its right side handle `dx` screen px to the right. */
async function dragRightSide(page: Page, info: TestInfo, dx: number): Promise<void> {
  await page.keyboard.press('0');
  await expect.poll(async () => (await selectionBox(page))?.w ?? 0, { message: 'zoomed to the selection' }).toBeGreaterThan(100);
  const box = (await settled(page, () => selectionBox(page), 'the fit-selection zoom at rest'))!;
  await pointer(page, info, dragSteps({ x: box.x + box.w, y: box.y + box.h / 2 }, dx, 0));
}

// A side handle changes one dimension unless a media item's ratio is locked; a note re-wraps at the same size.
test('side handles: a note and an unlocked image change only their width, a locked image scales uniformly', async ({ page, editHost, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();

  // Note: width grows, height (and so the font size, which the core keeps) stays.
  const before = new Set((await hostItems(editHost)).map((i) => i.id));
  await page.locator('[data-panel="dock"] [data-node-id="dock:note"]').first().click();
  const o = await canvasOrigin(page);
  const vp = page.viewportSize()!;
  await tap(page, info, { x: o.x + vp.width * 0.5, y: o.y + vp.height * 0.6 });
  let noteItem: Item | undefined;
  await expect.poll(async () => {
    noteItem = (await hostItems(editHost)).find((i) => !before.has(i.id));
    return Boolean(noteItem);
  }, { timeout: 5000, message: 'a new note on the host' }).toBe(true);
  await page.keyboard.press('Escape'); // leave text editing; the note stays selected
  await expect.poll(() => selectionBox(page), { message: 'the note is selected' }).not.toBeNull();
  const n0 = noteItem!;
  await dragRightSide(page, info, 120);
  await expect.poll(async () => (await hostItems(editHost)).find((i) => i.id === n0.id)!.width,
    { timeout: 3000, message: 'note width grew' }).toBeGreaterThan(n0.width + 10);
  const n1 = (await hostItems(editHost)).find((i) => i.id === n0.id)!;
  expect(n1.height, 'note height unchanged').toBeCloseTo(n0.height, 3);
  expect(n1.text, 'note text unchanged').toBe(n0.text);

  // Image, ratio locked (the default): both dimensions scale with the ratio kept.
  const i0 = await hostItem(editHost, NAME);
  await page.keyboard.press('Escape'); // deselect, so '0' fits the whole board and the image is back in view
  await expect.poll(() => selectionBox(page), { message: 'nothing selected' }).toBeNull();
  await page.keyboard.press('0');
  await settled(page, () => centreOf(page, i0.asset!), 'the board fit at rest');
  await select(page, info, i0.asset!);
  await expect(page.locator('[data-node-id="sel:ratio"]').first()).toBeVisible();
  await dragRightSide(page, info, 120);
  await expect.poll(async () => (await hostItem(editHost, NAME)).width, { timeout: 3000 }).toBeGreaterThan(i0.width + 10);
  const i1 = await hostItem(editHost, NAME);
  expect(i1.width / i1.height, 'locked ratio kept').toBeCloseTo(i0.width / i0.height, 2);
  expect(i1.height, 'locked: height scaled too').toBeGreaterThan(i0.height + 1);

  // Ratio unlocked: only the width moves.
  await page.locator('[data-node-id="sel:ratio"]').first().click();
  await dragRightSide(page, info, 120);
  await expect.poll(async () => (await hostItem(editHost, NAME)).width, { timeout: 3000 }).toBeGreaterThan(i1.width + 10);
  const i2 = await hostItem(editHost, NAME);
  expect(i2.height, 'unlocked: height unchanged').toBeCloseTo(i1.height, 3);
});

// Desktop Safari has a Mac user agent: undo is Meta+Z there, Control+Z on chromium.
test('delete and undo', { tag: '@webkit' }, async ({ page, editHost, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const before = await hostItem(editHost, NAME);
  await select(page, info, before.asset!);
  await page.keyboard.press('Delete');
  await expect.poll(async () => (await hostItems(editHost)).some((i) => i.id === before.id), { timeout: 2000, message: 'deleted on the host' })
    .toBe(false);
  await page.keyboard.press(`${await modKey(page)}+z`);
  await expect.poll(async () => {
    const back = (await hostItems(editHost)).find((i) => i.id === before.id);
    return back ? [back.x, back.y, back.width] : null;
  }, { timeout: 2000, message: 'undo brings it back on the host' }).toEqual([before.x, before.y, before.width]);
});

// Text input differs per engine and keyboard (CDP IME on Chromium, insertText on WebKit).
test('a note is added and typed, the host has the text', { tag: '@device' }, async ({ page, editHost, baseURL, browserName }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const before = new Set((await hostItems(editHost)).map((i) => i.id));
  await page.locator('[data-panel="dock"] [data-node-id="dock:note"]').first().click();
  const o = await canvasOrigin(page);
  const vp = page.viewportSize()!;
  await tap(page, info, { x: o.x + vp.width * 0.5, y: o.y + vp.height * 0.6 });
  let added: Item | undefined;
  await expect.poll(async () => {
    added = (await hostItems(editHost)).find((i) => !before.has(i.id));
    return Boolean(added);
  }, { timeout: 5000, message: 'a new item on the host' }).toBe(true);
  const sink = page.locator('textarea, [contenteditable="true"]').first();
  await expect(sink, 'the text sink has focus').toBeFocused({ timeout: 5000 });
  // A new note starts with the core's placeholder text, all selected, so the first keystroke replaces it.
  expect(added!.text.length).toBeGreaterThan(0);
  await page.keyboard.type('Hi web ');
  let want = 'Hi web ';
  if (browserName === 'chromium') {
    // An IME composition (as a Vietnamese or Japanese keyboard does) through CDP.
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Input.imeSetComposition', { text: 'xin', selectionStart: 3, selectionEnd: 3 });
    await cdp.send('Input.imeSetComposition', { text: 'xin chà', selectionStart: 7, selectionEnd: 7 });
    await cdp.send('Input.insertText', { text: 'xin chào' });
    await cdp.detach();
    want += 'xin chào';
  } else {
    await page.keyboard.insertText('xin chào');
    want += 'xin chào';
  }
  await page.keyboard.press('Escape');
  await expect.poll(async () => (await hostItems(editHost)).find((i) => i.id === added!.id)?.text ?? '',
    { timeout: 5000, message: 'host has the typed text' }).toBe(want);
});

// DataTransfer, ClipboardEvent and the file chooser differ on the Safari engines; on the iPhone the style bar's Done.
test('drop, paste and the picker add images; the host holds their blobs', { tag: ['@webkit', '@iphone'] }, async ({ page, editHost, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  await watchPanelTexts(page);

  // Drop (a noisy ~0.5 MB PNG so "Sending…" is up for a few frames; watchPanelTexts records every text it shows).
  const dropped = makePng(420, 400, true);
  await giveFiles(page, 'drop', [{ name: 'dropped.png', type: 'image/png', bytes: dropped }]);
  await expectHostBlob(editHost, blake3Hex(dropped), page);

  // Paste.
  const pasted = makePng(300, 200);
  await giveFiles(page, 'paste', [{ name: 'pasted.png', type: 'image/png', bytes: pasted }]);
  await expectHostBlob(editHost, blake3Hex(pasted), page);

  // Picker: the dock's import button opens the browser's file chooser. On a phone the pasted image stays selected,
  // so the style bar stands in the tool bar's place: Done brings the tool bar back (phone layout).
  const importBtn = page.locator('[data-panel="dock"] [data-node-id="dock:import"]').first();
  const done = page.locator('[data-panel="selection"] [data-node-id="sel:done"]').first();
  await expect.poll(async () => (await importBtn.isVisible()) || (await done.isVisible()), { timeout: 10000 }).toBe(true);
  if (!(await importBtn.isVisible())) await done.click();
  await expect(importBtn).toBeVisible();
  const picked = makePng(240, 320);
  const chooser = page.waitForEvent('filechooser', { timeout: 10000 });
  await page.locator('[data-panel="dock"] [data-node-id="dock:import"]').first().click();
  let viaChooser = true;
  try {
    await (await chooser).setFiles({ name: 'picked.png', mimeType: 'image/png', buffer: picked });
  } catch {
    // Some engines open the hidden input without a chooser event in headless mode: set it directly.
    viaChooser = false;
    await page.locator('input[data-miref-file-input]').setInputFiles({ name: 'picked.png', mimeType: 'image/png', buffer: picked });
  }
  info.annotations.push({ type: 'picker', description: viaChooser ? 'file chooser event' : 'input set directly' });
  await expectHostBlob(editHost, blake3Hex(picked), page);

  const seen = await panelTextsSeen(page);
  expect(seen, '"Sending…" was shown').toMatch(/Sending (1 image|\d+ images)…/);
  await expect.poll(async () => panelText(page), { timeout: 15000, message: '"Sending…" clears' }).not.toMatch(/Sending/);
  await expect.poll(() => page.evaluate(() => window.__miref!.viewer!.app.pending().uploads.length), { timeout: 15000 }).toBe(0);
});

test('a plain PNG reaches the host as a lighter picture with its name', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const before = new Set((await hostItems(editHost)).map((i) => i.id));
  const png = makePng(900, 700, false, false);
  await giveFiles(page, 'drop', [{ name: 'plain.png', type: 'image/png', bytes: png }]);
  let asset: string | null | undefined;
  await expect.poll(async () => (asset = (await hostItems(editHost)).find((i) => !before.has(i.id))?.asset) ?? '', { timeout: 15000 }).toMatch(/^[0-9a-f]{64}$/);
  await expectHostBlob(editHost, asset!, page);
  expect(asset).not.toBe(blake3Hex(png));
  expect((await hostItems(editHost)).find((i) => i.asset === asset)?.name).toBe('plain.png');
});

// The others see what is coming before the file is there.
test('a heavy picture gets a small copy that reaches the host', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const heavy = makePng(1200, 900, true);
  const hash = blake3Hex(heavy);
  await giveFiles(page, 'drop', [{ name: 'heavy.png', type: 'image/png', bytes: heavy }]);
  await expectHostBlob(editHost, hash, page);
  await expect.poll(() => page.evaluate((h) => {
    const { app } = window.__miref!.viewer!;
    return [app.smallFile?.(h)?.length, (app.smallLook?.(h)?.width ?? 0) > 0];
  }, hash), { timeout: 15000 }).toEqual([64, true]);
  await expect.poll(() => page.evaluate(() => window.__miref!.viewer!.app.pending().uploads.length), { timeout: 15000 }).toBe(0);
});

// A measurement (annotations only; budget in the report), Chromium engines only (longtask entries): FULL=1.
test('five photos dropped at once: long tasks on the main thread', { tag: ['@perf', '@pixel'] }, async ({ page, editHost, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const supported = await page.evaluate(() => PerformanceObserver.supportedEntryTypes.includes('longtask'));
  await page.evaluate(() => {
    const w = window as unknown as { __mirefLong: number[] };
    w.__mirefLong = [];
    try {
      new PerformanceObserver((l) => { for (const e of l.getEntries()) w.__mirefLong.push(e.duration); })
        .observe({ type: 'longtask' });
    } catch { /* no longtask entries in this engine */ }
  });
  const files = Array.from({ length: 5 }, () => makePng(1600, 1200));
  const t0 = Date.now();
  await giveFiles(page, 'drop', files.map((b, i) => ({ name: `photo-${i}.png`, type: 'image/png', bytes: b })));
  for (const b of files) await expectHostBlob(editHost, blake3Hex(b), page);
  note(info, 'five-photo-drop-to-host-ms', Date.now() - t0);
  const long = await page.evaluate(() => (window as unknown as { __mirefLong: number[] }).__mirefLong);
  if (supported) {
    note(info, 'five-photo-drop-longest-task-ms', Math.max(0, ...long));
    note(info, 'five-photo-drop-long-tasks-total-ms', long.reduce((a, b) => a + b, 0));
  } else {
    info.annotations.push({ type: 'long-tasks', description: 'not measured: no longtask entries in this engine' });
  }
});

test('a host move during a web drag: both end equal', async ({ page, editHost, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const items = await hostItems(editHost);
  const gem = items.find((i) => i.name === NAME)!;
  const unique = (i: Item) => i.kind === 'image' && i.asset && i.rotation === 0 && i.name !== NAME &&
    items.filter((j) => j.name === i.name || j.asset === i.asset).length === 1;
  const ref = items.find(unique)!;
  // A second host move after the first: once it shows on the page, the first one has arrived too (the host's updates
  // reach the page in order), so the host move lands in the middle of the drag without a timed wait.
  const marker = items.find((i) => unique(i) && i.id !== ref.id)!;
  await select(page, info, gem.asset!);
  const from = await centreOf(page, gem.asset!);
  const steps = dragSteps(from, 100, 40);
  await pointer(page, info, steps.slice(0, 6)); // down and half the moves
  const m0 = (await pageLayout(page, ref.asset!))[marker.asset!];
  await editHost.cmd(`move ${NAME} 0 50`);
  await editHost.cmd(`move ${marker.name} 0 30`);
  await expect.poll(async () => (await pageLayout(page, ref.asset!))[marker.asset!][1] - m0[1],
    { message: 'the host moves reached the page during the drag' }).toBeGreaterThan(20);
  await pointer(page, info, steps.slice(6));
  // The wasm has no doc-hash: compare every image's board position, page against host. Then nothing is in flight:
  // the page has no unsent edit and the host's doc-hash stays put over a core tick.
  await expectPageEqualsHost(page, editHost, ref.asset!);
  await expect.poll(async () => (await pending(page)).unsent, { message: 'the drag is confirmed' }).toBe(false);
  const h1 = (await editHost.cmd('doc-hash')).hash;
  await waitTicks(page, 1);
  expect((await editHost.cmd('doc-hash')).hash, 'nothing still arriving').toBe(h1);
});

test('set-guest-role view: the dock goes and a drag changes nothing', async ({ page, editHost, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  await editHost.cmd(`set-guest-role ${await guestNode(editHost)} view`);
  await expect(page.locator('[data-panel="dock"]'), 'the dock goes').toHaveCount(0, { timeout: 15000 });
  const before = await hostItem(editHost, NAME);
  await dragItem(page, info, before.asset!, 120, 60);
  await expectNoEdit(page);
  const after = await hostItem(editHost, NAME);
  expect([after.x, after.y]).toEqual([before.x, before.y]);
});

/** Relay down, a drag on the web (unsent), relay back: the host gets it within 15 s. */
async function offlineEdit(page: Page, info: TestInfo, host: Host, relay: { stop(): Promise<void>; start(): Promise<void> },
  waitOffline: boolean): Promise<void> {
  const before = await hostItem(host, NAME);
  await select(page, info, before.asset!);
  await relay.stop();
  if (waitOffline) await expectState(page, 'offline', 30000);
  await dragItem(page, info, before.asset!, 120, 60);
  // Even before the page notices the outage, an unacknowledged edit stays unsent until a peer confirms it.
  await expect.poll(() => page.evaluate(() => window.__miref!.viewer!.app.pending().unsent), { message: 'an unsent edit' }).toBe(true);
  await expect.poll(() => panelText(page), { message: '"Not synced yet" shows' }).toContain('Not synced yet');
  await waitTicks(page, 1);
  expect(await page.evaluate(() => window.__miref!.viewer!.app.pending().unsent), 'still unsent after tick while relay is down').toBe(true);
  expect((await hostItem(host, NAME)).x, 'nothing reached the host while the relay was down').toBe(before.x);
  await relay.start();
  const t0 = Date.now();
  try {
    note(info, waitOffline ? 'long-outage-relay-back-to-host-ms' : 'relay-back-to-host-ms', await hostMoved(host, NAME, before, t0, 15000));
  } catch (e) {
    const web = await page.evaluate(() => window.__miref!.viewer!.app.status());
    throw new Error(`${(e as Error).message}\npage status 15 s after the relay came back: ${JSON.stringify(web)}`);
  }
  await expect.poll(() => page.evaluate(() => window.__miref!.viewer!.app.pending().unsent), { timeout: 15000 }).toBe(false);
}

test('relay down, edit on the web, relay back: the host has the edit within 15 s', async ({ page, editHost, relay, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  await offlineEdit(page, info, editHost, relay, false);
});

test('long outage (page shows offline), edit, relay back: the host has the edit within 15 s', async ({ page, editHost, relay, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  await offlineEdit(page, info, editHost, relay, true);
});

test('demoted to viewer while offline with an unsent edit: notice, and the page equals the host', async ({ page, editHost, relay, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const node = await guestNode(editHost);
  const items = await hostItems(editHost);
  const gem = items.find((i) => i.name === NAME)!;
  const ref = items.find((i) => i.kind === 'image' && i.asset && i.name !== NAME && i.rotation === 0)!;
  await select(page, info, gem.asset!);
  await relay.stop();
  await expectState(page, 'offline', 30000);
  await dragItem(page, info, gem.asset!, 150, 80);
  await expect.poll(() => page.evaluate(() => window.__miref!.viewer!.app.pending().unsent)).toBe(true);
  await expect.poll(() => panelText(page), { message: '"Not synced yet" shows' }).toContain('Not synced yet');
  await editHost.cmd(`set-guest-role ${node} view`);
  await relay.start();
  await expect.poll(() => panelText(page), { timeout: 30000, message: 'the offline-discard notice' }).toContain(OFFLINE_DISCARD);
  await expect(page.locator('[data-panel="dock"]')).toHaveCount(0);
  await expectPageEqualsHost(page, editHost, ref.asset!, 20000);
  const after = await hostItem(editHost, NAME);
  expect([after.x, after.y], 'the host never got the discarded edit').toEqual([gem.x, gem.y]);
});

test('removed while offline with an unsent edit: notice, and the board is gone', async ({ page, editHost, relay, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const node = await guestNode(editHost);
  const gem = await hostItem(editHost, NAME);
  await select(page, info, gem.asset!);
  await relay.stop();
  await expectState(page, 'offline', 30000);
  await dragItem(page, info, gem.asset!, 150, 80);
  await expect.poll(() => page.evaluate(() => window.__miref!.viewer!.app.pending().unsent)).toBe(true);
  await editHost.cmd(`remove-guest ${node}`);
  await relay.start();
  await expect.poll(() => panelText(page), { timeout: 30000, message: 'the removal notice names the lost edits' }).toContain(OFFLINE_DISCARD);
  await expect.poll(async () => (await images(page)).length, { message: 'the board is hidden' }).toBe(0);
  const after = await hostItem(editHost, NAME);
  expect([after.x, after.y], 'the host never got the discarded edit').toEqual([gem.x, gem.y]);
});

// (Folds viewer.spec's "dragging an item in the viewer changes nothing on the host".)
test('a view link is still read-only', async ({ page, host, baseURL }, info) => {
  await openLive(page, host.link, baseURL!);
  await expect(page.locator('[data-panel="topBar"]').first()).toBeVisible();
  const items0 = await hostItems(host);
  const before = items0.find((i) => i.name === NAME)!;
  const from = host.lines.length;
  await tap(page, info, await centreOf(page, before.asset!));
  await dragItem(page, info, before.asset!, 120, 60);
  await page.keyboard.press('Delete');
  await page.keyboard.press('Shift+ArrowRight'); // keyboard nudge on whatever the tap selected
  await giveFiles(page, 'drop', [{ name: 'nope.png', type: 'image/png', bytes: makePng(64, 64) }]);
  await expectNoEdit(page);
  await expect(page.locator('[data-panel="dock"]')).toHaveCount(0);
  expect(await hostItems(host), 'host items unchanged').toEqual(items0);
  expect(host.lines.slice(from).filter((l) => l.type === 'docUpdate'), 'no document update from the guest').toEqual([]);
  await expectState(page, 'live');
});

// Chromium only (no tag): Chromium cannot decode HEIC. The core keeps it as the original (exact bytes, upright size)
// and the canvas draws its placeholder; once the host holds it, nothing is left pinned on this device.
test('a HEIC file is kept as the original (Chromium)', async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const heic = makeHeic(120, 80, 1);
  const hash = blake3Hex(heic);
  await giveFiles(page, 'drop', [{ name: 'IMG_0001.heic', type: 'image/heic', bytes: heic }]);
  await expectHostBlob(editHost, hash, page);
  const item = (await hostItems(editHost)).find((i) => i.asset === hash)!;
  expect(item.height / item.width, 'placed at the upright size (120 × 80 turned 90°)').toBeCloseTo(1.5, 6);
  await expect.poll(async () => (await images(page)).some((b) => b.source === hash), { message: 'the canvas draws it' }).toBe(true);
  await expect.poll(() => pending(page), { message: 'nothing unsent or pinned once the host holds it' })
    .toEqual({ unsent: false, uploads: [], pins: [] });
});

// The limit is the blob store's cap: 64 MB on a phone (iPhone 15, Pixel 7), 256 MB elsewhere (Keeper's wire cap).
test('a file over the browser limit is refused with the core message', { tag: ['@iphone', '@pixel'] }, async ({ page, editHost, baseURL }) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const phone = await page.evaluate(() => window.__miref!.viewer!.platform.phone);
  const MB = 1024 * 1024;
  const count = (await hostItems(editHost)).length;
  await giveFiles(page, 'drop', [{ name: 'huge.png', type: 'image/png', bytes: (phone ? 64 : 256) * MB + 1, head: makePng(64, 64) }]);
  await expect.poll(() => panelText(page), { message: 'the core refusal on screen' })
    .toContain(`This file is too large for the browser (max ${phone ? 64 : 256} MB). Add it in the desktop app.`);
  await expectNoEdit(page);
  expect((await hostItems(editHost)).length).toBe(count);
});

// Touch phones: WebKit (iPhone 15) and Chromium (Pixel 7). The iPad takes the iPhone's WebKit touch path.
test('touch: drag on an unselected item pans, hold then drag moves, a second finger cancels', { tag: ['@no-chromium', '@iphone', '@pixel'] }, async ({ page, editHost, baseURL }, info) => {
  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  const before = await hostItem(editHost, NAME);

  // One finger on an unselected item: the board pans, the item stays.
  const c0 = await centreOf(page, before.asset!);
  await pointer(page, info, dragSteps(c0, 80, 50));
  await expect.poll(async () => {
    const c = await centreOf(page, before.asset!);
    return Math.hypot(c.x - c0.x - 80, c.y - c0.y - 50);
  }, { message: 'the item follows the pan on screen' }).toBeLessThan(8);
  await expectNoEdit(page);
  const panned = await hostItem(editHost, NAME);
  expect([panned.x, panned.y], 'a pan does not move the item').toEqual([before.x, before.y]);

  // Hold (700 ms: the long press under test), then drag: the item moves.
  await pointer(page, info, dragSteps(await centreOf(page, before.asset!), 100, 40, 700));
  await hostMoved(editHost, NAME, before, Date.now(), 2000);
  const moved = await hostItem(editHost, NAME);

  // A second finger while dragging cancels the move.
  const c1 = await centreOf(page, before.asset!);
  await pointer(page, info, [
    { kind: 'down', ...c1, wait: 700 },
    { kind: 'move', x: c1.x + 30, y: c1.y + 10 }, { kind: 'move', x: c1.x + 60, y: c1.y + 20 },
    { kind: 'down', id: 2, x: c1.x + 150, y: c1.y + 150 },
    { kind: 'move', x: c1.x + 90, y: c1.y + 30 }, { kind: 'move', id: 2, x: c1.x + 160, y: c1.y + 160 },
    { kind: 'up', id: 2, x: c1.x + 160, y: c1.y + 160 }, { kind: 'up', x: c1.x + 90, y: c1.y + 30 },
  ]);
  await expectNoEdit(page);
  const end = await hostItem(editHost, NAME);
  expect([end.x, end.y], 'the second finger cancelled the move').toEqual([moved.x, moved.y]);
});

// Phones only (iPhone 15, Pixel 7): the phone layout and the soft keyboard.
test('phone text editing hides chrome, keeps caret inside shrunken visual viewport, and restores chrome on end', { tag: ['@no-chromium', '@iphone', '@pixel'] }, async ({ page, editHost, baseURL }, info) => {
  const vp = page.viewportSize()!;

  // Install a controllable visualViewport proxy before mount so we can simulate iOS Safari's soft keyboard
  // shrinking visualViewport without resizing the layout viewport (surface).
  await page.addInitScript(() => {
    const real = window.visualViewport;
    const listeners = new Map<string, Set<EventListenerOrEventListenerObject>>();
    let override: { width: number; height: number; offsetTop: number; offsetLeft: number } | null = null;
    const proxy = {
      get width() { return override ? override.width : (real?.width ?? window.innerWidth); },
      get height() { return override ? override.height : (real?.height ?? window.innerHeight); },
      get offsetTop() { return override ? override.offsetTop : (real?.offsetTop ?? 0); },
      get offsetLeft() { return override ? override.offsetLeft : (real?.offsetLeft ?? 0); },
      get pageLeft() { return real?.pageLeft ?? 0; },
      get pageTop() { return real?.pageTop ?? 0; },
      get scale() { return real?.scale ?? 1; },
      addEventListener(type: string, fn: EventListenerOrEventListenerObject) {
        let set = listeners.get(type);
        if (!set) { set = new Set(); listeners.set(type, set); }
        set.add(fn);
        real?.addEventListener(type, fn);
      },
      removeEventListener(type: string, fn: EventListenerOrEventListenerObject) {
        listeners.get(type)?.delete(fn);
        real?.removeEventListener(type, fn);
      },
    };
    Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => proxy });
    (window as unknown as Record<string, unknown>).__setKeyboardViewport = (height: number | null, offsetTop = 0) => {
      override = height === null ? null : { width: window.innerWidth, height, offsetTop, offsetLeft: 0 };
      const ev = new Event('resize');
      for (const fn of [...(listeners.get('resize') ?? [])]) {
        if (typeof fn === 'function') fn(ev);
        else fn.handleEvent(ev);
      }
    };
  });

  await openLive(page, editHost.link, baseURL!);
  await expect(dockShown(page)).toBeVisible();
  await expect(page.locator('[data-panel="topBar"]').first()).toBeVisible();
  await expect(page.locator('[data-panel="camera"]').first()).toBeVisible();

  const before = new Set((await hostItems(editHost)).map((i) => i.id));
  await page.locator('[data-panel="dock"] [data-node-id="dock:note"]').first().click();
  const o = await canvasOrigin(page);
  // Place the note in the lower part of the screen, where a soft keyboard will cover it.
  await tap(page, info, { x: o.x + vp.width * 0.5, y: o.y + vp.height * 0.65 });

  let added: Item | undefined;
  await expect.poll(async () => {
    added = (await hostItems(editHost)).find((i) => !before.has(i.id));
    return Boolean(added);
  }, { timeout: 5000, message: 'a new note on the host' }).toBe(true);

  const sink = page.locator('textarea[data-miref-text-sink]').first();
  await expect(sink, 'the text sink has focus').toBeFocused({ timeout: 5000 });

  // All phone chrome panels (top bar, pages, camera, selection, dock) must be hidden while editing.
  for (const panel of ['topBar', 'pages', 'camera', 'selection', 'dock']) {
    await expect(page.locator(`[data-panel="${panel}"]`), `${panel} hidden while editing on phone`).toHaveCount(0);
  }

  // Simulate the soft keyboard opening (shrinking visual viewport to 340px tall).
  const kbHeight = 340;
  await page.evaluate((h) => {
    (window as unknown as { __setKeyboardViewport(h: number | null, top?: number): void }).__setKeyboardViewport(h, 0);
  }, kbHeight);

  const readCaret = () =>
    page.evaluate(() => {
      const raw = window.__miref!.viewer!.app.overlay();
      if (!raw) return null;
      const parsed = JSON.parse(raw) as { parts?: Array<{ kind: string; rect?: [number, number, number, number] }> };
      const part = parsed.parts?.find((p) => p.kind === 'caret');
      return part?.rect ?? null;
    });

  await expect.poll(async () => {
    const c = await readCaret();
    return Boolean(c && c[0] >= 0 && c[0] + c[2] <= vp.width && c[1] >= 0 && c[1] + c[3] <= kbHeight);
  }, { timeout: 5000, message: 'caret panned into uncovered visual viewport above keyboard' }).toBe(true);

  // Type multi-line text so the note grows downward; caret must stay inside the uncovered visual viewport.
  const lines = Array.from({ length: 8 }, (_, i) => `Line ${i + 2}`).join('\n');
  await page.keyboard.type(`\n${lines}`);

  await expect.poll(async () => {
    const c = await readCaret();
    return Boolean(c && c[0] >= 0 && c[0] + c[2] <= vp.width && c[1] >= 0 && c[1] + c[3] <= kbHeight);
  }, { timeout: 5000, message: 'caret stays inside visual viewport after multi-line typing' }).toBe(true);

  // End editing by blurring the text sink (as iOS keyboard ✓ does) and closing the keyboard.
  await page.evaluate(() => {
    (document.querySelector('textarea[data-miref-text-sink]') as HTMLTextAreaElement | null)?.blur();
    (window as unknown as { __setKeyboardViewport(h: number | null, top?: number): void }).__setKeyboardViewport(null);
  });

  // Phone chrome comes back.
  await expect(page.locator('[data-panel="topBar"]').first(), 'topBar returns after edit ends').toBeVisible();
  await expect(page.locator('[data-panel="camera"]').first(), 'camera returns after edit ends').toBeVisible();
  // The note stays selected, so the style bar stands in the tool bar's place (phone layout); Done brings it back.
  await expect(page.locator('[data-panel="selection"] [data-node-id="sel:done"]').first(), 'style bar after edit ends')
    .toBeVisible();
  await page.locator('[data-panel="selection"] [data-node-id="sel:done"]').first().click();
  await expect(dockShown(page), 'dock returns after Done').toBeVisible();

  await expect.poll(async () => (await hostItems(editHost)).find((i) => i.id === added!.id)?.text ?? '',
    { timeout: 5000, message: 'host received multi-line note text' }).toContain('Line 9');
});
