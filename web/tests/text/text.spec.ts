import { expect, test, type Page } from '@playwright/test';

const NOTE = { x: 120, y: 260 }; // inside the harness note (40, 200, 300, 120)
const OUTSIDE = { x: 370, y: 560 }; // on the canvas, outside the note, inside every profile's viewport

type Call = [string, ...unknown[]];

async function open(page: Page) {
  await page.goto('/tests/text/harness.html');
  await page.waitForFunction(() => Boolean(window.__text));
}

async function doubleTap(page: Page, hasTouch: boolean, at = NOTE) {
  if (hasTouch) {
    await page.touchscreen.tap(at.x, at.y);
    await page.waitForTimeout(60); // gesture timing: the gap between the two taps of a double tap
    await page.touchscreen.tap(at.x, at.y);
  } else {
    await page.mouse.dblclick(at.x, at.y);
  }
}

async function tap(page: Page, hasTouch: boolean, at: { x: number; y: number }) {
  if (hasTouch) await page.touchscreen.tap(at.x, at.y);
  else await page.mouse.click(at.x, at.y);
}

const calls = (page: Page) => page.evaluate(() => window.__text.log.calls.filter((c) => c[0] !== 'pointer')) as Promise<Call[]>;
const focused = (page: Page) => page.evaluate(() => document.activeElement === window.__text.textarea);
const pageState = (page: Page) =>
  page.evaluate(() => ({ scale: window.visualViewport?.scale ?? 1, scrollY: window.scrollY, scrollX: window.scrollX }));

async function beginEditing(page: Page, hasTouch: boolean) {
  await doubleTap(page, hasTouch);
  await expect.poll(() => focused(page)).toBe(true);
}

test.describe('text sink', () => {
  test('a double tap focuses the one 16 px text area inside the pointer handler; no zoom, no scroll', async ({
    page,
    hasTouch,
  }) => {
    await open(page);
    await beginEditing(page, hasTouch);
    const info = await page.evaluate(() => {
      const ta = window.__text.textarea;
      const cs = getComputedStyle(ta);
      return {
        count: document.querySelectorAll('textarea').length,
        fontSize: cs.fontSize,
        pointerEvents: cs.pointerEvents,
        opacity: cs.opacity,
        value: ta.value,
        sync: window.__text.log.afterInputEvents,
        rect: ta.getBoundingClientRect().toJSON(),
      };
    });
    expect(info.count).toBe(1);
    expect(info.fontSize).toBe('16px');
    expect(info.pointerEvents).toBe('none');
    expect(info.opacity).toBe('0');
    expect(info.value).toBe('hello');
    // afterInput ran inside a pointer handler (a user gesture), where focus opens the phone keyboard: E12 sends a
    // touch double tap's press at pointerup, a mouse one at pointerdown. Never from an animation frame.
    expect(['pointerdown', 'pointerup']).toContain(info.sync[0]);
    // At the overlay caret: note x 40 + 8 + 5 chars * 9, y 200 + 8.
    // Until the overlay has a caret it waits at the tap; then it sits at the caret.
    expect(Math.abs(info.rect.top - NOTE.y) < 30 || Math.round(info.rect.top) === 208).toBe(true);
    await expect
      .poll(() => page.evaluate(() => {
        const r = window.__text.textarea.getBoundingClientRect();
        return [Math.round(r.left), Math.round(r.top)];
      }))
      .toEqual([93, 208]);
    expect(await pageState(page)).toEqual({ scale: 1, scrollY: 0, scrollX: 0 });
  });

  test('typing after a double tap reaches textInput with the whole value and the selection follows', async ({
    page,
    hasTouch,
  }) => {
    await open(page);
    await beginEditing(page, hasTouch);
    await page.keyboard.type(' wo');
    await page.keyboard.insertText('🎨');
    await expect.poll(() => page.evaluate(() => window.__text.log.text)).toBe('hello wo🎨');
    const c = await calls(page);
    const inputs = c.filter((x) => x[0] === 'textInput').map((x) => x[1]);
    expect(inputs).toEqual(['hello ', 'hello w', 'hello wo', 'hello wo🎨']);
    await expect
      .poll(async () => (await calls(page)).filter((x) => x[0] === 'textSelection').at(-1))
      .toEqual(['textSelection', 10, 10]); // emoji counts 2 UTF-16 units
    expect(await pageState(page)).toEqual({ scale: 1, scrollY: 0, scrollX: 0 });
    expect(await focused(page)).toBe(true);
  });

  test('a caret move by the core is set on the text area with no echo; Escape ends with no textBlur', async ({
    page,
    hasTouch,
  }) => {
    await open(page);
    await beginEditing(page, hasTouch);
    // Left is native (spec 6.4): the browser moves the caret and the sink reports it.
    await page.keyboard.press('ArrowLeft');
    await page.keyboard.press('ArrowLeft');
    await expect.poll(async () => (await calls(page)).at(-1)).toEqual(['textSelection', 3, 3]);
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => page.evaluate(() => [window.__text.textarea.selectionStart, window.__text.textarea.selectionEnd]))
      .toEqual([5, 5]);
    let c = await calls(page);
    // The core's caret move was written back without a textSelection echo.
    expect(c.at(-1)).toEqual(['textKey', 'ArrowDown', 'ArrowDown', 0]);
    await page.keyboard.press('Escape');
    await expect.poll(() => focused(page)).toBe(false);
    c = await calls(page);
    expect(c.filter((x) => x[0] === 'textBlur')).toEqual([]);
    expect(await page.evaluate(() => window.__text.sink.editing())).toBe(null);
  });

  test('a tap outside the note blurs once; the selection bar keeps the edit', async ({ page, hasTouch }) => {
    await open(page);
    await beginEditing(page, hasTouch);
    await tap(page, hasTouch, { x: 60, y: 162 }); // Bold in the selection bar
    await expect.poll(async () => (await calls(page)).some((x) => x[0] === 'ui')).toBe(true);
    expect(await page.evaluate(() => window.__text.sink.editing())).toBe('n1');
    await expect.poll(() => focused(page)).toBe(true);
    await page.keyboard.type('!');
    await expect.poll(() => page.evaluate(() => window.__text.log.text)).toBe('hello!');

    // A panel field takes the focus: the edit ends with one textBlur.
    await tap(page, hasTouch, { x: 60, y: 410 });
    await expect.poll(async () => (await calls(page)).filter((x) => x[0] === 'textBlur').length).toBe(1);
    expect(await page.evaluate(() => window.__text.sink.editing())).toBe(null);

    // Re-editing reuses the same text area; a canvas tap outside ends through the core (endEdit, no textBlur).
    await beginEditing(page, hasTouch);
    await tap(page, hasTouch, OUTSIDE);
    await expect.poll(() => focused(page)).toBe(false);
    expect((await calls(page)).filter((x) => x[0] === 'textBlur').length).toBe(1);
    expect(await page.evaluate(() => document.querySelectorAll('textarea').length)).toBe(1);
  });

  test('CDP IME: composing and final text reach textInput, no textKey in between', async ({ page, browserName, hasTouch }) => {
    test.skip(browserName !== 'chromium', 'Input.imeSetComposition is Chromium-only');
    await open(page);
    await beginEditing(page, hasTouch);
    const cdp = await page.context().newCDPSession(page);
    await page.evaluate(() => { window.__text.log.calls.length = 0; });
    await cdp.send('Input.imeSetComposition', { text: 'ti', selectionStart: 2, selectionEnd: 2 });
    await cdp.send('Input.imeSetComposition', { text: 'tiê', selectionStart: 3, selectionEnd: 3 });
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'rawKeyDown', key: 'Process', code: 'KeyN', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229,
    });
    await cdp.send('Input.imeSetComposition', { text: 'tiến', selectionStart: 4, selectionEnd: 4 });
    await cdp.send('Input.insertText', { text: 'tiếng' });
    await cdp.send('Input.imeSetComposition', { text: 'にほんご', selectionStart: 4, selectionEnd: 4 });
    await cdp.send('Input.insertText', { text: '日本語' });
    await expect.poll(() => page.evaluate(() => window.__text.log.text)).toBe('hellotiếng日本語');
    const c = (await calls(page)).filter((x) => x[0] !== 'textSelection');
    expect(c.map((x) => x[0])).not.toContain('textKey');
    const inputs = c.map((x) => x[1]);
    expect(inputs).toEqual(
      expect.arrayContaining(['helloti', 'hellotiê', 'hellotiến', 'hellotiếng', 'hellotiếngにほんご', 'hellotiếng日本語']),
    );
    expect(inputs.at(-1)).toBe('hellotiếng日本語');
    // No duplicate sends of the same value.
    expect(new Set(inputs).size).toBe(inputs.length);
    expect(await focused(page)).toBe(true);
  });

  test('WebKit composition: keys while composing are not sent; final value is sent once', async ({
    page,
    browserName,
    hasTouch,
  }) => {
    test.skip(browserName !== 'webkit', 'synthetic composition events, WebKit path');
    await open(page);
    await beginEditing(page, hasTouch);
    await page.evaluate(() => {
      window.__text.log.calls.length = 0;
      const ta = window.__text.textarea;
      ta.dispatchEvent(new CompositionEvent('compositionstart', { data: '' }));
      ta.value = 'helloにほん';
      ta.dispatchEvent(new InputEvent('input', { data: 'にほん', inputType: 'insertCompositionText', isComposing: true }));
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', isComposing: true, bubbles: true }));
      ta.value = 'hello日本語';
      ta.dispatchEvent(new CompositionEvent('compositionend', { data: '日本語' }));
      ta.dispatchEvent(new InputEvent('input', { data: '日本語', inputType: 'insertFromComposition', isComposing: false }));
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 229, bubbles: true }));
    });
    const c = (await calls(page)).filter((x) => x[0] !== 'textSelection');
    expect(c).toEqual([
      ['textInput', 'helloにほん'],
      ['textInput', 'hello日本語'],
    ]);
  });

  test('a shrinking visual viewport keeps the text area inside it without scrolling the page', async ({
    page,
    hasTouch,
  }) => {
    await open(page);
    await beginEditing(page, hasTouch);
    const size = page.viewportSize()!;
    await page.setViewportSize({ width: size.width, height: 240 });
    // The visual viewport has shrunk, and the sink has had a frame to follow it.
    await page.waitForFunction(() => window.visualViewport!.height <= 240);
    await page.evaluate(() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r()))));
    const r = await page.evaluate(() => ({
      bottom: window.__text.textarea.getBoundingClientRect().bottom,
      vv: window.visualViewport!.height,
      scrollY: window.scrollY,
      scale: window.visualViewport!.scale,
    }));
    expect(r.bottom).toBeLessThanOrEqual(r.vv);
    expect(r.scrollY).toBe(0);
    expect(r.scale).toBe(1);
    expect(await focused(page)).toBe(true);
  });
});
