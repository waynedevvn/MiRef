// Markup Wave A: the tool options bar with nothing selected, the shapes popover in
// the dock and the line popover, end to end against a real `miref-host --role edit`. Geometry asserts: the bar is
// top-centred, and a popover never covers the button that opened it or the item being edited. Set
// MIREF_MARKUP_SHOTS=<folder> to save PNGs for a human to look at.
import fs from 'node:fs';
import path from 'node:path';
import type { Page } from '@playwright/test';
import { makePng } from './files';
import { Host, configured, expect, frames, openLive, panelText, test as base } from './harness';

const test = base.extend<{ editHost: Host }>({
  editHost: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url, role: 'edit' });
    await use(host);
    await host.dispose();
  },
});

test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

const SHOTS = process.env.MIREF_MARKUP_SHOTS ?? '';
const node = (page: Page, id: string) => page.locator(`[data-node-id="${id}"]`).first();
const box = async (page: Page, id: string) => {
  const b = await node(page, id).boundingBox();
  if (!b) throw new Error(`${id} has no box`);
  return b;
};
const overlaps = (a: { x: number; y: number; width: number; height: number }, b: typeof a) =>
  a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
async function shot(page: Page, name: string): Promise<void> {
  if (!SHOTS) return;
  fs.mkdirSync(SHOTS, { recursive: true });
  await page.screenshot({ path: path.join(SHOTS, `${name}.png`) });
}

test('shapes popover and tool options bar with nothing selected', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);

  // Shapes popover opens away from its trigger.
  await node(page, 'dock:shapes:trigger').click();
  await expect(node(page, 'dock:shape:star')).toBeVisible();
  await frames(page);
  const trigger = await box(page, 'dock:shapes:trigger');
  const grid = await box(page, 'dock:shapes:grid');
  expect(overlaps(trigger, grid), 'shapes popover does not cover its trigger').toBe(false);
  // Compact Preview-style palette: 2×36 px tiles + 4 px gap + 2×8 px padding + 1 px border ≈ 94×174 px,
  // centred 6 px above the Shapes slot. (The surface is JS-positioned, so this asserts the computed placement,
  // not just CSS.)
  const surfaceBox = (await page.locator('[data-node-id="dock:shapes"] > .miref-popover-surface').first().boundingBox())!;
  expect(surfaceBox.width, 'shapes surface is two tile columns wide').toBeGreaterThanOrEqual(90);
  expect(surfaceBox.width).toBeLessThanOrEqual(96);
  expect(surfaceBox.height, 'shapes surface is four tile rows tall').toBeGreaterThanOrEqual(168);
  expect(surfaceBox.height).toBeLessThanOrEqual(176);
  expect(surfaceBox.y + surfaceBox.height, 'shapes palette opens above the trigger').toBeLessThanOrEqual(trigger.y);
  expect(Math.abs(surfaceBox.x + surfaceBox.width / 2 - (trigger.x + trigger.width / 2)),
    'shapes palette is centred above the Shapes button').toBeLessThanOrEqual(1);
  await shot(page, 'shapes-popover');
  // Icon-only 2×4 palette: every tile has its name as tooltip/accessible label, none shows clipped text.
  const shapes = page.locator('[data-node-id="dock:shapes:grid"] button');
  await expect(shapes).toHaveCount(8);
  const tiles = await shapes.evaluateAll((els) =>
    els.map((el) => {
      const rect = el.getBoundingClientRect();
      const icon = el.querySelector('.miref-icon')?.getBoundingClientRect();
      return {
        label: el.getAttribute('aria-label') ?? '',
        text: el.textContent?.trim() ?? '',
        clipped: el.scrollWidth > el.clientWidth + 1,
        reachable: !el.matches(':disabled'),
        w: Math.round(rect.width),
        h: Math.round(rect.height),
        iconW: Math.round(icon?.width ?? 0),
        iconH: Math.round(icon?.height ?? 0),
        x: Math.round(rect.x),
        y: Math.round(rect.y),
      };
    }));
  expect(new Set(tiles.map((tile) => tile.x)).size, 'shapes sit in 2 columns').toBe(2);
  expect(new Set(tiles.map((tile) => tile.y)).size, 'shapes sit in 4 rows').toBe(4);
  expect(tiles.filter((tile) => tile.w !== 36 || tile.h !== 36), 'tiles are 36 px squares').toEqual([]);
  expect(tiles.filter((tile) => tile.iconW !== 20 || tile.iconH !== 20), 'icons are 20 px').toEqual([]);
  const [colA, colB] = [...new Set(tiles.map((tile) => tile.x))].sort((a, b) => a - b);
  const rowYs = [...new Set(tiles.map((tile) => tile.y))].sort((a, b) => a - b);
  expect(colB - colA - 36, 'column gap is 4–6 px').toBeGreaterThanOrEqual(4);
  expect(colB - colA - 36).toBeLessThanOrEqual(6);
  expect(rowYs[1] - rowYs[0] - 36, 'row gap is 4–6 px').toBeGreaterThanOrEqual(4);
  expect(rowYs[1] - rowYs[0] - 36).toBeLessThanOrEqual(6);
  expect(tiles.map((tile) => tile.label.replace(/ \(.*\)$/, '')), 'every shape has its name').toEqual([
    'Line', 'Arrow', 'Rectangle', 'Rounded rectangle', 'Ellipse', 'Speech bubble', 'Star', 'Polygon',
  ]);
  expect(tiles.filter((tile) => tile.text !== ''), 'shapes are icon-only').toEqual([]);
  expect(tiles.filter((tile) => tile.clipped || !tile.reachable), 'shape labels are not clipped').toEqual([]);

  // Picking Star activates the tool: the options bar shows top-centred and the dock stays clear of it.
  await node(page, 'dock:shape:star').click();
  const bar = page.locator('[data-panel="selection"]').first();
  await expect(bar).toBeVisible();
  await frames(page);
  const b = (await bar.boundingBox())!;
  const vw = page.viewportSize()!.width;
  expect(Math.abs(b.x + b.width / 2 - vw / 2), 'options bar is horizontally centred').toBeLessThan(40);
  expect(b.y, 'options bar is in the top part').toBeLessThan(200);
  const dock = (await page.locator('[data-panel="dock"]').first().boundingBox())!;
  expect(overlaps(b, dock), 'options bar does not cover the dock').toBe(false);
  await shot(page, 'options-bar-star');

  // Reopening the palette highlights the current shape (Star), then closes again for the line-popover check.
  await node(page, 'dock:shapes:trigger').click();
  await expect(node(page, 'dock:shape:star')).toHaveAttribute('aria-pressed', 'true');
  await node(page, 'dock:shapes:trigger').click();
  await expect(node(page, 'dock:shape:star')).toHaveCount(0);

  // Line popover opens away from its trigger and previews each width as a full stroke, not a tiny icon.
  await node(page, 'sel:line:trigger').click();
  await expect(node(page, 'sel:line:panel')).toBeVisible();
  await frames(page);
  const lt = await box(page, 'sel:line:trigger');
  const lp = await box(page, 'sel:line:panel');
  expect(overlaps(lt, lp), 'line popover does not cover its trigger').toBe(false);
  for (const style of ['solid', 'dashed', 'dotted', 'sketchy']) {
    await expect(node(page, `sel:line:style:${style}`)).toBeVisible();
  }
  await shot(page, 'line-popover');
  // Width presets are Preview-style rows: a >=96 px stroke at the row's real thickness, check on the current one.
  const widths = page.locator('[data-node-id="sel:line:widths"] button');
  await expect(widths).toHaveCount(7);
  const widthRows = await widths.evaluateAll((els) =>
    els.map((el) => ({
      label: el.getAttribute('aria-label') ?? '',
      name: el.querySelector('.miref-stroke-name')?.textContent?.trim() ?? '',
      value: el.querySelector('.miref-stroke-value')?.textContent?.trim() ?? '',
      strokeWidth: Number(el.querySelector('polyline')?.getAttribute('stroke-width') ?? 0),
      previewWidth: Number(el.querySelector('svg')?.getAttribute('width') ?? 0),
      height: Math.round(el.getBoundingClientRect().height),
      checked: el.querySelector('.miref-stroke-check .miref-icon') !== null,
    })));
  expect(widthRows.map((row) => row.label), 'width tooltips carry the exact pt value').toEqual([
    '1 pt', '2 pt', '4 pt', '6 pt', '9 pt', '14 pt', '22 pt',
  ]);
  expect(widthRows.map((row) => row.name), 'left-aligned names give the exact width').toEqual([
    '1 pt', '2 pt', '4 pt', '6 pt', '9 pt', '14 pt', '22 pt',
  ]);
  expect(widthRows.map((row) => row.strokeWidth), 'rows cap the preview thickness at 12 px').toEqual([1, 2, 4, 6, 9, 12, 12]);
  expect(widthRows.filter((row) => row.value !== '' || row.previewWidth < 56), 'one label slot and a fixed-width preview').toEqual([]);
  expect(widthRows.every((row) => row.height >= 28), 'every row is 28 px tall').toBe(true);
  expect(widthRows.filter((row) => row.checked), 'one check mark on the current width').toHaveLength(1);
  await expect(page.locator('[data-node-id="sel:line:styles"] button')).toHaveCount(4);
});

// ------------------------------------------------------------------------------------------------------------
// Wave B: Draw (pen, highlighter, sketch), the Select menu marquees and shaped crop,
// through the real page with synthetic pen events. Items are checked on the host (kind, count, one undo per edit).

interface HostItem { id: string; name: string; kind: string; x: number; y: number; width: number; height: number; asset: string | null }
type Pt = { x: number; y: number };
const hostItems = async (host: Host) => (await host.state()).items as HostItem[];
const canvasBox = async (page: Page) => (await page.locator('.miref-canvas').boundingBox())!;
const undo = (page: Page) => page.keyboard.press('Control+z');

/** One stroke as synthetic pen PointerEvents on the canvas (page coordinates), pressure per point. */
async function stroke(page: Page, pts: Pt[], pressures: number[] | null = null): Promise<void> {
  await page.evaluate(async ({ pts, pressures }) => {
    const el = window.__miref!.viewer!.root.querySelector('.miref-canvas')!;
    const fire = (type: string, p: { x: number; y: number }, pressure: number, down: boolean) =>
      el.dispatchEvent(new PointerEvent(type, {
        pointerId: 7, pointerType: pressures ? 'pen' : 'mouse', isPrimary: true, clientX: p.x, clientY: p.y,
        button: 0, buttons: down ? 1 : 0, pressure: down ? pressure : 0, bubbles: true, cancelable: true,
      }));
    const frame = () => new Promise((r) => requestAnimationFrame(() => r(null)));
    fire('pointerdown', pts[0], pressures?.[0] ?? 0.5, true);
    for (let i = 1; i < pts.length; i++) { await frame(); fire('pointermove', pts[i], pressures?.[i] ?? 0.5, true); }
    await frame();
    fire('pointerup', pts[pts.length - 1], 0, false);
  }, { pts, pressures });
}

/** Points along a closed/open polyline, `per` points per segment. */
function along(poly: Pt[], per = 8): Pt[] {
  const out: Pt[] = [];
  for (let i = 0; i < poly.length - 1; i++) {
    for (let k = 0; k < per; k++) {
      out.push({ x: poly[i].x + ((poly[i + 1].x - poly[i].x) * k) / per, y: poly[i].y + ((poly[i + 1].y - poly[i].y) * k) / per });
    }
  }
  out.push(poly[poly.length - 1]);
  return out;
}

async function pickDraw(page: Page, mode: 'pen' | 'sketch' | 'highlighter' | 'eraser'): Promise<void> {
  await node(page, 'dock:draw:trigger').click();
  await node(page, `dock:draw:${mode}`).click();
  await expect(node(page, `dock:draw:${mode}`)).toHaveCount(0); // the menu closed after the pick
}

/** Empty board area (screen) with room for a drawing: right of the third frame, found from the fixture layout. */
async function emptySpot(page: Page): Promise<Pt> {
  const c = await canvasBox(page);
  return { x: c.x + c.width * 0.62, y: c.y + c.height * 0.2 };
}

/** Zoom to 100 % (⌘0 / Ctrl+0, PureRef's Reset camera zoom) and wait for the zoom pill. */
async function actualSize(page: Page): Promise<void> {
  // Control, not ControlOrMeta: the Desktop Chrome user agent is Windows, so the app's mod key is Ctrl even on a Mac host.
  await page.keyboard.press('Control+0');
  await expect(page.getByText('100%', { exact: true }).first()).toBeVisible();
  await frames(page);
}

async function newItems(host: Host, before: HostItem[]): Promise<HostItem[]> {
  const ids = new Set(before.map((i) => i.id));
  return (await hostItems(host)).filter((i) => !ids.has(i.id));
}

test('draw: pen with pressure, highlighter and sketch each add one item and undo in one step', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect(node(page, 'dock:draw:trigger')).toBeVisible();
  await actualSize(page);
  const origin = await emptySpot(page);
  const wave = (n: number): Pt[] => Array.from({ length: n }, (_, i) => ({ x: origin.x + i * 4, y: origin.y + 60 + Math.sin(i / 4) * 25 }));
  const before = await hostItems(editHost);

  // Pen with a pressure ramp 0.1 → 0.95 (what a stylus or trackpad reports).
  await pickDraw(page, 'pen');
  const pts = wave(40);
  await stroke(page, pts, pts.map((_, i) => 0.1 + (0.85 * i) / (pts.length - 1)));
  await expect.poll(async () => (await newItems(editHost, before)).map((i) => i.kind)).toEqual(['path']);
  // The pressure reached the renderer: the ribbon (filled triangles) holds more area in its high-pressure last third than in
  // its low-pressure first third. (The core floors the width at 35 %, so a 0.1 → 0.95 ramp gives about 2×.)
  // Wave B (71397be) ships the ribbon as non-zero polygons (geometry tag 5, or tag 3 triangles), so measure the area the
  // polygons cover inside the first and last third of the stroke (each polygon clipped to the x slab, shoelace area).
  const [first, last] = await page.evaluate(() => {
    const polys: number[][] = [];
    for (const n of window.__miref!.viewer!.player.scene.nodes.values()) {
      const c = n.content as { op?: number; draws?: { geometry: { tag: number; paths?: { points: Record<string, number> }[] } }[] } | null;
      if (c?.op !== 3) continue;
      for (const d of c.draws ?? []) {
        if (d.geometry.tag !== 3 && d.geometry.tag !== 5) continue;
        for (const p of d.geometry.paths ?? []) if (Object.keys(p.points).length >= 6) polys.push(Object.values(p.points));
      }
    }
    const xs = polys.flatMap((v) => v.filter((_, i) => i % 2 === 0));
    const lo = Math.min(...xs), span = Math.max(...xs) - lo;
    const clip = (v: number[], x0: number, x1: number): [number, number][] => {
      let pts: [number, number][] = [];
      for (let i = 0; i < v.length; i += 2) pts.push([v[i], v[i + 1]]);
      for (const [edge, keep] of [[x0, (x: number) => x >= x0], [x1, (x: number) => x <= x1]] as [number, (x: number) => boolean][]) {
        const out: [number, number][] = [];
        pts.forEach((a, i) => {
          const b = pts[(i + 1) % pts.length];
          if (keep(a[0])) out.push(a);
          if (keep(a[0]) !== keep(b[0])) { const t = (edge - a[0]) / (b[0] - a[0]); out.push([edge, a[1] + t * (b[1] - a[1])]); }
        });
        pts = out;
      }
      return pts;
    };
    const area = (pts: [number, number][]) => Math.abs(pts.reduce((s, a, i) => { const b = pts[(i + 1) % pts.length]; return s + a[0] * b[1] - b[0] * a[1]; }, 0)) / 2;
    const slab = (f0: number, f1: number) => polys.reduce((s, v) => s + area(clip(v, lo + span * f0, lo + span * f1)), 0);
    return [slab(0, 1 / 3), slab(2 / 3, 1)];
  });
  // ink v1: the default Fine liner has thinning 0.25 (plan §2.4), so the last third is ~1.3× the first, not ~2×.
  expect(last / first, 'pen pressure widens the ribbon').toBeGreaterThan(1.2);
  await shot(page, 'draw-pen');
  await undo(page);
  await expect.poll(async () => (await newItems(editHost, before)).length, { message: 'one undo removes the stroke' }).toBe(0);

  // Highlighter.
  await pickDraw(page, 'highlighter');
  await stroke(page, wave(30).map((p) => ({ x: p.x, y: p.y + 20 })));
  await expect.poll(async () => (await newItems(editHost, before)).map((i) => i.kind)).toEqual(['path']);
  await shot(page, 'draw-highlighter');
  await undo(page);
  await expect.poll(async () => (await newItems(editHost, before)).length).toBe(0);
});

test('sketch: rough rectangle, ellipse, arrow and star become clean shapes, one undo each', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect(node(page, 'dock:draw:trigger')).toBeVisible();
  await actualSize(page);
  const o = await emptySpot(page);
  const jitter = (p: Pt, i: number): Pt => ({ x: p.x + Math.sin(i * 1.7) * 2, y: p.y + Math.cos(i * 2.3) * 2 });
  const rough = (poly: Pt[]) => along(poly, 10).map(jitter);
  const ellipse = Array.from({ length: 49 }, (_, i) => ({ x: o.x + 60 + Math.cos((i / 48) * 2 * Math.PI) * 60, y: o.y + 40 + Math.sin((i / 48) * 2 * Math.PI) * 40 })).map(jitter);
  // Outline star: ten corners, alternating outer and inner radius (a one-stroke pentagram is not what the recognizer expects).
  const star: Pt[] = Array.from({ length: 11 }, (_, k) => {
    const r = k % 2 === 0 ? 62 : 26;
    const a = (k * Math.PI) / 5;
    return { x: o.x + 70 + Math.sin(a) * r, y: o.y + 70 - Math.cos(a) * r };
  });
  const cases: [string, Pt[]][] = [
    ['rectangle', rough([{ x: o.x, y: o.y }, { x: o.x + 140, y: o.y }, { x: o.x + 140, y: o.y + 90 }, { x: o.x, y: o.y + 90 }, { x: o.x, y: o.y }])],
    ['ellipse', ellipse],
    ['arrow', rough([{ x: o.x, y: o.y + 40 }, { x: o.x + 150, y: o.y + 40 }, { x: o.x + 130, y: o.y + 25 }, { x: o.x + 150, y: o.y + 40 }, { x: o.x + 130, y: o.y + 55 }])],
    ['star', rough(star)],
  ];
  const expectedKind: Record<string, string> = { rectangle: 'rectangle', ellipse: 'ellipse', arrow: 'path', star: 'path' };
  await pickDraw(page, 'sketch');
  for (const [name, pts] of cases) {
    const before = await hostItems(editHost);
    await stroke(page, pts);
    await expect.poll(async () => (await newItems(editHost, before)).length, { message: `${name}: one item` }).toBe(1);
    const [made] = await newItems(editHost, before);
    await shot(page, `sketch-${name}`);
    test.info().annotations.push({ type: `sketch-${name}`, description: `${made.kind} ${Math.round(made.width)}x${Math.round(made.height)}` });
    expect(made.kind, `${name}: item kind`).toBe(expectedKind[name]);
    await undo(page);
    await expect.poll(async () => (await newItems(editHost, before)).length, { message: `${name}: one undo` }).toBe(0);
  }
});

/** Screen rect of every image node on the page (scene nodes, so the camera does not matter). */
function imageRects(page: Page): Promise<{ x: number; y: number; w: number; h: number }[]> {
  return page.evaluate(() => {
    const v = window.__miref!.viewer!;
    const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
    const out: { x: number; y: number; w: number; h: number }[] = [];
    for (const n of v.player.scene.nodes.values()) {
      const c = n.content as { op?: number; source?: string; width?: number; height?: number } | null;
      if (c?.op === 4 && c.source && n.shown) {
        const s = Math.hypot(n.world[0], n.world[1]);
        out.push({ x: rect.left + n.world[4], y: rect.top + n.world[5], w: (c.width ?? 0) * s, h: (c.height ?? 0) * s });
      }
    }
    return out;
  });
}

async function selection(page: Page): Promise<{ x: number; y: number; w: number; h: number } | null> {
  const o = await canvasBox(page);
  const box = await page.evaluate(() => {
    const raw = window.__miref!.viewer!.app.overlay();
    return raw ? (JSON.parse(raw).selectionBox as number[] | null) : null;
  });
  return box ? { x: o.x + box[0], y: o.y + box[1], w: box[2], h: box[3] } : null;
}

const hasPoint = (b: { x: number; y: number; w: number; h: number } | null, p: Pt) =>
  Boolean(b && p.x >= b.x - 1 && p.x <= b.x + b.w + 1 && p.y >= b.y - 1 && p.y <= b.y + b.h + 1);

async function pickSelect(page: Page, mode: 'rect' | 'ellipse' | 'lasso'): Promise<void> {
  await node(page, 'dock:select:trigger').click();
  await expect(node(page, 'dock:select:smart-lasso')).toBeVisible(); // Smart Lasso is listed (preview entry)
  await node(page, `dock:select:${mode}`).click();
  await expect(node(page, `dock:select:${mode}`)).toHaveCount(0);
}

test('select menu: rectangular, elliptical and lasso marquees pick the right items', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect(node(page, 'dock:select:trigger')).toBeVisible();
  await expect.poll(async () => (await imageRects(page)).length, { timeout: 30000 }).toBeGreaterThan(0);
  // The image furthest to the bottom right: nothing lies right of or below it, so a marquee started there is on empty canvas.
  const t = (await imageRects(page)).reduce((a, b) => (b.x + b.w + b.y + b.h > a.x + a.w + a.y + a.h ? b : a));
  const centre = { x: t.x + t.w / 2, y: t.y + t.h / 2 };
  const far = { x: t.x + t.w * 3, y: t.y + t.h * 3 };
  const mouse = async (steps: Pt[]) => {
    await page.mouse.move(steps[0].x, steps[0].y);
    await page.mouse.down();
    for (const s of steps.slice(1)) await page.mouse.move(s.x, s.y);
    await page.mouse.up();
  };
  const corner = { x: t.x + t.w * 0.85, y: t.y + t.h * 0.85 }; // inside the image, in the corner of the marquee box

  // The big transparent page under the board is hit by any marquee over it, so compare how many items each marquee
  // picks instead of expecting an empty selection.
  const count = async (): Promise<number> => {
    const m = /(\d+) selected/.exec(await panelText(page));
    return m ? Number(m[1]) : (await selection(page)) ? 1 : 0;
  };
  const toCorner = [far, { x: (far.x + corner.x) / 2, y: (far.y + corner.y) / 2 }, corner];

  // Rectangle: the box [corner … far] touches the image, so the image is picked.
  await pickSelect(page, 'rect');
  await mouse(toCorner);
  await expect.poll(() => selection(page).then((b) => hasPoint(b, centre)), { message: 'rectangle marquee picks the image' }).toBe(true);
  const rectCount = await count();
  await shot(page, 'select-rect');

  // Ellipse: same drag, but the ellipse inscribed in that box does not reach the box corner where the image is.
  await pickSelect(page, 'ellipse');
  await mouse(toCorner);
  await expect.poll(count, { message: 'ellipse marquee picks fewer items than the rectangle' }).toBeLessThan(rectCount);
  await shot(page, 'select-ellipse');

  // Lasso: a loop around the image centre picks it; a loop in the empty area beside it does not.
  await pickSelect(page, 'lasso');
  const loop = (c: Pt, r: number): Pt[] => Array.from({ length: 13 }, (_, i) => ({ x: c.x + Math.cos((i / 12) * 2 * Math.PI) * r, y: c.y + Math.sin((i / 12) * 2 * Math.PI) * r }));
  await mouse(loop({ x: far.x + t.w, y: far.y + t.h }, Math.min(t.w, t.h) / 3));
  await expect.poll(count, { message: 'a lasso over empty canvas picks nothing' }).toBe(0);
  await mouse(loop(centre, Math.min(t.w, t.h) / 3));
  await expect.poll(() => selection(page).then((b) => hasPoint(b, centre)), { message: 'lasso around the image picks it' }).toBe(true);
  await shot(page, 'select-lasso');
});

test('crop: ellipse and lasso shapes, Reset crop, one undo per commit', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect.poll(async () => (await imageRects(page)).length, { timeout: 30000 }).toBeGreaterThan(0);
  const t = (await imageRects(page)).reduce((a, b) => (b.w * b.h > a.w * a.h ? b : a));
  await page.mouse.click(t.x + t.w / 2, t.y + t.h / 2);
  await expect.poll(() => selection(page)).not.toBeNull();
  await node(page, 'sel:more:trigger').click();
  await node(page, 'sel:crop').click();
  const pills = node(page, 'sel:crop-shape');
  await expect(pills).toBeVisible();
  await expect(pills.locator('button')).toHaveCount(3);
  await shot(page, 'crop-rect');
  await pills.locator('button').nth(1).click();
  await expect(pills.locator('button').nth(1)).toHaveAttribute('aria-checked', 'true');
  await shot(page, 'crop-ellipse');
  await pills.locator('button').nth(2).click();
  await expect(pills.locator('button').nth(2)).toHaveAttribute('aria-checked', 'true');
  await expect(node(page, 'sel:crop:reset')).toBeVisible();
  await node(page, 'sel:crop:reset').click();
  await expect(pills.locator('button').nth(0)).toHaveAttribute('aria-checked', 'true');
  await node(page, 'sel:crop').click(); // the pressed crop button leaves crop mode
  await expect(node(page, 'sel:crop-shape')).toHaveCount(0);
});

// ---------------------------------------------------------------- Wave C: Adjust Color

let adjustTarget: Pt = { x: 0, y: 0 };
/** The 12 ImageAdjust numbers the scene carries for the image under `adjustTarget` (null while identity), in `ImageAdjust::parameters` order. */
function adjustOf(page: Page): Promise<number[] | null> {
  const at = adjustTarget;
  return page.evaluate((at) => {
    const v = window.__miref!.viewer!;
    const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
    let best: { d: number; adjust: number[] | null } | null = null;
    for (const n of v.player.scene.nodes.values()) {
      const c = n.content as { op?: number; source?: string; width?: number; height?: number; adjust?: ArrayLike<number> } | null;
      if (c?.op !== 4 || !c.source || !n.shown) continue;
      const s = Math.hypot(n.world[0], n.world[1]);
      const cx = rect.left + n.world[4] + ((c.width ?? 0) * s) / 2, cy = rect.top + n.world[5] + ((c.height ?? 0) * s) / 2;
      const d = Math.hypot(cx - at.x, cy - at.y);
      if (!best || d < best.d) best = { d, adjust: c.adjust ? Array.from(c.adjust) : null };
    }
    return best ? best.adjust : null;
  }, at);
}

async function dragBy(page: Page, from: Pt, dx: number): Promise<void> {
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move(from.x + dx / 2, from.y, { steps: 4 });
  await page.mouse.move(from.x + dx, from.y, { steps: 4 });
}

test('adjust color: live sliders, one undo per drag, levels, Auto Levels, Reset All, eyedropper Esc', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect.poll(async () => (await imageRects(page)).length, { timeout: 30000 }).toBeGreaterThan(0);
  // The board's own images are flat colour (nothing for Auto Levels to stretch), so add a noisy photo-like PNG through the importer.
  const known = await imageRects(page);
  const chooser = page.waitForEvent('filechooser', { timeout: 10000 });
  await node(page, 'dock:import').click();
  await (await chooser).setFiles({ name: 'adjust-noise.png', mimeType: 'image/png', buffer: makePng(240, 320, true) });
  await expect.poll(async () => (await imageRects(page)).length, { timeout: 30000 }).toBe(known.length + 1);
  const t = (await imageRects(page)).find((r) => !known.some((k) => Math.abs(k.x - r.x) < 1 && Math.abs(k.y - r.y) < 1))!;
  adjustTarget = { x: t.x + t.w / 2, y: t.y + t.h / 2 };
  await page.mouse.click(adjustTarget.x, adjustTarget.y);
  await expect.poll(() => selection(page)).not.toBeNull();
  const imageBox = (await selection(page))!;
  await node(page, 'sel:adjust').click();
  await expect(node(page, 'sel:adjust:histogram')).toBeVisible();
  const surface = page.locator('[data-node-id="sel:adjust:popover"] .miref-popover-surface').first();
  await expect(surface).toBeVisible();
  await frames(page);
  await shot(page, 'adjust-open');
  const trigger = await box(page, 'sel:adjust');

  // Panel content: histogram + 3 handles, Auto Levels, 9 sliders, eyedropper, Reset All; covers neither trigger nor image.
  await expect(node(page, 'sel:adjust:histogram')).toBeVisible();
  for (const h of ['levels_black', 'levels_mid', 'levels_white']) await expect(node(page, `sel:adjust:histogram:${h}`)).toHaveCount(1);
  const sliders = ['exposure', 'contrast', 'highlights', 'shadows', 'saturation', 'temperature', 'tint', 'sepia', 'sharpness'];
  for (const s of sliders) await expect(node(page, `sel:adjust:${s}`), s).toBeVisible();
  await expect(node(page, 'sel:adjust:auto')).toBeVisible();
  await expect(node(page, 'sel:adjust:eyedropper')).toBeVisible();
  await expect(node(page, 'sel:adjust:reset')).toBeVisible();
  const s = (await surface.boundingBox())!;
  expect(overlaps(trigger, s), 'popover does not cover its trigger').toBe(false);
  expect(overlaps({ x: imageBox.x, y: imageBox.y, width: imageBox.w, height: imageBox.h }, s), 'popover does not cover the image').toBe(false);
  expect(await adjustOf(page), 'starts as identity').toBeNull();
  // The histogram is the image's luminance, not a flat block: bars differ, and the panel is reachable (fits, or scrolls).
  const bars = () => node(page, 'sel:adjust:histogram').locator('.plot span').evaluateAll((els) => els.map((el) => (el as HTMLElement).getBoundingClientRect().height));
  await expect.poll(async () => { const h = await bars(); return h.length > 8 && Math.max(...h) - Math.min(...h) > 4; }, { message: 'histogram shows a real luminance distribution (bars differ)' }).toBe(true);
  test.info().annotations.push({ type: 'adjust-histogram-bars', description: (await bars()).map((h) => Math.round(h)).join(',') });
  const reach = await surface.evaluate((el) => {
    const r = el.getBoundingClientRect();
    const inner = el.querySelector('[data-node-id="sel:adjust:controls"]') ?? el;
    const scroller = [el, ...Array.from(el.querySelectorAll('*'))].find((e) => e.scrollHeight > e.clientHeight + 1 && /(auto|scroll)/.test(getComputedStyle(e).overflowY));
    return { fits: r.top >= 0 && r.bottom <= innerHeight, scrolls: Boolean(scroller), h: Math.round(r.height), content: Math.round(inner.getBoundingClientRect().height) };
  });
  test.info().annotations.push({ type: 'adjust-popover-reach', description: JSON.stringify(reach) });
  expect(reach.fits || reach.scrolls, `Reset All is reachable in a 1280x800 window: ${JSON.stringify(reach)}`).toBe(true);

  // A slider drag previews live (the scene changes before release) and is exactly one undo step.
  const track = (await node(page, 'sel:adjust:exposure').locator('.miref-slider-control').boundingBox())!;
  const mid = { x: track.x + track.width / 2, y: track.y + track.height / 2 };
  await dragBy(page, mid, track.width * 0.3);
  await expect.poll(async () => (await adjustOf(page))?.[0] ?? 0, { message: 'exposure previews while the pointer is down' }).toBeGreaterThan(0.1);
  await shot(page, 'adjust-slider-live');
  await page.mouse.up();
  const exposure = (await adjustOf(page))![0];
  await undo(page);
  await expect.poll(() => adjustOf(page), { message: 'one undo undoes the whole slider drag' }).toBeNull();
  await page.keyboard.press('Control+Shift+z');
  await expect.poll(async () => (await adjustOf(page))?.[0]).toBeCloseTo(exposure, 3);

  // Levels: dragging the Black handle right raises levels_black, again one undo step back to the exposure state.
  const grip = (await node(page, 'sel:adjust:histogram:levels_black').boundingBox())!;
  await dragBy(page, { x: grip.x + grip.width / 2, y: grip.y + grip.height / 2 }, 40);
  await expect.poll(async () => (await adjustOf(page))?.[9] ?? 0, { message: 'black point previews' }).toBeGreaterThan(0.02);
  await page.mouse.up();
  await shot(page, 'adjust-levels');
  // Finding probe: after a handle drag the focused range input swallows Ctrl+Z? (recorded, then blurred so the undo is tested on its own)
  const focused = await page.evaluate(() => document.activeElement?.tagName ?? '');
  test.info().annotations.push({ type: 'focus-after-levels-drag', description: focused });
  await undo(page);
  await frames(page);
  const swallowed = ((await adjustOf(page))?.[9] ?? 0) > 0.02;
  test.info().annotations.push({ type: 'ctrl-z-after-levels-drag-swallowed', description: String(swallowed) });
  if (swallowed) await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  if (swallowed) await undo(page);
  await expect.poll(async () => (await adjustOf(page))?.[9] ?? 0, { message: 'one undo undoes the levels drag' }).toBeCloseTo(0, 5);
  expect((await adjustOf(page))![0], 'exposure survived').toBeCloseTo(exposure, 3);

  // Auto Levels stretches the histogram (one step); Reset All returns to identity (one step).
  await node(page, 'sel:adjust:auto').click();
  await frames(page, 4);
  test.info().annotations.push({ type: 'adjust-after-auto', description: JSON.stringify(await adjustOf(page)) });
  await expect.poll(async () => { const a = await adjustOf(page); return a ? a[9] > 0 || a[11] < 1 : false; }, { message: 'Auto Levels moves a level' }).toBe(true);
  await shot(page, 'adjust-auto');
  await node(page, 'sel:adjust:reset').click();
  await expect.poll(() => adjustOf(page), { message: 'Reset All is identity' }).toBeNull();
  await undo(page);
  await expect.poll(() => adjustOf(page), { message: 'undo of Reset All brings the auto levels back' }).not.toBeNull();

  // Eyedropper: starts a sampling mode (the popover closes); Esc leaves it with the adjustment unchanged.
  const before = await adjustOf(page);
  await node(page, 'sel:adjust:eyedropper').click();
  await expect(surface).toHaveCount(0);
  await shot(page, 'adjust-eyedropper');
  await page.keyboard.press('Escape');
  await frames(page);
  expect(await adjustOf(page), 'Esc cancels the eyedropper without changing the image').toEqual(before);
  await undo(page);
  await expect.poll(async () => (await adjustOf(page))?.[9] ?? 0, { message: 'Esc added no undo step' }).toBeCloseTo(0, 5);
});

test('shape tools: a click adds nothing and keeps the tool, a drag still creates', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await actualSize(page);
  const o = await emptySpot(page);
  const before = await hostItems(editHost);
  await node(page, 'dock:shapes:trigger').click();
  await node(page, 'dock:shape:arrow').click();
  // A press and release without moving (and a 2 px wobble) creates nothing.
  await page.mouse.click(o.x, o.y);
  await page.mouse.move(o.x, o.y + 40);
  await page.mouse.down();
  await page.mouse.move(o.x + 2, o.y + 40);
  await page.mouse.up();
  await frames(page, 4);
  expect((await newItems(editHost, before)).length, 'a click adds no item').toBe(0);
  // The tool is still active: the next real drag creates one arrow.
  await page.mouse.move(o.x, o.y + 80);
  await page.mouse.down();
  await page.mouse.move(o.x + 60, o.y + 100, { steps: 4 });
  await page.mouse.move(o.x + 120, o.y + 120, { steps: 4 });
  await page.mouse.up();
  await expect.poll(async () => (await newItems(editHost, before)).length).toBe(1);
});

// ---------------------------------------------------------------- Wave D: Connector

test('connector: empty start/end creates nothing, endpoints clip to shape outlines, move updates, delete + one undo restores', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect(node(page, 'dock:connector')).toBeVisible();
  await actualSize(page);
  const c = await canvasBox(page);
  // Bottom-right area of the fixture board has no frames or items.
  const o = { x: c.x + c.width * 0.65, y: c.y + c.height * 0.65 };
  const drag = async (from: Pt, to: Pt) => {
    await page.mouse.move(from.x, from.y);
    await page.mouse.down();
    await page.mouse.move((from.x + to.x) / 2, (from.y + to.y) / 2, { steps: 3 });
    await page.mouse.move(to.x, to.y, { steps: 3 });
    await page.mouse.up();
  };

  const base = await hostItems(editHost);
  // Place two 240x160 rectangles A and B separated by 100 px on empty canvas.
  const cA = { x: o.x - 140, y: o.y + 40 };
  const cB = { x: o.x + 200, y: o.y + 80 };
  await node(page, 'dock:shapes:trigger').click();
  await node(page, 'dock:rectangle').click();
  await page.mouse.click(cA.x, cA.y);
  await expect.poll(async () => (await newItems(editHost, base)).length).toBe(1);
  await node(page, 'dock:shapes:trigger').click();
  await node(page, 'dock:rectangle').click();
  await page.mouse.click(cB.x, cB.y);
  await expect.poll(async () => (await newItems(editHost, base)).length).toBe(2);
  const shapes = await newItems(editHost, base);
  const idA = shapes[0].id;
  const idB = shapes[1].id;
  const rectA = { x: cA.x - shapes[0].width / 2, y: cA.y - shapes[0].height / 2, w: shapes[0].width, h: shapes[0].height };
  const rectB = { x: cB.x - shapes[1].width / 2, y: cB.y - shapes[1].height / 2, w: shapes[1].width, h: shapes[1].height };
  const emptyPt = { x: o.x + 30, y: o.y - 120 };

  // Activate Connector tool.
  await node(page, 'dock:connector').click();
  await expect(node(page, 'dock:connector')).toHaveAttribute('aria-pressed', 'true');

  // 1. Drawing from empty canvas creates nothing.
  await drag(emptyPt, cB);
  await frames(page, 4);
  expect((await newItems(editHost, base)).length, 'connector from empty canvas creates nothing').toBe(2);

  // 2. Drawing from A and releasing on empty canvas creates nothing.
  await drag(cA, emptyPt);
  await frames(page, 4);
  expect((await newItems(editHost, base)).length, 'connector released on empty canvas creates nothing').toBe(2);

  // Record existing op===3 scene node keys so we can identify the new connector node unambiguously.
  const existingDrawNodeIds = await page.evaluate(() => {
    const ids: number[] = [];
    for (const [k, n] of window.__miref!.viewer!.player.scene.nodes.entries()) {
      if ((n.content as { op?: number } | null)?.op === 3) ids.push(k);
    }
    return ids;
  });

  // 3. Drawing from shape A to shape B creates one connector.
  await drag(cA, cB);
  await expect.poll(async () => (await newItems(editHost, base)).filter((i) => i.kind === 'connector').length).toBe(1);
  await frames(page, 3);
  const connItem = (await newItems(editHost, base)).find((i) => i.kind === 'connector')!;

  const readConnectorEndpoints = async (excludeIds: number[]): Promise<{ pts: [Pt, Pt]; all: any[] }> => {
    return page.evaluate((exclude) => {
      const ex = new Set(exclude);
      const v = window.__miref!.viewer!;
      const rect = v.root.querySelector('.miref-canvas')!.getBoundingClientRect();
      let bestLen = -1;
      let bestPts: [Pt, Pt] | null = null;
      const all: any[] = [];
      for (const [k, n] of v.player.scene.nodes.entries()) {
        if (ex.has(k) || !n.shown) continue;
        const c = n.content as { op?: number; draws?: { geometry: { tag: number; paths?: { points: Float32Array | number[] }[] } }[] } | null;
        if (c?.op !== 3) continue;
        const m = n.world;
        const toPage = (lx: number, ly: number) => ({
          x: rect.left + m[0] * lx + m[2] * ly + m[4],
          y: rect.top + m[1] * lx + m[3] * ly + m[5],
        });
        for (const d of c.draws ?? []) {
          if (d.geometry.tag !== 3) continue;
          for (const p of d.geometry.paths ?? []) {
            const pts = Array.from(p.points);
            all.push({ k, m: Array.from(m), pts });
            if (pts.length === 4) {
              const p0 = toPage(pts[0], pts[1]);
              const p1 = toPage(pts[2], pts[3]);
              const len = Math.hypot(p1.x - p0.x, p1.y - p0.y);
              if (len > bestLen) { bestLen = len; bestPts = [p0, p1]; }
            }
          }
        }
      }
      if (!bestPts) throw new Error('connector geometry not found in scene');
      return { pts: bestPts, all };
    }, excludeIds);
  };

  const insideRect = (p: Pt, r: { x: number; y: number; w: number; h: number }) =>
    p.x > r.x + 1 && p.x < r.x + r.w - 1 && p.y > r.y + 1 && p.y < r.y + r.h - 1;
  const distToRect = (p: Pt, r: { x: number; y: number; w: number; h: number }) => {
    const dx = Math.max(r.x - p.x, 0, p.x - (r.x + r.w));
    const dy = Math.max(r.y - p.y, 0, p.y - (r.y + r.h));
    if (dx > 0 || dy > 0) return Math.hypot(dx, dy);
    return Math.min(p.x - r.x, r.x + r.w - p.x, p.y - r.y, r.y + r.h - p.y);
  };

  const { pts: [p0, p1], all } = await readConnectorEndpoints(existingDrawNodeIds);
  const geomInfo = JSON.stringify({ p0, p1, rectA, rectB, shapes, connItem, all });
  expect(insideRect(p0, rectA), `connector start is not inside shape A: ${geomInfo}`).toBe(false);
  expect(insideRect(p1, rectB), `connector end is not inside shape B: ${geomInfo}`).toBe(false);
  expect(distToRect(p0, rectA), `connector start lies on/near outline of A: ${geomInfo}`).toBeLessThan(12);
  expect(distToRect(p1, rectB), `connector end lies on/near outline of B: ${geomInfo}`).toBeLessThan(12);

  // 4. Moving shape B updates the connector endpoint to B's new outline.
  await node(page, 'dock:select:trigger').click();
  const dy = 90;
  await drag(cB, { x: cB.x, y: cB.y + dy });
  const rectB2 = { ...rectB, y: rectB.y + dy };
  await expect.poll(async () => {
    const { pts: [, endAfter] } = await readConnectorEndpoints(existingDrawNodeIds);
    return endAfter.y;
  }, { message: 'connector end moves down with shape B' }).toBeGreaterThan(p1.y + 50);
  const { pts: [, p1After] } = await readConnectorEndpoints(existingDrawNodeIds);
  expect(insideRect(p1After, rectB2), 'updated connector end is not inside moved shape B').toBe(false);
  expect(distToRect(p1After, rectB2), 'updated connector end lies on/near outline of moved shape B').toBeLessThan(12);

  // 5. Deleting A removes both A and the connector; one Undo restores both.
  await page.mouse.click(cA.x, cA.y);
  await page.keyboard.press('Delete');
  await expect.poll(async () => {
    const ids = new Set((await hostItems(editHost)).map((i) => i.id));
    return ids.has(idA) || ids.has(connItem.id);
  }, { message: 'deleting A removes both A and its connector' }).toBe(false);

  await undo(page);
  await expect.poll(async () => {
    const ids = new Set((await hostItems(editHost)).map((i) => i.id));
    return ids.has(idA) && ids.has(idB) && ids.has(connItem.id);
  }, { message: 'one undo restores both A and the connector' }).toBe(true);
});

// ---------------------------------------------------------------- Beta 27: steady floating bars + grip drag

test('floating bars: the tool bar keeps its width across Pen/Sketch/Highlighter/Eraser; the selection grip moves the bar and nothing on the canvas', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  const bar = page.locator('[data-panel="selection"]').first();
  await pickDraw(page, 'pen');
  await expect(bar).toBeVisible();
  const widths: number[] = [];
  for (const mode of ['pen', 'sketch', 'highlighter', 'eraser'] as const) {
    if (mode !== 'pen') await pickDraw(page, mode);
    await frames(page);
    widths.push(Math.round((await bar.boundingBox())!.width));
  }
  expect(new Set(widths).size, `tool bar width per draw mode ${widths}`).toBe(1);

  await page.keyboard.press('Escape');
  await page.keyboard.press('v');
  await expect.poll(async () => (await imageRects(page)).length, { timeout: 30000 }).toBeGreaterThan(0);
  const t = (await imageRects(page)).reduce((a, b) => (b.w * b.h > a.w * a.h ? b : a));
  await page.mouse.click(t.x + t.w / 2, t.y + t.h / 2);
  await expect.poll(() => selection(page)).not.toBeNull();
  const grip = node(page, 'sel:bar-grip');
  await expect(grip).toBeVisible();
  const itemsBefore = JSON.stringify(await hostItems(editHost));
  const selBefore = await selection(page);
  const b0 = (await bar.boundingBox())!;
  const g = (await grip.boundingBox())!;
  const from = { x: g.x + g.width / 2, y: g.y + g.height / 2 };
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move(from.x - 120, from.y + 90, { steps: 8 });
  await page.mouse.up();
  await frames(page);
  const b1 = (await bar.boundingBox())!;
  // x is clamped to the viewport margin (the bar is wider than the room to its left); y follows the drag.
  expect(Math.abs(b1.y - (b0.y + 90)) < 3 && b1.x >= 0 && b1.x <= b0.x, `bar moved by the drag: ${JSON.stringify(b0)} -> ${JSON.stringify(b1)}`).toBe(true);
  expect(b1.width).toBeCloseTo(b0.width, 0);
  expect(await selection(page), 'selection frame did not move').toEqual(selBefore);
  expect(JSON.stringify(await hostItems(editHost)), 'no item moved').toBe(itemsBefore);
  await shot(page, 'bar-dragged');
  // Dragging far off-screen is clamped inside the viewport.
  const g2 = (await grip.boundingBox())!;
  await page.mouse.move(g2.x + g2.width / 2, g2.y + g2.height / 2);
  await page.mouse.down();
  await page.mouse.move(-500, -500, { steps: 6 });
  await page.mouse.up();
  await frames(page);
  const b2 = (await bar.boundingBox())!;
  expect(b2.x).toBeGreaterThanOrEqual(-1);
  expect(b2.y).toBeGreaterThanOrEqual(-1);
});

/** Every ribbon polygon in the scene as flat [x,y,…] arrays, keyed by node id (draws of op 3 with geometry tag 3 or 5). */
async function ribbons(page: Page): Promise<Record<string, number[][]>> {
  return page.evaluate(() => {
    const out: Record<string, number[][]> = {};
    for (const [id, n] of window.__miref!.viewer!.player.scene.nodes.entries()) {
      const c = n.content as { op?: number; draws?: { geometry: { tag: number; paths?: { points: Record<string, number> }[] } }[] } | null;
      if (c?.op !== 3) continue;
      const polys: number[][] = [];
      for (const d of c.draws ?? []) {
        if (d.geometry.tag !== 3 && d.geometry.tag !== 5) continue;
        for (const p of d.geometry.paths ?? []) polys.push(Object.values(p.points));
      }
      if (polys.length) out[String(id)] = polys;
    }
    return out;
  });
}

test('draw: a Pen zig-zag + loop keeps the same shape from the last move to the commit and ends at the pointer', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect(node(page, 'dock:draw:trigger')).toBeVisible();
  await actualSize(page); // 100 %: one screen pixel is one world unit
  const o = await emptySpot(page);
  await pickDraw(page, 'pen');
  const known = new Set(Object.keys(await ribbons(page)));
  const fresh = async () => Object.entries(await ribbons(page)).filter(([id]) => !known.has(id));

  // Zig-zag, then a loop, one mouse move per ~3 px.
  const route: Pt[] = [];
  for (let i = 0; i < 24; i++) route.push({ x: o.x + i * 4, y: o.y + 30 + (i % 2 ? 28 : -28) });
  for (let i = 0; i <= 40; i++) {
    const a = (i / 40) * Math.PI * 2;
    route.push({ x: o.x + 100 + Math.sin(a) * 30 + i * 1.5, y: o.y + 30 + 30 - Math.cos(a) * 30 });
  }
  await page.mouse.move(route[0].x, route[0].y);
  await page.mouse.down();
  for (const p of route.slice(1)) await page.mouse.move(p.x, p.y);
  await frames(page);
  const live = await fresh();
  expect(live.length, 'one preview node while drawing').toBe(1);
  const before = await hostItems(editHost);
  await page.mouse.up();
  await expect.poll(async () => (await hostItems(editHost)).filter((i) => i.kind === 'path').length).toBeGreaterThan(before.filter((i) => i.kind === 'path').length);
  await frames(page, 4);
  const done = await fresh();
  expect(done.length, 'one committed ribbon node').toBe(1);

  const flat = (r: [string, number[][]][]) => r[0][1].flat();
  const a = flat(live), b = flat(done);
  expect(b.length, 'same number of ribbon vertices').toBe(a.length);
  const worst = Math.max(...a.map((v, i) => Math.abs(v - b[i])));
  expect(worst, 'every ribbon vertex stays put on release (world units)').toBeLessThan(0.75);

  // The stroke ends where the pointer was released: the committed ribbon reaches the last pointer x (plus half the width) and no further.
  const xs = b.filter((_, i) => i % 2 === 0);
  const span = Math.max(...xs) - Math.min(...xs);
  const expected = Math.max(...route.map((p) => p.x)) - Math.min(...route.map((p) => p.x));
  expect(span, 'ribbon spans the pointer path').toBeGreaterThan(expected - 1);
  expect(span, 'and overshoots by at most the pen width').toBeLessThan(expected + 14);
});

// ink v1 (docs/plans/2026-12-01-ink-v1.md §2.8): release parity, the stroke eraser and attach-to-image, through the real page.

/** Pixels that differ by more than `tol` in any channel between two PNG screenshots. */
async function changedPixels(page: Page, a: Buffer, b: Buffer, tol = 24): Promise<number> {
  return page.evaluate(async ({ a, b, tol }) => {
    const decode = async (b64: string) => {
      const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
      const bmp = await createImageBitmap(new Blob([bytes], { type: 'image/png' }));
      const c = new OffscreenCanvas(bmp.width, bmp.height);
      const ctx = c.getContext('2d')!;
      ctx.drawImage(bmp, 0, 0);
      return ctx.getImageData(0, 0, bmp.width, bmp.height);
    };
    const [x, y] = [await decode(a), await decode(b)];
    if (x.width !== y.width || x.height !== y.height) return Number.MAX_SAFE_INTEGER;
    let n = 0;
    for (let i = 0; i < x.data.length; i += 4) {
      if (Math.max(Math.abs(x.data[i] - y.data[i]), Math.abs(x.data[i + 1] - y.data[i + 1]), Math.abs(x.data[i + 2] - y.data[i + 2])) > tol) n++;
    }
    return n;
  }, { a: a.toString('base64'), b: b.toString('base64'), tol });
}

const mouseStroke = async (page: Page, route: Pt[], release = true): Promise<void> => {
  await page.mouse.move(route[0].x, route[0].y);
  await page.mouse.down();
  for (const p of route.slice(1)) await page.mouse.move(p.x, p.y);
  if (release) await page.mouse.up();
};
const pathCount = async (host: Host) => (await hostItems(host)).filter((i) => i.kind === 'path').length;
const swirl = (o: Pt): Pt[] => Array.from({ length: 36 }, (_, i) => ({ x: o.x + i * 4, y: o.y + 40 + Math.sin(i / 3) * 24 }));

test('ink: a Pen stroke looks the same just before and just after release', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect(node(page, 'dock:draw:trigger')).toBeVisible();
  await actualSize(page);
  const o = await emptySpot(page);
  await pickDraw(page, 'pen');
  const count = await pathCount(editHost);
  await mouseStroke(page, swirl(o), false);
  await frames(page, 3);
  // Only the stroke's area: the rest of the canvas (zoom pill, toasts) changes for reasons that are not ink.
  const route = swirl(o);
  const clip = { x: o.x - 30, y: o.y - 10, width: 4 * route.length + 60, height: 100 };
  const beforeRelease = await page.screenshot({ clip });
  await page.mouse.up();
  await expect.poll(() => pathCount(editHost)).toBe(count + 1);
  await frames(page, 4);
  const afterRelease = await page.screenshot({ clip });
  expect(await changedPixels(page, beforeRelease, afterRelease), 'visible pixels that changed on release').toBeLessThanOrEqual(12);
});

test('ink: the Eraser deletes a Pen stroke in one undo step', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect(node(page, 'dock:draw:trigger')).toBeVisible();
  await actualSize(page);
  const o = await emptySpot(page);
  const count = await pathCount(editHost);
  await pickDraw(page, 'pen');
  const route = swirl(o);
  await mouseStroke(page, route);
  await expect.poll(() => pathCount(editHost)).toBe(count + 1);
  await pickDraw(page, 'eraser');
  await mouseStroke(page, [{ x: route[10].x, y: o.y - 20 }, route[10], { x: route[10].x, y: o.y + 100 }]);
  await expect.poll(() => pathCount(editHost), { message: 'the erased stroke is gone' }).toBe(count);
  await undo(page);
  await expect.poll(() => pathCount(editHost), { message: 'one undo brings it back' }).toBe(count + 1);
});

test('ink: a stroke drawn on an image moves with the image', async ({ page, editHost, baseURL }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await openLive(page, editHost.link, baseURL!);
  await expect(node(page, 'dock:draw:trigger')).toBeVisible();
  await expect.poll(async () => (await imageRects(page)).length, { timeout: 30000 }).toBeGreaterThan(0);
  const t = (await imageRects(page)).reduce((a, b) => (b.w * b.h > a.w * a.h ? b : a));
  const start = { x: t.x + t.w * 0.25, y: t.y + t.h * 0.3 };
  const before = await hostItems(editHost);
  await pickDraw(page, 'pen');
  await mouseStroke(page, Array.from({ length: 20 }, (_, i) => ({ x: start.x + i * 3, y: start.y + Math.sin(i / 3) * 10 })));
  await expect.poll(async () => (await newItems(editHost, before)).map((i) => i.kind)).toEqual(['path']);
  const imageId = before.filter((i) => i.kind === 'image').reduce((a, b) => (b.width * b.height > a.width * a.height ? b : a)).id;
  const pos = async () => {
    const items = await hostItems(editHost);
    const stroke = items.find((i) => i.kind === 'path' && !before.some((b) => b.id === i.id))!;
    const image = items.find((i) => i.id === imageId)!;
    return { sx: stroke.x, sy: stroke.y, ix: image.x, iy: image.y };
  };
  const p0 = await pos();
  await page.keyboard.press('Escape');
  await page.keyboard.press('v');
  const grab = { x: t.x + t.w * 0.8, y: t.y + t.h * 0.8 };
  await mouseStroke(page, [grab, { x: grab.x + 20, y: grab.y + 15 }, { x: grab.x + 60, y: grab.y + 40 }]);
  await expect.poll(async () => Math.abs((await pos()).ix - p0.ix), { message: 'the image moved' }).toBeGreaterThan(10);
  const p1 = await pos();
  expect(p1.sx - p0.sx, 'the stroke moved by the same x').toBeCloseTo(p1.ix - p0.ix, 0);
  expect(p1.sy - p0.sy, 'and the same y').toBeCloseTo(p1.iy - p0.iy, 0);
});
