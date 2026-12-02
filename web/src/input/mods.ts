/**
 * Modifier bitmask constants matching `ref-core/src/nav.rs`.
 * Shared by pointer, wheel, and keyboard input adapters.
 */
export const MOD_SHIFT = 1;
export const MOD_ALT = 2;
export const MOD_CTRL = 4;
export const MOD_CMD = 8;

export type PointerDevice = 'mouse' | 'touch' | 'pen';

export interface ModifierEventLike {
  shiftKey: boolean;
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
}

/** Encode DOM keyboard/pointer/wheel modifier flags into the core bitmask. */
export function eventMods(e: ModifierEventLike): number {
  let mods = 0;
  if (e.shiftKey) mods |= MOD_SHIFT;
  if (e.altKey) mods |= MOD_ALT;
  if (e.ctrlKey) mods |= MOD_CTRL;
  if (e.metaKey) mods |= MOD_CMD;
  return mods;
}

/** Normalize DOM `PointerEvent.pointerType` to the API's device union. */
export function pointerDevice(pointerType: string): PointerDevice {
  if (pointerType === 'touch') return 'touch';
  if (pointerType === 'pen') return 'pen';
  return 'mouse';
}

/**
 * Derive a primary/aux/secondary button index from `PointerEvent.buttons` bitmask
 * when `e.button` is `-1` (as browsers report on `pointermove`).
 */
export function buttonFromButtons(buttons: number): number {
  if (buttons & 1) return 0; // primary / left
  if (buttons & 4) return 1; // middle / auxiliary
  if (buttons & 2) return 2; // secondary / right
  if (buttons & 8) return 3; // back / aux
  if (buttons & 16) return 4; // forward / aux
  return 0;
}

/** Default CSS selector identifying DOM panel overlays or controls. */
export const DEFAULT_PANEL_SELECTOR =
  '[data-panel], [data-miref-panel], [role="dialog"], [role="menu"], [role="toolbar"]';

/** Selectors for modal dialogs, open menus, and lists whose wheel/pinch events must not reach the canvas. */
export const MODAL_OR_MENU_WHEEL_SELECTOR =
  '[role="dialog"], [aria-modal="true"], [role="menu"], [role="listbox"], .miref-dialog-backdrop, .miref-sheet-backdrop, .miref-menu-surface, .miref-menu-backdrop:not(.is-idle), [data-wheel-block]';

interface ElementLike {
  tagName: string;
  isContentEditable?: boolean;
  parentElement?: ElementLike | null;
  scrollHeight?: number;
  clientHeight?: number;
  scrollWidth?: number;
  clientWidth?: number;
  style?: { overflowX?: string; overflowY?: string; overflow?: string };
  closest?: (selector: string) => Element | null;
}

function asElementLike(target: EventTarget | null): ElementLike | null {
  if (typeof Element !== 'undefined') {
    return target instanceof Element ? (target as unknown as ElementLike) : null;
  }
  if (target && typeof (target as unknown as ElementLike).tagName === 'string') {
    return target as unknown as ElementLike;
  }
  return null;
}

function isScrollOverflow(value: string | undefined): boolean {
  return value === 'auto' || value === 'scroll' || value === 'overlay';
}

/** Return true when `target` or an ancestor up to `stopAt` can actually scroll right now. */
export function hasScrollableAncestor(
  target: EventTarget | null,
  stopAt?: EventTarget | null,
  win?: Pick<Window, 'getComputedStyle'>,
): boolean {
  let cur = asElementLike(target);
  const getStyle =
    win?.getComputedStyle ??
    (typeof window !== 'undefined' && typeof window.getComputedStyle === 'function'
      ? window.getComputedStyle.bind(window)
      : undefined);
  while (cur && (cur as unknown) !== stopAt) {
    const tag = cur.tagName.toUpperCase();
    if (tag === 'BODY' || tag === 'HTML') break;
    if (tag === 'SELECT') return true;
    const sh = cur.scrollHeight ?? 0;
    const ch = cur.clientHeight ?? 0;
    const sw = cur.scrollWidth ?? 0;
    const cw = cur.clientWidth ?? 0;
    if (tag === 'TEXTAREA' && sh > ch + 1) return true;
    let oy = cur.style?.overflowY || cur.style?.overflow;
    let ox = cur.style?.overflowX || cur.style?.overflow;
    if (getStyle && typeof Element !== 'undefined' && (cur as unknown) instanceof Element) {
      const cs = getStyle(cur as unknown as Element);
      oy = cs.overflowY;
      ox = cs.overflowX;
    }
    if ((isScrollOverflow(oy) && sh > ch + 1) || (isScrollOverflow(ox) && sw > cw + 1)) {
      return true;
    }
    cur = cur.parentElement ?? null;
  }
  return false;
}

export interface WheelBlockOptions {
  /** True for pinch-zoom (`ctrl+wheel` or Safari `gesture*`), which never scrolls a container. */
  isPinch?: boolean;
  /** Optional custom predicate returning true if wheel/pinch on this target must not reach the canvas. */
  customCheck?: (target: EventTarget | null) => boolean;
  /** Window object providing `getComputedStyle` (injectable for tests). */
  win?: Pick<Window, 'getComputedStyle'>;
}

/**
 * Return true when wheel/pinch on `target` must stay with the overlay instead of panning/zooming the canvas.
 * Non-scrollable floating toolbars/bars/panels pass through to the canvas; modals, open menus, and
 * actually scrollable panels/popovers/lists keep scrolling or blocking themselves.
 */
export function shouldBlockCanvasWheel(
  target: EventTarget | null,
  surface: HTMLElement,
  options: WheelBlockOptions = {},
): boolean {
  if (options.customCheck?.(target)) return true;
  if (target === surface) return false;
  const el = asElementLike(target);
  if (!el) return false;
  if (el.closest?.(MODAL_OR_MENU_WHEEL_SELECTOR) != null) return true;
  if (!options.isPinch && hasScrollableAncestor(target, surface, options.win)) return true;
  return false;
}

/** Return true if `target` is a text/form input or the text sink where keyboard shortcuts must not be stolen. */
export function isEditableTarget(target: EventTarget | null): boolean {
  const el = asElementLike(target);
  if (!el) return false;
  const tag = el.tagName.toUpperCase();
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (el.isContentEditable) return true;
  return (
    el.closest?.(
      '[contenteditable="true"], [contenteditable=""], [data-miref-text-sink], [data-text-sink], [role="textbox"], [role="searchbox"], [role="combobox"], [role="spinbutton"]',
    ) != null
  );
}

/** Return true if `target` is a native interactive button/link control. */
export function isNativeActivationTarget(target: EventTarget | null): boolean {
  const el = asElementLike(target);
  if (!el) return false;
  return el.closest?.('button, a[href], summary, [role="button"], [role="menuitem"]') != null;
}

/**
 * Return true when an event target belongs to a DOM panel rather than the canvas surface.
 * If `surface` itself is an `<canvas>`, any target other than `surface` is rejected.
 */
export function isPanelTarget(
  target: EventTarget | null,
  surface: HTMLElement,
  panelSelector: string = DEFAULT_PANEL_SELECTOR,
  customCheck?: (target: EventTarget | null) => boolean,
): boolean {
  if (customCheck?.(target)) return true;
  if (target === surface) return false;
  if (surface.tagName === 'CANVAS') return true;
  const el = asElementLike(target);
  if (!el) return false;
  if (panelSelector && el.closest?.(panelSelector) != null) return true;
  return false;
}

/** Compute coordinates relative to `surface`'s CSS bounding box. */
export function surfacePoint(
  surface: HTMLElement,
  clientX: number,
  clientY: number,
): [number, number] {
  const rect = surface.getBoundingClientRect();
  return [clientX - rect.left, clientY - rect.top];
}
