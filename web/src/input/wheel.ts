import type { App } from '../api';
import {
  DEFAULT_PANEL_SELECTOR,
  eventMods,
  isPanelTarget,
  surfacePoint,
} from './mods';

const LINE_PX = 16;
const MAX_CTRL_WHEEL_DELTA = 200;
const CTRL_WHEEL_SCALE_GAIN = 0.01;

/** Safari's non-standard GestureEvent shape. */
export interface SafariGestureEvent extends Event {
  scale: number;
  rotation?: number;
  clientX?: number;
  clientY?: number;
}

export interface WheelOptions {
  /** Called after forwarding wheel or pinch to `app` so the frame loop wakes. */
  onInput?: () => void;
  /** Returns true while Pointer Events are driving a two-finger touch pinch. */
  isTouchPinching?: () => boolean;
  /** CSS selector for DOM panel overlays whose wheel events must not reach the canvas. */
  panelSelector?: string;
  /** Optional custom predicate returning true if a target belongs to a DOM panel. */
  isPanelTarget?: (target: EventTarget | null) => boolean;
  /** Prevent Safari page pinch-zoom on the document as well (defaults to true). */
  lockPageZoom?: boolean;
  /** Window/Document targets (injectable for tests). */
  win?: Window;
  doc?: Document;
}

export interface WheelHandle {
  destroy(): void;
}

/** Convert a normalized ctrl+wheel vertical delta into a positive zoom scale multiplier. */
export function ctrlWheelToScale(dy: number): number {
  const clamped = Math.max(-MAX_CTRL_WHEEL_DELTA, Math.min(MAX_CTRL_WHEEL_DELTA, dy));
  return Math.exp(-clamped * CTRL_WHEEL_SCALE_GAIN);
}

/**
 * Attach wheel, `ctrl` + wheel (trackpad pinch), and Safari `gesturestart/change/end`
 * fallback listeners to `surface`.
 * - Wheel without ctrl → `app.wheel(x, y, dx, dy, mods)`.
 * - `ctrl` + wheel → `app.pinch(x, y, scale, 0, 0)`.
 * - Safari `gesture*` → `app.pinch(x, y, scaleRatio, 0, 0)` when not already touch-pinching.
 * - Prevents browser page zoom and scroll on the canvas while leaving DOM panels alone.
 */
export function attachWheel(
  surface: HTMLElement,
  app: Pick<App, 'wheel' | 'pinch'>,
  options: WheelOptions = {},
): WheelHandle {
  const win = options.win ?? window;
  const doc = options.doc ?? document;
  const panelSelector = options.panelSelector ?? DEFAULT_PANEL_SELECTOR;
  const lockPageZoom = options.lockPageZoom ?? true;
  const notify = () => options.onInput?.();

  let gestureScale: number | null = null;
  let destroyed = false;

  const isIgnoredPanel = (target: EventTarget | null) =>
    isPanelTarget(target, surface, panelSelector, options.isPanelTarget);

  const onWheel = (e: WheelEvent) => {
    if (destroyed) return;
    if (isIgnoredPanel(e.target)) return;

    e.preventDefault();

    // Safari may fire ctrl+wheel alongside native GestureEvent; avoid double-zooming.
    if (gestureScale !== null) return;

    const unit =
      e.deltaMode === 1
        ? LINE_PX
        : e.deltaMode === 2
          ? surface.clientHeight || win.innerHeight || 800
          : 1;
    const dx = e.deltaX * unit;
    const dy = e.deltaY * unit;
    const [x, y] = surfacePoint(surface, e.clientX, e.clientY);

    if (e.ctrlKey) {
      const scale = ctrlWheelToScale(dy);
      if (Number.isFinite(scale) && scale > 0) {
        app.pinch(x, y, scale, 0, 0);
        notify();
      }
      return;
    }

    app.wheel(x, y, dx, dy, eventMods(e));
    notify();
  };

  const onGestureStart = (raw: Event) => {
    if (destroyed) return;
    if (isIgnoredPanel(raw.target)) return;
    raw.preventDefault();
    if (options.isTouchPinching?.()) {
      gestureScale = null;
      return;
    }
    const g = raw as SafariGestureEvent;
    gestureScale = Number.isFinite(g.scale) && g.scale > 0 ? g.scale : 1;
  };

  const onGestureChange = (raw: Event) => {
    if (destroyed) return;
    if (isIgnoredPanel(raw.target)) return;
    raw.preventDefault();
    if (options.isTouchPinching?.()) {
      gestureScale = null;
      return;
    }
    const g = raw as SafariGestureEvent;
    if (gestureScale === null || !Number.isFinite(g.scale) || g.scale <= 0) return;

    const ratio = g.scale / gestureScale;
    gestureScale = g.scale;
    if (!Number.isFinite(ratio) || ratio <= 0 || ratio === 1) return;

    const [x, y] =
      typeof g.clientX === 'number' &&
      typeof g.clientY === 'number' &&
      Number.isFinite(g.clientX) &&
      Number.isFinite(g.clientY)
        ? surfacePoint(surface, g.clientX, g.clientY)
        : [surface.clientWidth / 2, surface.clientHeight / 2];

    app.pinch(x, y, ratio, 0, 0);
    notify();
  };

  const onGestureEnd = (raw: Event) => {
    if (destroyed) return;
    if (!isIgnoredPanel(raw.target)) {
      raw.preventDefault();
    }
    gestureScale = null;
  };

  // Document-level Safari zoom guard so pinch gestures never scale `visualViewport`.
  const onDocGesture = (e: Event) => {
    if (e.cancelable) e.preventDefault();
  };

  // Document-level ctrl+wheel guard so wheel zoom never zooms the page outside the canvas.
  const onDocWheel = (e: WheelEvent) => {
    if (e.ctrlKey && e.cancelable) e.preventDefault();
  };

  const onBlur = () => {
    gestureScale = null;
  };

  surface.addEventListener('wheel', onWheel, { passive: false });
  surface.addEventListener('gesturestart', onGestureStart, { passive: false });
  surface.addEventListener('gesturechange', onGestureChange, { passive: false });
  surface.addEventListener('gestureend', onGestureEnd, { passive: false });
  win.addEventListener('blur', onBlur);

  if (lockPageZoom) {
    doc.addEventListener('gesturestart', onDocGesture, { passive: false });
    doc.addEventListener('gesturechange', onDocGesture, { passive: false });
    doc.addEventListener('gestureend', onDocGesture, { passive: false });
    doc.addEventListener('wheel', onDocWheel, { passive: false });
  }

  return {
    destroy() {
      if (destroyed) return;
      destroyed = true;
      surface.removeEventListener('wheel', onWheel);
      surface.removeEventListener('gesturestart', onGestureStart);
      surface.removeEventListener('gesturechange', onGestureChange);
      surface.removeEventListener('gestureend', onGestureEnd);
      win.removeEventListener('blur', onBlur);
      if (lockPageZoom) {
        doc.removeEventListener('gesturestart', onDocGesture);
        doc.removeEventListener('gesturechange', onDocGesture);
        doc.removeEventListener('gestureend', onDocGesture);
        doc.removeEventListener('wheel', onDocWheel);
      }
      gestureScale = null;
    },
  };
}
