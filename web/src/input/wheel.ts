import type { App } from '../api';
import {
  DEFAULT_PANEL_SELECTOR,
  eventMods,
  shouldBlockCanvasWheel,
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

/**
 * Whether a wheel event looks like trackpad (precise) scrolling: pixel-mode, with horizontal movement,
 * fractional deltas, or a small vertical step no notched wheel gives (notches are >= 50 px, `#137`).
 * The core applies the `trackpadGestures` setting (`auto` | `trackpad` | `mouse`) on top of this reading.
 */
export function isPreciseWheel(e: Pick<WheelEvent, 'deltaMode' | 'deltaX' | 'deltaY'>): boolean {
  if (e.deltaMode !== 0) return false;
  if (e.deltaX !== 0) return true;
  return !Number.isInteger(e.deltaY) || Math.abs(e.deltaY) < 50;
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
  const handled = new WeakSet<Event>();

  const matchesOverlayTarget = (
    target: EventTarget | null,
    clientX?: number,
    clientY?: number,
    fromSurface?: boolean,
  ): boolean => {
    if (fromSurface) return true;
    if (target === surface) return true;
    const node = target as Node | null;
    if (node && typeof surface.contains === 'function' && surface.contains(node)) return true;
    const host = (surface as { parentElement?: { contains?: (n: unknown) => boolean } | null }).parentElement;
    const inHost = Boolean(host && node && typeof host.contains === 'function' && host.contains(node));
    const el = target as { closest?: (sel: string) => Element | null } | null;
    const inPanel = Boolean(panelSelector && el?.closest?.(panelSelector) != null);
    if (!inHost && !inPanel) return false;
    if (
      typeof clientX === 'number' &&
      typeof clientY === 'number' &&
      Number.isFinite(clientX) &&
      Number.isFinite(clientY)
    ) {
      const rect = surface.getBoundingClientRect();
      if (
        rect.width > 0 &&
        rect.height > 0 &&
        (clientX < rect.left ||
          clientX > rect.left + rect.width ||
          clientY < rect.top ||
          clientY > rect.top + rect.height)
      ) {
        return false;
      }
    }
    return true;
  };

  const isBlocked = (target: EventTarget | null, isPinch: boolean) =>
    shouldBlockCanvasWheel(target, surface, {
      isPinch,
      customCheck: options.isPanelTarget,
      win,
    });

  const handleWheel = (e: WheelEvent, fromSurface: boolean) => {
    if (destroyed || handled.has(e)) return;
    if (!matchesOverlayTarget(e.target, e.clientX, e.clientY, fromSurface)) return;
    handled.add(e);
    if (isBlocked(e.target, e.ctrlKey)) return;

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

    app.wheel(x, y, dx, dy, eventMods(e), isPreciseWheel(e));
    notify();
  };

  const handleGestureStart = (raw: Event, fromSurface: boolean) => {
    if (destroyed || handled.has(raw)) return;
    const g = raw as SafariGestureEvent;
    if (!matchesOverlayTarget(raw.target, g.clientX, g.clientY, fromSurface)) return;
    handled.add(raw);
    if (isBlocked(raw.target, true)) return;
    raw.preventDefault();
    if (options.isTouchPinching?.()) {
      gestureScale = null;
      return;
    }
    gestureScale = Number.isFinite(g.scale) && g.scale > 0 ? g.scale : 1;
  };

  const handleGestureChange = (raw: Event, fromSurface: boolean) => {
    if (destroyed || handled.has(raw)) return;
    const g = raw as SafariGestureEvent;
    if (!matchesOverlayTarget(raw.target, g.clientX, g.clientY, fromSurface)) return;
    handled.add(raw);
    if (isBlocked(raw.target, true)) return;
    raw.preventDefault();
    if (options.isTouchPinching?.()) {
      gestureScale = null;
      return;
    }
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

  const handleGestureEnd = (raw: Event, fromSurface: boolean) => {
    if (destroyed || handled.has(raw)) return;
    const g = raw as SafariGestureEvent;
    if (!matchesOverlayTarget(raw.target, g.clientX, g.clientY, fromSurface)) return;
    handled.add(raw);
    if (!isBlocked(raw.target, true)) {
      raw.preventDefault();
    }
    gestureScale = null;
  };

  const onSurfaceWheel = (e: WheelEvent) => handleWheel(e, true);
  const onDocWheelForward = (e: WheelEvent) => handleWheel(e, false);
  const onSurfaceGestureStart = (e: Event) => handleGestureStart(e, true);
  const onDocGestureStartForward = (e: Event) => handleGestureStart(e, false);
  const onSurfaceGestureChange = (e: Event) => handleGestureChange(e, true);
  const onDocGestureChangeForward = (e: Event) => handleGestureChange(e, false);
  const onSurfaceGestureEnd = (e: Event) => handleGestureEnd(e, true);
  const onDocGestureEndForward = (e: Event) => handleGestureEnd(e, false);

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

  surface.addEventListener('wheel', onSurfaceWheel, { passive: false });
  surface.addEventListener('gesturestart', onSurfaceGestureStart, { passive: false });
  surface.addEventListener('gesturechange', onSurfaceGestureChange, { passive: false });
  surface.addEventListener('gestureend', onSurfaceGestureEnd, { passive: false });
  doc.addEventListener('wheel', onDocWheelForward, { passive: false });
  doc.addEventListener('gesturestart', onDocGestureStartForward, { passive: false });
  doc.addEventListener('gesturechange', onDocGestureChangeForward, { passive: false });
  doc.addEventListener('gestureend', onDocGestureEndForward, { passive: false });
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
      surface.removeEventListener('wheel', onSurfaceWheel);
      surface.removeEventListener('gesturestart', onSurfaceGestureStart);
      surface.removeEventListener('gesturechange', onSurfaceGestureChange);
      surface.removeEventListener('gestureend', onSurfaceGestureEnd);
      doc.removeEventListener('wheel', onDocWheelForward);
      doc.removeEventListener('gesturestart', onDocGestureStartForward);
      doc.removeEventListener('gesturechange', onDocGestureChangeForward);
      doc.removeEventListener('gestureend', onDocGestureEndForward);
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
