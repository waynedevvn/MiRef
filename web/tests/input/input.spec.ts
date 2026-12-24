import { expect, test, type Page } from '@playwright/test';

const HARNESS_URL = '/tests/input/harness.html';

async function loadHarness(page: Page) {
  await page.goto(HARNESS_URL);
  await page.waitForFunction(() => Boolean(window.__inputHarness));
  // Let initial viewport rAF settle before resetting counters for each test.
  await page.evaluate(
    () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
  );
  await page.evaluate(() => window.__inputHarness!.reset());
}

test('one-finger drag produces ordered pointer down/move/up calls and keeps visualViewport.scale === 1', async ({
  page,
  browserName,
}) => {
  await loadHarness(page);

  if (browserName === 'chromium') {
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x: 200, y: 200, id: 1 }],
    });
    for (let i = 1; i <= 5; i++) {
      await cdp.send('Input.dispatchTouchEvent', {
        type: 'touchMove',
        touchPoints: [{ x: 200 + i * 20, y: 200 + i * 10, id: 1 }],
      });
    }
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchEnd',
      touchPoints: [],
    });
  } else {
    await page.evaluate(() => {
      const el = document.getElementById('canvas')!;
      const send = (type: string, x: number, y: number) =>
        el.dispatchEvent(
          new PointerEvent(type, {
            pointerId: 1,
            pointerType: 'touch',
            clientX: x,
            clientY: y,
            bubbles: true,
            cancelable: true,
          }),
        );
      send('pointerdown', 200, 200);
      for (let i = 1; i <= 5; i++) send('pointermove', 200 + i * 20, 200 + i * 10);
      send('pointerup', 300, 250);
    });
  }

  const result = await page.evaluate(() => ({
    pointers: window.__inputHarness!.pointers,
    scale: window.visualViewport?.scale ?? 1,
    scrollX: window.scrollX,
    scrollY: window.scrollY,
  }));

  expect(result.pointers.length).toBeGreaterThanOrEqual(3);
  expect(result.pointers[0].kind).toBe('down');
  expect(result.pointers[0].device).toBe('touch');
  expect(result.pointers[0].clicks).toBe(1);
  expect(result.pointers[result.pointers.length - 1].kind).toBe('up');
  for (let i = 1; i < result.pointers.length - 1; i++) {
    expect(result.pointers[i].kind).toBe('move');
  }
  expect(result.scale).toBe(1);
  expect(result.scrollX).toBe(0);
  expect(result.scrollY).toBe(0);
});

test('two-finger spread of 2x produces pinch scales with product 2 ± 5% and ignores a third finger', async ({
  page,
  browserName,
}) => {
  await loadHarness(page);

  if (browserName === 'chromium') {
    const cdp = await page.context().newCDPSession(page);
    // Start finger 1, then finger 2 (initial distance = 100 px, midpoint = 300, 300).
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x: 250, y: 300, id: 1 }],
    });
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [
        { x: 250, y: 300, id: 1 },
        { x: 350, y: 300, id: 2 },
      ],
    });
    // Add a 3rd finger that must be ignored.
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [
        { x: 250, y: 300, id: 1 },
        { x: 350, y: 300, id: 2 },
        { x: 100, y: 450, id: 3 },
      ],
    });

    const steps = 10;
    for (let i = 1; i <= steps; i++) {
      const half = 50 + (50 * i) / steps; // 50 -> 100 (distance 100 -> 200)
      await cdp.send('Input.dispatchTouchEvent', {
        type: 'touchMove',
        touchPoints: [
          { x: 300 - half, y: 300, id: 1 },
          { x: 300 + half, y: 300, id: 2 },
          { x: 100 + i * 15, y: 450 - i * 10, id: 3 },
        ],
      });
    }

    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchEnd',
      touchPoints: [],
    });
  } else {
    await page.evaluate(() => {
      const el = document.getElementById('canvas')!;
      const send = (type: string, id: number, x: number, y: number) =>
        el.dispatchEvent(
          new PointerEvent(type, {
            pointerId: id,
            pointerType: 'touch',
            clientX: x,
            clientY: y,
            bubbles: true,
            cancelable: true,
          }),
        );
      send('pointerdown', 1, 250, 300);
      send('pointerdown', 2, 350, 300);
      send('pointerdown', 3, 100, 450);
      const steps = 10;
      for (let i = 1; i <= steps; i++) {
        const half = 50 + (50 * i) / steps;
        send('pointermove', 1, 300 - half, 300);
        send('pointermove', 2, 300 + half, 300);
        send('pointermove', 3, 100 + i * 15, 450 - i * 10);
      }
      send('pointerup', 3, 250, 350);
      send('pointerup', 2, 400, 300);
      send('pointerup', 1, 200, 300);
    });
  }

  const result = await page.evaluate(() => ({
    pinches: window.__inputHarness!.pinches,
    pointers: window.__inputHarness!.pointers,
    scale: window.visualViewport?.scale ?? 1,
  }));

  expect(result.pinches.length).toBeGreaterThan(0);
  const product = result.pinches.reduce((acc, p) => acc * p.scale, 1);
  expect(product).toBeGreaterThanOrEqual(1.9);
  expect(product).toBeLessThanOrEqual(2.1);
  // 3rd finger never leaked into pointer events (only finger 1 down + cancel on pinch start).
  expect(result.pointers.map((p) => p.kind)).toEqual(['down', 'cancel']);
  expect(result.scale).toBe(1);
});

test('ctrl + wheel emits pinch, normal wheel emits wheel, Safari gesture fallback emits pinch, and visualViewport.scale stays 1', async ({
  page,
}) => {
  await loadHarness(page);

  await page.evaluate(() => {
    const el = document.getElementById('canvas')!;
    el.dispatchEvent(
      new WheelEvent('wheel', {
        clientX: 220,
        clientY: 260,
        deltaX: 15,
        deltaY: -30,
        ctrlKey: false,
        bubbles: true,
        cancelable: true,
      }),
    );
    el.dispatchEvent(
      new WheelEvent('wheel', {
        clientX: 220,
        clientY: 260,
        deltaX: 0,
        deltaY: -60,
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });

  // Also test Safari gesturestart/change/end fallback.
  await page.evaluate(() => {
    const el = document.getElementById('canvas')!;
    const mk = (type: string, scale: number) => {
      const ev = new Event(type, { bubbles: true, cancelable: true }) as Event & {
        scale: number;
        clientX: number;
        clientY: number;
      };
      ev.scale = scale;
      ev.clientX = 240;
      ev.clientY = 280;
      return ev;
    };
    el.dispatchEvent(mk('gesturestart', 1));
    el.dispatchEvent(mk('gesturechange', 1.5));
    el.dispatchEvent(mk('gestureend', 1.5));
  });

  const result = await page.evaluate(() => ({
    wheels: window.__inputHarness!.wheels,
    pinches: window.__inputHarness!.pinches,
    scale: window.visualViewport?.scale ?? 1,
  }));

  expect(result.wheels).toHaveLength(1);
  expect(result.wheels[0]).toMatchObject({ x: 220, y: 260, dx: 15, dy: -30 });

  expect(result.pinches).toHaveLength(2);
  expect(result.pinches[0].x).toBe(220);
  expect(result.pinches[0].y).toBe(260);
  expect(result.pinches[0].scale).toBeGreaterThan(1);
  expect(result.pinches[1].scale).toBeCloseTo(1.5, 4);
  expect(result.scale).toBe(1);
});

test('keyboard calls preventDefault only when app.key returns true and ignores panel inputs', async ({
  page,
}) => {
  await loadHarness(page);

  await page.keyboard.press('f'); // handled -> preventDefault = true
  await page.keyboard.press('x'); // unhandled -> preventDefault = false

  // Focus input inside DOM panel and type 'f' -> must not reach app.key.
  await page.click('#panel-input');
  await page.keyboard.type('f');

  const result = await page.evaluate(() => ({
    keys: window.__inputHarness!.keys,
    defaultPrevented: window.__inputHarness!.keyDefaultPrevented,
    inputValue: (document.getElementById('panel-input') as HTMLInputElement).value,
  }));

  const fDown = result.defaultPrevented.find((k) => k.key === 'f' && k.down);
  const xDown = result.defaultPrevented.find((k) => k.key === 'x' && k.down);
  expect(fDown?.defaultPrevented).toBe(true);
  expect(xDown?.defaultPrevented).toBe(false);
  expect(result.keys.filter((k) => k.key === 'f' && k.down)).toHaveLength(1);
  expect(result.inputValue).toBe('f');
});

test('pointer events on a DOM panel never reach the canvas, while wheel over a non-scrollable toolbar passes through', async ({
  page,
}) => {
  await loadHarness(page);

  const btnBox = (await page.locator('#panel-btn').boundingBox())!;
  await page.mouse.click(btnBox.x + btnBox.width / 2, btnBox.y + btnBox.height / 2);
  await page.evaluate(() => {
    const panel = document.getElementById('panel')!;
    panel.dispatchEvent(
      new WheelEvent('wheel', { clientX: 40, clientY: 40, deltaX: 12, deltaY: 50, bubbles: true, cancelable: true }),
    );
  });

  const result = await page.evaluate(() => ({
    pointers: window.__inputHarness!.pointers,
    wheels: window.__inputHarness!.wheels,
  }));

  expect(result.pointers).toHaveLength(0);
  expect(result.wheels).toHaveLength(1);
  expect(result.wheels[0]).toMatchObject({ dx: 12, dy: 50 });
});

test('B7 idle contract: with no input and no wake, zero frame pulls and at most 1-2 tick calls in 1s', { tag: '@perf' }, async ({
  page,
}) => {
  await loadHarness(page);

  await page.waitForTimeout(1050); // the contract is about one idle second: measured over real time (@perf)

  const idle = await page.evaluate(() => ({
    framePulls: window.__inputHarness!.framePulls,
    effectPulls: window.__inputHarness!.effectPulls,
    panelPulls: window.__inputHarness!.panelPulls,
    overlayPulls: window.__inputHarness!.overlayPulls,
    ticks: window.__inputHarness!.ticks.length,
  }));

  expect(idle.framePulls).toBe(0);
  expect(idle.effectPulls).toBe(0);
  expect(idle.panelPulls).toBe(0);
  expect(idle.overlayPulls).toBe(0);
  expect(idle.ticks).toBeGreaterThanOrEqual(1);
  expect(idle.ticks).toBeLessThanOrEqual(2);

  // Explicit Host.wake() pulls frames and overlay once on the next rAF and does NOT call tick().
  const ticksBeforeWake = idle.ticks;
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        window.__inputHarness!.setOverlays([{ parts: [], cursor: 'grab' }]);
        window.__inputHarness!.wake();
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
      }),
  );
  const afterWake = await page.evaluate(() => ({
    framePulls: window.__inputHarness!.framePulls,
    overlayPulls: window.__inputHarness!.overlayPulls,
    overlays: window.__inputHarness!.overlays,
    ticks: window.__inputHarness!.ticks.length,
  }));
  expect(afterWake.framePulls).toBe(1);
  expect(afterWake.overlayPulls).toBe(1);
  expect(afterWake.overlays).toEqual([JSON.stringify({ parts: [], cursor: 'grab' })]);
  expect(afterWake.ticks).toBeLessThanOrEqual(ticksBeforeWake + 1);
});

test('touch hold: still finger emits one hold after 500 ms and none if moved 10 px', async ({
  page,
  browserName,
}) => {
  await loadHarness(page);

  // 1. Still finger for > 500 ms -> one 'hold' event.
  if (browserName === 'chromium') {
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x: 200, y: 200, id: 1 }],
    });
    // The finger stays down until the hold fires (500 ms timer under test), then lifts.
    await expect.poll(() => page.evaluate(() => window.__inputHarness!.pointers.some((p) => p.kind === 'hold'))).toBe(true);
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchEnd',
      touchPoints: [],
    });
  } else {
    await page.evaluate(() => {
      const el = document.getElementById('canvas')!;
      el.dispatchEvent(
        new PointerEvent('pointerdown', {
          pointerId: 1,
          pointerType: 'touch',
          clientX: 200,
          clientY: 200,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    // The finger stays down until the hold fires (500 ms timer under test), then lifts.
    await expect.poll(() => page.evaluate(() => window.__inputHarness!.pointers.some((p) => p.kind === 'hold'))).toBe(true);
    await page.evaluate(() => {
      const el = document.getElementById('canvas')!;
      el.dispatchEvent(
        new PointerEvent('pointerup', {
          pointerId: 1,
          pointerType: 'touch',
          clientX: 200,
          clientY: 200,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
  }

  const held = await page.evaluate(() => window.__inputHarness!.pointers.slice());
  const holds = held.filter((p) => p.kind === 'hold');
  expect(holds).toHaveLength(1);
  expect(holds[0].device).toBe('touch');
  expect(held[0].kind).toBe('down');
  expect(held[held.length - 1].kind).toBe('up');

  // 2. Finger moves 10 px before 500 ms -> zero 'hold' events.
  await page.evaluate(() => window.__inputHarness!.reset());
  if (browserName === 'chromium') {
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x: 200, y: 200, id: 2 }],
    });
    await page.waitForTimeout(150); // gesture timing: move 150 ms after down, before the 500 ms hold timer
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [{ x: 210, y: 200, id: 2 }],
    });
    await page.waitForTimeout(500); // the timer under test: past the 500 ms mark, no hold may have fired
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchEnd',
      touchPoints: [],
    });
  } else {
    await page.evaluate(() => {
      const el = document.getElementById('canvas')!;
      el.dispatchEvent(
        new PointerEvent('pointerdown', {
          pointerId: 2,
          pointerType: 'touch',
          clientX: 200,
          clientY: 200,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    await page.waitForTimeout(150); // gesture timing: move 150 ms after down, before the 500 ms hold timer
    await page.evaluate(() => {
      const el = document.getElementById('canvas')!;
      el.dispatchEvent(
        new PointerEvent('pointermove', {
          pointerId: 2,
          pointerType: 'touch',
          clientX: 210,
          clientY: 200,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    await page.waitForTimeout(500); // the timer under test: past the 500 ms mark, no hold may have fired
    await page.evaluate(() => {
      const el = document.getElementById('canvas')!;
      el.dispatchEvent(
        new PointerEvent('pointerup', {
          pointerId: 2,
          pointerType: 'touch',
          clientX: 210,
          clientY: 200,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
  }

  const moved = await page.evaluate(() => window.__inputHarness!.pointers.slice());
  expect(moved.filter((p) => p.kind === 'hold')).toHaveLength(0);
  expect(moved[0].kind).toBe('down');
  expect(moved[moved.length - 1].kind).toBe('up');
});

test('second finger during a one-finger drag gives cancel then pinch calls and no up', async ({
  page,
  browserName,
}) => {
  await loadHarness(page);

  if (browserName === 'chromium') {
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x: 200, y: 250, id: 1 }],
    });
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [{ x: 230, y: 250, id: 1 }],
    });
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [
        { x: 230, y: 250, id: 1 },
        { x: 330, y: 250, id: 2 },
      ],
    });
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [
        { x: 200, y: 250, id: 1 },
        { x: 360, y: 250, id: 2 },
      ],
    });
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchEnd',
      touchPoints: [],
    });
  } else {
    await page.evaluate(() => {
      const el = document.getElementById('canvas')!;
      const send = (type: string, id: number, x: number, y: number) =>
        el.dispatchEvent(
          new PointerEvent(type, {
            pointerId: id,
            pointerType: 'touch',
            clientX: x,
            clientY: y,
            bubbles: true,
            cancelable: true,
          }),
        );
      send('pointerdown', 1, 200, 250);
      send('pointermove', 1, 230, 250);
      send('pointerdown', 2, 330, 250);
      send('pointermove', 1, 200, 250);
      send('pointermove', 2, 360, 250);
      send('pointerup', 2, 360, 250);
      send('pointerup', 1, 200, 250);
    });
  }

  const result = await page.evaluate(() => ({
    pointerKinds: window.__inputHarness!.pointers.map((p) => p.kind),
    pinchCount: window.__inputHarness!.pinches.length,
  }));

  expect(result.pointerKinds[0]).toBe('down');
  expect(result.pointerKinds).toContain('move');
  expect(result.pointerKinds[result.pointerKinds.length - 1]).toBe('cancel');
  expect(result.pointerKinds).not.toContain('up');
  expect(result.pinchCount).toBeGreaterThan(0);
});

test('lostpointercapture cancels an active drag and hover moves coalesce to one per animation frame', async ({
  page,
}) => {
  await loadHarness(page);

  const result = await page.evaluate(
    () =>
      new Promise<{
        afterLostCapture: string[];
        hoverBeforeRaf: number;
        hoverAfterRaf: Array<{ kind: string; x: number; y: number; device: string }>;
      }>((resolve) => {
        const el = document.getElementById('canvas')!;
        const h = window.__inputHarness!;

        el.dispatchEvent(
          new PointerEvent('pointerdown', {
            pointerId: 10,
            pointerType: 'mouse',
            clientX: 120,
            clientY: 130,
            bubbles: true,
            cancelable: true,
          }),
        );
        el.dispatchEvent(
          new PointerEvent('lostpointercapture', {
            pointerId: 10,
            pointerType: 'mouse',
            bubbles: true,
          }),
        );
        const afterLostCapture = h.pointers.map((p) => p.kind);

        h.reset();
        for (let i = 1; i <= 5; i++) {
          el.dispatchEvent(
            new PointerEvent('pointermove', {
              pointerId: 11,
              pointerType: 'mouse',
              button: -1,
              buttons: 0,
              clientX: 100 + i * 10,
              clientY: 200 + i * 5,
              bubbles: true,
            }),
          );
        }
        const hoverBeforeRaf = h.pointers.length;

        requestAnimationFrame(() => {
          resolve({
            afterLostCapture,
            hoverBeforeRaf,
            hoverAfterRaf: h.pointers.map((p) => ({ kind: p.kind, x: p.x, y: p.y, device: p.device })),
          });
        });
      }),
  );

  expect(result.afterLostCapture).toEqual(['down', 'cancel']);
  expect(result.hoverBeforeRaf).toBe(0);
  expect(result.hoverAfterRaf).toEqual([{ kind: 'move', x: 150, y: 225, device: 'mouse' }]);
});

test('afterInput runs synchronously before the handler returns for pointer, key, ui, and uiKey', async ({
  page,
}) => {
  await loadHarness(page);

  const result = await page.evaluate(() => {
    const el = document.getElementById('canvas')!;
    const h = window.__inputHarness!;

    const checkSync = (effectKind: string, trigger: () => void) => {
      let inTask = true;
      let ranInSameTask = false;
      let seenKind: string | null = null;
      h.setAfterInputProbe((effects) => {
        ranInSameTask = inTask;
        seenKind = effects[0]?.kind ?? null;
      });
      trigger();
      inTask = false;
      h.setAfterInputProbe(null);
      return { ranInSameTask, seenKind, expected: effectKind };
    };

    const pointerRes = checkSync('beginEdit', () => {
      h.pushEffects([{ kind: 'beginEdit', id: 'n1', text: 'abc', selStart: 0, selEnd: 3 }]);
      el.dispatchEvent(
        new PointerEvent('pointerdown', {
          pointerId: 20,
          pointerType: 'mouse',
          clientX: 150,
          clientY: 150,
          bubbles: true,
          cancelable: true,
        }),
      );
      el.dispatchEvent(
        new PointerEvent('pointerup', {
          pointerId: 20,
          pointerType: 'mouse',
          clientX: 150,
          clientY: 150,
          bubbles: true,
          cancelable: true,
        }),
      );
    });

    const keyRes = checkSync('readClipboard', () => {
      h.pushEffects([{ kind: 'readClipboard' }]);
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'f', code: 'KeyF', bubbles: true, cancelable: true }),
      );
    });

    const uiRes = checkSync('pickFile', () => {
      h.pushEffects([{ kind: 'pickFile', purpose: 'drop', extensions: ['png'], multiple: true }]);
      h.callUi('dock', 'addImage', true);
    });

    const uiKeyRes = checkSync('focusUi', () => {
      h.pushEffects([{ kind: 'focusUi', id: 'prop-x' }]);
      h.callUiKey('properties', 'prop-x', 'Enter', 'Enter', 0, '');
    });

    return { pointerRes, keyRes, uiRes, uiKeyRes };
  });

  for (const r of [result.pointerRes, result.keyRes, result.uiRes, result.uiKeyRes]) {
    expect(r.ranInSameTask).toBe(true);
    expect(r.seenKind).toBe(r.expected);
  }
});

test('hiding the page calls flush once and keys are ignored while the text sink has focus', async ({
  page,
}) => {
  await loadHarness(page);

  // Focus hidden text sink and send keys -> the presses must NOT reach app.key(). Releases always do (keyboard.ts:
  // a key held while the focus moves would stay stuck in the core).
  await page.evaluate(() => {
    (document.getElementById('text-sink') as HTMLTextAreaElement).focus();
  });
  await page.keyboard.press('f');
  await page.keyboard.press('Escape');

  const keysWhileTextSinkFocused = await page.evaluate(() => window.__inputHarness!.keys.filter((k) => k.down).length);
  expect(keysWhileTextSinkFocused).toBe(0);

  // Hide the page via visibilitychange -> hidden, then pagehide -> flush called once total.
  const flushResult = await page.evaluate(() => {
    const h = window.__inputHarness!;
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => 'hidden',
    });
    document.dispatchEvent(new Event('visibilitychange'));
    const afterVis = h.flushes;
    window.dispatchEvent(new Event('pagehide'));
    const afterPageHide = h.flushes;

    // Show again, then pagehide alone -> flushes once more.
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => 'visible',
    });
    document.dispatchEvent(new Event('visibilitychange'));
    window.dispatchEvent(new Event('pagehide'));
    const afterSecondHide = h.flushes;

    return { afterVis, afterPageHide, afterSecondHide, reasons: h.flushReasons.slice() };
  });

  expect(flushResult.afterVis).toBe(1);
  expect(flushResult.afterPageHide).toBe(1);
  expect(flushResult.afterSecondHide).toBe(2);
  expect(flushResult.reasons).toEqual(['visibilitychange', 'pagehide']);
});

test('viewport resize updates setViewport and pageshow triggers connection check', async ({
  page,
}, testInfo) => {
  await loadHarness(page);

  if (testInfo.project.name !== 'iPhone 15') {
    await page.setViewportSize({ width: 920, height: 640 });
    await page.waitForFunction(() =>
      window.__inputHarness!.viewports.some((v) => v.width === 920 && v.height === 640),
    );
  }

  await page.evaluate(() => {
    window.dispatchEvent(new Event('pageshow'));
  });

  const checks = await page.evaluate(() => ({
    connectionChecks: window.__inputHarness!.connectionChecks,
    ticks: window.__inputHarness!.ticks.length,
  }));

  expect(checks.connectionChecks).toContain('pageshow');
  expect(checks.ticks).toBeGreaterThanOrEqual(1);
});
