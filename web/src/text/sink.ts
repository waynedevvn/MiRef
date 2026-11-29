// The hidden text area that is the keyboard and IME sink while a board item's text is edited (spec 6.4, task E13).
// Ported from the earlier text layout prototype.
//
// No editing logic lives here: the core owns the text, the layout, the caret and the selection. The sink only
// forwards what the browser typed (`textInput`, whole value, also while composing), where the browser's selection
// went (`textSelection`, UTF-16 offsets), keys outside composition (`textKey`) and the end of the session
// (`textBlur`), and it applies the core's `beginEdit` / `textSelection` / `endEdit` shell effects.

import type { App, ShellEffect } from '../api';
import { eventMods } from '../input/mods';

/** The `App` methods the sink calls. */
export type TextSinkApp = Pick<App, 'textInput' | 'textSelection' | 'textKey' | 'textBlur'> & Partial<Pick<App, 'labels'>>;

/** Screen rectangle `[x, y, width, height]` in CSS px, relative to the surface (the overlay's coordinates). */
export type CaretRect = readonly [number, number, number, number];

/** Panel whose buttons keep the text focus (plan review, finding 12; E10 `keepTextFocus`). */
export const KEEP_FOCUS_SELECTOR = '[data-panel="selection"]';

/** Font size of the text area. iOS zooms the page when a focused field is under 16 px: never lower it. */
export const SINK_FONT_PX = 16;

const MIN_LINE_PX = 20;
const EDGE_PX = 4;

export interface TextSinkOptions {
  /** Element the text area is appended to (default: `document.body`). */
  host?: HTMLElement;
  /**
   * The canvas surface. While editing, its `mousedown` default is cancelled (otherwise the browser blurs the text
   * area right after `pointerdown` focused it), and its box is the origin of `caretRect`.
   */
  surface?: HTMLElement | null;
  /** The overlay's caret part (E16 `OverlayLayer.caretRect()`), surface-relative CSS px. */
  caretRect?: () => CaretRect | null;
  /**
   * Called synchronously after every `textInput`, `textSelection`, `textKey` and `textBlur` call, so the effects
   * the core emitted (a moved caret, `endEdit`) are applied inside the same handler. Wire it to E12's
   * `InputController.drainEffects()`.
   */
  afterCall?: () => void;
  /** Called when text editing starts (`true`) or ends (`false`), coalesced across an effect batch. */
  onEditingChange?: (editing: boolean) => void;
  /** Accessible name of the text area (core-translated; no literal lives here). */
  label?: string;
  /** Blur toward an element inside this selector does not end the edit (default: the selection bar). */
  keepFocusSelector?: string;
  win?: Window;
  doc?: Document;
}

type Dir = 'forward' | 'backward' | 'none';

interface Sel {
  start: number;
  end: number;
  dir: Dir;
}

/**
 * One transparent, one-line, 16 px `<textarea>` for the whole session. Created once; reused by every edit so a
 * focused element keeps the phone keyboard up when the user moves from one note to the next.
 */
export class TextSink {
  readonly el: HTMLTextAreaElement;
  private readonly app: TextSinkApp;
  private readonly win: Window;
  private readonly doc: Document;
  private readonly surface: HTMLElement | null;
  private readonly caretRectFn: (() => CaretRect | null) | null;
  private readonly afterCall: (() => void) | null;
  private readonly onEditingChange: ((editing: boolean) => void) | null;
  private readonly keepFocusSelector: string;

  private editId: string | null = null;
  private notifiedEditing = false;
  private composing = false;
  /** Last value sent to (or set by) the core: an `input` that repeats it is not sent again. */
  private lastValue = '';
  /** Last selection the core knows (sent by us or set by its effect); `null` after a value change. */
  private lastSel: Sel | null = null;
  /** Selection we wrote with `setSelectionRange`: its `selectionchange` echo is dropped. */
  private pendingEcho: Sel | null = null;
  /** After `beginEdit` on touch, the next `pointerup` / `touchend` focuses again even if already focused (iOS). */
  private confirmFocus = false;
  /** Effect batch depth: calls into the app during a batch drain once, after it. */
  private effectDepth = 0;
  private drainPending = false;
  /** Last pointerdown position (client px): where the text area waits until the overlay has a caret. */
  private lastPointer: { x: number; y: number } | null = null;
  private lastCaret: CaretRect | null = null;
  private placed = '';
  private destroyed = false;
  private readonly cleanup: Array<() => void> = [];

  constructor(app: TextSinkApp, options: TextSinkOptions = {}) {
    this.app = app;
    this.win = options.win ?? window;
    this.doc = options.doc ?? this.win.document;
    this.surface = options.surface ?? null;
    this.caretRectFn = options.caretRect ?? null;
    this.afterCall = options.afterCall ?? null;
    this.onEditingChange = options.onEditingChange ?? null;
    this.keepFocusSelector = options.keepFocusSelector ?? KEEP_FOCUS_SELECTOR;

    const ta = this.doc.createElement('textarea');
    ta.rows = 1;
    ta.tabIndex = -1;
    ta.setAttribute('autocomplete', 'off');
    ta.setAttribute('autocapitalize', 'sentences');
    ta.setAttribute('autocorrect', 'on');
    ta.setAttribute('spellcheck', 'false');
    ta.setAttribute('data-miref-text-sink', '');
    // Accessible name: the caller's, else the core's translated `textEditor` label.
    const label = options.label ?? app.labels?.().textEditor;
    if (label) ta.setAttribute('aria-label', label);
    applySinkStyle(ta.style);
    this.el = ta;
    (options.host ?? this.doc.body).appendChild(ta);

    this.on(ta, 'compositionstart', () => {
      this.composing = true;
    });
    this.on(ta, 'compositionend', () => {
      this.composing = false;
      // Engines differ on whether the last `input` comes before or after `compositionend`: send the final
      // value here too (skipped when the `input` already sent it).
      this.sendValue();
    });
    this.on(ta, 'input', () => this.sendValue());
    this.on(ta, 'keydown', (e) => this.onKeyDown(e as KeyboardEvent));
    this.on(ta, 'blur', (e) => this.onBlur(e as FocusEvent));
    this.on(this.doc, 'selectionchange', () => this.onSelectionChange());

    // Focus again at the next pointerup / click if the text area is not focused (spec 6.4 phone rules). Bubble
    // phase on the window: runs after the surface's own handler, which may have ended the edit.
    this.on(this.win, 'pointerdown', (e) => {
      const pe = e as PointerEvent;
      this.lastPointer = { x: pe.clientX, y: pe.clientY };
    }, true);
    this.on(this.win, 'pointerup', (e) => this.refocus((e as PointerEvent).pointerType === 'touch'));
    this.on(this.win, 'touchend', () => this.refocus(true));
    this.on(this.win, 'click', () => this.refocus(false));
    // A focused element the window gets back (tab or app switch) keeps the edit going.
    // Not when the browser gave focus back to another field (a selection-bar input): that one keeps it.
    this.on(this.win, 'focus', () => {
      if (this.editId === null || this.isFocused()) return;
      const active = this.doc.activeElement;
      if (active && active !== this.doc.body && active !== this.doc.documentElement) return;
      this.focus();
    });
    if (this.surface) {
      this.on(this.surface, 'mousedown', (e) => {
        if (this.editId !== null) e.preventDefault();
      });
    }

    // The page never scrolls to show the text area: undo any scroll and re-place it inside the visual viewport.
    const keepPage = () => {
      if (this.editId === null) return;
      if (this.win.scrollX !== 0 || this.win.scrollY !== 0) this.win.scrollTo(0, 0);
      this.update();
    };
    this.on(this.win, 'scroll', keepPage);
    const vv = this.win.visualViewport;
    if (vv) {
      this.on(vv, 'resize', keepPage);
      this.on(vv, 'scroll', keepPage);
    }
  }

  /** The id of the item being edited, or `null`. */
  editing(): string | null {
    return this.editId;
  }

  isFocused(): boolean {
    return this.doc.activeElement === this.el;
  }

  /**
   * Apply the text effects of a batch (`beginEdit`, `textSelection`, `endEdit`) at once, inside the caller's
   * handler, and return the other effects untouched. An `endEdit` followed by a `beginEdit` in the same batch
   * (moving to another note) does not blur, so the phone keyboard stays up.
   */
  handleEffects(effects: readonly ShellEffect[]): ShellEffect[] {
    const rest: ShellEffect[] = [];
    this.effectDepth++;
    try {
      for (let i = 0; i < effects.length; i++) {
        const fx = effects[i];
        if (fx.kind === 'endEdit') {
          const reopens = effects.slice(i + 1).some((next) => next.kind === 'beginEdit');
          this.endEdit(!reopens);
        } else if (!this.handleEffect(fx)) {
          rest.push(fx);
        }
      }
    } finally {
      this.effectDepth--;
    }
    this.notifyEditing();
    this.flushDrain();
    return rest;
  }

  /** Apply one effect if it is a text effect; `false` otherwise. */
  handleEffect(fx: ShellEffect): boolean {
    switch (fx.kind) {
      case 'beginEdit':
        this.beginEdit(fx.id, fx.text, fx.selStart, fx.selEnd);
        this.notifyEditing();
        return true;
      case 'textSelection':
        this.setSelection(fx.start, fx.end);
        return true;
      case 'endEdit':
        this.endEdit(true);
        this.notifyEditing();
        return true;
      default:
        return false;
    }
  }

  /**
   * Re-place the text area at the overlay's caret, clamped inside the visual viewport. Call it once per animation
   * frame after the overlay is applied; it writes styles only when the place changed.
   */
  update(): void {
    if (this.destroyed) return;
    const caret = this.caretRectFn?.() ?? null;
    if (caret) this.lastCaret = caret;
    let x: number;
    let y: number;
    let h: number;
    if (this.lastCaret) {
      const origin = this.surface?.getBoundingClientRect();
      x = this.lastCaret[0] + (origin?.left ?? 0);
      y = this.lastCaret[1] + (origin?.top ?? 0);
      h = this.lastCaret[3];
    } else if (this.lastPointer) {
      x = this.lastPointer.x;
      y = this.lastPointer.y;
      h = MIN_LINE_PX;
    } else {
      return;
    }
    this.place(x, y, h);
  }

  /** Stop listening and remove the text area (end of session). */
  destroy(): void {
    if (this.destroyed) return;
    this.destroyed = true;
    for (const off of this.cleanup.splice(0)) off();
    this.editId = null;
    this.notifyEditing();
    this.el.remove();
  }

  // --- effects -------------------------------------------------------------------------------------------

  private beginEdit(id: string, text: string, selStart: number, selEnd: number): void {
    this.editId = id;
    this.composing = false;
    this.lastValue = text;
    this.lastSel = null;
    this.pendingEcho = null;
    if (this.el.value !== text) this.el.value = text;
    // Place before focusing: a focused field outside the visual viewport makes the page scroll.
    this.lastCaret = null;
    this.update();
    this.focus();
    const sel = ordered(selStart, selEnd);
    this.writeSelection(sel);
    this.lastSel = sel;
    this.confirmFocus = true;
  }

  private setSelection(start: number, end: number): void {
    if (this.editId === null) return;
    const sel = ordered(start, end);
    this.lastSel = sel;
    // Never touch the selection while the IME composes: it would cancel the composition.
    if (this.composing) return;
    this.writeSelection(sel);
  }

  /** `blurIt`: false when another `beginEdit` follows at once (the element stays focused for it). */
  private endEdit(blurIt: boolean): void {
    if (this.editId === null) return;
    // The core ended the edit itself: no `textBlur` back (the glue already closed the session, and a late
    // `textBlur` would close the next one).
    this.reset();
    if (blurIt && this.isFocused()) this.el.blur();
  }

  // --- DOM events ----------------------------------------------------------------------------------------

  private sendValue(): void {
    if (this.editId === null) return;
    const value = this.el.value;
    if (value === this.lastValue) return;
    this.lastValue = value;
    this.lastSel = null;
    this.app.textInput?.(value);
    this.drain();
  }

  private onSelectionChange(): void {
    // While the IME composes, the selection is the composition's: the core gets the value at the end instead.
    if (this.editId === null || !this.isFocused() || this.composing) return;
    const sel = this.readSelection();
    const echo = this.pendingEcho;
    this.pendingEcho = null;
    if (echo && sameRange(echo, sel)) return;
    if (this.lastSel && sameRange(this.lastSel, sel) && sameDir(this.lastSel, sel)) return;
    this.lastSel = sel;
    // Anchor first, as `ordered()` reads it back: a backward selection goes as (end, start).
    if (sel.dir === 'backward') this.app.textSelection?.(sel.end, sel.start);
    else this.app.textSelection?.(sel.start, sel.end);
    this.drain();
  }

  private onKeyDown(e: KeyboardEvent): void {
    if (this.editId === null) return;
    // No key reaches the core while the IME composes. `keyCode 229` also catches the Enter that accepts a
    // candidate in Safari, which comes right after `compositionend` with `isComposing` false.
    if (this.composing || e.isComposing || e.keyCode === 229 || e.key === 'Process') return;
    const handled = this.app.textKey?.(e.key, e.code, eventMods(e)) ?? false;
    if (handled) e.preventDefault();
    this.drain();
  }

  private onBlur(e: FocusEvent): void {
    if (this.editId === null) return;
    const to = e.relatedTarget;
    // A selection-bar button (Bold, Italic, ...) took focus: the edit goes on, and the next pointerup or click
    // focuses the text area again.
    if (to && typeof (to as Element).closest === 'function' && (to as Element).closest(this.keepFocusSelector)) {
      return;
    }
    // The window lost focus (tab or app switch): the browser gives the focus back to the text area on return.
    if (typeof this.doc.hasFocus === 'function' && !this.doc.hasFocus()) return;
    this.reset();
    this.notifyEditing();
    this.app.textBlur?.();
    this.drain();
  }

  private refocus(touch: boolean): void {
    if (this.editId === null) return;
    if (this.isFocused() && !(touch && this.confirmFocus)) return;
    if (touch) this.confirmFocus = false;
    // A field the user is typing in (a panel input) keeps its focus: its focus already ended the edit, unless it
    // sits in the selection bar.
    const active = this.doc.activeElement;
    if (active && active !== this.el && active !== this.doc.body && isTextField(active)) return;
    this.focus();
  }

  // --- helpers -------------------------------------------------------------------------------------------

  private focus(): void {
    this.el.focus({ preventScroll: true });
    if (!this.composing && this.lastSel && this.isFocused()) {
      const cur = this.readSelection();
      if (!sameRange(cur, this.lastSel)) this.writeSelection(this.lastSel);
    }
  }

  private writeSelection(sel: Sel): void {
    const cur = this.readSelection();
    if (sameRange(cur, sel) && (sel.dir === 'none' || cur.dir === sel.dir)) return;
    this.pendingEcho = sel;
    try {
      this.el.setSelectionRange(sel.start, sel.end, sel.dir);
    } catch {
      // Some engines refuse a selection before focus settles; the next focus writes it again.
    }
  }

  private readSelection(): Sel {
    const len = this.el.value.length;
    return {
      start: this.el.selectionStart ?? len,
      end: this.el.selectionEnd ?? len,
      dir: (this.el.selectionDirection ?? 'none') as Dir,
    };
  }

  private place(x: number, y: number, caretH: number): void {
    const vv = this.win.visualViewport;
    const left = vv ? vv.offsetLeft : 0;
    const top = vv ? vv.offsetTop : 0;
    const width = vv ? vv.width : this.win.innerWidth;
    const height = vv ? vv.height : this.win.innerHeight;
    const h = Math.max(MIN_LINE_PX, Math.round(caretH));
    const cx = clamp(Math.round(x), left + EDGE_PX, left + width - EDGE_PX - 2);
    const cy = clamp(Math.round(y), top + EDGE_PX, top + height - h - EDGE_PX);
    const key = `${cx},${cy},${h}`;
    if (key === this.placed) return;
    this.placed = key;
    const s = this.el.style;
    s.left = `${cx}px`;
    s.top = `${cy}px`;
    s.height = `${h}px`;
    s.lineHeight = `${h}px`;
  }

  private reset(): void {
    this.editId = null;
    this.composing = false;
    this.lastSel = null;
    this.pendingEcho = null;
    this.confirmFocus = false;
    this.lastCaret = null;
  }

  private notifyEditing(): void {
    if (this.effectDepth > 0) return;
    const now = this.editId !== null;
    if (now === this.notifiedEditing) return;
    this.notifiedEditing = now;
    this.onEditingChange?.(now);
  }

  private drain(): void {
    if (this.effectDepth > 0) {
      this.drainPending = true;
      return;
    }
    this.afterCall?.();
  }

  private flushDrain(): void {
    if (this.effectDepth > 0 || !this.drainPending) return;
    this.drainPending = false;
    this.afterCall?.();
  }

  private on(
    target: EventTarget,
    type: string,
    fn: (e: Event) => void,
    capture = false,
  ): void {
    target.addEventListener(type, fn, capture);
    this.cleanup.push(() => target.removeEventListener(type, fn, capture));
  }
}

function applySinkStyle(s: CSSStyleDeclaration): void {
  s.position = 'fixed';
  s.left = '0px';
  s.top = '0px';
  s.width = '2px';
  s.height = `${MIN_LINE_PX}px`;
  s.fontSize = `${SINK_FONT_PX}px`;
  s.lineHeight = `${MIN_LINE_PX}px`;
  s.padding = '0';
  s.margin = '0';
  s.border = '0';
  s.outline = 'none';
  s.resize = 'none';
  s.overflow = 'hidden';
  s.whiteSpace = 'pre';
  s.background = 'transparent';
  s.color = 'transparent';
  s.caretColor = 'transparent';
  s.setProperty('-webkit-text-fill-color', 'transparent');
  s.opacity = '0';
  s.pointerEvents = 'none';
  s.zIndex = '1';
}

function ordered(a: number, b: number): Sel {
  const start = Math.max(0, Math.min(a, b));
  const end = Math.max(0, Math.max(a, b));
  // The core gives the anchor first: an anchor after the focus is a backward selection, so a native
  // Shift+Arrow extends from the right end.
  return { start, end, dir: a > b ? 'backward' : 'none' };
}

function sameRange(a: Sel, b: Sel): boolean {
  return a.start === b.start && a.end === b.end;
}

/** Same direction; `none` and `forward` both mean the anchor is at the start. */
function sameDir(a: Sel, b: Sel): boolean {
  return (a.dir === 'backward') === (b.dir === 'backward');
}

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(Math.max(lo, hi), v));
}

function isTextField(el: Element): boolean {
  const tag = el.tagName.toUpperCase();
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || (el as HTMLElement).isContentEditable === true;
}
