import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createServer, type ViteDevServer } from 'vite';
import { chromium, type Browser, type Page } from '@playwright/test';

const here = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(here, '../..');
const fixturesDir = path.resolve(here, '../fixtures/panels');

const FIXTURE_NAMES = [
  'topBar',
  'camera',
  'pages',
  'minimap',
  'toasts',
  'share',
  'slideshow',
  'player',
  'empty',
  'importChoice',
] as const;

function loadFixture(name: string): Record<string, unknown> {
  return JSON.parse(fs.readFileSync(path.join(fixturesDir, `${name}.json`), 'utf8'));
}

interface HarnessApi {
  mountPanels(panels: Record<string, unknown>, opts?: { touch?: boolean; themeCss?: string }): void;
  unmount(): void;
  getCalls(): Array<{ panel: string; id: string; value: unknown }>;
  clearCalls(): void;
  getWarnings(): string[];
  clearWarnings(): void;
  getCanvasPointerDowns(): number;
}

describe('panel host & widgets', () => {
  let server: ViteDevServer;
  let browser: Browser;
  let page: Page;
  let url: string;

  beforeAll(async () => {
    server = await createServer({
      root: webRoot,
      configFile: path.join(webRoot, 'vite.config.ts'),
      server: { port: 0, strictPort: false, host: '127.0.0.1' },
      logLevel: 'silent',
    });
    await server.listen();
    const addr = server.httpServer?.address();
    if (!addr || typeof addr === 'string') throw new Error('failed to start vite dev server');
    url = `http://127.0.0.1:${addr.port}/tests/ui/harness.html`;
    browser = await chromium.launch({ headless: true });
    page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
    await page.goto(url, { waitUntil: 'networkidle' });
  }, 30000);

  afterAll(async () => {
    await browser?.close();
    await server?.close();
  });

  it('renders every fixture panel with zero unknown-widget warnings', async () => {
    for (const name of FIXTURE_NAMES) {
      const fixture = loadFixture(name);
      await page.evaluate(
        ([panelName, tree]) => {
          const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
          api.mountPanels({ [panelName as string]: tree }, { touch: false });
        },
        [name, fixture] as const
      );

      const result = await page.evaluate((panelName) => {
        const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
        const container = document.querySelector(`[data-panel="${panelName}"]`);
        return {
          warnings: api.getWarnings(),
          hasPanel: container !== null,
          childCount: container?.querySelectorAll('[data-node-id]').length ?? 0,
        };
      }, name);

      expect(result.warnings, `warnings for ${name}`).toEqual([]);
      expect(result.hasPanel, `mounted container for ${name}`).toBe(true);
      expect(result.childCount, `rendered nodes for ${name}`).toBeGreaterThan(0);
    }
  });

  it('dispatches button clicks, tab picks, toast dismiss, dialog close and slide dots via App.ui', async () => {
    const panels = {
      camera: loadFixture('camera'),
      pages: loadFixture('pages'),
      toasts: loadFixture('toasts'),
    };
    await page.evaluate((p) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels(p, { touch: false });
    }, panels);

    // ActionButton click
    await page.click('[data-node-id="camera:fit"]');
    // IconButton click
    await page.click('[data-node-id="camera:zoom-in"]');
    // Tabs click
    await page.click('[data-node-id="pages:tabs"] [data-tab-value="page-2"]');
    // Toast dismiss click
    await page.click('[data-toast-dismiss="toasts:item:1"]');

    const calls = await page.evaluate(() => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      return { calls: api.getCalls(), canvasHits: api.getCanvasPointerDowns() };
    });

    expect(calls.calls).toEqual([
      { panel: 'camera', id: 'camera:fit', value: null },
      { panel: 'camera', id: 'camera:zoom-in', value: null },
      { panel: 'pages', id: 'pages:tabs', value: 'page-2' },
      { panel: 'toasts', id: 'toasts:item:1', value: null },
    ]);
    expect(calls.canvasHits).toBe(0);

    // Dialog close click
    await page.evaluate((share) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels({ share }, { touch: false });
    }, { id: 'share', widget: { type: 'dialog', title: 'Share' }, children: [] });
    await page.click('[data-dialog-close="share"]');

    const shareCalls = await page.evaluate(() => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      return api.getCalls();
    });
    expect(shareCalls).toEqual([{ panel: 'share', id: 'share', value: null }]);

    // Slideshow dot + exit click
    await page.evaluate((slideshow) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels({ slideshow }, { touch: false });
    }, loadFixture('slideshow'));
    await page.click('[data-node-id="slideshow:dot:2"]');
    await page.click('[data-node-id="slideshow:exit"]');

    const slideCalls = await page.evaluate(() => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      return api.getCalls();
    });
    expect(slideCalls).toEqual([
      { panel: 'slideshow', id: 'slideshow:dot:2', value: null },
      { panel: 'slideshow', id: 'slideshow:exit', value: null },
    ]);
  });

  it('places the focus exit (overlay) bottom right, draws no unplaced panel, and names widget parts', async () => {
    await page.setViewportSize({ width: 393, height: 852 });
    await page.evaluate((slideshow) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels({
        overlay: { id: 'focus:exit', widget: { type: 'actionButton', label: 'Exit focus mode', icon: 'eye.svg', shortcut: 'F', kind: 'ghost', disabled: false }, children: [] },
        gallery: { id: 'gallery', widget: { type: 'stack', gap: 4 }, children: [] },
        slideshow,
      }, { touch: true });
    }, loadFixture('slideshow'));
    const res = await page.evaluate(() => {
      const exit = document.querySelector('[data-panel="overlay"] [data-node-id="focus:exit"]')?.getBoundingClientRect();
      return {
        exit: exit ? { right: exit.right, bottom: exit.bottom } : null,
        gallery: document.querySelector('[data-panel="gallery"]'),
        dot: document.querySelector('[data-node-id="slideshow:dot:1"]')?.getAttribute('aria-label') ?? null,
      };
    });
    expect(res.gallery).toBeNull();
    expect(res.exit).not.toBeNull();
    expect(res.exit!.right).toBeGreaterThan(393 - 80);
    expect(res.exit!.bottom).toBeGreaterThan(852 - 80);
    expect(res.dot).toMatch(/^2 of \d+$/);
    await page.setViewportSize({ width: 1280, height: 800 });
  });

  it('dispatches slider drag with numeric value', async () => {
    await page.evaluate((player) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels({ player }, { touch: false });
    }, loadFixture('player'));

    const slider = page.locator('[data-node-id="player:seek"] .miref-slider-control');
    const box = await slider.boundingBox();
    expect(box).not.toBeNull();
    if (!box) return;

    await page.mouse.move(box.x + box.width * 0.25, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width * 0.75, box.y + box.height / 2, { steps: 5 });
    await page.mouse.up();

    const calls = await page.evaluate(() => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      return api.getCalls();
    });
    const seekCalls = calls.filter((c) => c.panel === 'player' && c.id === 'player:seek');
    expect(seekCalls.length).toBeGreaterThanOrEqual(2);
    // Wave C: the release emits a final `null` (the commit that closes the drag's one undo step).
    expect(seekCalls[seekCalls.length - 1].value, 'release commits with null').toBeNull();
    const numeric = seekCalls.filter((c) => c.value !== null);
    const lastVal = numeric[numeric.length - 1].value as number;
    expect(typeof lastVal).toBe('number');
    // player:seek range is [0, 18]; 75% is ~13.5
    expect(lastVal).toBeGreaterThan(12);
    expect(lastVal).toBeLessThan(15);
  });

  it('steps frames with arrows on the focused player timeline', async () => {
    await page.evaluate((player) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels({ player }, { touch: false });
      api.clearCalls();
    }, loadFixture('player'));

    await page.locator('[data-node-id="player:seek"] input').focus();
    await page.keyboard.press('ArrowLeft');
    await page.keyboard.press('ArrowRight');

    const calls = await page.evaluate(() => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      return api.getCalls();
    });
    expect(calls.filter((c) => c.panel === 'player')).toEqual([
      { panel: 'player', id: 'player:prev-frame', value: null },
      { panel: 'player', id: 'player:next-frame', value: null },
    ]);
  });

  it('dispatches field edit on Enter with updated string value', async () => {
    await page.evaluate((topBar) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels({ topBar }, { touch: false });
    }, loadFixture('topBar'));

    const input = page.locator('[data-node-id="topbar:title"] input');
    await input.click();
    await input.fill('Pirate Ghost Ship');
    await input.press('Enter');

    const calls = await page.evaluate(() => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      return api.getCalls();
    });
    expect(calls).toEqual([{ panel: 'topBar', id: 'topbar:title', value: 'Pirate Ghost Ship' }]);
  });

  it('handles Popover, Menu, Button, AvatarStack, Minimap, Stepper, TextStyled, Group, Tooltip', async () => {
    const synthetic = {
      // Mounted in the share slot: the host draws only the panels it has a place for.
      share: {
        id: 'wrap',
        widget: { type: 'group', title: 'Actions' },
        children: [
          {
            id: 'styled',
            widget: { type: 'textStyled', text: '42%', tone: 'normal', style: 'tabularValue' },
            children: [],
          },
          {
            id: 'peers',
            widget: {
              type: 'avatarStack',
              members: [
                { id: 'peer-1', initials: 'WT', peerIndex: 0, name: 'Wayne', online: true, active: false },
                { id: 'peer-2', initials: 'KP', peerIndex: 1, name: 'Kien', online: false, active: true },
              ],
            },
            children: [],
          },
          {
            id: 'tip',
            widget: { type: 'tooltip', text: 'Hint', shortcut: 'F' },
            children: [],
          },
          {
            id: 'step',
            widget: { type: 'stepper', label: 'Timer', value: '15s', canDecrease: true, canIncrease: true },
            children: [],
          },
          {
            id: 'pop',
            widget: {
              type: 'popover',
              open: true,
              trigger: {
                id: 'pop:trigger',
                widget: { type: 'button', label: 'More', icon: null, shortcut: null, selected: false, disabled: false, danger: false, swatch: null },
                children: [],
              },
            },
            children: [
              {
                id: 'pop:menu',
                widget: { type: 'menu' },
                children: [
                  {
                    id: 'menu:fit',
                    widget: { type: 'button', label: 'Fit all', icon: 'fit-all.svg', shortcut: '0', selected: false, disabled: false, danger: false, swatch: null },
                    children: [],
                  },
                ],
              },
            ],
          },
        ],
      },
      minimap: loadFixture('minimap'),
    };

    await page.evaluate((p) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels(p, { touch: false, themeCss: ':root { --accent: #dca74e; }' });
    }, synthetic);

    await page.click('[data-node-id="menu:fit"]');
    await page.click('[data-node-id="peers"] button >> nth=0');
    await page.click('[data-node-id="step"] button >> nth=1');
    const minimapBox = await page.locator('[data-node-id="minimap:canvas"]').boundingBox();
    expect(minimapBox).not.toBeNull();
    if (minimapBox) {
      await page.mouse.click(minimapBox.x + minimapBox.width / 2, minimapBox.y + minimapBox.height / 2);
    }

    const res = await page.evaluate(() => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      const accent = getComputedStyle(document.documentElement).getPropertyValue('--accent').trim();
      const hasTip = document.querySelector('[data-node-id="tip"]') !== null;
      return { calls: api.getCalls(), warnings: api.getWarnings(), accent, hasTip };
    });

    expect(res.warnings).toEqual([]);
    expect(res.accent).toBe('#dca74e');
    expect(res.hasTip).toBe(true);
    expect(res.calls[0]).toEqual({ panel: 'share', id: 'menu:fit', value: null });
    expect(res.calls[1]).toEqual({ panel: 'share', id: 'peers', value: 'peer-1' });
    expect(res.calls[2]).toEqual({ panel: 'share', id: 'step', value: 1 });
    expect(res.calls[3].panel).toBe('minimap');
    expect(res.calls[3].id).toBe('minimap:canvas');
    const pt = res.calls[3].value as [number, number];
    expect(pt[0]).toBeCloseTo(0.5, 1);
    expect(pt[1]).toBeCloseTo(0.5, 1);
  });

  it('renders nothing and warns once per unknown widget type, and hides minimap under 600px', async () => {
    const unknownPanel = {
      share: {
        id: 'root',
        widget: { type: 'stack', gap: 4 },
        children: [
          { id: 'u1', widget: { type: 'mysteryWidget', foo: 1 }, children: [] },
          { id: 'u2', widget: { type: 'mysteryWidget', foo: 2 }, children: [] },
        ],
      },
      minimap: loadFixture('minimap'),
    };

    await page.setViewportSize({ width: 500, height: 800 });
    await page.evaluate((p) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.mountPanels(p, { touch: true });
    }, unknownPanel);

    const check = await page.evaluate(() => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      return {
        warnings: api.getWarnings(),
        u1: document.querySelector('[data-node-id="u1"]'),
        u2: document.querySelector('[data-node-id="u2"]'),
        minimap: document.querySelector('[data-panel="minimap"]'),
      };
    });

    expect(check.u1).toBeNull();
    expect(check.u2).toBeNull();
    expect(check.minimap).toBeNull();
    expect(check.warnings.filter((w) => w.includes('mysteryWidget'))).toHaveLength(1);
  });

  it('supports hierarchy row drag to reorder, reparent into group, outdent to root, Esc cancel, and touch long-press', async () => {
    await page.setViewportSize({ width: 1280, height: 800 });
    const layersTree = {
      id: 'layers',
      widget: { type: 'stack', gap: 8 },
      children: [
        { id: 'layers:title', widget: { type: 'text', text: 'Layers', tone: 'normal' }, children: [] },
        {
          id: 'layers:list',
          widget: { type: 'stack', gap: 2 },
          children: [
            {
              id: 'layers:row:group:g1',
              widget: { type: 'row', gap: 2 },
              children: [
                {
                  id: 'layers:item:group:g1',
                  widget: { type: 'button', label: 'Group 1', icon: 'group.svg', shortcut: null, selected: false, disabled: false, danger: false, swatch: null },
                  children: [],
                },
              ],
            },
            {
              id: 'layers:row:indent:c1',
              widget: { type: 'row', gap: 2 },
              children: [
                {
                  id: 'layers:item:c1',
                  widget: { type: 'button', label: 'Child 1', icon: 'import-media.svg', shortcut: null, selected: false, disabled: false, danger: false, swatch: null },
                  children: [],
                },
              ],
            },
            {
              id: 'layers:row:a1',
              widget: { type: 'row', gap: 2 },
              children: [
                {
                  id: 'layers:item:a1',
                  widget: { type: 'button', label: 'Top A', icon: 'import-media.svg', shortcut: null, selected: false, disabled: false, danger: false, swatch: null },
                  children: [],
                },
              ],
            },
            {
              id: 'layers:row:b1',
              widget: { type: 'row', gap: 2 },
              children: [
                {
                  id: 'layers:item:b1',
                  widget: { type: 'button', label: 'Top B', icon: 'import-media.svg', shortcut: null, selected: false, disabled: false, danger: false, swatch: null },
                  children: [],
                },
              ],
            },
          ],
        },
      ],
    };

    await page.evaluate((tree) => {
      const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
      api.clearCalls();
      api.mountPanels({ layers: tree }, { touch: false });
    }, layersTree);

    const box = async (sel: string) => {
      const r = await page.locator(sel).boundingBox();
      if (!r) throw new Error(`missing ${sel}`);
      return r;
    };

    const g1 = await box('[data-node-id="layers:row:group:g1"]');
    const c1 = await box('[data-node-id="layers:row:indent:c1"]');
    const a1 = await box('[data-node-id="layers:row:a1"]');
    const b1 = await box('[data-node-id="layers:row:b1"]');
    const list = await box('.miref-layers-list');

    // 1. Drag b1 onto top half of a1 -> layers:reorder:b1:a1 (and no click emitted).
    await page.mouse.move(b1.x + 80, b1.y + b1.height / 2);
    await page.mouse.down();
    await page.mouse.move(a1.x + 80, a1.y + 4, { steps: 4 });
    await expect.poll(() =>
      page.locator('[data-node-id="layers:row:a1"]').evaluate((el) => el.classList.contains('is-drop-before')),
    ).toBe(true);
    await expect.poll(() => page.locator('.miref-layer-drag-ghost').count()).toBe(1);
    await page.mouse.up();

    // 2. Drag a1 onto group row g1 -> layers:reparent:a1:group:g1.
    await page.mouse.move(a1.x + 80, a1.y + a1.height / 2);
    await page.mouse.down();
    await page.mouse.move(g1.x + 80, g1.y + g1.height / 2, { steps: 4 });
    await expect.poll(() =>
      page.locator('[data-node-id="layers:row:group:g1"]').evaluate((el) => el.classList.contains('is-drop-into')),
    ).toBe(true);
    await page.mouse.up();

    // 3. Drag indented c1 to left gutter -> layers:reparent:c1:root.
    await page.mouse.move(c1.x + 80, c1.y + c1.height / 2);
    await page.mouse.down();
    await page.mouse.move(list.x + 6, c1.y + c1.height / 2, { steps: 4 });
    await expect.poll(() =>
      page.locator('.miref-layers-list').evaluate((el) => el.getAttribute('data-drop-root')),
    ).toBe('true');
    await page.mouse.up();

    // 4. Esc cancels an active drag without emitting.
    await page.mouse.move(b1.x + 80, b1.y + b1.height / 2);
    await page.mouse.down();
    await page.mouse.move(a1.x + 80, a1.y + 4, { steps: 4 });
    await page.keyboard.press('Escape');
    await expect.poll(() => page.locator('.miref-layer-drag-ghost').count()).toBe(0);
    await page.mouse.up();

    // 5. Touch long-press activates drag after 500 ms and emits reorder on pointerup.
    await page.evaluate(
      ({ sx, sy, ex, ey }) => {
        const src = document.querySelector('[data-node-id="layers:item:b1"]') as HTMLElement;
        src.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, pointerId: 7, pointerType: 'touch', button: 0, buttons: 1, clientX: sx, clientY: sy }));
        window.setTimeout(() => {
          window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, pointerId: 7, pointerType: 'touch', button: 0, buttons: 1, clientX: ex, clientY: ey }));
          window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, cancelable: true, pointerId: 7, pointerType: 'touch', button: 0, buttons: 0, clientX: ex, clientY: ey }));
        }, 560);
      },
      { sx: b1.x + 80, sy: b1.y + b1.height / 2, ex: a1.x + 80, ey: a1.y + 4 },
    );

    await expect.poll(async () => {
      const calls = await page.evaluate(() => (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest.getCalls());
      return calls.length;
    }).toBe(4);

    const calls = await page.evaluate(() => (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest.getCalls());
    expect(calls).toEqual([
      { panel: 'layers', id: 'layers:reorder:b1:a1', value: null },
      { panel: 'layers', id: 'layers:reparent:a1:group:g1', value: null },
      { panel: 'layers', id: 'layers:reparent:c1:root', value: null },
      { panel: 'layers', id: 'layers:reorder:b1:a1', value: null },
    ]);
  });
});
