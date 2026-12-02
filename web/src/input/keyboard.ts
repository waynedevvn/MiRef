import type { App } from '../api';
import {
  DEFAULT_PANEL_SELECTOR,
  eventMods,
  isEditableTarget,
} from './mods';

export interface KeyboardOptions {
  /** Called when the core reports that it handled a key chord. */
  onInput?: () => void;
  /** Called synchronously after an unhandled `app.key(...)` call so immediate effects can still be drained. */
  onAfterKey?: () => void;
  /** CSS selector for DOM panel overlays (used to respect native button/link activation). */
  panelSelector?: string;
  /** Optional custom predicate returning true if keyboard events on `target` should be ignored. */
  shouldIgnoreTarget?: (target: EventTarget | null) => boolean;
  /** Target receiving keyboard events (defaults to `window`). */
  target?: EventTarget;
  /** Document used to inspect `activeElement` (defaults to global `document` when available). */
  doc?: Document;
}

export interface KeyboardHandle {
  destroy(): void;
}

// Only chords the user expects the browser to own. MiRef's own chords stay the app's: Cmd/Ctrl+N (text at
// pointer), D, G, F, P, 0, +/-/= (zoom) — the browser never sees those on the canvas.
const BROWSER_RESERVED = new Set(['r', 'w', 't', 'q', 'l']);

/** `Cmd/Ctrl` + a browser-owned letter (reload, close/new tab, quit, address bar). Shift+Cmd+C/V stay the app's. */
export function isBrowserReserved(e: KeyboardEvent): boolean {
  if (!(e.metaKey || e.ctrlKey) || e.altKey) return false;
  const k = (e.key ?? '').toLowerCase();
  if (k === 'tab' || k === 'pagedown' || k === 'pageup') return e.ctrlKey;
  return BROWSER_RESERVED.has(k);
}

/**
 * Forward keyboard events to `app.key(key, code, mods, down)`.
 * Calls `preventDefault()` ONLY when `app.key(...)` returns `true`.
 * Ignores events already handled, during IME composition, while a DOM field / text sink has focus, or whose
 * target is inside a panel.
 */
export function attachKeyboard(
  app: Pick<App, 'key'>,
  options: KeyboardOptions = {},
): KeyboardHandle {
  const target: EventTarget = options.target ?? window;
  const doc: Document | undefined =
    options.doc ?? (typeof document !== 'undefined' ? document : undefined);
  const panelSelector = options.panelSelector ?? DEFAULT_PANEL_SELECTOR;
  let destroyed = false;

  const ignore = (e: KeyboardEvent): boolean => {
    if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return true;
    const active = doc?.activeElement ?? null;
    if (isEditableTarget(e.target) || isEditableTarget(active)) return true;
    if (options.shouldIgnoreTarget?.(e.target)) return true;
    if (active && active !== e.target && options.shouldIgnoreTarget?.(active)) return true;
    // Any key on a panel's own control (swatch, toolbar button, toggle, card) stays with that panel: it has
    // `uiKey` for its keys, and an arrow there must not nudge the selected item.
    if (
      typeof Element !== 'undefined' &&
      e.target instanceof Element &&
      panelSelector &&
      e.target.closest(panelSelector) !== null
    ) {
      return true;
    }
    return false;
  };

  const handle = (e: KeyboardEvent, down: boolean) => {
    if (destroyed || ignore(e)) return;
    // Browser chords (reload, close/new tab, quit, address bar...) belong to the browser: never forwarded.
    if (isBrowserReserved(e)) return;
    const handled = app.key(e.key, e.code, eventMods(e), down);
    if (handled) {
      e.preventDefault();
      options.onInput?.();
    } else {
      options.onAfterKey?.();
    }
  };

  const onKeyDown = (e: Event) => handle(e as KeyboardEvent, true);
  // A release is always forwarded: ignoring it (focus moved into a field or panel mid-hold) would leave
  // Space or a held V/Z/S/C/D letter stuck in the core.
  const onKeyUp = (e: Event) => {
    if (destroyed) return;
    const ev = e as KeyboardEvent;
    const handled = app.key(ev.key, ev.code, eventMods(ev), false);
    if (handled) {
      options.onInput?.();
    } else {
      options.onAfterKey?.();
    }
  };

  target.addEventListener('keydown', onKeyDown);
  target.addEventListener('keyup', onKeyUp);

  return {
    destroy() {
      if (destroyed) return;
      destroyed = true;
      target.removeEventListener('keydown', onKeyDown);
      target.removeEventListener('keyup', onKeyUp);
    },
  };
}
