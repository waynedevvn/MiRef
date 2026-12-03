import type { App, ShellEffect } from '../api';
import { attachKeyboard, type KeyboardOptions } from './keyboard';
import { createFrameLoop, type FrameLoop, type FrameLoopCallbacks } from './loop';
import { DEFAULT_PANEL_SELECTOR } from './mods';
import { attachPointer } from './pointer';
import { attachViewport } from './viewport';
import { attachWheel } from './wheel';

export * from './mods';
export * from './pointer';
export * from './wheel';
export * from './keyboard';
export * from './viewport';
export * from './loop';

export interface InputOptions extends FrameLoopCallbacks {
  /**
   * Called synchronously right after every `pointer`, `key`, `uiKey`, and `ui` call
   * whenever `app.takeEffects()` returns effects, so focus, file picker, and clipboard
   * effects run inside the user gesture handler.
   * May optionally return deferred effects to be delivered to `onEffects` on the next animation frame.
   */
  afterInput?: (effects: ShellEffect[]) => ShellEffect[] | void;
  /** CSS selector for DOM panel overlays whose events must never reach the canvas. */
  panelSelector?: string;
  /** Optional custom predicate returning true if `target` belongs to a DOM panel. */
  isPanelTarget?: (target: EventTarget | null) => boolean;
  /** Optional custom predicate for ignoring keyboard events on specific targets. */
  shouldIgnoreKeyTarget?: KeyboardOptions['shouldIgnoreTarget'];
  /** Optional upper cap for devicePixelRatio reported to `app.setViewport`. */
  maxDpr?: number;
  /** Lock page overflow/overscroll/zoom so `visualViewport.scale` stays 1 (defaults to true). */
  lockPage?: boolean;
  /** Duration in ms a touch must stay within 8 px to emit `'hold'` (defaults to 500 ms). */
  holdDelayMs?: number;
  /** Maintenance tick interval in ms while visible (defaults to 1000 ms, 1 Hz per B7). */
  tickIntervalMs?: number;
  /** Epoch clock for `app.tick(nowMs)` (defaults to `Date.now`). */
  now?: () => number;
  /** Monotonic clock in ms for multi-click/tap timing (defaults to `performance.now`). */
  monotonicNow?: () => number;
  /** Window/Document targets (injectable for tests). */
  win?: Window;
  doc?: Document;
}

export interface InputController {
  /** Wire this to `Host.wake()` so wasm state changes schedule a frame pull. */
  wake(): void;
  /** Force a viewport re-measurement and `app.setViewport(...)` if changed. */
  syncViewport(): void;
  /** Forward `app.ui(...)`, run `afterInput` synchronously on `takeEffects()`, and wake the loop. */
  ui(panel: string, id: string, value: unknown): void;
  /** Forward `app.uiKey(...)`, run `afterInput` synchronously on `takeEffects()`, and wake if handled. */
  uiKey(panel: string, id: string, key: string, code: string, mods: number, text: string): boolean;
  /** Drain `app.takeEffects()` synchronously into `afterInput` (for external input sinks). */
  drainEffects(): void;
  /** Access the underlying frame loop. */
  loop: FrameLoop;
  /** Detach all listeners, observers, and timers and restore element styles. */
  destroy(): void;
}

/**
 * Mount all canvas input listeners (pointers, touch hold/pinch, wheel/trackpad pinch,
 * Safari gesture fallback, keyboard), viewport observer, page zoom/scroll lock,
 * and the B7-compliant frame loop onto `surface`.
 */
export function attachInput(
  surface: HTMLElement,
  app: App,
  options: InputOptions = {},
): InputController {
  const panelSelector = options.panelSelector ?? DEFAULT_PANEL_SELECTOR;
  const lockPage = options.lockPage ?? true;

  const loop = createFrameLoop(app, {
    onFrames: options.onFrames,
    onOverlay: options.onOverlay,
    onEffects: options.onEffects,
    onPanels: options.onPanels,
    onConnectionCheck: options.onConnectionCheck,
    onFlush: options.onFlush,
    now: options.now,
    tickIntervalMs: options.tickIntervalMs,
    win: options.win,
    doc: options.doc,
  });

  // The focus toggle animates the camera; reduced motion makes transitions immediate and settles any in-flight ease.
  let stopMotionWatch = () => {};
  if (typeof matchMedia === 'function' && typeof app.setReducedMotion === 'function') {
    const mq = matchMedia('(prefers-reduced-motion: reduce)');
    app.setReducedMotion(mq.matches);
    const onMotion = (e: MediaQueryListEvent) => {
      app.setReducedMotion?.(e.matches);
      loop.wake();
    };
    mq.addEventListener?.('change', onMotion);
    stopMotionWatch = () => mq.removeEventListener?.('change', onMotion);
  }

  // Hoverless tablets/phones cannot hover edges back open; keep pin controls hidden and chrome pinned there.
  let stopHoverWatch = () => {};
  if (typeof matchMedia === 'function' && typeof app.setHoverCapable === 'function') {
    const hoverMq = matchMedia('(any-hover: hover)');
    if (hoverMq.media !== 'not all') {
      app.setHoverCapable(hoverMq.matches);
      const onHover = (e: MediaQueryListEvent) => {
        app.setHoverCapable?.(e.matches);
        loop.wake();
      };
      hoverMq.addEventListener?.('change', onHover);
      stopHoverWatch = () => hoverMq.removeEventListener?.('change', onHover);
    }
  }

  const drainAfterInput = (): boolean => {
    if (!options.afterInput) return false;
    const effects = app.takeEffects();
    if (effects.length === 0) return false;
    const deferred = options.afterInput(effects);
    if (deferred && deferred.length > 0) {
      loop.queueEffects(deferred);
    }
    return true;
  };

  const onInput = () => {
    drainAfterInput();
    loop.wake();
  };

  const onAfterKey = options.afterInput
    ? () => {
        if (drainAfterInput()) loop.wake();
      }
    : undefined;

  const viewport = attachViewport(surface, app, {
    maxDpr: options.maxDpr,
    lockPageScroll: lockPage,
    onViewportChange: () => loop.wake(),
    win: options.win,
    doc: options.doc,
  });

  const pointer = attachPointer(surface, app, {
    onInput,
    panelSelector,
    isPanelTarget: options.isPanelTarget,
    holdDelayMs: options.holdDelayMs,
    now: options.monotonicNow,
    win: options.win,
  });

  const wheel = attachWheel(surface, app, {
    onInput,
    isTouchPinching: () => pointer.isTouchPinching(),
    panelSelector,
    isPanelTarget: options.isPanelTarget,
    lockPageZoom: lockPage,
    win: options.win,
    doc: options.doc,
  });

  const keyboard = attachKeyboard(app, {
    onInput,
    onAfterKey,
    panelSelector,
    shouldIgnoreTarget: options.shouldIgnoreKeyTarget,
    target: options.win,
    doc: options.doc,
  });

  return {
    wake: () => loop.wake(),
    syncViewport: () => viewport.sync(),
    ui(panel: string, id: string, value: unknown) {
      app.ui(panel, id, value);
      drainAfterInput();
      loop.wake();
    },
    uiKey(panel: string, id: string, key: string, code: string, mods: number, text: string): boolean {
      const handled = app.uiKey?.(panel, id, key, code, mods, text) ?? false;
      const hadEffects = drainAfterInput();
      if (handled || hadEffects) loop.wake();
      return handled;
    },
    drainEffects() {
      if (drainAfterInput()) loop.wake();
    },
    loop,
    destroy() {
      stopMotionWatch();
      stopHoverWatch();
      keyboard.destroy();
      wheel.destroy();
      pointer.destroy();
      viewport.destroy();
      loop.destroy();
    },
  };
}
