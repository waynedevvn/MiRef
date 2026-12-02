// Ink v1 live overlay (docs/plans/2026-12-01-ink-v1.md, D4): a late move of a long Pen stroke must cost about what an
// early move costs, because frozen parts are drawn once and only the tail is re-sent. A 5,000-point zigzag that crosses
// itself goes through real PointerEvents on the canvas against a real `miref-host --role edit`.
//
// "Frame time" is the main-thread work one move causes: the synchronous pointer handler (wasm dispatch) plus every
// requestAnimationFrame callback it triggers (frame pull, scene apply, winding fill, render). It does not include
// the wait for the next vsync, so it does not snap to 16.7 ms. A measurement on one worker: MIREF_E2E_PERF=1.
import type { Page, TestInfo } from '@playwright/test';
import { Host, configured, expect, frames, openLive, test as base } from './harness';

const test = base.extend<{ editHost: Host }>({
  editHost: async ({ relay }, use) => {
    const host = await Host.start({ relay: relay.url, role: 'edit' });
    await use(host);
    await host.dispose();
  },
});

test.skip(!configured, 'IROH_RELAY / MIREF_HOST_BIN not set (run scripts/test_web_e2e.sh)');

const node = (page: Page, id: string) => page.locator(`[data-node-id="${id}"]`).first();
const note = (info: TestInfo, type: string, value: number) =>
  info.annotations.push({ type, description: value.toFixed(2) });

/** Draws `count` moves of a self-crossing zigzag and returns the per-move frame time (ms) of the moves in `windows`. */
async function drawZigzag(page: Page, count: number, windows: [number, number][]): Promise<number[][]> {
  return page.evaluate(async ({ count, windows }) => {
    const el = window.__miref!.viewer!.root.querySelector('.miref-canvas')!;
    const box = el.getBoundingClientRect();
    // Triangle wave across 60 % of the canvas, 3 px a sample, over a slow sine: every sweep crosses the earlier ones.
    const at = (i: number) => {
      const t = (i % 200) * 3;
      return {
        x: box.x + box.width * 0.2 + (t < 300 ? t : 600 - t) * (box.width * 0.6 / 300),
        y: box.y + box.height * 0.5 + Math.sin(i * 0.013) * box.height * 0.3,
      };
    };
    const fire = (type: string, i: number, down: boolean) => {
      const p = at(i);
      el.dispatchEvent(new PointerEvent(type, {
        pointerId: 9, pointerType: 'pen', isPrimary: true, clientX: p.x, clientY: p.y,
        button: 0, buttons: down ? 1 : 0, pressure: down ? 0.5 : 0, bubbles: true, cancelable: true,
      }));
    };
    // Count the time spent in every rAF callback the app schedules; our own waits use the original rAF.
    const raf = window.requestAnimationFrame.bind(window);
    let busy = 0;
    window.requestAnimationFrame = (cb) => raf((ts) => {
      const t0 = performance.now();
      try { cb(ts); } finally { busy += performance.now() - t0; }
    });
    const frame = () => new Promise((r) => raf(() => r(null)));
    const settle = async () => { await frame(); await frame(); };
    const measured = windows.map(() => [] as number[]);
    try {
      fire('pointerdown', 0, true);
      await settle();
      for (let i = 1; i <= count; i++) {
        const w = windows.findIndex(([a, b]) => i >= a && i < b);
        if (w < 0) {
          // Outside the windows: build the stroke fast, fifty moves a frame.
          fire('pointermove', i, true);
          if (i % 50 === 0) await frame();
          continue;
        }
        if (i === windows[w][0]) await settle();
        busy = 0;
        const t0 = performance.now();
        fire('pointermove', i, true);
        busy += performance.now() - t0;
        await settle();
        measured[w].push(busy);
      }
      fire('pointerup', count, false);
      await settle();
    } finally {
      window.requestAnimationFrame = raf;
    }
    return measured;
  }, { count, windows });
}

const p95 = (xs: number[]) => {
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(s.length * 0.95))];
};

test('ink: a late move of a 5,000-point Pen stroke costs about what an early one does', { tag: ['@perf'] },
  async ({ page, editHost, baseURL }, info) => {
    const measureTranslucent = process.env.MIREF_E2E_PERF === '1';
    if (measureTranslucent) test.setTimeout(420_000);
    await page.setViewportSize({ width: 1280, height: 800 });
    await openLive(page, editHost.link, baseURL!);
    await expect(node(page, 'dock:draw:trigger')).toBeVisible();
    await node(page, 'dock:draw:trigger').click();
    await node(page, 'dock:draw:pen').click();
    await expect(node(page, 'dock:draw:pen')).toHaveCount(0);
    await frames(page);

    const items = async () => ((await editHost.state()).items as { kind: string }[]).length;
    const before = await items();
    const n = Number(process.env.MIREF_INK_PERF_POINTS ?? 5_000);
    const t0 = Date.now();
    const [early, late] = await drawZigzag(page, n, [[100, 200], [n - 100, n]]);
    console.log(`ink perf: ${n} moves drawn in ${Date.now() - t0} ms`);
    await expect.poll(items, { message: 'the stroke is committed once' }).toBe(before + 1);
    note(info, 'ink-opaque-early-p95-ms', p95(early));
    note(info, 'ink-opaque-late-p95-ms', p95(late));
    console.log(`ink opaque p95 ms: early ${p95(early).toFixed(2)} late ${p95(late).toFixed(2)}`);
    expect(early.length).toBe(100);
    expect(late.length).toBe(100);
    expect(p95(late), `late p95 ${p95(late).toFixed(2)} ms vs early p95 ${p95(early).toFixed(2)} ms`)
      .toBeLessThanOrEqual(2 * p95(early) + 2);

    if (!measureTranslucent) return;
    // The translucent pass measures the combined fill at the 4,096-point cap.
    await page.evaluate(() => window.__miref!.viewer!.app.ui('selection', 'sel:color:stroke:hex', '#2458d380'));
    await frames(page);
    const [tEarly, tLate] = await drawZigzag(page, 4_096, [[100, 200], [3_996, 4_096]]);
    await expect.poll(items).toBe(before + 2);
    note(info, 'ink-translucent-early-p95-ms', p95(tEarly));
    note(info, 'ink-translucent-late-p95-ms', p95(tLate));
    console.log(`ink translucent p95 ms: early ${p95(tEarly).toFixed(2)} late ${p95(tLate).toFixed(2)}`);
  });
