// Focus helpers shared by the panel widgets. No editing logic: the core decides what gets focus
// (`focusUi` effect) and what a key means (`App.uiKey`); these only move DOM focus and forward keys.

import { eventMods } from '../../input/mods';

/** Keys a panel input forwards to `App.uiKey` before doing anything itself (spec 7, E10). */
export const UI_KEYS: ReadonlySet<string> = new Set([
  'Enter',
  'Escape',
  'Tab',
  'ArrowUp',
  'ArrowDown',
  'ArrowLeft',
  'ArrowRight',
]);

/** F3 and Shift+Mod+P toggle the command palette: forwarded from any panel input so the browser keeps Find/Print out. */
export function isPaletteToggle(event: KeyboardEvent): boolean {
  if (event.key === 'F3') return !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey;
  return event.shiftKey && !event.altKey && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'p';
}

/** Panel whose buttons must not take focus from the text-edit `<textarea>` (plan review, finding 12). */
const KEEP_FOCUS_PANEL = '[data-panel="selection"]';

/**
 * `mousedown` / `pointerdown` handler for non-input buttons: inside the selection bar it cancels the default
 * focus move, so pressing Bold while a note is being edited keeps the caret, the selection and the phone keyboard.
 * The event still propagates (the canvas guard of the panel host stops it there) and `click` still fires.
 */
export function keepTextFocus(event: Event): void {
  const target = event.currentTarget;
  if (!(target instanceof Element)) return;
  if (target.closest(KEEP_FOCUS_PANEL)) event.preventDefault();
}

/** The focusable element that stands for node `id`: the node itself or the first input or button inside it. */
function focusTarget(root: ParentNode, id: string): HTMLElement | null {
  const escaped = typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(id) : id.replace(/["\\]/g, '\\$&');
  const el = root.querySelector<HTMLElement>(`[data-node-id="${escaped}"]`);
  if (!el) return null;
  if (el.matches('input, textarea, button, [tabindex]')) return el;
  return el.querySelector<HTMLElement>('input, textarea, button:not(:disabled), [tabindex]');
}

/**
 * Run the core's `focusUi` effect: focus node `id` inside `root` (selecting its text when it is an input), or with
 * `null` give focus back to the canvas by blurring whatever panel element holds it. Returns whether focus moved.
 */
export function focusUiNode(root: ParentNode, id: string | null): boolean {
  if (id === null) {
    const active = (root instanceof Document ? root : (root as Node).ownerDocument ?? document).activeElement;
    if (active instanceof HTMLElement && (root as Node).contains?.(active)) {
      active.blur();
      return true;
    }
    return false;
  }
  const el = focusTarget(root, id);
  if (!el) return false;
  el.focus({ preventScroll: true });
  if (el instanceof HTMLInputElement && !el.disabled) el.select();
  return true;
}

/**
 * Forward a key from a panel input to the core, preventing the browser action when handled.
 * Non-text controls can pass null for allowedKeys to let the core resolve all their shortcuts.
 */
export function forwardUiKey(
  uiKey: ((panel: string, id: string, key: string, code: string, mods: number, text: string) => boolean) | undefined,
  panel: string,
  id: string,
  event: KeyboardEvent,
  text: string,
  allowedKeys: ReadonlySet<string> | null = UI_KEYS,
): boolean {
  if (!uiKey || event.isComposing || (allowedKeys && !allowedKeys.has(event.key) && !isPaletteToggle(event))) return false;
  const handled = uiKey(panel, id, event.key, event.code, eventMods(event), text);
  if (handled) event.preventDefault();
  return handled;
}
