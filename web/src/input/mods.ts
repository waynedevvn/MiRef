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

interface ElementLike {
  tagName: string;
  isContentEditable?: boolean;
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
