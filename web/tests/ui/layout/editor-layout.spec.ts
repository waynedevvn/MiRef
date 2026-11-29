import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';

const here = path.dirname(fileURLToPath(import.meta.url));
const fixturesDir = path.resolve(here, '../../fixtures/panels');

function loadFixture(name: string): Record<string, unknown> {
  return JSON.parse(fs.readFileSync(path.join(fixturesDir, `${name}.json`), 'utf8'));
}

/** Phone layout (spec 2026-11-22): the core's compact `phone-*` trees replace these panels below 600 px. */
const PHONE_FIXTURES: Record<string, string> = {
  'editor-topBar': 'phone-topBar',
  'editor-dock': 'phone-dock',
  'editor-camera': 'phone-camera',
  pages: 'phone-pages',
  'editor-selection-image': 'phone-selection-image',
  'editor-selection-note': 'phone-selection-note',
  'editor-selection-multi': 'phone-selection-multi',
};

function fixtureFor(phone: boolean): (name: string) => Record<string, unknown> {
  return (name) => loadFixture(phone ? (PHONE_FIXTURES[name] ?? name) : name);
}

function withOpenPopover(tree: Record<string, unknown>, popoverId: string): Record<string, unknown> {
  const clone = JSON.parse(JSON.stringify(tree)) as Record<string, unknown>;
  function walk(node: Record<string, unknown>): void {
    const widget = node.widget as Record<string, unknown> | undefined;
    if (node.id === popoverId && widget?.type === 'popover') {
      widget.open = true;
    }
    const children = node.children as Array<Record<string, unknown>> | undefined;
    if (Array.isArray(children)) {
      for (const child of children) walk(child);
    }
  }
  walk(clone);
  return clone;
}

interface SafeInsets {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

interface LayoutHarness {
  mount(cfg: {
    panels: Record<string, unknown>;
    anchors?: {
      selectionBox?: [number, number, number, number] | null;
      topLabelLift?: number;
      contextMenuAt?: [number, number] | null;
    } | null;
    overlays?: (string | object | null)[];
    effects?: unknown[][];
    touch?: boolean;
    useInput?: boolean;
    useOnEffects?: boolean;
    uiKeyHandled?: boolean;
  }): void;
  setSafeAreas(insets: SafeInsets): void;
  simulateKeyboard(height: number, offsetTop?: number): void;
  restoreKeyboard(): void;
  getRecords(): Array<{ method: string; args: unknown[] }>;
  clearRecords(): void;
  getWarnings(): string[];
  getSyncEffects(): Array<{ effects: Array<{ kind: string; [k: string]: unknown }>; synchronous: boolean }>;
  focusTextSink(text?: string, start?: number, end?: number): void;
  getTextSinkState(): { focused: boolean; start: number; end: number };
}

test.describe('E11 edit panel layouts (phone, tablet, desktop)', () => {
  test('all editor fixtures fit safe area & visual viewport, touch targets >= 44px, phone layout rules hold', async ({
    page,
    hasTouch,
  }) => {
    const vp = page.viewportSize();
    expect(vp).not.toBeNull();
    const width = vp?.width ?? 1280;
    const isPhone = width < 600;
    const loadFixture = fixtureFor(isPhone);
    const insets: SafeInsets = isPhone
      ? { top: 59, right: 0, bottom: 34, left: 0 }
      : hasTouch
        ? { top: 24, right: 0, bottom: 20, left: 0 }
        : { top: 0, right: 0, bottom: 0, left: 0 };

    await page.goto('/tests/ui/layout/harness.html', { waitUntil: 'networkidle' });

    const states: Array<{
      name: string;
      panels: Record<string, unknown>;
      anchors?: {
        selectionBox?: [number, number, number, number] | null;
        topLabelLift?: number;
        contextMenuAt?: [number, number] | null;
      };
    }> = [
      {
        name: 'board',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          pages: loadFixture('pages'),
          minimap: loadFixture('minimap'),
        },
      },
      {
        name: 'selection-image',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          selection: loadFixture('editor-selection-image'),
        },
        anchors: { selectionBox: [220, 260, 240, 180], topLabelLift: 0, contextMenuAt: null },
      },
      {
        name: 'selection-note',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          selection: loadFixture('editor-selection-note'),
        },
        anchors: { selectionBox: [200, 260, 260, 140], topLabelLift: 0, contextMenuAt: null },
      },
      {
        name: 'selection-multi',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          selection: loadFixture('editor-selection-multi'),
        },
        anchors: { selectionBox: [140, 180, 380, 220], topLabelLift: 20, contextMenuAt: null },
      },
      {
        name: 'properties',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          properties: loadFixture('editor-properties'),
        },
      },
      {
        name: 'properties-multi',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          properties: loadFixture('editor-properties-multi'),
        },
      },
      {
        name: 'contextMenu-item',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          contextMenu: loadFixture('editor-contextMenu-item'),
        },
        anchors: { selectionBox: null, topLabelLift: 0, contextMenuAt: [width - 40, 320] },
      },
      {
        name: 'contextMenu-canvas',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          contextMenu: loadFixture('editor-contextMenu-canvas'),
        },
        anchors: { selectionBox: null, topLabelLift: 0, contextMenuAt: [120, 180] },
      },
      {
        name: 'layers',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          layers: loadFixture('editor-layers'),
        },
      },
      {
        name: 'mainMenu',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          camera: loadFixture('editor-camera'),
          mainMenu: loadFixture('editor-mainMenu'),
        },
      },
      {
        name: 'settings',
        panels: {
          settings: loadFixture('editor-settings'),
        },
      },
      {
        name: 'importMedia',
        panels: {
          importMedia: loadFixture('editor-importMedia'),
        },
      },
      {
        name: 'importMedia-url',
        panels: {
          importMedia: loadFixture('editor-importMedia-url'),
        },
      },
      {
        name: 'empty',
        panels: {
          topBar: loadFixture('editor-topBar'),
          dock: loadFixture('editor-dock'),
          empty: loadFixture('editor-empty'),
        },
      },
    ];

    for (const state of states) {
      await page.evaluate(
        ([panels, anchors, safe, touch]) => {
          const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
          api.setSafeAreas(safe as SafeInsets);
          api.mount({
            panels: panels as Record<string, unknown>,
            anchors: anchors as NonNullable<typeof state.anchors> | undefined,
            touch: touch as boolean,
          });
        },
        [state.panels, state.anchors ?? null, insets, hasTouch] as const,
      );

      await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // layout settles in the next frame

      const report = await page.evaluate(
        ([safe, touch]) => {
          const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
          const vv = window.visualViewport;
          const vw = vv ? vv.width : window.innerWidth;
          const vh = vv ? vv.height : window.innerHeight;
          const eps = 1.5;

          const outOfSafeArea: Array<{ id: string; left: number; top: number; right: number; bottom: number }> = [];
          const surfaces = document.querySelectorAll(
            '.miref-island, .miref-dock, .miref-selection-bar, .miref-side-panel, .miref-sheet, .miref-menu-surface, .miref-dialog, .miref-toast',
          );
          for (const el of surfaces) {
            const rect = el.getBoundingClientRect();
            if (rect.width === 0 && rect.height === 0) continue;
            const ok =
              rect.left >= (safe as SafeInsets).left - eps &&
              rect.top >= (safe as SafeInsets).top - eps &&
              rect.right <= vw - (safe as SafeInsets).right + eps &&
              rect.bottom <= vh - (safe as SafeInsets).bottom + eps;
            if (!ok) {
              outOfSafeArea.push({
                id: el.getAttribute('data-panel') || el.getAttribute('data-node-id') || el.className,
                left: Math.round(rect.left),
                top: Math.round(rect.top),
                right: Math.round(rect.right),
                bottom: Math.round(rect.bottom),
              });
            }
          }

          const smallTargets: Array<{ id: string; width: number; height: number }> = [];
          if (touch) {
            const targets = document.querySelectorAll(
              '.miref-panels button, .miref-panels input:not(.miref-slider-native), .miref-panels .miref-slider-control',
            );
            for (const el of targets) {
              const style = getComputedStyle(el);
              if (style.display === 'none' || style.visibility === 'hidden') continue;
              const rect = el.getBoundingClientRect();
              if (rect.width === 0 && rect.height === 0) continue;
              if (rect.width < 43.5 || rect.height < 43.5) {
                smallTargets.push({
                  id:
                    el.getAttribute('data-node-id') ||
                    el.getAttribute('data-tab-value') ||
                    el.getAttribute('data-option-value') ||
                    el.getAttribute('data-swatch-value') ||
                    el.className,
                  width: Math.round(rect.width * 10) / 10,
                  height: Math.round(rect.height * 10) / 10,
                });
              }
            }
          }

          const undoRect = document.querySelector('[data-node-id="camera:undo"]')?.getBoundingClientRect() ?? null;
          const redoRect = document.querySelector('[data-node-id="camera:redo"]')?.getBoundingClientRect() ?? null;
          const dockRect = document.querySelector('[data-panel="dock"]')?.getBoundingClientRect() ?? null;
          const selEl = document.querySelector<HTMLElement>('[data-panel="selection"]');
          const selRect = selEl?.getBoundingClientRect() ?? null;
          const layersCount = document.querySelectorAll('[data-panel="layers"]').length;
          const mainMenuCount = document.querySelectorAll('[data-panel="mainMenu"]').length;
          const mainMenuSheetCount = document.querySelectorAll('[data-sheet="mainMenu"]').length;
          const topRect = document.querySelector('.miref-topbar-phone')?.getBoundingClientRect() ?? null;
          const pagesRect = document.querySelector('[data-node-id="pages:chip"]')?.getBoundingClientRect() ?? null;
          const dockSlots = [...(document.querySelector('[data-node-id="dock"]')?.children ?? [])].map(
            (c) => c.getAttribute('data-node-id') ?? c.querySelector('[data-node-id]')?.getAttribute('data-node-id') ?? '',
          );
          const selFirst = selEl?.querySelectorAll('[data-node-id]')[1]?.getAttribute('data-node-id') ?? null;
          const selInBar = Boolean(selEl?.closest('.miref-phone-bar'));
          const selFadeEnd = selEl?.dataset.fadeEnd ?? null;
          const propSheetCount = document.querySelectorAll('[data-sheet="properties"]').length;
          const ctxSheetCount = document.querySelectorAll('[data-sheet="contextMenu"]').length;
          const visibleTooltips = [...document.querySelectorAll('.miref-tooltip, .miref-tooltip-floating')].filter(
            (el) => getComputedStyle(el).display !== 'none',
          ).length;

          return {
            warnings: api.getWarnings(),
            outOfSafeArea,
            smallTargets,
            visibleTooltips,
            undo: undoRect ? { w: undoRect.width, h: undoRect.height } : null,
            redo: redoRect ? { w: redoRect.width, h: redoRect.height } : null,
            dock: dockRect ? { top: dockRect.top, bottom: dockRect.bottom } : null,
            sel: selEl && selRect
              ? { top: selRect.top, bottom: selRect.bottom, scrollW: selEl.scrollWidth, clientW: selEl.clientWidth }
              : null,
            layersCount,
            mainMenuCount,
            mainMenuSheetCount,
            top: topRect ? { top: topRect.top, bottom: topRect.bottom, height: topRect.height } : null,
            pagesChip: pagesRect ? { top: pagesRect.top, bottom: pagesRect.bottom } : null,
            dockSlots,
            selFirst,
            selInBar,
            selFadeEnd,
            propSheetCount,
            ctxSheetCount,
            vh,
          };
        },
        [insets, hasTouch] as const,
      );

      expect(report.warnings, `warnings in ${state.name}`).toEqual([]);
      expect(report.outOfSafeArea, `surfaces outside safe area in ${state.name}`).toEqual([]);
      if (hasTouch) {
        expect(report.smallTargets, `touch targets < 44px in ${state.name}`).toEqual([]);
        expect(report.visibleTooltips, `tooltips visible on touch in ${state.name}`).toBe(0);
        if (report.undo) {
          expect(report.undo.w, `undo width in ${state.name}`).toBeGreaterThanOrEqual(43.5);
          expect(report.undo.h, `undo height in ${state.name}`).toBeGreaterThanOrEqual(43.5);
        }
        if (report.redo) {
          expect(report.redo.w, `redo width in ${state.name}`).toBeGreaterThanOrEqual(43.5);
          expect(report.redo.h, `redo height in ${state.name}`).toBeGreaterThanOrEqual(43.5);
        }
      }

      if (isPhone) {
        if (state.name === 'layers') expect(report.layersCount).toBe(0);
        // The app menu (a category open in this fixture) is a bottom sheet on a phone.
        if (state.name === 'mainMenu') expect(report.mainMenuSheetCount).toBe(1);
        if (state.name === 'board') {
          // One top bar row; the page chip (control row) over the 7-slot tool bar.
          expect(report.top).not.toBeNull();
          expect(report.top!.height).toBeLessThanOrEqual(52);
          expect(report.dockSlots).toEqual([
            'dock:select', 'dock:text', 'dock:note', 'dock:shapes', 'dock:draw', 'dock:import', 'dock:more',
          ]);
          expect(report.pagesChip).not.toBeNull();
          expect(report.pagesChip!.bottom).toBeLessThanOrEqual(report.dock!.top + 1);
        }
        if (state.name === 'properties' || state.name === 'properties-multi') {
          expect(report.propSheetCount).toBe(1);
        }
        if (state.name === 'contextMenu-item' || state.name === 'contextMenu-canvas') {
          expect(report.ctxSheetCount).toBe(1);
        }
        if (state.name.startsWith('selection-')) {
          // The style bar takes the tool bar's place, starts with Done, and fades the edge it scrolls to.
          expect(report.dock).toBeNull();
          expect(report.sel).not.toBeNull();
          expect(report.selInBar).toBe(true);
          expect(report.selFirst).toBe('sel:done');
          if (report.sel!.scrollW > report.sel!.clientW) expect(report.selFadeEnd).toBe('true');
        }
      } else {
        if (state.name === 'layers') expect(report.layersCount).toBe(1);
        if (state.name === 'mainMenu') expect(report.mainMenuCount).toBe(1);
      }
    }
  });

  test('selection bar scrolls on phone and taps on sheets never reach mock pointer', async ({ page, hasTouch }) => {
    const vp = page.viewportSize();
    const isPhone = (vp?.width ?? 1280) < 600;
    await page.goto('/tests/ui/layout/harness.html', { waitUntil: 'networkidle' });

    // 1. Selection bar scrolling on phone
    if (isPhone) {
      const selNote = loadFixture('phone-selection-note');
      const dock = loadFixture('phone-dock');
      await page.evaluate(
        ([selection, dockTree]) => {
          const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
          api.setSafeAreas({ top: 59, right: 0, bottom: 34, left: 0 });
          api.mount({ panels: { dock: dockTree, selection }, touch: true });
        },
        [selNote, dock] as const,
      );
      await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // layout settles in the next frame
      const scrolled = await page.evaluate(async () => {
        const el = document.querySelector<HTMLElement>('[data-panel="selection"]');
        if (!el) return { before: 0, after: 0, scrollable: false, fadeStart: '', fadeEnd: '' };
        const before = el.scrollLeft;
        el.scrollLeft = el.scrollWidth;
        await new Promise((r) => requestAnimationFrame(() => r(null)));
        return {
          before,
          after: el.scrollLeft,
          scrollable: el.scrollWidth > el.clientWidth,
          fadeStart: el.dataset.fadeStart ?? '',
          fadeEnd: el.dataset.fadeEnd ?? '',
        };
      });
      expect(scrolled.scrollable).toBe(true);
      expect(scrolled.after).toBeGreaterThan(scrolled.before);
      // Scrolled to the end: the fade moves to the start edge.
      expect(scrolled.fadeStart).toBe('true');
      expect(scrolled.fadeEnd).toBe('false');
    }

    // 2. Tapping a sheet (or side panel on tablet/desktop) and backdrop must never reach mock.pointer
    await page.evaluate(
      ([propsTree, ctxTree, touch]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.mount({ panels: { properties: propsTree }, touch: touch as boolean });
        api.clearRecords();
        void ctxTree;
      },
      [loadFixture('editor-properties'), loadFixture('editor-contextMenu-item'), hasTouch] as const,
    );

    await page.locator('[data-node-id="properties:ratio"]').click();
    const propRecords = await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      return api.getRecords();
    });
    expect(propRecords.filter((r) => r.method === 'pointer')).toEqual([]);
    expect(propRecords.some((r) => r.method === 'ui' && r.args[0] === 'properties' && r.args[1] === 'properties:ratio')).toBe(true);

    // Context menu sheet / popup tap must also never reach mock.pointer
    await page.evaluate(
      ([ctxTree, touch]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.mount({
          panels: { contextMenu: ctxTree },
          anchors: { contextMenuAt: [120, 160] },
          touch: touch as boolean,
        });
        api.clearRecords();
      },
      [loadFixture('editor-contextMenu-item'), hasTouch] as const,
    );
    await page.locator('[data-node-id="ctx:duplicate"]').click();
    const ctxRecords = await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      return api.getRecords();
    });
    expect(ctxRecords.filter((r) => r.method === 'pointer')).toEqual([]);
    expect(ctxRecords.some((r) => r.method === 'ui' && r.args[0] === 'contextMenu' && r.args[1] === 'ctx:duplicate')).toBe(true);
  });

  test('popovers stay inside the visual viewport, including with the keyboard up', async ({ page, hasTouch }) => {
    const vp = page.viewportSize();
    const isPhone = (vp?.width ?? 1280) < 600;
    const kbHeight = isPhone ? 340 : 420;
    const insets: SafeInsets = isPhone ? { top: 44, right: 0, bottom: 16, left: 0 } : { top: 0, right: 0, bottom: 0, left: 0 };

    await page.goto('/tests/ui/layout/harness.html', { waitUntil: 'networkidle' });

    const noteWithOpenColor = withOpenPopover(
      loadFixture(isPhone ? 'phone-selection-note' : 'editor-selection-note'),
      'sel:color:text:popover',
    );
    await page.evaluate(
      ([dockTree, selTree, safe, touch]) => {
        const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
        api.setSafeAreas(safe as SafeInsets);
        api.mount({
          panels: { dock: dockTree, selection: selTree },
          anchors: { selectionBox: [140, 200, 240, 140], topLabelLift: 0, contextMenuAt: null },
          touch: touch as boolean,
        });
      },
      [loadFixture(isPhone ? 'phone-dock' : 'editor-dock'), noteWithOpenColor, insets, hasTouch] as const,
    );

    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // layout settles in the next frame
    await page.evaluate((h) => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.simulateKeyboard(h);
    }, kbHeight);
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))); // layout settles in the next frame

    const bounds = await page.evaluate((h) => {
      const pop = document.querySelector<HTMLElement>('.miref-popover-surface');
      // On a phone the style bar stands in the tool bar's place.
      const dock = document.querySelector<HTMLElement>('[data-panel="dock"]') ?? document.querySelector<HTMLElement>('[data-panel="selection"]');
      const popRect = pop?.getBoundingClientRect() ?? null;
      const dockRect = dock?.getBoundingClientRect() ?? null;
      const vw = window.visualViewport ? window.visualViewport.width : window.innerWidth;
      return {
        vw,
        kbHeight: h,
        pop: popRect ? { left: popRect.left, top: popRect.top, right: popRect.right, bottom: popRect.bottom } : null,
        dock: dockRect ? { top: dockRect.top, bottom: dockRect.bottom } : null,
      };
    }, kbHeight);

    expect(bounds.pop).not.toBeNull();
    expect(bounds.pop!.left).toBeGreaterThanOrEqual(-1);
    expect(bounds.pop!.top).toBeGreaterThanOrEqual(-1);
    expect(bounds.pop!.right).toBeLessThanOrEqual(bounds.vw + 1.5);
    expect(bounds.pop!.bottom).toBeLessThanOrEqual(bounds.kbHeight + 1.5);
    expect(bounds.dock).not.toBeNull();
    expect(bounds.dock!.bottom).toBeLessThanOrEqual(bounds.kbHeight + 1.5);

    await page.evaluate(() => {
      const api = (window as unknown as { __mirefLayoutTest: LayoutHarness }).__mirefLayoutTest;
      api.restoreKeyboard();
    });
  });
});
