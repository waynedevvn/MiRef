import { describe, expect, it, vi } from 'vitest';
import type { App, ShellEffect } from '../../src/api';
import {
  MOD_ALT,
  MOD_CMD,
  MOD_CTRL,
  MOD_SHIFT,
  attachInput,
  attachKeyboard,
  attachPointer,
  attachViewport,
  attachWheel,
  createFrameLoop,
  ctrlWheelToScale,
  eventMods,
  pointerDevice,
  shouldBlockCanvasWheel,
} from '../../src/input';
import { createMockApp } from '../../src/mock';
import { isPenEraser } from '../../src/input/pointer';
import { isPreciseWheel } from '../../src/input/wheel';

type Listener = (ev: unknown) => void;

class FakeTarget {
  private listeners = new Map<string, Set<Listener>>();

  addEventListener(type: string, fn: Listener): void {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(fn);
  }

  removeEventListener(type: string, fn: Listener): void {
    this.listeners.get(type)?.delete(fn);
  }

  dispatch(type: string, ev: Record<string, unknown> = {}): Record<string, unknown> {
    let defaultPrevented = Boolean(ev.defaultPrevented);
    const full = {
      type,
      target: this,
      cancelable: true,
      ...ev,
      get defaultPrevented() {
        return defaultPrevented;
      },
      preventDefault() {
        defaultPrevented = true;
      },
    };
    for (const fn of [...(this.listeners.get(type) ?? [])]) {
      fn(full);
    }
    return full;
  }
}

class FakeElement extends FakeTarget {
  tagName = 'CANVAS';
  style: Record<string, string> = {};
  clientWidth = 800;
  clientHeight = 600;
  captured = new Set<number>();
  private rect = { left: 10, top: 20, width: 800, height: 600 };

  setRect(r: { left: number; top: number; width: number; height: number }) {
    this.rect = r;
    this.clientWidth = r.width;
    this.clientHeight = r.height;
  }

  getBoundingClientRect() {
    return this.rect;
  }

  setPointerCapture(id: number) {
    this.captured.add(id);
  }

  hasPointerCapture(id: number) {
    return this.captured.has(id);
  }

  emitLostCaptureOnRelease = false;

  releasePointerCapture(id: number) {
    const had = this.captured.delete(id);
    if (had && this.emitLostCaptureOnRelease) {
      this.dispatch('lostpointercapture', { pointerId: id, pointerType: '' });
    }
  }
}

class FakeWindow extends FakeTarget {
  innerWidth = 800;
  innerHeight = 600;
  devicePixelRatio = 2;
  visualViewport = Object.assign(new FakeTarget(), {
    width: 800,
    height: 600,
    scale: 1,
  });
  private nextRaf = 1;
  private rafs = new Map<number, FrameRequestCallback>();

  requestAnimationFrame(cb: FrameRequestCallback): number {
    const id = this.nextRaf++;
    this.rafs.set(id, cb);
    return id;
  }

  cancelAnimationFrame(id: number): void {
    this.rafs.delete(id);
  }

  flushRaf(ts = 16): number {
    const entries = [...this.rafs.entries()];
    this.rafs.clear();
    for (const [, cb] of entries) cb(ts);
    return entries.length;
  }

  pendingRafCount(): number {
    return this.rafs.size;
  }

  setInterval(fn: () => void, ms: number): number {
    return globalThis.setInterval(fn, ms) as unknown as number;
  }

  clearInterval(id: number): void {
    globalThis.clearInterval(id as unknown as ReturnType<typeof setInterval>);
  }

  setTimeout(fn: () => void, ms: number): number {
    return globalThis.setTimeout(fn, ms) as unknown as number;
  }

  clearTimeout(id: number): void {
    globalThis.clearTimeout(id as unknown as ReturnType<typeof setTimeout>);
  }
}

class FakeDocument extends FakeTarget {
  visibilityState: DocumentVisibilityState = 'visible';
  activeElement: unknown = null;
  documentElement = { style: { overflow: '', overscrollBehavior: '' } };
  body = { style: { overflow: '', overscrollBehavior: '' } };
}

function makePointerEvent(
  surface: FakeElement,
  overrides: Partial<{
    pointerId: number;
    pointerType: string;
    clientX: number;
    clientY: number;
    button: number;
    buttons: number;
    detail: number;
    shiftKey: boolean;
    altKey: boolean;
    ctrlKey: boolean;
    metaKey: boolean;
    pressure: number;
    target: unknown;
  }> = {},
) {
  return {
    target: overrides.target ?? surface,
    pointerId: overrides.pointerId ?? 1,
    pointerType: overrides.pointerType ?? 'touch',
    clientX: overrides.clientX ?? 110,
    clientY: overrides.clientY ?? 120,
    button: overrides.button ?? 0,
    buttons: overrides.buttons ?? 1,
    detail: overrides.detail ?? 0,
    shiftKey: overrides.shiftKey ?? false,
    altKey: overrides.altKey ?? false,
    ctrlKey: overrides.ctrlKey ?? false,
    metaKey: overrides.metaKey ?? false,
    pressure: overrides.pressure ?? 0,
  };
}

describe('mods helpers', () => {
  it('encodes modifier bitmask matching ref-core nav.rs', () => {
    expect(eventMods({ shiftKey: false, altKey: false, ctrlKey: false, metaKey: false })).toBe(0);
    expect(eventMods({ shiftKey: true, altKey: false, ctrlKey: false, metaKey: false })).toBe(MOD_SHIFT);
    expect(eventMods({ shiftKey: false, altKey: true, ctrlKey: false, metaKey: false })).toBe(MOD_ALT);
    expect(eventMods({ shiftKey: false, altKey: false, ctrlKey: true, metaKey: false })).toBe(MOD_CTRL);
    expect(eventMods({ shiftKey: false, altKey: false, ctrlKey: false, metaKey: true })).toBe(MOD_CMD);
    expect(eventMods({ shiftKey: true, altKey: true, ctrlKey: true, metaKey: true })).toBe(15);
  });

  it('normalizes pointer device types', () => {
    expect(pointerDevice('touch')).toBe('touch');
    expect(pointerDevice('pen')).toBe('pen');
    expect(pointerDevice('mouse')).toBe('mouse');
    expect(pointerDevice('')).toBe('mouse');
  });
});

describe('attachPointer', () => {
  it('sets touch-action: none, captures pointer, and emits ordered single-finger drag events', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const pointer = vi.fn();
    const pinch = vi.fn();
    const onInput = vi.fn();

    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch },
      { win: win as unknown as Window, onInput },
    );

    expect(surface.style.touchAction).toBe('none');

    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 7, clientX: 110, clientY: 120 }));
    expect(surface.captured.has(7)).toBe(true);
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 7, clientX: 140, clientY: 160 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 7, clientX: 140, clientY: 160 }));
    expect(surface.captured.has(7)).toBe(false);

    expect(pointer.mock.calls).toEqual([
      ['down', 7, 100, 100, 0, 0, 'touch', 1, 0.5],
      ['move', 7, 130, 140, 0, 0, 'touch', 0, 0.5],
      ['up', 7, 130, 140, 0, 0, 'touch', 1, 0.5],
    ]);
    expect(pinch).not.toHaveBeenCalled();
    expect(onInput).toHaveBeenCalledTimes(3);

    handle.destroy();
    expect(surface.style.touchAction).toBe('');
  });

  it('forwards pen pressure on down/move and keeps the last reading when the pen lifts at 0', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const pointer = vi.fn();

    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch: vi.fn() },
      { win: win as unknown as Window },
    );

    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 9, pointerType: 'pen', pressure: 0.3 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 9, pointerType: 'pen', clientX: 140, clientY: 150, pressure: 0.85 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 9, pointerType: 'pen', clientX: 140, clientY: 150, pressure: 0 }));

    expect(pointer.mock.calls.map((call) => call[8])).toEqual([0.3, 0.85, 0.85]);
    // A device without pressure stays at the core's 0.5 mouse default.
    pointer.mockClear();
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 10, pointerType: 'mouse' }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 10, pointerType: 'mouse' }));
    expect(pointer.mock.calls.map((call) => call[8])).toEqual([0.5, 0.5]);

    handle.destroy();
  });

  it('counts double-taps accurately even when PointerEvent.detail is 0', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    let t = 1000;
    const pointer = vi.fn();

    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch: vi.fn() },
      { win: win as unknown as Window, now: () => t },
    );

    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 1, clientX: 210, clientY: 220 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 1, clientX: 210, clientY: 220 }));
    t += 180;
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 2, clientX: 214, clientY: 222 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 2, clientX: 214, clientY: 222 }));

    expect(pointer.mock.calls[0][7]).toBe(1);
    expect(pointer.mock.calls[1][7]).toBe(1);
    expect(pointer.mock.calls[2][7]).toBe(2);
    expect(pointer.mock.calls[3][7]).toBe(2);

    handle.destroy();
  });

  it('touch double tap only after a real tap: a short pan, a second press that drags, or a pinch never open', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    let t = 1000;
    const pointer = vi.fn();
    const pinch = vi.fn();
    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch },
      { win: win as unknown as Window, now: () => t },
    );
    const ev = (id: number, x: number, y: number) => makePointerEvent(surface, { pointerId: id, clientX: x, clientY: y });
    const twos = () => pointer.mock.calls.filter((c) => c[7] === 2).length;

    // A 15 px pan stroke is not a tap: the next tap is a single tap.
    surface.dispatch('pointerdown', ev(1, 100, 100));
    surface.dispatch('pointermove', ev(1, 115, 100));
    surface.dispatch('pointerup', ev(1, 115, 100));
    t += 100;
    surface.dispatch('pointerdown', ev(2, 105, 100));
    surface.dispatch('pointerup', ev(2, 105, 100));
    expect(twos()).toBe(0);

    // Tap, then a press that drags: sent as a plain press (clicks 1) at its start, then the move.
    t += 1000;
    pointer.mockClear();
    surface.dispatch('pointerdown', ev(3, 200, 200));
    surface.dispatch('pointerup', ev(3, 200, 200));
    t += 100;
    surface.dispatch('pointerdown', ev(4, 202, 200));
    expect(pointer.mock.calls.length).toBe(2); // held back
    surface.dispatch('pointermove', ev(4, 230, 200));
    surface.dispatch('pointerup', ev(4, 230, 200));
    expect(pointer.mock.calls.slice(2).map((c) => [c[0], c[7]])).toEqual([['down', 1], ['move', 0], ['up', 1]]);

    // Tap, then two fingers to pinch: nothing with clicks 2, no stray down.
    t += 1000;
    pointer.mockClear();
    surface.dispatch('pointerdown', ev(5, 300, 300));
    surface.dispatch('pointerup', ev(5, 300, 300));
    t += 100;
    surface.dispatch('pointerdown', ev(6, 300, 300));
    surface.dispatch('pointerdown', ev(7, 360, 300));
    surface.dispatch('pointermove', ev(7, 380, 300));
    expect(twos()).toBe(0);
    expect(pointer.mock.calls.map((c) => c[0])).toEqual(['down', 'up']);
    expect(pinch).toHaveBeenCalled();
    handle.destroy();
  });

  it('converts two touch pointers into pinch with exact telescoping scale and ignores a third finger', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const pointer = vi.fn();
    const pinch = vi.fn();

    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch },
      { win: win as unknown as Window },
    );

    // Finger 1 down at (200, 300) in canvas coords => client (210, 320)
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 1, clientX: 210, clientY: 320 }));
    // Finger 2 down at (300, 300) => client (310, 320), initial dist = 100, mid = (250, 300)
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 2, clientX: 310, clientY: 320 }));

    // Finger 1 must be cancelled when entering pinch.
    expect(pointer.mock.calls).toEqual([
      ['down', 1, 200, 300, 0, 0, 'touch', 1, 0.5],
      ['cancel', 1, 200, 300, 0, 0, 'touch', 0, 0.5],
    ]);
    expect(handle.isTouchPinching()).toBe(true);

    // Third finger down and moving wildly must be completely ignored.
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 3, clientX: 50, clientY: 50 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 3, clientX: 700, clientY: 500 }));
    expect(pinch).not.toHaveBeenCalled();

    // Spread fingers 1 and 2 from dist 100 -> 200 while panning midpoint +20 in x, -10 in y.
    const steps = 10;
    for (let i = 1; i <= steps; i++) {
      const f = i / steps;
      const halfSpan = 50 + 50 * f; // 50 -> 100 (dist 100 -> 200)
      const midX = 250 + 20 * f;
      const midY = 300 - 10 * f;
      surface.dispatch(
        'pointermove',
        makePointerEvent(surface, { pointerId: 1, clientX: midX - halfSpan + 10, clientY: midY + 20 }),
      );
      surface.dispatch(
        'pointermove',
        makePointerEvent(surface, { pointerId: 2, clientX: midX + halfSpan + 10, clientY: midY + 20 }),
      );
    }

    const totalScale = pinch.mock.calls.reduce((acc, call) => acc * call[2], 1);
    const totalDx = pinch.mock.calls.reduce((acc, call) => acc + call[3], 0);
    const totalDy = pinch.mock.calls.reduce((acc, call) => acc + call[4], 0);

    expect(totalScale).toBeCloseTo(2.0, 5);
    expect(totalDx).toBeCloseTo(20, 5);
    expect(totalDy).toBeCloseTo(-10, 5);

    // Lifting 3rd finger does not end pinch.
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 3, clientX: 700, clientY: 500 }));
    expect(handle.isTouchPinching()).toBe(true);

    // Lifting finger 2 ends pinch; remaining finger 1 stays in cooldown until lifted.
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 2, clientX: 380, clientY: 310 }));
    expect(handle.isTouchPinching()).toBe(false);
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 1, clientX: 165, clientY: 310 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 1, clientX: 165, clientY: 310 }));

    // No stray pointer events emitted during or after pinch release.
    expect(pointer).toHaveBeenCalledTimes(2);
    handle.destroy();
  });

  it('ignores pointer events starting on a DOM panel', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const pointer = vi.fn();
    const panelTarget = { tagName: 'BUTTON' };

    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch: vi.fn() },
      { win: win as unknown as Window },
    );

    surface.dispatch('pointerdown', makePointerEvent(surface, { target: panelTarget, pointerType: 'mouse' }));
    expect(pointer).not.toHaveBeenCalled();
    handle.destroy();
  });
});

describe('trackpad and stylus detection (#137, #163)', () => {
  it('reads pixel, two-axis and small wheel steps as trackpad, notched wheels as a mouse', () => {
    const read = (deltaMode: number, deltaX: number, deltaY: number) => isPreciseWheel({ deltaMode, deltaX, deltaY });
    expect(read(0, 0, 100)).toBe(false); // notched wheel
    expect(read(1, 0, 3)).toBe(false); // line mode
    expect(read(0, 4, 100)).toBe(true); // horizontal movement
    expect(read(0, 0, 7)).toBe(true); // small step
    expect(read(0, 0, 120.5)).toBe(true); // fractional
  });

  it('marks the pen eraser end by button 5 or buttons & 32, never for mouse or touch', () => {
    expect(isPenEraser('pen', { button: 5, buttons: 1 })).toBe(true);
    expect(isPenEraser('pen', { button: 0, buttons: 32 })).toBe(true);
    expect(isPenEraser('pen', { button: 0, buttons: 1 })).toBe(false);
    expect(isPenEraser('mouse', { button: 5, buttons: 0 })).toBe(false);
  });

  it('forwards Mouse4/5 and pen eraser button 5 cleanly while blocking browser back/forward', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const pointer = vi.fn();
    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch: vi.fn() },
      { win: win as unknown as Window },
    );

    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 1, pointerType: 'pen', button: 0, buttons: 32 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 1, pointerType: 'pen', button: 0, buttons: 0 }));
    expect(pointer.mock.calls.map((c) => [c[0], c[4], c[6]])).toEqual([
      ['down', 5, 'pen'],
      ['up', 5, 'pen'],
    ]);

    pointer.mockClear();
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 2, pointerType: 'mouse', button: 3, buttons: 8 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 2, pointerType: 'mouse', button: 3, buttons: 0 }));
    const aux3 = surface.dispatch('auxclick', { button: 3 });
    const up4 = surface.dispatch('mouseup', { button: 4 });
    const up0 = surface.dispatch('mouseup', { button: 0 });
    expect(pointer.mock.calls.map((c) => [c[0], c[4]])).toEqual([['down', 3], ['up', 3]]);
    expect(aux3.defaultPrevented).toBe(true);
    expect(up4.defaultPrevented).toBe(true);
    expect(up0.defaultPrevented).toBe(false);
    handle.destroy();
  });
});

describe('attachWheel', () => {
  it('routes normal wheel to app.wheel and ctrl+wheel to app.pinch', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const doc = new FakeDocument();
    const wheel = vi.fn();
    const pinch = vi.fn();

    const handle = attachWheel(
      surface as unknown as HTMLElement,
      { wheel, pinch },
      { win: win as unknown as Window, doc: doc as unknown as Document },
    );

    const w1 = surface.dispatch('wheel', {
      clientX: 210,
      clientY: 220,
      deltaX: 12,
      deltaY: -24,
      deltaMode: 0,
      shiftKey: true,
      altKey: false,
      ctrlKey: false,
      metaKey: false,
    });
    expect(w1.defaultPrevented).toBe(true);
    expect(wheel).toHaveBeenCalledWith(200, 200, 12, -24, MOD_SHIFT, true);

    const w2 = surface.dispatch('wheel', {
      clientX: 210,
      clientY: 220,
      deltaX: 0,
      deltaY: -50,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: true,
      metaKey: false,
    });
    expect(w2.defaultPrevented).toBe(true);
    expect(pinch).toHaveBeenCalledWith(200, 200, ctrlWheelToScale(-50), 0, 0);
    expect(pinch.mock.calls[0][2]).toBeGreaterThan(1);

    handle.destroy();
  });

  it('handles Safari gesturestart/change/end fallback and suppresses it when touch-pinching', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const doc = new FakeDocument();
    const pinch = vi.fn();
    let touchPinching = false;

    const handle = attachWheel(
      surface as unknown as HTMLElement,
      { wheel: vi.fn(), pinch },
      {
        win: win as unknown as Window,
        doc: doc as unknown as Document,
        isTouchPinching: () => touchPinching,
      },
    );

    const gs = surface.dispatch('gesturestart', { scale: 1, clientX: 310, clientY: 220 });
    expect(gs.defaultPrevented).toBe(true);
    surface.dispatch('gesturechange', { scale: 1.5, clientX: 310, clientY: 220 });
    surface.dispatch('gesturechange', { scale: 2.0, clientX: 310, clientY: 220 });
    surface.dispatch('gestureend', { scale: 2.0, clientX: 310, clientY: 220 });

    const product = pinch.mock.calls.reduce((acc, c) => acc * c[2], 1);
    expect(product).toBeCloseTo(2.0, 5);
    expect(pinch.mock.calls[0][0]).toBe(300);
    expect(pinch.mock.calls[0][1]).toBe(200);

    // While touch-pinching, Safari gesture events still preventDefault but do not double-emit pinch.
    pinch.mockClear();
    touchPinching = true;
    const gs2 = surface.dispatch('gesturestart', { scale: 1, clientX: 310, clientY: 220 });
    const gc2 = surface.dispatch('gesturechange', { scale: 1.4, clientX: 310, clientY: 220 });
    expect(gs2.defaultPrevented).toBe(true);
    expect(gc2.defaultPrevented).toBe(true);
    expect(pinch).not.toHaveBeenCalled();

    handle.destroy();
  });

  it('passes wheel and pinch over non-scrollable floating toolbars through to canvas, while keeping scrollable panels and modals isolated', () => {
    class MockDomNode {
      tagName: string;
      parentElement: MockDomNode | null = null;
      scrollHeight = 40;
      clientHeight = 40;
      scrollWidth = 300;
      clientWidth = 300;
      style: { overflowX?: string; overflowY?: string; overflow?: string } = {};
      private attrs: Record<string, string>;
      private classes: Set<string>;
      constructor(tag: string, opts: { attrs?: Record<string, string>; classes?: string[] } = {}) {
        this.tagName = tag;
        this.attrs = opts.attrs ?? {};
        this.classes = new Set(opts.classes ?? []);
      }
      closest(selector: string): MockDomNode | null {
        const parts = selector.split(',').map((s) => s.trim());
        let cur: MockDomNode | null = this;
        while (cur) {
          for (const part of parts) {
            if (part === '[data-panel]' && 'data-panel' in cur.attrs) return cur;
            if (part === '[role="toolbar"]' && cur.attrs.role === 'toolbar') return cur;
            if (part === '[role="dialog"]' && cur.attrs.role === 'dialog') return cur;
            if (part === '[role="menu"]' && cur.attrs.role === 'menu') return cur;
            if (part === '.miref-menu-surface' && cur.classes.has('miref-menu-surface')) return cur;
          }
          cur = cur.parentElement;
        }
        return null;
      }
      contains(other: unknown): boolean {
        let cur = other as MockDomNode | null;
        while (cur) {
          if (cur === this) return true;
          cur = cur.parentElement;
        }
        return false;
      }
    }

    const viewer = new MockDomNode('DIV');
    const surface = new FakeElement();
    surface.tagName = 'DIV';
    (surface as unknown as { parentElement: MockDomNode; contains: (n: unknown) => boolean }).parentElement = viewer;
    (surface as unknown as { contains: (n: unknown) => boolean }).contains = () => false;

    const selectionBar = new MockDomNode('DIV', { attrs: { 'data-panel': 'selection', role: 'toolbar' } });
    selectionBar.parentElement = viewer;
    const barBtn = new MockDomNode('BUTTON');
    barBtn.parentElement = selectionBar;

    const scrollList = new MockDomNode('DIV', { attrs: { 'data-panel': 'layers' } });
    scrollList.parentElement = viewer;
    scrollList.style.overflowY = 'auto';
    scrollList.scrollHeight = 500;
    scrollList.clientHeight = 200;
    const listRow = new MockDomNode('DIV');
    listRow.parentElement = scrollList;

    const modal = new MockDomNode('DIV', { attrs: { role: 'dialog' } });
    modal.parentElement = viewer;
    const modalBody = new MockDomNode('DIV');
    modalBody.parentElement = modal;

    const outside = new MockDomNode('DIV');

    const win = new FakeWindow();
    const doc = new FakeDocument();
    const wheel = vi.fn();
    const pinch = vi.fn();
    const handle = attachWheel(
      surface as unknown as HTMLElement,
      { wheel, pinch },
      { win: win as unknown as Window, doc: doc as unknown as Document },
    );

    // 1. Wheel over non-scrollable selection bar (bubbled to doc as sibling of surface) pans the canvas.
    const wBar = doc.dispatch('wheel', {
      target: barBtn,
      clientX: 210,
      clientY: 220,
      deltaX: 30,
      deltaY: -15,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: false,
      metaKey: false,
    });
    expect(wBar.defaultPrevented).toBe(true);
    expect(wheel).toHaveBeenCalledWith(200, 200, 30, -15, 0, true);

    // 2. Ctrl+wheel (trackpad pinch) over selection bar zooms the canvas.
    const wPinch = doc.dispatch('wheel', {
      target: barBtn,
      clientX: 210,
      clientY: 220,
      deltaX: 0,
      deltaY: -40,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: true,
      metaKey: false,
    });
    expect(wPinch.defaultPrevented).toBe(true);
    expect(pinch).toHaveBeenCalledWith(200, 200, ctrlWheelToScale(-40), 0, 0);

    // 3. Safari gesture pinch over selection bar zooms the canvas.
    pinch.mockClear();
    const gs = doc.dispatch('gesturestart', { target: barBtn, scale: 1, clientX: 210, clientY: 220 });
    const gc = doc.dispatch('gesturechange', { target: barBtn, scale: 1.5, clientX: 210, clientY: 220 });
    doc.dispatch('gestureend', { target: barBtn, scale: 1.5, clientX: 210, clientY: 220 });
    expect(gs.defaultPrevented).toBe(true);
    expect(gc.defaultPrevented).toBe(true);
    expect(pinch).toHaveBeenCalledWith(200, 200, 1.5, 0, 0);

    // 4. Normal wheel over an overflowing scrollable panel keeps scrolling itself (no preventDefault, no canvas wheel).
    wheel.mockClear();
    const wScroll = doc.dispatch('wheel', {
      target: listRow,
      clientX: 210,
      clientY: 220,
      deltaX: 0,
      deltaY: 40,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: false,
      metaKey: false,
    });
    expect(wScroll.defaultPrevented).toBe(false);
    expect(wheel).not.toHaveBeenCalled();

    // 5. Ctrl+wheel over a scrollable panel still zooms canvas (pinch never scrolls a list).
    pinch.mockClear();
    const wScrollPinch = doc.dispatch('wheel', {
      target: listRow,
      clientX: 210,
      clientY: 220,
      deltaX: 0,
      deltaY: -30,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: true,
      metaKey: false,
    });
    expect(wScrollPinch.defaultPrevented).toBe(true);
    expect(pinch).toHaveBeenCalledTimes(1);

    // 6. Modal dialog blocks both wheel and pinch from reaching canvas, while lockPageZoom still blocks page zoom on ctrl+wheel.
    wheel.mockClear();
    pinch.mockClear();
    const wModal = doc.dispatch('wheel', {
      target: modalBody,
      clientX: 210,
      clientY: 220,
      deltaX: 10,
      deltaY: 20,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: false,
      metaKey: false,
    });
    expect(wModal.defaultPrevented).toBe(false);
    expect(wheel).not.toHaveBeenCalled();
    const wModalPinch = doc.dispatch('wheel', {
      target: modalBody,
      clientX: 210,
      clientY: 220,
      deltaX: 0,
      deltaY: -30,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: true,
      metaKey: false,
    });
    expect(wModalPinch.defaultPrevented).toBe(true);
    expect(pinch).not.toHaveBeenCalled();

    // 7. Wheel over an unrelated element outside the viewer or outside surface bounds is ignored.
    const wOutside = doc.dispatch('wheel', {
      target: outside,
      clientX: 210,
      clientY: 220,
      deltaX: 20,
      deltaY: 20,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: false,
      metaKey: false,
    });
    expect(wOutside.defaultPrevented).toBe(false);
    expect(wheel).not.toHaveBeenCalled();

    const wOutOfBounds = doc.dispatch('wheel', {
      target: barBtn,
      clientX: 950,
      clientY: 220,
      deltaX: 20,
      deltaY: 20,
      deltaMode: 0,
      shiftKey: false,
      altKey: false,
      ctrlKey: false,
      metaKey: false,
    });
    expect(wOutOfBounds.defaultPrevented).toBe(false);
    expect(wheel).not.toHaveBeenCalled();

    // Direct helper sanity check.
    expect(shouldBlockCanvasWheel(barBtn as unknown as EventTarget, surface as unknown as HTMLElement)).toBe(false);
    expect(shouldBlockCanvasWheel(listRow as unknown as EventTarget, surface as unknown as HTMLElement)).toBe(true);
    expect(shouldBlockCanvasWheel(modalBody as unknown as EventTarget, surface as unknown as HTMLElement)).toBe(true);

    handle.destroy();
  });
});

describe('attachKeyboard', () => {
  it('calls preventDefault ONLY when app.key returns true', () => {
    const target = new FakeTarget();
    const key = vi.fn((k: string) => k === 'f');
    const onInput = vi.fn();

    const handle = attachKeyboard({ key }, { target: target as unknown as EventTarget, onInput });

    const handledEv = target.dispatch('keydown', {
      key: 'f',
      code: 'KeyF',
      shiftKey: false,
      altKey: false,
      ctrlKey: false,
      metaKey: false,
      isComposing: false,
    });
    expect(handledEv.defaultPrevented).toBe(true);
    expect(onInput).toHaveBeenCalledTimes(1);

    const unhandledEv = target.dispatch('keydown', {
      key: 'x',
      code: 'KeyX',
      shiftKey: false,
      altKey: false,
      ctrlKey: false,
      metaKey: true,
      isComposing: false,
    });
    expect(unhandledEv.defaultPrevented).toBe(false);
    expect(onInput).toHaveBeenCalledTimes(1);
    expect(key).toHaveBeenCalledWith('x', 'KeyX', MOD_CMD, true);

    handle.destroy();
  });

  it('never forwards browser chords (reload, close/new tab, quit, address bar) so they reach the browser', () => {
    const target = new FakeTarget();
    const key = vi.fn(() => true);
    const handle = attachKeyboard({ key }, { target: target as unknown as EventTarget });
    const base = { shiftKey: false, altKey: false, isComposing: false };
    for (const [k, meta, ctrl] of [['r', true, false], ['R', false, true], ['w', true, false], ['t', false, true], ['l', true, false], ['q', true, false]] as const) {
      const ev = target.dispatch('keydown', { key: k, code: `Key${k.toUpperCase()}`, metaKey: meta, ctrlKey: ctrl, ...base });
      expect(ev.defaultPrevented).toBe(false);
    }
    expect(key).not.toHaveBeenCalled();
    // Plain letters and PureRef chords (Space, Cmd+Space, Cmd+Y, Cmd+K, Cmd+O, Arrows, g/p, Alt+1, Shift+Cmd++) reach the core.
    target.dispatch('keydown', { key: 'r', code: 'KeyR', metaKey: false, ctrlKey: false, ...base });
    target.dispatch('keydown', { key: 'c', code: 'KeyC', metaKey: true, ctrlKey: false, ...base });
    target.dispatch('keydown', { key: 'n', code: 'KeyN', metaKey: true, ctrlKey: false, ...base }); // text at pointer
    target.dispatch('keydown', { key: '0', code: 'Digit0', metaKey: true, ctrlKey: false, ...base }); // reset zoom
    target.dispatch('keydown', { key: ' ', code: 'Space', metaKey: false, ctrlKey: false, ...base }); // focus image
    target.dispatch('keydown', { key: ' ', code: 'Space', metaKey: true, ctrlKey: false, ...base }); // focus canvas
    target.dispatch('keydown', { key: 'y', code: 'KeyY', metaKey: true, ctrlKey: false, ...base }); // overlay selection
    target.dispatch('keydown', { key: 'k', code: 'KeyK', metaKey: true, ctrlKey: false, ...base }); // new board
    target.dispatch('keydown', { key: 'o', code: 'KeyO', metaKey: true, ctrlKey: false, ...base }); // optimize canvas
    target.dispatch('keydown', { key: 'g', code: 'KeyG', metaKey: false, ctrlKey: false, ...base }); // toggle grid
    target.dispatch('keydown', { key: 'p', code: 'KeyP', metaKey: false, ctrlKey: false, ...base }); // parent items
    target.dispatch('keydown', { key: '1', code: 'Digit1', metaKey: false, ctrlKey: false, shiftKey: false, altKey: true, isComposing: false }); // theme preset
    target.dispatch('keydown', { key: '+', code: 'Equal', metaKey: true, ctrlKey: false, shiftKey: true, altKey: false, isComposing: false }); // app opacity +
    expect(key).toHaveBeenCalledTimes(13);
    handle.destroy();
  });

  it('forwards a key release even from an editable target so a held Space or V/Z letter never sticks', () => {
    const target = new FakeTarget();
    const key = vi.fn(() => false);
    const handle = attachKeyboard({ key }, { target: target as unknown as EventTarget, shouldIgnoreTarget: () => true });
    const init = { key: 'v', code: 'KeyV', shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, isComposing: false };
    target.dispatch('keydown', init);
    expect(key).not.toHaveBeenCalled();
    target.dispatch('keyup', init);
    expect(key).toHaveBeenCalledWith('v', 'KeyV', 0, false);
    handle.destroy();
  });

  it('ignores every key whose target is inside a panel (S4: arrows on a swatch never nudge the item)', () => {
    class FakeElementBase {
      readonly tagName = 'BUTTON';
      constructor(readonly inPanel: boolean) {}
      closest(sel: string) {
        return this.inPanel && sel.includes('data-panel') ? {} : null;
      }
    }
    vi.stubGlobal('Element', FakeElementBase);
    try {
      const target = new FakeTarget();
      const key = vi.fn(() => true);
      const handle = attachKeyboard({ key }, { target: target as unknown as EventTarget });
      const mods = { shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, isComposing: false };
      const swatch = new FakeElementBase(true);
      const ev = target.dispatch('keydown', { key: 'ArrowRight', code: 'ArrowRight', target: swatch, ...mods });
      expect(key).not.toHaveBeenCalled();
      expect(ev.defaultPrevented).toBe(false);
      target.dispatch('keydown', { key: 'ArrowRight', code: 'ArrowRight', target: new FakeElementBase(false), ...mods });
      expect(key).toHaveBeenCalledTimes(1);
      handle.destroy();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe('attachViewport', () => {
  it('reports initial viewport and updates on resize, orientationchange, and visualViewport changes', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const doc = new FakeDocument();
    const setViewport = vi.fn();
    const onViewportChange = vi.fn();

    const handle = attachViewport(
      surface as unknown as HTMLElement,
      { setViewport },
      {
        win: win as unknown as Window,
        doc: doc as unknown as Document,
        onViewportChange,
      },
    );

    expect(setViewport).toHaveBeenCalledWith(800, 600, 2);
    expect(doc.body.style.overscrollBehavior).toBe('none');
    expect(doc.documentElement.style.overflow).toBe('hidden');

    // No duplicate call if nothing changed.
    win.dispatch('resize');
    expect(setViewport).toHaveBeenCalledTimes(1);

    // Orientation / visualViewport resize changes dimensions.
    surface.setRect({ left: 0, top: 0, width: 600, height: 800 });
    win.dispatch('orientationchange');
    expect(setViewport).toHaveBeenLastCalledWith(600, 800, 2);

    surface.setRect({ left: 0, top: 0, width: 390, height: 844 });
    win.devicePixelRatio = 3;
    win.visualViewport.dispatch('resize');
    expect(setViewport).toHaveBeenLastCalledWith(390, 844, 3);
    expect(onViewportChange).toHaveBeenCalledTimes(3);

    handle.destroy();
    expect(doc.body.style.overscrollBehavior).toBe('');
  });

  it('forwards visualViewport sub-rect when a soft keyboard shrinks or shifts it and restores full viewport', () => {
    const surface = new FakeElement();
    surface.setRect({ left: 0, top: 0, width: 390, height: 844 });
    const win = new FakeWindow();
    win.innerWidth = 390;
    win.innerHeight = 844;
    win.devicePixelRatio = 3;
    Object.assign(win.visualViewport, { width: 390, height: 844, offsetLeft: 0, offsetTop: 0 });
    const doc = new FakeDocument();
    const setViewport = vi.fn();
    const onViewportChange = vi.fn();

    const handle = attachViewport(
      surface as unknown as HTMLElement,
      { setViewport },
      {
        win: win as unknown as Window,
        doc: doc as unknown as Document,
        onViewportChange,
      },
    );

    expect(setViewport).toHaveBeenCalledWith(390, 844, 3);

    // Keyboard opens: layout surface stays 390x844, visualViewport shrinks to 360px tall.
    Object.assign(win.visualViewport, { height: 360, offsetTop: 0 });
    win.visualViewport.dispatch('resize');
    expect(setViewport).toHaveBeenLastCalledWith(390, 844, 3, 0, 0, 390, 360);

    // iOS shifts visualViewport down by 40px.
    Object.assign(win.visualViewport, { height: 360, offsetTop: 40 });
    win.visualViewport.dispatch('scroll');
    expect(setViewport).toHaveBeenLastCalledWith(390, 844, 3, 0, 40, 390, 360);

    // Keyboard closes: back to full 3-arg viewport.
    Object.assign(win.visualViewport, { height: 844, offsetTop: 0 });
    win.visualViewport.dispatch('resize');
    expect(setViewport).toHaveBeenLastCalledWith(390, 844, 3);
    expect(onViewportChange).toHaveBeenCalledTimes(4);

    handle.destroy();
  });
});

describe('createFrameLoop (B7 contract)', () => {
  it('sends local edits on the frame after a change, and the rest after the wait the core asks for', () => {
    vi.useFakeTimers();
    try {
      const win = new FakeWindow();
      const doc = new FakeDocument();
      let nowMs = 1000;
      const waits = [0, 30, 0];
      const app: Pick<App, 'tick' | 'takeFrames' | 'takeEffects' | 'panels' | 'sendNow'> = {
        tick: vi.fn(),
        takeFrames: vi.fn(() => []),
        takeEffects: vi.fn(() => []),
        panels: vi.fn(() => []),
        sendNow: vi.fn(() => waits.shift() ?? 0),
      };
      const loop = createFrameLoop(app, {
        win: win as unknown as Window,
        doc: doc as unknown as Document,
        now: () => nowMs,
      });

      loop.wake();
      win.flushRaf();
      expect(app.sendNow).toHaveBeenCalledTimes(1);
      expect(app.sendNow).toHaveBeenLastCalledWith(1000);
      expect(app.tick).not.toHaveBeenCalled();

      // Too soon after the last send: the core asks to wait 30 ms; one timer sends then.
      nowMs = 1020;
      loop.wake();
      win.flushRaf();
      expect(app.sendNow).toHaveBeenCalledTimes(2);
      nowMs = 1050;
      vi.advanceTimersByTime(30);
      expect(app.sendNow).toHaveBeenCalledTimes(3);
      expect(app.sendNow).toHaveBeenLastCalledWith(1050);

      loop.destroy();
    } finally {
      vi.useRealTimers();
    }
  });

  it('pulls frames only on wake, sleeps otherwise, and ticks at 1 Hz only while visible', () => {
    vi.useFakeTimers();
    try {
      const win = new FakeWindow();
      const doc = new FakeDocument();
      const onFrames = vi.fn();
      const onConnectionCheck = vi.fn();
      let nowMs = 5000;

      const app: Pick<App, 'tick' | 'takeFrames' | 'takeEffects' | 'panels'> = {
        tick: vi.fn(),
        takeFrames: vi.fn(() => [new Uint8Array([1, 2, 3])]),
        takeEffects: vi.fn(() => []),
        panels: vi.fn(() => ['topBar']),
      };

      const loop = createFrameLoop(app, {
        win: win as unknown as Window,
        doc: doc as unknown as Document,
        now: () => nowMs,
        tickIntervalMs: 1000,
        onFrames,
        onConnectionCheck,
      });

      // Idle for 1 second: 0 frame pulls, 1 tick.
      nowMs = 6000;
      vi.advanceTimersByTime(1000);
      expect(win.pendingRafCount()).toBe(0);
      expect(app.takeFrames).not.toHaveBeenCalled();
      expect(app.tick).toHaveBeenCalledTimes(1);
      expect(app.tick).toHaveBeenCalledWith(6000);

      // Multiple wake() calls coalesce into 1 rAF and NEVER call tick().
      loop.wake();
      loop.wake();
      loop.wake();
      expect(win.pendingRafCount()).toBe(1);
      win.flushRaf();
      expect(app.takeFrames).toHaveBeenCalledTimes(1);
      expect(onFrames).toHaveBeenCalledTimes(1);
      expect(app.tick).toHaveBeenCalledTimes(1); // still 1, never called in rAF!
      expect(win.pendingRafCount()).toBe(0); // sleeps again!

      // Hidden tab: 0 ticks over 3 seconds.
      doc.visibilityState = 'hidden';
      doc.dispatch('visibilitychange');
      vi.advanceTimersByTime(3000);
      expect(app.tick).toHaveBeenCalledTimes(1);

      // Visible again: immediately ticks and checks connection.
      nowMs = 9500;
      doc.visibilityState = 'visible';
      doc.dispatch('visibilitychange');
      expect(app.tick).toHaveBeenCalledTimes(2);
      expect(app.tick).toHaveBeenLastCalledWith(9500);
      expect(onConnectionCheck).toHaveBeenCalledWith('visibilitychange');

      // pageshow also triggers connection check + tick.
      nowMs = 9800;
      win.dispatch('pageshow');
      expect(app.tick).toHaveBeenCalledTimes(3);
      expect(onConnectionCheck).toHaveBeenLastCalledWith('pageshow');

      loop.destroy();
      vi.advanceTimersByTime(5000);
      expect(app.tick).toHaveBeenCalledTimes(3);
    } finally {
      vi.useRealTimers();
    }
  });

  it('tells others when the page is hidden and when it shows again', () => {
    const doc = new FakeDocument();
    const calls: string[] = [];
    const app = {
      tick: vi.fn(), takeFrames: vi.fn(() => []), takeEffects: vi.fn(() => [] as ShellEffect[]), panels: vi.fn(() => []),
      flush: () => calls.push('flush'), setAway: (away: boolean) => calls.push(away ? 'away' : 'here'),
    };
    const loop = createFrameLoop(app, { win: new FakeWindow() as unknown as Window, doc: doc as unknown as Document });
    loop.start();
    doc.visibilityState = 'hidden';
    doc.dispatch('visibilitychange');
    expect(calls).toEqual(['flush', 'away']);
    doc.visibilityState = 'visible';
    doc.dispatch('visibilitychange');
    expect(calls).toEqual(['flush', 'away', 'here']);
    loop.destroy();
    // Opened in a background tab.
    calls.length = 0;
    doc.visibilityState = 'hidden';
    const hidden = createFrameLoop(app, { win: new FakeWindow() as unknown as Window, doc: doc as unknown as Document });
    hidden.start();
    expect(calls).toEqual(['away']);
    hidden.destroy();
  });

  it('pulls overlay in the same animation frame as frames and calls flush once on hide/pagehide', () => {
    vi.useFakeTimers();
    try {
      const win = new FakeWindow();
      const doc = new FakeDocument();
      const order: string[] = [];
      const flushReasons: Array<'visibilitychange' | 'pagehide'> = [];
      const flush = vi.fn(() => order.push('app.flush'));
      const overlay = vi.fn(() => '{"parts":[],"cursor":"default"}');

      const app = {
        tick: vi.fn(),
        takeFrames: vi.fn(() => [new Uint8Array([9])]),
        takeEffects: vi.fn(() => [] as ShellEffect[]),
        panels: vi.fn(() => ['dock']),
        overlay,
        flush,
      };

      const loop = createFrameLoop(app, {
        win: win as unknown as Window,
        doc: doc as unknown as Document,
        onFrames: () => order.push('frames'),
        onOverlay: (json) => order.push(`overlay:${json}`),
        onPanels: () => order.push('panels'),
        onFlush: (reason) => {
          flushReasons.push(reason);
          order.push(`onFlush:${reason}`);
        },
      });

      // Idle: 0 overlay pulls.
      vi.advanceTimersByTime(1000);
      expect(overlay).not.toHaveBeenCalled();

      // Woken: frames, overlay, and panels all pull in the same rAF callback.
      loop.wake();
      win.flushRaf();
      expect(order).toEqual(['frames', 'overlay:{"parts":[],"cursor":"default"}', 'panels']);
      expect(overlay).toHaveBeenCalledTimes(1);

      // Hide via visibilitychange -> flush runs once, followed by onFlush.
      order.length = 0;
      doc.visibilityState = 'hidden';
      doc.dispatch('visibilitychange');
      expect(flush).toHaveBeenCalledTimes(1);
      expect(order).toEqual(['app.flush', 'onFlush:visibilitychange']);

      // pagehide right after visibilitychange(hidden) does NOT double-flush.
      win.dispatch('pagehide');
      expect(flush).toHaveBeenCalledTimes(1);

      // Becoming visible again resets the guard so a subsequent pagehide flushes once.
      doc.visibilityState = 'visible';
      doc.dispatch('visibilitychange');
      win.dispatch('pagehide');
      expect(flush).toHaveBeenCalledTimes(2);
      expect(flushReasons).toEqual(['visibilitychange', 'pagehide']);

      // pageshow resets the guard too.
      win.dispatch('pageshow');
      win.dispatch('pagehide');
      expect(flush).toHaveBeenCalledTimes(3);

      loop.destroy();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('E12 editing input additions', () => {
  it('emits one touch hold after 500 ms within 8 px and none if moved 10 px or lifted early', () => {
    vi.useFakeTimers();
    try {
      const surface = new FakeElement();
      const win = new FakeWindow();
      const pointer = vi.fn();
      const onInput = vi.fn();

      const handle = attachPointer(
        surface as unknown as HTMLElement,
        { pointer, pinch: vi.fn() },
        { win: win as unknown as Window, onInput },
      );

      // 1. Still finger (with 5 px jitter <= 8 px) -> one hold at 500 ms.
      surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 1, clientX: 210, clientY: 220 }));
      surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 1, clientX: 213, clientY: 224 }));
      vi.advanceTimersByTime(499);
      expect(pointer.mock.calls.some((c) => c[0] === 'hold')).toBe(false);
      vi.advanceTimersByTime(1);
      expect(pointer.mock.calls.filter((c) => c[0] === 'hold')).toEqual([
        ['hold', 1, 203, 204, 0, 0, 'touch', 0, 0.5],
      ]);
      // Staying longer never fires a second hold.
      vi.advanceTimersByTime(1000);
      expect(pointer.mock.calls.filter((c) => c[0] === 'hold')).toHaveLength(1);
      surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 1, clientX: 213, clientY: 224 }));
      expect(pointer.mock.calls[pointer.mock.calls.length - 1][0]).toBe('up');

      // 2. Finger moves 10 px (> 8 px) before 500 ms -> no hold.
      pointer.mockClear();
      surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 2, clientX: 310, clientY: 320 }));
      vi.advanceTimersByTime(200);
      surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 2, clientX: 320, clientY: 320 }));
      vi.advanceTimersByTime(500);
      expect(pointer.mock.calls.some((c) => c[0] === 'hold')).toBe(false);
      surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 2, clientX: 320, clientY: 320 }));

      // 3. Finger lifted before 500 ms -> no hold.
      pointer.mockClear();
      surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 3, clientX: 410, clientY: 420 }));
      vi.advanceTimersByTime(300);
      surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 3, clientX: 410, clientY: 420 }));
      vi.advanceTimersByTime(400);
      expect(pointer.mock.calls.some((c) => c[0] === 'hold')).toBe(false);

      // 4. Second finger landing cancels pending hold and sends cancel, no up.
      pointer.mockClear();
      surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 4, clientX: 210, clientY: 220 }));
      vi.advanceTimersByTime(250);
      surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 5, clientX: 310, clientY: 220 }));
      vi.advanceTimersByTime(500);
      expect(pointer.mock.calls.map((c) => c[0])).toEqual(['down', 'cancel']);

      handle.destroy();
    } finally {
      vi.useRealTimers();
    }
  });

  it('emits cancel on pointercancel, lostpointercapture, second finger during drag, and window blur', () => {
    const surface = new FakeElement();
    surface.emitLostCaptureOnRelease = true;
    const win = new FakeWindow();
    const pointer = vi.fn();
    const pinch = vi.fn();

    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch },
      { win: win as unknown as Window },
    );

    // Normal drag ending in pointerup must NOT emit cancel even when releasePointerCapture fires lostpointercapture.
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', clientX: 110, clientY: 120 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', clientX: 150, clientY: 160 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', clientX: 150, clientY: 160 }));
    expect(pointer.mock.calls.map((c) => c[0])).toEqual(['down', 'move', 'up']);

    // Unexpected lostpointercapture during mouse drag -> cancel at last known position.
    pointer.mockClear();
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 2, pointerType: 'mouse', clientX: 110, clientY: 120 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 2, pointerType: 'mouse', clientX: 170, clientY: 180 }));
    surface.dispatch('lostpointercapture', { pointerId: 2, pointerType: '' });
    expect(pointer.mock.calls).toEqual([
      ['down', 2, 100, 100, 0, 0, 'mouse', 1, 0.5],
      ['move', 2, 160, 160, 0, 0, 'mouse', 0, 0.5],
      ['cancel', 2, 160, 160, 0, 0, 'mouse', 0, 0.5],
    ]);

    // Unexpected lostpointercapture during touch drag -> cancel with device 'touch' even when pointerType is empty.
    pointer.mockClear();
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 3, pointerType: 'touch', clientX: 210, clientY: 220 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 3, pointerType: 'touch', clientX: 240, clientY: 250 }));
    surface.dispatch('lostpointercapture', { pointerId: 3, pointerType: '' });
    expect(pointer.mock.calls).toEqual([
      ['down', 3, 200, 200, 0, 0, 'touch', 1, 0.5],
      ['move', 3, 230, 230, 0, 0, 'touch', 0, 0.5],
      ['cancel', 3, 230, 230, 0, 0, 'touch', 0, 0.5],
    ]);

    // pointercancel during drag -> cancel.
    pointer.mockClear();
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 4, pointerType: 'touch', clientX: 210, clientY: 220 }));
    surface.dispatch('pointercancel', makePointerEvent(surface, { pointerId: 4, pointerType: 'touch', clientX: 215, clientY: 225 }));
    expect(pointer.mock.calls.map((c) => c[0])).toEqual(['down', 'cancel']);

    // Window blur during drag -> cancel.
    pointer.mockClear();
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 5, pointerType: 'mouse', clientX: 110, clientY: 120 }));
    win.dispatch('blur');
    expect(pointer.mock.calls.map((c) => c[0])).toEqual(['down', 'cancel']);

    // Window blur with nothing pressed still cancels so a held Space or letter cannot stick.
    pointer.mockClear();
    win.dispatch('blur');
    expect(pointer.mock.calls.map((c) => c[0])).toEqual(['cancel']);

    // Second finger landing during a one-finger drag -> cancel, then pinch calls, and no up.
    pointer.mockClear();
    pinch.mockClear();
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 6, pointerType: 'touch', clientX: 210, clientY: 220 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 6, pointerType: 'touch', clientX: 250, clientY: 220 }));
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 7, pointerType: 'touch', clientX: 350, clientY: 220 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 7, pointerType: 'touch', clientX: 400, clientY: 220 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 7, pointerType: 'touch', clientX: 400, clientY: 220 }));
    surface.dispatch('pointerup', makePointerEvent(surface, { pointerId: 6, pointerType: 'touch', clientX: 250, clientY: 220 }));
    expect(pointer.mock.calls.map((c) => c[0])).toEqual(['down', 'move', 'cancel']);
    expect(pinch).toHaveBeenCalledTimes(1);

    handle.destroy();
  });

  it('coalesces mouse and pen hover moves to one per animation frame and cancels stale hover on pointerdown', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const pointer = vi.fn();

    const handle = attachPointer(
      surface as unknown as HTMLElement,
      { pointer, pinch: vi.fn() },
      { win: win as unknown as Window },
    );

    // Three mouse hover moves in one frame -> coalesced into one rAF call with latest coords.
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', button: -1, buttons: 0, clientX: 110, clientY: 120 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', button: -1, buttons: 0, clientX: 140, clientY: 150 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', button: -1, buttons: 0, clientX: 190, clientY: 210 }));
    expect(pointer).not.toHaveBeenCalled();
    expect(win.pendingRafCount()).toBe(1);

    win.flushRaf();
    expect(pointer.mock.calls).toEqual([['move', 1, 180, 190, 0, 0, 'mouse', 0, 0.5]]);
    expect(win.pendingRafCount()).toBe(0);

    // Pen hover moves also coalesce to one per frame.
    pointer.mockClear();
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 2, pointerType: 'pen', button: -1, buttons: 0, clientX: 210, clientY: 220 }));
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 2, pointerType: 'pen', button: -1, buttons: 0, clientX: 260, clientY: 270 }));
    win.flushRaf();
    expect(pointer.mock.calls).toEqual([['move', 2, 250, 250, 0, 0, 'pen', 0, 0.5]]);

    // Queued hover is cancelled if pointerdown happens before rAF fires.
    pointer.mockClear();
    surface.dispatch('pointermove', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', button: -1, buttons: 0, clientX: 310, clientY: 320 }));
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', button: 0, buttons: 1, clientX: 315, clientY: 325 }));
    win.flushRaf();
    expect(pointer.mock.calls).toEqual([['down', 1, 305, 305, 0, 0, 'mouse', 1, 0.5]]);

    handle.destroy();
  });

  it('follows the reduced-motion and hover-capability preferences and stops listening on destroy', () => {
    const motionMq = new FakeTarget() as FakeTarget & { matches: boolean; media: string };
    motionMq.matches = true;
    motionMq.media = '(prefers-reduced-motion: reduce)';
    const hoverMq = new FakeTarget() as FakeTarget & { matches: boolean; media: string };
    hoverMq.matches = false;
    hoverMq.media = '(any-hover: hover)';
    vi.stubGlobal('matchMedia', vi.fn((q: string) => (q.includes('any-hover') ? hoverMq : motionMq)));
    try {
      const win = new FakeWindow();
      const setReducedMotion = vi.fn();
      const setHoverCapable = vi.fn();
      const mock = { ...createMockApp(), setReducedMotion, setHoverCapable };
      const controller = attachInput(new FakeElement() as unknown as HTMLElement, mock, {
        win: win as unknown as Window,
        doc: new FakeDocument() as unknown as Document,
      });
      expect(setReducedMotion).toHaveBeenLastCalledWith(true);
      expect(setHoverCapable).toHaveBeenLastCalledWith(false);
      win.flushRaf();
      motionMq.dispatch('change', { matches: false });
      hoverMq.dispatch('change', { matches: true });
      expect(setReducedMotion).toHaveBeenLastCalledWith(false);
      expect(setHoverCapable).toHaveBeenLastCalledWith(true);
      expect(win.pendingRafCount()).toBeGreaterThan(0);
      controller.destroy();
      motionMq.dispatch('change', { matches: true });
      hoverMq.dispatch('change', { matches: false });
      expect(setReducedMotion).toHaveBeenCalledTimes(2);
      expect(setHoverCapable).toHaveBeenCalledTimes(2);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('calls afterInput synchronously before handler returns for pointer, key, ui, and uiKey', () => {
    const surface = new FakeElement();
    const win = new FakeWindow();
    const doc = new FakeDocument();
    const mock = createMockApp();
    let inSameTask = false;
    const seen: Array<{ inSameTask: boolean; effects: ShellEffect[] }> = [];
    const onEffects = vi.fn();

    const controller = attachInput(surface as unknown as HTMLElement, mock, {
      win: win as unknown as Window,
      doc: doc as unknown as Document,
      afterInput(effects) {
        seen.push({ inSameTask, effects });
        // Test deferring one non-urgent effect to rAF onEffects.
        return effects.filter((e) => e.kind === 'title');
      },
      onEffects,
    });

    // 1. pointer -> synchronous afterInput before dispatch returns.
    mock.pushEffects([
      { kind: 'beginEdit', id: 'n1', text: 'hi', selStart: 2, selEnd: 2 },
      { kind: 'title', text: 'Board' },
    ]);
    inSameTask = true;
    surface.dispatch('pointerdown', makePointerEvent(surface, { pointerId: 1, pointerType: 'mouse', clientX: 110, clientY: 120 }));
    inSameTask = false;
    expect(seen).toHaveLength(1);
    expect(seen[0].inSameTask).toBe(true);
    expect(seen[0].effects.map((e) => e.kind)).toEqual(['beginEdit', 'title']);
    expect(onEffects).not.toHaveBeenCalled();
    win.flushRaf();
    expect(onEffects).toHaveBeenCalledWith([{ kind: 'title', text: 'Board' }]);

    // 2. key -> synchronous afterInput.
    mock.pushEffects([{ kind: 'readClipboard' }]);
    inSameTask = true;
    win.dispatch('keydown', { key: 'v', code: 'KeyV', shiftKey: false, altKey: false, ctrlKey: true, metaKey: false, isComposing: false });
    inSameTask = false;
    expect(seen).toHaveLength(2);
    expect(seen[1]).toEqual({ inSameTask: true, effects: [{ kind: 'readClipboard' }] });

    // 3. ui -> synchronous afterInput.
    mock.pushEffects([{ kind: 'pickFile', purpose: 'drop', extensions: ['png'], multiple: true }]);
    inSameTask = true;
    controller.ui('dock', 'addImage', true);
    inSameTask = false;
    expect(seen).toHaveLength(3);
    expect(seen[2].inSameTask).toBe(true);
    expect(seen[2].effects[0].kind).toBe('pickFile');

    // 4. uiKey -> synchronous afterInput.
    mock.pushEffects([{ kind: 'focusUi', id: 'search' }]);
    inSameTask = true;
    controller.uiKey('properties', 'x', 'Enter', 'Enter', 0, '');
    inSameTask = false;
    expect(seen).toHaveLength(4);
    expect(seen[3]).toEqual({ inSameTask: true, effects: [{ kind: 'focusUi', id: 'search' }] });

    controller.destroy();
  });

  it('ignores keyboard events when a DOM field or the text sink has focus', () => {
    const target = new FakeTarget();
    const doc = new FakeDocument();
    const key = vi.fn(() => true);

    const handle = attachKeyboard(
      { key },
      { target: target as unknown as EventTarget, doc: doc as unknown as Document },
    );

    // Focused <textarea> (text sink) blocks window keydown even if target is window/body.
    doc.activeElement = { tagName: 'TEXTAREA' };
    target.dispatch('keydown', { key: 'Delete', code: 'Delete', shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, isComposing: false });
    expect(key).not.toHaveBeenCalled();

    // Focused custom [data-miref-text-sink] element blocks keydown.
    doc.activeElement = {
      tagName: 'DIV',
      closest: (sel: string) => (sel.includes('data-miref-text-sink') ? {} : null),
    };
    target.dispatch('keydown', { key: 'Backspace', code: 'Backspace', shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, isComposing: false });
    expect(key).not.toHaveBeenCalled();

    // Focused <input> blocks keydown.
    doc.activeElement = { tagName: 'INPUT' };
    target.dispatch('keydown', { key: 'z', code: 'KeyZ', shiftKey: false, altKey: false, ctrlKey: true, metaKey: false, isComposing: false });
    expect(key).not.toHaveBeenCalled();

    // keyCode 229 (IME composition) is ignored even when activeElement is body.
    doc.activeElement = { tagName: 'BODY' };
    target.dispatch('keydown', { key: 'Process', code: 'KeyA', keyCode: 229, shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, isComposing: false });
    expect(key).not.toHaveBeenCalled();

    // Normal canvas focus delivers keys.
    target.dispatch('keydown', { key: 'v', code: 'KeyV', shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, isComposing: false });
    expect(key).toHaveBeenCalledTimes(1);

    handle.destroy();
  });

  it('wakes input handler when keyup commits a held-letter gesture', () => {
    const target = new FakeTarget();
    const doc = new FakeDocument();
    const onInput = vi.fn();
    const key = vi.fn((_k: string, _c: string, _m: number, down: boolean) => !down);

    const handle = attachKeyboard(
      { key },
      { target: target as unknown as EventTarget, doc: doc as unknown as Document, onInput },
    );

    target.dispatch('keyup', { key: 's', code: 'KeyS', shiftKey: false, altKey: false, ctrlKey: false, metaKey: false });
    expect(key).toHaveBeenCalledWith('s', 'KeyS', 0, false);
    expect(onInput).toHaveBeenCalledTimes(1);

    handle.destroy();
  });
});
