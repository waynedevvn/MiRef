import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createServer, type ViteDevServer } from 'vite';
import { chromium, type Browser, type Page } from '@playwright/test';

const here = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(here, '../../..');
const fixturesDir = path.resolve(here, '../../fixtures/panels');

function loadFixture(name: string): Record<string, unknown> {
  return JSON.parse(fs.readFileSync(path.join(fixturesDir, `${name}.json`), 'utf8'));
}

interface LayoutHarness {
  mount(cfg: Record<string, unknown>): void;
  setAnchors(next: Record<string, unknown> | null): void;
  setTextEditing(editing: boolean): void;
  setChromePinned(pinned?: boolean): void;
  pushEffects(batch: unknown[]): void;
  applyEffects(batch: unknown[]): void;
  emitEffectsOnNextUi(batch: unknown[]): void;
  emitEffectsOnNextUiKey(batch: unknown[]): void;
  getRecords(): Array<{ method: string; args: unknown[] }>;
  clearRecords(): void;
  getSyncEffects(): Array<{ effects: Array<{ kind: string; [k: string]: unknown }>; synchronous: boolean }>;
  getDeferredEffects(): Array<Array<{ kind: string; [k: string]: unknown }>>;
  getWarnings(): string[];
  focusTextSink(text?: string, start?: number, end?: number): void;
  getTextSinkState(): { focused: boolean; start: number; end: number };
}

describe('E11 PanelHost anchors, synchronous effects, uiKey, focusUi & keepTextFocus', () => {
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
    url = `http://127.0.0.1:${addr.port}/tests/ui/layout/harness.html`;
    browser = await chromium.launch({ headless: true });
    page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
    await page.goto(url, { waitUntil: 'networkidle' });
  }, 30000);

  afterAll(async () => {
    await browser?.close();
    await server?.close();
  });

  it('mounts comments beside the board or selected item and as a single phone sheet', async () => {
    const thread = (title: string) => ({
      id: 'comments', widget: { type: 'stack', gap: 8 },
      children: [{ id: 'comments:title', widget: { type: 'text', text: title, tone: 'normal' }, children: [] }],
    });
    const panels = { comments: thread('Board comments'), itemComments: thread('Item comments') };
    const mount = async (item: boolean) => {
      await page.evaluate(({ panels, item }) => {
        const h = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        h.mount({
          panels: item ? panels : { comments: panels.comments },
          anchors: { selectionBox: [110, 150, 100, 80], topLabelLift: 0 },
        });
      }, { panels, item });
    };

    await page.setViewportSize({ width: 1280, height: 800 });
    await mount(true);
    expect(await page.getByRole('heading', { name: 'Board comments' }).isVisible()).toBe(true);
    const item = page.locator('[data-panel="itemComments"]');
    expect((await item.boundingBox())?.x).toBeGreaterThan(210);

    await page.setViewportSize({ width: 375, height: 800 });
    await mount(true);
    const sheet = page.getByRole('dialog', { name: 'Item comments' });
    expect(await sheet.isVisible()).toBe(true);
    expect(await page.getByRole('heading', { name: 'Board comments' }).count()).toBe(0);
    await sheet.getByRole('button', { name: 'Close' }).focus();
    await page.keyboard.press('Escape');
    const calls = await page.evaluate(() => (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest.getRecords());
    expect(calls).toContainEqual({ method: 'ui', args: ['itemComments', 'comments:item-close', null] });

    await mount(false);
    expect(await page.getByRole('dialog', { name: 'Board comments' }).isVisible()).toBe(true);
    await page.setViewportSize({ width: 1280, height: 800 });
  });

  it('places selection bar and contextMenu from E5 overlay anchors (prop and app.overlay())', async () => {
    const selTree = loadFixture('editor-selection-image');
    const ctxTree = loadFixture('editor-contextMenu-canvas');

    // 1. Anchors via app.overlay() JSON (no geometry maths in TS)
    await page.evaluate(
      ([selection]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.mount({
          panels: { selection },
          overlays: [{ cursor: 'default', selectionBox: [500, 420, 200, 120], topLabelLift: 24, contextMenuAt: null, parts: [] }],
          touch: false,
        });
      },
      [selTree] as const,
    );
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // next frame

    const aboveRect = await page.locator('[data-panel="selection"]').boundingBox();
    expect(aboveRect).not.toBeNull();
    // Centered over x=500..700 (center 600), sitting above y=420 - 24 - 40 = 356
    expect(aboveRect!.x + aboveRect!.width / 2).toBeCloseTo(600, -1);
    expect(aboveRect!.y + aboveRect!.height).toBeLessThanOrEqual(360);

    // 2. When selectionBox is near the top edge, selection bar flips below the box
    await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.setAnchors({ selectionBox: [500, 50, 200, 100], topLabelLift: 0, contextMenuAt: null });
    });
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // next frame
    const belowRect = await page.locator('[data-panel="selection"]').boundingBox();
    expect(belowRect).not.toBeNull();
    expect(belowRect!.y).toBeGreaterThanOrEqual(185);

    // 3. Context menu anchored at contextMenuAt and clamped inside viewport near bottom-right
    await page.evaluate(
      ([contextMenu]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.mount({
          panels: { contextMenu },
          anchors: { selectionBox: null, topLabelLift: 0, contextMenuAt: [1250, 780] },
          touch: false,
        });
      },
      [ctxTree] as const,
    );
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // next frame
    const ctxRect = await page.locator('.miref-slot-contextmenu').boundingBox();
    expect(ctxRect).not.toBeNull();
    expect(ctxRect!.x + ctxRect!.width).toBeLessThanOrEqual(1280 - 11);
    expect(ctxRect!.y + ctxRect!.height).toBeLessThanOrEqual(800 - 11);
  });

  it('forwards ALL drained effects synchronously after app.ui and app.uiKey and runs focusUiNode', async () => {
    const propsTree = loadFixture('editor-properties');
    const allEffects = [
      { kind: 'copy', text: 'https://miref.e18.us/b/test' },
      { kind: 'openUrl', url: 'https://example.com' },
      { kind: 'title', text: 'Updated Board' },
      { kind: 'pickFile', purpose: 'add-media', extensions: ['png'], multiple: true },
      { kind: 'readClipboard' },
      { kind: 'media', id: 'vid-1', asset: 'abc', playing: true, time: 0, seek: null, loop: true, muted: false, volume: 1, speed: 1 },
      { kind: 'focusUi', id: 'properties:name' },
    ];

    // Via InputController (afterInput)
    await page.evaluate(
      ([properties]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.mount({
          panels: { properties },
          touch: false,
          useInput: true,
          uiKeyHandled: true,
        });
      },
      [propsTree] as const,
    );
    await page.evaluate((fx) => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.emitEffectsOnNextUi(fx);
    }, allEffects);

    await page.click('[data-node-id="properties:ratio"]');

    const afterClick = await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      const active = document.activeElement;
      return {
        syncBatches: api.getSyncEffects(),
        focusedInputId: active?.closest('[data-node-id]')?.getAttribute('data-node-id') ?? null,
      };
    });

    expect(afterClick.syncBatches).toHaveLength(1);
    expect(afterClick.syncBatches[0].synchronous).toBe(true);
    expect(afterClick.syncBatches[0].effects.map((e) => e.kind)).toEqual([
      'copy',
      'openUrl',
      'title',
      'pickFile',
      'readClipboard',
      'media',
      'focusUi',
    ]);
    expect(afterClick.focusedInputId).toBe('properties:name');

    // Now test uiKey through InputController + focusUi(null) returning focus to canvas
    await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.clearRecords();
      api.emitEffectsOnNextUiKey([
        { kind: 'copy', text: 'from-uiKey' },
        { kind: 'focusUi', id: null },
      ]);
    });

    await page.keyboard.press('Enter');

    const afterKey = await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      return {
        records: api.getRecords(),
        syncBatches: api.getSyncEffects(),
        activeTag: document.activeElement?.tagName ?? null,
      };
    });

    expect(afterKey.records.some((r) => r.method === 'uiKey' && r.args[0] === 'properties' && r.args[1] === 'properties:name' && r.args[2] === 'Enter')).toBe(true);
    expect(afterKey.syncBatches).toHaveLength(2);
    expect(afterKey.syncBatches[1].synchronous).toBe(true);
    expect(afterKey.syncBatches[1].effects.map((e) => e.kind)).toEqual(['copy', 'focusUi']);
    expect(afterKey.activeTag).not.toBe('INPUT');

    // Standalone PanelHost with onEffects prop (without InputController)
    await page.evaluate(
      ([properties, fx]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.mount({
          panels: { properties },
          touch: false,
          useInput: false,
          useOnEffects: true,
        });
        api.emitEffectsOnNextUi(fx);
      },
      [propsTree, allEffects] as const,
    );
    await page.click('[data-node-id="properties:ratio"]');
    const standalone = await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      const active = document.activeElement;
      return {
        syncBatches: api.getSyncEffects(),
        focusedInputId: active?.closest('[data-node-id]')?.getAttribute('data-node-id') ?? null,
      };
    });
    expect(standalone.syncBatches).toHaveLength(1);
    expect(standalone.syncBatches[0].synchronous).toBe(true);
    expect(standalone.syncBatches[0].effects).toHaveLength(allEffects.length);
    expect(standalone.focusedInputId).toBe('properties:name');
  });

  it('the selection bar grip moves the bar, clamps it inside the window and resets on double-click', async () => {
    const selection = loadFixture('editor-selection-image');
    await page.evaluate(
      ([tree]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.mount({
          panels: { selection: tree },
          overlays: [{ cursor: 'default', selectionBox: [500, 420, 200, 120], topLabelLift: 24, contextMenuAt: null, parts: [] }],
          touch: false,
        });
      },
      [selection] as const,
    );
    const frame = () => page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r()))));
    await frame();
    const bar = page.locator('[data-panel="selection"]');
    const home = (await bar.boundingBox())!;
    const grip = (await page.locator('[data-node-id="sel:bar-grip"]').boundingBox())!;
    const [gx, gy] = [grip.x + grip.width / 2, grip.y + grip.height / 2];
    await page.mouse.move(gx, gy);
    await page.mouse.down();
    await page.mouse.move(gx - 120, gy + 60);
    await frame();
    const moved = (await bar.boundingBox())!;
    expect(Math.abs(moved.x - (home.x - 120))).toBeLessThanOrEqual(1);
    expect(Math.abs(moved.y - (home.y + 60))).toBeLessThanOrEqual(1);
    await page.mouse.move(gx + 90000, gy + 90000);
    await frame();
    await page.mouse.up();
    const far = (await bar.boundingBox())!;
    expect(far.x + far.width).toBeLessThanOrEqual(1280);
    expect(far.y + far.height).toBeLessThanOrEqual(800);
    // A moved bar stays put when the item moves, until reset.
    await page.evaluate(() => {
      (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest.setAnchors({
        selectionBox: [100, 100, 200, 120], topLabelLift: 0, contextMenuAt: null,
      });
    });
    await frame();
    expect(await bar.boundingBox()).toEqual(far);
    await page.locator('[data-node-id="sel:bar-grip"]').dblclick();
    await frame();
    const reset = (await bar.boundingBox())!;
    expect(reset.x).not.toBe(far.x);
    expect(reset.y).toBeLessThan(far.y);
  });

  it('keeps text-sink focus and selection when clicking formatting buttons in the selection bar (Finding 12)', async () => {
    const selNote = loadFixture('editor-selection-note');
    await page.evaluate(
      ([selection]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.mount({
          panels: { selection },
          anchors: { selectionBox: [400, 320, 260, 140], topLabelLift: 0, contextMenuAt: null },
          touch: false,
        });
        api.focusTextSink('Hello world', 0, 5);
        api.clearRecords();
      },
      [selNote] as const,
    );

    await page.click('[data-node-id="sel:bold"]');
    await page.click('[data-node-id="sel:italic"]');
    await page.click('[data-node-id="sel:underline"]');

    const result = await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      return {
        sink: api.getTextSinkState(),
        uiIds: api.getRecords().filter((r) => r.method === 'ui').map((r) => r.args[1]),
      };
    });

    expect(result.sink.focused).toBe(true);
    expect(result.sink.start).toBe(0);
    expect(result.sink.end).toBe(5);
    expect(result.uiIds).toEqual(['sel:bold', 'sel:italic', 'sel:underline']);
  });

  it('keeps font presets clear of the scrolling toolbar and returns Escape to the text editor', async () => {
    const selection = loadFixture('editor-selection-note') as { children: Array<{ id: string; widget: Record<string, unknown> }> };
    const stepper = selection.children.find(({ id }) => id === 'sel:font-size')!;
    stepper.widget.options = Array.from({ length: 30 }, (_, i) => ({ label: String(i + 12), value: String(i + 12) }));
    await page.evaluate((selection) => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.mount({
        panels: { selection },
        anchors: { selectionBox: [400, 320, 260, 140] },
        textEditing: true,
      });
      api.focusTextSink('Hello world', 0, 5);
    }, selection);

    const bar = page.getByRole('toolbar').filter({ has: page.getByRole('combobox', { name: 'Font size' }) });
    await bar.evaluate((el) => { el.style.maxWidth = '220px'; });
    expect(await bar.evaluate((el) => el.scrollWidth)).toBeGreaterThan(await bar.evaluate((el) => el.clientWidth));
    const input = bar.getByRole('combobox', { name: 'Font size' });
    await input.focus();
    await input.press('ArrowDown');
    const list = page.getByRole('listbox', { name: 'Font size' });
    await expect.poll(() => list.evaluate((el) => getComputedStyle(el).position)).toBe('fixed');
    const [toolbar, popup] = await Promise.all([bar.boundingBox(), list.boundingBox()]);
    expect(popup!.y >= toolbar!.y + toolbar!.height || popup!.y + popup!.height <= toolbar!.y).toBe(true);

    await input.press('End');
    expect(await input.evaluate((el) => el.matches(':focus-visible'))).toBe(true);
    const last = list.getByRole('option', { name: '41', exact: true });
    expect(await input.getAttribute('aria-activedescendant')).toBe(await last.getAttribute('id'));
    await expect.poll(async () => {
      const [lastRect, listRect] = await Promise.all([last.boundingBox(), list.boundingBox()]);
      return {
        topClipped: Math.max(0, listRect!.y - lastRect!.y),
        bottomClipped: Math.max(0, lastRect!.y + lastRect!.height - listRect!.y - listRect!.height),
      };
    }).toEqual({ topClipped: 0, bottomClipped: 0 });

    await input.press('Escape');
    expect(await list.count()).toBe(0);
    expect(await page.evaluate(() => document.activeElement?.id)).toBe('text-sink');
  });

  it('hides phone chrome while textEditing is true and restores it on end, leaving desktop unchanged', async () => {
    const panels = {
      topBar: loadFixture('editor-topBar'),
      pages: loadFixture('pages'),
      camera: loadFixture('editor-camera'),
      selection: loadFixture('editor-selection-note'),
      dock: loadFixture('editor-dock'),
    };
    const countChrome = () =>
      page.evaluate(() => ({
        topBar: document.querySelectorAll('[data-panel="topBar"]').length,
        pages: document.querySelectorAll('[data-panel="pages"]').length,
        camera: document.querySelectorAll('[data-panel="camera"]').length,
        selection: document.querySelectorAll('[data-panel="selection"]').length,
        dock: document.querySelectorAll('[data-panel="dock"]').length,
      }));

    // Desktop (1280x800): chrome stays visible while textEditing is true.
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.evaluate((p) => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.mount({ panels: p, touch: false, textEditing: true });
    }, panels);
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // next frame
    const desktopCounts = await countChrome();
    expect(desktopCounts.topBar).toBeGreaterThan(0);
    expect(desktopCounts.pages).toBe(1);
    expect(desktopCounts.camera).toBe(1);
    expect(desktopCounts.selection).toBe(1);
    expect(desktopCounts.dock).toBe(1);

    // Phone (390x844), compact trees: the style bar stands in the tool bar's place while something is selected;
    // all chrome hides during textEditing and comes back when editing ends.
    const phonePanels = {
      topBar: loadFixture('phone-topBar'),
      pages: loadFixture('phone-pages'),
      camera: loadFixture('phone-camera'),
      selection: loadFixture('phone-selection-note'),
      dock: loadFixture('phone-dock'),
    };
    await page.setViewportSize({ width: 390, height: 844 });
    await page.evaluate((p) => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.mount({ panels: p, touch: true, textEditing: false });
    }, phonePanels);
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // next frame
    expect(await countChrome()).toEqual({ topBar: 1, pages: 1, camera: 1, selection: 1, dock: 0 });

    await page.evaluate(() => {
      (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest.setTextEditing(true);
    });
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // next frame
    expect(await countChrome()).toEqual({ topBar: 0, pages: 0, camera: 0, selection: 0, dock: 0 });

    await page.evaluate(() => {
      (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest.setTextEditing(false);
    });
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // next frame
    expect(await countChrome()).toEqual({ topBar: 1, pages: 1, camera: 1, selection: 1, dock: 0 });

    // Nothing selected: the tool bar is back under the control row.
    const { selection: _selection, ...idlePanels } = phonePanels;
    await page.evaluate((p) => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.mount({ panels: p, touch: true, textEditing: false });
    }, idlePanels);
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // next frame
    expect(await countChrome()).toEqual({ topBar: 1, pages: 1, camera: 1, selection: 0, dock: 1 });

    await page.setViewportSize({ width: 1280, height: 800 });
  });

  it('pins chrome by default, auto-hides on edge hover/drag/focus/select/minimap when unpinned, and keeps phone pinned', async () => {
    const propsWithSelect = loadFixture('editor-properties') as { children: unknown[] };
    propsWithSelect.children.push({
      id: 'properties:mode',
      widget: {
        type: 'select',
        label: 'Mode',
        value: 'a',
        options: [
          { value: 'a', label: 'Alpha', icon: null },
          { value: 'b', label: 'Beta', icon: null },
        ],
      },
      children: [],
    });
    const panels = {
      topBar: loadFixture('editor-topBar'),
      dock: loadFixture('editor-dock'),
      layers: loadFixture('editor-layers'),
      properties: propsWithSelect,
      minimap: loadFixture('minimap'),
      camera: loadFixture('editor-camera'),
    };
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.evaluate((p) => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.mount({ panels: p, touch: false, chromePinned: true });
    }, panels);

    const hostAttr = (name: string) => page.locator('.miref-panels').getAttribute(name);
    const slotStyle = (sel: string, prop: 'visibility' | 'pointerEvents' | 'marginRight' | 'transitionDuration') =>
      page.locator(sel).evaluate((el, p) => getComputedStyle(el)[p], prop);

    await expect.poll(() => hostAttr('data-chrome-pinned')).toBe('true');
    await expect.poll(() => slotStyle('.miref-panel-minimap', 'marginRight')).toBe('314px');

    // Unpin: slots hide, pointer-events disable, and minimap reclaims its right margin.
    await page.evaluate(() => {
      (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest.setChromePinned(false);
    });
    await expect.poll(() => hostAttr('data-chrome-pinned')).toBe('false');
    await expect.poll(() => hostAttr('data-edge-top')).toBe('false');
    await expect.poll(() => hostAttr('data-edge-right')).toBe('false');
    await expect.poll(() => slotStyle('.miref-slot-topbar-right', 'visibility')).toBe('hidden');
    await expect.poll(() => slotStyle('.miref-slot-topbar-right', 'pointerEvents')).toBe('none');
    await expect.poll(() => slotStyle('.miref-panel-minimap', 'marginRight')).toBe('0px');

    // Reduced motion overrides the hidden-state transition delay cleanly.
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await expect.poll(() => slotStyle('.miref-slot-topbar-right', 'transitionDuration')).toBe('0s');
    await page.emulateMedia({ reducedMotion: 'no-preference' });

    // Canvas drag near edge (buttons pressed outside panels) does not pop chrome open.
    await page.evaluate(() => {
      window.dispatchEvent(new PointerEvent('pointermove', { clientX: 600, clientY: 4, buttons: 1, pointerType: 'mouse' }));
    });
    expect(await hostAttr('data-edge-top')).toBe('false');

    // Edge hover reveals top bar; leaving hides it after EDGE_LEAVE_MS.
    await page.mouse.move(600, 4);
    await expect.poll(() => hostAttr('data-edge-top')).toBe('true');
    await expect.poll(() => slotStyle('.miref-slot-topbar-right', 'visibility')).toBe('visible');
    await page.mouse.move(640, 400);
    await expect.poll(() => hostAttr('data-edge-top')).toBe('false');

    // Open Select list holds properties edge open even after pointer moves to center.
    await page.mouse.move(1276, 300);
    await expect.poll(() => hostAttr('data-edge-right')).toBe('true');
    await page.locator('.miref-slot-properties .miref-select-trigger').first().click();
    await page.mouse.move(640, 400);
    await expect.poll(() => page.locator('.miref-slot-properties .miref-select-list').count()).toBe(1);
    await expect.poll(() => hostAttr('data-edge-right')).toBe('true');
    await page.keyboard.press('Escape');
    await expect.poll(() => hostAttr('data-edge-right')).toBe('false');

    // Effect::focusUi reveals the owning edge before focusing.
    await page.evaluate(() => {
      (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest.applyEffects([
        { kind: 'focusUi', id: 'layers:search' },
      ]);
    });
    await expect.poll(() => hostAttr('data-edge-left')).toBe('true');

    // Phone viewport keeps chrome pinned even when chromePinned=false.
    await page.setViewportSize({ width: 390, height: 844 });
    await page.evaluate((p) => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.mount({ panels: p, touch: true, chromePinned: false });
    }, {
      topBar: loadFixture('phone-topBar'),
      pages: loadFixture('phone-pages'),
      camera: loadFixture('phone-camera'),
      dock: loadFixture('phone-dock'),
    });
    await expect.poll(() => hostAttr('data-phone')).toBe('true');
    await expect.poll(() => hostAttr('data-chrome-pinned')).toBe('true');
    await page.setViewportSize({ width: 1280, height: 800 });
  });
});
