import type { App, ShellEffect } from '../api';

export interface FrameLoopCallbacks {
  /** Invoked on animation frame with non-empty frames returned by `app.takeFrames()`. */
  onFrames?: (frames: Uint8Array[]) => void;
  /** Invoked on animation frame in step with `onFrames`, with `app.overlay()` JSON. */
  onOverlay?: (overlayJson: string | null) => void;
  /** Invoked on animation frame with non-empty effects returned by `app.takeEffects()`. */
  onEffects?: (effects: ShellEffect[]) => void;
  /** Invoked on animation frame after pulling frames/effects with active panel names. */
  onPanels?: (panelNames: string[]) => void;
  /** Invoked on `visibilitychange` (to visible) and `pageshow` so the host checks its connection. */
  onConnectionCheck?: (reason: 'visibilitychange' | 'pageshow') => void;
  /** Invoked right after `app.flush()` runs on `visibilitychange` (to hidden) or `pagehide`. */
  onFlush?: (reason: 'visibilitychange' | 'pagehide') => void;
}

export interface FrameLoopOptions extends FrameLoopCallbacks {
  /** Clock returning epoch ms for `app.tick(nowMs)` (defaults to `Date.now`). */
  now?: () => number;
  /** Maintenance tick interval in ms while visible (defaults to 1000 ms, 1 Hz per B7). */
  tickIntervalMs?: number;
  /** Start the 1 Hz maintenance timer immediately (defaults to true). */
  autoStart?: boolean;
  /** Window/Document targets (injectable for tests). */
  win?: Window;
  doc?: Document;
}

export interface FrameLoop {
  /** Schedule a single `requestAnimationFrame` pull of frames, overlay, effects, and panels (coalesced). */
  wake(): void;
  /** Queue deferred effects (e.g. returned from `afterInput`) to be delivered to `onEffects` on the next rAF. */
  queueEffects(effects: ShellEffect[]): void;
  /** Start visibility/pageshow/pagehide listeners and the 1 Hz tick timer while visible. */
  start(): void;
  /** Stop timers, cancel any pending animation frame, and detach lifecycle listeners. */
  destroy(): void;
}

/**
 * Coordinates rendering frames and the 1 Hz core maintenance tick (per B7):
 * - Pulling `takeFrames()`, `overlay()`, `takeEffects()`, and `panels()` happens on `requestAnimationFrame`
 *   ONLY after `wake()` (called by `Host.wake()` or local input), then sleeps.
 * - `app.tick(nowMs)` runs on a 1 Hz interval whenever the page is visible, NEVER per animation frame.
 *   `tick` itself does not pull frames; if core state changes, the core calls `Host.wake()`.
 * - `visibilitychange` (to hidden) and `pagehide` call `app.flush()` once so unsaved work is saved and sent.
 * - `visibilitychange` (to visible) and `pageshow` trigger an immediate tick and `onConnectionCheck`.
 */
export function createFrameLoop(
  app: Pick<App, 'tick' | 'takeFrames' | 'takeEffects' | 'panels'> &
    Partial<Pick<App, 'overlay' | 'flush' | 'sendNow' | 'setAway'>>,
  options: FrameLoopOptions = {},
): FrameLoop {
  const win = options.win ?? window;
  const doc = options.doc ?? document;
  const now = options.now ?? (() => Date.now());
  const tickIntervalMs = options.tickIntervalMs ?? 1000;

  let rafId: number | null = null;
  let tickTimer: number | null = null;
  let dirty = false;
  let started = false;
  let destroyed = false;
  let deferredEffects: ShellEffect[] = [];
  let sendTimer: number | null = null;

  // A change wakes a frame; its edits go out on that frame (not on the 1 Hz tick). The core keeps edits closer
  // than its send gap together and says how long to wait; one timer then sends the rest.
  const sendNow = () => {
    if (destroyed || typeof app.sendNow !== 'function') return;
    const wait = app.sendNow(now());
    if (wait > 0 && sendTimer === null) {
      sendTimer = win.setTimeout(() => {
        sendTimer = null;
        sendNow();
      }, Math.ceil(wait));
    }
  };

  const isVisible = () => doc.visibilityState !== 'hidden';
  let flushedWhileHidden = !isVisible();

  const flushOnHide = (reason: 'visibilitychange' | 'pagehide') => {
    if (flushedWhileHidden) return;
    flushedWhileHidden = true;
    app.flush?.();
    app.setAway?.(true);
    options.onFlush?.(reason);
  };

  const pull = () => {
    rafId = null;
    if (destroyed) return;
    if (!isVisible()) {
      dirty = true;
      return;
    }
    dirty = false;
    sendNow();

    const frames = app.takeFrames();
    if (frames.length > 0) {
      options.onFrames?.(frames);
    }

    if (options.onOverlay && typeof app.overlay === 'function') {
      options.onOverlay(app.overlay());
    }

    const pulledEffects = app.takeEffects();
    const effects =
      deferredEffects.length > 0 ? deferredEffects.concat(pulledEffects) : pulledEffects;
    deferredEffects = [];
    if (effects.length > 0) {
      options.onEffects?.(effects);
    }

    if (options.onPanels) {
      options.onPanels(app.panels());
    }
  };

  const wake = () => {
    if (destroyed) return;
    if (!isVisible()) {
      dirty = true;
      return;
    }
    dirty = true;
    if (rafId === null) {
      rafId = win.requestAnimationFrame(pull);
    }
  };

  const queueEffects = (effects: ShellEffect[]) => {
    if (destroyed || effects.length === 0) return;
    deferredEffects.push(...effects);
    wake();
  };

  const startTickTimer = () => {
    if (destroyed || tickTimer !== null || !isVisible()) return;
    tickTimer = win.setInterval(() => {
      if (destroyed || !isVisible()) return;
      app.tick(now());
    }, tickIntervalMs);
  };

  const stopTickTimer = () => {
    if (tickTimer !== null) {
      win.clearInterval(tickTimer);
      tickTimer = null;
    }
  };

  const pauseForHide = () => {
    stopTickTimer();
    if (rafId !== null) {
      win.cancelAnimationFrame(rafId);
      rafId = null;
      dirty = true;
    }
  };

  const onVisibilityChange = () => {
    if (destroyed) return;
    if (!isVisible()) {
      pauseForHide();
      flushOnHide('visibilitychange');
      return;
    }
    flushedWhileHidden = false;
    app.setAway?.(false);
    startTickTimer();
    app.tick(now());
    options.onConnectionCheck?.('visibilitychange');
    if (dirty) wake();
  };

  const onPageHide = () => {
    if (destroyed) return;
    pauseForHide();
    flushOnHide('pagehide');
  };

  const onPageShow = () => {
    if (destroyed) return;
    flushedWhileHidden = false;
    app.setAway?.(!isVisible());
    if (isVisible()) {
      startTickTimer();
    }
    app.tick(now());
    options.onConnectionCheck?.('pageshow');
    if (dirty && isVisible()) wake();
  };

  const start = () => {
    if (started || destroyed) return;
    started = true;
    doc.addEventListener('visibilitychange', onVisibilityChange);
    win.addEventListener('pagehide', onPageHide);
    win.addEventListener('pageshow', onPageShow);
    if (!isVisible()) app.setAway?.(true);
    startTickTimer();
  };

  const destroy = () => {
    if (destroyed) return;
    destroyed = true;
    stopTickTimer();
    if (sendTimer !== null) {
      win.clearTimeout(sendTimer);
      sendTimer = null;
    }
    if (rafId !== null) {
      win.cancelAnimationFrame(rafId);
      rafId = null;
    }
    if (started) {
      doc.removeEventListener('visibilitychange', onVisibilityChange);
      win.removeEventListener('pagehide', onPageHide);
      win.removeEventListener('pageshow', onPageShow);
      started = false;
    }
    dirty = false;
    deferredEffects = [];
  };

  if (options.autoStart ?? true) {
    start();
  }

  return { wake, queueEffects, start, destroy };
}
