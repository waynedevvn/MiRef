import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createServer, type ViteDevServer } from 'vite';
import { chromium, type Browser, type Page } from '@playwright/test';
import {
  cssCursor,
  findCaretRect,
  normalizeRotateStep,
  parseOverlay,
  rotateCursorSvg,
  type Overlay,
} from '../../src/overlay';

const here = path.dirname(fileURLToPath(import.meta.url));
const webRoot = path.resolve(here, '../..');
const fixturesDir = path.resolve(here, '../fixtures/overlay');

interface FixtureSummary {
  file: string;
  name: string;
  cursor: string;
  parts: number;
  rects: number;
  lines: number;
  labels: number;
  cursors: number;
  carets: number;
  hasSelectionBox: boolean;
  hasContextMenu: boolean;
}

const SUMMARY: FixtureSummary[] = JSON.parse(
  fs.readFileSync(path.join(fixturesDir, 'summary.json'), 'utf8'),
);

function loadFixtureJson(name: string): string {
  return fs.readFileSync(path.join(fixturesDir, `${name}.json`), 'utf8');
}

describe('overlay cursor & parsing helpers', () => {
  it('maps every standard cursor name directly', () => {
    for (const name of [
      'default',
      'grab',
      'grabbing',
      'crosshair',
      'ew-resize',
      'ns-resize',
      'nwse-resize',
      'nesw-resize',
    ]) {
      expect(cssCursor(name)).toBe(name);
    }
    expect(cssCursor(null)).toBe('default');
    expect(cssCursor(undefined)).toBe('default');
    expect(cssCursor('unknown-cursor')).toBe('default');
  });

  it('builds cached SVG data-URL rotate cursors for all 24 15-degree steps', () => {
    for (let deg = 0; deg < 360; deg += 15) {
      const css = cssCursor(`rotate-${deg}`);
      expect(css.startsWith('url("data:image/svg+xml,')).toBe(true);
      expect(css.endsWith('") 12 12, default')).toBe(true);
      expect(cssCursor(`rotate-${deg}`)).toBe(css); // cached identity
      const svg = rotateCursorSvg(deg);
      expect(svg).toContain(`rotate(${deg} 12 12)`);
      expect(svg).toContain('viewBox="0 0 24 24"');
    }
    expect(normalizeRotateStep(-15)).toBe(345);
    expect(normalizeRotateStep(375)).toBe(15);
    expect(cssCursor('rotate-375')).toBe(cssCursor('rotate-15'));
  });

  it('parses valid overlay JSON and rejects malformed input safely', () => {
    const raw = loadFixtureJson('drag-guides');
    const parsed = parseOverlay(raw);
    expect(parsed).not.toBeNull();
    expect(parsed!.parts.length).toBe(8);
    expect(parseOverlay(parsed)).toBe(parsed);
    expect(parseOverlay(null)).toBeNull();
    expect(parseOverlay('')).toBeNull();
    expect(parseOverlay('{not json')).toBeNull();
    expect(parseOverlay('{}')).toBeNull();
  });

  it('extracts caret rect from text fixtures', () => {
    const edit = parseOverlay(loadFixtureJson('text-edit'));
    const caret = parseOverlay(loadFixtureJson('text-caret'));
    const drag = parseOverlay(loadFixtureJson('drag-guides'));
    expect(findCaretRect(edit)).toEqual([226.67407, 558.7645, 1.5, 11.5]);
    expect(findCaretRect(caret)).toEqual([144.97803, 575.55457, 1.5, 11.5]);
    expect(findCaretRect(drag)).toBeNull();
  });
});

describe('OverlayLayer DOM rendering & node reuse', () => {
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
    url = `http://127.0.0.1:${addr.port}/tests/overlay/harness.html`;
    browser = await chromium.launch({ headless: true });
    page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
    await page.goto(url, { waitUntil: 'networkidle' });
    await page.waitForFunction(() => Boolean(window.__overlay));
  }, 30000);

  afterAll(async () => {
    await browser?.close();
    await server?.close();
  });

  it('renders every dumped fixture with exact part counts, screen positions, styles, and canvas cursor', async () => {
    for (const fx of SUMMARY) {
      const json = loadFixtureJson(fx.name);
      const expected: Overlay = JSON.parse(json);

      const inspected = await page.evaluate((raw) => {
        const h = window.__overlay!;
        const ov = h.apply(raw);
        const root = h.layer.root;
        const counts = { rect: 0, line: 0, label: 0, cursor: 0, caret: 0 };
        const items: Array<{
          key: string;
          kind: string;
          left: number;
          top: number;
          width: number;
          height: number;
          right: number;
          bottom: number;
          pointerEvents: string;
          borderStyle: string;
          borderRadius: string;
          text: string;
          secondary: string;
          labelStyle: string | null;
          collapsed: string | null;
          svgFill: string | null;
          svgStroke: string | null;
          opacity: string;
        }> = [];
        for (const el of root.children) {
          const key = el.getAttribute('data-overlay-key') ?? '';
          const kind = el.getAttribute('data-overlay-kind') ?? '';
          if (kind in counts) counts[kind as keyof typeof counts] += 1;
          const box = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          const textEl = el.querySelector('.miref-ov-text');
          const secEl = el.querySelector('.miref-ov-secondary') as HTMLElement | null;
          const tagEl = el.querySelector('.miref-ov-cursor-tag');
          const pathEl = el.querySelector('path');
          items.push({
            key,
            kind,
            left: box.left,
            top: box.top,
            width: box.width,
            height: box.height,
            right: box.right,
            bottom: box.bottom,
            pointerEvents: cs.pointerEvents,
            borderStyle: cs.borderTopStyle,
            borderRadius: cs.borderTopLeftRadius,
            text: (textEl?.textContent ?? tagEl?.textContent ?? ''),
            secondary: secEl && secEl.style.display !== 'none' ? (secEl.textContent ?? '') : '',
            labelStyle: el.getAttribute('data-label-style'),
            collapsed: el.getAttribute('data-collapsed'),
            svgFill: pathEl?.getAttribute('fill') ?? null,
            svgStroke: pathEl?.getAttribute('stroke') ?? null,
            opacity: cs.opacity,
          });
        }
        return {
          rootPointerEvents: getComputedStyle(root).pointerEvents,
          cursorCss: h.cursor(),
          counts,
          total: root.children.length,
          selectionBox: ov?.selectionBox ?? null,
          contextMenuAt: ov?.contextMenuAt ?? null,
          items,
        };
      }, json);

      expect(inspected.rootPointerEvents, `${fx.name} root pointer-events`).toBe('none');
      expect(inspected.total, `${fx.name} total parts`).toBe(fx.parts);
      expect(inspected.counts, `${fx.name} counts by kind`).toEqual({
        rect: fx.rects,
        line: fx.lines,
        label: fx.labels,
        cursor: fx.cursors,
        caret: fx.carets,
      });
      expect(Boolean(inspected.selectionBox)).toBe(fx.hasSelectionBox);
      expect(Boolean(inspected.contextMenuAt)).toBe(fx.hasContextMenu);
      expect(inspected.cursorCss, `${fx.name} canvas cursor`).toBe(cssCursor(fx.cursor));

      // Verify every single part's position and key properties.
      for (let i = 0; i < expected.parts.length; i++) {
        const part = expected.parts[i];
        const actual = inspected.items[i];
        expect(actual.key).toBe(part.key);
        expect(actual.kind).toBe(part.kind);
        expect(actual.pointerEvents).toBe('none');

        if (part.kind === 'rect') {
          expect(actual.left).toBeCloseTo(part.rect[0], 0);
          expect(actual.top).toBeCloseTo(part.rect[1], 0);
          expect(actual.width).toBeCloseTo(part.rect[2], 0);
          expect(actual.height).toBeCloseTo(part.rect[3], 0);
          if (part.stroke && part.strokeWidth > 0) {
            expect(actual.borderStyle).toBe(part.dashed ? 'dashed' : 'solid');
          }
          expect(parseFloat(actual.borderRadius)).toBeCloseTo(part.radius, 0);
        } else if (part.kind === 'line') {
          const minX = Math.min(part.from[0], part.to[0]);
          const minY = Math.min(part.from[1], part.to[1]);
          const dx = Math.abs(part.to[0] - part.from[0]);
          const dy = Math.abs(part.to[1] - part.from[1]);
          expect(actual.left).toBeCloseTo(minX, 0);
          expect(actual.top).toBeCloseTo(minY, 0);
          if (dy < 1e-3) {
            expect(actual.width).toBeCloseTo(Math.max(dx, part.width), 0);
            expect(actual.height).toBeCloseTo(part.width, 0);
          } else if (dx < 1e-3) {
            expect(actual.width).toBeCloseTo(part.width, 0);
            expect(actual.height).toBeCloseTo(Math.max(dy, part.width), 0);
          }
        } else if (part.kind === 'label') {
          expect(actual.text).toBe(part.text);
          expect(actual.secondary).toBe(part.secondary ?? '');
          expect(actual.labelStyle).toBe(part.style);
          expect(parseFloat(actual.opacity)).toBeCloseTo(part.opacity, 2);
          if (part.anchor === 'topLeft') {
            expect(actual.left).toBeCloseTo(part.at[0], 0);
            expect(actual.top).toBeCloseTo(part.at[1], 0);
          } else if (part.anchor === 'topCenter') {
            expect(actual.left + actual.width / 2).toBeCloseTo(part.at[0], 0);
            expect(actual.top).toBeCloseTo(part.at[1], 0);
          } else if (part.anchor === 'bottomRight') {
            expect(actual.right).toBeCloseTo(part.at[0], 0);
            expect(actual.bottom).toBeCloseTo(part.at[1], 0);
          } else if (part.anchor === 'viewportBottomRight') {
            expect(1280 - actual.right).toBeCloseTo(part.at[0], 0);
            expect(800 - actual.bottom).toBeCloseTo(part.at[1], 0);
          }
        } else if (part.kind === 'cursor') {
          expect(actual.left).toBeCloseTo(part.at[0], 0);
          expect(actual.top).toBeCloseTo(part.at[1], 0);
          expect(actual.text).toBe(part.name);
          expect(actual.svgFill).toBe(part.color);
          expect(actual.svgStroke).toBe(part.edge);
        } else if (part.kind === 'caret') {
          expect(actual.left).toBeCloseTo(part.rect[0], 0);
          expect(actual.top).toBeCloseTo(part.rect[1], 0);
          expect(actual.width).toBeCloseTo(part.rect[2], 0);
          expect(actual.height).toBeCloseTo(part.rect[3], 0);
          expect(actual.collapsed).toBe(part.collapsed ? 'true' : 'false');
        }
      }
    }
  });

  it('reuses keyed DOM nodes on updates, moves them to new coordinates, and removes stale keys', async () => {
    const drag: Overlay = JSON.parse(loadFixtureJson('drag-guides'));
    const shifted: Overlay = {
      ...drag,
      cursor: 'grabbing',
      parts: drag.parts
        .filter((p) => p.key !== 'snap-pill')
        .map((p) => {
          if (p.kind === 'rect') {
            return { ...p, rect: [p.rect[0] + 40, p.rect[1] + 25, p.rect[2], p.rect[3]] };
          }
          if (p.kind === 'line') {
            return { ...p, from: [p.from[0] + 40, p.from[1]], to: [p.to[0] + 40, p.to[1]] };
          }
          if (p.kind === 'label') {
            return { ...p, at: [p.at[0] + 40, p.at[1] + 25], text: 'X 824  Y 329' };
          }
          return p;
        }),
    };

    const result = await page.evaluate(
      ([first, second]) => {
        const h = window.__overlay!;
        h.apply(first);
        h.captureNodeRefs();
        const beforeHud = h.layer.root
          .querySelector('[data-overlay-key="drag-hud"]')!
          .getBoundingClientRect();

        h.apply(second);
        const keptKeys = second.parts.map((p) => p.key);
        const reuse = h.checkReused(keptKeys);
        const removedStillThere = h.layer.root.querySelector('[data-overlay-key="snap-pill"]') !== null;
        const afterHud = h.layer.root
          .querySelector('[data-overlay-key="drag-hud"]')!
          .getBoundingClientRect();
        const afterHudText = h.layer.root.querySelector(
          '[data-overlay-key="drag-hud"] .miref-ov-text',
        )!.textContent;

        h.apply(null);
        const clearedCount = h.layer.size();
        const clearedCursor = h.cursor();

        return {
          reuse,
          removedStillThere,
          dx: afterHud.left + afterHud.width / 2 - (beforeHud.left + beforeHud.width / 2),
          dy: afterHud.top - beforeHud.top,
          afterHudText,
          clearedCount,
          clearedCursor,
        };
      },
      [drag, shifted] as const,
    );

    expect(result.reuse.missing).toEqual([]);
    expect(result.reuse.reused).toBe(result.reuse.total);
    expect(result.removedStillThere).toBe(false);
    expect(result.dx).toBeCloseTo(40, 0);
    expect(result.dy).toBeCloseTo(25, 0);
    expect(result.afterHudText).toBe('X 824  Y 329');
    expect(result.clearedCount).toBe(0);
    expect(result.clearedCursor).toBe('default');
  });

  it('turns a caret and text highlight with an angle about their centres', async () => {
    const angle = Math.PI / 6;
    const turned: Overlay = {
      cursor: 'text',
      selectionBox: null,
      topLabelLift: 0,
      contextMenuAt: null,
      parts: [
        { kind: 'rect', key: 'text-sel-0', rect: [100, 200, 80, 20], fill: '#336', strokeWidth: 0, radius: 0, dashed: false, angle },
        { kind: 'caret', key: 'caret', rect: [300, 200, 2, 40], color: '#fff', collapsed: false, angle },
      ],
    };
    const boxes = await page.evaluate((raw) => {
      const h = window.__overlay!;
      h.apply(raw);
      const box = (key: string) => {
        const r = h.layer.root.querySelector(`[data-overlay-key="${key}"]`)!.getBoundingClientRect();
        const o = h.layer.root.getBoundingClientRect();
        return { cx: r.left - o.left + r.width / 2, cy: r.top - o.top + r.height / 2, w: r.width, h: r.height };
      };
      const out = { sel: box('text-sel-0'), caret: box('caret') };
      h.apply(null);
      return out;
    }, turned);
    const [s, c] = [Math.sin(angle), Math.cos(angle)];
    // Centres stay put; the bounding boxes are the upright boxes' rotated bounds.
    for (const [b, [x, y, w, hgt]] of [
      [boxes.sel, [100, 200, 80, 20]],
      [boxes.caret, [300, 200, 2, 40]],
    ] as const) {
      expect(b.cx).toBeCloseTo(x + w / 2, 1);
      expect(b.cy).toBeCloseTo(y + hgt / 2, 1);
      expect(b.w).toBeCloseTo(w * c + hgt * s, 1);
      expect(b.h).toBeCloseTo(w * s + hgt * c, 1);
    }
  });

  it('never intercepts pointer events intended for the canvas underneath', async () => {
    const cropJson = loadFixtureJson('crop');
    await page.evaluate((raw) => {
      window.__overlay!.resetCanvasClicks();
      window.__overlay!.apply(raw);
    }, cropJson);

    // Click right on top of the crop-frame / crop-dim / crop-badge areas.
    await page.mouse.click(466, 480);
    await page.mouse.click(350, 200);

    const clicks = await page.evaluate(() => window.__overlay!.getCanvasClicks());
    expect(clicks).toBe(2);
  });

  it('updates in the same animation frame as canvas frames via FrameLoop and mock App', async () => {
    const drag: Overlay = JSON.parse(loadFixtureJson('drag-guides'));
    const sync = await page.evaluate((ov) => window.__overlay!.runMockFrameSync(ov), drag);
    expect(sync.sameFrame).toBe(true);
    expect(sync.frameCount).toBe(1);
    expect(sync.overlayParts).toBe(drag.parts.length);
  });

  it('renders media badges (with dot and GIF mono), gap badges, captions, and dashed/diagonal lines', async () => {
    const extra: Overlay = {
      cursor: 'nwse-resize',
      selectionBox: null,
      topLabelLift: 0,
      contextMenuAt: null,
      parts: [
        {
          kind: 'label',
          key: 'video-badge',
          at: [100, 300],
          anchor: 'bottomLeft',
          style: 'mediaBadge',
          text: 'Playing',
          secondary: '0:12 / 0:45',
          bg: 'rgba(16, 14, 12, 0.84)',
          border: 'rgba(246, 235, 218, 0.095)',
          color: '#f6f1e9',
          dot: '#69be93',
          opacity: 1,
        },
        {
          kind: 'label',
          key: 'gif-badge',
          at: [400, 300],
          anchor: 'bottomRight',
          style: 'mediaBadge',
          text: 'GIF · 24/60',
          bg: 'rgba(16, 14, 12, 0.84)',
          border: 'rgba(246, 235, 218, 0.095)',
          color: '#a1978b',
          opacity: 1,
        },
        {
          kind: 'label',
          key: 'gap-0',
          at: [250, 180],
          anchor: 'center',
          style: 'badge',
          text: '24 px',
          bg: 'rgba(24, 21, 18, 0.84)',
          border: 'rgba(124, 156, 255, 0.34)',
          color: '#7c9cff',
          opacity: 1,
        },
        {
          kind: 'label',
          key: 'caption-0',
          at: [250, 340],
          anchor: 'topCenter',
          style: 'caption',
          text: 'Hero reference.png',
          color: '#a1978b',
          opacity: 1,
        },
        {
          kind: 'line',
          key: 'diag-dashed',
          from: [50, 50],
          to: [150, 150],
          color: '#7c9cff',
          width: 2,
          dashed: true,
        },
      ],
    };

    const res = await page.evaluate((ov) => {
      const h = window.__overlay!;
      h.apply(ov);
      const vid = h.layer.root.querySelector('[data-overlay-key="video-badge"]') as HTMLElement;
      const vidDot = vid.querySelector('.miref-ov-dot') as HTMLElement;
      const gif = h.layer.root.querySelector('[data-overlay-key="gif-badge"]') as HTMLElement;
      const gap = h.layer.root.querySelector('[data-overlay-key="gap-0"]') as HTMLElement;
      const diag = h.layer.root.querySelector('[data-overlay-key="diag-dashed"]') as HTMLElement;
      const gapBox = gap.getBoundingClientRect();
      return {
        cursor: h.cursor(),
        vidHasDot: vid.classList.contains('has-dot') && vidDot.style.display !== 'none',
        gifIsMono: gif.classList.contains('is-mono'),
        gapCenterX: gapBox.left + gapBox.width / 2,
        gapCenterY: gapBox.top + gapBox.height / 2,
        diagBorder: getComputedStyle(diag).borderTopStyle,
      };
    }, extra);

    expect(res.cursor).toBe('nwse-resize');
    expect(res.vidHasDot).toBe(true);
    expect(res.gifIsMono).toBe(true);
    expect(res.gapCenterX).toBeCloseTo(250, 0);
    expect(res.gapCenterY).toBeCloseTo(180, 0);
    expect(res.diagBorder).toBe('dashed');
  });
});
