import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from '@playwright/test';

const here = path.dirname(fileURLToPath(import.meta.url));
const fixturesDir = path.resolve(here, '../fixtures/panels');

function loadFixtureFile(name: string): Record<string, unknown> {
  return JSON.parse(fs.readFileSync(path.join(fixturesDir, `${name}.json`), 'utf8'));
}

interface SafeInsets {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

interface HarnessApi {
  mountPanels(panels: Record<string, unknown>, opts?: { touch?: boolean }): void;
  setSafeAreas(insets: SafeInsets): void;
  getWarnings(): string[];
}

const SAFE_PORTRAIT: SafeInsets = { top: 59, right: 0, bottom: 34, left: 0 };

test.describe('iPhone 15 touch & safe-area layout', () => {
  test('every island is inside the safe area, targets >= 44px, minimap hidden, tooltips off', async ({ page }) => {
    const vp = page.viewportSize();
    expect(vp).not.toBeNull();
    const isPhone = (vp?.width ?? 1280) < 600;
    // On a phone the viewer gets the core's compact trees (phone layout, spec 2026-11-22).
    const phoneTree: Record<string, string> = { topBar: 'phone-viewer-topBar', camera: 'phone-viewer-camera' };
    const loadFixture = (name: string) => loadFixtureFile(isPhone ? (phoneTree[name] ?? name) : name);

    await page.goto('/tests/ui/harness.html', { waitUntil: 'networkidle' });

    const states: Array<{ name: string; panels: Record<string, unknown> }> = [
      {
        name: 'board',
        panels: {
          topBar: loadFixture('topBar'),
          camera: loadFixture('camera'),
          pages: loadFixture('pages'),
          minimap: loadFixture('minimap'),
          toasts: loadFixture('toasts'),
        },
      },
      {
        name: 'player',
        panels: {
          topBar: loadFixture('topBar'),
          player: loadFixture('player'),
          camera: loadFixture('camera'),
        },
      },
      {
        name: 'slideshow',
        panels: {
          slideshow: loadFixture('slideshow'),
        },
      },
      {
        name: 'share',
        panels: {
          share: loadFixture('share'),
        },
      },
      {
        name: 'empty',
        panels: {
          topBar: loadFixture('topBar'),
          empty: loadFixture('empty'),
        },
      },
    ];

    for (const state of states) {
      await page.evaluate(
        ([panels, insets]) => {
          const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
          api.setSafeAreas(insets as SafeInsets);
          api.mountPanels(panels as Record<string, unknown>, { touch: true });
        },
        [state.panels, SAFE_PORTRAIT] as const
      );

      // Layout settles in the next frame.
      await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r()))));

      const report = await page.evaluate((insets: SafeInsets) => {
        const api = (window as unknown as { __mirefUiTest: HarnessApi }).__mirefUiTest;
        const vw = window.innerWidth;
        const vh = window.innerHeight;
        const eps = 1;

        const outOfSafeArea: Array<{ id: string; rect: DOMRectReadOnly }> = [];
        const surfaces = document.querySelectorAll('.miref-island, .miref-dialog, .miref-toast');
        for (const el of surfaces) {
          const rect = el.getBoundingClientRect();
          if (rect.width === 0 && rect.height === 0) continue;
          const ok =
            rect.left >= insets.left - eps &&
            rect.top >= insets.top - eps &&
            rect.right <= vw - insets.right + eps &&
            rect.bottom <= vh - insets.bottom + eps;
          if (!ok) {
            outOfSafeArea.push({
              id: el.getAttribute('data-node-id') || el.className,
              rect: {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
                width: rect.width,
                height: rect.height,
                x: rect.x,
                y: rect.y,
                toJSON: () => ({}),
              },
            });
          }
        }

        const smallTargets: Array<{ id: string; width: number; height: number }> = [];
        const targets = document.querySelectorAll(
          '.miref-panels button, .miref-panels input:not(.miref-slider-native), .miref-panels .miref-slider-control'
        );
        for (const el of targets) {
          const style = getComputedStyle(el);
          if (style.display === 'none' || style.visibility === 'hidden') continue;
          const rect = el.getBoundingClientRect();
          if (rect.width === 0 && rect.height === 0) continue;
          if (rect.width < 43.5 || rect.height < 43.5) {
            smallTargets.push({
              id: el.getAttribute('data-node-id') || el.getAttribute('data-tab-value') || el.className,
              width: Math.round(rect.width * 10) / 10,
              height: Math.round(rect.height * 10) / 10,
            });
          }
        }

        const visibleTooltips = [...document.querySelectorAll('.miref-tooltip, .miref-tooltip-floating')].filter(
          (el) => getComputedStyle(el).display !== 'none'
        ).length;

        const minimapCount = document.querySelectorAll('[data-panel="minimap"]').length;

        return {
          warnings: api.getWarnings(),
          outOfSafeArea,
          smallTargets,
          visibleTooltips,
          minimapCount,
          surfaceCount: surfaces.length,
        };
      }, SAFE_PORTRAIT);

      expect(report.warnings, `warnings in ${state.name}`).toEqual([]);
      expect(report.outOfSafeArea, `islands outside safe area in ${state.name}`).toEqual([]);
      expect(report.smallTargets, `touch targets < 44px in ${state.name}`).toEqual([]);
      expect(report.visibleTooltips, `tooltips visible on touch in ${state.name}`).toBe(0);
      if (isPhone) {
        expect(report.minimapCount, `minimap hidden on phone in ${state.name}`).toBe(0);
      }
    }
  });
});
