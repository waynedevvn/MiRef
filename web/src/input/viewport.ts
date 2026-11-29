import type { App } from '../api';

export interface ViewportOptions {
  /** Called after `app.setViewport(...)` runs because dimensions or DPR changed. */
  onViewportChange?: (width: number, height: number, dpr: number) => void;
  /** Optional upper cap for devicePixelRatio (e.g. 2 on phone, 3 on desktop). */
  maxDpr?: number;
  /** Lock document `overflow` and `overscrollBehavior` so the page never scrolls or rubber-bands. */
  lockPageScroll?: boolean;
  /** Window/Document targets (injectable for tests). */
  win?: Window;
  doc?: Document;
}

export interface ViewportHandle {
  /** Re-measure the surface and notify `app.setViewport` if changed. */
  sync(): void;
  /** Detach observers and listeners and restore document styles. */
  destroy(): void;
}

/**
 * Observe resize, `orientationchange`, and `visualViewport` changes on `surface`,
 * forwarding logical CSS pixel dimensions and DPR to `app.setViewport(width, height, dpr)`.
 * Also locks page overflow and overscroll so the page never scrolls or rubber-bands.
 */
export function attachViewport(
  surface: HTMLElement,
  app: Pick<App, 'setViewport'>,
  options: ViewportOptions = {},
): ViewportHandle {
  const win = options.win ?? window;
  const doc = options.doc ?? document;
  const maxDpr = options.maxDpr ?? Infinity;
  const lockPageScroll = options.lockPageScroll ?? true;

  let lastW = -1;
  let lastH = -1;
  let lastDpr = -1;
  let lastVx = -1;
  let lastVy = -1;
  let lastVw = -1;
  let lastVh = -1;
  let lastClipped = false;
  let destroyed = false;

  const html = doc.documentElement;
  const body = doc.body;
  const prevHtmlOverflow = html?.style.overflow ?? '';
  const prevHtmlOverscroll = html?.style.overscrollBehavior ?? '';
  const prevBodyOverflow = body?.style.overflow ?? '';
  const prevBodyOverscroll = body?.style.overscrollBehavior ?? '';

  if (lockPageScroll) {
    if (html) {
      html.style.overflow = 'hidden';
      html.style.overscrollBehavior = 'none';
    }
    if (body) {
      body.style.overflow = 'hidden';
      body.style.overscrollBehavior = 'none';
    }
  }

  const measure = () => {
    const rect = surface.getBoundingClientRect();
    const vv = win.visualViewport;
    const width = Math.round(rect.width > 0 ? rect.width : (vv?.width ?? win.innerWidth));
    const height = Math.round(rect.height > 0 ? rect.height : (vv?.height ?? win.innerHeight));
    const rawDpr = Number.isFinite(win.devicePixelRatio) && win.devicePixelRatio > 0 ? win.devicePixelRatio : 1;
    const dpr = Math.min(rawDpr, maxDpr);

    // When a mobile keyboard shrinks or shifts `visualViewport` without shrinking the layout viewport
    // (`surface`), report the visible sub-rect of `surface` so the core pans the caret above the keyboard.
    let vx = 0;
    let vy = 0;
    let vw = width;
    let vh = height;
    let clipped = false;
    if (vv && vv.width > 0 && vv.height > 0 && rect.width > 0 && rect.height > 0) {
      const offL = Number.isFinite(vv.offsetLeft) ? vv.offsetLeft : 0;
      const offT = Number.isFinite(vv.offsetTop) ? vv.offsetTop : 0;
      const vvSmallerW = vv.width < win.innerWidth - 1 || offL > 0.5;
      const vvSmallerH = vv.height < win.innerHeight - 1 || offT > 0.5;
      if (vvSmallerW || vvSmallerH) {
        const left = vvSmallerW ? Math.max(0, offL - rect.left) : 0;
        const top = vvSmallerH ? Math.max(0, offT - rect.top) : 0;
        const right = vvSmallerW ? Math.min(rect.width, offL + vv.width - rect.left) : rect.width;
        const bottom = vvSmallerH ? Math.min(rect.height, offT + vv.height - rect.top) : rect.height;
        const rx = Math.round(left);
        const ry = Math.round(top);
        const rw = Math.round(Math.max(0, right - left));
        const rh = Math.round(Math.max(0, bottom - top));
        if (rw > 0 && rh > 0 && (rx !== 0 || ry !== 0 || rw !== width || rh !== height)) {
          vx = rx;
          vy = ry;
          vw = rw;
          vh = rh;
          clipped = true;
        }
      }
    }
    return { width, height, dpr, vx, vy, vw, vh, clipped };
  };

  const sync = () => {
    if (destroyed) return;
    const { width, height, dpr, vx, vy, vw, vh, clipped } = measure();
    if (width <= 0 || height <= 0) return;
    if (
      width === lastW &&
      height === lastH &&
      dpr === lastDpr &&
      vx === lastVx &&
      vy === lastVy &&
      vw === lastVw &&
      vh === lastVh &&
      clipped === lastClipped
    ) {
      return;
    }
    lastW = width;
    lastH = height;
    lastDpr = dpr;
    lastVx = vx;
    lastVy = vy;
    lastVw = vw;
    lastVh = vh;
    lastClipped = clipped;
    if (clipped) {
      app.setViewport(width, height, dpr, vx, vy, vw, vh);
    } else {
      app.setViewport(width, height, dpr);
    }
    options.onViewportChange?.(width, height, dpr);
  };

  let observer: ResizeObserver | null = null;
  if (typeof ResizeObserver !== 'undefined') {
    observer = new ResizeObserver(() => sync());
    observer.observe(surface);
  }

  const onResize = () => sync();
  win.addEventListener('resize', onResize);
  win.addEventListener('orientationchange', onResize);

  const vv = win.visualViewport;
  vv?.addEventListener('resize', onResize);
  vv?.addEventListener('scroll', onResize);

  // Initial sync so the app always receives starting viewport dimensions.
  sync();

  return {
    sync,
    destroy() {
      if (destroyed) return;
      destroyed = true;
      observer?.disconnect();
      observer = null;
      win.removeEventListener('resize', onResize);
      win.removeEventListener('orientationchange', onResize);
      vv?.removeEventListener('resize', onResize);
      vv?.removeEventListener('scroll', onResize);
      if (lockPageScroll) {
        if (html) {
          html.style.overflow = prevHtmlOverflow;
          html.style.overscrollBehavior = prevHtmlOverscroll;
        }
        if (body) {
          body.style.overflow = prevBodyOverflow;
          body.style.overscrollBehavior = prevBodyOverscroll;
        }
      }
    },
  };
}
