import type { App } from '../api';
import {
  DEFAULT_PANEL_SELECTOR,
  buttonFromButtons,
  eventMods,
  isPanelTarget,
  pointerDevice,
  surfacePoint,
  type PointerDevice,
} from './mods';

const MIN_PINCH_DIST = 1;
/** `PointerEvent.button` of a stylus's eraser end; the wasm app turns it into an eraser stroke (`#163`). */
export const PEN_ERASER_BUTTON = 5;

/** Whether `e` is the eraser end of a pen (Chrome reports button 5, others set `buttons & 32`). */
export function isPenEraser(device: PointerDevice, e: Pick<PointerEvent, 'button' | 'buttons'>): boolean {
  return device === 'pen' && (e.button === PEN_ERASER_BUTTON || (e.buttons & 32) !== 0);
}
const DEFAULT_CLICK_INTERVAL_MS = 400;
const DEFAULT_HOLD_DELAY_MS = 500;
const MOUSE_CLICK_SLOP_PX = 8;
/** Finger travel that makes a touch a drag (no longer a tap or hold). */
const TOUCH_DRAG_SLOP_PX = 8;
/** Max distance between the two taps of a double tap. */
const TOUCH_CLICK_SLOP_PX = 24;

export interface PointerOptions {
  /** Called synchronously after forwarding an event to `app` so effects drain and the frame loop wakes. */
  onInput?: () => void;
  /** CSS selector for DOM panel overlays whose events must never reach the canvas. */
  panelSelector?: string;
  /** Optional custom predicate returning true if a target belongs to a DOM panel. */
  isPanelTarget?: (target: EventTarget | null) => boolean;
  /** Clock in ms for multi-click / double-tap detection (defaults to `performance.now`). */
  now?: () => number;
  /** Max interval in ms between successive presses to increment click count. */
  clickIntervalMs?: number;
  /** Duration in ms a touch must stay within 8 px to emit `'hold'` (defaults to 500 ms). */
  holdDelayMs?: number;
  /** Window target for blur cleanup, timers, and rAF hover throttling (defaults to `window`). */
  win?: Window;
}

export interface PointerHandle {
  /** True while a two-finger touch pinch is actively in progress. */
  isTouchPinching(): boolean;
  /** Cancel any active pointer/pinch interaction cleanly. */
  cancelAll(): void;
  /** Detach all listeners and restore element styles. */
  destroy(): void;
}

interface ActiveTouch {
  id: number;
  x: number;
  y: number;
}

interface SinglePointerState {
  id: number;
  button: number;
  device: PointerDevice;
  clicks: number;
  mods: number;
  downX: number;
  downY: number;
  lastX: number;
  lastY: number;
  movedBeyondSlop: boolean;
  holdFired: boolean;
  /** Last non-zero `PointerEvent.pressure` (0.5 when the device reports none), kept for pointerup. */
  pressure: number;
  /**
   * Touch: this may be the second tap of a double tap. Its `down` is held back until the finger lifts (then sent
   * with clicks = 2), moves (sent as a plain press), holds (sent as a plain press then hold), or a second finger
   * lands (nothing is sent: a pinch).
   */
  held?: boolean;
}

interface PendingHover {
  id: number;
  x: number;
  y: number;
  button: number;
  mods: number;
  device: PointerDevice;
  pressure: number;
}

interface PinchState {
  ids: [number, number];
  prevMidX: number;
  prevMidY: number;
  prevDist: number;
}

interface LastPress {
  x: number;
  y: number;
  time: number;
  button: number;
  device: PointerDevice;
  count: number;
}

/**
 * Attach Pointer Events to `surface` with `touch-action: none` and pointer capture.
 * - Single pointer → `app.pointer('down' | 'move' | 'up' | 'cancel' | 'hold', ...)` with click count.
 * - Touch staying within 8 px for 500 ms → one `app.pointer('hold', ...)`.
 * - Mouse/pen hover moves → coalesced to at most one `app.pointer('move', ...)` per animation frame.
 * - Two touch pointers → `app.pointer('cancel', ...)` on finger 1, then `app.pinch(midX, midY, scale, dx, dy)`.
 * - `pointercancel`, `lostpointercapture`, and window `blur` emit `app.pointer('cancel', ...)`.
 * - Third and subsequent simultaneous touch fingers are ignored.
 * - Events starting on a DOM panel never reach the canvas.
 */
export function attachPointer(
  surface: HTMLElement,
  app: Pick<App, 'pointer' | 'pinch'>,
  options: PointerOptions = {},
): PointerHandle {
  const win = options.win ?? window;
  const now = options.now ?? (() => performance.now());
  /** When the finger moved, not when the page got to it: a busy phone handles the taps of a double tap late. */
  const touchedAt = (e: Event) => (options.now || !(e.timeStamp > 0) ? now() : e.timeStamp);
  const panelSelector = options.panelSelector ?? DEFAULT_PANEL_SELECTOR;
  const clickIntervalMs = options.clickIntervalMs ?? DEFAULT_CLICK_INTERVAL_MS;
  const holdDelayMs = options.holdDelayMs ?? DEFAULT_HOLD_DELAY_MS;
  const notify = () => options.onInput?.();

  const scheduleTimeout = (fn: () => void, ms: number): ReturnType<typeof setTimeout> =>
    typeof win.setTimeout === 'function'
      ? (win.setTimeout(fn, ms) as unknown as ReturnType<typeof setTimeout>)
      : globalThis.setTimeout(fn, ms);

  const cancelScheduledTimeout = (id: ReturnType<typeof setTimeout>) => {
    if (typeof win.clearTimeout === 'function') {
      win.clearTimeout(id as unknown as number);
    } else {
      globalThis.clearTimeout(id);
    }
  };

  const prevTouchAction = surface.style.touchAction ?? '';
  surface.style.touchAction = 'none';

  const touches = new Map<number, ActiveTouch>();
  const ignoredTouches = new Set<number>();
  let single: SinglePointerState | null = null;
  let pinch: PinchState | null = null;
  let pinchCooldown = false;
  let lastPress: LastPress | null = null;
  /** Touch: the last clean tap (lifted without dragging, holding, or pinching); only that can start a double tap. */
  let lastTap: { x: number; y: number; time: number } | null = null;
  let holdTimer: ReturnType<typeof setTimeout> | null = null;
  let hoverRafId: number | null = null;
  let pendingHover: PendingHover | null = null;
  let destroyed = false;

  const isIgnoredPanel = (target: EventTarget | null) =>
    isPanelTarget(target, surface, panelSelector, options.isPanelTarget);

  const clearHoldTimer = () => {
    if (holdTimer !== null) {
      cancelScheduledTimeout(holdTimer);
      holdTimer = null;
    }
  };

  const armHoldTimer = (id: number) => {
    clearHoldTimer();
    holdTimer = scheduleTimeout(() => {
      holdTimer = null;
      if (destroyed || pinch !== null || !single || single.id !== id) return;
      if (single.movedBeyondSlop || single.holdFired) return;
      const s = single;
      s.holdFired = true;
      if (s.held) {
        s.held = false;
        app.pointer('down', s.id, s.downX, s.downY, 0, s.mods, 'touch', 1, s.pressure);
        notify();
        if (destroyed || single !== s) return;
      }
      app.pointer('hold', s.id, s.lastX, s.lastY, 0, s.mods, 'touch', 0, s.pressure);
      notify();
    }, holdDelayMs);
  };

  const cancelPendingHover = () => {
    if (hoverRafId !== null) {
      win.cancelAnimationFrame(hoverRafId);
      hoverRafId = null;
    }
    pendingHover = null;
  };

  const flushHover = () => {
    hoverRafId = null;
    if (destroyed || !pendingHover) return;
    const h = pendingHover;
    pendingHover = null;
    app.pointer('move', h.id, h.x, h.y, h.button, h.mods, h.device, 0, h.pressure);
    notify();
  };

  const queueHover = (hover: PendingHover) => {
    pendingHover = hover;
    if (hoverRafId === null) {
      hoverRafId = win.requestAnimationFrame(flushHover);
    }
  };

  const capture = (id: number) => {
    try {
      surface.setPointerCapture?.(id);
    } catch {
      // Synthetic PointerEvents in tests or detached nodes may not be capturable.
    }
  };

  const release = (id: number) => {
    try {
      if (surface.hasPointerCapture?.(id)) {
        surface.releasePointerCapture(id);
      }
    } catch {
      // Ignore already-released pointer captures.
    }
  };

  const onBackForward = (e: MouseEvent) => {
    // Mouse 4/5 are core bindings (pan, scale, ...): keep the browser from navigating back or forward.
    if ((e.button === 3 || e.button === 4) && !isIgnoredPanel(e.target)) e.preventDefault();
  };

  const clickSlopFor = (device: PointerDevice) =>
    device === 'touch' ? TOUCH_CLICK_SLOP_PX : MOUSE_CLICK_SLOP_PX;

  /**
   * DOM pressure for pen/trackpad, 0.5 (the core's mouse default) when the device reports none.
   * A lift reports pressure 0, so callers keep the last positive reading instead of resetting it.
   */
  const readPressure = (e: PointerEvent): number | null => {
    const pressure = e.pressure;
    return Number.isFinite(pressure) && pressure > 0 ? Math.min(1, Math.max(0, pressure)) : null;
  };

  const nextClicks = (
    x: number,
    y: number,
    button: number,
    device: PointerDevice,
    nativeDetail: number,
  ): number => {
    const t = now();
    const slop = clickSlopFor(device);
    let count = 1;
    if (
      lastPress &&
      lastPress.button === button &&
      lastPress.device === device &&
      t - lastPress.time <= clickIntervalMs &&
      Math.hypot(x - lastPress.x, y - lastPress.y) <= slop
    ) {
      count = lastPress.count + 1;
    } else if (nativeDetail > 1) {
      count = nativeDetail;
    }
    lastPress = { x, y, time: t, button, device, count };
    return count;
  };

  const onPointerDown = (e: PointerEvent) => {
    if (destroyed) return;
    if (isIgnoredPanel(e.target)) return;

    cancelPendingHover();

    const device = pointerDevice(e.pointerType);
    const [x, y] = surfacePoint(surface, e.clientX, e.clientY);
    const mods = eventMods(e);

    if (device === 'touch') {
      // Already pinching or waiting for all fingers to lift: ignore 3rd+ finger.
      if (pinch !== null || pinchCooldown) {
        ignoredTouches.add(e.pointerId);
        return;
      }

      if (touches.size === 0) {
        // 0 → 1 finger: start single touch pointer.
        touches.set(e.pointerId, { id: e.pointerId, x, y });
        capture(e.pointerId);
        const t = touchedAt(e);
        const second = !!lastTap && t - lastTap.time <= clickIntervalMs &&
          Math.hypot(x - lastTap.x, y - lastTap.y) <= TOUCH_CLICK_SLOP_PX;
        lastTap = null;
        single = {
          id: e.pointerId,
          button: 0,
          device: 'touch',
          clicks: 1,
          mods,
          downX: x,
          downY: y,
          lastX: x,
          lastY: y,
          movedBeyondSlop: false,
          holdFired: false,
          pressure: 0.5,
          held: second,
        };
        armHoldTimer(e.pointerId);
        if (!second) {
          app.pointer('down', e.pointerId, x, y, 0, mods, 'touch', 1, 0.5);
          notify();
        }
        return;
      }

      if (touches.size === 1) {
        // 1 → 2 fingers: cancel single pointer and enter two-finger pinch.
        clearHoldTimer();
        const first = touches.values().next().value!;
        touches.set(e.pointerId, { id: e.pointerId, x, y });
        capture(e.pointerId);
        lastPress = null;
        lastTap = null;

        if (single && single.id === first.id) {
          const prev = single;
          single = null;
          if (!prev.held) {
            app.pointer('cancel', first.id, first.x, first.y, 0, mods, 'touch', 0, 0.5);
          }
        }

        const midX = (first.x + x) / 2;
        const midY = (first.y + y) / 2;
        const dist = Math.hypot(x - first.x, y - first.y);
        pinch = {
          ids: [first.id, e.pointerId],
          prevMidX: midX,
          prevMidY: midY,
          prevDist: dist,
        };
        notify();
        return;
      }

      // Defensive fallback for >= 2 touches.
      ignoredTouches.add(e.pointerId);
      return;
    }

    // Mouse / Pen pointer down.
    // If another non-touch pointer was somehow still tracked, cancel it first.
    if (single && single.device !== 'touch' && single.id !== e.pointerId) {
      const prev = single;
      single = null;
      release(prev.id);
      app.pointer('cancel', prev.id, prev.lastX, prev.lastY, prev.button, mods, prev.device, 0, prev.pressure);
      notify();
    }

    // A stylus's eraser end reports button 5 (or `buttons & 32`); the core erases for it while the Draw tool is on.
    const button = isPenEraser(device, e) ? PEN_ERASER_BUTTON : e.button >= 0 ? e.button : 0;
    const clicks = nextClicks(x, y, button, device, e.detail);
    capture(e.pointerId);
    single = {
      id: e.pointerId,
      button,
      device,
      clicks,
      mods,
      downX: x,
      downY: y,
      lastX: x,
      lastY: y,
      movedBeyondSlop: false,
      holdFired: false,
      pressure: readPressure(e) ?? 0.5,
    };
    app.pointer('down', e.pointerId, x, y, button, mods, device, clicks, single.pressure);
    notify();
  };

  const onPointerMove = (e: PointerEvent) => {
    if (destroyed) return;
    const device = pointerDevice(e.pointerType);

    if (device === 'touch') {
      if (ignoredTouches.has(e.pointerId)) return;
      const existing = touches.get(e.pointerId);
      if (!existing) return;

      const [x, y] = surfacePoint(surface, e.clientX, e.clientY);
      existing.x = x;
      existing.y = y;

      if (pinch !== null) {
        const p0 = touches.get(pinch.ids[0]);
        const p1 = touches.get(pinch.ids[1]);
        if (!p0 || !p1) return;

        const midX = (p0.x + p1.x) / 2;
        const midY = (p0.y + p1.y) / 2;
        const dist = Math.hypot(p1.x - p0.x, p1.y - p0.y);
        const dx = midX - pinch.prevMidX;
        const dy = midY - pinch.prevMidY;

        let scale = 1;
        if (pinch.prevDist >= MIN_PINCH_DIST && dist >= MIN_PINCH_DIST) {
          scale = dist / pinch.prevDist;
        }
        if (dist >= MIN_PINCH_DIST) {
          pinch.prevDist = dist;
        }
        pinch.prevMidX = midX;
        pinch.prevMidY = midY;

        if (Number.isFinite(scale) && scale > 0 && (scale !== 1 || dx !== 0 || dy !== 0)) {
          app.pinch(midX, midY, scale, dx, dy);
          notify();
        }
        return;
      }

      if (pinchCooldown) return;

      if (single && single.id === e.pointerId) {
        const mods = eventMods(e);
        single.lastX = x;
        single.lastY = y;
        single.mods = mods;
        single.pressure = readPressure(e) ?? single.pressure;
        if (!single.movedBeyondSlop && Math.hypot(x - single.downX, y - single.downY) > TOUCH_DRAG_SLOP_PX) {
          single.movedBeyondSlop = true;
          clearHoldTimer();
        }
        if (single.held) {
          if (!single.movedBeyondSlop) return; // still a tap: nothing reaches the core yet
          single.held = false;
          app.pointer('down', e.pointerId, single.downX, single.downY, 0, mods, 'touch', 1, single.pressure);
          notify();
        }
        app.pointer('move', e.pointerId, x, y, 0, mods, 'touch', 0, single.pressure);
        notify();
      }
      return;
    }

    // Mouse / Pen move (either active drag or hover over canvas surface).
    const isActive = single !== null && single.id === e.pointerId;
    if (!isActive && isIgnoredPanel(e.target)) {
      cancelPendingHover();
      return;
    }

    const [x, y] = surfacePoint(surface, e.clientX, e.clientY);
    const mods = eventMods(e);
    if (isActive && single) {
      single.lastX = x;
      single.lastY = y;
      single.mods = mods;
      single.pressure = readPressure(e) ?? single.pressure;
      if (!single.movedBeyondSlop && Math.hypot(x - single.downX, y - single.downY) > MOUSE_CLICK_SLOP_PX) {
        single.movedBeyondSlop = true;
        lastPress = null;
      }
      app.pointer('move', e.pointerId, x, y, single.button, mods, single.device, 0, single.pressure);
      notify();
      return;
    }

    // Hover move (no button pressed on this surface): coalesce to at most one per animation frame.
    const button = e.button >= 0 ? e.button : buttonFromButtons(e.buttons);
    queueHover({ id: e.pointerId, x, y, button, mods, device, pressure: readPressure(e) ?? 0.5 });
  };

  const finishPointer = (e: PointerEvent, kind: 'up' | 'cancel') => {
    if (destroyed) return;
    const device =
      touches.has(e.pointerId) || ignoredTouches.has(e.pointerId)
        ? 'touch'
        : single && single.id === e.pointerId
          ? single.device
          : pointerDevice(e.pointerType);
    const fromLostCapture = e.type === 'lostpointercapture';

    if (device === 'touch') {
      if (ignoredTouches.delete(e.pointerId)) {
        if (!fromLostCapture) release(e.pointerId);
        return;
      }
      const had = touches.delete(e.pointerId);
      if (!had) {
        if (!fromLostCapture) release(e.pointerId);
        return;
      }

      if (pinch !== null) {
        if (pinch.ids[0] === e.pointerId || pinch.ids[1] === e.pointerId) {
          pinch = null;
          pinchCooldown = touches.size > 0;
        }
        if (touches.size === 0) {
          pinchCooldown = false;
          ignoredTouches.clear();
        }
        if (!fromLostCapture) release(e.pointerId);
        return;
      }

      if (pinchCooldown) {
        if (touches.size === 0) {
          pinchCooldown = false;
          ignoredTouches.clear();
        }
        if (!fromLostCapture) release(e.pointerId);
        return;
      }

      if (single && single.id === e.pointerId) {
        const s = single;
        single = null;
        clearHoldTimer();
        if (!fromLostCapture) release(e.pointerId);
        const [x, y] = fromLostCapture
          ? [s.lastX, s.lastY]
          : surfacePoint(surface, e.clientX, e.clientY);
        const mods = fromLostCapture ? s.mods : eventMods(e);
        if (s.held) {
          // The second tap of a double tap, lifted where it landed: one press with clicks = 2.
          if (kind === 'up') {
            app.pointer('down', e.pointerId, s.downX, s.downY, 0, mods, 'touch', 2, s.pressure);
            notify();
            app.pointer('up', e.pointerId, x, y, 0, mods, 'touch', 2, s.pressure);
            notify();
          }
          return;
        }
        if (kind === 'up' && !s.movedBeyondSlop && !s.holdFired) {
          lastTap = { x: s.downX, y: s.downY, time: touchedAt(e) };
        }
        app.pointer(kind, e.pointerId, x, y, 0, mods, 'touch', kind === 'up' ? s.clicks : 0, s.pressure);
        notify();
        return;
      }

      if (!fromLostCapture) release(e.pointerId);
      return;
    }

    // Mouse / Pen up or cancel.
    if (!single || single.id !== e.pointerId) {
      if (!fromLostCapture) release(e.pointerId);
      return;
    }

    const s = single;
    single = null;
    if (!fromLostCapture) release(e.pointerId);
    const [x, y] = fromLostCapture
      ? [s.lastX, s.lastY]
      : surfacePoint(surface, e.clientX, e.clientY);
    const button = fromLostCapture
      ? s.button
      : s.button === PEN_ERASER_BUTTON
        ? PEN_ERASER_BUTTON
        : e.button >= 0
          ? e.button
          : s.button;
    const clicks = kind === 'up' ? s.clicks : 0;
    const mods = fromLostCapture ? s.mods : eventMods(e);
    app.pointer(kind, e.pointerId, x, y, button, mods, s.device, clicks, s.pressure);
    notify();
  };

  const onPointerUp = (e: PointerEvent) => finishPointer(e, 'up');
  const onPointerCancel = (e: PointerEvent) => finishPointer(e, 'cancel');
  const onLostPointerCapture = (e: PointerEvent) => finishPointer(e, 'cancel');

  const onContextMenu = (e: MouseEvent) => {
    if (isIgnoredPanel(e.target)) return;
    e.preventDefault();
  };

  // Extra safeguard for iOS Safari / WebKit: prevent browser pinch-zoom or scroll on touchmove.
  const onTouchMove = (e: TouchEvent) => {
    if (isIgnoredPanel(e.target)) return;
    if (e.cancelable) e.preventDefault();
  };

  const cancelAll = () => {
    clearHoldTimer();
    cancelPendingHover();
    const s = single;
    const activeTouchIds = [...touches.keys()];
    single = null;
    lastTap = null;
    touches.clear();
    ignoredTouches.clear();
    pinch = null;
    pinchCooldown = false;
    lastPress = null;

    if (s) release(s.id);
    for (const id of activeTouchIds) release(id);

    if (s && !s.held) {
      app.pointer('cancel', s.id, s.lastX, s.lastY, s.button, 0, s.device, 0, s.pressure);
      notify();
    }
  };

  const onBlur = () => {
    const pressed = single !== null && !single.held;
    cancelAll();
    // No pointer was pressed: still tell the core so a held Space or V/Z/S/C/D letter whose key-up the
    // blurred window never saw does not stick.
    if (!pressed) {
      app.pointer('cancel', 0, 0, 0, 0, 0, 'mouse', 0, 0.5);
      notify();
    }
  };

  surface.addEventListener('pointerdown', onPointerDown);
  surface.addEventListener('pointermove', onPointerMove);
  surface.addEventListener('pointerup', onPointerUp);
  surface.addEventListener('pointercancel', onPointerCancel);
  surface.addEventListener('lostpointercapture', onLostPointerCapture);
  surface.addEventListener('contextmenu', onContextMenu);
  surface.addEventListener('mouseup', onBackForward);
  surface.addEventListener('auxclick', onBackForward);
  surface.addEventListener('touchmove', onTouchMove, { passive: false });
  win.addEventListener('blur', onBlur);

  return {
    isTouchPinching: () => pinch !== null,
    cancelAll,
    destroy() {
      if (destroyed) return;
      destroyed = true;
      clearHoldTimer();
      cancelPendingHover();
      surface.removeEventListener('pointerdown', onPointerDown);
      surface.removeEventListener('pointermove', onPointerMove);
      surface.removeEventListener('pointerup', onPointerUp);
      surface.removeEventListener('pointercancel', onPointerCancel);
      surface.removeEventListener('lostpointercapture', onLostPointerCapture);
      surface.removeEventListener('contextmenu', onContextMenu);
      surface.removeEventListener('mouseup', onBackForward);
      surface.removeEventListener('auxclick', onBackForward);
      surface.removeEventListener('touchmove', onTouchMove);
      win.removeEventListener('blur', onBlur);
      surface.style.touchAction = prevTouchAction;
      touches.clear();
      ignoredTouches.clear();
      single = null;
      pinch = null;
      pinchCooldown = false;
    },
  };
}
